// vault_dialog.rs — `/password` modal: pull a remote credential vault.
//
// Two fields plus a checkbox, matching the other dialogs in the TUI: the
// remote vault URL (pre-filled with the remembered `config.vaultUrl` or
// `CLAWDE_VAULT_URL`), the password (always masked, never persisted; may be
// blank for a plaintext `vault.json` served without auth, HTTP basic auth when
// protected, or the unlock password for an encrypted envelope), and an opt-in
// "Save local copy" checkbox that creates
// `~/.clawde/vault.json` if it is missing. After a successful pull, every
// existing auth.json/vault.json copy is rewritten with the same merged set;
// the checkbox only controls whether a missing local vault copy is created.
//
// Argon2id derivation and any HTTPS fetch run on a background thread so the
// TUI keeps rendering. The background thread only PREPARES the unlocked
// vault; the app installs it when it polls the result, so closing/cancelling
// the dialog discards the result and never leaves a hidden unlocked session.

use ratatui::layout::Rect;
use ratatui::prelude::Stylize;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;
use std::cell::Cell;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};

use clawde_core::vault::{self, UnlockedVault, VaultError, VaultSource};

use zeroize::Zeroize;

use crate::input_layout::{byte_offset_of_char, split_at_display_col, WrappedInput};
use crate::overlays::{
    centered_rect, render_dark_overlay, render_dialog_bg, CLAWDE_ACCENT, CLAWDE_PANEL_BG,
};
use crate::vim_search::VimSearch;

/// Fixed URL scheme shown before the editable site-name field. The user never
/// types this part; it is added in code and required on every remote unlock.
const HTTPS_PREFIX: &str = "https://";

/// Fixed URL suffix shown after the editable site-name field. The user types
/// only the site name (e.g. `cathead`) into the slot between the prefix and
/// this suffix.
const URL_SUFFIX: &str = ".duckdns.org/clawde/vault.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VaultField {
    Url,
    Password,
    SaveLocal,
}

/// Result of a background unlock attempt.
pub enum VaultDialogOutcome {
    Unlocked {
        /// Prepared vault; the caller installs it via `vault::install_unlocked`.
        unlocked: UnlockedVault,
        /// Remote URL setting to persist.
        remembered_url: String,
        source: VaultSource,
        /// When set, the caller creates the plaintext local vault only after
        /// accepting this result (so cancelling the dialog never writes it).
        /// Existing local vaults are synced even when this is `None`.
        save_local_to: Option<PathBuf>,
    },
}

enum VaultAttempt {
    Unlocked {
        unlocked: Box<UnlockedVault>,
        remembered_url: String,
        source: VaultSource,
        save_local_to: Option<PathBuf>,
    },
    Failed(String),
}

pub struct VaultDialogState {
    pub visible: bool,
    pub url_input: String,
    pub url_cursor: usize,
    pub password_input: String,
    pub password_cursor: usize,
    pub active_field: VaultField,
    /// Checked by the user to create a missing local vault at
    /// `~/.clawde/vault.json`; existing local vaults sync either way.
    pub save_local: bool,
    pub busy: bool,
    pub error: Option<String>,
    /// Local vault path shown in the dialog; loaded automatically with auth.json.
    pub local_vault_path: String,
    pub local_vault_exists: bool,
    /// The area used by this dialog in the last render (for click-outside).
    pub last_rect: Cell<Rect>,
    pub vim_search: VimSearch,
    rx: Option<Receiver<VaultAttempt>>,
}

impl Default for VaultDialogState {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for VaultDialogState {
    fn drop(&mut self) {
        self.password_input.zeroize();
    }
}

impl VaultDialogState {
    pub fn new() -> Self {
        Self {
            visible: false,
            url_input: String::new(),
            url_cursor: 0,
            password_input: String::new(),
            password_cursor: 0,
            active_field: VaultField::Url,
            save_local: false,
            busy: false,
            error: None,
            local_vault_path: String::new(),
            local_vault_exists: false,
            last_rect: Cell::new(Rect::default()),
            vim_search: VimSearch::new(),
            rx: None,
        }
    }

