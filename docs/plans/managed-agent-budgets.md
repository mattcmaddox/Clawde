# Managed-Agent Budgets: Design and Implementation Plan

**Date:** 2026-12-18
**Status:** Phases 0-2 implemented 2026-12-18. Phase 3 partial (role/scope are carried on `BudgetLimitExceeded` and in refusal text; `QueryOutcome::BudgetExceeded` keeps its existing two fields and `/managed-agents status` does not read live spend yet). Phase 4 docs updated; the loopback probe is not added yet. See §7.

## 1. Baseline before this change (2026-12-18)

`ManagedAgentConfig` (`crates/core/src/lib.rs`) stores `enabled`, `manager_model`,
`executor_model`, `executor_max_turns`, `max_concurrent_executors`,
`budget_split` (`SharedPool`, `Percentage`, `FixedCaps`),
`total_budget_usd`, `preset_name`, and `executor_isolation`. The
`/managed-agents` command edits and displays these fields, and
`QueryConfig::from_config*` carries them into the query loop.

Current behavior of each limit:

| Limit | Today |
| --- | --- |
| Manager model | Overrides the session model at the top of the query loop. |
| Executor model | Used by `AgentTool::resolve_subagent_model` when the call omits `model`. |
| `executor_max_turns` | Used by `AgentTool` when the call omits `max_turns`; an explicit `max_turns` overrides it. |
| `executor_isolation` | Used by `AgentTool` when the call omits `isolation`. |
| `max_concurrent_executors` | Written into the manager system prompt only. No semaphore or other check exists; `run_in_background: true` spawns without bound. |
| `total_budget_usd` | Written into the manager system prompt only. It is not copied to `QueryConfig::max_budget_usd`. |
| `budget_split` | Written into the manager system prompt only. No manager/executor spend accounting exists. |
| `executor_max_turns` explicit override | Not capped by the managed setting. |

Related enforcement gaps in the existing loop:

- `QueryConfig::max_budget_usd` is checked after a completed turn, and the
  check exists only in the Anthropic accumulator path. The provider-streaming
  path (the default free mode) returns through `continue_or_end!` without
  reaching that guard. There is no pre-dispatch check on either path.
- `AgentTool` builds child `QueryConfig`s with `max_budget_usd: None` and
  `managed_agents: None`, and shares the parent's `CostTracker`.
- `CostTracker` accumulates tokens with one mutable pricing value
  (`set_model`), so manager and executor calls at different models cannot be
  priced or attributed separately. Background agents update the same tracker
  after the tool call has returned.
- Concurrent executors share the manager's `ToolContext` and cost tracker;
  background tasks are detached `tokio::spawn` tasks with no accounting lease.

The docs stated that these fields were stored and prompt guidance only. The
goal is to make the limits real without relying on the model to obey a prompt.
Phases 0-2 closed the limits listed above; see §7 for the implemented state.

## 2. Goals and non-goals

**Goals**

1. A configured USD budget is a hard accounting boundary for the whole managed
   run: manager and executor spend are charged to the configured policy.
2. Both provider-streaming and Anthropic paths enforce the same pre-dispatch
   check.
3. `max_concurrent_executors` bounds live executor turns, including background
   executors, and rejects excess work instead of spawning it.
4. Spend is attributed by role and by actual model, not by one shared mutable
   price table.
5. Invalid configuration fails closed and is rejected when saved, not silently
   treated as unlimited.

**Non-goals (this plan)**

- Token-only budgets and time/wall-clock budgets. The configuration is in USD;
  turn counts and context limits remain separate controls. Free-tier token usage
  is still recorded per model in the `RunBudget` ledger (and in
  `crates/api/src/providers/free/usage.rs`), but an explicit token cap is not a
  configuration surface yet.
- Persisting budget consumption across separate top-level invocations. Each
  top-level managed run gets a fresh budget unless a later feature adds a
  session ledger.
- Making the manager tool-restricted. This plan enforces resource limits; tool
  restriction is a separate concern.

