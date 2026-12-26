// clawde-tui: Terminal UI using ratatui + crossterm for Clawde.
//
// This crate provides the interactive terminal interface including:
// - Message display with syntax highlighting
// - Input prompt with history
// - Streaming response rendering
// - Tool execution progress display
// - Permission dialogs
// - Cost/token tracking display
// - Notification banners
// - Help, history-search, message-selector, and rewind overlays
// - Bridge connection status badge
// - Plugin hint banners

// too_many_arguments: a handful of render/context helpers take many parameters
// (layout rects, styles, state slices); grouping them is a larger refactor out
// of scope for this cleanup.
#![allow(clippy::too_many_arguments)]

/// Crate-wide serialization lock for tests that mutate process-global state
/// (CLAWDE_HOME, other env vars). AGENTS.md requires every such test to
/// serialize on a crate-level lock; the `static` lives at the crate root so
/// submodule tests (app, stats_dialog, settings_screen, render) share ONE
/// mutex instead of each declaring an independent `HOME_LOCK` that could
/// race under the parallel test runner.
#[cfg(test)]
pub(crate) static TEST_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Directory the app reads and writes `keybindings.json` from.
///
/// Production uses the real config dir. A test build resolves to a scratch
/// directory instead, because `App::new` loads the keybindings and
/// `UserKeybindings::load` writes the file back whenever the schema version
/// rises. Without this, a plain `cargo test` run migrates — and rewrites — the
/// developer's real `~/.clawde/keybindings.json` as soon as the defaults change.
/// It also keeps tests hermetic: a locally customized keymap must not change
/// what a test observes. Keyed by process id so a stale file from an earlier run
/// can never influence a later one. Creation goes through
/// `Settings::test_scratch_dir`, which also reaps scratch directories left by
/// pids that are no longer alive — otherwise every `cargo test` run would leak
/// one of these directories forever.
pub(crate) fn keybindings_dir() -> std::path::PathBuf {
    #[cfg(test)]
    {
        clawde_core::config::Settings::test_scratch_dir("clawde-tui-test-keybindings")
    }
    #[cfg(not(test))]
    {
        clawde_core::config::Settings::config_dir()
    }
}

use crossterm::event::{
    DisableFocusChange, DisableMouseCapture, EnableFocusChange, EnableMouseCapture,
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
// EnableBracketedPaste is enabled on macOS and Linux only. On Windows, it causes
// Windows Terminal to wrap Ctrl+V content in VT escape sequences that crossterm's
// Windows Console API backend doesn't decode as `Event::Paste` — the bytes land as
// raw key events, turning every `\n` into a prompt submit. Unix terminals (macOS/Linux)
// handle bracketed paste correctly, allowing multi-line pastes to preserve newlines.
#[cfg(not(target_os = "windows"))]
use crossterm::event::{DisableBracketedPaste, EnableBracketedPaste};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use std::io::{self, Stdout};
use std::sync::atomic::{AtomicBool, Ordering};

/// Whether the active terminal speaks the kitty keyboard protocol (progressive
/// keyboard enhancement). Detected once during [`setup_terminal`]. Defaults to
/// `false` so that, until proven otherwise, we treat printable key presses as
/// already-final characters (the behaviour of conhost / CMD / legacy PowerShell
/// and most default terminals) instead of re-applying a US-QWERTY shift map —
/// see `App::shift_normalize` and issue #183.
static KEYBOARD_ENHANCEMENT_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Returns whether the terminal's kitty keyboard protocol is active, as detected
/// during [`setup_terminal`]. The run loop copies this onto the `App` so input
/// normalization can be gated on it.
pub fn keyboard_enhancement_active() -> bool {
    KEYBOARD_ENHANCEMENT_ACTIVE.load(Ordering::Relaxed)
}

/// Whether app-level mouse capture was enabled during [`setup_terminal`].
/// Mirrors [`KEYBOARD_ENHANCEMENT_ACTIVE`]: set once at setup from the user's
/// `mouseCapture` config so the panic hook and restore path know whether to
/// emit `DisableMouseCapture` (issue #104). Defaults to `true` so a restore
/// that runs before setup keeps the historical always-disable behaviour.
static MOUSE_CAPTURE_ACTIVE: AtomicBool = AtomicBool::new(true);

// ---------------------------------------------------------------------------
// Sub-modules
// ---------------------------------------------------------------------------

/// Agent definitions list and coordinator progress view.
pub mod agents_view;
/// Application state and main event loop.
pub mod app;
/// Model-initiated question dialog (AskUserQuestion tool).
pub mod ask_user_dialog;
/// Bridge connection state and status badge.
pub mod bridge_state;
/// Startup confirmation dialog for --dangerously-skip-permissions mode.
pub mod bypass_permissions_dialog;
pub mod cat_chat;
pub mod compare_dialog;
/// Context window and rate-limit visualization overlay (/context).
pub mod context_viz;
/// `/keys` popup — j/k-navigable key manager with CRUD.
pub mod credential_import_dialog;
/// Modal dialog for entering custom provider URL + API key.
pub mod custom_provider_dialog;
/// Desktop app upsell startup dialog (shown at startup on macOS/Windows x64).
pub mod desktop_upsell_startup;
/// Device code / browser-based auth overlay (GitHub Copilot, Anthropic OAuth).
pub mod device_auth_dialog;
/// Reusable fuzzy-search selection dialog widget.
pub mod dialog_select;
/// Permission dialogs and confirmation dialogs.
pub mod dialogs;
/// Diff viewer dialog (two-pane: file list + unified diff detail).
pub mod diff_viewer;
pub mod editors;
/// Effort-level picker dialog (/effort).
pub mod effort_picker;
/// MCP elicitation dialog (form-based user input requested by MCP servers).
pub mod elicitation_dialog;
/// Export format picker dialog (/export).
pub mod export_dialog;
/// Session quality feedback survey overlay.
pub mod feedback_survey;
/// Figure/icon constants matching src/constants/figures.ts
pub mod figures;
/// File injection utilities for parsing @file references.
pub mod file_injection;
/// File injection warning dialog (shown when oversized files detected).
pub mod file_injection_dialog;
/// Setup dialog for the composite "Free" provider (Zen → OpenRouter).
pub mod free_model_popup;
pub mod gateway_dialog;
/// Read-only hooks configuration browser.
pub mod hooks_config_menu;
/// Clipboard image paste and Ctrl+V text paste.
pub mod image_paste;
/// Import-config preview and confirmation dialog.
pub mod import_config_dialog;
/// Input helpers: slash command parsing.
pub mod input;
/// Shared wrapped-input layout used by the typed-input dialogs.
pub mod input_layout;
/// Startup dialog for malformed settings.json or AGENTS.md.
pub mod invalid_config_dialog;
/// Scrollable Katban controls menu (Alt+G: guest links, unblock IPs, status).
pub mod katban_controls;
/// Key-pool editor state machine and `/keys` renderer (callers own
/// persistence).
pub mod key_editor;
/// Masked text input overlay for entering API keys.
pub mod key_input_dialog;
pub mod keys_dialog;
/// Inline image rendering via the Kitty graphics protocol (with text fallback).
pub mod kitty_image;
/// MCP server management UI.
pub mod mcp_view;
/// Memory file selector overlay (AGENTS.md browser).
pub mod memory_file_selector;
/// Memory update notification banner (shown after Clawde updates a AGENTS.md file).
pub mod memory_update_notification;
/// Message copy utilities for different formatting options (markdown, plaintext, code, JSON).
pub mod message_copy;
/// Message type renderers (assistant, user, tool use, etc.).
pub mod messages;
/// Mode-preset quick-pick overlay (/mode).
pub mod mode_panel;
/// Model picker overlay (/model command).
pub mod model_picker;
/// Configurable provider/model menu (/models command).
pub mod models_menu;
pub mod network_search_panel;
/// Notification / banner system.
pub mod notifications;
/// Modal dialog for configuring Ollama connection (host URL + model picker).
pub mod ollama_config_dialog;
/// First-launch onboarding / welcome dialog.
pub mod onboarding_dialog;
/// Post-paint OSC 8 hyperlink emission — makes URLs Ctrl/Cmd-clickable.
pub mod osc8;
/// Overage credit upsell banner (shown when user exceeds free-tier limit).
pub mod overage_upsell;
/// Help overlay, history search, message selector, rewind flow.
pub mod overlays;
/// Read-only viewer for [Pasted text #N ...] placeholders.
pub mod paste_viewer;
/// Plugin hint/recommendation UI.
pub mod plugin_views;
/// Named animation preset store ($CLAWDE_HOME/rustail-presets/).
pub mod preset_store;
/// Complete prompt input with vim mode, history, typeahead, and paste handling.
pub mod prompt_input;
/// All ratatui rendering logic.
pub mod render;
/// Task-routing pinning dialog (/routing edit — audit spec §8.6).
pub mod routing_dialog;
/// Rustail mascot rendering.
pub mod rustail;
/// In-TUI pixel editor for the Rustail mascot animation (/rustail).
pub mod rustail_editor;
/// Session branching overlay (Ctrl+B) — create and switch between conversation branches.
pub mod session_branching;
/// Session browser overlay (/session, /resume, /rename, /export).
pub mod session_browser;
/// Full-screen tabbed settings interface.
pub mod settings_screen;
pub mod spec_review;
/// Stats dialog with token usage and cost charts.
pub mod stats_dialog;
/// Terminal tab-status reporting (OSC 21337 `tab.status`).
pub mod tab_status;
/// Task progress overlay (Ctrl+T) — shows task status with inline toggle.
pub mod tasks_overlay;
/// Color palette management for different themes and accessibility support.
pub mod theme_colors;
/// Interactive theme creator + CRUD manager (list + 256-color grid editor).
pub mod theme_creator;
/// Theme picker overlay.
pub mod theme_screen;
/// Turn-aware transcript grouping and metadata helpers.
pub mod transcript_turn;
/// Modal dialog for pulling a remote credential vault (`/password`).
pub mod vault_dialog;
/// Vim-modal popup search convention (i to type, esc to exit insert).
pub mod vim_search;
/// Virtual scrollable list for efficient message rendering.
pub mod virtual_list;
/// Voice mode availability notice (shown when voice is available but not enabled).
pub mod voice_mode_notice;

// ---------------------------------------------------------------------------
// Public re-exports
// ---------------------------------------------------------------------------

pub use agents_view::{
    load_agent_definitions, render_agents_menu, render_coordinator_status, AgentDefinition,
    AgentInfo, AgentStatus, AgentsMenuState,
};
pub use app::{try_copy_to_clipboard, App};
pub use bypass_permissions_dialog::{
    render_bypass_permissions_dialog, BypassPermissionsDialogState,
};
pub use cat_chat::{build_cat_chat_items, render_cat_chat, CatChatItem, CatChatState};
pub use custom_provider_dialog::{
    render_custom_provider_dialog, CustomProviderDialogState, CustomProviderField,
};
pub use desktop_upsell_startup::{
    render_desktop_upsell_startup, DesktopUpsellSelection, DesktopUpsellStartupState,
};
pub use device_auth_dialog::{
    render_device_auth_dialog, DeviceAuthDialogState, DeviceAuthEvent, DeviceAuthStatus,
};
pub use dialog_select::{render_dialog_select, DialogSelectState, SelectItem};
pub use diff_viewer::{
    load_git_diff, parse_unified_diff, render_diff_dialog, DiffPane, DiffType, DiffViewerState,
};
pub use elicitation_dialog::{
    render_elicitation_dialog, ElicitationDialogState, ElicitationField, ElicitationFieldKind,
    ElicitationResult,
};
pub use feedback_survey::{FeedbackResponse, FeedbackSurveyStage, FeedbackSurveyState};
pub use file_injection::{build_file_blocks, parse_at_refs, AtFileIssue, AtFileRef};
pub use file_injection_dialog::{
    render_file_injection_dialog, FileInjectionDialogState, FileInjectionOutcome,
};
pub use hooks_config_menu::{HookEntry, HooksConfigMenuState};
pub use import_config_dialog::{render_import_config_dialog, ImportConfigDialogState};
pub use input::{is_slash_command, parse_slash_command};
pub use invalid_config_dialog::{
    render_invalid_config_dialog, InvalidConfigDialogState, InvalidConfigKind,
};
pub use katban_controls::{
    build_control_items, render_katban_controls, KatbanControlItem, KatbanControlsState,
};
pub use key_input_dialog::{render_key_input_dialog, KeyInputDialogState};
pub use keys_dialog::{render_keys_dialog, KeysDialogState};
pub use mcp_view::{render_mcp_view, McpServerView, McpToolView, McpViewState, McpViewStatus};
pub use memory_file_selector::{MemoryFile, MemoryFileSelectorState, MemoryFileType};
pub use memory_update_notification::{
    get_relative_memory_path, render_memory_update_notification, MemoryUpdateNotificationState,
};
pub use model_picker::{
    model_supports_effort, render_model_picker, EffortLevel, FreeTask, ModelEntry, ModelPickerState,
};
pub use models_menu::{render_models_menu, ModelsMenuState, ModelsRow};
pub use notifications::NotificationKind;
pub use ollama_config_dialog::{
    render_ollama_config_dialog, OllamaConfigDialogState, OllamaConfigField, OllamaConfigPhase,
    OllamaModel, OllamaModelExt,
};
pub use onboarding_dialog::{render_onboarding_dialog, OnboardingDialogState};
pub use overage_upsell::{render_overage_upsell, OverageCreditUpsellState};
pub use prompt_input::{
    compute_typeahead, handle_paste, render_prompt_input, InputMode, PromptInputState, VimFindKind,
    VimMode, VimOperator, VimPendingState,
};
pub use session_branching::{
    render_session_branching, BranchBrowserMode, BranchInfo, SessionBranchingState,
};
pub use session_browser::{
    render_session_browser, SessionBrowserMode, SessionBrowserState, SessionEntry,
};
pub use stats_dialog::{load_stats, render_stats_dialog, StatsDialogState, StatsTab};
pub use tab_status::{
    emit_zellij_action, set_tab_status, zellij_action_sequence, TabStatus, ZellijAction,
};
pub use voice_mode_notice::{render_voice_mode_notice, VoiceModeNoticeState};

// ---------------------------------------------------------------------------
// Terminal initialization / teardown helpers (public API)
// ---------------------------------------------------------------------------

/// Restore terminal capabilities (alternate screen, mouse capture, bracketed paste, keyboard enhancement).
/// Used by both restore_terminal and the panic hook.
fn restore_terminal_cleanup() -> io::Result<()> {
    #[cfg(not(target_os = "windows"))]
    if MOUSE_CAPTURE_ACTIVE.load(Ordering::Relaxed) {
        execute!(io::stdout(), DisableMouseCapture)?;
    }
    #[cfg(not(target_os = "windows"))]
    execute!(
        io::stdout(),
        LeaveAlternateScreen,
        DisableBracketedPaste,
        DisableFocusChange,
        PopKeyboardEnhancementFlags,
    )?;

    // On Windows, KeyboardEnhancementFlags may not have been pushed
    // (conhost / older terminals reject the escape).  Pop is harmless
    // whether it succeeded or not — ignore errors on restore.
    #[cfg(target_os = "windows")]
    {
        // Pop may fail on legacy Windows conhost where the push was a no-op;
        // do it best-effort so cleanup never errors out the process.
        let _ = execute!(io::stdout(), PopKeyboardEnhancementFlags);
        let _ = execute!(io::stdout(), DisableFocusChange);
        if MOUSE_CAPTURE_ACTIVE.load(Ordering::Relaxed) {
            let _ = execute!(io::stdout(), DisableMouseCapture);
        }
        execute!(io::stdout(), LeaveAlternateScreen)?;
    }

    Ok(())
}

/// Set up the terminal for TUI mode (raw mode + alternate screen + mouse capture).
///
/// Also installs a panic hook that restores the terminal before printing the
/// panic message.  Without this, any panic in rendering code leaves the
/// terminal in raw mode with mouse capture enabled — the user sees garbage
/// input until they run `reset`.
pub fn setup_terminal(mouse_capture: bool) -> io::Result<Terminal<CrosstermBackend<Stdout>>> {
    // Chain on top of any existing hook (e.g. from a previous call or test harness).
    // Only restore the terminal when the panic originates on the main thread.
    // Tokio worker threads also trigger this process-wide hook (Tokio catches
    // the panic internally but the hook still fires), so without this guard any
    // panicking background task would destroy the live TUI display while the
    // main render loop is still running.
    // Record whether mouse capture is on so the panic hook / restore path
    // know whether to emit DisableMouseCapture (issue #104).
    MOUSE_CAPTURE_ACTIVE.store(mouse_capture, Ordering::Relaxed);
    let main_thread_id = std::thread::current().id();
    let original_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic_info| {
        if std::thread::current().id() == main_thread_id {
            // Best-effort restore — ignore errors, we're already unwinding.
            let _ = disable_raw_mode();
            let _ = restore_terminal_cleanup();
            let _ = execute!(io::stdout(), crossterm::cursor::Show);
        }
        original_hook(panic_info);
    }));

    enable_raw_mode()?;
    let mut stdout = io::stdout();

    #[cfg(not(target_os = "windows"))]
    execute!(
        stdout,
        EnterAlternateScreen,
        EnableBracketedPaste,
        EnableFocusChange,
        PushKeyboardEnhancementFlags(
            KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                | KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES,
        ),
    )?;
    // Mouse capture is opt-out (issue #104): when on, the app handles scroll /
    // right-click menu / drag-select but the terminal can no longer do native
    // text selection. Skip it when the user set mouseCapture: false.
    #[cfg(not(target_os = "windows"))]
    if mouse_capture {
        execute!(stdout, EnableMouseCapture)?;
    }

    // On Windows, keyboard enhancement is best-effort: conhost and older
    // terminal builds do not support the kitty keyboard protocol.
    // crossterm 0.29 improved detection but may still reject in some
    // configurations.  Warn the user when it fails, then continue.
    #[cfg(target_os = "windows")]
    {
        execute!(stdout, EnterAlternateScreen, EnableFocusChange)?;
        if mouse_capture {
            execute!(stdout, EnableMouseCapture)?;
        }
        // Kitty keyboard protocol is unsupported on legacy Windows conhost;
        // best-effort — modern Windows Terminal accepts it, conhost returns
        // "Keyboard progressive enhancement not implemented for the legacy
        // Windows API" which we ignore so the TUI can still start.
        let _ = execute!(
            stdout,
            PushKeyboardEnhancementFlags(
                KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                    | KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES,
            ),
        );
    }

    // Detect whether the terminal actually speaks the kitty keyboard protocol.
    // This decides how we interpret printable key presses: kitty terminals report
    // the unshifted base key + a SHIFT modifier (so we apply the shift map), while
    // everything else (conhost / CMD / legacy PowerShell, default macOS Terminal,
    // older xterms) reports the final, layout-correct character (so we must not
    // re-shift it — issue #183). Failure to query is treated as "no kitty".
    let kitty_active = crossterm::terminal::supports_keyboard_enhancement().unwrap_or(false);
    KEYBOARD_ENHANCEMENT_ACTIVE.store(kitty_active, Ordering::Relaxed);

    set_terminal_title("\u{1F63C} Clawde");
    let backend = CrosstermBackend::new(stdout);
    let terminal = Terminal::new(backend)?;
    Ok(terminal)
}

