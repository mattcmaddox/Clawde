//! Gateway dialog (`/gateway`): set up and control the Clawde gateway.
//!
//! One popup handles the whole personal-LAN setup: generate the bearer key,
//! switch the listen address between loopback and all interfaces, install the
//! systemd `--user` unit, and start/restart/stop it. A user unit is used so no
//! sudo password is required; with lingering enabled it starts at boot.
//!
//! Keys route through `KeyContext::GatewayDialog` (`app.rs`), so the menu is
//! listed in `/keybindings` and rebindable like every other popup.

use std::cell::Cell;

use clawde_core::config::Settings;
use clawde_core::gateway_service::{self, ServiceState, SERVICE_NAME};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;

use crate::overlays::{
    begin_modal_frame, modal_header_line_area, popup_message_line, render_popup_footer,
    render_popup_header, truncate_to_width, PopupMessageKind, PopupTone, POPUP_WIDTH_WIDE,
};
use crate::theme_colors::{current_palette, ColorPalette};

/// Menu actions, in display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GatewayAction {
    SetupLan,
    GenerateKey,
    ToggleLan,
    InstallService,
    ToggleService,
    RestartService,
    ToggleKeyVisibility,
    RefreshStatus,
}

/// Rows rendered in the action list, in display order.
pub const ACTIONS: &[GatewayAction] = &[
    GatewayAction::SetupLan,
    GatewayAction::GenerateKey,
    GatewayAction::ToggleLan,
    GatewayAction::InstallService,
    GatewayAction::ToggleService,
    GatewayAction::RestartService,
    GatewayAction::ToggleKeyVisibility,
    GatewayAction::RefreshStatus,
];

/// State-dependent title and short subtitle for one action row.
fn action_text(action: GatewayAction, state: &GatewayDialogState) -> (&'static str, &'static str) {
    match action {
        GatewayAction::SetupLan => (
            "Set up LAN gateway",
            "create key, listen on LAN, install and start",
        ),
        GatewayAction::GenerateKey => ("New key", "replace the current key"),
        GatewayAction::ToggleLan => {
            if gateway_service::is_lan_listen(&state.listen) {
                (
                    "Turn LAN access off",
                    "keep the port, listen on this computer only",
                )
            } else {
                (
                    "Turn LAN access on",
                    "keep the port, let your devices connect",
                )
            }
        }
        GatewayAction::InstallService => (
            "Install / update service",
            "use this Clawde binary for the service",
        ),
        GatewayAction::ToggleService => {
            if state.service_state == ServiceState::Active {
                ("Stop service", "stop serving; the unit stays installed")
            } else {
                ("Start service", "run the gateway in the background")
            }
        }
        GatewayAction::RestartService => ("Restart service", "reload settings and keys"),
        GatewayAction::ToggleKeyVisibility => {
            if state.show_key {
                ("Hide key", "cover the key again")
            } else {
                ("Show key", "show the key so you can copy it")
            }
        }
        GatewayAction::RefreshStatus => ("Refresh status", "re-read settings and service state"),
    }
}

/// State for the `/gateway` popup.
#[derive(Debug)]
pub struct GatewayDialogState {
    pub visible: bool,
    pub selected: usize,
    pub show_key: bool,
    /// `(message, is_error)` shown above the footer.
    pub notice: Option<(String, bool)>,
    pub listen: String,
    pub allow_non_loopback: bool,
    pub key: String,
    pub key_count: usize,
    pub service_state: ServiceState,
    pub service_enabled: bool,
    pub unit_installed: bool,
    pub unit_path: String,
    pub url: String,
    /// Area used by the modal in the last render (click-outside detection).
    pub last_rect: Cell<Rect>,
}

impl Default for GatewayDialogState {
    fn default() -> Self {
        Self {
            visible: false,
            selected: 0,
            show_key: false,
            notice: None,
            listen: String::new(),
            allow_non_loopback: false,
            key: String::new(),
            key_count: 0,
            service_state: ServiceState::Unknown,
            service_enabled: false,
            unit_installed: false,
            unit_path: String::new(),
            url: String::new(),
            last_rect: Cell::new(Rect::default()),
        }
    }
}