## 3. Design

### 3.1 Policy resolution and validation

Add a pure, typed policy in `clawde-core` (next to `ManagedAgentConfig`) with a
constructor that returns `Result<BudgetPolicy, BudgetConfigError>`:

```text
BudgetPolicy {
    total_usd: Option<f64>,            // effective outer cap
    manager_cap_usd: Option<f64>,      // derived or fixed
    executor_pool_usd: Option<f64>,    // derived aggregate
    executor_cap_each_usd: Option<f64>,// from FixedCaps
    max_concurrent_executors: usize,
}
```

Validation rules (reject negative, NaN, and infinite values):

- `total_budget_usd`: `None` means no USD cap; `Some(x)` requires `x > 0`.
- `SharedPool`: manager and executors share `total_usd`; no per-role cap.
- `Percentage { manager_pct }`: requires `1..=100`, and `total_usd` must be
  `Some`. Manager cap is `total * pct / 100`; executor pool is the remainder.
  `manager_pct = 100` leaves a zero executor pool (executors fail closed with a
  clear message). If the manager finishes below its cap, the unused amount
  reverts to the shared total (executors may use it, but the overall cap remains
  `total`); this avoids wasting budget while keeping the manager cap hard.
- `FixedCaps { manager_usd, executor_usd }`: values must be `>= 0`. If
  `total_usd` is also set, the overall total remains the hard outer cap and each
  role is bounded by the smaller of its fixed cap and the remaining total.
  Without `total_usd`, both fixed caps are hard limits and total spend is capped
  at their sum.
- `max_concurrent_executors == 0` is invalid when managed agents are enabled.

The `/managed-agents` command calls the same validator before saving, so an
unlimited or malformed configuration cannot be persisted silently.

The CLI `--max-budget-usd` cap and `managed_agents.total_budget_usd` are folded
into one effective policy: the effective outer cap is the smaller positive cap.
A single ledger is used; there is no second budget check with different
semantics.

### 3.2 One budget authority

Create an `Arc<RunBudget>` once for the top-level run, when managed agents or a
CLI USD cap is active. Pass the handle in `QueryConfig` and clone it into
`ToolContext` so executors and background agents receive the same instance.
`RunBudget` contains:

```text
RunBudget {
    policy: BudgetPolicy,
    ledger: Mutex<Ledger>,          // short lock, never held across await
    executor_slots: Semaphore,      // permits = max_concurrent_executors
}
Ledger {
    manager_spent: f64,
    executors_spent: f64,
    per_executor: HashMap<ExecutorId, f64>,
    reservations: HashMap<LeaseId, Reservation>,
}
```

`BudgetRole` is either `Manager` or `Executor { id, parent_request }`.
Executors always identify themselves as executors, even if they receive an
explicit model parameter, so a child cannot spend from the manager bucket.

Pricing: replace reliance on `CostTracker::set_model` for budget math with a
pure pricing lookup for the actual provider/model that served each turn.
`CostTracker` can remain for display, but the budget ledger charges using the
model's own input/output/cache rates. Free providers price at `$0.00` and still
consume executor concurrency and turn limits. Unknown pricing with an active
USD cap fails closed before dispatch with a message naming the model; it is not
silently treated as free.

### 3.3 Reserve-then-settle protocol

Add a shared helper used by both query-loop paths:

1. **Before every provider dispatch** (including each retry/fallback attempt
   that can select a different priced model), call
   `budget.reserve(role, model, estimated_input_tokens, max_tokens, candidate_models)`.
   The reservation is the maximum estimated cost of the candidate chain:
   `estimated_input_tokens * input_rate + max_tokens * output_rate`, plus cache
   write/read budget where applicable. If the reservation would exceed the role
   bucket or the total cap, return `BudgetExceeded` naming the role, bucket,
   spent amount, and limit. Do not issue the request.
2. **After the response**, `settle(lease, actual_usage, actual_model_cost)`
   replaces the reservation with the actual charge. Cache tokens are priced
   from the usage fields already recorded on `MessageCost`; fallback defaults to
   conservative reservation if a provider reports no usage.
