// Typed SearXNG transport, response classification, and formatting.
//
// One shared client, one overall 12 s deadline per tool call, a process-wide
// two-request semaphore, and in-flight coalescing for identical searches.

use super::{
    clean_result_field, normalize_searxng_base_url, truncate_chars, SearchMode,
    MAX_RESULT_FIELD_CHARS, MAX_SEARCH_OUTPUT_CHARS,
};
use serde::{Deserialize, Deserializer};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::{watch, Semaphore};

pub(super) const SEARXNG_HTTP_TIMEOUT: Duration = Duration::from_secs(12);
pub(super) const SEARXNG_OVERALL_TIMEOUT: Duration = Duration::from_secs(12);
pub(super) const MAX_RESULTS_PER_DOMAIN: usize = 2;

/// Query parameters for one native SearXNG search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SearxngQuery {
    pub query: String,
    pub num_results: usize,
    pub language: Option<String>,
    pub categories: Option<String>,
    pub engines: Option<String>,
    pub pageno: usize,
    pub time_range: Option<String>,
    pub safesearch: u8,
    pub mode: SearchMode,
}

/// One SearXNG result row. Unused fields stay optional/defaulted.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub(super) struct SearxngResult {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub engine: Option<String>,
    #[serde(default)]
    pub engines: Vec<String>,
    #[serde(default, rename = "publishedDate")]
    pub published_date: Option<String>,
    #[serde(default)]
    pub pubdate: Option<String>,
    #[serde(default)]
    pub score: Option<f64>,
    #[serde(default)]
    pub category: Option<String>,
}

impl SearxngResult {
    fn engine_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        if let Some(engine) = self.engine.as_deref() {
            let cleaned = clean_result_field(engine, 80);
            if !cleaned.is_empty() {
                names.push(cleaned);
            }
        }
        for engine in &self.engines {
            let cleaned = clean_result_field(engine, 80);
            if !cleaned.is_empty() && !names.contains(&cleaned) {
                names.push(cleaned);
            }
        }
        names
    }

    fn published(&self) -> Option<String> {
        [self.published_date.as_deref(), self.pubdate.as_deref()]
            .into_iter()
            .flatten()
            .map(str::trim)
            .find(|value| !value.is_empty())
            .map(|value| clean_result_field(value, 80))
    }
}

/// An answer block. SearXNG returns objects in current releases, but older
/// engines answered with a bare string, so both shapes are typed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct SearxngAnswer {
    pub answer: String,
    pub url: Option<String>,
    pub engine: Option<String>,
}

#[derive(Deserialize)]
struct SearxngAnswerObject {
    #[serde(default)]
    answer: String,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    engine: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum SearxngAnswerRepr {
    Text(String),
    Object(SearxngAnswerObject),
}

impl<'de> Deserialize<'de> for SearxngAnswer {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Ok(match SearxngAnswerRepr::deserialize(deserializer)? {
            SearxngAnswerRepr::Text(answer) => SearxngAnswer {
                answer,
                url: None,
                engine: None,
            },
            SearxngAnswerRepr::Object(object) => SearxngAnswer {
                answer: if object.answer.is_empty() {
                    object.content.unwrap_or_default()
                } else {
                    object.answer
                },
                url: object.url,
                engine: object.engine,
            },
        })
    }
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub(super) struct SearxngInfoboxLink {
    #[serde(default)]
    pub(super) title: String,
    #[serde(default)]
    pub(super) url: String,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub(super) struct SearxngInfobox {
    #[serde(default, rename = "infobox")]
    pub title: String,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub engine: Option<String>,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub urls: Vec<SearxngInfoboxLink>,
}

impl SearxngInfobox {
    fn link(&self) -> Option<&str> {
        self.url
            .as_deref()
            .filter(|value| !value.trim().is_empty())
            .or_else(|| {
                self.urls
                    .iter()
                    .map(|link| link.url.as_str())
                    .find(|value| !value.trim().is_empty())
            })
            .or_else(|| self.id.as_deref().filter(|value| !value.trim().is_empty()))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct UnresponsiveEngine {
    pub engine: String,
    pub message: String,
}

impl<'de> Deserialize<'de> for UnresponsiveEngine {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let (engine, message) = <(String, String)>::deserialize(deserializer)?;
        Ok(Self { engine, message })
    }
}

fn deserialize_answers<'de, D>(deserializer: D) -> Result<Vec<SearxngAnswer>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<Vec<SearxngAnswer>>::deserialize(deserializer)?.unwrap_or_default())
}

fn deserialize_unresponsive<'de, D>(deserializer: D) -> Result<Vec<UnresponsiveEngine>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<Vec<UnresponsiveEngine>>::deserialize(deserializer)?.unwrap_or_default())
}

fn deserialize_string_list<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<Vec<String>>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub(super) struct SearxngResponse {
    #[serde(default)]
    pub results: Vec<SearxngResult>,
    #[serde(default, deserialize_with = "deserialize_answers")]
    pub answers: Vec<SearxngAnswer>,
    #[serde(default)]
    pub infoboxes: Vec<SearxngInfobox>,
    #[serde(default, deserialize_with = "deserialize_string_list")]
    pub suggestions: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_string_list")]
    pub corrections: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_unresponsive")]
    pub unresponsive_engines: Vec<UnresponsiveEngine>,
}

/// Failure class for one unresponsive engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FailureKind {
    Block,
    RateLimited,
    Timeout,
    Parse,
    Other,
}

