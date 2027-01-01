use super::*;
use crate::app::Tab;
use crate::picker::Picker;
use crate::viewer::Viewer;

#[test]
fn the_status_line_counts_the_to_do_list_while_the_panel_is_hidden() {
    use smith_core::{Todo, TodoStatus};
    let mut app = App::new(crate::app::Status::default());
    app.todos = vec![
        Todo {
            content: "a".into(),
            status: TodoStatus::Completed,
        },
        Todo {
            content: "b".into(),
            status: TodoStatus::Pending,
        },
    ];
    let status_row = |app: &mut App, panel: &mut Panel| {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 10)).expect("terminal");
        terminal.draw(|f| draw(f, app, panel)).expect("draw");
        let buffer = terminal.backend().buffer();
        (0..buffer.area.width)
            .map(|x| buffer[(x, buffer.area.height - 1)].symbol().to_owned())
            .collect::<String>()
    };
    assert!(status_row(&mut app, &mut Panel::default()).contains("to-do 1/2 done"));
    let mut shown = Panel::default();
    shown.shown = true;
    assert!(
        !status_row(&mut app, &mut shown).contains("to-do"),
        "the panel lists it"
    );
    app.todos[1].status = TodoStatus::Completed;
    assert!(
        !status_row(&mut app, &mut Panel::default()).contains("to-do"),
        "all done"
    );
}

#[test]
fn elapsed_formatting_and_busy_spinner() {
    use std::time::{Duration, Instant};
    assert_eq!(format_elapsed(Duration::from_millis(500)), "");
    assert_eq!(format_elapsed(Duration::from_secs(7)), " 7s");
    assert_eq!(format_elapsed(Duration::from_secs(65)), " 1m 05s");
    assert_eq!(format_elapsed(Duration::from_secs(3720)), " 1h 02m");

    let mut app = App::new(crate::app::Status {
        model: "fake/m".into(),
        mode: crate::Mode::Approval(smith_config::ApprovalMode::Auto),
        root: "/repo".into(),
        ..crate::app::Status::default()
    });
    app.busy = true;
    app.busy_since = Some(Instant::now() - Duration::from_secs(5));
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 10)).expect("terminal");
    terminal
        .draw(|f| draw(f, &mut app, &mut Panel::default()))
        .expect("draw");
    let buffer = terminal.backend().buffer();
    let status: String = (0..buffer.area.width)
        .map(|x| buffer[(x, buffer.area.height - 1)].symbol().to_owned())
        .collect();
    assert!(status.contains("working 5s"), "{status}");
    assert!(
        SPINNER.iter().any(|g| status.contains(g)),
        "spinner frame in status: {status}"
    );
    // `auto mode` is highlighted in red.
    let mode_col = status.find("auto mode").expect("auto mode") as u16;
    assert_eq!(
        buffer[(mode_col, buffer.area.height - 1)].fg,
        ratatui::style::Color::Red
    );
}

#[test]
fn toasts_render_without_modifying_the_transcript() {
    let mut app = App::new(crate::app::Status::default());
    app.toast(ToastKind::Warn, "panel needs 100 columns");
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 12)).expect("terminal");
    terminal
        .draw(|f| draw(f, &mut app, &mut Panel::default()))
        .expect("draw");
    let buffer = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..buffer.area.height {
        for x in 0..buffer.area.width {
            out.push_str(buffer[(x, y)].symbol());
        }
        out.push('\n');
    }
    assert!(out.contains("panel needs 100 columns"), "{out}");
    assert!(app.entries.is_empty(), "transcript stays clean");
}

