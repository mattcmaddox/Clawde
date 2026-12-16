//! Model picker overlay (/model command).
//! Mirrors src/components/ModelPicker.tsx — including effort levels and
//! fast-mode notice.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::overlays::{centered_rect, modal_search_line_with_insert, CLAWDE_PANEL_BG};
use crate::vim_search::VimSearch;

// ---------------------------------------------------------------------------
// Effort level
// ---------------------------------------------------------------------------

/// The effort level shown by the /model and /effort pickers.
///
/// This is a re-export of the single canonical [`clawde_core::effort::EffortLevel`]
/// (`Low, Medium, High, XHigh, Max, Ultracode`). The former TUI-local enum's
/// `Normal` variant is now [`EffortLevel::Medium`]; `symbol()`, `label()`,
/// `next()`, and `prev()` all live on the core enum. Effort controls the
/// extended-thinking budget / reasoning-effort sent to the API; only models that
/// support reasoning honour it.
pub use clawde_core::effort::EffortLevel;

// ---------------------------------------------------------------------------
// Model capability helpers — driven by the opencode variants() ladder
// ---------------------------------------------------------------------------
//
// Both the /effort command and this /model picker now derive their effort
// tiers from the single source of truth, `clawde_api::variant_ladder`
// (a faithful port of opencode's `ProviderTransform.variants()`), instead of
// the old name-string heuristics that disagreed between the two surfaces.

/// A process-wide bundled `ModelRegistry`, built once, used only to resolve the
/// npm / release_date / reasoning fields that `variant_ladder` keys off.
///
/// The picker owns just a model id string (it does not carry the live registry
/// the app holds), so the ladder is resolved against the compile-time bundled
/// snapshot here. The `/effort` command path (`app.rs`) passes the *live*
/// registry and is therefore exact; both funnel through the same port, so they
/// agree tier-for-tier for every catalog model.
fn picker_registry() -> &'static clawde_api::ModelRegistry {
    static REG: std::sync::OnceLock<clawde_api::ModelRegistry> = std::sync::OnceLock::new();
    REG.get_or_init(clawde_api::ModelRegistry::new)
}

/// The reasoning-effort ladder (ascending, no ultracode) a model exposes, per
/// opencode's `variants()`. Empty for non-reasoning models.
///
/// The provider is inferred from the id: a `provider/model` prefix is trusted as
/// the provider; a bare id is mapped to its canonical provider via the registry
/// family heuristic. (Gateway upstream prefixes like `openai/…` are the one
/// approximation — the picker's catalog providers use bare ids and resolve
/// exactly.)
fn picker_variant_ladder(id: &str) -> Vec<EffortLevel> {
    let reg = picker_registry();
    let provider = match id.split_once('/') {
        Some((p, _)) => p.to_string(),
        None => reg
            .find_provider_for_model(id)
            .map(|p| p.to_string())
            .unwrap_or_default(),
    };
    clawde_api::variant_ladder(&provider, id, Some(reg))
}

/// Returns `true` when the model exposes more than one reasoning-effort tier —
/// i.e. the picker's ←/→ selector has something to cycle through. A model with
/// zero tiers (non-reasoning) or a single fixed tier (e.g. `gpt-5-pro` → only
/// `high`) does not surface the selector.
pub fn model_supports_effort(id: &str) -> bool {
    picker_variant_ladder(id).len() > 1
}

/// The index of the ladder rung nearest to `current`: the highest rung `<=`
/// current, or the lowest rung when `current` sits below the whole ladder.
/// `ladder` is assumed ascending (as `variant_ladder` returns it).
fn nearest_ladder_index(ladder: &[EffortLevel], current: EffortLevel) -> usize {
    let mut best = 0usize;
    for (i, level) in ladder.iter().enumerate() {
        if *level <= current {
            best = i;
        }
    }
    best
}

/// Clamp `effort` onto `ladder`: itself if present, else the nearest rung.
fn clamp_to_ladder(ladder: &[EffortLevel], effort: EffortLevel) -> EffortLevel {
    if ladder.contains(&effort) {
        effort
    } else {
        ladder[nearest_ladder_index(ladder, effort)]
    }
}

/// Step one rung along `ladder` from `current` (`dir` = +1 / -1), wrapping.
fn cycle_ladder(ladder: &[EffortLevel], current: EffortLevel, dir: isize) -> EffortLevel {
    if ladder.is_empty() {
        return current;
    }
    let idx = ladder
        .iter()
        .position(|l| *l == current)
        .unwrap_or_else(|| nearest_ladder_index(ladder, current)) as isize;
    let n = ladder.len() as isize;
    ladder[(((idx + dir) % n + n) % n) as usize]
}

// ---------------------------------------------------------------------------
// Formatting helpers
// ---------------------------------------------------------------------------

/// Format context window tokens for display in the model picker.
pub fn format_context_window(context_window: u32) -> String {
    if context_window >= 1_000_000 {
        if context_window.is_multiple_of(1_000_000) {
            format!("{}M context", context_window / 1_000_000)
        } else {
            format!("{:.1}M context", context_window as f64 / 1_000_000.0)
        }
    } else {
        format!("{}K context", context_window / 1000)
    }
}

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

/// A single model entry shown in the picker.
#[derive(Debug, Clone)]
pub struct ModelEntry {
    pub id: String,
    pub display_name: String,
    pub description: String,
    /// Whether this is the currently active model.
    pub is_current: bool,
    /// Whether this model supports reasoning/effort levels.
    /// Populated from the registry's capability info.
    pub reasoning: bool,
    /// Capability tags displayed as badges: "vision", "tools", "reasoning".
    pub capabilities: Vec<String>,
    /// Short specialty tag for this model ("best overall", "coding", …).
    /// Rendered as a coloured badge in the picker; `None` for non-free
    /// provider lists.
    pub specialty: Option<&'static str>,
    /// Standardised free-tier usage hint ("1K req/day", "10K/day", …).
    /// Replaces the repetitive "$0.00 per M" in the free-model picker.
    pub usage: String,
}

// ---------------------------------------------------------------------------
// Provider-aware model lists
// ---------------------------------------------------------------------------

/// Helper to build a `ModelEntry` with `is_current = false`.
fn model_entry(id: &str, name: &str, desc: &str) -> ModelEntry {
    ModelEntry {
        id: id.to_string(),
        display_name: name.to_string(),
        description: desc.to_string(),
        is_current: false,
        reasoning: false,
        capabilities: Vec::new(),
        specialty: None,
        usage: String::new(),
    }
}

/// Get models for a provider from the model registry (models.dev data).
///
/// Builds picker entries from the bundled / network-refreshed registry.
/// The registry is always populated (the embedded models.dev snapshot
/// contains ~118 providers / ~4500 models), so the only time the result
/// is empty is when the caller passed a truly unknown provider id — in
/// which case we synthesize a single `"default"` placeholder so the
/// picker isn't blank.
pub fn models_for_provider_from_registry(
    provider_id: &str,
    registry: &clawde_api::ModelRegistry,
) -> Vec<ModelEntry> {
    // "free" is the composite Zen → OpenRouter provider; the upstream
    // models.dev catalog has nothing under this id, so serve a curated list
    // directly.  `free/auto` is the default routing entry; the rest pin a
    // specific upstream model for users who care.
    if provider_id == "free" {
        return free_provider_models();
    }
    // Codex (ChatGPT-authenticated OpenAI) is not in the models.dev catalog —
    // serve the curated CODEX_MODELS list so the picker isn't empty.  Accept
    // both the canonical id ("codex") and the connect-dialog alias
    // ("openai-codex"); without the alias a fresh Codex login lands on the
    // empty-registry fallback and the picker shows no models.
    if is_codex_provider(provider_id) {
        return codex_provider_models(registry);
    }
    // Cline is a proxy not in the models.dev catalog — serve the curated list
    // so the picker isn't empty when the user does `/connect cline`.
    if provider_id == "cline" {
        return cline_provider_models();
    }

    let mut entries = registry.list_visible_by_provider(provider_id);

    // Fall back to all entries (including alpha/deprecated) if the visible
    // filter wiped the list — better to show something than nothing.
    if entries.is_empty() {
        entries = registry.list_by_provider(provider_id);
    }

    if entries.is_empty() {
        // Truly unknown provider — keep the picker non-empty so /model still
        // works against e.g. self-hosted endpoints.
        return vec![model_entry(
            "default",
            "Default model",
            "no catalog entry for this provider",
        )];
    }

    // Sort: most recently released first, then alphabetical by id.
    entries.sort_by(|a, b| {
        let rd_a = a.release_date.as_deref().unwrap_or("");
        let rd_b = b.release_date.as_deref().unwrap_or("");
        rd_b.cmp(rd_a).then_with(|| (*a.info.id).cmp(&*b.info.id))
    });

    entries
        .iter()
        .map(|e| {
            let cost_str = match (e.cost_input, e.cost_output) {
                (Some(ci), Some(co)) => format!(
                    "{} | ${:.2}/${:.2} per M",
                    format_context_window(e.info.context_window),
                    ci,
                    co
                ),
                _ => format_context_window(e.info.context_window),
            };
            ModelEntry {
                id: e.info.id.to_string(),
                display_name: e.info.name.clone(),
                description: cost_str,
                is_current: false,
                reasoning: e.reasoning,
                capabilities: build_capability_tags(e),
                specialty: None,
                usage: String::new(),
            }
        })
        .collect()
}

/// Return the provider-prefixed default model name for a given provider,
/// consulting the registry first and falling back to a `provider/default`
/// placeholder for unknown providers.
///
/// **Anthropic exception** — anthropic models are emitted bare (no
/// `anthropic/` prefix) for backward-compatibility with config files that
/// pre-date the multi-provider era.
///
/// **Free exception** — the composite Zen → OpenRouter provider ships with
/// a synthetic `free/auto` default that the wrapper translates per upstream.
pub fn default_model_for_provider(
    provider_id: &str,
    registry: &clawde_api::ModelRegistry,
) -> String {
    if provider_id == "free" {
        return "free/auto".to_string();
    }
    // Codex endpoints are not catalogued by models.dev, so the registry can
    // never supply a default for them — pin the curated flagship Codex model,
    // preserving whichever id alias ("codex" / "openai-codex") the caller used.
    if is_codex_provider(provider_id) {
        return format!(
            "{}/{}",
            provider_id,
            clawde_core::codex_oauth::DEFAULT_CODEX_MODEL
        );
    }
    // Cline requires models in provider/model format (e.g. deepseek/deepseek-v4-flash).
    // The catalog default is authoritative since Cline isn't in models.dev.
    if provider_id == "cline" {
        return format!(
            "cline/{}",
            clawde_api::FREE_CATALOG
                .iter()
                .find(|u| u.id == "cline")
                .map(|u| u.default_model)
                .unwrap_or("deepseek/deepseek-v4-flash")
        );
    }
    if let Some(best) = registry.best_model_for_provider(provider_id) {
        if provider_id == "anthropic" {
            best
        } else {
            format!("{}/{}", provider_id, best)
        }
    } else {
        format!("{}/default", provider_id)
    }
}

/// Whether the picker list for `provider_id` is a pure read-only projection of
/// the models.dev catalog — i.e. the provider has **no** live model-discovery
/// endpoint and its `discover_models()` is the empty trait default.
///
/// For these providers the displayed list must come from
/// [`models_for_provider_from_registry`] and nothing else; the event loop skips
/// the background discovery fetch entirely so a provider return value can never
/// replace the catalog projection. This is what makes a fresh `claude-opus-*`
/// point-release surface the instant the snapshot ships it.
///
/// OpenAI/Google never had a live endpoint. Azure, Amazon Bedrock,
/// Cohere and MiniMax used to ship a tiny hardcoded `discover_models()` list
/// that clobbered the far richer catalog (108/85/12/6 rows); that override was
/// removed, so they are projected from the models.dev catalog here too rather
/// than fetched.
///
/// **Anthropic is intentionally NOT here**: it implements live discovery via
/// `GET /v1/models`, which returns exactly the models the active credential can
/// use (for a Claude Pro/Max OAuth token, the curated subscription set — no
/// legacy claude-3.x). The event loop opens on the catalog projection, then
/// intersects it with the discovered set (see the anthropic branch in the
/// discovery spawn), falling back to the full projection if discovery fails.
///
/// Live-endpoint providers (Ollama/LM Studio/llama.cpp, Copilot, the
/// openai-compatible gateways, …) and curated-list providers (Codex, free) are
/// intentionally excluded: they keep populating the picker from their
/// `discover_models()` result, which the event loop merges additively onto the
/// catalog projection.
pub fn provider_uses_catalog_projection(provider_id: &str) -> bool {
    matches!(
        provider_id,
        "openai" | "google" | "azure" | "amazon-bedrock" | "minimax" | "cline"
    )
}