impl FailureKind {
    fn classify(message: &str) -> Self {
        let lower = message.to_ascii_lowercase();
        if lower.contains("timeout") || lower.contains("timed out") {
            Self::Timeout
        } else if lower.contains("pars") || lower.contains("xpath") {
            Self::Parse
        } else if lower.contains("too many")
            || lower.contains("rate limit")
            || lower.contains("429")
        {
            Self::RateLimited
        } else if lower.contains("access denied")
            || lower.contains("captcha")
            || lower.contains("forbidden")
            || lower.contains("403")
            || lower.contains("402")
            || lower.contains("blocked")
            || lower.contains("cloudflare")
        {
            Self::Block
        } else {
            Self::Other
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Block => "blocked",
            Self::RateLimited => "rate-limited",
            Self::Timeout => "timeout",
            Self::Parse => "parse",
            Self::Other => "other",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct EngineFailure {
    pub engine: String,
    pub kind: FailureKind,
    pub message: String,
}

impl EngineFailure {
    fn from_unresponsive(raw: &UnresponsiveEngine) -> Self {
        let engine = clean_result_field(&raw.engine, 120);
        Self {
            engine: if engine.is_empty() {
                "unknown".to_string()
            } else {
                engine
            },
            kind: FailureKind::classify(&raw.message),
            message: sanitize_failure_message(&raw.message),
        }
    }
}

fn sanitize_failure_message(message: &str) -> String {
    let cleaned = clean_result_field(message, 160);
    cleaned
        .split_whitespace()
        .map(|word| {
            if word.contains("://") || (word.contains('?') && word.contains('=')) {
                "[redacted]"
            } else {
                word
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Explicit SearXNG outcome. `Results` may carry partial engine failures;
/// `Degraded` has no usable content and at least one failing engine.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum SearxngOutcome {
    Results {
        response: SearxngResponse,
        partial_failures: Vec<EngineFailure>,
    },
    HealthyEmpty,
    Degraded {
        failures: Vec<EngineFailure>,
    },
    Failed(String),
}

pub(super) fn classify_response(response: SearxngResponse) -> SearxngOutcome {
    let failures: Vec<EngineFailure> = response
        .unresponsive_engines
        .iter()
        .map(EngineFailure::from_unresponsive)
        .collect();
    let usable = !response.results.is_empty()
        || !response.answers.is_empty()
        || !response.infoboxes.is_empty();
    if usable {
        SearxngOutcome::Results {
            response,
            partial_failures: failures,
        }
    } else if failures.is_empty() {
        SearxngOutcome::HealthyEmpty
    } else {
        SearxngOutcome::Degraded { failures }
    }
}

// ---------------------------------------------------------------------------
// Shared HTTP client, semaphore, and in-flight coalescing
// ---------------------------------------------------------------------------

static SEARXNG_CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
static SEARXNG_SEMAPHORE: OnceLock<std::sync::Arc<Semaphore>> = OnceLock::new();

fn searxng_client() -> Result<&'static reqwest::Client, String> {
    SEARXNG_CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .timeout(SEARXNG_HTTP_TIMEOUT)
                .build()
                .map_err(|_| "Failed to create SearXNG HTTP client".to_string())
        })
        .as_ref()
        .map_err(Clone::clone)
}

fn searxng_semaphore() -> &'static std::sync::Arc<Semaphore> {
    SEARXNG_SEMAPHORE.get_or_init(|| std::sync::Arc::new(Semaphore::new(2)))
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct InflightKey {
    urls: Vec<String>,
    query: String,
    num_results: usize,
    language: Option<String>,
    categories: Option<String>,
    engines: Option<String>,
    pageno: usize,
    time_range: Option<String>,
    safesearch: u8,
}

impl InflightKey {
    fn new(query: &SearxngQuery, urls: &[String]) -> Self {
        Self {
            urls: urls.to_vec(),
            query: query.query.clone(),
            num_results: query.num_results,
            language: query.language.clone(),
            categories: query.categories.clone(),
            engines: query.engines.clone(),
            pageno: query.pageno,
            time_range: query.time_range.clone(),
            safesearch: query.safesearch,
        }
    }
}

struct InflightEntry {
    id: u64,
    tx: watch::Sender<Option<SearxngOutcome>>,
}

struct InflightGuard {
    key: InflightKey,
    id: u64,
}

static SEARXNG_INFLIGHT: OnceLock<Mutex<HashMap<InflightKey, InflightEntry>>> = OnceLock::new();
static SEARXNG_INFLIGHT_SEQ: AtomicU64 = AtomicU64::new(0);

fn inflight_map() -> &'static Mutex<HashMap<InflightKey, InflightEntry>> {
    SEARXNG_INFLIGHT.get_or_init(|| Mutex::new(HashMap::new()))
}

fn lock_inflight() -> std::sync::MutexGuard<'static, HashMap<InflightKey, InflightEntry>> {
    inflight_map()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn remove_inflight(key: &InflightKey, id: u64) {
    let mut map = lock_inflight();
    if map.get(key).is_some_and(|entry| entry.id == id) {
        map.remove(key);
    }
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        remove_inflight(&self.key, self.id);
    }
}

fn sanitize_reqwest_error(error: &reqwest::Error) -> String {
    if error.is_timeout() {
        "SearXNG request timed out".to_string()
    } else if error.is_connect() {
        "SearXNG connection failed".to_string()
    } else if error.is_request() {
        "SearXNG request failed".to_string()
    } else if error.is_decode() {
        "SearXNG response decode failed".to_string()
    } else {
        "SearXNG transport error".to_string()
    }
}

/// Search SearXNG instances in order. Identical in-flight searches coalesce;
/// actual HTTP calls are capped at two process-wide and share one 12 s
/// deadline. Only transport/non-2xx/parse/invalid-endpoint failures rotate to
/// the next configured instance. Never retries the same instance.
pub(super) async fn search_searxng(query: &SearxngQuery, urls: &[String]) -> SearxngOutcome {
    if urls.is_empty() {
        return SearxngOutcome::Failed("No SearXNG endpoint configured".to_string());
    }
    let key = InflightKey::new(query, urls);
    loop {
        let existing = {
            let map = lock_inflight();
            map.get(&key).map(|entry| entry.tx.subscribe())
        };
        if let Some(mut rx) = existing {
            if rx.wait_for(|value| value.is_some()).await.is_ok() {
                let outcome = rx.borrow().as_ref().cloned();
                if let Some(outcome) = outcome {
                    return outcome;
                }
            }
            continue;
        }

        let (tx, _rx) = watch::channel(None);
        let id = SEARXNG_INFLIGHT_SEQ.fetch_add(1, Ordering::Relaxed);
        {
            let mut map = lock_inflight();
            if map.contains_key(&key) {
                continue;
            }
            map.insert(key.clone(), InflightEntry { id, tx: tx.clone() });
        }
        let guard = InflightGuard {
            key: key.clone(),
            id,
        };
        let outcome = execute_searxng_search(query, urls).await;
        remove_inflight(&key, id);
        let _ = tx.send(Some(outcome.clone()));
        drop(guard);
        return outcome;
    }
}

async fn execute_searxng_search(query: &SearxngQuery, urls: &[String]) -> SearxngOutcome {
    let client = match searxng_client() {
        Ok(client) => client,
        Err(message) => return SearxngOutcome::Failed(message),
    };
    let deadline = Instant::now() + SEARXNG_OVERALL_TIMEOUT;
    let safesearch = query.safesearch.to_string();
    let pageno = query.pageno.to_string();
    let mut params: Vec<(&str, &str)> = vec![
        ("q", query.query.as_str()),
        ("format", "json"),
        ("safesearch", safesearch.as_str()),
    ];
    if let Some(language) = query.language.as_deref() {
        params.push(("language", language));
    }
    if let Some(categories) = query.categories.as_deref() {
        params.push(("categories", categories));
    }
    if let Some(engines) = query.engines.as_deref() {
        params.push(("engines", engines));
    }
    if query.pageno > 1 {
        params.push(("pageno", pageno.as_str()));
    }
    if let Some(time_range) = query.time_range.as_deref() {
        params.push(("time_range", time_range));
    }

    let mut last_error = "All SearXNG instances failed.".to_string();
    for raw_base in urls {
        let remaining = match remaining_until(deadline) {
            Some(remaining) => remaining,
            None => return SearxngOutcome::Failed("SearXNG request timed out".to_string()),
        };
        let Some(base) = normalize_searxng_base_url(raw_base) else {
            last_error = "Invalid SearXNG endpoint".to_string();
            continue;
        };

        let permit = match tokio::time::timeout(remaining, searxng_semaphore().acquire()).await {
            Ok(Ok(permit)) => permit,
            Ok(Err(_)) => {
                return SearxngOutcome::Failed("SearXNG request queue unavailable".to_string());
            }
            Err(_) => {
                return SearxngOutcome::Failed(
                    "SearXNG request timed out while waiting for a free request slot".to_string(),
                );
            }
        };
        let remaining = match remaining_until(deadline) {
            Some(remaining) => remaining,
            None => {
                drop(permit);
                return SearxngOutcome::Failed("SearXNG request timed out".to_string());
            }
        };

        let request = client
            .get(format!("{base}/search"))
            .header("Accept", "application/json")
            .query(&params);
        let attempt = async {
            let response = request
                .send()
                .await
                .map_err(|error| sanitize_reqwest_error(&error))?;
            let status = response.status();
            if !status.is_success() {
                return Err(format!(
                    "SearXNG returned status {} (is JSON format enabled in settings.yml?)",
                    status.as_u16()
                ));
            }
            let bytes = response
                .bytes()
                .await
                .map_err(|error| sanitize_reqwest_error(&error))?;
            serde_json::from_slice::<SearxngResponse>(&bytes)
                .map_err(|error| format!("Failed to parse SearXNG response: {error}"))
        };
        let result = tokio::time::timeout(remaining, attempt).await;
        drop(permit);
        match result {
            Ok(Ok(response)) => return classify_response(response),
            Ok(Err(message)) => last_error = message,
            Err(_) => last_error = "SearXNG request timed out".to_string(),
        }
    }
    SearxngOutcome::Failed(last_error)
}

fn remaining_until(deadline: Instant) -> Option<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|remaining| !remaining.is_zero())
}

