// WebSearch tool that queries SearXNG, the Firecrawl Search API, or DuckDuckGo
// depending on which backend is configured.
//
// Configuration sources (precedence in resolve_search_config):
//   PREFERRED_SEARCH_BACKEND env → preferredSearchBackend setting (auto default)
//   SEARXNG_URL env              → searxngUrls setting (comma-separated / array)
//   FIRECRAWL_API_KEY            → Firecrawl keys (comma-separated for rotation)
//   AuthStore firecrawl          → Firecrawl keys from /keys command
//   (none)                       → DuckDuckGo (fallback, Instant Answers only)
//
// Cooldown tracking is used for Firecrawl keys: after a key is exhausted
// (408/429/401/403/5xx), it is skipped for a cooldown period before being retried.

use crate::{PermissionLevel, Tool, ToolContext, ToolResult};
use async_trait::async_trait;
use clawde_core::config::Settings;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tracing::debug;

mod searxng;
use searxng::{
    format_searxng_failures, format_searxng_results, search_searxng, SearxngOutcome, SearxngQuery,
};

// ---------------------------------------------------------------------------
// Search modes
// ---------------------------------------------------------------------------

/// Deterministic search method for one WebSearch call. The `mode` argument
/// selects it explicitly; `auto` (the default) derives it from the query text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SearchMode {
    General,
    News,
    Docs,
    Images,
    Lookup,
}

impl SearchMode {
    fn label(self) -> &'static str {
        match self {
            SearchMode::General => "general",
            SearchMode::News => "news",
            SearchMode::Docs => "docs",
            SearchMode::Images => "images",
            SearchMode::Lookup => "lookup",
        }
    }

    /// Parse an explicit mode. `None` means `auto` (derive from the query).
    fn explicit(value: Option<&str>) -> Result<Option<Self>, String> {
        let Some(raw) = value.map(str::trim).filter(|v| !v.is_empty()) else {
            return Ok(None);
        };
        match raw.to_ascii_lowercase().as_str() {
            "auto" => Ok(None),
            "general" | "web" => Ok(Some(SearchMode::General)),
            "news" => Ok(Some(SearchMode::News)),
            "docs" | "documentation" => Ok(Some(SearchMode::Docs)),
            "images" | "image" => Ok(Some(SearchMode::Images)),
            "lookup" | "facts" => Ok(Some(SearchMode::Lookup)),
            other => Err(format!(
                "Invalid mode '{}'. Valid values: auto, general, news, docs, images, lookup.",
                other
            )),
        }
    }
}

fn query_words(lower: &str) -> Vec<&str> {
    lower
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect()
}

/// Pick a mode from the query text with a small, deterministic cue list.
/// Explicit `mode` arguments always override this.
fn detect_search_mode(query: &str) -> SearchMode {
    let lower = query.to_ascii_lowercase();
    if lower.contains("site:") {
        return SearchMode::General;
    }
    let words = query_words(&lower);
    if words.iter().any(|word| {
        matches!(
            *word,
            "docs"
                | "documentation"
                | "api"
                | "reference"
                | "manual"
                | "tutorial"
                | "error"
                | "install"
                | "syntax"
                | "crate"
        )
    }) || lower.contains("how to")
    {
        return SearchMode::Docs;
    }
    if words.iter().any(|word| {
        matches!(
            *word,
            "latest"
                | "news"
                | "today"
                | "yesterday"
                | "breaking"
                | "recent"
                | "current"
                | "live"
                | "release"
                | "releases"
        )
    }) {
        return SearchMode::News;
    }
    if [
        "who is ",
        "what is ",
        "when was ",
        "when did ",
        "where is ",
        "define ",
        "meaning of ",
        "exchange rate",
        "how many ",
        "how much ",
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix))
    {
        return SearchMode::Lookup;
    }
    SearchMode::General
}

fn searxng_result_content(formatted: &str, mode: SearchMode) -> String {
    if mode == SearchMode::General {
        format!("[via SearXNG]\n{formatted}")
    } else {
        format!("[via SearXNG] (mode: {})\n{formatted}", mode.label())
    }
}

pub struct WebSearchTool;

// ---------------------------------------------------------------------------
// Cooldown persistence (like KeyRing, but for Firecrawl keys)
// ---------------------------------------------------------------------------

/// Persisted cooldown entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct FirecrawlCooldownEntry {
    /// SHA-256 fingerprint of the API key. The raw credential is never written.
    #[serde(alias = "key")]
    key_id: String,
    /// Unix timestamp (seconds since epoch) when this key can be retried.
    cooldown_until_secs: u64,
}

const FIRECRAWL_COOLDOWN_FILE: &str = "firecrawl_cooldowns.json";
const FIRECRAWL_HTTP_TIMEOUT: Duration = Duration::from_secs(30);
const FIRECRAWL_SEARCH_URL: &str = "https://api.firecrawl.dev/v2/search";
const MAX_RESULT_FIELD_CHARS: usize = 2_000;
const MAX_SEARCH_OUTPUT_CHARS: usize = 20_000;

/// Returns the path to the Firecrawl cooldown state file.
fn cooldown_state_path() -> PathBuf {
    let dir = clawde_core::config::Settings::config_dir();
    dir.join(FIRECRAWL_COOLDOWN_FILE)
}

/// Return a stable, non-secret identifier for a Firecrawl API key.
pub fn firecrawl_key_fingerprint(key: &str) -> String {
    format!(
        "sha256:{}",
        clawde_core::crypto_utils::sha256_hex_str(key.trim())
    )
}

/// Return a short non-secret label suitable for CLI/TUI display.
pub fn firecrawl_key_label(key: &str) -> String {
    let fingerprint = firecrawl_key_fingerprint(key);
    format!("fc-{}", &fingerprint["sha256:".len()..][..10])
}

/// Global cooldown tracker for Firecrawl key fingerprints.
static FIRECRAWL_COOLDOWNS: OnceLock<std::sync::Mutex<HashMap<String, Instant>>> = OnceLock::new();

fn firecrawl_cooldowns() -> &'static std::sync::Mutex<HashMap<String, Instant>> {
    FIRECRAWL_COOLDOWNS.get_or_init(|| {
        let m = std::sync::Mutex::new(HashMap::new());
        let mut legacy_state = false;
        if let Ok(entries) = load_cooldowns_from_disk() {
            if let Ok(mut guard) = m.lock() {
                let now_secs = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                let now = Instant::now();
                for entry in entries {
                    let key_id = if entry.key_id.starts_with("sha256:") {
                        entry.key_id
                    } else {
                        // Migrate the old plaintext-key format in memory; the
                        // next persistence pass rewrites it as a fingerprint.
                        legacy_state = true;
                        firecrawl_key_fingerprint(&entry.key_id)
                    };
                    let remaining = entry.cooldown_until_secs.saturating_sub(now_secs);
                    if remaining > 0 {
                        guard.insert(key_id, now + Duration::from_secs(remaining));
                    }
                }
                if legacy_state {
                    persist_cooldowns_snapshot(&guard);
                }
            }
        }
        m
    })
}

fn persist_cooldowns_snapshot(cooldowns: &HashMap<String, Instant>) {
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let entries: Vec<FirecrawlCooldownEntry> = cooldowns
        .iter()
        .map(|(key_id, until)| FirecrawlCooldownEntry {
            key_id: key_id.clone(),
            cooldown_until_secs: now_secs
                + until.saturating_duration_since(Instant::now()).as_secs(),
        })
        .collect();

    if let Ok(json) = serde_json::to_string_pretty(&entries) {
        if let Some(parent) = cooldown_state_path().parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(cooldown_state_path(), json);
    }
}

/// Persist current cooldowns to disk.
fn persist_cooldowns() {
    let Ok(guard) = firecrawl_cooldowns().lock() else {
        return;
    };
    persist_cooldowns_snapshot(&guard);
}

/// Load persisted cooldown entries from disk.
fn load_cooldowns_from_disk() -> Result<Vec<FirecrawlCooldownEntry>, String> {
    let path = cooldown_state_path();
    if !path.exists() {
        return Ok(Vec::new());
    }
    let content = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    serde_json::from_str(&content).map_err(|e| e.to_string())
}

fn cooldown_until(key_id: &str) -> Option<Instant> {
    firecrawl_cooldowns()
        .lock()
        .ok()
        .and_then(|guard| guard.get(key_id).copied())
}

fn set_cooldown(key_id: String, until: Instant) {
    if let Ok(mut guard) = firecrawl_cooldowns().lock() {
        guard.insert(key_id, until);
    }
}

fn clear_cooldown(key_id: &str) {
    if let Ok(mut guard) = firecrawl_cooldowns().lock() {
        guard.remove(key_id);
    }
}

/// Public API: return the health summary for Firecrawl keys.
/// Each tuple is (key_fingerprint, is_active, cooldown_remaining_secs).
/// Used by /keys health firecrawl.
pub fn firecrawl_key_health() -> Vec<(String, bool, u64)> {
    let Ok(guard) = firecrawl_cooldowns().lock() else {
        return Vec::new();
    };
    let now = Instant::now();
    let mut results: Vec<(String, bool, u64)> = guard
        .iter()
        .map(|(key_id, until)| {
            if now < *until {
                (
                    key_id.clone(),
                    false,
                    until.saturating_duration_since(now).as_secs(),
                )
            } else {
                (key_id.clone(), true, 0)
            }
        })
        .collect();
    results.sort_by(|a, b| a.0.cmp(&b.0));
    results
}

