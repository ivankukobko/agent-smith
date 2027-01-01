//! Provider adapters against a fake HTTP server replaying SSE: hand-written from the documented wire formats, and
//! recorded from LM Studio (`fixtures/lmstudio`).

use futures_util::StreamExt;
use serde_json::json;
use smith_config::{ProviderConfig, ProviderKind, Secret, SecretError, SecretRef};
use smith_providers::{
    ChatFields, ChatRequest, ContentBlock, EventStream, FinishReason, HttpOptions, LlmProvider,
    Message, ProviderError, Role, StreamEvent, ToolDef, Usage, build_provider,
};
use smith_testkit::{FakeServer, Reply};

fn key(_: &SecretRef) -> Result<Secret, SecretError> {
    "${env:K}"
        .parse::<SecretRef>()?
        .resolve_with(|_| Some("test-key".into()))
}

fn provider(kind: ProviderKind, url: &str, with_key: bool) -> std::sync::Arc<dyn LlmProvider> {
    provider_with_api(kind, url, with_key, None)
}

fn provider_with_api(
    kind: ProviderKind,
    url: &str,
    with_key: bool,
    api: Option<smith_config::WireApi>,
) -> std::sync::Arc<dyn LlmProvider> {
    let cfg = ProviderConfig {
        base_url: Some(url.to_owned()),
        api_key: with_key.then(|| SecretRef::Env("K".into())),
        api,
        ..ProviderConfig::new(kind)
    };
    let opts = HttpOptions {
        max_retries: 2,
        ..HttpOptions::default()
    };
    build_provider("p", &cfg, opts, key).expect("provider")
}

fn request() -> ChatRequest {
    ChatRequest {
        effort: None,
        model: "m1".into(),
        system: "be brief".into(),
        messages: vec![
            Message::user_text("hi"),
            Message {
                role: Role::Assistant,
                content: vec![
                    ContentBlock::Text {
                        text: "let me look".into(),
                    },
                    ContentBlock::ToolUse {
                        id: "c1".into(),
                        name: "read_file".into(),
                        input: json!({"path": "a"}),
                    },
                ],
            },
            Message {
                role: Role::User,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: "c1".into(),
                    content: "nope".into(),
                    is_error: true,
                }],
            },
        ],
        tools: vec![ToolDef {
            name: "read_file".into(),
            description: "Read".into(),
            input_schema: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
        }],
        max_output_tokens: 1000,
    }
}

async fn collect(s: EventStream) -> Vec<Result<StreamEvent, ProviderError>> {
    s.collect().await
}

fn ok(events: Vec<Result<StreamEvent, ProviderError>>) -> Vec<StreamEvent> {
    events.into_iter().map(|e| e.expect("no error")).collect()
}

const OPENAI_SSE: &str = concat!(
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Hel\"}}]}\n\n",
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"lo\"}}]}\n\n",
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"grep\",\"arguments\":\"\"}}]}}]}\n\n",
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"{\\\"pattern\\\":\"}}]}}]}\n\n",
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"fn main\\\"}\"}}]}}]}\n\n",
    "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
    "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":120,\"completion_tokens\":30,\"prompt_tokens_details\":{\"cached_tokens\":100}}}\n\n",
    "data: [DONE]\n\n",
);

#[tokio::test]
async fn openai_compatible_streams_text_tool_calls_and_usage() {
    let server = FakeServer::start(vec![Reply::sse(OPENAI_SSE)])
        .await
        .expect("server");
    let p = provider(
        ProviderKind::OpenaiCompatible,
        &format!("{}/v1/", server.url),
        false,
    );
    let events = ok(collect(p.stream(request())).await);
    assert_eq!(
        events,
        vec![
            StreamEvent::TextDelta("Hel".into()),
            StreamEvent::TextDelta("lo".into()),
            StreamEvent::Usage(Usage {
                input_tokens: 120,
                output_tokens: 30,
                cached_input_tokens: 100,
                cache_write_input_tokens: 0,
            }),
            StreamEvent::ToolCall {
                id: "call_1".into(),
                name: "grep".into(),
                input: json!({"pattern": "fn main"})
            },
            StreamEvent::Finish(FinishReason::ToolUse),
        ]
    );

    let reqs = server.requests();
    assert_eq!(reqs.len(), 1);
    let r = &reqs[0];
    assert_eq!(
        (r.method.as_str(), r.path.as_str()),
        ("POST", "/v1/chat/completions")
    );
    assert_eq!(r.header("authorization"), None, "no key configured");
    let body = r.json();
    assert_eq!(body["model"], "m1");
    assert_eq!(body["max_tokens"], 1000);
    assert_eq!(body["stream"], true);
    assert_eq!(body["tools"][0]["function"]["name"], "read_file");
    let msgs = body["messages"].as_array().expect("messages");
    assert_eq!(msgs[0], json!({"role": "system", "content": "be brief"}));
    assert_eq!(msgs[1], json!({"role": "user", "content": "hi"}));
    assert_eq!(msgs[2]["content"], "let me look");
    assert_eq!(
        msgs[2]["tool_calls"][0]["function"]["arguments"],
        "{\"path\":\"a\"}"
    );
    assert_eq!(
        msgs[3],
        json!({"role": "tool", "tool_call_id": "c1", "content": "Error: nope"})
    );
}

