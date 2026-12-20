//! caddy-managed config generation for hosted sites (spec §10.1 / §10.1a).
//!
//! Katban owns a single include file (`katban.conf`) that a one-time `import`
//! line in the host Caddyfile pulls in. Generation and atomic writes live
//! here and are fully unit-tested without a caddy binary; the one-time host
//! bootstrap (import line + reloader units) is rendered as instructions the
//! user approves once. The host-side auto-reload watcher (systemd path unit)
//! is the primary reload trigger per the spec.

use crate::config::SiteConfig;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub const MANAGED_START: &str = "# ---- KATBAN-MANAGED (do not edit by hand) ----";
pub const MANAGED_END: &str = "# ---- END KATBAN-MANAGED ----";
pub const DEFAULT_INCLUDE_NAME: &str = "katban.conf";

/// How a site is served once exposed through caddy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SiteKind {
    /// caddy serves the folder directly (static / published, no Katban in the path).
    Static { root: PathBuf },
    /// caddy proxies to Katban's per-site live-reload handler on 127.0.0.1.
    Live { port: u16 },
}

/// Locked (published) sites are served statically by caddy; live sites proxy
/// to Katban's loopback handler so edits refresh browsers in real time.
pub fn site_kind(site: &SiteConfig) -> SiteKind {
    if site.locked {
        SiteKind::Static {
            root: site.root.clone(),
        }
    } else {
        SiteKind::Live { port: site.port }
    }
}

fn quote_caddy_string(value: &str) -> String {
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => quoted.push_str("\\\\"),
            '"' => quoted.push_str("\\\""),
            '\n' => quoted.push_str("\\n"),
            '\r' => quoted.push_str("\\r"),
            '\t' => quoted.push_str("\\t"),
            other => quoted.push(other),
        }
    }
    quoted.push('"');
    quoted
}

pub fn render_block(site: &SiteConfig, kind: &SiteKind) -> String {
    let host = site
        .public_subdomain
        .as_deref()
        .unwrap_or(site.name.as_str());
    match kind {
        SiteKind::Static { root } => {
            format!(
                "{host} {{\n    encode gzip\n    root * {}\n    file_server\n}}",
                quote_caddy_string(&root.display().to_string())
            )
        }
        SiteKind::Live { port } => {
            format!("{host} {{\n    encode gzip\n    reverse_proxy 127.0.0.1:{port}\n}}")
        }
    }
}

/// The Cat Chat server as a caddy block: a live proxy to the sandbox
/// server on loopback, so `chat.example.com` reaches it.
pub fn render_guest_block(host: &str, port: u16) -> String {
    format!("{host} {{\n    encode gzip\n    reverse_proxy 127.0.0.1:{port}\n}}")
}

/// The admin board web app as a caddy block: a live proxy to the loopback
/// board server, so an admin subdomain (e.g. `board.example.com`)
/// reaches it over https with the Secure cookie honored via caddy's
/// `X-Forwarded-Proto`.
pub fn render_board_block(host: &str, port: u16) -> String {
    format!("{host} {{\n    encode gzip\n    reverse_proxy 127.0.0.1:{port}\n}}")
}

/// Concatenate the managed blocks for every exposed dev site, the optional
/// Cat Chat block, and the optional Katban admin-board block inside the
/// KATBAN-MANAGED markers.
/// Idempotent: rendering the same set twice is equal.
pub fn render_config(
    sites: &[(SiteConfig, SiteKind)],
    guest: Option<(&str, u16)>,
    board: Option<(&str, u16)>,
) -> String {
    let mut out = String::new();
    out.push_str(MANAGED_START);
    out.push('\n');
    for (site, kind) in sites {
        out.push_str(&render_block(site, kind));
        out.push('\n');
    }
    if let Some((host, port)) = guest {
        out.push_str(&render_guest_block(host, port));
        out.push('\n');
    }
    if let Some((host, port)) = board {
        out.push_str(&render_board_block(host, port));
        out.push('\n');
    }
    out.push_str(MANAGED_END);
    out.push('\n');
    out
}

