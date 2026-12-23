// Vault CLI: early headless remote unlock plus
// `clawde vault status|init|publish`.

use anyhow::{anyhow, bail, Context};
use clawde_core::config::Settings;
use clawde_core::vault::{self, VaultPayload};
use clawde_core::AuthStore;
use std::path::{Path, PathBuf};

pub const VAULT_USAGE: &str = r#"Usage: clawde vault <status|init|publish> [OPTIONS]

Manage Clawde's credential vault files.

Commands:
  status                 Show vault status, local vault path, publish path,
                         published encoding and remembered URL
  init, publish          Merge ~/.clawde/auth.json and any existing vault.json
                         copies, then write the complete set to
                         ~/.clawde/vault.json and /var/www/clawde/vault.json so
                         a web server can publish it for remote devices
  help                   Show this help

Options for init/publish:
  --encrypt              Encrypt the published /var/www/clawde/vault.json as
                         an Argon2id + XChaCha20-Poly1305 envelope. Local
                         ~/.clawde/auth.json and ~/.clawde/vault.json stay
                         plaintext. The password comes from
                         CLAWDE_VAULT_PASSWORD, CLAWDE_VAULT_PASSWORD_FILE,
                         --vault-password-file PATH, or a terminal prompt.
  --vault-password-file PATH
                         Read the encryption password from PATH.

Publish flow:
  Run `clawde vault init --encrypt` after changing credentials. auth.json, the
  local ~/.clawde/vault.json and an existing /var/www/clawde/vault.json are
  merged commutatively; every existing auth.json/vault.json file is rewritten
  with the same active, non-duplicated keys. vault.json files carry an `origin`
  field (local path or remote URL) as metadata only. auth.json is kept, not
  removed. The published copy uses mode 0644; local copies use mode 0600.
  Without --encrypt the published copy stays plaintext; an encrypted publish
  copy is never silently replaced by a plaintext one. Normal saves and pulls
  skip an encrypted publish copy, so rerun `clawde vault init --encrypt` after
  credential changes. Encrypted local vaults are paused; keep
  ~/.clawde/vault.json plaintext.

Pull flow:
  On another device, run /password and enter the vault site/URL. Enter the
  vault password for an encrypted publish copy. Leave the password blank for
  a plaintext vault served without auth. Check Save local copy to also create
  ~/.clawde/vault.json when it is missing.
  After a successful pull, every existing auth.json and vault.json copy is
  rewritten with the same merged, non-duplicated credentials, and vault.json
  copies record the remote URL as their origin.

Headless unlock:
  Set CLAWDE_VAULT_URL plus CLAWDE_VAULT_PASSWORD (optionally a password file
  via CLAWDE_VAULT_PASSWORD_FILE or --vault-password-file PATH) to fetch a
  remote vault before startup. A local plaintext vault.json loads
  automatically and needs no unlock.

Environment overrides:
  CLAWDE_VAULT_PATH          Local vault.json path used with auth.json
                             (default <config dir>/vault.json, normally
                             ~/.clawde/vault.json)
  CLAWDE_VAULT_PUBLISH_PATH  Publish target for `clawde vault init`
                             (default /var/www/clawde/vault.json)
"#;

/// Remove `--vault-password-file <PATH>` / `--vault-password-file=<PATH>` from
/// an argument vector in place so subcommand parsers never see it. Returns the
/// extracted path, if any.
pub fn take_vault_password_file(args: &mut Vec<String>) -> anyhow::Result<Option<PathBuf>> {
    let mut found: Option<PathBuf> = None;
    let mut index = 0usize;
    while index < args.len() {
        let arg = args[index].clone();
        if arg == "--vault-password-file" {
            if index + 1 >= args.len() {
                bail!("--vault-password-file requires a path");
            }
            if found.is_some() {
                bail!("--vault-password-file may only be provided once");
            }
            found = Some(PathBuf::from(&args[index + 1]));
            args.drain(index..=index + 1);
        } else if let Some(value) = arg.strip_prefix("--vault-password-file=") {
            if value.is_empty() {
                bail!("--vault-password-file requires a path");
            }
            if found.is_some() {
                bail!("--vault-password-file may only be provided once");
            }
            found = Some(PathBuf::from(value));
            args.remove(index);
        } else {
            index += 1;
        }
    }
    Ok(found)
}

