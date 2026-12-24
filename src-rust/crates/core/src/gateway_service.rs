//! Gateway service helpers: bearer-key generation, listen normalization, and
//! the systemd `--user` unit that keeps `clawde serve` running.
//!
//! The TUI `/gateway` popup calls these helpers. A user unit is used on
//! purpose: it needs no sudo, no root-owned files, and no password prompt.
//! With lingering enabled (`loginctl enable-linger`) it starts at boot.

use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::config::{GatewayConfig, Settings};

/// Name of the systemd user unit managed by the `/gateway` popup.
pub const SERVICE_NAME: &str = "clawde-gateway.service";

/// Default port for the LAN gateway. It sits next to the other Clawde ports
/// (8787 gateway default, 8789 Cat Chat, 8790 Katban board) and is not used
/// by them.
pub const DEFAULT_LAN_PORT: u16 = 8792;

/// Default loopback port used by `clawde serve`.
pub const DEFAULT_LOOPBACK_PORT: u16 = 8787;

/// State reported by `systemctl --user is-active`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ServiceState {
    Active,
    Inactive,
    Failed,
    Activating,
    #[default]
    Unknown,
}

impl ServiceState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Inactive => "inactive",
            Self::Failed => "failed",
            Self::Activating => "activating",
            Self::Unknown => "unknown",
        }
    }
}

/// Generate a random bearer key for the gateway (32 random bytes as hex).
pub fn generate_key() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::getrandom(&mut bytes).map_err(|e| format!("cannot read random bytes: {e}"))?;
    Ok(hex::encode(bytes))
}

/// Mask a bearer key for display until the user asks to show it.
pub fn mask_key(key: &str) -> String {
    let bullets = key.chars().count().clamp(8, 32);
    "\u{2022}".repeat(bullets)
}

/// First non-empty bearer key in the configured allowlist.
pub fn first_key(gateway: &GatewayConfig) -> Option<&str> {
    gateway
        .allowed_keys
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .find(|key| !key.is_empty())
}

/// Add a generated key when the gateway has no usable key yet. Returns the
/// new key when one was added.
pub fn ensure_key(gateway: &mut GatewayConfig) -> Result<Option<String>, String> {
    if first_key(gateway).is_some() {
        return Ok(None);
    }
    let key = generate_key()?;
    gateway.allowed_keys.insert(0, key.clone());
    Ok(Some(key))
}

/// Replace every unrestricted gateway key with one freshly generated key.
pub fn rotate_key(gateway: &mut GatewayConfig) -> Result<String, String> {
    let key = generate_key()?;
    gateway.allowed_keys = vec![key.clone()];
    Ok(key)
}

/// Port parsed from a `host:port` listen string.
pub fn listen_port(listen: &str) -> Option<u16> {
    let (_, port) = listen.rsplit_once(':')?;
    port.trim().parse().ok()
}

/// True when the listen address is not loopback.
pub fn is_lan_listen(listen: &str) -> bool {
    let host = listen
        .rsplit_once(':')
        .map(|(host, _)| host.trim())
        .unwrap_or(listen.trim());
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if host.eq_ignore_ascii_case("localhost") {
        return false;
    }
    match host.parse::<IpAddr>() {
        Ok(addr) => !addr.is_loopback(),
        Err(_) => !host.is_empty(),
    }
}

/// Set the listen address to all interfaces while keeping the port.
pub fn lan_listen(listen: &str) -> String {
    let port = listen_port(listen).unwrap_or(DEFAULT_LAN_PORT);
    format!("0.0.0.0:{port}")
}

/// Set the listen address to loopback while keeping the port.
pub fn loopback_listen(listen: &str) -> String {
    let port = listen_port(listen).unwrap_or(DEFAULT_LAN_PORT);
    format!("127.0.0.1:{port}")
}

/// Best-effort LAN IPv4 address of this host (no packets are sent).
pub fn local_ipv4() -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.168.1.1:80").ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(addr) => Some(addr),
        IpAddr::V6(_) => None,
    }
}

/// OpenAI-compatible base URL clients use for the configured listen address.
pub fn client_url(listen: &str) -> String {
    let Some(port) = listen_port(listen) else {
        return format!("http://{}/v1", listen.trim());
    };
    if is_lan_listen(listen) {
        match local_ipv4() {
            Some(ip) => format!("http://{ip}:{port}/v1"),
            None => format!("http://<host-ip>:{port}/v1"),
        }
    } else {
        format!("http://127.0.0.1:{port}/v1")
    }
}

