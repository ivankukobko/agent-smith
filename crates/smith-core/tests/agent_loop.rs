//! The agent loop against a scripted model: no network, fully deterministic.

use std::fs;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use smith_config::{ApprovalMode, Config, Limits};
use smith_core::{
    AgentEvent, ApprovalRequest, Approver, CancellationToken, DenyApprovals, Price, Session,
    SessionConfig, StopReason,
};
use smith_policy::{Action, Policy, ToolKind};
use smith_providers::mock::{ScriptedProvider, Step};
use smith_providers::{ContentBlock, ProviderError, Role};
use smith_tools::{Tool, ToolError, ToolResult, Workspace};

struct Fx {
    _tmp: tempfile::TempDir,
    ws: Arc<Workspace>,
    policy: Arc<Policy>,
}

fn fixture(approval: ApprovalMode) -> Fx {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().join("repo");
    fs::create_dir_all(&root).expect("mkdir");
    fs::write(root.join("README.md"), "# Demo\nThe answer is 42.\n").expect("write");
    fs::write(root.join(".env"), "API_KEY=hunter2\n").expect("write");
    fs::write(root.join("big.txt"), "x".repeat(10_000)).expect("write");
    let cfg = Config {
        approval,
        ..Config::default()
    };
    // Tests stand in for a machine with a sandbox; `unsandboxed` below covers the other case.
    let policy = Policy::new(&cfg, None).expect("policy").with_sandbox(true);
    let ws = Workspace::open(&root, policy.paths().clone()).expect("workspace");
    Fx {
        _tmp: tmp,
        ws: Arc::new(ws),
        policy: Arc::new(policy),
    }
}

fn session_with(
    fx: &Fx,
    provider: Arc<ScriptedProvider>,
    limits: Limits,
    extra: Vec<Arc<dyn Tool>>,
    approver: Arc<dyn Approver>,
    price: Option<Price>,
) -> Session {
    let mut tools = smith_tools::read_only_tools();
    tools.extend(extra);
    let cfg = SessionConfig {
        model: "m".into(),
        system_prompt: "sys".into(),
        limits,
        max_output_tokens: 1000,
        context_window: None,
        price,
        effort: None,
        auto_compact_at: None,
    };
    Session::new(
        provider,
        tools,
        fx.ws.clone(),
        fx.policy.clone(),
        approver,
        cfg,
    )
}

fn session(fx: &Fx, provider: Arc<ScriptedProvider>, limits: Limits) -> Session {
    session_with(fx, provider, limits, vec![], Arc::new(DenyApprovals), None)
}

async fn run(s: &mut Session, prompt: &str) -> (smith_core::TurnReport, Vec<AgentEvent>) {
    let mut events = Vec::new();
    let report = s
        .run(prompt, &mut |e| events.push(e), &CancellationToken::new())
        .await
        .expect("run");
    (report, events)
}

fn last_results(s: &Session) -> Vec<(String, bool)> {
    let last = s.messages().last().expect("messages");
    assert_eq!(last.role, Role::User);
    last.content
        .iter()
        .filter_map(|b| match b {
            ContentBlock::ToolResult {
                content, is_error, ..
            } => Some((content.clone(), *is_error)),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn reads_a_file_then_answers() {
    let fx = fixture(ApprovalMode::Ask);
    let p = Arc::new(ScriptedProvider::new([
        Step::tool("c1", "read_file", json!({"path": "README.md"})),
        Step::text("It is 42."),
    ]));
    let mut s = session(&fx, p.clone(), Limits::default());
    let (report, events) = run(&mut s, "what is the answer?").await;
    assert_eq!(report.stop, StopReason::EndTurn);
    assert_eq!(report.text, "It is 42.");
    assert_eq!((report.turns, report.tool_calls), (2, 1));
    assert_eq!(report.usage.total(), 30);
    assert_eq!(report.cost_usd, None);

    let reqs = p.requests();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0].system, "sys");
    assert_eq!(
        reqs[0]
            .tools
            .iter()
            .map(|t| t.name.as_str())
            .collect::<Vec<_>>(),
        ["read_file", "glob", "grep"]
    );
    let second = &reqs[1].messages;
    assert_eq!(
        second.len(),
        3,
        "user, assistant tool_use, user tool_result"
    );
    match &second[2].content[0] {
        ContentBlock::ToolResult {
            tool_use_id,
            content,
            is_error,
        } => {
            assert_eq!(tool_use_id, "c1");
            assert!(content.contains("The answer is 42."));
            assert!(!is_error);
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(matches!(&events[0], AgentEvent::TurnStarted { turn: 1 }));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::ToolCall { name, .. } if name == "read_file"))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::TextDelta { text } if text == "It is 42."))
    );
}

#[tokio::test]
async fn unknown_tools_and_denied_paths_become_error_results() {
    let fx = fixture(ApprovalMode::Ask);
    let p = Arc::new(ScriptedProvider::new([
        Step::tools(&[
            ("c1", "rm_rf", json!({})),
            ("c2", "read_file", json!({"path": ".env"})),
        ]),
        Step::text("ok"),
    ]));
    let mut s = session(&fx, p.clone(), Limits::default());
    let (report, _) = run(&mut s, "go").await;
    assert_eq!(report.stop, StopReason::EndTurn);
    let results = match &p.requests()[1].messages[2].content[..] {
        [
            ContentBlock::ToolResult {
                content: a,
                is_error: true,
                ..
            },
            ContentBlock::ToolResult {
                content: b,
                is_error: true,
                ..
            },
        ] => (a.clone(), b.clone()),
        other => panic!("unexpected {other:?}"),
    };
    assert!(
        results.0.contains("unknown tool \"rm_rf\""),
        "{}",
        results.0
    );
    assert!(
        results.1.contains("read_deny") && !results.1.contains("hunter2"),
        "{}",
        results.1
    );
}

#[tokio::test]
async fn max_turns_stops_with_valid_history() {
    let fx = fixture(ApprovalMode::Ask);
    let call = || Step::tool("c", "glob", json!({"pattern": "*.md"}));
    let p = Arc::new(ScriptedProvider::new([call(), call(), call()]));
    let mut s = session(
        &fx,
        p,
        Limits {
            max_turns: 2,
            ..Limits::default()
        },
    );
    let (report, _) = run(&mut s, "go").await;
    assert_eq!(
        report.stop,
        StopReason::LimitReached {
            limit: "max_turns".into()
        }
    );
    assert_eq!(report.turns, 2);
    assert_eq!(last_results(&s).len(), 1);
}

