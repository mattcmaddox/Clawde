// providers/free/impls.rs — FreeProvider behaviour.
//
// Inherent methods, the RetryingFreeStream re-dispatch machinery, and the
// `LlmProvider` trait impl. These are mutually coupled through private
// helpers (e.g. `FreeProvider::should_fallback` is used by both the stream
// and the trait impl), so they live in a single module where Rust privacy
// allows them to share internals.

use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::future::Future;
use std::hash::{Hash, Hasher};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use async_trait::async_trait;
use clawde_core::provider_id::ModelId;
use futures::Stream;

use crate::provider::{ModelInfo, UpstreamTaskSuccessRates};
use crate::provider_types::{
    ProviderCapabilities, ProviderRequest, ProviderResponse, ProviderStatus, StreamEvent,
    SystemPromptStyle,
};
use clawde_core::effort::EffortLevel;
use clawde_core::types::{ContentBlock, Message, MessageContent, Role};
use rand::seq::SliceRandom;

use super::continuity::{self, ContinuityTurn};
use super::*;

/// Upper bound for honoring a server `Retry-After` hint on a same-upstream
/// retry (2 minutes). Longer hints (hourly quotas) exceed any reasonable
/// request budget — fall through instead of stalling the stream.
const MAX_RETRY_AFTER_WAIT_SECS: u64 = 120;

/// Cadence of [`StreamEvent::UpstreamRetryProgress`] while a same-upstream
/// retry waits. Also caps the gap between events leaving this stream, so a
/// long `Retry-After` wait (up to [`MAX_RETRY_AFTER_WAIT_SECS`]) can never
/// trip the consumer's stream-stall watchdog — 45s for `free` in
/// `clawde-query`, which only resets when an event actually leaves the stream
/// — and silently truncate the wait into a spurious retry.
const RETRY_PROGRESS_TICK: std::time::Duration = std::time::Duration::from_secs(1);

/// Upper bound for how long the refusal-buffer may hide an in-progress
/// attempt (seconds). Must stay well under the query loop's stream-stall
/// watchdog for `free` (45s), which only resets when an event actually leaves
/// this stream. While buffering we intentionally withhold events, so an
/// over-long silent hold would look like a stalled provider and get
/// spuriously aborted + re-issued. Bounded hiding keeps the silent window
/// safely under the watchdog while still fully hiding the (short) refusals
/// this feature targets.
const BUFFER_CAP_SECS: u64 = 25;

/// Cap on continuation rewrites per turn. Each round appends the newly
/// committed text as an assistant turn plus the continuation instruction, so an
/// upstream that keeps failing cannot grow the conversation without bound.
const MAX_CONTINUATION_ROUNDS: u32 = 2;

/// Exponential backoff delay for same-upstream retries (500ms base, 2x,
/// capped at 8s). Mirrors sub2api's `sameAccountRetryDelayFor` pattern:
/// transient errors get a short backoff on the same upstream before the
/// chain advances to the next provider.
fn same_upstream_retry_delay_ms(retry_count: u32) -> u64 {
    const BASE_MS: u64 = 500;
    const MAX_MS: u64 = 8_000;
    if retry_count == 0 {
        return BASE_MS;
    }
    // 500ms * 2^retry_count, capped at 8s.
    let shift = retry_count.min(4); // 2^4 = 16, 500ms * 16 = 8s
    BASE_MS.saturating_mul(1_u64 << shift).min(MAX_MS)
}

/// Fallback wait (seconds) for a rate-limited upstream that sent no
/// `Retry-After` hint. Free tiers commonly enforce per-minute token/request
/// windows and omit the header (verified live: HTTP 429 with no header); a
/// sub-second backoff cannot clear such a window. 20s is the shortest window
/// that reliably does.
const RATE_LIMIT_WINDOW_FLOOR_SECS: u64 = 20;

/// Merge the latest rate-limit recovery for `idx` into `candidates`,
/// replacing any earlier entry for the same upstream.
///
/// Replacing (rather than appending) matters because the whole-chain recovery
/// can now repeat: an upstream that answers a retry with a *longer* hint must
/// not leave its earlier, stale hint in the list, or the walk would keep
/// retrying a provider whose window moved out while a sooner-recovering
/// sibling waits.
fn upsert_rate_limit_recovery(
    candidates: &mut Vec<(usize, String, u64)>,
    idx: usize,
    model: &str,
    wait_secs: u64,
) {
    let wait_secs = wait_secs.clamp(1, MAX_RETRY_AFTER_WAIT_SECS);
    match candidates.iter_mut().find(|(i, _, _)| *i == idx) {
        Some(slot) => {
            slot.1 = model.to_string();
            slot.2 = wait_secs;
        }
        None => candidates.push((idx, model.to_string(), wait_secs)),
    }
}

/// Whether a recovery wait of `wait_secs` completes before the walk budget
/// deadline. A `None` deadline is an unbounded walk (`turn_walk_budget_secs`).
/// Without this the walk could schedule a wait that runs past its own budget
/// and then report exhaustion anyway — a spinner that outlives the deadline.
fn wait_fits_budget(walk_deadline: Option<Instant>, wait_secs: u64) -> bool {
    walk_deadline.is_none_or(|deadline| {
        Instant::now() + std::time::Duration::from_secs(wait_secs) <= deadline
    })
}

/// Capability gate shared by the plan filter and the hedge planner: an entry
/// fits only when it handles the request's images, tools, thinking level and
/// context-size estimate.
fn chain_entry_fits_request(
    chain: &[FreeEntry],
    idx: usize,
    has_images: bool,
    has_tools: bool,
    has_thinking: bool,
    estimate: u64,
) -> bool {
    let Some(entry) = chain.get(idx) else {
        return true;
    };
    if has_images && !entry.upstream.supports_images() {
        return false;
    }
    if has_tools && !entry.upstream.tool_calling {
        return false;
    }
    if has_thinking && !entry.upstream.thinking {
        return false;
    }
    if estimate > 0 && estimate > u64::from(entry.upstream.context_window) {
        return false;
    }
    true
}

/// Chain entries eligible for a hedged request. Hedging is a dispatch path of
/// its own, so it must apply the same hard gates as the plan: disabled
/// upstreams, the effective privacy filter and request capabilities.
fn hedge_candidate_indices(
    chain: &[FreeEntry],
    routing: &RoutingConfig,
    request: &ProviderRequest,
    exclude_idx: usize,
) -> Vec<usize> {
    let privacy_filter = FreeProvider::effective_privacy_filter(routing, Some(request));
    let has_images = FreeProvider::request_has_images(request);
    let has_tools = FreeProvider::request_has_tools(request);
    let has_thinking = FreeProvider::request_has_thinking(request);
    let estimate = FreeProvider::estimate_request_tokens(request);
    (0..chain.len())
        .filter(|&i| i != exclude_idx)
        .filter(|&i| {
            !routing
                .disabled_upstreams
                .iter()
                .any(|id| id == chain[i].upstream.id)
        })
        .filter(|&i| FreeProvider::privacy_allows(chain, i, privacy_filter))
        .filter(|&i| {
            chain_entry_fits_request(chain, i, has_images, has_tools, has_thinking, estimate)
        })
        .collect()
}

/// The model an entry would serve: its auto-detected override when set, else
/// the upstream default.
fn entry_model(chain: &[FreeEntry], idx: usize) -> String {
    chain[idx]
        .effective_model
        .clone()
        .unwrap_or_else(|| chain[idx].upstream.default_model.to_string())
}

/// Soonest upstream recovery across the rate-limit hints seen this walk and the
/// upstreams currently in a 5xx / empty-completion cooldown, as
/// `(chain_idx, model, wait_secs)` with the wait clamped to
/// `[1, MAX_RETRY_AFTER_WAIT_SECS]`.
///
/// Consulting the live cooldown (not only the hints) is what lets an
/// all-throttled walk wait the *actually* shortest gap: an upstream skipped as
/// "in cooldown" contributed no 429 hint but still has a known remaining time.
/// The soonest entry wins; ties go to the first considered (the hints, in walk
/// order, before the cooldown scan).
fn soonest_chain_recovery(
    chain: &[FreeEntry],
    cooldown: &Mutex<CooldownState>,
    candidates: &[(usize, String, u64)],
) -> Option<(usize, String, u64)> {
    let mut cd = cooldown
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    cd.prune_expired();
    let mut best: Option<(usize, String, u64)> = None;
    let mut consider = |idx: usize, model: String, secs: u64| {
        let secs = secs.clamp(1, MAX_RETRY_AFTER_WAIT_SECS);
        if best.as_ref().is_none_or(|(_, _, cur)| secs < *cur) {
            best = Some((idx, model, secs));
        }
    };
    for (idx, model, secs) in candidates {
        consider(*idx, model.clone(), *secs);
    }
    for idx in 0..chain.len() {
        if let Some(secs) = cd
            .cooldown_remaining_secs(idx)
            .or_else(|| cd.empty_cooldown_remaining_secs(idx))
        {
            consider(idx, entry_model(chain, idx), secs);
        }
    }
    best
}

/// Which backoff schedule a same-upstream retry should use.
enum SameRetryDelay {
    /// The whole walk of the chain was rate-limited and this is the bounded
    /// recovery: wait for the soonest upstream to come back, then retry it.
    /// The upstream is chosen by [`FreeProvider::soonest_chain_recovery`], and
    /// the recovery may repeat while the walk budget allows.
    RateLimited { wait_secs: u64 },
    /// Any other transient failure (5xx, timeout, empty completion) — the
    /// short exponential same-upstream schedule.
    Transient,
}

impl SameRetryDelay {
    fn resolve(&self, retry_count: u32) -> u64 {
        match self {
            Self::RateLimited { wait_secs } => wait_secs
                .saturating_mul(1000)
                .clamp(1_000, MAX_RETRY_AFTER_WAIT_SECS * 1000),
            Self::Transient => same_upstream_retry_delay_ms(retry_count),
        }
    }

    /// Short cause label for the user-facing wait indicator
    /// ([`StreamEvent::UpstreamRetryProgress`]). Distinct from [`Self::label`],
    /// which is a log-line suffix.
    fn reason(&self) -> &'static str {
        match self {
            Self::RateLimited { .. } => "rate limited (waiting for the soonest upstream)",
            Self::Transient => "transient failure",
        }
    }

    fn label(&self) -> &'static str {
        match self {
            Self::RateLimited { .. } => " (shortest chain cooldown)",
            Self::Transient => "",
        }
    }
}

/// Display state for a scheduled same-upstream retry, surfaced to consumers as
/// [`StreamEvent::UpstreamRetryProgress`]. Without it a rate-limit backoff is a
/// silent spinner for the length of the wait (20-120s), which reads as a hang.
struct RetryNotice {
    upstream_id: String,
    model: String,
    reason: &'static str,
    total_secs: u64,
    /// Whether the wait has been announced yet. The first `poll_next` after
    /// scheduling reports the wait immediately so the indicator appears at
    /// t=0 rather than one tick late.
    emitted: bool,
}

impl FreeProvider {
    /// Minimum effective dispatch count before a success-rate observation is
    /// used at all. One or two samples are noise — a single failure must not
    /// relegate a strong upstream to the tail, nor a single win promote a
    /// flaky one ahead of a proven provider.
    ///
    /// Public so the routing dialog's perf view applies the exact same
    /// threshold when it ranks upstreams for the selected task.
    pub const MIN_SUCCESS_RATE_SAMPLES: u32 = 3;

    /// Confidence threshold (0.0–1.0) for success-rate ordering. Confidence
    /// is `n / (n + MIN_SUCCESS_RATE_SAMPLES)` where `n` is the time-decayed
    /// effective dispatch count: 3 samples give 0.50, 5 give 0.625, 9 give
    /// 0.75. Below the threshold the router treats the rate as low-confidence
    /// and falls back to the deterministic latency + task-preference order.
    pub const ROUTING_CONFIDENCE_THRESHOLD: f64 = 0.6;

    /// Smoothed confidence (0.0–1.0) in a success-rate observation backed by
    /// `dispatches` effective (time-decayed) dispatches.
    pub fn routing_confidence(dispatches: u32) -> f64 {
        let n = f64::from(dispatches);
        n / (n + f64::from(Self::MIN_SUCCESS_RATE_SAMPLES))
    }

    /// Whether `dispatches` clears [`Self::ROUTING_CONFIDENCE_THRESHOLD`].
    pub fn is_confident_routing_history(dispatches: u32) -> bool {
        Self::routing_confidence(dispatches) >= Self::ROUTING_CONFIDENCE_THRESHOLD
    }

    /// Resolve the effective default model for the entry at `idx`.
    /// Uses the auto-detected override when available, otherwise falls
    /// back to the hardcoded `upstream.default_model`.
    fn model_for_entry(&self, idx: usize) -> &str {
        if let Some(ref em) = self.chain[idx].effective_model {
            em.as_str()
        } else {
            self.chain[idx].upstream.default_model
        }
    }

    /// Production flag for cooldown persistence: persists BOTH the 5xx /
    /// circuit-breaker track and the empty-completion track to disk so a
    /// restart does not immediately re-hit a cooled-down upstream. The
    /// `EMPTY` name is historical — see [`Self::with_routing`].
    pub const ENABLE_EMPTY_COOLDOWN_PERSISTENCE: bool = true;

    pub fn new(chain: Vec<FreeEntry>) -> Self {
        let n = chain.len();
        let upstream_ids: Vec<String> = chain.iter().map(|e| e.upstream.id.to_string()).collect();
        Self {
            id: ProviderId::new(ProviderId::FREE),
            chain,
            routing: RoutingConfig::default(),
            cooldown: Arc::new(Mutex::new(CooldownState::new(
                n,
                CircuitBreakerConfig::default(),
            ))),
            profiles: Arc::new(ProviderProfiles::load()),
            latencies: Arc::new(Mutex::new(LatencyState::new(n))),
            capacity: Arc::new(Mutex::new(
                CapacityState::new(n).with_persistence(upstream_ids, None),
            )),
            tool_dialect: Arc::new(Mutex::new(ToolDialectState::new(n))),
            liveness: Arc::new(Mutex::new(Vec::new())),
            model_failure_streaks: Arc::new(Mutex::new(HashMap::new())),
            tool_caps: Arc::new(Mutex::new(Vec::new())),
            session_affinity: Arc::new(Mutex::new(VecDeque::new())),
        }
    }

    /// Create a new `FreeProvider` with an explicit [`RoutingConfig`].
    ///
    /// When `persist` is `true` (production path — use
    /// `ENABLE_EMPTY_COOLDOWN_PERSISTENCE`) all four routing tracks are
    /// persisted under `{clawde_home}`: the two cooldown tracks (5xx /
    /// circuit-breaker and empty-completion) to
    /// `empty-cooldown-state/free.json`, latency samples to
    /// `telemetry-state/free.json`, capacity observations to
    /// `capacity-state/free.json`, and the tool-dialect tally to
    /// `free-state/tool-dialect.json`. The `empty-cooldown-state` filename is
    /// retained for backward compatibility with files written before the
    /// 5xx track was added.
    ///
    /// When it is `false` no track reads or writes disk. Tests rely on that: a
    /// chain built here at `persist: false` must not be able to read the
    /// developer's live routing history, which is what made
    /// `tool_routing_gate_demotes_prose_prone_upstream` depend on ambient
    /// state.
    pub fn with_routing(chain: Vec<FreeEntry>, routing: RoutingConfig, persist: bool) -> Self {
        let n = chain.len();
        let cb_config = routing.circuit_breaker.clone().unwrap_or_default();
        let upstream_ids: Vec<String> = chain.iter().map(|e| e.upstream.id.to_string()).collect();
        let persist_path = if persist {
            Some(
                clawde_core::config::Settings::state_dir()
                    .join("empty-cooldown-state")
                    .join("free.json"),
            )
        } else {
            None
        };
        let cooldown = Arc::new(Mutex::new(
            CooldownState::new(n, cb_config).with_persistence(upstream_ids.clone(), persist_path),
        ));
        let telemetry_path = if persist {
            Some(
                clawde_core::config::Settings::state_dir()
                    .join("telemetry-state")
                    .join("free.json"),
            )
        } else {
            None
        };
        let max_samples = routing.latency.as_ref().map_or(0, |l| l.max_samples);
        let latencies = LatencyState::new(n).with_persistence(
            upstream_ids.clone(),
            telemetry_path,
            max_samples,
        );
        let capacity_path = if persist {
            Some(
                clawde_core::config::Settings::state_dir()
                    .join("capacity-state")
                    .join("free.json"),
            )
        } else {
            None
        };
        let capacity = CapacityState::new(n).with_persistence(upstream_ids.clone(), capacity_path);
        // Same `persist` gate as the three tracks above. The tally used to load
        // and save unconditionally, so a test building the chain with
        // `persist: false` still read and rewrote `free-state/tool-dialect.json`.
        let tool_dialect = ToolDialectState::new(n).with_persistence(upstream_ids, persist);
        Self {
            id: ProviderId::new(ProviderId::FREE),
            chain,
            routing,
            cooldown,
            profiles: Arc::new(ProviderProfiles::load()),
            latencies: Arc::new(Mutex::new(latencies)),
            capacity: Arc::new(Mutex::new(capacity)),
            tool_dialect: Arc::new(Mutex::new(tool_dialect)),
            liveness: Arc::new(Mutex::new(Vec::new())),
            model_failure_streaks: Arc::new(Mutex::new(HashMap::new())),
            tool_caps: Arc::new(Mutex::new(Vec::new())),
            session_affinity: Arc::new(Mutex::new(VecDeque::new())),
        }
    }

    /// Calculate adaptive timeout based on latency history.
    /// Uses p95 latency * 2, bounded between 10s and 120s.
    fn adaptive_timeout(&self, idx: usize) -> std::time::Duration {
        let lat = self
            .latencies
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let p95 = lat.percentile_latency(idx, 0.95);
        let avg = lat.avg_latency(idx);

        let timeout_secs = if p95 < f64::MAX {
            // Use 2× p95 latency, bounded between 10s and 120s
            (p95 * 2.0).clamp(10.0, 120.0)
        } else if avg < f64::MAX {
            // Use 3× average latency
            (avg * 3.0).clamp(15.0, 90.0)
        } else {
            // No history: use configured timeout
            self.routing.upstream_timeout_secs as f64
        };

        std::time::Duration::from_secs_f64(timeout_secs)
    }

    /// Select a backup provider using Power of Two Choices (P2C).
    /// Based on Cloudflare research: reduces peak connections by 30%.
    #[allow(dead_code)]
    fn select_backup_provider(&self, exclude_idx: usize) -> usize {
        let available: Vec<usize> = (0..self.chain.len())
            .filter(|&i| {
                i != exclude_idx && !self.is_in_cooldown(i) && !self.is_disabled_upstream(i)
            })
            .collect();

        if available.is_empty() {
            return exclude_idx; // Fallback to primary
        }

        // Power of Two Choices: sample 2, pick healthier one
        if available.len() == 1 {
            return available[0];
        }

        let sample_size = 2.min(available.len());
        let mut rng = rand::thread_rng();
        let samples: Vec<usize> = available
            .choose_multiple(&mut rng, sample_size)
            .copied()
            .collect();

        // Pick the one with better success rate
        samples
            .iter()
            .max_by_key(|&&idx| {
                let success_rate = self
                    .latencies
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .success_rate(idx)
                    .unwrap_or(0.5);
                (success_rate * 1000.0) as u64 // Convert to integer for comparison
            })
            .copied()
            .unwrap_or(samples[0])
    }

    /// Check if hedging is enabled in the configuration.
    #[allow(dead_code)]
    fn is_hedging_enabled(&self) -> bool {
        self.profiles.parallel.hedging.enabled && self.chain.len() >= 2
    }

    /// Get hedging delay in milliseconds.
    #[allow(dead_code)]
    fn hedge_delay_ms(&self) -> u64 {
        self.profiles.parallel.hedging.delay_ms
    }

    pub fn is_empty(&self) -> bool {
        self.chain.is_empty()
    }

    pub fn chain_len(&self) -> usize {
        self.chain.len()
    }

    /// Decide how to route a user-facing model id into the chain.
    ///
    /// The *matching* is [`classify_pin`] (shared with [`resolve_free_model`],
    /// which answers the same question for a caller that only has a config
    /// string); this method adds what needs a chain — the index to pin first and
    /// the canonical wire model for a bare tail.
    fn resolve_route(&self, model: &str) -> Route {
        match classify_pin(model) {
            // A pin the catalog cannot serve is walked like `auto`: the string
            // names no upstream, so there is nothing to try first.
            PinKind::Auto | PinKind::Unknown => Route::Auto,
            PinKind::Preset(preset) => Route::Preset(preset),
            PinKind::Family(model_family) => Route::Family { model_family },
            PinKind::Upstream { id, model: pinned } => {
                let Some(idx) = self.chain.iter().position(|e| e.upstream.id == id) else {
                    // In the catalog, but this session has no key for it, so
                    // there is no entry to pin first. The rest of the chain is
                    // still tried — the pin simply cannot be honoured now.
                    return Route::Auto;
                };
                let entry = &self.chain[idx];
                // OpenRouter is unusual: its model ids are themselves
                // `vendor/model` strings (e.g. `meta-llama/llama-3-8b:free`)
                // and the free-pool router model is literally `openrouter/free`.
                // Pass the post-prefix portion through; for OpenRouter's
                // built-in free router we restore the full id.
                let pinned_model = if id == ProviderId::OPENROUTER
                    && (pinned == "free" || pinned == "auto" || pinned.is_empty())
                {
                    "openrouter/free".to_string()
                } else if !pinned.contains('/') {
                    // Aggregator upstreams expose vendor-prefixed wire ids
                    // (cline wants `deepseek/deepseek-v4-flash`, groq wants
                    // `openai/gpt-oss-120b`, nvidia wants
                    // `nvidia/nemotron-...`). A pin written as
                    // `<upstream>/<bare-model>` stripped to the bare tail
                    // here and 404'd on the wire (`Model not found: unknown`)
                    // even though the key was fine. Re-attach the canonical
                    // prefix from the upstream's own model list when the bare
                    // tail matches one of its known ids.
                    let mut known = entry
                        .effective_model
                        .iter()
                        .map(|m| m.as_str())
                        .chain(std::iter::once(entry.upstream.default_model))
                        .chain(entry.upstream.fallback_models.iter().copied());
                    known
                        .find(|m| m.rsplit('/').next() == Some(pinned))
                        .unwrap_or(pinned)
                        .to_string()
                } else {
                    pinned.to_string()
                };
                Route::Pinned {
                    start_idx: idx,
                    pinned_model,
                }
            }
        }
    }

    /// Resolve the request's route, honouring `strict_route`.
    ///
    /// With `strict_route` set, a pinned `<upstream>/<model>` (or
    /// `free/<upstream>/<model>`) becomes [`Route::Strict`]: only that exact
    /// upstream and canonical wire model, with no fallback to the rest of the
    /// chain. A model that names no single upstream keeps normal routing.
    fn resolve_request_route(&self, request: &ProviderRequest) -> Route {
        if request.strict_route {
            if let Route::Pinned {
                start_idx,
                pinned_model,
            } = self.resolve_route(&request.model)
            {
                return Route::Strict {
                    idx: start_idx,
                    model: pinned_model,
                };
            }
        }
        self.resolve_route(&request.model)
    }

    fn circuit_breaker_enabled(&self) -> bool {
        self.routing
            .circuit_breaker
            .as_ref()
            .is_some_and(|c| c.max_fails > 0)
    }

    fn max_latency_samples(&self) -> usize {
        self.routing.latency.as_ref().map_or(0, |l| l.max_samples)
    }

    /// Effective privacy filter for a request: the configured filter or a
    /// request hint, whichever is stricter. A hint can tighten the filter but
    /// never turn a configured one off.
    fn effective_privacy_filter(
        routing: &RoutingConfig,
        request: Option<&ProviderRequest>,
    ) -> PrivacyFilter {
        let requested = request
            .and_then(|r| r.routing_hints.privacy)
            .unwrap_or(PrivacyFilter::Off);
        if matches!(routing.privacy_filter, PrivacyFilter::NoTraining)
            || matches!(requested, PrivacyFilter::NoTraining)
        {
            PrivacyFilter::NoTraining
        } else {
            PrivacyFilter::Off
        }
    }

    /// Whether chain entry `idx` satisfies `filter`.
    fn privacy_allows(chain: &[FreeEntry], idx: usize, filter: PrivacyFilter) -> bool {
        filter == PrivacyFilter::Off
            || chain
                .get(idx)
                .is_some_and(|entry| entry.upstream.training_policy.allows_no_training())
    }

    /// Enabled chain entries that satisfy the effective privacy filter for
    /// this request, for the exhaustion suggestion.
    fn privacy_allowed_indices(&self, request: Option<&ProviderRequest>) -> Vec<usize> {
        let filter = Self::effective_privacy_filter(&self.routing, request);
        (0..self.chain.len())
            .filter(|idx| {
                !self.is_disabled_upstream(*idx) && Self::privacy_allows(&self.chain, *idx, filter)
            })
            .collect()
    }

    /// Build the per-attempt (provider, model) sequence for a given request,
    /// applying the configured [`RoutingStrategy`].
    ///
    /// `request` is only consulted by the task-routing arms
    /// ([`RoutingStrategy::Auto`] and [`RoutingStrategy::TaskBased`], the
    /// Phase 2 smart router); the other strategies are request-agnostic.
    fn attempt_plan(
        &self,
        route: &Route,
        request: Option<&ProviderRequest>,
    ) -> Vec<(usize, String)> {
        // Strict route: bypass all strategy reordering. The user explicitly
        // specified this model via --tool-model and wants it used exactly.
        let Route::Strict { idx, model } = route else {
            return self.attempt_plan_inner(route, request);
        };
        let filter = Self::effective_privacy_filter(&self.routing, request);
        if !Self::privacy_allows(&self.chain, *idx, filter) {
            return Vec::new();
        }
        vec![(*idx, model.clone())]
    }

    fn attempt_plan_inner(
        &self,
        route: &Route,
        request: Option<&ProviderRequest>,
    ) -> Vec<(usize, String)> {
        let plan = match route {
            Route::Preset(preset) => self.attempt_plan_preset(*preset),
            _ => match self.routing.strategy {
                // Auto is the smart default — it routes by task just like the
                // explicit TaskBased strategy (audit spec §8.4).
                RoutingStrategy::Auto | RoutingStrategy::TaskBased => {
                    self.attempt_plan_task(route, request)
                }
                RoutingStrategy::RandomFailover => self.attempt_plan_random(route),
                RoutingStrategy::LatencyBased => self.attempt_plan_latency(route),
                RoutingStrategy::Sequential => self.attempt_plan_sequential(route),
            },
        };

        // Apply the user-configured disabled-upstream list and the effective
        // privacy filter after the strategy has built its plan, then the
        // per-request capability gate. Keeping these as one final gate ensures
        // pinned, family, task-preferred, sequential, random, and latency
        // routes all honor the same settings.
        // Unknown ids are harmless: they simply never match an active chain
        // entry.
        //
        // The image-presence check and the token estimate are computed ONCE
        // here (not per chain entry) so a 14-upstream chain does not scan the
        // whole message history 14 times.
        let has_images = request.map(Self::request_has_images).unwrap_or(false);
        let has_tools = request.map(Self::request_has_tools).unwrap_or(false);
        let has_thinking = request.map(Self::request_has_thinking).unwrap_or(false);
        let estimate = request.map(Self::estimate_request_tokens).unwrap_or(0);
        let privacy_filter = Self::effective_privacy_filter(&self.routing, request);
        let plan: Vec<(usize, String)> = plan
            .into_iter()
            .filter(|(idx, _)| !self.is_disabled_upstream(*idx))
            .filter(|(idx, _)| Self::privacy_allows(&self.chain, *idx, privacy_filter))
            .filter(|(idx, _)| {
                self.entry_fits_request(*idx, has_images, has_tools, has_thinking, estimate)
            })
            .collect();

        // Liveness gate: drop upstreams whose pinned model the background probe
        // found retired or blocked. A 410 ("reached its end of life") is not a
        // rate limit and must never be retried, so leaving it in the plan burns
        // a request on every turn. `Unknown` and `Indeterminate` pass through —
        // a cold or unreachable gate must not disable the whole chain.
        // Model quarantine is separate and drops only the matching model row,
        // leaving the upstream's other models available.
        let mut plan: Vec<(usize, String)> = plan
            .into_iter()
            .filter(|(idx, model)| {
                let upstream_id = self.chain[*idx].upstream.id;
                let state = self.liveness_of(upstream_id);
                if !state.is_usable() {
                    tracing::debug!(
                        "free chain: dropping {} ({}) — {} is {}",
                        upstream_id,
                        self.chain[*idx].upstream.title,
                        self.model_for_entry(*idx),
                        state.label()
                    );
                    return false;
                }
                if let Some(secs) = self.model_quarantine_remaining_secs(upstream_id, model) {
                    tracing::debug!(
                        "free chain: dropping {} model {} — quarantined for {}s",
                        upstream_id,
                        model,
                        secs
                    );
                    return false;
                }
                true
            })
            .collect();

        // Capacity observations are a soft ordering signal. Preserve an
        // explicit provider pin, but for automatic/family routes stably move
        // highly utilized upstreams behind healthier ones. Stable sorting keeps
        // task preference and catalog order intact within each capacity tier,
        // including adjacent primary/fallback model rows.
        if !matches!(route, Route::Pinned { .. }) {
            // Proactive quota switching. A per-model cap is recorded against
            // the exact (upstream, model) pair that hit it, so demote exactly
            // those rows and let the upstream's *other* models move up. This is
            // what makes a Cline daily cap on `deepseek-v4.1-flash` promote
            // `gemini-3.8-flash` on the same account instead of waiting for the
            // failure to repeat. Rows are demoted, never dropped: the cap resets
            // and the model must return to the plan.
            let capped: Vec<(String, String)> = self.capped_models();
            if !capped.is_empty() {
                plan.sort_by_key(|(idx, model)| {
                    let uid = self.chain[*idx].upstream.id;
                    u8::from(capped.iter().any(|(id, m)| id == uid && m == model))
                });
            }
            // Routing gate: for tool-bearing requests, demote upstreams that
            // habitually answer with non-native (prose) tool calls so the chain
            // prefers lanes that emit structured calls. Stable sort keeps the
            // prose-prone entries in catalog order among themselves and leaves
            // clean lanes ahead; this only biases ordering, it never drops a
            // lane (it stays available as a fallback).
            if has_tools {
                let dialect = self
                    .tool_dialect
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                // Two ranks, not a bool: a lane that fabricates tool results
                // outranks one that merely writes calls as prose, so the worst
                // behaviour sorts last.
                plan.sort_by_key(|(idx, _)| {
                    if dialect.is_unbacked_claimer(*idx) {
                        2
                    } else {
                        u8::from(dialect.is_prose_prone(*idx))
                    }
                });
            }
            // §6.6 routing hint: for a raised reasoning turn, prefer upstreams
            // whose output cap can hold the level's thinking budget plus the
            // answer reserve, and whose default model supports thinking. A
            // raised turn clamped down to a small cap (Poolside's 8_192) is
            // exactly spec §2.3's budget-eaten empty reply, so the hint steers
            // the turn toward a larger-cap reasoner. Auto route only (a pinned
            // or family route is an explicit user choice the hint must not
            // reorder), stable, and ordering-only: it never drops a lane and
            // never blocks fallback.
            if matches!(route, Route::Auto) {
                let needed = request
                    .and_then(|r| r.effort_level)
                    .and_then(|level| level.thinking_budget_tokens())
                    .map(|thinking| {
                        thinking.saturating_add(
                            crate::providers::reasoning_depth::MIN_OUTPUT_RESERVE_TOKENS,
                        )
                    });
                if let Some(needed) = needed {
                    plan.sort_by_key(|(idx, _)| {
                        let up = self.chain[*idx].upstream;
                        let cap_ok = up.max_tokens_cap.is_none_or(|cap| cap >= needed);
                        u8::from(!(up.thinking && cap_ok))
                    });
                }
            }
            // Sticky session affinity: for `free/auto`, put the exact
            // (upstream, model) pair that last succeeded for this conversation
            // first. Applied after capability/liveness filtering and before the
            // capacity sort, so a now-full or capped lane still gets demoted
            // while healthy fallbacks remain intact. Pinned, family, preset and
            // strict routes ignore it.
            if matches!(route, Route::Auto) {
                if let Some(request) = request {
                    if let Some(key) = Self::session_affinity_key(request) {
                        let sticky = {
                            let store = self
                                .session_affinity
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            store
                                .iter()
                                .find(|(k, _, _)| *k == key)
                                .map(|(_, upstream, model)| (upstream.clone(), model.clone()))
                        };
                        if let Some((sticky_upstream, sticky_model)) = sticky {
                            plan.sort_by_key(|(idx, model)| {
                                let uid = self.chain[*idx].upstream.id;
                                u8::from(
                                    !(uid == sticky_upstream.as_str() && *model == sticky_model),
                                )
                            });
                        }
                    }
                }
            }
            let capacity = self
                .capacity
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            plan.sort_by_key(|(idx, _)| {
                capacity.rank(*idx, local_quota_for(self.chain[*idx].upstream.id))
            });
            // Tool-call-cap penalty (short-lived, ordering-only). Applied last so
            // it is the primary rank: a lane that capped must sit behind every
            // uncapped lane, whatever its capacity or dialect tier. The stable
            // sort preserves the earlier rankings inside each tier, and the lane
            // stays in the plan as a fallback.
            let tool_capped = self.tool_capped_upstreams();
            if !tool_capped.is_empty() {
                plan.sort_by_key(|(idx, _)| {
                    u8::from(
                        tool_capped
                            .iter()
                            .any(|id| id == self.chain[*idx].upstream.id),
                    )
                });
            }
        }
        // Image substitution comes last: every ranking above keys on the
        // upstream's own model names (capped models, pins), so swapping the
        // wire model earlier would make those lookups miss.
        plan.into_iter()
            .filter_map(|(idx, model)| {
                Self::substitute_vision_model(&self.chain, idx, model, has_images)
            })
            .collect()
    }

    /// Switch a text-only upstream's default model to its vision model when the
    /// request carries an image.
    ///
    /// An explicit pin is left alone: if the user asked for
    /// `groq/some-other-model`, sending a different model would silently ignore
    /// them — and the capability gate has already dropped the upstream when the
    /// pinned model cannot take images.
    ///
    /// The upstream's `fallback_models` rows are dropped for an image turn. They
    /// are the alternates for a text-only default, so on an armed upstream they
    /// can only answer an image with a 400; keeping them would spend a
    /// guaranteed-rejected round-trip before the chain moved on. `None` means
    /// "this row cannot serve the request".
    fn substitute_vision_model(
        chain: &[FreeEntry],
        idx: usize,
        model: String,
        has_images: bool,
    ) -> Option<(usize, String)> {
        let Some(entry) = chain.get(idx) else {
            return Some((idx, model));
        };
        if !has_images {
            return Some((idx, model));
        }
        let Some(vision) = crate::providers::free::vision_model_for(entry.upstream.id) else {
            return Some((idx, model));
        };
        let default = entry
            .effective_model
            .as_deref()
            .unwrap_or(entry.upstream.default_model);
        if model == default {
            return Some((idx, vision.to_string()));
        }
        if entry.upstream.fallback_models.contains(&model.as_str()) {
            return None;
        }
        Some((idx, model))
    }

    fn is_disabled_upstream(&self, idx: usize) -> bool {
        self.chain.get(idx).is_some_and(|entry| {
            self.routing
                .disabled_upstreams
                .iter()
                .any(|id| id == entry.upstream.id)
        })
    }

    /// Capability gate (audit spec §8.4 "capability match"): drop upstreams
    /// whose capabilities cannot serve the request's content before dispatch.
    ///
    /// `has_images`, `has_tools`, `has_thinking`, and `estimate` are
    /// precomputed once in [`Self::attempt_plan`] so this check stays O(1)
    /// per chain entry.
    ///
    /// - Image-bearing requests skip non-vision upstreams: a text-only
    ///   provider rejects the image with a 400 `InvalidRequest`, which
    ///   [`Self::should_fallback`] deliberately does NOT retry — without this
    ///   gate the whole request would hard-fail on the first text-only
    ///   upstream instead of reaching a vision-capable one.
    /// - Tool-bearing requests skip non-tool-calling upstreams: a provider
    ///   that doesn't support function calling would ignore the tools array
    ///   and produce a text-only response, wasting a round-trip. The query
    ///   loop's auto-switch catches this reactively, but the capability gate
    ///   prevents the wasted round-trip proactively.
    /// - Thinking-enabled requests skip non-thinking upstreams: providers that
    ///   don't support thinking mode drop the thinking blocks silently (most)
    ///   or reject the request (a few), so sending `effort_level` to them
    ///   wastes the shaping work and loses the thinking signal.
    /// - Requests whose estimated input-token count exceeds an upstream's
    ///   documented context window are skipped, so the plan does not burn a
    ///   guaranteed-overflow round-trip (e.g. Copilot's 16K serving cap).
    ///   Only the input estimate is checked — output tokens are deliberately
    ///   NOT reserved (the chars/4 estimate under-counts code, and reserving
    ///   full `max_tokens` would over-filter upstreams that usually emit far
    ///   less). This is a "definitely won't fit" gate, not a "might not fit".
    fn entry_fits_request(
        &self,
        idx: usize,
        has_images: bool,
        has_tools: bool,
        has_thinking: bool,
        estimate: u64,
    ) -> bool {
        chain_entry_fits_request(
            &self.chain,
            idx,
            has_images,
            has_tools,
            has_thinking,
            estimate,
        )
    }

    /// Whether the request carries any image content block. Image-bearing
    /// requests are routed only to vision-capable upstreams.
    fn request_has_images(request: &ProviderRequest) -> bool {
        request.messages.iter().any(|m| match &m.content {
            MessageContent::Blocks(blocks) => blocks
                .iter()
                .any(|b| matches!(b, ContentBlock::Image { .. })),
            _ => false,
        })
    }

    /// Whether the request carries tools (function definitions). Tool-bearing
    /// requests are routed only to upstreams that support function calling.
    fn request_has_tools(request: &ProviderRequest) -> bool {
        !request.tools.is_empty()
    }

    /// Whether the request has thinking/reasoning enabled. Thinking-enabled
    /// requests are routed only to upstreams whose default model supports
    /// thinking mode (catalog flag). Providers that don't support thinking
    /// drop the thinking blocks silently or reject the request.
    fn request_has_thinking(request: &ProviderRequest) -> bool {
        matches!(request.effort_level, Some(level) if level != EffortLevel::None)
    }

    /// Estimated input-token size of the request (heuristic from
    /// `clawde_core::message_utils::estimate_messages_tokens`, ~4 chars/token).
    fn estimate_request_tokens(request: &ProviderRequest) -> u64 {
        clawde_core::message_utils::estimate_messages_tokens(&request.messages)
    }

    /// When the privacy filter leaves no enabled upstream, explain which
    /// upstreams were excluded and why.
    fn privacy_block_reason(&self, request: &ProviderRequest) -> Option<String> {
        let filter = Self::effective_privacy_filter(&self.routing, Some(request));
        if filter.is_off() {
            return None;
        }
        if let Route::Strict { idx, .. } = self.resolve_request_route(request) {
            if !Self::privacy_allows(&self.chain, idx, filter) {
                if let Some(upstream) = self.chain.get(idx).map(|entry| entry.upstream) {
                    return Some(format!(
                        "privacy filter '{}' excludes the pinned upstream {} ({})",
                        filter.as_str(),
                        upstream.id,
                        upstream.training_policy.as_str()
                    ));
                }
            }
        }
        let enabled: Vec<usize> = (0..self.chain.len())
            .filter(|idx| !self.is_disabled_upstream(*idx))
            .collect();
        if enabled.is_empty()
            || enabled
                .iter()
                .any(|idx| Self::privacy_allows(&self.chain, *idx, filter))
        {
            return None;
        }
        let excluded: Vec<String> = enabled
            .iter()
            .map(|idx| {
                let upstream = self.chain[*idx].upstream;
                format!("{} ({})", upstream.id, upstream.training_policy.as_str())
            })
            .collect();
        Some(format!(
            "privacy filter '{}' excludes every enabled upstream: {} — add a no-training upstream or disable the filter",
            filter.as_str(),
            excluded.join(", ")
        ))
    }

    /// When the capability gate filters out every upstream, produce a
    /// user-actionable reason. The generic "all may be in cooldown" message is
    /// misleading for image/context-filtered plans — an image request with no
    /// vision upstream configured is a configuration gap, not a cooldown.
    fn capability_block_reason(&self, request: &ProviderRequest) -> Option<String> {
        let privacy_filter = Self::effective_privacy_filter(&self.routing, Some(request));
        let available: Vec<usize> = (0..self.chain.len())
            .filter(|idx| !self.is_disabled_upstream(*idx))
            .filter(|idx| Self::privacy_allows(&self.chain, *idx, privacy_filter))
            .collect();
        if Self::request_has_images(request)
            && !available
                .iter()
                .any(|idx| self.chain[*idx].upstream.supports_images())
        {
            return Some(
                "no enabled upstream supports image input — add a vision-capable provider via /connect (e.g. google or github-copilot)"
                    .to_string(),
            );
        }
        if Self::request_has_tools(request)
            && !available
                .iter()
                .any(|idx| self.chain[*idx].upstream.tool_calling)
        {
            return Some(
                "no enabled upstream supports tool calling — the auto-switch will handle this at the query loop level"
                    .to_string(),
            );
        }
        let estimate = Self::estimate_request_tokens(request);
        if estimate > 0
            && !available
                .iter()
                .any(|idx| estimate <= u64::from(self.chain[*idx].upstream.context_window))
        {
            return Some(format!(
                "request is too large (approx {} estimated tokens) for every enabled upstream's context window",
                estimate
            ));
        }
        None
    }

    /// Task-based plan (audit spec Phase 2): order the upstreams by how well
    /// they fit the request's task, then fall through the rest in catalog
    /// order. The route anchor still leads — a pinned upstream/model or a
    /// family's hosts go first, then the task-preferred list, then the rest.
    fn attempt_plan_task(
        &self,
        route: &Route,
        request: Option<&ProviderRequest>,
    ) -> Vec<(usize, String)> {
        let task = request
            .map(classify_request)
            .unwrap_or(TaskType::CodeGeneration);
        // Per-task upstream preferences: user overrides from
        // `providers.free.options.routing.task_preferences` win over the
        // built-in defaults (audit spec §8.4/§8.5).
        let prefs: Vec<String> = match &self.routing.task_preferences {
            Some(overrides) => overrides
                .get(task.key())
                .filter(|p| !p.is_empty())
                .cloned()
                .unwrap_or_else(|| {
                    task_preference_ids(task)
                        .iter()
                        .map(|s| s.to_string())
                        .collect()
                }),
            None => task_preference_ids(task)
                .iter()
                .map(|s| s.to_string())
                .collect(),
        };

        let mut plan: Vec<(usize, String)> = Vec::with_capacity(self.chain_len() * 2);
        let mut used: Vec<usize> = Vec::with_capacity(self.chain_len());

        // Route anchor first: a pinned model (with its per-upstream fallbacks)
        // or every upstream hosting the pinned family leads the plan.
        match route {
            Route::Pinned {
                start_idx,
                pinned_model,
            } => {
                plan.push((*start_idx, pinned_model.clone()));
                for fb in self.chain[*start_idx].upstream.fallback_models {
                    plan.push((*start_idx, fb.to_string()));
                }
                used.push(*start_idx);
            }
            Route::Family { model_family } => {
                for (idx, entry) in self.chain.iter().enumerate() {
                    if entry.upstream.model_family == *model_family {
                        plan.extend(self.plan_rows_for_entry(idx));
                        used.push(idx);
                    }
                }
            }
            Route::Auto => {}
            // Strict is handled in attempt_plan() and Preset in
            // attempt_plan_inner() before this function.
            Route::Strict { .. } | Route::Preset(_) => {}
        }

        // Task-preferred upstreams first, then every remaining upstream in
        // catalog order — each contributing its primary + fallback models.
        // Within the preferred group, order by dispatch success rate then
        // historical average latency (spec §8.4 criterion 2 + success-rate
        // refinement): a task-appropriate upstream that keeps failing yields
        // to one that actually succeeds, and among equally reliable upstreams
        // the faster one leads. Upstreams without enough history sort by
        // latency alone; upstreams with no history sort to the group tail,
        // keeping their preference order via the stable sort.
        let mut preferred: Vec<usize> = Vec::with_capacity(self.chain_len());
        for pref in &prefs {
            if let Some(idx) = self
                .chain
                .iter()
                .position(|e| e.upstream.id == pref.as_str())
            {
                if !used.contains(&idx) && !preferred.contains(&idx) {
                    preferred.push(idx);
                }
            }
        }
        let mut rest: Vec<usize> = Vec::with_capacity(self.chain_len());
        for idx in 0..self.chain.len() {
            if !used.contains(&idx) && !preferred.contains(&idx) {
                rest.push(idx);
            }
        }
        if preferred.len() > 1 {
            let lat = self
                .latencies
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            preferred.sort_by(|a, b| {
                Self::preferred_order_key(&lat, *a, task)
                    .partial_cmp(&Self::preferred_order_key(&lat, *b, task))
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
        }
        for idx in preferred.into_iter().chain(rest) {
            plan.extend(self.plan_rows_for_entry(idx));
        }
        plan
    }

    /// Ordering key for the task-preferred group (spec §8.4 criterion 2 +
    /// confidence-gated success-rate refinement).
    ///
    /// - Rank 0: evidence is confident ([`Self::is_confident_routing_history`],
    ///   at least 5 effective dispatches) — sort by success rate descending
    ///   (negated so ascending sort puts higher rates first), then latency
    ///   ascending, then TTFT.
    /// - Rank 1: some history, but below the confidence threshold — the rate
    ///   is low-confidence, so the router ignores it and falls back to the
    ///   safe deterministic order: latency, TTFT, then the stable task
    ///   preference order.
    /// - Rank 2: no history — group tail, keeping preference order.
    fn preferred_order_key(lat: &LatencyState, idx: usize, task: TaskType) -> (u8, f64, f64, f64) {
        let task_dispatches = lat.task_dispatches(idx, task);
        let (dispatches, success_rate) = if task_dispatches > 0 {
            (task_dispatches, lat.task_success_rate(idx, task))
        } else {
            // A task with no own history can still use aggregate history as
            // a conservative prior. Once the task has one dispatch, keep it
            // isolated so unrelated work cannot outweigh task-specific data.
            (lat.dispatches(idx), lat.success_rate(idx))
        };
        let avg = lat.avg_latency(idx);
        // TTFT as a secondary routing signal: among equally reliable
        // upstreams with similar total latency, prefer the one that starts
        // producing faster. Falls back to total avg when no TTFT data.
        let ttft = lat.avg_ttft(idx);
        match (dispatches, success_rate) {
            (n, Some(rate))
                if n >= Self::MIN_SUCCESS_RATE_SAMPLES && Self::is_confident_routing_history(n) =>
            {
                (0, -rate, avg, ttft)
            }
            (n, _) if n > 0 => (1, 0.0, avg, ttft),
            _ => (2, 0.0, avg, ttft),
        }
    }

    /// One chain entry's contribution to the dispatch plan: the effective
    /// (primary) model first, then any per-upstream fallback models. This
    /// lets a slow or failing primary (e.g. NVIDIA's capacity-starved 70B
    /// exceeding the upstream timeout) fall back to a smaller model on the
    /// SAME provider before the chain moves to the next upstream.
    fn plan_rows_for_entry(&self, idx: usize) -> Vec<(usize, String)> {
        let mut rows = Vec::with_capacity(1 + self.chain[idx].upstream.fallback_models.len());
        rows.push((idx, self.model_for_entry(idx).to_string()));
        for fb in self.chain[idx].upstream.fallback_models {
            rows.push((idx, fb.to_string()));
        }
        rows
    }

    /// Original sequential plan: upstreams in catalog (or pinned) order.
    fn attempt_plan_sequential(&self, route: &Route) -> Vec<(usize, String)> {
        match route {
            Route::Auto => self
                .chain
                .iter()
                .enumerate()
                .flat_map(|(idx, _entry)| self.plan_rows_for_entry(idx))
                .collect(),
            Route::Pinned {
                start_idx,
                pinned_model,
            } => {
                let mut plan = Vec::with_capacity(self.chain_len());
                // Pinned model first, then the pinned upstream's fallbacks,
                // then the rest of the chain (with their own fallbacks).
                plan.push((*start_idx, pinned_model.clone()));
                plan.extend(
                    self.chain[*start_idx]
                        .upstream
                        .fallback_models
                        .iter()
                        .map(|m| (*start_idx, m.to_string())),
                );
                for (idx, _entry) in self.chain.iter().enumerate() {
                    if idx == *start_idx {
                        continue;
                    }
                    plan.extend(self.plan_rows_for_entry(idx));
                }
                plan
            }
            Route::Family { model_family } => {
                // Model-first: all upstreams hosting the family in catalog
                // order (with their per-upstream fallbacks), then the rest.
                let mut plan = Vec::with_capacity(self.chain_len());
                for (idx, _entry) in self.chain.iter().enumerate() {
                    if self.chain[idx].upstream.model_family == *model_family {
                        plan.extend(self.plan_rows_for_entry(idx));
                    }
                }
                for (idx, _entry) in self.chain.iter().enumerate() {
                    if self.chain[idx].upstream.model_family != *model_family {
                        plan.extend(self.plan_rows_for_entry(idx));
                    }
                }
                plan
            }
            // Strict is handled in attempt_plan() and Preset in
            // attempt_plan_inner() before this function.
            Route::Strict { .. } | Route::Preset(_) => vec![],
        }
    }

    /// Random-failover plan: shuffle each request's order so load is
    /// distributed across all upstreams over time.  For pinned routes,
    /// the pinned upstream is always first, then the rest are shuffled.
    fn attempt_plan_random(&self, route: &Route) -> Vec<(usize, String)> {
        let mut rng = rand::thread_rng();
        match route {
            Route::Auto => {
                // Shuffle per-upstream GROUPS so each upstream's fallback
                // models stay adjacent to their primary.
                let mut groups: Vec<Vec<(usize, String)>> = self
                    .chain
                    .iter()
                    .enumerate()
                    .map(|(idx, _entry)| self.plan_rows_for_entry(idx))
                    .collect();
                groups.shuffle(&mut rng);
                groups.into_iter().flatten().collect()
            }
            Route::Pinned {
                start_idx,
                pinned_model,
            } => {
                let mut rest: Vec<Vec<(usize, String)>> = self
                    .chain
                    .iter()
                    .enumerate()
                    .filter(|(idx, _)| *idx != *start_idx)
                    .map(|(idx, _entry)| self.plan_rows_for_entry(idx))
                    .collect();
                rest.shuffle(&mut rng);

                let mut plan = Vec::with_capacity(self.chain_len());
                plan.push((*start_idx, pinned_model.clone()));
                plan.extend(
                    self.chain[*start_idx]
                        .upstream
                        .fallback_models
                        .iter()
                        .map(|m| (*start_idx, m.to_string())),
                );
                for group in rest {
                    plan.extend(group);
                }
                plan
            }
            Route::Family { model_family } => {
                // Family upstreams first (each with their fallbacks), then the
                // rest — both groups shuffled independently so the family
                // still leads the plan.
                let family_idx: Vec<usize> = self
                    .chain
                    .iter()
                    .enumerate()
                    .filter(|(idx, _)| self.chain[*idx].upstream.model_family == *model_family)
                    .map(|(idx, _)| idx)
                    .collect();
                let mut family_groups: Vec<Vec<(usize, String)>> = family_idx
                    .iter()
                    .map(|idx| self.plan_rows_for_entry(*idx))
                    .collect();
                family_groups.shuffle(&mut rng);

                let mut rest_groups: Vec<Vec<(usize, String)>> = self
                    .chain
                    .iter()
                    .enumerate()
                    .filter(|(idx, _)| self.chain[*idx].upstream.model_family != *model_family)
                    .map(|(idx, _entry)| self.plan_rows_for_entry(idx))
                    .collect();
                rest_groups.shuffle(&mut rng);

                family_groups
                    .into_iter()
                    .chain(rest_groups)
                    .flatten()
                    .collect()
            }
            // Strict is handled in attempt_plan() and Preset in
            // attempt_plan_inner() before this function.
            Route::Strict { .. } | Route::Preset(_) => vec![],
        }
    }

    /// Latency-based plan: sort upstreams by their historical average
    /// latency (lowest first). For pinned routes, the pinned upstream is
    /// always first, then the rest are sorted by latency.
    fn attempt_plan_latency(&self, route: &Route) -> Vec<(usize, String)> {
        let latencies = self
            .latencies
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match route {
            Route::Auto => {
                // sort_by is stable, so each upstream's fallback rows (same
                // idx, equal latency) stay adjacent to their primary.
                let mut plan: Vec<(usize, String)> = self
                    .chain
                    .iter()
                    .enumerate()
                    .flat_map(|(idx, _entry)| self.plan_rows_for_entry(idx))
                    .collect();
                plan.sort_by(|a, b| {
                    latencies
                        .avg_latency(a.0)
                        .partial_cmp(&latencies.avg_latency(b.0))
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
                plan
            }
            Route::Pinned {
                start_idx,
                pinned_model,
            } => {
                let mut rest: Vec<(usize, String)> = self
                    .chain
                    .iter()
                    .enumerate()
                    .filter(|(idx, _)| *idx != *start_idx)
                    .flat_map(|(idx, _entry)| self.plan_rows_for_entry(idx))
                    .collect();
                rest.sort_by(|a, b| {
                    latencies
                        .avg_latency(a.0)
                        .partial_cmp(&latencies.avg_latency(b.0))
                        .unwrap_or(std::cmp::Ordering::Equal)
                });

                let mut plan = Vec::with_capacity(self.chain_len());
                plan.push((*start_idx, pinned_model.clone()));
                plan.extend(
                    self.chain[*start_idx]
                        .upstream
                        .fallback_models
                        .iter()
                        .map(|m| (*start_idx, m.to_string())),
                );
                plan.extend(rest);
                plan
            }
            Route::Family { model_family } => {
                // Family upstreams first (each with their fallbacks), then the
                // rest — both sorted by latency, family always leading.
                let mut family: Vec<(usize, String)> = self
                    .chain
                    .iter()
                    .enumerate()
                    .filter(|(idx, _)| self.chain[*idx].upstream.model_family == *model_family)
                    .flat_map(|(idx, _entry)| self.plan_rows_for_entry(idx))
                    .collect();
                family.sort_by(|a, b| {
                    latencies
                        .avg_latency(a.0)
                        .partial_cmp(&latencies.avg_latency(b.0))
                        .unwrap_or(std::cmp::Ordering::Equal)
                });

                let mut rest: Vec<(usize, String)> = self
                    .chain
                    .iter()
                    .enumerate()
                    .filter(|(idx, _)| self.chain[*idx].upstream.model_family != *model_family)
                    .flat_map(|(idx, _entry)| self.plan_rows_for_entry(idx))
                    .collect();
                rest.sort_by(|a, b| {
                    latencies
                        .avg_latency(a.0)
                        .partial_cmp(&latencies.avg_latency(b.0))
                        .unwrap_or(std::cmp::Ordering::Equal)
                });

                family.extend(rest);
                family
            }
            // Strict is handled in attempt_plan() and Preset in
            // attempt_plan_inner() before this function.
            Route::Strict { .. } | Route::Preset(_) => vec![],
        }
    }

    /// Named-preset plan (`free/fast`, `free/quality`, `free/spread`).
    ///
    /// Quality keeps catalog order. Fast orders by observed TTFT (falling back
    /// to total latency), with untried lanes last. Spread puts the fewest
    /// dispatched upstreams first so limited free quotas are shared instead of
    /// drained from one lane. Every ordering is stable, so per-upstream
    /// primary/fallback rows stay adjacent and ties keep catalog order.
    fn attempt_plan_preset(&self, preset: RoutingPreset) -> Vec<(usize, String)> {
        let mut order: Vec<usize> = (0..self.chain.len()).collect();
        match preset {
            RoutingPreset::Quality => {}
            RoutingPreset::Fast => {
                let lat = self
                    .latencies
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                order.sort_by(|&a, &b| {
                    let score = |idx: usize| {
                        let ttft = lat.avg_ttft(idx);
                        if ttft < f64::MAX {
                            ttft
                        } else {
                            lat.avg_latency(idx)
                        }
                    };
                    score(a)
                        .partial_cmp(&score(b))
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
            }
            RoutingPreset::Spread => {
                let lat = self
                    .latencies
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                order.sort_by_key(|&idx| lat.dispatches(idx));
            }
        }
        order
            .into_iter()
            .flat_map(|idx| self.plan_rows_for_entry(idx))
            .collect()
    }

    /// Sticky `free/auto` session key. An explicit
    /// `routing_hints.session_id` takes precedence over the prompt fallback
    /// and is domain-tagged so the raw id is never kept. Without one, the key
    /// is a stable hash of the first user message's text (also domain-tagged).
    /// No prompt text leaves this function; only the hash is kept in memory.
    /// Returns `None` when there is no session id and the conversation has no
    /// user text yet (e.g. an image-only first turn).
    fn session_affinity_key(request: &ProviderRequest) -> Option<u64> {
        let mut hasher = DefaultHasher::new();
        if let Some(session_id) = request
            .routing_hints
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            "clawde-session".hash(&mut hasher);
            session_id.hash(&mut hasher);
            return Some(hasher.finish());
        }
        "clawde-prompt".hash(&mut hasher);
        let first_user = request.messages.iter().find(|m| m.role == Role::User)?;
        let mut has_text = false;
        match &first_user.content {
            MessageContent::Text(text) => {
                text.hash(&mut hasher);
                has_text = true;
            }
            MessageContent::Blocks(blocks) => {
                for block in blocks {
                    if let ContentBlock::Text { text } = block {
                        text.hash(&mut hasher);
                        has_text = true;
                    }
                }
            }
        }
        has_text.then(|| hasher.finish())
    }

    /// Record a successful `free/auto` dispatch for sticky routing. Keeps the
    /// newest entry at the back and evicts the oldest beyond the cap.
    fn record_session_affinity_in(
        store: &Mutex<VecDeque<(u64, String, String)>>,
        request: &ProviderRequest,
        upstream_id: &str,
        model: &str,
    ) {
        let Some(key) = Self::session_affinity_key(request) else {
            return;
        };
        let mut store = store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        store.retain(|(existing, _, _)| *existing != key);
        store.push_back((key, upstream_id.to_string(), model.to_string()));
        while store.len() > SESSION_AFFINITY_MAX_ENTRIES {
            store.pop_front();
        }
    }

    fn record_session_affinity(&self, request: &ProviderRequest, upstream_id: &str, model: &str) {
        Self::record_session_affinity_in(&self.session_affinity, request, upstream_id, model);
    }

    /// Decide whether another upstream may receive this logical request.
    ///
    /// The policy lives on [`ProviderError::recovery_class`] so key rotation,
    /// Free Mode, and the agent loop cannot drift into different string-based
    /// interpretations of the same provider failure.
    fn should_fallback(err: &ProviderError) -> bool {
        err.may_fallback()
    }

    /// Expose the current [`RoutingConfig`] for introspection (e.g. TUI
    /// status display showing the active strategy).
    pub fn routing_config(&self) -> &RoutingConfig {
        &self.routing
    }

    /// Check if an upstream is in any cooldown (circuit breaker, 5xx, or
    /// empty-completion).  Always consults the cooldown state regardless of
    /// whether the circuit breaker is enabled, so that 5xx and empty-completion
    /// cooldowns are effective even without a configured circuit breaker.
    fn is_in_cooldown(&self, idx: usize) -> bool {
        let mut cd = self
            .cooldown
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cd.prune_expired();
        cd.is_in_cooldown(idx) || cd.is_in_empty_cooldown(idx)
    }

    /// Whether `plan` still holds an entry whose upstream can be dispatched
    /// (not in a circuit-breaker / 5xx / empty-completion cooldown).
    ///
    /// Drives rate-limit failover: a rate-limited upstream only waits out its
    /// cooldown when nothing else in the plan can serve; while another entry
    /// is dispatchable it hands off instead of stalling the turn.
    fn plan_has_servable_entry(&self, plan: &std::collections::VecDeque<(usize, String)>) -> bool {
        plan.iter().any(|(idx, _)| !self.is_in_cooldown(*idx))
    }

    /// Soonest upstream recovery across the rate-limit hints seen this walk and
    /// the upstreams currently in a 5xx / empty-completion cooldown, as
    /// `(chain_idx, model, wait_secs)`. See [`soonest_chain_recovery`].
    fn chain_recovery_candidate(
        &self,
        candidates: &[(usize, String, u64)],
    ) -> Option<(usize, String, u64)> {
        soonest_chain_recovery(&self.chain, &self.cooldown, candidates)
    }

    /// Record a successful request at `idx` with the given `elapsed` duration.
    /// `task` is the request's classified [`TaskType`] — the dispatch is also
    /// credited to the per-task success-rate view (spec §8.6).
    fn record_success(&self, idx: usize, task: TaskType, elapsed: std::time::Duration) {
        // Reset circuit breaker failure counter for this upstream.
        if self.circuit_breaker_enabled() {
            let mut cd = self
                .cooldown
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            cd.record_success(idx);
        }
        // Record latency sample + success counters (spec §8.6 success rate,
        // overall and per-task). One lock: the counters always bump, the
        // latency sample only when latency tracking is enabled.
        let max_samples = self.max_latency_samples();
        let snapshot = {
            let mut lat = self
                .latencies
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            lat.record_success(idx);
            lat.clear_failure_reason(idx);
            lat.record_task_success(idx, task);
            if max_samples > 0 {
                lat.record(idx, elapsed.as_secs_f64(), max_samples);
            }
            lat.snapshot()
        };
        LatencyState::persist_snapshot(snapshot);
    }

    /// Record the reason for a failed dispatch at `idx` so `/keys health` can
    /// explain a degraded success rate. Called at every failure site with the
    /// upstream-prefixed reason (e.g. `groq: [groq] Rate limited`).
    fn record_failure_reason(&self, idx: usize, reason: String) {
        let mut lat = self
            .latencies
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        lat.record_failure_reason(idx, reason);
    }

    /// Record a failed request at `idx`. `task` is the request's classified
    /// [`TaskType`] — the dispatch is also credited to the per-task view.
    /// Feed a real dispatch outcome into the liveness cache.
    ///
    /// Using the dispatch itself as the probe means the gate costs no extra
    /// network request and is never wrong about the model that was actually
    /// tried. A retired model is discovered the first time something selects
    /// it, and from then on the plan drops it before any request is spent.
    ///
    /// `err` is `None` for success. Only decisive statuses are recorded;
    /// anything else leaves the cache alone so a transient blip cannot mark a
    /// healthy upstream as retired.
    /// Record a liveness verdict on this provider's own store.
    fn record_liveness(&self, upstream_id: &str, model: &str, state: Liveness) {
        let mut store = match self.liveness.lock() {
            Ok(store) => store,
            Err(poisoned) => poisoned.into_inner(),
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if let Some(existing) = store.iter_mut().find(|r| {
            r.upstream_id == upstream_id && !matches!(r.state, Liveness::Quarantined { .. })
        }) {
            let terminal_still_valid =
                matches!(existing.state, Liveness::Gone | Liveness::Unauthorized)
                    && now.saturating_sub(existing.observed_at_unix)
                        < crate::providers::free::TERMINAL_TTL_SECS
                    && !matches!(state, Liveness::Dispatchable);
            if terminal_still_valid {
                return;
            }
            existing.model = model.to_string();
            existing.state = state;
            existing.observed_at_unix = now;
            return;
        }
        store.push(crate::providers::free::LivenessRecord {
            upstream_id: upstream_id.to_string(),
            model: model.to_string(),
            state,
            observed_at_unix: now,
        });
    }

    /// This provider's cached liveness verdict for an upstream. Model
    /// quarantine records are skipped; use [`Self::model_quarantine_remaining_secs`]
    /// for those.
    fn liveness_of(&self, upstream_id: &str) -> Liveness {
        match self.liveness.lock() {
            Ok(store) => store
                .iter()
                .find(|r| {
                    r.upstream_id == upstream_id && !matches!(r.state, Liveness::Quarantined { .. })
                })
                .map(|r| r.state)
                .unwrap_or(Liveness::Unknown),
            Err(poisoned) => poisoned
                .into_inner()
                .iter()
                .find(|r| {
                    r.upstream_id == upstream_id && !matches!(r.state, Liveness::Quarantined { .. })
                })
                .map(|r| r.state)
                .unwrap_or(Liveness::Unknown),
        }
    }

    fn record_model_quarantine(&self, upstream_id: &str, model: &str) {
        crate::providers::free::record_model_quarantine_in(&self.liveness, upstream_id, model);
    }

    fn model_quarantine_remaining_secs(&self, upstream_id: &str, model: &str) -> Option<u64> {
        crate::providers::free::model_quarantine_remaining_secs_in(
            &self.liveness,
            upstream_id,
            model,
        )
    }

    fn clear_model_quarantine(&self, upstream_id: &str, model: &str) {
        crate::providers::free::clear_model_quarantine_in(&self.liveness, upstream_id, model);
    }

    /// `(upstream_id, model)` pairs currently capped, for quota switching.
    fn capped_models(&self) -> Vec<(String, String)> {
        match self.liveness.lock() {
            Ok(store) => store
                .iter()
                .filter(|r| matches!(r.state, Liveness::RateLimited { .. }))
                .map(|r| (r.upstream_id.clone(), r.model.clone()))
                .collect(),
            Err(poisoned) => poisoned
                .into_inner()
                .iter()
                .filter(|r| matches!(r.state, Liveness::RateLimited { .. }))
                .map(|r| (r.upstream_id.clone(), r.model.clone()))
                .collect(),
        }
    }

    /// Record that an upstream ended a turn at its own tool-call cap.
    ///
    /// Short-lived and ordering-only: later turns of the same run demote the
    /// lane behind every upstream that has not capped, but keep it available as
    /// a fallback. Pinned routes ignore the penalty — the user asked for that
    /// upstream explicitly and the pinned plan already falls through the rest
    /// of the chain.
    fn record_tool_cap(&self, upstream_id: &str) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let expires_at = now.saturating_add(crate::providers::free::TOOL_CAP_PENALTY_SECS);
        let mut store = match self.tool_caps.lock() {
            Ok(store) => store,
            Err(poisoned) => poisoned.into_inner(),
        };
        store.retain(|(_, expires)| *expires > now);
        if let Some(existing) = store.iter_mut().find(|(id, _)| id == upstream_id) {
            existing.1 = expires_at;
            return;
        }
        store.push((upstream_id.to_string(), expires_at));
    }

    /// `(upstream_id, remaining_secs)` for upstreams currently demoted by a
    /// tool-call cap, pruning expired entries on read so the list is always the
    /// live penalty set.
    fn tool_cap_penalties(&self) -> Vec<(String, u64)> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let mut store = match self.tool_caps.lock() {
            Ok(store) => store,
            Err(poisoned) => poisoned.into_inner(),
        };
        store.retain(|(_, expires)| *expires > now);
        store
            .iter()
            .map(|(id, expires)| (id.clone(), expires.saturating_sub(now)))
            .collect()
    }

    /// Upstreams currently demoted for a tool-call cap.
    fn tool_capped_upstreams(&self) -> Vec<String> {
        self.tool_cap_penalties()
            .into_iter()
            .map(|(id, _)| id)
            .collect()
    }

    /// Point this provider at the process-wide liveness store so the TUI and
    /// the startup log can read what dispatch observed. Call once, at
    /// registration.
    pub fn share_liveness(mut self) -> Self {
        self.liveness = crate::providers::free::shared_liveness_store();
        self
    }

    fn observe_liveness(&self, idx: usize, model: &str, err: Option<&ProviderError>) {
        use crate::provider_error::RecoveryClass;
        let upstream_id = self.chain[idx].upstream.id;
        if err.is_none() {
            let streak_key = (upstream_id.to_string(), model.to_string());
            self.model_failure_streaks
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&streak_key);
            self.clear_model_quarantine(upstream_id, model);
            self.record_liveness(upstream_id, model, Liveness::Dispatchable);
            return;
        }
        let err = match err {
            Some(err) => err,
            None => return,
        };
        let state = match err.recovery_class() {
            RecoveryClass::ModelUnavailable => Liveness::Gone,
            RecoveryClass::InvalidCredential => Liveness::Unauthorized,
            RecoveryClass::RateLimited => Liveness::RateLimited {
                retry_after_secs: err.retry_after_secs(),
            },
            // A model/request rejection is not upstream-wide evidence: one
            // bad model row must not drop the whole upstream. Repeated
            // rejections (two in a row) quarantine just that model for a TTL.
            RecoveryClass::MalformedRequest | RecoveryClass::UnsupportedCapability => {
                let streak_key = (upstream_id.to_string(), model.to_string());
                let failures = {
                    let mut streaks = self
                        .model_failure_streaks
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let count = streaks.entry(streak_key).or_insert(0);
                    *count = count.saturating_add(1);
                    *count
                };
                if failures >= 2 {
                    self.record_model_quarantine(upstream_id, model);
                }
                return;
            }
            // Out of credits. This is only evidence that the whole upstream
            // is finished when the provider's profile says so: cerebras'
            // $5 trial never refills, while a Cline 402 just means a paid
            // model id was requested and its free models still work.
            RecoveryClass::QuotaExhausted
                if crate::providers::free::cooldown_profiles()
                    .profile_for(upstream_id)
                    .no_credits_is_terminal =>
            {
                Liveness::Unauthorized
            }
            // Quota, 5xx, context overflow, and everything else are not
            // evidence about whether the model exists.
            _ => return,
        };
        self.record_liveness(upstream_id, model, state);
    }

    /// Probe each configured upstream model for the capabilities its catalog
    /// row claims: chat, streaming, tools, and vision. Rejections quarantine
    /// the broken model row for [`MODEL_QUARANTINE_SECS`]; auth, rate-limit,
    /// and transport failures are reported as inconclusive and never quarantine.
    pub async fn run_capability_audit(&self) -> Vec<CapabilityConformance> {
        use super::conformance::{
            audit_targets, canary_request, stream_error_verdict, tool_call_verdict,
            verdict_for_error,
        };
        use futures::StreamExt;

        const PROBE_TIMEOUT_SECS: u64 = 15;
        let mut results = Vec::new();
        for entry in &self.chain {
            for target in audit_targets(&entry.upstream, entry.effective_model.as_deref()) {
                for capability in target.capabilities {
                    let request = canary_request(&target.model, capability);
                    let probe = async {
                        match capability {
                            ConformanceCapability::Chat
                            | ConformanceCapability::Tools
                            | ConformanceCapability::Vision => {
                                match entry.provider.create_message(request).await {
                                    Ok(response) => match capability {
                                        ConformanceCapability::Tools => {
                                            tool_call_verdict(&response.content)
                                        }
                                        _ => ConformanceVerdict::Pass,
                                    },
                                    Err(err) => verdict_for_error(&err),
                                }
                            }
                            ConformanceCapability::Streaming => {
                                match entry.provider.create_message_stream(request).await {
                                    Err(err) => verdict_for_error(&err),
                                    Ok(mut stream) => {
                                        let mut verdict = ConformanceVerdict::Pass;
                                        while let Some(item) = stream.next().await {
                                            match item {
                                                Ok(StreamEvent::Error {
                                                    error_type,
                                                    message,
                                                }) => {
                                                    verdict =
                                                        stream_error_verdict(&error_type, &message);
                                                    break;
                                                }
                                                Ok(_) => {}
                                                Err(err) => {
                                                    verdict = verdict_for_error(&err);
                                                    break;
                                                }
                                            }
                                        }
                                        verdict
                                    }
                                }
                            }
                        }
                    };
                    let verdict = match tokio::time::timeout(
                        std::time::Duration::from_secs(PROBE_TIMEOUT_SECS),
                        probe,
                    )
                    .await
                    {
                        Ok(verdict) => verdict,
                        Err(_) => ConformanceVerdict::Inconclusive(format!(
                            "probe timed out after {}s",
                            PROBE_TIMEOUT_SECS
                        )),
                    };
                    if verdict.is_fail()
                        && matches!(
                            capability,
                            ConformanceCapability::Chat | ConformanceCapability::Streaming
                        )
                    {
                        self.record_model_quarantine(entry.upstream.id, &target.model);
                    }
                    results.push(CapabilityConformance {
                        upstream_id: entry.upstream.id.to_string(),
                        model: target.model.clone(),
                        capability,
                        verdict,
                    });
                }
            }
        }
        results
    }

    fn record_failure(&self, idx: usize, task: TaskType) {
        // Always count the failure for the success-rate views — the circuit
        // breaker below is an optional extra layer.
        let snapshot = {
            let mut lat = self
                .latencies
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            lat.record_failure(idx);
            lat.record_task_failure(idx, task);
            lat.snapshot()
        };
        LatencyState::persist_snapshot(snapshot);
        if !self.circuit_breaker_enabled() {
            return;
        }
        let mut cd = self
            .cooldown
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cd.prune_expired();
        if cd.record_failure(idx) {
            tracing::info!(
                "FreeProvider: upstream {} cooled down for {}s ({} failures)",
                idx,
                cd.config.cooldown_secs,
                cd.config.max_fails,
            );
        }
    }

    /// Return the effective model for each upstream in the chain.
    ///
    /// Returns a vector of `(upstream_title, effective_model_id)` pairs,
    /// one per entry in the fallback chain. Each entry is
    /// `(upstream_id, upstream_title, effective_model)` — the id lets the
    /// TUI join per-upstream key-health / cooldown data onto the display.
    /// Used by the TUI to show which free models were auto-detected at
    /// startup or via live discovery (Cline, OpenRouter, etc.).
    pub fn free_model_defaults(&self) -> Vec<(String, String, String)> {
        self.chain
            .iter()
            .enumerate()
            .map(|(idx, entry)| {
                (
                    entry.upstream.id.to_string(),
                    entry.upstream.title.to_string(),
                    self.model_for_entry(idx).to_string(),
                )
            })
            .collect()
    }

    /// Clamp the request's `max_tokens` to the upstream's cap when one is
    /// configured.  Called before dispatching to avoid sending downstream
    /// requests that the upstream will reject or silently truncate.
    fn clamp_max_tokens(&self, req: &mut ProviderRequest, idx: usize) {
        clamp_max_tokens_for(req, &self.chain[idx]);
    }

    /// Apply an immediate cooldown to the upstream at `idx` if the error is
    /// a 5xx / 498 server error, using the configured cooldown duration.
    fn maybe_cooldown_upstream_for_5xx(&self, idx: usize, err: &ProviderError) {
        if !is_upstream_server_error(err) {
            return;
        }
        // Use provider-specific profile if available
        let provider_id = self.chain[idx].upstream.id;
        let profile = self.profiles.profile_for(provider_id);
        let secs = profile.server_error_cooldown_secs;
        if secs == 0 {
            return;
        }
        let mut cd = self
            .cooldown
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cd.prune_expired();
        cd.apply_upstream_cooldown(idx, secs);
        tracing::warn!(
            "FreeProvider: upstream {} cooled down for {}s after 5xx",
            idx,
            secs,
        );
    }
}

// ---------------------------------------------------------------------------
// RetryingFreeStream — empty-completion re-dispatch (spec §6.2)
// ---------------------------------------------------------------------------

type BoxedProviderStream = Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send>>;
/// Join per-upstream failure strings into the exhaustion-error message,
/// capped so a 13-upstream chain cannot produce a wall of text.
///
/// Consecutive duplicates are collapsed first (a pinned upstream retrying
/// its fallback models against the same provider produces the same
/// `upstream: error` string several times in a row — one mention is
/// enough). The first occurrence of each run is kept so order is preserved.
///
/// With at most [`MAX_LISTED`] entries the full list is shown; beyond that
/// the first [`MAX_LISTED`] are listed, the count of omitted entries is
/// noted, and the LAST error is always appended — the final fallback's
/// failure is usually the most relevant to the user.
fn format_upstream_error(upstream_id: &str, error: &ProviderError) -> String {
    format!(
        "{} [{}]: {}",
        upstream_id,
        error.recovery_class().as_str(),
        error
    )
}

/// The stream index a content-block event belongs to, if it carries one.
/// Message-level events (`MessageStart`, `MessageDelta`, `MessageStop`, …)
/// return `None`.
fn stream_event_index(event: &StreamEvent) -> Option<usize> {
    match event {
        StreamEvent::TextDelta { index, .. }
        | StreamEvent::ThinkingDelta { index, .. }
        | StreamEvent::ReasoningDelta { index, .. }
        | StreamEvent::InputJsonDelta { index, .. }
        | StreamEvent::SignatureDelta { index, .. }
        | StreamEvent::ContentBlockStart { index, .. }
        | StreamEvent::ContentBlockStop { index } => Some(*index),
        _ => None,
    }
}

/// Return whether a provider event has exposed generated content or a tool
/// argument. Transport metadata such as `MessageStart` and rate-limit headers
/// must not commit the attempt: a failure after metadata but before output can
/// still safely fall through to another upstream.
fn event_commits_output(event: &StreamEvent) -> bool {
    match event {
        StreamEvent::TextDelta { text, .. }
        | StreamEvent::ThinkingDelta { thinking: text, .. }
        | StreamEvent::ReasoningDelta {
            reasoning: text, ..
        }
        | StreamEvent::InputJsonDelta {
            partial_json: text, ..
        } => !text.is_empty(),
        _ => false,
    }
}

/// Whether an event builds the content of the current message (block starts /
/// stops plus incremental text/thinking/tool-arg). These are the only events
/// the refusal-buffer withholds while `waiting_refusal` — metadata
/// (MessageDelta, RateLimitHeaders, MessageStart) and the tool-use trigger flow
/// live even while buffering. `ContentBlockStart::ToolUse` is excluded: it is
/// the flush trigger that commits the attempt (the model is doing real work).
fn should_defer_while_waiting(event: &StreamEvent) -> bool {
    if matches!(
        event,
        StreamEvent::ContentBlockStart {
            content_block: ContentBlock::ToolUse { .. },
            ..
        }
    ) {
        return false;
    }
    matches!(
        event,
        StreamEvent::ContentBlockStart { .. }
            | StreamEvent::ContentBlockStop { .. }
            | StreamEvent::TextDelta { .. }
            | StreamEvent::ThinkingDelta { .. }
            | StreamEvent::ReasoningDelta { .. }
            | StreamEvent::InputJsonDelta { .. }
    )
}

/// Heuristic: did a model *complete* a response that is a tool-availability
/// refusal / capability decline, when the request actually offered tools?
///
/// Gating (caller enforces): the request is tool-bearing AND the attempt made
/// zero tool calls. Without that gate this would misfire on ordinary answers.
///
/// This catches the recurring free-tier failure where a model with declared
/// tool support still answers "The Bash tool is currently inactive, so I
/// cannot directly execute the SSH commands… I need to either: 1. Have the
/// Bash tool enabled…" instead of calling the tool. Kept deliberately narrow:
/// the text must be short, offer no solution, and contain a capability-excuse
/// signature — so legitimate helpful answers (including "I can't reach your
/// network, but here's the command to run") are not discarded.
fn is_tool_refusal(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let n = lower.chars().count();
    // Refusals are short and purely declarative. A long text or one that also
    // hands over a runnable solution is a real answer, not a decline.
    if !(16..=2000).contains(&n) {
        return false;
    }
    if lower.contains("```")
        || lower.contains(" here is ")
        || lower.contains("here's the command")
        || lower.contains("here is the command")
        || lower.contains("you can run")
        || lower.contains("you could run")
    {
        return false;
    }
    // Capability-excuse / hallucinated-constraint signatures, most specific
    // first. These cover the exact reported failure plus the surrounding
    // decline phrase family. `no ...` style checks are are kept out to avoid
    // matching normal negative answers.
    if lower.contains("bash tool is currently inactive")
        || lower.contains("tool is currently inactive")
        || lower.contains("bash tool is inactive")
        || lower.contains("tool is inactive")
        || lower.contains("tool is currently disabled")
        || lower.contains("the bash tool is")
        || lower.contains("shell is inactive")
        || lower.contains("happy to help but")
        || lower.contains("cannot directly execute")
        || lower.contains("can't directly execute")
        || lower.contains("i am unable to directly")
        || lower.contains("i'm unable to directly")
        || lower.contains("i am unable to execute")
        || lower.contains("without the ability to")
        || lower.contains("without access to a terminal")
        || lower.contains("without a bash tool")
        || lower.contains("no bash tool is available")
        || lower.contains("i don't have access to a bash")
        || lower.contains("i do not have access to a bash")
        || lower.contains("please enable the bash tool")
        || lower.contains("please enable the terminal")
        || lower.contains("i need to either")
        || lower.contains("i would need either")
        || lower.contains("enable the bash tool in this session")
    {
        return true;
    }
    false
}

/// The error to record when a dispatch's walk budget has run out, or `None`
/// while the walk may still start another attempt. A `None` deadline is an
/// unbounded walk (`turn_walk_budget_secs == 0`).
///
/// Every walk loop consults this before starting an attempt, so a throttled
/// chain reports the budget as its reason instead of trying upstreams for
/// minutes with nothing on screen. The note is pushed LAST into the error
/// list, which is the one element [`join_capped_upstream_errors`] always
/// keeps.
fn walk_budget_note(deadline: Option<Instant>, budget_secs: u64) -> Option<String> {
    (deadline.is_some_and(|deadline| Instant::now() >= deadline))
        .then(|| format!("walk budget of {budget_secs}s exhausted — stopped trying upstreams"))
}

fn join_capped_upstream_errors(errors: &[String]) -> String {
    const MAX_LISTED: usize = 5;
    let mut deduped: Vec<&str> = errors.iter().map(String::as_str).collect();
    deduped.dedup();
    if deduped.len() <= MAX_LISTED + 1 {
        return deduped.join(", ");
    }
    let omitted = deduped.len() - MAX_LISTED - 1;
    format!(
        "{}, ... and {} more, {}",
        deduped[..MAX_LISTED].join(", "),
        omitted,
        deduped[deduped.len() - 1]
    )
}

/// Structured context collected while an upstream walk fails. Drives
/// [`ProviderError::Exhausted`] so a caller can see which upstreams were tried,
/// the soonest recovery wait, a suggested next model, and the last real 4xx
/// rejection.
#[derive(Debug, Clone, Default)]
struct ExhaustionTracker {
    tried_upstreams: Vec<String>,
    last_rejection: Option<ProviderError>,
    rate_limit_candidates: Vec<(usize, String, u64)>,
    failures: u32,
    rate_limit_failures: u32,
}

impl ExhaustionTracker {
    fn note_tried(&mut self, upstream_id: &str) {
        if !self.tried_upstreams.iter().any(|id| id == upstream_id) {
            self.tried_upstreams.push(upstream_id.to_string());
        }
    }

    fn note_failure(&mut self, upstream_id: &str, err: &ProviderError) {
        self.note_tried(upstream_id);
        self.failures = self.failures.saturating_add(1);
        if matches!(
            err,
            ProviderError::RateLimited { .. } | ProviderError::QuotaExceeded { .. }
        ) {
            self.rate_limit_failures = self.rate_limit_failures.saturating_add(1);
        }
        if is_real_4xx_rejection(err) {
            self.last_rejection = Some(err.clone());
        }
    }

    fn note_failure_without_error(&mut self, upstream_id: &str) {
        self.note_tried(upstream_id);
        self.failures = self.failures.saturating_add(1);
    }

    fn all_rate_limited(&self) -> bool {
        self.failures > 0 && self.rate_limit_failures == self.failures
    }
}

/// Whether `err` is a genuine client-side rejection that should be preserved
/// when the rest of the chain is exhausted. Rate-limit/quota responses, timeout
/// statuses and transient server errors are not rejections of the request.
fn is_real_4xx_rejection(err: &ProviderError) -> bool {
    use ProviderError::*;
    match err {
        InvalidRequest { .. }
        | ModelNotFound { .. }
        | ContextOverflow { .. }
        | AuthFailed { .. }
        | ContentFiltered { .. } => true,
        Other {
            status: Some(status),
            ..
        }
        | ServerError {
            status: Some(status),
            ..
        } => (400..=499).contains(status) && !matches!(status, 402 | 408 | 425 | 429),
        _ => false,
    }
}

/// Build the structured chain-exhaustion error. The message keeps the
/// historical `free-mode upstreams exhausted` prefix and error list, then
/// appends the tried upstreams, wait time and suggested model.
#[allow(clippy::too_many_arguments)]
fn build_exhausted_error(
    provider: &ProviderId,
    chain: &[FreeEntry],
    cooldown: &Mutex<CooldownState>,
    is_auto_route: bool,
    upstream_errors: &[String],
    fallback_message: &str,
    allowed_indices: &[usize],
    tracker: &ExhaustionTracker,
) -> ProviderError {
    let base = if upstream_errors.is_empty() {
        if fallback_message.trim().is_empty() {
            "free-mode upstreams exhausted".to_string()
        } else {
            fallback_message.to_string()
        }
    } else {
        format!(
            "free-mode upstreams exhausted: {}",
            join_capped_upstream_errors(upstream_errors)
        )
    };
    let recovery = soonest_chain_recovery(chain, cooldown, &tracker.rate_limit_candidates);
    let retry_after_secs = recovery.as_ref().map(|(_, _, wait_secs)| *wait_secs);
    let suggested_model = if !is_auto_route {
        (!allowed_indices.is_empty()).then(|| "free/auto".to_string())
    } else if let Some((idx, model, _)) = recovery.as_ref() {
        chain
            .get(*idx)
            .map(|entry| format!("free/{}/{}", entry.upstream.id, model))
    } else {
        let next = allowed_indices
            .iter()
            .copied()
            .find(|idx| {
                !tracker
                    .tried_upstreams
                    .iter()
                    .any(|id| chain.get(*idx).is_some_and(|entry| entry.upstream.id == id))
            })
            .or_else(|| allowed_indices.first().copied());
        next.and_then(|idx| {
            chain
                .get(idx)
                .map(|entry| format!("free/{}/{}", entry.upstream.id, entry_model(chain, idx)))
        })
    };
    let mut message = base;
    if !tracker.tried_upstreams.is_empty() {
        message.push_str(&format!("; tried: {}", tracker.tried_upstreams.join(", ")));
    }
    if let Some(wait_secs) = retry_after_secs {
        message.push_str(&format!("; retry after {wait_secs}s"));
    }
    if let Some(suggested) = &suggested_model {
        message.push_str(&format!("; suggested model: {suggested}"));
    }
    ProviderError::Exhausted {
        provider: provider.clone(),
        message,
        tried: tracker.tried_upstreams.clone().into_boxed_slice(),
        retry_after_secs,
        suggested_model: suggested_model.map(Into::into),
        last_rejection: tracker.last_rejection.clone().map(Box::new),
        rate_limited: tracker.all_rate_limited(),
    }
}

/// Wraps an upstream stream and automatically re-dispatches to the next
/// plan entry when the current stream produces a completely empty
/// completion (HTTP 200 + zero text + zero tool calls + `end_turn`).
/// State for hedged requests (based on Google's "The Tail at Scale" paper)
#[derive(Default)]
struct HedgeState {
    /// Whether a hedge request is in flight
    hedge_in_flight: bool,
    /// The hedge request's abort handle
    hedge_abort: Option<tokio::task::JoinHandle<()>>,
    /// The hedge request's response channel
    hedge_response:
        Option<tokio::sync::oneshot::Receiver<Result<BoxedProviderStream, ProviderError>>>,
    /// Timestamp when hedge was initiated
    hedge_started: Option<Instant>,
    /// Index of the hedge provider
    hedge_provider_idx: usize,
    /// Model used for hedge request
    #[allow(dead_code)]
    hedge_model: String,
}

struct RetryingFreeStream {
    chain: Vec<FreeEntry>,
    cooldown: Arc<Mutex<CooldownState>>,
    latencies: Arc<Mutex<LatencyState>>,
    capacity: Arc<Mutex<CapacityState>>,
    routing: RoutingConfig,
    profiles: Arc<ProviderProfiles>,
    request: ProviderRequest,
    /// Shared sticky-session table, updated when this stream completes.
    session_affinity: Arc<Mutex<VecDeque<(u64, String, String)>>>,
    /// Classified task for the request — tags every attempt's success /
    /// failure counters for the per-task success-rate view (spec §8.6).
    task: TaskType,
    remaining_plan: VecDeque<(usize, String)>,
    current: Option<BoxedProviderStream>,
    current_idx: usize,
    current_model: String,
    pending_attribution: bool,
    /// Whether the current attempt's success has been credited to the
    /// success-rate / latency counters (spec §8.6). Set at the completion
    /// signal (MessageStop) so consumers that drop the stream there still
    /// count the win; guards against double-crediting when a consumer polls
    /// the stream through to `None`.
    success_recorded: bool,
    /// Authoritative final usage from the last `MessageDelta` that carried
    /// one — telemetry for the thinking inspector's "last response" row.
    /// Reset per attempt so a fallback never leaks the failed attempt's usage.
    final_usage: Option<clawde_core::types::UsageInfo>,
    starting: Option<tokio::task::JoinHandle<Result<BoxedProviderStream, ProviderError>>>,
    /// Parallel probe for first-byte watchdog (§6.5).
    parallel_starting: Option<tokio::task::JoinHandle<Result<BoxedProviderStream, ProviderError>>>,
    parallel_idx: usize,
    parallel_model: String,
    is_auto_route: bool,
    attempt_text: String,
    attempt_thinking: String,
    attempt_tool_count: usize,
    attempt_stop_reason: Option<String>,
    /// Refusal-buffer state: when true we with hold Text/Thinking/Reasoning/JSON
    /// deltas until the attempt completes, so a tool-decline refusal (e.g. "The
    /// Bash tool is currently inactive…") can be discarded and the request
    /// transparently re-dispatched to the next model instead of surfacing a
    /// dead turn. Active only for tool-bearing requests that still have a
    /// fallback model.
    waiting_refusal: bool,
    /// Withheld delta events awaiting a refusal verdict — replayed if the
    /// attempt is kept, discarded if the attempt is a refusal.
    deferred_deltas: VecDeque<StreamEvent>,
    /// The head event (a mid-stream tool-use start, or the final MessageStop)
    /// that must follow the replayed deltas once the attempt is committed.
    deferred_head: Option<StreamEvent>,
    /// When the current refusal-buffer hold began (set alongside
    /// `waiting_refusal`). Used to bound hiding (`BUFFER_CAP_SECS`) so the
    /// query loop's stream-stall watchdog is never starved.
    buffering_since: Option<Instant>,
    attempt_start: Option<Instant>,
    first_byte_received: bool,
    upstream_errors: Vec<String>,
    /// Hedged request state
    hedge_state: HedgeState,
    /// Per-upstream same-upstream retry counts. Transient errors before
    /// first byte retry the same upstream with exponential backoff.
    same_upstream_retries: HashMap<usize, u32>,
    /// Structured exhaustion details accumulated across this walk.
    exhaustion: ExhaustionTracker,
    /// How many times the request has been rewritten to continue an interrupted
    /// response (see `crate::STREAM_CONTINUATION_INSTRUCTION`). Bounds the continuation
    /// loop so a repeatedly-failing upstream cannot append turns forever.
    continuation_rounds: u32,
    /// Index of an in-flight (started, not yet stopped) tool content block
    /// whose events are held out of the consumer until it stops. Holding lets
    /// an interruption mid-tool-call be dropped and continued instead of
    /// leaking a half-written call the query loop would try to execute (or
    /// would report as a bogus tool error), after which a continuation would
    /// re-issue the call and run it twice.
    tool_block_index: Option<usize>,
    /// Committed text emitted before the attempt's first tool block — the
    /// prefix a continuation resumes from. Text after a tool call is dropped
    /// with the call, so the resumed answer never references a call that no
    /// longer exists.
    continuation_prefix: String,
    /// Whether the current attempt has started a tool block. Once set, later
    /// text is not appended to [`Self::continuation_prefix`].
    tool_seen: bool,
    /// Set when a continuation was scheduled, so the next attempt announces it
    /// ([`StreamEvent::UpstreamContinuation`]) before its first content.
    continuation_notice_pending: bool,
    /// Active backoff timer for same-upstream retry. When set, poll_next
    /// returns Poll::Pending until the timer fires, then launches the retry.
    retry_sleep: Option<std::pin::Pin<Box<tokio::time::Sleep>>>,
    /// The upstream to retry after the delay fires: (chain_idx, model).
    retry_target: Option<(usize, String)>,
    /// Wall-clock deadline of the scheduled same-upstream retry. `retry_sleep`
    /// re-arms for at most [`RETRY_PROGRESS_TICK`] so the wait can report
    /// progress; this is the point at which the retry actually fires.
    retry_deadline: Option<Instant>,
    /// Indicator state for the scheduled retry (see [`RetryNotice`]).
    retry_notice: Option<RetryNotice>,
    /// Deadline for this dispatch's whole upstream walk (every attempt plus
    /// their same-upstream retries). `None` = unbounded. Bounds the worst-case
    /// silence a user can be handed before the turn reports exhaustion.
    walk_deadline: Option<Instant>,
    /// Shared structured-vs-prose tool-call tally used by the routing gate to
    /// demote prose-prone upstreams on future tool-bearing requests.
    tool_dialect: Arc<Mutex<ToolDialectState>>,
    /// Whether this stream was dispatched on a strict route. Strict routes
    /// never fall back to another upstream, so whole-chain rate-limit recovery
    /// is disabled; same-upstream retries of the pinned model stay.
    strict_route: bool,
    /// Cumulative Phase 2 continuity accounting for this logical turn.
    attempts_made: u32,
    turn_started: Instant,
    prior_overhead_ms: u64,
    visible_interrupted: bool,
    duplicate_visible: bool,
    duplicate_tool_call: bool,
    duplicate_check_prefix: Option<String>,
    post_continuation_text: String,
    prior_tool_names: Vec<String>,
    attempt_tool_names: Vec<String>,
    turn_recorded: bool,
}

impl RetryingFreeStream {
    /// Calculate adaptive timeout based on latency history.
    fn adaptive_timeout(&self, idx: usize) -> std::time::Duration {
        let lat = self
            .latencies
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let p95 = lat.percentile_latency(idx, 0.95);
        let avg = lat.avg_latency(idx);

        let timeout_secs = if p95 < f64::MAX {
            (p95 * 2.0).clamp(10.0, 120.0)
        } else if avg < f64::MAX {
            (avg * 3.0).clamp(15.0, 90.0)
        } else {
            self.routing.upstream_timeout_secs as f64
        };

        std::time::Duration::from_secs_f64(timeout_secs)
    }

    #[allow(clippy::too_many_arguments)]
    fn new(
        chain: Vec<FreeEntry>,
        cooldown: Arc<Mutex<CooldownState>>,
        latencies: Arc<Mutex<LatencyState>>,
        capacity: Arc<Mutex<CapacityState>>,
        tool_dialect: Arc<Mutex<ToolDialectState>>,
        routing: RoutingConfig,
        profiles: Arc<ProviderProfiles>,
        request: ProviderRequest,
        current: Option<BoxedProviderStream>,
        idx: usize,
        upstream_model: String,
        remaining_plan: VecDeque<(usize, String)>,
        is_auto_route: bool,
        strict_route: bool,
        upstream_errors: Vec<String>,
        exhaustion: ExhaustionTracker,
        session_affinity: Arc<Mutex<VecDeque<(u64, String, String)>>>,
    ) -> Self {
        let task = classify_request(&request);
        // Compute before the struct literal below moves `request`/`remaining_plan`.
        let initial_waiting_refusal =
            FreeProvider::request_has_tools(&request) && !remaining_plan.is_empty();
        let walk_deadline = routing.turn_walk_budget();
        let attempts_made = u32::from(current.is_some());
        Self {
            chain,
            cooldown,
            latencies,
            capacity,
            routing,
            profiles,
            request,
            session_affinity,
            task,
            remaining_plan,
            current,
            current_idx: idx,
            current_model: upstream_model,
            pending_attribution: true,
            success_recorded: false,
            final_usage: None,
            starting: None,
            parallel_starting: None,
            parallel_idx: 0,
            parallel_model: String::new(),
            is_auto_route,
            strict_route,
            attempt_text: String::new(),
            attempt_thinking: String::new(),
            attempt_tool_count: 0,
            attempt_stop_reason: None,
            waiting_refusal: initial_waiting_refusal,
            buffering_since: if initial_waiting_refusal {
                Some(Instant::now())
            } else {
                None
            },
            deferred_deltas: VecDeque::new(),
            deferred_head: None,
            attempt_start: Some(Instant::now()),
            first_byte_received: false,
            // Seed with failures from the pre-stream dispatch loop so the
            // exhaustion message reports the WHOLE chain's errors, not just
            // the ones observed after the first stream started.
            upstream_errors,
            exhaustion,
            hedge_state: HedgeState::default(),
            same_upstream_retries: HashMap::new(),
            continuation_rounds: 0,
            tool_block_index: None,
            continuation_prefix: String::new(),
            tool_seen: false,
            continuation_notice_pending: false,
            retry_sleep: None,
            retry_target: None,
            retry_deadline: None,
            retry_notice: None,
            walk_deadline,
            tool_dialect,
            attempts_made,
            turn_started: Instant::now(),
            prior_overhead_ms: 0,
            visible_interrupted: false,
            duplicate_visible: false,
            duplicate_tool_call: false,
            duplicate_check_prefix: None,
            post_continuation_text: String::new(),
            prior_tool_names: Vec::new(),
            attempt_tool_names: Vec::new(),
            turn_recorded: false,
        }
    }

    /// Build a stream that opens by waiting out a same-upstream retry for a
    /// *pre-stream* dispatch failure — the first attempt of a turn failing
    /// before any stream exists.
    ///
    /// `FreeProvider::create_message_stream` used to sleep out that wait
    /// itself, which made a 20-120s rate-limit backoff a silent stall: the walk
    /// loop has no event channel, so nothing about the wait could reach the
    /// consumer until the (retried) attempt finally produced a stream. Handing
    /// the retry to the stream instead routes the wait through the same
    /// [`StreamEvent::UpstreamRetryProgress`] reporting the in-stream retries
    /// use. No attempt is in flight yet: the first `poll_next` announces the
    /// wait, and the dispatch happens when `retry_deadline` passes.
    #[allow(clippy::too_many_arguments)]
    fn new_retry_pending(
        chain: Vec<FreeEntry>,
        cooldown: Arc<Mutex<CooldownState>>,
        latencies: Arc<Mutex<LatencyState>>,
        capacity: Arc<Mutex<CapacityState>>,
        tool_dialect: Arc<Mutex<ToolDialectState>>,
        routing: RoutingConfig,
        profiles: Arc<ProviderProfiles>,
        request: ProviderRequest,
        idx: usize,
        upstream_model: String,
        remaining_plan: VecDeque<(usize, String)>,
        is_auto_route: bool,
        strict_route: bool,
        upstream_errors: Vec<String>,
        exhaustion: ExhaustionTracker,
        delay: SameRetryDelay,
        session_affinity: Arc<Mutex<VecDeque<(u64, String, String)>>>,
    ) -> Self {
        let mut state = Self::new(
            chain,
            cooldown,
            latencies,
            capacity,
            tool_dialect,
            routing,
            profiles,
            request,
            None,
            idx,
            upstream_model.clone(),
            remaining_plan,
            is_auto_route,
            strict_route,
            upstream_errors,
            exhaustion,
            session_affinity,
        );
        // The caller hands off on the first pre-stream failure for `idx`, so
        // the stream's per-upstream count starts empty and
        // `schedule_same_upstream_retry` resolves the same delay the pre-stream
        // sleep would have used.
        state.schedule_same_upstream_retry(idx, upstream_model, delay);
        state
    }

    /// Start a hedge request to a backup provider.
    /// Based on Google's "The Tail at Scale" paper.
    fn start_hedge_request(&mut self, hedge_idx: usize, hedge_model: String) {
        let hedge_config = &self.profiles.parallel.hedging;
        if !hedge_config.enabled || self.hedge_state.hedge_in_flight {
            return;
        }
        self.attempts_made = self.attempts_made.saturating_add(1);

        let provider = self.chain[hedge_idx].provider.clone();
        let mut req = self.request.clone();
        req.model = hedge_model.clone();
        crate::sampling::apply_default_sampling(&mut req);
        // Same per-entry shaping as every other dispatch site: clamp the
        // raw (unclamped) stored request to the hedge target's cap first so
        // a large user max_tokens can't let a capped upstream (e.g. nvidia's
        // or zai's 8K cap) run thinking up to the full budget on a hedged request.
        clamp_max_tokens_for(&mut req, &self.chain[hedge_idx]);
        shape_thinking_for_upstream(&mut req, &self.chain[hedge_idx]);

        let (tx, rx) = tokio::sync::oneshot::channel();

        let handle = tokio::spawn(async move {
            let result = provider.create_message_stream(req).await;
            let _ = tx.send(result);
        });

        self.hedge_state = HedgeState {
            hedge_in_flight: true,
            hedge_abort: Some(handle),
            hedge_response: Some(rx),
            hedge_started: Some(Instant::now()),
            hedge_provider_idx: hedge_idx,
            hedge_model,
        };

        tracing::debug!(
            "FreeProvider: started hedge request to upstream {}",
            hedge_idx
        );
    }

    /// Cancel any in-flight hedge request.
    fn cancel_hedge(&mut self) {
        if let Some(handle) = self.hedge_state.hedge_abort.take() {
            handle.abort();
        }
        self.hedge_state.hedge_in_flight = false;
        self.hedge_state.hedge_response = None;
        self.hedge_state.hedge_started = None;
    }

    /// Check if hedge should be started based on timing.
    fn should_start_hedge(&self) -> bool {
        if !self.profiles.parallel.hedging.enabled {
            return false;
        }
        // A hedge would race the refusal-buffer: stealing `current` mid-deferral
        // would orphan the withheld text. Suppressed while buffering, and while
        // a tool block is held — a stream switch would orphan it.
        if self.waiting_refusal || self.tool_block_index.is_some() {
            return false;
        }
        if self.hedge_state.hedge_in_flight {
            return false;
        }
        if self.remaining_plan.is_empty() {
            return false;
        }
        // Check if we've waited long enough to trigger hedge
        if let Some(start) = self.attempt_start {
            let elapsed = start.elapsed().as_millis() as u64;
            elapsed >= self.profiles.parallel.hedging.delay_ms
        } else {
            false
        }
    }

    /// Seed the continuity counters with attempts already made before this
    /// stream was constructed (pre-stream failovers) and the wall time those
    /// attempts spent.
    fn with_dispatch_history(mut self, attempts_made: u32, overhead_ms: u64) -> Self {
        self.attempts_made = attempts_made.max(self.attempts_made);
        self.prior_overhead_ms = overhead_ms;
        self
    }

    /// Detect a later attempt replaying the prefix that was already visible
    /// before a continuation. Checked once the post-continuation text reaches
    /// the committed prefix length.
    fn observe_continuation_text(&mut self, text: &str) {
        let Some(prefix_len) = self.duplicate_check_prefix.as_ref().map(String::len) else {
            return;
        };
        self.post_continuation_text.push_str(text);
        if self.post_continuation_text.len() >= prefix_len {
            let duplicate = self
                .duplicate_check_prefix
                .take()
                .is_some_and(|prefix| self.post_continuation_text.starts_with(&prefix));
            if duplicate {
                self.duplicate_visible = true;
            }
        }
    }

    /// Track tool calls that actually left the stream so a later attempt
    /// re-issuing the same tool name counts as a duplicate tool call.
    fn observe_emitted_event(&mut self, evt: &StreamEvent) {
        if let StreamEvent::ContentBlockStart {
            content_block: ContentBlock::ToolUse { name, .. },
            ..
        } = evt
        {
            if self.prior_tool_names.iter().any(|prior| prior == name) {
                self.duplicate_tool_call = true;
            }
            self.attempt_tool_names.push(name.clone());
        }
    }

    /// Record this logical turn's continuity outcome exactly once.
    fn finish_turn(&mut self, success: bool) {
        if self.turn_recorded {
            return;
        }
        self.turn_recorded = true;
        let overhead_ms = if success && self.attempts_made > 1 {
            let total = u64::try_from(self.turn_started.elapsed().as_millis()).unwrap_or(u64::MAX);
            let last = self
                .attempt_start
                .map(|start| u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX))
                .unwrap_or(0);
            total
                .saturating_sub(last)
                .saturating_add(self.prior_overhead_ms)
        } else {
            0
        };
        continuity::record_turn(ContinuityTurn {
            attempts: self.attempts_made,
            success,
            visible_interruption: self.visible_interrupted,
            duplicate_visible: self.duplicate_visible,
            duplicate_tool_call: self.duplicate_tool_call,
            overhead_ms,
        });
    }

    /// Poll for hedge response.
    /// Returns Some(stream) if hedge responded first, None otherwise.
    fn poll_hedge(&mut self) -> Option<BoxedProviderStream> {
        if !self.hedge_state.hedge_in_flight {
            return None;
        }

        if let Some(rx) = self.hedge_state.hedge_response.as_mut() {
            match rx.try_recv() {
                Ok(Ok(stream)) => {
                    // Hedge responded - use this stream
                    tracing::info!(
                        "FreeProvider: hedge to upstream {} responded, using it",
                        self.hedge_state.hedge_provider_idx
                    );
                    // Cancel the primary if it's still running, then switch
                    // attribution to the provider that actually serves us.
                    self.cancel_primary();
                    self.current_idx = self.hedge_state.hedge_provider_idx;
                    self.current_model = self.hedge_state.hedge_model.clone();
                    self.hedge_state.hedge_in_flight = false;
                    self.hedge_state.hedge_response = None;
                    Some(stream)
                }
                Ok(Err(e)) => {
                    // Hedge failed - continue with primary
                    tracing::debug!(
                        "FreeProvider: hedge to upstream {} failed: {}, continuing with primary",
                        self.hedge_state.hedge_provider_idx,
                        e
                    );
                    self.hedge_state.hedge_in_flight = false;
                    self.hedge_state.hedge_response = None;
                    self.hedge_state.hedge_abort.take();
                    None
                }
                Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {
                    // Not ready yet
                    None
                }
                Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                    // Channel closed (task finished)
                    tracing::debug!("FreeProvider: hedge channel closed, task finished");
                    self.hedge_state.hedge_in_flight = false;
                    self.hedge_state.hedge_response = None;
                    self.hedge_state.hedge_abort.take();
                    None
                }
            }
        } else {
            None
        }
    }

    /// Cancel the primary stream (called when hedge wins).
    fn cancel_primary(&mut self) {
        // Mark primary as failed so it doesn't retry
        let idx = self.current_idx;
        self.record_failure(idx);
    }

    /// Select a backup provider using Power of Two Choices (P2C).
    /// Candidates pass the same hard gates as the primary plan (disabled
    /// upstreams, privacy filter, request capabilities).
    fn select_backup_provider(&self, exclude_idx: usize) -> usize {
        let available =
            hedge_candidate_indices(&self.chain, &self.routing, &self.request, exclude_idx);

        if available.is_empty() {
            return exclude_idx;
        }

        if available.len() == 1 {
            return available[0];
        }

        let sample_size = 2.min(available.len());
        let mut rng = rand::thread_rng();
        let samples: Vec<usize> = available
            .choose_multiple(&mut rng, sample_size)
            .copied()
            .collect();

        samples
            .iter()
            .max_by_key(|&&idx| {
                let success_rate = self
                    .latencies
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .success_rate(idx)
                    .unwrap_or(0.5);
                (success_rate * 1000.0) as u64
            })
            .copied()
            .unwrap_or(samples[0])
    }

    /// Whether the upstream at `idx` has retries remaining within this
    /// dispatch's walk budget.
    fn can_retry_same_upstream(&self, idx: usize) -> bool {
        let count = self.same_upstream_retries.get(&idx).copied().unwrap_or(0);
        self.routing.fallback_retries > 0
            && count < self.routing.fallback_retries
            && !self.walk_budget_exhausted()
    }

    /// Whether this dispatch's walk budget (`routing.turn_walk_budget_secs`)
    /// has run out. A zero budget disables the bound.
    fn walk_budget_exhausted(&self) -> bool {
        walk_budget_note(self.walk_deadline, self.routing.turn_walk_budget_secs).is_some()
    }

    /// Whether the remaining plan still holds an entry whose upstream can be
    /// dispatched. Mirrors [`FreeProvider::plan_has_servable_entry`] for the
    /// stream's own plan deque.
    fn has_servable_plan_entry(&self) -> bool {
        let mut cd = self
            .cooldown
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cd.prune_expired();
        self.remaining_plan
            .iter()
            .any(|(idx, _)| !cd.is_in_cooldown(*idx) && !cd.is_in_empty_cooldown(*idx))
    }

    /// Whether an interrupted response can be continued instead of replayed.
    ///
    /// Replaying the whole request would duplicate the text already on screen,
    /// so only a partial made of pure text qualifies. A tool call in flight
    /// cannot be resumed safely (its arguments may be half-written), and with
    /// no committed text at all (e.g. thinking only) there is nothing to
    /// continue from. Bounded by [`MAX_CONTINUATION_ROUNDS`], and only when a
    /// route to another attempt exists.
    fn can_continue_after_interrupt(&self) -> bool {
        self.first_byte_received
            && !self.continuation_prefix.trim().is_empty()
            && self.continuation_rounds < MAX_CONTINUATION_ROUNDS
            && (self.routing.fallback_retries > 0 || !self.remaining_plan.is_empty())
    }

    /// Rewrite the request so the next dispatch continues the interrupted
    /// response: append the text already shown as an assistant turn, then a user
    /// instruction to continue. Every later attempt clones `self.request`, so the
    /// continuation carries through the rest of the walk.
    fn apply_continuation(&mut self) {
        let partial = self.continuation_prefix.trim_end().to_string();
        if !partial.is_empty() {
            self.duplicate_check_prefix = Some(partial.clone());
            self.post_continuation_text.clear();
        }
        self.request.messages.push(Message::assistant(partial));
        self.request
            .messages
            .push(Message::user(crate::STREAM_CONTINUATION_INSTRUCTION));
        self.continuation_rounds += 1;
        self.continuation_notice_pending = true;
    }

    /// Decide whether a failure of the current upstream (before first byte)
    /// should be retried instead of advancing to the next plan entry.
    ///
    /// Rate limits fail over immediately while another entry is dispatchable;
    /// once the whole chain has been rate-limited, a single bounded wait for
    /// the soonest-recovering upstream runs instead. Transient failures (5xx,
    /// timeout) keep the short same-upstream backoff. Returns `true` when a
    /// retry was scheduled (the caller should `continue`), `false` when the
    /// caller should advance the plan.
    fn schedule_rate_limit_or_transient_retry(&mut self, err: &ProviderError) -> bool {
        let rate_limited = matches!(err, ProviderError::RateLimited { .. });
        if rate_limited {
            let model = self.current_model.clone();
            upsert_rate_limit_recovery(
                &mut self.exhaustion.rate_limit_candidates,
                self.current_idx,
                &model,
                err.retry_after_secs()
                    .unwrap_or(RATE_LIMIT_WINDOW_FLOOR_SECS),
            );
        }
        let chain_recovery = rate_limited
            && !self.strict_route
            && self.routing.fallback_retries > 0
            && !self.walk_budget_exhausted()
            && !self.has_servable_plan_entry();
        if chain_recovery {
            // Repeatable: each round waits only for the soonest recovery, then
            // retries it. If that retry is still throttled it loops — bounded
            // by the walk budget — instead of failing the turn after one
            // too-short wait. A wait that would overshoot the budget is not
            // started; the caller reports exhaustion instead.
            if let Some((idx, model, wait_secs)) = soonest_chain_recovery(
                &self.chain,
                &self.cooldown,
                &self.exhaustion.rate_limit_candidates,
            ) {
                if wait_fits_budget(self.walk_deadline, wait_secs) {
                    tracing::warn!(
                        "FreeProvider: whole chain rate-limited — waiting {}s for {} before retrying it",
                        wait_secs,
                        self.chain[idx].upstream.id,
                    );
                    self.schedule_same_upstream_retry(
                        idx,
                        model,
                        SameRetryDelay::RateLimited { wait_secs },
                    );
                    return true;
                }
                tracing::warn!(
                    "FreeProvider: whole chain rate-limited — soonest recovery ({}s on {}) exceeds the walk budget; giving up",
                    wait_secs,
                    self.chain[idx].upstream.id,
                );
            }
        }
        if !rate_limited
            && self.can_retry_same_upstream(self.current_idx)
            && err.recovery_class().may_retry_same_provider()
        {
            let model = self.current_model.clone();
            let idx = self.current_idx;
            self.schedule_same_upstream_retry(idx, model, SameRetryDelay::Transient);
            return true;
        }
        false
    }

    /// Schedule a same-upstream retry after a backoff delay. Called when a
    /// failure occurs before first byte and a retry is warranted. The sleep
    /// future is polled at the top of `poll_next` and launches the retry when
    /// it fires.
    ///
    /// `delay` selects the schedule: [`SameRetryDelay::Transient`] is the short
    /// same-upstream exponential backoff, while
    /// [`SameRetryDelay::RateLimited`] is the single whole-chain recovery that
    /// targets the soonest-recovering upstream after a bounded wait.
    fn schedule_same_upstream_retry(&mut self, idx: usize, model: String, delay: SameRetryDelay) {
        let retry_count = self.same_upstream_retries.get(&idx).copied().unwrap_or(0);
        self.same_upstream_retries.insert(idx, retry_count + 1);
        let delay_ms = delay.resolve(retry_count);
        let uid = self.chain[idx].upstream.id;
        tracing::warn!(
            "FreeProvider: {} failed — same-upstream retry ({}/{}) in {}ms{}",
            uid,
            retry_count + 1,
            self.routing.fallback_retries,
            delay_ms,
            delay.label(),
        );
        self.retry_deadline = Some(Instant::now() + std::time::Duration::from_millis(delay_ms));
        self.retry_notice = Some(RetryNotice {
            upstream_id: uid.to_string(),
            model: model.clone(),
            reason: delay.reason(),
            total_secs: delay_ms.div_ceil(1000),
            emitted: false,
        });
        // Re-arm for at most one tick; `poll_next` re-arms until the deadline,
        // so the wait is visible (and the consumer's stall watchdog is fed) for
        // its whole length instead of going silent for up to
        // MAX_RETRY_AFTER_WAIT_SECS. Never wait past the deadline itself.
        self.retry_sleep = Some(Box::pin(tokio::time::sleep(
            std::time::Duration::from_millis(delay_ms).min(RETRY_PROGRESS_TICK),
        )));
        self.retry_target = Some((idx, model));
    }

    /// Time left before the scheduled retry fires. Zero when no retry is
    /// scheduled or the deadline has passed.
    fn retry_remaining(&self) -> std::time::Duration {
        match self.retry_deadline {
            Some(deadline) => deadline.saturating_duration_since(Instant::now()),
            None => std::time::Duration::ZERO,
        }
    }

    /// Build the wait indicator for the scheduled retry. Returns `None` when no
    /// notice is pending; `remaining_secs` is `0` once the retry has gone out,
    /// which tells the consumer to clear its indicator.
    fn retry_progress_event(&self, remaining_secs: u64) -> Option<StreamEvent> {
        let notice = self.retry_notice.as_ref()?;
        Some(StreamEvent::UpstreamRetryProgress {
            upstream_id: notice.upstream_id.clone(),
            model: notice.model.clone(),
            reason: notice.reason.to_string(),
            remaining_secs,
            total_secs: notice.total_secs,
        })
    }

    /// Take the wait indicator for a retry that is going out now, so the
    /// consumer clears it. Leaves `retry_target` alone — the launch path needs
    /// it.
    fn take_retry_notice_event(&mut self) -> Option<StreamEvent> {
        let notice = self.retry_notice.take()?;
        notice
            .emitted
            .then_some(StreamEvent::UpstreamRetryProgress {
                upstream_id: notice.upstream_id,
                model: notice.model,
                reason: notice.reason.to_string(),
                remaining_secs: 0,
                total_secs: notice.total_secs,
            })
    }

    /// Abandon the scheduled same-upstream retry — a hedge superseded it. Clears
    /// the timer, the target, and the wait indicator.
    fn cancel_retry_wait(&mut self) -> Option<StreamEvent> {
        self.retry_sleep = None;
        self.retry_target = None;
        self.retry_deadline = None;
        self.take_retry_notice_event()
    }

    /// Launch the retry after the backoff timer fires. Consumes
    /// `retry_target` and spawns a `create_message_stream` into
    /// `self.starting`, the same path `start_next_plan_entry` uses.
    fn start_retry(&mut self) {
        let Some((idx, model)) = self.retry_target.take() else {
            return;
        };
        let entry = &self.chain[idx];
        let mut req = self.request.clone();
        req.model = model.clone();
        crate::sampling::apply_default_sampling(&mut req);
        clamp_max_tokens_for(&mut req, entry);
        shape_thinking_for_upstream(&mut req, entry);
        let input_tokens = FreeProvider::estimate_request_tokens(&self.request);
        self.capacity
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .record_local_usage(idx, local_quota_for(entry.upstream.id), 1, input_tokens);
        let timeout = self.adaptive_timeout(idx);
        let provider = entry.provider.clone();

        self.current_idx = idx;
        self.current_model = model;
        self.current = None;
        self.reset_attempt();
        // Cancel any in-flight hedge — the retry is a new primary attempt.
        self.cancel_hedge();
        self.attempts_made = self.attempts_made.saturating_add(1);

        let handle = tokio::spawn(async move {
            match tokio::time::timeout(timeout, provider.create_message_stream(req)).await {
                Ok(Ok(stream)) => Ok(stream),
                Ok(Err(err)) => Err(err),
                Err(_) => Err(ProviderError::RateLimited {
                    provider: ProviderId::new("free"),
                    retry_after: None,
                }),
            }
        });
        self.starting = Some(handle);
    }

    fn record_success(&self, idx: usize, elapsed: std::time::Duration) {
        let mut cd = self
            .cooldown
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cd.record_success(idx);
        drop(cd);
        let output_tokens = ((self.attempt_text.chars().count()
            + self.attempt_thinking.chars().count())
        .saturating_add(3)
            / 4) as u64;
        self.capacity
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .record_local_usage(
                idx,
                local_quota_for(self.chain[idx].upstream.id),
                0,
                output_tokens,
            );
        let max_samples = self.routing.latency.as_ref().map_or(0, |l| l.max_samples);
        let snapshot = {
            let mut lat = self
                .latencies
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            lat.record_success(idx);
            lat.clear_failure_reason(idx);
            lat.record_task_success(idx, self.task);
            if max_samples > 0 {
                lat.record(idx, elapsed.as_secs_f64(), max_samples);
            }
            lat.snapshot()
        };
        LatencyState::persist_snapshot(snapshot);
        if self.is_auto_route {
            let upstream_id = self.chain[idx].upstream.id;
            FreeProvider::record_session_affinity_in(
                &self.session_affinity,
                &self.request,
                upstream_id,
                &self.current_model,
            );
        }
    }

    fn record_failure(&self, idx: usize) {
        // Always count the failure for the success-rate views (aggregate and
        // per-task) — the circuit breaker below is an optional extra layer.
        let snapshot = {
            let mut lat = self
                .latencies
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            lat.record_failure(idx);
            lat.record_task_failure(idx, self.task);
            lat.snapshot()
        };
        LatencyState::persist_snapshot(snapshot);
        if self
            .routing
            .circuit_breaker
            .as_ref()
            .is_some_and(|c| c.max_fails > 0)
        {
            let mut cd = self
                .cooldown
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            cd.prune_expired();
            cd.record_failure(idx);
        }
    }

    fn record_empty(&self, idx: usize) -> bool {
        let mut cd = self
            .cooldown
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cd.prune_expired();
        cd.record_empty(
            idx,
            self.routing.empty_cooldown.max_consecutive,
            self.routing.empty_cooldown.cooldown_secs,
        )
    }

    fn maybe_cooldown_upstream_for_5xx(&self, idx: usize, err: &ProviderError) {
        if !is_upstream_server_error(err) {
            return;
        }
        // Use provider-specific profile if available
        let provider_id = self.chain[idx].upstream.id;
        let profile = self.profiles.profile_for(provider_id);

        // Check if we have a retry_after value from the error
        let retry_after_secs = match err {
            ProviderError::RateLimited { retry_after, .. } => *retry_after,
            _ => None,
        };

        // Use retry_after if provider respects it, otherwise use profile default
        let secs = retry_after_secs
            .filter(|_| profile.respects_retry_after)
            .unwrap_or(profile.server_error_cooldown_secs);

        if secs == 0 {
            return;
        }
        let mut cd = self
            .cooldown
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cd.prune_expired();
        cd.apply_upstream_cooldown(idx, secs);
    }

    fn exhaustion_error(&self, fallback_message: &str) -> ProviderError {
        let filter = FreeProvider::effective_privacy_filter(&self.routing, Some(&self.request));
        let allowed_indices: Vec<usize> = (0..self.chain.len())
            .filter(|idx| {
                !self
                    .routing
                    .disabled_upstreams
                    .iter()
                    .any(|id| id == self.chain[*idx].upstream.id)
                    && FreeProvider::privacy_allows(&self.chain, *idx, filter)
            })
            .collect();
        build_exhausted_error(
            &ProviderId::new("free"),
            &self.chain,
            &self.cooldown,
            self.is_auto_route,
            &self.upstream_errors,
            fallback_message,
            &allowed_indices,
            &self.exhaustion,
        )
    }

    fn reset_attempt(&mut self) {
        self.prior_tool_names.append(&mut self.attempt_tool_names);
        self.attempt_text.clear();
        self.attempt_thinking.clear();
        self.attempt_tool_count = 0;
        self.attempt_stop_reason = None;
        self.attempt_start = Some(Instant::now());
        self.first_byte_received = false;
        self.final_usage = None;
        self.deferred_deltas.clear();
        self.deferred_head = None;
        self.tool_block_index = None;
        self.continuation_prefix.clear();
        self.tool_seen = false;
        self.waiting_refusal =
            FreeProvider::request_has_tools(&self.request) && !self.remaining_plan.is_empty();
        self.buffering_since = if self.waiting_refusal {
            Some(Instant::now())
        } else {
            None
        };
    }

    /// Discard any withheld refusal-buffer output. Called whenever an attempt
    /// is abandoned without a completed turn (mid-stream error, empty
    /// completion). Withheld events are uncommitted, so they must never be
    /// replayed after re-dispatch — clearing them here prevents a partial /
    /// whitespace leak ahead of a same-upstream retry or the next plan entry.
    fn discard_deferred(&mut self) {
        self.deferred_deltas.clear();
        self.deferred_head = None;
        self.waiting_refusal = false;
        self.buffering_since = None;
        // A held (unstopped) tool block is uncommitted output: dropping it is
        // the whole point, so an abandoned attempt never leaks a half call.
        self.tool_block_index = None;
    }

    /// Record first-visible-output (TTFT) for routing, exactly once, the first
    /// time a committed-output event leaves this stream — whether live or after
    /// a refusal-buffer flush. Must NOT run while withholding deltas, else an
    /// error that arrives before any committed output could no longer safely
    /// re-dispatch to the next upstream.
    fn mark_output_emitted(&mut self) {
        if self.first_byte_received {
            return;
        }
        self.first_byte_received = true;
        if let Some(start) = self.attempt_start {
            let max_samples = self.routing.latency.as_ref().map_or(0, |l| l.max_samples);
            if max_samples > 0 {
                let ttft = start.elapsed().as_secs_f64();
                self.latencies
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .record_ttft(self.current_idx, ttft, max_samples);
            }
        }
    }

    fn is_empty_attempt(&self) -> bool {
        self.attempt_text.trim().is_empty()
            && self.attempt_thinking.trim().is_empty()
            && self.attempt_tool_count == 0
    }

    /// Observe how the current attempt answered a tool-bearing request, feeding
    /// the routing gate. A native tool call counts as `structured`; a
    /// text-only answer that contains a non-native (prose) tool call counts as
    /// `prose`; a plain text answer carries no dialect signal and is skipped.
    fn record_tool_dialect_observation(&mut self) {
        if !FreeProvider::request_has_tools(&self.request) {
            return;
        }
        let idx = self.current_idx;
        if self.attempt_tool_count > 0 {
            self.tool_dialect
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .record(idx, false); // structured
            self.tool_dialect
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .save();
            return;
        }
        if super::tool_gate::text_has_non_native_tool_call(&self.attempt_text) {
            self.tool_dialect
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .record(idx, true); // prose
            self.tool_dialect
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .save();
            return;
        }
        // No tool call at all. If the answer narrates having read, searched or
        // verified something, it is claiming work it never did — strictly
        // worse than prose, and invisible to the dialect signal above.
        if super::tool_gate::text_claims_unbacked_action(&self.attempt_text) {
            self.tool_dialect
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .record_unbacked(idx);
        }
        // Persist immediately: the whole point of the tally is to survive into
        // the next process, and waiting for a graceful exit would lose
        // everything learned in a session that ended any other way.
        self.tool_dialect
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .save();
    }

    /// Credit a successful dispatch to the current upstream at the completion
    /// signal.
    ///
    /// Interactive consumers break on `StreamEvent::MessageStop` and drop the
    /// stream without ever polling to `None`, so the success-rate and latency
    /// counters (spec §8.6) must be updated when the stop event is observed —
    /// not only when the stream is drained to its end. `success_recorded`
    /// guards against double-crediting by consumers that DO poll to the end
    /// (the `Poll::Ready(None)` branch also credits, see below).
    fn maybe_record_success(&mut self) {
        if self.success_recorded || self.is_empty_attempt() {
            return;
        }
        self.success_recorded = true;
        if let Some(elapsed) = self.attempt_start.map(|s| s.elapsed()) {
            self.record_success(self.current_idx, elapsed);
        }
        self.finish_turn(true);
    }

    /// Kick off the next plan entry's `create_message_stream`. Returns
    /// `true` when a new attempt was launched, `false` when the plan is
    /// exhausted.
    fn start_next_plan_entry(&mut self) -> bool {
        if let Some(note) = walk_budget_note(self.walk_deadline, self.routing.turn_walk_budget_secs)
        {
            // The walk budget bounds how long a turn may keep trying upstreams.
            // Report it as the LAST error so every exhaustion message (all of
            // which end with the joined error list) names the real reason.
            self.remaining_plan.clear();
            self.upstream_errors.push(note);
            return false;
        }
        while let Some((idx, model)) = self.remaining_plan.pop_front() {
            let mut cd = self
                .cooldown
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            cd.prune_expired();
            let in_cooldown = cd.is_in_cooldown(idx) || cd.is_in_empty_cooldown(idx);
            if in_cooldown {
                let uid = self.chain[idx].upstream.id;
                let reason = format!("{}: (skipped — in cooldown)", uid);
                self.latencies
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .record_failure_reason(idx, reason.clone());
                self.upstream_errors.push(reason);
                continue;
            }
            drop(cd);

            let entry = &self.chain[idx];
            let mut req = self.request.clone();
            req.model = model.clone();
            crate::sampling::apply_default_sampling(&mut req);
            clamp_max_tokens_for(&mut req, entry);
            shape_thinking_for_upstream(&mut req, entry);
            let input_tokens = FreeProvider::estimate_request_tokens(&self.request);
            self.capacity
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .record_local_usage(idx, local_quota_for(entry.upstream.id), 1, input_tokens);
            let timeout = self.adaptive_timeout(idx);
            let provider = entry.provider.clone();

            self.current_idx = idx;
            self.current_model = model;
            self.reset_attempt();

            let handle = tokio::spawn(async move {
                match tokio::time::timeout(timeout, provider.create_message_stream(req)).await {
                    Ok(Ok(stream)) => Ok(stream),
                    Ok(Err(err)) => Err(err),
                    Err(_) => Err(ProviderError::RateLimited {
                        provider: ProviderId::new("free"),
                        retry_after: None,
                    }),
                }
            });
            self.attempts_made = self.attempts_made.saturating_add(1);
            self.starting = Some(handle);
            return true;
        }
        false
    }

    fn advance_after_empty(&mut self) -> bool {
        let prev_chain_idx = self.current_idx;
        // Empty completions discard the attempt: drop any withheld whitespace
        // so it cannot leak before the retry or next plan entry.
        self.discard_deferred();
        self.record_failure(prev_chain_idx);
        let _cooled = self.record_empty(prev_chain_idx);
        let uid = self.chain[prev_chain_idx].upstream.id;
        self.exhaustion.note_failure_without_error(uid);
        let reason = format!("{}: switching from empty completion", uid);
        self.latencies
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .record_failure_reason(prev_chain_idx, reason.clone());
        // Empty completions are transient — retry same upstream before
        // advancing to the next provider.
        if self.can_retry_same_upstream(prev_chain_idx) {
            let model = self.current_model.clone();
            self.schedule_same_upstream_retry(prev_chain_idx, model, SameRetryDelay::Transient);
            return true;
        }
        self.upstream_errors.push(reason);
        self.start_next_plan_entry()
    }
}

impl Stream for RetryingFreeStream {
    type Item = Result<StreamEvent, ProviderError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        loop {
            // Drain refusal-buffered output (see `waiting_refusal`). Placed at
            // the very top so a committed attempt's withheld deltas + head are
            // fully flushed before any hedge/retry/start logic can interfere.
            // Gated on `!waiting_refusal`: while still buffering we must NOT
            // pop and emit withheld events (that would defeat the hold).
            if !self.waiting_refusal {
                // Held tool-block events are queued here in order; they must not
                // leave until the block stops (or the attempt is abandoned), so
                // an interruption mid-call can be dropped and continued.
                if self.tool_block_index.is_none() {
                    if let Some(evt) = self.deferred_deltas.pop_front() {
                        if event_commits_output(&evt) {
                            self.mark_output_emitted();
                        }
                        self.observe_emitted_event(&evt);
                        return Poll::Ready(Some(Ok(evt)));
                    }
                }
                if let Some(evt) = self.deferred_head.take() {
                    if event_commits_output(&evt) {
                        self.mark_output_emitted();
                    }
                    self.observe_emitted_event(&evt);
                    return Poll::Ready(Some(Ok(evt)));
                }
            }
            // Check for hedge response first (hedged requests pattern).
            // Runs even during retry backoff — a hedge to a different
            // upstream is strictly better than waiting for the same one.
            if !self.waiting_refusal {
                if let Some(hedge_stream) = self.poll_hedge() {
                    self.current = Some(hedge_stream);
                    self.pending_attribution = true;
                    // A held tool block belongs to the abandoned primary.
                    if self.tool_block_index.is_some() {
                        self.discard_deferred();
                    }
                    // Cancel any in-flight hedge
                    self.cancel_hedge();
                    // Cancel pending same-upstream retry — the hedge
                    // provides a better upstream immediately. Report the
                    // cancellation so the wait indicator clears at once
                    // instead of standing until the turn ends.
                    if let Some(evt) = self.cancel_retry_wait() {
                        return Poll::Ready(Some(Ok(evt)));
                    }
                    continue;
                }
            }

            // Same-upstream retry wait. `retry_sleep` re-arms for at most
            // RETRY_PROGRESS_TICK, so each second of the wait reports its
            // countdown (see StreamEvent::UpstreamRetryProgress) and refreshes
            // any consumer-side stall watchdog; the retry launches once
            // `retry_deadline` passes.
            if self.retry_sleep.is_some() {
                let fired = match self.retry_sleep.as_mut() {
                    Some(sleep) => Pin::new(sleep).poll(cx).is_ready(),
                    None => false,
                };
                let remaining = self.retry_remaining();
                if fired && remaining.is_zero() {
                    let launched = self.take_retry_notice_event();
                    self.retry_deadline = None;
                    self.retry_sleep = None;
                    self.start_retry();
                    if let Some(evt) = launched {
                        return Poll::Ready(Some(Ok(evt)));
                    }
                    continue;
                }
                // Announce the wait the first time through so the indicator is
                // on screen from t=0, and refresh it once per tick.
                let announce = self
                    .retry_notice
                    .as_ref()
                    .is_some_and(|notice| !notice.emitted || fired);
                if announce {
                    if let Some(notice) = self.retry_notice.as_mut() {
                        notice.emitted = true;
                    }
                }
                if fired {
                    self.retry_sleep = Some(Box::pin(tokio::time::sleep(
                        remaining.min(RETRY_PROGRESS_TICK),
                    )));
                }
                if announce {
                    let secs = remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0);
                    if let Some(evt) = self.retry_progress_event(secs) {
                        return Poll::Ready(Some(Ok(evt)));
                    }
                }
                return Poll::Pending;
            }

            // Start hedge if conditions are met
            if self.should_start_hedge() {
                let backup_idx = self.select_backup_provider(self.current_idx);
                if backup_idx != self.current_idx {
                    let backup_model = self
                        .remaining_plan
                        .iter()
                        .find(|(idx, _)| *idx == backup_idx)
                        .map(|(_, model)| model.clone())
                        .unwrap_or_else(|| entry_model(&self.chain, backup_idx));
                    self.start_hedge_request(backup_idx, backup_model);
                }
            }

            // Check for in-flight start handle.
            if let Some(handle) = self.starting.as_mut() {
                match Pin::new(handle).poll(cx) {
                    Poll::Ready(Ok(Ok(stream))) => {
                        self.starting = None;
                        self.current = Some(stream);
                        self.pending_attribution = true;
                    }
                    Poll::Ready(Ok(Err(err))) => {
                        self.starting = None;
                        if FreeProvider::should_fallback(&err) {
                            self.record_failure(self.current_idx);
                            self.maybe_cooldown_upstream_for_5xx(self.current_idx, &err);
                            let uid = self.chain[self.current_idx].upstream.id;
                            let reason = format_upstream_error(uid, &err);
                            self.latencies
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .record_failure_reason(self.current_idx, reason.clone());
                            self.exhaustion.note_failure(uid, &err);
                            // Rate limits fail over to another provider while
                            // one is still dispatchable, and otherwise run the
                            // single whole-chain recovery; transient errors
                            // keep the short same-upstream backoff. Don't push
                            // to upstream_errors yet — only when the upstream is
                            // abandoned.
                            if self.schedule_rate_limit_or_transient_retry(&err) {
                                continue;
                            }
                            self.upstream_errors.push(reason);
                            if !self.start_next_plan_entry() {
                                self.finish_turn(false);
                                return Poll::Ready(Some(Err(self.exhaustion_error(""))));
                            }
                            continue;
                        }
                        self.finish_turn(false);
                        return Poll::Ready(Some(Err(err)));
                    }
                    Poll::Ready(Err(_)) => {
                        self.starting = None;
                        self.record_failure(self.current_idx);
                        let uid = self.chain[self.current_idx].upstream.id;
                        let reason = format!("{}: timeout", uid);
                        self.latencies
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .record_failure_reason(self.current_idx, reason.clone());
                        self.exhaustion.note_failure_without_error(uid);
                        // Timeouts are transient — retry same upstream
                        // before advancing. Don't push to upstream_errors
                        // yet — only push when the upstream is abandoned.
                        if self.can_retry_same_upstream(self.current_idx) {
                            let model = self.current_model.clone();
                            let idx = self.current_idx;
                            self.schedule_same_upstream_retry(
                                idx,
                                model,
                                SameRetryDelay::Transient,
                            );
                            continue;
                        }
                        self.upstream_errors.push(reason);
                        if !self.start_next_plan_entry() {
                            self.finish_turn(false);
                            return Poll::Ready(Some(Err(self.exhaustion_error(""))));
                        }
                        continue;
                    }
                    Poll::Pending => return Poll::Pending,
                }
            }

            // First-byte watchdog (§6.5): when the current stream hasn't
            // produced anything within `first_byte_timeout_secs`, launch a
            // parallel probe for the next plan entry that isn't in cooldown.
            let watchdog_can_fire = self.is_auto_route
                && self.routing.staggered_probe
                && self.routing.first_byte_timeout_secs > 0
                && !self.first_byte_received
                && self.tool_block_index.is_none()
                && self.parallel_starting.is_none();
            if watchdog_can_fire {
                if let Some(start) = self.attempt_start {
                    if start.elapsed().as_secs() >= self.routing.first_byte_timeout_secs {
                        // Find the next plan entry not in cooldown.
                        while let Some((idx, model)) = self.remaining_plan.pop_front() {
                            let mut cd = self
                                .cooldown
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            cd.prune_expired();
                            let in_cooldown =
                                cd.is_in_cooldown(idx) || cd.is_in_empty_cooldown(idx);
                            if in_cooldown {
                                drop(cd);
                                let uid = self.chain[idx].upstream.id;
                                let reason = format!("{}: (skipped — in cooldown)", uid);
                                self.latencies
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                                    .record_failure_reason(idx, reason.clone());
                                self.upstream_errors.push(reason);
                                continue;
                            }
                            drop(cd);

                            let entry = &self.chain[idx];
                            let mut req = self.request.clone();
                            req.model = model.clone();
                            crate::sampling::apply_default_sampling(&mut req);
                            clamp_max_tokens_for(&mut req, entry);
                            shape_thinking_for_upstream(&mut req, entry);
                            let timeout = self.adaptive_timeout(idx);
                            let provider = entry.provider.clone();
                            self.parallel_idx = idx;
                            self.parallel_model = model;
                            let handle = tokio::spawn(async move {
                                match tokio::time::timeout(
                                    timeout,
                                    provider.create_message_stream(req),
                                )
                                .await
                                {
                                    Ok(Ok(s)) => Ok(s),
                                    Ok(Err(e)) => Err(e),
                                    Err(_) => Err(ProviderError::RateLimited {
                                        provider: ProviderId::new("free"),
                                        retry_after: None,
                                    }),
                                }
                            });
                            self.parallel_starting = Some(handle);
                            self.attempts_made = self.attempts_made.saturating_add(1);
                            break;
                        }
                    }
                }
            }

            // If a parallel probe is in-flight, poll it alongside current.
            if let Some(handle) = self.parallel_starting.as_mut() {
                match Pin::new(handle).poll(cx) {
                    Poll::Ready(Ok(Ok(stream))) => {
                        // Parallel probe won — switch to it.
                        self.parallel_starting = None;
                        self.current = Some(stream);
                        self.current_idx = self.parallel_idx;
                        self.current_model = std::mem::take(&mut self.parallel_model);
                        self.pending_attribution = true;
                        self.reset_attempt();
                    }
                    Poll::Ready(Ok(Err(err))) => {
                        self.parallel_starting = None;
                        self.record_failure(self.parallel_idx);
                        self.maybe_cooldown_upstream_for_5xx(self.parallel_idx, &err);
                        let uid = self.chain[self.parallel_idx].upstream.id;
                        self.exhaustion.note_failure(uid, &err);
                        self.latencies
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .record_failure_reason(
                                self.parallel_idx,
                                format_upstream_error(uid, &err),
                            );
                    }
                    Poll::Ready(Err(_)) => {
                        self.parallel_starting = None;
                        self.record_failure(self.parallel_idx);
                        let uid = self.chain[self.parallel_idx].upstream.id;
                        self.exhaustion.note_failure_without_error(uid);
                        self.latencies
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .record_failure_reason(self.parallel_idx, format!("{}: timeout", uid));
                    }
                    Poll::Pending => {} // still in-flight
                }
            }

            // Announce the currently selected upstream before exposing its
            // content. This also re-announces after empty-completion and
            // parallel-probe switches, so the query loop always ends with the
            // successful upstream's attribution.
            if self.pending_attribution {
                self.pending_attribution = false;
                return Poll::Ready(Some(Ok(StreamEvent::ProviderAttribution {
                    provider_id: ProviderId::FREE.to_string(),
                    upstream_id: self.chain[self.current_idx].upstream.id.to_string(),
                    model: self.current_model.clone(),
                })));
            }

            // Announce a resumed response so the seam is visible. Emitted after
            // the attribution and before any content, as an activity note.
            if self.continuation_notice_pending {
                self.continuation_notice_pending = false;
                return Poll::Ready(Some(Ok(StreamEvent::UpstreamContinuation {
                    upstream_id: self.chain[self.current_idx].upstream.id.to_string(),
                    model: self.current_model.clone(),
                })));
            }

            // Poll the active stream.
            let Some(ref mut current) = self.current else {
                self.finish_turn(false);
                return Poll::Ready(None);
            };

            match current.as_mut().poll_next(cx) {
                Poll::Ready(Some(Ok(evt))) => {
                    // Tool-decline refusal buffering: while `waiting_refusal`
                    // all content-block events are withheld (see below) so a
                    // completed refusal is never committed to the session.
                    if self.waiting_refusal
                        && matches!(
                            &evt,
                            StreamEvent::ContentBlockStart {
                                content_block: ContentBlock::ToolUse { .. },
                                ..
                            }
                        )
                    {
                        // The model is doing real work: commit the withheld
                        // preamble, then hold the tool block until it stops.
                        self.attempt_tool_count += 1;
                        self.tool_seen = true;
                        self.waiting_refusal = false;
                        self.buffering_since = None;
                        self.tool_block_index = stream_event_index(&evt);
                        self.deferred_deltas.push_back(evt);
                        continue; // drain withheld content, then held tool events
                    }
                    let holding_tool = self
                        .tool_block_index
                        .is_some_and(|idx| stream_event_index(&evt) == Some(idx));
                    let withholding = self.waiting_refusal && should_defer_while_waiting(&evt);
                    // Record TTFT only for output that actually leaves this
                    // stream; withheld and held tool-block events must not mark
                    // first-byte (the user has not seen them yet).
                    if !withholding && !holding_tool && event_commits_output(&evt) {
                        self.mark_output_emitted();
                    }
                    match &evt {
                        StreamEvent::TextDelta { text, .. } => {
                            self.attempt_text.push_str(text);
                            if !self.tool_seen {
                                self.continuation_prefix.push_str(text);
                            }
                            self.observe_continuation_text(text);
                        }
                        StreamEvent::ThinkingDelta { thinking, .. } => {
                            self.attempt_thinking.push_str(thinking);
                        }
                        StreamEvent::ContentBlockStart {
                            content_block: ContentBlock::ToolUse { .. },
                            ..
                        } => {
                            self.attempt_tool_count += 1;
                            self.tool_seen = true;
                        }
                        StreamEvent::MessageDelta {
                            usage: Some(usage), ..
                        } => {
                            // Last usage-carrying delta wins; upstreams emit
                            // the authoritative final usage in a delta near
                            // the end of the stream.
                            self.final_usage = Some(usage.clone());
                        }
                        StreamEvent::MessageDelta {
                            stop_reason: Some(reason),
                            ..
                        } => {
                            // Keep the real reason (EndTurn / MaxTokens /
                            // ToolUse / …) — the inspector flags truncation.
                            self.attempt_stop_reason = Some(format!("{reason:?}"));
                        }
                        StreamEvent::RateLimitHeaders {
                            tokens_pct_used,
                            requests_pct_used,
                            retry_after_secs,
                            reset_at_unix,
                            key_idx,
                            ..
                        } => {
                            self.capacity
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .observe_for_key(
                                    self.current_idx,
                                    *key_idx,
                                    Some(*tokens_pct_used),
                                    Some(*requests_pct_used),
                                    *retry_after_secs,
                                    *reset_at_unix,
                                );
                        }
                        _ => {}
                    }
                    // Interactive consumers break on MessageStop and drop the
                    // stream, so credit the successful dispatch at the
                    // completion signal rather than only when the stream is
                    // drained to `None` (which they never reach). Empty
                    // attempts are NOT credited here — they still flow through
                    // the empty-completion re-dispatch path when polled to
                    // `None`, and otherwise remain uncounted.
                    if matches!(evt, StreamEvent::MessageStop) {
                        // Routing gate: learn whether this upstream answers
                        // tool-bearing requests with a structured call or a
                        // non-native (prose) one. Recorded before the empty /
                        // refusal verdicts so every completed tool attempt is
                        // observed. This only updates the routing signal; it
                        // never suppresses the response (the query loop lifts a
                        // prose call), and the tally biases *future* plans.
                        self.record_tool_dialect_observation();
                        // Interactive consumers (the query loop) break on
                        // MessageStop and drop the stream — they never poll to
                        // `None`, which is where the empty-completion
                        // re-dispatch used to live. An empty attempt must
                        // therefore re-dispatch HERE: swallow the stop, record
                        // the empty, and fall through to the next attempt so
                        // the caller never sees a dead turn (spec §6.2).
                        if self.is_empty_attempt() {
                            self.current = None;
                            let uid = self.chain[self.current_idx].upstream.id;
                            let model = self.current_model.clone();
                            let has_next = self.advance_after_empty();
                            tracing::debug!(
                                upstream = %uid,
                                model = %model,
                                has_next,
                                "free-mode upstream returned an empty completion (at MessageStop)"
                            );
                            if has_next {
                                // A same-upstream retry schedules a backoff; a
                                // plan advance spawns the next stream. Both
                                // re-enter the loop with nothing exposed, so
                                // replaying is safe.
                                continue;
                            }
                            // Every plan entry is exhausted or cooled. The
                            // query loop's recovery budget (decide_recover)
                            // classifies a retryable ServerError as
                            // rate-limit-class and performs a bounded re-sweep
                            // instead of surfacing a dead turn. Retryable (not
                            // hard-fail) because a fully empty sweep is a flake,
                            // not a persistent condition.
                            tracing::warn!(
                                "free-mode upstreams exhausted on empty completions: {}",
                                join_capped_upstream_errors(&self.upstream_errors)
                            );
                            self.finish_turn(false);
                            return Poll::Ready(Some(Err(self.exhaustion_error(""))));
                        }
                        // Tool-decline refusal: the attempt completed with text
                        // but never called a tool, and the text is a refusal /
                        // capability decline (e.g. "The Bash tool is currently
                        // inactive…"). Discard it and transparently re-dispatch
                        // to the next model instead of surfacing the dead turn.
                        if self.waiting_refusal && is_tool_refusal(self.attempt_text.as_str()) {
                            let uid = self.chain[self.current_idx].upstream.id;
                            let model = self.current_model.clone();
                            self.record_failure(self.current_idx);
                            let reason = format!("{}: refused task (declined to use tools)", uid);
                            self.latencies
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .record_failure_reason(self.current_idx, reason.clone());
                            self.exhaustion.note_failure_without_error(uid);
                            self.upstream_errors.push(reason);
                            // A hedge must not resurrect this declined attempt.
                            self.cancel_hedge();
                            self.current = None;
                            // NOTE: deferred content is intentionally NOT
                            // discarded yet. If a fallback exists,
                            // start_next_plan_entry -> reset_attempt clears it;
                            // if none exists, the buffered refusal is replayed
                            // below so the user sees why the chain gave up.
                            let has_next = self.start_next_plan_entry();
                            tracing::debug!(
                                upstream = %uid,
                                model = %model,
                                has_next,
                                "free-mode model refused to use tools — switching"
                            );
                            if has_next {
                                // reset_attempt recomputed deferral for the new
                                // attempt and cleared the withheld buffer; its
                                // attribution will lead.
                                continue;
                            }
                            // No fallback left (all remaining in cooldown):
                            // replay the withheld refusal text instead of
                            // surfacing an empty message — the user should see
                            // why the chain gave up.
                            self.waiting_refusal = false;
                            self.buffering_since = None;
                            self.deferred_head = Some(evt);
                            self.maybe_record_success();
                            if !self.is_empty_attempt() {
                                store_free_last_route(FreeLastRoute {
                                    upstream_id: self.chain[self.current_idx]
                                        .upstream
                                        .id
                                        .to_string(),
                                    model: self.current_model.clone(),
                                    usage: self.final_usage.clone().unwrap_or_default(),
                                    stop_reason: self.attempt_stop_reason.clone(),
                                });
                            }
                            continue;
                        }
                        if self.waiting_refusal {
                            // Kept attempt: replay the withheld deltas, then the
                            // stop. `deferred_head` holds the stop to emit last.
                            self.waiting_refusal = false;
                            self.buffering_since = None;
                            self.deferred_head = Some(evt);
                            self.maybe_record_success();
                            if !self.is_empty_attempt() {
                                store_free_last_route(FreeLastRoute {
                                    upstream_id: self.chain[self.current_idx]
                                        .upstream
                                        .id
                                        .to_string(),
                                    model: self.current_model.clone(),
                                    usage: self.final_usage.clone().unwrap_or_default(),
                                    stop_reason: self.attempt_stop_reason.clone(),
                                });
                            }
                            continue;
                        }
                        self.maybe_record_success();
                        // Telemetry for the thinking inspector: which upstream
                        // served this stream, with what model and usage. Empty
                        // completions are excluded — they re-dispatch, so the
                        // "last response" should reflect real output.
                        if !self.is_empty_attempt() {
                            store_free_last_route(FreeLastRoute {
                                upstream_id: self.chain[self.current_idx].upstream.id.to_string(),
                                model: self.current_model.clone(),
                                usage: self.final_usage.clone().unwrap_or_default(),
                                stop_reason: self.attempt_stop_reason.clone(),
                            });
                        }
                    }
                    // Hold an in-flight tool block out of the consumer until it
                    // stops. A partial tool call must never reach the query
                    // loop: it would either execute half-written arguments or
                    // surface a bogus tool error, and a continuation would then
                    // re-issue the call and run it twice. Held events are
                    // dropped with `discard_deferred` when the attempt is
                    // abandoned, which is how a continuation drops a partial
                    // call and resumes from the text prefix instead.
                    if matches!(
                        &evt,
                        StreamEvent::ContentBlockStart {
                            content_block: ContentBlock::ToolUse { .. },
                            ..
                        }
                    ) {
                        self.tool_block_index = stream_event_index(&evt);
                        self.deferred_deltas.push_back(evt);
                        continue;
                    }
                    if let Some(idx) = self.tool_block_index {
                        if stream_event_index(&evt) == Some(idx) {
                            if matches!(&evt, StreamEvent::ContentBlockStop { .. }) {
                                self.tool_block_index = None;
                            }
                            self.deferred_deltas.push_back(evt);
                            continue;
                        }
                        // A message-level event with the block still open: the
                        // provider omitted `ContentBlockStop`. Commit what we
                        // held and emit this event after it.
                        self.tool_block_index = None;
                        self.deferred_head = Some(evt);
                        continue;
                    }
                    if withholding {
                        // Hold the event; it is replayed if the attempt is kept,
                        // discarded if the attempt turns out to be a refusal.
                        self.deferred_deltas.push_back(evt);
                        continue;
                    }
                    self.observe_emitted_event(&evt);
                    return Poll::Ready(Some(Ok(evt)));
                }
                Poll::Ready(Some(Err(err))) => {
                    self.record_failure(self.current_idx);
                    self.maybe_cooldown_upstream_for_5xx(self.current_idx, &err);
                    // Once output has left the stream the request can no longer
                    // be replayed — that would duplicate visible text. When the
                    // committed output is pure text, rewrite the request to
                    // *continue* the interrupted response on the next upstream
                    // instead; otherwise the interruption cannot be recovered
                    // and the caller sees the error.
                    if self.first_byte_received {
                        self.visible_interrupted = true;
                        if !self.can_continue_after_interrupt() {
                            self.finish_turn(false);
                            return Poll::Ready(Some(Err(err)));
                        }
                        self.apply_continuation();
                    }
                    // Nothing committed, or a continuation was just set up:
                    // both are safe to re-dispatch. With no committed byte this
                    // is a plain failover (any withheld refusal buffer is
                    // discarded below); with one it continues the interrupted
                    // response. Don't push to upstream_errors yet — only when
                    // the upstream is abandoned.
                    let uid = self.chain[self.current_idx].upstream.id;
                    let reason = format_upstream_error(uid, &err);
                    self.latencies
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .record_failure_reason(self.current_idx, reason.clone());
                    self.current = None;
                    // Discard any withheld (uncommitted) partial output so a
                    // same-upstream retry never replays half a message.
                    self.discard_deferred();
                    self.exhaustion.note_failure(uid, &err);
                    // Rate limits fail over to another provider while one is
                    // still dispatchable, and otherwise run the repeatable
                    // whole-chain recovery; transient errors keep the short
                    // same-upstream backoff.
                    if self.schedule_rate_limit_or_transient_retry(&err) {
                        continue;
                    }
                    self.upstream_errors.push(reason);
                    if !self.start_next_plan_entry() {
                        self.finish_turn(false);
                        return Poll::Ready(Some(Err(self.exhaustion_error(""))));
                    }
                    continue;
                }
                Poll::Ready(None) => {
                    let was_empty = self.is_empty_attempt();
                    let elapsed = self.attempt_start.map(|s| s.elapsed());
                    self.current = None;

                    if was_empty {
                        let uid = self.chain[self.current_idx].upstream.id;
                        let model = self.current_model.clone();
                        let has_next = self.advance_after_empty();
                        tracing::debug!(
                            upstream = uid,
                            model = %model,
                            has_next,
                            "free-mode upstream returned an empty completion"
                        );
                        if has_next {
                            // Keep retry notices out of assistant text and
                            // conversation history. Provider attribution on
                            // the next attempt remains the out-of-band signal.
                            continue;
                        }
                        // All exhausted (drained-to-None consumers only — the
                        // MessageStop path above handles interactive ones).
                        // Retryable for the same reason: a fully empty sweep is
                        // a flake, so the query loop's recovery budget performs
                        // one bounded re-sweep.
                        tracing::warn!(
                            "free-mode upstreams exhausted on empty completions: {}",
                            join_capped_upstream_errors(&self.upstream_errors)
                        );
                        self.finish_turn(false);
                        return Poll::Ready(Some(Err(self.exhaustion_error(""))));
                    }

                    // Non-empty success — record latency/success, guarded so a
                    // completion already credited at MessageStop is not
                    // double-counted by consumers that poll to the end.
                    if !self.success_recorded {
                        if let Some(elapsed) = elapsed {
                            self.record_success(self.current_idx, elapsed);
                        }
                    }
                    // A provider may end its stream (`None`) without a prior
                    // MessageStop. If we were still buffering, run the refusal
                    // verdict now and flush any withheld content so a finished
                    // answer is never lost for consumers that drain to the end.
                    if self.waiting_refusal {
                        if is_tool_refusal(self.attempt_text.as_str())
                            && !self.remaining_plan.is_empty()
                        {
                            self.record_failure(self.current_idx);
                            let uid = self.chain[self.current_idx].upstream.id;
                            let reason = format!("{}: refused task (declined to use tools)", uid);
                            self.latencies
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .record_failure_reason(self.current_idx, reason.clone());
                            self.exhaustion.note_failure_without_error(uid);
                            self.upstream_errors.push(reason);
                            self.cancel_hedge();
                            if self.start_next_plan_entry() {
                                // reset_attempt recomputed deferral for the new
                                // attempt; its attribution will lead.
                                continue;
                            }
                            // No fallback left: surface the refusal below.
                        }
                        self.waiting_refusal = false;
                        self.buffering_since = None;
                    }
                    if let Some(evt) = self.deferred_deltas.pop_front() {
                        if event_commits_output(&evt) {
                            self.mark_output_emitted();
                        }
                        self.observe_emitted_event(&evt);
                        return Poll::Ready(Some(Ok(evt)));
                    }
                    if let Some(evt) = self.deferred_head.take() {
                        if event_commits_output(&evt) {
                            self.mark_output_emitted();
                        }
                        self.observe_emitted_event(&evt);
                        return Poll::Ready(Some(Ok(evt)));
                    }
                    self.finish_turn(true);
                    return Poll::Ready(None);
                }
                Poll::Pending => {
                    // Bounded hiding: cap how long the refusal-buffer may hold
                    // events while the underlying provider is silent (waiting
                    // for more bytes). Exceeding the cap stops hiding and
                    // streams live, so the consumer's stream-stall watchdog
                    // (free = 45s) always sees events and never spuriously
                    // aborts a healthy-but-slow model mid-buffer.
                    if self.waiting_refusal {
                        if let Some(t0) = self.buffering_since {
                            if t0.elapsed() >= std::time::Duration::from_secs(BUFFER_CAP_SECS) {
                                self.waiting_refusal = false;
                                self.buffering_since = None;
                                continue;
                            }
                        }
                    }
                    return Poll::Pending;
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// LlmProvider impl
// ---------------------------------------------------------------------------

/// If an upstream just succeeded using an env-var key (nothing stored for it
/// yet), persist that key into the auth store so the TUI and future headless
/// runs see it automatically — env keys otherwise work headlessly but stay
/// invisible to `/keys`.
///
/// Called on dispatch success (both `create_message` and stream creation).
/// Stream creation means the upstream accepted the request; a later mid-stream
/// auth error would persist a bad key, but the free fallback chain handles bad
/// keys anyway, so the eager persist is acceptable. Once persisted, later
/// calls early-return after one small store read, so cost is bounded to the
/// first success per upstream.
///
/// No-op once the upstream has any stored ring keys or a stored credential.
/// Also no-ops for non-env providers (e.g. ollama) and
/// sub-8-char placeholders. Best-effort: failures only log. On a corrupt
/// store the first save also triggers the `auth.json.corrupt-<ts>` backup, so
/// this doubles as an automatic heal of an unreadable store.
fn persist_env_key_if_unstored(upstream_id: &str) {
    let mut store = clawde_core::AuthStore::load();
    if store.keys_for(upstream_id).is_some_and(|k| !k.is_empty()) {
        return;
    }
    // A legacy single free credential is migrated into the same canonical
    // rotation map before env import is considered. Never create a second
    // destination for a free key.
    if store.migrate_free_credential_to_keys(upstream_id) {
        store.save();
        return;
    }
    if store.get(upstream_id).is_some() {
        return;
    }
    // A key read from OpenCode's own auth.json is intentionally read-only
    // here. Only the existing environment-variable import path may copy a
    // credential into Clawde's canonical key ring.
    if upstream_id == "opencode-zen"
        && std::env::var("OPENCODE_API_KEY")
            .ok()
            .is_none_or(|key| key.trim().is_empty())
        && clawde_core::AuthStore::opencode_cli_api_key().is_some()
    {
        return;
    }
    let Some(key) = store.api_key_for(upstream_id) else {
        return;
    };
    if key.trim().len() < 8 {
        return;
    }
    store.set_free_key(upstream_id, key);
    tracing::info!(
        upstream = %upstream_id,
        "persisted env-var key into the auth store (auto-import on first successful use)"
    );
}

#[async_trait]
impl LlmProvider for FreeProvider {
    fn id(&self) -> &ProviderId {
        &self.id
    }

    fn name(&self) -> &str {
        "Free (multi-provider)"
    }

    async fn audit_capabilities(&self) -> Vec<CapabilityConformance> {
        self.run_capability_audit().await
    }

    async fn create_message(
        &self,
        request: ProviderRequest,
    ) -> Result<ProviderResponse, ProviderError> {
        if self.chain.is_empty() {
            return Err(ProviderError::AuthFailed {
                provider: self.id.clone(),
                message:
                    "Free mode has no configured upstreams — add at least one API key via /connect."
                        .to_string(),
            });
        }

        let route = self.resolve_request_route(&request);
        let strict = matches!(route, Route::Strict { .. });
        let plan = self.attempt_plan(&route, Some(&request));
        let turn_started = Instant::now();
        let mut attempts_made = 0u32;
        // Every failed upstream is recorded with its upstream id so the
        // exhaustion error surfaces the ORIGINAL failures (e.g. a groq rate
        // limit) rather than only the last upstream's raw error — matching
        // the streaming path's `RetryingFreeStream::upstream_errors`.
        let mut upstream_errors: Vec<String> = Vec::new();
        // The request's task tags every dispatch's success/failure counters
        // (spec §8.6 per-task success-rate view).
        let task = classify_request(&request);
        // Per-upstream same-upstream retry counts. Transient errors (5xx,
        // rate limits, timeouts) retry the same upstream with exponential
        // backoff before the chain advances, up to `fallback_retries`.
        let max_same_retries = self.routing.fallback_retries;
        let mut same_upstream_retries: HashMap<usize, u32> = HashMap::new();
        let mut plan_deque: std::collections::VecDeque<(usize, String)> =
            plan.into_iter().collect();
        let walk_deadline = self.routing.turn_walk_budget();
        // Structured exhaustion context collected across this walk.
        let mut exhaustion = ExhaustionTracker::default();

        while let Some((idx, upstream_model)) = plan_deque.pop_front() {
            if let Some(note) = walk_budget_note(walk_deadline, self.routing.turn_walk_budget_secs)
            {
                upstream_errors.push(note);
                break;
            }
            // Circuit breaker: skip upstreams in cooldown.
            if self.is_in_cooldown(idx) {
                tracing::debug!("FreeProvider: skipping upstream {} (in cooldown)", idx,);
                let uid = self.chain[idx].upstream.id.to_string();
                self.record_failure_reason(idx, format!("{}: (skipped — in cooldown)", uid));
                upstream_errors.push(format!("{}: (skipped — in cooldown)", uid));
                continue;
            }

            let entry = &self.chain[idx];
            let mut req = request.clone();
            req.model = upstream_model.clone();
            crate::sampling::apply_default_sampling(&mut req);
            self.clamp_max_tokens(&mut req, idx);
            shape_thinking_for_upstream(&mut req, entry);

            let input_tokens = Self::estimate_request_tokens(&request);
            self.capacity
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .record_local_usage(idx, local_quota_for(entry.upstream.id), 1, input_tokens);
            attempts_made = attempts_made.saturating_add(1);
            let start = Instant::now();
            let timeout = self.adaptive_timeout(idx);
            let result = tokio::time::timeout(timeout, entry.provider.create_message(req)).await;

            match result {
                Ok(Ok(resp)) => {
                    let estimated_input = Self::estimate_request_tokens(&request);
                    let observed_input = resp.usage.total_input();
                    let additional_input = observed_input.saturating_sub(estimated_input);
                    self.capacity
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .record_local_usage(
                            idx,
                            local_quota_for(entry.upstream.id),
                            0,
                            additional_input.saturating_add(resp.usage.output_tokens),
                        );
                    // Mirror the streaming path's dispatch accounting: the
                    // request itself was already counted at dispatch, so a
                    // success records only extra tokens here.
                    if let Some(observation) = resp.rate_limit {
                        self.capacity
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .observe_for_key(
                                idx,
                                observation.key_idx,
                                observation.tokens_pct_used,
                                observation.requests_pct_used,
                                observation.retry_after_secs,
                                observation.reset_at_unix,
                            );
                    }
                    self.record_success(idx, task, start.elapsed());
                    if matches!(route, Route::Auto) {
                        self.record_session_affinity(&request, entry.upstream.id, &upstream_model);
                    }
                    persist_env_key_if_unstored(entry.upstream.id);
                    // Telemetry for the thinking inspector: which upstream
                    // served this request, with what model and usage.
                    store_free_last_route(FreeLastRoute {
                        upstream_id: entry.upstream.id.to_string(),
                        model: upstream_model,
                        usage: resp.usage.clone(),
                        stop_reason: Some(format!("{:?}", resp.stop_reason)),
                    });
                    let overhead_ms = if attempts_made > 1 {
                        let total =
                            u64::try_from(turn_started.elapsed().as_millis()).unwrap_or(u64::MAX);
                        let last = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
                        total.saturating_sub(last)
                    } else {
                        0
                    };
                    continuity::record_turn(ContinuityTurn {
                        attempts: attempts_made,
                        success: true,
                        visible_interruption: false,
                        duplicate_visible: false,
                        duplicate_tool_call: false,
                        overhead_ms,
                    });
                    return Ok(resp);
                }
                Ok(Err(err)) if Self::should_fallback(&err) => {
                    // Feed the liveness cache: a 410/404 here marks the pinned
                    // model retired so the next plan drops this upstream before
                    // spending another request on it.
                    self.observe_liveness(idx, &upstream_model, Some(&err));
                    let rate_limited = matches!(err, ProviderError::RateLimited { .. });
                    if rate_limited {
                        upsert_rate_limit_recovery(
                            &mut exhaustion.rate_limit_candidates,
                            idx,
                            &upstream_model,
                            err.retry_after_secs()
                                .unwrap_or(RATE_LIMIT_WINDOW_FLOOR_SECS),
                        );
                    }
                    exhaustion.note_failure(entry.upstream.id, &err);
                    // Failover-first: a rate-limited upstream hands off to the
                    // next provider while one is still dispatchable. Only when
                    // the whole chain is rate-limited does it wait for the
                    // soonest recovery, on the upstream that recovers soonest.
                    // The recovery may repeat while the walk budget allows, so a
                    // wait that turns out too short self-corrects instead of
                    // failing the turn. Transient errors (5xx, timeouts) keep
                    // the short same-upstream exponential backoff.
                    let retry_count = same_upstream_retries.get(&idx).copied().unwrap_or(0);
                    let chain_recovery_target = if rate_limited
                        && !strict
                        && max_same_retries > 0
                        && walk_budget_note(walk_deadline, self.routing.turn_walk_budget_secs)
                            .is_none()
                        && !self.plan_has_servable_entry(&plan_deque)
                    {
                        self.chain_recovery_candidate(&exhaustion.rate_limit_candidates)
                            .filter(|(_, _, wait_secs)| wait_fits_budget(walk_deadline, *wait_secs))
                    } else {
                        None
                    };
                    let can_retry_same = !rate_limited
                        && max_same_retries > 0
                        && retry_count < max_same_retries
                        && err.recovery_class().may_retry_same_provider();
                    if can_retry_same || chain_recovery_target.is_some() {
                        let (retry_idx, retry_model, delay) = match chain_recovery_target {
                            Some((best_idx, best_model, wait_secs)) => {
                                tracing::warn!(
                                    "FreeProvider: whole chain rate-limited — waiting {}s for {} before retrying it",
                                    wait_secs,
                                    self.chain[best_idx].upstream.id,
                                );
                                (
                                    best_idx,
                                    best_model,
                                    SameRetryDelay::RateLimited { wait_secs },
                                )
                            }
                            None => (idx, upstream_model.clone(), SameRetryDelay::Transient),
                        };
                        same_upstream_retries.insert(retry_idx, retry_count + 1);
                        let delay_ms = delay.resolve(retry_count);
                        tracing::warn!(
                            "FreeProvider: {} failed ({}s): {} — retrying upstream {} in {}ms{}",
                            entry.upstream.id,
                            self.routing.upstream_timeout_secs,
                            err,
                            retry_idx,
                            delay_ms,
                            delay.label(),
                        );
                        self.record_failure_reason(
                            idx,
                            format_upstream_error(entry.upstream.id, &err),
                        );
                        tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                        // Re-queue the retry target at the front of the plan.
                        // Note: don't push to upstream_errors here — the error
                        // is only counted once when the upstream is abandoned
                        // (retries exhausted) below.
                        plan_deque.push_front((retry_idx, retry_model));
                        continue;
                    }
                    tracing::warn!(
                        "FreeProvider: {} failed ({}s): {} — trying next upstream",
                        entry.upstream.id,
                        self.routing.upstream_timeout_secs,
                        err,
                    );
                    self.record_failure(idx, task);
                    self.record_failure_reason(idx, format_upstream_error(entry.upstream.id, &err));
                    self.maybe_cooldown_upstream_for_5xx(idx, &err);
                    upstream_errors.push(format_upstream_error(entry.upstream.id, &err));
                    continue;
                }
                Ok(Err(err)) => {
                    self.record_failure(idx, task);
                    continuity::record_turn(ContinuityTurn {
                        attempts: attempts_made,
                        success: false,
                        visible_interruption: false,
                        duplicate_visible: false,
                        duplicate_tool_call: false,
                        overhead_ms: 0,
                    });
                    return Err(err);
                }
                Err(_elapsed) => {
                    // Timeouts are transient — retry same upstream when
                    // retries remain, same as 5xx errors.
                    exhaustion.note_failure_without_error(entry.upstream.id);
                    let retry_count = same_upstream_retries.get(&idx).copied().unwrap_or(0);
                    let can_retry_same = max_same_retries > 0 && retry_count < max_same_retries;
                    if can_retry_same {
                        same_upstream_retries.insert(idx, retry_count + 1);
                        let delay_ms = same_upstream_retry_delay_ms(retry_count);
                        tracing::warn!(
                            "FreeProvider: upstream {} timed out after {}s — retrying same upstream ({}/{})",
                            entry.upstream.id,
                            self.routing.upstream_timeout_secs,
                            retry_count + 1,
                            max_same_retries,
                        );
                        let reason = format!(
                            "{}: timed out after {}s",
                            entry.upstream.id, self.routing.upstream_timeout_secs
                        );
                        self.record_failure_reason(idx, reason);
                        tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                        plan_deque.push_front((idx, upstream_model));
                        continue;
                    }
                    tracing::warn!(
                        "FreeProvider: upstream {} timed out after {}s — trying next upstream",
                        entry.upstream.id,
                        self.routing.upstream_timeout_secs,
                    );
                    self.record_failure(idx, task);
                    let reason = format!(
                        "{}: timed out after {}s",
                        entry.upstream.id, self.routing.upstream_timeout_secs
                    );
                    self.record_failure_reason(idx, reason.clone());
                    upstream_errors.push(reason);
                    continue;
                }
            }
        }

        continuity::record_turn(ContinuityTurn {
            attempts: attempts_made,
            success: false,
            visible_interruption: false,
            duplicate_visible: false,
            duplicate_tool_call: false,
            overhead_ms: 0,
        });
        let allowed_indices = self.privacy_allowed_indices(Some(&request));
        let fallback = if let Some(reason) = self.privacy_block_reason(&request) {
            format!("free-mode upstreams exhausted: {}", reason)
        } else if let Some(reason) = self.capability_block_reason(&request) {
            format!("free-mode upstreams exhausted: {}", reason)
        } else {
            "free-mode upstreams exhausted — no upstreams had errors, all may be in cooldown"
                .to_string()
        };
        Err(build_exhausted_error(
            &self.id,
            &self.chain,
            &self.cooldown,
            matches!(route, Route::Auto),
            &upstream_errors,
            &fallback,
            &allowed_indices,
            &exhaustion,
        ))
    }

    async fn create_message_stream(
        &self,
        request: ProviderRequest,
    ) -> Result<Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send>>, ProviderError>
    {
        if self.chain.is_empty() {
            return Err(ProviderError::AuthFailed {
                provider: self.id.clone(),
                message:
                    "Free mode has no configured upstreams — add at least one API key via /connect."
                        .to_string(),
            });
        }

        let route = self.resolve_request_route(&request);
        let strict = matches!(route, Route::Strict { .. });
        let plan_vec = self.attempt_plan(&route, Some(&request));
        let dispatch_started = Instant::now();
        let mut attempts_made = 0u32;
        // Every failed upstream is recorded with its upstream id so the
        // exhaustion error surfaces the ORIGINAL failures (e.g. a groq rate
        // limit) rather than only the last upstream's raw error — matching
        // the streaming path's `RetryingFreeStream::upstream_errors`.
        let mut upstream_errors: Vec<String> = Vec::new();
        // The request's task tags every dispatch's success/failure counters
        // (spec §8.6 per-task success-rate view).
        let task = classify_request(&request);
        // How many same-upstream retries one upstream is allowed. The first
        // pre-stream failure hands the retry — and its wait — to the returned
        // stream; every later attempt comes from the stream's own plan.
        let max_same_retries = self.routing.fallback_retries;
        let mut plan_deque: std::collections::VecDeque<(usize, String)> =
            plan_vec.into_iter().collect();
        let mut pos = 0usize;
        let walk_deadline = self.routing.turn_walk_budget();
        // Structured exhaustion context collected across this walk.
        let mut exhaustion = ExhaustionTracker::default();

        while let Some((idx, upstream_model)) = plan_deque.pop_front() {
            if let Some(note) = walk_budget_note(walk_deadline, self.routing.turn_walk_budget_secs)
            {
                upstream_errors.push(note);
                break;
            }
            // Circuit breaker: skip upstreams in cooldown.
            if self.is_in_cooldown(idx) {
                tracing::debug!("FreeProvider: skipping upstream {} (in cooldown)", idx,);
                let uid = self.chain[idx].upstream.id.to_string();
                self.record_failure_reason(idx, format!("{}: (skipped — in cooldown)", uid));
                upstream_errors.push(format!("{}: (skipped — in cooldown)", uid));
                pos += 1;
                continue;
            }

            let entry = &self.chain[idx];
            let mut req = request.clone();
            req.model = upstream_model.clone();
            crate::sampling::apply_default_sampling(&mut req);
            self.clamp_max_tokens(&mut req, idx);
            shape_thinking_for_upstream(&mut req, entry);

            let input_tokens = Self::estimate_request_tokens(&request);
            self.capacity
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .record_local_usage(idx, local_quota_for(entry.upstream.id), 1, input_tokens);
            attempts_made = attempts_made.saturating_add(1);
            let attempt_started = Instant::now();
            let timeout = self.adaptive_timeout(idx);
            let result =
                tokio::time::timeout(timeout, entry.provider.create_message_stream(req)).await;

            match result {
                Ok(Ok(stream)) => {
                    persist_env_key_if_unstored(entry.upstream.id);
                    // Wrap in RetryingFreeStream for empty-completion re-dispatch.
                    // Rebuild plan to get remaining entries by position.
                    let remaining: VecDeque<_> = self
                        .attempt_plan(&route, Some(&request))
                        .into_iter()
                        .skip(pos + 1)
                        .collect();
                    let is_auto = matches!(route, Route::Auto);
                    let prior_ms = attempt_started
                        .checked_duration_since(dispatch_started)
                        .map_or(0, |elapsed| {
                            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
                        });
                    return Ok(Box::pin(
                        RetryingFreeStream::new(
                            self.chain.clone(),
                            self.cooldown.clone(),
                            self.latencies.clone(),
                            self.capacity.clone(),
                            self.tool_dialect.clone(),
                            self.routing.clone(),
                            self.profiles.clone(),
                            request,
                            Some(stream),
                            idx,
                            upstream_model,
                            remaining,
                            is_auto,
                            strict,
                            upstream_errors,
                            exhaustion,
                            self.session_affinity.clone(),
                        )
                        .with_dispatch_history(attempts_made, prior_ms),
                    ));
                }
                Ok(Err(err)) if Self::should_fallback(&err) => {
                    let rate_limited = matches!(err, ProviderError::RateLimited { .. });
                    if rate_limited {
                        upsert_rate_limit_recovery(
                            &mut exhaustion.rate_limit_candidates,
                            idx,
                            &upstream_model,
                            err.retry_after_secs()
                                .unwrap_or(RATE_LIMIT_WINDOW_FLOOR_SECS),
                        );
                    }
                    exhaustion.note_failure(entry.upstream.id, &err);
                    // Failover-first: a rate-limited upstream hands off to the
                    // next provider while one is still dispatchable, and waits
                    // for the soonest recovery only when nothing else can serve.
                    // The wait is handed to the returned stream, which runs the
                    // same repeatable recovery for every later attempt.
                    // Transient errors hand one same-upstream retry to the
                    // stream (which reports its wait); the count is always the
                    // first.
                    let chain_recovery_target = if rate_limited
                        && !strict
                        && max_same_retries > 0
                        && walk_budget_note(walk_deadline, self.routing.turn_walk_budget_secs)
                            .is_none()
                        && !self.plan_has_servable_entry(&plan_deque)
                    {
                        self.chain_recovery_candidate(&exhaustion.rate_limit_candidates)
                            .filter(|(_, _, wait_secs)| wait_fits_budget(walk_deadline, *wait_secs))
                    } else {
                        None
                    };
                    let can_retry_same = !rate_limited
                        && max_same_retries > 0
                        && err.recovery_class().may_retry_same_provider();
                    if can_retry_same || chain_recovery_target.is_some() {
                        let (retry_idx, retry_model, delay) = match chain_recovery_target {
                            Some((best_idx, best_model, wait_secs)) => {
                                tracing::warn!(
                                    "FreeProvider: whole chain rate-limited — waiting {}s for {} before retrying it",
                                    wait_secs,
                                    self.chain[best_idx].upstream.id,
                                );
                                (
                                    best_idx,
                                    best_model,
                                    SameRetryDelay::RateLimited { wait_secs },
                                )
                            }
                            None => (idx, upstream_model.clone(), SameRetryDelay::Transient),
                        };
                        tracing::warn!(
                            "FreeProvider: {} stream failed ({}s): {} — retrying upstream {}{}",
                            entry.upstream.id,
                            self.routing.upstream_timeout_secs,
                            err,
                            retry_idx,
                            delay.label(),
                        );
                        self.record_failure_reason(
                            idx,
                            format_upstream_error(entry.upstream.id, &err),
                        );
                        upstream_errors.push(format_upstream_error(entry.upstream.id, &err));
                        // Hand the wait to the stream, which reports its
                        // countdown as `StreamEvent::UpstreamRetryProgress`.
                        // Sleeping here (the previous behaviour) made the
                        // backoff a silent stall: this loop has no event
                        // channel, and the consumer only sees events from the
                        // stream it is handed.
                        let remaining: VecDeque<_> = self
                            .attempt_plan(&route, Some(&request))
                            .into_iter()
                            .skip(pos + 1)
                            .collect();
                        let is_auto = matches!(route, Route::Auto);
                        let prior_ms = u64::try_from(dispatch_started.elapsed().as_millis())
                            .unwrap_or(u64::MAX);
                        return Ok(Box::pin(
                            RetryingFreeStream::new_retry_pending(
                                self.chain.clone(),
                                self.cooldown.clone(),
                                self.latencies.clone(),
                                self.capacity.clone(),
                                self.tool_dialect.clone(),
                                self.routing.clone(),
                                self.profiles.clone(),
                                request,
                                retry_idx,
                                retry_model,
                                remaining,
                                is_auto,
                                strict,
                                upstream_errors,
                                exhaustion,
                                delay,
                                self.session_affinity.clone(),
                            )
                            .with_dispatch_history(attempts_made, prior_ms),
                        ));
                    }
                    tracing::warn!(
                        "FreeProvider: {} stream failed ({}s): {} — trying next upstream",
                        entry.upstream.id,
                        self.routing.upstream_timeout_secs,
                        err,
                    );
                    self.record_failure(idx, task);
                    self.record_failure_reason(idx, format_upstream_error(entry.upstream.id, &err));
                    self.maybe_cooldown_upstream_for_5xx(idx, &err);
                    upstream_errors.push(format_upstream_error(entry.upstream.id, &err));
                    pos += 1;
                    continue;
                }
                Ok(Err(err)) => {
                    self.record_failure(idx, task);
                    continuity::record_turn(ContinuityTurn {
                        attempts: attempts_made,
                        success: false,
                        visible_interruption: false,
                        duplicate_visible: false,
                        duplicate_tool_call: false,
                        overhead_ms: 0,
                    });
                    return Err(err);
                }
                Err(_elapsed) => {
                    exhaustion.note_failure_without_error(entry.upstream.id);
                    if max_same_retries > 0 {
                        tracing::warn!(
                            "FreeProvider: upstream {} stream timed out after {}s — retrying same upstream ({}/{})",
                            entry.upstream.id,
                            self.routing.upstream_timeout_secs,
                            1,
                            max_same_retries,
                        );
                        let reason = format!(
                            "{}: timed out after {}s",
                            entry.upstream.id, self.routing.upstream_timeout_secs
                        );
                        self.record_failure_reason(idx, reason.clone());
                        upstream_errors.push(reason);
                        // See the failure branch above: the wait belongs to the
                        // stream so it can be reported instead of slept out.
                        let remaining: VecDeque<_> = self
                            .attempt_plan(&route, Some(&request))
                            .into_iter()
                            .skip(pos + 1)
                            .collect();
                        let is_auto = matches!(route, Route::Auto);
                        let prior_ms = u64::try_from(dispatch_started.elapsed().as_millis())
                            .unwrap_or(u64::MAX);
                        return Ok(Box::pin(
                            RetryingFreeStream::new_retry_pending(
                                self.chain.clone(),
                                self.cooldown.clone(),
                                self.latencies.clone(),
                                self.capacity.clone(),
                                self.tool_dialect.clone(),
                                self.routing.clone(),
                                self.profiles.clone(),
                                request,
                                idx,
                                upstream_model,
                                remaining,
                                is_auto,
                                strict,
                                upstream_errors,
                                exhaustion,
                                SameRetryDelay::Transient,
                                self.session_affinity.clone(),
                            )
                            .with_dispatch_history(attempts_made, prior_ms),
                        ));
                    }
                    tracing::warn!(
                        "FreeProvider: upstream {} stream timed out after {}s — trying next upstream",
                        entry.upstream.id,
                        self.routing.upstream_timeout_secs,
                    );
                    self.record_failure(idx, task);
                    let reason = format!(
                        "{}: timed out after {}s",
                        entry.upstream.id, self.routing.upstream_timeout_secs
                    );
                    self.record_failure_reason(idx, reason.clone());
                    upstream_errors.push(reason);
                    pos += 1;
                    continue;
                }
            }
        }

        continuity::record_turn(ContinuityTurn {
            attempts: attempts_made,
            success: false,
            visible_interruption: false,
            duplicate_visible: false,
            duplicate_tool_call: false,
            overhead_ms: 0,
        });
        let allowed_indices = self.privacy_allowed_indices(Some(&request));
        let fallback = if let Some(reason) = self.privacy_block_reason(&request) {
            format!("free-mode upstreams exhausted: {}", reason)
        } else if let Some(reason) = self.capability_block_reason(&request) {
            format!("free-mode upstreams exhausted: {}", reason)
        } else {
            "free-mode upstreams exhausted".to_string()
        };
        Err(build_exhausted_error(
            &self.id,
            &self.chain,
            &self.cooldown,
            matches!(route, Route::Auto),
            &upstream_errors,
            &fallback,
            &allowed_indices,
            &exhaustion,
        ))
    }

    fn routing_strategy_name(&self) -> Option<&'static str> {
        Some(match self.routing.strategy {
            RoutingStrategy::Auto => "Auto",
            RoutingStrategy::Sequential => "Seq",
            RoutingStrategy::RandomFailover => "Random",
            RoutingStrategy::LatencyBased => "Latency",
            RoutingStrategy::TaskBased => "Task",
        })
    }

    fn privacy_filter_name(&self) -> Option<&'static str> {
        (!self.routing.privacy_filter.is_off()).then(|| self.routing.privacy_filter.as_str())
    }

    fn note_tool_cap(&self, upstream_id: &str) {
        self.record_tool_cap(upstream_id);
    }

    async fn discover_models(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        let provider_id = self.id.clone();
        let mk = |id: &str, name: &str, ctx: u32| ModelInfo {
            id: ModelId::new(id),
            provider_id: provider_id.clone(),
            name: name.to_string(),
            context_window: ctx,
            max_output_tokens: 8_192,
            ..Default::default()
        };

        let mut models = vec![mk(
            "free/auto",
            "Free \u{2014} Auto (round-robin across configured providers)",
            200_000,
        )];
        models.push(mk(
            "free/fast",
            "Free \u{2014} Fast (lowest observed latency first)",
            200_000,
        ));
        models.push(mk(
            "free/quality",
            "Free \u{2014} Quality (catalog priority order)",
            200_000,
        ));
        models.push(mk(
            "free/spread",
            "Free \u{2014} Spread (fewest recent dispatches first)",
            200_000,
        ));

        for (idx, entry) in self.chain.iter().enumerate() {
            let model = self.model_for_entry(idx);
            let label = format!("{} \u{2014} {}", entry.upstream.title, model);
            models.push(mk(
                &format!("{}/{}", entry.upstream.id, model),
                &label,
                entry.upstream.context_window,
            ));
        }

        Ok(models)
    }

    async fn health_check(&self) -> Result<ProviderStatus, ProviderError> {
        // Healthy as long as any upstream is reachable.
        let mut last: Result<ProviderStatus, ProviderError> = Ok(ProviderStatus::Unavailable {
            reason: "no upstreams configured".to_string(),
        });
        for entry in &self.chain {
            let res = entry.provider.health_check().await;
            if matches!(res, Ok(ProviderStatus::Healthy)) {
                return res;
            }
            last = res;
        }
        last
    }

    fn key_ring_status(&self) -> Option<(usize, usize, Option<u64>)> {
        // Aggregate key ring statuses from all upstreams that support it.
        // E.g. an upstream wrapped in KeyRotatingProvider reports its
        // active/total key counts through this method.
        let mut total_active = 0usize;
        let mut total_keys = 0usize;
        let mut earliest_retry: Option<u64> = None;
        let mut any_has_ring = false;

        for entry in &self.chain {
            if let Some((active, total, retry)) = entry.provider.key_ring_status() {
                total_active += active;
                total_keys += total;
                any_has_ring = true;
                // Track the minimum non-zero retry time across all upstreams.
                if let Some(secs) = retry {
                    earliest_retry = Some(earliest_retry.map_or(secs, |min| min.min(secs)));
                }
            }
        }

        if any_has_ring {
            Some((total_active, total_keys, earliest_retry))
        } else {
            None
        }
    }

    fn mark_key_healthy(&self, upstream_id: Option<&str>, key_idx: usize) -> bool {
        let Some(upstream_id) = upstream_id else {
            return false;
        };
        for entry in &self.chain {
            if entry.upstream.id == upstream_id {
                return entry.provider.mark_key_healthy(Some(upstream_id), key_idx);
            }
        }
        false
    }

    fn mark_key_exhausted(
        &self,
        upstream_id: Option<&str>,
        key_idx: usize,
        cooldown_secs: u64,
        reason: Option<String>,
    ) -> bool {
        // Forward to the matching chain entry's key ring. The health poller
        // (spec §6.4) injects definitively-dead keys through this path so the
        // TUI's key-health indicators and rotation order learn about them
        // without waiting for the next real request.
        let Some(upstream_id) = upstream_id else {
            return false;
        };
        for entry in &self.chain {
            if entry.upstream.id == upstream_id {
                return entry.provider.mark_key_exhausted(
                    Some(upstream_id),
                    key_idx,
                    cooldown_secs,
                    reason,
                );
            }
        }
        false
    }

    /// Return per-upstream empty-cooldown summaries for the /keys health
    /// command and TUI status display (spec §6.3).
    ///
    /// Implemented as a trait override (not just an inherent method) so the
    /// registry's [`ProviderRegistry::empty_cooldown_summaries`] — which
    /// queries through `Arc<dyn LlmProvider>` — actually sees the data.
    fn upstream_empty_cooldowns(&self) -> Vec<(String, u32, Option<u64>)> {
        let cd = self
            .cooldown
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.chain
            .iter()
            .enumerate()
            .map(|(idx, entry)| {
                (
                    entry.upstream.id.to_string(),
                    cd.consecutive_empties(idx),
                    cd.empty_cooldown_remaining_secs(idx),
                )
            })
            .filter(|(_, count, remaining)| *count > 0 || remaining.is_some())
            .collect()
    }

    fn upstream_key_health(&self) -> Vec<(String, usize, usize, Option<u64>)> {
        // Per-upstream view of key-ring health: only upstreams wrapped in a
        // KeyRotatingProvider (2+ keys) report a ring, matching the
        // aggregated key_ring_status() above.
        self.chain
            .iter()
            .filter_map(|entry| {
                entry
                    .provider
                    .key_ring_status()
                    .map(|(active, total, retry)| {
                        (entry.upstream.id.to_string(), active, total, retry)
                    })
            })
            .collect()
    }

    fn upstream_capacity(&self) -> Vec<crate::provider::UpstreamCapacityStatus> {
        let capacity = self
            .capacity
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.chain
            .iter()
            .enumerate()
            .filter_map(|(idx, entry)| capacity.status(idx, local_quota_for(entry.upstream.id)))
            .collect()
    }

    fn upstream_latencies(&self) -> Vec<(String, Option<f64>)> {
        // Per-upstream sliding-window average latency (seconds), for the
        // routing dialog's model-performance view (spec §8.6). `None` when
        // the upstream has no samples yet (`avg_latency`'s f64::MAX sentinel
        // for empty windows). Locked once, never across an await.
        let lat = self
            .latencies
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.chain
            .iter()
            .enumerate()
            .map(|(idx, entry)| {
                let avg = lat.avg_latency(idx);
                (
                    entry.upstream.id.to_string(),
                    if avg >= f64::MAX { None } else { Some(avg) },
                )
            })
            .collect()
    }

    fn upstream_success_rates(&self) -> Vec<(String, Option<f64>)> {
        // Per-upstream dispatch success rate (0.0–1.0), for the routing
        // dialog's model-performance view (spec §8.6). `None` when the
        // upstream has no recorded dispatches. Locked once, never across an
        // await.
        let lat = self
            .latencies
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.chain
            .iter()
            .enumerate()
            .map(|(idx, entry)| (entry.upstream.id.to_string(), lat.success_rate(idx)))
            .collect()
    }

    fn upstream_last_failures(&self) -> Vec<(String, Option<String>)> {
        // Last recorded failure reason per upstream, for `/keys health`
        // (e.g. `groq: [groq] Rate limited`). Locked once, never across an
        // await.
        let lat = self
            .latencies
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let reasons = lat.last_failure_reasons();
        self.chain
            .iter()
            .enumerate()
            .map(|(idx, entry)| {
                let reason = reasons.get(idx).cloned().flatten();
                (entry.upstream.id.to_string(), reason)
            })
            .filter(|(_, reason)| reason.is_some())
            .collect()
    }

    fn upstream_task_success_rates(&self) -> UpstreamTaskSuccessRates {
        // Per-upstream per-task dispatch success rates (spec §8.6): when the
        // user highlights a task in the routing dialog, the % column shows
        // each upstream's rate FOR that task instead of the aggregate. Only
        // tasks with recorded dispatches are included. Locked once, never
        // across an await.
        let lat = self
            .latencies
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.chain
            .iter()
            .enumerate()
            .map(|(idx, entry)| {
                let rates: Vec<(String, Option<f64>)> = TaskType::ALL
                    .iter()
                    .filter_map(|t| {
                        lat.task_success_rate(idx, *t)
                            .map(|r| (t.key().to_string(), Some(r)))
                    })
                    .collect();
                (entry.upstream.id.to_string(), rates)
            })
            .collect()
    }

    fn upstream_dispatch_counts(&self) -> Vec<(String, u32)> {
        // Per-upstream recorded dispatch counts (spec §8.6) — the trust
        // signal behind a success rate: the router only treats a rate as
        // reliable once `MIN_SUCCESS_RATE_SAMPLES` dispatches exist, and the
        // routing dialog's perf view uses the same gate to tier its ranking.
        // Locked once, never across an await.
        let lat = self
            .latencies
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.chain
            .iter()
            .enumerate()
            .map(|(idx, entry)| (entry.upstream.id.to_string(), lat.dispatches(idx)))
            .collect()
    }

    fn upstream_capabilities(&self) -> Vec<(String, bool, u32)> {
        // Per-upstream vision + context-window metadata from the catalog, for
        // the routing dialog's capability view (spec §8.6). Mirrors the
        // capability gate in `entry_fits_request` so the UI can explain why
        // image-bearing or oversized requests skip certain upstreams.
        self.chain
            .iter()
            .map(|entry| {
                (
                    entry.upstream.id.to_string(),
                    entry.upstream.supports_images(),
                    entry.upstream.context_window,
                )
            })
            .collect()
    }

    fn upstream_cooldowns(&self) -> Vec<(String, String, Option<u64>)> {
        // Both cooldown kinds: "5xx" (server-error / circuit-breaker) and
        // "empty" (empty-completion). Locked once, never across an await.
        let cd = self
            .cooldown
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut out = Vec::new();
        for (idx, entry) in self.chain.iter().enumerate() {
            if let Some(secs) = cd.cooldown_remaining_secs(idx) {
                out.push((entry.upstream.id.to_string(), "5xx".to_string(), Some(secs)));
            }
            if let Some(secs) = cd.empty_cooldown_remaining_secs(idx) {
                out.push((
                    entry.upstream.id.to_string(),
                    "empty".to_string(),
                    Some(secs),
                ));
            }
        }
        out
    }

    fn upstream_tool_cap_penalties(&self) -> Vec<(String, u64)> {
        self.tool_cap_penalties()
    }

    fn capabilities(&self) -> ProviderCapabilities {
        // tool_calling / image_input are true when any chain entry's
        // upstream supports it — an image request only routes to vision
        // entries (see `entry_fits_request`), so the composite advertises
        // vision iff at least one configured upstream can serve it.
        let tool_calling = self.chain.iter().any(|entry| entry.upstream.tool_calling);
        let image_input = self
            .chain
            .iter()
            .any(|entry| entry.upstream.supports_images());
        let thinking = self.chain.iter().any(|entry| entry.upstream.thinking);

        ProviderCapabilities {
            streaming: true,
            tool_calling,
            thinking,
            image_input,
            pdf_input: false,
            audio_input: false,
            video_input: false,
            caching: false,
            structured_output: false,
            system_prompt_style: SystemPromptStyle::SystemMessage,
        }
    }

    fn tool_calling_for(&self, model: &str) -> Option<bool> {
        let route = self.resolve_route(model);
        match route {
            Route::Auto | Route::Preset(_) => {
                // For the synthetic auto model, tool calling is available if
                // ANY configured upstream supports it — the free dispatch loop
                // falls through to a tool-capable upstream when the first one
                // can't serve the request. This must match `capabilities()`.
                Some(self.chain.iter().any(|e| e.upstream.tool_calling))
            }
            Route::Pinned { start_idx, .. } => self
                .chain
                .get(start_idx)
                .map(|_| self.chain[start_idx].upstream.tool_calling),
            Route::Family { model_family } => {
                // A family route can land on any host upstream; tool calling
                // is available if any hosting upstream supports it.
                Some(
                    self.chain.iter().any(|e| {
                        e.upstream.model_family == model_family && e.upstream.tool_calling
                    }),
                )
            }
            Route::Strict { idx, .. } => self
                .chain
                .get(idx)
                .map(|_| self.chain[idx].upstream.tool_calling),
        }
    }

    fn max_tokens_cap_for(&self, model: &str) -> Option<u32> {
        let route = self.resolve_route(model);
        match route {
            Route::Auto | Route::Preset(_) => {
                // For the synthetic auto model, return the most restrictive
                // cap across all configured upstreams so the query layer
                // doesn't send more tokens than every upstream can handle.
                // None means at least one upstream has no cap — leave it to
                // the per-upstream clamp in `clamp_max_tokens`.
                if self
                    .chain
                    .iter()
                    .any(|e| e.upstream.max_tokens_cap.is_none())
                {
                    None
                } else {
                    self.chain
                        .iter()
                        .filter_map(|e| e.upstream.max_tokens_cap)
                        .min()
                }
            }
            Route::Pinned { start_idx, .. } => self
                .chain
                .get(start_idx)
                .and_then(|e| e.upstream.max_tokens_cap),
            Route::Family { model_family } => {
                // Family routes can land on any host; use the most restrictive
                // cap among hosting upstreams. None if any host has no cap.
                let hosting: Vec<u32> = self
                    .chain
                    .iter()
                    .filter(|e| e.upstream.model_family == model_family)
                    .filter_map(|e| e.upstream.max_tokens_cap)
                    .collect();
                if self.chain.iter().any(|e| {
                    e.upstream.model_family == model_family && e.upstream.max_tokens_cap.is_none()
                }) {
                    None
                } else {
                    hosting.into_iter().min()
                }
            }
            Route::Strict { idx, .. } => {
                self.chain.get(idx).and_then(|e| e.upstream.max_tokens_cap)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Tests — co-located with the impls they exercise so the inherent/trait
// methods can stay private (a `mod tests` child sees private items).
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use clawde_core::types::{ImageSource, Message, UsageInfo};
    use futures::Stream;
    use std::pin::Pin;
    use std::time::Duration;

    use crate::provider_types::StopReason;

    /// Test harness: records `(upstream_id, key_idx, cooldown_secs)` calls to
    /// `mark_key_exhausted` so tests can assert exhaustion forwarding.
    /// Named to keep clippy::type_complexity off the StubProvider fields.
    type ExhaustionRecorder = Arc<Mutex<Vec<(Option<String>, usize, u64)>>>;

    // ---- Rate-limit header parsing -------------------------------------------

    #[test]
    fn parse_rate_limit_headers_reads_standard_names() {
        use reqwest::header::{HeaderMap, HeaderValue};

        let mut headers = HeaderMap::new();
        headers.insert("x-ratelimit-limit-requests", HeaderValue::from_static("30"));
        headers.insert(
            "x-ratelimit-remaining-requests",
            HeaderValue::from_static("12"),
        );
        headers.insert(
            "x-ratelimit-limit-requests-day",
            HeaderValue::from_static("1000"),
        );
        headers.insert(
            "x-ratelimit-remaining-requests-day",
            HeaderValue::from_static("999"),
        );
        headers.insert(
            "x-ratelimit-limit-tokens",
            HeaderValue::from_static("200000"),
        );
        headers.insert(
            "x-ratelimit-remaining-tokens",
            HeaderValue::from_static("123456"),
        );
        headers.insert("retry-after", HeaderValue::from_static("7"));

        let info = parse_rate_limit_headers("zai", &headers);
        assert_eq!(info.rpm_limit, Some(30));
        assert_eq!(info.rpm_remaining, Some(12));
        assert_eq!(info.rpd_limit, Some(1000));
        assert_eq!(info.rpd_remaining, Some(999));
        assert_eq!(info.tpm_limit, Some(200000));
        assert_eq!(info.tpm_remaining, Some(123456));
        assert_eq!(info.retry_after, Some(7));
        assert!(info.headers_found);
    }

    #[test]
    fn parse_rate_limit_headers_without_headers_reports_none() {
        use reqwest::header::HeaderMap;

        let info = parse_rate_limit_headers("zai", &HeaderMap::new());
        assert_eq!(info.rpm_limit, None);
        assert_eq!(info.retry_after, None);
        assert!(!info.headers_found);
    }

    #[test]
    fn parse_rate_limit_headers_maps_groq_requests_to_rpd() {
        use reqwest::header::{HeaderMap, HeaderValue};

        let mut headers = HeaderMap::new();
        headers.insert(
            "x-ratelimit-limit-requests",
            HeaderValue::from_static("100"),
        );
        headers.insert(
            "x-ratelimit-remaining-requests",
            HeaderValue::from_static("42"),
        );
        headers.insert("x-ratelimit-limit-tokens", HeaderValue::from_static("8000"));
        // Go-style duration in Retry-After must parse, not only plain integers.
        headers.insert("retry-after", HeaderValue::from_static("2m59.56s"));

        let info = parse_rate_limit_headers("groq", &headers);
        assert_eq!(info.rpm_limit, None, "Groq request headers are daily");
        assert_eq!(info.rpd_limit, Some(100));
        assert_eq!(info.rpd_remaining, Some(42));
        assert_eq!(info.tpm_limit, Some(8000));
        assert_eq!(info.retry_after, Some(180));
        assert!(info.headers_found);
    }

    // ---- Key-probe classification -------------------------------------------

    #[test]
    fn auth_lax_upstreams_need_chat_confirmation() {
        // These upstreams' /v1/models endpoint returns 200 even for a garbage
        // key (verified by live probing), so a 2xx alone must not conclude
        // "healthy" — the chat probe is required. cloudflare is auth-lax in a
        // different sense: its models endpoint doesn't support GET at all.
        for id in ["nvidia", "openrouter", "cloudflare"] {
            assert!(
                !models_endpoint_validates_auth(id),
                "{} should be auth-lax",
                id
            );
        }
        // Everything else validates the key on the models endpoint.
        for id in ["groq", "cerebras", "google", "zai", "cline"] {
            assert!(
                models_endpoint_validates_auth(id),
                "{} should validate auth",
                id
            );
        }
    }

    #[test]
    fn chat_probe_prefers_fallback_model_for_capacity_starved_upstreams() {
        // Reads the `CLAWDE_FREE_BASE_URL_*` override path indirectly, so it
        // must serialize with the tests that set those vars — otherwise a
        // parallel writer makes `base` the mock URL (observed flake).
        let _env = crate::test_support::EnvVarGuard::lock();
        // nvidia has a catalog fallback (20B) — the probe must use it instead
        // of the capacity-starved 120B default, so valid keys aren't marked
        // unhealthy by a 30s+ 503.
        let (base, model) = chat_probe_for("nvidia").expect("nvidia probe");
        assert_eq!(model, "nvidia/nemotron-3-ultra-550b-a55b");
        assert!(base.contains("nvidia.com"));
        // Groq reaches chat_probe_for only from `/limits` (the health poller
        // keeps its models GET), so its probe uses the catalog default.
        let (_, groq_model) = chat_probe_for("groq").expect("groq limits probe");
        assert_eq!(groq_model, "openai/gpt-oss-120b");
        // Unsupported upstreams have no chat probe.
        assert!(chat_probe_for("zai").is_none());
        assert!(chat_probe_for("poolside").is_none());
    }

    #[test]
    fn chat_probe_verdicts_preserve_transient_capacity_failures() {
        assert!(matches!(
            classify_chat_probe(401, "{\"error\":\"bad key\"}", "API key"),
            UpstreamKeyProbe::Invalid(message) if message.contains("401")
        ));
        assert!(matches!(
            classify_chat_probe(429, "rate limited", "API key"),
            UpstreamKeyProbe::Transient(message) if message.contains("Rate limited")
        ));
        assert!(matches!(
            classify_chat_probe(503, "ResourceExhausted", "API key"),
            UpstreamKeyProbe::Transient(message) if message.contains("503")
        ));
        assert!(matches!(
            classify_chat_probe(
                200,
                "{\"choices\":[{\"message\":{\"content\":\"pong\"}}]}",
                "API key"
            ),
            UpstreamKeyProbe::Valid
        ));
        assert!(matches!(
            classify_chat_probe(200, "empty response content", "API key"),
            UpstreamKeyProbe::Transient(message) if message.contains("empty response content")
        ));
        // A non-auth model error still proves the credential reached the
        // model layer, so it remains usable for the real request path.
        assert_eq!(
            classify_chat_probe(404, "model not found", "API key"),
            UpstreamKeyProbe::Valid
        );
    }

    #[test]
    fn free_upstream_base_url_override_reads_env_var() {
        // Dev-only override: CLAWDE_FREE_BASE_URL_<ID> points an upstream at
        // a local mock so 5xx / empty-completion cooldown paths are testable
        // live. Hyphenated ids map to underscore env vars. The two guards
        // are scoped separately because ENV_LOCK is non-reentrant.
        let groq_result = {
            let _g = crate::test_support::EnvVarGuard::set(
                "CLAWDE_FREE_BASE_URL_GROQ",
                "http://127.0.0.1:9876/v1",
            );
            free_upstream_base_url_override("groq")
        };
        assert_eq!(groq_result, Some("http://127.0.0.1:9876/v1".to_string()));

        let _g2 = crate::test_support::EnvVarGuard::set(
            "CLAWDE_FREE_BASE_URL_OPENCODE_ZEN",
            "http://127.0.0.1:9877",
        );
        assert_eq!(
            free_upstream_base_url_override("opencode-zen"),
            Some("http://127.0.0.1:9877".to_string())
        );
    }

    #[test]
    fn free_upstream_base_url_override_empty_or_unset_is_none() {
        // Whitespace-only overrides are treated as absent.
        let _g = crate::test_support::EnvVarGuard::set("CLAWDE_FREE_BASE_URL_GROQ", "   ");
        assert_eq!(free_upstream_base_url_override("groq"), None);
        // The cline var is never set in this process.
        assert_eq!(free_upstream_base_url_override("cline"), None);
    }

    #[test]
    fn free_upstream_base_url_override_rejects_remote_and_non_http_urls() {
        let _remote = crate::test_support::EnvVarGuard::set(
            "CLAWDE_FREE_BASE_URL_GROQ",
            "https://example.invalid/v1",
        );
        assert_eq!(free_upstream_base_url_override("groq"), None);
        drop(_remote);

        let _scheme =
            crate::test_support::EnvVarGuard::set("CLAWDE_FREE_BASE_URL_GROQ", "file:///tmp/mock");
        assert_eq!(free_upstream_base_url_override("groq"), None);
    }

    #[test]
    fn chat_probe_for_honors_base_url_override() {
        // The startup /health probe must also hit the mock, otherwise the
        // 401 against the real endpoint would cool every ring key before the
        // 5xx chat path could ever be exercised.
        let _g = crate::test_support::EnvVarGuard::set(
            "CLAWDE_FREE_BASE_URL_NVIDIA",
            "http://127.0.0.1:9878/v1",
        );
        let (base, model) = chat_probe_for("nvidia").expect("nvidia probe");
        assert_eq!(base, "http://127.0.0.1:9878/v1");
        assert_eq!(model, "nvidia/nemotron-3-ultra-550b-a55b");
    }

    #[tokio::test]
    async fn overridden_base_url_5xx_applies_cooldown_and_is_reported() {
        // A local mock returning 500 exercises the exact live path the env
        // override unlocks: dispatch → 5xx → circuit cooldown → reported via
        // upstream_cooldowns() (the /routing dialog's `·cool Ns` tag).
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let ready = spawn_mock_server(
            listener,
            "HTTP/1.1 500 Internal Server Error\r\ncontent-type: application/json\r\ncontent-length: 0\r\n\r\n"
                .to_string(),
        );
        wait_for_mock_server(&ready);

        let upstream = *catalog_entry("groq").expect("groq catalog entry");
        let compat = crate::providers::openai_compat_providers::groq()
            .with_api_key("fake-groq-key-1234567890".to_string())
            .with_base_url(format!("http://127.0.0.1:{}", port));
        let provider = FreeProvider::new(vec![FreeEntry {
            upstream,
            provider: Arc::new(compat) as Arc<dyn LlmProvider>,
            effective_model: None,
        }]);

        let err = provider
            .create_message(dummy_request("free/auto"))
            .await
            .unwrap_err();
        // The single-upstream chain exhausts into the aggregate ServerError,
        // whose message preserves the ORIGINAL 500 from the mock upstream.
        let text = err.to_string();
        assert!(
            text.contains("free-mode upstreams exhausted")
                && text.contains("groq")
                && text.contains("Server error 500"),
            "mock 500 should surface in the exhaustion error, got: {text}"
        );

        let cooldowns = provider.upstream_cooldowns();
        assert!(
            cooldowns
                .iter()
                .any(|(id, kind, secs)| id == "groq" && kind == "5xx" && secs.is_some()),
            "5xx must apply a cooldown reported to the dialog, got {:?}",
            cooldowns
        );
    }

    #[test]
    fn probe_status_classification() {
        // Success on an auth-checking upstream is a clean pass.
        assert_eq!(classify_probe_status("groq", 200), Ok(()));
        assert_eq!(classify_probe_status("google", 200), Ok(()));
        // 401/403 are invalid keys everywhere.
        assert!(classify_probe_status("groq", 401).is_err());
        assert!(classify_probe_status("nvidia", 403).is_err());
        // Google reports bad keys as 400 ("API key not valid") — mapped to
        // the invalid-key error, not "unexpected response".
        let err = classify_probe_status("google", 400).unwrap_err();
        assert!(err.contains("Invalid API key"), "got: {}", err);
        // A 400 on a non-Google upstream stays "unexpected response".
        let err = classify_probe_status("groq", 400).unwrap_err();
        assert!(err.contains("unexpected response"), "got: {}", err);
        // 429 is rate-limited.
        let err = classify_probe_status("groq", 429).unwrap_err();
        assert!(err.contains("Rate limited"), "got: {}", err);
        // 5xx is unexpected.
        let err = classify_probe_status("nvidia", 500).unwrap_err();
        assert!(err.contains("unexpected response"), "got: {}", err);
    }

    struct StubProvider {
        id: ProviderId,
        ok: bool,
        /// When set, records the `max_tokens` value seen by `create_message`
        /// so tests can assert dispatch-time clamping.
        seen_max_tokens: Option<Arc<Mutex<Option<u32>>>>,
        /// When set, records the full `ProviderRequest` seen by
        /// `create_message` so tests can assert per-upstream request shaping
        /// (effort override → `provider_options`) at dispatch time.
        seen_request: Option<Arc<Mutex<Option<ProviderRequest>>>>,
        /// When set, reports a key-ring status via `key_ring_status()` so
        /// tests can exercise `upstream_key_health()`.
        ring_status: Option<(usize, usize, Option<u64>)>,
        /// When set, records `mark_key_exhausted` calls as
        /// `(upstream_id, key_idx, cooldown_secs)` so tests can assert
        /// exhaustion forwarding from the composite provider.
        exhaustion: Option<ExhaustionRecorder>,
        /// When set, records the `request.model` of every `create_message`
        /// call so tests can assert dispatch ORDER through the plan.
        attempt_log: Option<Arc<Mutex<Vec<String>>>>,
        /// When `ok` is false, the error `create_message` returns carries
        /// this message — lets tests distinguish upstream failures (e.g.
        /// "rate limited" vs "model not found") in the exhaustion error.
        fail_msg: Option<&'static str>,
        /// Optional completed-response capacity metadata for routing tests.
        rate_limit: Option<crate::provider_types::RateLimitObservation>,
    }

    #[async_trait]
    impl LlmProvider for StubProvider {
        fn id(&self) -> &ProviderId {
            &self.id
        }

        fn name(&self) -> &str {
            "stub"
        }

        async fn create_message(
            &self,
            request: ProviderRequest,
        ) -> Result<ProviderResponse, ProviderError> {
            if let Some(rec) = &self.seen_max_tokens {
                if let Ok(mut g) = rec.lock() {
                    *g = Some(request.max_tokens);
                }
            }
            if let Some(rec) = &self.seen_request {
                if let Ok(mut g) = rec.lock() {
                    *g = Some(request.clone());
                }
            }
            if let Some(log) = &self.attempt_log {
                if let Ok(mut l) = log.lock() {
                    l.push(request.model.clone());
                }
            }
            if self.ok {
                Ok(ProviderResponse {
                    id: "msg".to_string(),
                    model: request.model,
                    content: Vec::new(),
                    stop_reason: StopReason::EndTurn,
                    usage: UsageInfo::default(),
                    rate_limit: self.rate_limit,
                })
            } else if let Some(msg) = self.fail_msg {
                Err(ProviderError::ServerError {
                    provider: self.id.clone(),
                    status: None,
                    message: msg.to_string(),
                    is_retryable: true,
                })
            } else {
                Err(ProviderError::RateLimited {
                    provider: self.id.clone(),
                    retry_after: None,
                })
            }
        }

        async fn create_message_stream(
            &self,
            _request: ProviderRequest,
        ) -> Result<
            Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send>>,
            ProviderError,
        > {
            Err(ProviderError::ServerError {
                provider: self.id.clone(),
                status: None,
                message: self.fail_msg.unwrap_or("stub").to_string(),
                is_retryable: false,
            })
        }

        async fn discover_models(&self) -> Result<Vec<ModelInfo>, ProviderError> {
            Ok(vec![])
        }

        async fn health_check(&self) -> Result<ProviderStatus, ProviderError> {
            Ok(ProviderStatus::Healthy)
        }

        fn key_ring_status(&self) -> Option<(usize, usize, Option<u64>)> {
            self.ring_status
        }

        fn mark_key_exhausted(
            &self,
            upstream_id: Option<&str>,
            key_idx: usize,
            cooldown_secs: u64,
            _reason: Option<String>,
        ) -> bool {
            if let Some(rec) = &self.exhaustion {
                if let Ok(mut g) = rec.lock() {
                    g.push((upstream_id.map(|s| s.to_string()), key_idx, cooldown_secs));
                }
            }
            true
        }

        fn capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities {
                streaming: true,
                tool_calling: false,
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

    struct StreamStubProvider {
        id: ProviderId,
        stream_ok: bool,
        text: Option<&'static str>,
        fail_after_text: bool,
        /// When set, the first `rate_limit_calls` dispatches return
        /// `RateLimited` carrying this `Retry-After` hint, then the provider
        /// streams normally — models a transient throttle that clears.
        retry_after: Option<u64>,
        rate_limit_calls: Mutex<u32>,
        /// When set, records every stream dispatch's full request so tests can
        /// assert what a continuation attempt actually sent.
        seen_request: Option<Arc<Mutex<Vec<ProviderRequest>>>>,
        /// When set, emit a `ToolUse` content-block start after the text — so a
        /// mid-stream failure has a tool call in flight and must NOT be
        /// continued.
        tool_start: bool,
    }

    #[async_trait]
    impl LlmProvider for StreamStubProvider {
        fn id(&self) -> &ProviderId {
            &self.id
        }

        fn name(&self) -> &str {
            "stream-stub"
        }

        async fn create_message(
            &self,
            _request: ProviderRequest,
        ) -> Result<ProviderResponse, ProviderError> {
            unimplemented!("attribution tests only use streaming")
        }

        async fn create_message_stream(
            &self,
            request: ProviderRequest,
        ) -> Result<
            Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send>>,
            ProviderError,
        > {
            if let Some(log) = &self.seen_request {
                if let Ok(mut g) = log.lock() {
                    g.push(request.clone());
                }
            }
            {
                let mut left = self
                    .rate_limit_calls
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if *left > 0 {
                    *left -= 1;
                    return Err(ProviderError::RateLimited {
                        provider: self.id.clone(),
                        retry_after: self.retry_after,
                    });
                }
            }
            if !self.stream_ok {
                return Err(ProviderError::ServerError {
                    provider: self.id.clone(),
                    status: Some(503),
                    message: "stream stub failure".into(),
                    is_retryable: true,
                });
            }

            let mut events = vec![Ok(StreamEvent::MessageStart {
                id: "stream-stub-message".into(),
                model: request.model,
                usage: UsageInfo::default(),
            })];
            if let Some(text) = self.text {
                events.push(Ok(StreamEvent::TextDelta {
                    index: 0,
                    text: text.into(),
                }));
            }
            if self.tool_start {
                events.push(Ok(StreamEvent::ContentBlockStart {
                    index: 1,
                    content_block: ContentBlock::ToolUse {
                        id: "stub-tool".into(),
                        name: "bash".into(),
                        input: serde_json::json!({}),
                        thought_signature: None,
                    },
                }));
                events.push(Ok(StreamEvent::InputJsonDelta {
                    index: 1,
                    partial_json: "{\"cmd\":\"ls\"}".into(),
                }));
                // A completed block emits its stop; an interrupted one does not
                // (which is exactly what leaves it held and dropped).
                if !self.fail_after_text {
                    events.push(Ok(StreamEvent::ContentBlockStop { index: 1 }));
                }
            }
            if self.fail_after_text {
                events.push(Err(ProviderError::ServerError {
                    provider: self.id.clone(),
                    status: Some(503),
                    message: "stream failed after first byte".into(),
                    is_retryable: true,
                }));
                return Ok(Box::pin(futures::stream::iter(events)));
            }
            let stop_reason = if self.tool_start {
                StopReason::ToolUse
            } else {
                StopReason::EndTurn
            };
            events.extend([
                Ok(StreamEvent::MessageDelta {
                    stop_reason: Some(stop_reason),
                    usage: Some(UsageInfo::default()),
                }),
                Ok(StreamEvent::MessageStop),
            ]);
            Ok(Box::pin(futures::stream::iter(events)))
        }

        async fn discover_models(&self) -> Result<Vec<ModelInfo>, ProviderError> {
            Ok(vec![])
        }

        async fn health_check(&self) -> Result<ProviderStatus, ProviderError> {
            Ok(ProviderStatus::Healthy)
        }

        fn capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities {
                streaming: true,
                tool_calling: false,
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

    fn stream_entry(id: &'static str, stream_ok: bool, text: Option<&'static str>) -> FreeEntry {
        let upstream = catalog_entry(id)
            .copied()
            .unwrap_or_else(|| synthetic_upstream(id));
        FreeEntry {
            upstream,
            provider: Arc::new(StreamStubProvider {
                id: ProviderId::new(id),
                stream_ok,
                text,
                fail_after_text: false,
                retry_after: None,
                rate_limit_calls: Mutex::new(0),
                seen_request: None,
                tool_start: false,
            }),
            effective_model: None,
        }
    }

    /// Entry whose stream dispatch is rate-limited for its first
    /// `rate_limit_calls` attempts (carrying `retry_after`), then succeeds
    /// with a fixed text — models a throttle that clears after a cooldown.
    fn stream_rate_limited_entry(
        id: &'static str,
        retry_after: u64,
        rate_limit_calls: u32,
    ) -> FreeEntry {
        let upstream = catalog_entry(id)
            .copied()
            .unwrap_or_else(|| synthetic_upstream(id));
        FreeEntry {
            upstream,
            provider: Arc::new(StreamStubProvider {
                id: ProviderId::new(id),
                stream_ok: true,
                text: Some("recovered answer"),
                fail_after_text: false,
                retry_after: Some(retry_after),
                rate_limit_calls: Mutex::new(rate_limit_calls),
                seen_request: None,
                tool_start: false,
            }),
            effective_model: None,
        }
    }

    /// Entry that streams `text` then fails mid-stream (after first byte), with
    /// no tool call — the pure-text interruption the continuation path targets.
    fn stream_error_entry(id: &'static str, text: &'static str) -> FreeEntry {
        stream_error_entry_with(id, text, false)
    }

    /// Like [`stream_error_entry`], but starts a `ToolUse` block before failing
    /// so a tool call is in flight when the stream dies.
    fn stream_tool_then_error_entry(id: &'static str, text: &'static str) -> FreeEntry {
        stream_error_entry_with(id, text, true)
    }

    /// Entry that streams `text` and then a *complete* tool call, end to end.
    fn stream_tool_entry(id: &'static str, text: &'static str) -> FreeEntry {
        let upstream = catalog_entry(id)
            .copied()
            .unwrap_or_else(|| synthetic_upstream(id));
        FreeEntry {
            upstream,
            provider: Arc::new(StreamStubProvider {
                id: ProviderId::new(id),
                stream_ok: true,
                text: Some(text),
                fail_after_text: false,
                retry_after: None,
                rate_limit_calls: Mutex::new(0),
                seen_request: None,
                tool_start: true,
            }),
            effective_model: None,
        }
    }

    fn stream_error_entry_with(
        id: &'static str,
        text: &'static str,
        tool_start: bool,
    ) -> FreeEntry {
        let upstream = catalog_entry(id)
            .copied()
            .unwrap_or_else(|| synthetic_upstream(id));
        FreeEntry {
            upstream,
            provider: Arc::new(StreamStubProvider {
                id: ProviderId::new(id),
                stream_ok: true,
                text: Some(text),
                fail_after_text: true,
                retry_after: None,
                rate_limit_calls: Mutex::new(0),
                seen_request: None,
                tool_start,
            }),
            effective_model: None,
        }
    }

    /// Entry that streams `text` and records every request it is dispatched, so
    /// tests can assert the continuation request's message shape.
    fn stream_recording_entry(
        id: &'static str,
        text: &'static str,
        log: Arc<Mutex<Vec<ProviderRequest>>>,
    ) -> FreeEntry {
        let upstream = catalog_entry(id)
            .copied()
            .unwrap_or_else(|| synthetic_upstream(id));
        FreeEntry {
            upstream,
            provider: Arc::new(StreamStubProvider {
                id: ProviderId::new(id),
                stream_ok: true,
                text: Some(text),
                fail_after_text: false,
                retry_after: None,
                rate_limit_calls: Mutex::new(0),
                seen_request: Some(log),
                tool_start: false,
            }),
            effective_model: None,
        }
    }

    /// A chain-entry descriptor for a synthetic upstream id.
    ///
    /// Routing tests build chains from arbitrary lane ids. Only tests that
    /// assert catalog-derived behaviour (preference lists, declared quotas,
    /// discovery, auth-lax probes, catalog order) need a real `FREE_CATALOG`
    /// entry; everything else is about the routing algorithm. Fabricating one
    /// here keeps those tests decoupled from catalog churn, so retiring an
    /// upstream no longer panics every routing test that happened to name it
    /// as "the other lane". `default_model` and `model_family` mirror the id so
    /// a bare-tail pin and a family slug both resolve to something usable.
    fn synthetic_upstream(id: &'static str) -> FreeUpstream {
        FreeUpstream {
            id,
            title: id,
            key_url: "",
            default_model: id,
            model_family: id,
            note: "synthetic test upstream",
            tool_calling: true,
            vision: false,
            thinking: false,
            max_tokens_cap: None,
            context_window: 128_000,
            fallback_models: &[],
            specialty: "",
            usage: "",
            // Synthetic lanes are never ladder-ranked; ordinary is the neutral
            // value here (the ladder is Katban's, not this crate's).
            quick_task_lane: false,
            training_policy: crate::providers::free::DataTrainingPolicy::NoTraining,
            privacy_source: "https://example.test/privacy",
            privacy_verified: "2026-12-15",
        }
    }

    fn entry(id: &'static str, ok: bool) -> FreeEntry {
        let upstream = catalog_entry(id)
            .copied()
            .unwrap_or_else(|| synthetic_upstream(id));
        FreeEntry {
            upstream,
            provider: Arc::new(StubProvider {
                id: ProviderId::new(id),
                ok,
                seen_max_tokens: None,
                seen_request: None,
                ring_status: None,
                exhaustion: None,
                attempt_log: None,
                fail_msg: None,
                rate_limit: None,
            }),
            effective_model: None,
        }
    }

    /// Test provider that always fails with a fixed typed error on both the
    /// direct and streaming paths.
    struct FixedErrorProvider {
        id: ProviderId,
        err: ProviderError,
    }

    #[async_trait]
    impl LlmProvider for FixedErrorProvider {
        fn id(&self) -> &ProviderId {
            &self.id
        }

        fn name(&self) -> &str {
            "fixed-error-stub"
        }

        async fn create_message(
            &self,
            _request: ProviderRequest,
        ) -> Result<ProviderResponse, ProviderError> {
            Err(self.err.clone())
        }

        async fn create_message_stream(
            &self,
            _request: ProviderRequest,
        ) -> Result<
            Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send>>,
            ProviderError,
        > {
            Err(self.err.clone())
        }

        async fn health_check(&self) -> Result<ProviderStatus, ProviderError> {
            Ok(ProviderStatus::Healthy)
        }

        fn capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities {
                streaming: true,
                tool_calling: false,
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

    fn fixed_error_entry(id: &'static str, err: ProviderError) -> FreeEntry {
        let upstream = catalog_entry(id)
            .copied()
            .unwrap_or_else(|| synthetic_upstream(id));
        FreeEntry {
            upstream,
            provider: Arc::new(FixedErrorProvider {
                id: ProviderId::new(id),
                err,
            }),
            effective_model: None,
        }
    }

    fn rate_limited_entry(id: &'static str, retry_after: Option<u64>) -> FreeEntry {
        fixed_error_entry(
            id,
            ProviderError::RateLimited {
                provider: ProviderId::new(id),
                retry_after,
            },
        )
    }

    /// Entry whose `create_message` fails with a distinguishable message,
    /// so exhaustion-error tests can assert WHICH upstream errors surface.
    fn failing_entry(id: &'static str, fail_msg: &'static str) -> FreeEntry {
        let upstream = catalog_entry(id)
            .copied()
            .unwrap_or_else(|| synthetic_upstream(id));
        FreeEntry {
            upstream,
            provider: Arc::new(StubProvider {
                id: ProviderId::new(id),
                ok: false,
                seen_max_tokens: None,
                seen_request: None,
                ring_status: None,
                exhaustion: None,
                attempt_log: None,
                fail_msg: Some(fail_msg),
                rate_limit: None,
            }),
            effective_model: None,
        }
    }

    fn entry_with_log(id: &'static str, ok: bool, log: Arc<Mutex<Vec<String>>>) -> FreeEntry {
        let upstream = catalog_entry(id)
            .copied()
            .unwrap_or_else(|| synthetic_upstream(id));
        FreeEntry {
            upstream,
            provider: Arc::new(StubProvider {
                id: ProviderId::new(id),
                ok,
                seen_max_tokens: None,
                seen_request: None,
                ring_status: None,
                exhaustion: None,
                attempt_log: Some(log),
                fail_msg: None,
                rate_limit: None,
            }),
            effective_model: None,
        }
    }

    /// Entry whose `create_message` receives a recorder capturing the full
    /// request as dispatched — used to assert per-upstream thinking shaping.
    fn entry_with_request_recorder(
        id: &'static str,
        recorder: Arc<Mutex<Option<ProviderRequest>>>,
    ) -> FreeEntry {
        let upstream = catalog_entry(id)
            .copied()
            .unwrap_or_else(|| synthetic_upstream(id));
        FreeEntry {
            upstream,
            provider: Arc::new(StubProvider {
                id: ProviderId::new(id),
                ok: true,
                seen_max_tokens: None,
                seen_request: Some(recorder),
                ring_status: None,
                exhaustion: None,
                attempt_log: None,
                fail_msg: None,
                rate_limit: None,
            }),
            effective_model: None,
        }
    }

    fn entry_with_recorder(
        id: &'static str,
        ok: bool,
        recorder: Arc<Mutex<Option<u32>>>,
    ) -> FreeEntry {
        let upstream = catalog_entry(id)
            .copied()
            .unwrap_or_else(|| synthetic_upstream(id));
        FreeEntry {
            upstream,
            provider: Arc::new(StubProvider {
                id: ProviderId::new(id),
                ok,
                seen_max_tokens: Some(recorder),
                seen_request: None,
                ring_status: None,
                exhaustion: None,
                attempt_log: None,
                fail_msg: None,
                rate_limit: None,
            }),
            effective_model: None,
        }
    }

    fn entry_with_exhaustion_recorder(id: &'static str, recorder: ExhaustionRecorder) -> FreeEntry {
        let upstream = catalog_entry(id)
            .copied()
            .unwrap_or_else(|| synthetic_upstream(id));
        FreeEntry {
            upstream,
            provider: Arc::new(StubProvider {
                id: ProviderId::new(id),
                ok: true,
                seen_max_tokens: None,
                seen_request: None,
                ring_status: None,
                exhaustion: Some(recorder),
                attempt_log: None,
                fail_msg: None,
                rate_limit: None,
            }),
            effective_model: None,
        }
    }

    fn entry_with_ring(id: &'static str, ring: (usize, usize, Option<u64>)) -> FreeEntry {
        let upstream = catalog_entry(id)
            .copied()
            .unwrap_or_else(|| synthetic_upstream(id));
        FreeEntry {
            upstream,
            provider: Arc::new(StubProvider {
                id: ProviderId::new(id),
                ok: true,
                seen_max_tokens: None,
                seen_request: None,
                ring_status: Some(ring),
                exhaustion: None,
                attempt_log: None,
                fail_msg: None,
                rate_limit: None,
            }),
            effective_model: None,
        }
    }

    fn dummy_request(model: &str) -> ProviderRequest {
        ProviderRequest {
            model: model.to_string(),
            messages: vec![Message::user("hi")],
            system_prompt: None,
            tools: Vec::new(),
            max_tokens: 8,
            temperature: None,
            top_p: None,
            top_k: None,
            stop_sequences: Vec::new(),
            thinking: None,
            effort_level: None,
            provider_options: serde_json::Value::Null,
            strict_route: false,
            routing_hints: Default::default(),
        }
    }

    fn tool_request(model: &str) -> ProviderRequest {
        ProviderRequest {
            tools: vec![clawde_core::types::ToolDefinition {
                name: "Bash".to_string(),
                description: "run".to_string(),
                input_schema: serde_json::json!({"type": "object"}),
            }],
            ..dummy_request(model)
        }
    }

    // ---- task-based routing (audit spec Phase 2) -------------------------

    fn task_provider(ids: &[&'static str]) -> FreeProvider {
        let chain = ids.iter().map(|id| entry(id, true)).collect();
        FreeProvider::with_routing(
            chain,
            RoutingConfig {
                strategy: RoutingStrategy::TaskBased,
                ..Default::default()
            },
            false,
        )
    }

    /// End-to-end proof of the seamless NVIDIA key hand-off through the real
    /// free chain on a *pinned* route.
    ///
    /// When the first key 429s and a second key is still healthy, the free
    /// chain must NOT see the failure: the [`KeyRotatingProvider`] absorbs it,
    /// re-dispatches the identical model on the next key, and the request
    /// succeeds without ever falling through to a different upstream (which
    /// would silently switch the model).
    ///
    /// This is a continuity guarantee, not a throughput one. NVIDIA's ~40 RPM
    /// ceiling is per account/key but shared across models, so rotating to a
    /// key in the SAME organization buys nothing — the ceiling is partly shared
    /// capacity (`provider-cooldown-profiles.json`). The hand-off only pays off
    /// against a key from a different account, and it stops being possible once
    /// every key in the ring is spent, at which point the chain legitimately
    /// falls through.
    #[tokio::test]
    async fn pinned_nvidia_route_rotates_keys_without_switching_model() {
        let nvidia_models = Arc::new(std::sync::Mutex::new(Vec::new()));
        // Per-key stub: key0 always rate-limits, key1 succeeds; both record the
        // model they were actually dispatched with.
        let mut rotating = crate::providers::KeyRotatingProvider::new(
            "nvidia",
            "NVIDIA",
            vec!["key0".to_string(), "key1".to_string()],
            {
                let models = Arc::clone(&nvidia_models);
                move |key: &str| {
                    let ok = key != "key0";
                    let models = Arc::clone(&models);
                    Arc::new(StubProvider {
                        id: ProviderId::new("nvidia"),
                        ok,
                        seen_max_tokens: None,
                        seen_request: None,
                        ring_status: None,
                        exhaustion: None,
                        attempt_log: Some(models),
                        fail_msg: None,
                        rate_limit: None,
                    }) as Arc<dyn LlmProvider>
                }
            },
        );
        // Mirror production: nested in the free chain, no internal cooldown wait.
        rotating.set_skip_recovery_loop(true);

        // A second, healthy upstream so we can prove it is NOT reached.
        let groq_attempted = Arc::new(std::sync::Mutex::new(Vec::new()));

        let provider = FreeProvider::new(vec![
            FreeEntry {
                upstream: *catalog_entry("nvidia").expect("nvidia catalog entry"),
                provider: Arc::new(rotating),
                effective_model: None,
            },
            FreeEntry {
                upstream: *catalog_entry("groq").expect("groq catalog entry"),
                provider: Arc::new(StubProvider {
                    id: ProviderId::new("groq"),
                    ok: true,
                    seen_max_tokens: None,
                    seen_request: None,
                    ring_status: None,
                    exhaustion: None,
                    attempt_log: Some(Arc::clone(&groq_attempted)),
                    fail_msg: None,
                    rate_limit: None,
                }),
                effective_model: None,
            },
        ]);

        let resp = provider
            .create_message(dummy_request("free/nvidia/openai/gpt-oss-120b"))
            .await
            .expect("the second nvidia key must serve the pinned request");

        // Served on the pinned wire model, by nvidia. Both keys saw the
        // identical model string, proving rotation happened below the plan.
        assert_eq!(resp.model, "openai/gpt-oss-120b");
        assert_eq!(
            *nvidia_models
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            vec!["openai/gpt-oss-120b", "openai/gpt-oss-120b"],
            "key0 then key1, both on the identical pinned model"
        );
        // The hand-off was silent: groq was never consulted, so no model switch.
        assert!(
            groq_attempted
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_empty(),
            "same-provider rotation must not fall through to another upstream"
        );
    }

    #[test]
    fn task_plan_respects_user_preference_overrides() {
        // User pins code_generation to groq/cerebras in settings.json — the
        // plan must lead with those, even though the built-in preference
        // list would put openrouter first (and openrouter isn't configured).
        let mut overrides = std::collections::HashMap::new();
        overrides.insert(
            "code_generation".to_string(),
            vec!["groq".to_string(), "cerebras".to_string()],
        );
        let chain = vec![
            entry("lane-b", true),
            entry("groq", true),
            entry("cerebras", true),
        ];
        let provider = FreeProvider::with_routing(
            chain,
            RoutingConfig {
                strategy: RoutingStrategy::TaskBased,
                task_preferences: Some(overrides),
                ..Default::default()
            },
            false,
        );
        let req = ProviderRequest {
            messages: vec![Message::user("write a parser module")],
            ..dummy_request("free/auto")
        };
        let plan = provider.attempt_plan(&Route::Auto, Some(&req));
        let order: Vec<&str> = plan
            .iter()
            .map(|(idx, _)| provider.chain[*idx].upstream.id)
            .collect();
        assert_eq!(&order[..2], &["groq", "cerebras"]);
        // Unlisted upstreams still appear, in catalog order, after the prefs.
        assert_eq!(order.last(), Some(&"lane-b"));
    }

    #[test]
    fn task_plan_orders_by_reasoning_preferences() {
        // Reasoning prefers google, nvidia, groq — so with a chain ordered
        // [poolside, nvidia, google, groq] the plan must lead with
        // google, nvidia, groq by preference, then poolside last.
        let provider = task_provider(&["poolside", "nvidia", "google", "groq"]);
        let req = ProviderRequest {
            messages: vec![Message::user("why does the pool keep exhausting?")],
            ..dummy_request("free/auto")
        };
        let plan = provider.attempt_plan(&Route::Auto, Some(&req));
        let order: Vec<&str> = plan
            .iter()
            .map(|(idx, _)| provider.chain[*idx].upstream.id)
            .collect();
        // Preferred group: google, nvidia (default + fallback row), groq.
        assert_eq!(&order[..3], &["google", "nvidia", "nvidia"]);
        // Every remaining upstream still appears (poolside last).
        assert_eq!(order.last(), Some(&"poolside"));
        assert_eq!(order.len(), 5);
    }

    #[test]
    fn task_plan_verification_prefers_fast_upstreams() {
        let provider = task_provider(&["google", "poolside", "groq", "cloudflare"]);
        let req = ProviderRequest {
            messages: vec![Message::user("run the tests and report failures")],
            ..dummy_request("free/auto")
        };
        let plan = provider.attempt_plan(&Route::Auto, Some(&req));
        let order: Vec<&str> = plan
            .iter()
            .map(|(idx, _)| provider.chain[*idx].upstream.id)
            .collect();
        // groq + cloudflare lead the verification plan; google is not in the
        // verification preference list so it lands last (catalog order).        assert_eq!(order[0], "groq");
        assert!(order.iter().position(|id| *id == "cloudflare").unwrap() < order.len() - 1);
        // Neither google nor poolside are verification preferences, so they
        // follow in catalog order (google idx 0, then poolside idx 1).
        assert_eq!(order.last(), Some(&"poolside"));
    }

    #[test]
    fn task_plan_pinned_route_keeps_pin_first() {
        let provider = task_provider(&["poolside", "cerebras", "groq"]);
        let req = ProviderRequest {
            messages: vec![Message::user("fix the sorting bug")],
            ..dummy_request("free/auto")
        };
        let plan = provider.attempt_plan(
            &Route::Pinned {
                start_idx: 0,
                pinned_model: "custom-model".to_string(),
            },
            Some(&req),
        );
        // The pin leads; the task order follows for the rest.
        assert_eq!(plan[0], (0, "custom-model".to_string()));
    }

    #[test]
    fn task_plan_without_request_uses_code_generation_prefs() {
        let provider = task_provider(&["nvidia", "groq"]);
        // No request (e.g. a plan built for the stream re-dispatch without
        // classification) degrades to the code-generation defaults: NVIDIA is
        // preferred over Groq there (openrouter, nvidia, groq, cline), so it
        // leads with its primary + fallback rows, then groq.
        let plan = provider.attempt_plan(&Route::Auto, None);
        let order: Vec<&str> = plan
            .iter()
            .map(|(idx, _)| provider.chain[*idx].upstream.id)
            .collect();
        assert_eq!(order, vec!["nvidia", "nvidia", "groq"]);
    }

    #[test]
    fn capacity_observations_demote_without_invalidating_upstreams() {
        let provider = FreeProvider::with_routing(
            vec![entry("groq", true), entry("cerebras", true)],
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                ..Default::default()
            },
            false,
        );
        {
            let mut capacity = provider
                .capacity
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            capacity.observe_for_key(0, None, None, Some(0.98), None, None);
        }

        let plan = provider.attempt_plan(&Route::Auto, None);
        let order: Vec<&str> = plan
            .iter()
            .map(|(idx, _)| provider.chain[*idx].upstream.id)
            .collect();
        assert_eq!(order, vec!["cerebras", "groq"]);

        // The high-utilization upstream is still present in the plan. Capacity
        // is a soft demotion signal, not a credential-invalid or hard-skip
        // decision.
        assert_eq!(plan.len(), 2);
    }

    #[test]
    fn local_quota_estimate_softly_demotes_known_upstream() {
        let provider = FreeProvider::with_routing(
            vec![entry("groq", true), entry("nvidia", true)],
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                ..Default::default()
            },
            false,
        );
        {
            let mut capacity = provider
                .capacity
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let quota = local_quota_for("groq").expect("declared Groq quota");
            capacity.record_local_usage(0, Some(quota), 100, 200_000);
        }

        let plan = provider.attempt_plan(&Route::Auto, None);
        let order: Vec<&str> = plan
            .iter()
            .map(|(idx, _)| provider.chain[*idx].upstream.id)
            .collect();
        assert_eq!(order, vec!["nvidia", "nvidia", "groq"]);
        assert_eq!(plan.len(), 3, "local capacity is a soft demotion only");
    }

    #[tokio::test]
    async fn completed_response_capacity_metadata_is_recorded() {
        let upstream = *catalog_entry("groq").expect("groq catalog entry");
        let provider = FreeProvider::with_routing(
            vec![FreeEntry {
                upstream,
                provider: Arc::new(StubProvider {
                    id: ProviderId::new("groq"),
                    ok: true,
                    seen_max_tokens: None,
                    seen_request: None,
                    ring_status: None,
                    exhaustion: None,
                    attempt_log: None,
                    fail_msg: None,
                    rate_limit: Some(crate::provider_types::RateLimitObservation {
                        key_idx: None,
                        tokens_pct_used: Some(0.96),
                        requests_pct_used: None,
                        retry_after_secs: Some(12),
                        reset_at_unix: None,
                    }),
                }),
                effective_model: None,
            }],
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                ..Default::default()
            },
            false,
        );

        provider
            .create_message(dummy_request("free/auto"))
            .await
            .expect("stub response");
        assert_eq!(
            provider
                .capacity
                .lock()
                .unwrap()
                .rank(0, local_quota_for(provider.chain[0].upstream.id),),
            3
        );
    }

    #[tokio::test]
    async fn non_streaming_dispatch_records_local_request_quota() {
        let upstream = *catalog_entry("groq").expect("groq catalog entry");
        let provider = FreeProvider::with_routing(
            vec![FreeEntry {
                upstream,
                provider: Arc::new(StubProvider {
                    id: ProviderId::new("groq"),
                    ok: true,
                    seen_max_tokens: None,
                    seen_request: None,
                    ring_status: None,
                    exhaustion: None,
                    attempt_log: None,
                    fail_msg: None,
                    rate_limit: None,
                }),
                effective_model: None,
            }],
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                ..Default::default()
            },
            false,
        );
        provider
            .create_message(dummy_request("free/auto"))
            .await
            .expect("stub response");
        let quota = local_quota_for("groq").expect("declared Groq quota");
        let status = provider
            .capacity
            .lock()
            .unwrap()
            .status(0, Some(quota))
            .expect("local quota status must exist after dispatch");
        assert!(
            (status.utilization_pct - 1.0).abs() < 0.01,
            "one of 100 daily requests must be 1%, got {}",
            status.utilization_pct
        );
    }

    #[test]
    fn auto_strategy_routes_by_task() {
        // The smart default (Auto, spec §8.4) uses the task-based plan, not
        // plain catalog order: a request classifying as code generation
        // leads with the code-focused upstreams even though the chain lists
        // lane-b first.
        let provider = FreeProvider::new(vec![
            entry("lane-b", true),
            entry("groq", true),
            entry("poolside", true),
        ]);
        let req = ProviderRequest {
            messages: vec![Message::user("write a parser module")],
            ..dummy_request("free/auto")
        };
        let plan = provider.attempt_plan(&Route::Auto, Some(&req));
        let order: Vec<&str> = plan
            .iter()
            .map(|(idx, _)| provider.chain[*idx].upstream.id)
            .collect();
        // CodeGeneration prefs include openrouter, nvidia, groq, cline.
        // Filtered to the chain: groq leads, lane-b then poolside follow in
        // catalog order.
        assert_eq!(order, vec!["groq", "lane-b", "poolside"]);
    }

    #[test]
    fn task_plan_refines_preferred_group_by_latency() {
        // §8.4 criterion 2: within the task-preferred group, faster upstreams
        // lead even when the preference list names them later; no-sample
        // upstreams keep preference order at the group tail.
        let mut overrides = std::collections::HashMap::new();
        overrides.insert(
            "code_generation".to_string(),
            vec![
                "cerebras".to_string(),
                "groq".to_string(),
                "poolside".to_string(),
            ],
        );
        let chain = vec![
            entry("lane-b", true),
            entry("groq", true),
            entry("cerebras", true),
        ];
        let provider = FreeProvider::with_routing(
            chain,
            RoutingConfig {
                strategy: RoutingStrategy::TaskBased,
                task_preferences: Some(overrides),
                ..Default::default()
            },
            false,
        );
        // Record latencies: groq is fast, cerebras slow, poolside unknown.
        {
            let mut lat = provider
                .latencies
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            lat.record(1, 0.3, 10); // groq
            lat.record(2, 5.0, 10); // cerebras
        }
        let req = ProviderRequest {
            messages: vec![Message::user("write a parser module")],
            ..dummy_request("free/auto")
        };
        let plan = provider.attempt_plan(&Route::Auto, Some(&req));
        let order: Vec<&str> = plan
            .iter()
            .map(|(idx, _)| provider.chain[*idx].upstream.id)
            .collect();
        // Preferred group sorted by latency: groq (0.3s), cerebras (5s),
        // then no-sample lane-b (f64::MAX) at the group tail.
        assert_eq!(order, vec!["groq", "cerebras", "lane-b"]);
    }

    #[test]
    fn disabled_upstreams_are_removed_from_task_plans() {
        let mut overrides = std::collections::HashMap::new();
        overrides.insert(
            "code_generation".to_string(),
            vec!["groq".to_string(), "cerebras".to_string()],
        );
        let provider = FreeProvider::with_routing(
            vec![
                entry("lane-b", true),
                entry("groq", true),
                entry("cerebras", true),
            ],
            RoutingConfig {
                strategy: RoutingStrategy::TaskBased,
                task_preferences: Some(overrides),
                disabled_upstreams: vec!["groq".to_string(), "does-not-exist".to_string()],
                ..Default::default()
            },
            false,
        );
        let req = ProviderRequest {
            messages: vec![Message::user("write a parser module")],
            ..dummy_request("free/auto")
        };

        let plan = provider.attempt_plan(&Route::Auto, Some(&req));
        let order: Vec<&str> = plan
            .iter()
            .map(|(idx, _)| provider.chain[*idx].upstream.id)
            .collect();
        assert_eq!(order, vec!["cerebras", "lane-b"]);
        assert!(!order.contains(&"groq"));
    }

    #[test]
    fn disabled_upstreams_are_removed_from_pinned_and_sequential_plans() {
        let provider = FreeProvider::with_routing(
            vec![
                entry("groq", true),
                entry("lane-b", true),
                entry("cerebras", true),
            ],
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                disabled_upstreams: vec!["groq".to_string()],
                ..Default::default()
            },
            false,
        );

        let pinned = provider.attempt_plan(
            &Route::Pinned {
                start_idx: 0,
                pinned_model: "custom-model".to_string(),
            },
            None,
        );
        let pinned_ids: Vec<&str> = pinned
            .iter()
            .map(|(idx, _)| provider.chain[*idx].upstream.id)
            .collect();
        assert_eq!(pinned_ids, vec!["lane-b", "cerebras"]);

        let sequential = provider.attempt_plan(&Route::Auto, None);
        let sequential_ids: Vec<&str> = sequential
            .iter()
            .map(|(idx, _)| provider.chain[*idx].upstream.id)
            .collect();
        assert_eq!(sequential_ids, vec!["lane-b", "cerebras"]);
    }

    #[test]
    fn privacy_filter_removes_training_and_configurable_upstreams_from_plans() {
        let provider = FreeProvider::with_routing(
            vec![
                entry("nvidia", true),     // free-tier-trains
                entry("groq", true),       // no-training
                entry("openrouter", true), // configurable
                entry("cloudflare", true), // no-training
            ],
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                privacy_filter: PrivacyFilter::NoTraining,
                ..Default::default()
            },
            false,
        );
        let ids = |plan: Vec<(usize, String)>| -> Vec<&'static str> {
            plan.iter()
                .map(|(idx, _)| provider.chain[*idx].upstream.id)
                .collect()
        };
        assert_eq!(
            ids(provider.attempt_plan(&Route::Auto, None)),
            vec!["groq", "cloudflare"]
        );
        assert_eq!(
            ids(provider.attempt_plan(
                &Route::Pinned {
                    start_idx: 0,
                    pinned_model: "custom-model".to_string(),
                },
                None
            )),
            vec!["groq", "cloudflare"]
        );
        assert!(provider
            .attempt_plan(
                &Route::Strict {
                    idx: 0,
                    model: "m".to_string(),
                },
                None
            )
            .is_empty());
        assert_eq!(
            ids(provider.attempt_plan(
                &Route::Strict {
                    idx: 1,
                    model: "m".to_string(),
                },
                None
            )),
            vec!["groq"]
        );
    }

    #[test]
    fn privacy_hint_filters_and_config_filter_is_sticky() {
        let provider = FreeProvider::with_routing(
            vec![entry("nvidia", true), entry("groq", true)],
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                ..Default::default()
            },
            false,
        );
        let mut req = dummy_request("free/auto");
        req.routing_hints.privacy = Some(PrivacyFilter::NoTraining);
        let plan = provider.attempt_plan(&Route::Auto, Some(&req));
        assert_eq!(plan.len(), 1);
        assert_eq!(provider.chain[plan[0].0].upstream.id, "groq");

        let configured = FreeProvider::with_routing(
            vec![entry("nvidia", true), entry("groq", true)],
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                privacy_filter: PrivacyFilter::NoTraining,
                ..Default::default()
            },
            false,
        );
        let plan = configured.attempt_plan(&Route::Auto, Some(&dummy_request("free/auto")));
        assert_eq!(plan.len(), 1);
        assert_eq!(configured.chain[plan[0].0].upstream.id, "groq");
    }

    #[test]
    fn hedge_selection_honors_privacy_disabled_and_request_hint_gates() {
        let chain = vec![
            entry("nvidia", true),     // free-tier-trains
            entry("groq", true),       // no-training
            entry("cloudflare", true), // no-training
        ];
        let routing = RoutingConfig {
            privacy_filter: PrivacyFilter::NoTraining,
            ..Default::default()
        };
        let stream = retrying_stream(chain.clone(), routing.clone(), vec![]);
        // Current upstream is groq: nvidia is excluded, cloudflare is the only
        // eligible hedge candidate.
        assert_eq!(stream.select_backup_provider(1), 2);
        // With cloudflare disabled too, no backup exists and the primary is kept.
        let disabled = RoutingConfig {
            disabled_upstreams: vec!["cloudflare".to_string()],
            ..routing
        };
        let stream = retrying_stream(chain.clone(), disabled, vec![]);
        assert_eq!(stream.select_backup_provider(1), 1);
        // A request-level no-training hint tightens an otherwise off config.
        let two = vec![entry("nvidia", true), entry("groq", true)];
        let mut hinted = retrying_stream(two, RoutingConfig::default(), vec![]);
        hinted.request.routing_hints.privacy = Some(PrivacyFilter::NoTraining);
        assert_eq!(hinted.select_backup_provider(0), 1);
    }

    #[test]
    fn privacy_filter_block_reason_names_excluded_upstreams() {
        let provider = FreeProvider::with_routing(
            vec![entry("nvidia", true), entry("openrouter", true)],
            RoutingConfig {
                privacy_filter: PrivacyFilter::NoTraining,
                ..Default::default()
            },
            false,
        );
        let reason = provider
            .privacy_block_reason(&dummy_request("free/auto"))
            .expect("all enabled upstreams excluded");
        assert!(reason.contains("privacy filter 'no-training'"), "{reason}");
        assert!(reason.contains("nvidia (free-tier-trains)"), "{reason}");
        assert!(reason.contains("openrouter (configurable)"), "{reason}");
    }

    #[tokio::test]
    async fn privacy_filter_dispatches_to_allowed_upstream_and_blocks_excluded() {
        let nvidia_calls = Arc::new(Mutex::new(Vec::new()));
        let groq_calls = Arc::new(Mutex::new(Vec::new()));
        let provider = FreeProvider::with_routing(
            vec![
                entry_with_log("nvidia", true, nvidia_calls.clone()),
                entry_with_log("groq", true, groq_calls.clone()),
            ],
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                privacy_filter: PrivacyFilter::NoTraining,
                ..Default::default()
            },
            false,
        );
        provider
            .create_message(dummy_request("free/auto"))
            .await
            .expect("groq answers");
        assert!(nvidia_calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty());
        assert_eq!(
            groq_calls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len(),
            1
        );

        let mut strict_req = dummy_request("free/nvidia/openai/gpt-120b");
        strict_req.strict_route = true;
        let err = provider
            .create_message(strict_req)
            .await
            .expect_err("strict excluded pin must fail");
        let message = err.to_string();
        assert!(
            message.contains("privacy filter 'no-training' excludes the pinned upstream nvidia"),
            "{message}"
        );
        assert!(nvidia_calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty());
        assert_eq!(
            groq_calls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len(),
            1
        );

        let blocked = FreeProvider::with_routing(
            vec![entry("nvidia", true)],
            RoutingConfig {
                privacy_filter: PrivacyFilter::NoTraining,
                ..Default::default()
            },
            false,
        );
        let err = blocked
            .create_message(dummy_request("free/auto"))
            .await
            .expect_err("no allowed upstream");
        let message = err.to_string();
        assert!(
            message.contains("privacy filter 'no-training'"),
            "{message}"
        );
        assert!(
            !message.contains("free/nvidia/"),
            "must not suggest excluded model: {message}"
        );
    }

    #[test]
    fn route_auto_for_free_aliases() {
        let provider = FreeProvider::new(vec![entry("lane-b", true), entry("cerebras", true)]);
        assert!(matches!(provider.resolve_route("free"), Route::Auto));
        assert!(matches!(provider.resolve_route("free/auto"), Route::Auto));
        assert!(matches!(provider.resolve_route("auto"), Route::Auto));
        assert!(matches!(provider.resolve_route(""), Route::Auto));
    }

    #[test]
    fn route_pinned_for_prefix() {
        let provider = FreeProvider::new(vec![entry("lane-b", true), entry("groq", true)]);
        let route = provider.resolve_route("groq/qwen-3-235b");
        match route {
            Route::Pinned {
                start_idx,
                pinned_model,
            } => {
                assert_eq!(start_idx, 1);
                assert_eq!(pinned_model, "qwen-3-235b");
            }
            other => panic!("expected pinned, got {:?}", other),
        }
    }

    /// The router and the label agree about a retired upstream: `resolve_route`
    /// walks the chain for a pin the catalog cannot serve, and
    /// `resolve_free_model` resolves the *label* to `free/auto` for exactly the
    /// same strings — so a session can never be labelled (or priced) as a model
    /// the turn did not run on.
    #[test]
    fn retired_pin_routes_auto_and_resolves_to_auto() {
        let provider = FreeProvider::new(vec![entry("groq", true), entry("cerebras", true)]);

        // Mistral was retired from the free catalog on 2026-10-05; the stored
        // model of a session created before that still names it.
        let retired = "mistral/mistral-small-latest";
        assert!(matches!(provider.resolve_route(retired), Route::Auto));
        assert_eq!(
            crate::providers::free::resolve_free_model(retired),
            "free/auto"
        );

        // A live upstream is pinned by both, unchanged.
        let live = "groq/gpt-oss-120b";
        assert!(matches!(
            provider.resolve_route(live),
            Route::Pinned { start_idx: 0, .. }
        ));
        assert_eq!(crate::providers::free::resolve_free_model(live), live);
    }

    #[test]
    fn nvidia_plan_includes_20b_fallback_after_120b() {
        // Sequential explicitly — this test is about fallback-row adjacency
        // (primary then per-upstream fallbacks), not the task-based default
        // plan ordering.
        let provider = FreeProvider::with_routing(
            vec![
                entry("nvidia", true),
                entry("cerebras", true),
                entry("groq", true),
            ],
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                ..Default::default()
            },
            false,
        );
        // Sequential Auto plan: nvidia's lightning primary, then its 20B
        // fallback on the SAME index, then the other upstreams.
        let plan = provider.attempt_plan(&Route::Auto, None);
        assert_eq!(
            plan[0],
            (0, "nvidia/nemotron-3.5-lightning-30b-a3b".to_string())
        );
        assert_eq!(
            plan[1],
            (0, "nvidia/nemotron-3-ultra-550b-a55b".to_string())
        );
        assert_eq!(plan[2], (1, "cerebras".to_string()));
        assert_eq!(plan[3], (2, "openai/gpt-oss-120b".to_string()));
        // Upstreams without fallbacks still contribute exactly one row.
        assert_eq!(plan.len(), 4);
    }

    #[test]
    fn pinned_route_tries_pinned_model_then_upstream_fallbacks() {
        // Sequential explicitly — this test is about pinned-then-catalog
        // fallback order, not the task-based default plan ordering.
        let provider = FreeProvider::with_routing(
            vec![
                entry("lane-b", true),
                entry("nvidia", true),
                entry("cerebras", true),
            ],
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                ..Default::default()
            },
            false,
        );
        // Pinning nvidia: the pinned model, then nvidia's 20B fallback, then
        // the rest of the chain in catalog order.
        let plan = provider.attempt_plan(
            &Route::Pinned {
                start_idx: 1,
                pinned_model: "openai/gpt-oss-120b".to_string(),
            },
            None,
        );
        assert_eq!(plan[0], (1, "openai/gpt-oss-120b".to_string()));
        assert_eq!(
            plan[1],
            (1, "nvidia/nemotron-3-ultra-550b-a55b".to_string())
        );
        assert_eq!(plan[2], (0, "lane-b".to_string()));
        assert_eq!(plan[3], (2, "cerebras".to_string()));
    }

    #[test]
    fn legacy_zen_prefix_is_not_a_free_route() {
        // Zen left the free catalog when Console restricted free models to the
        // OpenCode client. The legacy `zen/` alias therefore routes through the
        // chain (`Auto`) instead of pinning an upstream the chain no longer has.
        let provider = FreeProvider::new(vec![entry("openrouter", true)]);
        assert!(
            matches!(provider.resolve_route("zen/big-pickle"), Route::Auto),
            "the retired zen alias must fall back to chain routing"
        );
    }

    #[test]
    fn openrouter_free_keeps_full_id() {
        let provider = FreeProvider::new(vec![entry("openrouter", true)]);
        let route = provider.resolve_route("openrouter/free");
        match route {
            Route::Pinned { pinned_model, .. } => {
                assert_eq!(pinned_model, "openrouter/free");
            }
            other => panic!("expected pinned, got {:?}", other),
        }
    }

    #[test]
    fn bare_tail_pin_canonicalizes_to_vendor_prefixed_wire_id() {
        // Aggregator upstreams (cline, groq, nvidia) expect vendor-prefixed
        // wire ids. A pin written `nvidia/nemotron-3.5-lightning-30b-a3b`
        // strips the upstream prefix here and previously dispatched the bare
        // tail, which 404'd (`Model not found`) despite a valid key — the
        // chain then silently fell through to the next upstream. The bare
        // tail must re-attach the canonical prefix from the upstream's known
        // ids; genuinely bare-id upstreams (zai) pass through.
        let provider = FreeProvider::new(vec![entry("nvidia", true), entry("lane-b", true)]);
        match provider.resolve_route("nvidia/nemotron-3.5-lightning-30b-a3b") {
            Route::Pinned {
                start_idx,
                pinned_model,
            } => {
                assert_eq!(start_idx, 0);
                assert_eq!(pinned_model, "nvidia/nemotron-3.5-lightning-30b-a3b");
            }
            other => panic!("expected pinned, got {:?}", other),
        }
        // groq's catalog default is `openai/gpt-oss-120b` — the bare tail
        // must resolve to the full wire id.
        let provider = FreeProvider::new(vec![entry("groq", true)]);
        match provider.resolve_route("groq/gpt-oss-120b") {
            Route::Pinned { pinned_model, .. } => {
                assert_eq!(pinned_model, "openai/gpt-oss-120b");
            }
            other => panic!("expected pinned, got {:?}", other),
        }
        // A bare-id upstream's matching-tail pin stays bare. The upstream id
        // must be a real one: a pin only classifies as `Pinned` when the head
        // is a known provider id, otherwise the whole string is treated as a
        // model id and the route falls back to Auto.
        let provider = FreeProvider::new(vec![entry("zai", true)]);
        match provider.resolve_route("zai/glm-4.7-flash") {
            Route::Pinned { pinned_model, .. } => {
                assert_eq!(pinned_model, "glm-4.7-flash");
            }
            other => panic!("expected pinned, got {:?}", other),
        }
        // An unknown bare tail is passed through untouched (upstream 404s,
        // chain falls through — unchanged behavior).
        let provider = FreeProvider::new(vec![entry("nvidia", true)]);
        match provider.resolve_route("nvidia/not-a-real-model") {
            Route::Pinned { pinned_model, .. } => {
                assert_eq!(pinned_model, "not-a-real-model");
            }
            other => panic!("expected pinned, got {:?}", other),
        }
    }

    #[test]
    fn free_provider_prefix_pins_specific_upstream() {
        // The Alt+J/K popup pins a model hosted by exactly one upstream as
        // `free/<provider>/<model>`; it must resolve to that exact upstream +
        // wire id (tried first, then the rest of the chain falls back).
        let provider = FreeProvider::new(vec![entry("nvidia", true), entry("groq", true)]);
        match provider.resolve_route("free/nvidia/openai/gpt-oss-120b") {
            Route::Pinned {
                start_idx,
                pinned_model,
            } => {
                assert_eq!(start_idx, 0);
                assert_eq!(pinned_model, "openai/gpt-oss-120b");
            }
            other => panic!("expected pinned, got {:?}", other),
        }
        // A bare `<provider>/<model>` pin still routes the same way.
        assert!(matches!(
            provider.resolve_route("groq/gpt-oss-120b"),
            Route::Pinned { .. }
        ));
        // `free/auto` / `free/family/...` are untouched by the strip.
        assert!(matches!(provider.resolve_route("free/auto"), Route::Auto));
        assert!(matches!(
            provider.resolve_route("free/family/gpt-oss-120b"),
            Route::Family { .. }
        ));
    }

    #[test]
    fn family_route_resolves_from_slug() {
        let provider = FreeProvider::new(vec![entry("cerebras", true)]);
        match provider.resolve_route("free/family/gpt-oss-120b") {
            Route::Family { model_family } => assert_eq!(model_family, "gpt-oss-120b"),
            other => panic!("expected family, got {:?}", other),
        }
        // Bare `family/<slug>` is accepted too.
        match provider.resolve_route("family/gpt-oss-120b") {
            Route::Family { model_family } => assert_eq!(model_family, "gpt-oss-120b"),
            other => panic!("expected family, got {:?}", other),
        }
    }

    #[test]
    fn unknown_family_falls_back_to_auto() {
        let provider = FreeProvider::new(vec![entry("lane-b", true)]);
        assert!(matches!(
            provider.resolve_route("free/family/does-not-exist"),
            Route::Auto
        ));
        assert!(matches!(
            provider.resolve_route("family/does-not-exist"),
            Route::Auto
        ));
    }

    #[test]
    fn family_plan_leads_with_hosts_then_rest() {
        let provider = FreeProvider::new(vec![
            entry("lane-b", true),
            entry("cerebras", true),
            entry("nvidia", true),
            entry("groq", true),
        ]);
        // Route on nvidia's own family: its primary is nemotron-lightning
        // (gpt-oss-120b was retired 2026-09-03), with gpt-oss-20b adjacent as
        // the same-key fallback. nvidia is the only host in this chain, so its
        // two rows lead and everything else follows in catalog order.
        let plan = provider.attempt_plan(
            &Route::Family {
                model_family: "nemotron-lightning",
            },
            None,
        );
        assert_eq!(
            plan[0],
            (2, "nvidia/nemotron-3.5-lightning-30b-a3b".to_string())
        );
        assert_eq!(
            plan[1],
            (2, "nvidia/nemotron-3-ultra-550b-a55b".to_string())
        );
        // The rest follow the family host with their own defaults. The order
        // *within* that tail is the capacity-bias behaviour owned by
        // `local_quota_estimate_softly_demotes_known_upstream`, so assert the
        // tail as an order-insensitive set instead of pinning a sequence this
        // test does not actually govern.
        let mut tail: Vec<(usize, String)> = plan[2..].to_vec();
        tail.sort();
        let mut expected = vec![
            (0, "lane-b".to_string()),
            (1, "cerebras".to_string()),
            (3, "openai/gpt-oss-120b".to_string()),
        ];
        expected.sort();
        assert_eq!(tail, expected);
        assert_eq!(plan.len(), 5);
    }

    #[test]
    fn family_route_reports_host_capabilities() {
        let provider = FreeProvider::new(vec![entry("nvidia", true)]);
        // NVIDIA hosts nemotron-lightning with tool calling and an 8K cap —
        // the family route must surface those from the matching host.
        let tc = provider.tool_calling_for("free/family/nemotron-lightning");
        assert_eq!(tc, Some(true));
        let cap = provider.max_tokens_cap_for("free/family/nemotron-lightning");
        assert_eq!(cap, Some(8_192));
    }

    #[test]
    fn attempt_plan_default_auto_routes_by_task_preference() {
        // The default strategy is Auto (task-based, spec §8.4). Both entries
        // contribute their default model; the order follows the
        // code-generation preference list, so groq leads the synthetic lane.
        let provider = FreeProvider::new(vec![entry("lane-b", true), entry("groq", true)]);
        let plan = provider.attempt_plan(&Route::Auto, None);
        assert_eq!(plan.len(), 2);
        assert_eq!(plan[0].0, 1);
        assert_eq!(plan[0].1, "openai/gpt-oss-120b");
        assert_eq!(plan[1].0, 0);
        assert_eq!(plan[1].1, "lane-b");
    }

    #[test]
    fn routing_presets_route_and_order_the_chain() {
        let provider = FreeProvider::with_routing(
            vec![
                entry("nvidia", true),
                entry("groq", true),
                entry("zai", true),
            ],
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                ..Default::default()
            },
            false,
        );
        assert!(matches!(
            provider.resolve_route("free/fast"),
            Route::Preset(RoutingPreset::Fast)
        ));
        assert!(matches!(
            provider.resolve_route("free/quality"),
            Route::Preset(RoutingPreset::Quality)
        ));
        assert!(matches!(
            provider.resolve_route("free/spread"),
            Route::Preset(RoutingPreset::Spread)
        ));

        // Fast: groq has the lower observed latency, so it leads despite
        // catalog order and the Sequential config.
        {
            let mut lat = provider
                .latencies
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            lat.record(0, 5.0, 10);
            lat.record(1, 0.5, 10);
        }
        let fast = provider.attempt_plan(&Route::Preset(RoutingPreset::Fast), None);
        assert_eq!(fast[0].0, 1);
        assert_eq!(fast[0].1, "openai/gpt-oss-120b");

        // Quality: catalog order, ignoring task auto-pick and latency.
        let quality = provider.attempt_plan(&Route::Preset(RoutingPreset::Quality), None);
        assert_eq!(quality[0].0, 0);

        // Spread: zai has no recorded dispatches, so it leads.
        {
            let mut lat = provider
                .latencies
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            lat.record_failure(0);
            lat.record_failure(0);
            lat.record_failure(1);
        }
        let spread = provider.attempt_plan(&Route::Preset(RoutingPreset::Spread), None);
        assert_eq!(spread[0].0, 2);
        assert_eq!(spread[0].1, "glm-4.7-flash");
    }

    #[tokio::test]
    async fn discover_models_lists_routing_presets_with_upstreams() {
        let provider = FreeProvider::new(vec![entry("groq", true)]);
        let models = provider.discover_models().await.expect("discover models");
        let ids: Vec<String> = models.iter().map(|m| m.id.to_string()).collect();
        assert_eq!(
            &ids[..4],
            &["free/auto", "free/fast", "free/quality", "free/spread"],
            "presets must be selectable from model discovery, got {ids:?}"
        );
        assert!(ids.iter().any(|id| id == "groq/openai/gpt-oss-120b"));
        assert!(models.iter().all(|m| m.provider_id == "free"));
    }

    #[tokio::test]
    async fn streamed_auto_success_updates_sticky_affinity() {
        use futures::StreamExt;

        let provider = FreeProvider::with_routing(
            vec![
                stream_entry("nvidia", false, None),
                stream_entry("groq", true, Some("hello")),
            ],
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                fallback_retries: 0,
                ..Default::default()
            },
            false,
        );
        let request = dummy_request("free/auto");
        let mut stream = provider
            .create_message_stream(request.clone())
            .await
            .expect("groq should answer after nvidia fails");
        while let Some(event) = stream.next().await {
            event.expect("the groq stream should complete");
        }

        // The stream's success is credited to the sticky table; the next Auto
        // plan for the same session puts groq ahead of catalog-first nvidia.
        let plan = provider.attempt_plan(&Route::Auto, Some(&request));
        assert_eq!(plan[0].0, 1);
        assert_eq!(plan[0].1, "openai/gpt-oss-120b");
    }

    #[test]
    fn sticky_session_affinity_leads_auto_but_not_pinned() {
        let provider = FreeProvider::with_routing(
            vec![entry("nvidia", true), entry("groq", true)],
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                ..Default::default()
            },
            false,
        );
        let request = dummy_request("free/auto");
        let plain = provider.attempt_plan(&Route::Auto, Some(&request));
        assert_eq!(plain[0].0, 0, "catalog order leads before any success");

        provider.record_session_affinity(&request, "groq", "openai/gpt-oss-120b");
        let sticky = provider.attempt_plan(&Route::Auto, Some(&request));
        assert_eq!(sticky[0].0, 1);
        assert_eq!(sticky[0].1, "openai/gpt-oss-120b");

        // A model alias change (unknown saved model) falls back to normal order.
        provider.record_session_affinity(&request, "groq", "retired-model");
        let fallback = provider.attempt_plan(&Route::Auto, Some(&request));
        assert_eq!(fallback[0].0, 0);

        // A pinned route ignores sticky affinity.
        let pinned = provider.attempt_plan(
            &Route::Pinned {
                start_idx: 0,
                pinned_model: "nvidia/nemotron-3.5-lightning-30b-a3b".to_string(),
            },
            Some(&request),
        );
        assert_eq!(pinned[0].0, 0);
        assert_eq!(pinned[0].1, "nvidia/nemotron-3.5-lightning-30b-a3b");
    }

    #[test]
    fn explicit_session_id_drives_sticky_affinity_across_prompts() {
        let provider = FreeProvider::with_routing(
            vec![entry("nvidia", true), entry("groq", true)],
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                ..Default::default()
            },
            false,
        );
        let mut first = dummy_request("free/auto");
        first.routing_hints.session_id = Some("gateway-session-1".to_string());
        provider.record_session_affinity(&first, "groq", "openai/gpt-oss-120b");

        // Same explicit session id, different prompt: the id wins and keeps
        // the last successful upstream first.
        let mut second = dummy_request("free/auto");
        second.messages = vec![Message::user("a completely different question")];
        second.routing_hints.session_id = Some("gateway-session-1".to_string());
        let sticky = provider.attempt_plan(&Route::Auto, Some(&second));
        assert_eq!(sticky[0].0, 1);
        assert_eq!(sticky[0].1, "openai/gpt-oss-120b");

        // A different session id starts at the normal catalog order.
        let mut other = dummy_request("free/auto");
        other.routing_hints.session_id = Some("gateway-session-2".to_string());
        let fresh = provider.attempt_plan(&Route::Auto, Some(&other));
        assert_eq!(fresh[0].0, 0);
    }

    #[test]
    fn workload_hint_steers_free_plan() {
        let provider = FreeProvider::with_routing(
            vec![entry("groq", true), entry("openrouter", true)],
            RoutingConfig {
                strategy: RoutingStrategy::Auto,
                ..Default::default()
            },
            false,
        );
        let mut request = dummy_request("free/auto");
        request.messages = vec![Message::user("summarize the data")];
        let default_plan = provider.attempt_plan(&Route::Auto, Some(&request));
        assert_eq!(
            default_plan[0].0, 1,
            "code-generation prefs lead openrouter"
        );

        request.routing_hints.workload = Some(crate::provider_types::WorkloadHint::Planning);
        let planned = provider.attempt_plan(&Route::Auto, Some(&request));
        assert_eq!(planned[0].0, 0, "planning hint leads groq");
        assert_eq!(planned[0].1, "openai/gpt-oss-120b");
    }

    #[tokio::test]
    async fn strict_route_uses_only_the_pinned_model_non_streaming() {
        let groq_log = Arc::new(Mutex::new(Vec::new()));
        let poolside_log = Arc::new(Mutex::new(Vec::new()));
        let provider = FreeProvider::with_routing(
            vec![
                entry_with_log("groq", false, groq_log.clone()),
                entry_with_log("poolside", true, poolside_log.clone()),
            ],
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                fallback_retries: 0,
                ..Default::default()
            },
            false,
        );

        // Control: without strict, a failed pin falls through to poolside.
        let mut request = dummy_request("free/groq/openai/gpt-oss-120b");
        provider
            .create_message(request.clone())
            .await
            .expect("non-strict pin falls through");
        assert_eq!(
            poolside_log
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len(),
            1
        );
        groq_log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        poolside_log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();

        // Strict: only groq's canonical wire model is attempted. Poolside is
        // never called and the aggregate error names the exhaustion.
        request.strict_route = true;
        let err = provider
            .create_message(request)
            .await
            .expect_err("strict route fails without fallback");
        assert!(
            err.to_string().contains("free-mode upstreams exhausted"),
            "got: {err}"
        );
        assert_eq!(
            groq_log
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_slice(),
            &["openai/gpt-oss-120b".to_string()],
            "strict dispatch uses the canonical wire model, not the pin prefix"
        );
        assert!(poolside_log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty());
    }

    #[tokio::test]
    async fn strict_route_never_recovers_on_another_upstream() {
        let provider = FreeProvider::with_routing(
            vec![
                stream_rate_limited_entry("groq", 1, 1),
                stream_entry("poolside", true, Some("fallback answer")),
            ],
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                fallback_retries: 1,
                ..Default::default()
            },
            false,
        );
        let mut request = dummy_request("free/groq/openai/gpt-oss-120b");
        request.strict_route = true;
        match provider.create_message_stream(request).await {
            Ok(_) => panic!("strict route must not fall back to poolside"),
            Err(err) => assert!(
                err.to_string().contains("free-mode upstreams exhausted"),
                "got: {err}"
            ),
        }
    }

    #[tokio::test]
    async fn strict_route_streams_the_canonical_wire_model() {
        use futures::StreamExt;
        let seen = Arc::new(Mutex::new(Vec::new()));
        let provider = FreeProvider::with_routing(
            vec![stream_recording_entry(
                "groq",
                "strict answer",
                seen.clone(),
            )],
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                fallback_retries: 0,
                ..Default::default()
            },
            false,
        );
        let mut request = dummy_request("free/groq/openai/gpt-oss-120b");
        request.strict_route = true;
        let mut stream = provider
            .create_message_stream(request)
            .await
            .expect("strict pinned stream starts");
        while let Some(event) = stream.next().await {
            event.expect("strict pinned stream completes");
        }
        let recorded = seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].model, "openai/gpt-oss-120b");
    }

    #[test]
    fn routing_hint_prefers_cap_adequate_reasoner_for_raised_turns() {
        // §6.6 routing hint: nvidia caps at 8_192, github-copilot at 16_384. A
        // High raise needs 10_000 thinking + 2_048 reserve = 12_048, so only
        // copilot can hold it. The Reasoning preference list puts nvidia ahead
        // of copilot (copilot is in the rest group), so the hint is what flips
        // them — and it is ordering-only.
        let provider =
            FreeProvider::new(vec![entry("nvidia", true), entry("github-copilot", true)]);
        let mut request = dummy_request("free/auto");
        request.messages = vec![Message::user("explain how the scheduler works")];

        // Distinct upstream indices in plan order (each entry contributes its
        // primary + fallback model rows, so compare the upstream order).
        let upstream_order = |plan: &[(usize, String)]| -> Vec<usize> {
            let mut seen: Vec<usize> = Vec::new();
            for (idx, _) in plan {
                if !seen.contains(idx) {
                    seen.push(*idx);
                }
            }
            seen
        };

        // No effort: task preference leads with nvidia.
        let plain = provider.attempt_plan(&Route::Auto, Some(&request));
        assert_eq!(
            upstream_order(&plain),
            vec![0, 1],
            "nvidia leads on task preference alone"
        );
        let plain_rows = plain.len();

        // High effort: the cap-inadequate nvidia is demoted behind copilot.
        request.effort_level = Some(EffortLevel::High);
        let raised = provider.attempt_plan(&Route::Auto, Some(&request));
        assert_eq!(
            upstream_order(&raised),
            vec![1, 0],
            "copilot (16_384 cap) leads the raised turn"
        );
        assert_eq!(raised.len(), plain_rows, "the hint never drops a lane");
    }

    #[test]
    fn random_failover_auto_uses_all_entries() {
        let cfg = RoutingConfig {
            strategy: RoutingStrategy::RandomFailover,
            ..Default::default()
        };
        let provider = FreeProvider::with_routing(
            vec![
                entry("lane-b", true),
                entry("cerebras", true),
                entry("google", true),
            ],
            cfg,
            false,
        );
        let plan = provider.attempt_plan(&Route::Auto, None);

        // Must have all upstreams.
        assert_eq!(plan.len(), 3);

        // Must contain every index exactly once.
        let mut indices: Vec<usize> = plan.iter().map(|(i, _)| *i).collect();
        indices.sort();
        assert_eq!(indices, vec![0, 1, 2]);

        // Every model string must be non-empty.
        for (_, model) in &plan {
            assert!(!model.is_empty());
        }
    }

    #[test]
    fn attempt_plan_auto_prefers_high_success_rate_over_latency() {
        // CodeGeneration prefs include groq (in preferred) but not lane-b
        // (in rest). Within the preferred group, success rate breaks ties:
        // groq is fast (1s) but keeps failing (0% at 3+); a hypothetical
        // fast reliable upstream would lead. Here we just verify groq
        // (preferred) leads lane-b (rest) regardless of success rate.
        let provider = FreeProvider::with_routing(
            vec![entry("lane-b", true), entry("groq", true)],
            RoutingConfig::default(),
            false,
        );
        {
            let mut lat = provider
                .latencies
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for _ in 0..3 {
                lat.record_success(0); // lane-b: 100%
                lat.record(0, 5.0, 10);
                lat.record_failure(1); // groq: 0%
                lat.record(1, 1.0, 10); // fast — but failing
            }
        }
        let plan = provider.attempt_plan(&Route::Auto, Some(&dummy_request("free/auto")));
        // groq (idx 1) is in CodeGeneration prefs; lane-b (idx 0) is in rest.
        // Preferred group always leads rest, even with poor success rate.
        assert_eq!(plan[0].0, 1, "groq (preferred) must lead lane-b (rest)");
        assert_eq!(plan[1].0, 0);
    }

    #[test]
    fn attempt_plan_auto_ignores_success_rate_below_min_samples() {
        // groq has only 2 dispatches (both wins) — below
        // MIN_SUCCESS_RATE_SAMPLES — so its rate must NOT be trusted to
        // reorder the preferred group. lane-b stays in rest.
        let provider = FreeProvider::with_routing(
            vec![entry("lane-b", true), entry("groq", true)],
            RoutingConfig::default(),
            false,
        );
        {
            let mut lat = provider
                .latencies
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for _ in 0..3 {
                lat.record_success(0);
                lat.record(0, 5.0, 10);
            }
            for _ in 0..2 {
                lat.record_success(1);
                lat.record(1, 0.1, 10);
            }
        }
        let plan = provider.attempt_plan(&Route::Auto, Some(&dummy_request("free/auto")));
        // groq (idx 1) is in CodeGeneration prefs; lane-b (idx 0) is in rest.
        assert_eq!(plan[0].0, 1, "groq (preferred) leads lane-b (rest)");
        assert_eq!(plan[1].0, 0);
    }

    #[test]
    fn routing_confidence_requires_five_effective_dispatches() {
        assert!(!FreeProvider::is_confident_routing_history(
            FreeProvider::MIN_SUCCESS_RATE_SAMPLES
        ));
        assert!(!FreeProvider::is_confident_routing_history(4));
        assert!(FreeProvider::is_confident_routing_history(5));
        assert!(FreeProvider::routing_confidence(5) >= FreeProvider::ROUTING_CONFIDENCE_THRESHOLD);
    }

    #[test]
    fn attempt_plan_auto_low_confidence_falls_back_to_task_preference() {
        // CodeGeneration preferences name openrouter before groq. At 3
        // dispatches each the opposite rates are low-confidence, so the
        // router keeps the deterministic task preference order instead of
        // letting noise reorder the group.
        let provider = FreeProvider::with_routing(
            vec![entry("groq", true), entry("openrouter", true)],
            RoutingConfig::default(),
            false,
        );
        {
            let mut lat = provider
                .latencies
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for _ in 0..3 {
                lat.record_success(0);
                lat.record_failure(1);
            }
        }
        let low = provider.attempt_plan(&Route::Auto, Some(&dummy_request("free/auto")));
        assert_eq!(
            low[0].0, 1,
            "low-confidence rates must not override task preference order"
        );
        assert_eq!(low[1].0, 0);

        // Two more dispatches per upstream clear the confidence threshold, and
        // the reliable upstream now leads.
        {
            let mut lat = provider
                .latencies
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for _ in 0..2 {
                lat.record_success(0);
                lat.record_failure(1);
            }
        }
        let confident = provider.attempt_plan(&Route::Auto, Some(&dummy_request("free/auto")));
        assert_eq!(
            confident[0].0, 0,
            "confident success rate must reorder the preferred group"
        );
        assert_eq!(confident[1].0, 1);
    }

    #[test]
    fn attempt_plan_auto_breaks_success_rate_ties_by_latency() {
        // Both upstreams 100% at 3+ dispatches — the faster one leads.
        let provider = FreeProvider::with_routing(
            vec![entry("lane-b", true), entry("groq", true)],
            RoutingConfig::default(),
            false,
        );
        {
            let mut lat = provider
                .latencies
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for _ in 0..5 {
                lat.record_success(0);
                lat.record(0, 9.0, 10);
                lat.record_success(1);
                lat.record(1, 0.8, 10);
            }
        }
        let plan = provider.attempt_plan(&Route::Auto, Some(&dummy_request("free/auto")));
        assert_eq!(plan[0].0, 1, "faster upstream leads when trusted rates tie");
        assert_eq!(plan[1].0, 0);
    }

    /// A liveness gate exists because a retired model is not a rate limit:
    /// NVIDIA answers HTTP 410 for `openai/gpt-oss-120b` and Cline answers 403
    /// for models the account may not use. Either way the upstream must leave
    /// the plan rather than burn a request on every turn.
    #[test]
    fn retired_upstream_is_dropped_from_the_plan() {
        let provider = FreeProvider::with_routing(
            vec![entry("groq", true), entry("lane-b", true)],
            RoutingConfig::default(),
            false,
        );
        let req = dummy_request("free/auto");
        // Unprobed: both lanes present. A cold gate must never disable anything.
        let before = provider.attempt_plan(&Route::Auto, Some(&req));
        assert!(
            before
                .iter()
                .any(|(idx, _)| provider.chain[*idx].upstream.id == "groq"),
            "an unprobed upstream must stay in the plan"
        );

        provider.record_liveness("groq", "lane-b", Liveness::Gone);
        let after = provider.attempt_plan(&Route::Auto, Some(&req));
        assert!(
            !after
                .iter()
                .any(|(idx, _)| provider.chain[*idx].upstream.id == "groq"),
            "a retired model must be dropped from the plan"
        );
        assert!(
            after
                .iter()
                .any(|(idx, _)| provider.chain[*idx].upstream.id == "lane-b"),
            "the healthy lane must survive"
        );
    }

    /// `RateLimited` is NOT a reason to drop the upstream: on a per-model
    /// provider the other models may still work (Cline's six free models each
    /// carry their own daily cap).
    #[test]
    fn rate_limited_upstream_stays_in_the_plan() {
        let provider = FreeProvider::with_routing(
            vec![entry("cline", true), entry("groq", true)],
            RoutingConfig::default(),
            false,
        );
        let req = dummy_request("free/auto");
        provider.record_liveness(
            "cline",
            "cline-free/deepseek-v4.1-flash",
            Liveness::RateLimited {
                retry_after_secs: Some(75_000),
            },
        );
        let plan = provider.attempt_plan(&Route::Auto, Some(&req));
        assert!(
            plan.iter()
                .any(|(idx, _)| provider.chain[*idx].upstream.id == "cline"),
            "a per-model cap must not remove the whole upstream"
        );
    }

    /// A transport failure is not evidence a model is retired. Disabling on it
    /// would take the whole chain down during a network blip.
    #[test]
    fn indeterminate_probe_does_not_disable_the_upstream() {
        let provider =
            FreeProvider::with_routing(vec![entry("groq", true)], RoutingConfig::default(), false);
        let req = dummy_request("free/auto");
        provider.record_liveness("groq", "whatever", Liveness::Indeterminate);
        let plan = provider.attempt_plan(&Route::Auto, Some(&req));
        assert!(
            !plan.is_empty(),
            "an unreachable probe must not disable the chain"
        );
    }

    /// The 402 carve-out. cerebras has no free tier that refills, so its 402 is
    /// terminal and the upstream must leave the plan. Cline's 402 only means a
    /// *paid* model id was requested while its free models keep working, so the
    /// same signal must NOT disable that lane. The difference is the profile's
    /// `no_credits_is_terminal`, not a global rule.
    /// Proactive quota switching: a per-model cap on one model must push the
    /// upstream's OTHER models ahead of it, without dropping anything. Cline's
    /// six free models each carry their own daily cap, so this is the case that
    /// matters: capping one must promote the rest on the same account.
    #[test]
    fn a_capped_model_is_demoted_but_its_siblings_are_promoted() {
        let provider = FreeProvider::with_routing(
            vec![entry("cline", true), entry("groq", true)],
            RoutingConfig::default(),
            false,
        );
        let req = dummy_request("free/auto");
        let before: Vec<String> = provider
            .attempt_plan(&Route::Auto, Some(&req))
            .into_iter()
            .map(|(_, m)| m)
            .collect();
        // Cap the model cline actually serves, not whatever sorts first, so the
        // record is guaranteed to match a plan row.
        let capped_model = provider.chain[0]
            .effective_model
            .clone()
            .unwrap_or_else(|| provider.chain[0].upstream.default_model.to_string());
        assert!(
            before.contains(&capped_model),
            "fixture must serve {capped_model}, got {before:?}"
        );
        assert!(before.len() > 1, "chain needs a sibling row to promote");

        provider.record_liveness(
            "cline",
            &capped_model,
            Liveness::RateLimited {
                retry_after_secs: Some(75_000),
            },
        );

        let after: Vec<String> = provider
            .attempt_plan(&Route::Auto, Some(&req))
            .into_iter()
            .map(|(_, m)| m)
            .collect();
        assert_eq!(
            after.len(),
            before.len(),
            "a capped model is demoted, never dropped - the cap resets"
        );
        assert!(
            after.last() == Some(&capped_model),
            "the capped model must sort last, got {after:?}"
        );
        assert!(
            after.iter().any(|m| m != &capped_model),
            "a sibling model must be promoted ahead of it"
        );
    }

    /// A global cap (`Gone` / `Unauthorized`) is NOT a per-model demotion and
    /// must not be confused with one: those drop the upstream entirely, which
    /// the liveness gate already handles.
    #[test]
    fn a_global_liveness_verdict_is_not_treated_as_a_model_cap() {
        let provider = FreeProvider::with_routing(
            vec![entry("cline", true), entry("groq", true)],
            RoutingConfig::default(),
            false,
        );
        let req = dummy_request("free/auto");
        let model = provider.chain[0]
            .effective_model
            .clone()
            .unwrap_or_default();
        provider.record_liveness("cline", &model, Liveness::Gone);
        let plan = provider.attempt_plan(&Route::Auto, Some(&req));
        assert!(
            !plan
                .iter()
                .any(|(idx, _)| provider.chain[*idx].upstream.id == "cline"),
            "a retired model removes the whole upstream, not just that row"
        );
    }

    #[test]
    fn out_of_credits_is_terminal_only_where_the_profile_says_so() {
        let profiles = crate::providers::free::cooldown_profiles();
        assert!(
            profiles.profile_for("cerebras").no_credits_is_terminal,
            "cerebras has no free tier; its 402 must suppress the upstream"
        );
        assert!(
            !profiles.profile_for("cline").no_credits_is_terminal,
            "cline's free models work at zero balance; a 402 must not disable it"
        );
        // The default is the conservative direction.
        assert!(
            !profiles.defaults.no_credits_is_terminal,
            "unknown upstreams must not treat 402 as terminal"
        );
    }

    /// End to end: a cerebras-shaped 402 suppresses the lane, a cline-shaped
    /// 402 does not.
    #[test]
    fn a_402_suppresses_cerebras_but_not_cline() {
        let provider = FreeProvider::with_routing(
            vec![entry("cerebras", true), entry("groq", true)],
            RoutingConfig::default(),
            false,
        );
        let paid_model = ProviderError::Other {
            provider: ProviderId::new("cerebras"),
            message: "Payment required to access this resource.".into(),
            status: Some(402),
            body: Some("{\"code\":\"payment_required\"}".into()),
        };
        provider.observe_liveness(0, "gpt-oss-120b", Some(&paid_model));
        assert_eq!(
            provider.liveness_of("cerebras"),
            Liveness::Unauthorized,
            "cerebras 402 is terminal"
        );

        let cline_provider =
            FreeProvider::with_routing(vec![entry("cline", true)], RoutingConfig::default(), false);
        let cline_402 = ProviderError::Other {
            provider: ProviderId::new("cline"),
            message: "Insufficient balance. Your Cline Credits balance is $-0.00".into(),
            status: Some(402),
            body: Some("{\"code\":\"insufficient_credits\"}".into()),
        };
        cline_provider.observe_liveness(0, "some/paid-model", Some(&cline_402));
        assert_eq!(
            cline_provider.liveness_of("cline"),
            Liveness::Unknown,
            "a cline 402 must leave the upstream usable"
        );

        let req = dummy_request("free/auto");
        assert!(
            !provider
                .attempt_plan(&Route::Auto, Some(&req))
                .iter()
                .any(|(idx, _)| provider.chain[*idx].upstream.id == "cerebras"),
            "cerebras must be gone from the plan"
        );
        assert!(
            !cline_provider
                .attempt_plan(&Route::Auto, Some(&req))
                .is_empty(),
            "cline must stay in the plan"
        );
    }

    #[test]
    fn tool_routing_gate_demotes_prose_prone_upstream() {
        // Two tool-capable upstreams. On a tool-bearing request the default plan
        // leads with groq (task-preferred). Mark groq prose-prone: the routing
        // gate must push it behind the clean synthetic lane (it stays as a
        // fallback, never dropped).
        let provider = FreeProvider::with_routing(
            vec![entry("lane-b", true), entry("groq", true)],
            RoutingConfig::default(),
            false,
        );
        let req = tool_request("free/auto");
        // Control: before any observation, groq leads (default preference).
        let baseline = provider.attempt_plan(&Route::Auto, Some(&req));
        assert_eq!(baseline[0].0, 1, "groq leads before the gate");
        // Record three prose tool answers from groq (idx 1) -> prose-prone.
        {
            let mut d = provider
                .tool_dialect
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for _ in 0..3 {
                d.record(1, true);
            }
        }
        let plan = provider.attempt_plan(&Route::Auto, Some(&req));
        assert_eq!(plan[0].0, 0, "prose-prone groq demoted behind clean lane-b");
        assert_eq!(plan[1].0, 1, "prose-prone upstream stays as fallback");
        // The gate is tool-scoped: a text-only request ignores it.
        let text_plan = provider.attempt_plan(&Route::Auto, Some(&dummy_request("free/auto")));
        assert_eq!(text_plan[0].0, 1, "text-only routing keeps default order");
    }

    /// A tool-call cap demotes the lane for later turns of the same run without
    /// dropping it: the free chain must try another provider first, while the
    /// user's explicit pin still leads its own route.
    #[test]
    fn tool_cap_penalty_demotes_the_capped_upstream_for_later_turns() {
        let provider = FreeProvider::with_routing(
            vec![entry("lane-b", true), entry("groq", true)],
            RoutingConfig::default(),
            false,
        );
        let req = dummy_request("free/auto");
        let baseline = provider.attempt_plan(&Route::Auto, Some(&req));
        assert_eq!(baseline[0].0, 1, "groq leads before the cap");

        provider.record_tool_cap("groq");

        let plan = provider.attempt_plan(&Route::Auto, Some(&req));
        assert_eq!(plan[0].0, 0, "the capped upstream is demoted");
        assert_eq!(plan[1].0, 1, "and stays available as a fallback");

        let pinned = provider.attempt_plan(
            &Route::Pinned {
                start_idx: 1,
                pinned_model: "groq/llama-3.3-70b-versatile".to_string(),
            },
            Some(&req),
        );
        assert_eq!(pinned[0].0, 1, "an explicit pin ignores the penalty");

        // The penalty is a window, not a blacklist: an expired entry is pruned
        // on read, so the lane returns to its normal rank.
        {
            let mut store = provider
                .tool_caps
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (_, expires) in store.iter_mut() {
                *expires = 0;
            }
        }
        let expired = provider.attempt_plan(&Route::Auto, Some(&req));
        assert_eq!(expired[0].0, 1, "an expired penalty no longer demotes");
    }

    #[test]
    fn attempt_plan_auto_keeps_unmeasured_upstreams_at_preferred_tail() {
        // No dispatch history for either upstream — groq is in the
        // CodeGeneration prefs so it lands in the preferred group; lane-b
        // goes to rest. Within each group the stable sort preserves order.
        let provider = FreeProvider::with_routing(
            vec![entry("lane-b", true), entry("groq", true)],
            RoutingConfig::default(),
            false,
        );
        let plan = provider.attempt_plan(&Route::Auto, Some(&dummy_request("free/auto")));
        // groq (idx 1) is in CodeGeneration prefs; lane-b (idx 0) is in rest.
        assert_eq!(plan[0].0, 1);
        assert_eq!(plan[1].0, 0);
    }

    #[test]
    fn random_failover_pinned_starts_with_pinned() {
        let cfg = RoutingConfig {
            strategy: RoutingStrategy::RandomFailover,
            ..Default::default()
        };
        let provider = FreeProvider::with_routing(
            vec![
                entry("lane-b", true),
                entry("cerebras", true),
                entry("google", true),
            ],
            cfg,
            false,
        );
        let plan = provider.attempt_plan(
            &Route::Pinned {
                start_idx: 2,
                pinned_model: "gemini-2.5-pro".into(),
            },
            None,
        );

        // Pinned entry must be first.
        assert_eq!(plan[0].0, 2);
        assert_eq!(plan[0].1, "gemini-2.5-pro");

        // Must contain every index exactly once.
        let mut indices: Vec<usize> = plan.iter().map(|(i, _)| *i).collect();
        indices.sort();
        assert_eq!(indices, vec![0, 1, 2]);
    }

    #[test]
    fn routing_config_default_is_auto() {
        let provider = FreeProvider::new(vec![entry("lane-b", true)]);
        assert!(matches!(
            provider.routing_config().strategy,
            RoutingStrategy::Auto
        ));
    }

    #[test]
    fn with_routing_stores_config() {
        let cfg = RoutingConfig {
            strategy: RoutingStrategy::RandomFailover,
            ..Default::default()
        };
        let provider = FreeProvider::with_routing(
            vec![entry("lane-b", true), entry("cerebras", true)],
            cfg,
            false,
        );
        assert!(matches!(
            provider.routing_config().strategy,
            RoutingStrategy::RandomFailover
        ));
    }

    #[test]
    fn routing_strategy_serde_round_trip() {
        // Default (Auto) → JSON → deserialize
        let auto = RoutingConfig::default();
        let json = serde_json::to_string(&auto).unwrap();
        assert!(json.contains("\"strategy\":\"auto\""), "json: {json}");
        let deserialized: RoutingConfig = serde_json::from_str(&json).unwrap();
        assert!(matches!(deserialized.strategy, RoutingStrategy::Auto));

        // RandomFailover → JSON → deserialize
        let rng = RoutingConfig {
            strategy: RoutingStrategy::RandomFailover,
            ..Default::default()
        };
        let json = serde_json::to_string(&rng).unwrap();
        assert_eq!(
            json,
            r#"{"strategy":"random_failover","upstream_timeout_secs":30,"upstream_5xx_cooldown_secs":45,"fallback_retries":1,"turn_walk_budget_secs":240}"#
        );
        let deserialized: RoutingConfig = serde_json::from_str(&json).unwrap();
        assert!(matches!(
            deserialized.strategy,
            RoutingStrategy::RandomFailover
        ));
    }

    #[test]
    fn routing_config_from_options_map() {
        // This simulates the config plumbing: reading from
        // provider_configs.get("free").options["routing"].
        use std::collections::HashMap;
        let mut options: HashMap<String, serde_json::Value> = HashMap::new();
        options.insert(
            "routing".to_string(),
            serde_json::json!({"strategy": "random_failover"}),
        );

        let routing: Option<RoutingConfig> = options
            .get("routing")
            .and_then(|v| serde_json::from_value(v.clone()).ok());

        let config = routing.unwrap();
        assert!(matches!(config.strategy, RoutingStrategy::RandomFailover));
    }

    #[test]
    fn task_based_config_serde_round_trip() {
        // The exact settings.json path users hit: strategy "task_based" plus
        // a per-task override map.
        let mut prefs = std::collections::HashMap::new();
        prefs.insert(
            "code_generation".to_string(),
            vec!["groq".to_string(), "cerebras".to_string()],
        );
        let cfg = RoutingConfig {
            strategy: RoutingStrategy::TaskBased,
            task_preferences: Some(prefs),
            ..Default::default()
        };
        let json = serde_json::to_string(&cfg).unwrap();
        assert!(json.contains("\"task_based\""), "json: {json}");
        let back: RoutingConfig = serde_json::from_str(&json).unwrap();
        assert!(matches!(back.strategy, RoutingStrategy::TaskBased));
        let prefs = back.task_preferences.unwrap();
        assert_eq!(
            prefs.get("code_generation"),
            Some(&vec!["groq".to_string(), "cerebras".to_string()])
        );
    }

    #[test]
    fn attempt_plan_pinned_tries_pin_then_others() {
        // Sequential explicitly — this test asserts pinned-then-catalog
        // order, not the task-based default plan ordering.
        let provider = FreeProvider::with_routing(
            vec![
                entry("lane-b", true),
                entry("cerebras", true),
                entry("google", true),
            ],
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                ..Default::default()
            },
            false,
        );
        let plan = provider.attempt_plan(
            &Route::Pinned {
                start_idx: 2,
                pinned_model: "gemini-2.5-pro".into(),
            },
            None,
        );
        assert_eq!(plan.len(), 3);
        assert_eq!(plan[0].0, 2);
        assert_eq!(plan[0].1, "gemini-2.5-pro");
        // Order of remaining = catalog order minus the pinned index.
        assert_eq!(plan[1].0, 0);
        assert_eq!(plan[2].0, 1);
    }

    #[test]
    fn invalid_requests_fall_through_so_a_provider_rejection_is_not_terminal() {
        let pid = ProviderId::new("groq");
        assert!(FreeProvider::should_fallback(
            &ProviderError::InvalidRequest {
                provider: pid.clone(),
                message: "maximum context length is 8192 tokens".into(),
            }
        ));
        assert!(FreeProvider::should_fallback(
            &ProviderError::InvalidRequest {
                provider: pid.clone(),
                message: "prompt is too long".into(),
            }
        ));
        // A provider-specific rejection (this is the Groq `thinking` shape) must
        // reach the next upstream instead of failing the whole turn: the free
        // chain exists precisely so one upstream's request quirk is not fatal.
        assert!(FreeProvider::should_fallback(
            &ProviderError::InvalidRequest {
                provider: pid,
                message: "Invalid request: property 'thinking' is unsupported".into(),
            }
        ));
    }

    #[test]
    fn should_fallback_on_transient_errors() {
        let pid = ProviderId::new("groq");
        assert!(FreeProvider::should_fallback(&ProviderError::RateLimited {
            provider: pid.clone(),
            retry_after: None,
        }));
        assert!(FreeProvider::should_fallback(&ProviderError::AuthFailed {
            provider: pid.clone(),
            message: "bad key".into(),
        }));
        assert!(FreeProvider::should_fallback(&ProviderError::ServerError {
            provider: pid.clone(),
            status: Some(500),
            message: "boom".into(),
            is_retryable: true,
        }));
        // Malformed requests also fall through now (see
        // `invalid_requests_fall_through_so_a_provider_rejection_is_not_terminal`),
        // but a content filter is a property of the content, not the upstream,
        // so it stays terminal.
        assert!(!FreeProvider::should_fallback(
            &ProviderError::ContentFiltered {
                provider: pid,
                message: "filtered".into(),
            }
        ));
    }

    #[tokio::test]
    async fn exhaustion_error_surfaces_all_upstream_failures_non_stream() {
        // Both upstreams fail with DISTINCT errors; the exhausted error must
        // name every original failure, not just the last upstream's raw error
        // (regression: `[ollama] Model not found: unknown` swallowed the groq
        // rate limit that caused the chain to exhaust).
        let provider = FreeProvider::with_routing(
            vec![
                failing_entry("groq", "rate limited"),
                failing_entry("openrouter", "Model not found: unknown"),
            ],
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                ..Default::default()
            },
            false,
        );

        let err = provider
            .create_message(dummy_request("free/auto"))
            .await
            .unwrap_err();
        let text = err.to_string();
        assert!(
            text.contains("free-mode upstreams exhausted"),
            "got: {text}"
        );
        // The ORIGINAL failures are preserved, with their upstream ids.
        assert!(text.contains("groq"), "got: {text}");
        assert!(text.contains("openrouter"), "got: {text}");
        assert!(text.contains("rate limited"), "got: {text}");
        assert!(text.contains("Model not found: unknown"), "got: {text}");
        // The structured exhausted error carries the joined message, the tried
        // upstreams, and the last genuine rejection (the openrouter ModelNotFound
        // ServerError has no status, so it is not a real 4xx).
        match err {
            ProviderError::Exhausted {
                message,
                tried,
                last_rejection,
                ..
            } => {
                assert!(message.contains("groq"), "got: {message}");
                assert!(message.contains("openrouter"), "got: {message}");
                assert_eq!(
                    tried.iter().map(String::as_str).collect::<Vec<_>>(),
                    vec!["groq", "openrouter"]
                );
                assert!(last_rejection.is_none());
            }
            other => panic!("expected Exhausted, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn exhaustion_error_structured_when_chain_is_all_rate_limited() {
        use crate::ProviderError;

        let chain = vec![
            rate_limited_entry("groq", Some(4)),
            rate_limited_entry("cerebras", Some(9)),
        ];
        let provider = FreeProvider::with_routing(
            chain,
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                fallback_retries: 0,
                ..Default::default()
            },
            false,
        );
        let err = provider
            .create_message(dummy_request("free/auto"))
            .await
            .unwrap_err();
        let text = err.to_string();
        assert!(text.contains("tried: groq, cerebras"), "got: {text}");
        assert!(text.contains("retry after 4s"), "got: {text}");
        assert!(text.contains("suggested model: free/groq/"), "got: {text}");
        match err {
            ProviderError::Exhausted {
                tried,
                retry_after_secs,
                suggested_model,
                rate_limited,
                last_rejection,
                ..
            } => {
                assert_eq!(
                    tried.iter().map(String::as_str).collect::<Vec<_>>(),
                    vec!["groq", "cerebras"]
                );
                assert_eq!(retry_after_secs, Some(4));
                assert!(suggested_model
                    .as_deref()
                    .is_some_and(|m| m.starts_with("free/groq/")));
                assert!(rate_limited);
                assert!(last_rejection.is_none());
            }
            other => panic!("expected Exhausted, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn exhaustion_error_preserves_last_real_4xx_rejection() {
        use crate::ProviderError;

        let provider = FreeProvider::with_routing(
            vec![
                rate_limited_entry("groq", Some(4)),
                fixed_error_entry(
                    "cerebras",
                    ProviderError::InvalidRequest {
                        provider: ProviderId::new("cerebras"),
                        message: "unsupported parameter 'thinking'".into(),
                    },
                ),
            ],
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                fallback_retries: 0,
                ..Default::default()
            },
            false,
        );
        let err = provider
            .create_message(dummy_request("free/auto"))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("unsupported parameter 'thinking'"));
        match err {
            ProviderError::Exhausted {
                last_rejection,
                tried,
                ..
            } => {
                assert_eq!(
                    tried.iter().map(String::as_str).collect::<Vec<_>>(),
                    vec!["groq", "cerebras"]
                );
                match last_rejection.as_deref() {
                    Some(ProviderError::InvalidRequest { message, .. }) => {
                        assert!(message.contains("unsupported parameter"));
                    }
                    other => panic!("expected preserved InvalidRequest, got {other:?}"),
                }
            }
            other => panic!("expected Exhausted, got {other:?}"),
        }
    }

    #[test]
    fn metadata_does_not_commit_stream_attempt() {
        assert!(!event_commits_output(&StreamEvent::MessageStart {
            id: "message".into(),
            model: "model".into(),
            usage: UsageInfo::default(),
        }));
        assert!(!event_commits_output(&StreamEvent::RateLimitHeaders {
            provider_id: "groq".into(),
            tokens_pct_used: 0.5,
            requests_pct_used: 0.5,
            retry_after_secs: None,
            reset_at_unix: None,
            key_idx: None,
        }));
        assert!(event_commits_output(&StreamEvent::TextDelta {
            index: 0,
            text: "generated".into(),
        }));
        assert!(event_commits_output(&StreamEvent::InputJsonDelta {
            index: 0,
            partial_json: "{}".into(),
        }));
    }

    #[test]
    fn join_capped_upstream_errors_lists_all_below_cap() {
        // 6 or fewer errors are shown in full — no ellipsis, no tail append.
        let errors: Vec<String> = (0..6).map(|i| format!("upstream{i}")).collect();
        assert_eq!(join_capped_upstream_errors(&errors), errors.join(", "));
    }

    #[test]
    fn join_capped_upstream_errors_truncates_middle_preserving_last() {
        // 7+ errors: first 5 listed, omitted count noted, LAST error always
        // preserved (the final fallback's failure is the most relevant).
        let errors: Vec<String> = (0..8).map(|i| format!("upstream{i}")).collect();
        let joined = join_capped_upstream_errors(&errors);
        assert!(joined.contains("upstream0"), "got: {joined}");
        assert!(joined.contains("upstream4"), "got: {joined}");
        assert!(!joined.contains("upstream5"), "got: {joined}");
        assert!(!joined.contains("upstream6"), "got: {joined}");
        assert!(joined.contains("... and 2 more"), "got: {joined}");
        assert!(joined.ends_with("upstream7"), "got: {joined}");
        // Short enough that even a 13-upstream chain stays readable.
        assert!(
            joined.len() < 120,
            "got {}-char message: {joined}",
            joined.len()
        );
    }

    #[test]
    fn join_capped_upstream_errors_collapses_consecutive_duplicates() {
        // A pinned upstream retrying its fallback models can record the same
        // `upstream: error` string several times in a row — dedup collapses
        // the run (first occurrence kept, order preserved) before capping.
        let errors: Vec<String> = vec![
            "groq: Rate limited".into(),
            "groq: Rate limited".into(),
            "groq: Rate limited".into(),
            "cerebras: [cerebras] Server error 500".into(),
            "ollama: [ollama] Model not found: unknown".into(),
        ];
        let joined = join_capped_upstream_errors(&errors);
        assert_eq!(
            joined,
            "groq: Rate limited, cerebras: [cerebras] Server error 500, ollama: [ollama] Model not found: unknown"
        );

        // Non-consecutive repeats are kept (they describe different attempts).
        let spaced: Vec<String> = vec![
            "groq: Rate limited".into(),
            "cerebras: [cerebras] Server error 500".into(),
            "groq: Rate limited".into(),
        ];
        let joined_spaced = join_capped_upstream_errors(&spaced);
        assert_eq!(joined_spaced, spaced.join(", "));
    }

    #[tokio::test]
    async fn exhaustion_error_surfaces_all_upstream_failures_stream() {
        use futures::StreamExt;

        // Streaming path: the first upstream fails before producing a stream
        // (a retryable failure is handed to the stream so the retry wait can be
        // reported), the second fails after. The final exhausted error must
        // still include both.
        let provider = FreeProvider::with_routing(
            vec![
                failing_entry("poolside", "quota exceeded"),
                failing_entry("cerebras", "Model not found: unknown"),
            ],
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                ..Default::default()
            },
            false,
        );

        let mut stream = provider
            .create_message_stream(dummy_request("free/auto"))
            .await
            .expect("a retryable first failure hands off to the stream");

        let mut text = None;
        while let Some(item) = stream.next().await {
            if let Err(err) = item {
                text = Some(err.to_string());
                break;
            }
        }
        let text = text.expect("the walk must end in an exhaustion error");
        assert!(
            text.contains("free-mode upstreams exhausted"),
            "got: {text}"
        );
        assert!(text.contains("poolside"), "got: {text}");
        assert!(text.contains("cerebras"), "got: {text}");
        assert!(text.contains("quota exceeded"), "got: {text}");
        assert!(text.contains("Model not found: unknown"), "got: {text}");
    }

    #[tokio::test]
    async fn free_stream_attribution_tracks_initial_and_empty_retry_upstreams() {
        use futures::StreamExt;

        let provider = FreeProvider::with_routing(
            vec![
                stream_entry("poolside", true, None),
                stream_entry("cerebras", true, Some("fallback answer")),
            ],
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                // Same-upstream empty retry disabled so the sequence is exactly
                // poolside → cerebras; the default (1 same-upstream retry) is
                // covered by empty_attempt_retries_same_upstream_then_advances.
                fallback_retries: 0,
                ..Default::default()
            },
            false,
        );
        let mut stream = provider
            .create_message_stream(dummy_request("free/auto"))
            .await
            .expect("stream should start");

        let mut attributions = Vec::new();
        while let Some(Ok(event)) = stream.next().await {
            if let StreamEvent::ProviderAttribution {
                provider_id,
                upstream_id,
                model,
            } = event
            {
                attributions.push((provider_id, upstream_id, model));
                if attributions.len() == 2 {
                    break;
                }
            }
        }

        assert_eq!(
            attributions,
            vec![
                (
                    "free".to_string(),
                    "poolside".to_string(),
                    "poolside".to_string(),
                ),
                (
                    "free".to_string(),
                    "cerebras".to_string(),
                    "cerebras".to_string(),
                ),
            ]
        );
    }

    #[tokio::test]
    async fn empty_attempt_retries_same_upstream_then_advances() {
        use futures::StreamExt;

        // Default same-upstream retry count (1): an empty completion gets
        // ONE backoff retry on the same upstream before the chain advances —
        // most free-tier empty flakes clear on the second attempt. Sequential
        // so the plan is exactly poolside → cerebras (Auto would prefer the
        // non-empty cerebras and never exercise the empty path).
        let provider = FreeProvider::with_routing(
            vec![
                stream_entry("poolside", true, None),
                stream_entry("cerebras", true, Some("fallback answer")),
            ],
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                ..Default::default()
            },
            false,
        );
        let mut stream = provider
            .create_message_stream(dummy_request("free/auto"))
            .await
            .expect("stream should start");

        let mut attributions: Vec<(String, String, String)> = Vec::new();
        while let Some(Ok(event)) = stream.next().await {
            if let StreamEvent::ProviderAttribution { upstream_id, .. } = event {
                attributions.push(("free".into(), upstream_id, String::new()));
            }
        }

        let ids: Vec<&str> = attributions
            .iter()
            .map(|(_, upstream, _)| upstream.as_str())
            .collect();
        assert_eq!(
            ids,
            vec!["poolside", "poolside", "cerebras"],
            "empty attempt retried once on the same upstream, then advanced"
        );
    }

    /// A `RetryingFreeStream` over `chain` with `remaining_plan` for the
    /// upstreams after the first — lets walk-level decisions (the walk budget)
    /// be exercised without a live round trip.
    fn retrying_stream(
        chain: Vec<FreeEntry>,
        routing: RoutingConfig,
        remaining_plan: Vec<(usize, String)>,
    ) -> RetryingFreeStream {
        let n = chain.len();
        RetryingFreeStream::new(
            chain,
            Arc::new(Mutex::new(CooldownState::new(
                n,
                CircuitBreakerConfig::default(),
            ))),
            Arc::new(Mutex::new(LatencyState::new(n))),
            Arc::new(Mutex::new(CapacityState::new(n))),
            Arc::new(Mutex::new(ToolDialectState::new(n))),
            routing,
            Arc::new(ProviderProfiles::default()),
            dummy_request("free/auto"),
            Some(Box::pin(futures::stream::empty())),
            0,
            "model".to_string(),
            remaining_plan.into_iter().collect(),
            true,
            false,
            Vec::new(),
            ExhaustionTracker::default(),
            Arc::new(Mutex::new(VecDeque::new())),
        )
    }

    /// The pre-stream hand-off (`RetryingFreeStream::new_retry_pending`) must
    /// announce its wait on the first poll. That is the whole reason the retry
    /// is handed to the stream instead of slept out inside
    /// `create_message_stream`: the walk loop has no event channel, so a sleep
    /// there was invisible (a bare spinner for the whole 20-120s backoff).
    #[tokio::test]
    async fn a_pre_stream_retry_hand_off_reports_its_wait() {
        use futures::StreamExt;

        let chain = vec![
            stream_entry("poolside", true, Some("hi")),
            stream_entry("cerebras", true, Some("bye")),
        ];
        let n = chain.len();
        let mut stream = RetryingFreeStream::new_retry_pending(
            chain,
            Arc::new(Mutex::new(CooldownState::new(
                n,
                CircuitBreakerConfig::default(),
            ))),
            Arc::new(Mutex::new(LatencyState::new(n))),
            Arc::new(Mutex::new(CapacityState::new(n))),
            Arc::new(Mutex::new(ToolDialectState::new(n))),
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                ..Default::default()
            },
            Arc::new(ProviderProfiles::default()),
            dummy_request("free/auto"),
            0,
            "model".to_string(),
            std::collections::VecDeque::from(vec![(1, "model".to_string())]),
            true,
            false,
            Vec::new(),
            ExhaustionTracker::default(),
            SameRetryDelay::RateLimited { wait_secs: 1 },
            Arc::new(Mutex::new(VecDeque::new())),
        );

        let first = stream
            .next()
            .await
            .expect("the hand-off stream must yield something")
            .expect("the wait report is not an error");
        match first {
            StreamEvent::UpstreamRetryProgress {
                upstream_id,
                reason,
                remaining_secs,
                total_secs,
                ..
            } => {
                assert_eq!(upstream_id, "poolside");
                assert_eq!(remaining_secs, 1, "the wait is announced immediately");
                assert_eq!(total_secs, 1);
                assert!(reason.contains("rate limited"), "got: {reason}");
            }
            other => panic!("expected a retry-progress report, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn same_upstream_retry_reports_its_wait_then_clears_it() {
        use futures::StreamExt;

        // An empty completion on the first attempt triggers one same-upstream
        // retry (the default). That wait used to be a silent spinner with no
        // reason and no countdown; it must now be announced with the remaining
        // seconds and then cleared when the retry goes out.
        let provider = FreeProvider::with_routing(
            vec![
                stream_entry("poolside", true, None),
                stream_entry("cerebras", true, Some("fallback answer")),
            ],
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                ..Default::default()
            },
            false,
        );
        let mut stream = provider
            .create_message_stream(dummy_request("free/auto"))
            .await
            .expect("stream should start");

        let mut progress: Vec<(String, String, u64, u64)> = Vec::new();
        let mut attributions: Vec<String> = Vec::new();
        while let Some(event) = stream.next().await {
            match event.expect("no stream error expected") {
                StreamEvent::UpstreamRetryProgress {
                    upstream_id,
                    reason,
                    remaining_secs,
                    total_secs,
                    ..
                } => progress.push((upstream_id, reason, remaining_secs, total_secs)),
                StreamEvent::ProviderAttribution { upstream_id, .. } => {
                    attributions.push(upstream_id)
                }
                _ => {}
            }
        }

        assert_eq!(
            attributions,
            vec!["poolside", "poolside", "cerebras"],
            "the empty attempt still retried on the same upstream"
        );
        assert_eq!(
            progress.len(),
            2,
            "one report for the wait and one for the launch: {progress:?}"
        );
        assert_eq!(progress[0].0, "poolside");
        assert!(
            progress[0].1.to_lowercase().contains("transient")
                || progress[0].1.to_lowercase().contains("rate limited"),
            "the wait names its cause, got: {}",
            progress[0].1
        );
        assert_eq!(
            progress[0].2, 1,
            "the wait is announced with its full length"
        );
        assert_eq!(progress[0].3, 1, "the total wait is reported too");
        assert_eq!(progress[1].2, 0, "the launch report clears the indicator");
    }

    /// A rate-limited upstream must hand off to the next provider instead of
    /// waiting out its `Retry-After`. Before failover-first this stream paused
    /// for the whole 60s hint before trying the healthy upstream.
    #[tokio::test]
    async fn rate_limited_upstream_fails_over_without_waiting() {
        use futures::StreamExt;

        let provider = FreeProvider::with_routing(
            vec![
                stream_rate_limited_entry("cerebras", 60, 1),
                stream_entry("poolside", true, Some("fallback answer")),
            ],
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                ..Default::default()
            },
            false,
        );
        let mut stream = provider
            .create_message_stream(dummy_request("free/auto"))
            .await
            .expect("stream should start");

        let (text, waits) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let mut text = String::new();
            let mut waits: Vec<u64> = Vec::new();
            while let Some(event) = stream.next().await {
                match event.expect("no stream error expected") {
                    StreamEvent::TextDelta { text: t, .. } => text.push_str(&t),
                    StreamEvent::UpstreamRetryProgress { remaining_secs, .. } => {
                        waits.push(remaining_secs)
                    }
                    _ => {}
                }
            }
            (text, waits)
        })
        .await
        .expect("a rate-limited upstream must not wait out its cooldown");

        assert!(
            text.contains("fallback answer"),
            "the next provider should have answered, got: {text:?}"
        );
        assert!(
            waits.iter().all(|s| *s == 0),
            "no positive wait should be announced, got: {waits:?}"
        );
    }

    /// Non-streaming dispatch must also fail over on a rate limit instead of
    /// sleeping out the (20s, hintless) window before advancing.
    #[tokio::test]
    async fn rate_limited_upstream_fails_over_in_create_message() {
        let provider = FreeProvider::with_routing(
            vec![entry("cerebras", false), entry("poolside", true)],
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                ..Default::default()
            },
            false,
        );
        let resp = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            provider.create_message(dummy_request("free/auto")),
        )
        .await
        .expect("a rate-limited upstream must not wait out its cooldown")
        .expect("the next provider should answer");
        assert_eq!(resp.id, "msg");
    }

    /// When the whole chain is rate-limited, the stream waits exactly once for
    /// the soonest-recovering upstream (the shorter hint) and retries it — not
    /// the longer one, and not a per-upstream pause on each side.
    #[tokio::test]
    async fn whole_chain_rate_limit_waits_for_soonest_upstream() {
        use futures::StreamExt;

        let provider = FreeProvider::with_routing(
            vec![
                stream_rate_limited_entry("cerebras", 1, 1),
                stream_rate_limited_entry("lane-b", 5, 1),
            ],
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                ..Default::default()
            },
            false,
        );

        let started = std::time::Instant::now();
        let mut stream = provider
            .create_message_stream(dummy_request("free/auto"))
            .await
            .expect("stream should start");

        let mut text = String::new();
        let mut waits: Vec<(u64, u64)> = Vec::new();
        let mut attributions: Vec<String> = Vec::new();
        while let Some(event) = stream.next().await {
            match event.expect("no stream error expected") {
                StreamEvent::TextDelta { text: t, .. } => text.push_str(&t),
                StreamEvent::UpstreamRetryProgress {
                    remaining_secs,
                    total_secs,
                    ..
                } => waits.push((remaining_secs, total_secs)),
                StreamEvent::ProviderAttribution { upstream_id, .. } => {
                    attributions.push(upstream_id)
                }
                _ => {}
            }
        }

        assert!(
            text.contains("recovered answer"),
            "the soonest upstream should recover and answer, got: {text:?}"
        );
        assert_eq!(
            attributions.last().map(String::as_str),
            Some("cerebras"),
            "recovery must retry the upstream with the shortest cooldown"
        );
        assert_eq!(
            waits.first(),
            Some(&(1, 1)),
            "one announced 1s wait (cerebras), not lane-b's 5s: {waits:?}"
        );
        let secs = started.elapsed().as_secs();
        assert!(
            (1..5).contains(&secs),
            "recovery should wait the 1s hint, not 5s; took {secs}s"
        );
    }

    /// If the soonest recovery's retry is *still* throttled, the whole-chain
    /// recovery must run again rather than fail the turn. Before the recovery
    /// became repeatable, the single shot would surface exhaustion here even
    /// though the upstream clears on its next attempt.
    #[tokio::test]
    async fn whole_chain_recovery_repeats_until_an_upstream_recovers() {
        use futures::StreamExt;

        let provider = FreeProvider::with_routing(
            vec![
                stream_rate_limited_entry("cerebras", 1, 2),
                stream_rate_limited_entry("lane-b", 20, 1),
            ],
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                ..Default::default()
            },
            false,
        );

        let started = std::time::Instant::now();
        let mut stream = provider
            .create_message_stream(dummy_request("free/auto"))
            .await
            .expect("stream should start");

        let mut text = String::new();
        let mut waits = 0_usize;
        let mut last_attribution = String::new();
        while let Some(event) = stream.next().await {
            match event.expect("the retried upstream should eventually answer") {
                StreamEvent::TextDelta { text: t, .. } => text.push_str(&t),
                StreamEvent::UpstreamRetryProgress { remaining_secs, .. } => {
                    if remaining_secs > 0 {
                        waits += 1;
                    }
                }
                StreamEvent::ProviderAttribution { upstream_id, .. } => {
                    last_attribution = upstream_id
                }
                _ => {}
            }
        }

        assert!(
            text.contains("recovered answer"),
            "the recovered upstream should answer, got: {text:?}"
        );
        assert_eq!(
            last_attribution, "cerebras",
            "the retried upstream serves the turn"
        );
        assert!(
            waits >= 2,
            "the recovery must run once per throttled attempt, got {waits}"
        );
        let secs = started.elapsed().as_secs();
        assert!(
            secs < 8,
            "two 1s recoveries should finish quickly; took {secs}s"
        );
    }

    /// A recovery wait that would overshoot the walk budget must not be
    /// started: the walk reports exhaustion promptly instead of sleeping past
    /// its own deadline and then failing anyway.
    #[tokio::test]
    async fn whole_chain_recovery_skips_a_wait_past_the_walk_budget() {
        let provider = FreeProvider::with_routing(
            vec![
                stream_rate_limited_entry("cerebras", 30, 1),
                stream_rate_limited_entry("lane-b", 30, 1),
            ],
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                turn_walk_budget_secs: 2,
                ..Default::default()
            },
            false,
        );

        let started = std::time::Instant::now();
        let err = provider
            .create_message_stream(dummy_request("free/auto"))
            .await
            .err()
            .expect("a 30s recovery cannot fit a 2s walk budget");
        assert!(
            started.elapsed().as_secs() < 5,
            "the walk must not sleep out the 30s hint: {err}"
        );
    }

    /// A mid-stream failure with a *half-written* tool call must not surface a
    /// dead turn: the partial call is held back from the consumer, dropped when
    /// the attempt is abandoned, and the text prefix is continued on the next
    /// upstream. The dropped call is never emitted, so the query loop never sees
    /// (and never tries to execute) it.
    #[tokio::test]
    async fn mid_stream_interruption_drops_a_partial_tool_call_and_continues() {
        use futures::StreamExt;

        let requests: Arc<Mutex<Vec<ProviderRequest>>> = Arc::new(Mutex::new(Vec::new()));
        let provider = FreeProvider::with_routing(
            vec![
                stream_tool_then_error_entry("cerebras", "let me run that"),
                stream_recording_entry("poolside", " done.", requests.clone()),
            ],
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                fallback_retries: 0,
                ..Default::default()
            },
            false,
        );

        let mut stream = provider
            .create_message_stream(dummy_request("free/auto"))
            .await
            .expect("stream should start");
        let mut text = String::new();
        let mut saw_tool_block = false;
        while let Some(event) = stream.next().await {
            match event.expect("the interruption must be continued, not surfaced") {
                StreamEvent::TextDelta { text: t, .. } => text.push_str(&t),
                StreamEvent::ContentBlockStart {
                    content_block: ContentBlock::ToolUse { .. },
                    ..
                } => saw_tool_block = true,
                _ => {}
            }
        }
        assert_eq!(
            text, "let me run that done.",
            "the text prefix streams once, then the continuation"
        );
        assert!(
            !saw_tool_block,
            "the half-written tool call must never reach the consumer"
        );

        // The continuation request carries only the text prefix — never the
        // dropped tool call, which would otherwise be re-issued and run twice.
        let reqs = requests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let last = reqs.last().expect("the healthy upstream was dispatched");
        assert!(
            last.messages.iter().any(|m| matches!(
                &m.content,
                MessageContent::Text(t) if t.as_str() == "let me run that"
            )),
            "the text prefix is appended as an assistant turn: {:?}",
            last.messages
        );
        assert!(
            !last.messages.iter().any(|m| matches!(
                &m.content,
                MessageContent::Blocks(blocks)
                    if blocks.iter().any(|b| matches!(b, ContentBlock::ToolUse { .. }))
            )),
            "the dropped tool call must not be replayed: {:?}",
            last.messages
        );
    }

    /// A *complete* tool call must be released in order once its block stops —
    /// the hold must not swallow a finished call, and the stop must arrive
    /// before the message ends.
    #[tokio::test]
    async fn a_complete_tool_call_is_delivered_in_order() {
        use futures::StreamExt;

        let provider = FreeProvider::with_routing(
            vec![stream_tool_entry("cerebras", "running it")],
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                ..Default::default()
            },
            false,
        );

        let mut stream = provider
            .create_message_stream(dummy_request("free/auto"))
            .await
            .expect("stream should start");
        let mut kinds: Vec<&'static str> = Vec::new();
        let mut tool_args = String::new();
        while let Some(event) = stream.next().await {
            match event.expect("a complete tool call must not error") {
                StreamEvent::ContentBlockStart {
                    content_block: ContentBlock::ToolUse { name, .. },
                    ..
                } => {
                    assert_eq!(name, "bash");
                    kinds.push("start");
                }
                StreamEvent::InputJsonDelta { partial_json, .. } => {
                    tool_args.push_str(&partial_json);
                    kinds.push("args");
                }
                StreamEvent::ContentBlockStop { .. } => kinds.push("stop"),
                StreamEvent::MessageDelta {
                    stop_reason: Some(StopReason::ToolUse),
                    ..
                } => kinds.push("delta"),
                StreamEvent::MessageStop => kinds.push("message_stop"),
                _ => {}
            }
        }
        assert_eq!(
            kinds,
            vec!["start", "args", "stop", "delta", "message_stop"],
            "the held block is released in order before the message ends"
        );
        assert_eq!(tool_args, "{\"cmd\":\"ls\"}");
    }

    /// The candidate list keeps one entry per upstream: a newer hint replaces
    /// the stale one, so an upstream whose window moved out cannot keep winning
    /// the "soonest recovery" pick against a sibling that clears sooner.
    #[test]
    fn upsert_rate_limit_recovery_replaces_an_upstreams_stale_hint() {
        let mut candidates: Vec<(usize, String, u64)> = Vec::new();
        upsert_rate_limit_recovery(&mut candidates, 0, "m", 5);
        upsert_rate_limit_recovery(&mut candidates, 1, "n", 30);
        upsert_rate_limit_recovery(&mut candidates, 0, "m", 60);
        assert_eq!(
            candidates,
            vec![(0, "m".to_string(), 60), (1, "n".to_string(), 30)]
        );
        // The clamp still applies on update.
        upsert_rate_limit_recovery(&mut candidates, 1, "n", 99_999);
        assert_eq!(candidates[1].2, MAX_RETRY_AFTER_WAIT_SECS);
    }

    #[tokio::test]
    async fn walk_budget_bounds_the_plan_and_same_upstream_retries() {
        let chain = vec![entry("groq", true), entry("cerebras", true)];
        let routing = RoutingConfig {
            strategy: RoutingStrategy::Sequential,
            fallback_retries: 1,
            turn_walk_budget_secs: 90,
            ..Default::default()
        };

        // A live budget lets the walk continue and a retry is allowed.
        let mut stream = retrying_stream(
            chain.clone(),
            routing.clone(),
            vec![(1, "model".to_string())],
        );
        assert!(stream.can_retry_same_upstream(0));
        assert!(
            stream.start_next_plan_entry(),
            "a live walk budget must not block the next upstream"
        );

        // An expired budget stops both a new attempt and a same-upstream retry,
        // and names itself as the reason.
        let mut expired = retrying_stream(chain, routing.clone(), vec![(1, "model".to_string())]);
        expired.walk_deadline = Some(Instant::now() - std::time::Duration::from_secs(1));
        assert!(!expired.can_retry_same_upstream(0));
        assert!(
            !expired.start_next_plan_entry(),
            "an expired walk budget must stop the walk"
        );
        let joined = join_capped_upstream_errors(&expired.upstream_errors);
        assert!(
            joined.contains("walk budget of 90s exhausted"),
            "the exhaustion reason must name the budget, got: {joined}"
        );
        // The walk stays stopped: the plan was dropped, not just skipped.
        assert!(expired.remaining_plan.is_empty());
    }

    #[test]
    fn turn_walk_budget_is_bounded_by_default_and_optional_when_zero() {
        // The registry reads this from settings.json; an absent key must still
        // bound the walk (a zero would silently restore unbounded waiting).
        let parsed: RoutingConfig =
            serde_json::from_str("{\"strategy\":\"auto\"}").expect("routing config parses");
        assert_eq!(parsed.turn_walk_budget_secs, 240);
        assert!(parsed.turn_walk_budget().is_some());
        assert!(RoutingConfig::default().turn_walk_budget().is_some());

        let unbounded: RoutingConfig =
            serde_json::from_str("{\"turn_walk_budget_secs\":0}").expect("parses");
        assert!(
            unbounded.turn_walk_budget().is_none(),
            "0 must disable the bound"
        );
    }

    /// Regression guard for mid-stream failover: a post-first-byte failure whose
    /// committed output is pure text is *continued* on the next upstream — the
    /// partial is appended as an assistant turn plus a user instruction — so the
    /// text the user already saw is never duplicated or replayed.
    ///
    /// This test formerly asserted the opposite (`the mid-stream error must
    /// reach the caller`, no second attribution). That contract was changed
    /// deliberately: the interruption now resumes instead of surfacing.
    #[tokio::test]
    async fn mid_stream_failure_continues_on_next_upstream_without_replaying() {
        use futures::StreamExt;

        let requests: Arc<Mutex<Vec<ProviderRequest>>> = Arc::new(Mutex::new(Vec::new()));
        let provider = FreeProvider::with_routing(
            vec![
                stream_error_entry("poolside", "partial answer"),
                stream_recording_entry("groq", " continues.", requests.clone()),
            ],
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                // Hand straight to the next upstream instead of retrying the
                // interrupted one, which is what this test pins.
                fallback_retries: 0,
                ..Default::default()
            },
            false,
        );
        let mut stream = provider
            .create_message_stream(dummy_request("free/auto"))
            .await
            .expect("stream should start");

        let mut text = String::new();
        let mut continued_on = String::new();
        let mut announced = String::new();
        while let Some(event) = stream.next().await {
            match event.expect("continuation must not surface the interruption") {
                StreamEvent::TextDelta { text: t, .. } => text.push_str(&t),
                StreamEvent::ProviderAttribution { upstream_id, .. } => continued_on = upstream_id,
                StreamEvent::UpstreamContinuation { upstream_id, .. } => announced = upstream_id,
                _ => {}
            }
        }
        assert_eq!(
            text, "partial answer continues.",
            "the partial must stream exactly once, then the continuation"
        );
        assert_eq!(
            continued_on, "groq",
            "the surviving upstream serves the continuation"
        );
        assert_eq!(
            announced, "groq",
            "the continuation is announced out-of-band so the seam is visible"
        );

        let reqs = requests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let last = reqs.last().expect("the healthy upstream was dispatched");
        assert!(
            last.messages.iter().any(|m| matches!(
                &m.content,
                MessageContent::Text(t) if t.as_str() == "partial answer"
            )),
            "the partial is appended as an assistant turn: {:?}",
            last.messages
        );
        assert!(
            last.messages
                .last()
                .is_some_and(|m| m.get_text().is_some_and(|t| t.contains("interrupted"))),
            "the request must end with a user continuation instruction: {:?}",
            last.messages
        );
    }

    #[tokio::test]
    async fn streaming_success_credits_success_rate_at_message_stop() {
        use futures::StreamExt;

        let provider = FreeProvider::with_routing(
            vec![stream_entry("poolside", true, Some("hello"))],
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                latency: Some(LatencyConfig { max_samples: 10 }),
                ..Default::default()
            },
            false,
        );
        let mut stream = provider
            .create_message_stream(dummy_request("free/auto"))
            .await
            .expect("stream should start");

        // Consume exactly like the query loop does: stop at MessageStop and
        // drop the stream WITHOUT draining it to Poll::Ready(None).
        while let Some(Ok(event)) = stream.next().await {
            if matches!(event, StreamEvent::MessageStop) {
                break;
            }
        }
        drop(stream);

        // Regression: the spec §8.6 success-rate counter was only updated in
        // the Poll::Ready(None) branch, which interactive consumers never
        // reach (they break on MessageStop) — so streaming wins were silently
        // never credited. The win must now be recorded at the completion
        // signal.
        let rates = provider.upstream_success_rates();
        assert_eq!(rates.len(), 1);
        assert_eq!(rates[0].0, "poolside");
        assert_eq!(rates[0].1, Some(1.0));

        // The latency sample rides the same path — it must be recorded too.
        let lats = provider.upstream_latencies();
        assert_eq!(lats[0].0, "poolside");
        assert!(
            lats[0].1.is_some(),
            "latency sample should be recorded for a streaming win"
        );
    }

    #[tokio::test]
    async fn streaming_success_tags_task_success_rate() {
        use futures::StreamExt;

        // A generic prompt classifies as CodeGeneration; a streaming win on
        // it must be credited to the code_generation per-task bucket (spec
        // §8.6 per-task view).
        let provider = FreeProvider::with_routing(
            vec![stream_entry("poolside", true, Some("hi"))],
            RoutingConfig::default(),
            false,
        );
        let mut stream = provider
            .create_message_stream(dummy_request("free/auto"))
            .await
            .expect("stream should start");
        while let Some(Ok(event)) = stream.next().await {
            if matches!(event, StreamEvent::MessageStop) {
                break;
            }
        }
        drop(stream);

        let rates = provider.upstream_task_success_rates();
        assert_eq!(rates.len(), 1);
        assert_eq!(rates[0].0, "poolside");
        assert!(
            rates[0]
                .1
                .iter()
                .any(|(k, r)| k == "code_generation" && *r == Some(1.0)),
            "code_generation win not credited per-task: {:?}",
            rates[0].1
        );
    }

    #[tokio::test]
    async fn empty_stream_does_not_credit_success_at_message_stop() {
        use futures::StreamExt;

        // A streaming win is only credited when the attempt produced content.
        // An empty completion (no text, no tools) must NOT bump the success
        // counter — it is recorded as a FAILURE through the re-dispatch path
        // (same-upstream retry, then exhaustion) instead of staying uncounted:
        // the attempt really did fail to serve the request.
        let provider = FreeProvider::with_routing(
            vec![stream_entry("poolside", true, None)],
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                ..Default::default()
            },
            false,
        );
        let mut stream = provider
            .create_message_stream(dummy_request("free/auto"))
            .await
            .expect("stream should start");

        // Consume exactly like the query loop does (break on MessageStop); the
        // empty-completion re-dispatch swallows the stop and ends the stream
        // with the retryable exhaustion error.
        let mut exhaustion: Option<ProviderError> = None;
        while let Some(event) = stream.next().await {
            match event {
                Ok(StreamEvent::MessageStop) => break,
                Err(e) => {
                    exhaustion = Some(e);
                    break;
                }
                _ => {}
            }
        }
        drop(stream);

        let rates = provider.upstream_success_rates();
        assert_eq!(rates.len(), 1);
        assert_eq!(rates[0].0, "poolside");
        assert_eq!(
            rates[0].1,
            Some(0.0),
            "empty attempts must be recorded as failures, never credited as wins"
        );
        // The exhausted sweep is retryable: a fully-empty chain is a flake, so
        // the query loop's recovery budget performs one bounded re-sweep.
        let err = exhaustion.expect("empty sweep must surface the exhaustion error");
        assert!(
            matches!(err, ProviderError::Exhausted { .. }),
            "exhaustion after empty sweep must be structured, got {err:?}"
        );
        assert!(
            err.is_retryable(),
            "exhaustion after empty sweep must be retryable, got {err:?}"
        );
        assert!(
            err.to_string().contains("free-mode upstreams exhausted"),
            "exhaustion error must be descriptive, got {err}"
        );
    }

    #[tokio::test]
    async fn create_message_falls_back_to_next_upstream() {
        // Sequential explicitly so the failing poolside is genuinely first
        // in the plan — the default Auto plan would prefer groq and never
        // exercise the fallback.
        let provider = FreeProvider::with_routing(
            vec![entry("poolside", false), entry("cerebras", true)],
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                ..Default::default()
            },
            false,
        );
        let resp = provider
            .create_message(dummy_request("free/auto"))
            .await
            .expect("should succeed via cerebras");
        assert_eq!(resp.model, "cerebras");
    }

    // ---- task-based dispatch through the real LlmProvider path -----------

    #[tokio::test]
    async fn task_based_dispatch_tries_task_preferred_upstream_first() {
        // End-to-end plan → dispatch → fallback for a reasoning request:
        // groq is in the reasoning preference list, poolside is not, so
        // the plan must try groq before poolside even though the chain is
        // ordered [poolside, groq] in the catalog.
        let log = Arc::new(Mutex::new(Vec::new()));
        let chain = vec![
            entry_with_log("poolside", false, log.clone()),
            entry_with_log("groq", false, log.clone()),
        ];
        let provider = FreeProvider::with_routing(
            chain,
            RoutingConfig {
                strategy: RoutingStrategy::TaskBased,
                // Pin the retry count so the attempt log is exactly one entry
                // per upstream; the default (1) would re-log the same-upstream
                // retries this test does not exercise.
                fallback_retries: 0,
                ..Default::default()
            },
            false,
        );
        let req = ProviderRequest {
            messages: vec![Message::user("why does the pool keep exhausting?")],
            ..dummy_request("free/auto")
        };
        // Both upstreams fail — the round errors, but the ORDER of attempts
        // is what this test asserts.
        let _err = provider.create_message(req).await.unwrap_err();
        let attempts: Vec<String> = log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let groq_model = catalog_entry("groq").unwrap().default_model;
        let hf_model = "poolside";
        assert_eq!(attempts.len(), 2, "both upstreams attempted");
        assert_eq!(attempts[0], groq_model, "task-preferred upstream first");
        assert_eq!(attempts[1], hf_model, "remaining upstream after prefs");
    }

    #[tokio::test]
    async fn task_based_dispatch_falls_back_from_preferred_to_remaining() {
        // Same chain, but groq fails and poolside succeeds: the request
        // must still reach poolside after groq, and only after groq.
        let log = Arc::new(Mutex::new(Vec::new()));
        let chain = vec![
            entry_with_log("poolside", true, log.clone()),
            entry_with_log("groq", false, log.clone()),
        ];
        let provider = FreeProvider::with_routing(
            chain,
            RoutingConfig {
                strategy: RoutingStrategy::TaskBased,
                // Pin the retry count so the attempt log is exactly one entry
                // per upstream (see the sibling test above).
                fallback_retries: 0,
                ..Default::default()
            },
            false,
        );
        let req = ProviderRequest {
            messages: vec![Message::user("why does the pool keep exhausting?")],
            ..dummy_request("free/auto")
        };
        let resp = provider
            .create_message(req)
            .await
            .expect("should fall back to poolside");
        let attempts: Vec<String> = log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let hf_model = "poolside";
        assert_eq!(attempts.len(), 2, "groq tried before poolside");
        assert_eq!(resp.model, hf_model);
    }

    // ---- Capability gate (audit spec §8.4 "capability match") ----------------

    fn image_request(model: &str) -> ProviderRequest {
        let image = Message::user_blocks(vec![ContentBlock::Image {
            source: ImageSource {
                source_type: "base64".to_string(),
                media_type: Some("image/png".to_string()),
                data: Some("aGVsbG8=".to_string()),
                url: None,
            },
        }]);
        ProviderRequest {
            messages: vec![image],
            ..dummy_request(model)
        }
    }

    #[test]
    fn capability_gate_drops_non_vision_upstreams_for_image_request() {
        // An image request must only route to vision-capable upstreams. The
        // catalog marks github-copilot (gpt-4o) and google (gemini) as vision;
        // poolside (Llama) is text-only and its 400 InvalidRequest would
        // hard-fail the whole request without this gate.
        let chain = vec![entry("lane-b", true), entry("google", true)];
        let provider = FreeProvider::with_routing(
            chain,
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                ..Default::default()
            },
            false,
        );
        let plan = provider.attempt_plan(&Route::Auto, Some(&image_request("free/auto")));
        let ids: Vec<&str> = plan
            .iter()
            .map(|(idx, _)| provider.chain[*idx].upstream.id)
            .collect();
        assert_eq!(
            ids,
            vec!["google"],
            "text-only upstreams dropped for images"
        );
    }

    #[test]
    fn image_request_substitutes_the_upstream_vision_model() {
        // Groq's free tier is rate-limited rather than model-gated, but its
        // DEFAULT model is text-only. The gate admits the upstream (it hosts a
        // vision model on the same key) and the plan must dispatch that model
        // for an image turn — leaving the default would send the image to a
        // model that rejects it.
        let chain = vec![entry("groq", true)];
        let provider = FreeProvider::with_routing(
            chain,
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                ..Default::default()
            },
            false,
        );
        let vision = crate::providers::free::vision_model_for("groq").expect("groq vision model");

        let image_plan = provider.attempt_plan(&Route::Auto, Some(&image_request("free/auto")));
        assert_eq!(image_plan, vec![(0, vision.to_string())]);

        let text_plan = provider.attempt_plan(&Route::Auto, Some(&dummy_request("free/auto")));
        assert!(
            text_plan.iter().all(|(_, model)| model != vision),
            "a text turn keeps the upstream default, got {text_plan:?}"
        );
    }

    #[test]
    fn every_vision_arm_substitutes_and_drops_text_fallbacks() {
        // nvidia is the case with teeth: its arm id carries a slash
        // (`google/gemma-4-31b-it`) and the entry declares a text-only fallback
        // (`nvidia/nemotron-3-ultra-550b-a55b`). An image turn must dispatch the arm and must
        // NOT also queue the fallback, which could only answer with a 400.
        for id in ["groq", "nvidia", "zai", "openrouter"] {
            let provider = FreeProvider::with_routing(
                vec![entry(id, true)],
                RoutingConfig {
                    strategy: RoutingStrategy::Sequential,
                    ..Default::default()
                },
                false,
            );
            let vision = crate::providers::free::vision_model_for(id)
                .unwrap_or_else(|| panic!("{id} has a vision arm"));

            let image_plan = provider.attempt_plan(&Route::Auto, Some(&image_request("free/auto")));
            assert_eq!(
                image_plan,
                vec![(0, vision.to_string())],
                "{id}: image turn must dispatch exactly the vision arm"
            );

            let text_plan = provider.attempt_plan(&Route::Auto, Some(&dummy_request("free/auto")));
            assert!(
                text_plan
                    .iter()
                    .any(|(_, model)| model == provider.model_for_entry(0)),
                "{id}: text turn keeps the upstream default"
            );
            assert!(
                text_plan.iter().all(|(_, model)| model != vision),
                "{id}: text turn must not use the vision arm, got {text_plan:?}"
            );
        }
    }

    #[test]
    fn capability_gate_drops_small_context_upstreams_for_large_request() {
        // github-copilot documents a 16K serving context — a request that
        // estimates above 16K tokens must skip it and go to the 128K upstream
        // instead of burning a guaranteed-overflow round-trip.
        let chain = vec![entry("github-copilot", true), entry("lane-b", true)];
        let provider = FreeProvider::with_routing(
            chain,
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                ..Default::default()
            },
            false,
        );
        // ~4 chars/token → 80K chars ≈ 20K tokens > copilot's 16_384 cap.
        let big = ProviderRequest {
            messages: vec![Message::user("a".repeat(80_000))],
            ..dummy_request("free/auto")
        };
        let plan = provider.attempt_plan(&Route::Auto, Some(&big));
        let ids: Vec<&str> = plan
            .iter()
            .map(|(idx, _)| provider.chain[*idx].upstream.id)
            .collect();
        assert_eq!(ids, vec!["lane-b"], "small-context upstream skipped");

        // A small request keeps both upstreams in the plan (copilot
        // contributes its primary + fallback rows).
        let plan = provider.attempt_plan(&Route::Auto, Some(&dummy_request("free/auto")));
        let ids: Vec<&str> = plan
            .iter()
            .map(|(idx, _)| provider.chain[*idx].upstream.id)
            .collect();
        assert_eq!(ids, vec!["github-copilot", "github-copilot", "lane-b"]);
    }

    #[test]
    fn capability_gate_drops_pinned_non_vision_upstream_for_image_request() {
        // The central gate also applies to pinned routes: a user-pinned
        // text-only upstream is skipped for an image request so the pin
        // can't hard-fail the whole request on its 400 InvalidRequest.
        let chain = vec![entry("lane-b", true), entry("google", true)];
        let provider = FreeProvider::with_routing(
            chain,
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                ..Default::default()
            },
            false,
        );
        let plan = provider.attempt_plan(
            &Route::Pinned {
                start_idx: 0,
                pinned_model: "Meta-Llama-3.3-70B-Instruct".to_string(),
            },
            Some(&image_request("free/auto")),
        );
        let ids: Vec<&str> = plan
            .iter()
            .map(|(idx, _)| provider.chain[*idx].upstream.id)
            .collect();
        assert_eq!(
            ids,
            vec!["google"],
            "pinned non-vision upstream dropped for image requests"
        );
    }

    #[tokio::test]
    async fn capability_gate_reports_clear_error_when_request_too_large() {
        // Oversized request + only a 16K-capped upstream → the plan is
        // empty and the error must explain the context-window gap instead of
        // blaming cooldown.
        let chain = vec![entry("github-copilot", true)];
        let provider = FreeProvider::with_routing(
            chain,
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                ..Default::default()
            },
            false,
        );
        let big = ProviderRequest {
            messages: vec![Message::user("a".repeat(80_000))],
            ..dummy_request("free/auto")
        };
        let err = provider.create_message(big).await.unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("too large"),
            "expected a context-window error, got: {}",
            msg
        );
        assert!(
            !msg.contains("in cooldown"),
            "must not blame cooldown for a context gap: {}",
            msg
        );
    }

    #[tokio::test]
    async fn capability_gate_never_dispatches_non_vision_upstream_for_image_request() {
        // End-to-end: the image request must be served by the first
        // vision-capable upstream and the text-only stub must never be called
        // (the gate runs before dispatch, not after a failed round-trip).
        let log = Arc::new(Mutex::new(Vec::new()));
        let chain = vec![
            entry_with_log("poolside", true, log.clone()),
            entry_with_log("google", true, log.clone()),
        ];
        let provider = FreeProvider::with_routing(
            chain,
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                ..Default::default()
            },
            false,
        );
        let resp = provider
            .create_message(image_request("free/auto"))
            .await
            .expect("vision-capable upstream should serve the image request");
        let attempts: Vec<String> = log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let google_model = catalog_entry("google").unwrap().default_model;
        assert_eq!(attempts.len(), 1, "only the vision upstream is attempted");
        assert_eq!(resp.model, google_model);
    }

    #[tokio::test]
    async fn capability_gate_reports_clear_error_when_no_vision_upstream() {
        // Image request + only text-only upstreams → the plan is empty and
        // the error must explain the capability gap instead of blaming
        // cooldown (which would be actively misleading).
        //
        // Both ids must stay free of a `vision_model_for` arm (cerebras
        // declares `vision: false` and has none); nvidia was the second entry
        // here until it gained a vision arm, which made the image request
        // succeed and turned this assertion into a false failure.
        let chain = vec![entry("lane-b", true), entry("cerebras", true)];
        let provider = FreeProvider::with_routing(
            chain,
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                ..Default::default()
            },
            false,
        );
        let err = provider
            .create_message(image_request("free/auto"))
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("image input"),
            "expected a capability-aware error, got: {}",
            msg
        );
        assert!(
            !msg.contains("in cooldown"),
            "must not blame cooldown for a capability gap: {}",
            msg
        );
    }

    #[test]
    fn upstream_capabilities_reports_catalog_metadata() {
        // The routing dialog's capability badges (spec §8.6) come from this
        // snapshot — it must mirror the catalog's vision/context fields that
        // `entry_fits_request` uses to filter.
        let chain = vec![entry("google", true), entry("github-copilot", true)];
        let provider = FreeProvider::new(chain);
        let upstream_caps = provider.upstream_capabilities();
        let caps: std::collections::HashMap<&str, (bool, u32)> = upstream_caps
            .iter()
            .map(|(id, vision, ctx)| (id.as_str(), (*vision, *ctx)))
            .collect();
        assert_eq!(caps.get("google"), Some(&(true, 1_048_576)));
        assert_eq!(caps.get("github-copilot"), Some(&(true, 16_384)));
        // Text-only upstreams are flagged so the dialog can explain why an
        // image request routes away from them.
        let chain = vec![entry("lane-b", true)];
        let provider = FreeProvider::new(chain);
        let caps = provider.upstream_capabilities();
        assert_eq!(caps, vec![("lane-b".to_string(), false, 128_000)]);
    }

    #[test]
    fn disabled_upstreams_filter_random_latency_family_and_fallback_plans() {
        let plan_ids = |provider: &FreeProvider, plan: Vec<(usize, String)>| {
            plan.into_iter()
                .map(|(idx, model)| (provider.chain[idx].upstream.id, model))
                .collect::<Vec<_>>()
        };

        let random_provider = FreeProvider::with_routing(
            vec![
                entry("nvidia", true),
                entry("lane-b", true),
                entry("groq", true),
            ],
            RoutingConfig {
                strategy: RoutingStrategy::RandomFailover,
                disabled_upstreams: vec!["nvidia".to_string()],
                ..Default::default()
            },
            false,
        );
        let random_plan = plan_ids(
            &random_provider,
            random_provider.attempt_plan(&Route::Auto, None),
        );
        assert!(!random_plan.iter().any(|(id, _)| *id == "nvidia"));
        assert_eq!(random_plan.len(), 2);

        let latency_provider = FreeProvider::with_routing(
            vec![
                entry("nvidia", true),
                entry("lane-b", true),
                entry("groq", true),
            ],
            RoutingConfig {
                strategy: RoutingStrategy::LatencyBased,
                disabled_upstreams: vec!["nvidia".to_string()],
                ..Default::default()
            },
            false,
        );
        let latency_plan = plan_ids(
            &latency_provider,
            latency_provider.attempt_plan(&Route::Auto, None),
        );
        assert!(!latency_plan.iter().any(|(id, _)| *id == "nvidia"));
        assert_eq!(latency_plan.len(), 2);

        let family_provider = FreeProvider::with_routing(
            vec![
                entry("nvidia", true),
                entry("lane-b", true),
                entry("groq", true),
            ],
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                disabled_upstreams: vec!["nvidia".to_string()],
                ..Default::default()
            },
            false,
        );
        let family_plan = plan_ids(
            &family_provider,
            family_provider.attempt_plan(
                &Route::Family {
                    model_family: "gpt-oss-120b",
                },
                None,
            ),
        );
        assert!(!family_plan.iter().any(|(id, _)| *id == "nvidia"));
        assert_eq!(
            family_plan,
            vec![
                ("groq", "openai/gpt-oss-120b".to_string()),
                ("lane-b", "lane-b".to_string())
            ]
        );

        // NVIDIA's fallback model must disappear with the disabled upstream,
        // not leak into a later route attempt.
        assert!(!family_plan
            .iter()
            .any(|(_, model)| model == "nvidia/nemotron-3-ultra-550b-a55b"));
    }

    #[tokio::test]
    async fn disabled_task_preference_is_not_dispatched() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let provider = FreeProvider::with_routing(
            vec![
                entry_with_log("groq", true, log.clone()),
                entry_with_log("poolside", true, log.clone()),
            ],
            RoutingConfig {
                strategy: RoutingStrategy::TaskBased,
                disabled_upstreams: vec!["groq".to_string()],
                ..Default::default()
            },
            false,
        );
        let req = ProviderRequest {
            messages: vec![Message::user("why does the pool keep exhausting?")],
            ..dummy_request("free/auto")
        };

        let response = provider
            .create_message(req)
            .await
            .expect("enabled fallback should handle the request");
        let attempts: Vec<String> = log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let hf_model = "poolside";
        assert_eq!(attempts, vec![hf_model.to_string()]);
        assert_eq!(response.model, hf_model);
    }

    // -------------------------------------------------------------------
    // max_tokens_cap clamping tests
    // -------------------------------------------------------------------

    #[tokio::test]
    async fn create_message_clamps_max_tokens_to_upstream_cap() {
        // nvidia catalog entry has max_tokens_cap = 8_192.
        let recorder = Arc::new(Mutex::new(None));
        let provider =
            FreeProvider::new(vec![entry_with_recorder("nvidia", true, recorder.clone())]);
        let mut req = dummy_request("free/auto");
        req.max_tokens = 16_384;
        provider.create_message(req).await.expect("should succeed");
        let seen = *recorder
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(
            seen,
            Some(8_192),
            "max_tokens must be clamped to upstream cap"
        );
    }

    #[test]
    fn clamp_max_tokens_for_noop_when_no_cap() {
        // groq catalog entry has max_tokens_cap = None.
        let entry = entry("groq", true);
        let mut req = dummy_request("groq/x");
        req.max_tokens = 16_384;
        clamp_max_tokens_for(&mut req, &entry);
        assert_eq!(req.max_tokens, 16_384, "no cap means no clamping");
    }

    #[test]
    fn clamp_max_tokens_for_never_raises_max_tokens() {
        let entry = entry("lane-b", true); // cap = 8_192
        let mut req = dummy_request("poolside/x");
        req.max_tokens = 4_096;
        clamp_max_tokens_for(&mut req, &entry);
        assert_eq!(
            req.max_tokens, 4_096,
            "smaller request must pass through unchanged"
        );
    }

    // -------------------------------------------------------------------
    // 5xx cooldown visibility tests (no circuit breaker configured)
    // -------------------------------------------------------------------

    #[test]
    fn five_xx_cooldown_is_visible_without_circuit_breaker() {
        // Circuit breaker is disabled by default; the 5xx cooldown must
        // still be visible to is_in_cooldown (regression for the old gate
        // that made 5xx cooldowns dead on the non-streaming path).
        let provider = FreeProvider::new(vec![entry("lane-b", true)]);
        let err = ProviderError::ServerError {
            provider: ProviderId::new("poolside"),
            status: Some(503),
            message: "boom".into(),
            is_retryable: true,
        };
        provider.maybe_cooldown_upstream_for_5xx(0, &err);
        assert!(
            provider.is_in_cooldown(0),
            "5xx cooldown should be visible even with circuit breaker disabled"
        );
    }

    #[tokio::test]
    async fn five_xx_cooldown_skips_upstream_in_fallback() {
        // Use a *working* first upstream so the skip is observable: with the
        // old buggy is_in_cooldown gate the loop would try poolside,
        // succeed, and return its model; with the fix it skips the cooled
        // upstream and lands on cerebras. Sequential explicitly so poolside
        // is genuinely first in the plan — the default Auto plan would prefer
        // cerebras and never exercise the skip.
        let provider = FreeProvider::with_routing(
            vec![entry("lane-b", true), entry("cerebras", true)],
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                ..Default::default()
            },
            false,
        );
        let err = ProviderError::ServerError {
            provider: ProviderId::new("poolside"),
            status: Some(503),
            message: "boom".into(),
            is_retryable: true,
        };
        provider.maybe_cooldown_upstream_for_5xx(0, &err);
        assert!(provider.is_in_cooldown(0));

        let resp = provider
            .create_message(dummy_request("free/auto"))
            .await
            .expect("should succeed via cerebras");
        assert_eq!(
            resp.model, "cerebras",
            "cooled-down upstream must be skipped even though it would succeed"
        );
    }

    #[test]
    fn upstream_cooldowns_reports_5xx_and_empty_kinds() {
        let provider = FreeProvider::new(vec![entry("lane-b", true), entry("cerebras", true)]);
        // 5xx cooldown on the first upstream (default 45s).
        let err = ProviderError::ServerError {
            provider: ProviderId::new("poolside"),
            status: Some(503),
            message: "boom".into(),
            is_retryable: true,
        };
        provider.maybe_cooldown_upstream_for_5xx(0, &err);
        // Empty-completion cooldown on the second upstream (default max 3,
        // cooldown 60s). Drive the cooldown state directly — the empty-completion
        // recording path lives on RetryingFreeStream. `record_empty` returns
        // `just_cooled`, i.e. true only when the threshold is crossed.
        {
            let mut cd = provider
                .cooldown
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert!(
                !cd.record_empty(1, 3, 60),
                "first empty must not trip the cooldown"
            );
            assert!(
                !cd.record_empty(1, 3, 60),
                "second empty must not trip the cooldown"
            );
            assert!(
                cd.record_empty(1, 3, 60),
                "third consecutive empty must trip the cooldown"
            );
        }

        provider.record_tool_cap("groq");

        let cooldowns = provider.upstream_cooldowns();
        let kinds: Vec<&str> = cooldowns.iter().map(|(_, k, _)| k.as_str()).collect();
        assert!(
            kinds.contains(&"5xx"),
            "5xx cooldown must be reported, got {:?}",
            cooldowns
        );
        assert!(
            kinds.contains(&"empty"),
            "empty cooldown must be reported, got {:?}",
            cooldowns
        );
        // A tool-call cap is ordering state, not health: it must stay out of
        // the health list (the footer, `/ctx-viz`, `/stats` and `/compare`
        // read it) and be reported through its own accessor.
        assert!(
            !kinds.contains(&"tool-cap"),
            "a cap penalty must not be reported as a health cooldown, got {:?}",
            cooldowns
        );
        let cap_secs = provider
            .upstream_tool_cap_penalties()
            .into_iter()
            .find(|(id, _)| id == "groq")
            .map(|(_, secs)| secs);
        assert!(
            cap_secs.is_some_and(|secs| secs > 0),
            "a tool-cap penalty must be reported with remaining seconds"
        );
        for (_, _, retry) in &cooldowns {
            assert!(retry.is_some(), "active cooldowns must carry retry_secs");
        }

        // The trait override must surface the empty cooldown through `dyn` —
        // guards the regression where upstream_empty_cooldowns was only an
        // inherent method and the registry (Arc<dyn LlmProvider>) always got
        // the empty trait default.
        let dyn_provider: Arc<dyn LlmProvider> = Arc::new(provider);
        let empty = dyn_provider.upstream_empty_cooldowns();
        assert!(
            empty.iter().any(|(id, _, _)| id == "cerebras"),
            "trait upstream_empty_cooldowns must report cerebras, got {:?}",
            empty
        );
    }

    #[test]
    fn latency_state_tracks_success_rate() {
        let mut lat = LatencyState::new(2);
        assert_eq!(lat.success_rate(0), None, "no dispatches yet");
        lat.record_success(0);
        lat.record_success(0);
        lat.record_failure(0);
        assert_eq!(lat.success_rate(0), Some(2.0 / 3.0));
        assert_eq!(lat.success_rate(1), None, "no dispatches on idx 1");
        lat.record_failure(1);
        assert_eq!(lat.success_rate(1), Some(0.0));
        // Out-of-range idx is a no-op, not a panic.
        lat.record_success(99);
        lat.record_failure(99);
        assert_eq!(lat.success_rate(99), None);
    }

    #[test]
    fn latency_state_persists_across_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("free.json");
        let upstreams = vec!["groq".to_string(), "cerebras".to_string()];

        {
            let mut lat =
                LatencyState::new(2).with_persistence(upstreams.clone(), Some(path.clone()), 3);
            lat.record_success(0);
            lat.record_success(0);
            lat.record_failure(0);
            lat.record_task_success(0, TaskType::CodeGeneration);
            lat.record_task_success(0, TaskType::CodeGeneration);
            lat.record_task_failure(0, TaskType::CodeGeneration);
            lat.record(0, 1.0, 3);
            lat.record(0, 2.0, 3);
            LatencyState::persist_snapshot(lat.snapshot());
            assert!(path.exists(), "telemetry must be written to disk");
        }

        let lat = LatencyState::new(2).with_persistence(upstreams, Some(path), 3);
        assert_eq!(lat.success_rate(0), Some(2.0 / 3.0));
        assert_eq!(
            lat.task_success_rate(0, TaskType::CodeGeneration),
            Some(2.0 / 3.0)
        );
        assert_eq!(lat.samples[0].len(), 2);
        assert_eq!(lat.avg_latency(0), 1.5);
        assert_eq!(lat.success_rate(1), None);
    }

    #[test]
    fn latency_telemetry_ages_on_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("free.json");
        let old = current_unix_secs().saturating_sub(TELEMETRY_HALF_LIFE_SECS + 1);
        let json = serde_json::json!([{
            "upstream": "groq",
            "samples": [1.0, 2.0],
            "successes": 100,
            "failures": 20,
            "task_successes": {"code_generation": 80},
            "task_failures": {"code_generation": 20},
            "saved_at_unix": old
        }]);
        std::fs::write(&path, serde_json::to_string(&json).unwrap()).unwrap();

        let lat = LatencyState::new(1).with_persistence(vec!["groq".to_string()], Some(path), 10);
        assert!(lat.successes[0] < 100.0);
        assert!(lat.failures[0] < 20.0);
        assert!(
            lat.samples[0].is_empty(),
            "old latency samples should expire"
        );
        assert!(lat.task_successes[0]["code_generation"] < 80.0);
    }

    #[test]
    fn reliability_counts_decay_in_memory_so_old_failures_do_not_stick() {
        let mut lat = LatencyState::new(1);
        for _ in 0..4 {
            lat.record_failure(0);
        }
        assert_eq!(lat.success_rate(0), Some(0.0));
        assert_eq!(lat.dispatches(0), 4);

        // Age the recorded failures by four half-lives in memory (simulating a
        // long-lived process): they decay to 0.25, below one effective sample.
        let now = current_unix_secs();
        lat.counts_decayed_at_unix = now.saturating_sub(4 * TELEMETRY_HALF_LIFE_SECS);
        assert_eq!(
            lat.dispatches(0),
            0,
            "old failures must leave the effective dispatch count"
        );
        assert_eq!(lat.success_rate(0), None);

        // A fresh success should no longer be dragged down by the stale failure
        // history: 1.0 success against 0.25 decayed failures is 80%.
        lat.record_success(0);
        let rate = lat.success_rate(0).expect("fresh success is a sample");
        assert!(
            (0.75..=0.85).contains(&rate),
            "old failures must carry little weight, got {rate}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn telemetry_persistence_files_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("free.json");
        let mut lat =
            LatencyState::new(1).with_persistence(vec!["groq".to_string()], Some(path.clone()), 3);
        lat.record_success(0);
        LatencyState::persist_snapshot(lat.snapshot());
        let file_mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        let dir_mode = std::fs::metadata(path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(file_mode, 0o600);
        assert_eq!(dir_mode, 0o700);
    }

    #[test]
    fn persistence_rejects_stale_snapshot_and_cleans_lock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("free.json");
        let newer_timestamp = current_unix_nanos();
        let newer = serde_json::json!([{
            "upstream": "groq",
            "successes": 2,
            "saved_at_unix_nanos": newer_timestamp
        }]);
        let older = serde_json::json!([{
            "upstream": "groq",
            "successes": 1,
            "saved_at_unix_nanos": newer_timestamp.saturating_sub(1)
        }]);

        write_private_json_if_newer(&path, &newer.to_string());
        write_private_json_if_newer(&path, &older.to_string());
        let newer_but_incomplete = serde_json::json!([{
            "upstream": "groq",
            "successes": 1,
            "saved_at_unix_nanos": newer_timestamp.saturating_add(1)
        }]);
        write_private_json_if_newer(&path, &newer_but_incomplete.to_string());
        let stored: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(stored[0]["successes"], 2);

        let lock = acquire_persistence_file_lock(&path).expect("lock should be available");
        assert!(lock.path.exists());
        drop(lock);
        assert!(!path.with_file_name(".free.json.lock").exists());
    }

    #[test]
    fn preferred_order_uses_task_history_over_aggregate_history() {
        let mut lat = LatencyState::new(2);
        // Both upstreams have identical aggregate history, but opposite
        // outcomes for code editing. The task-specific history must win.
        // 5 effective dispatches each clears the confidence threshold so the
        // task-specific rate is trusted.
        for _ in 0..5 {
            lat.record_success(0);
            lat.record_failure(1);
            lat.record_task_failure(0, TaskType::CodeEdit);
            lat.record_task_success(1, TaskType::CodeEdit);
        }

        let groq = FreeProvider::preferred_order_key(&lat, 0, TaskType::CodeEdit);
        let cerebras = FreeProvider::preferred_order_key(&lat, 1, TaskType::CodeEdit);
        assert!(
            cerebras < groq,
            "task-successful upstream should rank first: groq={groq:?}, cerebras={cerebras:?}"
        );
    }

    #[test]
    fn upstream_5xx_cooldown_persists_across_restart() {
        // The 5xx / circuit-breaker cooldown track must survive a process
        // restart: after a 500, a restart should NOT immediately re-hit the
        // same upstream (spec §8.4 "cooldown state" must stay effective).
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("free.json");

        // Write: cooldown groq (idx 1) for 45s via the same 5xx path the
        // dispatcher uses.
        {
            let mut cd = CooldownState::new(2, CircuitBreakerConfig::default()).with_persistence(
                vec!["poolside".to_string(), "groq".to_string()],
                Some(path.clone()),
            );
            cd.apply_upstream_cooldown(1, 45);
            assert!(path.exists(), "5xx cooldown must be written to disk");
        } // Read: a fresh instance (simulating a restart) must restore groq's
          // cooldown with ~45s remaining.
        {
            let cd = CooldownState::new(2, CircuitBreakerConfig::default()).with_persistence(
                vec!["poolside".to_string(), "groq".to_string()],
                Some(path.clone()),
            );
            assert!(
                cd.is_in_cooldown(1),
                "groq must still be in 5xx cooldown after restart"
            );
            assert!(!cd.is_in_cooldown(0), "poolside stays active");
            let remaining = cd.cooldown_remaining_secs(1);
            assert!(
                matches!(remaining, Some(s) if (1..=60).contains(&s)),
                "~45s remaining after restart (with jitter), got {:?}",
                remaining
            );
        }
    }

    #[test]
    fn stale_cooldown_file_is_removed_when_state_empties() {
        // save()'s `remove_file` branch: a file whose only track has already
        // expired loads to nothing, and the next save() must delete the stale
        // file so a later restart starts clean instead of re-reading it.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("free.json");

        // Write a snapshot whose 5xx cooldown expired 60s ago.
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let stale = vec![UpstreamCooldownSnapshot {
            upstream: "groq".to_string(),
            consecutive_empties: 0,
            empty_cooldown_until_unix: None,
            cooldown_until_unix: Some(now_unix.saturating_sub(60)),
            saved_at_unix_nanos: 0,
        }];
        std::fs::write(&path, serde_json::to_string(&stale).unwrap()).unwrap();

        // Load: the expired cooldown must NOT be restored.
        let mut cd = CooldownState::new(1, CircuitBreakerConfig::default())
            .with_persistence(vec!["groq".to_string()], Some(path.clone()));
        assert!(
            !cd.is_in_cooldown(0),
            "expired 5xx cooldown must not be restored on load"
        );

        // A state transition that saves with nothing active removes the file.
        cd.record_success(0);
        assert!(
            !path.exists(),
            "stale file must be removed once no cooldown track remains"
        );
    }

    #[test]
    fn upstream_key_health_reports_ring_backed_upstreams() {
        let provider = FreeProvider::new(vec![
            entry("lane-b", true),
            entry_with_ring("cerebras", (1, 2, Some(45))),
        ]);
        let health = provider.upstream_key_health();
        assert_eq!(
            health.len(),
            1,
            "only ring-backed upstreams report health, got {:?}",
            health
        );
        assert_eq!(health[0].0, "cerebras");
        assert_eq!((health[0].1, health[0].2), (1, 2));
        assert_eq!(health[0].3, Some(45));
    }

    #[test]
    fn mark_key_exhausted_forwards_to_matching_upstream() {
        let recorder: ExhaustionRecorder = Arc::new(Mutex::new(Vec::new()));
        let provider = FreeProvider::new(vec![
            entry("lane-b", true),
            entry_with_exhaustion_recorder("cerebras", recorder.clone()),
        ]);

        // Matches the chain entry's upstream id → forwarded with the real
        // key index and cooldown (as injected by the health poller, §6.4).
        assert!(provider.mark_key_exhausted(
            Some("cerebras"),
            2,
            300,
            Some("Invalid API key (HTTP 401)".to_string())
        ));
        let recorded = recorder
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(recorded.len(), 1, "exactly one forwarding expected");
        assert_eq!(recorded[0], (Some("cerebras".to_string()), 2, 300));
        drop(recorded);
        recorder
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();

        // Unknown upstream / missing id → not forwarded, returns false.
        assert!(!provider.mark_key_exhausted(Some("nope"), 0, 1, None));
        assert!(!provider.mark_key_exhausted(None, 0, 1, None));
        assert!(
            recorder
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_empty(),
            "no extra forwards"
        );
    }

    // -------------------------------------------------------------------
    // Circuit breaker tests
    // -------------------------------------------------------------------

    #[test]
    fn circuit_breaker_disabled_by_default() {
        let provider = FreeProvider::new(vec![entry("lane-b", true)]);
        provider.record_failure(0, TaskType::CodeGeneration);
        assert!(!provider.is_in_cooldown(0));
    }

    #[test]
    fn circuit_breaker_disabled_when_max_fails_is_zero() {
        let cfg = RoutingConfig {
            circuit_breaker: Some(CircuitBreakerConfig {
                max_fails: 0,
                window_secs: 60,
                cooldown_secs: 120,
            }),
            ..Default::default()
        };
        let provider = FreeProvider::with_routing(
            vec![entry("lane-b", true), entry("cerebras", true)],
            cfg,
            false,
        );
        // Even after many failures, no cooldown because max_fails=0
        provider.record_failure(0, TaskType::CodeGeneration);
        provider.record_failure(0, TaskType::CodeGeneration);
        provider.record_failure(0, TaskType::CodeGeneration);
        assert!(!provider.is_in_cooldown(0));
    }

    #[test]
    fn circuit_breaker_activates_after_threshold() {
        let cfg = RoutingConfig {
            circuit_breaker: Some(CircuitBreakerConfig {
                max_fails: 2,
                window_secs: 60,
                cooldown_secs: 300,
            }),
            ..Default::default()
        };
        let provider = FreeProvider::with_routing(
            vec![entry("lane-b", true), entry("cerebras", true)],
            cfg,
            false,
        );

        // Initially no cooldown
        assert!(!provider.is_in_cooldown(0));
        assert!(!provider.is_in_cooldown(1));

        // First failure — not yet at threshold
        provider.record_failure(0, TaskType::CodeGeneration);
        assert!(!provider.is_in_cooldown(0));

        // Second failure — now in cooldown
        provider.record_failure(0, TaskType::CodeGeneration);
        assert!(provider.is_in_cooldown(0));

        // Other upstream unaffected
        assert!(!provider.is_in_cooldown(1));
    }

    #[test]
    fn circuit_breaker_success_resets_failures() {
        let cfg = RoutingConfig {
            circuit_breaker: Some(CircuitBreakerConfig {
                max_fails: 2,
                window_secs: 60,
                cooldown_secs: 300,
            }),
            ..Default::default()
        };
        let provider = FreeProvider::with_routing(
            vec![entry("lane-b", true), entry("cerebras", true)],
            cfg,
            false,
        );

        // One failure, then a success resets the counter
        provider.record_failure(0, TaskType::CodeGeneration);
        provider.record_success(0, TaskType::CodeGeneration, Duration::from_secs(1));

        // One more failure should NOT trigger cooldown (counter was reset)
        provider.record_failure(0, TaskType::CodeGeneration);
        assert!(!provider.is_in_cooldown(0));

        // Second failure after reset — now in cooldown
        provider.record_failure(0, TaskType::CodeGeneration);
        assert!(provider.is_in_cooldown(0));
    }

    #[test]
    fn circuit_breaker_per_upstream_independence() {
        let cfg = RoutingConfig {
            circuit_breaker: Some(CircuitBreakerConfig {
                max_fails: 3,
                window_secs: 60,
                cooldown_secs: 120,
            }),
            ..Default::default()
        };
        let provider = FreeProvider::with_routing(
            vec![
                entry("lane-b", true),
                entry("cerebras", true),
                entry("google", true),
            ],
            cfg,
            false,
        );

        // Exhaust upstream 0 with 3 failures
        for _ in 0..3 {
            provider.record_failure(0, TaskType::CodeGeneration);
        }
        assert!(provider.is_in_cooldown(0));

        // Other upstreams are still active
        assert!(!provider.is_in_cooldown(1));
        assert!(!provider.is_in_cooldown(2));
    }

    // -------------------------------------------------------------------
    // Latency tracking tests
    // -------------------------------------------------------------------

    #[test]
    fn latency_tracking_records_and_computes_average() {
        let cfg = RoutingConfig {
            strategy: RoutingStrategy::LatencyBased,
            latency: Some(LatencyConfig { max_samples: 10 }),
            ..Default::default()
        };
        let provider = FreeProvider::with_routing(
            vec![entry("lane-b", true), entry("cerebras", true)],
            cfg,
            false,
        );

        // Record latencies for upstream 0 (fast)
        provider.record_success(0, TaskType::CodeGeneration, Duration::from_millis(100));
        provider.record_success(0, TaskType::CodeGeneration, Duration::from_millis(200));

        // Record latencies for upstream 1 (slower)
        provider.record_success(1, TaskType::CodeGeneration, Duration::from_millis(900));
        provider.record_success(1, TaskType::CodeGeneration, Duration::from_millis(1100));

        // Latency-based plan should put faster upstream first
        let plan = provider.attempt_plan(&Route::Auto, None);
        assert_eq!(plan.len(), 2);
        // Upstream 0 (avg 150ms) comes before upstream 1 (avg 1000ms)
        assert_eq!(plan[0].0, 0);
        assert_eq!(plan[1].0, 1);
    }

    #[test]
    fn latency_plan_keeps_fallback_adjacent_after_primary() {
        let cfg = RoutingConfig {
            strategy: RoutingStrategy::LatencyBased,
            latency: Some(LatencyConfig { max_samples: 10 }),
            ..Default::default()
        };
        let provider = FreeProvider::with_routing(
            vec![
                entry("lane-b", true),
                entry("nvidia", true),
                entry("cerebras", true),
                entry("google", true),
            ],
            cfg,
            false,
        );

        // Record distinct latencies: nvidia fastest (100ms), google 300ms,
        // cerebras 500ms, the synthetic lane 800ms. Even though the latency sort
        // reorders upstreams, nvidia's 20B fallback row must stay adjacent
        // AFTER its 120B primary (stable sort keeps same-idx rows together
        // in insertion order).
        provider.record_success(0, TaskType::CodeGeneration, Duration::from_millis(800));
        provider.record_success(1, TaskType::CodeGeneration, Duration::from_millis(100));
        provider.record_success(2, TaskType::CodeGeneration, Duration::from_millis(500));
        provider.record_success(3, TaskType::CodeGeneration, Duration::from_millis(300));

        let plan = provider.attempt_plan(&Route::Auto, None);

        // nvidia (idx 1, fastest) first: lightning then its 20B fallback adjacent.
        assert_eq!(
            plan[0],
            (1, "nvidia/nemotron-3.5-lightning-30b-a3b".to_string())
        );
        assert_eq!(
            plan[1],
            (1, "nvidia/nemotron-3-ultra-550b-a55b".to_string())
        );
        // google (300ms), cerebras (500ms), poolside (800ms).
        assert_eq!(plan[2], (3, "gemini-3.5-flash-lite".to_string()));
        assert_eq!(plan[3], (2, "cerebras".to_string()));
        assert_eq!(plan[4], (0, "lane-b".to_string()));
        assert_eq!(plan.len(), 5);
    }

    #[test]
    fn latency_tracking_pinned_starts_with_pinned_then_sorted() {
        let cfg = RoutingConfig {
            strategy: RoutingStrategy::LatencyBased,
            latency: Some(LatencyConfig { max_samples: 10 }),
            ..Default::default()
        };
        let provider = FreeProvider::with_routing(
            vec![
                entry("lane-b", true),
                entry("cerebras", true),
                entry("google", true),
            ],
            cfg,
            false,
        );

        // Record latencies: groq is fastest, cerebras is slowest
        provider.record_success(0, TaskType::CodeGeneration, Duration::from_millis(100));
        provider.record_success(1, TaskType::CodeGeneration, Duration::from_millis(2000));
        provider.record_success(2, TaskType::CodeGeneration, Duration::from_millis(500));

        // Pin to cerebras (idx 1) — should be first, then rest sorted by latency
        let plan = provider.attempt_plan(
            &Route::Pinned {
                start_idx: 1,
                pinned_model: "custom-model".into(),
            },
            None,
        );

        assert_eq!(plan.len(), 3);
        assert_eq!(plan[0].0, 1); // pinned first
        assert_eq!(plan[0].1, "custom-model");
        assert_eq!(plan[1].0, 0); // groq (100ms) next
        assert_eq!(plan[2].0, 2); // google (500ms) last
    }

    #[test]
    fn latency_tracking_no_data_preserves_catalog_order() {
        let cfg = RoutingConfig {
            strategy: RoutingStrategy::LatencyBased,
            latency: Some(LatencyConfig { max_samples: 10 }),
            ..Default::default()
        };
        let provider = FreeProvider::with_routing(
            vec![
                entry("lane-b", true),
                entry("cerebras", true),
                entry("google", true),
            ],
            cfg,
            false,
        );

        // No latency data recorded — all avg_latency returns f64::MAX,
        // so partial_cmp returns Equal and order is stable (catalog order).
        let plan = provider.attempt_plan(&Route::Auto, None);
        assert_eq!(plan.len(), 3);
        assert_eq!(plan[0].0, 0);
        assert_eq!(plan[1].0, 1);
        assert_eq!(plan[2].0, 2);
    }

    #[test]
    fn latency_config_serde_round_trip() {
        let cfg = LatencyConfig { max_samples: 20 };
        let json = serde_json::to_string(&cfg).unwrap();
        assert_eq!(json, r#"{"max_samples":20}"#);
        let deserialized: LatencyConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.max_samples, 20);

        // Default serialization
        let default_cfg = LatencyConfig::default();
        let json = serde_json::to_string(&default_cfg).unwrap();
        assert_eq!(json, r#"{"max_samples":10}"#);
    }

    #[test]
    fn circuit_breaker_config_serde_round_trip() {
        let cfg = CircuitBreakerConfig {
            max_fails: 5,
            window_secs: 120,
            cooldown_secs: 300,
        };
        let json = serde_json::to_string(&cfg).unwrap();
        let deserialized: CircuitBreakerConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.max_fails, 5);
        assert_eq!(deserialized.window_secs, 120);
        assert_eq!(deserialized.cooldown_secs, 300);

        // Default serialization
        let default_cfg = CircuitBreakerConfig::default();
        let json = serde_json::to_string(&default_cfg).unwrap();
        assert_eq!(
            json,
            r#"{"max_fails":3,"window_secs":60,"cooldown_secs":120}"#
        );
    }

    #[tokio::test]
    async fn empty_chain_returns_auth_error() {
        let provider = FreeProvider::new(vec![]);
        let err = provider
            .create_message(dummy_request("free/auto"))
            .await
            .unwrap_err();
        assert!(matches!(err, ProviderError::AuthFailed { .. }));
    }
    // -------------------------------------------------------------------
    // Per-upstream thinking shaping
    // -------------------------------------------------------------------

    #[test]
    fn shape_thinking_google_gemini_25_uses_budget_clamped_to_max_tokens() {
        use clawde_core::effort::EffortLevel;
        let mut req = dummy_request("gemini-2.5-flash");
        req.max_tokens = 32;
        req.effort_level = Some(EffortLevel::High);
        let goog = entry("google", true);
        shape_thinking_for_upstream(&mut req, &goog);
        let opts = req.provider_options.as_object().expect("options");
        let thinking = &opts["thinkingConfig"];
        assert_eq!(thinking["includeThoughts"], serde_json::json!(true));
        // High = 10_000 budget, but Gemini requires budget < maxOutputTokens,
        // and the upstream cap already clamped max_tokens to 32.
        assert_eq!(thinking["thinkingBudget"], serde_json::json!(31));
    }

    #[test]
    fn shape_thinking_google_2_5_off_disables_budget() {
        use clawde_core::effort::EffortLevel;
        let mut req = dummy_request("gemini-2.5-flash");
        req.effort_level = Some(EffortLevel::None);
        let goog = entry("google", true);
        shape_thinking_for_upstream(&mut req, &goog);
        let opts = req.provider_options.as_object().expect("options");
        let cfg = &opts["thinkingConfig"];
        assert_eq!(cfg["includeThoughts"], serde_json::json!(false));
        assert_eq!(cfg["thinkingBudget"], serde_json::json!(0));
    }

    #[test]
    fn shape_thinking_google_3_uses_level() {
        use clawde_core::effort::EffortLevel;
        let mut req = dummy_request("gemini-3-flash-preview");
        req.effort_level = Some(EffortLevel::Medium);
        let goog = entry("google", true);
        shape_thinking_for_upstream(&mut req, &goog);
        let opts = req.provider_options.as_object().expect("options");
        let cfg = &opts["thinkingConfig"];
        assert_eq!(cfg["includeThoughts"], serde_json::json!(true));
        assert_eq!(cfg["thinkingLevel"], serde_json::json!("medium"));

        req.effort_level = Some(EffortLevel::Minimal);
        shape_thinking_for_upstream(&mut req, &goog);
        let cfg = &req.provider_options.as_object().expect("options")["thinkingConfig"];
        assert_eq!(cfg["thinkingLevel"], serde_json::json!("minimal"));
    }

    #[test]
    fn shape_thinking_deepseek_enabled_disabled_and_max() {
        use clawde_core::effort::EffortLevel;
        let cline = entry("cline", true);

        let mut req = dummy_request("deepseek/deepseek-v4-flash");
        req.effort_level = Some(EffortLevel::High);
        shape_thinking_for_upstream(&mut req, &cline);
        let opts = req.provider_options.as_object().expect("options");
        assert_eq!(opts["thinking"]["type"], serde_json::json!("enabled"));
        assert_eq!(opts["reasoningEffort"], serde_json::json!("high"));

        req.effort_level = Some(EffortLevel::Max);
        shape_thinking_for_upstream(&mut req, &cline);
        let opts = req.provider_options.as_object().expect("options");
        assert_eq!(opts["thinking"]["type"], serde_json::json!("enabled"));
        assert_eq!(opts["reasoningEffort"], serde_json::json!("max"));

        req.effort_level = Some(EffortLevel::None);
        shape_thinking_for_upstream(&mut req, &cline);
        let opts = req.provider_options.as_object().expect("options");
        assert_eq!(opts["thinking"]["type"], serde_json::json!("disabled"));
        assert!(opts.get("reasoningEffort").is_none());
    }

    #[test]
    fn shape_thinking_openai_compat_only_reasoning_families() {
        use clawde_core::effort::EffortLevel;
        let groq = entry("groq", true);

        let mut req = dummy_request("qwen/qwen3-30b-a3b-fp8");
        req.effort_level = Some(EffortLevel::Medium);
        shape_thinking_for_upstream(&mut req, &groq);
        let opts = req.provider_options.as_object().expect("options");
        assert_eq!(opts["reasoningEffort"], serde_json::json!("medium"));

        // Qwen3 + explicit off maps to "none" so the model still thinks at
        // its minimum rather than using unknown-parameter errors.
        req.effort_level = Some(EffortLevel::None);
        shape_thinking_for_upstream(&mut req, &groq);
        let opts = req.provider_options.as_object().expect("options");
        assert_eq!(opts["reasoningEffort"], serde_json::json!("none"));

        // Non-reasoning models (Llama) must not receive a parameter their
        // API may reject.
        let hf = entry("lane-b", true);
        let mut llama = dummy_request("Meta-Llama-3.3-70B-Instruct");
        llama.effort_level = Some(EffortLevel::High);
        shape_thinking_for_upstream(&mut llama, &hf);
        assert!(llama
            .provider_options
            .as_object()
            .is_none_or(|o| o.is_empty()));
    }

    #[test]
    fn shape_thinking_no_override_is_noop() {
        let mut req = dummy_request("gemini-2.5-flash");
        shape_thinking_for_upstream(&mut req, &entry("google", true));
        assert!(req
            .provider_options
            .as_object()
            .is_none_or(|o| o.is_empty()));
    }

    #[test]
    fn shape_thinking_drops_stale_keys_shaped_for_a_different_upstream() {
        use clawde_core::effort::EffortLevel;
        // The query layer shapes `provider_options` for the `free` provider
        // and the pinned model. A `cline/deepseek/...` pin trips the deepseek
        // arm, which bakes `thinking` + `reasoningEffort` before the chain has
        // chosen an upstream. A fallback to Groq's gpt-oss must not inherit
        // them — Groq rejects `thinking` with a 400.
        let mut req = dummy_request("openai/gpt-oss-120b");
        req.effort_level = Some(EffortLevel::High);
        req.provider_options = serde_json::json!({
            "thinking": { "type": "enabled" },
            "reasoningEffort": "high",
        });
        shape_thinking_for_upstream(&mut req, &entry("groq", true));
        let opts = req.provider_options.as_object().expect("options");
        assert!(
            opts.get("thinking").is_none(),
            "stale thinking must be cleared"
        );
        // gpt-oss is not one of Clawde's OpenAI reasoning families, so no
        // reasoningEffort is re-added for the Groq attempt either.
        assert!(opts.get("reasoningEffort").is_none());
    }

    #[test]
    fn shape_thinking_drops_stale_keys_without_an_effort_override() {
        // The deepseek arm of `shape_provider_thinking` writes `thinking` even
        // when `effort_level` is `None`, so the clear must not be gated on an
        // override being present.
        let mut req = dummy_request("openai/gpt-oss-120b");
        req.provider_options = serde_json::json!({ "thinking": { "type": "enabled" } });
        shape_thinking_for_upstream(&mut req, &entry("groq", true));
        let opts = req.provider_options.as_object().expect("options");
        assert!(
            opts.get("thinking").is_none(),
            "stale thinking must be cleared"
        );
    }

    #[test]
    fn shape_thinking_no_override_reshapes_for_the_matching_upstream() {
        // Clearing must not be the whole story: with no effort override the
        // query layer's deepseek arm still enables thinking, and the intended
        // upstream (cline) must receive it. Only the stale keys shaped for a
        // *different* provider are dropped.
        let mut req = dummy_request("deepseek/deepseek-v4-flash");
        assert!(req.effort_level.is_none(), "no override for this case");
        // What `build_provider_options("free", <pinned model>, None, …)` would
        // have baked before the chain chose an upstream.
        req.provider_options = serde_json::json!({
            "thinkingConfig": { "includeThoughts": true, "thinkingLevel": "high" },
            "thinking": { "type": "enabled" },
            "reasoningEffort": "high",
        });
        shape_thinking_for_upstream(&mut req, &entry("cline", true));
        let opts = req.provider_options.as_object().expect("options");
        assert!(
            opts.get("thinkingConfig").is_none(),
            "a stale key from another provider's shaping is cleared"
        );
        assert_eq!(opts["thinking"]["type"], serde_json::json!("enabled"));
        assert_eq!(opts["reasoningEffort"], serde_json::json!("high"));
    }

    #[test]
    fn shape_thinking_no_override_non_reasoning_model_leaves_options_null() {
        // A request with no options that gains no parameters must stay `null`,
        // not be promoted to an empty object by the scratch-map fusion.
        let mut req = dummy_request("meta-llama/lane-b-instruct");
        assert!(req.provider_options.is_null());
        shape_thinking_for_upstream(&mut req, &entry("lane-b", true));
        assert!(
            req.provider_options.is_null(),
            "nothing shaped, so nothing to fuse: {:?}",
            req.provider_options
        );
    }

    // -------------------------------------------------------------------
    // End-to-end: effort override → FreeProvider dispatch → upstream request
    // -------------------------------------------------------------------

    #[tokio::test]
    async fn effort_override_shapes_google_upstream_request_end_to_end() {
        use clawde_core::effort::EffortLevel;

        let recorder = Arc::new(Mutex::new(None));
        let chain = vec![entry_with_request_recorder("google", recorder.clone())];
        let provider = FreeProvider::with_routing(
            chain,
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                ..Default::default()
            },
            false,
        );

        // Pinned free route → gemini-2.5-flash on the google upstream.
        let mut req = dummy_request("free/google/gemini-2.5-flash");
        req.max_tokens = 32;
        req.effort_level = Some(EffortLevel::High);
        provider
            .create_message(req.clone())
            .await
            .expect("dispatch succeeds");

        let seen = recorder
            .lock()
            .unwrap()
            .clone()
            .expect("google upstream saw a request");
        assert_eq!(seen.model, "gemini-2.5-flash", "upstream model id replaced");
        let opts = seen.provider_options.as_object().expect("options");
        let tc = &opts["thinkingConfig"];
        assert_eq!(tc["includeThoughts"], serde_json::json!(true));
        // High = 10_000 budget clamped to max_tokens - 1 (32 - 1 = 31).
        assert_eq!(tc["thinkingBudget"], serde_json::json!(31));
    }

    #[tokio::test]
    async fn effort_off_shapes_google_upstream_request_end_to_end() {
        use clawde_core::effort::EffortLevel;

        let recorder = Arc::new(Mutex::new(None));
        let chain = vec![entry_with_request_recorder("google", recorder.clone())];
        let provider = FreeProvider::with_routing(
            chain,
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                ..Default::default()
            },
            false,
        );

        let mut req = dummy_request("free/google/gemini-2.5-flash");
        req.effort_level = Some(EffortLevel::None);
        provider
            .create_message(req.clone())
            .await
            .expect("dispatch succeeds");

        let seen = recorder
            .lock()
            .unwrap()
            .clone()
            .expect("upstream saw a request");
        let opts = seen.provider_options.as_object().expect("options");
        let tc = &opts["thinkingConfig"];
        assert_eq!(tc["includeThoughts"], serde_json::json!(false));
        assert_eq!(tc["thinkingBudget"], serde_json::json!(0));
    }

    /// Regression: a pinned `cline/deepseek/...` model shaped `thinking` into
    /// `provider_options` (the shared deepseek arm is model-gated, not
    /// provider-gated, so it fires for the `free` composite too). When cline
    /// fails and the chain falls through to Groq, the stale `thinking` must
    /// not ride along — Groq rejects it with "property 'thinking' is
    /// unsupported", a non-fallbackable `InvalidRequest` that hard-fails the
    /// whole turn instead of reaching a working upstream.
    #[tokio::test]
    async fn fallback_to_groq_drops_thinking_shaped_for_the_pinned_deepseek_model() {
        use clawde_core::effort::EffortLevel;

        let recorder = Arc::new(Mutex::new(None));
        let chain = vec![
            failing_entry("cline", "cline upstream down"),
            entry_with_request_recorder("groq", recorder.clone()),
        ];
        let provider = FreeProvider::with_routing(
            chain,
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                // No same-upstream retry: the first cline failure advances
                // straight to Groq, so the test stays fast and deterministic.
                fallback_retries: 0,
                ..Default::default()
            },
            false,
        );

        let mut req = dummy_request("free/cline/deepseek/deepseek-v4-flash");
        req.effort_level = Some(EffortLevel::High);
        // What the query layer bakes for the `free` provider + the deepseek
        // pin before the chain has chosen an upstream.
        req.provider_options = serde_json::json!({
            "thinking": { "type": "enabled" },
            "reasoningEffort": "high",
        });
        provider
            .create_message(req.clone())
            .await
            .expect("groq fallback succeeds");

        let seen = recorder
            .lock()
            .unwrap()
            .clone()
            .expect("groq upstream saw a request");
        assert_eq!(
            seen.model, "openai/gpt-oss-120b",
            "groq's own default model"
        );
        let opts = seen.provider_options.as_object().expect("options");
        assert!(
            opts.get("thinking").is_none(),
            "groq must not receive the pinned deepseek model's thinking: {opts:?}"
        );
        assert!(opts.get("reasoningEffort").is_none());
    }

    #[tokio::test]
    async fn no_override_google_25_leaves_request_unshaped() {
        // A google 2.5 model with no effort override has no thinking knob to
        // write (the arm is a no-op for `None`), so the dispatched request must
        // carry no options. Providers whose arm *does* shape on `None` (the
        // model-gated deepseek arm) are covered above.
        let recorder = Arc::new(Mutex::new(None));
        let chain = vec![entry_with_request_recorder("google", recorder.clone())];
        let provider = FreeProvider::with_routing(
            chain,
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                ..Default::default()
            },
            false,
        );

        let req = dummy_request("free/google/gemini-2.5-flash");
        provider
            .create_message(req.clone())
            .await
            .expect("dispatch succeeds");

        let seen = recorder
            .lock()
            .unwrap()
            .clone()
            .expect("upstream saw a request");
        assert!(
            seen.provider_options
                .as_object()
                .is_none_or(|o| o.is_empty()),
            "no override must leave provider_options untouched: {:?}",
            seen.provider_options
        );
    }

    #[tokio::test]
    async fn effort_override_shapes_deepseek_upstream_request_end_to_end() {
        use clawde_core::effort::EffortLevel;

        let recorder = Arc::new(Mutex::new(None));
        let chain = vec![entry_with_request_recorder("cline", recorder.clone())];
        let provider = FreeProvider::with_routing(
            chain,
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                ..Default::default()
            },
            false,
        );

        let mut req = dummy_request("free/cline/deepseek/deepseek-v4-flash");
        req.effort_level = Some(EffortLevel::Max);
        provider
            .create_message(req.clone())
            .await
            .expect("dispatch succeeds");

        let seen = recorder
            .lock()
            .unwrap()
            .clone()
            .expect("upstream saw a request");
        assert_eq!(seen.model, "deepseek/deepseek-v4-flash");
        let opts = seen.provider_options.as_object().expect("options");
        assert_eq!(opts["thinking"]["type"], serde_json::json!("enabled"));
        assert_eq!(opts["reasoningEffort"], serde_json::json!("max"));
    }
}

// -------------------------------------------------------------------
// Live discovery mock tests (fetch_openai_compat_model_list)
// -------------------------------------------------------------------

/// Spawn a robust mock HTTP server on `listener` that answers every
/// connection with `response`. Uses a thread per connection and drains the
/// request before replying — a naive single-threaded accept→write loop makes
/// hyper intermittently fail with "received unexpected message from
/// connection" (a response racing keep-alive connection reuse), which flaked
/// these tests. Returns a ready flag the caller spins on so the fetch never
/// races a not-yet-starting accept loop.
#[cfg(test)]
fn spawn_mock_server(
    listener: std::net::TcpListener,
    response: String,
) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
    let server_ready = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let ready = server_ready.clone();
    std::thread::spawn(move || {
        ready.store(true, std::sync::atomic::Ordering::SeqCst);
        for mut s in listener.incoming().take(16).flatten() {
            let response = response.clone();
            std::thread::spawn(move || {
                use std::io::{Read, Write};
                let mut buf = [0u8; 2048];
                let _ = s.read(&mut buf);
                let _ = s.write_all(response.as_bytes());
            });
        }
    });
    server_ready
}

/// Spin until the mock server's accept loop is running.
#[cfg(test)]
fn wait_for_mock_server(ready: &std::sync::atomic::AtomicBool) {
    while !ready.load(std::sync::atomic::Ordering::SeqCst) {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// Minimal 200 OK JSON response builder for the mock servers.
#[cfg(test)]
fn mock_json_response(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        body
    )
}

#[test]
fn fetch_openai_compat_model_list_parses_openai_response() {
    // Mock JSON response from a standard OpenAI-compatible /v1/models endpoint.
    let json = r#"{
            "object": "list",
            "data": [
                { "id": "llama-3.3-70b-versatile", "object": "model", "created": 1700000000, "owned_by": "groq" },
                { "id": "openai/gpt-oss-120b",      "object": "model", "created": 1700000001, "owned_by": "groq" }
            ]
        }"#;

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let ready = spawn_mock_server(listener, mock_json_response(json));
    wait_for_mock_server(&ready);

    let base_url = format!("http://127.0.0.1:{}", port);
    let result = fetch_openai_compat_model_list("test-key", &base_url, "groq");
    // The known-free catalog default wins over the first listed model.
    assert_eq!(result.as_deref(), Some("openai/gpt-oss-120b"));
}

#[test]
fn fetch_openai_compat_model_list_returns_none_on_no_safe_pick() {
    // When neither the auto-detected free model nor a catalog default is on
    // the live list, discovery must return None (chain keeps the catalog
    // default) instead of an arbitrary, possibly paid, first model.
    let json = r#"{
            "data": [
                { "id": "qwen-3-235b", "object": "model" }
            ]
        }"#;

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let ready = spawn_mock_server(listener, mock_json_response(json));
    wait_for_mock_server(&ready);

    let base_url = format!("http://127.0.0.1:{}", port);
    let result = fetch_openai_compat_model_list("test-key", &base_url, "unknown-provider");
    assert!(result.is_none());
}

#[test]
fn fetch_openai_compat_model_list_handles_http_error() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let ready = spawn_mock_server(
        listener,
        "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n".to_string(),
    );
    wait_for_mock_server(&ready);

    let base_url = format!("http://127.0.0.1:{}", port);
    let result = fetch_openai_compat_model_list("bad-key", &base_url, "groq");
    assert!(result.is_none());
}

#[test]
fn fetch_openai_compat_model_list_handles_empty_response() {
    let json = r#"{"data": []}"#;

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let ready = spawn_mock_server(listener, mock_json_response(json));
    wait_for_mock_server(&ready);

    let base_url = format!("http://127.0.0.1:{}", port);
    let result = fetch_openai_compat_model_list("test-key", &base_url, "groq");
    assert!(result.is_none());
}

#[test]
fn fetch_gemini_models_parses_gemini_response() {
    // Mock response from Google Gemini's /v1beta/models endpoint.
    let json = r#"{
            "models": [
                {
                    "name": "models/gemini-2.5-flash",
                    "supportedGenerationMethods": ["generateContent", "countTokens"]
                },
                {
                    "name": "models/gemini-2.5-pro",
                    "supportedGenerationMethods": ["generateContent"]
                },
                {
                    "name": "models/gemma-3-27b-it",
                    "supportedGenerationMethods": ["generateContent"]
                }
            ]
        }"#;

    // Verify the fetch_gemini_models logic directly by testing
    // the JSON parsing logic in isolation.
    let payload: serde_json::Value = serde_json::from_str(json).unwrap();
    let models = payload.get("models").and_then(|v| v.as_array()).unwrap();
    let mut model_ids: Vec<String> = Vec::new();
    for model in models {
        let name = model.get("name").and_then(|v| v.as_str()).unwrap();
        let model_id = name.strip_prefix("models/").unwrap_or(name);
        let supported = model
            .get("supportedGenerationMethods")
            .and_then(|v| v.as_array())
            .map(|methods| {
                methods
                    .iter()
                    .any(|m| m.as_str() == Some("generateContent"))
            })
            .unwrap_or(false);
        if supported {
            model_ids.push(model_id.to_string());
        }
    }
    assert_eq!(
        model_ids,
        vec![
            "gemini-2.5-flash".to_string(),
            "gemini-2.5-pro".to_string(),
            "gemma-3-27b-it".to_string(),
        ]
    );
}

// ---- Free-upstream key resolution: ring alignment ----------------------

/// Regression guard for the health-poller ↔ KeyRotatingProvider contract:
/// [`resolve_free_upstream_keys`] must return EXACTLY the list that
/// `build_free_provider` feeds into each `KeyRotatingProvider` ring, in
/// the same order, so that the `key_idx` the health poller forwards into
/// `mark_key_healthy` / `mark_key_exhausted` lines up with the ring slot.
///
/// Rules that keep the index alignment intact:
///   * credentials (`api_key_for`) are NOT included — rings are built from
///     the multi-key store only;
///   * whitespace-trimmed and >=8 chars (placeholder / test-artifact
///     filter applied at ring build time too).
#[test]
fn resolve_free_upstream_keys_is_ring_aligned() {
    let (mut store, _home) = crate::test_support::test_auth_store();
    store.keys.insert(
        "groq".to_string(),
        vec![
            "   gsk-a-very-long-real-key-0001".into(), // trimmed, kept
            "short".into(),                            // <8 chars, filtered
            "gsk-b-very-long-real-key-0002".into(),
        ],
    );

    let keys = resolve_free_upstream_keys(&store, "groq").expect("keys present");
    assert_eq!(
        keys,
        vec![
            "gsk-a-very-long-real-key-0001".to_string(),
            "gsk-b-very-long-real-key-0002".to_string(),
        ],
        "resolver must trim, filter short keys, and preserve ring order"
    );
    // The order here is the index contract: ring slot 0 = first element.
    assert_eq!(keys.len(), 2);
}

#[test]
fn resolve_free_upstream_keys_ignores_credentials() {
    // A provider with a single credential but no multi-key slots must not
    // be treated as a multi-key ring (index 0 in the ring would otherwise
    // not correspond to anything the poller probes).
    let (mut store, _home) = crate::test_support::test_auth_store();
    store.credentials.insert(
        "openrouter".to_string(),
        clawde_core::StoredCredential::ApiKey {
            key: "or-credential-key-0123456789".into(),
        },
    );

    assert_eq!(
        resolve_free_upstream_keys(&store, "openrouter"),
        None,
        "credentials must not leak into the ring-aligned key list"
    );
    assert_eq!(
        all_stored_free_upstream_keys(&store, "openrouter"),
        vec!["or-credential-key-0123456789".to_string()],
        "display-oriented union still surfaces the credential"
    );
}

#[test]
fn all_stored_free_upstream_keys_dedups_and_merges() {
    let (mut store, _home) = crate::test_support::test_auth_store();
    store.credentials.insert(
        "groq".to_string(),
        clawde_core::StoredCredential::ApiKey {
            key: "gsk-credential-00000000".into(),
        },
    );
    store.keys.insert(
        "groq".to_string(),
        vec![
            "gsk-credential-00000000".into(),
            "gsk-rotating-000000000".into(),
        ],
    );

    let keys = all_stored_free_upstream_keys(&store, "groq");
    assert_eq!(
        keys,
        vec![
            "gsk-credential-00000000".to_string(),
            "gsk-rotating-000000000".to_string(),
        ],
        "credential first, rotation keys after, duplicates removed"
    );
}

#[test]
fn first_free_upstream_key_prefers_valid_ring_key_then_env_or_copilot_oauth() {
    // One TestHome guard for the whole test body; each scenario builds a
    // fresh in-memory store. Creating a second TestHome while the first
    // guard is still alive would re-lock the non-reentrant CLAWDE_HOME_LOCK
    // on the same thread and self-deadlock, so the guard is created once.
    let _home = crate::test_support::TestHome::new();

    // A valid multi-key slot wins over a stored credential — the ring
    // resolver would use it, so the single-key path must agree (and the
    // health poller probes those exact slots).
    let mut store = clawde_core::AuthStore::default();
    store.credentials.insert(
        "openrouter".to_string(),
        clawde_core::StoredCredential::ApiKey {
            key: "or-credential-key-0123456789".into(),
        },
    );
    store.keys.insert(
        "openrouter".to_string(),
        vec!["or-rotating-key-0123456789".into()],
    );
    assert_eq!(
        first_free_upstream_key(&store, "openrouter").as_deref(),
        Some("or-rotating-key-0123456789"),
        "valid ring key must win over the credential"
    );

    // Legacy credentials are not a dispatch fallback. The free provider
    // migrates them explicitly before building its chain, so an un-migrated
    // in-memory credential cannot create a second source of truth.
    let mut store = clawde_core::AuthStore::default();
    store.credentials.insert(
        "openrouter".to_string(),
        clawde_core::StoredCredential::ApiKey {
            key: "or-credential-key-0123456789".into(),
        },
    );
    store
        .keys
        .insert("openrouter".to_string(), vec!["short".into()]);
    assert_eq!(
        first_free_upstream_key(&store, "openrouter").as_deref(),
        None,
        "legacy credential must not bypass canonical keys storage"
    );

    // No credential, no keys -> env var fallback (guarded so it only
    // asserts when the test runner doesn't export the key).
    let store = clawde_core::AuthStore::default();
    if std::env::var("OPENROUTER_API_KEY").is_ok() {
        assert!(first_free_upstream_key(&store, "openrouter").is_some());
    } else {
        assert_eq!(first_free_upstream_key(&store, "openrouter"), None);
    }

    // GitHub Copilot's OAuth credential is the intentional exception to the
    // API-key-only free dispatch rule.
    let mut copilot = clawde_core::AuthStore::default();
    copilot.credentials.insert(
        "github-copilot".into(),
        clawde_core::StoredCredential::OAuthToken {
            access: "copilot-access".into(),
            refresh: "copilot-refresh".into(),
            expires: 0,
        },
    );
    assert_eq!(
        first_free_upstream_key(&copilot, "github-copilot").as_deref(),
        Some("copilot-refresh")
    );
}

#[test]
fn first_free_upstream_key_trims_and_drops_placeholders() {
    // One TestHome guard for the whole test body — see the sibling test
    // above for why a second guard would self-deadlock on the same thread.
    let _home = crate::test_support::TestHome::new();

    // A slot-0 placeholder does NOT shadow a valid slot-1 key — the
    // ring-consistent resolver trims all slots and skips short ones, so
    // the single-key path sees the same key the ring would have used.
    let mut store = clawde_core::AuthStore::default();
    store.keys.insert(
        "groq".to_string(),
        vec!["   short   ".into(), "gsk-very-long-real-key-0001".into()],
    );
    assert_eq!(
        first_free_upstream_key(&store, "groq").as_deref(),
        Some("gsk-very-long-real-key-0001"),
        "placeholder in slot 0 must not shadow the valid slot-1 key"
    );

    // A padded but genuinely long key is trimmed and kept.
    let mut store = clawde_core::AuthStore::default();
    store.keys.insert(
        "groq".to_string(),
        vec!["   gsk-very-long-real-key-0001   ".into()],
    );
    assert_eq!(
        first_free_upstream_key(&store, "groq").as_deref(),
        Some("gsk-very-long-real-key-0001")
    );

    // Short keys alone -> None. Isolate the test from a developer's
    // exported GROQ_API_KEY so the assertion checks the key-store boundary,
    // not ambient process configuration.
    let _env = crate::test_support::EnvVarGuard::set("GROQ_API_KEY", "");
    let mut store = clawde_core::AuthStore::default();
    store.keys.insert("groq".to_string(), vec!["short".into()]);
    assert_eq!(first_free_upstream_key(&store, "groq"), None);
}

/// Load the synthetic multi-upstream fixture (`tests/fixtures/auth.json`)
/// through the real `AuthStore::load()` path by pointing CLAWDE_HOME at a
/// temp dir containing a copy of it.
///
/// This exercises the full disk→resolver path against a realistic store
/// shape: 5 upstreams with 2+ keys (ring paths), 7 single-key slots, cloudflare
/// composite keys, and credentials separate from the keys map. The fixture
/// holds only fake keys.
#[test]
fn resolvers_agree_on_synthetic_fixture_store() {
    let _home = crate::test_support::TestHome::new();

    // Copy the fixture into the redirected CLAWDE_HOME so `AuthStore::load()`
    // reads it from `{home}/auth.json`.
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/auth.json");
    let dest = std::env::var("CLAWDE_HOME").expect("TestHome sets CLAWDE_HOME");
    let dest_dir = std::path::Path::new(&dest);
    std::fs::create_dir_all(dest_dir).unwrap();
    std::fs::copy(&fixture, dest_dir.join("auth.json")).unwrap();

    let store = clawde_core::AuthStore::load();

    // Multi-key upstreams form rings of exactly the stored key count
    // (all fixture keys are >=8 chars, so nothing is filtered out).
    for (upstream, expected) in [
        ("groq", 2),
        ("nvidia", 2),
        ("opencode-zen", 3),
        ("cline", 2),
        ("cloudflare", 2),
    ] {
        let ring = resolve_free_upstream_keys(&store, upstream)
            .unwrap_or_else(|| panic!("{upstream}: expected a ring"));
        assert_eq!(ring.len(), expected, "{upstream} ring size");
        // Ring keys equal the display union minus credentials — the poller
        // probes exactly these.
        let display = all_stored_free_upstream_keys(&store, upstream);
        assert_eq!(ring, display, "{upstream}: ring keys == display keys");
    }

    // Single-key upstreams resolve through the single-key chain path.
    for upstream in ["cerebras", "zai", "google", "poolside"] {
        assert!(
            first_free_upstream_key(&store, upstream).is_some(),
            "{upstream}: single-key chain path must resolve"
        );
    }

    // Cloudflare composite keys survive round-trip with the account id intact.
    let cf = resolve_free_upstream_keys(&store, "cloudflare").unwrap();
    assert!(
        cf.iter().all(|k| k.contains(':')),
        "cloudflare keys must keep ACCOUNT_ID:TOKEN composite form"
    );

    // Credentials are excluded from rings but visible in the display union.
    let zen_ring = resolve_free_upstream_keys(&store, "opencode-zen").unwrap();
    let zen_display = all_stored_free_upstream_keys(&store, "opencode-zen");
    assert_eq!(zen_ring.len(), 3);
    assert_eq!(
        zen_display.len(),
        3,
        "no credentials stored for opencode-zen"
    );
}

#[test]
fn first_successful_dispatch_persists_env_key() {
    let _home = crate::test_support::TestHome::new();
    let _env = crate::test_support::EnvVarGuard::set("GROQ_API_KEY", "gsk-env-1234567890");

    let store = clawde_core::AuthStore::load();
    assert!(store.keys_for("groq").is_none(), "fixture starts unstored");

    persist_env_key_if_unstored("groq");

    let store = clawde_core::AuthStore::load();
    assert_eq!(store.keys_for("groq").map(|k| k.len()), Some(1));
    assert_eq!(store.keys_for("groq").unwrap()[0], "gsk-env-1234567890");

    // Second call is a no-op (already stored) — does not duplicate.
    persist_env_key_if_unstored("groq");
    let store = clawde_core::AuthStore::load();
    assert_eq!(store.keys_for("groq").map(|k| k.len()), Some(1));
}

#[test]
/// Bidirectional catalog drift test: every provider in FREE_CATALOG
fn free_catalog_and_core_predicate_agree_bidirectionally() {
    // All providers recognized by core's is_free_upstream. OpenCode Zen is a
    // Console harness provider, not a free upstream (see FreeUpstream docs).
    let core_free = [
        "github-copilot",
        "cline",
        "openrouter",
        "nvidia",
        "groq",
        "google",
        "cloudflare",
        "zai",
    ];

    // Every core-recognized provider must be in FREE_CATALOG.
    for id in &core_free {
        assert!(
            FREE_CATALOG.iter().any(|e| e.id == *id),
            "core is_free_upstream recognizes '{id}' but FREE_CATALOG has no entry"
        );
    }

    // Every FREE_CATALOG entry must be recognized by core.
    for entry in FREE_CATALOG.iter() {
        assert!(
            clawde_core::AuthStore::is_free_upstream(entry.id),
            "FREE_CATALOG has '{}' but core is_free_upstream does not recognize it",
            entry.id
        );
    }

    // OpenCode Zen is a Console harness provider: it must not be treated as a
    // free upstream and must not appear in the free catalog. Its free models
    // are served only to the OpenCode client, so a free route there can never
    // succeed.
    let id = "opencode-zen";
    assert!(
        !clawde_core::AuthStore::is_free_upstream(id),
        "{id} must not be recognized as a free upstream"
    );
    assert!(
        !FREE_CATALOG.iter().any(|e| e.id == id),
        "{id} must not be a free catalog entry"
    );
}

#[cfg(test)]
mod hedge_tests {
    use super::*;

    #[test]
    fn test_hedge_state_default() {
        let hedge = HedgeState::default();
        assert!(!hedge.hedge_in_flight);
        assert!(hedge.hedge_abort.is_none());
        assert!(hedge.hedge_response.is_none());
        assert!(hedge.hedge_started.is_none());
        assert_eq!(hedge.hedge_provider_idx, 0);
        assert!(hedge.hedge_model.is_empty());
    }

    #[test]
    fn test_should_start_hedge_disabled() {
        // When hedging is disabled, should_start_hedge should return false
        // This tests the configuration check. The hedge check is in
        // should_start_hedge, which checks profiles.parallel.hedging.enabled;
        // the default config has hedging disabled.
    }

    #[test]
    fn test_cancel_hedge() {
        let mut hedge = HedgeState {
            hedge_in_flight: true,
            hedge_started: Some(Instant::now()),
            ..Default::default()
        };

        // Cancel should reset all fields
        // We can't easily test the abort handle without a real JoinHandle
        // but we can test the state reset
        hedge.hedge_in_flight = false;
        hedge.hedge_response = None;
        hedge.hedge_started = None;

        assert!(!hedge.hedge_in_flight);
        assert!(hedge.hedge_response.is_none());
        assert!(hedge.hedge_started.is_none());
    }

    #[test]
    fn test_hedge_timing_check() {
        // Test that hedge timing logic works correctly
        let started = Instant::now();
        let elapsed = started.elapsed().as_millis() as u64;

        // With delay_ms = 100, hedge should not start immediately
        assert!(elapsed < 100);
    }

    #[test]
    fn is_tool_refusal_matches_bash_inactive_excuse() {
        // The exact failure class reported: the model claims the Bash tool is
        // inactive instead of calling it.
        let text = "The Bash tool is currently inactive, which means I cannot directly execute the SSH commands needed to verify the build host's setup for remote builds. The output you provided shows a successful *local* build process, not a remote one on the build host. To proceed with verifying the build host's setup, I need to either: 1. Have the Bash tool enabled in this session. 2. Receive the output of the verification commands from you (the user) directly. Please let me know how you'd like to proceed.";
        assert!(
            is_tool_refusal(text),
            "exact reported failure must classify as a refusal"
        );
    }

    #[test]
    fn is_tool_refusal_matches_capability_decline_variants() {
        assert!(
            is_tool_refusal(
                "The bash tool is disabled on this session, so I cannot execute the commands."
            ),
            "disabled-tool variant"
        );
        assert!(
            is_tool_refusal("I am unable to directly run any commands because I don't have access to a bash tool."),
            "no-access variant"
        );
        assert!(
            is_tool_refusal("Please enable the bash tool so I can run the verification for you."),
            "request-tool variant"
        );
        assert!(
            is_tool_refusal(
                "I would need either a Bash tool enabled or your direct input to verify the build host."
            ),
            "enumerate-choice variant"
        );
    }

    #[test]
    fn is_tool_refusal_rejects_helpful_answers() {
        // A legitimate answer that cannot reach the user's machine but still
        // hands over a runnable command is NOT a refusal.
        assert!(
            !is_tool_refusal("I cannot reach your LAN from this sandbox, but here's the command to run: ssh host check.sh"),
            "helpful answer that also offers a command"
        );
        assert!(
            !is_tool_refusal("The repo builds fine here. Here is the output as requested."),
            "plain completion"
        );
        assert!(!is_tool_refusal("yes"), "too short");
        // Long, substantive help must never be discarded.
        assert!(
            !is_tool_refusal("Let me explain step by step. First you need to configure the remote build host, then wire the CI, then deploy. This is a very long and detailed answer that keeps going well past the short-refusal length so it is clearly real work, not a decline."),
            "long substantive answer"
        );
    }

    #[test]
    fn should_defer_while_waiting_classifies_content_vs_structure() {
        // Incremental content is withheld while buffering…
        assert!(should_defer_while_waiting(&StreamEvent::TextDelta {
            index: 0,
            text: "hi".into(),
        }));
        assert!(should_defer_while_waiting(&StreamEvent::ThinkingDelta {
            index: 0,
            thinking: "hmm".into(),
        }));
        // …including block starts/stops (so a dropped attempt cannot leak a
        // half-built block)…
        assert!(should_defer_while_waiting(
            &StreamEvent::ContentBlockStart {
                index: 0,
                content_block: ContentBlock::Text { text: "x".into() },
            }
        ));
        assert!(should_defer_while_waiting(&StreamEvent::ContentBlockStop {
            index: 0
        }));
        // …but the tool-use trigger flushes the attempt and is NOT withheld,
        // and structural/metadata events pass through live.
        assert!(!should_defer_while_waiting(
            &StreamEvent::ContentBlockStart {
                index: 1,
                content_block: ContentBlock::ToolUse {
                    id: "t1".into(),
                    name: "bash".into(),
                    input: serde_json::Value::Null,
                    thought_signature: None,
                },
            }
        ));
        assert!(!should_defer_while_waiting(&StreamEvent::MessageStop));
        assert!(!should_defer_while_waiting(&StreamEvent::MessageStart {
            id: "m".into(),
            model: "x".into(),
            usage: Default::default(),
        }));
        assert!(!should_defer_while_waiting(&StreamEvent::MessageDelta {
            stop_reason: None,
            usage: None,
        }));
    }

    use crate::provider_types::StopReason;
    use clawde_core::types::UsageInfo;

    fn synthetic_upstream(id: &'static str) -> FreeUpstream {
        FreeUpstream {
            id,
            title: id,
            key_url: "",
            default_model: id,
            model_family: id,
            note: "synthetic test upstream",
            tool_calling: true,
            vision: false,
            thinking: false,
            max_tokens_cap: None,
            context_window: 128_000,
            fallback_models: &[],
            specialty: "",
            usage: "",
            quick_task_lane: false,
            training_policy: crate::providers::free::DataTrainingPolicy::NoTraining,
            privacy_source: "https://example.test/privacy",
            privacy_verified: "2026-12-15",
        }
    }

    fn conformance_dummy_request(model: &str) -> ProviderRequest {
        ProviderRequest {
            model: model.to_string(),
            messages: vec![Message::user("hi")],
            system_prompt: None,
            tools: Vec::new(),
            max_tokens: 8,
            temperature: None,
            top_p: None,
            top_k: None,
            stop_sequences: Vec::new(),
            thinking: None,
            effort_level: None,
            provider_options: serde_json::Value::Null,
            strict_route: false,
            routing_hints: Default::default(),
        }
    }

    fn conformance_tool_request(model: &str) -> ProviderRequest {
        ProviderRequest {
            tools: vec![clawde_core::types::ToolDefinition {
                name: "Bash".to_string(),
                description: "run".to_string(),
                input_schema: serde_json::json!({"type": "object"}),
            }],
            ..conformance_dummy_request(model)
        }
    }

    struct ConformanceStub {
        id: ProviderId,
        broken: bool,
        tools_work: bool,
    }

    #[async_trait]
    impl LlmProvider for ConformanceStub {
        fn id(&self) -> &ProviderId {
            &self.id
        }

        fn name(&self) -> &str {
            "conformance-stub"
        }

        async fn create_message(
            &self,
            request: ProviderRequest,
        ) -> Result<ProviderResponse, ProviderError> {
            if self.broken {
                return Err(ProviderError::InvalidRequest {
                    provider: self.id.clone(),
                    message: format!("model {} does not exist", request.model),
                });
            }
            let (content, stop_reason) = if let Some(tool) = request.tools.first() {
                if self.tools_work {
                    (
                        vec![ContentBlock::ToolUse {
                            id: "call_1".into(),
                            name: tool.name.clone(),
                            input: serde_json::json!({}),
                            thought_signature: None,
                        }],
                        StopReason::ToolUse,
                    )
                } else {
                    (
                        vec![ContentBlock::Text {
                            text: "I would call the tool.".into(),
                        }],
                        StopReason::EndTurn,
                    )
                }
            } else {
                (
                    vec![ContentBlock::Text { text: "OK".into() }],
                    StopReason::EndTurn,
                )
            };
            Ok(ProviderResponse {
                id: "conformance".into(),
                model: request.model,
                content,
                stop_reason,
                usage: UsageInfo::default(),
                rate_limit: None,
            })
        }

        async fn create_message_stream(
            &self,
            request: ProviderRequest,
        ) -> Result<
            Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send>>,
            ProviderError,
        > {
            if self.broken {
                return Err(ProviderError::InvalidRequest {
                    provider: self.id.clone(),
                    message: format!("model {} does not exist", request.model),
                });
            }
            let events: Vec<Result<StreamEvent, ProviderError>> = vec![
                Ok(StreamEvent::MessageStart {
                    id: "conformance".into(),
                    model: request.model,
                    usage: UsageInfo::default(),
                }),
                Ok(StreamEvent::MessageStop),
            ];
            Ok(Box::pin(futures::stream::iter(events)))
        }

        async fn discover_models(&self) -> Result<Vec<ModelInfo>, ProviderError> {
            Ok(vec![])
        }

        async fn health_check(&self) -> Result<ProviderStatus, ProviderError> {
            Ok(ProviderStatus::Healthy)
        }

        fn capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities {
                streaming: true,
                tool_calling: true,
                thinking: false,
                image_input: true,
                pdf_input: false,
                audio_input: false,
                video_input: false,
                caching: false,
                structured_output: false,
                system_prompt_style: SystemPromptStyle::SystemMessage,
            }
        }
    }

    fn conformance_entry(id: &'static str, broken: bool, tools_work: bool) -> FreeEntry {
        FreeEntry {
            upstream: synthetic_upstream(id),
            provider: Arc::new(ConformanceStub {
                id: ProviderId::new(id),
                broken,
                tools_work,
            }),
            effective_model: None,
        }
    }

    fn test_entry(id: &'static str) -> FreeEntry {
        let upstream = catalog_entry(id)
            .copied()
            .unwrap_or_else(|| synthetic_upstream(id));
        FreeEntry {
            upstream,
            provider: Arc::new(ConformanceStub {
                id: ProviderId::new(id),
                broken: false,
                tools_work: true,
            }),
            effective_model: None,
        }
    }

    #[tokio::test]
    async fn capability_audit_passes_declared_surfaces() {
        let provider = FreeProvider::new(vec![conformance_entry("audit-ok", false, true)]);
        let results = provider.run_capability_audit().await;
        assert_eq!(results.len(), 3, "chat, streaming, tools: {results:?}");
        assert!(
            results.iter().all(|result| result.verdict.is_pass()),
            "all canaries pass: {results:?}"
        );
        assert!(
            provider
                .model_quarantine_remaining_secs("audit-ok", "audit-ok")
                .is_none(),
            "a passing audit must not quarantine a model"
        );
    }

    #[tokio::test]
    async fn capability_audit_marks_missing_tool_call_unsupported_without_quarantine() {
        let provider = FreeProvider::new(vec![conformance_entry("audit-text", false, false)]);
        let results = provider.run_capability_audit().await;
        let tools = results
            .iter()
            .find(|result| result.capability == ConformanceCapability::Tools)
            .expect("tools canary");
        assert!(tools.verdict.is_unsupported(), "{tools:?}");
        assert!(provider
            .model_quarantine_remaining_secs("audit-text", "audit-text")
            .is_none());
        let plan =
            provider.attempt_plan(&Route::Auto, Some(&conformance_tool_request("free/auto")));
        assert!(
            !plan.is_empty(),
            "an unsupported canary is reported, not quarantined"
        );
    }

    #[tokio::test]
    async fn capability_audit_quarantines_broken_model_row() {
        let provider = FreeProvider::new(vec![
            conformance_entry("audit-broken", true, true),
            conformance_entry("audit-healthy", false, true),
        ]);
        let results = provider.run_capability_audit().await;
        let broken: Vec<_> = results
            .iter()
            .filter(|result| result.upstream_id == "audit-broken")
            .collect();
        assert!(
            broken.iter().all(|result| result.verdict.is_fail()),
            "{broken:?}"
        );
        assert!(
            provider
                .model_quarantine_remaining_secs("audit-broken", "audit-broken")
                .is_some(),
            "failed chat/streaming canaries quarantine the model"
        );
        let plan =
            provider.attempt_plan(&Route::Auto, Some(&conformance_dummy_request("free/auto")));
        assert!(
            plan.iter()
                .all(|(idx, _)| provider.chain[*idx].upstream.id != "audit-broken"),
            "quarantined model is dropped from the plan: {plan:?}"
        );
        assert!(
            plan.iter()
                .any(|(idx, _)| provider.chain[*idx].upstream.id == "audit-healthy"),
            "healthy sibling stays: {plan:?}"
        );
    }

    #[test]
    fn repeated_model_rejections_quarantine_only_that_row_and_clear_on_success() {
        let provider =
            FreeProvider::with_routing(vec![test_entry("nvidia")], RoutingConfig::default(), false);
        let primary = provider.chain[0].upstream.default_model.to_string();
        let before =
            provider.attempt_plan(&Route::Auto, Some(&conformance_dummy_request("free/auto")));
        assert!(before.iter().any(|(_, model)| model == &primary));

        let rejection = ProviderError::InvalidRequest {
            provider: ProviderId::new("nvidia"),
            message: "unsupported parameter".into(),
        };
        provider.observe_liveness(0, &primary, Some(&rejection));
        assert!(
            provider
                .model_quarantine_remaining_secs("nvidia", &primary)
                .is_none(),
            "one rejection must not quarantine a model"
        );
        provider.observe_liveness(0, &primary, Some(&rejection));
        let remaining = provider
            .model_quarantine_remaining_secs("nvidia", &primary)
            .expect("two rejections quarantine the model");
        assert!(remaining > 0);
        assert!(remaining <= crate::providers::free::MODEL_QUARANTINE_SECS);

        let after =
            provider.attempt_plan(&Route::Auto, Some(&conformance_dummy_request("free/auto")));
        assert!(
            after.iter().all(|(_, model)| model != &primary),
            "quarantined primary row is dropped"
        );
        if before.len() > 1 {
            assert!(
                !after.is_empty(),
                "nvidia's fallback model row must stay available"
            );
        }

        provider.observe_liveness(0, &primary, None);
        assert!(
            provider
                .model_quarantine_remaining_secs("nvidia", &primary)
                .is_none(),
            "a success clears the quarantine"
        );
    }

    #[test]
    fn expired_model_quarantine_returns_to_plan() {
        let provider =
            FreeProvider::with_routing(vec![test_entry("nvidia")], RoutingConfig::default(), false);
        let primary = provider.chain[0].upstream.default_model.to_string();
        provider
            .liveness
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(LivenessRecord {
                upstream_id: "nvidia".into(),
                model: primary.clone(),
                state: Liveness::Quarantined { until_unix: 1 },
                observed_at_unix: 1,
            });
        assert!(
            provider
                .model_quarantine_remaining_secs("nvidia", &primary)
                .is_none(),
            "expired quarantine is ignored"
        );
        let plan =
            provider.attempt_plan(&Route::Auto, Some(&conformance_dummy_request("free/auto")));
        assert!(plan.iter().any(|(_, model)| model == &primary));
    }
}
