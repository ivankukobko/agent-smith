use std::sync::Arc;

use serde_json::json;
use smith_config::{ApprovalMode, Limits};
use smith_core::{AgentEvent, CancellationToken, Session, StopReason};
use smith_providers::mock::{ScriptedProvider, Step};

use crate::common::{ApproveAll, Fx, fixture, sent, session_with};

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

/// With fresh steps, each round after the first does one to-do item, starting from notes on the work so far
/// instead of the whole conversation, which is kept. A round that finishes an item doesn't use up
/// `max_goal_rounds`.
#[tokio::test]
async fn fresh_steps_do_one_item_each_from_notes() {
    let fx = fixture(ApprovalMode::Ask);
    let list = |a: &str, b: &str, c: &str| {
        json!({"todos": [
            {"content": "write parse_a", "status": a},
            {"content": "write parse_b", "status": b},
            {"content": "write parse_c", "status": c},
        ]})
    };
    let (mut s, provider) = goal_session(
        &fx,
        vec![
            // The planning round ends when the list is written.
            Step::tool("1", "todo_write", list("pending", "pending", "pending")),
            // The model doesn't mark parse_a done: the next round still moves on to parse_b.
            Step::tool(
                "2a",
                "todo_write",
                list("in_progress", "pending", "pending"),
            ),
            Step::text("wrote parse_a"),
            // Marking the round's item done ends the round.
            Step::tool("2", "todo_write", list("completed", "completed", "pending")),
            Step::tool(
                "3",
                "todo_write",
                list("completed", "completed", "completed"),
            ),
            Step::text("all written\n\nGOAL: DONE"),
        ],
        2,
    );
    s.switch_model(
        provider.clone(),
        smith_core::SessionConfig {
            fresh_steps: true,
            images: false,
            ..s.config().clone()
        },
    );
    let (report, events) = goal(&mut s, "write the parsers").await;
    assert_eq!(report.outcome, smith_core::GoalOutcome::Met, "{events:?}");
    // Planning, a round for each item, and one to say it's done.
    assert_eq!(report.rounds, 5);
    assert!(sent(&provider, 0).contains("write a to-do list with todo_write"));
    let requests = provider.requests();
    assert_eq!(
        requests.len(),
        6,
        "no request after the list is written or an item is done"
    );
    for (i, item) in [(1, "parse_a"), (3, "parse_b"), (4, "parse_c")] {
        let messages = &requests[i].messages;
        assert_eq!(
            messages.len(),
            1,
            "only the notes and the prompt: {messages:?}"
        );
        let text = messages[0].text();
        assert!(
            text.starts_with("[agent-smith starts each to-do item"),
            "{text}"
        );
        assert!(
            text.contains(&format!("only this one: write {item}")),
            "{text}"
        );
        assert!(text.contains("- Goal: write the parsers"), "{text}");
        assert!(
            !text.contains("write a to-do list"),
            "round 1's prompt isn't sent: {text}"
        );
    }
    assert!(
        sent(&provider, 4).contains("- [x] write parse_b"),
        "the notes carry the list"
    );
    // Planning: prompt, call, result. parse_a: its prompt joins that result, then a call, a result and an
    // answer. parse_b: prompt, call, result. parse_c and the last round: each prompt joins the result before
    // it, then a call and a result, and the answer.
    assert_eq!(
        s.messages().len(),
        3 + 3 + 3 + 2 + 1,
        "the conversation is whole"
    );
}

/// A step ends as soon as its item is marked completed, so a model that would go on to the next item gets it
/// in a fresh context instead. Steps are told the other items' failing tests are expected.
#[tokio::test]
async fn a_step_ends_when_its_item_is_done() {
    let fx = fixture(ApprovalMode::Ask);
    let list = |a: &str, b: &str| {
        json!({"todos": [
            {"content": "write parse_a", "status": a},
            {"content": "write parse_b", "status": b},
        ]})
    };
    let (mut s, provider) = goal_session(
        &fx,
        vec![
            Step::tool("1", "todo_write", list("pending", "pending")),
            Step::tool("2", "todo_write", list("completed", "pending")),
            Step::tool("3", "todo_write", list("completed", "completed")),
            Step::text("both written\n\nGOAL: DONE"),
        ],
        2,
    );
    s.switch_model(
        provider.clone(),
        smith_core::SessionConfig {
            fresh_steps: true,
            images: false,
            ..s.config().clone()
        },
    );
    let (report, events) = goal(&mut s, "write the parsers").await;
    assert_eq!(report.outcome, smith_core::GoalOutcome::Met, "{events:?}");
    // Planning, a round for each item, and one to say it's done: each of them a single request.
    assert_eq!(report.rounds, 4);
    assert_eq!(provider.requests().len(), 4);
    let step = sent(&provider, 1);
    assert!(step.contains("only this one: write parse_a"), "{step}");
    assert!(step.contains("their tests may still fail"), "{step}");
    assert!(sent(&provider, 2).contains("only this one: write parse_b"));
}

