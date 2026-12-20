//! Multi-account credential management.
//!
//! Stores named profiles per provider (anthropic, codex) on disk so users can
//! switch between Pro/Max/work/personal accounts without re-logging-in.
//! Also supports an admin account model with regular user accounts.
//!
//! Design borrows from two prior arts:
//!
//!   * **codexmaxx** (kitze/codexmaxx) — named per-account snapshots stored on
//!     disk, identity derived from JWT payload (email / account_id), explicit
//!     "import current external login" flow.
//!   * **opencode** — single tagged-union JSON file, chmod 0600, symmetric
//!     `list / login / logout / switch` commands across providers.
//!
//! Layout:
//!
//! ```text
//! ~/.clawde/
//!   accounts.json                              # registry (this module)
//!   accounts/
//!     anthropic/<profile-id>/oauth_tokens.json
//!     codex/<profile-id>/codex_tokens.json
//!   oauth_tokens.json                          # legacy (auto-migrated)
//!   codex_tokens.json                          # legacy (auto-migrated)
//! ```
//!
//! The registry holds metadata (label, email, account-id, timestamps, active
//! pointer per provider). The per-account credential files keep their existing
//! schemas so the rest of the codebase doesn't change shape.
//!
//! Admin model:
//!   The registry includes a special "admin" provider that holds user accounts.
//!   User accounts are stored under `users.<id>` with fields: username, password_hash,
//!   created_at, and optional metadata. The admin can create, list, modify, and delete
//!   user accounts through CLI (/accounts) and TUI interfaces.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Identifier for a credential provider that supports multi-account.
pub const PROVIDER_ANTHROPIC: &str = "anthropic";
pub const PROVIDER_CODEX: &str = "codex";

/// Metadata recorded for a single stored profile.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AccountProfile {
    /// Slug used as the directory name and CLI identifier.
    pub id: String,
    /// Optional human-friendly label (e.g. "work", "personal").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Email extracted from the JWT id_token (when available).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// Provider-side account identifier (account_id / account_uuid).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    /// Organization UUID (Anthropic only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub organization_uuid: Option<String>,
    /// Plan / subscription tier (Pro, Max, …) when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subscription_tier: Option<String>,
    /// ISO-8601 timestamp when this profile was first added.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub added_at: Option<String>,
    /// ISO-8601 timestamp of the last `switch_to(...)` call.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_selected_at: Option<String>,
}

impl AccountProfile {
    /// Best-effort display name for menus: label > email > id.
    pub fn display_name(&self) -> String {
        self.label
            .clone()
            .or_else(|| self.email.clone())
            .unwrap_or_else(|| self.id.clone())
    }
}

/// A user account under the admin.
///
/// Passwords are never stored in cleartext: `password_hash` holds
/// `salt(16) || sha256(salt || password)(32)`. See [`hash_password`] and
/// [`verify_password`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AdminUser {
    /// Unique identifier for this user account.
    pub id: String,
    /// Display username (unique).
    pub username: String,
    /// Hashed password: 16-byte random salt followed by a 32-byte SHA-256
    /// digest of `salt || password`. Never cleartext.
    pub password_hash: Vec<u8>,
    /// ISO-8601 timestamp when the account was created.
    pub created_at: String,
    /// Optional metadata (role, permissions, etc.).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<BTreeMap<String, String>>,
}

/// Per-provider section of the registry.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProviderAccounts {
    /// Profile id of the currently-active account for this provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active: Option<String>,
    /// All stored profiles, keyed by id.
    #[serde(default)]
    pub profiles: BTreeMap<String, AccountProfile>,
}

/// On-disk shape of `~/.clawde/accounts.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AccountRegistry {
    /// Schema version (current: 2 — added admin/user support).
    #[serde(default = "default_version")]
    pub version: u32,
    /// One entry per credential provider.
    #[serde(default)]
    pub providers: BTreeMap<String, ProviderAccounts>,
    /// Admin users stored under the special "admin" provider.
    /// Structure: users.<id> = { username, password_hash, created_at, metadata }
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin_users: Option<BTreeMap<String, AdminUser>>,
}

