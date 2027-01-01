//! The fallback tool protocol, for models without working native tool calls: the tools are described in the
//! system prompt, the model writes `<tool_call>{"name": …, "arguments": {…}}</tool_call>` in its answer, and
//! results go back as `<tool_result>` text. [`TextTools`] wraps any provider, so the agent loop sees ordinary
//! `ToolCall` events either way.
//!
//! The format is the one many open models were trained on (Hermes, Qwen), and close to what most others
//! produce when asked. The parser is lenient: a code fence inside the tags, `parameters` or `input` instead of
//! `arguments`, arguments as a JSON string, several calls in one block, and a missing closing tag at the end.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use futures_util::StreamExt;
use futures_util::stream;
use serde_json::{Map, Value, json};

use crate::{
    ChatRequest, ContentBlock, EventStream, FinishReason, LlmProvider, Message, ProviderError,
    Role, StreamEvent, ToolDef,
};

const OPEN: &str = "<tool_call>";
const CLOSE: &str = "</tool_call>";

/// Call markers the parser accepts: ours, and the syntax a model family was trained on, which it tends to fall
/// back to (Gemma 4: `<|tool_call>call:read_file{"path": "a.rs"}<tool_call|>`).
const MARKERS: &[(&str, &str)] = &[(OPEN, CLOSE), ("<|tool_call>", "<tool_call|>")];

/// When [`TextTools`] uses the text protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextToolsMode {
    /// Always (`supports_tools = false`).
    Always,
    /// Native tool calls until the server rejects a request for having tools; the text protocol from then on.
    OnRejection,
}

/// A provider that speaks the fallback tool protocol to `inner`.
#[derive(Debug)]
pub struct TextTools {
    inner: Arc<dyn LlmProvider>,
    mode: TextToolsMode,
    switched: Arc<AtomicBool>,
}