#[tokio::test]
async fn max_tool_calls_answers_every_call() {
    let fx = fixture(ApprovalMode::Ask);
    let p = Arc::new(ScriptedProvider::new([Step::tools(&[
        ("c1", "glob", json!({"pattern": "*.md"})),
        ("c2", "glob", json!({"pattern": "*.txt"})),
    ])]));
    let mut s = session(
        &fx,
        p,
        Limits {
            max_tool_calls: 1,
            ..Limits::default()
        },
    );
    let (report, _) = run(&mut s, "go").await;
    assert_eq!(
        report.stop,
        StopReason::LimitReached {
            limit: "max_tool_calls".into()
        }
    );
    let results = last_results(&s);
    assert_eq!(results.len(), 2);
    assert_eq!(results[0], ("README.md".to_owned(), false));
    assert!(results[1].1 && results[1].0.contains("max_tool_calls"));
}

#[tokio::test]
async fn token_and_cost_limits() {
    let fx = fixture(ApprovalMode::Ask);
    let call = |i: &str| Step::tool(i, "glob", json!({"pattern": i}));
    let p = Arc::new(ScriptedProvider::new([call("a"), call("b"), call("c")]));
    let mut s = session(
        &fx,
        p,
        Limits {
            max_tokens: 20,
            ..Limits::default()
        },
    );
    let (report, _) = run(&mut s, "go").await;
    assert_eq!(
        report.stop,
        StopReason::LimitReached {
            limit: "max_tokens".into()
        }
    );
    assert_eq!(report.turns, 2, "15 tokens after one turn, 30 after two");

    let p = Arc::new(ScriptedProvider::new([call("a"), call("b")]));
    let price = Some(Price {
        input_usd_per_mtok: 10.0,
        output_usd_per_mtok: 10.0,
        ..Price::default()
    });
    let limits = Limits {
        max_cost_usd: 0.0001,
        ..Limits::default()
    };
    let mut s = session_with(&fx, p, limits, vec![], Arc::new(DenyApprovals), price);
    let (report, _) = run(&mut s, "go").await;
    assert_eq!(
        report.stop,
        StopReason::LimitReached {
            limit: "max_cost_usd".into()
        }
    );
    assert_eq!(report.turns, 1);
    assert!((report.cost_usd.expect("priced") - 0.00015).abs() < 1e-12);
}

#[tokio::test]
async fn stuck_detector_nudges_then_stops() {
    let fx = fixture(ApprovalMode::Ask);
    let same = || Step::tool("c", "read_file", json!({"path": "README.md"}));
    let p = Arc::new(ScriptedProvider::new([
        same(),
        same(),
        same(),
        same(),
        Step::text("never"),
    ]));
    let mut s = session(
        &fx,
        p.clone(),
        Limits {
            stuck_repeat_threshold: 2,
            ..Limits::default()
        },
    );
    let (report, events) = run(&mut s, "go").await;
    assert_eq!(report.turns, 4);
    match &report.stop {
        StopReason::Stuck { detail } => {
            assert!(detail.contains("read_file was called 4 times"), "{detail}")
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::Notice { message } if message.contains("2 times")))
    );
    let nudged = match &p.requests()[2].messages[4].content[0] {
        ContentBlock::ToolResult { content, .. } => content.clone(),
        other => panic!("unexpected {other:?}"),
    };
    assert!(
        nudged.contains("[agent-smith:") && nudged.contains("Try a different approach"),
        "{nudged}"
    );
}

#[tokio::test(start_paused = true)]
async fn duration_limit_stops_a_hung_model() {
    let fx = fixture(ApprovalMode::Ask);
    let p = Arc::new(ScriptedProvider::new([Step::Hang]));
    let mut s = session(
        &fx,
        p,
        Limits {
            max_duration_secs: 5,
            ..Limits::default()
        },
    );
    let (report, _) = run(&mut s, "go").await;
    assert_eq!(
        report.stop,
        StopReason::LimitReached {
            limit: "max_duration_secs".into()
        }
    );
}

#[tokio::test]
async fn failed_first_request_rolls_back_history() {
    let fx = fixture(ApprovalMode::Ask);
    let p = Arc::new(ScriptedProvider::new([
        Step::Fail(ProviderError::Network("down".into())),
        Step::text("hi"),
    ]));
    let mut s = session(&fx, p, Limits::default());
    let err = s
        .run("go", &mut |_| {}, &CancellationToken::new())
        .await
        .expect_err("provider error");
    assert!(err.to_string().contains("down"));
    assert!(s.messages().is_empty());
    let (report, _) = run(&mut s, "go again").await;
    assert_eq!(report.text, "hi");
    assert_eq!(s.messages().len(), 2);
}

/// Tokens a provider reported before its stream broke were still billed, so they count towards the session's
/// usage, its cost and so its limits: for a prompt and for a compaction.
#[tokio::test]
async fn usage_reported_before_a_stream_fails_is_counted() {
    use smith_providers::{StreamEvent, Usage};
    let broken = || {
        Step::EventsThenFail(
            vec![StreamEvent::Usage(Usage {
                input_tokens: 1000,
                ..Usage::default()
            })],
            ProviderError::Network("down".into()),
        )
    };
    let fx = fixture(ApprovalMode::Ask);
    let p = Arc::new(ScriptedProvider::new([
        broken(),
        Step::text("hi"),
        broken(),
    ]));
    let price = Some(Price {
        input_usd_per_mtok: 10.0,
        ..Price::default()
    });
    let mut s = session_with(
        &fx,
        p,
        Limits::default(),
        vec![],
        Arc::new(DenyApprovals),
        price,
    );
    let cancel = CancellationToken::new();
    s.run("go", &mut |_| {}, &cancel)
        .await
        .expect_err("provider error");
    assert_eq!(s.usage().input_tokens, 1000);
    assert!(s.cost_usd().is_some_and(|c| c > 0.0), "{:?}", s.cost_usd());

    run(&mut s, "go again").await;
    assert_eq!(s.usage().input_tokens, 1010);
    s.compact("", &mut |_| {}, &cancel)
        .await
        .expect_err("provider error");
    assert_eq!(s.usage().input_tokens, 2010);
}

fn assert_roles_alternate(messages: &[smith_providers::Message]) {
    for pair in messages.windows(2) {
        assert_ne!(pair[0].role, pair[1].role, "{messages:?}");
    }
}

#[tokio::test]
async fn prompts_after_a_limit_stop_keep_roles_alternating_and_roll_back_exactly() {
    let fx = fixture(ApprovalMode::Ask);
    let p = Arc::new(ScriptedProvider::new([
        Step::tool("c1", "glob", json!({"pattern": "*.md"})),
        Step::Fail(ProviderError::Network("down".into())),
        Step::text("ok"),
    ]));
    let limits = Limits {
        max_turns: 1,
        ..Limits::default()
    };
    let mut s = session(&fx, p.clone(), limits);
    let (report, _) = run(&mut s, "list").await;
    assert_eq!(
        report.stop,
        StopReason::LimitReached {
            limit: "max_turns".into()
        }
    );
    // History ends with the tool results (a user message), so the next prompt joins it.
    let before = format!("{:?}", s.messages());
    s.run("next", &mut |_| {}, &CancellationToken::new())
        .await
        .expect_err("provider error");
    assert_eq!(format!("{:?}", s.messages()), before, "rolled back exactly");

    let (report, _) = run(&mut s, "again").await;
    assert_eq!(report.text, "ok");
    for request in p.requests() {
        assert_roles_alternate(&request.messages);
    }
}

