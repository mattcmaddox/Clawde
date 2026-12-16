# Research notes: what Clawde should take from six free routers, OpenCodeRust and IronCode

Status: research notes. Implementation plan and landed slices live in
`docs/plans/clawde-improvement-phases.md`. Source reading done 2026-12-14/15
on shallow clones in `/tmp/router-survey/repos/` and `/tmp/merge-research/`.
The donor half refines `docs/plans/merge-opencode-rust-and-ironcode.md`; this
file adds source locations and priorities, it does not replace that plan.

## Top 6 (rank order)

| Rank | Project | Language | Licence | Size / shape |
|---:|---|---|---|---|
| 1 | `kaiser-data/free-llm-proxy-router` | Go | MIT | Per-model quota engine, classifier, quirks table, 13 strategies |
| 2 | `Devansh-365/freellm` | TypeScript | MIT | Gateway + dashboard, privacy filter, virtual keys, retry advice |
| 3 | `shihabshahrier/freelm` | Python | MIT | Key state machine, hedged attempts, Anthropic/Responses compat |
| 4 | `Shaf2665/Hermes-router` | Python | MIT | Sessions, reasoning policy, context policy, usage ledger |
| 5 | `Shaivpidadi/FreeRideV3` | Python | MIT | Shared cooldown, model health, Smart routing, remote catalog |
| 6 | `0xZr/freeLLMPool` | Python | MIT | Conformance canaries, learned limits, capability routing, readiness |

All six are MIT, same as the donors. Copying code is allowed with the MIT
notice, copyright and commit recorded in `NOTICE` and the file header. Ideas
and table data are free to reuse. None of these are Rust; every port is a
rewrite in Clawde's crates, not a dependency add. Do not adopt their Python
or Node runtimes, dashboards or account-pooling.

## 1. `free-llm-proxy-router`

Best source of router invariants. Read `pkg/proxy/` and `pkg/ratelimit/`.

| Take | Where it lives | Why it matters | Clawde target |
|---|---|---|---|
| Per-model RPM/RPD counters with atomic `Reserve`, release on failure, snapshot to disk | `pkg/ratelimit/tracker.go`, `gemini.go`, `persistence.go` | Clawde has `KeyRing` cooldowns but no request budget. A 429 learns after the fact; a reserve counter prevents it. Gemini's 4D quota (RPM/TPM/RPD/IPM) is the model for per-upstream dimensions. | `crates/core/src/key_ring.rs` (add budget fields), `free/capacity.rs` |
| Cooldown scope is explicit: model, `(provider,model)`, all-models daily quota, or provider | `pkg/proxy/fallback.go`, `quirks.go` | Clawde's `KeyRing` has `cooldown_model`, but the scope is only per-upstream profile. "This model is capped today" must not bench the key for other models, and "key is dead" must. | `key_ring.rs`, `provider-cooldown-profiles.json` |
| Failure classifier table: model-specific 400, consent/moderation/credit 403, empty 200, `finish_reason=length` | `pkg/proxy/classify.go` | Clawde's `should_fallback` falls through on almost everything; it cannot tell "bad key", "bad model", "bad prompt", "provider is busy". | `crates/api/src/providers/free/impls.rs` `should_fallback`, `crates/api/src/time_extract.rs` |
| Provider quirks table: Cerebras token spacing + preemptive slowdown, OpenRouter `models[]` native fallback | `pkg/proxy/quirks.go` | Upstream-specific workarounds as data, not `if provider ==` branches. | `crates/api/src/providers/openai_compat.rs` per-provider hooks |
| First-token timeout, restarted by reasoning chunks | `pkg/proxy/fallback.go` | A long think is not a hung request; Clawde currently relies on the overall request timeout. | `free/impls.rs` stream timeout, `api/src/providers/mod.rs` |
| Probe refusal returns the last request rejection, not 503 | `pkg/proxy/fallback.go` | Users should see why every upstream refused (the real 4xx), not a generic "no provider". | `free/impls.rs` error return |
| Response cache bounded by bytes; skips tools, `temperature>0`, reasoning; never caches truncated replies | `pkg/proxy/cache.go` | Safe cache policy. Clawde has no router response cache; if one is added, take this rule set verbatim. | new in `free/`, off by default |
| Strategy filter by context fit and tool calling | `pkg/strategy/filter.go` | Drop ineligible upstreams before ranking, not during fallback. | `free/impls.rs` `attempt_plan` |
| Reliability EMA below 50% triggers cooldown | `pkg/proxy/fallback.go` | Learned unreliability beyond a single 429. | `key_ring.rs`, health poller |
| Catalog fields `MaxModelsPerProvider`, blocklist, staleness, reverification; headers doc scan | `pkg/catalog/catalog.go`, `docs/` provider scans | Freshness checks belong in the catalog data, not code. | `free/catalog.rs` (add a data check test) |

## 2. `freellm` (Devansh)

Strongest on gateway UX, privacy and client-facing keys.

