//! Guest links (spec §6/§8): the "share a URL with friends" surface.
//!
//! A guest link is a password-protected entry point to a dedicated guest chat
//! server. The store persists to `~/.clawde/catchat/links.json`:
//! A read fallback accepts the pre-split `~/.clawde/katban/links.json`
//! location so an existing Cat Chat deployment keeps its links; all subsequent
//! writes go to the Cat Chat namespace.
//! - Passwords are never stored — only a PBKDF2-HMAC-SHA256 hash and salt.
//! - Device tokens (the "remember this device" cookie) are random 256-bit
//!   values stored only as hashes; the plaintext is handed to the browser once.
//! - Failed password attempts are tracked per IP with a lockout window.
//! - Links can expire (default 30 days) and be revoked individually.
//!
//! Full encryption at rest is a later slice. The lockout + per-device tokens
//! keep the store defensible.

use crate::caddy::write_atomic_private;
use crate::http_security::constant_time_eq;
use anyhow::Context;
use rand::RngCore;
use ring::pbkdf2;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

const PASSWORD_HASH_KDF: &str = "pbkdf2-sha256";
const PASSWORD_HASH_ITERATIONS: u32 = 200_000;

pub const STORE_VERSION: u32 = 1;
pub const DEFAULT_EXPIRY_DAYS: u64 = 30;
pub const DEFAULT_MAX_CONCURRENT: usize = 2;
/// Wrong-password attempts allowed on the first strike before the lockout.
pub const MAX_FAILED_ATTEMPTS: u32 = 4;
/// Wrong-password attempts allowed on later strikes before the next lockout.
pub const MAX_FAILED_ATTEMPTS_SUBSEQUENT: u32 = 5;
/// Seconds an IP stays locked out after a strike (3 minutes).
pub const LOCKOUT_SECS: u64 = 180;
/// Lockout strikes before the IP is blocked (4, then 5, then 5).
pub const MAX_STRIKES: u32 = 3;
/// Duration of the block served after the final strike (24 hours). During
/// the block every auth attempt gets the same flat refusal (no countdown);
/// when it lapses the ladder resets fresh.
pub const BLOCK_SECS: u64 = 24 * 3600;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuestLink {
    pub id: String,
    pub name: String,
    pub password_salt: String,
    pub password_hash: String,
    pub created_at: u64,
    /// Unix seconds when the link stops working, or `None` for never.
    pub expires_at: Option<u64>,
    pub revoked: bool,
    /// Concurrent chat slots (guests chatting at once).
    pub max_concurrent: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Device {
    pub token_hash: String,
    pub label: String,
    pub created_at: u64,
    pub last_seen_at: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FailedAttempt {
    pub count: u32,
    /// Unix seconds until the IP may try again.
    pub locked_until: Option<u64>,
    /// How many lockout windows this IP has served (4 -> 5 -> 5 ladder).
    #[serde(default)]
    pub strikes: u32,
    /// Set on the third strike: until this unix second the IP is refused
    /// outright (24 hours). After it lapses the ladder resets fresh.
    #[serde(default)]
    pub blocked_until: Option<u64>,
}

/// What `record_failed_attempt` decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockoutResult {
    /// No lockout yet; the attempt just counts.
    None,
    /// Locked out until this unix time.
    Temporary(u64),
    /// Blocked for BLOCK_SECS; every attempt gets the same flat refusal.
    Blocked,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuestStore {
    pub version: u32,
    #[serde(default)]
    pub links: Vec<GuestLink>,
    /// link_id -> devices
    #[serde(default)]
    pub devices: HashMap<String, Vec<Device>>,
    /// ip -> failed attempts / lockout
    #[serde(default)]
    pub failed_attempts: HashMap<String, FailedAttempt>,
    /// Public subdomain the guest chat is exposed at through caddy (e.g.
    /// `chat.example.com`), set by `catchat expose`.
    #[serde(default)]
    pub public_subdomain: Option<String>,
    /// Port the guest chat server binds on when the always-on unit runs it
    /// (set by `catchat expose --port`). Persisted so a later expose command
    /// regenerates `catchat.service` with the same port — otherwise the unit
    /// drifts back to the default while the caddy block still proxies the
    /// custom port.
    #[serde(default)]
    pub guest_port: Option<u16>,
}

/// Canonical Cat Chat data file. Katban board state never lives here.
pub fn links_path() -> PathBuf {
    crate::config::clawde_home()
        .join("catchat")
        .join("links.json")
}

/// Legacy location used before Cat Chat was split from Katban.
pub fn legacy_links_path() -> PathBuf {
    crate::config::katban_data_dir().join("links.json")
}

/// The file currently used for reads and mtime watching. New deployments use
/// the Cat Chat path; an existing legacy file is read until the first save.
pub fn storage_path() -> PathBuf {
    if links_path().exists() {
        links_path()
    } else {
        legacy_links_path()
    }
}

pub fn load() -> anyhow::Result<GuestStore> {
    let path = storage_path();
    if !path.exists() {
        return Ok(GuestStore::default());
    }
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("failed to read guest links at {}", path.display()))?;
    let store: GuestStore = serde_json::from_str(&text)
        .with_context(|| format!("corrupt guest links at {}", path.display()))?;
    Ok(store)
}

pub fn save(store: &GuestStore) -> anyhow::Result<()> {
    let path = links_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    write_atomic_private(&path, &serde_json::to_string_pretty(store)?)?;
    Ok(())
}

pub(crate) fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub(crate) fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    rand::thread_rng().fill_bytes(&mut buf);
    hex::encode(&buf)
}

