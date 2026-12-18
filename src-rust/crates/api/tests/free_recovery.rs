//! FreeProvider fallback / replay-safety integration tests.
//!
//! These exercise the real `OpenAiCompatProvider` HTTP + SSE parsing through
//! the deterministic mock server in `common::mock_provider`, so the recovery
//! kernel's behaviour is asserted against controlled wire responses rather
//! than live free-tier providers.

mod common;

use std::pin::Pin;
use std::sync::Arc;

use clawde_api::provider::LlmProvider;
use clawde_api::provider_error::ProviderError;
use clawde_api::provider_types::{ProviderRequest, StreamEvent};
use clawde_api::providers::free::continuity_snapshot;
use clawde_api::providers::{
    catalog_entry, FreeEntry, FreeProvider, OpenAiCompatProvider, RoutingConfig, RoutingStrategy,
};
use clawde_core::types::Message;
use futures::{Stream, StreamExt};

use common::mock_provider::{
    sse_done, sse_finish, sse_first_delta, text_stream, tool_call_stream, MockServer,
    RequestRecord, ScriptedResponse,
};

type EventStream = Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send>>;

/// All tests in this binary dispatch through FreeProvider, and every
/// successful dispatch writes to the process-global last-route telemetry
/// slot. Run them one at a time so a test's store→take window can never be
/// interleaved with another test's store — CI flaked exactly that way: our
/// `upstream_id == "poolside"` guard matched a *foreign* poolside route
/// (zero reasoning tokens) stored by a concurrent test between our dispatch
/// and our `take_free_last_route()`.
///
/// A tokio Mutex (not std) because the guard is intentionally held across
/// the test's await points; the `#[tokio::test]` runtimes here are
/// current-thread, so the critical sections still cannot interleave.
static CHAIN_DISPATCH_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn dispatch_guard() -> tokio::sync::MutexGuard<'static, ()> {
    CHAIN_DISPATCH_LOCK.lock().await
}

// ---------------------------------------------------------------------------
// Construction helpers
// ---------------------------------------------------------------------------

/// One mock-backed chain entry. `upstream_id` is a real FREE_CATALOG id (so
/// attribution, model resolution, and routing all behave production-like);
/// the provider is pointed at `base_url` instead of the real endpoint.
fn mock_entry(upstream_id: &str, base_url: &str, model: &str) -> FreeEntry {
    let upstream = *catalog_entry(upstream_id).expect("known catalog id");
    let compat = OpenAiCompatProvider::new(upstream_id, upstream_id, base_url.to_string())
        .with_api_key(format!("fake-key-{upstream_id}-1234567890"));
    FreeEntry {
        upstream,
        provider: Arc::new(compat) as Arc<dyn LlmProvider>,
        effective_model: Some(model.to_string()),
    }
}

/// A two-upstream chain over two independent mock servers.
struct Chain {
    provider: FreeProvider,
    first: MockServer,
    second: MockServer,
}

impl Chain {
    fn new(first: Vec<ScriptedResponse>, second: Vec<ScriptedResponse>) -> Self {
        let first = MockServer::new(first);
        let second = MockServer::new(second);
        let entries = vec![
            mock_entry("groq", &first.base_url, "groq/mock-model"),
            mock_entry("poolside", &second.base_url, "poolside/mock-model"),
        ];
        let provider = FreeProvider::with_routing(
            entries,
            RoutingConfig {
                strategy: RoutingStrategy::Sequential,
                // These tests assert FALL-THROUGH attempt counts; the default
                // same-upstream retry (1) would add a backoff attempt on the
                // failing first upstream before it falls through.
                fallback_retries: 0,
                ..Default::default()
            },
            false,
        );
        Self {
            provider,
            first,
            second,
        }
    }

    fn requests(&self) -> (Vec<RequestRecord>, Vec<RequestRecord>) {
        (self.first.requests(), self.second.requests())
    }
}

