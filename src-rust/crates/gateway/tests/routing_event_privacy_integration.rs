//! Privacy guard for the optional JSONL routing event log.
//!
//! Drives both `/v1/chat/completions` and `/v1/responses` with prompts, tool
//! definitions, tool-call arguments, tool results, session-id headers, and
//! auth headers. The log must contain route metadata only.

use std::collections::BTreeSet;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use clawde_api::provider_types::{
    ProviderCapabilities, ProviderRequest, ProviderResponse, ProviderStatus, StopReason,
    StreamEvent, SystemPromptStyle,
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

struct PrivacyProvider {
    id: ProviderId,
    calls: AtomicUsize,
}

#[async_trait]
impl LlmProvider for PrivacyProvider {
    fn id(&self) -> &ProviderId {
        &self.id
    }

    fn name(&self) -> &str {
        "privacy-test-provider"
    }

    async fn create_message(
        &self,
        request: ProviderRequest,
    ) -> Result<ProviderResponse, ProviderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(ProviderResponse {
            id: "privacy-test-response".to_string(),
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
        request: ProviderRequest,
    ) -> Result<Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send>>, ProviderError>
    {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let events = vec![
            Ok(StreamEvent::MessageStart {
                id: "privacy-test-stream".to_string(),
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
                text: "ok".to_string(),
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
            tool_calling: true,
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

fn state_with_log(registry: ProviderRegistry, log_path: &std::path::Path) -> GatewayState {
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
            routing_events_path: Some(log_path.to_path_buf()),
            ..Default::default()
        },
        metrics: Arc::new(clawde_gateway::GatewayMetrics::new()),
        routing_events: Arc::new(clawde_gateway::RoutingEventLog::new(Some(
            log_path.to_path_buf(),
        ))),
    }
}

async fn send(
    router: axum::Router,
    path: &str,
    body: Value,
    headers: &[(&str, &str)],
) -> StatusCode {
    let mut builder = Request::builder()
        .method("POST")
        .uri(path)
        .header("authorization", "Bearer gateway-test-key")
        .header("content-type", "application/json");
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let response = router
        .oneshot(
            builder
                .body(Body::from(body.to_string()))
                .expect("request builds"),
        )
        .await
        .expect("router responds");
    response.status()
}

#[tokio::test]
async fn routing_events_exclude_prompts_tool_arguments_sessions_and_auth_headers() {
    let dir = tempfile::tempdir().expect("temp dir");
    let log_path = dir.path().join("routing.jsonl");
    let provider = Arc::new(PrivacyProvider {
        id: ProviderId::new("privacy-test"),
        calls: AtomicUsize::new(0),
    });
    let mut registry = ProviderRegistry::new();
    registry.register(provider.clone());
    let router = build_router(state_with_log(registry, &log_path));

    let chat_prompt = "PROMPT_SENTINEL_chat_c0f1";
    let chat_arg = "TOOL_ARG_SENTINEL_chat_8a2b";
    let chat_result = "TOOL_RESULT_SENTINEL_chat_d3e4";
    let chat_tool_desc = "TOOL_DEF_SENTINEL_chat_5f6a";
    let chat_session = "SESSION_SENTINEL_chat_7b8c";
    let chat_auth = "AUTH_HEADER_SENTINEL_chat_9d0e";
    let chat_call_id = "CALL_ID_SENTINEL_chat_1a2b";
    let chat_body = json!({
        "model": "privacy-test/model",
        "messages": [
            {"role": "user", "content": chat_prompt},
            {
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": chat_call_id,
                    "type": "function",
                    "function": {
                        "name": "Read",
                        "arguments": json!({"path": chat_arg}).to_string(),
                    }
                }]
            },
            {"role": "tool", "tool_call_id": chat_call_id, "content": chat_result}
        ],
        "tools": [{
            "type": "function",
            "function": {
                "name": "Read",
                "description": chat_tool_desc,
                "parameters": {
                    "type": "object",
                    "properties": {"path": {"type": "string"}}
                }
            }
        }],
        "max_tokens": 32
    });

    let status = send(
        router.clone(),
        "/v1/chat/completions",
        chat_body,
        &[
            ("x-clawde-session-id", chat_session),
            ("x-clawde-workload", "coding"),
            ("x-api-key", chat_auth),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let resp_prompt = "PROMPT_SENTINEL_resp_2c3d";
    let resp_instructions = "INSTRUCTIONS_SENTINEL_resp_4e5f";
    let resp_arg = "TOOL_ARG_SENTINEL_resp_6a7b";
    let resp_output = "TOOL_OUTPUT_SENTINEL_resp_8c9d";
    let resp_tool_desc = "TOOL_DEF_SENTINEL_resp_0e1f";
    let resp_session = "SESSION_SENTINEL_resp_2a3b";
    let resp_auth = "AUTH_HEADER_SENTINEL_resp_4c5d";
    let resp_call_id = "CALL_ID_SENTINEL_resp_6e7f";
    let resp_body = json!({
        "model": "privacy-test/model",
        "instructions": resp_instructions,
        "input": [
            {
                "type": "message",
                "role": "user",
                "content": [{"type": "input_text", "text": resp_prompt}]
            },
            {
                "type": "function_call",
                "call_id": resp_call_id,
                "name": "Read",
                "arguments": json!({"path": resp_arg}).to_string()
            },
            {
                "type": "function_call_output",
                "call_id": resp_call_id,
                "output": resp_output
            }
        ],
        "tools": [{
            "type": "function",
            "name": "Read",
            "description": resp_tool_desc,
            "parameters": {
                "type": "object",
                "properties": {"path": {"type": "string"}}
            }
        }],
        "max_output_tokens": 32
    });

    let status = send(
        router,
        "/v1/responses",
        resp_body,
        &[
            ("x-clawde-session-id", resp_session),
            ("x-clawde-workload", "debug"),
            ("x-api-key", resp_auth),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);

    let text = std::fs::read_to_string(&log_path).expect("routing log reads");
    let events: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).expect("valid JSON event"))
        .collect();
    assert_eq!(events.len(), 2, "events: {text}");
    assert_eq!(events[0]["endpoint"], "chat.completions");
    assert_eq!(events[1]["endpoint"], "responses");
    assert_eq!(events[0]["workload"], "coding");
    assert_eq!(events[1]["workload"], "debug");

    let allowed_keys: BTreeSet<&str> = [
        "agent_mode",
        "endpoint",
        "provider",
        "requested_model",
        "session_hint",
        "strict",
        "stream",
        "ts_unix_ms",
        "wire_model",
        "workload",
    ]
    .into_iter()
    .collect();
    for event in &events {
        let object = event.as_object().expect("event is an object");
        let keys: BTreeSet<&str> = object.keys().map(String::as_str).collect();
        assert_eq!(keys, allowed_keys, "unexpected event keys: {event}");
        assert_eq!(
            object.get("provider").and_then(Value::as_str),
            Some("privacy-test")
        );
        assert_eq!(
            object.get("requested_model").and_then(Value::as_str),
            Some("privacy-test/model")
        );
        assert_eq!(
            object.get("wire_model").and_then(Value::as_str),
            Some("model")
        );
        assert_eq!(object.get("session_hint"), Some(&Value::Bool(true)));
        assert_eq!(object.get("strict"), Some(&Value::Bool(false)));
        assert!(object
            .get("ts_unix_ms")
            .and_then(Value::as_u64)
            .is_some_and(|ts| ts > 0));
    }

    let forbidden = [
        chat_prompt,
        chat_arg,
        chat_result,
        chat_tool_desc,
        chat_session,
        chat_auth,
        chat_call_id,
        resp_prompt,
        resp_instructions,
        resp_arg,
        resp_output,
        resp_tool_desc,
        resp_session,
        resp_auth,
        resp_call_id,
        "gateway-test-key",
        "authorization",
        "Authorization",
        "Bearer",
        "bearer",
        "x-api-key",
        "x-clawde-session-id",
        "x-clawde-workload",
        "x-clawde-strict",
        "tool_calls",
        "arguments",
        "messages",
        "prompt",
        "content",
        "tools",
    ];
    for needle in forbidden {
        assert!(
            !text.contains(needle),
            "routing event log leaked {needle}: {text}"
        );
    }
}
