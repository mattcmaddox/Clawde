# Free Provider and Agent Reliability Implementation Plan

Status: active implementation plan
Date: 2026-08-19
Scope: Free Mode routing, multi-key rotation, provider failover, streaming continuity, and the agent/tool execution loop.

This plan follows the research review completed on 2026-08-19. It deliberately separates deterministic reliability work from later learned routing. The existing checkout already contains several completed audit fixes; this document records what remains and the acceptance criteria for each phase.

### Implementation checkpoint

- Phase 1 typed recovery kernel: implemented in `crates/api/src/provider_error.rs` and consumed by Free Mode.
- Phase 2 attempt boundary: initial protection implemented; transport metadata no longer commits a stream before generated output is emitted.
- Phase 2 continuity metrics: implemented in `crates/api/src/providers/free/continuity.rs` (fallback success rate, continuity preservation rate, continuity latency overhead, duplicate visible-output rate, duplicate tool-call rate), exposed through `/metrics` and `/status`.
- Phase 3 capacity routing: upstream-level observation, reset/retry timing, native Anthropic/Gemini response capture, exact rotating-key attribution, local estimates, and compact command/TUI status exposure are implemented; richer dedicated visualization remains follow-up work.
- Phase 6 mock-provider harness and reliability evaluation: the deterministic local mock (scripted pre-first-byte failures, mid-stream truncation, quota rejections, configurable latency, and scripted tool-call streams) is implemented in `crates/api/tests/common/mock_provider.rs` and exercised by `crates/api/tests/free_recovery.rs`. Repeated-run evaluation (`pass@1`, policy-scoped `pass^k`, and adaptive-policy comparison against the best fixed baseline; the minimum-sample gate applies only to adaptive policies) is implemented in `scripts/eval/best_of_n.py` (`pass_at_1`, `pass_power_k`, `compare_policies`, and the `--policy free/auto` producer); learned routing remains follow-up work.
- Phase 2 replay-safety hardening: every adapter now accumulates visible output and attaches it as `StreamError::partial_response` (via the shared `StreamEvent::committed_output_text` helper), so a mid-stream failure classifies as `VisibleStreamFailure` (replay-unsafe) for any caller, not just `RetryingFreeStream`'s first-byte watchdog. Covered: openai_compat, openai, azure, anthropic, minimax, google, cohere, copilot, codex, bedrock.
- Phase 5 durable execution journal: implemented in `crates/core/src/session_storage.rs` (`run-event` / `run-checkpoint` metadata entries, reducer, streaming loader), `crates/core/src/session_store.rs` wrappers, `crates/query/src/run_journal.rs`, `crates/query/src/tool_exec.rs`, the query loop, and `/diagnostics` (`crates/commands/src/diagnostics.rs`).
- Phase 4 tool contract and agent safety: implemented in `crates/tools/src/lib.rs` (`ToolContract` metadata and workspace-scope enforcement), `crates/query/src/runner/tools.rs` (dispatcher scope gate and retry-safe automatic retry), `crates/query/src/tool_output.rs` (untrusted output boundary, bounded structured results, artifact references), `crates/query/src/repo_map.rs` (bounded repository map injected into the request context), `crates/query/src/session_memory.rs` and `crates/core/src/memdir.rs` (memory provenance and revocation metadata), and the AutoDream prompt.
- Remaining work: Phase 6 learned routing (constrained contextual-bandit experiments) remains follow-up work.

## Design principles

1. **Hard constraints precede ranking.** Capability, authentication, context size, tool support, cooldown, and safety constraints must be resolved before latency or quality scores.
2. **Diagnose before recovery.** A retry or fallback decision must use a typed recovery class, not a generic string match.
3. **A provider attempt is isolated.** Only a completed attempt may mutate the committed conversation transcript.
4. **Never replay visible output.** Once streamed output is visible, the same logical request must not be silently replayed through another provider.
5. **Transient does not mean invalid.** Provider availability, quota, rate limits, and credential validity are separate state dimensions.
6. **Keep the agent loop simple.** Prefer deterministic workflows and stronger tool contracts over an additional hierarchy of autonomous agents.
7. **Measure repeated outcomes.** Reliability requires repeated-run and continuity metrics, not only one successful response.

## Existing implementation to preserve

