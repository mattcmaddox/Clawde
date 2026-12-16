# Merge study: Clawde + OpenCodeRust / IronCode

Status: implemented. Phases 1-2 and the §10 request-shape items landed
(2026-12-16); §1 and §10 keep the original study numbers from a shallow clone
of both donors on 2026-12-14 (`git clone --depth 1`) and from this tree.

## 1. The three projects

| | Clawde | OpenCodeRust (`ChrisFeldmeier/OpenCodeRust`) | IronCode (`KSD-CO/IronCode`) |
|---|---|---|---|
| Language | Rust only | Rust only | TypeScript/Bun + Rust `cdylib` |
| Size | 359,993 lines, 430 files, 15 crates | 89,698 lines, 20 crates | 90,424 TS lines (225 files) + 9,029 Rust lines (1 crate) |
| Licence | GPL-3.0 | MIT | MIT |
| Shape | TUI agent, multi-provider, free-tier router, ACP, gateway, Katban | TUI, CLI, HTTP server, SQLite sessions, LSP, plugin bridge | Fork of OpenCode; Rust does PTY, grep, edit, BM25, git, permissions |
| Rust is | the product | the product | a performance sidecar behind FFI |

Clawde crate sizes (lines): `tui` 97,367, `core` 54,333, `api` 51,056,
`query` 41,637, `commands` 30,053, `tools` 21,651, `katban` 20,078, `cli`
20,126, `gateway` 9,271, `mcp` 5,554, `acp` 3,305, `plugins` 2,696, `bridge`
1,748, `buddy` 1,118.

OpenCodeRust crate sizes: `tui` 21,418, `provider` 17,489, `session` 14,115,
`tool` 8,897, `server` 6,832, `cli` 5,551, `config` 3,730, `mcp` 2,376,
`plugin` 1,951, `agent` 1,792, `storage` 1,263, `lsp` 975, `util` 900,
`permission` 807, `grep` 330, `watcher` 303.

IronCode Rust modules (`packages/ironcode/native/tool/src`): `lib.rs` (FFI,
2,035), `indexer` 1,082, `edit` 632, `terminal` 553, `vcs` 489, `shell` 420,
`bm25` 351, `watcher` 299, `file_ignore` 220, `grep` 187, `permission` 156,
`fuzzy` 114, `wildcard` 108.

## 2. Licence decides the direction

Clawde is GPL-3.0; both donors are MIT. MIT code can go into Clawde while
keeping the MIT copyright notice. Clawde code cannot go into either donor
unless that whole work becomes GPL-3.0.

**Therefore: merge into Clawde.** Keep a `NOTICE`/file header on every ported
file with the donor repo, commit, and MIT notice. Do not copy donor code into
`npm/`, `public/`, or any non-GPL artefact.

## 3. Feature matrix (1-5)

Scale: 1 = missing, 2 = minimal, 3 = usable, 4 = strong, 5 = best of the
three. A rating compares only these three projects. It is a code-reading
judgement, not a benchmark.