#[test]
fn no_color_strips_all_colors_and_light_mode_uses_light_user_band() {
    use ratatui::style::Color;
    let mut app = App::new(crate::app::Status {
        model: "fake/m".into(),
        mode: crate::Mode::Plan,
        root: "/repo".into(),
        ..crate::app::Status::default()
    });
    app.tabs = vec![Tab {
        name: "chat 1".into(),
        ..Tab::default()
    }];
    app.entries.push(Entry::User("hello".into()));
    app.appearance = Appearance {
        no_color: false,
        light: true,
    };
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(60, 10)).expect("terminal");
    terminal
        .draw(|f| draw(f, &mut app, &mut Panel::default()))
        .expect("draw");
    assert_eq!(terminal.backend().buffer()[(0, 1)].bg, Color::Indexed(254));

    app.appearance = Appearance {
        no_color: true,
        light: false,
    };
    terminal
        .draw(|f| draw(f, &mut app, &mut Panel::default()))
        .expect("draw");
    for cell in terminal.backend().buffer().content() {
        assert_eq!(cell.fg, Color::Reset, "fg must be Reset under NO_COLOR");
        assert_eq!(cell.bg, Color::Reset, "bg must be Reset under NO_COLOR");
    }
    assert!(
        terminal.backend().buffer()[(1, 0)]
            .modifier
            .contains(Modifier::REVERSED),
        "active tab stays distinguishable via REVERSED"
    );
}

#[test]
fn picker_renders_filter_bar_and_empty_state() {
    use crate::Choice;
    let mut picker = Picker::new(
        "Model",
        "Pick one.",
        vec![
            Choice::new("ollama/qwen3-coder", "local"),
            Choice::new("openai/gpt-5", "remote"),
        ],
    )
    .with_filter();
    picker.filtering = true;
    picker.filter = "qwen".into();
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(60, 12)).expect("terminal");
    terminal
        .draw(|f| draw_picker(f, f.area(), &picker, Appearance::default()))
        .expect("draw");
    let render_screen = |t: &ratatui::Terminal<ratatui::backend::TestBackend>| {
        let b = t.backend().buffer();
        let mut s = String::new();
        for y in 0..b.area.height {
            for x in 0..b.area.width {
                s.push_str(b[(x, y)].symbol());
            }
            s.push('\n');
        }
        s
    };
    let shown = render_screen(&terminal);
    assert!(shown.contains("/ qwen▏  (1/2)"), "{shown}");
    assert!(shown.contains("ollama/qwen3-coder"), "{shown}");
    assert!(!shown.contains("openai/gpt-5"), "{shown}");

    picker.filter = "zzz".into();
    terminal
        .draw(|f| draw_picker(f, f.area(), &picker, Appearance::default()))
        .expect("draw");
    let empty = render_screen(&terminal);
    assert!(empty.contains("no matching choices"), "{empty}");
}

#[test]
fn reasoning_collapses_and_tools_are_clickable_with_render_cache() {
    let mut app = App::new(crate::app::Status::default());
    app.entries
        .push(Entry::Reasoning("step 1\nstep 2\nstep 3".into()));
    app.entries.push(Entry::Tool {
        id: "t1".into(),
        title: "Read first.rs".into(),
        state: ToolState::Done,
        preview: "ok".into(),
        diff: String::new(),
        output: "first tool full output".into(),
    });
    app.entries.push(Entry::Tool {
        id: "t2".into(),
        title: "Read second.rs".into(),
        state: ToolState::Done,
        preview: "ok".into(),
        diff: String::new(),
        output: "second tool full output".into(),
    });
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 16)).expect("terminal");
    let render = |t: &mut ratatui::Terminal<ratatui::backend::TestBackend>, a: &mut App| {
        t.draw(|f| draw(f, a, &mut Panel::default())).expect("draw");
        let b = t.backend().buffer();
        let mut s = String::new();
        for y in 0..b.area.height {
            for x in 0..b.area.width {
                s.push_str(b[(x, y)].symbol());
            }
            s.push('\n');
        }
        s
    };

    let collapsed = render(&mut terminal, &mut app);
    assert!(collapsed.contains("▸ thinking (3 lines"), "{collapsed}");
    assert!(!collapsed.contains("step 2"), "hidden when collapsed");
    assert_eq!(app.render_cache.entries.len(), 3);

    // Clicking row 1 (first transcript row) expands the reasoning block.
    assert!(app.click_transcript(2, 1));
    let expanded = render(&mut terminal, &mut app);
    assert!(expanded.contains("▾ thinking (3 lines"), "{expanded}");
    assert!(expanded.contains("step 2"), "{expanded}");

    // Clicking the first (non-latest!) tool call opens its output in the viewer.
    let tool1_row = app
        .row_targets
        .iter()
        .position(|t| *t == Some(TranscriptTarget::Tool(1)))
        .expect("tool 1 row");
    assert!(app.click_transcript(2, app.transcript_area.y + tool1_row as u16));
    assert_eq!(
        app.viewer.as_ref().map(|v| v.plain_text()),
        Some("Output\nfirst tool full output".into())
    );
}

