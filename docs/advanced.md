# Advanced Features

This document covers Clawde's advanced capabilities beyond basic coding assistance.

---

## Extended thinking

Extended thinking gives the model additional computation budget to reason through hard problems before it responds.

### Commands

```
/thinking          Toggle extended thinking on or off for the session
/effort <level>    Set the effort level: low, medium, high, or max
```

### CLI flags

```
clawde --thinking <tokens>    Set a specific token budget for thinking
clawde --effort <level>       Set the effort level (low/medium/high/max)
```

### Effort levels

| Level | Description |
|---|---|
| `low` | Minimal thinking; fastest responses |
| `medium` | Moderate reasoning; balanced speed and quality |
| `high` | Deep reasoning; best quality for most tasks |
| `max` | Maximum available budget; reserved for Opus-class models |

The `max` level is only supported by models that expose it in the API (currently the Opus 4.6 generation). Attempting to set `max` on an unsupported model will fall back to `high`.

Effort levels `low`, `medium`, and `high` persist to `~/.claude.json` across sessions. The `max` level is session-scoped for regular users. Numeric budget values (raw token counts) are always session-scoped.

**Environment variable override:** `CLAUDE_CODE_EFFORT_LEVEL` overrides the persisted setting for the current process. If this variable is set and conflicts with a `/effort` command, Clawde displays a warning.

### How the API maps levels

The effort parameter is passed directly to the Anthropic API for supported models. When no effort parameter is sent (the default), the API uses `high`. The displayed status bar reflects the effective level as `resolveAppliedEffort` computes it: env override, then session state, then persisted setting.

---

## Auto-compaction

The context window has a finite size. Auto-compaction automatically summarises the conversation history when token usage approaches the limit, keeping the session alive without interruption.

### How it works

Clawde tracks context usage after every model turn. The live context is the provider-reported input tokens (or a character estimate before the first response) measured against the active model's resolved context window. When usage reaches the auto-compact trigger fraction, Clawde summarises older history and keeps a recent tail.

- Default trigger: **75%** of the resolved window (`compact_threshold: 0.75`).
- Warning: **at least 80%** used, or **20,000 or fewer tokens remaining**.
- Critical: **at least 95%** used.

The `PreCompact` hook fires before compaction (exit code 2 blocks it). The `PostCompact` hook fires after.

### Controlling auto-compaction

- Set `compact_threshold` (0.0–1.0) in `~/.clawde/settings.json` to change the trigger fraction; `0` uses the 75% default.
- Toggle automatic compaction with `/auto-compact on|off`; `/compact` remains available manually.
- There is no separate blocking limit before the context window: requests are compacted at the trigger fraction and fail only if the provider rejects an over-limit request.

### Manual compaction

```
/compact [custom instructions]
```

Runs compaction immediately. Optionally pass custom instructions to guide the summary (e.g. `/compact focus on the database schema changes`).

---

## Build-tree disk hygiene

Building Clawde from a source checkout accumulates artifacts in
`<workspace>/target/debug` that cargo never garbage-collects beyond its own
incremental heuristics. A tree can grow to hundreds of GiB and fill the disk
with no signal until space actually runs out.

When you run Clawde from a source checkout (TUI or headless), a background
startup check measures the dev-profile tree and manages it if it is oversized.
Both tiers decide on measured rebuild cost and disk pressure — it never asks,
so there is nothing to answer and nothing to configure.

**Tier 1 — rustc's incremental cache** (`target/debug/incremental`), trimmed
automatically whenever the tree is over the threshold. Cargo never prunes stale
build stamp directories out of it, so it is the largest genuinely disposable
chunk: 4.5 GiB of a 12 GiB tree measured here. Dropping it costs one
non-incremental rebuild of the workspace's own crates (~14 s measured) and
leaves dependency rlibs, build-script output and the binary intact. If that
brings the tree back under the threshold, nothing else happens.

**Tier 2 — the rest of the dev profile** (`cargo clean --profile dev`), which
costs a full dependency rebuild and therefore has to earn it. It runs
automatically only when either:

- the tree is **3x the threshold** (120 GiB by default). That means real
  accumulation — stale rlibs from superseded dependency versions, which cargo
  never collects and only a full clean removes — rather than a working tree; or
- the filesystem is **below 10% free**, the situation this whole feature exists
  for, where a rebuild is nothing next to a full disk.

Anything else is logged and left alone. A merely-oversized tree on a roomy disk
is not worth minutes of rebuild: even with every cache trimmed, a built
workspace here holds ~9 GiB of legitimate artifacts.

