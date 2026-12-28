use std::fs;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use smith_config::{ApprovalMode, Limits};
use smith_core::{AgentEvent, ApprovalRequest, Approver, DenyApprovals, StopReason};
use smith_policy::{Action, ToolKind};
use smith_providers::ContentBlock;
use smith_providers::mock::{ScriptedProvider, Step};
use smith_tools::{Tool, ToolError, ToolResult, Workspace};

use crate::common::{ApproveAll, Fx, fixture, result_text, run, session, session_with};

#[tokio::test]
async fn oversized_output_is_truncated() {
    let fx = fixture(ApprovalMode::Ask);
    let p = Arc::new(ScriptedProvider::new([
        Step::tool("c", "read_file", json!({"path": "big.txt"})),
        Step::text("ok"),
    ]));
    let mut s = session(
        &fx,
        p,
        Limits {
            max_tool_output_bytes: 500,
            ..Limits::default()
        },
    );
    run(&mut s, "go").await;
    let (content, is_error) = &s.messages()[2]
        .content
        .iter()
        .find_map(|b| match b {
            ContentBlock::ToolResult {
                content, is_error, ..
            } => Some((content.clone(), *is_error)),
            _ => None,
        })
        .expect("result");
    assert!(!is_error);
    assert!(
        content.len() < 700 && content.contains("bytes omitted"),
        "{}",
        content.len()
    );
}

/// A stand-in for Phase 3's shell tool, to exercise the approval path.
#[derive(Debug)]
struct FakeExec;

impl Tool for FakeExec {
    fn name(&self) -> &'static str {
        "exec"
    }
    fn description(&self) -> &'static str {
        "runs things"
    }
    fn input_schema(&self) -> Value {
        json!({"type": "object"})
    }
    fn kind(&self) -> ToolKind {
        ToolKind::Execute
    }
    fn action(&self, _: &Workspace, _: &Value) -> Result<Action, ToolError> {
        Ok(Action::new(ToolKind::Execute).running(vec!["make".to_owned()]))
    }
    fn call(&self, _: Arc<Workspace>, _: Value) -> BoxFuture<'static, ToolResult> {
        Box::pin(async { Ok("ran".to_owned()) })
    }
}

#[tokio::test]
async fn execute_tools_go_through_policy_and_approval() {
    let cases: [(ApprovalMode, Arc<dyn Approver>, &str); 5] = [
        (
            ApprovalMode::ReadOnly,
            Arc::new(ApproveAll),
            "denied by policy: approval mode is read-only",
        ),
        (
            ApprovalMode::Ask,
            Arc::new(DenyApprovals),
            "not approved (commands need approval in ask mode)",
        ),
        (ApprovalMode::Ask, Arc::new(ApproveAll), "ran"),
        (ApprovalMode::Auto, Arc::new(DenyApprovals), "ran"),
        (
            ApprovalMode::Auto,
            Arc::new(DenyApprovals),
            "not approved (no sandbox is active, so this would run with your full permissions)",
        ),
    ];
    for (i, (mode, approver, expected)) in cases.into_iter().enumerate() {
        let mut fx = fixture(mode);
        if i == 4 {
            fx.policy = Arc::new((*fx.policy).clone().with_sandbox(false));
        }
        let p = Arc::new(ScriptedProvider::new([
            Step::tool("c", "exec", json!({})),
            Step::text("ok"),
        ]));
        let mut s = session_with(
            &fx,
            p,
            Limits::default(),
            vec![Arc::new(FakeExec)],
            approver,
            None,
        );
        run(&mut s, "go").await;
        let content = s.messages()[2].content.iter().find_map(|b| match b {
            ContentBlock::ToolResult { content, .. } => Some(content.clone()),
            _ => None,
        });
        assert_eq!(content.as_deref(), Some(expected), "{mode}");
    }
}