#[tokio::test]
async fn blank_answer_text_is_not_kept() {
    let fx = fixture(ApprovalMode::Ask);
    let p = Arc::new(ScriptedProvider::new([
        Step::text(" \n"),
        Step::text("answer"),
    ]));
    let mut s = session(&fx, p.clone(), Limits::default());
    let (report, _) = run(&mut s, "hi").await;
    assert_eq!(report.text, "answer");
    for request in p.requests() {
        for m in &request.messages {
            for b in &m.content {
                if let ContentBlock::Text { text } = b {
                    assert!(!text.trim().is_empty(), "{:?}", request.messages);
                }
            }
        }
        assert_roles_alternate(&request.messages);
    }
}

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

#[derive(Debug)]
struct ApproveAll;

impl Approver for ApproveAll {
    fn approve(&self, _: ApprovalRequest) -> BoxFuture<'static, bool> {
        Box::pin(async { true })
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

#[test]
fn system_prompt_includes_agents_md() {
    let fx = fixture(ApprovalMode::Ask);
    fs::write(
        fx.ws.root().join("AGENTS.md"),
        "Run `make check` before finishing.",
    )
    .expect("write");
    let prompt = smith_core::system_prompt(
        &fx.ws,
        ApprovalMode::Ask,
        &["read_file", "grep"],
        "lmstudio/google/gemma-4-e4b",
    );
    assert!(prompt.contains("You run on the model lmstudio/google/gemma-4-e4b."));
    assert!(prompt.contains("Git repository: no\n"));
    assert!(prompt.contains("Today's date (UTC): 20"));
    assert!(prompt.contains("Available tools: read_file, grep"));
    assert!(prompt.contains("<agents_md>\nRun `make check` before finishing.\n</agents_md>"));
}

#[test]
fn workspace_root_prefers_project_then_git() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = dunce::canonicalize(tmp.path()).expect("canon");
    let deep = root.join("a/b/c");
    fs::create_dir_all(&deep).expect("mkdir");
    assert_eq!(smith_core::find_workspace_root(&deep), deep);
    fs::create_dir_all(root.join("a/.git")).expect("mkdir");
    assert_eq!(smith_core::find_workspace_root(&deep), root.join("a"));
    fs::create_dir_all(root.join("a/b/.agent-smith")).expect("mkdir");
    fs::write(root.join("a/b/.agent-smith/config.toml"), "").expect("write");
    assert_eq!(smith_core::find_workspace_root(&deep), root.join("a/b"));
}

fn reasoning_only() -> Step {
    Step::Events(vec![
        smith_providers::StreamEvent::ReasoningDelta("hmm".into()),
        smith_providers::StreamEvent::Finish(smith_providers::FinishReason::EndTurn),
    ])
}

#[tokio::test]
async fn empty_answer_is_nudged_once() {
    let fx = fixture(ApprovalMode::Ask);
    let p = Arc::new(ScriptedProvider::new([
        Step::tool("c", "glob", json!({"pattern": "*.md"})),
        reasoning_only(),
        Step::text("README.md is the only markdown file."),
    ]));
    let mut s = session(&fx, p.clone(), Limits::default());
    let (report, events) = run(&mut s, "go").await;
    assert_eq!(report.stop, StopReason::EndTurn);
    assert_eq!(report.text, "README.md is the only markdown file.");
    assert_eq!(report.turns, 3);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::ReasoningDelta { text } if text == "hmm"))
    );
    assert!(events.iter().any(|e| matches!(e, AgentEvent::Notice { message }
        if message.contains("no answer after 3 characters of reasoning") && message.contains("asking it to answer"))));
    // The nudge is merged into the tool-result message so roles keep alternating.
    let third = &p.requests()[2].messages;
    assert_eq!(third.len(), 3);
    assert_eq!(third[2].role, Role::User);
    assert!(
        matches!(&third[2].content[..], [ContentBlock::ToolResult { .. }, ContentBlock::Text { text }] if text.contains("no answer and no tool call"))
    );
}

#[tokio::test]
async fn repeated_empty_answers_give_up() {
    let fx = fixture(ApprovalMode::Ask);
    let p = Arc::new(ScriptedProvider::new([
        reasoning_only(),
        reasoning_only(),
        Step::text("unused"),
    ]));
    let mut s = session(&fx, p, Limits::default());
    let (report, events) = run(&mut s, "go").await;
    assert_eq!(
        (report.stop, report.turns, report.text.as_str()),
        (StopReason::EndTurn, 2, "")
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::Notice { message } if message.ends_with("giving up")))
    );
    // First prompt message and the nudge were merged into one user message.
    assert_eq!(s.messages().len(), 1);
}

/// A tool that never finishes (or an approval that never comes): only cancellation ends it.
#[derive(Debug)]
struct Forever;

impl Tool for Forever {
    fn name(&self) -> &'static str {
        "forever"
    }
    fn description(&self) -> &'static str {
        "never returns"
    }
    fn input_schema(&self) -> Value {
        json!({"type": "object"})
    }
    fn kind(&self) -> ToolKind {
        ToolKind::Read
    }
    fn call(&self, _: Arc<Workspace>, _: Value) -> BoxFuture<'static, ToolResult> {
        Box::pin(std::future::pending())
    }
}

fn cancel_soon() -> CancellationToken {
    let token = CancellationToken::new();
    let t = token.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        t.cancel();
    });
    token
}

#[tokio::test]
async fn cancelling_the_model_stream_keeps_the_session_usable() {
    let fx = fixture(ApprovalMode::Ask);
    let p = Arc::new(ScriptedProvider::new([
        Step::Hang,
        Step::text("hello again"),
    ]));
    let mut s = session(&fx, p.clone(), Limits::default());
    let report = s
        .run("first", &mut |_| {}, &cancel_soon())
        .await
        .expect("run");
    assert_eq!(report.stop, StopReason::Cancelled);

    let (report, _) = run(&mut s, "second").await;
    assert_eq!(report.stop, StopReason::EndTurn);
    assert_eq!(report.text, "hello again");
    // One user message (roles must alternate): the cancelled request, its note, then the new prompt. The note
    // makes the model answer "second" rather than resume "first".
    let sent = &p.requests()[1].messages;
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].role, Role::User);
    let texts: Vec<&str> = sent[0]
        .content
        .iter()
        .map(|b| match b {
            ContentBlock::Text { text } => text.as_str(),
            other => panic!("unexpected {other:?}"),
        })
        .collect();
    assert_eq!(texts.len(), 3, "{texts:?}");
    assert_eq!(texts[0], "first");
    assert!(
        texts[1].contains("the user cancelled this request"),
        "{texts:?}"
    );
    assert_eq!(texts[2], "second");
}

