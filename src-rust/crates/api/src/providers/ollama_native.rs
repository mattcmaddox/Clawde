// providers/ollama_native.rs — Native `/api/chat` transport for Ollama.
//
// Clawde's Ollama chat traffic runs over Ollama's native chat endpoint,
// not the OpenAI-compatible `/v1` shim. Rationale (verified against
// Ollama 0.33, 2026-09): `/v1/chat/completions` silently ignores nested
// `options.*` — a 3600-token prompt with `options.num_ctx=512` evaluated
// all 3629 tokens — while `/api/chat` honors every option (`num_ctx`,
// `num_predict`, sampling controls, top-level `keep_alive`). This makes
// the options the `/ollama` screen exposes real instead of stored-only.
//
// Everything that is NOT chat shaping is delegated to the existing
// OpenAI-compat provider (`inner`): native model discovery (`/api/tags`
// + `/api/show` with coder-first sort), health (`/api/tags`), error
// mapping, capabilities, and the transient-404 model-pull recovery
// semantics. This module owns the chat wire format plus capability-aware
// per-model answers (tools/vision from the cached `/api/show` report) and
// top-level `think` request control.
//
// Remote-only invariant (spec §Never-local rule): the host comes from
// the same `resolve_ollama_host` path the compat factory uses, which
// rejects loopback unconditionally. A provider whose host does not
// resolve fails closed against an unroutable address.

use crate::provider::{LlmProvider, ModelInfo};
use crate::provider_error::ProviderError;
use crate::provider_types::{
    ProviderCapabilities, ProviderRequest, ProviderResponse, ProviderStatus, StopReason,
    StreamEvent,
};
use crate::providers::openai::OpenAiProvider;
use crate::providers::openai_compat::OpenAiCompatProvider;
use async_stream::stream;
use async_trait::async_trait;
use clawde_core::provider_id::ProviderId;
use clawde_core::types::{ContentBlock, UsageInfo};
use futures::Stream;
use serde_json::{json, Value};
use std::pin::Pin;

pub struct OllamaNativeProvider {
    id: ProviderId,
    native_base: String,
    inner: OpenAiCompatProvider,
    http_client: reqwest::Client,
}

impl OllamaNativeProvider {
    /// Wrap a configured compat provider. The native base URL is the
    /// compat provider's configured Ollama host (scheme + host + port,
    /// no `/v1` suffix). Panics in tests only; production construction
    /// always goes through [`ollama_native()`].
    pub fn new(inner: OpenAiCompatProvider, native_base: String) -> Self {
        let http_client = reqwest::Client::builder()
            .timeout(crate::request_timeout())
            .build()
            .expect("failed to build reqwest client");
        Self {
            id: inner.id().clone(),
            native_base: native_base.trim_end_matches('/').to_string(),
            inner,
            http_client,
        }
    }

    /// Build from settings, mirroring the compat factory's host
    /// resolution and fail-closed behavior. Returns `None` when no valid
    /// remote Ollama host is configured.
    pub fn from_settings() -> Option<Self> {
        ollama_native()
    }

    fn chat_url(&self) -> String {
        format!("{}/api/chat", self.native_base)
    }

