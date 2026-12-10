// editors.rs — modal in-TUI text editors for AGENTS.md and skill markdown.
//
// One buffer backs both editors: [`TextEditor`] owns the file contents, the
// cursor, the undo/redo stacks, the find bar, the yank buffer and the
// dirty/notice state. `App` holds two of them (`agents_editor`,
// `skills_editor`) so `/edit-agents` and `/edit-skill <name>` open the same
// widget on different files.
//
// Command chords (save, undo/redo, find, close, line operations) resolve
// through the configurable `KeyContext::TextEditor` table. Literal typing,
// pasted text and cursor movement stay local: text entry must never be
// remappable.
//
// Keys (defaults): arrows / Home / End / PgUp / PgDn move · Enter newline ·
// Tab 4 spaces · Backspace/Delete edit · Ctrl+Z undo · Ctrl+R redo · Ctrl+Y
// yank line · Ctrl+P paste line · Ctrl+K delete line · Ctrl+F find · Ctrl+S
// save · Esc close (twice when there are unsaved changes).

use std::path::{Path, PathBuf};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Widget};
use ratatui::Frame;

use crate::overlays::{
    centered_rect, render_dark_overlay_buf, render_dialog_bg_buf, CLAWDE_ACCENT, CLAWDE_MUTED,
    CLAWDE_PANEL_BORDER, CLAWDE_TEXT,
};

/// Rows moved by PgUp / PgDn.
const PAGE_ROWS: usize = 10;
/// Spaces inserted by Tab (and by a pasted tab).
const TAB_SPACES: &str = "    ";
/// Maximum number of undo and redo snapshots kept in memory.
const MAX_UNDO: usize = 100;
/// Background of the match Enter last jumped to, so it stands out from the
/// other matches highlighted with [`CLAWDE_ACCENT`].
const FIND_CURRENT_BG: Color = Color::Rgb(250, 190, 60);
/// Hint shown along the bottom row of the dialog.
const HINT: &str =
    "Ctrl+S save · Ctrl+Z undo · Ctrl+R redo · Ctrl+V paste · Ctrl+F find · Esc close";

/// What the caller (the `App` key handler) should do after a key press.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditorAction {
    /// Nothing happened that the app needs to react to.
    None,
    /// The buffer was written back to its file.
    Saved(PathBuf),
    /// The save failed; the string is user-facing and already shown in the
    /// dialog's notice row.
    Error(String),
}

/// Tone of the message rendered in the dialog footer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NoticeKind {
    #[default]
    Info,
    Warning,
    Error,
}

/// One undo step: the buffer and cursor as they were before an edit.
#[derive(Debug, Clone)]
struct Snapshot {
    lines: Vec<String>,
    cursor_row: usize,
    cursor_col: usize,
}

/// A file buffer rendered as a centred modal dialog.
#[derive(Debug, Clone, Default)]
pub struct TextEditor {
    /// Whether the modal is on screen and intercepting keys.
    pub visible: bool,
    /// Fallback title used before a file is opened.
    pub title: String,
    /// File being edited. `None` until [`TextEditor::open`] succeeds.
    pub file_path: Option<PathBuf>,
    /// One entry per line; never empty while visible.
    pub lines: Vec<String>,
    pub cursor_row: usize,
    /// Cursor column measured in characters, not bytes.
    pub cursor_col: usize,
    pub dirty: bool,
    /// Transient message shown in the footer (save result, error, hint).
    pub notice: Option<String>,
    /// Tone used when rendering `notice`.
    pub notice_kind: NoticeKind,
    /// Buffer contents as last read from or written to disk.
    baseline: Vec<String>,
    /// Undo history, oldest first, capped at [`MAX_UNDO`].
    undo_stack: Vec<Snapshot>,
    /// Redo history, oldest first. Cleared by the next edit.
    redo_stack: Vec<Snapshot>,
    /// True while consecutive single-character inserts share one undo step.
    char_run: bool,
    /// Last line cut with Ctrl+Y (line mode only).
    yanked: Option<String>,
    /// Set after an Esc that would have discarded unsaved changes.
    confirm_discard: bool,
    /// Whether the find bar at the bottom of the dialog has focus.
    find_active: bool,
    /// Find query; typing edits this instead of the buffer while active.
    find_query: String,
    /// Case-insensitive match positions as `(row, char_col)`.
    find_matches: Vec<(usize, usize)>,
    /// Index into `find_matches` of the match Enter last jumped to.
    find_current: Option<usize>,
}

