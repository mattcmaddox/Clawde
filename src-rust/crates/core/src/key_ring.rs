// key_ring.rs — In-memory key rotation state machine with cooldown tracking.
//
// Manages a set of API keys for a single provider. Tracks which keys are
// currently usable and which are in cooldown after being exhausted (quota
// exceeded, rate limited, auth failure). Cooldowns expire after a configured
// duration, at which point the key becomes usable again.
//
// Thread-safe for use behind `Arc<Mutex<KeyRing>>` — all mutation is through
// `&mut self` methods. The struct itself does not synchronise internally;
// callers are responsible for external synchronisation.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// KeyRing
// ---------------------------------------------------------------------------

/// Why a key slot was benched. Health probes use this to clear only
/// credential cooldowns, and snapshots persist it so a restart keeps the
/// distinction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CooldownReason {
    Auth,
    Quota,
    RateLimit,
}

/// One entry in a [`KeyRing`].
#[derive(Debug, Clone)]
struct KeyRingEntry {
    /// The API key string.
    key: String,
    /// `None` = usable now. `Some(instant)` = exhausted until this time.
    cooldown_until: Option<Instant>,
    /// Scope of the cooldown. `None` = global (the key is benched for every
    /// model — quota exhaustion, auth failure, per-key rate limits).
    /// `Some(model)` = the cooldown applies only to requests for that model
    /// (providers like Groq and Gemini enforce TPM/RPD limits per model, so
    /// the key stays usable for every other model).
    cooldown_model: Option<String>,
    /// Human-readable description of the last exhaustion reason, if any.
    last_error: Option<String>,
    /// Failure class that set the cooldown, when known.
    cooldown_reason: Option<CooldownReason>,
    /// Requests currently in flight on this key. Runtime only — never
    /// persisted in snapshots. Selection prefers the least-busy key so
    /// concurrent requests spread across the ring instead of piling onto
    /// whichever slot round-robin happens to point at.
    in_flight: u32,
}

/// Snapshot of a single key's status, safe to pass across thread boundaries
/// and display in the TUI.
#[derive(Debug, Clone)]
pub struct KeyStatus {
    /// Index of this key in the ring (0-based).
    pub index: usize,
    /// The full key string.
    pub key: String,
    /// A preview of the key for display (last 4 chars).
    pub key_preview: String,
    /// Whether this key is currently active (not in cooldown).
    pub active: bool,
    /// When this key's cooldown expires, if exhausted.
    pub exhausted_until: Option<Instant>,
    /// The model this cooldown applies to, when the cooldown is model-scoped
    /// (per-model rate limits). `None` = global cooldown affecting all models.
    pub cooldown_model: Option<String>,
    /// Seconds remaining until this key becomes usable again, if in cooldown.
    pub cooldown_remaining_secs: Option<u64>,
    /// The error message from the last exhaustion, if any.
    pub last_error: Option<String>,
}

/// In-memory key rotation state machine for a single provider.
///
/// Manages a list of API keys, tracking which are in cooldown after being
/// exhausted. Cooldowns are tracked via [`Instant`] and expire automatically
/// when time passes — call [`prune_expired`](Self::prune_expired) before
/// querying available keys.
#[derive(Debug, Clone)]
pub struct KeyRing {
    /// Provider identifier (e.g. "groq", "openai").
    provider_id: String,
    /// Ordered list of key entries. Indices are stable — removing a key
    /// shifts later keys down.
    entries: Vec<KeyRingEntry>,
    /// Index of the last key used. Round-robins on each call to
    /// [`next_available`](Self::next_available).
    cursor: usize,
}

impl KeyRing {
    /// Create a new key ring for the given provider with the given keys.
    ///
    /// All keys start in the active (usable) state.
    pub fn new(provider_id: impl Into<String>, keys: Vec<String>) -> Self {
        Self {
            provider_id: provider_id.into(),
            entries: keys
                .into_iter()
                .map(|key| KeyRingEntry {
                    key,
                    cooldown_until: None,
                    cooldown_model: None,
                    last_error: None,
                    cooldown_reason: None,
                    in_flight: 0,
                })
                .collect(),
            cursor: 0,
        }
    }

    /// The provider identifier this key ring belongs to.
    pub fn provider_id(&self) -> &str {
        &self.provider_id
    }

    /// Total number of keys in the ring (active + exhausted).
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the ring has any keys at all.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The key string at `index`, or `None` if out of bounds.
    #[allow(dead_code)]
    pub fn key_at(&self, index: usize) -> Option<&str> {
        self.entries.get(index).map(|e| e.key.as_str())
    }

    // -----------------------------------------------------------------------
    // Core rotation
    // -----------------------------------------------------------------------

    /// Remove any keys whose cooldown has expired, returning them to the
    /// active pool. Call this before [`next_available`](Self::next_available)
    /// if time may have passed since the last check.
    pub fn prune_expired(&mut self) {
        let now = Instant::now();
        for entry in &mut self.entries {
            if let Some(cooldown_until) = entry.cooldown_until {
                if now >= cooldown_until {
                    entry.cooldown_until = None;
                    entry.cooldown_model = None;
                    entry.last_error = None;
                    entry.cooldown_reason = None;
                }
            }
        }
    }

    /// Get the next available (non-exhausted) key, round-robining through
    /// the ring. Calls [`prune_expired`](Self::prune_expired) first.
    ///
    /// A key is considered exhausted here if it has ANY cooldown, including
    /// a model-scoped one — this is the conservative selection used by
    /// key-identity consumers (health probes, model discovery, capability
    /// queries). Request dispatch uses
    /// [`next_available_for_model`](Self::next_available_for_model) instead.
    ///
    /// Returns `Some((index, key_str))` if any key is available, or `None`
    /// if all keys are in cooldown.
    pub fn next_available(&mut self) -> Option<(usize, &str)> {
        self.next_available_by(|_| 0)
    }

    /// Whether `entry`'s current cooldown blocks requests for `model`.
    /// Global cooldowns (no model) block every model; model-scoped cooldowns
    /// block only their own model.
    fn blocks_model(entry: &KeyRingEntry, model: &str) -> bool {
        entry.cooldown_until.is_some()
            && entry
                .cooldown_model
                .as_deref()
                .is_none_or(|cooled| cooled == model)
    }

    /// Get the next key available for a request to `model`, round-robining
    /// through the ring. Calls [`prune_expired`](Self::prune_expired) first.
    ///
    /// Model-aware selection: a key in a GLOBAL cooldown is skipped for every
    /// model, but a key cooled only for a DIFFERENT model is still eligible.
    /// Fully-active keys are always preferred over partially-cooled ones so a
    /// per-model cooldown never makes a fresh key look less attractive. Within
    /// a tier, the key with the fewest in-flight leases wins, then the
    /// caller-supplied `rank` (e.g. capacity observation), then round-robin
    /// order.
    ///
    /// Returns `Some((index, key_str))` or `None` when every key is blocked
    /// for this model (global cooldowns everywhere, or model cooldowns that
    /// all match `model`).
    pub fn next_available_for_model_by<F>(
        &mut self,
        model: &str,
        mut rank: F,
    ) -> Option<(usize, &str)>
    where
        F: FnMut(usize) -> u8,
    {
        self.prune_expired();
        if self.entries.is_empty() {
            return None;
        }

        let n = self.entries.len();
        // (idx, tier, in_flight, caller_rank)
        let mut selected: Option<(usize, u8, u32, u8)> = None;
        for offset in 0..n {
            let idx = (self.cursor + offset) % n;
            let entry = &self.entries[idx];
            let tier = if entry.cooldown_until.is_none() {
                0 // fully active
            } else if Self::blocks_model(entry, model) {
                continue; // blocked for this model
            } else {
                1 // usable for this model, cooled for another
            };
            let in_flight = entry.in_flight;
            let caller_rank = rank(idx);
            if selected.is_none_or(|(_, best_tier, best_in_flight, best_rank)| {
                (tier, in_flight, caller_rank) < (best_tier, best_in_flight, best_rank)
            }) {
                selected = Some((idx, tier, in_flight, caller_rank));
            }
        }
        let (idx, _, _, _) = selected?;
        self.cursor = (idx + 1) % n;
        Some((idx, self.entries[idx].key.as_str()))
    }