#[tokio::test]
async fn openai_proper_sends_key_and_max_completion_tokens() {
    let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
    let server = FakeServer::start(vec![Reply::sse(sse)])
        .await
        .expect("server");
    let p = provider(ProviderKind::Openai, &server.url, true);
    let events = ok(collect(p.stream(request())).await);
    assert_eq!(
        events,
        vec![
            StreamEvent::TextDelta("ok".into()),
            StreamEvent::Finish(FinishReason::EndTurn)
        ]
    );
    let r = &server.requests()[0];
    assert_eq!(r.header("authorization"), Some("Bearer test-key"));
    let body = r.json();
    assert_eq!(body["max_completion_tokens"], 1000);
    assert!(body.get("max_tokens").is_none());
}

#[tokio::test]
async fn openai_missing_done_and_bad_arguments_still_finish() {
    let sse = "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"name\":\"glob\",\"arguments\":\"{oops\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n";
    let server = FakeServer::start(vec![Reply::sse(sse)])
        .await
        .expect("server");
    let p = provider(ProviderKind::OpenaiCompatible, &server.url, false);
    let events = ok(collect(p.stream(request())).await);
    assert_eq!(
        events,
        vec![
            StreamEvent::ToolCall {
                id: "call_0".into(),
                name: "glob".into(),
                input: json!("{oops")
            },
            StreamEvent::Finish(FinishReason::ToolUse),
        ]
    );
}

#[tokio::test]
async fn openai_tool_calls_without_index_stay_separate() {
    // Two calls in separate chunks, neither with `index`: the second must not overwrite the first.
    let sse = concat!(
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"id\":\"a\",\"function\":{\"name\":\"glob\",\"arguments\":\"{\\\"pattern\\\":\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"function\":{\"arguments\":\"\\\"*.rs\\\"}\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"id\":\"b\",\"function\":{\"name\":\"grep\",\"arguments\":\"{\\\"pattern\\\":\\\"x\\\"}\"}}]}}]}\n\n",
        "data: [DONE]\n\n",
    );
    let server = FakeServer::start(vec![Reply::sse(sse)])
        .await
        .expect("server");
    let p = provider(ProviderKind::OpenaiCompatible, &server.url, false);
    let events = ok(collect(p.stream(request())).await);
    assert_eq!(
        events,
        vec![
            StreamEvent::ToolCall {
                id: "a".into(),
                name: "glob".into(),
                input: json!({"pattern": "*.rs"})
            },
            StreamEvent::ToolCall {
                id: "b".into(),
                name: "grep".into(),
                input: json!({"pattern": "x"})
            },
            StreamEvent::Finish(FinishReason::ToolUse),
        ]
    );
}

#[tokio::test]
async fn anthropic_request_survives_bad_tool_input_and_blank_text() {
    let server = FakeServer::start(vec![Reply::sse(ANTHROPIC_SSE)])
        .await
        .expect("server");
    let p = provider(ProviderKind::Anthropic, &server.url, true);
    let mut req = request();
    req.messages[1].content = vec![
        ContentBlock::Text { text: " \n".into() },
        ContentBlock::ToolUse {
            id: "c1".into(),
            name: "read_file".into(),
            input: json!("{oops"),
        },
    ];
    let _ = collect(p.stream(req)).await;
    let body = server.requests()[0].json();
    assert_eq!(
        body["messages"][1]["content"],
        json!([{"type": "tool_use", "id": "c1", "name": "read_file", "input": {"_raw": "{oops"}}])
    );
}

const ANTHROPIC_SSE: &str = concat!(
    "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":20,\"cache_creation_input_tokens\":5,\"cache_read_input_tokens\":100,\"output_tokens\":1}}}\n\n",
    "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
    "event: ping\ndata: {\"type\":\"ping\"}\n\n",
    "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Looking\"}}\n\n",
    "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
    "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"read_file\",\"input\":{}}}\n\n",
    "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\": \"}}\n\n",
    "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"\\\"src/main.rs\\\"}\"}}\n\n",
    "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
    "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":42}}\n\n",
    "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
);

