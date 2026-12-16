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