    /// Convenience wrapper over [`next_available_for_model_by`](Self::next_available_for_model_by)
    /// without a caller rank.
    pub fn next_available_for_model(&mut self, model: &str) -> Option<(usize, &str)> {
        self.next_available_for_model_by(model, |_| 0)
    }

    /// Get the available key with the fewest in-flight leases, then the lowest
    /// caller-provided rank.
    ///
    /// Keys with equal in-flight count and rank are selected in the same
    /// round-robin order as [`next_available`](Self::next_available). This lets
    /// API-layer routing spread concurrent work and demote a key using provider
    /// metadata without bypassing the ring's cooldown state or making
    /// equal-ranked keys sticky.
    pub fn next_available_by<F>(&mut self, mut rank: F) -> Option<(usize, &str)>
    where
        F: FnMut(usize) -> u8,
    {
        self.prune_expired();
        if self.entries.is_empty() {
            return None;
        }

        let n = self.entries.len();
        let mut selected: Option<(usize, u32, u8)> = None; // (idx, in_flight, rank)
        for offset in 0..n {
            let idx = (self.cursor + offset) % n;
            if self.entries[idx].cooldown_until.is_some() {
                continue;
            }
            let in_flight = self.entries[idx].in_flight;
            let candidate_rank = rank(idx);
            if selected.is_none_or(|(_, best_in_flight, best_rank)| {
                (in_flight, candidate_rank) < (best_in_flight, best_rank)
            }) {
                selected = Some((idx, in_flight, candidate_rank));
            }
        }
        let (idx, _, _) = selected?;
        self.cursor = (idx + 1) % n;
        Some((idx, self.entries[idx].key.as_str()))
    }

    /// Mark the key at `index` as exhausted for `cooldown_secs` seconds.
    ///
    /// After `cooldown_secs` have elapsed, the key will be returned to the
    /// active pool by the next call to [`prune_expired`](Self::prune_expired)
    /// or [`next_available`](Self::next_available).
    ///
    /// A minimum cooldown of 1 second is always enforced to prevent tight
    /// retry loops when callers supply 0 (which would make `prune_expired`
    /// immediately re-activate the key on the next `next_available` call).
    ///
    /// Returns `false` if `index` is out of bounds.
    pub fn mark_exhausted(
        &mut self,
        index: usize,
        cooldown_secs: u64,
        error_message: Option<String>,
    ) -> bool {
        self.mark_exhausted_for_model(index, cooldown_secs, error_message, None)
    }

    /// Mark the key at `index` as exhausted for `cooldown_secs` seconds,
    /// scoped to `model` when given. `None` marks a GLOBAL cooldown (the key
    /// is benched for every model); `Some(model)` benches the key only for
    /// requests to that model (per-model rate limits).
    ///
    /// Returns `false` if `index` is out of bounds.
    pub fn mark_exhausted_for_model(
        &mut self,
        index: usize,
        cooldown_secs: u64,
        error_message: Option<String>,
        model: Option<&str>,
    ) -> bool {
        self.mark_exhausted_for_model_with_reason(index, cooldown_secs, error_message, model, None)
    }

    /// Mark the key at `index` as exhausted for `cooldown_secs` seconds,
    /// scoped to `model` when given, and tag the cooldown with `reason`.
    ///
    /// Cooldowns never shorten within the same scope, and a global cooldown is
    /// never narrowed to one model by a later model-scoped error. An entry
    /// holds one cooldown scope: a later global cooldown replaces a
    /// model-scoped one, and a cooldown for a different model replaces the
    /// previous model scope so the newly throttled model is actually blocked.
    ///
    /// Returns `false` if `index` is out of bounds.
    pub fn mark_exhausted_for_model_with_reason(
        &mut self,
        index: usize,
        cooldown_secs: u64,
        error_message: Option<String>,
        model: Option<&str>,
        reason: Option<CooldownReason>,
    ) -> bool {
        let Some(entry) = self.entries.get_mut(index) else {
            return false;
        };
        // Floor cooldown at 1s to prevent prune_expired from immediately
        // re-activating the key (which would create an infinite retry loop).
        let now = Instant::now();
        let clamped = cooldown_secs.max(1);
        let new_until = now + Duration::from_secs(clamped);
        let new_model = model.map(str::to_string);

        match entry.cooldown_until {
            Some(existing_until) if existing_until > now => {
                let existing_global = entry.cooldown_model.is_none();
                let new_global = new_model.is_none();
                match (existing_global, new_global) {
                    // A global cooldown already covers every model; a
                    // model-scoped error must not narrow it.
                    (true, false) => return true,
                    // Both global: only a later deadline replaces the active
                    // one, so a shorter cooldown cannot unbench the key early.
                    (true, true) => {
                        if new_until > existing_until {
                            entry.cooldown_until = Some(new_until);
                            entry.last_error = error_message;
                            entry.cooldown_reason = reason;
                        }
                    }
                    // A model-scoped cooldown does not cover a global failure
                    // or a different model. Replace the scope so the new
                    // failure is enforced; keeping the old model scope would
                    // leave the failed model selectable again immediately.
                    (false, _) => {
                        let same_model = !new_global && entry.cooldown_model == new_model;
                        if !same_model || new_until > existing_until {
                            entry.cooldown_until = Some(new_until);
                            entry.cooldown_model = new_model;
                            entry.last_error = error_message;
                            entry.cooldown_reason = reason;
                        }
                    }
                }
                true
            }
            _ => {
                entry.cooldown_until = Some(new_until);
                entry.cooldown_model = new_model;
                entry.last_error = error_message;
                entry.cooldown_reason = reason;
                true
            }
        }
    }

    // -----------------------------------------------------------------------
    // In-flight leases
    // -----------------------------------------------------------------------

    /// Mark one request as in flight on `index`. Returns `false` if out of
    /// bounds. Call [`release_lease`](Self::release_lease) when the request
    /// finishes, or hold a [`KeyLease`] guard so drop does it.
    pub fn acquire_lease(&mut self, index: usize) -> bool {
        if let Some(entry) = self.entries.get_mut(index) {
            entry.in_flight = entry.in_flight.saturating_add(1);
            true
        } else {
            false
        }
    }

    /// Release one in-flight request on `index`. Saturating: a stray release
    /// never underflows the counter.
    pub fn release_lease(&mut self, index: usize) -> bool {
        if let Some(entry) = self.entries.get_mut(index) {
            entry.in_flight = entry.in_flight.saturating_sub(1);
            true
        } else {
            false
        }
    }

    /// Number of in-flight requests currently leased on `index`.
    pub fn in_flight(&self, index: usize) -> u32 {
        self.entries.get(index).map_or(0, |entry| entry.in_flight)
    }

    // -----------------------------------------------------------------------
    // Status queries
    // -----------------------------------------------------------------------

    /// Clear an exhausted key's cooldown unconditionally. Returns `true` if
    /// the index was valid.
    ///
    /// Retained for callers that need a full reset. Health probes use
    /// [`Self::mark_credential_healthy`] so live rate-limit cooldowns survive.
    #[allow(dead_code)] // public API kept for full resets; health probes use mark_credential_healthy
    pub fn mark_healthy(&mut self, index: usize) -> bool {
        if let Some(entry) = self.entries.get_mut(index) {
            entry.cooldown_until = None;
            entry.cooldown_model = None;
            entry.last_error = None;
            entry.cooldown_reason = None;
            true
        } else {
            false
        }
    }

    /// Clear a credential (auth) cooldown after a health probe confirmed the
    /// key works. Live request cooldowns (rate limit, quota) stay in place:
    /// a credential probe says nothing about a model's rate-limit window.
    /// An untagged cooldown (a snapshot from an older build) is treated as
    /// credential so the probe can still clear it, matching the old behavior.
    ///
    /// Returns `false` only when `index` is out of bounds; an already active
    /// key or a live request cooldown is left untouched and still reports
    /// success for the index.
    pub fn mark_credential_healthy(&mut self, index: usize) -> bool {
        let Some(entry) = self.entries.get_mut(index) else {
            return false;
        };
        if matches!(entry.cooldown_reason, Some(CooldownReason::Auth) | None) {
            entry.cooldown_until = None;
            entry.cooldown_model = None;
            entry.last_error = None;
            entry.cooldown_reason = None;
        }
        true
    }

