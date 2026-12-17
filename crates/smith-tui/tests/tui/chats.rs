use std::io;
use std::sync::Arc;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use futures_util::{StreamExt, stream};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use smith_providers::mock::{ScriptedProvider, Step};
use smith_tui::{App, Entry, Status, approvals, run_app};

use crate::common::{FakeModels, keys, screen, session};

#[tokio::test(flavor = "multi_thread")]
async fn a_worktree_chat_opens_and_closes_when_its_worktree_goes() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (approver, inbox) = approvals();
    let first = session(tmp.path(), Arc::new(ScriptedProvider::new([])), approver);
    let models: Arc<dyn smith_tui::Host> = Arc::new(FakeModels::default());
    let mut terminal = Terminal::new(TestBackend::new(100, 20)).expect("terminal");
    let app = run_app(
        &mut terminal,
        stream::iter(keys("/worktree new feature")),
        first,
        inbox,
        Some(models.clone()),
        App::new(Status::default()),
    )
    .await
    .expect("run");
    let names: Vec<&str> = app.tabs.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["chat 1", "feature"]);
    assert!(
        app.entries
            .contains(&Entry::Notice("a new chat in its own git worktree".into()))
    );

    // Removing the worktree closes its chat; what was said shows in the chat left.
    let (approver, inbox) = approvals();
    let second = session(tmp.path(), Arc::new(ScriptedProvider::new([])), approver);
    // Typed once the new chat is there, as a person would.
    let pause = stream::once(tokio::time::sleep(std::time::Duration::from_millis(500)))
        .filter_map(|()| async { None::<io::Result<Event>> });
    let input = stream::iter(keys("/worktree new feature"))
        .chain(pause)
        .chain(stream::iter(keys("/worktree remove")));
    let app = run_app(
        &mut terminal,
        Box::pin(input),
        second,
        inbox,
        Some(models),
        App::new(Status::default()),
    )
    .await
    .expect("run");
    assert_eq!(app.tabs.len(), 1);
    assert!(
        app.entries
            .contains(&Entry::Notice("removed the worktree".into()))
    );
}

/// Ctrl+N opens a second chat on the same workspace and switches to it; a prompt there stays in its transcript;
/// Alt+←/→ and a click on a tab move between the chats.
#[tokio::test(flavor = "multi_thread")]
async fn a_second_chat_has_its_own_transcript() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (approver, inbox) = approvals();
    let provider = Arc::new(ScriptedProvider::new([Step::text("hi from two")]));
    let session = session(tmp.path(), provider, approver);
    let host = Arc::new(FakeModels::default());
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).expect("terminal");
    let key =
        |code, modifiers| -> io::Result<Event> { Ok(Event::Key(KeyEvent::new(code, modifiers))) };
    let click = |column, row| -> io::Result<Event> {
        use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
        Ok(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }))
    };
    // Paced: the new chat exists once its session arrives, and the prompt has to finish before switching.
    let steps: Vec<(Vec<io::Result<Event>>, u64)> = vec![
        (vec![key(KeyCode::Char('n'), KeyModifiers::CONTROL)], 300),
        (keys("hello in two"), 500),
        (vec![key(KeyCode::Left, KeyModifiers::ALT)], 50),
        // " 1 chat 1 " is ten columns and the active chat's × three, so column 13 is chat 2's tab; a click
        // below the tab row switches nothing.
        (vec![click(13, 0)], 50),
        (vec![click(2, 5)], 0),
    ];
    let input = stream::iter(steps).then(|(events, pause)| async move {
        tokio::time::sleep(std::time::Duration::from_millis(pause)).await;
        stream::iter(events)
    });
    let input = Box::pin(input.flatten());
    let app = run_app(
        &mut terminal,
        input,
        session,
        inbox,
        Some(host as Arc<dyn smith_tui::Host>),
        App::new(Status::default()),
    )
    .await
    .expect("run");
    assert_eq!(app.tabs.len(), 2);
    assert_eq!(app.active_tab, 1);
    assert_eq!(app.tabs[1].name, "chat 2");
    assert!(
        app.entries.contains(&Entry::User("hello in two".into())),
        "{:#?}",
        app.entries
    );
    assert!(
        app.entries
            .contains(&Entry::Assistant("hi from two".into()))
    );
    let shown = screen(&terminal);
    assert!(
        shown.contains("1 chat 1") && shown.contains("2 chat 2"),
        "{shown}"
    );
}