| Take | Where it lives | Why it matters | Clawde target |
|---|---|---|---|
| Structured 429 body: per-provider key counts, circuit state, suggested model, wait time | `apps/gateway/src/routing/retry-advice.ts` | A rate-limited user gets an actionable reply ("try X in 42s") instead of "429". | `crates/gateway`, `free/impls.rs` error display |
| Clamp `Retry-After` to 1 s - 10 min | `apps/gateway/src/routing/retry-after.ts` | Upstreams send absurd values (0, days). Clamp once, centrally. | `crates/api/src/time_extract.rs` |
| Strict mode header + upstream-error classifier for provider-scoped 4xx | `routing/strict.ts`, `routing/upstream-errors.ts` | Lets a caller say "do not silently switch model" and distinguishes bad-key vs bad-request 4xx. | gateway request parsing, `failover.rs` / `free/impls.rs` |
| Privacy posture filter, `X-FreeLLM-Privacy: no-training`, dated verification | `routing/privacy.ts` | Clawde sends code to free tiers; model metadata should carry a training/privacy note and a date. | `free/catalog.rs` metadata, `/status`, docs |
| Model discovery: lazy TTL 6 h, merge seed list, drop by price, retirement, modality, capability | `providers/model-discovery.ts` | Clawde has live discovery only for some providers and no shared merge policy. | `free/discovery.rs`, `crates/api/src/model_registry.rs` |
| Virtual sub-keys: rolling 24 h request/token caps, model allowlist, expiry, masked status | `features/virtual-keys.ts` | This is the gateway multi-tenant feature Clawde lacks. Useful for Cat Chat guests and shared gateways. | `key_ring.rs` / gateway auth, later phase |
| Browser HMAC tokens with origin binding and 900 s TTL | `features/browser-tokens.ts` | Short-lived browser access without exposing the real key. | gateway auth |
| Cache key covers every response-shaping field | `routing/cache.ts` | Any future cache must include model, tools, schema, temperature, system prompt. | reuse with #1 cache rule |
| Secret redaction in error text | `errors/index.ts` | Never echo a key in a 429 or upstream error body. Clawde already has redaction helpers; take the test cases. | `api` error formatting |
| Synthetic rolling-24 h usage tracker | `features/` usage | Local usage view even when the provider reports nothing. | `usage_store` work below |

## 3. `freelm` (shihabshahrier)

Best pure key/attempt engine and client compatibility layer.

| Take | Where it lives | Why it matters | Clawde target |
|---|---|---|---|
| Per-key/model state: token bucket RPM, RPD with refund on failure, circuit breaker, per-key and provider-wide model benches, disabled-key TTL | `src/freelm/_keys.py`, `_engine.py` | Combines cooldown scope and request budget in one small state machine. Refund on failure is the detail Clawde misses. | `key_ring.rs` |
| Persistent state keyed by `sha256(key)[:12]`, atomic unique temp file | `_state.py` | Clawde persists key state by key suffix; a hash is safer for logs and exports. Atomic temp write avoids torn files. | `key_ring.rs` persistence |
| Breadth-first interleave: every provider's best model before any provider's second model | `strategy.py` | Prevents draining one provider's whole model list while others are healthy. | `free/impls.rs` `attempt_plan` |
| Hedged parallel attempts with adaptively learned latency (EWMA) | `_engine.py` | Slow-but-alive head upstream should not block when another is fast; needs cancellation. | `free/impls.rs`, only if latency data shows wins |
| `NoProvidersAvailable` lists each provider's status and reason | `_engine.py` | Same user-facing goal as #1's last-rejection rule. | `free/impls.rs`, gateway |
| `doctor`: parallel live key checks with per-key fix hints | CLI command | Matches the known Clawde gap: no `/keys doctor`. | `crates/commands/src/keys.rs` |
| `/v1/messages` and `/v1/responses` translators; `claude`/`codex` launchers that strip provider keys from the child env | `server.py`, `anthropic_compat.rs`, `responses_compat.rs`, `claude_code.py`, `codex_cli.py` | Clawde gateway already has `/v1/responses`; the launcher env-scrubbing is the part to copy if Clawde adds a "run Claude Code through me" command. | gateway routes, new launcher check |
| Discovery capability inheritance from built-ins when the catalog is silent; drop tool-only decoders and non-chat models; disk cache TTL | discovery modules | Stops the picker offering embedding or non-chat models. | `free/discovery.rs` |
| Quota-aware and latency strategies; `wait` until the next key frees | `strategy.py`, `_engine.py` | Queueing beats failing when the caller can wait. | later, config-gated |

## 4. `Hermes-router`

Strongest on sessions, reasoning control and budget integrity. Several ideas
already exist in Clawde; take the missing guards, not a second implementation.

Use Hermes for design ideas only, not for free-provider facts. Its
`documentation/free-model-rankings.md` was last verified 2026-07-31 and still
labels GitHub Models, Mistral, SambaNova, Cohere trial and OpenCode Zen as free;
Clawde retired GitHub Models, Mistral, SambaNova and Cohere (OpenCode Zen was
never free here: it is client-locked and stays a paid Console provider). Its 65
presets were reviewed 2026-11-03 and carry many "verify" labels. Section 10
compares the provider facts of all six projects.

| Take | Where it lives | Why it matters | Clawde target |
|---|---|---|---|
| Reasoning policy engine: verified adapters per provider/model, precedence header > native > model > provider > global, strict incompatibility checks, budget vs output check, strip private reasoning from output, refuse native private history | `reasoning_policy.py`, `documentation/reasoning.md` | Clawde has an effort picker and a spec (`reasoning-improvements-spec.md`) but still enables Medium thinking by default for many models and lacks precedence checks. | `crates/query`, `crates/api/src/providers/reasoning_depth.rs` and request params |
| Confirmed context/output limits policy with client config revision, no guessing from model names, 8K reserve | `context_policy.py` | Never infer a limit from a model name; record where the number came from. | `crates/api/src/model_registry.rs`, `free/catalog.rs` |
| Extractive summary checkpoints (select quotes from history) | `session_summary.py` | Cheap deterministic summary for compaction; complements Clawde's LLM compaction. | `crates/query` compaction |
| Durable admission ledger: reserve then settle, pending charge survives restart | `usage_store.py` | Clawde has no local usage ledger. Prevents double-spend across crash/restart and powers per-key daily caps. | new `crates/core/src/usage_store.rs` |
| Per-key RPM, requests/day, tokens/day, cost caps | same | Daily windows exist for only 3 upstreams in Clawde; a local ledger covers the rest. | `key_ring.rs` + ledger |
| Managed SQLite sessions: idempotency keys, pending/committed turns, per-key quotas, streaming event protocol, tool-result validation | `session_store.py`, `session_api.py` | Clawde has JSONL sessions with branching; do not replace them. Take idempotency and pending/committed turn semantics for the gateway. | `crates/gateway`, session store hooks |
| Private tool continuation vault: single-use opaque call IDs with TTL and byte bounds | `tool_continuation.py` | Gateway can keep a model's tool call state server-side instead of trusting the client to replay it. | `crates/gateway` |
| Live model enable switch persisted atomically | model admin code | Disable one flaky model without editing settings. | `/keys` / model admin |
| Capability probing for tools/vision/reasoning | model probes | Data-driven routing instead of hand flags. | `free/discovery.rs` |
| Fallback ladder across free providers before reporting failure | routing code | Clawde's `free/auto` already does this; compare tests only. | no port |