/// Default cooldown durations per error type.
mod cooldown {
    use std::time::Duration;
    pub const RATE_LIMIT: Duration = Duration::from_secs(60);
    pub const AUTH_FAILURE: Duration = Duration::from_secs(300);
    pub const NETWORK_ERROR: Duration = Duration::from_secs(30);
    pub const SERVER_ERROR: Duration = Duration::from_secs(30);
}

// ---------------------------------------------------------------------------
// Search backend tracking
// ---------------------------------------------------------------------------

/// The last search backend used. "searxng", "firecrawl", or "duckduckgo".
static LAST_SEARCH_BACKEND: OnceLock<std::sync::Mutex<String>> = OnceLock::new();

fn last_search_backend() -> &'static std::sync::Mutex<String> {
    LAST_SEARCH_BACKEND.get_or_init(|| std::sync::Mutex::new(String::new()))
}

/// Record which backend was used for the last search.
fn record_backend(name: &str) {
    if let Ok(mut guard) = last_search_backend().lock() {
        *guard = name.to_string();
    }
}

/// Resolved search configuration for one tool call.
///
/// Pure: env values are passed in explicitly so callers and tests never need
/// to mutate the process environment. An empty or `auto` backend means auto.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedSearchConfig {
    pub preferred_backend: Option<String>,
    pub searxng_urls: Vec<String>,
}

/// Validate and normalize one SearXNG base URL: require http(s), reject
/// credentials/query/fragment, and strip trailing slashes.
fn normalize_searxng_base_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed = reqwest::Url::parse(trimmed).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    if parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return None;
    }
    let normalized = trimmed.trim_end_matches('/').to_string();
    (!normalized.is_empty()).then_some(normalized)
}

/// Parse a comma-separated SearXNG endpoint list into normalized base URLs.
///
/// Empty entries are ignored and duplicates are dropped. Any invalid entry
/// fails the whole list so a typo cannot be silently discarded on save.
pub fn parse_searxng_url_list(raw: &str) -> Result<Vec<String>, String> {
    let mut urls = Vec::new();
    for part in raw.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some(normalized) = normalize_searxng_base_url(trimmed) else {
            return Err(format!(
                "Invalid SearXNG URL '{trimmed}' — use http:// or https:// without credentials, query, or fragment."
            ));
        };
        if !urls.contains(&normalized) {
            urls.push(normalized);
        }
    }
    Ok(urls)
}

fn resolve_searxng_urls(env_value: Option<&str>, persisted: &[String]) -> Vec<String> {
    let from_env = env_value.map(parse_comma_separated).unwrap_or_default();
    let source = if from_env.is_empty() {
        persisted.to_vec()
    } else {
        from_env
    };
    source
        .iter()
        .filter_map(|url| normalize_searxng_base_url(url))
        .collect()
}

/// Resolve backend preference and SearXNG endpoints from env overrides and
/// effective settings. Env wins; persisted settings fill the gaps.
pub fn resolve_search_config(
    env_backend: Option<&str>,
    env_searxng_url: Option<&str>,
    settings: &Settings,
) -> ResolvedSearchConfig {
    ResolvedSearchConfig {
        preferred_backend: preferred_backend_from_values(
            env_backend,
            &settings.preferred_search_backend,
        ),
        searxng_urls: resolve_searxng_urls(env_searxng_url, &settings.searxng_urls),
    }
}

/// Settings-aware backend configuration check. Reads env overrides for
/// endpoints but never mutates the process environment.
pub fn check_backend_configured_with_settings(
    backend: &str,
    settings: &Settings,
) -> Result<(), String> {
    match backend {
        "searxng" => {
            let env_url = std::env::var("SEARXNG_URL").ok();
            let urls = resolve_searxng_urls(env_url.as_deref(), &settings.searxng_urls);
            if urls.is_empty() {
                Err(
                    "No SearXNG endpoint configured (set searxngUrls in settings or SEARXNG_URL)"
                        .to_string(),
                )
            } else {
                Ok(())
            }
        }
        "firecrawl" => {
            let keys = collect_firecrawl_keys();
            if keys.is_empty() {
                Err("No Firecrawl API key configured (FIRECRAWL_API_KEY env var or /keys set firecrawl)"
                    .to_string())
            } else {
                Ok(())
            }
        }
        "duckduckgo" => Ok(()),
        "auto" => {
            // Auto mode always has DuckDuckGo as fallback
            Ok(())
        }
        other => Err(format!("Unknown search backend '{}'", other)),
    }
}

/// Public API: return the last search backend name.
pub fn get_last_search_backend() -> String {
    last_search_backend()
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default()
}

/// Parse a comma-separated list from an env var value into individual items.
fn parse_comma_separated(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Resolve the backend override. An explicit environment value wins over the
/// persisted setting, while empty/`auto` values leave automatic fallback on.
fn preferred_backend_from_values(env_value: Option<&str>, configured: &str) -> Option<String> {
    env_value
        .filter(|value| !value.trim().is_empty())
        .or_else(|| (!configured.trim().is_empty()).then_some(configured))
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| value != "auto")
}

/// Remove terminal control characters, collapse whitespace, and cap remote text.
fn clean_result_field(value: &str, max_chars: usize) -> String {
    let cleaned: String = value
        .chars()
        .filter_map(|ch| {
            if ch.is_control() {
                matches!(ch, '\n' | '\r' | '\t').then_some(' ')
            } else {
                Some(ch)
            }
        })
        .collect();
    let normalized = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&normalized, max_chars)
}

fn truncate_chars(value: &str, max_chars: usize) -> String {
    let mut chars = value.chars();
    let truncated: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{}…", truncated)
    } else {
        truncated
    }
}

fn firecrawl_response_error(data: &Value) -> Option<String> {
    if data.get("success").and_then(Value::as_bool) != Some(false) {
        return None;
    }
    let message = data
        .get("error")
        .and_then(Value::as_str)
        .or_else(|| data.get("message").and_then(Value::as_str))
        .unwrap_or("Firecrawl returned an unsuccessful response");
    Some(clean_result_field(message, MAX_RESULT_FIELD_CHARS))
}

fn retry_after_duration(response: &reqwest::Response) -> Option<Duration> {
    response
        .headers()
        .get("retry-after")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
        .map(Duration::from_secs)
}

fn is_retryable_firecrawl_status(status: u16) -> bool {
    matches!(status, 401 | 403 | 408 | 429) || (500..=599).contains(&status)
}

fn append_firecrawl_key(
    keys: &mut Vec<String>,
    seen: &mut std::collections::HashSet<String>,
    key: &str,
) {
    let trimmed = key.trim();
    if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
        keys.push(trimmed.to_string());
    }
}

fn collect_firecrawl_keys_from_store(store: &clawde_core::AuthStore) -> Vec<String> {
    let mut keys = Vec::new();
    let mut seen = std::collections::HashSet::new();

    // Preserve a legacy single API credential as the first stored key. This
    // prevents adding a /keys rotation pool from silently dropping an older
    // credential stored in AuthStore.credentials.
    if let Some(clawde_core::StoredCredential::ApiKey { key }) = store.get("firecrawl") {
        append_firecrawl_key(&mut keys, &mut seen, key);
    }

    if let Some(stored_keys) = store.keys_for("firecrawl") {
        for key in stored_keys {
            append_firecrawl_key(&mut keys, &mut seen, key);
        }
    }

    keys
}

/// Collect Firecrawl API keys from all sources: env var first, then AuthStore.
pub fn collect_firecrawl_keys() -> Vec<String> {
    let mut keys: Vec<String> = Vec::new();
    let mut seen = std::collections::HashSet::new();

    // 1. From env var (backward compatible)
    if let Ok(env_val) = std::env::var("FIRECRAWL_API_KEY") {
        for key in parse_comma_separated(&env_val) {
            append_firecrawl_key(&mut keys, &mut seen, &key);
        }
    }

    // 2. From AuthStore (managed via /keys command)
    for key in collect_firecrawl_keys_from_store(&clawde_core::AuthStore::load()) {
        append_firecrawl_key(&mut keys, &mut seen, &key);
    }

    keys
}

#[derive(Debug, Deserialize)]
struct WebSearchInput {
    query: String,
    // Models emit `5.0`/`"5"` for this constantly — be lenient (see
    // lenient_num) instead of failing the whole call with
    // `invalid type: floating point \`5.0\`, expected usize`.
    #[serde(
        default = "crate::lenient_num::default_5",
        deserialize_with = "crate::lenient_num::usize_or_5"
    )]
    num_results: usize,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    categories: Option<String>,
    #[serde(default)]
    engines: Option<String>,
    #[serde(default, deserialize_with = "crate::lenient_num::opt_usize")]
    pageno: Option<usize>,
    #[serde(default)]
    time_range: Option<String>,
    #[serde(default, deserialize_with = "crate::lenient_num::opt_usize")]
    safesearch: Option<usize>,
    #[serde(default)]
    mode: Option<String>,
}