fn default_version() -> u32 {
    1
}

impl AccountRegistry {
    /// Path to `~/.clawde/accounts.json`.
    pub fn path() -> PathBuf {
        clawde_dir().join("accounts.json")
    }

    /// Load the registry. Returns an empty registry if the file is missing or
    /// malformed.
    pub fn load() -> Self {
        let path = Self::path();
        if let Ok(data) = std::fs::read_to_string(&path) {
            if let Ok(reg) = serde_json::from_str::<AccountRegistry>(&data) {
                return reg;
            }
        }
        AccountRegistry::default()
    }

    /// Persist the registry to disk. Best-effort but propagates I/O errors.
    pub fn save(&self) -> anyhow::Result<()> {
        let path = Self::path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
            set_user_only_dir_perms(parent);
        }
        let json = serde_json::to_string_pretty(self)?;
        std::fs::write(&path, json)?;
        set_user_only_perms(&path);
        Ok(())
    }

    /// Get the active profile id for a provider.
    pub fn active(&self, provider: &str) -> Option<&str> {
        self.providers
            .get(provider)
            .and_then(|p| p.active.as_deref())
    }

    /// Get the active profile metadata, if any.
    pub fn active_profile(&self, provider: &str) -> Option<&AccountProfile> {
        let p = self.providers.get(provider)?;
        let id = p.active.as_ref()?;
        p.profiles.get(id)
    }

    /// List all profiles for a provider (sorted by id).
    pub fn list(&self, provider: &str) -> Vec<AccountProfile> {
        self.providers
            .get(provider)
            .map(|p| p.profiles.values().cloned().collect())
            .unwrap_or_default()
    }

    /// Lookup a profile by id within a provider.
    pub fn get(&self, provider: &str, id: &str) -> Option<&AccountProfile> {
        self.providers.get(provider)?.profiles.get(id)
    }

    /// Insert or update a profile, optionally setting it active.
    pub fn upsert(
        &mut self,
        provider: &str,
        mut profile: AccountProfile,
        make_active: bool,
    ) -> anyhow::Result<()> {
        if profile.added_at.is_none() {
            profile.added_at = Some(now_iso());
        }
        let section = self.providers.entry(provider.to_string()).or_default();
        section.profiles.insert(profile.id.clone(), profile.clone());
        if make_active {
            section.active = Some(profile.id.clone());
            if let Some(stored) = section.profiles.get_mut(&profile.id) {
                stored.last_selected_at = Some(now_iso());
            }
        }
        self.save()
    }

    /// Switch the active profile for a provider. Returns `Err` if the id does
    /// not exist.
    pub fn switch_to(&mut self, provider: &str, id: &str) -> anyhow::Result<()> {
        let section = self
            .providers
            .get_mut(provider)
            .ok_or_else(|| anyhow::anyhow!("No accounts stored for {provider}"))?;
        if !section.profiles.contains_key(id) {
            anyhow::bail!("Account '{}' not found for {}", id, provider);
        }
        section.active = Some(id.to_string());
        if let Some(p) = section.profiles.get_mut(id) {
            p.last_selected_at = Some(now_iso());
        }
        self.save()
    }

    /// Remove a profile (and its credential directory). If it was active,
    /// clears the active pointer.
    pub fn remove(&mut self, provider: &str, id: &str) -> anyhow::Result<()> {
        if let Some(section) = self.providers.get_mut(provider) {
            section.profiles.remove(id);
            if section.active.as_deref() == Some(id) {
                section.active = None;
            }
        }
        // Remove the per-account credential dir.
        let dir = account_dir(provider, id);
        if dir.exists() {
            let _ = std::fs::remove_dir_all(&dir);
        }
        self.save()
    }
}

// ---------------------------------------------------------------------------
// Admin user management
// ---------------------------------------------------------------------------

