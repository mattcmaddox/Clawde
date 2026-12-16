// Single-shot (non-agentic) query: one API call, no tool loop.
//
// Extracted from lib.rs (issue #232). Behavior-preserving move.

use crate::*;

/// Run a single (non-agentic) query – no tool loop, just one API call.
#[allow(dead_code)]
pub async fn run_single_query(
    client: &clawde_api::AnthropicClient,
    messages: Vec<Message>,
    config: &QueryConfig,
) -> Result<Message, ClaudeError> {
    let api_messages: Vec<ApiMessage> = messages.iter().map(ApiMessage::from).collect();
    let system = build_system_prompt(config);
    let sampling = clawde_api::sampling_for_model(&config.model);

    let mut builder = CreateMessageRequest::builder(&config.model, config.max_tokens)
        .messages(api_messages)
        .system(clawde_api::anthropic_system_prompt_for(&system));
    if let Some(t) = sampling.temperature {
        builder = builder.temperature(t as f32);
    }
    if let Some(p) = sampling.top_p {
        builder = builder.top_p(p as f32);
    }
    if let Some(k) = sampling.top_k {
        builder = builder.top_k(k);
    }
    let request = builder.build();

    let handler: Arc<dyn StreamHandler> = Arc::new(clawde_api::streaming::NullStreamHandler);

    let mut rx = client.create_message_stream(request, handler).await?;
    let mut acc = StreamAccumulator::new();

    while let Some(evt) = rx.recv().await {
        acc.on_event(&evt);
        if matches!(evt, AnthropicStreamEvent::MessageStop) {
            break;
        }
    }

    let (msg, _usage, _stop) = acc.finish();
    Ok(msg)
}
