//! Provider registry assembly + axum route handlers for the gateway.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{Path, Request as AxumRequest, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::sse::Event;
use axum::response::{IntoResponse, Response, Sse};
use axum::routing::{get, post};
use axum::Router;
use clawde_api::provider_types::{ProviderRequest, RoutingHints, StreamEvent, WorkloadHint};
use clawde_api::providers::free::PrivacyFilter;
use clawde_api::{LlmProvider, ProviderRegistry};
use serde_json::{json, Value};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;

use crate::agent::{run_agent_loop, AgentConfig, AgentFailure, AgentOutcome, LoopEvent};
use crate::auth::{authenticate_bearer, RateLimiter};
use crate::config::{EffectiveGatewayConfig, EffectiveVirtualKey};
use crate::context::OverflowCompactor;
use crate::error::{map_agent_failure, map_provider_error, GatewayError};
use crate::metrics::{GatewayMetrics, RoutingEvent, RoutingEventLog};
use crate::responses::{
    new_response_id, outcome_status, parse_responses_request, response_skeleton, responses_object,
    ParsedResponsesRequest, ResponsesItemBuilder,
};
use crate::session::{output_items_to_messages, ResponseSession, SessionStore};
use crate::tool_exec::GatewayToolExecutor;
use crate::translate::{
    agent_outcome_to_response, agent_stream_chunks, parse_chat_completion_request,
    to_openai_response, ParsedRequest, StreamTranslator,
};

/// Headers that let an HTTP caller steer free-mode routing without naming an
/// upstream. They are read on both `/v1/chat/completions` and `/v1/responses`.
const HEADER_SESSION_ID: &str = "x-clawde-session-id";
const HEADER_WORKLOAD: &str = "x-clawde-workload";
const HEADER_STRICT: &str = "x-clawde-strict";
const HEADER_PRIVACY: &str = "x-clawde-privacy";
/// Longest accepted session id. Bounds both the request memory and the
/// hashing work one header can cause.
const MAX_SESSION_ID_CHARS: usize = 128;

/// Routing controls parsed from the request headers.
#[derive(Debug, Default)]
struct RoutingControls {
    session_id: Option<String>,
    workload: Option<WorkloadHint>,
    strict: bool,
    privacy: Option<PrivacyFilter>,
}

/// Read one optional header value as text. A non-UTF-8 value is a request error,
/// not a silently ignored hint.
fn header_value<'a>(headers: &'a HeaderMap, name: &str) -> Result<Option<&'a str>, GatewayError> {
    match headers.get(name) {
        None => Ok(None),
        Some(value) => value.to_str().map(Some).map_err(|_| {
            GatewayError::invalid_request(format!("header {name} is not valid UTF-8"))
        }),
    }
}

/// Parse the routing hint headers. Unknown workload values and non-boolean
/// strict values are rejected with 400 so a caller never thinks a hint applied
/// when it was ignored.
fn parse_routing_headers(headers: &HeaderMap) -> Result<RoutingControls, GatewayError> {
    let mut controls = RoutingControls::default();

    if let Some(raw) = header_value(headers, HEADER_SESSION_ID)? {
        let session = raw.trim();
        if !session.is_empty() {
            if session.chars().count() > MAX_SESSION_ID_CHARS {
                return Err(GatewayError::invalid_request(format!(
                    "header {HEADER_SESSION_ID} must be at most {MAX_SESSION_ID_CHARS} characters"
                )));
            }
            controls.session_id = Some(session.to_string());
        }
    }

    if let Some(raw) = header_value(headers, HEADER_WORKLOAD)? {
        let value = raw.trim();
        if !value.is_empty() {
            controls.workload = Some(
                value
                    .parse::<WorkloadHint>()
                    .map_err(GatewayError::invalid_request)?,
            );
        }
    }

    if let Some(raw) = header_value(headers, HEADER_STRICT)? {
        let value = raw.trim().to_ascii_lowercase();
        controls.strict = match value.as_str() {
            "" | "0" | "false" | "no" | "off" => false,
            "1" | "true" | "yes" | "on" => true,
            other => {
                return Err(GatewayError::invalid_request(format!(
                    "header {HEADER_STRICT} must be a boolean (1/0, true/false), got '{other}'"
                )))
            }
        };
    }

    if let Some(raw) = header_value(headers, HEADER_PRIVACY)? {
        let value = raw.trim();
        if !value.is_empty() {
            controls.privacy = Some(
                value
                    .parse::<PrivacyFilter>()
                    .map_err(GatewayError::invalid_request)?,
            );
        }
    }

    Ok(controls)
}

/// Whether `model` resolves to the free composite provider.
fn is_free_model(model: &str) -> bool {
    model == "free"
        || model == "auto"
        || model == "free/auto"
        || model.starts_with("free/")
        || clawde_api::FREE_CATALOG
            .iter()
            .any(|u| model.starts_with(&format!("{}/", u.id)))
}

/// Whether `model` pins one exact free upstream and model
/// (`free/<upstream>/<model>` or `<upstream>/<model>`).
fn is_pinned_free_model(model: &str) -> bool {
    let body = model.strip_prefix("free/").unwrap_or(model);
    match body.split_once('/') {
        Some((upstream, tail)) => {
            !tail.is_empty() && clawde_api::FREE_CATALOG.iter().any(|u| u.id == upstream)
        }
        None => false,
    }
}

/// Apply parsed headers to a request before dispatch. Strict mode on a free
/// model requires a pinned model; a direct provider already has one route, so
/// strict is a no-op there.
fn apply_routing_controls(
    controls: &RoutingControls,
    model: &str,
    request: &mut ProviderRequest,
) -> Result<(), GatewayError> {
    request.routing_hints = RoutingHints {
        session_id: controls.session_id.clone(),
        workload: controls.workload,
        privacy: controls.privacy,
    };
    if controls.strict && is_free_model(model) {
        if !is_pinned_free_model(model) {
            return Err(GatewayError::invalid_request(format!(
                "header {HEADER_STRICT} requires a pinned free model (for example free/groq/<model>); '{model}' is not pinned"
            )));
        }
        request.strict_route = true;
    }
    Ok(())
}

/// Log one resolved route when the JSONL event log is enabled. Only route
/// metadata is recorded: never prompts, tool arguments, headers or keys.
#[allow(clippy::too_many_arguments)]
fn emit_routing_event(
    state: &GatewayState,
    endpoint: &'static str,
    requested_model: &str,
    provider: &clawde_core::ProviderId,
    wire_model: &str,
    stream: bool,
    agent_mode: bool,
    routing: &RoutingControls,
) {
    if !state.routing_events.enabled() {
        return;
    }
    let provider = provider.to_string();
    let event = RoutingEvent::new(
        endpoint,
        requested_model,
        &provider,
        wire_model,
        stream,
        agent_mode,
        routing.workload.map(WorkloadHint::as_str),
        routing.strict,
        routing.session_id.is_some(),
    );
    if state.routing_events.record(&event) {
        state.metrics.record_routing_event();
    }
}

