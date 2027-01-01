use std::fs;
use std::io;
use std::sync::Arc;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use futures_util::{StreamExt, stream};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::json;
use smith_config::{ApprovalMode, Config, Limits};
use smith_core::{Session, SessionConfig};
use smith_policy::Policy;
use smith_providers::ContentBlock;
use smith_providers::mock::{ScriptedProvider, Step};
use smith_tools::Workspace;
use smith_tui::{App, Entry, Status, ToolState, approvals, run_app};

use crate::common::{FakeModels, keys, screen, session};

#[tokio::test(flavor = "multi_thread")]
async fn slash_commands_run_without_the_model() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (approver, inbox) = approvals();
    let session = session(tmp.path(), Arc::new(ScriptedProvider::new([])), approver);
    let mut terminal = Terminal::new(TestBackend::new(80, 20)).expect("terminal");
    let mut input = keys("/help");
    // The help page is a viewer, which takes every key until Esc closes it.
    input.push(Ok(Event::Key(KeyEvent::new(
        KeyCode::Esc,
        KeyModifiers::NONE,
    ))));
    input.extend(keys("/nope"));
    input.extend(keys("/quit"));
    input.extend(keys("never sent"));
    let app = run_app(
        &mut terminal,
        stream::iter(input),
        session,
        inbox,
        None,
        App::new(Status::default()),
    )
    .await
    .expect("run");
    assert_eq!(
        app.entries.len(),
        1,
        "/help must not write to the transcript"
    );
    assert_eq!(
        app.entries[0],
        Entry::Error("unknown command /nope; try /help".into())
    );
    assert_eq!(app.entries.len(), 1, "quit stops reading input");
}

#[tokio::test(flavor = "multi_thread")]
async fn help_is_a_formatted_page() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (approver, inbox) = approvals();
    let session = session(tmp.path(), Arc::new(ScriptedProvider::new([])), approver);
    let mut terminal = Terminal::new(TestBackend::new(100, 40)).expect("terminal");
    run_app(
        &mut terminal,
        stream::iter(keys("/help")),
        session,
        inbox,
        None,
        App::new(Status::default()),
    )
    .await
    .expect("run");
    let shown = screen(&terminal);
    // Markdown is rendered: headings lose their hashes, and tables and bullets are drawn.
    assert!(shown.contains("Keys"), "{shown}");
    assert!(!shown.contains("# Keys"), "{shown}");
    assert!(
        shown.contains("Shift+Tab") && shown.contains("switch mode"),
        "{shown}"
    );
    assert!(shown.contains("/undo"), "{shown}");
    assert!(
        shown.contains("• `@path`") || shown.contains("• @path"),
        "{shown}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn model_command_lists_and_switches() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (approver, inbox) = approvals();
    let session = session(tmp.path(), Arc::new(ScriptedProvider::new([])), approver);
    let models = Arc::new(FakeModels::default());
    let mut terminal = Terminal::new(TestBackend::new(80, 20)).expect("terminal");
    let status = Status {
        model: "fake/a".into(),
        ..Status::default()
    };
    let mut input = keys("/model fake/b");
    input.extend(keys("/model fake/missing"));
    input.extend(keys("/model"));
    let app = run_app(
        &mut terminal,
        stream::iter(input),
        session,
        inbox,
        Some(models.clone() as Arc<dyn smith_tui::Host>),
        App::new(status),
    )
    .await
    .expect("run");
    assert_eq!(app.status.model, "fake/b");
    assert_eq!(
        *models.switched.lock().expect("lock"),
        [("fake/b".to_owned(), false)]
    );
    assert!(
        app.entries
            .contains(&Entry::Notice("now using fake/b".into()))
    );
    assert!(app.entries.contains(&Entry::Error(
        "can't switch to fake/missing: no such model".into()
    )));
    // The picker is open on the list, with the current model selected.
    let picker = app.picker.as_ref().expect("picker");
    let labels: Vec<&str> = picker.choices.iter().map(|c| c.label.as_str()).collect();
    assert_eq!(labels, ["fake/a", "fake/b", "Add a provider…"]);
    assert_eq!(picker.choices[picker.selected].label, "fake/b");
    let shown = screen(&terminal);
    assert!(shown.contains("› fake/b"), "{shown}");
    assert!(shown.contains("make it the default"), "{shown}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_provider_is_added_from_the_chat_and_its_model_used() {
    let press = |code| Ok(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)));
    for (finish, model) in [(KeyCode::Enter, "fake/my llm"), (KeyCode::Esc, "fake/a")] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (approver, inbox) = approvals();
        let session = session(tmp.path(), Arc::new(ScriptedProvider::new([])), approver);
        let models = Arc::new(FakeModels::default());
        let mut terminal = Terminal::new(TestBackend::new(80, 20)).expect("terminal");
        let mut input = keys("/provider add");
        // Typed after the text it starts with, then the last question.
        input.extend(keys("llm"));
        input.push(press(finish));
        let app = run_app(
            &mut terminal,
            stream::iter(input),
            session,
            inbox,
            Some(models.clone() as Arc<dyn smith_tui::Host>),
            App::new(Status {
                model: "fake/a".into(),
                ..Status::default()
            }),
        )
        .await
        .expect("run");
        assert_eq!(app.status.model, model, "{:?}", app.entries);
    }
}