/// `$XDG_CONFIG_HOME/systemd/user`, falling back to `~/.config/systemd/user`.
pub fn systemd_user_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_CONFIG_HOME") {
        if !dir.is_empty() {
            return PathBuf::from(dir).join("systemd/user");
        }
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".config/systemd/user")
}

/// Absolute path of the managed systemd user unit.
pub fn unit_path() -> PathBuf {
    systemd_user_dir().join(SERVICE_NAME)
}

/// Render the systemd user unit for the given Clawde executable.
pub fn render_unit(exe: &Path) -> String {
    let exe = exe.to_string_lossy().replace('%', "%%");
    let exec = if exe.chars().any(char::is_whitespace) {
        format!("\"{exe}\"")
    } else {
        exe
    };
    format!(
        "[Unit]\n\
         Description=Clawde gateway (OpenAI-compatible routing)\n\
         After=network-online.target\n\
         Wants=network-online.target\n\
         \n\
         [Service]\n\
         Type=simple\n\
         ExecStart={exec} serve\n\
         Restart=on-failure\n\
         RestartSec=5\n\
         StandardOutput=journal\n\
         StandardError=journal\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n"
    )
}

/// Write the user unit for `exe` into `dir` and return the unit file path.
pub fn write_unit_to(dir: &Path, exe: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let path = dir.join(SERVICE_NAME);
    std::fs::write(&path, render_unit(exe))
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(path)
}

/// Write the user unit for `exe` into the standard systemd user directory.
pub fn write_unit(exe: &Path) -> Result<PathBuf, String> {
    write_unit_to(&systemd_user_dir(), exe)
}

fn systemctl_output(args: &[&str]) -> Result<std::process::Output, String> {
    Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()
        .map_err(|e| format!("cannot run systemctl --user: {e}"))
}

fn systemctl_checked(args: &[&str]) -> Result<String, String> {
    let output = systemctl_output(args)?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        Err(format!(
            "systemctl --user {} failed: {}",
            args.join(" "),
            if stderr.is_empty() {
                format!("exit {}", output.status)
            } else {
                stderr
            }
        ))
    }
}

/// Unit state from `systemctl --user is-active`.
pub fn service_state() -> ServiceState {
    let Ok(output) = systemctl_output(&["is-active", SERVICE_NAME]) else {
        return ServiceState::Unknown;
    };
    match String::from_utf8_lossy(&output.stdout).trim() {
        "active" => ServiceState::Active,
        "inactive" | "deactivating" => ServiceState::Inactive,
        "failed" => ServiceState::Failed,
        "activating" | "reloading" => ServiceState::Activating,
        _ => ServiceState::Unknown,
    }
}

/// True when the unit is enabled for boot.
pub fn is_enabled() -> bool {
    systemctl_output(&["is-enabled", SERVICE_NAME])
        .map(|output| String::from_utf8_lossy(&output.stdout).trim() == "enabled")
        .unwrap_or(false)
}

/// Write the unit, reload systemd, and enable it at boot. Does not start it.
pub fn install_and_enable(exe: &Path) -> Result<PathBuf, String> {
    let path = write_unit(exe)?;
    systemctl_checked(&["daemon-reload"])?;
    systemctl_checked(&["enable", SERVICE_NAME])?;
    Ok(path)
}

/// Write the unit, reload systemd, enable it at boot, and (re)start it.
pub fn install_and_start(exe: &Path) -> Result<PathBuf, String> {
    let path = install_and_enable(exe)?;
    systemctl_checked(&["restart", SERVICE_NAME])?;
    Ok(path)
}

pub fn start_service() -> Result<(), String> {
    systemctl_checked(&["start", SERVICE_NAME]).map(|_| ())
}

pub fn stop_service() -> Result<(), String> {
    systemctl_checked(&["stop", SERVICE_NAME]).map(|_| ())
}

pub fn restart_service() -> Result<(), String> {
    systemctl_checked(&["restart", SERVICE_NAME]).map(|_| ())
}

/// Apply the one-touch LAN setup to settings: add a key when missing, listen
/// on all interfaces at the default LAN port, and allow non-loopback binds.
pub fn apply_lan_setup(gateway: &mut GatewayConfig) -> Result<(), String> {
    ensure_key(gateway)?;
    gateway.listen = format!("0.0.0.0:{DEFAULT_LAN_PORT}");
    gateway.allow_non_loopback = true;
    gateway.enabled = true;
    Ok(())
}

/// Apply the LAN/loopback toggle to settings, keeping the port.
pub fn apply_lan_toggle(gateway: &mut GatewayConfig) {
    if is_lan_listen(&gateway.listen) {
        gateway.listen = loopback_listen(&gateway.listen);
        gateway.allow_non_loopback = false;
    } else {
        gateway.listen = lan_listen(&gateway.listen);
        gateway.allow_non_loopback = true;
    }
}

