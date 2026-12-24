# Popup Design Reference

Working reference for Clawde TUI popups. It records the inconsistencies found in
the December 2026 popup audit, the feature gaps that remain, and the single
popup visual model proposed for future work.

The companion HTML mockup lives at `docs/popup-model/index.html`. It has two
axes: a style selector and a state selector. The target model tab shows idle,
focused input, validation error, destructive confirm, busy, empty, overflow,
and success. The other three tabs show the existing visual families from real
source examples, so differences are visible side by side.

## HTML mockup style coverage

| Tab | Family | Existing renderers shown |
|---|---|---|
| Target model | Proposed unified model, green accent by default with wired `/color`-style accent options | All eight target states |
| A · Bordered Block | Full `Block::borders(ALL)` boxes with literal colors | `file_injection_dialog.rs` warning (no backdrop dim) and `credential_import_dialog.rs` error (dim backdrop, plain border) |
| B · Borderless dark panel | `CLAWDE_*` constants and literal Rgb values | `vault_dialog.rs` form, `key_input_dialog.rs` masked input, `dialog_select.rs` list with green highlight bar |
| C · Themed modal frame | `begin_modal_frame` plus `current_palette()` | `theme_screen.rs` picker, pending delete confirmation, `overlays.rs` help overlay |

Deep links select a style and state: `#target/0`, `#a/0`, `#b/1`, `#c/2`.
The target model uses Clawde green (`CLAWDE_ACCENT`, `#39d353`) as its default
accent. The mockup's Accent row mirrors the `/color` options (named colors plus
`#RGB`/`#RRGGBB`) and stays wired to the preview; the target model uses the same
accent everywhere, and Style C follows it as the theme palette accent. In the
real TUI the default theme accent is now the same green, and the active theme's
`palette.accent` controls popup accents (change it with `/theme`). `/color`
still changes only the prompt bar in the CLI. The page serves from
`docs/popup-model/`; it has no external assets.

## High-priority bug fixes (December 2026)

These bugs from the audit are fixed in the same pass. They are recorded here so
later popup work does not reintroduce them.

- File injection dialog: options are rendered and highlighted; Enter confirms
  the highlighted option instead of hardcoding Allow. Abort restores the
  stashed prompt text.
- Vault dialog: `focus_prev_field` added; Tab/Down move forward and
  BackTab/Up move backward.
- Permission dialog: the dead TUI copy in `App::handle_permission_key` delegates
  to `dialogs::handle_permission_key_with_kitty`; key behavior no longer
  diverges from the live CLI handler.
- Credential import: treated as a real modal (`any_modal_open`,
  `close_secondary_views`, mouse dialog list, popup rect), rendered even when
  `/keys` is closed, has cursor editing, and accepts Ctrl/Cmd+V.
- Paste routing: bracketed paste goes through `App::paste_into_open_modal`;
  other open modals swallow the paste instead of leaking it into the prompt.
  Ctrl/Cmd+V is handled in ask-user, elicitation, custom-provider, Ollama edit,
  session browser, session branching, keys, and credential import dialogs.
- Ask-user dialog: question height estimate uses the same inner width as the
  render, a dark overlay is drawn, selection wraps correctly between options
  and the custom row, and arrow/Tab navigation works from the custom row.
- Invalid-config dialog: scroll bounds use the measured maximum and can reach
  it.
- Spec-review dialog: scroll bounds use the content height recorded by the
  renderer instead of a hardcoded 16 rows.
- Theme picker: Esc cancels a pending delete confirmation without closing the
  picker.
- Routing dialog: character actions normalize kitty shift input, so Shift+R
  resets all tasks on both legacy and kitty terminals.
- Keybindings overlay: the 8-frame slide-in requests fast repaint only while
  the animation runs.
- Modal lists: mouse dialog detection, popup hit rectangles, and secondary-view
  closing cover the missing popups. The bypass-permissions gate and the memory
  banner stay intentionally non-dismissible/non-modal.
- Duplicate global-search key branch removed. Onboarding Esc now persists the
  completed flag so onboarding does not return on every launch.
