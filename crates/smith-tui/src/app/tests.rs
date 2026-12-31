use serde_json::json;
use smith_core::{AgentEvent, StopReason, TurnReport};

use super::commands::context_tokens;
use super::*;

#[test]
fn reload_takes_a_context_size() {
    assert_eq!(context_tokens(""), Ok(None));
    assert_eq!(context_tokens("16384"), Ok(Some(16384)));
    assert_eq!(context_tokens("16K"), Ok(Some(16384)));
    assert!(context_tokens("lots").is_err());
    assert!(context_tokens("0").is_err());
    assert!(context_tokens("16").is_err(), "too small to be a context");
}

#[test]
fn a_failed_request_says_how_to_start_a_local_server() {
    let status = Status {
        model: "lmstudio/google/gemma".into(),
        ..Status::default()
    };
    let mut app = App::new(status.clone());
    app.finished(Err(
        "network error: error sending request: tcp connect error: Connection refused (os error 61)"
            .into(),
    ));
    assert!(
        app.entries
            .iter()
            .any(|e| matches!(e, Entry::Notice(n) if n.contains("lms server start"))),
        "{:#?}",
        app.entries
    );
    let mut other = App::new(status);
    other.finished(Err("invalid api key".into()));
    assert!(
        !other
            .entries
            .iter()
            .any(|e| matches!(e, Entry::Notice(n) if n.contains("lms"))),
        "{:#?}",
        other.entries
    );
}

#[test]
fn deleting_a_saved_conversation_asks_first() {
    let mut app = App {
        session_ids: vec!["1-a".into(), "2-b".into()],
        picker_kind: PickerKind::Session,
        ..App::default()
    };
    let choices = vec![Choice::new("1", "a"), Choice::new("2", "b")];
    app.picker = Some(Picker::new("Resume", "", choices.clone()).with_delete_key());
    assert_eq!(app.handle_key(key(KeyCode::Char('d'))), Action::None);
    assert!(
        app.picker
            .as_ref()
            .is_some_and(|p| p.title == "Delete this conversation?")
    );
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Action::DeleteSession("1-a".into())
    );
    // "No" keeps it, and the list isn't touched.
    app.session_ids = vec!["1-a".into(), "2-b".into()];
    app.picker_kind = PickerKind::Session;
    app.picker = Some(Picker::new("Resume", "", choices).with_delete_key());
    app.handle_key(key(KeyCode::Char('d')));
    app.handle_key(key(KeyCode::Down));
    assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::None);
}

#[test]
fn closing_a_working_chat_asks_first() {
    let mut app = App {
        busy: true,
        ..App::default()
    };
    app.ask_close();
    assert!(app.picker.is_some(), "the confirmation shows");
    assert_eq!(app.handle_key(key(KeyCode::Down)), Action::None);
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Action::None,
        "no keeps it"
    );
    app.ask_close();
    assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::CloseChat);
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

fn typed(app: &mut App, text: &str) {
    for c in text.chars() {
        app.handle_key(key(KeyCode::Char(c)));
    }
}

/// After `/model`, the status line measures the context against the new model's window, not the old one's,
/// and keeps what was spent.
#[test]
fn a_model_switch_moves_the_context_meter_to_the_new_window() {
    let usage = |context_tokens, context_window| AgentEvent::Usage {
        usage: smith_providers::Usage {
            input_tokens: 4000,
            output_tokens: 100,
            ..Default::default()
        },
        cost_usd: Some(0.5),
        context_tokens,
        context_window,
        speed: None,
    };
    let mut app = App::default();
    app.on_event(usage(4000, Some(1_000_000)));
    assert_eq!(app.status.context, Some((4000, Some(1_000_000))));

    app.switched_model("lmstudio/gemma".into(), None, Some(8192));
    assert_eq!(app.status.model, "lmstudio/gemma");
    assert_eq!(app.status.context, Some((4000, Some(8192))));
    assert_eq!(app.status.cost_usd, Some(0.5), "spent stays spent");

    // A server that reports no usage still brings the window it loaded the model with.
    app.on_event(usage(0, Some(16384)));
    assert_eq!(app.status.context, Some((4000, Some(16384))));
}