// ---------------------------------------------------------------------------
// Deterministic formatting
// ---------------------------------------------------------------------------

fn canonicalize_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut url = reqwest::Url::parse(trimmed).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    url.set_fragment(None);
    if url.scheme() == "http" && url.port() == Some(80) {
        let _ = url.set_port(None);
    }
    if url.scheme() == "https" && url.port() == Some(443) {
        let _ = url.set_port(None);
    }
    Some(url.to_string())
}

fn domain_for(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|parsed| parsed.host_str().map(str::to_ascii_lowercase))
        .unwrap_or_default()
}

fn freshness_key(result: &SearxngResult) -> Option<String> {
    let raw = [result.published_date.as_deref(), result.pubdate.as_deref()]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|value| !value.is_empty())?;
    let bytes = raw.as_bytes();
    if bytes.len() >= 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[..4].iter().all(|b| b.is_ascii_digit())
        && bytes[5..7].iter().all(|b| b.is_ascii_digit())
        && bytes[8..10].iter().all(|b| b.is_ascii_digit())
    {
        return raw.get(..10).map(ToString::to_string);
    }
    chrono::DateTime::parse_from_rfc2822(raw)
        .ok()
        .map(|dt| dt.format("%Y-%m-%dT%H:%M:%S").to_string())
        .or_else(|| {
            chrono::DateTime::parse_from_rfc3339(raw)
                .ok()
                .map(|dt| dt.format("%Y-%m-%dT%H:%M:%S").to_string())
        })
}

fn is_docs_source(host: &str, path: &str) -> bool {
    host.starts_with("docs.")
        || host.starts_with("developer.")
        || matches!(
            host,
            "docs.rs" | "doc.rust-lang.org" | "docs.python.org" | "kubernetes.io"
        )
        || path.starts_with("/docs")
        || path.starts_with("/reference")
        || path.starts_with("/manual")
        || path.contains("/reference/")
}

/// Small inspectable authority guard: official docs, documentation hosts, and
/// `.gov`/`.edu` primary sources sort ahead of other results while remaining
/// in SearXNG order inside each tier. Independent sources are never hidden.
fn authority_priority(url: &str) -> u8 {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return 2;
    };
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    let path = parsed.path().to_ascii_lowercase();
    if is_docs_source(&host, &path) || host.ends_with(".gov") || host.ends_with(".edu") {
        0
    } else {
        1
    }
}