Both tiers apply **only** to source checkouts — a binary installed with
`clawde upgrade` has no `target/` and this is a no-op — and only ever touch the
dev profile. `release` and cross-compile artifacts are never removed.

Neither tier runs while a build is in flight or **within 30 minutes of one**,
since `cargo clean` waits on the same lock cargo holds — an unchecked clean
would queue behind your build and then wipe the tree the moment it finished.

### Controlling it

| Setting | Effect |
| --- | --- |
| `diskCleanThreshold: 40` | Trim above 40 GiB (the default) |
| `diskCleanThreshold: 120` | Raise the threshold |
| `diskCleanThreshold: 0` | Disable the check entirely |
| `DISK_CLEAN_THRESHOLD_GIB=80` | Env override, wins over the config value |
| `CLAWDE_DISABLE_DISK_CLEAN=1` | Hard opt-out, regardless of config |

```json
{
  "diskCleanThreshold": 40
}
```

To reclaim the space by hand instead — cheapest first:

```bash
rm -rf target/debug/incremental   # tier 1: no dependency rebuild
cargo clean --profile dev         # tier 2: full rebuild
```

---

## Context window management

### /context

```
/context
```

Shows estimated tokens carried by the current conversation against the active model's resolved context window, with percentage used and a usage bar. Use `/compact` to reduce context usage.

