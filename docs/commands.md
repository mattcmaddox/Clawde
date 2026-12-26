# Clawde Slash Commands Reference

This document is the complete reference for every slash command available in Clawde, the Rust reimplementation of Claude Code CLI. Commands are invoked by typing `/command-name` at the REPL prompt.

---

## Table of Contents

1. [Command System Overview](#command-system-overview)
2. [Session & Navigation](#session--navigation)
3. [Streaming & Interrupts](#streaming--interrupts)
4. [Model & Provider](#model--provider) — `/model`, `/models`, `/online`, `/private`, `/offline`, `/network`, `/keys`, `/providers`, `/connect`, `/thinking`, `/effort`, `/advisor`, `/fast`, `/routing`, `/compare`
5. [Configuration & Settings](#configuration--settings) — `/config`, `/keybindings`, `/permissions`, `/autopilot`, `/hooks`, `/privacy-settings`, `/mcp`, `/output-style`, `/theme`, `/statusline`, `/vim`, `/voice`, `/terminal-setup`, `/mode`
6. [Code & Git](#code--git) — `/commit`, `/diff`, `/undo`, `/review`, `/spec`, `/spec-mode`, `/spec-review`, `/security-review`, `/init`, `/search`
7. [Search & Files](#search--files) — `/files`, `/context`
8. [Memory & Context](#memory--context) — `/memory`, `/usage`, `/cost`, `/stats`, `/status`, `/insights`, `/auto-compact`, `/ctx-viz`
9. [Agents & Tasks](#agents--tasks) — `/agents`, `/tasks`, `/goal`, `/managed-agents`, `/agent`
10. [Planning & Review](#planning--review) — `/plan`, `/ultrareview`
11. [MCP & Integrations](#mcp--integrations) — `/mcp`, `/skills`, `ultracode`, `/plugin`, `/chrome`
12. [Authentication](#authentication) — `/login`, `/logout`, `/accounts`, `/switch`, `/password`
13. [Display & Terminal](#display--terminal) — `/theme`, `/output-style`, `/statusline`, `/vim`, `/terminal-setup`, `/caveman`, `/cathead`, `/normal`, `/mobile`, `/color`, `/stickers`
14. [Diagnostics & Info](#diagnostics--info) — `/doctor`, `/health`, `/verify`, `/version`, `/update`
15. [Export & Sharing](#export--sharing) — `/export`, `/copy`
16. [Advanced & Internal](#advanced--internal) — `/thinking`, `/connect`, `/fork`, `/effort`, `/summary`, `/sandbox-toggle`, `/think-back`, `/thinkback-play`, `/remote-control`, `/remote-env`, `/web-setup`
17. [Self-Hosting & Katban](#self-hosting--katban) — `/katban`
18. [Command Availability](#command-availability)

---

## Command System Overview

Commands are registered in a priority-ordered registry. When you type a command name, Clawde resolves it through this chain:

```
bundledSkills -> builtinPluginSkills -> skillDirCommands ->
workflowCommands -> pluginCommands -> pluginSkills -> COMMANDS()
```

### Command Types

| Type | Behavior |
|------|----------|
| `local` | Runs synchronously; returns text output directly |
| `local-jsx` | Renders an interactive TUI component (model picker, theme selector, etc.) |
| `prompt` | Expands to a prompt sent to the model via the main inference loop |

Commands support aliases — for example `/h`, `/?`, and `/help` all invoke the same handler.

### Usage Syntax

```
/command-name [arguments]
```

Arguments are passed as a single string after the command name. Most commands that accept arguments are documented with an `argumentHint` shown in the command palette.

### Hierarchical command families

Clawde also supports discoverable nested paths. Type a family prefix and press
`Tab` to reveal its children; press `Tab` again on a leaf to complete its
arguments. The command palette and `/help` show the same family/leaf registry.

Examples:

```
/provider <Tab>                 # connect, health, keys, limits, ...
/provider connect <Tab>        # argument completion for the provider target
/model <Tab>                   # list, use, routing, task
/model routing <Tab>           # auto, sequential, random, latency, task
/session <Tab>                 # list, resume, rename, fork, ...
/project <Tab>                 # init, diff, review, verify, memory, ...
/context <Tab>                 # show, compact, auto-compact, memory
/system <Tab>                 # status, doctor, version, update, health
/integrations <Tab>            # mcp, hooks, ide, chrome, plugins, skills
```

Nested paths are normalized to the existing flat handlers. For example,
`/provider connect groq` executes as `/connect groq`. Flat commands remain
supported as compatibility aliases, so existing scripts and workflows do not
need to change.

### Smart-router comparison

`/compare` shows the current free-mode upstream ranking without making a new
provider request. It combines task-aware success rates, aggregate success,
latency, dispatch history, cooldowns, and key-ring health. Monetary cost is
intentionally not part of free-model routing or this report.

```
/compare
/compare coding
/compare --task reasoning
/compare --provider groq
/model compare coding
/provider compare --provider groq
```

In the TUI these commands open a sortable table. Use arrow keys (or `j`/`k`
in Vim mode), `r` to refresh telemetry, and `Esc` to close. A new installation
may show no rows until it has completed a few free-mode requests.

**Exhaustion errors:** when every upstream in the free chain fails (for
example a rate-limited Groq key with no other configured upstreams), the
reported error names the **original** failures instead of only the last
upstream's raw error — e.g. `all free-mode upstreams exhausted: groq: [groq]
Rate limited, …, ... and 9 more, ollama: [ollama] Model not found: unknown`.
Consecutive duplicates are collapsed, the list is capped at the first 5 errors
(`… and N more` counts the omitted middle entries), and the **last** upstream's
error is always appended since it is usually the most relevant. With 6 or
fewer failures the full list is shown. This surfaces in interactive mode, on
`--print` stderr, and in `--output-format json` `error` events.

`/keys health` (and `/compare` in CLI form) shows a **last fail** note per
upstream in the *Free Upstream Performance* section, so you can see why an
upstream's success rate is degraded without triggering a failing request.

`/keys doctor` diagnoses the credential store itself: it reports whether
`auth.json` loaded cleanly, what was recovered (and dropped) when the file was
partially corrupt, blank or placeholder-looking key slots that resolvers
filter out, and any `auth.json.corrupt-<timestamp>` / `settings.json.corrupt-<timestamp>`
backups waiting to be restored.

On startup the TUI shows an **Invalid Auth Store** dialog (once per launch)
when `auth.json` or `settings.json` failed to load, with the parse error,
what was recovered, and how to fix it — dismiss with Enter or Escape.

Headless runs (`-p` / `--print`) print the same once-per-run report to
stderr so the failure is never invisible, and `clawde --check-keys` runs the
doctor headlessly for CI and shell scripts: it prints the full report and
exits `0` when both stores loaded cleanly, `1` when either failed to load
(placeholder-looking key slots are reported but do not fail the check).

---

## Session & Navigation

### /help
**Aliases:** `h`, `?`

Display all available commands with their descriptions. Respects `isHidden` flags — internal or rarely-needed commands are suppressed unless you are an Anthropic employee.

```
/help
/h
/?
```

---

### /clear
**Aliases:** `reset`, `c`

Clear the current conversation history. The session id and its on-disk file are retained — only the in-memory message list is wiped, so you stay in the same session. Use `/new` to start a genuinely fresh session instead.

```
/clear
```

---

### /new

Start a fresh session, mirroring opencode's `/new`. The transcript resets to a blank home and a brand-new session id begins, while your current model, provider, effort level and working directory carry over. The new session is *lazy* — it is not written to disk until your first message, so opening `/new` without typing anything leaves no trace.

Unlike `/clear` (which keeps the same session id and history file), `/new` opens a clean, separate session.

```
/new
```

---

### /move

Re-home the current session to another worktree or directory of the **same project**, mirroring opencode's `/move`. Any uncommitted changes in the current directory are carried over to the destination and reset in the original location; the model is informed of the new working directory on its next turn.

The destination must belong to the same git repository (typically a linked `git worktree`); moving to an unrelated project is refused. Pass `--no-changes` to re-home the session without relocating working-tree changes.

```
/move <directory>
/move ../myapp-feature
/move --no-changes /path/to/other/worktree
```

**Adaptation note:** opencode presents an interactive worktree picker and can create a new worktree on the fly. Clawde takes the destination directory as an argument and re-homes the live session's working directory (clawde has no separate session-per-worktree registry). Uncommitted changes are relocated with `git diff`/`git apply` and the source is reset with `git checkout` (index preserved) plus `git clean` (untracked removed), matching opencode's `move-session` change handling.

---

### /exit
**Aliases:** `quit`, `q`

Exit the Clawde REPL. Equivalent to pressing `Ctrl+D`. Unsaved session state is flushed before exit.

```
/exit
/quit
```

---

### /resume
**Aliases:** `r`, `continue`

Resume a previous session from the session store. Displays a list of recent sessions with timestamps and summaries. Select one to restore its message history and file state.

```
/resume
/resume <session-id>
```

---

### /session
**Aliases:** `remote`

Manage active and stored sessions. Subcommands allow listing, switching, deleting, and attaching to remote sessions.

```
/session
/session list
/session delete <session-id>
/session attach <session-id>
```

`/history` is a command of its own (not an alias): in the TUI it opens the interactive session browser — filter by typing, `Enter` to resume, `^F` to filter by status, `^D` to delete, `^E` to export, `^B` to fork, `^T` to regenerate the title — and headless it prints a listing. An argument pre-fills the browser's filter (`/history karaoke`).

Aliases are defined per-command in the commands crate (`SlashCommand::aliases`). Every declared alias is picked up automatically as a **hidden alias**: typing its prefix in the prompt suggests the canonical command name, and executing it resolves to the canonical command.

---

### /fork

Fork the current session into a new independent session that begins from the current conversation state. Useful for exploring two different approaches without losing either.

```
/fork
/fork <new-session-name>
```

---

### /rename

Rename the current session. The new name is used in session listings and exports.

```
/rename <new-name>
```

---

### /rewind

Rewind the conversation to a previous message. Displays a numbered list of messages; enter a number to truncate history to that point and resume from there.

```
/rewind
/rewind <message-index>
```

---

### /compact

Summarize and compress the conversation history to reduce context window usage. The model is asked to produce a dense summary of the prior exchange; that summary replaces the raw messages.

```
/compact
```

---

### /links
**Aliases:** `link`

List the URLs mentioned in this session and open one in your browser. URLs are harvested from user and assistant message text, most recent first.

```
/links            — open the most recent URL
/links list       — print a numbered list (most recent first)
/links <N>        — open the Nth URL from /links list
/links last       — same as bare /links
```

---

## Streaming & Interrupts

How to control a turn while the model is responding.

### Esc — pause, then stop

While Clawde is streaming a response, `Esc` works in two stages:

1. **First `Esc` — pause.** The live transcript freezes so you can read or scroll in peace. The turn is *not* stopped: the request keeps running in the background and everything the model produces is buffered. The status bar shows a yellow `⏸ paused · buffered N · esc stop · any key resume` pill with a live count of buffered characters, so it is always obvious that tokens are still arriving.
2. **Second `Esc` — stop.** Cancels the request outright: the stream is aborted, running tools are cancelled, and the turn is marked interrupted in the transcript. Status shows `Cancelling…` until the task unwinds.

Any other key resumes: the buffered tail folds back into the live view and typing falls through into the prompt normally (so you can compose a follow-up while it catches up). If the model finishes while paused, the buffered text is flushed into the transcript — nothing is lost.

Precedence note: while a turn is streaming, the first `Esc` always pauses the transcript — transient banners (notifications, plugin hints, the memory-update notice) no longer steal it and are dismissed with `Esc` once the turn is idle (or expire on their own). An open dialog still owns its keys: `Esc` aimed at a dialog neither pauses nor resumes.

```
Esc          # pause the live transcript (stream keeps buffering)
any key      # resume
Esc, Esc     # pause, then hard-stop the turn
```

### Ctrl+C — direct interrupt

`Ctrl+C` skips the pause stage and cancels the request immediately — the same hard stop as the second `Esc` above. While text is selected it copies the selection instead; when idle, pressing it twice (or `Ctrl+D` on an empty prompt) confirms exit.

### Shift+Enter — dismiss without cancelling

`Shift+Enter` during a turn dismisses the live streaming display and lets you resubmit right away, while the abandoned request continues in the background; the next prompt triggers a fresh dispatch. Use `Esc` pause/stop when you want to keep the response, and `Shift+Enter` when you just want the input box back.

---

## Model & Provider

### /model

Open the interactive model picker for the **active provider** (not every configured
provider). On the `free` provider the list is a hybrid: `free/auto` first, then
model families, then one pin per free-catalog upstream. The selected model is used
for all subsequent inference in the current session.

```
/model
/model claude-opus-4-5
/model claude-sonnet-4-6
```

#### Capability filtering (`--capability`)

Filter the model picker to only show models that support a specific capability.

```
/model --capability vision        # only vision-capable models
/model --capability audio          # only audio-capable models
/model --capability tools          # only models with tool/function calling
/model --capability reasoning      # only models with extended thinking
/model --capability json           # only models with structured JSON output
/model --capability vision,tools   # AND: models with both capabilities
/model --capability vision|audio   # OR: models with either capability
```

Available capabilities:

| Value | Aliases | Description |
|---|---|---|
| `vision` | `image` | Image understanding & processing |
| `audio` | — | Audio input & processing |
| `pdf` | — | PDF document processing |
| `video` | — | Video input & processing |
| `tools` | `tool_calling`, `tool-calling` | Tool / function calling |
| `reasoning` | — | Extended reasoning / chain-of-thought |
| `json` | `structured_output`, `structured-output` | Structured JSON-schema output |

---

### /models

Open the provider menu — one configurable surface for the routing targets. The
first row is **auto** (route across every enabled provider); each following row
is a free-catalog upstream with a global on/off toggle and its stored-key count.

```
/models
```

Keys: `↑/↓` or `j/k` move, `space` flips the highlighted provider on/off, `enter`
selects the highlighted row, `esc` closes. The toggle is **global** — turning a
provider off means every session skips it (persisted under
`providers.free.options.routing.disabled_upstreams`). Selecting **auto** returns
to routing across all enabled providers; selecting an upstream pins that
upstream's default model (still routed through the free composite).

`/model` keeps its own interactive picker; `/models` is the provider/on-off
menu. The Alt+J/K free-model popup remains the one-keystroke model quick pick.
`/models --capability <cap>` still opens the free-model picker pre-filtered by
capability (same values as [`/model --capability`](#capability-filtering---capability)).

---

### /image

Switch to a model with a specific capability (defaults to vision). After switching, paste an image with Ctrl+V to include it in your prompt.

```
/image                                    — switch to a vision-capable model
/image --capability audio                  — switch to an audio-capable model
/image --capability tools                  — switch to a tool-calling model
/image --capability pdf                    — switch to a PDF-capable model
/image --capability reasoning|video        — switch to a model with reasoning OR video
```

Available capabilities are the same as [/model --capability](#capability-filtering---capability).

---

### /ollama

Central Ollama control surface. Bare `/ollama` (or `/ollama config`) opens the
interactive screen with host, LAN discovery, installed-model picker, mode,
and the complete scrollable request-options editor. Headless-friendly forms:

```
/ollama options                         — list every option with override/default and context window
/ollama set <option> <value>            — set and persist one option (e.g. /ollama set num_ctx 32K)
/ollama unset <option>                  — clear an override (Ollama/model default)
/ollama status                          — loaded models and per-model VRAM
/ollama public | private | offline      — apply and persist the session network mode
/ollama online | isolated               — legacy aliases (public / offline)
/ollama refresh                         — re-probe the host and reopen the model list
/ollama discover                        — bounded LAN scan for Ollama servers
```

Supported options: `num_ctx`, `num_predict`, `keep_alive`, `temperature`,
`top_p`, `top_k`, `seed`, `stop`, `repeat_penalty`, `repeat_last_n`,
`num_keep`, `presence_penalty`, `frequency_penalty`, `min_p`, `typical_p`,
`tfs_z`, `mirostat`, `mirostat_tau`, `mirostat_eta`. Values accept presets or
raw forms: `32K`, `0.2`, `5m`/`1h`, `-1` (keep alive forever), comma-separated
stop sequences (`END, STOP`), or JSON arrays for `stop`. An explicit `num_ctx`
is also the context window Clawde uses for auto-compaction, `/context`,
`/ctx-viz`, `/diagnostics`, and the footer.

---

### /online

Quick-switch to public network mode: network tools (including direct WebSearch, WebFetch, shell, and MCP) are allowed, and the mode applies immediately and persists to `settings.json`. Equivalent to `/ollama public` and the legacy `/ollama online`.

```
/online
```

---

### /private

Quick-switch to private network mode: online private search. `WebSearch` is forced to strict SearXNG (no Firecrawl or DuckDuckGo fallback). `WebFetch`, shell, MCP, and other network-capable tools are blocked. The mode applies immediately and persists to `settings.json`. Equivalent to `/ollama private`.

```
/private
```

---

### /offline

Quick-switch to offline network mode: all network-capable tools are blocked immediately for the process, and the mode persists to `settings.json`. Equivalent to `/ollama offline` and the legacy `/ollama isolated`.

```
/offline
```

---

### /network

**Aliases:** `net`

Bare `/network` opens the interactive **Network & search** panel in the TUI (also `Alt+Shift+S`). It shows the three session network modes (Public, Private, Offline), the web search backend preference (Auto, SearXNG, Firecrawl, DuckDuckGo), and the SearXNG endpoint list. Use `j/k` or arrows to move, `Enter` to apply a mode or backend immediately, and `e` (or `Enter` on the endpoint row) to edit the comma-separated SearXNG URLs in place. Private mode forces strict SearXNG and warns when no endpoint is configured; the panel also shows environment overrides (`PREFERRED_SEARCH_BACKEND`, `SEARXNG_URL`) and the last backend used.

Subcommands work in both TUI and headless mode:

```
/network status                    — show the current network and search configuration
/network public | private | offline — apply and persist the session network mode
/network backend <name>            — auto, searxng, firecrawl, or duckduckgo
/network searxng <url[,url...]>    — set and persist SearXNG base URLs (http/https only)
/network searxng clear             — remove saved SearXNG base URLs
```

Equivalent quick switches: `/online`, `/private`, `/offline`. The `/settings` screen also has a Network mode row.

---

### /providers

List all configured AI providers and their connection status. Shows provider name, base URL, and whether credentials are present.

```
/providers
```

---

### /keys

Open the interactive key manager — the single place to view, add, and remove
API keys. Bare `/keys` opens a popup with one row per free-catalog upstream;
`/connect free` hands off here rather than editing keys itself.

```
/keys
```

Editor keys: `j/k` (or `↑/↓`) move between providers, `enter` reveals a
provider's keys or appends the key you typed, `←/→` select a key within an
expanded row, `del` removes the selected key (with a confirm), `ctrl+v` pastes,
and `esc` re-masks then closes. Keys are masked by default; a row backed by an
environment variable is read-only.

Subcommands stay at the command layer (useful headless):

```
/keys                              — list providers with stored keys
/keys list [<provider>]            — show keys for one provider
/keys set <provider> <k1> [k2 ...] — replace all keys for a provider
/keys add <provider> <key>         — append a key
/keys remove <provider> <index>    — remove the key at a 1-based index
/keys health [<provider>]          — runtime key status, cooldowns, last fail
/keys doctor                       — diagnose the credential store itself
```

Cloudflare keys are the composite `ACCOUNT_ID:API_TOKEN`. Providers with 2+
keys rotate automatically when one is exhausted, in list order. Removing a key
also drops its persisted cooldown, so re-adding the same value starts clean.

---

### /task

Cycle the free-model task sort, or jump straight to a named task. The task
sort reorders the free-model picker (Alt+J/K, and `/model` while on the free
provider) so the best-fit models float to the top for each common task (see
the 1-7 legend in the picker header). Bare `/task`
cycles forward; pass a task name to jump directly.

```
/task
/task coding
/task reasoning
/task creative
/task all
```

Available tasks: `all`, `coding`, `reasoning`, `creative`, `fast`,
`multimodal`, `long-context`. The same cycle is bound to **Alt+T**, and the
active sort shows as a badge in the status line when the free provider is
active. The sort persists across restarts and resets when you switch to a
non-free provider.

> Note: `/task` (singular) controls the free-model task **sort**, distinct
> from `/tasks` (plural), which manages background tasks.

---

### /connect

Connect to a remote AI provider or configure a custom provider endpoint. Supports OpenAI-compatible APIs, Anthropic direct, and others.

```
/connect
/connect <provider-name>
/connect openai https://api.openai.com/v1
```

`/connect free` is an onboarding hand-off, not a key editor: if at least one
free-upstream key already exists it activates Free mode, otherwise it points
you at `/keys` to add one. Key entry and provider on/off are handled by `/keys`
and `/models` respectively.

---

### /thinking
**Aliases:** `think`

Configure or report extended thinking for the current session. Extended thinking lets the model reason through its response before answering — higher quality on hard problems, at the cost of additional tokens.

```
/thinking            — show the active thinking level and its source
/thinking on         — enable thinking on the active model's native reasoning tier
/thinking off        — explicitly disable thinking on the active model
```

- `on` resolves the active model's balanced native tier (e.g. `high` on Gemini 2.5, `low` on OpenAI GPT-5 family). Models without native reasoning keep the balanced effort so temperature/prompt behaviour stays consistent, but no thinking parameters are sent.
- `off` is an explicit override, distinct from "no override". Providers that expose a disable knob (Gemini, DeepSeek) turn thinking off; providers with no such knob fall back to their minimum level.
- `/thinking` is **session-scoped**: it survives a compacted or resumed conversation but never writes to `settings.json`. Use `/config set default-effort` for a persistent default.

See also `/effort` for the higher-level, level-based interface.

---

### /effort

Set the thinking effort level for the current session. Like `/thinking`, it is session-scoped and takes effect immediately on the next request.

| Level | Description |
|-------|-------------|
| `none` | Explicitly disable thinking (where supported) |
| `minimal` | Smallest thinking budget |
| `low` | Minimal thinking; deterministic temperature, fastest responses |
| `medium` | Balanced thinking and speed |
| `high` | Deep reasoning; slower responses |
| `xhigh` | Very deep reasoning |
| `max` | Maximum token budget for thinking |
| `ultracode` | Top reasoning tier, plus the ultracode operating procedure |

```
/effort low
/effort medium
/effort high
/effort max
```

Effort resolution (highest wins): session override (`/effort`, `/thinking`) > CLI `--effort` > persisted `config.defaultEffort` > provider/model default. For how each level maps onto a provider's native thinking parameters (Gemini budgets/levels, DeepSeek `high`/`max`, OpenAI-family `reasoning_effort`), see the [configuration reference](configuration.md#reasoning-and-effort).

---

### /advisor

Set or unset a secondary advisor model that provides supplementary suggestions alongside the main model. When set, the advisor model's context is available to improve main-model responses.

```
/advisor                          — show current advisor setting
/advisor claude-opus-4-6          — set advisor model by name
/advisor provider/model           — set advisor using provider/model format
/advisor off                      — disable the advisor
/advisor unset                    — disable the advisor
```

The advisor model persists to `~/.clawde/settings.json` under `advisorModel`. Model IDs must start with `claude-` or contain a `/` (provider/model format).

---

### /fast
**Aliases:** `speed`

Toggle fast mode. In fast mode, Clawde switches to the active provider's smaller, faster model for quick responses. Useful when you want rapid answers and deep reasoning is not required.

```
/fast          — toggle fast mode on/off
/fast on       — enable fast mode
/fast off      — disable fast mode
```

Setting persists to `~/.clawde/ui-settings.json`.

---

### /routing
**Aliases:** `route`

Show or change the free-mode routing strategy — how the free chain picks which upstream to try first.

```
/routing              — show the current strategy
/routing auto         — route by request type, refined by latency (default)
/routing sequential   — try upstreams in priority order
/routing random       — randomize upstream order on each request
/routing latency      — try the lowest-latency upstream first
/routing task         — route by request type using per-task upstream preferences
```

`/sr`, `/rr`, `/lr` and `/tr` are top-level shortcuts for `sequential`, `random`, `latency` and `task` respectively. `task` mode is overridable per task type via `providers.free.options.routing.task_preferences`. The setting is persisted to `settings.json` under `providers.free.options.routing`.

---

### /compare
**Aliases:** `cmp`

Compare the configured free upstreams side by side: task-aware success rate, latency, dispatch history, cooldown state and key health. Requires a live provider registry, so start free mode first.

```
/compare
/compare coding
/compare --task reasoning
/compare --provider groq
```

---

## Configuration & Settings

### /config
**Aliases:** `settings`

View or modify Clawde configuration values. Without arguments, renders an interactive settings panel. With arguments, acts as a key-value accessor.

```
/config
/config get <key>
/config set <key> <value>
/config reset <key>
```

Common keys:

| Key | Description |
|-----|-------------|
| `model` | Default model name |
| `theme` | Color theme name |
| `vim` | Vim mode enabled (`true`/`false`) |
| `outputStyle` | Output rendering style |
| `autoApprove` | Auto-approve tool calls |

---

### /keybindings

Open the interactive keybinding configurator. Displays all bound actions with their current shortcuts. Select an action to rebind it. Changes are written to `~/.clawde/keybindings.json`.

```
/keybindings
```

See [keybindings.md](./keybindings.md) for the full keybindings reference.

---

### /permissions
**Aliases:** `allowed-tools`

View and manage tool permission rules. Permissions control which tools can run without prompting, which are blocked, and which always require confirmation.

```
/permissions
/permissions list
/permissions allow <tool-name>
/permissions deny <tool-name>
/permissions reset
```

---

### /autopilot

Toggle unattended execution and review the deferred-action queue for the current session. Autopilot runs only actions classified **safe**; review-required actions are deferred with a stable id (`AP-001`, …) and the agent continues without waiting; **irreversible** actions are always denied. Nothing deferred executes until you explicitly approve it.

```
/autopilot                  toggle autopilot on/off for this session
/autopilot status           show posture, pending count, and queue usage
/autopilot list             list pending deferred items (alias: /autopilot ls)
/autopilot reject <id>      reject a deferred item
/autopilot approve <id>     approve a deferred tool call for replay; the
                            approval is consumed when the agent retries the
                            exact call
/autopilot answer <id> <text>  answer a deferred question; the answer is
                               injected into the next model turn
```

Approving a deferred tool call pre-authorizes exactly that call: the agent is prompted to retry it, and the approval is consumed on that one execution (a changed command or path is deferred again rather than run). Approvals expire after 24 hours.

The deferred queue is persisted per session (under the Clawde config dir). Resuming a session restores its deferred items as **stale** — visible for review but never executable until you re-approve them; approvals never survive a restart and autopilot never auto-reactivates.

While autopilot is active, the status bar shows `autopilot · N pending`, and deferrals/denials appear as dimmed annotations in the transcript. The review queue is session-local and in-memory; `/new` (and other session changes) clear it. Autopilot is unavailable in headless mode. **Bypass permissions and autopilot are separate postures** — bypass still requires confirmation and autopilot never silently bypasses safety boundaries.

---

### /hooks
**Aliases:** `hook`

Manage event hooks. Hooks are shell commands or scripts that execute when lifecycle events fire (e.g., before/after tool calls, on session start/end).

```
/hooks
/hooks list
/hooks add <event> <command>
/hooks remove <hook-id>
```

Available events: `pre-tool`, `post-tool`, `session-start`, `session-end`, `message-send`, `message-receive`.

---

### /privacy-settings

Open Clawde privacy settings. Launches a browser to the Anthropic privacy portal where you can review data usage preferences, conversation retention, and account privacy options.

```
/privacy-settings
```

---

### /mcp

Configure and manage Model Context Protocol (MCP) servers. MCP servers expose additional tools and resources to the agent.

```
/mcp
/mcp list
/mcp add <name> <command>
/mcp remove <name>
/mcp restart <name>
```

---

### /output-style

Select the active output style (persona) — the voice layer that controls how
Clawde talks. Terminal rendering (markdown, code blocks, tool summaries) is
separate and unaffected. Built-in styles: `default`, `concise`, `explanatory`,
`learning`, `caveman`, `cathead`. Custom styles can be defined as `.md` or
`.json` files in `~/.clawde/output-styles/` (global) or `.clawde/output-styles/`
(project-local). See [Output styles (personas)](advanced.md#output-styles-personas)
for the file format, including how a custom persona can optionally declare
decision knobs (effort, plan posture, ask-on-ambiguity, check-in cadence).

```
/output-style
/output-style concise
/output-style cathead
```

With no argument, lists available styles and shows the current one; in the TUI
this opens an interactive picker. With a name, switches persistently.

---

### /theme

Open the theme quick-pick popup. Browse the built-in and custom themes with
live swatches and select one for the Clawde TUI.

Inside the popup:

- `j`/`k` (or arrow keys) — navigate; the highlighted theme applies live
- `enter` — apply the selected theme and close
- `n` — jump straight into the theme creator's new-theme editor
- `d` — delete the selected custom theme (press `d`/`y` again to confirm; `esc` cancels)
- `esc` — close without changing the theme

```
/theme
/theme dark
/theme light
/theme solarized
```

In the TUI, `/theme create` opens the interactive theme creator: browse
built-in + custom themes in a scrollable list, create new themes from the
full ANSI 256-color grid, edit or delete custom themes, and apply on enter.
Custom themes are saved to `~/.clawde/themes/<name>.json`.

```
/theme create
/theme list
/theme delete <name>
```

#### Palette slots

Every theme (built-in or custom) defines **17 colour slots**. In the theme
creator's editor, `j`/`k` highlight a slot and `enter`/`space` (or `o` to stay)
assigns the grid cursor colour to it; `r` randomises the whole palette and `u`
undoes the last change. The slots are saved by name to
`~/.clawde/themes/<name>.json` (each value is either an ANSI 256 index
`0–255` or an `[r, g, b]` array).

| Slot | JSON key | Colours |
|---|---|---|
| `error` | `error` | Errors and alerts |
| `success` | `success` | Success indicators |
| `warning` | `warning` | Warnings and cautions |
| `info` | `info` | Informational messages |
| `action` | `action` | Interactive elements and action buttons |
| `disabled` | `disabled` | Dimmed or disabled states |
| `accent` | `accent` | Primary accent |
| `secondary_accent` | `secondary_accent` | Secondary accent |
| `panel_bg` | `panel_bg` | Main panel / dialog background |
| `text_light` | `text_light` | Text on dark backgrounds |
| `text_dark` | `text_dark` | Text on light backgrounds |
| `border` | `border` | Borders and dividers |
| `model_name` | `model_name` | Active model name in the prompt status line |
| `hint` | `hint` | Muted hint / shortcut text (e.g. `? shortcuts · Ctrl+/ keys`) |
| `effort` | `effort` | Effort-level indicator in the status line |
| `routing` | `routing` | Free-provider routing-strategy badge |
| `vim_hint` | `vim_hint` | Vim-mode navigation hint (`K↑J↓H↑L↓`) |

Older theme files that predate the `model_name`/`hint`/`effort`/`routing`/
`vim_hint` keys still load — the missing slots fall back to a sensible
existing colour (`text_light` for `model_name`, `disabled` for `hint`,
`secondary_accent` for `effort`, `action` for `routing`, `success` for
`vim_hint`).

---

### /statusline

Configure the status line displayed at the bottom of the TUI. Toggle individual elements such as model name, token count, session name, and git branch.

```
/statusline
/statusline toggle model
/statusline toggle tokens
```

---

### /vim
**Aliases:** `vi`

Toggle vim keybinding mode on or off. In vim mode the input field behaves like a vim editor (normal/insert/visual modes). Persisted to config.

```
/vim
/vim on
/vim off
```

---

### /voice

Toggle push-to-talk voice input and report its transcription endpoint. Requires a supported audio backend.

```
/voice          — toggle voice input
/voice on|off   — enable or disable voice input
/voice status   — show state, endpoint, and configured API key source
```

Transcription uses a Whisper-compatible endpoint. `WHISPER_ENDPOINT_URL` selects a self-hosted server; otherwise OpenAI's endpoint is used with `OPENAI_API_KEY` (falling back to `ANTHROPIC_API_KEY`). `GROQ_API_KEY` selects Groq's free Whisper endpoint. The setting persists to `~/.clawde/ui-settings.json`; `CLAWDE_VOICE_DISABLED` force-disables voice. On Linux, ALSA headers are required (`libasound2-dev`).

---

### /terminal-setup

Run the terminal capability detection and setup wizard. Checks for true-color support, font ligatures, Unicode rendering, and configures Clawde accordingly.

```
/terminal-setup
```

---

### /mode
**Aliases:** `preset`

Switch the session's mode preset. A mode bundles config knobs (reasoning effort, permission mode, output style) with decision-rule guidance — plan posture, check-in cadence, ask-on-ambiguity — so an entire working posture changes in one command.

```
/mode                    — show the current mode and list presets
/mode careful            — plan before writing, ask on design decisions
/mode fast               — low reasoning effort, minimal check-ins
/mode walkaway           — auto-approve file edits, minimal narration
/mode default            — reset to default behavior
/mode careful --turn     — apply for this turn only, reverting afterwards
```

Without `--turn` the preset is persisted to `settings.json` and survives restarts; `--turn` applies the knobs for a single turn without saving. Custom modes are JSON files in `~/.clawde/modes/` or a project-local `.clawde/modes/`.

---

## Code & Git

### /commit

Stage and commit changes to the current git repository. The model drafts a commit message based on the diff. You can review and edit the message before confirming.

```
/commit
/commit "optional message override"
```

---

### /diff

Show file diffs for changes made during the current session. Displays a unified diff of all files Clawde has written or edited since the session started.

```
/diff
/diff <file-path>
```

---

### /undo

Undo file changes made during the current session. Restores files to their state before Clawde's last write operation. Can be called multiple times to step further back.

```
/undo
/undo <file-path>
```

---

### /review

Initiate a code review pass over recent changes. The model examines all modified files and produces inline comments and a summary of issues found.

```
/review
/review <file-path>
/review --since HEAD~3
```

---

### /spec

Generate a structured specification for a non-trivial task *before* writing code (Spec-Driven Development). The model analyzes the repository (tracked files + current diff) and produces a spec containing requirements, a file plan, data models, acceptance tests, and edge cases, saved to `specs/<title>.json` in the repository root.

```
/spec add a rate-limiting middleware to the API server
/spec list
```

When the spec is written, the TUI automatically opens the review dialog (Accept / Edit Spec / Reject) for it — no need to remember `/spec-review`.

The acceptance tests in the spec become the verification criteria when the task is later implemented (see the Verify loop).

`/spec list` prints every spec in `specs/` (newest first) with its title, path, and last-modified time — the headless counterpart to the `/spec-review` picker.

---

### /spec-mode

Toggle Spec-Driven Development mode (audit spec §10). When enabled, the agent stops after generating a spec (`specs/<title>.json`) and waits for your review before writing any code.

```
/spec-mode          # toggle
/spec-mode on       # enable
/spec-mode off      # disable
```

The setting is persisted in settings.json as `"specMode"`. In spec mode the agent writes a structured spec first (via `/spec` or the `EnterSpecMode` tool), then stops for review — the review dialog auto-opens on the generated spec (§10.2). **Accepting** a spec in the review dialog also turns spec mode off, so the implementation turn runs to completion instead of stopping again to re-offer the same spec.

---

### /spec-review

Open the Spec-Driven Development review dialog for a generated spec (audit spec §10). Shows the structured spec — requirements, file plan, data models, acceptance tests, edge cases — and lets you **Accept** (queue an implementation turn against the spec), **Edit** (open the JSON in your editor), or **Reject**.

```
/spec-review              # newest spec in ./specs/ (picker when several exist)
/spec-review specs/foo.json
```

Navigation: `↑/↓` or `j/k` scroll the content, `←/→` or `h/l` move between the Accept / Edit Spec / Reject actions, `Enter` activates the selected action, `Esc` closes.

With several specs in `specs/`, a bare `/spec-review` opens a picker (newest first): `↑/↓` or `j/k` highlights a spec, `Enter` opens it, `Esc` closes. In spec mode the dialog also opens automatically after a turn that generated a spec — and after a plain `/spec` that writes one.

If you edit a spec's JSON externally (e.g. via Edit Spec) and re-open it, a **Changes since your last review** section at the top shows exactly which lines changed (green `+` / red `-`), so you can verify your edits before Accepting. Once you have **Accepted** a spec, later re-opens compare against that approved version (**Changes since the accepted version**) — so drift from what you approved is always visible.

---

### /security-review

Run a security-focused review pass. The model looks specifically for vulnerabilities, credential exposure, injection risks, and other security concerns in modified files.

```
/security-review
/security-review <file-path>
```

---

### /init

Initialize Clawde project configuration in the current directory. Creates a `CLAUDE.md` file that acts as persistent project-level context injected at the start of every session.

```
/init
```

---

### /search

Search the codebase using natural language or regex patterns. Wraps the GrepTool and GlobTool with a higher-level interface.

```
/search <query>
/search "TODO" --type ts
/search "function.*export" --regex
```

---

## Search & Files

### /files

List all files currently tracked (read or written) in the active session. Useful for reviewing what context the model has access to.

```
/files
/files --written
/files --read
```

---

### /context

**Aliases:** `context-window`

Show estimated tokens carried by the current conversation against the active model's resolved context window, with percentage used and a usage bar. Use `/ctx-viz` for a category breakdown and `/compact` to reduce usage.

```
/context
```

---

## Memory & Context

### /memory
**Aliases:** `mnemosyne`, `lethesyne`

Manage memory files: the AGENTS.md instruction files that provide project context, plus the project auto-memory store (`MEMORY.md` index + session summaries) that is injected into the system prompt at session start. When auto memory is enabled, background extraction can also append durable facts to `<project>/.clawde/AGENTS.md` under `## Auto-extracted memories`.

```
/memory               — show all AGENTS.md memory files
/memory edit          — open the project AGENTS.md in your editor
/memory edit global   — open the global ~/.clawde/AGENTS.md in your editor
/memory clear         — clear the project AGENTS.md
/memory clear global  — clear the global ~/.clawde/AGENTS.md
/memory status        — show the project auto-memory dir, MEMORY.md index state,
                        memory-file count, and session summaries
/memory init          — seed architecture/conventions/decisions/tasks templates
                        plus a starter MEMORY.md index
```

AGENTS.md locations checked (in priority order):

1. `<project>/.clawde/AGENTS.md`
2. `<project>/AGENTS.md`
3. `~/.clawde/AGENTS.md`  (global)

Project auto-memory lives under `~/.clawde/projects/<project>/memory/`
(`MEMORY.md` plus `sessions/`). When present, the index and the most recent
session summary are injected into the system prompt's `<memory>` block each
turn, so the model starts every session already knowing the project's
architecture, conventions, and recent work. The auto-dream consolidation
pass maintains these files automatically; `/memory status` shows their
state. Disable the injection with the `CLAWDE_DISABLE_AUTO_MEMORY` env var.

---

### /usage

Display a detailed token usage breakdown for the current session. Shows input tokens, output tokens, cache reads, cache writes, and estimated cost per API call.

```
/usage
```

---

### /cost

Show the total token usage and estimated cost for the current session. Provides a quick summary without the per-call breakdown of `/usage`.

```
/cost
```

---

### /stats

Display session statistics: number of messages, tool calls, files modified, tokens used, session duration, and model used.

```
/stats
```

---

### /status

Show the current session status. Includes active model, permission mode, thinking config, connected MCP servers, and loaded plugins.

```
/status
```

---

### /insights

Generate an analytical report of the current session. Prints a structured breakdown of conversation statistics including turn count, token usage (input/output/total), average tokens per exchange, estimated cost, total tool calls, and the most frequently invoked tool.

```
/insights
```

Sample output:
```
Session Insights
──────────────────────────────────────
Conversation
├─ User turns          : 12
├─ Assistant turns     : 12
└─ Completed exchanges : 12

Tokens
├─ Input               : 48320
├─ Output              : 9140
├─ Total               : 57460
└─ Avg per exchange    : 4788

Cost
└─ Estimated USD       : $0.1823

Tools
├─ Total calls         : 34
└─ Most used           : Bash (18 calls)
```

---

### /auto-compact
**Aliases:** `autocompact`

Toggle automatic context compaction. When enabled, Clawde compacts the conversation as the context window fills instead of waiting for a manual `/compact`.

```
/auto-compact        — toggle
/auto-compact on     — enable
/auto-compact off    — disable
```

`on`/`enable`/`1`/`true` and `off`/`disable`/`0`/`false` are accepted. The setting is persisted to `settings.json`.

---

### /ctx-viz
**Aliases:** `context-visualizer`, `ctx`

Open the context-window overlay: tokens used against the window, category breakdown (conversation history, tool results, attachments), rate limits, message counts, tool-call statistics and session cost. In headless mode it prints a summary and category breakdown as text.

```
/ctx-viz
/ctx
/context-visualizer
```

`/context` is a separate, text-only readout of the same window; `/ctx-viz` is the interactive overlay.

---

## Agents & Tasks

### /agents

Manage sub-agents. Sub-agents are parallel model instances that can be spawned to work on independent tasks simultaneously.

```
/agents
/agents list
/agents stop <agent-id>
/agents output <agent-id>
```

---

### /tasks
**Aliases:** `bashes`

Manage tracked background tasks. Tasks are shell commands or model invocations running asynchronously. Monitor progress, fetch output, or stop tasks from this interface.

```
/tasks
/tasks list
/tasks output <task-id>
/tasks stop <task-id>
```

---

### /goal

Set a durable multi-turn autonomous goal. When a goal is active, Clawde continues working across turns until the goal is marked complete, paused, or a 200-turn runaway guard fires. Designed for complex, sustained tasks that would otherwise require repeated manual re-prompting.

```
/goal <objective>                    — set a new goal and begin working autonomously
/goal --tokens 250K <objective>      — set a goal with a soft token budget cap
/goal                                — show current goal status
/goal status                         — show current goal status
/goal pause                          — pause the active goal
/goal resume                         — resume a paused goal
/goal clear                          — delete the current goal
/goal complete                       — request a completion audit
```

When the model believes the goal has been achieved, it calls the `GoalComplete` tool with an audit summary and evidence. Goals can be disabled globally by setting `CLAWDE_GOALS=0` in your environment.

See [Goal System](./advanced.md#goal-system) in the advanced guide.

---

### /managed-agents

Configure the manager-executor agent architecture, where a manager model delegates subtasks to one or more executor agents working in parallel. Includes budget controls and isolation options.

```
/managed-agents                                       — show current configuration
/managed-agents status                                — show current configuration
/managed-agents presets                               — list built-in presets
/managed-agents preset <name>                         — apply a named preset
/managed-agents setup                                 — show setup instructions
/managed-agents enable                                — enable managed agents
/managed-agents disable                               — disable managed agents
/managed-agents reset                                 — remove all managed-agent configuration
/managed-agents configure manager-model <model>       — set the manager model
/managed-agents configure executor-model <model>      — set the executor model
/managed-agents configure executor-turns <n>          — set executor max turns
/managed-agents configure concurrent <n>              — set max concurrent executors
/managed-agents configure isolation on|off            — toggle executor isolation
/managed-agents configure budget-split shared         — shared token pool
/managed-agents configure budget-split percentage:<n> — percentage split (manager gets n%)
/managed-agents configure budget-split fixed:<m>:<e>  — fixed USD caps (manager / executor)
/managed-agents budget <amount>                       — set total budget in USD (0 to clear)
```

Model format: `provider/model` (e.g., `anthropic/claude-opus-4-6`, `openai/gpt-4o`). Configuration persists to `~/.clawde/settings.json` under `managed_agents`.

> **Preview feature.** Behaviour may change across releases.

See [Managed Agents](./advanced.md#managed-agents) in the advanced guide.

---

### /agent

List all available named agents, or show details for a specific agent. Named agents are predefined configurations with their own system prompts, model bindings, and access levels. Useful for discovering what agents are available before starting a session.

```
/agent             — list all visible named agents with access levels
/agent <name>      — show full details for a specific named agent
```

To activate an agent, start Clawde with `--agent <name>`. See [agents.md](./agents.md) for defining custom agents.

---

## Planning & Review

### /plan

Enter plan mode (read-only). In plan mode the model can read files and reason about changes but cannot write, edit, or execute anything. Use this to draft an approach before allowing writes.

```
/plan
/plan <description>
```

For a non-trivial task the model interviews you before presenting the plan: it reads the files the task touches, states a short plan with its open questions, and asks about the genuinely ambiguous items through `AskUserQuestion` before waiting for your confirmation. Read-only lookups and mechanical edits skip that interview.

To exit plan mode, use `/plan exit`, or the plan toggle / permission-mode cycle.

---

### /ultrareview

Run an exhaustive multi-dimensional code review over the current working directory or a specified path. Goes significantly beyond `/review` and `/security-review`, covering:

- **Security** — OWASP Top 10, injection vulnerabilities, cryptographic weaknesses, path traversal, race conditions, dependency risks
- **Performance** — algorithmic complexity, allocations, N+1 queries, blocking I/O, memory leaks
- **Maintainability** — function length, nesting depth, DRY violations, naming, dead code
- **Error handling** — swallowed errors, panic paths, missing input validation
- **Test coverage** — missing tests, brittle tests, missing edge cases
- **API design, documentation, accessibility, and architecture**

Each finding is tagged by category and severity.

```
/ultrareview
/ultrareview <path>
/ultrareview <PR-number>
```

---

## MCP & Integrations

### /mcp

Documented above under [Configuration & Settings](#configuration--settings).

---

### /skills
**Aliases:** `skill`

List and manage skills. Skills are bundled prompt-commands that extend Clawde's capabilities without writing code. They appear alongside built-in commands in the registry.

```
/skills
/skills list
/skills enable <skill-name>
/skills disable <skill-name>
/skills reload
```

---

### /edit-agents and /edit-skill

Open the project's `AGENTS.md` or a discovered skill's markdown in the built-in TUI editor. `/edit-agents` creates the file on first save when it does not exist yet; `/edit-skill` resolves the name through skill discovery, so project and global skills both work.

```
/edit-agents
/edit-skill <name>
```

`Ctrl+S` saves, `Ctrl+Z` / `Ctrl+R` undo and redo, `Ctrl+V` pastes clipboard text, `Ctrl+F` opens the find bar (all matches are highlighted and the one `Enter` jumped to uses a second colour), `Ctrl+Y` / `Ctrl+P` / `Ctrl+K` operate on whole lines, and `Esc` closes (asking once more when there are unsaved changes). The dialog shows line numbers and a scrollbar on the right border. These chords are rebindable in the `TextEditor` context.

---

### ultracode (top effort + keyword)

Run a disciplined **ultracode** workflow for serious coding tasks. Ultracode is clawde's take on Claude Code's `ultrathink`: a supervised procedure that classifies the task, picks a mode, and — when it genuinely helps — delegates bounded work across clawde's native agent primitives, then integrates and verifies in the parent session.

Ultracode is the **highest effort level** — it sits past `max` on the "Smarter" end of the effort ladder and runs the model's top reasoning **plus** the workflow procedure. (It is no longer a `/skill`.) There are two ways to trigger it:

- **In the effort selector.** Run `/effort` and pick **ultracode** — the rightmost level, past the `│` divider, drawn with an animated purple spectrum. Applies for subsequent turns until you change the effort.
- **As a keyword.** Type the single word `ultracode` anywhere in a normal prompt. The keyword renders with a purple gradient in the input, and for that turn the effort is set to ultracode (its operating procedure is injected as a system-prompt addendum). No keyword means no change to normal prompts.

```
please ultracode <task>    — activate ultracode for this one turn via the inline keyword
/effort  →  ultracode      — set ultracode as the current effort level
```

**What it does**

1. **Classify** the task by type, risk, blast radius, verification needs, and whether independent packets exist.
2. **Pick a mode** — *Direct* (small, tightly-coupled work), *Workflow* (multi-phase work executed as isolated passes), or *Delegated* (the default for non-trivial work with independent packets).
3. **Delegate** in delegated mode using native primitives: `Agent` for bounded subagents (with `isolation: "worktree"` / `run_in_background: true`), `TeamCreate` for parallel swarms, and `TaskCreate` for background tasks. It fans out **2–4** subagents (cap ~5) on non-overlapping packets while the parent keeps the blocking critical path.
4. **Integrate** every result in the parent, checking claimed edits against the files and rejecting evidence-free outputs.
5. **Verify** with checks scaled to risk (targeted tests → lint/typecheck → build → smoke → independent review), reporting any skipped checks honestly.

**Composes with `/goal`.** Ultracode governs *how* a turn plans, delegates, integrates, and verifies; `/goal <objective>` keeps the work going *across* turns. Combine them for long, autonomous objectives — the goal loop spans turns while ultracode structures each one.

---

### /plugin
**Aliases:** `plugins`, `marketplace`

Manage plugins. Plugins are loadable modules that can register new commands, tools, and hooks. Browse the marketplace or install from a local path.

```
/plugin
/plugin list
/plugin install <name>
/plugin install <path>
/plugin remove <name>
/plugin reload
```

---

### /chrome

Browser automation via Chrome DevTools Protocol (CDP). Connects to a running Chrome or Chromium instance and lets Clawde control it — navigate pages, click elements, fill forms, evaluate JavaScript, and take screenshots.

First, launch Chrome with remote debugging enabled:

```bash
chrome --remote-debugging-port=9222 --no-first-run
```

Then:

```
/chrome connect [--port 9222]      — connect to Chrome on the given port (default: 9222)
/chrome navigate <url>             — navigate to a URL
/chrome screenshot                 — take a screenshot, saved to a temp file
/chrome click <selector>           — click a CSS selector
/chrome fill <selector> <text>     — fill an input field
/chrome eval <js>                  — evaluate JavaScript and return the result
/chrome disconnect                 — disconnect from Chrome
```

Useful for testing web applications, scraping, or automating browser-based workflows without a separate browser-automation tool.

---

## Authentication

Clawde supports **multiple named accounts per provider** — Anthropic (Claude.ai or Console) and Codex (OpenAI ChatGPT subscription). Each login creates a profile under `~/.clawde/accounts/<provider>/<id>/` and the registry at `~/.clawde/accounts.json` tracks which one is active.

See [Authentication Guide](./auth.md#multi-account-profiles) for the full story and on-disk layout.

### /login

Authenticate with Anthropic or Codex via OAuth PKCE. Opens a browser for the flow and saves tokens under the active profile (or creates a new profile if none exists).

```
/login                            — Claude.ai OAuth (Bearer token, default)
/login --console                  — Console OAuth (creates an API key)
/login --codex                    — Codex / ChatGPT OAuth
/login --label work               — name the new profile "work"
/login --codex --label personal   — Codex login, name the profile "personal"
```

If a profile matching the JWT's email or account_id already exists, that profile is refreshed in place — re-logging-in is idempotent. Use `--label` to either name a fresh profile or to disambiguate.

---

### /logout

Remove credentials. By default removes only the **active** profile for the provider; other stored profiles remain switchable.

```
/logout                — clear active Anthropic profile (drops it from registry)
/logout --codex        — clear active Codex profile
/logout --all          — purge every Anthropic profile + clear any API key in settings
/logout --codex --all  — purge every Codex profile
```

---

### /accounts
**Aliases:** `account`

List every stored account across providers. The active profile in each provider is marked with `*`.

```
/accounts
```

Sample output:

```
Anthropic:
  * personal [pro]    dev@personal.example
    work     [max]    dev@company.example
Codex:
    work              dev@company.example
```

---

### /switch

Switch the active account for a provider. Account switching targets Anthropic unless
`--codex` is passed; this does not change the chat provider, which defaults to Free
Mode (`free/auto`). Run `/accounts` first to see available profile ids.

```
/switch work                     — set active Anthropic profile to "work"
/switch --codex personal         — set active Codex profile to "personal"
```

---

### /password

Pull a remote `vault.json` and use it alongside your local `~/.clawde/auth.json`.
See [Authentication Guide](./auth.md#credential-vault-vaultjson) for the storage
and merge rules.

```
/password          — open the remote vault dialog (HTTPS URL + optional password)
/password status   — show vault status, local vault path, publish path and remembered URL
/password lock     — drop the unlocked vault from memory for this session
```

The dialog shows `https://` as a fixed prefix in the URL field; type only the
site name or host/path (pre-filled from `CLAWDE_VAULT_URL` or the remembered
`settings.json` `config.vaultUrl`; a pasted full URL has its prefix stripped).
A bare site name such as `mysite` expands to
`https://mysite.duckdns.org/clawde/vault.json`. Leave the password blank for a
plaintext `vault.json` served without auth. Otherwise the password is the HTTP
basic auth password for a plaintext `vault.json` (or the vault password for an
encrypted envelope published with `clawde vault init --encrypt`). The URL is
remembered in `settings.json`; the password is never stored. In an SSH
session, paste the password with the terminal's paste shortcut (Ctrl+Shift+V
or right-click); the dialog's `Ctrl+V` reads only the system clipboard of the
machine running Clawde.

When a remote URL is entered, a `Save local copy` checkbox appears below the
password field; check it with `space` to create `~/.clawde/vault.json` if it
is missing (override with `CLAWDE_VAULT_PATH`). Unchecked, a missing local
vault is not created. Either way, `auth.json`, the local `vault.json`, and an
existing plaintext `/var/www/clawde/vault.json` publish copy are equal peer
replicas: after a successful pull every existing plaintext copy is rewritten
with the same commutative, non-duplicated merged set, and vault copies record
the remote URL as informational `origin` metadata. An encrypted publish copy
is skipped by normal sync; rerun `clawde vault init --encrypt` to update it. Clawde loads the local plaintext vault
automatically at startup even when `auth.json` is missing or empty. `esc`
cancels a pull in progress.

Headless modes (`--print`, `acp`, `katban`, `serve`, the standalone gateway)
unlock a remote vault with `CLAWDE_VAULT_URL` plus `CLAWDE_VAULT_PASSWORD` (or
`CLAWDE_VAULT_PASSWORD_FILE`, or `--vault-password-file <path>`). The local
plaintext `vault.json` loads automatically without a password.

```bash
clawde vault status
clawde vault init        # merge auth/local/publish and rewrite all three
clawde vault init --encrypt   # encrypted publish copy; local files stay plaintext
clawde vault publish     # alias for init
CLAWDE_VAULT_PASSWORD='...' clawde --print "hello"
clawde --vault-password-file ~/.clawde/vault.pw --print "/password status"
```

---

## Display & Terminal

### /theme

Documented above under [Configuration & Settings](#configuration--settings).

---

### /output-style

Documented above under [Configuration & Settings](#configuration--settings).

---

### /statusline

Documented above under [Configuration & Settings](#configuration--settings).

---

### /vim

Documented above under [Configuration & Settings](#configuration--settings).

---

### /terminal-setup

Documented above under [Code & Git](#code--git).

---

### /caveman

Activate caveman speech mode. In caveman mode the model strips pleasantries, hedging, articles, and transitional phrases from its responses, producing dense, telegraphic output. Useful for reducing verbosity and saving tokens on long sessions.

```
/caveman             — activate full caveman mode (~75% token reduction)
/caveman lite        — remove pleasantries only (~40% reduction)
/caveman full        — compress sentences and drop articles (default, ~75% reduction)
/caveman ultra       — maximum compression, imperative phrases only (~85% reduction)
```

Deactivate with `/normal`.

---

### /cathead

Activate the Cathead cat persona. Cathead is a friendly cat who is also a fully capable coding assistant: the model keeps full technical accuracy but leans on cat puns, purrs when something is positive or works, and meows for the occasional question.

```
/cathead           — activate the Cathead persona (persisted)
```

Deactivate with `/normal`.

---

### /normal

Deactivate any active speech mode (caveman or cathead) and return the model to its standard response style.

```
/normal
```

---

### /mobile

Display a QR code and download links for the Claude mobile app. Supports a `session` subcommand that generates a QR code linking directly to an active remote Clawde session.

```
/mobile             — show QR code for claude.ai/mobile (works for both platforms)
/mobile ios         — show QR code for the iOS App Store
/mobile android     — show QR code for Google Play
/mobile session     — show QR code linking to the active remote session (requires --remote)
```

---

### /color

Set the prompt bar color for the current session. Accepts standard color names or hex values. The color resets when the session ends unless saved via `/config`.

```
/color               — open the interactive color picker
/color <name>        — set to a named color (e.g., blue, red, green)
/color #ff6b6b       — set to a hex color value
/color default       — reset to the theme default
```

---

### /stickers

Opens the Clawde sticker page (`stickermule.com/claudecode`) in your default browser. Falls back to printing the URL if no browser can be launched.

```
/stickers
```

---

## Diagnostics & Info

### /doctor

Run the Clawde diagnostics suite. Checks configuration integrity, provider connectivity, tool availability, MCP server health, and reports any issues.

```
/doctor
```

---

### /health

Probe every stored free-mode API key and report per-key health. Each key is
checked with a live request to the provider's `/v1/models` endpoint (5s
timeout). Upstreams whose models endpoint does not validate the key get a
confirmation probe instead: **nvidia** and **cloudflare** use a 1-token
`chat/completions` request, and **openrouter** calls `GET /api/v1/key` so the
health sweep spends no inference requests. Keys that fail authentication are
marked exhausted in the running key rings (visible in the footer and
`/ctx-viz`).

Pass an upstream id to probe just that provider — useful when chasing one bad
key without waiting for the whole catalog.

```
/health
/health nvidia
/health groq
```

The same probe runs automatically at startup and every
`health_poll_interval_secs` (default 300s) in the background; the footer shows
a `⚠ N dead` marker when the last sweep found unhealthy keys.

---

### /verify

Run a single execute-and-verify round now: detects the project's test suite
and linter/typechecker, runs them in the sandbox configured by
`verify.sandbox` (`direct` / `git worktree` / `container`), and renders the
boxed per-check report — the same box the auto-verify loop draws after a
writing turn. Use it to check the tree at any time, or after disabling
auto-verify: a manual `/verify` overrides `verify.enabled: false`, so the
auto-loop's off-switch never blocks an on-demand check.

```
/verify          # run both tests and lints (default)
/verify test     # run only the test suite
/verify lint     # run only the linter/typechecker
```

After any verification round (auto-loop or manual `/verify`) the footer shows
a persistent `✓ verify` / `✗ verify` badge so the last round's outcome stays
visible even after the boxed report scrolls out of view; mid-loop auto-fix
rounds add the attempt counter (e.g. `✗ verify (2/3)`). Click the badge to
jump the transcript back to the latest verify box. While a round is running,
the status row shows a spinning `verifying…` indicator so the checks (which
can take a while in the container sandbox) never look like a hang. Each check
row in the box carries its wall-clock duration — e.g. `PASS (12s)` /
`FAIL (1s)` — so a slow test is visible at a glance.

Configure the round via `settings.json` (see the Verify loop section of
`configuration.md`): `verify.sandbox`, `verify.auto_test`, `verify.auto_lint`,
`verify.timeout_secs`, and for the container sandbox `verify.container_image`.

---

### /version
**Aliases:** `v`

Display the current Clawde version string and build metadata.

```
/version
/v
```

---

### /update
**Aliases:** `upgrade`

Check for available updates. Queries the GitHub releases API and displays the latest version. If a newer version exists, prints the download URL or upgrade instructions. Does not auto-update.

All GitHub API calls send the required `User-Agent`, `Accept`, and
`X-GitHub-Api-Version` headers.

```
/update
/upgrade
```

#### GitHub API rate-limit surfacing

When the anonymous API quota runs low (≤ 5 requests remaining), `/update` and
`/release-notes` append a warning with the reset countdown. A `403` response
appends a precise retry hint (`Retry after ~X min`) parsed from the current
response's `Retry-After` header or `X-RateLimit-Reset` timestamp — a
primary-limit 403 carries the reset in the body headers, so the timing shown is
the real one, not a stale store value.

The last-seen quota is persisted to disk (pruned once its reset window
passes) and surfaced in three places:

- the TUI footer as a `⚠ gh N/M (resets in ~X min)` badge when ≤ 5 requests
  remain (red at 0, yellow otherwise)
- `/ctx-viz` as a **GitHub API** section with `Requests: N / M`
  (green > 5, yellow ≤ 5, red at 0)
- `/doctor` as a `GitHub API: N/M requests` line

---

## Export & Sharing

### /export

Export the current session transcript. Supported formats include Markdown, JSON, and plain text. The output is written to a file or printed to stdout.

```
/export
/export --format markdown
/export --format json --output session.json
/export --stdout
```

---

### /copy

Copy the most recent assistant response to the system clipboard. Pass a number to copy the Nth most-recent response. On Linux a `wl-clipboard` or `xclip` backend is used; on macOS and Windows the native clipboard API is used.

```
/copy         — copy the most recent response
/copy 2       — copy the second most recent response
/copy N       — copy the Nth most recent response
```

---

## Self-Hosting: Cat Chat and Katban

Clawde has two intentionally separate self-hosted products:

- **Cat Chat** is a public-facing, sandboxed guest chat. It can use chat and web search, never host files, shells, boards, or development tools. Its links and guest lockouts live under `~/.clawde/catchat/`.
- **Katban** is the serious development feature for agent Kanban boards, project/repository registration, execution, review, verification, and hosted dev sites. Its admin credential and state live under `~/.clawde/katban/`.

The products share only low-level HTTP/caddy utilities. They do not share password policy, session stores, or guest/admin authorization.

See [Cat Chat](catchat.md) and [Katban](katban.md) for setup and operating guidance.


### /chat

Cat Chat — the password-protected guest chat you share with friends. Bare
`/chat` opens the link-manager popup in the TUI; the subcommands manage guest
links directly. This is the chat-facing surface; the Kanban board stays under
[`/katban`](#katban).

```
/chat                       — open the Cat Chat link-manager popup
/chat status                — links, devices, exposure, lockouts
/chat links                 — list guest links
/chat create <NAME>         — create a link (prints the password once)
/chat show <ID>             — link details (devices, expiry)
/chat revoke <ID>           — revoke a link (kicks its devices)
/chat password <ID>         — rotate a link's password
/chat password <ID> --set "PW" — set your own memorable password (not printed)
/chat unblock <BUCKET>      — clear a lockout / 24-hour block (an IP, or
                              'loopback' for a client on the host)
```

The server itself is managed from the shell: `clawde catchat serve|expose`.

---

### /katban

Control the Kanban/agent-board surface from inside Clawde: task boards
(cards, statuses, dependencies), the board's own settings, the board → git
project registry, hosted dev sites, and the status overview. The board,
board-settings, admin and project/site operations are also reachable from the
Katban controls menu (`Alt+G` — see [keybindings.md](./keybindings.md)), whose
rows state the live values; card editing (`card edit` / `card remove` /
`card comment` / `card scope`) stays with this command and the board's web UI.
Guest-chat management is the separate [`/chat`](#chat) command (Cat Chat).

```
/katban                              — status overview
/katban status                       — status overview
/katban board list [--project NAME]  — list cards on a board
/katban board ready [--project NAME] — cards that can start now
/katban board card add <PROMPT> [--project NAME]
/katban board card set <ID> <STATUS> [--project NAME]
/katban board card edit <ID> <PROMPT> [--project NAME] — replace a card's prompt
/katban board card remove <ID> [--project NAME] — discards the card's branch
/katban board card show <ID> [--project NAME] — status, result, commit, diff
/katban board card merge <ID> [--project NAME] — land a reviewed card
/katban board card comment <ID> [--line N] <TEXT> [--project NAME]
/katban board card feedback <ID> [--project NAME] — send its review comments to its agent
/katban board card scope <ID> [PATHS...] [--project NAME]
/katban board link <A> <B> [--project NAME] — A waits for B
/katban board unlink <A> <B> [--project NAME]
/katban board verify on|off [--project NAME] — the verification gate
/katban board auto-review on|off [--project NAME] — the second-agent review pass
/katban board attempts <N> [--project NAME] — rungs per card (1-5)
/katban board attempts-upstreams [ID...] [--project NAME] — pin the rotation
/katban board runtime host|docker [--project NAME] — where attempts execute
/katban board password <PASSWORD>    — set or rotate the board admin credential
/katban board unblock <BUCKET>       — clear an admin lockout
/katban project list                 — board -> git repo registry
/katban site list                    — hosted sites
```

Board commands take `--project NAME` exactly like `clawde katban board ...`
(default: `default`). This command mirrors the `clawde katban` CLI; see
[katban.md](./katban.md) for operating guidance and the Katban spec
(`docs/plans/katban-selfhost-spec.md`) for the full feature plan.

---

## Advanced & Internal

### /thinking

Documented above under [Model & Provider](#model--provider).

---

### /connect

Documented above under [Model & Provider](#model--provider).

---

### /fork

Documented above under [Session & Navigation](#session--navigation).

---

### /effort

Documented above under [Model & Provider](#model--provider).

---

### /summary

Generate a summary of the current session. The model produces a condensed description of what was accomplished. Primarily used internally for session metadata.

```
/summary
```

---

### /context

Documented above under [Search & Files](#search--files).

---

### /sandbox-toggle
**Aliases:** `sandbox`

Enable or disable sandboxed execution of shell commands. When sandbox mode is on, bash/shell commands run in an isolated environment to limit unintended side effects. Supported on macOS, Linux, and WSL2.

```
/sandbox-toggle                          — toggle sandbox mode on/off
/sandbox-toggle on                       — enable sandbox mode
/sandbox-toggle off                      — disable sandbox mode
/sandbox-toggle status                   — show current state and excluded patterns
/sandbox-toggle exclude <pattern>        — add a command pattern to the exclusion list
```

> A restart is recommended after toggling for full effect. On Windows (non-WSL), sandbox mode is not supported.

---

### /think-back
**Aliases:** `thinkback`

Display the extended-thinking traces from previous model responses in the current session. Only available when extended thinking was used for those responses. Pass a number to view the Nth most-recent trace.

```
/think-back         — show the most recent thinking trace
/think-back 2       — show the second most recent thinking trace
/thinkback          — alias
```

Thinking traces appear when the model uses extended thinking mode (see `/thinking`). If no traces are found, Clawde suggests enabling extended thinking.

---

### /thinkback-play

Replay a previous extended-thinking trace as a formatted, step-numbered walkthrough. Useful for reviewing the model’s reasoning path in detail.

```
/thinkback-play         — replay the most recent thinking trace
/thinkback-play 2       — replay the second most recent thinking trace
```

---

### /remote-control
**Aliases:** `rc`

Show or manage the remote-control bridge, which lets a web UI drive this interactive session: prompts typed remotely run locally in this session, text and tool events stream back, and tool-permission prompts are answered from the web UI using the same decision path as the local keyboard.

```
/remote-control          — show bridge status and connection details
/remote-control status   — same as bare /remote-control
/remote-control start    — enable the bridge at next startup
/remote-control stop     — disable it
```

`status` reports the hostname, the device ID (the first 12 characters of the SHA-256 device fingerprint), the bridge server (`CLAWDE_BRIDGE_URL`, default `https://claude.ai`) and whether a session token is present.

`start` only persists `remoteControlAtStartup`; it takes effect on the next launch. The bridge still will not start without a session token — supplied via `CLAWDE_BRIDGE_TOKEN` or `CLAUDE_BRIDGE_OAUTH_TOKEN`, or reused from the bearer credential. Headless runs never start the bridge.

---

### /remote-env

Show and manage the environment variables in config that are forwarded to remote Clawde sessions.

```
/remote-env                       — list (same as /remote-env list)
/remote-env set <KEY> <VALUE>     — set a variable
/remote-env unset <KEY>           — remove one
```

Values are persisted to `settings.json` under `env`. Keys containing `KEY`, `TOKEN`, `SECRET` or `PASSWORD` are masked in the listing.

---

### /web-setup
**Aliases:** `remote-setup`

Run a remote-readiness checklist for the current provider: credentials, SSH agent forwarding, the Clawde config directory, and DNS/port reachability of the provider endpoint. The same check is available on the CLI as `clawde remote-setup`.

```
/web-setup
/remote-setup
```

The SSH-agent line is informational — it is only needed for git over SSH — and does not fail the checklist.

---

## Command Availability

Not all commands are available in all contexts.

### Remote Mode

When running with `--remote`, only a restricted set of commands is available:

`session`, `exit`, `clear`, `help`, `theme`, `vim`, `cost`, `usage`, `plan`, `keybindings`, `statusline`

### Bridge Mode

Over the Remote Control bridge (used by IDE integrations), only `local`-type commands are forwarded:

`compact`, `clear`, `cost`, `files`

### Internal-Only Commands

The following commands are only available when the `USER_TYPE` environment variable is set to `ant` (Anthropic internal builds):

`commit-push-pr`, `ctx_viz`, `good-claude`, `issue`, `init-verifiers`, `mock-limits`, `bridge-kick`, `ultraplan`, `summary`, `teleport`, `ant-trace`, `perf-issue`, `env`, `oauth-refresh`, `debug-tool-call`, `autofix-pr`, `bughunter`, `backfill-sessions`, `break-cache`

### Availability-Restricted Commands

Some commands are available only under certain account or platform conditions:

| Command | Restriction |
|---------|-------------|
| `/fast` | Available when a fast-mode model is configured for the active provider |
| `/privacy-settings` | Opens Anthropic privacy portal (useful for claude.ai accounts) |
| `/sandbox-toggle` | Functional on macOS, Linux, WSL2 only; no-op on native Windows |

### Feature-Flagged Commands

Some commands check `isEnabled()` at runtime. For example, voice-related commands check for audio device availability; the desktop command checks for a display server.
