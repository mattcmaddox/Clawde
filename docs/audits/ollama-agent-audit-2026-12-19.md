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
- The five-task audit was not fully rerun immediately after these fixes; the
  second live verification pass below covers the full suite with the later
  context-default and native-transport fixes.

## Second live verification pass (2026-12-19, `clawde 0.3.9+1229`)

A second pass verified the Ollama context-default and native-transport fixes
against the same remote host (`ornith:tuned-32k`, Ollama 0.40.21).

### Fixes verified

- **Server default context:** `/api/show` parsing now separates the modelfile
  `parameters` (including `num_ctx 32768`) from the `model_info` architecture
  ceiling (`262144`). The modelfile `num_ctx` wins. Defaults are cached as
  `ollama-model-defaults.json` under the Clawde state directory and refreshed
  in the background; headless runs wait up to 2.5s for the first probe, and
  `/context`, `/ctx-viz`, and `/ollama options` refresh boundedly before
  display. Context resolution precedence is explicit `num_ctx` override, then
  cached server default, then registry/fallback.
- **Native chat shaping:** tool results now map the historical tool-call id to
  the function name for Ollama's `tool_name` field, assistant tool-call history
  uses JSON-object arguments, and user images convert from OpenAI `image_url`
  parts to native base64 `images`. `/api/tags` and `/api/show` probes use a 10s
  timeout; a chat 404 for a model `/api/tags` still advertises is retried once
  after 250ms; connect/timeout failures name the configured host.
- **TUI `/ollama`:** selecting a model keeps the screen open on the config view
  with the new model's server defaults loaded (observed `num_ctx 81920` for the
  4B coder model). A rejected option edit clears its footer error on Esc; valid
  option edits persist immediately and refresh the live context window.

### Live checks

`python3 scripts/eval/ollama_integration_probe.py --host http://<ollama-host>:11434 --model ornith:tuned-32k` **passed 9/9** in 40s:

| Check | Result |
|---|---|
| Plain completion | `pong`; provider `ollama`, model `ornith:tuned-32k`, `cost_usd 0.0` |
| Long context | 25,240 input tokens; replied `7391`; runner `context_length 32768` |
| Local cost | `cost_usd 0.0` |
| Explicit `num_ctx 16384` | 11,271 input tokens; replied `5824`; runner `context_length 16384` |
| Clear override | runner reloaded at `context_length 32768` |
| `keep_alive 600` | runner loaded; `expires_at` +600s |
| `keep_alive 0` | runner removed from `/api/ps` |
| Missing model | exit 1 in 1.6s: `Model not found: unknown` |
| Closed host port | exit 1 in 1.5s: `Cannot connect to Ollama at ...` |

TUI checks in tmux (120x40, scratch home):

- `/ollama` displayed `num_ctx 32768`, `temperature 0.2`, `top_p 0.95`,
  `top_k 20`, and `stop "<|im_end|>"` as `model default` values.
- Switching to `brnpistone/Qwen3.5-4B-AgentCoder-q6-k:latest` kept the dialog
  on the config view and refreshed the context default to `81920`.
- Invalid `num_ctx` input (`abc`) showed `Invalid Ollama option: num_ctx must be
  a positive integer...`; Esc cleared it and canceled the edit.
- Editing `num_ctx` to `16384` persisted it and `/context` showed `0 / 16.4k`;
  clearing the field unset it and `/context` showed `0 / 32.8k`.

Audit harness re-runs with the new binary:

| Task | Checks | Wall time | Notes |
|---|---:|---:|---|
| `diagnose_ledger` | 7/7 | 9m 57s | All six root-cause groups plus README contracts; no file changes |
| `multi_turn_quotes` | 15/15 | 4m 53s | Retained constraints across resume; hidden tests pass |
| `repo_locate` | 5/5 | 22s | Correct signature and `free/auto` routing |
| `diagnostics_live` | 8/8 | 1m 04s | Native, bare route, explicit route, direct and production semantic checks |
| `fix_ledger` | 7/10 | 13m 27s | Native `Read`/`Write`/`Edit`/`Bash` worked and edits stayed in scope; 2 visible tests still failed, hidden suite failed, final reply empty after thinking-only `max_tokens` |

`diagnose_ledger` is slow on the 9B model: 300s and 420s per-task timeouts cut
it off before the final reply, while the 900s run passed 7/7.

`fix_ledger` was model-limited this pass. It edited all five allowed ledger
files and ran the test suite five times, but left
`test_total_refreshes_after_add` and
`test_monthly_summary_keys_by_month_and_currency` failing and the hidden suite
still had rounding and integer-quantity failures. The final model call produced
only thinking (15,801 output tokens) and ended with `max_tokens` even after
Clawde's thinking-only retry; the earlier 9/10 run remains the best recorded
result for that task.

### Follow-up after the second pass

- **Thinking-only retry:** Ollama now reports thinking-only output as
  reasoning tokens (`eval_count` when there is thinking and no visible text or
  tool calls). The thinking-failure classifier treats a thinking-only turn
  stopped at `max_tokens`/`length` as budget-eaten, raises the retry budget,
  and sends top-level `think: false` on the Ollama retry only. A new `think`
  option (`/ollama set think false`) persists the control when wanted.
- **Missing-model error:** `/api/chat` 404 now reports the requested model
  (`[ollama] Model not found: <tag>`) instead of `unknown`; the live probe
  asserts the tag appears in the error.
- **Capabilities:** `/api/show` `capabilities` are parsed and cached with the
  defaults, shown in `/context`/`/ctx-viz`, `/ollama` server info, and
  `/ollama options`, and used for per-model tool/image gating and image mode.
- **Stream-json progress:** headless `--output-format stream-json` emits
  `{"type":"thinking_delta","thinking":"..."}` events during reasoning
  deltas; plain-text and `json` output remain unchanged.

Verification after the follow-up (2026-12-19):

- `cargo check --workspace`, `cargo clippy --workspace --all-targets -- -D
  warnings`, and focused tests for the native transport, thinking-failure
  classifier, Ollama query retry, CLI stream events, and TUI capability
  inspector passed.
- `python3 scripts/eval/ollama_integration_probe.py --host <ollama-host>:11434
  --model ornith:tuned-32k` passed **9/9**, including the missing-model error
  `[ollama] Model not found: clawde-probe-missing:latest`.
- Live stream-json check on `ornith:tuned-32k`: a reasoning prompt emitted 213
  `thinking_delta` events (672 chars, 10.4s) before the answer; setting
  `think: false` emitted 0 thinking events and answered in 5.4s. TUI `/context`
  showed `Mode: enabled`, `Wire: provider default (model reports thinking)`,
  `Context window: 32.8k`, and `Capabilities: tools`.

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