#[test]
fn command_palette_search_queued_bar_and_deny_with_feedback() {
    let mut app = App::default();
    // Ctrl+P opens command palette in immediate filter mode; typing "mode: plan" switches mode.
    assert_eq!(app.handle_key(ctrl('p')), Action::None);
    assert!(app.picker.as_ref().is_some_and(|p| p.filtering));
    typed(&mut app, "mode: plan");
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Action::SetMode(Mode::Plan, Mode::Approval(ApprovalMode::Ask))
    );
    assert_eq!(app.status.mode, Mode::Plan);

    // Ctrl+F activates transcript search; typing updates query; Esc clears.
    app.handle_key(ctrl('f'));
    assert!(app.search.active);
    typed(&mut app, "needle");
    assert_eq!(app.search.query, "needle");
    app.handle_key(key(KeyCode::Esc));
    assert!(!app.search.active && app.search.query.is_empty());

    // Queued prompts can be dropped with Alt+X or pulled back into input with Alt+Up.
    app.busy = true;
    typed(&mut app, "first queued");
    app.handle_key(key(KeyCode::Enter));
    typed(&mut app, "second queued");
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(app.queued.len(), 2);
    app.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT));
    assert_eq!(app.queued, ["first queued"]);
    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
    assert!(app.queued.is_empty());
    assert_eq!(app.input, "first queued");
    app.set_input(String::new());
    app.busy = false;

    // Live streaming tool output updates preview while running.
    app.on_event(AgentEvent::ToolCall {
        id: "s1".into(),
        name: "shell".into(),
        input: json!({}),
        title: "Run cargo test".into(),
        activity: smith_core::Activity::Execute,
        locations: vec![],
        preview: None,
        change: None,
    });
    app.on_event(AgentEvent::ToolOutputDelta {
        id: "s1".into(),
        text: "line 1\nline 2\nline 3\nline 4\nline 5\n".into(),
    });
    assert!(matches!(
        app.entries.last(),
        Some(Entry::Tool { state: ToolState::Running, preview, output, .. })
        if preview.contains("line 5") && output.contains("line 1")
    ));

    // Approval popup `[f]` collects inline feedback and attaches it to denial.
    app.pending = Some(Pending::new(ApprovalRequest {
        id: "a1".into(),
        tool: "shell".into(),
        title: "Run rm -rf".into(),
        input: json!({}),
        reason: "commands ask".into(),
        scope: None,
        preview: None,
        unsandboxed: false,
    }));
    assert_eq!(app.handle_key(key(KeyCode::Char('f'))), Action::None);
    assert!(app.pending.as_ref().is_some_and(|p| p.feedback_open));
    typed(&mut app, "use cargo clean");
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Action::Answer {
            allow: false,
            always: false,
            feedback: Some("use cargo clean".into()),
        }
    );
    assert!(matches!(
        app.entries.last(),
        Some(Entry::Notice(n)) if n.contains("denied: Run rm -rf (use cargo clean)")
    ));
}

#[test]
fn copy_history_search_panel_resize_and_editor_actions() {
    let mut app = App::default();
    app.load_history(vec![
        "fix parser bug".into(),
        "add unit tests\nfor auth".into(),
    ]);
    // Ctrl+R opens history search in immediate filter mode; typing filters and Enter loads it.
    assert_eq!(app.handle_key(ctrl('r')), Action::None);
    assert!(app.picker.as_ref().is_some_and(|p| p.filtering));
    typed(&mut app, "auth");
    assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::None);
    assert_eq!(app.input, "add unit tests\nfor auth");

    // Ctrl+G asks to open $EDITOR.
    assert_eq!(app.handle_key(ctrl('g')), Action::OpenEditor);

    // Alt+[ / Alt+] and `/panel 44` resize the panel.
    assert_eq!(
        app.handle_key(KeyEvent::new(KeyCode::Char(']'), KeyModifiers::ALT)),
        Action::ResizePanel(PanelResize::Delta(4))
    );
    assert_eq!(
        app.handle_key(KeyEvent::new(KeyCode::Char('['), KeyModifiers::ALT)),
        Action::ResizePanel(PanelResize::Delta(-4))
    );
    app.set_input("/panel 44".into());
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Action::ResizePanel(PanelResize::Set(44))
    );

    // `/copy` copies last reply, `/copy code` copies last fenced block, Viewer `c` copies viewer text.
    app.entries.push(Entry::Assistant(
        "Here:\n```rust\nlet x = 1;\n```\nDone.".into(),
    ));
    app.set_input("/copy".into());
    assert!(matches!(
        app.handle_key(key(KeyCode::Enter)),
        Action::Copy { text, .. } if text.contains("let x = 1;")
    ));
    app.set_input("/copy code".into());
    assert!(matches!(
        app.handle_key(key(KeyCode::Enter)),
        Action::Copy { text, label } if text == "let x = 1;" && label.contains("rust")
    ));

    app.show("Diff", true, "+hello\n-world");
    assert!(matches!(
        app.handle_key(key(KeyCode::Char('c'))),
        Action::Copy { text, .. } if text == "+hello\n-world"
    ));

    // Ctrl+T toggles reasoning globally.
    assert!(!app.show_reasoning);
    app.handle_key(key(KeyCode::Esc));
    app.handle_key(ctrl('t'));
    assert!(app.show_reasoning);
}