- Startup dialogs: the invalid-settings/auth-store error now renders alone;
  onboarding waits until the error popup is dismissed. In the TUI, core logs
  are muted because the dialog already shows the error and stderr warnings
  overwrote the alternate screen. Headless runs keep core logs.
- Dead-code guard: `KeyRing::mark_healthy` is marked as intentionally retained
  for full cooldown resets (health probes use `mark_credential_healthy`), which
  clears the CI guard failure left by the provider refactor.

## Design inconsistencies

Use this section when touching a popup. Each item is a candidate for the shared
model, not a rule to preserve.

### 1. Three visual families

| Family | Shape | Examples |
|---|---|---|
| A. Bordered `Block` | `Borders::ALL`, `Clear`, literal colors, often no dark overlay | `file_injection_dialog`, `credential_import_dialog`, `invalid_config_dialog`, `bypass_permissions_dialog`, `onboarding_dialog`, `ask_user_dialog` (overlay added, border still custom) |
| B. Borderless dark panel | Hardcoded `CLAWDE_PANEL_BG` constants or literal `Color::Rgb`, custom title row, usually `render_dark_overlay` | `vault_dialog`, `key_input_dialog`, `custom_provider_dialog`, `device_auth_dialog`, `ollama_config_dialog`, `dialog_select`, `routing_dialog`, `spec_review`, `session_browser`, `session_branching`, `models_menu`, `compare_dialog`, `free_model_popup`, `stats_dialog`, `mcp_view` |
| C. Themed modal frame | `begin_modal_frame` / `begin_modal_buf` plus `current_palette()` | `mode_panel`, `import_config_dialog`, `theme_screen`, `theme_creator`, `paste_viewer`, overlays in `overlays.rs` |

The same interaction can look different depending on which family the popup
came from.

### 2. Palette source

- Theme-aware popups resolve colors through `theme_colors::current_palette()`.
- `overlays.rs` exposes fixed `CLAWDE_ACCENT`, `CLAWDE_PANEL_BG`,
  `CLAWDE_TEXT`, `CLAWDE_MUTED`, `CLAWDE_OVERLAY_BG` constants.
- Many older popups use literal `Color::Rgb(...)` values defined in the module.
- A theme change therefore does not recolor every popup, and two adjacent
  dialogs can use different greys and accents.

### 3. Backdrop and layering

- Some popups call `render_dark_overlay` (or `begin_modal_frame`), some only
  `Clear` the panel, and some paint a full-screen surface.
- `render.rs` is a hand-ordered z-stack. Dialogs are drawn in groups (some
  chat-area overlays, then full-screen overlays, then dialogs, then error modal
  early-return), so relative order between unrelated dialogs is accidental.
- `credential_import_dialog` was once rendered only inside the `/keys` block;
  it is now independent. Keep new popups out of another popup's render block.
- Mouse click-outside uses `get_active_popup_rect`; popups without a
  `last_rect` field fall back to the input-area heuristic.

### 4. Frame, title, and footer conventions

- Titles are sometimes a `Block` title with spaces (`" ⚠  File Injection
  Warning "`), sometimes a custom row with accent color, sometimes
  `render_modal_title_frame`.
- Some titles include the shortcut on the right in the title row (`"esc "`),
  some repeat it in the footer, and some only put it in the footer.
- Footer hints vary: lowercase `enter`, uppercase `Enter`, `·` versus `,`,
  words like `cancel` versus `close`, and hints that name keys not present in
  the active keybinding preset.
- Icons (`⚠`, `▸`, `❯`, `▶`) and bullet styles are not standardized.

### 5. Key handling and keybindings

- `crates/core/src/keybindings.rs` defines contexts for many popups, but
  adoption is uneven. `KeysDialog`, `ModelsMenu`, `ModelPicker`,
  `SessionBrowser`, `Keybindings`, `Tasks`, `Plugin`, `Attachments`, and
  `PasteViewer` resolve through contexts; most older dialogs hardcode keys.
- `ThemePicker`, `Help`, and `HistorySearch` contexts exist in core bindings,
  but the current popup handlers do not always resolve through them.
- Characters are normalized through `App::shift_normalize` in some handlers and
  matched literally in others; kitty Shift handling has already caused at
  least one bug (routing dialog Shift+R).