impl AccountRegistry {
    /// Path to `~/.clawde/admin_session` (or the `CLAWDE_HOME` override).
    pub fn admin_session_path() -> PathBuf {
        clawde_dir().join("admin_session")
    }

    /// True when an admin session is active. The gate is the
    /// `CLAWDE_ADMIN_TOKEN` environment variable being set and non-empty, or a
    /// non-empty `~/.clawde/admin_session` file. Every `/accounts` subcommand
    /// requires this before it may run.
    pub fn is_admin_authenticated() -> bool {
        if std::env::var("CLAWDE_ADMIN_TOKEN")
            .ok()
            .is_some_and(|token| !token.is_empty())
        {
            return true;
        }
        std::fs::read_to_string(Self::admin_session_path())
            .ok()
            .is_some_and(|content| !content.trim().is_empty())
    }

    /// List all admin users, sorted by username.
    pub fn list_admin_users(&self) -> Vec<AdminUser> {
        let mut users: Vec<AdminUser> = self
            .admin_users
            .as_ref()
            .map(|map| map.values().cloned().collect())
            .unwrap_or_default();
        users.sort_by(|a, b| a.username.cmp(&b.username));
        users
    }

    /// Look up a user by username.
    pub fn get_admin_user_by_username(&self, username: &str) -> Option<AdminUser> {
        self.admin_users
            .as_ref()
            .and_then(|map| map.values().find(|user| user.username == username))
            .cloned()
    }

    /// Create a new user account. The password is salted and hashed before
    /// storage; it is never written to disk in cleartext.
    pub fn create_admin_user(&mut self, username: &str, password: &str) -> anyhow::Result<()> {
        if username.is_empty() {
            anyhow::bail!("Username is required");
        }
        if password.is_empty() {
            anyhow::bail!("Password is required");
        }
        if self.get_admin_user_by_username(username).is_some() {
            anyhow::bail!("User '{}' already exists", username);
        }
        let user = AdminUser {
            id: uuid::Uuid::new_v4().to_string(),
            username: username.to_string(),
            password_hash: hash_password(password)?,
            created_at: now_iso(),
            metadata: None,
        };
        self.admin_users
            .get_or_insert_with(BTreeMap::new)
            .insert(user.id.clone(), user);
        self.save()
    }

    /// Delete a user account by username.
    pub fn delete_admin_user(&mut self, username: &str) -> anyhow::Result<()> {
        let users = self
            .admin_users
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("No user accounts stored"))?;
        let id = users
            .iter()
            .find(|(_, user)| user.username == username)
            .map(|(id, _)| id.clone())
            .ok_or_else(|| anyhow::anyhow!("User '{}' not found", username))?;
        users.remove(&id);
        if users.is_empty() {
            self.admin_users = None;
        }
        self.save()
    }

    /// Update a user's password by username. The new password is salted and
    /// hashed before storage.
    pub fn update_admin_user_password(
        &mut self,
        username: &str,
        new_password: &str,
    ) -> anyhow::Result<()> {
        if new_password.is_empty() {
            anyhow::bail!("New password is required");
        }
        let user_id = self
            .admin_users
            .as_ref()
            .and_then(|map| {
                map.values()
                    .find(|user| user.username == username)
                    .map(|user| user.id.clone())
            })
            .ok_or_else(|| anyhow::anyhow!("User '{}' not found", username))?;
        let user = self
            .admin_users
            .as_mut()
            .and_then(|map| map.get_mut(&user_id))
            .ok_or_else(|| anyhow::anyhow!("User '{}' not found", username))?;
        user.password_hash = hash_password(new_password)?;
        self.save()
    }
}

