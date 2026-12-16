// providers/free/catalog.rs — Free-mode upstream catalog.
//
// The ordered list of free-tier providers stacked behind the synthetic
// `free/auto` model, plus the small helpers that look entries up and stash
// the most recently built model defaults for the TUI.

use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};

/// One locally declared quota window. These values are used only when a
/// provider does not expose usable response headers; unknown limits remain
/// unestimated rather than being guessed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalQuotaWindow {
    pub limit: u64,
    pub window_secs: u64,
}

/// Explicit local quota metadata for an upstream. Request and token windows
/// are independent because providers commonly use different reset periods.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalQuota {
    pub requests: Option<LocalQuotaWindow>,
    pub tokens: Option<LocalQuotaWindow>,
}

impl LocalQuota {
    pub const fn requests(limit: u64, window_secs: u64) -> Self {
        Self {
            requests: Some(LocalQuotaWindow { limit, window_secs }),
            tokens: None,
        }
    }

    pub const fn windows(
        requests: Option<LocalQuotaWindow>,
        tokens: Option<LocalQuotaWindow>,
    ) -> Self {
        Self { requests, tokens }
    }
}

/// Return only limits that are explicit enough to support conservative local
/// accounting. Ranges, provider-specific units, and unverified limits stay
/// out of this estimator.
pub(crate) fn local_quota_for(id: &str) -> Option<LocalQuota> {
    match id {
        // Catalog usage hint: 1K requests/day.
        "groq" => Some(LocalQuota::requests(1_000, 24 * 60 * 60)),
        // Profile metadata: 5 RPM and 30K TPM.
        "cerebras" => Some(LocalQuota::windows(
            Some(LocalQuotaWindow {
                limit: 5,
                window_secs: 60,
            }),
            Some(LocalQuotaWindow {
                limit: 30_000,
                window_secs: 60,
            }),
        )),
        // Poolside free tier: 200 requests/hour.
        "poolside" => Some(LocalQuota::requests(200, 60 * 60)),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Privacy metadata
// ---------------------------------------------------------------------------

/// How an upstream's free API tier handles prompts and responses for model
/// training. Each catalog row names its official source and the date the
/// policy was checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DataTrainingPolicy {
    /// The provider states it does not train on API prompts or responses
    /// (normal safety, abuse and troubleshooting exceptions may apply).
    NoTraining,
    /// Prompts or responses on the free tier may be used to train or improve
    /// models.
    FreeTierTrains,
    /// Whether training happens depends on an account or provider setting,
    /// so it is not guaranteed to be off by default.
    Configurable,
    /// Runs locally; prompts never leave the machine.
    Local,
}

impl DataTrainingPolicy {
    /// Canonical wire and display token.
    pub fn as_str(self) -> &'static str {
        match self {
            DataTrainingPolicy::NoTraining => "no-training",
            DataTrainingPolicy::FreeTierTrains => "free-tier-trains",
            DataTrainingPolicy::Configurable => "configurable",
            DataTrainingPolicy::Local => "local",
        }
    }

    /// Whether the upstream satisfies the strict `no-training` filter.
    pub fn allows_no_training(self) -> bool {
        matches!(
            self,
            DataTrainingPolicy::NoTraining | DataTrainingPolicy::Local
        )
    }
}

// ---------------------------------------------------------------------------
// Catalog
// ---------------------------------------------------------------------------