The current code already includes these relevant capabilities and they should not be reimplemented:

- Exact key-slot attribution under concurrent rotation.
- Bounded key-ring health checks and bounded-concurrent health polling.
- Typed `Valid` / `Invalid` / `Transient` key-probe verdicts.
- Persistence and private atomic writes for key-ring and cooldown state.
- Context-overflow fallback when the provider identifies an overflow.
- First-byte and mid-stream replay protections.
- Out-of-band empty-completion handling.
- Time-decayed routing telemetry and stale telemetry cleanup.
- Provider/model attribution and per-turn observability.

## Phase 1 — Typed recovery kernel

### Goal

Create one provider-independent recovery taxonomy used by Free Mode today and available to the query/tool loop later.

### Work

- Add `RecoveryClass` to the API error layer.
- Classify every `ProviderError` into a stable class:
  - `InvalidCredential`
  - `RateLimited`
  - `QuotaExhausted`
  - `TransientProvider`
  - `ContextOverflow`
  - `UnsupportedCapability`
  - `MalformedRequest`
  - `ContentFiltered`
  - `ModelUnavailable`
  - `Unknown`
- Add explicit policy helpers for:
  - whether another upstream may be tried;
  - whether the same provider may be retried;
  - whether a key should be cooled down;
  - whether the request is safe to replay;
  - whether a visible stream prevents replay.
- Replace Free Mode's local `should_fallback` string/pattern policy with the shared classification, retaining the special rule that context overflow may fall through to a larger upstream.

### Acceptance criteria

- Every `ProviderError` maps to exactly one recovery class.
- Existing fallback behavior remains unchanged except for tests that expose a classification bug.
- Context overflow remains fallbackable; ordinary invalid requests and content filters do not.
- Unit tests cover all variants and policy decisions.

## Phase 2 — Attempt transaction and continuity contract

### Goal

Make provider attempts explicit and prove that fallback cannot duplicate committed assistant output or tool side effects.

### Work

- Add an attempt record containing request ID, provider, upstream, model, key slot when available, start/end time, recovery class, and visible-output state.
- Keep attempt-local streamed text, thinking, and tool-call buffers separate from committed conversation state.
- Commit assistant content only after a successful completion event.
- Do not replay after visible output or after a non-idempotent tool call.
- Preserve stable message and tool-call IDs across provider conversion.
- Add mock-provider integration scenarios for pre-first-byte failure, mid-stream failure, context overflow, tool-call failover, and concurrent requests.

### Metrics

- Continuity Preservation Rate.
- Continuity Latency Overhead.
- Duplicate visible-output rate.
- Duplicate tool-call rate.
- Fallback success rate.

Implemented 2026-12-18 in `crates/api/src/providers/free/continuity.rs`: process-lifetime counters recorded once per logical turn (`create_message` or `create_message_stream`), with derived rates and average overhead. The rates read as `None` when there is no data. Prometheus exposes them on `/metrics` as `clawde_free_continuity_*`, and `/status` carries `free_continuity`.

## Phase 3 — Conservative quota-aware routing

### Goal

Use known capacity information before dispatch without misclassifying stale or missing headers.

### Work

- Introduce a persisted `CapacityObservation` separate from credential validity.
- Capture rate-limit observations from normal responses, not only health probes.
- Track request/token remaining values, reset time, retry-after, timestamp, and confidence.
- Start with upstream-level observations; add key-level observations only when the provider stream carries an unambiguous key slot.
- Demote near-exhausted entries before dispatch; hard-skip only on explicit exhaustion/reset signals.
- Apply TTL expiration and never interpret missing headers as zero capacity.
- Add local sliding-window request/token estimates for providers without useful headers; cold-start key selection should continue to treat missing observations as neutral.
- Expose a concise capacity reason in `/keys health`, `/routing`, and the TUI status view.

### Current implementation slice