fn token_hash(namespace: &str, token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(namespace.as_bytes());
    hasher.update(token.as_bytes());
    hex::encode(hasher.finalize())
}

fn legacy_password_hash(salt: &str, value: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(salt.as_bytes());
    hasher.update(value.as_bytes());
    hex::encode(hasher.finalize())
}

/// PBKDF2-HMAC-SHA256 of a password. Cat Chat's link credentials are stored
/// only as salted hashes; Katban admin credentials use their own module and
/// policy.
pub(crate) fn password_hash(salt: &str, value: &str) -> String {
    let mut output = [0u8; 32];
    let Some(iterations) = NonZeroU32::new(PASSWORD_HASH_ITERATIONS) else {
        return String::new();
    };
    pbkdf2::derive(
        pbkdf2::PBKDF2_HMAC_SHA256,
        iterations,
        salt.as_bytes(),
        value.as_bytes(),
        &mut output,
    );
    format!(
        "{PASSWORD_HASH_KDF}${PASSWORD_HASH_ITERATIONS}${}",
        hex::encode(output)
    )
}

fn verify_password_hash(salt: &str, value: &str, stored: &str) -> bool {
    if stored.starts_with(PASSWORD_HASH_KDF) {
        constant_time_eq(&password_hash(salt, value), stored)
    } else {
        // Pre-PBKDF2 records used one salted SHA-256 round. Keep verifying
        // them so existing guest links survive the upgrade; every new or
        // rotated password is written in the PBKDF2 form.
        constant_time_eq(&legacy_password_hash(salt, value), stored)
    }
}

/// Cat Chat's guest-only wrong-password ladder: 4 wrong -> lock 3 min,
/// then 5 more -> lock 3 min, then 5 more -> a 24-hour block.
pub(crate) fn apply_failed_attempt(entry: &mut FailedAttempt, now: u64) -> LockoutResult {
    // A served 24h block lapses into a fresh ladder (new lives).
    if let Some(until) = entry.blocked_until {
        if now >= until {
            *entry = FailedAttempt::default();
        } else {
            return LockoutResult::Blocked;
        }
    }
    // Clear the counter if a previous lockout has lapsed.
    if let Some(until) = entry.locked_until {
        if now >= until {
            entry.count = 0;
            entry.locked_until = None;
        }
    }
    entry.count += 1;
    let threshold = if entry.strikes == 0 {
        MAX_FAILED_ATTEMPTS
    } else {
        MAX_FAILED_ATTEMPTS_SUBSEQUENT
    };
    if entry.count >= threshold {
        entry.strikes += 1;
        entry.count = 0;
        if entry.strikes >= MAX_STRIKES {
            entry.blocked_until = Some(now + BLOCK_SECS);
            entry.locked_until = None;
            return LockoutResult::Blocked;
        }
        entry.locked_until = Some(now + LOCKOUT_SECS);
        return LockoutResult::Temporary(entry.locked_until.unwrap_or(now));
    }
    LockoutResult::None
}