/// One upstream provider in the free-mode chain.
///
/// `id` is the canonical clawde `ProviderId` string — the auth store key the
/// dialog writes to, and the prefix the user types for `<id>/<model>` pinning.
#[derive(Debug, Clone, Copy)]
pub struct FreeUpstream {
    pub id: &'static str,
    pub title: &'static str,
    pub key_url: &'static str,
    pub default_model: &'static str,
    /// Grouping key for "model-first" routing: upstreams hosting the same
    /// model family share a slug (e.g. "gpt-oss-120b" covers NVIDIA, Cerebras
    /// and Groq). Selecting `free/family/<slug>` in the picker
    /// round-robins across every hosting upstream in catalog order.
    pub model_family: &'static str,
    pub note: &'static str,
    /// Whether the default model supports function/tool calling.
    pub tool_calling: bool,
    /// Whether the upstream's models accept image input. Image-bearing
    /// requests skip non-vision upstreams at plan-build time so a text-only
    /// provider's 400 InvalidRequest can't hard-fail the whole request
    /// (audit spec §8.4 "capability match").
    pub vision: bool,
    /// Whether the upstream's default model supports thinking/reasoning mode.
    /// Requests with thinking enabled skip non-thinking upstreams at
    /// plan-build time so the provider doesn't silently drop thinking blocks
    /// (most providers drop them, a few reject the request).
    pub thinking: bool,
    /// Hard cap on `max_tokens` for this upstream's default model.
    /// When set, requests are silently clamped to this value.
    pub max_tokens_cap: Option<u32>,
    /// Input context window (tokens) of the upstream's default model.
    /// Requests whose estimated size exceeds this are skipped at plan-build
    /// time (audit spec §8.4 "capability match"), and `discover_models()`
    /// reports it so the picker reflects the real cap.
    pub context_window: u32,
    /// Secondary model IDs tried right after the primary on the SAME
    /// upstream, before the chain moves to the next provider. Lets a slow or
    /// capacity-starved primary (e.g. NVIDIA's 70B routinely exceeding the
    /// 30s upstream timeout) fall back to a smaller model on the same key.
    pub fallback_models: &'static [&'static str],
    /// Short hint for the free model picker — a 1-3 word tag describing what
    /// this model family is best at ("best overall", "coding specialist",
    /// "fast", "multimodal", …). Displayed as a badge in the picker row.
    pub specialty: &'static str,
    /// Standardised free-tier usage hint ("1K req/day", "10K neurons/day",
    /// "OAuth", "2 keys", …). Replaces the repetitive "$0.00 per M" so the
    /// user knows at a glance how much quota each upstream actually has.
    pub usage: &'static str,
    /// Whether this upstream's free tier is a *quick-task lane*: a preview or
    /// small-request-window tier that answers a short turn fine but tends to
    /// run dry partway through a long agentic run. The Katban attempts ladder
    /// (`katban::runner::ladder_pins`) fills its rungs with ordinary upstreams
    /// first and these after them, so a card's lead rung is a model suited to
    /// multi-turn work. They are demoted, never dropped — a keyed set of only
    /// these still runs. Catalog order still decides the `free/auto` chain;
    /// this only orders ladder rungs.
    pub quick_task_lane: bool,
    /// Training/privacy policy of this upstream's free API tier.
    pub training_policy: DataTrainingPolicy,
    /// Official terms, privacy or data-use page the policy was checked
    /// against.
    pub privacy_source: &'static str,
    /// Date the policy was checked, ISO `YYYY-MM-DD`.
    pub privacy_verified: &'static str,
}