fn trimmed_optional(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
}

impl WebSearchInput {
    fn to_searxng_query(&self) -> Result<SearxngQuery, String> {
        let query = self.query.trim();
        if query.is_empty() {
            return Err("query must not be empty".to_string());
        }
        let time_range = match trimmed_optional(self.time_range.as_deref()) {
            Some(value) => {
                let lower = value.to_ascii_lowercase();
                if !matches!(lower.as_str(), "day" | "week" | "month" | "year") {
                    return Err(format!(
                        "Invalid time_range '{}'. Valid values: day, week, month, year.",
                        value
                    ));
                }
                Some(lower)
            }
            None => None,
        };
        let explicit_mode = SearchMode::explicit(self.mode.as_deref())?;
        let mode = explicit_mode.unwrap_or_else(|| detect_search_mode(query));
        let mut categories = trimmed_optional(self.categories.as_deref());
        let mut engines = trimmed_optional(self.engines.as_deref());
        let mut time_range = time_range;
        match mode {
            SearchMode::News => {
                if time_range.is_none() {
                    time_range = Some("week".to_string());
                }
            }
            SearchMode::Images => {
                if categories.is_none() {
                    categories = Some("images".to_string());
                }
                if engines.is_none() {
                    engines = Some("wikicommons.images,tineye".to_string());
                }
            }
            SearchMode::General | SearchMode::Docs | SearchMode::Lookup => {}
        }
        Ok(SearxngQuery {
            query: query.to_string(),
            num_results: self.num_results.clamp(1, 10),
            language: trimmed_optional(self.language.as_deref()),
            categories,
            engines,
            pageno: self.pageno.unwrap_or(1).clamp(1, 10),
            time_range,
            safesearch: self.safesearch.unwrap_or(0).min(2) as u8,
            mode,
        })
    }
}

#[async_trait]
impl Tool for WebSearchTool {
    fn name(&self) -> &str {
        clawde_core::constants::TOOL_NAME_WEB_SEARCH
    }

    fn description(&self) -> &str {
        "Search the web for information. Returns a list of relevant web pages with \
         titles, URLs, and snippets. Use this when you need current information \
         not available in your training data, or when searching for documentation, \
         examples, or news. Set `mode` to pick a method: auto (default), general, \
         news (recent, time range), docs (official docs first), images, or lookup \
         (encyclopedia/answers first)."
    }

    fn permission_level(&self) -> PermissionLevel {
        PermissionLevel::ReadOnly
    }

    fn network_capable(&self) -> bool {
        true
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "The search query"
                },
                "num_results": {
                    "type": "number",
                    "description": "Number of results to return (default: 5, max: 10; clamped to 1-10)"
                },
                "language": {
                    "type": "string",
                    "description": "SearXNG language code, e.g. \"en\". Overrides the instance default for this search."
                },
                "categories": {
                    "type": "string",
                    "description": "SearXNG category filter, e.g. \"general\", \"images\", \"news\"."
                },
                "engines": {
                    "type": "string",
                    "description": "SearXNG engine filter by configured engine name(s), e.g. \"yahoo,bing\". Empty uses the instance pool."
                },
                "pageno": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 10,
                    "description": "SearXNG result page (default 1)."
                },
                "time_range": {
                    "type": "string",
                    "enum": ["day", "week", "month", "year"],
                    "description": "Restrict results to a recent time range."
                },
                "safesearch": {
                    "type": "integer",
                    "minimum": 0,
                    "maximum": 2,
                    "description": "Safesearch level: 0 off (default), 1 moderate, 2 strict."
                },
                "mode": {
                    "type": "string",
                    "enum": ["auto", "general", "news", "docs", "images", "lookup"],
                    "description": "Search method. auto (default) chooses from the query: docs for APIs/docs/errors, news for recent events, lookup for questions, general otherwise. news defaults time_range to week; docs ranks official docs first; images uses the image engines; lookup ranks encyclopedia/answers first. Explicit filters (engines, categories, time_range) win."
                }
            },
            "required": ["query"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult {
        if let Err(error) = ctx.ensure_network_allowed_for_tool(self.name(), self.network_capable())
        {
            return ToolResult::error(error.to_string());
        }
        let params: WebSearchInput = match serde_json::from_value(input) {
            Ok(p) => p,
            Err(e) => return ToolResult::error(format!("Invalid input: {}", e)),
        };

        let query = match params.to_searxng_query() {
            Ok(query) => query,
            Err(error) => {
                return ToolResult::error(format!("Invalid search parameters: {}", error));
            }
        };
        debug!(query = %query.query, num_results = query.num_results, "Web search");

        let settings = Settings::load_effective_sync(&ctx.working_dir);
        let env_backend = std::env::var("PREFERRED_SEARCH_BACKEND").ok();
        let env_searxng = std::env::var("SEARXNG_URL").ok();
        let resolved =
            resolve_search_config(env_backend.as_deref(), env_searxng.as_deref(), &settings);
        let resolved =
            apply_network_mode_to_search_config(resolved, ctx.config.resolve_network_mode());

        let firecrawl_keys = collect_firecrawl_keys();
        let execution = SearchExecution {
            firecrawl_keys: &firecrawl_keys,
            firecrawl_endpoint: FIRECRAWL_SEARCH_URL,
            firecrawl_persist_state: true,
            duckduckgo_endpoint: DUCKDUCKGO_API_URL,
        };
        execute_search(&query, &resolved, &execution).await
    }
}

const DUCKDUCKGO_API_URL: &str = "https://api.duckduckgo.com";
const DDG_EMPTY_PREFIX: &str = "No instant answer found for '";

/// Private network mode forces strict SearXNG. It ignores `auto` and any
/// preferred/env backend, so search cannot fall back to Firecrawl or
/// DuckDuckGo, which connect directly.
fn apply_network_mode_to_search_config(
    resolved: ResolvedSearchConfig,
    mode: clawde_core::NetworkMode,
) -> ResolvedSearchConfig {
    if mode == clawde_core::NetworkMode::Private {
        ResolvedSearchConfig {
            preferred_backend: Some("searxng".to_string()),
            ..resolved
        }
    } else {
        resolved
    }
}

struct SearchExecution<'a> {
    firecrawl_keys: &'a [String],
    firecrawl_endpoint: &'a str,
    firecrawl_persist_state: bool,
    duckduckgo_endpoint: &'a str,
}

async fn execute_search(
    query: &SearxngQuery,
    resolved: &ResolvedSearchConfig,
    execution: &SearchExecution<'_>,
) -> ToolResult {
    match resolved.preferred_backend.as_deref() {
        Some("searxng") => strict_searxng_search(query, resolved).await,
        Some("firecrawl") => {
            if execution.firecrawl_keys.is_empty() {
                return ToolResult::error(
                    "Preferred Firecrawl backend has no API keys configured.".to_string(),
                );
            }
            let refs: Vec<&str> = execution
                .firecrawl_keys
                .iter()
                .map(String::as_str)
                .collect();
            search_firecrawl_at(
                query.query.as_str(),
                query.num_results,
                &refs,
                execution.firecrawl_endpoint,
                execution.firecrawl_persist_state,
            )
            .await
        }
        Some("duckduckgo") => {
            search_duckduckgo_at(
                query.query.as_str(),
                query.num_results,
                execution.duckduckgo_endpoint,
            )
            .await
        }
        Some(other) => ToolResult::error(format!(
            "Unknown preferred search backend '{}'. Valid values: auto, searxng, firecrawl, duckduckgo.",
            other
        )),
        None => auto_search(query, resolved, execution).await,
    }
}

async fn strict_searxng_search(
    query: &SearxngQuery,
    resolved: &ResolvedSearchConfig,
) -> ToolResult {
    if resolved.searxng_urls.is_empty() {
        return ToolResult::error(
            "Preferred SearXNG backend has no SearXNG endpoint configured (set searxngUrls in settings or SEARXNG_URL)."
                .to_string(),
        );
    }
    match search_searxng(query, &resolved.searxng_urls).await {
        SearxngOutcome::Results { response, .. } => {
            record_backend("searxng");
            let formatted = format_searxng_results(
                &response,
                query.num_results,
                query.time_range.as_deref(),
                query.mode,
            );
            if formatted.is_empty() {
                ToolResult::success(
                    "SearXNG returned results, but none had a usable HTTP(S) URL.".to_string(),
                )
            } else {
                ToolResult::success(searxng_result_content(&formatted, query.mode))
            }
        }
        SearxngOutcome::HealthyEmpty => {
            record_backend("searxng");
            ToolResult::success("No results found.".to_string())
        }
        SearxngOutcome::Degraded { failures } => {
            record_backend("searxng");
            ToolResult::success(format!(
                "SearXNG returned no usable results (degraded).\nUnresponsive engines: {}",
                format_searxng_failures(&failures)
            ))
        }
        SearxngOutcome::Failed(message) => ToolResult::error(message),
    }
}

