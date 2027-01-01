//! OpenAI Chat Completions wire format: OpenAI, Gemini's compatible endpoint, Ollama, LM Studio, llama.cpp, vLLM…

use std::collections::{BTreeMap, VecDeque};

use reqwest::header::{ACCEPT, HeaderMap, HeaderValue};
use serde_json::{Value, json};

use crate::http::{Decoder, Http};
use crate::sse::SseEvent;
use crate::{
    ChatFields, ChatRequest, ContentBlock, EventStream, FinishReason, LlmProvider, ProviderError,
    Role, StreamEvent, Usage,
};

/// OpenAI proper names the output limit `max_completion_tokens`; compatible servers expect `max_tokens`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenAiFlavor {
    OpenAi,
    Compatible,
    /// Google's compatible endpoints (the Gemini API, Vertex AI).
    Google,
    /// OpenAI's own API on a ChatGPT plan, which takes fewer settings. Responses only.
    ChatGpt,
}

#[derive(Debug)]
pub struct OpenAiProvider {
    name: String,
    base_url: String,
    flavor: OpenAiFlavor,
    http: Http,
}

impl OpenAiProvider {
    pub(crate) fn new(name: &str, base_url: String, flavor: OpenAiFlavor, http: Http) -> Self {
        Self {
            name: name.to_owned(),
            base_url,
            flavor,
            http,
        }
    }
}

impl LlmProvider for OpenAiProvider {
    fn name(&self) -> &str {
        &self.name
    }

    fn stream(&self, request: ChatRequest) -> EventStream {
        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));
        let url = format!("{}/chat/completions", self.base_url);
        self.http.stream(
            url,
            headers,
            request_body(&request, self.flavor, &self.name),
            OpenAiDecoder::new(ChatFields::source(&self.name, &request.model)),
        )
    }
}

/// What Google takes in place of a thought signature, for calls that never had one: those another model made, or
/// in a conversation saved before smith kept signatures.
const NO_SIGNATURE: &str = "skip_thought_signature_validator";

/// Whether `model` is a Gemini that refuses tool calls without a thought signature: 3 and later, and names
/// without a version (`gemini-flash-latest`).
fn needs_signature(model: &str) -> bool {
    let id = model.rsplit('/').next().unwrap_or(model);
    id.strip_prefix("gemini-")
        .is_some_and(|rest| !rest.starts_with("1.") && !rest.starts_with("2."))
}

/// Builds the JSON body for the provider called `name`. Public within the crate for tests.
pub(crate) fn request_body(req: &ChatRequest, flavor: OpenAiFlavor, name: &str) -> Value {
    let source = ChatFields::source(name, &req.model);
    let signed = flavor == OpenAiFlavor::Google && needs_signature(&req.model);
    let mut messages = Vec::new();
    if !req.system.is_empty() {
        messages.push(json!({"role": "system", "content": req.system}));
    }
    for msg in &req.messages {
        match msg.role {
            Role::User => {
                // Tool results become `tool` messages; any text follows as a user message.
                for block in &msg.content {
                    if let ContentBlock::ToolResult {
                        tool_use_id,
                        content,
                        is_error,
                    } = block
                    {
                        let content = if *is_error {
                            format!("Error: {content}")
                        } else {
                            content.clone()
                        };
                        messages.push(json!({"role": "tool", "tool_call_id": tool_use_id, "content": content}));
                    }
                }
                let text = msg.text();
                let images: Vec<Value> = msg
                    .content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::Image { media_type, data } => Some(json!({
                            "type": "image_url",
                            "image_url": {"url": format!("data:{media_type};base64,{data}")},
                        })),
                        _ => None,
                    })
                    .collect();
                if !images.is_empty() {
                    // With images, content is a list of parts: the text first, then the images.
                    let mut parts = Vec::new();
                    if !text.is_empty() {
                        parts.push(json!({"type": "text", "text": text}));
                    }
                    parts.extend(images);
                    messages.push(json!({"role": "user", "content": parts}));
                } else if !text.is_empty() {
                    messages.push(json!({"role": "user", "content": text}));
                }
            }
            Role::Assistant => {
                let fields = msg.content.iter().find_map(|b| match b {
                    ContentBlock::ChatFields(f) if f.from == source => Some(f),
                    _ => None,
                });
                let mut calls: Vec<Value> = msg
                    .content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::ToolUse { id, name, input } => {
                            let arguments = if input.is_object() {
                                input.to_string()
                            } else {
                                json!({ "_raw": input }).to_string()
                            };
                            let mut call = json!({
                                "id": id,
                                "type": "function",
                                "function": {"name": name, "arguments": arguments},
                            });
                            if let Some(extra) = fields.and_then(|f| f.calls.get(id)) {
                                call["extra_content"] = extra.clone();
                            }
                            Some(call)
                        }
                        _ => None,
                    })
                    .collect();
                // Of calls made together only the first is signed.
                let signature = "/extra_content/google/thought_signature";
                if signed
                    && !calls.iter().any(|c| c.pointer(signature).is_some())
                    && let Some(first) = calls.first_mut()
                {
                    first["extra_content"] = json!({"google": {"thought_signature": NO_SIGNATURE}});
                }
                let text = msg.text();
                let content = if text.is_empty() {
                    if calls.is_empty() {
                        Value::String(String::new())
                    } else {
                        Value::Null
                    }
                } else {
                    Value::String(text)
                };
                let mut m = json!({"role": "assistant", "content": content});
                if !calls.is_empty() {
                    m["tool_calls"] = Value::Array(calls);
                }
                for (key, value) in fields.into_iter().flat_map(|f| &f.message) {
                    if key == "content" {
                        let mut parts = value.as_array().cloned().unwrap_or_default();
                        if let Some(text) = m["content"].as_str().filter(|t| !t.is_empty()) {
                            parts.push(json!({"type": "text", "text": text}));
                        }
                        m["content"] = Value::Array(parts);
                    } else {
                        m[key.as_str()] = value.clone();
                    }
                }
                messages.push(m);
            }
        }
    }
    let limit_key = match flavor {
        OpenAiFlavor::OpenAi | OpenAiFlavor::ChatGpt => "max_completion_tokens",
        OpenAiFlavor::Compatible | OpenAiFlavor::Google => "max_tokens",
    };
    let mut body = json!({
        "model": req.model,
        "messages": messages,
        "stream": true,
        "stream_options": {"include_usage": true},
        limit_key: req.max_output_tokens,
    });
    if !req.tools.is_empty() {
        body["tools"] = req
            .tools
            .iter()
            .map(|t| json!({"type": "function", "function": {"name": t.name, "description": t.description, "parameters": t.input_schema}}))
            .collect();
    }
    if let Some(effort) = req.effort {
        body["reasoning_effort"] = json!(match effort {
            smith_config::Effort::Off => "none",
            other => other.as_str(),
        });
    }
    body
}