#[test]
fn multiline_navigation_and_readline_editing() {
    let alt = |code| KeyEvent::new(code, KeyModifiers::ALT);
    let mut app = App::default();
    typed(&mut app, "first line");
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
    typed(&mut app, "second");
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
    typed(&mut app, "third line here");

    // Up moves from line 2 (col 15) to line 1 (clamped to col 6), then to line 0 (col 6).
    app.handle_key(key(KeyCode::Up));
    assert_eq!(app.cursor, "first line\nsecond".chars().count());
    app.handle_key(key(KeyCode::Up));
    assert_eq!(app.cursor, 6);
    app.handle_key(key(KeyCode::Down));
    assert_eq!(app.cursor, "first line\nsecond".chars().count());
    app.handle_key(key(KeyCode::Down));
    assert_eq!(app.cursor, "first line\nsecond\nthird ".chars().count());

    // Ctrl+A / Ctrl+E stay on the current logical line.
    app.handle_key(ctrl('a'));
    assert_eq!(app.cursor, "first line\nsecond\n".chars().count());
    app.handle_key(ctrl('e'));
    assert_eq!(app.cursor, app.input.chars().count());

    // Ctrl+W deletes a word backward; Alt+B jumps backward; Ctrl+K kills to end of line.
    app.handle_key(ctrl('w'));
    assert_eq!(app.input, "first line\nsecond\nthird line ");
    app.handle_key(alt(KeyCode::Char('b')));
    app.handle_key(ctrl('k'));
    assert_eq!(app.input, "first line\nsecond\nthird ");

    // Ctrl+U kills only to the start of the current line, leaving earlier lines intact.
    app.handle_key(ctrl('u'));
    assert_eq!(app.input, "first line\nsecond\n");

    // Word-jump and delete-forward on path separators.
    app.set_input("src/app.rs test".into());
    app.cursor = 0;
    app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL));
    assert_eq!(app.cursor, 3, "stops after `src`");
    app.handle_key(alt(KeyCode::Char('d')));
    assert_eq!(app.input, "srcapp.rs test", "deletes `/` separator");
    app.handle_key(KeyEvent::new(KeyCode::Delete, KeyModifiers::CONTROL));
    assert_eq!(app.input, "src.rs test", "deletes `app`");
    app.handle_key(alt(KeyCode::Backspace));
    assert_eq!(app.input, ".rs test", "deletes `src` backward");
}

#[test]
fn editing_and_history() {
    let mut app = App::default();
    typed(&mut app, "héllo");
    app.handle_key(key(KeyCode::Left));
    app.handle_key(key(KeyCode::Backspace));
    assert_eq!(app.input, "hélo");
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
    typed(&mut app, "x");
    assert_eq!(app.input, "hél\nxo");
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Action::Submit("hél\nxo".into())
    );
    assert!(app.busy && app.input.is_empty());
    // Busy: Enter queues the prompt, Ctrl+C cancels.
    typed(&mut app, "next");
    assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::None);
    assert_eq!(app.queued, ["next"]);
    assert!(app.input.is_empty());
    assert_eq!(app.handle_key(ctrl('c')), Action::Cancel);
    app.finished(Err("boom".into()));
    // It failed, so the queued prompt is back in the input rather than sent.
    assert!(app.entries.contains(&Entry::Error("boom".into())));
    assert_eq!(app.input, "next");
    assert!(app.queued.is_empty() && app.next_queued().is_none());
    // Idle: Ctrl+C clears the input, then quits.
    assert_eq!(app.handle_key(ctrl('c')), Action::None);
    assert!(app.input.is_empty());
    // History has the queued prompt too, newest first.
    app.handle_key(key(KeyCode::Up));
    assert_eq!(app.input, "next");
    app.handle_key(key(KeyCode::Up));
    assert_eq!(app.input, "hél\nxo");
    app.handle_key(key(KeyCode::Down));
    app.handle_key(key(KeyCode::Down));
    assert!(app.input.is_empty());
    assert_eq!(app.handle_key(ctrl('c')), Action::Quit);
}