| # | Feature | Clawde | OpenCodeRust | IronCode | Evidence |
|---|---|---:|---:|---:|---|
| 1 | Interactive TUI | 5 | 3 | 4 | Clawde `tui` is 97k lines with themes, dialogs, diff viewer, sessions, configurable keys. OPR is 21k with sidebar, presets. IronCode is a TS fork with git panel, terminal, narrow layout. |
| 2 | Headless CLI / print mode | 4 | 4 | 4 | All three have non-interactive runs. Clawde adds `--print`, `--image`, `--agent`. |
| 3 | Provider breadth and auth | 5 | 4 | 4 | Clawde `api` is 51k lines with OAuth, device code, models.dev, custom providers. OPR has 25 provider files. IronCode has auth and a provider registry. |
| 4 | Free-tier router, key rotation, cooldowns | 5 | 2 | 3 | Clawde `FreeProvider`, `KeyRotatingProvider`, `KeyRing`, health poller, 11 upstreams. IronCode has multi-account round-robin only. |
| 5 | Session store, branch, revert, share | 4 | 4 | 4 | Clawde JSONL store with branching, non-destructive revert, share export, SQLite index. OPR has SQLite schema (sessions, messages, parts, todos), revert, snapshot. IronCode has revert, share, snapshot, storage. |
| 6 | HTTP server / session API | 2 | 5 | 4 | Clawde gateway has 6 routes, all model-facing (`/v1/chat/completions`, `/v1/responses`, `/v1/models`, `/v1/models/{id}`, `/healthz`, `/status`). OPR `routes.rs` is 4,721 lines with session, message, stream, diff, file, find, permission, MCP, config, project, PTY. IronCode has 12 route files. |
| 7 | LSP client methods and tool | 3 | 4 | 4 | Clawde has hover, definition, references, document symbols, diagnostics. OPR adds rename, typeDefinition, implementation, completion, workspace/symbol, call hierarchy, and wait-for-diagnostics. |
| 8 | LSP server registry | 2 | 2 | 5 | Clawde `seed_with_defaults` knows 4 servers. OPR leaves servers to config. IronCode `lsp/server.ts` (2,052 lines) lists about 28 servers with ids, extensions, commands, root markers. |
| 9 | File watcher | 1 | 4 | 4 | Clawde has no `notify`; `query/src/context_refresh.rs` only polls mtimes of tracked files. OPR `opencode-watcher` uses notify + broadcast + debounce + ignore globs. IronCode `watcher.rs` uses notify + globset + queue. |
| 10 | Edit matching strategies | 2 | 5 | 4 | Clawde `file_edit.rs` is exact match only. OPR `edit/replacers.rs` has 9 strategies (simple, line-trimmed, block-anchor, whitespace-normalized, indentation-flexible, escape-normalized, trimmed-boundary, context-aware, multi-occurrence) and LSP diagnostics after edit. IronCode `edit.rs` has the same 9 as plain functions. |
| 11 | Patch (add/update/delete/move) | 3 | 4 | 4 | Clawde `apply_patch.rs` handles update hunks and `dry_run`, no add/delete/move headers. OPR supports all four operations. IronCode TS patch supports all four. |
| 12 | Search: grep / glob | 3 | 3 | 4 | Clawde tools are feature-rich but call `git check-ignore` as a subprocess per directory/path (`git_utils::is_ignored`). OPR uses plain `walkdir`. IronCode uses `ignore::WalkBuilder` (gitignore-aware) + `globset`. |
| 13 | Local semantic code index | 1 | 2 | 5 | Clawde has none. OPR `codesearch` calls Exa MCP (remote). IronCode has local BM25 + tree-sitter for 13 languages with incremental update/remove through the watcher. |
| 14 | Web fetch conversion and media | 3 | 4 | 3 | Clawde has custom `strip_html`, an extra LLM "semantic extraction" call for edge-case HTML, and a config-dir cache. OPR converts HTML to Markdown with `html2md`, attaches images as base64, retries, caps at 5 MB. IronCode Rust fetch is marked experimental; TS uses Turndown. |
| 15 | Prompt-injection guard | 1 | 1 | 2 | Only IronCode has one, and it is 4 exact substring checks in `prompt-injection-blocker.ts`. It is a warning, not a security boundary. |
| 16 | Web search backends | 4 | 3 | 3 | Clawde has SearXNG, Firecrawl, DuckDuckGo with failover. OPR and IronCode call Exa MCP. |
| 17 | Permission engine | 5 | 3 | 3 | Clawde has risk tiers, per-command bash classifier, risk ceiling, path rules, MCP trust, env-guarded tests. Donors have wildcard allow/deny/ask rulesets with shell arity. |
| 18 | Shell and PTY | 4 | 3 | 4 | Clawde runs in a real PTY and keeps cwd/env across calls, with risk classification and background tasks. IronCode has `portable-pty` terminal sessions and tree-sitter-bash parsing. |
| 19 | MCP | 4 | 4 | 3 | Clawde and OPR both have client, OAuth, resources/tools. IronCode has MCP plus routes. |
| 20 | Plugins and hooks | 3 | 4 | 3 | OPR has a subprocess bridge with TS plugins and hooks around tool definition/execute. Clawde has a native manifest/loader/marketplace/hooks set. |
| 21 | Skills, agents, workflows | 4 | 3 | 4 | Clawde has bundled skills, subagents, teams, plan/spec/verify/goal loops. IronCode has 24 `SKILL.md` files including QA, review, ship, retro, caveman. |
| 22 | Compaction and context control | 5 | 4 | 4 | Clawde `query` is 41k lines with compaction, relevant-context selection, verify, memory. OPR has compaction, summary, instruction loading. IronCode has compaction/summary TS. |
| 23 | Git / VCS integration | 3 | 3 | 4 | Clawde and OPR shell out to git. IronCode has `git2` in `vcs.rs` and a TUI git panel. |
| 24 | Format, lint, test, verify loop | 5 | 2 | 3 | Clawde has formatter-after-edit, `RunTests`, `RunLints`, project detection, verify crate and sandbox, spec gates. OPR has a formatter status route only. IronCode has a format module. |
| 25 | ACP / IDE integration | 4 | 3 | 3 | Clawde has a dedicated 3.3k-line `acp` crate. Both donors have an ACP mode. |
| 26 | Chat bridges (Telegram/Discord/Slack) | 1 | 1 | 4 | Clawde has `bridge` (1.7k lines) only. IronCode ships three bridge packages. |
| 27 | Admin board and web chat (Katban, Cat Chat) | 5 | 1 | 1 | Clawde only. |
| 28 | Cross-platform support | 2 | 3 | 4 | Clawde CI is Linux only (Windows and macOS dropped by decision records). IronCode ships Windows/macOS/Linux builds. |
| 29 | Extras (computer use, voice, buddy) | 4 | 1 | 1 | Clawde has computer use (gated), voice, buddy, cron, monitor. |

