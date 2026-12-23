//! Gateway error envelope — maps `ProviderError` and gateway-local errors to
//! OpenAI-style `{ "error": { "message", "type", "param", "code" } }` responses.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};

/// Structured details attached to a chain-exhaustion response.
#[derive(Debug, Clone)]
pub struct GatewayExhaustion {
    /// Upstream provider ids tried before chain exhaustion.
    pub tried: Vec<String>,
    /// Next model id worth trying after chain exhaustion.
    pub suggested_model: Option<String>,
}

/// A gateway error that maps to an OpenAI-style error envelope.
#[derive(Debug, Clone)]
pub struct GatewayError {
    pub status: StatusCode,
    pub error_type: String,
    pub message: String,
    /// Optional `param` field (e.g. the offending request field).
    pub param: Option<Box<str>>,
    /// Optional `code` field (e.g. `rate_limit_exceeded`).
    pub code: Option<String>,
    /// Optional `Retry-After` seconds for 429 responses.
    pub retry_after_secs: Option<u64>,
    /// Chain-exhaustion details; `None` for ordinary gateway errors.
    pub exhaustion: Option<Box<GatewayExhaustion>>,
}

impl GatewayError {
    pub fn new(status: StatusCode, error_type: &str, message: impl Into<String>) -> Self {
        Self {
            status,
            error_type: error_type.to_string(),
            message: message.into(),
            param: None,
            code: None,
            retry_after_secs: None,
            exhaustion: None,
        }
    }

    /// `400 invalid_request_error` — structurally invalid body or unsupported
    /// feature (e.g. `n > 1`).
    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "invalid_request_error", message)
    }

    /// `401 authentication_error` — missing/invalid bearer key.
    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "authentication_error", message)
    }

    /// `403 permission_error` — the key lacks access to this model or endpoint.
    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, "permission_error", message)
    }

    /// `429 rate_limit_error` — RPM/TPM budget exhausted.
    pub fn rate_limited(message: impl Into<String>, retry_after_secs: u64) -> Self {
        Self {
            status: StatusCode::TOO_MANY_REQUESTS,
            error_type: "rate_limit_error".to_string(),
            message: message.into(),
            param: None,
            code: Some("rate_limit_exceeded".to_string()),
            retry_after_secs: Some(retry_after_secs),
            exhaustion: None,
        }
    }

    /// `404 model_not_found` — unknown model id.
    pub fn model_not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, "model_not_found", message)
    }

    /// `503 service_unavailable` — chain exhaustion before first byte.
    pub fn service_unavailable(message: impl Into<String>) -> Self {
        Self::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "service_unavailable",
            message,
        )
    }

    /// `504 gateway_timeout` — the configured upstream deadline elapsed.
    pub fn timeout(message: impl Into<String>) -> Self {
        Self::new(StatusCode::GATEWAY_TIMEOUT, "gateway_timeout", message)
    }

    /// `400 previous_response_not_found` — a `previous_response_id` referenced
    /// a session that was evicted or expired (D5/D6 per Open Responses).
    pub fn previous_response_not_found(id: &str) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            error_type: "invalid_request_error".to_string(),
            message: format!("Previous response with id '{id}' not found"),
            param: Some("previous_response_id".into()),
            code: Some("previous_response_not_found".to_string()),
            retry_after_secs: None,
            exhaustion: None,
        }
    }

    /// Add chain-exhaustion details to an error response.
    pub fn with_exhaustion(mut self, tried: &[String], suggested_model: Option<&str>) -> Self {
        self.exhaustion = Some(Box::new(GatewayExhaustion {
            tried: tried.to_vec(),
            suggested_model: suggested_model.map(str::to_string),
        }));
        self
    }
}

impl IntoResponse for GatewayError {
    fn into_response(self) -> Response {
        let mut resp = Json(error_body(&self)).into_response();
        *resp.status_mut() = self.status;
        if let Some(retry_after) = self.retry_after_secs {
            if let Ok(v) = axum::http::HeaderValue::from_str(&retry_after.to_string()) {
                resp.headers_mut()
                    .insert(axum::http::header::RETRY_AFTER, v);
            }
        }
        resp
    }
}

