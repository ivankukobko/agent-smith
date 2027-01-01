//! OpenAI Responses API (`/responses`): OpenAI, and the local servers that serve it (LM Studio, vLLM, Ollama).
//! Unlike Chat Completions it hands back the model's reasoning as items to send with the next request, so a
//! reasoning model keeps its train of thought across tool calls. Nothing is stored on the server
//! (`store: false`); OpenAI returns that reasoning encrypted.

use std::collections::{HashSet, VecDeque};

use reqwest::header::{ACCEPT, HeaderValue};
use serde_json::{Value, json};
use smith_config::Secret;
use smith_oauth::chatgpt::explain;

use crate::http::{Decoder, Http};
use crate::openai::{OpenAiFlavor, bearer_headers};
use crate::sse::SseEvent;
use crate::{
    ChatRequest, ContentBlock, EventStream, FinishReason, LlmProvider, ProviderError, Role,
    StreamEvent, Usage,
};

#[derive(Debug)]
pub struct ResponsesProvider {
    name: String,
    base_url: String,
    api_key: Option<Secret>,
    flavor: OpenAiFlavor,
    http: Http,
}

impl ResponsesProvider {
    pub(crate) fn new(
        name: &str,
        base_url: String,
        api_key: Option<Secret>,
        flavor: OpenAiFlavor,
        http: Http,
    ) -> Self {
        Self {
            name: name.to_owned(),
            base_url,
            api_key,
            flavor,
            http,
        }
    }
}

impl LlmProvider for ResponsesProvider {
    fn name(&self) -> &str {
        &self.name
    }

    fn stream(&self, request: ChatRequest) -> EventStream {
        let mut headers = match bearer_headers(&self.name, self.api_key.as_ref()) {
            Ok(headers) => headers,
            Err(err) => return Box::pin(futures_util::stream::iter([Err(err)])),
        };
        headers.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));
        self.http.stream(
            format!("{}/responses", self.base_url),
            headers,
            request_body(&request, self.flavor),
            ResponsesDecoder::default(),
        )
    }
}

/// Whether OpenAI's `model` reasons, and so can return its reasoning encrypted (other models reject the
/// request that asks for it).
fn reasons(model: &str) -> bool {
    let id = model.rsplit('/').next().unwrap_or(model);
    // `gpt-35-turbo` is how Azure spells 3.5.
    let generation = id
        .strip_prefix("gpt-")
        .and_then(|rest| rest.split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|n| n.parse::<u32>().ok());
    generation.is_some_and(|n| (5..35).contains(&n))
        || id.contains("codex")
        || (id.starts_with('o') && id[1..].starts_with(|c: char| c.is_ascii_digit()))
}