Unweighted totals: **Clawde 97, OpenCodeRust 89, IronCode 102**.

The total does not pick the donor. IronCode's points live mostly in
TypeScript that would bring a second runtime and a second config format.
OpenCodeRust is 100% Rust and its high scores are in surfaces Clawde has not
built. Read the drop list in §4, not the sum.

## 4. What Clawde should drop in favor of donor code

These are places where Clawde's own code is weaker and the donor version
should replace it. Everything else stays.

| Clawde item to drop | Replace with | Why | Effort | Risk |
|---|---|---|---|---|
| `tools/src/file_edit.rs` exact-string matcher (keep line-ending preservation, formatter hook, `match_sites_clause`, metadata) | OpenCodeRust `edit/replacers.rs` `CompositeReplacer` (9 strategies). IronCode `edit.rs` is the same algorithm if the trait shape is unwanted. | Exact-only edits fail on indentation or whitespace drift. A strategy that finds more than one candidate must fail with the candidate list, never guess. Run exact first and report the strategy used. | S-M | Medium: write path, needs strategy tests |
| `tools/src/apply_patch.rs` update-only parser (keep `dry_run` and the tool name) | OpenCodeRust `apply_patch.rs` (add, update, delete, move) plus its post-edit diagnostics | Clawde cannot express add/delete/move headers. | S-M | Medium: file writes |
| `tools/src/web_fetch.rs` `strip_html()` and `semantic_extraction()` | OpenCodeRust `webfetch.rs`: `html2md` Markdown, image attachment, retry, 5 MB cap. Add IronCode's 4-string injection blocklist as a warning note only. | Removes a hidden model call per edge-case page and a cache under `config_dir()`. Markdown is what models read best. The blocklist is weak and must not be described as protection. | S | Low |
| `git_utils::is_ignored` in `tools/src/grep_tool.rs` and `tools/src/glob_tool.rs` | `ignore::WalkBuilder` + `globset`, as in IronCode `grep.rs`/`glob.rs` | `git check-ignore` runs as a subprocess per directory or path. The walker reads `.gitignore` once. Keep the permission checks, limits, and mtime sort. `git_utils` stays for real git commands. | S | Low |
| `core/src/lsp.rs` `seed_with_defaults` and the four `*_default()` constructors | IronCode `src/lsp/server.ts` data: server ids, extensions, commands, root markers (~28 servers) | Clawde knows 4 servers. Take the data table, not the TS spawn logic. | S | Low |
| `core/src/lsp.rs` method surface and `tools/src/lsp_tool.rs` 5 actions | OpenCodeRust `opencode-lsp`: rename, typeDefinition, implementation, completion, workspace/symbol, call hierarchy; add `touch_file(path, wait)` and call it after edits | The JSON-RPC client stays. Only the narrow method list is replaced. Keep Clawde's `action`/`file` naming. | S-M | Medium: LSP request shapes |
| `query/src/context_refresh.rs` `FileModificationTracker` polling | OpenCodeRust `opencode-watcher` (notify + broadcast + debounce + ignore globs) | Polling sees only files already in context. Watcher events feed the @-file index, TUI refresh, and the new code index. Keep the tracker as a fallback. | S | Low |

