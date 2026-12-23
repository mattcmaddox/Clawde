// vault.rs — Plaintext local credential vault, encrypted publish copy, and
// remote vault pull.
//
// `auth.json` and `vault.json` are peer copies of one credential set:
//
//   - `~/.clawde/auth.json` (override `CLAWDE_HOME`) and
//     `~/.clawde/vault.json` (override `CLAWDE_VAULT_PATH`) are plaintext,
//     mode 0600, and load together automatically.
//   - `/var/www/clawde/vault.json` (override `CLAWDE_VAULT_PUBLISH_PATH`) is
//     the mode-0644 published copy used for HTTPS pulls. `clawde vault init
//     --encrypt` writes it as an encrypted envelope (Argon2id +
//     XChaCha20-Poly1305); a plaintext publish copy is also supported.
//   - A remote vault fetched by `/password` is also a source for the same set.
//     It may be a plaintext payload or an encrypted envelope; encrypted local
//     vaults are paused.
//
// Merging is commutative and additive: every key pool is the sorted union of
// all sources, with duplicates removed and no source owning entries. Every
// existing store file is rewritten with that complete set on saves and after a
// `/password` pull. `vault.json` carries an optional `origin` record that says
// where a copy came from (local path or remote URL); it is metadata, not
// ownership. `auth.json` omits it.
//
// Unlocking a remote vault is process-global: one unlocked vault per process,
// cleared by [`lock`] and on process exit.

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use zeroize::Zeroizing;

use crate::auth_store::StoredCredential;

/// Current envelope format version.
pub const VAULT_VERSION: u32 = 1;
/// Default Argon2id memory cost (64 MiB).
pub const DEFAULT_M_COST_KIB: u32 = 65_536;
/// Default Argon2id time cost.
pub const DEFAULT_T_COST: u32 = 3;
/// Default Argon2id parallelism.
pub const DEFAULT_P_COST: u32 = 1;
/// Minimum accepted password length for creating or changing a vault.
pub const MIN_PASSWORD_LEN: usize = 7;

const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 24;
const KEY_LEN: usize = 32;
const KDF_NAME: &str = "argon2id";
const CIPHER_NAME: &str = "xchacha20poly1305";
const MAX_ENVELOPE_BYTES: usize = 8 * 1024 * 1024;
const FETCH_TIMEOUT_SECS: u64 = 15;

/// Sanity bounds on KDF parameters read from disk. A crafted envelope must not
/// be able to demand unbounded memory or CPU.
const MIN_M_COST_KIB: u32 = 8 * 1024;
const MAX_M_COST_KIB: u32 = 1024 * 1024;
const MAX_T_COST: u32 = 16;
const MAX_P_COST: u32 = 8;

/// Errors from vault creation, unlock and persistence.
#[derive(Debug, thiserror::Error)]
pub enum VaultError {
    #[error("vault error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid vault file: {0}")]
    InvalidFormat(String),
    #[error("unsupported vault format: {0}")]
    Unsupported(String),
    #[error("password is incorrect or the vault is corrupt")]
    Auth,
    #[error("password must be at least {MIN_PASSWORD_LEN} characters")]
    PasswordTooWeak,
    #[error("vault is locked")]
    Locked,
    #[error("a vault fetched from a URL is read-only")]
    ReadOnlyRemote,
    #[error("the vault file changed on disk; unlock it again before saving")]
    Stale,
    #[error("vault URL must use https://")]
    InsecureUrl,
    #[error("vault URL is missing a host")]
    InvalidUrl,
    #[error("failed to fetch vault from {url}: {reason}")]
    Fetch { url: String, reason: String },
    #[error("vault payload is invalid: {0}")]
    Payload(String),
}

/// Where a local `vault.json` copy came from. Informational only: the
/// credential content is always the shared merged set, regardless of origin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum VaultOrigin {
    Local { path: String },
    Remote { url: String },
}

impl VaultOrigin {
    pub fn local(path: &Path) -> Self {
        Self::Local {
            path: path.display().to_string(),
        }
    }

    pub fn remote(url: &str) -> Self {
        Self::Remote {
            url: Vault::strip_url_password(url),
        }
    }
}

/// Deserialize `origin` as informational metadata: an unknown origin kind or
/// malformed origin object is ignored instead of rejecting the whole payload
/// (and with it every credential in the file).
fn deserialize_origin_lenient<'de, D>(deserializer: D) -> Result<Option<VaultOrigin>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OriginField {
        Known(VaultOrigin),
        Ignored(serde::de::IgnoredAny),
    }
    Ok(match Option::<OriginField>::deserialize(deserializer)? {
        Some(OriginField::Known(origin)) => Some(origin),
        _ => None,
    })
}

/// The decrypted payload: the same credentials and keys shape as `auth.json`,
/// plus optional origin metadata used only by `vault.json` copies.
#[derive(Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultPayload {
    #[serde(default)]
    pub credentials: HashMap<String, StoredCredential>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub keys: HashMap<String, Vec<String>>,
    #[serde(
        default,
        deserialize_with = "deserialize_origin_lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub origin: Option<VaultOrigin>,
}

impl std::fmt::Debug for VaultPayload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VaultPayload")
            .field(
                "credentials",
                &format!("<redacted: {} entry(ies)>", self.credentials.len()),
            )
            .field("keys", &format!("<redacted: {} pool(s)>", self.keys.len()))
            .field("origin", &self.origin)
            .finish()
    }
}

impl VaultPayload {
    pub fn is_empty(&self) -> bool {
        self.credentials.is_empty() && self.keys.is_empty()
    }
}

fn zeroize_payload(payload: &mut VaultPayload) {
    for credential in payload.credentials.values_mut() {
        match credential {
            StoredCredential::ApiKey { key } => zeroize::Zeroize::zeroize(key),
            StoredCredential::OAuthToken {
                access,
                refresh,
                expires,
            } => {
                zeroize::Zeroize::zeroize(access);
                zeroize::Zeroize::zeroize(refresh);
                *expires = 0;
            }
        }
    }
    payload.credentials.clear();
    for keys in payload.keys.values_mut() {
        for key in keys {
            zeroize::Zeroize::zeroize(key);
        }
    }
    payload.keys.clear();
}

impl Drop for VaultPayload {
    fn drop(&mut self) {
        zeroize_payload(self);
    }
}

/// Argon2id parameters plus the salt, base64-encoded in the envelope.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultKdfParams {
    pub m_cost_kib: u32,
    pub t_cost: u32,
    pub p_cost: u32,
    pub salt: String,
}

/// On-disk / fetched vault envelope.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultEnvelope {
    pub version: u32,
    pub kdf: String,
    pub kdf_params: VaultKdfParams,
    pub cipher: String,
    pub nonce: String,
    pub ciphertext: String,
    #[serde(default)]
    pub created_at_unix: u64,
    #[serde(default)]
    pub updated_at_unix: u64,
}

/// Where the unlocked vault came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VaultSource {
    Local(PathBuf),
    Remote(String),
}

impl std::fmt::Display for VaultSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VaultSource::Local(path) => write!(f, "local {}", path.display()),
            VaultSource::Remote(url) => write!(f, "remote {url} (read-only)"),
        }
    }
}

/// An unlocked vault: payload plus the derived key kept in memory so the
/// payload can be re-encrypted on save without retaining the password.
pub struct Vault {
    envelope: VaultEnvelope,
    payload: VaultPayload,
    key: Zeroizing<[u8; KEY_LEN]>,
}

impl std::fmt::Debug for Vault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Vault")
            .field("version", &self.envelope.version)
            .field(
                "payload",
                &format!(
                    "<redacted: {} credential(s), {} key pool(s)>",
                    self.payload.credentials.len(),
                    self.payload.keys.len()
                ),
            )
            .field("key", &"<redacted>")
            .finish()
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn random_bytes<const N: usize>() -> Result<[u8; N], VaultError> {
    let mut buf = [0u8; N];
    getrandom::getrandom(&mut buf).map_err(|e| VaultError::Io(std::io::Error::other(e)))?;
    Ok(buf)
}

fn derive_key(
    password: &str,
    salt: &[u8],
    params: &VaultKdfParams,
) -> Result<Zeroizing<[u8; KEY_LEN]>, VaultError> {
    if !(MIN_M_COST_KIB..=MAX_M_COST_KIB).contains(&params.m_cost_kib)
        || params.t_cost == 0
        || params.t_cost > MAX_T_COST
        || params.p_cost == 0
        || params.p_cost > MAX_P_COST
    {
        return Err(VaultError::InvalidFormat(format!(
            "KDF parameters out of range (m_cost_kib={}, t_cost={}, p_cost={})",
            params.m_cost_kib, params.t_cost, params.p_cost
        )));
    }
    let argon_params = argon2::Params::new(
        params.m_cost_kib,
        params.t_cost,
        params.p_cost,
        Some(KEY_LEN),
    )
    .map_err(|e| VaultError::InvalidFormat(format!("invalid Argon2 parameters: {e}")))?;
    let argon = argon2::Argon2::new(
        argon2::Algorithm::Argon2id,
        argon2::Version::V0x13,
        argon_params,
    );
    let mut key = Zeroizing::new([0u8; KEY_LEN]);
    // Copy the password into a zeroizing buffer so the intermediate is wiped.
    let password_bytes = Zeroizing::new(password.as_bytes().to_vec());
    argon
        .hash_password_into(password_bytes.as_slice(), salt, key.as_mut_slice())
        .map_err(|e| VaultError::InvalidFormat(format!("key derivation failed: {e}")))?;
    Ok(key)
}

/// Canonical associated data binding the envelope header to the ciphertext.
fn associated_data(envelope: &VaultEnvelope) -> Vec<u8> {
    format!(
        "clawde-vault|v={}|kdf={}|m={}|t={}|p={}|salt={}|cipher={}|nonce={}",
        envelope.version,
        envelope.kdf,
        envelope.kdf_params.m_cost_kib,
        envelope.kdf_params.t_cost,
        envelope.kdf_params.p_cost,
        envelope.kdf_params.salt,
        envelope.cipher,
        envelope.nonce
    )
    .into_bytes()
}