/// Shared gateway state.
#[derive(Clone)]
pub struct GatewayState {
    pub config: EffectiveGatewayConfig,
    pub limiter: Arc<RateLimiter>,
    pub registry: Arc<ProviderRegistry>,
    /// Whether shutdown has begun (readiness drain).
    pub draining: Arc<AtomicBool>,
    /// Active SSE stream count.
    pub active_streams: Arc<AtomicUsize>,
    /// Maximum concurrent provider calls accepted by this gateway instance.
    pub in_flight: Arc<Semaphore>,
    /// Cancellation token used to force active streams after the grace period.
    pub force_cancel: tokio_util::sync::CancellationToken,
    /// Ephemeral response sessions for `previous_response_id` continuation (D5).
    pub sessions: Arc<SessionStore>,
    /// In-process Prometheus counters served by `GET /metrics`.
    pub metrics: Arc<GatewayMetrics>,
    /// Optional append-only JSONL routing event log.
    pub routing_events: Arc<RoutingEventLog>,
}

/// Per-request agent-loop machinery. Present (agent mode) only when the
/// gateway config enables it or the client sent `max_tool_calls` with at
/// least one tool that maps to a built-in (plan §2 rule 2).
struct AgentRuntime {
    executor: Arc<GatewayToolExecutor>,
    config: AgentConfig,
    cancel: CancellationToken,
    compactor: OverflowCompactor,
}

impl AgentRuntime {
    /// Chat completions: agent mode activates only with a client cap AND a
    /// built-in-mapped tool, or an explicit gateway `agentMode` (relay stays
    /// the default, R9). Mixed turns yield everything (relay semantics).
    fn build(
        cfg: &EffectiveGatewayConfig,
        parsed: &ParsedRequest,
        cancel: CancellationToken,
    ) -> Option<Self> {
        let executor = build_executor(cfg, cancel.clone());
        let client_cap = parsed.max_tool_calls.filter(|m| *m > 0);
        let has_builtin = parsed
            .provider_request
            .tools
            .iter()
            .any(|t| executor.is_builtin(&t.name));
        if !(cfg.agent_mode || client_cap.is_some() && has_builtin) {
            return None;
        }
        let max_tool_calls = client_cap.unwrap_or(cfg.max_tool_calls).max(1);
        Some(Self::assemble(
            cfg,
            executor,
            max_tool_calls,
            parsed.parallel_tool_calls,
            parsed.allowed_tools.clone(),
            true, // yield_mixed_turns (chat relay semantics)
            &parsed.provider_request.model,
            cancel,
        ))
    }

    /// Responses: the loop is the engine (no relay), so every request runs it
    /// with the configured cap default. Mixed turns execute internal calls and
    /// yield only external ones (`yield_mixed_turns: false`).
    fn build_responses(
        cfg: &EffectiveGatewayConfig,
        parsed: &ParsedResponsesRequest,
        cancel: CancellationToken,
    ) -> Self {
        let executor = build_executor(cfg, cancel.clone());
        let max_tool_calls = parsed
            .max_tool_calls
            .filter(|m| *m > 0)
            .unwrap_or(cfg.max_tool_calls)
            .max(1);
        Self::assemble(
            cfg,
            executor,
            max_tool_calls,
            parsed.parallel_tool_calls,
            parsed.allowed_tools.clone(),
            false,
            &parsed.provider_request.model,
            cancel,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn assemble(
        cfg: &EffectiveGatewayConfig,
        executor: GatewayToolExecutor,
        max_tool_calls: u32,
        parallel_tool_calls: bool,
        allowed_tools: Option<Vec<String>>,
        yield_mixed_turns: bool,
        model: &str,
        cancel: CancellationToken,
    ) -> Self {
        let config = AgentConfig {
            max_tool_calls,
            max_turns: max_tool_calls + 1,
            timeout_secs: cfg.request_timeout_secs,
            parallel_tool_calls,
            yield_mixed_turns,
            allowed_tools,
            ..AgentConfig::default()
        };
        let compactor = OverflowCompactor::new(model.to_string(), 4096, cfg.request_timeout_secs);
        Self {
            executor: Arc::new(executor),
            config,
            cancel,
            compactor,
        }
    }
}

/// Build the per-request executor from gateway config.
///
/// When `AllowAutopilot` is configured, creates a per-request `AutonomyState`
/// and wires it into the executor so the tool permission handler can defer
/// review-required actions into the session's queue.
fn build_executor(cfg: &EffectiveGatewayConfig, cancel: CancellationToken) -> GatewayToolExecutor {
    let sid = session_id();
    let autonomy = if cfg.permission_mode.is_autopilot() {
        let mut state = clawde_core::autonomy::AutonomyState::new(&sid);
        state.start_autopilot(&sid);
        Some(Arc::new(parking_lot::Mutex::new(state)))
    } else {
        None
    };
    GatewayToolExecutor::new(
        cfg.permission_mode,
        &cfg.workspace_paths,
        &sid,
        &cfg.builtin_tools,
        cancel,
        autonomy,
    )
}

/// A per-request session id for shell-state isolation in the tool context.
fn session_id() -> String {
    format!(
        "gw-{}",
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
    )
}

/// Build the axum Router.
pub fn build_router(state: GatewayState) -> Router {
    Router::new()
        .route("/v1/chat/completions", post(chat_completions))
        .route("/v1/responses", post(responses))
        .route("/v1/models", get(list_models))
        .route("/v1/models/{id}", get(get_model))
        .route("/healthz", get(healthz))
        .route("/status", get(status))
        .route("/metrics", get(metrics))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            record_request_metrics,
        ))
        .with_state(state)
}

/// Middleware that records endpoint-normalized request counters and duration.
async fn record_request_metrics(
    State(state): State<GatewayState>,
    request: AxumRequest,
    next: Next,
) -> Response {
    let path = request.uri().path().to_string();
    let started = Instant::now();
    let response = next.run(request).await;
    state
        .metrics
        .record_http(&path, response.status().as_u16(), started.elapsed());
    response
}

/// Build the provider registry for the gateway.
///
/// Registers the free composite (from the auth store) plus direct providers
/// that have credentials.
pub fn build_registry() -> Arc<ProviderRegistry> {
    let mut registry = ProviderRegistry::new();
    if let Some(free) = clawde_api::registry::runtime_provider_for("free") {
        registry.register(free);
    }
    registry
        .with_openai_if_key_set()
        .with_google_if_key_set()
        .with_azure_if_configured();
    Arc::new(registry)
}

