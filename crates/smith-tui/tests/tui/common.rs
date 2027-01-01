use std::fs;
use std::io;
use std::sync::Arc;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::json;
use smith_config::{ApprovalMode, Config, Limits};
use smith_core::{Approver, Session, SessionConfig};
use smith_policy::Policy;
use smith_providers::mock::{ScriptedProvider, Step};
use smith_providers::{ContentBlock, Message, Role};
use smith_tools::Workspace;
use smith_tui::Status;

pub(crate) fn session(
    dir: &std::path::Path,
    provider: Arc<ScriptedProvider>,
    approver: Arc<dyn Approver>,
) -> Session {
    session_with(dir, provider, approver, smith_tools::read_only_tools())
}

pub(crate) fn session_with(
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
            compact_when_full: false,
            pack: false,
            fresh_steps: false,
            images: false,
        },
    )
}

pub(crate) fn keys(text: &str) -> Vec<io::Result<Event>> {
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

pub(crate) fn screen(terminal: &Terminal<TestBackend>) -> String {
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

/// Stands in for the CLI's model list: two models; remembers what it switched to and saved.
#[derive(Default)]
pub(crate) struct FakeModels {
    pub(crate) switched: std::sync::Mutex<Vec<(String, bool)>>,
    pub(crate) modes: std::sync::Mutex<Vec<smith_tui::Mode>>,
    /// The message counts saved, one per save.
    pub(crate) saves: std::sync::Mutex<Vec<usize>>,
    /// The saved conversation resumed here.
    pub(crate) conversation: std::sync::Mutex<Option<String>>,
    /// The local server doesn't answer.
    pub(crate) down: bool,
    /// How many sessions the agent of a chat may start.
    pub(crate) children: usize,
    /// Plan mode has a model of its own.
    pub(crate) planner: bool,
}

impl smith_core::SessionHost for FakeModels {
    fn server(
        &self,
    ) -> futures_util::future::BoxFuture<'static, Option<Result<smith_tui::Server, String>>> {
        let down = self.down;
        Box::pin(async move { down.then(|| Err("Connection refused".to_owned())) })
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

    fn model(&self) -> Option<String> {
        let modes = self.modes.lock().expect("lock");
        let plan = modes.last() == Some(&smith_tui::Mode::Plan);
        self.planner
            .then(|| if plan { "fake/planner" } else { "fake/chat" }.to_owned())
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

    fn diff(&self, _: &Session) -> Result<String, String> {
        Ok("--- a/x\n+++ b/x\n@@ -1 +1 @@\n-old\n+new\n".into())
    }

    fn set_mode(&self, mode: smith_tui::Mode, _: &mut Session) -> Result<(), String> {
        self.modes.lock().expect("lock").push(mode);
        Ok(())
    }
}

impl smith_tui::Host for FakeModels {
    /// Asks for a name and a yes, and then wants `fake/<name>` used.
    fn add_provider<'a>(
        &'a self,
        ui: &'a mut dyn smith_tui::Dialogs,
    ) -> futures_util::future::LocalBoxFuture<'a, Result<Option<String>, String>> {
        Box::pin(async move {
            let question = smith_tui::SecretInput::new("Name", "").shown("my ");
            let name = ui.ask(question).await.map_err(|e| e.to_string())?;
            let choices = vec![smith_tui::Choice::new("Save", "")];
            let picker = smith_tui::Picker::new("Save?", "", choices);
            let saved = ui.pick(picker).await.map_err(|e| e.to_string())?;
            Ok(saved.and(name).map(|name| format!("fake/{name}")))
        })
    }

    fn server_check_every(&self) -> Option<std::time::Duration> {
        self.down.then(|| std::time::Duration::from_millis(20))
    }

    fn fork(&self) -> Option<Arc<dyn smith_tui::Host>> {
        Some(Arc::new(FakeModels::default()))
    }

    fn worktree_chat(
        &self,
        name: Option<String>,
        _repo: Option<String>,
        approver: Arc<dyn smith_core::Approver>,
    ) -> futures_util::future::BoxFuture<'static, Result<Box<smith_tui::NewChat>, String>> {
        let dir = tempfile::tempdir().expect("tempdir").keep();
        Box::pin(async move {
            Ok(Box::new(smith_tui::NewChat {
                session: session(&dir, Arc::new(ScriptedProvider::new([])), approver),
                host: Some(Arc::new(FakeModels::default())),
                name,
                notices: vec!["a new chat in its own git worktree".into()],
                status: None,
            }))
        })
    }

    fn max_child_sessions(&self) -> usize {
        self.children
    }

    fn open_workspace(
        &self,
        path: String,
        approver: Arc<dyn smith_core::Approver>,
    ) -> futures_util::future::BoxFuture<'static, Result<Box<smith_tui::NewChat>, String>> {
        let dir = tempfile::tempdir().expect("tempdir").keep();
        Box::pin(async move {
            if path == "missing" {
                return Err("can't open missing: no such folder".into());
            }
            Ok(Box::new(smith_tui::NewChat {
                session: session(
                    &dir,
                    Arc::new(ScriptedProvider::new([Step::text("child says hi")])),
                    approver,
                ),
                host: Some(Arc::new(FakeModels::default())),
                name: Some(path.clone()),
                notices: vec![format!("a new chat in {path}")],
                status: Some(Status {
                    root: format!("~/{path}"),
                    model: "other/model".into(),
                    ..Status::default()
                }),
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
}
