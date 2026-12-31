//! Other models for some of the work (`[models]`): who does it, what it costs, and what the chat's model keeps.

use std::sync::Arc;

use serde_json::json;
use smith_config::{ApprovalMode, Limits};
use smith_core::{
    AgentEvent, CancellationToken, DenyApprovals, Price, RoleModel, RoleModels, Session,
};
use smith_providers::mock::{ScriptedProvider, Step};
use smith_providers::{ContentBlock, FinishReason, StreamEvent};

use crate::common::{fixture, run, session, session_with};

/// A dollar for each token, in and out: a scripted answer is 10 in and 5 out, so it costs 15 times this.
fn price(usd: f64) -> Price {
    Price {
        input_usd_per_mtok: usd * 1e6,
        output_usd_per_mtok: usd * 1e6,
        ..Price::default()
    }
}

fn role(
    like: &Session,
    name: &str,
    provider: Arc<ScriptedProvider>,
    usd: Option<f64>,
) -> RoleModel {
    let mut config = like.config().clone();
    config.model = name.into();
    config.price = usd.map(price);
    config.context_window = Some(9000);
    // The session gives its own of these.
    config.system_prompt = String::new();
    config.limits = Limits {
        max_turns: 1,
        ..Limits::default()
    };
    RoleModel {
        id: format!("p/{name}"),
        provider,
        config,
        context_probe: None,
    }
}

#[tokio::test]
async fn a_subagent_runs_on_its_own_model_at_its_own_price() {
    let fx = fixture(ApprovalMode::Ask);
    let chat = Arc::new(ScriptedProvider::new([
        Step::tool(
            "s",
            "subagent",
            json!({"description": "look", "prompt": "Look."}),
        ),
        Step::text("done"),
    ]));
    let helper = Arc::new(ScriptedProvider::new([
        Step::tool("r", "read_file", json!({"path": "README.md"})),
        Step::text("looked"),
    ]));
    let limits = Limits {
        max_cost_usd: 1e6,
        ..Limits::default()
    };
    let s = session_with(
        &fx,
        chat.clone(),
        limits,
        vec![],
        Arc::new(DenyApprovals),
        Some(price(1.0)),
    )
    .with_subagents(true);
    let subagent = Some(role(&s, "small", helper.clone(), Some(100.0)));
    let mut s = s.with_role_models(RoleModels {
        subagent,
        ..RoleModels::default()
    });
    let (report, events) = run(&mut s, "go").await;
    assert_eq!(report.text, "done");
    assert!(chat.requests().iter().all(|r| r.model == "m"));
    let asked = helper.requests();
    // Two turns: the session's limits, not the role's.
    assert_eq!(asked.len(), 2);
    assert!(asked.iter().all(|r| r.model == "small"));
    assert!(asked[0].system.starts_with("sys"), "{}", asked[0].system);
    // Two answers from each model.
    assert_eq!(s.cost_usd(), Some(30.0 * 1.0 + 30.0 * 100.0));
    let windows: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Usage { context_window, .. } => Some(*context_window),
            _ => None,
        })
        .collect();
    assert!(
        windows.len() >= 4 && windows.iter().all(Option::is_none),
        "the meter keeps the chat's window: {windows:?}"
    );
}

#[tokio::test]
async fn a_summary_is_written_and_paid_for_as_the_model_for_it() {
    let fx = fixture(ApprovalMode::Ask);
    let chat = Arc::new(ScriptedProvider::new([
        Step::text("hello"),
        Step::text("on"),
    ]));
    let writer = Arc::new(ScriptedProvider::new([Step::text("they said hello")]));
    // The chat's model is free (a local one), the summary isn't: `max_cost_usd` has to see it.
    let s = session(&fx, chat.clone(), Limits::default());
    let compact = Some(role(&s, "writer", writer.clone(), Some(2.0)));
    let mut s = s.with_role_models(RoleModels {
        compact,
        ..RoleModels::default()
    });
    run(&mut s, "hi").await;
    assert_eq!(s.cost_usd(), None);
    let done = s
        .compact("", &mut |_| {}, &CancellationToken::new())
        .await
        .expect("compact");
    assert_eq!(done.summary, "they said hello");
    assert_eq!(writer.requests()[0].model, "writer");
    assert_eq!(s.cost_usd(), Some(30.0));
}

fn sent(p: &ScriptedProvider, i: usize) -> String {
    format!("{:?}", p.requests()[i].messages)
}