/// Resolve a model string to a provider. Returns the provider and the wire
/// model id to send.
///
/// - `free/auto`, `auto`, `free`, `free/family/<slug>` and `<upstream>/<model>`
///   (free catalog member) -> the free composite (it routes internally).
/// - `<provider>/<model>` for a registered direct provider -> that provider.
/// - bare unknown names -> `model_not_found`.
pub fn resolve_model(
    registry: &ProviderRegistry,
    model: &str,
) -> Result<(Arc<dyn LlmProvider>, String), GatewayError> {
    let is_free_form = model == "free"
        || model == "auto"
        || model == "free/auto"
        || model.starts_with("free/")
        || clawde_api::FREE_CATALOG
            .iter()
            .any(|u| model.starts_with(&format!("{}/", u.id)));
    if is_free_form {
        if let Some(free) = registry.get(&clawde_core::ProviderId::new("free")) {
            return Ok((free.clone(), model.to_string()));
        }
        return Err(GatewayError::service_unavailable(
            "Free provider not configured (no keys found)",
        ));
    }

    if let Some((provider_id, rest)) = model.split_once('/') {
        let pid = clawde_core::ProviderId::from(provider_id);
        if let Some(p) = registry.get(&pid) {
            return Ok((p.clone(), rest.to_string()));
        }
    }

    Err(GatewayError::model_not_found(format!(
        "Unknown model '{model}'"
    )))
}

/// Estimate request tokens from the body for TPM accounting.
/// Handles both chat completions (`messages`) and Responses (`input`).
fn estimate_tokens(body: &Value) -> u64 {
    let mut total = 0usize;
    if let Some(msgs) = body.get("messages").and_then(|v| v.as_array()) {
        for m in msgs {
            if let Some(c) = m.get("content").and_then(|v| v.as_str()) {
                total += c.len() / 4;
            }
            if let Some(tc) = m.get("tool_calls").and_then(|v| v.as_array()) {
                for t in tc {
                    total += t.to_string().len() / 4;
                }
            }
        }
    }
    // Responses `input`: string or item array.
    if let Some(input) = body.get("input") {
        match input {
            Value::String(s) => total += s.len() / 4,
            Value::Array(items) => {
                for item in items {
                    if let Some(text) = item.get("content").and_then(|v| v.as_str()) {
                        total += text.len() / 4;
                    }
                    if let Some(args) = item.get("arguments").and_then(|v| v.as_str()) {
                        total += args.len() / 4;
                    }
                    if let Some(out) = item.get("output").and_then(|v| v.as_str()) {
                        total += out.len() / 4;
                    }
                }
            }
            _ => {}
        }
    }
    if let Some(ins) = body.get("instructions").and_then(|v| v.as_str()) {
        total += ins.len() / 4;
    }
    if let Some(tools) = body.get("tools").and_then(|v| v.as_array()) {
        total += serde_json::to_string(tools).map(|s| s.len()).unwrap_or(0) / 4;
    }
    if let Some(mt) = body
        .get("max_tokens")
        .or_else(|| body.get("max_output_tokens"))
        .and_then(|v| v.as_u64())
    {
        total += mt as usize;
    }
    total as u64
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

/// Authenticated bearer token plus the virtual-key scope that matched it.
struct AuthKey<'a> {
    token: String,
    virtual_key: Option<&'a EffectiveVirtualKey>,
}

impl AuthKey<'_> {
    /// Whether this key may call `model`. Unrestricted keys and virtual keys
    /// with an empty allowlist accept every model; allowlist entries support
    /// a trailing `*` prefix wildcard.
    fn allows_model(&self, model: &str) -> bool {
        match self.virtual_key {
            Some(vk) => vk.allows_model(model),
            None => true,
        }
    }

    /// Whether this key is unrestricted. Virtual keys are inference-only and
    /// cannot read admin endpoints.
    fn is_full(&self) -> bool {
        self.virtual_key.is_none()
    }

    /// Effective RPM/TPM caps for this key: per-key overrides or gateway
    /// defaults.
    fn rate_limits(&self, config: &EffectiveGatewayConfig) -> (u32, u32) {
        match self.virtual_key {
            Some(vk) => (vk.rpm.unwrap_or(config.rpm), vk.tpm.unwrap_or(config.tpm)),
            None => (config.rpm, config.tpm),
        }
    }
}

/// Authenticate the bearer key and resolve its scope. Expired virtual keys
/// fail with 401 before any rate-limit state or provider work.
fn auth_key<'a>(
    headers: &HeaderMap,
    config: &'a EffectiveGatewayConfig,
) -> Result<AuthKey<'a>, GatewayError> {
    let header = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    let auth = authenticate_bearer(header, &config.allowed_keys, &config.virtual_keys).ok_or_else(
        || {
            GatewayError::unauthorized(
                "Missing or invalid bearer key. Set Authorization: Bearer <key>.",
            )
        },
    )?;
    let virtual_key = match auth.virtual_key_index {
        Some(index) => Some(
            config
                .virtual_keys
                .get(index)
                .ok_or_else(|| GatewayError::unauthorized("Missing or invalid bearer key"))?,
        ),
        None => None,
    };
    if let Some(vk) = virtual_key {
        if vk
            .expires_at
            .is_some_and(|expiry| chrono::Utc::now() >= expiry)
        {
            return Err(GatewayError::unauthorized("Gateway key expired"));
        }
    }
    Ok(AuthKey {
        token: auth.token,
        virtual_key,
    })
}

