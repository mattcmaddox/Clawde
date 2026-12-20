# Library Unification — Design (2026-12-17)

Status: **draft; phase 1 complete (2026-12-17), phase 2 not started.**

## Problem

Clawde's reusable prompt and context features grew in separate layers. The same
job now has several names, stores, and loaders:

- Instructions: `AGENTS.md` / `CLAUDE.md` / rules files, with several loaders
  (`ContextBuilder` reads only a subset at startup; `claudemd.rs` reads more
  but has no production caller).
- Skills: slash commands in `.clawde/skills/`, prompt commands in
  `.clawde/commands/`, settings templates (`commands` in `settings.json`),
  bundled skills, and plugin skills. The `Skill` tool and slash dispatch read
  different folders.
- Agents: `settings.json` agents, `.clawde/agents/*.md`, built-in default
  agents (`build`, `plan`, `explore`), mode presets
  (`~/.clawde/modes/`, `.clawde/modes/`), and output styles / personas
  (`~/.clawde/output-styles/`). The popup, `/agents`, mode picker, and
  `/output-style` each have their own path.
- Memory: auto-extracted memory in the memdir, plus `AGENTS.md` scopes and
  `.clawde/AGENTS.md`.

The user must remember which idea lives where and which words ("mode",
"agent", "plan", "output style") mean what. This design reduces the
user-facing model to three concepts behind one screen, **Library**.

## Target model

Three concepts, one Library screen:

| Concept | Meaning | When it applies |
|---|---|---|
| **Instructions** | Always-on context: rules, project instructions, memory | Every turn |
| **Skills** | Saved prompts. A one-off injection called by slash name, or by the model through the Skill tool | On call |
| **Agents** | Behaviour bundles: role prompt, tools, model, default voice | When selected |

One object type serves both "custom slash command" and "skill": a saved prompt
that you invoke with `/name`, and that the model can call itself. Built-in app
commands (`/mode`, `/model`, `/memory`, `/library`) stay separate: they run an
app action and never inject a prompt.

**Modes stay a session control**, not a Library item. A mode changes what the
agent may do (permissions, plan posture, autonomy). It stays on `/mode`,
Shift+Tab, and the status line. The text side of mode presets (`careful`,
`fast`, `walkaway`) maps to agent profiles and moves under **Agents** in a
later phase. The active mode stays a switch.

**Memory lives under Instructions** as a separate "Remembered" view. Show the
source and a delete action per entry. Rule: user-written text wins over a
remembered fact.

**Agents carry a default voice.** Picking an agent applies its default output
style. The user can change the voice after; voice stays a separate setting.
Voice = how it talks (tone, detail). Agent = what it does and how it works.

**Coordinator mode and managed agents** stay separate and are not part of the
Library.

## Naming

- The screen is **Library** (`/library`).
- Tabs: **Instructions** (always on), **Skills** (on demand), **Agents**
  (switch behaviour). Use a subtitle and these labels so the purpose is visible
  before a tab opens.

## Facts and hints

One shared fact set describes every Library item. One renderer draws it in the
Library and in adjacent screens (slash typeahead, `/skills`, `/memory`, the
mode picker, the agents picker). No screen writes its own wording.

| Fact | Values |
|---|---|
| When it applies | `every turn` / `on call` / `when selected` / `this session` |
| Who writes it | `you` / `Clawde` / `built-in` / `plugin: name` |
| Where it lives | `project` / `global` / `plugin` / `built-in` |
| Can it block an action | `! gates actions` only when true |
| What it changes | `adds text` / `tools, model, voice` / `permissions` |
| How to use it | e.g. `/review`, model can call it, Enter to activate |

How the hint shows:

1. Compact tags, always visible, in the theme `hint` color: when + who
   (`code-review [on call] [you]`). Words, not glyphs; one glyph `!` only for
   "can block".
2. Full facts on the selected item: a dim line on wide terminals; hidden on
   narrow ones.
3. `i` opens "About this item" with plain sentences and the file path. The key
   lives in the new `KeyContext::Library` in `crates/core/src/keybindings.rs`
   (default `i`). Do not use `?` (global help).
4. One footer legend (`i facts`), not one per tab.

Adjacent concepts that get the same hint treatment:

- **Memory vs Instructions**: `Clawde · global · every turn · delete to remove`
  vs `you · project · every turn`.
- **Skill vs built-in command**: typeahead tags both (`[skill]` / `[command]`).
- **"Plan"** has five meanings today (Tab posture, `/plan` permission mode,
  plan agent, `careful` preset, Library agent). Add a hint where each appears.
- **Plugin items**: tagged `plugin: name`, read-only in About, with the path to
  edit.
- **Sessions vs Memory**: past chats vs facts kept from chats.
- **Inline subagent vs saved Agent**: one-off vs a Library item.

Build shape: one `LibraryFacts` struct filled from item type and one render
function; screens pass facts in.

## Stores and precedence

Precedence: project > user > plugin > built-in.

- **Instructions**: keep `AGENTS.md` paths: `~/.clawde/rules/*.md`, user
  `~/.clawde/AGENTS.md` + `CLAUDE.md`, project `AGENTS.md` + `CLAUDE.md`,
  local `.clawde/AGENTS.md` + `.clawde/CLAUDE.md`.
- **Skills**: canonical project `.clawde/skills/*.md` and user
  `~/.clawde/skills/*.md`. Also read `.agents/skills/`, legacy
  `.clawde/commands/*.md`, legacy `~/.clawde/commands/*.md`, configured extra
  paths, and git URLs. Legacy entries appear in the list and save to the
  canonical folder only when edited. No automatic file move on upgrade.
- **Agents**: canonical project `.clawde/agents/*.md` and user
  `~/.clawde/agents/*.md`; settings `agents` map read as before; legacy custom
  modes and output styles read and shown under Agents.

One skill discovery path serves slash dispatch, the `Skill` tool, `/skills`,
typeahead, and the Library. One resolver serves items in every screen.

## Phases

### Phase 1 — wiring fixes (complete)

Fix the broken seams before adding the new module:

- `/mode` resolves modes through `all_modes_for_project` (was global-only).
- Skill discovery includes legacy `.clawde/commands/` and
  `~/.clawde/commands/`; the `Skill` tool and `/skills` use `discover_skills`
  so `.clawde/skills/` is visible to all three paths (slash, tool, list).
- Startup memory context loads rules, `CLAUDE.md`, `.clawde/AGENTS.md` and
  `.clawde/CLAUDE.md` via `claudemd::load_all_memory_files` (was global
  `AGENTS.md` + walk-up `AGENTS.md` only).
- Plugin registry and hooks are installed into the process globals at startup
  and refreshed on reload; the global registry can be replaced (was a
  write-once `OnceLock` that was never set).
- Custom skills appear in slash typeahead.
- Bare `/output-style` no longer collides with the TUI display toggle; the
  toggle moves to `/display-style` (TUI-only).
- `/memory <subcommand>` reaches the command layer in the TUI (bare `/memory`
  keeps opening the selector).
- Settings screen output-style list matches the built-in styles.