/// Generate a memorable-enough random guest password (no lookalike chars).
pub fn generate_password() -> String {
    const ALPHABET: &[u8] = b"abcdefghjkmnpqrstuvwxyzABCDEFGHJKMNPQRSTUVWXYZ23456789";
    let mut rng = rand::thread_rng();
    let mut password = String::with_capacity(12);
    for _ in 0..12 {
        let idx = rng.next_u32() as usize % ALPHABET.len();
        password.push(ALPHABET[idx] as char);
    }
    password
}

/// Validate a host-chosen guest password. Only sanity guards apply (the
/// host dictates what friends must remember): non-empty, not all-digit,
/// not a single-character-repeat, not on the top-spray list. There is no
/// minimum length — a short word is the host's choice to make.
pub fn validate_set_password(password: &str) -> Result<(), String> {
    let trimmed = password.trim();
    if trimmed.is_empty() {
        return Err(
            "password cannot be empty (or omit --set to generate a random one)".to_string(),
        );
    }
    let lower = trimmed.to_lowercase();
    if lower.chars().all(|c| c.is_ascii_digit()) {
        return Err("password cannot be all digits".to_string());
    }
    let mut chars = lower.chars();
    if let Some(first) = chars.next() {
        if chars.all(|c| c == first) {
            return Err("password cannot be a single repeated character".to_string());
        }
    }
    // The tiny list bots actually spray against login forms — free guesses,
    // so they are refused even though the lockout would catch the attack.
    const COMMON: &[&str] = &[
        "password",
        "password1",
        "password123",
        "passw0rd",
        "passwort",
        "12345678",
        "123456789",
        "qwertyui",
        "letmein1",
        "iloveyou",
        "catchat1",
        "catchat!",
        "dragon1",
        "monkey12",
        "admin123",
        "welcome1",
        "sunshine",
        "princess",
        "football",
        "baseball",
        "trustno1",
        "master12",
    ];
    if COMMON.contains(&lower.as_str()) {
        return Err(
            "password is on the common-password list — pick something less guessable".to_string(),
        );
    }
    Ok(())
}

/// True when the link is usable right now (not revoked, not expired).
pub fn link_active(link: &GuestLink, now: u64) -> bool {
    !link.revoked && link.expires_at.is_none_or(|expiry| now < expiry)
}

impl GuestStore {
    pub fn link(&self, id: &str) -> Option<&GuestLink> {
        self.links.iter().find(|link| link.id == id)
    }

    pub fn link_mut(&mut self, id: &str) -> Option<&mut GuestLink> {
        self.links.iter_mut().find(|link| link.id == id)
    }

    /// Create a link. `password` is the shared secret the friend types on the
    /// login page; only its hash is stored. Returns the link id.
    pub fn create_link(
        &mut self,
        name: &str,
        password: &str,
        expires_at: Option<u64>,
        max_concurrent: usize,
    ) -> String {
        let id = random_hex(8);
        let salt = random_hex(16);
        let now = now_secs();
        self.links.push(GuestLink {
            id: id.clone(),
            name: name.trim().to_string(),
            password_salt: salt.clone(),
            password_hash: password_hash(&salt, password),
            created_at: now,
            expires_at,
            revoked: false,
            max_concurrent: if max_concurrent == 0 {
                DEFAULT_MAX_CONCURRENT
            } else {
                max_concurrent
            },
        });
        id
    }

