//! The TUI on a test backend: keys in, a session with a scripted model, the screen and transcript out.

use std::fs;
use std::io;
use std::sync::Arc;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use futures_util::stream;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::json;
use smith_config::{ApprovalMode, Config, Limits};
use smith_core::{Approver, Session, SessionConfig};
use smith_policy::Policy;
use smith_providers::mock::{ScriptedProvider, Step};
use smith_tools::Workspace;
use smith_tui::{App, Entry, Status, ToolState, approvals, run_app};

fn session(
    dir: &std::path::Path,
    provider: Arc<ScriptedProvider>,
    approver: Arc<dyn Approver>,
) -> Session {
    fs::write(dir.join("README.md"), "The answer is 42.\n").expect("write");
    let cfg = Config {
        approval: ApprovalMode::Ask,
        ..Config::default()
    };
    let policy = Policy::new(&cfg, None).expect("policy").with_sandbox(true);
    let ws = Workspace::open(dir, policy.paths().clone()).expect("workspace");
    Session::new(
        provider,
        smith_tools::read_only_tools(),
        Arc::new(ws),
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
}

fn keys(text: &str) -> Vec<io::Result<Event>> {
    let mut out: Vec<io::Result<Event>> = text
        .chars()
        .map(|c| {
            Ok(Event::Key(KeyEvent::new(
                KeyCode::Char(c),
                KeyModifiers::NONE,
            )))
        })
        .collect();
    out.push(Ok(Event::Key(KeyEvent::new(
        KeyCode::Enter,
        KeyModifiers::NONE,
    ))));
    out
}

fn screen(terminal: &Terminal<TestBackend>) -> String {
    let buffer = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..buffer.area.height {
        for x in 0..buffer.area.width {
            out.push_str(buffer[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

#[tokio::test(flavor = "multi_thread")]
async fn a_prompt_streams_into_the_transcript() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let provider = Arc::new(ScriptedProvider::new([
        Step::tool("c1", "read_file", json!({"path": "README.md"})),
        Step::text("The answer is 42."),
    ]));
    let (approver, inbox) = approvals();
    let session = session(tmp.path(), provider, approver);
    let mut terminal = Terminal::new(TestBackend::new(60, 16)).expect("terminal");
    let status = Status {
        model: "fake/m".into(),
        approval: "ask".into(),
        root: "/repo".into(),
        ..Status::default()
    };
    let app = run_app(
        &mut terminal,
        stream::iter(keys("what is the answer?")),
        session,
        inbox,
        App::new(status),
    )
    .await
    .expect("run");

    assert_eq!(app.entries[0], Entry::User("what is the answer?".into()));
    assert!(
        app.entries.iter().any(|e| matches!(e, Entry::Tool { state: ToolState::Done, preview, .. } if preview.contains("42"))),
        "{:#?}",
        app.entries
    );
    assert_eq!(
        app.entries.last(),
        Some(&Entry::Assistant("The answer is 42.".into()))
    );
    assert!(!app.busy);
    let shown = screen(&terminal);
    assert!(shown.contains("› what is the answer?"), "{shown}");
    assert!(shown.contains("✓ Read README.md"), "{shown}");
    assert!(shown.contains("smith · fake/m · ask · /repo"), "{shown}");
}

#[tokio::test(flavor = "multi_thread")]
async fn slash_commands_run_without_the_model() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (approver, inbox) = approvals();
    let session = session(tmp.path(), Arc::new(ScriptedProvider::new([])), approver);
    let mut terminal = Terminal::new(TestBackend::new(80, 20)).expect("terminal");
    let mut input = keys("/help");
    input.extend(keys("/nope"));
    input.extend(keys("/quit"));
    input.extend(keys("never sent"));
    let app = run_app(
        &mut terminal,
        stream::iter(input),
        session,
        inbox,
        App::new(Status::default()),
    )
    .await
    .expect("run");
    assert!(matches!(&app.entries[0], Entry::Notice(help) if help.contains("/undo")));
    assert_eq!(
        app.entries[1],
        Entry::Error("unknown command /nope; try /help".into())
    );
    assert_eq!(app.entries.len(), 2, "quit stops reading input");
}