/// Whether `provider_id` refers to the OpenAI Codex provider under either of
/// its two id spellings: the canonical `"codex"` (used by `CodexProvider`,
/// the model registry, and the runtime dispatch) or the `"openai-codex"`
/// alias emitted by the /connect dialog's Codex entry. Both must resolve to
/// the curated Codex catalog since models.dev does not list these endpoints.
fn is_codex_provider(provider_id: &str) -> bool {
    matches!(provider_id, "codex" | "openai-codex")
}

/// Codex (ChatGPT-authenticated OpenAI) model list.
///
/// Mirrors opencode's `provider.models()` hook exactly: instead of hardcoding a
/// list, it takes the models.dev `openai` catalog and keeps only the ids that
/// [`codex_model_allowed`] admits (gpt-5.5 / gpt-5.4 / gpt-5.4-mini /
/// gpt-5.3-codex-spark today, plus any future gpt-5.5+). Costs are zeroed
/// (subscription billing) and the gpt-5.5 context window is pinned to the Codex
/// 400K limit. Falls back to the curated [`CODEX_MODELS`] constant only if the
/// catalog yields nothing (e.g. an empty/old snapshot).
///
/// [`codex_model_allowed`]: clawde_core::codex_oauth::codex_model_allowed
fn codex_provider_models(registry: &clawde_api::ModelRegistry) -> Vec<ModelEntry> {
    use clawde_core::codex_oauth::{codex_limit_override, codex_model_allowed};

    let mut entries: Vec<&clawde_api::ModelEntry> = registry
        .list_by_provider("openai")
        .into_iter()
        .filter(|e| codex_model_allowed(&e.info.id))
        .collect();

    if entries.is_empty() {
        return codex_fallback_models();
    }

    // Newest release first, then by id for stability — matches the picker's
    // ordering for other providers.
    entries.sort_by(|a, b| {
        let rd_a = a.release_date.as_deref().unwrap_or("");
        let rd_b = b.release_date.as_deref().unwrap_or("");
        rd_b.cmp(rd_a).then_with(|| (*a.info.id).cmp(&*b.info.id))
    });

    entries
        .iter()
        .map(|e| {
            let id: &str = &e.info.id;
            let ctx = codex_limit_override(id)
                .map(|(context, _, _)| context)
                .unwrap_or(e.info.context_window);
            ModelEntry {
                id: id.to_string(),
                display_name: e.info.name.clone(),
                // Costs are zeroed under the ChatGPT subscription, so advertise
                // "free" rather than the catalog's pay-as-you-go pricing.
                description: format!(
                    "{} | ChatGPT-authenticated · free",
                    format_context_window(ctx)
                ),
                is_current: false,
                reasoning: e.reasoning,
                capabilities: build_capability_tags(e),
                specialty: None,
                usage: String::new(),
            }
        })
        .collect()
}

/// Static fallback used when the models.dev `openai` catalog is unavailable.
fn codex_fallback_models() -> Vec<ModelEntry> {
    use clawde_core::codex_oauth::codex_limit_override;
    clawde_core::codex_oauth::CODEX_MODELS
        .iter()
        .map(|(id, name)| {
            let ctx = codex_limit_override(id)
                .map(|(context, _, _)| context)
                .unwrap_or(400_000);
            ModelEntry {
                id: id.to_string(),
                display_name: name.to_string(),
                description: format!(
                    "{} | ChatGPT-authenticated · free",
                    format_context_window(ctx)
                ),
                is_current: false,
                reasoning: false,
                capabilities: Vec::new(),
                specialty: None,
                usage: String::new(),
            }
        })
        .collect()
}

/// Successful Cline model discovery cached by credential fingerprint.
type ClineLiveModelsCache = std::sync::OnceLock<std::sync::Mutex<Option<(u64, Vec<String>)>>>;
static CLINE_LIVE_MODELS: ClineLiveModelsCache = std::sync::OnceLock::new();

/// Clear the Cline model-list cache after authentication or credential changes.
pub(crate) fn refresh_cline_model_cache() {
    if let Ok(mut guard) = CLINE_LIVE_MODELS
        .get_or_init(|| std::sync::Mutex::new(None))
        .lock()
    {
        *guard = None;
    }
}

/// Cline model list — live discovery from Cline's recommended-models API.
///
/// Cline (cline.bot) is a proxy requiring models in `provider/model` format
/// (e.g. `deepseek/deepseek-v4-flash`). Since Cline is not in the models.dev
/// catalog, this function fetches the current free model list from Cline's
/// API and enriches each entry with capability tags and context-window info
/// from the bundled registry.
///
/// Falls back to the catalog default (`deepseek/deepseek-v4-flash`) when the
/// API is unreachable or no Cline key is configured.
fn cline_provider_models() -> Vec<ModelEntry> {
    let reg = picker_registry();
    let auth_store = clawde_core::AuthStore::load();
    let key = auth_store.api_key_for("cline").filter(|k| k.len() >= 8);

    // Cache successful discovery per credential fingerprint. Do not cache a
    // missing-key or failed request: the picker may be opened before auth and
    // must be able to discover models after `/connect cline` stores a key.
    let cache = CLINE_LIVE_MODELS.get_or_init(|| std::sync::Mutex::new(None));
    let discovered = key.and_then(|key| {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        key.hash(&mut hasher);
        let fingerprint = hasher.finish();

        if let Ok(guard) = cache.lock() {
            if let Some((cached_fingerprint, models)) = guard.as_ref() {
                if *cached_fingerprint == fingerprint {
                    return Some(models.clone());
                }
            }
        }

        let models = clawde_api::providers::fetch_cline_free_models(&key)?;
        if let Ok(mut guard) = cache.lock() {
            *guard = Some((fingerprint, models.clone()));
        }
        Some(models)
    });

    match discovered {
        Some(model_ids) if !model_ids.is_empty() => {
            // Build an entry per model from the live list, enriched with
            // registry metadata.
            model_ids
                .iter()
                .map(|id| cline_model_entry(reg, id))
                .collect()
        }
        _ => {
            // Fallback: the single catalog default.
            vec![cline_model_entry(reg, "deepseek/deepseek-v4-flash")]
        }
    }
}

/// Build a single [`ModelEntry`] for a Cline model by looking up its id in
/// the registry for capability tags, context window, and reasoning support.
/// Falls back to a `"tools"` capability tag when the registry has no entry,
/// and derives a human-readable display name from the model id slug.
fn cline_model_entry(reg: &clawde_api::ModelRegistry, model_id: &str) -> ModelEntry {
    let (provider, bare_model) = model_id.split_once('/').unwrap_or(("unknown", model_id));

    let (display_name, description, reasoning, capabilities) = match reg.get(provider, bare_model) {
        Some(entry) => {
            let name = entry.info.name.clone();
            let ctx = format_context_window(entry.info.context_window);
            let desc = format!("{} · free", ctx);
            let caps = build_capability_tags(entry);
            (name, desc, entry.reasoning, caps)
        }
        None => {
            // Registry miss — derive a display name from the model id.
            let name = bare_model
                .split('-')
                .map(|w| {
                    let mut chars = w.chars();
                    match chars.next() {
                        Some(c) => c.to_uppercase().chain(chars).collect::<String>(),
                        None => String::new(),
                    }
                })
                .collect::<Vec<_>>()
                .join(" ");
            (name, "free".to_string(), false, vec!["tools".to_string()])
        }
    };

    ModelEntry {
        id: model_id.to_string(),
        display_name,
        description,
        is_current: false,
        reasoning,
        capabilities,
        specialty: None,
        usage: "free".to_string(),
    }
}

/// Whether `id` is one of the named free routing presets
/// (`free/fast`, `free/quality`, `free/spread`).
pub fn is_free_preset_id(id: &str) -> bool {
    matches!(id, "free/fast" | "free/quality" | "free/spread")
}

/// Curated free-mode model list used by `models_for_provider_from_registry`.
/// Always shows `free/auto` first, then the named routing presets, then one
/// entry per **model family** (model-first selection —
/// `free/family/<slug>` round-robins across every provider hosting that
/// family), and finally one pin entry per catalog upstream for users who want
/// to target a specific provider.
pub fn free_provider_models() -> Vec<ModelEntry> {
    let reg = picker_registry();

    let mut entries = vec![ModelEntry {
        id: "free/auto".to_string(),
        display_name: "Auto".to_string(),
        description: "stacks every free-tier key you've added · free".to_string(),
        is_current: false,
        reasoning: false,
        capabilities: Vec::new(),
        specialty: None,
        usage: String::new(),
    }];

    for (id, name, description) in [
        (
            "free/fast",
            "Fast",
            "orders by observed time-to-first-token · free",
        ),
        (
            "free/quality",
            "Quality",
            "keeps catalog priority order · free",
        ),
        (
            "free/spread",
            "Spread",
            "fewest recorded dispatches first · free",
        ),
    ] {
        entries.push(ModelEntry {
            id: id.to_string(),
            display_name: name.to_string(),
            description: description.to_string(),
            is_current: false,
            reasoning: false,
            capabilities: Vec::new(),
            specialty: None,
            usage: String::new(),
        });
    }

    // --- Model-first section: group catalog entries by model family ---
    // Preserve catalog order; the first upstream in each family supplies the
    // display name, capabilities, and reasoning metadata.
    let mut families: Vec<(&'static str, Vec<&'static clawde_api::FreeUpstream>)> = Vec::new();
    for upstream in clawde_api::FREE_CATALOG {
        match families
            .iter_mut()
            .find(|(family, _)| *family == upstream.model_family)
        {
            Some((_, list)) => list.push(upstream),
            None => families.push((upstream.model_family, vec![upstream])),
        }
    }

    for (family, upstreams) in &families {
        let first = upstreams[0];
        let (capabilities, reasoning) = match reg.get(first.id, first.default_model) {
            Some(entry) => (build_capability_tags(entry), entry.reasoning),
            None if first.tool_calling => (vec!["tools".to_string()], false),
            None => (Vec::new(), false),
        };
        // "3 providers" style description listing every hosting upstream.
        let hosts = upstreams
            .iter()
            .map(|u| u.title)
            .collect::<Vec<_>>()
            .join(", ");
        let host_count = upstreams.len();
        let mut policies: Vec<&str> = Vec::new();
        for upstream in upstreams {
            let policy = upstream.training_policy.as_str();
            if !policies.contains(&policy) {
                policies.push(policy);
            }
        }
        entries.push(ModelEntry {
            id: format!("free/family/{}", family),
            // The short family slug (e.g. "gpt-4o", "llama-3.3-70b") as the
            // display name — it matches the id suffix and is far more compact
            // than the first upstream's full model id (e.g.
            // "gpt-4o-2024-11-20"). The description line carries the host list.
            display_name: family.to_string(),
            description: format!(
                "{} · {} {}· {} · privacy: {}",
                first.specialty,
                hosts,
                if host_count > 1 {
                    "· round-robin ".to_string()
                } else {
                    String::new()
                },
                first.usage,
                policies.join("/"),
            ),
            is_current: false,
            reasoning,
            capabilities,
            specialty: Some(first.specialty),
            usage: first.usage.to_string(),
        });
    }

    // --- Provider-first section: one pin entry per catalog upstream ---
    for upstream in clawde_api::FREE_CATALOG {
        // Look up the upstream's default model in the registry to
        // get its real capability metadata (vision, tools, reasoning, etc.).
        // This is what makes `/model --capability image` work with `free`
        // provider — upstreams like Google (gemini-2.5-flash) and
        // GitHub Models (gpt-4o-mini) have real registry entries.
        let (capabilities, reasoning) = match reg.get(upstream.id, upstream.default_model) {
            Some(entry) => (build_capability_tags(entry), entry.reasoning),
            // Fallback: at minimum include tool_calling from the catalog.
            None if upstream.tool_calling => (vec!["tools".to_string()], false),
            None => (Vec::new(), false),
        };

        entries.push(ModelEntry {
            id: format!("{}/{}", upstream.id, upstream.default_model),
            display_name: format!("{} \u{2014} {}", upstream.title, upstream.default_model),
            description: format!(
                "{} · {} · {} · privacy: {}",
                upstream.specialty,
                upstream.note,
                upstream.usage,
                upstream.training_policy.as_str()
            ),
            is_current: false,
            reasoning,
            capabilities,
            specialty: Some(upstream.specialty),
            usage: upstream.usage.to_string(),
        });
    }

    entries
}

/// Map a ModelCapability enum variant to its tag string, used for filtering
/// picker entries by capability (e.g. `/model --capability image`).
pub fn capability_tag_str(cap: clawde_api::ModelCapability) -> &'static str {
    match cap {
        clawde_api::ModelCapability::Vision => "vision",
        clawde_api::ModelCapability::Audio => "audio",
        clawde_api::ModelCapability::Pdf => "pdf",
        clawde_api::ModelCapability::Video => "video",
        clawde_api::ModelCapability::ToolCalling => "tools",
        clawde_api::ModelCapability::Reasoning => "reasoning",
        clawde_api::ModelCapability::StructuredOutput => "json",
    }
}

