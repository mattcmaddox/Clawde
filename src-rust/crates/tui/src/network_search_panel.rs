// network_search_panel.rs — Network & search quick settings overlay.
//
// Opened by bare `/network` or Alt+Shift+S. Shows the session network mode
// (public / private / offline), the web search backend preference, and the
// SearXNG endpoint list. Changes apply and persist immediately.
//
// The panel owns no persistence: key handling returns a `NetworkSearchAction`
// and App applies it through the same paths as `/online`, `/private`,
// `/offline`, and the settings screen.

use std::cell::Cell;

use clawde_core::config::Settings;
use clawde_core::NetworkMode;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

use crate::overlays::{
    begin_modal_frame, modal_header_line_area, render_popup_footer, render_popup_header,
    truncate_to_width, PopupMessageKind, PopupTone, POPUP_WIDTH_WIDE,
};
use crate::theme_colors::{current_palette, ColorPalette};

pub const NETWORK_SEARCH_BACKENDS: [&str; 4] = ["auto", "searxng", "firecrawl", "duckduckgo"];
pub const MODES: [NetworkMode; 3] = [
    NetworkMode::Public,
    NetworkMode::Private,
    NetworkMode::Offline,
];

const ROW_BACKEND_START: usize = 3;
const ROW_URLS: usize = 7;
pub const ROW_COUNT: usize = 8;

/// One selectable row in the panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkSearchRow {
    Mode(NetworkMode),
    Backend(&'static str),
    SearxngUrls,
}

/// A change requested by the panel. App persists it and updates the state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetworkSearchAction {
    ApplyMode(NetworkMode),
    ApplyBackend(String),
    SaveUrls(Vec<String>),
}

pub struct NetworkSearchPanel {
    pub visible: bool,
    pub selected: usize,
    pub mode: NetworkMode,
    /// Saved backend preference: auto, searxng, firecrawl, or duckduckgo.
    pub preferred_backend: String,
    pub searxng_urls: Vec<String>,
    pub last_backend: String,
    /// Effective settings snapshot used for health warnings.
    pub settings: Settings,
    pub health_warning: String,
    pub env_notice: String,
    pub editing_urls: bool,
    pub url_input: String,
    pub url_cursor: usize,
    pub message: Option<(PopupMessageKind, String)>,
    pub last_rect: Cell<Rect>,
}

impl NetworkSearchPanel {
    pub fn new() -> Self {
        Self {
            visible: false,
            selected: 0,
            mode: NetworkMode::default(),
            preferred_backend: "auto".to_string(),
            searxng_urls: Vec::new(),
            last_backend: String::new(),
            settings: Settings::default(),
            health_warning: String::new(),
            env_notice: String::new(),
            editing_urls: false,
            url_input: String::new(),
            url_cursor: 0,
            message: None,
            last_rect: Cell::new(Rect::default()),
        }
    }

    /// Open the panel on the active mode with the effective settings snapshot.
    pub fn open(&mut self, mode: NetworkMode, settings: &Settings, last_backend: &str) {
        self.visible = true;
        self.mode = mode;
        self.settings = settings.clone();
        self.preferred_backend = normalize_backend(&settings.preferred_search_backend).to_string();
        self.searxng_urls = settings.searxng_urls.clone();
        self.last_backend = last_backend.to_string();
        self.selected = mode_row(mode);
        self.editing_urls = false;
        self.url_input.clear();
        self.url_cursor = 0;
        self.message = None;
        self.env_notice = search_env_notice();
        self.refresh_warning();
    }

    pub fn close(&mut self) {
        self.visible = false;
        self.editing_urls = false;
        self.url_input.clear();
        self.url_cursor = 0;
        self.message = None;
    }

    pub fn selected_row(&self) -> NetworkSearchRow {
        row_at(self.selected)
    }

    pub fn select_prev(&mut self) {
        if self.selected == 0 {
            self.selected = ROW_COUNT - 1;
        } else {
            self.selected -= 1;
        }
    }