/// Map a `ProviderError` from the upstream to a `GatewayError`.
///
/// Never leaks upstream API keys or raw URLs — only status codes + route.
/// Chain exhaustion (all upstreams failed before first byte) is handled by
/// the router, which lists attempted upstream ids (never keys).
pub fn map_provider_error(err: &clawde_api::ProviderError) -> GatewayError {
    use clawde_api::ProviderError::*;
    let detail = |prefix: &str, message: &str| {
        if message.trim().is_empty() {
            prefix.to_string()
        } else {
            format!("{prefix}: {message}")
        }
    };
    match err {
        AuthFailed { message, .. } => GatewayError::unauthorized(detail(
            "Authentication failed with the upstream provider",
            message,
        )),
        RateLimited { retry_after, .. } => {
            let retry_after = retry_after.unwrap_or(60);
            GatewayError::rate_limited("Upstream rate limit exceeded", retry_after)
        }
        QuotaExceeded { message, .. } => {
            GatewayError::rate_limited(detail("Upstream quota exhausted", message), 3600)
        }
        Timeout { timeout_secs, .. } => GatewayError {
            status: StatusCode::GATEWAY_TIMEOUT,
            error_type: "api_error".to_string(),
            message: format!("Upstream request timed out after {timeout_secs}s"),
            param: None,
            code: None,
            retry_after_secs: None,
            exhaustion: None,
        },
        ServerError {
            status, message, ..
        } => {
            let status = status.unwrap_or(502);
            GatewayError {
                status: StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
                error_type: "api_error".to_string(),
                message: detail(&format!("Upstream server error (HTTP {status})"), message),
                param: None,
                code: None,
                retry_after_secs: None,
                exhaustion: None,
            }
        }
        InvalidRequest { message, .. } => {
            GatewayError::invalid_request(detail("Invalid request rejected by upstream", message))
        }
        ContentFiltered { message, .. } => GatewayError::invalid_request(detail(
            "Response blocked by upstream content filter",
            message,
        )),
        ContextOverflow { message, .. } => {
            GatewayError::invalid_request(detail("Request exceeds model context window", message))
        }
        ModelNotFound {
            model, suggestions, ..
        } => {
            let mut message = format!("Model '{model}' not found on upstream");
            if !suggestions.is_empty() {
                message.push_str(&format!(" (suggestions: {})", suggestions.join(", ")));
            }
            GatewayError::model_not_found(message)
        }
        StreamError { message, .. } => GatewayError {
            status: StatusCode::BAD_GATEWAY,
            error_type: "api_error".to_string(),
            message: detail("Upstream stream error", message),
            param: None,
            code: None,
            retry_after_secs: None,
            exhaustion: None,
        },
        Other {
            status, message, ..
        } => {
            let status = status.unwrap_or(502);
            GatewayError {
                status: StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
                error_type: "api_error".to_string(),
                message: detail(&format!("Upstream error (HTTP {status})"), message),
                param: None,
                code: None,
                retry_after_secs: None,
                exhaustion: None,
            }
        }
        Exhausted {
            message,
            tried,
            retry_after_secs,
            suggested_model,
            last_rejection,
            rate_limited,
            ..
        } => {
            let mut mapped = if let Some(inner) = last_rejection {
                map_provider_error(inner)
            } else if *rate_limited {
                GatewayError::rate_limited(
                    "Upstream rate limit exceeded",
                    retry_after_secs.unwrap_or(60),
                )
            } else {
                GatewayError::service_unavailable("Free upstreams exhausted")
            };
            if !message.trim().is_empty() {
                mapped.message = message.clone();
            }
            mapped.retry_after_secs = if last_rejection.is_some() {
                None
            } else {
                retry_after_secs.or(mapped.retry_after_secs)
            };
            mapped = mapped.with_exhaustion(tried.as_ref(), suggested_model.as_deref());
            mapped
        }
    }
}

/// Map an agent-loop failure to a `GatewayError`.
///
/// - context overflow (compaction exhausted) → 400 (OpenAI uses
///   `context_length_exceeded` semantics),
/// - rate limit / quota → 429 with Retry-After,
/// - cancellation → 503 (shutdown drain),
/// - anything else → 502 api_error.
pub fn map_agent_failure(failure: &crate::agent::AgentFailure) -> GatewayError {
    if failure.context_overflow {
        return GatewayError::invalid_request(failure.message.clone());
    }
    if let Some(retry) = failure.retry_after_secs {
        return GatewayError::rate_limited(failure.message.clone(), retry);
    }
    if failure.message == "Request cancelled" {
        return GatewayError::service_unavailable("Request cancelled (gateway draining)");
    }
    GatewayError {
        status: StatusCode::BAD_GATEWAY,
        error_type: "api_error".to_string(),
        message: failure.message.clone(),
        param: None,
        code: None,
        retry_after_secs: None,
        exhaustion: None,
    }
}

/// Convenience: a `Value`-shaped OpenAI error body (used in tests).
pub fn error_body(e: &GatewayError) -> Value {
    let mut error = json!({
        "message": e.message,
        "type": e.error_type,
        "param": e.param.as_deref(),
        "code": e.code,
    });
    if let Some(extra) = &e.exhaustion {
        if let Some(obj) = error.as_object_mut() {
            if !extra.tried.is_empty() {
                obj.insert("tried".to_string(), json!(extra.tried));
            }
            if let Some(suggested) = &extra.suggested_model {
                obj.insert("suggested_model".to_string(), json!(suggested));
            }
        }
    }
    json!({ "error": error })
}