/// Hash a password into `salt(16) || sha256(salt || password)(32)`. The salt
/// is drawn from the OS RNG via `getrandom`.
fn hash_password(password: &str) -> anyhow::Result<Vec<u8>> {
    let mut salt = [0u8; 16];
    getrandom::getrandom(&mut salt)
        .map_err(|e| anyhow::anyhow!("failed to draw password salt: {e}"))?;
    let mut hasher = Sha256::new();
    hasher.update(salt);
    hasher.update(password.as_bytes());
    let digest = hasher.finalize().to_vec();
    let mut out = Vec::with_capacity(48);
    out.extend_from_slice(&salt);
    out.extend_from_slice(&digest);
    Ok(out)
}

/// Verify a cleartext password against a stored `hash_password` value.
pub fn verify_password(password: &str, stored: &[u8]) -> bool {
    if stored.len() != 48 {
        return false;
    }
    let (salt, digest) = stored.split_at(16);
    let mut hasher = Sha256::new();
    hasher.update(salt);
    hasher.update(password.as_bytes());
    hasher.finalize().as_slice() == digest
}

/// Slugify an arbitrary string into a safe profile id. Lowercases, replaces
/// non-`[a-z0-9_-]` with `-`, trims dashes/underscores from edges, falls back
/// to "account" if the result is empty.
pub fn slugify_profile_id(raw: &str) -> String {
    let lowered = raw.trim().to_lowercase();
    let mapped: String = lowered
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = mapped
        .trim_matches(|c: char| c == '-' || c == '_')
        .to_string();
    if trimmed.is_empty() {
        "account".to_string()
    } else {
        trimmed
    }
}

/// If the requested id already exists, suffix with -2, -3, … until free.
pub fn ensure_unique_profile_id(registry: &AccountRegistry, provider: &str, base: &str) -> String {
    let base = slugify_profile_id(base);
    if registry.get(provider, &base).is_none() {
        return base;
    }
    let mut n = 2usize;
    loop {
        let candidate = format!("{}-{}", base, n);
        if registry.get(provider, &candidate).is_none() {
            return candidate;
        }
        n += 1;
    }
}

/// The canonical clawde home directory.
pub fn clawde_dir() -> PathBuf {
    crate::config::Settings::config_dir()
}

/// `~/.clawde/accounts/<provider>/<id>/`.
pub fn account_dir(provider: &str, id: &str) -> PathBuf {
    clawde_dir().join("accounts").join(provider).join(id)
}

/// File where the per-account Anthropic OAuth tokens live.
pub fn anthropic_token_path(profile_id: &str) -> PathBuf {
    account_dir(PROVIDER_ANTHROPIC, profile_id).join("oauth_tokens.json")
}

/// File where the per-account Codex OAuth tokens live.
pub fn codex_token_path(profile_id: &str) -> PathBuf {
    account_dir(PROVIDER_CODEX, profile_id).join("codex_tokens.json")
}

/// Backup directory for the previous live token file (rotated on each switch).
#[allow(dead_code)]
pub fn backup_dir(provider: &str) -> PathBuf {
    clawde_dir()
        .join("accounts")
        .join(provider)
        .join(".backups")
}

fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339()
}

/// Tighten permissions on a credential/session file so only the owner can
/// read or write it (mode `0o600`). Best-effort and Unix-only; a no-op on
/// other platforms (Windows ACLs are out of scope). Shared across modules
/// that persist tokens, credentials, or session transcripts (issue #212).
#[allow(unused_variables)]
pub(crate) fn set_user_only_perms(path: &std::path::Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(path) {
            let mut perms = meta.permissions();
            perms.set_mode(0o600);
            let _ = std::fs::set_permissions(path, perms);
        }
    }
}

/// Tighten permissions on a directory that holds credentials/session data so
/// only the owner can traverse or list it (mode `0o700`). Best-effort and
/// Unix-only; a no-op on other platforms (issue #212).
#[allow(unused_variables)]
pub(crate) fn set_user_only_dir_perms(path: &std::path::Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(path) {
            let mut perms = meta.permissions();
            perms.set_mode(0o700);
            let _ = std::fs::set_permissions(path, perms);
        }
    }
}