    /// Open the dialog, pre-filling the configured/remembered remote vault
    /// URL. Only the host/path part is stored; the fixed `https://` prefix is
    /// rendered separately and never typed.
    pub fn open(&mut self, remembered_url: &str) {
        self.password_input.zeroize();
        self.visible = true;
        self.url_input = strip_display_scheme(remembered_url.trim()).to_string();
        self.url_cursor = self.url_input.len();
        self.password_input.clear();
        self.password_cursor = 0;
        self.active_field = VaultField::Url;
        self.save_local = false;
        self.busy = false;
        self.error = None;
        self.rx = None;
        let local = vault::default_vault_path();
        self.local_vault_exists = local.is_file();
        self.local_vault_path = local.display().to_string();
        self.vim_search.enter_insert();
    }

    /// Close the dialog and clear the typed password from memory. Any
    /// in-flight background attempt is discarded when its channel closes; it
    /// never installs itself as the process session.
    pub fn close(&mut self) {
        self.visible = false;
        self.url_input.clear();
        self.url_cursor = 0;
        self.password_input.zeroize();
        self.password_input.clear();
        self.password_cursor = 0;
        self.active_field = VaultField::Url;
        self.save_local = false;
        self.busy = false;
        self.error = None;
        self.rx = None;
        self.vim_search.reset();
    }

    pub fn focus_next_field(&mut self) {
        self.active_field = match self.active_field {
            VaultField::Url => VaultField::Password,
            VaultField::Password => {
                if self.url_input.trim().is_empty() {
                    VaultField::Url
                } else {
                    VaultField::SaveLocal
                }
            }
            VaultField::SaveLocal => VaultField::Url,
        };
    }

    pub fn focus_prev_field(&mut self) {
        self.active_field = match self.active_field {
            VaultField::Url => {
                if self.url_input.trim().is_empty() {
                    VaultField::Password
                } else {
                    VaultField::SaveLocal
                }
            }
            VaultField::Password => VaultField::Url,
            VaultField::SaveLocal => VaultField::Password,
        };
    }

    pub fn focus_password(&mut self) {
        self.active_field = VaultField::Password;
    }

    /// Toggle the "Save local copy" checkbox. The checkbox is shown only when
    /// a remote URL is entered, so a blank URL keeps it off.
    pub fn toggle_save_local(&mut self) {
        if self.busy || self.url_input.trim().is_empty() {
            return;
        }
        self.save_local = !self.save_local;
        self.error = None;
    }

    fn active_text(&self) -> &str {
        match self.active_field {
            VaultField::Url => &self.url_input,
            VaultField::Password => &self.password_input,
            VaultField::SaveLocal => "",
        }
    }

    fn active_cursor(&self) -> usize {
        match self.active_field {
            VaultField::Url => self.url_cursor,
            VaultField::Password => self.password_cursor,
            VaultField::SaveLocal => 0,
        }
    }

    fn set_active_text_and_cursor(&mut self, text: String, cursor: usize) {
        match self.active_field {
            VaultField::Url => {
                self.url_input = text;
                self.url_cursor = cursor;
            }
            VaultField::Password => {
                self.password_input = text;
                self.password_cursor = cursor;
            }
            VaultField::SaveLocal => {}
        }
    }

    pub fn insert_char(&mut self, c: char) {
        if self.busy {
            return;
        }
        if self.active_field == VaultField::SaveLocal {
            if c == ' ' {
                self.toggle_save_local();
            }
            return;
        }
        let mut text = self.active_text().to_string();
        let mut cursor = self.active_cursor().min(text.len());
        text.insert(cursor, c);
        cursor += c.len_utf8();
        self.set_active_text_and_cursor(text, cursor);
        self.error = None;
    }

    /// Insert a pasted string into the active field. The dialog has single-line
    /// fields, so line breaks from wrapped clipboard text are dropped.
    pub fn paste(&mut self, pasted: &str) {
        if self.busy || self.active_field == VaultField::SaveLocal {
            return;
        }
        let pasted: String = pasted
            .chars()
            .filter(|c| *c != '\r' && *c != '\n')
            .collect();
        if pasted.is_empty() {
            return;
        }
        // A pasted full URL already carries the fixed prefix; keep only the
        // host/path so it does not appear twice. A pasted http:// URL is kept
        // as-is so the https-only validation reports it.
        let pasted = if self.active_field == VaultField::Url {
            strip_https_prefix(pasted.trim_start()).to_string()
        } else {
            pasted
        };
        let mut text = self.active_text().to_string();
        let mut cursor = self.active_cursor().min(text.len());
        text.insert_str(cursor, &pasted);
        cursor += pasted.len();
        self.set_active_text_and_cursor(text, cursor);
        self.error = None;
    }