/// Mode-specific ordering. General keeps the authority guard; docs mode splits
/// documentation hosts ahead of `.gov`/`.edu` and other sites; lookup mode puts
/// Wikipedia first. Within each tier the original SearXNG order is preserved.
fn mode_priority(mode: SearchMode, url: &str) -> u8 {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return 3;
    };
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    let path = parsed.path().to_ascii_lowercase();
    match mode {
        SearchMode::Docs => {
            if is_docs_source(&host, &path) {
                0
            } else if host.ends_with(".gov") || host.ends_with(".edu") {
                1
            } else {
                2
            }
        }
        SearchMode::Lookup => {
            if host == "wikipedia.org" || host.ends_with(".wikipedia.org") {
                0
            } else {
                1 + authority_priority(url)
            }
        }
        _ => authority_priority(url),
    }
}

fn format_failure(failure: &EngineFailure) -> String {
    let label = failure.kind.label();
    if failure.message.is_empty() {
        format!("{}: {}", failure.engine, label)
    } else {
        format!("{}: {} - {}", failure.engine, label, failure.message)
    }
}

pub(super) fn format_searxng_failures(failures: &[EngineFailure]) -> String {
    failures
        .iter()
        .map(format_failure)
        .collect::<Vec<_>>()
        .join(", ")
}

struct MergedResult<'a> {
    result: &'a SearxngResult,
    url: String,
    engines: Vec<String>,
    domain: String,
}

fn cap_output(value: &str, cap: usize) -> String {
    if value.chars().count() <= cap {
        value.to_string()
    } else if cap == 0 {
        String::new()
    } else {
        truncate_chars(value, cap.saturating_sub(1))
    }
}

/// Format a SearXNG response deterministically. Answers and infoboxes render
/// before results, result URLs are canonicalized and deduplicated (engine
/// names merge into the first occurrence), and partial engine failures are
/// always visible. Keeps the overall output within `MAX_SEARCH_OUTPUT_CHARS`.
pub(super) fn format_searxng_results(
    response: &SearxngResponse,
    max: usize,
    time_range: Option<&str>,
    mode: SearchMode,
) -> String {
    let mut body = String::new();

    let mut shown_answers = 0usize;
    let mut answer_lines = Vec::new();
    for answer in &response.answers {
        if shown_answers >= 5 {
            break;
        }
        let text = clean_result_field(&answer.answer, MAX_RESULT_FIELD_CHARS);
        if text.is_empty() {
            continue;
        }
        let mut line = format!("- {text}");
        if let Some(url) = answer.url.as_deref().and_then(canonicalize_url) {
            line.push_str(&format!(
                "\n  URL: {}",
                truncate_chars(&url, MAX_RESULT_FIELD_CHARS)
            ));
        }
        if let Some(engine) = answer.engine.as_deref() {
            let cleaned = clean_result_field(engine, 80);
            if !cleaned.is_empty() {
                line.push_str(&format!("\n  Engine: {cleaned}"));
            }
        }
        answer_lines.push(line);
        shown_answers += 1;
    }
    if !answer_lines.is_empty() {
        body.push_str("Answers:\n");
        for line in answer_lines {
            body.push_str(&line);
            body.push('\n');
        }
        body.push('\n');
    }

    let mut shown_infoboxes = 0usize;
    let mut infobox_lines = Vec::new();
    for infobox in &response.infoboxes {
        if shown_infoboxes >= 3 {
            break;
        }
        let title = clean_result_field(&infobox.title, 200);
        if title.is_empty() {
            continue;
        }
        let mut line = format!("- **{title}**");
        let content = clean_result_field(&infobox.content, MAX_RESULT_FIELD_CHARS);
        if !content.is_empty() {
            line.push_str(&format!("\n  {content}"));
        }
        if let Some(url) = infobox.link().and_then(canonicalize_url) {
            line.push_str(&format!(
                "\n  URL: {}",
                truncate_chars(&url, MAX_RESULT_FIELD_CHARS)
            ));
        }
        if let Some(engine) = infobox.engine.as_deref() {
            let cleaned = clean_result_field(engine, 80);
            if !cleaned.is_empty() {
                line.push_str(&format!("\n  Engine: {cleaned}"));
            }
        }
        infobox_lines.push(line);
        shown_infoboxes += 1;
    }
    if !infobox_lines.is_empty() {
        body.push_str("Infoboxes:\n");
        for line in infobox_lines {
            body.push_str(&line);
            body.push('\n');
        }
        body.push('\n');
    }

    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut merged: Vec<MergedResult<'_>> = Vec::new();
    for result in &response.results {
        let Some(url) = canonicalize_url(&result.url) else {
            continue;
        };
        let engines = result.engine_names();
        if let Some(index) = seen.get(&url).copied() {
            for engine in engines {
                if !merged[index].engines.contains(&engine) {
                    merged[index].engines.push(engine);
                }
            }
        } else {
            seen.insert(url.clone(), merged.len());
            merged.push(MergedResult {
                result,
                domain: domain_for(&url),
                url,
                engines,
            });
        }
    }

    let prefer_freshness = time_range.is_some() || mode == SearchMode::News;
    if prefer_freshness {
        merged.sort_by(|left, right| {
            let freshness = match (freshness_key(left.result), freshness_key(right.result)) {
                (Some(left_date), Some(right_date)) => right_date.cmp(&left_date),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            };
            freshness
                .then_with(|| mode_priority(mode, &left.url).cmp(&mode_priority(mode, &right.url)))
        });
    } else {
        merged.sort_by_key(|entry| mode_priority(mode, &entry.url));
    }

    let mut domain_counts: HashMap<String, usize> = HashMap::new();
    let mut result_lines = Vec::new();
    let mut shown_results = 0usize;
    for entry in merged {
        if shown_results >= max {
            break;
        }
        let count = domain_counts.entry(entry.domain.clone()).or_insert(0);
        if *count >= MAX_RESULTS_PER_DOMAIN {
            continue;
        }
        *count += 1;
        shown_results += 1;
        let title = clean_result_field(&entry.result.title, MAX_RESULT_FIELD_CHARS);
        let title = if title.is_empty() {
            "(No title)".to_string()
        } else {
            title
        };
        let mut line = format!(
            "{}. **{}**\n   URL: {}\n",
            shown_results,
            title,
            truncate_chars(&entry.url, MAX_RESULT_FIELD_CHARS)
        );
        if !entry.engines.is_empty() {
            line.push_str(&format!("   Engines: {}\n", entry.engines.join(", ")));
        }
        if let Some(published) = entry.result.published() {
            line.push_str(&format!("   Published: {published}\n"));
        }
        let snippet = clean_result_field(&entry.result.content, MAX_RESULT_FIELD_CHARS);
        if !snippet.is_empty() {
            line.push_str(&format!("   {snippet}\n"));
        }
        result_lines.push(line);
    }
    if !result_lines.is_empty() {
        body.push_str("Results:\n");
        for line in result_lines {
            body.push_str(&line);
            body.push('\n');
        }
    }

    let corrections: Vec<String> = response
        .corrections
        .iter()
        .map(|value| clean_result_field(value, 200))
        .filter(|value| !value.is_empty())
        .take(3)
        .collect();
    if !corrections.is_empty() {
        body.push_str(&format!("\nCorrections: {}\n", corrections.join("; ")));
    }
    let suggestions: Vec<String> = response
        .suggestions
        .iter()
        .map(|value| clean_result_field(value, 200))
        .filter(|value| !value.is_empty())
        .take(5)
        .collect();
    if !suggestions.is_empty() {
        body.push_str(&format!("\nSuggestions: {}\n", suggestions.join("; ")));
    }

    let failures: Vec<EngineFailure> = response
        .unresponsive_engines
        .iter()
        .map(EngineFailure::from_unresponsive)
        .collect();
    let warning = if failures.is_empty() {
        String::new()
    } else {
        format!("Partial failures: {}", format_searxng_failures(&failures))
    };

    let trimmed_body = body.trim_end();
    let combined = if warning.is_empty() {
        trimmed_body.to_string()
    } else if trimmed_body.is_empty() {
        warning
    } else {
        format!("{trimmed_body}\n\n{warning}")
    };
    cap_output(&combined, MAX_SEARCH_OUTPUT_CHARS)
}