/// Unlock a remote vault before any store/provider is built. With no remote
/// URL, the local vault is plaintext and loads automatically, so nothing is
/// unlocked here. A missing local vault is a harmless no-op for env-only
/// opt-in and an error for an explicit password file with no URL.
///
/// Source precedence: `CLAWDE_VAULT_PASSWORD`, then
/// `CLAWDE_VAULT_PASSWORD_FILE`, then `--vault-password-file PATH`.
pub fn early_unlock(password_file: Option<&Path>) -> anyhow::Result<()> {
    let env_password_set = std::env::var("CLAWDE_VAULT_PASSWORD")
        .ok()
        .is_some_and(|value| !value.is_empty());
    let env_file_set =
        std::env::var_os("CLAWDE_VAULT_PASSWORD_FILE").is_some_and(|path| !path.is_empty());
    if env_password_set || env_file_set {
        return match vault::auto_unlock_from_env() {
            Ok(unlocked) => {
                if unlocked {
                    vault::sync_unlocked_stores();
                }
                Ok(())
            }
            Err(error) => Err(anyhow!("failed to unlock credential vault: {error}")),
        };
    }
    match password_file {
        Some(path) => {
            let unlocked = vault::auto_unlock_from_password_file(path).with_context(|| {
                format!("failed to unlock credential vault from {}", path.display())
            })?;
            if unlocked {
                vault::sync_unlocked_stores();
                Ok(())
            } else if let Some(url) = vault::configured_vault_url() {
                let display_url = vault::Vault::strip_url_password(&url);
                bail!(
                    "failed to unlock credential vault at {display_url}: check the password and vault URL"
                )
            } else if vault::default_vault_path().is_file() {
                // The local vault is plaintext and loads automatically.
                Ok(())
            } else {
                bail!(
                    "failed to unlock credential vault: set CLAWDE_VAULT_URL for a remote vault or keep a plaintext vault at {}",
                    vault::default_vault_path().display()
                )
            }
        }
        None => Ok(()),
    }
}

pub async fn run(args: &[String]) -> anyhow::Result<()> {
    match args.first().map(String::as_str) {
        None | Some("status") => {
            status();
            Ok(())
        }
        Some("init") | Some("publish") => publish(&args[1..]),
        Some("help") | Some("--help") | Some("-h") => {
            print!("{VAULT_USAGE}");
            Ok(())
        }
        Some(other) => bail!("unknown vault subcommand '{other}'\n\n{VAULT_USAGE}"),
    }
}

fn status() {
    if let Err(error) = vault::auto_unlock_from_env() {
        eprintln!("warning: vault unlock from environment failed: {error}");
    }
    let status = vault::status();
    println!("{}", status.describe());
    if status.publish_exists {
        let encrypted = std::fs::read(&status.publish_path)
            .map(|bytes| vault::Vault::parse_envelope(&bytes).is_ok())
            .unwrap_or(false);
        println!(
            "published encoding: {}",
            if encrypted { "encrypted" } else { "plaintext" }
        );
    }
    let remembered = Settings::load_sync()
        .ok()
        .and_then(|settings| settings.config.vault_url)
        .map(|url| vault::Vault::strip_url_password(&url));
    println!(
        "configured URL: {}",
        remembered
            .as_deref()
            .filter(|url| !url.trim().is_empty())
            .unwrap_or("(none)")
    );
    if let Some(payload) = vault::unlocked_payload() {
        println!(
            "unlocked contents: {} credential(s), {} key pool(s)",
            payload.credentials.len(),
            payload.keys.len()
        );
    }
    if std::env::var_os("CLAWDE_VAULT_PASSWORD").is_some()
        || std::env::var_os("CLAWDE_VAULT_PASSWORD_FILE").is_some()
    {
        println!("environment unlock: configured");
    }
}