    pub fn backspace(&mut self) {
        if self.busy || self.active_field == VaultField::SaveLocal {
            return;
        }
        let mut text = self.active_text().to_string();
        let mut cursor = self.active_cursor().min(text.len());
        if cursor > 0 {
            let prev = text[..cursor]
                .char_indices()
                .next_back()
                .map(|(i, _)| i)
                .unwrap_or(0);
            text.remove(prev);
            cursor = prev;
        }
        self.set_active_text_and_cursor(text, cursor);
        self.error = None;
    }

    pub fn delete_char(&mut self) {
        if self.busy || self.active_field == VaultField::SaveLocal {
            return;
        }
        let mut text = self.active_text().to_string();
        let cursor = self.active_cursor().min(text.len());
        if cursor < text.len() {
            text.remove(cursor);
        }
        self.set_active_text_and_cursor(text, cursor);
        self.error = None;
    }

    pub fn move_cursor_left(&mut self) {
        if self.busy || self.active_field == VaultField::SaveLocal {
            return;
        }
        let text = self.active_text().to_string();
        let mut cursor = self.active_cursor().min(text.len());
        if cursor > 0 {
            cursor = text[..cursor]
                .char_indices()
                .next_back()
                .map(|(i, _)| i)
                .unwrap_or(0);
        }
        self.set_active_text_and_cursor(text, cursor);
    }

    pub fn move_cursor_right(&mut self) {
        if self.busy || self.active_field == VaultField::SaveLocal {
            return;
        }
        let text = self.active_text().to_string();
        let mut cursor = self.active_cursor().min(text.len());
        if cursor < text.len() {
            cursor += text[cursor..]
                .char_indices()
                .nth(1)
                .map(|(i, _)| i)
                .unwrap_or_else(|| text.len() - cursor);
        }
        self.set_active_text_and_cursor(text, cursor);
    }

    pub fn move_cursor_home(&mut self) {
        if self.busy || self.active_field == VaultField::SaveLocal {
            return;
        }
        let text = self.active_text().to_string();
        self.set_active_text_and_cursor(text, 0);
    }

    pub fn move_cursor_end(&mut self) {
        if self.busy || self.active_field == VaultField::SaveLocal {
            return;
        }
        let text = self.active_text().to_string();
        let cursor = text.len();
        self.set_active_text_and_cursor(text, cursor);
    }

    /// Start fetching and unlocking the remote vault on a background thread.
    pub fn begin_unlock(&mut self) {
        if self.busy {
            return;
        }
        let password = zeroize::Zeroizing::new(self.password_input.clone());
        let url = self.url_input.trim().to_string();
        if url.is_empty() {
            self.error = Some("Enter the remote vault URL.".to_string());
            return;
        }
        let fetch_url = match vault::canonical_https_url(&url) {
            Ok(full) => full,
            Err(VaultError::InsecureUrl) => {
                self.error = Some(
                    "Only https:// vault URLs are allowed (the https:// prefix is fixed)."
                        .to_string(),
                );
                return;
            }
            Err(_) => {
                self.error = Some("Enter the vault host after https://.".to_string());
                return;
            }
        };
        let remembered_url = vault::Vault::strip_url_password(&fetch_url);
        let save_local_to = self.save_local.then(vault::default_vault_path);
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        self.busy = true;
        self.error = None;
        let password_was_empty = password.is_empty();
        std::thread::spawn(move || {
            let attempt = match vault::prepare_remote(&fetch_url, &password) {
                Ok(unlocked) => {
                    let source = unlocked.source().clone();
                    VaultAttempt::Unlocked {
                        unlocked: Box::new(unlocked),
                        remembered_url,
                        source,
                        save_local_to,
                    }
                }
                Err(err) => VaultAttempt::Failed(unlock_failure_message(&err, password_was_empty)),
            };
            let _ = tx.send(attempt);
        });
    }