fn encrypt_envelope(
    key: &[u8; KEY_LEN],
    payload: &VaultPayload,
    kdf: VaultKdfParams,
    created_at_unix: u64,
) -> Result<VaultEnvelope, VaultError> {
    let plaintext = Zeroizing::new(
        serde_json::to_vec(payload)
            .map_err(|e| VaultError::Payload(format!("failed to serialize payload: {e}")))?,
    );
    let nonce: [u8; NONCE_LEN] = random_bytes()?;
    let mut envelope = VaultEnvelope {
        version: VAULT_VERSION,
        kdf: KDF_NAME.to_string(),
        kdf_params: kdf,
        cipher: CIPHER_NAME.to_string(),
        nonce: B64.encode(nonce),
        ciphertext: String::new(),
        created_at_unix,
        updated_at_unix: unix_now(),
    };
    let aad = associated_data(&envelope);
    let cipher = {
        use chacha20poly1305::KeyInit as _;
        chacha20poly1305::XChaCha20Poly1305::new(chacha20poly1305::Key::from_slice(key))
    };
    let ciphertext = {
        use chacha20poly1305::aead::Aead as _;
        cipher
            .encrypt(
                chacha20poly1305::XNonce::from_slice(&nonce),
                chacha20poly1305::aead::Payload {
                    msg: plaintext.as_slice(),
                    aad: &aad,
                },
            )
            .map_err(|_| VaultError::Auth)?
    };
    envelope.ciphertext = B64.encode(ciphertext);
    Ok(envelope)
}

impl Vault {
    /// Create a new vault encrypted under `password`.
    pub fn create(password: &str, payload: VaultPayload) -> Result<Self, VaultError> {
        if password.chars().count() < MIN_PASSWORD_LEN {
            return Err(VaultError::PasswordTooWeak);
        }
        let salt = random_bytes::<SALT_LEN>()?;
        let kdf = VaultKdfParams {
            m_cost_kib: DEFAULT_M_COST_KIB,
            t_cost: DEFAULT_T_COST,
            p_cost: DEFAULT_P_COST,
            salt: B64.encode(salt),
        };
        let key = derive_key(password, &salt, &kdf)?;
        let now = unix_now();
        let envelope = encrypt_envelope(&key, &payload, kdf, now)?;
        Ok(Self {
            envelope,
            payload,
            key,
        })
    }

    /// Unlock an envelope with `password`.
    pub fn unlock(envelope: &VaultEnvelope, password: &str) -> Result<Self, VaultError> {
        if envelope.version != VAULT_VERSION {
            return Err(VaultError::Unsupported(format!(
                "vault version {} (expected {VAULT_VERSION})",
                envelope.version
            )));
        }
        if envelope.kdf != KDF_NAME {
            return Err(VaultError::Unsupported(format!(
                "KDF '{}' (expected '{KDF_NAME}')",
                envelope.kdf
            )));
        }
        if envelope.cipher != CIPHER_NAME {
            return Err(VaultError::Unsupported(format!(
                "cipher '{}' (expected '{CIPHER_NAME}')",
                envelope.cipher
            )));
        }
        let salt = B64
            .decode(&envelope.kdf_params.salt)
            .map_err(|e| VaultError::InvalidFormat(format!("bad salt encoding: {e}")))?;
        if salt.len() != SALT_LEN {
            return Err(VaultError::InvalidFormat(format!(
                "salt is {} bytes (expected {SALT_LEN})",
                salt.len()
            )));
        }
        let nonce = B64
            .decode(&envelope.nonce)
            .map_err(|e| VaultError::InvalidFormat(format!("bad nonce encoding: {e}")))?;
        if nonce.len() != NONCE_LEN {
            return Err(VaultError::InvalidFormat(format!(
                "nonce is {} bytes (expected {NONCE_LEN})",
                nonce.len()
            )));
        }
        let ciphertext = B64
            .decode(&envelope.ciphertext)
            .map_err(|e| VaultError::InvalidFormat(format!("bad ciphertext encoding: {e}")))?;
        let key = derive_key(password, &salt, &envelope.kdf_params)?;
        let aad = associated_data(envelope);
        let cipher = {
            use chacha20poly1305::KeyInit as _;
            chacha20poly1305::XChaCha20Poly1305::new(chacha20poly1305::Key::from_slice(
                key.as_slice(),
            ))
        };
        let plaintext = {
            use chacha20poly1305::aead::Aead as _;
            cipher
                .decrypt(
                    chacha20poly1305::XNonce::from_slice(&nonce),
                    chacha20poly1305::aead::Payload {
                        msg: &ciphertext,
                        aad: &aad,
                    },
                )
                .map_err(|_| VaultError::Auth)?
        };
        let plaintext = Zeroizing::new(plaintext);
        let payload: VaultPayload = serde_json::from_slice(&plaintext)
            .map_err(|e| VaultError::Payload(format!("failed to parse decrypted payload: {e}")))?;
        Ok(Self {
            envelope: envelope.clone(),
            payload,
            key,
        })
    }

    /// Parse a vault envelope from raw JSON bytes.
    pub fn parse_envelope(bytes: &[u8]) -> Result<VaultEnvelope, VaultError> {
        if bytes.len() > MAX_ENVELOPE_BYTES {
            return Err(VaultError::InvalidFormat(format!(
                "vault file is {} bytes (limit {MAX_ENVELOPE_BYTES})",
                bytes.len()
            )));
        }
        serde_json::from_slice(bytes)
            .map_err(|e| VaultError::InvalidFormat(format!("not valid vault JSON: {e}")))
    }

    /// Derive a default HTTP basic-auth username from a vault URL's host: the
    /// first label of the host name (e.g. `cathead` from `cathead.duckdns.org`).
    fn basic_auth_username(url: &str) -> String {
        url::Url::parse(url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_string))
            .and_then(|host| host.split('.').next().map(str::to_string))
            .filter(|s| !s.is_empty())
            .unwrap_or_default()
    }

    /// Remove a password embedded in a URL's userinfo before that URL is
    /// displayed or remembered in settings. The username is kept so basic
    /// auth can reuse it with the password typed in the dialog.
    pub fn strip_url_password(url: &str) -> String {
        let trimmed = url.trim();
        let Ok(mut parsed) = url::Url::parse(trimmed) else {
            return trimmed.to_string();
        };
        if parsed.password().is_none() {
            return trimmed.to_string();
        }
        let username = parsed.username().to_string();
        let _ = parsed.set_password(None);
        if username.is_empty() {
            let _ = parsed.set_username("");
        }
        parsed.to_string()
    }

    /// Split optional HTTP basic-auth credentials out of a vault URL.
    ///
    /// Credentials may be embedded in the URL as `https://user:pass@host/...` or
    /// supplied through `CLAWDE_VAULT_BASIC_AUTH` (`user` or `user:pass`). The
    /// returned URL has no userinfo so credentials never leak into logs or
    /// redirects.
    pub fn split_basic_auth(url: &str) -> (String, Option<(String, String)>) {
        let mut auth = None;
        let request_url = match url::Url::parse(url) {
            Ok(mut parsed) => {
                let user = parsed.username().to_string();
                let pass = parsed.password().map(str::to_string);
                if !user.is_empty() || pass.is_some() {
                    auth = Some((user, pass.unwrap_or_default()));
                    let _ = parsed.set_username("");
                    let _ = parsed.set_password(None);
                }
                parsed.to_string()
            }
            Err(_) => url.to_string(),
        };
        if auth.is_none() {
            if let Some(env) = std::env::var("CLAWDE_VAULT_BASIC_AUTH")
                .ok()
                .filter(|v| !v.trim().is_empty())
            {
                let env = env.trim();
                let (user, pass) = match env.split_once(':') {
                    Some((u, p)) => (u.to_string(), p.to_string()),
                    None => (env.to_string(), String::new()),
                };
                auth = Some((user, pass));
            }
        }
        (request_url, auth)
    }

    /// Fetch the raw bytes of a remote vault file over HTTPS. Only `https://`
    /// URLs are accepted. Basic-auth credentials come from the URL userinfo,
    /// `CLAWDE_VAULT_BASIC_AUTH`, or (as a fallback) the supplied password
    /// with a username derived from the host name.
    ///
    /// The blocking HTTP work runs on a dedicated thread so this is safe to
    /// call from both synchronous code and an async runtime.
    pub fn fetch_bytes(url: &str, password: &str) -> Result<Vec<u8>, VaultError> {
        let url_owned = url.to_string();
        let password_owned = password.to_string();
        let url_for_err = url_owned.clone();
        std::thread::spawn(move || Self::fetch_bytes_blocking(&url_owned, &password_owned))
            .join()
            .map_err(|_| VaultError::Fetch {
                url: url_for_err,
                reason: "vault fetch thread panicked".to_string(),
            })?
    }

    fn fetch_bytes_blocking(url: &str, password: &str) -> Result<Vec<u8>, VaultError> {
        let trimmed = url.trim();
        if !trimmed.to_ascii_lowercase().starts_with("https://") {
            return Err(VaultError::InsecureUrl);
        }
        // Pull optional HTTP basic-auth credentials out of the URL's userinfo
        // (or CLAWDE_VAULT_BASIC_AUTH) so they are sent as an Authorization
        // header instead of lingering in the request URL.
        let (request_url, mut basic_auth) = Self::split_basic_auth(trimmed);
        // Fill in a missing basic-auth password from the supplied password.
        if let Some((_, pass)) = &mut basic_auth {
            if pass.is_empty() {
                *pass = password.to_string();
            }
        } else if !password.is_empty() {
            let username = Self::basic_auth_username(&request_url);
            basic_auth = Some((username, password.to_string()));
        }
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(FETCH_TIMEOUT_SECS))
            .https_only(true)
            .redirect(reqwest::redirect::Policy::limited(3))
            .build()
            .map_err(|e| VaultError::Fetch {
                url: request_url.clone(),
                reason: e.to_string(),
            })?;
        let mut request = client.get(&request_url);
        if let Some((user, pass)) = &basic_auth {
            if !user.is_empty() || !pass.is_empty() {
                request = request.basic_auth(user, Some(pass));
            }
        }
        let response = request.send().map_err(|e| VaultError::Fetch {
            url: request_url.clone(),
            reason: e.to_string(),
        })?;
        let mut response = response.error_for_status().map_err(|e| VaultError::Fetch {
            url: request_url.clone(),
            reason: e.to_string(),
        })?;
        if let Some(len) = response.content_length() {
            if len > MAX_ENVELOPE_BYTES as u64 {
                return Err(VaultError::InvalidFormat(format!(
                    "remote vault is {len} bytes (limit {MAX_ENVELOPE_BYTES})"
                )));
            }
        }
        // Stream with a hard cap so a server that omits Content-Length cannot
        // make the client buffer an unbounded body.
        let mut bytes = Vec::new();
        response
            .by_ref()
            .take((MAX_ENVELOPE_BYTES as u64) + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| VaultError::Fetch {
                url: request_url.clone(),
                reason: e.to_string(),
            })?;
        if bytes.len() > MAX_ENVELOPE_BYTES {
            return Err(VaultError::InvalidFormat(format!(
                "remote vault exceeds the {MAX_ENVELOPE_BYTES}-byte limit"
            )));
        }
        Ok(bytes)
    }

    /// Build an in-memory vault from a plaintext payload. Such a vault is
    /// read-only: it is never written back to disk.
    pub fn from_plaintext(payload: VaultPayload) -> Result<Self, VaultError> {
        let key = random_bytes::<KEY_LEN>().map(Zeroizing::new)?;
        let envelope = VaultEnvelope {
            version: VAULT_VERSION,
            kdf: KDF_NAME.to_string(),
            kdf_params: VaultKdfParams {
                m_cost_kib: DEFAULT_M_COST_KIB,
                t_cost: DEFAULT_T_COST,
                p_cost: DEFAULT_P_COST,
                salt: B64.encode(random_bytes::<SALT_LEN>()?),
            },
            cipher: CIPHER_NAME.to_string(),
            nonce: B64.encode(random_bytes::<NONCE_LEN>()?),
            ciphertext: String::new(),
            created_at_unix: unix_now(),
            updated_at_unix: unix_now(),
        };
        Ok(Self {
            envelope,
            payload,
            key,
        })
    }

    pub fn payload(&self) -> &VaultPayload {
        &self.payload
    }

    /// Re-encrypt the current payload with a fresh nonce (same key).
    pub fn to_envelope(&self) -> Result<VaultEnvelope, VaultError> {
        encrypt_envelope(
            &self.key,
            &self.payload,
            self.envelope.kdf_params.clone(),
            self.envelope.created_at_unix,
        )
    }
}