#[tokio::test]
async fn tool_call_events_carry_a_summary_and_locations() {
    let fx = fixture(ApprovalMode::Ask);
    let p = Arc::new(ScriptedProvider::new([
        Step::tools(&[
            (
                "c1",
                "read_file",
                json!({"path": "README.md", "offset": 2, "limit": 5}),
            ),
            ("c2", "grep", json!({"pattern": "answer", "glob": "*.md"})),
            ("c3", "read_file", json!({"path": "../outside.txt"})),
        ]),
        Step::text("done"),
    ]));
    let mut s = session(&fx, p, Limits::default());
    let (_, events) = run(&mut s, "go").await;
    let calls: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::ToolCall {
                title,
                activity,
                locations,
                ..
            } => Some((title.clone(), *activity, locations.clone())),
            _ => None,
        })
        .collect();
    let root = fx.ws.root().to_path_buf();
    assert_eq!(
        calls,
        vec![
            (
                "Read README.md (lines 2-6)".to_owned(),
                smith_core::Activity::Read,
                vec![root.join("README.md")]
            ),
            (
                "Search `answer` (*.md)".to_owned(),
                smith_core::Activity::Search,
                vec![]
            ),
            (
                "Read ../outside.txt".to_owned(),
                smith_core::Activity::Read,
                vec![]
            ),
        ]
    );
}

/// A read-only stand-in for an MCP tool.
#[derive(Debug)]
struct Remote(&'static str, &'static str);

impl Tool for Remote {
    fn name(&self) -> &str {
        self.0
    }
    fn description(&self) -> &str {
        self.1
    }
    fn input_schema(&self) -> Value {
        json!({"type": "object"})
    }
    fn kind(&self) -> ToolKind {
        ToolKind::Read
    }
    fn call(&self, _: Arc<Workspace>, _: Value) -> BoxFuture<'static, ToolResult> {
        let name = self.0;
        Box::pin(async move { Ok(format!("{name} ran")) })
    }
}

#[tokio::test]
async fn deferred_tools_are_offered_once_tool_search_loads_them() {
    let fx = fixture(ApprovalMode::Ask);
    let provider = Arc::new(ScriptedProvider::new([
        Step::tool("s1", "tool_search", json!({"query": "issue"})),
        Step::tool("c1", "tracker__create_issue", json!({})),
        Step::text("done"),
    ]));
    let mut s = session(&fx, provider.clone(), Limits::default()).with_deferred_tools(vec![
        Arc::new(Remote("tracker__create_issue", "Opens an issue")),
        Arc::new(Remote("docs__read", "Reads a page")),
    ]);
    let (report, _) = run(&mut s, "file it").await;
    assert_eq!(report.stop, StopReason::EndTurn);

    let offered = |i: usize| -> Vec<String> {
        provider.requests()[i]
            .tools
            .iter()
            .map(|t| t.name.clone())
            .collect()
    };
    let first = offered(0);
    assert!(first.contains(&"tool_search".to_owned()), "{first:?}");
    assert!(
        !first.iter().any(|n| n.contains("__")),
        "deferred: {first:?}"
    );
    let search = provider.requests()[0]
        .tools
        .iter()
        .find(|t| t.name == "tool_search")
        .map(|t| t.description.clone())
        .unwrap_or_default();
    assert!(
        search.contains("2 tools") && search.contains("tracker (1)"),
        "{search}"
    );
    let second = offered(1);
    assert!(
        second.contains(&"tracker__create_issue".to_owned()),
        "{second:?}"
    );
    assert!(!second.contains(&"docs__read".to_owned()), "{second:?}");
    let ran = s.messages().iter().flat_map(|m| &m.content).any(|b| {
        matches!(b, ContentBlock::ToolResult { content, is_error: false, .. }
            if content == "tracker__create_issue ran")
    });
    assert!(ran, "{:?}", s.messages());
}

/// Holds its approval until the test opens it, then denies; says when it was asked.
#[derive(Debug)]
struct Gate {
    open: std::sync::Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    asked: tokio::sync::mpsc::UnboundedSender<()>,
}

impl Approver for Gate {
    fn approve(&self, _: ApprovalRequest) -> BoxFuture<'static, bool> {
        let open = self.open.lock().expect("lock").take();
        let _ = self.asked.send(());
        Box::pin(async move {
            if let Some(open) = open {
                let _ = open.await;
            }
            false
        })
    }
}