/// `POST /v1/chat/completions` — non-streaming and streaming.
async fn chat_completions(
    State(state): State<GatewayState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let auth = match auth_key(&headers, &state.config) {
        Ok(k) => k,
        Err(e) => return e.into_response(),
    };

    if state.draining.load(Ordering::Relaxed) {
        return GatewayError::service_unavailable("Gateway is shutting down").into_response();
    }

    let body: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return GatewayError::invalid_request(format!("invalid JSON: {e}")).into_response()
        }
    };

    let parsed = match parse_chat_completion_request(&body) {
        Ok(p) => p,
        Err(e) => return e.into_response(),
    };
    let routing = match parse_routing_headers(&headers) {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };

    let model = &parsed.provider_request.model;
    if !auth.allows_model(model) {
        return GatewayError::forbidden(format!("Key is not allowed to use model '{model}'"))
            .into_response();
    }

    // Rate limit (RPM + TPM estimate), using the key's caps when configured.
    let tokens_estimate = estimate_tokens(&body);
    let (rpm_limit, tpm_limit) = auth.rate_limits(&state.config);
    let key = auth.token;
    match state
        .limiter
        .check_with_limits(&key, tokens_estimate, rpm_limit, tpm_limit)
    {
        crate::auth::RateLimitOutcome::Allowed => {}
        crate::auth::RateLimitOutcome::RpmExhausted(secs) => {
            return GatewayError::rate_limited("Rate limit exceeded (requests/min)", secs)
                .into_response()
        }
        crate::auth::RateLimitOutcome::TpmExhausted(secs) => {
            return GatewayError::rate_limited("Rate limit exceeded (tokens/min)", secs)
                .into_response()
        }
    }

    // Resolve provider.
    let (provider, wire_model) =
        match resolve_model(&state.registry, &parsed.provider_request.model) {
            Ok((p, m)) => (p, m),
            Err(e) => return e.into_response(),
        };
    let mut req = parsed.provider_request.clone();
    if let Err(e) = apply_routing_controls(&routing, &parsed.provider_request.model, &mut req) {
        return e.into_response();
    }
    req.model = wire_model.clone();

    // Agent-mode machinery (None keeps the request in relay mode).
    let agent = AgentRuntime::build(&state.config, &parsed, CancellationToken::new());
    emit_routing_event(
        &state,
        "chat.completions",
        &parsed.provider_request.model,
        provider.id(),
        &wire_model,
        parsed.stream,
        agent.is_some(),
        &routing,
    );

    if parsed.stream {
        handle_stream(state, provider, req, &parsed, key, tokens_estimate, agent).await
    } else if let Some(rt) = agent {
        let permit = match state.in_flight.clone().acquire_owned().await {
            Ok(permit) => permit,
            Err(_) => {
                return GatewayError::service_unavailable("Gateway concurrency limit is closed")
                    .into_response()
            }
        };
        let result = run_agent_loop(
            provider.clone(),
            req.clone(),
            rt.executor,
            rt.config,
            rt.cancel,
            None,
            Some(rt.compactor),
        )
        .await;
        drop(permit);
        match result {
            Ok(outcome) => {
                state
                    .limiter
                    .record_usage(&key, tokens_estimate, outcome.usage.total());
                axum::Json(agent_outcome_to_response(&outcome, &wire_model)).into_response()
            }
            Err(failure) => {
                state.limiter.record_usage(&key, tokens_estimate, 0);
                map_agent_failure(&failure).into_response()
            }
        }
    } else {
        let permit = match state.in_flight.clone().acquire_owned().await {
            Ok(permit) => permit,
            Err(_) => {
                return GatewayError::service_unavailable("Gateway concurrency limit is closed")
                    .into_response()
            }
        };
        let result = provider_call_with_timeout(
            provider.create_message(req),
            state.config.request_timeout_secs,
        )
        .await;
        drop(permit);
        let resp = match result {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => {
                state.limiter.record_usage(&key, tokens_estimate, 0);
                return map_provider_error(&e).into_response();
            }
            Err(response) => {
                state.limiter.record_usage(&key, tokens_estimate, 0);
                return response;
            }
        };
        state
            .limiter
            .record_usage(&key, tokens_estimate, resp.usage.total());
        axum::Json(to_openai_response(&resp)).into_response()
    }
}

/// `POST /v1/responses` — the agent-native surface (Open Responses).
///
/// Every request runs the agent loop (no relay); internal tool calls execute
/// server-side and stream as items, external calls yield as `function_call`
/// items. `previous_response_id` hydrates the transcript from the in-memory
/// session store (D5), serialized per session (D11). Sessions are retained for
/// both `store: true` and `store: false` (D5).
async fn responses(
    State(state): State<GatewayState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let auth = match auth_key(&headers, &state.config) {
        Ok(k) => k,
        Err(e) => return e.into_response(),
    };

    if state.draining.load(Ordering::Relaxed) {
        return GatewayError::service_unavailable("Gateway is shutting down").into_response();
    }

    let body: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return GatewayError::invalid_request(format!("invalid JSON: {e}")).into_response()
        }
    };
    let parsed = match parse_responses_request(&body) {
        Ok(p) => p,
        Err(e) => return e.into_response(),
    };
    let routing = match parse_routing_headers(&headers) {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };

    let model = &parsed.provider_request.model;
    if !auth.allows_model(model) {
        return GatewayError::forbidden(format!("Key is not allowed to use model '{model}'"))
            .into_response();
    }

    let tokens_estimate = estimate_tokens(&body);
    let (rpm_limit, tpm_limit) = auth.rate_limits(&state.config);
    let key = auth.token;
    match state
        .limiter
        .check_with_limits(&key, tokens_estimate, rpm_limit, tpm_limit)
    {
        crate::auth::RateLimitOutcome::Allowed => {}
        crate::auth::RateLimitOutcome::RpmExhausted(secs) => {
            return GatewayError::rate_limited("Rate limit exceeded (requests/min)", secs)
                .into_response()
        }
        crate::auth::RateLimitOutcome::TpmExhausted(secs) => {
            return GatewayError::rate_limited("Rate limit exceeded (tokens/min)", secs)
                .into_response()
        }
    }

    let (provider, wire_model) =
        match resolve_model(&state.registry, &parsed.provider_request.model) {
            Ok((p, m)) => (p, m),
            Err(e) => return e.into_response(),
        };
    let mut req = parsed.provider_request.clone();
    if let Err(e) = apply_routing_controls(&routing, &parsed.provider_request.model, &mut req) {
        return e.into_response();
    }
    req.model = wire_model.clone();

    // Session continuation (D5/D11): sample over prev.input + prev.output +
    // new input; serialize concurrent continuations on the same id.
    let mut messages = parsed.provider_request.messages.clone();
    let continuation_guard = if let Some(prev_id) = &parsed.previous_response_id {
        match state.sessions.get(prev_id) {
            Some(prev) => {
                let guard = state.sessions.continuation_lock(prev_id).await;
                let mut transcript = prev.input.clone();
                transcript.extend(output_items_to_messages(&prev.output));
                transcript.extend(messages.clone());
                messages = transcript;
                Some(guard)
            }
            None => return GatewayError::previous_response_not_found(prev_id).into_response(),
        }
    } else {
        None
    };
    let _continuation_guard = continuation_guard;
    req.messages = messages;

    let cancel = CancellationToken::new();
    let rt = AgentRuntime::build_responses(&state.config, &parsed, cancel.clone());
    emit_routing_event(
        &state,
        "responses",
        &parsed.provider_request.model,
        provider.id(),
        &wire_model,
        parsed.stream,
        true,
        &routing,
    );
    let response_id = new_response_id();

    if parsed.stream {
        handle_responses_stream(
            state,
            provider,
            req,
            &parsed,
            response_id,
            key,
            tokens_estimate,
            rt,
        )
        .await
    } else {
        let permit = match state.in_flight.clone().acquire_owned().await {
            Ok(permit) => permit,
            Err(_) => {
                return GatewayError::service_unavailable("Gateway concurrency limit is closed")
                    .into_response()
            }
        };
        let result = run_responses_loop(provider, req, &rt, cancel, rt.compactor.clone()).await;
        drop(permit);
        match result {
            Ok((outcome, builder)) => {
                let (status, reason) = outcome_status(&outcome);
                state
                    .limiter
                    .record_usage(&key, tokens_estimate, outcome.usage.total());
                state.sessions.put(ResponseSession {
                    id: response_id.clone(),
                    input: parsed.provider_request.messages.clone(),
                    output: builder.items.clone(),
                    created_at: std::time::Instant::now(),
                });
                axum::Json(responses_object(
                    &response_id,
                    &wire_model,
                    builder.items,
                    &outcome.usage,
                    status,
                    reason,
                    None,
                ))
                .into_response()
            }
            Err(failure) => {
                state.limiter.record_usage(&key, tokens_estimate, 0);
                let error = json!({
                    "message": failure.message,
                    "type": "server_error",
                    "param": null,
                    "code": null,
                });
                axum::Json(responses_object(
                    &response_id,
                    &wire_model,
                    builder_items_or_empty(&failure),
                    &clawde_core::types::UsageInfo::default(),
                    "failed",
                    None,
                    Some(error),
                ))
                .into_response()
            }
        }
    }
}