/// Write `json` bytes to `path` atomically with mode `mode` (0600 for local
/// credential files, 0644 for the published web copy). The atomic rename
/// needs no lock file, so a stale `.lock` file can never block a save.
fn write_vault_file_atomic(path: &Path, json: &[u8], mode: u32) -> Result<(), VaultError> {
    let Some(parent) = path.parent() else {
        return Err(VaultError::InvalidFormat(format!(
            "vault path {} has no parent directory",
            path.display()
        )));
    };
    std::fs::create_dir_all(parent)?;

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = path.with_file_name(format!(
        ".{}.clawde-vault-tmp-{}-{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("vault.json"),
        std::process::id(),
        nonce
    ));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(mode);
    }
    let write_result = (|| -> std::io::Result<()> {
        use std::io::Write as _;
        let mut file = options.open(&tmp)?;
        file.write_all(json)?;
        file.sync_all()
    })();
    if let Err(error) = write_result {
        let _ = std::fs::remove_file(&tmp);
        return Err(VaultError::Io(error));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(error) = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode)) {
            let _ = std::fs::remove_file(&tmp);
            return Err(VaultError::Io(error));
        }
    }
    #[cfg(not(unix))]
    let _ = mode;
    if let Err(error) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(VaultError::Io(error));
    }
    Ok(())
}

/// Serialize and atomically write a plaintext `auth.json`-shaped payload to
/// `path` with mode 0600. Used for the local `vault.json` copy that Clawde
/// loads automatically alongside `auth.json`.
pub fn save_payload_plaintext(payload: &VaultPayload, path: &Path) -> Result<(), VaultError> {
    let json = serde_json::to_vec_pretty(payload)
        .map_err(|e| VaultError::Payload(format!("failed to serialize vault payload: {e}")))?;
    write_vault_file_atomic(path, &json, 0o600)
}

/// Serialize and atomically write the published plaintext vault copy with
/// mode 0644 so a web server can serve it. Used for
/// `/var/www/clawde/vault.json`.
pub fn save_published_plaintext(payload: &VaultPayload, path: &Path) -> Result<(), VaultError> {
    let json = serde_json::to_vec_pretty(payload)
        .map_err(|e| VaultError::Payload(format!("failed to serialize vault payload: {e}")))?;
    write_vault_file_atomic(path, &json, 0o644)
}

/// Encrypt `payload` under `password` and atomically write the envelope with
/// mode 0644 so a web server can serve it. Used for an encrypted
/// `/var/www/clawde/vault.json`; local `auth.json` and `vault.json` stay
/// plaintext.
pub fn save_published_encrypted(
    payload: &VaultPayload,
    password: &str,
    path: &Path,
) -> Result<(), VaultError> {
    // `Vault::create` already derives the key and encrypts once. Serialize its
    // envelope directly; calling `to_envelope` here would run Argon2id twice.
    let vault = Vault::create(password, payload.clone())?;
    let json = serde_json::to_vec_pretty(&vault.envelope)
        .map_err(|e| VaultError::Payload(format!("failed to serialize vault envelope: {e}")))?;
    write_vault_file_atomic(path, &json, 0o644)
}

/// Trim, deduplicate, and fold single API credentials into an existing key
/// pool for the same provider. Preserves key order so explicit edits keep
/// their order; [`merge_commutative`] sorts after merging multiple sources.
fn normalize_store(payload: &mut VaultPayload) {
    let providers: Vec<String> = payload.keys.keys().cloned().collect();
    for provider in providers {
        let Some(keys) = payload.keys.remove(&provider) else {
            continue;
        };
        let mut clean: Vec<String> = Vec::new();
        for key in keys {
            let trimmed = key.trim();
            if !trimmed.is_empty() && !clean.iter().any(|existing| existing == trimmed) {
                clean.push(trimmed.to_string());
            }
        }
        if !clean.is_empty() {
            payload.keys.insert(provider, clean);
        }
    }

    let providers: Vec<String> = payload.credentials.keys().cloned().collect();
    for provider in providers {
        if !payload
            .keys
            .get(&provider)
            .is_some_and(|keys| !keys.is_empty())
        {
            continue;
        }
        let Some(StoredCredential::ApiKey { key }) = payload.credentials.get(&provider).cloned()
        else {
            continue;
        };
        let trimmed = key.trim();
        if !trimmed.is_empty() {
            let pool = payload.keys.entry(provider.clone()).or_default();
            if !pool.iter().any(|existing| existing == trimmed) {
                pool.push(trimmed.to_string());
            }
        }
        payload.credentials.remove(&provider);
    }
}

/// Canonicalize a store payload without changing key order. Used before every
/// write so no store contains duplicate or empty key slots.
pub fn canonicalize_payload(payload: &mut VaultPayload) {
    normalize_store(payload);
}

/// Merge two payloads commutatively: key pools are their sorted union, and
/// credentials resolve without source priority. Two different single API
/// keys for one provider both move into that provider's key pool so neither
/// is dropped; OAuth vs API keeps both (OAuth in `credentials`, the API key
/// in `keys`); two OAuth credentials settle deterministically by value.
/// Origin metadata belongs to the file copy and is not merged here.
pub fn merge_commutative(target: &mut VaultPayload, incoming: &VaultPayload) {
    let mut incoming = incoming.clone();
    incoming.origin = None;
    normalize_store(&mut incoming);
    normalize_store(target);

    for (provider, credential) in std::mem::take(&mut incoming.credentials) {
        let Some(existing) = target.credentials.get(&provider).cloned() else {
            target.credentials.insert(provider, credential);
            continue;
        };
        if existing == credential {
            continue;
        }
        match (existing, credential) {
            (StoredCredential::ApiKey { key: existing_key }, StoredCredential::ApiKey { key }) => {
                target.credentials.remove(&provider);
                let pool = target.keys.entry(provider).or_default();
                for key in [existing_key, key] {
                    let trimmed = key.trim();
                    if !trimmed.is_empty() && !pool.iter().any(|k| k == trimmed) {
                        pool.push(trimmed.to_string());
                    }
                }
            }
            (existing @ StoredCredential::OAuthToken { .. }, StoredCredential::ApiKey { key }) => {
                let trimmed = key.trim();
                if !trimmed.is_empty() {
                    let pool = target.keys.entry(provider.clone()).or_default();
                    if !pool.iter().any(|k| k == trimmed) {
                        pool.push(trimmed.to_string());
                    }
                }
                target.credentials.insert(provider, existing);
            }
            (
                StoredCredential::ApiKey { key },
                incoming_oauth @ StoredCredential::OAuthToken { .. },
            ) => {
                let trimmed = key.trim();
                if !trimmed.is_empty() {
                    let pool = target.keys.entry(provider.clone()).or_default();
                    if !pool.iter().any(|k| k == trimmed) {
                        pool.push(trimmed.to_string());
                    }
                }
                target.credentials.insert(provider, incoming_oauth);
            }
            (
                existing @ StoredCredential::OAuthToken { .. },
                incoming_oauth @ StoredCredential::OAuthToken { .. },
            ) => {
                if incoming_oauth > existing {
                    target.credentials.insert(provider, incoming_oauth);
                } else {
                    target.credentials.insert(provider, existing);
                }
            }
        }
    }

    for (provider, keys) in std::mem::take(&mut incoming.keys) {
        let pool = target.keys.entry(provider).or_default();
        for key in keys {
            let trimmed = key.trim();
            if !trimmed.is_empty() && !pool.iter().any(|k| k == trimmed) {
                pool.push(trimmed.to_string());
            }
        }
    }

    // A pool present in either source absorbs any single API key for that
    // provider, so the result does not depend on which payload was the target.
    let providers: Vec<String> = target.credentials.keys().cloned().collect();
    for provider in providers {
        if !target
            .keys
            .get(&provider)
            .is_some_and(|keys| !keys.is_empty())
        {
            continue;
        }
        let Some(StoredCredential::ApiKey { key }) = target.credentials.get(&provider).cloned()
        else {
            continue;
        };
        let trimmed = key.trim();
        if !trimmed.is_empty() {
            let pool = target.keys.entry(provider.clone()).or_default();
            if !pool.iter().any(|k| k == trimmed) {
                pool.push(trimmed.to_string());
            }
        }
        target.credentials.remove(&provider);
    }

    for pool in target.keys.values_mut() {
        pool.sort();
        pool.dedup();
    }
    target.keys.retain(|_, keys| !keys.is_empty());
}

/// Compatibility name for callers that still use the old additive-merge name.
pub fn merge_additive(target: &mut VaultPayload, incoming: &VaultPayload) {
    merge_commutative(target, incoming);
}

/// What [`sync_existing_plaintext_vaults`] updated.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct VaultSyncReport {
    pub local_updated: bool,
    pub published_updated: bool,
}