/// The tab row's + opens a chat, and the × after the active chat closes it.
#[tokio::test(flavor = "multi_thread")]
async fn the_tab_row_buttons_open_and_close_chats() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    let tmp = tempfile::tempdir().expect("tempdir");
    let (approver, inbox) = approvals();
    let session = session(tmp.path(), Arc::new(ScriptedProvider::new([])), approver);
    let host = Arc::new(FakeModels::default());
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).expect("terminal");
    let click = |column, row| -> io::Result<Event> {
        Ok(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }))
    };
    // " 1 chat 1 " is ten columns, so column 11 is the + after it. Then " 2 chat 2 " is ten columns and the
    // active chat's × is three, so column 21 closes chat 2.
    let steps: Vec<(Vec<io::Result<Event>>, u64)> =
        vec![(vec![click(11, 0)], 300), (vec![click(21, 0)], 300)];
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
    assert_eq!(app.tabs.len(), 1, "+ opened chat 2 and × closed it again");
    assert_eq!(app.active_tab, 0);
}

/// Ctrl+N opens a chat at once, even while this one's prompt is still running.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_chat_opens_while_a_prompt_runs() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (approver, inbox) = approvals();
    let session = session(
        tmp.path(),
        Arc::new(ScriptedProvider::new([Step::Hang])),
        approver,
    );
    let host = Arc::new(FakeModels::default());
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).expect("terminal");
    let key =
        |code, modifiers| -> io::Result<Event> { Ok(Event::Key(KeyEvent::new(code, modifiers))) };
    // If the new chat waited for the prompt, it would open only after Ctrl+C, and be the one shown at the end.
    let steps: Vec<(Vec<io::Result<Event>>, u64)> = vec![
        (keys("wait"), 0),
        (vec![key(KeyCode::Char('n'), KeyModifiers::CONTROL)], 300),
        (vec![key(KeyCode::Left, KeyModifiers::ALT)], 300),
        (vec![key(KeyCode::Char('c'), KeyModifiers::CONTROL)], 100),
    ];
    let input = stream::iter(steps).then(|(events, pause)| async move {
        tokio::time::sleep(std::time::Duration::from_millis(pause)).await;
        stream::iter(events)
    });
    let app = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        run_app(
            &mut terminal,
            Box::pin(input.flatten()),
            session,
            inbox,
            Some(host as Arc<dyn smith_tui::Host>),
            App::new(Status::default()),
        ),
    )
    .await
    .expect("finishes")
    .expect("run");
    assert_eq!(app.tabs.len(), 2);
    assert_eq!(
        app.active_tab, 0,
        "back on the first chat, whose prompt was cancelled"
    );
    assert!(app.entries.contains(&Entry::User("wait".into())));
    assert!(!app.busy);
}

/// `/open <path>` opens a chat in another project and switches to it; the footer shows that project's own model
/// and folder, and a folder that can't be opened leaves the chat as it was.
#[tokio::test(flavor = "multi_thread")]
async fn open_starts_a_chat_in_another_project() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (approver, inbox) = approvals();
    let first = session(tmp.path(), Arc::new(ScriptedProvider::new([])), approver);
    let models: Arc<dyn smith_tui::Host> = Arc::new(FakeModels::default());
    let mut terminal = Terminal::new(TestBackend::new(100, 20)).expect("terminal");
    let app = run_app(
        &mut terminal,
        stream::iter(keys("/open other")),
        first,
        inbox,
        Some(models.clone()),
        App::new(Status {
            model: "first/model".into(),
            ..Status::default()
        }),
    )
    .await
    .expect("run");
    let names: Vec<&str> = app.tabs.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["chat 1", "other"]);
    assert!(
        app.entries
            .contains(&Entry::Notice("a new chat in other".into()))
    );
    assert_eq!(app.status.root, "~/other");
    assert_eq!(app.status.model, "other/model");

    let (approver, inbox) = approvals();
    let second = session(tmp.path(), Arc::new(ScriptedProvider::new([])), approver);
    let app = run_app(
        &mut terminal,
        stream::iter(keys("/open missing")),
        second,
        inbox,
        Some(models),
        App::new(Status::default()),
    )
    .await
    .expect("run");
    assert_eq!(app.tabs.len(), 1);
    assert!(
        app.entries
            .contains(&Entry::Error("can't open missing: no such folder".into()))
    );
}