    pub fn select_next(&mut self) {
        self.selected = (self.selected + 1) % ROW_COUNT;
    }

    pub fn set_mode(&mut self, mode: NetworkMode) {
        self.mode = mode;
        self.refresh_warning();
    }

    pub fn set_backend(&mut self, backend: &str) {
        let normalized = normalize_backend(backend).to_string();
        self.settings.preferred_search_backend = normalized.clone();
        self.preferred_backend = normalized;
        self.refresh_warning();
    }

    pub fn set_urls(&mut self, urls: Vec<String>) {
        self.settings.searxng_urls = urls.clone();
        self.searxng_urls = urls;
        self.refresh_warning();
    }

    pub fn set_message(&mut self, kind: PopupMessageKind, text: String) {
        self.message = Some((kind, text));
    }

    pub fn begin_url_edit(&mut self) {
        self.selected = ROW_URLS;
        self.editing_urls = true;
        self.url_input = self.searxng_urls.join(", ");
        self.url_cursor = self.url_input.len();
        self.message = None;
    }

    pub fn cancel_url_edit(&mut self) {
        self.editing_urls = false;
        self.url_input.clear();
        self.url_cursor = 0;
        self.message = None;
    }

    pub fn refresh_warning(&mut self) {
        if self.mode == NetworkMode::Private {
            if resolved_searxng_urls(&self.settings).is_empty() {
                self.health_warning = "Private mode needs a SearXNG endpoint — set the SearXNG endpoint below or SEARXNG_URL."
                    .to_string();
            } else {
                self.health_warning.clear();
            }
            return;
        }
        if self.preferred_backend == "auto" {
            self.health_warning.clear();
            return;
        }
        self.health_warning = match clawde_tools::web_search::check_backend_configured_with_settings(
            &self.preferred_backend,
            &self.settings,
        ) {
            Ok(()) => String::new(),
            Err(message) => format!(
                "Warning: {} not configured — {}",
                self.preferred_backend, message
            ),
        };
    }
}

impl Default for NetworkSearchPanel {
    fn default() -> Self {
        Self::new()
    }
}

fn mode_row(mode: NetworkMode) -> usize {
    match mode {
        NetworkMode::Public => 0,
        NetworkMode::Private => 1,
        NetworkMode::Offline => 2,
    }
}

fn row_at(index: usize) -> NetworkSearchRow {
    match index {
        0 => NetworkSearchRow::Mode(NetworkMode::Public),
        1 => NetworkSearchRow::Mode(NetworkMode::Private),
        2 => NetworkSearchRow::Mode(NetworkMode::Offline),
        3 => NetworkSearchRow::Backend(NETWORK_SEARCH_BACKENDS[0]),
        4 => NetworkSearchRow::Backend(NETWORK_SEARCH_BACKENDS[1]),
        5 => NetworkSearchRow::Backend(NETWORK_SEARCH_BACKENDS[2]),
        6 => NetworkSearchRow::Backend(NETWORK_SEARCH_BACKENDS[3]),
        _ => NetworkSearchRow::SearxngUrls,
    }
}

fn normalize_backend(raw: &str) -> &'static str {
    let value = raw.trim().to_ascii_lowercase();
    match value.as_str() {
        "searxng" => "searxng",
        "firecrawl" => "firecrawl",
        "duckduckgo" => "duckduckgo",
        _ => "auto",
    }
}