    /// Poll the background unlock. Returns `Some` on success; failures are
    /// stored in `self.error` for display in the dialog.
    pub fn poll(&mut self) -> Option<VaultDialogOutcome> {
        let outcome = match self.rx.as_ref().map(|rx| rx.try_recv()) {
            Some(Ok(VaultAttempt::Unlocked {
                unlocked,
                remembered_url,
                source,
                save_local_to,
            })) => Some(VaultDialogOutcome::Unlocked {
                unlocked: *unlocked,
                remembered_url,
                source,
                save_local_to,
            }),
            Some(Ok(VaultAttempt::Failed(error))) => {
                self.busy = false;
                self.error = Some(error);
                None
            }
            Some(Err(TryRecvError::Empty)) => return None,
            Some(Err(TryRecvError::Disconnected)) => {
                self.busy = false;
                self.error = Some("Vault unlock failed unexpectedly.".to_string());
                self.rx = None;
                return None;
            }
            None => return None,
        };
        self.busy = false;
        self.rx = None;
        outcome
    }
}

/// Error text shown in the dialog when an unlock attempt fails. A blank
/// password with an auth failure usually means a paste did not land (for
/// example Ctrl+V over SSH, where the dialog reads the server clipboard).
fn unlock_failure_message(error: &VaultError, password_was_empty: bool) -> String {
    if password_was_empty && matches!(error, VaultError::Auth) {
        "No password was entered. Type the vault password or paste it with your terminal's paste shortcut (Ctrl+Shift+V or right-click). Ctrl+V in this dialog reads only the system clipboard of the machine running clawde."
            .to_string()
    } else {
        error.to_string()
    }
}

/// Mask every password character.
fn mask_password(value: &str) -> String {
    "\u{2022}".repeat(value.chars().count())
}

/// Strip a leading `https://` prefix (case-insensitive), if present.
fn strip_https_prefix(value: &str) -> &str {
    if value.len() >= HTTPS_PREFIX.len()
        && value.is_char_boundary(HTTPS_PREFIX.len())
        && value[..HTTPS_PREFIX.len()].eq_ignore_ascii_case(HTTPS_PREFIX)
    {
        &value[HTTPS_PREFIX.len()..]
    } else {
        value
    }
}

/// Strip a leading scheme for display inside the fixed-prefix field. A stored
/// `http://` value is shown as its host so the enforced https:// scheme is the
/// only one this dialog can submit.
fn strip_display_scheme(value: &str) -> &str {
    let stripped = strip_https_prefix(value);
    if stripped.len() != value.len() {
        return stripped;
    }
    if value.len() >= 7 && value.is_char_boundary(7) && value[..7].eq_ignore_ascii_case("http://") {
        &value[7..]
    } else {
        value
    }
}

/// Fixed suffix shown after the editable URL text. Only bare DuckDNS site
/// names expand; custom hosts/paths are already complete and must not display
/// a misleading suffix.
fn display_url_suffix(input: &str) -> &'static str {
    let trimmed = input.trim().trim_start_matches('/');
    if trimmed.is_empty() {
        return URL_SUFFIX;
    }
    let hostpart = match trimmed.rsplit_once('@') {
        Some((u, h)) if !u.is_empty() && !h.is_empty() && !h.contains('@') => {
            h.trim_start_matches('/')
        }
        _ => trimmed,
    };
    if hostpart.is_empty() {
        return "";
    }
    if !hostpart.contains('/') && !hostpart.contains('.') && !hostpart.contains(':') {
        URL_SUFFIX
    } else if !hostpart.contains('/') && hostpart.to_ascii_lowercase().ends_with(".duckdns.org") {
        "/clawde/vault.json"
    } else {
        ""
    }
}

/// Append one `Line` per wrapped row of a field value, drawing a block cursor
/// on the insertion row when the field is active.
fn push_wrapped_field(
    lines: &mut Vec<Line<'static>>,
    layout: &WrappedInput,
    style: Style,
    active: bool,
    cursor_fg: Color,
) {
    for (i, line_text) in layout.lines.iter().enumerate() {
        let mut spans = vec![Span::styled(" ", style)];
        if active && i == layout.cursor_row {
            let (before, after) = split_at_display_col(line_text, layout.cursor_col);
            if !before.is_empty() {
                spans.push(Span::styled(before, style));
            }
            spans.push(Span::styled(
                "\u{2588}".to_string(),
                Style::default().fg(cursor_fg),
            ));
            if !after.is_empty() {
                spans.push(Span::styled(after, style));
            }
        } else {
            spans.push(Span::styled(line_text.clone(), style));
        }
        lines.push(Line::from(spans));
    }
}