#[test]
fn panel_drawer_opens_on_narrow_windows_and_scrolls() {
    let mut app = App::new(crate::app::Status {
        model: "fake/m".into(),
        ..crate::app::Status::default()
    });
    app.tabs = vec![Tab {
        name: "chat 1".into(),
        ..Tab::default()
    }];
    let mut panel = Panel::default();
    panel.shown = true;
    // Narrow 70-col window: panel renders as a floating drawer overlay instead of refusing.
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(70, 12)).expect("terminal");
    terminal
        .draw(|f| draw(f, &mut app, &mut panel))
        .expect("draw");
    let area = panel_area(Rect::new(0, 0, 70, 12), &panel);
    assert!(matches!(area, Some((_, true))), "floating drawer: {area:?}");
    let b = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..b.area.height {
        for x in 0..b.area.width {
            out.push_str(b[(x, y)].symbol());
        }
        out.push('\n');
    }
    assert!(
        out.contains("Panel") && out.contains("F2 / Esc closes"),
        "{out}"
    );

    // Scrolling down shifts visible content and clamps safely.
    panel.scroll_lines(-5);
    terminal
        .draw(|f| draw(f, &mut app, &mut panel))
        .expect("draw scrolled");
    assert!(panel.scroll > 0);
    panel.nudge_width(10, 140);
    assert_eq!(panel.width, crate::panel::WIDTH + 10);
}

#[test]
fn renders_search_bar_queued_bar_split_diff_and_approval_feedback() {
    let mut app = App::new(crate::app::Status::default());
    app.entries
        .push(Entry::Assistant("alpha beta gamma".into()));
    app.search.active = true;
    app.search.query = "beta".into();
    app.search.jump = true;
    app.queued.push_back("run clippy".into());
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 16)).expect("terminal");
    let render_screen = |t: &ratatui::Terminal<ratatui::backend::TestBackend>| {
        let b = t.backend().buffer();
        let mut s = String::new();
        for y in 0..b.area.height {
            for x in 0..b.area.width {
                s.push_str(b[(x, y)].symbol());
            }
            s.push('\n');
        }
        s
    };
    terminal
        .draw(|f| draw(f, &mut app, &mut Panel::default()))
        .expect("draw");
    let shown = render_screen(&terminal);
    assert!(shown.contains("Find: beta"), "{shown}");
    assert!(shown.contains("(1/1)"), "{shown}");
    assert!(shown.contains("Queued (1): \"run clippy\""), "{shown}");

    // Viewer in side-by-side split diff mode + search.
    let mut viewer = Viewer::new("Diff").diff("@@ -1 +1 @@\n-old token\n+new token\n");
    viewer.side_by_side = true;
    viewer.searching = true;
    viewer.query = "token".into();
    app.viewer = Some(viewer);
    terminal
        .draw(|f| draw(f, &mut app, &mut Panel::default()))
        .expect("draw viewer");
    let v_shown = render_screen(&terminal);
    assert!(v_shown.contains("[split]"), "{v_shown}");
    assert!(
        v_shown.contains("-old token") && v_shown.contains("+new token"),
        "{v_shown}"
    );
    assert!(v_shown.contains("/ token"), "{v_shown}");
    app.viewer = None;

    // Approval popup inline feedback mode.
    let mut pending = crate::app::Pending::new(smith_core::ApprovalRequest {
        id: "1".into(),
        tool: "shell".into(),
        title: "Run make".into(),
        input: serde_json::json!({}),
        reason: "commands ask".into(),
        scope: None,
        preview: None,
        unsandboxed: false,
    });
    pending.feedback_open = true;
    pending.feedback = "run tests only".into();
    app.pending = Some(pending);
    terminal
        .draw(|f| draw(f, &mut app, &mut Panel::default()))
        .expect("draw approval");
    let a_shown = render_screen(&terminal);
    assert!(a_shown.contains("Feedback: run tests only"), "{a_shown}");
}

