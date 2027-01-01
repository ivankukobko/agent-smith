use std::fs;
use std::sync::Arc;

use futures_util::stream;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::style::Color;
use serde_json::json;
use smith_providers::ContentBlock;
use smith_providers::mock::{ScriptedProvider, Step};
use smith_tui::{App, Entry, Status, ToolState, approvals, run_app};

use crate::common::{FakeModels, keys, screen, session, session_with};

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

/// A server with one resource and one prompt, which mentions a file.
#[derive(Debug)]
struct Notes(Vec<smith_tools::ServerPrompt>, Vec<String>);

impl smith_tools::Server for Notes {
    fn name(&self) -> &str {
        "notes"
    }
    fn prompts(&self) -> &[smith_tools::ServerPrompt] {
        &self.0
    }
    fn resources(&self) -> &[String] {
        &self.1
    }
    fn offers_resources(&self) -> bool {
        true
    }
    fn get_prompt(
        &self,
        _: &str,
        _: Vec<(String, String)>,
    ) -> futures_util::future::BoxFuture<'static, Result<smith_tools::ServerContent, String>> {
        self.read_resource("read @README.md and @notes:note://a")
    }
    fn read_resource(
        &self,
        uri: &str,
    ) -> futures_util::future::BoxFuture<'static, Result<smith_tools::ServerContent, String>> {
        let text = format!("text of {uri}");
        Box::pin(async move {
            Ok(smith_tools::ServerContent {
                text,
                images: Vec::new(),
            })
        })
    }
}

/// `@server:uri` attaches a resource when the user types it, never when a server's prompt has it.
#[tokio::test(flavor = "multi_thread")]
async fn resources_attach_from_what_is_typed_only() {
    for (typed, attached) in [("see @notes:note://a now", true), ("/notes:sum ", false)] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (approver, inbox) = approvals();
        let provider = Arc::new(ScriptedProvider::new([Step::text("seen")]));
        let prompt = smith_tools::ServerPrompt {
            command: "notes:sum".into(),
            name: "sum".into(),
            description: "Sums up".into(),
            arguments: Vec::new(),
        };
        let server = Notes(vec![prompt], vec!["note://a".into()]);
        let session =
            session(tmp.path(), provider.clone(), approver).with_servers(vec![Arc::new(server)]);
        assert_eq!(session.server_resources(), ["notes:note://a"]);
        // The list normally arrives just after the start, and these keys don't wait for it.
        let mut app = App::new(Status::default());
        app.set_commands(session.custom_commands());
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).expect("terminal");
        let app = run_app(
            &mut terminal,
            stream::iter(keys(typed)),
            session,
            inbox,
            None,
            app,
        )
        .await
        .expect("run");
        let requests = provider.requests();
        let sent = requests[0].messages.last().expect("message").text();
        let resource =
            "<resource server=\"notes\" uri=\"note://a\">\ntext of note://a\n</resource>";
        assert_eq!(sent.contains(resource), attached, "{sent}");
        assert!(!sent.contains("The answer is 42"), "{sent}");
        let note = |text: &str| {
            let has = |e: &Entry| matches!(e, Entry::Notice(n) if n.contains(text));
            app.entries.iter().any(has)
        };
        assert_eq!(note("attached notes:note://a (1 lines)"), attached);
        assert_eq!(note("its MCP server, which wrote it"), !attached);
    }
}