impl TextEditor {
    /// Create a closed editor with the given dialog title.
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            ..Self::default()
        }
    }

    /// Load `path` into the buffer and show the dialog. A missing file opens an
    /// empty buffer that the first save creates.
    pub fn open(&mut self, path: &Path) -> std::io::Result<()> {
        let content = match std::fs::read_to_string(path) {
            Ok(content) => content,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(err) => return Err(err),
        };
        self.lines = content.lines().map(str::to_string).collect();
        if self.lines.is_empty() {
            self.lines.push(String::new());
        }
        self.baseline = self.lines.clone();
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.char_run = false;
        self.file_path = Some(path.to_path_buf());
        self.cursor_row = 0;
        self.cursor_col = 0;
        self.dirty = false;
        self.notice = None;
        self.notice_kind = NoticeKind::Info;
        self.confirm_discard = false;
        self.find_active = false;
        self.find_query.clear();
        self.find_matches.clear();
        self.find_current = None;
        self.visible = true;
        Ok(())
    }

    pub fn close(&mut self) {
        self.visible = false;
        self.confirm_discard = false;
        self.char_run = false;
        self.find_active = false;
    }

    /// Write the buffer to `file_path`, creating parent directories as needed.
    pub fn save(&mut self) -> EditorAction {
        let Some(path) = self.file_path.clone() else {
            let msg = "No file open — nothing to save.".to_string();
            self.set_notice(NoticeKind::Error, msg.clone());
            return EditorAction::Error(msg);
        };

        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                if let Err(err) = std::fs::create_dir_all(parent) {
                    let msg = format!("Cannot create {}: {err}", parent.display());
                    self.set_notice(NoticeKind::Error, msg.clone());
                    return EditorAction::Error(msg);
                }
            }
        }

        // A single empty line is an empty file, not a stray newline.
        let content = if self.lines.len() == 1 && self.lines[0].is_empty() {
            String::new()
        } else {
            let mut content = self.lines.join("\n");
            content.push('\n');
            content
        };

        match std::fs::write(&path, content) {
            Ok(()) => {
                self.baseline = self.lines.clone();
                self.dirty = false;
                self.confirm_discard = false;
                self.char_run = false;
                self.set_notice(NoticeKind::Info, format!("Saved {}", path.display()));
                EditorAction::Saved(path)
            }
            Err(err) => {
                let msg = format!("Save failed: {err}");
                self.set_notice(NoticeKind::Error, msg.clone());
                EditorAction::Error(msg)
            }
        }
    }

    /// Handle a bound action from `KeyContext::TextEditor`. Returns `None` for
    /// actions this editor does not own, so the caller can fall back to literal
    /// key handling.
    pub fn handle_action(&mut self, action: &str) -> Option<EditorAction> {
        match action {
            "editorSave" => Some(self.save()),
            "editorUndo" => {
                self.undo();
                Some(EditorAction::None)
            }
            "editorRedo" => {
                self.redo();
                Some(EditorAction::None)
            }
            "editorFind" => {
                self.find_active = true;
                self.char_run = false;
                self.refresh_find();
                Some(EditorAction::None)
            }
            "editorClose" => {
                if self.find_active {
                    self.find_active = false;
                    self.find_current = None;
                } else {
                    self.request_close();
                }
                Some(EditorAction::None)
            }
            "editorYankLine" => {
                self.yank_line();
                Some(EditorAction::None)
            }
            "editorPasteLine" => {
                self.paste_line();
                Some(EditorAction::None)
            }
            "editorDeleteLine" => {
                self.delete_line();
                Some(EditorAction::None)
            }
            "editorLineStart" => {
                self.cursor_col = 0;
                self.char_run = false;
                Some(EditorAction::None)
            }
            "editorLineEnd" => {
                self.cursor_col = self.line_len();
                self.char_run = false;
                Some(EditorAction::None)
            }
            _ => None,
        }
    }

    /// Handle one literal key press: text entry and cursor movement. While the
    /// find bar is open it owns text entry and Enter.
    pub fn handle_key(&mut self, key: KeyEvent) -> EditorAction {
        if !self.visible {
            return EditorAction::None;
        }

        // Ctrl/Alt chords are handled by `handle_action`; a bare character with
        // either modifier must never be inserted as text.
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return EditorAction::None;
        }

        if self.find_active {
            match key.code {
                KeyCode::Enter => self.find_next(!key.modifiers.contains(KeyModifiers::SHIFT)),
                KeyCode::BackTab => self.find_next(false),
                KeyCode::Backspace => {
                    self.find_query.pop();
                    self.refresh_find();
                }
                KeyCode::Char(ch) => {
                    self.find_query.push(ch);
                    self.refresh_find();
                }
                _ => {}
            }
            return EditorAction::None;
        }

        match key.code {
            KeyCode::Enter => self.insert_newline(),
            KeyCode::Tab => {
                for ch in TAB_SPACES.chars() {
                    self.insert_char(ch);
                }
            }
            KeyCode::Backspace => self.backspace(),
            KeyCode::Delete => self.delete_forward(),
            KeyCode::Left => {
                if self.cursor_col > 0 {
                    self.cursor_col -= 1;
                } else if self.cursor_row > 0 {
                    self.cursor_row -= 1;
                    self.cursor_col = self.line_len();
                }
                self.char_run = false;
            }
            KeyCode::Right => {
                if self.cursor_col < self.line_len() {
                    self.cursor_col += 1;
                } else if self.cursor_row + 1 < self.lines.len() {
                    self.cursor_row += 1;
                    self.cursor_col = 0;
                }
                self.char_run = false;
            }
            KeyCode::Up => {
                self.cursor_row = self.cursor_row.saturating_sub(1);
                self.clamp_col();
                self.char_run = false;
            }
            KeyCode::Down => {
                if self.cursor_row + 1 < self.lines.len() {
                    self.cursor_row += 1;
                }
                self.clamp_col();
                self.char_run = false;
            }
            KeyCode::Home => {
                self.cursor_col = 0;
                self.char_run = false;
            }
            KeyCode::End => {
                self.cursor_col = self.line_len();
                self.char_run = false;
            }
            KeyCode::PageUp => {
                self.cursor_row = self.cursor_row.saturating_sub(PAGE_ROWS);
                self.clamp_col();
                self.char_run = false;
            }
            KeyCode::PageDown => {
                self.cursor_row =
                    (self.cursor_row + PAGE_ROWS).min(self.lines.len().saturating_sub(1));
                self.clamp_col();
                self.char_run = false;
            }
            KeyCode::Char(ch) => self.insert_char(ch),
            _ => {}
        }

        EditorAction::None
    }

    /// Insert bracketed-paste text at the cursor as one undo step. Tabs are
    /// expanded like the Tab key and CRLF/CR endings are normalised, so a paste
    /// behaves exactly like typing the same text.
    pub fn insert_text(&mut self, text: &str) {
        if !self.visible || text.is_empty() {
            return;
        }
        let normalized = text
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .replace('\t', TAB_SPACES);
        let mut parts = normalized.split('\n');
        let Some(first) = parts.next() else {
            return;
        };
        self.begin_edit(false);
        for ch in first.chars() {
            self.insert_char_raw(ch);
        }
        for part in parts {
            self.insert_newline_raw();
            for ch in part.chars() {
                self.insert_char_raw(ch);
            }
        }
    }

    /// Insert clipboard text supplied by the caller. Returns `false` and shows
    /// a hint when the clipboard offered nothing usable.
    pub fn paste_text(&mut self, text: Option<&str>) -> bool {
        match text {
            Some(text) if !text.is_empty() => {
                self.insert_text(text);
                true
            }
            _ => {
                self.set_notice(NoticeKind::Warning, "Clipboard has no text.");
                false
            }
        }
    }

    // ---- buffer helpers ---------------------------------------------------

    fn current_line(&self) -> &str {
        self.lines
            .get(self.cursor_row)
            .map(String::as_str)
            .unwrap_or("")
    }

    fn line_len(&self) -> usize {
        self.current_line().chars().count()
    }

    fn clamp_col(&mut self) {
        self.cursor_col = self.cursor_col.min(self.line_len());
    }

    fn set_notice(&mut self, kind: NoticeKind, text: impl Into<String>) {
        self.notice = Some(text.into());
        self.notice_kind = kind;
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            lines: self.lines.clone(),
            cursor_row: self.cursor_row,
            cursor_col: self.cursor_col,
        }
    }

    fn push_undo(&mut self, snapshot: Snapshot) {
        if self.undo_stack.len() == MAX_UNDO {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push(snapshot);
    }

    fn push_redo(&mut self, snapshot: Snapshot) {
        if self.redo_stack.len() == MAX_UNDO {
            self.redo_stack.remove(0);
        }
        self.redo_stack.push(snapshot);
    }

    /// Snapshot the pre-edit buffer and mark it dirty. `coalesce_char` keeps a
    /// run of plain character inserts in a single undo step.
    fn begin_edit(&mut self, coalesce_char: bool) {
        let coalesce = coalesce_char && self.char_run;
        if !coalesce {
            let snapshot = self.snapshot();
            self.push_undo(snapshot);
            // A fresh edit invalidates the redo branch.
            self.redo_stack.clear();
        }
        self.char_run = coalesce_char;
        self.dirty = true;
        self.confirm_discard = false;
        self.notice = None;
        self.notice_kind = NoticeKind::Info;
    }

    fn undo(&mut self) {
        let Some(snapshot) = self.undo_stack.pop() else {
            self.set_notice(NoticeKind::Info, "Nothing to undo.");
            return;
        };
        self.push_redo(self.snapshot());
        self.restore(snapshot, "Undid last edit.");
    }

    fn redo(&mut self) {
        let Some(snapshot) = self.redo_stack.pop() else {
            self.set_notice(NoticeKind::Info, "Nothing to redo.");
            return;
        };
        let current = self.snapshot();
        self.push_undo(current);
        self.restore(snapshot, "Redid last edit.");
    }

    fn restore(&mut self, snapshot: Snapshot, notice: &str) {
        self.lines = snapshot.lines;
        self.cursor_row = snapshot.cursor_row;
        self.cursor_col = snapshot.cursor_col;
        self.clamp_col();
        self.char_run = false;
        self.confirm_discard = false;
        // Undoing back to the saved contents leaves nothing to discard.
        self.dirty = self.lines != self.baseline;
        if self.find_active {
            self.refresh_find();
        }
        self.set_notice(NoticeKind::Info, notice);
    }

    fn request_close(&mut self) {
        if self.dirty && !self.confirm_discard {
            self.confirm_discard = true;
            self.set_notice(
                NoticeKind::Warning,
                "Unsaved changes — Esc again to discard, or save first.",
            );
        } else {
            self.close();
        }
    }

    /// Recompute the match list for the current query and reset the "current
    /// match" marker without moving the buffer cursor.
    fn refresh_find(&mut self) {
        self.find_matches = match_positions(&self.lines, &self.find_query);
        self.find_current = None;
    }

    /// Jump to the next (or previous, wrapping) match. Recomputes first so a
    /// buffer changed by undo/save is never searched with stale positions.
    fn find_next(&mut self, forward: bool) {
        self.find_matches = match_positions(&self.lines, &self.find_query);
        if self.find_matches.is_empty() {
            self.find_current = None;
            self.set_notice(
                NoticeKind::Warning,
                format!("No matches for '{}'.", self.find_query),
            );
            return;
        }

        let position = (self.cursor_row, self.cursor_col);
        let index = if forward {
            self.find_matches
                .iter()
                .position(|match_pos| *match_pos > position)
                .unwrap_or(0)
        } else {
            self.find_matches
                .iter()
                .rposition(|match_pos| *match_pos < position)
                .unwrap_or(self.find_matches.len() - 1)
        };
        let (row, col) = self.find_matches[index];
        self.find_current = Some(index);
        self.cursor_row = row;
        self.cursor_col = col;
        self.char_run = false;
        self.notice = None;
        self.notice_kind = NoticeKind::Info;
    }

    fn insert_char(&mut self, ch: char) {
        self.begin_edit(true);
        self.insert_char_raw(ch);
    }

    fn insert_char_raw(&mut self, ch: char) {
        if self.cursor_row >= self.lines.len() {
            self.lines.push(String::new());
        }
        let at = byte_index(self.current_line(), self.cursor_col);
        self.lines[self.cursor_row].insert(at, ch);
        self.cursor_col += 1;
    }

    fn insert_newline(&mut self) {
        self.begin_edit(false);
        self.insert_newline_raw();
    }

    fn insert_newline_raw(&mut self) {
        if self.cursor_row >= self.lines.len() {
            self.lines.push(String::new());
        }
        let line = self.current_line().to_string();
        let at = byte_index(&line, self.cursor_col);
        let tail = line[at..].to_string();
        self.lines[self.cursor_row] = line[..at].to_string();
        self.lines.insert(self.cursor_row + 1, tail);
        self.cursor_row += 1;
        self.cursor_col = 0;
    }

    fn backspace(&mut self) {
        if self.cursor_col > 0 {
            self.begin_edit(false);
            let at = byte_index(self.current_line(), self.cursor_col - 1);
            self.lines[self.cursor_row].remove(at);
            self.cursor_col -= 1;
        } else if self.cursor_row > 0 {
            self.begin_edit(false);
            let line = self.lines.remove(self.cursor_row);
            self.cursor_row -= 1;
            let join_at = self.current_line().chars().count();
            self.lines[self.cursor_row].push_str(&line);
            self.cursor_col = join_at;
        }
    }

    fn delete_forward(&mut self) {
        if self.cursor_col < self.line_len() {
            self.begin_edit(false);
            let at = byte_index(self.current_line(), self.cursor_col);
            self.lines[self.cursor_row].remove(at);
        } else if self.cursor_row + 1 < self.lines.len() {
            self.begin_edit(false);
            let next = self.lines.remove(self.cursor_row + 1);
            self.lines[self.cursor_row].push_str(&next);
        }
    }

    fn yank_line(&mut self) {
        if let Some(line) = self.lines.get(self.cursor_row) {
            self.yanked = Some(line.clone());
            self.set_notice(NoticeKind::Info, "Yanked 1 line.");
        }
    }

    fn paste_line(&mut self) {
        let Some(line) = self.yanked.clone() else {
            self.set_notice(NoticeKind::Info, "Nothing yanked.");
            return;
        };
        self.begin_edit(false);
        let at = (self.cursor_row + 1).min(self.lines.len());
        self.lines.insert(at, line);
        self.cursor_row = at;
        self.cursor_col = 0;
    }

    fn delete_line(&mut self) {
        self.begin_edit(false);
        if self.lines.len() <= 1 {
            self.lines[0].clear();
        } else {
            self.lines.remove(self.cursor_row);
            if self.cursor_row >= self.lines.len() {
                self.cursor_row = self.lines.len() - 1;
            }
        }
        self.clamp_col();
    }
}

