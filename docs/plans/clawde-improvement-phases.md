# Clawde improvement phases

Source: `docs/plans/router-and-donor-steal-notes.md` (free-router research,
2026-12-15) and `docs/plans/merge-opencode-rust-and-ironcode.md` (donor plan).
This file turns those notes into an ordered build plan. Each phase has a
small first slice that lands on its own and later items that build on it.

## Phase 1 — Catalog truth and free-chain hygiene

Goal: `FREE_CATALOG` lists only dated, currently free options with current
model ids, context windows and honest notes. Paid/trial factories stay, but
do not sit in the free chain.

First slice (landed):

- Remove Cerebras from `FREE_CATALOG` (card-gated trial; provider factory
  stays as paid/trial).
- Google default -> `gemini-3.5-flash-lite`, 1M context, training note.
- Cloudflare default and probe model -> `@cf/google/gemma-4-26b-a4b-it`,
  Gemma family, vision flag and 256K context.
- OpenRouter note/usage -> free tier (20 RPM, 50 req/day); vision arm ->
  `nvidia/nemotron-3.5-super-vl:free`.
- NVIDIA fallback -> `nvidia/nemotron-3-ultra-550b-a55b`, 256K context.
- Z.AI note loses paid GLM-5, 200K context, training warning.
- Groq note loses retired Llama 3.3 70B.
- Catalog regression test locks these rows and retired ids.

Next items:

1. Re-probe GitHub Copilot `/models` and Poolside Preview before changing or
   removing them.
2. Add dated free rows in order: Requesty (keyed), keyless Kilo and OVHcloud
   (opt-in keyless chain path), then LLM7 if its tools check passes.
3. Add paid/trial factories only through the normal provider steps, never
   `FREE_CATALOG`.

## Phase 2 — Free routing that keeps sessions stable and quotas spread

Goal: stop `free/auto` from switching models mid-session and give users
explicit routing choices without editing settings.

First slice (landed):

- Sticky `free/auto` affinity: hash the first user message's text (in-memory
  only, capped LRU) and prefer the `(upstream, model)` pair that last succeeded
  for that session. Pinned/family/preset/strict routes ignore it; capability,
  liveness, capacity and tool-cap gates still override it.
- Routing presets accepted as model aliases: `free/fast` (TTFT/latency order),
  `free/quality` (catalog order, ignores task auto-pick) and `free/spread`
  (fewest dispatches first). Presets override the configured strategy for one
  request but keep every safety gate. Gateway already accepts `free/*` aliases.

Second slice (landed):

- Routing presets are selectable without typing: `FreeProvider::discover_models`
  lists `free/fast`, `free/quality` and `free/spread` after `free/auto` at 200K
  context, the `/model` free picker adds a `Routing presets` section (pinned
  ahead of task-sorted families), and the Alt+J/K free-model popup adds a
  `Routing presets` header with the three rows in both its discovered-list and
  family-fallback builders.
- `LatencyState` reliability counters decay in memory with the existing
  seven-day telemetry half-life. Counters are fractional, decay before each
  record, and evaluate decayed values on reads and snapshots, so old failures
  fade in long-lived processes; disk snapshots still write integer counts and
  stale values below one rounded sample read as no history.

Third slice (landed):

- Capability conformance audit: `/health audit` (and
  `health_poller::run_conformance_audit`) probes each configured upstream
  model for its catalog-claimed surfaces (chat, streaming, tools, vision),
  including fallback models and separate vision-arm models. Verdicts split
  pass, model-level fail, unsupported capability (request accepted but no
  expected capability, e.g. no tool call), and inconclusive (auth, quota,
  rate-limit, transport, timeout).
- Broken-model quarantine: the liveness store now keeps model-scoped
  `Quarantined` records with a 10-minute TTL. Two consecutive malformed/400
  dispatches or a failed chat/streaming conformance canary quarantine only that
  `(upstream, model)` row; sibling fallback models stay in the plan, and a
  success or expiry clears the quarantine.

Next items:

1. Difficulty-matched routing and wise mode after dated capability/quota data.

## Phase 3 — Router correctness, diagnostics and readiness

Goal: make cooldowns bounded, exhaustion errors useful, and operator state
visible without reading Rust source.

First slice (landed):

- Central `Retry-After` clamp (1 second to 10 minutes) in `time_extract`,
  applied to cooldown estimates and key-rotation cooldowns.
