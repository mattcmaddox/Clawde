// elicitation_dialog.rs — MCP Elicitation dialog.
//
// Mirrors src/components/mcp/ElicitationDialog.tsx.
//
// MCP servers can request structured input from the user via the elicitation
// protocol.  The server sends a request containing a JSON Schema that describes
// the form fields; the TUI presents a dialog, the user fills in the values, and
// the TUI sends the response back.
//
// This module handles the TUI side: state management, field rendering, keyboard
// navigation, and validation.  The caller is responsible for:
//   1. Parsing the incoming JSON Schema into `Vec<ElicitationField>`.
//   2. Calling `ElicitationDialogState::show(...)` when a request arrives.
//   3. Polling `ElicitationDialogState::take_result()` after each key event to
//      detect a submitted or cancelled response.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Widget};
use std::cell::Cell;
use std::collections::HashMap;

use crate::input_layout::{split_at_display_col, WrappedInput};
use crate::vim_search::VimSearch;

// ---------------------------------------------------------------------------
// Field kinds
// ---------------------------------------------------------------------------

/// The kind of an elicitation form field.
#[derive(Debug, Clone)]
pub enum ElicitationFieldKind {
    /// Free-text input, with an optional format hint ("email", "date", "uri").
    Text { format: Option<String> },
    /// Single-value selection from a list of (value, label) pairs.
    Enum { options: Vec<(String, String)> },
    /// Multiple-value selection from a list of (value, label, selected) triples.
    MultiEnum {
        options: Vec<(String, String)>,
        checked: Vec<bool>,
    },
    /// Boolean yes/no toggle.
    Boolean,
    /// URL input (text with URL hint).
    Url,
}

// ---------------------------------------------------------------------------
// Field
// ---------------------------------------------------------------------------

/// A single form field in an elicitation dialog.
#[derive(Debug, Clone)]
pub struct ElicitationField {
    /// JSON property name (used as the key in the response).
    pub name: String,
    /// Human-readable label shown above the field.
    pub title: String,
    /// Optional longer description shown below the label.
    pub description: Option<String>,
    /// Field kind and options.
    pub kind: ElicitationFieldKind,
    /// Current text value (for Text/Url fields).  For Enum: the selected value.
    /// For Boolean: "true" or "false".  For MultiEnum: unused (use checked list).
    pub value: String,
    /// Byte cursor into `value` for Text/Url fields. Unused for other kinds.
    pub cursor: usize,
    /// Whether a non-empty value is required.
    pub required: bool,
    /// Validation error to show next to the field.
    pub error: Option<String>,
}

impl ElicitationField {
    /// Create a simple required text field.
    pub fn text(name: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            title: title.into(),
            description: None,
            kind: ElicitationFieldKind::Text { format: None },
            value: String::new(),
            cursor: 0,
            required: true,
            error: None,
        }
    }

    /// Create an enum field.
    pub fn enum_field(
        name: impl Into<String>,
        title: impl Into<String>,
        options: Vec<(String, String)>,
    ) -> Self {
        let first_value = options.first().map(|(v, _)| v.clone()).unwrap_or_default();
        Self {
            name: name.into(),
            title: title.into(),
            description: None,
            kind: ElicitationFieldKind::Enum { options },
            value: first_value,
            cursor: 0,
            required: false,
            error: None,
        }
    }

    /// Create a boolean field.
    pub fn boolean(name: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            title: title.into(),
            description: None,
            kind: ElicitationFieldKind::Boolean,
            value: "false".to_string(),
            cursor: 0,
            required: false,
            error: None,
        }
    }

    /// Returns a JSON-compatible value for this field's current state.
    pub fn json_value(&self) -> serde_json::Value {
        match &self.kind {
            ElicitationFieldKind::Boolean => serde_json::Value::Bool(self.value == "true"),
            ElicitationFieldKind::MultiEnum { options, checked } => {
                let selected: Vec<serde_json::Value> = options
                    .iter()
                    .zip(checked.iter())
                    .filter(|(_, &is_checked)| is_checked)
                    .map(|((v, _), _)| serde_json::Value::String(v.clone()))
                    .collect();
                serde_json::Value::Array(selected)
            }
            _ => serde_json::Value::String(self.value.clone()),
        }
    }

    /// Validate the field and set `self.error` if invalid.  Returns true if valid.
    pub fn validate(&mut self) -> bool {
        self.error = None;
        if self.required && self.value.trim().is_empty() {
            if let ElicitationFieldKind::MultiEnum { checked, .. } = &self.kind {
                if !checked.iter().any(|&c| c) {
                    self.error = Some("Required".to_string());
                    return false;
                }
            } else if !matches!(self.kind, ElicitationFieldKind::Boolean) {
                self.error = Some("Required".to_string());
                return false;
            }
        }
        true
    }
}