#[tokio::test]
async fn anthropic_streams_and_builds_cached_request() {
    let server = FakeServer::start(vec![Reply::sse(ANTHROPIC_SSE)])
        .await
        .expect("server");
    let p = provider(ProviderKind::Anthropic, &server.url, true);
    let events = ok(collect(p.stream(request())).await);
    assert_eq!(
        events,
        vec![
            StreamEvent::Usage(Usage {
                input_tokens: 125,
                output_tokens: 0,
                cached_input_tokens: 100,
                cache_write_input_tokens: 5,
            }),
            StreamEvent::TextDelta("Looking".into()),
            StreamEvent::ToolCall {
                id: "toolu_1".into(),
                name: "read_file".into(),
                input: json!({"path": "src/main.rs"})
            },
            StreamEvent::Usage(Usage {
                input_tokens: 0,
                output_tokens: 42,
                cached_input_tokens: 0,
                cache_write_input_tokens: 0,
            }),
            StreamEvent::Finish(FinishReason::ToolUse),
        ]
    );
    let r = &server.requests()[0];
    assert_eq!(r.path, "/v1/messages");
    assert_eq!(r.header("x-api-key"), Some("test-key"));
    assert_eq!(r.header("anthropic-version"), Some("2023-06-01"));
    let body = r.json();
    assert_eq!(body["max_tokens"], 1000);
    assert_eq!(body["system"][0]["cache_control"]["type"], "ephemeral");
    assert_eq!(body["tools"][0]["cache_control"]["type"], "ephemeral");
    assert_eq!(body["messages"][1]["content"][1]["type"], "tool_use");
    assert_eq!(
        body["messages"][2]["content"][0],
        json!({"type": "tool_result", "tool_use_id": "c1", "content": "nope", "is_error": true})
    );
}

#[tokio::test]
async fn anthropic_error_event_and_truncated_stream() {
    let err_sse = "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\n";
    let cut_sse = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":1}}}\n\n";
    let server = FakeServer::start(vec![Reply::sse(err_sse), Reply::sse(cut_sse)])
        .await
        .expect("server");
    let p = provider(ProviderKind::Anthropic, &server.url, true);
    let events = collect(p.stream(request())).await;
    assert_eq!(
        events.last(),
        Some(&Err(ProviderError::Api("Overloaded".into())))
    );
    let events = collect(p.stream(request())).await;
    assert!(
        matches!(events.last(), Some(Err(ProviderError::Protocol(_)))),
        "{events:?}"
    );
}

#[tokio::test]
async fn retries_429_then_succeeds_and_reports_4xx() {
    let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\ndata: [DONE]\n\n";
    let server = FakeServer::start(vec![
        Reply::status(429, "{\"error\":\"slow down\"}").header("retry-after", "0"),
        Reply::sse(sse),
        Reply::status(400, "{\"error\":{\"message\":\"bad model\"}}"),
    ])
    .await
    .expect("server");
    let p = provider(ProviderKind::OpenaiCompatible, &server.url, false);
    let events = ok(collect(p.stream(request())).await);
    assert_eq!(events[0], StreamEvent::TextDelta("ok".into()));
    assert_eq!(server.requests().len(), 2);

    let events = collect(p.stream(request())).await;
    match &events[..] {
        [
            Err(ProviderError::Http {
                status: 400, body, ..
            }),
        ] => assert!(body.contains("bad model")),
        other => panic!("unexpected {other:?}"),
    }
}

#[tokio::test]
async fn connection_refused_is_a_network_error() {
    let url = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        format!("http://{}", l.local_addr().expect("addr"))
    };
    let cfg = ProviderConfig {
        base_url: Some(url),
        ..ProviderConfig::new(ProviderKind::OpenaiCompatible)
    };
    let opts = HttpOptions {
        max_retries: 0,
        ..HttpOptions::default()
    };
    let p = build_provider("p", &cfg, opts, key).expect("provider");
    let events = collect(p.stream(request())).await;
    assert!(
        matches!(&events[..], [Err(ProviderError::Network(_))]),
        "{events:?}"
    );
}

#[test]
fn build_requires_keys_for_hosted_providers() {
    for kind in [
        ProviderKind::Anthropic,
        ProviderKind::Openai,
        ProviderKind::Gemini,
    ] {
        let cfg = ProviderConfig {
            ..ProviderConfig::new(kind)
        };
        let err = build_provider("x", &cfg, HttpOptions::default(), key).expect_err("needs key");
        assert!(
            err.to_string().contains("providers.x needs api_key"),
            "{err}"
        );
    }
    let cfg = ProviderConfig {
        ..ProviderConfig::new(ProviderKind::OpenaiCompatible)
    };
    assert!(
        build_provider("x", &cfg, HttpOptions::default(), key).is_err(),
        "base_url required"
    );
    let missing = |_: &SecretRef| Err(SecretError::EnvMissing("K".into()));
    let cfg = ProviderConfig {
        api_key: Some(SecretRef::Env("K".into())),
        ..ProviderConfig::new(ProviderKind::Anthropic)
    };
    let err = build_provider("x", &cfg, HttpOptions::default(), missing).expect_err("unresolved");
    assert!(err.to_string().contains("K is not set"), "{err}");
}

