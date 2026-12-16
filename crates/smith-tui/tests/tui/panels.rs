use std::io;
use std::sync::Arc;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use futures_util::{StreamExt, stream};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::json;
use smith_providers::mock::{ScriptedProvider, Step};
use smith_tui::{App, Entry, Status, approvals, run_app};

use crate::common::{FakeModels, keys, screen, session, session_with};

/// With the local server down, the footer says so, without waiting for a prompt to fail.
#[tokio::test(flavor = "multi_thread")]
async fn the_footer_says_when_the_local_server_is_down() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (approver, inbox) = approvals();
    let session = session(tmp.path(), Arc::new(ScriptedProvider::new([])), approver);
    let host = Arc::new(FakeModels {
        down: true,
        ..FakeModels::default()
    });
    let mut terminal = Terminal::new(TestBackend::new(100, 10)).expect("terminal");
    // Idle for a while, so the background check runs a few times.
    let steps: Vec<(Vec<io::Result<Event>>, u64)> = vec![(Vec::new(), 300)];
    let input = stream::iter(steps).then(|(events, pause)| async move {
        tokio::time::sleep(std::time::Duration::from_millis(pause)).await;
        stream::iter(events)
    });
    run_app(
        &mut terminal,
        Box::pin(input.flatten()),
        session,
        inbox,
        Some(host as Arc<dyn smith_tui::Host>),
        App::new(Status {
            model: "fake/m".into(),
            ..Status::default()
        }),
    )
    .await
    .expect("run");
    let shown = screen(&terminal);
    assert!(shown.contains("○ fake not running"), "{shown}");
}

/// The context gauge and token count stay on screen however long the workspace path is.
#[tokio::test(flavor = "multi_thread")]
async fn the_status_line_keeps_the_numbers() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (approver, inbox) = approvals();
    let session = session(tmp.path(), Arc::new(ScriptedProvider::new([])), approver);
    let mut terminal = Terminal::new(TestBackend::new(60, 10)).expect("terminal");
    let status = Status {
        model: "fake/m".into(),
        root: format!("/very/{}/repo", "long/".repeat(20)),
        tokens: 9000,
        context: Some((12_000, Some(16_000))),
        ..Status::default()
    };
    run_app(
        &mut terminal,
        stream::iter(Vec::new()),
        session,
        inbox,
        None,
        App::new(status),
    )
    .await
    .expect("run");
    let shown = screen(&terminal);
    let last = shown.lines().last().expect("status line");
    assert!(
        last.contains("context 75% of 16") && last.contains("tokens"),
        "{last}"
    );
    assert!(last.contains("smith · fake/m"), "{last}");
}

/// The mouse wheel scrolls the transcript.
#[tokio::test(flavor = "multi_thread")]
async fn the_wheel_scrolls_the_transcript() {
    use crossterm::event::{MouseEvent, MouseEventKind};
    let tmp = tempfile::tempdir().expect("tempdir");
    let (approver, inbox) = approvals();
    let session = session(tmp.path(), Arc::new(ScriptedProvider::new([])), approver);
    // Nine rows: the tab row takes one of them, and the transcript keeps the four it had.
    let mut terminal = Terminal::new(TestBackend::new(40, 9)).expect("terminal");
    let mut app = App::new(Status::default());
    for i in 0..30 {
        app.entries.push(Entry::Notice(format!("line {i}")));
    }
    let wheel = |kind| {
        Ok(Event::Mouse(MouseEvent {
            kind,
            column: 5,
            row: 2,
            modifiers: KeyModifiers::NONE,
        }))
    };
    let input = vec![
        wheel(MouseEventKind::ScrollUp),
        wheel(MouseEventKind::ScrollUp),
        wheel(MouseEventKind::ScrollDown),
        wheel(MouseEventKind::Moved),
    ];
    let app = run_app(
        &mut terminal,
        stream::iter(input),
        session,
        inbox,
        None,
        app,
    )
    .await
    .expect("run");
    assert_eq!(app.scroll, 3);
    assert!(
        screen(&terminal).contains("line 26"),
        "{}",
        screen(&terminal)
    );
}

