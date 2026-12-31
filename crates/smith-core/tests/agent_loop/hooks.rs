use std::fs;
use std::sync::Arc;

use serde_json::json;
use smith_config::{ApprovalMode, Limits};
use smith_core::AgentEvent;
use smith_providers::ContentBlock;
use smith_providers::mock::{ScriptedProvider, Step};

use crate::common::{ApproveAll, fixture, run, sent, session_with};

fn hook(event: smith_config::HookEvent, command: &str, paths: &[&str]) -> smith_config::HookConfig {
    smith_config::HookConfig {
        event,
        command: command.into(),
        paths: paths.iter().map(|p| (*p).to_owned()).collect(),
    }
}

/// `after_edit` hooks run on matching edited files and report failures and changes with the edit's result;
/// `before_command` hooks can block a command; `prompt_end` hooks send the model back to work, a few times.
#[tokio::test]
async fn hooks_run_around_edits_commands_and_the_prompt_end() {
    use smith_config::HookEvent::{AfterEdit, BeforeCommand, PromptEnd};
    let fx = fixture(ApprovalMode::Ask);
    let provider = Arc::new(ScriptedProvider::new([
        Step::tool(
            "w1",
            "write_file",
            json!({"path": "notes.txt", "content": "hello\n"}),
        ),
        Step::tool(
            "w2",
            "write_file",
            json!({"path": "other.md", "content": "x\n"}),
        ),
        Step::tool("c1", "shell", json!({"command": "echo ran> ran.txt"})),
        Step::text("done"),
        Step::text("done again"),
        Step::text("still done"),
        Step::text("really done"),
    ]));
    let mut s = session_with(
        &fx,
        provider.clone(),
        Limits::default(),
        vec![
            Arc::new(smith_tools::WriteFile),
            Arc::new(smith_tools::Shell::detect(None)),
        ],
        Arc::new(ApproveAll),
        None,
    )
    .with_hooks(
        smith_core::Hooks::new(&[
            hook(AfterEdit, "echo formatted>> {files}", &["*.txt"]),
            hook(AfterEdit, "exit 1", &["*.txt"]),
            hook(BeforeCommand, "exit 1", &[]),
            hook(PromptEnd, "exit 1", &[]),
        ])
        .expect("hooks"),
    );
    let (report, events) = run(&mut s, "write notes").await;
    assert_eq!(report.text, "really done");

    let results: Vec<(String, bool)> = provider.requests()[1..4]
        .iter()
        .map(|r| {
            r.messages
                .last()
                .and_then(|m| {
                    m.content.iter().find_map(|b| match b {
                        ContentBlock::ToolResult {
                            content, is_error, ..
                        } => Some((content.clone(), *is_error)),
                        _ => None,
                    })
                })
                .expect("a result")
        })
        .collect();
    let (notes, error) = &results[0];
    assert!(!error, "{notes}");
    assert!(notes.contains("after_edit hook `exit 1` failed"), "{notes}");
    assert!(
        notes.contains("hook `echo formatted>> {files}` changed notes.txt; read again"),
        "{notes}"
    );
    assert!(
        fs::read_to_string(fx.ws.root().join("notes.txt"))
            .expect("notes")
            .contains("formatted")
    );
    assert!(
        !results[1].0.contains("hook"),
        "*.md doesn't match: {}",
        results[1].0
    );
    assert!(
        results[2].1
            && results[2]
                .0
                .starts_with("blocked by the user's before_command hook `exit 1`")
    );
    assert!(
        !fx.ws.root().join("ran.txt").exists(),
        "the blocked command didn't run"
    );

    let feedback = sent(&provider, 4);
    assert!(
        feedback.starts_with("The user's prompt_end hook `exit 1` failed")
            && feedback.contains("[exit code 1]"),
        "{feedback}"
    );
    assert_eq!(
        provider.requests().len(),
        7,
        "the first answer and three more"
    );
    assert!(events.iter().any(
        |e| matches!(e, AgentEvent::Notice { message } if message.contains("still fail after 3 tries"))
    ));
    assert!(events.iter().any(
        |e| matches!(e, AgentEvent::ToolCall { title, .. } if title == "after_edit hook: echo formatted>> 'notes.txt'" || title == "after_edit hook: echo formatted>> \"notes.txt\"")
    ));
}

