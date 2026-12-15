//! The TUI on a test backend: keys in, a session with a scripted model, the screen and transcript out.

use std::fs;
use std::io;
use std::sync::Arc;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use futures_util::{StreamExt, stream};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::style::Color;
use serde_json::json;
use smith_config::{ApprovalMode, Config, Limits};
use smith_core::{Approver, Session, SessionConfig};
use smith_policy::Policy;
use smith_providers::mock::{ScriptedProvider, Step};
use smith_providers::{ContentBlock, Message, Role};
use smith_tools::Workspace;
use smith_tui::{App, Entry, Status, ToolState, approvals, run_app};

fn session(
    dir: &std::path::Path,
    provider: Arc<ScriptedProvider>,
    approver: Arc<dyn Approver>,
) -> Session {
    session_with(dir, provider, approver, smith_tools::read_only_tools())
}

fn session_with(
    dir: &std::path::Path,
    provider: Arc<ScriptedProvider>,
    approver: Arc<dyn Approver>,
    tools: Vec<Arc<dyn smith_tools::Tool>>,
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
        root: "/repo".into(),
        ..Status::default()
    };
    let app = run_app(
        &mut terminal,
        stream::iter(keys("what is the answer?")),
        session,
        inbox,
        None,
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
    // The prompt is shaded across the full row, and the prompt box has rounded corners.
    let buffer = terminal.backend().buffer();
    // Row 0 is the tab row, so the prompt is on row 1.
    assert_eq!(buffer[(0, 1)].bg, Color::Indexed(236), "{shown}");
    assert_eq!(buffer[(59, 1)].bg, Color::Indexed(236), "{shown}");
    assert!(shown.contains("╭") && shown.contains("╰"), "{shown}");
    assert!(
        shown.contains("smith · fake/m · ask mode · /repo"),
        "{shown}"
    );
}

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

/// Stands in for the CLI's model list: two models; remembers what it switched to and saved.
#[derive(Default)]
struct FakeModels {
    switched: std::sync::Mutex<Vec<(String, bool)>>,
    modes: std::sync::Mutex<Vec<smith_tui::Mode>>,
    /// The message counts saved, one per save.
    saves: std::sync::Mutex<Vec<usize>>,
    /// The saved conversation resumed here.
    conversation: std::sync::Mutex<Option<String>>,
    /// The local server doesn't answer.
    down: bool,
}

impl smith_tui::Host for FakeModels {
    fn server(
        &self,
    ) -> futures_util::future::BoxFuture<'static, Option<Result<smith_tui::Server, String>>> {
        let down = self.down;
        Box::pin(async move { down.then(|| Err("Connection refused".to_owned())) })
    }

    fn server_check_every(&self) -> Option<std::time::Duration> {
        self.down.then(|| std::time::Duration::from_millis(20))
    }

    fn models(&self) -> futures_util::future::BoxFuture<'static, Vec<smith_tui::Choice>> {
        Box::pin(async {
            vec![
                smith_tui::Choice::new("fake/a", "loaded"),
                smith_tui::Choice::new("fake/b", ""),
            ]
        })
    }
    fn switch_model(&self, id: &str, _: &mut Session) -> Result<(), String> {
        if id == "fake/missing" {
            return Err("no such model".into());
        }
        self.switched
            .lock()
            .expect("lock")
            .push((id.to_owned(), false));
        Ok(())
    }
    fn save_default_model(&self, id: &str) -> Result<String, String> {
        self.switched
            .lock()
            .expect("lock")
            .push((id.to_owned(), true));
        Ok("saved".into())
    }
    fn save_session(&self, session: &Session) -> Result<(), String> {
        self.saves
            .lock()
            .expect("lock")
            .push(session.messages().len());
        Ok(())
    }
    fn saved_sessions(&self) -> Vec<smith_core::SessionInfo> {
        vec![smith_core::SessionInfo {
            id: "1-a".into(),
            workspace: std::path::PathBuf::from("/w"),
            title: "where is the answer".into(),
            model: "fake/m".into(),
            updated: smith_core::unix_now() - 120,
            prompts: 1,
        }]
    }
    fn conversation(&self) -> Option<String> {
        self.conversation.lock().expect("lock").clone()
    }
    fn resume_session(&self, id: &str, session: &mut Session) -> Result<String, String> {
        assert_eq!(id, "1-a");
        *self.conversation.lock().expect("lock") = Some(id.to_owned());
        session.restore(
            vec![
                Message::user_text("where is the answer"),
                Message {
                    role: Role::Assistant,
                    content: vec![ContentBlock::ToolUse {
                        id: "r1".into(),
                        name: "read_file".into(),
                        input: json!({"path": "README.md"}),
                    }],
                },
                Message {
                    role: Role::User,
                    content: vec![ContentBlock::ToolResult {
                        tool_use_id: "r1".into(),
                        content: "1\tThe answer is 42.".into(),
                        is_error: false,
                    }],
                },
                Message {
                    role: Role::Assistant,
                    content: vec![ContentBlock::Text {
                        text: "It's 42.".into(),
                    }],
                },
            ],
            Vec::new(),
        );
        Ok("resumed it".into())
    }
    fn fork(&self) -> Option<Arc<dyn smith_tui::Host>> {
        Some(Arc::new(FakeModels::default()))
    }
    fn worktree_chat(
        &self,
        name: Option<String>,
        approver: Arc<dyn smith_core::Approver>,
    ) -> futures_util::future::BoxFuture<'static, Result<Box<smith_tui::NewChat>, String>> {
        let dir = tempfile::tempdir().expect("tempdir").keep();
        Box::pin(async move {
            Ok(Box::new(smith_tui::NewChat {
                session: session(&dir, Arc::new(ScriptedProvider::new([])), approver),
                host: Some(Arc::new(FakeModels::default())),
                name,
                notices: vec!["a new chat in its own git worktree".into()],
            }))
        })
    }
    fn worktree(
        &self,
        command: smith_tui::WorktreeCommand,
    ) -> futures_util::future::BoxFuture<'static, Result<(String, bool), String>> {
        Box::pin(async move {
            match command {
                smith_tui::WorktreeCommand::Remove { force: false } => {
                    Ok(("removed the worktree".into(), true))
                }
                other => Err(format!("unexpected {other:?}")),
            }
        })
    }
    fn diff(&self, _: &Session) -> Result<String, String> {
        Ok("--- a/x\n+++ b/x\n@@ -1 +1 @@\n-old\n+new\n".into())
    }
    fn set_mode(&self, mode: smith_tui::Mode, _: &mut Session) -> Result<(), String> {
        self.modes.lock().expect("lock").push(mode);
        Ok(())
    }
}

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
    assert_eq!(picker.choices.len(), 2);
    assert_eq!(picker.choices[picker.selected].label, "fake/b");
    let shown = screen(&terminal);
    assert!(shown.contains("› fake/b"), "{shown}");
    assert!(shown.contains("make it the default"), "{shown}");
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

