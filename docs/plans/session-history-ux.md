# Sessions & History — UX and Store Plan (2026-12-17)

Status: **Phases 1–4 complete (2026-12-18).**

Phase 4 record (2026-12-18): direct store writers are private or `pub(crate)`;
CLI, query state emission, and `/undo`/`/revert` route through `session_store`;
`/search` follows store save, rename, and delete; list/resume ignore
SQLite-only rows. Workspace checks, focused tests, and manual tmux checks
passed. `/search <query>` now reaches the session search command in the TUI;
bare `/search` and `/find` still open the project file-search overlay.

Open items: none.

## Goal

Make session history predictable. Every screen shows the same sessions with the
same titles. Resume uses the saved working directory and its project context.
The user always knows which project a list or a resume action covers.

## Problems to fix

| # | Problem | Phase |
|---|---|---|
| 1 | In-session resume and `/move` write history to the startup project's transcript bucket. | 2 |
| 2 | Resume keeps startup context (`AGENTS.md`, git status) from the launch folder. | 2 |
| 3 | Headless resume ignores `session.working_dir` and does not update the project transcript. | 1, 2 |
| 4 | Session JSON and project JSONL transcripts disagree on messages, titles, and existence. | 1 |
| 5 | "Latest" actions and lists use different scopes (project vs global). | 3 |
| 6 | Resume leaves the TUI header and some project config fields stale. | 2 |
| 7 | Resume gives no notice on a working-directory switch or a missing saved folder. | 2 |
| 8 | External history import is invisible before the first prompt. | 3 |
| 9 | Session IDs have no path traversal check in the session store. | 1 |
| 10 | SQLite's role next to the two session stores is not defined. | 1 |

## Target behaviour

### Terms and store ownership

- **Transcript**: `~/.clawde/projects/<base64(project_root)>/<id>.jsonl`.
  Canonical for messages, active branch, titles, synopsis, last prompt, and
  state events.
- **Session record**: `~/.clawde/sessions/<id>.json`. Holds metadata only:
  model, effort, working directory, project root, tags, cost, tokens, fork
  links. New saves stop writing full messages after migration.
- **In-memory session**: `ConversationSession` stays the combined value used by
  the TUI, CLI, and commands. It is rebuilt from the transcript plus the record.
- **One store API**: a new `crates/core/src/session_store.rs` owns ID
  validation, path resolution, load, save, list, rename, delete, and fork.
  Existing `history` functions delegate to it.
- **Locate by ID**: the record supplies `project_root`. If a transcript-only
  session has no record, scan the project buckets for `<id>.jsonl`. Both
  transcript-only and record-only legacy sessions must load.
- **Titles**: rename and generated titles write the transcript entry. A single
  writer updates the record's display title cache. Browser, recents, `/history`,
  and `/session list` all read the same title.
- **SQLite**: `~/.clawde/sessions.db` is a derived index for `/search` only.
  It never drives lists or resume. The store updates and deletes it with the
  session.
