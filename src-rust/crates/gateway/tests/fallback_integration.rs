use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use clawde_api::provider_types::{
    ProviderCapabilities, ProviderRequest, ProviderResponse, ProviderStatus, StopReason,
    StreamEvent, SystemPromptStyle,
};
use clawde_api::providers::{
    catalog_entry, FreeEntry, FreeProvider, RoutingConfig, RoutingStrategy,
};
use clawde_api::{LlmProvider, ProviderError, ProviderRegistry};
use clawde_core::provider_id::ProviderId;
use clawde_core::types::{ContentBlock, UsageInfo};
use clawde_gateway::auth::RateLimiter;
use clawde_gateway::config::EffectiveGatewayConfig;
use clawde_gateway::router::{build_router, GatewayState};
use futures::Stream;
use tower::ServiceExt;

struct ScriptedProvider {
    id: ProviderId,
    calls: AtomicUsize,
    result: ScriptedResult,
}

enum ScriptedResult {
    Failure,
    RateLimited(Option<u64>),
    InvalidRequest(&'static str),
    Success,
}

#[async_trait]
impl LlmProvider for ScriptedProvider {
    fn id(&self) -> &ProviderId {
        &self.id
    }

    fn name(&self) -> &str {
        "gateway-test-provider"
    }

    async fn create_message(
        &self,
        request: ProviderRequest,
    ) -> Result<ProviderResponse, ProviderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        match self.result {
            ScriptedResult::Failure => Err(ProviderError::ServerError {
                provider: self.id.clone(),
                status: Some(503),
                message: "scripted upstream failure".to_string(),
                is_retryable: true,
            }),
            ScriptedResult::RateLimited(retry_after) => Err(ProviderError::RateLimited {
                provider: self.id.clone(),
                retry_after,
            }),
            ScriptedResult::InvalidRequest(message) => Err(ProviderError::InvalidRequest {
                provider: self.id.clone(),
                message: message.to_string(),
            }),
            ScriptedResult::Success => Ok(ProviderResponse {
                id: "gateway-test-response".to_string(),
                content: vec![ContentBlock::Text {
                    text: "fallback worked".to_string(),
                }],
                stop_reason: StopReason::EndTurn,
                usage: UsageInfo {
                    input_tokens: 3,
                    output_tokens: 2,
                    ..UsageInfo::default()
                },
                model: request.model,
                rate_limit: None,
            }),
        }
    }

    async fn create_message_stream(
        &self,
        _request: ProviderRequest,
    ) -> Result<Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send>>, ProviderError>
    {
        Err(ProviderError::ServerError {
            provider: self.id.clone(),
            status: Some(503),
            message: "streaming is not part of this test".to_string(),
            is_retryable: true,
        })
    }

