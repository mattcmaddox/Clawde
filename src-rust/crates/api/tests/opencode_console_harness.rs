//! OpenCode Console harness-contract tests.
//!
//! Console documents the shape a third-party harness must send
//! (Harnesses → Sessions): an `oc_sk_…` bearer key, the
//! `x-opencode-session: ses_…` header, and the per-product base URL. These
//! tests drive the real `OpenAiCompatProvider` transport against the local
//! mock so the header set and the error mapping are asserted on the wire, not
//! just in the factory.

mod common;

use clawde_api::provider::LlmProvider;
use clawde_api::provider_error::ProviderError;
use clawde_api::provider_types::{ProviderRequest, SystemPrompt};
use clawde_api::providers::openai_compat_providers::opencode_session_id;
use clawde_api::providers::OpenAiCompatProvider;
use clawde_core::provider_id::ProviderId;
use common::mock_provider::{MockServer, ScriptedResponse};

const MODEL: &str = "claude-sonnet-4-5";

fn request() -> ProviderRequest {
    ProviderRequest {
        model: MODEL.to_string(),
        messages: vec![clawde_core::types::Message::user("say OK")],
        system_prompt: Some(SystemPrompt::Text("You are a coding agent.".to_string())),
        tools: vec![],
        max_tokens: 64,
        temperature: None,
        top_p: None,
        top_k: None,
        stop_sequences: vec![],
        thinking: None,
        effort_level: None,
        provider_options: serde_json::json!({}),
        strict_route: false,
        routing_hints: Default::default(),
    }
}

fn ok_response() -> ScriptedResponse {
    ScriptedResponse::Json {
        status: 200,
        reason: "OK",
        body: serde_json::json!({
            "id": "chatcmpl-test",
            "object": "chat.completion",
            "created": 1,
            "model": MODEL,
            "choices": [{
                "index": 0,
                "message": { "role": "assistant", "content": "OK" },
                "finish_reason": "stop"
            }],
            "usage": { "prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4 }
        })
        .to_string(),
    }
}

/// The transport the Console harness contract describes: bearer key plus a
/// stable `x-opencode-session`, both actually present on the request line the
/// server sees.
#[tokio::test]
async fn console_harness_sends_key_and_session_header() {
    let server = MockServer::new(vec![ok_response()]);
    let provider = OpenAiCompatProvider::new(
        ProviderId::OPENCODE_ZEN,
        "OpenCode Zen",
        format!("{}/v1", server.base_url),
    )
    .with_api_key("oc_sk_test_key_1234567890".to_string())
    .with_header("x-opencode-session", opencode_session_id());

    let response = provider
        .create_message(request())
        .await
        .expect("mock answers 200");
    match response.content.as_slice() {
        [clawde_core::types::ContentBlock::Text { text }] => assert_eq!(text, "OK"),
        other => panic!("expected one text block, got: {other:?}"),
    }

    let recorded = server.requests();
    assert_eq!(recorded.len(), 1);
    let sent = &recorded[0];
    assert_eq!(sent.path, "/v1/chat/completions");
    assert_eq!(
        sent.header("authorization"),
        Some("Bearer oc_sk_test_key_1234567890"),
        "Console keys travel as a bearer token"
    );
    assert_eq!(
        sent.header("x-opencode-session"),
        Some(opencode_session_id()),
        "every request must carry the stable Console session id"
    );
    let body: serde_json::Value = serde_json::from_str(&sent.body).expect("json body");
    assert_eq!(body["model"], MODEL);
}

/// A free model answered by the gateway's `FreeTierError` must surface as an
/// actionable `InvalidRequest` — never as a dead key, which would bench a
/// perfectly valid Console credential.
#[tokio::test]
async fn free_tier_refusal_is_actionable_and_not_an_auth_failure() {
    let server = MockServer::new(vec![ScriptedResponse::Json {
        status: 403,
        reason: "Forbidden",
        body: serde_json::json!({
            "type": "error",
            "error": {
                "type": "FreeTierError",
                "message": "OpenCode's free tier can only be used from within OpenCode."
            }
        })
        .to_string(),
    }]);
    let provider = OpenAiCompatProvider::new(
        ProviderId::OPENCODE_ZEN,
        "OpenCode Zen",
        format!("{}/v1", server.base_url),
    )
    .with_api_key("oc_sk_test_key_1234567890".to_string())
    .with_header("x-opencode-session", opencode_session_id());

    let error = provider
        .create_message(request())
        .await
        .expect_err("403 must not succeed");

    match error {
        ProviderError::InvalidRequest { message, .. } => {
            assert!(
                message.contains("Console key"),
                "the refusal must name the fix, got: {message}"
            );
        }
        other => panic!("FreeTierError must map to InvalidRequest, got: {other:?}"),
    }
}
