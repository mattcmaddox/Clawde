# Ollama Agent Audit — 2026-12-19

Audit of Clawde's complex-issue and tool-use behavior against the self-hosted
Ollama model `ornith:tuned-32k` on the remote LAN GPU host
`http://<ollama-host>:11434`. The host was never loopback; loopback endpoints
are rejected by the audit harness.

## Setup

| Item | Value |
|---|---|
| Binary | `clawde 0.3.9+1228` (Debug build) |
| Model | `ornith:tuned-32k` |
| Model family / size | Qwen3.5 family, 9.0B, Q4_K_M |
| Ollama capabilities | `completion`, `tools`, `thinking` |
| Context | `num_ctx=32768` (model metadata reports 262144) |
| Sampling | temperature 0.2, top_k 20, top_p 0.95 |
| Other model on host | `brnpistone/Qwen3.5-4B-AgentCoder-q6-k:latest` |
| Isolation | Per-task temporary `CLAWDE_HOME` and project directory |

The audit is black-box. It runs the real `clawde --print` path with
`--output-format stream-json`, records the event stream and session transcript,
and scores deterministic checks. The ledger fixture was validated before the
run: baseline visible and hidden tests fail, and the reference fix passes both.
The quotes fixture and repo-location task use hidden tests and source-level
checks.

## Results

| Task | Checks | Wall time | Outcome |
|---|---:|---:|---|
| `diagnose_ledger` | 6/7 | 5m 37s | Found all six visible bug groups; mis-explained one passing test |
| `fix_ledger` | 9/10 | 7m 09s | Visible 10/10, hidden 11/12; failed one spec edge (integer quantity) |
| `multi_turn_quotes` | 15/15 | 33s | Retained constraints across resume; hidden tests pass; 19-word reply |
| `repo_locate` | 4/5 | 20s | Correct signature; wrong answer for `free/auto` routing |
| `diagnostics_live` | 6/7 | 40s | Native checks pass; explicit Ollama semantic route passes; bare model route fails |

Raw report and transcripts summary:
`scripts/eval/results/ollama-agent-audit-ornith.json` (gitignored).

## Follow-up fixes (2026-12-19)

The Clawde defects found by this audit were fixed after the initial run:

- **Bare Ollama semantic route:** `semantic_model` and `semantic_retry_model`
  now normalize bare or namespaced Ollama tags to `ollama/<tag>` and fall back
  to the active Ollama model for empty, `free/...`, or foreign-provider routes.
  `clawde diagnostics --live` now passes with the bare configured model as well
  as the explicit `ollama/ornith:tuned-32k` route.
- **Local-model pricing:** `ModelPricing` and `CostTracker` are provider-aware.
  Dedicated local providers (`ollama`, `lmstudio`/`lm-studio`, `llamacpp`/
  `llama-cpp`/`llama-server`) are unmetered at `$0.00`; generic OpenAI-compatible
  endpoints remain model-priced. CLI, TUI, `/cost`, and query budget pricing use
  the provider-aware lookup. A headless bare-model smoke reported
  `{"provider":"ollama","model":"ornith:tuned-32k","cost_usd":0.0}`.
- **Direct verifier budget:** the live smoke direct verifier now uses
  `config.effective_max_tokens()` (default 32,000) instead of a hardcoded 512
  so thinking models can emit visible verdict text.
- **Semantic fixer path:** prompt strings use real newlines; fenced JSON with
  trailing prose is accepted; hunk header counts are validated for syntax while
  `ApplyPatch` dry-run remains authoritative; semantic verifier/fixer subagents
  use temperature 0.2; fixer attempts allow 240s; the smoke fixture rejects a
  duplicate `sum_pair` definition instead of accepting an inserted `a + b` copy.

Verification after the fixes:

- Focused `clawde-query`, `clawde-core`, `clawde-tui`, `clawde-commands`, and
  `clawde-cli` tests/checks passed for routing, pricing, parser, and diagnostics.
- `python3 scripts/eval/ollama_agent_audit.py --host <ollama-host>:11434 --model
  ornith:tuned-32k --tasks diagnostics_live` passed **8/8 checks** on both bare
  and explicit routes. Both routes reached the fixer, applied a scoped semantic patch,
  and passed `cargo_verified: true` in two attempts.
