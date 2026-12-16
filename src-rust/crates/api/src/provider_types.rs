// provider_types.rs — Unified request/response types shared across all
// provider implementations.
//
// These types form a provider-agnostic layer that every concrete provider
// adapter (Anthropic, OpenAI, Google, …) maps to/from.

use crate::providers::free::PrivacyFilter;
use clawde_core::types::{ContentBlock, Message, ToolDefinition, UsageInfo};
use serde::{Deserialize, Serialize};
use serde_json::Value;

// Re-export ThinkingConfig and SystemPrompt from the api types module so
// callers only need to import from this module.
pub use crate::types::{SystemPrompt, ThinkingConfig};

// ---------------------------------------------------------------------------
// StopReason
// ---------------------------------------------------------------------------

/// The reason a model stopped generating tokens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum StopReason {
    /// The model reached a natural stopping point.
    #[default]
    EndTurn,
    /// The model generated a stop sequence.
    StopSequence,
    /// The model hit the max_tokens limit.
    MaxTokens,
    /// The model made a tool/function call.
    ToolUse,
    /// Content was filtered by the provider's safety system.
    ContentFiltered,
    /// The provider returned an unknown or unrecognised stop reason.
    Other(String),
}

// ---------------------------------------------------------------------------
// Routing hints
// ---------------------------------------------------------------------------

/// Caller-supplied routing hints.
///
/// The HTTP gateway fills these from `X-Clawde-*` headers so an outside
/// caller can steer the free chain without naming an upstream or editing
/// settings. Local callers leave the defaults. Direct providers ignore them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutingHints {
    /// Opaque session id for sticky `free/auto` affinity. The router stores
    /// only a hash of it in memory; the string is never persisted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Declared workload. When set, it replaces keyword task classification;
    /// `vision` and `general` keep the normal classifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workload: Option<WorkloadHint>,
    /// Optional privacy filter for this request. It can only tighten the
    /// configured filter; an absent or `off` value never loosens it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub privacy: Option<PrivacyFilter>,
}

impl RoutingHints {
    /// Whether no hint is set (used to omit the field from serialized JSON).
    pub fn is_empty(&self) -> bool {
        self.session_id.is_none() && self.workload.is_none() && self.privacy.is_none()
    }
}

/// Coarse workload hint for free-mode task routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkloadHint {
    /// Design and planning work.
    Planning,
    /// Writing new code.
    Coding,
    /// Reading or reviewing code for defects.
    Review,
    /// Diagnosing a failure.
    Debug,
    /// Image-driven work; the image capability gate handles routing.
    Vision,
    /// No task override; keep keyword classification.
    General,
}

impl WorkloadHint {
    /// Every accepted hint, in documentation order.
    pub const ALL: [WorkloadHint; 6] = [
        WorkloadHint::Planning,
        WorkloadHint::Coding,
        WorkloadHint::Review,
        WorkloadHint::Debug,
        WorkloadHint::Vision,
        WorkloadHint::General,
    ];

    /// Canonical header and JSON string.
    pub fn as_str(self) -> &'static str {
        match self {
            WorkloadHint::Planning => "planning",
            WorkloadHint::Coding => "coding",
            WorkloadHint::Review => "review",
            WorkloadHint::Debug => "debug",
            WorkloadHint::Vision => "vision",
            WorkloadHint::General => "general",
        }
    }
}

impl std::str::FromStr for WorkloadHint {
    type Err = String;

    /// Parse a case-insensitive header value.
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let normalized = value.trim().to_ascii_lowercase();
        WorkloadHint::ALL
            .iter()
            .copied()
            .find(|hint| hint.as_str() == normalized)
            .ok_or_else(|| {
                let allowed: Vec<&str> = WorkloadHint::ALL.iter().map(|h| h.as_str()).collect();
                format!(
                    "invalid workload hint '{value}' (expected one of: {})",
                    allowed.join(", ")
                )
            })
    }
}

// ---------------------------------------------------------------------------
// ProviderRequest
// ---------------------------------------------------------------------------