    /// Shape the `/api/chat` request body from a normalized request.
    ///
    /// Message conversion reuses the OpenAI wire mapping (same roles,
    /// tool_calls, and `role: tool` result messages — `/api/chat` accepts
    /// that shape) with two native adjustments applied afterwards:
    /// `tool_call_id` → `tool_name`, and `keep_alive` lifted to a
    /// top-level field.
    fn build_body(&self, request: &ProviderRequest, stream: bool) -> Value {
        let mut messages = OpenAiProvider::to_openai_messages_pub(
            &request.messages,
            request.system_prompt.as_ref(),
        );
        // Map historical tool-call ids back to their function names. The
        // native API keys tool results by `tool_name`, not the OpenAI call id,
        // so forwarding the id there sends a name Ollama does not know.
        // Build the map in message order: Ollama omits tool-call ids, so
        // Clawde's fallback ids restart at `ollama_tool_0` each response. A
        // pre-scan of the whole history let a later turn overwrite the name
        // for an earlier result with the same fallback id.
        let mut tool_names: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        // Native `/api/chat` adjustments applied to the OpenAI-shaped
        // messages:
        // 1. Tool results are keyed by tool NAME, not the OpenAI call id.
        // 2. Assistant `tool_calls[].function.arguments` must be a JSON
        //    OBJECT, not OpenAI's string-encoded JSON — the string form
        //    makes Ollama reject the whole request with "can't find
        //    closing '}' symbol" (verified live against 0.33).
        // 3. Image parts move from OpenAI's `image_url` content array into
        //    the native `images` base64 array on a plain-text content string.
        for msg in messages.iter_mut() {
            match msg.get("role").and_then(Value::as_str) {
                Some("tool") => {
                    if let Some(obj) = msg.as_object_mut() {
                        let id = obj
                            .remove("tool_call_id")
                            .and_then(|value| value.as_str().map(str::to_string));
                        let tool_name = id
                            .as_deref()
                            .and_then(|id| tool_names.get(id))
                            .cloned()
                            .or(id);
                        if let Some(name) = tool_name {
                            obj.insert("tool_name".to_string(), Value::String(name));
                        }
                    }
                }
                Some("assistant") => {
                    if let Some(calls) = msg.get_mut("tool_calls").and_then(Value::as_array_mut) {
                        for call in calls {
                            let id = call.get("id").and_then(Value::as_str).map(str::to_string);
                            let name = call
                                .get("function")
                                .and_then(|function| function.get("name"))
                                .and_then(Value::as_str)
                                .map(str::to_string);
                            if let (Some(id), Some(name)) = (id, name) {
                                tool_names.insert(id, name);
                            }
                            if let Some(args) = call
                                .get_mut("function")
                                .and_then(|f| f.get_mut("arguments"))
                            {
                                if let Some(s) = args.as_str() {
                                    *args = serde_json::from_str(s)
                                        .unwrap_or(Value::Object(Default::default()));
                                }
                            }
                        }
                    }
                }
                Some("user") => normalize_native_user_content(msg),
                _ => {}
            }
        }

        // Canonical persisted options → native `options` entries. Explicit
        // persisted options win over request defaults (the user's sampling
        // and num_predict settings must reach the model unchanged); request
        // fields fill in only when the matching option is not persisted.
        let mut options = serde_json::Map::new();
        if let Some(opts) = request.provider_options.as_object() {
            for (key, value) in opts {
                if key == "keep_alive" || key == "think" {
                    continue; // top-level, applied below
                }
                options.insert(key.clone(), value.clone());
            }
        }
        if let Some(t) = request.temperature {
            options
                .entry("temperature".to_string())
                .or_insert_with(|| json!(t));
        }
        if let Some(p) = request.top_p {
            options
                .entry("top_p".to_string())
                .or_insert_with(|| json!(p));
        }
        if !request.stop_sequences.is_empty() {
            options
                .entry("stop".to_string())
                .or_insert_with(|| json!(request.stop_sequences));
        }
        if request.max_tokens > 0 {
            options
                .entry("num_predict".to_string())
                .or_insert_with(|| json!(request.max_tokens));
        }

        let mut body = json!({
            "model": request.model,
            "messages": messages,
            "stream": stream,
        });
        if !options.is_empty() {
            body["options"] = Value::Object(options);
        }
        if let Some(keep_alive) = request
            .provider_options
            .get("keep_alive")
            .filter(|v| !v.is_null())
        {
            body["keep_alive"] = keep_alive.clone();
        }
        if let Some(think) = request
            .provider_options
            .get("think")
            .filter(|v| !v.is_null())
        {
            body["think"] = think.clone();
        }
        if !request.tools.is_empty() {
            body["tools"] = json!(OpenAiProvider::to_openai_tools_pub(&request.tools));
        }
        body
    }

    async fn post_chat(&self, body: &Value) -> Result<reqwest::Response, ProviderError> {
        self.http_client
            .post(self.chat_url())
            .json(body)
            .send()
            .await
            .map_err(|error| {
                let message = if error.is_connect() {
                    format!(
                        "Cannot connect to Ollama at {}: {error}. Check that Ollama is running on the GPU host and that the host in /ollama is correct.",
                        self.native_base
                    )
                } else if error.is_timeout() {
                    format!(
                        "Ollama at {} did not answer in time: {error}. The model may still be loading; retry when it is ready.",
                        self.native_base
                    )
                } else {
                    format!("HTTP request failed: {error}")
                };
                ProviderError::Other {
                    provider: self.id.clone(),
                    message,
                    status: None,
                    body: None,
                }
            })
    }