#[tokio::test]
async fn cancelling_a_tool_records_results_for_every_call() {
    let fx = fixture(ApprovalMode::Ask);
    let p = Arc::new(ScriptedProvider::new([
        Step::tools(&[
            ("c1", "forever", json!({})),
            ("c2", "read_file", json!({"path": "README.md"})),
        ]),
        Step::text("ok"),
    ]));
    let mut s = session_with(
        &fx,
        p.clone(),
        Limits::default(),
        vec![Arc::new(Forever)],
        Arc::new(DenyApprovals),
        None,
    );
    let mut events = Vec::new();
    let report = s
        .run("go", &mut |e| events.push(e), &cancel_soon())
        .await
        .expect("run");
    assert_eq!(report.stop, StopReason::Cancelled);
    assert_eq!(
        last_results(&s),
        vec![
            ("cancelled by the user".to_owned(), true),
            ("not run: cancelled".to_owned(), true),
        ]
    );
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::ToolResult { id, is_error: true, .. } if id == "c1"
    )));

    let last = s.messages().last().expect("messages");
    assert!(
        last.text().contains("the user cancelled this request"),
        "{last:?}"
    );

    // The history is valid: every tool_use has its result, so the next prompt goes through.
    let (report, _) = run(&mut s, "and now?").await;
    assert_eq!(report.stop, StopReason::EndTurn);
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

/// A session whose model has a small context window (6000 tokens: ~16 KB of input with the default estimate).
fn windowed(fx: &Fx, provider: Arc<ScriptedProvider>) -> Session {
    let cfg = SessionConfig {
        model: "m".into(),
        system_prompt: "sys".into(),
        limits: Limits::default(),
        max_output_tokens: 1000,
        context_window: Some(6000),
        price: None,
        effort: None,
        auto_compact_at: None,
    };
    Session::new(
        provider,
        smith_tools::read_only_tools(),
        fx.ws.clone(),
        fx.policy.clone(),
        Arc::new(DenyApprovals),
        cfg,
    )
}

fn write_lines(fx: &Fx, name: &str, lines: usize) {
    let text: String = (1..=lines)
        .map(|i| format!("{name} line {i:04} {}\n", "-".repeat(40)))
        .collect();
    fs::write(fx.ws.root().join(name), text).expect("write");
}

fn result_text(block: &ContentBlock) -> Option<&str> {
    match block {
        ContentBlock::ToolResult { content, .. } => Some(content),
        _ => None,
    }
}

#[tokio::test]
async fn old_tool_output_is_elided_to_fit_the_window() {
    let fx = fixture(ApprovalMode::Ask);
    for name in ["a.txt", "b.txt", "c.txt"] {
        write_lines(&fx, name, 100);
    }
    let read = |id: &str, path: &str| Step::tool(id, "read_file", json!({"path": path}));
    let p = Arc::new(ScriptedProvider::new([
        read("c1", "a.txt"),
        read("c2", "b.txt"),
        read("c3", "c.txt"),
        Step::text("done"),
    ]));
    let mut s = windowed(&fx, p.clone());
    let (report, events) = run(&mut s, "the question").await;
    assert_eq!(report.stop, StopReason::EndTurn);
    assert_eq!(report.text, "done");
    assert!(
        events.iter().any(|e| matches!(e,
            AgentEvent::Notice { message } if message.contains("elided") && message.contains("context window"))),
        "{events:?}"
    );

    let last = &p.requests()[3].messages;
    assert_eq!(
        last[0].text(),
        "the question",
        "the question is never dropped"
    );
    let results: Vec<&str> = last
        .iter()
        .flat_map(|m| &m.content)
        .filter_map(result_text)
        .collect();
    assert_eq!(results.len(), 3);
    assert!(results[0].contains("output elided"), "{}", results[0]);
    assert!(
        results[2].contains("c.txt line 0100"),
        "the newest output stays"
    );
}

#[tokio::test]
async fn a_prompt_that_cannot_fit_stops_before_sending_and_is_taken_back() {
    let fx = fixture(ApprovalMode::Ask);
    let p = Arc::new(ScriptedProvider::new([Step::text("hello")]));
    let mut s = windowed(&fx, p.clone());
    let (report, events) = run(&mut s, &"q".repeat(30_000)).await;
    assert_eq!(
        report.stop,
        StopReason::LimitReached {
            limit: "context_window".into()
        }
    );
    assert!(p.requests().is_empty(), "nothing sent");
    assert!(s.messages().is_empty(), "the prompt was taken back");
    assert!(
        events.iter().any(|e| matches!(e,
            AgentEvent::Notice { message } if message.contains("no longer fits"))),
        "{events:?}"
    );
    let (report, _) = run(&mut s, "hi").await;
    assert_eq!(report.text, "hello");
}

