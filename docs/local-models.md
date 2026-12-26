# Running Clawde against local models

Clawde can drive any server that speaks the **OpenAI-compatible chat
completions API** (`POST /v1/chat/completions`). That includes:

- **llama.cpp** (`llama-server`) — provider id `llamacpp`
- **LM Studio** — provider id `lmstudio`
- **Ollama** (via its native `/api/chat` endpoint) — provider id `ollama`; Clawde requires a non-loopback remote endpoint unconditionally and never falls back to local CPU Ollama. Loopback is rejected in every mode, including isolated profiles with `allow_local_host` set.
- **vLLM**, **text-generation-webui**, **LocalAI**, and anything else that
  exposes `/v1/chat/completions` — use the generic `openai` provider with a
  custom base URL

No API key is required for a local server. The rest of this page focuses on
`llama-server` because it exposes the most tuning knobs, but the caching and
model guidance apply to every OpenAI-compatible backend.

For the short per-provider reference (env vars, default ports), see
[Providers](providers.md). This page is the practical guide to getting an
agentic loop working locally.

---

## Connecting

### llama.cpp (`llama-server`)

Start the server, then point Clawde at it. The built-in `llamacpp` provider
reads `LLAMA_CPP_HOST` (default `http://localhost:8080`) and appends `/v1`:

```bash
# Terminal 1 — start the model server
llama-server -m ./models/your-model.gguf --host 127.0.0.1 --port 8080 --jinja

# Terminal 2 — run Clawde against it
clawde --provider llamacpp --model your-model "add a health-check endpoint"
```

If your server runs elsewhere:

```bash
LLAMA_CPP_HOST=http://gpu-host.example:8080 clawde --provider llamacpp --model your-model
```

Or persist it in `~/.clawde/settings.json`:

```json
{
  "provider": "llamacpp",
  "providers": {
    "llamacpp": {
      "api_base": "http://localhost:8080/v1"
    }
  }
}
```

`--model` is the label the server advertises at `/v1/models`; llama-server
usually reports the GGUF filename. Any non-empty string works if the server
ignores it.

### Ollama for local apps and local Clawde

Ollama exposes two useful local interfaces:

- Native Ollama API: `http://127.0.0.1:11434/api`
- OpenAI-compatible API: `http://127.0.0.1:11434/v1`

SiYuan and other self-hosted privacy apps that support Ollama should use the
native Ollama base URL, `http://127.0.0.1:11434`. Apps that use an OpenAI SDK
should use `http://127.0.0.1:11434/v1` and the exact model tag shown by
`ollama list` (for example `deepseek-coder:latest`). Ollama does not require a
real API key locally; if an app requires one, use a local placeholder such as
`ollama-local` and do not reuse a cloud credential.

```bash
# Verify models and the OpenAI-compatible endpoint
curl http://127.0.0.1:11434/api/tags
curl http://127.0.0.1:11434/v1/models
```

Clawde's dedicated `ollama` provider rejects loopback endpoints
unconditionally — in every mode, including isolated profiles — to prevent an
accidental local-CPU fallback. `allow_local_host` and `require_explicit_host`
are retained only for settings-file compatibility and cannot enable a loopback
endpoint. Point Clawde at a remote GPU host instead:

```json
{
  "provider": "ollama",
  "providers": {
    "ollama": {
      "api_base": "http://gpu-host.example:11434"
    }
  },
  "config": {
    "provider": "ollama",
    "model": "deepseek-coder:latest"
  }
}
```

Use `/ollama` (or `/ollama options`, `/ollama set <option> <value>`) to inspect
and change the remote host, model, context window, and every other Ollama
request option from inside Clawde.

When `num_ctx` is not set, Clawde uses the model's `/api/show` default context:
the modelfile `num_ctx` (what Ollama actually runs the model with) takes
precedence over the larger architecture ceiling in `model_info` (for example
`32768` vs `262144`). The value is cached under the Clawde state directory and
refreshed in the background; `/context`, `/ctx-viz`, and auto-compaction use
it. `/ollama set num_ctx <N>` overrides it, and unsetting returns to the server
default. Check the loaded runner's real window with
`curl http://gpu-host.example:11434/api/ps` (`context_length`).