/// Restore the terminal to its original state.
pub fn restore_terminal(terminal: &mut Terminal<CrosstermBackend<Stdout>>) -> io::Result<()> {
    disable_raw_mode()?;
    // Clear any terminal "busy" progress indicator (OSC 9;4) we may have set.
    set_terminal_progress(false);
    // Clear any agent "tab status" (OSC 21337) we may have set.
    set_tab_status(TabStatus::Idle, None);
    // Restore the original title by clearing it (terminals fall back to default).
    let _ = execute!(terminal.backend_mut(), crossterm::terminal::SetTitle(""),);
    restore_terminal_cleanup()?;
    terminal.show_cursor()?;
    Ok(())
}

/// Set the terminal window title via OSC escape sequence.
pub fn set_terminal_title(title: &str) {
    let _ = execute!(io::stdout(), crossterm::terminal::SetTitle(title));
}

/// Whether the current terminal is known to render the OSC 9;4 "progress"
/// sequence. Most terminals silently ignore an unknown OSC, but a bare
/// tmux/screen passthrough can leak it as visible text, so we require a real
/// tty and an allow-listed terminal (iTerm2, WezTerm, Ghostty, Windows
/// Terminal, ConEmu).
pub fn supports_progress_osc() -> bool {
    use std::io::IsTerminal;
    if !io::stdout().is_terminal() {
        return false;
    }
    // tmux/screen don't forward OSC 9;4 to the outer terminal by default.
    if std::env::var_os("TMUX").is_some() {
        return false;
    }
    if let Ok(term) = std::env::var("TERM") {
        if term.starts_with("screen") || term.starts_with("tmux") {
            return false;
        }
    }
    if std::env::var_os("WT_SESSION").is_some() || std::env::var_os("ConEmuPID").is_some() {
        return true;
    }
    matches!(
        std::env::var("TERM_PROGRAM").unwrap_or_default().as_str(),
        "iTerm.app" | "WezTerm" | "ghostty"
    )
}

/// Emit the OSC 9;4 progress sequence. `active = true` shows an indeterminate
/// "busy" indicator (e.g. iTerm2's progress bar, the Windows Terminal taskbar);
/// `false` clears it. No-op on terminals that don't support it.
///
/// Safe alongside the ratatui alternate screen: OSC 9;4 addresses terminal
/// chrome (title bar / taskbar), not the cell grid, so it doesn't disturb the
/// rendered frame.
pub fn set_terminal_progress(active: bool) {
    if !supports_progress_osc() {
        return;
    }
    use std::io::Write;
    // state 3 = indeterminate/busy, state 0 = clear; the progress value is
    // unused for the indeterminate state.
    let seq: &[u8] = if active {
        b"\x1b]9;4;3;0\x07"
    } else {
        b"\x1b]9;4;0;0\x07"
    };
    let mut out = io::stdout();
    let _ = out.write_all(seq);
    let _ = out.flush();
}

/// Emit a turn-completion attention signal: exactly one standalone BEL
/// (the classic tab-attention bell — lights the tab marker / rings in the
/// terminal Clawde runs in, which is the point), plus an OSC 9 desktop toast
/// on terminals that support it.
///
/// OSC 9 is the iTerm2/Windows Terminal/WezTerm/kitty desktop-toast escape:
/// `ESC ] 9 ; <message> BEL`. It addresses terminal chrome (notification
/// center), not the cell grid, so it is safe inside the alternate screen.
/// The BEL terminating the OSC sequence is consumed by the terminal's parser
/// and never rung; the standalone BEL that follows is the only audible
/// signal, so supporting and non-supporting terminals alike ring exactly
/// once. No-op when stdout is not a terminal (headless runs).
pub fn emit_desktop_notification(message: &str) {
    use std::io::IsTerminal as _;
    use std::io::Write;
    if !io::stdout().is_terminal() {
        return;
    }
    let payload = notification_payload(message, supports_progress_osc());
    let mut out = io::stdout();
    let _ = out.write_all(&payload);
    let _ = out.flush();
}

/// Build the byte sequence for a turn-completion notification.
/// Control characters are stripped (a raw newline or ESC inside the payload
/// would break the OSC envelope or inject terminal commands) and the message
/// is capped at 200 chars — notification toasts truncate anyway. Kept pure
/// (the `osc9_supported` flag is passed in rather than probed) so the wire
/// format is unit-testable without a tty or env-var races.
fn notification_payload(message: &str, osc9_supported: bool) -> Vec<u8> {
    let sanitized: String = message
        .chars()
        .filter(|c| !c.is_control())
        .take(200)
        .collect();
    let mut seq = Vec::new();
    if osc9_supported {
        seq.extend_from_slice(format!("\x1b]9;{}\x07", sanitized).as_bytes());
    }
    // Exactly one standalone BEL — the tab-attention bell. Terminals that
    // parsed the OSC 9 sequence above consumed its terminator BEL without
    // ringing; this is the only bell on the wire.
    seq.push(b'\x07');
    seq
}