async fn auto_search(
    query: &SearxngQuery,
    resolved: &ResolvedSearchConfig,
    execution: &SearchExecution<'_>,
) -> ToolResult {
    let mut backend_errors = Vec::new();

    if !resolved.searxng_urls.is_empty() {
        match search_searxng(query, &resolved.searxng_urls).await {
            SearxngOutcome::Results { response, .. } => {
                let formatted = format_searxng_results(
                    &response,
                    query.num_results,
                    query.time_range.as_deref(),
                    query.mode,
                );
                if formatted.is_empty() {
                    backend_errors.push("SearXNG: results had no usable HTTP(S) URLs".to_string());
                } else {
                    record_backend("searxng");
                    return ToolResult::success(searxng_result_content(&formatted, query.mode));
                }
            }
            SearxngOutcome::HealthyEmpty => {
                backend_errors.push("SearXNG: no results".to_string());
            }
            SearxngOutcome::Degraded { failures } => {
                backend_errors.push(format!(
                    "SearXNG: degraded ({})",
                    format_searxng_failures(&failures)
                ));
            }
            SearxngOutcome::Failed(message) => {
                backend_errors.push(format!("SearXNG: {message}"));
            }
        }
    }

    if !execution.firecrawl_keys.is_empty() {
        let refs: Vec<&str> = execution
            .firecrawl_keys
            .iter()
            .map(String::as_str)
            .collect();
        let result = search_firecrawl_at(
            query.query.as_str(),
            query.num_results,
            &refs,
            execution.firecrawl_endpoint,
            execution.firecrawl_persist_state,
        )
        .await;
        if result.is_error {
            backend_errors.push(format!("Firecrawl: {}", result.content));
        } else if firecrawl_result_is_empty(&result) {
            backend_errors.push("Firecrawl: no results".to_string());
        } else {
            return result;
        }
    }

    let result = search_duckduckgo_at(
        query.query.as_str(),
        query.num_results,
        execution.duckduckgo_endpoint,
    )
    .await;
    if result.is_error {
        if backend_errors.is_empty() {
            return result;
        }
        return ToolResult::error(format!(
            "All configured search backends failed.\n{}\nDuckDuckGo: {}",
            backend_errors.join("\n"),
            result.content
        ));
    }
    if duckduckgo_result_is_empty(&result) && !backend_errors.is_empty() {
        return ToolResult::error(format!(
            "All configured search backends returned no usable results.\n{}\nDuckDuckGo: no instant answer",
            backend_errors.join("\n")
        ));
    }
    result
}

fn firecrawl_result_is_empty(result: &ToolResult) -> bool {
    result.content.trim_end() == "[via Firecrawl]\nNo results found."
}

fn duckduckgo_result_is_empty(result: &ToolResult) -> bool {
    result.content.starts_with(DDG_EMPTY_PREFIX)
}

/// Search using the Firecrawl Search API (v2) with key rotation and cooldown tracking.
///
/// `keys` can contain one or more API keys. The function:
/// 1. Skips any key currently in cooldown (from a previous exhaustion).
/// 2. Tries keys in order; on rate-limit (429), auth-failure (401/403), or
///    transient server errors (5xx), records a cooldown and tries the next key.
/// 3. On network errors, also rotates to the next key with a shorter cooldown.
/// 4. Non-retryable errors are returned immediately.
///
/// API docs: https://docs.firecrawl.dev/api-reference/endpoint/search
async fn search_firecrawl_at(
    query: &str,
    num_results: usize,
    keys: &[&str],
    endpoint: &str,
    persist_state: bool,
) -> ToolResult {
    let client = reqwest::Client::builder()
        .timeout(FIRECRAWL_HTTP_TIMEOUT)
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let body = json!({
        "query": query,
        "limit": num_results,
    });

    let mut last_error: Option<String> = None;

    for (idx, api_key) in keys.iter().enumerate() {
        let key_id = firecrawl_key_fingerprint(api_key);
        let now = Instant::now();

        if let Some(until) = cooldown_until(&key_id) {
            if now < until {
                last_error = Some(format!(
                    "Firecrawl key {} in cooldown for {:?}",
                    idx + 1,
                    until.saturating_duration_since(now)
                ));
                continue;
            }
        }

        let response = client
            .post(endpoint)
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {}", api_key))
            .json(&body)
            .send()
            .await;

        let response = match response {
            Ok(response) => response,
            Err(error) => {
                let message = format!("Firecrawl request failed (key {}): {}", idx + 1, error);
                last_error = Some(message);
                set_cooldown(key_id, Instant::now() + cooldown::NETWORK_ERROR);
                continue;
            }
        };

        let status = response.status().as_u16();
        let retry_after = retry_after_duration(&response);
        if !response.status().is_success() {
            let body_text = response.text().await.unwrap_or_default();
            let message = format!(
                "Firecrawl API returned status {} (key {}): {}",
                status,
                idx + 1,
                clean_result_field(&body_text, MAX_RESULT_FIELD_CHARS)
            );
            if is_retryable_firecrawl_status(status) {
                let cooldown = retry_after.unwrap_or(match status {
                    401 | 403 => cooldown::AUTH_FAILURE,
                    429 => cooldown::RATE_LIMIT,
                    _ => cooldown::SERVER_ERROR,
                });
                set_cooldown(key_id, Instant::now() + cooldown);
                last_error = Some(message);
                continue;
            }
            if persist_state {
                persist_cooldowns();
            }
            return ToolResult::error(message);
        }

        clear_cooldown(&key_id);
        if persist_state {
            persist_cooldowns();
        }

        let body_text = match response.text().await {
            Ok(text) => text,
            Err(error) => {
                return ToolResult::error(format!("Failed to read Firecrawl response: {}", error));
            }
        };
        let data: Value = match serde_json::from_str(&body_text) {
            Ok(value) => value,
            Err(error) => {
                return ToolResult::error(format!("Failed to parse Firecrawl response: {}", error));
            }
        };
        if let Some(error) = firecrawl_response_error(&data) {
            return ToolResult::error(format!("Firecrawl search failed: {}", error));
        }

        record_backend("firecrawl");
        let results = format_firecrawl_results(&data, num_results);
        return ToolResult::success(format!("[via Firecrawl]\n{}", results));
    }

    if persist_state {
        persist_cooldowns();
    }
    let msg = last_error.unwrap_or_else(|| "All Firecrawl API keys exhausted.".to_string());
    ToolResult::error(msg)
}

fn format_firecrawl_results(data: &Value, max: usize) -> String {
    let mut output = String::new();
    let web_results = data
        .get("data")
        .and_then(|d| d.get("web"))
        .and_then(|w| w.as_array());

    if let Some(items) = web_results {
        for (i, item) in items.iter().take(max).enumerate() {
            let title = item
                .get("title")
                .and_then(Value::as_str)
                .map(|value| clean_result_field(value, MAX_RESULT_FIELD_CHARS))
                .unwrap_or_else(|| "(No title)".to_string());
            let url = item
                .get("url")
                .and_then(Value::as_str)
                .map(|value| clean_result_field(value, MAX_RESULT_FIELD_CHARS))
                .unwrap_or_default();
            let snippet = item
                .get("description")
                .and_then(Value::as_str)
                .map(|value| clean_result_field(value, MAX_RESULT_FIELD_CHARS))
                .unwrap_or_default();

            output.push_str(&format!(
                "{}. **{}**\n   URL: {}\n   {}\n\n",
                i + 1,
                title,
                url,
                snippet
            ));
        }
    }

    if output.is_empty() {
        "No results found.".to_string()
    } else {
        truncate_chars(&output, MAX_SEARCH_OUTPUT_CHARS)
    }
}

/// Fallback: DuckDuckGo Instant Answer API.
/// Note: this doesn't return full search results, only instant answers.
async fn search_duckduckgo_at(query: &str, num_results: usize, endpoint: &str) -> ToolResult {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap_or_default();
    let url = format!(
        "{}/?q={}&format=json&no_html=1&skip_disambig=1",
        endpoint.trim_end_matches('/'),
        urlencoding_simple(query)
    );

    let resp = match client
        .get(&url)
        .header("User-Agent", "Clawde/1.0")
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => return ToolResult::error(format!("Search request failed: {}", e)),
    };

    if !resp.status().is_success() {
        let status = resp.status().as_u16();
        return ToolResult::error(format!("DuckDuckGo API returned status {}", status));
    }

    let data: Value = match resp.json().await {
        Ok(v) => v,
        Err(e) => return ToolResult::error(format!("Failed to parse response: {}", e)),
    };

    let output = format_ddg_results(&data, num_results);
    record_backend("duckduckgo");
    ToolResult::success(output)
}