/// A normalised request that any provider adapter can consume.
///
/// Provider-specific parameters that cannot be expressed through the common
/// fields can be passed via `provider_options` as an arbitrary JSON object.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderRequest {
    /// The model identifier (e.g. `"claude-opus-4-5"`, `"gpt-4o"`).
    pub model: String,

    /// The conversation history to send to the model.
    pub messages: Vec<Message>,

    /// An optional system / developer prompt.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<SystemPrompt>,

    /// Tool definitions available to the model for this turn.
    #[serde(default)]
    pub tools: Vec<ToolDefinition>,

    /// Maximum number of tokens to generate.
    pub max_tokens: u32,

    /// Sampling temperature (provider-dependent range, typically 0.0–1.0 or 0.0–2.0).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,

    /// Nucleus sampling probability mass.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f64>,

    /// Top-k sampling cutoff.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_k: Option<u32>,

    /// Sequences that cause the model to stop generating.
    #[serde(default)]
    pub stop_sequences: Vec<String>,

    /// Extended thinking / chain-of-thought configuration.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<ThinkingConfig>,

    /// Reasoning effort override for this request. `None` lets the
    /// provider/model default apply. Direct providers receive the effort
    /// through `provider_options` (assembled by the query layer); the
    /// composite FreeProvider reads this field at dispatch time to re-shape
    /// per-upstream thinking parameters, since it cannot know which upstream
    /// will serve the request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort_level: Option<clawde_core::effort::EffortLevel>,

    /// Arbitrary provider-specific options merged into the request body.
    /// Defaults to an empty JSON object `{}`.
    #[serde(default)]
    pub provider_options: Value,

    /// When `true`, the FreeProvider should use only the exact pinned model
    /// with no fallback, no task-based reordering, and no upstream
    /// reselection. Set by the query loop when `--tool-model` explicitly
    /// specifies a provider/model pair.
    #[serde(default)]
    pub strict_route: bool,

    /// Caller-supplied routing hints (gateway `X-Clawde-*` headers). The
    /// FreeProvider uses them for explicit session affinity and task
    /// classification; other providers ignore them.
    #[serde(default, skip_serializing_if = "RoutingHints::is_empty")]
    pub routing_hints: RoutingHints,
}

// ---------------------------------------------------------------------------
// ProviderResponse
// ---------------------------------------------------------------------------

/// Rate-limit utilization observed on a completed provider response.
///
/// These are optional because providers expose different headers and some
/// protocols do not expose capacity at all. The values are fractions in the
/// inclusive range `0.0..=1.0` and are used by Free Mode only as a soft
/// demotion signal.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RateLimitObservation {
    /// Exact rotating-key slot that produced the observation, when known.
    /// `None` means the provider has no key-ring attribution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_idx: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_pct_used: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requests_pct_used: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_at_unix: Option<u64>,
}

/// A normalised response returned by any provider adapter.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderResponse {
    /// Provider-assigned message / request identifier.
    pub id: String,

    /// The generated content blocks.
    pub content: Vec<ContentBlock>,

    /// Why the model stopped generating.
    pub stop_reason: StopReason,

    /// Token usage for billing / budget tracking.
    pub usage: UsageInfo,

    /// The model that produced this response (as reported by the provider).
    pub model: String,

    /// Optional rate-limit utilization captured from the response headers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit: Option<RateLimitObservation>,
}

// ---------------------------------------------------------------------------
// StreamEvent
// ---------------------------------------------------------------------------

/// Events emitted by the provider-agnostic streaming layer.
///
/// Each provider's SSE/websocket parser maps its wire format onto these events
/// so that the rest of the application can consume a single unified stream.
#[derive(Debug, Clone)]
pub enum StreamEvent {
    /// The message has started; carries the provider-assigned id and model.
    MessageStart {
        id: String,
        model: String,
        usage: UsageInfo,
    },

    /// A new content block is beginning.
    ContentBlockStart {
        index: usize,
        content_block: ContentBlock,
    },

    /// Incremental text delta for an in-progress block.
    TextDelta { index: usize, text: String },

    /// Incremental thinking / reasoning delta.
    ThinkingDelta { index: usize, thinking: String },

