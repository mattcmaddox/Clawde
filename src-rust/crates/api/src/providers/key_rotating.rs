// providers/key_rotating.rs — Transparent key-rotation wrapper for LlmProvider.
//
// Wraps any `Arc<dyn LlmProvider>` with a `clawde_core::KeyRing` and
// automatically rotates to the next available API key when the active key
// is exhausted (quota exceeded, rate limited, auth failure).
//
// Key exhaustion is detected from `ProviderError` variants:
//   - `ProviderError::QuotaExceeded` — the free-tier quota for this key is
//     exhausted. Cooldown defaults to 3600 seconds (1 hour).
//   - `ProviderError::RateLimited` — the key hit a rate limit. Cooldown
//     defaults to 60 seconds.
//   - `ProviderError::AuthFailed` — the key was rejected (revoked/invalid).
//     Cooldown defaults to 0 (won't retry this key until next call).
//
// When ALL keys are exhausted, the last error is returned with `retry_after`
// populated from the earliest cooldown expiry.
//
// Thread safety: `KeyRing` is behind `Arc<Mutex<>>`. Mutex guards are never
// held across await points.

use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use clawde_core::key_ring::{CooldownReason, KeyLease, KeyRing, KeyStatus};
use clawde_core::provider_id::ProviderId;
use futures::{Stream, StreamExt};

use crate::provider::{LlmProvider, ModelInfo};
use crate::provider_error::ProviderError;
use crate::provider_types::{
    ProviderCapabilities, ProviderRequest, ProviderResponse, ProviderStatus, RateLimitObservation,
    StreamEvent, SystemPromptStyle,
};
use crate::providers::free::{local_quota_for, LocalQuota, ProviderProfiles};
use crate::retry_policy::{error_message, key_cooldown, key_exhaust_signal, KeyExhaustSignal};
use serde::{Deserialize, Serialize};

/// When ALL keys are exhausted and the shortest cooldown is at most this
/// many seconds, the loop will wait and retry instead of returning an error.
/// This lets short rate-limit cooldowns recover transparently without the
/// user seeing a failure. Longer cooldowns surface the error immediately.
///
/// When the provider is nested inside a [`FreeProvider`] fallback chain,
/// [`skip_recovery_loop`](Self::set_skip_recovery_loop) disables this path
/// entirely — the FreeProvider already handles retry at a higher level and
/// sleeping here just delays the overall fallback.
const MAX_COOLDOWN_WAIT: u64 = 10;

/// Maximum number of cooldown wait-retry cycles before giving up and
/// returning a `RateLimited` error to the caller. Each cycle re-reads
/// the shortest cooldown from the key ring, so if cooldowns change
/// (e.g. a different key is exhausted with a different duration), the
/// new value is used on the next wait.
const MAX_COOLDOWN_RETRIES: u32 = 3;

const KEY_CAPACITY_TTL_SECS: u64 = 15 * 60;

#[derive(Debug, Clone, Copy)]
struct KeyCapacityObservation {
    tokens_pct_used: Option<f32>,
    requests_pct_used: Option<f32>,
    retry_after_secs: Option<u64>,
    reset_at_unix: Option<u64>,
    observed_at_unix: u64,
}

impl KeyCapacityObservation {
    fn from_rate_limit(observation: RateLimitObservation) -> Option<Self> {
        let valid = |value: Option<f32>| {
            value.and_then(|value| {
                (value.is_finite() && (0.0..=1.0).contains(&value)).then_some(value)
            })
        };
        let tokens_pct_used = valid(observation.tokens_pct_used);
        let requests_pct_used = valid(observation.requests_pct_used);
        (tokens_pct_used.is_some()
            || requests_pct_used.is_some()
            || observation.retry_after_secs.is_some()
            || observation.reset_at_unix.is_some())
        .then_some(Self {
            tokens_pct_used,
            requests_pct_used,
            retry_after_secs: observation.retry_after_secs,
            reset_at_unix: observation.reset_at_unix,
            observed_at_unix: current_unix_secs(),
        })
    }

    fn utilization(self) -> f32 {
        self.tokens_pct_used
            .into_iter()
            .chain(self.requests_pct_used)
            .fold(0.0, f32::max)
    }

    fn is_fresh(self) -> bool {
        let now = current_unix_secs();
        now.saturating_sub(self.observed_at_unix) <= KEY_CAPACITY_TTL_SECS
            && self.reset_at_unix.is_none_or(|reset| reset > now)
            && self
                .retry_after_secs
                .is_none_or(|retry| now < self.observed_at_unix.saturating_add(retry))
    }
}

/// Per-key local budget accounting for providers with an explicitly declared
/// request/token quota. This is a soft demotion signal (matching the free
/// chain's CapacityState): local counts never hard-skip a key, and fresh
/// response headers from the provider take precedence.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
struct KeyLocalUsage {
    #[serde(default)]
    request_window_started_unix: u64,
    #[serde(default)]
    requests_used: u64,
    #[serde(default)]
    token_window_started_unix: u64,
    #[serde(default)]
    tokens_used: u64,
}

#[derive(Debug, Serialize, Deserialize)]
struct KeyBudgetSnapshot {
    key: String,
    local_usage: KeyLocalUsage,
}

#[derive(Debug)]
struct KeyCapacityState {
    observations: Vec<Option<KeyCapacityObservation>>,
    local_usage: Vec<Option<KeyLocalUsage>>,
    /// Key strings in ring-slot order, used to match persisted budget usage
    /// across restarts if keys are reordered or added.
    keys: Vec<String>,
    persist_path: Option<PathBuf>,
}

impl KeyCapacityState {
    fn new(key_count: usize) -> Self {
        Self {
            observations: vec![None; key_count],
            local_usage: vec![None; key_count],
            keys: Vec::new(),
            persist_path: None,
        }
    }

    fn with_persistence(mut self, keys: Vec<String>, persist_path: Option<PathBuf>) -> Self {
        self.keys = keys;
        self.persist_path = persist_path;
        if let Some(path) = self.persist_path.clone() {
            self.load_from_file(&path);
        }
        self
    }

    fn observe(&mut self, key_idx: usize, observation: RateLimitObservation) {
        if let Some(observation) = KeyCapacityObservation::from_rate_limit(observation) {
            if let Some(slot) = self.observations.get_mut(key_idx) {
                *slot = Some(observation);
            }
        }
    }

    fn local_utilization(&self, key_idx: usize, quota: Option<LocalQuota>) -> Option<f32> {
        let usage = self.local_usage.get(key_idx).copied().flatten()?;
        let now = current_unix_secs();
        let mut utilization: Option<f32> = None;
        if let Some(window) = quota.and_then(|quota| quota.requests) {
            if window.limit > 0
                && usage.request_window_started_unix != 0
                && now.saturating_sub(usage.request_window_started_unix) < window.window_secs
            {
                utilization = Some(usage.requests_used as f32 / window.limit as f32);
            }
        }
        if let Some(window) = quota.and_then(|quota| quota.tokens) {
            if window.limit > 0
                && usage.token_window_started_unix != 0
                && now.saturating_sub(usage.token_window_started_unix) < window.window_secs
            {
                let token_utilization = usage.tokens_used as f32 / window.limit as f32;
                utilization = Some(
                    utilization.map_or(token_utilization, |value| value.max(token_utilization)),
                );
            }
        }
        utilization.filter(|value| value.is_finite())
    }

    /// Record locally counted request/token usage for one key. Fresh provider
    /// headers still win in [`Self::rank_for`]; this estimate is the fallback
    /// for providers that do not report remaining budget on every response.
    fn record_usage(
        &mut self,
        key_idx: usize,
        quota: Option<LocalQuota>,
        requests: u64,
        tokens: u64,
    ) {
        let Some(quota) = quota else {
            return;
        };
        if quota.requests.is_none() && quota.tokens.is_none() {
            return;
        }
        if (requests == 0 && tokens == 0) || key_idx >= self.local_usage.len() {
            return;
        }
        let now = current_unix_secs();
        let mut usage = self.local_usage[key_idx].unwrap_or_default();
        if let Some(window) = quota.requests {
            if usage.request_window_started_unix == 0
                || now.saturating_sub(usage.request_window_started_unix) >= window.window_secs
            {
                usage.request_window_started_unix = now;
                usage.requests_used = 0;
            }
            usage.requests_used = usage.requests_used.saturating_add(requests);
        }
        if let Some(window) = quota.tokens {
            if usage.token_window_started_unix == 0
                || now.saturating_sub(usage.token_window_started_unix) >= window.window_secs
            {
                usage.token_window_started_unix = now;
                usage.tokens_used = 0;
            }
            usage.tokens_used = usage.tokens_used.saturating_add(tokens);
        }
        self.local_usage[key_idx] = Some(usage);
        self.save();
    }

    fn rank_for(&self, key_idx: usize, quota: Option<LocalQuota>) -> u8 {
        let used = self
            .observations
            .get(key_idx)
            .copied()
            .flatten()
            .filter(|observation| observation.is_fresh())
            .map(KeyCapacityObservation::utilization)
            .or_else(|| self.local_utilization(key_idx, quota))
            .unwrap_or(0.0);
        match used {
            used if used >= 0.95 => 3,
            used if used >= 0.80 => 2,
            used if used >= 0.60 => 1,
            _ => 0,
        }
    }

    fn load_from_file(&mut self, path: &std::path::Path) {
        let Ok(json) = std::fs::read_to_string(path) else {
            return;
        };
        let Ok(entries) = serde_json::from_str::<Vec<KeyBudgetSnapshot>>(&json) else {
            return;
        };
        for entry in entries {
            if let Some(idx) = self.keys.iter().position(|key| key == &entry.key) {
                if let Some(slot) = self.local_usage.get_mut(idx) {
                    *slot = Some(entry.local_usage);
                }
            }
        }
    }