/// Two chats on one workspace: while one prompt holds the edit lock, the other's edit waits (and says so),
/// then runs once that prompt ends.
#[tokio::test]
async fn sibling_sessions_take_turns_changing_the_workspace() {
    let fx = fixture(ApprovalMode::Ask);
    let (open, gate) = tokio::sync::oneshot::channel();
    let (asked_tx, mut asked) = tokio::sync::mpsc::unbounded_channel();
    let a_provider = Arc::new(ScriptedProvider::new([
        Step::tool(
            "w",
            "write_file",
            json!({"path": "a.txt", "content": "a\n"}),
        ),
        Step::text("a done"),
    ]));
    let mut a = session_with(
        &fx,
        a_provider,
        Limits::default(),
        vec![Arc::new(smith_tools::WriteFile)],
        Arc::new(Gate {
            open: std::sync::Mutex::new(Some(gate)),
            asked: asked_tx,
        }),
        None,
    );
    let mut b = a.sibling(Arc::new(ApproveAll)).expect("sibling");
    let b_provider = Arc::new(ScriptedProvider::new([
        Step::tool(
            "w",
            "write_file",
            json!({"path": "b.txt", "content": "b\n"}),
        ),
        Step::text("b done"),
    ]));
    let config = b.config().clone();
    b.switch_model(b_provider, config);

    let a_run = tokio::spawn(async move { run(&mut a, "go").await });
    asked.recv().await.expect("a asks, holding the lock");
    let mut b_run = tokio::spawn(async move { run(&mut b, "go").await });
    let early = tokio::time::timeout(std::time::Duration::from_millis(200), &mut b_run).await;
    assert!(early.is_err(), "b must wait for a's prompt to end");
    assert!(!fx.ws.root().join("b.txt").exists());

    open.send(()).expect("open the gate");
    let (a_report, _) = a_run.await.expect("a");
    let (b_report, b_events) = b_run.await.expect("b");
    assert_eq!(a_report.text, "a done");
    assert_eq!(b_report.text, "b done");
    assert!(!fx.ws.root().join("a.txt").exists(), "a's write was denied");
    assert_eq!(
        fs::read_to_string(fx.ws.root().join("b.txt")).expect("b.txt"),
        "b\n"
    );
    assert!(b_events.iter().any(|e| matches!(e,
        AgentEvent::Notice { message } if message.contains("another chat"))));
}

/// A `subagent` call runs a fresh session on the task: it sees only the prompt, can't start subagents itself,
/// its calls are shown under the parent's call, and only its report comes back.
#[tokio::test]
async fn a_subagent_does_a_task_in_a_fresh_context() {
    let fx = fixture(ApprovalMode::Ask);
    fs::write(fx.ws.root().join("notes.md"), "the answer is 42\n").expect("write");
    let provider = Arc::new(ScriptedProvider::new([
        Step::tool(
            "s1",
            "subagent",
            json!({"description": "find the answer", "prompt": "Find the answer in notes.md."}),
        ),
        Step::tool("r1", "read_file", json!({"path": "notes.md"})),
        Step::text("notes.md says the answer is 42."),
        Step::text("It's 42."),
    ]));
    let mut s = session(&fx, provider.clone(), Limits::default()).with_subagents(true);
    let (report, events) = run(&mut s, "what's the answer?").await;
    assert_eq!(report.text, "It's 42.");

    let requests = provider.requests();
    assert!(requests[0].tools.iter().any(|t| t.name == "subagent"));
    let sub = &requests[1];
    assert!(
        sub.tools.iter().all(|t| t.name != "subagent"),
        "no subagents of its own"
    );
    assert!(sub.system.contains("You are a subagent"));
    assert_eq!(sub.messages.len(), 1, "only the task: {:?}", sub.messages);
    let result = requests[3]
        .messages
        .last()
        .and_then(|m| m.content.iter().find_map(result_text))
        .expect("result");
    assert_eq!(result, "notes.md says the answer is 42.");
    assert!(events.iter().any(|e| matches!(e,
        AgentEvent::ToolCall { id, title, .. } if id == "s1/r1" && title == "find the answer › Read notes.md")));
    assert!(events.iter().any(|e| matches!(e,
        AgentEvent::ToolCall { id, title, .. } if id == "s1" && title == "Subagent: find the answer")));
    assert_eq!(
        s.messages().len(),
        4,
        "the parent's history has only the call and its report"
    );
}