    /// Whether `/api/tags` currently advertises the requested model.
    async fn model_advertised(&self, model: &str) -> bool {
        let url = format!("{}/api/tags", self.native_base);
        let Ok(response) = self
            .http_client
            .get(&url)
            .timeout(std::time::Duration::from_secs(5))
            .send()
            .await
        else {
            return false;
        };
        if !response.status().is_success() {
            return false;
        }
        let Ok(tags) = response.json::<Value>().await else {
            return false;
        };
        let latest = format!("{model}:latest");
        tags.get("models")
            .and_then(Value::as_array)
            .is_some_and(|models| {
                models.iter().any(|entry| {
                    let Some(name) = entry.get("name").and_then(Value::as_str) else {
                        return false;
                    };
                    name == model || (!model.contains(':') && name == latest)
                })
            })
    }

    /// Send one `/api/chat` request, retrying once after a short pause when
    /// Ollama answers 404 for a model its `/api/tags` still advertises (it can
    /// briefly 404 while a runner is being created or the daemon is settling).
    async fn send_chat(
        &self,
        model: &str,
        body: &Value,
    ) -> Result<reqwest::Response, ProviderError> {
        let response = self.post_chat(body).await?;
        let status = response.status().as_u16();
        if (200..300).contains(&(status as usize)) {
            return Ok(response);
        }
        let retryable = status == 404 && self.model_advertised(model).await;
        let text = response.text().await.unwrap_or_default();
        if retryable {
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            let retry = self.post_chat(body).await?;
            let retry_status = retry.status().as_u16();
            if (200..300).contains(&(retry_status as usize)) {
                return Ok(retry);
            }
            let retry_text = retry.text().await.unwrap_or_default();
            return Err(self.map_chat_http_error(retry_status, &retry_text, model));
        }
        Err(self.map_chat_http_error(status, &text, model))
    }

    /// Map a `/api/chat` HTTP error, naming the requested model on a 404.
    /// The generic parser has no model context and reports "unknown".
    fn map_chat_http_error(&self, status: u16, body: &str, model: &str) -> ProviderError {
        if status == 404 {
            return ProviderError::ModelNotFound {
                provider: self.id.clone(),
                model: model.to_string(),
                suggestions: Vec::new(),
            };
        }
        self.inner.map_http_error(status, body)
    }

    async fn dispatch(
        &self,
        request: &ProviderRequest,
    ) -> Result<reqwest::Response, ProviderError> {
        let body = self.build_body(request, false);
        self.send_chat(&request.model, &body).await
    }

    fn parse_response(&self, body: &Value) -> Result<ProviderResponse, ProviderError> {
        let message = body.get("message").cloned().unwrap_or(Value::Null);
        let mut content: Vec<ContentBlock> = Vec::new();
        let mut has_thinking = false;
        let mut has_visible = false;
        if let Some(thinking) = message.get("thinking").and_then(Value::as_str) {
            if !thinking.is_empty() {
                has_thinking = true;
                content.push(ContentBlock::Thinking {
                    thinking: thinking.to_string(),
                    signature: String::new(),
                });
            }
        }
        if let Some(text) = message.get("content").and_then(Value::as_str) {
            if !text.is_empty() {
                has_visible = true;
                content.push(ContentBlock::Text {
                    text: text.to_string(),
                });
            }
        }
        if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
            for (idx, call) in calls.iter().enumerate() {
                has_visible = true;
                let function = call.get("function").cloned().unwrap_or(Value::Null);
                let name = crate::tool_name::sanitize_tool_name(
                    function
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                );
                let raw_args = function.get("arguments").cloned().unwrap_or(Value::Null);
                let input = match raw_args {
                    Value::String(s) => {
                        serde_json::from_str(&s).unwrap_or(Value::Object(Default::default()))
                    }
                    other => other,
                };
                content.push(ContentBlock::ToolUse {
                    id: call
                        .get("id")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .unwrap_or_else(|| {
                            format!(
                                "ollama_tool_{}",
                                body.get("created_at")
                                    .and_then(Value::as_str)
                                    .unwrap_or("0")
                            ) + &idx.to_string()
                        }),
                    name,
                    input,
                    thought_signature: None,
                });
            }
        }