    async fn health_check(&self) -> Result<ProviderStatus, ProviderError> {
        Ok(ProviderStatus::Healthy)
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            streaming: false,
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

fn free_entry(id: &'static str, provider: Arc<ScriptedProvider>) -> FreeEntry {
    FreeEntry {
        upstream: *catalog_entry(id).expect("test upstream must be in the free catalog"),
        provider,
        effective_model: Some(format!("{id}/test-model")),
    }
}

fn gateway_state(registry: ProviderRegistry) -> GatewayState {
    GatewayState {
        limiter: Arc::new(RateLimiter::new(100, 100_000)),
        registry: Arc::new(registry),
        draining: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        active_streams: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        in_flight: Arc::new(tokio::sync::Semaphore::new(8)),
        force_cancel: tokio_util::sync::CancellationToken::new(),
        sessions: Arc::new(clawde_gateway::session::SessionStore::new(16, 3600)),
        config: EffectiveGatewayConfig {
            allowed_keys: vec!["gateway-test-key".to_string()],
            ..Default::default()
        },
        metrics: Arc::new(clawde_gateway::GatewayMetrics::new()),
        routing_events: Arc::new(clawde_gateway::RoutingEventLog::new(None)),
    }
}

#[tokio::test]
async fn chat_completion_appends_routing_event_without_prompt_or_key() {
    let dir = tempfile::tempdir().expect("temp dir");
    let log_path = dir.path().join("routing.jsonl");
    let provider = Arc::new(ScriptedProvider {
        id: ProviderId::new("groq"),
        calls: AtomicUsize::new(0),
        result: ScriptedResult::Success,
    });
    let free = FreeProvider::with_routing(
        vec![free_entry("groq", provider)],
        RoutingConfig {
            strategy: RoutingStrategy::Sequential,
            fallback_retries: 0,
            ..RoutingConfig::default()
        },
        false,
    );
    let mut registry = ProviderRegistry::new();
    registry.register(Arc::new(free));
    let metrics = Arc::new(clawde_gateway::GatewayMetrics::new());
    let state = GatewayState {
        limiter: Arc::new(RateLimiter::new(100, 100_000)),
        registry: Arc::new(registry),
        draining: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        active_streams: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        in_flight: Arc::new(tokio::sync::Semaphore::new(8)),
        force_cancel: tokio_util::sync::CancellationToken::new(),
        sessions: Arc::new(clawde_gateway::session::SessionStore::new(16, 3600)),
        config: EffectiveGatewayConfig {
            allowed_keys: vec!["gateway-test-key".to_string()],
            routing_events_path: Some(log_path.clone()),
            ..Default::default()
        },
        metrics: metrics.clone(),
        routing_events: Arc::new(clawde_gateway::RoutingEventLog::new(Some(log_path.clone()))),
    };

    let prompt = "ROUTING_EVENT_PROMPT_SECRET_9f3a";
    let session_id = "session-secret-a1";
    let response = build_router(state)
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("authorization", "Bearer gateway-test-key")
                .header("content-type", "application/json")
                .header("x-clawde-session-id", session_id)
                .header("x-clawde-workload", "coding")
                .body(Body::from(format!(
                    r#"{{"model":"free/auto","messages":[{{"role":"user","content":"{prompt}"}}],"max_tokens":32}}"#
                )))
                .expect("request builds"),
        )
        .await
        .expect("router responds");
    assert_eq!(response.status(), StatusCode::OK);

    let text = std::fs::read_to_string(&log_path).expect("routing log reads");
    let lines: Vec<serde_json::Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).expect("valid JSON event"))
        .collect();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["endpoint"], "chat.completions");
    assert_eq!(lines[0]["requested_model"], "free/auto");
    assert_eq!(lines[0]["provider"], "free");
    assert_eq!(lines[0]["wire_model"], "free/auto");
    assert_eq!(lines[0]["stream"], false);
    assert_eq!(lines[0]["agent_mode"], false);
    assert_eq!(lines[0]["session_hint"], true);
    assert_eq!(lines[0]["strict"], false);
    assert_eq!(lines[0]["workload"], "coding");
    assert!(
        !text.contains(prompt),
        "prompt must not reach the log: {text}"
    );
    assert!(
        !text.contains(session_id),
        "session id must not reach the log: {text}"
    );
    assert!(
        !text.contains("gateway-test-key"),
        "key must not reach the log: {text}"
    );

    let rendered = metrics.render_prometheus(&ProviderRegistry::new(), 0, false);
    assert!(rendered.contains("clawde_gateway_routing_events_total 1"));
}