    /// Incremental delta for tool-call JSON arguments.
    InputJsonDelta { index: usize, partial_json: String },

    /// Incremental delta for a cryptographic signature block.
    SignatureDelta { index: usize, signature: String },

    /// An in-progress content block is now complete.
    ContentBlockStop { index: usize },

    /// Final message-level delta carrying the stop reason and updated usage.
    MessageDelta {
        stop_reason: Option<StopReason>,
        usage: Option<UsageInfo>,
    },

    /// The message stream is fully complete.
    MessageStop,

    /// A provider-level error occurred mid-stream.
    Error { error_type: String, message: String },

    /// Incremental reasoning / scratchpad delta (alias used by some providers).
    ReasoningDelta { index: usize, reasoning: String },
    /// Identifies the concrete upstream selected by a composite provider.
    ///
    /// This is emitted by FreeProvider before the selected upstream's content
    /// events. Native providers do not need to emit it.
    ProviderAttribution {
        provider_id: String,
        upstream_id: String,
        model: String,
    },

    /// Rate-limit usage metadata extracted from response headers.
    /// Sent once per request before any stream content.
    RateLimitHeaders {
        /// Which provider returned these headers (e.g. "anthropic", "groq").
        provider_id: String,
        /// Fraction of the tokens budget used (0.0–1.0).
        tokens_pct_used: f32,
        /// Fraction of the requests budget used (0.0–1.0).
        requests_pct_used: f32,
        /// Delta from `Retry-After`, when present.
        retry_after_secs: Option<u64>,
        /// Normalized reset time, when present.
        reset_at_unix: Option<u64>,
        /// Exact rotating-key slot that produced the headers, when known.
        key_idx: Option<usize>,
    },

    /// Progress report for a same-upstream retry the composite (`free`)
    /// provider is holding internally — a rate-limit backoff, or the short
    /// exponential backoff after a transient failure.
    ///
    /// Emitted while the wait runs (roughly once a second, which also keeps a
    /// consumer's stream-stall watchdog fed through waits longer than its
    /// timeout) and once more when the retry goes out. Carries no generated
    /// content — consumers must render it as a live indicator, never as
    /// output, and `committed_output_text()` stays `None` for it.
    UpstreamRetryProgress {
        /// Catalog id of the upstream being retried (e.g. "nvidia").
        upstream_id: String,
        /// Model the retry will use.
        model: String,
        /// Why the retry is happening, for display (e.g. "rate limited").
        reason: String,
        /// Seconds left before the re-dispatch; `0` means the retry just went
        /// out, so an indicator keyed on this event must be cleared.
        remaining_secs: u64,
        /// Total wait planned for this retry, for a progress hint.
        total_secs: u64,
    },

    /// The composite (`free`) provider interrupted a response after committing
    /// text and is resuming it on another upstream rather than replaying it.
    ///
    /// Carries no content and commits nothing (`committed_output_text()` is
    /// `None`); consumers render it as a one-line activity note so the seam
    /// between the two halves of the answer is visible instead of silent.
    UpstreamContinuation {
        /// Catalog id of the upstream taking over the continuation.
        upstream_id: String,
        /// Model the continuation will use.
        model: String,
    },
}