/// A look at plan mode doesn't cost the chat its summary, though the other model gets the whole conversation.
#[tokio::test]
async fn the_chats_model_comes_back_with_what_it_was_sent() {
    let fx = fixture(ApprovalMode::Ask);
    let chat = Arc::new(ScriptedProvider::new([
        Step::text("first answer"),
        Step::text("THE SUMMARY"),
        Step::text("back"),
        Step::text("fresh"),
    ]));
    let planner = Arc::new(ScriptedProvider::new([
        Step::text("the plan"),
        Step::text("new one"),
        Step::text("new two"),
    ]));
    let mut s = session(&fx, chat.clone(), Limits::default());
    let plan = role(&s, "planner", planner.clone(), None);
    run(&mut s, "first prompt").await;
    s.compact("", &mut |_| {}, &CancellationToken::new())
        .await
        .expect("compact");

    s.set_effort(Some(smith_config::Effort::High));
    s.lend_to(&plan);
    assert_eq!(s.config().model, "planner");
    run(&mut s, "make a plan").await;
    assert!(sent(&planner, 0).contains("first answer"));
    assert!(s.take_back());
    assert_eq!(s.config().model, "m");
    assert_eq!(s.config().effort, Some(smith_config::Effort::High));
    run(&mut s, "do it").await;
    let request = sent(&chat, 2);
    assert!(request.contains("THE SUMMARY") && request.contains("the plan"));
    assert!(!request.contains("first answer"), "{request}");

    // A new conversation started meanwhile has nothing to do with that summary, however long it gets.
    s.lend_to(&plan);
    s.clear();
    run(&mut s, "another thing").await;
    run(&mut s, "more of it").await;
    assert!(s.take_back());
    run(&mut s, "something else").await;
    let request = sent(&chat, 3);
    assert!(!request.contains("THE SUMMARY"), "{request}");
    assert!(request.contains("another thing"), "{request}");
}

#[tokio::test]
async fn a_model_the_user_picks_meanwhile_stays() {
    let fx = fixture(ApprovalMode::Ask);
    let chat = Arc::new(ScriptedProvider::new([]));
    let mut s = session(&fx, chat.clone(), Limits::default());
    let plan = role(&s, "planner", chat.clone(), None);
    s.lend_to(&plan);
    let mut picked = s.config().clone();
    picked.model = "picked".into();
    s.switch_model(chat, picked);
    assert!(!s.take_back());
    assert_eq!(s.config().model, "picked");
}

/// Reasoning is dropped when the system prompt changes (any mode does that). A summary made right after an
/// answer with reasoning covers that answer still, and isn't given up for the whole conversation.
#[tokio::test]
async fn a_summary_outlives_the_reasoning_it_covered() {
    let fx = fixture(ApprovalMode::Ask);
    let answer = Step::Events(vec![
        StreamEvent::Thinking(ContentBlock::Thinking {
            thinking: "hm".into(),
            signature: "s".into(),
        }),
        StreamEvent::TextDelta("first answer".into()),
        StreamEvent::Finish(FinishReason::EndTurn),
    ]);
    let p = Arc::new(ScriptedProvider::new([
        answer,
        Step::text("THE SUMMARY"),
        Step::text("going on"),
    ]));
    let mut s = session(&fx, p.clone(), Limits::default());
    run(&mut s, "first prompt").await;
    s.compact("", &mut |_| {}, &CancellationToken::new())
        .await
        .expect("compact");
    s.set_approval(ApprovalMode::ReadOnly, "another prompt".into());
    run(&mut s, "second prompt").await;
    let request = sent(&p, 2);
    assert!(request.contains("THE SUMMARY"), "{request}");
    assert!(!request.contains("first answer"), "{request}");
    assert!(request.contains("second prompt"), "{request}");
}

fn agent_file(root: &std::path::Path, name: &str, text: &str) {
    let dir = root.join(smith_core::PROJECT_AGENTS_DIR);
    std::fs::create_dir_all(&dir).expect("mkdir");
    std::fs::write(dir.join(format!("{name}.md")), text).expect("write");
}

