use std::fs;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use smith_config::{ApprovalMode, Config, Limits};
use smith_core::{
    AgentEvent, ApprovalRequest, Approver, CancellationToken, DenyApprovals, Price, Session,
    SessionConfig,
};
use smith_policy::Policy;
use smith_providers::mock::ScriptedProvider;
use smith_providers::{ContentBlock, Role};
use smith_tools::{Tool, Workspace};

pub(crate) struct Fx {
    pub(crate) _tmp: tempfile::TempDir,
    pub(crate) ws: Arc<Workspace>,
    pub(crate) policy: Arc<Policy>,
}

pub(crate) fn fixture(approval: ApprovalMode) -> Fx {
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

pub(crate) fn session_with(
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
        compact_when_full: false,
        pack: false,
        fresh_steps: false,
        images: false,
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

pub(crate) fn session(fx: &Fx, provider: Arc<ScriptedProvider>, limits: Limits) -> Session {
    session_with(fx, provider, limits, vec![], Arc::new(DenyApprovals), None)
}

pub(crate) async fn run(
    s: &mut Session,
    prompt: &str,
) -> (smith_core::TurnReport, Vec<AgentEvent>) {
    let mut events = Vec::new();
    let report = s
        .run(prompt, &mut |e| events.push(e), &CancellationToken::new())
        .await
        .expect("run");
    (report, events)
}

pub(crate) fn last_results(s: &Session) -> Vec<(String, bool)> {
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

pub(crate) fn assert_roles_alternate(messages: &[smith_providers::Message]) {
    for pair in messages.windows(2) {
        assert_ne!(pair[0].role, pair[1].role, "{messages:?}");
    }
}

#[derive(Debug)]
pub(crate) struct ApproveAll;

impl Approver for ApproveAll {
    fn approve(&self, _: ApprovalRequest) -> BoxFuture<'static, bool> {
        Box::pin(async { true })
    }
}

/// A session whose model has a small context window (6000 tokens: ~16 KB of input with the default estimate).
pub(crate) fn windowed(fx: &Fx, provider: Arc<ScriptedProvider>) -> Session {
    let cfg = SessionConfig {
        model: "m".into(),
        system_prompt: "sys".into(),
        limits: Limits::default(),
        max_output_tokens: 1000,
        context_window: Some(6000),
        price: None,
        effort: None,
        auto_compact_at: None,
        compact_when_full: false,
        pack: false,
        fresh_steps: false,
        images: false,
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

pub(crate) fn write_lines(fx: &Fx, name: &str, lines: usize) {
    let text: String = (1..=lines)
        .map(|i| format!("{name} line {i:04} {}\n", "-".repeat(40)))
        .collect();
    fs::write(fx.ws.root().join(name), text).expect("write");
}

pub(crate) fn result_text(block: &ContentBlock) -> Option<&str> {
    match block {
        ContentBlock::ToolResult { content, .. } => Some(content),
        _ => None,
    }
}

/// The last user message of request `n`: the prompt smith sent for that round.
pub(crate) fn sent(provider: &ScriptedProvider, n: usize) -> String {
    let request = &provider.requests()[n];
    let last = request.messages.last().expect("a message");
    last.content
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}
