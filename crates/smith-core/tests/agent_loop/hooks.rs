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
