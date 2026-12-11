//! Anthropic Messages API, with prompt caching on the system prompt and tool definitions.

use std::collections::{HashMap, VecDeque};

use reqwest::header::{ACCEPT, HeaderMap, HeaderName, HeaderValue};
use serde_json::{Value, json};
use smith_config::Secret;

use crate::http::{Decoder, Http};
use crate::sse::SseEvent;
use crate::{
    ChatRequest, ContentBlock, EventStream, FinishReason, LlmProvider, ProviderError, Role,
    StreamEvent, Usage,
};

const API_VERSION: &str = "2023-06-01";

#[derive(Debug)]
pub struct AnthropicProvider {
    name: String,
    base_url: String,
    api_key: Option<Secret>,
    http: Http,
}

impl AnthropicProvider {
    pub(crate) fn new(name: &str, base_url: String, api_key: Option<Secret>, http: Http) -> Self {
        Self {
            name: name.to_owned(),
            base_url,
            api_key,
            http,
        }
    }
}

impl LlmProvider for AnthropicProvider {
    fn name(&self) -> &str {
        &self.name
    }

    fn stream(&self, request: ChatRequest) -> EventStream {
        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));
        headers.insert(
            HeaderName::from_static("anthropic-version"),
            HeaderValue::from_static(API_VERSION),
        );
        if let Some(key) = &self.api_key {
            match HeaderValue::from_str(key.expose()) {
                Ok(mut v) => {
                    v.set_sensitive(true);
                    headers.insert(HeaderName::from_static("x-api-key"), v);
                }
                Err(_) => {
                    let err = ProviderError::Config(format!(
                        "providers.{}: API key is not a valid header value",
                        self.name
                    ));
                    return Box::pin(futures_util::stream::iter([Err(err)]));
                }
            }
        }
        let url = format!("{}/v1/messages", self.base_url);
        self.http.stream(
            url,
            headers,
            request_body(&request),
            AnthropicDecoder::default(),
        )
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
    if let Some(effort) = req.effort {
        // Current Claude models can't switch thinking off; the lowest effort is the nearest thing.
        let level = match effort {
            smith_config::Effort::Off => "low",
            other => other.as_str(),
        };
        body["output_config"] = json!({"effort": level});
    }
    body
}

#[derive(Debug, Default)]
pub(crate) struct AnthropicDecoder {
    /// In-progress tool_use blocks by index: (id, name, accumulated JSON).
    tools: HashMap<u64, (String, String, String)>,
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
                out.push_back(Ok(StreamEvent::Usage(Usage {
                    input_tokens: n("input_tokens") + n("cache_creation_input_tokens") + cached,
                    output_tokens: 0,
                    cached_input_tokens: cached,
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
                        if let Some(thinking) = block
                            .get("thinking")
                            .and_then(Value::as_str)
                            .filter(|t| !t.is_empty())
                        {
                            out.push_back(Ok(StreamEvent::ReasoningDelta(thinking.to_owned())));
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
                            out.push_back(Ok(StreamEvent::ReasoningDelta(t.to_owned())));
                        }
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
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