/// Write a file atomically (temp + rename) so a reload never observes a
/// half-written config — same discipline the spec requires for `katban.conf`.
pub fn write_atomic(path: &Path, contents: &str) -> anyhow::Result<()> {
    write_atomic_with_mode(path, contents, 0o644)
}

/// Write a private data file atomically with owner-only permissions (0600).
pub fn write_atomic_private(path: &Path, contents: &str) -> anyhow::Result<()> {
    write_atomic_with_mode(path, contents, 0o600)
}

fn write_atomic_with_mode(path: &Path, contents: &str, mode: u32) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("write");
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_file_name(format!(
        ".{file_name}.{}.{}.{}.tmp",
        std::process::id(),
        stamp,
        counter
    ));
    let write_result = (|| -> std::io::Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(mode);
        }
        #[cfg(not(unix))]
        let _ = mode;
        let mut file = options.open(&tmp)?;
        use std::io::Write;
        file.write_all(contents.as_bytes())?;
        file.flush()?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(error) = write_result {
        let _ = std::fs::remove_file(&tmp);
        return Err(error.into());
    }
    if let Err(error) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(error.into());
    }
    Ok(())
}

/// Systemd path-unit that auto-reloads caddy whenever the managed config
/// changes. `managed_path` is the include file the admin chose (`--caddy-dir`
/// or the default `/etc/caddy/katban.conf`) — the unit must watch the same
/// file the expose commands write, or reloads silently never fire.
pub fn render_reloader_path_unit(managed_path: &Path) -> String {
    format!(
        "# Installed by clawde katban site expose — reloads caddy when the managed config changes.
[Unit]
Description=Reload caddy when Katban's managed config changes

[Path]
PathChanged={}

[Install]
WantedBy=multi-user.target
",
        managed_path.display()
    )
}

/// Systemd oneshot service the path unit triggers.
///
/// It runs the **checked** reload, not a bare `systemctl reload caddy`:
/// `clawde katban caddy reload` validates the whole Caddyfile with `caddy adapt`
/// and refuses to reload one that no longer adapts. A fragment written by
/// anything — a second tool, a hand edit, a partial write — is therefore
/// reported in the journal instead of being applied and left to make every
/// later reload fail. The reload flavour (service vs. socket-scoped admin API)
/// is re-detected at fire time, so this unit needs no re-rendering when the
/// endpoint changes.
///
/// `binary` is the resolved clawde binary; the unit stops working while that
/// file is missing — which `doctor` reports — or while it predates this
/// subcommand, which nothing can see from the outside (it fails in the journal
/// as `unknown katban command: caddy` until the binary is rebuilt).
pub fn render_reloader_service_unit(binary: &str, caddy_dir: &Path) -> String {
    format!(
        "# Installed by clawde katban site expose — reloads caddy only when the
# whole Caddyfile still adapts.
# Rebuild the binary in place (e.g. `clawded`), then:
#   sudo systemctl daemon-reload && sudo systemctl restart katban-reload.path
[Unit]
Description=Reload caddy after a Katban config change (validated first)

[Service]
Type=oneshot
ExecStart={binary} katban caddy reload --caddy-dir {}
",
        caddy_dir.display()
    )
}

/// The always-on Cat Chat service unit. Cat Chat is a sandboxed public-chat
/// product and deliberately has its own systemd unit, `catchat.service`;
/// Katban's development board uses `katban-board.service` instead. The unit
/// runs the chat server on loopback, restarts on failure, survives reboots,
/// and logs to journalctl. `binary` is the resolved clawde binary
/// (`std::env::current_exe()` at render time) and `user` is the OS user that
/// owns `~/.clawde` + `/etc/caddy/katban.conf` — never root.
pub fn render_service_unit(binary: &str, user: &str, guest_port: u16) -> String {
    format!(
        "# Installed by clawde catchat expose — Cat Chat's always-on service.
# Rebuild the binary in place (e.g. `clawded`) and restart to update:
#   sudo systemctl restart catchat
[Unit]
Description=Cat Chat sandbox server
Wants=network-online.target
After=network-online.target

[Service]
Type=simple
User={user}
ExecStart={binary} catchat serve --port {guest_port}
Restart=always
RestartSec=5
PrivateTmp=true
NoNewPrivileges=true

[Install]
WantedBy=multi-user.target
"
    )
}