#[tokio::test]
async fn tool_output_is_capped_to_the_window() {
    let fx = fixture(ApprovalMode::Ask);
    write_lines(&fx, "long.txt", 400); // ~25 KB as numbered lines; the cap is about 8 KB
    let p = Arc::new(ScriptedProvider::new([
        Step::tool("c1", "read_file", json!({"path": "long.txt"})),
        Step::text("ok"),
    ]));
    let mut s = windowed(&fx, p.clone());
    run(&mut s, "read it").await;
    let sent = &p.requests()[1].messages;
    let result = sent
        .iter()
        .flat_map(|m| &m.content)
        .find_map(result_text)
        .expect("result");
    assert!(result.len() < 9000, "{}", result.len());
    assert!(result.contains("bytes omitted"), "{result}");
    assert!(result.contains("long.txt line 0001") && result.contains("line 0400"));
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

/// Rewinding goes back to before an earlier prompt: the conversation as it was, and the files the agent changed
/// since put back. Going back in the conversation only keeps the later changes reachable from earlier prompts.
#[tokio::test]
async fn rewind_puts_back_the_conversation_and_the_files() {
    let fx = fixture(ApprovalMode::Ask);
    let state = fx._tmp.path().join("state");
    let ws = Workspace::open(fx.ws.root(), fx.policy.paths().clone())
        .expect("workspace")
        .with_checkpoints(smith_tools::CheckpointStore::new(&state, fx.ws.root()));
    let fx = Fx {
        ws: Arc::new(ws),
        ..fx
    };
    let root = fx.ws.root().to_owned();
    let provider = Arc::new(ScriptedProvider::new([
        Step::tool(
            "1",
            "write_file",
            json!({"path": "a.txt", "content": "one\n"}),
        ),
        Step::text("one"),
        Step::tools(&[
            (
                "2",
                "write_file",
                json!({"path": "a.txt", "content": "two\n"}),
            ),
            (
                "3",
                "write_file",
                json!({"path": "b.txt", "content": "b\n"}),
            ),
        ]),
        Step::text("two"),
        Step::text("three"),
    ]));
    let mut s = session_with(
        &fx,
        provider,
        Limits::default(),
        vec![Arc::new(smith_tools::WriteFile)],
        Arc::new(ApproveAll),
        None,
    );
    s.label_next_prompt("first, as typed");
    run(&mut s, "first, with an attached file").await;
    run(&mut s, "second").await;
    assert_eq!(fs::read_to_string(root.join("a.txt")).expect("a"), "two\n");

    let points = s.rewind_points();
    let texts: Vec<&str> = points.iter().map(|p| p.text.as_str()).collect();
    assert_eq!(
        texts,
        ["second", "first, as typed"],
        "newest first, as typed"
    );
    assert_eq!(points[0].files, ["a.txt", "b.txt"]);
    assert_eq!(points[1].files, ["a.txt", "b.txt"]);

    // The conversation only: the files stay.
    let before_second = s.prompt_marks()[1].messages;
    let rewound = s.rewind(1, true, false).expect("rewind");
    assert_eq!(rewound.prompt, "second");
    assert!(rewound.restored.is_empty());
    assert_eq!(s.messages().len(), before_second);
    assert!(root.join("b.txt").exists());

    // A new prompt after that doesn't own the second prompt's changes; the first one still does.
    run(&mut s, "third").await;
    let points = s.rewind_points();
    assert_eq!(points[0].text, "third");
    assert!(points[0].files.is_empty(), "{points:?}");
    assert_eq!(points[1].files, ["a.txt", "b.txt"]);

    // Everything back to before the first prompt.
    let rewound = s.rewind(0, true, true).expect("rewind");
    assert_eq!(rewound.prompt, "first, as typed");
    assert!(!root.join("a.txt").exists() && !root.join("b.txt").exists());
    assert_eq!(rewound.removed.len(), 2, "{rewound:?}");
    assert!(s.messages().is_empty() && s.prompt_marks().is_empty());
    assert!(s.rewind(0, true, true).is_err());
}

/// `todo_write` reports the list as an event, and the session finds the latest list in the conversation, so
/// rewinding brings the earlier one back.
#[tokio::test]
async fn the_to_do_list_follows_the_conversation() {
    let fx = fixture(ApprovalMode::Ask);
    let list = |second: &str| {
        json!({"todos": [
            {"content": "look", "status": "completed"},
            {"content": "fix", "status": second},
        ]})
    };
    let provider = Arc::new(ScriptedProvider::new([
        Step::tool("1", "todo_write", list("in_progress")),
        Step::text("working"),
        Step::tool("2", "todo_write", list("completed")),
        Step::text("done"),
    ]));
    let mut s = session_with(
        &fx,
        provider,
        Limits::default(),
        vec![Arc::new(smith_tools::TodoWrite)],
        Arc::new(DenyApprovals),
        None,
    );
    assert!(s.todos().is_empty());
    let (_, events) = run(&mut s, "start").await;
    let items = events
        .iter()
        .find_map(|e| match e {
            AgentEvent::Todos { items } => Some(items.clone()),
            _ => None,
        })
        .expect("a todos event, without asking for approval");
    assert_eq!(items[1].status, smith_core::TodoStatus::InProgress);
    run(&mut s, "go on").await;
    assert_eq!(smith_core::todo_progress(&s.todos()), "2/2 done");
    s.rewind(1, true, false).expect("rewind");
    assert_eq!(smith_core::todo_progress(&s.todos()), "1/2 done");
}

fn goal_session(
    fx: &Fx,
    steps: Vec<Step>,
    max_goal_rounds: u64,
) -> (Session, Arc<ScriptedProvider>) {
    let provider = Arc::new(ScriptedProvider::new(steps));
    let limits = Limits {
        max_goal_rounds,
        ..Limits::default()
    };
    let s = session_with(
        fx,
        provider.clone(),
        limits,
        vec![
            Arc::new(smith_tools::TodoWrite),
            Arc::new(smith_tools::Shell::detect(None)),
        ],
        Arc::new(ApproveAll),
        None,
    );
    (s, provider)
}

async fn goal(s: &mut Session, text: &str) -> (smith_core::GoalReport, Vec<AgentEvent>) {
    let mut events = Vec::new();
    let report = s
        .run_goal(
            &smith_core::Goal::parse(text).expect("goal"),
            &mut |e| events.push(e),
            &CancellationToken::new(),
        )
        .await
        .expect("run_goal");
    (report, events)
}

/// The last user message of request `n`: the prompt smith sent for that round.
fn sent(provider: &ScriptedProvider, n: usize) -> String {
    let request = &provider.requests()[n];
    let last = request.messages.last().expect("a message");
    last.content
        .iter()
        .filter_map(|b| match b {
            smith_providers::ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

fn todos(second: &str) -> serde_json::Value {
    json!({"todos": [
        {"content": "look", "status": "completed"},
        {"content": "fix", "status": second},
    ]})
}

/// Without a check, the goal is met when the model says so and its to-do list is finished; until then each
/// round's prompt says what's missing.
#[tokio::test]
async fn a_goal_keeps_going_until_the_model_is_done() {
    let fx = fixture(ApprovalMode::Ask);
    let (mut s, provider) = goal_session(
        &fx,
        vec![
            Step::tool("1", "todo_write", todos("in_progress")),
            Step::text("planned it. GOAL: DONE"),
            Step::tool("2", "todo_write", todos("completed")),
            Step::text("fixed"),
            Step::text("all good\n\nGOAL: DONE"),
        ],
        20,
    );
    let (report, events) = goal(&mut s, "fix the parser").await;
    assert_eq!(report.outcome, smith_core::GoalOutcome::Met);
    assert_eq!(report.rounds, 3);
    assert!(sent(&provider, 0).starts_with("Goal: fix the parser"));
    let second = sent(&provider, 2);
    assert!(
        second.contains("round 2 of 20") && second.contains("aren't completed: fix"),
        "{second}"
    );
    assert!(sent(&provider, 4).contains("didn't end with \"GOAL: DONE\""));
    let states: Vec<String> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Goal { round, state, .. } => Some(format!("{round}:{state:?}")),
            _ => None,
        })
        .collect();
    assert_eq!(states.last().map(String::as_str), Some("3:Met"));
    // Rewinding to the first round brings the command back.
    assert_eq!(
        s.rewind_points().last().map(|p| p.text.clone()).as_deref(),
        Some("/goal fix the parser")
    );
}

/// The `--until` command decides: it fails, the next round gets its output; it passes, the goal is met.
#[tokio::test]
async fn a_goal_check_decides_and_its_failure_goes_to_the_model() {
    let fx = fixture(ApprovalMode::Ask);
    let (mut s, provider) = goal_session(&fx, vec![Step::text("tried")], 20);
    let (report, _) = goal(&mut s, "make it pass --until \"exit 0\"").await;
    assert_eq!(
        report.outcome,
        smith_core::GoalOutcome::Met,
        "no claim needed"
    );
    assert_eq!(provider.requests().len(), 1);

    let (mut s, provider) = goal_session(
        &fx,
        vec![
            Step::text("tried"),
            Step::text("GOAL: BLOCKED: the check can never pass"),
        ],
        20,
    );
    let (report, events) = goal(&mut s, "make it pass --until \"exit 3\"").await;
    assert_eq!(
        report.outcome,
        smith_core::GoalOutcome::Blocked("the check can never pass".into())
    );
    let second = sent(&provider, 1);
    assert!(
        second.contains("`exit 3` failed") && second.contains("[exit code 3]"),
        "{second}"
    );
    assert!(
        events.iter().any(
            |e| matches!(e, AgentEvent::ToolCall { title, .. } if title == "goal check: exit 3")
        )
    );
}

/// No progress for a few rounds stops it; so does `max_goal_rounds`.
#[tokio::test]
async fn a_goal_stops_without_progress_or_after_its_rounds() {
    let fx = fixture(ApprovalMode::Ask);
    let (mut s, _) = goal_session(
        &fx,
        vec![
            Step::text("hm"),
            Step::text("hm"),
            Step::text("hm"),
            Step::text("hm"),
        ],
        20,
    );
    let (report, _) = goal(&mut s, "do it").await;
    assert!(
        matches!(
            &report.outcome,
            smith_core::GoalOutcome::Stopped(StopReason::Stuck { .. })
        ),
        "{:?}",
        report.outcome
    );
    assert_eq!(report.rounds, smith_core::STALL_ROUNDS);

    let (mut s, _) = goal_session(
        &fx,
        vec![
            Step::tool("1", "todo_write", todos("pending")),
            Step::text("a"),
            Step::tool("2", "todo_write", todos("in_progress")),
            Step::text("b"),
        ],
        2,
    );
    let (report, _) = goal(&mut s, "do it").await;
    assert_eq!(
        report.outcome,
        smith_core::GoalOutcome::Stopped(StopReason::LimitReached {
            limit: "max_goal_rounds".into()
        })
    );
}

/// A command that succeeds counts as progress however much it prints: the result events clip long output, which
/// once cut off the `[exit code 0]` at its end and made busy rounds look stalled.
#[tokio::test]
async fn a_goal_counts_a_long_successful_command_as_progress() {
    let fx = fixture(ApprovalMode::Ask);
    let long = json!({"command": "head -c 5000 /dev/zero | tr '\\0' x"});
    let mut steps = Vec::new();
    for round in 0..smith_core::STALL_ROUNDS {
        steps.push(Step::tool(&round.to_string(), "shell", long.clone()));
        steps.push(Step::text("still working"));
    }
    steps.push(Step::text("GOAL: DONE"));
    let (mut s, _) = goal_session(&fx, steps, 20);
    let (report, events) = goal(&mut s, "do it").await;
    assert_eq!(
        report.outcome,
        smith_core::GoalOutcome::Met,
        "{:?}",
        report.outcome
    );
    assert_eq!(report.rounds, smith_core::STALL_ROUNDS + 1);
    // The case this guards: the event frontends see has lost the exit status.
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::ToolResult { name, output, .. }
            if name == "shell" && !output.contains("[exit code 0]")
    )));
}