- Vim mode is insert-first in most text dialogs, but some dialogs use `VimSearch`
  only for filters, and append-only text fields bypass cursor editing entirely.

### 6. Text-input behavior

- Cursor-capable fields now include vault, key input, custom provider, Ollama
  edit, elicitation, and credential import. Session-browser rename and
  session-branch create are still append-only (push/pop at the end).
- Caret rendering varies: block cursor, underscore, or a static `_` hint.
- Paste handling varies in what it accepts: single-line fields strip newlines,
  some old handlers insert every character, and clipboard read order differs
  (`read_primary_text` first in some dialogs, clipboard only in others).
- Placeholder and masking conventions differ (`••••`, `_`, `enter password
  (blank if none)`).

### 7. Scrolling and overflow

- Each dialog implements its own scroll state and clamp. The invalid-config and
  spec-review clamp bugs are fixed, but clamping still lives in each renderer.
- `KeybindingsOverlayState::scroll_down`/`page_down` still use a `max - 1`
  convention and depend on callers passing the right bound.
- Overflow affordances are inconsistent: some dialogs render "more above/below"
  indicators, some rely on clipping, and only a few implement mouse wheel
  scrolling.

### 8. Validation, errors, and notices

- Validation errors appear inline in the popup, in `App::status_message`, in
  the footer, or as a toast, depending on the dialog.
- Success messages sometimes close the popup and push a toast, sometimes stay
  inline (credential import keeps errors in the popup; device auth waits for
  any key after success).
- Confirmation patterns vary: some dialogs use a boolean `confirm_delete`, some
  use a modal sub-mode, and some use a dedicated Option state.

### 9. Sizing and geometry

- Fixed widths range from 56 to 100 columns and heights from 9 to 32 rows.
- `centered_rect` is shared, but several dialogs compute their own centering and
  vertical offsets (file injection subtracts 3 rows; others do not).
- Some dialogs cap against `area.width - 2`, others `- 4`; minimum-size
  behavior is not declared. Small terminals can clip hints or actions.

### 10. Mouse support

- `dialog_select` supports item click; session browser supports hover/click;
  paste viewer and help support wheel scroll. Most popups only absorb clicks.
- `get_active_popup_rect` coverage is still partial for overlays without
  `last_rect`; clicks on those fall back to the input-area heuristic.
- Context menu mouse handling sits outside the `any_dialog` block by design;
  do not add `context_menu_state` there or its clicks stop working.

### 11. Animation and repaint policy

- Only animated surfaces should request `needs_fast_repaint()`; the policy lives
  in `App::needs_fast_repaint`. Adding `any_modal_open()` there regresses idle
  CPU (onboarding already proved this).
- The keybindings slide-in is the only frame-based popup animation considered
  today. The ask-user / permission / elicitation / MCP approval spinners stay in
  the fast list.

## Feature gaps (not fixed in this pass)

1. **Shared popup registry and widget kit.** `any_modal_open`,
   `close_secondary_views`, mouse `any_dialog`, `get_active_popup_rect`, and
   render z-order are separate hand-maintained lists. A single descriptor list
   (visibility predicate, close policy, layer, fast-repaint flag, key context,
   size token) would remove the drift that caused several audit bugs. Similarly,
   a shared `PopupFrame` and `TextField` widget would replace the three visual
   families and per-dialog input loops.
2. **Complete configurable keybinding coverage.** Popup navigation should
   resolve through `KeyContext` everywhere, and footer hints should be generated
   from the active bindings rather than hardcoded strings.
3. **Unified text-input contract.** Cursor movement, selection/clipboard,
   paste newline policy, masking, and placeholder behavior should be identical
   in every popup field, including session rename and branch creation.
4. **Mouse interaction inside popups.** Hover/click selection for list and
   button rows, click-to-focus fields, and wheel scrolling for every scrollable
   popup; keep click-outside dismissal consistent with the popup's close policy.
5. **Theme-aware rendering everywhere.** Migrate the `CLAWDE_*` constants and
   literal `Color::Rgb` palettes to `ColorPalette` tokens so every theme applies
   to every popup.