3. **After settle**, if actual spend reached or exceeded a cap, stop the loop
   before executing more tool turns or spawning more executors.
4. **On cancellation or error**, release the reservation so a failed dispatch
   does not permanently consume budget.

The manager and executor loops call the same helper. The
`if let Some(limit) = config.max_budget_usd` block in the Anthropic path is
replaced by this helper, and the provider-streaming path gets the same call
before `continue_or_end!` and before dispatch. A turn that spans several
provider rounds is checked per dispatch, not only at end of turn.

Residual bound: because the provider settles usage after a request, the last
in-flight request can exceed the remaining budget by at most its reserved
maximum output/input cost. Reserving the full request maximum before dispatch
makes that overshoot bounded and prevents a later request from starting. This
is documented in the error/status message rather than pretending the provider
can be interrupted mid-request.

### 3.4 Executor concurrency

`AgentTool` and `TeamCreateTool` acquire a permit from `executor_slots` before
running an executor. The permit is held in an RAII guard attached to the
synchronous call or to the detached background task; it is dropped on normal
completion, cancellation, and panic. When no permit is available, the call
returns a tool error immediately (`max concurrent executors reached (N)`) rather
than queueing unbounded work or spawning a background task that waits forever.

The existing managed defaults still apply when a call omits fields, but managed
config is a ceiling: an explicit `max_turns` is clamped to
`executor_max_turns`, and `run_in_background` still consumes a slot until the
background task finishes. Executors never receive `AgentTool`, so they cannot
spawn further executors (already excluded by the tool builder; keep a test).

### 3.5 Background tasks and accounting completion

Background agents currently return before their cost is known. With
`RunBudget`:

- The executor lease is reserved before `tokio::spawn` and attached to the
  task; the slot permit is acquired before spawn.
- Completion settles the lease and releases the slot in all exits, including
  cancellation from the task registry.
- `AgentTool` reports the remaining budget/active slots to the manager in the
  tool result for background launches; the manager prompt is guidance, not the
  enforcement mechanism.
- `/managed-agents status` reads live spend and active slots from the budget
  handle when a run is active and shows "no active managed run" otherwise.

## 4. Implementation phases

### Phase 0 — Pure policy and ledger

- Add `BudgetPolicy`, validation errors, and `RunBudget` ledger types in
  `clawde-core` with no runtime wiring yet.
- Unit tests for all validation rules and policy arithmetic: shared pool,
  percentage boundaries (`1`, `100`), fixed caps with and without a total cap,
  smaller CLI/managed cap, overflow/NaN/negative rejection.
- Wire `/managed-agents configure` and `budget` to validate before saving.

### Phase 1 — Shared enforcement in the query loop

- Replace the Anthropic-only `max_budget_usd` check with the reserve/settle
  helper and add the pre-dispatch call to the provider-streaming path.
- Adapt plain `--max-budget-usd` sessions to the same ledger with a single
  `Manager`-equivalent role; non-managed behavior stays a single outer cap.
- Use actual model pricing per turn; stop depending on `CostTracker::set_model`
  for cap math.
- Tests with mock providers (no live API): a cap stops before the next request
  on both streaming and Anthropic paths; actual usage settles; a failed request
  releases its reservation; free providers charge `$0` but still count turns.

### Phase 2 — Managed executors

- Thread `Arc<RunBudget>` through `QueryConfig`/`ToolContext`; remove
  `max_budget_usd: None` from child configs when a managed policy is active.
- Add the executor semaphore, role buckets, fixed/percentage caps, per-executor
  accounting, max-turn clamp, and background-task lease/slot ownership to
  `AgentTool` and `TeamCreateTool`.
- Ensure nested executors are excluded and cannot create a fresh budget handle.
- Tests: N concurrent executors run, N+1 fails fast; background executors hold
  slots and release them on completion and cancellation; shared pool blocks
  both roles at the outer cap; percentage caps stop the manager while executors
  can spend the remainder; fixed caps stop each role at its own cap; unused
  manager allocation returns to the total; unknown-priced model fails closed.