// ---------------------------------------------------------------------------
// Dialog result
// ---------------------------------------------------------------------------

/// The outcome produced when the user submits or cancels the dialog.
#[derive(Debug, Clone)]
pub enum ElicitationResult {
    /// User submitted the form; contains the field values keyed by field name.
    Submitted(HashMap<String, serde_json::Value>),
    /// User cancelled (Esc).
    Cancelled,
}

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

/// Full state of the MCP elicitation dialog.
#[derive(Debug, Clone, Default)]
pub struct ElicitationDialogState {
    /// Whether the dialog is currently visible.
    pub visible: bool,
    /// The area used by this dialog in the last render (for click-outside detection).
    pub last_rect: Cell<Rect>,
    /// Name of the MCP server that triggered this request.
    pub server_name: String,
    /// Optional message/prompt from the server shown above the form.
    pub request_message: Option<String>,
    /// Form fields.
    pub fields: Vec<ElicitationField>,
    /// Index of the currently focused field.
    pub active_field: usize,
    /// Vim-modal insert-mode state (only used when vim mode is enabled). The
    /// dialog opens in insert so typing works immediately; `Esc` exits insert
    /// before the second `Esc` cancels.
    pub vim_search: VimSearch,
    /// Pending result; `None` until the user submits or cancels.
    result: Option<ElicitationResult>,
}

