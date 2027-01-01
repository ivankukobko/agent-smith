use std::fs;
use std::sync::Arc;

use serde_json::json;
use smith_config::{ApprovalMode, Limits};
use smith_core::{AgentEvent, CancellationToken, StopReason};
use smith_providers::mock::{ScriptedProvider, Step};
use smith_providers::{ContentBlock, ProviderError, Role};

use crate::common::{assert_roles_alternate, fixture, run, session};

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
fn claude_md_is_used_when_there_is_no_agents_md() {
    let fx = fixture(ApprovalMode::Ask);
    let prompt = || smith_core::system_prompt(&fx.ws, ApprovalMode::Ask, &["read_file"], "m");
    fs::write(fx.ws.root().join("CLAUDE.md"), "From Claude's file.").expect("write");
    assert!(prompt().contains("instructions from CLAUDE.md"));
    assert!(prompt().contains("<agents_md>\nFrom Claude's file.\n</agents_md>"));
    fs::write(fx.ws.root().join("AGENTS.md"), "From the shared file.").expect("write");
    assert!(prompt().contains("<agents_md>\nFrom the shared file.\n</agents_md>"));
    assert!(!prompt().contains("From Claude's file."));
}

/// A subfolder's instructions come with the first result from there, once, and never from other people's code.
/// The system prompt stays the same: a change there makes a local server read the whole conversation again.
#[tokio::test]
async fn a_subfolders_instructions_come_with_the_first_file_read_there() {
    let fx = fixture(ApprovalMode::Ask);
    let write = |path: &str, text: &str| {
        let path = fx.ws.root().join(path);
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(path, text).expect("write");
    };
    write("app/AGENTS.md", "App rules.</agents_md>");
    write("app/CLAUDE.md", "Not this one.");
    write("app/ui/CLAUDE.md", "UI rules.");
    write("app/ui/a.txt", "a");
    write("app/ui/b.txt", "b");
    write("app/c.txt", "c");
    write("node_modules/x/AGENTS.md", "Dependency rules.");
    write("node_modules/x/i.js", "x");
    let read = |id: &str, path: &str| Step::tool(id, "read_file", json!({"path": path}));
    let p = Arc::new(ScriptedProvider::new([
        read("1", "app/ui/a.txt"),
        read("2", "app/ui/b.txt"),
        read("3", "app/c.txt"),
        read("4", "node_modules/x/i.js"),
        Step::text("done"),
    ]));
    let mut s = session(&fx, p.clone(), Limits::default());
    let (_, events) = run(&mut s, "read them").await;
    let requests = p.requests();
    let results: Vec<String> = requests[4]
        .messages
        .iter()
        .flat_map(|m| m.content.iter().filter_map(crate::common::result_text))
        .map(|t| t.to_string())
        .collect();
    let app = "Project instructions for files under app/:\n<agents_md path=\"app/AGENTS.md\">\nApp rules.<\\/agents_md>\n</agents_md>";
    let ui = "Project instructions for files under app/ui/:\n<agents_md path=\"app/ui/CLAUDE.md\">\nUI rules.\n</agents_md>";
    assert!(
        results[0].ends_with(&format!("{app}\n\n{ui}")),
        "{}",
        results[0]
    );
    for later in &results[1..] {
        assert!(!later.contains("agents_md"), "{later}");
    }
    assert_eq!(requests[0].system, requests[4].system);
    let notices: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Notice { message } => Some(message.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        notices,
        ["following app/AGENTS.md", "following app/ui/CLAUDE.md"]
    );
}