/// Ordered priority of providers we stack into Free mode. Order matters —
/// `free/auto` tries each in turn, so put the highest-quality, most reliable
/// tiers first. Only providers with a dated free tier belong here; credit-only
/// offers and card-gated trials stay out.
pub const FREE_CATALOG: &[FreeUpstream] = &[
    // Tier 0: GPT-4o-class models (the crown jewel)
    FreeUpstream {
        id: "github-copilot",
        title: "GitHub Copilot",
        key_url: "github.com/settings/tokens",
        // Unresolved as of 2026-10-21: models.dev no longer lists any
        // `gpt-4o` for Copilot (its current rows start at the gpt-5/6 and
        // claude-4.5+ families), while this pin comes from Clawde's own
        // Copilot-Free probe (see `CopilotProvider::hardcoded_models`,
        // 2026-08-02). Copilot's list is account-scoped and
        // `CopilotProvider::discover_models` filters `policy.state ==
        // "disabled"`, which models.dev cannot see, so the two sources are not
        // directly comparable. Do not swap this id for a models.dev row on
        // guesswork: re-probe `/models` with a Copilot Free token and pick from
        // the entries that are not disabled there.
        default_model: "gpt-4o-2024-11-20",
        model_family: "gpt-4o",
        note: "GPT-4o (16K ctx) — free OAuth via /connect",
        tool_calling: true,
        vision: true,
        thinking: true,
        max_tokens_cap: Some(16_384),
        context_window: 16_384,
        fallback_models: &["gpt-4o-2024-08-06"],
        specialty: "best overall",
        usage: "OAuth · 16K",
        quick_task_lane: false,
        // Free/Pro interactions may train models unless the user opts out in
        // GitHub Copilot settings.
        training_policy: DataTrainingPolicy::Configurable,
        privacy_source:
            "https://docs.github.com/en/copilot/how-tos/manage-your-account/manage-policies",
        privacy_verified: "2026-12-15",
    },
    // Tier 1: Best-quality open-weight models
    FreeUpstream {
        id: "poolside",
        title: "Poolside",
        key_url: "poolside.ai",
        default_model: "poolside/laguna-s-2.1",
        model_family: "laguna-s-2.1",
        note: "Laguna S 2.1 (118B MoE, 256K ctx) — free in Preview",
        tool_calling: true,
        vision: false,
        thinking: false,
        max_tokens_cap: Some(8_192),
        context_window: 262_144,
        fallback_models: &[],
        specialty: "coding specialist",
        usage: "free preview · 256K",
        // Measured on a live board (2026-10-13): every card's lead rung landed
        // on poolside and every one of them died on the chain-level
        // `free-mode upstreams exhausted`, so the ladder spent its first rung
        // discovering the 200-requests/hour preview was throttled. It is still
        // a strong coding model and a fine later rung.
        quick_task_lane: true,
        // Terms of Use §4: content may train models unless the user opts out.
        training_policy: DataTrainingPolicy::Configurable,
        privacy_source: "https://poolside.ai/legal/eula",
        privacy_verified: "2026-12-15",
    },
    FreeUpstream {
        id: "nvidia",
        title: "NVIDIA NIM",
        key_url: "build.nvidia.com",
        // NVIDIA retired `openai/gpt-oss-120b` (HTTP 410, EOL 2026-09-03 —
        // verified by live probe); `openai/gpt-oss-20b` is also absent from
        // the active-project lists checked 2026-12-05/15. Lightning stays the
        // default; Nemotron 3 Ultra is the current free sibling on the same
        // key. Proxy-router lists Lightning at 256K context.
        default_model: "nvidia/nemotron-3.5-lightning-30b-a3b",
        model_family: "nemotron-lightning",
        note: "Nemotron 3.5 Lightning 30B — free endpoint (catalog PREVIEW)",
        tool_calling: true,
        vision: false,
        thinking: true,
        max_tokens_cap: Some(8_192),
        context_window: 262_144,
        specialty: "strong generalist",
        // NVIDIA publishes no per-model rate numbers for this endpoint and the
        // chat API returns no limit headers, so a request count here would be a
        // guess. "Free" is the only claim the catalog API actually backs.
        usage: "free endpoint",
        // The lightning worker is the fast lane and is routinely
        // capacity-starved (503 "ResourceExhausted" or 25-75s responses vs the
        // 30s upstream timeout). Fall back to a current same-key sibling
        // before giving up on NVIDIA entirely.
        fallback_models: &["nvidia/nemotron-3-ultra-550b-a55b"],
        quick_task_lane: false,
        // API Trial Terms §3.3: User Content and Generated Content may
        // improve NVIDIA products and services, including AI models.
        training_policy: DataTrainingPolicy::FreeTierTrains,
        privacy_source: "https://assets.ngc.nvidia.com/products/api-catalog/legal/NVIDIA%20API%20Trial%20Terms%20of%20Service.pdf",
        privacy_verified: "2026-12-15",
    },
    // Cerebras is intentionally absent: its free tier ended (freellm 2026-12-05,
    // freelm 2026-12-07; FreeRide documents a card-gated $5/30-day trial).
    // The provider stays as a paid/trial factory outside FREE_CATALOG.
    // Tier 2: Very good models (some currently rate-limited)
    FreeUpstream {
        id: "google",
        title: "Google Gemini",
        key_url: "aistudio.google.com/app/apikey",
        // Gemini 2.x is deprecated/404 for new free keys (2026-10-16/12-07
        // active-project checks). The free list now starts at 3.5 Flash-Lite,
        // which carries a 1M-token context window.
        default_model: "gemini-3.5-flash-lite",
        model_family: "gemini-3.5-flash-lite",
        note: "Gemini 3.5 Flash-Lite — free tier may train on prompts",
        tool_calling: true,
        vision: true,
        thinking: true,
        max_tokens_cap: Some(8_192),
        context_window: 1_048_576,
        fallback_models: &[],
        specialty: "multimodal",
        usage: "free tier · 1M",
        quick_task_lane: false,
        // Unpaid Gemini API terms: content is used to improve and develop
        // products and ML technologies; EEA/CH/UK users get paid-tier terms.
        training_policy: DataTrainingPolicy::FreeTierTrains,
        privacy_source: "https://ai.google.dev/gemini-api/terms",
        privacy_verified: "2026-12-15",
    },
    FreeUpstream {
        id: "cloudflare",
        title: "Cloudflare Workers AI",
        key_url: "dash.cloudflare.com",
        default_model: CLOUDFLARE_PROBE_MODEL,
        model_family: "gemma-4-26b",
        note: "Gemma 4 26B — 10K neurons/day; key format ACCOUNT_ID:API_TOKEN",
        tool_calling: true,
        vision: true,
        thinking: true,
        max_tokens_cap: Some(8_192),
        context_window: 262_144,
        fallback_models: &[],
        specialty: "coding",
        usage: "10K/day · 8K",
        quick_task_lane: false,
        // Workers AI data usage: Cloudflare does not use Customer Content
        // processed by Workers AI to train AI models.
        training_policy: DataTrainingPolicy::NoTraining,
        privacy_source: "https://developers.cloudflare.com/workers-ai/platform/data-usage/",
        privacy_verified: "2026-12-15",
    },
    FreeUpstream {
        id: "groq",
        title: "Groq",
        key_url: "console.groq.com/keys",
        default_model: "openai/gpt-oss-120b",
        model_family: "gpt-oss-120b",
        note: "GPT-OSS 120B · Qwen3.8 27B (vision) — 1K req/day",
        tool_calling: true,
        vision: false,
        thinking: true,
        specialty: "large context",
        usage: "1K req/day",
        // The groq() factory's own quirks clamp max_tokens to 512 and total
        // to 8.5K (free-tier TPM budget); leave the catalog cap unset so the
        // provider's authoritative tuning is the only clamp applied.
        max_tokens_cap: None,
        context_window: 128_000,
        fallback_models: &[],
        // AGENTS.md's own judgement: "fast but token-capped … a quick-task
        // lane, not a daily driver". A card run is the daily-driver case.
        quick_task_lane: true,
        // Services Agreement §4.2: Inputs and Outputs are not used to train
        // or fine-tune models without explicit permission.
        training_policy: DataTrainingPolicy::NoTraining,
        privacy_source: "https://console.groq.com/docs/legal/services-agreement",
        privacy_verified: "2026-12-15",
    },
    // Tier 3: Decent fallbacks
    FreeUpstream {
        id: "cline",
        title: "Cline",
        key_url: "app.cline.bot/settings",
        // Verified 2026-09-27. The old `deepseek/deepseek-v4-flash` id returned
        // HTTP 500 "empty response content" — it authenticated and generated
        // nothing. The real free models are the `cline-free/`-prefixed ids from
        // the recommended-models `free` array, and they work at zero credit
        // balance as long as the request carries `X-CLIENT-TYPE: cline-sdk`
        // (sent in production). Each has its own daily cap, so a cap on one
        // leaves the others usable.
        //
        // Re-checked 2026-10-21 with 1-token chat probes against the live
        // endpoint: `cline-free/longcat-2.0` (the free-array head that day) and
        // the previous `cline-free/deepseek-v4.1-flash` both answer 404
        // `model not found`, `cline-free/nemotron-3.5-super-vl` and
        // `nvidia/nemotron-3.5-lightning-free` answer 500 `empty response
        // content`, and the unprefixed `deepseek/deepseek-v4-flash` is a paid
        // id (402 insufficient_credits). `cline-free/minimax-m3.1-flash` and
        // `cline-free/solar-mini4` are the two that actually answered. The
        // pool rotates, so re-probe before trusting any id here.
        default_model: "cline-free/minimax-m3.1-flash",
        model_family: "minimax-m3.1-flash",
        note: "live free-model API — per-model daily caps, auto-discovers at startup",
        tool_calling: true,
        vision: false,
        thinking: true,
        max_tokens_cap: Some(8_192),
        context_window: 128_000,
        fallback_models: &[],
        specialty: "fast",
        usage: "auto-pick · 8K",
        quick_task_lane: false,
        // Free-model docs: free usage may be used to help improve model
        // performance and quality.
        training_policy: DataTrainingPolicy::FreeTierTrains,
        privacy_source: "https://docs.cline.bot/getting-started/free-models",
        privacy_verified: "2026-12-15",
    },
    // OpenCode Zen is intentionally absent: Console admits its free (`-free`)
    // models only to the OpenCode client, so every dispatch from here answered
    // `FreeTierError`. It is a Console harness provider with a paid `oc_sk_`
    // key; see `providers/openai_compat_providers.rs`.
    FreeUpstream {
        id: "zai",
        title: "Z.AI",
        key_url: "z.ai/manage-apikey/apikey-list",
        // GLM-4.7 is paid ($0.60/$2.20 per 1M); the actually-free models are
        // GLM-4.7-Flash / GLM-4.5-Flash / GLM-4.6V-Flash (docs.z.ai pricing,
        // re-checked against 2026-10/12 project lists). GLM-5 is paid.
        default_model: "glm-4.7-flash",
        model_family: "glm-4.7-flash",
        note: "GLM-4.7-Flash (free) · GLM-4.5-Flash · GLM-4.6V-Flash (vision)",
        tool_calling: true,
        vision: false,
        thinking: true,
        max_tokens_cap: Some(8_192),
        context_window: 200_000,
        fallback_models: &[],
        specialty: "reasoning",
        usage: "free · 8K",
        quick_task_lane: false,
        // Terms of Use (API Services are Business Services): no training on
        // User Content except safety, abuse and troubleshooting exceptions.
        training_policy: DataTrainingPolicy::NoTraining,
        privacy_source: "https://docs.z.ai/legal-agreement/terms-of-use",
        privacy_verified: "2026-12-15",
    },
    // Tier 4: Free-model router with a low per-day quota
    FreeUpstream {
        id: "openrouter",
        title: "OpenRouter",
        key_url: "openrouter.ai/keys",
        default_model: "openrouter/free",
        model_family: "openrouter-free",
        note: "free models — 20 RPM, 50 req/day (1K/day after a one-time $10 credit purchase)",
        tool_calling: true,
        vision: false,
        thinking: false,
        max_tokens_cap: None,
        context_window: 128_000,
        fallback_models: &[],
        specialty: "variety pack",
        usage: "free · 50 req/day",
        quick_task_lane: false,
        // Free endpoints may train on prompts; account privacy settings let
        // the user opt out of training or restrict requests to ZDR providers.
        training_policy: DataTrainingPolicy::Configurable,
        privacy_source: "https://openrouter.ai/docs/guides/privacy/provider-logging",
        privacy_verified: "2026-12-15",
    },
];

