// account_transfer.rs — `clawde accounts export|import`.
//
// Moves stored Anthropic/Codex profiles (the registry metadata plus each
// profile's credential files under `accounts/<provider>/<id>/`) between
// machines. Exports are plain JSON by default or AES-256-GCM encrypted with a
// PBKDF2-HMAC-SHA256 key derived from a passphrase
// (`CLAWDE_ACCOUNTS_PASSPHRASE`).
//
// The bundle contains live credentials, so every write is owner-only (0600)
// and an import validates every path component before touching the disk.
// Import merges: existing profiles are skipped unless `--overwrite` is given,
// and nothing is ever deleted.

use anyhow::{anyhow, bail, Context, Result};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use clawde_core::accounts::{AccountRegistry, ProviderAccounts};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM, NONCE_LEN};
use ring::pbkdf2::{self, PBKDF2_HMAC_SHA256};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};

const BUNDLE_FORMAT: &str = "clawde-accounts";
const ENCRYPTED_FORMAT: &str = "clawde-accounts-encrypted";
const BUNDLE_VERSION: u32 = 1;
const KDF_NAME: &str = "pbkdf2-hmac-sha256";
const KDF_ITERATIONS: u32 = 200_000;
const MIN_KDF_ITERATIONS: u32 = 10_000;
const MAX_KDF_ITERATIONS: u32 = 2_000_000;
const SALT_LEN: usize = 16;
const KEY_LEN: usize = 32;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AccountsBundle {
    format: String,
    version: u32,
    exported_at: String,
    registry: AccountRegistry,
    /// Relative path (`accounts/<provider>/<id>/<file>`) to base64 content.
    files: BTreeMap<String, String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct EncryptedEnvelope {
    format: String,
    version: u32,
    kdf: String,
    iterations: u32,
    salt: String,
    nonce: String,
    ciphertext: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportSummary {
    pub profiles: usize,
    pub files: usize,
    pub encrypted: bool,
    pub path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ImportSummary {
    pub profiles_imported: usize,
    pub profiles_skipped: usize,
    pub files_written: usize,
}

fn registry_path(dir: &Path) -> PathBuf {
    dir.join("accounts.json")
}

fn load_registry(dir: &Path) -> Result<AccountRegistry> {
    let path = registry_path(dir);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(AccountRegistry::default());
        }
        Err(error) => {
            return Err(error).with_context(|| format!("could not read {}", path.display()));
        }
    };
    serde_json::from_slice(&bytes)
        .with_context(|| format!("could not parse account registry {}", path.display()))
}

/// Write `bytes` to `path` atomically with owner-only permissions. When
/// `secure_parent` is true, the parent directory is created owner-only (0700);
/// callers pass false for an arbitrary `--out` path so a user directory such
/// as `$HOME` is never chmod-ed.
fn write_private_file(path: &Path, bytes: &[u8], secure_parent: bool) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("could not create directory {}", parent.display()))?;
        #[cfg(unix)]
        if secure_parent {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))
                .with_context(|| format!("could not secure directory {}", parent.display()))?;
        }
        #[cfg(not(unix))]
        let _ = secure_parent;
    }
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| anyhow!("invalid output path {}", path.display()))?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let tmp = path.with_file_name(format!(".{file_name}.tmp-{}-{}", std::process::id(), stamp));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = match options.open(&tmp) {
        Ok(file) => file,
        Err(error) => {
            return Err(error).with_context(|| format!("could not create {}", tmp.display()));
        }
    };
    use std::io::Write;
    if let Err(error) = file.write_all(bytes).and_then(|()| file.flush()) {
        drop(file);
        let _ = std::fs::remove_file(&tmp);
        return Err(error).with_context(|| format!("could not write {}", tmp.display()));
    }
    drop(file);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(error) = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600)) {
            let _ = std::fs::remove_file(&tmp);
            return Err(error).with_context(|| format!("could not secure {}", tmp.display()));
        }
    }
    if let Err(error) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(error).with_context(|| format!("could not replace {}", path.display()));
    }
    Ok(())
}