/// Render the `/password` vault dialog in the standard TUI modal style:
/// dark overlay, borderless panel, accent title, labelled fields, footer hints.
pub fn render_vault_dialog(
    frame: &mut Frame,
    state: &VaultDialogState,
    vim_enabled: bool,
    area: Rect,
) {
    if !state.visible {
        return;
    }

    let pink = CLAWDE_ACCENT;
    let dim = Color::Rgb(90, 90, 90);
    let muted = Color::Rgb(180, 180, 180);
    let error_red = Color::Rgb(224, 108, 108);
    let dialog_bg = CLAWDE_PANEL_BG;

    render_dark_overlay(frame, area);

    let width = 72u16.min(area.width.saturating_sub(4));
    let inner_w = width.saturating_sub(2);
    let wrap_w = inner_w.saturating_sub(1).max(1) as usize;

    let mut lines: Vec<Line<'static>> = Vec::new();

    // Title row: accent name on the left, hint on the right.
    let title_text = "Credential Vault";
    let right_hint = if state.busy { "esc cancel " } else { "esc " };
    let title_pad = inner_w
        .saturating_sub(title_text.len() as u16)
        .saturating_sub(right_hint.len() as u16 + 1) as usize;
    lines.push(Line::from(vec![
        Span::styled(
            format!(" {}", title_text),
            Style::default().fg(pink).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("{:>width$}", right_hint, width = title_pad),
            Style::default().fg(dim),
        ),
    ]));
    lines.push(Line::from(""));

    // --- URL field (fixed https:// prefix + editable host/path) ------------
    let url_active = state.active_field == VaultField::Url;
    lines.push(Line::from(vec![Span::styled(
        " Vault URL",
        Style::default().fg(muted),
    )]));
    let url_display = if state.url_input.is_empty() {
        "_______".to_string()
    } else {
        state.url_input.clone()
    };
    let url_char_cursor = if state.url_input.is_empty() {
        0
    } else {
        state.url_input[..state.url_cursor.min(state.url_input.len())]
            .chars()
            .count()
    };
    let url_byte_cursor = if state.url_input.is_empty() {
        0
    } else {
        byte_offset_of_char(&url_display, url_char_cursor)
    };
    let url_style = if state.url_input.is_empty() {
        Style::default().fg(dim)
    } else if url_active {
        Style::default()
            .fg(Color::White)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::White)
    };
    // The fixed prefix and applicable suffix are drawn outside the editable
    // text: the cursor and typed characters sit in the slot between them.
    let url_suffix = display_url_suffix(&state.url_input);
    let editable_w = wrap_w
        .saturating_sub(HTTPS_PREFIX.len())
        .saturating_sub(url_suffix.len())
        .max(1);
    let url_layout = WrappedInput::layout(&url_display, url_byte_cursor, editable_w);
    let prefix_style = Style::default().fg(pink).add_modifier(Modifier::BOLD);
    let suffix_style = Style::default().fg(dim);
    for (i, line_text) in url_layout.lines.iter().enumerate() {
        let mut spans = vec![Span::styled(" ", url_style)];
        if i == 0 {
            spans.push(Span::styled(HTTPS_PREFIX.to_string(), prefix_style));
        } else {
            spans.push(Span::styled(
                " ".repeat(HTTPS_PREFIX.len()),
                Style::default(),
            ));
        }
        if url_active && i == url_layout.cursor_row {
            let (before, after) = split_at_display_col(line_text, url_layout.cursor_col);
            if !before.is_empty() {
                spans.push(Span::styled(before, url_style));
            }
            spans.push(Span::styled(
                "\u{2588}".to_string(),
                Style::default().fg(pink),
            ));
            if !after.is_empty() {
                spans.push(Span::styled(after, url_style));
            }
        } else {
            spans.push(Span::styled(line_text.clone(), url_style));
        }
        if i == 0 && !url_suffix.is_empty() {
            spans.push(Span::styled(url_suffix.to_string(), suffix_style));
        } else if i > 0 {
            spans.push(Span::styled(" ".repeat(url_suffix.len()), Style::default()));
        }
        lines.push(Line::from(spans));
    }

    let source_hint = if state.url_input.trim().is_empty() {
        format!(
            " enter a remote vault site; local vault {} is loaded automatically with auth.json",
            state.local_vault_path
        )
    } else if state.save_local {
        format!(
            " remote vault: fetched over HTTPS, saved to {} and synced to every existing auth.json/vault.json copy",
            state.local_vault_path
        )
    } else {
        format!(
            " remote vault: fetched over HTTPS and synced to every existing auth.json/vault.json copy; check Save local copy to also create {}",
            state.local_vault_path
        )
    };
    for line_text in WrappedInput::layout(&source_hint, 0, wrap_w).lines {
        lines.push(Line::from(Span::styled(
            line_text,
            Style::default().fg(dim),
        )));
    }

    lines.push(Line::from(""));

    // --- Password field (always masked) ------------------------------------
    let pass_active = state.active_field == VaultField::Password;
    lines.push(Line::from(Span::styled(
        " Vault Password",
        Style::default().fg(muted),
    )));
    let masked = if state.password_input.is_empty() {
        "enter password (blank if none)".to_string()
    } else {
        mask_password(&state.password_input)
    };
    let pass_char_index = state.password_input
        [..state.password_cursor.min(state.password_input.len())]
        .chars()
        .count();
    let pass_cursor = if state.password_input.is_empty() {
        0
    } else {
        byte_offset_of_char(&masked, pass_char_index)
    };
    let pass_style = if state.password_input.is_empty() {
        Style::default().fg(dim)
    } else if pass_active {
        Style::default()
            .fg(Color::White)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::White)
    };
    let pass_layout = WrappedInput::layout(&masked, pass_cursor, wrap_w);
    push_wrapped_field(&mut lines, &pass_layout, pass_style, pass_active, pink);

    // --- Save-local checkbox (remote unlocks only) --------------------------
    if !state.url_input.trim().is_empty() {
        let save_active = state.active_field == VaultField::SaveLocal;
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            " Save local copy",
            Style::default().fg(muted),
        )));
        let mark = if state.save_local { "[x]" } else { "[ ]" };
        let mark_style = if state.save_local {
            Style::default().fg(pink).add_modifier(Modifier::BOLD)
        } else if save_active {
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(muted)
        };
        let label = if state.local_vault_exists {
            format!(
                "sync with existing local vault at {} (used automatically with auth.json)",
                state.local_vault_path
            )
        } else {
            format!(
                "save local vault to {} (used automatically with auth.json)",
                state.local_vault_path
            )
        };
        let indent = mark.len() + 1;
        let label_w = wrap_w.saturating_sub(indent).max(1);
        for (i, line_text) in WrappedInput::layout(&label, 0, label_w)
            .lines
            .iter()
            .enumerate()
        {
            let mut spans = vec![Span::styled(" ", Style::default())];
            if i == 0 {
                spans.push(Span::styled(mark.to_string(), mark_style));
                spans.push(Span::styled(" ", Style::default()));
            } else {
                spans.push(Span::styled(" ".repeat(indent), Style::default()));
            }
            spans.push(Span::styled(
                line_text.clone(),
                Style::default().fg(if save_active { Color::White } else { muted }),
            ));
            lines.push(Line::from(spans));
        }
    }

    if let Some(error) = &state.error {
        lines.push(Line::from(""));
        for line_text in WrappedInput::layout(error, 0, wrap_w).lines {
            lines.push(Line::from(Span::styled(
                format!(" {}", line_text),
                Style::default().fg(error_red),
            )));
        }
    }

    lines.push(Line::from(""));

    // --- Footer hints ------------------------------------------------------
    let mut hint_spans = if state.busy {
        vec![
            Span::styled(" unlocking...", Style::default().fg(dim)),
            Span::styled("   esc", Style::default().fg(dim)),
            Span::styled(" cancel", Style::default().fg(dim)),
        ]
    } else {
        let enter_hint = match state.active_field {
            VaultField::Url => " next field",
            VaultField::Password | VaultField::SaveLocal => " unlock",
        };
        let mut spans = vec![
            Span::styled(" tab", Style::default().fg(dim)),
            Span::styled(" switch field", Style::default().fg(dim)),
            Span::styled("   enter", Style::default().fg(dim)),
            Span::styled(enter_hint, Style::default().fg(dim)),
        ];
        if state.active_field == VaultField::SaveLocal {
            spans.push(Span::styled("   space", Style::default().fg(dim)));
            spans.push(Span::styled(" toggle", Style::default().fg(dim)));
        } else {
            spans.push(Span::styled(
                "   type or paste from terminal",
                Style::default().fg(dim),
            ));
        }
        spans
    };
    if vim_enabled && state.vim_search.insert && !state.busy {
        hint_spans.push(Span::styled(
            "   -- INSERT --",
            Style::default().fg(dim).add_modifier(Modifier::BOLD),
        ));
    }
    lines.push(Line::from(hint_spans));

    let height = (lines.len() as u16 + 2)
        .min(area.height.saturating_sub(2))
        .max(12);
    let dialog_area = centered_rect(width, height, area);
    state.last_rect.set(dialog_area);

    render_dialog_bg(frame, dialog_area);

    let inner = Rect {
        x: dialog_area.x + 1,
        y: dialog_area.y + 1,
        width: dialog_area.width.saturating_sub(2),
        height: dialog_area.height.saturating_sub(2),
    };
    let para = Paragraph::new(lines).bg(dialog_bg);
    frame.render_widget(para, inner);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_prefills_remembered_url_and_clears_password() {
        let mut state = VaultDialogState::new();
        state.open(" https://vault.example/v.json ");
        assert!(state.visible);
        assert_eq!(state.url_input, "vault.example/v.json");
        assert_eq!(state.url_cursor, state.url_input.len());
        assert!(state.password_input.is_empty());
        assert_eq!(state.active_field, VaultField::Url);
        assert!(!state.local_vault_path.is_empty());
        state.focus_password();
        state.insert_char('x');
        state.close();
        assert!(!state.visible);
        assert!(state.url_input.is_empty());
        assert!(state.password_input.is_empty());
    }

    #[test]
    fn tab_switches_fields_and_edits_target_the_active_one() {
        let mut state = VaultDialogState::new();
        state.open("");
        state.insert_char('/');
        state.focus_next_field();
        for c in "secret".chars() {
            state.insert_char(c);
        }
        assert_eq!(state.url_input, "/");
        assert_eq!(state.password_input, "secret");
        state.backspace();
        assert_eq!(state.password_input, "secre");
        state.move_cursor_home();
        state.insert_char('X');
        assert_eq!(state.password_input, "Xsecre");
        state.focus_next_field();
        assert_eq!(state.active_field, VaultField::SaveLocal);
        state.focus_next_field();
        assert_eq!(state.active_field, VaultField::Url);
    }

    #[test]
    fn reverse_focus_walks_fields_backwards_and_skips_hidden_checkbox() {
        let mut state = VaultDialogState::new();
        state.open("");
        assert_eq!(state.active_field, VaultField::Url);
        state.focus_prev_field();
        assert_eq!(state.active_field, VaultField::Password);
        state.focus_prev_field();
        assert_eq!(state.active_field, VaultField::Url);

        state.open("vault.example/v.json");
        state.focus_prev_field();
        assert_eq!(state.active_field, VaultField::SaveLocal);
        state.focus_prev_field();
        assert_eq!(state.active_field, VaultField::Password);
        state.focus_prev_field();
        assert_eq!(state.active_field, VaultField::Url);
    }

    #[test]
    fn begin_unlock_allows_empty_password_and_rejects_insecure_url() {
        let mut state = VaultDialogState::new();
        state.open("");
        state.begin_unlock();
        assert!(state.error.as_deref().unwrap_or("").contains("URL"));
        assert!(!state.busy);

        state.url_input = "http://vault.example/v.json".to_string();
        state.begin_unlock();
        assert!(state.error.as_deref().unwrap_or("").contains("https://"));
        assert!(!state.busy);
    }

    #[test]
    fn mask_password_hides_every_character() {
        assert_eq!(mask_password("abcd"), "\u{2022}\u{2022}\u{2022}\u{2022}");
    }

    #[test]
    fn unlock_failure_message_explains_blank_password() {
        let blank = unlock_failure_message(&VaultError::Auth, true);
        assert!(blank.contains("No password was entered"), "{blank}");
        assert!(blank.contains("Ctrl+Shift+V"), "{blank}");

        let wrong = unlock_failure_message(&VaultError::Auth, false);
        assert_eq!(wrong, VaultError::Auth.to_string());
    }

    #[test]
    fn paste_strips_line_breaks_into_the_active_field() {
        let mut state = VaultDialogState::new();
        state.open("");
        state.paste("https://vault.example/v.json\r\n");
        assert_eq!(state.url_input, "vault.example/v.json");
        state.focus_password();
        state.paste("pass\r\nword");
        assert_eq!(state.password_input, "password");
    }

    #[test]
    fn open_shows_only_host_path_for_any_stored_scheme() {
        let mut state = VaultDialogState::new();
        state.open("http://vault.example/v.json");
        assert_eq!(state.url_input, "vault.example/v.json");
        state.open("vault.example/v.json");
        assert_eq!(state.url_input, "vault.example/v.json");
        assert_eq!(strip_https_prefix("HTTPS://host/path"), "host/path");
        assert_eq!(strip_https_prefix("host/path"), "host/path");
    }

    #[test]
    fn save_local_checkbox_requires_a_remote_url_and_resets_on_close() {
        let mut state = VaultDialogState::new();
        state.open("");
        state.focus_password();
        state.focus_next_field();
        assert_eq!(state.active_field, VaultField::Url);
        state.toggle_save_local();
        assert!(!state.save_local);

        state.open("vault.example/v.json");
        state.focus_password();
        state.focus_next_field();
        assert_eq!(state.active_field, VaultField::SaveLocal);
        state.insert_char(' ');
        assert!(state.save_local);
        state.insert_char('x');
        assert!(
            state.save_local,
            "typing on the checkbox must not edit a field"
        );
        assert!(state.password_input.is_empty());
        assert_eq!(state.url_input, "vault.example/v.json");
        state.focus_next_field();
        assert_eq!(state.active_field, VaultField::Url);
        state.close();
        assert!(!state.save_local);
    }

    #[test]
    fn busy_state_ignores_edits_and_close_cancels() {
        let mut state = VaultDialogState::new();
        state.open("https://vault.example/v.json");
        state.focus_password();
        state.insert_char('a');
        state.busy = true;
        state.insert_char('b');
        state.paste("c");
        state.backspace();
        state.move_cursor_home();
        assert_eq!(state.password_input, "a");
        state.close();
        assert!(!state.visible);
        assert!(!state.busy);
        assert!(state.password_input.is_empty());
    }

    #[test]
    fn display_url_suffix_only_applies_to_bare_or_duckdns_hosts() {
        assert_eq!(display_url_suffix("cathead"), URL_SUFFIX);
        assert_eq!(display_url_suffix("user@cathead"), URL_SUFFIX);
        assert_eq!(
            display_url_suffix("cathead.duckdns.org"),
            "/clawde/vault.json"
        );
        assert_eq!(display_url_suffix("vault.example/vault.json"), "");
        assert_eq!(display_url_suffix("https://vault.example/v.json"), "");
    }

    #[test]
    fn poll_returns_the_local_save_target_without_writing_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let source = dir.path().join("source.json");
        std::fs::write(
            &source,
            r#"{"credentials":{"deepseek":{"type":"api","key":"sk-test-12345678"}}}"#,
        )
        .unwrap();
        let unlocked = vault::prepare_local(&source).expect("prepare");
        let target = dir.path().join("vault.json");
        let (tx, rx) = mpsc::channel();
        tx.send(VaultAttempt::Unlocked {
            unlocked: Box::new(unlocked),
            remembered_url: "https://vault.example/vault.json".to_string(),
            source: VaultSource::Remote("https://vault.example/vault.json".to_string()),
            save_local_to: Some(target.clone()),
        })
        .unwrap();
        let mut state = VaultDialogState::new();
        state.open("vault.example/vault.json");
        state.rx = Some(rx);
        state.busy = true;

        let Some(VaultDialogOutcome::Unlocked { save_local_to, .. }) = state.poll() else {
            panic!("expected unlock outcome");
        };
        assert_eq!(save_local_to, Some(target.clone()));
        assert!(
            !target.exists(),
            "the dialog must not write the local vault before the app accepts the result"
        );
    }
}
