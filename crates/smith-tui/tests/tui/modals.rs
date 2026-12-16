use std::io;
use std::sync::Arc;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use futures_util::{StreamExt, stream};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::json;
use smith_providers::ContentBlock;
use smith_providers::mock::{ScriptedProvider, Step};
use smith_tui::{App, Entry, Status, approvals, run_app};

use crate::common::{keys, screen, session_with};

/// With the terminal in the background, a waiting approval and a finished prompt notify; in front, nothing does.
#[tokio::test(flavor = "multi_thread")]
async fn notifies_when_the_terminal_is_in_the_background() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (approver, inbox) = approvals();
    let provider = Arc::new(ScriptedProvider::new([
        Step::tool(
            "w1",
            "write_file",
            json!({"path": "notes.txt", "content": "hello\n"}),
        ),
        Step::text("wrote it"),
        Step::text("again"),
    ]));
    let mut tools = smith_tools::read_only_tools();
    tools.push(Arc::new(smith_tools::WriteFile));
    let session = session_with(tmp.path(), provider, approver, tools);
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).expect("terminal");
    let sent = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let log = sent.clone();
    let mut app = App::new(Status::default());
    app.notifier = Some(smith_tui::notify::Notifier::new(
        smith_config::NotificationsConfig::default(),
        |k| (k == "TERM_PROGRAM").then(|| "iTerm.app".to_owned()),
        Arc::new(move |s: &str| log.lock().expect("lock").push(s.to_owned())),
    ));
    let steps: Vec<(Vec<io::Result<Event>>, u64)> = vec![
        (vec![Ok(Event::FocusLost)], 0),
        (keys("write notes"), 0),
        (
            vec![Ok(Event::Key(KeyEvent::new(
                KeyCode::Char('y'),
                KeyModifiers::NONE,
            )))],
            400,
        ),
        (vec![Ok(Event::FocusGained)], 400),
        (keys("once more"), 0),
        (Vec::new(), 400),
    ];
    let input = stream::iter(steps).then(|(events, pause)| async move {
        tokio::time::sleep(std::time::Duration::from_millis(pause)).await;
        stream::iter(events)
    });
    run_app(
        &mut terminal,
        Box::pin(input.flatten()),
        session,
        inbox,
        None,
        app,
    )
    .await
    .expect("run");
    assert_eq!(
        *sent.lock().expect("lock"),
        [
            "\x1b]9;smith · chat 1: approve? Write notes.txt\x07",
            "\x1b]9;smith · chat 1: done\x07"
        ]
    );
}