fn format_ddg_results(data: &Value, max: usize) -> String {
    let mut output = String::new();
    let mut count = 0;

    // Abstract (main answer)
    if let Some(abstract_text) = data.get("Abstract").and_then(|a| a.as_str()) {
        if !abstract_text.is_empty() {
            let source = data
                .get("AbstractSource")
                .and_then(Value::as_str)
                .map(|value| clean_result_field(value, MAX_RESULT_FIELD_CHARS))
                .unwrap_or_default();
            let abstract_text = clean_result_field(abstract_text, MAX_RESULT_FIELD_CHARS);
            let url = data
                .get("AbstractURL")
                .and_then(Value::as_str)
                .map(|value| clean_result_field(value, MAX_RESULT_FIELD_CHARS))
                .unwrap_or_default();
            output.push_str(&format!(
                "**{}**\n{}\nURL: {}\n\n",
                source, abstract_text, url
            ));
            count += 1;
        }
    }

    // Related topics
    if let Some(topics) = data.get("RelatedTopics").and_then(|t| t.as_array()) {
        for topic in topics.iter().take(max.saturating_sub(count)) {
            if let Some(text) = topic.get("Text").and_then(|t| t.as_str()) {
                if !text.is_empty() {
                    let text = clean_result_field(text, MAX_RESULT_FIELD_CHARS);
                    let url = topic
                        .get("FirstURL")
                        .and_then(Value::as_str)
                        .map(|value| clean_result_field(value, MAX_RESULT_FIELD_CHARS))
                        .unwrap_or_default();
                    output.push_str(&format!("- {}\n  {}\n\n", text, url));
                }
            }
        }
    }

    if output.is_empty() {
        format!(
            "{}{}'. Try using the Firecrawl Search API \
             by setting the FIRECRAWL_API_KEY environment variable for full web search.",
            DDG_EMPTY_PREFIX,
            data.get("QuerySearchQuery")
                .and_then(Value::as_str)
                .map(|value| clean_result_field(value, MAX_RESULT_FIELD_CHARS))
                .unwrap_or_else(|| "your query".to_string())
        )
    } else {
        truncate_chars(&output, MAX_SEARCH_OUTPUT_CHARS)
    }
}

