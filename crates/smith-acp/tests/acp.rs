//! The ACP adapter against a real (in-memory) ACP client and a scripted model.

use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::v1::schema as acp;
use agent_client_protocol::{Agent, Client, Error};
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use smith_acp::{NewSession, SessionFactory};
use smith_config::{ApprovalMode, Config, Limits};
use smith_core::{Approver, Session, SessionConfig};
use smith_policy::{Policy, ToolKind};
use smith_providers::mock::{ScriptedProvider, Step};
use smith_providers::{ContentBlock, Role};
use smith_tools::{Activity, CallSummary, Tool, ToolResult, Workspace};

/// An edit-kind tool, so ask mode routes it through the approver.
#[derive(Debug)]
struct Note;

impl Tool for Note {
    fn name(&self) -> &'static str {
        "note"
    }
    fn description(&self) -> &'static str {
        "writes a note"
    }
    fn input_schema(&self) -> Value {
        json!({"type": "object"})
    }
    fn kind(&self) -> ToolKind {
        ToolKind::Edit
    }
    fn call(&self, _: Arc<Workspace>, _: Value) -> BoxFuture<'static, ToolResult> {
        Box::pin(async { Ok("noted".to_owned()) })
    }
    fn summarize(&self, _: &Value) -> CallSummary {
        CallSummary::new("Write a note", Activity::Edit)
    }
}

struct Factory {
    provider: Arc<ScriptedProvider>,
    approval: ApprovalMode,
    fail: bool,
}

impl SessionFactory for Factory {
    fn create(&self, cwd: &Path, approver: Arc<dyn Approver>) -> anyhow::Result<NewSession> {
        if self.fail {
            anyhow::bail!("no model selected");
        }
        let config = Config {
            approval: self.approval,
            ..Config::default()
        };
        let policy = Policy::new(&config, None)?;
        let workspace = Workspace::open(cwd, policy.paths().clone())?;
        let mut tools = smith_tools::read_only_tools();
        tools.push(Arc::new(Note));
        Ok(Session::new(
            self.provider.clone(),
            tools,
            Arc::new(workspace),
            Arc::new(policy),
            approver,
            SessionConfig {
                model: "m".into(),
                system_prompt: "sys".into(),
                limits: Limits::default(),
                max_output_tokens: 1000,
                context_window: None,
                price: None,
            },
        )
        .into())
    }
}

fn workspace() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize");
    fs::write(root.join("README.md"), "The answer is 42.\n").expect("write");
    (tmp, root)
}

/// What the client saw.
#[derive(Default)]
struct Seen {
    updates: Vec<acp::SessionUpdate>,
    permission_requests: Vec<acp::RequestPermissionRequest>,
}

type Shared<T> = Arc<Mutex<T>>;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().expect("lock")
}

