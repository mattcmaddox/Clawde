# Clawde Gateway

Clawde ships an OpenAI-compatible HTTP gateway that routes requests through
the same provider registry the TUI uses — the free-tier composite
(`FreeProvider`), key rotation, and cooldowns included. Any OpenAI SDK client
(openai-python, LangChain, Cursor, aider, Open WebUI) can point its
`base_url` at the gateway and get the free-catalog fallback chain for free.

The gateway serves **two request surfaces**:

1. **Relay chat completions** — `POST /v1/chat/completions` proxies to the
   upstream model, exactly as before.
2. **Agent mode** — the same endpoint (and the native `POST /v1/responses`
   surface) runs Clawde's agent loop server-side: it can execute a curated
   set of built-in tools (file read/write, grep, bash, web, tests), loop
   until the task is done, compact the transcript on overflow, and return
   the finished answer. See [Agent mode](#agent-mode) and
   [The `/v1/responses` endpoint](#the-v1responses-endpoint).

Related agent surfaces: Clawde also exposes an
[ACP (Agent Client Protocol) server](acp.md) for agent-to-agent
communication, and MCP servers appear as tools ([MCP](mcp.md)).

## Quick start

```bash
# Start with a bearer key (loopback only by default)
CLAWDE_GATEWAY_KEY=my-secret-key clawde serve --port 8787

# Or add keys to settings.json under "gateway": { "allowedKeys": [...] }
```

Then point a client at it:

```bash
curl http://127.0.0.1:8787/v1/chat/completions \
  -H "Authorization: Bearer my-secret-key" \
  -H "Content-Type: application/json" \
  -d '{
    "model": "free/auto",
    "messages": [{"role": "user", "content": "Hello!"}]
  }'
```

Streaming works the same way with `"stream": true` (SSE).

### openai-python

```python
from openai import OpenAI

client = OpenAI(
    base_url="http://127.0.0.1:8787/v1",
    api_key="my-secret-key",
)

resp = client.chat.completions.create(
    model="free/auto",
    messages=[{"role": "user", "content": "Hello!"}],
)
print(resp.choices[0].message.content)
```

## Set up from the TUI

Run `/gateway` in Clawde to set up and control the gateway without editing
files. The popup shows the service state, listen address, bearer key, and
base URL. **Set up LAN gateway** generates a bearer key when none exists,
binds `0.0.0.0:8792`, writes
`~/.config/systemd/user/clawde-gateway.service` for the running binary,
reloads systemd, enables the unit, and starts it. No sudo password is needed:
the unit is a systemd user service. With lingering enabled
(`loginctl enable-linger`) it starts at boot. The same popup can generate a
new key, toggle LAN/loopback access, install or update the unit, and
start/restart/stop the service.

A bearer key is required for every endpoint except `/healthz`; requests
without a configured key get `401 authentication_error`. For personal LAN
use, one unrestricted key in `gateway.allowedKeys` is the simplest option.

## Manage from the terminal

`clawde gateway` drives the same settings and systemd user unit from a
shell:

```bash
clawde gateway status
clawde gateway setup
clawde gateway install
clawde gateway start
clawde gateway stop
clawde gateway restart
clawde gateway key show --reveal
clawde gateway key rotate
clawde gateway lan on
```

`status` prints the service state, listen address, client URL, masked key,
and unit path. `setup` creates a key if needed, binds `0.0.0.0:8792`, and
installs and starts the service. `install` writes the unit for the running
`clawde` binary (or `--binary PATH`) and starts it; add `--no-start` to only
write and enable the unit. `key rotate` prints the new key and restarts an
active service. Run `clawde gateway help` for the full list.

## Endpoints

| Endpoint | Auth | Description |
|---|---|---|
| `POST /v1/chat/completions` | Bearer | Chat completions (relay + agent mode, stream + non-stream) |
| `POST /v1/responses` | Bearer | Agent-native Responses API (Open Responses, stream + non-stream) |
| `GET /v1/models` | Bearer | List models |
| `GET /v1/models/{id}` | Bearer | Get a single model |
| `GET /healthz` | none | Liveness (503 while draining) |
| `GET /status` | Bearer | Key-ring/cooldown status |
| `GET /metrics` | Bearer | Prometheus text metrics |

## Model routing

Model strings map onto Clawde's existing routing:

- `free/auto` (or `auto` / `free`) — the full fallback chain in catalog
  priority order (a FrugalGPT-style cascade).
- `free/<upstream>` (e.g. `free/groq`) — pin to one upstream family.
- `<upstream>/<model>` (e.g. `groq/gpt-oss-120b`) — pinned dispatch to a
  specific upstream + model.
- `free/fast` — order upstreams by observed time-to-first-token and latency.
- `free/quality` — keep catalog priority order, ignoring task auto-pick.
- `free/spread` — order by fewest recorded dispatches first.
- `<provider>/<model>` for direct providers (e.g. `anthropic/claude-haiku-4-5`)
  when that provider has credentials.
- Unknown names → `404 model_not_found`.

### Routing hints

Both `POST /v1/chat/completions` (relay and agent mode) and `POST /v1/responses`
accept optional headers that steer free-mode routing without naming an upstream
or changing settings. Invalid values return `400 invalid_request_error` before
any provider call.

| Header | Values | Effect |
|---|---|---|
| `X-Clawde-Session-Id` | Opaque string, 1–128 characters | For `free/auto`, prefer the upstream and model that last succeeded for this session id. The id wins over the first-user-message fallback, so different prompts in one session stay on the same model. The router keeps only a hash in memory; the id is never persisted. |
| `X-Clawde-Workload` | `planning`, `coding`, `review`, `debug`, `vision`, `general` | Replaces keyword task classification for `free/auto` ordering. `planning` uses the planning preference order, `coding` code generation, `review` and `debug` reasoning. `vision` leaves routing to the image capability gate and `general` keeps the normal keyword classifier. |
| `X-Clawde-Strict` | Boolean: `1`/`0`, `true`/`false`, `yes`/`no`, `on`/`off` | Use only the exact pinned free model (`free/<upstream>/<model>` or `<upstream>/<model>`): no fallback to other upstreams and no cross-upstream rate-limit recovery. Same-upstream retries stay. Requires a pinned free model; other free models return `400`. A direct provider already has one route, so the header has no effect there. |
| `X-Clawde-Privacy` | `no-training` | Apply the hard no-training filter for this request: skip every free upstream whose free tier trains on requests or depends on a configurable account setting, even if no filter is set in `settings.json`. The request hint can tighten the configured filter but can never turn it off. Excluded upstreams never receive a request; a pinned request falls through to an allowed upstream unless `X-Clawde-Strict` is also set. |

These headers are hints: capability, liveness, cooldown and quota gates still
apply. Sticky session affinity only affects `free/auto`; pinned, family and
preset routes keep their own ordering.

## Authentication

Every endpoint except `/healthz` (including `/metrics` and `/status`) requires
`Authorization: Bearer <key>`.
Accepted keys come from:

1. `CLAWDE_GATEWAY_KEY` env var
2. `--key <KEY>` CLI flag
3. `gateway.allowedKeys` in `settings.json`
4. `gateway.virtualKeys` in `settings.json` — scoped keys (see below)

Keys are compared in constant time. Unknown keys are rejected before any
rate-limit state is allocated.

### Scoped virtual keys

`gateway.virtualKeys` defines restricted bearer keys for shared use:

```json
{
  "gateway": {
    "virtualKeys": [
      {
        "key": "team-key-1",
        "name": "team",
        "allowedModels": ["free/*", "anthropic/claude-haiku-4-5"],
        "rpm": 20,
        "tpm": 20000,
        "expiresAt": "2027-01-01T00:00:00Z"
      }
    ]
  }
}
```

- `allowedModels` — model patterns the key may call. Omit it or leave it
  empty to allow every model. A trailing `*` matches a prefix; other entries
  must match the requested `model` string exactly. A request for a disallowed
  model fails with `403 permission_error` before rate-limit accounting or
  provider dispatch.
- `rpm` / `tpm` — per-key caps that override `gateway.rpm` / `gateway.tpm`.
  Missing values inherit the gateway defaults.
- `expiresAt` — optional RFC 3339 expiry. Expired keys fail with
  `401 authentication_error`.
- Scoped keys are inference-only: `GET /status` and `GET /metrics` require an
  unrestricted key and return `403 permission_error` for virtual keys.
- `GET /v1/models` lists only models the key may call; `GET /v1/models/{id}`
  hides disallowed models with `404`.

Invalid entries fail startup: an empty key, a key that duplicates another
virtual key or an unrestricted key, a zero cap, an empty allowlist entry, or
an expiry that is not RFC 3339. Keys are stored in plaintext in local
settings, the same as `allowedKeys`.

## Rate limiting

Per-key two-dimensional token buckets (hand-rolled):

- **RPM** — requests per minute (default 60).
- **TPM** — tokens per minute (default 100 000), enforced on the request
  estimate up-front and the actual usage on completion.

Exhausted budgets return `429 rate_limit_error` with `Retry-After` and
`X-RateLimit-*` headers. Configure via `gateway.rpm` / `gateway.tpm` in
`settings.json`; a virtual key's `rpm` / `tpm` fields override those defaults
for that key.

## Agent mode

Agent mode runs Clawde's server-side agent loop: the gateway executes tools
on your machine and keeps calling the model until the task is done, then
returns the final answer. It activates on `POST /v1/chat/completions` when
**either**:

- the client sends `max_tool_calls` **and** declares at least one tool that
  maps to a built-in (e.g. `Read`, `Bash`), or
- the gateway is configured with `"agentMode": true` (then every chat
  completion runs the loop with the configured cap).

Without either, the request stays in plain relay mode.

```bash
curl http://127.0.0.1:8787/v1/chat/completions \
  -H "Authorization: Bearer my-secret-key" \
  -H "Content-Type: application/json" \
  -d '{
    "model": "free/auto",
    "messages": [{"role": "user", "content": "Read src/main.rs and summarize its purpose"}],
    "tools": [{
      "type": "function",
      "function": {"name": "Read", "description": "Read a file",
                   "parameters": {"type": "object",
                                  "properties": {"file_path": {"type": "string"}}}}
    }],
    "max_tool_calls": 5
  }'
```

Behaviour:

- **Silent intermediate turns** — internal tool executions never appear as
  SSE chunks; only the final turn streams. Declared tools that are **not**
  built-ins are yielded to the client as `tool_calls` with
  `finish_reason: tool_calls`, exactly as relay mode does today.
- `max_tool_calls` caps the number of tool executions; the loop force-stops
  cleanly (`finish_reason: stop`) when the cap is hit.
- Tool results are fed back to the model as error observations when they
  fail; the model can self-correct.
- Streaming (`"stream": true`) returns the final answer as normal SSE chunks
  plus an aggregate `usage` chunk when `stream_options.include_usage` is set.

## The `/v1/responses` endpoint

`POST /v1/responses` is the agent-native surface (Open Responses). The loop
is always the engine here: built-in tools execute server-side and every
turn's items are streamed natively.

```bash
curl http://127.0.0.1:8787/v1/responses \
  -H "Authorization: Bearer my-secret-key" \
  -H "Content-Type: application/json" \
  -d '{
    "model": "free/auto",
    "input": [{"role": "user", "content": [{"type": "input_text", "text": "Find the TODO count in src"}]}],
    "tools": [{
      "type": "function",
      "name": "Grep",
      "description": "Grep files",
      "parameters": {"type": "object", "properties": {"pattern": {"type": "string"}}}
    }],
    "max_tool_calls": 5
  }'
```

Request knobs:

| Field | Meaning |
|---|---|
| `input` | String or item array (`message`, `function_call`, `function_call_output`; untyped `{role, content}` chat-style items are tolerated) |
| `instructions` | System prompt, passed **verbatim**; a minimal gateway preamble is injected only when the client sends none |
| `tools` | Flat function-tool list (built-ins execute server-side, others are yielded as `function_call` items) |
| `tool_choice` | Passed through to the upstream (`auto` / `required` / `none` / forced function) |
| `allowed_tools` | Hard allow-list: calls outside it are rejected with a `tool_error` observation (never executed), letting the model self-correct |
| `max_tool_calls` | Cap on tool executions; the response ends `incomplete` / `max_tool_calls` when hit |
| `parallel_tool_calls` | Default `true` (parallel, ordered execution); `false` serializes |
| `previous_response_id` | Continue a previous response (see below) |
| `store` | Accepted; sessions are ephemeral in-memory (see below) — nothing is ever written to disk |
| `n` | Only `1` is supported; `n > 1` → `400` |

Streaming emits Open Responses semantic events: `response.created`,
`response.output_item.added`, `response.function_call_arguments.delta/done`,
`response.output_text.delta/done`, `response.content_part.done`,
`response.output_item.done`, `response.completed` (or
`response.incomplete`), `response.done`, then `[DONE]`. Reasoning text from
thinking models is exposed as a `reasoning` item (raw `content`, capped at
32 KiB with a `…[truncated]` marker).

### Continuation and sessions

Sessions are **ephemeral and in-memory only** (D5): one bounded LRU
(`sessionCapacity` / `sessionTtlSecs`) backs both `store: false` and
`store: true`. Nothing is persisted to disk. A continuation with
`previous_response_id` hydrates the transcript as
`prev.input + prev.output + new input` and is serialized per id — concurrent
continuations on the same id wait for the previous turn to commit (D11).
Referencing an evicted or expired session returns
`400 previous_response_not_found`.

## Built-in tools

The server-side surface is a curated set (default; `gateway.builtinTools` is
a **replacement** list naming real built-ins — no wildcards):

| Tool | What it does |
|---|---|
| `Read` | Read a file |
| `Glob` | Find paths by pattern |
| `Grep` | Search file contents |
| `WebFetch` | Fetch a URL |
| `WebSearch` | Search the web |
| `Write` | Write a file |
| `Edit` | Apply an edit |
| `ApplyPatch` | Apply a patch |
| `Bash` | Run a shell command |
| `RunTests` | Run the project's tests |

The remaining ~35 tools in the TUI (`AskUserQuestion`, plan modes, cron,
worktree, team, …) are session-bound and stay external: if a model calls
one, it is yielded to the client as a `tool_calls` / `function_call` item
rather than executed. Tool names are matched case-insensitively. Tools run
with `gateway.workspacePaths[0]` (or the gateway's working directory) as the
working directory.

## Permissions

`gateway.permissionMode` controls what executes:

| Mode | Behaviour |
|---|---|
| `allow-readonly` (default) | Reads, globs, greps, and web fetches are allowed; writes and shell execution are denied |
| `allow` | Every built-in executes (bypasses permission checks) |
| `deny` | Nothing executes; every call short-circuits to a permission-denied tool error (relay-only posture) |

## Observability

### Status snapshot

`GET /status` (auth-gated) returns the key-ring summary plus readiness
sections: `key_health`, `cooldowns`, `capacity`, `success_rates`,
`last_failures`, `free_usage` and `active_streams`. It also returns:

- `free_upstreams`: every `FREE_CATALOG` row with `id`, `title`,
  `training_policy` (`no-training`, `free-tier-trains`, `configurable`, or
  `local`), `source` (official terms URL) and `verified` (ISO date).
- `privacy_filters`: active filters reported by registered providers, each
  `{provider, filter}`. An empty array means no filter is active.

### Prometheus metrics

`GET /metrics` requires the bearer key and returns Prometheus text exposition
format (0.0.4, `text/plain; version=0.0.4`). It exposes:

- `clawde_gateway_up` and `clawde_gateway_draining` readiness gauges.
- `clawde_gateway_active_streams` active SSE stream gauge.
- `clawde_gateway_http_requests_total{endpoint,status}` and
  `clawde_gateway_http_request_duration_seconds_{sum,count}{endpoint}` for
  completed HTTP requests. Endpoint labels are normalized to a fixed set
  (`/v1/chat/completions`, `/v1/responses`, `/v1/models`, `/v1/models/{id}`,
  `/healthz`, `/status`, `/metrics`, `other`); raw paths never become labels.
- `clawde_gateway_routing_events_total` for events written to the JSONL log.
- Lifetime free-mode usage per upstream: `clawde_free_usage_requests_total`,
  `clawde_free_usage_tokens_total{upstream,kind}` and
  `clawde_free_usage_estimated_savings_usd`.
- Composite-provider registry telemetry:
  `clawde_free_upstream_success_rate{provider,upstream}` and
  `clawde_free_upstream_latency_seconds{provider,upstream}` when a sample exists.

Prompts and bearer keys never appear in metrics.

### JSONL routing events

Routing events are off by default. Enable them with
`gateway.routingEventsPath` in `settings.json` or
`--routing-events <PATH>` on `clawde serve` / `clawde-gateway`. With a path
configured, each resolved chat-completions or Responses route appends one JSON
object per line to the file (parent directories are created):

```json
{"ts_unix_ms":1760000000000,"endpoint":"chat.completions","requested_model":"free/auto","provider":"free","wire_model":"free/auto","stream":false,"agent_mode":true,"session_hint":true,"strict":false,"workload":"coding"}
```

Fields are limited to route metadata: timestamp in Unix milliseconds, endpoint
(`chat.completions` or `responses`), requested model, resolved provider id and
wire model, stream/agent-mode flags, whether routing hints were present
(`session_hint`, `strict`, optional `workload`). Prompt text, messages, tool
arguments, session ids, authorization headers, and API/bearer keys are never
written. Requests rejected before routing (for example auth, JSON, rate-limit,
or unknown-model failures) produce no event.

## Security posture

- **Loopback-only by default** — bind elsewhere only with
  `--allow-non-loopback`; TLS via `--tls-cert` / `--tls-key`.
- **Tool-result sanitization (D14)** — every tool result is stripped of
  terminal control sequences (C0 + ANSI CSI) and truncated to a budget at
  the executor boundary before it is fed back to the model. This is the
  structural defense against prompt injection via tool output (the top agent
  threat per AgentDojo/OWASP).
- **Untrusted framing (D15)** — failed tool calls come back as
  `tool_error: <tool>: <error>` observations with `is_error`, so the model
  sees failures explicitly and can self-correct.
- **Workspace scoping** — tools execute relative to `workspacePaths[0]`.
- **Cancellation** — a per-request token reaches tool execution and context
  compaction; a client disconnect aborts in-flight tools (D16).
- Upstream API keys and raw URLs are never leaked in responses or logs.

## Configuration

All knobs live under `"gateway"` in `~/.clawde/settings.json`:

```json
{
  "gateway": {
    "enabled": false,
    "listen": "127.0.0.1:8787",
    "allowNonLoopback": false,
    "tlsCertPath": null,
    "tlsKeyPath": null,
    "allowedKeys": [],
    "virtualKeys": [],
    "rpm": 60,
    "tpm": 100000,
    "maxInFlightPerUpstream": 8,
    "requestTimeoutSecs": 120,
    "discoveryRefreshSecs": 21600,
    "shutdownGraceSecs": 10,
    "agentMode": false,
    "maxToolCalls": 10,
    "permissionMode": "allow-readonly",
    "workspacePaths": [],
    "builtinTools": [],
    "sessionCapacity": 256,
    "sessionTtlSecs": 3600,
    "routingEventsPath": null
  }
}
```

| Knob | Default | Meaning |
|---|---|---|
| `agentMode` | `false` | Run the agent loop for every chat completion |
| `maxToolCalls` | `10` | Default tool-call cap (client `max_tool_calls` overrides) |
| `permissionMode` | `allow-readonly` | `allow-readonly` / `allow` / `deny` |
| `workspacePaths` | `[]` | Tool working directory (`[0]` wins); falls back to the gateway cwd |
| `builtinTools` | `[]` | Replacement list for the curated built-in surface |
| `sessionCapacity` | `256` | Max retained response sessions (in-memory LRU) |
| `sessionTtlSecs` | `3600` | Session TTL (seconds) |
| `routingEventsPath` | `null` | Optional JSONL routing event log path (no prompts or keys) |
| `virtualKeys` | `[]` | Scoped bearer keys with model allowlists, per-key RPM/TPM caps and expiry |

An invalid `permissionMode` fails at startup rather than silently defaulting.

## Errors

All failures return the OpenAI error envelope:

```json
{
  "error": {
    "message": "...",
    "type": "invalid_request_error",
    "param": null,
    "code": null
  }
}
```

| Condition | HTTP | `type` / `code` |
|---|---|---|
| Auth failure | 401 | `authentication_error` |
| Rate limit / quota | 429 | `rate_limit_error` |
| `n > 1`, bad input | 400 | `invalid_request_error` |
| `previous_response_id` evicted/expired | 400 | `previous_response_not_found` |
| Context overflow after compaction | 400 | `invalid_request_error` |
| Model not found | 404 | `model_not_found` |
| Disallowed model or admin endpoint for a virtual key | 403 | `permission_error` |
| Upstream 5xx / stream error | 502 | `api_error` |
| Chain exhausted | 503 | `service_unavailable` |
| Cancelled (shutdown/disconnect) | 503 | `service_unavailable` |

Upstream API keys and raw URLs are never leaked in responses or logs.

## Graceful shutdown

On SIGINT/SIGTERM the gateway stops accepting new requests, drains active
SSE streams within `shutdownGraceSecs`, then aborts anything still running
(which cancels in-flight tool execution). `/healthz` returns 503 during the
drain.

## Building

```bash
cd src-rust && cargo build -p clawde-gateway
./target/debug/clawde-gateway --port 8787 --key dev-key
```

The same server runs through the CLI: `clawde serve [--port N] [--key K]
[--allow-non-loopback] [--tls-cert P] [--tls-key P] [--routing-events P]`.

## End-to-end smoke test

`scripts/gateway-sdk-smoke.sh` builds the gateway (if stale), starts it on a
loopback port, waits for `/healthz`, and drives it through the official
SDKs: relay chat completions, chat agent mode (server-side tool execution),
`/v1/responses` items + `previous_response_id` continuation, and a full
openai-agents `Runner` loop. It tears the gateway down on exit (including
on failure).

```bash
./scripts/gateway-sdk-smoke.sh
```

Requires `python3` with `openai` and `openai-agents` installed (use
`GATEWAY_PYTHON=/path/to/venv/bin/python` if they live in a venv) and at
least one free-cascade credential (`GROQ_API_KEY` or stored keys). Other
knobs: `GATEWAY_PORT`, `GATEWAY_KEY`, `SKIP_BUILD=1`. The free cascade is
nondeterministic, so the script retries transient empty completions;
tool-round behavior itself is pinned deterministically by the integration
tests under `src-rust/crates/gateway/tests/`.

## Metrics probe

`scripts/probes/gateway-metrics-probe.py` starts the standalone gateway on a
loopback port with a scratch home and a temporary key, then checks:

- `GET /metrics` returns `401` without a key and with a wrong key.
- With the bearer key it returns `200` and Prometheus `0.0.4` content type.
- Endpoint labels stay within the allowlist, including `/v1/models/{id}` and
  `other`.
- Raw paths, model ids, and bearer keys never appear in the scrape body.

Build the gateway, then run the probe:

```bash
(cd src-rust && cargo build -p clawde-gateway)
python3 scripts/probes/gateway-metrics-probe.py
```

To probe an already running gateway, pass `--url <base-url> --key <bearer-key>`
(the key is never printed). CI runs the probe after building the gateway debug
binary.