/// Minimal percent-encoding for URL query parameters.
fn urlencoding_simple(s: &str) -> String {
    let mut encoded = String::new();
    for ch in s.chars() {
        match ch {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '-' | '_' | '.' | '~' => {
                encoded.push(ch);
            }
            ' ' => encoded.push('+'),
            _ => {
                for byte in ch.to_string().as_bytes() {
                    encoded.push_str(&format!("%{:02X}", byte));
                }
            }
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::task::JoinHandle;

    #[derive(Debug)]
    pub(super) struct CapturedRequest {
        pub(super) method: String,
        pub(super) target: String,
        pub(super) headers: HashMap<String, String>,
        pub(super) body: Vec<u8>,
    }

    async fn read_mock_request(stream: &mut TcpStream) -> Result<CapturedRequest, String> {
        let mut bytes = Vec::new();
        let mut chunk = [0_u8; 4096];
        let header_end = loop {
            let read = stream
                .read(&mut chunk)
                .await
                .map_err(|error| format!("read mock request: {error}"))?;
            if read == 0 {
                return Err("mock client closed before sending headers".to_string());
            }
            bytes.extend_from_slice(&chunk[..read]);
            if let Some(position) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
                break position + 4;
            }
            if bytes.len() > 64 * 1024 {
                return Err("mock request headers exceeded 64 KiB".to_string());
            }
        };

        let header_text = std::str::from_utf8(&bytes[..header_end])
            .map_err(|error| format!("mock request headers were not UTF-8: {error}"))?;
        let mut lines = header_text.split("\r\n");
        let request_line = lines
            .next()
            .ok_or_else(|| "mock request had no request line".to_string())?;
        let mut request_parts = request_line.split_whitespace();
        let method = request_parts
            .next()
            .ok_or_else(|| "mock request had no method".to_string())?
            .to_string();
        let target = request_parts
            .next()
            .ok_or_else(|| "mock request had no target".to_string())?
            .to_string();
        let headers = lines
            .filter(|line| !line.is_empty())
            .filter_map(|line| {
                let (name, value) = line.split_once(':')?;
                Some((name.to_ascii_lowercase(), value.trim().to_string()))
            })
            .collect::<HashMap<_, _>>();
        let content_length = headers
            .get("content-length")
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(0);
        while bytes.len() < header_end + content_length {
            let read = stream
                .read(&mut chunk)
                .await
                .map_err(|error| format!("read mock request body: {error}"))?;
            if read == 0 {
                return Err("mock client closed before sending the body".to_string());
            }
            bytes.extend_from_slice(&chunk[..read]);
        }

        Ok(CapturedRequest {
            method,
            target,
            headers,
            body: bytes[header_end..header_end + content_length].to_vec(),
        })
    }

    pub(super) async fn spawn_http_mock(
        responses: Vec<(u16, String)>,
    ) -> (String, JoinHandle<Result<Vec<CapturedRequest>, String>>) {
        let responses = responses
            .into_iter()
            .map(|(status, body)| (status, Vec::new(), body))
            .collect();
        spawn_http_mock_with_headers(responses).await
    }

    pub(super) async fn spawn_http_mock_with_headers(
        responses: Vec<(u16, Vec<(String, String)>, String)>,
    ) -> (String, JoinHandle<Result<Vec<CapturedRequest>, String>>) {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind local HTTP mock");
        let address = listener.local_addr().expect("read local HTTP mock address");
        let handle = tokio::spawn(async move {
            let mut requests = Vec::with_capacity(responses.len());
            for (status, headers, body) in responses {
                let (mut stream, _) = listener
                    .accept()
                    .await
                    .map_err(|error| format!("accept mock request: {error}"))?;
                let request = read_mock_request(&mut stream).await?;
                let reason = if status == 200 { "OK" } else { "Error" };
                let extra_headers = headers
                    .iter()
                    .map(|(name, value)| format!("{name}: {value}\r\n"))
                    .collect::<String>();
                let response = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\n{extra_headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream
                    .write_all(response.as_bytes())
                    .await
                    .map_err(|error| format!("write mock response: {error}"))?;
                requests.push(request);
            }
            Ok(requests)
        });
        (format!("http://{address}"), handle)
    }

    #[test]
    fn searxng_url_list_normalizes_dedupes_and_rejects_bad_entries() {
        let parsed = parse_searxng_url_list(
            " http://one.example:8765/ , , http://two.example:8765 , http://one.example:8765 ",
        )
        .expect("valid list");
        assert_eq!(
            parsed,
            vec![
                "http://one.example:8765".to_string(),
                "http://two.example:8765".to_string()
            ]
        );
        assert!(parse_searxng_url_list("  , ")
            .expect("empty list")
            .is_empty());

        for bad in [
            "ftp://one.example",
            "http://user:pass@one.example",
            "http://one.example?q=1",
            "http://one.example#frag",
            "not-a-url",
        ] {
            let error = parse_searxng_url_list(bad).expect_err("must reject invalid URL");
            assert!(error.contains("Invalid SearXNG URL"), "{error}");
        }
        // One bad entry rejects the whole list instead of dropping it.
        assert!(parse_searxng_url_list("http://good.example, ftp://bad.example").is_err());
    }

    #[test]
    fn input_parsing_is_lenient_to_float_and_string_numbers() {
        // Regression: models routinely emit `"num_results": 5.0` (a JSON
        // float), which a strict usize field rejected with
        // `invalid type: floating point \`5.0\`, expected usize`, failing
        // every search that passed an explicit count.
        let p: WebSearchInput = serde_json::from_value(json!({ "query": "q", "num_results": 5.0 }))
            .expect("5.0 must parse");
        assert_eq!(p.num_results, 5);

        let p: WebSearchInput = serde_json::from_value(json!({ "query": "q", "num_results": "8" }))
            .expect("numeric string must parse");
        assert_eq!(p.num_results, 8);

        let p: WebSearchInput = serde_json::from_value(json!({ "query": "q", "num_results": 4.7 }))
            .expect("float rounds");
        assert_eq!(p.num_results, 5);

        let p: WebSearchInput =
            serde_json::from_value(json!({ "query": "q" })).expect("missing uses default");
        assert_eq!(p.num_results, 5);

        let p: WebSearchInput =
            serde_json::from_value(json!({ "query": "q", "num_results": null }))
                .expect("null uses default");
        assert_eq!(p.num_results, 5);

        let p: WebSearchInput =
            serde_json::from_value(json!({ "query": "q", "num_results": "several" }))
                .expect("garbage falls back");
        assert_eq!(p.num_results, 5);
    }

    #[test]
    fn key_fingerprint_and_label_never_expose_the_key() {
        let key = "fc-secret-key-123456789";
        let fingerprint = firecrawl_key_fingerprint(key);
        let label = firecrawl_key_label(key);

        assert!(fingerprint.starts_with("sha256:"));
        assert!(!fingerprint.contains(key));
        assert!(label.starts_with("fc-"));
        assert!(!label.contains(key));
        assert_eq!(fingerprint, firecrawl_key_fingerprint(key));
    }

    #[test]
    fn preferred_backend_uses_environment_before_config() {
        assert_eq!(
            preferred_backend_from_values(Some(" FIRECRAWL "), "duckduckgo"),
            Some("firecrawl".to_string())
        );
        assert_eq!(
            preferred_backend_from_values(None, "firecrawl"),
            Some("firecrawl".to_string())
        );
        assert_eq!(preferred_backend_from_values(None, "auto"), None);
        assert_eq!(
            parse_comma_separated(" https://one.example, ,https://two.example "),
            vec!["https://one.example", "https://two.example"]
        );
    }

    #[test]
    fn firecrawl_key_pool_merges_legacy_credential_and_rotation_keys() {
        let mut store = clawde_core::AuthStore::default();
        store.credentials.insert(
            "firecrawl".to_string(),
            clawde_core::StoredCredential::ApiKey {
                key: "legacy-firecrawl-key-123456".to_string(),
            },
        );
        store.keys.insert(
            "firecrawl".to_string(),
            vec![
                "rotation-firecrawl-key-123456".to_string(),
                " legacy-firecrawl-key-123456 ".to_string(),
                "second-firecrawl-key-123456".to_string(),
            ],
        );

        assert_eq!(
            collect_firecrawl_keys_from_store(&store),
            vec![
                "legacy-firecrawl-key-123456",
                "rotation-firecrawl-key-123456",
                "second-firecrawl-key-123456",
            ]
        );
    }

    #[test]
    fn legacy_cooldown_entry_deserializes_without_retaining_plaintext_shape() {
        let entry: FirecrawlCooldownEntry = serde_json::from_value(json!({
            "key": "legacy-secret",
            "cooldown_until_secs": 123,
            "reason": "rate limited"
        }))
        .expect("legacy cooldown entry should remain readable");
        assert_eq!(entry.key_id, "legacy-secret");
        assert_eq!(
            firecrawl_key_fingerprint(&entry.key_id),
            firecrawl_key_fingerprint("legacy-secret")
        );
    }

    #[test]
    fn unsuccessful_firecrawl_envelope_is_reported() {
        let response = json!({"success": false, "error": "request timed out"});
        assert_eq!(
            firecrawl_response_error(&response).as_deref(),
            Some("request timed out")
        );
        assert!(firecrawl_response_error(&json!({"data": {"web": []}})).is_none());
    }

    #[test]
    fn firecrawl_retry_statuses_include_transient_server_errors() {
        assert!(is_retryable_firecrawl_status(401));
        assert!(is_retryable_firecrawl_status(408));
        assert!(is_retryable_firecrawl_status(429));
        assert!(is_retryable_firecrawl_status(503));
        assert!(!is_retryable_firecrawl_status(400));
    }

    #[test]
    fn remote_result_text_is_sanitized_and_bounded() {
        let cleaned = clean_result_field("title\u{1b}[31m\nwith\tcontrol", 30);
        assert_eq!(cleaned, "title[31m with control");
        assert_eq!(truncate_chars("abcdef", 3), "abc…");
    }

    #[test]
    fn ddg_results_are_sanitized_and_bounded_control() {
        let response = json!({
            "Abstract": "Answer with control",
            "AbstractSource": "Source",
            "AbstractURL": "https://example.com",
            "RelatedTopics": []
        });
        let output = format_ddg_results(&response, 5);
        assert!(output.contains("Answer"));
        assert!(!output.contains(char::from_u32(27).unwrap()));
        assert!(output.chars().count() <= MAX_SEARCH_OUTPUT_CHARS);
    }

    fn test_query(text: &str, num_results: usize) -> SearxngQuery {
        SearxngQuery {
            query: text.to_string(),
            num_results,
            language: None,
            categories: None,
            engines: None,
            pageno: 1,
            time_range: None,
            safesearch: 0,
            mode: SearchMode::General,
        }
    }

    #[test]
    fn resolve_search_config_prefers_env_and_normalizes_persisted_urls() {
        let mut settings = Settings::default();
        settings.preferred_search_backend = "searxng".to_string();
        settings.searxng_urls = vec![
            " http://persisted.example:8765/ ".to_string(),
            " https://second.example/searx// ".to_string(),
            "ftp://ignored.example".to_string(),
            "https://user:pass@ignored.example".to_string(),
            "https://query.example/?x=1".to_string(),
        ];
        let persisted = resolve_search_config(None, None, &settings);
        assert_eq!(persisted.preferred_backend.as_deref(), Some("searxng"));
        assert_eq!(
            persisted.searxng_urls,
            vec![
                "http://persisted.example:8765".to_string(),
                "https://second.example/searx".to_string()
            ]
        );

        let auto = resolve_search_config(Some("auto"), None, &settings);
        assert_eq!(auto.preferred_backend, None);
        assert_eq!(auto.searxng_urls, persisted.searxng_urls);

        let env_override = resolve_search_config(
            Some(" firecrawl "),
            Some("http://env.example:8765///"),
            &settings,
        );
        assert_eq!(env_override.preferred_backend.as_deref(), Some("firecrawl"));
        assert_eq!(
            env_override.searxng_urls,
            vec!["http://env.example:8765".to_string()]
        );

        let empty_env = resolve_search_config(None, Some("  "), &settings);
        assert_eq!(empty_env.searxng_urls, persisted.searxng_urls);
    }

    #[test]
    fn private_network_mode_forces_strict_searxng() {
        let resolved = ResolvedSearchConfig {
            preferred_backend: None,
            searxng_urls: vec!["http://searx.example:8765".to_string()],
        };
        let private = apply_network_mode_to_search_config(
            resolved.clone(),
            clawde_core::NetworkMode::Private,
        );
        assert_eq!(private.preferred_backend.as_deref(), Some("searxng"));
        assert_eq!(private.searxng_urls, resolved.searxng_urls);

        let public =
            apply_network_mode_to_search_config(resolved.clone(), clawde_core::NetworkMode::Public);
        assert_eq!(public.preferred_backend, None);

        let firecrawl = ResolvedSearchConfig {
            preferred_backend: Some("firecrawl".to_string()),
            searxng_urls: resolved.searxng_urls.clone(),
        };
        let forced =
            apply_network_mode_to_search_config(firecrawl, clawde_core::NetworkMode::Private);
        assert_eq!(forced.preferred_backend.as_deref(), Some("searxng"));
    }

    #[test]
    fn check_backend_configured_with_settings_uses_persisted_searxng_urls() {
        let mut settings = Settings::default();
        settings.searxng_urls = vec!["http://192.168.1.55:8765".to_string()];
        assert!(check_backend_configured_with_settings("searxng", &settings).is_ok());

        let env_set = std::env::var("SEARXNG_URL")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .is_some();
        if !env_set {
            let error = check_backend_configured_with_settings("searxng", &Settings::default())
                .expect_err("empty settings must miss a SearXNG endpoint");
            assert!(error.contains("searxngUrls"));
            assert!(error.contains("SEARXNG_URL"));
        }
        assert!(check_backend_configured_with_settings("auto", &Settings::default()).is_ok());
        assert!(check_backend_configured_with_settings("bogus", &Settings::default()).is_err());
    }

    #[test]
    fn search_input_accepts_extended_filters_and_clamps() {
        let input: WebSearchInput = serde_json::from_value(json!({
            "query": " rust ",
            "num_results": 50,
            "language": " en ",
            "categories": " general ",
            "engines": " yahoo ",
            "pageno": "12",
            "time_range": "WEEK",
            "safesearch": "5"
        }))
        .expect("extended input parses");
        let query = input.to_searxng_query().expect("query builds");
        assert_eq!(query.query, "rust");
        assert_eq!(query.num_results, 10);
        assert_eq!(query.language.as_deref(), Some("en"));
        assert_eq!(query.categories.as_deref(), Some("general"));
        assert_eq!(query.engines.as_deref(), Some("yahoo"));
        assert_eq!(query.pageno, 10);
        assert_eq!(query.time_range.as_deref(), Some("week"));
        assert_eq!(query.safesearch, 2);

        let bad: WebSearchInput =
            serde_json::from_value(json!({"query": "x", "time_range": "decade"}))
                .expect("struct parses");
        assert!(bad
            .to_searxng_query()
            .expect_err("bad range")
            .contains("time_range"));
        let blank: WebSearchInput =
            serde_json::from_value(json!({"query": "   "})).expect("struct parses");
        assert!(blank.to_searxng_query().is_err());
    }

    #[test]
    fn search_modes_parse_auto_classify_and_apply_defaults() {
        let bad: WebSearchInput =
            serde_json::from_value(json!({"query": "x", "mode": "deep"})).expect("parses");
        assert!(bad
            .to_searxng_query()
            .expect_err("bad mode")
            .contains("mode"));

        let classify = |text: &str| {
            let input: WebSearchInput =
                serde_json::from_value(json!({"query": text})).expect("input parses");
            input.to_searxng_query().expect("query builds").mode
        };
        assert_eq!(classify("rust async"), SearchMode::General);
        assert_eq!(classify("example site:docs.rs"), SearchMode::General);
        assert_eq!(classify("rust api reference"), SearchMode::Docs);
        assert_eq!(classify("rust latest release"), SearchMode::News);
        assert_eq!(
            classify("what is the capital of france"),
            SearchMode::Lookup
        );

        let news: WebSearchInput = serde_json::from_value(json!({
            "query": "rust latest release",
            "mode": "auto"
        }))
        .expect("news input parses");
        let news_query = news.to_searxng_query().expect("news query builds");
        assert_eq!(news_query.mode, SearchMode::News);
        assert_eq!(news_query.time_range.as_deref(), Some("week"));

        let explicit_range: WebSearchInput = serde_json::from_value(json!({
            "query": "rust release",
            "mode": "news",
            "time_range": "day"
        }))
        .expect("explicit range parses");
        let explicit_range_query = explicit_range.to_searxng_query().expect("query builds");
        assert_eq!(explicit_range_query.time_range.as_deref(), Some("day"));

        let images: WebSearchInput =
            serde_json::from_value(json!({"query": "rust logo", "mode": "images"}))
                .expect("images input parses");
        let images_query = images.to_searxng_query().expect("images query builds");
        assert_eq!(images_query.mode, SearchMode::Images);
        assert_eq!(images_query.categories.as_deref(), Some("images"));
        assert_eq!(
            images_query.engines.as_deref(),
            Some("wikicommons.images,tineye")
        );

        let explicit_filters: WebSearchInput = serde_json::from_value(json!({
            "query": "rust logo",
            "mode": "images",
            "categories": "general",
            "engines": "bing"
        }))
        .expect("explicit filters parse");
        let explicit_query = explicit_filters.to_searxng_query().expect("query builds");
        assert_eq!(explicit_query.categories.as_deref(), Some("general"));
        assert_eq!(explicit_query.engines.as_deref(), Some("bing"));

        let lookup: WebSearchInput =
            serde_json::from_value(json!({"query": "what is rust", "mode": "lookup"}))
                .expect("lookup input parses");
        let lookup_query = lookup.to_searxng_query().expect("lookup query builds");
        assert_eq!(lookup_query.categories, None);
        assert_eq!(lookup_query.engines, None);
        assert_eq!(lookup_query.time_range, None);
    }

    #[tokio::test]
    async fn news_mode_uses_default_time_range_and_labels_output() {
        let (searx_url, server) = spawn_http_mock(vec![(
            200,
            json!({
                "results": [{
                    "title": "Fresh release",
                    "url": "https://example.com/fresh",
                    "content": "ok"
                }]
            })
            .to_string(),
        )])
        .await;
        let resolved = ResolvedSearchConfig {
            preferred_backend: Some("searxng".to_string()),
            searxng_urls: vec![searx_url],
        };
        let no_keys: Vec<String> = Vec::new();
        let execution = SearchExecution {
            firecrawl_keys: &no_keys,
            firecrawl_endpoint: "http://127.0.0.1:1/v2/search",
            firecrawl_persist_state: false,
            duckduckgo_endpoint: "http://127.0.0.1:1",
        };
        let input: WebSearchInput = serde_json::from_value(json!({
            "query": "rust latest release",
            "mode": "auto",
            "num_results": 3
        }))
        .expect("input parses");
        let query = input.to_searxng_query().expect("query builds");
        let result = execute_search(&query, &resolved, &execution).await;
        assert!(!result.is_error, "unexpected error: {}", result.content);
        assert!(result.content.contains("[via SearXNG] (mode: news)"));
        assert!(result.content.contains("Fresh release"));
        let requests = server
            .await
            .expect("mock joins")
            .expect("mock captures request");
        assert!(
            requests[0].target.contains("time_range=week"),
            "missing default time range: {}",
            requests[0].target
        );
    }

    #[tokio::test]
    async fn auto_falls_back_after_healthy_empty_and_firecrawl_empty_to_duckduckgo() {
        let (searx_url, searx_server) =
            spawn_http_mock(vec![(200, json!({"results": []}).to_string())]).await;
        let (firecrawl_base, firecrawl_server) = spawn_http_mock(vec![(
            200,
            json!({"success": true, "data": {"web": []}}).to_string(),
        )])
        .await;
        let (ddg_url, ddg_server) = spawn_http_mock(vec![(
            200,
            json!({
                "Abstract": "Fallback answer",
                "AbstractSource": "Mock",
                "AbstractURL": "https://example.com/answer",
                "RelatedTopics": []
            })
            .to_string(),
        )])
        .await;
        let resolved = ResolvedSearchConfig {
            preferred_backend: None,
            searxng_urls: vec![searx_url],
        };
        let keys = vec!["local-search-key-empty-fallback-123456".to_string()];
        let firecrawl_endpoint = format!("{firecrawl_base}/v2/search");
        let execution = SearchExecution {
            firecrawl_keys: &keys,
            firecrawl_endpoint: &firecrawl_endpoint,
            firecrawl_persist_state: false,
            duckduckgo_endpoint: &ddg_url,
        };
        let result = execute_search(&test_query("fallback", 3), &resolved, &execution).await;
        assert!(!result.is_error, "unexpected error: {}", result.content);
        assert!(result.content.contains("Fallback answer"));

        let searx_requests = searx_server
            .await
            .expect("SearXNG mock joins")
            .expect("SearXNG mock captures");
        assert_eq!(searx_requests.len(), 1);
        let firecrawl_requests = firecrawl_server
            .await
            .expect("Firecrawl mock joins")
            .expect("Firecrawl mock captures");
        assert_eq!(firecrawl_requests.len(), 1);
        let ddg_requests = ddg_server
            .await
            .expect("DDG mock joins")
            .expect("DDG mock captures");
        assert_eq!(ddg_requests.len(), 1);
    }

    #[tokio::test]
    async fn auto_falls_back_after_degraded_while_strict_preserves_diagnostics() {
        let degraded_body = json!({
            "results": [],
            "unresponsive_engines": [["keenable", "Suspended: access denied"]]
        })
        .to_string();

        let (searx_url, searx_server) = spawn_http_mock(vec![(200, degraded_body.clone())]).await;
        let (firecrawl_base, firecrawl_server) = spawn_http_mock(vec![(
            200,
            json!({"success": true, "data": {"web": []}}).to_string(),
        )])
        .await;
        let (ddg_url, ddg_server) = spawn_http_mock(vec![(
            200,
            json!({
                "Abstract": "Fallback answer",
                "AbstractSource": "Mock",
                "AbstractURL": "https://example.com/answer",
                "RelatedTopics": []
            })
            .to_string(),
        )])
        .await;
        let resolved = ResolvedSearchConfig {
            preferred_backend: None,
            searxng_urls: vec![searx_url],
        };
        let keys = vec!["local-search-key-degraded-fallback-123456".to_string()];
        let firecrawl_endpoint = format!("{firecrawl_base}/v2/search");
        let execution = SearchExecution {
            firecrawl_keys: &keys,
            firecrawl_endpoint: &firecrawl_endpoint,
            firecrawl_persist_state: false,
            duckduckgo_endpoint: &ddg_url,
        };
        let result = execute_search(&test_query("degraded", 3), &resolved, &execution).await;
        assert!(!result.is_error, "unexpected error: {}", result.content);
        assert!(result.content.contains("Fallback answer"));
        assert_eq!(
            searx_server
                .await
                .expect("SearXNG joins")
                .expect("captures")
                .len(),
            1
        );
        assert_eq!(
            firecrawl_server
                .await
                .expect("Firecrawl joins")
                .expect("captures")
                .len(),
            1
        );
        assert_eq!(
            ddg_server
                .await
                .expect("DDG joins")
                .expect("captures")
                .len(),
            1
        );

        let (strict_url, strict_server) = spawn_http_mock(vec![(200, degraded_body)]).await;
        let strict_resolved = ResolvedSearchConfig {
            preferred_backend: Some("searxng".to_string()),
            searxng_urls: vec![strict_url],
        };
        let no_keys: Vec<String> = Vec::new();
        let strict_execution = SearchExecution {
            firecrawl_keys: &no_keys,
            firecrawl_endpoint: "http://127.0.0.1:1/v2/search",
            firecrawl_persist_state: false,
            duckduckgo_endpoint: "http://127.0.0.1:1",
        };
        let strict = execute_search(
            &test_query("degraded", 3),
            &strict_resolved,
            &strict_execution,
        )
        .await;
        assert!(
            !strict.is_error,
            "strict degraded is diagnostic: {}",
            strict.content
        );
        assert!(strict.content.contains("degraded"));
        assert!(strict.content.contains("keenable"));
        assert!(strict.content.contains("blocked"));
        assert!(strict.content.contains("access denied"));
        assert!(!strict.content.contains("No results found."));
        assert_eq!(
            strict_server
                .await
                .expect("strict mock joins")
                .expect("captures")
                .len(),
            1
        );

        let (empty_url, empty_server) =
            spawn_http_mock(vec![(200, json!({"results": []}).to_string())]).await;
        let empty_resolved = ResolvedSearchConfig {
            preferred_backend: Some("searxng".to_string()),
            searxng_urls: vec![empty_url],
        };
        let empty =
            execute_search(&test_query("empty", 3), &empty_resolved, &strict_execution).await;
        assert!(!empty.is_error);
        assert!(empty.content.contains("No results found."));
        assert_eq!(
            empty_server
                .await
                .expect("empty mock joins")
                .expect("captures")
                .len(),
            1
        );

        let (failed_url, failed_server) =
            spawn_http_mock(vec![(500, "secret body".to_string())]).await;
        let failed_resolved = ResolvedSearchConfig {
            preferred_backend: Some("searxng".to_string()),
            searxng_urls: vec![failed_url],
        };
        let failed = execute_search(
            &test_query("failed", 3),
            &failed_resolved,
            &strict_execution,
        )
        .await;
        assert!(failed.is_error);
        assert!(failed.content.contains("status 500"));
        assert!(!failed.content.contains("secret body"));
        assert!(!failed.content.contains("http://"));
        assert_eq!(
            failed_server
                .await
                .expect("failed mock joins")
                .expect("captures")
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn partial_unresponsive_results_stop_auto_fallback() {
        let (searx_url, searx_server) = spawn_http_mock(vec![(
            200,
            json!({
                "results": [{
                    "title": "Partial result",
                    "url": "https://example.com/partial",
                    "content": "kept"
                }],
                "unresponsive_engines": [["keenable", "Suspended: access denied"]]
            })
            .to_string(),
        )])
        .await;
        let resolved = ResolvedSearchConfig {
            preferred_backend: None,
            searxng_urls: vec![searx_url],
        };
        let no_keys: Vec<String> = Vec::new();
        let execution = SearchExecution {
            firecrawl_keys: &no_keys,
            firecrawl_endpoint: "http://127.0.0.1:1/v2/search",
            firecrawl_persist_state: false,
            duckduckgo_endpoint: "http://127.0.0.1:1",
        };
        let result = execute_search(&test_query("partial", 3), &resolved, &execution).await;
        assert!(!result.is_error, "unexpected error: {}", result.content);
        assert!(result.content.contains("Partial result"));
        assert!(result.content.contains("Partial failures:"));
        assert!(result.content.contains("keenable"));
        assert_eq!(
            searx_server
                .await
                .expect("partial mock joins")
                .expect("captures")
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn auto_uses_persisted_searxng_endpoints_without_env_override() {
        let (searx_url, searx_server) = spawn_http_mock(vec![(
            200,
            json!({
                "results": [{
                    "title": "Persisted endpoint",
                    "url": "https://example.com/persisted",
                    "content": "ok"
                }]
            })
            .to_string(),
        )])
        .await;
        let mut settings = Settings::default();
        settings.searxng_urls = vec![format!("{searx_url}/")];
        let resolved = resolve_search_config(None, None, &settings);
        assert!(resolved.preferred_backend.is_none());
        assert_eq!(resolved.searxng_urls, vec![searx_url]);
        let no_keys: Vec<String> = Vec::new();
        let execution = SearchExecution {
            firecrawl_keys: &no_keys,
            firecrawl_endpoint: "http://127.0.0.1:1/v2/search",
            firecrawl_persist_state: false,
            duckduckgo_endpoint: "http://127.0.0.1:1",
        };
        let result = execute_search(&test_query("persisted", 2), &resolved, &execution).await;
        assert!(!result.is_error, "unexpected error: {}", result.content);
        assert!(result.content.contains("[via SearXNG]"));
        assert!(result.content.contains("Persisted endpoint"));
        assert_eq!(
            searx_server
                .await
                .expect("persisted mock joins")
                .expect("captures")
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn firecrawl_request_and_response_use_local_http_mock() {
        let (base_url, server) = spawn_http_mock(vec![(
            200,
            json!({
                "success": true,
                "data": {
                    "web": [{
                        "title": "Firecrawl HTTP",
                        "url": "https://example.com/firecrawl",
                        "description": "A local Firecrawl fixture"
                    }]
                }
            })
            .to_string(),
        )])
        .await;
        let endpoint = format!("{base_url}/v2/search");
        let key = "local-firecrawl-key-success-123456";
        let result = search_firecrawl_at("rust async", 3, &[key], &endpoint, false).await;
        assert!(
            !result.is_error,
            "unexpected Firecrawl error: {}",
            result.content
        );
        assert!(result.content.contains("[via Firecrawl]"));
        assert!(result.content.contains("Firecrawl HTTP"));

        let requests = server
            .await
            .expect("Firecrawl mock task should join")
            .expect("Firecrawl mock should capture request");
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, "POST");
        assert_eq!(requests[0].target, "/v2/search");
        assert_eq!(
            requests[0].headers.get("authorization").map(String::as_str),
            Some("Bearer local-firecrawl-key-success-123456")
        );
        let body: Value = serde_json::from_slice(&requests[0].body).expect("valid JSON body");
        assert_eq!(
            body.get("query").and_then(Value::as_str),
            Some("rust async")
        );
        assert_eq!(body.get("limit").and_then(Value::as_u64), Some(3));
    }

    #[tokio::test]
    async fn firecrawl_http_5xx_rotates_to_the_next_key() {
        let (base_url, server) = spawn_http_mock(vec![
            (503, "temporary failure".to_string()),
            (
                200,
                json!({
                    "success": true,
                    "data": {
                        "web": [{
                            "title": "Recovered",
                            "url": "https://example.com/recovered",
                            "description": "Second key succeeded"
                        }]
                    }
                })
                .to_string(),
            ),
        ])
        .await;
        let endpoint = format!("{base_url}/v2/search");
        let first_key = "local-firecrawl-key-first-123456";
        let second_key = "local-firecrawl-key-second-123456";
        let result =
            search_firecrawl_at("retry me", 1, &[first_key, second_key], &endpoint, false).await;
        assert!(
            !result.is_error,
            "unexpected Firecrawl error: {}",
            result.content
        );
        assert!(result.content.contains("Recovered"));

        let requests = server
            .await
            .expect("Firecrawl retry mock task should join")
            .expect("Firecrawl retry mock should capture requests");
        assert_eq!(requests.len(), 2);
        assert_eq!(
            requests[0].headers.get("authorization").map(String::as_str),
            Some("Bearer local-firecrawl-key-first-123456")
        );
        assert_eq!(
            requests[1].headers.get("authorization").map(String::as_str),
            Some("Bearer local-firecrawl-key-second-123456")
        );
    }

    #[tokio::test]
    async fn firecrawl_http_408_rotates_to_the_next_key() {
        let (base_url, server) = spawn_http_mock(vec![
            (408, "request timed out".to_string()),
            (
                200,
                json!({
                    "success": true,
                    "data": {
                        "web": [{
                            "title": "Recovered after timeout",
                            "url": "https://example.com/timeout-recovered",
                            "description": "Second key succeeded after a retryable timeout"
                        }]
                    }
                })
                .to_string(),
            ),
        ])
        .await;
        let endpoint = format!("{base_url}/v2/search");
        let first_key = "local-firecrawl-key-timeout-123456";
        let second_key = "local-firecrawl-key-timeout2-123456";
        let result = search_firecrawl_at(
            "retry timeout",
            1,
            &[first_key, second_key],
            &endpoint,
            false,
        )
        .await;
        assert!(
            !result.is_error,
            "unexpected Firecrawl error: {}",
            result.content
        );
        assert!(result.content.contains("Recovered after timeout"));

        let requests = server
            .await
            .expect("Firecrawl timeout mock should join")
            .expect("Firecrawl timeout mock should capture requests");
        assert_eq!(requests.len(), 2);
        assert_eq!(
            requests[0].headers.get("authorization").map(String::as_str),
            Some("Bearer local-firecrawl-key-timeout-123456")
        );
        assert_eq!(
            requests[1].headers.get("authorization").map(String::as_str),
            Some("Bearer local-firecrawl-key-timeout2-123456")
        );

        clear_cooldown(&firecrawl_key_fingerprint(first_key));
    }

    #[tokio::test]
    async fn firecrawl_retry_after_header_controls_cooldown() {
        let (base_url, server) = spawn_http_mock_with_headers(vec![(
            429,
            vec![("Retry-After".to_string(), "60".to_string())],
            "rate limited".to_string(),
        )])
        .await;
        let endpoint = format!("{base_url}/v2/search");
        let key = "local-firecrawl-key-retry-after-123456";
        let started = Instant::now();
        let result = search_firecrawl_at("retry-after", 1, &[key], &endpoint, false).await;
        assert!(result.is_error);
        let cooldown =
            cooldown_until(&firecrawl_key_fingerprint(key)).expect("429 should record a cooldown");
        assert!(cooldown.saturating_duration_since(started) >= Duration::from_secs(59));
        clear_cooldown(&firecrawl_key_fingerprint(key));

        let requests = server
            .await
            .expect("Retry-After mock task should join")
            .expect("Retry-After mock should capture request");
        assert_eq!(requests.len(), 1);
    }

    #[tokio::test]
    async fn firecrawl_malformed_http_response_is_reported() {
        let (base_url, server) = spawn_http_mock(vec![(200, "not-json".to_string())]).await;
        let endpoint = format!("{base_url}/v2/search");
        let result = search_firecrawl_at(
            "malformed",
            1,
            &["local-firecrawl-key-malformed-123456"],
            &endpoint,
            false,
        )
        .await;
        assert!(result.is_error);
        assert!(result
            .content
            .contains("Failed to parse Firecrawl response"));
        server
            .await
            .expect("Firecrawl malformed mock task should join")
            .expect("Firecrawl malformed mock should capture request");
    }

    #[test]
    fn firecrawl_results_match_v2_response_and_are_bounded() {
        let response = json!({
            "success": true,
            "data": {
                "web": [{
                    "title": "A\nTitle",
                    "url": "https://example.com",
                    "description": "A useful result"
                }]
            }
        });
        let output = format_firecrawl_results(&response, 5);
        assert!(output.contains("**A Title**"));
        assert!(output.contains("https://example.com"));
        assert!(output.contains("A useful result"));
        assert!(output.chars().count() <= MAX_SEARCH_OUTPUT_CHARS);
    }
}