#[tokio::test]
async fn chat_completion_falls_through_free_upstream_and_returns_openai_response() {
    let first = Arc::new(ScriptedProvider {
        id: ProviderId::new("groq"),
        calls: AtomicUsize::new(0),
        result: ScriptedResult::Failure,
    });
    let second = Arc::new(ScriptedProvider {
        id: ProviderId::new("openrouter"),
        calls: AtomicUsize::new(0),
        result: ScriptedResult::Success,
    });

    let free = FreeProvider::with_routing(
        vec![
            free_entry("groq", first.clone()),
            free_entry("openrouter", second.clone()),
        ],
        RoutingConfig {
            strategy: RoutingStrategy::Sequential,
            // This test asserts exact per-upstream call counts for
            // fall-through; the default same-upstream retry (1) would call
            // the failing first upstream twice before advancing.
            fallback_retries: 0,
            ..RoutingConfig::default()
        },
        false,
    );
    let mut registry = ProviderRegistry::new();
    registry.register(Arc::new(free));

    let response = build_router(gateway_state(registry))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("authorization", "Bearer gateway-test-key")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"model":"free/auto","messages":[{"role":"user","content":"hello"}],"max_tokens":32}"#,
                ))
                .expect("request builds"),
        )
        .await
        .expect("router responds");

    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("response body reads");
    let json: serde_json::Value = serde_json::from_slice(&body).expect("response is JSON");

    assert_eq!(json["object"], "chat.completion");
    assert_eq!(json["choices"][0]["message"]["content"], "fallback worked");
    assert_eq!(json["choices"][0]["finish_reason"], "stop");
    assert_eq!(first.calls.load(Ordering::SeqCst), 1);
    assert_eq!(second.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn chat_completion_rejects_invalid_gateway_key_before_dispatch() {
    let provider = Arc::new(ScriptedProvider {
        id: ProviderId::new("groq"),
        calls: AtomicUsize::new(0),
        result: ScriptedResult::Success,
    });
    let mut registry = ProviderRegistry::new();
    registry.register(Arc::new(FreeProvider::with_routing(
        vec![free_entry("groq", provider.clone())],
        RoutingConfig::default(),
        false,
    )));

    let response = build_router(gateway_state(registry))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("authorization", "Bearer wrong-key")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"model":"free/auto","messages":[{"role":"user","content":"hello"}]}"#,
                ))
                .expect("request builds"),
        )
        .await
        .expect("router responds");

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn chat_completion_returns_structured_429_when_chain_is_rate_limited() {
    let first = Arc::new(ScriptedProvider {
        id: ProviderId::new("groq"),
        calls: AtomicUsize::new(0),
        result: ScriptedResult::RateLimited(Some(4)),
    });
    let second = Arc::new(ScriptedProvider {
        id: ProviderId::new("openrouter"),
        calls: AtomicUsize::new(0),
        result: ScriptedResult::RateLimited(Some(9)),
    });
    let free = FreeProvider::with_routing(
        vec![free_entry("groq", first), free_entry("openrouter", second)],
        RoutingConfig {
            strategy: RoutingStrategy::Sequential,
            fallback_retries: 0,
            ..RoutingConfig::default()
        },
        false,
    );
    let mut registry = ProviderRegistry::new();
    registry.register(Arc::new(free));

    let response = build_router(gateway_state(registry))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("authorization", "Bearer gateway-test-key")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"model":"free/auto","messages":[{"role":"user","content":"hello"}],"max_tokens":32}"#,
                ))
                .expect("request builds"),
        )
        .await
        .expect("router responds");

    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        response
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok()),
        Some("4")
    );
    let body = to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("response body reads");
    let json: serde_json::Value = serde_json::from_slice(&body).expect("response is JSON");
    assert_eq!(json["error"]["type"], "rate_limit_error");
    assert_eq!(json["error"]["code"], "rate_limit_exceeded");
    assert_eq!(
        json["error"]["tried"],
        serde_json::json!(["groq", "openrouter"])
    );
    let suggested = json["error"]["suggested_model"]
        .as_str()
        .expect("suggested model is present");
    assert!(suggested.starts_with("free/groq/"), "got: {suggested}");
    let message = json["error"]["message"]
        .as_str()
        .expect("error message is present");
    assert!(
        message.contains("free-mode upstreams exhausted"),
        "got: {message}"
    );
    assert!(
        message.contains("tried: groq, openrouter"),
        "got: {message}"
    );
    assert!(message.contains("retry after 4s"), "got: {message}");
    assert!(
        message.contains("suggested model: free/groq/"),
        "got: {message}"
    );
}

#[tokio::test]
async fn chat_completion_preserves_last_4xx_rejection_over_rate_limit() {
    let first = Arc::new(ScriptedProvider {
        id: ProviderId::new("groq"),
        calls: AtomicUsize::new(0),
        result: ScriptedResult::InvalidRequest("unsupported parameter 'thinking'"),
    });
    let second = Arc::new(ScriptedProvider {
        id: ProviderId::new("openrouter"),
        calls: AtomicUsize::new(0),
        result: ScriptedResult::RateLimited(Some(5)),
    });
    let free = FreeProvider::with_routing(
        vec![free_entry("groq", first), free_entry("openrouter", second)],
        RoutingConfig {
            strategy: RoutingStrategy::Sequential,
            fallback_retries: 0,
            ..RoutingConfig::default()
        },
        false,
    );
    let mut registry = ProviderRegistry::new();
    registry.register(Arc::new(free));

    let response = build_router(gateway_state(registry))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("authorization", "Bearer gateway-test-key")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"model":"free/auto","messages":[{"role":"user","content":"hello"}],"max_tokens":32}"#,
                ))
                .expect("request builds"),
        )
        .await
        .expect("router responds");

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(
        response.headers().get("retry-after").is_none(),
        "a real 4xx rejection must not carry a rate-limit Retry-After"
    );
    let body = to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("response body reads");
    let json: serde_json::Value = serde_json::from_slice(&body).expect("response is JSON");
    assert_eq!(json["error"]["type"], "invalid_request_error");
    assert_eq!(
        json["error"]["tried"],
        serde_json::json!(["groq", "openrouter"])
    );
    assert!(json["error"]["suggested_model"].is_string());
    let message = json["error"]["message"]
        .as_str()
        .expect("error message is present");
    assert!(
        message.contains("unsupported parameter 'thinking'"),
        "got: {message}"
    );
    assert!(
        message.contains("tried: groq, openrouter"),
        "got: {message}"
    );
}