#[derive(Debug, Default)]
pub(crate) struct OpenAiDecoder {
    /// Fields to send back with this message.
    fields: ChatFields,
    /// Tool calls by stream index: (id, name, accumulated argument JSON).
    calls: BTreeMap<u64, (String, String, String)>,
    /// `extra_content` of the calls that have one, by stream index.
    extras: BTreeMap<u64, Value>,
    /// Most recent cumulative usage reported by the server, emitted once on flush.
    last_usage: Option<Usage>,
    finish: Option<FinishReason>,
    flushed: bool,
}

/// Adds a chunk of OpenRouter's `reasoning_details`: a piece of text continues the last item when it is of the
/// same kind and place, anything else (encrypted data, above all) is an item of its own.
fn add_detail(details: &mut Vec<Value>, chunk: &Value) {
    let key = match chunk["type"].as_str() {
        Some("reasoning.text") => "text",
        Some("reasoning.summary") => "summary",
        _ => {
            details.push(chunk.clone());
            return;
        }
    };
    let (Some(Value::Object(last)), Some(new)) = (details.last_mut(), chunk.as_object()) else {
        details.push(chunk.clone());
        return;
    };
    if last.get("type") != new.get("type") || last.get("index") != new.get("index") {
        details.push(chunk.clone());
        return;
    }
    for (k, v) in new.iter().filter(|(_, v)| !v.is_null()) {
        match (last.get_mut(k), v) {
            (Some(Value::String(all)), Value::String(more)) if k == key => all.push_str(more),
            _ => {
                last.insert(k.clone(), v.clone());
            }
        }
    }
}

/// Adds a piece of Mistral's thinking to the one thinking part that goes back, and returns its text.
fn add_thinking(parts: &mut Vec<Value>, chunk: &Value) -> String {
    let text: String = match &chunk["thinking"] {
        Value::String(text) => text.clone(),
        other => other
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| p["text"].as_str())
            .collect(),
    };
    if parts.is_empty() {
        parts.push(json!({"type": "thinking", "thinking": [{"type": "text", "text": ""}]}));
    }
    let part = &mut parts[0];
    if let Some(Value::String(all)) = part.pointer_mut("/thinking/0/text") {
        all.push_str(&text);
    }
    // Whatever else it says of the thinking, such as that it is complete.
    for (k, v) in chunk.as_object().into_iter().flatten() {
        if k != "type" && k != "thinking" && !v.is_null() {
            part[k.as_str()] = v.clone();
        }
    }
    text
}