/// An edit's diff shows under it in the transcript (here it is denied: the input ends before anyone answers).
#[tokio::test(flavor = "multi_thread")]
async fn edits_show_their_diff() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (approver, inbox) = approvals();
    let provider = Arc::new(ScriptedProvider::new([
        Step::tool(
            "w1",
            "write_file",
            json!({"path": "notes.txt", "content": "hello\n"}),
        ),
        Step::text("ok"),
    ]));
    let mut tools = smith_tools::read_only_tools();
    tools.push(Arc::new(smith_tools::WriteFile));
    let session = session_with(tmp.path(), provider, approver, tools);
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).expect("terminal");
    let app = run_app(
        &mut terminal,
        stream::iter(keys("write notes")),
        session,
        inbox,
        None,
        App::new(Status::default()),
    )
    .await
    .expect("run");
    let diff = app.entries.iter().find_map(|e| match e {
        Entry::Tool { diff, .. } => Some(diff.clone()),
        _ => None,
    });
    assert!(
        diff.is_some_and(|d| d.contains("+hello")),
        "{:#?}",
        app.entries
    );
    assert!(screen(&terminal).contains("+hello"));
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

/// Each finished prompt saves the conversation.
#[tokio::test(flavor = "multi_thread")]
async fn prompts_save_the_conversation() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (approver, inbox) = approvals();
    let provider = Arc::new(ScriptedProvider::new([Step::text("hi")]));
    let session = session(tmp.path(), provider, approver);
    let host = Arc::new(FakeModels::default());
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).expect("terminal");
    run_app(
        &mut terminal,
        stream::iter(keys("hello")),
        session,
        inbox,
        Some(host.clone() as Arc<dyn smith_tui::Host>),
        App::new(Status::default()),
    )
    .await
    .expect("run");
    assert_eq!(*host.saves.lock().expect("lock"), [2]);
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

/// `!command` output and `@file` contents reach the model with the next prompt, which was queued while the
/// command ran.
#[tokio::test(flavor = "multi_thread")]
async fn shell_output_and_mentioned_files_reach_the_model() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (approver, inbox) = approvals();
    let provider = Arc::new(ScriptedProvider::new([Step::text("seen")]));
    let session = session(tmp.path(), provider.clone(), approver);
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).expect("terminal");
    let mut input = keys("!echo hi");
    input.extend(keys("what does @README.md say?"));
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
    assert!(
        app.entries.iter().any(
            |e| matches!(e, Entry::Tool { title, state: ToolState::Done, preview, .. }
            if title == "! echo hi" && preview.contains("hi"))
        ),
        "{:#?}",
        app.entries
    );
    assert!(
        app.entries
            .contains(&Entry::User("what does @README.md say?".into()))
    );
    assert!(
        app.entries
            .contains(&Entry::Notice("attached README.md (1 lines)".into()))
    );
    let requests = provider.requests();
    let sent = requests[0].messages.last().expect("message").text();
    assert!(
        sent.contains("I ran this command in the workspace myself (exit code 0):\n$ echo hi"),
        "{sent}"
    );
    assert!(
        sent.contains("<file path=\"README.md\">\nThe answer is 42.\n</file>"),
        "{sent}"
    );
}

