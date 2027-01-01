//! Anthropic Messages API, with prompt caching on the system prompt and tool definitions.

use std::collections::{HashMap, VecDeque};

use reqwest::header::{ACCEPT, HeaderMap, HeaderName, HeaderValue};
use serde_json::{Value, json};

use crate::http::{Decoder, Http};
use crate::sse::SseEvent;
use crate::{
    ChatRequest, ContentBlock, EventStream, FinishReason, LlmProvider, ProviderError, Role,
    StreamEvent, Usage,
};

const API_VERSION: &str = "2023-06-01";
const VERTEX_VERSION: &str = "vertex-2023-10-16";

#[derive(Debug)]
pub struct AnthropicProvider {
    name: String,
    base_url: String,
    /// On Google Cloud, where the model is in the address and the API version in the body.
    vertex: bool,
    http: Http,
}

impl AnthropicProvider {
    pub(crate) fn new(name: &str, base_url: String, http: Http) -> Self {
        Self {
            name: name.to_owned(),
            base_url,
            vertex: false,
            http,
        }
    }

    /// Claude on Vertex AI. `base_url` ends in `/projects/<project>/locations/<location>`.
    pub(crate) fn vertex(name: &str, base_url: String, http: Http) -> Self {
        Self {
            vertex: true,
            ..Self::new(name, base_url, http)
        }
    }

    /// The address and body of `request`.
    fn call(&self, request: &ChatRequest) -> Result<(String, Value), ProviderError> {
        let mut body = request_body(request);
        if !self.vertex {
            return Ok((format!("{}/v1/messages", self.base_url), body));
        }
        let model = &request.model;
        // It becomes part of the address, so nothing that could lead elsewhere.
        if model.is_empty()
            || !model
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.@".contains(&b))
            || model.starts_with('.')
        {
            return Err(ProviderError::Config(format!(
                "providers.{}: {model:?} isn't a Vertex model id, such as claude-opus-5-5",
                self.name
            )));
        }
        if let Some(body) = body.as_object_mut() {
            body.remove("model");
            body.insert("anthropic_version".into(), VERTEX_VERSION.into());
        }
        let url = format!(
            "{}/publishers/anthropic/models/{model}:streamRawPredict",
            self.base_url
        );
        Ok((url, body))
    }
}

impl LlmProvider for AnthropicProvider {
    fn name(&self) -> &str {
        &self.name
    }

    fn stream(&self, request: ChatRequest) -> EventStream {
        let (url, body) = match self.call(&request) {
            Ok(call) => call,
            Err(err) => return Box::pin(futures_util::stream::iter([Err(err)])),
        };
        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));
        if !self.vertex {
            headers.insert(
                HeaderName::from_static("anthropic-version"),
                HeaderValue::from_static(API_VERSION),
            );
        }
        self.http
            .stream(url, headers, body, AnthropicDecoder::default())
    }
}

