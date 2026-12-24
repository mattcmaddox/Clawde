// export_dialog.rs — Format picker dialog for /export command.
//
// Shows a format picker (JSON | Markdown | Plain text | Clipboard). On confirm,
// the caller writes the file or copies the transcript.

use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};
use ratatui::Frame;

use crate::overlays::{
    begin_modal_frame, modal_header_line_area, render_popup_footer, render_popup_header, PopupTone,
    POPUP_WIDTH_STANDARD,
};
use crate::theme_colors::{current_palette, ColorPalette};

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExportFormat {
    #[default]
    Json,
    Markdown,
    PlainText,
    Clipboard,
}

#[derive(Debug, Default, Clone)]
pub struct ExportDialogState {
    pub visible: bool,
    pub selected: ExportFormat,
}

impl ExportDialogState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn open(&mut self) {
        self.visible = true;
        self.selected = ExportFormat::default();
    }

    pub fn dismiss(&mut self) {
        self.visible = false;
    }

    pub fn toggle(&mut self) {
        self.selected = match self.selected {
            ExportFormat::Json => ExportFormat::Markdown,
            ExportFormat::Markdown => ExportFormat::PlainText,
            ExportFormat::PlainText => ExportFormat::Clipboard,
            ExportFormat::Clipboard => ExportFormat::Json,
        };
    }
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

pub fn render_export_dialog(frame: &mut Frame, state: &ExportDialogState, area: Rect) {
    if !state.visible {
        return;
    }

    let p = current_palette();
    let layout = begin_modal_frame(frame, area, POPUP_WIDTH_STANDARD, 16, 2, 1);
    render_popup_header(
        frame,
        layout.header_area,
        "Export conversation",
        "esc",
        PopupTone::Normal,
    );
    if let Some(subtitle_area) = modal_header_line_area(layout.header_area, 1) {
        frame.render_widget(
            Paragraph::new(Line::from(vec![Span::styled(
                " Choose a format to export this session.",
                Style::default().fg(p.disabled),
            )])),
            subtitle_area,
        );
    }

    let lines: Vec<Line<'static>> = vec![
        Line::from(""),
        export_option_row(
            "1",
            "JSON",
            "Structured export for tooling and replay",
            state.selected == ExportFormat::Json,
            layout.body_area.width,
            &p,
        ),
        Line::from(""),
        export_option_row(
            "2",
            "Markdown",
            "Readable transcript for docs and sharing",
            state.selected == ExportFormat::Markdown,
            layout.body_area.width,
            &p,
        ),
        Line::from(""),
        export_option_row(
            "3",
            "Plain text",
            "Portable transcript for terminals and plain files",
            state.selected == ExportFormat::PlainText,
            layout.body_area.width,
            &p,
        ),
        Line::from(""),
        export_option_row(
            "4",
            "Clipboard",
            "Copy transcript to system clipboard",
            state.selected == ExportFormat::Clipboard,
            layout.body_area.width,
            &p,
        ),
        Line::from(""),
        Line::from(vec![Span::styled(
            " Saved to ./claude-export-<timestamp>.<ext>  or  copy to clipboard",
            Style::default().fg(p.disabled),
        )]),
    ];

    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .style(Style::default().bg(p.panel_bg)),
        layout.body_area,
    );
    render_popup_footer(
        frame,
        layout.footer_area,
        &[
            ("tab/←/→", "switch"),
            ("enter", "export"),
            ("1-4", "choose"),
        ],
    );
}

fn export_option_row(
    key: &str,
    label: &str,
    description: &str,
    selected: bool,
    width: u16,
    p: &ColorPalette,
) -> Line<'static> {
    let bg = if selected { p.accent } else { p.panel_bg };
    let fg = if selected { p.panel_bg } else { p.text_light };
    let desc_fg = if selected { p.panel_bg } else { p.disabled };
    let mut spans = vec![
        Span::styled(format!(" [{}] ", key), Style::default().fg(desc_fg).bg(bg)),
        Span::styled(
            label.to_string(),
            Style::default().fg(fg).bg(bg).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("  {}", description),
            Style::default().fg(desc_fg).bg(bg),
        ),
    ];
    let used: usize = spans
        .iter()
        .map(|span| unicode_width::UnicodeWidthStr::width(span.content.as_ref()))
        .sum();
    let pad = width.saturating_sub(used as u16) as usize;
    if pad > 0 {
        spans.push(Span::styled(" ".repeat(pad), Style::default().bg(bg)));
    }
    Line::from(spans)
}