Not a drop, a new module: IronCode `bm25.rs` + `indexer.rs` + `codesearch.rs`
behind a real feature gate (local BM25 over tree-sitter symbols, 13
languages). `Grep` stays the exact-match path.

### Do not drop (keep Clawde)

- Free-tier router, `KeyRing`, key rotation, cooldowns, health poller.
- Permission engine, risk ceiling, `bash_classifier`.
- Query loop, compaction, relevant context, verify, spec/plan gates.
- TUI, provider layer, OPR provider crate is smaller and has no free router.
- ACP crate, Katban, Cat Chat, buddy, voice, computer use.
- JSONL session store with branching (the 392-line SQLite is only an index).
- `web_search` (SearxNG/Firecrawl/DuckDuckGo failover beats Exa-only).
- Formatter, `RunTests`, `RunLints`, verify loop.
- Clawde's `apply_patch` tool name and `dry_run`.

## 5. What not to take from the donors

- **OpenCodeRust TUI** (21k lines vs Clawde 97k), **provider layer** (17k vs
  Clawde 51k), **session prompt loop** (4,477 lines vs Clawde's 41k query
  crate). Clawde is ahead.
- **IronCode's FFI surface**: `unsafe extern "C"`, `CString::new(json).unwrap()`
  and raw pointers throughout `native/tool/src/lib.rs`. Take the algorithm
  modules and delete the FFI layer; do not add a `cdylib` to Clawde.
- **IronCode's GRL rule engine** (`rust-rule-engine`) for bash arity: a heavy
  dependency for a table that `core/src/bash_classifier.rs` (781 lines) already
  covers.
- **IronCode's last-match-wins wildcard permission engine**: it conflicts with
  Clawde's risk-ceiling semantics. Do not run two decision systems.
- **IronCode's TS core, chat bridges and plugins**: a second runtime and a
  second config format. Porting content (skills) is fine; porting the runtime
  is not.
- **IronCode's `git2` rewrite of git**: 27 call sites in Clawde; shelling out
  keeps git config, credential helpers, and hooks working. Revisit only if a
  real need appears.
- **OpenCodeRust `codesearch`** (Exa MCP) and **websearch** (Exa MCP): remote
  only, no local index.

## 6. Conflicts with Clawde's rules (read before porting)

Both donors fail Clawde's gates, so every port is a rewrite of error paths,
not a copy. Counts: OpenCodeRust 292 `unwrap()` and 127 `expect()`;
IronCode native 214 `unwrap()`.

- No `unwrap`/`expect` in production paths. OpenCodeRust's
  `get_watcher()`/`init_watcher()` `expect` and IronCode's FFI `CString::new(..)
  .unwrap()` must become `Result` or a `OnceLock` initialiser that logs once and
  returns a disabled watcher.
- No type erasure to satisfy the compiler. OpenCodeRust's dialect quirks
  (`#![allow(ambiguous_glob_reexports)]`, `#[allow(deprecated)]`) do not carry
  over.
- A new feature name must gate code, or the feature-gate scan fails. Gate the
  code index behind a real `cfg`, or do not declare a feature.
- Tokio file writes need `flush()`; the flush audit covers new writes.
- New tests must not touch real settings, keybindings or state, and tests that
  mutate env must take the crate `ENV_LOCK`.
