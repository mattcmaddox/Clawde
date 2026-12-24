// Gateway CLI: `clawde gateway status|setup|install|start|stop|restart|key|lan`.
//
// Thin wrappers around `clawde_core::gateway_service`, which also backs the
// TUI `/gateway` popup. Kept synchronous: settings and systemd calls are quick.

use anyhow::{anyhow, bail};
use clawde_core::config::Settings;
use clawde_core::gateway_service;

pub const GATEWAY_USAGE: &str = r#"Usage: clawde gateway <command> [OPTIONS]

Set up and control the Clawde gateway and its systemd user service.

Commands:
  status [--reveal]      Show settings, endpoint, key, and service state
  setup                  Create a key, listen on LAN, install and start service
  install [--no-start] [--binary PATH]
                         Write the systemd user unit and enable it at boot
                         (default binary: this clawde executable)
  start                  Start the gateway service
  stop                   Stop the gateway service
  restart                Restart the gateway service
  key show [--reveal]    Show the bearer key (masked unless --reveal)
  key rotate             Replace the bearer key and restart an active service
  lan on|off             Allow or block LAN access, keeping the port
  help                   Show this help

The service is a systemd user unit (clawde-gateway.service), so no sudo
password is needed. With lingering enabled it starts at boot.
"#;

pub fn run(args: &[String]) -> anyhow::Result<()> {
    let Some(command) = args.first().map(String::as_str) else {
        print!("{GATEWAY_USAGE}");
        return Ok(());
    };
    match command {
        "status" => status(&args[1..]),
        "setup" => setup(&args[1..]),
        "install" => install(&args[1..]),
        "start" => simple(gateway_service::start_service(), "Gateway service started."),
        "stop" => simple(gateway_service::stop_service(), "Gateway service stopped."),
        "restart" => simple(
            gateway_service::restart_service(),
            "Gateway service restarted.",
        ),
        "key" => key(&args[1..]),
        "lan" => lan(&args[1..]),
        "help" | "--help" | "-h" => {
            print!("{GATEWAY_USAGE}");
            Ok(())
        }
        other => bail!("unknown gateway command: {other}\n\n{GATEWAY_USAGE}"),
    }
}

fn load_settings() -> anyhow::Result<Settings> {
    Settings::load_sync().map_err(|e| anyhow!("cannot load settings: {e}"))
}

fn simple(result: Result<(), String>, ok: &str) -> anyhow::Result<()> {
    result.map_err(anyhow::Error::msg)?;
    println!("{ok}");
    Ok(())
}

fn current_exe() -> anyhow::Result<std::path::PathBuf> {
    std::env::current_exe().map_err(|e| anyhow!("cannot locate the clawde binary: {e}"))
}

fn status(args: &[String]) -> anyhow::Result<()> {
    let reveal = parse_reveal_flag(args)?;
    let settings = load_settings()?;
    let gateway = &settings.gateway;
    let unit = gateway_service::unit_path();
    let installed = unit.exists();
    let state = gateway_service::service_state();
    let enabled = gateway_service::is_enabled();

    let service = if installed {
        format!(
            "{} ({})",
            state.label(),
            if enabled {
                "enabled at boot"
            } else {
                "not enabled"
            }
        )
    } else {
        "not installed".to_string()
    };
    let listen_kind = if gateway_service::is_lan_listen(&gateway.listen) {
        "LAN"
    } else {
        "loopback"
    };
    let key = match gateway_service::first_key(gateway) {
        None => "none".to_string(),
        Some(key) => {
            let extra = gateway
                .allowed_keys
                .iter()
                .filter(|value| !value.trim().is_empty())
                .count()
                .saturating_sub(1);
            let mut shown = if reveal {
                key.to_string()
            } else {
                format!("{} (hidden; use --reveal)", gateway_service::mask_key(key))
            };
            if extra > 0 {
                shown.push_str(&format!(" +{extra} more"));
            }
            shown
        }
    };

    println!("Service:  {service}");
    println!("Listen:   {} ({listen_kind})", gateway.listen);
    println!("Clients:  {}", gateway_service::client_url(&gateway.listen));
    println!("Key:      {key}");
    println!("Unit:     {}", unit.display());
    Ok(())
}

fn parse_reveal_flag(args: &[String]) -> anyhow::Result<bool> {
    let mut reveal = false;
    for arg in args {
        match arg.as_str() {
            "--reveal" | "--show" => reveal = true,
            other => bail!("unknown option: {other}\n\n{GATEWAY_USAGE}"),
        }
    }
    Ok(reveal)
}

fn setup(args: &[String]) -> anyhow::Result<()> {
    if !args.is_empty() {
        bail!("unknown setup option: {}\n\n{GATEWAY_USAGE}", args[0]);
    }
    let exe = current_exe()?;
    gateway_service::update_gateway_settings(gateway_service::apply_lan_setup)
        .map_err(anyhow::Error::msg)?;
    gateway_service::install_and_start(&exe).map_err(anyhow::Error::msg)?;
    let settings = load_settings()?;
    let url = gateway_service::client_url(&settings.gateway.listen);
    println!(
        "LAN gateway set up on port {}.",
        gateway_service::DEFAULT_LAN_PORT
    );
    println!("Clients:  {url}");
    println!("Key:      run `clawde gateway key show --reveal` to show it.");
    Ok(())
}