`/api/show` also reports capabilities (`completion`, `tools`, `thinking`,
`vision`). Clawde caches them with the defaults and uses them in `/context`,
`/ollama`, image mode, and per-model tool/image gating. A model that does not
report `vision` is treated as text-only; set a `modelOverrides` entry with
`"vision": true` only for an unprobed tag or an older server that does not send
capabilities. For thinking models,
`/ollama set think false` disables reasoning for requests (unset uses the
model default). If a thinking-only reply hits `max_tokens`/`length`, Clawde
retries once with a larger output budget and `think: false` for that retry
without changing the saved option.

### Any other OpenAI-compatible server

LM Studio has a dedicated provider id (`lmstudio`) — see [Providers](providers.md).
For vLLM, LocalAI, llama.cpp, and other compatible servers, use the generic
`openai` provider and override the base URL:

```bash
OPENAI_BASE_URL=http://localhost:8000/v1 \\
  clawde --provider openai --model my-model "..."
```

Clawde posts to `{base_url}/chat/completions`; set the base URL to the provider's
OpenAI-compatible `/v1` root.

### Local-only network boundary

Leave Ollama bound to `127.0.0.1` when only apps on this machine need access.
Do not set `OLLAMA_HOST=0.0.0.0:11434` unless you deliberately want LAN access
and have added authentication and firewall controls; Ollama does not provide
built-in authentication for a plain local listener.

For a Clawde agent endpoint, ACP is also unauthenticated. Keep it on
`127.0.0.1` unless you add a protected tunnel or a separately authenticated
reverse proxy.

Clawde's default `public` network mode keeps tools and web access available.
`/private` allows only strict-SearXNG `WebSearch` and blocks direct tools.
`/offline` blocks online tools and other process/network capabilities; the
local ACP profile above intentionally uses offline mode so external privacy
apps cannot send online tool requests through that endpoint. The network mode
is independent of the Ollama provider (`config.networkMode`, commands
`/online`, `/private`, `/offline`, TUI panel `/network` or `Alt+Shift+S`).

---

## Recommended `llama-server` flags for agentic use

Agentic coding is more demanding than chat: the model has to plan across turns
and emit **valid tool calls** every step. These flags matter most.

### `--jinja` — required for tool calling

```bash
llama-server -m model.gguf --jinja
```

`--jinja` tells llama-server to render the **chat template embedded in the
GGUF** instead of a generic fallback. Tool calling only works when that
template knows how to format the `tools` list and parse the model's
`tool_calls` back out. Without `--jinja` most models will either ignore the
tools Clawde sends or emit tool calls as plain text that never get executed —
which looks like "the model thinks forever but never edits any files."

If a model's built-in template lacks tool support, pass a template that has it
with `--chat-template <name>` or `--chat-template-file <path>`.

### Context size and the `--parallel` gotcha

```bash
llama-server -m model.gguf --ctx-size 32768 --parallel 1
```

- `--ctx-size` / `-c` is the **total** KV context across all slots. The default
  (often 4096) is too small for agentic work — a single file read plus the
  system prompt can blow past it. Give it as much as your VRAM/RAM allows.
- `--parallel` / `-np` is the number of concurrent slots, and **the context is
  divided evenly among them**. `--ctx-size 32768 --parallel 4` gives each
  request only **8192** tokens, not 32768. For a single interactive Clawde
  session use `--parallel 1` (or size `--ctx-size` as `N × per-request-window`).
  Setting a big parallel count with a modest ctx-size is a common cause of "the
  model keeps losing context" and of a tiny effective prompt cache.

Clawde also auto-compacts the conversation as it approaches the window (see
`auto_compact` / `compact_threshold` in [Configuration](configuration.md)), so
you generally want the server window comfortably larger than a couple of tool
round-trips.

### Prompt caching (prefix reuse)

Prompt caching is what makes multi-turn agentic loops affordable: each turn
Clawde re-sends the whole growing conversation, and the server should reuse
the KV cache for the unchanged prefix instead of recomputing it.

- llama-server reuses the cached prompt prefix **by default** (the `cache_prompt`
  request field, which Clawde relies on) — you usually don't have to enable
  anything. The `--cache-prompt` flag some guides mention is accepted but not
  required.