    pub fn verify_password(&self, link: &GuestLink, password: &str) -> bool {
        verify_password_hash(&link.password_salt, password, &link.password_hash)
    }

    /// Rotate a link's password: re-salt and re-hash `new_password` in place.
    /// Returns `false` if the link does not exist. Existing device tokens stay
    /// valid (they are authenticated separately from the shared password).
    pub fn set_password(&mut self, id: &str, new_password: &str) -> bool {
        let Some(link) = self.link_mut(id) else {
            return false;
        };
        link.password_salt = random_hex(16);
        link.password_hash = password_hash(&link.password_salt, new_password);
        true
    }

    /// Mint a fresh device token for a link after a successful login.
    /// Returns the plaintext token (shown to the browser once as a cookie);
    /// only the hash is stored. The per-link device list is capped (oldest
    /// dropped) so a long-lived link can't grow links.json without bound.
    pub fn mint_device_token(&mut self, link_id: &str, label: &str) -> Option<String> {
        let token = random_hex(32);
        let now = now_secs();
        let devices = self.devices.entry(link_id.to_string()).or_default();
        devices.push(Device {
            token_hash: token_hash(link_id, &token),
            label: label.to_string(),
            created_at: now,
            last_seen_at: now,
        });
        if devices.len() > crate::catchat::server::MAX_DEVICES_PER_LINK {
            // Tokens are pushed in time order, so the front of the list is
            // always the oldest — drop from there to keep the newest cap.
            let excess = devices.len() - crate::catchat::server::MAX_DEVICES_PER_LINK;
            devices.drain(..excess);
        }
        Some(token)
    }

    pub fn device_valid(&self, link_id: &str, token: &str) -> bool {
        let now = now_secs();
        let token_hash = token_hash(link_id, token);
        self.devices.get(link_id).is_some_and(|devices| {
            devices.iter().any(|device| {
                now.saturating_sub(device.last_seen_at) <= crate::catchat::server::DEVICE_TTL_SECS
                    && constant_time_eq(&device.token_hash, &token_hash)
            })
        })
    }

    pub fn touch_device(&mut self, link_id: &str, token: &str) {
        let token_hash = token_hash(link_id, token);
        if let Some(devices) = self.devices.get_mut(link_id) {
            if let Some(device) = devices
                .iter_mut()
                .find(|device| constant_time_eq(&device.token_hash, &token_hash))
            {
                device.last_seen_at = now_secs();
            }
        }
    }

    pub fn revoke_link(&mut self, id: &str) -> bool {
        let Some(link) = self.link_mut(id) else {
            return false;
        };
        link.revoked = true;
        self.devices.remove(id);
        true
    }

    /// Remove expired, revoked, or missing links and their devices.
    pub fn prune(&mut self, now: u64) {
        let active_ids: Vec<String> = self
            .links
            .iter()
            .filter(|link| link_active(link, now))
            .map(|link| link.id.clone())
            .collect();
        self.links.retain(|link| link_active(link, now));
        self.devices.retain(|id, _| active_ids.contains(id));
    }

    /// Record a wrong Cat Chat password from an IP. The ladder is intentionally
    /// independent from Katban's admin authentication policy.
    pub fn record_failed_attempt(&mut self, ip: &str) -> LockoutResult {
        let now = now_secs();
        let entry = self.failed_attempts.entry(ip.to_string()).or_default();
        apply_failed_attempt(entry, now)
    }

    pub fn locked_until(&self, ip: &str, now: u64) -> Option<u64> {
        self.failed_attempts
            .get(ip)
            .and_then(|attempt| attempt.locked_until)
            .filter(|until| *until > now)
    }

    /// True while the IP is serving its post-ladder 24h block.
    pub fn is_blocked(&self, ip: &str) -> bool {
        self.blocked_until(ip, now_secs()).is_some()
    }