/// Look up a catalog entry by its `id`.
pub fn catalog_entry(id: &str) -> Option<&'static FreeUpstream> {
    FREE_CATALOG.iter().find(|e| e.id == id)
}

impl FreeUpstream {
    /// Whether this upstream can serve an image-bearing request.
    ///
    /// True when the default model takes images, or when a sibling model on the
    /// same key does ([`vision_model_for`]). The catalog's `vision` flag alone
    /// is a statement about the *default* model, so an upstream whose free tier
    /// also hosts a vision model is not written off by it.
    pub fn supports_images(&self) -> bool {
        self.vision || vision_model_for(self.id).is_some()
    }
}

/// The vision model a free upstream switches to for an image-bearing request.
///
/// Only for upstreams whose **default** model is text-only but whose free tier
/// also lists a vision model: `entry_fits_request` admits them on
/// [`FreeUpstream::supports_images`], and `attempt_plan` swaps the wire model
/// for this one at dispatch. Keeping the mapping here (rather than in an
/// extra catalog field) leaves `FREE_CATALOG` a faithful description of each
/// upstream's default and puts the exception in one place, next to the note
/// that justifies it.
///
/// Groq's free tier is rate-limited rather than model-gated, and models.dev
/// lists `qwen/qwen3.8-27b` for it as an image-input chat model. The previous
/// pick, `meta-llama/llama-4-scout-17b-16e-instruct`, disappeared from Groq's
/// catalog (its live model list no longer carries the Llama family at all), so
/// an image turn was admitted here and then rejected by the upstream. A 1-token
/// chat probe on 2026-10-21 returned 200 for it (and for the default), so the
/// id is callable on Groq's free tier; a first attempt that answered 403
/// `error code: 1010` for every model was Cloudflare rejecting the client, not
/// the model.
///
/// The other arms cover upstreams whose free tier hosts a vision model next to
/// a text-only default. `nvidia` and `zai` were confirmed with live chat
/// probes (the nvidia one with an actual image), `openrouter` from models.dev's
/// cost-0 rows. There is deliberately no `cline` arm: Cline's free pool rotates
/// and none of its currently callable models is verified as vision-capable.
pub fn vision_model_for(upstream_id: &str) -> Option<&'static str> {
    match upstream_id {
        "groq" => Some("qwen/qwen3.8-27b"),
        // Re-checked 2026-10-21: a 1-token chat probe returns 200, so the id
        // is served even though this endpoint's `/models` list does not
        // enumerate it. `glm-5.3-flash` (the one vision row `/models` does
        // list) answers 429 "Insufficient balance".
        "zai" => Some("glm-4.6v-flash"),
        // Verified 2026-10-21 with an image request: answers the colour in a
        // 64x64 PNG. `google/gemma-4-31b-it` timed out twice and
        // `meta/llama-3.2-11b-vision-instruct` timed out, so the omni model is
        // the arm that actually serves images on the free endpoint.
        "nvidia" => Some("nvidia/nemotron-3-nano-omni-30b-a3b-reasoning"),
        "openrouter" => Some("nvidia/nemotron-3.5-super-vl:free"),
        _ => None,
    }
}