        let done_reason = body
            .get("done_reason")
            .and_then(Value::as_str)
            .unwrap_or("stop");
        let stop_reason = match done_reason {
            "stop" => StopReason::EndTurn,
            "length" => StopReason::MaxTokens,
            "load" => StopReason::Other("load".to_string()),
            other => StopReason::Other(other.to_string()),
        };

        let output_tokens = body.get("eval_count").and_then(Value::as_u64).unwrap_or(0);
        let mut usage = UsageInfo {
            input_tokens: body
                .get("prompt_eval_count")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            output_tokens,
            ..Default::default()
        };
        // Ollama counts thinking in eval_count and reports no separate
        // reasoning count. When the turn is thinking-only, the whole output
        // was reasoning — report it so the thinking-failure classifier and
        // last-response diagnostics see the real budget use.
        if has_thinking && !has_visible {
            usage.reasoning_tokens = output_tokens;
        }

        Ok(ProviderResponse {
            id: String::new(),
            content,
            stop_reason,
            usage,
            model: body
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            rate_limit: None,
        })
    }
}

/// Convert an OpenAI-shaped user content array into Ollama's native message
/// shape: text joined into `content`, and each `data:...;base64,...` image URL
/// moved into the `images` array as raw base64. `/api/chat` does not read the
/// OpenAI `image_url` content parts; it only loads base64 from `images`.
fn normalize_native_user_content(msg: &mut Value) {
    let Some(parts) = msg.get("content").and_then(Value::as_array) else {
        return;
    };
    let mut texts: Vec<String> = Vec::new();
    let mut images: Vec<String> = Vec::new();
    for part in parts {
        match part.get("type").and_then(Value::as_str) {
            Some("text") => {
                if let Some(text) = part.get("text").and_then(Value::as_str) {
                    texts.push(text.to_string());
                }
            }
            Some("image_url") => {
                let url = part
                    .get("image_url")
                    .and_then(|image| image.get("url"))
                    .and_then(Value::as_str);
                let base64 = url
                    .and_then(|url| url.strip_prefix("data:"))
                    .and_then(|rest| rest.split_once(";base64,"))
                    .map(|(_, data)| data)
                    .filter(|data| !data.is_empty());
                if let Some(data) = base64 {
                    images.push(data.to_string());
                }
            }
            _ => {}
        }
    }
    if let Some(obj) = msg.as_object_mut() {
        obj.insert("content".to_string(), Value::String(texts.join("\n")));
        if !images.is_empty() {
            obj.insert("images".to_string(), json!(images));
        }
    }
}

/// Construct the native-transport provider from settings. Fails closed
/// (returns `None`) when no valid remote host is configured — identical
/// policy to the compat `ollama()` factory.
pub fn ollama_native() -> Option<OllamaNativeProvider> {
    let native_host = clawde_core::config::resolve_ollama_host()?;
    let inner = crate::providers::openai_compat_providers::ollama();
    Some(OllamaNativeProvider::new(inner, native_host))
}

#[async_trait]
impl LlmProvider for OllamaNativeProvider {
    fn id(&self) -> &ProviderId {
        &self.id
    }

    fn name(&self) -> &str {
        self.inner.name()
    }

    async fn create_message(
        &self,
        request: ProviderRequest,
    ) -> Result<ProviderResponse, ProviderError> {
        let resp = self.dispatch(&request).await?;
        let body: Value = resp.json().await.map_err(|e| ProviderError::Other {
            provider: self.id.clone(),
            message: format!("Failed to parse /api/chat response: {}", e),
            status: None,
            body: None,
        })?;
        self.parse_response(&body)
    }