- A new workspace member needs `[lints] workspace = true`.
- Permission semantics are fixed: `[a]` raises a risk ceiling, it does not
  bypass.

## 7. Ranked work

### Phase 1 — small, isolated, low risk

1. **LSP expansion** (`crates/core/src/lsp.rs`, `tools/src/lsp_tool.rs`):
   method set from OpenCodeRust, server table from IronCode, `touch_file`
   wait-for-diagnostics. Tests: JSON shaping and URI helpers only.
2. **File watcher** (`crates/core/src/watcher.rs`, new): OPR shape, `notify` in
   `[workspace.dependencies]`. Consumers: @-file cache, TUI refresh, index
   invalidation.
3. **Fuzzy edit replacers** (`tools/src/file_edit.rs`): OPR `CompositeReplacer`
   with the exact-first rule, ambiguity refusal, and strategy tests. Keep EOL
   logic.
4. **Grep/glob ignore walker**: drop `git check-ignore` subprocess calls for
   `ignore::WalkBuilder` + `globset`.
5. **`apply_patch`**: add/delete/move from OPR; keep `dry_run`.
6. **Web fetch**: `html2md` Markdown, image attachment, retries; remove the
   `strip_html` path and the LLM extraction call; add the injection blocklist
   as a note only.

### Phase 2 — medium

7. **Gateway session API** (`crates/gateway`): add OPR-shaped `/event` (SSE),
   `/session`, `/file`, `/find`, `/permission` routes next to the existing
   `/v1` router. Same bearer auth and loopback read gate. Failed writes
   report in the body.
8. **Request-shape cleanup** (see §10): one prompt assembly path, drop the
   literal boundary marker before the wire, per-model sampling table, core
   tool set by default, truncation priority. This is not a donor port; it
   fixes Clawde behaviour.
9. **Model-family system prompt templates** from the donors' six prompt
   files (rewrite, no donor branding). Depends on 8.
10. **BM25 code index**: IronCode `bm25.rs` + `indexer.rs` + `codesearch.rs`
    behind a `code_index` feature. Expose one read-only tool; keep `Grep`.

### Phase 3 — only if a consumer exists

11. **SQLite repository layer** (`core/src/sqlite_storage.rs`): compare OPR's
    tables with Clawde's JSONL schema first. Migration, not a port; needs a
    decision record and a real-transcript test.
12. **Skills content**: port 4-6 IronCode `SKILL.md` prompts (`verify`,
    `code-review`, `security-review`, `tdd`) into `bundled_skills.rs` with
    attribution.

## 8. Checks per phase

Run from `src-rust/`:

```bash
cargo fmt --all
cargo check --workspace
cargo check -p clawde-tui --tests        # cargo check skips test targets
cargo clippy --workspace --all-targets -- -D warnings
cargo test --package clawde-<crate>      # the crate the change lives in
```

Then the guards the change touches: `scripts/audits/feature-gate-scan.py` if a
`Cargo.toml` changed, `scripts/audit-tokio-file-flush.py` for new file writes,
`scripts/audit-env-tests.py` for new env-mutating tests, and
`python3 scripts/probes/idle-cpu-probe.py --binary src-rust/target/debug/clawde`
if the TUI repaint path changed.

## 9. Recommendation

Take OpenCodeRust as the main donor: same language, same runtime, and its high
scores are in surfaces Clawde has not built (watcher, LSP breadth, HTTP
session API, edit replacers). Take IronCode as an algorithm and data donor
only (LSP server table, BM25 + tree-sitter index, grep/glob walker pattern).
Start with Phase 1 items 1-6: they are independent, testable offline, and add
no new runtime.

## 10. One question to the same model: what the model receives

Read from the code on 2026-12-14. This is not a live benchmark. When one
question goes to the same pinned model, the three projects do not send the
same request.

