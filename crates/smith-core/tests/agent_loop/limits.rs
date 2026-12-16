use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use smith_config::{ApprovalMode, Limits};
use smith_core::{AgentEvent, CancellationToken, DenyApprovals, Price, StopReason};
use smith_policy::ToolKind;
use smith_providers::mock::{ScriptedProvider, Step};
use smith_providers::{ContentBlock, ProviderError, Role};
use smith_tools::{Tool, ToolResult, Workspace};

use crate::common::{assert_roles_alternate, fixture, last_results, run, session, session_with};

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