#[test]
fn queued_prompts_run_after_a_finished_one() {
    let mut app = App::default();
    typed(&mut app, "first");
    app.handle_key(key(KeyCode::Enter));
    typed(&mut app, "second");
    app.handle_key(key(KeyCode::Enter));
    assert!(
        matches!(app.toasts.back(), Some(t) if t.message.contains("queued") && t.message.contains("second"))
    );
    assert_eq!(app.next_queued(), None, "busy");
    app.finished(Ok(TurnReport {
        stop: StopReason::EndTurn,
        text: "ok".into(),
        turns: 1,
        tool_calls: 0,
        usage: smith_core::Usage::default(),
        cost_usd: None,
        duration_ms: 1,
    }));
    assert_eq!(app.next_queued(), Some("second".into()));
    assert!(app.busy);
    assert_eq!(app.entries.last(), Some(&Entry::User("second".into())));

    // `!command` while idle runs it; while busy, it waits.
    app.busy = false;
    typed(&mut app, "!ls -la");
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Action::Shell("ls -la".into())
    );
    assert!(app.busy);
    typed(&mut app, "!pwd");
    assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::None);
    assert_eq!(app.input, "!pwd");
}

fn custom(name: &str, hint: Option<&str>) -> smith_core::CustomCommand {
    smith_core::CustomCommand {
        name: name.into(),
        description: format!("does {name}"),
        argument_hint: hint.map(str::to_owned),
        template: "x".into(),
        source: smith_core::CommandSource::Project,
        path: format!(".agent-smith/commands/{name}.md").into(),
    }
}

#[test]
fn custom_commands_complete_run_and_never_shadow_built_ins() {
    let mut app = App::default();
    let commands = smith_core::Commands {
        commands: vec![
            custom("review", Some("<file>")),
            custom("standup", None),
            custom("model", None),
        ],
        problems: vec!["bad.md: the prompt is empty".into()],
    };
    app.set_commands(commands.clone());
    let names: Vec<&str> = app.custom.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["review", "standup"]);
    let notices = app.entries.len();
    assert_eq!(
        notices, 2,
        "the empty file and the shadowed /model: {:#?}",
        app.entries
    );
    app.set_commands(commands);
    assert_eq!(app.entries.len(), notices, "each problem shows once");

    // The popup lists them with whose they are; Enter on one that takes arguments puts it in the input.
    typed(&mut app, "/rev");
    let completion = app.completion.clone().expect("popup");
    assert_eq!(completion.matches[0], "review");
    assert_eq!(
        completion.details[0],
        "does review · project · /review <file>"
    );
    assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::None);
    assert_eq!(app.input, "/review ");
    typed(&mut app, "src/lib.rs");
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Action::Submit("/review src/lib.rs".into())
    );
    // Without arguments, Enter in the popup runs it; while busy it queues like a prompt.
    typed(&mut app, "/stand");
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(app.queued.front().map(String::as_str), Some("/standup"));
}

/// Any whitespace ends a command's name, as in `smith exec` and in editors.
#[test]
fn a_command_name_ends_at_a_line_break_or_tab() {
    for line in ["/goal\nfix it", "/goal\tfix it", "/goal fix it"] {
        let mut app = App::default();
        app.status.mode = Mode::Approval(smith_config::ApprovalMode::AutoEdit);
        let Action::Goal(goal) = app.slash_command(line) else {
            panic!("{line:?} is a goal: {:#?}", app.entries)
        };
        assert_eq!(goal.text, "fix it");
    }
}