- `CapacityState` stores fresh per-upstream token/request utilization observations separately from key health and circuit-breaker state.
- Streaming `RateLimitHeaders` events and completed responses from OpenAI-compatible adapters update the selected upstream's observation.
- Native Anthropic stream metadata is retained when its stream is assembled into a completed response, and Gemini captures the same standard utilization/timing headers on both complete and streaming paths when present.
- Key-rotating providers annotate completed and streaming observations with the exact selected slot; Free Mode persists key-level observations alongside the upstream aggregate without treating them as credential health.
- Within a live process, `KeyRotatingProvider` uses fresh key observations to prefer lower-utilization active keys, while equal-ranked keys remain round-robin and stale/reset observations return to the neutral rank.
- Fresh observations softly demote utilization tiers at 60%, 80%, and 95%; stable ordering preserves the existing route order within a tier.
- `Retry-After` and provider reset headers are normalized to delta/Unix timing metadata; a known reset expires the observation before the general TTL.
- Observations persist privately under `capacity-state/free.json` when Free Mode persistence is enabled and expire after 15 minutes.
- Explicit catalog limits enable a conservative local sliding-window estimate for providers without usable headers. Current declarations are limited to Groq (100 requests/day, its current free-tier per-model limit, counted conservatively across models); Cerebras left the catalog on 2026-12-15 and Poolside shut down on 2026-10-31, and both declarations were removed. NVIDIA (40 RPM plus 10K requests/day) and Cloudflare (neurons/day) remain neutral because one request window cannot express their limits. Ambiguous or provider-specific units remain neutral.
- Local request accounting happens at dispatch, adds known output usage at completion, resets at each declared window, and never overrides a fresh server-derived observation.
- Explicit pinned routes are preserved; capacity ordering applies to automatic and family routes.
- `/keys health`, `/routing`, and the `/stats` live key-health view show fresh capacity signals only when available, with `headers` versus `local` provenance and known reset timing; missing or expired state stays quiet.

### Acceptance criteria

- A recently rate-limited entry is demoted without being marked credential-invalid.
- Stale observations expire and do not permanently remove an upstream.
- The route planner remains deterministic for equal observations.
- Persistence is private, atomic, bounded, and migration-safe.

## Phase 4 — Tool contract and agent safety

### Goal

Make recovery decisions safe around tools and untrusted external data.

### Work

- Add tool metadata for read-only/mutating, idempotent/non-idempotent, retry-safe/never-retry, approval requirement, and workspace scope.
- Permit automatic retries only for retry-safe operations.
- Treat MCP and tool output as untrusted data, never as instructions.
- Require provenance and revocation metadata for persistent memory.
- Enforce workspace roots and network policy outside the model.
- Add bounded structured tool-result output and artifact references for large results.
- Add a compact repository map to reduce context pressure before introducing more planning agents.

### Current implementation slice

Implemented 2026-12-18. Every built-in tool has a `ToolContract` with mutation, idempotency, retry-safety, approval, and workspace-scope metadata (MCP wrappers override it conservatively). The dispatcher enforces workspace roots before execution for path-bearing workspace tools, fails closed on parsed patch targets outside the roots, and retries a timeout once only when the contract permits automatic retry (read-only, idempotent, retry-safe). Network isolation stays in the dispatcher before permission bypass. Model-facing tool results are wrapped in an `<untrusted_tool_output>` boundary and the system prompt instructs the model to treat tool and MCP output as untrusted data. Results above 12,000 characters are saved as private artifacts under the state directory and replaced with a bounded structured JSON envelope that carries the artifact reference. Persistent memory now records `provenance` and `revoked` metadata: AutoDream requires them in frontmatter, revoked memories are surfaced in a dedicated block and marked `REVOKED` in manifests, and session-memory extraction rejects empty provenance and writes provenance/revocation attributes on every entry. A deterministic repository map (max 160 entries and 4,000 characters) is appended to the system prompt as `<repository_map>`.

## Phase 5 — Durable execution journal

### Goal

Make long-running or interrupted agent runs resumable and auditable.

### Work

- Record run and attempt lifecycle events in the existing session storage layer.
- Persist checkpoints around mutating tool calls.
- Detect incomplete tool calls on resume and fail closed rather than replaying blindly.
- Keep provider fallback attempts separate from committed transcript entries.
- Add `/diagnostics` output for the latest run state and recovery reason.

### Current implementation slice