/// Build capability tag strings from a registry ModelEntry.
/// Maps capability flags into short tags: "vision", "tools", "reasoning", etc.
pub fn build_capability_tags(entry: &clawde_api::ModelEntry) -> Vec<String> {
    let mut tags = Vec::new();
    if entry.vision() {
        tags.push("vision".to_string());
    }
    if entry.tool_calling {
        tags.push("tools".to_string());
    }
    if entry.reasoning {
        tags.push("reasoning".to_string());
    }
    if entry.structured_output {
        tags.push("json".to_string());
    }
    if entry.audio_input() {
        tags.push("audio".to_string());
    }
    if entry.pdf_input() {
        tags.push("pdf".to_string());
    }
    if entry.video_input() {
        tags.push("video".to_string());
    }
    tags
}

/// Map a specialty tag string to its display colour.
///
/// Used in the render loop to colour the first segment of the description
/// line — the tag that tells the user what this model is best at.
fn specialty_color(specialty: &str) -> Color {
    let lower = specialty.to_lowercase();
    // Exact matches first, then substring matches.
    if lower.contains("best") || lower.contains("overall") {
        Color::Rgb(255, 215, 0) // gold — premium
    } else if lower.contains("fast") {
        Color::Rgb(100, 255, 130) // green — speed
    } else if lower.contains("coding") {
        Color::Rgb(100, 170, 255) // blue — code
    } else if lower.contains("reasoning") {
        Color::Rgb(200, 160, 255) // lavender — think
    } else if lower.contains("multimodal") {
        Color::Rgb(100, 220, 255) // cyan — many formats
    } else if lower.contains("creative") {
        Color::Rgb(255, 160, 200) // pink — creative
    } else if lower.contains("large context") {
        Color::Rgb(255, 180, 100) // orange — big window
    } else if lower.contains("strong") || lower.contains("generalist") {
        Color::Rgb(180, 220, 255) // light blue — all-rounder
    } else if lower.contains("local") {
        Color::Rgb(255, 240, 100) // yellow — local
    } else if lower.contains("general") {
        Color::Rgb(200, 200, 200) // silver — general purpose
    } else if lower.contains("variety") {
        Color::Rgb(210, 210, 220) // light gray — mix
    } else {
        Color::Rgb(200, 200, 200) // silver — default
    }
}

/// Task-based sort modes for the free-model picker.
///
/// Selecting a task reorders the "Model families" rows so the models best
/// suited to that task float to the top. `All` preserves catalog order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FreeTask {
    /// Catalog order (no reordering).
    #[default]
    All,
    /// Code-writing / code-review heavy work.
    Coding,
    /// Math, logic, planning, agentic reasoning.
    Reasoning,
    /// Writing, brainstorming, playful / divergent generation.
    Creative,
    /// Quick, low-latency chit-chat and light edits.
    Fast,
    /// Image / audio / video / document understanding.
    Multimodal,
    /// Long documents, big codebases, huge contexts.
    Context,
}

impl FreeTask {
    /// All task modes in cycle order (Tab/Shift+Tab walks this array).
    pub const ALL: [FreeTask; 7] = [
        FreeTask::All,
        FreeTask::Coding,
        FreeTask::Reasoning,
        FreeTask::Creative,
        FreeTask::Fast,
        FreeTask::Multimodal,
        FreeTask::Context,
    ];

    /// Short label shown in the picker header / footer.
    pub fn label(self) -> &'static str {
        match self {
            FreeTask::All => "all",
            FreeTask::Coding => "coding",
            FreeTask::Reasoning => "reasoning",
            FreeTask::Creative => "creative",
            FreeTask::Fast => "fast",
            FreeTask::Multimodal => "multimodal",
            FreeTask::Context => "long context",
        }
    }

    /// Parse a user-typed task argument. Accepts the canonical label, the
    /// picker's short legend forms (`code`, `reason`, `multi`, `ctx`), and the
    /// CLI spelling `long-context` (which the command layer has historically
    /// advertised). Returns `None` for anything unrecognized so callers can
    /// report a useful error instead of silently falling back to `All`.
    pub fn from_arg(value: &str) -> Option<FreeTask> {
        if let Some(task) = Self::ALL.iter().copied().find(|t| t.label() == value) {
            return Some(task);
        }
        match value {
            "code" => Some(FreeTask::Coding),
            "reason" => Some(FreeTask::Reasoning),
            "multi" => Some(FreeTask::Multimodal),
            "ctx" | "long-context" | "context" | "long_context" => Some(FreeTask::Context),
            _ => None,
        }
    }

    /// Parse a persisted label back into a task; unknown / empty strings
    /// fall back to [`FreeTask::All`]. Alias-tolerant so a sort persisted by
    /// the command layer under an older spelling still restores the intended
    /// lane. Used when restoring the last-used sort from settings at startup.
    pub fn from_label(label: &str) -> FreeTask {
        Self::from_arg(label).unwrap_or(FreeTask::All)
    }

    /// Accent colour for this task (matches the picker header badge).
    pub fn color(self) -> Color {
        match self {
            FreeTask::All => Color::Rgb(200, 200, 210),
            FreeTask::Coding => Color::Rgb(100, 170, 255), // blue — code
            FreeTask::Reasoning => Color::Rgb(200, 160, 255), // lavender — think
            FreeTask::Creative => Color::Rgb(255, 160, 200), // pink — creative
            FreeTask::Fast => Color::Rgb(100, 255, 130),   // green — speed
            FreeTask::Multimodal => Color::Rgb(100, 220, 255), // cyan — many formats
            FreeTask::Context => Color::Rgb(255, 180, 100), // orange — big window
        }
    }

    /// Next task in cycle order.
    pub fn next(self) -> Self {
        let idx = Self::ALL.iter().position(|t| *t == self).unwrap_or(0);
        Self::ALL[(idx + 1) % Self::ALL.len()]
    }

    /// Previous task in cycle order.
    pub fn prev(self) -> Self {
        let idx = Self::ALL.iter().position(|t| *t == self).unwrap_or(0);
        Self::ALL[(idx + Self::ALL.len() - 1) % Self::ALL.len()]
    }

    /// Sort rank for one model entry — lower = floats closer to the top.
    /// Based on the entry's specialty tag (the curated 1-3 word descriptor)
    /// plus its capability badges. Falls back to the entry's own specialty
    /// when the model has no curated tag.
    fn rank(self, m: &ModelEntry) -> u8 {
        let spec = m.specialty.unwrap_or("").to_lowercase();
        let has = |needle: &str| spec.contains(needle);
        let caps = &m.capabilities;
        let multimodal_cap = caps
            .iter()
            .any(|c| matches!(c.as_str(), "vision" | "audio" | "video" | "pdf"));
        match self {
            FreeTask::All => 0,
            FreeTask::Coding => {
                if has("coding") {
                    0
                } else if has("best overall") {
                    1
                } else if has("fast") || has("general") {
                    2
                } else {
                    3
                }
            }
            FreeTask::Reasoning => {
                let reasoning_cap = caps.iter().any(|c| c == "reasoning");
                if has("reasoning") || reasoning_cap {
                    0
                } else if has("best overall") {
                    1
                } else if has("general") || has("large context") {
                    2
                } else {
                    3
                }
            }
            FreeTask::Creative => {
                if has("creative") {
                    0
                } else if has("variety") || has("multimodal") {
                    1
                } else if has("best overall") {
                    2
                } else {
                    3
                }
            }
            FreeTask::Fast => {
                if has("fast") {
                    0
                } else if has("coding") {
                    1
                } else if has("best overall") {
                    2
                } else {
                    3
                }
            }
            FreeTask::Multimodal => {
                if has("multimodal") || multimodal_cap {
                    0
                } else if has("variety") {
                    1
                } else {
                    2
                }
            }
            FreeTask::Context => {
                if has("large context") {
                    0
                } else if has("best overall") {
                    1
                } else if has("general") {
                    2
                } else {
                    3
                }
            }
        }
    }
}

/// State for the /model picker overlay.
pub struct ModelPickerState {
    pub visible: bool,
    pub selected_idx: usize,
    pub models: Vec<ModelEntry>,
    pub title: String,
    /// Live filter typed by the user.
    pub filter: String,
    /// Active task sort for the free-model picker (reorders family rows).
    pub task_sort: FreeTask,
    /// Current effort level for models that support extended thinking.
    pub effort_level: EffortLevel,
    /// Whether fast mode is currently active.
    pub fast_mode: bool,
    /// The currently locked fast-mode model, if fast mode is active.
    pub fast_mode_model: Option<String>,
    /// `true` once the dynamic model list has been loaded from the API.
    pub models_loaded: bool,
    /// `true` while the background fetch is in flight.
    pub loading_models: bool,
    /// Vim-modal insert-mode state for the filter bar (only used when vim is enabled).
    pub vim_search: VimSearch,
}

// ---------------------------------------------------------------------------
// Implementation
// ---------------------------------------------------------------------------

impl ModelPickerState {
    /// Create a new picker (not yet visible).
    ///
    /// The model list starts empty; it is populated purely from the
    /// models.dev-backed [`ModelRegistry`](clawde_api::ModelRegistry) via
    /// [`set_models`](Self::set_models) (see
    /// `models_for_provider_from_registry`) each time the picker opens for a
    /// provider. There is deliberately no hardcoded fallback list — a hardcoded
    /// Claude list previously clobbered the registry and hid newly-shipped
    /// models (#228).
    pub fn new() -> Self {
        Self {
            visible: false,
            selected_idx: 0,
            models: Vec::new(),
            title: "Select model".to_string(),
            filter: String::new(),
            task_sort: FreeTask::All,
            effort_level: EffortLevel::Medium,
            fast_mode: false,
            fast_mode_model: None,
            models_loaded: false,
            loading_models: false,
            vim_search: VimSearch::new(),
        }
    }

    /// Open the overlay.
    ///
    /// `current_model` is highlighted as active; `current_effort` and
    /// `fast_mode` are carried over from app state so the user sees the live
    /// values.
    pub fn open(&mut self, current_model: &str) {
        self.open_with_state(current_model, EffortLevel::Medium, false);
    }

    /// Open the overlay with full state context.
    pub fn open_with_state(&mut self, current_model: &str, effort: EffortLevel, fast_mode: bool) {
        self.open_with_title("Select model", current_model, effort, fast_mode);
    }

    pub fn open_with_title(
        &mut self,
        title: impl Into<String>,
        current_model: &str,
        effort: EffortLevel,
        fast_mode: bool,
    ) {
        for m in &mut self.models {
            m.is_current = m.id == current_model;
        }
        self.selected_idx = self.models.iter().position(|m| m.is_current).unwrap_or(0);
        self.title = title.into();
        self.filter.clear();
        self.vim_search.reset();
        self.effort_level = effort;
        self.fast_mode = fast_mode;
        self.fast_mode_model = fast_mode.then_some(current_model.to_string());
        self.visible = true;
    }

    /// Close the overlay without selecting.
    pub fn close(&mut self) {
        self.visible = false;
        self.filter.clear();
        self.vim_search.reset();
    }

    pub fn is_selected_fast_mode_model(&self, model_id: &str) -> bool {
        self.fast_mode_model.as_deref() == Some(model_id)
    }

    /// Move selection up one row (wraps to last if at top).
    pub fn select_prev(&mut self) {
        let count = self.filtered_models().len();
        if count == 0 {
            return;
        }
        if self.selected_idx == 0 {
            self.selected_idx = count - 1;
        } else {
            self.selected_idx -= 1;
        }
    }

    /// Move selection down one row (wraps to first if at bottom).
    pub fn select_next(&mut self) {
        let count = self.filtered_models().len();
        if count == 0 {
            return;
        }
        self.selected_idx = (self.selected_idx + 1) % count;
    }

    pub fn select_first(&mut self) {
        self.selected_idx = 0;
    }

    pub fn select_last(&mut self) {
        let count = self.filtered_models().len();
        self.selected_idx = count.saturating_sub(1);
    }

    /// The reasoning-effort ladder of the currently highlighted model (ascending,
    /// no ultracode). Empty when nothing is highlighted or the model is
    /// non-reasoning.
    fn selected_ladder(&self) -> Vec<EffortLevel> {
        let filtered = self.filtered_models();
        match filtered.get(self.selected_idx) {
            Some(m) => picker_variant_ladder(&m.id),
            None => Vec::new(),
        }
    }