Warning and critical thresholds are shown in [Auto-compaction](#auto-compaction): warning at 80% used or 20,000 tokens remaining, critical at 95% used.

### ctx-viz

```
/ctx-viz
```

Opens an interactive visualisation of context-window usage, including a category breakdown (conversation history, tool results, attachments). In headless mode it prints the summary and breakdown as text. Useful for identifying large files or long tool outputs that could be trimmed.

---

## Session management

Sessions are stored as JSONL transcripts under `~/.clawde/projects/<base64url(project-root)>/<session-id>.jsonl`. Each line is a JSON object representing a message or event in the conversation. The transcript is canonical for messages, the active branch, titles, synopsis, last prompt, and state events.

The per-session record at `~/.clawde/sessions/<id>.json` holds metadata only: model, effort, working directory, project root, tags, cost, tokens, and fork links. Older records that still hold messages migrate into their project transcript once at startup. The transcript directory is derived from the working directory's project root (the git root, or the working directory outside a repo).

Resume uses the session's saved working directory when it exists, rebuilds startup context (git state and `AGENTS.md`) there, and keeps new messages in that project's transcript. If the saved directory is missing, resume keeps the current directory and shows a warning. Directory switches show `Resumed session from <saved path>. Working directory is <path>.` in the TUI and on stderr in headless mode. `/move` re-homes the transcript to the destination project bucket and refreshes the same project state.

`/search` uses `~/.clawde/sessions.db`, a derived SQLite index. The store updates it on save, rename, and delete; lists and resume never read it. The two canonical stores are the per-project JSONL transcript and the metadata record; SQLite is search-only.

### Scope

No-ID resume and continue use the current project by default. `clawde --continue` and `clawde --resume` (no ID) pick the newest session in the current project. Add `--all-projects` to pick the newest session across every project. When the selected scope has no sessions, Clawde names the scope in a warning and starts a new session. Interactive and headless modes use the same rule.

Bare `/resume` picks the newest session for the current project. An explicit `/resume <id>` works from any project. `/session list` lists the current project; `/session list --all` lists every project with each session's project path. `/session prune` removes old sessions in the current project; `/session prune --all` covers every project. Explicit `/session delete <id>` works from any project.

The session browser (`/session`, `/resume`, `/history`) opens in Project scope and shows the scope and project path in its header. Press `Tab` to switch between Project and All projects. In All projects scope, each row shows its project path. The start screen names the project in its `Recent in <project>` header, shows `No saved sessions for this project yet.` when empty, and shows explicit `Start new session` and `Resume latest` actions when recents exist. Clawde never auto-resumes on startup.

External session import stays pending until the first prompt; the transcript stays empty on the start screen. Clawde shows `Found <N> <source> session(s) for <project>. Added to your first message.` with a pointer to `/import-config`. If that project's history was already imported, it shows a muted already-imported line. Resume, `/clear`, and `/new` clear the notice and discard the pending import watermark.

### Commands

| Command | Description |
|---|---|
| `/resume [id]` | With no ID, resume the most recent session in the current project. An explicit ID works from any project. Alias: `/continue`. |
| `/session [list [--all] \| delete <id> \| prune [--all] [days]]` | List or prune sessions for the current project, or use `--all` for every project. In the TUI, opens the interactive session browser. |
| `/history [filter]` | Browse this project's sessions. In the browser, `Tab` switches Project / All projects scope. |
| `/fork` | Fork the current session into a new branch with fresh UUIDs, preserving the full message history. |
| `/rename <title>` | Rename the current session. Appends a custom-title entry to the JSONL file. |
| `/export` | Export the current session transcript. |
| `/rewind` | Step back to an earlier point in the conversation. |

### JSONL transcript format

Every message in the transcript is a newline-delimited JSON object. The key fields present on most entries:

```jsonl
{"uuid":"<uuid>","parentUuid":"<parent-uuid>","type":"user","message":{...},"timestamp":1234567890}
{"uuid":"<uuid>","parentUuid":"<parent-uuid>","type":"assistant","message":{...},"timestamp":1234567891}
```

The `parentUuid` field forms a linked chain that allows Clawde to reconstruct the conversation tree. `/fork` rewrites all UUIDs while preserving the chain structure.

Special entry types include `summary` (compaction summaries), `custom-title` (from `/rename`), and various ephemeral progress indicators that are filtered out when reading the transcript for display.

### SDK access

The public SDK exports `getSessionMessages`, `listSessions`, `getSessionInfo`, `renameSession`, `tagSession`, and `forkSession` for programmatic access to session data.

---

## Worktree support

Subagents spawned via the `Agent` tool can operate in isolated git worktrees to avoid interfering with the main working tree.

### Tools

- `EnterWorktreeTool` — checks out a new worktree and switches the agent's working directory to it.
- `ExitWorktreeTool` — removes the worktree and returns the agent to the original directory.

### Custom worktree backends

For non-git repositories or specialised isolation requirements, the `WorktreeCreate` and `WorktreeRemove` hook events let you substitute an external worktree manager:

- `WorktreeCreate` receives `{"name": "<slug>"}` and must write the absolute path of the created directory to stdout.
- `WorktreeRemove` receives `{"worktree_path": "<path>"}` and is responsible for cleanup.

This means worktrees can be Docker containers, virtual machines, or any directory-backed isolation primitive.

---

## Plan mode

Plan mode restricts the model to read-only operations, allowing it to research a codebase and propose a plan before making any changes.

### Entering plan mode

```
/plan [description]
clawde --permission-mode plan
```

When in plan mode:
- Writes and command execution are denied until you leave plan mode — the permission manager allows read-only tools only.
- The model can read files, search, and reason freely.
- Leaving plan mode returns to the normal permission model.

### The plan-mode interview

For a non-trivial task — design, code work, debugging/architecture, or a verification run, the same definition the adaptive reasoning depth uses — the model interviews you before proposing anything:

1. It reads the files the task touches and the patterns they follow.
2. It presents a short plan together with its open questions.
3. It asks about the genuinely ambiguous items — requirements that conflict or are underspecified, a wide-reaching or hard-to-reverse change, several designs with materially different tradeoffs — through `AskUserQuestion`, one question at a time.
4. It waits for your confirmation. Writes stay denied until you confirm and leave plan mode.

Read-only lookups and mechanical edits skip the interview, so a quick question in plan mode stays an ordinary turn. A non-interactive run (`--print`, CI, gateway) never gets it, since there is no one to answer; `/plan <description>` injects the same procedure as turn instructions.

The `EnterPlanModeTool` and `ExitPlanModeTool` internal tools let the model announce the transition. The mode itself belongs to the session — `/plan`, `--permission-mode plan`, or the plan toggle — and the permission manager is what enforces it.

---

## Goal system

The goal system lets Clawde work autonomously across multiple turns toward a single, verifiable objective. Instead of prompting repeatedly, you set the goal once and Clawde iterates until the goal is complete, paused, or the built-in runaway guard fires.

### Setting a goal

```
/goal <objective>
/goal --tokens 250K Refactor the auth module to use JWT tokens
```

Once a goal is set, Clawde begins working immediately. It continues across turns without waiting for user input until one of these conditions is met:

- The model calls `GoalCompleteTool` with an audit summary and evidence
- You run `/goal pause` or `/goal clear`
- The runaway guard fires (200-turn hard limit)
- A token budget is set and exhausted

### Monitoring and controlling goals

```
/goal                  — show current goal status
/goal status           — show current goal status
/goal pause            — pause the active goal (you can resume it later)
/goal resume           — resume a paused goal
/goal clear            — delete the current goal entirely
/goal complete         — manually request a completion audit
```

### How completion works

When the model believes the objective has been met, it calls `GoalCompleteTool` rather than simply responding. This tool requires two arguments:

- `audit_summary` — a concise description of what was accomplished
- `evidence` — specific, verifiable evidence (files changed, tests passing, output produced)

Clawde displays both to the user before marking the goal complete. The model is expected to genuinely audit the outcome before calling; calling without real evidence is rejected.

### Goal status lifecycle

| Status | Meaning |
|--------|---------|
| `Active` | Goal is set and work is ongoing |
| `Paused` | Work paused by user; goal is preserved |
| `Completed` | Model called `GoalCompleteTool` with accepted audit |
| `Failed` | Runaway guard fired or budget exhausted |

### Disabling the goal system

```bash
CLAWDE_GOALS=0 clawde
```

Set `CLAWDE_GOALS=0` in the environment to completely disable goal-related commands and the `GoalCompleteTool`. Useful in environments where autonomous multi-turn execution is undesirable.

---

## Tool-loop safeguards

Clawde compares tool calls by name and canonical JSON arguments, and compares
raw results before adding system notices. If a call returns the same result
three times without an intervening state change, Clawde displays a possible-loop
warning and tells the model to vary its approach. A fourth unchanged result
ends the current query with a visible pause message rather than spending more
turns on the same call.

A successful write or a changed tool result clears the repetition evidence.
Failed writes do not. Autonomous continuation messages retain that evidence;
new user instructions start a fresh run. These checks also catch alternating
calls whose results remain unchanged. Existing goal, verification, and plan
budgets remain separate safeguards and may stop a run earlier.

---

## Managed agents

Managed agents enable a **manager-executor** architecture where a manager model delegates subtasks to one or more executor agents running in parallel. The manager reasons about the high-level plan; executors carry out individual tasks.

### Enabling managed agents

```
/managed-agents enable
```

Or apply a built-in preset:

```
/managed-agents presets               — list available presets
/managed-agents preset <name>         — apply a preset (configures all parameters)
```

### Architecture

```
User → Manager model
         ├─ Executor 1 (e.g., implementing feature A)
         ├─ Executor 2 (e.g., writing tests for A)
         └─ Executor 3 (e.g., updating docs)
```

The manager model is instructed not to execute tools itself; it delegates to executor agents and synthesizes their outputs. The executor model, turn limit, isolation flag, and concurrency setting configure the sub-agent tool and are injected into the manager prompt. At runtime, `max_concurrent_executors` is enforced by a shared semaphore that includes background executors; excess calls fail immediately with `max concurrent executors reached (N)`. Managed config also caps an explicit `max_turns`, and manager and executors share one `RunBudget` ledger that enforces the total budget and split policy before every provider dispatch on both the provider-streaming and Anthropic paths. See [`docs/plans/managed-agent-budgets.md`](plans/managed-agent-budgets.md) for remaining work.

### Configuration

```
/managed-agents configure manager-model  anthropic/claude-opus-4-6
/managed-agents configure executor-model anthropic/claude-sonnet-4-6
/managed-agents configure executor-turns 20
/managed-agents configure concurrent     3
/managed-agents configure isolation      on
```

Model format: `provider/model` (e.g., `anthropic/claude-opus-4-6`, `openai/gpt-4o`).

### Budget split policies

Control how the total token/cost budget is divided between the manager and executors:

| Policy | Command | Description |
|--------|---------|-------------|
| `shared` | `budget-split shared` | All agents draw from a single shared pool |
| `percentage` | `budget-split percentage:20` | Manager gets 20%, executors share the rest |
| `fixed` | `budget-split fixed:0.50:2.00` | Manager capped at $0.50, each executor at $2.00 |

```
/managed-agents budget 5.00           — set a total $5 budget (0 to clear)
```

`total_budget_usd` and `budget_split` are enforced by the shared `RunBudget` ledger for managed runs. Each provider dispatch reserves estimated maximum cost and settles actual usage afterward; a request that would cross the role cap or outer total is refused before dispatch. The CLI `--max-budget-usd` flag folds into the same policy as the smaller outer cap. Unknown-priced models fail closed while a USD cap is active; free providers price at `$0` and record token usage per model. Invalid configs (negative or non-finite caps, zero concurrency, percentage split without a total) are rejected before saving. See [`docs/plans/managed-agent-budgets.md`](plans/managed-agent-budgets.md) for design details.

### Viewing configuration

```
/managed-agents status
```

Configuration persists to `~/.clawde/settings.json` under `managed_agents`.

> **Preview feature.** The managed-agents API is under active development and may change in future releases.

---

## Speech modes

Speech modes change how the model structures its responses, trading naturalness for brevity. Useful in long sessions where verbose responses consume too many tokens or take too long to read.

### Caveman mode

Strips pleasantries, hedging phrases, transitional sentences, and articles. Output is dense and telegraphic.

```
/caveman             — full caveman mode (~75% token reduction)
/caveman lite        — remove pleasantries only (~40% reduction)
/caveman full        — compress sentences, drop articles (~75% reduction, default)
/caveman ultra       — maximum compression, imperative only (~85% reduction)
```

**Example (normal mode):**
> "I'd be happy to help with that. Let me take a look at the file and see what changes might be appropriate here."

**Example (caveman full):**
> "Look at file. Make changes."

### Cathead mode

The model adopts the voice of Cathead, a friendly cat who is also a fully capable coding assistant. Technical content (code, paths, errors) stays unchanged; prose leans on cat puns, purrs when something is positive or works, and meows for the occasional question.

```
/cathead           — activate the Cathead persona (persisted)
```

**Example (cathead):**
> "The borrow checker caught you, but that's an easy paw-sitive fix: move the immutable borrow out of scope first. Purrr-fect, compiles clean."

### Deactivating speech modes

```
/normal
```

Resets to the model's standard response style. Any active mode (caveman or cathead) is immediately deactivated.

---

## Headless mode

Headless mode runs Clawde non-interactively, suitable for scripts, CI pipelines, and programmatic orchestration.

### --print flag

```bash
clawde --print "refactor this function to use async/await"
clawde -p "summarise the changes in this PR"
```

Processes the prompt and exits after printing the final response to stdout. No interactive UI is shown.

Input can also be piped via stdin:

```bash
cat my_prompt.txt | clawde --print
echo "explain this code" | clawde -p
```

### --output-format

```bash
clawde --print --output-format json "..."
clawde --print --output-format stream-json "..."
```

| Format | Description |
|---|---|
| (default) | Plain text output — only the final assistant message. |
| `json` | Full message array as JSON. |
| `stream-json` | Newline-delimited JSON stream of messages as they arrive. |

`stream-json` is the format used by the Agent SDK transport. It emits every message event as it arrives, making it suitable for real-time processing pipelines. When a provider emits reasoning, stream-json includes `{"type":"thinking_delta","thinking":"..."}` progress events; plain-text and `json` output omit thinking and contain only the visible answer.

### --check-keys

```bash
clawde --check-keys
```

Runs the credential-store doctor headlessly — the same report as `/keys doctor` in the TUI. Prints the full report and exits `0` when both `auth.json` and `settings.json` loaded cleanly, `1` when either failed to load (placeholder-looking key slots are reported but do not fail the check). Useful for CI and shell scripts:

```bash
clawde --check-keys || { echo "credential store is broken"; exit 1; }
```

Every headless run (`-p` / `--print`) also prints this report to **stderr once per run** whenever a store failed to load, so a corrupt `auth.json` is never silently invisible — the stdout stream stays clean for the model output. In the interactive TUI the same condition shows a one-time *Invalid Auth Store* dialog at startup.

---

## Budget control

Limit resource consumption per invocation using CLI flags:

```bash
clawde --max-budget-usd 2.00 "..."   # Stop after spending $2.00
clawde --max-turns 10 "..."          # Stop after 10 model turns
clawde --max-tokens 50000 "..."      # Stop after 50,000 output tokens
```

When a limit is reached, Clawde exits with a corresponding error message:
- `Error: Reached max turns (<n>)`
- `Error: Exceeded USD budget (<amount>)`

USD caps are enforced before dispatch on both the provider-streaming and Anthropic paths through the shared `RunBudget` ledger: each request reserves its estimated maximum cost, settles actual usage after the response, and stops before another dispatch once a cap is reached. In a managed run, manager and executor spend are attributed separately and the cap applies per role and to the outer total. Unknown-priced models fail closed while a USD cap is active; free providers price at `$0` and still record token usage. The only possible overshoot is bounded by the reservation of an in-flight request. See [`docs/plans/managed-agent-budgets.md`](plans/managed-agent-budgets.md) for design details.

---

## The Buddy companion system

Every Clawde user gets a persistent companion derived deterministically from their user ID. The companion appears as a small sprite in the terminal UI and occasionally comments on activity.

### How companions are generated

The companion's visual traits (species, eyes, hat, rarity, shiny status, stats) are generated by hashing the user ID with a seeded PRNG (Mulberry32). This means the companion is always the same for a given user — it cannot be faked by editing config files, because the bones are regenerated from the hash on every read.

Only the soul (name, personality) is persisted to `~/.claude.json` under the `companion` key, and only after it has been "hatched" (named by the model on first encounter).

### Species

18 species are available: duck, goose, blob, cat, dragon, octopus, owl, penguin, turtle, snail, ghost, axolotl, capybara, cactus, robot, rabbit, mushroom, chonk.

### Rarity tiers

| Rarity | Weight | Stars |
|---|---|---|
| common | 60% | ★ |
| uncommon | 25% | ★★ |
| rare | 10% | ★★★ |
| epic | 4% | ★★★★ |
| legendary | 1% | ★★★★★ |

Rarity affects the floor value of the companion's stats. A legendary companion has a minimum stat floor of 50, while a common companion starts at 5.

### Stats

Each companion has five stats: DEBUGGING, PATIENCE, CHAOS, WISDOM, SNARK. One stat is the peak (higher rolls), one is the dump stat (lower rolls), and the rest are scattered around the rarity floor.

### Persistence

The stored companion format in `~/.claude.json`:

```json
{
  "companion": {
    "name": "Vortox",
    "personality": "a chaotic little axolotl who celebrates every bug as a feature",
    "hatchedAt": 1712345678901
  }
}
```

The bones (species, rarity, stats, eyes, hat, shiny) are never stored and are always recomputed from `hash(userId)`.

---

## Voice mode

```
/voice
```

Experimental push-to-talk voice input using the device microphone. When enabled, hold `Alt+V` to record; `Alt+V` or `Esc` stops and transcribes. The transcript is inserted into the prompt for review.

Transcription is sent to a Whisper-compatible `/v1/audio/transcriptions` endpoint:

- Default: OpenAI (`whisper-1`), keyed by `OPENAI_API_KEY` (falls back to `ANTHROPIC_API_KEY`).
- `GROQ_API_KEY` set: automatically uses Groq's `whisper-large-v3` endpoint (free), ignoring the other keys.
- `WHISPER_ENDPOINT_URL` set: uses that URL instead, for a self-hosted server (whisper.cpp, faster-whisper). Such servers typically ignore the API key.

Audio capture needs a microphone and, on Linux, ALSA (`sudo apt install libasound2-dev`).

`/voice on|off|status` toggles voice and reports the active endpoint; the setting persists to `~/.clawde/ui-settings.json`. Setting `CLAWDE_VOICE_DISABLED` (any value) force-disables voice regardless of the stored setting.

---

## Vim keybindings

```
/vim
```

Toggles vim-style modal keybindings for the input buffer. When enabled, the prompt input operates in normal/insert/visual modes, allowing navigation and editing with standard vim motions.

The setting persists to user settings. The `--vim` CLI flag enables vim mode for the session without persisting.

---

## Bridge and remote sessions

Clawde can be controlled remotely through a web interface at claude.ai. This "bridge" mode keeps a WebSocket connection open that allows a remote UI to send prompts and receive streaming responses.

```
/session
```

Shows the current remote session URL and a QR code for scanning on mobile.

The bridge operates in two topologies:
- **In-process bridge** — the WebSocket lives inside the Clawde process. If the process dies, the connection is lost.
- **Daemon bridge** — the WebSocket lives in a parent daemon process. The agent can be respawned while the claude.ai session stays connected. This is the `connectRemoteControl` SDK primitive.

SSH sessions work similarly: `clawde --ssh` enables a remote-accessible session that can be connected to from another machine.

---

## AGENTS.md hierarchical memory

Clawde reads instruction files from the filesystem before every session and whenever a relevant file changes. The lookup order is:

1. **Managed** — `/etc/claude-code/AGENTS.md` and `/etc/claude-code/CLAUDE.md` (administrator-controlled, always loaded).
2. **User** — `~/.clawde/AGENTS.md` then `~/.clawde/CLAUDE.md` (personal global instructions).
3. **Project** — `AGENTS.md`, `CLAUDE.md`, `.clawde/AGENTS.md`, and `.clawde/CLAUDE.md` in each directory from the filesystem root down to the current working directory. Files are loaded from the root toward the CWD so that parent-directory rules are visible when processing child-directory rules.

`AGENTS.md` is preferred (universal cross-tool standard); `CLAUDE.md` is loaded next at every scope for compatibility with other Claude tooling. If both exist at the same scope, both are loaded.

Files can `@include` other files using a frontmatter include directive. Included files are resolved relative to the including file. A top-level file or included file larger than 64 KB is skipped with a warning.

The `InstructionsLoaded` hook event fires for every file that is loaded, with the `load_reason` field indicating why (e.g. `session_start`, `nested_traversal`, `path_glob_match`, `include`, `compact`).

The `/memory` command opens the memory management UI for viewing, editing, and organising instruction files.

---

## Security and permissions

### Permission modes

| Mode | Description |
|---|---|
| `default` | Prompts the user before executing dangerous or write operations. |
| `plan` | Read-only; write, execute, and stateful coordination tools are denied. |
| `acceptEdits` | File edits are auto-approved; execution and stateful coordination still require approval. |
| `bypassPermissions` | Skips ordinary prompts, but deny rules, forbidden capabilities, and isolation boundaries remain enforced. |

The active mode is set with `--permission-mode <mode>` or via the `PermissionRequest` hook.

### Tool risk classification

Every tool is classified into a risk tier that determines the default permission behaviour:

| Tier | Examples | Default behaviour |
|---|---|---|
| `forbidden` | Directly destructive operations | Always blocked |
| `dangerous` | Broad system access | Prompt required |
| `execute` | Bash, shell commands | Prompt required |
| `write` | FileWrite, FileEdit, TodoWrite | Prompt in default mode |
| `readonly` | FileRead, Glob, Grep, WebFetch | Allowed automatically; network reachability is tracked separately |

### Bash command risk classification

Within `BashTool`, commands are further classified by analysing the command string against known patterns. Commands matching dangerous patterns (e.g. `rm -rf`, `dd if=`, pipe chains with destructive intent) receive a higher risk rating and may be blocked depending on the active permission mode.

The `PermissionRequest` hook can intercept any tool call before the user prompt is displayed, allowing automated allow/deny decisions based on context. `/doctor` also runs a deterministic audit of built-in permission and capability metadata. Explicit `allowed_tools` and `disallowed_tools` rules affect both model exposure and runtime dispatch; deny always wins.

---

## Output styles (personas)

```
/output-style [style]
```

Output styles are **personas** — a voice layer that controls how Clawde talks,
not how the terminal renders text. Selecting a style injects its `prompt` text
into the system prompt so every response carries that persona's tone. Terminal
rendering (markdown, code blocks, tool summaries) is controlled separately and
is unaffected by output styles.

Built-in styles: `default`, `concise`, `explanatory`, `learning`, `caveman`,
`cathead`. Personas (`caveman`/`cathead`) are also reachable via `/caveman`,
`/cathead`, `/normal`, and by typing the single word inline in a prompt (that
applies it for just that one turn). `/output-style` with no argument lists the
available styles and shows the current one; with a name it switches
persistently. The command opens an interactive picker when called from the TUI
with no arguments.

Custom styles live in `~/.clawde/output-styles/` (global) or
`.clawde/output-styles/` (project-local). Each file is one style.

### Markdown format

```markdown
# <Label>
Short description.

Voice prompt text injected into the system prompt when this style is active.
```

The filename (minus `.md`) becomes the style name.

### JSON format (with optional decision knobs)

```json
{
  "name": "architect",
  "label": "Architect",
  "description": "Design-first engineering with milestone check-ins.",
  "prompt": "Think in terms of interfaces and tradeoffs...",
  "effort": "high",
  "plan": "alwaysPlan",
  "askOnAmbiguity": "balanced",
  "checkinCadence": "milestone"
}
```

The `name`, `label`, `description`, and `prompt` fields work exactly like the
Markdown format. The four decision-knob fields are **optional** and let a
persona influence how the agent *works*, not just how it talks:

| Field | Values | Effect |
|-------|--------|--------|
| `effort` | `none`, `minimal`, `low`, `medium` (alias `normal`), `high`, `xhigh`, `max`, `ultracode` | Default reasoning effort for sessions using this persona. |
| `plan` | `default`, `specMode`, `alwaysPlan` | Posture: `specMode` enforces the spec-mode write gate; `alwaysPlan` puts the session in read-only plan mode. |
| `askOnAmbiguity` | `off`, `balanced`, `askOnDesign` | How eagerly the agent pauses to ask one clarifying question on ambiguous requirements. |
| `checkinCadence` | `rare`, `milestone`, `everyTurn` | How often the agent narrates a plan and checks in with you. |

**Precedence: mode wins over persona.** When the active mode preset binds the
same knob (for example `fast` sets `effort: low`, or `walkaway` sets its
permission mode), the mode's value wins and the persona's knob is ignored for
that knob. Persona knobs only fill in where the active mode left a knob unset.
For safety, personas can never set a permission mode or an allowed-tool list —
those boundaries belong to modes only. When no mode is active, persona knobs
apply in full.

Cadence/ask guidance from a persona renders in the same block format modes
use, and only when the active mode produced no guidance of its own.

---

## Custom commands

Custom slash commands can be defined in `.claude/settings.json` under a `customCommands` key. A custom command is a template that expands to a prompt when invoked.

```json
{
  "customCommands": [
    {
      "name": "review",
      "description": "Review the staged git diff",
      "command": "Review the output of `git diff --staged`. Focus on correctness, edge cases, and naming."
    },
    {
      "name": "standup",
      "description": "Summarise today's work",
      "command": "Summarise what I worked on today based on the git log since midnight."
    }
  ]
}
```

Custom commands appear alongside built-in commands in the `/` menu.

---

## Formatters

Auto-formatters run automatically after file writes when configured. The typical setup uses a `PostToolUse` hook on `FileWrite` or `FileEdit`:

```json
{
  "hooks": {
    "PostToolUse": [
      {
        "matcher": "FileWrite",
        "hooks": [
          {
            "type": "command",
            "command": "bash -c 'FILE=$(jq -r .inputs.file_path); prettier --write \"$FILE\" 2>/dev/null || true'"
          }
        ]
      }
    ]
  }
}
```

Common formatters:
- **Prettier** (`prettier --write <file>`) — TypeScript, JavaScript, JSON, CSS, Markdown.
- **Ruff** (`ruff format <file>`) — Python.
- **rustfmt** (`rustfmt <file>`) — Rust.
- **gofmt** (`gofmt -w <file>`) — Go.
- **clang-format** (`clang-format -i <file>`) — C/C++.

The hook exit code does not affect the tool call result; formatters should suppress non-zero exits for unknown file types (`|| true`).

---

## Environment management

### --add-dir

```bash
clawde --add-dir /path/to/additional/project "..."
```

Grants Clawde read access to an additional directory outside the working directory. Useful when a task spans multiple repositories or when config files live outside the project root.

Multiple `--add-dir` flags can be combined.

### Environment variables in config

Environment variables can be set in `.claude/settings.json` under an `env` key. These are injected into tool executions:

```json
{
  "env": {
    "NODE_ENV": "development",
    "DATABASE_URL": "postgres://localhost/mydb"
  }
}
```

The `CwdChanged` hook can also write environment exports to `$CLAUDE_ENV_FILE` to propagate dynamic values into subsequent Bash commands within the same session.

---

## LSP integration

The `LspTool` provides code intelligence by communicating with a Language Server Protocol server for the current file.

### Operations

| Operation | Description |
|---|---|
| `hover` | Get type information and documentation for the symbol at a position |
| `definition` | Find where a symbol is defined |
| `type_definition` | Find the type definition of a symbol |
| `implementation` | Find implementations of a symbol or interface |
| `references` | Find all references to a symbol |
| `symbols` | List all symbols (functions, classes, variables) in the file |
| `workspace_symbol` | Search workspace symbols by query |
| `completion` | List completion items at a position (capped at 50 rows) |
| `rename` | Return a rename workspace-edit preview without writing files |
| `prepare_call_hierarchy` | List prepared call-hierarchy items at a position |
| `incoming_calls` | List callers of the symbol at a position |
| `outgoing_calls` | List callees of the symbol at a position |
| `diagnostics` | Get errors and warnings reported by the language server |

### Input schema

```json
{
  "action": "hover",
  "file": "src/main.rs",
  "line": 42,
  "column": 15,
  "new_name": "optional for rename",
  "query": "optional for workspace_symbol"
}
```

- `action` — required, one of the operations above
- `file` — required, absolute or working-directory-relative path
- `line` — 1-based line number (required for position-based actions)
- `column` — 1-based column number (required for position-based actions)
- `new_name` — new symbol name, required for `rename`
- `query` — workspace symbol query for `workspace_symbol` (empty lists all)

The `symbols`, `workspace_symbol` and `diagnostics` actions only require `action` and `file` (plus `query` for `workspace_symbol`). Edit tools refresh an already-running server after writes; `rename` is a preview only.

### Configuration

LSP servers can be configured in `settings.json`. Built-in defaults are seeded for extensions that have no configured server:

```json
{
  "lsp_servers": [
    {
      "name": "rust-analyzer",
      "command": "rust-analyzer",
      "args": [],
      "file_patterns": ["*.rs"],
      "extension_to_language": { ".rs": "rust" },
      "root_markers": ["Cargo.toml", "Cargo.lock"]
    }
  ]
}
```

A configured server overrides a default for the same extension. If no server is available for the file type, the tool returns an informative message. Path resolution is relative to the current working directory.