#[cfg(test)]
mod tests {
    use super::super::tests::{spawn_http_mock, spawn_http_mock_with_headers};
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
    use std::sync::Arc;
    use tokio::io::AsyncWriteExt;
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;
    use tokio::time::timeout;

    fn query(text: &str, num_results: usize) -> SearxngQuery {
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

    fn live_fixture() -> SearxngResponse {
        serde_json::from_value(json!({
            "results": [{
                "title": "Rust HTTP",
                "url": "https://Example.COM:443/rust?x=1#frag",
                "content": "A fixture result",
                "engine": "duckduckgo",
                "engines": ["duckduckgo", "yahoo"],
                "score": 6.0,
                "category": "general",
                "publishedDate": "2024-08-25T00:00:00",
                "pubdate": null
            }],
            "answers": [{
                "answer": "100 USD = 93 EUR",
                "url": "https://duckduckgo.com/?q=USD+to+EUR",
                "engine": "currency"
            }],
            "infoboxes": [{
                "infobox": "Ada Lovelace",
                "id": "https://en.wikipedia.org/wiki/Ada_Lovelace",
                "url": null,
                "content": "English mathematician",
                "urls": [{"title": "Wikipedia", "url": "https://en.wikipedia.org/wiki/Ada_Lovelace"}],
                "engine": "wikipedia"
            }],
            "suggestions": ["ada lovelace bio"],
            "corrections": ["ada lovelace"],
            "unresponsive_engines": [["keenable", "Suspended: access denied"]]
        }))
        .expect("live fixture parses")
    }

    #[test]
    fn typed_parsing_accepts_live_result_answer_and_infobox_shapes() {
        let response = live_fixture();
        assert_eq!(response.results.len(), 1);
        assert_eq!(response.results[0].score, Some(6.0));
        assert_eq!(
            response.results[0].engine_names(),
            vec!["duckduckgo", "yahoo"]
        );
        assert_eq!(response.answers[0].answer, "100 USD = 93 EUR");
        assert_eq!(response.answers[0].engine.as_deref(), Some("currency"));
        assert_eq!(response.infoboxes[0].title, "Ada Lovelace");
        assert_eq!(
            response.infoboxes[0].link(),
            Some("https://en.wikipedia.org/wiki/Ada_Lovelace")
        );
        assert_eq!(response.suggestions, vec!["ada lovelace bio"]);
        assert_eq!(response.corrections, vec!["ada lovelace"]);
        assert_eq!(response.unresponsive_engines[0].engine, "keenable");

        match classify_response(response) {
            SearxngOutcome::Results {
                partial_failures, ..
            } => {
                assert_eq!(partial_failures.len(), 1);
                assert_eq!(partial_failures[0].kind, FailureKind::Block);
            }
            other => panic!("expected Results, got {other:?}"),
        }
    }

    #[test]
    fn answer_only_and_infobox_only_responses_are_usable() {
        let answer_only: SearxngResponse = serde_json::from_value(json!({
            "answers": [{"answer": "42", "url": "https://example.com", "engine": "test"}]
        }))
        .expect("answer-only parses");
        assert!(matches!(
            classify_response(answer_only),
            SearxngOutcome::Results { .. }
        ));

        let infobox_only: SearxngResponse = serde_json::from_value(json!({
            "infoboxes": [{"infobox": "Thing", "content": "Text", "engine": "wiki"}]
        }))
        .expect("infobox-only parses");
        assert!(matches!(
            classify_response(infobox_only),
            SearxngOutcome::Results { .. }
        ));
    }

    #[test]
    fn healthy_empty_and_degraded_are_distinct() {
        let healthy_empty: SearxngResponse =
            serde_json::from_value(json!({"results": []})).expect("empty parses");
        assert_eq!(
            classify_response(healthy_empty),
            SearxngOutcome::HealthyEmpty
        );

        let degraded: SearxngResponse = serde_json::from_value(json!({
            "results": [],
            "unresponsive_engines": [["keenable", "Suspended: access denied"]]
        }))
        .expect("degraded parses");
        match classify_response(degraded) {
            SearxngOutcome::Degraded { failures } => {
                assert_eq!(failures.len(), 1);
                assert_eq!(failures[0].engine, "keenable");
                assert_eq!(failures[0].kind, FailureKind::Block);
            }
            other => panic!("expected Degraded, got {other:?}"),
        }
    }

    #[test]
    fn failure_kinds_are_classified() {
        assert_eq!(
            FailureKind::classify("Suspended: access denied"),
            FailureKind::Block
        );
        assert_eq!(
            FailureKind::classify("Suspended: too many requests"),
            FailureKind::RateLimited
        );
        assert_eq!(FailureKind::classify("timeout"), FailureKind::Timeout);
        assert_eq!(FailureKind::classify("parsing error"), FailureKind::Parse);
        assert_eq!(
            FailureKind::classify("unexpected crash"),
            FailureKind::Other
        );
    }

    #[test]
    fn canonical_urls_normalize_and_reject_unsafe_values() {
        assert_eq!(
            canonicalize_url("https://Example.COM:443/path?x=1#frag").as_deref(),
            Some("https://example.com/path?x=1")
        );
        assert_eq!(
            canonicalize_url("http://example.com:80/").as_deref(),
            Some("http://example.com/")
        );
        assert_eq!(
            canonicalize_url("https://example.com/path?x=1&y=2").as_deref(),
            Some("https://example.com/path?x=1&y=2")
        );
        assert!(canonicalize_url("ftp://example.com/file").is_none());
        assert!(canonicalize_url("javascript:alert(1)").is_none());
        assert!(canonicalize_url("https://user:pass@example.com/").is_none());
    }

    #[test]
    fn formatting_orders_dedups_and_sanitizes() {
        let response: SearxngResponse = serde_json::from_value(json!({
            "answers": [{"answer": "An answer", "url": "https://duckduckgo.com/?q=x", "engine": "currency"}],
            "infoboxes": [{"infobox": "An infobox", "content": "Info", "id": "https://en.wikipedia.org/wiki/X", "engine": "wikipedia"}],
            "results": [
                {
                    "title": "First\u{1b}[31m Title",
                    "url": "https://Example.com:443/a?x=1#frag",
                    "content": "First snippet",
                    "engine": "yahoo",
                    "publishedDate": "2024-01-02T00:00:00"
                },
                {
                    "title": "Duplicate title",
                    "url": "https://example.com/a?x=1",
                    "content": "Duplicate snippet",
                    "engines": ["bing"]
                },
                {
                    "title": "Second",
                    "url": "https://other.example/page",
                    "content": "Second snippet",
                    "engine": "duckduckgo",
                    "pubdate": "May 7, 2023"
                },
                {"title": "Bad scheme", "url": "ftp://example.com/file", "content": "x"},
                {"title": "Bad creds", "url": "https://user:pass@example.com/", "content": "x"}
            ],
            "suggestions": ["suggestion one"],
            "unresponsive_engines": [["keenable", "access denied"]]
        }))
        .expect("format fixture parses");
        let output = format_searxng_results(&response, 10, None, SearchMode::General);

        let answer_pos = output.find("An answer").expect("answer shown");
        let infobox_pos = output.find("An infobox").expect("infobox shown");
        let result_pos = output.find("First").expect("result shown");
        assert!(answer_pos < infobox_pos && infobox_pos < result_pos);
        assert!(output.contains("Engines: yahoo, bing"));
        assert!(output.contains("URL: https://example.com/a?x=1"));
        assert!(!output.contains("#frag"));
        assert!(!output.contains(":443"));
        assert!(!output.contains("Duplicate title"));
        assert!(!output.contains("Duplicate snippet"));
        assert!(!output.contains("ftp://"));
        assert!(!output.contains("user:pass"));
        assert!(output.contains("Published: 2024-01-02T00:00:00"));
        assert!(output.contains("Partial failures:"));
        assert!(output.contains("keenable"));
        assert!(output.contains("blocked"));
        assert!(output.contains("Suggestions: suggestion one"));
        assert!(!output.contains('\u{1b}'));
    }

    #[test]
    fn formatting_applies_domain_cap_authority_and_freshness() {
        let response: SearxngResponse = serde_json::from_value(json!({
            "results": [
                {"title": "Third party", "url": "https://blog.example/one", "content": "a", "engine": "yahoo"},
                {"title": "Primary docs", "url": "https://docs.example.org/guide", "content": "b", "engine": "bing"},
                {"title": "Same domain 2", "url": "https://blog.example/two", "content": "c", "engine": "yahoo"},
                {"title": "Same domain 3", "url": "https://blog.example/three", "content": "d", "engine": "yahoo"}
            ]
        }))
        .expect("domain fixture parses");
        let output = format_searxng_results(&response, 10, None, SearchMode::General);
        assert!(output.contains("Primary docs"));
        assert!(output.contains("Third party"));
        assert!(output.contains("Same domain 2"));
        assert!(!output.contains("Same domain 3"));
        assert!(
            output.find("Primary docs").expect("primary")
                < output.find("Third party").expect("third party")
        );

        let dated: SearxngResponse = serde_json::from_value(json!({
            "results": [
                {"title": "Older", "url": "https://old.example/a", "content": "a", "publishedDate": "2023-01-01"},
                {"title": "Newer", "url": "https://new.example/a", "content": "b", "publishedDate": "2024-01-01"}
            ]
        }))
        .expect("dated fixture parses");
        let ordered = format_searxng_results(&dated, 10, None, SearchMode::General);
        assert!(ordered.find("Older").expect("older") < ordered.find("Newer").expect("newer"));
        let fresh = format_searxng_results(&dated, 10, Some("week"), SearchMode::General);
        assert!(fresh.find("Newer").expect("newer") < fresh.find("Older").expect("older"));
    }

    #[test]
    fn mode_specific_ordering_prefers_docs_lookup_and_freshness() {
        let response: SearxngResponse = serde_json::from_value(json!({
            "results": [
                {"title": "Gov page", "url": "https://example.gov/guide", "content": "a"},
                {"title": "Docs page", "url": "https://docs.example.org/guide", "content": "b"},
                {"title": "Wiki page", "url": "https://en.wikipedia.org/wiki/Rust", "content": "c"}
            ]
        }))
        .expect("fixture parses");
        let general = format_searxng_results(&response, 10, None, SearchMode::General);
        assert!(general.find("Gov page").expect("gov") < general.find("Docs page").expect("docs"));
        let docs = format_searxng_results(&response, 10, None, SearchMode::Docs);
        assert!(docs.find("Docs page").expect("docs") < docs.find("Gov page").expect("gov"));
        let lookup = format_searxng_results(&response, 10, None, SearchMode::Lookup);
        assert!(lookup.find("Wiki page").expect("wiki") < lookup.find("Docs page").expect("docs"));

        let dated: SearxngResponse = serde_json::from_value(json!({
            "results": [
                {"title": "Older", "url": "https://old.example/a", "content": "a", "publishedDate": "2023-01-01"},
                {"title": "Newer", "url": "https://new.example/a", "content": "b", "publishedDate": "2024-01-01"}
            ]
        }))
        .expect("dated fixture parses");
        let news = format_searxng_results(&dated, 10, None, SearchMode::News);
        assert!(news.find("Newer").expect("newer") < news.find("Older").expect("older"));
    }

    #[test]
    fn output_is_control_sanitized_and_capped() {
        let mut results = Vec::new();
        for index in 0..20 {
            results.push(json!({
                "title": format!("Title {index} {}", "x".repeat(1500)),
                "url": format!("https://example{index}.com/{index}"),
                "content": "y".repeat(1500)
            }));
        }
        let response: SearxngResponse =
            serde_json::from_value(json!({"results": results})).expect("large fixture parses");
        let output = format_searxng_results(&response, 10, None, SearchMode::General);
        assert!(output.chars().count() <= MAX_SEARCH_OUTPUT_CHARS);
        assert!(!output.contains('\u{1b}'));
    }

    #[tokio::test]
    async fn default_query_params_match_the_wire_contract() {
        let (base_url, server) = spawn_http_mock(vec![(
            200,
            json!({"results": [{"title": "Rust", "url": "https://example.com/rust", "content": "ok"}]})
                .to_string(),
        )])
        .await;
        let outcome =
            search_searxng(&query("rust async", 2), std::slice::from_ref(&base_url)).await;
        assert!(matches!(outcome, SearxngOutcome::Results { .. }));

        let requests = server
            .await
            .expect("mock task joins")
            .expect("mock captures request");
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, "GET");
        assert_eq!(
            requests[0].target,
            "/search?q=rust+async&format=json&safesearch=0"
        );
        assert_eq!(
            requests[0].headers.get("accept").map(String::as_str),
            Some("application/json")
        );
    }