#[test]
fn goal_starts_reports_and_stops() {
    let mut app = App::default();
    app.status.mode = Mode::Approval(smith_config::ApprovalMode::AutoEdit);
    let run = |app: &mut App, line: &str| {
        typed(app, line);
        app.handle_key(key(KeyCode::Esc));
        app.handle_key(key(KeyCode::Enter))
    };
    let Action::Goal(goal) = run(&mut app, "/goal fix it --until \"cargo test\"") else {
        panic!("a goal: {:#?}", app.entries)
    };
    assert_eq!(goal.check.as_deref(), Some("cargo test"));
    assert!(app.busy);
    assert!(matches!(app.entries.last(), Some(Entry::User(u)) if u.starts_with("/goal fix it")));
    app.on_event(AgentEvent::Goal {
        goal: "fix it".into(),
        round: 1,
        max_rounds: 20,
        state: smith_core::GoalState::NotYet {
            why: "`cargo test` failed".into(),
        },
    });
    assert!(matches!(app.entries.last(), Some(Entry::Notice(n)) if n.contains("round 1 of 20")));
    assert_eq!(run(&mut app, "/goal stop"), Action::Cancel);
    assert_eq!(run(&mut app, "/goal again"), Action::None, "busy");
    app.finished(Ok(TurnReport {
        stop: StopReason::Cancelled,
        text: String::new(),
        turns: 1,
        tool_calls: 0,
        usage: smith_core::Usage::default(),
        cost_usd: None,
        duration_ms: 0,
    }));
    assert!(!app.goal.as_ref().expect("goal").active);
    assert_eq!(run(&mut app, "/goal stop"), Action::None);
    assert!(matches!(app.toasts.back(), Some(t) if t.message == "no goal is running"));
    assert_eq!(run(&mut app, "/goal x --until"), Action::None);
    assert!(matches!(app.entries.last(), Some(Entry::Error(_))));
    app.status.mode = Mode::Plan;
    assert_eq!(run(&mut app, "/goal x"), Action::None, "not in plan mode");
}

#[test]
fn effort_is_picked_or_typed() {
    use smith_config::Effort;
    let mut app = App::default();
    app.status.effort = Some(Effort::Low);
    typed(&mut app, "/effort");
    app.handle_key(key(KeyCode::Esc));
    app.handle_key(key(KeyCode::Enter));
    let picker = app.picker.as_ref().expect("picker");
    assert_eq!(picker.selected, 2, "low, after default and off");
    app.handle_key(key(KeyCode::Up));
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Action::SetEffort(Some(Effort::Off))
    );
    typed(&mut app, "/effort default");
    app.handle_key(key(KeyCode::Esc));
    assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::SetEffort(None));
    typed(&mut app, "/effort high");
    app.handle_key(key(KeyCode::Esc));
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Action::SetEffort(Some(Effort::High))
    );
    typed(&mut app, "/effort huge");
    app.handle_key(key(KeyCode::Esc));
    assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::None);
    assert!(matches!(app.entries.last(), Some(Entry::Error(e)) if e.contains("huge")));
}

#[test]
fn slash_lists_commands() {
    let mut app = App::default();
    typed(&mut app, "/");
    let names = |app: &App| {
        app.completion
            .as_ref()
            .map(|c| c.matches.clone())
            .unwrap_or_default()
    };
    assert_eq!(names(&app).len(), complete::COMMANDS.len());
    assert_eq!(
        app.completion.as_ref().map(|c| c.details.len()),
        Some(complete::COMMANDS.len())
    );
    typed(&mut app, "mo");
    assert_eq!(names(&app), ["model", "mode"]);
    // Down, then Enter runs the selected command.
    app.handle_key(key(KeyCode::Down));
    assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::None);
    assert!(app.input.is_empty() && app.completion.is_none());
    assert!(matches!(app.entries.last(), Some(Entry::Notice(n)) if n.starts_with("mode:")));
    // The whole name typed: Enter runs that one, not a longer one.
    typed(&mut app, "/mode");
    app.handle_key(key(KeyCode::Enter));
    assert!(matches!(app.entries.last(), Some(Entry::Notice(n)) if n.starts_with("mode:")));
    // Tab completes the name, to type an argument; the popup closes past the name.
    typed(&mut app, "/pa");
    assert_eq!(app.handle_key(key(KeyCode::Tab)), Action::None);
    assert_eq!(app.input, "/panel ");
    typed(&mut app, "x");
    assert!(app.completion.is_none());
    // Esc closes it; Enter then sends what's typed.
    app.set_input(String::new());
    typed(&mut app, "/zz");
    assert_eq!(names(&app), Vec::<String>::new());
    app.set_input("/u".into());
    app.update_completion();
    app.handle_key(key(KeyCode::Esc));
    assert!(app.completion.is_none());
    typed(&mut app, "x");
    assert!(
        app.completion.is_none(),
        "stays closed while typing the same command"
    );
    app.handle_key(key(KeyCode::Enter));
    assert!(matches!(app.entries.last(), Some(Entry::Error(e)) if e.contains("/ux")));
}