/// Secrets in `!command` output are redacted before the model and the screen see them, as tool output is.
#[tokio::test(flavor = "multi_thread")]
async fn shell_output_is_redacted_before_the_model_sees_it() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (approver, inbox) = approvals();
    let provider = Arc::new(ScriptedProvider::new([Step::text("seen")]));
    let session = session(tmp.path(), provider.clone(), approver);
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).expect("terminal");
    let token = format!("ghp_{}", "a".repeat(36));
    let mut input = keys(&format!("!echo {token}"));
    input.extend(keys("what now?"));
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
    let requests = provider.requests();
    let sent = requests[0].messages.last().expect("message").text();
    assert!(sent.contains("[redacted: GitHub token]"), "{sent}");
    assert!(!sent.contains(&token), "{sent}");
    // The command line itself is what the user typed, so only the output is checked on screen.
    let shown_output: Vec<String> = app
        .entries
        .iter()
        .filter_map(|e| match e {
            Entry::Tool {
                preview, output, ..
            } => Some(format!("{preview}{output}")),
            _ => None,
        })
        .collect();
    assert!(!shown_output.is_empty(), "{:#?}", app.entries);
    assert!(
        shown_output.iter().all(|o| !o.contains(&token)),
        "{shown_output:?}"
    );
}

/// `@src/` lists the files in the folder by name, not their contents, and reaches the model.
#[tokio::test(flavor = "multi_thread")]
async fn mentioned_folders_list_their_files() {
    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(tmp.path().join("src/deep")).expect("dirs");
    std::fs::write(tmp.path().join("src/a.rs"), "pub fn marker_a() {}\n").expect("write");
    std::fs::write(tmp.path().join("src/deep/b.rs"), "pub fn marker_b() {}\n").expect("write");
    let (approver, inbox) = approvals();
    let provider = Arc::new(ScriptedProvider::new([Step::text("seen")]));
    let session = session(tmp.path(), provider.clone(), approver);
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).expect("terminal");
    let app = run_app(
        &mut terminal,
        stream::iter(keys("what is in @src/ ?")),
        session,
        inbox,
        None,
        App::new(Status::default()),
    )
    .await
    .expect("run");
    assert!(
        app.entries
            .contains(&Entry::Notice("attached src/ (2 files, names only)".into())),
        "{:#?}",
        app.entries
    );
    let requests = provider.requests();
    let sent = requests[0].messages.last().expect("message").text();
    assert!(sent.contains("<folder path=\"src/\">"), "{sent}");
    assert!(sent.contains("\nsrc/a.rs\n"), "{sent}");
    assert!(sent.contains("\nsrc/deep/b.rs\n"), "{sent}");
    assert!(
        !sent.contains("marker_a"),
        "contents are not attached: {sent}"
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

/// `@shot.png` attaches the image: it goes to the model before the prompt's text.
#[tokio::test(flavor = "multi_thread")]
async fn mentioned_images_are_attached() {
    let tmp = tempfile::tempdir().expect("tempdir");
    fs::write(tmp.path().join("shot.png"), b"\x89PNG\r\n\x1a\npixels").expect("write");
    let (approver, inbox) = approvals();
    let provider = Arc::new(ScriptedProvider::new([Step::text("a tiny image")]));
    let session = session(tmp.path(), provider.clone(), approver);
    let mut terminal = Terminal::new(TestBackend::new(100, 20)).expect("terminal");
    let app = run_app(
        &mut terminal,
        stream::iter(keys("what is in @shot.png?")),
        session,
        inbox,
        None,
        App::new(Status::default()),
    )
    .await
    .expect("run");
    let sent = &provider.requests()[0].messages[0].content;
    assert!(
        matches!(&sent[0], ContentBlock::Image { media_type, .. } if media_type == "image/png"),
        "{sent:?}"
    );
    assert!(matches!(&sent[1], ContentBlock::Text { text } if text == "what is in @shot.png?"));
    assert!(
        app.entries
            .iter()
            .any(|e| matches!(e, Entry::Notice(n) if n == "attached shot.png (image, 1 KB)")),
        "{:#?}",
        app.entries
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