    #[tokio::test]
    async fn extended_query_parameters_use_reqwest_query_encoding() {
        let (base_url, server) = spawn_http_mock(vec![(
            200,
            json!({"results": [{"title": "Rust", "url": "https://example.com/rust", "content": "ok"}]})
                .to_string(),
        )])
        .await;
        let extended = SearxngQuery {
            query: "rust async".to_string(),
            num_results: 5,
            language: Some("en".to_string()),
            categories: Some("general,images".to_string()),
            engines: Some("yahoo,bing".to_string()),
            pageno: 2,
            time_range: Some("week".to_string()),
            safesearch: 1,
            mode: SearchMode::General,
        };
        let outcome = search_searxng(&extended, &[base_url]).await;
        assert!(matches!(outcome, SearxngOutcome::Results { .. }));
        let requests = server
            .await
            .expect("mock task joins")
            .expect("mock captures request");
        let parsed = reqwest::Url::parse(&format!("http://mock{}", requests[0].target))
            .expect("target URL parses");
        let pairs: Vec<(String, String)> = parsed.query_pairs().into_owned().collect();
        let pairs: Vec<(&str, &str)> = pairs
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        assert_eq!(
            pairs,
            vec![
                ("q", "rust async"),
                ("format", "json"),
                ("safesearch", "1"),
                ("language", "en"),
                ("categories", "general,images"),
                ("engines", "yahoo,bing"),
                ("pageno", "2"),
                ("time_range", "week"),
            ]
        );
    }