/// Connects a client to the agent and runs `body` with the connection. `choices` answers permission requests
/// in order.
async fn with_client<F>(factory: Factory, choices: &[&str], body: F) -> Shared<Seen>
where
    F: AsyncFnOnce(ConnectionTo<Agent>) -> Result<(), Error>,
{
    let seen: Shared<Seen> = Arc::default();
    let choices: Shared<VecDeque<String>> = Arc::new(Mutex::new(
        choices.iter().map(|c| (*c).to_owned()).collect(),
    ));
    let (on_update, on_permission) = (seen.clone(), seen.clone());
    let agent = smith_acp::agent(Arc::new(factory));
    let run = Client
        .v1()
        .on_receive_notification(
            async move |n: acp::SessionNotification, _cx: ConnectionTo<Agent>| {
                lock(&on_update).updates.push(n.update);
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            async move |req: acp::RequestPermissionRequest,
                        responder: agent_client_protocol::v1::Responder<
                acp::RequestPermissionResponse,
            >,
                        _cx: ConnectionTo<Agent>| {
                lock(&on_permission).permission_requests.push(req);
                let outcome = match lock(&choices).pop_front() {
                    Some(id) => acp::RequestPermissionOutcome::Selected(
                        acp::SelectedPermissionOutcome::new(id),
                    ),
                    None => acp::RequestPermissionOutcome::Cancelled,
                };
                responder.respond(acp::RequestPermissionResponse::new(outcome))
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_with(agent, async |cx: ConnectionTo<Agent>| body(cx).await);
    tokio::time::timeout(Duration::from_secs(10), run)
        .await
        .expect("test timed out")
        .expect("connection");
    seen
}

async fn initialize(cx: &ConnectionTo<Agent>) -> Result<acp::InitializeResponse, Error> {
    cx.send_request(acp::InitializeRequest::new(ProtocolVersion::V1))
        .block_task()
        .await
}

async fn new_session(cx: &ConnectionTo<Agent>, root: &Path) -> Result<acp::SessionId, Error> {
    Ok(cx
        .send_request(acp::NewSessionRequest::new(root))
        .block_task()
        .await?
        .session_id)
}

fn prompt(id: &acp::SessionId, text: &str) -> acp::PromptRequest {
    acp::PromptRequest::new(
        id.clone(),
        vec![acp::ContentBlock::Text(acp::TextContent::new(text))],
    )
}

fn message_text(updates: &[acp::SessionUpdate]) -> String {
    updates
        .iter()
        .filter_map(|u| match u {
            acp::SessionUpdate::AgentMessageChunk(acp::ContentChunk {
                content: acp::ContentBlock::Text(t),
                ..
            }) => Some(t.text.as_str()),
            _ => None,
        })
        .collect()
}

fn statuses(updates: &[acp::SessionUpdate]) -> Vec<(String, Option<acp::ToolCallStatus>)> {
    updates
        .iter()
        .filter_map(|u| match u {
            acp::SessionUpdate::ToolCallUpdate(t) => {
                Some((t.tool_call_id.0.to_string(), t.fields.status))
            }
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_prompt_streams_tool_calls_and_the_answer() {
    let (_tmp, root) = workspace();
    let provider = Arc::new(ScriptedProvider::new([
        Step::tool("c1", "read_file", json!({"path": "README.md"})),
        Step::text("It is 42."),
    ]));
    let factory = Factory {
        provider: provider.clone(),
        approval: ApprovalMode::Ask,
        fail: false,
    };
    let root2 = root.clone();
    let seen = with_client(factory, &[], async move |cx| {
        let init = initialize(&cx).await?;
        assert_eq!(init.protocol_version, ProtocolVersion::V1);
        let newer = cx
            .send_request(acp::InitializeRequest::new(ProtocolVersion::from(2u16)))
            .block_task()
            .await?;
        assert_eq!(
            newer.protocol_version,
            ProtocolVersion::V1,
            "never echo an unsupported version"
        );
        assert_eq!(
            init.agent_info.as_ref().map(|i| i.name.as_str()),
            Some("agent-smith")
        );
        assert!(init.agent_capabilities.prompt_capabilities.embedded_context);
        assert!(!init.agent_capabilities.prompt_capabilities.image);

        let id = new_session(&cx, &root2).await?;
        let response = cx
            .send_request(prompt(&id, "what is the answer?"))
            .block_task()
            .await?;
        assert_eq!(response.stop_reason, acp::StopReason::EndTurn);
        Ok(())
    })
    .await;

    let seen = lock(&seen);
    let call = seen
        .updates
        .iter()
        .find_map(|u| match u {
            acp::SessionUpdate::ToolCall(t) => Some(t.clone()),
            _ => None,
        })
        .expect("a tool call");
    assert_eq!(call.tool_call_id.0.as_ref(), "c1");
    assert_eq!(call.title, "Read README.md");
    assert_eq!(call.kind, acp::ToolKind::Read);
    assert_eq!(call.status, acp::ToolCallStatus::InProgress);
    assert_eq!(call.raw_input, Some(json!({"path": "README.md"})));
    assert_eq!(
        call.locations
            .iter()
            .map(|l| l.path.clone())
            .collect::<Vec<_>>(),
        vec![root.join("README.md")]
    );
    assert_eq!(
        statuses(&seen.updates),
        vec![("c1".to_owned(), Some(acp::ToolCallStatus::Completed))]
    );
    let output = seen
        .updates
        .iter()
        .find_map(|u| match u {
            acp::SessionUpdate::ToolCallUpdate(t) => t.fields.content.clone(),
            _ => None,
        })
        .expect("tool output");
    let acp::ToolCallContent::Content(content) = &output[0] else {
        panic!("expected text content, got {output:?}");
    };
    let acp::ContentBlock::Text(text) = &content.content else {
        panic!("expected text, got {content:?}");
    };
    assert!(text.text.starts_with("```\n"), "{}", text.text);
    assert!(text.text.contains("The answer is 42."), "{}", text.text);
    assert_eq!(message_text(&seen.updates), "It is 42.");

    // The model saw the prompt text as typed.
    let first = &provider.requests()[0].messages[0];
    assert_eq!(first.role, Role::User);
    assert_eq!(first.text(), "what is the answer?");
}

#[tokio::test]
async fn permission_requests_go_to_the_client() {
    let (_tmp, root) = workspace();
    let provider = Arc::new(ScriptedProvider::new([
        Step::tool("c1", "note", json!({"n": 1})),
        Step::tool("c2", "note", json!({"n": 2})),
        Step::tool("c3", "note", json!({"n": 3})),
        Step::text("done"),
    ]));
    let factory = Factory {
        provider: provider.clone(),
        approval: ApprovalMode::Ask,
        fail: false,
    };
    let seen = with_client(factory, &["reject_once", "allow_always"], async move |cx| {
        initialize(&cx).await?;
        let id = new_session(&cx, &root).await?;
        let response = cx
            .send_request(prompt(&id, "take notes"))
            .block_task()
            .await?;
        assert_eq!(response.stop_reason, acp::StopReason::EndTurn);
        Ok(())
    })
    .await;

    let seen = lock(&seen);
    // c3 was not asked about: "always allow" covers the tool for the rest of the session.
    let asked: Vec<_> = seen
        .permission_requests
        .iter()
        .map(|r| r.tool_call.tool_call_id.0.to_string())
        .collect();
    assert_eq!(asked, ["c1", "c2"]);
    let first = &seen.permission_requests[0];
    assert_eq!(
        first.tool_call.fields.title.as_deref(),
        Some("Write a note")
    );
    assert_eq!(first.tool_call.fields.raw_input, Some(json!({"n": 1})));
    let kinds: Vec<_> = first.options.iter().map(|o| o.kind).collect();
    assert_eq!(
        kinds,
        [
            acp::PermissionOptionKind::AllowOnce,
            acp::PermissionOptionKind::AllowAlways,
            acp::PermissionOptionKind::RejectOnce
        ]
    );
    assert_eq!(
        statuses(&seen.updates),
        vec![
            ("c1".to_owned(), Some(acp::ToolCallStatus::Failed)),
            ("c2".to_owned(), Some(acp::ToolCallStatus::Completed)),
            ("c3".to_owned(), Some(acp::ToolCallStatus::Completed)),
        ]
    );

    let results: Vec<String> = provider
        .requests()
        .last()
        .expect("requests")
        .messages
        .iter()
        .flat_map(|m| &m.content)
        .filter_map(|b| match b {
            ContentBlock::ToolResult { content, .. } => Some(content.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        results,
        [
            "not approved (edits need approval in ask mode)",
            "noted",
            "noted"
        ]
    );
}

#[tokio::test]
async fn cancel_stops_a_running_prompt_and_the_session_continues() {
    let (_tmp, root) = workspace();
    let provider = Arc::new(ScriptedProvider::new([
        Step::Hang,
        Step::text("second answer"),
    ]));
    let factory = Factory {
        provider: provider.clone(),
        approval: ApprovalMode::Ask,
        fail: false,
    };
    let seen = with_client(factory, &[], async move |cx| {
        initialize(&cx).await?;
        let id = new_session(&cx, &root).await?;
        let running = cx.send_request(prompt(&id, "first"));
        while provider.requests().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        // One prompt at a time per session.
        let busy = cx
            .send_request(prompt(&id, "meanwhile"))
            .block_task()
            .await
            .expect_err("a second prompt is refused");
        assert!(busy.message.contains("already running"), "{busy:?}");

        cx.send_notification(acp::CancelNotification::new(id.clone()))?;
        let first = running.block_task().await?;
        assert_eq!(first.stop_reason, acp::StopReason::Cancelled);

        let second = cx.send_request(prompt(&id, "again")).block_task().await?;
        assert_eq!(second.stop_reason, acp::StopReason::EndTurn);
        Ok(())
    })
    .await;
    assert_eq!(message_text(&lock(&seen).updates), "second answer");
}

/// Some clients (CodeCompanion) send `session/cancel` and then the next prompt without waiting for the
/// `cancelled` response. The new prompt waits for the cancelled one instead of failing.
#[tokio::test]
async fn a_prompt_right_after_cancel_queues_behind_it() {
    let (_tmp, root) = workspace();
    let provider = Arc::new(ScriptedProvider::new([
        Step::Hang,
        Step::text("second answer"),
    ]));
    let factory = Factory {
        provider: provider.clone(),
        approval: ApprovalMode::Ask,
        fail: false,
    };
    let seen = with_client(factory, &[], async move |cx| {
        initialize(&cx).await?;
        let id = new_session(&cx, &root).await?;
        let first = cx.send_request(prompt(&id, "first"));
        // Cancel once the model is streaming, so the first prompt is the one that consumes `Step::Hang`.
        while provider.requests().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        cx.send_notification(acp::CancelNotification::new(id.clone()))?;
        let second = cx.send_request(prompt(&id, "again"));
        assert_eq!(
            first.block_task().await?.stop_reason,
            acp::StopReason::Cancelled
        );
        assert_eq!(
            second.block_task().await?.stop_reason,
            acp::StopReason::EndTurn
        );
        Ok(())
    })
    .await;
    assert_eq!(message_text(&lock(&seen).updates), "second answer");
}

#[tokio::test]
async fn bad_requests_get_errors() {
    let (_tmp, root) = workspace();
    let root2 = root.clone();
    let ok = Factory {
        provider: Arc::new(ScriptedProvider::new([])),
        approval: ApprovalMode::Ask,
        fail: false,
    };
    with_client(ok, &[], async move |cx| {
        initialize(&cx).await?;
        let err = cx
            .send_request(prompt(&acp::SessionId::new("nope"), "hi"))
            .block_task()
            .await
            .expect_err("unknown session");
        assert!(err.message.contains("unknown session nope"), "{err:?}");
        let id = new_session(&cx, &root).await?;
        let err = cx
            .send_request(acp::PromptRequest::new(id, vec![]))
            .block_task()
            .await
            .expect_err("empty prompt");
        assert!(err.message.contains("empty prompt"), "{err:?}");
        let err = cx
            .send_request(acp::NewSessionRequest::new("relative/dir"))
            .block_task()
            .await
            .expect_err("relative cwd");
        assert!(err.message.contains("absolute"), "{err:?}");
        Ok(())
    })
    .await;

    let failing = Factory {
        provider: Arc::new(ScriptedProvider::new([])),
        approval: ApprovalMode::Ask,
        fail: true,
    };
    with_client(failing, &[], async move |cx| {
        initialize(&cx).await?;
        let err = new_session(&cx, &root2).await.expect_err("factory error");
        assert!(err.message.contains("no model selected"), "{err:?}");
        Ok(())
    })
    .await;
}