    async fn create_message_stream(
        &self,
        request: ProviderRequest,
    ) -> Result<Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send>>, ProviderError>
    {
        let body = self.build_body(&request, true);
        let resp = self.send_chat(&request.model, &body).await?;

        let provider_id = self.id.clone();
        let s = stream! {
            let model = request.model.clone();
            yield Ok(StreamEvent::MessageStart {
                id: String::new(),
                model: model.clone(),
                usage: UsageInfo::default(),
            });

            let mut block_index: usize = 0;
            let mut text_block_open = false;
            let mut thinking_block_open = false;
            let mut tool_ids: Vec<String> = Vec::new();
            let mut partial = String::new();
            let mut saw_thinking = false;
            let mut saw_visible = false;
            let mut stop_reason: Option<StopReason> = None;
            let mut final_usage = UsageInfo::default();

            let mut byte_stream = resp.bytes_stream();
            let mut line_buf: Vec<u8> = Vec::new();
            'outer: while let Some(chunk) = futures::StreamExt::next(&mut byte_stream).await {
                let chunk = match chunk {
                    Ok(c) => c,
                    Err(e) => {
                        let classified = if partial.is_empty() {
                            ProviderError::StreamError {
                                provider: provider_id.clone(),
                                message: format!("connection dropped before any content: {e}"),
                                partial_response: None,
                            }
                        } else {
                            ProviderError::StreamError {
                                provider: provider_id.clone(),
                                message: format!("connection dropped mid-stream: {e}"),
                                partial_response: Some(partial.clone()),
                            }
                        };
                        yield Err(classified);
                        break 'outer;
                    }
                };
                line_buf.extend_from_slice(&chunk);
                while let Some(pos) = line_buf.iter().position(|&b| b == b'\n') {
                    let line: Vec<u8> = line_buf.drain(..=pos).collect();
                    let line = String::from_utf8_lossy(&line[..line.len() - 1]);
                    let line = line.trim();
                    if line.is_empty() {
                        continue;
                    }
                    let msg: Value = match serde_json::from_str(line) {
                        Ok(v) => v,
                        Err(_) => continue,
                    };

                    if let Some(err) = msg.get("error").and_then(Value::as_str) {
                        let classified = if partial.is_empty() {
                            ProviderError::StreamError {
                                provider: provider_id.clone(),
                                message: err.to_string(),
                                partial_response: None,
                            }
                        } else {
                            ProviderError::StreamError {
                                provider: provider_id.clone(),
                                message: err.to_string(),
                                partial_response: Some(partial.clone()),
                            }
                        };
                        yield Err(classified);
                        break 'outer;
                    }

                    let message_obj = msg.get("message").cloned().unwrap_or(Value::Null);

                    if let Some(thinking) = message_obj.get("thinking").and_then(Value::as_str) {
                        if !thinking.is_empty() {
                            saw_thinking = true;
                            if !thinking_block_open {
                                yield Ok(StreamEvent::ContentBlockStart {
                                    index: block_index,
                                    content_block: ContentBlock::Thinking {
                                        thinking: String::new(),
                                        signature: String::new(),
                                    },
                                });
                                thinking_block_open = true;
                            }
                            yield Ok(StreamEvent::ThinkingDelta {
                                index: block_index,
                                thinking: thinking.to_string(),
                            });
                        }
                    }

                    if let Some(text) = message_obj.get("content").and_then(Value::as_str) {
                        if !text.is_empty() {
                            saw_visible = true;
                            if thinking_block_open {
                                yield Ok(StreamEvent::ContentBlockStop { index: block_index });
                                block_index += 1;
                                thinking_block_open = false;
                            }
                            if !text_block_open {
                                yield Ok(StreamEvent::ContentBlockStart {
                                    index: block_index,
                                    content_block: ContentBlock::Text {
                                        text: String::new(),
                                    },
                                });
                                text_block_open = true;
                            }
                            partial.push_str(text);
                            yield Ok(StreamEvent::TextDelta {
                                index: block_index,
                                text: text.to_string(),
                            });
                        }
                    }

                    if let Some(calls) = message_obj.get("tool_calls").and_then(Value::as_array) {
                        // A thinking block must be closed and advanced past
                        // before emitting tool blocks — qwen3's shape is
                        // thinking deltas -> empty content -> tool_calls, and
                        // reusing the thinking block's index for the ToolUse
                        // start made the consumer's per-index registration drop
                        // the tool call entirely (silent end_turn with no
                        // executed tools).
                        if thinking_block_open {
                            yield Ok(StreamEvent::ContentBlockStop { index: block_index });
                            block_index += 1;
                            thinking_block_open = false;
                        }
                        if text_block_open {
                            yield Ok(StreamEvent::ContentBlockStop { index: block_index });
                            block_index += 1;
                            text_block_open = false;
                        }
                        for call in calls {
                            saw_visible = true;
                            let function = call.get("function").cloned().unwrap_or(Value::Null);
                            let name = crate::tool_name::sanitize_tool_name(
                                function
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default(),
                            );
                            let raw_args = function.get("arguments").cloned().unwrap_or(Value::Null);
                            let args_json = match raw_args {
                                Value::String(s) => s,
                                other => other.to_string(),
                            };
                            let id = call
                                .get("id")
                                .and_then(Value::as_str)
                                .map(str::to_string)
                                .unwrap_or_else(|| format!("ollama_tool_{}", tool_ids.len()));
                            tool_ids.push(id.clone());
                            yield Ok(StreamEvent::ContentBlockStart {
                                index: block_index,
                                content_block: ContentBlock::ToolUse {
                                    id: id.clone(),
                                    name,
                                    input: Value::Null,
                                    thought_signature: None,
                                },
                            });
                            yield Ok(StreamEvent::InputJsonDelta {
                                index: block_index,
                                partial_json: args_json,
                            });
                            yield Ok(StreamEvent::ContentBlockStop { index: block_index });
                            block_index += 1;
                        }
                    }

                    if msg.get("done").and_then(Value::as_bool).unwrap_or(false) {
                        if thinking_block_open || text_block_open {
                            yield Ok(StreamEvent::ContentBlockStop { index: block_index });
                        }
                        stop_reason = Some(match msg.get("done_reason").and_then(Value::as_str) {
                            Some("stop") | None => StopReason::EndTurn,
                            Some("length") => StopReason::MaxTokens,
                            Some(other) => StopReason::Other(other.to_string()),
                        });
                        let output_tokens = msg
                            .get("eval_count")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        final_usage = UsageInfo {
                            input_tokens: msg
                                .get("prompt_eval_count")
                                .and_then(Value::as_u64)
                                .unwrap_or(0),
                            output_tokens,
                            reasoning_tokens: if saw_thinking && !saw_visible {
                                output_tokens
                            } else {
                                0
                            },
                            ..Default::default()
                        };
                    }
                }
            }

            if let Some(stop_reason) = stop_reason {
                yield Ok(StreamEvent::MessageDelta {
                    stop_reason: Some(stop_reason),
                    usage: Some(final_usage),
                });
                yield Ok(StreamEvent::MessageStop);
            }
        };
        Ok(Box::pin(s))
    }

    async fn discover_models(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        self.inner.discover_models().await
    }

    async fn health_check(&self) -> Result<ProviderStatus, ProviderError> {
        self.inner.health_check().await
    }

    fn capabilities(&self) -> ProviderCapabilities {
        self.inner.capabilities()
    }

    fn map_http_error(&self, status: u16, body: &str) -> ProviderError {
        self.inner.map_http_error(status, body)
    }

    fn max_tokens_cap_for(&self, model: &str) -> Option<u32> {
        self.inner.max_tokens_cap_for(model)
    }

    fn tool_calling_for(&self, model: &str) -> Option<bool> {
        clawde_core::config::cached_ollama_model_defaults(&self.native_base, model)
            .filter(|defaults| !defaults.capabilities.is_empty())
            .map(|defaults| defaults.supports("tools"))
            .or_else(|| self.inner.tool_calling_for(model))
    }

    fn image_input_for(&self, model: &str) -> Option<bool> {
        // `/api/show` is the only per-tag authority for Ollama images. A tag
        // with no reported capabilities (unprobed or older server) is
        // text-only unless a modelOverrides entry opts in explicitly.
        Some(
            clawde_core::config::cached_ollama_model_defaults(&self.native_base, model)
                .is_some_and(|defaults| defaults.supports("vision")),
        )
    }
}