#[tokio::test]
async fn openai_reasoning_fields_are_decoded() {
    let sse = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"\",\"reasoning\":\"Think\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"ing\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"4\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n",
    );
    let server = FakeServer::start(vec![Reply::sse(sse)])
        .await
        .expect("server");
    let p = provider(ProviderKind::OpenaiCompatible, &server.url, false);
    let events = ok(collect(p.stream(request())).await);
    let mut kept = ChatFields {
        from: "p/m1".into(),
        ..ChatFields::default()
    };
    kept.message
        .insert("reasoning_content".into(), "ing".into());
    assert_eq!(
        events,
        vec![
            StreamEvent::ReasoningDelta("Think".into()),
            StreamEvent::ReasoningDelta("ing".into()),
            StreamEvent::TextDelta("4".into()),
            StreamEvent::Thinking(ContentBlock::ChatFields(kept)),
            StreamEvent::Finish(FinishReason::EndTurn),
        ]
    );
}

#[tokio::test]
async fn a_server_that_never_answers_times_out_without_retrying() {
    let server = FakeServer::start(vec![
        Reply::sse("data: [DONE]\n\n").delayed(std::time::Duration::from_secs(5)),
    ])
    .await
    .expect("server");
    let cfg = ProviderConfig {
        base_url: Some(server.url.clone()),
        ..ProviderConfig::new(ProviderKind::OpenaiCompatible)
    };
    let opts = HttpOptions {
        idle_timeout: std::time::Duration::from_millis(300),
        max_retries: 2,
        ..HttpOptions::default()
    };
    let p = build_provider("p", &cfg, opts, key).expect("provider");
    let started = std::time::Instant::now();
    let events = collect(p.stream(request())).await;
    assert!(started.elapsed() < std::time::Duration::from_secs(3));
    match &events[..] {
        [Err(ProviderError::Network(msg))] => assert!(msg.contains("no response"), "{msg}"),
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(server.requests().len(), 1, "not retried");
}

#[tokio::test]
async fn a_huge_error_body_is_cut() {
    let server = FakeServer::start(vec![Reply::status(400, &"e".repeat(1_000_000))])
        .await
        .expect("server");
    let p = provider(ProviderKind::OpenaiCompatible, &server.url, false);
    match &collect(p.stream(request())).await[..] {
        [Err(ProviderError::Http { body, .. })] => assert!(body.len() < 2100, "{}", body.len()),
        other => panic!("unexpected {other:?}"),
    }
}

/// Effort goes out as each API names it, and not at all when unset (the model's default).
#[tokio::test]
async fn effort_is_sent_in_each_providers_own_terms() {
    use smith_config::Effort;
    let sent = |kind: ProviderKind, sse: &'static str, effort: Option<Effort>| async move {
        let server = FakeServer::start(vec![Reply::sse(sse)])
            .await
            .expect("server");
        let p = provider(kind, &format!("{}/v1/", server.url), true);
        let mut req = request();
        req.effort = effort;
        collect(p.stream(req)).await;
        server.requests()[0].json()
    };
    let compatible = ProviderKind::OpenaiCompatible;
    assert!(
        sent(compatible, OPENAI_SSE, None)
            .await
            .get("reasoning_effort")
            .is_none()
    );
    assert_eq!(
        sent(compatible, OPENAI_SSE, Some(Effort::Off)).await["reasoning_effort"],
        "none"
    );
    assert_eq!(
        sent(ProviderKind::Openai, OPENAI_SSE, Some(Effort::High)).await["reasoning_effort"],
        "high"
    );
    let anthropic = ProviderKind::Anthropic;
    assert!(
        sent(anthropic, ANTHROPIC_SSE, None)
            .await
            .get("output_config")
            .is_none()
    );
    assert_eq!(
        sent(anthropic, ANTHROPIC_SSE, Some(Effort::Medium)).await["output_config"],
        json!({"effort": "medium"})
    );
    assert_eq!(
        sent(anthropic, ANTHROPIC_SSE, Some(Effort::Off)).await["output_config"]["effort"],
        "low",
        "Claude can't switch thinking off"
    );
}

const ANTHROPIC_THINKING_SSE: &str = concat!(
    "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":10}}}\n\n",
    "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\",\"signature\":\"\"}}\n\n",
    "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"Check the file\"}}\n\n",
    "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"sig-abc\"}}\n\n",
    "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
    "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"redacted_thinking\",\"data\":\"enc-xyz\"}}\n\n",
    "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
    "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":2,\"content_block\":{\"type\":\"text\",\"text\":\"Done\"}}\n\n",
    "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":2}\n\n",
    "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":5}}\n\n",
    "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
);