impl ElicitationDialogState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Show the dialog with the given server name, optional message, and fields.
    pub fn show(
        &mut self,
        server_name: impl Into<String>,
        message: Option<impl Into<String>>,
        fields: Vec<ElicitationField>,
    ) {
        self.server_name = server_name.into();
        self.request_message = message.map(|m| m.into());
        self.fields = fields;
        self.active_field = 0;
        self.result = None;
        self.visible = true;
        // Insert-first: the dialog's primary purpose is typing, so it opens in
        // insert mode (like the key-input / custom-provider / free-mode dialogs)
        // and `Esc` exits insert before the next `Esc` cancels.
        self.vim_search.enter_insert();
    }

    /// Take the pending result, leaving `None` in place.
    pub fn take_result(&mut self) -> Option<ElicitationResult> {
        self.result.take()
    }

    /// Cancel the dialog and queue a `Cancelled` result.
    pub fn cancel(&mut self) {
        self.result = Some(ElicitationResult::Cancelled);
        self.visible = false;
        self.vim_search.reset();
    }

    /// Close the dialog without taking any action.
    pub fn close(&mut self) {
        self.result = None;
        self.visible = false;
        self.vim_search.reset();
    }

    /// Validate all fields and, if valid, submit the form.
    /// Returns `true` if the form was submitted, `false` if validation failed.
    pub fn submit(&mut self) -> bool {
        let valid = self.fields.iter_mut().all(|f| f.validate());
        if !valid {
            return false;
        }
        let values: HashMap<String, serde_json::Value> = self
            .fields
            .iter()
            .map(|f| (f.name.clone(), f.json_value()))
            .collect();
        self.result = Some(ElicitationResult::Submitted(values));
        self.visible = false;
        true
    }

    /// Move focus to the next field.
    pub fn next_field(&mut self) {
        if !self.fields.is_empty() {
            self.active_field = (self.active_field + 1) % self.fields.len();
            self.focus_active_end();
        }
    }

    /// Move focus to the previous field.
    pub fn prev_field(&mut self) {
        if !self.fields.is_empty() {
            self.active_field = (self.active_field + self.fields.len() - 1) % self.fields.len();
            self.focus_active_end();
        }
    }

    /// Park the active text/url field's cursor at the end of its value.
    fn focus_active_end(&mut self) {
        let Some(field) = self.fields.get_mut(self.active_field) else {
            return;
        };
        if matches!(
            field.kind,
            ElicitationFieldKind::Text { .. } | ElicitationFieldKind::Url
        ) {
            field.cursor = field.value.len();
        }
    }

    /// Insert a character at the cursor in the active text/url field (or run
    /// the enum typeahead).
    pub fn insert_char(&mut self, ch: char) {
        let Some(field) = self.fields.get_mut(self.active_field) else {
            return;
        };
        field.error = None;
        match &mut field.kind {
            ElicitationFieldKind::Text { .. } | ElicitationFieldKind::Url => {
                field.value.insert(field.cursor, ch);
                field.cursor += ch.len_utf8();
            }
            ElicitationFieldKind::Enum { options } => {
                // Typeahead: find first option whose label starts with the current
                // value + new char (case-insensitive).
                let candidate = format!("{}{}", field.value, ch);
                let lower = candidate.to_lowercase();
                if let Some((found_v, _)) = options.iter().find(|(val, lbl)| {
                    lbl.to_lowercase().starts_with(&lower) || val.to_lowercase().starts_with(&lower)
                }) {
                    field.value = found_v.clone();
                }
            }
            _ => {}
        }
    }

    /// Insert pasted text into the active text/url field, dropping line
    /// breaks (form fields are single-line). Enum fields ignore paste.
    pub fn paste(&mut self, text: &str) {
        let Some(field) = self.fields.get_mut(self.active_field) else {
            return;
        };
        if !matches!(
            field.kind,
            ElicitationFieldKind::Text { .. } | ElicitationFieldKind::Url
        ) {
            return;
        }
        let filtered: String = text.chars().filter(|c| *c != '\r' && *c != '\n').collect();
        if filtered.is_empty() {
            return;
        }
        let mut cursor = field.cursor.min(field.value.len());
        while cursor > 0 && !field.value.is_char_boundary(cursor) {
            cursor -= 1;
        }
        field.value.insert_str(cursor, &filtered);
        field.cursor = cursor + filtered.len();
        field.error = None;
    }

    /// Delete the character before the cursor in the active text/url field.
    pub fn backspace(&mut self) {
        let Some(field) = self.fields.get_mut(self.active_field) else {
            return;
        };
        if !matches!(
            field.kind,
            ElicitationFieldKind::Text { .. } | ElicitationFieldKind::Url
        ) {
            return;
        }
        if field.cursor > 0 {
            let prev = field.value[..field.cursor]
                .char_indices()
                .next_back()
                .map(|(i, _)| i)
                .unwrap_or(0);
            field.value.remove(prev);
            field.cursor = prev;
        }
    }

    /// Delete the character under the cursor in the active text/url field.
    pub fn delete_char(&mut self) {
        let Some(field) = self.fields.get_mut(self.active_field) else {
            return;
        };
        if matches!(
            field.kind,
            ElicitationFieldKind::Text { .. } | ElicitationFieldKind::Url
        ) && field.cursor < field.value.len()
        {
            field.value.remove(field.cursor);
        }
    }

    /// Move the active text/url field's cursor one character left.
    pub fn move_cursor_left(&mut self) {
        let Some(field) = self.fields.get_mut(self.active_field) else {
            return;
        };
        if !matches!(
            field.kind,
            ElicitationFieldKind::Text { .. } | ElicitationFieldKind::Url
        ) {
            return;
        }
        if field.cursor > 0 {
            field.cursor = field.value[..field.cursor]
                .char_indices()
                .next_back()
                .map(|(i, _)| i)
                .unwrap_or(0);
        }
    }

    /// Move the active text/url field's cursor one character right.
    pub fn move_cursor_right(&mut self) {
        let Some(field) = self.fields.get_mut(self.active_field) else {
            return;
        };
        if !matches!(
            field.kind,
            ElicitationFieldKind::Text { .. } | ElicitationFieldKind::Url
        ) {
            return;
        }
        if field.cursor < field.value.len() {
            field.cursor += field.value[field.cursor..]
                .char_indices()
                .nth(1)
                .map(|(i, _)| i)
                .unwrap_or_else(|| field.value.len() - field.cursor);
        }
    }

    /// Move the active text/url field's cursor to the start.
    pub fn move_cursor_home(&mut self) {
        let Some(field) = self.fields.get_mut(self.active_field) else {
            return;
        };
        if matches!(
            field.kind,
            ElicitationFieldKind::Text { .. } | ElicitationFieldKind::Url
        ) {
            field.cursor = 0;
        }
    }

    /// Move the active text/url field's cursor to the end.
    pub fn move_cursor_end(&mut self) {
        let Some(field) = self.fields.get_mut(self.active_field) else {
            return;
        };
        if matches!(
            field.kind,
            ElicitationFieldKind::Text { .. } | ElicitationFieldKind::Url
        ) {
            field.cursor = field.value.len();
        }
    }

    /// Whether the active field accepts free text (Text/Url).
    pub fn active_field_is_text(&self) -> bool {
        matches!(
            self.fields.get(self.active_field).map(|f| &f.kind),
            Some(ElicitationFieldKind::Text { .. } | ElicitationFieldKind::Url)
        )
    }

    /// Left arrow: move the text cursor, or cycle an enum value backward.
    pub fn arrow_left(&mut self) {
        if self.active_field_is_text() {
            self.move_cursor_left();
        } else {
            self.cycle_enum_prev();
        }
    }

    /// Right arrow: move the text cursor, or cycle an enum value forward.
    pub fn arrow_right(&mut self) {
        if self.active_field_is_text() {
            self.move_cursor_right();
        } else {
            self.cycle_enum_next();
        }
    }

    /// For enum fields: cycle to the next option.
    pub fn cycle_enum_next(&mut self) {
        let Some(field) = self.fields.get_mut(self.active_field) else {
            return;
        };
        if let ElicitationFieldKind::Enum { options } = &field.kind {
            let options = options.clone();
            let idx = options
                .iter()
                .position(|(v, _)| *v == field.value)
                .unwrap_or(0);
            let next = (idx + 1) % options.len();
            field.value = options[next].0.clone();
        }
    }

    /// For enum fields: cycle to the previous option.
    pub fn cycle_enum_prev(&mut self) {
        let Some(field) = self.fields.get_mut(self.active_field) else {
            return;
        };
        if let ElicitationFieldKind::Enum { options } = &field.kind {
            let options = options.clone();
            let idx = options
                .iter()
                .position(|(v, _)| *v == field.value)
                .unwrap_or(0);
            let prev = if idx == 0 { options.len() - 1 } else { idx - 1 };
            field.value = options[prev].0.clone();
        }
    }

    /// For boolean or multi-enum fields: toggle the current selection.
    pub fn toggle_active(&mut self) {
        let Some(field) = self.fields.get_mut(self.active_field) else {
            return;
        };
        match &mut field.kind {
            ElicitationFieldKind::Boolean => {
                field.value = if field.value == "true" {
                    "false".to_string()
                } else {
                    "true".to_string()
                };
            }
            ElicitationFieldKind::MultiEnum { checked, .. } => {
                // Find the focused option (we track a sub-cursor via the value field)
                let sub_idx: usize = field.value.parse().unwrap_or(0);
                if let Some(c) = checked.get_mut(sub_idx) {
                    *c = !*c;
                }
            }
            _ => {}
        }
    }

    /// For multi-enum fields: move the sub-cursor down.
    pub fn multi_enum_next(&mut self) {
        let Some(field) = self.fields.get_mut(self.active_field) else {
            return;
        };
        if let ElicitationFieldKind::MultiEnum { checked, .. } = &field.kind {
            let n = checked.len();
            if n == 0 {
                return;
            }
            let cur: usize = field.value.parse().unwrap_or(0);
            field.value = ((cur + 1) % n).to_string();
        }
    }

    /// For multi-enum fields: move the sub-cursor up.
    #[allow(dead_code)]
    pub fn multi_enum_prev(&mut self) {
        let Some(field) = self.fields.get_mut(self.active_field) else {
            return;
        };
        if let ElicitationFieldKind::MultiEnum { checked, .. } = &field.kind {
            let n = checked.len();
            if n == 0 {
                return;
            }
            let cur: usize = field.value.parse().unwrap_or(0);
            field.value = (if cur == 0 { n - 1 } else { cur - 1 }).to_string();
        }
    }
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