/// Runs one chat whose agent is scripted with `steps`, in a TUI where `answers` are typed (one key each, after the
/// agent has had time to ask); `children` sessions may be started.
async fn run_spawning(
    steps: Vec<Step>,
    answers: &str,
    children: usize,
) -> (App, Arc<ScriptedProvider>) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (approver, inbox) = approvals();
    let provider = Arc::new(ScriptedProvider::new(steps));
    let first = session(tmp.path(), provider.clone(), approver);
    let host: Arc<dyn smith_tui::Host> = Arc::new(FakeModels {
        children,
        ..FakeModels::default()
    });
    let mut input: Vec<Box<dyn futures_util::Stream<Item = io::Result<Event>> + Send + Unpin>> =
        vec![Box::new(stream::iter(keys("start them")))];
    for answer in answers.chars() {
        // Lazy: a sleep made up front would start counting now, and all the pauses would end together.
        let pause = stream::once(async {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        })
        .filter_map(|()| async { None::<io::Result<Event>> });
        input.push(Box::new(Box::pin(pause)));
        input.push(Box::new(stream::iter([Ok(Event::Key(KeyEvent::new(
            KeyCode::Char(answer),
            KeyModifiers::NONE,
        )))])));
    }
    // Long enough for the new session to run its prompt.
    let settle = stream::once(async {
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
    })
    .filter_map(|()| async { None::<io::Result<Event>> });
    input.push(Box::new(Box::pin(settle)));
    let mut terminal = Terminal::new(TestBackend::new(100, 24)).expect("terminal");
    let app = run_app(
        &mut terminal,
        Box::pin(stream::iter(input).flatten()),
        first,
        inbox,
        Some(host),
        App::new(Status::default()),
    )
    .await
    .expect("run");
    (app, provider)
}

fn spawn_step(id: &str, name: &str) -> Step {
    Step::tool(
        id,
        "spawn_session",
        serde_json::json!({"prompt": "look at it", "path": ".", "name": name}),
    )
}

fn tool_result_texts(provider: &ScriptedProvider) -> Vec<String> {
    provider
        .requests()
        .iter()
        .flat_map(|r| r.messages.iter())
        .flat_map(|m| m.content.iter())
        .filter_map(|b| match b {
            smith_providers::ContentBlock::ToolResult { content, .. } => Some(content.clone()),
            _ => None,
        })
        .collect()
}

/// After the user approves, the agent's session opens as a tab beside the chat, without taking the screen; it
/// runs on its own prompt, the agent is told where it is, and the chat gets a note when it finishes.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_the_agent_starts_opens_as_a_tab_after_approval() {
    let (app, provider) = run_spawning(
        vec![spawn_step("p1", "helper"), Step::text("it's running")],
        "y",
        2,
    )
    .await;
    let names: Vec<&str> = app.tabs.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["chat 1", "helper"]);
    assert_eq!(app.active_tab, 0, "the screen stays where it was");
    let notes: Vec<&str> = app
        .entries
        .iter()
        .filter_map(|e| match e {
            Entry::Notice(n) => Some(n.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        notes
            .iter()
            .any(|n| n.starts_with("the agent started a session: helper (tab 2")),
        "{notes:#?}"
    );
    assert!(
        notes.contains(&"session helper finished: child says hi"),
        "{notes:#?}"
    );
    let results = tool_result_texts(&provider);
    assert!(
        results
            .iter()
            .any(|r| r.starts_with("started a session named \"helper\"")),
        "{results:#?}"
    );
}

/// A refusal starts nothing; and a chat's agent can't have more sessions open than `max_child_sessions` says.
#[tokio::test(flavor = "multi_thread")]
async fn refused_or_over_the_limit_a_session_is_not_started() {
    let (app, provider) = run_spawning(
        vec![spawn_step("p1", "helper"), Step::text("understood")],
        "n",
        2,
    )
    .await;
    assert_eq!(app.tabs.len(), 1, "{:?}", app.tabs);
    assert!(
        tool_result_texts(&provider)
            .iter()
            .any(|r| r.starts_with("not approved")),
        "{:?}",
        tool_result_texts(&provider)
    );

    let (app, provider) = run_spawning(
        vec![
            spawn_step("p1", "one"),
            spawn_step("p2", "two"),
            Step::text("ok"),
        ],
        "yy",
        1,
    )
    .await;
    let names: Vec<&str> = app.tabs.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["chat 1", "one"], "the second is over the limit");
    assert!(
        tool_result_texts(&provider)
            .iter()
            .any(|r| r.contains("the limit is 1")),
        "{:?}",
        tool_result_texts(&provider)
    );
}

/// Without a limit above zero the agent isn't offered the tool at all.
#[tokio::test(flavor = "multi_thread")]
async fn the_tool_is_not_offered_when_the_limit_is_zero() {
    let (_, provider) = run_spawning(vec![Step::text("hi")], "", 0).await;
    assert!(
        provider.requests()[0]
            .tools
            .iter()
            .all(|t| t.name != "spawn_session")
    );
    let (_, provider) = run_spawning(vec![Step::text("hi")], "", 1).await;
    assert!(
        provider.requests()[0]
            .tools
            .iter()
            .any(|t| t.name == "spawn_session")
    );
}
