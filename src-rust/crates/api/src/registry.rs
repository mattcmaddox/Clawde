// registry.rs — Registry of all available LLM providers.
//
// Holds an `Arc<dyn LlmProvider>` for each registered provider and exposes
// lookup, health-check, and default-provider helpers.

use std::collections::HashMap;
use std::sync::Arc;

use clawde_core::ProviderId;

use crate::client::ClientConfig;
use crate::provider::{LlmProvider, UpstreamCapacitySummaries};
use crate::provider_types::ProviderStatus;
use crate::providers::{
    AnthropicProvider, AzureProvider, BedrockProvider, CodexProvider, CopilotProvider, FreeEntry,
    FreeProvider, GoogleProvider, KeyRotatingProvider, MinimaxProvider, OpenAiProvider,
    RoutingConfig, FREE_CATALOG,
};

fn normalize_openai_compat_base(override_base: &str) -> String {
    let trimmed = override_base.trim_end_matches('/');
    if trimmed.ends_with("/v1") {
        trimmed.to_string()
    } else {
        format!("{}/v1", trimmed)
    }
}

fn normalize_openai_base(override_base: &str) -> String {
    let trimmed = override_base.trim_end_matches('/');
    if trimmed.ends_with("/v1") {
        trimmed.trim_end_matches("/v1").to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn resolve_provider_api_base(
    config: &clawde_core::config::Config,
    provider_id: &str,
) -> Option<String> {
    let base = config.resolve_provider_api_base(provider_id)?;
    if provider_id == "openai" {
        Some(normalize_openai_base(&base))
    } else if crate::providers::openai_compat_providers::provider_for_id(provider_id).is_some() {
        Some(normalize_openai_compat_base(&base))
    } else {
        Some(base)
    }
}

/// Registry of all available LLM providers.
/// Holds `Arc<dyn LlmProvider>` for each registered provider.
#[derive(Clone)]
pub struct ProviderRegistry {
    providers: HashMap<ProviderId, Arc<dyn LlmProvider>>,
    default_provider_id: ProviderId,
}

fn provider_from_key(provider_id: &str, key: String) -> Option<Arc<dyn LlmProvider>> {
    use crate::providers::openai_compat_providers as p;

    // Cloudflare's OpenAI-compat endpoint embeds the account ID in the URL
    // path, so the stored key is the composite `ACCOUNT_ID:API_TOKEN` and
    // must be parsed by its dedicated factory rather than injected as a
    // plain Bearer token.
    if provider_id == "cloudflare" {
        return Some(Arc::new(p::cloudflare_with_key(&key)));
    }

    if let Some(provider) = p::provider_for_id(provider_id) {
        // An organization-scoped OpenCode Console account is only authorized
        // with `x-org-id`; attach it here so every registration path (auth
        // store slots, config, runtime switch) sends it. The empty probe key
        // used for factory availability skips the lookup, keeping that
        // construction I/O-free.
        let org_id = if provider_id == "opencode-zen" && !key.is_empty() {
            clawde_core::AuthStore::opencode_org_id()
        } else {
            None
        };
        let mut provider = provider.with_api_key(key);
        if let Some(org) = org_id {
            provider = provider.with_header("x-org-id", org);
        }
        return Some(Arc::new(provider));
    }

    match provider_id {
        "anthropic" => Some(Arc::new(AnthropicProvider::from_config(ClientConfig {
            api_key: key,
            ..Default::default()
        }))),
        "minimax" => Some(Arc::new(MinimaxProvider::new(key))),
        "openai" => Some(Arc::new(OpenAiProvider::new(key))),
        "google" => Some(Arc::new(GoogleProvider::new(key))),
        "github-copilot" => Some(Arc::new(CopilotProvider::new(key))),
        "codex" | "openai-codex" => {
            // The Codex provider is OAuth-based; the `key` field is not used.
            // Load from the stored token file instead.
            CodexProvider::from_stored().map(|p| Arc::new(p) as Arc<dyn LlmProvider>)
        }
        "custom-openai" => Some(Arc::new(p::custom_openai().with_api_key(key))),
        // "free" is handled by `build_free_provider` and `runtime_provider_for`
        // because it needs to iterate the full catalog, not a single key.
        _ => None,
    }
}

/// Build the Google provider the free chain dispatches through.
///
/// Google is the only free-catalog vision upstream reachable from a mock: the
/// native wire format keeps its endpoint fixed unless the dev-only
/// `CLAWDE_FREE_BASE_URL_GOOGLE` hook retargets it, which is what
/// `scripts/probes/image-mode-probe.sh` relies on to prove an image-mode turn
/// really carries its image block. Both chain-construction sites go through
/// here so a multi-key and a single-key google entry can never disagree about
/// the endpoint.
fn google_provider(key: String) -> GoogleProvider {
    let mut provider = GoogleProvider::new(key);
    if let Some(base) = crate::providers::free::free_upstream_base_url_override("google") {
        provider = provider.with_base_url(base);
    }
    provider
}

/// Construct the per-key provider for a free-catalog upstream.
///
/// This is the factory a [`KeyRotatingProvider`] calls once per request, so an
/// upstream it returns `None` for cannot rotate. It also must cover every
/// descendant of [`FREE_CATALOG`] — a ring resolves the factory lazily, per
/// request, which turns a missing arm into a panic on first dispatch rather
/// than a failure at build time. `every_catalog_upstream_has_a_multi_key_factory`
/// asserts that across the whole catalog.
fn build_multi_key_provider(upstream_id: &str, key: String) -> Option<Arc<dyn LlmProvider>> {
    match upstream_id {
        "google" => Some(Arc::new(google_provider(key)) as Arc<dyn LlmProvider>),
        "cloudflare" => {
            let mut provider = crate::providers::openai_compat_providers::cloudflare_with_key(&key);
            if let Some(base) =
                crate::providers::free::free_upstream_base_url_override("cloudflare")
            {
                provider = provider.with_base_url(base);
            }
            Some(Arc::new(provider) as Arc<dyn LlmProvider>)
        }
        "github-copilot" => Some(Arc::new(CopilotProvider::new(key)) as Arc<dyn LlmProvider>),
        id => {
            let provider = crate::providers::openai_compat_providers::provider_for_id(id)?;
            // `multi_key_factory_available` calls this with an empty probe key
            // to ask which ids have a factory; reading OpenCode's credential
            // store for that would be I/O at construction.
            let org_id = if id == "opencode-zen" && !key.is_empty() {
                clawde_core::AuthStore::opencode_org_id()
            } else {
                None
            };
            let mut provider = provider.with_api_key(key);
            if let Some(org) = org_id {
                provider = provider.with_header("x-org-id", org);
            }
            if let Some(base) = crate::providers::free::free_upstream_base_url_override(id) {
                provider = provider.with_base_url(base);
            }
            Some(Arc::new(provider) as Arc<dyn LlmProvider>)
        }
    }
}

/// Whether an upstream can be wrapped in a [`KeyRotatingProvider`].
///
/// The probe key is a throwaway: every branch only stores it, none of them
/// perform I/O at construction, and the point is to ask the arms above rather
/// than to keep a second list in sync with them.
fn multi_key_factory_available(upstream_id: &str) -> bool {
    build_multi_key_provider(upstream_id, String::new()).is_some()
}

/// Build a [`FreeProvider`] by walking [`FREE_CATALOG`] and pulling any keys
/// the user has stored in the auth store. Each catalog entry whose upstream
/// has a key becomes one link in the fallback chain.
///
/// When an upstream has **multiple** keys in the auth store's multi-key store
/// (set via `set_keys` / `add_key`), that upstream is wrapped in a
/// [`KeyRotatingProvider`] so keys are automatically rotated on exhaustion.
/// Single-key entries work exactly as before.
///
/// Returns `None` only if *no* catalog entry has a configured key — a single
/// key is enough to run, and more is better.
pub fn build_free_provider(config: &clawde_core::config::Config) -> Option<Arc<dyn LlmProvider>> {
    let mut auth_store = clawde_core::AuthStore::load();
    // Free-catalog API keys have exactly one canonical destination:
    // auth.json.keys. Migrate legacy single credentials before resolving the
    // chain; cooldown/key-ring state is never a credential source.
    auth_store.migrate_legacy_free_credentials();
    let mut chain: Vec<FreeEntry> = Vec::new();

    // Parse optional routing config from `settings.json` → `providers.free.options.routing`.
    // If absent or malformed, the default (Sequential) is used.
    let routing = config
        .provider_configs
        .get("free")
        .and_then(|pc| pc.options.get("routing"))
        .and_then(|v| serde_json::from_value::<RoutingConfig>(v.clone()).ok());
    let disabled_upstreams: Vec<&str> = routing
        .as_ref()
        .map(|r| r.disabled_upstreams.iter().map(|s| s.as_str()).collect())
        .unwrap_or_default();

    // Auto-detect the best free model for each upstream from models.dev.
    // Falls back to the hardcoded default_model when models.dev is unreachable
    // or no free model is found for a given upstream.
    let auto_defaults = crate::providers::free::fetch_best_free_models_from_modelsdev();
    let effective_model = |upstream_id: &str| auto_defaults.get(upstream_id).cloned();

    for upstream in FREE_CATALOG {
        // Skip disabled upstreams even if they have keys configured.
        if disabled_upstreams.contains(&upstream.id) {
            continue;
        }
        // --- multi-key path (2+ keys → wrap in KeyRotatingProvider) ---
        // Uses the ring-aligned resolver so the ring's key order and slot
        // indices are exactly the list the health poller probes (it forwards
        // key_idx into these rings). The OpenCode Zen fallbacks and the
        // >=8-char placeholder filter live in that one helper.
        let multi_keys: Option<Vec<String>> =
            crate::providers::free::resolve_free_upstream_keys(&auth_store, upstream.id)
                .filter(|k| k.len() > 1);

        if let Some(keys) = multi_keys {
            if !multi_key_factory_available(upstream.id) {
                // Degrade instead of aborting: the single-key path below would
                // skip this upstream for the same reason, so `continue` leaves
                // the chain identical to what a one-key user sees. A startup
                // panic here would take every other configured upstream down
                // with it over one unusable entry.
                tracing::warn!(
                    "free chain: '{}' has {} stored keys but no per-key factory; \
                     skipping the upstream",
                    upstream.id,
                    keys.len(),
                );
                continue;
            }
            let upstream_id = upstream.id.to_string();
            let upstream_name = upstream.title.to_string();
            let mut rotating = KeyRotatingProvider::new_with_persistence(
                upstream_id.clone(),
                upstream_name,
                keys,
                move |key| match build_multi_key_provider(&upstream_id, key.to_string()) {
                    Some(provider) => provider,
                    // Unreachable: the entry below is only recorded after
                    // `multi_key_factory_available` succeeds for this id, and
                    // both go through the same match arms.
                    None => {
                        unreachable!("multi-key factory vanished after the chain entry was built")
                    }
                },
            );
            // The FreeProvider already handles fallback at a higher level —
            // disable the per-upstream recovery loop so that an exhausted
            // key returns immediately instead of sleeping/retrying.
            rotating.set_skip_recovery_loop(true);
            chain.push(FreeEntry {
                upstream: *upstream,
                provider: Arc::new(rotating),
                effective_model: effective_model(upstream.id),
            });
            continue;
        }

        // --- single-key path ---
        // Same validation as the multi-key resolver (trim + >=8 placeholder
        // guard, OpenCode Zen fallbacks) via first_free_upstream_key.
        let Some(key) = crate::providers::free::first_free_upstream_key(&auth_store, upstream.id)
        else {
            continue;
        };

        let provider: Option<Arc<dyn LlmProvider>> = match upstream.id {
            "google" => Some(Arc::new(google_provider(key))),
            "cloudflare" => {
                let mut p = crate::providers::openai_compat_providers::cloudflare_with_key(&key);
                if let Some(base) =
                    crate::providers::free::free_upstream_base_url_override("cloudflare")
                {
                    p = p.with_base_url(base);
                }
                Some(Arc::new(p) as Arc<dyn LlmProvider>)
            }
            "github-copilot" => Some(Arc::new(CopilotProvider::new(key)) as Arc<dyn LlmProvider>),
            id => crate::providers::openai_compat_providers::provider_for_id(id).map(|p| {
                // An organization-scoped OpenCode Console account is only
                // authorized when the request names the org; a personal one
                // has no org and needs no header.
                let org_id = if id == "opencode-zen" {
                    clawde_core::AuthStore::opencode_org_id()
                } else {
                    None
                };
                let mut p = p.with_api_key(key);
                if let Some(org) = org_id {
                    p = p.with_header("x-org-id", org);
                }
                if let Some(base) = crate::providers::free::free_upstream_base_url_override(id) {
                    p = p.with_base_url(base);
                }
                Arc::new(p) as Arc<dyn LlmProvider>
            }),
        };

        if let Some(provider) = provider {
            chain.push(FreeEntry {
                upstream: *upstream,
                provider,
                effective_model: effective_model(upstream.id),
            });
        }
    }

    // Run live free-model discovery for any upstream that supports it.
    // This is the extensible pattern for providers like Cline whose free
    // models change frequently and can be queried via a live API endpoint.
    // To add a new provider: add a variant to FreeModelDiscovery, wire it
    // in discovery_for() and run_live_discovery() in free.rs.
    for entry in &mut chain {
        let upstream_id = entry.upstream.id;
        if let Some(free_model) =
            crate::providers::free::run_live_discovery(upstream_id, &auth_store)
        {
            entry.effective_model = Some(free_model);
        }
    }

    // Collect the FULL discovered free-model lists for the Alt+J/K popup
    // (model-first: every currently-free model per configured upstream, not
    // just the chain's effective pick). Reads the same per-upstream
    // live-discovery cache populated above, so configured upstreams with a
    // successful single probe don't re-fetch; upstreams without a discovery
    // source fall back to their effective model so the popup still lists
    // them. Ollama (a local chain tail, not a FREE_CATALOG member) is
    // excluded — the popup is free-providers only.
    let model_lists: Vec<crate::providers::free::FreeModelListEntry> = chain
        .iter()
        .filter(|entry| crate::providers::free::catalog_entry(entry.upstream.id).is_some())
        .filter_map(|entry| {
            let upstream_id = entry.upstream.id;
            let list = crate::providers::free::run_live_discovery_models(upstream_id, &auth_store)
                .or_else(|| entry.effective_model.clone().map(|m| vec![m]))?;
            if list.is_empty() {
                return None;
            }
            Some((
                upstream_id.to_string(),
                entry.upstream.title.to_string(),
                list,
            ))
        })
        .collect();
    crate::providers::free::store_free_model_lists(model_lists);

    // Report any upstream the liveness gate is currently suppressing, so a
    // chain that is shorter than expected explains itself in the log instead of
    // silently routing around a retired or blocked model.
    for record in crate::providers::free::liveness_records() {
        if record.state.is_usable() {
            continue;
        }
        tracing::warn!(
            "free chain: {} is {} (model {}); its plan rows are suppressed \
             until a probe sees it recover",
            record.upstream_id,
            record.state.label(),
            record.model
        );
    }

    if chain.is_empty() {
        return None;
    }
    let provider = FreeProvider::with_routing(
        chain,
        routing.unwrap_or_default(),
        FreeProvider::ENABLE_EMPTY_COOLDOWN_PERSISTENCE,
    )
    // Share the process-wide liveness store so the TUI and this startup log
    // can read what dispatch observed. Tests get an isolated store instead.
    .share_liveness();
    // Store free model defaults for the TUI /ctx-viz overlay
    crate::providers::free::store_free_model_defaults(provider.free_model_defaults());
    Some(Arc::new(provider) as Arc<dyn LlmProvider>)
}

pub fn provider_from_config(
    config: &clawde_core::config::Config,
    provider_id: &str,
) -> Option<Arc<dyn LlmProvider>> {
    let provider_cfg = config.provider_configs.get(provider_id);
    if provider_cfg.is_some_and(|provider| !provider.enabled) {
        return None;
    }

    let api_key = config.resolve_provider_api_key(provider_id);
    let api_base = resolve_provider_api_base(config, provider_id).filter(|base| !base.is_empty());

    use crate::providers;

    match provider_id {
        "anthropic" => None,
        // Composite "Free" provider — two keys are pulled internally from the
        // auth store; the `api_key` resolved above is ignored.
        "free" => build_free_provider(config),
        "openai" => {
            let mut provider = OpenAiProvider::new(api_key.unwrap_or_default());
            if let Some(base) = api_base {
                provider = provider.with_base_url(base);
            }
            Some(Arc::new(provider))
        }
        "google" => api_key.map(|key| Arc::new(GoogleProvider::new(key)) as Arc<dyn LlmProvider>),
        "minimax" => api_key.map(|key| {
            let mut provider = MinimaxProvider::new(key);
            if let Some(base) = api_base {
                provider = provider.with_base_url(base);
            }
            if let Some(service_tier) = provider_cfg
                .and_then(|config| config.options.get("service_tier"))
                .and_then(|value| value.as_str())
                .filter(|value| !value.is_empty())
            {
                provider = provider.with_service_tier(service_tier);
            }
            Arc::new(provider) as Arc<dyn LlmProvider>
        }),
        "azure" => {
            let resource_name = provider_cfg
                .and_then(|provider| provider.options.get("resource_name"))
                .and_then(|value| value.as_str())
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
                .or_else(|| {
                    std::env::var("AZURE_RESOURCE_NAME")
                        .ok()
                        .filter(|value| !value.is_empty())
                });

            match (resource_name, api_key) {
                (Some(resource_name), Some(key)) => {
                    Some(Arc::new(AzureProvider::new(resource_name, key)) as Arc<dyn LlmProvider>)
                }
                _ => None,
            }
        }
        "ollama" => {
            let host = clawde_core::config::resolve_ollama_host()?;
            let inner = providers::ollama().with_base_url(
                clawde_core::config::normalize_ollama_host(&host)
                    .map(|h| format!("{h}/v1"))
                    .unwrap_or_else(|| "http://0.0.0.0:1/v1".to_string()),
            );
            Some(Arc::new(providers::OllamaNativeProvider::new(inner, host)))
        }
        "lmstudio" | "lm-studio" => {
            let mut provider = providers::lm_studio();
            if let Some(base) = api_base {
                provider = provider.with_base_url(base);
            }
            Some(Arc::new(provider))
        }
        "llamacpp" | "llama-cpp" | "llama-server" => {
            let mut provider = providers::llama_cpp();
            if let Some(base) = api_base {
                provider = provider.with_base_url(base);
            }
            Some(Arc::new(provider))
        }
        "deepseek" => {
            let mut provider = providers::deepseek();
            if let Some(key) = api_key {
                provider = provider.with_api_key(key);
            }
            if let Some(base) = api_base {
                provider = provider.with_base_url(base);
            }
            Some(Arc::new(provider))
        }
        "groq" => {
            let mut provider = providers::groq();
            if let Some(key) = api_key {
                provider = provider.with_api_key(key);
            }
            if let Some(base) = api_base {
                provider = provider.with_base_url(base);
            }
            Some(Arc::new(provider))
        }
        "xai" => {
            let mut provider = providers::xai();
            if let Some(key) = api_key {
                provider = provider.with_api_key(key);
            }
            if let Some(base) = api_base {
                provider = provider.with_base_url(base);
            }
            Some(Arc::new(provider))
        }
        "openrouter" => {
            let mut provider = providers::openrouter();
            if let Some(key) = api_key {
                provider = provider.with_api_key(key);
            }
            if let Some(base) = api_base {
                provider = provider.with_base_url(base);
            }
            Some(Arc::new(provider))
        }
        "github-copilot" => {
            // Try env/api_key first, fall back to stored OAuth token from /connect.
            api_key
                .map(|key| Arc::new(CopilotProvider::new(key)) as Arc<dyn LlmProvider>)
                .or_else(|| {
                    CopilotProvider::from_auth_store().map(|p| Arc::new(p) as Arc<dyn LlmProvider>)
                })
        }
        "codex" | "openai-codex" => {
            CodexProvider::from_stored().map(|provider| Arc::new(provider) as Arc<dyn LlmProvider>)
        }
        _ => api_key.and_then(|key| provider_from_key(provider_id, key)),
    }
}

pub fn runtime_provider_for(provider_id: &str) -> Option<Arc<dyn LlmProvider>> {
    use crate::providers::openai_compat_providers as p;

    // Local providers never require an API key — build them directly so that
    // the auth-store bypass below doesn't silently drop them.
    // Accept both the hyphenated canonical IDs ("llama-cpp", "lm-studio") and
    // the non-hyphenated aliases ("llamacpp", "lmstudio") used throughout the
    // TUI / connect dialog.
    match provider_id {
        "ollama" => {
            return crate::providers::ollama_native()
                .map(|provider| Arc::new(provider) as Arc<dyn LlmProvider>);
        }
        "lmstudio" | "lm-studio" => return Some(Arc::new(p::lm_studio())),
        // "llama-server" is the binary name for the modern llama.cpp server.
        "llamacpp" | "llama-cpp" | "llama-server" => return Some(Arc::new(p::llama_cpp())),
        "codex" | "openai-codex" => {
            return CodexProvider::from_stored().map(|p| Arc::new(p) as Arc<dyn LlmProvider>);
        }
        // "free" pulls two keys (Zen + OpenRouter) from the auth store and
        // wraps them in a fallback composite — handled here so the generic
        // single-key path below doesn't short-circuit on a missing key.
        // Load the settings config so routing strategy can be threaded through.
        "free" => {
            let cfg = clawde_core::config::Settings::load_sync()
                .map(|s| s.effective_config())
                .unwrap_or_default();
            return build_free_provider(&cfg);
        }
        _ => {}
    }

    let auth_store = clawde_core::AuthStore::load();

    // Check for multi-key setup first: when 2+ keys are configured, wrap
    // the provider in a KeyRotatingProvider for automatic rotation.
    if let Some(keys) = auth_store.keys_for(provider_id) {
        // Cloud API keys are always at least 8 characters. Shorter values
        // are placeholders or test artifacts that would fail with AuthFailed
        // and poison the whole rotation pool (see key_ring.rs).
        let real_keys: Vec<String> = keys
            .iter()
            .map(|k| k.trim().to_string())
            .filter(|k| k.len() >= 8)
            .collect();
        if real_keys.len() > 1 {
            // A stored slot can name a provider Clawde no longer supports
            // (`opencode-go`); skip it rather than panicking inside the ring
            // factory on the first request.
            provider_from_key(provider_id, String::new())?;
            let pid_owned = provider_id.to_string();
            let rotating = KeyRotatingProvider::new_with_persistence(
                pid_owned.clone(),
                pid_owned.clone(),
                real_keys,
                move |key| {
                    // Pre-checked above: this provider id builds for any key.
                    provider_from_key(&pid_owned, key.to_string())
                        .expect("runtime_provider_for: provider_from_key failed")
                },
            );
            return Some(Arc::new(rotating));
        }
    }

    let key = auth_store.api_key_for(provider_id)?;
    if key.is_empty() {
        return None;
    }
    // Cloud API keys are always at least 8 characters. Shorter values are
    // placeholders or test artifacts that would fail with AuthFailed.
    if key.trim().len() < 8 {
        return None;
    }
    provider_from_key(provider_id, key)
}

/// Type alias for the empty-cooldown summaries returned by [`ProviderRegistry::empty_cooldown_summaries`].
pub type EmptyCooldownSummaries = Vec<(String, Vec<(String, u32, Option<u64>)>)>;

/// Type alias for per-upstream key-health summaries returned by
/// [`ProviderRegistry::upstream_key_health_summaries`].
pub type UpstreamKeyHealthSummaries = Vec<(String, Vec<(String, usize, usize, Option<u64>)>)>;

/// Type alias for per-upstream cooldown summaries returned by
/// [`ProviderRegistry::upstream_cooldown_summaries`].
pub type UpstreamCooldownSummaries = Vec<(String, Vec<(String, String, Option<u64>)>)>;

/// Type alias for per-upstream dispatch success-rate summaries returned by
/// [`ProviderRegistry::upstream_success_rate_summaries`].
pub type UpstreamSuccessRateSummaries = Vec<(String, Vec<(String, Option<f64>)>)>;

/// Type alias for per-upstream average-latency summaries returned by
/// [`ProviderRegistry::upstream_latency_summaries`].
pub type UpstreamLatencySummaries = Vec<(String, Vec<(String, Option<f64>)>)>;

/// Type alias for per-upstream per-task dispatch success-rate summaries
/// returned by [`ProviderRegistry::upstream_task_success_rate_summaries`].
/// Mirrors the trait's [`UpstreamTaskSuccessRates`] shape (`Option<f64>` —
/// `None` before a task's first dispatch); consumers filter to `Some`.
pub type UpstreamTaskSuccessRateSummaries =
    Vec<(String, Vec<(String, Vec<(String, Option<f64>)>)>)>;

/// Type alias for per-upstream dispatch-count summaries returned by
/// [`ProviderRegistry::upstream_dispatch_count_summaries`].
pub type UpstreamDispatchCountSummaries = Vec<(String, Vec<(String, u32)>)>;

/// Type alias for per-upstream last-failure summaries returned by
/// [`ProviderRegistry::upstream_last_failure_summaries`].
pub type UpstreamLastFailureSummaries = Vec<(String, Vec<(String, String)>)>;

impl ProviderRegistry {
    /// Create an empty registry whose default provider ID is free mode — the
    /// product default. Anthropic is paid-only and must be selected explicitly
    /// (`--provider anthropic`, `provider: "anthropic"`); it is never the
    /// fallback default. `from_config` re-points the default at the active
    /// provider when it is registered.
    pub fn new() -> Self {
        Self {
            providers: HashMap::new(),
            default_provider_id: ProviderId::new(ProviderId::FREE),
        }
    }

    /// Rebuild the "free" composite provider from the current config and
    /// register (or remove) it in-place.  This is safe to call at runtime
    /// so that `/ollama` and similar toggles take effect immediately.
    pub fn rebuild_free(&mut self, config: &clawde_core::config::Config) {
        let free_id = ProviderId::new("free");
        if let Some(new_free) = build_free_provider(config) {
            self.providers.insert(free_id, new_free);
        } else {
            self.providers.remove(&free_id);
        }
    }

    /// Register a provider. Returns `&mut self` for builder chaining.
    pub fn register(&mut self, provider: Arc<dyn LlmProvider>) -> &mut Self {
        let id = provider.id().clone();
        self.providers.insert(id, provider);
        self
    }

    /// Set the default provider by ID.
    ///
    /// # Panics
    /// Panics if no provider with that ID has been registered.
    pub fn set_default(&mut self, id: ProviderId) -> &mut Self {
        assert!(
            self.providers.contains_key(&id),
            "set_default: provider '{}' is not registered",
            id,
        );
        self.default_provider_id = id;
        self
    }

    /// Get a provider by ID.
    pub fn get(&self, id: &ProviderId) -> Option<&Arc<dyn LlmProvider>> {
        self.providers.get(id)
    }

    /// Get the default provider.
    pub fn default_provider(&self) -> Option<&Arc<dyn LlmProvider>> {
        self.providers.get(&self.default_provider_id)
    }

    /// Get the default provider ID.
    pub fn default_provider_id(&self) -> &ProviderId {
        &self.default_provider_id
    }

    /// List all registered provider IDs.
    pub fn provider_ids(&self) -> Vec<&ProviderId> {
        self.providers.keys().collect()
    }

    /// Collect key-ring summaries from all registered providers that support
    /// automatic key rotation. Each entry is `(provider_name, active_count,
    /// total_keys, earliest_retry_secs)` where `earliest_retry_secs` is the
    /// seconds until the next key becomes available, or `None` when all keys
    /// are active.
    pub fn key_ring_summaries(&self) -> Vec<(String, usize, usize, Option<u64>)> {
        let mut summaries = Vec::new();
        for (id, provider) in &self.providers {
            if let Some((active, total, retry)) = provider.key_ring_status() {
                if total > 0 {
                    summaries.push((id.to_string(), active, total, retry));
                }
            }
        }
        summaries.sort_by(|a, b| a.0.cmp(&b.0));
        summaries
    }

    /// Collect active privacy-filter names from all registered providers
    /// that enforce one. Each entry is `(provider_name, filter_name)`, sorted
    /// by provider name.
    pub fn privacy_filter_summaries(&self) -> Vec<(String, String)> {
        let mut summaries: Vec<(String, String)> = self
            .providers
            .iter()
            .filter_map(|(id, provider)| {
                provider
                    .privacy_filter_name()
                    .map(|name| (id.to_string(), name.to_string()))
            })
            .collect();
        summaries.sort_by(|a, b| a.0.cmp(&b.0));
        summaries
    }

    /// Collect empty-completion cooldown summaries from all registered
    /// providers that multiplex upstreams. Each entry is
    /// `(provider_name, Vec<(upstream_id, consecutive_empties, retry_secs)>)`
    /// and only includes upstreams with at least one recorded empty
    /// completion. Sorted by provider name.
    pub fn empty_cooldown_summaries(&self) -> EmptyCooldownSummaries {
        let mut summaries = Vec::new();
        for (id, provider) in &self.providers {
            let entries = provider.upstream_empty_cooldowns();
            if !entries.is_empty() {
                summaries.push((id.to_string(), entries));
            }
        }
        summaries.sort_by(|a, b| a.0.cmp(&b.0));
        summaries
    }

    /// Collect per-upstream key-ring health from all registered composite
    /// providers. Each entry is `(provider_name, Vec<(upstream_id,
    /// active_keys, total_keys, retry_secs)>)` and only includes providers
    /// that report at least one upstream with a key ring. Sorted by provider
    /// name.
    pub fn upstream_key_health_summaries(&self) -> UpstreamKeyHealthSummaries {
        let mut summaries = Vec::new();
        for (id, provider) in &self.providers {
            let entries = provider.upstream_key_health();
            if !entries.is_empty() {
                summaries.push((id.to_string(), entries));
            }
        }
        summaries.sort_by(|a, b| a.0.cmp(&b.0));
        summaries
    }

    /// Collect read-only capacity status from registered composite providers.
    /// Providers with no fresh header or explicit local estimate contribute no
    /// rows, keeping command output compact and avoiding false "0%" signals.
    pub fn upstream_capacity_summaries(&self) -> UpstreamCapacitySummaries {
        let mut summaries = Vec::new();
        for (id, provider) in &self.providers {
            let entries = provider.upstream_capacity();
            if !entries.is_empty() {
                summaries.push((id.to_string(), entries));
            }
        }
        summaries.sort_by(|a, b| a.0.cmp(&b.0));
        summaries
    }

    /// Collect per-upstream cooldown state (empty-completion + 5xx /
    /// circuit-breaker) from all registered composite providers. Each entry
    /// is `(provider_name, Vec<(upstream_id, kind, retry_secs)>)` where
    /// `kind` is `"empty"` or `"5xx"`. Sorted by provider name.
    pub fn upstream_cooldown_summaries(&self) -> UpstreamCooldownSummaries {
        let mut summaries = Vec::new();
        for (id, provider) in &self.providers {
            let entries = provider.upstream_cooldowns();
            if !entries.is_empty() {
                summaries.push((id.to_string(), entries));
            }
        }
        summaries.sort_by(|a, b| a.0.cmp(&b.0));
        summaries
    }

    /// Collect per-upstream dispatch success rates from all registered
    /// composite providers. Each entry is `(provider_name, Vec<(upstream_id,
    /// success_rate)>)` where `success_rate` is 0.0–1.0 (or `None` before the
    /// first dispatch). Sorted by provider name.
    pub fn upstream_success_rate_summaries(&self) -> UpstreamSuccessRateSummaries {
        let mut summaries = Vec::new();
        for (id, provider) in &self.providers {
            let entries = provider.upstream_success_rates();
            if !entries.is_empty() {
                summaries.push((id.to_string(), entries));
            }
        }
        summaries.sort_by(|a, b| a.0.cmp(&b.0));
        summaries
    }

    /// Collect per-upstream average dispatch latency from all registered
    /// composite providers. Each entry is `(provider_name, Vec<(upstream_id,
    /// avg_secs)>)` where `avg_secs` is the sliding-window average (or `None`
    /// before the first sample). Sorted by provider name.
    pub fn upstream_latency_summaries(&self) -> UpstreamLatencySummaries {
        let mut summaries = Vec::new();
        for (id, provider) in &self.providers {
            let entries = provider.upstream_latencies();
            if !entries.is_empty() {
                summaries.push((id.to_string(), entries));
            }
        }
        summaries.sort_by(|a, b| a.0.cmp(&b.0));
        summaries
    }

    /// Collect per-upstream last recorded failure reasons from all
    /// registered providers that report them (the free provider's
    /// `/keys health` view). Entries with no failure are omitted.
    pub fn upstream_last_failure_summaries(&self) -> UpstreamLastFailureSummaries {
        let mut summaries = Vec::new();
        for (id, provider) in &self.providers {
            let entries: Vec<(String, String)> = provider
                .upstream_last_failures()
                .into_iter()
                .filter_map(|(u, reason)| reason.map(|r| (u, r)))
                .collect();
            if !entries.is_empty() {
                summaries.push((id.to_string(), entries));
            }
        }
        summaries.sort_by(|a, b| a.0.cmp(&b.0));
        summaries
    }

    /// Collect per-upstream per-task dispatch success rates from all
    /// registered composite providers. Each entry is `(provider_name,
    /// Vec<(upstream_id, [(task_key, success_rate)])>)` — only tasks with at
    /// least one recorded dispatch appear, so the /keys health view can show
    /// the same per-task picture as the routing dialog (spec §8.6). Sorted by
    /// provider name.
    pub fn upstream_task_success_rate_summaries(&self) -> UpstreamTaskSuccessRateSummaries {
        let mut summaries = Vec::new();
        for (id, provider) in &self.providers {
            let entries = provider.upstream_task_success_rates();
            if !entries.is_empty() {
                summaries.push((id.to_string(), entries));
            }
        }
        summaries.sort_by(|a, b| a.0.cmp(&b.0));
        summaries
    }

    /// Collect per-upstream recorded dispatch counts from all registered
    /// composite providers. Each entry is `(provider_name, Vec<(upstream_id,
    /// dispatch_count)>)` — the trust signal behind a success rate (spec
    /// §8.6), surfaced by the routing dialog's perf view and the agent-facing
    /// UpstreamHealth tool. Sorted by provider name.
    pub fn upstream_dispatch_count_summaries(&self) -> UpstreamDispatchCountSummaries {
        let mut summaries = Vec::new();
        for (id, provider) in &self.providers {
            let entries = provider.upstream_dispatch_counts();
            if !entries.is_empty() {
                summaries.push((id.to_string(), entries));
            }
        }
        summaries.sort_by(|a, b| a.0.cmp(&b.0));
        summaries
    }

    /// Check health of all providers sequentially.
    /// Returns `(provider_id, status)` pairs.
    pub async fn check_all_health(&self) -> Vec<(ProviderId, ProviderStatus)> {
        let mut results = Vec::new();
        for (id, provider) in &self.providers {
            let status = provider
                .health_check()
                .await
                .unwrap_or(ProviderStatus::Unavailable {
                    reason: "health check failed".to_string(),
                });
            results.push((id.clone(), status));
        }
        results
    }

    /// Convenience: build a registry with just Anthropic registered.
    /// The registry's product default remains Free Mode; this helper is for
    /// callers that explicitly need an Anthropic-only registry. Takes the same
    /// [`ClientConfig`] that [`AnthropicClient`] takes.
    ///
    /// [`AnthropicClient`]: crate::client::AnthropicClient
    pub fn with_anthropic(config: ClientConfig) -> Self {
        let mut registry = Self::new();
        let provider = Arc::new(AnthropicProvider::from_config(config));
        registry.register(provider);
        registry
    }

    pub fn from_config(
        config: &clawde_core::config::Config,
        anthropic_config: ClientConfig,
    ) -> Self {
        // Apply the user-configured request timeout (issue #175) before any
        // provider HTTP clients are built, so they all honour it. Uses the
        // active provider's resolved value (per-provider override or global).
        crate::set_request_timeout_secs(
            config.resolve_request_timeout_secs(config.selected_provider_id()),
        );
        let mut registry = Self::from_environment_with_auth_store(anthropic_config);
        let active_provider = config.selected_provider_id();

        let mut configured_provider_ids: Vec<String> =
            config.provider_configs.keys().cloned().collect();
        if configured_provider_ids
            .iter()
            .all(|id| id != active_provider)
        {
            configured_provider_ids.push(active_provider.to_string());
        }

        for provider_id in configured_provider_ids {
            if let Some(provider) = provider_from_config(config, &provider_id) {
                registry.register(provider);
            }
        }

        let default_provider_id = ProviderId::new(active_provider);
        if registry.get(&default_provider_id).is_some() {
            registry.set_default(default_provider_id);
        }

        registry
    }

    /// Register providers from the auth store's multi-key store (`keys` map)
    /// that weren't already registered from credentials or env vars.
    ///
    /// Providers with 2+ keys get wrapped in a [`KeyRotatingProvider`] for
    /// automatic key rotation on exhaustion. Single-key entries are registered
    /// directly as normal providers.
    fn register_key_store_providers(&mut self, auth_store: &clawde_core::AuthStore) {
        for provider_id in auth_store.keys.keys() {
            let pid = clawde_core::ProviderId::new(provider_id);
            if self.get(&pid).is_some() {
                continue;
            }

            let Some(keys) = auth_store.keys_for(provider_id) else {
                continue;
            };

            if keys.len() > 1 {
                // A stored slot can name a provider Clawde no longer supports
                // (`opencode-go`). `provider_from_key` answers `None` for it, and
                // the ring factory below would panic on first dispatch, so skip
                // the entry rather than wrapping it.
                if provider_from_key(provider_id, String::new()).is_none() {
                    continue;
                }
                let keys_vec: Vec<String> = keys.to_vec();
                let pid_owned = provider_id.clone();
                let rotating = KeyRotatingProvider::new_with_persistence(
                    pid_owned.clone(),
                    pid_owned.clone(),
                    keys_vec,
                    move |key| {
                        // Pre-checked above: this provider id builds for any key.
                        provider_from_key(&pid_owned, key.to_string())
                            .expect("KeyRotatingProvider: provider_from_key failed")
                    },
                );
                self.register(Arc::new(rotating));
            } else if let Some(key) = keys.first() {
                if let Some(p) = provider_from_key(provider_id, key.clone()) {
                    self.register(p);
                }
            }
        }
    }

    /// Register [`GoogleProvider`] if `GOOGLE_API_KEY` or
    /// `GOOGLE_GENERATIVE_AI_API_KEY` is set in the environment.
    /// Returns `&mut self` for builder chaining.
    pub fn with_google_if_key_set(&mut self) -> &mut Self {
        let key = std::env::var("GOOGLE_API_KEY")
            .or_else(|_| std::env::var("GOOGLE_GENERATIVE_AI_API_KEY"));
        if let Ok(key) = key {
            let provider = Arc::new(GoogleProvider::new(key));
            self.register(provider);
        }
        self
    }

    /// Register [`OpenAiProvider`] if `OPENAI_API_KEY` is set in the
    /// environment.  Returns `&mut self` for builder chaining.
    pub fn with_openai_if_key_set(&mut self) -> &mut Self {
        if let Ok(key) = std::env::var("OPENAI_API_KEY") {
            let provider = Arc::new(OpenAiProvider::new(key));
            self.register(provider);
        }
        self
    }

    /// Register [`AzureProvider`] if `AZURE_API_KEY` and `AZURE_RESOURCE_NAME`
    /// are set in the environment.  Returns `&mut self` for builder chaining.
    pub fn with_azure_if_configured(&mut self) -> &mut Self {
        if let Some(p) = AzureProvider::from_env() {
            self.register(Arc::new(p));
        }
        self
    }

    /// Register [`BedrockProvider`] if AWS credentials are available in the
    /// environment (`AWS_ACCESS_KEY_ID`+`AWS_SECRET_ACCESS_KEY` or
    /// `AWS_BEARER_TOKEN_BEDROCK`).  Returns `&mut self` for builder chaining.
    pub fn with_bedrock_if_configured(&mut self) -> &mut Self {
        if let Some(p) = BedrockProvider::from_env() {
            self.register(Arc::new(p));
        }
        self
    }

    /// Register [`CopilotProvider`] if `GITHUB_TOKEN` is set in the environment.
    /// Returns `&mut self` for builder chaining.
    pub fn with_copilot_if_configured(&mut self) -> &mut Self {
        if let Some(p) = CopilotProvider::from_env() {
            self.register(Arc::new(p));
        }
        self
    }

    /// Register [`CodexProvider`] if stored Codex OAuth tokens are available in
    /// `~/.clawde/codex_tokens.json`.  Returns `&mut self` for builder chaining.
    pub fn with_codex_if_configured(&mut self) -> &mut Self {
        if let Some(p) = CodexProvider::from_stored() {
            self.register(Arc::new(p));
        }
        self
    }

    /// Build a registry with **all** providers that have credentials configured
    /// in the environment. The active provider is selected later by
    /// `from_config`; a fresh config uses Free Mode (`free/auto`).
    ///
    /// This is the recommended constructor for production use.
    pub fn from_environment(anthropic_config: ClientConfig) -> Self {
        let mut registry = Self::with_anthropic(anthropic_config);
        registry
            .with_openai_if_key_set()
            .with_google_if_key_set()
            .with_azure_if_configured()
            .with_bedrock_if_configured()
            .with_copilot_if_configured()
            .with_codex_if_configured()
            .with_available_providers();
        registry
    }

    /// Build a registry that checks **both** environment variables and the
    /// persistent [`AuthStore`] (`~/.clawde/auth.json`) for credentials.
    ///
    /// This ensures that API keys stored via `/connect` or `clawde auth` are
    /// picked up at startup, not just env vars.  Falls back to
    /// `from_environment` for providers that only support env-var config, and
    /// adds any extra providers that have keys in the auth store.
    ///
    /// [`AuthStore`]: clawde_core::AuthStore
    pub fn from_environment_with_auth_store(anthropic_config: ClientConfig) -> Self {
        // Start with env-based registration.
        let mut registry = Self::from_environment(anthropic_config);

        // Now check the auth store for providers that weren't registered from
        // env vars.
        let auth_store = clawde_core::AuthStore::load();

        for provider_id in auth_store.credentials.keys() {
            let pid = clawde_core::ProviderId::new(provider_id.as_str());
            // Skip if already registered from env vars.
            if registry.get(&pid).is_some() {
                continue;
            }
            // Try to get a usable key from the auth store.
            if let Some(key) = auth_store.api_key_for(provider_id) {
                if key.is_empty() {
                    continue;
                }
                let provider = provider_from_key(provider_id, key);
                if let Some(p) = provider {
                    registry.register(p);
                }
            }
        }

        // Register multi-key providers from the keys store (not in credentials).
        registry.register_key_store_providers(&auth_store);

        registry
    }

    /// Register all providers that have environment variable credentials set.
    ///
    /// Local providers (Ollama, LM Studio, llama.cpp) are always registered
    /// regardless of credentials — `health_check()` will report them as
    /// unavailable if the server is not running.
    ///
    /// Remote API-key providers are only registered when their respective
    /// environment variables are set (non-empty).
    ///
    /// Returns `&mut self` for builder chaining.
    pub fn with_available_providers(&mut self) -> &mut Self {
        use crate::providers::openai_compat_providers as p;

        // Ollama is remote-only and fail-closed. Do not register a dummy
        // localhost provider when no valid remote endpoint is configured.
        if let Some(provider) = crate::providers::ollama_native() {
            self.register(Arc::new(provider));
        }
        self.register(Arc::new(p::lm_studio()));
        self.register(Arc::new(p::llama_cpp()));

        // Remote providers — only register when an API key is present.
        if std::env::var("DEEPSEEK_API_KEY")
            .map(|v| !v.is_empty())
            .unwrap_or(false)
        {
            self.register(Arc::new(p::deepseek()));
        }
        if std::env::var("GROQ_API_KEY")
            .map(|v| !v.is_empty())
            .unwrap_or(false)
        {
            self.register(Arc::new(p::groq()));
        }
        if std::env::var("XAI_API_KEY")
            .map(|v| !v.is_empty())
            .unwrap_or(false)
        {
            self.register(Arc::new(p::xai()));
        }
        if std::env::var("OPENROUTER_API_KEY")
            .map(|v| !v.is_empty())
            .unwrap_or(false)
        {
            self.register(Arc::new(p::openrouter()));
        }
        if std::env::var("TOGETHER_API_KEY")
            .map(|v| !v.is_empty())
            .unwrap_or(false)
        {
            self.register(Arc::new(p::together_ai()));
        }
        if std::env::var("PERPLEXITY_API_KEY")
            .map(|v| !v.is_empty())
            .unwrap_or(false)
        {
            self.register(Arc::new(p::perplexity()));
        }
        if std::env::var("CEREBRAS_API_KEY")
            .map(|v| !v.is_empty())
            .unwrap_or(false)
        {
            self.register(Arc::new(p::cerebras()));
        }
        if std::env::var("DEEPINFRA_API_KEY")
            .map(|v| !v.is_empty())
            .unwrap_or(false)
        {
            self.register(Arc::new(p::deepinfra()));
        }
        if std::env::var("VENICE_API_KEY")
            .map(|v| !v.is_empty())
            .unwrap_or(false)
        {
            self.register(Arc::new(p::venice()));
        }
        if std::env::var("DASHSCOPE_API_KEY")
            .map(|v| !v.is_empty())
            .unwrap_or(false)
        {
            self.register(Arc::new(p::qwen()));
        }
        if std::env::var("MINIMAX_API_KEY")
            .map(|v| !v.is_empty())
            .unwrap_or(false)
        {
            let key = std::env::var("MINIMAX_API_KEY").unwrap_or_default();
            self.register(Arc::new(MinimaxProvider::new(key)));
        }
        if std::env::var("NVIDIA_API_KEY")
            .map(|v| !v.is_empty())
            .unwrap_or(false)
        {
            self.register(Arc::new(p::nvidia()));
        }
        if std::env::var("SILICONFLOW_API_KEY")
            .map(|v| !v.is_empty())
            .unwrap_or(false)
        {
            self.register(Arc::new(p::siliconflow()));
        }
        if std::env::var("MOONSHOT_API_KEY")
            .map(|v| !v.is_empty())
            .unwrap_or(false)
        {
            self.register(Arc::new(p::moonshot()));
        }
        if std::env::var("ZHIPU_API_KEY")
            .map(|v| !v.is_empty())
            .unwrap_or(false)
        {
            self.register(Arc::new(p::zhipu()));
        }
        if std::env::var("ZAI_API_KEY")
            .map(|v| !v.is_empty())
            .unwrap_or(false)
        {
            self.register(Arc::new(p::zai()));
        }
        if std::env::var("NEBIUS_API_KEY")
            .map(|v| !v.is_empty())
            .unwrap_or(false)
        {
            self.register(Arc::new(p::nebius()));
        }
        if std::env::var("NOVITA_API_KEY")
            .map(|v| !v.is_empty())
            .unwrap_or(false)
        {
            self.register(Arc::new(p::novita()));
        }
        if std::env::var("OVHCLOUD_API_KEY")
            .map(|v| !v.is_empty())
            .unwrap_or(false)
        {
            self.register(Arc::new(p::ovhcloud()));
        }
        if std::env::var("SCALEWAY_API_KEY")
            .map(|v| !v.is_empty())
            .unwrap_or(false)
        {
            self.register(Arc::new(p::scaleway()));
        }
        if std::env::var("VULTR_API_KEY")
            .map(|v| !v.is_empty())
            .unwrap_or(false)
        {
            self.register(Arc::new(p::vultr_ai()));
        }
        if std::env::var("BASETEN_API_KEY")
            .map(|v| !v.is_empty())
            .unwrap_or(false)
        {
            self.register(Arc::new(p::baseten()));
        }
        if std::env::var("FRIENDLI_TOKEN")
            .map(|v| !v.is_empty())
            .unwrap_or(false)
        {
            self.register(Arc::new(p::friendli()));
        }
        if std::env::var("UPSTAGE_API_KEY")
            .map(|v| !v.is_empty())
            .unwrap_or(false)
        {
            self.register(Arc::new(p::upstage()));
        }
        if std::env::var("STEPFUN_API_KEY")
            .map(|v| !v.is_empty())
            .unwrap_or(false)
        {
            self.register(Arc::new(p::stepfun()));
        }
        if std::env::var("FIREWORKS_API_KEY")
            .map(|v| !v.is_empty())
            .unwrap_or(false)
        {
            self.register(Arc::new(p::fireworks()));
        }
        // OpenCode Console key (`oc_sk_…`) for the Zen pay-as-you-go gateway.
        // OpenCode Go is not registered: its subscription terms do not permit
        // use through a third-party client.
        if std::env::var("OPENCODE_API_KEY")
            .map(|v| !v.is_empty())
            .unwrap_or(false)
        {
            let mut zen = p::opencode_zen();
            // An organization-scoped Console account is only authorized with
            // the org id; a personal one has no org and needs no header.
            if let Some(org) = clawde_core::AuthStore::opencode_org_id() {
                zen = zen.with_header("x-org-id", org);
            }
            self.register(Arc::new(zen));
        }
        if std::env::var("CLINE_API_KEY")
            .map(|v| !v.is_empty())
            .unwrap_or(false)
        {
            self.register(Arc::new(p::cline()));
        }
        // Cloudflare Workers AI — token env var set (account ID either in
        // CLOUDFLARE_ACCOUNT_ID or as the composite ACCOUNT_ID:API_TOKEN).
        if std::env::var("CLOUDFLARE_API_TOKEN")
            .map(|v| !v.is_empty())
            .unwrap_or(false)
        {
            self.register(Arc::new(p::cloudflare()));
        }
        self
    }
}

impl Default for ProviderRegistry {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Tests — routing-strategy wiring through the provider rebuild path
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use clawde_core::config::{Config, ProviderConfig};

    #[test]
    fn stale_opencode_go_keys_neither_register_nor_panic() {
        // A user who configured OpenCode Go before its removal keeps those
        // slots in auth.json. The multi-key path must skip the provider rather
        // than panic inside the ring factory on the first dispatch.
        let mut store = clawde_core::AuthStore::default();
        store.keys.insert(
            "opencode-go".to_string(),
            vec![
                "oc_sk_aaaaaaaaaaaaaaaa".to_string(),
                "oc_sk_bbbbbbbbbbbbbbbb".to_string(),
            ],
        );
        let mut registry = ProviderRegistry::new();
        registry.register_key_store_providers(&store);

        assert!(registry.get(&ProviderId::new("opencode-go")).is_none());
        assert!(registry.provider_ids().is_empty());
    }

    /// Build a [`Config`] whose free-provider routing options carry the given
    /// strategy JSON, mirroring what `providers.free.options.routing` looks
    /// like after `/routing <strategy>` writes it to settings.json.
    fn config_with_routing_strategy(strategy: &str) -> Config {
        let mut options = std::collections::HashMap::new();
        options.insert(
            "routing".to_string(),
            serde_json::json!({ "strategy": strategy }),
        );
        let mut provider_configs = std::collections::HashMap::new();
        provider_configs.insert(
            "free".to_string(),
            ProviderConfig {
                options,
                ..Default::default()
            },
        );
        Config {
            provider_configs,
            ..Default::default()
        }
    }

    /// Seed a fake key for an upstream that has no live model discovery
    /// (github-copilot → `FreeModelDiscovery::None`) so `build_free_provider`
    /// builds its chain without a live-discovery call. (The unconditional
    /// `fetch_best_free_models_from_modelsdev` OnceLock may still attempt one
    /// HTTP fetch per test process; it degrades to an empty map on failure.)
    fn seed_key(store: &mut clawde_core::AuthStore) {
        store.set_keys(
            "github-copilot",
            vec!["ghu_fake00000000000000000000000000000009".to_string()],
        );
    }

    #[test]
    fn core_free_predicate_matches_catalog_ids() {
        for upstream in FREE_CATALOG {
            assert!(
                clawde_core::AuthStore::is_free_upstream(upstream.id),
                "catalog upstream '{}' must use canonical free-key storage",
                upstream.id
            );
        }
    }

    #[test]
    fn build_free_provider_applies_auto_strategy_from_config() {
        // The CLI rebuilds the registry from the in-memory config that
        // /routing auto returned via ConfigChangeMessage — this asserts that
        // the rebuild actually applies the strategy (spec §8.4), so switching
        // /routing auto takes effect in-session without a restart.
        let (mut store, _home) = crate::test_support::test_auth_store();
        seed_key(&mut store);
        let config = config_with_routing_strategy("auto");

        let provider = build_free_provider(&config)
            .expect("a seeded free-mode key should build the free chain");
        assert_eq!(
            provider.routing_strategy_name(),
            Some("Auto"),
            "rebuilt free provider must use the Auto strategy from the config"
        );
    }

    #[test]
    fn build_free_provider_respects_explicit_sequential_strategy() {
        // An explicit `sequential` in settings.json survives the rebuild —
        // only configs WITHOUT a strategy key get the Auto default.
        let (mut store, _home) = crate::test_support::test_auth_store();
        seed_key(&mut store);
        let config = config_with_routing_strategy("sequential");

        let provider = build_free_provider(&config)
            .expect("a seeded free-mode key should build the free chain");
        assert_eq!(
            provider.routing_strategy_name(),
            Some("Seq"),
            "explicit sequential strategy must survive the rebuild"
        );
    }

    #[test]
    fn build_free_provider_defaults_to_auto_without_strategy_key() {
        // No routing key at all → the Auto default (smart routing, §8.4).
        let (mut store, _home) = crate::test_support::test_auth_store();
        seed_key(&mut store);
        let config = Config::default();

        let provider = build_free_provider(&config)
            .expect("a seeded free-mode key should build the free chain");
        assert_eq!(
            provider.routing_strategy_name(),
            Some("Auto"),
            "missing strategy key must fall back to the Auto default"
        );
    }

    #[tokio::test]
    async fn build_free_provider_honors_env_base_url_override() {
        // CLAWDE_FREE_BASE_URL_GROQ points groq's chat dispatch at a dead
        // port. A fake key against the real endpoint would 401, so a
        // transport error mentioning the mock host proves the override
        // reached the inner provider through build_free_provider — the
        // end-to-end wiring the dev-only env hook exists for.
        use crate::provider_types::ProviderRequest;
        use clawde_core::types::Message;

        let (mut store, _home) = crate::test_support::test_auth_store();
        store.set(
            "groq",
            clawde_core::StoredCredential::ApiKey {
                key: "gsk-fake-key-1234567890".to_string(),
            },
        );
        let _guard = crate::test_support::EnvVarGuard::set(
            "CLAWDE_FREE_BASE_URL_GROQ",
            "http://127.0.0.1:1",
        );

        // Disable every upstream except groq so a developer machine with
        // real *_API_KEY env vars can't build other upstreams into the chain
        // (which would dispatch a real network call instead of the dead port).
        let mut options = std::collections::HashMap::new();
        options.insert(
            "routing".to_string(),
            serde_json::json!({
                "disabled_upstreams": [
                    "huggingface", "nvidia", "cerebras", "google", "cloudflare",
                    "cline", "cohere", "opencode-zen",
                    "zai", "openrouter", "github-copilot"
                ]
            }),
        );
        let mut provider_configs = std::collections::HashMap::new();
        provider_configs.insert(
            "free".to_string(),
            ProviderConfig {
                options,
                ..Default::default()
            },
        );
        // Ollama is never appended to the free chain (explicit-selection
        // only). This option is set purely for clarity in the test fixture.
        let mut ollama_options = std::collections::HashMap::new();
        ollama_options.insert("mode".to_string(), serde_json::json!("isolated"));
        provider_configs.insert(
            "ollama".to_string(),
            ProviderConfig {
                options: ollama_options,
                ..Default::default()
            },
        );
        let config = Config {
            provider_configs,
            ..Default::default()
        };

        let provider = build_free_provider(&config)
            .expect("a seeded free-mode key should build the free chain");

        let req = ProviderRequest {
            model: "free/auto".to_string(),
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
        };
        let err = provider.create_message(req).await.unwrap_err();
        let msg = format!("{:?}", err);
        assert!(
            msg.contains("127.0.0.1:1"),
            "request must go to the overridden base URL, error was: {}",
            msg
        );
    }

    #[tokio::test]
    async fn build_free_provider_honors_env_base_url_override_for_google() {
        // Google speaks a native wire format, so the override only reaches it
        // through `google_provider`. That hook is what lets a local mock stand
        // in for the one vision-capable free upstream (the image-mode probe),
        // and a chain that silently kept the real endpoint would be a probe
        // that never touches its mock — or a request that ships a user's
        // screenshot to Google without a key.
        use crate::provider_types::ProviderRequest;
        use clawde_core::types::Message;

        let (mut store, _home) = crate::test_support::test_auth_store();
        store.set(
            "google",
            clawde_core::StoredCredential::ApiKey {
                key: "AIza-fake-key-1234567890".to_string(),
            },
        );
        let _guard = crate::test_support::EnvVarGuard::set(
            "CLAWDE_FREE_BASE_URL_GOOGLE",
            "http://127.0.0.1:1",
        );

        let provider = build_free_provider(&config_with_only_upstream("google"))
            .expect("a seeded google key should build the free chain");

        let req = ProviderRequest {
            model: "free/auto".to_string(),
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
        };
        let err = provider.create_message(req).await.unwrap_err();
        let msg = format!("{:?}", err);
        assert!(
            msg.contains("127.0.0.1:1"),
            "google's dispatch must use the overridden base URL, error was: {}",
            msg
        );
    }

    /// A [`Config`] that disables every catalog upstream except `enabled`, so a
    /// developer machine's real `*_API_KEY` env vars cannot build extra chain
    /// entries (and fire real network calls) while a test runs.
    fn config_with_only_upstream(enabled: &str) -> Config {
        let disabled: Vec<&str> = FREE_CATALOG
            .iter()
            .map(|upstream| upstream.id)
            .filter(|id| *id != enabled)
            .collect();
        let mut options = std::collections::HashMap::new();
        options.insert(
            "routing".to_string(),
            serde_json::json!({ "disabled_upstreams": disabled }),
        );
        let mut provider_configs = std::collections::HashMap::new();
        provider_configs.insert(
            "free".to_string(),
            ProviderConfig {
                options,
                ..Default::default()
            },
        );
        Config {
            provider_configs,
            ..Default::default()
        }
    }

    /// Two GitHub Copilot keys must rotate like any other upstream.
    ///
    /// Copilot leads `FREE_CATALOG` and has no `provider_for_id` entry — only
    /// the single-key path special-cased it. A ring over two Copilot keys was
    /// therefore built successfully and then panicked inside its own factory on
    /// the first dispatch, which is worse than failing loudly at build time.
    #[test]
    fn two_github_copilot_keys_build_a_rotating_chain() {
        let (mut store, _home) = crate::test_support::test_auth_store();
        store.set_keys(
            "github-copilot",
            vec![
                "ghu_fake00000000000000000000000000000001".to_string(),
                "ghu_fake00000000000000000000000000000002".to_string(),
            ],
        );

        let provider = build_free_provider(&config_with_only_upstream("github-copilot"))
            .expect("two copilot keys must build a free chain");
        assert!(
            provider.key_ring_status().is_some(),
            "two keys must be wrapped in a KeyRotatingProvider"
        );
        assert!(
            multi_key_factory_available("github-copilot"),
            "the ring's factory must resolve on every dispatch, not just build"
        );
    }

    /// Every catalog upstream must have a per-key factory, because a ring
    /// resolves one lazily — per request — and a missing arm only surfaces the
    /// first time that upstream is actually routed to. Asserted over the whole
    /// catalog so adding an upstream without its factory fails here instead of
    /// panicking on a user's machine.
    #[test]
    fn every_catalog_upstream_has_a_multi_key_factory() {
        for upstream in FREE_CATALOG {
            assert!(
                multi_key_factory_available(upstream.id),
                "catalog upstream '{}' has no multi-key factory",
                upstream.id
            );
            assert!(
                build_multi_key_provider(upstream.id, "probe-key-123456".to_string()).is_some(),
                "catalog upstream '{}' must construct a provider",
                upstream.id
            );
        }
    }
}