fn validate_path_component(component: &str) -> Result<()> {
    if component.is_empty()
        || component == "."
        || component == ".."
        || component.len() > 128
        || component
            .chars()
            .any(|ch| !(ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.')))
    {
        bail!("unsafe path component '{}'", component);
    }
    Ok(())
}

fn collect_files_recursive(
    dir: &Path,
    prefix: &mut Vec<String>,
    files: &mut BTreeMap<String, String>,
) -> Result<()> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error).with_context(|| format!("could not read {}", dir.display()));
        }
    };
    for entry in entries {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        // Hidden directories hold rollback backups; symlinks are never
        // exported because their target is outside the bundle's trust model.
        if file_type.is_symlink() || name.starts_with('.') {
            continue;
        }
        if file_type.is_dir() {
            prefix.push(name.to_string());
            collect_files_recursive(&entry.path(), prefix, files)?;
            prefix.pop();
        } else if file_type.is_file() {
            let bytes = std::fs::read(entry.path())
                .with_context(|| format!("could not read {}", entry.path().display()))?;
            let mut parts = prefix.clone();
            parts.push(name.to_string());
            let rel = parts.join("/");
            files.insert(rel, BASE64.encode(bytes));
        }
    }
    Ok(())
}

/// Collect the credential files under `dir/accounts/` and keep only those
/// that belong to a profile listed in `registry`.
fn collect_bundle_files(
    dir: &Path,
    registry: &AccountRegistry,
) -> Result<BTreeMap<String, String>> {
    let mut files = BTreeMap::new();
    let mut prefix = vec!["accounts".to_string()];
    collect_files_recursive(&dir.join("accounts"), &mut prefix, &mut files)?;
    files.retain(|rel, _| {
        let mut parts = rel.split('/');
        let (Some("accounts"), Some(provider), Some(profile)) =
            (parts.next(), parts.next(), parts.next())
        else {
            return false;
        };
        registry
            .providers
            .get(provider)
            .is_some_and(|section| section.profiles.contains_key(profile))
    });
    Ok(files)
}

fn bundle_metadata(registry: &AccountRegistry) -> AccountRegistry {
    // The local admin-user table is unrelated to provider accounts and holds
    // password hashes; never copy it into a portable bundle.
    let mut exported = registry.clone();
    exported.admin_users = None;
    exported
}

fn encrypt_bundle(bundle: &AccountsBundle, passphrase: &str) -> Result<Vec<u8>> {
    if passphrase.is_empty() {
        bail!("passphrase must not be empty");
    }
    let rng = SystemRandom::new();
    let mut salt = [0u8; SALT_LEN];
    let mut nonce_bytes = [0u8; NONCE_LEN];
    rng.fill(&mut salt)
        .map_err(|_| anyhow!("could not generate encryption salt"))?;
    rng.fill(&mut nonce_bytes)
        .map_err(|_| anyhow!("could not generate encryption nonce"))?;
    let mut key_bytes = [0u8; KEY_LEN];
    let iterations =
        NonZeroU32::new(KDF_ITERATIONS).ok_or_else(|| anyhow!("invalid KDF iteration count"))?;
    pbkdf2::derive(
        PBKDF2_HMAC_SHA256,
        iterations,
        &salt,
        passphrase.as_bytes(),
        &mut key_bytes,
    );
    let unbound = UnboundKey::new(&AES_256_GCM, &key_bytes)
        .map_err(|_| anyhow!("could not initialize cipher"))?;
    let key = LessSafeKey::new(unbound);
    let mut ciphertext = serde_json::to_vec(bundle)?;
    key.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(nonce_bytes),
        Aad::empty(),
        &mut ciphertext,
    )
    .map_err(|_| anyhow!("could not encrypt account bundle"))?;
    let envelope = EncryptedEnvelope {
        format: ENCRYPTED_FORMAT.to_string(),
        version: BUNDLE_VERSION,
        kdf: KDF_NAME.to_string(),
        iterations: KDF_ITERATIONS,
        salt: BASE64.encode(salt),
        nonce: BASE64.encode(nonce_bytes),
        ciphertext: BASE64.encode(ciphertext),
    };
    Ok(serde_json::to_vec_pretty(&envelope)?)
}