| | Clawde | OpenCodeRust | IronCode |
|---|---|---|---|
| System prompt source | `core/src/system_prompt.rs` generic prompt + `cli/src/system_prompt.txt` + `ContextBuilder` context + AGENTS.md | `SystemPrompt::for_model()` picks one of 6 templates by model id + `SystemPrompt::environment()` | `SystemPrompt.provider(model)` picks one of 6 templates by model id (agent prompt overrides) + env + `InstructionPrompt.system()` |
| Prompt stacking | Two overlapping generic prompts: `cli/src/main.rs` builds `system_prompt.txt` + context + AGENTS.md, stores it in `QueryConfig::system_prompt`, and `runner/prompt.rs` passes it as `custom_system_prompt` to the additive builder (`replace_system_prompt` is false). Output: default prompt, then `<custom_instructions>` with the second prompt, git status and AGENTS.md | One template, then env, then per-file instructions when a file is read (`inject_instruction_prompt`) | One template (or agent prompt), then env, then AGENTS.md/CLAUDE.md from the tree, config and global files |
| Prompt size (static) | About 5 KB core + 2 KB `system_prompt.txt` + context + AGENTS.md + memory + task context | 8-15 KB template + env | 7-15 KB template + env + instructions |
| Dynamic boundary | `__SYSTEM_PROMPT_DYNAMIC_BOUNDARY__` is inserted by `build_system_prompt` and never split or removed. No provider adapter reads it. It is sent as literal text to every model | No marker | No marker |
| Tools on the wire | About 50 built-ins (`all_tools()`) + `Agent` + MCP wrappers. `enabled_tools` only trims prompt guideline text, not the tools array | 22 tools in `create_default_registry` | About 17-20 in `ToolRegistry.all()` |
| Sampling defaults | Temperature/top_p/top_k are `None` unless set in config; only effort `Low` sets 0.0 | `temperature_for_model` / `top_p_for_model` / `top_k_for_model` (qwen 0.55, kimi 0.6, gemini 1.0 + top_p 0.95 + top_k 64, ...), plus per-model options | Same table in `ProviderTransform.temperature/topP/topK` + model options |
| Reasoning default | Effective effort is resolved to `Medium` when unset (`reasoning_depth::decide` base). Sends a 5,000-token thinking budget where supported, `reasoningEffort: medium` on OpenAI-family, `thinking: enabled` on DeepSeek, thinking on for Z.AI/Poolside. Adds the `## Reasoning before acting` prompt block | Model options enable thinking where the model needs it (gpt-5 medium, gemini includeThoughts, zai enabled); variants are opt-in | Same shape as OPR |
| Model stability | Default `free/auto` reorders upstreams by keyword task class on every request (`attempt_plan_task`); a plain question classifies as `CodeGeneration` and can land on any preferred upstream | Pinned provider/model; no free router | Pinned provider/model; optional round-robin |
| Truncation | The `max_total_tokens` quirk cuts the system message from the end to fit tools + prompt. It is set only on the Groq factory today (`max_total_tokens: 7500`); the same path runs for any provider that sets it. The tools array alone is about 20 KB; the Groq comment records a live request of about 46 KB / 10,211 tokens | Provider-specific message transform; no system-prompt chop | Same |

### Findings that explain weak Clawde answers

1. **The prompt is stacked, not composed.** `cli/src/main.rs` builds one
generic prompt, and the query loop wraps it in a second generic prompt. The
model sees two sets of coding-agent rules and two identity lines, one of which
says "AI coding assistant by Anthropic". The donors send one system prompt.
2. **A cache marker leaks into the text.** `SYSTEM_PROMPT_DYNAMIC_BOUNDARY` is
never handled by any provider; every model reads the literal marker. The
donors send no marker.
3. **A plain question drags about 50 tool schemas.** Clawde sends ~20 KB of
tools; the donors send ~15-20 tools. With the stacked prompt, the full request
is about 46 KB. On a provider with `max_total_tokens` set, the adapter
(`openai_compat.rs`) truncates the system message from the end, cutting env,
memory, task context, tool hints and the tail of the AGENTS.md block.
Instructions silently disappear. Only the Groq factory sets the quirk today;
do not use Groq to test this. Verify with the adapter unit tests and a
loopback mock (§11).
4. **The model is often not the same one.** With the default `free/auto`, the
keyword classifier decides the upstream order on each request. A short
general question falls into `CodeGeneration` (openrouter, cerebras, poolside,
groq, cline); a question that starts with "why" or "how" goes to `Reasoning`
(google first). For a same-model comparison, pin `provider/model`. Do not use
Groq; use a non-Groq upstream such as `cerebras/gpt-oss-120b` or
`google/gemini-2.5-flash`.
5. **Reasoning is on by default for many models.** `Medium` is the base
level, so every thinking-capable upstream gets thinking parameters even for a
simple question, and on 8k-cap upstreams a 5,000 thinking budget leaves
little room for the answer. The donors enable thinking per model where it
belongs, and expose stronger levels as opt-in variants.
6. **No model-family prompt or sampling defaults.** The donors pick a prompt
template and sampling values from the model id. Clawde sends one prompt and
no temperature for every model.