/// Non-stream loop run with event collection for the Responses builder.
async fn run_responses_loop(
    provider: Arc<dyn LlmProvider>,
    req: ProviderRequest,
    rt: &AgentRuntime,
    cancel: CancellationToken,
    compactor: OverflowCompactor,
) -> Result<(AgentOutcome, ResponsesItemBuilder), AgentFailure> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<LoopEvent>();
    let outcome = run_agent_loop(
        provider,
        req,
        rt.executor.clone(),
        rt.config.clone(),
        cancel,
        Some(tx),
        Some(compactor),
    )
    .await;
    let mut builder = ResponsesItemBuilder::new();
    while let Ok(ev) = rx.try_recv() {
        builder.push(&ev);
    }
    builder.finalize();
    outcome.map(|o| (o, builder))
}

/// Partial items for a failed response (D10: fail with the partial transcript).
fn builder_items_or_empty(failure: &AgentFailure) -> Vec<Value> {
    failure
        .partial
        .as_deref()
        .map(|m| vec![json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": m.get_all_text()}]})])
        .unwrap_or_default()
}

/// Streaming handler: relay `create_message_stream` -> SSE chunks, or the
/// agent loop with silent intermediate turns (D1).
async fn handle_stream(
    state: GatewayState,
    provider: Arc<dyn LlmProvider>,
    req: ProviderRequest,
    parsed: &ParsedRequest,
    key: String,
    tokens_estimate: u64,
    agent: Option<AgentRuntime>,
) -> Response {
    let permit = match state.in_flight.clone().acquire_owned().await {
        Ok(permit) => permit,
        Err(_) => {
            return GatewayError::service_unavailable("Gateway concurrency limit is closed")
                .into_response()
        }
    };
    if let Some(rt) = agent {
        return handle_agent_stream(
            state,
            provider,
            req,
            parsed,
            UsageAccount {
                key,
                estimate: tokens_estimate,
            },
            permit,
            rt,
        )
        .await;
    }
    let include_usage = parsed.include_usage;
    let stream = match provider_call_with_timeout(
        provider.create_message_stream(req),
        state.config.request_timeout_secs,
    )
    .await
    {
        Ok(Ok(stream)) => stream,
        Ok(Err(e)) => {
            drop(permit);
            state.limiter.record_usage(&key, tokens_estimate, 0);
            return map_provider_error(&e).into_response();
        }
        Err(response) => {
            drop(permit);
            state.limiter.record_usage(&key, tokens_estimate, 0);
            return response;
        }
    };

    state.active_streams.fetch_add(1, Ordering::SeqCst);
    let active = state.active_streams.clone();
    let limiter = state.limiter.clone();
    let force_cancel = state.force_cancel.clone();
    let mut translator = StreamTranslator::new(include_usage);
    let sse = async_stream::stream! {
        use futures::StreamExt;
        let _guard = ActiveStreamGuard(active);
        let _permit = permit;
        let mut stream = stream;
        let mut final_usage = None;
        let mut usage_reconciled = false;
        while let Some(event) = tokio::select! {
            event = stream.next() => event,
            _ = force_cancel.cancelled() => None,
        } {
            match event {
                Ok(ev) => {
                    for chunk in translator.push(&ev) {
                        match Event::default().json_data(chunk) {
                            Ok(e) => yield Ok::<_, std::convert::Infallible>(e),
                            Err(_) => {}
                        }
                    }
                    if let StreamEvent::MessageDelta { usage: Some(usage), .. } = &ev {
                        final_usage = Some(usage.clone());
                    }
                    // A mid-stream Error event also terminates the SSE stream
                    // cleanly with [DONE] (OpenAI closes the stream on error).
                    let terminal = matches!(
                        ev,
                        StreamEvent::MessageStop | StreamEvent::Error { .. }
                    );
                    if terminal {
                        if let Some(usage) = final_usage.take() {
                            limiter.record_usage(&key, tokens_estimate, usage.total());
                            usage_reconciled = true;
                        }
                        yield Ok::<_, std::convert::Infallible>(
                            Event::default().data("[DONE]"),
                        );
                        break;
                    }
                }
                Err(e) => {
                    let ge = map_provider_error(&e);
                    if let Ok(ev) = Event::default().json_data(json!({
                        "error": {"message": ge.message}
                    })) {
                        yield Ok::<_, std::convert::Infallible>(ev);
                    }
                    break;
                }
            }
        }
        // A transport may end without a MessageStop. Do not leave the
        // request estimate charged forever, but only reconcile when the
        // provider supplied authoritative usage.
        if !usage_reconciled {
            if let Some(usage) = final_usage {
                limiter.record_usage(&key, tokens_estimate, usage.total());
            } else {
                // Failed, cancelled, or usage-less streams must not consume
                // the request estimate permanently.
                limiter.record_usage(&key, tokens_estimate, 0);
            }
        }
    };

    Sse::new(sse).into_response()
}

/// Per-request usage-accounting handle (key + token estimate for TPM).
struct UsageAccount {
    key: String,
    estimate: u64,
}

/// Agent-mode streaming: run the loop to completion, then render ONLY the
/// final turn (D1 — silent intermediate turns). Internal tool executions
/// never surface as SSE chunks; external (yielded) calls stream exactly as
/// relay mode does (`finish_reason: tool_calls`). A client disconnect drops
/// the generator, which cancels the per-request token so in-flight tool
/// execution is aborted (D16).
async fn handle_agent_stream(
    state: GatewayState,
    provider: Arc<dyn LlmProvider>,
    req: ProviderRequest,
    parsed: &ParsedRequest,
    account: UsageAccount,
    permit: OwnedSemaphorePermit,
    rt: AgentRuntime,
) -> Response {
    let AgentRuntime {
        executor,
        config,
        cancel,
        compactor,
    } = rt;
    let include_usage = parsed.include_usage;
    // The executor is an Arc so the SSE generator owns it ('static + Send).
    let active = state.active_streams.clone();
    let limiter = state.limiter.clone();
    let force_cancel = state.force_cancel.clone();
    let model = req.model.clone();
    let UsageAccount {
        key,
        estimate: tokens_estimate,
    } = account;

    let sse = async_stream::stream! {
        let _guard = ActiveStreamGuard(active);
        let _permit = permit;
        let _cancel_on_drop = CancelOnDrop(cancel.clone());

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<LoopEvent>();
        let mut events: Vec<LoopEvent> = Vec::new();
        let outcome = tokio::select! {
            outcome = run_agent_loop(
                provider,
                req,
                executor,
                config,
                cancel.clone(),
                Some(tx),
                Some(compactor),
            ) => outcome,
            _ = force_cancel.clone().cancelled_owned() => Err(AgentFailure::cancelled()),
        };
        while let Ok(ev) = rx.try_recv() {
            events.push(ev);
        }

        match &outcome {
            Ok(outcome) => {
                limiter.record_usage(&key, tokens_estimate, outcome.usage.total());
                for chunk in agent_stream_chunks(outcome, &events, include_usage, &model) {
                    match Event::default().json_data(chunk) {
                        Ok(e) => yield Ok::<_, std::convert::Infallible>(e),
                        Err(_) => {}
                    }
                }
            }
            Err(failure) => {
                limiter.record_usage(&key, tokens_estimate, 0);
                let ge = map_agent_failure(failure);
                if let Ok(ev) = Event::default().json_data(json!({
                    "error": {"message": ge.message}
                })) {
                    yield Ok::<_, std::convert::Infallible>(ev);
                }
            }
        }
        yield Ok::<_, std::convert::Infallible>(Event::default().data("[DONE]"));
    };

    Sse::new(sse).into_response()
}

/// Agent-mode Responses streaming: semantic events (Open Responses) stream
/// incrementally as the loop runs — items, text deltas, tool calls AND their
/// outputs all surface (unlike chat completions' silent turns, D1). Terminates
/// with `response.completed` / `response.incomplete` / `response.failed` and
/// `[DONE]`. A client disconnect drops the generator, which cancels the
/// per-request token so in-flight tool execution is aborted (D16).
#[allow(clippy::too_many_arguments)]
async fn handle_responses_stream(
    state: GatewayState,
    provider: Arc<dyn LlmProvider>,
    req: ProviderRequest,
    parsed: &ParsedResponsesRequest,
    response_id: String,
    key: String,
    tokens_estimate: u64,
    rt: AgentRuntime,
) -> Response {
    let AgentRuntime {
        executor,
        config,
        cancel,
        compactor,
    } = rt;
    let active = state.active_streams.clone();
    let limiter = state.limiter.clone();
    let force_cancel = state.force_cancel.clone();
    let sessions = state.sessions.clone();
    let model = req.model.clone();
    let input_messages = parsed.provider_request.messages.clone();

    let sse = async_stream::stream! {
        let _guard = ActiveStreamGuard(active);
        let _cancel_on_drop = CancelOnDrop(cancel.clone());

        let skeleton = response_skeleton(&response_id, &model);
        yield Ok::<_, std::convert::Infallible>(Event::default().json_data(json!({
            "type": "response.created",
            "response": skeleton,
        })).unwrap_or_default());
        yield Ok::<_, std::convert::Infallible>(Event::default().json_data(json!({
            "type": "response.in_progress",
            "response": response_skeleton(&response_id, &model),
        })).unwrap_or_default());

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<LoopEvent>();
        let mut builder = ResponsesItemBuilder::new();
        let run = run_agent_loop(
            provider,
            req,
            executor,
            config,
            cancel.clone(),
            Some(tx),
            Some(compactor),
        );
        tokio::pin!(run);
        let outcome = loop {
            tokio::select! {
                biased;
                result = &mut run => break result,
                ev = rx.recv() => {
                    match ev {
                        Some(ev) => {
                            for chunk in builder.push(&ev) {
                                if let Ok(e) = Event::default().json_data(chunk) {
                                    yield Ok::<_, std::convert::Infallible>(e);
                                }
                            }
                        }
                        // All senders dropped but run not yet ready: yield so
                        // the loop future can make progress.
                        None => tokio::task::yield_now().await,
                    }
                }
                _ = force_cancel.clone().cancelled_owned() => {
                    break Err(AgentFailure::cancelled());
                }
            }
        };
        while let Ok(ev) = rx.try_recv() {
            for chunk in builder.push(&ev) {
                if let Ok(e) = Event::default().json_data(chunk) {
                    yield Ok::<_, std::convert::Infallible>(e);
                }
            }
        }
        for chunk in builder.finalize() {
            if let Ok(e) = Event::default().json_data(chunk) {
                yield Ok::<_, std::convert::Infallible>(e);
            }
        }

        match &outcome {
            Ok(outcome) => {
                limiter.record_usage(&key, tokens_estimate, outcome.usage.total());
                let (status, reason) = outcome_status(outcome);
                let obj = responses_object(
                    &response_id,
                    &model,
                    builder.items.clone(),
                    &outcome.usage,
                    status,
                    reason,
                    None,
                );
                sessions.put(ResponseSession {
                    id: response_id.clone(),
                    input: input_messages,
                    output: builder.items.clone(),
                    created_at: std::time::Instant::now(),
                });
                let event_type = if status == "completed" {
                    "response.completed"
                } else {
                    "response.incomplete"
                };
                if let Ok(e) = Event::default().json_data(json!({"type": event_type, "response": obj.clone()})) {
                    yield Ok::<_, std::convert::Infallible>(e);
                }
                // Terminal event with the full response object (Open Responses).
                if let Ok(e) = Event::default().json_data(json!({"type": "response.done", "response": obj})) {
                    yield Ok::<_, std::convert::Infallible>(e);
                }
            }
            Err(failure) => {
                limiter.record_usage(&key, tokens_estimate, 0);
                let error = json!({
                    "message": failure.message,
                    "type": "server_error",
                    "param": null,
                    "code": null,
                });
                let obj = responses_object(
                    &response_id,
                    &model,
                    builder.items.clone(),
                    &clawde_core::types::UsageInfo::default(),
                    "failed",
                    None,
                    Some(error),
                );
                if let Ok(e) = Event::default().json_data(json!({"type": "response.failed", "response": obj.clone()})) {
                    yield Ok::<_, std::convert::Infallible>(e);
                }
                if let Ok(e) = Event::default().json_data(json!({"type": "response.done", "response": obj})) {
                    yield Ok::<_, std::convert::Infallible>(e);
                }
            }
        }
        yield Ok::<_, std::convert::Infallible>(Event::default().data("[DONE]"));
    };

    Sse::new(sse).into_response()
}

/// Drop guard that cancels the per-request token when the SSE stream is
/// dropped (client disconnect / shutdown), so in-flight tool execution stops.
struct CancelOnDrop(CancellationToken);
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

// The Err variant IS the HTTP error response (gateway error rendered via
// into_response), not an error type needing boxing.
#[allow(clippy::result_large_err)]
async fn provider_call_with_timeout<T>(
    future: impl std::future::Future<Output = T>,
    timeout_secs: u64,
) -> Result<T, Response> {
    if timeout_secs == 0 {
        return Ok(future.await);
    }
    match tokio::time::timeout(Duration::from_secs(timeout_secs), future).await {
        Ok(result) => Ok(result),
        Err(_) => Err(GatewayError::timeout("Upstream request timed out").into_response()),
    }
}

/// Whether `id` names a model the gateway can resolve, for `/v1/models` and
/// `/v1/models/{id}`. This includes exact pinned free models and
/// `provider/model` ids, not just the canonical provider entries.
fn is_known_model_id(registry: &ProviderRegistry, id: &str) -> bool {
    if matches!(id, "free" | "auto" | "free/auto") {
        return true;
    }
    if clawde_api::FREE_CATALOG
        .iter()
        .any(|upstream| id == format!("free/{}", upstream.id))
    {
        return true;
    }
    if let Some((provider, model)) = id.split_once('/') {
        if provider == "free" {
            return !model.is_empty();
        }
        if clawde_api::FREE_CATALOG
            .iter()
            .any(|upstream| upstream.id == provider)
        {
            return !model.is_empty();
        }
        if !model.is_empty()
            && registry
                .get(&clawde_core::ProviderId::from(provider))
                .is_some()
        {
            return true;
        }
    }
    registry.get(&clawde_core::ProviderId::from(id)).is_some()
}

fn push_model_entry(data: &mut Vec<Value>, id: &str, owned_by: &str) {
    if data
        .iter()
        .any(|entry| entry.get("id").and_then(Value::as_str) == Some(id))
    {
        return;
    }
    data.push(json!({
        "id": id,
        "object": "model",
        "created": 0,
        "owned_by": owned_by,
    }));
}

/// `GET /v1/models` — synthetic free-catalog entries + registered providers.
async fn list_models(State(state): State<GatewayState>, headers: HeaderMap) -> Response {
    let auth = match auth_key(&headers, &state.config) {
        Ok(k) => k,
        Err(e) => return e.into_response(),
    };

    let mut data: Vec<Value> = Vec::new();
    for upstream in clawde_api::FREE_CATALOG {
        let id = format!("free/{}", upstream.id);
        if !auth.allows_model(&id) {
            continue;
        }
        push_model_entry(&mut data, &id, upstream.title);
    }
    if auth.allows_model("free/auto") {
        push_model_entry(&mut data, "free/auto", "clawde-free");
    }
    for id in state.registry.provider_ids() {
        let id_text = id.to_string();
        if !auth.allows_model(&id_text) {
            continue;
        }
        if let Some(p) = state.registry.get(id) {
            push_model_entry(&mut data, &id_text, p.name());
        }
    }

    // A scoped key with an exact-model allowlist (for example
    // `free/groq/llama-3.3-70b-versatile` or `groq/llama-3.3-70b-versatile`)
    // would otherwise see an empty list because canonical entries are wildcard
    // prefixes. Include every allowed pinned model the gateway can resolve,
    // plus the default pinned entry for wildcard patterns like `groq/*`.
    if let Some(vk) = auth.virtual_key {
        for pattern in &vk.allowed_models {
            if let Some(prefix) = pattern.strip_suffix('*') {
                for upstream in clawde_api::FREE_CATALOG {
                    let default_id = format!("{}/{}", upstream.id, upstream.default_model);
                    if default_id.starts_with(prefix) && auth.allows_model(&default_id) {
                        push_model_entry(&mut data, &default_id, upstream.title);
                    }
                    let free_default = format!("free/{}/{}", upstream.id, upstream.default_model);
                    if free_default.starts_with(prefix) && auth.allows_model(&free_default) {
                        push_model_entry(&mut data, &free_default, upstream.title);
                    }
                }
            } else if !pattern.is_empty()
                && auth.allows_model(pattern)
                && is_known_model_id(&state.registry, pattern)
            {
                let owned_by = if pattern.starts_with("free/") {
                    "clawde-free".to_string()
                } else {
                    pattern
                        .split_once('/')
                        .and_then(|(provider, _)| {
                            state
                                .registry
                                .get(&clawde_core::ProviderId::from(provider))
                                .map(|p| p.name().to_string())
                        })
                        .unwrap_or_else(|| "clawde".to_string())
                };
                push_model_entry(&mut data, pattern, &owned_by);
            }
        }
    }
    axum::Json(json!({"object": "list", "data": data})).into_response()
}

/// `GET /v1/models/{id}` — single model lookup.
async fn get_model(
    State(state): State<GatewayState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let auth = match auth_key(&headers, &state.config) {
        Ok(k) => k,
        Err(e) => return e.into_response(),
    };
    let known = is_known_model_id(&state.registry, &id);
    if !known || !auth.allows_model(&id) {
        return GatewayError::model_not_found(format!("Model '{id}' not found")).into_response();
    }
    axum::Json(json!({
        "id": id,
        "object": "model",
        "created": 0,
        "owned_by": "clawde",
    }))
    .into_response()
}

/// `GET /healthz` — liveness. Returns 503 while draining.
async fn healthz(State(state): State<GatewayState>) -> Response {
    if state.draining.load(Ordering::Relaxed) {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            axum::Json(json!({"status": "shutting_down"})),
        )
            .into_response();
    }
    axum::Json(json!({"status": "ok"})).into_response()
}

/// `GET /status` — key-ring/cooldown/readiness surface (auth-gated).
async fn status(State(state): State<GatewayState>, headers: HeaderMap) -> Response {
    let auth = match auth_key(&headers, &state.config) {
        Ok(k) => k,
        Err(e) => return e.into_response(),
    };
    if !auth.is_full() {
        return GatewayError::forbidden("Endpoint requires an unrestricted gateway key")
            .into_response();
    }
    axum::Json(status_payload(
        &state.registry,
        state.active_streams.load(Ordering::SeqCst),
    ))
    .into_response()
}

/// `GET /metrics` — Prometheus text exposition (auth-gated).
async fn metrics(State(state): State<GatewayState>, headers: HeaderMap) -> Response {
    let auth = match auth_key(&headers, &state.config) {
        Ok(k) => k,
        Err(e) => return e.into_response(),
    };
    if !auth.is_full() {
        return GatewayError::forbidden("Endpoint requires an unrestricted gateway key")
            .into_response();
    }
    let body = state.metrics.render_prometheus(
        &state.registry,
        state.active_streams.load(Ordering::SeqCst),
        state.draining.load(Ordering::Relaxed),
    );
    (
        StatusCode::OK,
        [(
            axum::http::header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        body,
    )
        .into_response()
}

/// Build the `/status` JSON body. Kept pure so the readiness sections can be
/// checked without binding a socket. `providers` stays the existing key-ring
/// summary; the per-upstream lists are the readiness snapshot the TUI and
/// `/keys health` already read from ProviderRegistry.
fn status_payload(registry: &ProviderRegistry, active_streams: usize) -> Value {
    // Capacity rows are API telemetry structs without Serialize; shape them
    // explicitly here so the field names stay stable and the API crate does
    // not gain a serde dependency for a gateway response.
    let capacity: Vec<Value> = registry
        .upstream_capacity_summaries()
        .into_iter()
        .map(|(provider, entries)| {
            let upstreams: Vec<Value> = entries
                .iter()
                .map(|status| {
                    json!({
                        "upstream_id": status.upstream_id,
                        "source": status.source.label(),
                        "utilization_pct": status.utilization_pct,
                        "tokens_pct_used": status.tokens_pct_used,
                        "requests_pct_used": status.requests_pct_used,
                        "retry_after_secs": status.retry_after_secs,
                        "reset_at_unix": status.reset_at_unix,
                    })
                })
                .collect();
            json!({"provider": provider, "upstreams": upstreams})
        })
        .collect();
    let privacy_filters: Vec<Value> = registry
        .privacy_filter_summaries()
        .into_iter()
        .map(|(provider, filter)| json!({"provider": provider, "filter": filter}))
        .collect();
    let free_upstreams: Vec<Value> = clawde_api::FREE_CATALOG
        .iter()
        .map(|upstream| {
            json!({
                "id": upstream.id,
                "title": upstream.title,
                "training_policy": upstream.training_policy.as_str(),
                "source": upstream.privacy_source,
                "verified": upstream.privacy_verified,
            })
        })
        .collect();
    json!({
        "providers": registry.key_ring_summaries(),
        "privacy_filters": privacy_filters,
        "free_upstreams": free_upstreams,
        "key_health": registry.upstream_key_health_summaries(),
        "cooldowns": registry.upstream_cooldown_summaries(),
        "capacity": capacity,
        "success_rates": registry.upstream_success_rate_summaries(),
        "last_failures": registry.upstream_last_failure_summaries(),
        "free_usage": clawde_api::providers::free::free_usage_snapshot(),
        "free_continuity": clawde_api::providers::free::continuity_snapshot(),
        "active_streams": active_streams,
    })
}

/// Drop guard that decrements the active-stream counter.
struct ActiveStreamGuard(Arc<AtomicUsize>);
impl Drop for ActiveStreamGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Build the full gateway state + app and serve until cancelled.
///
/// This is the entry point used by both `clawde serve` (CLI) and the
/// standalone `clawde-gateway` binary. It wires signal handlers, builds the
/// registry, and serves with graceful shutdown (SSE drain).
pub async fn run_gateway(config: &EffectiveGatewayConfig) -> anyhow::Result<()> {
    use crate::shutdown::{install_signal_handlers, ShutdownCoordinator};

    if !config.allow_non_loopback {
        let is_loopback = config
            .listen
            .parse::<std::net::SocketAddr>()
            .map(|addr| addr.ip().is_loopback())
            .unwrap_or(false);
        if !is_loopback {
            anyhow::bail!(
                "Refusing to bind non-loopback address {} without --allow-non-loopback",
                config.listen
            );
        }
    }
    if config.tls_cert_path.is_some() || config.tls_key_path.is_some() {
        anyhow::bail!(
            "TLS configuration is not supported by the current gateway listener; use a TLS reverse proxy"
        );
    }
    let registry = build_registry();
    let coordinator = ShutdownCoordinator::new(config.shutdown_grace_secs);
    install_signal_handlers(coordinator.cancel.clone());

    let state = GatewayState {
        config: config.clone(),
        limiter: Arc::new(RateLimiter::new(config.rpm, config.tpm)),
        registry,
        draining: coordinator.draining.clone(),
        active_streams: coordinator.active_streams.clone(),
        in_flight: Arc::new(Semaphore::new(config.max_in_flight_per_upstream.max(1))),
        force_cancel: coordinator.force_cancel.clone(),
        sessions: Arc::new(SessionStore::new(
            config.session_capacity,
            config.session_ttl_secs,
        )),
        metrics: Arc::new(GatewayMetrics::new()),
        routing_events: Arc::new(RoutingEventLog::new(config.routing_events_path.clone())),
    };
    if let Some(path) = state.routing_events.path() {
        tracing::info!("gateway routing events -> {}", path.display());
    }

    let app = build_router(state);
    let listener = tokio::net::TcpListener::bind(&config.listen).await?;
    tracing::info!("gateway listening on http://{}", config.listen);

    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            coordinator.cancel.cancelled().await;
            coordinator.begin_shutdown().await;
        })
        .await?;
    Ok(())
}

#[cfg(test)]
mod status_tests {
    use super::*;

    #[test]
    fn status_payload_includes_readiness_sections() {
        let registry = ProviderRegistry::new();
        let payload = status_payload(&registry, 3);
        assert!(payload["providers"].is_array());
        assert!(payload["key_health"].is_array());
        assert!(payload["cooldowns"].is_array());
        assert!(payload["capacity"].is_array());
        assert!(payload["success_rates"].is_array());
        assert!(payload["last_failures"].is_array());
        assert_eq!(
            payload["free_usage"]["baseline"]["model"],
            clawde_api::providers::free::FREE_USAGE_BASELINE_MODEL
        );
        assert!(payload["free_usage"]["totals"]["requests"].is_u64());
        assert!(payload["free_usage"]["upstreams"].is_object());
        assert!(payload["free_continuity"]["counters"]["turns"].is_u64());
        assert!(payload["free_continuity"]
            .get("fallback_success_rate")
            .is_some());
        assert!(payload["privacy_filters"].is_array());
        let upstreams = payload["free_upstreams"]
            .as_array()
            .expect("free_upstreams is an array");
        assert_eq!(upstreams.len(), clawde_api::FREE_CATALOG.len());
        let groq = upstreams
            .iter()
            .find(|row| row["id"] == "groq")
            .expect("groq row");
        assert_eq!(groq["training_policy"], "no-training");
        assert_eq!(groq["verified"], "2026-12-15");
        assert!(groq["source"]
            .as_str()
            .unwrap_or("")
            .starts_with("https://"));
        let nvidia = upstreams
            .iter()
            .find(|row| row["id"] == "nvidia")
            .expect("nvidia row");
        assert_eq!(nvidia["training_policy"], "free-tier-trains");
        assert_eq!(payload["active_streams"], 3);
    }

    #[test]
    fn status_payload_reports_active_privacy_filter() {
        let free = clawde_api::FreeProvider::with_routing(
            Vec::new(),
            clawde_api::providers::free::RoutingConfig {
                privacy_filter: PrivacyFilter::NoTraining,
                ..Default::default()
            },
            false,
        );
        let mut registry = ProviderRegistry::new();
        registry.register(Arc::new(free));
        let payload = status_payload(&registry, 0);
        assert_eq!(payload["privacy_filters"][0]["provider"], "free");
        assert_eq!(payload["privacy_filters"][0]["filter"], "no-training");
    }
}