#[test]
fn user_message_has_shaded_top_and_bottom_padding_with_accent_bar() {
    use ratatui::style::Color;
    let mut app = App::new(crate::app::Status {
        model: "fake/m".into(),
        root: "/repo".into(),
        ..crate::app::Status::default()
    });
    app.tabs = vec![Tab {
        name: "chat 1".into(),
        ..Tab::default()
    }];
    app.entries
        .push(Entry::User("first line\nsecond line".into()));
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(40, 12)).expect("terminal");
    terminal
        .draw(|f| draw(f, &mut app, &mut Panel::default()))
        .expect("draw");

    let buf = terminal.backend().buffer();
    let row = |y: u16| -> String { (0..40).map(|x| buf[(x, y)].symbol()).collect() };
    // Row 0 is the tab row; rows 1..=4 are top padding, line 1, line 2, bottom padding.
    assert_eq!(row(1).trim_end(), "▎");
    assert_eq!(row(2).trim_end(), "▎ › first line");
    assert_eq!(row(3).trim_end(), "▎   second line");
    assert_eq!(row(4).trim_end(), "▎");

    for y in 1..=4 {
        assert_eq!(buf[(0, y)].fg, Color::Cyan, "accent bar on row {y}");
        assert_eq!(
            buf[(0, y)].bg,
            Color::Indexed(236),
            "left edge shaded on row {y}"
        );
        assert_eq!(
            buf[(39, y)].bg,
            Color::Indexed(236),
            "right edge shaded on row {y}"
        );
    }
    // Row 5 below the card is unshaded.
    assert_eq!(buf[(0, 5)].bg, Color::Reset);
}