fn decrypt_envelope(envelope: EncryptedEnvelope, passphrase: &str) -> Result<AccountsBundle> {
    if envelope.format != ENCRYPTED_FORMAT || envelope.version != BUNDLE_VERSION {
        bail!("unsupported encrypted bundle format or version");
    }
    if envelope.kdf != KDF_NAME {
        bail!("unsupported key derivation function '{}'", envelope.kdf);
    }
    if !(MIN_KDF_ITERATIONS..=MAX_KDF_ITERATIONS).contains(&envelope.iterations) {
        bail!("unsupported KDF iteration count {}", envelope.iterations);
    }
    let salt = BASE64
        .decode(envelope.salt)
        .context("invalid base64 salt in encrypted bundle")?;
    if salt.len() != SALT_LEN {
        bail!("invalid salt length in encrypted bundle");
    }
    let nonce_vec = BASE64
        .decode(envelope.nonce)
        .context("invalid base64 nonce in encrypted bundle")?;
    let nonce_bytes: [u8; NONCE_LEN] = nonce_vec
        .try_into()
        .map_err(|_| anyhow!("invalid nonce length in encrypted bundle"))?;
    let mut ciphertext = BASE64
        .decode(envelope.ciphertext)
        .context("invalid base64 ciphertext in encrypted bundle")?;
    let mut key_bytes = [0u8; KEY_LEN];
    let iterations = NonZeroU32::new(envelope.iterations)
        .ok_or_else(|| anyhow!("invalid KDF iteration count"))?;
    pbkdf2::derive(
        PBKDF2_HMAC_SHA256,
        iterations,
        &salt,
        passphrase.as_bytes(),
        &mut key_bytes,
    );
    let unbound = UnboundKey::new(&AES_256_GCM, &key_bytes)
        .map_err(|_| anyhow!("could not initialize cipher"))?;
    let key = LessSafeKey::new(unbound);
    let plaintext = key
        .open_in_place(
            Nonce::assume_unique_for_key(nonce_bytes),
            Aad::empty(),
            &mut ciphertext,
        )
        .map_err(|_| anyhow!("could not decrypt bundle (wrong passphrase or corrupt file)"))?;
    serde_json::from_slice::<AccountsBundle>(plaintext)
        .context("decrypted bundle is not a valid accounts bundle")
}

/// Export stored provider profiles and credential files from `dir` to `out`.
/// When `passphrase` is set the bundle is encrypted with AES-256-GCM.
pub fn export_accounts(dir: &Path, out: &Path, passphrase: Option<&str>) -> Result<ExportSummary> {
    let registry = load_registry(dir)?;
    let files = collect_bundle_files(dir, &registry)?;
    let profiles = registry
        .providers
        .values()
        .map(|section| section.profiles.len())
        .sum();
    let bundle = AccountsBundle {
        format: BUNDLE_FORMAT.to_string(),
        version: BUNDLE_VERSION,
        exported_at: chrono::Utc::now().to_rfc3339(),
        registry: bundle_metadata(&registry),
        files,
    };
    let bytes = match passphrase {
        Some(passphrase) => encrypt_bundle(&bundle, passphrase)?,
        None => serde_json::to_vec_pretty(&bundle)?,
    };
    write_private_file(out, &bytes, false)?;
    Ok(ExportSummary {
        profiles,
        files: bundle.files.len(),
        encrypted: passphrase.is_some(),
        path: out.to_path_buf(),
    })
}