- Gateway `/status` now includes `key_health`, `cooldowns`, `capacity`,
  `success_rates` and `last_failures` alongside `providers` and
  `active_streams`.

Second slice (landed):

- Free-chain exhaustion now returns `ProviderError::Exhausted` instead of a
  generic `ServerError`. It carries distinct tried upstream ids, the soonest
  recovery wait, a deterministic suggested model (`free/auto` for non-auto
  routes; the soonest-recovering upstream pin for auto; otherwise the first
  untried or first chain pin), the last real 4xx rejection, and whether every
  failure was rate-limit/quota. The message keeps the historical
  `free-mode upstreams exhausted` prefix plus tried/wait/suggestion details.
- The gateway maps `Exhausted` to a structured error body: a preserved real
  4xx status/type/message when one occurred, else 429 `rate_limit_error` when
  all failures were rate limits, else 503 `service_unavailable`. Error bodies
  include `tried` and `suggested_model`, 429/503 responses include `Retry-After`
  when a wait is known, and direct `map_provider_error` mappings keep the
  upstream's rejection detail.

Third slice (landed):

- `/keys doctor` now runs live per-key probes in parallel (bounded to eight
  blocking probes) through `health_poller::probe_doctor_live`, without
  mutating key rings or the last-sweep cache, and prints a per-key fix hint
  for unhealthy or inconclusive results (key replacement URL, Cloudflare
  `ACCOUNT_ID:API_TOKEN` shape, placeholder removal, or retry-later advice).

Fourth slice (landed):

- `ErrorCause` splits failures into actionable causes on top of
  `RecoveryClass`: bad key, bad model, bad request, quota, plus the operational
  retry classes. Untyped `Other` client errors and typed `InvalidRequest`
  messages are refined by status/body (404/410 and model-not-found bodies ->
  `BadModel`, quota/credit bodies -> `Quota`, other 4xx -> `BadRequest`), and
  an `Exhausted` error inherits the cause of its last real rejection.

Fifth slice (landed):

- `GET /metrics` (bearer-gated) serves Prometheus text exposition v0.0.4 with
  readiness/drain state, active-stream gauge, endpoint-normalized HTTP request
  counts and duration summaries, routing-event counter, lifetime free-usage
  rows per upstream, and composite-provider success-rate/latency gauges. Raw
  paths, prompts and keys are never used as labels or values.
- Optional append-only JSONL routing events via `gateway.routingEventsPath`
  (`routing_events_path`, empty value disables) or `--routing-events PATH` on
  `clawde serve` / `clawde-gateway`. Each resolved chat-completions or Responses
  route appends one event with timestamp, endpoint, requested model, provider,
  wire model, stream/agent-mode flags, `session_hint`, `strict` and optional
  `workload`. Prompts, messages, tool arguments, session ids, headers and keys
  are excluded.

All Phase 3 items from this plan are landed.

## Phase 4 — Free-mode economy and caller control

Goal: show what free mode saved, let callers steer it, and let users share
access safely.

First slice (landed):

- Persistent free usage ledger under `state_dir()/free-usage.json`: lifetime
  requests and input/output/cache/reasoning tokens per upstream, atomic private
  writes, and a corrupt or missing file reads as zero. Each successful free
  dispatch records through `store_free_last_route`.
- Estimated savings use the named baseline `anthropic/claude-sonnet-4-6` list
  price from `ModelPricing::SONNET`. Exposed in TUI `/stats`, slash `/stats`,
  `clawde stats summary`, and gateway `/status` (`free_usage`).

Second slice (landed):

- Gateway routing hints on `POST /v1/chat/completions` and `POST /v1/responses`,
  read from three optional headers: `X-Clawde-Session-Id` (opaque session id,
  hashed with a domain tag in the free router's in-memory sticky table; it wins
  over the first-user-message hash so a session stays on its last successful
  `(upstream, model)` pair across different prompts), `X-Clawde-Workload`
  (`planning`, `coding`, `review`, `debug`, `vision`, `general`; `planning`
  maps to `TaskType::Planning`, `coding` to `CodeGeneration`, `review` and
  `debug` to `Reasoning`, `vision` and `general` keep keyword classification),
  and `X-Clawde-Strict` (boolean; requires a pinned free model such as
  `free/<upstream>/<model>`, uses only that upstream and canonical wire model,
  and disables cross-upstream rate-limit recovery; same-upstream retries stay).
  Invalid values return 400 before dispatch. `ProviderRequest` carries a typed
  `routing_hints` field. Strict routing now also works on the non-streaming
  free path. The `free/fast`, `free/quality` and `free/spread` model aliases
  were already reachable over HTTP.

