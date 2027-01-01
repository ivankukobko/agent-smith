//! Model requests on a ChatGPT plan, against a fake OpenAI.

use std::sync::Arc;

use futures_util::StreamExt;
use serde_json::{Value, json};
use smith_oauth::chatgpt::{ChatGpt, Endpoints};
use smith_providers::{
    ChatRequest, ContentBlock, FinishReason, HttpOptions, Message, ProviderError, Role,
    StreamEvent, chatgpt_provider,
};
use smith_testkit::{FakeServer, Reply};

const DONE: &str = concat!(
    "data: {\"type\":\"response.output_text.delta\",\"item_id\":\"m\",\"delta\":\"hi\"}\n\n",
    "data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":3,\"output_tokens\":1}}}\n\n",
);

/// What `smith login chatgpt` leaves behind.
fn sign_in(state: &std::path::Path) {
    let record = json!({
        "ext_agent_host_id": "urn:uuid:1", "client_id": "oaiapp_1",
        "tokens": {
            "issuer": "i", "subject": "s", "id_token": "id", "access_token": "access-0",
            "refresh_token": "refresh-0", "scope": "x", "saved_at": 0, "expires_at": 32503680000u64,
        },
    });
    std::fs::create_dir_all(state.join("auth")).expect("mkdir");
    std::fs::write(state.join("auth/chatgpt.json"), record.to_string()).expect("write");
}

async fn ask(
    replies: Vec<Reply>,
) -> (
    Vec<Result<StreamEvent, ProviderError>>,
    Vec<smith_testkit::RecordedRequest>,
) {
    let server = FakeServer::start(replies).await.expect("server");
    let tmp = tempfile::tempdir().expect("tmp");
    sign_in(tmp.path());
    let client = ChatGpt::new(tmp.path(), Endpoints::fake(&server.url)).expect("client");
    let options = HttpOptions {
        max_retries: 2,
        ..HttpOptions::default()
    };
    let provider = chatgpt_provider("chatgpt", Arc::new(client), options).expect("provider");
    let request = ChatRequest {
        model: "gpt-6.1-sol".into(),
        system: "be brief".into(),
        messages: vec![Message {
            role: Role::User,
            content: vec![ContentBlock::Text { text: "hi".into() }],
        }],
        tools: Vec::new(),
        max_output_tokens: 999,
        effort: Some(smith_config::Effort::High),
    };
    let events = provider.stream(request).collect().await;
    (events, server.requests())
}

fn plan_error(events: &[Result<StreamEvent, ProviderError>]) -> String {
    match events {
        [Err(ProviderError::Plan(why))] => why.clone(),
        other => panic!("unexpected {other:?}"),
    }
}

fn error(status: u16, code: &str) -> Reply {
    Reply::status(status, &json!({"error": {"code": code}}).to_string()).header("retry-after", "0")
}

#[tokio::test]
async fn requests_carry_the_sign_in_and_only_what_a_plan_takes() {
    let (events, requests) = ask(vec![Reply::sse(DONE)]).await;
    assert!(
        matches!(
            events.last(),
            Some(Ok(StreamEvent::Finish(FinishReason::EndTurn)))
        ),
        "{events:?}"
    );
    assert_eq!(requests[0].path, "/v1/responses");
    assert_eq!(requests[0].header("authorization"), Some("Bearer access-0"));
    let body = requests[0].json();
    assert_eq!(body["store"], false);
    assert_eq!(body["stream"], true);
    assert_eq!(body["instructions"], "be brief");
    assert_eq!(body["reasoning"]["effort"], "high");
    assert_eq!(body["include"], json!(["reasoning.encrypted_content"]));
    let keys: Vec<&String> = body.as_object().expect("object").keys().collect();
    assert_eq!(
        keys.len(),
        7,
        "the plan refuses settings it doesn't know: {keys:?}"
    );
    assert_eq!(body["max_output_tokens"], Value::Null);
}

#[tokio::test]
async fn a_refused_token_is_renewed_once() {
    let renewed =
        r#"{"access_token": "access-1", "refresh_token": "refresh-1", "expires_in": 3600}"#;
    let refused = || error(401, "subscription_sharing_invalid_user");
    let (events, requests) = ask(vec![
        refused(),
        Reply::status(200, renewed),
        Reply::sse(DONE),
    ])
    .await;
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(requests[2].header("authorization"), Some("Bearer access-1"));

    let (events, requests) = ask(vec![refused(), Reply::status(200, renewed), refused()]).await;
    assert!(plan_error(&events).contains("smith login chatgpt"));
    assert_eq!(requests.len(), 3);
}

#[tokio::test]
async fn the_usage_limit_is_reported_and_not_asked_again() {
    let limit = || error(429, "subscription_sharing_usage_limit_exceeded");
    let (events, requests) = ask(vec![limit(), Reply::sse(DONE)]).await;
    let why = plan_error(&events);
    assert!(why.contains("https://chatgpt.com/settings/usage"), "{why}");
    assert_eq!(requests.len(), 1);

    // It can also come once the answer has begun.
    let failed = "data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"subscription_sharing_usage_limit_exceeded\",\"message\":\"m\"}}}\n\n";
    let (events, _) = ask(vec![Reply::sse(failed)]).await;
    assert_eq!(plan_error(&events), why);
}

#[tokio::test]
async fn what_may_pass_is_asked_again_and_what_will_not_is_not() {
    let busy = || error(503, "subscription_sharing_usage_unavailable");
    let (events, requests) = ask(vec![busy(), Reply::sse(DONE)]).await;
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(requests.len(), 2);

    let (events, requests) = ask(vec![busy(), busy(), busy(), busy()]).await;
    assert!(plan_error(&events).contains("try again"));
    assert_eq!(requests.len(), 3);

    let (events, requests) = ask(vec![error(403, "subscription_sharing_user_not_eligible")]).await;
    assert!(plan_error(&events).contains("API key"));
    assert_eq!(requests.len(), 1);

    let (events, _) = ask(vec![Reply::status(400, r#"{"detail": "bad request"}"#)]).await;
    assert!(
        matches!(&events[..], [Err(ProviderError::Http { status: 400, body, .. })] if body.contains("bad request")),
        "{events:?}"
    );
}
