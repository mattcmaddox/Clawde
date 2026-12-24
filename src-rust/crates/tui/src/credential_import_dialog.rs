// credential_import_dialog.rs — the "import key from file" popup opened from
// `/keys`. It owns only the path buffer and the last error; reading and
// parsing the file lives in `AuthStore::read_opencode_credential_file`, and
// storing the key is the App's job (it goes through the same persistence
// path as the `/keys` editor).

use std::cell::Cell;

use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use ratatui::Frame;

#[derive(Debug, Default)]
pub struct CredentialImportState {
    pub visible: bool,
    pub path: String,
    /// Byte cursor into `path` (supports mid-string editing).
    pub cursor: usize,
    pub error: Option<String>,
    /// Area used by this dialog in the last render (click-outside detection).
    pub last_rect: Cell<Rect>,
}

impl CredentialImportState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn open(&mut self) {
        self.visible = true;
        self.path.clear();
        self.cursor = 0;
        self.error = None;
    }

    pub fn close(&mut self) {
        self.visible = false;
        self.path.clear();
        self.cursor = 0;
        self.error = None;
    }

    /// Clamp the byte cursor to the current buffer on a char boundary.
    fn clamped_cursor(&self) -> usize {
        let mut cursor = self.cursor.min(self.path.len());
        while cursor > 0 && !self.path.is_char_boundary(cursor) {
            cursor -= 1;
        }
        cursor
    }

    pub fn insert_char(&mut self, c: char) {
        let mut cursor = self.clamped_cursor();
        self.path.insert(cursor, c);
        cursor += c.len_utf8();
        self.cursor = cursor;
        self.error = None;
    }

    pub fn backspace(&mut self) {
        let cursor = self.clamped_cursor();
        if cursor > 0 {
            let prev = self.path[..cursor]
                .char_indices()
                .next_back()
                .map(|(i, _)| i)
                .unwrap_or(0);
            self.path.remove(prev);
            self.cursor = prev;
        }
        self.error = None;
    }

    pub fn delete_char(&mut self) {
        let cursor = self.clamped_cursor();
        if cursor < self.path.len() {
            self.path.remove(cursor);
        }
        self.cursor = cursor;
        self.error = None;
    }

    pub fn move_cursor_left(&mut self) {
        let mut cursor = self.clamped_cursor();
        if cursor > 0 {
            cursor = self.path[..cursor]
                .char_indices()
                .next_back()
                .map(|(i, _)| i)
                .unwrap_or(0);
        }
        self.cursor = cursor;
    }

    pub fn move_cursor_right(&mut self) {
        let mut cursor = self.clamped_cursor();
        if cursor < self.path.len() {
            cursor += self.path[cursor..]
                .char_indices()
                .nth(1)
                .map(|(i, _)| i)
                .unwrap_or(self.path.len() - cursor);
        }
        self.cursor = cursor;
    }

    pub fn move_cursor_home(&mut self) {
        self.cursor = 0;
    }

    pub fn move_cursor_end(&mut self) {
        self.cursor = self.path.len();
    }

    /// Paste a clipboard path at the cursor. Only the first non-blank line is
    /// taken, so a trailing newline from the clipboard does not end up in the
    /// path.
    pub fn paste(&mut self, text: &str) {
        if let Some(line) = text.lines().map(str::trim).find(|l| !l.is_empty()) {
            let mut cursor = self.clamped_cursor();
            self.path.insert_str(cursor, line);
            cursor += line.len();
            self.cursor = cursor;
            self.error = None;
        }
    }

    /// The typed path with a leading `~/` expanded to the home directory, or
    /// `None` when the buffer is blank.
    pub fn resolved_path(&self) -> Option<std::path::PathBuf> {
        let trimmed = self.path.trim();
        if trimmed.is_empty() {
            return None;
        }
        match trimmed.strip_prefix("~/") {
            Some(rest) => dirs::home_dir().map(|home| home.join(rest)),
            None => Some(std::path::PathBuf::from(trimmed)),
        }
    }
}

/// Render the import popup centered over `area`.
pub fn render_credential_import(frame: &mut Frame, state: &CredentialImportState, area: Rect) {
    if !state.visible {
        return;
    }
    let width = area.width.min(78);
    let height = area.height.min(9);
    let popup = Rect {
        x: area.x + (area.width.saturating_sub(width)) / 2,
        y: area.y + (area.height.saturating_sub(height)) / 2,
        width,
        height,
    };
    state.last_rect.set(popup);
    crate::overlays::render_dark_overlay(frame, area);
    frame.render_widget(Clear, popup);

    let block = Block::default()
        .borders(Borders::ALL)
        .title(" Import OpenCode key from file ");
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
        ])
        .split(inner);

    frame.render_widget(
        Paragraph::new(Line::styled(
            "Path to an auth.json, .env, or text file holding an oc_sk_ key",
            Style::default().fg(Color::Rgb(90, 90, 90)),
        )),
        rows[0],
    );
    let mut cursor = state.cursor.min(state.path.len());
    while cursor > 0 && !state.path.is_char_boundary(cursor) {
        cursor -= 1;
    }
    let (before, after) = state.path.split_at(cursor);
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::raw("> "),
            Span::raw(before),
            Span::styled("\u{2588}", Style::default().fg(Color::Rgb(200, 200, 200))),
            Span::raw(after),
        ])),
        rows[1],
    );
    let (text, color) = match &state.error {
        Some(err) => (err.as_str(), Color::Red),
        None => (
            "enter import · esc cancel · ctrl+v paste",
            Color::Rgb(90, 90, 90),
        ),
    };
    frame.render_widget(
        Paragraph::new(Line::styled(text, Style::default().fg(color))).alignment(Alignment::Left),
        rows[2],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_edits_the_path_and_clears_errors() {
        let mut s = CredentialImportState::new();
        s.open();
        s.insert_char('a');
        s.error = Some("bad".into());
        s.insert_char('b');
        assert_eq!(s.path, "ab");
        assert_eq!(s.error, None, "typing clears the previous error");
        s.backspace();
        assert_eq!(s.path, "a");
    }

    #[test]
    fn cursor_editing_inserts_and_deletes_mid_path() {
        let mut s = CredentialImportState::new();
        s.open();
        for c in "/tmp/k.env".chars() {
            s.insert_char(c);
        }
        s.move_cursor_home();
        s.move_cursor_right();
        s.insert_char('X');
        assert_eq!(s.path, "/Xtmp/k.env");
        assert_eq!(s.cursor, 2);
        s.delete_char();
        assert_eq!(s.path, "/Xmp/k.env");
        s.backspace();
        assert_eq!(s.path, "/mp/k.env");
        s.move_cursor_end();
        s.backspace();
        assert_eq!(s.path, "/mp/k.en");
        s.move_cursor_end();
        assert_eq!(s.cursor, s.path.len());
    }

    #[test]
    fn paste_takes_the_first_non_blank_line_only() {
        let mut s = CredentialImportState::new();
        s.open();
        s.paste("  /tmp/key.env \n/other\n");
        assert_eq!(s.path, "/tmp/key.env");
    }

    #[test]
    fn blank_path_resolves_to_none() {
        let mut s = CredentialImportState::new();
        s.open();
        s.path = "   ".into();
        assert_eq!(s.resolved_path(), None);
    }

    #[test]
    fn close_resets_the_buffer() {
        let mut s = CredentialImportState::new();
        s.open();
        s.insert_char('x');
        s.close();
        assert!(!s.visible);
        assert!(s.path.is_empty());
    }
}