/// Thinking streams as reasoning text and arrives whole with its signature; it goes back unchanged, only in
/// assistant turns, and current models are asked for adaptive thinking with a readable summary.
#[tokio::test]
async fn anthropic_thinking_is_kept_and_sent_back() {
    let server = FakeServer::start(vec![Reply::sse(ANTHROPIC_THINKING_SSE)])
        .await
        .expect("server");
    let p = provider(ProviderKind::Anthropic, &server.url, true);
    let mut req = request();
    req.model = "claude-opus-5-5".into();
    req.messages[1].content.insert(
        0,
        ContentBlock::Thinking {
            thinking: String::new(),
            signature: "old-sig".into(),
        },
    );
    req.messages[2]
        .content
        .push(ContentBlock::RedactedThinking {
            data: "stray".into(),
        });
    let events = ok(collect(p.stream(req)).await);
    assert!(events.contains(&StreamEvent::ReasoningDelta("Check the file".into())));
    assert!(
        events.contains(&StreamEvent::Thinking(ContentBlock::Thinking {
            thinking: "Check the file".into(),
            signature: "sig-abc".into(),
        }))
    );
    assert!(
        events.contains(&StreamEvent::Thinking(ContentBlock::RedactedThinking {
            data: "enc-xyz".into()
        }))
    );
    let body = server.requests()[0].json();
    assert_eq!(
        body["thinking"],
        json!({"type": "adaptive", "display": "summarized"})
    );
    assert_eq!(
        body["messages"][1]["content"][0],
        json!({"type": "thinking", "thinking": "", "signature": "old-sig"}),
        "empty text kept: the signature carries the reasoning"
    );
    assert_eq!(
        body["messages"][2]["content"].as_array().map(Vec::len),
        Some(1),
        "no reasoning in a user turn"
    );
}

/// A recording, sent in pieces that still split its events (7-byte pieces, as for the short streams, would take
/// seconds).
fn recorded(sse: &str) -> Reply {
    Reply {
        chunk: Some(509),
        ..Reply::sse(sse)
    }
}

fn answer(events: &[StreamEvent]) -> String {
    events
        .iter()
        .filter_map(|e| match e {
            StreamEvent::TextDelta(t) => Some(t.as_str()),
            _ => None,
        })
        .collect()
}

fn the_call(events: &[StreamEvent]) -> (String, String, serde_json::Value) {
    let calls: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            StreamEvent::ToolCall { id, name, input } => {
                Some((id.clone(), name.clone(), input.clone()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(calls.len(), 1, "{events:?}");
    calls[0].clone()
}

/// What every recorded turn has: some reasoning, usage, and the finish reason last.
fn assert_turn(events: &[StreamEvent], finish: FinishReason) {
    assert!(
        events
            .iter()
            .any(|e| matches!(e, StreamEvent::ReasoningDelta(t) if !t.is_empty())),
        "{events:?}"
    );
    assert!(
        events.iter().any(
            |e| matches!(e, StreamEvent::Usage(u) if u.input_tokens > 0 && u.output_tokens > 0)
        ),
        "{events:?}"
    );
    assert_eq!(events.last(), Some(&StreamEvent::Finish(finish)));
}

/// Gemma 4 on LM Studio over Chat Completions, as recorded: a reasoned tool call, then a reasoned answer.
#[tokio::test]
async fn lm_studio_chat_completions_recordings_replay() {
    let server = FakeServer::start(vec![
        recorded(include_str!("fixtures/lmstudio/chat-tool.sse")),
        recorded(include_str!("fixtures/lmstudio/chat-text.sse")),
    ])
    .await
    .expect("server");
    let p = provider(
        ProviderKind::OpenaiCompatible,
        &format!("{}/v1", server.url),
        false,
    );
    let first = ok(collect(p.stream(request())).await);
    assert_turn(&first, FinishReason::ToolUse);
    let (id, name, input) = the_call(&first);
    assert!(!id.is_empty());
    assert_eq!(
        (name.as_str(), input),
        ("read_file", json!({"path": "README.md"}))
    );
    let second = ok(collect(p.stream(request())).await);
    assert_turn(&second, FinishReason::EndTurn);
    assert!(answer(&second).contains("The answer is 42."), "{second:?}");
}

/// The same over the Responses API: the reasoning also comes back as an item to send with the next request.
#[tokio::test]
async fn lm_studio_responses_recordings_replay() {
    let server = FakeServer::start(vec![
        recorded(include_str!("fixtures/lmstudio/responses-tool.sse")),
        recorded(include_str!("fixtures/lmstudio/responses-text.sse")),
    ])
    .await
    .expect("server");
    let p = provider_with_api(
        ProviderKind::OpenaiCompatible,
        &format!("{}/v1", server.url),
        false,
        Some(smith_config::WireApi::Responses),
    );
    let first = ok(collect(p.stream(request())).await);
    assert_turn(&first, FinishReason::ToolUse);
    let (call_id, name, input) = the_call(&first);
    assert_eq!(
        (name.as_str(), input.clone()),
        ("read_file", json!({"path": "README.md"}))
    );
    let reasoning = first
        .iter()
        .find_map(|e| match e {
            StreamEvent::Thinking(block @ ContentBlock::Reasoning { item }) => {
                assert_eq!(item["type"], "reasoning");
                assert!(
                    item.get("id").is_none() && item.get("status").is_none(),
                    "{item}"
                );
                assert!(
                    item["content"][0]["text"]
                        .as_str()
                        .is_some_and(|t| !t.is_empty())
                );
                Some(block.clone())
            }
            _ => None,
        })
        .expect("a reasoning item");

    // The next request carries the turn as it happened: reasoning, then the call, then its result.
    let mut req = request();
    req.messages = vec![
        Message::user_text("Read the file README.md"),
        Message {
            role: Role::Assistant,
            content: vec![
                reasoning.clone(),
                ContentBlock::ToolUse {
                    id: call_id.clone(),
                    name,
                    input,
                },
            ],
        },
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: call_id.clone(),
                content: "The answer is 42.".into(),
                is_error: false,
            }],
        },
    ];
    let second = ok(collect(p.stream(req)).await);
    assert_turn(&second, FinishReason::EndTurn);
    assert!(answer(&second).contains("The answer is 42."), "{second:?}");

    let sent = server.requests();
    assert_eq!(sent[1].path, "/v1/responses");
    let body = sent[1].json();
    assert_eq!(body["instructions"], "be brief");
    assert_eq!(body["store"], false);
    assert!(
        body.get("include").is_none(),
        "only OpenAI encrypts reasoning"
    );
    let input = body["input"].as_array().expect("input");
    let ContentBlock::Reasoning { item } = &reasoning else {
        unreachable!()
    };
    assert_eq!(
        input[0],
        json!({"role": "user", "content": [{"type": "input_text", "text": "Read the file README.md"}]})
    );
    assert_eq!(&input[1], item);
    assert_eq!(input[2]["type"], "function_call");
    assert_eq!(input[2]["arguments"], "{\"path\":\"README.md\"}");
    assert_eq!(
        input[3],
        json!({"type": "function_call_output", "call_id": call_id, "output": "The answer is 42."})
    );
    assert_eq!(body["tools"][0]["name"], "read_file");
}