fn parse_bundle(bytes: &[u8], passphrase: Option<&str>) -> Result<AccountsBundle> {
    let value: serde_json::Value =
        serde_json::from_slice(bytes).context("bundle is not valid JSON")?;
    let format = value
        .get("format")
        .and_then(|entry| entry.as_str())
        .unwrap_or("");
    let bundle = if format == ENCRYPTED_FORMAT {
        let passphrase = passphrase.ok_or_else(|| {
            anyhow!("bundle is encrypted; set CLAWDE_ACCOUNTS_PASSPHRASE to decrypt it")
        })?;
        let envelope: EncryptedEnvelope =
            serde_json::from_value(value).context("invalid encrypted bundle")?;
        decrypt_envelope(envelope, passphrase)?
    } else if format == BUNDLE_FORMAT {
        serde_json::from_value(value).context("invalid accounts bundle")?
    } else {
        bail!("unknown bundle format '{}'", format);
    };
    if bundle.format != BUNDLE_FORMAT || bundle.version != BUNDLE_VERSION {
        bail!(
            "unsupported accounts bundle (format '{}', version {})",
            bundle.format,
            bundle.version
        );
    }
    Ok(bundle)
}

fn validate_bundle(bundle: &AccountsBundle) -> Result<()> {
    for (provider, section) in &bundle.registry.providers {
        validate_path_component(provider)?;
        for profile_id in section.profiles.keys() {
            validate_path_component(profile_id)?;
        }
    }
    for rel in bundle.files.keys() {
        let parts: Vec<&str> = rel.split('/').collect();
        if parts.len() < 4 || parts[0] != "accounts" {
            bail!("bundle contains an unsafe file path '{}'", rel);
        }
        for part in &parts {
            validate_path_component(part)
                .with_context(|| format!("bundle contains an unsafe file path '{}'", rel))?;
        }
        let known = bundle
            .registry
            .providers
            .get(parts[1])
            .is_some_and(|section| section.profiles.contains_key(parts[2]));
        if !known {
            bail!("bundle file '{}' does not belong to a listed profile", rel);
        }
    }
    Ok(())
}