    #[tokio::test]
    async fn instances_rotate_on_failure_and_keep_results() {
        let (base_url, server) = spawn_http_mock(vec![
            (500, "temporary failure".to_string()),
            (
                200,
                json!({"results": [{"title": "Recovered SearXNG", "url": "https://example.com/recovered", "content": "ok"}]})
                    .to_string(),
            ),
        ])
        .await;
        let outcome = search_searxng(&query("rotate", 1), &[base_url.clone(), base_url]).await;
        match outcome {
            SearxngOutcome::Results { response, .. } => {
                assert_eq!(response.results[0].title, "Recovered SearXNG");
            }
            other => panic!("expected Results, got {other:?}"),
        }
        let requests = server
            .await
            .expect("mock task joins")
            .expect("mock captures requests");
        assert_eq!(requests.len(), 2);
    }

    #[tokio::test]
    async fn malformed_non_2xx_and_degraded_errors_are_typed_and_sanitized() {
        let (base_url, server) = spawn_http_mock(vec![(200, "not-json".to_string())]).await;
        let malformed = search_searxng(&query("malformed", 1), &[base_url]).await;
        match malformed {
            SearxngOutcome::Failed(message) => {
                assert!(message.contains("Failed to parse SearXNG"));
                assert!(!message.contains("not-json"));
                assert!(!message.contains("http://"));
            }
            other => panic!("expected Failed, got {other:?}"),
        }
        server
            .await
            .expect("malformed mock joins")
            .expect("malformed mock captures");

        let (base_url, server) =
            spawn_http_mock(vec![(500, "upstream body secret".to_string())]).await;
        let failed = search_searxng(&query("non-2xx", 1), &[base_url]).await;
        match failed {
            SearxngOutcome::Failed(message) => {
                assert!(message.contains("status 500"));
                assert!(!message.contains("upstream body secret"));
                assert!(!message.contains("http://"));
                assert!(!message.contains("/search?"));
            }
            other => panic!("expected Failed, got {other:?}"),
        }
        server
            .await
            .expect("non-2xx mock joins")
            .expect("non-2xx mock captures");

        let (base_url, server) =
            spawn_http_mock(vec![(200, json!({"results": []}).to_string())]).await;
        assert_eq!(
            search_searxng(&query("empty", 1), &[base_url]).await,
            SearxngOutcome::HealthyEmpty
        );
        server
            .await
            .expect("empty mock joins")
            .expect("empty mock captures");

        let (base_url, server) = spawn_http_mock(vec![(
            200,
            json!({"results": [], "unresponsive_engines": [["keenable", "Suspended: access denied"]]})
                .to_string(),
        )])
        .await;
        match search_searxng(&query("degraded", 1), &[base_url]).await {
            SearxngOutcome::Degraded { failures } => {
                assert_eq!(failures.len(), 1);
                assert_eq!(failures[0].kind, FailureKind::Block);
            }
            other => panic!("expected Degraded, got {other:?}"),
        }
        server
            .await
            .expect("degraded mock joins")
            .expect("degraded mock captures");
    }