#[test]
fn distinguishes_model_thoughts_responses_and_smith_notices_and_errors() {
    use ratatui::style::Color;
    let mut app = App::new(crate::app::Status {
        model: "fake/m".into(),
        root: "/repo".into(),
        ..crate::app::Status::default()
    });
    app.tabs = vec![Tab {
        name: "chat 1".into(),
        ..Tab::default()
    }];
    app.show_reasoning = true;
    app.entries
        .push(Entry::Reasoning("weighing options".into()));
    app.entries
        .push(Entry::Assistant("first reply\n\nsecond paragraph".into()));
    app.entries
        .push(Entry::Notice("elided 3 old tool result(s)".into()));
    app.entries
        .push(Entry::Error("connection refused\ncheck server".into()));

    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(60, 20)).expect("terminal");
    terminal
        .draw(|f| draw(f, &mut app, &mut Panel::default()))
        .expect("draw");

    let buf = terminal.backend().buffer();
    let rows: Vec<String> = (0..20)
        .map(|y| {
            (0..60)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect();

    // Model thoughts: dotted rail on header and body, dim italic body.
    let thought_header = rows
        .iter()
        .position(|r| r.starts_with("┆ ▾ thinking (1 line"))
        .expect("thought header");
    assert_eq!(rows[thought_header + 1], "┆ weighing options");
    assert!(
        buf[(2, (thought_header + 1) as u16)]
            .modifier
            .contains(Modifier::ITALIC)
    );

    // Model response: accent ● marker on first line, 2-space gutter on following lines.
    let reply_start = rows
        .iter()
        .position(|r| r == "● first reply")
        .expect("reply start");
    assert_eq!(buf[(0, reply_start as u16)].fg, Color::Cyan);
    assert_eq!(rows[reply_start + 2], "  second paragraph");

    // Smith notice: info glyph + `smith ·` tag.
    let notice_row = rows
        .iter()
        .position(|r| r == "ℹ smith · elided 3 old tool result(s)")
        .expect("smith notice");
    assert_eq!(buf[(0, notice_row as u16)].fg, Color::Blue);

    // Smith error: red left rail on every line + bold `✗ smith ·` tag.
    let err_row = rows
        .iter()
        .position(|r| r == "▎ ✗ smith · connection refused")
        .expect("smith error");
    assert_eq!(rows[err_row + 1], "▎   check server");
    assert_eq!(buf[(0, err_row as u16)].fg, Color::Red);
    assert_eq!(buf[(0, (err_row + 1) as u16)].fg, Color::Red);
}

#[test]
fn approval_popup_buttons_are_clickable_and_respect_viewer_and_feedback_mode() {
    use crate::app::{Action, ApprovalButton, Pending};
    use smith_core::ApprovalRequest;

    let mut app = App::new(crate::app::Status::default());
    let request = ApprovalRequest {
        id: "1".into(),
        tool: "write_file".into(),
        title: "Write hello.txt".into(),
        input: serde_json::json!({"path": "hello.txt", "content": "hi\n"}),
        reason: "editing a file asks".into(),
        scope: Some("edits in workspace".into()),
        preview: Some("--- a/hello.txt\n+++ b/hello.txt\n@@ -1 +1 @@\n-a\n+b".into()),
        unsandboxed: false,
    };
    app.pending = Some(Pending::new(request.clone()));

    // Narrow enough (64 cols) so the 5 pill buttons wrap cleanly onto two rows without clipping [n].
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(64, 22)).expect("terminal");
    terminal
        .draw(|f| draw(f, &mut app, &mut Panel::default()))
        .expect("draw");

    let rect_text = |b: &ratatui::buffer::Buffer, r: Rect| -> String {
        (r.x..r.right())
            .map(|x| b[(x, r.y)].symbol())
            .collect::<String>()
    };
    let find_btn = |a: &App, kind: ApprovalButton| -> Rect {
        a.approval_buttons
            .iter()
            .find(|(_, k)| *k == kind)
            .map(|(r, _)| *r)
            .expect("recorded button")
    };

    assert_eq!(app.approval_buttons.len(), 5);
    let r_allow = find_btn(&app, ApprovalButton::Allow);
    let r_view = find_btn(&app, ApprovalButton::ViewDiff);
    let r_always = find_btn(&app, ApprovalButton::Always);
    let r_feedback = find_btn(&app, ApprovalButton::Feedback);
    let r_deny = find_btn(&app, ApprovalButton::Deny);
    {
        let b = terminal.backend().buffer();
        assert!(rect_text(b, r_allow).contains("[y] allow"));
        assert!(rect_text(b, r_view).contains("[v] view diff"));
        assert!(rect_text(b, r_always).contains("[a] always allow"));
        assert!(rect_text(b, r_feedback).contains("[f] deny with feedback"));
        assert!(rect_text(b, r_deny).contains("[n] deny"));
        assert!(r_deny.y > r_allow.y, "wrapped onto second row");
    }

    // Clicking outside any button does nothing.
    assert_eq!(app.click_approval(0, 0), Action::None);
    assert!(app.pending.is_some());

    // Clicking [v] opens the diff viewer and clears button hitboxes so stale clicks cannot fire under it.
    assert_eq!(app.click_approval(r_view.x, r_view.y), Action::None);
    assert!(app.viewer.is_some());
    assert!(app.approval_buttons.is_empty());
    terminal
        .draw(|f| draw(f, &mut app, &mut Panel::default()))
        .expect("draw viewer");
    assert!(app.approval_buttons.is_empty());
    assert_eq!(app.click_approval(r_allow.x, r_allow.y), Action::None);

    // Close viewer, redraw, then click [f] to enter inline feedback mode.
    app.viewer = None;
    terminal
        .draw(|f| draw(f, &mut app, &mut Panel::default()))
        .expect("redraw approval");
    let r_feedback = find_btn(&app, ApprovalButton::Feedback);
    assert_eq!(app.click_approval(r_feedback.x, r_feedback.y), Action::None);
    assert!(app.pending.as_ref().is_some_and(|p| p.feedback_open));

    terminal
        .draw(|f| draw(f, &mut app, &mut Panel::default()))
        .expect("draw feedback");
    assert_eq!(app.approval_buttons.len(), 2);
    let r_send = find_btn(&app, ApprovalButton::SendFeedback);
    let r_cancel = find_btn(&app, ApprovalButton::CancelFeedback);
    {
        let b = terminal.backend().buffer();
        assert!(rect_text(b, r_send).contains("[Enter] deny & send"));
        assert!(rect_text(b, r_cancel).contains("[Esc] back"));
    }

    // Clicking [Esc] back exits feedback mode cleanly.
    assert_eq!(app.click_approval(r_cancel.x, r_cancel.y), Action::None);
    assert!(app.pending.as_ref().is_some_and(|p| !p.feedback_open));

    // Re-enter feedback mode, type a note, and click [Enter] deny & send.
    app.pending.as_mut().expect("pending").feedback_open = true;
    app.pending.as_mut().expect("pending").feedback = "use edit_file instead".into();
    terminal
        .draw(|f| draw(f, &mut app, &mut Panel::default()))
        .expect("draw feedback 2");
    let r_send = find_btn(&app, ApprovalButton::SendFeedback);
    assert_eq!(
        app.click_approval(r_send.x, r_send.y),
        Action::Answer {
            allow: false,
            always: false,
            feedback: Some("use edit_file instead".into()),
        }
    );
    assert!(app.pending.is_none());
    assert!(app.approval_buttons.is_empty());

    // Clicking [y] allow and [a] always allow both produce the matching Answer actions.
    app.pending = Some(Pending::new(request));
    terminal
        .draw(|f| draw(f, &mut app, &mut Panel::default()))
        .expect("redraw");
    let r_always = find_btn(&app, ApprovalButton::Always);
    assert_eq!(
        app.click_approval(r_always.x + 1, r_always.y),
        Action::Answer {
            allow: true,
            always: true,
            feedback: None,
        }
    );
}

