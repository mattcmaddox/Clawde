# Clawde Tools Reference

This document is the complete reference for every tool available to the Clawde agent. Tools are the mechanism by which the model interacts with the outside world — reading files, running commands, searching the web, and coordinating sub-agents.

---

## Table of Contents

1. [Tool System Overview](#tool-system-overview)
2. [Permission System](#permission-system)
3. [File Tools](#file-tools)
4. [Shell Execution Tools](#shell-execution-tools)
5. [Search Tools](#search-tools)
6. [Web Tools](#web-tools)
7. [Task Management Tools](#task-management-tools)
8. [MCP Integration Tools](#mcp-integration-tools)
9. [Agent Tools](#agent-tools)
10. [Notebook Tools](#notebook-tools)
11. [Planning Tools](#planning-tools)
12. [Worktree Tools](#worktree-tools)
13. [Utility Tools](#utility-tools)
14. [Cron Tools](#cron-tools)
15. [Code Intelligence Tools](#code-intelligence-tools)
16. [Advanced Tools](#advanced-tools)
17. [Tool Framework Internals](#tool-framework-internals)

---

## Tool System Overview

Every tool in Clawde implements a common `Tool` interface. This interface defines:

- **Identity** — name, aliases, MCP info
- **Input schema** — a Zod schema validating the input the model must provide
- **Capability flags** — permission level, network capability, isolated-mode availability, and stateful coordination metadata
- **Permission check** — central permission resolution and any tool-specific check before execution
- **Execution** — `call()` performs the actual operation
- **UI rendering** — React/Ink components for TUI display

Tools are loaded eagerly at session start. The model receives tool descriptions and schemas and selects tools to call. Each tool call goes through permission resolution before `call()` is invoked.

### Tool Concurrency

Tools marked `isConcurrencySafe` may run in parallel with other tool calls. Most write tools are not concurrency-safe. Read-only tools are generally safe to parallelize.

---

## Permission System

### Permission Levels

Each tool is assigned a conceptual permission level based on what it can do:

| Level | Description | Examples |
|-------|-------------|---------|
| **None** | No direct file/process capability. Stateful tools may still use this level, but are gated by their stateful flag. | `SleepTool`, `SendMessageTool` |
| **ReadOnly** | Reads local or remote data without mutating it | `FileReadTool`, `GlobTool`, `WebFetchTool` |
| **Write** | Creates or modifies files or workspace state | `FileWriteTool`, `FileEditTool`, `ConfigTool` |
| **Execute** | Runs code, spawns processes, or schedules future execution | `BashTool`, `CronCreateTool`, `RemoteTriggerTool` |
| **Dangerous** | Broad system access; high blast radius | `ComputerUseTool` |
| **Forbidden** | Registered only to make a hard-block explicit; never executes | none currently |

### Permission Modes

The active permission mode controls how `checkPermissions()` behaves:

| Mode | Behavior |
|------|----------|
| `default` | Routine low-risk work runs without prompting: read-only tools (including read-only network tools), workspace file edits (create, edit, batch edit, patch, notebook edit, including overwriting an existing file), safe/low-risk shell commands, direct test/lint commands, and session bookkeeping (`TodoWrite`, task tracking). Prompts only above low risk: destructive or privileged commands (`rm`, `cp`, `kill`, `chmod`, `apt`, `sudo`, `curl`, piped shells), unknown commands, paths outside the workspace roots, writes to protected paths, and stateful side effects |
| `plan` | Read-only non-stateful tools run freely; writes, execution, and stateful coordination are denied |
| `acceptEdits` | Workspace file edits and low-risk routine work are auto-approved; paths outside the workspace roots and protected paths still prompt; risky execution and stateful side effects still require approval |
| `bypassPermissions` | Skips ordinary prompts, but writes to protected paths, explicit deny rules, forbidden capabilities, and network isolation remain hard boundaries |

There is no separate `Network` permission level. Network reachability is a
capability flag, so a read-only network tool is allowed in default mode while
arbitrary execution remains an execute-level operation.

### Interactive vs. Auto Mode

**Interactive mode** (default REPL): Clawde presents a confirmation prompt only for a request the active mode does not auto-approve — in `default` mode that means requests graded above low risk (destructive or privileged shell commands including `rm` and `cp`, unknown commands, paths outside the workspace roots, protected-path edits, and stateful side effects). The dialog grades the request on a shared risk scale (`read-only < low < moderate < high < critical`; shell commands come from the bash/PowerShell classifiers, other tools from their permission level and capabilities) and offers:

| Key | Option | Effect |
|-----|--------|--------|
| `y` | Allow once: this request only (no rule added) | Runs this one request; adds no permission rule. |
| `Y` | Allow … until exit (memory-only rule) | Adds an in-memory permission rule for the rest of this run; it is not written to settings or project files, and it is lost on exit and on resume. Scope depends on the dialog: file dialogs allow that tool on the exact path, Bash/PowerShell allow that exact command, a generic dialog with an input allows the tool on that input, and a generic dialog without one allows the whole tool. |
| `p` | Always allow … (rule saved in settings) | Saves a permission rule to the user-level `~/.clawde/settings.json`; survives restarts and resume. Same scope as `Y`, widened by a trailing `*` when there is a path, command, or input (so it matches paths/commands/inputs starting with that text); a generic dialog with no input allows the whole tool. |
| `a` | Auto-approve all requests ≤ *tier* risk until exit (not saved in settings) | Raises a session ceiling covering every tool and path: later requests graded at or below this one's tier run without asking; anything above still prompts. It lives in memory only, so it is lost on exit. The ceiling only rises, never reaches `critical`, and is shown in the footer as `auto≤tier`. Not offered on `critical` requests. Paths outside the workspace roots grade `moderate` regardless of tool, so a `read-only` ceiling never covers them. Press Shift+Tab once to clear the ceiling (the mode cycles on the next press). |
| `P` | Always allow commands whose first word is *word* (Bash only, rule saved in settings) | Saves the first word to `allowedBashPrefixes` in settings; later Bash commands whose first word matches run without a prompt, across restarts, unless the command is graded `critical` (irreversible actions and shell writes to protected paths still prompt or are denied by mode). |
| `n` | Deny this request only (no rule added) | Refuses this request; adds no permission rule. |

"Saved" in these options always means the permission rule is written to `~/.clawde/settings.json`. It never means the file being edited, and it never writes to the project's files. The ceiling turns prompts into approvals only: deny rules, `plan` mode, forbidden capabilities, and network isolation are evaluated first and are unaffected. To skip all ordinary prompts, switch modes explicitly (`Shift+Tab` or `bypassPermissions`).

**Bypass mode** (`--dangerously-skip-permissions` or `bypassPermissions`): No ordinary prompts are shown. Writes to protected paths, explicit deny rules, forbidden capabilities, and Ollama network isolation still apply. Use only in trusted, sandboxed environments.

**Protected paths** follow the convention shared by mainstream coding agents: repository metadata (`.git`), agent and tool configuration (`.claude`, `.clawde`, `.codex`, `.agents`, `.vscode`, `.idea`, `.husky`, `.cargo`, `.devcontainer`, `.yarn`, `.mvn`, `.config/git`), and credential or shell configuration locations (`.aws`, `.ssh`, `.gnupg`, `.kube`, `.docker`, `.gitconfig`, `.bashrc`, `.zshrc`, `.netrc`, and similar files). In `default` and `acceptEdits` these prompt; in `plan` and `bypassPermissions` they are refused. The guard runs before allow rules, so a saved allow rule cannot pre-approve a protected path. Ordinary workspace files are routine edit targets, including overwriting an existing file; use version control or `/undo` to review and revert changes. Shell commands that write or delete protected or system paths (`cp` into `.git` or `/etc`, `rm` of protected paths, `mv` touching protected paths, output redirections into protected files, `tee`/`sed -i`/`touch`/`mkdir`/`truncate`/`ln`/`patch` on protected paths, and `find -delete`/`find -exec` mutations under a protected root) are graded `critical`; `find -delete` and `find -exec` in ordinary paths grade `moderate` and prompt. Shell path arguments resolve against the workspace when it is known, so a relative symlink to a protected target is caught. Command substitutions and `eval` bodies are graded recursively, simple `NAME=value` assignments are expanded, and writes whose target is still an unresolved variable grade `critical`. `git config` writes (global, system, local, or a protected `--file`) grade `critical`; read-only `git config --get`/`--list` stay low risk. `awk` programs with `system(...)` or output redirections prompt at least `moderate`, and literal protected targets grade `critical`.

### Permission Rules

Rules are stored per-project and per-user. A rule specifies:

- **Tool name** (or glob pattern matching tool names)
- **Path pattern** (optional, for file tools)
- **Decision**: `allow` or `deny`

Deny rules always win over allow rules. A matching deny hides the tool from the model and blocks direct/internal dispatch; a matching allow exposes the tool and skips the normal approval prompt. Manage individual rules with `/permissions allow|deny <tool>` or edit the comma-separated `Allowed tools` and `Denied tools` entries in the TUI `/settings` screen. The deterministic built-in metadata audit is included in `/doctor`.

### Read-Before-Write Enforcement

File write tools check whether the file was read in the current session before allowing a write. This prevents overwriting files the model has not examined. The `readFileState` map in `ToolUseContext` tracks reads.

---

## File Tools

### FileReadTool

**Permission level:** ReadOnly

Read the contents of a file from the local filesystem. Returns file contents as a string. Supports optional line range to read a subset of a large file.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `file_path` | string | yes | Absolute path to the file |
| `offset` | integer | no | First line to read (1-indexed) |
| `limit` | integer | no | Maximum number of lines to read |

The tool tracks every read in `readFileState` with the file's modification time and content hash. Subsequent writes check this state.

Supports reading: text files, images (PNG, JPG, GIF, WEBP — returned as base64), PDF files (text extraction), and Jupyter notebooks.

---

### FileWriteTool

**Permission level:** Write

Write content to a file. Creates the file and any missing parent directories. Overwrites existing files entirely.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `file_path` | string | yes | Absolute path to write |
| `content` | string | yes | Full file content |

Requires the file to have been read first (or the file to not exist). The previous content is stored for `/undo` support.

---

### FileEditTool

**Permission level:** Write

Perform an exact string replacement within an existing file. Fails if `old_string` is not found or is not unique. Prefer this tool over `FileWriteTool` when making targeted edits, as it only transmits the diff rather than the entire file.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `file_path` | string | yes | Absolute path to the file |
| `old_string` | string | yes | Exact text to replace |
| `new_string` | string | yes | Replacement text |
| `replace_all` | boolean | no | Replace all occurrences (default: false) |

Whitespace and indentation must match exactly.

---

### BatchEditTool

**Permission level:** Write

Apply multiple `FileEditTool`-style edits in a single tool call. More efficient than calling `FileEditTool` repeatedly when making many changes to the same file or across multiple files.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `edits` | array | yes | Array of `{file_path, old_string, new_string, replace_all}` objects |

Edits within the same file are applied in order. If any individual edit fails (string not found, not unique), the batch is aborted and no changes are written.

---

### ApplyPatchTool

**Permission level:** Write

Apply a unified diff patch to one or more files. Accepts standard `diff -u` / `git diff` format patches.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `patch` | string | yes | Unified diff patch text |

Useful when the model needs to express changes in diff format rather than as string replacements.

---

## Shell Execution Tools

### BashTool

**Permission level:** Execute

Execute a shell command in a bash subprocess. The working directory persists between calls within a session. Shell state (variable assignments, `cd`, etc.) does not persist — each call starts from the configured working directory.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `command` | string | yes | Shell command to execute |
| `description` | string | no | Human-readable description shown in the TUI |
| `timeout` | integer | no | Timeout in milliseconds (max 600000) |
| `run_in_background` | boolean | no | Run asynchronously; result delivered via notification |

Output (stdout + stderr) is returned as a string. Commands that produce more than `maxResultSizeChars` of output are truncated.

Always quote file paths containing spaces. Use Unix shell syntax regardless of host OS.

When `run_in_background` is `true`, the task ID is returned immediately. Use `MonitorTool` to check status, retrieve output, or cancel the task.

---

### MonitorTool

**Permission level:** ReadOnly

Monitor background tasks started with `BashTool`'s `run_in_background=true`. Supports listing all tasks, checking the status or output of a specific task, and cancelling a running task.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `action` | string | no | `list` (default), `status`, `output`, or `cancel` |
| `task_id` | string | no | Task ID to inspect or cancel. Required for `status`, `output`, `cancel` |

**Actions:**

| Action | Effect |
|--------|--------|
| `list` | Lists all background tasks with their IDs, status, and names |
| `status` | Shows the status and metadata for a specific task |
| `output` | Retrieves the stdout/stderr output collected so far |
| `cancel` | Sends a termination signal to a running task |

Task statuses: `running`, `completed`, `failed: <reason>`, `cancelled`.

---

### PtyBashTool

**Permission level:** Execute

Execute a command in a full pseudo-terminal (PTY). Required for interactive programs (editors, pagers, prompts) that need terminal capabilities such as ANSI codes, raw input, or window size detection. Behaves like `BashTool` for non-interactive commands.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `command` | string | yes | Command to run in PTY |
| `timeout` | integer | no | Timeout in milliseconds |

---

### PowerShellTool

**Permission level:** Execute

Execute a PowerShell command on Windows hosts. Equivalent to `BashTool` but uses `pwsh` (PowerShell Core) or `powershell.exe` as the shell.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `command` | string | yes | PowerShell command to execute |
| `timeout` | integer | no | Timeout in milliseconds |

Available only when running on Windows.

---

### ReplTool

**Permission level:** Execute

Maintain a persistent REPL session for a supported language (Python, Node.js, Ruby, etc.). State accumulates between calls — variables, imports, and definitions persist for the duration of the session.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `language` | string | yes | Language runtime (`python`, `node`, `ruby`, ...) |
| `code` | string | yes | Code to evaluate |

Useful for iterative data exploration or multi-step computations where re-running from scratch each time would be expensive.

---

## Search Tools

### GlobTool

**Permission level:** ReadOnly

Find files matching a glob pattern. Searches from a specified directory (defaults to the current working directory). Uses the `ignore` walker (`globset` matching), so hidden files and directories, plus paths excluded by `.gitignore`, `.ignore`, `.git/info/exclude` and the global gitignore, are skipped. Returns matching file paths sorted by modification time.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `pattern` | string | yes | Glob pattern (e.g., `**/*.rs`, `src/**/*.ts`) |
| `path` | string | no | Directory to search from |

---

### GrepTool

**Permission level:** ReadOnly

Search file contents using regular expressions. Uses the `ignore` walker (`globset` for the optional glob filter), skipping hidden files and git/exclude-ignored paths. Supports multiple output modes: matching lines with context, file paths only, or match counts.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `pattern` | string | yes | Regular expression pattern |
| `path` | string | no | Directory or file to search |
| `glob` | string | no | File glob filter (e.g., `*.rs`) |
| `type` | string | no | File type filter (e.g., `rust`, `py`, `js`) |
| `output_mode` | string | no | `content`, `files_with_matches`, or `count` |
| `-i` | boolean | no | Case-insensitive search |
| `-n` | boolean | no | Show line numbers |
| `context` | integer | no | Lines of context around each match |
| `multiline` | boolean | no | Enable multiline matching |
| `head_limit` | integer | no | Limit output lines (default 250) |

---

### CodeSearchTool

**Tool name:** `CodeSearch`

**Permission level:** ReadOnly

**Feature gate:** `code_index` (off by default)

Search project code symbols using a local BM25 index built from tree-sitter symbol extraction (TypeScript, JavaScript, Python, Rust, Go, Java, C#, Ruby, C, C++, PHP, Scala). Returns ranked symbols with file, line range and a content snippet. The index is cached in memory per process and keyed by root directory; files over 512 KB and ignored/hidden paths are skipped. Use `Grep` for exact text matches.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `query` | string | yes | Symbol search query (identifier words, camelCase or snake_case) |
| `path` | string | no | Directory to index and search (defaults to the working directory) |
| `top_k` | integer | no | Number of results (default 10, max 50) |
| `refresh` | boolean | no | Rebuild the cached index before searching (default false) |

---

### ToolSearchTool

**Permission level:** ReadOnly

Search available tools by name or keyword to retrieve their full parameter schemas. Used internally by the model to discover deferred tools before calling them.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `query` | string | yes | Tool name or keyword search |
| `max_results` | integer | no | Maximum results (default 5) |

---

## Web Tools

### WebFetchTool

**Permission level:** ReadOnly

Fetch the content of a URL. HTML pages are converted to Markdown with primary-content extraction: `<main>` (largest) or `<article>` (largest) is preferred when present; `<script>`, `<style>`, `<noscript>`, `<template>`, `<head>`, `<nav>`, `<footer>`, `<aside>`, `<form>`, `<iframe>`, `<svg>`, and cookie/consent banner blocks are removed; code blocks are preserved; headings are demoted one level; and exact duplicate sections (case/whitespace normalized) are dropped. Plain text and JSON are returned as text. Responses over 5 MB are rejected, returned text is capped at 100,000 characters with a truncation note, and image responses are attached as image blocks instead of base64 text. Fetched text that matches a small prompt-injection phrase list gets a warning note appended to the result. The `prompt` parameter is accepted for compatibility but does not run model-side extraction. Success metadata includes `url` (final URL after redirects), `requested_url`, and `status`.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `url` | string | yes | URL to fetch |
| `prompt` | string | no | Accepted for compatibility; content is returned without extraction |

**WebFetch is direct and does not follow SearXNG's egress or Tor proxy.** In Tor mode, read pages with an MCP `web_url_read` tool (for example `searxng_web_url_read` when the SearXNG MCP server is configured) instead; ordinary WebFetch exits from the host network. In network private mode (`/private`), WebFetch is blocked and returns an error that names the MCP page reader; that reader works in private mode only when its MCP server sets `allowInPrivate: true`. Network requests are subject to the host's firewall and proxy settings. A fetch that hits a Cloudflare challenge retries with the browser headers.

---

### WebSearchTool

**Permission level:** ReadOnly

Perform a web search and return a list of results with titles, URLs, and snippets. SearXNG responses also include source engine names and published dates when the instance returns them; answers and infoboxes are folded into the text output. Results are deduplicated by canonical URL, capped per domain, and ordered with authority/freshness tie-breaks; partial engine failures with results are returned as success with a warning.

The backend is selected by an explicit `PREFERRED_SEARCH_BACKEND` environment override, then the persisted `preferredSearchBackend` setting, and otherwise automatic fallback:

1. **SearXNG** — configure `searxngUrls` in settings (array of base URLs, or a single `searxngUrl` string), or set `SEARXNG_URL` as an environment override (comma-separated list). Endpoints must be `http://` or `https://` without embedded credentials; they are tried in order, and the instance's `settings.yml` must enable the JSON format.
2. **Firecrawl** — set `FIRECRAWL_API_KEY` (recommended, full web search results), or manage keys with `/keys add firecrawl <key>`. `FIRECRAWL_API_KEY` accepts comma-separated keys for rotation. Firecrawl cooldown state stores key fingerprints rather than API keys.
3. **DuckDuckGo** — no-config fallback.

In automatic mode (`auto`), a configured SearXNG or Firecrawl backend that fails, returns a healthy empty result, or returns only degraded/all-unresponsive diagnostics is skipped so the next backend is tried. Responses with at least one result plus `unresponsive_engines` are a success with a partial warning, not a reason to fall through. Explicitly selecting a backend (`searxng`, `firecrawl`, or `duckduckgo`) keeps failures, empty results, and engine diagnostics visible and never falls through. **`auto` can fall back to Firecrawl or DuckDuckGo, which do not use Tor; set `preferredSearchBackend` to `searxng` (or `PREFERRED_SEARCH_BACKEND=searxng`) for strict SearXNG/Tor search.** Network private mode (`/private`) forces this strict SearXNG path even when `preferredSearchBackend` is `auto` or the environment names another backend; every other network-capable tool is blocked in that mode (tools of an MCP server with `allowInPrivate: true` are the only exception). In the TUI, `/network` (or `Alt+Shift+S`) opens the Network & search panel to switch public/private/offline, pick the saved search backend, and edit the SearXNG endpoint list in place (invalid URLs are rejected). `/sources` shows the last backend and resolved SearXNG endpoints without credentials; in private mode the footer shows `search:searxng (strict)`. There are no per-backend retries for 402/403/429 or timeouts; only the ordered fallback in `auto` mode applies. Native SearXNG requests share one HTTP client, use 6 s per attempt / 10 s max, allow 2 concurrent upstream searches, and coalesce identical in-flight queries.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `query` | string | yes | Search query |
| `num_results` | integer | no | Number of results to return (1–10, default 5; lenient with `5.0`/`"5"`) |
| `language` | string | no | SearXNG language code (for example `en`) |
| `categories` | string | no | Comma-separated SearXNG categories (for example `general`) |
| `engines` | string | no | Comma-separated SearXNG engines, intersected with the host allowlist |
| `pageno` | integer | no | SearXNG page number (1–10, default 1) |
| `time_range` | string | no | Freshness filter: `day`, `week`, `month`, or `year` |
| `safesearch` | integer | no | SearXNG safe-search level (0, 1, or 2; default 0) |
| `mode` | string | no | Search method: `auto` (default), `general`, `news`, `docs`, `images`, or `lookup` |

**Search modes.** `auto` picks a mode from the query with a small deterministic rule set: a `site:` query stays `general`; code/docs cues (`docs`, `api`, `reference`, `error`, `install`, `how to`, …) pick `docs`; time cues (`latest`, `news`, `today`, `release`, …) pick `news`; question prefixes (`who is`, `what is`, `define`, …) pick `lookup`; anything else is `general`. An explicit `mode` always wins. `news` sets a default `time_range` of `week` and sorts by publication date; `docs` ranks documentation hosts ahead of `.gov`/`.edu` and other sites; `lookup` ranks Wikipedia first and keeps answers/infoboxes at the top; `images` sets the `images` category and the `wikicommons.images,tineye` engine set. Explicit `time_range`, `categories`, and `engines` values override the mode defaults. Non-general SearXNG results start with `[via SearXNG] (mode: <mode>)` so the selected method is visible. Bundled skills `search-docs`, `search-news`, and `search-facts` wrap these modes into reusable search-then-read workflows.

---

## Task Management Tools

The task system allows the model to create and track long-running background work. There are two generations of the task API; V2 is preferred.

### TaskCreateTool (V2)

**Permission level:** Execute

Create a new background task. The task runs asynchronously; use `TaskGetTool` or `TaskOutputTool` to poll for completion.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `description` | string | yes | Human-readable task description |
| `command` | string | yes | Shell command or prompt to execute |
| `timeout` | integer | no | Maximum runtime in milliseconds |

Returns a `task_id` for use with other task tools.

---

### TaskGetTool (V2)

**Permission level:** ReadOnly

Get the current state of a task by ID.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `task_id` | string | yes | Task identifier |

Returns status (`pending`, `running`, `completed`, `failed`), progress, and partial output.

---

### TaskListTool (V2)

**Permission level:** ReadOnly

List all tasks in the current session with their statuses.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `filter` | string | no | Filter by status: `all`, `running`, `completed`, `failed` |

---

### TaskUpdateTool (V2)

**Permission level:** Execute

Update the parameters of a running or pending task.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `task_id` | string | yes | Task identifier |
| `description` | string | no | New description |

---

### TaskStopTool (V2)

**Permission level:** Execute

Terminate a running task.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `task_id` | string | yes | Task identifier to stop |

Sends SIGTERM to the task process. If it does not exit within a grace period, SIGKILL is sent.

---

### TaskOutputTool (V2)

**Permission level:** ReadOnly

Retrieve the accumulated stdout/stderr output from a task.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `task_id` | string | yes | Task identifier |
| `offset` | integer | no | Byte offset to read from (for streaming) |

---

### TodoWriteTool

**Permission level:** Write

Write or update the session TODO list. The TODO list is a structured set of tasks tracked across the session and displayed in the TUI sidebar.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `todos` | array | yes | Array of `{id, content, status, priority}` objects |

Status values: `pending`, `in_progress`, `completed`. Priority values: `low`, `medium`, `high`.

---

## MCP Integration Tools

Model Context Protocol (MCP) tools bridge Clawde to external MCP servers. Each discovered server tool is also exposed under the exact public name `<server>_<remote_tool>` (for example `searxng_web_url_read`); per-server allowlists and explicit read-only grants are covered in [MCP](mcp.md#tool-allowlists-and-read-only-tools).

### ListMcpResourcesTool

**Permission level:** ReadOnly

List resources exposed by a connected MCP server.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `server_name` | string | yes | MCP server name as configured |

Returns a list of resource URIs with descriptions.

---

### ReadMcpResourceTool

**Permission level:** ReadOnly

Read the content of a specific resource from an MCP server.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `server_name` | string | yes | MCP server name |
| `uri` | string | yes | Resource URI to read |

---

### McpAuthTool

**Permission level:** Execute

Authenticate with an MCP server that requires credentials. Triggers the server's authentication flow and stores the resulting tokens.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `server_name` | string | yes | MCP server name |

---

## Agent Tools

Agent tools enable multi-agent coordination: spawning sub-agents, forming teams, and passing messages between them.

### SendMessageTool

**Permission level:** Execute

Send a message to another agent (sub-agent or coordinator). Used for inter-agent communication in multi-agent workflows.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `agent_id` | string | yes | Target agent identifier |
| `message` | string | yes | Message content |

---

### TeamCreateTool

**Permission level:** Execute

Create a team of sub-agents to work in parallel on a set of tasks. Each agent in the team receives its own context and toolset.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `team_name` | string | yes | Identifier for the team |
| `agents` | array | yes | Agent configuration objects |
| `coordination_strategy` | string | no | `parallel`, `sequential`, or `consensus` |

---

### TeamDeleteTool

**Permission level:** Execute

Dissolve a team and terminate all its member agents.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `team_name` | string | yes | Team to dissolve |

---

### RemoteTriggerTool

**Permission level:** Execute

Trigger a remote agent or scheduled workflow by name. Used by the cron/schedule system to fire agents at configured intervals.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `trigger_name` | string | yes | Named trigger to fire |
| `payload` | object | no | Optional input data for the trigger |

---

### SkillTool

**Permission level:** Execute

Invoke a named skill (bundled prompt-command) programmatically from within a tool call chain. Built-in search workflow skills are `search-docs`, `search-news`, and `search-facts`; they call `WebSearch` with the matching `mode` and then read the top results. Use `skill="list"` to see all available skills.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `skill` | string | yes | Skill name |
| `args` | string | no | Arguments to pass to the skill |

---

### GoalCompleteTool

**Permission level:** None

Mark the active goal as complete. This tool is surfaced to the model when a `/goal` is active. The model calls it only after performing a genuine completion audit — verifying the goal has been fully met rather than partially addressed.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `audit_summary` | string | yes | Concise summary of the goal-completion audit |
| `evidence` | string | yes | Specific evidence demonstrating the goal was achieved (files changed, tests passed, output produced, etc.) |

Calling this tool triggers the goal system to mark the goal as `Completed` and surfaces the audit results to the user. The model is expected to verify the goal thoroughly before calling — calling without genuine evidence is treated as an error.

See also: `/goal complete` command.

---

## Notebook Tools

### NotebookEditTool

**Permission level:** Write

Edit a Jupyter notebook (`.ipynb`) by modifying, inserting, or deleting cells. Operates on the notebook's JSON structure directly.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `notebook_path` | string | yes | Absolute path to the notebook |
| `cell_index` | integer | no | Cell to edit (0-indexed) |
| `new_source` | string | no | New cell source content |
| `cell_type` | string | no | `code`, `markdown`, or `raw` |
| `operation` | string | yes | `edit`, `insert`, or `delete` |

---

## Planning Tools

### EnterPlanModeTool

**Permission level:** Execute

Switch the agent into plan mode. In plan mode, all write and execute tools are blocked. The agent can only read files, search, and reason. Used to draft an approach before taking action.

No parameters.

Exits automatically when `/plan off` is invoked or when `ExitPlanModeTool` is called.

---

### ExitPlanModeTool

**Permission level:** Execute

Exit plan mode and return to the normal permission mode that was active before `/plan` was called.

No parameters.

---

### EnterSpecModeTool

**Permission level:** None

Switch the session into Spec-Driven Development mode (audit spec §10). For non-trivial tasks, the agent generates a structured specification — requirements, files to touch, data models, acceptance tests, and edge cases — and writes it to `specs/<title>.json` **before** writing any code, then waits for the user to review and accept it.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `task` | string | no | The task to write a specification for |

---

### ExitSpecModeTool

**Permission level:** None

Exit Spec-Driven Development mode and begin implementing against the accepted specification. The implementation runs the spec's acceptance tests (see the Verify loop) and reports progress such as "2/4 tests passing, fixing…" until all pass.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `summary` | string | no | Summary of the accepted spec being implemented |

---

## Worktree Tools

Worktree tools manage git worktrees, enabling the agent to work on multiple branches simultaneously in isolated directories.

### EnterWorktreeTool

**Permission level:** Execute

Create or attach to a git worktree for a given branch. Subsequent file operations run within the worktree's directory.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `branch` | string | yes | Branch name for the worktree |
| `path` | string | no | Directory for the worktree (auto-generated if omitted) |

---

### ExitWorktreeTool

**Permission level:** Execute

Detach from the current worktree and return to the main working directory.

No parameters.

---

## Utility Tools

### AskUserQuestionTool

**Permission level:** Execute

Pause execution and ask the user a question via an interactive prompt in the TUI. Returns the user's typed response. Use sparingly — prefer acting with best judgment and asking only when the choice is genuinely ambiguous.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `question` | string | yes | Question text to display |
| `options` | array | no | Multiple-choice options (renders as a menu) |

---

### BriefTool

**Permission level:** ReadOnly

Emit a short status message to the session output without triggering a full model response. Used in automated pipelines to surface progress updates.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `message` | string | yes | Status message to emit |

---

### SleepTool

**Permission level:** None

Pause execution for a specified duration. Useful in polling loops or when waiting for external processes.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `duration_ms` | integer | yes | Milliseconds to sleep |

Maximum sleep duration is 60000 ms (60 seconds) per call.

---

### ConfigTool

**Permission level:** Write

Read or write Clawde configuration values programmatically. Used by commands and tools that need to persist settings.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `action` | string | yes | `get`, `set`, or `reset` |
| `key` | string | yes | Configuration key |
| `value` | any | no | Value to set (required for `set`) |

---

## Cron Tools

Cron tools manage scheduled agent triggers.

### CronCreateTool

**Permission level:** Write

Create a new scheduled trigger. The trigger fires at the specified cron schedule and executes the configured agent or command.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `name` | string | yes | Trigger name (must be unique) |
| `schedule` | string | yes | Cron expression (e.g., `0 9 * * 1-5`) |
| `prompt` | string | yes | Agent prompt to run on schedule |
| `enabled` | boolean | no | Start enabled (default: true) |

---

### CronDeleteTool

**Permission level:** Write

Delete a scheduled trigger by name.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `name` | string | yes | Trigger name to delete |

---

### CronListTool

**Permission level:** ReadOnly

List all scheduled triggers with their schedules and enabled states.

No parameters.

---

## Code Intelligence Tools

Code intelligence tools query language servers for semantic information about source code.

### LspTool

**Tool name:** `LSP`

**Permission level:** ReadOnly

Query a language server for code intelligence actions. Supports hover documentation, go-to-definition, type definitions, implementations, find-references, document and workspace symbols, completion, rename previews, call hierarchy, and diagnostics. Language servers come from `settings.json` under `lsp_servers`, or from the built-in defaults seeded for extensions that have no configured server.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `action` | string | yes | Action name from the table below |
| `file` | string | yes | Absolute or working-directory-relative path to the source file |
| `line` | integer | no | 1-based line number (required for position-based actions) |
| `column` | integer | no | 1-based column number (required for position-based actions) |
| `new_name` | string | no | New symbol name (required for `rename`) |
| `query` | string | no | Symbol search query for `workspace_symbol` (empty lists all) |

**Actions:**

| Action | Description |
|--------|-------------|
| `hover` | Returns documentation/type info for the symbol at `line`:`column` |
| `definition` | Returns the file and position where the symbol is defined |
| `type_definition` | Returns the type definition location for the symbol |
| `implementation` | Returns implementation locations for the symbol or interface |
| `references` | Lists all references to the symbol at `line`:`column` |
| `symbols` | Returns all symbols (functions, classes, variables) in the file |
| `workspace_symbol` | Searches workspace symbols matching `query` |
| `completion` | Lists completion items at `line`:`column` (capped at 50 rows) |
| `rename` | Returns a workspace-edit preview as JSON without writing files |
| `prepare_call_hierarchy` | Lists call-hierarchy items at `line`:`column` |
| `incoming_calls` | Lists functions that call the symbol at `line`:`column` |
| `outgoing_calls` | Lists functions called by the symbol at `line`:`column` |
| `diagnostics` | Returns LSP diagnostics (errors, warnings) for the file |

Position-based actions are `hover`, `definition`, `type_definition`, `implementation`, `references`, `completion`, `rename`, `prepare_call_hierarchy`, `incoming_calls`, and `outgoing_calls`. The edit tools notify an already-running server with `didChange` after a successful write; `diagnostics` refreshes the file and waits briefly for diagnostics before reading them.

**Configuration** (`settings.json`):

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

A configured server overrides a built-in default that handles the same extension. The built-in table covers common language servers such as `rust-analyzer`, `typescript-language-server`, `pylsp`, `gopls`, `clangd`, `jdtls`, `lua-language-server`, and `yaml-language-server`, including their extensions, args and root markers; duplicates for an already-claimed extension are skipped. If no server is available for a file type, the tool returns an informative message. The tool resolves relative paths against the current working directory.

---

## Advanced Tools

### ComputerUseTool

**Permission level:** Dangerous

Control the desktop GUI — move the mouse, click, type, take screenshots, and interact with applications. Enables the agent to operate software that has no API or CLI interface.

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `action` | string | yes | `screenshot`, `click`, `type`, `key`, `move`, `scroll` |
| `coordinate` | array | no | `[x, y]` for mouse actions |
| `text` | string | no | Text to type |
| `key` | string | no | Key name for key events (e.g., `Return`, `ctrl+c`) |
| `duration` | integer | no | Hold duration in ms for mouse drags |

This tool has the highest blast radius of any tool in Clawde. It requires explicit permission and should only be enabled in controlled environments. All actions are logged in detail.

Requires a display server (X11, Wayland, or Windows Desktop). Not available in headless environments.

---

### StructuredOutput

**Tool name:** `StructuredOutput` (SyntheticOutputTool)

**Permission level:** None

Return structured JSON output as the agent's final response. This tool is surfaced only in non-interactive (SDK/headless) sessions and in hook handlers. The model must call it exactly once at the end of its response to deliver structured data to the caller.

The input schema is open — it accepts any JSON object. The specific expected schema is communicated via the system prompt for each session type.

**Example usage in a hook handler:**

```json
{
  "ok": true,
  "reason": "All tests passed."
}
```

**Example in an SDK session returning structured analysis:**

```json
{
  "summary": "Three security issues found.",
  "issues": [
    { "severity": "high", "description": "SQL injection in login handler" }
  ]
}
```

Calling this tool in an interactive session has no effect; the confirmation string is returned but the structured output is not surfaced to the TUI.

---

## Tool Framework Internals

### ToolUseContext

Every tool receives a `ToolUseContext` at call time. Key fields:

| Field | Type | Description |
|-------|------|-------------|
| `options` | object | Session options: loaded tools, commands, model config |
| `abortController` | AbortController | Abort signal; check `signal.aborted` in long-running operations |
| `getAppState()` | function | Read current TUI app state |
| `setAppState()` | function | Update TUI app state |
| `readFileState` | Map | Tracks file reads (path -> mtime + content) |
| `permissionContext` | object | Current permission mode and rules |
| `setToolJSX` | function | Inject a React/Ink component into the TUI |
| `onPermissionRequest()` | function | Callback to request a permission decision |
| `agentId` | string | Identifier of the calling agent (if sub-agent) |
| `isSubagent` | boolean | True when running as a sub-agent |

### ToolPermissionContext

| Field | Values | Description |
|-------|--------|-------------|
| `mode` | `default`, `plan`, `auto`, `acceptEdits`, `bypassPermissions` | Active permission mode |
| `allowedTools` | string[] | Explicitly pre-approved tool names |
| `deniedTools` | string[] | Explicitly blocked tool names |
| `rules` | PermissionRule[] | Path/tool pattern rules |

### PermissionDecision

The return value of `checkPermissions()`:

| Field | Type | Description |
|-------|------|-------------|
| `behavior` | `allow`, `deny`, `ask` | Resolved decision |
| `updatedInput` | object | Optionally-modified input (e.g., path normalization) |
| `reason` | string | Human-readable explanation for the decision |