impl GatewayDialogState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Open the popup and reload status from disk and systemd.
    pub fn open(&mut self) {
        self.visible = true;
        self.selected = 0;
        self.show_key = false;
        self.notice = None;
        if let Err(err) = self.reload() {
            self.notice = Some((err, true));
        }
    }

    pub fn close(&mut self) {
        self.visible = false;
    }

    pub fn select_prev(&mut self) {
        if ACTIONS.is_empty() {
            return;
        }
        self.selected = (self.selected + ACTIONS.len() - 1) % ACTIONS.len();
    }

    pub fn select_next(&mut self) {
        if ACTIONS.is_empty() {
            return;
        }
        self.selected = (self.selected + 1) % ACTIONS.len();
    }

    pub fn select_first(&mut self) {
        self.selected = 0;
    }

    pub fn select_last(&mut self) {
        self.selected = ACTIONS.len().saturating_sub(1);
    }

    /// Reload settings and service state into the popup.
    pub fn reload(&mut self) -> Result<(), String> {
        let settings = Settings::load_sync().map_err(|e| format!("cannot load settings: {e}"))?;
        let gateway = &settings.gateway;
        self.listen = gateway.listen.clone();
        self.allow_non_loopback = gateway.allow_non_loopback;
        self.key = gateway_service::first_key(gateway)
            .unwrap_or_default()
            .to_string();
        self.key_count = gateway
            .allowed_keys
            .iter()
            .filter(|key| !key.trim().is_empty())
            .count();
        self.unit_path = gateway_service::unit_path().display().to_string();
        self.unit_installed = gateway_service::unit_path().exists();
        self.service_state = gateway_service::service_state();
        self.service_enabled = gateway_service::is_enabled();
        self.url = gateway_service::client_url(&self.listen);
        Ok(())
    }

    fn current_exe() -> Result<std::path::PathBuf, String> {
        std::env::current_exe().map_err(|e| format!("cannot locate the clawde binary: {e}"))
    }

    fn restart_if_active(&self) -> Result<(), String> {
        if self.unit_installed && self.service_state == ServiceState::Active {
            gateway_service::restart_service()?;
        }
        Ok(())
    }

    /// Run the selected action, refresh the popup, and store the result text.
    pub fn activate_selected(&mut self) {
        let Some(action) = ACTIONS.get(self.selected).copied() else {
            return;
        };
        if action == GatewayAction::ToggleKeyVisibility {
            self.show_key = !self.show_key;
            return;
        }
        let result = match action {
            GatewayAction::SetupLan => self.setup_lan(),
            GatewayAction::GenerateKey => self.generate_key(),
            GatewayAction::ToggleLan => self.toggle_lan(),
            GatewayAction::InstallService => self.install_service(),
            GatewayAction::ToggleService => self.toggle_service(),
            GatewayAction::RestartService => self.service_command(
                gateway_service::restart_service(),
                "Service restarted with the current settings.",
            ),
            GatewayAction::RefreshStatus => match self.reload() {
                Ok(()) => Ok("Status refreshed.".to_string()),
                Err(err) => Err(err),
            },
            GatewayAction::ToggleKeyVisibility => Ok(String::new()),
        };
        match result {
            Ok(message) => {
                if !message.is_empty() {
                    self.notice = Some((message, false));
                }
            }
            Err(err) => self.notice = Some((err, true)),
        }
        // Always refresh after an action. Keep the first error when the reload
        // itself fails, so the user sees the real failure.
        if let Err(err) = self.reload() {
            if self.notice.is_none() {
                self.notice = Some((err, true));
            }
        }
    }

    fn setup_lan(&mut self) -> Result<String, String> {
        let exe = Self::current_exe()?;
        gateway_service::update_gateway_settings(gateway_service::apply_lan_setup)?;
        gateway_service::install_and_start(&exe)?;
        Ok(format!(
            "LAN gateway is ready on port {}.",
            gateway_service::DEFAULT_LAN_PORT
        ))
    }

    fn generate_key(&mut self) -> Result<String, String> {
        gateway_service::update_gateway_settings(|gateway| {
            gateway_service::rotate_key(gateway)?;
            Ok(())
        })?;
        Ok("New key created. Update your devices to use it.".to_string())
    }

    fn toggle_lan(&mut self) -> Result<String, String> {
        let was_lan = gateway_service::is_lan_listen(&self.listen);
        gateway_service::update_gateway_settings(|gateway| {
            gateway_service::apply_lan_toggle(gateway);
            Ok(())
        })?;
        self.restart_if_active()?;
        Ok(if was_lan {
            "LAN access is off. Listening on this computer only.".to_string()
        } else {
            "LAN access is on. Your devices can connect.".to_string()
        })
    }

    fn install_service(&mut self) -> Result<String, String> {
        let exe = Self::current_exe()?;
        gateway_service::install_and_start(&exe)?;
        Ok("Service installed from this Clawde binary and started.".to_string())
    }

    fn toggle_service(&mut self) -> Result<String, String> {
        if self.service_state == ServiceState::Active {
            self.service_command(gateway_service::stop_service(), "Service stopped.")
        } else {
            self.service_command(gateway_service::start_service(), "Service started.")
        }
    }

    fn service_command(&mut self, result: Result<(), String>, ok: &str) -> Result<String, String> {
        result?;
        Ok(ok.to_string())
    }
}