/// Shift+Tab cycles the mode; in plan mode a finished answer offers to carry the plan out, which switches to the
/// chosen mode and sends the go-ahead.
#[tokio::test(flavor = "multi_thread")]
async fn plan_mode_offers_to_carry_out_the_plan() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (approver, inbox) = approvals();
    let provider = Arc::new(ScriptedProvider::new([
        Step::text("1. Change a.rs\n2. Run the tests"),
        Step::text("Done."),
    ]));
    let session = session(tmp.path(), provider.clone(), approver);
    let host = Arc::new(FakeModels::default());
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).expect("terminal");
    let back_tab = || {
        Ok(Event::Key(KeyEvent::new(
            KeyCode::BackTab,
            KeyModifiers::SHIFT,
        )))
    };
    // ask → auto-edit → auto → plan
    let mut input: Vec<io::Result<Event>> = vec![back_tab(), back_tab(), back_tab()];
    input.extend(keys("plan the change"));
    let app = run_app(
        &mut terminal,
        stream::iter(input),
        session,
        inbox,
        Some(host.clone() as Arc<dyn smith_tui::Host>),
        App::new(Status::default()),
    )
    .await
    .expect("run");
    use smith_config::ApprovalMode as A;
    use smith_tui::Mode;
    assert_eq!(
        *host.modes.lock().expect("lock"),
        [
            Mode::Approval(A::AutoEdit),
            Mode::Approval(A::Auto),
            Mode::Plan
        ]
    );
    assert_eq!(app.status.mode, Mode::Plan);
    let picker = app.picker.as_ref().expect("the plan offer");
    assert_eq!(picker.title, "Carry out this plan?");
    assert!(screen(&terminal).contains("plan mode"));
}

/// With a model for plan mode, the footer shows it there, and the chat's own again after.
#[tokio::test(flavor = "multi_thread")]
async fn plan_mode_shows_the_model_it_uses() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let back_tab = || {
        Ok(Event::Key(KeyEvent::new(
            KeyCode::BackTab,
            KeyModifiers::SHIFT,
        )))
    };
    // ask → auto-edit → auto → plan → ask
    for (presses, model) in [(3, "fake/planner"), (4, "fake/chat")] {
        let (approver, inbox) = approvals();
        let provider = Arc::new(ScriptedProvider::new([Step::text("hello")]));
        let session = session(tmp.path(), provider, approver);
        let host = Arc::new(FakeModels {
            planner: true,
            ..FakeModels::default()
        });
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).expect("terminal");
        let mut input: Vec<io::Result<Event>> = (0..presses).map(|_| back_tab()).collect();
        input.extend(keys("hi"));
        let app = run_app(
            &mut terminal,
            stream::iter(input),
            session,
            inbox,
            Some(host as Arc<dyn smith_tui::Host>),
            App::new(Status::default()),
        )
        .await
        .expect("run");
        assert_eq!(app.status.model, model);
    }
}