/// `/compact` replaces the conversation with the model's summary, keeping the to-do list; earlier prompts can't
/// be rewound to. Failing leaves the conversation as it was.
#[tokio::test]
async fn compaction_replaces_the_conversation_with_a_summary() {
    let fx = fixture(ApprovalMode::Ask);
    let provider = Arc::new(ScriptedProvider::new([
        Step::tool(
            "1",
            "todo_write",
            json!({"todos": [{"content": "fix the parser", "status": "in_progress"}]}),
        ),
        Step::text("started"),
        Step::text(""),
        Step::text("The user wants the parser fixed; a.rs was read."),
        Step::text("carrying on"),
    ]));
    let mut s = session_with(
        &fx,
        provider.clone(),
        Limits::default(),
        vec![Arc::new(smith_tools::TodoWrite)],
        Arc::new(DenyApprovals),
        None,
    );
    let cancel = CancellationToken::new();
    let mut events = Vec::new();
    let mut on_event = |e| events.push(e);
    assert!(
        s.compact("", &mut on_event, &cancel).await.is_err(),
        "nothing yet"
    );
    run(&mut s, "fix the parser").await;
    let before = s.messages().to_vec();
    let failed = s.compact("", &mut on_event, &cancel).await;
    assert!(failed.is_err_and(|e| e.to_string().contains("no summary")));
    assert_eq!(s.messages(), before, "unchanged after a failure");

    let done = s
        .compact("the parser bug", &mut on_event, &cancel)
        .await
        .expect("compact");
    assert_eq!(
        done.summary,
        "The user wants the parser fixed; a.rs was read."
    );
    assert!(!done.automatic, "{done:?}");
    let asked = provider.requests()[3].clone();
    assert!(asked.system.starts_with("You summarize a conversation"));
    assert!(asked.tools.is_empty());
    assert_eq!(asked.messages.len(), 1);
    assert!(
        matches!(&asked.messages[0].content[0], ContentBlock::Text { text }
            if text.starts_with("<conversation>\nUser: fix the parser\n\nAgent called todo_write")
                && text.ends_with("Keep especially: the parser bug")),
        "{asked:?}"
    );
    assert_eq!(
        s.messages().len(),
        3,
        "summary, the to-do call and its result"
    );
    assert!(
        matches!(&s.messages()[0].content[0], ContentBlock::Text { text } if text.contains("compacted") && text.ends_with("a.rs was read."))
    );
    assert_eq!(s.todos()[0].content, "fix the parser");
    assert!(s.prompt_marks().is_empty());
    assert!(events.iter().any(|e| matches!(e, AgentEvent::Usage { .. })));

    let (report, _) = run(&mut s, "go on").await;
    assert_eq!(report.text, "carrying on");
    let sent = &provider.requests()[4].messages;
    assert_eq!(
        sent.len(),
        3,
        "the next prompt joins the to-do result: {sent:?}"
    );
}