impl OpenAiDecoder {
    pub(crate) fn new(from: String) -> Self {
        Self {
            fields: ChatFields {
                from,
                ..ChatFields::default()
            },
            ..Self::default()
        }
    }

    /// The list kept under `key` for the next request.
    fn kept_list(&mut self, key: &str) -> Option<&mut Vec<Value>> {
        self.fields
            .message
            .entry(key)
            .or_insert_with(|| json!([]))
            .as_array_mut()
    }

    /// Slot for a tool-call delta from a server that leaves out `index` (it is required by the spec, but not
    /// every OpenAI-compatible server sends it): a new id starts a new call, no id continues the last one
    /// unless a new function name arrives after a complete JSON object of arguments.
    fn index_without_field(&self, id: Option<&str>, name: Option<&str>) -> u64 {
        let last = self.calls.last_key_value();
        match (id, last) {
            (_, None) => 0,
            (None, Some((&k, (_, last_name, last_args)))) => {
                let starts_new_call = name.is_some_and(|n| !n.is_empty())
                    && !last_name.is_empty()
                    && !last_args.trim().is_empty()
                    && serde_json::from_str::<serde_json::Map<String, Value>>(last_args).is_ok();
                if starts_new_call { k + 1 } else { k }
            }
            (Some(id), Some((&k, (last_id, ..)))) => {
                if let Some((&k, _)) = self.calls.iter().find(|(_, (known, ..))| known == id) {
                    k
                } else if last_id.is_empty() {
                    k
                } else {
                    k + 1
                }
            }
        }
    }

    fn flush(&mut self, out: &mut VecDeque<Result<StreamEvent, ProviderError>>) {
        if self.flushed {
            return;
        }
        self.flushed = true;
        if let Some(usage) = self.last_usage.take() {
            out.push_back(Ok(StreamEvent::Usage(usage)));
        }
        let had_calls = !self.calls.is_empty();
        for (index, (id, ..)) in &mut self.calls {
            if id.is_empty() {
                *id = format!("call_{index}");
            }
            if let Some(extra) = self.extras.remove(index) {
                self.fields.calls.insert(id.clone(), extra);
            }
        }
        let mut fields = std::mem::take(&mut self.fields);
        // The same reasoning twice: the details are the complete form.
        if fields.message.contains_key("reasoning_details") {
            fields.message.remove("reasoning_content");
        }
        if !fields.is_empty() {
            out.push_back(Ok(StreamEvent::Thinking(ContentBlock::ChatFields(fields))));
        }
        for (_, (id, name, args)) in std::mem::take(&mut self.calls) {
            let input = if args.trim().is_empty() {
                json!({})
            } else {
                // Malformed arguments are passed through as a string; the tool reports the error to the model.
                serde_json::from_str(&args).unwrap_or(Value::String(args))
            };
            out.push_back(Ok(StreamEvent::ToolCall { id, name, input }));
        }
        let finish = self.finish.take().unwrap_or(if had_calls {
            FinishReason::ToolUse
        } else {
            FinishReason::EndTurn
        });
        out.push_back(Ok(StreamEvent::Finish(finish)));
    }
}