/// `/diff` opens the workspace's changes in the viewer.
#[tokio::test(flavor = "multi_thread")]
async fn diff_opens_the_viewer() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (approver, inbox) = approvals();
    let session = session(tmp.path(), Arc::new(ScriptedProvider::new([])), approver);
    let host = Arc::new(FakeModels::default());
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).expect("terminal");
    let app = run_app(
        &mut terminal,
        stream::iter(keys("/diff")),
        session,
        inbox,
        Some(host as Arc<dyn smith_tui::Host>),
        App::new(Status::default()),
    )
    .await
    .expect("run");
    let viewer = app.viewer.as_ref().expect("viewer");
    assert!(
        viewer
            .lines
            .iter()
            .any(|(l, k)| l == "+new" && *k == smith_tui::LineKind::Added)
    );
    assert!(screen(&terminal).contains("Workspace changes"));
}

/// A conversation resumed at start shows its transcript; `/resume` lists the saved ones.
#[tokio::test(flavor = "multi_thread")]
async fn resuming_rebuilds_the_transcript() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (approver, inbox) = approvals();
    let session = session(tmp.path(), Arc::new(ScriptedProvider::new([])), approver);
    let host = Arc::new(FakeModels::default());
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).expect("terminal");
    let mut app = App::new(Status::default());
    app.resume = Some("1-a".into());
    let app = run_app(
        &mut terminal,
        stream::iter(keys("/resume")),
        session,
        inbox,
        Some(host as Arc<dyn smith_tui::Host>),
        app,
    )
    .await
    .expect("run");
    assert_eq!(app.entries[0], Entry::User("where is the answer".into()));
    assert!(
        matches!(&app.entries[1], Entry::Tool { title, state: ToolState::Done, preview, .. }
            if title == "Read README.md" && preview.contains("42")),
        "{:#?}",
        app.entries
    );
    assert_eq!(app.entries[2], Entry::Assistant("It's 42.".into()));
    assert!(app.entries.contains(&Entry::Notice("resumed it".into())));
    let picker = app.picker.as_ref().expect("the resume picker");
    assert_eq!(picker.title, "Resume a conversation");
    assert_eq!(picker.choices[0].label, "where is the answer");
    assert!(
        picker.choices[0]
            .detail
            .starts_with("2 min ago · 1 prompt · fake/m")
    );
    assert_eq!(app.session_ids, ["1-a"]);
}

/// `/rewind` picks an earlier prompt, then what goes back: here the conversation and the file the agent made.
/// The prompt comes back to the input.
#[tokio::test(flavor = "multi_thread")]
async fn rewind_takes_back_the_conversation_and_the_files() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().join("ws");
    fs::create_dir_all(&root).expect("mkdir");
    let cfg = Config {
        approval: ApprovalMode::AutoEdit,
        ..Config::default()
    };
    let policy = Policy::new(&cfg, None).expect("policy").with_sandbox(true);
    let ws = Workspace::open(&root, policy.paths().clone())
        .expect("workspace")
        .with_checkpoints(smith_tools::CheckpointStore::new(
            &tmp.path().join("state"),
            &root,
        ));
    let (approver, inbox) = approvals();
    let provider = Arc::new(ScriptedProvider::new([
        Step::tool(
            "w",
            "write_file",
            json!({"path": "new.txt", "content": "hi\n"}),
        ),
        Step::text("made it"),
        Step::text("second answer"),
    ]));
    let mut tools = smith_tools::read_only_tools();
    tools.push(Arc::new(smith_tools::WriteFile));
    let session = Session::new(
        provider,
        tools,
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
            effort: None,
            auto_compact_at: None,
            compact_when_full: false,
            pack: false,
            fresh_steps: false,
            images: false,
        },
    );
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).expect("terminal");
    let key =
        |code| -> io::Result<Event> { Ok(Event::Key(KeyEvent::new(code, KeyModifiers::NONE))) };
    // The picker lists the newest prompt first: Down picks "make a file"; Enter takes the first choice,
    // the conversation and the files.
    let steps: Vec<(Vec<io::Result<Event>>, u64)> = vec![
        (keys("make a file"), 0),
        (keys("second"), 400),
        (keys("/rewind"), 400),
        (vec![key(KeyCode::Down), key(KeyCode::Enter)], 300),
        (vec![key(KeyCode::Enter)], 100),
        (Vec::new(), 400),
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
    assert!(
        !root.join("new.txt").exists(),
        "the file the agent made is gone"
    );
    assert_eq!(app.input, "make a file", "the prompt is back to edit");
    assert!(
        !app.entries.iter().any(|e| matches!(e, Entry::User(_))),
        "{:#?}",
        app.entries
    );
    assert!(app.entries.iter().any(
        |e| matches!(e, Entry::Notice(n) if n.contains("went back") && n.contains("deleted new.txt"))
    ));
}