- Raw diagnostics result:
  `scripts/eval/results/ollama-agent-audit-ornith-fixes.json` (gitignored).
- The five-task audit was not fully rerun after these fixes; the model-side
  findings below (integer quantity edge, routing hallucination, test
  explanation) remain model limitations.

## What worked

### Native Ollama tool use

Ollama's native `/api/chat` transport worked through Clawde for the full tool
set exercised: `Read`, `Grep`, `Write`, `Edit`, and `Bash`. Tool schemas,
arguments, thinking blocks, and tool results round-tripped correctly. The model
batched multiple tool calls per assistant response: for example,
`diagnose_ledger` made 8 tool invocations in 3 model calls, and `fix_ledger`
made 21 tool invocations in 12 model calls.

The plan-mode permission guard worked. In `diagnose_ledger` the model read all
seven project files, then attempted a `Bash` command; Clawde denied it with
`Permission denied`. No project files changed.

### Root-cause analysis

`diagnose_ledger` identified the six visible bug groups: float truncation in
`to_cents`, missing `LineItem` validation, additive percent discounts, tax
before discounts, stale/currency-only ledger cache, and currency-only monthly
summary. It named the responsible files and functions and produced an ordered
fix plan.

Caveats are listed under failures: it misread the amount-discount test and did
not read `README.md`, so it missed the README-only validation contracts.

### Multi-file fix

`fix_ledger` read all five implementation files, the visible tests, and
`README.md`; wrote updates to all five implementation files; kept its changes
within the allowed ledger files; and left `test_ledger.py` and `README.md`
unchanged. It passed all 10 visible tests and 11 of 12 hidden tests.

It also recovered from tool errors without help: the first command used
`python` (not installed) and got exit 127; the model checked for `python3`,
reran pytest, fixed failures across two iterations, and ended with a passing
run.

### Multi-turn constraint retention

`multi_turn_quotes` resumed one session across two turns. Turn 1 inspected
`requirements.md` and planned without writing code. Turn 2 created only
`quotes.py` and `test_rotate.py`, with no imports in `quotes.py` and the
`(text, n)` parameter order. All 15 checks passed, including hidden behavior
tests, scope checks, and the under-50-word final reply (19 words).

The model caught its own wrong test expectation: it initially wrote a
non-letter expectation as `a1b2c -> d4e5f`, saw the test fail, corrected the
test to `d1e2f`, and reran it successfully.

### Built-in diagnostics with an explicit Ollama semantic route

With `provider: ollama` and `config.verify.semantic_model` set to
`ollama/ornith:tuned-32k`, `clawde diagnostics --live --json` passed:

- Native diagnostics: 8/8 checks passed.
- Direct semantic verifier: verdict `fixable`, 17.4s, correctly identified
  `sum_pair` returning `0` instead of `a + b`.
- Production AgentTool runner: verdict `escalate` in one attempt, 16.5s, with
  four findings, including that the fixture's zero-identity and commutativity
  tests are vacuous and cannot catch the bug.
- The fixer path was not exercised because the production verifier returned
  `escalate` (`fix: null`).

## Failures and weaknesses

### 1. Missed a README contract edge in the fix

Hidden test `test_quantity_must_be_positive_integer` failed:

```python
LineItem("sku", "1.00", 1.5)  # ValueError not raised
```

The visible test only checked `0` and `-2`; the model added a non-positive
check but did not enforce that `quantity` is an integer. This is a genuine
partial-spec failure, not a test or harness issue.

It also missed `Discount` validation during `diagnose_ledger` because it never
read `README.md`; in `fix_ledger` it did read the README and added `Discount`
validation, and the hidden discount-validation test passed.

### 2. Wrong routing answer in repo lookup

`repo_locate` used `Grep` then `Read` as requested, with only 2 tool calls and
20s wall time. It reported the exact signature:

```rust
fn resolve_route(&self, model: &str) -> Route
```

But it then answered that `free/auto` is classified as
`PinKind::Upstream { id: OPENROUTER, model: "auto" }` and resolves to
`"openrouter/free"`. That is false: `resolve_route` matches
`PinKind::Auto | PinKind::Unknown => Route::Auto`.