fn request() -> ProviderRequest {
    ProviderRequest {
        model: "free/auto".to_string(),
        messages: vec![Message::user("hi")],
        system_prompt: None,
        tools: Vec::new(),
        max_tokens: 64,
        temperature: None,
        top_p: None,
        top_k: None,
        stop_sequences: Vec::new(),
        thinking: None,
        effort_level: None,
        provider_options: serde_json::Value::Null,
        strict_route: false,
        routing_hints: Default::default(),
    }
}

async fn collect(mut stream: EventStream) -> (Vec<StreamEvent>, Option<ProviderError>) {
    let mut events = Vec::new();
    let mut error = None;
    while let Some(item) = stream.next().await {
        match item {
            Ok(event) => events.push(event),
            Err(err) => {
                error = Some(err);
                break;
            }
        }
    }
    (events, error)
}

fn attribution(events: &[StreamEvent]) -> Option<&str> {
    events.iter().find_map(|event| match event {
        StreamEvent::ProviderAttribution { upstream_id, .. } => Some(upstream_id.as_str()),
        _ => None,
    })
}

fn text(events: &[StreamEvent]) -> String {
    events
        .iter()
        .filter_map(|event| match event {
            StreamEvent::TextDelta { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

/// Assert that a request reached the mock with the expected method, path, and model.
fn assert_request(record: &RequestRecord, model: &str) {
    assert_eq!(record.method, "POST");
    assert!(
        record.path.ends_with("/chat/completions"),
        "unexpected path: {}",
        record.path
    );
    let parsed: serde_json::Value =
        serde_json::from_str(&record.body).unwrap_or(serde_json::Value::Null);
    assert_eq!(
        parsed.get("model").and_then(|v| v.as_str()),
        Some(model),
        "request body was: {}",
        record.body
    );
}

fn json_response(status: u16, reason: &'static str, body: &str) -> ScriptedResponse {
    ScriptedResponse::Json {
        status,
        reason,
        body: body.to_string(),
    }
}

// ---------------------------------------------------------------------------
// Pre-first-byte failures fall through to the next upstream
// ---------------------------------------------------------------------------

#[tokio::test]
async fn server_error_before_first_byte_falls_through() {
    let _dispatch = dispatch_guard().await;
    let chain = Chain::new(
        vec![json_response(
            500,
            "Internal Server Error",
            r#"{"error":{"message":"mock 500"}}"#,
        )],
        vec![ScriptedResponse::SseStream {
            frames: text_stream("poolside/mock-model", "hello from poolside"),
        }],
    );

    let stream = chain
        .provider
        .create_message_stream(request())
        .await
        .expect("chain succeeds");
    let (events, error) = collect(stream).await;

    assert!(error.is_none(), "unexpected error: {error:?}");
    assert_eq!(attribution(&events), Some("poolside"));
    assert_eq!(text(&events), "hello from poolside");

    let (first, second) = chain.requests();
    assert_eq!(first.len(), 1, "first upstream must be attempted once");
    assert_eq!(second.len(), 1, "second upstream must serve the request");
    assert_request(&first[0], "groq/mock-model");
    assert_request(&second[0], "poolside/mock-model");
}

#[tokio::test]
async fn rate_limit_before_first_byte_falls_through() {
    let _dispatch = dispatch_guard().await;
    let chain = Chain::new(
        vec![json_response(
            429,
            "Too Many Requests",
            r#"{"error":{"message":"mock 429"}}"#,
        )],
        vec![ScriptedResponse::SseStream {
            frames: text_stream("poolside/mock-model", "recovered after rate limit"),
        }],
    );

    let stream = chain
        .provider
        .create_message_stream(request())
        .await
        .expect("chain succeeds");
    let (events, error) = collect(stream).await;

    assert!(error.is_none());
    assert_eq!(attribution(&events), Some("poolside"));
    assert_eq!(text(&events), "recovered after rate limit");
    assert_eq!(chain.requests().1.len(), 1);
}

#[tokio::test]
async fn auth_failure_before_first_byte_falls_through() {
    let _dispatch = dispatch_guard().await;
    // A dead key on one upstream must not block later upstreams, each of which
    // carries its own credential.
    let chain = Chain::new(
        vec![json_response(
            401,
            "Unauthorized",
            r#"{"error":{"message":"mock bad key"}}"#,
        )],
        vec![ScriptedResponse::SseStream {
            frames: text_stream("poolside/mock-model", "valid key answered"),
        }],
    );

    let stream = chain
        .provider
        .create_message_stream(request())
        .await
        .expect("chain succeeds");
    let (events, error) = collect(stream).await;

    assert!(error.is_none());
    assert_eq!(attribution(&events), Some("poolside"));
    assert_eq!(text(&events), "valid key answered");
}

#[tokio::test]
async fn context_overflow_before_first_byte_falls_through() {
    let _dispatch = dispatch_guard().await;
    let chain = Chain::new(
        vec![json_response(
            413,
            "Payload Too Large",
            r#"{"error":{"message":"mock overflow"}}"#,
        )],
        vec![ScriptedResponse::SseStream {
            frames: text_stream("poolside/mock-model", "larger context answered"),
        }],
    );

    let stream = chain
        .provider
        .create_message_stream(request())
        .await
        .expect("chain succeeds");
    let (events, error) = collect(stream).await;

    assert!(error.is_none());
    assert_eq!(attribution(&events), Some("poolside"));
    assert_eq!(text(&events), "larger context answered");
}

// ---------------------------------------------------------------------------
// Provider-specific request rejections fall through to another upstream
// ---------------------------------------------------------------------------

#[tokio::test]
async fn malformed_request_falls_through_to_the_next_upstream() {
    let _dispatch = dispatch_guard().await;
    // A 400 with `invalid_request_error` maps to
    // RecoveryClass::MalformedRequest. It is fallbackable on purpose: the
    // classifier cannot tell a genuinely bad request from a provider-specific
    // rejection (an unsupported parameter, model, or capability), so the next
    // upstream is tried. A request that is really bad fails on every upstream
    // and the last error surfaces.
    let chain = Chain::new(
        vec![json_response(
            400,
            "Bad Request",
            r#"{"error":{"message":"bad request","type":"invalid_request_error"}}"#,
        )],
        vec![ScriptedResponse::SseStream {
            frames: text_stream("poolside/mock-model", "answered by the next upstream"),
        }],
    );

    let stream = chain
        .provider
        .create_message_stream(request())
        .await
        .expect("chain falls through to the healthy upstream");
    let (events, error) = collect(stream).await;
    assert!(error.is_none());
    assert_eq!(attribution(&events), Some("poolside"));
    assert_eq!(text(&events), "answered by the next upstream");

    // The rejected first upstream was tried once; the healthy one served it.
    let (first, second) = chain.requests();
    assert_eq!(first.len(), 1, "the rejecting upstream is tried once");
    assert_eq!(second.len(), 1, "the healthy upstream serves the request");
}

// ---------------------------------------------------------------------------
// Mid-stream truncation: continue on the next upstream, never replay
// ---------------------------------------------------------------------------

#[tokio::test]
async fn mid_stream_truncation_continues_without_replaying() {
    let _dispatch = dispatch_guard().await;
    let before = continuity_snapshot();
    // The first upstream emits partial visible text, then the connection dies
    // before the declared Content-Length is satisfied. Replaying the request on
    // the second upstream would duplicate visible output, so instead the partial
    // is appended as an assistant turn plus a user continuation instruction and
    // the second upstream resumes the response.
    let chain = Chain::new(
        vec![ScriptedResponse::SseTruncated {
            frames: vec![
                common::mock_provider::sse_first_delta("groq/mock-model", "partial "),
                common::mock_provider::sse_text_delta("visible output"),
            ],
        }],
        vec![ScriptedResponse::SseStream {
            frames: text_stream("poolside/mock-model", "continues here."),
        }],
    );

    let stream = chain
        .provider
        .create_message_stream(request())
        .await
        .expect("stream opens against the first upstream");
    let (events, error) = collect(stream).await;

    assert!(
        error.is_none(),
        "the interruption must be continued, not surfaced: {error:?}"
    );
    assert_eq!(
        text(&events),
        "partial visible outputcontinues here.",
        "the partial streams exactly once, then the continuation"
    );
    let served = events.iter().rev().find_map(|event| match event {
        StreamEvent::ProviderAttribution { upstream_id, .. } => Some(upstream_id.as_str()),
        _ => None,
    });
    assert_eq!(
        served,
        Some("poolside"),
        "the surviving upstream serves the continuation"
    );

    // The first upstream's partial reached the second upstream as an assistant
    // turn, followed by a user instruction to continue — the request was not
    // replayed verbatim.
    let (first, second) = chain.requests();
    assert_eq!(first.len(), 1, "first upstream is attempted exactly once");
    assert_eq!(second.len(), 1, "the healthy upstream is contacted once");
    let body: serde_json::Value =
        serde_json::from_str(&second[0].body).expect("continuation body is JSON");
    let messages = body["messages"].as_array().expect("messages array");
    assert!(
        messages
            .iter()
            .any(|m| { m["role"] == "assistant" && m["content"] == "partial visible output" }),
        "the partial is appended as an assistant turn: {messages:?}"
    );
    assert!(
        messages.last().is_some_and(|m| {
            m["role"] == "user"
                && m["content"]
                    .as_str()
                    .is_some_and(|c| c.contains("interrupted"))
        }),
        "the request ends with a user continuation instruction: {messages:?}"
    );

    let after = continuity_snapshot();
    assert_eq!(
        after.counters.fallback_turns,
        before.counters.fallback_turns + 1,
        "a continued turn counts as a successful fallback turn"
    );
    assert_eq!(
        after.counters.fallback_successes,
        before.counters.fallback_successes + 1
    );
    assert_eq!(
        after.counters.visible_interruptions,
        before.counters.visible_interruptions + 1
    );
    assert_eq!(
        after.counters.continuity_preserved,
        before.counters.continuity_preserved + 1,
        "continuing preserves continuity"
    );
    assert_eq!(
        after.counters.duplicate_visible_turns, before.counters.duplicate_visible_turns,
        "a clean continuation is not a duplicate"
    );
    assert_eq!(
        after.counters.duplicate_tool_call_turns,
        before.counters.duplicate_tool_call_turns
    );
}

#[tokio::test]
async fn mid_stream_continuation_replaying_prefix_counts_as_duplicate_visible() {
    let _dispatch = dispatch_guard().await;
    let before = continuity_snapshot();
    let chain = Chain::new(
        vec![ScriptedResponse::SseTruncated {
            frames: vec![
                common::mock_provider::sse_first_delta("groq/mock-model", "partial "),
                common::mock_provider::sse_text_delta("visible output"),
            ],
        }],
        vec![ScriptedResponse::SseStream {
            // A model that ignores the continuation instruction and repeats the
            // already-visible prefix must be counted, even though the prefix
            // itself is filtered out of the event stream.
            frames: text_stream(
                "poolside/mock-model",
                "partial visible output continues here.",
            ),
        }],
    );

    let stream = chain
        .provider
        .create_message_stream(request())
        .await
        .expect("stream opens against the first upstream");
    let (_events, error) = collect(stream).await;
    assert!(error.is_none(), "turn still completes: {error:?}");

    let after = continuity_snapshot();
    assert_eq!(
        after.counters.duplicate_visible_turns,
        before.counters.duplicate_visible_turns + 1,
        "replayed prefix must be counted as duplicate visible output"
    );
    assert_eq!(
        after.counters.continuity_preserved,
        before.counters.continuity_preserved + 1
    );
}

// ---------------------------------------------------------------------------
// Non-streaming path uses the same fallthrough policy
// ---------------------------------------------------------------------------

#[tokio::test]
async fn non_streaming_server_error_falls_through() {
    let _dispatch = dispatch_guard().await;
    let chain = Chain::new(
        vec![json_response(
            500,
            "Internal Server Error",
            r#"{"error":{"message":"mock 500"}}"#,
        )],
        vec![json_response(
            200,
            "OK",
            r#"{"id":"cmpl-hf","model":"poolside/mock-model","choices":[{"index":0,"message":{"role":"assistant","content":"non-streaming answer"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":2,"reasoning_tokens":1,"total_tokens":3}}"#,
        )],
    );

    let before = continuity_snapshot();
    let response = chain
        .provider
        .create_message(request())
        .await
        .expect("chain succeeds");
    let after = continuity_snapshot();
    assert_eq!(
        after.counters.fallback_turns,
        before.counters.fallback_turns + 1,
        "pre-stream fallthrough counts as a fallback turn"
    );
    assert_eq!(
        after.counters.fallback_successes,
        before.counters.fallback_successes + 1
    );

    assert_eq!(
        response
            .content
            .first()
            .map(|block| match block {
                clawde_core::types::ContentBlock::Text { text } => text.as_str(),
                _ => "",
            })
            .unwrap_or(""),
        "non-streaming answer"
    );

    let (first, second) = chain.requests();
    assert_eq!(first.len(), 1);
    assert_eq!(second.len(), 1);

    // The successful dispatch records last-route telemetry. The slot is
    // process-global and other tests in this binary dispatch concurrently,
    // so assert presence unconditionally and the exact parse only when our
    // route still owns the slot.
    let last = clawde_api::providers::free::take_free_last_route()
        .expect("successful dispatch records telemetry");
    assert!(!last.upstream_id.is_empty());
    if last.upstream_id == "poolside" {
        assert_eq!(last.model, "poolside/mock-model");
        assert_eq!(last.usage.reasoning_tokens, 1);
    }
}

#[tokio::test]
async fn streaming_success_records_last_route_telemetry() {
    let _dispatch = dispatch_guard().await;
    // A stream whose final usage-carrying delta reports reasoning tokens, so
    // the streaming hook records the same telemetry as the non-streaming path.
    let usage_frame = format!(
        "data: {}\n\n",
        serde_json::json!({
            "choices": [],
            "usage": {
                "prompt_tokens": 1,
                "completion_tokens": 2,
                "reasoning_tokens": 1,
                "total_tokens": 3,
            },
        })
    );
    let chain = Chain::new(
        vec![ScriptedResponse::SseStream {
            frames: vec![
                sse_first_delta("groq/mock-model", "streaming answer"),
                usage_frame,
                sse_finish(),
                sse_done(),
            ],
        }],
        vec![],
    );

    let stream = chain
        .provider
        .create_message_stream(request())
        .await
        .expect("chain succeeds");
    let (events, error) = collect(stream).await;

    assert!(error.is_none(), "unexpected error: {error:?}");
    assert_eq!(text(&events), "streaming answer");

    // Same race-tolerant assertion as the non-streaming test above.
    let last = clawde_api::providers::free::take_free_last_route()
        .expect("successful stream records telemetry");
    assert!(!last.upstream_id.is_empty());
    if last.upstream_id == "groq" {
        assert_eq!(last.model, "groq/mock-model");
        assert_eq!(last.usage.reasoning_tokens, 1);
    }
}

// ---------------------------------------------------------------------------
// Tool-decline refusal buffering: hide, then auto-switch upstream
// ---------------------------------------------------------------------------

const REFUSAL_TEXT: &str = "The Bash tool is currently inactive, which means I cannot directly execute the SSH commands needed to verify the build host's setup. I need to either: 1. Have the Bash tool enabled in this session, or 2. receive the output from you directly.";
const FALLBACK_ANSWER: &str =
    "Verified the build host is reachable and the remote build is configured.";
const NORMAL_ANSWER: &str = "Here is a summary of what I checked on the build host.";

/// `request()` equipped with a Bash tool definition — required so FreeProvider
/// sees a tool-bearing request and the refusal-buffer engages.
fn tool_request() -> ProviderRequest {
    let mut req = request();
    req.tools = vec![clawde_core::types::ToolDefinition {
        name: "bash".to_string(),
        description: "run a shell command".to_string(),
        input_schema: serde_json::json!({"type": "object", "properties": {}}),
    }];
    req
}

/// A completed tool-decline refusal ("The Bash tool is inactive…", zero tool
/// calls) must be hidden and the request transparently re-dispatched to the
/// next upstream — the user only ever sees the working model's reply.
#[tokio::test]
async fn tool_decline_refusal_hidden_and_switches_upstream() {
    let _dispatch = dispatch_guard().await;
    let chain = Chain::new(
        vec![ScriptedResponse::SseStream {
            frames: text_stream("groq/mock-model", REFUSAL_TEXT),
        }],
        vec![ScriptedResponse::SseStream {
            frames: text_stream("poolside/mock-model", FALLBACK_ANSWER),
        }],
    );

    let stream = chain
        .provider
        .create_message_stream(tool_request())
        .await
        .expect("chain succeeds");
    let (events, error) = collect(stream).await;

    assert!(
        error.is_none(),
        "refusal-switch must not surface an error: {error:?}"
    );
    let seen = text(&events);
    assert!(
        !seen.contains("Bash tool"),
        "tool-decline refusal must be hidden, got: {seen:?}"
    );
    assert_eq!(
        seen, FALLBACK_ANSWER,
        "only the fallback upstream's answer should surface"
    );

    let attributions: Vec<&str> = events
        .iter()
        .filter_map(|event| match event {
            StreamEvent::ProviderAttribution { upstream_id, .. } => Some(upstream_id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        attributions.first().copied(),
        Some("groq"),
        "the declined upstream leads"
    );
    assert_eq!(
        attributions.last().copied(),
        Some("poolside"),
        "the surviving upstream trails"
    );

    let (first, second) = chain.requests();
    assert_eq!(first.len(), 1, "declined upstream attempted once");
    assert_eq!(
        second.len(),
        1,
        "fallback upstream contacted after the refusal"
    );
}

/// A genuine (non-refusal) answer to a tool-bearing request is buffered and
/// replayed, never discarded — the classifier must not over-trigger and burn
/// the healthy fallback upstream.
#[tokio::test]
async fn tool_request_real_answer_not_discarded() {
    let _dispatch = dispatch_guard().await;
    let chain = Chain::new(
        vec![ScriptedResponse::SseStream {
            frames: text_stream("groq/mock-model", NORMAL_ANSWER),
        }],
        vec![ScriptedResponse::SseStream {
            frames: text_stream("poolside/mock-model", "must never be used"),
        }],
    );

    let stream = chain
        .provider
        .create_message_stream(tool_request())
        .await
        .expect("chain succeeds");
    let (events, error) = collect(stream).await;

    assert!(error.is_none(), "{error:?}");
    assert_eq!(
        text(&events),
        NORMAL_ANSWER,
        "a genuine answer must not be discarded"
    );
    let (first, second) = chain.requests();
    assert_eq!(first.len(), 1);
    assert_eq!(
        second.len(),
        0,
        "healthy upstream must not be contacted for a normal answer"
    );
}

/// A mid-stream failure while the refusal-buffer is still holding the (so far
/// uncommitted) prefix must switch to the healthy upstream instead of surfacing
/// a replay-unsafe error or leaking the withheld partial.
#[tokio::test]
async fn tool_buffered_mid_stream_truncation_switches_without_leak() {
    let _dispatch = dispatch_guard().await;
    let chain = Chain::new(
        vec![ScriptedResponse::SseTruncated {
            frames: vec![
                common::mock_provider::sse_first_delta(
                    "groq/mock-model",
                    "The Bash tool is currently inactive, so ",
                ),
                common::mock_provider::sse_text_delta("I cannot directly "),
            ],
        }],
        vec![ScriptedResponse::SseStream {
            frames: text_stream("poolside/mock-model", FALLBACK_ANSWER),
        }],
    );

    let stream = chain
        .provider
        .create_message_stream(tool_request())
        .await
        .expect("chain succeeds");
    let (events, error) = collect(stream).await;

    assert!(
        error.is_none(),
        "buffered mid-stream failure must switch, not surface: {error:?}"
    );
    let seen = text(&events);
    assert!(
        !seen.contains("Bash tool"),
        "withheld partial must never leak: {seen:?}"
    );
    assert_eq!(
        seen, FALLBACK_ANSWER,
        "healthy upstream must answer after the switch"
    );

    let (first, second) = chain.requests();
    assert_eq!(first.len(), 1, "declined upstream attempted once");
    assert_eq!(
        second.len(),
        1,
        "fallback upstream contacted after the mid-stream failure"
    );
}

// ---------------------------------------------------------------------------
// Phase 6 injection modes: quota, latency, tool side effects
// ---------------------------------------------------------------------------
//
// These target the `OpenAiCompatProvider` directly rather than the FreeProvider
// composite: the composite wraps an exhausted chain in a `ServerError` string,
// which would hide the typed `RecoveryClass` and the `retry_after` hint the
// recovery kernel actually schedules from.

/// One mock-backed OpenAI-compatible provider (no chain).
fn mock_provider(server: &MockServer) -> OpenAiCompatProvider {
    OpenAiCompatProvider::new("groq", "groq", server.base_url.clone())
        .with_api_key("fake-key-groq-1234567890".to_string())
}

/// Quota injection: a 429 carrying `Retry-After` classifies as `RateLimited`
/// and preserves the hint the recovery kernel schedules a cooldown from.
#[tokio::test]
async fn quota_response_with_retry_after_classifies_and_carries_the_hint() {
    let server = MockServer::new(vec![ScriptedResponse::Quota {
        status: 429,
        retry_after_secs: Some(7),
        body: r#"{"error":{"message":"rate limit","type":"rate_limit_exceeded"}}"#.to_string(),
    }]);
    let provider = mock_provider(&server);

    // A pre-first-byte rejection returns `Err` directly; if the provider ever
    // starts returning an empty stream instead, accept that shape too.
    let error = match provider.create_message_stream(request()).await {
        Ok(stream) => {
            let (events, error) = collect(stream).await;
            assert!(events.is_empty(), "a quota rejection commits no output");
            error
        }
        Err(error) => Some(error),
    };

    match error {
        Some(ProviderError::RateLimited { retry_after, .. }) => {
            assert_eq!(
                retry_after,
                Some(7),
                "Retry-After must survive classification"
            );
        }
        other => panic!("expected RateLimited carrying retry_after, got {other:?}"),
    }
}

/// The Cline daily-cap shape: the reset time exists only in the prose body and
/// the response carries no `Retry-After` header. The body-parsed hint must
/// survive classification; an absent header must never overwrite it with
/// `None` (which collapses the cooldown to the flat 60s default).
const CLINE_CAP_BODY: &str = r#"{"error":{"code":"INFERENCE_CAP_ERROR","message":"Error 429: Daily free limit reached on model deepseek/deepseek-v4.1-flash. Try again in 20h 54m"}}"#;

#[tokio::test]
async fn streaming_body_parsed_retry_hint_survives_without_a_retry_after_header() {
    let server = MockServer::new(vec![ScriptedResponse::Quota {
        status: 429,
        retry_after_secs: None,
        body: CLINE_CAP_BODY.to_string(),
    }]);
    let provider = mock_provider(&server);

    let error = match provider.create_message_stream(request()).await {
        Ok(stream) => collect(stream).await.1,
        Err(error) => Some(error),
    };

    match error {
        Some(ProviderError::RateLimited { retry_after, .. }) => {
            let secs = retry_after.expect("body reset time must survive without a header");
            assert!(
                (70_000..=73_000).contains(&secs),
                "expected ~20h (72_000s), got {secs}s"
            );
        }
        other => panic!("expected RateLimited carrying the body hint, got {other:?}"),
    }
}

#[tokio::test]
async fn non_streaming_body_parsed_retry_hint_survives_without_a_retry_after_header() {
    let server = MockServer::new(vec![ScriptedResponse::Quota {
        status: 429,
        retry_after_secs: None,
        body: CLINE_CAP_BODY.to_string(),
    }]);
    let provider = mock_provider(&server);

    let error = match provider.create_message(request()).await {
        Ok(_) => panic!("a 429 must not produce a response"),
        Err(error) => error,
    };

    match error {
        ProviderError::RateLimited { retry_after, .. } => {
            let secs = retry_after.expect("body reset time must survive without a header");
            assert!(
                (70_000..=73_000).contains(&secs),
                "expected ~20h (72_000s), got {secs}s"
            );
        }
        other => panic!("expected RateLimited carrying the body hint, got {other:?}"),
    }
}

/// A 402 quota rejection is the account-level shape and classifies as
/// `QuotaExhausted` (the catalog's stated account-wide exhaustion signal).
#[tokio::test]
async fn account_quota_402_classifies_as_quota_exhausted() {
    let server = MockServer::new(vec![ScriptedResponse::Quota {
        status: 402,
        retry_after_secs: None,
        body: r#"{"error":{"message":"payment required","type":"payment_required"}}"#.to_string(),
    }]);
    let provider = mock_provider(&server);

    let error = match provider.create_message_stream(request()).await {
        Ok(stream) => collect(stream).await.1,
        Err(error) => Some(error),
    };

    match error {
        Some(err) => assert_eq!(
            err.recovery_class(),
            clawde_api::provider_error::RecoveryClass::QuotaExhausted
        ),
        None => panic!("expected a quota error"),
    }
}

/// Latency injection: a slow upstream still streams, and the delay is actually
/// honored (the stand-in for first-byte / stream-stall handling).
#[tokio::test]
async fn latency_injection_is_honored_and_still_streams() {
    let server = MockServer::with_latency(
        vec![ScriptedResponse::SseStream {
            frames: text_stream("mock-model", "slow hello"),
        }],
        std::time::Duration::from_millis(150),
    );
    let provider = mock_provider(&server);

    let started = std::time::Instant::now();
    let (events, error) = collect(
        provider
            .create_message_stream(request())
            .await
            .expect("stream"),
    )
    .await;

    assert!(error.is_none(), "{error:?}");
    assert_eq!(text(&events), "slow hello");
    assert!(
        started.elapsed() >= std::time::Duration::from_millis(150),
        "the injected latency must be honored (elapsed {:?})",
        started.elapsed()
    );
}

/// Tool side-effect injection: a scripted tool-call turn decodes to a `ToolUse`
/// block naming the scripted tool, and the arguments arrive as JSON deltas that
/// concatenate to the exact scripted arguments.
#[tokio::test]
async fn tool_side_effect_stream_decodes_to_a_tool_use_block() {
    let frames = tool_call_stream("mock-model", "call_1", "Bash", r#"{"command":"echo hi"}"#);
    let server = MockServer::new(vec![ScriptedResponse::SseStream { frames }]);
    let provider = mock_provider(&server);

    let (events, error) = collect(
        provider
            .create_message_stream(tool_request())
            .await
            .expect("stream"),
    )
    .await;

    assert!(error.is_none(), "{error:?}");
    let name = events
        .iter()
        .find_map(|event| match event {
            StreamEvent::ContentBlockStart {
                content_block: clawde_core::types::ContentBlock::ToolUse { name, .. },
                ..
            } => Some(name.clone()),
            _ => None,
        })
        .expect("a scripted tool call must decode to a ToolUse block");
    assert_eq!(name, "Bash");

    let args: String = events
        .iter()
        .filter_map(|event| match event {
            StreamEvent::InputJsonDelta { partial_json, .. } => Some(partial_json.as_str()),
            _ => None,
        })
        .collect();
    let parsed: serde_json::Value =
        serde_json::from_str(&args).expect("concatenated tool args parse");
    assert_eq!(
        parsed.get("command").and_then(|v| v.as_str()),
        Some("echo hi")
    );
}