    /// Unix second until which the IP is flatly refused, if it is serving
    /// the 24h post-ladder block right now.
    pub fn blocked_until(&self, ip: &str, now: u64) -> Option<u64> {
        self.failed_attempts
            .get(ip)
            .and_then(|attempt| attempt.blocked_until)
            .filter(|until| *until > now)
    }

    /// Cat Chat admin escape hatch: clear one bucket's failed attempts and
    /// 24-hour block. `catchat unblock <IP>`.
    ///
    /// The key is the *bucket* the failures were filed under, which is not
    /// always the address the operator typed: a loopback client without
    /// `X-Forwarded-For` is filed under `http_security::LOOPBACK_BUCKET`.
    /// Callers resolve an operator's argument with
    /// `http_security::lockout_bucket` first. Returns whether anything was
    /// cleared, so a caller can report a miss instead of claiming success.
    pub fn reset_failed_attempts(&mut self, key: &str) -> bool {
        self.failed_attempts.remove(key).is_some()
    }

    /// Buckets with a live lockout or 24h block, as `(bucket, blocked, until)`
    /// — `blocked` distinguishes the flat 24h refusal from a 3-minute lockout,
    /// and `until` is the unix second it lapses. `status` and `unblock` use it
    /// to name the buckets a client is actually held under.
    pub fn active_lockouts(&self, now: u64) -> Vec<(String, bool, u64)> {
        let mut active: Vec<(String, bool, u64)> = self
            .failed_attempts
            .iter()
            .filter_map(|(bucket, attempt)| {
                if let Some(until) = attempt.blocked_until.filter(|until| *until > now) {
                    return Some((bucket.clone(), true, until));
                }
                attempt
                    .locked_until
                    .filter(|until| *until > now)
                    .map(|until| (bucket.clone(), false, until))
            })
            .collect();
        active.sort();
        active
    }
}

#[cfg(test)]
mod set_password_validation_tests {
    use super::validate_set_password;

    #[test]
    fn accepts_reasonable_simple_passwords() {
        for password in ["fuzzylampcat", "porous-border-9", "copper ferret mows"] {
            assert!(validate_set_password(password).is_ok(), "{password}");
        }
    }

    #[test]
    fn accepts_short_passwords() {
        // No minimum length — the host dictates what friends remember.
        for password in ["cat1", "blue", "fuzzylampcat", "porous-border-9"] {
            assert!(validate_set_password(password).is_ok(), "{password}");
        }
    }

    #[test]
    fn rejects_trivially_sprayed_passwords() {
        for password in ["password", "Password1", "12345678", "qwertyui", "11111111"] {
            assert!(validate_set_password(password).is_err(), "{password}");
        }
    }

    #[test]
    fn rejects_all_digits_and_repeats() {
        assert!(validate_set_password("98765432").is_err());
        assert!(validate_set_password("aaaaaaaa").is_err());
    }

