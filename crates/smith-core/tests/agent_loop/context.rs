use std::sync::Arc;

use serde_json::json;
use smith_config::{ApprovalMode, Limits};
use smith_core::{
    AgentEvent, CancellationToken, DenyApprovals, Price, Session, SessionConfig, StopReason,
};
use smith_providers::mock::{ScriptedProvider, Step};
use smith_providers::{ContentBlock, FinishReason, StreamEvent};

use crate::common::{Fx, fixture, result_text, run, session_with, windowed, write_lines};

#[tokio::test]
async fn old_tool_output_is_elided_to_fit_the_window() {
    let fx = fixture(ApprovalMode::Ask);
    for name in ["a.txt", "b.txt", "c.txt"] {
        write_lines(&fx, name, 100);
    }
    // Whole files, past the page size a read would otherwise stop at.
    let read =
        |id: &str, path: &str| Step::tool(id, "read_file", json!({"path": path, "limit": 100}));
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

/// Reads five 100-line files in a 6,000-token window, which needs trimming along the way.
async fn trimmed_session(
    fx: &Fx,
    then: Vec<Step>,
) -> (Session, Arc<ScriptedProvider>, Vec<AgentEvent>) {
    let names = ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"];
    let mut steps = Vec::new();
    for (i, name) in names.iter().enumerate() {
        write_lines(fx, name, 100);
        steps.push(Step::tool(
            &format!("c{i}"),
            "read_file",
            json!({"path": name, "limit": 100}),
        ));
    }
    steps.push(Step::text("done"));
    steps.extend(then);
    let p = Arc::new(ScriptedProvider::new(steps));
    let mut s = windowed(fx, p.clone());
    let (_, events) = run(&mut s, "read them all").await;
    (s, p, events)
}

fn elided(messages: &[smith_providers::Message]) -> usize {
    messages
        .iter()
        .flat_map(|m| &m.content)
        .filter_map(result_text)
        .filter(|r| r.contains("output elided"))
        .count()
}

/// Trimming changes what is sent, never the conversation, which stays whole for `/rewind`, a larger window and
/// saving. Between trims, each request starts the way the one before it did, so a local server can reuse what
/// it computed.
#[tokio::test]
async fn trimming_keeps_the_conversation_and_the_start_of_each_request() {
    let fx = fixture(ApprovalMode::Ask);
    let (mut s, p, events) = trimmed_session(&fx, vec![Step::text("all of it")]).await;
    let trims = events
        .iter()
        .filter(|e| matches!(e, AgentEvent::Notice { message } if message.contains("elided")))
        .count();
    assert!(trims > 0, "{events:?}");
    assert_eq!(elided(s.messages()), 0, "the conversation is whole");
    assert!(elided(&s.context_view().expect("trimmed").sent) > 0);
    // `/context` shows what is sent, which fits; the whole conversation wouldn't.
    let shown = s.context_breakdown();
    assert!(shown.used + shown.reserved <= 6000, "{shown:?}");

    let requests = p.requests();
    let changed_start = requests
        .windows(2)
        .filter(|pair| {
            let (before, after) = (&pair[0].messages, &pair[1].messages);
            after.len() < before.len() || after[..before.len()] != before[..]
        })
        .count();
    assert_eq!(
        changed_start, trims,
        "only a trim changes how a request starts"
    );

    // A larger window gets back what was trimmed.
    s.set_context_window(200_000);
    run(&mut s, "and with more room?").await;
    let last = p.requests().last().expect("sent").messages.clone();
    assert_eq!(elided(&last), 0, "{last:?}");
    assert!(s.context_view().is_none());
}

/// Switching to a model with a larger window brings back what was trimmed for the old one.
#[tokio::test]
async fn a_larger_model_gets_the_whole_conversation() {
    let fx = fixture(ApprovalMode::Ask);
    let (mut s, p, _) = trimmed_session(&fx, vec![Step::text("all of it")]).await;
    assert!(s.context_view().is_some());
    s.switch_model(
        p.clone(),
        SessionConfig {
            context_window: Some(200_000),
            ..s.config().clone()
        },
    );
    run(&mut s, "and now?").await;
    let last = p.requests().last().expect("sent").messages.clone();
    assert_eq!(elided(&last), 0, "{last:?}");
}

/// A resumed session sends what was sent before it was saved, so the server's cache still fits it.
#[tokio::test]
async fn a_resumed_session_sends_what_it_sent_before() {
    let fx = fixture(ApprovalMode::Ask);
    let (s, p, _) = trimmed_session(&fx, vec![]).await;
    let before = p.requests().last().expect("sent").messages.clone();
    let view = s.context_view().cloned().expect("trimmed");

    let p2 = Arc::new(ScriptedProvider::new([Step::text("resumed")]));
    let mut resumed = windowed(&fx, p2.clone());
    resumed.restore(s.messages().to_vec(), s.prompt_marks().to_vec());
    resumed.restore_view(Some(view.clone()));
    run(&mut resumed, "go on").await;
    let sent = &p2.requests()[0].messages;
    assert_eq!(sent[..before.len() - 1], before[..before.len() - 1]);
    assert!(elided(sent) > 0);

    // A view saved with another conversation is ignored.
    let mut other = windowed(&fx, Arc::new(ScriptedProvider::new([])));
    other.restore(s.messages()[..2].to_vec(), Vec::new());
    other.restore_view(Some(view));
    assert!(other.context_view().is_none());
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
    write_lines(&fx, "long.txt", 400); // ~25 KB as numbered lines; the cap is about 8 KB, a page about 2 KB
    let p = Arc::new(ScriptedProvider::new([
        Step::tool("c1", "read_file", json!({"path": "long.txt", "limit": 400})),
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

/// Without a limit, a read on a small window is a page of whole lines that says where to continue, not a file
/// with its middle cut out, which hid the bug a small model was looking for in the evals.
#[tokio::test]
async fn reads_are_paged_to_the_window() {
    let fx = fixture(ApprovalMode::Ask);
    write_lines(&fx, "long.txt", 400);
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
    assert!(result.len() < 3000, "{}", result.len());
    assert!(!result.contains("omitted"), "{result}");
    let lines: Vec<&str> = result.lines().collect();
    assert!(lines[0].ends_with("long.txt line 0001 ----------------------------------------"));
    let footer = lines.last().expect("footer");
    let shown = lines.len() - 1;
    assert!(shown > 10, "{result}");
    assert_eq!(
        *footer,
        format!(
            "(lines 1-{shown} of 400; continue with offset {})",
            shown + 1
        )
    );
}

/// `/compact` sends the model's summary in place of the conversation from then on, keeping the to-do list.
/// The conversation itself stays, so earlier prompts can still be rewound to. Failing changes nothing.
#[tokio::test]
async fn compaction_sends_a_summary_and_keeps_the_conversation() {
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
        Step::text("again"),
        Step::text("from the start"),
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
    assert!(s.context_view().is_none(), "unchanged after a failure");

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
    assert_eq!(s.messages(), before, "the conversation is kept");
    let view = s.context_view().expect("a summary is sent instead");
    assert_eq!(view.sent.len(), 3, "summary, the to-do call and its result");
    assert!(
        matches!(&view.sent[0].content[0], ContentBlock::Text { text } if text.contains("compacted") && text.ends_with("a.rs was read."))
    );
    assert_eq!(s.todos()[0].content, "fix the parser");
    assert_eq!(
        s.prompt_marks().len(),
        1,
        "the prompt can still be rewound to"
    );
    assert!(events.iter().any(|e| matches!(e, AgentEvent::Usage { .. })));

    let (report, _) = run(&mut s, "go on").await;
    assert_eq!(report.text, "carrying on");
    let sent = &provider.requests()[4].messages;
    assert_eq!(
        sent.len(),
        3,
        "the next prompt joins the to-do result: {sent:?}"
    );

    // Back to "go on": the summary is still what comes before it.
    s.rewind(1, true, false).expect("rewind");
    run(&mut s, "go on again").await;
    let sent = &provider.requests()[5].messages;
    assert_eq!(sent.len(), 3, "{sent:?}");
    assert!(
        matches!(&sent[0].content[0], ContentBlock::Text { text } if text.contains("compacted")),
        "{sent:?}"
    );

    // Back past the compaction: the whole conversation from there is sent again.
    s.rewind(0, true, false).expect("rewind");
    assert!(s.context_view().is_none());
    run(&mut s, "start over").await;
    let sent = &provider.requests()[6].messages;
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(
        matches!(&sent[0].content[0], ContentBlock::Text { text } if text == "start over"),
        "{sent:?}"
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

/// Packing replaces the earlier turns with notes smith writes itself, with no request to the model, and keeps
/// the conversation whole. Between packs, each request starts the way the one before it did.
#[tokio::test]
async fn packing_writes_notes_without_asking_the_model() {
    let fx = fixture(ApprovalMode::Ask);
    let names = ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt", "f.txt"];
    let mut steps = Vec::new();
    for (i, name) in names.iter().enumerate() {
        write_lines(&fx, name, 60);
        steps.push(Step::tool(
            &format!("c{i}"),
            "read_file",
            json!({"path": name}),
        ));
    }
    steps.push(Step::text("read them"));
    let provider = Arc::new(ScriptedProvider::new(steps.clone()));
    let mut s = windowed(&fx, provider.clone());
    s.switch_model(
        provider.clone(),
        SessionConfig {
            auto_compact_at: Some(60),
            pack: true,
            ..s.config().clone()
        },
    );
    let (report, events) = run(&mut s, "read all six files").await;
    assert_eq!(report.text, "read them");
    assert!(
        events.iter().any(|e| matches!(e,
            AgentEvent::Notice { message } if message.starts_with("packed "))),
        "{events:?}"
    );
    let requests = provider.requests();
    assert_eq!(requests.len(), steps.len(), "no request for a summary");
    let notes = requests.last().expect("a request").messages[0].text();
    assert!(notes.starts_with("[Earlier turns were packed"), "{notes}");
    assert!(notes.contains("- read all six files"), "{notes}");
    assert!(notes.contains("- a.txt"), "{notes}");
    assert_eq!(
        s.messages().len(),
        1 + 2 * names.len() + 1,
        "the conversation is whole"
    );
    // Only a pack changes how requests start.
    let packs = requests
        .windows(2)
        .filter(|w| w[0].messages[0].text() != w[1].messages[0].text())
        .count();
    let notices = events
        .iter()
        .filter(|e| matches!(e, AgentEvent::Notice { message } if message.starts_with("packed ")))
        .count();
    assert_eq!(packs, notices, "{events:?}");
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

#[tokio::test]
async fn the_breakdown_follows_the_conversation_and_changes_nothing() {
    use smith_core::PartKind;

    let fx = fixture(ApprovalMode::Ask);
    write_lines(&fx, "a.txt", 100);
    let p = Arc::new(ScriptedProvider::new([
        Step::tool("c1", "read_file", json!({"path": "a.txt"})),
        Step::text("done"),
    ]));
    let mut s = windowed(&fx, p.clone());

    let before = s.context_breakdown();
    let window = before.window.expect("a window");
    assert!(before.part(PartKind::SystemPrompt).is_some());
    assert!(
        before
            .part(PartKind::Tools)
            .expect("tools")
            .items
            .iter()
            .any(|i| i.name == "read_file")
    );
    assert!(before.part(PartKind::Prompts).is_none(), "nothing said yet");
    assert!(before.part(PartKind::ToolResults).is_none());
    assert!(!before.calibrated);

    run(&mut s, "the question").await;
    let after = s.context_breakdown();
    assert_eq!(after.window, Some(window));
    let results = after.part(PartKind::ToolResults).expect("a tool result");
    assert_eq!(results.items[0].name, "read_file");
    assert!(after.part(PartKind::ToolCalls).is_some());
    assert!(after.used > before.used);
    // Asking changed nothing: the same session reports the same again, and sent nothing.
    assert_eq!(s.context_breakdown(), after);
    assert_eq!(p.requests().len(), 2);
}

/// Makes ten tool calls with new arguments each turn, for `calls` turns, then answers; asked for a summary (a request
/// without tools), gives one.
#[derive(Debug)]
struct Busy {
    calls: usize,
    sent: std::sync::Mutex<Vec<smith_providers::ChatRequest>>,
}

impl smith_providers::LlmProvider for Busy {
    fn name(&self) -> &str {
        "busy"
    }

    fn stream(&self, request: smith_providers::ChatRequest) -> smith_providers::EventStream {
        use futures_util::StreamExt;
        let summary = request.tools.is_empty();
        let mut sent = self.sent.lock().expect("lock");
        sent.push(request);
        let made = sent.iter().filter(|r| !r.tools.is_empty()).count();
        let step = if summary {
            Step::text("summary: the files were looked for")
        } else if made <= self.calls {
            let calls: Vec<(String, serde_json::Value)> = (0..10)
                .map(|i| {
                    (
                        format!("c{made}-{i}"),
                        json!({"pattern": format!("missing-{made}-{i}-*.txt")}),
                    )
                })
                .collect();
            let calls: Vec<(&str, &str, serde_json::Value)> = calls
                .iter()
                .map(|(id, input)| (id.as_str(), "glob", input.clone()))
                .collect();
            Step::tools(&calls)
        } else {
            Step::text("done")
        };
        let Step::Events(events) = step else {
            unreachable!("text and tool steps are events")
        };
        futures_util::stream::iter(events.into_iter().map(Ok)).boxed()
    }
}

/// With `compact_when_full`, a prompt whose conversation stops fitting midway (here: the stubs left by many
/// small calls, next to a long prompt that can't be elided) is compacted and goes on, instead of stopping.
#[tokio::test]
async fn a_conversation_that_stops_fitting_midway_is_compacted_and_goes_on() {
    let fx = fixture(ApprovalMode::Ask);
    let prompt = format!("find the files {}", "q".repeat(12_000));
    let session = |compact_when_full: bool| {
        let busy = Arc::new(Busy {
            calls: 40,
            sent: std::sync::Mutex::default(),
        });
        let mut s = windowed(&fx, Arc::new(ScriptedProvider::new([])));
        s.switch_model(
            busy.clone(),
            SessionConfig {
                compact_when_full,
                pack: false,
                ..s.config().clone()
            },
        );
        (s, busy)
    };

    let (mut s, _) = session(false);
    let (report, _) = run(&mut s, &prompt).await;
    assert_eq!(
        report.stop,
        StopReason::LimitReached {
            limit: "context_window".into()
        },
        "without compact_when_full the prompt stops"
    );

    let (mut s, busy) = session(true);
    let (report, events) = run(&mut s, &prompt).await;
    assert_eq!(report.stop, StopReason::EndTurn, "{events:?}");
    assert_eq!(report.text, "done");
    assert!(
        events.iter().any(|e| matches!(e,
            AgentEvent::Notice { message } if message.contains("compacting it to go on"))),
        "{events:?}"
    );
    let sent = busy.sent.lock().expect("lock");
    let after = sent
        .iter()
        .skip_while(|r| !r.tools.is_empty())
        .nth(1)
        .expect("a request after the summary");
    assert!(
        after.messages[0]
            .text()
            .contains("the files were looked for"),
        "the work goes on from the summary"
    );
}

fn counted(text: &str, thinking: usize, input_tokens: u64) -> Step {
    use smith_providers::{FinishReason, StreamEvent, Usage};
    let mut events = vec![StreamEvent::TextDelta(text.into())];
    if thinking > 0 {
        events.insert(
            0,
            StreamEvent::Thinking(ContentBlock::Thinking {
                thinking: "hm ".repeat(thinking / 3),
                signature: "s".into(),
            }),
        );
    }
    events.push(StreamEvent::Usage(Usage {
        input_tokens,
        output_tokens: 5,
        ..Usage::default()
    }));
    events.push(StreamEvent::Finish(FinishReason::EndTurn));
    Step::Events(events)
}

/// The reasoning dropped when the conversation is trimmed isn't sent, so it doesn't count when the estimate is
/// fitted to the server's own figure.
#[tokio::test]
async fn the_estimate_is_learned_from_what_was_sent() {
    let fx = fixture(ApprovalMode::Ask);
    let provider = Arc::new(ScriptedProvider::new([
        counted("one", 9000, 0),
        counted("two", 0, 1000),
    ]));
    let mut s = windowed(&fx, provider);
    run(&mut s, &"long request ".repeat(900)).await;
    run(&mut s, "2").await;
    assert!(s.context_view().is_some(), "trimmed");
    let used = s.context_breakdown().used;
    assert!((900..=1100).contains(&used), "{used} of 1000");
}

/// The same with a server that doesn't report how many tokens it was sent.
#[tokio::test]
async fn a_larger_loaded_context_counts_without_reported_usage() {
    let fx = fixture(ApprovalMode::Ask);
    let provider = Arc::new(ScriptedProvider::new(["1", "2", "3", "4", "5"].map(|t| {
        Step::Events(vec![
            StreamEvent::TextDelta(t.into()),
            StreamEvent::Finish(FinishReason::EndTurn),
        ])
    })));
    let answers = [6000, 6000, 6000, 6000, 64_000].map(Some);
    let probe = Loaded(std::sync::Mutex::new(answers.into()));
    let mut s = windowed(&fx, provider.clone()).with_context_probe(Arc::new(probe), None);
    let long = "long request ".repeat(600);
    for _ in 0..4 {
        run(&mut s, &long).await;
    }
    assert!(s.context_view().is_some(), "trimmed to 6000");
    run(&mut s, "last").await;
    assert_eq!(provider.requests()[4].messages[0].text(), long);
}

/// A model loaded again with a larger context gets back what was trimmed for the smaller one.
#[tokio::test]
async fn a_larger_loaded_context_brings_back_what_was_trimmed() {
    let fx = fixture(ApprovalMode::Ask);
    let provider = Arc::new(ScriptedProvider::new(
        ["1", "2", "3", "4", "5"].map(Step::text),
    ));
    let answers = [6000, 6000, 6000, 6000, 64_000].map(Some);
    let probe = Loaded(std::sync::Mutex::new(answers.into()));
    let mut s = windowed(&fx, provider.clone()).with_context_probe(Arc::new(probe), None);
    let long = "long request ".repeat(600);
    for _ in 0..4 {
        run(&mut s, &long).await;
    }
    assert!(s.context_view().is_some(), "trimmed to 6000");
    run(&mut s, "last").await;
    let sent = provider.requests()[4].messages[0].text();
    assert_eq!(sent, long);
}