    /// Cycle effort level forward (→ key) along the model's variants ladder.
    pub fn effort_next(&mut self) {
        let ladder = self.selected_ladder();
        self.effort_level = cycle_ladder(&ladder, self.effort_level, 1);
    }

    /// Cycle effort level backward (← key) along the model's variants ladder.
    pub fn effort_prev(&mut self) {
        let ladder = self.selected_ladder();
        self.effort_level = cycle_ladder(&ladder, self.effort_level, -1);
    }

    /// Returns the effective effort for the currently highlighted model, clamped
    /// onto its variants ladder; `None` if the model exposes no selectable effort
    /// (a single-tier or non-reasoning model).
    pub fn effective_effort(&self) -> Option<EffortLevel> {
        let ladder = self.selected_ladder();
        if ladder.len() > 1 {
            Some(clamp_to_ladder(&ladder, self.effort_level))
        } else {
            None
        }
    }

    /// Cycle the task sort forward (Tab), keeping the currently highlighted
    /// model selected across the reorder.
    pub fn task_next(&mut self) {
        let anchor = self
            .filtered_models()
            .get(self.selected_idx)
            .map(|m| m.id.clone());
        self.task_sort = self.task_sort.next();
        self.anchor_selection(anchor.as_deref());
    }

    /// Cycle the task sort backward (Shift+Tab), keeping the currently
    /// highlighted model selected across the reorder.
    pub fn task_prev(&mut self) {
        let anchor = self
            .filtered_models()
            .get(self.selected_idx)
            .map(|m| m.id.clone());
        self.task_sort = self.task_sort.prev();
        self.anchor_selection(anchor.as_deref());
    }

    /// Re-locate the previously selected model id after a reorder; falls back
    /// to the first row when the anchor is gone (e.g. filtered out).
    fn anchor_selection(&mut self, anchor: Option<&str>) {
        let filtered = self.filtered_models();
        let idx = anchor
            .and_then(|id| filtered.iter().position(|m| m.id == id))
            .unwrap_or(0);
        self.selected_idx = idx.min(filtered.len().saturating_sub(1));
    }

    /// `true` when this picker is showing the free-mode list (starts with
    /// `free/auto`). Task cycling and number-key jumps only apply there.
    pub fn is_free_list(&self) -> bool {
        self.models
            .first()
            .map(|m| m.id == "free/auto")
            .unwrap_or(false)
    }

    /// Jump straight to the 1-based task slot `n` (1 = All, 2 = Coding, …).
    /// Out-of-range values clamp to `All`. Keeps the highlighted model anchored.
    pub fn task_jump(&mut self, n: usize) {
        let anchor = self
            .filtered_models()
            .get(self.selected_idx)
            .map(|m| m.id.clone());
        self.task_sort = Self::task_for_slot(n);
        self.anchor_selection(anchor.as_deref());
    }

    /// Map a 1-based number-key slot to a task (1 = All, 2 = Coding, …).
    fn task_for_slot(n: usize) -> FreeTask {
        if n >= 1 && n <= FreeTask::ALL.len() {
            FreeTask::ALL[n - 1]
        } else {
            FreeTask::All
        }
    }

    /// Confirm the current selection.
    ///
    /// Returns `(model_id, effort)` where `effort` is `None` for models that
    /// do not support extended thinking.  Closes the picker.
    ///
    /// Returns the selected model; the caller is responsible for persisting it
    /// in the correct provider-aware format.
    pub fn confirm(&mut self) -> Option<(String, Option<EffortLevel>)> {
        let filtered = self.filtered_models();
        let custom = self.filter.trim();
        if filtered.is_empty() {
            if custom.is_empty() {
                return None;
            }
            let id = custom.to_string();
            self.close();
            return Some((id, None));
        }
        let entry = filtered.get(self.selected_idx)?;
        let id = entry.id.clone();
        let ladder = picker_variant_ladder(&id);
        let effort = if ladder.len() > 1 {
            Some(clamp_to_ladder(&ladder, self.effort_level))
        } else {
            None
        };
        // If user chose a model other than the fast-mode model while fast mode is
        // active, the caller should turn off fast mode (mirrors TS behaviour).
        self.close();
        Some((id, effort))
    }

    /// Append a character to the filter string and reset the selection.
    pub fn push_filter_char(&mut self, c: char) {
        self.filter.push(c);
        self.selected_idx = 0;
    }

    /// Remove the last character from the filter string.
    pub fn pop_filter_char(&mut self) {
        self.filter.pop();
        self.selected_idx = 0;
    }

    /// Return models that match the current filter (case-insensitive).
    ///
    /// For the free picker, the rows are additionally reordered by the active
    /// [`FreeTask`]: `free/auto` stays pinned first, the "Model families"
    /// rows float their best-fit models to the top, and the "Provider pins"
    /// section keeps catalog order (provider targeting is orthogonal to task).
    pub fn filtered_models(&self) -> Vec<&ModelEntry> {
        let mut list: Vec<&ModelEntry> = if self.filter.is_empty() {
            self.models.iter().collect()
        } else {
            let needle = self.filter.to_lowercase();
            self.models
                .iter()
                .filter(|m| {
                    m.id.to_lowercase().contains(needle.as_str())
                        || m.display_name.to_lowercase().contains(needle.as_str())
                        || m.description.to_lowercase().contains(needle.as_str())
                        || m.specialty
                            .map(|s| s.to_lowercase().contains(needle.as_str()))
                            .unwrap_or(false)
                })
                .collect()
        };

        // Free-picker task sort: keep `free/auto` and the routing presets
        // pinned first, stable-sort the model-family rows by how well they fit
        // the selected task, and leave the provider-pin section in catalog
        // order. Presets are pinned with Auto because they change ordering,
        // not a specific model — task sorting would only move them around.
        if self.task_sort != FreeTask::All {
            let is_free = list.first().map(|m| m.id == "free/auto").unwrap_or(false);
            if is_free && list.len() > 1 {
                let head: Vec<&ModelEntry> = list
                    .iter()
                    .take_while(|m| m.id == "free/auto" || is_free_preset_id(&m.id))
                    .copied()
                    .collect();
                let rest = &list[head.len()..];
                let mut families: Vec<&ModelEntry> = rest
                    .iter()
                    .copied()
                    .filter(|m| m.id.starts_with("free/family/"))
                    .collect();
                let pins: Vec<&ModelEntry> = rest
                    .iter()
                    .copied()
                    .filter(|m| !m.id.starts_with("free/family/"))
                    .collect();
                families.sort_by_key(|m| self.task_sort.rank(m));
                let mut out = Vec::with_capacity(list.len());
                out.extend(head);
                out.extend(families);
                out.extend(pins);
                list = out;
            }
        }

        list
    }

    /// Replace the model list with dynamically loaded entries.
    ///
    /// Called by the app event loop when the background fetch completes.
    /// Resets `loading_models` and sets `models_loaded`.
    pub fn set_models(&mut self, entries: Vec<ModelEntry>) {
        self.models = entries;
        self.loading_models = false;
        self.models_loaded = true;
        // Keep selected_idx in bounds.
        let count = self.filtered_models().len();
        if count > 0 && self.selected_idx >= count {
            self.selected_idx = count - 1;
        }
    }

    /// Additively merge live-discovered entries into the existing list.
    ///
    /// Mirrors opencode's github-copilot `models.ts` merge (by id / api.id;
    /// models.ts:229-255): the catalog projection already loaded into the picker
    /// is authoritative — its richer cost/context/reasoning metadata is kept for
    /// every id present in both — and only live models whose id isn't already
    /// present are appended. A non-empty live result also clears the synthetic
    /// "no catalog entry" placeholder that [`models_for_provider_from_registry`]
    /// emits for providers with no catalog rows (e.g. self-hosted endpoints).
    ///
    /// Unlike copilot's merge this does **not** prune catalog ids missing from
    /// the endpoint — the overlay is purely additive, so a stale catalog row is
    /// preferred over dropping a model the user may still have access to.
    pub fn merge_models(&mut self, entries: Vec<ModelEntry>) {
        if entries.is_empty() {
            self.loading_models = false;
            return;
        }
        // A real list supersedes the synthetic "no catalog" placeholder.
        self.models
            .retain(|m| !(m.id == "default" && m.display_name == "Default model"));

        let existing: std::collections::HashSet<String> =
            self.models.iter().map(|m| m.id.clone()).collect();
        for e in entries {
            if !existing.contains(&e.id) {
                self.models.push(e);
            }
        }
        self.loading_models = false;
        self.models_loaded = true;
        // Keep selected_idx in bounds.
        let count = self.filtered_models().len();
        if count > 0 && self.selected_idx >= count {
            self.selected_idx = count - 1;
        }
    }
}

impl Default for ModelPickerState {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

/// Render the model picker overlay directly into `buf`.
///
/// Draws a centred modal (≈70 wide × ≈22 tall) with:
/// - Fast-mode notice when fast mode is active
/// - A filter line when the user is typing
/// - A scrollable list of models with effort indicator for supporting models
/// - Selection highlight on the focused row
/// - Bottom hint bar with ←/→ keys for effort adjustment
pub fn render_model_picker(
    state: &ModelPickerState,
    area: Rect,
    buf: &mut Buffer,
    inspector: Option<&clawde_api::providers::effort_shaping::ThinkingInspection>,
) {
    if !state.visible {
        return;
    }

    use ratatui::prelude::Stylize;
    use ratatui::widgets::Widget;

    let dim = Color::Rgb(90, 90, 90);
    let dialog_bg = CLAWDE_PANEL_BG;
    let highlight_bg = crate::overlays::CLAWDE_ACCENT;
    let highlight_fg = Color::White;

    // ── Dark overlay ──
    for y in area.y..area.y + area.height {
        for x in area.x..area.x + area.width {
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.set_bg(Color::Rgb(10, 10, 14));
                cell.set_fg(Color::Rgb(40, 40, 45));
            }
        }
    }

    // ── Dialog size ──
    let width = 65u16.min(area.width.saturating_sub(6));
    let max_height = (area.height as f32 * 0.75) as u16;
    let filtered = state.filtered_models();

    // The free-mode list is the only picker that starts with `free/auto`;
    // gate the task row, the section headers, and the taller header on it so
    // provider pickers (anthropic, openai, …) are unaffected.
    let is_free_picker_list = state
        .models
        .first()
        .map(|m| m.id == "free/auto")
        .unwrap_or(false);

    // Free pickers get an extra footer row for the thinking-inspector line.
    let extra_footer = if is_free_picker_list { 1 } else { 0 };
    let content_h =
        (filtered.len() as u16 + if is_free_picker_list { 9 } else { 6 } + extra_footer)
            .min(max_height)
            .max(8);
    let dialog_area = centered_rect(width, content_h, area);