/// A project's agent runs on the role it names with its own instructions, and has only the tools it lists: a call
/// to another is an error, though the chat has it.
#[tokio::test]
async fn a_named_agent_gets_its_role_its_instructions_and_only_its_tools() {
    let fx = fixture(ApprovalMode::Auto);
    let skill = fx.ws.root().join(smith_core::PROJECT_SKILLS_DIR).join("x");
    std::fs::create_dir_all(&skill).expect("mkdir");
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: x\ndescription: y\n---\nz\n",
    )
    .expect("write");
    agent_file(
        fx.ws.root(),
        "reviewer",
        "---\ndescription: Reviews a change\nmodel: plan\ntools: read_file, telepathy\n---\nBE STRICT.\n",
    );
    let chat = Arc::new(ScriptedProvider::new([
        Step::tool(
            "s",
            "subagent",
            json!({"description": "look", "prompt": "Look.", "agent": "reviewer"}),
        ),
        Step::text("done"),
    ]));
    let planner = Arc::new(ScriptedProvider::new([
        Step::tools(&[
            ("w", "write_file", json!({"path": "a.txt", "content": "a"})),
            ("k", "skill", json!({"name": "x"})),
            ("r", "read_file", json!({"path": "README.md"})),
        ]),
        Step::text("looked"),
    ]));
    let small = Arc::new(ScriptedProvider::new([]));
    let s = session_with(
        &fx,
        chat.clone(),
        Limits::default(),
        vec![Arc::new(smith_tools::WriteFile)],
        Arc::new(DenyApprovals),
        None,
    )
    .with_subagents(true);
    let roles = RoleModels {
        subagent: Some(role(&s, "small", small, None)),
        compact: None,
        plan: Some(role(&s, "planner", planner.clone(), None)),
    };
    let mut s = s.with_role_models(roles);
    let (_, events) = run(&mut s, "go").await;

    let offered = &chat.requests()[0];
    let tool = offered.tools.iter().find(|t| t.name == "subagent");
    let tool = tool.expect("subagent tool");
    assert!(tool.description.contains("- reviewer: Reviews a change"));
    assert_eq!(
        tool.input_schema["properties"]["agent"]["enum"],
        json!(["reviewer"])
    );
    assert!(offered.tools.iter().any(|t| t.name == "write_file"));
    assert!(offered.tools.iter().any(|t| t.name == "skill"));

    let asked = planner.requests();
    assert_eq!(asked[0].model, "planner");
    assert!(
        asked[0].system.ends_with("BE STRICT."),
        "{}",
        asked[0].system
    );
    let names: Vec<&str> = asked[0].tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["read_file"]);
    let answers = format!("{:?}", asked[1].messages);
    assert_eq!(answers.matches("unknown tool").count(), 2, "{answers}");
    assert!(!fx.ws.root().join("a.txt").exists());
    assert!(events.iter().any(|e| matches!(e,
        AgentEvent::ToolCall { title, .. } if title == "Subagent reviewer: look")));
    assert!(events.iter().any(|e| matches!(e,
        AgentEvent::Notice { message } if message.contains("telepathy") && !message.contains("read_file"))));
}

/// An agent can't be made up, and one whose role has no model runs on the one for subagents, or the chat's.
#[tokio::test]
async fn a_named_agent_without_a_model_of_its_own_uses_the_usual_one() {
    let fx = fixture(ApprovalMode::Ask);
    agent_file(
        fx.ws.root(),
        "a",
        "---\ndescription: d\nmodel: plan\n---\nA.\n",
    );
    agent_file(
        fx.ws.root(),
        "b",
        "---\ndescription: d\nmodel: chat\n---\nB.\n",
    );
    let call = |agent: &str| {
        Step::tool(
            agent,
            "subagent",
            json!({"description": "x", "prompt": "Do it.", "agent": agent}),
        )
    };
    let chat = Arc::new(ScriptedProvider::new([
        call("nobody"),
        call("a"),
        call("b"),
        Step::text("b's report"),
        Step::text("done"),
    ]));
    let small = Arc::new(ScriptedProvider::new([Step::text("a's report")]));
    let s = session(&fx, chat.clone(), Limits::default()).with_subagents(true);
    let subagent = Some(role(&s, "small", small.clone(), None));
    let mut s = s.with_role_models(RoleModels {
        subagent,
        ..RoleModels::default()
    });
    let (report, _) = run(&mut s, "go").await;
    assert_eq!(report.text, "done");
    assert!(sent(&chat, 1).contains("there are: a, b"));
    assert!(small.requests()[0].system.ends_with("A."));
    assert!(chat.requests()[3].system.ends_with("B."));
}