/// The side panel lists the chats and the saved conversations; a click on a saved one opens it in a new chat,
/// and a conversation open in one chat is never opened in another (`/resume` switches to it instead).
#[tokio::test(flavor = "multi_thread")]
async fn the_panel_opens_saved_conversations_once() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    let tmp = tempfile::tempdir().expect("tempdir");
    let (approver, inbox) = approvals();
    let session = session(tmp.path(), Arc::new(ScriptedProvider::new([])), approver);
    let host = Arc::new(FakeModels::default());
    let mut terminal = Terminal::new(TestBackend::new(130, 30)).expect("terminal");
    let click = |column, row| -> io::Result<Event> {
        Ok(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }))
    };
    // The panel's text starts at column 130 - 34 + 2. The tab row is always there, so with one chat: "Chats" on
    // row 1, "1 chat 1" on row 2, the label on row 3, then the saved conversation on row 4. With two chats, chat 1
    // is on row 2.
    let steps: Vec<(Vec<io::Result<Event>>, u64)> = vec![
        (
            vec![Ok(Event::Key(KeyEvent::new(
                KeyCode::F(2),
                KeyModifiers::NONE,
            )))],
            0,
        ),
        (vec![click(100, 4)], 500),
        (vec![click(100, 2)], 500),
        (keys("/resume 1-a"), 100),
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
        Some(host as Arc<dyn smith_tui::Host>),
        App::new(Status::default()),
    )
    .await
    .expect("run");
    assert_eq!(app.tabs.len(), 2, "one new chat, not two");
    assert_eq!(
        app.active_tab, 1,
        "/resume switched to the chat that has it"
    );
    assert!(
        app.entries
            .contains(&Entry::User("where is the answer".into())),
        "{:#?}",
        app.entries
    );
    assert!(
        app.toasts
            .iter()
            .any(|t| t.message == "that conversation is open in this chat"),
        "{:#?}",
        app.toasts
    );
    assert!(
        screen(&terminal).contains("that conversation is open in this chat"),
        "{}",
        screen(&terminal)
    );
}

/// The model's to-do list shows in the status line while the panel is hidden, and in the panel after F2.
#[tokio::test(flavor = "multi_thread")]
async fn the_to_do_list_shows_in_the_status_line_and_the_panel() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (approver, inbox) = approvals();
    let provider = Arc::new(ScriptedProvider::new([
        Step::tool(
            "t",
            "todo_write",
            json!({"todos": [
                {"content": "read the code", "status": "completed"},
                {"content": "fix the parser", "status": "in_progress"},
            ]}),
        ),
        Step::text("on it"),
    ]));
    let mut tools = smith_tools::read_only_tools();
    tools.push(Arc::new(smith_tools::TodoWrite));
    let session = session_with(tmp.path(), provider, approver, tools);
    let mut terminal = Terminal::new(TestBackend::new(130, 24)).expect("terminal");
    let f2 = || -> io::Result<Event> {
        Ok(Event::Key(KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE)))
    };
    let steps: Vec<(Vec<io::Result<Event>>, u64)> = vec![
        (keys("plan it"), 0),
        (Vec::new(), 400),
        (vec![f2()], 0),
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
    assert_eq!(app.todos.len(), 2);
    let shown = screen(&terminal);
    assert!(shown.contains("To-do · 1/2 done"), "{shown}");
    assert!(shown.contains("▶ fix the parser"), "{shown}");
    assert!(!shown.contains("to-do 1/2"), "not twice: {shown}");
}

#[tokio::test(flavor = "multi_thread")]
async fn copy_persistent_history_and_narrow_drawer_work_end_to_end() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let history_path = tmp.path().join("history.jsonl");
    let (approver, inbox) = approvals();
    let provider = Arc::new(ScriptedProvider::new([Step::text(
        "Try:\n```rust\nprintln!(\"hi\");\n```",
    )]));
    let session = session(tmp.path(), provider, approver);
    let copied = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let log = copied.clone();
    let mut app = App::new(Status::default());
    app.clipboard = Some(smith_tui::Clipboard::new(
        false,
        Arc::new(move |seq: &str| log.lock().expect("lock").push(seq.to_owned())),
    ));
    app.history_path = Some(history_path.clone());

    // Narrow 80-col terminal: F2 opens the panel as a drawer, Esc closes it, then prompt + /copy code runs.
    let mut terminal = Terminal::new(TestBackend::new(80, 20)).expect("terminal");
    let steps: Vec<(Vec<io::Result<Event>>, u64)> = vec![
        (
            vec![
                Ok(Event::Key(KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE))),
                Ok(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))),
            ],
            0,
        ),
        (keys("show a rust snippet"), 50),
        (keys("/copy code"), 300),
        (Vec::new(), 150),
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
        app,
    )
    .await
    .expect("run");

    // OSC 52 sequence contains base64(`println!("hi");`).
    let seqs = copied.lock().expect("lock");
    assert_eq!(seqs.len(), 1, "{seqs:?}");
    assert!(seqs[0].starts_with("\x1b]52;c;"), "{seqs:?}");
    assert!(
        app.toasts
            .iter()
            .any(|t| t.message.contains("copied last rust code block")),
        "{:#?}",
        app.toasts
    );
    // Prompt was saved to persistent history.
    assert_eq!(
        smith_tui::history::load(&history_path),
        ["show a rust snippet"]
    );
}