- **ID safety**: every store operation rejects IDs with `/`, `\`, `..`, or an
  empty value. Reuse the check from `session_storage::transcript_path`.

### Scope rules

The current project is `git_utils::project_root(working_dir)`: the git root,
or the working directory outside a repo.

| Action | Scope |
|---|---|
| Start screen recents | Current project |
| `/history` and `/session` browser (default) | Current project |
| Bare `/resume`, `--continue`, `--resume` with no ID | Current project |
| `/resume <id>`, `--resume <id>` | Any project (explicit ID) |
| `/session list` | Current project; `--all` for all projects |
| `/session prune` | Current project; `--all` for all projects |
| `--all-projects` with `--continue` or `--resume` (no ID) | Any project |
| Session browser | Default current project; toggle to "All projects" |

Rules:

- A plain `clawde` launch never resumes. It starts a new empty session.
- When a list is empty, say so for the current project and name the project.
- Each "All projects" row shows the project path.
- The scope toggle and any new keys go through
  `crates/core/src/keybindings.rs`; add a default there.

### Working directory on resume

One helper applies a resumed session in every path: startup `--resume`,
`/resume <id>`, browser Enter, and headless `--resume`.

- If the saved working directory exists and is a directory, use it.
- If it is missing, use the current working directory and show a warning. Do
  not switch silently. Save the current directory on the next record write.
- The helper updates all project state together: `tool_ctx` and `cmd_ctx`
  working directories, `config.project_dir` on both, `app.config.project_dir`,
  `base_query_config.working_directory`, `app.set_working_directory` (cwd and
  git branch), project libraries/plugins/MCP lookups, and the transcript root.
- Rebuild startup context (`AGENTS.md`, git status, platform, date) from the
  resumed working directory. Do not keep the launch folder's context.
- Show a persistent notice when the directory changes:
  `Resumed session from <saved path>. Working directory is <path>.`
  In headless mode write notices to stderr so stdout stays clean.
- `/move` uses the same update path and moves the current transcript to the
  new project bucket. The old project no longer lists the session.

### External import notice

- On a new session with pending imported history, show a notice on the start
  screen before the first prompt:
  `Found <N> <source> session(s) for <project>. Added to your first message.`
  Add a pointer to `/import-config`.
- Keep the transcript visually empty until the first prompt, as today.
- If history was already imported for the project, show a muted info line, not
  only a tracing log.
- Clear the notice on resume, `/clear`, and `/new`.

## Phases

### Phase 1 — One session store and integrity

**Files:** new `crates/core/src/session_store.rs`; `crates/core/src/lib.rs`
(`history`); `session_storage.rs`; `crates/commands/src/{lib,session,session_tools}.rs`;
`crates/cli/src/main.rs`; `crates/tui/src/app.rs`.

**Work:**

1. Add the store API with ID validation. Load messages from the transcript's
   active branch (`active_branch_messages`) and metadata from the record.
   Record-only legacy sessions keep their messages until migration.
2. Startup migration: write a transcript for each legacy record that has
   messages and no transcript, using its `working_dir`. Write and flush the
   transcript first, then save the metadata-only record. If `working_dir` is
   missing or not valid, keep the old record untouched and log a warning.
3. Add loading for transcript-only sessions (no record): use defaults for
   model/effort and the transcript cwd for `working_dir`. Rebuild the record on
   the next save.
4. Route all session operations through the store:
   - resume (`--resume`, `/resume`, browser, `/resume` command);
   - lists (recents, browser, `/history`, `/session list`);
   - rename, generated titles, fork, export, delete, prune;
   - SQLite `/search` index updates.
5. Make rename write the transcript `custom-title` entry and update the record.
   Make generated titles visible to both project and global lists. Make fork
   write its new transcript immediately so it appears in history before the
   next turn.
6. Route headless runs through the store. New and resumed `--print` runs write
   the transcript on completion and exit. Preserve the current JSON stdout and
   stream output.
7. Treat SQLite as a derived index. Update it from the store on save, rename,
   delete, and prune. Rebuild it on startup if it is missing.

**Tests (focused, scratch `CLAWDE_HOME`):**

- invalid session IDs are rejected for load, rename, delete, and resume;
- transcript-only session loads and saves a record;
- legacy record-only session is migrated once and keeps all messages;
- metadata and messages do not duplicate after save;
- rename survives a reload from both project and global lists;
- generated title appears in `/session list`;
- fork appears in its project list before a new turn;
- headless/print session writes a transcript that `list_sessions` returns;
- delete removes record, transcript, and SQLite rows.

### Phase 2 — Resume correctness

**Files:** `crates/cli/src/main.rs`; `crates/commands/src/new_move.rs`;
context helpers near `ContextBuilder` / startup context in `main.rs`.

**Work:**

1. Extract startup context assembly into one helper that takes a working
   directory. Call it at startup and after every working-directory change.
2. Add one `adopt_resumed_session` path for startup resume, `/resume <id>`,
   browser resume, and headless resume. It must call the shared directory
   update path and rebuild startup context. Remove the separate copies in the
   `ResumeSession` arm and the `pending_resume_session_id` block.
3. Compute transcript root and cwd at write time from the live working
   directory, not from locals captured before the event loop. Remove the fixed
   `transcript_project_root` and `transcript_cwd`. This also covers `/move`
   and agent-driven directory changes.
4. Apply the saved working directory in headless `--resume` before the query
   starts. Use the transcript under the resumed project for state replay.
   Never overwrite a valid saved `working_dir` with the launch directory.
5. Update `/move`: move the transcript file to the new project bucket, update
   the record's `project_root` and `working_dir`, refresh project-scoped state,
   and rebuild startup context.
6. Add the switch and missing-directory notices. In the TUI use a persistent
   system/status line; in headless use stderr.

**Tests:**

- resume in project B a session saved in project A: new messages land only in
  A's transcript bucket, and no copy appears under B;
- model context after resume contains A's `AGENTS.md`/git state and not B's;
- TUI `current_dir`, `git_branch`, and all `project_dir` fields move to A;
- missing saved folder keeps the current folder and shows the warning;
- headless `--resume` from B uses A's working directory, updates A's
  transcript, and keeps A in the record;
- `/move` re-homes the transcript and changes context once, with no duplicate
  session in the old project.

### Phase 3 — Scope, labels, and import visibility

**Files:** `crates/cli/src/main.rs` (CLI flags/help); `crates/commands/src/lib.rs`,
`session.rs`; `crates/tui/src/app.rs`, `render.rs`, `session_browser.rs`;
`crates/core/src/keybindings.rs`; docs.

**Work:**

1. Add `--all-projects` to the CLI for no-ID resume/continue. Resolve the
   latest session with the store using the selected scope. Use the same rule
   in interactive and headless modes. If none exists, name the scope in the
   warning and start a new session.
2. Change command scopes:
   - bare `/resume` picks the latest session for the current project;
   - `/session list` lists the current project; add `/session list --all`;
   - `/session prune` covers the current project; add `--all`;
   - explicit IDs still work from any project.
   Update command help, completions, and `docs/cheatsheet.md`.
3. Start screen:
   - header reads `Recent in <project>`;
   - empty state says `No saved sessions for this project yet.`;
   - clear actions/labels for "Start new session" and "Resume latest" when
     recents exist. Never auto-resume.
4. Session browser:
   - add a scope selector (Project / All projects), default Project;
   - show scope and project path in the header;
   - in All projects, show each session's project path;
   - reload the list and welcome recents after resume, rename, fork, delete,
     and title refresh.
5. Add the external import notice state and render it on the start screen. Keep
   the pending-history behavior unchanged: no visible transcript until the
   first prompt. Add the already-imported info line. Clear both on resume,
   `/clear`, and `/new`.
6. Update docs: `docs/advanced.md` (session storage, scope, working-directory
   rule), `docs/cheatsheet.md` (commands and scope), provider/help text for new
   flags. State the canonical stores and SQLite's search-only role.

**Tests:**

- CLI/help tests for scope flags and no-ID resume scope;
- command tests with two projects: `/session list`, `--all`, prune scope,
  bare `/resume`, explicit `/resume <id>`;
- TUI render tests for the start-screen label, empty state, import notice, and
  project path in all-project rows;
- session browser scope toggle test, including keybinding registration;
- `/clear` and `/new` clear the import notice and do not commit its watermark.

### Phase 4 — Verification and cleanup

1. Search for direct writers to the two stores and the SQLite index. Every
   public path must go through `session_store`; low-level helpers stay private
   or test-only.
2. Confirm `/search` still returns sessions after store save, rename, and
   delete, and that list/resume never read SQLite.
3. Run the required checks from `src-rust/`:
   `cargo fmt --all`, `cargo check --workspace`,
   `cargo clippy --workspace --all-targets -- -D warnings`, and
   `cargo check -p clawde-tui --tests`. Run only the focused tests above.
4. Manual TUI check in tmux per `AGENTS.md`:
   - create a session in project A, quit;
   - start in project B and `/resume <id>`: warning names A, context is A's,
     the transcript stays in A's bucket;
   - `--continue` in B selects only B sessions; `--all-projects --continue`
     can select the newest overall;
   - browser scope toggle, rename + F5, fork visibility, title in
     `/session list`;
   - missing saved directory warning;
   - pending external import notice appears before the first prompt and no
     messages show before send.
5. Update this plan's status and the open-item record after each phase lands.

## Order and risk

Do Phase 1 first. Phase 2 and 3 depend on one load/save/list path. Migration
must write and flush the transcript before it removes messages from a record.
If a write fails, leave the legacy record intact. No destructive cleanup of
old data in the same step as the first write.
