//! Standalone gateway binary: `clawde-gateway`.

use clawde_gateway::config::EffectiveGatewayConfig;

fn main() -> anyhow::Result<()> {
    // Minimal arg parsing: --port N, --key K, --allow-non-loopback, --tls-cert/--tls-key.
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut port: Option<u16> = None;
    let mut cli_key: Option<String> = None;
    let mut allow_non_loopback = false;
    let mut tls_cert: Option<String> = None;
    let mut tls_key: Option<String> = None;
    let mut routing_events: Option<String> = None;
    let mut vault_password_file: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--port" => {
                i += 1;
                port = Some(
                    args.get(i)
                        .ok_or_else(|| anyhow::anyhow!("--port needs a value"))?
                        .parse()?,
                );
            }
            "--key" => {
                i += 1;
                cli_key = Some(
                    args.get(i)
                        .ok_or_else(|| anyhow::anyhow!("--key needs a value"))?
                        .clone(),
                );
            }
            "--allow-non-loopback" => allow_non_loopback = true,
            "--tls-cert" => {
                i += 1;
                tls_cert = Some(
                    args.get(i)
                        .ok_or_else(|| anyhow::anyhow!("--tls-cert needs a value"))?
                        .clone(),
                );
            }
            "--tls-key" => {
                i += 1;
                tls_key = Some(
                    args.get(i)
                        .ok_or_else(|| anyhow::anyhow!("--tls-key needs a value"))?
                        .clone(),
                );
            }
            "--routing-events" => {
                i += 1;
                routing_events = Some(
                    args.get(i)
                        .ok_or_else(|| anyhow::anyhow!("--routing-events needs a value"))?
                        .clone(),
                );
            }
            "--vault-password-file" => {
                i += 1;
                vault_password_file = Some(
                    args.get(i)
                        .ok_or_else(|| anyhow::anyhow!("--vault-password-file needs a value"))?
                        .clone(),
                );
            }
            arg if arg.starts_with("--vault-password-file=") => {
                let value = &arg["--vault-password-file=".len()..];
                if value.is_empty() {
                    return Err(anyhow::anyhow!("--vault-password-file needs a value"));
                }
                vault_password_file = Some(value.to_string());
            }
            "--help" | "-h" => {
                println!(
                    "Usage: clawde-gateway [--port N] [--key K] [--allow-non-loopback] \
                     [--tls-cert PATH] [--tls-key PATH] [--routing-events PATH] \
                     [--vault-password-file PATH]"
                );
                return Ok(());
            }
            other => return Err(anyhow::anyhow!("unknown argument: {other}")),
        }
        i += 1;
    }

    // Headless vault unlock before settings/credentials/providers are loaded.
    // Source precedence: env password, env password file, explicit flag.
    let env_password_set = std::env::var("CLAWDE_VAULT_PASSWORD")
        .ok()
        .is_some_and(|value| !value.is_empty());
    let env_file_set =
        std::env::var_os("CLAWDE_VAULT_PASSWORD_FILE").is_some_and(|path| !path.is_empty());
    if env_password_set || env_file_set {
        let unlocked = clawde_core::vault::auto_unlock_from_env()
            .map_err(|e| anyhow::anyhow!("failed to unlock credential vault: {e}"))?;
        if unlocked {
            clawde_core::vault::sync_unlocked_stores();
        }
    } else if let Some(path) = vault_password_file {
        let unlocked =
            clawde_core::vault::auto_unlock_from_password_file(std::path::Path::new(&path))
                .map_err(|e| anyhow::anyhow!("failed to unlock credential vault: {e}"))?;
        if !unlocked {
            return Err(anyhow::anyhow!(
                "failed to unlock credential vault: no vault found (check path/URL)"
            ));
        }
        clawde_core::vault::sync_unlocked_stores();
    }

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async move {
        let settings = clawde_core::config::Settings::load()
            .await
            .unwrap_or_default();
        let mut base = settings.gateway.clone();
        if let Some(p) = port {
            base.listen = format!("127.0.0.1:{p}");
        }
        if allow_non_loopback {
            base.allow_non_loopback = true;
        }
        if let Some(cert) = tls_cert {
            base.tls_cert_path = Some(cert);
        }
        if let Some(key) = tls_key {
            base.tls_key_path = Some(key);
        }
        if let Some(path) = routing_events {
            base.routing_events_path = Some(path);
        }
        let config = EffectiveGatewayConfig::from_settings(&base, cli_key)
            .map_err(|e| anyhow::anyhow!(e))?;
        clawde_gateway::run_gateway(&config).await
    })
}