#[tokio::test]
async fn a_pasted_key_is_shown_as_dots_and_returned() {
    let mut terminal = Terminal::new(TestBackend::new(80, 16)).expect("terminal");
    let input = smith_tui::SecretInput::new("OpenAI API key", "Paste an API key for OpenAI.");
    let events = vec![
        Ok(Event::Paste("sk-secret-123\n".into())),
        Ok(Event::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        ))),
    ];
    let key = smith_tui::ask_secret_on(&mut terminal, stream::iter(events), input)
        .await
        .expect("ran");
    assert_eq!(key.as_deref(), Some("sk-secret-123"));
    let shown = screen(&terminal);
    assert!(shown.contains("OpenAI API key"), "{shown}");
    assert!(shown.contains("••••••••••••• (13 characters)"), "{shown}");
    assert!(!shown.contains("secret"), "the key isn't shown: {shown}");

    let input = smith_tui::SecretInput::new("k", "");
    let esc = vec![Ok(Event::Key(KeyEvent::new(
        KeyCode::Esc,
        KeyModifiers::NONE,
    )))];
    let back = smith_tui::ask_secret_on(&mut terminal, stream::iter(esc), input)
        .await
        .expect("ran");
    assert_eq!(back, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn deny_with_feedback_reaches_the_model() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (approver, inbox) = approvals();
    let provider = Arc::new(ScriptedProvider::new([
        Step::tool(
            "w1",
            "write_file",
            json!({"path": "wrong.txt", "content": "hi\n"}),
        ),
        Step::text("okay, skipping wrong.txt"),
    ]));
    let mut tools = smith_tools::read_only_tools();
    tools.push(Arc::new(smith_tools::WriteFile));
    let session = session_with(tmp.path(), provider.clone(), approver, tools);
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).expect("terminal");

    let mut deny_keys: Vec<io::Result<Event>> = vec![Ok(Event::Key(KeyEvent::new(
        KeyCode::Char('f'),
        KeyModifiers::NONE,
    )))];
    deny_keys.extend(keys("write right.txt instead"));

    let steps: Vec<(Vec<io::Result<Event>>, u64)> = vec![
        (keys("create a file"), 0),
        (deny_keys, 300),
        (Vec::new(), 300),
    ];
    let input = stream::iter(steps).then(|(events, pause)| async move {
        tokio::time::sleep(std::time::Duration::from_millis(pause)).await;
        stream::iter(events)
    });
    let app = run_app(
        &mut terminal,
        Box::pin(input.flatten()),
        session,
        inbox,
        None,
        App::new(Status::default()),
    )
    .await
    .expect("run");

    assert!(!tmp.path().join("wrong.txt").exists());
    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    let tool_reply = requests[1].messages.last().expect("tool result message");
    assert!(
        tool_reply.content.iter().any(|b| matches!(
            b,
            ContentBlock::ToolResult { content, is_error: true, .. }
            if content.contains("not approved by user: write right.txt instead")
        )),
        "{:#?}",
        tool_reply.content
    );
    assert!(app.entries.iter().any(|e| matches!(
        e,
        Entry::Assistant(text) if text.contains("skipping wrong.txt")
    )));
}

#[tokio::test(flavor = "multi_thread")]
async fn clicking_approval_button_approves_tool_call() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};

    let tmp = tempfile::tempdir().expect("tempdir");
    let (approver, inbox) = approvals();
    let provider = Arc::new(ScriptedProvider::new([
        Step::tool(
            "w1",
            "write_file",
            json!({"path": "clicked.txt", "content": "hi\n"}),
        ),
        Step::text("wrote clicked.txt"),
    ]));
    let mut tools = smith_tools::read_only_tools();
    tools.push(Arc::new(smith_tools::WriteFile));
    let session = session_with(tmp.path(), provider, approver, tools);
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).expect("terminal");

    // In 80x24, WriteFile ("Write clicked.txt" + 4-line diff + wrapped buttons) centers a 76x13 popup
    // at (2, 6), placing the [y] allow pill at x=3..14, y=16.
    let click = Ok(Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 5,
        row: 16,
        modifiers: KeyModifiers::NONE,
    }));
    let steps: Vec<(Vec<io::Result<Event>>, u64)> = vec![
        (keys("create clicked.txt"), 0),
        (vec![click], 300),
        (Vec::new(), 300),
    ];
    let input = stream::iter(steps).then(|(events, pause)| async move {
        tokio::time::sleep(std::time::Duration::from_millis(pause)).await;
        stream::iter(events)
    });
    let app = run_app(
        &mut terminal,
        Box::pin(input.flatten()),
        session,
        inbox,
        None,
        App::new(Status::default()),
    )
    .await
    .expect("run");

    assert_eq!(
        std::fs::read_to_string(tmp.path().join("clicked.txt")).expect("clicked.txt"),
        "hi\n"
    );
    assert!(
        app.entries
            .iter()
            .any(|e| matches!(e, Entry::Notice(n) if n == "allowed: Write clicked.txt")),
        "{:#?}",
        app.entries
    );
    assert!(app.entries.iter().any(|e| matches!(
        e,
        Entry::Assistant(text) if text.contains("wrote clicked.txt")
    )));
}