/// Byte offset of `char_col` in `line`, clamped to the line length.
fn byte_index(line: &str, char_col: usize) -> usize {
    line.char_indices()
        .nth(char_col)
        .map(|(idx, _)| idx)
        .unwrap_or(line.len())
}

/// Case-insensitive, non-wrapping match positions as `(row, char_col)`.
fn match_positions(lines: &[String], query: &str) -> Vec<(usize, usize)> {
    let needle: Vec<char> = query.chars().collect();
    if needle.is_empty() {
        return Vec::new();
    }

    let mut matches = Vec::new();
    for (row, line) in lines.iter().enumerate() {
        let chars: Vec<char> = line.chars().collect();
        if chars.len() < needle.len() {
            continue;
        }
        for start in 0..=chars.len() - needle.len() {
            let hit = chars[start..start + needle.len()]
                .iter()
                .zip(&needle)
                .all(|(hay, needle)| hay.to_lowercase().eq(needle.to_lowercase()));
            if hit {
                matches.push((row, start));
            }
        }
    }
    matches
}

/// Scrollbar thumb as `(top_offset, thumb_rows)` for `total` lines shown
/// `visible` at a time starting at `start`. `None` when everything fits.
fn scrollbar_thumb(total: usize, visible: usize, start: usize) -> Option<(usize, usize)> {
    if visible == 0 || total <= visible {
        return None;
    }
    let thumb = (visible * visible / total).max(1).min(visible);
    let max_start = total - visible;
    let offset = start.min(max_start);
    let top = offset * (visible - thumb) / max_start;
    Some((top, thumb))
}