const OPENAI_RESPONSES_SSE: &str = concat!(
    "event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"status\":\"in_progress\"}}\n\n",
    "event: response.output_item.done\ndata: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"id\":\"rs_1\",\"type\":\"reasoning\",\"summary\":[],\"encrypted_content\":\"gAAAA-secret\"}}\n\n",
    "event: response.output_item.done\ndata: {\"type\":\"response.output_item.done\",\"output_index\":1,\"item\":{\"id\":\"rs_2\",\"type\":\"reasoning\",\"summary\":[]}}\n\n",
    "event: response.output_item.done\ndata: {\"type\":\"response.output_item.done\",\"output_index\":2,\"item\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"Not streamed\"}]}}\n\n",
    "event: response.incomplete\ndata: {\"type\":\"response.incomplete\",\"response\":{\"status\":\"incomplete\",\"incomplete_details\":{\"reason\":\"max_output_tokens\"},\"usage\":{\"input_tokens\":100,\"input_tokens_details\":{\"cached_tokens\":80},\"output_tokens\":50}}}\n\n",
);

/// OpenAI's reasoning comes encrypted, asked for only from reasoning models; text that didn't stream as deltas
/// still arrives; failures and cut streams are errors.
#[tokio::test]
async fn openai_responses_keep_encrypted_reasoning() {
    let failed = "event: response.failed\ndata: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"server_error\",\"message\":\"boom\"}}}\n\n";
    let cut = "event: response.created\ndata: {\"type\":\"response.created\",\"response\":{}}\n\n";
    let server = FakeServer::start(vec![
        Reply::sse(OPENAI_RESPONSES_SSE),
        Reply::sse(OPENAI_RESPONSES_SSE),
        Reply::sse(failed),
        Reply::sse(cut),
    ])
    .await
    .expect("server");
    let p = provider_with_api(
        ProviderKind::Openai,
        &format!("{}/v1", server.url),
        true,
        Some(smith_config::WireApi::Responses),
    );
    let mut req = request();
    req.model = "gpt-5.2".into();
    req.effort = Some(smith_config::Effort::Off);
    let events = ok(collect(p.stream(req.clone())).await);
    assert_eq!(
        events,
        vec![
            StreamEvent::Thinking(ContentBlock::Reasoning {
                item: json!({"type": "reasoning", "summary": [], "encrypted_content": "gAAAA-secret"})
            }),
            StreamEvent::TextDelta("Not streamed".into()),
            StreamEvent::Usage(Usage {
                input_tokens: 100,
                output_tokens: 50,
                cached_input_tokens: 80,
                cache_write_input_tokens: 0,
            }),
            StreamEvent::Finish(FinishReason::MaxTokens),
        ],
        "a reasoning item with nothing in it is not kept"
    );
    let body = server.requests()[0].json();
    assert_eq!(body["include"], json!(["reasoning.encrypted_content"]));
    assert_eq!(body["reasoning"], json!({"effort": "none"}));
    assert_eq!(
        server.requests()[0].header("authorization"),
        Some("Bearer test-key")
    );

    req.model = "gpt-4.1".into();
    collect(p.stream(req.clone())).await;
    assert!(server.requests()[1].json().get("include").is_none());

    let failed = collect(p.stream(req.clone())).await;
    assert!(
        matches!(failed.last(), Some(Err(ProviderError::Api(m))) if m == "boom"),
        "{failed:?}"
    );
    let cut = collect(p.stream(req)).await;
    assert!(
        matches!(cut.last(), Some(Err(ProviderError::Protocol(_)))),
        "{cut:?}"
    );
}