    // ── Fill dialog bg (no border) ──
    for y in dialog_area.y..dialog_area.y + dialog_area.height {
        for x in dialog_area.x..dialog_area.x + dialog_area.width {
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.set_char(' ');
                cell.set_bg(dialog_bg);
                cell.set_fg(Color::White);
            }
        }
    }

    let inner = Rect {
        x: dialog_area.x + 1,
        y: dialog_area.y + 1,
        width: dialog_area.width.saturating_sub(2),
        height: dialog_area.height.saturating_sub(2),
    };

    let footer_height = (1u16 + extra_footer).min(inner.height);
    let header_height =
        (if is_free_picker_list { 5 } else { 3 }).min(inner.height.saturating_sub(footer_height));
    let header_area = Rect {
        x: inner.x,
        y: inner.y,
        width: inner.width,
        height: header_height,
    };
    let body_area = Rect {
        x: inner.x,
        y: inner.y.saturating_add(header_height),
        width: inner.width,
        height: inner.height.saturating_sub(header_height + footer_height),
    };
    let footer_area = Rect {
        x: inner.x,
        y: inner.y + inner.height.saturating_sub(footer_height),
        width: inner.width,
        height: footer_height,
    };

    // ── Fixed header ──
    let mut header_lines: Vec<Line> = Vec::new();

    // Title row: "Select model" left, "esc" right
    let title_pad = inner.width.saturating_sub(state.title.len() as u16 + 5) as usize;
    header_lines.push(Line::from(vec![
        Span::styled(
            format!(" {}", state.title),
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("{:>w$}", "esc ", w = title_pad),
            Style::default().fg(dim),
        ),
    ]));

    // Search field
    header_lines.push(Line::from(""));
    header_lines.push(modal_search_line_with_insert(
        &state.filter,
        "Search",
        dim,
        Color::White,
        state.vim_search.insert,
    ));

    // Task row + legend (free picker only): shows the active task sort, the
    // Tab hint, and the 1-7 number-key slot mapping. Tab/Shift+Tab or the
    // number keys reorder rows.
    if is_free_picker_list {
        header_lines.push(Line::from(vec![
            Span::styled("  Task: ", Style::default().fg(dim).bg(dialog_bg)),
            Span::styled(
                state.task_sort.label(),
                Style::default()
                    .fg(state.task_sort.color())
                    .add_modifier(Modifier::BOLD)
                    .bg(dialog_bg),
            ),
            Span::styled("   \u{21b9} sort  ", Style::default().fg(dim).bg(dialog_bg)),
        ]));

        // 1=all 2=code 3=reason 4=creative 5=fast 6=multi 7=ctx
        let mut legend_spans: Vec<Span<'static>> = Vec::new();
        for (slot, task) in FreeTask::ALL.iter().enumerate() {
            if slot > 0 {
                legend_spans.push(Span::styled("  ", Style::default().fg(dim).bg(dialog_bg)));
            }
            // Compact slot label — must fit the 65-wide dialog.
            let short = match task {
                FreeTask::All => "all",
                FreeTask::Coding => "code",
                FreeTask::Reasoning => "reason",
                FreeTask::Creative => "creative",
                FreeTask::Fast => "fast",
                FreeTask::Multimodal => "multi",
                FreeTask::Context => "ctx",
            };
            legend_spans.push(Span::styled(
                format!("{}={}", slot + 1, short),
                Style::default()
                    .fg(task.color())
                    .add_modifier(Modifier::BOLD)
                    .bg(dialog_bg),
            ));
        }
        header_lines.push(Line::from(legend_spans));
    }

    let header_para = Paragraph::new(header_lines).bg(dialog_bg);
    header_para.render(header_area, buf);

    if body_area.height == 0 {
        return;
    }

    // ── Model items ──
    let mut lines: Vec<Line> = Vec::new();
    let mut selected_line_idx: u16 = 0;

    if state.fast_mode {
        lines.push(Line::from(vec![Span::styled(
            format!(
                " \u{26a1} Fast mode ON ({})",
                state.fast_mode_model.as_deref().unwrap_or("current model")
            ),
            Style::default().fg(Color::Yellow),
        )]));
    }

    if state.loading_models {
        lines.push(Line::from(vec![Span::styled(
            " Loading models\u{2026}",
            Style::default().fg(dim),
        )]));
    }

    if !lines.is_empty() {
        lines.push(Line::from(""));
    }

    // The free-mode list is the only picker that starts with `free/auto`;
    // gate the "Model families" / "Provider pins" section headers on it so
    // provider pickers (anthropic, openai, …) are unaffected.
    // (`is_free_picker_list` is computed above, next to `filtered`.)

    // Section labels for sticky-header look-up (one per row in `lines`).
    let mut line_sections: Vec<Option<&'static str>> = Vec::new();

    if filtered.is_empty() {
        lines.push(Line::from(vec![Span::styled(
            " No results found",
            Style::default().fg(dim),
        )]));
        if !state.filter.trim().is_empty() {
            lines.push(Line::from(vec![Span::styled(
                " Press Enter to use custom model",
                Style::default().fg(Color::Rgb(200, 200, 200)),
            )]));
        }
    } else {
        for (i, model) in filtered.iter().enumerate() {
            let is_selected = i == state.selected_idx;
            let supports_effort = model_supports_effort(&model.id);

            let section = if !is_free_picker_list || model.id == "free/auto" {
                None
            } else if is_free_preset_id(&model.id) {
                Some("Routing presets")
            } else if model.id.starts_with("free/family/") {
                Some("Model families")
            } else {
                Some("Provider pins")
            };
            line_sections.push(section);

            if is_selected {
                selected_line_idx = lines.len() as u16;
            }

            let (fg, bg) = if is_selected {
                (highlight_fg, highlight_bg)
            } else {
                (Color::White, dialog_bg)
            };

            let mut spans: Vec<Span<'static>> = Vec::new();

            // Current model indicator
            if model.is_current {
                spans.push(Span::styled(
                    " \u{25cf} ",
                    Style::default().fg(Color::Green).bg(bg),
                ));
            } else {
                spans.push(Span::styled("   ", Style::default().bg(bg)));
            }

            // Capability badges (compact icons)
            for cap in &model.capabilities {
                let (icon, color) = match cap.as_str() {
                    "vision" => (" \u{1f5bc} ", Color::Rgb(100, 200, 255)), // 🖼
                    "tools" => (" \u{1f6e0} ", Color::Rgb(180, 220, 120)),  // 🛠
                    "reasoning" => (" \u{1f9e0} ", Color::Rgb(200, 180, 255)), // 🧠
                    "json" => (" {} ", Color::Rgb(255, 200, 100)),          // {}
                    "audio" => (" \u{1f50a} ", Color::Rgb(255, 180, 200)),  // 🔊
                    "pdf" => (" \u{1f4c4} ", Color::Rgb(200, 200, 200)),    // 📄
                    "video" => (" \u{1f3ac} ", Color::Rgb(255, 220, 150)),  // 🎬
                    _ => continue,
                };
                spans.push(Span::styled(icon, Style::default().fg(color).bg(bg)));
            }

            // Row coloring — model-first family rows get a blue name
            // (signals "auto round-robin across providers"), while pin rows
            // split into a bright provider and a muted model id so the row
            // reads "model | provider" at a glance.
            if is_selected {
                spans.push(Span::styled(
                    model.display_name.clone(),
                    Style::default().fg(fg).bg(bg),
                ));
            } else if model.id.starts_with("free/family/") {
                // Model-first rows are keyed by id (authoritative) so a family
                // always renders blue even if its model name ever contained an
                // em dash.
                spans.push(Span::styled(
                    model.display_name.clone(),
                    Style::default().fg(Color::Rgb(140, 190, 255)).bg(bg),
                ));
            } else if let Some((provider_part, model_part)) =
                model.display_name.split_once('\u{2014}')
            {
                // Pin rows split "Provider — model" into a bright provider and
                // a muted model id so the row reads "model | provider".
                spans.push(Span::styled(
                    format!("{}\u{2014}", provider_part),
                    Style::default().fg(Color::White).bg(bg),
                ));
                spans.push(Span::styled(
                    model_part.to_string(),
                    Style::default().fg(Color::Rgb(170, 170, 180)).bg(bg),
                ));
            } else {
                spans.push(Span::styled(
                    model.display_name.clone(),
                    Style::default().fg(fg).bg(bg),
                ));
            }

            // Effort indicator — show the effort clamped onto this model's
            // variants ladder so it never displays a tier the model can't do.
            if supports_effort && is_selected {
                let shown = state.effective_effort().unwrap_or(state.effort_level);
                spans.push(Span::styled(
                    format!("  {} {}", shown.symbol(), shown.label()),
                    Style::default().fg(Color::Rgb(200, 255, 200)).bg(bg),
                ));
            }

            // Description — specialty tag is coloured, rest is dim.
            if !model.description.is_empty() {
                let desc_fg = if is_selected {
                    Color::Rgb(200, 200, 200)
                } else {
                    dim
                };
                spans.push(Span::styled("  ", Style::default().bg(bg)));
                if let Some(specialty) = model.specialty {
                    if let Some((badge, rest)) = model.description.split_once('·') {
                        let badge_color = specialty_color(specialty);
                        spans.push(Span::styled(
                            badge.trim().to_string(),
                            Style::default()
                                .fg(badge_color)
                                .add_modifier(Modifier::BOLD)
                                .bg(bg),
                        ));
                        spans.push(Span::styled(
                            format!(" ·{}", rest),
                            Style::default().fg(desc_fg).bg(bg),
                        ));
                    } else {
                        spans.push(Span::styled(
                            model.description.clone(),
                            Style::default().fg(desc_fg).bg(bg),
                        ));
                    }
                } else {
                    spans.push(Span::styled(
                        model.description.clone(),
                        Style::default().fg(desc_fg).bg(bg),
                    ));
                }
            }

            // Pad for full-width highlight — use display width (not byte
            // length) so emoji icons get the correct padding.
            if is_selected {
                let text_len: usize = spans
                    .iter()
                    .map(|s| unicode_width::UnicodeWidthStr::width(s.content.as_ref()))
                    .sum();
                let pad = inner.width.saturating_sub(text_len as u16) as usize;
                if pad > 0 {
                    spans.push(Span::styled(
                        " ".repeat(pad),
                        Style::default().bg(highlight_bg),
                    ));
                }
            }

            lines.push(Line::from(spans));
        }
    }

    // ── Sticky section header (free picker only) ──
    // When the user scrolls past the Auto row the current section header
    // pins itself at the top of the body so families / pins stay labeled.
    let has_header = is_free_picker_list && body_area.height > 1;
    let list_rows = if has_header {
        body_area.height.saturating_sub(1)
    } else {
        body_area.height
    };

    let total_lines = lines.len() as u16;
    let scroll_y = if total_lines <= list_rows {
        0u16
    } else if selected_line_idx + 3 >= list_rows {
        (selected_line_idx + 3).saturating_sub(list_rows)
    } else {
        0
    };

    if has_header && total_lines > 0 {
        let top = scroll_y.min(total_lines.saturating_sub(1));
        if let Some(name) = line_sections.get(top as usize).copied().flatten() {
            let count = line_sections.iter().filter(|s| **s == Some(name)).count();
            let header = Line::from(vec![Span::styled(
                format!("  {}  · {} ", name.to_uppercase(), count),
                Style::default()
                    .fg(Color::Rgb(120, 120, 135))
                    .add_modifier(Modifier::BOLD),
            )]);
            let header_area = Rect {
                x: body_area.x,
                y: body_area.y,
                width: body_area.width,
                height: 1,
            };
            Paragraph::new(vec![header])
                .bg(dialog_bg)
                .render(header_area, buf);
        }
    }

    let list_area = if has_header {
        Rect {
            x: body_area.x,
            y: body_area.y + 1,
            width: body_area.width,
            height: list_rows,
        }
    } else {
        body_area
    };

    Paragraph::new(lines)
        .bg(dialog_bg)
        .scroll((scroll_y, 0))
        .render(list_area, buf);

    let mut footer_spans = vec![
        Span::styled(" enter", Style::default().fg(dim)),
        Span::styled(" select", Style::default().fg(dim)),
    ];
    if let Some(model) = filtered.get(state.selected_idx) {
        if model_supports_effort(&model.id) {
            footer_spans.push(Span::raw("  "));
            footer_spans.push(Span::styled("\u{2190}/\u{2192}", Style::default().fg(dim)));
            footer_spans.push(Span::styled(" effort", Style::default().fg(dim)));
        }
    }
    footer_spans.push(Span::raw("  "));
    footer_spans.push(Span::styled(
        " /connect",
        Style::default().fg(crate::overlays::CLAWDE_ACCENT),
    ));
    footer_spans.push(Span::styled(" providers", Style::default().fg(dim)));
    let mut footer_lines = vec![Line::from(footer_spans)];

    // Thinking-inspector one-liner (free picker only): the wire param for the
    // highlighted model at the picker's in-flight effort. Accent on warnings.
    if extra_footer > 0 {
        let insp_text = match inspector {
            Some(insp) => match insp.wire_param.as_deref() {
                Some(wp) => format!(" \u{2192} {wp}"),
                None => match insp.mode {
                    clawde_api::providers::effort_shaping::ThinkingMode::NotSupported => {
                        " \u{2192} (no thinking knob for this model)".to_string()
                    }
                    _ => String::new(),
                },
            },
            None => String::new(),
        };
        let insp_fg = if inspector.map(|i| !i.warnings.is_empty()).unwrap_or(false) {
            crate::overlays::CLAWDE_ACCENT
        } else {
            dim
        };
        footer_lines.push(Line::from(vec![Span::styled(
            insp_text,
            Style::default().fg(insp_fg),
        )]));
    }

    Paragraph::new(footer_lines)
        .bg(dialog_bg)
        .render(footer_area, buf);
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// A small, controlled model list used to exercise the picker's selection /
    /// filter / effort behaviour independently of both the (now-removed)
    /// hardcoded list and the exact contents of the bundled registry snapshot.
    /// In production this list comes from `set_models(models_for_provider_from_registry(..))`.
    fn sample_models() -> Vec<ModelEntry> {
        vec![
            ModelEntry {
                id: "claude-opus-4-6".to_string(),
                display_name: "Claude Opus 4.6".to_string(),
                description: "200K context".to_string(),
                is_current: false,
                reasoning: true,
                capabilities: vec![
                    "vision".to_string(),
                    "tools".to_string(),
                    "reasoning".to_string(),
                ],
                specialty: None,
                usage: String::new(),
            },
            ModelEntry {
                id: "claude-sonnet-4-6".to_string(),
                display_name: "Claude Sonnet 4.6".to_string(),
                description: "200K context".to_string(),
                is_current: false,
                reasoning: false,
                capabilities: vec!["vision".to_string(), "tools".to_string()],
                specialty: None,
                usage: String::new(),
            },
            ModelEntry {
                id: "claude-haiku-4-5".to_string(),
                display_name: "Claude Haiku 4.5".to_string(),
                description: "200K context".to_string(),
                is_current: false,
                reasoning: false,
                capabilities: vec!["tools".to_string()],
                specialty: None,
                usage: String::new(),
            },
        ]
    }

    /// A picker seeded with `sample_models()` — the unit-test analogue of the
    /// registry-projection seeding that happens when the picker opens.
    fn make_picker() -> ModelPickerState {
        let mut p = ModelPickerState::new();
        p.set_models(sample_models());
        p
    }

    fn make_picker_with_current(current: &str) -> ModelPickerState {
        let mut p = make_picker();
        p.open(current);
        p
    }

    // 1. A model newly added to the registry surfaces in the picker immediately.
    //    The picker list is a pure projection of the models.dev registry, not a
    //    hardcoded set — regression guard for #228 ("latest model won't show").
    #[test]
    fn newly_added_registry_model_surfaces_in_picker() {
        let mut registry = clawde_api::ModelRegistry::new();

        // A fabricated future id that cannot already be in the bundled snapshot.
        let novel_id = "claude-opus-9-9-20991231";
        assert!(
            registry.get("anthropic", novel_id).is_none(),
            "fixture id must not already exist in the snapshot"
        );

        // Inject it exactly as the background refresh does: a models.dev-format
        // catalog fragment merged in via load_cache.
        let json = format!(
            r#"{{"anthropic":{{"id":"anthropic","name":"Anthropic","models":{{"{novel_id}":{{"id":"{novel_id}","name":"Claude Opus 9.9","release_date":"2099-12-31","limit":{{"context":200000,"output":64000}}}}}}}}}}"#
        );
        let path = std::env::temp_dir().join(format!(
            "clawde_picker_{}_{}.json",
            std::process::id(),
            novel_id
        ));
        std::fs::write(&path, json).expect("write temp catalog");
        registry.load_cache(&path);
        let _ = std::fs::remove_file(&path);

        let picker = models_for_provider_from_registry("anthropic", &registry);
        let novel = picker.iter().find(|m| m.id == novel_id);
        assert!(
            novel.is_some(),
            "a model added to the registry must surface in the picker"
        );
        assert_eq!(novel.unwrap().display_name, "Claude Opus 9.9");
        // Newest release_date sorts to the top of the projection.
        assert_eq!(
            picker[0].id, novel_id,
            "the freshest model must sort to the top of the picker"
        );
    }

    // 2. open() marks exactly one model as current.
    #[test]
    fn open_marks_current_model() {
        let mut p = make_picker();
        p.open("claude-sonnet-4-6");
        let current_count = p.models.iter().filter(|m| m.is_current).count();
        assert_eq!(current_count, 1);
        assert!(
            p.models
                .iter()
                .find(|m| m.id == "claude-sonnet-4-6")
                .unwrap()
                .is_current
        );
    }

    #[test]
    fn open_with_title_updates_dialog_title() {
        let mut p = ModelPickerState::new();
        p.open_with_title("Anthropic", "claude-sonnet-4-6", EffortLevel::Medium, false);
        assert_eq!(p.title, "Anthropic");
    }

    #[test]
    fn open_with_fast_mode_tracks_locked_model() {
        let mut p = ModelPickerState::new();
        p.open_with_state("gpt-4o-mini", EffortLevel::Medium, true);
        assert_eq!(p.fast_mode_model.as_deref(), Some("gpt-4o-mini"));
        assert!(p.is_selected_fast_mode_model("gpt-4o-mini"));
        assert!(!p.is_selected_fast_mode_model("gpt-4o"));
    }

    // 3. open() with an unknown model ID marks none as current and sets idx=0.
    #[test]
    fn open_unknown_model_selects_first() {
        let mut p = make_picker();
        p.open("unknown-model");
        assert_eq!(p.selected_idx, 0);
        assert!(p.models.iter().all(|m| !m.is_current));
    }

    // 4. select_next() wraps around to 0 after the last entry.
    #[test]
    fn select_next_wraps() {
        let mut p = make_picker_with_current("claude-opus-4-6");
        let total = p.filtered_models().len();
        p.selected_idx = total - 1;
        p.select_next();
        assert_eq!(p.selected_idx, 0);
    }

    // 5. select_prev() wraps around to last after idx 0.
    #[test]
    fn select_prev_wraps() {
        let mut p = make_picker_with_current("claude-opus-4-6");
        p.selected_idx = 0;
        p.select_prev();
        let total = p.filtered_models().len();
        assert_eq!(p.selected_idx, total - 1);
    }

    // 6. filter reduces visible entries.
    #[test]
    fn filter_reduces_results() {
        let mut p = make_picker_with_current("claude-opus-4-6");
        for c in "sonnet".chars() {
            p.push_filter_char(c);
        }
        let all = p.models.len();
        let filtered = p.filtered_models();
        assert!(
            filtered.len() < all,
            "filter should reduce the result count"
        );
        assert!(!filtered.is_empty(), "at least one sonnet model must match");
        for m in &filtered {
            let haystack = format!("{} {} {}", m.id, m.display_name, m.description).to_lowercase();
            assert!(
                haystack.contains("sonnet"),
                "model '{}' does not match filter",
                m.id
            );
        }
    }

    // 7. pop_filter_char removes last char.
    #[test]
    fn pop_filter_char_removes_last() {
        let mut p = make_picker_with_current("claude-opus-4-6");
        p.push_filter_char('h');
        p.push_filter_char('a');
        p.push_filter_char('i');
        assert_eq!(p.filter, "hai");
        p.pop_filter_char();
        assert_eq!(p.filter, "ha");
    }

    // 8. confirm() returns selected model ID and closes the picker.
    #[test]
    fn confirm_returns_id_and_closes() {
        let mut p = make_picker_with_current("claude-opus-4-6");
        p.selected_idx = 0;
        let first_id = p.filtered_models()[0].id.clone();
        let result = p.confirm();
        assert_eq!(result.map(|(id, _)| id), Some(first_id));
        assert!(!p.visible, "picker should be closed after confirm");
    }

    // 9. confirm() on empty filter list uses custom model when filter is set.
    #[test]
    fn confirm_empty_filter_returns_none() {
        let mut p = make_picker_with_current("claude-opus-4-6");
        p.filter = "zzznomatch999".to_string();
        p.selected_idx = 0;
        let result = p.confirm();
        assert_eq!(result.map(|(id, _)| id), Some("zzznomatch999".to_string()));
    }

    // 10. close() clears filter and hides overlay.
    #[test]
    fn close_clears_state() {
        let mut p = make_picker_with_current("claude-opus-4-6");
        p.push_filter_char('x');
        p.close();
        assert!(!p.visible);
        assert!(p.filter.is_empty());
    }

    // 11. effort cycling follows the model's actual variants ladder.
    #[test]
    fn effort_cycles_correctly() {
        // sonnet-4-6's ladder is Low/Medium/High/Max (opencode adaptive).
        let mut p = make_picker_with_current("claude-sonnet-4-6");
        assert_eq!(p.effort_level, EffortLevel::Medium);
        p.effort_next();
        assert_eq!(p.effort_level, EffortLevel::High);
        p.effort_next();
        assert_eq!(p.effort_level, EffortLevel::Max);
        p.effort_next();
        // wraps back to the bottom of the ladder.
        assert_eq!(p.effort_level, EffortLevel::Low);
    }

    // 12. The picker ladders match opencode's variants() (single source of
    //     truth), not the old name heuristic.
    #[test]
    fn ladders_match_opencode_for_known_models() {
        use EffortLevel::*;
        // 4.6-era opus/sonnet: low/medium/high/max.
        assert_eq!(
            picker_variant_ladder("claude-opus-4-6"),
            vec![Low, Medium, High, Max]
        );
        assert_eq!(
            picker_variant_ladder("claude-sonnet-4-6"),
            vec![Low, Medium, High, Max]
        );
        // Haiku 4.5 is a thinking model: budget-based high/max.
        assert_eq!(picker_variant_ladder("claude-haiku-4-5"), vec![High, Max]);
        // gpt-4o is non-reasoning → no ladder, no selector.
        assert!(picker_variant_ladder("gpt-4o").is_empty());
        assert!(!model_supports_effort("gpt-4o"));
        for id in ["claude-opus-4-6", "claude-sonnet-4-6", "claude-haiku-4-5"] {
            assert!(model_supports_effort(id), "{id} should support effort");
        }
    }

    // 12b. GPT-5 reasoning models expose the multi-tier effort selector (incl.
    //      xhigh); a single-tier pro snapshot does not.
    #[test]
    fn gpt5_reasoning_models_support_effort() {
        use EffortLevel::*;
        for id in ["gpt-5.5", "gpt-5.4", "gpt-5.4-mini", "gpt-5.3-codex-spark"] {
            let ladder = picker_variant_ladder(id);
            assert!(ladder.len() > 1, "{id} should support effort: {ladder:?}");
            assert!(model_supports_effort(id), "{id} should support effort");
            assert!(
                ladder.contains(&XHigh),
                "{id} should reach xhigh: {ladder:?}"
            );
        }
        // Version-less gpt-5-pro exposes only the fixed `high` tier → no selector.
        assert_eq!(picker_variant_ladder("gpt-5-pro"), vec![High]);
        assert!(!model_supports_effort("gpt-5-pro"));
        // Chat snapshots have no reasoning variants.
        assert!(!model_supports_effort("gpt-5-chat-latest"));
        // Non-gpt5 stays unaffected.
        assert!(!model_supports_effort("gpt-4o"));
    }

    // 13. Haiku 4.5 IS a thinking model (opencode high/max), so confirming it
    //     carries an effort clamped onto its ladder.
    #[test]
    fn haiku_supports_effort() {
        assert_eq!(
            picker_variant_ladder("claude-haiku-4-5"),
            vec![EffortLevel::High, EffortLevel::Max]
        );
        assert!(model_supports_effort("claude-haiku-4-5"));
        let mut p = make_picker_with_current("claude-haiku-4-5");
        p.selected_idx = p
            .models
            .iter()
            .position(|m| m.id == "claude-haiku-4-5")
            .unwrap();
        let confirmed = p.confirm();
        assert!(
            confirmed.is_some_and(|(_, e)| e.is_some()),
            "haiku should carry a (clamped) effort"
        );
    }

    // 14. render_model_picker does not panic for a default-area call.
    #[test]
    fn render_does_not_panic() {
        let mut p = make_picker();
        p.open("claude-sonnet-4-6");
        let area = Rect::new(0, 0, 120, 40);
        let mut buf = Buffer::empty(area);
        render_model_picker(&p, area, &mut buf, None);
    }

    // 15. render does nothing when not visible.
    #[test]
    fn render_noop_when_hidden() {
        let p = ModelPickerState::new();
        let area = Rect::new(0, 0, 80, 24);
        let mut buf = Buffer::empty(area);
        render_model_picker(&p, area, &mut buf, None);
        for cell in buf.content() {
            assert_eq!(
                cell.symbol(),
                " ",
                "buffer should be empty when picker is hidden"
            );
        }
    }

    // 15b. The free picker renders a sticky "MODEL FAMILIES · N" header
    //      at the top of the body when the user scrolls past the Auto and preset
    //      rows. `p.open` places the cursor on a pin row far enough down that
    //      scrolling is forced and the family-section header sticks.
    #[test]
    fn render_free_picker_shows_sticky_section_headers() {
        let mut p = ModelPickerState::new();
        p.set_models(free_provider_models());
        // The Groq pin row sits deep in the pin section; with an area this
        // short the body overflows and scroll_y is forced > 0, pinning the
        // sticky header at the top.
        p.open("groq/openai/gpt-oss-120b");
        let area = Rect::new(0, 0, 120, 30);
        let mut buf = Buffer::empty(area);
        render_model_picker(&p, area, &mut buf, None);

        let rendered: Vec<String> = buf
            .content()
            .chunks(area.width as usize)
            .map(|row| row.iter().map(|c| c.symbol()).collect::<String>())
            .collect();
        let joined = rendered.join("\n");

        assert!(
            joined.contains("MODEL FAMILIES") && joined.contains(" · "),
            "free picker must render the MODEL FAMILIES · N sticky header; got:\n{joined}"
        );
        // Pin row provider + model id split both present.
        assert!(
            joined.contains("Groq") && joined.contains("gpt-oss-120b"),
            "pin row should show both provider and model id"
        );
    }

    // 16. models_for_provider_from_registry returns the bundled snapshot's
    //     entries for each well-known provider.  Specific model IDs aren't
    //     asserted here because the snapshot is regenerated periodically;
    //     instead we check the family / provider-namespace shape.
    #[test]
    fn models_for_provider_anthropic() {
        let registry = clawde_api::ModelRegistry::new();
        let models = models_for_provider_from_registry("anthropic", &registry);
        assert!(!models.is_empty(), "anthropic must yield models");
        assert!(
            models.iter().any(|m| m.id.starts_with("claude")),
            "anthropic should expose at least one claude-* model"
        );
    }

    #[test]
    fn models_for_provider_openai() {
        let registry = clawde_api::ModelRegistry::new();
        let models = models_for_provider_from_registry("openai", &registry);
        assert!(!models.is_empty());
        // Must NOT contain Claude models
        assert!(!models.iter().any(|m| m.id.contains("claude")));
        // Should contain at least one gpt-* or o-series id
        assert!(
            models.iter().any(|m| m.id.starts_with("gpt-")
                || m.id.starts_with("o3")
                || m.id.starts_with("o4")),
            "openai should expose at least one gpt/o-series model"
        );
    }

    #[test]
    fn retired_opencode_go_has_no_models_in_the_picker() {
        // models.dev still lists an `opencode-go` provider; the snapshot
        // transform drops it, so the picker falls back to the single `default`
        // placeholder instead of offering ids nothing can dispatch.
        let registry = clawde_api::ModelRegistry::new();
        let models = models_for_provider_from_registry("opencode-go", &registry);
        assert_eq!(models.len(), 1, "expected the placeholder only: {models:?}");
        assert_eq!(models[0].id, "default");
    }

    // The picker list for a catalog-backed provider must be exactly the
    // read-only registry projection (release_date DESC, then id) — no provider
    // return value is allowed to become the displayed list. This is what makes
    // a fresh claude-opus point-release surface the moment the snapshot ships.
    #[test]
    fn picker_list_equals_registry_projection_for_catalog_providers() {
        let registry = clawde_api::ModelRegistry::new();

        // Catalog-backed providers skip live discovery; live ones do not.
        // Anthropic now discovers via GET /v1/models, so it's on the live side;
        // its sync projection below is still the pre-discovery/offline fallback.
        assert!(!provider_uses_catalog_projection("anthropic"));
        assert!(provider_uses_catalog_projection("openai"));
        assert!(provider_uses_catalog_projection("google"));
        assert!(!provider_uses_catalog_projection("ollama"));
        assert!(!provider_uses_catalog_projection("github-copilot"));

        for pid in ["anthropic", "openai"] {
            let picker_ids: Vec<String> = models_for_provider_from_registry(pid, &registry)
                .iter()
                .map(|m| m.id.clone())
                .collect();

            let mut proj = registry.list_visible_by_provider(pid);
            proj.sort_by(|a, b| {
                let rd_a = a.release_date.as_deref().unwrap_or("");
                let rd_b = b.release_date.as_deref().unwrap_or("");
                rd_b.cmp(rd_a).then_with(|| (*a.info.id).cmp(&*b.info.id))
            });
            let proj_ids: Vec<String> = proj.iter().map(|e| e.info.id.to_string()).collect();

            assert_eq!(
                picker_ids, proj_ids,
                "{pid} picker must equal catalog projection"
            );
        }

        // Headline: the newest Opus is in the projected anthropic list.
        let anthropic_ids: Vec<String> = models_for_provider_from_registry("anthropic", &registry)
            .iter()
            .map(|m| m.id.clone())
            .collect();
        assert!(
            anthropic_ids.iter().any(|id| id == "claude-opus-4-8"),
            "claude-opus-4-8 must appear in the projected list"
        );
    }

    // Codex login lands on the "openai-codex" provider id (the /connect alias).
    // Both that alias and the canonical "codex" must yield the curated Codex
    // catalog — never the empty-registry "default" placeholder.
    #[test]
    fn models_for_provider_codex_aliases() {
        let registry = clawde_api::ModelRegistry::new();
        for pid in ["codex", "openai-codex"] {
            let models = models_for_provider_from_registry(pid, &registry);
            assert!(!models.is_empty(), "{pid} must yield Codex models");
            assert_ne!(
                models[0].id, "default",
                "{pid} must not fall back to default"
            );

            let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
            // Opencode's exact allow-list (from the current snapshot).
            assert!(ids.contains(&"gpt-5.5"), "{pid} must list gpt-5.5: {ids:?}");
            assert!(ids.contains(&"gpt-5.4"), "{pid} must list gpt-5.4: {ids:?}");
            assert!(
                ids.contains(&"gpt-5.4-mini"),
                "{pid} must list gpt-5.4-mini: {ids:?}"
            );
            // gpt-5.5 is the newest -> sorts first -> is the default highlight.
            assert_eq!(
                models[0].id, "gpt-5.5",
                "{pid} newest model should sort first"
            );
            // Legacy / disallowed models must be gone.
            for legacy in [
                "gpt-5.5-pro",
                "gpt-5.2-codex",
                "gpt-5.1-codex",
                "gpt-5.4-nano",
                "gpt-5",
            ] {
                assert!(
                    !ids.contains(&legacy),
                    "{pid} must not list {legacy}: {ids:?}"
                );
            }
        }
    }

    // default_model_for_provider must pin a real Codex flagship (not
    // "<id>/default") for both id spellings, preserving the caller's prefix.
    #[test]
    fn default_model_for_provider_codex_aliases() {
        let registry = clawde_api::ModelRegistry::new();
        for pid in ["codex", "openai-codex"] {
            let m = default_model_for_provider(pid, &registry);
            assert_eq!(
                m,
                format!("{}/{}", pid, clawde_core::codex_oauth::DEFAULT_CODEX_MODEL),
                "{pid} default must pin the curated flagship Codex model"
            );
            assert!(
                !m.ends_with("/default"),
                "{pid} must not fall back to /default"
            );
        }
    }

    #[test]
    fn models_for_provider_unknown_returns_default() {
        let registry = clawde_api::ModelRegistry::new();
        let models = models_for_provider_from_registry("some-unknown-provider", &registry);
        assert!(!models.is_empty());
        assert_eq!(models[0].id, "default");
    }

    // 17. default_model_for_provider returns prefixed models for non-anthropic.
    #[test]
    fn default_model_for_provider_openai() {
        let registry = clawde_api::ModelRegistry::new();
        let m = default_model_for_provider("openai", &registry);
        assert!(
            m.starts_with("openai/"),
            "openai default must be prefixed: {m}"
        );
    }

    #[test]
    fn default_model_for_provider_anthropic_bare() {
        // Anthropic models are bare (no prefix) for backwards compat.
        let registry = clawde_api::ModelRegistry::new();
        let m = default_model_for_provider("anthropic", &registry);
        assert!(!m.contains('/'), "anthropic default must be bare: {m}");
        assert!(
            m.starts_with("claude"),
            "anthropic default must be a claude variant: {m}"
        );
    }

    #[test]
    fn default_model_for_provider_unknown_falls_back() {
        let registry = clawde_api::ModelRegistry::new();
        assert_eq!(
            default_model_for_provider("some-self-hosted-thing", &registry),
            "some-self-hosted-thing/default"
        );
    }

    // 18. set_models replaces the model list.
    #[test]
    fn set_models_replaces_list() {
        let registry = clawde_api::ModelRegistry::new();
        let mut p = ModelPickerState::new();
        let openai_models = models_for_provider_from_registry("openai", &registry);
        p.set_models(openai_models);
        let ids: Vec<&str> = p.models.iter().map(|m| m.id.as_str()).collect();
        assert!(!ids.iter().any(|id| id.contains("claude")));
    }

    // 19. merge_models is additive: it keeps the catalog projection (including
    //     its richer metadata) for ids present in both, and appends only live
    //     ids not already listed. Mirrors copilot models.ts merge-by-id.
    #[test]
    fn merge_models_is_additive_and_keeps_catalog_metadata() {
        let mut p = ModelPickerState::new();
        p.set_models(sample_models()); // catalog projection: opus/sonnet/haiku

        let live = vec![
            // Overlaps an existing catalog id but with poorer metadata —
            // the catalog row must win (no overwrite).
            ModelEntry {
                id: "claude-opus-4-6".to_string(),
                display_name: "LIVE OVERWRITE".to_string(),
                description: "live desc".to_string(),
                is_current: false,
                reasoning: true,
                capabilities: Vec::new(),
                specialty: None,
                usage: String::new(),
            },
            // A brand-new live id absent from the catalog — must be appended.
            ModelEntry {
                id: "gpt-5.5-live".to_string(),
                display_name: "GPT-5.5 (live)".to_string(),
                description: "live only".to_string(),
                is_current: false,
                reasoning: false,
                capabilities: Vec::new(),
                specialty: None,
                usage: String::new(),
            },
        ];
        p.merge_models(live);

        let opus = p
            .models
            .iter()
            .find(|m| m.id == "claude-opus-4-6")
            .expect("catalog opus retained");
        assert_eq!(
            opus.display_name, "Claude Opus 4.6",
            "catalog metadata must be kept for shared ids (no live overwrite)"
        );
        assert!(
            p.models.iter().any(|m| m.id == "gpt-5.5-live"),
            "new live id must be appended"
        );
        assert!(
            p.models
                .iter()
                .filter(|m| m.id == "claude-opus-4-6")
                .count()
                == 1,
            "no duplicate for a shared id"
        );
        // All three original catalog ids are still present.
        for id in ["claude-opus-4-6", "claude-sonnet-4-6", "claude-haiku-4-5"] {
            assert!(p.models.iter().any(|m| m.id == id), "catalog id {id} kept");
        }
    }

    // 20. An empty live result never wipes the catalog projection.
    #[test]
    fn merge_models_empty_keeps_catalog() {
        let mut p = ModelPickerState::new();
        p.set_models(sample_models());
        p.merge_models(Vec::new());
        assert_eq!(
            p.models.len(),
            3,
            "empty live merge must not clear the list"
        );
        assert!(!p.loading_models);
    }

    // 21. A non-empty live result clears the synthetic "no catalog" placeholder.
    #[test]
    fn merge_models_clears_placeholder() {
        let mut p = ModelPickerState::new();
        p.set_models(vec![model_entry(
            "default",
            "Default model",
            "no catalog entry for this provider",
        )]);
        p.merge_models(vec![ModelEntry {
            id: "llama3.3".to_string(),
            display_name: "Llama 3.3".to_string(),
            description: "local".to_string(),
            is_current: false,
            reasoning: false,
            capabilities: Vec::new(),
            specialty: None,
            usage: String::new(),
        }]);
        assert!(
            !p.models.iter().any(|m| m.id == "default"),
            "placeholder must be dropped once a real list arrives"
        );
        assert!(p.models.iter().any(|m| m.id == "llama3.3"));
    }

    // 22. The four providers whose hardcoded discover_models() was removed now
    //     project from the catalog (no live fetch that could clobber it).
    #[test]
    fn hardcoded_list_providers_use_catalog_projection() {
        for pid in ["azure", "amazon-bedrock", "minimax", "cline"] {
            assert!(
                provider_uses_catalog_projection(pid),
                "{pid} must project from the catalog after its hardcoded list was removed"
            );
        }
        // Live/curated providers must NOT be treated as catalog projections.
        // Anthropic joined this group: it discovers via GET /v1/models.
        for pid in ["anthropic", "ollama", "github-copilot", "codex", "free"] {
            assert!(
                !provider_uses_catalog_projection(pid),
                "{pid} must keep its live/curated discovery"
            );
        }
    }

    // 22. free_provider_models populates capabilities from the registry.
    //     Upstreams whose default_model exists in the bundled models.dev
    //     snapshot should get full capability metadata; all others get at
    //     minimum the "tools" fallback since every FREE_CATALOG entry has
    //     tool_calling: true.
    #[test]
    fn free_provider_models_has_capabilities() {
        let models = free_provider_models();
        // First entry is "free/auto" which has no capabilities.
        assert!(models[0].id == "free/auto");
        assert!(models[0].capabilities.is_empty());
        // Named routing presets follow Auto and carry no model capabilities.
        assert_eq!(
            models[1..4]
                .iter()
                .map(|m| m.id.as_str())
                .collect::<Vec<_>>(),
            vec!["free/fast", "free/quality", "free/spread"]
        );
        assert!(models[1..4].iter().all(|m| m.capabilities.is_empty()));

        // Every model/family entry should at least have "tools" capability.
        let upstream_entries: Vec<&ModelEntry> = models
            .iter()
            .filter(|m| m.id != "free/auto" && !is_free_preset_id(&m.id))
            .collect();
        assert!(!upstream_entries.is_empty(), "must have upstream entries");

        for entry in &upstream_entries {
            assert!(
                entry.capabilities.contains(&"tools".to_string()),
                "upstream '{}' must have 'tools' capability (tool_calling: true)",
                entry.id
            );
        }

        // Family entries must not carry a "pick provider" suffix, and their
        // display name should be the short family slug (matching the id
        // suffix) rather than a full dated model id — the description carries
        // the hosts.
        for entry in &upstream_entries {
            if entry.id.starts_with("free/family/") {
                let slug = entry.id.strip_prefix("free/family/").unwrap();
                assert!(
                    !entry.display_name.contains("pick provider"),
                    "family '{}' display name should not say 'pick provider'",
                    entry.id
                );
                assert_eq!(
                    entry.display_name, slug,
                    "family '{}' display name should be the short slug",
                    entry.id
                );
            }
        }

        // Every upstream (including Google/gemini-2.5-flash) has at minimum
        // the "tools" fallback since all FREE_CATALOG entries have tool_calling: true.
        let google = upstream_entries
            .iter()
            .find(|m| m.id.starts_with("google/"));
        if let Some(google_entry) = google {
            assert!(
                google_entry.capabilities.contains(&"tools".to_string()),
                "Google upstream must have at least 'tools' capability"
            );
        }
    }

    #[test]
    fn free_provider_models_show_privacy_policy() {
        let models = free_provider_models();
        let groq = models
            .iter()
            .find(|m| m.id.starts_with("groq/"))
            .expect("groq pin entry");
        assert!(
            groq.description.contains("privacy: no-training"),
            "{}",
            groq.description
        );
        let nvidia = models
            .iter()
            .find(|m| m.id.starts_with("nvidia/"))
            .expect("nvidia pin entry");
        assert!(
            nvidia.description.contains("privacy: free-tier-trains"),
            "{}",
            nvidia.description
        );
        for family in models.iter().filter(|m| m.id.starts_with("free/family/")) {
            assert!(
                family.description.contains("privacy: "),
                "family '{}' must show its hosts' privacy policy: {}",
                family.id,
                family.description
            );
        }
    }

    // ── Task-based family sorting ──

    // next()/prev() walk the FULL cycle without repeating or skipping.
    #[test]
    fn free_task_cycles_through_all_modes() {
        let mut seen = Vec::new();
        let mut t = FreeTask::All;
        for _ in 0..FreeTask::ALL.len() {
            seen.push(t);
            t = t.next();
        }
        assert_eq!(
            seen.len(),
            FreeTask::ALL.len(),
            "cycling must visit every mode exactly once"
        );
        seen.dedup();
        assert_eq!(seen.len(), FreeTask::ALL.len(), "no duplicate modes");
        assert_eq!(t, FreeTask::All, "full cycle wraps back to All");
        assert_eq!(
            FreeTask::All.prev(),
            *FreeTask::ALL.last().unwrap(),
            "prev from All wraps to the last mode"
        );
        assert_eq!(FreeTask::All.next(), FreeTask::Coding);
        assert_eq!(FreeTask::Coding.prev(), FreeTask::All);
    }

    // Coding task floats coding-specialised families to the top while
    // keeping free/auto pinned first and provider pins in catalog order.
    #[test]
    fn task_sort_floats_coding_families() {
        let mut p = ModelPickerState::new();
        p.set_models(free_provider_models());
        p.task_sort = FreeTask::Coding;
        let filtered = p.filtered_models();

        // free/auto stays pinned at the top.
        assert_eq!(filtered[0].id, "free/auto");

        // The first family row must be a coding-specialised model.
        let first_family = filtered
            .iter()
            .skip(1)
            .find(|m| m.id.starts_with("free/family/"))
            .expect("at least one family row");
        let spec = first_family.specialty.unwrap_or("").to_lowercase();
        assert!(
            spec.contains("coding"),
            "first family under Coding sort should be a coding model, got '{}'",
            spec
        );

        // Every coding-specialised family precedes every non-coding family.
        let mut seen_non_coding = false;
        let mut coding_seen_after = false;
        for m in filtered.iter().skip(1) {
            if !m.id.starts_with("free/family/") {
                continue;
            }
            let s = m.specialty.unwrap_or("").to_lowercase();
            if s.contains("coding") {
                if seen_non_coding {
                    coding_seen_after = true;
                }
            } else {
                seen_non_coding = true;
            }
        }
        assert!(
            !coding_seen_after,
            "a coding family must never appear after a non-coding family"
        );
    }

    // Provider pins keep catalog order regardless of the task sort.
    #[test]
    fn task_sort_preserves_pin_order() {
        let mut p = ModelPickerState::new();
        p.set_models(free_provider_models());
        let original_ids: Vec<String> = p.models.iter().map(|m| m.id.clone()).collect();
        p.task_sort = FreeTask::Reasoning;
        let filtered = p.filtered_models();
        // free_provider_models() emits `free/auto` + routing presets +
        // `free/family/*` + `<upstream>/<model>` pins, so both exclusion
        // predicates below pick out exactly the pin rows (and nothing else).
        let original_pins: Vec<&str> = original_ids
            .iter()
            .map(|s| s.as_str())
            .filter(|id| !id.starts_with("free/"))
            .collect();
        let filtered_pins: Vec<&str> = filtered
            .iter()
            .map(|m| m.id.as_str())
            .filter(|id| {
                !id.starts_with("free/family/") && !is_free_preset_id(id) && *id != "free/auto"
            })
            .collect();
        // Auto and the presets stay pinned at the top in their original order.
        let head: Vec<&str> = filtered.iter().take(4).map(|m| m.id.as_str()).collect();
        assert_eq!(
            head,
            vec!["free/auto", "free/fast", "free/quality", "free/spread"],
            "presets stay pinned ahead of task-sorted families"
        );
        assert_eq!(
            filtered_pins, original_pins,
            "provider pins must keep catalog order under task sort"
        );
    }

    // Task cycling keeps the currently highlighted model selected (anchored).
    #[test]
    fn task_cycle_anchors_selection() {
        let mut p = ModelPickerState::new();
        p.set_models(free_provider_models());
        // Select the first pin row (provider pin, stable across reorders).
        p.selected_idx = p
            .models
            .iter()
            .position(|m| m.id.starts_with("free/family/"))
            .unwrap_or(0);
        let anchor_id = p.filtered_models()[p.selected_idx].id.clone();
        p.task_next();
        assert_eq!(
            p.filtered_models()[p.selected_idx].id,
            anchor_id,
            "task cycle must keep the selected model highlighted"
        );
        p.task_next();
        assert_eq!(
            p.filtered_models()[p.selected_idx].id,
            anchor_id,
            "repeated task cycles must keep anchoring"
        );
    }

    // Non-free pickers (anthropic, openai, …) are untouched by task sort.
    #[test]
    fn task_sort_ignores_provider_pickers() {
        let mut p = make_picker(); // sample_models() — claude/openai ids
        p.task_sort = FreeTask::Coding;
        let original: Vec<String> = p.models.iter().map(|m| m.id.clone()).collect();
        let filtered: Vec<&str> = p.filtered_models().iter().map(|m| m.id.as_str()).collect();
        assert_eq!(filtered, original, "provider pickers must not be reordered");
    }

    // 1-based number slots map to tasks in cycle order (1 = All, 2 = Coding…).
    #[test]
    fn task_jump_maps_slots_in_order() {
        for (slot, expected) in FreeTask::ALL.iter().enumerate() {
            assert_eq!(
                ModelPickerState::task_for_slot(slot + 1),
                *expected,
                "slot {} should map to {:?}",
                slot + 1,
                expected
            );
        }
        // Out-of-range clamps to All.
        assert_eq!(ModelPickerState::task_for_slot(0), FreeTask::All);
        assert_eq!(ModelPickerState::task_for_slot(99), FreeTask::All);
    }

    // from_label round-trips persisted labels and tolerates junk.
    #[test]
    fn task_from_label_roundtrip() {
        for task in FreeTask::ALL {
            assert_eq!(
                FreeTask::from_label(task.label()),
                task,
                "label '{}' must round-trip",
                task.label()
            );
        }
        assert_eq!(FreeTask::from_label(""), FreeTask::All);
        assert_eq!(FreeTask::from_label("nonsense"), FreeTask::All);
        assert_eq!(FreeTask::from_label("CODING"), FreeTask::All); // case-sensitive
                                                                   // Alias-tolerant so a lane persisted by the command layer under an
                                                                   // older spelling still restores.
        assert_eq!(FreeTask::from_label("long-context"), FreeTask::Context);
        assert_eq!(FreeTask::from_label("ctx"), FreeTask::Context);
        assert_eq!(FreeTask::from_label("context"), FreeTask::Context);
    }

    // from_arg accepts the labels, the picker legend, and the CLI spelling,
    // and reports unknown values so callers can error instead of silently
    // falling back to All.
    #[test]
    fn task_from_arg_accepts_every_surface_spelling() {
        for task in FreeTask::ALL {
            assert_eq!(FreeTask::from_arg(task.label()), Some(task));
        }
        assert_eq!(FreeTask::from_arg("code"), Some(FreeTask::Coding));
        assert_eq!(FreeTask::from_arg("reason"), Some(FreeTask::Reasoning));
        assert_eq!(FreeTask::from_arg("multi"), Some(FreeTask::Multimodal));
        assert_eq!(FreeTask::from_arg("ctx"), Some(FreeTask::Context));
        assert_eq!(FreeTask::from_arg("long-context"), Some(FreeTask::Context));
        assert_eq!(FreeTask::from_arg("context"), Some(FreeTask::Context));
        assert_eq!(FreeTask::from_arg("nonsense"), None);
        assert_eq!(FreeTask::from_arg(""), None);
    }

    // task_jump anchors the highlighted model just like task_next/task_prev.
    #[test]
    fn task_jump_anchors_selection() {
        let mut p = ModelPickerState::new();
        p.set_models(free_provider_models());
        p.selected_idx = p
            .models
            .iter()
            .position(|m| m.id.starts_with("free/family/"))
            .unwrap_or(0);
        let anchor_id = p.filtered_models()[p.selected_idx].id.clone();
        p.task_jump(4); // Creative
        assert_eq!(p.task_sort, FreeTask::Creative);
        assert_eq!(
            p.filtered_models()[p.selected_idx].id,
            anchor_id,
            "task_jump must keep the selected model highlighted"
        );
    }

    // ---- cline_provider_models -----------------------------------------

    #[test]
    fn cline_provider_models_returns_non_empty_list() {
        let models = models_for_provider_from_registry("cline", &clawde_api::ModelRegistry::new());
        assert!(
            !models.is_empty(),
            "cline picker must have at least one model"
        );
    }

    #[test]
    fn cline_provider_models_first_is_primary() {
        let models = models_for_provider_from_registry("cline", &clawde_api::ModelRegistry::new());
        let first = &models[0];
        // The primary model must be in provider/model format with a slash.
        assert!(
            first.id.contains('/'),
            "primary Cline model must be in provider/model format, got '{}'",
            first.id
        );
    }

    #[test]
    fn cline_provider_models_all_have_provider_prefix() {
        let models = models_for_provider_from_registry("cline", &clawde_api::ModelRegistry::new());
        for m in &models {
            assert!(
                m.id.contains('/'),
                "Cline model '{}' must be in provider/model format",
                m.id
            );
        }
    }

    #[test]
    fn cline_provider_models_has_registry_enriched_entries() {
        let models = models_for_provider_from_registry("cline", &clawde_api::ModelRegistry::new());
        // Without a Cline API key the live discovery fails, so we get the
        // fallback: deepseek/deepseek-v4-flash with at least the "tools" tag.
        for m in &models {
            assert!(
                !m.capabilities.is_empty(),
                "Cline model '{}' must have capabilities (registry or fallback)",
                m.id
            );
            // Verify the display name isn't empty or bare — cline_model_entry
            // derives a name from the model slug when the registry misses.
            assert!(
                !m.display_name.is_empty(),
                "Cline model '{}' must have a display name",
                m.id
            );
        }
    }

    #[test]
    fn cline_provider_models_no_duplicate_entries() {
        let models = models_for_provider_from_registry("cline", &clawde_api::ModelRegistry::new());
        // No model id should appear more than once.
        let mut seen = std::collections::HashSet::new();
        for m in &models {
            assert!(
                seen.insert(&m.id),
                "Cline model '{}' appears more than once",
                m.id
            );
        }
    }

    #[test]
    fn cline_default_model_is_prefixed() {
        let registry = clawde_api::ModelRegistry::new();
        let default = default_model_for_provider("cline", &registry);
        assert!(
            default.starts_with("cline/"),
            "Cline default model must be prefixed: '{}'",
            default
        );
        assert!(
            default.contains('/'),
            "Cline default must have a slash (provider/model): '{}'",
            default
        );
    }

    #[test]
    fn cline_is_catalog_projection() {
        assert!(
            provider_uses_catalog_projection("cline"),
            "cline must be in catalog projection to avoid pointless background fetch"
        );
    }
}