#[cfg(test)]
mod vision_model_tests {
    use super::*;

    #[test]
    fn vision_model_is_a_real_groq_model_not_the_default() {
        // The substitution must point at a different model than the default,
        // otherwise the gate would admit an image request and dispatch it to
        // the text-only model anyway.
        let groq = catalog_entry("groq").expect("groq is in the catalog");
        let vision = vision_model_for("groq").expect("groq has a vision model");
        assert!(!groq.vision, "the default model is text-only");
        assert_ne!(vision, groq.default_model);
        assert!(groq.supports_images());
    }

    #[test]
    fn every_vision_arm_names_a_model_other_than_the_default() {
        // Each id here was verified against the upstream or models.dev — a
        // retired id would be admitted by the capability gate and then rejected
        // at dispatch, which is what the old Groq arm did after Groq dropped the
        // Llama family. `cline` is absent on purpose: its pool rotates, so a
        // static arm cannot stay true.
        for (id, expected) in [
            ("groq", "qwen/qwen3.8-27b"),
            ("nvidia", "nvidia/nemotron-3-nano-omni-30b-a3b-reasoning"),
            ("zai", "glm-4.6v-flash"),
            ("openrouter", "nvidia/nemotron-3.5-super-vl:free"),
        ] {
            let upstream = catalog_entry(id).expect("upstream is in the catalog");
            assert_eq!(vision_model_for(id), Some(expected), "{id} arm");
            assert!(!upstream.vision, "{id}'s default stays text-only");
            assert_ne!(upstream.default_model, expected, "{id} arm is the default");
            assert!(upstream.supports_images(), "{id} must admit image turns");
        }
    }