impl StreamEvent {
    /// The committed output carried by this event, when any.
    ///
    /// Committed output is generated content the caller may already have shown
    /// or acted on (visible text, thinking, or a tool-call argument). Adapters
    /// accumulate it so a mid-stream failure can be classified as
    /// `VisibleStreamFailure` (replay-unsafe) instead of a generic transient
    /// error. Transport metadata (`MessageStart`, rate-limit headers) is
    /// deliberately excluded: a failure after metadata but before output can
    /// still safely fall through to another upstream.
    pub(crate) fn committed_output_text(&self) -> Option<&str> {
        match self {
            StreamEvent::TextDelta { text, .. }
            | StreamEvent::ThinkingDelta { thinking: text, .. }
            | StreamEvent::ReasoningDelta {
                reasoning: text, ..
            }
            | StreamEvent::InputJsonDelta {
                partial_json: text, ..
            } => (!text.is_empty()).then_some(text.as_str()),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// StreamBlockAccumulator
// ---------------------------------------------------------------------------

/// Partial content-block state accumulated while draining a `StreamEvent`
/// stream. Mirrors the streaming `StreamAccumulator` in `lib.rs`, but over the
/// provider-level [`StreamEvent`]/[`ContentBlock`] types.
enum PartialBlock {
    Text(String),
    Thinking {
        thinking_buf: String,
        signature_buf: String,
    },
    ToolUse {
        id: String,
        name: String,
        json_buf: String,
        /// Opaque provider signature (e.g. Gemini's `thoughtSignature`) captured
        /// on `ContentBlockStart`; echoed back on the finalized block (#311).
        thought_signature: Option<String>,
    },
    /// Any block that arrives fully-formed on `ContentBlockStart` and needs no
    /// delta accumulation (e.g. `RedactedThinking`, images).
    Passthrough(ContentBlock),
}

impl PartialBlock {
    fn empty_thinking() -> Self {
        PartialBlock::Thinking {
            thinking_buf: String::new(),
            signature_buf: String::new(),
        }
    }

    fn from_start(block: ContentBlock) -> Self {
        match block {
            ContentBlock::Text { text } => PartialBlock::Text(text),
            ContentBlock::Thinking {
                thinking,
                signature,
            } => PartialBlock::Thinking {
                thinking_buf: thinking,
                signature_buf: signature,
            },
            ContentBlock::ToolUse {
                id,
                name,
                thought_signature,
                ..
            } => PartialBlock::ToolUse {
                id,
                name,
                json_buf: String::new(),
                thought_signature,
            },
            other => PartialBlock::Passthrough(other),
        }
    }

    fn finish(self) -> ContentBlock {
        match self {
            PartialBlock::Text(text) => ContentBlock::Text { text },
            PartialBlock::Thinking {
                thinking_buf,
                signature_buf,
            } => ContentBlock::Thinking {
                thinking: thinking_buf,
                signature: signature_buf,
            },
            PartialBlock::ToolUse {
                id,
                name,
                json_buf,
                thought_signature,
            } => {
                let input =
                    serde_json::from_str(&json_buf).unwrap_or(Value::Object(Default::default()));
                ContentBlock::ToolUse {
                    id,
                    name,
                    input,
                    thought_signature,
                }
            }
            PartialBlock::Passthrough(block) => block,
        }
    }
}

/// Aggregates provider-level [`StreamEvent`] content-block events into ordered,
/// finalized [`ContentBlock`]s. Shared by the non-streaming `create_message`
/// aggregators (Anthropic, MiniMax, …) so that `ThinkingDelta` / `SignatureDelta`
/// / `ReasoningDelta` are captured into their block (rather than dropped) and
/// every block — text, thinking, tool_use, and anything else — keeps the stream
/// index it was emitted at. `finish()` is a single index-ordered pass, so the
/// model's interleave order (thinking-first / signed-thinking replay) survives.
/// See issue #217.
#[derive(Default)]
pub(crate) struct StreamBlockAccumulator {
    partials: std::collections::BTreeMap<usize, PartialBlock>,
}

impl StreamBlockAccumulator {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Feed one `StreamEvent`. Only content-block events mutate state; message
    /// lifecycle events (`MessageStart`, `MessageDelta`, `MessageStop`,
    /// `ContentBlockStop`, `Error`) are ignored so callers still handle those
    /// (id / model / usage / stop_reason) themselves.
    pub(crate) fn on_event(&mut self, event: &StreamEvent) {
        match event {
            StreamEvent::ContentBlockStart {
                index,
                content_block,
            } => {
                self.partials
                    .insert(*index, PartialBlock::from_start(content_block.clone()));
            }
            StreamEvent::TextDelta { index, text } => {
                if let Some(PartialBlock::Text(buf)) = self.partials.get_mut(index) {
                    buf.push_str(text);
                }
            }
            StreamEvent::ThinkingDelta { index, thinking } => {
                if let PartialBlock::Thinking { thinking_buf, .. } = self
                    .partials
                    .entry(*index)
                    .or_insert_with(PartialBlock::empty_thinking)
                {
                    thinking_buf.push_str(thinking);
                }
            }
            StreamEvent::ReasoningDelta { index, reasoning } => {
                // `ReasoningDelta` is an alias for thinking text used by some
                // providers; fold it into the same thinking block.
                if let PartialBlock::Thinking { thinking_buf, .. } = self
                    .partials
                    .entry(*index)
                    .or_insert_with(PartialBlock::empty_thinking)
                {
                    thinking_buf.push_str(reasoning);
                }
            }
            StreamEvent::SignatureDelta { index, signature } => {
                if let PartialBlock::Thinking { signature_buf, .. } = self
                    .partials
                    .entry(*index)
                    .or_insert_with(PartialBlock::empty_thinking)
                {
                    signature_buf.push_str(signature);
                }
            }
            StreamEvent::InputJsonDelta {
                index,
                partial_json,
            } => {
                if let Some(PartialBlock::ToolUse { json_buf, .. }) = self.partials.get_mut(index) {
                    json_buf.push_str(partial_json);
                }
            }
            _ => {}
        }
    }

    /// Consume the accumulator, producing finalized content blocks in the
    /// stream-index order the model emitted them.
    pub(crate) fn finish(self) -> Vec<ContentBlock> {
        self.partials
            .into_values()
            .map(PartialBlock::finish)
            .collect()
    }
}

// ---------------------------------------------------------------------------
// ProviderCapabilities
// ---------------------------------------------------------------------------

/// Describes the features supported by a particular provider/model combination.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderCapabilities {
    /// Provider supports streaming responses via SSE or websocket.
    pub streaming: bool,

    /// Provider supports function / tool calling.
    pub tool_calling: bool,

    /// Provider supports extended thinking / chain-of-thought tokens.
    pub thinking: bool,

    /// Provider accepts image inputs.
    pub image_input: bool,

    /// Provider accepts PDF document inputs.
    pub pdf_input: bool,

    /// Provider accepts audio inputs.
    pub audio_input: bool,

    /// Provider accepts video inputs.
    pub video_input: bool,

    /// Provider supports prompt caching.
    pub caching: bool,

    /// Provider supports JSON-schema-constrained structured output.
    pub structured_output: bool,

    /// How the provider expects the system prompt to be delivered.
    pub system_prompt_style: SystemPromptStyle,
}

/// Describes where/how a provider expects the system prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemPromptStyle {
    /// Delivered as a top-level `system` field in the request body (Anthropic style).
    TopLevel,
    /// Delivered as a `{"role": "system", "content": "…"}` message at index 0 (OpenAI style).
    SystemMessage,
    /// Delivered as a `system_instruction` field (Google Gemini style).
    SystemInstruction,
}

// ---------------------------------------------------------------------------
// ProviderStatus
// ---------------------------------------------------------------------------

/// The current health status of a provider endpoint.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "status")]
pub enum ProviderStatus {
    /// The provider is operating normally.
    Healthy,
    /// The provider is reachable but experiencing elevated errors or latency.
    Degraded { reason: String },
    /// The provider is unreachable or has been disabled.
    Unavailable { reason: String },
}

// ---------------------------------------------------------------------------
// AuthMethod
// ---------------------------------------------------------------------------

/// The authentication mechanism used to talk to a provider endpoint.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum AuthMethod {
    /// A static API key sent as an HTTP header.
    ApiKey { key: String, header: ApiKeyHeader },