/// Friendly one-line state summary shown under the title.
fn summary_line(state: &GatewayDialogState, p: &ColorPalette) -> (String, Color) {
    if state.service_state == ServiceState::Failed {
        return (
            "Service failed. Restart it below or check its journal.".to_string(),
            p.error,
        );
    }
    if state.unit_installed && state.service_state == ServiceState::Active {
        if state.key.is_empty() {
            return (
                "Running, but there is no key yet. Create one so clients can connect.".to_string(),
                p.warning,
            );
        }
        if gateway_service::is_lan_listen(&state.listen) {
            return (
                "Ready. Your devices can use the URL and key below.".to_string(),
                p.success,
            );
        }
        return (
            "Running on this computer only. Turn on LAN access to share it.".to_string(),
            p.text_light,
        );
    }
    if state.key.is_empty() {
        return (
            "Not set up yet. Run Set up LAN gateway to share Clawde with your devices.".to_string(),
            p.warning,
        );
    }
    if !state.unit_installed {
        return (
            "The key is ready. Install the service to start the gateway.".to_string(),
            p.warning,
        );
    }
    match state.service_state {
        ServiceState::Activating => ("Starting the service...".to_string(), p.warning),
        ServiceState::Unknown => (
            "Service state is unknown. Refresh or check systemd.".to_string(),
            p.warning,
        ),
        _ => (
            "The service is stopped. Start it to serve other devices.".to_string(),
            p.warning,
        ),
    }
}

fn service_word(state: ServiceState) -> &'static str {
    match state {
        ServiceState::Active => "running",
        ServiceState::Inactive => "stopped",
        ServiceState::Failed => "failed",
        ServiceState::Activating => "starting",
        ServiceState::Unknown => "unknown",
    }
}

fn info_line(p: &ColorPalette, label: &str, value: &str, value_color: Color) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!(" {label:<7} "), Style::default().fg(p.disabled)),
        Span::styled(value.to_string(), Style::default().fg(value_color)),
    ])
}

/// Render the `/gateway` popup.
pub fn render_gateway_dialog(frame: &mut Frame, state: &GatewayDialogState) {
    if !state.visible {
        return;
    }
    let area = frame.area();
    let p = current_palette();
    let layout = begin_modal_frame(frame, area, POPUP_WIDTH_WIDE, 22, 2, 1);
    state.last_rect.set(layout.dialog_area);
    let tone = if state.service_state == ServiceState::Failed {
        PopupTone::Danger
    } else {
        PopupTone::Normal
    };
    render_popup_header(frame, layout.header_area, "Gateway", "esc", tone);
    if let Some(subtitle_area) = modal_header_line_area(layout.header_area, 1) {
        let (summary, color) = summary_line(state, &p);
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                format!(" {summary}"),
                Style::default().fg(color),
            ))),
            subtitle_area,
        );
    }

    let buf = frame.buffer_mut();
    let body = layout.body_area;
    if body.height == 0 || body.width == 0 {
        return;
    }
    let value_width = body.width.saturating_sub(10) as usize;

    let (service_value, service_color) = if !state.unit_installed {
        ("not installed".to_string(), p.disabled)
    } else {
        let mode = if state.service_enabled {
            "starts at boot"
        } else {
            "manual start"
        };
        let color = match state.service_state {
            ServiceState::Active => p.success,
            ServiceState::Failed => p.error,
            _ => p.warning,
        };
        (
            format!("{} \u{00b7} {}", service_word(state.service_state), mode),
            color,
        )
    };
    let (key_value, key_color) = if state.key.is_empty() {
        ("none yet".to_string(), p.warning)
    } else {
        let shown = if state.show_key {
            state.key.clone()
        } else {
            format!("{} (hidden)", gateway_service::mask_key(&state.key))
        };
        let extra = if state.key_count > 1 {
            format!(" +{} more", state.key_count - 1)
        } else {
            String::new()
        };
        let color = if state.show_key {
            p.accent
        } else {
            p.text_light
        };
        (format!("{shown}{extra}"), color)
    };
    let listen_value = format!(
        "{} ({})",
        state.listen,
        if gateway_service::is_lan_listen(&state.listen) {
            "LAN"
        } else {
            "this computer only"
        }
    );
    let unit_value = if state.unit_path.is_empty() {
        gateway_service::unit_path().display().to_string()
    } else {
        state.unit_path.clone()
    };

    let info: [(&str, String, Color); 5] = [
        ("Service", service_value, service_color),
        ("Listens", listen_value, p.text_light),
        ("Clients", state.url.clone(), p.text_light),
        ("Key", key_value, key_color),
        ("Unit", unit_value, p.disabled),
    ];
    let mut y = body.y;
    let bottom = body.y + body.height;
    for (label, value, color) in info {
        if y >= bottom {
            break;
        }
        let value = truncate_to_width(&value, value_width);
        let line = info_line(&p, label, &value, color);
        buf.set_line(body.x, y, &line, body.width);
        y += 1;
    }

    // One blank row, then the action list. The last body row is reserved for
    // the notice message.
    let notice_row = bottom.saturating_sub(1);
    y += 1;
    for (idx, action) in ACTIONS.iter().enumerate() {
        if y >= notice_row {
            break;
        }
        let (title, subtitle) = action_text(*action, state);
        let selected = idx == state.selected;
        if selected {
            buf.set_style(
                Rect {
                    x: body.x,
                    y,
                    width: body.width,
                    height: 1,
                },
                Style::default().bg(p.selected_bg),
            );
        }
        let marker_style = Style::default()
            .fg(if selected { p.accent } else { p.disabled })
            .bg(if selected { p.selected_bg } else { p.panel_bg })
            .add_modifier(Modifier::BOLD);
        let title_style = Style::default()
            .fg(p.text_light)
            .bg(if selected { p.selected_bg } else { p.panel_bg })
            .add_modifier(if selected {
                Modifier::BOLD
            } else {
                Modifier::empty()
            });
        let subtitle_style = Style::default()
            .fg(if selected { p.text_light } else { p.disabled })
            .bg(if selected { p.selected_bg } else { p.panel_bg });
        let line = Line::from(vec![
            Span::styled(if selected { " \u{25b8} " } else { "   " }, marker_style),
            Span::styled(title.to_string(), title_style),
            Span::styled("  ", subtitle_style),
            Span::styled(subtitle.to_string(), subtitle_style),
        ]);
        buf.set_line(body.x, y, &line, body.width);
        y += 1;
    }

    if let Some((message, is_error)) = &state.notice {
        let kind = if *is_error {
            PopupMessageKind::Error
        } else {
            PopupMessageKind::Success
        };
        let clipped = truncate_to_width(message, body.width.saturating_sub(2) as usize);
        let line = popup_message_line(&clipped, kind);
        buf.set_line(body.x, notice_row, &line, body.width);
    }

    render_popup_footer(
        frame,
        layout.footer_area,
        &[
            ("\u{2191}\u{2193}", "move"),
            ("enter", "run"),
            ("esc", "close"),
        ],
    );
}