#[test]
fn at_completes_workspace_files() {
    let mut app = App::default();
    typed(&mut app, "look at @ap");
    assert_eq!(
        app.completion.as_ref().map(|c| c.query.as_str()),
        Some("ap")
    );
    // The first `@` asks for the file list (here, the last key's action).
    app.set_input("look at @a".into());
    app.files_requested = false;
    assert_eq!(app.handle_key(key(KeyCode::Char('p'))), Action::ListFiles);
    app.files = Some(vec![
        "src/app.rs".into(),
        "docs/api.md".into(),
        "src/ui.rs".into(),
    ]);
    app.update_completion();
    let matches = app
        .completion
        .as_ref()
        .map(|c| c.matches.clone())
        .unwrap_or_default();
    assert_eq!(matches, ["src/app.rs", "docs/api.md"]);
    app.handle_key(key(KeyCode::Down));
    assert_eq!(app.handle_key(key(KeyCode::Tab)), Action::None);
    assert_eq!(app.input, "look at @docs/api.md ");
    assert!(app.completion.is_none());

    // Esc closes the popup for this mention; Enter then sends.
    typed(&mut app, "and @s");
    assert!(app.completion.is_some());
    app.handle_key(key(KeyCode::Esc));
    assert!(app.completion.is_none());
    typed(&mut app, "r");
    assert!(app.completion.is_none(), "stays closed for the same @");
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Action::Submit("look at @docs/api.md and @sr".into())
    );
}

#[test]
fn shift_arrows_and_the_wheel_scroll() {
    let mut app = App::default();
    typed(&mut app, "draft");
    let shift = |code| KeyEvent::new(code, KeyModifiers::SHIFT);
    app.handle_key(shift(KeyCode::Up));
    app.handle_key(shift(KeyCode::Up));
    assert_eq!(app.scroll, 2);
    assert_eq!(app.input, "draft", "not history recall");
    app.handle_key(shift(KeyCode::Down));
    assert_eq!(app.scroll, 1);
    app.scroll_lines(-5);
    assert_eq!(app.scroll, 0);
    // With the viewer open, the wheel moves it instead.
    app.show("t", false, "a\nb\nc");
    app.scroll_lines(-3);
    assert_eq!(app.viewer.as_ref().map(|v| v.scroll), Some(3));
    assert_eq!(app.scroll, 0);
}