    /// A bearer token sent in the `Authorization` header.
    Bearer { token: String },

    /// AWS Signature V4 credentials for Amazon Bedrock.
    AwsCredentials {
        #[serde(skip_serializing_if = "Option::is_none")]
        profile: Option<String>,
        region: String,
        /// Optional bearer token for cross-account or SSO scenarios.
        #[serde(skip_serializing_if = "Option::is_none")]
        bearer_token: Option<String>,
    },

    /// OAuth 2.0 access + refresh token pair.
    OAuth {
        access_token: String,
        refresh_token: String,
        /// Unix timestamp (seconds) when the access token expires.
        expires_at: u64,
    },

    /// No authentication required (e.g. local Ollama).
    None,
}

/// Which HTTP header carries the API key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiKeyHeader {
    /// `x-api-key: <key>` (Anthropic, …)
    XApiKey,
    /// `Authorization: Bearer <key>` (OpenAI, Groq, …)
    Authorization,
    /// A custom header name.
    Custom(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `committed_output_text` is the replay-safety signal every adapter uses
    /// to classify a mid-stream failure as `VisibleStreamFailure`. It must
    /// cover all content that a caller may already have shown or acted on, and
    /// exclude transport metadata that is safe to replay.
    #[test]
    fn committed_output_text_covers_content_and_excludes_metadata() {
        let content_cases: [StreamEvent; 4] = [
            StreamEvent::TextDelta {
                index: 0,
                text: "visible".into(),
            },
            StreamEvent::ThinkingDelta {
                index: 0,
                thinking: "thought".into(),
            },
            StreamEvent::ReasoningDelta {
                index: 0,
                reasoning: "reason".into(),
            },
            StreamEvent::InputJsonDelta {
                index: 1,
                partial_json: "{\"q\":1}".into(),
            },
        ];
        for event in &content_cases {
            assert!(
                event.committed_output_text().is_some(),
                "{event:?} must commit output"
            );
        }

        // Empty deltas and lifecycle/metadata events commit nothing.
        assert!(StreamEvent::TextDelta {
            index: 0,
            text: String::new(),
        }
        .committed_output_text()
        .is_none());
        assert!(StreamEvent::MessageStart {
            id: "m".into(),
            model: "m".into(),
            usage: UsageInfo::default(),
        }
        .committed_output_text()
        .is_none());
        assert!(StreamEvent::MessageStop.committed_output_text().is_none());
    }

    /// Regression test for issue #217. The non-streaming aggregators used by
    /// the Anthropic and MiniMax providers delegate to `StreamBlockAccumulator`.
    /// It must (a) fold `ThinkingDelta`/`SignatureDelta` into the thinking block
    /// rather than dropping them, and (b) preserve the model's interleave order
    /// (thinking-first), instead of appending non-text blocks last.
    #[test]
    fn stream_block_accumulator_keeps_thinking_signature_and_order() {
        let mut acc = StreamBlockAccumulator::new();

        // Block 0: a signed thinking block, streamed as thinking-then-signature.
        acc.on_event(&StreamEvent::ContentBlockStart {
            index: 0,
            content_block: ContentBlock::Thinking {
                thinking: String::new(),
                signature: String::new(),
            },
        });
        acc.on_event(&StreamEvent::ThinkingDelta {
            index: 0,
            thinking: "Let me ".into(),
        });
        acc.on_event(&StreamEvent::ThinkingDelta {
            index: 0,
            thinking: "reason.".into(),
        });
        acc.on_event(&StreamEvent::SignatureDelta {
            index: 0,
            signature: "sig-".into(),
        });
        acc.on_event(&StreamEvent::SignatureDelta {
            index: 0,
            signature: "abc123".into(),
        });
        acc.on_event(&StreamEvent::ContentBlockStop { index: 0 });

        // Block 1: visible text.
        acc.on_event(&StreamEvent::ContentBlockStart {
            index: 1,
            content_block: ContentBlock::Text {
                text: String::new(),
            },
        });
        acc.on_event(&StreamEvent::TextDelta {
            index: 1,
            text: "Hello world".into(),
        });
        acc.on_event(&StreamEvent::ContentBlockStop { index: 1 });

        // Block 2: a tool call, streamed as partial JSON.
        acc.on_event(&StreamEvent::ContentBlockStart {
            index: 2,
            content_block: ContentBlock::ToolUse {
                id: "tool_1".into(),
                name: "get_weather".into(),
                input: Value::Null,
                thought_signature: Some("sig-tool-xyz".into()),
            },
        });
        acc.on_event(&StreamEvent::InputJsonDelta {
            index: 2,
            partial_json: r#"{"city":"#.into(),
        });
        acc.on_event(&StreamEvent::InputJsonDelta {
            index: 2,
            partial_json: r#""Paris"}"#.into(),
        });
        acc.on_event(&StreamEvent::ContentBlockStop { index: 2 });

        let blocks = acc.finish();
        assert_eq!(blocks.len(), 3, "all three blocks survive");

        // Order preserved: thinking → text → tool_use. The old aggregator
        // appended non-text blocks last (usize::MAX), so thinking would have
        // landed *after* the text block.
        match &blocks[0] {
            ContentBlock::Thinking {
                thinking,
                signature,
            } => {
                assert_eq!(thinking, "Let me reason.", "thinking text captured");
                assert_eq!(signature, "sig-abc123", "signature preserved verbatim");
            }
            other => panic!("expected Thinking block first, got {other:?}"),
        }
        match &blocks[1] {
            ContentBlock::Text { text } => assert_eq!(text, "Hello world"),
            other => panic!("expected Text block second, got {other:?}"),
        }
        match &blocks[2] {
            ContentBlock::ToolUse {
                id,
                name,
                input,
                thought_signature,
            } => {
                assert_eq!(id, "tool_1");
                assert_eq!(name, "get_weather");
                assert_eq!(
                    input.get("city").and_then(Value::as_str),
                    Some("Paris"),
                    "tool_use JSON assembled from partial deltas"
                );
                assert_eq!(
                    thought_signature.as_deref(),
                    Some("sig-tool-xyz"),
                    "opaque tool-call signature survives stream assembly"
                );
            }
            other => panic!("expected ToolUse block third, got {other:?}"),
        }
    }

    /// The `ReasoningDelta` alias (used by some providers) must also land in the
    /// thinking block rather than being dropped.
    #[test]
    fn stream_block_accumulator_folds_reasoning_delta_into_thinking() {
        let mut acc = StreamBlockAccumulator::new();
        acc.on_event(&StreamEvent::ContentBlockStart {
            index: 0,
            content_block: ContentBlock::Thinking {
                thinking: String::new(),
                signature: String::new(),
            },
        });
        acc.on_event(&StreamEvent::ReasoningDelta {
            index: 0,
            reasoning: "scratch pad".into(),
        });
        acc.on_event(&StreamEvent::ContentBlockStop { index: 0 });

        let blocks = acc.finish();
        assert_eq!(blocks.len(), 1);
        match &blocks[0] {
            ContentBlock::Thinking { thinking, .. } => assert_eq!(thinking, "scratch pad"),
            other => panic!("expected Thinking block, got {other:?}"),
        }
    }

    #[test]
    fn workload_and_routing_hints_serde_contract() {
        assert_eq!(
            "planning".parse::<WorkloadHint>(),
            Ok(WorkloadHint::Planning)
        );
        assert_eq!(
            "  CODING ".parse::<WorkloadHint>(),
            Ok(WorkloadHint::Coding)
        );
        let err = "bogus".parse::<WorkloadHint>().expect_err("unknown hint");
        assert!(
            err.contains("planning"),
            "error lists accepted values: {err}"
        );

        assert_eq!(
            "no-training".parse::<PrivacyFilter>(),
            Ok(PrivacyFilter::NoTraining)
        );
        assert_eq!(
            "  NO-TRAINING ".parse::<PrivacyFilter>(),
            Ok(PrivacyFilter::NoTraining)
        );
        let err = "bogus"
            .parse::<PrivacyFilter>()
            .expect_err("unknown filter");
        assert!(
            err.contains("no-training"),
            "error names accepted value: {err}"
        );

        let hints = RoutingHints {
            session_id: Some("session-1".to_string()),
            workload: Some(WorkloadHint::Debug),
            privacy: Some(PrivacyFilter::NoTraining),
        };
        let value = serde_json::to_value(&hints).expect("hints serialize");
        assert_eq!(value["session_id"], "session-1");
        assert_eq!(value["workload"], "debug");
        assert_eq!(value["privacy"], "no-training");
        let back: RoutingHints = serde_json::from_value(value).expect("hints deserialize");
        assert_eq!(back, hints);
        assert!(RoutingHints::default().is_empty());
        assert!(!hints.is_empty());
    }
}