/// Merge all existing `auth.json`/`vault.json` stores and write the complete
/// set back to the local and published vault copies (plus auth.json when it
/// exists). With a password the published copy is written as an encrypted
/// envelope; local auth.json and vault.json stay plaintext.
fn publish(args: &[String]) -> anyhow::Result<()> {
    let mut encrypt = false;
    let mut password_file: Option<PathBuf> = None;
    let mut index = 0usize;
    while index < args.len() {
        let arg = args[index].as_str();
        if arg == "--encrypt" {
            encrypt = true;
            index += 1;
        } else if arg == "--vault-password-file" {
            let Some(value) = args.get(index + 1) else {
                bail!("--vault-password-file requires a path");
            };
            if password_file.is_some() {
                bail!("--vault-password-file may only be provided once");
            }
            password_file = Some(PathBuf::from(value));
            index += 2;
        } else if let Some(value) = arg.strip_prefix("--vault-password-file=") {
            if value.is_empty() {
                bail!("--vault-password-file requires a path");
            }
            if password_file.is_some() {
                bail!("--vault-password-file may only be provided once");
            }
            password_file = Some(PathBuf::from(value));
            index += 1;
        } else {
            bail!("unknown vault init option '{arg}'\n\n{VAULT_USAGE}");
        }
    }
    let password = if encrypt {
        let password = resolve_publish_password(password_file.as_deref())?;
        if password.chars().count() < vault::MIN_PASSWORD_LEN {
            bail!(
                "vault password must be at least {} characters",
                vault::MIN_PASSWORD_LEN
            );
        }
        Some(password)
    } else {
        if password_file.is_some() {
            bail!("--vault-password-file requires --encrypt");
        }
        None
    };
    let auth_path = AuthStore::path();
    let local_path = vault::default_vault_path();
    let publish_path = vault::publish_vault_path();
    let had_auth = init_vault_files(&auth_path, &local_path, &publish_path, password.as_deref())?;
    if had_auth {
        println!(
            "Synced {}, {}, and {}",
            auth_path.display(),
            local_path.display(),
            publish_path.display()
        );
    } else {
        println!(
            "Wrote a copy of {} to {}",
            local_path.display(),
            publish_path.display()
        );
    }
    if password.is_some() {
        println!("Published copy is encrypted; local credential files stay plaintext.");
        println!("Other devices pull it with /password and the vault password.");
    } else {
        println!(
            "Serve it over HTTPS; other devices pull it with /password (blank password for plaintext)."
        );
    }
    Ok(())
}

/// Resolve the encryption password for `clawde vault init --encrypt`.
/// Precedence: `CLAWDE_VAULT_PASSWORD`, then `CLAWDE_VAULT_PASSWORD_FILE`,
/// then `--vault-password-file PATH`, then a hidden terminal prompt. Returns an
/// error when none is available so a scripted run never hangs.
fn resolve_publish_password(flag_file: Option<&Path>) -> anyhow::Result<String> {
    if let Ok(value) = std::env::var("CLAWDE_VAULT_PASSWORD") {
        if !value.is_empty() {
            return Ok(value);
        }
    }
    if let Some(path) = std::env::var_os("CLAWDE_VAULT_PASSWORD_FILE").filter(|p| !p.is_empty()) {
        let path = PathBuf::from(path);
        return vault::password_from_file(&path)
            .map(|password| password.to_string())
            .with_context(|| format!("failed to read vault password from {}", path.display()));
    }
    if let Some(path) = flag_file {
        return vault::password_from_file(path)
            .map(|password| password.to_string())
            .with_context(|| format!("failed to read vault password from {}", path.display()));
    }
    if let Some(password) = prompt_password("Vault password (min 7 characters): ")? {
        if password.is_empty() {
            bail!("a password is required with --encrypt");
        }
        return Ok(password);
    }
    bail!(
        "--encrypt needs a password: set CLAWDE_VAULT_PASSWORD or CLAWDE_VAULT_PASSWORD_FILE, pass --vault-password-file PATH, or run from a terminal"
    )
}