/// The project's skills are listed in the `skill` tool, and loading one gives the model its instructions. The
/// call goes through the policy and is in the audit log like any other.
#[tokio::test]
async fn the_model_loads_a_skill_when_a_task_matches() {
    let fx: Fx = fixture(ApprovalMode::Ask);
    let dir = fx
        .ws
        .root()
        .join(smith_core::PROJECT_SKILLS_DIR)
        .join("release");
    fs::create_dir_all(&dir).expect("mkdir");
    fs::write(
        dir.join("SKILL.md"),
        "---\nname: release\ndescription: How to cut a release\n---\nBump the version, then tag it.\n",
    )
    .expect("write");
    let provider = Arc::new(ScriptedProvider::new([
        Step::tool("k1", "skill", json!({"name": "release"})),
        Step::text("Bumped and tagged."),
    ]));
    let state = tempfile::tempdir().expect("state dir");
    let audit = Arc::new(smith_tools::AuditLog::new(state.path(), fx.ws.root()));
    let mut s = session(&fx, provider.clone(), Limits::default()).with_audit(audit.clone());
    let (report, events) = run(&mut s, "cut a release").await;
    assert_eq!(report.text, "Bumped and tagged.");
    let log = fs::read_to_string(audit.path()).expect("audit log");
    let skill_lines: Vec<Value> = log
        .lines()
        .map(|l| serde_json::from_str(l).expect("json line"))
        .filter(|l: &Value| l["tool"] == "skill")
        .collect();
    assert_eq!(skill_lines.len(), 2, "a decision and a result: {log}");
    assert_eq!(skill_lines[0]["decision"], "allow", "{log}");
    let requests = provider.requests();
    let tool = requests[0]
        .tools
        .iter()
        .find(|t| t.name == "skill")
        .expect("skill tool");
    assert!(tool.description.contains("- release: How to cut a release"));
    let result = requests[1]
        .messages
        .last()
        .and_then(|m| m.content.iter().find_map(result_text))
        .expect("result");
    assert_eq!(
        result,
        "<skill name=\"release\">\nBump the version, then tag it.\n</skill>"
    );
    assert!(events.iter().any(|e| matches!(e,
        AgentEvent::ToolCall { title, .. } if title == "Skill release")));
}

#[tokio::test]
async fn secrets_in_tool_output_are_redacted_everywhere() {
    let fx = fixture(ApprovalMode::Ask);
    let token = "ghp_0123456789abcdefghijABCDEFGHIJ012345";
    fs::write(
        fx.ws.root().join("notes.txt"),
        format!("token: {token}\nlocal: correct-horse-battery-staple\n"),
    )
    .expect("write");
    let p = Arc::new(ScriptedProvider::new([
        Step::tool("c", "read_file", json!({"path": "notes.txt"})),
        Step::text("ok"),
    ]));
    let mut s = session(&fx, p.clone(), Limits::default()).with_redactor(
        smith_tools::Redactor::new().with_values(["correct-horse-battery-staple".to_owned()]),
    );
    let (_, events) = run(&mut s, "go").await;
    let sent = format!("{:?}", p.requests()[1].messages);
    let shown = format!("{events:?}");
    for text in [&sent, &shown] {
        assert!(!text.contains(token), "{text}");
        assert!(!text.contains("correct-horse"), "{text}");
        assert!(text.contains("[redacted: GitHub token]"), "{text}");
        assert!(text.contains("[redacted: secret value]"), "{text}");
    }
}