impl TextTools {
    pub fn new(inner: Arc<dyn LlmProvider>, mode: TextToolsMode) -> Self {
        Self {
            inner,
            mode,
            switched: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Whether requests with tools now go through the text protocol.
    pub fn using_text(&self) -> bool {
        self.mode == TextToolsMode::Always || self.switched.load(Ordering::Relaxed)
    }
}

impl LlmProvider for TextTools {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn stream(&self, request: ChatRequest) -> EventStream {
        if request.tools.is_empty() {
            return self.inner.stream(request);
        }
        if self.using_text() {
            return text_stream(&self.inner, request);
        }
        // Try native tool calls; if the server says the model can't take tools, switch for good.
        let inner = Arc::clone(&self.inner);
        let switched = Arc::clone(&self.switched);
        let mut native = self.inner.stream(request.clone());
        let started = async move {
            match native.next().await {
                Some(Err(ProviderError::Http { status, body, .. }))
                    if (400..500).contains(&status) && rejects_tools(&body) =>
                {
                    switched.store(true, Ordering::Relaxed);
                    text_stream(&inner, request)
                }
                Some(first) => stream::iter([first]).chain(native).boxed(),
                None => stream::empty().boxed(),
            }
        };
        stream::once(started).flatten().boxed()
    }
}

/// Whether an error body says the model or server doesn't take tools: Ollama ("does not support tools"),
/// llama.cpp ("tools param requires --jinja flag"), vLLM ("--enable-auto-tool-choice and --tool-call-parser").
pub fn rejects_tools(body: &str) -> bool {
    let body = body.to_lowercase();
    body.contains("tool")
        && [
            "not support",
            "unsupported",
            "--jinja",
            "tool-call-parser",
            "enable-auto-tool-choice",
        ]
        .iter()
        .any(|hint| body.contains(hint))
}

fn text_stream(inner: &Arc<dyn LlmProvider>, request: ChatRequest) -> EventStream {
    let request = to_text_request(request);
    let parser = Arc::new(Mutex::new(Parser::default()));
    let at_end = Arc::clone(&parser);
    let events = inner.stream(request).flat_map(move |item| {
        let Ok(mut parser) = parser.lock() else {
            return stream::iter(vec![item]);
        };
        let out: Vec<Result<StreamEvent, ProviderError>> = match item {
            Ok(StreamEvent::TextDelta(text)) => parser.feed(&text).into_iter().map(Ok).collect(),
            Ok(StreamEvent::Finish(reason)) => {
                let mut out: Vec<_> = parser.finish().into_iter().map(Ok).collect();
                let reason = match reason {
                    FinishReason::EndTurn if parser.calls > 0 => FinishReason::ToolUse,
                    other => other,
                };
                out.push(Ok(StreamEvent::Finish(reason)));
                out
            }
            other => vec![other],
        };
        stream::iter(out)
    });
    // A stream that ends without a Finish event still gets what was held back.
    let rest = stream::once(async move {
        let out: Vec<Result<StreamEvent, ProviderError>> = at_end
            .lock()
            .map(|mut p| p.finish().into_iter().map(Ok).collect())
            .unwrap_or_default();
        stream::iter(out)
    })
    .flatten();
    events.chain(rest).boxed()
}

/// The request with its tools moved into the system prompt and its tool calls and results turned into text.
pub fn to_text_request(mut request: ChatRequest) -> ChatRequest {
    let tools = std::mem::take(&mut request.tools);
    let mut system = request.system;
    if !system.is_empty() {
        system.push_str("\n\n");
    }
    system.push_str(&tools_prompt(&tools));
    request.system = system;

    let mut names: HashMap<String, String> = HashMap::new();
    request.messages = request
        .messages
        .into_iter()
        .map(|message| {
            let mut text = String::new();
            let mut others = Vec::new();
            for block in message.content {
                match block {
                    ContentBlock::Text { text: t } => text.push_str(&t),
                    ContentBlock::ToolUse { id, name, input } => {
                        // Written out by hand so `name` comes first whatever serde_json's map order.
                        let call = format!(
                            "{{\"name\": {}, \"arguments\": {input}}}",
                            Value::String(name.clone())
                        );
                        names.insert(id, name);
                        if !text.is_empty() && !text.ends_with('\n') {
                            text.push('\n');
                        }
                        text.push_str(&format!("{OPEN}\n{call}\n{CLOSE}\n"));
                    }
                    ContentBlock::ToolResult {
                        tool_use_id,
                        content,
                        is_error,
                    } => {
                        let name = names.get(&tool_use_id).map_or("", String::as_str);
                        let status = if is_error { " status=\"error\"" } else { "" };
                        text.push_str(&format!(
                            "<tool_result name=\"{name}\"{status}>\n{content}\n</tool_result>\n"
                        ));
                    }
                    image @ ContentBlock::Image { .. } => others.push(image),
                    // Another provider's reasoning; this protocol has no place for it.
                    ContentBlock::Thinking { .. }
                    | ContentBlock::RedactedThinking { .. }
                    | ContentBlock::Reasoning { .. }
                    | ContentBlock::ChatFields(_) => {}
                }
            }
            let mut content = others;
            if !text.is_empty() || content.is_empty() {
                content.insert(0, ContentBlock::Text { text });
            }
            Message {
                role: message.role,
                content,
            }
        })
        .collect();
    // Results come back in a user message; one with only results reads better with a short lead-in.
    for message in &mut request.messages {
        if message.role == Role::User
            && let Some(ContentBlock::Text { text }) = message.content.first_mut()
            && text.starts_with("<tool_result")
        {
            text.insert_str(0, "Results of your tool calls, in order:\n");
        }
    }
    request
}

fn tools_prompt(tools: &[ToolDef]) -> String {
    let mut out = String::from(
        "# Tools\n\n\
         To use a tool, write a block like this in your answer (one block per call; several calls are fine):\n\n\
         <tool_call>\n\
         {\"name\": \"tool_name\", \"arguments\": {\"parameter\": \"value\"}}\n\
         </tool_call>\n\n\
         The arguments are a JSON object matching the tool's parameters. After your last call, stop and write \
         nothing more: the results come back in the next message as <tool_result> blocks, in the order of your \
         calls. Use only the tools below. When you need no tool, answer normally without any block.\n",
    );
    for tool in tools {
        let schema = serde_json::to_string(&tool.input_schema).unwrap_or_default();
        out.push_str(&format!(
            "\n## {}\n{}\nParameters (JSON Schema): {schema}\n",
            tool.name,
            tool.description.trim()
        ));
    }
    out
}

/// Splits streamed text into answer text and tool calls.
#[derive(Debug, Default)]
struct Parser {
    buf: String,
    /// The closing marker of the call being read, if one is.
    in_call: Option<&'static str>,
    calls: usize,
}

impl Parser {
    fn feed(&mut self, text: &str) -> Vec<StreamEvent> {
        self.buf.push_str(text);
        let mut out = Vec::new();
        loop {
            if let Some(close) = self.in_call {
                let Some(end) = self.buf.find(close) else {
                    break;
                };
                let raw: String = self.buf.drain(..end + close.len()).collect();
                self.in_call = None;
                out.extend(self.calls_from(&raw[..end]));
            } else if let Some((start, open, close)) = MARKERS
                .iter()
                .filter_map(|(open, close)| self.buf.find(open).map(|i| (i, *open, *close)))
                .min_by_key(|(i, _, _)| *i)
            {
                let before: String = self.buf.drain(..start + open.len()).collect();
                push_text(&mut out, &before[..start]);
                self.in_call = Some(close);
            } else {
                // Keep back a tail that could be the start of an opening marker.
                let keep = MARKERS
                    .iter()
                    .filter_map(|(open, _)| {
                        (1..open.len())
                            .rev()
                            .find(|&n| self.buf.ends_with(&open[..n]))
                    })
                    .max()
                    .unwrap_or(0);
                let cut = self.buf.len() - keep;
                let text: String = self.buf.drain(..cut).collect();
                push_text(&mut out, &text);
                break;
            }
        }
        out
    }

    /// What's left at the end of the response: an unclosed call (models often stop before the closing tag) or
    /// text.
    fn finish(&mut self) -> Vec<StreamEvent> {
        let rest = std::mem::take(&mut self.buf);
        if self.in_call.take().is_some() {
            let rest = rest.trim();
            if rest.is_empty() {
                return Vec::new();
            }
            return self.calls_from(rest);
        }
        let mut out = Vec::new();
        push_text(&mut out, &rest);
        out
    }

    fn calls_from(&mut self, raw: &str) -> Vec<StreamEvent> {
        let calls = match parse_calls(raw) {
            Ok(calls) => calls,
            // A call the model got wrong becomes a call of a tool that doesn't exist, whose name says what
            // went wrong: the agent loop answers "unknown tool …" with the available tools, and the model
            // gets to try again.
            Err(why) => vec![(
                format!(
                    "(unreadable tool call: {why}; write {OPEN}{{\"name\": \"…\", \"arguments\": {{…}}}}{CLOSE})"
                ),
                json!({}),
            )],
        };
        calls
            .into_iter()
            .map(|(name, input)| {
                self.calls += 1;
                StreamEvent::ToolCall {
                    id: new_id(),
                    name,
                    input,
                }
            })
            .collect()
    }
}

fn push_text(out: &mut Vec<StreamEvent>, text: &str) {
    if !text.is_empty() {
        out.push(StreamEvent::TextDelta(text.to_owned()));
    }
}

/// The calls in one `<tool_call>` block: an object, an array of them, or objects one after another; or one
/// `call:NAME{arguments}` (Gemma's syntax, whose string quotes may be `<|"|>`).
fn parse_calls(raw: &str) -> Result<Vec<(String, Value)>, String> {
    let raw = strip_fence(raw.trim());
    if let Some(rest) = raw.strip_prefix("call:") {
        let split = rest.find(['{', ' ', '\n']).unwrap_or(rest.len());
        let (name, args) = rest.split_at(split);
        let args = args.trim().replace("<|\"|>", "\"");
        let args = if args.is_empty() {
            Value::Object(Map::new())
        } else {
            serde_json::from_str(&args)
                .or_else(|_| serde_json::from_str(&quote_bare_keys(&args)))
                .map_err(|e| format!("arguments aren't JSON ({e})"))?
        };
        return call_from(json!({"name": name, "arguments": args})).map(|call| vec![call]);
    }
    let values: Vec<Value> = serde_json::Deserializer::from_str(raw)
        .into_iter::<Value>()
        .collect::<Result<_, _>>()
        .map_err(|e| format!("not JSON ({e})"))?;
    let mut calls = Vec::new();
    for value in values {
        match value {
            Value::Array(items) => {
                for item in items {
                    calls.push(call_from(item)?);
                }
            }
            other => calls.push(call_from(other)?),
        }
    }
    if calls.is_empty() {
        return Err("empty".into());
    }
    Ok(calls)
}

fn call_from(value: Value) -> Result<(String, Value), String> {
    let Value::Object(mut map) = value else {
        return Err("not a JSON object".into());
    };
    let name = match map.remove("name") {
        Some(Value::String(name)) if !name.trim().is_empty() => name.trim().to_owned(),
        _ => return Err("no \"name\"".into()),
    };
    let args = ["arguments", "parameters", "input", "args"]
        .iter()
        .find_map(|key| map.remove(*key))
        .unwrap_or_else(|| Value::Object(Map::new()));
    let args = match args {
        // Some models write the arguments as a JSON string, the way OpenAI's wire format carries them.
        Value::String(s) => {
            serde_json::from_str(&s).map_err(|e| format!("arguments aren't JSON ({e})"))?
        }
        Value::Null => Value::Object(Map::new()),
        other => other,
    };
    if !args.is_object() {
        return Err("\"arguments\" isn't a JSON object".into());
    }
    Ok((name, args))
}

/// `{path: "a", n: 1}` as JSON: quotes the object keys written without quotes (Gemma's syntax).
fn quote_bare_keys(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    let mut chars = text.chars().peekable();
    let (mut in_string, mut escaped, mut expect_key) = (false, false, false);
    let mut in_object: Vec<bool> = Vec::new();
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            match c {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => {
                in_string = true;
                expect_key = false;
                out.push(c);
            }
            '{' | '[' => {
                in_object.push(c == '{');
                expect_key = c == '{';
                out.push(c);
            }
            '}' | ']' => {
                in_object.pop();
                expect_key = false;
                out.push(c);
            }
            // In a list, what follows a comma is a value (`true`), not a key.
            ',' => {
                expect_key = in_object.last().copied().unwrap_or(true);
                out.push(c);
            }
            c if expect_key && (c.is_alphabetic() || c == '_') => {
                let mut key = String::from(c);
                while let Some(&n) = chars.peek() {
                    if n.is_alphanumeric() || n == '_' || n == '-' {
                        key.push(n);
                        chars.next();
                    } else {
                        break;
                    }
                }
                out.push('"');
                out.push_str(&key);
                out.push('"');
                expect_key = false;
            }
            c => {
                if !c.is_whitespace() {
                    expect_key = false;
                }
                out.push(c);
            }
        }
    }
    out
}

fn strip_fence(raw: &str) -> &str {
    let Some(rest) = raw.strip_prefix("```") else {
        return raw;
    };
    let rest = rest.split_once('\n').map_or(rest, |(_, body)| body);
    rest.trim_end().strip_suffix("```").unwrap_or(rest).trim()
}

fn new_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = smith_util::now_nanos();
    format!("text_{nanos:x}_{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::{ScriptedProvider, Step};
    use crate::{FinishReason, Usage};

    fn feed_all(chunks: &[&str]) -> Vec<StreamEvent> {
        let mut p = Parser::default();
        let mut out: Vec<StreamEvent> = chunks.iter().flat_map(|c| p.feed(c)).collect();
        out.extend(p.finish());
        out
    }

    fn text_of(events: &[StreamEvent]) -> String {
        events
            .iter()
            .filter_map(|e| match e {
                StreamEvent::TextDelta(t) => Some(t.as_str()),
                _ => None,
            })
            .collect()
    }

    fn calls_of(events: &[StreamEvent]) -> Vec<(String, Value)> {
        events
            .iter()
            .filter_map(|e| match e {
                StreamEvent::ToolCall { name, input, .. } => Some((name.clone(), input.clone())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_call_split_across_chunks_anywhere() {
        let whole = "Let me look.\n<tool_call>\n{\"name\": \"read_file\", \"arguments\": {\"path\": \"a.rs\"}}\n</tool_call>";
        for cut in 1..whole.len() {
            let events = feed_all(&[&whole[..cut], &whole[cut..]]);
            assert_eq!(text_of(&events), "Let me look.\n", "cut at {cut}");
            assert_eq!(
                calls_of(&events),
                vec![("read_file".into(), json!({"path": "a.rs"}))],
                "cut at {cut}"
            );
        }
    }

    #[test]
    fn lenient_about_what_models_write() {
        let events = feed_all(&[
            "<tool_call>```json\n{\"name\": \"grep\", \"parameters\": {\"pattern\": \"x\"}}\n```</tool_call>",
            "<tool_call>{\"name\": \"glob\", \"arguments\": \"{\\\"pattern\\\": \\\"*.rs\\\"}\"}</tool_call>",
            "<tool_call>[{\"name\": \"a\"}, {\"name\": \"b\", \"arguments\": null}]</tool_call>",
            // Gemma's own syntax, as Gemma 4 falls back to it.
            "<|tool_call>call:read_file\n{\"path\":\"src/lib.rs\"}\n<tool_call|>",
            "<|tool_call>call:glob{pattern:<|\"|>*.rs<|\"|>}<tool_call|>",
            // No closing tag before the response ends.
            "<tool_call>{\"name\": \"shell\", \"arguments\": {\"command\": \"ls\"}}",
        ]);
        assert_eq!(
            calls_of(&events),
            vec![
                ("grep".into(), json!({"pattern": "x"})),
                ("glob".into(), json!({"pattern": "*.rs"})),
                ("a".into(), json!({})),
                ("b".into(), json!({})),
                ("read_file".into(), json!({"path": "src/lib.rs"})),
                ("glob".into(), json!({"pattern": "*.rs"})),
                ("shell".into(), json!({"command": "ls"})),
            ]
        );
        assert_eq!(text_of(&events), "");
    }

    #[test]
    fn bare_keys_get_quotes_and_strings_stay_as_they_are() {
        assert_eq!(
            quote_bare_keys(r#"{path: "a, b: c", n: 1, nested: {x_y: [true]}}"#),
            r#"{"path": "a, b: c", "n": 1, "nested": {"x_y": [true]}}"#
        );
        assert_eq!(
            quote_bare_keys("{a: [true, false, {b: null, c: 1}], d: 2}"),
            r#"{"a": [true, false, {"b": null, "c": 1}], "d": 2}"#
        );
        assert_eq!(
            quote_bare_keys(r#"{"already": "fine"}"#),
            r#"{"already": "fine"}"#
        );
    }

    #[test]
    fn text_that_only_looks_like_a_tag_is_kept() {
        let events = feed_all(&["a < b and <tool", "s> are <tool_", "c"]);
        assert_eq!(text_of(&events), "a < b and <tools> are <tool_c");
        assert!(calls_of(&events).is_empty());
    }

    #[test]
    fn a_broken_call_comes_back_as_an_unknown_tool_saying_why() {
        let events = feed_all(&["<tool_call>{\"name\": read_file}</tool_call>"]);
        let calls = calls_of(&events);
        assert_eq!(calls.len(), 1);
        assert!(
            calls[0].0.starts_with("(unreadable tool call: not JSON"),
            "{}",
            calls[0].0
        );
    }

    #[test]
    fn the_request_carries_tools_and_history_as_text() {
        let request = ChatRequest {
            model: "m".into(),
            system: "Be brief.".into(),
            messages: vec![
                Message::user_text("read a.rs"),
                Message {
                    role: Role::Assistant,
                    content: vec![
                        ContentBlock::Text {
                            text: "Reading.".into(),
                        },
                        ContentBlock::ToolUse {
                            id: "c1".into(),
                            name: "read_file".into(),
                            input: json!({"path": "a.rs"}),
                        },
                    ],
                },
                Message {
                    role: Role::User,
                    content: vec![ContentBlock::ToolResult {
                        tool_use_id: "c1".into(),
                        content: "fn main() {}".into(),
                        is_error: false,
                    }],
                },
            ],
            tools: vec![ToolDef {
                name: "read_file".into(),
                description: "Reads a file.".into(),
                input_schema: json!({"type": "object"}),
            }],
            max_output_tokens: 100,
            effort: None,
        };
        let r = to_text_request(request);
        assert!(r.tools.is_empty());
        assert!(r.system.starts_with("Be brief.\n\n# Tools"));
        assert!(r.system.contains(
            "## read_file\nReads a file.\nParameters (JSON Schema): {\"type\":\"object\"}"
        ));
        assert_eq!(
            r.messages[1].text(),
            "Reading.\n<tool_call>\n{\"name\": \"read_file\", \"arguments\": {\"path\":\"a.rs\"}}\n</tool_call>\n"
        );
        assert_eq!(
            r.messages[2].text(),
            "Results of your tool calls, in order:\n<tool_result name=\"read_file\">\nfn main() {}\n</tool_result>\n"
        );
    }

    fn usage() -> StreamEvent {
        StreamEvent::Usage(Usage {
            input_tokens: 1,
            output_tokens: 1,
            cached_input_tokens: 0,
            cache_write_input_tokens: 0,
        })
    }

    fn request() -> ChatRequest {
        ChatRequest {
            model: "m".into(),
            system: String::new(),
            messages: vec![Message::user_text("hi")],
            tools: vec![ToolDef {
                name: "glob".into(),
                description: "Finds files.".into(),
                input_schema: json!({"type": "object"}),
            }],
            max_output_tokens: 100,
            effort: None,
        }
    }

    async fn collect(stream: EventStream) -> Vec<Result<StreamEvent, ProviderError>> {
        stream.collect().await
    }

    #[tokio::test]
    async fn a_text_call_ends_the_turn_as_a_tool_use() {
        let inner = Arc::new(ScriptedProvider::new([Step::Events(vec![
            StreamEvent::TextDelta("<tool_call>{\"name\": \"glob\"".into()),
            StreamEvent::TextDelta(", \"arguments\": {\"pattern\": \"*\"}}</tool_call>".into()),
            usage(),
            StreamEvent::Finish(FinishReason::EndTurn),
        ])]));
        let p = TextTools::new(inner.clone(), TextToolsMode::Always);
        let events: Vec<StreamEvent> = collect(p.stream(request()))
            .await
            .into_iter()
            .map(|e| e.expect("event"))
            .collect();
        assert_eq!(
            calls_of(&events),
            vec![("glob".into(), json!({"pattern": "*"}))]
        );
        assert_eq!(
            events.last(),
            Some(&StreamEvent::Finish(FinishReason::ToolUse))
        );
        assert!(inner.requests()[0].tools.is_empty());
    }

    #[tokio::test]
    async fn switches_to_text_when_the_server_rejects_tools() {
        let rejection = ProviderError::Http {
            url: "http://localhost:11434/v1/chat/completions".into(),
            status: 400,
            body: "{\"error\":\"registry.ollama.ai/library/gemma3:4b does not support tools\"}"
                .into(),
        };
        let inner = Arc::new(ScriptedProvider::new([
            Step::Fail(rejection),
            Step::text("hello"),
            Step::text("again"),
        ]));
        let p = TextTools::new(inner.clone(), TextToolsMode::OnRejection);
        assert!(!p.using_text());
        let first = collect(p.stream(request())).await;
        assert_eq!(first[0], Ok(StreamEvent::TextDelta("hello".into())));
        assert!(p.using_text());
        collect(p.stream(request())).await;
        let requests = inner.requests();
        assert!(!requests[0].tools.is_empty(), "native first");
        assert!(requests[1].tools.is_empty() && requests[1].system.contains("<tool_call>"));
        assert!(requests[2].tools.is_empty(), "and text from then on");
    }

    #[tokio::test]
    async fn other_errors_pass_through() {
        let inner = Arc::new(ScriptedProvider::new([Step::Fail(ProviderError::Http {
            url: "u".into(),
            status: 400,
            body: "context length exceeded".into(),
        })]));
        let p = TextTools::new(inner, TextToolsMode::OnRejection);
        let out = collect(p.stream(request())).await;
        assert!(matches!(out[0], Err(ProviderError::Http { .. })));
        assert!(!p.using_text());
    }

    #[test]
    fn tool_rejections_are_recognized() {
        assert!(rejects_tools("model does not support tools"));
        assert!(rejects_tools("tools param requires --jinja flag"));
        assert!(rejects_tools(
            "\"auto\" tool choice requires --enable-auto-tool-choice and --tool-call-parser to be set"
        ));
        assert!(!rejects_tools("context length exceeded"));
        assert!(!rejects_tools("unsupported image type"));
    }
}