/// Render the elicitation dialog as a centered modal overlay.
pub fn render_elicitation_dialog(
    state: &ElicitationDialogState,
    area: Rect,
    vim_enabled: bool,
    buf: &mut Buffer,
) {
    if !state.visible || area.height < 10 || area.width < 40 {
        return;
    }

    // The dialog width is fixed first so the wrap width is known; the lines
    // are then built and the height sized to fit (wrapped long values and
    // descriptions grow the dialog instead of clipping).
    let dialog_w = 64u16.min(area.width.saturating_sub(4));
    let inner_w = dialog_w.saturating_sub(4) as usize;
    let value_wrap_w = inner_w.saturating_sub(3);

    let mut lines: Vec<Line> = Vec::new();

    // Optional request message
    if let Some(msg) = &state.request_message {
        lines.push(Line::from(""));
        for chunk in wrap_str(msg, inner_w) {
            lines.push(Line::from(vec![Span::styled(
                chunk,
                Style::default().fg(Color::White),
            )]));
        }
        lines.push(Line::from(""));
    } else {
        lines.push(Line::from(""));
    }

    // Fields
    let mut active_start: usize = 0;
    for (idx, field) in state.fields.iter().enumerate() {
        let focused = idx == state.active_field;
        if focused {
            active_start = lines.len();
        }
        let label_style = if focused {
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::Gray)
        };

        // Label line: "> Label  [required]"
        let mut label_spans = vec![
            Span::styled(if focused { "> " } else { "  " }, label_style),
            Span::styled(field.title.clone(), label_style),
        ];
        if field.required {
            label_spans.push(Span::styled(" *", Style::default().fg(Color::Red)));
        }
        if let Some(err) = &field.error {
            label_spans.push(Span::styled(
                format!("  ← {err}"),
                Style::default().fg(Color::Red),
            ));
        }
        lines.push(Line::from(label_spans));

        // Value line(s) — Text/Url wrap and carry a cursor.
        lines.extend(render_field_value_lines(
            field,
            focused,
            inner_w,
            value_wrap_w,
        ));

        // Optional description (wrapped so a long one is not clipped).
        if let Some(desc) = &field.description {
            for chunk in wrap_str(desc, value_wrap_w) {
                lines.push(Line::from(vec![Span::styled(
                    format!("   {chunk}"),
                    Style::default().fg(Color::DarkGray),
                )]));
            }
        }
    }

    // Hint line — with vim mode on, show the modal-mode legend and a dim
    // `-- INSERT --` while typing (mirrors the popup search-bar convention).
    let hint = if vim_enabled && state.vim_search.insert {
        "-- INSERT --   Esc: exit insert   Enter: submit"
    } else if vim_enabled {
        "  i: type   Tab/jk: next   Enter: submit   Esc: cancel"
    } else {
        "  Tab: next field   Enter: submit   Esc: cancel"
    };
    lines.push(Line::from(""));
    lines.push(Line::from(vec![Span::styled(
        hint,
        Style::default().fg(Color::DarkGray),
    )]));

    // Size the dialog to the content (clamped to the terminal).
    let dialog_h = (lines.len() as u16 + 2)
        .min(area.height.saturating_sub(2))
        .max(12)
        .min(area.height);
    let x = area.x + (area.width.saturating_sub(dialog_w)) / 2;
    let y = area.y + (area.height.saturating_sub(dialog_h)) / 2;
    let dialog_area = Rect {
        x,
        y,
        width: dialog_w,
        height: dialog_h,
    };

    Clear.render(dialog_area, buf);

    let title = format!(" {} — Input Required ", state.server_name);
    Block::default()
        .title(Span::styled(
            title,
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan))
        .render(dialog_area, buf);

    let inner = Rect {
        x: dialog_area.x + 2,
        y: dialog_area.y + 1,
        width: dialog_area.width.saturating_sub(4),
        height: dialog_area.height.saturating_sub(2),
    };

    // Scroll so the focused field stays visible when the form overflows;
    // otherwise the top of the form is shown.
    let total = lines.len();
    let visible_h = inner.height as usize;
    let scroll = if total > visible_h {
        active_start.min(total - visible_h)
    } else {
        0
    };
    let visible_lines: Vec<Line> = lines.into_iter().skip(scroll).collect();
    Paragraph::new(visible_lines).render(inner, buf);
}

