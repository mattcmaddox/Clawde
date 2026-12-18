// providers/free/conformance.rs — capability conformance audit data.
//
// The audit asks each configured upstream model to prove the capabilities the
// catalog claims: chat, streaming, tool calling, and vision. A transport/auth/
// rate-limit failure is inconclusive and never quarantines a model; a typed
// model/request rejection (404/410/400 model error) is a capability failure and
// feeds the broken-model quarantine in the liveness store.

use clawde_core::types::{ContentBlock, ImageSource, Message, ToolDefinition};

use crate::provider_error::{ProviderError, RecoveryClass};
use crate::provider_types::ProviderRequest;

use super::{vision_model_for, FreeUpstream};

/// Capability surface checked by the conformance audit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConformanceCapability {
    Chat,
    Streaming,
    Tools,
    Vision,
}

impl ConformanceCapability {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Streaming => "streaming",
            Self::Tools => "tools",
            Self::Vision => "vision",
        }
    }
}

/// Outcome of one capability canary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConformanceVerdict {
    /// The capability answered as expected.
    Pass,
    /// The model/request rejected this capability (model-level failure).
    Fail(String),
    /// The request succeeded but the expected capability was not produced.
    Unsupported(String),
    /// Auth, quota, rate limit, transport, or timeout — not enough evidence.
    Inconclusive(String),
}

impl ConformanceVerdict {
    pub fn is_pass(&self) -> bool {
        matches!(self, Self::Pass)
    }

    pub fn is_fail(&self) -> bool {
        matches!(self, Self::Fail(_))
    }

    pub fn is_unsupported(&self) -> bool {
        matches!(self, Self::Unsupported(_))
    }

    pub fn is_inconclusive(&self) -> bool {
        matches!(self, Self::Inconclusive(_))
    }

    pub fn detail(&self) -> Option<&str> {
        match self {
            Self::Pass => None,
            Self::Fail(detail) | Self::Unsupported(detail) | Self::Inconclusive(detail) => {
                Some(detail)
            }
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail(_) => "fail",
            Self::Unsupported(_) => "unsupported",
            Self::Inconclusive(_) => "inconclusive",
        }
    }
}

/// One audited `(upstream, model, capability)` result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityConformance {
    pub upstream_id: String,
    pub model: String,
    pub capability: ConformanceCapability,
    pub verdict: ConformanceVerdict,
}

/// Complete capability conformance audit result.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConformanceAudit {
    pub results: Vec<CapabilityConformance>,
}

impl ConformanceAudit {
    /// Distinct `(upstream_id, model)` pairs that produced a model-level
    /// capability failure.
    pub fn failed_models(&self) -> Vec<(String, String)> {
        let mut models: Vec<(String, String)> = Vec::new();
        for result in &self.results {
            if !result.verdict.is_fail() {
                continue;
            }
            let key = (result.upstream_id.clone(), result.model.clone());
            if !models.contains(&key) {
                models.push(key);
            }
        }
        models
    }
}

/// One model row the audit probes, with the capabilities claimed for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConformanceTarget {
    pub model: String,
    pub capabilities: Vec<ConformanceCapability>,
}

/// Build the audit targets for an upstream: its effective/default model plus
/// fallback models, plus the separate vision-arm model when the catalog names
/// one. Tools are only claimed on tool-calling upstreams; vision is only
/// claimed on the model that actually accepts images.
pub fn audit_targets(
    upstream: &FreeUpstream,
    effective_model: Option<&str>,
) -> Vec<ConformanceTarget> {
    let primary = effective_model.unwrap_or(upstream.default_model);
    let mut models: Vec<String> = Vec::new();
    for model in std::iter::once(primary).chain(upstream.fallback_models.iter().copied()) {
        if !models.iter().any(|m| m == model) {
            models.push(model.to_string());
        }
    }
    let vision_model = upstream
        .supports_images()
        .then(|| vision_model_for(upstream.id).unwrap_or(primary).to_string());
    if let Some(vision) = &vision_model {
        if !models.iter().any(|m| m == vision) {
            models.push(vision.clone());
        }
    }

    models
        .into_iter()
        .map(|model| {
            let mut capabilities = vec![
                ConformanceCapability::Chat,
                ConformanceCapability::Streaming,
            ];
            if upstream.tool_calling {
                capabilities.push(ConformanceCapability::Tools);
            }
            if vision_model.as_deref() == Some(model.as_str()) {
                capabilities.push(ConformanceCapability::Vision);
            }
            ConformanceTarget {
                model,
                capabilities,
            }
        })
        .collect()
}