/// The always-on admin board + runner unit (spec §20.7 — the promise "an
/// always-on unit lands with the runner slice"). Serves the board web UI on
/// `port` and runs the card scheduler for `projects` (one scheduler process
/// per project, all inside the same unit) so a single unit keeps the board
/// reachable *and* executing cards for every listed project. `projects` must
/// be non-empty; each name must be whitespace/shell-safe (validated by the
/// CLI before it reaches here) since they are embedded in `ExecStart`.
pub fn render_board_service_unit(
    binary: &str,
    user: &str,
    projects: &[String],
    port: u16,
) -> String {
    let project_list = projects.join(",");
    let description = if projects.len() == 1 {
        projects[0].clone()
    } else {
        format!("{} projects", projects.len())
    };
    format!(
        "# Installed by clawde katban board expose — the always-on board + runner.
# Rebuild the binary in place (e.g. `clawded`) and restart to update:
#   sudo systemctl restart katban-board
[Unit]
Description=Katban admin board + runner ({description})
Wants=network-online.target
After=network-online.target

[Service]
Type=simple
User={user}
ExecStart={binary} katban board serve --port {port} --run {project_list}
Restart=always
RestartSec=5
PrivateTmp=true
NoNewPrivileges=true

[Install]
WantedBy=multi-user.target
"
    )
}