## 5. `FreeRideV3`

Strongest on cooldown sharing, model health and operator diagnostics.

| Take | Where it lives | Why it matters | Clawde target |
|---|---|---|---|
| One shared failover walk for chat, Anthropic, Responses, Gemini and embeddings | `freeride/core/failover.py` | Clawde's failover lives in `FreeProvider`; other routes (gateway, embeddings) must use the same walk or drift. | extract a shared failover helper in `api` |
| Cooldown file shared by gateway, CLI and watcher; hashed key IDs; re-read under lock before each mutation | `freeride/core/cooldown.py` | If two Clawde processes share credentials, one benching a key must be seen by the other. Hashed IDs keep the file safe to inspect. | `key_ring.rs` persistence |
| `restricted` model scope benches `(provider, model)`, not the key | `cooldown.py`, config | Same scope rule as #1, expressed per cooldown entry. | `key_ring.rs` |
| Persisted model health audit; live failure demotes a model for 10 min | `freeride/core/model_health.py` | A model that 404s or repeatedly 400s should drop out of the plan even when the key is healthy. | `free/impls.rs`, `free/catalog.rs` |
| Smart routing ranks failover headroom, popularity and promo lanes | `freeride/core/smart_routing.py` | Better order than Clawde's keyword task classifier for `free/auto`. | `free/task_classifier.rs` |
| Remote catalog: lists broken models and expiring promos with a 12 h safety margin | `freeride/core/remote_catalog.py`, `docs/providers/promos.md` | Promo expiry should be data with a margin, not a calendar comment in code. | `free/catalog.rs` data + fetch cache |
| Structured 503 with tried list, key counts, `retry_after` and a suggestion | `failover.py` | Same as #1/#2: actionable exhaustion errors. | `free/impls.rs` error type, gateway |
| JSONL event log; CLI `audit-models`, `bench`, `keys`, `doctor`, `reload` | CLI | Operator tooling. `/keys doctor` is the first missing piece in Clawde. | `crates/commands/src/keys.rs` |
| Spec-driven provider table with conformance tests; force-provider header | provider table / server | Data-shaped provider entries, locked by tests. | `free/catalog.rs` tests |
| Gemini thought signatures; buffer the first stream chunk | provider modules | Protocol correctness on Gemini 3 and stream error detection. | `crates/api/src/providers/google.rs`, SSE handling |

## 6. `freeLLMPool`

Strongest on protocol verification and learned limits.

| Take | Where it lives | Why it matters | Clawde target |
|---|---|---|---|
| Protocol conformance canaries per target: chat, streaming, tools, JSON, schema, vision, Responses, Anthropic; sanitized verdicts tied to adapter + base URL fingerprint so a change invalidates the result | `src/freellmpool/conformance.py` | Clawde's health poller only checks "does the key work" mostly via models GET. A canary proves the surface Clawde needs (tools, streaming) actually works, and base-URL changes re-probe. | `crates/api/src/health_poller.rs` |
| Capability-grounded quality routing from LMArena/Aider/AA percentiles with an asymmetric fit penalty | `src/freellmpool/capability.py` | Choose models by measured quality and task fit, not popularity alone. | `free/` ranking |
| Learned context limits from provider error text with TTL; no truncation | `src/freellmpool/context.py`, `router.py` | Fixes the `max_total_tokens` chop: learn the real cap and trim lower-priority sections, never the system prompt tail. | `openai_compat.rs`, `model_registry.rs` |
| Persistent route health with provider-wide keys and half-open probe leases | `src/freellmpool/route_health.py` | Circuit breaker with one probe at a time when recovering; avoids a thundering herd on a just-recovered upstream. | `key_ring.rs` / health poller |
| Cross-process quota file with flock, unique temp file, batched writes | `src/freellmpool/quota.py` | Safe multi-process RPM/RPD/TPM counters. | with #1 tracker |
| Readiness snapshot API | `src/freellmpool/readiness.py` | `/status` should say which upstreams are ready, cooling or unconfigured. | gateway `/status`, `/keys` |
| Key inventory metadata with secret redaction and 0600 file writes | `src/freellmpool/key_inventory.py` | Safe export/import of key metadata. | `crates/core/src/auth_store.rs` |
| Recipe/role panels, jobs JSONL replayable queue, tokenmax fan-out, MCP server | various | Optional surfaces. Only the replayable jobs queue has a clear Clawde use (background tasks). | later, only with a consumer |

Note: freeLLMPool's last commit (2026-10-07) is older than the other five
(2026-12-08..15). Its patterns are still sound; check for stale model ids
before taking any catalog data.

## 7. Top priorities across the six