6. **Responsive sizing and minimum-size fallback.** Shared width tokens and a
   declared compact layout for narrow terminals, with scrollable bodies when
   content exceeds the viewport instead of clipping actions.
7. **Consistent busy, disabled, and error states.** A standard inline error
   slot, disabled action styling, busy spinner with cancel, and success row.
8. **Per-popup help and discoverability.** `?` / help overlay support from
   inside popups, plus a consistent footer hint grammar generated from the same
   key definitions that handle the keys.
9. **History-search and rewind paste/search polish.** Bracketed paste is
   currently swallowed in history-search overlays; decide whether paste should
   append to the query or stay inert.
10. **Non-modal banner policy.** The memory update banner auto-expires and is
    intentionally excluded from `any_modal_open`; document any new banner with
    the same rule so it does not block paste or suppress toasts.

## Proposed unified popup model

The target is one borderless panel language that matches the current
`vault_dialog` / `begin_modal_frame` direction and adaptable to every popup.

### Refactor status (December 2026, started)

The style C / themed modal family now uses the unified frame kit in
`crates/tui/src/overlays.rs`:

- `begin_modal_frame` and `begin_modal_buf` draw the accent rule along the top
  edge of the panel and fill the panel with `current_palette().panel_bg`.
- `render_popup_header` / `render_popup_header_buf` draw the accent-bold title
  with a dim right meta hint; `PopupTone::Danger` switches the title to
  `palette.error`.
- `render_popup_footer` / `render_popup_footer_buf` render hints in one
  grammar: bold key, dim label, ` · ` separators (`enter save · esc cancel`).
- `render_popup_message` / `render_popup_message_buf` provide the one-line
  message slot with `Error`, `Success`, `Warning`, and `Helper` kinds.
- Width tokens: `POPUP_WIDTH_COMPACT` (56), `POPUP_WIDTH_STANDARD` (72),
  `POPUP_WIDTH_WIDE` (92).
- `ColorPalette::selected_bg` is the neutral selected-row background; the theme
  editor exposes it as slot 9, and the migrated list/option pickers use it with
  `text_light` instead of the accent fill.
- `ColorPalette::default_theme().accent` is Clawde green (`#39d353`); other
  themes keep their own accent and every migrated popup follows it.

Migrated in this first pass: `export_dialog`, `import_config_dialog`,
`theme_screen`, `mode_panel`, `theme_creator`, `context_viz`, `paste_viewer`,
the help overlay, and the keybindings overlay (frame, header, footer, palette).
The buf-rendered style C popups `hooks_config_menu`, `agents_view`,
`diff_viewer`, and `stats_dialog` now use palette tokens and the shared footer.
Theme screen and theme creator show notices in a message row above the footer
instead of replacing it; long list descriptions truncate with `…`; the help
overlay uses `POPUP_WIDTH_WIDE`. `/theme create` now reaches the TUI creator
(the CLI arg gate had skipped it).

Still open: migrate style A and style B popups to the kit; generate footer
hints from the active keybindings; add the shared text-input contract, popup
registry, and popup mouse interaction from the feature gaps below.

### Anatomy

1. **Scrim** — full-screen dim (`CLAWDE_OVERLAY_BG` / palette), so the
   transcript stays visible but recedes.
2. **Panel** — centered, borderless, `panel_bg`, with a thin accent rule at the
   top. Width tokens: compact 56, standard 72, wide 92 columns; capped to the
   terminal with a 2-column margin.
3. **Header** — accent-bold title on the left; short status/context on the
   right (`esc`, `busy`, step counter). No shortcut duplication in the footer
   unless it adds information. Accent defaults to Clawde green
   (`CLAWDE_ACCENT`); the `/color` setting and theme accent can change it.
4. **Body** — fields, option rows, lists, or content. Focus is shown by an
   accent `▸`, a selected background, and a block cursor in text fields.
5. **Message slot** — one line for validation error, success, or helper text.
   Errors are red and stay in the panel; they never replace the footer.
6. **Footer** — key hints in a single grammar: `key` in muted bold, `label` in
   dim, separated by `·` (`enter save · esc cancel`).

### Interaction contract

- All popups intercept keys while open; text never leaks to the prompt behind a
  modal.