// ---------------------------------------------------------------------------
// JWT identity extraction
// ---------------------------------------------------------------------------

/// Identity fields extracted from an OpenAI/Codex id_token or access_token.
#[derive(Debug, Clone, Default)]
pub struct JwtIdentity {
    pub email: Option<String>,
    pub account_id: Option<String>,
}

/// Decode the payload of a JWT (`header.payload.signature`) and pull out the
/// fields we care about for naming a profile. Tolerates malformed input by
/// returning an empty identity.
pub fn jwt_identity(token: &str) -> JwtIdentity {
    use base64::Engine;

    let mut out = JwtIdentity::default();
    let parts: Vec<&str> = token.splitn(3, '.').collect();
    let Some(payload_b64) = parts.get(1) else {
        return out;
    };

    // JWT payloads are base64url-encoded without padding.
    let mut padded = (*payload_b64).to_string();
    while padded.len() % 4 != 0 {
        padded.push('=');
    }
    let bytes = match base64::engine::general_purpose::URL_SAFE.decode(padded.as_bytes()) {
        Ok(b) => b,
        Err(_) => return out,
    };
    let json: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(_) => return out,
    };

    // Direct email claim wins; otherwise look at the OpenAI custom profile claim.
    if let Some(email) = json.get("email").and_then(|v| v.as_str()) {
        out.email = Some(email.to_string());
    } else if let Some(profile) = json
        .get("https://api.openai.com/profile")
        .and_then(|v| v.as_object())
    {
        if let Some(email) = profile.get("email").and_then(|v| v.as_str()) {
            out.email = Some(email.to_string());
        }
    }

    // OpenAI puts account_id under the custom auth claim.
    if let Some(auth) = json
        .get("https://api.openai.com/auth")
        .and_then(|v| v.as_object())
    {
        if let Some(id) = auth.get("account_id").and_then(|v| v.as_str()) {
            out.account_id = Some(id.to_string());
        }
    }

    out
}

