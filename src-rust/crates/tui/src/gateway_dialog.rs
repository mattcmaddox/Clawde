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
use clawde_core::gateway_service::{self, SERVICE_NAME};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::Frame;

use crate::overlays::{
    begin_modal_frame, popup_message_line, render_popup_footer, render_popup_header,
    truncate_to_width, PopupMessageKind, PopupTone, POPUP_WIDTH_WIDE,
};
use crate::theme_colors::{current_palette, ColorPalette};

/// Menu actions, in display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GatewayAction {
    SetupLan,
    GenerateKey,
    ToggleLan,
    InstallService,
    StartService,
    RestartService,
    StopService,
    ToggleKeyVisibility,
    RefreshStatus,
}

/// Rows rendered in the action list: `(action, title, subtitle)`.
pub const ACTIONS: &[(GatewayAction, &str, &str)] = &[
    (
        GatewayAction::SetupLan,
        "Set up LAN gateway",
        "key, LAN listen, install and start service",
    ),
    (
        GatewayAction::GenerateKey,
        "Generate new key",
        "replace the bearer key",
    ),
    (
        GatewayAction::ToggleLan,
        "Toggle LAN access",
        "0.0.0.0 or 127.0.0.1 on the same port",
    ),
    (
        GatewayAction::InstallService,
        "Install / update service",
        "write systemd user unit and start it",
    ),
    (
        GatewayAction::StartService,
        "Start service",
        "systemctl --user start",
    ),
    (
        GatewayAction::RestartService,
        "Restart service",
        "pick up settings changes",
    ),
    (
        GatewayAction::StopService,
        "Stop service",
        "leave the unit installed",
    ),
    (
        GatewayAction::ToggleKeyVisibility,
        "Show / hide key",
        "reveal the bearer key in this popup",
    ),
    (
        GatewayAction::RefreshStatus,
        "Refresh status",
        "re-read settings and service state",
    ),
];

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
    pub service_state: gateway_service::ServiceState,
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
            service_state: gateway_service::ServiceState::Unknown,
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
        self.url = self.build_url();
        Ok(())
    }

    fn build_url(&self) -> String {
        let Some(port) = gateway_service::listen_port(&self.listen) else {
            return format!("http://{}/v1", self.listen);
        };
        if gateway_service::is_lan_listen(&self.listen) {
            match gateway_service::local_ipv4() {
                Some(ip) => format!("http://{ip}:{port}/v1"),
                None => format!("http://<host-ip>:{port}/v1"),
            }
        } else {
            format!("http://127.0.0.1:{port}/v1")
        }
    }

    fn current_exe() -> Result<std::path::PathBuf, String> {
        std::env::current_exe().map_err(|e| format!("cannot locate the clawde binary: {e}"))
    }

    fn restart_if_active(&self) -> Result<(), String> {
        if self.unit_installed && self.service_state == gateway_service::ServiceState::Active {
            gateway_service::restart_service()?;
        }
        Ok(())
    }

    /// Run the selected action, refresh the popup, and store the result text.
    pub fn activate_selected(&mut self) {
        let Some((action, _, _)) = ACTIONS.get(self.selected).copied() else {
            return;
        };
        if action == GatewayAction::ToggleKeyVisibility {
            self.show_key = !self.show_key;
            return;
        }
        let result =
            match action {
                GatewayAction::SetupLan => self.setup_lan(),
                GatewayAction::GenerateKey => self.generate_key(),
                GatewayAction::ToggleLan => self.toggle_lan(),
                GatewayAction::InstallService => self.install_service(),
                GatewayAction::StartService => self
                    .service_command(gateway_service::start_service(), "Gateway service started."),
                GatewayAction::RestartService => self.service_command(
                    gateway_service::restart_service(),
                    "Gateway service restarted.",
                ),
                GatewayAction::StopService => self
                    .service_command(gateway_service::stop_service(), "Gateway service stopped."),
                GatewayAction::RefreshStatus => {
                    let result = self.reload();
                    match result {
                        Ok(()) => Ok("Status refreshed.".to_string()),
                        Err(err) => Err(err),
                    }
                }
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
            "LAN gateway set up on port {}.",
            gateway_service::DEFAULT_LAN_PORT
        ))
    }

    fn generate_key(&mut self) -> Result<String, String> {
        gateway_service::update_gateway_settings(|gateway| {
            gateway_service::rotate_key(gateway)?;
            Ok(())
        })?;
        Ok("Generated a new gateway key.".to_string())
    }

    fn toggle_lan(&mut self) -> Result<String, String> {
        let was_lan = gateway_service::is_lan_listen(&self.listen);
        gateway_service::update_gateway_settings(|gateway| {
            gateway_service::apply_lan_toggle(gateway);
            Ok(())
        })?;
        self.restart_if_active()?;
        Ok(if was_lan {
            "LAN access OFF — loopback only.".to_string()
        } else {
            "LAN access ON — listening on all interfaces.".to_string()
        })
    }

    fn install_service(&mut self) -> Result<String, String> {
        let exe = Self::current_exe()?;
        let path = gateway_service::install_and_start(&exe)?;
        Ok(format!("Installed {}.", path.display()))
    }

    fn service_command(&mut self, result: Result<(), String>, ok: &str) -> Result<String, String> {
        result?;
        Ok(ok.to_string())
    }
}

fn info_line(
    p: &ColorPalette,
    label: &str,
    value: &str,
    value_color: ratatui::style::Color,
) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!(" {label:<8} "), Style::default().fg(p.disabled)),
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
    let layout = begin_modal_frame(frame, area, POPUP_WIDTH_WIDE, 22, 1, 1);
    state.last_rect.set(layout.dialog_area);
    render_popup_header(
        frame,
        layout.header_area,
        "Gateway",
        "esc",
        PopupTone::Normal,
    );

    let buf = frame.buffer_mut();
    let body = layout.body_area;
    if body.height == 0 || body.width == 0 {
        return;
    }
    let value_width = body.width.saturating_sub(12) as usize;

    let (service_value, service_color) = if !state.unit_installed {
        ("not installed".to_string(), p.disabled)
    } else {
        let enabled = if state.service_enabled {
            "enabled at boot"
        } else {
            "not enabled"
        };
        let color = match state.service_state {
            gateway_service::ServiceState::Active => p.success,
            gateway_service::ServiceState::Failed => p.error,
            _ => p.warning,
        };
        (
            format!("{} \u{00b7} {}", state.service_state.label(), enabled),
            color,
        )
    };
    let (key_value, key_color) = if state.key.is_empty() {
        ("none \u{2014} generate a key".to_string(), p.warning)
    } else {
        let shown = if state.show_key {
            state.key.clone()
        } else {
            gateway_service::mask_key(&state.key)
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
            "loopback"
        }
    );
    let unit_value = if state.unit_path.is_empty() {
        gateway_service::unit_path().display().to_string()
    } else {
        state.unit_path.clone()
    };

    let info: [(&str, String, ratatui::style::Color); 5] = [
        ("Service", service_value, service_color),
        ("Listen", listen_value, p.text_light),
        ("Key", key_value, key_color),
        ("URL", state.url.clone(), p.text_light),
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
    for (idx, (_, title, subtitle)) in ACTIONS.iter().enumerate() {
        if y >= notice_row {
            break;
        }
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
            Span::styled((*title).to_string(), title_style),
            Span::styled("  ", subtitle_style),
            Span::styled((*subtitle).to_string(), subtitle_style),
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
            .position(|(action, _, _)| *action == GatewayAction::ToggleKeyVisibility)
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
}