/// With `auto_compact_at`, a prompt that would fill that much of the window compacts the conversation first.
#[tokio::test]
async fn a_full_conversation_compacts_before_the_next_prompt() {
    let fx = fixture(ApprovalMode::Ask);
    write_lines(&fx, "long.txt", 300);
    let provider = Arc::new(ScriptedProvider::new([
        Step::tool("1", "read_file", json!({"path": "long.txt"})),
        Step::text("read it"),
        Step::text("summary: long.txt was read"),
        Step::text("next answer"),
    ]));
    let mut s = windowed(&fx, provider.clone());
    s.switch_model(
        provider.clone(),
        SessionConfig {
            auto_compact_at: Some(10),
            ..s.config().clone()
        },
    );
    run(&mut s, "read long.txt").await;
    let (report, events) = run(&mut s, "and then?").await;
    assert_eq!(report.text, "next answer");
    let notices: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Notice { message } => Some(message.as_str()),
            _ => None,
        })
        .collect();
    assert!(notices[0].contains("compacting it first"), "{notices:?}");
    assert!(
        notices[1].starts_with("compacted the conversation"),
        "{notices:?}"
    );
    let sent = &provider.requests()[3].messages;
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].content.len(), 2, "the summary, then the prompt");
}

fn hook(event: smith_config::HookEvent, command: &str, paths: &[&str]) -> smith_config::HookConfig {
    smith_config::HookConfig {
        event,
        command: command.into(),
        paths: paths.iter().map(|p| (*p).to_owned()).collect(),
    }
}

/// `after_edit` hooks run on matching edited files and report failures and changes with the edit's result;
/// `before_command` hooks can block a command; `prompt_end` hooks send the model back to work, a few times.
#[tokio::test]
async fn hooks_run_around_edits_commands_and_the_prompt_end() {
    use smith_config::HookEvent::{AfterEdit, BeforeCommand, PromptEnd};
    let fx = fixture(ApprovalMode::Ask);
    let provider = Arc::new(ScriptedProvider::new([
        Step::tool(
            "w1",
            "write_file",
            json!({"path": "notes.txt", "content": "hello\n"}),
        ),
        Step::tool(
            "w2",
            "write_file",
            json!({"path": "other.md", "content": "x\n"}),
        ),
        Step::tool("c1", "shell", json!({"command": "echo ran> ran.txt"})),
        Step::text("done"),
        Step::text("done again"),
        Step::text("still done"),
        Step::text("really done"),
    ]));
    let mut s = session_with(
        &fx,
        provider.clone(),
        Limits::default(),
        vec![
            Arc::new(smith_tools::WriteFile),
            Arc::new(smith_tools::Shell::detect(None)),
        ],
        Arc::new(ApproveAll),
        None,
    )
    .with_hooks(
        smith_core::Hooks::new(&[
            hook(AfterEdit, "echo formatted>> {files}", &["*.txt"]),
            hook(AfterEdit, "exit 1", &["*.txt"]),
            hook(BeforeCommand, "exit 1", &[]),
            hook(PromptEnd, "exit 1", &[]),
        ])
        .expect("hooks"),
    );
    let (report, events) = run(&mut s, "write notes").await;
    assert_eq!(report.text, "really done");

    let results: Vec<(String, bool)> = provider.requests()[1..4]
        .iter()
        .map(|r| {
            r.messages
                .last()
                .and_then(|m| {
                    m.content.iter().find_map(|b| match b {
                        ContentBlock::ToolResult {
                            content, is_error, ..
                        } => Some((content.clone(), *is_error)),
                        _ => None,
                    })
                })
                .expect("a result")
        })
        .collect();
    let (notes, error) = &results[0];
    assert!(!error, "{notes}");
    assert!(notes.contains("after_edit hook `exit 1` failed"), "{notes}");
    assert!(
        notes.contains("hook `echo formatted>> {files}` changed notes.txt; read again"),
        "{notes}"
    );
    assert!(
        fs::read_to_string(fx.ws.root().join("notes.txt"))
            .expect("notes")
            .contains("formatted")
    );
    assert!(
        !results[1].0.contains("hook"),
        "*.md doesn't match: {}",
        results[1].0
    );
    assert!(
        results[2].1
            && results[2]
                .0
                .starts_with("blocked by the user's before_command hook `exit 1`")
    );
    assert!(
        !fx.ws.root().join("ran.txt").exists(),
        "the blocked command didn't run"
    );

    let feedback = sent(&provider, 4);
    assert!(
        feedback.starts_with("The user's prompt_end hook `exit 1` failed")
            && feedback.contains("[exit code 1]"),
        "{feedback}"
    );
    assert_eq!(
        provider.requests().len(),
        7,
        "the first answer and three more"
    );
    assert!(events.iter().any(
        |e| matches!(e, AgentEvent::Notice { message } if message.contains("still fail after 3 tries"))
    ));
    assert!(events.iter().any(
        |e| matches!(e, AgentEvent::ToolCall { title, .. } if title == "after_edit hook: echo formatted>> 'notes.txt'" || title == "after_edit hook: echo formatted>> \"notes.txt\"")
    ));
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
    let fx = fixture(ApprovalMode::Ask);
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

/// Answers each prompt's question with the next of its answers.
#[derive(Debug)]
struct Loaded(std::sync::Mutex<std::collections::VecDeque<Option<u64>>>);

impl smith_core::ContextProbe for Loaded {
    fn loaded_context(
        &self,
    ) -> futures_util::future::BoxFuture<'static, Option<smith_core::LoadedContext>> {
        let tokens = self.0.lock().expect("lock").pop_front().flatten();
        Box::pin(async move {
            tokens.map(|tokens| smith_core::LoadedContext {
                tokens,
                server: "LM Studio".into(),
                reload_hint: Some("lms load m --context-length 6000 -y".into()),
            })
        })
    }
}

/// The context a local server loaded the model with is the window, whatever the config says.
#[tokio::test]
async fn the_window_follows_the_context_the_server_loaded() {
    let fx = fixture(ApprovalMode::Ask);
    let provider = Arc::new(ScriptedProvider::new(
        ["one", "two", "three", "four", "five"].map(Step::text),
    ));
    let answers = [Some(4000), None, Some(8000), Some(8000), Some(6000)];
    let probe = Loaded(std::sync::Mutex::new(answers.into()));
    let mut s = windowed(&fx, provider).with_context_probe(Arc::new(probe), Some(6000));
    let notices = |events: &[AgentEvent]| -> Vec<String> {
        events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::Notice { message } => Some(message.clone()),
                _ => None,
            })
            .collect()
    };

    let (_, events) = run(&mut s, "1").await;
    assert_eq!(s.config().context_window, Some(4000));
    assert_eq!(
        notices(&events),
        [
            "LM Studio has m loaded with a 4000 token context, less than the 6000 in the config, so the \
          conversation is kept within 4000. To use 6000: lms load m --context-length 6000 -y"
        ]
    );
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::Usage {
            context_window: Some(4000),
            ..
        }
    )));

    let (_, events) = run(&mut s, "2").await;
    assert_eq!(
        s.config().context_window,
        Some(4000),
        "no answer: unchanged"
    );
    assert!(notices(&events).is_empty());

    let (_, events) = run(&mut s, "3").await;
    assert_eq!(
        s.config().context_window,
        Some(8000),
        "more than the config says"
    );
    assert_eq!(
        notices(&events),
        [
            "LM Studio has m loaded with a 8000 token context, more than the 6000 in the config: using 8000"
        ]
    );

    let (_, events) = run(&mut s, "4").await;
    assert!(notices(&events).is_empty(), "said once");

    let (_, events) = run(&mut s, "5").await;
    assert_eq!(s.config().context_window, Some(6000));
    assert_eq!(
        notices(&events),
        ["LM Studio has m loaded with the 6000 token context the config sets"]
    );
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