/// Endpoints the runtime will actually try: an env override, else saved list.
fn resolved_searxng_urls(settings: &Settings) -> Vec<String> {
    let env_parts: Vec<String> = std::env::var("SEARXNG_URL")
        .ok()
        .map(|value| {
            value
                .split(',')
                .map(str::trim)
                .filter(|part| !part.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let source = if env_parts.is_empty() {
        settings.searxng_urls.clone()
    } else {
        env_parts
    };
    source
        .iter()
        .filter_map(|raw| {
            clawde_tools::web_search::parse_searxng_url_list(raw)
                .ok()
                .and_then(|urls| urls.into_iter().next())
        })
        .collect()
}

fn search_env_notice() -> String {
    let mut parts = Vec::new();
    if let Some(value) = std::env::var("PREFERRED_SEARCH_BACKEND")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
    {
        parts.push(format!(
            "PREFERRED_SEARCH_BACKEND={value} overrides the saved backend"
        ));
    }
    if let Some(value) = std::env::var("SEARXNG_URL")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
    {
        parts.push(format!("SEARXNG_URL={value} overrides saved endpoints"));
    }
    parts.join(" · ")
}

fn mode_display(mode: NetworkMode) -> (&'static str, &'static str) {
    match mode {
        NetworkMode::Public => (
            "Public",
            "Network tools allowed (WebSearch, WebFetch, shell, MCP)",
        ),
        NetworkMode::Private => (
            "Private",
            "WebSearch via strict SearXNG only; other network tools blocked",
        ),
        NetworkMode::Offline => ("Offline", "All network tools blocked"),
    }
}

fn backend_display(backend: &str) -> (&'static str, &'static str) {
    match backend {
        "searxng" => ("SearXNG", "Strict SearXNG, no fallback"),
        "firecrawl" => ("Firecrawl", "Firecrawl Search API key"),
        "duckduckgo" => ("DuckDuckGo", "Instant Answers only"),
        _ => ("Auto", "SearXNG → Firecrawl → DuckDuckGo (may fall back)"),
    }
}

fn prev_char_boundary(value: &str, pos: usize) -> usize {
    value[..pos]
        .char_indices()
        .next_back()
        .map(|(index, _)| index)
        .unwrap_or(0)
}

fn next_char_boundary(value: &str, pos: usize) -> usize {
    if pos >= value.len() {
        return value.len();
    }
    pos + value[pos..].chars().next().map(char::len_utf8).unwrap_or(0)
}

fn insert_url_char(panel: &mut NetworkSearchPanel, c: char) {
    if c.is_control() {
        return;
    }
    panel.url_input.insert(panel.url_cursor, c);
    panel.url_cursor += c.len_utf8();
}

fn backspace_url(panel: &mut NetworkSearchPanel) {
    if panel.url_cursor == 0 {
        return;
    }
    let previous = prev_char_boundary(&panel.url_input, panel.url_cursor);
    panel
        .url_input
        .replace_range(previous..panel.url_cursor, "");
    panel.url_cursor = previous;
}

fn delete_url_char(panel: &mut NetworkSearchPanel) {
    if panel.url_cursor >= panel.url_input.len() {
        return;
    }
    let next = next_char_boundary(&panel.url_input, panel.url_cursor);
    panel.url_input.replace_range(panel.url_cursor..next, "");
}

/// Handle one key while the panel is visible.
pub fn handle_network_search_key(
    panel: &mut NetworkSearchPanel,
    key: KeyEvent,
) -> Option<NetworkSearchAction> {
    if !panel.visible {
        return None;
    }

    if panel.editing_urls {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Esc => panel.cancel_url_edit(),
            KeyCode::Enter => {
                match clawde_tools::web_search::parse_searxng_url_list(&panel.url_input) {
                    Ok(urls) => {
                        panel.editing_urls = false;
                        panel.url_input.clear();
                        panel.url_cursor = 0;
                        return Some(NetworkSearchAction::SaveUrls(urls));
                    }
                    Err(error) => {
                        panel.set_message(PopupMessageKind::Error, error);
                    }
                }
            }
            KeyCode::Backspace => backspace_url(panel),
            KeyCode::Delete => delete_url_char(panel),
            KeyCode::Left => {
                panel.url_cursor = prev_char_boundary(&panel.url_input, panel.url_cursor);
            }
            KeyCode::Right => {
                panel.url_cursor = next_char_boundary(&panel.url_input, panel.url_cursor);
            }
            KeyCode::Home => panel.url_cursor = 0,
            KeyCode::End => panel.url_cursor = panel.url_input.len(),
            KeyCode::Char('u') if ctrl => {
                panel.url_input.clear();
                panel.url_cursor = 0;
            }
            KeyCode::Char(c) if !ctrl && !alt => insert_url_char(panel, c),
            _ => {}
        }
        return None;
    }

    match key.code {
        KeyCode::Esc => panel.close(),
        KeyCode::Enter => match panel.selected_row() {
            NetworkSearchRow::Mode(mode) => {
                return Some(NetworkSearchAction::ApplyMode(mode));
            }
            NetworkSearchRow::Backend(backend) => {
                return Some(NetworkSearchAction::ApplyBackend(backend.to_string()));
            }
            NetworkSearchRow::SearxngUrls => panel.begin_url_edit(),
        },
        KeyCode::Up | KeyCode::Char('k') => panel.select_prev(),
        KeyCode::Down | KeyCode::Char('j') => panel.select_next(),
        KeyCode::Char('e') | KeyCode::Char('E') => panel.begin_url_edit(),
        _ => {}
    }
    None
}

fn message_line(
    kind: PopupMessageKind,
    text: String,
    width: u16,
    p: &ColorPalette,
) -> Line<'static> {
    let color = match kind {
        PopupMessageKind::Error => p.error,
        PopupMessageKind::Success => p.success,
        PopupMessageKind::Warning => p.warning,
        PopupMessageKind::Helper => p.disabled,
    };
    Line::from(Span::styled(
        format!(
            " {}",
            truncate_to_width(&text, width.saturating_sub(1) as usize)
        ),
        Style::default().fg(color),
    ))
}

fn option_row(
    label: &str,
    detail: &str,
    active: bool,
    selected: bool,
    width: u16,
) -> Line<'static> {
    let p = current_palette();
    let bg = if selected { p.selected_bg } else { p.panel_bg };
    let fg = p.text_light;
    let desc_fg = if selected { p.text_light } else { p.disabled };
    let mut spans: Vec<Span> = vec![Span::styled(" ", Style::default().bg(bg))];
    let marker = if active { "● " } else { "  " };
    spans.push(Span::styled(
        format!("{marker}{label:<18}"),
        Style::default().fg(fg).bg(bg).add_modifier(Modifier::BOLD),
    ));
    let fixed: usize = spans
        .iter()
        .map(|span| UnicodeWidthStr::width(span.content.as_ref()))
        .sum();
    let desc_width = (width as usize).saturating_sub(fixed).max(1);
    spans.push(Span::styled(
        truncate_to_width(detail, desc_width),
        Style::default().fg(desc_fg).bg(bg),
    ));
    let used: usize = spans
        .iter()
        .map(|span| UnicodeWidthStr::width(span.content.as_ref()))
        .sum();
    let pad = (width as usize).saturating_sub(used);
    if pad > 0 {
        spans.push(Span::styled(" ".repeat(pad), Style::default().bg(bg)));
    }
    Line::from(spans)
}