#[test]
fn the_footer_shows_a_level_but_not_the_usual_one() {
    use smith_config::TrustLevel;
    for level in TrustLevel::ALL {
        let mut app = App::new(crate::app::Status {
            model: "fake/m".into(),
            root: "/repo".into(),
            level,
            ..crate::app::Status::default()
        });
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 10)).expect("terminal");
        terminal
            .draw(|f| draw(f, &mut app, &mut Panel::default()))
            .expect("draw");
        let buffer = terminal.backend().buffer();
        let footer: String = (0..buffer.area.width)
            .map(|x| buffer[(x, buffer.area.height - 1)].symbol().to_owned())
            .collect();
        assert_eq!(
            footer.contains(level.as_str()),
            level != TrustLevel::Standard,
            "{footer}"
        );
    }
}

#[test]
fn a_model_on_the_chatgpt_plan_says_so() {
    for (model, on_plan) in [("chatgpt/gpt-6.1-sol", true), ("openai/gpt-6.1-sol", false)] {
        let mut app = App::new(crate::app::Status {
            model: model.into(),
            plan_providers: vec!["chatgpt".into()],
            ..crate::app::Status::default()
        });
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 10)).expect("terminal");
        terminal
            .draw(|f| draw(f, &mut app, &mut Panel::default()))
            .expect("draw");
        let buffer = terminal.backend().buffer();
        let status: String = (0..buffer.area.width)
            .map(|x| buffer[(x, buffer.area.height - 1)].symbol().to_owned())
            .collect();
        assert_eq!(status.contains("Using ChatGPT plan"), on_plan, "{status}");
    }
}