pub(crate) fn request_body(req: &ChatRequest, flavor: OpenAiFlavor) -> Value {
    let mut input = Vec::new();
    for msg in &req.messages {
        match msg.role {
            Role::User => {
                for block in &msg.content {
                    if let ContentBlock::ToolResult {
                        tool_use_id,
                        content,
                        is_error,
                    } = block
                    {
                        let output = if *is_error {
                            format!("Error: {content}")
                        } else {
                            content.clone()
                        };
                        input.push(json!({"type": "function_call_output", "call_id": tool_use_id, "output": output}));
                    }
                }
                let mut parts = Vec::new();
                let text = msg.text();
                if !text.is_empty() {
                    parts.push(json!({"type": "input_text", "text": text}));
                }
                for block in &msg.content {
                    if let ContentBlock::Image { media_type, data } = block {
                        parts.push(json!({"type": "input_image", "image_url": format!("data:{media_type};base64,{data}")}));
                    }
                }
                if !parts.is_empty() {
                    input.push(json!({"role": "user", "content": parts}));
                }
            }
            Role::Assistant => {
                // In the order the model wrote them: reasoning, text, calls.
                for block in &msg.content {
                    match block {
                        ContentBlock::Reasoning { item } => input.push(item.clone()),
                        ContentBlock::Text { text } if !text.trim().is_empty() => {
                            input.push(json!({"role": "assistant", "content": text}));
                        }
                        ContentBlock::ToolUse {
                            id,
                            name,
                            input: args,
                        } => {
                            let arguments = if args.is_object() {
                                args.to_string()
                            } else {
                                json!({ "_raw": args }).to_string()
                            };
                            input.push(json!({"type": "function_call", "call_id": id, "name": name, "arguments": arguments}));
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    let mut body = json!({
        "model": req.model,
        "input": input,
        "stream": true,
        "store": false,
    });
    // A plan sets its own limit, and refuses requests that name one.
    if flavor != OpenAiFlavor::ChatGpt {
        body["max_output_tokens"] = json!(req.max_output_tokens);
    }
    if !req.system.is_empty() {
        body["instructions"] = json!(req.system);
    }
    if !req.tools.is_empty() {
        body["tools"] = req
            .tools
            .iter()
            .map(|t| json!({"type": "function", "name": t.name, "description": t.description, "parameters": t.input_schema}))
            .collect();
    }
    if flavor != OpenAiFlavor::Compatible && reasons(&req.model) {
        // With nothing stored on the server, the reasoning has to come back to be sent again.
        body["include"] = json!(["reasoning.encrypted_content"]);
    }
    if let Some(effort) = req.effort {
        body["reasoning"] = json!({"effort": match effort {
            smith_config::Effort::Off => "none",
            other => other.as_str(),
        }});
    }
    body
}

#[derive(Debug, Default)]
pub(crate) struct ResponsesDecoder {
    /// Message items whose text came as deltas (so it isn't sent again when the item is done).
    streamed: HashSet<String>,
    /// Whether the message item being streamed sends its deltas without saying which item they belong to, as
    /// some OpenAI-compatible servers do.
    streamed_unnamed: bool,
    called: bool,
    finished: bool,
}

impl Decoder for ResponsesDecoder {
    fn on_event(
        &mut self,
        event: SseEvent,
        out: &mut VecDeque<Result<StreamEvent, ProviderError>>,
    ) {
        if event.data.trim() == "[DONE]" {
            return;
        }
        let v: Value = match serde_json::from_str(&event.data) {
            Ok(v) => v,
            Err(e) => {
                out.push_back(Err(ProviderError::Protocol(format!(
                    "invalid JSON event: {e}"
                ))));
                return;
            }
        };
        let kind = v
            .get("type")
            .and_then(Value::as_str)
            .or(event.event.as_deref())
            .unwrap_or("");
        let text = |k: &str| v.get(k).and_then(Value::as_str).filter(|t| !t.is_empty());
        match kind {
            "response.output_text.delta" => {
                if let Some(delta) = text("delta") {
                    match text("item_id") {
                        Some(item) => {
                            self.streamed.insert(item.to_owned());
                        }
                        None => self.streamed_unnamed = true,
                    }
                    out.push_back(Ok(StreamEvent::TextDelta(delta.to_owned())));
                }
            }
            "response.reasoning_text.delta" | "response.reasoning_summary_text.delta" => {
                if let Some(delta) = text("delta") {
                    out.push_back(Ok(StreamEvent::ReasoningDelta(delta.to_owned())));
                }
            }
            "response.output_item.done" => self.item_done(&v["item"], out),
            "response.completed" | "response.incomplete" => {
                let response = &v["response"];
                let usage = &response["usage"];
                let n = |p: &str| usage.pointer(p).and_then(Value::as_u64).unwrap_or(0);
                if usage.is_object() {
                    out.push_back(Ok(StreamEvent::Usage(Usage {
                        input_tokens: n("/input_tokens"),
                        output_tokens: n("/output_tokens"),
                        cached_input_tokens: n("/input_tokens_details/cached_tokens"),
                        cache_write_input_tokens: 0,
                    })));
                }
                let reason = response
                    .pointer("/incomplete_details/reason")
                    .and_then(Value::as_str);
                let finish = match (kind, reason) {
                    ("response.incomplete", Some("max_output_tokens")) => FinishReason::MaxTokens,
                    ("response.incomplete", other) => {
                        FinishReason::Other(other.unwrap_or("incomplete").to_owned())
                    }
                    _ if self.called => FinishReason::ToolUse,
                    _ => FinishReason::EndTurn,
                };
                out.push_back(Ok(StreamEvent::Finish(finish)));
                self.finished = true;
            }
            "response.failed" | "error" => {
                let error = v
                    .pointer("/response/error")
                    .filter(|e| !e.is_null())
                    .or_else(|| v.get("error").filter(|e| !e.is_null()))
                    .unwrap_or(&v);
                let message = error
                    .get("message")
                    .and_then(Value::as_str)
                    .map_or_else(|| error.to_string(), str::to_owned);
                let explained = error
                    .get("code")
                    .and_then(Value::as_str)
                    .and_then(|code| explain(code, error.get("param").and_then(Value::as_str)));
                out.push_back(Err(match explained {
                    Some(why) => ProviderError::Plan(why),
                    None => ProviderError::Api(message),
                }));
                self.finished = true;
            }
            _ => {}
        }
    }

    fn finish(&mut self, out: &mut VecDeque<Result<StreamEvent, ProviderError>>) {
        if !self.finished {
            out.push_back(Err(ProviderError::Protocol(
                "the stream ended before the response was complete".into(),
            )));
        }
    }
}

impl ResponsesDecoder {
    fn item_done(&mut self, item: &Value, out: &mut VecDeque<Result<StreamEvent, ProviderError>>) {
        let s = |k: &str| item.get(k).and_then(Value::as_str).unwrap_or("");
        match s("type") {
            "function_call" => {
                let arguments = s("arguments");
                let input = if arguments.trim().is_empty() {
                    json!({})
                } else {
                    serde_json::from_str(arguments)
                        .unwrap_or_else(|_| Value::String(arguments.to_owned()))
                };
                self.called = true;
                out.push_back(Ok(StreamEvent::ToolCall {
                    id: s("call_id").to_owned(),
                    name: s("name").to_owned(),
                    input,
                }));
            }
            "reasoning" => {
                // Sent back as it came, less what only the server's own copy has. Without its encrypted or
                // plain content there is nothing to send.
                let has = |k: &str| match item.get(k) {
                    Some(Value::String(s)) => !s.is_empty(),
                    Some(Value::Array(a)) => !a.is_empty(),
                    _ => false,
                };
                if has("encrypted_content") || has("content") {
                    let mut item = item.clone();
                    if let Some(map) = item.as_object_mut() {
                        map.remove("id");
                        map.remove("status");
                    }
                    out.push_back(Ok(StreamEvent::Thinking(ContentBlock::Reasoning { item })));
                }
            }
            // Text that wasn't streamed as deltas.
            "message" => {
                let unnamed = std::mem::take(&mut self.streamed_unnamed);
                if unnamed || self.streamed.contains(s("id")) {
                    return;
                }
                for part in item["content"].as_array().into_iter().flatten() {
                    if let Some(text) = part
                        .get("text")
                        .and_then(Value::as_str)
                        .filter(|t| !t.is_empty())
                    {
                        out.push_back(Ok(StreamEvent::TextDelta(text.to_owned())));
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_reasoning_models_are_asked_for_encrypted_reasoning() {
        for (model, reasoning) in [
            ("gpt-5.2", true),
            ("gpt-5-mini", true),
            ("o3", true),
            ("o4-mini", true),
            ("gpt-5.1-codex", true),
            ("gpt-6.1-sol", true),
            ("gpt-4.1", false),
            ("gpt-35-turbo", false),
            ("gpt-4o", false),
            ("omni-moderation-latest", false),
        ] {
            assert_eq!(reasons(model), reasoning, "{model}");
        }
    }

    #[test]
    fn text_streamed_without_an_item_id_is_not_repeated() {
        let mut decoder = ResponsesDecoder::default();
        let mut out = VecDeque::new();
        for data in [
            r#"{"type":"response.output_text.delta","delta":"one"}"#,
            r#"{"type":"response.output_item.done","item":{"type":"message","id":"m1","content":[{"type":"output_text","text":"one"}]}}"#,
            r#"{"type":"response.output_item.done","item":{"type":"message","id":"m2","content":[{"type":"output_text","text":"two"}]}}"#,
        ] {
            decoder.on_event(
                SseEvent {
                    event: None,
                    data: data.into(),
                },
                &mut out,
            );
        }
        let text: Vec<String> = out
            .into_iter()
            .filter_map(|e| match e {
                Ok(StreamEvent::TextDelta(t)) => Some(t),
                _ => None,
            })
            .collect();
        assert_eq!(text, ["one", "two"]);
    }
}
