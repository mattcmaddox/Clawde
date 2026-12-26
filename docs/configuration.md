# Clawde Configuration Reference

Clawde is configured through a layered system of JSON files, environment
variables, and command-line flags. This document describes every option.

---

## Configuration File Location

The global settings file lives at:

```
~/.clawde/settings.json
```

The directory `~/.clawde/` is created automatically on first run if it does
not exist. The file is standard JSON (or JSONC — comments are stripped before
parsing).

### Per-project settings

Clawde walks up from the current working directory looking for a project-level
settings file. The first file found wins (project settings take precedence over
global settings):

```
<project-root>/.clawde/settings.json
<project-root>/.clawde/settings.jsonc
```

Settings that appear in the project file override the corresponding global
values. Keys absent from the project file fall back to the global value.

---

## Top-level Settings Structure

```json
{
  "version": 1,
  "provider": "anthropic",
  "config": { ... },
  "providers": { ... },
  "modelOverrides": { ... },
  "projects": { ... },
  "commands": { ... },
  "formatter": { ... },
  "agents": { ... },
  "skills": { ... },
  "permissionRules": [],
  "enabledPlugins": [],
  "disabledPlugins": [],
  "hasCompletedOnboarding": false
}
```

Most day-to-day options live inside the `config` object. Provider credentials
live in the `providers` map. Corrected model metadata for self-hosted or
unknown models lives in the `modelOverrides` map — see
[Model metadata overrides](providers.md#overriding-model-metadata).

---

## The `config` Object

The `config` object holds runtime behaviour options.

### Model and token settings

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `api_key` | string \| null | null | Anthropic API key. Overrides `ANTHROPIC_API_KEY` env var. Prefer the env var in shared environments. |
| `model` | string \| null | provider default | Model ID to use. When absent, the provider's default is used (`free/auto` in Free Mode; e.g. `claude-sonnet-4-6` for Anthropic, `gpt-4o` for OpenAI). |
| `max_tokens` | integer \| null | 8192 | Maximum tokens per model response. |
| `provider` | string \| null | `"free"` | Active provider (`free` = Free Mode router across your configured free upstreams). See the [Providers](#providers) section. |
| `defaultEffort` | string \| null | null | Persisted thinking-effort default: `none`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max`, `ultracode`. Applies whenever no session or CLI override exists. Manage with `/config set|get|unset default-effort`. |

A `model` set while `provider` is `free` is resolved against the free catalog: `free/auto`, `<upstream>/<model>` and `free/family/<slug>` route as written, and a pin naming an upstream the catalog no longer has resolves to `free/auto` — the same walk-the-whole-chain route the free provider already takes for it, so the session is not labelled, stored or priced as an upstream that never served the turn.

### Reasoning and effort

Thinking depth is controlled by a single canonical effort level. Per-turn resolution, highest wins:

```text
session override (/effort, /thinking on|off)
  > CLI --effort
  > persisted settings.json  config.defaultEffort
  > provider/model default
```

- `/effort <level>` and `/thinking on|off` are **session-scoped**: they apply to the current conversation (and survive a saved-session resume) but never write to `settings.json`.
- `none` is an explicit "disable thinking" override, distinct from absent. It beats keyword activation (e.g. `ultracode`) and disables thinking where the provider supports it; providers without a disable knob fall back to their minimum level.
- `defaultEffort` is only the fallback — `/effort` or `/thinking` in the session always wins.

Each provider translates the level to its native thinking parameters:

| Provider family | Mapping |
|---|---|
| Anthropic | `budget_tokens` from the level (1024 … 20000), `< max_tokens` |
| OpenAI (GPT-5 / o-series) | `reasoning_effort: none \| minimal \| low \| medium \| high` |
| Google Gemini 2.5 | `thinkingConfig.thinkingBudget` + `includeThoughts` (budget clamped below `maxOutputTokens`) |
| Google Gemini 3.x | `thinkingConfig.thinkingLevel` (`minimal` … `high`) + `includeThoughts` |
| DeepSeek V4 | `thinking.type: enabled\|disabled` + `reasoning_effort: high \| max` |
| Qwen3 (OpenAI-compatible hosts) | `reasoning_effort` |
| Z.AI / Zhipu GLM-5.2+ | `thinking.type: enabled\|disabled` + `reasoning_effort` (`max \| high \| low` on 5.3, full ladder on 5.2) |
| Z.AI GLM-5.3 / 5.3-FLASH | thinking is always on — the API rejects `type: disabled`, so an explicit `none` sends no thinking block and the mildest effort tier |
| Other models (Llama, gpt-oss, …) | no thinking parameters — the level only tunes temperature/prompt behaviour |

In Free Mode the router applies the override per upstream at dispatch time, so `/effort high` correctly turns on Gemini thinking when the chain lands on `free/google/…` and emits `reasoning_effort` for a DeepSeek or Qwen3 model elsewhere — each upstream only ever sees parameters its model family accepts.

#### Adaptive reasoning depth

When **no** effort is configured — no `/effort`, no `--effort`, no
`config.defaultEffort`, no resumed-session effort — Clawde picks one for the
task from signals it already has: the task type (the same classifier the free
router uses), how long the request is, how many files it names, and whether an
attempt in this task already failed. The choice stays fixed through tool rounds,
retries, compaction, and autonomous continuations so the thinking budget and
cacheable guidance do not change mid-task. An explicit `--thinking` budget also
suppresses automatic effort selection.

- It only ever **raises**: code work starts at `high`, and a multi-file change,
design task, or retry after a failure reaches `xhigh`. Nothing above `xhigh` is
ever chosen automatically; `ultracode` stays keyword/CLI-gated.
- An explicit setting always wins. `/effort low` means low, whatever the turn
looks like.
- A raise is skipped when the output budget cannot carry the extra thinking:
at least 2,048 tokens of answer must survive the level's own thinking budget.
The check uses the budget this request asks for, so a raise is not forfeited
just because the free chain might land on a small-cap upstream — the
per-upstream clamp is applied at dispatch, to `max_tokens` and to Gemini's
numeric `thinkingBudget`. Reasoning-aware upstream selection is still pending.
Explicit effort settings are not reduced by this check.
- The footer shows the level in effect, with `(auto·<reason>)` when it was
raised (`task type`, `request size`, `multi-file`, `retry after failure`).

The effective level also selects how strongly the system prompt asks for
reasoning: `none` omits the `## Reasoning before acting` block entirely,
`medium` and below get the baseline version, and `high` and above add the
explicit alternatives/risks/self-check paragraphs. The prompt, the thinking
budget, and the footer therefore always describe the same turn.

### Ollama remote GPU and offline tool mode

Ollama is remote-only by default. Configure the endpoint through
`config.provider_configs.ollama.api_base` (the `/connect` and `/settings` write
target), `OLLAMA_HOST`, or the compatibility path
`providers.ollama.api_base` / `providers.ollama.options.default_host` with a
non-loopback remote endpoint. Clawde fails closed rather than using
`http://localhost:11434`, so it cannot silently run inference on the local CPU.
The nested `config.provider_configs` value wins when both locations are set.

Ollama never participates in free-model / auto routing; it is always an
explicit-selection provider for local/LAN models.

### Session network mode

The session network policy is separate from the model provider. It is not
stored under Ollama and applies with any provider (Ollama, Free Mode, or a
cloud model). It controls tool egress only:

- `public` (default) — network-capable tools are allowed directly. Legacy
  name: `online`.
- `private` — online mode for private search only. `WebSearch` stays
  available and is forced to strict SearXNG (ignores `auto`, any preferred
  backend, and `PREFERRED_SEARCH_BACKEND`); there is no Firecrawl or
  DuckDuckGo fallback. `WebFetch`, shell, sub-agents, MCP tools, and every
  other network-capable tool are removed and rejected at dispatch, even
  under bypass permissions, except tools of an MCP server that explicitly
  sets `allowInPrivate: true` (see `docs/mcp.md`). `WebFetch` explains that it connects directly
  and names the SearXNG MCP page reader as the alternative. The host Tor
  switch (`searxng-egress`) remains the operator boundary; Clawde cannot
  verify it from the client.
- `offline` — network-capable tools are removed and rejected at dispatch,
  even under bypass permissions, while inference continues through the
  configured endpoint. Legacy name: `isolated`. Offline mode also removes
  shell, interpreter, sub-agent, LSP, MCP-resource, test/lint, formatter, and
  other indirect process capabilities from the active tool set. A separate
  OS/container firewall is still recommended for defense in depth.

The mode is persisted at `config.networkMode`, and it is process-wide, so do
not run conflicting modes in the same process. Quick switches are `/online`
(`public`), `/private`, and `/offline`; `/ollama public|online`,
`/ollama private`, and `/ollama isolated|offline` apply the same setting, and
the `/ollama` screen cycles it in place. In the TUI, `/network` (or
`Alt+Shift+S`) opens the Network & search panel with all three modes, the web
search backend, and the SearXNG endpoints in one place; the settings screen
(`/settings`) has a Network mode row too. A legacy
`config.provider_configs.ollama.options.mode` (or top-level
`providers.ollama.options.mode`) is still honored when `config.networkMode` is
absent, with old values mapped `online` → `public` and `isolated` → `offline`;
a write clears the legacy keys.

All canonical request options live under `config.provider_configs.ollama.options`:
`num_ctx`, `num_predict`, `keep_alive`, `temperature`, `top_p`, `top_k`, `seed`,
`stop`, `repeat_penalty`, `repeat_last_n`, `num_keep`, `presence_penalty`,
`frequency_penalty`, `min_p`, `typical_p`, `tfs_z`, `mirostat`, `mirostat_tau`,
and `mirostat_eta`. `/ollama` shows every option with its effective value and
source (a Clawde override, or the model/server default reported by
`/api/show`); `Enter` edits a custom value and `←/→` cycles presets. The
same data is available headless with `/ollama options`, `/ollama set <option>
<value>`, and `/ollama unset <option>`. An explicit `num_ctx` is authoritative
for Clawde's context accounting: the query loop's request trimming,
auto-compaction thresholds, footer context display, token warnings, `/context`,
`/ctx-viz`, and `/diagnostics` all use it instead of the model registry or the
fallback window. Writes mirror the canonical option map to a top-level
`providers.ollama.options` block when present and clear removed keys from both
locations.

While Ollama is the active provider the footer shows a `VRAM: n/N GB` pill.
`N` — the card total — is the one thing Ollama's API never reports, so it comes
from the optional settings under the same
`config.provider_configs.ollama.options` object:

- `vram_probe_cmd` — a command that prints `used,total` in MiB per line (the
  `nvidia-smi --format=csv,noheader,nounits` shape), for example
  `ssh -o BatchMode=yes -o ConnectTimeout=3 gpu-host nvidia-smi --query-gpu=memory.used,memory.total --format=csv,noheader,nounits`.
  Multiple lines (one per GPU) are summed, at most 8 KiB of output is read, and
  each run is capped by a 3s timeout. With a working probe, `n` is whole-GPU
  usage.
- `vram_probe_interval_secs` — how often the probe runs. Defaults to `30` and
  is clamped to a 5s floor. Each run spawns a process (usually `ssh`), so this
  is deliberately slower than the footer's 5-second poll.
- `vram_total_mb` — a declared capacity, e.g. `8192` for an 8 GB card, used
  when no probe is configured or a probe fails. With only a declared capacity,
  `n` is the sum of the loaded models' `size_vram`: Ollama's own accounting,
  which reads lower than the driver's because it excludes other processes and
  CUDA overhead.

With neither setting there is no honest denominator, so the pill is omitted.
With a declared capacity and an unanswered `/api/ps`, the numerator is unknown
and prints as `--` rather than `0.0`, which would claim the card is empty. The
`/ollama` screen carries a VRAM line reporting which of these states applies,
including whether a configured probe failed.

```json
{
  "provider": "ollama",
  "providers": {
    "ollama": {
      "api_base": "http://gpu-host.example:11434"
    }
  }
}
```

### Permission mode

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `permission_mode` | string | `"default"` | Controls how tool permissions are enforced. One of `"default"`, `"acceptEdits"`, `"bypassPermissions"`, `"plan"`. |

See [Permission Modes](#permission-modes) for a full description of each value.

### Interface and output

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `theme` | string | `"default"` | Color theme for the TUI. One of `"default"`, `"dark"`, `"light"`, `"deuteranopia"`. |
| `output_style` | string \| null | null | Named output style (persona). Built-in values: `"default"`, `"concise"`, `"explanatory"`, `"learning"`, `"caveman"`, `"cathead"`. Custom styles can be added as Markdown or JSON files under `~/.clawde/output-styles/`; a JSON style may additionally declare decision knobs (`effort`, `plan`, `askOnAmbiguity`, `checkinCadence`). See [Output styles (personas)](advanced.md#output-styles-personas). |
| `output_format` | string | `"text"` | Output format for headless (`--print`) mode. One of `"text"`, `"json"`, `"stream-json"`. |
| `verbose` | boolean | false | Enable debug-level log output. |

### Web search

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `preferredSearchBackend` | string | `"auto"` | Last-resort backend preference: `auto`, `searxng`, `firecrawl`, or `duckduckgo`. `PREFERRED_SEARCH_BACKEND` overrides it per process/session. `auto` tries SearXNG, Firecrawl, then DuckDuckGo and can fall back to non-Tor backends; set `searxng` for strict SearXNG-only search. |
| `searxngUrls` | array of strings | `[]` | SearXNG base URLs tried in order. Each must be `http://` or `https://` without embedded credentials. A single `searxngUrl` string is accepted as an alias; `SEARXNG_URL` comma-separated env override wins. A non-empty project list overrides the global list; an empty project list inherits the global list. |

Selecting `preferredSearchBackend` in `/settings` updates the warning immediately without mutating the process environment. In the TUI, `/network` (or `Alt+Shift+S`) opens the Network & search panel to pick the backend and edit `searxngUrls` in place; the editor rejects non-http(s) URLs and URLs with credentials, query, or fragment. `/sources` reports the last backend, the configured preference, and resolved SearXNG endpoints (never credentials).

### Context compaction

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `auto_compact` | boolean | true | Automatically compact the conversation context when the context window nears capacity. |
| `compact_threshold` | float | 0.75 | Fraction of the context window that triggers auto-compaction (0.0–1.0). 75% is the research-backed optimal quality point (Chroma 2025); the remaining 25% is working memory for reasoning. |

### Disk hygiene

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `diskCleanThreshold` | integer \| null | 40 | GiB size at which the cargo dev-profile build tree is trimmed. Tier 1 drops rustc's incremental cache automatically (the workspace's own crates rebuild, dependencies stay). Tier 2 runs `cargo clean --profile dev` automatically only above 3x this value or when the filesystem is below 10% free, since it costs a dependency rebuild. Applies only to source checkouts and stands down while a build is running or was built in the last 30 minutes. `0` disables the check; `DISK_CLEAN_THRESHOLD_GIB` overrides it and `CLAWDE_DISABLE_DISK_CLEAN=1` opts out entirely. See [Build-tree disk hygiene](advanced.md#build-tree-disk-hygiene). |

### System prompt

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `custom_system_prompt` | string \| null | null | Replace the default Clawde system prompt entirely with this text. |
| `append_system_prompt` | string \| null | null | Append this text to the end of the assembled system prompt (after AGENTS.md content). |

### Verify loop (execute-and-verify)

At the end of a turn that wrote or edited files, Clawde can run the project's
configured tests and linter (detected from the project structure), feed
failures back to the model for auto-fix, and repeat up to `max_retries` times.
This happens through the `Verify` continuation mode. Separately, the opt-in
`auto_test_after_edit` setting runs the detected test command once after each
successful tool batch that changed files; it does not repeat whole-project
lint after each batch. Disable end-of-turn verification with `"enabled": false`.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `verify.enabled` | boolean | true | Enable the execute-and-verify loop. Set `false` to return to the plain stop-after-one-turn behaviour. |
| `verify.max_retries` | integer | 3 | Maximum auto-fix attempts before failures are surfaced to you. |
| `verify.sandbox` | string | `direct` | Where verification runs. `direct` runs in the project directory (fast, but leaves build artifacts and other side effects). `git worktree` creates a temporary detached worktree, copies your uncommitted changes into it (tracked edits via a git diff, new files verbatim — gitignored files are excluded), runs the checks there, and removes it afterwards — clean isolation with no side effects on your working tree, but it requires the project to be inside a git repository and the first build is cold (no shared `target/` cache). `container` runs each check inside a fresh `--rm` Docker/podman container (docker preferred, podman fallback) with the project directory mounted at `/workspace` and the container's own toolchain — so the host toolchain and everything outside the mount are isolated, and each container is removed on exit. The image is the `CLAWDE_VERIFY_IMAGE` env var when set, otherwise a default per detected language (e.g. `rust:latest`, `node:latest`, `python:latest`, `golang:latest`, `eclipse-temurin:latest`, `gcc:latest`). Requires a container runtime and a project with a recognizable toolchain; unknown projects demand an explicit `CLAWDE_VERIFY_IMAGE`. Note the mount is read-write, so build artifacts (e.g. `target/`) still land in the project directory — `worktree` is the mode to pick when you need zero side effects on the working tree. |
| `verify.auto_test` | boolean | true | Run the detected test suite during end-of-turn verification. |
| `verify.auto_lint` | boolean | true | Run the detected linter/typechecker during end-of-turn verification. |
| `verify.auto_test_after_edit` | boolean | false | Opt in to running the detected test command once after each successful tool batch that changes files. Runs tests only (not whole-project lint); failures are sent back to the model. Adds test latency to edit-heavy turns. |
| `verify.skip_when_no_writes` | boolean | true | Skip verification on turns that only read/searched and wrote no files. |
| `verify.timeout_secs` | integer | 180 | Per-command timeout in seconds. A hung command is killed and reported as a failure. |
| `verify.container_image` | string | unset | Image used by the `container` sandbox. When set it wins over the `CLAWDE_VERIFY_IMAGE` env var and the per-language default, so a project can pin its own toolchain image (e.g. `node:20-slim`) in settings. |
| `verify.semantic_model` | string | `free/auto` | Model route for the opt-in read-only semantic verifier and semantic fixer. Accepts `free/<model>` routes under Free Mode. When the active provider is `ollama`, accepts `ollama/<tag>` or a bare tag such as `ornith:tuned-32k`; leaving the default uses the session's configured Ollama model. Foreign-provider routes are rejected and fall back to the supported model for the active provider. |
| `verify.semantic_retry_model` | string | unset | Retry route for the semantic verifier when the first response has no parseable verdict. Uses the same `free/...` or Ollama rules as `semantic_model`; empty reuses the primary route. |
| `verify.semantic_max_turns` | integer | 3 | Maximum read-only AgentTool turns for one semantic review (bounded to 10). |
| `verify.semantic_fix_max_turns` | integer | 5 | Maximum AgentTool turns for one patch-author semantic fix attempt (bounded to 10). |
| `verify.semantic_max_attempts` | integer | 3 | Maximum semantic fix-and-reverify rounds (bounded to 5). |
| `verify.semantic_fix_max_attempts` | integer | 3 | Maximum fresh patch-author attempts for one `fixable` verdict (bounded to 5). |

When the selected provider is `ollama`, both `ollama/<model>` and a bare Ollama tag are valid for `verify.semantic_model`. A bare tag is normalized to `ollama/<tag>`, including namespaced tags such as `brnpistone/qwen3:latest`.

Example:

```json
{
  "config": {
    "verify": {
      "enabled": true,
      "max_retries": 3,
      "sandbox": "direct",
      "auto_lint": true,
      "auto_test": true,
      "auto_test_after_edit": false,
      "skip_when_no_writes": true,
      "timeout_secs": 180
    }
    // ...or, to verify inside a pinned container image:
    // "verify": {
    //   "sandbox": "container",
    //   "container_image": "node:20-slim"
    // }
  }
}
```

### Memory injection (project auto-memory)

Project memory lives under `~/.clawde/projects/<project>/memory/` (the memdir
convention; `CLAUDE_COWORK_MEMORY_PATH_OVERRIDE` overrides the whole path, and
`CLAWDE_DISABLE_AUTO_MEMORY` disables the injection). When present, the
`MEMORY.md` index plus the most recent `sessions/*.md` summary are injected
into the system prompt's `<memory>` block every turn, so each session starts
already knowing the project's architecture, conventions, and recent work.

The auto-dream consolidation pass maintains these files automatically (now
per-project, so different projects never share memory); `/memory init` seeds
the `architecture.md` / `conventions.md` / `decisions.md` / `tasks.md`
templates plus a starter index, and `/memory status` shows their state. After
a verify round detects the project's test/lint commands, they are recorded
into `conventions.md` (idempotently) so future sessions know how to build and
verify without re-discovery.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `memory.autoMemoryEnabled` | boolean \| null | enabled | Master switch for the project-memory system (injection + auto-dream consolidation + conventions recording). `false` disables injection even when memory files exist. `null` (unset) defers to the env vars and defaults in `is_auto_memory_enabled` — note `CLAWDE_DISABLE_AUTO_MEMORY=1` always wins over this setting. |
| `memory.maxTokens` | integer | unset | Cap on the combined `<memory>` injection in tokens (~4 bytes per token). When the index + session summary exceed it, the summary is dropped first, then the index is clamped at a line boundary. Unset uses the built-in per-file caps (25 KB index / 4 KB summary). Snake_case keys (`auto_memory_enabled`, `max_tokens`) are also accepted. |

Example:

```json
{
  "config": {
    "memory": {
      "autoMemoryEnabled": true,
      "maxTokens": 1500
    }
  }
}
```

### Tool access

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `allowed_tools` | array of strings | [] (all) | Expose only these tools and treat matching calls as explicitly approved. An empty array means all tools are eligible. |
| `disallowed_tools` | array of strings | [] | Hide and hard-block these tools at runtime; deny wins if a name appears in both lists. |
| `deferAdvancedTools` | boolean | true | Send only the core tool set on the first request and let `ToolSearch` expose the rest. Set false to send every configured tool in every request. |

Tool names match the internal names: `Bash`, `Read`, `Write`, `Edit`, `Glob`,
`Grep`, `WebSearch`, `WebFetch`, `TodoWrite`, `TodoRead`, and MCP tool names
prefixed with their server name (`myserver_toolname`).

### Directory access

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `additional_dirs` | array of strings | [] | Additional filesystem paths Clawde is allowed to read and write. Equivalent to passing `--add-dir` on the command line. |

### MCP servers

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `mcp_servers` | array of `McpServerConfig` | [] | Model Context Protocol servers to connect at startup. |

Each `McpServerConfig` object:

```json
{
  "name": "my-server",
  "command": "/path/to/server",
  "args": ["--flag"],
  "env": { "MY_VAR": "value" },
  "type": "stdio",
  "tools": ["web_url_read"],
  "read_only_tools": ["web_url_read"]
}
```

`type` can be `"stdio"` (default) or `"http"` (for HTTP-SSE servers, in which
case `url` is the endpoint). `tools` is an optional allowlist of exact remote
tool names; empty means all, and it applies to user- and project-origin servers.
`read_only_tools` is an optional list of exact remote names granted read-only
permission without an approval prompt; it is honored only for user-origin
servers (a project config ignores it). Tool annotations from the server are
preserved for diagnostics but never grant permission. See [MCP](mcp.md) for
permission, Plan-mode, and headless behavior.

### Environment variables injected into tools

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `env` | object (string → string) | {} | Environment variables injected into every tool execution. Useful for setting project-specific tokens without polluting the system environment. Values may reference existing env vars using `{env:VARNAME}` syntax. |

### Hooks

Hooks let you run shell commands in response to lifecycle events. They are
defined as a map from event name to an array of hook entries.

```json
"hooks": {
  "PreToolUse": [
    { "command": "echo tool=$TOOL_NAME", "blocking": false }
  ],
  "PostToolUse": [
    { "command": "/path/to/my-logger.sh", "tool_filter": "Bash", "blocking": false }
  ],
  "Stop": [
    { "command": "notify-send 'Clawde done'", "blocking": false }
  ]
}
```

Available events:

| Event | When it fires |
|-------|--------------|
| `PreToolUse` | Before a tool executes. Receives event JSON on stdin. |
| `PostToolUse` | After a tool returns its result. |
| `Stop` | When the model finishes its turn (stop reason). |
| `PostModelTurn` | After the model samples a response, before tool execution. |
| `UserPromptSubmit` | When the user submits a prompt. |
| `Notification` | General-purpose notification event. |

Hook entry fields:

| Field | Type | Description |
|-------|------|-------------|
| `command` | string | Shell command to execute. |
| `tool_filter` | string \| null | Only run for this tool name (`PreToolUse`/`PostToolUse` only). |
| `blocking` | boolean | If true, a non-zero exit code blocks the operation. Default: false. |

---

## Permission Modes

The `permission_mode` field (and `--permission-mode` CLI flag) controls how
tool calls are approved.

### `default`

Routine low-risk work runs automatically: read-only tools (file reads,
searches, glob, and read-only network tools), workspace file edits (create,
edit, batch edit, patch, notebook edit, including overwriting an existing
file), safe and low-risk shell commands (`ls`, `cargo build`, `git commit`,
…), direct test/lint commands, and session-local bookkeeping (`TodoWrite`,
task tracking). The user is prompted in the TUI (or the call is denied in
headless mode) only for requests above low risk: destructive or privileged
commands (`rm`, `cp`, `kill`, `chmod`, `apt`, `sudo`, `curl`, piped shells),
unknown commands, reads or writes outside the workspace roots, writes to
protected paths, and stateful tools with side effects. Protected paths follow
the convention shared by mainstream coding agents: repository metadata
(`.git`), agent and tool configuration (`.claude`, `.clawde`, `.codex`,
`.agents`, `.vscode`, `.idea`, `.husky`, `.cargo`, `.devcontainer`, `.yarn`,
`.mvn`, `.config/git`), and credential or shell configuration locations
(`.aws`, `.ssh`, `.gnupg`, `.kube`, `.docker`, `.gitconfig`, `.bashrc`,
`.zshrc`, `.netrc`, and similar files). Shell writes to these paths count as
protected writes too: output redirections, `tee`, `sed -i`, `touch`, `mkdir`,
`truncate`, `ln`, `patch`, and `find -delete`/`find -exec` mutations under a
protected root grade `critical`. Relative shell path arguments resolve through
workspace symlinks when the working directory is known; command substitutions
and `eval` are graded recursively, simple shell variables are expanded, and
`git config` writes (including `~/.gitconfig` and `.git/config`) follow the
same protected-path guard. Keeping prompts rare is deliberate —
a dialog on every edit or `ls` trains the user to approve without reading it.

### `acceptEdits`

File-edit operations inside the workspace are automatically accepted without
prompting, in addition to the low-risk auto-approvals in `default` mode
(safe/low-risk shell commands, direct test/lint commands, and session-local
bookkeeping). Edits to protected paths still prompt, and paths outside the
workspace roots still prompt. Risky execution and stateful coordination still
follow their normal approval policy. This is useful for trusted edit-heavy
workflows without making arbitrary execution implicit.

### `bypassPermissions`

Ordinary approval prompts are skipped. Writes to protected paths, explicit
deny rules, forbidden capabilities, and network-isolation boundaries still
block calls. This mode cannot be used when running as root or via `sudo` on
Unix systems (Clawde blocks it).

Use with caution: the model can read and modify any file reachable from the
current working directory without any user confirmation.

### `plan`

Read-only mode. File reads and searches are allowed; file writes, command
execution, and stateful coordination are blocked. This matches the built-in
`plan` agent's behaviour and is useful for code analysis sessions where you
want to prevent accidental modifications.

The permission mode can also be overridden per-session on the command line:

```bash
clawde --permission-mode acceptEdits "refactor the auth module"
clawde --dangerously-skip-permissions "..."  # equivalent to bypassPermissions
```

---

## AGENTS.md Memory Files

AGENTS.md files are plain Markdown documents that Clawde injects into the
system prompt at startup. They let you give the model persistent context about
your project, coding standards, or personal preferences without repeating
yourself in every session.

### File locations and priority

Clawde loads AGENTS.md files from four locations. They are processed in the
following order (earlier = higher priority, later content is appended below):

| Scope | Path | Description |
|-------|------|-------------|
| Managed | `~/.clawde/rules/*.md` | Global policy files. All `.md` files in this directory are loaded in alphabetical order. |
| User | `~/.clawde/AGENTS.md` | Your personal preferences and instructions, applied to all projects. |
| Project | `<project-root>/AGENTS.md` | Project-level context: architecture notes, conventions, workflows. Typically committed to version control. |
| Local | `<project-root>/.clawde/AGENTS.md` | Local overrides not committed to version control (add `.clawde/` to `.gitignore`). |

Files from all four locations are concatenated (separated by blank lines) into
a single system-prompt fragment. If the same instruction appears at multiple
levels, the narrower scope (Project/Local) effectively wins because it appears
later in the prompt. A top-level memory file larger than 64 KB is skipped with
a warning.

### CLAUDE.md compatibility

Files named `CLAUDE.md` in the same locations are treated identically to
`AGENTS.md`. Both names are supported for compatibility with the TypeScript
Claude Code CLI.

### YAML frontmatter

AGENTS.md files may begin with optional YAML frontmatter to control loading:

```markdown
---
memory_type: project
priority: 10
scope: project
---

# My Project Notes

Always use 4-space indentation. Prefer `anyhow` for error handling.
```

Frontmatter fields:

| Field | Description |
|-------|-------------|
| `memory_type` | Informal label (currently informational only). |
| `priority` | Integer sort priority (lower numbers are prepended first within the same scope). |
| `scope` | Informational label for documentation purposes. |

### @include directives

AGENTS.md files support `@include` to pull in content from other files:

```markdown
# Project Guide

@include ./docs/architecture.md
@include ~/shared-notes/coding-standards.md
```

Paths may be relative to the including file, absolute, or tilde-expanded.
Circular includes are detected and skipped. Files larger than 64 KB are
skipped with a warning comment.

### Disabling AGENTS.md loading

To skip all AGENTS.md files for a session:

```bash
clawde --no-claude-md "your prompt"
```

Or in a session, use the `--bare` flag to disable AGENTS.md, hooks, and
plugins simultaneously.

---

## Providers

Clawde can send requests to multiple LLM providers. Set the active provider
via the `provider` key in settings or the `--provider` CLI flag.

### Provider IDs

| Provider ID | Default model |
|-------------|--------------|
| `anthropic` | `claude-sonnet-4-6` (or latest) |
| `openai` | `gpt-4o` |
| `google` | `gemini-2.5-flash` |
| `groq` | `llama-3.3-70b-versatile` |
| `cerebras` | `llama-3.3-70b` |
| `deepseek` | `deepseek-chat` |
| `xai` | `grok-2` |
| `openrouter` | `anthropic/claude-sonnet-4` |
| `togetherai` | `meta-llama/Llama-3.3-70B-Instruct-Turbo` |
| `perplexity` | `sonar-pro` |
| `deepinfra` | `meta-llama/Llama-3.3-70B-Instruct` |
| `github-copilot` | `gpt-4o` |
| `ollama` | `llama3.2` |
| `lmstudio` | `default` |
| `llamacpp` | `default` |
| `azure` | `gpt-4o` |
| `amazon-bedrock` | `anthropic.claude-sonnet-4-6-v1` |
| `venice` | `llama-3.3-70b` |

### Per-provider configuration

Each provider can have its own entry in the `providers` map (top-level in
`settings.json`) or in `config.provider_configs`. Provider-level `api_key`
and `api_base` override the corresponding environment variables.

```json
"providers": {
  "anthropic": {
    "api_key": "sk-ant-...",
    "api_base": "https://api.anthropic.com",
    "enabled": true,
    "models_whitelist": [],
    "models_blacklist": []
  },
  "openai": {
    "api_key": "sk-...",
    "enabled": true
  },
  "ollama": {
    "api_base": "http://gpu-host.example:11434",
    "enabled": true
  }
}
```

`ProviderConfig` fields:

| Field | Type | Description |
|-------|------|-------------|
| `api_key` | string \| null | API key for this provider. |
| `api_base` | string \| null | Override the default API base URL. |
| `enabled` | boolean | Whether this provider is active. Default: true. |
| `models_whitelist` | array | If non-empty, only these model IDs are offered. |
| `models_blacklist` | array | These model IDs are never offered. |
| `options` | object | Provider-specific passthrough options. |

---

## Environment Variables

| Variable | Description |
|----------|-------------|
| `ANTHROPIC_API_KEY` | Anthropic API key. Checked after the `config.api_key` setting. |
| `ANTHROPIC_BASE_URL` | Override the Anthropic API base URL. |
| `CLAWDE_PROVIDER` | Active provider. Equivalent to `--provider`. |
| `CLAWDE_API_BASE` | Override the API base URL for the active provider. Equivalent to `--api_base`. |
| `CLAWDE_GOALS` | Set to `0` to disable the goal system (`/goal` command and `GoalCompleteTool`). |
| `OPENAI_API_KEY` | API key for the `openai` provider. |
| `GOOGLE_API_KEY` | API key for the `google` provider. |
| `GROQ_API_KEY` | API key for the `groq` provider. |
| `XAI_API_KEY` | API key for the `xai` provider. |
| `OPENROUTER_API_KEY` | API key for the `openrouter` provider. |
| `DEEPSEEK_API_KEY` | API key for the `deepseek` provider. |
| `DEEPINFRA_API_KEY` | API key for the `deepinfra` provider. |
| `VENICE_API_KEY` | API key for the `venice` provider. |
| `GITHUB_TOKEN` | Token for the `github-copilot` provider. |
| `AZURE_API_KEY` | API key for the `azure` provider. |
| `HF_TOKEN` | Token for the `huggingface` provider. |
| `NVIDIA_API_KEY` | API key for the `nvidia` provider. |
| `CLAWDE_BRIDGE_URL` | Enable the remote-control bridge by setting the server URL. |
| `CLAWDE_BRIDGE_TOKEN` | Bearer token for the remote-control bridge. |
| `DISK_CLEAN_THRESHOLD_GIB` | Override `diskCleanThreshold` for the cargo dev-tree hygiene check. `0` disables it. |
| `CLAWDE_DISABLE_DISK_CLEAN` | Set to `1` to hard-disable automatic cargo dev-tree hygiene. |
| `RUST_LOG` | Tracing filter (e.g. `debug`, `clawde_core=trace`). |

---

## Custom Slash Commands

User-defined slash commands can be added to the `commands` map:

```json
"commands": {
  "review": {
    "template": "Please review the following code for bugs and style: $ARGUMENTS",
    "description": "Review code",
    "agent": "plan",
    "model": null
  }
}
```

`CommandTemplate` fields:

| Field | Description |
|-------|-------------|
| `template` | Template string. `$ARGUMENTS` is replaced with whatever the user types after the command name. |
| `description` | Short description shown in `/help`. |
| `agent` | Optional named agent for this command's turn (e.g. `"plan"`, `"build"`, `"explore"`). Applies to that turn only, in interactive and headless runs. |
| `model` | Optional model override for this command's turn. Overrides the agent's model when `agent` is set. |

Use the command with `/review path/to/file.rs`.

---

## Named Agents

Agents are named configurations that combine a system prompt prefix, model,
permission level, and turn limit. Three are built in:

| Agent | Access | Description |
|-------|--------|-------------|
| `build` | full | Read, write, and execute. For feature implementation. |
| `plan` | read-only | Read files; no writes or commands. For analysis and planning. |
| `explore` | search-only | Search and read. For rapid codebase exploration. |

You can define custom agents in `settings.json`:

```json
"agents": {
  "review": {
    "description": "Code review agent",
    "model": "anthropic/claude-haiku-4-5",
    "temperature": 0.3,
    "prompt": "You are a senior engineer doing code review. Be thorough and direct.",
    "access": "read-only",
    "visible": true,
    "max_turns": 30,
    "color": "magenta"
  }
}
```

`AgentDefinition` fields:

| Field | Type | Description |
|-------|------|-------------|
| `description` | string \| null | Description shown in `@agent` autocomplete. |
| `model` | string \| null | Model override for this agent. |
| `temperature` | float \| null | Sampling temperature override. |
| `prompt` | string \| null | System prompt prefix (prepended before the main system prompt). |
| `access` | string | Permission level: `"full"`, `"read-only"`, or `"search-only"`. |
| `visible` | boolean | Whether to show in autocomplete. Default: true. |
| `max_turns` | integer \| null | Maximum agentic turns. |
| `color` | string \| null | ANSI display color: `"cyan"`, `"magenta"`, `"green"`, `"yellow"`, etc. |
| `tools` | string array | Tool allowlist applied after the access filter. Names are case-insensitive; empty means all tools the access tier allows. |
| `memory_scope` | string \| null | `"none"` stops project-memory injection for the agent. Other values keep the current project store and have no separate effect yet. |

Invoke an agent with `@agentname` in the TUI or `--agent agentname` on the CLI.

---

## Managed Agents Configuration

The `managed_agents` key stores the managed-agents architecture configuration set via `/managed-agents configure`. It is written automatically by the command and rarely needs to be edited manually.

```json
"managed_agents": {
  "enabled": true,
  "manager_model": "anthropic/claude-opus-4-6",
  "executor_model": "anthropic/claude-sonnet-4-6",
  "executor_max_turns": 20,
  "max_concurrent_executors": 3,
  "executor_isolation": true,
  "budget_split": {
    "type": "percentage",
    "manager_pct": 20
  },
  "total_budget_usd": 5.00
}
```

`budget_split` types:

| Type | JSON | Description |
|------|------|-------------|
| `shared_pool` | `{ "type": "shared_pool" }` | All agents draw from a single pool |
| `percentage` | `{ "type": "percentage", "manager_pct": 20 }` | Manager gets N% of total budget |
| `fixed_caps` | `{ "type": "fixed_caps", "manager_usd": 0.50, "executor_usd": 2.00 }` | Per-role USD caps |

Configure via `/managed-agents configure` or `/managed-agents preset <name>`. Set `enabled: false` to disable without removing the configuration. Configured caps are validated before saving and enforced before provider dispatch. Budgets are per top-level run, priced by the actual provider/model that serves each request, and shared by the manager and executors. Free models cost `$0.00`; their token use is still recorded in the run ledger and the lifetime `free-usage.json` ledger. Token-only caps are not configured yet.

---

## File Formatters

Formatters run automatically after Clawde writes a file whose extension
matches. They are defined in the `formatter` map:

```json
"formatter": {
  "prettier": {
    "command": ["prettier", "--write"],
    "extensions": [".ts", ".tsx", ".js", ".json"],
    "disabled": false
  },
  "rustfmt": {
    "command": ["rustfmt"],
    "extensions": [".rs"],
    "disabled": false
  }
}
```

| Field | Description |
|-------|-------------|
| `command` | Command array. The filename is appended as the final argument. |
| `extensions` | File extensions this formatter handles (include the leading dot). |
| `disabled` | Set to true to temporarily disable without removing the entry. |

---

## Annotated Example `settings.json`

```json
{
  // Settings schema version
  "version": 1,

  // Active provider (can be overridden per-session with --provider)
  "provider": "anthropic",

  "config": {
    // Omit api_key here; use ANTHROPIC_API_KEY env var instead
    "api_key": null,

    // Model — leave null to use the provider's default
    "model": null,

    // Cap responses at 8 192 tokens
    "max_tokens": 8192,

    // In the TUI, ask before writing files or running commands
    "permission_mode": "default",

    // Dark theme for the TUI
    "theme": "dark",

    // Compact when context window is 75% full
    "auto_compact": true,
    "compact_threshold": 0.75,

    // Show debug logs
    "verbose": false,

    // Plain text output in --print mode
    "output_format": "text",

    // Add a custom instruction to every session
    "append_system_prompt": "Always explain your reasoning before making changes.",

    // Block the Bash tool globally
    "disallowed_tools": ["Bash"],

    // Inject a variable into every tool execution
    "env": {
      "MY_PROJECT_TOKEN": "{env:HOME}/.project_token"
    },

    // Run a script after every tool use
    "hooks": {
      "PostToolUse": [
        {
          "command": "/home/user/scripts/audit-log.sh",
          "blocking": false
        }
      ]
    },

    // Connect an MCP server at startup
    "mcp_servers": [
      {
        "name": "filesystem",
        "command": "mcp-server-filesystem",
        "args": ["/home/user/projects"],
        "env": {},
        "type": "stdio"
      }
    ]
  },

  // Per-provider credentials and options
  "providers": {
    "anthropic": {
      "api_key": null,
      "enabled": true
    },
    "openai": {
      "api_key": "sk-...",
      "enabled": true
    },
    "ollama": {
      "api_base": "http://gpu-host.example:11434",
      "enabled": true
    }
  },

  // Correct metadata for self-hosted / unknown models (keyed by provider/model).
  // Overrides win over the models.dev catalog.
  "modelOverrides": {
    "custom-openai/my-local-llm": {
      "contextWindow": 32768,
      "maxOutputTokens": 4096,
      "name": "My Local LLM"
    }
  },

  // Custom slash commands
  "commands": {
    "test": {
      "template": "Run the tests for $ARGUMENTS and report any failures.",
      "description": "Run and report tests"
    }
  },

  // Auto-run prettier on JS/TS file writes
  "formatter": {
    "prettier": {
      "command": ["prettier", "--write"],
      "extensions": [".ts", ".tsx", ".js", ".jsx"],
      "disabled": false
    }
  }
}
```