fn write_existing_vault_copy(
    path: &Path,
    content: &VaultPayload,
    origin_override: Option<&VaultOrigin>,
    local_source: &Path,
    published: bool,
) -> Result<bool, VaultError> {
    if !path.is_file() {
        return Ok(false);
    }
    let bytes = std::fs::read(path)?;
    if Vault::parse_envelope(&bytes).is_ok() {
        tracing::warn!(
            "skipping encrypted vault at {} during sync; run `clawde vault init --encrypt` to update an encrypted publish copy",
            path.display()
        );
        return Ok(false);
    }
    let existing_origin = match parse_plaintext_payload(&bytes, "plaintext vault") {
        Ok(payload) => payload.and_then(|payload| payload.origin.clone()),
        Err(error) => {
            tracing::warn!(
                "skipping vault at {} during sync: {}",
                path.display(),
                error
            );
            return Ok(false);
        }
    };
    let origin = match origin_override {
        Some(origin) => origin.clone(),
        None => match existing_origin {
            Some(origin @ VaultOrigin::Remote { .. }) => origin,
            _ => VaultOrigin::local(local_source),
        },
    };
    let mut copy = content.clone();
    copy.origin = Some(origin);
    if published {
        save_published_plaintext(&copy, path)?;
    } else {
        save_payload_plaintext(&copy, path)?;
    }
    Ok(true)
}

/// Rewrite every existing plaintext `vault.json` store among the configured
/// local and publish paths with the same canonical credential set. Missing
/// files are not created; `auth.json` is handled separately by [`AuthStore`].
/// An encrypted copy is left unchanged; update an encrypted publish copy with
/// `clawde vault init --encrypt`. The published copy keeps mode 0644 and local
/// copies keep mode 0600. `origin_override` is used after a remote pull so
/// each rewritten copy records that remote URL; otherwise an existing remote
/// origin is preserved and local copies record the local vault path.
pub fn sync_existing_plaintext_vaults(
    payload: &VaultPayload,
    origin_override: Option<&VaultOrigin>,
) -> Result<VaultSyncReport, VaultError> {
    let mut content = payload.clone();
    content.origin = None;
    canonicalize_payload(&mut content);
    let auth_path = crate::auth_store::AuthStore::path();
    let local_path = default_vault_path();
    let publish_path = publish_vault_path();
    let local_source = if local_path != auth_path {
        local_path.clone()
    } else {
        publish_path.clone()
    };
    let mut report = VaultSyncReport::default();
    let mut first_error: Option<VaultError> = None;
    if local_path != auth_path {
        match write_existing_vault_copy(
            &local_path,
            &content,
            origin_override,
            &local_source,
            false,
        ) {
            Ok(updated) => report.local_updated = updated,
            Err(error) => {
                tracing::warn!(
                    "failed to sync local vault at {}: {}",
                    local_path.display(),
                    error
                );
                first_error = Some(error);
            }
        }
    }
    if publish_path != auth_path && publish_path != local_path {
        match write_existing_vault_copy(
            &publish_path,
            &content,
            origin_override,
            &local_source,
            true,
        ) {
            Ok(updated) => report.published_updated = updated,
            Err(error) => {
                tracing::warn!(
                    "failed to sync published vault at {}: {}",
                    publish_path.display(),
                    error
                );
                if first_error.is_none() {
                    first_error = Some(error);
                }
            }
        }
    }
    match first_error {
        Some(error) => Err(error),
        None => Ok(report),
    }
}

/// Atomically refresh the published vault copy when it already exists.
/// Returns `Ok(false)` when the publish target is absent (for example on a
/// client machine with no web root), so `/password` still succeeds there.
pub fn update_published_vault_if_present(payload: &VaultPayload) -> Result<bool, VaultError> {
    let publish_path = publish_vault_path();
    let local_path = default_vault_path();
    if !publish_path.is_file()
        || publish_path == local_path
        || publish_path == crate::auth_store::AuthStore::path()
    {
        return Ok(false);
    }
    let mut content = payload.clone();
    content.origin = None;
    canonicalize_payload(&mut content);
    write_existing_vault_copy(&publish_path, &content, None, &local_path, true)
}

// ---------------------------------------------------------------------------
// Process-global unlocked session
// ---------------------------------------------------------------------------

/// An unlocked remote vault plus where it came from. Holding one of these does
/// not install it as the process session; call [`install_unlocked`] for that.
pub struct UnlockedVault {
    vault: Vault,
    source: VaultSource,
}

impl UnlockedVault {
    pub fn source(&self) -> &VaultSource {
        &self.source
    }

    /// Origin metadata for copies written from this unlocked vault.
    pub fn origin(&self, target: &Path) -> VaultOrigin {
        match &self.source {
            VaultSource::Remote(url) => VaultOrigin::remote(url),
            VaultSource::Local(_) => VaultOrigin::local(target),
        }
    }

    /// Merge this unlocked payload commutatively into the plaintext
    /// `vault.json` at `path` (mode 0600, written atomically), so Clawde loads
    /// it automatically alongside `auth.json` on later starts. The copy records
    /// this vault's remote URL or local path as its origin. An encrypted local
    /// file is rejected because encrypted local vaults are paused.
    pub fn save_local_copy(&self, path: &Path) -> Result<(), VaultError> {
        let existing = if path.exists() {
            let bytes = std::fs::read(path)?;
            if Vault::parse_envelope(&bytes).is_ok() {
                return Err(VaultError::Unsupported(
                    "local vault is encrypted; encrypted local vaults are paused — keep vault.json plaintext"
                        .to_string(),
                ));
            }
            parse_plaintext_payload(&bytes, "local vault")?
        } else {
            None
        };
        let mut merged = existing.unwrap_or_default();
        merge_commutative(&mut merged, self.vault.payload());
        if merged.is_empty() {
            return Err(VaultError::Payload(
                "vault contains no credentials or keys".to_string(),
            ));
        }
        merged.origin = Some(self.origin(path));
        save_payload_plaintext(&merged, path)
    }
}

static SESSION: OnceLock<Mutex<Option<UnlockedVault>>> = OnceLock::new();

fn session_slot() -> &'static Mutex<Option<UnlockedVault>> {
    SESSION.get_or_init(|| Mutex::new(None))
}

/// Locate the local `vault.json` that Clawde loads automatically alongside
/// `auth.json`: `$CLAWDE_VAULT_PATH` when set, otherwise `<config dir>/vault.json`
/// (`~/.clawde/vault.json` on a standard install). Cargo tests without
/// `CLAWDE_HOME` use the per-process scratch home so they never read the
/// developer's live vault.
pub fn default_vault_path() -> PathBuf {
    if let Some(path) = std::env::var_os("CLAWDE_VAULT_PATH") {
        if !path.is_empty() {
            return PathBuf::from(path);
        }
    }
    crate::config::Settings::state_dir().join("vault.json")
}

/// Default publish target used by `clawde vault init`: the served web root
/// path `/var/www/clawde/vault.json`.
pub const DEFAULT_PUBLISH_PATH: &str = "/var/www/clawde/vault.json";

/// Locate the publish target for `clawde vault init` and copy sync:
/// `$CLAWDE_VAULT_PUBLISH_PATH` when set, otherwise
/// [`DEFAULT_PUBLISH_PATH`]. Cargo tests without an explicit override use a
/// scratch path so a test save can never rewrite the machine's live web copy.
pub fn publish_vault_path() -> PathBuf {
    if let Some(path) = std::env::var_os("CLAWDE_VAULT_PUBLISH_PATH") {
        if !path.is_empty() {
            return PathBuf::from(path);
        }
    }
    if crate::config::Settings::running_under_cargo_test() {
        return crate::config::Settings::state_dir().join("publish-vault.json");
    }
    PathBuf::from(DEFAULT_PUBLISH_PATH)
}

/// Parse a plaintext `auth.json`-shaped payload. Returns `Ok(None)` when the
/// JSON object contains neither `credentials` nor `keys` (or both are empty).
fn parse_plaintext_payload(
    bytes: &[u8],
    context: &str,
) -> Result<Option<VaultPayload>, VaultError> {
    let value: serde_json::Value = serde_json::from_slice(bytes)
        .map_err(|e| VaultError::Payload(format!("failed to parse {context}: {e}")))?;
    let Some(object) = value.as_object() else {
        return Err(VaultError::Payload(format!(
            "{context} must be a JSON object"
        )));
    };
    if !object.contains_key("credentials") && !object.contains_key("keys") {
        return Ok(None);
    }
    let payload: VaultPayload = serde_json::from_value(value)
        .map_err(|e| VaultError::Payload(format!("failed to parse {context}: {e}")))?;
    Ok((!payload.is_empty()).then_some(payload))
}

/// Read a plaintext `auth.json`-shaped payload from `path`. Returns `None`
/// when the file is missing, empty, or an encrypted envelope (encrypted local
/// vaults are paused; only a remote pull accepts envelopes).
pub fn load_plaintext_vault(path: &Path) -> Result<Option<VaultPayload>, VaultError> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(VaultError::Io(error)),
    };
    if Vault::parse_envelope(&bytes).is_ok() {
        return Ok(None);
    }
    parse_plaintext_payload(&bytes, "plaintext vault")
}

/// Read the local plaintext `vault.json` used automatically alongside
/// `auth.json`. Returns `None` when the file is missing, empty, malformed, or
/// an encrypted envelope.
pub fn local_vault_payload() -> Option<VaultPayload> {
    let path = default_vault_path();
    match load_plaintext_vault(&path) {
        Ok(payload) => payload,
        Err(error) => {
            tracing::warn!(
                "failed to load local vault at {}: {}",
                path.display(),
                error
            );
            None
        }
    }
}

/// Read the existing published plaintext `vault.json` when it is distinct from
/// the local vault and `auth.json`. Used as a peer source during load so every
/// copy holds the same active key set.
pub fn published_vault_payload() -> Option<VaultPayload> {
    let path = publish_vault_path();
    if path == default_vault_path() || path == crate::auth_store::AuthStore::path() {
        return None;
    }
    match load_plaintext_vault(&path) {
        Ok(payload) => payload,
        Err(error) => {
            tracing::warn!(
                "failed to load published vault at {}: {}",
                path.display(),
                error
            );
            None
        }
    }
}

/// Read a local plaintext vault without installing it as the process session.
/// Encrypted local vaults are paused, so an envelope is rejected.
pub fn prepare_local(path: &Path) -> Result<UnlockedVault, VaultError> {
    let bytes = std::fs::read(path)?;
    if Vault::parse_envelope(&bytes).is_ok() {
        return Err(VaultError::Unsupported(
            "encrypted local vaults are paused; keep vault.json plaintext".to_string(),
        ));
    }
    let payload = parse_plaintext_payload(&bytes, "local vault")?.ok_or_else(|| {
        VaultError::Payload("local vault contains no credentials or keys".to_string())
    })?;
    let vault = Vault::from_plaintext(payload)?;
    Ok(UnlockedVault {
        vault,
        source: VaultSource::Local(path.to_path_buf()),
    })
}