#[test]
fn chat_keys_and_commands() {
    let mut app = App {
        tabs: vec![Tab::default(), Tab::default()],
        ..App::default()
    };
    let alt = |code| KeyEvent::new(code, KeyModifiers::ALT);
    assert_eq!(app.handle_key(ctrl('n')), Action::NewChat(None));
    assert_eq!(
        app.handle_key(alt(KeyCode::Char('2'))),
        Action::SelectChat(1)
    );
    assert_eq!(app.handle_key(alt(KeyCode::Right)), Action::NextChat(true));
    assert_eq!(app.handle_key(alt(KeyCode::Left)), Action::NextChat(false));
    let mut command = |text: &str| {
        app.input = text.to_owned();
        app.cursor = text.chars().count();
        app.handle_key(key(KeyCode::Enter))
    };
    assert_eq!(
        command("/chat new docs"),
        Action::NewChat(Some("docs".into()))
    );
    assert_eq!(command("/chat 2"), Action::SelectChat(1));
    assert_eq!(command("/chat close"), Action::CloseChat);
    assert_eq!(
        command("/worktree new Fix parser"),
        Action::NewWorktreeChat {
            name: Some("Fix parser".into()),
            repo: None
        }
    );
    assert_eq!(
        command("/worktree new"),
        Action::NewWorktreeChat {
            name: None,
            repo: None
        }
    );
    assert_eq!(
        command("/worktree new --repo ../docs fix links"),
        Action::NewWorktreeChat {
            name: Some("fix links".into()),
            repo: Some("../docs".into())
        }
    );
    assert_eq!(
        command("/worktree new --repo \"~/my projects/app\""),
        Action::NewWorktreeChat {
            name: None,
            repo: Some("~/my projects/app".into())
        }
    );
    assert_eq!(
        command("/open ../other"),
        Action::OpenProject("../other".into())
    );
    assert_eq!(
        command("/worktree"),
        Action::Worktree(WorktreeCommand::Status)
    );
    assert_eq!(
        command("/worktree commit fix the parser"),
        Action::Worktree(WorktreeCommand::Commit("fix the parser".into()))
    );
    assert_eq!(
        command("/worktree remove --force"),
        Action::Worktree(WorktreeCommand::Remove { force: true })
    );
    assert_eq!(command("/chat 3"), Action::None);
    assert_eq!(command("/chat"), Action::None);
    assert!(
        matches!(&app.entries[..], [Entry::Error(e), Entry::Notice(list)]
        if e.contains("no chat \"3\"") && list.contains("1 ") && list.contains("(this one)"))
    );
    app.input = "/worktree delete".into();
    app.cursor = app.input.chars().count();
    assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::None);
    assert!(
        matches!(app.entries.last(), Some(Entry::Error(e)) if e.contains("/worktree new [--repo path] [name]"))
    );
    // Without what they need, these say so and open nothing.
    for (line, hint) in [
        ("/worktree new --repo", "needs the path"),
        ("/worktree new --repo \"a b", "no closing one"),
        ("/open", "/open <path>"),
    ] {
        app.input = line.into();
        app.cursor = app.input.chars().count();
        assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::None, "{line}");
        assert!(
            matches!(app.entries.last(), Some(Entry::Error(e)) if e.contains(hint)),
            "{line}"
        );
    }
}

#[test]
fn worktree_new_arguments() {
    use super::commands::worktree_new_args as args;
    assert_eq!(args(""), Ok((None, None)));
    assert_eq!(args("fix it"), Ok((Some("fix it".into()), None)));
    assert_eq!(
        args("--repo ../x fix it"),
        Ok((Some("fix it".into()), Some("../x".into())))
    );
    assert_eq!(args("--repo ../x"), Ok((None, Some("../x".into()))));
    assert_eq!(
        args("--repo \"a b\" name"),
        Ok((Some("name".into()), Some("a b".into())))
    );
    // Only the whole flag is one: this is a name.
    assert_eq!(
        args("--repository x"),
        Ok((Some("--repository x".into()), None))
    );
}

#[test]
fn diffs_open_in_the_viewer() {
    let mut app = App {
        pending: Some(Pending::new(ApprovalRequest {
            id: "1".into(),
            tool: "edit_file".into(),
            title: "Edit a.rs".into(),
            input: json!({}),
            reason: "edits ask".into(),
            scope: None,
            preview: Some("--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-x\n+y\n".into()),
            unsandboxed: false,
        })),
        ..App::default()
    };
    assert_eq!(app.handle_key(key(KeyCode::Char('v'))), Action::None);
    let viewer = app.viewer.as_ref().expect("viewer");
    assert_eq!(
        viewer.lines[3],
        ("-x".to_owned(), crate::viewer::LineKind::Removed)
    );
    // The viewer takes the keys; `y` doesn't answer the approval behind it.
    assert_eq!(app.handle_key(key(KeyCode::Char('y'))), Action::None);
    app.handle_key(key(KeyCode::Esc));
    assert!(app.viewer.is_none() && app.pending.is_some());
    assert_eq!(
        app.handle_key(key(KeyCode::Char('y'))),
        Action::Answer {
            allow: true,
            always: false,
            feedback: None,
        }
    );

    // Ctrl+O: the latest tool call, changes and whole output.
    app.on_event(AgentEvent::ToolCall {
        id: "t".into(),
        name: "edit_file".into(),
        input: json!({}),
        title: "Edit a.rs".into(),
        activity: smith_core::Activity::Edit,
        locations: vec![],
        preview: Some("@@ -1 +1 @@\n-x\n+y\n".into()),
        change: None,
    });
    app.on_event(AgentEvent::ToolResult {
        id: "t".into(),
        name: "edit_file".into(),
        is_error: false,
        output: "Edited a.rs".into(),
    });
    app.handle_key(ctrl('o'));
    let lines: Vec<&str> = app
        .viewer
        .as_ref()
        .expect("viewer")
        .lines
        .iter()
        .map(|(l, _)| l.as_str())
        .collect();
    assert_eq!(
        lines,
        [
            "Changes",
            "@@ -1 +1 @@",
            "-x",
            "+y",
            "",
            "Output",
            "Edited a.rs"
        ]
    );
}