Shared gaps where several projects agree, ranked by value to Clawde:

1. **Cooldown scope + request budgets in `KeyRing`** (#1, #3, #5). Add model vs
   provider scope, per-model RPM/RPD, refund on failed attempt, atomic
   persistence, shared cooldown file across processes. This is the core router
   weakness.
2. **Error taxonomy and exhaustion replies** (#1, #2, #3, #5). Classify 4xx by
   cause (bad key, bad model, bad request, quota), clamp `Retry-After`, and
   return the last real rejection plus a structured "tried / wait / try this
   model" body. Touches `should_fallback`, `time_extract.rs`, gateway.
3. **`/keys doctor` + readiness `/status` + persisted model health** (#3, #4,
   #5). Live parallel key checks with fix hints, model health demotion, and a
   readiness snapshot. First user-visible win.
4. **Catalog metadata and learned limits** (#1, #2, #4, #5). Daily windows for
   every upstream, verified privacy/training note with date, promo expiry data,
   model health bad list, confirmed context/output limits with source, learned
   limits from provider errors; stop trimming the system prompt tail.
5. **Reasoning policy and context limits** (#4). Precedence table, strict
   incompatibility checks, output-vs-budget check, private reasoning strip,
   8K reserve. Feeds the existing reasoning spec.
6. **Request-shape fix driven by learned limits** (#6 and both donors): no
   `max_total_tokens` chop; keep the core prompt and current task.

Do not take:

- Any second runtime (Node, Python), dashboard, or proxy server.
- Account pooling, consumer-login reuse, or shared free accounts.
- A response cache in front of the agent loop unless it is off by default and
  follows the tool/temperature/reasoning/truncation exclusion rules.
- Hedged parallel attempts (costs twice the quota; only after latency data
  shows a real win).
- Their session stores as replacements for Clawde's JSONL sessions; take the
  ledger and idempotency semantics only.

## 8. Donors: OpenCodeRust and IronCode

The full matrix, drop list, conflicts and phased plan are in
`docs/plans/merge-opencode-rust-and-ironcode.md`. Additions from this pass:

### OpenCodeRust (`ChrisFeldmeier/OpenCodeRust`, MIT, Rust)

Take, in this order:

1. `edit/replacers.rs` `CompositeReplacer`: 9 matching strategies, exact
   match first, ambiguity must fail with the candidate list. Target:
   `tools/src/file_edit.rs`, keep EOL preservation and formatter hook.
2. `apply_patch.rs`: add, update, delete, move. Target:
   `tools/src/apply_patch.rs`, keep `dry_run` and the tool name.
3. `opencode-watcher`: notify + broadcast + debounce + ignore globs.
   Target: new `core/src/watcher.rs`; keep `context_refresh.rs` polling as
   fallback.
4. `opencode-lsp` extra methods (rename, typeDefinition, implementation,
   completion, workspace/symbol, call hierarchy) and `touch_file(path, wait)`
   after edits. Target: `core/src/lsp.rs`, `tools/src/lsp_tool.rs`.
5. `webfetch.rs`: `html2md` Markdown, image attachment, retry, 5 MB cap.
   Target: `tools/src/web_fetch.rs`; delete `strip_html` + the hidden LLM
   extraction call and the `config_dir()` cache.
6. Prompt work already listed in §10 of the donor plan: one template per
   model family (`prompt_templates/`), per-model sampling table
   (`transform.rs`), boundary handling (`apply_caching` splits for Anthropic
   `cache_control`, strip for everyone else), `inject_instruction_prompt` on
   file read, short reminders instead of repeated system-prompt blocks.
7. Gateway session routes (`routes.rs`: `/event` SSE, `/session`, `/file`,
   `/find`, `/permission`) shaped like OPR's, behind Clawde's bearer auth and
   loopback read gate. Do not port OPR's TUI, provider crate or session loop.

### IronCode (`KSD-CO/IronCode`, MIT, TypeScript + Rust cdylib)

Take the algorithm/data modules only; do not take the FFI layer, the TS
runtime, `git2` or the GRL permission engine.

1. `src/lsp/server.ts` server table: ~28 servers with id, extensions,
   command, root markers. Target: `core/src/lsp.rs` `seed_with_defaults`
   (currently 4).
2. `native/tool/src/bm25.rs` + `indexer.rs` + `codesearch`: local BM25 over
   tree-sitter symbols for 13 languages, incremental add/update/remove from
   the watcher. Target: new `code_index` feature-gated module, one read-only
   tool; `Grep` stays the exact path. Rewrite FFI as a Rust API and remove
   every `unwrap` to `Result`.
3. `grep.rs` / `glob.rs` pattern: `ignore::WalkBuilder` + `globset` in place
   of `git check-ignore` subprocess calls in `tools/src/grep_tool.rs` and
   `tools/src/glob_tool.rs`. Keep permission checks, limits, mtime sort.
4. `edit.rs`: same 9 strategies as OPR as plain functions; use only if OPR's
   trait shape does not fit. Do not port both.
5. Skill content: port 4-6 `SKILL.md` files (`verify`, `code-review`,
   `security-review`, `tdd`) into `bundled_skills.rs` with attribution.
6. Prompt-injection blocklist (`prompt-injection-blocker.ts`) is 4 substring
   checks. Add it only as a warning note in `web_fetch`, never described as a
   security boundary.
7. `portable-pty` terminal sessions: Clawde already runs a real PTY with risk
   classification; no port.
8. Temporary takes if a comparison is wanted: its prompt/sampling table
   (`ProviderTransform`) duplicates OPR's; use OPR as the source.

### Donor checks that apply to every port

- Add the MIT notice, repo URL and commit to `NOTICE` and file headers.
- Rewrite `unwrap`/`expect` paths to `Result`; OPR has 292 `unwrap()` and 127
  `expect()`, IronCode native has 214 `unwrap()`.
- New feature names must gate code or the feature-gate scan fails; new
  workspace members need `[lints] workspace = true`.
- New file writes need `flush()` if tokio; new env-mutating tests need the
  crate `ENV_LOCK`; tests must stay in scratch homes.
- Do not use Groq for any live check. Use a pinned non-Groq model or a
  loopback mock.

## 9. New free-mode features (second pass, 2026-12-15)

Second pass after reading Clawde's current free provider. Clawde already has:
per-upstream `/models` and models.dev discovery, liveness probes, a health
poller, header and local-quota capacity demotion (`capacity.rs`), a five-value
`RoutingStrategy` (Auto/TaskBased, Sequential, RandomFailover, LatencyBased),
task preferences, latency and success-rate ordering, a circuit breaker (off by
default), first-byte timeout hedging, vision model substitution, model-family
routes, tool-dialect and capped-model demotion, quick-task lanes, key rotation
with model-scoped cooldowns, and strict route. The list below is what these
projects have that Clawde does not, or only partly has. Each entry names the
donor source, the Clawde target, and the new ability. Hermes is cited here for
design ideas only; its provider facts are stale (see section 10).

| # | New feature | Donor source | Clawde target | Value |
|---|---|---|---|---|
| 1 | Difficulty-matched model choice: score the request easy to hard, pick the weakest model that can do it, save strong models for hard work | freeLLMPool `capability.py` (`prompt_difficulty`, `model_capability`, `fit_penalty`, `capability_scores.json`), `router.py` quality mode; Hermes `documentation/routing.md` (difficulty 1-5 and capability rating 1-5, lowest sufficient tier); free-llm `pkg/models/classifier.go` (parameter count from model id, MoE aware) | New `crates/api/src/providers/free/capability.rs`; `task_classifier.rs`, `attempt_plan_task` | High: Clawde routes by task type only, not difficulty, and each upstream offers one default. Strong free quotas last longer and easy turns stop burning them. |
| 2 | Sticky session affinity for `free/auto`: try the provider/model that last succeeded for this session first, keep normal failover | Hermes `X-Hermes-Session-Affinity` in `documentation/routing.md` (prefers the model that most recently succeeded for that session) | `ProviderRequest` (no session field today), `FreeProvider` small LRU of session to `(upstream, model)` | High: a free/auto turn can switch models mid-session today, which breaks tool dialects and prompt cache. Sticky choice fixes that without losing fallback. |
| 3 | More routing presets and fair/spread mode: pick by model alias or header; equalize use across upstreams | FreeRide `core/model_router.py` (`free/fast/quality/coding/promo` presets via `freeride/<preset>` id); freeLLMPool `routing_modes.py` (`fair/fast/quality/agent/spread`) and `mode.py` (`wise`); freelm `strategy.py` (breadth-first: every provider's best model before a second model) | `RoutingStrategy` in `free/mod.rs`, `attempt_plan` arms, TUI picker and gateway aliases `free/fast`, `free/quality`, `free/spread` | High: `spread` or least-used ordering stretches limited free quotas across providers; `quality` gives a direct choice when task auto-pick is wrong. |
| 4 | Free usage ledger and estimated cost avoided: lifetime tokens and requests per upstream, saved amount against a named baseline | freeLLMPool `stats.py` (monotonic lifetime totals, compatible flat JSON, atomic write, corrupt file degrades to zero), `savings.py` (tokens times a named list price), `quota.py`; FreeRide `core/usage.py` (usage shape differs by OpenAI/Anthropic/Gemini); Hermes `usage_store.py` (reserve/settle) | New ledger under `state_dir()/free-usage.json`; `commands/src/stats.rs`, `/status`, footer | High as a user-facing free-mode feature. `/stats` has session tokens and cost at $0; it cannot show what free mode saved or how much quota was used today. |
| 5 | Capability conformance audit and broken-model quarantine: prove tools, streaming, JSON/schema, vision per model; demote a model that fails for a TTL | freeLLMPool `conformance.py` (canaries per surface, verdict tied to adapter plus base URL), `route_health.py` (half-open probe lease); FreeRide `core/model_health.py`, `audit-models` CLI, `core/remote_catalog.py` (broken list, promo expiry with margin); Hermes capability probing; free-llm `pkg/scan/prober.go` (1-token call) | `crates/api/src/health_poller.rs`, new `free/audit` command, liveness store in `free/mod.rs` | High: Clawde checks key validity and model gone, but not that the model still calls tools or streams. A model that lists but fails tools is demoted only after wasting turns. |
| 6 | Free routing hints on HTTP requests: workload, session affinity, iterative tool loop, strict no-fallback | Hermes `X-Hermes-Tool-Loop`, `X-Hermes-Session-Affinity`, `X-Hermes-Workload-Hint` (`planning/coding/review/debug/vision/general`); freellm `X-FreeLLM-Strict` (`routing/strict.ts`); FreeRide force-provider header | Gateway `/v1/chat/completions` and `/v1/responses`, `ProviderRequest.provider_options` or new optional fields | Medium-high: outside callers of the gateway can steer free routing without hard-coding provider names or editing settings. `strict_route` fields exist but are not reachable over HTTP. |
| 7 | Privacy and training-policy filter with a verified date | freellm `routing/privacy.ts` (`no-training`, `free-tier-trains`, `configurable`, `local`; `source_url`, `last_verified`; `X-FreeLLM-Privacy: no-training` filter) | `FreeUpstream` metadata in `free/catalog.rs`, routing filter setting, picker and `/status` display | Medium-high for code: free/auto can send source to a provider whose free tier trains on requests. The data must be checked against each provider's terms and dated, not guessed. |
| 8 | Scoped virtual keys for gateway and Cat Chat: rolling 24 h request and token caps, model allowlist, expiry, origin-bound short-lived browser token | freellm `features/virtual-keys.ts` (soft cap, in-memory rolling 24 h, max file 1 MB, key id pattern), `features/browser-tokens.ts` (HMAC, origin, 900 s TTL); Hermes application keys with a model allowlist | `crates/gateway` auth, backed by the ledger in item 4 | Medium: lets a user share `free/*` access without exposing a real provider key. Caps are soft limits, not billing. |
| 9 | Free router metrics and event log: Prometheus text endpoint, JSONL routing events, readiness snapshot | Hermes `documentation/monitoring.md` (`/metrics` counters by provider, breaker gauge, latency, tokens); freeLLMPool `observe.py` (event hook, hook failure cannot break a request), `readiness.py`; FreeRide `core/events.py` (JSONL) | `crates/gateway` `/metrics`, optional rotated JSONL under `state_dir()`, extend `/status` | Medium: operators see which upstream is ready, cooling or depleted and why. Never log prompts, keys or full key tails. |
| 10 | Time-decayed reliability and tier-gated ordering | free-llm `pkg/reliability/tracker.go` (EMA alpha 0.1; cooldown when rate under 50% after 5 calls); freeLLMPool `route_health.py` (half-open probe lease); FreeRide `smart_routing.py` (failover headroom, popularity, promo) | `LatencyState` and `preferred_order_key` in `free/impls.rs`; doc P3 in `docs/free-model-routing.md` is still open | Medium: fixes self-reinforcing success rates and stops a fast but weak model from outranking a strong one. Pair with item 1 so ordering starts inside a quality tier. |
| 11 | Budget-aware (wise) routing: reserve scarce quota for hard or tool turns, use plentiful or unmetered lanes for simple turns, pre-empt at a remaining-request floor | freeLLMPool `mode.py` (wise mode), `quota.py`; free-llm `strategy/small.go` (Cerebras remaining requests under 5 routes to Groq before the 429) | `free/capacity.rs` (thresholds today are 60/80/95% used and only 3 upstreams have local windows), `catalog.rs` `local_quota_for` | Medium: turns 1, 3 and 4 into one policy. Needs verified limit numbers per upstream first. |
| 12 | Embeddings failover endpoint | Hermes `documentation/routing.md` `/v1/embeddings` with failover; FreeRide embeddings translation and usage; freeLLMPool accounts embeddings quota | `crates/gateway` new route; configured providers only | Low-medium: a new gateway surface, not needed by the agent loop. Confirm a free embedding tier exists before calling it a free feature. |
| 13 | Opt-in local keyless lane in `free/auto` | freeLLMPool `local_runtime.py` (explicit loopback-only known list or one literal loopback URL, pin-only rows, no LAN scan, no credential read, reversible removal) | free chain assembly in `registry.rs` | Low-medium: Clawde has LM Studio and llama.cpp providers but `free/auto` only uses cloud free tiers. Must be off by default and must never scan the LAN or point Ollama at localhost (AGENTS rule). |

### Suggested order

1. **Sticky session affinity (#2)** and **routing presets plus spread (#3)** are small, pure plan changes with visible gains.
2. **Capability audit and quarantine (#5)** plus **time-decayed ordering (#10)** use the existing health poller and liveness store.
3. **Free usage ledger and savings (#4)** gives the TUI and `/status` the missing free-mode numbers.
4. **Difficulty-matched quality routing (#1) and wise mode (#11)** need a bundled, dated capability table and verified quota numbers.
5. **Gateway hints (#6)**, **privacy filter (#7)**, **virtual keys (#8)** and **metrics/events (#9)** are gateway and policy features.

### Do not take

- Automatic signup, account pooling, or consumer-login reuse to add free quota.
- The donors' Python or Node runtimes, dashboards, proxies, or VS Code extensions.
- A second session store or config format. Use `state_dir()` JSON with atomic
  writes and hashed key IDs.
- Response caching by default: freeLLMPool and Hermes cache whole answers, but
  an agent session needs the cache rules in section 1 (no tools, no
  temperature over 0, no reasoning, never cache a cut reply).
- Any live test on Groq. Use a pinned non-Groq upstream or a loopback mock.

## 10. Free providers cited by the six projects (2026-12-15)

Hermes-router was cited often in section 9 because it has the most detailed
session, reasoning and budget designs, not because its free list is good. It is
the weakest provider source of the six. Clawde never had a Hermes upstream or
model in its history: the only Hermes mentions in the repo are the Qwen/Hermes
tool-call dialect scanner, a local-model suggestion (Hermes 3), and two
NousResearch/hermes-agent issue references in the reasoning spec. What Clawde
did drop is GitHub Models (2026-07-30), Hugging Face, Cohere, Mistral
(2026-10-05) and SambaNova (2026-10-11); OpenCode Zen left the free catalog on
purpose because its free models only answer the OpenCode client, and it stayed
as a paid Console provider.

This section lists only options that an active project checked as a free tier,
with the date of the check. Monthly credits, one-time credits, card-gated
trials and names that appear without a free check are left out. "Do not add"
means "do not add to `FREE_CATALOG`" (the free chain), not "never support in
Clawde": paid provider support is a separate decision. Clawde has no Mistral,
SambaNova, Hugging Face, Cohere, Pollinations or GitHub Models provider today.
It already has paid/trial provider factories for Cerebras and OVHcloud, and
OpenCode Zen is its paid Console provider.

Current `FREE_CATALOG`: github-copilot, poolside, nvidia, google, cloudflare,
groq, cline, zai, openrouter (9). The audit below started from the old
10-row list that still included cerebras; Phase 1 removed it.

### How fresh each project's provider data is

| Project | Provider data date | What it says | Trust level |
|---|---|---|---|
| `free-llm-proxy-router` | 2026-12-15 catalog scan | 15 free providers; 5 credit-only providers left out here. Scans provider model APIs weekly | Newest source for model ids and context. Its free list still includes Mistral, Hugging Face and Cerebras rows from older trial/paid checks |
| `freellm` | 2026-12-05/06 audit and provider checks | Removed GitHub Models, Mistral and Cerebras; 10 providers including local Ollama (Gemini, Groq, NIM, Cloudflare, Amazon Nova, OpenRouter, Z.ai, Requesty, Kilo) | Best source for "no longer free"; provider caps and defaults checked 2026-12-05/06 |
| `freelm` | 2026-12-07 live check | Free list with warnings: marks Cerebras and Mistral no longer free, Cohere trial only; keeps Requesty, NVIDIA, Kilo and OVH keyless | Live-checked with real keys on 2026-12-07; most honest about provider warnings |
| `FreeRideV3` | 2026-10-16 page audit + live key check | Rejection buckets with cards, ToS, limits and skip reasons; live check retired gemini-2.x for new users and SambaNova 402 | Best for rejection reasons and keyless risks; older than freellm/freelm on model ids |
| `freeLLMPool` | 2026-10-07 last commit | Older provider table, includes stale/free trial rows | Do not use for current model ids; use only for router design ideas |
| `Hermes-router` | presets 2026-11-03, rankings 2026-07-31 | 65 API-key presets, many paid/trial; free rankings list retired or client-locked services | Do not use for provider facts |

### Free providers cited by the active projects that Clawde does not have

Count = how many of the six cite it. Each free fact names the project and the
date of its check.

| Provider | Cited by | Free fact (dated) | Verdict |
|---|---:|---|---|
| Requesty | 6 | Four zero-price models (Nemotron 3.5 Lightning, Nemotron 3 Ultra, Nemotron 3 Nano Omni, Gemma 4 31B), 20 req/min, 200 req/day; tools; may train on prompts (freellm 2026-12-06, freelm live 2026-12-07) | Best add; verify base URL and training flag |
| Kilo Gateway | 6 | Keyless; 14 free models on 2026-12-06 (`kilo-auto/free` and Nemotron rows); 200 req/hour per IP; every free model may train on prompts (freellm 2026-12-06, freelm 2026-12-07, FreeRide 2026-10-16). Clients disagree on the base URL (`api.kilo.ai/api/gateway` vs `ai-gateway.kilo.ai/api/v1`) | Good opt-in add; needs a keyless path |
| OVHcloud AI Endpoints | 5 | Anonymous keyless; 2 req/min per IP per model; 22 scanned models on 2026-12-15 incl. gpt-oss-120b/20b and Qwen3.8-27B; keyed tier is pay-as-you-go (FreeRide 2026-10-16, freelm 2026-12-07) | Last-resort opt-in only; needs a keyless path |
| LLM7 | 4 | Free token: 60 req/min, 250 req/hour, 100K tokens per 24h; only the `turbo` tier is free, `pro` rows answer 402; free-tier tools not confirmed (FreeRide 2026-10-16/23, proxy-router 2026-12-15 lists 78 models) | Good add; small quota |
| Ollama Cloud | 4 | Free plan: 1 concurrent request, seven starter models (gpt-oss 20b/120b, Nemotron 3 nano/super/ultra, beam, gemma4:31b) live-tested 2026-10-16; other models answer 402; monthly starter usage (FreeRide 2026-10-16) | Optional; probe the starter list |
| Routeway | 3 | `:free` models, 200 req/day, 1 concurrent; six free Gemma ids in the 2026-12-15 scan; Cloudflare rejects non-browser user agents (1010) (FreeRide 2026-10-16) | Verify before adding |
| ModelScope | 3 | ~500 req/day per model, 2,000/day total; needs PRC real-name verification (FreeRide 2026-10-16, freeLLMPool 2026-07-19) | Skip unless the user has a qualifying account |
| Api.airforce | 2 | Free plan 1 RPM, 1,000 req/day; 21 models in 2026-11-22 scan (FreeRide 2026-10-16) | Verify before adding |
| xKiro | 2 | 500K tokens/day; 51 free-tier ids with tools, live-tested 2026-10-16 (FreeRide 2026-10-16) | Verify before adding |
| LongCat | 2 | Daily free quota (amount unpublished; third-party 500K/day), 1M context, overseas email signup (FreeRide 2026-10-16) | Verify before adding |
| UnoRouter | 1 | 102 free models in the 2026-12-15 scan; 1 req/min per free model per user and ~8K prompt cap (FreeRide 2026-10-16) | Single source; verify first |
| BlockRun | 1 | Keyless; 30 req/min or 300 req/hour per IP (FreeRide 2026-10-16) | Single source; verify first |
| Amazon Nova | 1 | Nova 2 Pro/Lite, 20 req/min, 500 req/day per model; own key, trains on prompts, US-only unverified (freellm ADR 2026-12-06) | Optional; experimentation only |

Not free, so not in the add list: GitHub Models (retired 2026-07-30), Mistral
(free plan has no API access; 402), Hugging Face (free accounts get no monthly
credit), Cohere (trial only, ToS limits personal use), SambaNova (fresh account
answered 402 with a card required), OpenCode Zen/Console (client-locked free
routes; paid Console provider in Clawde) and Pollinations (no $0 text models;
keyless classic path 1 request per 30 s). Credit-only offers (Vercel AI Gateway,
BazaarLink, Iteracompute, Aion Labs) and unverified single names are not free
options and are left out of this list. "Do not add" applies to `FREE_CATALOG`,
the free chain, not to Clawde as a paid client: paid support for any of these is
a separate task.

### Existing Clawde catalog rows checked against active projects

Action applies to `FREE_CATALOG` and its data. Each date is when the active
project published that result; no live Clawde probe was run here.

| Upstream | Current Clawde value | Active-project check | Action |
|---|---|---|---|
| github-copilot | `gpt-4o-2024-11-20`, OAuth | No active project lists Copilot Free; Clawde's own note says models.dev has no `gpt-4o` for Copilot and the pin was unresolved on 2026-10-21 | Re-probe `/models` with a Copilot Free token |
| poolside | `poolside/laguna-s-2.1`, 256K, 200 req/h | No active project lists Poolside's own API as free; freelm lists `poolside/laguna-xs-2.1` free on NVIDIA (2026-12-07); Clawde's last live check was 2026-10-13 | Re-check the free preview before keeping it |
| nvidia | `nvidia/nemotron-3.5-lightning-30b-a3b`; fallback `openai/gpt-oss-20b`; 128K | Default matches freellm (2026-12-05/06), freelm (2026-12-07) and proxy-router (2026-12-15). Fallback is in none of those current lists. Proxy-router lists Lightning at 256K; `nvidia/nemotron-3-ultra-550b-a55b` and `nvidia/nemotron-3.5-super-vl-120b-a12b` are current. Trial terms: prototyping only, may train | Keep default; replace fallback after a probe; check context; vision arm `nano-omni` is still listed |
| cerebras | `gpt-oss-120b`, listed as free | freellm removed it (2026-12-05/06), freelm marks it no longer free (2026-12-07), FreeRide documents a card-gated $5/30-day trial (2026-10-16). Proxy-router still scans 2 models (2026-12-15) | Remove from free chain; keep provider as paid/trial |
| google | `gemini-2.5-flash`, 128K | freellm: 2.5 Flash deprecated 2026-12-01 and silently routes to 3.x; FreeRide (2026-10-16): every gemini-2.x returns 404 for new users; freelm live (2026-12-07): free models start with `gemini-3.5-flash-lite`, also 3.1-flash-lite, flash-lite-latest, 3.6-flash, 3.5-flash, 3.8-flash, flash-latest; 4.x has no free quota; Flash context is 1M. Free tier may train and is not for EEA/UK/CH in freellm's note | Default -> `gemini-3.5-flash-lite`, context -> 1,048,576, add fallbacks after a probe |
| cloudflare | default and probe `@cf/qwen/qwen3-30b-a3b-fp8` | freellm v2.1 (2026-12-06) moved its default to `@cf/google/gemma-4-26b-a4b-it` and lists GLM-4.7-Flash, gpt-oss-20b/120b, Mistral Small 3.1, Llama 3.3 70B and Qwen3.8 27B; freelm (2026-12-07) lists Qwen 3.8, Gemma 4, GLM-4.7-Flash, gpt-oss and Llama 4 Scout; old qwen3-30b is in neither | Probe and move default to Gemma 4 26B (vision) or Qwen3.8 27B; update `CLOUDFLARE_PROBE_MODEL` |
| groq | default `openai/gpt-oss-120b`; note names Llama 3.3 70B; vision arm `qwen/qwen3.8-27b` | Default and vision arm match freellm (2026-12-05/06) and freelm (2026-12-07). freellm says Llama 3.3 70B and the other old Llama/Qwen ids shut down for free/developer keys in July/August 2026 (404); proxy-router still lists them in its 2026-12-15 scan | Keep default and vision arm; remove Llama 3.3 70B from the note; do not live-test Groq |
| cline | `cline-free/minimax-m3.1-flash`, live discovery | No active project covers Cline. Clawde's 2026-09-27 audit shows the free pool rotates; last default probe 2026-10-21 | Keep live discovery; re-probe the static default |
| zai | default `glm-4.7-flash`; note names GLM-5; vision arm `glm-4.6v-flash`; 128K | freellm (2026-12-05/06), freelm (2026-12-07) and FreeRide (2026-10-16) list only glm-4.7-flash, glm-4.5-flash and glm-4.6v-flash as free; GLM-5 is paid; freellm gives glm-4.7-flash 200K context and disables Z.ai by default (trains on prompts, parent on US Entity List) | Remove GLM-5 from the note; context -> 200K; add a privacy warning |
| openrouter | default `openrouter/free`; note says "requires $10 prepaid credits"; usage "$10 credits"; vision arm `minimax/minimax-m3.1-flash:free` | freellm (2026-12-05) and freelm (2026-12-07) give a free tier of 20 req/min and 50 req/day, raised to 1,000/day only after a one-time $10 credit purchase; proxy-router (2026-12-15) lists `openrouter/free` and 14 free rows. Current free vision choices include `nvidia/nemotron-3.5-super-vl:free`; old minimax vision arm is in no current list | Remove the credit requirement from note/usage; text "free models — 20 RPM, 50 req/day"; vision arm -> `nvidia/nemotron-3.5-super-vl:free` |

Suggested catalog change order:

1. Remove `cerebras` from `FREE_CATALOG`.
2. After one live probe, fix stale values: `google` default and context,
   `cloudflare` default and probe model, `openrouter` note/usage/vision arm,
   `nvidia` fallback and context, `zai` note/context, and the Groq note.
3. Add Requesty (keyed), then keyless Kilo and OVHcloud (opt-in, needs a
   keyless chain path), then LLM7 if its free-token tools check passes.