/// Neither `finish_reason` nor `[DONE]`: the server went away in the middle of the answer.
#[tokio::test]
async fn an_openai_stream_cut_short_is_an_error() {
    let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"half an ans\"}}]}\n\n";
    let fake = FakeServer::start(vec![Reply::sse(sse)])
        .await
        .expect("fake");
    let provider = provider(ProviderKind::OpenaiCompatible, &fake.url, false);
    let events: Vec<_> = provider.stream(request()).collect().await;
    assert!(
        matches!(events.last(), Some(Err(ProviderError::Protocol(m))) if m.contains("ended before")),
        "{events:?}"
    );
}

/// One `data:` line per chunk, then the end.
fn chunks(chunks: &[serde_json::Value]) -> Reply {
    let mut sse: String = chunks.iter().map(|c| format!("data: {c}\n\n")).collect();
    sse.push_str("data: [DONE]\n\n");
    Reply::sse(&sse)
}

/// The turn as the session keeps it, from what the provider streamed.
fn as_message(events: &[StreamEvent]) -> Message {
    let mut content: Vec<ContentBlock> = events
        .iter()
        .filter_map(|e| match e {
            StreamEvent::Thinking(block) => Some(block.clone()),
            _ => None,
        })
        .collect();
    let text = answer(events);
    if !text.is_empty() {
        content.push(ContentBlock::Text { text });
    }
    content.extend(events.iter().filter_map(|e| match e {
        StreamEvent::ToolCall { id, name, input } => Some(ContentBlock::ToolUse {
            id: id.clone(),
            name: name.clone(),
            input: input.clone(),
        }),
        _ => None,
    }));
    Message {
        role: Role::Assistant,
        content,
    }
}

/// Streams `reply` from a provider, sends the turn back to `model` in the next request, and returns the turn's
/// events and the assistant message that request carried.
async fn round_trip(
    kind: ProviderKind,
    reply: Reply,
    model: &str,
    next_model: &str,
) -> (Vec<StreamEvent>, serde_json::Value) {
    let server = FakeServer::start(vec![reply, Reply::sse(OPENAI_SSE)])
        .await
        .expect("server");
    let p = provider(kind, &server.url, true);
    let mut req = request();
    req.model = model.into();
    req.messages = vec![Message::user_text("hi")];
    let events = ok(collect(p.stream(req.clone())).await);
    req.model = next_model.into();
    // Through a saved conversation, as a resumed one goes.
    let saved = serde_json::to_string(&as_message(&events)).expect("save");
    req.messages
        .push(serde_json::from_str(&saved).expect("load"));
    ok(collect(p.stream(req)).await);
    let body = server.requests()[1].json();
    (events, body["messages"][2].clone())
}

fn gemini_calls() -> Reply {
    chunks(&[
        json!({"choices": [{"index": 0, "delta": {"role": "assistant", "tool_calls": [
            {"index": 0, "id": "f1", "type": "function",
             "function": {"name": "skill", "arguments": "{\"name\":\"a\"}"},
             "extra_content": {"google": {"thought_signature": "SIG+a/="}}},
        ]}}]}),
        json!({"choices": [{"index": 0, "delta": {"tool_calls": [
            {"index": 1, "id": "f2", "type": "function",
             "function": {"name": "skill", "arguments": "{\"name\":\"b\"}"}},
        ]}, "finish_reason": "tool_calls"}]}),
    ])
}

/// Gemini 3 answers 400 "Function call is missing a thought_signature in functionCall parts" unless each call
/// goes back with the signature it came with.
#[tokio::test]
async fn gemini_gets_its_thought_signatures_back() {
    let model = "gemini-3-pro-preview";
    let (_, sent) = round_trip(ProviderKind::Gemini, gemini_calls(), model, model).await;
    assert_eq!(
        sent["tool_calls"][0]["extra_content"],
        json!({"google": {"thought_signature": "SIG+a/="}}),
        "{sent}"
    );
    // Of calls made together only the first is signed, and the others must go back as they came.
    assert_eq!(sent["tool_calls"][1]["id"], "f2");
    assert!(
        sent["tool_calls"][1].get("extra_content").is_none(),
        "{sent}"
    );
}

/// Calls without a signature (made by another model, or saved by an older smith) go with the value Google
/// takes instead, and only to the models that insist.
#[tokio::test]
async fn unsigned_calls_are_marked_for_gemini_3_only() {
    for (kind, model, marked) in [
        (ProviderKind::Gemini, "gemini-3-pro-preview", true),
        (ProviderKind::Gemini, "gemini-flash-latest", true),
        (ProviderKind::Gemini, "gemini-2.5-pro", false),
        (
            ProviderKind::OpenaiCompatible,
            "gemini-3-pro-preview",
            false,
        ),
    ] {
        // Another model's signature is no use either.
        let (_, sent) = round_trip(kind, gemini_calls(), "other", model).await;
        let extra = sent["tool_calls"][0].get("extra_content");
        let expected = json!({"google": {"thought_signature": "skip_thought_signature_validator"}});
        assert_eq!(extra, marked.then_some(&expected), "{model}: {sent}");
        assert!(
            sent["tool_calls"][1].get("extra_content").is_none(),
            "{sent}"
        );
    }
}