    #[tokio::test]
    async fn partial_unresponsive_with_results_remains_results() {
        let (base_url, server) = spawn_http_mock(vec![(
            200,
            json!({
                "results": [{"title": "Useful", "url": "https://example.com/useful", "content": "kept"}],
                "unresponsive_engines": [["keenable", "Suspended: access denied"]]
            })
            .to_string(),
        )])
        .await;
        match search_searxng(&query("partial", 5), &[base_url]).await {
            SearxngOutcome::Results {
                response,
                partial_failures,
            } => {
                assert_eq!(response.results.len(), 1);
                assert_eq!(partial_failures.len(), 1);
                let output = format_searxng_results(&response, 5, None, SearchMode::General);
                assert!(output.contains("Useful"));
                assert!(output.contains("Partial failures"));
            }
            other => panic!("expected Results, got {other:?}"),
        }
        server
            .await
            .expect("partial mock joins")
            .expect("partial mock captures");
    }

    #[tokio::test]
    async fn timeout_status_429_is_not_retried_on_one_instance() {
        let (base_url, server) = spawn_http_mock_with_headers(vec![(
            429,
            vec![("Retry-After".to_string(), "60".to_string())],
            "rate limited".to_string(),
        )])
        .await;
        let outcome = search_searxng(&query("limited", 1), &[base_url]).await;
        match outcome {
            SearxngOutcome::Failed(message) => assert!(message.contains("status 429")),
            other => panic!("expected Failed, got {other:?}"),
        }
        let requests = server
            .await
            .expect("429 mock joins")
            .expect("429 mock captures");
        assert_eq!(requests.len(), 1);
    }

    #[tokio::test]
    async fn identical_in_flight_searches_coalesce() {
        let (base_url, server) = spawn_http_mock(vec![(
            200,
            json!({"results": [{"title": "Shared", "url": "https://example.com/shared", "content": "one request"}]})
                .to_string(),
        )])
        .await;
        let urls = vec![base_url];
        let search = query("coalesce", 3);
        let (first, second) = timeout(Duration::from_secs(3), async {
            tokio::join!(
                search_searxng(&search, &urls),
                search_searxng(&search, &urls)
            )
        })
        .await
        .expect("coalesced searches finish");
        assert!(matches!(first, SearxngOutcome::Results { .. }));
        assert_eq!(first, second);
        let requests = server
            .await
            .expect("coalesce mock joins")
            .expect("coalesce mock captures");
        assert_eq!(requests.len(), 1);
    }

    async fn spawn_slow_mock(delay: Duration) -> (String, JoinHandle<usize>) {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind slow mock");
        let address = listener.local_addr().expect("slow mock address");
        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));
        let handle = tokio::spawn(async move {
            let mut tasks = Vec::new();
            for _ in 0..3 {
                let (mut stream, _) = listener.accept().await.expect("accept slow mock");
                let active = active.clone();
                let max_active = max_active.clone();
                tasks.push(tokio::spawn(async move {
                    let current = active.fetch_add(1, AtomicOrdering::SeqCst) + 1;
                    max_active.fetch_max(current, AtomicOrdering::SeqCst);
                    let mut buffer = [0u8; 4096];
                    let _ = tokio::io::AsyncReadExt::read(&mut stream, &mut buffer).await;
                    tokio::time::sleep(delay).await;
                    let body = r#"{"results":[{"title":"Slow","url":"https://example.com/slow","content":"ok"}]}"#;
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                    active.fetch_sub(1, AtomicOrdering::SeqCst);
                }));
            }
            for task in tasks {
                let _ = task.await;
            }
            max_active.load(AtomicOrdering::SeqCst)
        });
        (format!("http://{address}"), handle)
    }

    #[tokio::test]
    async fn more_than_two_simultaneous_searches_queue_without_exceeding_cap() {
        let (base_url, server) = spawn_slow_mock(Duration::from_millis(80)).await;
        let urls = vec![base_url];
        let queries = [
            query("concurrency one", 1),
            query("concurrency two", 1),
            query("concurrency three", 1),
        ];
        let results = timeout(Duration::from_secs(5), async {
            let (first, second, third) = tokio::join!(
                search_searxng(&queries[0], &urls),
                search_searxng(&queries[1], &urls),
                search_searxng(&queries[2], &urls)
            );
            (first, second, third)
        })
        .await
        .expect("queued searches finish before deadline");
        assert!(matches!(results.0, SearxngOutcome::Results { .. }));
        assert!(matches!(results.1, SearxngOutcome::Results { .. }));
        assert!(matches!(results.2, SearxngOutcome::Results { .. }));
        let max_active = server.await.expect("slow mock joins");
        assert!(
            max_active <= 2,
            "upstream concurrency exceeded the 2-request cap: {max_active}"
        );
        assert_eq!(
            max_active, 2,
            "saturating the cap should have been observed"
        );
    }
}