The remaining phase 1 wiring is done: agent `tools` and `memory_scope` reach the
runtime; `CommandTemplate.agent` / `model` are honoured in interactive and
headless runs; plugin manifest `agents` / `skills` / `output_styles` entries
load; `skill_prefetch.rs` is removed; settings command templates are visible
to the `Skill` tool and typeahead. See
[Open items — findings and fixes](#open-items--findings-and-fixes) for the
record of each change.

### Phase 2 — core Library module and resolver

- One typed `library` module in `crates/core` (item kinds, facts, stores).
- One resolver with precedence project > user > plugin > built-in.
- Map agent profiles onto existing `Config` / `QueryConfig` knobs; no runtime
  rewrite.
- One skill expander (`$ARGUMENTS`, `$1`, `$2`, frontmatter) for slash, Skill
  tool, and typeahead.
- Keep inline persona/mode keywords as transient overrides.

### Phase 3 — Library overlay and hints

- `/library` command and TUI overlay with the three tabs.
- Shared facts renderer, compact tags, `i` facts panel, typeahead tags.
- `/agents`, `/skills`, `/memory` open the matching Library tab.

### Phase 4 — cleanup

- Plugin manifest extras and plugin-provided items in the Library.
- Docs match the shipped stores and commands.

## Open items — findings and fixes (2026-12-17)

Each item was traced through the code. All five were implemented on 2026-12-17;
the findings and applied fixes are kept as the record.

### 1. Agent `tools` and `memory_scope`

**Finding.** `clawde_core::AgentDefinition` has no `tools` or `memory_scope`
field. The TUI `agents_view::AgentDefinition` parses both from markdown
frontmatter and edits them, but `to_core()` drops them, and settings-defined
agents cannot declare them. Runtime tool filtering (`filter_tools_for_agent`
and `tools_for_agent_mode` in `crates/cli/src/main.rs`) reads only `access`.
The query loop reads `agent.model`, `max_turns`, `prompt`, and `temperature`
only. `memory_scope` has no consumer and no store: auto-memory is one memdir
per project (`auto_memory_path(project_root)`), controlled by the global
`memory.enabled` / `memory.maxTokens` settings. The original TypeScript system
(per-agent memory scope `project` / `user` / `local` / none) was not ported.

**Fix.**

- Add `#[serde(default)] pub tools: Vec<String>` and
  `#[serde(default)] pub memory_scope: Option<String>` to
  `clawde_core::AgentDefinition`. Fill them in `default_agents`, TUI
  `to_core()`, and `load_agent_definitions` (settings entries). Document both
  in `docs/configuration.md` and `docs/agents.md`.
- Tools: pass the resolved definition to `filter_tools_for_agent` (or pass
  `def.tools`). After the access filter, if `tools` is non-empty keep only
  tools whose name is listed (case-insensitive, like `PermissionManager`).
  Apply on `--agent`, Tab/`/agents` activation, and the `ConfigChange` rebuild.
- `memory_scope`: implemented the minimal honest mapping. `none` skips memdir
  injection for the agent (`query/src/runner/prompt.rs`); every other value
  keeps the current project store and is documented as metadata only until
  per-scope stores land with the Library memory view.

### 2. `CommandTemplate.agent` and `CommandTemplate.model`

**Finding.** `TemplateCommand::execute` expands `$ARGUMENTS`, `$1`, `$2` and
returns `CommandResult::UserMessage`. It never reads `agent` or `model`.
Runtime agent activation lives only in the CLI: `--agent` installs
`query_config.agent_definition` and the filtered tool set; `/agents` activation
raises `agent_mode_changed`, which the main loop handles the same way. Model
resolution per turn comes from `effective_model_for_config(&cmd_ctx.config)`,
and the query loop lets `agent_definition.model` win over `config.model`.
Headless `--print "/cmd"` dispatches only built-in `find_command`, so settings
templates are not dispatched headless at all.

**Fix.**

- Add a prompt result that carries per-invocation overrides, for example
  `CommandResult::UserMessageWith { text, agent: Option<String>, model: Option<String> }`.
  Leave `UserMessage(String)` alone; it has many callers.
- In the interactive loop, before the send path builds `qcfg`, resolve `agent`
  with `resolve_agent`, install the definition and filtered tools, and apply
  `model` (override the definition model when an agent is active, else
  `qcfg.model`). Snapshot the previous agent/model/tool slice and restore after
  the turn starts — same transient pattern as `/mode <name> --turn`; restore
  only after `qcfg` and the tool slice are cloned into the turn.
- Headless: route template names through the template path as well, and apply
  the same overrides to the single-shot `qcfg`.
- Phase 2: the one expander returns `ExpandedPrompt { text, agent, model }`
  and the slash, Skill tool, and typeahead paths consume it.

### 3. Plugin manifest `agents`, `skills`, `output_styles`

**Finding.** `PluginManifest` parses and normalises all three arrays, but the
loader resolves only the implicit `agents/`, `skills/`, `output-styles/`
subdirectories and ignores the manifest arrays for these three (`commands`
extras are handled in `collect_command_defs`). Registry accessors return only
the implicit dirs. `/skills` lists plugin skill dirs (`.md` files or
`<name>/SKILL.md` dirs), but slash dispatch and the `Skill` tool never read
them. `agent_tool` only appends plugin agent files to a subagent prompt; the
agent resolver does not read plugins. No caller reads
`all_output_style_paths`; `all_styles` reads only
`~/.clawde/output-styles/` (not project `.clawde/output-styles/` despite the
docs), and the runtime style registry (`register_runtime_style`,
`all_styles_with_runtime`) has no callers and no clear-on-reload. Also
`discover_skills` scans only flat `*.md`, so plugin `SKILL.md` directories do
not match.

**Fix.**

- Resolve manifest paths in the loader relative to the plugin root and keep
  them on `LoadedPlugin` (file or directory accepted, `./` trimmed). Make
  `all_agent_paths`, `all_skill_paths`, `all_output_style_paths` return the
  implicit dir plus declared entries; expose the plugin name with each path for
  the `plugin: name` tag.
- Skills: extend `discover_skills` (or add `discover_skills_with_roots`) to
  accept extra roots and read both `<name>.md` and `<name>/SKILL.md`. Pass
  plugin skill roots from slash dispatch, `/skills`, TUI typeahead (TUI already
  depends on `clawde-plugins`), and the `Skill` tool (add the `clawde-plugins`
  dep or pass roots in `ToolContext` / `SkillsConfig`).
- Agents: include plugin agent files in `load_agent_definitions` with source
  `plugin: name`, ranked below settings/user and above built-in. Reuse
  `parse_agent_def` so model/tools/prompt work. Replace `agent_tool`'s
  prompt-only listing with the real resolver later.
- Output styles: add clear/register support for the runtime style registry and
  call it at startup and `/plugin reload`, then use `all_styles_with_runtime`
  in `Config::resolve_output_style_prompt`, `apply_persona_knobs`, query prompt
  resolution, and `/output-style`. Include project `.clawde/output-styles/` at
  the same time, or defer both to the phase 2 resolver.

### 4. `skill_prefetch.rs`

**Finding.** Dead code. `crates/query/src/lib.rs` declares and re-exports the
module; `QueryConfig::skill_index` exists but is never read (three initializers
set `None`), no caller spawns `prefetch_skills`, and `format_skill_listing` has
no caller. Its scanner is an older subset (global/project `skills/` plus an
exe-adjacent dir) and diverges from `discover_skills` (legacy commands,
`.agents/skills`, nested `SKILL.md`, configured paths, git, plugins).

**Fix.** Remove `skill_prefetch.rs`, its module/re-exports, and
`QueryConfig::skill_index` plus initializers. The `Skill` tool's `list` covers
model discovery. If the model should see a skill listing every turn, build it
in phase 2 from the single resolver, not a second scanner.

### 5. Settings command templates in the `Skill` tool

**Finding.** `SkillTool` checks bundled skills, then `discover_skills`; it
never reads `ctx.config.commands`. `ToolContext.config` already carries the
map. `list_skills` lists bundled and disk skills only. Settings templates have
no file path, so the tool's path permission check applies only to disk skills.
Slash dispatch order is: built-in, settings template, discovered skill, plugin
command. Prompt typeahead (`dynamic_skill_pairs` in `crates/tui/src/app.rs`)
also scans only `discover_skills`, so settings templates appear in `/help` but
not in prompt typeahead.

**Fix.** In `SkillTool`, after bundled, look up `ctx.config.commands` (before
disk discovery, matching slash dispatch), expand with the same `$ARGUMENTS` /
`$1` / `$2` rule, and skip the file permission gate. Include them in
`list_skills` with a `[settings]` tag. Add the same entries to prompt
typeahead. The phase 2 resolver makes the order one implementation.

### Suggested order

1. Low risk, no new runtime shape: remove `skill_prefetch`; add settings
templates to `SkillTool`; resolve plugin manifest paths in the loader and
registry.
2. Core fields and tools: add `tools` / `memory_scope` to
`AgentDefinition`; wire the tools allowlist; decide `memory_scope` semantics.
3. Per-turn overrides: add the prompt-with-overrides result and handle it in
the interactive and headless loops.
4. Wire the remaining plugin consumers (skills, agents, output styles).

## Future (not scheduled)

- **Side questions and side tasks.** Some agents (for example opencode) let the
  user ask a quick side question or run a small side task without pulling the
  main session off its goal. Add this later as a separate side thread: its own
  short context, no turns added to the main transcript, and a short result
  brought back on request. Reuse the existing subagent/background machinery.
  Do not build it in phase 1. Note: `/btw <question>` exists today as a
  diagnostic command, but it only adds a tagged prompt to the normal user turn,
  so the exchange still enters the main transcript. It is not a side thread.