/// A small model given one item in a fresh context often writes a list of just that item. The items it left out
/// stay on the goal's list, so the next step still gets the next item, and the notes still show it open.
#[tokio::test]
async fn a_list_rewritten_to_one_item_keeps_the_rest() {
    let fx = fixture(ApprovalMode::Ask);
    let one = |item: &str| json!({"todos": [{"content": item, "status": "completed"}]});
    let (mut s, provider) = goal_session(
        &fx,
        vec![
            Step::tool(
                "1",
                "todo_write",
                json!({"todos": ["write parse_a", "write parse_b", "write parse_c"]}),
            ),
            Step::tool("2", "todo_write", one("write parse_a")),
            Step::tool("3", "todo_write", one("Write parse_b ")),
            Step::tool("4", "todo_write", one("write parse_c")),
            Step::text("all written\n\nGOAL: DONE"),
        ],
        2,
    );
    s.switch_model(
        provider.clone(),
        smith_core::SessionConfig {
            fresh_steps: true,
            images: false,
            ..s.config().clone()
        },
    );
    let (report, events) = goal(&mut s, "write the parsers").await;
    assert_eq!(report.outcome, smith_core::GoalOutcome::Met, "{events:?}");
    assert_eq!(report.rounds, 5);
    let step = sent(&provider, 2);
    assert!(step.contains("only this one: write parse_b"), "{step}");
    assert!(step.contains("- [x] write parse_a"), "{step}");
    assert!(step.contains("- [ ] write parse_c"), "{step}");
    assert!(sent(&provider, 3).contains("only this one: write parse_c"));
    // The frontends are shown the merged list, not the one item the model wrote.
    assert!(events.iter().any(|e| matches!(
        e,
        smith_core::AgentEvent::Todos { items } if items.len() == 3
            && items[0].status == smith_tools::TodoStatus::Completed
            && items[2].status == smith_tools::TodoStatus::Pending
    )));
}

/// A model that writes a list without its item and starts the next one has moved on: the step ends there, so the
/// next item gets a fresh context, and the left-out item stays open and comes round again.
#[tokio::test]
async fn a_step_ends_when_the_model_moves_on() {
    let fx = fixture(ApprovalMode::Ask);
    let one = |item: &str| json!({"todos": [{"content": item, "status": "completed"}]});
    let (mut s, provider) = goal_session(
        &fx,
        vec![
            Step::tool(
                "1",
                "todo_write",
                json!({"todos": ["write parse_a", "write parse_b", "write parse_c"]}),
            ),
            Step::tool(
                "2",
                "todo_write",
                json!({"todos": [
                    {"content": "write parse_b", "status": "in_progress"},
                    {"content": "write parse_c", "status": "pending"},
                ]}),
            ),
            Step::tool("3", "todo_write", one("write parse_b")),
            Step::tool("4", "todo_write", one("write parse_c")),
            Step::tool("5", "todo_write", one("write parse_a")),
            Step::text("all written\n\nGOAL: DONE"),
        ],
        3,
    );
    s.switch_model(
        provider.clone(),
        smith_core::SessionConfig {
            fresh_steps: true,
            images: false,
            ..s.config().clone()
        },
    );
    let (report, events) = goal(&mut s, "write the parsers").await;
    assert_eq!(report.outcome, smith_core::GoalOutcome::Met, "{events:?}");
    assert_eq!(report.rounds, 6);
    assert_eq!(provider.requests().len(), 6);
    let next = sent(&provider, 2);
    assert!(next.contains("only this one: write parse_b"), "{next}");
    assert!(next.contains("- [ ] write parse_a"), "{next}");
    assert!(sent(&provider, 4).contains("only this one: write parse_a"));
}