pub(crate) fn request_body(req: &ChatRequest) -> Value {
    let mut messages: Vec<Value> = req
        .messages
        .iter()
        .map(|m| {
            let mut content: Vec<Value> = m
                .content
                .iter()
                .filter_map(|b| match b {
                    // The API rejects empty and whitespace-only text blocks.
                    ContentBlock::Text { text } if text.trim().is_empty() => None,
                    ContentBlock::Text { text } => Some(json!({"type": "text", "text": text})),
                    ContentBlock::ToolUse { id, name, input } => {
                        // `input` must be an object. Arguments that didn't parse are kept as a string so the tool
                        // can report the error; wrap them, or every later request in the session is rejected.
                        let input = if input.is_object() {
                            input.clone()
                        } else {
                            json!({ "_raw": input })
                        };
                        Some(json!({"type": "tool_use", "id": id, "name": name, "input": input}))
                    }
                    ContentBlock::ToolResult { tool_use_id, content, is_error } => Some(json!({
                        "type": "tool_result", "tool_use_id": tool_use_id, "content": content, "is_error": is_error,
                    })),
                    ContentBlock::Image { media_type, data } => Some(json!({
                        "type": "image", "source": {"type": "base64", "media_type": media_type, "data": data},
                    })),
                    // Unchanged, empty text included: the signature is what carries the reasoning.
                    ContentBlock::Thinking { thinking, signature } if m.role == Role::Assistant => Some(
                        json!({"type": "thinking", "thinking": thinking, "signature": signature}),
                    ),
                    ContentBlock::RedactedThinking { data } if m.role == Role::Assistant => {
                        Some(json!({"type": "redacted_thinking", "data": data}))
                    }
                    ContentBlock::Thinking { .. }
                    | ContentBlock::RedactedThinking { .. }
                    | ContentBlock::Reasoning { .. }
                    | ContentBlock::ChatFields(_) => None,
                })
                .collect();
            // Anthropic rejects a message whose `content` array is empty.
            if content.is_empty() {
                content.push(json!({"type": "text", "text": "."}));
            }
            let role = match m.role {
                Role::User => "user",
                Role::Assistant => "assistant",
            };
            json!({"role": role, "content": content})
        })
        .collect();
    let cache = json!({"type": "ephemeral"});
    // Put a prompt-cache breakpoint on the penultimate user turn so multi-turn prefixes stay cached.
    let mut user_indices = messages
        .iter()
        .enumerate()
        .filter_map(|(i, m)| (m.get("role").and_then(Value::as_str) == Some("user")).then_some(i))
        .rev();
    if let (Some(_last), Some(penultimate)) = (user_indices.next(), user_indices.next())
        && let Some(block) = messages[penultimate]
            .get_mut("content")
            .and_then(Value::as_array_mut)
            .and_then(|c| c.last_mut())
            .and_then(Value::as_object_mut)
    {
        block.insert("cache_control".into(), cache.clone());
    }
    let mut body = json!({
        "model": req.model,
        "max_tokens": req.max_output_tokens,
        "stream": true,
        "messages": messages,
    });
    if !req.system.trim().is_empty() {
        body["system"] = json!([{"type": "text", "text": req.system, "cache_control": cache}]);
    }
    if !req.tools.is_empty() {
        let mut tools: Vec<Value> = req
            .tools
            .iter()
            .map(|t| json!({"name": t.name, "description": t.description, "input_schema": t.input_schema}))
            .collect();
        // A cache breakpoint on the last tool caches all tool definitions.
        if let Some(last) = tools.last_mut() {
            last["cache_control"] = cache;
        }
        body["tools"] = Value::Array(tools);
    }
    match thinking_kind(&req.model) {
        Thinking::Adaptive { summarized } => {
            body["thinking"] = if summarized {
                json!({"type": "adaptive", "display": "summarized"})
            } else {
                json!({"type": "adaptive"})
            };
            if let Some(effort) = req.effort {
                // These models can't switch thinking off; the lowest effort is the nearest thing.
                let level = match effort {
                    smith_config::Effort::Off => "low",
                    other => other.as_str(),
                };
                body["output_config"] = json!({"effort": level});
            }
        }
        Thinking::Budget => {
            // Older models think only when asked, with a token budget out of `max_tokens`.
            let budget = req.effort.and_then(|e| match e {
                smith_config::Effort::Off => None,
                smith_config::Effort::Low => Some(2_048),
                smith_config::Effort::Medium => Some(8_192),
                _ => Some(16_384),
            });
            if let Some(budget) =
                budget.map(|b: u32| b.min(req.max_output_tokens.saturating_sub(1_024)))
                && budget >= 1_024
            {
                body["thinking"] = json!({"type": "enabled", "budget_tokens": budget});
            }
        }
        Thinking::Unknown => {
            if let Some(effort) = req.effort {
                let level = match effort {
                    smith_config::Effort::Off => "low",
                    other => other.as_str(),
                };
                body["output_config"] = json!({"effort": level});
            }
        }
    }
    body
}

/// How a Claude model is asked to think.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Thinking {
    /// Claude 4.6 and later: adaptive thinking, tuned with `effort`. `summarized`: ask for the reasoning's text,
    /// which newer models leave out by default (4.6 models return it anyway, and predate the option).
    Adaptive { summarized: bool },
    /// Claude 3.7 to 4.5: extended thinking with `budget_tokens`, only when an effort is set.
    Budget,
    /// Not a model id smith recognizes (a proxy's alias, say): send no thinking settings.
    Unknown,
}