    #[test]
    fn upstreams_without_a_vision_model_keep_the_catalog_flag() {
        for upstream in FREE_CATALOG {
            assert_eq!(
                upstream.supports_images(),
                upstream.vision || vision_model_for(upstream.id).is_some(),
                "{} disagrees with its vision declaration",
                upstream.id
            );
        }
        // A text-only upstream must stay text-only.
        assert!(!catalog_entry("poolside")
            .expect("poolside")
            .supports_images());
    }

    #[test]
    fn catalog_privacy_metadata_is_dated_and_sourced() {
        for upstream in FREE_CATALOG {
            assert!(
                upstream.privacy_source.starts_with("https://"),
                "{} needs an https privacy source",
                upstream.id
            );
            assert!(
                upstream.privacy_verified.len() == 10
                    && upstream.privacy_verified.as_bytes()[4] == b'-'
                    && upstream.privacy_verified.as_bytes()[7] == b'-',
                "{} needs an ISO YYYY-MM-DD verification date",
                upstream.id
            );
            assert!(
                upstream
                    .privacy_verified
                    .chars()
                    .enumerate()
                    .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit()),
                "{} has a malformed verification date: {}",
                upstream.id,
                upstream.privacy_verified
            );
        }
        let policy = |id: &str| catalog_entry(id).expect(id).training_policy;
        for id in ["cloudflare", "groq", "zai"] {
            assert_eq!(policy(id), DataTrainingPolicy::NoTraining, "{id}");
            assert!(policy(id).allows_no_training(), "{id}");
        }
        for id in ["github-copilot", "poolside", "openrouter"] {
            assert_eq!(policy(id), DataTrainingPolicy::Configurable, "{id}");
            assert!(!policy(id).allows_no_training(), "{id}");
        }
        for id in ["nvidia", "google", "cline"] {
            assert_eq!(policy(id), DataTrainingPolicy::FreeTierTrains, "{id}");
            assert!(!policy(id).allows_no_training(), "{id}");
        }
        assert!(catalog_entry("google")
            .expect("google row")
            .note
            .contains("may train"));
        assert!(!catalog_entry("zai")
            .expect("zai row")
            .note
            .contains("may train"));
    }

    #[test]
    fn catalog_drops_retired_and_non_free_rows() {
        // Cerebras free tier ended (card-gated trial); the provider stays as a
        // paid/trial factory but must not sit in the free chain.
        assert!(catalog_entry("cerebras").is_none());
        for retired in ["mistral", "sambanova", "huggingface", "cohere"] {
            assert!(catalog_entry(retired).is_none(), "{retired} must stay out");
        }
        let google = catalog_entry("google").expect("google row");
        assert_eq!(google.default_model, "gemini-3.5-flash-lite");
        assert!(google.context_window >= 1_000_000);
        let cloudflare = catalog_entry("cloudflare").expect("cloudflare row");
        assert_eq!(cloudflare.default_model, "@cf/google/gemma-4-26b-a4b-it");
        assert!(cloudflare.vision);
        let zai = catalog_entry("zai").expect("zai row");
        assert!(!zai.note.contains("GLM-5"));
        assert_eq!(zai.context_window, 200_000);
        let openrouter = catalog_entry("openrouter").expect("openrouter row");
        assert!(!openrouter.note.contains("requires $10"));
        assert!(!openrouter.usage.contains("$10"));
        let groq = catalog_entry("groq").expect("groq row");
        assert!(!groq.note.contains("Llama"));
    }
}