/// Remembers what it was asked to start, and says it did.
#[derive(Debug, Default)]
struct Recorder {
    seen: std::sync::Mutex<Vec<smith_core::SpawnRequest>>,
}

impl smith_core::SessionSpawner for Recorder {
    fn spawn(
        &self,
        request: smith_core::SpawnRequest,
    ) -> futures_util::future::BoxFuture<'static, Result<String, String>> {
        self.seen.lock().expect("lock").push(request);
        Box::pin(async { Ok("started session \"w\"".to_owned()) })
    }
}

/// Every tool result in the conversation, as (content, is_error).
fn tool_results(s: &smith_core::Session) -> Vec<(String, bool)> {
    s.messages()
        .iter()
        .flat_map(|m| &m.content)
        .filter_map(|b| match b {
            ContentBlock::ToolResult {
                content, is_error, ..
            } => Some((content.clone(), *is_error)),
            _ => None,
        })
        .collect()
}

fn spawn_call() -> Step {
    Step::tool(
        "p1",
        "spawn_session",
        json!({"prompt": "update the docs", "path": ".", "name": "w", "worktree": true}),
    )
}

/// Starting a session asks in every mode but read-only (where it is refused), so a denied call starts nothing
/// and an approved one hands the spawner the folder as it will open.
#[tokio::test]
async fn a_session_the_agent_starts_always_needs_the_users_approval() {
    for (mode, approve) in [
        (ApprovalMode::Ask, false),
        (ApprovalMode::Auto, false),
        (ApprovalMode::ReadOnly, true),
    ] {
        let fx = fixture(mode);
        let recorder = Arc::new(Recorder::default());
        let provider = Arc::new(ScriptedProvider::new([spawn_call(), Step::text("done")]));
        let approver: Arc<dyn smith_core::Approver> = if approve {
            Arc::new(ApproveAll)
        } else {
            Arc::new(smith_core::DenyApprovals)
        };
        let mut s = session_with(&fx, provider, Limits::default(), vec![], approver, None)
            .with_spawner(recorder.clone());
        run(&mut s, "start one").await;
        let results = tool_results(&s);
        assert_eq!(results.len(), 1, "{mode}");
        assert!(results[0].1, "{mode}: {results:?}");
        assert!(
            recorder.seen.lock().expect("lock").is_empty(),
            "{mode}: nothing started without a yes (read-only refuses even with one)"
        );
    }

    let fx = fixture(ApprovalMode::Auto);
    let recorder = Arc::new(Recorder::default());
    let provider = Arc::new(ScriptedProvider::new([spawn_call(), Step::text("done")]));
    let mut s = session_with(
        &fx,
        provider,
        Limits::default(),
        vec![],
        Arc::new(ApproveAll),
        None,
    )
    .with_spawner(recorder.clone());
    run(&mut s, "start one").await;
    assert_eq!(
        tool_results(&s),
        [("started session \"w\"".to_owned(), false)]
    );
    let seen = recorder.seen.lock().expect("lock");
    assert_eq!(seen.len(), 1);
    assert_eq!(
        seen[0].folder,
        dunce::canonicalize(fx.ws.root()).expect("canonical")
    );
    assert!(seen[0].worktree);
    assert_eq!(seen[0].name.as_deref(), Some("w"));
    assert_eq!(seen[0].prompt, "update the docs");
}