fn render_field_value_lines<'a>(
    field: &'a ElicitationField,
    focused: bool,
    width: usize,
    wrap_w: usize,
) -> Vec<Line<'a>> {
    let input_bg = if focused {
        Color::Rgb(30, 30, 60)
    } else {
        Color::Rgb(20, 20, 30)
    };
    let input_fg = if focused { Color::White } else { Color::Gray };
    let value_style = Style::default().fg(input_fg).bg(input_bg);

    match &field.kind {
        ElicitationFieldKind::Text { .. } | ElicitationFieldKind::Url => {
            if field.value.is_empty() && !focused {
                let padded = format!("   {:<width$}", "(empty)", width = width.saturating_sub(3));
                return vec![Line::from(vec![Span::styled(padded, value_style)])];
            }
            let cursor = field.cursor.min(field.value.len());
            let layout = WrappedInput::layout(&field.value, cursor, wrap_w.max(1));
            let mut out = Vec::new();
            for (i, text) in layout.lines.iter().enumerate() {
                let mut spans = vec![Span::styled("   ".to_string(), value_style)];
                if focused && i == layout.cursor_row {
                    let (before, after) = split_at_display_col(text, layout.cursor_col);
                    if !before.is_empty() {
                        spans.push(Span::styled(before, value_style));
                    }
                    spans.push(Span::styled("█".to_string(), value_style));
                    if !after.is_empty() {
                        spans.push(Span::styled(after, value_style));
                    }
                } else {
                    spans.push(Span::styled(text.clone(), value_style));
                }
                out.push(Line::from(spans));
            }
            out
        }

        ElicitationFieldKind::Enum { options } => {
            let label = options
                .iter()
                .find(|(v, _)| *v == field.value)
                .map(|(_, l)| l.as_str())
                .unwrap_or(field.value.as_str());
            let hint = if focused {
                " ◀ ▶ arrows to change"
            } else {
                ""
            };
            vec![Line::from(vec![
                Span::styled("   ", Style::default()),
                Span::styled(
                    format!(" {label} "),
                    Style::default()
                        .fg(Color::White)
                        .bg(input_bg)
                        .add_modifier(if focused {
                            Modifier::BOLD
                        } else {
                            Modifier::empty()
                        }),
                ),
                Span::styled(hint, Style::default().fg(Color::DarkGray)),
            ])]
        }

        ElicitationFieldKind::MultiEnum { options, checked } => {
            let sub_cursor: usize = field.value.parse().unwrap_or(0);
            let mut spans: Vec<Span> = vec![Span::raw("   ")];
            for (i, ((v, lbl), &is_checked)) in options.iter().zip(checked.iter()).enumerate() {
                let on_cursor = focused && i == sub_cursor;
                let check = if is_checked { "[x] " } else { "[ ] " };
                let style = if on_cursor {
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD)
                } else if is_checked {
                    Style::default().fg(Color::Green)
                } else {
                    Style::default().fg(Color::Gray)
                };
                let _ = v; // suppress unused warning
                spans.push(Span::styled(format!("{check}{lbl}  "), style));
            }
            vec![Line::from(spans)]
        }

        ElicitationFieldKind::Boolean => {
            let checked = field.value == "true";
            let (yes_style, no_style) = if checked {
                (
                    Style::default()
                        .fg(Color::Black)
                        .bg(Color::Green)
                        .add_modifier(Modifier::BOLD),
                    Style::default().fg(Color::DarkGray),
                )
            } else {
                (
                    Style::default().fg(Color::DarkGray),
                    Style::default()
                        .fg(Color::Black)
                        .bg(Color::Red)
                        .add_modifier(Modifier::BOLD),
                )
            };
            let hint = if focused {
                " Space/Enter to toggle"
            } else {
                ""
            };
            vec![Line::from(vec![
                Span::raw("   "),
                Span::styled(" Yes ", yes_style),
                Span::raw("  "),
                Span::styled(" No ", no_style),
                Span::styled(hint, Style::default().fg(Color::DarkGray)),
            ])]
        }
    }
}