// ---------------------------------------------------------------------------
// Export helpers
// ---------------------------------------------------------------------------

pub fn export_as_markdown(
    messages: &[clawde_core::types::Message],
    session_title: Option<&str>,
) -> String {
    use clawde_core::types::Role;
    let mut out = String::new();
    if let Some(title) = session_title {
        out.push_str(&format!("# {}\n\n", title));
    } else {
        out.push_str("# Clawde Conversation Export\n\n");
    }
    for msg in messages {
        let label = match msg.role {
            Role::User => "**User**",
            Role::Assistant => "**Clawde**",
        };
        let text = msg.get_all_text();
        out.push_str(&format!("{}\n\n{}\n\n---\n\n", label, text));
    }
    out
}

/// Render a readable transcript without Markdown or JSON syntax.
pub fn export_as_plain_text(
    messages: &[clawde_core::types::Message],
    session_title: Option<&str>,
) -> String {
    use clawde_core::types::Role;

    let mut out = String::new();
    out.push_str(session_title.unwrap_or("Clawde Conversation Export"));
    out.push('\n');
    out.push_str("=========================\n\n");

    for (index, msg) in messages.iter().enumerate() {
        let label = match msg.role {
            Role::User => "User",
            Role::Assistant => "Clawde",
        };
        if index > 0 {
            out.push_str("\n-------------------------\n\n");
        }
        out.push_str(label);
        out.push_str(":\n");
        out.push_str(&msg.get_all_text());
        out.push('\n');
    }
    out
}

pub fn export_as_json(
    messages: &[clawde_core::types::Message],
    session_title: Option<&str>,
) -> serde_json::Value {
    use clawde_core::types::Role;
    let items: Vec<serde_json::Value> = messages
        .iter()
        .map(|m| {
            serde_json::json!({
                "role": match m.role { Role::User => "user", Role::Assistant => "assistant" },
                "content": m.get_all_text(),
            })
        })
        .collect();
    serde_json::json!({
        "title": session_title,
        "messages": items,
        "exported_at": chrono::Local::now().to_rfc3339(),
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    #[test]
    fn export_dialog_defaults_hidden() {
        let state = ExportDialogState::new();
        assert!(!state.visible);
        assert_eq!(state.selected, ExportFormat::Json);
    }

    #[test]
    fn export_dialog_open() {
        let mut state = ExportDialogState::new();
        state.open();
        assert!(state.visible);
    }

    #[test]
    fn export_dialog_toggle() {
        let mut state = ExportDialogState::new();
        state.open();
        assert_eq!(state.selected, ExportFormat::Json);
        state.toggle();
        assert_eq!(state.selected, ExportFormat::Markdown);
        state.toggle();
        assert_eq!(state.selected, ExportFormat::PlainText);
        state.toggle();
        assert_eq!(state.selected, ExportFormat::Clipboard);
        state.toggle();
        assert_eq!(state.selected, ExportFormat::Json);
    }

    #[test]
    fn plain_text_export_is_readable_and_unformatted() {
        let messages = vec![
            clawde_core::types::Message::user("hello"),
            clawde_core::types::Message::assistant("world"),
        ];
        let text = export_as_plain_text(&messages, Some("Test session"));
        assert!(text.starts_with("Test session\n"));
        assert!(text.contains("User:\nhello"));
        assert!(text.contains("Clawde:\nworld"));
        assert!(!text.contains("**User**"));
        assert!(!text.contains("```"));
    }

    #[test]
    fn export_dialog_renders_without_panic() {
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        let mut state = ExportDialogState::new();
        state.open();
        terminal
            .draw(|frame| {
                render_export_dialog(frame, &state, frame.area());
            })
            .unwrap();
        let content: String = terminal
            .backend()
            .buffer()
            .clone()
            .content()
            .iter()
            .map(|c| c.symbol().chars().next().unwrap_or(' '))
            .collect();
        assert!(content.contains("Export") || content.contains("JSON"));
    }

    #[test]
    fn export_dialog_hidden_renders_nothing() {
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let state = ExportDialogState::new();
        let before = terminal.backend().buffer().clone();
        terminal
            .draw(|frame| {
                render_export_dialog(frame, &state, frame.area());
            })
            .unwrap();
        assert_eq!(terminal.backend().buffer().content(), before.content());
    }
}