/// A stand-in for `shell` that says which commands it was asked to run.
#[derive(Debug)]
struct Recorder(Arc<std::sync::Mutex<Vec<String>>>);

impl smith_tools::Tool for Recorder {
    fn name(&self) -> &str {
        "shell"
    }
    fn description(&self) -> &str {
        "runs a command"
    }
    fn input_schema(&self) -> serde_json::Value {
        json!({"type": "object"})
    }
    fn kind(&self) -> smith_policy::ToolKind {
        smith_policy::ToolKind::Execute
    }
    fn action(
        &self,
        _: &smith_tools::Workspace,
        _: &serde_json::Value,
    ) -> Result<smith_policy::Action, smith_tools::ToolError> {
        Ok(smith_policy::Action::new(smith_policy::ToolKind::Execute)
            .running(vec!["recorded".into()]))
    }
    fn call(
        &self,
        _: Arc<smith_tools::Workspace>,
        input: serde_json::Value,
    ) -> futures_util::future::BoxFuture<'static, smith_tools::ToolResult> {
        let command = input["command"].as_str().unwrap_or_default().to_owned();
        self.0.lock().expect("lock").push(command);
        Box::pin(async { Ok("[exit code 0]".to_owned()) })
    }
}

/// Cancelling while a `before_command` hook starts must not let the command it guards through.
#[tokio::test]
async fn a_cancelled_before_command_hook_blocks_the_command() {
    let fx = fixture(ApprovalMode::Ask);
    let provider = Arc::new(ScriptedProvider::new([
        Step::tools(&[
            ("c1", "shell", json!({"command": "guarded"})),
            ("c2", "shell", json!({"command": "next"})),
        ]),
        Step::text("done"),
    ]));
    let ran = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut s = session_with(
        &fx,
        provider,
        Limits::default(),
        vec![Arc::new(Recorder(ran.clone()))],
        Arc::new(ApproveAll),
        None,
    )
    .with_hooks(
        smith_core::Hooks::new(&[hook(smith_config::HookEvent::BeforeCommand, "check", &[])])
            .expect("hooks"),
    );
    let cancel = tokio_util::sync::CancellationToken::new();
    let token = cancel.clone();
    let mut announced = Vec::new();
    let mut on_event = |event: AgentEvent| {
        if let AgentEvent::ToolCall { id, title, .. } = event {
            if title.starts_with("before_command hook") {
                token.cancel();
            }
            announced.push(id);
        }
    };
    let report = s.run("go", &mut on_event, &cancel).await.expect("run");
    assert_eq!(report.stop, smith_core::StopReason::Cancelled);
    assert!(
        !ran.lock().expect("lock").iter().any(|c| c == "guarded"),
        "{report:?}"
    );
    assert!(
        !announced.iter().any(|id| id == "c2"),
        "the next call was announced: {announced:?}"
    );
}

/// Cancelled while an `after_edit` hook runs: the model's next call isn't even announced.
#[tokio::test]
async fn cancelling_an_after_edit_hook_stops_the_turn() {
    let fx = fixture(ApprovalMode::AutoEdit);
    let provider = Arc::new(ScriptedProvider::new([Step::tools(&[
        ("w1", "write_file", json!({"path": "a.txt", "content": "a"})),
        ("w2", "write_file", json!({"path": "b.txt", "content": "b"})),
    ])]));
    let mut s = session_with(
        &fx,
        provider,
        Limits::default(),
        vec![
            Arc::new(smith_tools::WriteFile),
            Arc::new(Recorder(Arc::default())),
        ],
        Arc::new(ApproveAll),
        None,
    )
    .with_hooks(
        smith_core::Hooks::new(&[hook(smith_config::HookEvent::AfterEdit, "fmt", &[])])
            .expect("hooks"),
    );
    let cancel = tokio_util::sync::CancellationToken::new();
    let token = cancel.clone();
    let mut calls = Vec::new();
    let report = s
        .run(
            "go",
            &mut |event| {
                if let AgentEvent::ToolCall { title, .. } = event {
                    if title.starts_with("after_edit hook") {
                        token.cancel();
                    }
                    calls.push(title);
                }
            },
            &cancel,
        )
        .await
        .expect("run");
    assert_eq!(report.stop, smith_core::StopReason::Cancelled);
    assert_eq!(calls.len(), 2, "the edit and its hook: {calls:?}");
    assert!(!fx.ws.root().join("b.txt").exists());
}
