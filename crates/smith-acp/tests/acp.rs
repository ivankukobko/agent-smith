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
use smith_acp::{ClientIo, NewSession, SessionControls, SessionFactory};
use smith_config::{ApprovalMode, Config, Limits};
use smith_core::{Session, SessionConfig, SessionStore};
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
    /// The real tools (edits, shell; the policy acts as if commands were sandboxed) with the client's editor.
    real_tools: bool,
    /// Saves conversations under this state directory.
    state: Option<PathBuf>,
    controls: Option<Arc<dyn SessionControls>>,
}

impl SessionFactory for Factory {
    fn create(&self, cwd: &Path, client: ClientIo) -> anyhow::Result<NewSession> {
        if self.fail {
            anyhow::bail!("no model selected");
        }
        let config = Config {
            approval: self.approval,
            ..Config::default()
        };
        let policy = Policy::new(&config, None)?.with_sandbox(self.real_tools);
        let mut workspace = Workspace::open(cwd, policy.paths().clone())?;
        let store = self
            .state
            .as_ref()
            .map(|state| SessionStore::new(state, workspace.root(), 10));
        let tools = if self.real_tools {
            if let Some(editor) = client.editor {
                workspace = workspace.with_editor(editor);
            }
            smith_tools::default_tools(None, false)
        } else {
            let mut tools = smith_tools::read_only_tools();
            tools.push(Arc::new(Note));
            tools
        };
        let session = Session::new(
            self.provider.clone(),
            tools,
            Arc::new(workspace),
            Arc::new(policy),
            client.approver,
            SessionConfig {
                model: "m".into(),
                system_prompt: "sys".into(),
                limits: Limits::default(),
                max_output_tokens: 1000,
                context_window: Some(32_000),
                price: None,
                effort: None,
                auto_compact_at: None,
                compact_when_full: false,
                pack: false,
                fresh_steps: false,
                images: false,
            },
        );
        Ok(NewSession {
            store,
            model: "fake/m".into(),
            controls: self.controls.clone(),
            ..session.into()
        })
    }

    fn state_dir(&self) -> Option<PathBuf> {
        self.state.clone()
    }

    fn workspace_root(&self, cwd: &Path) -> PathBuf {
        dunce::canonicalize(cwd).unwrap_or_else(|_| cwd.to_owned())
    }
}

fn workspace() -> (tempfile::TempDir, PathBuf) {
    let (tmp, root) = smith_testkit::temp_workspace();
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
        real_tools: false,
        state: None,
        controls: None,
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
        assert!(init.agent_capabilities.prompt_capabilities.image);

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
        real_tools: false,
        state: None,
        controls: None,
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
        real_tools: false,
        state: None,
        controls: None,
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
        real_tools: false,
        state: None,
        controls: None,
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
        real_tools: false,
        state: None,
        controls: None,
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
        real_tools: false,
        state: None,
        controls: None,
    };
    with_client(failing, &[], async move |cx| {
        initialize(&cx).await?;
        let err = new_session(&cx, &root2).await.expect_err("factory error");
        assert!(err.message.contains("no model selected"), "{err:?}");
        Ok(())
    })
    .await;
}

/// What an editor-like client was asked to do.
#[derive(Default)]
struct EditorSeen {
    updates: Vec<acp::SessionUpdate>,
    reads: Vec<PathBuf>,
    writes: Vec<(PathBuf, String)>,
    terminals: Vec<acp::CreateTerminalRequest>,
    released: Vec<String>,
}