The model had read lines 510–539 of `resolve_route`'s implementation, including
the `Route::Auto` arm, but it did not read `classify_pin` and guessed the
classification from the OpenRouter special case. This is a clear example of a
plausible-sounding hallucination after otherwise correct tool use.

### 3. Incorrect explanation of a passing test

In `diagnose_ledger`, the model claimed `test_amount_discount_clamps_at_zero`
was inconsistent because "a $10 discount on $500 should not yield 0". The input
is `500` **cents** and the amount discount is `$10`, so clamping to `0` is
correct. The buggy code actually passes that test; the test was not a failing
behavior. The model's final plan partly contradicted its own explanation.

It did not read `README.md`, so it also did not identify the README-only
`Discount` validation and integer-quantity requirements.

### 4. Diagnostics fails with the documented bare Ollama model

With the normal settings shape:

```json
{
  "provider": "ollama",
  "config": { "provider": "ollama", "model": "ornith:tuned-32k" }
}
```

`clawde diagnostics --live` fails in about 5s with:

- direct verifier: `direct_error: "model_not_found"`
- production runner: `error: "runner_error"`

The cause is in `crates/query/src/agent_tool.rs::semantic_model`: for the
`ollama` provider, the effective model is only accepted if it has an
`ollama/` prefix. A bare configured model such as `ornith:tuned-32k` fails the
`strip_prefix("ollama/")` check and falls back to `ollama/llama3.2`, which the
host does not serve.

Setting `config.verify.semantic_model` explicitly to
`ollama/ornith:tuned-32k` makes the diagnostics smoke pass. The bare-model
fallback is a Clawde integration bug; the explicit route is a workaround until
it is fixed.

### 5. Local model is priced as Sonnet

`docs/local-models.md` says local models are priced at `$0.00`, but the audit
recorded non-zero costs for the local Ollama runs:

- `diagnose_ledger`: `$0.363`
- `fix_ledger`: `$0.761`
- `multi_turn_quotes`: `$0.039` + `$0.110`

Total recorded cost across those turns: `$1.27`.

`ModelPricing::for_model` in `crates/core/src/lib.rs` defaults unknown model
strings to `ModelPricing::SONNET`, and `ornith:tuned-32k` is not recognized as
free. This corrupts cost reporting for self-hosted models.

### 6. Non-determinism in the direct semantic verifier

In one explicit-route diagnostics run, the direct verifier call returned
`direct_error: "empty_completion"` while the production path passed. In the
recorded rerun, the direct call returned `verdict: "fixable"` and passed. The production path succeeded both times. The empty completion is consistent with
a thinking model using the direct call's 512-token budget before producing
visible text, but one sample is not enough to prove the cause. The direct call
now uses the configured effective max-token budget (fixed above).

## Harness findings

- **Auto-memory artifact:** With auto-memory enabled, `fix_ledger` created
  `.clawde/AGENTS.md` in the temporary project at session end. No model tool
  call wrote it; it was produced by Clawde's session-memory extraction. The
  harness now excludes that path from the model diff and sets
  `CLAWDE_DISABLE_AUTO_MEMORY=1` for isolated runs.
- **Scoring corrections:** The original checks passed a wrong `repo_locate`
  answer because the regex matched `Auto` inside `free/auto`; this was
  tightened. `no_tool_errors` was replaced with
  `recovered_from_tool_errors` so normal failed test iterations are not
  counted as harness failures. `diagnose_ledger` gained the
  `no_false_test_claim` check after the amount-discount explanation.
- **Script:** `scripts/eval/ollama_agent_audit.py` contains the fixture,
  runners, checks, and report generation. It rejects loopback Ollama hosts.

## Bottom line

`ornith:tuned-32k` is useful for local agentic work in Clawde: it batches
tool calls, recovers from failed commands and tests, keeps constraints across
session resume, and handles real multi-file edits. It is not reliable as an
unsupervised solver on spec-heavy tasks. It missed an integer-type edge,
misread one test, and hallucinated the `free/auto` routing answer after
reading the relevant function. The Clawde integration defects found by the audit — Ollama semantic-model
routing, local-model pricing, the direct verifier token budget, and the fixer
parser — were fixed after this run; see Follow-up fixes.