#[test]
fn approvals_take_the_keys() {
    let mut app = App {
        pending: Some(Pending::new(ApprovalRequest {
            id: "1".into(),
            tool: "exec".into(),
            title: "Run cargo test".into(),
            input: json!({}),
            reason: "commands ask".into(),
            scope: None,
            preview: None,
            unsandboxed: false,
        })),
        ..App::default()
    };
    // No scope: "always" isn't offered, so `a` does nothing.
    assert_eq!(app.handle_key(key(KeyCode::Char('a'))), Action::None);
    assert!(app.input.is_empty());
    assert_eq!(
        app.handle_key(key(KeyCode::Char('n'))),
        Action::Answer {
            allow: false,
            always: false,
            feedback: None,
        }
    );
    assert!(app.pending.is_none());
    assert_eq!(
        app.entries.last(),
        Some(&Entry::Notice("denied: Run cargo test".into()))
    );
}

#[test]
fn accepting_a_plan_switches_mode_and_sends_the_go_ahead() {
    let mut app = App::new(Status {
        mode: Mode::Plan,
        ..Status::default()
    });
    app.handle_key(key(KeyCode::Char('x')));
    app.handle_key(key(KeyCode::Enter));
    app.on_event(AgentEvent::TextDelta {
        text: "1. Do it".into(),
    });
    app.finished(Ok(TurnReport {
        stop: StopReason::EndTurn,
        text: "1. Do it".into(),
        turns: 1,
        tool_calls: 0,
        usage: smith_core::Usage::default(),
        cost_usd: None,
        duration_ms: 1,
    }));
    assert!(app.picker.is_some());
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Action::SetModeAndSend(
            Mode::Approval(ApprovalMode::AutoEdit),
            Mode::Plan,
            PLAN_GO.to_owned()
        )
    );
    assert_eq!(app.status.mode, Mode::Approval(ApprovalMode::AutoEdit));
    assert!(app.busy);
    assert_eq!(app.entries.last(), Some(&Entry::User(PLAN_GO.to_owned())));
    assert_eq!(
        Mode::parse("auto-edit"),
        Some(Mode::Approval(ApprovalMode::AutoEdit))
    );
    assert_eq!(Mode::parse("nope"), None);
}

#[test]
fn events_build_the_transcript() {
    let mut app = App::default();
    app.on_event(AgentEvent::TextDelta { text: "Hel".into() });
    app.on_event(AgentEvent::TextDelta { text: "lo".into() });
    app.on_event(AgentEvent::ToolCall {
        id: "t".into(),
        name: "read_file".into(),
        input: json!({}),
        title: "Read a".into(),
        activity: smith_core::Activity::Read,
        locations: vec![],
        preview: None,
        change: None,
    });
    app.on_event(AgentEvent::ToolResult {
        id: "t".into(),
        name: "read_file".into(),
        is_error: true,
        output: "1\n2\n3\n4\n5\n6".into(),
    });
    assert_eq!(app.entries[0], Entry::Assistant("Hello".into()));
    assert_eq!(
        app.entries[1],
        Entry::Tool {
            id: "t".into(),
            title: "Read a".into(),
            state: ToolState::Failed,
            preview: "1\n2\n3\n4\n… 2 more lines".into(),
            diff: String::new(),
            output: "1\n2\n3\n4\n5\n6".into(),
        }
    );
}

#[test]
fn trust_picks_a_level_for_the_workspace() {
    use smith_config::TrustLevel;
    let mut app = App::default();
    typed(&mut app, "/trust");
    app.handle_key(key(KeyCode::Enter));
    let picker = app.picker.as_ref().expect("picker");
    assert_eq!(picker.choices[picker.selected].label, "standard");
    app.handle_key(key(KeyCode::Down));
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Action::SetLevel(TrustLevel::Relaxed)
    );
    typed(&mut app, "/trust open");
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Action::SetLevel(TrustLevel::Open)
    );
    typed(&mut app, "/trust everything");
    assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::None);
    // Not while a prompt runs: its calls were promised the level it started with.
    app.busy = true;
    typed(&mut app, "/trust open");
    assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::None);
}
