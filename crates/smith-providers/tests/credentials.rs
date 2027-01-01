//! How requests carry their key: a program that prints it, other headers, and Claude on the clouds.

use futures_util::StreamExt;
use smith_config::{AuthHeader, ProviderConfig, ProviderKind, SecretRef};
use smith_providers::{ChatRequest, HttpOptions, Message, ProviderError, build_provider};
use smith_testkit::{FakeServer, Reply};

fn request(model: &str) -> ChatRequest {
    ChatRequest {
        effort: None,
        model: model.into(),
        system: String::new(),
        messages: vec![Message::user_text("hi")],
        tools: Vec::new(),
        max_output_tokens: 100,
    }
}

/// Sends one request and returns its first error, if any.
async fn send(config: &ProviderConfig, model: &str) -> Option<ProviderError> {
    let provider = build_provider("p", config, HttpOptions::default(), |reference| {
        reference.resolve_with(|name| Some(format!("value-of-{name}")))
    })
    .expect("provider");
    let mut stream = provider.stream(request(model));
    while let Some(event) = stream.next().await {
        if let Err(e) = event {
            return Some(e);
        }
    }
    None
}

fn claude_reply() -> Reply {
    Reply::sse(concat!(
        "event: vertex_event\ndata: {\"type\":\"ping\"}\n\n",
        "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":1}}}\n\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":1}}\n\n",
        "data: {\"type\":\"message_stop\"}\n\n",
    ))
}

fn claude_at(url: &str) -> ProviderConfig {
    ProviderConfig {
        base_url: Some(url.to_owned()),
        ..ProviderConfig::new(ProviderKind::Anthropic)
    }
}

#[tokio::test]
async fn the_key_goes_in_the_chosen_header_only() {
    for (chosen, header, value) in [
        (None, "x-api-key", "value-of-K"),
        (Some(AuthHeader::ApiKey), "api-key", "value-of-K"),
        (
            Some(AuthHeader::Authorization),
            "authorization",
            "Bearer value-of-K",
        ),
    ] {
        let server = FakeServer::start(vec![claude_reply()])
            .await
            .expect("server");
        let config = ProviderConfig {
            api_key: Some(SecretRef::Env("K".into())),
            auth_header: chosen,
            ..claude_at(&server.url)
        };
        assert_eq!(send(&config, "claude-opus-5-5").await, None);
        let asked = &server.requests()[0];
        for name in ["x-api-key", "api-key", "authorization"] {
            let expected = (name == header).then_some(value);
            assert_eq!(asked.header(name), expected, "{name} for {chosen:?}");
        }
    }
}

#[tokio::test]
async fn configured_headers_are_sent_and_can_stand_in_for_a_key() {
    let server = FakeServer::start(vec![claude_reply()])
        .await
        .expect("server");
    let config = ProviderConfig {
        headers: [
            ("X-Team".to_owned(), "search".to_owned()),
            ("X-Gateway-Token".to_owned(), "t ${env:GATE}".to_owned()),
        ]
        .into(),
        ..claude_at(&server.url)
    };
    assert_eq!(send(&config, "claude-opus-5-5").await, None);
    let asked = &server.requests()[0];
    assert_eq!(asked.header("x-team"), Some("search"));
    assert_eq!(asked.header("x-gateway-token"), Some("t value-of-GATE"));
    assert_eq!(asked.header("x-api-key"), None);
}

#[tokio::test]
async fn claude_on_vertex_has_the_model_in_the_address() {
    let server = FakeServer::start(vec![claude_reply()])
        .await
        .expect("server");
    let config = ProviderConfig {
        base_url: Some(format!("{}/v1/projects/p1/locations/global/", server.url)),
        api_key: Some(SecretRef::Env("K".into())),
        ..ProviderConfig::new(ProviderKind::Vertex)
    };
    for elsewhere in ["../../../other", "m?x=1", "a/b", "..", ""] {
        let error = send(&config, elsewhere).await;
        assert!(
            matches!(error, Some(ProviderError::Config(_))),
            "{elsewhere}"
        );
    }
    assert_eq!(server.requests().len(), 0, "nothing was sent");

    assert_eq!(send(&config, "claude-haiku-4-5@20251001").await, None);
    let asked = &server.requests()[0];
    assert_eq!(
        asked.path,
        "/v1/projects/p1/locations/global/publishers/anthropic/models/claude-haiku-4-5@20251001:streamRawPredict"
    );
    assert_eq!(asked.header("authorization"), Some("Bearer value-of-K"));
    assert_eq!(asked.header("anthropic-version"), None);
    let body = asked.json();
    assert_eq!(body["anthropic_version"], "vertex-2023-10-16");
    assert_eq!(body["stream"], true);
    assert!(body.get("model").is_none(), "{body}");
}

#[cfg(unix)]
#[tokio::test]
async fn a_printed_key_is_renewed_once_when_it_is_refused() {
    let tmp = tempfile::tempdir().expect("tmp");
    let runs = tmp.path().join("runs");
    let script = format!(
        "echo x >> {0}; echo \"key-$(wc -l < {0} | tr -d ' ')\"",
        runs.display()
    );
    let refused = || Reply::status(401, "{\"error\":\"expired\"}");
    let server = FakeServer::start(vec![refused(), claude_reply(), refused(), refused()])
        .await
        .expect("server");
    let config = ProviderConfig {
        api_key_command: vec!["/bin/sh".into(), "-c".into(), script],
        ..claude_at(&server.url)
    };
    assert_eq!(send(&config, "claude-opus-5-5").await, None);
    // Refused twice in a row: that is the answer, not a reason to go on.
    let error = send(&config, "claude-opus-5-5").await;
    assert!(
        matches!(error, Some(ProviderError::Http { status: 401, .. })),
        "{error:?}"
    );
    let keys: Vec<_> = server
        .requests()
        .iter()
        .map(|r| r.header("x-api-key").map(str::to_owned))
        .collect();
    assert_eq!(
        keys,
        ["key-1", "key-2", "key-2", "key-3"].map(|k| Some(k.to_owned()))
    );
}

#[cfg(unix)]
#[tokio::test]
async fn nothing_is_sent_when_the_key_program_fails() {
    let server = FakeServer::start(vec![claude_reply()])
        .await
        .expect("server");
    let config = ProviderConfig {
        api_key_command: vec!["/bin/sh".into(), "-c".into(), "echo oops; exit 1".into()],
        ..claude_at(&server.url)
    };
    let error = send(&config, "claude-opus-5-5").await.expect("an error");
    assert!(
        error.to_string().contains("providers.p.api_key_command"),
        "{error}"
    );
    assert!(!error.to_string().contains("oops"), "{error}");
    assert_eq!(server.requests().len(), 0);
}
