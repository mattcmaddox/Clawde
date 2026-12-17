//! Integration tests for scoped gateway virtual keys.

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
use clawde_api::{LlmProvider, ProviderError, ProviderRegistry};
use clawde_core::config::GatewayConfig;
use clawde_core::provider_id::ProviderId;
use clawde_core::types::{ContentBlock, UsageInfo};
use clawde_gateway::auth::RateLimiter;
use clawde_gateway::config::EffectiveGatewayConfig;
use clawde_gateway::router::{build_router, GatewayState};
use clawde_gateway::session::SessionStore;
use futures::Stream;
use serde_json::{json, Value};
use tower::ServiceExt;

struct TestProvider {
    id: ProviderId,
    calls: AtomicUsize,
}

impl TestProvider {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            id: ProviderId::new("test"),
            calls: AtomicUsize::new(0),
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl LlmProvider for TestProvider {
    fn id(&self) -> &ProviderId {
        &self.id
    }

    fn name(&self) -> &str {
        "virtual-key-test-provider"
    }

    async fn create_message(
        &self,
        request: ProviderRequest,
    ) -> Result<ProviderResponse, ProviderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(ProviderResponse {
            id: "test-response".to_string(),
            content: vec![ContentBlock::Text {
                text: "ok".to_string(),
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
        _request: ProviderRequest,
    ) -> Result<Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send>>, ProviderError>
    {
        Err(ProviderError::InvalidRequest {
            provider: self.id.clone(),
            message: "stream not used in these tests".to_string(),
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

fn gateway_config(value: Value) -> EffectiveGatewayConfig {
    let cfg: GatewayConfig = serde_json::from_value(value).expect("gateway config parses");
    EffectiveGatewayConfig::from_settings(&cfg, None).expect("gateway config is valid")
}

fn state_with(config: EffectiveGatewayConfig, provider: Arc<TestProvider>) -> GatewayState {
    let mut registry = ProviderRegistry::new();
    registry.register(provider);
    GatewayState {
        limiter: Arc::new(RateLimiter::new(config.rpm, config.tpm)),
        registry: Arc::new(registry),
        draining: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        active_streams: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        in_flight: Arc::new(tokio::sync::Semaphore::new(8)),
        force_cancel: tokio_util::sync::CancellationToken::new(),
        sessions: Arc::new(SessionStore::new(16, 3600)),
        config,
        metrics: Arc::new(clawde_gateway::GatewayMetrics::new()),
        routing_events: Arc::new(clawde_gateway::RoutingEventLog::new(None)),
    }
}

fn post(path: &str, key: &str, body: Value) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(path)
        .header("authorization", format!("Bearer {key}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .expect("request builds")
}

fn get(path: &str, key: &str) -> Request<Body> {
    Request::builder()
        .uri(path)
        .header("authorization", format!("Bearer {key}"))
        .body(Body::empty())
        .expect("request builds")
}

fn chat_body(model: &str) -> Value {
    json!({
        "model": model,
        "messages": [{"role": "user", "content": "hello"}],
        "max_tokens": 32
    })
}

async fn send(router: axum::Router, request: Request<Body>) -> (StatusCode, Value) {
    let response = router.oneshot(request).await.expect("router responds");
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("response body reads");
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, body)
}

#[tokio::test]
async fn scoped_key_enforces_model_allowlist() {
    let provider = TestProvider::new();
    let router = build_router(state_with(
        gateway_config(json!({
            "allowed_keys": ["full-key"],
            "virtualKeys": [{
                "key": "scoped-key",
                "name": "team",
                "allowedModels": ["test/ok"]
            }]
        })),
        provider.clone(),
    ));

    let (status, body) = send(
        router.clone(),
        post("/v1/chat/completions", "scoped-key", chat_body("test/ok")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(provider.calls(), 1);

    let (status, body) = send(
        router.clone(),
        post(
            "/v1/chat/completions",
            "scoped-key",
            chat_body("test/denied"),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["type"], "permission_error");
    assert_eq!(
        provider.calls(),
        1,
        "denied model must not reach a provider"
    );

    let (status, body) = send(
        router.clone(),
        post(
            "/v1/responses",
            "scoped-key",
            json!({"model": "test/denied", "input": "hello"}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["type"], "permission_error");
    assert_eq!(provider.calls(), 1);

    // Unrestricted keys are not limited by a virtual-key allowlist.
    let (status, body) = send(
        router,
        post("/v1/chat/completions", "full-key", chat_body("test/denied")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(provider.calls(), 2);
}

#[tokio::test]
async fn wildcard_allowlist_matches_prefixes() {
    let provider = TestProvider::new();
    let router = build_router(state_with(
        gateway_config(json!({
            "virtualKeys": [{"key": "scoped-key", "allowedModels": ["test/*"]}]
        })),
        provider.clone(),
    ));

    for model in ["test/ok", "test/other"] {
        let (status, body) = send(
            router.clone(),
            post("/v1/chat/completions", "scoped-key", chat_body(model)),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    let (status, body) = send(
        router,
        post(
            "/v1/chat/completions",
            "scoped-key",
            chat_body("other/model"),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["type"], "permission_error");
    assert_eq!(provider.calls(), 2);
}

#[tokio::test]
async fn models_list_is_filtered_by_allowlist() {
    let provider = TestProvider::new();
    let router = build_router(state_with(
        gateway_config(json!({
            "virtualKeys": [{"key": "scoped-key", "allowedModels": ["free/auto"]}]
        })),
        provider,
    ));

    let (status, body) = send(router.clone(), get("/v1/models", "scoped-key")).await;
    assert_eq!(status, StatusCode::OK);
    let ids: Vec<&str> = body["data"]
        .as_array()
        .expect("data array")
        .iter()
        .filter_map(|row| row["id"].as_str())
        .collect();
    assert_eq!(ids, vec!["free/auto"]);

    let (status, _) = send(router.clone(), get("/v1/models/free/groq", "scoped-key")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = send(router, get("/v1/models/free%2Fauto", "scoped-key")).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn scoped_key_caps_override_gateway_defaults() {
    let provider = TestProvider::new();
    let router = build_router(state_with(
        gateway_config(json!({
            "allowed_keys": ["full-key"],
            "rpm": 100,
            "tpm": 100000,
            "virtualKeys": [{"key": "scoped-key", "rpm": 1}]
        })),
        provider,
    ));

    let (status, body) = send(
        router.clone(),
        post("/v1/chat/completions", "scoped-key", chat_body("test/ok")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = send(
        router.clone(),
        post("/v1/chat/completions", "scoped-key", chat_body("test/ok")),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body["error"]["type"], "rate_limit_error");
    assert!(body["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .contains("requests/min"));

    // The full key still uses the gateway default (100 RPM).
    let (status, body) = send(
        router,
        post("/v1/chat/completions", "full-key", chat_body("test/ok")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn scoped_key_token_cap_rejects_before_dispatch() {
    let provider = TestProvider::new();
    let router = build_router(state_with(
        gateway_config(json!({
            "allowed_keys": ["full-key"],
            "rpm": 100,
            "tpm": 100000,
            "virtualKeys": [{"key": "scoped-key", "tpm": 10}]
        })),
        provider.clone(),
    ));

    let (status, body) = send(
        router.clone(),
        post("/v1/chat/completions", "scoped-key", chat_body("test/ok")),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body["error"]["type"], "rate_limit_error");
    assert!(body["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .contains("tokens/min"));
    assert_eq!(provider.calls(), 0);

    let (status, body) = send(
        router,
        post("/v1/chat/completions", "full-key", chat_body("test/ok")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn expired_virtual_key_is_rejected() {
    let provider = TestProvider::new();
    let router = build_router(state_with(
        gateway_config(json!({
            "virtualKeys": [
                {"key": "expired-key", "expiresAt": "2000-01-01T00:00:00Z"},
                {"key": "future-key", "expiresAt": "2999-01-01T00:00:00Z"}
            ]
        })),
        provider.clone(),
    ));

    let (status, body) = send(
        router.clone(),
        post("/v1/chat/completions", "expired-key", chat_body("test/ok")),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"]["type"], "authentication_error");
    assert!(body["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .contains("expired"));

    let (status, body) = send(
        router,
        post("/v1/chat/completions", "future-key", chat_body("test/ok")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(provider.calls(), 1);
}

#[tokio::test]
async fn scoped_key_cannot_read_admin_endpoints() {
    let provider = TestProvider::new();
    let router = build_router(state_with(
        gateway_config(json!({
            "allowed_keys": ["full-key"],
            "virtualKeys": [{"key": "scoped-key", "allowedModels": ["test/ok"]}]
        })),
        provider,
    ));

    let (status, body) = send(router.clone(), get("/status", "scoped-key")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["type"], "permission_error");
    let (status, _) = send(router.clone(), get("/metrics", "scoped-key")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = send(router.clone(), get("/status", "full-key")).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = send(router, get("/metrics", "full-key")).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn virtual_key_without_allowlist_can_call_any_model() {
    let provider = TestProvider::new();
    let router = build_router(state_with(
        gateway_config(json!({"virtualKeys": [{"key": "scoped-key"}]})),
        provider.clone(),
    ));

    for model in ["test/ok", "test/other"] {
        let (status, body) = send(
            router.clone(),
            post("/v1/chat/completions", "scoped-key", chat_body(model)),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    assert_eq!(provider.calls(), 2);
}