fn install(args: &[String]) -> anyhow::Result<()> {
    let mut no_start = false;
    let mut binary: Option<std::path::PathBuf> = None;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--no-start" => no_start = true,
            "--binary" => {
                let Some(value) = args.get(index + 1) else {
                    bail!("--binary needs a path\n\n{GATEWAY_USAGE}");
                };
                binary = Some(std::path::PathBuf::from(value));
                index += 1;
            }
            other => bail!("unknown install option: {other}\n\n{GATEWAY_USAGE}"),
        }
        index += 1;
    }
    let exe = match binary {
        Some(path) => path,
        None => current_exe()?,
    };
    if !exe.exists() {
        bail!("binary not found: {}", exe.display());
    }
    let path = if no_start {
        gateway_service::install_and_enable(&exe).map_err(anyhow::Error::msg)?
    } else {
        gateway_service::install_and_start(&exe).map_err(anyhow::Error::msg)?
    };
    println!("Installed {} for {}.", path.display(), exe.display());
    if no_start {
        println!("Start it with `clawde gateway start`.");
    } else {
        println!("Gateway service enabled and started.");
    }
    Ok(())
}

fn key(args: &[String]) -> anyhow::Result<()> {
    let Some(sub) = args.first().map(String::as_str) else {
        bail!("gateway key needs a subcommand: show | rotate\n\n{GATEWAY_USAGE}");
    };
    match sub {
        "show" => {
            let reveal = parse_reveal_flag(&args[1..])?;
            let settings = load_settings()?;
            match gateway_service::first_key(&settings.gateway) {
                None => println!("No gateway key is set. Run `clawde gateway key rotate`."),
                Some(key) if reveal => println!("{key}"),
                Some(key) => println!("{}", gateway_service::mask_key(key)),
            }
            Ok(())
        }
        "rotate" => {
            if !args[1..].is_empty() {
                bail!("unknown key rotate option: {}\n\n{GATEWAY_USAGE}", args[1]);
            }
            let mut new_key = None;
            gateway_service::update_gateway_settings(|gateway| {
                new_key = Some(gateway_service::rotate_key(gateway)?);
                Ok(())
            })
            .map_err(anyhow::Error::msg)?;
            let key = new_key.ok_or_else(|| anyhow!("no key was generated"))?;
            println!("{key}");
            if gateway_service::service_state() == gateway_service::ServiceState::Active {
                gateway_service::restart_service().map_err(anyhow::Error::msg)?;
                eprintln!("Gateway key rotated and service restarted.");
            } else {
                eprintln!("Gateway key rotated. Restart the service to use it.");
            }
            Ok(())
        }
        other => bail!("unknown gateway key subcommand: {other}\n\n{GATEWAY_USAGE}"),
    }
}

fn lan(args: &[String]) -> anyhow::Result<()> {
    let Some(mode) = args.first().map(String::as_str) else {
        bail!("gateway lan needs `on` or `off`\n\n{GATEWAY_USAGE}");
    };
    let want_lan = match mode {
        "on" => true,
        "off" => false,
        other => bail!("unknown gateway lan option: {other}\n\n{GATEWAY_USAGE}"),
    };
    if args.len() > 1 {
        bail!("unknown gateway lan option: {}\n\n{GATEWAY_USAGE}", args[1]);
    }
    let settings = load_settings()?;
    let currently_lan = gateway_service::is_lan_listen(&settings.gateway.listen);
    if currently_lan == want_lan {
        println!(
            "LAN access is already {}.",
            if want_lan { "on" } else { "off" }
        );
        return Ok(());
    }
    gateway_service::update_gateway_settings(|gateway| {
        gateway_service::apply_lan_toggle(gateway);
        Ok(())
    })
    .map_err(anyhow::Error::msg)?;
    let settings = load_settings()?;
    let listen = &settings.gateway.listen;
    if gateway_service::service_state() == gateway_service::ServiceState::Active {
        gateway_service::restart_service().map_err(anyhow::Error::msg)?;
    }
    println!(
        "LAN access {} ({}).",
        if want_lan { "on" } else { "off" },
        listen
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_lists_service_and_key_commands() {
        for command in [
            "status", "setup", "install", "start", "stop", "rotate", "lan",
        ] {
            assert!(GATEWAY_USAGE.contains(command), "missing {command}");
        }
    }

    #[test]
    fn reveal_flag_accepts_both_spellings_and_rejects_unknown() {
        assert!(!parse_reveal_flag(&[]).unwrap());
        assert!(parse_reveal_flag(&["--reveal".to_string()]).unwrap());
        assert!(parse_reveal_flag(&["--show".to_string()]).unwrap());
        assert!(parse_reveal_flag(&["--bogus".to_string()]).is_err());
    }
}