/// Read a password from the terminal without echoing it. Returns `Ok(None)`
/// when stdin is not a terminal, so scripted runs must use an env var or a
/// password file instead of hanging.
fn prompt_password(prompt: &str) -> anyhow::Result<Option<String>> {
    use std::io::{IsTerminal, Write};
    if !std::io::stdin().is_terminal() {
        return Ok(None);
    }
    print!("{prompt}");
    std::io::stdout().flush().ok();
    crossterm::terminal::enable_raw_mode().context("failed to enable hidden password input")?;
    let result = (|| -> anyhow::Result<String> {
        let mut password = String::new();
        loop {
            let event = crossterm::event::read().context("failed to read password")?;
            let crossterm::event::Event::Key(key) = event else {
                continue;
            };
            if key.kind != crossterm::event::KeyEventKind::Press {
                continue;
            }
            match key.code {
                crossterm::event::KeyCode::Enter => return Ok(password),
                crossterm::event::KeyCode::Backspace => {
                    let _ = password.pop();
                }
                crossterm::event::KeyCode::Esc => bail!("password entry cancelled"),
                crossterm::event::KeyCode::Char('c')
                    if key
                        .modifiers
                        .contains(crossterm::event::KeyModifiers::CONTROL) =>
                {
                    bail!("password entry cancelled");
                }
                crossterm::event::KeyCode::Char(ch) => password.push(ch),
                _ => {}
            }
        }
    })();
    let _ = crossterm::terminal::disable_raw_mode();
    println!();
    result.map(Some)
}

/// Read one plaintext credential file for [`init_vault_files`]. Returns `None`
/// when the file is absent and an error when it is encrypted or malformed.
fn read_plaintext_file(path: &Path, label: &str) -> anyhow::Result<Option<VaultPayload>> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("failed to read {label} at {}", path.display()))
        }
    };
    if vault::Vault::parse_envelope(&bytes).is_ok() {
        bail!(
            "{label} at {} is encrypted; encrypted local vaults are paused — keep vault.json plaintext",
            path.display()
        );
    }
    let payload: VaultPayload = serde_json::from_slice(&bytes)
        .with_context(|| format!("{label} at {} is not valid JSON", path.display()))?;
    Ok(Some(payload))
}

/// Read the existing publish copy for [`init_vault_files`]. Plaintext is
/// merged as before. An encrypted publish copy is unlocked with the
/// `--encrypt` password and merged; without `--encrypt` it is refused so a
/// plaintext run cannot silently downgrade it. If the password does not
/// unlock an encrypted copy, warn and publish a fresh encrypted copy from
/// the local/auth files instead of blocking a password change.
fn read_publish_source(
    path: &Path,
    password: Option<&str>,
) -> anyhow::Result<Option<VaultPayload>> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("failed to read published vault at {}", path.display()))
        }
    };
    if let Ok(envelope) = vault::Vault::parse_envelope(&bytes) {
        let Some(password) = password else {
            bail!(
                "published vault at {} is encrypted; pass --encrypt with the vault password to keep it encrypted",
                path.display()
            );
        };
        return match vault::Vault::unlock(&envelope, password) {
            Ok(unlocked) => Ok(Some(unlocked.payload().clone())),
            Err(error) => {
                eprintln!(
                    "warning: could not unlock existing encrypted publish copy at {} ({error}); replacing it with the merged local credentials",
                    path.display()
                );
                Ok(None)
            }
        };
    }
    let payload: VaultPayload = serde_json::from_slice(&bytes)
        .with_context(|| format!("published vault at {} is not valid JSON", path.display()))?;
    Ok(Some(payload))
}