/// `/effort off` reaches the next request, and the status line shows it.
#[tokio::test(flavor = "multi_thread")]
async fn effort_reaches_the_next_request() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (approver, inbox) = approvals();
    let provider = Arc::new(ScriptedProvider::new([Step::text("hi")]));
    let session = session(tmp.path(), provider.clone(), approver);
    let mut terminal = Terminal::new(TestBackend::new(100, 20)).expect("terminal");
    let steps: Vec<(Vec<io::Result<Event>>, u64)> = vec![
        (keys("/effort off"), 0),
        (keys("hello"), 300),
        (Vec::new(), 400),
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
    assert_eq!(app.status.effort, Some(smith_config::Effort::Off));
    assert_eq!(
        provider.requests()[0].effort,
        Some(smith_config::Effort::Off)
    );
    assert!(
        screen(&terminal).contains("effort off"),
        "{}",
        screen(&terminal)
    );
}

/// `/goal` runs rounds until the model says it's done; the panel shows the goal and where it stands.
#[tokio::test(flavor = "multi_thread")]
async fn a_goal_runs_rounds_until_done() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (approver, inbox) = approvals();
    let provider = Arc::new(ScriptedProvider::new([
        Step::text("started"),
        Step::text("finished it\n\nGOAL: DONE"),
    ]));
    let session = session(tmp.path(), provider.clone(), approver);
    let mut terminal = Terminal::new(TestBackend::new(130, 24)).expect("terminal");
    let f2 = || -> io::Result<Event> {
        Ok(Event::Key(KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE)))
    };
    let steps: Vec<(Vec<io::Result<Event>>, u64)> = vec![
        (vec![f2()], 0),
        (keys("/goal tidy the readme"), 100),
        (Vec::new(), 500),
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
        App::new(Status {
            mode: smith_tui::Mode::Approval(ApprovalMode::AutoEdit),
            ..Status::default()
        }),
    )
    .await
    .expect("run");
    assert_eq!(provider.requests().len(), 2, "two rounds");
    assert!(
        app.entries
            .iter()
            .any(|e| matches!(e, Entry::Notice(n) if n == "goal met in 2 rounds")),
        "{:#?}",
        app.entries
    );
    let shown = screen(&terminal);
    assert!(
        shown.contains("Goal · round 2 of 20") && shown.contains("tidy the readme"),
        "{shown}"
    );
    assert!(!app.busy);
}

