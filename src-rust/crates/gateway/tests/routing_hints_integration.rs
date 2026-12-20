//! Integration tests for the gateway routing hint headers (`X-Clawde-*`).
//!
//! These cover the HTTP seam: headers are parsed and validated, applied to the
//! `ProviderRequest`, and the FreeProvider then acts on them (sticky session
//! affinity, workload task override, strict no-fallback).

use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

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
use clawde_gateway::session::SessionStore;
use futures::Stream;
use serde_json::{json, Value};
use tower::ServiceExt;

/// Scripted free-upstream provider. A failing provider answers with
/// `InvalidRequest`, which FreeProvider falls through on without applying a
/// cooldown or liveness verdict — so test ordering stays deterministic.
struct HintsProvider {
    id: ProviderId,
    succeed: bool,
    calls: AtomicUsize,
    seen_models: Mutex<Vec<String>>,
}

impl HintsProvider {
    fn new(id: &'static str, succeed: bool) -> Arc<Self> {
        Arc::new(Self {
            id: ProviderId::new(id),
            succeed,
            calls: AtomicUsize::new(0),
            seen_models: Mutex::new(Vec::new()),
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn seen_models(&self) -> Vec<String> {
        self.seen_models.lock().expect("model log lock").clone()
    }

    fn record(&self, request: &ProviderRequest) -> Result<(), ProviderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.seen_models
            .lock()
            .expect("model log lock")
            .push(request.model.clone());
        if self.succeed {
            Ok(())
        } else {
            Err(ProviderError::InvalidRequest {
                provider: self.id.clone(),
                message: "scripted upstream rejection".to_string(),
            })
        }
    }
}

#[async_trait]
impl LlmProvider for HintsProvider {
    fn id(&self) -> &ProviderId {
        &self.id
    }

    fn name(&self) -> &str {
        "hints-test-provider"
    }

    async fn create_message(
        &self,
        request: ProviderRequest,
    ) -> Result<ProviderResponse, ProviderError> {
        self.record(&request)?;
        Ok(ProviderResponse {
            id: format!("{}-response", self.id),
            content: vec![ContentBlock::Text {
                text: format!("from {}", self.id),
            }],
            stop_reason: StopReason::EndTurn,
            usage: UsageInfo {
                input_tokens: 3,
                output_tokens: 2,
                ..UsageInfo::default()
            },
            model: request.model,
            rate_limit: None,
        })
    }

    async fn create_message_stream(
        &self,
        request: ProviderRequest,
    ) -> Result<Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send>>, ProviderError>
    {
        self.record(&request)?;
        let events = vec![
            Ok(StreamEvent::MessageStart {
                id: format!("{}-stream", self.id),
                model: request.model.clone(),
                usage: UsageInfo {
                    input_tokens: 3,
                    output_tokens: 0,
                    ..UsageInfo::default()
                },
            }),
            Ok(StreamEvent::ContentBlockStart {
                index: 0,
                content_block: ContentBlock::Text {
                    text: String::new(),
                },
            }),
            Ok(StreamEvent::TextDelta {
                index: 0,
                text: format!("from {}", self.id),
            }),
            Ok(StreamEvent::ContentBlockStop { index: 0 }),
            Ok(StreamEvent::MessageDelta {
                stop_reason: Some(StopReason::EndTurn),
                usage: Some(UsageInfo {
                    input_tokens: 3,
                    output_tokens: 2,
                    ..UsageInfo::default()
                }),
            }),
            Ok(StreamEvent::MessageStop),
        ];
        Ok(Box::pin(futures::stream::iter(events)))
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

fn free_entry(id: &'static str, provider: Arc<HintsProvider>) -> FreeEntry {
    FreeEntry {
        upstream: *catalog_entry(id).expect("test upstream exists in the free catalog"),
        provider,
        effective_model: Some(format!("{id}/test-model")),
    }
}

fn state_with_chain(
    chain: Vec<FreeEntry>,
    strategy: RoutingStrategy,
    fallback_retries: u32,
) -> GatewayState {
    let free = FreeProvider::with_routing(
        chain,
        RoutingConfig {
            strategy,
            fallback_retries,
            ..RoutingConfig::default()
        },
        false,
    );
    let mut registry = ProviderRegistry::new();
    registry.register(Arc::new(free));
    GatewayState {
        limiter: Arc::new(RateLimiter::new(100, 100_000)),
        registry: Arc::new(registry),
        draining: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        active_streams: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        in_flight: Arc::new(tokio::sync::Semaphore::new(8)),
        force_cancel: tokio_util::sync::CancellationToken::new(),
        sessions: Arc::new(SessionStore::new(16, 3600)),
        config: EffectiveGatewayConfig {
            allowed_keys: vec!["gateway-test-key".to_string()],
            ..Default::default()
        },
        metrics: Arc::new(clawde_gateway::GatewayMetrics::new()),
        routing_events: Arc::new(clawde_gateway::RoutingEventLog::new(None)),
    }
}

fn request_json(path: &str, body: &Value, headers: &[(&str, &str)]) -> Request<Body> {
    let mut builder = Request::builder()
        .method("POST")
        .uri(path)
        .header("authorization", "Bearer gateway-test-key")
        .header("content-type", "application/json");
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    builder
        .body(Body::from(body.to_string()))
        .expect("request builds")
}

fn chat_body(model: &str, prompt: &str) -> Value {
    json!({
        "model": model,
        "messages": [{"role": "user", "content": prompt}],
        "max_tokens": 32
    })
}

async fn send_json(router: axum::Router, request: Request<Body>) -> (StatusCode, Value) {
    let response = router.oneshot(request).await.expect("router responds");
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("response body reads");
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, body)
}

#[tokio::test]
async fn session_id_header_keeps_free_auto_sticky_across_prompts() {
    let nvidia = HintsProvider::new("nvidia", false);
    let groq = HintsProvider::new("groq", true);
    let router = build_router(state_with_chain(
        vec![
            free_entry("nvidia", nvidia.clone()),
            free_entry("groq", groq.clone()),
        ],
        RoutingStrategy::Sequential,
        0,
    ));

    // First call: nvidia fails, groq answers and becomes the session's model.
    let (status, _) = send_json(
        router.clone(),
        request_json(
            "/v1/chat/completions",
            &chat_body("free/auto", "first prompt"),
            &[("x-clawde-session-id", "sess-a")],
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let nvidia_after_first = nvidia.calls();
    assert!(nvidia_after_first >= 1, "catalog order tries nvidia first");
    assert_eq!(groq.calls(), 1);

    // Same session id, different prompt: groq leads; nvidia is not called.
    let (status, _) = send_json(
        router.clone(),
        request_json(
            "/v1/chat/completions",
            &chat_body("free/auto", "a different follow-up"),
            &[("x-clawde-session-id", "sess-a")],
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        nvidia.calls(),
        nvidia_after_first,
        "sticky session must skip the previously failed upstream"
    );
    assert_eq!(groq.calls(), 2);

    // New session id: normal catalog order (nvidia first) applies again.
    let (status, _) = send_json(
        router.clone(),
        request_json(
            "/v1/chat/completions",
            &chat_body("free/auto", "fresh conversation"),
            &[("x-clawde-session-id", "sess-b")],
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        nvidia.calls() > nvidia_after_first,
        "a new session starts from catalog order again"
    );
    assert_eq!(groq.calls(), 3);
}

#[tokio::test]
async fn workload_header_steers_chat_completion() {
    // Code generation prefers openrouter before nvidia; planning prefers nvidia
    // before openrouter. Use a fresh router per request so prior success
    // history cannot outrank the requested task order.
    let openrouter = HintsProvider::new("openrouter", true);
    let nvidia_default = HintsProvider::new("nvidia", true);
    let default_router = build_router(state_with_chain(
        vec![
            free_entry("openrouter", openrouter.clone()),
            free_entry("nvidia", nvidia_default.clone()),
        ],
        RoutingStrategy::Auto,
        0,
    ));
    let (status, _) = send_json(
        default_router,
        request_json(
            "/v1/chat/completions",
            &chat_body("free/auto", "summarize the data"),
            &[],
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        openrouter.calls(),
        1,
        "default task routing leads openrouter"
    );
    assert_eq!(nvidia_default.calls(), 0);

    let openrouter_planning = HintsProvider::new("openrouter", true);
    let nvidia_planning = HintsProvider::new("nvidia", true);
    let planning_router = build_router(state_with_chain(
        vec![
            free_entry("openrouter", openrouter_planning.clone()),
            free_entry("nvidia", nvidia_planning.clone()),
        ],
        RoutingStrategy::Auto,
        0,
    ));
    let (status, _) = send_json(
        planning_router,
        request_json(
            "/v1/chat/completions",
            &chat_body("free/auto", "tell me a story"),
            &[("x-clawde-workload", "planning")],
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        openrouter_planning.calls(),
        0,
        "planning hint steers the chain to nvidia"
    );
    assert_eq!(nvidia_planning.calls(), 1);
}

#[tokio::test]
async fn strict_header_stops_free_fallback() {
    let groq = HintsProvider::new("groq", false);
    let openrouter = HintsProvider::new("openrouter", true);
    let router = build_router(state_with_chain(
        vec![
            free_entry("groq", groq.clone()),
            free_entry("openrouter", openrouter.clone()),
        ],
        RoutingStrategy::Sequential,
        0,
    ));

    // Without strict the pinned groq model falls through to openrouter.
    let (status, _) = send_json(
        router.clone(),
        request_json(
            "/v1/chat/completions",
            &chat_body("free/groq/openai/gpt-oss-120b", "hello"),
            &[],
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(groq.calls(), 1);
    assert_eq!(openrouter.calls(), 1);

    // With strict only groq receives the request; the error is returned.
    let (status, _) = send_json(
        router.clone(),
        request_json(
            "/v1/chat/completions",
            &chat_body("free/groq/openai/gpt-oss-120b", "hello"),
            &[("x-clawde-strict", "true")],
        ),
    )
    .await;
    assert_ne!(status, StatusCode::OK);
    assert_eq!(groq.calls(), 2);
    assert_eq!(openrouter.calls(), 1, "strict request must not fall back");
    assert_eq!(
        groq.seen_models().last().map(String::as_str),
        Some("openai/gpt-oss-120b")
    );
}

#[tokio::test]
async fn responses_endpoint_uses_workload_and_strict_headers() {
    // Workload hint: planning steers the agent loop's free request to groq.
    let openrouter = HintsProvider::new("openrouter", true);
    let groq = HintsProvider::new("groq", true);
    let router = build_router(state_with_chain(
        vec![
            free_entry("openrouter", openrouter.clone()),
            free_entry("groq", groq.clone()),
        ],
        RoutingStrategy::Auto,
        0,
    ));
    let (status, _) = send_json(
        router,
        request_json(
            "/v1/responses",
            &json!({"model": "free/auto", "input": "summarize the data"}),
            &[("x-clawde-workload", "planning")],
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(groq.calls(), 1);
    assert_eq!(openrouter.calls(), 0);

    // Strict hint: a failing pinned model is not allowed to fall back.
    let failing_groq = HintsProvider::new("groq", false);
    let fallback_openrouter = HintsProvider::new("openrouter", true);
    let strict_router = build_router(state_with_chain(
        vec![
            free_entry("groq", failing_groq.clone()),
            free_entry("openrouter", fallback_openrouter.clone()),
        ],
        RoutingStrategy::Sequential,
        0,
    ));
    let (_status, _) = send_json(
        strict_router,
        request_json(
            "/v1/responses",
            &json!({"model": "free/groq/openai/gpt-oss-120b", "input": "hello"}),
            &[("x-clawde-strict", "1")],
        ),
    )
    .await;
    assert_eq!(failing_groq.calls(), 1);
    assert_eq!(
        failing_groq.seen_models(),
        vec!["openai/gpt-oss-120b".to_string()]
    );
    assert_eq!(
        fallback_openrouter.calls(),
        0,
        "strict responses request must not fall back"
    );
}

#[tokio::test]
async fn privacy_header_skips_training_and_configurable_upstreams() {
    let nvidia = HintsProvider::new("nvidia", true);
    let openrouter = HintsProvider::new("openrouter", true);
    let groq = HintsProvider::new("groq", true);
    let router = build_router(state_with_chain(
        vec![
            free_entry("nvidia", nvidia.clone()),
            free_entry("openrouter", openrouter.clone()),
            free_entry("groq", groq.clone()),
        ],
        RoutingStrategy::Sequential,
        0,
    ));

    let (status, body) = send_json(
        router,
        request_json(
            "/v1/chat/completions",
            &chat_body("free/auto", "hello"),
            &[("x-clawde-privacy", "no-training")],
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(nvidia.calls(), 0, "training free tier must be skipped");
    assert_eq!(
        openrouter.calls(),
        0,
        "configurable training must be skipped"
    );
    assert_eq!(groq.calls(), 1, "no-training upstream answers");

    let nvidia_resp = HintsProvider::new("nvidia", true);
    let groq_resp = HintsProvider::new("groq", true);
    let resp_router = build_router(state_with_chain(
        vec![
            free_entry("nvidia", nvidia_resp.clone()),
            free_entry("groq", groq_resp.clone()),
        ],
        RoutingStrategy::Sequential,
        0,
    ));
    let (status, body) = send_json(
        resp_router,
        request_json(
            "/v1/responses",
            &json!({"model": "free/auto", "input": "hello"}),
            &[("x-clawde-privacy", "no-training")],
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(nvidia_resp.calls(), 0);
    assert_eq!(groq_resp.calls(), 1);
}

#[tokio::test]
async fn invalid_routing_headers_are_rejected_before_dispatch() {
    let groq = HintsProvider::new("groq", true);
    let router = build_router(state_with_chain(
        vec![free_entry("groq", groq.clone())],
        RoutingStrategy::Sequential,
        0,
    ));

    let long_session = "x".repeat(129);
    for (header, value) in [
        ("x-clawde-workload", "bogus"),
        ("x-clawde-strict", "maybe"),
        ("x-clawde-privacy", "bogus"),
        ("x-clawde-session-id", long_session.as_str()),
    ] {
        let (status, body) = send_json(
            router.clone(),
            request_json(
                "/v1/chat/completions",
                &chat_body("free/auto", "hi"),
                &[(header, value)],
            ),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "header {header} should be rejected"
        );
        assert_eq!(body["error"]["type"], "invalid_request_error");
    }

    // Strict on an unpinned free model is rejected instead of silently ignored.
    let (status, body) = send_json(
        router.clone(),
        request_json(
            "/v1/chat/completions",
            &chat_body("free/auto", "hi"),
            &[("x-clawde-strict", "1")],
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .contains("pinned"));

    // The same validation applies on /v1/responses.
    let (status, _) = send_json(
        router,
        request_json(
            "/v1/responses",
            &json!({"model": "free/auto", "input": "hi"}),
            &[("x-clawde-workload", "bogus")],
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(groq.calls(), 0, "rejected requests never reach a provider");
}