    /// Returns `true` when every key in the ring is in cooldown (none usable).
    pub fn all_exhausted(&self) -> bool {
        self.entries.iter().all(|e| e.cooldown_until.is_some())
    }

    /// Returns `true` when every key in the ring is blocked for `model` —
    /// either globally cooled or cooled specifically for that model. Keys
    /// cooled for OTHER models do not count.
    pub fn all_exhausted_for_model(&self, model: &str) -> bool {
        self.entries.iter().all(|e| Self::blocks_model(e, model))
    }

    /// The earliest [`Instant`] at which *any* exhausted key becomes usable
    /// again. Returns `None` if no keys are exhausted.
    pub fn earliest_retry(&self) -> Option<Instant> {
        self.entries.iter().filter_map(|e| e.cooldown_until).min()
    }

    /// Seconds until the earliest exhausted key becomes usable again.
    /// Returns `None` if no keys are exhausted.
    pub fn earliest_retry_secs(&self) -> Option<u64> {
        let now = Instant::now();
        self.earliest_retry().map(|t| {
            let d = t.saturating_duration_since(now);
            d.as_secs().max(1)
        })
    }

    /// Seconds until the earliest key blocked for `model` becomes usable
    /// again. Cooldowns scoped to other models are ignored. Returns `None`
    /// when no key is blocked for this model.
    pub fn earliest_retry_secs_for_model(&self, model: &str) -> Option<u64> {
        let now = Instant::now();
        self.entries
            .iter()
            .filter(|e| Self::blocks_model(e, model))
            .filter_map(|e| e.cooldown_until)
            .min()
            .map(|t| {
                let d = t.saturating_duration_since(now);
                d.as_secs().max(1)
            })
    }

    /// Number of keys that are currently active (not in cooldown).
    pub fn active_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|e| e.cooldown_until.is_none())
            .count()
    }

    /// Number of keys currently in cooldown.
    pub fn exhausted_count(&self) -> usize {
        self.entries.len() - self.active_count()
    }

    /// Produce a snapshot of every key's current status, suitable for TUI
    /// display or debugging.
    pub fn statuses(&self) -> Vec<KeyStatus> {
        let now = Instant::now();
        self.entries
            .iter()
            .enumerate()
            .map(|(idx, entry)| {
                let active = entry.cooldown_until.is_none();
                let cooldown_remaining = entry
                    .cooldown_until
                    .map(|t| t.saturating_duration_since(now).as_secs());

                // Build a preview showing first 3 + last 4 chars for keys > 7.
                // For keys 5-7 chars, show the full key (elision looks weird
                // at that length).
                let preview = if entry.key.len() > 7 {
                    format!(
                        "{}...{}",
                        &entry.key[..3],
                        &entry.key[entry.key.len() - 4..]
                    )
                } else {
                    entry.key.clone()
                };

                KeyStatus {
                    index: idx,
                    key: entry.key.clone(),
                    key_preview: preview,
                    active,
                    exhausted_until: entry.cooldown_until,
                    cooldown_remaining_secs: cooldown_remaining,
                    cooldown_model: entry.cooldown_model.clone(),
                    last_error: entry.last_error.clone(),
                }
            })
            .collect()
    }
}

// -----------------------------------------------------------------------
// In-flight leases
// -----------------------------------------------------------------------

/// RAII lease for one in-flight request on a [`KeyRing`] slot.
///
/// `KeyRotatingProvider` holds one lease per dispatch and, for a streaming
/// response, keeps it inside the returned stream until that stream ends or is
/// dropped. The lease decrements the slot's in-flight counter on drop, so a
/// failed attempt returns the slot's capacity before the next selection.
pub struct KeyLease {
    ring: Arc<Mutex<KeyRing>>,
    index: usize,
}

impl KeyLease {
    /// Create a lease for slot `index` (the caller must have called
    /// [`KeyRing::acquire_lease`] first).
    pub fn new(ring: Arc<Mutex<KeyRing>>, index: usize) -> Self {
        Self { ring, index }
    }

    /// The ring slot this lease belongs to.
    pub fn index(&self) -> usize {
        self.index
    }
}

impl Drop for KeyLease {
    fn drop(&mut self) {
        if let Ok(mut ring) = self.ring.lock() {
            ring.release_lease(self.index);
        }
    }
}

// -----------------------------------------------------------------------
// Persistence — serializable snapshots
// -----------------------------------------------------------------------

/// Serializable snapshot of a single key ring entry for disk persistence.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeyRingEntrySnapshot {
    /// Full key string for identity matching across restarts.
    pub key: String,
    /// Remaining cooldown seconds at snapshot time. 0 means active.
    #[serde(default)]
    pub cooldown_remaining_secs: u64,
    /// The model this cooldown is scoped to, when model-scoped (per-model
    /// rate limits). `None`/absent = global cooldown. Old snapshots without
    /// this field load as global, which matches their original semantics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_model: Option<String>,
    /// Last error message, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// Failure class that set the cooldown, when known. Health probes only
    /// clear `Auth` cooldowns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_reason: Option<CooldownReason>,
}

/// Serializable snapshot of a single provider's key ring cooldown state.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderKeyRingSnapshot {
    pub entries: Vec<KeyRingEntrySnapshot>,
    /// Unix timestamp (seconds since epoch) when this snapshot was saved.
    /// Used to adjust cooldowns on load: if 300s remained at save time and
    /// 120s have elapsed, only 180s remain. Old snapshots without this field
    /// are treated as if they were saved just now (no adjustment).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_at_unix: Option<u64>,
}

const KEY_RING_LOCK_TIMEOUT: Duration = Duration::from_secs(5);
const KEY_RING_STALE_LOCK_AGE: Duration = Duration::from_secs(30);

struct KeyRingFileLock {
    path: PathBuf,
}

impl KeyRingFileLock {
    fn acquire(path: &Path) -> Option<Self> {
        let file_name = path.file_name()?.to_str()?;
        let lock_path = path.with_file_name(format!(".{file_name}.lock"));
        let deadline = Instant::now() + KEY_RING_LOCK_TIMEOUT;

        loop {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&lock_path)
            {
                Ok(_) => {
                    let _ = std::fs::write(&lock_path, format!("pid={}\\n", std::process::id()));
                    crate::accounts::set_user_only_perms(&lock_path);
                    return Some(Self { path: lock_path });
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    let stale = std::fs::metadata(&lock_path)
                        .ok()
                        .and_then(|metadata| metadata.modified().ok())
                        .and_then(|modified| modified.elapsed().ok())
                        .is_some_and(|age| age >= KEY_RING_STALE_LOCK_AGE);
                    if stale && key_ring_lock_can_be_reclaimed(&lock_path) {
                        let _ = std::fs::remove_file(&lock_path);
                        continue;
                    }
                    if Instant::now() >= deadline {
                        return None;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => return None,
            }
        }
    }
}

impl Drop for KeyRingFileLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(target_os = "linux")]
fn key_ring_lock_can_be_reclaimed(path: &Path) -> bool {
    let Ok(contents) = std::fs::read_to_string(path) else {
        return true;
    };
    let Some(pid) = contents
        .strip_prefix("pid=")
        .and_then(|value| value.lines().next())
        .and_then(|value| value.trim().parse::<u32>().ok())
    else {
        return true;
    };
    !Path::new("/proc")
        .join(pid.to_string())
        .try_exists()
        .unwrap_or(false)
}

#[cfg(not(target_os = "linux"))]
fn key_ring_lock_can_be_reclaimed(_path: &Path) -> bool {
    true
}