/// Render the editor as a modal dialog. Shared by both editor instances.
pub fn render_text_editor(editor: &TextEditor, frame: &mut Frame, area: Rect) {
    if !editor.visible {
        return;
    }

    let width = area.width.saturating_sub(4).clamp(24, 110);
    let height = area.height.saturating_sub(2).clamp(6, 42);
    let dialog = centered_rect(width, height, area);

    render_dark_overlay_buf(frame.buffer_mut(), area);
    render_dialog_bg_buf(frame.buffer_mut(), dialog);

    let title = editor
        .file_path
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| editor.title.clone());
    let block = Block::new()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(CLAWDE_PANEL_BORDER))
        .title(Line::from(Span::styled(
            format!(" {title} "),
            Style::default().fg(CLAWDE_ACCENT),
        )));
    let inner = block.inner(dialog);
    frame.render_widget(block, dialog);

    if inner.height == 0 || inner.width == 0 {
        return;
    }

    // Reserve the bottom row for the hint / notice and, when find is open, the
    // row above it for the query bar.
    let reserve = if editor.find_active { 2 } else { 1 };
    let text_height = inner.height.saturating_sub(reserve) as usize;
    if text_height == 0 {
        return;
    }

    // Line-number gutter (two digits minimum so the text never jitters).
    let number_width = editor.lines.len().to_string().len().max(2);
    let (text_x, text_width) = if (inner.width as usize) > number_width + 1 {
        let gutter = number_width as u16 + 1;
        (inner.x + gutter, inner.width - gutter)
    } else {
        (inner.x, inner.width)
    };
    let show_numbers = text_x != inner.x;
    let text_width_usize = text_width as usize;

    // Keep the cursor roughly centred, but never scroll past the last page.
    let max_start = editor.lines.len().saturating_sub(text_height);
    let start = editor
        .cursor_row
        .saturating_sub(text_height / 2)
        .min(max_start);
    let hscroll = editor
        .cursor_col
        .saturating_sub(text_width_usize.saturating_sub(1));
    let query_len = editor.find_query.chars().count();

    {
        let buf = frame.buffer_mut();
        for offset in 0..text_height {
            let idx = start + offset;
            let Some(line) = editor.lines.get(idx) else {
                break;
            };
            let row_y = inner.y + offset as u16;

            if show_numbers {
                let number = format!("{:>width$} ", idx + 1, width = number_width);
                let number_style = if idx == editor.cursor_row {
                    Style::default()
                        .fg(CLAWDE_ACCENT)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(CLAWDE_MUTED)
                };
                let gutter_row = Rect {
                    x: inner.x,
                    y: row_y,
                    width: number_width as u16 + 1,
                    height: 1,
                };
                Line::from(Span::styled(number, number_style)).render(gutter_row, buf);
            }

            let visible: String = line.chars().skip(hscroll).take(text_width_usize).collect();
            let style = if idx == editor.cursor_row {
                Style::default().fg(CLAWDE_TEXT).bg(Color::Rgb(38, 38, 48))
            } else {
                Style::default().fg(CLAWDE_TEXT)
            };
            let text_row = Rect {
                x: text_x,
                y: row_y,
                width: text_width,
                height: 1,
            };
            Line::from(Span::styled(visible, style)).render(text_row, buf);

            if editor.find_active && !editor.find_matches.is_empty() {
                for (index, &(row, col)) in editor.find_matches.iter().enumerate() {
                    if row != idx {
                        continue;
                    }
                    let style = if editor.find_current == Some(index) {
                        Style::default()
                            .fg(Color::Black)
                            .bg(FIND_CURRENT_BG)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(Color::Black).bg(CLAWDE_ACCENT)
                    };
                    for ch in col..col + query_len {
                        if ch < hscroll || ch >= hscroll + text_width_usize {
                            continue;
                        }
                        let x = text_x + (ch - hscroll) as u16;
                        if let Some(cell) = buf.cell_mut((x, row_y)) {
                            cell.set_style(style);
                        }
                    }
                }
            }
        }
    }

    // Scrollbar thumb drawn on the dialog's right border so it costs no text
    // columns. The track is the border itself.
    if let Some((top, thumb)) = scrollbar_thumb(editor.lines.len(), text_height, start) {
        let x = inner.x + inner.width;
        for offset in 0..thumb {
            let y = inner.y + (top + offset) as u16;
            if let Some(cell) = frame.buffer_mut().cell_mut((x, y)) {
                cell.set_symbol("█");
                cell.set_fg(CLAWDE_ACCENT);
            }
        }
    }

    if editor.find_active {
        let count = match editor.find_current {
            Some(index) => format!("{}/{}", index + 1, editor.find_matches.len()),
            None => format!("0/{}", editor.find_matches.len()),
        };
        let bar = Line::from(vec![
            Span::styled(
                "Find: ",
                Style::default()
                    .fg(CLAWDE_ACCENT)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(editor.find_query.clone(), Style::default().fg(CLAWDE_TEXT)),
            Span::styled(format!("  {count}"), Style::default().fg(CLAWDE_MUTED)),
            Span::styled(
                "  Enter next · Shift+Enter prev · Esc close",
                Style::default().fg(CLAWDE_MUTED),
            ),
        ]);
        let bar_row = Rect {
            x: inner.x,
            y: inner.y + inner.height - 2,
            width: inner.width,
            height: 1,
        };
        bar.render(bar_row, frame.buffer_mut());

        let cursor_x = inner
            .x
            .saturating_add(("Find: ".len() + query_len) as u16)
            .min(inner.x + inner.width.saturating_sub(1));
        frame.set_cursor_position((cursor_x, inner.y + inner.height - 2));
    } else {
        let cursor_row = editor.cursor_row.saturating_sub(start);
        if cursor_row < text_height {
            let cursor_x = text_x
                .saturating_add(editor.cursor_col.saturating_sub(hscroll) as u16)
                .min(text_x + text_width.saturating_sub(1));
            frame.set_cursor_position((cursor_x, inner.y + cursor_row as u16));
        }
    }

    let footer = match editor.notice.as_deref() {
        Some(notice) => {
            let color = match editor.notice_kind {
                NoticeKind::Info => Color::Green,
                NoticeKind::Warning => Color::Yellow,
                NoticeKind::Error => Color::Red,
            };
            Span::styled(notice.to_string(), Style::default().fg(color))
        }
        None if editor.dirty => Span::styled(
            "● unsaved changes — Ctrl+S saves".to_string(),
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ),
        None => Span::styled(HINT.to_string(), Style::default().fg(CLAWDE_MUTED)),
    };
    let footer_row = Rect {
        x: inner.x,
        y: inner.y + inner.height - 1,
        width: inner.width,
        height: 1,
    };
    Line::from(footer).render(footer_row, frame.buffer_mut());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn action(editor: &mut TextEditor, action: &str) -> EditorAction {
        editor.handle_action(action).expect("known editor action")
    }

    #[test]
    fn open_loads_lines_and_missing_file_opens_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("AGENTS.md");
        std::fs::write(&path, "a\nb\n").unwrap();

        let mut editor = TextEditor::new("AGENTS.md");
        editor.open(&path).unwrap();
        assert!(editor.visible);
        assert_eq!(editor.lines, vec!["a".to_string(), "b".to_string()]);

        let missing = dir.path().join("nested").join("NEW.md");
        let mut fresh = TextEditor::new("NEW.md");
        fresh.open(&missing).unwrap();
        assert_eq!(fresh.lines, vec![String::new()]);
        assert!(!fresh.dirty);
    }

    #[test]
    fn editing_marks_dirty_and_save_creates_parent_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".clawde").join("skills").join("review.md");

        let mut editor = TextEditor::new("Skill");
        editor.open(&path).unwrap();
        for ch in "Review the diff.".chars() {
            editor.handle_key(key(KeyCode::Char(ch)));
        }
        assert!(editor.dirty);

        assert!(matches!(
            action(&mut editor, "editorSave"),
            EditorAction::Saved(_)
        ));
        assert!(!editor.dirty);
        assert_eq!(editor.notice_kind, NoticeKind::Info);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "Review the diff.\n"
        );
    }

    #[test]
    fn newline_and_backspace_join_and_split_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("AGENTS.md");
        std::fs::write(&path, "one\ntwo\n").unwrap();

        let mut editor = TextEditor::new("AGENTS.md");
        editor.open(&path).unwrap();

        // Enter at the end of line 0 splits an empty line off; Backspace at
        // column 0 of the new line joins it straight back.
        editor.handle_key(key(KeyCode::End));
        editor.handle_key(key(KeyCode::Enter));
        assert_eq!(editor.cursor_row, 1);
        assert_eq!(editor.cursor_col, 0);
        editor.handle_key(key(KeyCode::Backspace));
        assert_eq!(editor.lines, vec!["one".to_string(), "two".to_string()]);
        assert_eq!(editor.cursor_row, 0);
        assert_eq!(editor.cursor_col, 3);

        // Backspace on line 1 joins it onto the previous line.
        editor.cursor_row = 1;
        editor.cursor_col = 0;
        editor.handle_key(key(KeyCode::Backspace));
        assert_eq!(editor.lines, vec!["onetwo".to_string()]);
        assert_eq!(editor.cursor_row, 0);
        assert_eq!(editor.cursor_col, 3);
    }

    #[test]
    fn esc_requires_a_second_press_to_discard_unsaved_changes() {
        let dir = tempfile::tempdir().unwrap();
        let mut editor = TextEditor::new("AGENTS.md");
        editor.open(&dir.path().join("AGENTS.md")).unwrap();

        editor.handle_key(key(KeyCode::Char('x')));
        action(&mut editor, "editorClose");
        assert!(editor.visible, "the first Esc only warns");
        assert_eq!(editor.notice_kind, NoticeKind::Warning);
        assert!(editor.notice.as_deref().unwrap().contains("Unsaved"));

        action(&mut editor, "editorClose");
        assert!(!editor.visible);
    }

    #[test]
    fn undo_restores_the_buffer_and_clears_dirty_at_the_saved_state() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("AGENTS.md");
        std::fs::write(&path, "keep\n").unwrap();

        let mut editor = TextEditor::new("AGENTS.md");
        editor.open(&path).unwrap();
        editor.handle_key(key(KeyCode::End));
        for ch in " this".chars() {
            editor.handle_key(key(KeyCode::Char(ch)));
        }
        assert_eq!(editor.lines, vec!["keep this".to_string()]);
        assert!(editor.dirty);

        action(&mut editor, "editorUndo");
        assert_eq!(editor.lines, vec!["keep".to_string()]);
        assert_eq!(editor.cursor_col, 4);
        assert!(!editor.dirty, "undoing back to the saved text is clean");

        action(&mut editor, "editorUndo");
        assert!(!editor.dirty);
        assert!(editor
            .notice
            .as_deref()
            .unwrap()
            .contains("Nothing to undo"));
    }

    #[test]
    fn paste_inserts_multiline_text_at_the_cursor_as_one_undo_step() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("AGENTS.md");

        let mut editor = TextEditor::new("AGENTS.md");
        editor.open(&path).unwrap();
        editor.insert_text("a\n\tc\r\n");
        assert_eq!(
            editor.lines,
            vec!["a".to_string(), "    c".to_string(), String::new()]
        );
        assert_eq!((editor.cursor_row, editor.cursor_col), (2, 0));
        assert!(editor.dirty);

        action(&mut editor, "editorUndo");
        assert_eq!(editor.lines, vec![String::new()]);
        assert!(!editor.dirty);
    }

    #[test]
    fn redo_restores_an_undone_edit_until_a_new_edit_clears_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("AGENTS.md");
        std::fs::write(&path, "base\n").unwrap();

        let mut editor = TextEditor::new("AGENTS.md");
        editor.open(&path).unwrap();
        editor.handle_key(key(KeyCode::End));
        for ch in " one".chars() {
            editor.handle_key(key(KeyCode::Char(ch)));
        }
        action(&mut editor, "editorUndo");
        assert_eq!(editor.lines, vec!["base".to_string()]);

        action(&mut editor, "editorRedo");
        assert_eq!(editor.lines, vec!["base one".to_string()]);
        assert!(editor.dirty);

        // A new edit after undo closes the redo branch.
        action(&mut editor, "editorUndo");
        editor.handle_key(key(KeyCode::Char('X')));
        action(&mut editor, "editorRedo");
        assert_eq!(editor.lines, vec!["baseX".to_string()]);
        assert!(editor
            .notice
            .as_deref()
            .unwrap()
            .contains("Nothing to redo"));
    }

    #[test]
    fn paste_text_handles_clipboard_contents_and_empty_clipboards() {
        let dir = tempfile::tempdir().unwrap();
        let mut editor = TextEditor::new("AGENTS.md");
        editor.open(&dir.path().join("AGENTS.md")).unwrap();

        assert!(!editor.paste_text(None));
        assert_eq!(editor.notice_kind, NoticeKind::Warning);
        assert!(editor.notice.as_deref().unwrap().contains("Clipboard"));

        assert!(editor.paste_text(Some("one\ttwo")));
        assert_eq!(editor.lines, vec!["one    two".to_string()]);
        assert_eq!(editor.notice_kind, NoticeKind::Info);
        assert!(editor.dirty);
    }

    #[test]
    fn find_jumps_between_matches_and_esc_closes_the_bar() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("AGENTS.md");
        std::fs::write(&path, "alpha beta\nbeta gamma\nBeta\n").unwrap();

        let mut editor = TextEditor::new("AGENTS.md");
        editor.open(&path).unwrap();

        action(&mut editor, "editorFind");
        assert!(editor.find_active);
        for ch in "beta".chars() {
            editor.handle_key(key(KeyCode::Char(ch)));
        }
        // Case-insensitive: two lower-case matches and the capitalised line.
        assert_eq!(editor.find_matches.len(), 3);
        assert_eq!(editor.lines.len(), 3, "find must not edit the buffer");

        editor.handle_key(key(KeyCode::Enter));
        assert_eq!((editor.cursor_row, editor.cursor_col), (0, 6));
        assert_eq!(editor.find_current, Some(0));

        editor.handle_key(key(KeyCode::Enter));
        assert_eq!((editor.cursor_row, editor.cursor_col), (1, 0));

        // Shift+Enter walks backwards, wrapping at the start.
        editor.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT));
        assert_eq!((editor.cursor_row, editor.cursor_col), (0, 6));

        action(&mut editor, "editorClose");
        assert!(!editor.find_active);
        assert!(editor.visible, "Esc closes the find bar, not the editor");

        action(&mut editor, "editorClose");
        assert!(!editor.visible);
    }

    #[test]
    fn find_reports_when_nothing_matches() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("AGENTS.md");
        std::fs::write(&path, "alpha\n").unwrap();

        let mut editor = TextEditor::new("AGENTS.md");
        editor.open(&path).unwrap();
        editor.cursor_row = 0;
        editor.cursor_col = 2;

        action(&mut editor, "editorFind");
        for ch in "zzz".chars() {
            editor.handle_key(key(KeyCode::Char(ch)));
        }
        editor.handle_key(key(KeyCode::Enter));
        assert!(editor.find_matches.is_empty());
        assert_eq!(editor.notice_kind, NoticeKind::Warning);
        assert!(editor.notice.as_deref().unwrap().contains("No matches"));
        assert_eq!((editor.cursor_row, editor.cursor_col), (0, 2));
    }

    #[test]
    fn match_positions_are_case_insensitive_and_use_char_columns() {
        let lines = vec!["héllo Wörld".to_string(), "world".to_string()];
        assert_eq!(match_positions(&lines, "wörld"), vec![(0, 6)]);
        assert_eq!(match_positions(&lines, "WÖRLD"), vec![(0, 6)]);
        assert_eq!(match_positions(&lines, "WORLD"), vec![(1, 0)]);
        assert_eq!(match_positions(&lines, "HÉLLO"), vec![(0, 0)]);
        assert_eq!(match_positions(&lines, "é"), vec![(0, 1)]);
        assert!(match_positions(&lines, "").is_empty());
    }

    #[test]
    fn scrollbar_thumb_tracks_the_visible_page() {
        assert_eq!(scrollbar_thumb(5, 5, 0), None);
        assert_eq!(scrollbar_thumb(100, 10, 0), Some((0, 1)));
        assert_eq!(scrollbar_thumb(100, 10, 90), Some((9, 1)));
        let (top, thumb) = scrollbar_thumb(20, 10, 5).unwrap();
        assert!(top + thumb <= 10, "thumb must stay inside the track");
    }

    #[test]
    fn save_failure_sets_an_error_notice() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("child.md");

        let mut editor = TextEditor::new("Skill");
        editor.open(&path).unwrap();
        // A regular file where the parent directory is needed makes the save's
        // create_dir_all fail.
        std::fs::write(dir.path().join("sub"), "").unwrap();
        editor.handle_key(key(KeyCode::Char('x')));

        assert!(matches!(
            action(&mut editor, "editorSave"),
            EditorAction::Error(_)
        ));
        assert_eq!(editor.notice_kind, NoticeKind::Error);
        assert!(editor.dirty);
    }

    #[test]
    fn render_draws_the_buffer_into_the_frame() {
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("AGENTS.md");
        std::fs::write(&path, "# Rules\nBe concise.\n").unwrap();

        let mut editor = TextEditor::new("AGENTS.md");
        editor.open(&path).unwrap();

        let mut terminal = Terminal::new(TestBackend::new(60, 12)).unwrap();
        terminal
            .draw(|frame| render_text_editor(&editor, frame, frame.area()))
            .unwrap();
        let rendered: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(rendered.contains("# Rules"), "got {rendered:?}");
        assert!(rendered.contains("Be concise."), "got {rendered:?}");
        assert!(rendered.contains("Ctrl+S save"), "got {rendered:?}");
        assert!(rendered.contains(" 1 # Rules"), "line number missing");
    }

    #[test]
    fn render_shows_the_find_bar_and_a_scrollbar() {
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("AGENTS.md");
        let content: String = (1..=30).map(|n| format!("line {n}\n")).collect();
        std::fs::write(&path, content).unwrap();

        let mut editor = TextEditor::new("AGENTS.md");
        editor.open(&path).unwrap();
        action(&mut editor, "editorFind");
        for ch in "line 2".chars() {
            editor.handle_key(key(KeyCode::Char(ch)));
        }

        let mut terminal = Terminal::new(TestBackend::new(60, 14)).unwrap();
        terminal
            .draw(|frame| render_text_editor(&editor, frame, frame.area()))
            .unwrap();
        let rendered: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(rendered.contains("Find: line 2"), "got {rendered:?}");
        assert!(rendered.contains('█'), "scrollbar missing: {rendered:?}");
    }

    #[test]
    fn render_highlights_the_current_find_match_differently() {
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("AGENTS.md");
        std::fs::write(&path, "alpha beta\nbeta gamma\nbeta\n").unwrap();

        let mut editor = TextEditor::new("AGENTS.md");
        editor.open(&path).unwrap();
        action(&mut editor, "editorFind");
        for ch in "beta".chars() {
            editor.handle_key(key(KeyCode::Char(ch)));
        }
        // Before Enter no match is "current": everything shares one style.
        let mut terminal = Terminal::new(TestBackend::new(80, 14)).unwrap();
        terminal
            .draw(|frame| render_text_editor(&editor, frame, frame.area()))
            .unwrap();
        let count = |backend: &TestBackend, bg: Color| {
            backend
                .buffer()
                .content
                .iter()
                .filter(|cell| cell.bg == bg)
                .count()
        };
        assert_eq!(count(terminal.backend(), FIND_CURRENT_BG), 0);
        assert_eq!(count(terminal.backend(), CLAWDE_ACCENT), 12);

        // Enter jumps to the first match, which gets the distinct background.
        editor.handle_key(key(KeyCode::Enter));
        terminal
            .draw(|frame| render_text_editor(&editor, frame, frame.area()))
            .unwrap();
        assert_eq!(count(terminal.backend(), FIND_CURRENT_BG), 4);
        assert_eq!(count(terminal.backend(), CLAWDE_ACCENT), 8);
    }
}