/// Import profiles from a bundle previously produced by [`export_accounts`].
///
/// Existing profiles are skipped unless `overwrite` is true. With `dry_run`
/// the plan is computed and returned without writing anything.
pub fn import_accounts(
    dir: &Path,
    input: &Path,
    passphrase: Option<&str>,
    overwrite: bool,
    dry_run: bool,
) -> Result<ImportSummary> {
    let bytes = std::fs::read(input)
        .with_context(|| format!("could not read bundle {}", input.display()))?;
    let bundle = parse_bundle(&bytes, passphrase)?;
    validate_bundle(&bundle)?;

    let mut current = load_registry(dir)?;
    let mut summary = ImportSummary::default();
    let mut changed = false;

    // Decode every file before writing anything, so a corrupt bundle fails
    // without leaving a partially imported profile on disk.
    let mut decoded_files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for (rel, encoded) in &bundle.files {
        let content = BASE64
            .decode(encoded)
            .with_context(|| format!("invalid base64 for '{}'", rel))?;
        decoded_files.insert(rel.clone(), content);
    }

    for (provider, incoming_section) in &bundle.registry.providers {
        for (profile_id, incoming_profile) in &incoming_section.profiles {
            let exists = current
                .providers
                .get(provider)
                .is_some_and(|section| section.profiles.contains_key(profile_id));
            if exists && !overwrite {
                summary.profiles_skipped += 1;
                continue;
            }
            summary.profiles_imported += 1;
            changed = true;
            let prefix = format!("accounts/{provider}/{profile_id}/");
            let profile_files: Vec<(&String, &Vec<u8>)> = decoded_files
                .iter()
                .filter(|(rel, _)| rel.starts_with(&prefix))
                .collect();
            if !dry_run {
                for (rel, content) in &profile_files {
                    let target = dir.join(rel);
                    write_private_file(&target, content, true)?;
                }
            }
            summary.files_written += profile_files.len();
            let section: &mut ProviderAccounts =
                current.providers.entry(provider.clone()).or_default();
            if section.active.is_none() && incoming_section.active.as_deref() == Some(profile_id) {
                section.active = Some(profile_id.clone());
            }
            section
                .profiles
                .insert(profile_id.clone(), incoming_profile.clone());
        }
    }

    if changed && !dry_run {
        current.version = current.version.max(2);
        let json = serde_json::to_vec_pretty(&current)?;
        write_private_file(&registry_path(dir), &json, true)?;
    }

    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clawde_core::accounts::{AccountProfile, PROVIDER_ANTHROPIC};

    fn sample_registry() -> AccountRegistry {
        let mut registry = AccountRegistry {
            version: 2,
            ..Default::default()
        };
        let mut section = ProviderAccounts {
            active: Some("work".to_string()),
            profiles: BTreeMap::new(),
        };
        section.profiles.insert(
            "work".to_string(),
            AccountProfile {
                id: "work".to_string(),
                label: Some("Work".to_string()),
                email: Some("work@example.test".to_string()),
                added_at: Some("2026-12-01T00:00:00Z".to_string()),
                ..Default::default()
            },
        );
        registry
            .providers
            .insert(PROVIDER_ANTHROPIC.to_string(), section);
        registry
    }

    fn make_source(dir: &Path) -> AccountRegistry {
        let registry = sample_registry();
        write_private_file(
            &registry_path(dir),
            &serde_json::to_vec_pretty(&registry).unwrap(),
            true,
        )
        .unwrap();
        write_private_file(
            &dir.join("accounts/anthropic/work/oauth_tokens.json"),
            br#"{"access_token":"token-123"}"#,
            true,
        )
        .unwrap();
        registry
    }

    #[test]
    fn plain_export_and_import_round_trip() {
        let source = tempfile::tempdir().unwrap();
        let target = tempfile::tempdir().unwrap();
        let bundle_path = source.path().join("bundle.json");
        make_source(source.path());

        let export =
            export_accounts(source.path(), &bundle_path, None).expect("export must succeed");
        assert_eq!(export.profiles, 1);
        assert_eq!(export.files, 1);
        assert!(!export.encrypted);

        let summary = import_accounts(target.path(), &bundle_path, None, false, false)
            .expect("import must succeed");
        assert_eq!(summary.profiles_imported, 1);
        assert_eq!(summary.files_written, 1);

        let registry = load_registry(target.path()).unwrap();
        assert_eq!(registry.active(PROVIDER_ANTHROPIC), Some("work"));
        assert_eq!(
            registry
                .get(PROVIDER_ANTHROPIC, "work")
                .and_then(|profile| profile.label.as_deref()),
            Some("Work")
        );
        let token = std::fs::read_to_string(
            target
                .path()
                .join("accounts/anthropic/work/oauth_tokens.json"),
        )
        .unwrap();
        assert_eq!(token, r#"{"access_token":"token-123"}"#);
    }

    #[test]
    fn encrypted_export_hides_credentials_and_wrong_passphrase_fails() {
        let source = tempfile::tempdir().unwrap();
        let target = tempfile::tempdir().unwrap();
        let bundle_path = source.path().join("encrypted.json");
        make_source(source.path());

        let export = export_accounts(source.path(), &bundle_path, Some("correct horse"))
            .expect("encrypted export must succeed");
        assert!(export.encrypted);
        let raw = std::fs::read_to_string(&bundle_path).unwrap();
        assert!(!raw.contains("token-123"), "plaintext credential leaked");
        assert!(raw.contains(ENCRYPTED_FORMAT));

        assert!(import_accounts(target.path(), &bundle_path, Some("wrong"), false, false).is_err());
        assert!(
            import_accounts(target.path(), &bundle_path, None, false, false).is_err(),
            "encrypted bundle without a passphrase must fail"
        );

        let summary = import_accounts(
            target.path(),
            &bundle_path,
            Some("correct horse"),
            false,
            false,
        )
        .expect("right passphrase must decrypt");
        assert_eq!(summary.profiles_imported, 1);
        assert!(load_registry(target.path())
            .unwrap()
            .get(PROVIDER_ANTHROPIC, "work")
            .is_some());
    }

    #[test]
    fn import_skips_existing_profiles_unless_overwrite_and_dry_run_writes_nothing() {
        let source = tempfile::tempdir().unwrap();
        let target = tempfile::tempdir().unwrap();
        let bundle_path = source.path().join("bundle.json");
        make_source(source.path());
        export_accounts(source.path(), &bundle_path, None).unwrap();

        // Target already has the same profile with a different token.
        write_private_file(
            &registry_path(target.path()),
            &serde_json::to_vec_pretty(&sample_registry()).unwrap(),
            true,
        )
        .unwrap();
        write_private_file(
            &target
                .path()
                .join("accounts/anthropic/work/oauth_tokens.json"),
            br#"{"access_token":"existing-token"}"#,
            true,
        )
        .unwrap();

        let skipped = import_accounts(target.path(), &bundle_path, None, false, false).unwrap();
        assert_eq!(skipped.profiles_skipped, 1);
        assert_eq!(skipped.profiles_imported, 0);
        assert_eq!(
            std::fs::read_to_string(
                target
                    .path()
                    .join("accounts/anthropic/work/oauth_tokens.json")
            )
            .unwrap(),
            r#"{"access_token":"existing-token"}"#
        );

        let dry = import_accounts(target.path(), &bundle_path, None, true, true).unwrap();
        assert_eq!(dry.profiles_imported, 1);
        assert_eq!(dry.files_written, 1);
        assert_eq!(
            std::fs::read_to_string(
                target
                    .path()
                    .join("accounts/anthropic/work/oauth_tokens.json")
            )
            .unwrap(),
            r#"{"access_token":"existing-token"}"#,
            "dry run must not overwrite files"
        );

        let replaced = import_accounts(target.path(), &bundle_path, None, true, false).unwrap();
        assert_eq!(replaced.profiles_imported, 1);
        assert_eq!(
            std::fs::read_to_string(
                target
                    .path()
                    .join("accounts/anthropic/work/oauth_tokens.json")
            )
            .unwrap(),
            r#"{"access_token":"token-123"}"#
        );
    }

    #[test]
    fn import_rejects_path_traversal_and_unknown_formats() {
        let target = tempfile::tempdir().unwrap();
        let mut bundle = AccountsBundle {
            format: BUNDLE_FORMAT.to_string(),
            version: BUNDLE_VERSION,
            exported_at: "2026-12-16T00:00:00Z".to_string(),
            registry: sample_registry(),
            files: BTreeMap::new(),
        };
        bundle.files.insert(
            "accounts/anthropic/work/../../escape.json".to_string(),
            BASE64.encode(b"x"),
        );
        let path = target.path().join("bad.json");
        std::fs::write(&path, serde_json::to_vec(&bundle).unwrap()).unwrap();
        assert!(import_accounts(target.path(), &path, None, true, false).is_err());
        assert!(!target.path().parent().unwrap().join("escape.json").exists());

        bundle.files.clear();
        bundle.format = "something-else".to_string();
        std::fs::write(&path, serde_json::to_vec(&bundle).unwrap()).unwrap();
        assert!(import_accounts(target.path(), &path, None, true, false).is_err());
    }

    #[test]
    fn export_never_copies_admin_users_or_hidden_backups() {
        let source = tempfile::tempdir().unwrap();
        let mut registry = make_source(source.path());
        let mut admin = BTreeMap::new();
        admin.insert(
            "admin".to_string(),
            clawde_core::accounts::AdminUser {
                id: "admin".to_string(),
                username: "root".to_string(),
                password_hash: vec![1, 2, 3],
                created_at: "2026-12-01T00:00:00Z".to_string(),
                metadata: None,
            },
        );
        registry.admin_users = Some(admin);
        write_private_file(
            &registry_path(source.path()),
            &serde_json::to_vec_pretty(&registry).unwrap(),
            true,
        )
        .unwrap();
        write_private_file(
            &source
                .path()
                .join("accounts/anthropic/.backups/oauth_tokens.json"),
            b"stale",
            true,
        )
        .unwrap();
        let bundle_path = source.path().join("bundle.json");
        let export = export_accounts(source.path(), &bundle_path, None).unwrap();
        assert_eq!(export.files, 1, "hidden backup dir must be excluded");
        let raw = std::fs::read_to_string(&bundle_path).unwrap();
        assert!(!raw.contains("password_hash"), "admin users leaked");
        assert!(!raw.contains("stale"));
    }
}
