//! Provider adapters against a fake HTTP server replaying SSE in the documented wire formats.

use futures_util::StreamExt;
use serde_json::json;
use smith_config::{ProviderConfig, ProviderKind, Secret, SecretError, SecretRef};
use smith_providers::{
    ChatRequest, ContentBlock, EventStream, FinishReason, HttpOptions, LlmProvider, Message,
    ProviderError, Role, StreamEvent, ToolDef, Usage, build_provider,
};
use smith_testkit::{FakeServer, Reply};

fn key(_: &SecretRef) -> Result<Secret, SecretError> {
    "${env:K}"
        .parse::<SecretRef>()?
        .resolve_with(|_| Some("test-key".into()))
}

fn provider(kind: ProviderKind, url: &str, with_key: bool) -> std::sync::Arc<dyn LlmProvider> {
    let cfg = ProviderConfig {
        kind,
        base_url: Some(url.to_owned()),
        api_key: with_key.then(|| SecretRef::Env("K".into())),
        models: Default::default(),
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
                cached_input_tokens: 100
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
    let sse = "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"name\":\"glob\",\"arguments\":\"{oops\"}}]}}]}\n\n";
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
                cached_input_tokens: 100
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
                cached_input_tokens: 0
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
        kind: ProviderKind::OpenaiCompatible,
        base_url: Some(url),
        api_key: None,
        models: Default::default(),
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
            kind,
            base_url: None,
            api_key: None,
            models: Default::default(),
        };
        let err = build_provider("x", &cfg, HttpOptions::default(), key).expect_err("needs key");
        assert!(
            err.to_string().contains("providers.x needs api_key"),
            "{err}"
        );
    }
    let cfg = ProviderConfig {
        kind: ProviderKind::OpenaiCompatible,
        base_url: None,
        api_key: None,
        models: Default::default(),
    };
    assert!(
        build_provider("x", &cfg, HttpOptions::default(), key).is_err(),
        "base_url required"
    );
    let missing = |_: &SecretRef| Err(SecretError::EnvMissing("K".into()));
    let cfg = ProviderConfig {
        kind: ProviderKind::Anthropic,
        base_url: None,
        api_key: Some(SecretRef::Env("K".into())),
        models: Default::default(),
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
    assert_eq!(
        events,
        vec![
            StreamEvent::ReasoningDelta("Think".into()),
            StreamEvent::ReasoningDelta("ing".into()),
            StreamEvent::TextDelta("4".into()),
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
        kind: ProviderKind::OpenaiCompatible,
        base_url: Some(server.url.clone()),
        api_key: None,
        models: Default::default(),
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