/// Simple word-wrap helper for the request message.
fn wrap_str(s: &str, width: usize) -> Vec<String> {
    if width == 0 {
        return vec![s.to_string()];
    }
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in s.split_whitespace() {
        if current.is_empty() {
            current = word.to_string();
        } else if current.len() + 1 + word.len() <= width {
            current.push(' ');
            current.push_str(word);
        } else {
            lines.push(current.clone());
            current = word.to_string();
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::layout::Rect;

    fn make_dialog() -> ElicitationDialogState {
        let mut s = ElicitationDialogState::new();
        s.show(
            "test-server",
            Some("Please provide your credentials"),
            vec![
                ElicitationField::text("username", "Username"),
                ElicitationField::boolean("remember", "Remember me"),
                ElicitationField::enum_field(
                    "env",
                    "Environment",
                    vec![
                        ("prod".to_string(), "Production".to_string()),
                        ("dev".to_string(), "Development".to_string()),
                        ("staging".to_string(), "Staging".to_string()),
                    ],
                ),
            ],
        );
        s
    }

    #[test]
    fn elicitation_show_sets_visible() {
        let s = make_dialog();
        assert!(s.visible);
        assert_eq!(s.server_name, "test-server");
        assert_eq!(s.fields.len(), 3);
    }

    #[test]
    fn elicitation_cancel_produces_result() {
        let mut s = make_dialog();
        s.cancel();
        assert!(!s.visible);
        let result = s.take_result();
        assert!(matches!(result, Some(ElicitationResult::Cancelled)));
    }

    #[test]
    fn elicitation_submit_with_required_empty_fails() {
        let mut s = make_dialog();
        // username is required and empty — submit should fail
        let ok = s.submit();
        assert!(!ok, "submit should fail when required text field is empty");
        assert!(s.visible, "dialog should stay open after failed submit");
        assert!(s.fields[0].error.is_some());
    }

    #[test]
    fn elicitation_submit_with_required_filled_succeeds() {
        let mut s = make_dialog();
        s.fields[0].value = "alice".to_string();
        let ok = s.submit();
        assert!(ok);
        assert!(!s.visible);
        let result = s.take_result();
        if let Some(ElicitationResult::Submitted(map)) = result {
            assert_eq!(
                map.get("username"),
                Some(&serde_json::Value::String("alice".to_string()))
            );
        } else {
            panic!("expected Submitted result");
        }
    }

    #[test]
    fn elicitation_boolean_toggle() {
        let mut s = make_dialog();
        s.active_field = 1; // remember field (boolean)
        assert_eq!(s.fields[1].value, "false");
        s.toggle_active();
        assert_eq!(s.fields[1].value, "true");
        s.toggle_active();
        assert_eq!(s.fields[1].value, "false");
    }

    #[test]
    fn elicitation_boolean_json_value() {
        let mut f = ElicitationField::boolean("confirm", "Confirm");
        f.value = "true".to_string();
        assert_eq!(f.json_value(), serde_json::Value::Bool(true));
        f.value = "false".to_string();
        assert_eq!(f.json_value(), serde_json::Value::Bool(false));
    }

    #[test]
    fn elicitation_enum_cycle_next() {
        let mut s = make_dialog();
        s.active_field = 2; // env enum
        assert_eq!(s.fields[2].value, "prod");
        s.cycle_enum_next();
        assert_eq!(s.fields[2].value, "dev");
        s.cycle_enum_next();
        assert_eq!(s.fields[2].value, "staging");
        s.cycle_enum_next(); // wraps back to first
        assert_eq!(s.fields[2].value, "prod");
    }

    #[test]
    fn elicitation_enum_cycle_prev() {
        let mut s = make_dialog();
        s.active_field = 2;
        s.cycle_enum_prev(); // wraps to last
        assert_eq!(s.fields[2].value, "staging");
        s.cycle_enum_prev();
        assert_eq!(s.fields[2].value, "dev");
    }

    #[test]
    fn elicitation_field_navigation() {
        let mut s = make_dialog();
        assert_eq!(s.active_field, 0);
        s.next_field();
        assert_eq!(s.active_field, 1);
        s.next_field();
        assert_eq!(s.active_field, 2);
        s.next_field(); // wraps
        assert_eq!(s.active_field, 0);
        s.prev_field(); // wraps backward
        assert_eq!(s.active_field, 2);
    }

    #[test]
    fn elicitation_text_insert_backspace() {
        let mut s = make_dialog();
        s.active_field = 0;
        s.insert_char('a');
        s.insert_char('l');
        s.insert_char('i');
        s.insert_char('c');
        s.insert_char('e');
        assert_eq!(s.fields[0].value, "alice");
        s.backspace();
        assert_eq!(s.fields[0].value, "alic");
    }

    #[test]
    fn elicitation_multi_enum() {
        let mut s = ElicitationDialogState::new();
        s.show(
            "srv",
            None::<String>,
            vec![ElicitationField {
                name: "opts".to_string(),
                title: "Options".to_string(),
                description: None,
                kind: ElicitationFieldKind::MultiEnum {
                    options: vec![
                        ("a".to_string(), "Alpha".to_string()),
                        ("b".to_string(), "Beta".to_string()),
                        ("c".to_string(), "Gamma".to_string()),
                    ],
                    checked: vec![false, false, false],
                },
                value: "0".to_string(), // sub-cursor at index 0
                cursor: 0,
                required: false,
                error: None,
            }],
        );
        s.active_field = 0;
        // Toggle item 0
        s.toggle_active();
        if let ElicitationFieldKind::MultiEnum { checked, .. } = &s.fields[0].kind {
            assert!(checked[0]);
            assert!(!checked[1]);
        }
        // Move sub-cursor to item 2 and toggle
        s.multi_enum_next();
        s.multi_enum_next();
        s.toggle_active();
        if let ElicitationFieldKind::MultiEnum { checked, .. } = &s.fields[0].kind {
            assert!(checked[0]);
            assert!(!checked[1]);
            assert!(checked[2]);
        }
        // Check JSON value
        let v = s.fields[0].json_value();
        if let serde_json::Value::Array(arr) = v {
            assert_eq!(arr.len(), 2);
            assert!(arr.contains(&serde_json::Value::String("a".to_string())));
            assert!(arr.contains(&serde_json::Value::String("c".to_string())));
        } else {
            panic!("expected array");
        }
    }

    #[test]
    fn elicitation_render_smoke() {
        let s = make_dialog();
        let area = Rect {
            x: 0,
            y: 0,
            width: 100,
            height: 30,
        };
        let mut buf = ratatui::buffer::Buffer::empty(area);
        render_elicitation_dialog(&s, area, false, &mut buf);
        let rendered = buf
            .content
            .iter()
            .map(|c| c.symbol())
            .collect::<Vec<_>>()
            .join("");
        assert!(rendered.contains("test-server") || rendered.contains("Input Required"));
    }

    #[test]
    fn elicitation_render_shows_insert_hint_in_vim_insert_mode() {
        let s = make_dialog();
        let area = Rect {
            x: 0,
            y: 0,
            width: 100,
            height: 30,
        };
        let mut buf = ratatui::buffer::Buffer::empty(area);
        // vim on + dialog opened (insert-first) → hint mentions insert mode.
        render_elicitation_dialog(&s, area, true, &mut buf);
        let rendered = buf
            .content
            .iter()
            .map(|c| c.symbol())
            .collect::<Vec<_>>()
            .join("");
        assert!(rendered.contains("-- INSERT --"));
    }

    #[test]
    fn elicitation_not_rendered_when_invisible() {
        let s = ElicitationDialogState::new();
        let area = Rect {
            x: 0,
            y: 0,
            width: 100,
            height: 30,
        };
        let mut buf = ratatui::buffer::Buffer::empty(area);
        render_elicitation_dialog(&s, area, false, &mut buf);
        let rendered = buf
            .content
            .iter()
            .map(|c| c.symbol())
            .collect::<Vec<_>>()
            .join("");
        assert!(!rendered.contains("Input Required"));
    }

    #[test]
    fn elicitation_opens_in_insert_and_resets_on_cancel() {
        let mut s = ElicitationDialogState::new();
        assert!(!s.vim_search.insert, "fresh state is normal mode");
        s.show("srv", None::<String>, vec![]);
        assert!(s.vim_search.insert, "dialog opens in insert (insert-first)");
        s.cancel();
        assert!(!s.vim_search.insert, "cancel resets to normal mode");
    }

    #[test]
    fn wrap_str_short_text_unchanged() {
        let result = wrap_str("hello world", 40);
        assert_eq!(result, vec!["hello world"]);
    }

    #[test]
    fn wrap_str_wraps_at_width() {
        let result = wrap_str("hello world foo bar baz", 12);
        // "hello world" = 11 chars, "foo bar baz" needs further wrapping
        assert!(result.len() > 1);
        for line in &result {
            assert!(line.len() <= 12, "line too long: {line:?}");
        }
    }

    #[test]
    fn elicitation_text_cursor_edits_at_insertion_point() {
        let mut s = ElicitationDialogState::new();
        s.show(
            "srv",
            None::<String>,
            vec![ElicitationField::text("username", "Username")],
        );
        s.active_field = 0;
        for c in "helo".chars() {
            s.insert_char(c);
        }
        s.move_cursor_left(); // between 'l' and 'o'
        s.insert_char('l');
        assert_eq!(s.fields[0].value, "hello");
        assert_eq!(s.fields[0].cursor, 4);

        s.move_cursor_home();
        s.delete_char(); // delete the leading 'h'
        assert_eq!(s.fields[0].value, "ello");

        s.move_cursor_end();
        s.backspace();
        assert_eq!(s.fields[0].value, "ell");
    }

    #[test]
    fn elicitation_arrows_move_text_cursor_but_cycle_enums() {
        let mut s = make_dialog();
        // Field 0 is a Text field: arrows move the cursor.
        s.active_field = 0;
        s.fields[0].value = "ab".to_string();
        s.fields[0].cursor = 2;
        s.arrow_left();
        assert_eq!(s.fields[0].cursor, 1);
        assert_eq!(s.fields[0].value, "ab", "arrows must not alter text");
        // Field 2 is an Enum: arrows cycle the value.
        s.active_field = 2;
        assert_eq!(s.fields[2].value, "prod");
        s.arrow_right();
        assert_eq!(s.fields[2].value, "dev");
    }

    #[test]
    fn long_field_value_and_description_wrap_and_grow_the_dialog() {
        let mut s = ElicitationDialogState::new();
        let long_url = format!("https://example.com/{}tailmarker", "segment/".repeat(12));
        let mut field = ElicitationField::text("endpoint", "Endpoint");
        field.description = Some("descriptionword ".repeat(12) + "desctail");
        s.show("srv", None::<String>, vec![field]);
        s.fields[0].value = long_url.clone();
        s.fields[0].cursor = long_url.len();
        s.active_field = 0;

        let area = Rect {
            x: 0,
            y: 0,
            width: 100,
            height: 40,
        };
        let mut buf = ratatui::buffer::Buffer::empty(area);
        render_elicitation_dialog(&s, area, false, &mut buf);
        let rendered: String = buf.content.iter().map(|c| c.symbol().to_string()).collect();
        assert!(
            rendered.contains("tailmarker"),
            "wrapped URL tail was clipped"
        );
        assert!(
            rendered.contains("desctail"),
            "wrapped description tail was clipped"
        );
    }
}