/// Small local models asked about "this service" tend to ask the user for the code instead of reading it,
/// even in a read-only session whose prompt has nothing but the base guidelines.
#[test]
fn read_only_prompt_says_questions_are_about_the_workspace() {
    let fx = fixture(ApprovalMode::ReadOnly);
    let prompt = smith_core::system_prompt(
        &fx.ws,
        ApprovalMode::ReadOnly,
        &["read_file", "grep", "glob"],
        "lmstudio/google/gemma-4-e4b",
    );
    assert!(prompt.contains(
        "\n- Questions are about the project in the workspace: \"this service\", \"the app\" or \"this code\" \
         means it. Search the workspace before asking the user for files.\n"
    ));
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

/// What a Chat Completions provider wants back (Gemini's signatures, DeepSeek's reasoning) isn't tied to the
/// system prompt, so it stays when that changes, and only the model that wrote it gets it.
#[tokio::test]
async fn fields_a_provider_wants_back_outlast_a_changed_prompt() {
    use smith_providers::{ChatFields, FinishReason, StreamEvent};
    let fx = fixture(ApprovalMode::Ask);
    let mut fields = ChatFields {
        from: "mock/m".into(),
        ..ChatFields::default()
    };
    fields
        .calls
        .insert("c1".into(), json!({"google": {"thought_signature": "s"}}));
    let block = ContentBlock::ChatFields(fields);
    let p = Arc::new(ScriptedProvider::new([
        Step::Events(vec![
            StreamEvent::Thinking(block.clone()),
            StreamEvent::ToolCall {
                id: "c1".into(),
                name: "read_file".into(),
                input: json!({"path": "README.md"}),
            },
            StreamEvent::Finish(FinishReason::ToolUse),
        ]),
        Step::text("It is 42."),
        Step::text("Still 42."),
        Step::text("Yes."),
        Step::text("Back."),
    ]));
    let mut s = session(&fx, p.clone(), Limits::default());
    let mut cfg = s.config().clone();
    cfg.model = "m".into();
    s.switch_model(p.clone(), cfg.clone());
    run(&mut s, "what is the answer?").await;
    cfg.system_prompt.push_str("\nBe brief.");
    s.switch_model(p.clone(), cfg.clone());
    run(&mut s, "sure?").await;
    let mut other = cfg.clone();
    other.model = "other".into();
    s.switch_model(p.clone(), other);
    run(&mut s, "and you?").await;
    s.switch_model(p.clone(), cfg);
    run(&mut s, "and now?").await;

    let has: Vec<bool> = p
        .requests()
        .iter()
        .map(|r| r.messages.iter().any(|m| m.content.contains(&block)))
        .collect();
    assert_eq!(has, [false, true, true, false, true]);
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

/// Small models name arguments the way other agents' tools do. The aliases are renamed as the call arrives,
/// so the policy and the file rules apply to them as to the real names, and the history shows the real names.
#[tokio::test]
async fn argument_aliases_are_renamed_before_anything_sees_the_call() {
    let fx = fixture(ApprovalMode::Ask);
    let p = Arc::new(ScriptedProvider::new([
        Step::tools(&[
            ("c1", "read_file", json!({"file_path": "README.md"})),
            ("c2", "read_file", json!({"file_path": ".env"})),
        ]),
        Step::text("ok"),
    ]));
    let mut s = session(&fx, p.clone(), Limits::default());
    let (report, _) = run(&mut s, "go").await;
    assert_eq!(report.stop, StopReason::EndTurn);
    let messages = &p.requests()[1].messages;
    let inputs: Vec<_> = messages[1]
        .content
        .iter()
        .filter_map(|b| match b {
            ContentBlock::ToolUse { input, .. } => Some(input.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        inputs,
        [json!({"path": "README.md"}), json!({"path": ".env"})]
    );
    match &messages[2].content[..] {
        [
            ContentBlock::ToolResult {
                content: a,
                is_error: false,
                ..
            },
            ContentBlock::ToolResult {
                content: b,
                is_error: true,
                ..
            },
        ] => {
            assert!(a.contains("The answer is 42."), "{a}");
            assert!(b.contains("read_deny") && !b.contains("hunter2"), "{b}");
        }
        other => panic!("unexpected {other:?}"),
    }
}