/// Reads `claude-<family>-<major>[-<minor>]` (and `claude-<major>-<minor>-<family>` for 3.x).
pub(crate) fn thinking_kind(model: &str) -> Thinking {
    let id = model
        .rsplit('/')
        .next()
        .unwrap_or(model)
        .to_ascii_lowercase();
    let id = id.strip_prefix("anthropic.").unwrap_or(&id);
    let Some(rest) = id.strip_prefix("claude-") else {
        return Thinking::Unknown;
    };
    let parts: Vec<&str> = rest.split(['-', '@', ':']).collect();
    let number = |i: usize| parts.get(i).and_then(|p| p.parse::<u32>().ok());
    match parts.first().copied() {
        Some("fable" | "mythos") => Thinking::Adaptive { summarized: true },
        Some(family @ ("opus" | "sonnet" | "haiku")) => {
            let Some(major) = number(1) else {
                return Thinking::Unknown;
            };
            // A date suffix (`claude-sonnet-4-20250514`) is not a minor version.
            let minor = number(2).filter(|m| *m < 100).unwrap_or(0);
            let version = (major, minor);
            let adaptive_from = if family == "haiku" { (5, 0) } else { (4, 6) };
            if version >= adaptive_from {
                Thinking::Adaptive {
                    summarized: version > (4, 6),
                }
            } else if version >= (4, 0) {
                Thinking::Budget
            } else {
                Thinking::Unknown
            }
        }
        // claude-3-7-sonnet-…
        Some("3") if number(1) == Some(7) => Thinking::Budget,
        _ => Thinking::Unknown,
    }
}

#[derive(Debug, Default)]
pub(crate) struct AnthropicDecoder {
    /// In-progress tool_use blocks by index: (id, name, accumulated JSON).
    tools: HashMap<u64, (String, String, String)>,
    /// In-progress thinking blocks by index: (text, signature).
    thinking: HashMap<u64, (String, String)>,
    /// Last cumulative `output_tokens` reported on `message_delta`, so multiple deltas emit increments.
    last_output_tokens: u64,
    finish: Option<FinishReason>,
    stopped: bool,
}