/// Stable tool name used by the tool-calling canary.
pub const CONFORMANCE_TOOL_NAME: &str = "clawde_conformance_ping";

/// Build the minimal request for one capability canary.
pub fn canary_request(model: &str, capability: ConformanceCapability) -> ProviderRequest {
    let mut tools = Vec::new();
    let messages = match capability {
        ConformanceCapability::Chat | ConformanceCapability::Streaming => {
            vec![Message::user("Reply with OK.")]
        }
        ConformanceCapability::Tools => {
            tools.push(ToolDefinition {
                name: CONFORMANCE_TOOL_NAME.to_string(),
                description: "Call this tool to prove tool calling works.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }),
            });
            vec![Message::user(
                "Call the clawde_conformance_ping tool with an empty object.",
            )]
        }
        ConformanceCapability::Vision => {
            let source = ImageSource {
                source_type: "base64".to_string(),
                media_type: Some("image/png".to_string()),
                // 1x1 transparent PNG.
                data: Some(
                    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="
                        .to_string(),
                ),
                url: None,
            };
            vec![Message::user_blocks(vec![
                ContentBlock::Text {
                    text: "What color is this pixel? Reply with OK.".to_string(),
                },
                ContentBlock::Image { source },
            ])]
        }
    };

    ProviderRequest {
        model: model.to_string(),
        messages,
        system_prompt: None,
        tools,
        max_tokens: 16,
        temperature: None,
        top_p: None,
        top_k: None,
        stop_sequences: Vec::new(),
        thinking: None,
        effort_level: None,
        provider_options: serde_json::json!({}),
        strict_route: false,
        routing_hints: Default::default(),
    }
}

/// Map a provider error from a canary to a conformance verdict.
///
/// Only model/request rejections count as broken capability evidence. Auth,
/// quota, rate limits, context overflow, content filters, stream failures, and
/// transport errors are inconclusive: they say nothing about whether the model
/// supports the capability.
pub fn verdict_for_error(err: &ProviderError) -> ConformanceVerdict {
    match err.recovery_class() {
        RecoveryClass::ModelUnavailable
        | RecoveryClass::UnsupportedCapability
        | RecoveryClass::MalformedRequest => ConformanceVerdict::Fail(err.to_string()),
        _ => ConformanceVerdict::Inconclusive(err.to_string()),
    }
}

/// Check a tool-bearing response for a native tool call to the canary tool.
pub fn tool_call_verdict(content: &[ContentBlock]) -> ConformanceVerdict {
    if content.iter().any(|block| {
        matches!(
            block,
            ContentBlock::ToolUse { name, .. } if name == CONFORMANCE_TOOL_NAME
        )
    }) {
        ConformanceVerdict::Pass
    } else {
        ConformanceVerdict::Unsupported(
            "model answered without calling the conformance tool".to_string(),
        )
    }
}