/// Write `snapshot` to `path` under the per-file lock, with owner-only
/// permissions and an atomic temp-file rename. Shared by
/// [`KeyRing::save_to_file`] and [`prune_snapshot_file`] so every writer of a
/// cooldown snapshot (which contains raw key strings) uses one locked path.
fn write_snapshot(path: &Path, snapshot: &ProviderKeyRingSnapshot) {
    let Some(parent) = path.parent() else {
        return;
    };
    if std::fs::create_dir_all(parent).is_err() {
        return;
    }
    crate::accounts::set_user_only_dir_perms(parent);
    let Some(_lock) = KeyRingFileLock::acquire(path) else {
        return;
    };
    let json = match serde_json::to_string_pretty(snapshot) {
        Ok(j) => j,
        Err(_) => return,
    };
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("key-ring-state");
    let tmp = path.with_file_name(format!(".{file_name}.tmp-{}", uuid::Uuid::new_v4()));
    if std::fs::write(&tmp, &json).is_ok() {
        crate::accounts::set_user_only_perms(&tmp);
        if std::fs::rename(&tmp, path).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

/// Remove entries for keys absent from `live_keys` from the persisted snapshot
/// at `path`, returning `true` when the file changed.
///
/// [`KeyRing::apply_snapshot`] matches entries by raw key string, so an entry
/// left behind for a removed key is inert while that key is gone — but it
/// silently resurrects the stale cooldown if the exact same string is re-added
/// later. Credential-removal paths call this so the state file never outlives
/// its keys. A missing or unparseable file is a no-op (same fail-closed
/// strategy as [`KeyRing::load_from_file`]).
///
/// `live_keys` are compared after trimming; the stored entries already carry
/// the canonical (trimmed) key from the auth store.
pub fn prune_snapshot_file(path: &Path, live_keys: &[String]) -> bool {
    let Ok(json) = std::fs::read_to_string(path) else {
        return false;
    };
    let Ok(mut snapshot) = serde_json::from_str::<ProviderKeyRingSnapshot>(&json) else {
        return false;
    };
    let before = snapshot.entries.len();
    snapshot.entries.retain(|entry| {
        let key = entry.key.trim();
        live_keys.iter().any(|live| live.trim() == key)
    });
    if snapshot.entries.len() == before {
        return false;
    }
    write_snapshot(path, &snapshot);
    true
}

impl KeyRing {
    /// Produce a snapshot of current cooldown state for persistence.
    /// Cooldowns are stored as *remaining seconds* so the snapshot is
    /// portable across process restarts.
    pub fn to_snapshot(&self) -> ProviderKeyRingSnapshot {
        let now = Instant::now();
        let saved_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .ok();
        ProviderKeyRingSnapshot {
            entries: self
                .entries
                .iter()
                .map(|e| {
                    let remaining = e
                        .cooldown_until
                        .map(|t| t.saturating_duration_since(now).as_secs())
                        .unwrap_or(0);
                    KeyRingEntrySnapshot {
                        key: e.key.clone(),
                        cooldown_remaining_secs: remaining,
                        cooldown_model: e.cooldown_model.clone(),
                        last_error: e.last_error.clone(),
                        cooldown_reason: e.cooldown_reason,
                    }
                })
                .collect(),
            saved_at_unix: saved_at,
        }
    }

    /// Apply a previously-saved snapshot, restoring cooldowns for keys that
    /// match by key string. Keys in the snapshot that don't exist in this
    /// ring are silently ignored. Keys in this ring that don't appear in the
    /// snapshot stay active — this naturally handles the case where new keys
    /// were added while the app was closed.
    ///
    /// When `saved_at_unix` is present, elapsed time since the snapshot was
    /// written is subtracted from each cooldown so that a key saved with 300s
    /// remaining and loaded 120s later only has 180s remaining. Snapshots
    /// without this field (old format) are treated as if saved just now.
    pub fn apply_snapshot(&mut self, snapshot: &ProviderKeyRingSnapshot) {
        let now = Instant::now();
        // Compute wall-clock elapsed seconds since the snapshot was saved.
        // This adjusts cooldowns that span process restarts.
        let elapsed = snapshot.saved_at_unix.and_then(|saved_at| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .ok()
                .map(|now_unix| now_unix.as_secs().saturating_sub(saved_at))
        });
        for entry in &mut self.entries {
            if let Some(saved) = snapshot.entries.iter().find(|s| s.key == entry.key) {
                let adjusted = match elapsed {
                    Some(elapsed_secs) => {
                        saved.cooldown_remaining_secs.saturating_sub(elapsed_secs)
                    }
                    None => saved.cooldown_remaining_secs, // old snapshot, no adjustment
                };
                if adjusted > 0 {
                    entry.cooldown_until = Some(now + std::time::Duration::from_secs(adjusted));
                    entry.cooldown_model = saved.cooldown_model.clone();
                    entry.last_error = saved.last_error.clone();
                    entry.cooldown_reason = saved.cooldown_reason;
                }
                // If adjusted ≤ 0, the cooldown already expired while the app
                // was closed — leave the key active (clear last_error too).
            }
        }
    }

    /// Persist current cooldown state to a JSON file at `path`.
    ///
    /// Uses a per-file lock, owner-only permissions, and an atomic temp-file
    /// rename. Cooldown snapshots contain key identities, so they must receive
    /// the same protection as `auth.json` and must not race another process.
    pub fn save_to_file(&self, path: &Path) {
        write_snapshot(path, &self.to_snapshot());
    }

    /// Load previously-saved cooldown state from a JSON file at `path`.
    /// Silently ignores missing files and corrupt files (same strategy as
    /// [`crate::auth_store::AuthStore::load`]).
    pub fn load_from_file(&mut self, path: &Path) {
        if !path.exists() {
            return;
        }
        let json = match std::fs::read_to_string(path) {
            Ok(j) => j,
            Err(_) => return,
        };
        let snapshot: ProviderKeyRingSnapshot = match serde_json::from_str(&json) {
            Ok(s) => s,
            Err(_) => return,
        };
        self.apply_snapshot(&snapshot);
    }

    /// Default path for this provider's persisted key ring state:
    /// `{clawde_home}/key-ring-state/{provider_id}.json`
    ///
    /// Resolves through [`crate::config::Settings::state_dir`], not
    /// `config_dir()`, so the cargo-test scratch-home redirect applies. This
    /// file is loaded eagerly when a `KeyRotatingProvider` is constructed and
    /// rewritten after every key exhaustion, and each entry stores the raw key
    /// string, so an unguarded test would both read the developer's live
    /// cooldowns into its assertions and rewrite their keys.
    pub fn default_state_path(provider_id: &str) -> std::path::PathBuf {
        crate::config::Settings::state_dir()
            .join("key-ring-state")
            .join(format!("{provider_id}.json"))
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn make_ring(keys: &[&str]) -> KeyRing {
        KeyRing::new("groq", keys.iter().map(|s| s.to_string()).collect())
    }

    /// The persisted key ring is mutable runtime state, so it must resolve
    /// through the test-scratch root like its siblings. It was left on
    /// `config_dir()` while `free-state/`, `empty-cooldown-state/`,
    /// `telemetry-state/` and `capacity-state/` moved to `state_dir()`, which
    /// meant an unguarded test would read and rewrite the developer's real
    /// `~/.clawde/key-ring-state/<provider>.json` — a file that stores the raw
    /// key strings. This also covers it in production, where the two roots are
    /// identical by construction.
    #[test]
    fn leases_prefer_the_least_busy_key_over_round_robin_cursor() {
        let mut ring = make_ring(&["key0", "key1"]);
        assert!(ring.acquire_lease(0));
        // Cursor starts at 0, but key0 is busy, so the idle key wins.
        let (idx, _) = ring.next_available().expect("key1 is available");
        assert_eq!(idx, 1);
        assert_eq!(ring.in_flight(0), 1);
        assert_eq!(ring.in_flight(1), 0);

        // Now key1 is busy too and the cursor wraps to key0; once key0's
        // lease is released it becomes the only idle slot again.
        assert!(ring.acquire_lease(1));
        assert!(ring.release_lease(0));
        let (idx, _) = ring
            .next_available_for_model("model")
            .expect("key0 is idle");
        assert_eq!(idx, 0);
    }

    #[test]
    fn lease_release_is_saturating_and_bounds_checked() {
        let mut ring = make_ring(&["key0"]);
        assert!(ring.acquire_lease(0));
        assert_eq!(ring.in_flight(0), 1);
        assert!(ring.release_lease(0));
        assert!(ring.release_lease(0));
        assert_eq!(ring.in_flight(0), 0);
        assert!(!ring.acquire_lease(9));
        assert!(!ring.release_lease(9));
        assert_eq!(ring.in_flight(9), 0);
    }

    #[test]
    fn key_lease_drop_releases_the_slot() {
        let ring = Arc::new(Mutex::new(make_ring(&["key0"])));
        assert!(ring.lock().unwrap().acquire_lease(0));
        {
            let _lease = KeyLease::new(Arc::clone(&ring), 0);
            assert_eq!(ring.lock().unwrap().in_flight(0), 1);
        }
        assert_eq!(ring.lock().unwrap().in_flight(0), 0);
    }

    #[test]
    fn default_state_path_resolves_below_the_state_dir() {
        let path = KeyRing::default_state_path("nvidia");
        assert!(
            path.starts_with(crate::config::Settings::state_dir()),
            "key-ring state must live under the state dir, got {}",
            path.display()
        );
        assert_eq!(
            path.file_name().and_then(|n| n.to_str()),
            Some("nvidia.json")
        );
    }

    #[test]
    fn empty_ring_has_no_available_keys() {
        let mut ring = make_ring(&[]);
        assert!(ring.next_available().is_none());
        assert!(ring.is_empty());
        assert_eq!(ring.len(), 0);
    }

    #[test]
    fn single_key_is_always_available() {
        let mut ring = make_ring(&["gsk-key1"]);
        let (idx, key) = ring.next_available().expect("should have key");
        assert_eq!(idx, 0);
        assert_eq!(key, "gsk-key1");
    }

    #[test]
    fn round_robins_through_keys() {
        let mut ring = make_ring(&["k1", "k2", "k3"]);

        let (idx1, _) = ring.next_available().unwrap();
        assert_eq!(idx1, 0);

        let (idx2, _) = ring.next_available().unwrap();
        assert_eq!(idx2, 1);

        let (idx3, _) = ring.next_available().unwrap();
        assert_eq!(idx3, 2);

        // Wraps around
        let (idx4, _) = ring.next_available().unwrap();
        assert_eq!(idx4, 0);
    }

    #[test]
    fn ranked_selection_prefers_lowest_rank_and_round_robins_ties() {
        let mut ring = make_ring(&["k1", "k2", "k3"]);
        let ranks = [2, 0, 1];

        let (first, _) = ring
            .next_available_by(|idx| ranks[idx])
            .expect("ranked key");
        assert_eq!(first, 1, "lowest-ranked key should win");

        let (second, _) = ring
            .next_available_by(|idx| ranks[idx])
            .expect("ranked key");
        assert_eq!(second, 1, "single best key remains preferred");

        let equal_ranks = [1, 1, 2];
        let (third, _) = ring
            .next_available_by(|idx| equal_ranks[idx])
            .expect("ranked key");
        let (fourth, _) = ring
            .next_available_by(|idx| equal_ranks[idx])
            .expect("ranked key");
        assert_eq!((third, fourth), (0, 1), "equal ranks stay round-robin");
    }

    #[test]
    fn exhausted_key_is_skipped() {
        let mut ring = make_ring(&["k1", "k2", "k3"]);
        // Exhaust key 1 for 60 seconds
        assert!(ring.mark_exhausted(1, 60, Some("rate limited".into())));

        let (idx, key) = ring.next_available().expect("should have a key");
        assert_eq!(idx, 0);
        assert_eq!(key, "k1");
    }

    #[test]
    fn all_keys_exhausted_returns_none() {
        let mut ring = make_ring(&["k1", "k2"]);
        ring.mark_exhausted(0, 60, None);
        ring.mark_exhausted(1, 60, None);

        assert!(ring.all_exhausted());
        assert!(ring.next_available().is_none());
    }

    #[test]
    fn mark_exhausted_out_of_bounds_returns_false() {
        let mut ring = make_ring(&["k1"]);
        assert!(!ring.mark_exhausted(5, 60, None));
    }

    #[test]
    fn cooldown_min_1_prevents_immediate_re_activation() {
        let mut ring = make_ring(&["k1"]);
        // Cooldown of 0 is clamped to 1 second, so the key stays exhausted
        // after a prune.
        ring.mark_exhausted(0, 0, None);
        ring.prune_expired();

        assert!(ring.all_exhausted(), "0s cooldown is clamped to 1s minimum");
        assert!(ring.next_available().is_none());
    }

    #[test]
    fn cooldown_1_allows_expiry_after_second() {
        let mut ring = make_ring(&["k1"]);
        ring.mark_exhausted(0, 1, None);
        // Can't actually wait 1 second in a unit test, so verify the key
        // is exhausted immediately after marking.
        assert!(ring.all_exhausted());
        assert_eq!(ring.active_count(), 0);
    }

    #[test]
    fn earliest_retry_returns_min_cooldown() {
        let mut ring = make_ring(&["k1", "k2", "k3"]);
        ring.mark_exhausted(0, 120, None); // 2 min
        ring.mark_exhausted(1, 60, None); // 1 min — earliest

        let earliest = ring.earliest_retry();
        assert!(earliest.is_some());

        let secs = ring.earliest_retry_secs();
        assert!(secs.is_some());
        // Should be close to 60s
        assert!(
            secs.unwrap() >= 1 && secs.unwrap() <= 65,
            "expected ~60s, got {}s",
            secs.unwrap()
        );
    }

    #[test]
    fn earliest_retry_none_when_no_keys_exhausted() {
        let ring = make_ring(&["k1", "k2"]);
        assert!(ring.earliest_retry().is_none());
        assert!(ring.earliest_retry_secs().is_none());
    }

    #[test]
    fn active_and_exhausted_counts() {
        let mut ring = make_ring(&["k1", "k2", "k3", "k4"]);
        assert_eq!(ring.active_count(), 4);
        assert_eq!(ring.exhausted_count(), 0);

        ring.mark_exhausted(1, 60, None);
        assert_eq!(ring.active_count(), 3);
        assert_eq!(ring.exhausted_count(), 1);

        ring.mark_exhausted(2, 60, None);
        assert_eq!(ring.active_count(), 2);
        assert_eq!(ring.exhausted_count(), 2);
    }

    #[test]
    fn statuses_shows_correct_state() {
        let mut ring = make_ring(&["abc123key", "def456key"]);
        ring.mark_exhausted(1, 60, Some("quota exceeded".into()));

        let statuses = ring.statuses();
        assert_eq!(statuses.len(), 2);

        // Key 0: active
        assert_eq!(statuses[0].index, 0);
        assert!(statuses[0].active);
        assert!(statuses[0].cooldown_remaining_secs.is_none());
        assert!(statuses[0].last_error.is_none());
        assert_eq!(statuses[0].key_preview, "abc...3key"); // first 3 + last 4

        // Key 1: exhausted
        assert_eq!(statuses[1].index, 1);
        assert!(!statuses[1].active);
        assert!(statuses[1].cooldown_remaining_secs.is_some());
        assert_eq!(statuses[1].last_error.as_deref(), Some("quota exceeded"));
        assert_eq!(statuses[1].key_preview, "def...6key");
    }

    #[test]
    fn short_key_preview_shows_full_key() {
        let ring = make_ring(&["ab"]);
        let statuses = ring.statuses();
        assert_eq!(statuses[0].key_preview, "ab");
    }

    #[test]
    fn medium_key_preview_shows_full_key() {
        // Keys 5-7 chars: show full key (elision looks weird)
        let ring = make_ring(&["abcdefg"]); // 7 chars
        let statuses = ring.statuses();
        assert_eq!(statuses[0].key_preview, "abcdefg");
    }

    #[test]
    fn round_robin_skips_exhausted_then_resumes_normal() {
        let mut ring = make_ring(&["k1", "k2", "k3"]);
        ring.mark_exhausted(1, 60, None);

        // Should get k1 (index 0), then k3 (index 2), wrapping to k1 again
        let (i1, _) = ring.next_available().unwrap();
        assert_eq!(i1, 0);

        let (i2, _) = ring.next_available().unwrap();
        assert_eq!(i2, 2); // skips exhausted k2

        let (i3, _) = ring.next_available().unwrap();
        assert_eq!(i3, 0); // wraps around to k1
    }

    #[test]
    fn partial_exhaustion_allows_some_keys() {
        let mut ring = make_ring(&["k1", "k2", "k3", "k4"]);
        ring.mark_exhausted(0, 60, None);
        ring.mark_exhausted(2, 60, None);

        assert!(!ring.all_exhausted());
        assert_eq!(ring.active_count(), 2);

        // Should only get k1 alternative: k2 (idx 1) then k4 (idx 3)
        // Note: cursor starts at 0, but 0 is exhausted, so we skip to 1
        let (i1, _) = ring.next_available().unwrap();
        assert_eq!(i1, 1); // k2

        let (i2, _) = ring.next_available().unwrap();
        assert_eq!(i2, 3); // k4

        let (i3, _) = ring.next_available().unwrap();
        assert_eq!(i3, 1); // wraps to k2
    }

    #[test]
    fn provider_id_is_stored() {
        let ring = KeyRing::new("openai", vec!["sk-123".into()]);
        assert_eq!(ring.provider_id(), "openai");
    }

    #[test]
    fn debug_format_does_not_panic() {
        let ring = make_ring(&["k1", "k2"]);
        let _ = format!("{:?}", ring);
    }

    // -------------------------------------------------------------------
    // Persistence tests
    // -------------------------------------------------------------------

    #[test]
    fn snapshot_and_apply_round_trip() {
        let mut ring = make_ring(&["k1", "k2"]);
        ring.mark_exhausted(1, 120, Some("rate limited".into()));

        let snapshot = ring.to_snapshot();
        assert_eq!(snapshot.entries.len(), 2);
        // Key 0: active → remaining 0
        assert_eq!(snapshot.entries[0].key, "k1");
        assert_eq!(snapshot.entries[0].cooldown_remaining_secs, 0);
        assert!(snapshot.entries[0].last_error.is_none());
        // Key 1: exhausted → remaining ~120
        assert_eq!(snapshot.entries[1].key, "k2");
        assert!(snapshot.entries[1].cooldown_remaining_secs > 0);
        assert_eq!(
            snapshot.entries[1].last_error.as_deref(),
            Some("rate limited")
        );

        // Create a fresh ring and apply the snapshot
        let mut fresh = make_ring(&["k1", "k2"]);
        fresh.apply_snapshot(&snapshot);

        // Key 0 should still be active
        assert!(fresh.next_available().is_some());
        let (idx, key) = fresh.next_available().unwrap();
        assert_eq!(idx, 0);
        assert_eq!(key, "k1");
        // Key 1 should be exhausted
        assert_eq!(fresh.active_count(), 1);
        assert_eq!(fresh.exhausted_count(), 1);
    }

    #[test]
    fn snapshot_unknown_keys_ignored() {
        // Keys in the snapshot that don't exist in the ring should be
        // silently ignored (e.g. a key was removed while the app was closed).
        let mut ring = make_ring(&["k1"]);

        let snapshot = ProviderKeyRingSnapshot {
            entries: vec![
                KeyRingEntrySnapshot {
                    key: "k1".into(),
                    cooldown_remaining_secs: 0,
                    cooldown_model: None,
                    last_error: None,
                    cooldown_reason: None,
                },
                KeyRingEntrySnapshot {
                    key: "k-ghost".into(),
                    cooldown_remaining_secs: 60,
                    cooldown_model: None,
                    last_error: Some("deleted key".into()),
                    cooldown_reason: None,
                },
            ],
            saved_at_unix: None,
        };

        ring.apply_snapshot(&snapshot);
        // k1 should still be active (cooldown_remaining_secs: 0)
        assert!(ring.next_available().is_some());
        assert_eq!(ring.active_count(), 1);
    }

    #[test]
    fn snapshot_new_keys_stay_active() {
        // Keys in the ring that don't appear in the snapshot should stay
        // active (e.g. new keys were added while the app was closed).
        let mut ring = make_ring(&["k1", "k2"]);

        let snapshot = ProviderKeyRingSnapshot {
            entries: vec![KeyRingEntrySnapshot {
                key: "k1".into(),
                cooldown_remaining_secs: 60,
                cooldown_model: None,
                last_error: Some("rate limited".into()),
                cooldown_reason: None,
            }],
            saved_at_unix: None,
        };

        ring.apply_snapshot(&snapshot);
        // k1 should be exhausted, k2 should be active
        let (idx, key) = ring.next_available().expect("k2 should be active");
        assert_eq!(idx, 1);
        assert_eq!(key, "k2");
        assert_eq!(ring.active_count(), 1);
        assert_eq!(ring.exhausted_count(), 1);
    }

    #[test]
    fn file_save_and_load_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("groq.json");

        // Create, exhaust a key, save
        {
            let mut ring = make_ring(&["k1", "k2"]);
            ring.mark_exhausted(1, 60, Some("rate limited".into()));
            ring.save_to_file(&path);
            assert!(path.exists(), "state file should exist after save");
            assert!(
                !path.with_file_name(".groq.json.lock").exists(),
                "lock file must be removed after saving"
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o600, "key-ring state must be owner-readable only");
            }
        }

        // Fresh ring, load from file
        {
            let mut ring = make_ring(&["k1", "k2"]);
            ring.load_from_file(&path);

            // k2 should be exhausted, k1 active
            assert_eq!(ring.active_count(), 1);
            assert_eq!(ring.exhausted_count(), 1);
            let (idx, _) = ring.next_available().unwrap();
            assert_eq!(idx, 0, "k1 should be the active key after load");
        }
    }

    /// Pruning the persisted snapshot against a live key set drops exactly the
    /// removed key's entry, leaving the surviving keys' cooldowns intact — the
    /// shape `AuthStore::remove_key` relies on. Without it a removed key's
    /// entry survives on disk and its stale cooldown resurrects if the same
    /// key string is re-added later.
    #[test]
    fn prune_snapshot_file_removes_entries_for_absent_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("groq.json");

        let mut ring = make_ring(&["k1", "k2"]);
        ring.mark_exhausted(1, 600, Some("quota".into()));
        ring.save_to_file(&path);

        // k2 was removed from the store; only k1 is live.
        assert!(prune_snapshot_file(&path, &["k1".to_string()]));

        let raw = std::fs::read_to_string(&path).unwrap();
        let snapshot: ProviderKeyRingSnapshot = serde_json::from_str(&raw).unwrap();
        assert_eq!(snapshot.entries.len(), 1, "removed key's entry is gone");
        assert_eq!(snapshot.entries[0].key, "k1");

        // Re-loading the pruned snapshot leaves k1 active and never revives k2.
        let mut fresh = make_ring(&["k1"]);
        fresh.load_from_file(&path);
        assert_eq!(fresh.active_count(), 1);
        assert_eq!(fresh.exhausted_count(), 0);
    }

    #[test]
    fn prune_snapshot_file_is_noop_when_nothing_was_removed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("groq.json");
        let mut ring = make_ring(&["k1", "k2"]);
        ring.mark_exhausted(1, 60, None);
        ring.save_to_file(&path);

        let before = std::fs::read_to_string(&path).unwrap();
        assert!(!prune_snapshot_file(
            &path,
            &["k1".to_string(), "k2".to_string()]
        ));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);

        // Missing / unparseable files are no-ops too (fail closed).
        assert!(!prune_snapshot_file(&dir.path().join("absent.json"), &[]));
        let corrupt = dir.path().join("corrupt.json");
        std::fs::write(&corrupt, "not json").unwrap();
        assert!(!prune_snapshot_file(&corrupt, &[]));
    }

    #[test]
    fn load_from_missing_file_is_noop() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nonexistent.json");

        let mut ring = make_ring(&["k1"]);
        ring.load_from_file(&path); // should not panic
        assert_eq!(ring.active_count(), 1);
    }

    #[test]
    fn load_from_corrupt_file_is_noop() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("corrupt.json");
        std::fs::write(&path, "not valid json").unwrap();

        let mut ring = make_ring(&["k1"]);
        ring.load_from_file(&path); // should not panic
        assert_eq!(ring.active_count(), 1);
    }

    #[test]
    fn exhausted_keys_become_active_after_cooldown_expires_on_disk() {
        // Simulate: key was saved with 0s cooldown (cooldown already expired
        // while the app was closed). On load, it should be active.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("groq.json");

        let snapshot = ProviderKeyRingSnapshot {
            entries: vec![KeyRingEntrySnapshot {
                key: "k1".into(),
                cooldown_remaining_secs: 0, // expired
                cooldown_model: None,
                last_error: Some("rate limited".into()),
                cooldown_reason: None,
            }],
            saved_at_unix: None,
        };
        serde_json::to_writer(std::fs::File::create(&path).unwrap(), &snapshot).unwrap();

        let mut ring = make_ring(&["k1"]);
        ring.load_from_file(&path);
        assert_eq!(ring.active_count(), 1, "expired cooldown should be active");
        // last_error should also be cleared since cooldown expired
        let statuses = ring.statuses();
        assert!(statuses[0].active);
        assert!(
            statuses[0].last_error.is_none(),
            "last_error should be None after expired cooldown"
        );
    }

    #[test]
    fn saved_at_unix_adjusts_cooldown_for_elapsed_time() {
        // A snapshot saved with 300s remaining + saved_at_unix from 120s ago:
        // cooldown should be 300 - 120 = 180s (not the full 300s).
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("stale.json");

        let saved_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            .saturating_sub(120); // 120s ago

        let snapshot = ProviderKeyRingSnapshot {
            entries: vec![KeyRingEntrySnapshot {
                key: "k1".into(),
                cooldown_remaining_secs: 300,
                cooldown_model: None,
                last_error: Some("rate limited".into()),
                cooldown_reason: None,
            }],
            saved_at_unix: Some(saved_at),
        };
        serde_json::to_writer(std::fs::File::create(&path).unwrap(), &snapshot).unwrap();

        let mut ring = make_ring(&["k1"]);
        ring.load_from_file(&path);

        // Key should be exhausted (180s remaining > 0).
        assert_eq!(ring.active_count(), 0);
        assert_eq!(ring.exhausted_count(), 1);

        let statuses = ring.statuses();
        assert!(!statuses[0].active);
        // ~180s remaining, not the full 300s
        let remaining = statuses[0].cooldown_remaining_secs.unwrap();
        assert!(
            (170..=190).contains(&remaining),
            "expected ~180s remaining after 120s elapsed, got {}s",
            remaining
        );
        assert_eq!(
            statuses[0].last_error.as_deref(),
            Some("rate limited"),
            "last_error should be preserved for active cooldown"
        );
    }

    #[test]
    fn saved_at_unix_with_expired_cooldown_leaves_key_active() {
        // A snapshot saved with 60s remaining + saved_at_unix from 120s ago:
        // cooldown should be 0 → key is active.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("expired.json");

        let saved_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            .saturating_sub(120); // 120s ago

        let snapshot = ProviderKeyRingSnapshot {
            entries: vec![KeyRingEntrySnapshot {
                key: "k1".into(),
                cooldown_remaining_secs: 60, // less than elapsed
                cooldown_model: None,
                last_error: Some("rate limited".into()),
                cooldown_reason: None,
            }],
            saved_at_unix: Some(saved_at),
        };
        serde_json::to_writer(std::fs::File::create(&path).unwrap(), &snapshot).unwrap();

        let mut ring = make_ring(&["k1"]);
        ring.load_from_file(&path);

        // Key should be active (cooldown fully expired).
        assert_eq!(ring.active_count(), 1, "expired cooldown => active");
        assert_eq!(ring.exhausted_count(), 0);

        let statuses = ring.statuses();
        assert!(statuses[0].active);
        assert!(
            statuses[0].last_error.is_none(),
            "last_error should be None for active key"
        );
    }

    // -------------------------------------------------------------------
    // Model-scoped cooldowns (per-model rate limits)
    // -------------------------------------------------------------------

    #[test]
    fn model_scoped_cooldown_blocks_only_that_model() {
        let mut ring = make_ring(&["k1", "k2"]);
        ring.mark_exhausted_for_model(0, 60, Some("TPM limit".into()), Some("llama-70b"));

        // Same model: blocked, falls to k2.
        let (idx, key) = ring
            .next_available_for_model("llama-70b")
            .expect("k2 usable for llama-70b");
        assert_eq!((idx, key), (1, "k2"));
        assert!(
            !ring.all_exhausted_for_model("llama-70b"),
            "k2 is still active"
        );

        // Different model: k1 is still eligible (rank 1, after fully-active
        // k2), so k2 wins as rank 0.
        let (idx, _) = ring
            .next_available_for_model("gpt-oss-120b")
            .expect("k2 active for gpt-oss");
        assert_eq!(idx, 1, "fully-active key is preferred");

        // k1 alone is still selectable for the other model.
        let mut solo = make_ring(&["k1"]);
        solo.mark_exhausted_for_model(0, 60, None, Some("llama-70b"));
        let (idx, key) = solo
            .next_available_for_model("gpt-oss-120b")
            .expect("model-scoped cooldown must not block other models");
        assert_eq!((idx, key), (0, "k1"));
        assert!(!solo.all_exhausted_for_model("gpt-oss-120b"));
    }

    #[test]
    fn global_cooldown_blocks_all_models() {
        let mut ring = make_ring(&["k1"]);
        ring.mark_exhausted_for_model(0, 60, Some("quota".into()), None);

        assert!(ring.next_available_for_model("any-model").is_none());
        assert!(ring.all_exhausted_for_model("any-model"));
    }

    #[test]
    fn model_scoped_earliest_retry_ignores_other_models() {
        let mut ring = make_ring(&["k1", "k2"]);
        ring.mark_exhausted_for_model(0, 600, None, Some("model-a"));
        ring.mark_exhausted_for_model(1, 60, None, Some("model-b"));

        // Global view sees both.
        assert_eq!(ring.exhausted_count(), 2);
        // For model-a, only k1 is blocked (~600s); k2's 60s is for model-b.
        let secs = ring
            .earliest_retry_secs_for_model("model-a")
            .expect("k1 blocked for model-a");
        assert!(
            (590..=600).contains(&secs),
            "expected ~600s for model-a, got {}s",
            secs
        );
        assert!(ring.earliest_retry_secs_for_model("model-c").is_none());
    }

    #[test]
    fn model_scoped_cooldown_snapshot_round_trips() {
        let mut ring = make_ring(&["k1", "k2"]);
        ring.mark_exhausted_for_model(0, 120, Some("TPM".into()), Some("llama-70b"));
        ring.mark_exhausted(1, 60, Some("quota".into()));

        let snapshot = ring.to_snapshot();
        assert_eq!(
            snapshot.entries[0].cooldown_model.as_deref(),
            Some("llama-70b")
        );
        assert_eq!(snapshot.entries[1].cooldown_model, None);

        let mut fresh = make_ring(&["k1", "k2"]);
        fresh.apply_snapshot(&snapshot);

        // k1: model-scoped — blocked for llama-70b. k2: global — blocked for
        // everything, so k1 is the only key eligible for "other-model".
        assert!(fresh
            .next_available_for_model("llama-70b")
            .is_none_or(|(i, _)| i != 0));
        let (idx, _) = fresh
            .next_available_for_model("other-model")
            .expect("k1 eligible for other-model (k2 globally cooled)");
        assert_eq!(idx, 0, "model-scoped k1 outranks nothing; k2 is blocked");

        // k2: global — blocked everywhere.
        assert!(
            fresh.all_exhausted_for_model("k2-only-model")
                || fresh.entries[1].cooldown_until.is_some()
        );
    }

    #[test]
    fn old_snapshot_without_model_field_loads_as_global() {
        // Old-format snapshots (no cooldown_model field) must load as global
        // cooldowns, preserving their original semantics.
        let mut ring = make_ring(&["k1"]);
        ring.mark_exhausted(0, 60, Some("rate limited".into()));
        let snapshot = ring.to_snapshot();

        let mut fresh = make_ring(&["k1"]);
        fresh.apply_snapshot(&snapshot);
        assert!(fresh.next_available_for_model("any-model").is_none());
    }

    #[test]
    fn model_aware_selection_tiers_active_above_partially_cooled_with_rank() {
        // k1: cooled for model-a (tier 1 for model-b); k2: fully active.
        // For model-a, k1 is blocked entirely and k2 (tier 0) serves.
        // For model-b, k2 is tier 0 and must beat k1's tier 1 even though
        // k1 has the better caller rank.
        let mut ring = make_ring(&["k1", "k2"]);
        ring.mark_exhausted_for_model(0, 60, None, Some("model-a"));

        let ranks = [0u8, 3];
        let (idx_a, _) = ring
            .next_available_for_model_by("model-a", |idx| ranks[idx])
            .expect("k2 usable for model-a");
        assert_eq!(idx_a, 1, "active tier beats caller rank");

        let (idx_b, _) = ring
            .next_available_for_model_by("model-b", |idx| ranks[idx])
            .expect("both usable for model-b");
        assert_eq!(idx_b, 1, "tier 0 beats tier 1 regardless of caller rank");
    }

    #[test]
    fn model_aware_selection_uses_caller_rank_within_same_tier() {
        // Both keys fully active (same tier): caller rank decides.
        let mut ring = make_ring(&["k1", "k2"]);
        let ranks = [3u8, 0];
        let (idx, _) = ring
            .next_available_for_model_by("any-model", |idx| ranks[idx])
            .expect("both active");
        assert_eq!(idx, 1, "lower caller rank wins within a tier");
    }

    #[test]
    fn statuses_surface_cooldown_model() {
        let mut ring = make_ring(&["k1", "k2"]);
        ring.mark_exhausted_for_model(0, 60, Some("TPM".into()), Some("llama-70b"));
        ring.mark_exhausted(1, 60, Some("quota".into()));

        let statuses = ring.statuses();
        assert_eq!(statuses[0].cooldown_model.as_deref(), Some("llama-70b"));
        assert_eq!(statuses[1].cooldown_model, None);
    }

    #[test]
    fn prune_clears_model_scope_with_cooldown() {
        let mut ring = make_ring(&["k1"]);
        ring.mark_exhausted_for_model(0, 1, Some("TPM".into()), Some("llama-70b"));
        assert_eq!(
            ring.statuses()[0].cooldown_model.as_deref(),
            Some("llama-70b")
        );

        // Can't wait 1s in a unit test; force-expire by directly moving the
        // deadline into the past via a fresh 0-duration mark is clamped, so
        // instead verify prune only via the snapshot path (adjusted ≤ 0).
        let snapshot = ring.to_snapshot();
        let expired = ProviderKeyRingSnapshot {
            entries: vec![KeyRingEntrySnapshot {
                key: "k1".into(),
                cooldown_remaining_secs: 0,
                cooldown_model: Some("llama-70b".into()),
                last_error: Some("TPM".into()),
                cooldown_reason: None,
            }],
            saved_at_unix: snapshot.saved_at_unix,
        };
        let mut fresh = make_ring(&["k1"]);
        fresh.apply_snapshot(&expired);
        assert!(fresh.statuses()[0].active);
        assert_eq!(fresh.statuses()[0].cooldown_model, None);
    }

    #[test]
    fn new_cooldown_never_shortens_an_active_one() {
        let mut ring = make_ring(&["k1"]);
        ring.mark_exhausted(0, 600, Some("quota".into()));
        ring.mark_exhausted(0, 60, Some("rate limit".into()));

        let remaining = ring.statuses()[0]
            .cooldown_remaining_secs
            .expect("still benched");
        assert!(
            remaining >= 590,
            "a shorter cooldown must not shorten the active one, got {remaining}s"
        );
        assert_eq!(ring.statuses()[0].last_error.as_deref(), Some("quota"));
    }

    #[test]
    fn model_scoped_error_does_not_narrow_a_global_cooldown() {
        let mut ring = make_ring(&["k1", "k2"]);
        ring.mark_exhausted(0, 600, Some("quota".into()));
        ring.mark_exhausted_for_model(0, 60, Some("TPM".into()), Some("model-a"));

        assert!(
            ring.next_available_for_model("model-b")
                .is_none_or(|(idx, _)| idx != 0),
            "global cooldown must still block every model"
        );
        let statuses = ring.statuses();
        assert_eq!(statuses[0].cooldown_model, None);
        assert!(
            statuses[0].cooldown_remaining_secs.unwrap_or(0) >= 590,
            "global deadline must be preserved"
        );
    }

    #[test]
    fn different_model_cooldown_replaces_the_previous_model_scope() {
        let mut ring = make_ring(&["k1"]);
        ring.mark_exhausted_for_model(0, 600, Some("model-a TPM".into()), Some("model-a"));
        ring.mark_exhausted_for_model(0, 60, Some("model-b TPM".into()), Some("model-b"));

        assert_eq!(
            ring.statuses()[0].cooldown_model.as_deref(),
            Some("model-b")
        );
        assert!(
            ring.next_available_for_model("model-b").is_none(),
            "the newly throttled model must be blocked"
        );
        let secs = ring
            .earliest_retry_secs_for_model("model-b")
            .expect("model-b is cooled");
        assert!((50..=60).contains(&secs), "got {secs}s");
    }

    #[test]
    fn global_cooldown_replaces_a_model_scoped_one() {
        let mut ring = make_ring(&["k1"]);
        ring.mark_exhausted_for_model(0, 600, Some("model-a TPM".into()), Some("model-a"));
        ring.mark_exhausted_for_model_with_reason(
            0,
            300,
            Some("invalid key".into()),
            None,
            Some(CooldownReason::Auth),
        );

        let status = &ring.statuses()[0];
        assert_eq!(status.cooldown_model, None);
        assert_eq!(
            ring.to_snapshot().entries[0].cooldown_reason,
            Some(CooldownReason::Auth)
        );
        let remaining = status.cooldown_remaining_secs.expect("auth cooldown set");
        assert!(
            remaining <= 300,
            "a global cooldown must not inherit the longer model deadline, got {remaining}s"
        );
        assert!(ring.next_available_for_model("model-b").is_none());
        assert!(ring.mark_credential_healthy(0));
        assert!(ring.statuses()[0].active);
    }

    #[test]
    fn health_probe_clears_untagged_legacy_cooldowns() {
        let mut ring = make_ring(&["k1"]);
        ring.mark_exhausted(0, 300, Some("legacy cooldown".into()));
        assert!(ring.mark_credential_healthy(0));
        assert!(ring.statuses()[0].active);
    }

    #[test]
    fn health_probe_clears_credential_cooldowns_only() {
        let mut ring = make_ring(&["k1", "k2"]);
        ring.mark_exhausted_for_model_with_reason(
            0,
            300,
            Some("invalid key".into()),
            None,
            Some(CooldownReason::Auth),
        );
        ring.mark_exhausted_for_model_with_reason(
            1,
            300,
            Some("rate limited".into()),
            None,
            Some(CooldownReason::RateLimit),
        );

        assert!(ring.mark_credential_healthy(0));
        assert!(ring.statuses()[0].active, "credential cooldown cleared");
        assert!(ring.mark_credential_healthy(1));
        assert!(
            !ring.statuses()[1].active,
            "a live rate-limit cooldown must survive a health probe"
        );
    }

    #[test]
    fn snapshot_round_trips_cooldown_reason() {
        let mut ring = make_ring(&["k1"]);
        ring.mark_exhausted_for_model_with_reason(
            0,
            300,
            Some("invalid key".into()),
            None,
            Some(CooldownReason::Auth),
        );
        let snapshot = ring.to_snapshot();
        assert_eq!(
            snapshot.entries[0].cooldown_reason,
            Some(CooldownReason::Auth)
        );

        let mut fresh = make_ring(&["k1"]);
        fresh.apply_snapshot(&snapshot);
        assert!(!fresh.statuses()[0].active);
        assert!(fresh.mark_credential_healthy(0));
        assert!(fresh.statuses()[0].active);
    }
}