- `--cache-reuse N` (a.k.a. `-cru`) lets the server reuse cached chunks even
  after a small divergence of at least `N` tokens. This helps when an edit
  changes text in the middle of the conversation; without it, everything after
  the first changed token is recomputed.
- **Recent builds (llama.cpp >= b4600) report the reused count** as
  `usage.prompt_tokens_details.cached_tokens`. Clawde reads that field, so
  cache hits show up in `/usage` and `/extra-usage`. Older builds don't emit
  it — caching may still be working, the server just isn't reporting numbers
  (see [Cache accounting](#cache-accounting-what-the-numbers-mean) below).

Verify the server is reporting cache hits with two identical requests:

```bash
curl -s http://localhost:8080/v1/chat/completions \
  -H 'Content-Type: application/json' \
  -d '{"model":"m","messages":[{"role":"user","content":"hi"}]}' | \
  python -c 'import sys,json; print(json.load(sys.stdin)["usage"])'
```

On the second call, `prompt_tokens_details.cached_tokens` should be non-zero.
If the key is absent, your build predates cache-usage reporting.

### `--no-context-shift` — understand the tradeoff

By default, when a request exceeds a slot's context, llama-server **shifts** the
window: it drops the oldest tokens and keeps going. For an agent that is bad in
two ways — it silently discards earlier reasoning/instructions, and it changes
the prompt prefix, which **invalidates the prompt cache** from that point on.

`--no-context-shift` disables shifting: instead of dropping tokens the server
returns an error when the context is full. That keeps the cache prefix stable
and never silently forgets context, but it means you must keep `--ctx-size`
large enough and let Clawde's compaction manage history. Recommended for
agentic use, paired with a generous context and `auto_compact` enabled.

### Performance flags

These don't affect correctness but help throughput and memory:

```bash
llama-server -m model.gguf \
  --jinja --ctx-size 32768 --parallel 1 --no-context-shift \
  --flash-attn on \
  --cache-type-k q8_0 --cache-type-v q8_0 \
  --n-gpu-layers 999 --mlock \
  --host 127.0.0.1 --port 8080 --no-webui
```

- `--flash-attn on` (`-fa`) — lower KV memory, usually faster.
- `--cache-type-k` / `--cache-type-v` — quantize the KV cache (`q8_0` is a good
  memory/quality balance; `f16` is full precision).
- `--n-gpu-layers` (`-ngl`) — offload as many layers to GPU as fit.
- `--mlock` — keep weights resident in RAM.
- `--no-webui` — skip the bundled web UI.

---

## Why tool calling needs a tool-aware chat template

Clawde is agentic: it sends the model a list of `tools` and expects structured
`tool_calls` back so it can read files, run shell commands, and edit code. That
handshake depends on the model's **chat template** encoding tool definitions and
tool-call syntax. Two things have to line up:

1. The model was **trained** for tool/function calling.
2. The GGUF ships a **chat template that implements it**, and you enabled it
   with `--jinja` (or supplied one via `--chat-template`).

If either is missing, the model may narrate what it "would" do instead of
emitting a real tool call — the classic "runs for a long time thinking but never
changes any files" symptom. Base/completion models (no instruct/chat tuning)
don't do tool calling at all.

---

## Model guidance

There is no single "best" local model — it depends on your hardware — but for
agentic coding, prioritize **reliable tool calling** over raw benchmark scores.
General, hardware-agnostic guidance (not benchmarks):

- **Use an instruct/chat model with native tool calling**, not a base model.
  Families that ship tool-aware templates and generally handle function calling
  include Qwen2.5 / Qwen2.5-Coder Instruct, Qwen3 Instruct, Llama 3.1 / 3.3
  Instruct, Mistral-Small and Devstral (coding/agent focused), Hermes 3, and
  Functionary. Confirm the specific GGUF you download has a tool-capable
  template.
- **Bigger dense or coder-tuned models are steadier.** Multi-step tool loops are
  hard; 30B-class-and-up dense instruct models, or coder-specialized ones, tend
  to loop less than very small models.
- **Watch MoE models with tiny active parameter counts.** A model advertised as
  "A3B" activates ~3B parameters per token; those can over-think or loop on
  agentic tasks even if the total parameter count is large. If a model spends
  every turn "thinking" and never calls a tool, it may simply not be strong
  enough at agentic tool use, or its template's reasoning handling isn't
  compatible — try a different model or a coder-tuned variant.
- **Don't over-quantize.** Q4_K_M and up is a common sweet spot; Q2/Q3 quants
  noticeably degrade tool-call reliability.

Community fine-tunes vary a lot: two GGUFs of the "same" base model can behave
very differently depending on whose template and tuning they ship. When in
doubt, start from an official instruct release to confirm the loop works, then
swap in fine-tunes.

---

## Cache accounting: what the numbers mean

A few UI details confuse people running local models:

- **The `0k/262k` counter in the status bar is the _context window_ counter, not
  a cache counter.** It shows `tokens-in-context / model-context-window` (for
  Ollama, the resolved server `num_ctx` default when no override is set, not
  the architecture ceiling). It
  advances as the conversation grows and resets/drops when you `/compact`. If it
  is stuck at `0k`, no real turns have completed — commonly because prompts
  aren't reaching the model (for example a separate pasted-text bug, fixed on
  its own), not because caching is off.
- **Cache read/write live in `/usage` and `/extra-usage`.** Clawde populates
  them from `usage.prompt_tokens_details.cached_tokens` when the server reports
  it. If your server never reports cache info, those lines show **`n/a`** rather
  than a permanent `0`, so you can tell "no cache data reported" apart from "zero
  cache hits." Upgrade to a recent llama.cpp build (>= b4600) to get real
  numbers.
- Models served through Clawde's dedicated local providers (`ollama`,
  `llamacpp`, `lmstudio`) are priced at `$0.00`, so the cost line stays at zero
  regardless of cache activity — that's expected, not a bug. A generic
  `openai` or `custom-openai` endpoint uses model-name pricing, so a
  self-hosted backend on those providers can show an estimated cost from the
  model name.