/// DeepSeek refuses a conversation whose `reasoning_content` is missing; Kimi and MiniMax want it too.
#[tokio::test]
async fn reasoning_content_goes_back_to_the_model_that_wrote_it() {
    let reply = || {
        chunks(&[
            json!({"choices": [{"delta": {"reasoning_content": "Look "}}]}),
            json!({"choices": [{"delta": {"reasoning_content": "first."}}]}),
            json!({"choices": [{"delta": {"content": "Reading."}}]}),
            json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": "c1",
                "function": {"name": "read_file", "arguments": "{}"}}]},
                "finish_reason": "tool_calls"}]}),
        ])
    };
    let kind = ProviderKind::OpenaiCompatible;
    let (_, sent) = round_trip(kind, reply(), "deepseek-x", "deepseek-x").await;
    assert_eq!(sent["reasoning_content"], "Look first.", "{sent}");
    assert_eq!(sent["content"], "Reading.");
    assert_eq!(sent["tool_calls"][0]["id"], "c1");

    let (_, sent) = round_trip(kind, reply(), "deepseek-x", "other").await;
    assert!(sent.get("reasoning_content").is_none(), "{sent}");
}

/// `reasoning` alone (Ollama, vLLM) is shown but not sent back, as before.
#[tokio::test]
async fn plain_reasoning_is_not_sent_back() {
    let reply = chunks(&[
        json!({"choices": [{"delta": {"reasoning": "hmm"}}]}),
        json!({"choices": [{"delta": {"content": "4"}, "finish_reason": "stop"}]}),
    ]);
    let (events, sent) = round_trip(ProviderKind::OpenaiCompatible, reply, "m", "m").await;
    assert!(events.contains(&StreamEvent::ReasoningDelta("hmm".into())));
    assert_eq!(sent, json!({"role": "assistant", "content": "4"}));
}

/// OpenRouter's `reasoning_details` go back whole and in order: text pieces joined, encrypted items untouched.
#[tokio::test]
async fn openrouter_reasoning_details_go_back_in_order() {
    let reply = chunks(&[
        json!({"choices": [{"delta": {"reasoning": "Look ", "reasoning_content": "Look ", "reasoning_details": [
            {"type": "reasoning.text", "text": "Look ", "signature": null, "index": 0}]}}]}),
        json!({"choices": [{"delta": {"reasoning": "here", "reasoning_details": [
            {"type": "reasoning.text", "text": "here", "index": 0}]}}]}),
        json!({"choices": [{"delta": {"reasoning_details": [
            {"type": "reasoning.text", "signature": "sig", "index": 0}]}}]}),
        json!({"choices": [{"delta": {"reasoning_details": [
            {"type": "reasoning.encrypted", "data": "AA", "id": "c1", "index": 1}]}}]}),
        json!({"choices": [{"delta": {"reasoning_details": [
            {"type": "reasoning.encrypted", "data": "BB", "id": "c2", "index": 1}]}}]}),
        json!({"choices": [{"delta": {"content": "ok"}, "finish_reason": "stop"}]}),
    ]);
    let (_, sent) = round_trip(ProviderKind::OpenaiCompatible, reply, "m", "m").await;
    assert_eq!(
        sent,
        json!({"role": "assistant", "content": "ok", "reasoning_details": [
            {"type": "reasoning.text", "text": "Look here", "signature": "sig", "index": 0},
            {"type": "reasoning.encrypted", "data": "AA", "id": "c1", "index": 1},
            {"type": "reasoning.encrypted", "data": "BB", "id": "c2", "index": 1},
        ]})
    );
}

/// Mistral sends `content` as a list of parts while it thinks, the first of the answer's text among them, and
/// wants the thinking back in the same place.
#[tokio::test]
async fn mistral_thinking_parts_are_read_and_go_back() {
    let reply = chunks(&[
        json!({"choices": [{"delta": {"content": [
            {"type": "thinking", "thinking": [{"type": "text", "text": "17*23"}]}]}}]}),
        json!({"choices": [{"delta": {"content": [
            {"type": "thinking", "thinking": [{"type": "text", "text": "=391"}], "closed": true},
            {"type": "text", "text": "It is"}]}}]}),
        json!({"choices": [{"delta": {"content": " 391."}, "finish_reason": "stop"}]}),
    ]);
    let (events, sent) = round_trip(ProviderKind::OpenaiCompatible, reply, "m", "m").await;
    assert_eq!(answer(&events), "It is 391.");
    assert!(events.contains(&StreamEvent::ReasoningDelta("17*23".into())));
    assert_eq!(
        sent["content"],
        json!([
            {"type": "thinking", "thinking": [{"type": "text", "text": "17*23=391"}], "closed": true},
            {"type": "text", "text": "It is 391."},
        ])
    );
}