/// Load the global settings, apply `update` to the gateway block, and save.
pub fn update_gateway_settings(
    update: impl FnOnce(&mut GatewayConfig) -> Result<(), String>,
) -> Result<(), String> {
    let mut settings = Settings::load_sync().map_err(|e| format!("cannot load settings: {e}"))?;
    update(&mut settings.gateway)?;
    settings
        .save_sync()
        .map_err(|e| format!("cannot save settings: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_keys_are_long_and_unique() {
        let a = generate_key().unwrap();
        let b = generate_key().unwrap();
        assert_eq!(a.len(), 64);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn ensure_key_adds_only_when_missing() {
        let mut gw = GatewayConfig::default();
        let first = ensure_key(&mut gw).unwrap();
        assert!(first.is_some());
        assert_eq!(first_key(&gw), first.as_deref());
        assert!(ensure_key(&mut gw).unwrap().is_none());
        assert_eq!(gw.allowed_keys.len(), 1);
    }

    #[test]
    fn rotate_key_replaces_all_unrestricted_keys() {
        let mut gw = GatewayConfig {
            allowed_keys: vec!["old-a".into(), "old-b".into()],
            ..GatewayConfig::default()
        };
        let new = rotate_key(&mut gw).unwrap();
        assert_eq!(gw.allowed_keys, vec![new]);
    }

    #[test]
    fn listen_addresses_toggle_and_keep_port() {
        assert_eq!(lan_listen("127.0.0.1:8792"), "0.0.0.0:8792");
        assert_eq!(loopback_listen("0.0.0.0:8792"), "127.0.0.1:8792");
        assert!(is_lan_listen("0.0.0.0:8792"));
        assert!(!is_lan_listen("127.0.0.1:8792"));
        assert!(!is_lan_listen("localhost:8792"));
        assert_eq!(listen_port("0.0.0.0:8792"), Some(8792));

        let mut gw = GatewayConfig {
            listen: "127.0.0.1:8792".into(),
            ..GatewayConfig::default()
        };
        apply_lan_toggle(&mut gw);
        assert_eq!(gw.listen, "0.0.0.0:8792");
        assert!(gw.allow_non_loopback);
        apply_lan_toggle(&mut gw);
        assert_eq!(gw.listen, "127.0.0.1:8792");
        assert!(!gw.allow_non_loopback);
    }

    #[test]
    fn lan_setup_sets_default_port_key_and_flag() {
        let mut gw = GatewayConfig::default();
        apply_lan_setup(&mut gw).unwrap();
        assert_eq!(gw.listen, "0.0.0.0:8792");
        assert!(gw.allow_non_loopback);
        assert!(gw.enabled);
        assert!(first_key(&gw).is_some());
    }

    #[test]
    fn unit_renders_exec_start_and_install_target() {
        let unit = render_unit(Path::new("/usr/local/bin/clawde"));
        assert!(unit.contains("ExecStart=/usr/local/bin/clawde serve\n"));
        assert!(unit.contains("WantedBy=default.target\n"));
        assert!(unit.contains("Restart=on-failure\n"));
    }

    #[test]
    fn unit_quotes_paths_with_spaces_and_escapes_specifiers() {
        let unit = render_unit(Path::new("/tmp/my build/clawde%"));
        assert!(unit.contains("ExecStart=\"/tmp/my build/clawde%%\" serve\n"));
    }

    #[test]
    fn write_unit_to_writes_named_unit() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_unit_to(dir.path(), Path::new("/bin/clawde")).unwrap();
        assert_eq!(path, dir.path().join(SERVICE_NAME));
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.contains("ExecStart=/bin/clawde serve"));
    }

    #[test]
    fn client_url_uses_loopback_for_loopback_listen() {
        assert_eq!(client_url("127.0.0.1:8792"), "http://127.0.0.1:8792/v1");
        assert_eq!(client_url("localhost:9000"), "http://127.0.0.1:9000/v1");
    }

    #[test]
    fn client_url_uses_port_for_lan_listen() {
        let url = client_url("0.0.0.0:8792");
        assert!(url.starts_with("http://"), "{url}");
        assert!(url.ends_with(":8792/v1"), "{url}");
    }

    #[test]
    fn mask_key_hides_every_key_character() {
        let masked = mask_key("secret-key-value");
        assert!(masked.chars().all(|c| c == '\u{2022}'));
        assert!(!masked.contains("secret"));
    }
}