---

## Is `CLAWDE_COORDINATOR_MODE=1` a real thing?

Short answer: **the name exists in the source, but setting it currently does
nothing — don't cargo-cult it for local models (or any models).**

Details, from grepping this repository:

- The string `CLAWDE_COORDINATOR_MODE` appears exactly once in the Rust
  runtime, as a constant in `crates/query/src/coordinator.rs`. There is a
  `coordinator` module (multi-worker orchestration) and a [Agents](agents.md) doc
  page describing a coordinator/worker model.
- **But nothing in the live agent loop reads it.** `is_coordinator_mode()` (the
  function that would check the env var) has no callers outside the module's own
  unit tests, and the system-prompt builder hardcodes `coordinator_mode: false`.
  So exporting `CLAWDE_COORDINATOR_MODE=1` before launching Clawde has no
  observable effect in this version.
- **You don't need it anyway.** Clawde is agentic by default — it plans and
  calls tools on every run. There is no separate "enable agentic mode" switch to
  flip. If an assistant told you to set `CLAWDE_COORDINATOR_MODE=1` to "turn on
  agentic workflows," that advice was wrong.

If you specifically want parallel sub-agent orchestration, see
[Agents](agents.md) and [`/managed-agents`](commands.md) for what is actually wired
up today. Note that orchestration multiplies context and demands strong,
reliable tool calling, so it is generally a poor fit for small local models.

---

## Quick troubleshooting

| Symptom | Likely cause / fix |
|---------|--------------------|
| Model "thinks" forever, never edits files | Missing `--jinja`, or the model/template doesn't support tool calls. Try a tool-capable instruct model. |
| Context fills almost immediately | `--parallel N` is dividing `--ctx-size` across slots. Use `--parallel 1` or raise `--ctx-size`. |
| Cache read shows `n/a` in `/usage` | Server isn't reporting `cached_tokens`. Upgrade llama.cpp (>= b4600); caching may still be working. |
| `0k/262k` never moves | No completed turns — check that prompts actually reach the model, not a caching problem. |
| Errors when context fills (with `--no-context-shift`) | Expected — raise `--ctx-size` and enable Clawde `auto_compact`. |
| Tool calls arrive as plain text | Template isn't tool-aware; pass `--chat-template`/`--chat-template-file` or pick another model. |