/// Canonicalize a vault URL to its full `https://host/path` form.
///
/// The `https://` scheme is fixed: callers may pass either the host/path part
/// (as the `/password` dialog collects it) or an already-prefixed `https://`
/// URL. Any other scheme is rejected with [`VaultError::InsecureUrl`].
pub fn canonical_https_url(input: &str) -> Result<String, VaultError> {
    let trimmed = input.trim();
    let rest = if trimmed.len() >= 8
        && trimmed.is_char_boundary(8)
        && trimmed[..8].eq_ignore_ascii_case("https://")
    {
        &trimmed[8..]
    } else if trimmed.contains("://") {
        return Err(VaultError::InsecureUrl);
    } else {
        trimmed
    };
    let rest = rest.trim_start_matches('/');
    if rest.is_empty() {
        return Err(VaultError::InvalidUrl);
    }
    // Optional HTTP basic-auth userinfo (`user:pass@`) may prefix the host.
    // Split it off so a bare DuckDNS site name after `@` still expands.
    let (userinfo, hostpart) = match rest.rsplit_once('@') {
        Some((u, h)) if !u.is_empty() && !h.is_empty() && !h.contains('@') => {
            (Some(format!("{u}@")), h)
        }
        _ => (None, rest),
    };
    let hostpart = hostpart.trim_start_matches('/');
    if hostpart.is_empty() {
        return Err(VaultError::InvalidUrl);
    }
    // A bare single-label name such as `cathead` is treated as a DuckDNS
    // site name. Expand it to the fixed HTTPS host and vault file name so
    // the user types only the site name. The vault file lives under the
    // `clawde` folder of the site, so the path is `<host>/clawde/vault.json`.
    let expanded = if !hostpart.contains('/') && !hostpart.contains('.') && !hostpart.contains(':')
    {
        format!("{hostpart}.duckdns.org/clawde/vault.json")
    } else if !hostpart.contains('/') && hostpart.to_ascii_lowercase().ends_with(".duckdns.org") {
        format!("{hostpart}/clawde/vault.json")
    } else {
        hostpart.to_string()
    };
    let rest = match userinfo {
        Some(u) => format!("{u}{expanded}"),
        None => expanded,
    };
    Ok(format!("https://{rest}"))
}

/// Fetch and unlock a vault from an HTTPS URL without installing it as the
/// process session. A bare host/path is upgraded to `https://`; other schemes
/// are rejected. Nothing is cached on disk.
pub fn prepare_remote(url: &str, password: &str) -> Result<UnlockedVault, VaultError> {
    let url = canonical_https_url(url)?;
    let source_url = Vault::strip_url_password(&url);
    let bytes = Vault::fetch_bytes(&url, password)?;
    // An encrypted envelope is unlocked with the master password. A plaintext
    // vault.json (the same shape as auth.json) must carry a credentials or
    // keys object; the password is only used for HTTP basic auth in that case.
    let vault = match Vault::parse_envelope(&bytes) {
        Ok(envelope) => Vault::unlock(&envelope, password)?,
        Err(_) => {
            let payload = parse_plaintext_payload(&bytes, "remote vault")?.ok_or_else(|| {
                VaultError::Payload("remote vault contains no credentials or keys".to_string())
            })?;
            Vault::from_plaintext(payload)?
        }
    };
    Ok(UnlockedVault {
        vault,
        source: VaultSource::Remote(source_url),
    })
}

/// Install a prepared vault as the process-global unlocked session.
pub fn install_unlocked(unlocked: UnlockedVault) {
    let mut guard = session_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *guard = Some(unlocked);
}

/// Fetch and unlock a vault from an HTTPS URL. Nothing is cached on disk.
pub fn unlock_remote(url: &str, password: &str) -> Result<(), VaultError> {
    install_unlocked(prepare_remote(url, password)?);
    Ok(())
}

/// Lock the vault, dropping the decrypted payload and derived key.
pub fn lock() {
    let mut guard = session_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *guard = None;
}

/// Whether a vault is currently unlocked in this process.
pub fn is_unlocked() -> bool {
    session_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .is_some()
}

/// Where the unlocked vault came from, if any.
pub fn unlocked_source() -> Option<VaultSource> {
    session_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .map(|session| session.source.clone())
}

/// Clone of the unlocked payload (credentials + keys), if unlocked.
pub fn unlocked_payload() -> Option<VaultPayload> {
    session_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .map(|session| session.vault.payload().clone())
}

/// Align the process-global unlocked session's payload with a saved canonical
/// set. The source stays unchanged; only the credential snapshot is replaced
/// so a later load cannot resurrect keys deleted from the stored files.
pub(crate) fn update_unlocked_payload(payload: &VaultPayload) {
    let mut guard = session_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(session) = guard.as_mut() {
        let mut canonical = payload.clone();
        canonical.origin = None;
        canonicalize_payload(&mut canonical);
        session.vault.payload = canonical;
    }
}

/// Public status summary for CLI/TUI display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VaultStatus {
    pub unlocked: bool,
    pub source: Option<VaultSource>,
    pub local_path: PathBuf,
    pub local_exists: bool,
    pub publish_path: PathBuf,
    pub publish_exists: bool,
}

pub fn status() -> VaultStatus {
    let local_path = default_vault_path();
    let publish_path = publish_vault_path();
    VaultStatus {
        unlocked: is_unlocked(),
        source: unlocked_source(),
        local_exists: local_path.is_file(),
        local_path,
        publish_exists: publish_path.is_file(),
        publish_path,
    }
}

/// Unlock a remote vault without creating local files. When no URL is set,
/// nothing is unlocked: the local `vault.json` is plaintext and loads
/// automatically through the auth store.
pub fn auto_unlock(password: &str, url: Option<&str>) -> Result<bool, VaultError> {
    if password.is_empty() {
        return Ok(false);
    }
    let Some(url) = url.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(false);
    };
    unlock_remote(url, password)?;
    Ok(true)
}

/// Resolve the vault URL configured for headless unlock: an explicit
/// `CLAWDE_VAULT_URL` env var, otherwise the remembered `config.vaultUrl`
/// setting. A blank value means the local vault.
pub fn configured_vault_url() -> Option<String> {
    let env_url = std::env::var("CLAWDE_VAULT_URL")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    env_url.or_else(|| {
        crate::config::Settings::load_sync()
            .ok()
            .and_then(|settings| settings.config.vault_url)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .map(|value| Vault::strip_url_password(&value))
    })
}

/// Try to unlock a remote vault from the environment for headless/automation
/// runs.
///
/// Reads `CLAWDE_VAULT_PASSWORD` (or `CLAWDE_VAULT_PASSWORD_FILE`), an
/// optional `CLAWDE_VAULT_URL` (HTTPS) or remembered `config.vaultUrl`, and an
/// optional `CLAWDE_VAULT_PATH`. Returns `Ok(true)` when unlocked remotely,
/// `Ok(false)` when no password or URL was supplied (the local plaintext vault
/// loads automatically), and `Err` when a remote fetch/unlock failed.
pub fn auto_unlock_from_env() -> Result<bool, VaultError> {
    let password = match std::env::var("CLAWDE_VAULT_PASSWORD")
        .ok()
        .filter(|value| !value.is_empty())
    {
        Some(password) => Zeroizing::new(password),
        None => {
            match std::env::var_os("CLAWDE_VAULT_PASSWORD_FILE").filter(|path| !path.is_empty()) {
                Some(path) => password_from_file(Path::new(&path))?,
                None => return Ok(false),
            }
        }
    };
    let url = configured_vault_url();
    auto_unlock(&password, url.as_deref())
}

/// Unlock from a password file (the `--vault-password-file` flag), using
/// `CLAWDE_VAULT_URL` / remembered `config.vaultUrl` when set.
pub fn auto_unlock_from_password_file(path: &Path) -> Result<bool, VaultError> {
    let password = password_from_file(path)?;
    let url = configured_vault_url();
    auto_unlock(&password, url.as_deref())
}

/// Merge the currently unlocked vault into the credential store and rewrite
/// every existing `auth.json`/`vault.json` copy with the complete canonical
/// set, recording the unlocked source as origin on vault copies. Headless
/// unlock paths call this after installing a remote vault so peer files do
/// not stay stale until the next credential edit.
pub fn sync_unlocked_stores() {
    let Some(source) = unlocked_source() else {
        return;
    };
    let origin = match &source {
        VaultSource::Remote(url) => VaultOrigin::remote(url),
        VaultSource::Local(path) => VaultOrigin::local(path),
    };
    let store = crate::auth_store::AuthStore::load();
    store.sync_existing_stores_with_origin(Some(&origin));
}

/// Read a password from `--vault-password-file` or `CLAWDE_VAULT_PASSWORD_FILE`.
pub fn password_from_file(path: &Path) -> Result<Zeroizing<String>, VaultError> {
    let raw = std::fs::read_to_string(path)?;
    Ok(Zeroizing::new(
        raw.trim_end_matches(['\r', '\n']).to_string(),
    ))
}

// Re-exported so callers only need this module for vault status formatting.
impl VaultStatus {
    pub fn describe(&self) -> String {
        let state = match (&self.unlocked, &self.source) {
            (true, Some(source)) => format!("unlocked ({source})"),
            (true, None) => "unlocked".to_string(),
            (false, _) => "locked".to_string(),
        };
        format!(
            "vault: {state}; local path: {} ({}); publish path: {} ({})",
            self.local_path.display(),
            if self.local_exists {
                "exists"
            } else {
                "not created"
            },
            self.publish_path.display(),
            if self.publish_exists {
                "exists"
            } else {
                "not created"
            }
        )
    }
}