/// Merge `auth_path`, `local_path`, and an existing `publish_path`
/// commutatively. Writes the complete set to `local_path` and `publish_path`
/// and, when `auth_path` exists, rewrites it with the same entries and no
/// origin metadata. When `password` is set, the publish copy is encrypted and
/// local files stay plaintext. Returns true when `auth_path` existed.
fn init_vault_files(
    auth_path: &Path,
    local_path: &Path,
    publish_path: &Path,
    password: Option<&str>,
) -> anyhow::Result<bool> {
    if local_path == auth_path || publish_path == auth_path || publish_path == local_path {
        bail!(
            "vault paths must differ (auth {}, local {}, publish {})",
            auth_path.display(),
            local_path.display(),
            publish_path.display()
        );
    }
    let auth_payload = read_plaintext_file(auth_path, "auth store")?;
    let local_payload = read_plaintext_file(local_path, "local vault")?;
    let publish_payload = read_publish_source(publish_path, password)?;
    let had_auth = auth_payload.is_some();
    let existing_origin = local_payload
        .as_ref()
        .and_then(|payload| payload.origin.clone())
        .or_else(|| {
            publish_payload
                .as_ref()
                .and_then(|payload| payload.origin.clone())
        });
    let mut merged = VaultPayload::default();
    for payload in [local_payload, auth_payload, publish_payload]
        .into_iter()
        .flatten()
    {
        vault::merge_commutative(&mut merged, &payload);
    }
    vault::canonicalize_payload(&mut merged);
    if merged.is_empty() {
        bail!(
            "no credentials or keys to publish in {} or {}",
            auth_path.display(),
            local_path.display()
        );
    }
    let origin = match existing_origin {
        Some(origin @ vault::VaultOrigin::Remote { .. }) => origin,
        _ => vault::VaultOrigin::local(local_path),
    };
    let mut vault_copy = merged.clone();
    vault_copy.origin = Some(origin);
    vault::save_payload_plaintext(&vault_copy, local_path)
        .with_context(|| format!("failed to write local vault at {}", local_path.display()))?;
    match password {
        Some(password) => vault::save_published_encrypted(&vault_copy, password, publish_path),
        None => vault::save_published_plaintext(&vault_copy, publish_path),
    }
    .with_context(|| {
        format!(
            "failed to write published vault at {}",
            publish_path.display()
        )
    })?;
    if had_auth {
        let mut auth_copy = merged.clone();
        auth_copy.origin = None;
        vault::save_payload_plaintext(&auth_copy, auth_path)
            .with_context(|| format!("failed to write auth store at {}", auth_path.display()))?;
    }
    Ok(had_auth)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clawde_core::auth_store::StoredCredential;

    fn sample_auth_json(key: &str) -> String {
        format!(r#"{{"credentials":{{"anthropic":{{"type":"api","key":"{key}"}}}}}}"#)
    }

    #[test]
    fn take_vault_password_file_strips_both_forms() {
        let mut args = vec![
            "clawde".to_string(),
            "--print".to_string(),
            "--vault-password-file".to_string(),
            "/tmp/pw".to_string(),
            "hello".to_string(),
        ];
        let path = take_vault_password_file(&mut args).expect("extract");
        assert_eq!(path, Some(PathBuf::from("/tmp/pw")));
        assert_eq!(
            args,
            vec![
                "clawde".to_string(),
                "--print".to_string(),
                "hello".to_string()
            ]
        );

        let mut args = vec![
            "clawde".to_string(),
            "--vault-password-file=/tmp/other".to_string(),
        ];
        let path = take_vault_password_file(&mut args).expect("extract");
        assert_eq!(path, Some(PathBuf::from("/tmp/other")));
        assert_eq!(args, vec!["clawde".to_string()]);
    }

    #[test]
    fn take_vault_password_file_rejects_missing_and_duplicate_values() {
        let mut missing = vec!["clawde".to_string(), "--vault-password-file".to_string()];
        assert!(take_vault_password_file(&mut missing).is_err());

        let mut duplicate = vec![
            "clawde".to_string(),
            "--vault-password-file".to_string(),
            "a".to_string(),
            "--vault-password-file".to_string(),
            "b".to_string(),
        ];
        assert!(take_vault_password_file(&mut duplicate).is_err());
    }

    #[test]
    fn init_keeps_auth_and_writes_synced_vault_copies() {
        let dir = tempfile::tempdir().expect("tempdir");
        let auth_path = dir.path().join("auth.json");
        let local_path = dir.path().join(".clawde").join("vault.json");
        let publish_path = dir.path().join("www").join("vault.json");
        std::fs::write(&auth_path, sample_auth_json("sk-ant-publish-key")).unwrap();

        assert!(init_vault_files(&auth_path, &local_path, &publish_path, None).expect("init"));

        assert!(auth_path.exists(), "auth.json must be kept");
        let auth: VaultPayload =
            serde_json::from_slice(&std::fs::read(&auth_path).unwrap()).unwrap();
        let local: VaultPayload =
            serde_json::from_slice(&std::fs::read(&local_path).unwrap()).unwrap();
        let published: VaultPayload =
            serde_json::from_slice(&std::fs::read(&publish_path).unwrap()).unwrap();
        assert!(
            auth.origin.is_none(),
            "auth.json must not carry origin metadata"
        );
        assert_eq!(auth.credentials, local.credentials);
        assert_eq!(auth.keys, local.keys);
        assert_eq!(local.credentials, published.credentials);
        assert_eq!(local.keys, published.keys);
        for payload in [&auth, &local, &published] {
            assert!(matches!(
                payload.credentials.get("anthropic"),
                Some(StoredCredential::ApiKey { key }) if key == "sk-ant-publish-key"
            ));
        }
        let expected_origin = vault::VaultOrigin::local(&local_path);
        assert_eq!(local.origin, Some(expected_origin.clone()));
        assert_eq!(published.origin, Some(expected_origin));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let local_mode = std::fs::metadata(&local_path)
                .expect("meta")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(local_mode, 0o600, "local vault must be user-only");
            let publish_mode = std::fs::metadata(&publish_path)
                .expect("meta")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(publish_mode, 0o644, "published vault must be web-readable");
        }
    }

    #[test]
    fn init_merges_auth_into_existing_local_vault_and_rewrites_all_copies() {
        let dir = tempfile::tempdir().expect("tempdir");
        let auth_path = dir.path().join("auth.json");
        let local_path = dir.path().join("vault.json");
        let publish_path = dir.path().join("www").join("vault.json");
        std::fs::write(
            &local_path,
            r#"{
                "credentials": {
                    "anthropic": {"type": "api", "key": "sk-ant-old"},
                    "deepseek": {"type": "api", "key": "sk-deepseek-local"}
                },
                "keys": {"groq": ["gsk-old-key-12345678"]}
            }"#,
        )
        .unwrap();
        std::fs::write(
            &auth_path,
            r#"{
                "credentials": {"anthropic": {"type": "api", "key": "sk-ant-new"}},
                "keys": {"groq": ["gsk-new-key-12345678", "gsk-old-key-12345678"]}
            }"#,
        )
        .unwrap();

        assert!(init_vault_files(&auth_path, &local_path, &publish_path, None).expect("init"));

        assert!(auth_path.exists(), "auth.json must be kept");
        let auth: VaultPayload =
            serde_json::from_slice(&std::fs::read(&auth_path).unwrap()).unwrap();
        let local: VaultPayload =
            serde_json::from_slice(&std::fs::read(&local_path).unwrap()).unwrap();
        let published: VaultPayload =
            serde_json::from_slice(&std::fs::read(&publish_path).unwrap()).unwrap();
        assert!(auth.origin.is_none());
        for payload in [&auth, &local, &published] {
            assert!(!payload.credentials.contains_key("anthropic"));
            assert_eq!(
                payload.keys.get("anthropic"),
                Some(&vec!["sk-ant-new".to_string(), "sk-ant-old".to_string(),])
            );
            assert!(matches!(
                payload.credentials.get("deepseek"),
                Some(StoredCredential::ApiKey { key }) if key == "sk-deepseek-local"
            ));
            assert_eq!(
                payload.keys.get("groq"),
                Some(&vec![
                    "gsk-new-key-12345678".to_string(),
                    "gsk-old-key-12345678".to_string()
                ])
            );
        }
        assert_eq!(auth.credentials, local.credentials);
        assert_eq!(local.credentials, published.credentials);
        assert_eq!(auth.keys, local.keys);
        assert_eq!(local.keys, published.keys);
    }

    #[test]
    fn init_merges_existing_publish_copy_and_dedupes_keys() {
        let dir = tempfile::tempdir().expect("tempdir");
        let auth_path = dir.path().join("auth.json");
        let local_path = dir.path().join("vault.json");
        let publish_path = dir.path().join("www").join("vault.json");
        std::fs::create_dir_all(publish_path.parent().unwrap()).unwrap();
        std::fs::write(
            &publish_path,
            r#"{"origin":{"kind":"remote","url":"https://example.invalid/vault.json"},"keys":{"groq":["gsk-shared-12345678","gsk-publish-only-12345678"]}}"#,
        )
        .unwrap();
        std::fs::write(
            &auth_path,
            r#"{"keys":{"groq":["gsk-shared-12345678","gsk-auth-only-12345678"]}}"#,
        )
        .unwrap();

        assert!(init_vault_files(&auth_path, &local_path, &publish_path, None).expect("init"));

        let expected = vec![
            "gsk-auth-only-12345678".to_string(),
            "gsk-publish-only-12345678".to_string(),
            "gsk-shared-12345678".to_string(),
        ];
        let auth: VaultPayload =
            serde_json::from_slice(&std::fs::read(&auth_path).unwrap()).unwrap();
        let local: VaultPayload =
            serde_json::from_slice(&std::fs::read(&local_path).unwrap()).unwrap();
        let published: VaultPayload =
            serde_json::from_slice(&std::fs::read(&publish_path).unwrap()).unwrap();
        assert!(auth.origin.is_none());
        for payload in [&auth, &local, &published] {
            assert_eq!(payload.keys.get("groq"), Some(&expected));
        }
        let expected_origin = vault::VaultOrigin::Remote {
            url: "https://example.invalid/vault.json".to_string(),
        };
        assert_eq!(local.origin, Some(expected_origin.clone()));
        assert_eq!(published.origin, Some(expected_origin));
    }

    #[test]
    fn init_without_auth_json_republishes_existing_local_vault() {
        let dir = tempfile::tempdir().expect("tempdir");
        let auth_path = dir.path().join("auth.json");
        let local_path = dir.path().join("vault.json");
        let publish_path = dir.path().join("www").join("vault.json");
        std::fs::write(&local_path, sample_auth_json("sk-ant-local-only")).unwrap();

        assert!(!init_vault_files(&auth_path, &local_path, &publish_path, None).expect("init"));

        assert!(local_path.exists());
        let published: VaultPayload =
            serde_json::from_slice(&std::fs::read(&publish_path).unwrap()).unwrap();
        assert!(matches!(
            published.credentials.get("anthropic"),
            Some(StoredCredential::ApiKey { key }) if key == "sk-ant-local-only"
        ));
    }

    #[test]
    fn init_rejects_missing_empty_and_encrypted_inputs() {
        let dir = tempfile::tempdir().expect("tempdir");
        let auth_path = dir.path().join("auth.json");
        let local_path = dir.path().join("vault.json");
        let publish_path = dir.path().join("www").join("vault.json");

        let missing = init_vault_files(&auth_path, &local_path, &publish_path, None).unwrap_err();
        assert!(missing.to_string().contains("no credentials"), "{missing}");

        std::fs::write(&auth_path, r#"{"credentials":{},"keys":{}}"#).unwrap();
        let empty = init_vault_files(&auth_path, &local_path, &publish_path, None).unwrap_err();
        assert!(empty.to_string().contains("no credentials"), "{empty}");
        assert!(auth_path.exists(), "empty auth.json must stay on failure");

        let mut payload = VaultPayload::default();
        payload.credentials.insert(
            "anthropic".into(),
            StoredCredential::ApiKey {
                key: "sk-ant-encrypted".into(),
            },
        );
        let envelope = vault::Vault::from_plaintext(payload)
            .expect("plaintext")
            .to_envelope()
            .expect("envelope");
        std::fs::write(&local_path, serde_json::to_vec(&envelope).unwrap()).unwrap();
        let encrypted = init_vault_files(&auth_path, &local_path, &publish_path, None).unwrap_err();
        assert!(encrypted.to_string().contains("encrypted"), "{encrypted}");
    }

    const PASSWORD: &str = "correct horse battery staple";

    #[test]
    fn init_with_encrypt_writes_encrypted_publish_and_keeps_local_plaintext() {
        let dir = tempfile::tempdir().expect("tempdir");
        let auth_path = dir.path().join("auth.json");
        let local_path = dir.path().join(".clawde").join("vault.json");
        let publish_path = dir.path().join("www").join("vault.json");
        std::fs::write(&auth_path, sample_auth_json("sk-ant-publish-key")).unwrap();

        assert!(
            init_vault_files(&auth_path, &local_path, &publish_path, Some(PASSWORD)).expect("init")
        );

        let local: VaultPayload =
            serde_json::from_slice(&std::fs::read(&local_path).unwrap()).unwrap();
        let published_bytes = std::fs::read(&publish_path).unwrap();
        let published_text = String::from_utf8_lossy(&published_bytes);
        assert!(
            !published_text.contains("sk-ant-publish-key"),
            "encrypted publish leaked a key: {published_text}"
        );
        let envelope = vault::Vault::parse_envelope(&published_bytes).expect("envelope");
        let unlocked = vault::Vault::unlock(&envelope, PASSWORD).expect("unlock");
        assert_eq!(unlocked.payload().credentials, local.credentials);
        assert_eq!(unlocked.payload().keys, local.keys);
        assert_eq!(unlocked.payload().origin, local.origin);
        assert!(vault::Vault::unlock(&envelope, "wrong password entirely").is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let publish_mode = std::fs::metadata(&publish_path)
                .expect("meta")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(publish_mode, 0o644, "published vault must be web-readable");
            let local_mode = std::fs::metadata(&local_path)
                .expect("meta")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(local_mode, 0o600, "local vault must be user-only");
        }
    }

    #[test]
    fn init_with_encrypt_merges_encrypted_publish_and_supports_password_change() {
        let dir = tempfile::tempdir().expect("tempdir");
        let auth_path = dir.path().join("auth.json");
        let local_path = dir.path().join("vault.json");
        let publish_path = dir.path().join("www").join("vault.json");
        std::fs::write(&auth_path, sample_auth_json("sk-ant-first-key")).unwrap();
        init_vault_files(&auth_path, &local_path, &publish_path, Some(PASSWORD))
            .expect("first init");

        // Add a key that exists only in the encrypted publish copy; a
        // republish with the same password must merge it back in.
        let bytes = std::fs::read(&publish_path).unwrap();
        let envelope = vault::Vault::parse_envelope(&bytes).unwrap();
        let mut payload = vault::Vault::unlock(&envelope, PASSWORD)
            .unwrap()
            .payload()
            .clone();
        payload
            .keys
            .entry("nvidia".to_string())
            .or_default()
            .push("nvapi-publish-only".to_string());
        vault::save_published_encrypted(&payload, PASSWORD, &publish_path).unwrap();

        std::fs::write(&auth_path, sample_auth_json("sk-ant-second-key")).unwrap();
        init_vault_files(&auth_path, &local_path, &publish_path, Some(PASSWORD))
            .expect("second init");
        let bytes = std::fs::read(&publish_path).unwrap();
        let envelope = vault::Vault::parse_envelope(&bytes).unwrap();
        let unlocked = vault::Vault::unlock(&envelope, PASSWORD).expect("unlock");
        assert_eq!(
            unlocked.payload().keys.get("nvidia"),
            Some(&vec!["nvapi-publish-only".to_string()])
        );
        assert_eq!(
            unlocked.payload().keys.get("anthropic"),
            Some(&vec![
                "sk-ant-first-key".to_string(),
                "sk-ant-second-key".to_string()
            ])
        );

        // A new password replaces the old encrypted copy with local keys kept.
        let new_password = "a new vault password";
        init_vault_files(&auth_path, &local_path, &publish_path, Some(new_password))
            .expect("password change");
        let bytes = std::fs::read(&publish_path).unwrap();
        let envelope = vault::Vault::parse_envelope(&bytes).unwrap();
        assert!(vault::Vault::unlock(&envelope, PASSWORD).is_err());
        let unlocked = vault::Vault::unlock(&envelope, new_password).expect("new password");
        assert_eq!(
            unlocked.payload().keys.get("nvidia"),
            Some(&vec!["nvapi-publish-only".to_string()])
        );
        assert_eq!(
            unlocked.payload().keys.get("anthropic"),
            Some(&vec![
                "sk-ant-first-key".to_string(),
                "sk-ant-second-key".to_string()
            ])
        );
    }

    #[test]
    fn init_without_encrypt_refuses_to_replace_an_encrypted_publish_copy() {
        let dir = tempfile::tempdir().expect("tempdir");
        let auth_path = dir.path().join("auth.json");
        let local_path = dir.path().join("vault.json");
        let publish_path = dir.path().join("www").join("vault.json");
        std::fs::write(&auth_path, sample_auth_json("sk-ant-publish-key")).unwrap();
        init_vault_files(&auth_path, &local_path, &publish_path, Some(PASSWORD))
            .expect("encrypted init");
        let before = std::fs::read(&publish_path).unwrap();

        let error = init_vault_files(&auth_path, &local_path, &publish_path, None).unwrap_err();
        assert!(error.to_string().contains("encrypted"), "{error}");
        let after = std::fs::read(&publish_path).unwrap();
        assert_eq!(
            before, after,
            "plaintext init must not overwrite encrypted copy"
        );
        assert!(vault::Vault::parse_envelope(&after).is_ok());
    }
}