/// Static storage for the most recently built FreeProvider's model defaults.
/// Populated by `build_free_provider` in registry.rs; read by the TUI for
/// the /ctx-viz "Free models" table. Thread-safe via OnceLock.
///
/// Each entry is `(upstream_id, upstream_title, effective_model)` — the
/// id lets the TUI join per-upstream key-health / cooldown data onto the
/// display rows.
static RECENT_FREE_MODEL_DEFAULTS: OnceLock<Mutex<Vec<(String, String, String)>>> = OnceLock::new();
fn recent_free_model_defaults() -> &'static Mutex<Vec<(String, String, String)>> {
    RECENT_FREE_MODEL_DEFAULTS.get_or_init(|| Mutex::new(Vec::new()))
}

/// Set the free model defaults from a newly-built FreeProvider's chain.
/// Called by `build_free_provider` in registry.rs after constructing the
/// chain. The TUI reads these via [`take_free_model_defaults`].
pub fn store_free_model_defaults(defaults: Vec<(String, String, String)>) {
    if let Ok(mut guard) = recent_free_model_defaults().lock() {
        *guard = defaults;
    }
}

/// Retrieve the stored free model defaults as `(upstream_id, title, model)`
/// triples. Returns a clone so that multiple callers (startup wiring, /models
/// command) all see the same data. Returns an empty vec if none have
/// been stored yet.
pub fn take_free_model_defaults() -> Vec<(String, String, String)> {
    RECENT_FREE_MODEL_DEFAULTS
        .get()
        .and_then(|m| m.lock().ok())
        .map(|guard| guard.clone())
        .unwrap_or_default()
}