Third slice (landed):

- `clawde stats --json` and slash `/stats --json` include a top-level
  `free_usage` snapshot (baseline, lifetime totals, estimated savings and
  per-upstream rows). Bare `/stats` still opens the interactive dialog.
- The TUI footer shows a compact `free saved $X` pill in free mode once the
  ledger has positive savings. The snapshot is cached on `App` and refreshed at
  startup, on provider rebuilds, after completed turns, and when `/stats`
  opens, so the render path never reads `free-usage.json` per frame.

Fourth slice (landed):

- `FreeUpstream` carries `training_policy` (`no-training`,
  `free-tier-trains`, `configurable`, `local`), `privacy_source` (official
  terms URL) and `privacy_verified` (ISO date) for all 9 catalog rows, with a
  catalog test that requires an HTTPS source and a dated check and locks the
  current policy assignment (checked 2026-12-15).
- Opt-in `providers.free.options.routing.privacy_filter` (`off` default,
  `no-training`) is a hard filter in every free route plan, including strict,
  pinned, presets and task preferences, and runs before dispatch and the
  capability gate. Gateway requests can add `X-Clawde-Privacy: no-training`;
  the hint can tighten a configured filter but cannot turn it off. Invalid
  header values return 400 before dispatch.
- An all-excluded plan returns a reason naming each excluded upstream and its
  policy, and exhaustion suggestions pick only from allowed upstreams. The
  policy is shown in the TUI `/model` picker, Alt+J/K free-model popup,
  `/ctx-viz`, CLI `/status`, and gateway `/status` (`free_upstreams`,
  `privacy_filters`, with source and verified date).

Audit fixes (landed):

- Gateway overflow compaction now carries the active request's `strict_route`
  and `routing_hints` into the summariser request, so `X-Clawde-Strict` and
  `X-Clawde-Privacy: no-training` survive compaction.
- Streaming hedging selects only upstreams that pass the same hard gates as
  the plan (disabled list, effective privacy filter, request capabilities and
  context budget) and sends the hedge target's planned model; when the hedge
  wins, attribution and usage switch to the hedge upstream.
- Free usage ledger recording now holds the cross-process file lock across the
  read-modify-write, so concurrent processes cannot lose an update.

Fifth slice (landed):

- Scoped gateway virtual keys in `gateway.virtualKeys`: each key has an
  optional `name`, an `allowedModels` allowlist (empty allows all; a trailing
  `*` matches a prefix), optional per-key `rpm` / `tpm` caps that override the
  gateway defaults (same token buckets: estimate reserved up front, actual
  usage reconciled on completion), and an optional RFC 3339 `expiresAt`.
  Disallowed models return 403 `permission_error` before rate-limit accounting
  or provider dispatch; expired keys return 401. Scoped keys cannot read
  `/status` or `/metrics`, and `/v1/models` / `/v1/models/{id}` hide models
  outside their allowlist. Invalid entries fail startup, and a virtual key
  cannot duplicate an unrestricted key.

All Phase 4 items from this plan are landed.

## Phase 5 — Donor merges from OpenCodeRust and IronCode

Goal: port the useful editor/tooling pieces without their runtimes.

First slice (landed):

- `apply_patch` now accepts the `*** Begin Patch` header format with Add File,
  Update File, Move to and Delete File operations, plus unified-diff add/delete
  via `/dev/null`. `dry_run` validates all operations without writing. Add and
  move create missing parent directories, deletion records rollback history,
  and CRLF preservation and atomic writes remain intact.
- `FileEditTool` now matches exact text first, then tries fallback strategies
  (indentation-flexible, line-trimmed, block-anchor, whitespace-normalized,
  escape-normalized, trimmed-boundary, context-aware). More than one candidate
  without `replace_all` fails and names the candidate lines; `replace_all`
  replaces every fuzzy candidate and reports `multi-occurrence`. The strategy
  is reported in the success message and metadata, and writes keep the existing
  line-ending preservation and formatter hook.