fn thinking(signature: &str) -> ContentBlock {
    ContentBlock::Thinking {
        thinking: "plan".into(),
        signature: signature.into(),
    }
}

fn thinking_then_tool(signature: &str) -> Step {
    use smith_providers::{FinishReason, StreamEvent};
    Step::Events(vec![
        StreamEvent::ReasoningDelta("plan".into()),
        StreamEvent::Thinking(thinking(signature)),
        StreamEvent::ToolCall {
            id: "c1".into(),
            name: "read_file".into(),
            input: json!({"path": "README.md"}),
        },
        StreamEvent::Finish(FinishReason::ToolUse),
    ])
}

fn has_thinking(req: &smith_providers::ChatRequest) -> bool {
    req.messages
        .iter()
        .any(|m| m.content.iter().any(ContentBlock::is_thinking))
}

/// The model's reasoning goes back with its turn, first, while the conversation and model stay the same.
#[tokio::test]
async fn reasoning_goes_back_with_its_turn() {
    let fx = fixture(ApprovalMode::Ask);
    let p = Arc::new(ScriptedProvider::new([
        thinking_then_tool("s1"),
        Step::text("It is 42."),
        Step::text("Still 42."),
    ]));
    let mut s = session(&fx, p.clone(), Limits::default());
    run(&mut s, "what is the answer?").await;
    let reqs = p.requests();
    assert_eq!(reqs[1].messages[1].content[0], thinking("s1"));
    assert!(matches!(
        reqs[1].messages[1].content[1],
        ContentBlock::ToolUse { .. }
    ));

    // Another model can't read it: switching drops all of it.
    let mut cfg = s.config().clone();
    cfg.model = "other".into();
    s.switch_model(p.clone(), cfg);
    run(&mut s, "and now?").await;
    let reqs = p.requests();
    assert!(!has_thinking(&reqs[2]), "dropped after the switch");
}

/// A provider that refuses earlier reasoning gets the conversation again without any, once.
#[tokio::test]
async fn refused_reasoning_is_dropped_and_the_request_sent_again() {
    let fx = fixture(ApprovalMode::Ask);
    let refusal = || {
        Step::Fail(ProviderError::Http {
            url: "u".into(),
            status: 400,
            body: "messages.1.content.0: Invalid `signature` in `thinking` block".into(),
        })
    };
    let p = Arc::new(ScriptedProvider::new([
        thinking_then_tool("s1"),
        refusal(),
        Step::text("It is 42."),
    ]));
    let mut s = session(&fx, p.clone(), Limits::default());
    let (report, events) = run(&mut s, "what is the answer?").await;
    assert_eq!(report.text, "It is 42.");
    assert_eq!(report.turns, 2, "the refused request is not a turn");
    let reqs = p.requests();
    assert!(has_thinking(&reqs[1]));
    assert!(!has_thinking(&reqs[2]));
    assert!(events.iter().any(
        |e| matches!(e, AgentEvent::Notice { message } if message.contains("earlier reasoning"))
    ));
    assert!(
        !s.messages()
            .iter()
            .any(|m| m.content.iter().any(ContentBlock::is_thinking))
    );
}

/// Switching models mid-session takes the new model's context window and price from the next request on: the
/// window the conversation is trimmed to, the one `Usage` reports, and what requests cost. What was spent
/// stays spent.
#[tokio::test]
async fn a_switched_model_brings_its_own_window_and_price() {
    let fx = fixture(ApprovalMode::Ask);
    for name in ["a.txt", "b.txt", "c.txt"] {
        write_lines(&fx, name, 100);
    }
    let read = |id: &str, path: &str| Step::tool(id, "read_file", json!({"path": path}));
    let p = Arc::new(ScriptedProvider::new([
        read("c1", "a.txt"),
        read("c2", "b.txt"),
        read("c3", "c.txt"),
        Step::text("read them"),
        Step::text("on the small model"),
    ]));
    let price = Some(Price {
        input_usd_per_mtok: 10.0,
        output_usd_per_mtok: 10.0,
        ..Price::default()
    });
    let mut s = session_with(
        &fx,
        p.clone(),
        Limits::default(),
        vec![],
        Arc::new(DenyApprovals),
        price,
    );
    let mut cfg = s.config().clone();
    cfg.context_window = Some(1_000_000);
    s.switch_model(p.clone(), cfg);
    let (_, events) = run(&mut s, "read the files").await;
    assert!(
        events
            .iter()
            .all(|e| !matches!(e, AgentEvent::Usage { context_window, .. }
        if *context_window != Some(1_000_000)))
    );
    let spent = s.cost_usd().expect("priced");
    assert!(spent > 0.0);
    let results = |req: &smith_providers::ChatRequest| -> Vec<String> {
        req.messages
            .iter()
            .flat_map(|m| &m.content)
            .filter_map(result_text)
            .map(str::to_owned)
            .collect()
    };
    assert!(
        results(&p.requests()[3])
            .iter()
            .all(|r| !r.contains("output elided")),
        "everything fits a 1M window"
    );

    // A local model: a small window and no price.
    let mut cfg = s.config().clone();
    cfg.model = "local".into();
    cfg.context_window = Some(6000);
    cfg.price = None;
    s.switch_model(p.clone(), cfg);
    let (report, events) = run(&mut s, "and now?").await;
    assert_eq!(report.stop, StopReason::EndTurn);
    let windows: Vec<Option<u64>> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Usage { context_window, .. } => Some(*context_window),
            _ => None,
        })
        .collect();
    assert_eq!(windows, [Some(6000)], "the new model's window");
    assert!(
        results(&p.requests()[4])
            .iter()
            .any(|r| r.contains("output elided")),
        "trimmed to the new window"
    );
    assert_eq!(s.cost_usd(), Some(spent), "the new model costs nothing");
    assert!(events.iter().any(|e| matches!(e,
        AgentEvent::Usage { cost_usd: Some(c), .. } if *c == spent)));
}