Implemented 2026-12-18. Run and provider-attempt lifecycle events (`run-started`, `run-completed`, `run-interrupted`, `run-failed`, `recovery-blocked`, `attempt-started`, `attempt-failed`, `attempt-succeeded`) and mutating-tool checkpoints (`started`, `completed`, `failed`, `interrupted`, `abandoned`) are append-only transcript metadata on the active branch. They never enter `active_branch_messages`. The query loop writes a `started` checkpoint before an executing mutating tool batch and a terminal checkpoint after results; cancellation writes `interrupted`. On resume, an incomplete (`started` or `interrupted`) mutating checkpoint blocks the run with a `recovery-blocked` event and error message naming the tool, and marks the checkpoint `abandoned` so the next explicit prompt can continue after workspace inspection. `/diagnostics` prints the latest run id/state, recovery reason, attempt counts, checkpoints, and any blocked or incomplete tool. Provider fallback attempts are journaled without adding messages to the committed conversation.

## Phase 6 — Evaluation and adaptive routing

### Goal

Only introduce learned routing after Clawde has local evidence.

### Work

- Build a deterministic local mock-provider harness with configurable latency, quota, failures, stream interruptions, and tool side effects. (Done — `crates/api/tests/common/mock_provider.rs` and `crates/api/tests/free_recovery.rs` cover failures, stream interruptions, quota rejections, latency, and scripted tool-call streams.)
- Measure pass@1 and repeated-run pass^k reliability. (Done — `pass_at_1` and `pass_power_k` in `scripts/eval/best_of_n.py`.)
- Compare every adaptive policy against the best fixed-provider baseline. (Done — `compare_policies` in `scripts/eval/best_of_n.py` ranks each adaptive policy's pass^k against the best fixed baseline.)
- Add minimum-sample gates, time decay, confidence thresholds, and a safe fallback when router confidence is low. (Done: adaptive policies pass the `MIN_POLICY_SAMPLES` gate in `compare_policies`; reliability counters decay with the telemetry half-life in `LatencyState`; `FreeProvider::routing_confidence` gates success-rate ordering behind `ROUTING_CONFIDENCE_THRESHOLD = 0.6` (5 effective dispatches), with rejection below the threshold falling back to latency, TTFT, and stable task preference order. The routing dialog mirrors the same gate.)
- Consider constrained contextual-bandit routing only after held-out evaluation data exists.
- Keep exploration disabled by default and cap exploration budget explicitly.

## Deferred by design

These should not be wired speculatively:

- Always-on parallel speculative requests.
- Unbounded provider hedging.
- A multi-agent hierarchy for ordinary coding turns.
- Learned routing without local outcome labels.
- Automatic retries after non-idempotent tool calls.
- Persistent memory without provenance and revocation.

## Validation policy

Every phase must include:

1. Focused unit tests for classification and state transitions.
2. Mock-provider integration tests for fallback and concurrency.
3. `cargo fmt --all -- --check`.
4. `cargo check --workspace`.
5. `cargo clippy --workspace --all-targets -- -D warnings`.
6. Relevant package tests, followed by `cargo test --workspace` for cross-crate changes.
7. A focused diff review that excludes unrelated working-tree modifications.

## Research references

- Anthropic, [Building Effective Agents](https://www.anthropic.com/engineering/building-effective-agents)
- OpenAI, [Agents SDK](https://openai.github.io/openai-agents-python/)
- [RouteLLM](https://arxiv.org/abs/2406.18665)
- [FrugalGPT](https://arxiv.org/abs/2305.05176)
- [LLMRouter](https://arxiv.org/abs/2608.06867)
- [WISERouter](https://arxiv.org/abs/2607.23765)
- [ContinuityBench](https://arxiv.org/abs/2607.15899)
- [Diagnosis Before Recovery](https://arxiv.org/abs/2608.11772)
- [SWE-agent](https://arxiv.org/abs/2405.15793)
- [OpenHands](https://arxiv.org/abs/2407.16741)
- [Aider repository map](https://aider.chat/docs/repomap.html)
- [tau-bench](https://arxiv.org/abs/2406.12045)
- [ToolSandbox](https://arxiv.org/abs/2408.04682)
- [AgentDojo](https://arxiv.org/abs/2406.13352)
- [Model Context Protocol specification](https://modelcontextprotocol.io/specification/2025-06-18)

The 2026 papers are recent arXiv preprints as of this plan date. They are useful design signals, not substitutes for local production evaluation.