/// A custom command from `.agent-smith/commands` sends its filled-in template; rewinding brings back what
/// was typed.
#[tokio::test(flavor = "multi_thread")]
async fn a_custom_command_sends_its_prompt() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path().join(smith_core::PROJECT_COMMANDS_DIR);
    fs::create_dir_all(&dir).expect("mkdir");
    fs::write(
        dir.join("explain.md"),
        "---\ndescription: Explain a file\nargument-hint: <file>\n---\nExplain $1 to a newcomer.\n",
    )
    .expect("write");
    let (approver, inbox) = approvals();
    let provider = Arc::new(ScriptedProvider::new([Step::text("it holds the answer")]));
    let session = session(tmp.path(), provider.clone(), approver);
    let mut terminal = Terminal::new(TestBackend::new(100, 20)).expect("terminal");
    let steps: Vec<(Vec<io::Result<Event>>, u64)> = vec![
        (Vec::new(), 200),
        (keys("/explain README.md"), 0),
        (Vec::new(), 400),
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
    let request = &provider.requests()[0];
    let sent: String = request
        .messages
        .last()
        .expect("message")
        .content
        .iter()
        .filter_map(|b| match b {
            smith_providers::ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(sent, "Explain README.md to a newcomer.");
    assert!(
        app.entries
            .iter()
            .any(|e| matches!(e, Entry::User(u) if u == "/explain README.md"))
    );
    assert!(
        app.entries
            .iter()
            .any(|e| matches!(e, Entry::Notice(n) if n.starts_with("/explain: the prompt from"))),
        "{:#?}",
        app.entries
    );
}

/// `/compact` summarizes the conversation; the next prompt goes out with only the summary before it.
#[tokio::test(flavor = "multi_thread")]
async fn compact_replaces_the_conversation_with_its_summary() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (approver, inbox) = approvals();
    let provider = Arc::new(ScriptedProvider::new([
        Step::text("first answer"),
        Step::text("We talked about the first question."),
        Step::text("second answer"),
    ]));
    let session = session(tmp.path(), provider.clone(), approver);
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).expect("terminal");
    let steps: Vec<(Vec<io::Result<Event>>, u64)> = vec![
        (keys("first question"), 300),
        (keys("/compact"), 300),
        (keys("second question"), 300),
    ];
    let input = stream::iter(steps).then(|(events, pause)| async move {
        let mut events = events;
        tokio::time::sleep(std::time::Duration::from_millis(pause)).await;
        events.push(Ok(Event::FocusGained));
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
    assert!(
        app.entries.iter().any(|e| matches!(e, Entry::Notice(n)
            if n.starts_with("compacted the conversation") && n.ends_with("We talked about the first question."))),
        "{:#?}",
        app.entries
    );
    let last = &provider.requests()[2];
    assert_eq!(last.messages.len(), 1, "{:?}", last.messages);
    let texts: Vec<&str> = last.messages[0]
        .content
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(texts[0].ends_with("We talked about the first question."));
    assert_eq!(texts[1], "second question");
}

/// `/context` opens the breakdown of what fills the window, and `/context all` the same with every item.
#[tokio::test(flavor = "multi_thread")]
async fn context_opens_the_breakdown() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (approver, inbox) = approvals();
    let first = session(tmp.path(), Arc::new(ScriptedProvider::new([])), approver);
    let mut terminal = Terminal::new(TestBackend::new(100, 40)).expect("terminal");
    let app = run_app(
        &mut terminal,
        stream::iter(keys("/context")),
        first,
        inbox,
        None,
        App::new(Status::default()),
    )
    .await
    .expect("run");
    let viewer = app.viewer.as_ref().expect("viewer");
    assert_eq!(viewer.title, "Context");
    let page = viewer.plain_text();
    for wanted in ["tokens used", "System prompt", "Tools", "read_file"] {
        assert!(page.contains(wanted), "{wanted}: {page}");
    }
    assert!(screen(&terminal).contains("Context"));
    // The side panel is fed after every job, not only by the command.
    assert!(app.context.is_some());

    // Anything but `all` is a usage error, not a page.
    let (approver, inbox) = approvals();
    let second = session(tmp.path(), Arc::new(ScriptedProvider::new([])), approver);
    let app = run_app(
        &mut terminal,
        stream::iter(keys("/context nonsense")),
        second,
        inbox,
        None,
        App::new(Status::default()),
    )
    .await
    .expect("run");
    assert!(app.viewer.is_none());
    assert!(
        app.entries
            .iter()
            .any(|e| matches!(e, Entry::Error(m) if m.contains("usage: /context")))
    );
}