/// Only a session a frontend gave a spawner offers the tool; its siblings and subagents don't inherit it, so
/// sessions the agent starts can't start more.
#[tokio::test]
async fn only_a_session_with_a_spawner_offers_the_tool() {
    let fx = fixture(ApprovalMode::Ask);
    let provider = Arc::new(ScriptedProvider::new([Step::text("a")]));
    let mut plain = session(&fx, provider.clone(), Limits::default());
    run(&mut plain, "hi").await;
    assert!(
        provider.requests()[0]
            .tools
            .iter()
            .all(|t| t.name != "spawn_session")
    );

    let provider = Arc::new(ScriptedProvider::new([Step::text("a"), Step::text("b")]));
    let s = session(&fx, provider.clone(), Limits::default())
        .with_spawner(Arc::new(Recorder::default()));
    let mut sibling = s.sibling(Arc::new(ApproveAll)).expect("sibling");
    let mut from_template = s
        .template()
        .session(Arc::new(ApproveAll))
        .expect("template session");
    for child in [&mut sibling, &mut from_template] {
        let (_, _) = run(child, "hi").await;
    }
    assert!(
        provider
            .requests()
            .iter()
            .all(|r| r.tools.iter().all(|t| t.name != "spawn_session")),
        "no sibling or template session has it"
    );

    // And a model that calls it anyway gets an error, not a session.
    let provider = Arc::new(ScriptedProvider::new([spawn_call(), Step::text("done")]));
    let mut s = session_with(
        &fx,
        provider,
        Limits::default(),
        vec![],
        Arc::new(ApproveAll),
        None,
    );
    run(&mut s, "start one").await;
    let results = tool_results(&s);
    assert!(
        results[0].1 && results[0].0.contains("unknown tool"),
        "{results:?}"
    );
}

#[tokio::test]
async fn a_call_with_missing_arguments_gets_an_example_back() {
    let fx = fixture(ApprovalMode::Ask);
    let p = Arc::new(ScriptedProvider::new([
        Step::tool("a", "glob", json!({"path": "src"})),
        Step::tool("b", "read_file", json!({"offset": "ten"})),
        Step::text("done"),
    ]));
    let mut s = session(&fx, p, Limits::default());
    run(&mut s, "go").await;
    let results = tool_results(&s);
    assert!(results[0].1, "{results:?}");
    assert!(
        results[0]
            .0
            .ends_with(r#"Send the arguments like {"pattern": "..."}"#),
        "{results:?}"
    );
    assert!(
        results[1].1
            && results[1]
                .0
                .contains(r#"Send the arguments like {"path": "..."}"#),
        "{results:?}"
    );
}

/// A subagent's answer is cut like any tool's output, its call is in the audit log, and the workspace stays
/// locked for this prompt while it works.
#[tokio::test]
async fn a_subagent_call_is_bounded_audited_and_keeps_the_workspace_lock() {
    let fx = fixture(ApprovalMode::AutoEdit);
    let provider = Arc::new(ScriptedProvider::new([
        Step::tool("w", "write_file", json!({"path": "a.txt", "content": "a"})),
        Step::tool(
            "s",
            "subagent",
            json!({"description": "look", "prompt": "look around"}),
        ),
        // The subagent's.
        Step::tool("r", "read_file", json!({"path": "README.md"})),
        Step::text(&"long answer ".repeat(5000)),
        Step::text("done"),
    ]));
    let state = tempfile::tempdir().expect("state");
    let audit = Arc::new(smith_tools::AuditLog::new(state.path(), fx.ws.root()));
    let lock = Arc::new(tokio::sync::Mutex::new(()));
    let limits = Limits {
        max_tool_output_bytes: 2000,
        ..Limits::default()
    };
    let mut s = session_with(
        &fx,
        provider.clone(),
        limits,
        vec![Arc::new(smith_tools::WriteFile)],
        Arc::new(DenyApprovals),
        None,
    )
    .with_subagents(true)
    .with_audit(audit.clone())
    .with_edit_lock(lock.clone());
    let mut free_during_subagent = None;
    s.run(
        "go",
        &mut |e| {
            if matches!(&e, AgentEvent::ToolCall { title, .. } if title.starts_with("look › ")) {
                free_during_subagent = Some(lock.try_lock().is_ok());
            }
        },
        &smith_core::CancellationToken::new(),
    )
    .await
    .expect("run");
    assert_eq!(free_during_subagent, Some(false));
    assert!(lock.try_lock().is_ok(), "free after the prompt");
    let answer = crate::common::sent(&provider, 4);
    assert!(answer.len() < 2500, "{} bytes", answer.len());
    let logged = smith_tools::AuditLog::tail(audit.path(), 50).expect("audit");
    assert_eq!(logged.iter().filter(|e| e.tool == "subagent").count(), 2);
}