impl Decoder for OpenAiDecoder {
    fn on_event(
        &mut self,
        event: SseEvent,
        out: &mut VecDeque<Result<StreamEvent, ProviderError>>,
    ) {
        if event.data.trim() == "[DONE]" {
            self.flush(out);
            return;
        }
        let v: Value = match serde_json::from_str(&event.data) {
            Ok(v) => v,
            Err(e) => {
                out.push_back(Err(ProviderError::Protocol(format!(
                    "invalid JSON chunk: {e}"
                ))));
                return;
            }
        };
        if let Some(err) = v.get("error").filter(|e| !e.is_null()) {
            let msg = err
                .get("message")
                .and_then(Value::as_str)
                .map_or_else(|| err.to_string(), str::to_owned);
            out.push_back(Err(ProviderError::Api(msg)));
            return;
        }
        if let Some(choice) = v.get("choices").and_then(|c| c.get(0)) {
            let delta = &choice["delta"];
            if let Some(text) = delta.get("content").and_then(Value::as_str)
                && !text.is_empty()
            {
                out.push_back(Ok(StreamEvent::TextDelta(text.to_owned())));
            }
            // Mistral's answers while it thinks: a list of parts instead of text.
            for part in delta["content"].as_array().into_iter().flatten() {
                match part["type"].as_str() {
                    Some("text") => {
                        if let Some(text) = part["text"].as_str().filter(|t| !t.is_empty()) {
                            out.push_back(Ok(StreamEvent::TextDelta(text.to_owned())));
                        }
                    }
                    Some("thinking") => {
                        if let Some(parts) = self.kept_list("content") {
                            let text = add_thinking(parts, part);
                            if !text.is_empty() {
                                out.push_back(Ok(StreamEvent::ReasoningDelta(text)));
                            }
                        }
                    }
                    _ => {}
                }
            }
            // `reasoning` alone (Ollama, vLLM) is only shown: nobody asks for it back.
            if let Some(more) = delta["reasoning_content"]
                .as_str()
                .filter(|r| !r.is_empty())
                && let Value::String(all) = self
                    .fields
                    .message
                    .entry("reasoning_content")
                    .or_insert_with(|| json!(""))
            {
                all.push_str(more);
            }
            for detail in delta["reasoning_details"].as_array().into_iter().flatten() {
                if let Some(details) = self.kept_list("reasoning_details") {
                    add_detail(details, detail);
                }
            }
            let reasoning = ["reasoning", "reasoning_content"]
                .iter()
                .find_map(|k| delta.get(*k).and_then(Value::as_str))
                .filter(|r| !r.is_empty());
            if let Some(r) = reasoning {
                out.push_back(Ok(StreamEvent::ReasoningDelta(r.to_owned())));
            }
            for call in delta
                .get("tool_calls")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let id = call
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty());
                let function = &call["function"];
                let fn_name = function.get("name").and_then(Value::as_str);
                let index = match call.get("index").and_then(Value::as_u64) {
                    Some(index) => index,
                    None => self.index_without_field(id, fn_name),
                };
                if let Some(extra) = call.get("extra_content").filter(|e| !e.is_null()) {
                    self.extras.insert(index, extra.clone());
                }
                let entry = self.calls.entry(index).or_default();
                if let Some(id) = id {
                    id.clone_into(&mut entry.0);
                }
                if let Some(name) = fn_name.filter(|n| !n.is_empty()) {
                    if entry.1.is_empty() {
                        name.clone_into(&mut entry.1);
                    } else if name != entry.1 {
                        entry.1.push_str(name);
                    }
                }
                if let Some(args) = function.get("arguments") {
                    match args {
                        Value::String(s) => entry.2.push_str(s),
                        // Some servers send arguments as an object rather than a JSON string.
                        other if !other.is_null() => entry.2.push_str(&other.to_string()),
                        _ => {}
                    }
                }
            }
            if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
                self.finish = Some(match reason {
                    "stop" => FinishReason::EndTurn,
                    "tool_calls" | "function_call" => FinishReason::ToolUse,
                    "length" => FinishReason::MaxTokens,
                    other => FinishReason::Other(other.to_owned()),
                });
            }
        }
        if let Some(usage) = v.get("usage").filter(|u| u.is_object()) {
            let n = |k: &str| usage.get(k).and_then(Value::as_u64).unwrap_or(0);
            self.last_usage = Some(Usage {
                input_tokens: n("prompt_tokens"),
                output_tokens: n("completion_tokens"),
                cached_input_tokens: usage
                    .pointer("/prompt_tokens_details/cached_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                cache_write_input_tokens: 0,
            });
        }
    }

    fn finish(&mut self, out: &mut VecDeque<Result<StreamEvent, ProviderError>>) {
        // Servers that omit `[DONE]` still end cleanly, after a `finish_reason`. With neither, the connection was
        // closed in the middle of the answer: half an answer, or half a tool call, must not pass for a whole one.
        if !self.flushed && self.finish.is_none() {
            self.flushed = true;
            if let Some(usage) = self.last_usage.take() {
                out.push_back(Ok(StreamEvent::Usage(usage)));
            }
            out.push_back(Err(ProviderError::Protocol(
                "the stream ended before the response was complete".into(),
            )));
            return;
        }
        self.flush(out);
    }
}

#[cfg(test)]
mod image_tests {
    use super::*;
    use crate::{ContentBlock, Message, Role};

    #[test]
    fn images_go_as_content_parts_after_the_text() {
        let png = b"\x89PNG\r\n\x1a\nrest";
        let req = ChatRequest {
            model: "m".into(),
            system: String::new(),
            messages: vec![Message {
                role: Role::User,
                content: vec![
                    ContentBlock::image(png).expect("image"),
                    ContentBlock::Text {
                        text: "what's this?".into(),
                    },
                ],
            }],
            tools: Vec::new(),
            max_output_tokens: 10,
            effort: None,
        };
        let body = request_body(&req, OpenAiFlavor::Compatible, "p");
        assert_eq!(
            body["messages"][0]["content"],
            serde_json::json!([
                {"type": "text", "text": "what's this?"},
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,iVBORw0KGgpyZXN0"}},
            ])
        );
    }
}