/// Convert a stream event error into a failure verdict.
pub fn stream_error_verdict(error_type: &str, message: &str) -> ConformanceVerdict {
    ConformanceVerdict::Fail(format!("{error_type}: {message}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::free::{catalog_entry, FREE_CATALOG};

    #[test]
    fn catalog_targets_cover_primary_fallbacks_and_vision_arm() {
        let nvidia = catalog_entry("nvidia").expect("nvidia entry");
        let targets = audit_targets(nvidia, None);
        assert!(targets.len() >= 2, "nvidia has a fallback model");
        assert_eq!(targets[0].model, nvidia.default_model);
        assert!(targets[0]
            .capabilities
            .contains(&ConformanceCapability::Chat));
        assert!(targets[0]
            .capabilities
            .contains(&ConformanceCapability::Streaming));
        assert!(targets[0]
            .capabilities
            .contains(&ConformanceCapability::Tools));
        assert!(targets
            .iter()
            .any(|t| t.capabilities.contains(&ConformanceCapability::Vision)));

        // A text-only upstream without a vision arm never gets a vision probe.
        let poolside = catalog_entry("poolside").expect("poolside entry");
        let targets = audit_targets(poolside, None);
        assert!(targets
            .iter()
            .all(|t| !t.capabilities.contains(&ConformanceCapability::Vision)));

        // Every catalog row produces at least chat + streaming claims.
        for upstream in FREE_CATALOG {
            let targets = audit_targets(upstream, None);
            assert!(!targets.is_empty(), "{} has targets", upstream.id);
            assert!(targets
                .iter()
                .all(|t| t.capabilities.contains(&ConformanceCapability::Chat)));
        }
    }

    #[test]
    fn canary_requests_carry_the_capability_shape() {
        let tools = canary_request("m", ConformanceCapability::Tools);
        assert_eq!(tools.tools.len(), 1);
        assert_eq!(tools.tools[0].name, CONFORMANCE_TOOL_NAME);
        let vision = canary_request("m", ConformanceCapability::Vision);
        assert!(vision.messages.iter().any(|m| match &m.content {
            clawde_core::types::MessageContent::Blocks(blocks) => blocks
                .iter()
                .any(|b| matches!(b, ContentBlock::Image { .. })),
            _ => false,
        }));
    }

    #[test]
    fn verdict_split_quarantines_rejections_not_rate_limits() {
        use clawde_core::provider_id::ProviderId;
        let provider = ProviderId::new("test");
        let bad_model = ProviderError::InvalidRequest {
            provider: provider.clone(),
            message: "model does not exist".into(),
        };
        assert!(verdict_for_error(&bad_model).is_fail());
        let transient = ProviderError::RateLimited {
            provider: provider.clone(),
            retry_after: None,
        };
        assert!(verdict_for_error(&transient).is_inconclusive());
        let auth = ProviderError::AuthFailed {
            provider,
            message: "bad key".into(),
        };
        assert!(verdict_for_error(&auth).is_inconclusive());
    }

    #[test]
    fn failed_models_lists_distinct_models_once() {
        let audit = ConformanceAudit {
            results: vec![
                CapabilityConformance {
                    upstream_id: "groq".into(),
                    model: "openai/gpt-oss-120b".into(),
                    capability: ConformanceCapability::Chat,
                    verdict: ConformanceVerdict::Fail("HTTP 400".into()),
                },
                CapabilityConformance {
                    upstream_id: "groq".into(),
                    model: "openai/gpt-oss-120b".into(),
                    capability: ConformanceCapability::Tools,
                    verdict: ConformanceVerdict::Fail("HTTP 400".into()),
                },
                CapabilityConformance {
                    upstream_id: "zai".into(),
                    model: "glm-4.7-flash".into(),
                    capability: ConformanceCapability::Chat,
                    verdict: ConformanceVerdict::Pass,
                },
                CapabilityConformance {
                    upstream_id: "zai".into(),
                    model: "glm-4.7-flash".into(),
                    capability: ConformanceCapability::Vision,
                    verdict: ConformanceVerdict::Unsupported("text only".into()),
                },
            ],
        };
        assert_eq!(
            audit.failed_models(),
            vec![("groq".to_string(), "openai/gpt-oss-120b".to_string())]
        );
    }

    #[test]
    fn tool_check_requires_the_named_native_call() {
        let pass = tool_call_verdict(&[ContentBlock::ToolUse {
            id: "call_1".into(),
            name: CONFORMANCE_TOOL_NAME.into(),
            input: serde_json::json!({}),
            thought_signature: None,
        }]);
        assert!(pass.is_pass());
        let unsupported = tool_call_verdict(&[ContentBlock::Text {
            text: "I would call the tool".into(),
        }]);
        assert!(unsupported.is_unsupported());
    }
}