/// Serialize tests that install a process-global unlocked vault session.
#[cfg(test)]
pub(crate) static SESSION_TEST_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth_store::StoredCredential;

    fn lock_session_test() -> std::sync::MutexGuard<'static, ()> {
        SESSION_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn sample_payload() -> VaultPayload {
        let mut credentials = HashMap::new();
        credentials.insert(
            "anthropic".to_string(),
            StoredCredential::ApiKey {
                key: "sk-ant-test-key-12345678".to_string(),
            },
        );
        let mut keys = HashMap::new();
        keys.insert(
            "groq".to_string(),
            vec![
                "gsk-test-key-12345678".to_string(),
                "gsk-test-key-87654321".to_string(),
            ],
        );
        VaultPayload {
            credentials,
            keys,
            origin: None,
        }
    }

    const PASSWORD: &str = "correct horse battery staple";

    #[test]
    fn round_trip_encrypts_and_decrypts_payload() {
        let payload = sample_payload();
        let vault = Vault::create(PASSWORD, payload.clone()).expect("create");
        let envelope = vault.to_envelope().expect("envelope");
        // Ciphertext must not contain the plaintext key.
        assert!(!envelope.ciphertext.contains("gsk-test-key"));
        let unlocked = Vault::unlock(&envelope, PASSWORD).expect("unlock");
        assert_eq!(
            unlocked.payload().keys.get("groq"),
            payload.keys.get("groq")
        );
        assert!(matches!(
            unlocked.payload().credentials.get("anthropic"),
            Some(StoredCredential::ApiKey { key }) if key == "sk-ant-test-key-12345678"
        ));
    }

    #[test]
    fn wrong_password_is_rejected() {
        let vault = Vault::create(PASSWORD, sample_payload()).expect("create");
        let envelope = vault.to_envelope().expect("envelope");
        let err = Vault::unlock(&envelope, "wrong password entirely").unwrap_err();
        assert!(matches!(err, VaultError::Auth));
    }

    #[test]
    fn tampered_header_or_ciphertext_is_rejected() {
        let vault = Vault::create(PASSWORD, sample_payload()).expect("create");
        let mut envelope = vault.to_envelope().expect("envelope");
        envelope.kdf_params.t_cost += 1;
        assert!(Vault::unlock(&envelope, PASSWORD).is_err());

        let mut envelope = vault.to_envelope().expect("envelope");
        let mut bytes = B64.decode(&envelope.ciphertext).expect("b64");
        bytes[0] ^= 0xff;
        envelope.ciphertext = B64.encode(bytes);
        let err = Vault::unlock(&envelope, PASSWORD).unwrap_err();
        assert!(matches!(err, VaultError::Auth));
    }

    #[test]
    fn short_password_is_rejected_on_create() {
        assert!(matches!(
            Vault::create("short", sample_payload()),
            Err(VaultError::PasswordTooWeak)
        ));
    }

    #[test]
    fn unlocked_remote_copy_saves_a_plaintext_local_vault() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("vault.json");
        let unlocked = UnlockedVault {
            vault: Vault::from_plaintext(sample_payload()).expect("plaintext"),
            source: VaultSource::Remote("https://example.invalid/vault.json".into()),
        };
        unlocked.save_local_copy(&path).expect("save copy");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "local vault must be user-only");
        }
        let loaded = load_plaintext_vault(&path)
            .expect("load plaintext")
            .expect("some payload");
        assert_eq!(loaded.keys.get("groq").map(Vec::len), Some(2));
        assert!(loaded.credentials.contains_key("anthropic"));
    }

    #[test]
    fn plaintext_remote_copy_saves_the_same_payload_with_remote_origin() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("vault.json");
        let unlocked = UnlockedVault {
            vault: Vault::from_plaintext(sample_payload()).expect("plaintext"),
            source: VaultSource::Remote("https://user:secret@example.invalid/vault.json".into()),
        };
        unlocked.save_local_copy(&path).expect("save copy");
        let loaded = load_plaintext_vault(&path)
            .expect("load plaintext")
            .expect("some payload");
        let sample = sample_payload();
        assert_eq!(loaded.credentials, sample.credentials);
        assert_eq!(loaded.keys, sample.keys);
        assert_eq!(
            loaded.origin,
            Some(VaultOrigin::Remote {
                url: "https://user@example.invalid/vault.json".to_string(),
            })
        );
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("\"origin\""), "{raw}");
        assert!(raw.contains("\"kind\": \"remote\""), "{raw}");
        assert!(
            !raw.contains("secret"),
            "origin leaked a URL password: {raw}"
        );
    }

    #[test]
    fn load_plaintext_vault_ignores_missing_empty_and_encrypted_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("vault.json");
        assert!(load_plaintext_vault(&path).expect("missing").is_none());

        std::fs::write(&path, b"{}").expect("write empty");
        assert!(load_plaintext_vault(&path).expect("empty").is_none());

        // An encrypted envelope is paused for local files, so automatic
        // loading must skip it rather than fail.
        let vault = Vault::create(PASSWORD, sample_payload()).expect("create");
        let envelope = vault.to_envelope().expect("envelope");
        std::fs::write(&path, serde_json::to_vec(&envelope).expect("serialize"))
            .expect("write envelope");
        assert!(load_plaintext_vault(&path).expect("encrypted").is_none());

        std::fs::write(&path, b"not json").expect("write invalid");
        assert!(matches!(
            load_plaintext_vault(&path),
            Err(VaultError::Payload(_))
        ));
    }

    #[test]
    fn publish_vault_path_defaults_to_web_root_and_respects_override() {
        struct EnvRestore {
            key: &'static str,
            previous: Option<std::ffi::OsString>,
        }
        impl Drop for EnvRestore {
            fn drop(&mut self) {
                match &self.previous {
                    Some(value) => std::env::set_var(self.key, value),
                    None => std::env::remove_var(self.key),
                }
            }
        }

        let _lock = crate::paths::ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        {
            let previous = std::env::var_os("CLAWDE_VAULT_PUBLISH_PATH");
            std::env::remove_var("CLAWDE_VAULT_PUBLISH_PATH");
            let _override = EnvRestore {
                key: "CLAWDE_VAULT_PUBLISH_PATH",
                previous,
            };
            assert_eq!(
                publish_vault_path(),
                crate::config::Settings::state_dir().join("publish-vault.json"),
                "cargo tests must redirect the default publish path to scratch space"
            );
            assert_eq!(DEFAULT_PUBLISH_PATH, "/var/www/clawde/vault.json");
        }
        let alternate = PathBuf::from("/tmp/other-vault.json");
        let previous = std::env::var_os("CLAWDE_VAULT_PUBLISH_PATH");
        std::env::set_var("CLAWDE_VAULT_PUBLISH_PATH", &alternate);
        let _override = EnvRestore {
            key: "CLAWDE_VAULT_PUBLISH_PATH",
            previous,
        };
        assert_eq!(publish_vault_path(), alternate);
    }

    #[test]
    fn prepare_local_loads_plaintext_and_rejects_encrypted_or_unrelated_json() {
        let _guard = lock_session_test();
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("vault.json");
        save_payload_plaintext(&sample_payload(), &path).expect("save");
        let prepared = prepare_local(&path).expect("prepare");
        match prepared.source() {
            VaultSource::Local(p) => assert_eq!(p, &path),
            other => panic!("expected local source, got {other:?}"),
        }
        assert!(
            !is_unlocked(),
            "preparing must not touch the process session"
        );
        install_unlocked(prepared);
        assert!(is_unlocked());
        lock();

        let vault = Vault::create(PASSWORD, sample_payload()).expect("create");
        let envelope = vault.to_envelope().expect("envelope");
        std::fs::write(&path, serde_json::to_vec(&envelope).unwrap()).expect("write envelope");
        assert!(matches!(
            prepare_local(&path),
            Err(VaultError::Unsupported(_))
        ));

        std::fs::write(&path, r#"{"unrelated": true}"#).expect("write unrelated");
        assert!(matches!(prepare_local(&path), Err(VaultError::Payload(_))));
    }

    #[test]
    fn payload_debug_redacts_secrets() {
        let rendered = format!("{:?}", sample_payload());
        assert!(!rendered.contains("gsk-test-key"));
        assert!(!rendered.contains("sk-ant-test-key"));
        assert!(rendered.contains("redacted"));
    }

    #[test]
    fn fetch_rejects_plain_http() {
        assert!(matches!(
            prepare_remote("http://example.invalid/vault.json", ""),
            Err(VaultError::InsecureUrl)
        ));
    }

    #[test]
    fn canonical_https_url_adds_or_keeps_the_fixed_scheme_and_rejects_others() {
        assert_eq!(
            canonical_https_url("vault.example/vault.json").unwrap(),
            "https://vault.example/vault.json"
        );
        assert_eq!(
            canonical_https_url("  HTTPS://vault.example/vault.json  ").unwrap(),
            "https://vault.example/vault.json"
        );
        assert_eq!(
            canonical_https_url("https://vault.example").unwrap(),
            "https://vault.example"
        );
        assert!(matches!(
            canonical_https_url("http://vault.example/vault.json"),
            Err(VaultError::InsecureUrl)
        ));
        assert!(matches!(
            canonical_https_url("ftp://vault.example/vault.json"),
            Err(VaultError::InsecureUrl)
        ));
        assert!(matches!(
            canonical_https_url("https://"),
            Err(VaultError::InvalidUrl)
        ));
        assert!(matches!(
            canonical_https_url("   "),
            Err(VaultError::InvalidUrl)
        ));
        // A bare DuckDNS site name expands to the fixed host and vault file.
        assert_eq!(
            canonical_https_url("cathead").unwrap(),
            "https://cathead.duckdns.org/clawde/vault.json"
        );
        assert_eq!(
            canonical_https_url("cathead.duckdns.org").unwrap(),
            "https://cathead.duckdns.org/clawde/vault.json"
        );
    }

    #[test]
    fn default_vault_path_uses_config_dir_and_respects_override() {
        struct EnvRestore {
            key: &'static str,
            previous: Option<std::ffi::OsString>,
        }
        impl Drop for EnvRestore {
            fn drop(&mut self) {
                match &self.previous {
                    Some(value) => std::env::set_var(self.key, value),
                    None => std::env::remove_var(self.key),
                }
            }
        }

        let _lock = crate::paths::ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = tempfile::tempdir().expect("tempdir");
        let previous_home = std::env::var_os("CLAWDE_HOME");
        std::env::set_var("CLAWDE_HOME", home.path());
        let _home = EnvRestore {
            key: "CLAWDE_HOME",
            previous: previous_home,
        };
        {
            let previous = std::env::var_os("CLAWDE_VAULT_PATH");
            std::env::remove_var("CLAWDE_VAULT_PATH");
            let _override = EnvRestore {
                key: "CLAWDE_VAULT_PATH",
                previous,
            };
            assert_eq!(
                default_vault_path(),
                home.path().join("vault.json"),
                "default vault must live in the Clawde config dir, not the project"
            );
        }
        let alternate = home.path().join("project-vault.json");
        let previous = std::env::var_os("CLAWDE_VAULT_PATH");
        std::env::set_var("CLAWDE_VAULT_PATH", &alternate);
        let _override = EnvRestore {
            key: "CLAWDE_VAULT_PATH",
            previous,
        };
        assert_eq!(default_vault_path(), alternate);
    }

    #[test]
    fn save_local_copy_merges_into_existing_local_vault() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("vault.json");
        let mut existing = VaultPayload::default();
        existing.credentials.insert(
            "anthropic".to_string(),
            StoredCredential::ApiKey {
                key: "sk-ant-local-key".to_string(),
            },
        );
        existing
            .keys
            .insert("groq".to_string(), vec!["gsk-local-key".to_string()]);
        save_payload_plaintext(&existing, &path).expect("save existing");

        let mut pulled = VaultPayload::default();
        pulled.credentials.insert(
            "anthropic".to_string(),
            StoredCredential::ApiKey {
                key: "sk-ant-pulled-key".to_string(),
            },
        );
        pulled.credentials.insert(
            "deepseek".to_string(),
            StoredCredential::ApiKey {
                key: "sk-deepseek-pulled-key".to_string(),
            },
        );
        pulled.keys.insert(
            "groq".to_string(),
            vec!["gsk-local-key".to_string(), "gsk-pulled-key".to_string()],
        );
        let unlocked = UnlockedVault {
            vault: Vault::from_plaintext(pulled).expect("plaintext"),
            source: VaultSource::Remote("https://example.invalid/vault.json".into()),
        };
        unlocked.save_local_copy(&path).expect("merge copy");

        let merged = load_plaintext_vault(&path).expect("load").expect("payload");
        assert!(!merged.credentials.contains_key("anthropic"));
        assert_eq!(
            merged.keys.get("anthropic"),
            Some(&vec![
                "sk-ant-local-key".to_string(),
                "sk-ant-pulled-key".to_string(),
            ])
        );
        assert!(merged.credentials.contains_key("deepseek"));
        assert_eq!(
            merged.keys.get("groq"),
            Some(&vec![
                "gsk-local-key".to_string(),
                "gsk-pulled-key".to_string()
            ])
        );
        assert!(matches!(merged.origin, Some(VaultOrigin::Remote { .. })));
    }

    #[test]
    fn merge_commutative_is_symmetric_and_deduplicates_keys() {
        fn oauth(access: &str) -> StoredCredential {
            StoredCredential::OAuthToken {
                access: access.to_string(),
                refresh: format!("{access}-refresh"),
                expires: 1,
            }
        }

        let mut a = VaultPayload::default();
        a.origin = Some(VaultOrigin::local(Path::new("/tmp/a.json")));
        a.credentials.insert(
            "anthropic".into(),
            StoredCredential::ApiKey {
                key: "sk-ant-a".into(),
            },
        );
        a.credentials
            .insert("openai".into(), oauth("sk-oauth-alpha"));
        a.credentials.insert(
            "firecrawl".into(),
            StoredCredential::ApiKey {
                key: "fc-api-key".into(),
            },
        );
        a.keys.insert(
            "groq".into(),
            vec![
                "gsk-z".into(),
                "gsk-a".into(),
                "gsk-a".into(),
                "   ".into(),
                "gsk-shared".into(),
            ],
        );
        a.keys.insert("nvidia".into(), vec!["nvapi-only-a".into()]);

        let mut b = VaultPayload::default();
        b.origin = Some(VaultOrigin::remote("https://example.invalid/vault.json"));
        b.credentials.insert(
            "anthropic".into(),
            StoredCredential::ApiKey {
                key: "sk-ant-b".into(),
            },
        );
        b.credentials
            .insert("openai".into(), oauth("sk-oauth-zeta"));
        b.credentials.insert(
            "deepseek".into(),
            StoredCredential::ApiKey {
                key: "sk-deepseek-b".into(),
            },
        );
        b.keys.insert(
            "groq".into(),
            vec!["gsk-shared".into(), "gsk-b".into(), "gsk-b".into()],
        );
        b.keys
            .insert("firecrawl".into(), vec!["fc-pool-key".into()]);

        let mut a_then_b = a.clone();
        merge_commutative(&mut a_then_b, &b);
        let mut b_then_a = b.clone();
        merge_commutative(&mut b_then_a, &a);

        assert_eq!(a_then_b.credentials, b_then_a.credentials);
        assert_eq!(a_then_b.keys, b_then_a.keys);
        assert!(!a_then_b.credentials.contains_key("anthropic"));
        assert_eq!(
            a_then_b.keys.get("anthropic"),
            Some(&vec!["sk-ant-a".to_string(), "sk-ant-b".to_string()])
        );
        assert!(!a_then_b.credentials.contains_key("firecrawl"));
        assert_eq!(
            a_then_b.keys.get("firecrawl"),
            Some(&vec!["fc-api-key".to_string(), "fc-pool-key".to_string()])
        );
        assert!(matches!(
            a_then_b.credentials.get("openai"),
            Some(StoredCredential::OAuthToken { access, .. }) if access == "sk-oauth-zeta"
        ));
        assert_eq!(
            a_then_b.credentials.get("deepseek"),
            Some(&StoredCredential::ApiKey {
                key: "sk-deepseek-b".into()
            })
        );
        assert_eq!(
            a_then_b.keys.get("groq"),
            Some(&vec![
                "gsk-a".to_string(),
                "gsk-b".to_string(),
                "gsk-shared".to_string(),
                "gsk-z".to_string(),
            ])
        );
        assert_eq!(
            a_then_b.keys.get("nvidia"),
            Some(&vec!["nvapi-only-a".to_string()])
        );
    }

    #[test]
    fn sync_existing_plaintext_vaults_writes_complete_set_to_existing_copies() {
        struct EnvRestore(Vec<(&'static str, Option<std::ffi::OsString>)>);
        impl Drop for EnvRestore {
            fn drop(&mut self) {
                for (key, value) in self.0.drain(..) {
                    match value {
                        Some(value) => std::env::set_var(key, value),
                        None => std::env::remove_var(key),
                    }
                }
            }
        }

        let _lock = crate::paths::ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = tempfile::tempdir().expect("tempdir");
        let keys = [
            "CLAWDE_HOME",
            "CLAWDE_VAULT_PATH",
            "CLAWDE_VAULT_PUBLISH_PATH",
        ];
        let saved = keys
            .iter()
            .map(|key| (*key, std::env::var_os(key)))
            .collect::<Vec<_>>();
        let _restore = EnvRestore(saved);
        std::env::set_var("CLAWDE_HOME", home.path());
        std::env::remove_var("CLAWDE_VAULT_PATH");
        std::env::remove_var("CLAWDE_VAULT_PUBLISH_PATH");

        let auth_path = crate::auth_store::AuthStore::path();
        let local_path = default_vault_path();
        let publish_path = publish_vault_path();
        assert_eq!(auth_path, home.path().join("auth.json"));
        assert_eq!(local_path, home.path().join("vault.json"));
        assert_eq!(publish_path, home.path().join("publish-vault.json"));

        std::fs::write(
            &auth_path,
            r#"{"credentials":{},"keys":{"auth":["keep-me-12345678"]}}"#,
        )
        .unwrap();
        let auth_before = std::fs::read(&auth_path).unwrap();
        let payload = sample_payload();

        let missing = sync_existing_plaintext_vaults(&payload, None).expect("missing sync");
        assert!(!missing.local_updated);
        assert!(!missing.published_updated);
        assert!(
            !local_path.exists(),
            "sync must not create a missing local vault"
        );
        assert!(
            !publish_path.exists(),
            "sync must not create a missing publish target"
        );
        assert_eq!(std::fs::read(&auth_path).unwrap(), auth_before);

        std::fs::write(&local_path, r#"{"credentials":{},"keys":{}}"#).unwrap();
        std::fs::create_dir_all(publish_path.parent().unwrap()).unwrap();
        std::fs::write(&publish_path, r#"{"credentials":{},"keys":{}}"#).unwrap();
        let origin = VaultOrigin::remote("https://user:secret@example.invalid/vault.json");
        let synced = sync_existing_plaintext_vaults(&payload, Some(&origin)).expect("sync");
        assert!(synced.local_updated);
        assert!(synced.published_updated);
        assert_eq!(std::fs::read(&auth_path).unwrap(), auth_before);

        let expected_origin = VaultOrigin::Remote {
            url: "https://user@example.invalid/vault.json".to_string(),
        };
        for path in [&local_path, &publish_path] {
            let loaded = load_plaintext_vault(path)
                .expect("load synced")
                .expect("payload");
            assert_eq!(loaded.credentials, payload.credentials);
            assert_eq!(loaded.keys, payload.keys);
            assert_eq!(loaded.origin, Some(expected_origin.clone()));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let local_mode = std::fs::metadata(&local_path)
                .expect("local meta")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(local_mode, 0o600);
            let publish_mode = std::fs::metadata(&publish_path)
                .expect("publish meta")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(publish_mode, 0o644);
        }

        let preserved = sync_existing_plaintext_vaults(&payload, None).expect("preserve origin");
        assert!(preserved.local_updated);
        assert!(preserved.published_updated);
        for path in [&local_path, &publish_path] {
            let loaded = load_plaintext_vault(path)
                .expect("load preserved")
                .expect("payload");
            assert_eq!(loaded.origin, Some(expected_origin.clone()));
        }
    }

    #[test]
    fn invalid_or_unknown_origin_metadata_is_ignored_without_losing_credentials() {
        for origin in [
            r#"{"kind":"future-source","id":"x"}"#,
            r#"{"kind":"local","path":7}"#,
            r#""not-an-object""#,
        ] {
            let json =
                format!(r#"{{"origin":{origin},"keys":{{"groq":["gsk-test-key-12345678"]}}}}"#);
            let payload = parse_plaintext_payload(json.as_bytes(), "test")
                .expect("parse")
                .expect("payload");
            assert!(payload.origin.is_none(), "origin {origin} must be ignored");
            assert_eq!(
                payload.keys.get("groq"),
                Some(&vec!["gsk-test-key-12345678".to_string()])
            );
        }
    }

    #[test]
    fn sync_unlocked_stores_writes_peers_with_remote_origin_and_aligns_session() {
        struct EnvRestore(Vec<(&'static str, Option<std::ffi::OsString>)>);
        impl Drop for EnvRestore {
            fn drop(&mut self) {
                for (key, value) in self.0.drain(..) {
                    match value {
                        Some(value) => std::env::set_var(key, value),
                        None => std::env::remove_var(key),
                    }
                }
            }
        }
        struct DropLock;
        impl Drop for DropLock {
            fn drop(&mut self) {
                lock();
            }
        }

        let _lock = crate::paths::ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = tempfile::tempdir().expect("tempdir");
        let saved = [
            "CLAWDE_HOME",
            "CLAWDE_VAULT_PATH",
            "CLAWDE_VAULT_PUBLISH_PATH",
        ]
        .iter()
        .map(|key| (*key, std::env::var_os(key)))
        .collect();
        let _restore = EnvRestore(saved);
        std::env::set_var("CLAWDE_HOME", home.path());
        std::env::remove_var("CLAWDE_VAULT_PATH");
        std::env::remove_var("CLAWDE_VAULT_PUBLISH_PATH");

        let _session = lock_session_test();
        lock();
        let _drop_lock = DropLock;

        let auth_path = crate::auth_store::AuthStore::path();
        let local_path = default_vault_path();
        let publish_path = publish_vault_path();
        std::fs::write(&auth_path, r#"{"credentials":{},"keys":{}}"#).unwrap();
        std::fs::write(&local_path, r#"{"credentials":{},"keys":{}}"#).unwrap();
        std::fs::create_dir_all(publish_path.parent().unwrap()).unwrap();
        std::fs::write(&publish_path, r#"{"credentials":{},"keys":{}}"#).unwrap();

        let mut remote = VaultPayload::default();
        remote.keys.insert(
            "groq".into(),
            vec![
                "gsk-remote-one-12345678".into(),
                "gsk-remote-two-12345678".into(),
            ],
        );
        remote.credentials.insert(
            "deepseek".into(),
            StoredCredential::ApiKey {
                key: "sk-deepseek-remote-12345678".into(),
            },
        );
        install_unlocked(UnlockedVault {
            vault: Vault::from_plaintext(remote).expect("plaintext"),
            source: VaultSource::Remote("https://example.invalid/vault.json".into()),
        });

        sync_unlocked_stores();

        let expected_origin = VaultOrigin::Remote {
            url: "https://example.invalid/vault.json".to_string(),
        };
        for path in [&auth_path, &local_path, &publish_path] {
            let payload = load_plaintext_vault(path)
                .expect("load synced")
                .expect("payload");
            assert_eq!(
                payload.keys.get("groq"),
                Some(&vec![
                    "gsk-remote-one-12345678".to_string(),
                    "gsk-remote-two-12345678".to_string(),
                ])
            );
            assert!(payload.credentials.contains_key("deepseek"));
            if path == &auth_path {
                assert!(payload.origin.is_none());
            } else {
                assert_eq!(payload.origin, Some(expected_origin.clone()));
            }
        }
        assert!(matches!(
            unlocked_source(),
            Some(VaultSource::Remote(ref url)) if url == "https://example.invalid/vault.json"
        ));
    }

    #[test]
    fn auth_payload_serialization_omits_origin_metadata() {
        let mut payload = sample_payload();
        payload.origin = None;
        let json = serde_json::to_string(&payload).unwrap();
        assert!(!json.contains("origin"), "{json}");
        let round_trip: VaultPayload = serde_json::from_str(&json).unwrap();
        assert!(round_trip.origin.is_none());
    }

    #[test]
    fn save_local_copy_rejects_encrypted_local_vault() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("vault.json");
        let vault = Vault::create(PASSWORD, sample_payload()).expect("create");
        let envelope = vault.to_envelope().expect("envelope");
        std::fs::write(&path, serde_json::to_vec(&envelope).unwrap()).expect("write envelope");
        let unlocked = UnlockedVault {
            vault: Vault::from_plaintext(sample_payload()).expect("plaintext"),
            source: VaultSource::Remote("https://example.invalid/vault.json".into()),
        };
        assert!(matches!(
            unlocked.save_local_copy(&path),
            Err(VaultError::Unsupported(_))
        ));
    }

    #[test]
    fn update_published_vault_if_present_only_refreshes_an_existing_copy() {
        struct EnvRestore {
            key: &'static str,
            previous: Option<std::ffi::OsString>,
        }
        impl Drop for EnvRestore {
            fn drop(&mut self) {
                match &self.previous {
                    Some(value) => std::env::set_var(self.key, value),
                    None => std::env::remove_var(self.key),
                }
            }
        }

        let _lock = crate::paths::ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().expect("tempdir");
        let publish = dir.path().join("www").join("vault.json");
        let previous = std::env::var_os("CLAWDE_VAULT_PUBLISH_PATH");
        std::env::set_var("CLAWDE_VAULT_PUBLISH_PATH", &publish);
        let _override = EnvRestore {
            key: "CLAWDE_VAULT_PUBLISH_PATH",
            previous,
        };

        assert!(!update_published_vault_if_present(&sample_payload()).expect("missing"));
        assert!(
            !publish.exists(),
            "missing publish target must not be created"
        );

        std::fs::create_dir_all(publish.parent().unwrap()).unwrap();
        std::fs::write(&publish, r#"{"credentials":{},"keys":{}}"#).unwrap();
        let mut updated = sample_payload();
        updated
            .keys
            .insert("nvidia".to_string(), vec!["nvapi-new-key".to_string()]);
        assert!(update_published_vault_if_present(&updated).expect("update"));
        let loaded = load_plaintext_vault(&publish)
            .expect("load")
            .expect("payload");
        assert!(loaded.credentials.contains_key("anthropic"));
        assert!(loaded.keys.contains_key("nvidia"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&publish)
                .expect("meta")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o644, "published vault must stay web-readable");
        }
    }

    #[test]
    fn envelope_rejects_unknown_version_and_cipher() {
        let vault = Vault::create(PASSWORD, sample_payload()).expect("create");
        let mut envelope = vault.to_envelope().expect("envelope");
        envelope.version = 99;
        assert!(matches!(
            Vault::unlock(&envelope, PASSWORD),
            Err(VaultError::Unsupported(_))
        ));
        let mut envelope = vault.to_envelope().expect("envelope");
        envelope.cipher = "rot13".into();
        assert!(matches!(
            Vault::unlock(&envelope, PASSWORD),
            Err(VaultError::Unsupported(_))
        ));
    }

    #[test]
    fn kdf_parameter_bounds_reject_crafted_envelopes() {
        let vault = Vault::create(PASSWORD, sample_payload()).expect("create");
        let mut envelope = vault.to_envelope().expect("envelope");
        envelope.kdf_params.m_cost_kib = u32::MAX;
        assert!(matches!(
            Vault::unlock(&envelope, PASSWORD),
            Err(VaultError::InvalidFormat(_))
        ));
    }

    #[test]
    fn strip_url_password_removes_only_embedded_passwords() {
        assert_eq!(
            Vault::strip_url_password("https://user:secret@vault.example/v.json"),
            "https://user@vault.example/v.json"
        );
        assert_eq!(
            Vault::strip_url_password("https://vault.example/v.json"),
            "https://vault.example/v.json"
        );
        assert_eq!(
            Vault::strip_url_password("https://user@vault.example/v.json"),
            "https://user@vault.example/v.json"
        );
        assert_eq!(
            Vault::strip_url_password("https://:secret@vault.example/v.json"),
            "https://vault.example/v.json"
        );
    }

    #[test]
    fn save_published_encrypted_writes_an_unlockable_envelope_with_mode_0644() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("www").join("vault.json");
        let payload = sample_payload();
        save_published_encrypted(&payload, PASSWORD, &path).expect("save encrypted");

        let bytes = std::fs::read(&path).expect("read");
        let raw = String::from_utf8_lossy(&bytes);
        assert!(!raw.contains("gsk-test-key"), "publish leaked a key: {raw}");
        assert!(
            !raw.contains("sk-ant-test-key"),
            "publish leaked a key: {raw}"
        );
        let envelope = Vault::parse_envelope(&bytes).expect("envelope");
        let unlocked = Vault::unlock(&envelope, PASSWORD).expect("unlock");
        assert_eq!(unlocked.payload().credentials, payload.credentials);
        assert_eq!(unlocked.payload().keys, payload.keys);
        assert!(Vault::unlock(&envelope, "wrong password entirely").is_err());
        assert!(
            load_plaintext_vault(&path).expect("load").is_none(),
            "encrypted publish copy must not load as a plaintext source"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode, 0o644, "published vault must stay web-readable");
        }
    }

    #[test]
    fn sync_leaves_an_encrypted_publish_copy_unchanged() {
        struct EnvRestore(Vec<(&'static str, Option<std::ffi::OsString>)>);
        impl Drop for EnvRestore {
            fn drop(&mut self) {
                for (key, value) in self.0.drain(..) {
                    match value {
                        Some(value) => std::env::set_var(key, value),
                        None => std::env::remove_var(key),
                    }
                }
            }
        }

        let _lock = crate::paths::ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = tempfile::tempdir().expect("tempdir");
        let saved = [
            "CLAWDE_HOME",
            "CLAWDE_VAULT_PATH",
            "CLAWDE_VAULT_PUBLISH_PATH",
        ]
        .iter()
        .map(|key| (*key, std::env::var_os(key)))
        .collect();
        let _restore = EnvRestore(saved);
        std::env::set_var("CLAWDE_HOME", home.path());
        std::env::remove_var("CLAWDE_VAULT_PATH");
        std::env::remove_var("CLAWDE_VAULT_PUBLISH_PATH");

        let local_path = default_vault_path();
        let publish_path = publish_vault_path();
        save_payload_plaintext(&sample_payload(), &local_path).expect("save local");
        save_published_encrypted(&sample_payload(), PASSWORD, &publish_path).expect("save publish");
        let publish_before = std::fs::read(&publish_path).expect("read publish");

        let mut updated = sample_payload();
        updated
            .keys
            .insert("nvidia".into(), vec!["nvapi-new-key".into()]);
        let report = sync_existing_plaintext_vaults(&updated, None).expect("sync");
        assert!(report.local_updated);
        assert!(!report.published_updated);
        assert_eq!(
            std::fs::read(&publish_path).expect("read publish"),
            publish_before,
            "sync must not replace an encrypted publish copy with plaintext"
        );
        let local = load_plaintext_vault(&local_path)
            .expect("load local")
            .expect("payload");
        assert!(local.keys.contains_key("nvidia"));
    }

    #[cfg(unix)]
    #[test]
    fn saving_a_vault_leaves_an_existing_parent_directory_mode_unchanged() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let webroot = dir.path().join("www");
        std::fs::create_dir_all(&webroot).unwrap();
        std::fs::set_permissions(&webroot, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = webroot.join("vault.json");
        save_payload_plaintext(&sample_payload(), &path).expect("save");

        let parent_mode = std::fs::metadata(&webroot)
            .expect("parent meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(parent_mode, 0o755, "saving must not chmod a shared parent");
        let file_mode = std::fs::metadata(&path)
            .expect("file meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(file_mode, 0o600, "vault file must stay owner-only");
    }
}