- Bracketed paste routes through `paste_into_open_modal`; Ctrl/Cmd+V works in
  every text field. Single-line fields strip line breaks; multiline fields keep
  them.
- Every text field supports the same edit keys: Left/Right/Home/End, Backspace,
  Delete, paste. No append-only fields.
- Esc cancels the innermost state first (insert mode, pending delete, busy
  operation) and closes only on the final press.
- Destructive actions use the same two-button confirm row with Cancel selected
  by default; Esc cancels the confirmation without closing the parent popup.
- Busy state disables body/actions, shows a spinner, and keeps Esc as cancel.
- Scrollable bodies show up/down indicators and clamp to the measured maximum.
- Scroll and list selection clamp/wrap consistently; mouse wheel works where
  the popup has a scrollable body.
- Footer hints and key handling derive from the same keybinding context.
- Only spinners and the keybindings slide-in request fast repaint.

### State matrix (implemented in the HTML mockup)

| State | Body | Message slot | Footer |
|---|---|---|---|
| Idle | Fields with first field focused | Helper text | Primary and cancel keys |
| Focused input | Active field with block cursor | Helper/placeholder | Paste/next/save keys |
| Validation error | Invalid field shown in error color, focus retained | Red error line | Retry/back keys |
| Destructive confirm | Warning plus `[ Cancel ] [ Delete ]`, Cancel selected | None | Choose/confirm/cancel |
| Busy | Disabled fields/actions, spinner | `Validating…` | Esc cancel |
| Empty | Centered empty notice | Hint to retry or change filter | Retry/close |
| Overflow | Scrollable list with `↓ N more` | Position hint | Scroll/select/close |
| Success | Result summary, single `[ Done ]` | Green success line | Enter close |

## Popup inventory and migration target

| Popup | Current family | Input | Target notes |
|---|---|---|---|
| Permission | custom heavy modal | key/digit/arrow | Keep risk-specific body; adopt shared frame/header/footer |
| Ask user | A (custom border) | options + free text | Move to shared frame; keep fixed-height guards |
| Elicitation | B | schema fields | Shared form fields and validation slot |
| MCP approval | B | option keys | Shared frame and confirm buttons |
| File injection | A | selectable options | Shared confirm row and paragraph body |
| Credential import | A | single-line path | Shared frame/text field; keep inline error |
| Vault | B | url/password/checkbox | Reference implementation for the shared model |
| Key input / Custom provider / Ollama | B | form fields | Shared form field widget |
| `/keys` | B | list + inline edit | Shared list + field, independent import popup |
| Models menu / Model picker / Dialog select | B | list/filter | Shared list frame and filter line |
| Routing / Spec review / Compare | B | list/long content | Shared scroll body and action row |
| Session browser / branching | B | filter + sub-modes | Shared text field (replace append-only inputs) |
| Theme screen / creator / Mode panel | C | grid/list | Keep palette-aware frame; align header/footer grammar |
| Keybindings / Help / History search / Global search | C | filter/long content | Shared frame; generate hints from bindings |
| Onboarding / Bypass / Invalid config / Desktop upsell | A | gate/notice | Shared frame; keep explicit close policies |
| Overlays (tasks, plugin, attachments, rewinds) | mixed | list/nav | Shared layer/registry metadata |
| Memory update banner | banner | none | Stay non-modal; document close policy |

## Source map

- Modal predicates and lists: `src-rust/crates/tui/src/app.rs`
  (`any_modal_open`, `close_secondary_views`, `handle_key_event`,
  `paste_into_open_modal`, `get_active_popup_rect`, `needs_fast_repaint`).
- Render order: `src-rust/crates/tui/src/render.rs`.
- Shared frame helpers: `src-rust/crates/tui/src/overlays.rs`
  (`begin_modal_frame`/`begin_modal_buf`, `render_popup_header`/`_buf`,
  `render_popup_footer`/`_buf`, `render_popup_message`/`_buf`).
- Palette: `src-rust/crates/tui/src/theme_colors.rs`.
- CLI paste and permission loop: `src-rust/crates/cli/src/main.rs`.
- HTML prototype: `docs/popup-model/index.html`.