impl Decoder for AnthropicDecoder {
    fn on_event(
        &mut self,
        event: SseEvent,
        out: &mut VecDeque<Result<StreamEvent, ProviderError>>,
    ) {
        let v: Value = match serde_json::from_str(&event.data) {
            Ok(v) => v,
            Err(e) => {
                out.push_back(Err(ProviderError::Protocol(format!(
                    "invalid JSON event: {e}"
                ))));
                return;
            }
        };
        let kind = event
            .event
            .as_deref()
            .or_else(|| v.get("type").and_then(Value::as_str))
            .unwrap_or("");
        let index = v.get("index").and_then(Value::as_u64).unwrap_or(0);
        match kind {
            "message_start" => {
                let u = &v["message"]["usage"];
                let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
                let cached = n("cache_read_input_tokens");
                let written = n("cache_creation_input_tokens");
                out.push_back(Ok(StreamEvent::Usage(Usage {
                    input_tokens: n("input_tokens") + written + cached,
                    output_tokens: 0,
                    cached_input_tokens: cached,
                    cache_write_input_tokens: written,
                })));
            }
            "content_block_start" => {
                let block = &v["content_block"];
                match block.get("type").and_then(Value::as_str) {
                    Some("tool_use") => {
                        let s = |k: &str| {
                            block
                                .get(k)
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_owned()
                        };
                        let initial = match block.get("input") {
                            Some(Value::Object(map)) if !map.is_empty() => {
                                Value::Object(map.clone()).to_string()
                            }
                            _ => String::new(),
                        };
                        self.tools.insert(index, (s("id"), s("name"), initial));
                    }
                    Some("text") => {
                        if let Some(text) = block
                            .get("text")
                            .and_then(Value::as_str)
                            .filter(|t| !t.is_empty())
                        {
                            out.push_back(Ok(StreamEvent::TextDelta(text.to_owned())));
                        }
                    }
                    Some("thinking") => {
                        let s = |k: &str| block.get(k).and_then(Value::as_str).unwrap_or("");
                        if !s("thinking").is_empty() {
                            out.push_back(Ok(StreamEvent::ReasoningDelta(
                                s("thinking").to_owned(),
                            )));
                        }
                        self.thinking
                            .insert(index, (s("thinking").to_owned(), s("signature").to_owned()));
                    }
                    Some("redacted_thinking") => {
                        if let Some(data) = block.get("data").and_then(Value::as_str) {
                            out.push_back(Ok(StreamEvent::Thinking(
                                ContentBlock::RedactedThinking {
                                    data: data.to_owned(),
                                },
                            )));
                        }
                    }
                    _ => {}
                }
            }
            "content_block_delta" => {
                let delta = &v["delta"];
                match delta.get("type").and_then(Value::as_str) {
                    Some("text_delta") => {
                        if let Some(text) = delta
                            .get("text")
                            .and_then(Value::as_str)
                            .filter(|t| !t.is_empty())
                        {
                            out.push_back(Ok(StreamEvent::TextDelta(text.to_owned())));
                        }
                    }
                    Some("input_json_delta") => {
                        if let (Some(entry), Some(part)) = (
                            self.tools.get_mut(&index),
                            delta.get("partial_json").and_then(Value::as_str),
                        ) {
                            entry.2.push_str(part);
                        }
                    }
                    Some("thinking_delta") => {
                        if let Some(t) = delta
                            .get("thinking")
                            .and_then(Value::as_str)
                            .filter(|t| !t.is_empty())
                        {
                            if let Some(block) = self.thinking.get_mut(&index) {
                                block.0.push_str(t);
                            }
                            out.push_back(Ok(StreamEvent::ReasoningDelta(t.to_owned())));
                        }
                    }
                    Some("signature_delta") => {
                        if let (Some(block), Some(sig)) = (
                            self.thinking.get_mut(&index),
                            delta.get("signature").and_then(Value::as_str),
                        ) {
                            block.1.push_str(sig);
                        }
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                if let Some((thinking, signature)) = self.thinking.remove(&index) {
                    // Without a signature the API won't take the block back; it only streamed as text then.
                    if !signature.is_empty() {
                        out.push_back(Ok(StreamEvent::Thinking(ContentBlock::Thinking {
                            thinking,
                            signature,
                        })));
                    }
                }
                if let Some((id, name, json)) = self.tools.remove(&index) {
                    let input = if json.trim().is_empty() {
                        json!({})
                    } else {
                        serde_json::from_str(&json).unwrap_or(Value::String(json))
                    };
                    out.push_back(Ok(StreamEvent::ToolCall { id, name, input }));
                }
            }
            "message_delta" => {
                if let Some(reason) = v.pointer("/delta/stop_reason").and_then(Value::as_str) {
                    self.finish = Some(match reason {
                        "end_turn" | "stop_sequence" => FinishReason::EndTurn,
                        "tool_use" => FinishReason::ToolUse,
                        "max_tokens" => FinishReason::MaxTokens,
                        other => FinishReason::Other(other.to_owned()),
                    });
                }
                if let Some(output) = v.pointer("/usage/output_tokens").and_then(Value::as_u64) {
                    let delta = output.saturating_sub(self.last_output_tokens);
                    self.last_output_tokens = self.last_output_tokens.max(output);
                    if delta > 0 {
                        out.push_back(Ok(StreamEvent::Usage(Usage {
                            output_tokens: delta,
                            ..Usage::default()
                        })));
                    }
                }
            }
            "message_stop" => {
                self.stopped = true;
                out.push_back(Ok(StreamEvent::Finish(
                    self.finish.take().unwrap_or(FinishReason::EndTurn),
                )));
            }
            "error" => {
                let msg = v
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown error");
                out.push_back(Err(ProviderError::Api(msg.to_owned())));
            }
            _ => {} // ping and future event types
        }
    }

    fn finish(&mut self, out: &mut VecDeque<Result<StreamEvent, ProviderError>>) {
        if !self.stopped {
            out.push_back(Err(ProviderError::Protocol(
                "stream ended before message_stop".into(),
            )));
        }
    }
}

#[cfg(test)]
mod image_tests {
    use super::*;
    use crate::{ContentBlock, Message, Role};

    #[test]
    fn images_go_as_base64_sources() {
        let req = ChatRequest {
            model: "m".into(),
            system: String::new(),
            messages: vec![Message {
                role: Role::User,
                content: vec![ContentBlock::image(b"GIF89a..").expect("image")],
            }],
            tools: Vec::new(),
            max_output_tokens: 10,
            effort: None,
        };
        let body = request_body(&req);
        assert_eq!(
            body["messages"][0]["content"][0],
            serde_json::json!({"type": "image", "source": {"type": "base64", "media_type": "image/gif", "data": "R0lGODlhLi4="}})
        );
        assert!(ContentBlock::image(b"plain text").is_err());
        let mut big = b"\x89PNG\r\n\x1a\n".to_vec();
        big.resize(crate::MAX_IMAGE_BYTES + 1, 0);
        assert!(ContentBlock::image(&big).is_err_and(|e| e.contains("too large")));
    }
}