/// Derive a short, human-friendly profile id from a JWT identity. Falls back
/// to "account" if nothing useful is in the token.
pub fn id_from_identity(identity: &JwtIdentity) -> String {
    if let Some(email) = &identity.email {
        // Use the local-part of the email (before @) as the slug source.
        let local = email.split('@').next().unwrap_or(email);
        return slugify_profile_id(local);
    }
    if let Some(account_id) = &identity.account_id {
        return slugify_profile_id(account_id);
    }
    "account".to_string()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugify_strips_punctuation_and_lowercases() {
        assert_eq!(slugify_profile_id("Work Account!"), "work-account");
        assert_eq!(slugify_profile_id("  --weird-- "), "weird");
        assert_eq!(slugify_profile_id(""), "account");
        assert_eq!(slugify_profile_id("dev@example.com"), "dev-example-com");
    }

    #[test]
    fn ensure_unique_appends_suffix() {
        let mut reg = AccountRegistry::default();
        let mut section = ProviderAccounts::default();
        section.profiles.insert(
            "work".to_string(),
            AccountProfile {
                id: "work".into(),
                ..Default::default()
            },
        );
        reg.providers.insert(PROVIDER_ANTHROPIC.into(), section);

        let next = ensure_unique_profile_id(&reg, PROVIDER_ANTHROPIC, "work");
        assert_eq!(next, "work-2");
        let fresh = ensure_unique_profile_id(&reg, PROVIDER_ANTHROPIC, "personal");
        assert_eq!(fresh, "personal");
    }

    #[test]
    fn jwt_identity_is_lenient_to_garbage() {
        let identity = jwt_identity("not.a.jwt");
        assert!(identity.email.is_none());
        assert!(identity.account_id.is_none());

        let empty = jwt_identity("");
        assert!(empty.email.is_none());
    }

    #[test]
    fn jwt_identity_pulls_email_and_account_id() {
        use base64::Engine;
        let payload = serde_json::json!({
            "email": "dev@example.com",
            "https://api.openai.com/auth": {
                "account_id": "acc_abc123"
            }
        });
        let payload_b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(serde_json::to_string(&payload).unwrap());
        let token = format!("header.{}.signature", payload_b64);
        let identity = jwt_identity(&token);
        assert_eq!(identity.email.as_deref(), Some("dev@example.com"));
        assert_eq!(identity.account_id.as_deref(), Some("acc_abc123"));

        assert_eq!(id_from_identity(&identity), "dev");
    }

    #[test]
    fn account_paths_are_under_clawde_dir() {
        let p = anthropic_token_path("work");
        assert!(p.ends_with("accounts/anthropic/work/oauth_tokens.json"));
        let c = codex_token_path("personal");
        assert!(c.ends_with("accounts/codex/personal/codex_tokens.json"));
    }

    #[test]
    fn account_profile_display_falls_back_through_label_email_id() {
        let mut p = AccountProfile {
            id: "dev".into(),
            ..Default::default()
        };
        assert_eq!(p.display_name(), "dev");
        p.email = Some("dev@example.com".into());
        assert_eq!(p.display_name(), "dev@example.com");
        p.label = Some("Personal".into());
        assert_eq!(p.display_name(), "Personal");
    }

    // -----------------------------------------------------------------------
    // Issue #212: credential/session files must be owner-only (0o600) and
    // their parent dirs owner-only (0o700). Unix-only; a no-op elsewhere.
    // -----------------------------------------------------------------------

    /// The shared helper actually tightens a permissive file down to 0o600.
    #[cfg(unix)]
    #[test]
    fn set_user_only_perms_forces_file_to_0600() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("oauth_tokens.json");
        std::fs::write(&path, "{\"access_token\":\"secret\"}").unwrap();
        // Start deliberately world/group readable to prove we lock it down.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

        set_user_only_perms(&path);

        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "token file must be owner-only");
    }

    /// The dir helper tightens a permissive directory down to 0o700.
    #[cfg(unix)]
    #[test]
    fn set_user_only_dir_perms_forces_dir_to_0700() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("accounts");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();

        set_user_only_dir_perms(&dir);

        let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "account dir must be owner-only");
    }

    /// End-to-end: the real codex token save path produces a 0o600 file under
    /// a 0o700 account dir. Redirects `dirs::home_dir()` via a temp `HOME`,
    /// serialized against any other HOME-mutating test in this binary.
    #[cfg(unix)]
    #[test]
    fn real_codex_save_path_writes_0600_token_file() {
        use std::os::unix::fs::PermissionsExt;
        let _lock = crate::paths::ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        let tmp = tempfile::tempdir().unwrap();
        let prev_home = std::env::var_os("HOME");
        std::env::set_var("HOME", tmp.path());

        let tokens = crate::oauth_config::CodexTokens {
            access_token: "access-secret".into(),
            refresh_token: Some("refresh-secret".into()),
            account_id: Some("acc_1".into()),
            expires_at: Some(0),
        };
        let save_res = crate::oauth_config::save_codex_tokens_for_profile(&tokens, "work");

        let path = codex_token_path("work");
        let file_mode = std::fs::metadata(&path).map(|m| m.permissions().mode() & 0o777);
        let dir_mode =
            std::fs::metadata(path.parent().unwrap()).map(|m| m.permissions().mode() & 0o777);

        // Restore HOME before asserting so a failure can't leak the override
        // into the rest of the test binary.
        match prev_home {
            Some(v) => std::env::set_var("HOME", v),
            None => std::env::remove_var("HOME"),
        }

        save_res.unwrap();
        assert_eq!(
            file_mode.unwrap(),
            0o600,
            "codex token file must be owner-only"
        );
        assert_eq!(
            dir_mode.unwrap(),
            0o700,
            "codex account dir must be owner-only"
        );
    }

    // -----------------------------------------------------------------------
    // Admin user accounts: create / list / get / delete / password update.
    // All redirect CLAWDE_HOME to a temp dir, so no real user state is touched.
    // -----------------------------------------------------------------------

    /// Redirect CLAWDE_HOME to a temp dir for the duration of `f`, holding the
    /// crate-wide env lock so sibling env-mutating tests cannot race us.
    fn with_scratch_home<F>(f: F)
    where
        F: FnOnce(),
    {
        let _lock = crate::paths::ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("CLAWDE_HOME", dir.path());
        f();
        std::env::remove_var("CLAWDE_HOME");
        drop(dir);
    }

    #[test]
    fn admin_create_and_list_user() {
        with_scratch_home(|| {
            let mut reg = AccountRegistry::default();
            reg.create_admin_user("alice", "secret123").unwrap();
            let users = reg.list_admin_users();
            assert_eq!(users.len(), 1);
            assert_eq!(users[0].username, "alice");
            assert!(!users[0].password_hash.is_empty());
        });
    }

    #[test]
    fn admin_create_duplicate_user_is_rejected() {
        with_scratch_home(|| {
            let mut reg = AccountRegistry::default();
            reg.create_admin_user("alice", "secret123").unwrap();
            let err = reg.create_admin_user("alice", "other").unwrap_err();
            assert!(err.to_string().contains("already exists"));
        });
    }

    #[test]
    fn admin_get_user_by_username() {
        with_scratch_home(|| {
            let mut reg = AccountRegistry::default();
            reg.create_admin_user("alice", "secret123").unwrap();
            let user = reg.get_admin_user_by_username("alice").unwrap();
            assert_eq!(user.username, "alice");
            assert!(reg.get_admin_user_by_username("nope").is_none());
        });
    }

    #[test]
    fn admin_delete_user() {
        with_scratch_home(|| {
            let mut reg = AccountRegistry::default();
            reg.create_admin_user("alice", "secret123").unwrap();
            reg.create_admin_user("bob", "secret123").unwrap();
            reg.delete_admin_user("alice").unwrap();
            let users = reg.list_admin_users();
            assert_eq!(users.len(), 1);
            assert_eq!(users[0].username, "bob");
            assert!(reg.delete_admin_user("missing").is_err());
        });
    }

    #[test]
    fn admin_update_password_changes_hash() {
        with_scratch_home(|| {
            let mut reg = AccountRegistry::default();
            reg.create_admin_user("alice", "oldpass").unwrap();
            let before = reg
                .get_admin_user_by_username("alice")
                .unwrap()
                .password_hash
                .clone();
            assert!(verify_password("oldpass", &before));
            assert!(!verify_password("newpass", &before));

            reg.update_admin_user_password("alice", "newpass").unwrap();
            let after = reg
                .get_admin_user_by_username("alice")
                .unwrap()
                .password_hash
                .clone();
            assert_ne!(before, after);
            assert!(verify_password("newpass", &after));
            assert!(!verify_password("oldpass", &after));

            assert!(reg.update_admin_user_password("missing", "x").is_err());
        });
    }

    #[test]
    fn admin_password_hash_is_not_cleartext() {
        let hash = hash_password("hunter2").expect("hash");
        assert_eq!(hash.len(), 48);
        // Two hashes of the same password differ (random salt).
        assert_ne!(
            hash_password("hunter2").expect("hash"),
            hash_password("hunter2").expect("hash")
        );
        assert!(verify_password("hunter2", &hash));
        assert!(!verify_password("wrong", &hash));
        assert!(!verify_password("hunter2", &[0u8; 31]));
    }

    #[test]
    fn admin_auth_reflects_env_token() {
        let _lock = crate::paths::ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        assert!(!AccountRegistry::is_admin_authenticated());
        std::env::set_var("CLAWDE_ADMIN_TOKEN", "s3cr3t");
        assert!(AccountRegistry::is_admin_authenticated());
        std::env::remove_var("CLAWDE_ADMIN_TOKEN");
        assert!(!AccountRegistry::is_admin_authenticated());
    }
}