fn section_line(title: &str) -> Line<'static> {
    let p = current_palette();
    Line::from(Span::styled(
        format!(" {}", title),
        Style::default().fg(p.accent).add_modifier(Modifier::BOLD),
    ))
}

/// Render the network & search overlay.
pub fn render_network_search_panel(frame: &mut Frame, panel: &NetworkSearchPanel, area: Rect) {
    if !panel.visible {
        return;
    }
    let p = current_palette();
    let (mode_label, _) = mode_display(panel.mode);
    let last = if panel.last_backend.is_empty() {
        "none yet".to_string()
    } else {
        panel.last_backend.clone()
    };

    let warning = !panel.health_warning.is_empty();
    let env_notice = !panel.env_notice.is_empty();
    let has_message = panel.message.is_some();
    let private_notice = panel.mode == NetworkMode::Private;
    let line_count = if panel.editing_urls {
        4 + usize::from(warning) + usize::from(has_message)
    } else {
        11 + usize::from(private_notice)
            + usize::from(warning)
            + usize::from(env_notice)
            + usize::from(has_message)
    };
    let height = line_count as u16 + 5;
    let layout = begin_modal_frame(frame, area, POPUP_WIDTH_WIDE, height, 2, 1);
    panel.last_rect.set(layout.dialog_area);
    render_popup_header(
        frame,
        layout.header_area,
        "Network & search",
        if panel.editing_urls { "editing" } else { "esc" },
        PopupTone::Normal,
    );

    if let Some(subtitle_area) = modal_header_line_area(layout.header_area, 1) {
        let subtitle = truncate_to_width(
            &format!(" {} · last search: {}", mode_label, last),
            subtitle_area.width as usize,
        );
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                subtitle,
                Style::default().fg(p.disabled),
            ))),
            subtitle_area,
        );
    }

    let body_width = layout.body_area.width;
    let mut lines: Vec<Line> = Vec::new();
    if panel.editing_urls {
        lines.push(section_line("SearXNG endpoints"));
        lines.push(Line::from(Span::styled(
            truncate_to_width(
                " Comma-separated http(s) base URLs, tried in order. Enter saves; Esc cancels.",
                body_width as usize,
            ),
            Style::default().fg(p.disabled),
        )));
        lines.push(Line::from(""));
        let input = truncate_to_width(&panel.url_input, body_width.saturating_sub(3) as usize);
        lines.push(Line::from(vec![
            Span::styled(
                " > ",
                Style::default().fg(p.accent).add_modifier(Modifier::BOLD),
            ),
            Span::styled(input, Style::default().fg(p.text_light)),
            Span::styled("█", Style::default().fg(p.accent)),
        ]));
        if warning {
            lines.push(Line::from(Span::styled(
                format!(
                    " {}",
                    truncate_to_width(&panel.health_warning, body_width.saturating_sub(1) as usize)
                ),
                Style::default().fg(p.warning),
            )));
        }
        if let Some((kind, text)) = &panel.message {
            lines.push(message_line(*kind, text.clone(), body_width, &p));
        }
    } else {
        lines.push(section_line("Network mode"));
        for (index, mode) in MODES.iter().enumerate() {
            let (label, detail) = mode_display(*mode);
            lines.push(option_row(
                label,
                detail,
                panel.mode == *mode,
                panel.selected == index,
                body_width,
            ));
        }
        lines.push(Line::from(""));
        lines.push(section_line("Web search"));
        for (offset, backend) in NETWORK_SEARCH_BACKENDS.iter().enumerate() {
            let (label, detail) = backend_display(backend);
            let index = ROW_BACKEND_START + offset;
            lines.push(option_row(
                label,
                detail,
                panel.preferred_backend == *backend,
                panel.selected == index,
                body_width,
            ));
        }
        let url_detail = if panel.searxng_urls.is_empty() {
            "(not set)".to_string()
        } else {
            panel.searxng_urls.join(", ")
        };
        lines.push(option_row(
            "SearXNG endpoint",
            &url_detail,
            false,
            panel.selected == ROW_URLS,
            body_width,
        ));
        if private_notice {
            lines.push(Line::from(Span::styled(
                format!(
                    " {}",
                    truncate_to_width(
                        "Private mode forces SearXNG for WebSearch; other network tools are blocked.",
                        body_width.saturating_sub(1) as usize
                    )
                ),
                Style::default().fg(p.accent),
            )));
        }
        if warning {
            lines.push(Line::from(Span::styled(
                format!(
                    " {}",
                    truncate_to_width(&panel.health_warning, body_width.saturating_sub(1) as usize)
                ),
                Style::default().fg(if panel.mode == NetworkMode::Private {
                    p.error
                } else {
                    p.warning
                }),
            )));
        }
        if env_notice {
            lines.push(Line::from(Span::styled(
                format!(
                    " {}",
                    truncate_to_width(&panel.env_notice, body_width.saturating_sub(1) as usize)
                ),
                Style::default().fg(p.warning),
            )));
        }
        if let Some((kind, text)) = &panel.message {
            lines.push(message_line(*kind, text.clone(), body_width, &p));
        }
    }

    frame.render_widget(
        Paragraph::new(lines).style(Style::default().bg(p.panel_bg)),
        layout.body_area,
    );
    render_popup_footer(
        frame,
        layout.footer_area,
        if panel.editing_urls {
            &[("enter", "save"), ("esc", "cancel")]
        } else {
            &[
                ("j/k", "move"),
                ("enter", "apply"),
                ("e", "edit endpoint"),
                ("esc", "close"),
            ]
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn settings_with_searxng() -> Settings {
        let mut settings = Settings::default();
        settings.preferred_search_backend = "searxng".to_string();
        settings.searxng_urls = vec!["http://searx.example:8765".to_string()];
        settings
    }

    #[test]
    fn opens_on_the_active_mode_and_saved_backend() {
        let mut panel = NetworkSearchPanel::new();
        let settings = settings_with_searxng();
        panel.open(NetworkMode::Private, &settings, "searxng");
        assert!(panel.visible);
        assert_eq!(panel.mode, NetworkMode::Private);
        assert_eq!(panel.selected, 1);
        assert_eq!(panel.preferred_backend, "searxng");
        assert_eq!(panel.searxng_urls, settings.searxng_urls);
        assert_eq!(panel.last_backend, "searxng");
    }

    #[test]
    fn navigation_selects_modes_backends_and_url_row() {
        let mut panel = NetworkSearchPanel::new();
        panel.open(NetworkMode::Public, &Settings::default(), "");
        assert_eq!(panel.selected, 0);
        panel.select_prev();
        assert_eq!(panel.selected_row(), NetworkSearchRow::SearxngUrls);
        panel.select_next();
        assert_eq!(
            panel.selected_row(),
            NetworkSearchRow::Mode(NetworkMode::Public)
        );
        let action = handle_network_search_key(&mut panel, key(KeyCode::Down));
        assert!(action.is_none());
        assert_eq!(
            panel.selected_row(),
            NetworkSearchRow::Mode(NetworkMode::Private)
        );
        let action = handle_network_search_key(&mut panel, key(KeyCode::Enter));
        assert_eq!(
            action,
            Some(NetworkSearchAction::ApplyMode(NetworkMode::Private))
        );
        assert!(panel.visible, "panel stays open after an apply");

        panel.selected = 4;
        let action = handle_network_search_key(&mut panel, key(KeyCode::Enter));
        assert_eq!(
            action,
            Some(NetworkSearchAction::ApplyBackend("searxng".to_string()))
        );
    }

    #[test]
    fn url_edit_validates_and_returns_normalized_list() {
        let mut panel = NetworkSearchPanel::new();
        panel.open(NetworkMode::Public, &settings_with_searxng(), "");
        handle_network_search_key(&mut panel, key(KeyCode::Char('e')));
        assert!(panel.editing_urls);
        assert_eq!(panel.url_input, "http://searx.example:8765");

        panel.url_input = "ftp://bad.example".to_string();
        panel.url_cursor = panel.url_input.len();
        let action = handle_network_search_key(&mut panel, key(KeyCode::Enter));
        assert_eq!(action, None);
        assert!(panel.editing_urls, "invalid URL stays in edit mode");
        assert!(matches!(
            panel.message,
            Some((PopupMessageKind::Error, ref text)) if text.contains("Invalid SearXNG URL")
        ));

        panel.url_input = " http://one.example:8765/ , http://two.example:8765 ".to_string();
        panel.url_cursor = panel.url_input.len();
        let action = handle_network_search_key(&mut panel, key(KeyCode::Enter));
        assert_eq!(
            action,
            Some(NetworkSearchAction::SaveUrls(vec![
                "http://one.example:8765".to_string(),
                "http://two.example:8765".to_string()
            ]))
        );
        assert!(!panel.editing_urls);
    }

    #[test]
    fn url_edit_cancel_and_escape_close_behavior() {
        let mut panel = NetworkSearchPanel::new();
        panel.open(NetworkMode::Public, &Settings::default(), "");
        handle_network_search_key(&mut panel, key(KeyCode::Char('e')));
        assert!(panel.editing_urls);
        handle_network_search_key(&mut panel, key(KeyCode::Esc));
        assert!(!panel.editing_urls);
        assert!(panel.visible, "Esc in edit mode returns to the panel");

        handle_network_search_key(&mut panel, key(KeyCode::Esc));
        assert!(!panel.visible);
    }

    #[test]
    fn typing_into_url_editor_moves_and_backspaces_at_cursor() {
        let mut panel = NetworkSearchPanel::new();
        panel.open(NetworkMode::Public, &Settings::default(), "");
        handle_network_search_key(&mut panel, key(KeyCode::Char('e')));
        for c in "abc".chars() {
            handle_network_search_key(&mut panel, key(KeyCode::Char(c)));
        }
        handle_network_search_key(&mut panel, key(KeyCode::Left));
        handle_network_search_key(&mut panel, key(KeyCode::Backspace));
        assert_eq!(panel.url_input, "ac");
        handle_network_search_key(&mut panel, key(KeyCode::Home));
        handle_network_search_key(&mut panel, key(KeyCode::Delete));
        assert_eq!(panel.url_input, "c");
    }

    #[test]
    fn private_mode_without_searxng_warns() {
        if std::env::var("SEARXNG_URL")
            .ok()
            .is_some_and(|value| !value.trim().is_empty())
        {
            return;
        }
        let mut panel = NetworkSearchPanel::new();
        panel.open(NetworkMode::Private, &Settings::default(), "");
        assert!(panel.health_warning.contains("SearXNG endpoint"));
        panel.set_urls(vec!["http://searx.example:8765".to_string()]);
        assert!(panel.health_warning.is_empty());
    }

    #[test]
    fn renders_title_modes_backends_and_warning() {
        let mut panel = NetworkSearchPanel::new();
        panel.open(NetworkMode::Private, &settings_with_searxng(), "searxng");
        panel.set_message(PopupMessageKind::Success, "Saved.".to_string());
        let backend = TestBackend::new(100, 40);
        let mut terminal = Terminal::new(backend).expect("test terminal");
        terminal
            .draw(|frame| render_network_search_panel(frame, &panel, frame.area()))
            .expect("draw panel");
        let content = terminal.backend().buffer();
        let joined: String = content
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert!(joined.contains("Network & search"), "title rendered");
        assert!(joined.contains("Network mode"), "mode section rendered");
        assert!(joined.contains("Public"));
        assert!(joined.contains("Private"));
        assert!(joined.contains("Offline"));
        assert!(joined.contains("Web search"));
        assert!(joined.contains("SearXNG"));
        assert!(joined.contains("http://searx.example:8765"));
        assert!(joined.contains("forces SearXNG"), "private notice rendered");
        assert!(joined.contains("Saved."), "message rendered");
    }

    #[test]
    fn renders_url_edit_cursor_line() {
        let mut panel = NetworkSearchPanel::new();
        panel.open(NetworkMode::Public, &Settings::default(), "");
        handle_network_search_key(&mut panel, key(KeyCode::Char('e')));
        for c in "http://searx.example:8765".chars() {
            handle_network_search_key(&mut panel, key(KeyCode::Char(c)));
        }
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).expect("test terminal");
        terminal
            .draw(|frame| render_network_search_panel(frame, &panel, frame.area()))
            .expect("draw panel");
        let content = terminal.backend().buffer();
        let joined: String = content
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert!(joined.contains("SearXNG endpoints"));
        assert!(joined.contains("http://searx.example:8765"));
        assert!(joined.contains("enter save"));
    }
}
