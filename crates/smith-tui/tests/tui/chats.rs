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