### Good ideas marked to take

- [x] **Model-family prompt templates** (OpenCodeRust `opencode-session/src/
  prompt_templates/`, IronCode `session/prompt/`): six buckets selected by
  model id. Rewrite the text for Clawde and drop donor branding. Fixes the
  one-prompt-for-all-models gap.
- [x] **One prompt assembly path**: `cli/src/main.rs` no longer pre-builds a
  prompt; it passes git status, platform, AGENTS.md and date through
  `QueryConfig::session_context` and lets the query loop own the single
  system-prompt assembly. `system_prompt.txt` is removed.
- [x] **Boundary marker handling**: split on the marker only to attach
  Anthropic `cache_control` blocks (OpenCodeRust `apply_caching`), and strip
  the marker for OpenAI-compatible, Google, Bedrock and Ollama providers.
- [x] **Per-model sampling table** (OpenCodeRust `transform.rs`,
  IronCode `transform.ts`): temperature, top_p, top_k and model options. Port
  as a pure function with tests.
- [x] **Core tool set by default**: `CORE_TOOL_NAMES` (15 tools) is sent on
  the first request; built-in tools outside it are deferred behind
  `ToolSearch`, which activates them for subsequent turns. Custom and MCP
  tools stay disclosed. `config.deferAdvancedTools: false` restores the full
  set.
- [x] **Truncation priority**: the `max_total_tokens` path in
  `openai_compat.rs` drops old history before the current task, then the
  `<memory>` block, then the optional tool-use guidelines. The system prompt
  is never cut from the end.
- [x] **Per-file instructions on read**: `Read` adds nested `AGENTS.md` files
  below the working directory to the result, once per session per file
  (`core::context::nested_agents_md_for_read`).
- [x] **Short mode reminders**: mode presets, persona decision knobs and Plan
  Mode guidance are one compact `<system-reminder>` message inserted when the
  posture changes (`query::mode_reminder`), not long system-prompt blocks
  appended every turn.

## 11. Test plan for §10 (no Groq)

Do not use Groq for any live test or probe. Use one pinned non-Groq upstream.

1. **Same-model answer comparison.** Pin `cerebras/gpt-oss-120b` or
   `google/gemini-2.5-flash` with `--provider` / model, never `free/auto`.
   Ask the same short question in Clawde, OpenCodeRust and IronCode. Record
   the answer and the provider/model shown for the turn.
2. **Request-body check (no live model).** Run a debug build with a scratch
   `CLAWDE_HOME`, a seeded key, and a loopback mock:
   `CLAWDE_FREE_BASE_URL_CEREBRAS=http://127.0.0.1:<port>/v1` (or
   `CLAWDE_FREE_BASE_URL_GOOGLE`). Send one question and log the JSON body.
   Assert: one prompt (no stacked `system_prompt.txt`), no
   `__SYSTEM_PROMPT_DYNAMIC_BOUNDARY__` text, tool count, and the exact
   system string. Debug builds restrict the override to loopback.
3. **Truncation path.** Do not test it through Groq. Cover it with the
   existing `cargo test --package clawde-api` `max_total_tokens_*` tests and a
   loopback mock. After the fix, assert that the kept sections are the core
   prompt and current task, not the head of a stacked prompt.
4. **Do not add new probes that mock Groq.** Existing Groq mocks in
   `scripts/probes/` stay as they are unless the change touches them; new
   request-shape probes use Cerebras or Google.