/// A client offering files (serving `buffers` instead of the disk) and terminals (running the command for
/// real, to completion, when it is created).
async fn with_editor_client<F>(
    factory: Factory,
    buffers: Vec<(PathBuf, String)>,
    body: F,
) -> Shared<EditorSeen>
where
    F: AsyncFnOnce(ConnectionTo<Agent>) -> Result<(), Error>,
{
    let seen: Shared<EditorSeen> = Arc::default();
    let buffers: Shared<Vec<(PathBuf, String)>> = Arc::new(Mutex::new(buffers));
    let outputs: Shared<Vec<(String, i32)>> = Arc::default();
    let (s1, s2, s3, s4, s5, s6) = (
        seen.clone(),
        seen.clone(),
        seen.clone(),
        seen.clone(),
        seen.clone(),
        seen.clone(),
    );
    let (b1, b2, o1, o2, o3) = (
        buffers.clone(),
        buffers.clone(),
        outputs.clone(),
        outputs.clone(),
        outputs.clone(),
    );
    type R<T> = agent_client_protocol::v1::Responder<T>;
    let agent = smith_acp::agent(Arc::new(factory));
    let run = Client
        .v1()
        .on_receive_notification(
            async move |n: acp::SessionNotification, _cx: ConnectionTo<Agent>| {
                lock(&s1).updates.push(n.update);
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            async move |req: acp::ReadTextFileRequest,
                        responder: R<acp::ReadTextFileResponse>,
                        _cx: ConnectionTo<Agent>| {
                lock(&s2).reads.push(req.path.clone());
                let text = lock(&b1)
                    .iter()
                    .find(|(p, _)| *p == req.path)
                    .map(|(_, t)| t.clone());
                match text {
                    Some(t) => responder.respond(acp::ReadTextFileResponse::new(t)),
                    None => responder.respond(acp::ReadTextFileResponse::new(
                        fs::read_to_string(&req.path).unwrap_or_default(),
                    )),
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: acp::WriteTextFileRequest,
                        responder: R<acp::WriteTextFileResponse>,
                        _cx: ConnectionTo<Agent>| {
                lock(&s3)
                    .writes
                    .push((req.path.clone(), req.content.clone()));
                let mut buffers = lock(&b2);
                buffers.retain(|(p, _)| *p != req.path);
                buffers.push((req.path, req.content));
                responder.respond(acp::WriteTextFileResponse::new())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: acp::CreateTerminalRequest,
                        responder: R<acp::CreateTerminalResponse>,
                        _cx: ConnectionTo<Agent>| {
                let out = std::process::Command::new(&req.command)
                    .args(&req.args)
                    .current_dir(req.cwd.clone().unwrap_or_default())
                    .output()
                    .expect("run the terminal command");
                let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
                text.push_str(&String::from_utf8_lossy(&out.stderr));
                let id = {
                    let mut outputs = lock(&o1);
                    outputs.push((text, out.status.code().unwrap_or(-1)));
                    format!("term-{}", outputs.len() - 1)
                };
                lock(&s4).terminals.push(req);
                responder.respond(acp::CreateTerminalResponse::new(id))
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: acp::WaitForTerminalExitRequest,
                        responder: R<acp::WaitForTerminalExitResponse>,
                        _cx: ConnectionTo<Agent>| {
                let n: usize = req
                    .terminal_id
                    .0
                    .trim_start_matches("term-")
                    .parse()
                    .expect("id");
                let code = lock(&o2)[n].1;
                responder.respond(acp::WaitForTerminalExitResponse::new(
                    acp::TerminalExitStatus::new().exit_code(u32::try_from(code).ok()),
                ))
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: acp::TerminalOutputRequest,
                        responder: R<acp::TerminalOutputResponse>,
                        _cx: ConnectionTo<Agent>| {
                let n: usize = req
                    .terminal_id
                    .0
                    .trim_start_matches("term-")
                    .parse()
                    .expect("id");
                let (text, code) = lock(&o3)[n].clone();
                responder.respond(acp::TerminalOutputResponse::new(text, false).exit_status(
                    acp::TerminalExitStatus::new().exit_code(u32::try_from(code).ok()),
                ))
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: acp::ReleaseTerminalRequest,
                        responder: R<acp::ReleaseTerminalResponse>,
                        _cx: ConnectionTo<Agent>| {
                lock(&s5).released.push(req.terminal_id.0.to_string());
                responder.respond(acp::ReleaseTerminalResponse::new())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_with(agent, async |cx: ConnectionTo<Agent>| body(cx).await);
    tokio::time::timeout(Duration::from_secs(20), run)
        .await
        .expect("test timed out")
        .expect("connection");
    let _ = s6;
    seen
}

fn tool_output(updates: &[acp::SessionUpdate], call: &str) -> Vec<acp::ToolCallContent> {
    updates
        .iter()
        .filter_map(|u| match u {
            acp::SessionUpdate::ToolCallUpdate(t)
                if t.tool_call_id.0.as_ref() == call && t.fields.status.is_some() =>
            {
                t.fields.content.clone()
            }
            _ => None,
        })
        .next_back()
        .expect("a final update")
}

fn content_text(content: &[acp::ToolCallContent]) -> String {
    content
        .iter()
        .filter_map(|c| match c {
            acp::ToolCallContent::Content(acp::Content {
                content: acp::ContentBlock::Text(t),
                ..
            }) => Some(t.text.clone()),
            _ => None,
        })
        .collect()
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn files_and_commands_go_through_an_editor_client() {
    let (_tmp, root) = workspace();
    let file = root.join("notes.txt");
    fs::write(&file, "saved on disk\n").expect("write");
    let provider = Arc::new(ScriptedProvider::new([
        Step::tool("r1", "read_file", json!({"path": "notes.txt"})),
        Step::tool(
            "e1",
            "edit_file",
            json!({"path": "notes.txt", "old_string": "unsaved", "new_string": "edited"}),
        ),
        Step::tool(
            "s1",
            "shell",
            json!({"command": "echo agent=$AGENT_SMITH; echo bye >&2"}),
        ),
        Step::text("done"),
    ]));
    let factory = Factory {
        provider: provider.clone(),
        approval: ApprovalMode::Auto,
        fail: false,
        real_tools: true,
        state: None,
        controls: None,
    };
    let root2 = root.clone();
    let caps = acp::ClientCapabilities::new()
        .fs(acp::FileSystemCapabilities::new()
            .read_text_file(true)
            .write_text_file(true))
        .terminal(true);
    let seen = with_editor_client(
        factory,
        vec![(file.clone(), "unsaved in the editor\n".to_owned())],
        async move |cx| {
            cx.send_request(
                acp::InitializeRequest::new(ProtocolVersion::V1).client_capabilities(caps),
            )
            .block_task()
            .await?;
            let id = new_session(&cx, &root2).await?;
            let response = cx.send_request(prompt(&id, "go")).block_task().await?;
            assert_eq!(response.stop_reason, acp::StopReason::EndTurn);
            Ok(())
        },
    )
    .await;

    let seen = lock(&seen);
    // The model saw the editor's buffer, not the file on disk.
    let read = content_text(&tool_output(&seen.updates, "r1"));
    assert!(read.contains("unsaved in the editor"), "{read}");
    assert!(seen.reads.contains(&file), "{:?}", seen.reads);
    // The edit went to the editor, based on the buffer; the disk is the editor's business.
    assert_eq!(
        seen.writes,
        vec![(file.clone(), "edited in the editor\n".to_owned())]
    );
    assert_eq!(fs::read_to_string(&file).expect("read"), "saved on disk\n");

    // The command ran in a client terminal, with a clean environment, and the call shows the terminal.
    assert_eq!(seen.terminals.len(), 1);
    let term = &seen.terminals[0];
    assert_eq!(term.command, "/usr/bin/env");
    assert_eq!(term.args.first().map(String::as_str), Some("-i"));
    assert!(
        term.args.iter().any(|a| a == "AGENT_SMITH=1"),
        "{:?}",
        term.args
    );
    assert!(
        !term
            .args
            .iter()
            .any(|a| a.starts_with("PATH=") && a.contains("cargo-test-secret")),
        "only allowlisted variables"
    );
    assert_eq!(term.cwd.as_deref(), Some(root.as_path()));
    let shown = tool_output(&seen.updates, "s1");
    assert!(
        matches!(&shown[..], [acp::ToolCallContent::Terminal(t)] if t.terminal_id.0.as_ref() == "term-0"),
        "{shown:?}"
    );
    assert_eq!(seen.released, vec!["term-0".to_owned()]);
    // The model got the output and the exit code.
    let results = &provider.requests()[3].messages;
    let last = results.last().expect("tool results").clone();
    let text = format!("{last:?}");
    assert!(
        text.contains("agent=1") && text.contains("bye") && text.contains("[exit code 0]"),
        "{text}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn without_editor_capabilities_files_stay_on_disk() {
    let (_tmp, root) = workspace();
    let provider = Arc::new(ScriptedProvider::new([
        Step::tool("r1", "read_file", json!({"path": "README.md"})),
        Step::tool(
            "e1",
            "edit_file",
            json!({"path": "README.md", "old_string": "42", "new_string": "43"}),
        ),
        Step::text("done"),
    ]));
    let factory = Factory {
        provider,
        approval: ApprovalMode::Auto,
        fail: false,
        real_tools: true,
        state: None,
        controls: None,
    };
    let root2 = root.clone();
    let seen = with_editor_client(factory, Vec::new(), async move |cx| {
        initialize(&cx).await?;
        let id = new_session(&cx, &root2).await?;
        cx.send_request(prompt(&id, "go")).block_task().await?;
        Ok(())
    })
    .await;
    let seen = lock(&seen);
    assert!(seen.reads.is_empty() && seen.writes.is_empty());
    assert_eq!(
        fs::read_to_string(root.join("README.md")).expect("read"),
        "The answer is 43.\n"
    );
    // The edit shows as a diff of the whole file, with the call and again with its result.
    let expected = acp::Diff::new(root.join("README.md"), "The answer is 43.\n")
        .old_text("The answer is 42.\n".to_owned());
    let call = seen
        .updates
        .iter()
        .find_map(|u| match u {
            acp::SessionUpdate::ToolCall(t) if t.tool_call_id.0.as_ref() == "e1" => Some(t),
            _ => None,
        })
        .expect("the edit's call");
    assert_eq!(
        call.content,
        vec![acp::ToolCallContent::Diff(expected.clone())]
    );
    let result = tool_output(&seen.updates, "e1");
    assert_eq!(
        result[0],
        acp::ToolCallContent::Diff(expected),
        "{result:?}"
    );
    assert!(
        content_text(&result).contains("Edited README.md"),
        "{result:?}"
    );
    // The read has no diff.
    assert!(
        !tool_output(&seen.updates, "r1")
            .iter()
            .any(|c| matches!(c, acp::ToolCallContent::Diff(_)))
    );
    // How full the context is, after each model request.
    let usage: Vec<_> = seen
        .updates
        .iter()
        .filter_map(|u| match u {
            acp::SessionUpdate::UsageUpdate(u) => Some((u.used, u.size)),
            _ => None,
        })
        .collect();
    assert_eq!(usage.len(), 3, "{usage:?}");
    assert!(
        usage.iter().all(|&(used, size)| used > 0 && size == 32_000),
        "{usage:?}"
    );
}

fn user_text(updates: &[acp::SessionUpdate]) -> String {
    updates
        .iter()
        .filter_map(|u| match u {
            acp::SessionUpdate::UserMessageChunk(acp::ContentChunk {
                content: acp::ContentBlock::Text(t),
                ..
            }) => Some(t.text.as_str()),
            _ => None,
        })
        .collect()
}

fn titles(updates: &[acp::SessionUpdate]) -> Vec<String> {
    updates
        .iter()
        .filter_map(|u| match u {
            acp::SessionUpdate::SessionInfoUpdate(i) => match &i.title {
                agent_client_protocol::schema::MaybeUndefined::Value(t) => Some(t.clone()),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn conversations_are_saved_listed_loaded_and_deleted() {
    let (_tmp, root) = workspace();
    let state = tempfile::tempdir().expect("state");
    let factory = |steps: Vec<Step>| Factory {
        provider: Arc::new(ScriptedProvider::new(steps)),
        approval: ApprovalMode::Ask,
        fail: false,
        real_tools: false,
        state: Some(state.path().to_owned()),
        controls: None,
    };

    // First editor run: a conversation, saved after the prompt, with a title.
    let root2 = root.clone();
    let saved_id: Shared<Option<acp::SessionId>> = Arc::default();
    let saved_id2 = saved_id.clone();
    let first = with_client(
        factory(vec![
            Step::tool("c1", "read_file", json!({"path": "README.md"})),
            Step::text("It is 42."),
        ]),
        &[],
        async move |cx| {
            let init = initialize(&cx).await?;
            let caps = &init.agent_capabilities;
            assert!(caps.load_session);
            let sessions = &caps.session_capabilities;
            assert!(sessions.list.is_some() && sessions.delete.is_some());
            assert!(sessions.resume.is_some() && sessions.close.is_some());
            let id = new_session(&cx, &root2).await?;
            cx.send_request(prompt(&id, "remember   the\nanswer"))
                .block_task()
                .await?;
            *lock(&saved_id2) = Some(id);
            Ok(())
        },
    )
    .await;
    assert_eq!(titles(&lock(&first).updates), vec!["remember the answer"]);
    let id = lock(&saved_id).clone().expect("an id");

    // Second editor run (a new agent process): list, load with a replay, go on, resume, close, delete.
    let provider = Arc::new(ScriptedProvider::new([Step::text("Still 42.")]));
    let second = Factory {
        provider: provider.clone(),
        ..factory(Vec::new())
    };
    let root2 = root.clone();
    let id2 = id.clone();
    let seen = with_client(second, &[], async move |cx| {
        initialize(&cx).await?;
        let list = |cwd: Option<PathBuf>| {
            let mut request = acp::ListSessionsRequest::new();
            request.cwd = cwd;
            cx.send_request(request).block_task()
        };
        let here = list(Some(root2.clone())).await?;
        assert_eq!(here.sessions.len(), 1, "{here:?}");
        let info = &here.sessions[0];
        assert_eq!(info.session_id, id2);
        assert_eq!(info.cwd, root2);
        assert_eq!(info.title.as_deref(), Some("remember the answer"));
        let when = info.updated_at.clone().expect("updated_at");
        assert!(
            when.len() == 20 && when.ends_with('Z') && when.as_bytes()[10] == b'T',
            "{when}"
        );
        assert_eq!(list(None).await?.sessions.len(), 1);
        let elsewhere = tempfile::tempdir().expect("elsewhere");
        assert!(
            list(Some(elsewhere.path().to_owned()))
                .await?
                .sessions
                .is_empty()
        );

        cx.send_request(acp::LoadSessionRequest::new(id2.clone(), &root2))
            .block_task()
            .await?;
        cx.send_request(prompt(&id2, "and now?"))
            .block_task()
            .await?;

        cx.send_request(acp::ResumeSessionRequest::new(id2.clone(), &root2))
            .block_task()
            .await?;
        cx.send_request(acp::CloseSessionRequest::new(id2.clone()))
            .block_task()
            .await?;
        let gone = cx.send_request(prompt(&id2, "hello?")).block_task().await;
        assert!(gone.is_err(), "a closed session takes no prompts");

        let missing = cx
            .send_request(acp::LoadSessionRequest::new(
                acp::SessionId::new("1-nope"),
                &root2,
            ))
            .block_task()
            .await
            .expect_err("no such conversation");
        assert!(
            missing.message.contains("no saved conversation 1-nope"),
            "{missing:?}"
        );

        cx.send_request(acp::DeleteSessionRequest::new(id2.clone()))
            .block_task()
            .await?;
        assert!(list(None).await?.sessions.is_empty());
        let again = cx
            .send_request(acp::DeleteSessionRequest::new(id2.clone()))
            .block_task()
            .await;
        assert!(again.is_err(), "nothing left to delete");
        Ok(())
    })
    .await;

    let seen = lock(&seen);
    // The load replayed the conversation: the prompt, the tool call and its result, and the answer.
    assert!(
        user_text(&seen.updates).starts_with("remember   the\nanswer"),
        "{:?}",
        seen.updates
    );
    let call = seen
        .updates
        .iter()
        .find_map(|u| match u {
            acp::SessionUpdate::ToolCall(t) => Some(t),
            _ => None,
        })
        .expect("the replayed call");
    assert_eq!(call.title, "Read README.md");
    assert_eq!(call.kind, acp::ToolKind::Read);
    assert!(content_text(&tool_output(&seen.updates, "c1")).contains("The answer is 42."));
    assert!(
        message_text(&seen.updates).starts_with("It is 42."),
        "{}",
        message_text(&seen.updates)
    );
    assert!(titles(&seen.updates).contains(&"remember the answer".to_owned()));
    // The model got the loaded history with the new prompt.
    let request = &provider.requests()[0];
    assert_eq!(request.messages[0].text(), "remember   the\nanswer");
    assert_eq!(
        request.messages.last().map(|m| m.text()),
        Some("and now?".to_owned())
    );
}

/// Switches models and modes the way the CLI does, without config.
#[derive(Debug)]
struct FakeControls(Arc<ScriptedProvider>);

impl SessionControls for FakeControls {
    fn models(&self) -> BoxFuture<'static, Vec<(String, String)>> {
        Box::pin(async {
            vec![
                ("fake/m".to_owned(), String::new()),
                ("fake/big".to_owned(), "the bigger one".to_owned()),
            ]
        })
    }

    fn switch_model(&self, id: &str, session: &mut Session) -> Result<(), String> {
        let (_, model) = id.split_once('/').ok_or("not provider/model")?;
        let mut config = session.config().clone();
        config.model = model.to_owned();
        config.effort = None;
        session.switch_model(self.0.clone(), config);
        Ok(())
    }

    fn set_mode(&self, mode: &str, session: &mut Session) -> Result<(), String> {
        let approval = ApprovalMode::ALL
            .into_iter()
            .find(|m| m.as_str() == mode)
            .unwrap_or(ApprovalMode::ReadOnly);
        session.set_approval(approval, format!("sys ({mode})"));
        Ok(())
    }
}

fn current(options: &[acp::SessionConfigOption], id: &str) -> String {
    let option = options
        .iter()
        .find(|o| &*o.id.0 == id)
        .unwrap_or_else(|| panic!("no {id} option"));
    match &option.kind {
        acp::SessionConfigKind::Select(select) => select.current_value.0.to_string(),
        other => panic!("{id} is {other:?}"),
    }
}

fn choice_values(options: &[acp::SessionConfigOption], id: &str) -> Vec<String> {
    let option = options.iter().find(|o| &*o.id.0 == id).expect("option");
    match &option.kind {
        acp::SessionConfigKind::Select(select) => match &select.options {
            acp::SessionConfigSelectOptions::Ungrouped(list) => {
                list.iter().map(|o| o.value.0.to_string()).collect()
            }
            other => panic!("grouped: {other:?}"),
        },
        other => panic!("{other:?}"),
    }
}

/// The client picks the mode, the model and the effort; the next prompt uses them.
#[tokio::test]
async fn the_client_switches_mode_model_and_effort() {
    let (_tmp, root) = workspace();
    let provider = Arc::new(ScriptedProvider::new([Step::text("hi")]));
    let factory = Factory {
        provider: provider.clone(),
        approval: ApprovalMode::Ask,
        fail: false,
        real_tools: false,
        state: None,
        controls: Some(Arc::new(FakeControls(provider.clone()))),
    };
    let seen = with_client(factory, &[], async |cx| {
        initialize(&cx).await?;
        let created = cx
            .send_request(acp::NewSessionRequest::new(&root))
            .block_task()
            .await?;
        let id = created.session_id;
        let modes = created.modes.expect("modes");
        assert_eq!(&*modes.current_mode_id.0, "ask");
        assert_eq!(modes.available_modes.len(), smith_acp::MODES.len());
        let options = created.config_options.expect("config options");
        assert_eq!(current(&options, "mode"), "ask");
        assert_eq!(current(&options, "model"), "fake/m");
        assert_eq!(current(&options, "effort"), "default");

        let set = |option: &str, value: &str| {
            acp::SetSessionConfigOptionRequest::new(
                id.clone(),
                option.to_owned(),
                acp::SessionConfigOptionValue::value_id(value.to_owned()),
            )
        };
        let options = cx
            .send_request(set("model", "fake/big"))
            .block_task()
            .await?
            .config_options;
        assert_eq!(current(&options, "model"), "fake/big");
        let options = cx
            .send_request(set("effort", "high"))
            .block_task()
            .await?
            .config_options;
        assert_eq!(current(&options, "effort"), "high");
        assert!(
            cx.send_request(set("effort", "turbo"))
                .block_task()
                .await
                .is_err()
        );
        assert!(
            cx.send_request(set("colour", "red"))
                .block_task()
                .await
                .is_err()
        );
        cx.send_request(set("mode", "auto-edit"))
            .block_task()
            .await?;
        cx.send_request(acp::SetSessionModeRequest::new(id.clone(), "plan"))
            .block_task()
            .await?;
        assert!(
            cx.send_request(acp::SetSessionModeRequest::new(id.clone(), "yolo"))
                .block_task()
                .await
                .is_err()
        );
        cx.send_request(prompt(&id, "hello")).block_task().await?;
        Ok(())
    })
    .await;

    let request = &provider.requests()[0];
    assert_eq!(request.model, "big");
    assert_eq!(request.effort, Some(smith_config::Effort::High));
    assert_eq!(request.system, "sys (plan)");
    let updates = &lock(&seen).updates;
    assert!(updates.iter().any(|u| matches!(u,
        acp::SessionUpdate::CurrentModeUpdate(m) if &*m.current_mode_id.0 == "auto-edit")));
    let listed = updates.iter().find_map(|u| match u {
        acp::SessionUpdate::ConfigOptionUpdate(c)
            if choice_values(&c.config_options, "model").len() > 1 =>
        {
            Some(choice_values(&c.config_options, "model"))
        }
        _ => None,
    });
    assert_eq!(
        listed,
        Some(vec!["fake/m".to_owned(), "fake/big".to_owned()])
    );
    assert!(
        updates.iter().any(|u| matches!(u,
        acp::SessionUpdate::ConfigOptionUpdate(c) if current(&c.config_options, "mode") == "plan"))
    );
}

/// Without controls a session offers only the effort, and no modes.
#[tokio::test]
async fn without_controls_only_the_effort_is_offered() {
    let (_tmp, root) = workspace();
    let factory = Factory {
        provider: Arc::new(ScriptedProvider::new([])),
        approval: ApprovalMode::Ask,
        fail: false,
        real_tools: false,
        state: None,
        controls: None,
    };
    with_client(factory, &[], async |cx| {
        initialize(&cx).await?;
        let created = cx
            .send_request(acp::NewSessionRequest::new(&root))
            .block_task()
            .await?;
        assert!(created.modes.is_none());
        let options = created.config_options.expect("options");
        assert_eq!(options.len(), 1);
        assert_eq!(current(&options, "effort"), "default");
        let model = acp::SetSessionConfigOptionRequest::new(
            created.session_id,
            "model".to_owned(),
            acp::SessionConfigOptionValue::value_id("x/y".to_owned()),
        );
        assert!(cx.send_request(model).block_task().await.is_err());
        Ok(())
    })
    .await;
}