    fn save(&self) {
        static SAVE_SEQ: AtomicU64 = AtomicU64::new(0);
        let Some(path) = self.persist_path.as_ref() else {
            return;
        };
        let entries: Vec<KeyBudgetSnapshot> = self
            .local_usage
            .iter()
            .enumerate()
            .filter_map(|(idx, usage)| {
                let usage = (*usage)?;
                let key = self.keys.get(idx)?.clone();
                Some(KeyBudgetSnapshot {
                    key,
                    local_usage: usage,
                })
            })
            .collect();
        if entries.is_empty() {
            return;
        }
        let Ok(json) = serde_json::to_string_pretty(&entries) else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let seq = SAVE_SEQ.fetch_add(1, AtomicOrdering::Relaxed);
        let tmp = path.with_extension(format!("tmp-{}-{}", std::process::id(), seq));
        if std::fs::write(&tmp, json).is_err() {
            let _ = std::fs::remove_file(&tmp);
            return;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        if std::fs::rename(&tmp, path).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

fn current_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// KeyRotatingProvider
// ---------------------------------------------------------------------------

/// Factory function type that builds a provider instance from an API key.
///
/// A fallible factory returns `None` when the provider id has no construction
/// path for that key; dispatch turns that into an error instead of panicking.
pub type ProviderFactory = Arc<dyn Fn(&str) -> Option<Arc<dyn LlmProvider>> + Send + Sync>;

/// One selected key slot, its in-flight lease, and the provider built for it.
type KeySelection = (usize, KeyLease, Arc<dyn LlmProvider>);

/// Stream wrapper that keeps the selected key's in-flight lease alive until
/// the response stream ends or is dropped. Releasing the lease at header time
/// would let concurrent requests pile onto a key that is still streaming.
struct LeasedStream {
    inner: Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send>>,
    _lease: KeyLease,
}

impl Stream for LeasedStream {
    type Item = Result<StreamEvent, ProviderError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.inner.as_mut().poll_next(cx)
    }
}

/// Wraps API keys with automatic rotation on exhaustion.
///
/// On each request, the next available key is fetched from the [`KeyRing`],
/// a fresh provider is built for that key, and the request is dispatched.
/// If it fails with an exhaustible error (`QuotaExceeded`, `RateLimited`,
/// `AuthFailed`), the key is marked exhausted, and the next key is tried.
/// Continues until a request succeeds or all keys are exhausted.
pub struct KeyRotatingProvider {
    provider_id: ProviderId,
    provider_name: String,
    ring: Arc<Mutex<KeyRing>>,
    key_capacity: Arc<Mutex<KeyCapacityState>>,
    build_provider: ProviderFactory,
    /// Path to persisted cooldown state file. `None` = no persistence.
    state_path: Option<PathBuf>,
    /// When `true`, the cooldown sleep+retry loop is skipped: on exhaustion
    /// the error is returned immediately instead of sleeping and retrying.
    /// Set by the [`FreeProvider`] chain builder so that individual upstream
    /// providers don't waste time waiting for cooldowns — the FreeProvider
    /// handles fallback at a higher level.
    skip_recovery_loop: bool,
    /// Cooldown profiles used to decide whether a rate-limit exhaustion is
    /// model-scoped (per-model TPM/RPM buckets) or global to the key.
    profiles: ProviderProfiles,
    /// Explicit local quota for this upstream, when one is declared in the
    /// catalog. Drives per-key budget demotion and persistence.
    local_quota: Option<LocalQuota>,
}

impl KeyRotatingProvider {
    /// Create a new key-rotating provider without disk persistence.
    /// All keys start in the active (usable) state.
    ///
    /// For persistence across restarts, use
    /// [`new_with_persistence`](Self::new_with_persistence).
    pub fn new(
        provider_id: impl Into<String>,
        provider_name: impl Into<String>,
        keys: Vec<String>,
        build_provider: impl Fn(&str) -> Arc<dyn LlmProvider> + Send + Sync + 'static,
    ) -> Self {
        Self::new_with_factory(provider_id, provider_name, keys, move |key| {
            Some(build_provider(key))
        })
    }

    /// Create a new key-rotating provider from a fallible per-key factory.
    ///
    /// The factory may return `None` when a provider id has no construction
    /// path; dispatch reports that as a provider error instead of panicking.
    pub fn new_with_factory(
        provider_id: impl Into<String>,
        provider_name: impl Into<String>,
        keys: Vec<String>,
        build_provider: impl Fn(&str) -> Option<Arc<dyn LlmProvider>> + Send + Sync + 'static,
    ) -> Self {
        let pid = provider_id.into();
        let key_count = keys.len();
        let local_quota = local_quota_for(&pid);
        Self {
            provider_id: ProviderId::new(&pid),
            provider_name: provider_name.into(),
            ring: Arc::new(Mutex::new(KeyRing::new(pid, keys))),
            key_capacity: Arc::new(Mutex::new(KeyCapacityState::new(key_count))),
            build_provider: Arc::new(build_provider),
            state_path: None,
            skip_recovery_loop: false,
            profiles: ProviderProfiles::load(),
            local_quota,
        }
    }

    /// Create a key-rotating provider with persisted cooldown state.
    ///
    /// Restores previously-saved cooldowns from
    /// `{clawde_home}/key-ring-state/{provider_id}.json` so that a long
    /// cooldown (e.g. 12-hour quota reset) survives an app restart. Saves
    /// updated cooldown state after each key exhaustion.
    pub fn new_with_persistence(
        provider_id: impl Into<String>,
        provider_name: impl Into<String>,
        keys: Vec<String>,
        build_provider: impl Fn(&str) -> Arc<dyn LlmProvider> + Send + Sync + 'static,
    ) -> Self {
        Self::new_with_persistence_and_factory(provider_id, provider_name, keys, move |key| {
            Some(build_provider(key))
        })
    }

    /// Create a key-rotating provider with persisted cooldown state and a
    /// fallible per-key factory.
    pub fn new_with_persistence_and_factory(
        provider_id: impl Into<String>,
        provider_name: impl Into<String>,
        keys: Vec<String>,
        build_provider: impl Fn(&str) -> Option<Arc<dyn LlmProvider>> + Send + Sync + 'static,
    ) -> Self {
        let pid: String = provider_id.into();
        let key_count = keys.len();
        let keys_for_budget = keys.clone();
        let local_quota = local_quota_for(&pid);
        let state_path = KeyRing::default_state_path(&pid);
        let budget_path = state_path.with_file_name(format!("{pid}.budget.json"));
        let ring = Arc::new(Mutex::new(KeyRing::new(pid.clone(), keys)));
        // Restore persisted cooldown state so that a 12-hour cooldown
        // doesn't reset just because the user restarted the app.
        ring.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .load_from_file(&state_path);

        Self {
            provider_id: ProviderId::new(&pid),
            provider_name: provider_name.into(),
            ring,
            key_capacity: Arc::new(Mutex::new(
                KeyCapacityState::new(key_count)
                    .with_persistence(keys_for_budget, Some(budget_path)),
            )),
            build_provider: Arc::new(build_provider),
            state_path: Some(state_path),
            skip_recovery_loop: false,
            profiles: ProviderProfiles::load(),
            local_quota,
        }
    }

    /// Snapshot of key ring statuses.
    pub fn key_statuses(&self) -> Vec<KeyStatus> {
        self.ring
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .statuses()
    }

    /// Number of active (non-exhausted) keys. Poison-safe: a poisoned lock
    /// reports zero rather than panicking, so status aggregation never crashes
    /// the query path.
    pub fn active_key_count(&self) -> usize {
        self.ring.lock().map(|r| r.active_count()).unwrap_or(0)
    }

    /// Number of exhausted keys. Poison-safe, see [`Self::active_key_count`].
    pub fn exhausted_key_count(&self) -> usize {
        self.ring.lock().map(|r| r.exhausted_count()).unwrap_or(0)
    }

    /// Disable the cooldown recovery loop. When set, exhaustion returns an
    /// error immediately instead of sleeping and retrying. Call this when the
    /// provider is nested inside a higher-level fallback chain (e.g.
    /// [`FreeProvider`]) that handles retry at its own level.
    pub fn set_skip_recovery_loop(&mut self, skip: bool) {
        self.skip_recovery_loop = skip;
    }

    /// Reference to the key ring (for inspection).
    pub fn ring(&self) -> &Arc<Mutex<KeyRing>> {
        &self.ring
    }

    // -----------------------------------------------------------------------
    // Core retry loop
    // -----------------------------------------------------------------------

    /// Model-aware key selection: keys cooled only for a different model
    /// remain eligible. An empty `model` degrades to the conservative
    /// any-model selection (any cooldown blocks). Selection prefers the
    /// least-busy key (fewest in-flight leases), and the returned [`KeyLease`]
    /// holds that slot busy until the attempt or stream ends.
    fn next_available_provider_for_model(
        &self,
        model: &str,
    ) -> Result<Option<KeySelection>, ProviderError> {
        let local_quota = self.local_quota;
        let ranks = self
            .key_capacity
            .lock()
            .map(|state| {
                (0..state.observations.len())
                    .map(|idx| state.rank_for(idx, local_quota))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let Ok(mut ring) = self.ring.lock() else {
            return Ok(None);
        };
        let selection = if model.is_empty() {
            ring.next_available_by(|idx| ranks.get(idx).copied().unwrap_or(0))
        } else {
            ring.next_available_for_model_by(model, |idx| ranks.get(idx).copied().unwrap_or(0))
        };
        let Some((idx, key)) = selection else {
            return Ok(None);
        };
        let Some(provider) = (self.build_provider)(key) else {
            return Err(self.factory_missing_error());
        };
        ring.acquire_lease(idx);
        let lease = KeyLease::new(Arc::clone(&self.ring), idx);
        Ok(Some((idx, lease, provider)))
    }

    /// Error returned when a ring slot resolves to a provider id whose
    /// fallible factory has no construction path.
    fn factory_missing_error(&self) -> ProviderError {
        ProviderError::Other {
            provider: self.provider_id.clone(),
            message: format!(
                "provider '{}' has no factory for the selected key",
                self.provider_id
            ),
            status: None,
            body: None,
        }
    }

    /// Get the next available key, build a provider, and call `try_provider`.
    /// On exhaustible errors, marks the key and loops. On non-exhaustible
    /// errors, returns immediately. When all keys are exhausted, returns
    /// the last exhaustible provider error, preserving quota/credits and auth
    /// failures instead of masking them as a synthetic rate limit.
    ///
    /// `model` enables model-scoped cooldowns: on per-model providers, a
    /// rate-limit exhaustion only benches the key for this model, and the
    /// all-exhausted wait loop consults model-scoped retry times.
    async fn try_with_rotation<F, Fut, T>(
        &self,
        model: &str,
        try_provider: F,
    ) -> Result<T, ProviderError>
    where
        F: Fn(usize, Arc<dyn LlmProvider>, KeyLease) -> Fut,
        Fut: std::future::Future<Output = Result<T, ProviderError>>,
    {
        let mut retry_count: u32 = 0;
        let mut last_exhaustible_error: Option<ProviderError> = None;

        loop {
            // Get the next available key (lock scope ends before any .await).
            let provider = self.next_available_provider_for_model(model)?;

            let (active_idx, lease, provider) = match provider {
                Some(selection) => selection,
                None => {
                    // All keys exhausted (for this model). Read the current
                    // shortest cooldown fresh from the key ring each cycle
                    // (cooldowns can change between cycles if different keys
                    // are exhausted with different durations by concurrent
                    // requests).
                    let (should_wait, retry_secs) = {
                        let ring = self
                            .ring
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if ring.is_empty() {
                            (false, 60)
                        } else if model.is_empty() {
                            let s = ring.earliest_retry_secs().unwrap_or(60);
                            (s <= MAX_COOLDOWN_WAIT, s)
                        } else {
                            let s = ring
                                .earliest_retry_secs_for_model(model)
                                // Keys cooled for other models can still serve
                                // this one; the ring only returns None above
                                // when every key is blocked here, so this
                                // fallback exists for the empty-ring edge.
                                .unwrap_or(60);
                            (s <= MAX_COOLDOWN_WAIT, s)
                        }
                    };

                    if should_wait && retry_count < MAX_COOLDOWN_RETRIES && !self.skip_recovery_loop
                    {
                        retry_count += 1;
                        tracing::info!(
                            "KeyRotatingProvider: all keys exhausted, \
                             waiting {}s for cooldown (retry {}/{})",
                            retry_secs,
                            retry_count,
                            MAX_COOLDOWN_RETRIES,
                        );
                        tokio::time::sleep(Duration::from_secs(retry_secs)).await;
                        continue;
                    }

                    if let Some(last_error) = last_exhaustible_error.take() {
                        // Do not turn a pool of rejected/creditless keys into
                        // a misleading synthetic rate limit. The caller needs
                        // the actual terminal class to decide whether to
                        // reauthenticate, add credits, or wait for a quota
                        // reset. Genuine RateLimited errors retain the
                        // earliest cooldown hint below.
                        match last_error {
                            ProviderError::RateLimited { .. } => {
                                return Err(ProviderError::RateLimited {
                                    provider: self.provider_id.clone(),
                                    retry_after: Some(retry_secs),
                                });
                            }
                            other => return Err(other),
                        }
                    }
                    return Err(ProviderError::RateLimited {
                        provider: self.provider_id.clone(),
                        retry_after: Some(retry_secs),
                    });
                }
            };

            match try_provider(active_idx, provider, lease).await {
                Ok(response) => return Ok(response),
                Err(err) => {
                    let profile = self.profiles.profile_for(&self.provider_id);
                    let Some(signal) = key_exhaust_signal(&err, profile) else {
                        return Err(err);
                    };
                    last_exhaustible_error = Some(err.clone());

                    // Mark the active key as exhausted (brief lock).
                    {
                        let mut ring = self
                            .ring
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let msg = error_message(&err);
                        let decision = key_cooldown(&err, signal, profile);
                        let final_cooldown = decision.secs;
                        let scope_model = decision.per_model.then_some(model);
                        let reason = match signal {
                            KeyExhaustSignal::Quota => CooldownReason::Quota,
                            KeyExhaustSignal::RateLimit => CooldownReason::RateLimit,
                            KeyExhaustSignal::Auth => CooldownReason::Auth,
                        };

                        // Mark the exact slot selected before the await. A
                        // concurrent request may have advanced or changed the
                        // ring while this provider call was in flight; picking
                        // the first currently-active slot would exhaust the
                        // wrong credential.
                        ring.mark_exhausted_for_model_with_reason(
                            active_idx,
                            final_cooldown,
                            Some(msg.to_string()),
                            scope_model,
                            Some(reason),
                        );

                        // Persist cooldown state immediately so a 12-hour
                        // cooldown survives an app restart 10 hours in.
                        if let Some(ref persist_path) = self.state_path {
                            ring.save_to_file(persist_path);
                        }

                        // Rotation is a fallback, not extra throughput. The
                        // ring re-dispatches on the next key so a rate-limited
                        // credential stays invisible and the user does not get
                        // switched to a different model — but on a provider
                        // whose ceiling is partly shared capacity (NVIDIA's
                        // limit is "dependent on model, use-case and the amount
                        // of current overall traffic using the same access")
                        // a second key only adds headroom when it belongs to a
                        // different account/organization. Name the model and
                        // the keys left so a silent hand-off is traceable.
                        // Only promise a hand-off while one is actually
                        // possible: with every key spent there is nothing left
                        // in this provider to hand off to.
                        let keys_left = ring.active_count();
                        let handoff = if keys_left > 0 {
                            "same model continues on the next key"
                        } else {
                            "no keys left on this provider"
                        };
                        tracing::info!(
                            "KeyRotatingProvider: {} key#{} exhausted for {} \
                             ({}s cooldown); {} of {} keys still usable, {}",
                            self.provider_id,
                            active_idx,
                            model,
                            final_cooldown,
                            keys_left,
                            ring.len(),
                            handoff,
                        );
                    }
                }
            }
        }
    }
}

#[async_trait]
impl LlmProvider for KeyRotatingProvider {
    fn id(&self) -> &ProviderId {
        &self.provider_id
    }

    fn name(&self) -> &str {
        &self.provider_name
    }

    async fn create_message(
        &self,
        request: ProviderRequest,
    ) -> Result<ProviderResponse, ProviderError> {
        let key_capacity = Arc::clone(&self.key_capacity);
        let local_quota = self.local_quota;
        let model = request.model.clone();
        self.try_with_rotation(&model, |key_idx, provider, lease| {
            let req = request.clone();
            let key_capacity = Arc::clone(&key_capacity);
            async move {
                let _lease = lease;
                if let Ok(mut state) = key_capacity.lock() {
                    state.record_usage(key_idx, local_quota, 1, 0);
                }
                let mut response = provider.create_message(req).await?;
                if let Ok(mut state) = key_capacity.lock() {
                    if let Some(mut observation) = response.rate_limit {
                        observation.key_idx = Some(key_idx);
                        state.observe(key_idx, observation);
                        response.rate_limit = Some(observation);
                    }
                    state.record_usage(key_idx, local_quota, 0, response.usage.total());
                }
                Ok(response)
            }
        })
        .await
    }

    async fn create_message_stream(
        &self,
        request: ProviderRequest,
    ) -> Result<Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send>>, ProviderError>
    {
        let key_capacity = Arc::clone(&self.key_capacity);
        let local_quota = self.local_quota;
        let model = request.model.clone();
        self.try_with_rotation(&model, |key_idx, provider, lease| {
            let req = request.clone();
            let key_capacity = Arc::clone(&key_capacity);
            async move {
                if let Ok(mut state) = key_capacity.lock() {
                    state.record_usage(key_idx, local_quota, 1, 0);
                }
                let stream = provider.create_message_stream(req).await?;
                let capacity_for_stream = Arc::clone(&key_capacity);
                let mut pending_tokens = 0u64;
                let stream = stream.map(move |result| {
                    if let Ok(event) = &result {
                        match event {
                            StreamEvent::RateLimitHeaders {
                                tokens_pct_used,
                                requests_pct_used,
                                retry_after_secs,
                                reset_at_unix,
                                ..
                            } => {
                                let observation = RateLimitObservation {
                                    key_idx: Some(key_idx),
                                    tokens_pct_used: Some(*tokens_pct_used),
                                    requests_pct_used: Some(*requests_pct_used),
                                    retry_after_secs: *retry_after_secs,
                                    reset_at_unix: *reset_at_unix,
                                };
                                if let Ok(mut state) = capacity_for_stream.lock() {
                                    state.observe(key_idx, observation);
                                }
                            }
                            StreamEvent::MessageDelta {
                                usage: Some(usage), ..
                            } => {
                                pending_tokens = usage.total();
                            }
                            StreamEvent::MessageStop => {
                                if let Ok(mut state) = capacity_for_stream.lock() {
                                    state.record_usage(key_idx, local_quota, 0, pending_tokens);
                                }
                                pending_tokens = 0;
                            }
                            _ => {}
                        }
                    }
                    result.map(|event| match event {
                        StreamEvent::RateLimitHeaders {
                            provider_id,
                            tokens_pct_used,
                            requests_pct_used,
                            retry_after_secs,
                            reset_at_unix,
                            ..
                        } => StreamEvent::RateLimitHeaders {
                            provider_id,
                            tokens_pct_used,
                            requests_pct_used,
                            retry_after_secs,
                            reset_at_unix,
                            key_idx: Some(key_idx),
                        },
                        other => other,
                    })
                });
                let leased = LeasedStream {
                    inner: Box::pin(stream),
                    _lease: lease,
                };
                Ok(Box::pin(leased)
                    as Pin<
                        Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send>,
                    >)
            }
        })
        .await
    }

    async fn discover_models(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        let key = {
            let mut ring = self
                .ring
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            ring.next_available().map(|(_, k)| k.to_string())
        };
        match key {
            Some(k) => match (self.build_provider)(&k) {
                Some(provider) => provider.discover_models().await,
                None => Err(self.factory_missing_error()),
            },
            None => Ok(Vec::new()),
        }
    }

    async fn health_check(&self) -> Result<ProviderStatus, ProviderError> {
        // Snapshot each currently-available key once. `next_available()`
        // round-robins and never removes a key on a health-check failure, so
        // looping until it returns None would cycle forever when all keys are
        // reachable but unhealthy.
        let keys = match self.ring.lock() {
            Ok(mut ring) => {
                let active = ring.active_count();
                let mut keys = Vec::with_capacity(active);
                for _ in 0..active {
                    if let Some((_, key)) = ring.next_available() {
                        keys.push(key.to_string());
                    } else {
                        break;
                    }
                }
                keys
            }
            Err(_) => Vec::new(),
        };
        let mut last_status: Result<ProviderStatus, ProviderError> =
            Ok(ProviderStatus::Unavailable {
                reason: "no keys configured".to_string(),
            });
        for key in keys {
            let Some(provider) = (self.build_provider)(&key) else {
                last_status = Err(self.factory_missing_error());
                continue;
            };
            match provider.health_check().await {
                Ok(ProviderStatus::Healthy) => return Ok(ProviderStatus::Healthy),
                Ok(other) => last_status = Ok(other),
                Err(error) => last_status = Err(error),
            }
        }
        last_status
    }

    fn key_ring_status(&self) -> Option<(usize, usize, Option<u64>)> {
        if let Ok(mut ring) = self.ring.lock() {
            ring.prune_expired();
        } else {
            return None;
        }
        let active = self.active_key_count();
        let exhausted = self.exhausted_key_count();
        let retry = self.ring.lock().ok()?.earliest_retry_secs();
        Some((active, active + exhausted, retry))
    }

    fn mark_key_healthy(&self, _upstream_id: Option<&str>, key_idx: usize) -> bool {
        // A credential probe must not clear a rate-limit or quota cooldown set
        // by a live request; it only clears a credential (auth) cooldown.
        let ok = match self.ring.lock() {
            Ok(mut ring) => ring.mark_credential_healthy(key_idx),
            Err(_) => false,
        };
        // Persist the cleared cooldown so a restart doesn't resurrect stale
        // exhaustion state from a previous session. Without this the health
        // poller clears the key in memory every startup probe, but the disk
        // file still carries the original cooldown and re-applies it on the
        // next launch (the remaining-seconds value is relative to NOW, not
        // to when the original exhaustion happened).
        if ok {
            if let Some(ref persist_path) = self.state_path {
                if let Ok(ring) = self.ring.lock() {
                    ring.save_to_file(persist_path);
                }
            }
        }
        ok
    }

    fn mark_key_exhausted(
        &self,
        _upstream_id: Option<&str>,
        key_idx: usize,
        cooldown_secs: u64,
        reason: Option<String>,
    ) -> bool {
        match self.ring.lock() {
            Ok(mut ring) => {
                // The LlmProvider hook is called by the health poller with a
                // credential verdict, so tag the cooldown as an auth failure.
                let changed = ring.mark_exhausted_for_model_with_reason(
                    key_idx,
                    cooldown_secs,
                    reason,
                    None,
                    Some(CooldownReason::Auth),
                );
                if changed {
                    if let Some(ref persist_path) = self.state_path {
                        ring.save_to_file(persist_path);
                    }
                }
                changed
            }
            Err(_) => false,
        }
    }

    fn capabilities(&self) -> ProviderCapabilities {
        let key = {
            let mut ring = self
                .ring
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            ring.next_available().map(|(_, k)| k.to_string())
        };
        let provider = key.and_then(|k| (self.build_provider)(&k));
        match provider {
            Some(provider) => provider.capabilities(),
            None => ProviderCapabilities {
                streaming: true,
                tool_calling: true,
                thinking: false,
                image_input: false,
                pdf_input: false,
                audio_input: false,
                video_input: false,
                caching: false,
                structured_output: false,
                system_prompt_style: SystemPromptStyle::SystemMessage,
            },
        }
    }

    fn tool_calling_for(&self, model: &str) -> Option<bool> {
        let key = {
            let mut ring = self
                .ring
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            ring.next_available().map(|(_, k)| k.to_string())
        };
        key.and_then(|k| (self.build_provider)(&k)?.tool_calling_for(model))
    }

    fn max_tokens_cap_for(&self, model: &str) -> Option<u32> {
        let key = {
            let mut ring = self
                .ring
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            ring.next_available().map(|(_, k)| k.to_string())
        };
        key.and_then(|k| (self.build_provider)(&k)?.max_tokens_cap_for(model))
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider_types::{RateLimitObservation, StopReason};
    use clawde_core::types::{Message, UsageInfo};
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A mock provider that can be configured to fail or succeed.
    struct MockProvider {
        id: ProviderId,
        name: String,
        fail_with: Option<ProviderError>,
        /// When set, `fail_with` only applies to requests for this model;
        /// other models succeed.
        fail_on_model: Option<String>,
        call_count: Arc<AtomicUsize>,
        delay: Duration,
        rate_limit: Option<RateLimitObservation>,
        /// When set, records the model of each dispatch so a test can assert
        /// the model never changes across a key hand-off.
        seen_models: Option<Arc<Mutex<Vec<String>>>>,
        /// When set, emulates a per-key rate limit: the first `budget` calls
        /// succeed and every later call answers 429, the way a key whose RPM
        /// window is full does. Models the request's real failure mode so a
        /// test can drive a whole busy session, not just one hand-off.
        rpm_budget: Option<usize>,
    }

    #[async_trait]
    impl LlmProvider for MockProvider {
        fn id(&self) -> &ProviderId {
            &self.id
        }
        fn name(&self) -> &str {
            &self.name
        }

        async fn create_message(
            &self,
            request: ProviderRequest,
        ) -> Result<ProviderResponse, ProviderError> {
            let calls = self.call_count.fetch_add(1, Ordering::SeqCst) + 1;
            if let Some(seen) = &self.seen_models {
                seen.lock()
                    .expect("model recording mutex")
                    .push(request.model.clone());
            }
            if let Some(budget) = self.rpm_budget {
                if calls > budget {
                    return Err(ProviderError::RateLimited {
                        provider: self.id.clone(),
                        retry_after: Some(RPM_WINDOW_SECS),
                    });
                }
            }
            if !self.delay.is_zero() {
                tokio::time::sleep(self.delay).await;
            }
            if let Some(ref err) = self.fail_with {
                if self
                    .fail_on_model
                    .as_deref()
                    .is_none_or(|m| m == request.model)
                {
                    return Err(err.clone());
                }
            }
            Ok(ProviderResponse {
                id: "mock".into(),
                model: request.model,
                content: vec![],
                stop_reason: StopReason::EndTurn,
                usage: UsageInfo::default(),
                rate_limit: self.rate_limit,
            })
        }

        async fn create_message_stream(
            &self,
            _request: ProviderRequest,
        ) -> Result<
            Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send>>,
            ProviderError,
        > {
            self.call_count.fetch_add(1, Ordering::SeqCst);
            if !self.delay.is_zero() {
                tokio::time::sleep(self.delay).await;
            }
            if let Some(ref err) = self.fail_with {
                return Err(err.clone());
            }
            let events = self
                .rate_limit
                .map(|observation| {
                    vec![Ok(StreamEvent::RateLimitHeaders {
                        provider_id: "mock".into(),
                        tokens_pct_used: observation.tokens_pct_used.unwrap_or(0.0),
                        requests_pct_used: observation.requests_pct_used.unwrap_or(0.0),
                        retry_after_secs: observation.retry_after_secs,
                        reset_at_unix: observation.reset_at_unix,
                        key_idx: observation.key_idx,
                    })]
                })
                .unwrap_or_default();
            let stream = futures::stream::iter(events);
            Ok(Box::pin(stream))
        }

        async fn health_check(&self) -> Result<ProviderStatus, ProviderError> {
            if self.fail_with.is_some() {
                Ok(ProviderStatus::Unavailable {
                    reason: "mock fail".into(),
                })
            } else {
                Ok(ProviderStatus::Healthy)
            }
        }

        fn capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities {
                streaming: true,
                tool_calling: true,
                thinking: false,
                image_input: false,
                pdf_input: false,
                audio_input: false,
                video_input: false,
                caching: false,
                structured_output: false,
                system_prompt_style: SystemPromptStyle::SystemMessage,
            }
        }
    }

    fn dummy_request() -> ProviderRequest {
        ProviderRequest {
            model: "test-model".into(),
            messages: vec![Message::user("hello")],
            system_prompt: None,
            tools: vec![],
            max_tokens: 100,
            temperature: None,
            top_p: None,
            top_k: None,
            stop_sequences: vec![],
            thinking: None,
            effort_level: None,
            provider_options: serde_json::Value::Null,
            strict_route: false,
            routing_hints: Default::default(),
        }
    }

    fn build_mock_provider(
        key: &str,
        fail: Option<ProviderError>,
        counters: &Arc<Vec<Arc<AtomicUsize>>>,
    ) -> Arc<dyn LlmProvider> {
        build_mock_provider_with_observation(key, fail, counters, None)
    }

    fn build_mock_provider_with_observation(
        key: &str,
        fail: Option<ProviderError>,
        counters: &Arc<Vec<Arc<AtomicUsize>>>,
        rate_limit: Option<RateLimitObservation>,
    ) -> Arc<dyn LlmProvider> {
        let idx: usize = key
            .chars()
            .last()
            .and_then(|c| c.to_digit(10))
            .map(|d| d as usize)
            .unwrap_or(0);
        let counter = if idx < counters.len() {
            counters[idx].clone()
        } else {
            Arc::new(AtomicUsize::new(0))
        };
        Arc::new(MockProvider {
            id: ProviderId::new("mock"),
            name: format!("mock-{}", key),
            fail_with: fail,
            fail_on_model: None,
            call_count: counter,
            delay: Duration::ZERO,
            rate_limit,
            seen_models: None,
            rpm_budget: None,
        })
    }

    /// How long a [`MockProvider`] with an `rpm_budget` asks the ring to bench
    /// the key for, in seconds. Only the tests' own choice of number: NVIDIA
    /// sends no rate-limit headers at all (`respects_retry_after: false`), so
    /// nothing here models an observable upstream value. Kept below a minute so
    /// an exhausted pool does not wait out a real window inside a test.
    const RPM_WINDOW_SECS: u64 = 45;

    /// Like [`build_mock_provider`] but also records the model of every
    /// dispatch, so a test can assert the model never changes across a key
    /// hand-off.
    fn build_mock_provider_recording(
        key: &str,
        fail: Option<ProviderError>,
        counters: &Arc<Vec<Arc<AtomicUsize>>>,
        seen: Arc<Mutex<Vec<String>>>,
    ) -> Arc<dyn LlmProvider> {
        let idx: usize = key
            .chars()
            .last()
            .and_then(|c| c.to_digit(10))
            .map(|d| d as usize)
            .unwrap_or(0);
        let counter = counters
            .get(idx)
            .cloned()
            .unwrap_or_else(|| Arc::new(AtomicUsize::new(0)));
        Arc::new(MockProvider {
            id: ProviderId::new("mock"),
            name: format!("mock-{key}"),
            fail_with: fail,
            fail_on_model: None,
            call_count: counter,
            delay: Duration::ZERO,
            rate_limit: None,
            seen_models: Some(seen),
            rpm_budget: None,
        })
    }

    /// [`build_mock_provider_recording`] with a per-key request budget, so a
    /// test can run a whole session against keys that dry up mid-way the way a
    /// full RPM window does.
    fn build_mock_provider_budgeted(
        key: &str,
        rpm_budget: Option<usize>,
        counters: &Arc<Vec<Arc<AtomicUsize>>>,
        seen: Arc<Mutex<Vec<String>>>,
    ) -> Arc<dyn LlmProvider> {
        let idx: usize = key
            .chars()
            .last()
            .and_then(|c| c.to_digit(10))
            .map(|d| d as usize)
            .unwrap_or(0);
        let counter = counters
            .get(idx)
            .cloned()
            .unwrap_or_else(|| Arc::new(AtomicUsize::new(0)));
        Arc::new(MockProvider {
            id: ProviderId::new("mock"),
            name: format!("mock-{key}"),
            fail_with: None,
            fail_on_model: None,
            call_count: counter,
            delay: Duration::ZERO,
            rate_limit: None,
            seen_models: Some(seen),
            rpm_budget,
        })
    }

    #[tokio::test]
    async fn single_key_success() {
        let counters = Arc::new(vec![Arc::new(AtomicUsize::new(0))]);
        let build = {
            let c = counters.clone();
            move |key: &str| build_mock_provider(key, None, &c)
        };

        let provider = KeyRotatingProvider::new("mock", "Mock", vec!["key0".into()], build);

        let result = provider.create_message(dummy_request()).await;
        assert!(result.is_ok());
        assert_eq!(counters[0].load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn key_slot_attribution_is_added_to_completed_and_streaming_metadata() {
        let counters = Arc::new(vec![
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        ]);
        let observation = RateLimitObservation {
            key_idx: None,
            tokens_pct_used: Some(0.91),
            requests_pct_used: None,
            retry_after_secs: Some(7),
            reset_at_unix: None,
        };
        let build = {
            let counters = counters.clone();
            move |key: &str| {
                build_mock_provider_with_observation(key, None, &counters, Some(observation))
            }
        };
        let provider =
            KeyRotatingProvider::new("mock", "Mock", vec!["key0".into(), "key1".into()], build);

        let response = provider
            .create_message(dummy_request())
            .await
            .expect("completed response");
        assert_eq!(response.rate_limit.and_then(|value| value.key_idx), Some(0));

        let mut stream = provider
            .create_message_stream(dummy_request())
            .await
            .expect("stream response");
        let event = stream
            .next()
            .await
            .expect("rate-limit event")
            .expect("successful event");
        assert!(matches!(
            event,
            StreamEvent::RateLimitHeaders {
                key_idx: Some(1),
                ..
            }
        ));
    }

    #[tokio::test]
    async fn key_capacity_demotes_recently_used_key_without_starving_it() {
        let counters = Arc::new(vec![
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        ]);
        let high = RateLimitObservation {
            key_idx: None,
            tokens_pct_used: Some(0.96),
            requests_pct_used: None,
            retry_after_secs: None,
            reset_at_unix: None,
        };
        let low = RateLimitObservation {
            key_idx: None,
            tokens_pct_used: Some(0.10),
            requests_pct_used: None,
            retry_after_secs: None,
            reset_at_unix: None,
        };
        let build = {
            let counters = counters.clone();
            move |key: &str| {
                let observation = if key == "key0" { high } else { low };
                build_mock_provider_with_observation(key, None, &counters, Some(observation))
            }
        };
        let provider =
            KeyRotatingProvider::new("mock", "Mock", vec!["key0".into(), "key1".into()], build);

        // First call records key0 as critically utilized. The next two calls
        // should prefer key1, but key0 remains eligible rather than skipped.
        provider
            .create_message(dummy_request())
            .await
            .expect("first response");
        provider
            .create_message(dummy_request())
            .await
            .expect("second response");
        provider
            .create_message(dummy_request())
            .await
            .expect("third response");

        assert_eq!(counters[0].load(Ordering::SeqCst), 1);
        assert_eq!(counters[1].load(Ordering::SeqCst), 2);
    }

    #[test]
    fn local_budget_usage_demotes_key_and_headers_take_precedence() {
        let mut state = KeyCapacityState::new(2);
        let quota = LocalQuota::requests(2, 60);
        state.record_usage(0, Some(quota), 1, 0);
        assert_eq!(
            state.rank_for(0, Some(quota)),
            0,
            "one of two used is neutral"
        );
        state.record_usage(0, Some(quota), 1, 0);
        assert_eq!(state.rank_for(0, Some(quota)), 3, "at the cap is critical");
        assert_eq!(
            state.rank_for(1, Some(quota)),
            0,
            "untouched key stays normal"
        );
        // Fresh provider headers win over the local estimate.
        state.observe(
            0,
            RateLimitObservation {
                key_idx: Some(0),
                tokens_pct_used: Some(0.10),
                requests_pct_used: None,
                retry_after_secs: None,
                reset_at_unix: None,
            },
        );
        assert_eq!(state.rank_for(0, Some(quota)), 0);
        // A zero-quota request records nothing.
        state.record_usage(1, None, 5, 500);
        assert!(state.local_usage[1].is_none());
    }

    #[test]
    fn local_budget_usage_persists_and_restores_by_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mock.budget.json");
        let quota = LocalQuota::requests(4, 60);
        let keys = vec!["key0".to_string(), "key1".to_string()];
        {
            let mut state =
                KeyCapacityState::new(2).with_persistence(keys.clone(), Some(path.clone()));
            state.record_usage(1, Some(quota), 4, 0);
            assert!(path.exists(), "budget state must be written");
        }
        let restored = KeyCapacityState::new(2).with_persistence(keys, Some(path));
        assert_eq!(restored.rank_for(0, Some(quota)), 0);
        assert_eq!(restored.rank_for(1, Some(quota)), 3);
    }

    #[test]
    fn key_capacity_reset_expiry_restores_normal_rank() {
        let mut state = KeyCapacityState::new(1);
        state.observe(
            0,
            RateLimitObservation {
                key_idx: Some(0),
                tokens_pct_used: Some(0.99),
                requests_pct_used: None,
                retry_after_secs: None,
                reset_at_unix: Some(current_unix_secs().saturating_sub(1)),
            },
        );
        assert_eq!(
            state.rank_for(0, None),
            0,
            "expired reset must not demote the key"
        );
    }

    #[tokio::test]
    async fn rotates_on_quota_exceeded() {
        let counters = Arc::new(vec![
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        ]);

        let key1_fail = ProviderError::QuotaExceeded {
            provider: ProviderId::new("mock"),
            message: "quota exceeded".into(),
        };

        let build = {
            let c = counters.clone();
            move |key: &str| {
                let fail = if key == "key0" {
                    Some(key1_fail.clone())
                } else {
                    None
                };
                build_mock_provider(key, fail, &c)
            }
        };

        let provider =
            KeyRotatingProvider::new("mock", "Mock", vec!["key0".into(), "key1".into()], build);

        let result = provider.create_message(dummy_request()).await;
        assert!(result.is_ok(), "should succeed on key1 after key0 fails");
        assert_eq!(counters[0].load(Ordering::SeqCst), 1);
        assert_eq!(counters[1].load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn all_keys_exhausted_returns_error() {
        let counters = Arc::new(vec![
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        ]);

        let fail_err = ProviderError::QuotaExceeded {
            provider: ProviderId::new("mock"),
            message: "out of quota".into(),
        };

        let build = {
            let c = counters.clone();
            move |_key: &str| build_mock_provider("key", Some(fail_err.clone()), &c)
        };

        let provider =
            KeyRotatingProvider::new("mock", "Mock", vec!["key0".into(), "key1".into()], build);

        let result = provider.create_message(dummy_request()).await;
        assert!(result.is_err());
        match result.unwrap_err() {
            ProviderError::QuotaExceeded { message, .. } => {
                assert_eq!(message, "out of quota");
            }
            other => panic!("expected QuotaExceeded, got {:?}", other),
        }
    }

    #[tokio::test]
    async fn non_exhaustible_error_passthrough() {
        let counters = Arc::new(vec![Arc::new(AtomicUsize::new(0))]);

        let fail_err = ProviderError::InvalidRequest {
            provider: ProviderId::new("mock"),
            message: "bad request".into(),
        };

        let build = {
            let c = counters.clone();
            move |_key: &str| build_mock_provider("key", Some(fail_err.clone()), &c)
        };

        let provider = KeyRotatingProvider::new("mock", "Mock", vec!["key1".into()], build);

        let result = provider.create_message(dummy_request()).await;
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            ProviderError::InvalidRequest { .. }
        ));
    }

    #[tokio::test]
    async fn empty_key_ring_returns_error() {
        let build = |_: &str| -> Arc<dyn LlmProvider> { unreachable!() };

        let provider = KeyRotatingProvider::new("mock", "Mock", vec![] as Vec<String>, build);

        let result = provider.create_message(dummy_request()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn missing_factory_returns_error_without_benching_the_key() {
        let provider =
            KeyRotatingProvider::new_with_factory("mock", "Mock", vec!["key0".into()], |_| None);

        let result = provider.create_message(dummy_request()).await;
        assert!(matches!(result.unwrap_err(), ProviderError::Other { .. }));
        assert_eq!(provider.active_key_count(), 1);
    }

    #[tokio::test]
    async fn key_statuses_reflect_state() {
        let counters = Arc::new(vec![
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        ]);

        let fail_err = ProviderError::QuotaExceeded {
            provider: ProviderId::new("mock"),
            message: "quota".into(),
        };

        let build = {
            let c = counters.clone();
            move |key: &str| {
                let fail = if key == "key0" {
                    Some(fail_err.clone())
                } else {
                    None
                };
                build_mock_provider(key, fail, &c)
            }
        };

        let provider =
            KeyRotatingProvider::new("mock", "Mock", vec!["key0".into(), "key1".into()], build);

        let _ = provider.create_message(dummy_request()).await;

        let statuses = provider.key_statuses();
        assert_eq!(statuses.len(), 2);
        assert!(!statuses[0].active, "key0 should be exhausted");
        assert_eq!(statuses[0].last_error.as_deref(), Some("quota"));
        assert!(statuses[1].active, "key1 should be active");
    }

    #[tokio::test]
    async fn stream_rotates_on_connection_error() {
        let counters = Arc::new(vec![
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        ]);

        let fail_err = ProviderError::QuotaExceeded {
            provider: ProviderId::new("mock"),
            message: "quota exceeded".into(),
        };

        let build = {
            let c = counters.clone();
            move |key: &str| {
                let fail = if key == "key0" {
                    Some(fail_err.clone())
                } else {
                    None
                };
                build_mock_provider(key, fail, &c)
            }
        };

        let provider =
            KeyRotatingProvider::new("mock", "Mock", vec!["key0".into(), "key1".into()], build);

        let result = provider.create_message_stream(dummy_request()).await;
        assert!(result.is_ok(), "stream should succeed on key1");
        assert_eq!(counters[0].load(Ordering::SeqCst), 1);
        assert_eq!(counters[1].load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn health_check_terminates_when_all_active_keys_are_unhealthy() {
        let counters = Arc::new(vec![
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        ]);
        let fail = ProviderError::Other {
            provider: ProviderId::new("mock"),
            message: "unavailable".into(),
            status: None,
            body: None,
        };
        let build = {
            let counters = counters.clone();
            move |key: &str| build_mock_provider(key, Some(fail.clone()), &counters)
        };
        let provider =
            KeyRotatingProvider::new("mock", "Mock", vec!["key0".into(), "key1".into()], build);
        let result =
            tokio::time::timeout(Duration::from_millis(100), provider.health_check()).await;
        assert!(result.is_ok(), "health check must make one bounded pass");
        assert!(
            result.unwrap().is_ok(),
            "unhealthy status is still a completed check"
        );
    }

    #[tokio::test]
    async fn health_poll_exhaustion_persists_across_restart() {
        let _home = crate::test_support::TestHome::new();
        let counters = Arc::new(vec![Arc::new(AtomicUsize::new(0))]);
        let build = {
            let counters = counters.clone();
            move |key: &str| build_mock_provider(key, None, &counters)
        };
        let provider = KeyRotatingProvider::new_with_persistence(
            "mock-health",
            "Mock",
            vec!["key0".into()],
            build,
        );
        assert!(provider.mark_key_exhausted(
            None,
            0,
            60,
            Some("Invalid API key (HTTP 401)".into())
        ));
        let restored = KeyRotatingProvider::new_with_persistence(
            "mock-health",
            "Mock",
            vec!["key0".into()],
            {
                let counters = counters.clone();
                move |key: &str| build_mock_provider(key, None, &counters)
            },
        );
        let statuses = restored.key_statuses();
        assert!(!statuses[0].active);
        assert_eq!(
            statuses[0].last_error.as_deref(),
            Some("Invalid API key (HTTP 401)")
        );
    }

    #[tokio::test]
    async fn health_check_skips_exhausted_keys() {
        let counters = Arc::new(vec![
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        ]);

        let fail_err = ProviderError::QuotaExceeded {
            provider: ProviderId::new("mock"),
            message: "quota".into(),
        };

        let build = {
            let c = counters.clone();
            move |key: &str| {
                let fail = if key == "key0" {
                    Some(fail_err.clone())
                } else {
                    None
                };
                build_mock_provider(key, fail, &c)
            }
        };

        let provider =
            KeyRotatingProvider::new("mock", "Mock", vec!["key0".into(), "key1".into()], build);

        // Exhaust key0
        let _ = provider.create_message(dummy_request()).await;

        // Health check should succeed on key1
        let status = provider.health_check().await;
        assert!(matches!(status, Ok(ProviderStatus::Healthy)));
    }

    // -----------------------------------------------------------------------
    // Integration tests
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn other_with_429_classified_as_rate_limit() {
        // ProviderError::Other with HTTP 429 should trigger rotation
        // (treated as rate-limit) and pass the body to cooldown estimator.
        let counters = Arc::new(vec![
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        ]);

        let body_err = "{\"error\":{\"message\":\"rate limit exceeded\",\"retry_after\":120}}";
        let key0_err = ProviderError::Other {
            provider: ProviderId::new("mock"),
            message: "rate limit exceeded".into(),
            status: Some(429),
            body: Some(body_err.to_string()),
        };

        let build = {
            let c = counters.clone();
            move |key: &str| {
                let fail = if key == "key0" {
                    Some(key0_err.clone())
                } else {
                    None
                };
                build_mock_provider(key, fail, &c)
            }
        };

        let provider =
            KeyRotatingProvider::new("mock", "Mock", vec!["key0".into(), "key1".into()], build);

        let result = provider.create_message(dummy_request()).await;
        assert!(
            result.is_ok(),
            "should succeed on key1 after key0 fails with 429"
        );
        assert_eq!(counters[0].load(Ordering::SeqCst), 1);
        assert_eq!(counters[1].load(Ordering::SeqCst), 1);

        let statuses = provider.key_statuses();
        assert!(!statuses[0].active, "key0 should be exhausted");
        assert!(statuses[1].active, "key1 should be active");
    }

    #[tokio::test]
    async fn other_with_401_classified_as_auth() {
        // ProviderError::Other with HTTP 401 should trigger rotation
        // (treated as auth failure).
        let counters = Arc::new(vec![
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        ]);

        let key0_err = ProviderError::Other {
            provider: ProviderId::new("mock"),
            message: "unauthorized".into(),
            status: Some(401),
            body: None,
        };

        let build = {
            let c = counters.clone();
            move |key: &str| {
                let fail = if key == "key0" {
                    Some(key0_err.clone())
                } else {
                    None
                };
                build_mock_provider(key, fail, &c)
            }
        };

        let provider =
            KeyRotatingProvider::new("mock", "Mock", vec!["key0".into(), "key1".into()], build);

        let result = provider.create_message(dummy_request()).await;
        assert!(
            result.is_ok(),
            "should succeed on key1 after key0 fails with 401"
        );

        let statuses = provider.key_statuses();
        assert!(!statuses[0].active, "key0 should be exhausted");
        assert!(statuses[1].active, "key1 should be active");
    }

    #[tokio::test]
    async fn other_without_http_status_not_rotated() {
        // ProviderError::Other without an HTTP status code should NOT
        // trigger rotation — it might be a non-exhaust error.
        let counters = Arc::new(vec![Arc::new(AtomicUsize::new(0))]);

        let key0_err = ProviderError::Other {
            provider: ProviderId::new("mock"),
            message: "unknown error".into(),
            status: None,
            body: None,
        };

        let build = {
            let c = counters.clone();
            move |key: &str| {
                let fail = if key == "key0" {
                    Some(key0_err.clone())
                } else {
                    None
                };
                build_mock_provider(key, fail, &c)
            }
        };

        let provider = KeyRotatingProvider::new("mock", "Mock", vec!["key0".into()], build);

        // Should fail without rotating (single key, but Other without status
        // is not an exhaust signal).
        let result = provider.create_message(dummy_request()).await;
        assert!(result.is_err(), "Other without status should not rotate");
        // Key should still be active (not marked exhausted).
        assert_eq!(counters[0].load(Ordering::SeqCst), 1);
        let statuses = provider.key_statuses();
        assert!(statuses[0].active, "key should still be active");
    }

    fn build_delayed_mock_provider(
        key: &str,
        fail: Option<ProviderError>,
        counters: &Arc<Vec<Arc<AtomicUsize>>>,
        delay: Duration,
    ) -> Arc<dyn LlmProvider> {
        let idx = key
            .chars()
            .last()
            .and_then(|c| c.to_digit(10))
            .map(|d| d as usize)
            .unwrap_or(0);
        let counter = counters
            .get(idx)
            .cloned()
            .unwrap_or_else(|| Arc::new(AtomicUsize::new(0)));
        Arc::new(MockProvider {
            id: ProviderId::new("mock"),
            name: format!("mock-{}", key),
            fail_with: fail,
            fail_on_model: None,
            call_count: counter,
            delay,
            rate_limit: None,
            seen_models: None,
            rpm_budget: None,
        })
    }

    #[tokio::test]
    async fn least_busy_selection_avoids_a_key_with_an_in_flight_request() {
        let counters = Arc::new(vec![
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        ]);
        let build = {
            let counters = counters.clone();
            move |key: &str| {
                let delay = if key == "key0" {
                    Duration::from_millis(80)
                } else {
                    Duration::ZERO
                };
                build_delayed_mock_provider(key, None, &counters, delay)
            }
        };
        let provider = Arc::new(KeyRotatingProvider::new(
            "mock",
            "Mock",
            vec!["key0".into(), "key1".into()],
            build,
        ));

        // Request 1 selects key0 and holds its lease for the whole response.
        let first = {
            let provider = provider.clone();
            tokio::spawn(async move { provider.create_message(dummy_request()).await })
        };
        tokio::time::sleep(Duration::from_millis(10)).await;

        // Request 2 selects key1, completes, and advances the cursor to key0.
        provider
            .create_message(dummy_request())
            .await
            .expect("second request");
        assert_eq!(counters[1].load(Ordering::SeqCst), 1);

        // Request 3 arrives while key0 is still busy. Round-robin alone would
        // pick key0 again; least-busy selection must pick the idle key1.
        provider
            .create_message(dummy_request())
            .await
            .expect("third request");
        first.await.expect("join").expect("first request");

        assert_eq!(
            counters[0].load(Ordering::SeqCst),
            1,
            "key0 served only the first request"
        );
        assert_eq!(
            counters[1].load(Ordering::SeqCst),
            2,
            "key1 served the requests that arrived while key0 was busy"
        );
        let ring = provider.ring().lock().unwrap();
        assert_eq!(ring.in_flight(0), 0);
        assert_eq!(ring.in_flight(1), 0);
    }

    #[tokio::test]
    async fn concurrent_failures_mark_the_selected_key() {
        // key0 is selected first but fails slowly; key1 is selected second
        // and fails immediately. The error reason must remain attached to the
        // slot that actually served it, not whichever slot is first active
        // when the error arrives.
        let counters = Arc::new(vec![
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        ]);
        let build = {
            let counters = counters.clone();
            move |key: &str| {
                let (error, delay) = if key == "key0" {
                    (
                        ProviderError::QuotaExceeded {
                            provider: ProviderId::new("mock"),
                            message: "key0 quota".into(),
                        },
                        Duration::from_millis(40),
                    )
                } else {
                    (
                        ProviderError::AuthFailed {
                            provider: ProviderId::new("mock"),
                            message: "key1 invalid".into(),
                        },
                        Duration::ZERO,
                    )
                };
                build_delayed_mock_provider(key, Some(error), &counters, delay)
            }
        };
        let provider = Arc::new(KeyRotatingProvider::new(
            "mock",
            "Mock",
            vec!["key0".into(), "key1".into()],
            build,
        ));

        let first = {
            let provider = provider.clone();
            tokio::spawn(async move { provider.create_message(dummy_request()).await })
        };
        tokio::time::sleep(Duration::from_millis(5)).await;
        let second = {
            let provider = provider.clone();
            tokio::spawn(async move { provider.create_message(dummy_request()).await })
        };
        let _ = tokio::join!(first, second);

        let statuses = provider.key_statuses();
        assert_eq!(statuses[0].last_error.as_deref(), Some("key0 quota"));
        assert_eq!(statuses[1].last_error.as_deref(), Some("key1 invalid"));
    }

    #[tokio::test]
    async fn concurrent_requests_dont_corrupt_key_ring() {
        // Spawn 10 concurrent requests against a provider with keys where
        // key0 and key1 are exhausted, and key2 succeeds. Verify that all
        // requests succeed and the key ring state is consistent.
        let counters = Arc::new(vec![
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        ]);

        let fail_err = ProviderError::QuotaExceeded {
            provider: ProviderId::new("mock"),
            message: "quota".into(),
        };

        let build = {
            let c = counters.clone();
            move |key: &str| {
                let fail = match key {
                    "key0" | "key1" => Some(fail_err.clone()),
                    _ => None,
                };
                build_mock_provider(key, fail, &c)
            }
        };

        let provider = Arc::new(KeyRotatingProvider::new(
            "mock",
            "Mock",
            vec!["key0".into(), "key1".into(), "key2".into()],
            build,
        ));

        // Spawn 10 concurrent requests.
        let mut handles = Vec::new();
        for _ in 0..10 {
            let p = provider.clone();
            handles.push(tokio::spawn(async move {
                p.create_message(dummy_request()).await
            }));
        }

        // All should succeed (key0 and key1 are exhausted on first use,
        // key2 handles all subsequent requests).
        for handle in handles {
            let result = handle.await.expect("join");
            assert!(result.is_ok(), "concurrent request should succeed");
        }

        // After 10 concurrent requests: key0 called ~1, key1 called ~1,
        // key2 called ~10 (or more if key0/key1 were retried). The total
        // outer calls to create_message should be 10.
        let total: usize = (0..3).map(|i| counters[i].load(Ordering::SeqCst)).sum();
        // Because of retries within try_with_rotation, total inner calls
        // could be > 10. But all should be active/exhausted and no panics.
        assert!(
            total >= 10,
            "should have at least 10 total calls, got {}",
            total
        );

        // key0 and key1 should both be exhausted after 10 concurrent
        // requests through the mutex-guarded ring.
        let statuses = provider.key_statuses();
        assert!(
            !statuses[0].active,
            "key0 should be exhausted after concurrent usage"
        );
        assert!(
            !statuses[1].active,
            "key1 should be exhausted after concurrent usage"
        );
        assert!(statuses[2].active, "key2 should remain active");
    }

    #[tokio::test]
    async fn rotates_through_rate_limit_then_quota_then_auth() {
        // Simulate a provider that fails with different exhaust signals
        // on each key to verify all three are handled.
        let counters = Arc::new(vec![
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        ]);

        let build = {
            let c = counters.clone();
            move |key: &str| {
                let fail = match key {
                    "key0" => Some(ProviderError::RateLimited {
                        provider: ProviderId::new("mock"),
                        retry_after: None,
                    }),
                    "key1" => Some(ProviderError::QuotaExceeded {
                        provider: ProviderId::new("mock"),
                        message: "monthly limit".into(),
                    }),
                    "key2" => Some(ProviderError::AuthFailed {
                        provider: ProviderId::new("mock"),
                        message: "invalid key".into(),
                    }),
                    _ => None,
                };
                build_mock_provider(key, fail, &c)
            }
        };

        let provider = KeyRotatingProvider::new(
            "mock",
            "Mock",
            vec!["key0".into(), "key1".into(), "key2".into(), "key3".into()],
            build,
        );

        let result = provider.create_message(dummy_request()).await;
        assert!(result.is_ok(), "should succeed on key3 after 0/1/2 fail");

        // All four keys were tried exactly once
        assert_eq!(counters[0].load(Ordering::SeqCst), 1);
        assert_eq!(counters[1].load(Ordering::SeqCst), 1);
        assert_eq!(counters[2].load(Ordering::SeqCst), 1);
        assert_eq!(counters[3].load(Ordering::SeqCst), 1);

        // All three error keys are exhausted
        let statuses = provider.key_statuses();
        assert!(!statuses[0].active, "key0 (rate limit) exhausted");
        assert!(!statuses[1].active, "key1 (quota) exhausted");
        assert!(!statuses[2].active, "key2 (auth) exhausted");
        assert!(statuses[3].active, "key3 (success) active");
        assert_eq!(statuses[3].last_error, None);
    }

    #[tokio::test]
    async fn recovers_after_short_cooldown() {
        // Single key: fails once with a 1-second RateLimited cooldown,
        // then succeeds. The sleep+retry loop should wait for the
        // cooldown to expire and re-use the key successfully.
        let counters = Arc::new(vec![Arc::new(AtomicUsize::new(0))]);

        let call_count = Arc::new(AtomicUsize::new(0));

        let build = {
            let c = counters.clone();
            let cc = call_count.clone();
            move |key: &str| {
                let count = cc.fetch_add(1, Ordering::SeqCst);
                let fail = if count == 0 {
                    Some(ProviderError::RateLimited {
                        provider: ProviderId::new("mock"),
                        retry_after: Some(1), // 1s cooldown ≤ MAX_COOLDOWN_WAIT
                    })
                } else {
                    None
                };
                build_mock_provider(key, fail, &c)
            }
        };

        let provider = KeyRotatingProvider::new("mock", "Mock", vec!["key0".into()], build);

        // This will:
        //   1. Try key0 → fails with RateLimited(1s)
        //   2. All exhausted → sleep(1s)
        //   3. Try key0 again → succeeds
        let result = provider.create_message(dummy_request()).await;
        assert!(
            result.is_ok(),
            "request should recover after short cooldown"
        );

        // Exactly 2 calls: first fails, second succeeds
        assert_eq!(call_count.load(Ordering::SeqCst), 2);

        // Key should be active again (cooldown expired)
        let statuses = provider.key_statuses();
        assert!(statuses[0].active, "key should be active after recovery");
    }

    #[tokio::test]
    async fn retry_limit_gives_up_after_max_retries() {
        // Single key that ALWAYS fails with RateLimited(1s). The retry
        // loop should sleep+retry up to MAX_COOLDOWN_RETRIES times,
        // then return the error.
        let counters = Arc::new(vec![Arc::new(AtomicUsize::new(0))]);

        let fail_err = ProviderError::RateLimited {
            provider: ProviderId::new("mock"),
            retry_after: Some(1), // 1s cooldown, triggers wait path
        };

        let build = {
            let c = counters.clone();
            move |_key: &str| build_mock_provider("key", Some(fail_err.clone()), &c)
        };

        let provider = KeyRotatingProvider::new("mock", "Mock", vec!["key0".into()], build);

        let result = provider.create_message(dummy_request()).await;
        assert!(result.is_err(), "should error after exhausting retries");

        match result.unwrap_err() {
            ProviderError::RateLimited { retry_after, .. } => {
                assert!(retry_after.is_some(), "should have retry_after");
            }
            other => panic!("expected RateLimited, got {:?}", other),
        }

        // Expected call pattern:
        //   1. First attempt: key0 fails
        //   2. Retry 1: cooldown expired, key0 fails again
        //   3. Retry 2: cooldown expired, key0 fails again
        //   4. Retry 3: cooldown expired, key0 fails again
        //   Then retry_count=3 >= MAX_COOLDOWN_RETRIES → error returned
        // Total: 1 (initial) + 3 (retries) = 4 calls
        assert_eq!(
            counters[0].load(Ordering::SeqCst),
            1 + MAX_COOLDOWN_RETRIES as usize,
            "should have exactly 1 initial + {} retries",
            MAX_COOLDOWN_RETRIES,
        );

        // Key should be exhausted (all retries consumed)
        let statuses = provider.key_statuses();
        assert!(
            !statuses[0].active,
            "key should be exhausted after retry limit"
        );
    }

    #[tokio::test]
    async fn retry_after_from_rate_limited_is_used_directly() {
        // When a provider returns RateLimited with a retry_after value,
        // it should be used as the cooldown instead of the default 60s.
        let counters = Arc::new(vec![
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        ]);

        let build = {
            let c = counters.clone();
            move |key: &str| {
                let fail = if key == "key0" {
                    Some(ProviderError::RateLimited {
                        provider: ProviderId::new("mock"),
                        retry_after: Some(300), // 5 minutes
                    })
                } else {
                    None
                };
                build_mock_provider(key, fail, &c)
            }
        };

        let provider =
            KeyRotatingProvider::new("mock", "Mock", vec!["key0".into(), "key1".into()], build);

        let result = provider.create_message(dummy_request()).await;
        assert!(result.is_ok(), "should succeed on key1");

        let statuses = provider.key_statuses();
        assert!(!statuses[0].active, "key0 should be exhausted");
        // The cooldown should be ~300s (from retry_after), not ~60s (default)
        if let Some(remaining) = statuses[0].cooldown_remaining_secs {
            assert!(
                remaining >= 290,
                "cooldown should be ~300s, got {}s",
                remaining
            );
        }
    }

    #[tokio::test]
    async fn per_model_rate_limit_scopes_cooldown_to_model() {
        // The "groq" profile is limit_scope=per-model: a RateLimited error
        // must bench the key for the model it was hit on ONLY. The key stays
        // selectable for a different model, and the scope survives a snapshot
        // round-trip.
        let counters = Arc::new(vec![
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        ]);

        let key0_fail = ProviderError::RateLimited {
            provider: ProviderId::new("groq"),
            retry_after: Some(300),
        };

        let build = {
            let c = counters.clone();
            move |key: &str| {
                let fail = if key == "key0" {
                    Some(key0_fail.clone())
                } else {
                    None
                };
                build_mock_provider(key, fail, &c)
            }
        };

        let provider =
            KeyRotatingProvider::new("groq", "Groq", vec!["key0".into(), "key1".into()], build);

        let mut req = dummy_request();
        req.model = "llama-3.3-70b-versatile".into();
        let result = provider.create_message(req).await;
        assert!(result.is_ok(), "should succeed on key1");

        let statuses = provider.key_statuses();
        assert!(!statuses[0].active, "key0 benched for llama-3.3-70b");
        assert_eq!(
            statuses[0].cooldown_model.as_deref(),
            Some("llama-3.3-70b-versatile"),
            "rate-limit cooldown must be model-scoped on groq"
        );
        assert!(statuses[1].active);

        // Cooldown persists with its model scope.
        let snapshot = provider.ring().lock().unwrap().to_snapshot();
        assert_eq!(
            snapshot.entries[0].cooldown_model.as_deref(),
            Some("llama-3.3-70b-versatile")
        );
    }

    /// The same-model hand-off, at the size that matters in practice.
    ///
    /// NVIDIA's ~40 RPM ceiling is per account/key but *shared across models*,
    /// so switching models escapes nothing. That makes account rotation the
    /// only lever that keeps the user on ONE model instead of being silently
    /// switched — and only when the second key belongs to a different account
    /// or organization, because the ceiling is partly shared capacity rather
    /// than a private per-account bucket (see `provider-cooldown-profiles.json`).
    /// This does NOT claim a throughput multiplier; it pins that every attempt
    /// uses the identical model string and keys are consumed strictly in order.
    #[tokio::test]
    async fn three_keys_string_together_on_the_same_model() {
        const MODEL: &str = "nvidia/nemotron-3.5-lightning-30b-a3b";
        // Two keys exhausted before the request arrives (stale cooldowns).
        // The third must serve, on the same model, with no plan involvement.
        let models_seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let call_order: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let counters = Arc::new(vec![
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        ]);

        let build = {
            let c = counters.clone();
            let models = Arc::clone(&models_seen);
            let order = Arc::clone(&call_order);
            move |key: &str| {
                order.lock().unwrap().push(key.to_string());
                build_mock_provider_recording(key, None, &c, Arc::clone(&models))
            }
        };

        let provider = KeyRotatingProvider::new(
            "nvidia",
            "NVIDIA",
            vec!["key0".into(), "key1".into(), "key2".into()],
            build,
        );
        {
            let mut ring = provider.ring().lock().unwrap();
            ring.mark_exhausted(0, 60, Some("429 on the previous window".into()));
            ring.mark_exhausted(1, 60, Some("429 on the previous window".into()));
        }

        let mut req = dummy_request();
        req.model = MODEL.into();
        let result = provider.create_message(req).await;
        assert!(result.is_ok(), "the third key must serve the request");

        // Only the third key was used, and the model never changed.
        assert_eq!(
            *call_order.lock().unwrap(),
            vec!["key2".to_string()],
            "exhausted keys must not be retried"
        );
        assert_eq!(
            *models_seen.lock().unwrap(),
            vec![MODEL.to_string()],
            "the model must be identical across the whole hand-off"
        );
        assert_eq!(counters[2].load(Ordering::SeqCst), 1);
        assert_eq!(counters[0].load(Ordering::SeqCst), 0);
        assert_eq!(counters[1].load(Ordering::SeqCst), 0);
    }

    /// The same stringing-together on a *live* 429 rather than a stale
    /// cooldown: a request is dispatched, gets 429, and must be re-dispatched
    /// on the next key without ever leaving the model.
    #[tokio::test]
    async fn a_live_429_hands_off_to_the_next_key_on_the_same_model() {
        const MODEL: &str = "openai/gpt-oss-20b";
        let models_seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let keys_used: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let counters = Arc::new(vec![
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        ]);

        let build = {
            let c = counters.clone();
            let models = Arc::clone(&models_seen);
            let keys = Arc::clone(&keys_used);
            move |key: &str| {
                keys.lock().unwrap().push(key.to_string());
                let fail = if key == "key0" {
                    Some(ProviderError::RateLimited {
                        provider: ProviderId::new("nvidia"),
                        retry_after: Some(60),
                    })
                } else {
                    None
                };
                build_mock_provider_recording(key, fail, &c, Arc::clone(&models))
            }
        };

        let mut provider = KeyRotatingProvider::new(
            "nvidia",
            "NVIDIA",
            vec!["key0".into(), "key1".into()],
            build,
        );
        // Mirror production: nested in the free chain, fail over fast.
        provider.set_skip_recovery_loop(true);

        let mut req = dummy_request();
        req.model = MODEL.into();
        let result = provider.create_message(req).await;
        assert!(result.is_ok(), "must recover on the second key");

        assert_eq!(
            *keys_used.lock().unwrap(),
            vec!["key0".to_string(), "key1".to_string()],
            "key0 then key1, in ring order"
        );
        assert_eq!(
            *models_seen.lock().unwrap(),
            vec![MODEL.to_string(), MODEL.to_string()],
            "both dispatches must use the identical model"
        );
    }

    /// The contract for a per-key RPM lane over a *whole session*, not one
    /// hand-off.
    ///
    /// A busy conversation runs a key dry and the next request answers "too
    /// many requests". None of that may reach the user: the request is
    /// re-dispatched on another key of the same provider, on the same model,
    /// and the pool keeps serving until every key is spent. The combined
    /// budget is what the pool can serve before the caller sees a limit — it is
    /// NOT a throughput multiplier over one key, because NVIDIA's ceiling is
    /// partly shared capacity (`provider-cooldown-profiles.json`: "adding
    /// accounts does not multiply headroom the way a per-account quota would").
    #[tokio::test]
    async fn sustained_load_cycles_through_every_key_without_a_failure() {
        const MODEL: &str = "nvidia/nemotron-3.5-lightning-30b-a3b";
        // Unequal on purpose: key0 dries first, then key1, then key2. Six
        // requests is exactly the pool's combined budget.
        const BUDGETS: [usize; 3] = [1, 2, 3];
        let counters = Arc::new(vec![
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        ]);
        let models_seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

        let build = {
            let c = Arc::clone(&counters);
            let models = Arc::clone(&models_seen);
            move |key: &str| {
                let idx = key
                    .chars()
                    .last()
                    .and_then(|c| c.to_digit(10))
                    .map(|d| d as usize)
                    .unwrap_or(0);
                build_mock_provider_budgeted(key, Some(BUDGETS[idx]), &c, Arc::clone(&models))
            }
        };

        let mut provider = KeyRotatingProvider::new(
            "nvidia",
            "NVIDIA",
            vec!["key0".into(), "key1".into(), "key2".into()],
            build,
        );
        // Mirror production: nested in the free chain, which fails over instead
        // of sleeping out a cooldown here.
        provider.set_skip_recovery_loop(true);

        for turn in 1..=BUDGETS.iter().sum::<usize>() {
            let mut req = dummy_request();
            req.model = MODEL.into();
            let result = provider.create_message(req).await;
            assert!(
                result.is_ok(),
                "turn {turn} must be served by the pool; keys drying out is not the user's problem"
            );
        }

        // The model never changed across any of the internal hand-offs.
        let seen = models_seen.lock().unwrap().clone();
        assert!(
            seen.iter().all(|m| m == MODEL),
            "every dispatch stays on the pinned model: {seen:?}"
        );
        assert!(
            counters.iter().all(|c| c.load(Ordering::SeqCst) > 0),
            "the load must spread across the pool, got {:?}",
            counters
                .iter()
                .map(|c| c.load(Ordering::SeqCst))
                .collect::<Vec<_>>()
        );

        // A benched key stays benched for its window: the next request must not
        // re-try it (that would re-pay the 429 on every turn).
        let benched: Vec<usize> = provider
            .key_statuses()
            .iter()
            .enumerate()
            .filter(|(_, s)| !s.active)
            .map(|(i, _)| i)
            .collect();
        assert!(
            !benched.is_empty(),
            "the session must have dried at least one key"
        );
        let before: Vec<usize> = benched
            .iter()
            .map(|i| counters[*i].load(Ordering::SeqCst))
            .collect();

        // The pool is now exhausted, so the caller finally sees a rate limit —
        // with a retry hint, and without the ring sleeping out the window.
        let mut req = dummy_request();
        req.model = MODEL.into();
        let outcome = tokio::time::timeout(Duration::from_secs(2), provider.create_message(req))
            .await
            .expect("must not block waiting for a cooldown inside the chain");
        match outcome {
            Err(ProviderError::RateLimited { retry_after, .. }) => {
                assert!(
                    retry_after.is_some(),
                    "an exhausted pool carries the earliest retry hint"
                );
            }
            other => panic!("exhausted pool must surface a rate limit, got {other:?}"),
        }
        let after: Vec<usize> = benched
            .iter()
            .map(|i| counters[*i].load(Ordering::SeqCst))
            .collect();
        assert_eq!(
            before, after,
            "benched keys must not be retried while cooling"
        );
    }

    #[tokio::test]
    async fn per_key_rate_limit_keeps_global_cooldown() {
        // The "nvidia" profile is limit_scope=per-key (default): the same
        // RateLimited error must bench the key globally.
        let counters = Arc::new(vec![
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        ]);

        let key0_fail = ProviderError::RateLimited {
            provider: ProviderId::new("nvidia"),
            retry_after: Some(300),
        };

        let build = {
            let c = counters.clone();
            move |key: &str| {
                let fail = if key == "key0" {
                    Some(key0_fail.clone())
                } else {
                    None
                };
                build_mock_provider(key, fail, &c)
            }
        };

        let provider = KeyRotatingProvider::new(
            "nvidia",
            "NVIDIA",
            vec!["key0".into(), "key1".into()],
            build,
        );

        let mut req = dummy_request();
        req.model = "some-model".into();
        let result = provider.create_message(req).await;
        assert!(result.is_ok(), "should succeed on key1");

        let statuses = provider.key_statuses();
        assert!(!statuses[0].active);
        assert_eq!(
            statuses[0].cooldown_model, None,
            "per-key provider cooldown must stay global"
        );
    }

    #[tokio::test]
    async fn quota_and_auth_are_never_model_scoped() {
        // Even on a per-model provider (groq), quota and auth failures are
        // properties of the account/key, not a model bucket.
        for (name, err) in [
            (
                "quota",
                ProviderError::QuotaExceeded {
                    provider: ProviderId::new("groq"),
                    message: "daily limit".into(),
                },
            ),
            (
                "auth",
                ProviderError::AuthFailed {
                    provider: ProviderId::new("groq"),
                    message: "invalid key".into(),
                },
            ),
        ] {
            let counters = Arc::new(vec![Arc::new(AtomicUsize::new(0))]);
            let build = {
                let err = err.clone();
                let c = counters.clone();
                move |_key: &str| build_mock_provider("key", Some(err.clone()), &c)
            };
            let provider = KeyRotatingProvider::new("groq", "Groq", vec!["key0".into()], build);

            let mut req = dummy_request();
            req.model = "llama-3.3-70b-versatile".into();
            let _ = provider.create_message(req).await;

            let statuses = provider.key_statuses();
            assert!(!statuses[0].active, "{name} must bench the key");
            assert_eq!(
                statuses[0].cooldown_model, None,
                "{name} must be a global cooldown even on groq"
            );
        }
    }

    #[tokio::test]
    async fn model_scoped_cooldown_keeps_key_usable_for_other_models() {
        // The decisive behavioral test: on groq, key0 is rate-limited on
        // model-a. A request for model-b must still be able to use key0.
        let counters = Arc::new(vec![
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        ]);

        let build = {
            let c = counters.clone();
            move |key: &str| {
                let (fail, fail_on_model) = if key == "key0" {
                    (
                        Some(ProviderError::RateLimited {
                            provider: ProviderId::new("groq"),
                            retry_after: Some(300),
                        }),
                        Some("model-a".to_string()),
                    )
                } else {
                    (None, None)
                };
                let idx: usize = key
                    .chars()
                    .last()
                    .and_then(|c| c.to_digit(10))
                    .map(|d| d as usize)
                    .unwrap_or(0);
                let counter = c
                    .get(idx)
                    .cloned()
                    .unwrap_or_else(|| Arc::new(AtomicUsize::new(0)));
                Arc::new(MockProvider {
                    id: ProviderId::new("mock"),
                    name: format!("mock-{}", key),
                    fail_with: fail,
                    fail_on_model,
                    call_count: counter,
                    delay: Duration::ZERO,
                    rate_limit: None,
                    seen_models: None,
                    rpm_budget: None,
                }) as Arc<dyn LlmProvider>
            }
        };

        let provider =
            KeyRotatingProvider::new("groq", "Groq", vec!["key0".into(), "key1".into()], build);

        // key0 gets benched for model-a (fails there, succeeds elsewhere).
        let mut req_a = dummy_request();
        req_a.model = "model-a".into();
        let _ = provider.create_message(req_a).await;
        assert_eq!(counters[0].load(Ordering::SeqCst), 1);
        assert_eq!(counters[1].load(Ordering::SeqCst), 1);

        // A model-b request: key0 is cooled for model-a only, and fully-active
        // key1 is preferred — but if key1 were also cooled, key0 must remain
        // eligible. Simulate that by exhausting key1 globally via quota.
        provider
            .ring()
            .lock()
            .unwrap()
            .mark_exhausted(1, 300, Some("quota".into()));

        let mut req_b = dummy_request();
        req_b.model = "model-b".into();
        let result = provider.create_message(req_b).await;
        assert!(
            result.is_ok(),
            "key0 (cooled for model-a only) must serve model-b"
        );
        assert_eq!(
            counters[0].load(Ordering::SeqCst),
            2,
            "key0 should have been re-selected for model-b"
        );
    }

    #[tokio::test]
    async fn skip_recovery_loop_returns_immediately_on_exhaustion() {
        // When skip_recovery_loop is set (FreeProvider nesting), the provider
        // must return immediately on exhaustion instead of sleeping/retrying.
        // The FreeProvider handles fallback at a higher level and any sleep
        // here just delays the overall chain.
        let counters = Arc::new(vec![Arc::new(AtomicUsize::new(0))]);

        let fail_err = ProviderError::RateLimited {
            provider: ProviderId::new("mock"),
            retry_after: Some(1), // short cooldown that would normally trigger wait
        };

        let build = {
            let c = counters.clone();
            move |_key: &str| build_mock_provider("key", Some(fail_err.clone()), &c)
        };

        let mut provider = KeyRotatingProvider::new("mock", "Mock", vec!["key0".into()], build);
        provider.set_skip_recovery_loop(true);

        let start = std::time::Instant::now();
        let result = provider.create_message(dummy_request()).await;
        let elapsed = start.elapsed();

        assert!(result.is_err(), "should return error immediately");
        assert!(
            elapsed < std::time::Duration::from_millis(200),
            "skip_recovery_loop should return immediately, took {:?}",
            elapsed
        );
    }

    #[tokio::test]
    async fn long_quota_hint_is_not_clamped_to_ten_minutes() {
        let counters = Arc::new(vec![
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        ]);
        let build = {
            let c = counters.clone();
            move |key: &str| {
                let fail = if key == "key0" {
                    Some(ProviderError::RateLimited {
                        provider: ProviderId::new("openrouter"),
                        retry_after: Some(75_240),
                    })
                } else {
                    None
                };
                build_mock_provider(key, fail, &c)
            }
        };
        let provider = KeyRotatingProvider::new(
            "openrouter",
            "OpenRouter",
            vec!["key0".into(), "key1".into()],
            build,
        );
        provider
            .create_message(dummy_request())
            .await
            .expect("key1 serves the request");
        let statuses = provider.key_statuses();
        let remaining = statuses[0].cooldown_remaining_secs.expect("key0 benched");
        assert!(
            remaining >= 75_000,
            "20h54m cooldown must survive, got {remaining}s"
        );
    }

    #[tokio::test]
    async fn rate_limit_without_hint_uses_profile_cooldown() {
        let counters = Arc::new(vec![
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        ]);
        let build = {
            let c = counters.clone();
            move |key: &str| {
                let fail = if key == "key0" {
                    Some(ProviderError::RateLimited {
                        provider: ProviderId::new("nvidia"),
                        retry_after: None,
                    })
                } else {
                    None
                };
                build_mock_provider(key, fail, &c)
            }
        };
        let provider = KeyRotatingProvider::new(
            "nvidia",
            "NVIDIA",
            vec!["key0".into(), "key1".into()],
            build,
        );
        provider
            .create_message(dummy_request())
            .await
            .expect("key1 serves the request");
        let remaining = provider.key_statuses()[0]
            .cooldown_remaining_secs
            .expect("key0 benched");
        assert!(
            (80..=90).contains(&remaining),
            "nvidia profile default is 90s, got {remaining}s"
        );
    }
}
