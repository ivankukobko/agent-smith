use std::fs;
use std::sync::Arc;

use serde_json::json;
use smith_config::{ApprovalMode, Limits};
use smith_core::{AgentEvent, DenyApprovals};
use smith_providers::mock::{ScriptedProvider, Step};
use smith_tools::Workspace;

use crate::common::{ApproveAll, Fx, fixture, run, session_with};

/// Rewinding goes back to before an earlier prompt: the conversation as it was, and the files the agent changed
/// since put back. Going back in the conversation only keeps the later changes reachable from earlier prompts.
#[tokio::test]
async fn rewind_puts_back_the_conversation_and_the_files() {
    let fx = fixture(ApprovalMode::Ask);
    let state = fx._tmp.path().join("state");
    let ws = Workspace::open(fx.ws.root(), fx.policy.paths().clone())
        .expect("workspace")
        .with_checkpoints(smith_tools::CheckpointStore::new(&state, fx.ws.root()));
    let fx = Fx {
        ws: Arc::new(ws),
        ..fx
    };
    let root = fx.ws.root().to_owned();
    let provider = Arc::new(ScriptedProvider::new([
        Step::tool(
            "1",
            "write_file",
            json!({"path": "a.txt", "content": "one\n"}),
        ),
        Step::text("one"),
        Step::tools(&[
            (
                "2",
                "write_file",
                json!({"path": "a.txt", "content": "two\n"}),
            ),
            (
                "3",
                "write_file",
                json!({"path": "b.txt", "content": "b\n"}),
            ),
        ]),
        Step::text("two"),
        Step::text("three"),
    ]));
    let mut s = session_with(
        &fx,
        provider,
        Limits::default(),
        vec![Arc::new(smith_tools::WriteFile)],
        Arc::new(ApproveAll),
        None,
    );
    s.label_next_prompt("first, as typed");
    run(&mut s, "first, with an attached file").await;
    run(&mut s, "second").await;
    assert_eq!(fs::read_to_string(root.join("a.txt")).expect("a"), "two\n");

    let points = s.rewind_points();
    let texts: Vec<&str> = points.iter().map(|p| p.text.as_str()).collect();
    assert_eq!(
        texts,
        ["second", "first, as typed"],
        "newest first, as typed"
    );
    assert_eq!(points[0].files, ["a.txt", "b.txt"]);
    assert_eq!(points[1].files, ["a.txt", "b.txt"]);

    // The conversation only: the files stay.
    let before_second = s.prompt_marks()[1].messages;
    let rewound = s.rewind(1, true, false).expect("rewind");
    assert_eq!(rewound.prompt, "second");
    assert!(rewound.restored.is_empty());
    assert_eq!(s.messages().len(), before_second);
    assert!(root.join("b.txt").exists());

    // A new prompt after that doesn't own the second prompt's changes; the first one still does.
    run(&mut s, "third").await;
    let points = s.rewind_points();
    assert_eq!(points[0].text, "third");
    assert!(points[0].files.is_empty(), "{points:?}");
    assert_eq!(points[1].files, ["a.txt", "b.txt"]);

    // Everything back to before the first prompt.
    let rewound = s.rewind(0, true, true).expect("rewind");
    assert_eq!(rewound.prompt, "first, as typed");
    assert!(!root.join("a.txt").exists() && !root.join("b.txt").exists());
    assert_eq!(rewound.removed.len(), 2, "{rewound:?}");
    assert!(s.messages().is_empty() && s.prompt_marks().is_empty());
    assert!(s.rewind(0, true, true).is_err());
}

/// `todo_write` reports the list as an event, and the session finds the latest list in the conversation, so
/// rewinding brings the earlier one back.
#[tokio::test]
async fn the_to_do_list_follows_the_conversation() {
    let fx = fixture(ApprovalMode::Ask);
    let list = |second: &str| {
        json!({"todos": [
            {"content": "look", "status": "completed"},
            {"content": "fix", "status": second},
        ]})
    };
    let provider = Arc::new(ScriptedProvider::new([
        Step::tool("1", "todo_write", list("in_progress")),
        Step::text("working"),
        Step::tool("2", "todo_write", list("completed")),
        Step::text("done"),
    ]));
    let mut s = session_with(
        &fx,
        provider,
        Limits::default(),
        vec![Arc::new(smith_tools::TodoWrite)],
        Arc::new(DenyApprovals),
        None,
    );
    assert!(s.todos().is_empty());
    let (_, events) = run(&mut s, "start").await;
    let items = events
        .iter()
        .find_map(|e| match e {
            AgentEvent::Todos { items } => Some(items.clone()),
            _ => None,
        })
        .expect("a todos event, without asking for approval");
    assert_eq!(items[1].status, smith_core::TodoStatus::InProgress);
    run(&mut s, "go on").await;
    assert_eq!(smith_core::todo_progress(&s.todos()), "2/2 done");
    s.rewind(1, true, false).expect("rewind");
    assert_eq!(smith_core::todo_progress(&s.todos()), "1/2 done");
}

/// What `/context` and the gauges show is about this conversation, not the one before it.
#[tokio::test]
async fn a_new_or_rewound_conversation_has_no_measured_size() {
    let fx = fixture(ApprovalMode::Ask);
    let provider = Arc::new(ScriptedProvider::new(["1", "2", "3"].map(Step::text)));
    let mut s = session_with(
        &fx,
        provider,
        Limits::default(),
        vec![],
        Arc::new(DenyApprovals),
        None,
    );
    run(&mut s, "a").await;
    assert_eq!(s.context_tokens(), 10);
    s.rewind(0, true, false).expect("rewind");
    assert_eq!(s.context_tokens(), 0, "rewound");
    run(&mut s, "b").await;
    let messages = s.messages().to_vec();
    s.clear();
    assert_eq!(s.context_tokens(), 0, "cleared");
    run(&mut s, "c").await;
    s.restore(messages, Vec::new());
    assert_eq!(s.context_tokens(), 0, "restored");
}