/// Name of the unit managed by this popup, for status messages and tests.
pub const MANAGED_UNIT: &str = SERVICE_NAME;

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    #[test]
    fn navigation_wraps_and_clamps() {
        let mut state = GatewayDialogState::new();
        state.select_prev();
        assert_eq!(state.selected, ACTIONS.len() - 1);
        state.select_next();
        assert_eq!(state.selected, 0);
        state.select_last();
        assert_eq!(state.selected, ACTIONS.len() - 1);
        state.select_first();
        assert_eq!(state.selected, 0);
    }

    #[test]
    fn toggle_key_visibility_does_not_call_systemd() {
        let mut state = GatewayDialogState::new();
        state.selected = ACTIONS
            .iter()
            .position(|action| *action == GatewayAction::ToggleKeyVisibility)
            .unwrap();
        state.activate_selected();
        assert!(state.show_key);
        state.activate_selected();
        assert!(!state.show_key);
    }

    #[test]
    fn managed_unit_name_matches_core() {
        assert_eq!(MANAGED_UNIT, "clawde-gateway.service");
    }

    #[test]
    fn action_labels_follow_state() {
        let mut state = GatewayDialogState::new();
        state.listen = "0.0.0.0:8792".into();
        state.service_state = ServiceState::Active;
        assert_eq!(
            action_text(GatewayAction::ToggleLan, &state).0,
            "Turn LAN access off"
        );
        assert_eq!(
            action_text(GatewayAction::ToggleService, &state).0,
            "Stop service"
        );
        state.service_state = ServiceState::Inactive;
        assert_eq!(
            action_text(GatewayAction::ToggleService, &state).0,
            "Start service"
        );
        state.show_key = true;
        assert_eq!(
            action_text(GatewayAction::ToggleKeyVisibility, &state).0,
            "Hide key"
        );
    }

    #[test]
    fn render_shows_friendly_setup_summary() {
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        let mut state = GatewayDialogState::new();
        state.visible = true;
        state.listen = "127.0.0.1:8787".into();
        state.url = "http://127.0.0.1:8787/v1".into();
        terminal
            .draw(|frame| render_gateway_dialog(frame, &state))
            .unwrap();
        let content: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol().chars().next().unwrap_or(' '))
            .collect();
        assert!(content.contains("Gateway"));
        assert!(content.contains("Not set up yet"));
        assert!(content.contains("Set up LAN gateway"));
    }
}