/// Update the terminal title to reflect the current session context.
/// Format: "😼 | \<topic>" or just "😼 Clawde" when no topic is set.
pub fn update_terminal_title(topic: Option<&str>) {
    match topic {
        Some(t) if !t.is_empty() => set_terminal_title(&format!("\u{1F63C} | {}", t)),
        _ => set_terminal_title("\u{1F63C} Clawde"),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use app::{App, HistorySearch, ToolStatus, ToolUseBlock};

    #[test]
    fn test_no_unreferenced_pub_functions_in_workspace() {
        // Dead-code guard: rustc's `dead_code` lint never fires for `pub` items,
        // so a `pub fn` that nothing calls silently rots. The shared
        // implementation in `clawde_core::dead_code_guard` scans the workspace
        // and fails if any `pub fn` / `pub async fn` declared in this crate has
        // no reference anywhere except its own declaration.
        clawde_core::dead_code_guard::assert_no_dead_pub_functions(env!("CARGO_MANIFEST_DIR"));
    }
    use clawde_core::config::Config;
    use clawde_core::cost::CostTracker;
    use clawde_core::file_history::FileHistory;
    use clawde_core::types::{ContentBlock, Message, Role, ToolResultContent};
    use dialogs::PermissionRequest;
    use notifications::NotificationKind;
    use ratatui::{backend::TestBackend, buffer::Buffer, layout::Rect, Terminal};
    use std::path::PathBuf;
    use std::sync::Arc;
    use tempfile::tempdir;

    fn make_app() -> App {
        App::new(Config::default(), CostTracker::new())
    }

    // ---- desktop notification sequence -----------------------------------

    #[test]
    fn notification_payload_osc9_terminal_gets_toast_plus_single_bell() {
        let seq = super::notification_payload("Clawde: task complete", true);
        assert_eq!(seq, b"\x1b]9;Clawde: task complete\x07\x07".to_vec());
    }

    #[test]
    fn notification_payload_plain_terminal_gets_exactly_one_bell() {
        // tmux / unknown terminals: no OSC 9 attempt (tmux would just eat it
        // or pass garbage through) — only the tab-attention bell.
        let seq = super::notification_payload("Clawde: task complete", false);
        assert_eq!(seq, b"\x07".to_vec());
    }

    #[test]
    fn notification_payload_strips_control_chars() {
        // A raw newline or ESC inside the payload would break the OSC
        // envelope or inject terminal commands.
        let seq = super::notification_payload("line1\nline2\x1b]2;pwned", true);
        // The injected ESC is stripped ("\x1b]2;" collapses to "]2;"), so
        // the only escapes are the leading OSC 9 header + terminator BEL,
        // then the single standalone bell.
        assert_eq!(
            seq,
            b"\x1b]9;line1line2]2;pwned\x07\x07".to_vec(),
            "control chars must be stripped from the payload"
        );
    }

    #[test]
    fn notification_payload_caps_length() {
        let long = "x".repeat(500);
        let seq = super::notification_payload(&long, true);
        // OSC 9 head (4 bytes) + 200 payload + terminator BEL + standalone BEL.
        assert_eq!(seq.len(), 4 + 200 + 2);
    }

    // ---- input helpers ---------------------------------------------------

    #[test]
    fn test_is_slash_command() {
        assert!(input::is_slash_command("/help"));
        assert!(input::is_slash_command("/compact args"));
        assert!(!input::is_slash_command("//comment"));
        assert!(!input::is_slash_command("hello"));
        assert!(!input::is_slash_command(""));
    }

    #[test]
    fn test_parse_slash_command_no_args() {
        let (cmd, args) = input::parse_slash_command("/help");
        assert_eq!(cmd, "help");
        assert_eq!(args, "");
    }

    #[test]
    fn test_parse_slash_command_with_args() {
        let (cmd, args) = input::parse_slash_command("/compact  --force ");
        assert_eq!(cmd, "compact");
        assert_eq!(args, "--force");
    }

    #[test]
    fn test_parse_slash_command_non_slash() {
        let (cmd, args) = input::parse_slash_command("hello world");
        assert_eq!(cmd, "");
        assert_eq!(args, "");
    }

    // ---- App::take_input ------------------------------------------------

    #[test]
    fn test_prepare_memory_file_does_not_create_without_explicit_request() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("memory").join("AGENTS.md");

        assert!(!app::prepare_memory_file(&path, false).unwrap());
        assert!(!path.exists());
    }

    #[test]
    fn test_prepare_memory_file_creates_when_requested() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("memory").join("AGENTS.md");

        assert!(app::prepare_memory_file(&path, true).unwrap());
        assert!(path.is_file());
        assert_eq!(std::fs::read_to_string(path).unwrap(), "");
    }

    #[test]
    fn test_prepare_memory_file_accepts_existing_file_without_rewriting() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("AGENTS.md");
        std::fs::write(&path, "keep this content").unwrap();

        assert!(app::prepare_memory_file(&path, false).unwrap());
        assert_eq!(std::fs::read_to_string(path).unwrap(), "keep this content");
    }

    #[test]
    fn test_take_input_pushes_history() {
        let mut app = make_app();
        app.set_prompt_text("hello".to_string());
        let result = app.take_input();
        assert_eq!(result, "hello");
        assert_eq!(app.input, "");
        assert_eq!(app.prompt_input.text, "");
        assert_eq!(app.input_history, vec!["hello"]);
        assert_eq!(app.prompt_input.history, vec!["hello"]);
        assert_eq!(app.cursor_pos, 0);
    }

    #[test]
    fn test_take_input_empty_does_not_push_history() {
        let mut app = make_app();
        let result = app.take_input();
        assert_eq!(result, "");
        assert!(app.input_history.is_empty());
    }

    // ---- add_message / set_model ----------------------------------------

    #[test]
    fn test_add_message() {
        let mut app = make_app();
        app.add_message(Role::User, "hi".to_string());
        assert_eq!(app.messages.len(), 1);
        assert_eq!(app.messages[0].role, Role::User);
    }

    #[test]
    fn test_set_model() {
        let mut app = make_app();
        app.set_model("claude-opus-4-5".to_string());
        assert_eq!(app.model_name, "claude-opus-4-5");
    }

    #[test]
    fn test_stats_slash_command_opens_dialog_and_closes_other_views() {
        let mut app = make_app();
        app.mcp_view.open(vec![]);
        app.agents_menu.visible = true;

        assert!(app.intercept_slash_command("stats"));
        assert!(app.stats_dialog.visible);
        assert!(!app.mcp_view.visible);
        assert!(!app.agents_menu.visible);
        assert!(!app.diff_viewer.visible);
    }

    #[test]
    fn test_stats_json_slash_command_bypasses_dialog() {
        let mut app = make_app();
        assert!(!app.intercept_slash_command_with_args("stats", "--json"));
        assert!(
            !app.stats_dialog.visible,
            "/stats --json must reach the commands layer instead of opening the dialog"
        );
    }

    #[test]
    fn test_search_with_query_reaches_session_search_command() {
        let mut app = make_app();
        assert!(!app.intercept_slash_command_with_args("search", "refactor auth"));
        assert!(
            !app.global_search.visible,
            "/search <query> must reach the session search command, not the file search overlay"
        );
        assert!(app.intercept_slash_command_with_args("search", ""));
        assert!(app.global_search.visible);
        app.global_search.close();
        assert!(app.intercept_slash_command_with_args("find", "anything"));
        assert!(app.global_search.visible);
    }

    #[test]
    fn test_compare_nested_routes_open_shared_dialog() {
        let mut app = make_app();

        assert!(app.intercept_slash_command_with_args("model", "compare coding"));
        assert!(app.compare_dialog.visible);
        assert_eq!(app.compare_dialog.task_filter.as_deref(), Some("coding"));

        assert!(app.intercept_slash_command_with_args("provider", "compare --provider groq"));
        assert!(app.compare_dialog.visible);
        assert_eq!(app.compare_dialog.provider_filter.as_deref(), Some("groq"));
    }

    #[test]
    fn test_compare_nested_route_requires_exact_subcommand() {
        let mut app = make_app();

        app.intercept_slash_command_with_args("model", "comparison");
        assert!(!app.compare_dialog.visible);
        app.intercept_slash_command_with_args("provider", "comparefoo");
        assert!(!app.compare_dialog.visible);
    }

    #[test]
    fn test_agents_slash_command_populates_active_agents() {
        let mut app = make_app();
        app.agent_status = vec![
            ("Mendel".to_string(), "running".to_string()),
            ("Aristotle".to_string(), "waiting".to_string()),
            ("Plato".to_string(), "done".to_string()),
        ];

        assert!(app.intercept_slash_command("agents"));
        assert!(app.agents_menu.visible);
        assert_eq!(app.agents_menu.active_agents.len(), 3);
        assert_eq!(
            app.agents_menu.active_agents[0].status,
            AgentStatus::Running
        );
        assert_eq!(
            app.agents_menu.active_agents[1].status,
            AgentStatus::WaitingForTool
        );
        assert_eq!(
            app.agents_menu.active_agents[2].status,
            AgentStatus::Complete
        );
    }

    /// `/agent` is the text projection of the same registry `/agents` edits, so
    /// both names open one popup and a trailing name selects that agent.
    #[test]
    fn agent_slash_command_opens_the_popup_on_the_named_agent() {
        let temp = tempdir().unwrap();
        let mut app = make_app();
        app.config.project_dir = Some(temp.path().to_path_buf());

        assert!(app.intercept_slash_command_with_args("agent", "plan"));
        assert!(app.agents_menu.visible);
        let selected = app
            .agents_menu
            .selected_definition()
            .expect("the named agent is selected");
        assert_eq!(selected.name, "plan");
    }

    #[test]
    fn agent_slash_command_with_unknown_name_keeps_the_list_and_reports_it() {
        let temp = tempdir().unwrap();
        let mut app = make_app();
        app.config.project_dir = Some(temp.path().to_path_buf());

        assert!(app.intercept_slash_command_with_args("agent", "no-such-agent"));
        assert!(app.agents_menu.visible);
        assert!(matches!(
            app.agents_menu.route,
            agents_view::AgentsRoute::List
        ));
        assert!(
            app.status_message
                .as_deref()
                .unwrap_or_default()
                .contains("Unknown agent"),
            "status: {:?}",
            app.status_message
        );
    }

    /// Activation is the popup half of the Tab/`--agent` path: it sets
    /// `agent_mode` and raises `agent_mode_changed`, which is what the CLI loop
    /// watches to install `agent_definition` and re-filter the tool set.
    #[test]
    fn activate_sets_agent_mode_and_flags_the_cli_loop() {
        let temp = tempdir().unwrap();
        let mut app = make_app();
        app.config.project_dir = Some(temp.path().to_path_buf());
        app.intercept_slash_command_with_args("agent", "plan");

        app.handle_key_event(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));

        assert_eq!(app.agent_mode.as_deref(), Some("plan"));
        assert!(app.agent_mode_changed);
        assert!(!app.agents_menu.visible);
    }

    /// `d` only arms the delete; the file survives until `y`. Built-in and
    /// settings-declared agents are refused by `request_delete` instead.
    #[test]
    fn delete_key_requires_confirmation_before_removing_the_agent_file() {
        let temp = tempdir().unwrap();
        let dir = temp.path().join(".clawde").join("agents");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("key-probe.md");
        std::fs::write(
            &path,
            "---\nname: key-probe\nmodel: probe/model\ndescription: probe\n---\n\nBody.\n",
        )
        .unwrap();

        let mut app = make_app();
        app.config.project_dir = Some(temp.path().to_path_buf());
        app.intercept_slash_command_with_args("agent", "key-probe");

        app.handle_key_event(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
        assert!(path.exists(), "arming must not delete");
        assert!(app.agents_menu.pending_delete.is_some());

        app.handle_key_event(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
        assert!(!path.exists(), "confirmation must delete");
        assert!(app.agents_menu.pending_delete.is_none());
    }

    #[test]
    fn test_agents_editor_ctrl_s_saves_new_agent() {
        let temp = tempdir().unwrap();
        let mut app = make_app();
        app.agents_menu
            .open(temp.path(), &std::collections::HashMap::new());
        app.agents_menu.open_editor(None);
        app.agents_menu.editor.name = "Planner".to_string();
        app.agents_menu.editor.description = "Plans complex work".to_string();
        app.agents_menu.editor.prompt = "Help break work into steps.".to_string();

        app.handle_key_event(ctrl(KeyCode::Char('s')));

        let saved = temp
            .path()
            .join(".clawde")
            .join("agents")
            .join("planner.md");
        assert!(saved.exists());
        let content = std::fs::read_to_string(saved).unwrap();
        assert!(content.contains("name: Planner"));
        assert!(content.contains("Help break work into steps."));
        assert!(matches!(
            app.agents_menu.route,
            agents_view::AgentsRoute::Detail(_)
        ));
    }

    #[test]
    fn test_agents_editor_render_uses_live_editor_state() {
        let temp = tempdir().unwrap();
        let mut state = AgentsMenuState::new();
        state.open(temp.path(), &std::collections::HashMap::new());
        state.open_editor(None);
        state.editor.name = "Builder".to_string();
        state.editor.description = "Builds code".to_string();
        state.editor.prompt = "Ship the feature.".to_string();

        let area = Rect {
            x: 0,
            y: 0,
            width: 90,
            height: 24,
        };
        let mut buf = Buffer::empty(area);
        agents_view::render_agents_menu(&state, area, &mut buf);

        let rendered = buf
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect::<Vec<_>>()
            .join("");
        assert!(rendered.contains("Builder"));
        assert!(rendered.contains("Ship the feature."));
        assert!(!rendered.contains("Edit the agent file directly"));
    }

    #[test]
    fn edit_agents_command_opens_agents_md_editor() {
        let temp = tempdir().unwrap();
        let mut app = make_app();
        app.config.project_dir = Some(temp.path().to_path_buf());

        assert!(app.intercept_slash_command("edit-agents"));
        assert!(app.agents_editor.visible);
        assert_eq!(
            app.agents_editor.file_path,
            Some(temp.path().join("AGENTS.md"))
        );
        assert!(!app.skills_editor.visible);
    }

    #[test]
    fn edit_skill_command_opens_the_discovered_skill_file() {
        let temp = tempdir().unwrap();
        let skill_dir = temp.path().join(".clawde").join("skills");
        std::fs::create_dir_all(&skill_dir).unwrap();
        let skill_path = skill_dir.join("review.md");
        std::fs::write(&skill_path, "---\nname: review\n---\n\nReview it.\n").unwrap();

        let mut app = make_app();
        app.config.project_dir = Some(temp.path().to_path_buf());

        assert!(app.intercept_slash_command_with_args("edit-skill", "review"));
        assert!(app.skills_editor.visible);
        assert_eq!(app.skills_editor.file_path, Some(skill_path));
        assert_eq!(app.skill_count(), 1);
    }

    #[test]
    fn paste_goes_into_the_open_editor_instead_of_the_prompt() {
        let temp = tempdir().unwrap();
        let mut app = make_app();
        app.config.project_dir = Some(temp.path().to_path_buf());

        assert!(app.intercept_slash_command("edit-agents"));
        assert!(app.paste_into_open_editor("first\nsecond"));
        assert_eq!(
            app.agents_editor.lines,
            vec!["first".to_string(), "second".to_string()]
        );
        assert!(app.prompt_input.text.is_empty());

        app.agents_editor.close();
        assert!(!app.paste_into_open_editor("tail"));
        assert!(app.prompt_input.text.is_empty());
    }

    #[test]
    fn editor_command_chords_resolve_through_the_text_editor_context() {
        let temp = tempdir().unwrap();
        let mut app = make_app();
        app.config.project_dir = Some(temp.path().to_path_buf());
        assert!(app.intercept_slash_command("edit-agents"));

        for ch in "hello".chars() {
            app.handle_key_event(key(KeyCode::Char(ch)));
        }
        assert_eq!(app.agents_editor.lines, vec!["hello".to_string()]);

        // Ctrl+Z is the TextEditor context's undo action, not a prompt key.
        app.handle_key_event(ctrl(KeyCode::Char('z')));
        assert_eq!(app.agents_editor.lines, vec![String::new()]);

        app.handle_key_event(ctrl(KeyCode::Char('s')));
        assert_eq!(
            std::fs::read_to_string(temp.path().join("AGENTS.md")).unwrap(),
            ""
        );
    }

    #[test]
    fn open_text_editor_counts_as_a_modal() {
        let temp = tempdir().unwrap();
        let mut app = make_app();
        app.config.project_dir = Some(temp.path().to_path_buf());

        assert!(!app.any_modal_open());
        assert!(app.intercept_slash_command("edit-agents"));
        assert!(app.any_modal_open());
        // The CLI's paste-burst fast path must stay off while the editor owns
        // the keyboard, or typing would be routed to the prompt as a paste.
        assert!(!app.paste_burst_allowed());

        app.agents_editor.close();
        assert!(!app.any_modal_open());
        assert!(app.paste_burst_allowed());
    }

    #[test]
    fn edit_skill_command_creates_a_new_skill_from_a_template() {
        let temp = tempdir().unwrap();
        let mut app = make_app();
        app.config.project_dir = Some(temp.path().to_path_buf());

        assert!(app.intercept_slash_command_with_args("edit-skill", "newbie"));
        assert!(app.skills_editor.visible);
        let path = temp.path().join(".clawde").join("skills").join("newbie.md");
        assert_eq!(app.skills_editor.file_path, Some(path.clone()));
        assert!(app
            .skills_editor
            .lines
            .iter()
            .any(|line| line == "name: newbie"));
        assert!(app.skills_editor.dirty);

        // Saving the template makes the skill discoverable.
        app.handle_key_event(ctrl(KeyCode::Char('s')));
        assert!(!app.skills_editor.dirty);
        assert!(std::fs::read_to_string(&path)
            .unwrap()
            .starts_with("---\nname: newbie\n"));
        assert_eq!(app.skill_count(), 1);
    }

    #[test]
    fn edit_skill_command_rejects_names_that_escape_the_skills_dir() {
        let temp = tempdir().unwrap();
        let mut app = make_app();
        app.config.project_dir = Some(temp.path().to_path_buf());

        assert!(app.intercept_slash_command_with_args("edit-skill", "../escape"));
        assert!(!app.skills_editor.visible);
        assert!(app
            .status_message
            .as_deref()
            .unwrap()
            .contains("Invalid skill name"));
    }

    #[test]
    fn test_changes_slash_command_opens_turn_diff_mode() {
        let mut app = make_app();

        assert!(app.intercept_slash_command("changes"));
        assert!(app.diff_viewer.visible);
        assert_eq!(app.diff_viewer.diff_type, DiffType::TurnDiff);
    }

    // ---- key handling ----------------------------------------------------

    use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent {
            code,
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        }
    }

    fn ctrl(code: KeyCode) -> KeyEvent {
        KeyEvent {
            code,
            modifiers: KeyModifiers::CONTROL,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        }
    }

    #[test]
    fn test_ctrl_c_requires_two_presses_to_exit() {
        let mut app = make_app();
        // First Ctrl+C: shows warning, doesn't exit
        app.handle_key_event(ctrl(KeyCode::Char('c')));
        assert!(!app.should_exit);
        assert!(app.last_exit_key_warning.is_some());

        // Second Ctrl+C within 1 second: exits
        app.handle_key_event(ctrl(KeyCode::Char('c')));
        assert!(app.should_exit);
    }

    #[test]
    fn test_ctrl_c_clears_input_first_press() {
        let mut app = make_app();
        app.set_prompt_text("some text".to_string());
        // First Ctrl+C: clears input
        app.handle_key_event(ctrl(KeyCode::Char('c')));
        assert!(app.prompt_input.is_empty());
        assert!(!app.should_exit);
        assert!(app.last_exit_key_warning.is_some());
    }

    #[test]
    fn test_other_key_resets_exit_warning() {
        let mut app = make_app();
        // First Ctrl+C: shows warning
        app.handle_key_event(ctrl(KeyCode::Char('c')));
        assert!(app.last_exit_key_warning.is_some());

        // Press a different key: resets warning
        app.handle_key_event(key(KeyCode::Char('a')));
        assert!(app.last_exit_key_warning.is_none());

        // Now Ctrl+C starts over (doesn't exit)
        app.handle_key_event(ctrl(KeyCode::Char('c')));
        assert!(!app.should_exit);
        assert!(app.last_exit_key_warning.is_some());
    }

    #[test]
    fn test_ctrl_c_timeout_resets_after_two_seconds() {
        let mut app = make_app();
        // First Ctrl+C: shows warning
        app.handle_key_event(ctrl(KeyCode::Char('c')));
        assert!(app.last_exit_key_warning.is_some());

        // Manually expire the timer by setting it to >2 seconds ago
        app.last_exit_key_warning =
            Some(std::time::Instant::now() - std::time::Duration::from_millis(2100));

        // Second Ctrl+C after timeout: should show warning again, not exit
        app.handle_key_event(ctrl(KeyCode::Char('c')));
        assert!(!app.should_exit);
        assert!(app.last_exit_key_warning.is_some());
    }

    #[test]
    fn test_ctrl_c_cancels_streaming() {
        let mut app = make_app();
        app.is_streaming = true;
        app.streaming_text = "partial".to_string();
        app.handle_key_event(ctrl(KeyCode::Char('c')));
        assert!(!app.is_streaming);
        assert!(!app.should_exit);
        assert!(app.streaming_text.is_empty());
    }

    #[test]
    fn test_ctrl_d_requires_two_presses_to_exit() {
        let mut app = make_app();
        // First Ctrl+D: shows warning, doesn't exit
        app.handle_key_event(ctrl(KeyCode::Char('d')));
        assert!(!app.should_exit);
        assert!(app.last_exit_key_warning.is_some());

        // Second Ctrl+D within 2 seconds: exits
        app.handle_key_event(ctrl(KeyCode::Char('d')));
        assert!(app.should_exit);
    }

    #[test]
    fn test_ctrl_d_does_not_quit_with_input() {
        let mut app = make_app();
        app.set_prompt_text("abc".to_string());
        app.handle_key_event(ctrl(KeyCode::Char('d')));
        assert!(!app.should_exit);
    }

    #[test]
    fn test_ctrl_c_then_ctrl_d_then_ctrl_c_exits() {
        let mut app = make_app();
        // First Ctrl+C: shows warning, sets start_key = 'c'
        app.handle_key_event(ctrl(KeyCode::Char('c')));
        assert!(!app.should_exit);
        assert_eq!(app.exit_key_sequence_start, Some('c'));

        // Ctrl+D (wrong key): resets timer but keeps waiting for Ctrl+C
        app.handle_key_event(ctrl(KeyCode::Char('d')));
        assert!(!app.should_exit);
        assert_eq!(app.exit_key_sequence_start, Some('c')); // Still waiting for Ctrl+C

        // Ctrl+C again: exits
        app.handle_key_event(ctrl(KeyCode::Char('c')));
        assert!(app.should_exit);
    }

    #[test]
    fn test_ctrl_d_then_ctrl_c_then_ctrl_d_exits() {
        let mut app = make_app();
        // First Ctrl+D: shows warning, sets start_key = 'd'
        app.handle_key_event(ctrl(KeyCode::Char('d')));
        assert!(!app.should_exit);
        assert_eq!(app.exit_key_sequence_start, Some('d'));

        // Ctrl+C (wrong key): resets timer but keeps waiting for Ctrl+D
        app.handle_key_event(ctrl(KeyCode::Char('c')));
        assert!(!app.should_exit);
        assert_eq!(app.exit_key_sequence_start, Some('d')); // Still waiting for Ctrl+D

        // Ctrl+D again: exits
        app.handle_key_event(ctrl(KeyCode::Char('d')));
        assert!(app.should_exit);
    }

    #[test]
    fn test_enter_returns_true() {
        let mut app = make_app();
        let submit = app.handle_key_event(key(KeyCode::Enter));
        assert!(submit);
    }

    #[test]
    fn test_enter_blocked_while_streaming() {
        let mut app = make_app();
        app.is_streaming = true;
        let submit = app.handle_key_event(key(KeyCode::Enter));
        assert!(!submit);
    }

    #[test]
    fn test_char_input_appends() {
        let mut app = make_app();
        app.handle_key_event(key(KeyCode::Char('h')));
        app.handle_key_event(key(KeyCode::Char('i')));
        assert_eq!(app.input, "hi");
        assert_eq!(app.prompt_input.text, "hi");
    }

    #[test]
    fn test_backspace_removes_char() {
        let mut app = make_app();
        app.set_prompt_text("hello".to_string());
        app.handle_key_event(key(KeyCode::Backspace));
        assert_eq!(app.input, "hell");
        assert_eq!(app.prompt_input.text, "hell");
    }

    #[test]
    fn test_history_navigation() {
        let mut app = make_app();
        app.prompt_input.history = vec!["first".to_string(), "second".to_string()];
        app.input_history = app.prompt_input.history.clone();
        app.handle_key_event(key(KeyCode::Up));
        assert_eq!(app.input, "second");
        app.handle_key_event(key(KeyCode::Up));
        assert_eq!(app.input, "first");
        app.handle_key_event(key(KeyCode::Down));
        assert_eq!(app.input, "second");
        app.handle_key_event(key(KeyCode::Down));
        assert_eq!(app.input, "");
        assert!(app.history_index.is_none());
    }

    #[test]
    fn test_history_navigation_restores_draft() {
        let mut app = make_app();
        app.prompt_input.history = vec!["first".to_string(), "second".to_string()];
        app.input_history = app.prompt_input.history.clone();
        app.set_prompt_text("draft".to_string());

        app.handle_key_event(key(KeyCode::Up));
        assert_eq!(app.input, "second");

        app.handle_key_event(key(KeyCode::Down));
        assert_eq!(app.input, "draft");
        assert_eq!(app.prompt_input.text, "draft");
        assert!(app.history_index.is_none());
    }

    #[test]
    fn test_tab_accepts_slash_suggestion() {
        let mut app = make_app();
        app.handle_key_event(key(KeyCode::Char('/')));
        app.handle_key_event(key(KeyCode::Char('a')));
        app.handle_key_event(key(KeyCode::Tab));

        assert_eq!(app.input, "/advisor");
        assert_eq!(app.prompt_input.text, "/advisor");
        assert_eq!(app.cursor_pos, "/advisor".len());
    }

    #[test]
    fn test_ctrl_p_opens_global_search() {
        let mut app = make_app();
        app.handle_key_event(ctrl(KeyCode::Char('p')));
        assert!(app.global_search.visible);
    }

    #[test]
    fn test_global_search_enter_inserts_selected_ref() {
        let mut app = make_app();
        app.global_search.open();
        app.global_search.results = vec![overlays::SearchResult {
            file: "src/main.rs".to_string(),
            line: 42,
            col: 1,
            text: "fn main() {}".to_string(),
            context_before: Vec::new(),
            context_after: Vec::new(),
        }];
        app.handle_key_event(key(KeyCode::Enter));

        assert!(!app.global_search.visible);
        assert_eq!(app.input, "src/main.rs:42");
        assert_eq!(app.prompt_input.text, "src/main.rs:42");
    }

    #[test]
    fn test_render_app_shows_scrollable_banner_after_first_message() {
        // Once a conversation starts, the welcome box is no longer pinned as a
        // fixed header (issue #310): a compact banner leads the transcript (and
        // scrolls away with content), while the rich two-column welcome box — its
        // mascot and "Recent activity" panel — is only the empty-screen welcome.
        let backend = TestBackend::new(120, 40);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = make_app();
        app.push_message(clawde_core::types::Message::user("hello".to_string()));

        terminal
            .draw(|frame| crate::render::render_app(frame, &app))
            .unwrap();

        let rendered = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect::<Vec<_>>()
            .join("");

        // The compact banner (title + hint) and the message both render.
        assert!(rendered.contains("Clawde"));
        assert!(rendered.contains("? for shortcuts"));
        assert!(rendered.contains("hello"));
        // The full welcome box's recent-activity panel must NOT be drawn during
        // a conversation — that would mean the old fixed header is still there.
        assert!(!rendered.contains("Recent activity"));
    }

    #[test]
    fn test_render_app_url_becomes_an_osc8_hit() {
        // The live CLI loop scans the completed frame's buffer for URLs and
        // re-emits them wrapped in OSC 8 escapes (see `osc8::emit_hits`).
        // This locks the wiring end-to-end: a URL rendered anywhere in the
        // real UI must survive the scan as a hit, or hyperlinks silently
        // stop working.
        let backend = TestBackend::new(120, 40);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = make_app();
        app.push_message(clawde_core::types::Message::user(
            "see https://example.com/path for details".to_string(),
        ));

        let completed = terminal
            .draw(|frame| crate::render::render_app(frame, &app))
            .unwrap();

        let hits = crate::osc8::scan_buffer_for_urls(completed.buffer);
        assert!(
            hits.iter().any(|h| h.url.contains("example.com/path")),
            "expected an OSC 8 hit for the rendered URL, got {hits:?}"
        );
    }

    #[test]
    fn slash_suggestion_overlay_keeps_prompt_and_scroll_geometry_fixed() {
        let backend = TestBackend::new(120, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = make_app();
        for i in 0..20 {
            app.push_message(clawde_core::types::Message::user(format!("message {i}")));
        }
        terminal
            .draw(|frame| crate::render::render_app(frame, &app))
            .unwrap();
        let prompt_before = app.last_input_area.get();
        let max_scroll_before = app.last_max_scroll.get();

        for ch in ['/', 'h', 'e'] {
            app.handle_key_event(key(KeyCode::Char(ch)));
            terminal
                .draw(|frame| crate::render::render_app(frame, &app))
                .unwrap();
            assert_eq!(
                app.last_input_area.get(),
                prompt_before,
                "prompt geometry moved after typing {ch:?}"
            );
            assert_eq!(
                app.last_max_scroll.get(),
                max_scroll_before,
                "transcript scroll height moved after typing {ch:?}"
            );
        }
    }

    #[test]
    fn test_render_app_keeps_footer_visible_with_slash_suggestions() {
        let backend = TestBackend::new(120, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = make_app();
        app.handle_key_event(key(KeyCode::Char('/')));
        app.handle_key_event(key(KeyCode::Char('a')));

        terminal
            .draw(|frame| crate::render::render_app(frame, &app))
            .unwrap();

        let rendered = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect::<Vec<_>>()
            .join("");

        assert!(rendered.contains("/agents"));
        assert!(rendered.contains("[cmd]"));
        assert!(rendered.contains("Browse agent definitions"));
    }

    #[test]
    fn footer_shows_the_effective_effort_and_why_it_was_raised() {
        use crate::model_picker::EffortLevel;
        use clawde_api::providers::reasoning_depth::RaiseReason;

        let backend = TestBackend::new(140, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = make_app();
        app.has_credentials = true;
        app.model_name = "anthropic/claude-opus-4-5".to_string();
        // The user's own setting is Medium; this turn was raised to XHigh.
        app.effort_level = EffortLevel::Medium;
        app.effective_effort = Some(EffortLevel::XHigh);
        app.auto_raise_reason = Some(RaiseReason::MultiFileCode);

        terminal
            .draw(|frame| crate::render::render_app(frame, &app))
            .unwrap();
        let rendered = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect::<Vec<_>>()
            .join("");

        assert!(
            rendered.contains(EffortLevel::XHigh.label()),
            "the footer must show the level the turn actually uses: {rendered}"
        );
        assert!(
            rendered.contains("auto·multi-file"),
            "a raised turn must say why: {rendered}"
        );

        // A turn without a raise shows the user's own level and no marker.
        app.effective_effort = Some(EffortLevel::Medium);
        app.auto_raise_reason = None;
        terminal
            .draw(|frame| crate::render::render_app(frame, &app))
            .unwrap();
        let rendered = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect::<Vec<_>>()
            .join("");
        assert!(rendered.contains(EffortLevel::Medium.label()));
        assert!(!rendered.contains("auto·"));
    }

    #[test]
    fn footer_shows_free_saved_amount_in_free_mode_and_hides_it_otherwise() {
        let backend = TestBackend::new(140, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = make_app();
        app.free_usage.totals.requests = 2;
        app.free_usage.totals.total_tokens = 1_500;
        app.free_usage.estimated_savings_usd = 1.25;

        terminal
            .draw(|frame| crate::render::render_app(frame, &app))
            .unwrap();
        let rendered = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect::<Vec<_>>()
            .join("");
        assert!(
            rendered.contains("free saved $1.25"),
            "free-mode footer must show lifetime savings: {rendered}"
        );

        // Not free mode: hide the free-mode savings pill.
        app.config.provider = Some("anthropic".to_string());
        terminal
            .draw(|frame| crate::render::render_app(frame, &app))
            .unwrap();
        let rendered = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect::<Vec<_>>()
            .join("");
        assert!(
            !rendered.contains("free saved"),
            "paid-provider sessions must not show the free-mode pill: {rendered}"
        );

        // Free mode with zero savings: no pill either.
        app.config.provider = Some("free".to_string());
        app.free_usage = clawde_api::providers::free::FreeUsageSnapshot::default();
        terminal
            .draw(|frame| crate::render::render_app(frame, &app))
            .unwrap();
        let rendered = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect::<Vec<_>>()
            .join("");
        assert!(
            !rendered.contains("free saved"),
            "zero-savings free sessions must not show the pill: {rendered}"
        );
    }

    #[test]
    fn test_render_app_hides_generic_thinking_status_row() {
        let backend = TestBackend::new(120, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = make_app();
        app.is_streaming = true;

        terminal
            .draw(|frame| crate::render::render_app(frame, &app))
            .unwrap();

        let rendered = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect::<Vec<_>>()
            .join("");

        assert!(!rendered.contains("Thinking..."));
    }

    #[test]
    fn test_render_app_shows_footer_notification_instead_of_effort() {
        let backend = TestBackend::new(120, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = make_app();
        app.notifications.push(
            NotificationKind::Warning,
            "Update available! Run upgrade".to_string(),
            Some(30),
        );

        terminal
            .draw(|frame| crate::render::render_app(frame, &app))
            .unwrap();

        let rendered = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect::<Vec<_>>()
            .join("");

        assert!(rendered.contains("Update available! Run upgrade"));
        assert!(!rendered.contains("/effort"));
    }

    #[test]
    fn test_render_app_hides_shortcuts_hint_when_prompt_has_text() {
        let backend = TestBackend::new(120, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = make_app();
        app.set_prompt_text("hello".to_string());

        terminal
            .draw(|frame| crate::render::render_app(frame, &app))
            .unwrap();

        let rendered = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect::<Vec<_>>()
            .join("");

        assert!(!rendered.contains("? shortcuts"));
    }

    #[test]
    fn test_render_app_shows_startup_notices_below_logo_header() {
        let backend = TestBackend::new(120, 40);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = make_app();
        app.remote_session_url = Some("https://example.com/session/123".to_string());
        app.bridge_state = crate::bridge_state::BridgeConnectionState::Connected {
            session_url: "https://example.com/session/123".to_string(),
            peer_count: 2,
        };

        terminal
            .draw(|frame| crate::render::render_app(frame, &app))
            .unwrap();

        let rendered = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect::<Vec<_>>()
            .join("");

        assert!(rendered.contains("Remote session active"));
        assert!(rendered.contains("https://example.com/session/123"));
    }

    #[test]
    fn test_turn_diff_toggle_uses_cached_turn_files() {
        let mut state = DiffViewerState::new();
        state.set_turn_diff(vec![diff_viewer::FileDiffStats {
            path: "src/lib.rs".to_string(),
            added: 2,
            removed: 1,
            binary: false,
            is_new_file: false,
            hunks: vec![diff_viewer::DiffHunk {
                old_range: (1, 1),
                new_range: (1, 2),
                lines: vec![diff_viewer::DiffLine {
                    kind: diff_viewer::DiffLineKind::Header,
                    content: "@@ -1,1 +1,2 @@".to_string(),
                    old_line_no: None,
                    new_line_no: None,
                }],
            }],
        }]);

        state.toggle_diff_type(std::path::Path::new("."));

        assert_eq!(state.diff_type, DiffType::TurnDiff);
        assert_eq!(state.files.len(), 1);
        assert_eq!(state.files[0].path, "src/lib.rs");
    }

    #[test]
    fn test_build_turn_diff_from_history_snapshots() {
        let mut history = FileHistory::new();
        history.record_modification(
            PathBuf::from("/workspace/src/lib.rs"),
            b"fn old() {}\n",
            b"fn new() {}\n",
            3,
            "FileEdit",
        );

        let files = diff_viewer::build_turn_diff(&history, 3, std::path::Path::new("/workspace"));

        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "src/lib.rs");
        assert_eq!(files[0].added, 1);
        assert_eq!(files[0].removed, 1);
        assert!(!files[0].hunks.is_empty());
    }

    #[test]
    fn test_changes_slash_command_refreshes_turn_history() {
        let mut app = make_app();
        let file_history = Arc::new(parking_lot::Mutex::new(FileHistory::new()));
        let current_turn = Arc::new(std::sync::atomic::AtomicUsize::new(1));
        file_history.lock().record_modification(
            PathBuf::from("src/lib.rs"),
            b"fn before() {}\n",
            b"fn after() {}\n",
            1,
            "FileEdit",
        );
        app.attach_turn_diff_state(file_history, current_turn);

        assert!(app.intercept_slash_command("changes"));
        assert_eq!(app.diff_viewer.diff_type, DiffType::TurnDiff);
        assert_eq!(app.diff_viewer.files.len(), 1);
        assert_eq!(app.diff_viewer.files[0].path, "src/lib.rs");
    }

    #[test]
    fn test_render_diff_dialog_shows_turn_empty_state() {
        let mut state = DiffViewerState::new();
        state.visible = true;
        state.diff_type = DiffType::TurnDiff;
        let area = Rect {
            x: 0,
            y: 0,
            width: 80,
            height: 20,
        };
        let mut buf = Buffer::empty(area);

        diff_viewer::render_diff_dialog(&mut state, area, &mut buf);

        let rendered = buf
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect::<Vec<_>>()
            .join("");
        assert!(rendered.contains("No changes were captured for this turn."));
    }

    #[test]
    fn test_page_scroll() {
        let mut app = make_app();
        // A render must have established a scrollable range; otherwise a
        // scroll-up is correctly a no-op (offset is clamped to max_scroll, #223).
        app.last_max_scroll.set(100);
        app.handle_key_event(key(KeyCode::PageUp));
        assert_eq!(app.scroll_offset, 10);
        app.handle_key_event(key(KeyCode::PageDown));
        assert_eq!(app.scroll_offset, 0);
    }

    #[test]
    fn test_f1_toggles_help() {
        let mut app = make_app();
        assert!(!app.show_help);
        app.handle_key_event(key(KeyCode::F(1)));
        assert!(app.show_help);
        app.handle_key_event(key(KeyCode::F(1)));
        assert!(!app.show_help);
    }

    #[test]
    fn test_stats_dialog_keys_switch_tab_and_close() {
        let mut app = make_app();
        app.stats_dialog.visible = true;

        app.handle_key_event(key(KeyCode::Right));
        assert_eq!(app.stats_dialog.tab, StatsTab::DailyTokens);

        app.handle_key_event(key(KeyCode::Esc));
        assert!(!app.stats_dialog.visible);
    }

    #[test]
    fn test_mcp_view_keys_search_and_close() {
        let mut app = make_app();
        app.mcp_view.open(vec![McpServerView {
            name: "filesystem".to_string(),
            transport: "stdio".to_string(),
            status: McpViewStatus::Connected,
            tool_count: 1,
            resource_count: 0,
            prompt_count: 0,
            resources: vec![],
            prompts: vec![],
            error_message: None,
            tools: vec![McpToolView {
                name: "read_file".to_string(),
                server: "filesystem".to_string(),
                description: "Read a file".to_string(),
                input_schema: None,
            }],
        }]);
        app.mcp_view.switch_pane();

        app.handle_key_event(key(KeyCode::Char('r')));
        assert_eq!(app.mcp_view.tool_search, "");
        assert_eq!(
            app.status_message.as_deref(),
            Some("Reconnecting MCP runtime...")
        );
        app.handle_key_event(key(KeyCode::Char('f')));
        assert_eq!(app.mcp_view.tool_search, "f");

        app.handle_key_event(key(KeyCode::Backspace));
        assert_eq!(app.mcp_view.tool_search, "");

        app.handle_key_event(key(KeyCode::Esc));
        assert!(!app.mcp_view.visible);
    }

    // ---- Vim-modal popup search (i to type, esc to exit insert) ----------

    #[test]
    fn test_vim_popup_search_requires_insert_mode() {
        let mut app = make_app();
        app.prompt_input.vim_enabled = true;
        app.model_picker.open("claude-opus-4-6");

        // Normal mode: letters must NOT type into the filter.
        app.handle_key_event(key(KeyCode::Char('s')));
        assert_eq!(app.model_picker.filter, "");

        // i enters insert mode; letters now filter.
        app.handle_key_event(key(KeyCode::Char('i')));
        app.handle_key_event(key(KeyCode::Char('s')));
        app.handle_key_event(key(KeyCode::Char('o')));
        assert_eq!(app.model_picker.filter, "so");

        // Esc exits insert mode without closing the picker.
        app.handle_key_event(key(KeyCode::Esc));
        assert!(app.model_picker.visible);

        // Letters no longer type after exiting insert.
        app.handle_key_event(key(KeyCode::Char('n')));
        assert_eq!(app.model_picker.filter, "so");

        // Esc closes the picker from normal mode.
        app.handle_key_event(key(KeyCode::Esc));
        assert!(!app.model_picker.visible);
    }

    #[test]
    fn test_vim_popup_navigation_uses_jk_and_search_stays_modal() {
        let mut app = make_app();
        app.prompt_input.vim_enabled = true;
        app.session_browser.open();
        app.session_browser.set_sessions(vec![
            SessionEntry {
                id: "a".to_string(),
                title: "Alpha".to_string(),
                searchable_text: String::new(),
                mtime_ms: 0,
                message_count: 1,
                cost_usd: 0.0,
                opening: String::new(),
                middle: String::new(),
                flags: Vec::new(),
                synopsis_about: String::new(),
                synopsis_left_off: String::new(),
                transcript_path: std::path::PathBuf::new(),
                is_current: false,
                project_path: String::new(),
            },
            SessionEntry {
                id: "b".to_string(),
                title: "Beta".to_string(),
                searchable_text: String::new(),
                mtime_ms: 0,
                message_count: 2,
                cost_usd: 0.0,
                opening: String::new(),
                middle: String::new(),
                flags: Vec::new(),
                synopsis_about: String::new(),
                synopsis_left_off: String::new(),
                transcript_path: std::path::PathBuf::new(),
                is_current: false,
                project_path: String::new(),
            },
            SessionEntry {
                id: "c".to_string(),
                title: "Gamma".to_string(),
                searchable_text: String::new(),
                mtime_ms: 0,
                message_count: 3,
                cost_usd: 0.0,
                opening: String::new(),
                middle: String::new(),
                flags: Vec::new(),
                synopsis_about: String::new(),
                synopsis_left_off: String::new(),
                transcript_path: std::path::PathBuf::new(),
                is_current: false,
                project_path: String::new(),
            },
        ]);

        // j/k navigate in normal mode instead of typing.
        app.handle_key_event(key(KeyCode::Char('j')));
        assert_eq!(app.session_browser.selected_idx, 1);
        assert_eq!(app.session_browser.search_query, "");
        app.handle_key_event(key(KeyCode::Char('j')));
        assert_eq!(app.session_browser.selected_idx, 2);
        app.handle_key_event(key(KeyCode::Char('k')));
        assert_eq!(app.session_browser.selected_idx, 1);

        // In insert mode, j/k type into the search bar instead of navigating.
        // (Typing a filter resets the selection to the top — the browser's
        // existing filter semantics — it does NOT move down the list.)
        app.handle_key_event(key(KeyCode::Char('i')));
        app.handle_key_event(key(KeyCode::Char('j')));
        app.handle_key_event(key(KeyCode::Char('k')));
        assert_eq!(app.session_browser.search_query, "jk");
        assert_eq!(app.session_browser.selected_idx, 0);

        // Backspace edits the query in insert mode.
        app.handle_key_event(key(KeyCode::Backspace));
        assert_eq!(app.session_browser.search_query, "j");

        // Esc exits insert; the overlay stays open.
        app.handle_key_event(key(KeyCode::Esc));
        assert!(app.session_browser.visible);

        // Esc closes from normal mode.
        app.handle_key_event(key(KeyCode::Esc));
        assert!(!app.session_browser.visible);
    }

    #[test]
    fn test_popup_search_typing_unchanged_without_vim() {
        let mut app = make_app();
        app.session_browser.open();
        app.session_browser.set_sessions(vec![SessionEntry {
            id: "a".to_string(),
            title: "Alpha".to_string(),
            searchable_text: String::new(),
            mtime_ms: 0,
            message_count: 1,
            cost_usd: 0.0,
            opening: String::new(),
            middle: String::new(),
            flags: Vec::new(),
            synopsis_about: String::new(),
            synopsis_left_off: String::new(),
            transcript_path: std::path::PathBuf::new(),
            is_current: false,
            project_path: String::new(),
        }]);
        // Without vim, letters filter immediately and j/k stay as filter text.
        app.handle_key_event(key(KeyCode::Char('l')));
        assert_eq!(app.session_browser.search_query, "l");
        app.handle_key_event(key(KeyCode::Char('j')));
        assert_eq!(app.session_browser.search_query, "lj");
    }

    #[test]
    fn test_vim_connect_dialog_modal_filter() {
        let mut app = make_app();
        app.prompt_input.vim_enabled = true;
        app.connect_dialog.open();
        app.handle_key_event(key(KeyCode::Char('s')));
        assert_eq!(app.connect_dialog.filter, "");
        app.handle_key_event(key(KeyCode::Char('i')));
        app.handle_key_event(key(KeyCode::Char('s')));
        assert_eq!(app.connect_dialog.filter, "s");
        app.handle_key_event(key(KeyCode::Esc));
        assert!(app.connect_dialog.visible);
        app.handle_key_event(key(KeyCode::Esc));
        assert!(!app.connect_dialog.visible);
    }

    #[test]
    fn test_connect_dialog_jk_always_on_when_filter_empty() {
        let mut app = make_app();
        let items = app.connect_dialog.items.len();
        assert!(
            items > 1,
            "connect dialog needs at least 2 items to navigate"
        );

        // Always-on j/k (the Ollama dialog pattern): with an empty filter
        // there is nothing to type into, so j/k navigate regardless of vim
        // mode.
        app.connect_dialog.open();
        app.handle_key_event(key(KeyCode::Char('j')));
        assert_eq!(app.connect_dialog.selected_index, 1);
        assert_eq!(app.connect_dialog.filter, "", "j navigated, did not type");
        app.handle_key_event(key(KeyCode::Char('k')));
        assert_eq!(app.connect_dialog.selected_index, 0);

        // Once the filter has text, letters type into it instead.
        app.handle_key_event(key(KeyCode::Char('f')));
        app.handle_key_event(key(KeyCode::Char('j')));
        assert_eq!(app.connect_dialog.filter, "fj");

        // With vim mode on, j/k navigate even with a filter (normal mode is
        // explicitly a navigation state; typing needs `i`).
        app.prompt_input.vim_enabled = true;
        app.connect_dialog.open();
        app.handle_key_event(key(KeyCode::Char('j')));
        assert_eq!(app.connect_dialog.selected_index, 1);
        app.handle_key_event(key(KeyCode::Char('k')));
        assert_eq!(app.connect_dialog.selected_index, 0);
    }

    #[test]
    fn test_tasks_overlay_jk_navigation_is_always_on() {
        let mut app = make_app();
        app.tasks_overlay.toggle();
        app.tasks_overlay.tasks = vec![
            tasks_overlay::TaskDisplay {
                id: "t1".to_string(),
                subject: "First".to_string(),
                status: clawde_tools::TaskStatus::Pending,
            },
            tasks_overlay::TaskDisplay {
                id: "t2".to_string(),
                subject: "Second".to_string(),
                status: clawde_tools::TaskStatus::Pending,
            },
        ];

        // Always-on j/k (the Ollama dialog pattern): the overlay has no
        // text-entry state, so j/k navigate with or without vim mode.
        app.handle_key_event(key(KeyCode::Char('j')));
        assert_eq!(app.tasks_overlay.selected_idx, 1);
        app.handle_key_event(key(KeyCode::Char('k')));
        assert_eq!(app.tasks_overlay.selected_idx, 0);

        // Vim mode behaves identically.
        app.prompt_input.vim_enabled = true;
        app.handle_key_event(key(KeyCode::Char('j')));
        assert_eq!(app.tasks_overlay.selected_idx, 1);
        app.handle_key_event(key(KeyCode::Char('k')));
        assert_eq!(app.tasks_overlay.selected_idx, 0);
    }

    #[test]
    fn test_stats_dialog_jk_scroll_without_vim() {
        let mut app = make_app();
        assert!(!app.prompt_input.vim_enabled);
        app.stats_dialog.open();

        app.handle_key_event(key(KeyCode::Char('j')));
        assert_eq!(app.stats_dialog.scroll, 1);
        app.handle_key_event(key(KeyCode::Char('k')));
        assert_eq!(app.stats_dialog.scroll, 0);
    }

    #[test]
    fn test_global_search_jk_navigates_when_query_empty_without_vim() {
        let mut app = make_app();
        assert!(!app.prompt_input.vim_enabled);
        app.global_search.open();
        assert!(app.global_search.query.is_empty());

        app.handle_key_event(key(KeyCode::Char('j')));
        app.handle_key_event(key(KeyCode::Char('k')));
        assert_eq!(app.global_search.query, "");

        // Once the query has text, letters type into it.
        app.handle_key_event(key(KeyCode::Char('f')));
        app.handle_key_event(key(KeyCode::Char('j')));
        assert_eq!(app.global_search.query, "fj");
    }

    #[test]
    fn test_session_branching_jk_navigates_without_vim() {
        let mut app = make_app();
        assert!(!app.prompt_input.vim_enabled);
        app.session_branching.open(vec![], 0);
        let before = app.session_branching.selected_idx;

        app.handle_key_event(key(KeyCode::Char('j')));
        let after_j = app.session_branching.selected_idx;
        assert!(after_j >= before); // navigates (or clamps on a short list)
        app.handle_key_event(key(KeyCode::Char('k')));
        assert_eq!(app.session_branching.selected_idx, before);
    }

    #[test]
    fn test_vim_popup_backspace_ignored_in_normal_mode() {
        let mut app = make_app();
        app.prompt_input.vim_enabled = true;
        app.model_picker.open("claude-opus-4-6");

        // Build a filter via insert mode, then exit insert.
        app.handle_key_event(key(KeyCode::Char('i')));
        app.handle_key_event(key(KeyCode::Char('s')));
        app.handle_key_event(key(KeyCode::Esc));
        assert_eq!(app.model_picker.filter, "s");

        // Backspace is an insert-mode edit — a no-op in normal mode.
        app.handle_key_event(key(KeyCode::Backspace));
        assert_eq!(app.model_picker.filter, "s");

        // Backspace edits in insert mode.
        app.handle_key_event(key(KeyCode::Char('i')));
        app.handle_key_event(key(KeyCode::Backspace));
        assert_eq!(app.model_picker.filter, "");
    }

    #[test]
    fn test_vim_mcp_view_modal_tool_search() {
        let mut app = make_app();
        app.prompt_input.vim_enabled = true;
        app.mcp_view.open(vec![McpServerView {
            name: "filesystem".to_string(),
            transport: "stdio".to_string(),
            status: McpViewStatus::Connected,
            tool_count: 2,
            resource_count: 0,
            prompt_count: 0,
            resources: vec![],
            prompts: vec![],
            error_message: None,
            tools: vec![
                McpToolView {
                    name: "read_file".to_string(),
                    server: "filesystem".to_string(),
                    description: "Read a file".to_string(),
                    input_schema: None,
                },
                McpToolView {
                    name: "write_file".to_string(),
                    server: "filesystem".to_string(),
                    description: "Write a file".to_string(),
                    input_schema: None,
                },
            ],
        }]);
        app.mcp_view.switch_pane(); // tools pane — where the filter lives

        // Normal mode: letters do not type and j/k navigate instead.
        app.handle_key_event(key(KeyCode::Char('s')));
        assert_eq!(app.mcp_view.tool_search, "");
        app.handle_key_event(key(KeyCode::Char('j')));
        assert_eq!(app.mcp_view.selected_tool, 1);

        // i then letters filter.
        app.handle_key_event(key(KeyCode::Char('i')));
        app.handle_key_event(key(KeyCode::Char('r')));
        assert_eq!(app.mcp_view.tool_search, "r");

        // Esc exits insert without closing; a second Esc closes.
        app.handle_key_event(key(KeyCode::Esc));
        assert!(app.mcp_view.visible);
        app.handle_key_event(key(KeyCode::Esc));
        assert!(!app.mcp_view.visible);
    }

    #[test]
    fn test_vim_help_overlay_modal_filter() {
        let mut app = make_app();
        app.prompt_input.vim_enabled = true;
        app.help_overlay.toggle();

        app.handle_key_event(key(KeyCode::Char('s')));
        assert_eq!(app.help_overlay.filter, "");
        app.handle_key_event(key(KeyCode::Char('i')));
        app.handle_key_event(key(KeyCode::Char('s')));
        assert_eq!(app.help_overlay.filter, "s");
        app.handle_key_event(key(KeyCode::Esc));
        assert!(app.help_overlay.visible);

        // j scrolls in normal mode.
        let before = app.help_overlay.scroll_offset;
        app.handle_key_event(key(KeyCode::Char('j')));
        assert_eq!(app.help_overlay.scroll_offset, before + 1);

        app.handle_key_event(key(KeyCode::Esc));
        assert!(!app.help_overlay.visible);
    }

    #[test]
    fn test_vim_legacy_history_search_modal() {
        let mut app = make_app();
        app.prompt_input.vim_enabled = true;
        let mut hs = HistorySearch::new();
        hs.update_matches(&["hello world".to_string()]);
        app.history_search = Some(hs);
        // The overlay stays hidden on purpose to exercise the legacy handler.

        app.handle_key_event(key(KeyCode::Char('x')));
        assert_eq!(app.history_search.as_ref().unwrap().query, "");
        app.handle_key_event(key(KeyCode::Char('i')));
        app.handle_key_event(key(KeyCode::Char('x')));
        assert_eq!(app.history_search.as_ref().unwrap().query, "x");
        app.handle_key_event(key(KeyCode::Esc));
        assert!(
            app.history_search.is_some(),
            "Esc exits insert mode, not the search"
        );
        app.handle_key_event(key(KeyCode::Esc));
        assert!(app.history_search.is_none());
    }

    // ---- Vim-modal text-entry dialogs (insert-first; Esc exits insert) ----

    #[test]
    fn test_vim_key_input_dialog_modal() {
        let mut app = make_app();
        app.prompt_input.vim_enabled = true;
        app.key_input_dialog
            .open("anthropic".to_string(), "Anthropic".to_string());

        // The dialog is a text entry, so it opens in insert — typing works.
        app.handle_key_event(key(KeyCode::Char('s')));
        app.handle_key_event(key(KeyCode::Char('k')));
        assert_eq!(app.key_input_dialog.input, "sk");

        // Esc exits insert without closing (key preserved).
        app.handle_key_event(key(KeyCode::Esc));
        assert!(app.key_input_dialog.visible);
        assert_eq!(app.key_input_dialog.input, "sk");

        // Letters no longer type in normal mode.
        app.handle_key_event(key(KeyCode::Char('x')));
        assert_eq!(app.key_input_dialog.input, "sk");

        // Esc closes from normal mode.
        app.handle_key_event(key(KeyCode::Esc));
        assert!(!app.key_input_dialog.visible);
    }

    #[test]
    fn test_vim_custom_provider_dialog_modal() {
        let mut app = make_app();
        app.prompt_input.vim_enabled = true;
        app.custom_provider_dialog
            .open("custom-openai".to_string(), "Custom".to_string(), None);

        app.handle_key_event(key(KeyCode::Char('h')));
        assert_eq!(app.custom_provider_dialog.url_input, "h");
        app.handle_key_event(key(KeyCode::Esc));
        assert!(app.custom_provider_dialog.visible);
        assert_eq!(app.custom_provider_dialog.url_input, "h");
        app.handle_key_event(key(KeyCode::Char('t')));
        assert_eq!(app.custom_provider_dialog.url_input, "h");
        app.handle_key_event(key(KeyCode::Esc));
        assert!(!app.custom_provider_dialog.visible);
    }

    #[test]
    fn test_vim_keys_dialog_modal() {
        let mut app = make_app();
        app.prompt_input.vim_enabled = true;
        app.keys_dialog.open(&[]);

        // Opens in insert — typing a key works immediately.
        app.handle_key_event(key(KeyCode::Char('x')));
        assert_eq!(app.keys_dialog.fields[0].pending, "x");

        // Esc exits insert without clearing the typed key or closing.
        app.handle_key_event(key(KeyCode::Esc));
        assert!(app.keys_dialog.visible);
        assert_eq!(app.keys_dialog.fields[0].pending, "x");

        // Esc in normal mode runs the existing cascade: clear pending...
        app.handle_key_event(key(KeyCode::Esc));
        assert!(app.keys_dialog.visible);
        assert!(app.keys_dialog.fields[0].pending.is_empty());

        // ...then close.
        app.handle_key_event(key(KeyCode::Esc));
        assert!(!app.keys_dialog.visible);
    }

    #[test]
    fn test_vim_keys_dialog_hjkl_navigation() {
        let mut app = make_app();
        app.prompt_input.vim_enabled = true;
        let id0 = clawde_api::FREE_CATALOG[0].id;
        let id1 = clawde_api::FREE_CATALOG[1].id;
        app.keys_dialog.open(&[
            (id0, vec!["k1".to_string(), "k2".to_string()]),
            (id1, vec!["k3".to_string()]),
        ]);

        // In insert mode, j/k/h/l belong to the typed key.
        app.handle_key_event(key(KeyCode::Char('j')));
        assert_eq!(app.keys_dialog.fields[0].pending, "j");

        // Esc exits insert. With a pending key, j/k must NOT navigate
        // (moving rows discards typed text) — the buffer stays intact.
        app.handle_key_event(key(KeyCode::Esc));
        app.handle_key_event(key(KeyCode::Char('j')));
        assert_eq!(app.keys_dialog.active_idx, 0);
        assert_eq!(app.keys_dialog.fields[0].pending, "j");

        // Esc clears the pending text, then j/k navigate rows.
        app.handle_key_event(key(KeyCode::Esc));
        assert!(app.keys_dialog.fields[0].pending.is_empty());
        app.handle_key_event(key(KeyCode::Char('j')));
        assert_eq!(app.keys_dialog.active_idx, 1);
        app.handle_key_event(key(KeyCode::Char('k')));
        assert_eq!(app.keys_dialog.active_idx, 0);

        // h/l walk the expanded key list; Enter reveals row 0 (two keys).
        app.handle_key_event(key(KeyCode::Enter));
        assert_eq!(app.keys_dialog.fields[0].revealed, Some(0));
        app.handle_key_event(key(KeyCode::Char('l')));
        assert_eq!(app.keys_dialog.fields[0].revealed, Some(1));
        app.handle_key_event(key(KeyCode::Char('h')));
        assert_eq!(app.keys_dialog.fields[0].revealed, Some(0));
    }

    #[test]
    fn test_keys_dialog_typing_unchanged_without_vim() {
        let mut app = make_app();
        app.keys_dialog.open(&[]);
        // j with an empty buffer navigates (nav-typing·while-empty); it does
        // not type.
        app.handle_key_event(key(KeyCode::Char('j')));
        assert!(app.keys_dialog.fields[0].pending.is_empty());
        assert_eq!(app.keys_dialog.active_idx, 1);
        // Once a key is being typed, letters belong to the key.
        app.handle_key_event(key(KeyCode::Char('a')));
        app.handle_key_event(key(KeyCode::Char('j')));
        assert_eq!(app.keys_dialog.fields[1].pending, "aj");
    }

    #[test]
    fn test_text_entry_dialog_unchanged_without_vim() {
        let mut app = make_app();
        app.key_input_dialog
            .open("anthropic".to_string(), "Anthropic".to_string());
        app.handle_key_event(key(KeyCode::Char('s')));
        assert_eq!(app.key_input_dialog.input, "s");
        // One Esc closes immediately — no insert-exit step without vim.
        app.handle_key_event(key(KeyCode::Esc));
        assert!(!app.key_input_dialog.visible);
    }

    #[test]
    fn test_vim_elicitation_dialog_modal() {
        let mut app = make_app();
        app.prompt_input.vim_enabled = true;
        app.elicitation.show(
            "test-server",
            Some("Please provide your credentials"),
            vec![ElicitationField::text("username", "Username")],
        );

        // Insert-first: typing works immediately.
        app.handle_key_event(key(KeyCode::Char('a')));
        app.handle_key_event(key(KeyCode::Char('l')));
        assert_eq!(app.elicitation.fields[0].value, "al");

        // Esc exits insert without cancelling (typed value preserved).
        app.handle_key_event(key(KeyCode::Esc));
        assert!(app.elicitation.visible);
        assert_eq!(app.elicitation.fields[0].value, "al");

        // Letters no longer type in normal mode.
        app.handle_key_event(key(KeyCode::Char('x')));
        assert_eq!(app.elicitation.fields[0].value, "al");

        // j/k navigate fields in normal mode (single field wraps to itself).
        app.handle_key_event(key(KeyCode::Char('j')));
        assert_eq!(app.elicitation.active_field, 0);

        // Esc cancels from normal mode.
        app.handle_key_event(key(KeyCode::Esc));
        assert!(!app.elicitation.visible);
        assert!(matches!(
            app.elicitation.take_result(),
            Some(ElicitationResult::Cancelled)
        ));
    }

    #[test]
    fn test_elicitation_dialog_unchanged_without_vim() {
        let mut app = make_app();
        app.elicitation.show(
            "test-server",
            None::<String>,
            vec![ElicitationField::text("username", "Username")],
        );
        app.handle_key_event(key(KeyCode::Char('s')));
        assert_eq!(app.elicitation.fields[0].value, "s");
        // One Esc cancels immediately — no insert-exit step without vim.
        app.handle_key_event(key(KeyCode::Esc));
        assert!(!app.elicitation.visible);
    }

    #[test]
    fn test_mcp_view_render_shows_resources_and_prompts() {
        let mut state = McpViewState::new();
        state.open(vec![McpServerView {
            name: "filesystem".to_string(),
            transport: "stdio".to_string(),
            status: McpViewStatus::Connected,
            tool_count: 1,
            resource_count: 2,
            prompt_count: 1,
            resources: vec!["workspace-root".to_string(), "project-config".to_string()],
            prompts: vec!["summarize-workspace".to_string()],
            error_message: None,
            tools: vec![McpToolView {
                name: "read_file".to_string(),
                server: "filesystem".to_string(),
                description: "Read a file".to_string(),
                input_schema: None,
            }],
        }]);
        state.switch_pane();
        state.switch_pane();

        let area = Rect {
            x: 0,
            y: 0,
            width: 120,
            height: 30,
        };
        let mut buf = Buffer::empty(area);
        mcp_view::render_mcp_view(&state, area, &mut buf);
        let rendered = buf
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect::<Vec<_>>()
            .join("");

        assert!(rendered.contains("2 res"));
        assert!(rendered.contains("1 prompts"));
    }

    #[test]
    fn test_mcp_view_auth_key_queues_selected_server_panel_auth() {
        let mut app = make_app();
        app.mcp_view.open(vec![McpServerView {
            name: "mcphub".to_string(),
            transport: "http".to_string(),
            status: McpViewStatus::Connected,
            tool_count: 1,
            resource_count: 0,
            prompt_count: 0,
            resources: vec![],
            prompts: vec![],
            error_message: None,
            tools: vec![McpToolView {
                name: "read_file".to_string(),
                server: "mcphub".to_string(),
                description: "Read a file".to_string(),
                input_schema: None,
            }],
        }]);

        let submit = app.handle_key_event(key(KeyCode::Char('a')));
        assert!(!submit);
        assert_eq!(app.prompt_input.text, "");
        assert_eq!(app.take_pending_mcp_panel_auth().as_deref(), Some("mcphub"));
        assert!(!app.mcp_view.visible);
        assert_eq!(app.mcp_view.tool_search, "");
    }

    #[test]
    fn test_mcp_view_auth_key_with_no_servers_is_safe_noop() {
        let mut app = make_app();
        app.mcp_view.open(vec![]);

        let submit = app.handle_key_event(key(KeyCode::Char('a')));
        assert!(!submit);
        assert!(app.mcp_view.visible);
        assert_eq!(app.prompt_input.text, "");
        assert!(app.take_pending_mcp_panel_auth().is_none());
    }

    #[test]
    fn test_mcp_view_auth_key_only_works_in_servers_pane() {
        let mut app = make_app();
        app.mcp_view.open(vec![McpServerView {
            name: "mcphub".to_string(),
            transport: "http".to_string(),
            status: McpViewStatus::Connected,
            tool_count: 1,
            resource_count: 0,
            prompt_count: 0,
            resources: vec![],
            prompts: vec![],
            error_message: None,
            tools: vec![McpToolView {
                name: "read_file".to_string(),
                server: "mcphub".to_string(),
                description: "Read a file".to_string(),
                input_schema: None,
            }],
        }]);
        app.mcp_view.switch_pane();

        let submit = app.handle_key_event(key(KeyCode::Char('a')));
        assert!(!submit);
        assert!(app.mcp_view.visible);
        assert_eq!(app.mcp_view.tool_search, "a");
        assert!(app.take_pending_mcp_panel_auth().is_none());
    }

    #[test]
    fn test_take_pending_mcp_panel_auth_clears_after_read() {
        let mut app = make_app();
        app.pending_mcp_panel_auth = Some("mcphub".to_string());

        assert_eq!(app.take_pending_mcp_panel_auth().as_deref(), Some("mcphub"));
        assert!(app.take_pending_mcp_panel_auth().is_none());
    }

    #[test]
    fn test_message_renderer_includes_tool_use_and_thinking_blocks() {
        let msg = clawde_core::types::Message::assistant_blocks(vec![
            ContentBlock::Thinking {
                thinking: "reasoning".to_string(),
                signature: "sig".to_string(),
            },
            ContentBlock::ToolUse {
                id: "toolu_1".to_string(),
                name: "read_file".to_string(),
                input: serde_json::json!({ "path": "README.md" }),
                thought_signature: None,
            },
            ContentBlock::Text {
                text: "Done".to_string(),
            },
        ]);

        let rendered = messages::render_message(&msg, &messages::RenderContext::default());
        let text = rendered
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.clone())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");

        assert!(text.contains("Thinking"));
        assert!(text.contains("read_file"));
        assert!(text.contains("Done"));
    }

    #[test]
    fn test_message_renderer_includes_tool_result_errors() {
        let msg = clawde_core::types::Message::user_blocks(vec![ContentBlock::ToolResult {
            tool_use_id: "toolu_1".to_string(),
            content: ToolResultContent::Text("boom".to_string()),
            is_error: Some(true),
        }]);

        let rendered = messages::render_message(&msg, &messages::RenderContext::default());
        let text = rendered
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.clone())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");

        assert!(text.contains("Error"));
        assert!(text.contains("boom"));
    }

    // ---- QueryEvent handling --------------------------------------------

    #[test]
    fn test_handle_status_event() {
        let mut app = make_app();
        app.handle_query_event(clawde_query::QueryEvent::Status("working".to_string()));
        assert_eq!(app.status_message.as_deref(), Some("working"));
    }

    #[test]
    fn test_handle_verify_event_pushes_annotation() {
        let mut app = make_app();
        app.messages.push(Message::assistant("wrote the fix"));
        let report = clawde_query::VerifyReport {
            verdict: clawde_query::VerifyVerdict::Pass,
            results: vec![clawde_query::CheckResult {
                label: "test: cargo test --workspace".to_string(),
                ok: true,
                output: String::new(),
                timed_out: false,
                skipped: false,
                elapsed_secs: None,
            }],
            attempt: 1,
            max_retries: 3,
            headline: "All checks passed".to_string(),
            sandbox: clawde_core::config::VerifySandbox::Direct,
            unavailable: false,
        };
        app.handle_query_event(clawde_query::QueryEvent::Verify(report));
        assert_eq!(app.system_annotations.len(), 1);
        assert_eq!(
            app.system_annotations[0].style,
            crate::app::SystemMessageStyle::Verify
        );
        assert!(app.system_annotations[0].verify.is_some());
        assert_eq!(app.system_annotations[0].after_index, app.messages.len());
    }

    #[test]
    fn test_handle_memory_updated_shows_notification() {
        let mut app = make_app();
        app.handle_query_event(clawde_query::QueryEvent::MemoryUpdated(
            "/tmp/project/memory/MEMORY.md".to_string(),
        ));
        assert!(app.memory_update_notification.visible);
        assert_eq!(
            app.memory_update_notification.memory_path,
            "/tmp/project/memory/MEMORY.md"
        );
        assert!(app
            .status_message
            .as_deref()
            .is_some_and(|message| message.starts_with("Mnemosyne updated: ")));
        // The update toast is a one-row banner, not a modal: it must not block
        // prompt submission or mouse input while it is visible.
        assert!(!app.any_modal_open());
    }

    #[test]
    fn test_handle_spec_for_review_opens_dialog() {
        let mut app = make_app();
        let dir = std::env::temp_dir().join(format!("clawde-tui-spec-ev-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("specs")).unwrap();
        let path = dir.join("specs/review.json");
        std::fs::write(
            &path,
            r#"{"title":"Test Spec","requirements":[],"files_to_touch":[],"data_models":[],"acceptance_tests":[],"edge_cases":[]}"#,
        )
        .unwrap();
        app.handle_query_event(clawde_query::QueryEvent::SpecForReview(
            path.display().to_string(),
        ));
        // The Accept/Edit/Reject dialog auto-opens on the generated spec.
        assert!(app.spec_review.visible);
        assert_eq!(app.spec_review.spec.as_ref().unwrap().title, "Test Spec");
        assert!(app.status_message.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_handle_error_event() {
        let mut app = make_app();
        app.is_streaming = true;
        app.handle_query_event(clawde_query::QueryEvent::Error("oops".to_string()));
        assert!(!app.is_streaming);
        assert_eq!(app.messages.len(), 1);
        assert!(app.messages[0].get_all_text().contains("oops"));
    }

    #[test]
    fn test_handle_tool_start_and_end() {
        let mut app = make_app();
        app.handle_query_event(clawde_query::QueryEvent::ToolStart {
            tool_name: "Bash".to_string(),
            tool_id: "t1".to_string(),
            input_json: r#"{"command":"ls -la"}"#.to_string(),
        });
        assert_eq!(app.tool_use_blocks.len(), 1);
        assert_eq!(app.tool_use_blocks[0].turn_index, None);
        assert_eq!(app.tool_use_blocks[0].status, ToolStatus::Running);

        app.handle_query_event(clawde_query::QueryEvent::ToolEnd {
            tool_name: "Bash".to_string(),
            tool_id: "t1".to_string(),
            result: "output".to_string(),
            is_error: false,
            error_code: None,
        });
        assert_eq!(app.tool_use_blocks[0].status, ToolStatus::Done);
    }

    #[test]
    fn test_handle_tool_end_error() {
        let mut app = make_app();
        app.tool_use_blocks.push(ToolUseBlock {
            id: "t2".to_string(),
            name: "Read".to_string(),
            turn_index: None,
            status: ToolStatus::Running,
            output_preview: None,
            input_json: r#"{"file_path":"foo.rs"}"#.to_string(),
        });
        app.handle_query_event(clawde_query::QueryEvent::ToolEnd {
            tool_name: "Read".to_string(),
            tool_id: "t2".to_string(),
            result: "file not found".to_string(),
            is_error: true,
            error_code: None,
        });
        assert_eq!(app.tool_use_blocks[0].status, ToolStatus::Error);
        assert!(app.status_message.is_some());
    }

    #[test]
    fn test_turn_complete_flushes_streaming_text() {
        let mut app = make_app();
        app.is_streaming = true;
        app.streaming_text = "partial response".to_string();
        app.handle_query_event(clawde_query::QueryEvent::TurnComplete {
            turn: 1,
            stop_reason: "end_turn".to_string(),
            usage: None,
            observability: None,
        });
        assert!(!app.is_streaming);
        assert!(app.streaming_text.is_empty());
        assert_eq!(app.messages.len(), 1);
        assert_eq!(app.messages[0].get_all_text(), "partial response");
    }

    #[test]
    fn test_context_usage_uses_current_turn_input_and_cache_tokens() {
        let mut app = make_app();
        app.context_used_tokens = 999;
        app.handle_query_event(clawde_query::QueryEvent::Stream(
            clawde_api::AnthropicStreamEvent::MessageStart {
                id: "message-1".to_string(),
                model: "test-model".to_string(),
                usage: clawde_core::UsageInfo {
                    input_tokens: 120,
                    output_tokens: 0,
                    cache_creation_input_tokens: 30,
                    cache_read_input_tokens: 450,
                    reasoning_tokens: 0,
                },
            },
        ));
        assert_eq!(app.context_used_tokens, 600);

        // A final stream delta may carry authoritative input/cache usage
        // before TurnComplete arrives; it should refresh the live bar.
        app.handle_query_event(clawde_query::QueryEvent::Stream(
            clawde_api::AnthropicStreamEvent::MessageDelta {
                stop_reason: Some("end_turn".to_string()),
                usage: Some(clawde_core::UsageInfo {
                    input_tokens: 240,
                    output_tokens: 12,
                    cache_creation_input_tokens: 8,
                    cache_read_input_tokens: 360,
                    reasoning_tokens: 0,
                }),
            },
        ));
        assert_eq!(app.context_used_tokens, 608);

        // Output-only delta usage must not erase the current context value.
        app.handle_query_event(clawde_query::QueryEvent::Stream(
            clawde_api::AnthropicStreamEvent::MessageDelta {
                stop_reason: Some("end_turn".to_string()),
                usage: Some(clawde_core::UsageInfo {
                    input_tokens: 0,
                    output_tokens: 99,
                    cache_creation_input_tokens: 0,
                    cache_read_input_tokens: 0,
                    reasoning_tokens: 0,
                }),
            },
        ));
        assert_eq!(app.context_used_tokens, 608);

        // Real stream order: the message stops, then the query loop emits
        // TurnComplete with the same authoritative usage.
        app.handle_query_event(clawde_query::QueryEvent::Stream(
            clawde_api::AnthropicStreamEvent::MessageStop,
        ));
        app.handle_query_event(clawde_query::QueryEvent::TurnComplete {
            turn: 1,
            stop_reason: "end_turn".to_string(),
            usage: Some(clawde_core::UsageInfo {
                input_tokens: 200,
                output_tokens: 80,
                cache_creation_input_tokens: 20,
                cache_read_input_tokens: 300,
                reasoning_tokens: 0,
            }),
            observability: None,
        });
        assert_eq!(app.context_used_tokens, 520);

        // A completion without usage must preserve the last authoritative value.
        app.handle_query_event(clawde_query::QueryEvent::TurnComplete {
            turn: 2,
            stop_reason: "end_turn".to_string(),
            usage: None,
            observability: None,
        });
        assert_eq!(app.context_used_tokens, 520);
    }

    #[test]
    fn test_turn_complete_flushes_streaming_thinking_into_blocks() {
        let mut app = make_app();
        app.is_streaming = true;
        app.streaming_thinking = "outline the fix".to_string();
        app.handle_query_event(clawde_query::QueryEvent::TurnComplete {
            turn: 1,
            stop_reason: "end_turn".to_string(),
            usage: None,
            observability: None,
        });

        let blocks = app.messages[0].content_blocks();
        assert!(matches!(
            blocks.first(),
            Some(ContentBlock::Thinking { thinking, .. }) if thinking == "outline the fix"
        ));
    }

    #[test]
    fn test_render_app_transcript_uses_turn_metadata_without_legacy_glyph() {
        let backend = TestBackend::new(120, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = make_app();
        app.push_message(clawde_core::types::Message::user("hello".to_string()));
        app.push_message(clawde_core::types::Message::assistant(
            "hi there".to_string(),
        ));
        // Mode/model/duration moved to the status line, so the turn-metadata
        // line (the ▣ glyph) now renders only for interrupted turns. Mark this
        // turn interrupted to exercise that metadata path.
        if let Some(meta) = app.turn_metadata.first_mut() {
            meta.interrupted = true;
        }

        terminal
            .draw(|frame| crate::render::render_app(frame, &app))
            .unwrap();

        let rendered = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect::<Vec<_>>()
            .join("");

        // Turn metadata uses the ▣ glyph, never the legacy ◆.
        assert!(!rendered.contains("◆"));
        assert!(rendered.contains("\u{25a3}"));
    }

    // ---- HistorySearch --------------------------------------------------

    #[test]
    fn session_browser_tab_toggles_scope_and_reregisters_through_keybindings() {
        let mut app = make_app();
        app.session_browser.open();
        assert_eq!(
            app.session_browser.scope,
            crate::session_browser::SessionScope::Project
        );
        app.handle_key_event(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Tab,
            crossterm::event::KeyModifiers::NONE,
        ));
        assert_eq!(
            app.session_browser.scope,
            crate::session_browser::SessionScope::AllProjects
        );
        assert!(app.session_list_pending);
        app.handle_key_event(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Tab,
            crossterm::event::KeyModifiers::NONE,
        ));
        assert_eq!(
            app.session_browser.scope,
            crate::session_browser::SessionScope::Project
        );

        let bindings = clawde_core::keybindings::default_bindings();
        assert!(bindings.iter().any(|binding| {
            binding.context == clawde_core::keybindings::KeyContext::SessionBrowser
                && binding.action.as_deref() == Some("toggleScope")
        }));
    }

    #[test]
    fn clear_and_new_clear_external_import_notice() {
        let mut app = make_app();
        app.external_import_notice = Some(crate::app::ExternalImportNotice::added(
            "Found 1 cline session for /tmp/a.",
        ));
        assert!(app.intercept_slash_command("clear"));
        assert!(app.external_import_notice.is_none());
        app.external_import_notice = Some(crate::app::ExternalImportNotice::added(
            "Found 1 cline session for /tmp/a.",
        ));
        assert!(app.intercept_slash_command("new"));
        assert!(app.external_import_notice.is_none());
    }

    #[test]
    fn test_history_search_matches() {
        let history = vec![
            "git commit".to_string(),
            "git push".to_string(),
            "cargo build".to_string(),
        ];
        let mut hs = HistorySearch::new();
        hs.query = "git".to_string();
        hs.update_matches(&history);
        assert_eq!(hs.matches.len(), 2);
        assert_eq!(hs.matches[0], 0);
        assert_eq!(hs.matches[1], 1);
    }

    #[test]
    fn test_history_search_no_matches() {
        let history = vec!["hello".to_string()];
        let mut hs = HistorySearch::new();
        hs.query = "xyz".to_string();
        hs.update_matches(&history);
        assert!(hs.matches.is_empty());
    }

    // ---- PermissionRequest --------------------------------------------

    #[test]
    fn test_permission_request_standard() {
        let pr = PermissionRequest::standard(
            "tu1".to_string(),
            "Bash".to_string(),
            "Run a shell command".to_string(),
        );
        assert_eq!(pr.options.len(), 5);
        assert_eq!(pr.options[0].key, 'y');
        assert_eq!(pr.options[1].key, 'Y');
        assert_eq!(pr.options[2].key, 'p');
        assert_eq!(pr.options[3].key, 'a');
        assert_eq!(pr.options[4].key, 'n');
    }
}