### Phase 3 — Status and errors

- Extend `QueryOutcome::BudgetExceeded` to carry the role, scope (total /
  manager / executor-pool / per-executor), spent, and limit. Keep the existing
  fields or map them for ACP/cron consumers.
- `/managed-agents status` shows configured policy plus live spent/remaining
  by role and active/max executor slots during a run.
- Error text names the role and cap so the manager and the user can tell why a
  call was refused.

### Phase 4 — Documentation and verification

- Update `docs/advanced.md` and `docs/configuration.md` to state enforcement is
  live; remove the prompt-only caveats added on 2026-12-18.
- Add a loopback mock-provider probe next to the existing free-provider probes
  that drives a manager with two executors and a cap, asserting no request is
  sent after the cap and concurrency never exceeds the semaphore. It must not
  require live keys.

## 5. Acceptance criteria

- No configured USD cap is exceeded by a new request once the ledger reaches
  it, on both streaming and Anthropic paths; the only possible overshoot is
  bounded by the reserved maximum of the in-flight request.
- Concurrent executor turns never exceed `max_concurrent_executors`; excess
  calls fail with a clear tool error and do not spawn.
- Manager and executor spend are reported separately and priced by the model
  that actually served each turn.
- Invalid configs (`NaN`, negative/zero values, percentage >100, missing total
  for percentage, zero concurrency) cannot be saved.
- Cancelled or failed requests release reservations and executor slots.
- Tests cover both query-loop paths with mock providers; no test requires live
  API keys or changes real user settings/state.

## 6. Open decisions (recommended defaults)

1. **Budget lifetime:** recommended default is one top-level run. A persistent
   cross-session budget would need a separate ledger and reset policy.
2. **Unused percentage allocation:** recommended default is to return unused
   manager allocation to the shared total while keeping the manager's own cap.
3. **Unknown pricing:** recommended default is fail closed when a USD cap is
   active; free models with explicit `$0` pricing remain allowed.
4. **Concurrency overflow:** recommended default is fail fast. Queueing is
   possible later but makes "started in background" misleading.

## 7. Implementation status (2026-12-18)

- **Phase 0 — done.** `crates/core/src/budget.rs` defines `BudgetPolicy`,
  `BudgetConfigError`, `RunBudget`, `BudgetRole`, `BudgetScope`,
  `BudgetLimitExceeded`, `BudgetConcurrencyError`, `BudgetTokenUsage`, and
  `BudgetSnapshot`. `/managed-agents` validates config before saving and rejects
  negative/non-finite values, zero concurrency, and percentage splits without a
  total.
- **Phase 1 — done.** Both dispatch paths reserve before dispatch and settle
  actual usage after; failed dispatches release the reservation. `ModelPricing::try_for_model`
  supplies per-model rates; free/local providers price at `$0` and still record
  input/output tokens. Unknown pricing fails closed while a USD cap is active.
  The CLI `--max-budget-usd` cap folds into the same policy as the smaller
  outer cap.
- **Phase 2 — done.** `QueryConfig::run_budget` and `ToolContext::run_budget`
  share one ledger through executors and background agents. `AgentTool`
  acquires a slot before worktree or task creation, holds it for the task
  lifetime, clamps explicit `max_turns` to managed `executor_max_turns`, and
  labels child runs `BudgetRole::Executor`. Nested executors remain excluded.
- **Phase 3 — partial.** Refusal errors carry role, scope, spent, reserved, and
  limit through `BudgetLimitExceeded`; `QueryOutcome::BudgetExceeded` retains
  `cost_usd`/`limit_usd` for existing pattern matches. Live status in
  `/managed-agents status` is not implemented.
- **Phase 4 — partial.** `docs/advanced.md` and `docs/configuration.md` now
  describe enforcement as live. A loopback mock-provider probe for manager plus
  executor concurrency and caps remains to be added.