/// Telemetry: which upstream + model served the last successful free
/// dispatch, and its usage. Written by the FreeProvider success path;
/// read by the TUI's thinking inspector ("last response" row).
/// Last-writer-wins — this is observability, not state.
#[derive(Debug, Clone)]
pub struct FreeLastRoute {
    pub upstream_id: String,
    pub model: String,
    pub usage: clawde_core::types::UsageInfo,
    /// Debug-form stop reason ("EndTurn", "MaxTokens", "ToolUse", …) so
    /// the inspector can flag `MaxTokens` truncation.
    pub stop_reason: Option<String>,
}

static RECENT_FREE_LAST_ROUTE: OnceLock<Mutex<Option<FreeLastRoute>>> = OnceLock::new();
fn recent_free_last_route() -> &'static Mutex<Option<FreeLastRoute>> {
    RECENT_FREE_LAST_ROUTE.get_or_init(|| Mutex::new(None))
}

/// Record the upstream/model/usage of a successful free dispatch.
pub fn store_free_last_route(route: FreeLastRoute) {
    super::usage::record_free_usage(&route.upstream_id, &route.usage);
    if let Ok(mut guard) = recent_free_last_route().lock() {
        *guard = Some(route);
    }
}

/// Retrieve the last successful dispatch's upstream/model/usage.
/// Returns `None` before the first successful free dispatch.
pub fn take_free_last_route() -> Option<FreeLastRoute> {
    RECENT_FREE_LAST_ROUTE
        .get()
        .and_then(|m| m.lock().ok())
        .and_then(|guard| guard.clone())
}

/// One configured upstream's discovered free model list:
/// `(upstream_id, upstream_title, model_ids)` with the ids as callable wire
/// IDs in default-pick-first order.
pub type FreeModelListEntry = (String, String, Vec<String>);

/// Static storage for the most recently discovered FULL free model lists per
/// configured upstream. Populated by `build_free_provider` in registry.rs;
/// read by the TUI's Alt+J/K popup to list every currently-free model per
/// provider (model-first). Thread-safe via OnceLock.
static RECENT_FREE_MODEL_LISTS: OnceLock<Mutex<Vec<FreeModelListEntry>>> = OnceLock::new();
fn recent_free_model_lists() -> &'static Mutex<Vec<FreeModelListEntry>> {
    RECENT_FREE_MODEL_LISTS.get_or_init(|| Mutex::new(Vec::new()))
}

/// Set the discovered free model lists from a newly-built FreeProvider's
/// chain. Called by `build_free_provider` in registry.rs after constructing
/// the chain. The TUI reads these via [`take_free_model_lists`].
pub fn store_free_model_lists(lists: Vec<FreeModelListEntry>) {
    if let Ok(mut guard) = recent_free_model_lists().lock() {
        *guard = lists;
    }
}

/// Retrieve the stored free model lists as `(upstream_id, title, models)`
/// tuples (default pick first per upstream). Returns an empty vec if none
/// have been stored yet.
pub fn take_free_model_lists() -> Vec<FreeModelListEntry> {
    RECENT_FREE_MODEL_LISTS
        .get()
        .and_then(|m| m.lock().ok())
        .map(|guard| guard.clone())
        .unwrap_or_default()
}

/// Default model used for Cloudflare chat probes (must match the catalog's
/// `default_model` so validation exercises the same endpoint the chain uses).
pub(crate) const CLOUDFLARE_PROBE_MODEL: &str = "@cf/google/gemma-4-26b-a4b-it";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_last_route_store_take_roundtrip() {
        let route = FreeLastRoute {
            upstream_id: "poolside".to_string(),
            model: "poolside/laguna-3".to_string(),
            usage: clawde_core::types::UsageInfo {
                input_tokens: 10,
                output_tokens: 500,
                cache_creation_input_tokens: 0,
                cache_read_input_tokens: 0,
                reasoning_tokens: 480,
            },
            stop_reason: Some("MaxTokens".to_string()),
        };
        // The slot is process-global and parallel dispatch tests write to it;
        // re-store our marker up to 3 times to ride out any interleaving.
        for _ in 0..3 {
            store_free_last_route(route.clone());
            if let Some(taken) = take_free_last_route() {
                if taken.upstream_id == "poolside" {
                    assert_eq!(taken.model, "poolside/laguna-3");
                    assert_eq!(taken.usage.reasoning_tokens, 480);
                    return;
                }
            }
        }
        panic!("free last-route slot kept being overwritten by parallel tests");
    }
}