/// True when `s` is safe to embed as a hostname in a caddy block: only
/// `[A-Za-z0-9._-]`, no empty or dot-dot segments, no caddy syntax (`{{`,
/// `}}`, `#`, spaces), no path separators. Site names and public subdomains
/// are validated against this before they are rendered into the managed
/// config — an unvalidated value could inject caddy directives or break
/// every exposed site at the next reload.
pub fn valid_hostname(s: &str) -> bool {
    if s.is_empty() || s.len() > 253 || s.starts_with('.') || s.ends_with('.') {
        return false;
    }
    if s.contains("..") {
        return false;
    }
    s.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

/// The include pattern the host Caddyfile should `import`. A **glob** (not a
/// specific file): caddy aborts the entire reload when a specifically named
/// file is missing, which would take down every unrelated site on the box,
/// whereas an empty glob is a documented no-op. `katban*.conf` still matches
/// exactly the managed file and not the atomic temp (`katban.conf.tmp`).
pub fn managed_import_pattern(caddy_dir: &Path) -> String {
    caddy_dir.join("katban*.conf").display().to_string()
}

/// The one-time bootstrap steps the user approves (spec §10.1a). The import
/// line is the only change ever made to the host Caddyfile. `caddy_dir` is
/// where the managed include lives (`--caddy-dir` or the default `/etc/caddy`)
/// — the import uses the absolute path so the Caddyfile picks up the exact
/// file the expose commands write, whatever directory was chosen.
pub fn bootstrap_instructions(include_dir: &Path, caddy_dir: &Path) -> String {
    let pattern = managed_import_pattern(caddy_dir);
    format!(
        "One-time bootstrap (approve once, then Cat Chat and Katban manage their own routes):\n\
         \n\
         1. Add this line to /etc/caddy/Caddyfile (site-block area, top level):\n\
            import {}\n\
            (the `*` glob is deliberate: caddy treats an empty glob as a no-op,\n\
             but a specifically named missing file aborts the whole reload and\n\
             takes every other site on the box down with it)\n\
         \n\
         2. Install Cat Chat's always-on service (runs the sandbox server, \n\
            restarts on failure, survives reboots):\n\
            sudo install -m 644 {} /etc/systemd/system/catchat.service\n\
            sudo systemctl daemon-reload\n\
            sudo systemctl enable --now catchat.service\n\
         \n\
         3. Install the auto-reload watcher so future config changes need no \n\
            manual reload. It validates the whole Caddyfile with `caddy adapt` \n\
            first and refuses to reload a config that no longer adapts, so a \n\
            broken fragment is reported in the journal instead of applied:\n\
            sudo install -m 644 {} /etc/systemd/system/katban-reload.path\n\
            sudo install -m 644 {} /etc/systemd/system/katban-reload.service\n\
            sudo systemctl daemon-reload\n\
            sudo systemctl enable --now katban-reload.path\n\
         \n\
         4. Apply the new routes once:\n\
            sudo systemctl reload caddy\n\
            (expose also reloads caddy itself: root-free via `caddy reload` when this\n\
             Caddyfile scopes the admin endpoint to a socket, `admin unix//...`)\n",
        pattern,
        include_dir.join("catchat.service").display(),
        include_dir.join("katban-reload.path").display(),
        include_dir.join("katban-reload.service").display(),
    )
}

/// Katban-only bootstrap: installs the shared Caddy reload watcher without
/// creating or mentioning Cat Chat's service.
pub fn katban_bootstrap_instructions(include_dir: &Path, caddy_dir: &Path) -> String {
    let pattern = managed_import_pattern(caddy_dir);
    format!(
        "One-time Katban bootstrap (approve once):\n\\
         \n\\
         1. Add this line to /etc/caddy/Caddyfile (site-block area, top level):\n\\
            import {}\n\\
            (the `*` glob is deliberate: caddy treats an empty glob as a no-op,\n\\
             but a specifically named missing file aborts the whole reload and\n\\
             takes every other site on the box down with it)\n\\
         \n\\
         2. Install the shared Caddy auto-reload watcher (it validates the \n\\
            whole Caddyfile with `caddy adapt` first and refuses to reload a \n\\
            config that no longer adapts):\n\\
            sudo install -m 644 {} /etc/systemd/system/katban-reload.path\n\\
            sudo install -m 644 {} /etc/systemd/system/katban-reload.service\n\\
            sudo systemctl daemon-reload\n\\
            sudo systemctl enable --now katban-reload.path\n\\
         \n\\          3. Apply the new routes once:\n\\
             sudo systemctl reload caddy\n\\
             (expose also reloads caddy itself: root-free via `caddy reload` when this\n\\
              Caddyfile scopes the admin endpoint to a socket, `admin unix//...`)\n",
        pattern,
        include_dir.join("katban-reload.path").display(),
        include_dir.join("katban-reload.service").display(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn site(name: &str, subdomain: Option<&str>, locked: bool) -> SiteConfig {
        SiteConfig {
            name: name.to_string(),
            root: PathBuf::from(format!("/srv/{name}")),
            port: 8788,
            public_subdomain: subdomain.map(str::to_string),
            locked,
        }
    }

    #[test]
    fn live_site_renders_reverse_proxy_block() {
        let s = site("demo", Some("demo.example.com"), false);
        let block = render_block(&s, &site_kind(&s));
        assert!(block.contains("demo.example.com {"));
        assert!(block.contains("reverse_proxy 127.0.0.1:8788"));
        assert!(!block.contains("file_server"));
    }

    #[test]
    fn locked_site_renders_static_block() {
        let s = site("demo", Some("demo.example.com"), true);
        let block = render_block(&s, &site_kind(&s));
        assert!(block.contains("root * \"/srv/demo\""));
        assert!(block.contains("file_server"));
        assert!(!block.contains("reverse_proxy"));
    }

    #[test]
    fn static_root_is_quoted_and_escaped() {
        let mut s = site("demo", None, true);
        s.root = PathBuf::from("/srv/a b\" {evil}\nfile_server");
        let block = render_block(&s, &site_kind(&s));
        assert!(block.contains("root * \"/srv/a b\\\" {evil}\\nfile_server\""));
        assert_eq!(
            block
                .lines()
                .filter(|line| *line == "    file_server")
                .count(),
            1
        );
    }

    #[test]
    fn host_falls_back_to_site_name() {
        let s = site("demo", None, false);
        let block = render_block(&s, &site_kind(&s));
        assert!(block.starts_with("demo {"));
    }

    #[test]
    fn render_config_is_idempotent_and_marked() {
        let s1 = site("a", Some("a.example.com"), false);
        let s2 = site("b", Some("b.example.com"), true);
        let sites = vec![(s1.clone(), site_kind(&s1)), (s2.clone(), site_kind(&s2))];
        let once = render_config(&sites, None, None);
        let twice = render_config(&sites, None, None);
        assert_eq!(once, twice);
        assert!(once.starts_with(MANAGED_START));
        assert!(once.trim_end().ends_with(MANAGED_END));
        assert!(once.contains("a.example.com"));
        assert!(once.contains("b.example.com"));
    }

    #[test]
    fn empty_config_still_has_markers() {
        let text = render_config(&[], None, None);
        assert!(text.contains(MANAGED_START));
        assert!(text.contains(MANAGED_END));
    }

    #[test]
    fn guest_block_proxies_to_loopback_port() {
        let text = render_config(&[], Some(("chat.example.com", 8789)), None);
        assert!(text.contains("chat.example.com {"));
        assert!(text.contains("reverse_proxy 127.0.0.1:8789"));
        // Guest block coexists with site blocks.
        let s = site("demo", Some("demo.example.com"), false);
        let text = render_config(
            &[(s.clone(), site_kind(&s))],
            Some(("chat.example.com", 8789)),
            None,
        );
        assert!(text.contains("demo.example.com"));
        assert!(text.contains("chat.example.com"));
    }

    #[test]
    fn board_block_proxies_to_loopback_port() {
        let text = render_config(&[], None, Some(("board.example.com", 8790)));
        assert!(text.contains("board.example.com {"));
        assert!(text.contains("reverse_proxy 127.0.0.1:8790"));
        // Board + guest + sites coexist.
        let s = site("demo", Some("demo.example.com"), false);
        let text = render_config(
            &[(s.clone(), site_kind(&s))],
            Some(("chat.example.com", 8789)),
            Some(("board.example.com", 8790)),
        );
        assert!(text.contains("demo.example.com"));
        assert!(text.contains("chat.example.com"));
        assert!(text.contains("board.example.com"));
    }

    #[test]
    fn atomic_write_leaves_no_temp_file() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("katban.conf");
        write_atomic(&path, "# content\n").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "# content\n");
        let leftovers: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains("tmp"))
            .collect();
        assert!(leftovers.is_empty(), "temp file left behind");
    }

    #[cfg(unix)]
    #[test]
    fn private_atomic_write_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("links.json");
        write_atomic_private(&path, "{}").unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let leftovers: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .collect();
        assert_eq!(leftovers.len(), 1, "private write left a temp file behind");
    }

    #[test]
    fn service_unit_runs_catchat_as_user_on_configured_port() {
        let unit = render_service_unit("/home/user/.local/bin/clawde", "user", 9000);
        assert!(unit.contains("Description=Cat Chat sandbox server"));
        assert!(unit.contains("User=user"));
        assert!(unit.contains("ExecStart=/home/user/.local/bin/clawde catchat serve --port 9000"));
        assert!(unit.contains("Restart=always"));
        assert!(unit.contains("WantedBy=multi-user.target"));
        assert!(!unit.contains("User=root"));
    }

    #[test]
    fn board_service_unit_runs_serve_with_runner_projects() {
        // A single project keeps the human-readable description and a clean
        // `--run <name>`.
        let unit = render_board_service_unit(
            "/home/user/.local/bin/clawde",
            "user",
            &[String::from("demo")],
            8790,
        );
        assert!(unit.contains("Description=Katban admin board + runner (demo)"));
        assert!(unit.contains("User=user"));
        assert!(unit.contains(
            "ExecStart=/home/user/.local/bin/clawde katban board serve --port 8790 --run demo"
        ));
        assert!(unit.contains("Restart=always"));
        assert!(unit.contains("WantedBy=multi-user.target"));
        assert!(!unit.contains("User=root"));

        // Multiple projects: one unit schedules all of them, comma-joined in
        // the ExecStart; the description counts them.
        let multi = render_board_service_unit(
            "/home/user/.local/bin/clawde",
            "user",
            &[String::from("app"), String::from("api")],
            8790,
        );
        assert!(multi.contains("Description=Katban admin board + runner (2 projects)"));
        assert!(multi.contains(
            "ExecStart=/home/user/.local/bin/clawde katban board serve --port 8790 --run app,api"
        ));
    }

    #[test]
    fn bootstrap_mentions_catchat_service_and_reloader() {
        let dir = Path::new("/tmp/katban-units");
        let instructions = bootstrap_instructions(dir, Path::new("/etc/caddy"));
        assert!(instructions.contains("catchat.service"));
        assert!(instructions.contains("systemctl enable --now catchat.service"));
        assert!(instructions.contains("katban-reload.path"));
        assert!(instructions.contains("systemctl reload caddy"));
        // The operator is told the watcher validates before it applies.
        assert!(instructions.contains("caddy adapt"));
    }

    #[test]
    fn reloader_units_contain_expected_lines() {
        let path_unit = render_reloader_path_unit(Path::new("/etc/caddy/katban.conf"));
        assert!(path_unit.contains("[Path]"));
        assert!(path_unit.contains("PathChanged=/etc/caddy/katban.conf"));

        let custom = render_reloader_path_unit(Path::new("/home/user/caddy/katban.conf"));
        assert!(custom.contains("PathChanged=/home/user/caddy/katban.conf"));

        // The watcher runs the *checked* reload: a bare `systemctl reload
        // caddy` would apply whatever is on disk, so a fragment that stopped
        // adapting would keep every later reload failing until a human
        // noticed. The caddy dir it validates is the one being watched.
        let service_unit =
            render_reloader_service_unit("/usr/local/bin/clawde", Path::new("/home/user/caddy"));
        assert!(service_unit.contains("[Service]"));
        assert!(service_unit.contains("Type=oneshot"));
        assert!(service_unit.contains(
            "ExecStart=/usr/local/bin/clawde katban caddy reload --caddy-dir /home/user/caddy"
        ));
        assert!(!service_unit.contains("ExecStart=systemctl reload caddy"));
    }

    // The bootstrap text references /etc/caddy and systemctl — a Linux
    // server surface.
    #[test]
    fn managed_import_pattern_is_a_glob_not_a_specific_file() {
        // A specific missing file aborts the whole reload; the glob does not.
        let pattern = managed_import_pattern(Path::new("/etc/caddy"));
        assert_eq!(pattern, "/etc/caddy/katban*.conf");
        // It must read as a glob, not a specific file, and must not match the
        // atomic temp file (`katban.conf.tmp`) either.
        assert!(pattern.ends_with("*.conf"));
        assert!(!pattern.contains(".tmp"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn catchat_bootstrap_mentions_import_and_reload() {
        let instructions =
            bootstrap_instructions(Path::new("/tmp/katban-caddy"), Path::new("/etc/caddy"));
        // The import must be a glob: a specific file that goes missing would
        // take every unrelated site down at the next reload.
        assert!(instructions.contains("import /etc/caddy/katban*.conf"));
        assert!(!instructions.contains("import /etc/caddy/katban.conf\n"));
        assert!(instructions.contains("katban-reload.path"));
        assert!(instructions.contains("systemctl reload caddy"));
        // The root-free alternative is advertised where the operator looks.
        assert!(instructions.contains("admin unix//"));

        // A custom caddy dir gets an absolute glob of the actual file.
        let custom = bootstrap_instructions(
            Path::new("/tmp/katban-caddy"),
            Path::new("/home/user/caddy"),
        );
        assert!(custom.contains("import /home/user/caddy/katban*.conf"));
    }

    #[test]
    fn valid_hostname_rejects_caddy_injection() {
        assert!(valid_hostname("demo.example.com"));
        assert!(valid_hostname("my_site-2"));
        assert!(!valid_hostname(""));
        assert!(!valid_hostname("demo } reverse_proxy evil {"));
        assert!(!valid_hostname("demo # comment"));
        assert!(!valid_hostname("a b"));
        assert!(!valid_hostname("../etc"));
        assert!(!valid_hostname("a..b"));
        assert!(!valid_hostname("a/b"));
        assert!(!valid_hostname(".leading"));
        assert!(!valid_hostname("trailing."));
        assert!(!valid_hostname(&"x".repeat(254)));
    }
}