- `clawde_core::watcher` adds a debounced `notify` watcher with ignore globs
  and broadcast batches. `ContextRefreshTracker` starts it lazily on the first
  tracked file, drains matching batches before each turn, and keeps mtime
  polling as the fallback when the watcher cannot start.

Second slice (landed):

- `core::lsp` adds `type_definition`, `implementation`, `completion`,
  `workspace_symbol`, `rename`, `prepare_call_hierarchy`, `incoming_calls` and
  `outgoing_calls`, with LocationLink, CompletionList and call-hierarchy
  response shaping and 1-based positions at the public API edge.
- `LspManager::touch_file(path, wait)` re-reads an edited file and sends
  `didOpen`/`didChange` to an already-running server (tracking document
  versions) without spawning one. `FileEditTool` and `ApplyPatchTool` touch
  successful writes; `diagnostics` waits briefly for `publishDiagnostics`.
- `seed_with_defaults` uses a built-in table adapted from IronCode (36 entries
  with extensions, commands, args and root markers; primary servers first,
  duplicate-extension entries skipped when an earlier server covers them),
  plus exact file-name routing for `Dockerfile`.
- `LspTool` exposes the new actions with `new_name` and `query` inputs. Donor
  MIT attribution for OpenCodeRust and IronCode is in the repository `NOTICE`
  and the `core::lsp` / `lsp_tool` headers.

Third slice (landed):

- `web_fetch` converts HTML to Markdown with `html2md`, strips
  `<script>`/`<style>` text, caps responses at 5 MB and returned text at
  100,000 characters, attaches image responses as image blocks, retries a
  Cloudflare challenge once, and appends a warning note when fetched text
  matches the injection phrase list. The old config-dir cache and model-side
  extraction are gone.
- `Grep` and `Glob` walk with `ignore::WalkBuilder` and filter globs with
  `globset`, skipping hidden files and `.gitignore`/`.ignore`/git-exclude paths
  instead of shelling out to `git check-ignore`.
- `CodeSearch` is a read-only tool behind the off-by-default `code_index`
  feature: IronCode tree-sitter symbol extraction (12 languages) plus a BM25
  index cached per process and keyed by root, with `top_k` and `refresh`
  inputs. `Grep` stays available for exact matches.
- `core::prompt_templates` adds six model-family buckets (Claude, GPT-5,
  OpenAI, Gemini, Trinity, General) selected from the turn's model id, with
  donor branding removed. `api::sampling` ports the per-model temperature /
  `top_p` / `top_k` table as a pure function used by the query loop and by
  every free-upstream dispatch; explicit request values win.
- `api::prompt_cache` splits the system prompt at
  `SYSTEM_PROMPT_DYNAMIC_BOUNDARY`: Anthropic-style providers send the
  cacheable prefix as a block with ephemeral `cache_control`, while OpenAI,
  Google, Bedrock, Copilot, Codex and the OpenAI-compatible paths strip the
  marker so it never reaches the wire.

All four ordered items from `docs/plans/merge-opencode-rust-and-ironcode.md`
landed in the third slice. Every direct donor port keeps the MIT notice and
rewrites donor `unwrap`/`expect` paths to `Result`. The `apply_patch` header
support was written from the format spec and copies no donor code.

Request-shape follow-ups from the merge study §10 (landed):

- One prompt assembly path: `cli/src/main.rs` passes git status, platform,
  AGENTS.md and date through `QueryConfig::session_context`; the query loop
  owns the single system prompt and `system_prompt.txt` is removed.
- Core tool set by default: `tools::CORE_TOOL_NAMES` (15 tools) is sent first;
  other built-ins are deferred behind `ToolSearch` and activated for later
  turns by `query::tool_discovery`. `config.deferAdvancedTools: false` sends
  every configured tool.
- Truncation priority: `openai_compat` drops old history, then `<memory>`, then
  the optional tool-use guidelines, and never cuts the system prompt tail.
- Per-file instructions: `Read` adds nested `AGENTS.md` files below the
  working directory once per session per file.
- Short mode reminders: mode presets, persona decision knobs and Plan Mode
  guidance are one compact `<system-reminder>` message inserted when the
  posture changes (`query::mode_reminder`).

## Verification policy

- No live Groq checks.
- Unit tests stay on scratch state and loopback mocks.
- Each slice runs the smallest crate check/test and clippy for touched crates;
  workspace checks run before handoff.