    #[test]
    fn trims_surrounding_whitespace() {
        assert!(validate_set_password("  fuzzylampcat  ").is_ok());
        assert!(validate_set_password("   ").is_err());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn with_home<T>(dir: &std::path::Path, f: impl FnOnce() -> T) -> T {
        let _guard = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let previous = std::env::var("CLAWDE_HOME").ok();
        std::env::set_var("CLAWDE_HOME", dir);
        let result = f();
        match previous {
            Some(value) => std::env::set_var("CLAWDE_HOME", value),
            None => std::env::remove_var("CLAWDE_HOME"),
        }
        result
    }

    #[test]
    fn create_verify_password_and_revoke() {
        let mut store = GuestStore::default();
        let id = store.create_link("friends", "hunter2", None, 3);
        let link = store.link(&id).unwrap();
        assert!(store.verify_password(link, "hunter2"));
        assert!(!store.verify_password(link, "wrong"));
        assert!(link_active(link, now_secs()));
        assert!(store.revoke_link(&id));
        assert!(!link_active(store.link(&id).unwrap(), now_secs()));
        assert!(!store.revoke_link("missing"));
    }

    #[test]
    fn rotate_password_rehashes_and_old_password_fails() {
        let mut store = GuestStore::default();
        let id = store.create_link("friends", "old-pass", None, 2);
        // Device tokens survive a password rotation.
        let token = store.mint_device_token(&id, "phone").unwrap();
        assert!(store.set_password(&id, "new-pass"));
        let link = store.link(&id).unwrap();
        assert!(store.verify_password(link, "new-pass"));
        assert!(!store.verify_password(link, "old-pass"));
        assert!(store.device_valid(&id, &token));
        // Missing link -> false, no crash.
        assert!(!store.set_password("nope", "x"));
    }

    #[test]
    fn expiry_and_prune() {
        let mut store = GuestStore::default();
        let now = now_secs();
        let short = store.create_link("short", "pw", Some(now + 10), 2);
        let never = store.create_link("never", "pw", None, 2);
        let past = store.create_link("past", "pw", Some(now - 1), 2);
        assert!(link_active(store.link(&short).unwrap(), now));
        assert!(link_active(store.link(&never).unwrap(), now));
        assert!(!link_active(store.link(&past).unwrap(), now));
        store.prune(now);
        assert!(store.link(&short).is_some());
        assert!(store.link(&never).is_some());
        assert!(store.link(&past).is_none());
    }

    #[test]
    fn device_list_is_capped_per_link() {
        let mut store = GuestStore::default();
        let id = store.create_link("friends", "pw", None, 2);
        let cap = crate::catchat::server::MAX_DEVICES_PER_LINK;
        for _ in 0..cap + 5 {
            store.mint_device_token(&id, "device");
        }
        let devices = store.devices.get(&id).unwrap();
        assert_eq!(devices.len(), cap);
        // The newest token survives the cap.
        let newest = store.mint_device_token(&id, "device");
        let devices = store.devices.get(&id).unwrap();
        assert_eq!(devices.len(), cap);
        assert!(newest.is_some_and(|token| store.device_valid(&id, &token)));
    }

    #[test]
    fn device_tokens_are_hashed_and_revocable() {
        let mut store = GuestStore::default();
        let id = store.create_link("friends", "pw", None, 2);
        let token = store.mint_device_token(&id, "phone").unwrap();
        assert!(store.device_valid(&id, &token));
        assert!(!store.device_valid(&id, "forged"));
        // The plaintext token never appears in the store.
        let serialized = serde_json::to_string(&store).unwrap();
        assert!(!serialized.contains(&token));
        store.revoke_link(&id);
        assert!(!store.device_valid(&id, &token));
    }

    #[test]
    fn expired_device_tokens_are_rejected() {
        let mut store = GuestStore::default();
        let id = store.create_link("friends", "pw", None, 2);
        let old_token = store.mint_device_token(&id, "old-phone").unwrap();
        let fresh_token = store.mint_device_token(&id, "new-phone").unwrap();
        let expired_at = now_secs()
            .saturating_sub(crate::catchat::server::DEVICE_TTL_SECS)
            .saturating_sub(1);
        if let Some(device) = store
            .devices
            .get_mut(&id)
            .and_then(|devices| devices.first_mut())
        {
            device.last_seen_at = expired_at;
        }
        assert!(!store.device_valid(&id, &old_token));
        assert!(store.device_valid(&id, &fresh_token));
    }

    #[test]
    fn legacy_password_hash_still_verifies_but_new_hash_is_pbkdf2() {
        let mut store = GuestStore::default();
        let id = store.create_link("friends", "new-pass", None, 2);
        let link = store.link(&id).unwrap();
        assert!(link.password_hash.starts_with(PASSWORD_HASH_KDF));
        assert!(store.verify_password(link, "new-pass"));
        assert!(!store.verify_password(link, "wrong-pass"));
        let legacy_salt = link.password_salt.clone();
        let legacy_hash = legacy_password_hash(&legacy_salt, "old-pass");
        let link = store.link_mut(&id).unwrap();
        link.password_salt = legacy_salt;
        link.password_hash = legacy_hash;
        let link = store.link(&id).unwrap();
        assert!(store.verify_password(link, "old-pass"));
        assert!(!store.verify_password(link, "wrong-pass"));
    }

    fn lapse(store: &mut GuestStore, ip: &str) {
        // Simulate a lockout expiring so the ladder advances without sleeping.
        if let Some(entry) = store.failed_attempts.get_mut(ip) {
            entry.locked_until = None;
            entry.count = 0;
        }
    }

    #[test]
    fn lockout_ladder_4_then_5_then_5_then_24h_block() {
        let mut store = GuestStore::default();
        let ip = "203.0.113.7";

        // Strike 1: 4 wrong attempts -> 3-minute lock.
        let mut result = LockoutResult::None;
        for _ in 0..MAX_FAILED_ATTEMPTS {
            result = store.record_failed_attempt(ip);
        }
        let LockoutResult::Temporary(until) = result else {
            panic!("fourth attempt should lock out, got {result:?}");
        };
        assert_eq!(store.locked_until(ip, now_secs()), Some(until));
        assert_eq!(until, now_secs() + LOCKOUT_SECS);

        // Lock lapses; 5 more wrong attempts -> second 3-minute lock.
        lapse(&mut store, ip);
        for _ in 0..MAX_FAILED_ATTEMPTS_SUBSEQUENT {
            result = store.record_failed_attempt(ip);
        }
        let LockoutResult::Temporary(until2) = result else {
            panic!("third subsequent attempt should lock again, got {result:?}");
        };
        assert_eq!(until2, now_secs() + LOCKOUT_SECS);

        // Lock lapses; 5 more wrong attempts -> 24h block (épée de Damoclès).
        lapse(&mut store, ip);
        for _ in 0..MAX_FAILED_ATTEMPTS_SUBSEQUENT {
            result = store.record_failed_attempt(ip);
        }
        assert_eq!(result, LockoutResult::Blocked);
        assert!(store.is_blocked(ip));
        assert!(store.locked_until(ip, now_secs()).is_none());

        // While the block is served, every attempt is flatly refused.
        assert_eq!(store.record_failed_attempt(ip), LockoutResult::Blocked);

        // Admin escape hatch clears everything.
        store.reset_failed_attempts(ip);
        assert!(!store.is_blocked(ip));
    }

    #[test]
    fn block_lapses_into_a_fresh_ladder() {
        let mut store = GuestStore::default();
        let ip = "192.0.2.44";

        // Serve the full ladder into the 24h block.
        for _ in 0..MAX_FAILED_ATTEMPTS {
            store.record_failed_attempt(ip);
        }
        lapse(&mut store, ip);
        for _ in 0..MAX_FAILED_ATTEMPTS_SUBSEQUENT {
            store.record_failed_attempt(ip);
        }
        lapse(&mut store, ip);
        let mut result = LockoutResult::None;
        for _ in 0..MAX_FAILED_ATTEMPTS_SUBSEQUENT {
            result = store.record_failed_attempt(ip);
        }
        assert_eq!(result, LockoutResult::Blocked);
        assert!(store.is_blocked(ip));

        // Once the block lapses the ladder is fresh again: the IP gets its
        // lives back (4 wrong attempts before the first lockout).
        let entry = store.failed_attempts.get_mut(ip).unwrap();
        entry.blocked_until = Some(now_secs());
        assert!(!store.is_blocked(ip));
        let mut result = LockoutResult::None;
        for _ in 0..MAX_FAILED_ATTEMPTS {
            result = store.record_failed_attempt(ip);
        }
        assert!(matches!(result, LockoutResult::Temporary(_)));
    }

    #[test]
    fn one_strike_does_not_escalate_the_threshold() {
        let mut store = GuestStore::default();
        let ip = "198.51.100.9";
        for _ in 0..MAX_FAILED_ATTEMPTS {
            store.record_failed_attempt(ip);
        }
        // A single wrong attempt after the lock lapses stays under the 5
        // needed for the second strike.
        lapse(&mut store, ip);
        for _ in 0..MAX_FAILED_ATTEMPTS_SUBSEQUENT - 1 {
            assert_eq!(store.record_failed_attempt(ip), LockoutResult::None);
        }
        assert_eq!(
            store.record_failed_attempt(ip),
            LockoutResult::Temporary(now_secs() + LOCKOUT_SECS)
        );
    }

    #[test]
    fn save_and_load_round_trips() {
        let tmp = tempdir().unwrap();
        with_home(tmp.path(), || {
            let mut store = GuestStore::default();
            let id = store.create_link("friends", "pw", None, 2);
            let token = store.mint_device_token(&id, "phone").unwrap();
            save(&store).unwrap();
            let loaded = load().unwrap();
            assert!(loaded.link(&id).is_some());
            assert!(loaded.device_valid(&id, &token));
        });
    }

    #[test]
    fn passwords_never_stored_in_plaintext() {
        let mut store = GuestStore::default();
        store.create_link("friends", "hunter2-secret", None, 2);
        let serialized = serde_json::to_string(&store).unwrap();
        assert!(!serialized.contains("hunter2-secret"));
        assert!(serialized.contains("passwordHash"));
    }

    /// The bug this locks down: `unblock 127.0.0.1` removed the literal
    /// argument, but the ladder had filed the local client under
    /// `LOOPBACK_BUCKET`, so the command reported success while the client
    /// stayed locked out for the full window.
    #[test]
    fn unblock_clears_the_bucket_a_loopback_client_is_filed_under() {
        let mut store = GuestStore::default();
        let bucket = crate::http_security::client_ip(&axum::http::HeaderMap::new(), None);
        assert_eq!(bucket, crate::http_security::LOOPBACK_BUCKET);
        for _ in 0..MAX_FAILED_ATTEMPTS {
            store.record_failed_attempt(&bucket);
        }
        let now = now_secs();
        assert!(store.locked_until(&bucket, now).is_some());
        assert_eq!(store.active_lockouts(now).len(), 1);

        // Exactly what an operator types, resolved the way the CLI/TUI do it.
        let resolved = crate::http_security::lockout_bucket("127.0.0.1");
        assert_eq!(resolved, bucket);
        assert!(store.reset_failed_attempts(&resolved));
        assert!(store.locked_until(&bucket, now_secs()).is_none());
        assert!(store.active_lockouts(now_secs()).is_empty());

        // Clearing again reports the miss rather than claiming a second clear.
        assert!(!store.reset_failed_attempts(&resolved));
    }

    /// The 24h block is the same bucket, so `unblock` has to clear it too —
    /// otherwise a guest serving the third strike can never be let back in.
    #[test]
    fn unblock_also_clears_the_24h_block() {
        let mut store = GuestStore::default();
        let bucket = "203.0.113.9";
        let mut blocked = false;
        for _ in 0..(MAX_FAILED_ATTEMPTS + 2 * MAX_FAILED_ATTEMPTS_SUBSEQUENT) {
            if store.record_failed_attempt(bucket) == LockoutResult::Blocked {
                blocked = true;
                break;
            }
        }
        assert!(blocked, "nine failures should reach the 24h block");
        let now = now_secs();
        assert!(store.blocked_until(bucket, now).is_some());
        assert!(store.reset_failed_attempts(bucket));
        assert!(store.blocked_until(bucket, now_secs()).is_none());
        assert!(store.active_lockouts(now_secs()).is_empty());
    }

    #[test]
    fn generated_passwords_are_unique_and_usable() {
        let a = generate_password();
        let b = generate_password();
        assert_ne!(a, b);
        assert_eq!(a.len(), 12);
        // The alphabet excludes lookalikes.
        for ch in a.chars() {
            assert!(!"0O1lI".contains(ch));
        }
    }
}
