//! Drawing the app: the transcript, the prompt box, the status line and the approval popup.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Clear, Paragraph};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::app::{App, Entry, Tab, ToolState};
use crate::complete::Completion;
use crate::panel::Panel;
use crate::picker::{Picker, SecretInput};
use crate::viewer::{LineKind, Viewer, diff_kind};

/// Most rows the prompt box grows to, borders included.
const MAX_INPUT_ROWS: u16 = 10;

/// `area` (below the tab row) split into the main part and the side panel, when the panel shows.
fn split_panel(area: Rect, panel: &Panel) -> Option<(Rect, Rect)> {
    if !panel.shown || area.width < crate::panel::MIN_WINDOW {
        return None;
    }
    let [main, side] =
        Layout::horizontal([Constraint::Min(1), Constraint::Length(crate::panel::WIDTH)])
            .areas(area);
    Some((main, side))
}

/// Where the side panel is drawn in a screen of `screen`, if it is.
pub(crate) fn panel_area(screen: Rect, app: &App, panel: &Panel) -> Option<Rect> {
    let mut area = screen;
    if app.tabs.len() > 1 {
        area.y += 1;
        area.height = area.height.saturating_sub(1);
    }
    split_panel(area, panel).map(|(_, side)| side)
}

pub fn draw(frame: &mut Frame, app: &mut App, panel: &Panel) {
    let mut area = frame.area();
    if app.tabs.len() > 1 {
        let [tabs, rest] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(area);
        draw_tabs(frame, app, tabs);
        area = rest;
    }
    let side_panel = split_panel(area, panel);
    if let Some((main, side)) = side_panel {
        crate::panel::draw(frame, side, app, panel);
        area = main;
    }
    let inner_width = area.width.saturating_sub(2).max(1) as usize;
    let input_rows = wrap_hard(&app.input, inner_width)
        .len()
        .max(cursor_at(&app.input, app.cursor, inner_width).0 + 1);
    let input_height = u16::try_from(input_rows)
        .unwrap_or(u16::MAX)
        .saturating_add(2)
        .min(MAX_INPUT_ROWS);
    let [transcript, input, status] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(input_height),
        Constraint::Length(1),
    ])
    .areas(area);
    draw_transcript(frame, app, transcript);
    draw_input(frame, app, input);
    draw_status(frame, app, status, side_panel.is_none());
    if let Some(completion) = &app.completion {
        draw_completion(frame, completion, app.files.is_none(), input, transcript);
    }
    if let Some(viewer) = &mut app.viewer {
        draw_viewer(frame, area, viewer);
    } else if app.pending.is_some() {
        draw_approval(frame, app, area);
    } else if let Some(picker) = &app.picker {
        let width = area.width.saturating_sub(4).clamp(20, 100);
        let height = area.height.saturating_sub(4).clamp(6, 24);
        draw_picker(
            frame,
            area.centered(Constraint::Length(width), Constraint::Length(height)),
            picker,
        );
    }
}

fn draw_transcript(frame: &mut Frame, app: &mut App, area: Rect) {
    let width = area.width.max(1) as usize;
    let mut lines: Vec<Line<'static>> = Vec::new();
    for entry in &app.entries {
        if !lines.is_empty() {
            lines.push(Line::default());
        }
        entry_lines(entry, width, &mut lines);
    }
    let height = area.height as usize;
    let max_scroll = lines.len().saturating_sub(height);
    app.scroll = app.scroll.min(max_scroll);
    let end = lines.len() - app.scroll;
    let start = end.saturating_sub(height);
    let visible: Vec<Line<'static>> = lines.drain(start..end).collect();
    frame.render_widget(Paragraph::new(Text::from(visible)), area);
}

/// Wrapped, styled lines for one transcript entry.
fn entry_lines(entry: &Entry, width: usize, out: &mut Vec<Line<'static>>) {
    let push = |out: &mut Vec<Line<'static>>, prefix: Span<'static>, text: &str, style: Style| {
        let indent = " ".repeat(prefix.width());
        let mut first = true;
        let text = printable(text);
        for line in wrap_words(&text, width.saturating_sub(prefix.width()).max(1)) {
            let lead = if first {
                prefix.clone()
            } else {
                Span::raw(indent.clone())
            };
            first = false;
            out.push(Line::from(vec![lead, Span::styled(line, style)]));
        }
    };
    match entry {
        Entry::User(text) => push(
            out,
            "› ".cyan().bold(),
            text,
            Style::new().add_modifier(Modifier::BOLD),
        ),
        Entry::Assistant(text) => out.extend(crate::markdown::render(text, width)),
        Entry::Reasoning(text) => push(
            out,
            "thinking ".dark_gray(),
            text,
            Style::new()
                .fg(Color::DarkGray)
                .add_modifier(Modifier::ITALIC),
        ),
        Entry::Tool {
            title,
            state,
            preview,
            diff,
            ..
        } => {
            let mark = match state {
                ToolState::Running => "… ".yellow(),
                ToolState::Done => "✓ ".green(),
                ToolState::Failed => "✗ ".red(),
            };
            push(out, mark, title, Style::new().fg(Color::Blue));
            if !diff.is_empty() {
                let rows: Vec<&str> = diff
                    .lines()
                    .filter(|l| !l.starts_with("--- ") && !l.starts_with("+++ "))
                    .collect();
                for row in rows.iter().take(TRANSCRIPT_DIFF_LINES) {
                    let text = truncate(&printable(row), width.saturating_sub(4));
                    out.push(Line::from(vec![
                        Span::raw("    "),
                        Span::styled(text, line_style(diff_kind(row))),
                    ]));
                }
                if rows.len() > TRANSCRIPT_DIFF_LINES {
                    out.push(
                        Line::from(format!(
                            "    … {} more lines (Ctrl+O)",
                            rows.len() - TRANSCRIPT_DIFF_LINES
                        ))
                        .dark_gray(),
                    );
                }
            }
            if !preview.is_empty() {
                push(
                    out,
                    "  ⎿ ".dark_gray(),
                    preview,
                    Style::new().fg(Color::DarkGray),
                );
            }
        }
        Entry::Notice(text) => push(
            out,
            "· ".dark_gray(),
            text,
            Style::new().fg(Color::DarkGray),
        ),
        Entry::Error(text) => push(
            out,
            "error: ".red().bold(),
            text,
            Style::new().fg(Color::Red),
        ),
    }
}

fn draw_input(frame: &mut Frame, app: &App, area: Rect) {
    let title = if app.busy {
        " working… Ctrl+C cancels "
    } else {
        " prompt · /help "
    };
    let block = Block::bordered()
        .title(title)
        .border_style(Style::new().fg(if app.busy {
            Color::DarkGray
        } else {
            Color::Cyan
        }));
    let inner = block.inner(area);
    let width = inner.width.max(1) as usize;
    let rows = wrap_hard(&app.input, width);
    let (row, col) = cursor_at(&app.input, app.cursor, width);
    // Keep the cursor's row in view.
    let skip = (row + 1).saturating_sub(inner.height as usize);
    let text: Vec<Line<'static>> = rows.into_iter().skip(skip).map(Line::from).collect();
    frame.render_widget(Paragraph::new(text).block(block), area);
    if inner.height > 0
        && inner.width > 0
        && app.pending.is_none()
        && app.picker.is_none()
        && app.viewer.is_none()
    {
        let x = inner.x.saturating_add(u16::try_from(col).unwrap_or(0));
        let y = inner
            .y
            .saturating_add(u16::try_from(row.saturating_sub(skip)).unwrap_or(0));
        frame.set_cursor_position(Position::new(
            x.min(inner.right().saturating_sub(1)),
            y.min(inner.bottom().saturating_sub(1)),
        ));
    }
}

/// `todos`: show the to-do progress (the panel, which lists it, is hidden).
fn draw_status(frame: &mut Frame, app: &App, area: Rect, todos: bool) {
    let s = &app.status;
    // Right: the numbers, which matter most while working; left: model, mode, root, cut to fit.
    let mut right: Vec<Span<'static>> = Vec::new();
    let mut add = |span: Span<'static>| {
        if !right.is_empty() {
            right.push(Span::raw(" · ").dark_gray());
        }
        right.push(span);
    };
    if app.scroll > 0 {
        add(Span::raw(format!("↑{} lines (PageDown)", app.scroll)).dark_gray());
    }
    if let Some(goal) = app.goal.as_ref().filter(|g| g.active) {
        let state = match goal.state {
            smith_core::GoalState::Checking => " · checking",
            _ => "",
        };
        add(Span::styled(
            format!("goal {}/{}{state}", goal.round, goal.max_rounds),
            Style::new().fg(Color::Cyan),
        ));
    }
    if todos
        && app
            .todos
            .iter()
            .any(|t| t.status != smith_core::TodoStatus::Completed)
    {
        add(Span::raw(format!("to-do {}", smith_core::todo_progress(&app.todos))).dark_gray());
    }
    match s.context {
        Some((used, Some(window))) if window > 0 => {
            let percent = used.saturating_mul(100) / window;
            let style = match percent {
                0..60 => Style::new().fg(Color::DarkGray),
                60..85 => Style::new().fg(Color::Yellow),
                _ => Style::new().fg(Color::Red),
            };
            add(Span::styled(
                format!("context {percent}% of {}", short_count(window)),
                style,
            ));
        }
        Some((used, _)) => add(Span::raw(format!("context {}", short_count(used))).dark_gray()),
        None => {}
    }
    if s.tokens > 0 {
        add(Span::raw(format!("{} tokens", short_count(s.tokens))).dark_gray());
    }
    if let Some(cost) = s.cost_usd {
        add(Span::raw(format!("${cost:.4}")).dark_gray());
    }
    let right_width: usize = right.iter().map(Span::width).sum::<usize>() + 1;
    let effort = s
        .effort
        .map(|e| format!(" · effort {}", e.as_str()))
        .unwrap_or_default();
    let left = format!(
        " smith · {}{effort} · {} mode · {}",
        s.model, s.mode, s.root
    );
    let room = (area.width as usize).saturating_sub(right_width + 1);
    let left = truncate(&printable(&left), room);
    let gap = (area.width as usize).saturating_sub(left.width() + right_width);
    let mut spans = vec![Span::raw(left).dark_gray(), Span::raw(" ".repeat(gap))];
    spans.extend(right);
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn draw_approval(frame: &mut Frame, app: &App, area: Rect) {
    let Some(pending) = &app.pending else {
        return;
    };
    let request = &pending.request;
    let width = area.width.saturating_sub(4).clamp(20, 90);
    let inner_width = width.saturating_sub(4) as usize;
    let mut lines: Vec<Line<'static>> = Vec::new();
    for l in wrap_words(&printable(&request.title), inner_width) {
        lines.push(Line::from(l).bold());
    }
    lines.push(Line::default());
    for l in wrap_words(&printable(&request.reason), inner_width) {
        // Outside the sandbox, the reason (the model's justification) is what the user decides on.
        lines.push(if request.unsandboxed {
            Line::from(l).fg(Color::Red)
        } else {
            Line::from(l).dark_gray()
        });
    }
    let input = serde_json::to_string_pretty(&request.input).unwrap_or_default();
    let room = (area.height as usize)
        .saturating_sub(lines.len() + 8)
        .clamp(3, 24);
    if let Some(diff) = &request.preview {
        lines.push(Line::default());
        let rows: Vec<&str> = diff.lines().collect();
        for row in rows.iter().take(room) {
            lines.push(
                Line::from(truncate(&printable(row), inner_width))
                    .style(line_style(diff_kind(row))),
            );
        }
        if rows.len() > room {
            lines.push(
                Line::from(format!(
                    "… {} more lines: [v] shows them all",
                    rows.len() - room
                ))
                .dark_gray(),
            );
        }
    } else if input != "{}" && input != "null" {
        lines.push(Line::default());
        let input_lines: Vec<&str> = input.lines().collect();
        for l in input_lines.iter().take(8) {
            lines.push(Line::from(truncate(&printable(l), inner_width)).fg(Color::Blue));
        }
        if input_lines.len() > 8 {
            lines.push(Line::from(format!("… {} more lines", input_lines.len() - 8)).dark_gray());
        }
    }
    lines.push(Line::default());
    let mut keys = vec!["[y] ".green().bold(), Span::raw("allow  ")];
    if request.preview.is_some() {
        keys.push("[v] ".cyan().bold());
        keys.push(Span::raw("view diff  "));
    }
    if let Some(scope) = &request.scope {
        keys.push("[a] ".green().bold());
        keys.push(Span::raw(format!(
            "always allow {}  ",
            truncate(&printable(scope), 30)
        )));
    }
    keys.push("[n] ".red().bold());
    keys.push(Span::raw("deny"));
    lines.push(Line::from(keys));

    let height = u16::try_from(lines.len())
        .unwrap_or(u16::MAX)
        .saturating_add(2)
        .min(area.height);
    let popup = area.centered(Constraint::Length(width), Constraint::Length(height));
    let block = if request.unsandboxed {
        Block::bordered()
            .title(" Allow this OUTSIDE the sandbox? ".bold())
            .border_style(Style::new().fg(Color::Red))
    } else {
        Block::bordered()
            .title(" Allow this? ")
            .border_style(Style::new().fg(Color::Yellow))
    };
    frame.render_widget(Clear, popup);
    frame.render_widget(Paragraph::new(lines).block(block), popup);
}

/// The `@file` matches, in a box sitting on the input's top edge, the selected one highlighted.
fn draw_completion(
    frame: &mut Frame,
    completion: &Completion,
    loading: bool,
    input: Rect,
    above: Rect,
) {
    let commands = completion.kind == crate::complete::Kind::Command;
    let rows: Vec<Line<'static>> = if completion.matches.is_empty() {
        let note = if commands {
            " no matching command; /help lists them"
        } else if loading {
            " loading files…"
        } else {
            " no matching files"
        };
        vec![Line::from(note).dark_gray()]
    } else {
        let name_width = completion
            .matches
            .iter()
            .map(|m| m.width())
            .max()
            .unwrap_or(0);
        completion
            .matches
            .iter()
            .enumerate()
            .map(|(i, name)| {
                let selected = i == completion.selected;
                let safe_name = printable(name);
                let mut spans = if commands {
                    vec![Span::raw(format!(" /{safe_name:<name_width$}  "))]
                } else {
                    vec![Span::raw(format!(" {safe_name} "))]
                };
                if let Some(what) = completion.details.get(i) {
                    let safe_what = printable(what);
                    spans.push(if selected {
                        Span::raw(format!("{safe_what} "))
                    } else {
                        Span::styled(format!("{safe_what} "), Style::new().fg(Color::DarkGray))
                    });
                }
                let line = Line::from(spans);
                if selected {
                    line.style(Style::new().fg(Color::Black).bg(Color::Cyan))
                } else {
                    line
                }
            })
            .collect()
    };
    let width = rows
        .iter()
        .map(Line::width)
        .max()
        .unwrap_or(0)
        .saturating_add(2)
        .clamp(24, input.width.saturating_sub(2).max(24) as usize);
    let height = (rows.len() + 2).min(above.height as usize);
    if height < 3 {
        return;
    }
    let area = Rect {
        x: input.x + 1,
        y: input.y.saturating_sub(height as u16),
        width: u16::try_from(width)
            .unwrap_or(u16::MAX)
            .min(input.width.saturating_sub(1)),
        height: height as u16,
    };
    let block = Block::bordered()
        .title_bottom(
            Line::from(if commands {
                " Enter runs · Tab completes · Esc closes "
            } else {
                " Tab takes · Esc closes "
            })
            .dark_gray(),
        )
        .border_style(Style::new().fg(Color::Cyan));
    let inner = block.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    frame.render_widget(Paragraph::new(rows), inner);
}

/// The chats, one per tab: number, name, and whether each is working (●) or waiting for an approval (?).
/// A chat's label in the tab row.
fn tab_label(i: usize, tab: &Tab) -> String {
    let mark = if tab.asking {
        " ?"
    } else if tab.busy {
        " ●"
    } else {
        ""
    };
    format!(" {} {}{mark} ", i + 1, printable(&tab.name))
}

/// The chat whose tab is at `column` of the tab row (the top row, shown with more than one chat).
pub(crate) fn tab_at(tabs: &[Tab], column: u16) -> Option<usize> {
    if tabs.len() < 2 {
        return None;
    }
    let mut end = 0usize;
    for (i, tab) in tabs.iter().enumerate() {
        end += tab_label(i, tab).width();
        if usize::from(column) < end {
            return Some(i);
        }
    }
    None
}

fn draw_tabs(frame: &mut Frame, app: &App, area: Rect) {
    let mut spans = Vec::new();
    for (i, tab) in app.tabs.iter().enumerate() {
        let label = tab_label(i, tab);
        spans.push(if i == app.active_tab {
            Span::styled(label, Style::new().fg(Color::Black).bg(Color::Cyan).bold())
        } else if tab.asking {
            Span::styled(label, Style::new().fg(Color::Yellow))
        } else {
            Span::styled(label, Style::new().fg(Color::DarkGray))
        });
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// Diff lines shown under an edit in the transcript; Ctrl+O shows the rest.
const TRANSCRIPT_DIFF_LINES: usize = 12;

fn line_style(kind: LineKind) -> Style {
    match kind {
        LineKind::Text => Style::new(),
        LineKind::Heading => Style::new().fg(Color::Cyan).bold(),
        LineKind::Added => Style::new().fg(Color::Green),
        LineKind::Removed => Style::new().fg(Color::Red),
        LineKind::DiffMeta => Style::new().fg(Color::Cyan),
    }
}

/// The viewer over the whole screen; clamps its scroll to the text.
pub(crate) fn draw_viewer(frame: &mut Frame, area: Rect, viewer: &mut Viewer) {
    let block = Block::bordered()
        .title(format!(
            " {} ",
            truncate(
                &printable(&viewer.title),
                area.width.saturating_sub(6) as usize
            )
        ))
        .title_bottom(Line::from(" ↑↓ PgUp/PgDn scroll · g/G top/end · Esc closes ").dark_gray())
        .border_style(Style::new().fg(Color::Cyan));
    let inner = block.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    let width = inner.width.max(1) as usize;
    let mut rows: Vec<Line<'static>> = Vec::new();
    for (text, kind) in &viewer.lines {
        let style = line_style(*kind);
        for row in wrap_hard(&printable(text), width) {
            rows.push(Line::from(row).style(style));
        }
    }
    let height = inner.height as usize;
    viewer.scroll = viewer.scroll.min(rows.len().saturating_sub(height));
    let shown: Vec<Line<'static>> = rows.into_iter().skip(viewer.scroll).take(height).collect();
    frame.render_widget(Paragraph::new(shown), inner);
}

/// `text` in the middle of an empty screen.
pub(crate) fn draw_message(frame: &mut Frame, text: &str) {
    let area = frame.area();
    let rows = wrap_words(
        &printable(text),
        area.width.saturating_sub(4).max(1) as usize,
    );
    let height = u16::try_from(rows.len()).unwrap_or(1).min(area.height);
    let lines: Vec<Line<'static>> = rows
        .into_iter()
        .map(|r| Line::from(r).dark_gray())
        .collect();
    let middle = area.centered(Constraint::Percentage(100), Constraint::Length(height));
    frame.render_widget(Paragraph::new(lines).centered(), middle);
}

/// A picker in `area`: its body (cut to fit), the choices (scrolled to the selected one) and the keys.
pub(crate) fn draw_picker(frame: &mut Frame, area: Rect, picker: &Picker) {
    let block = Block::bordered()
        .title(format!(" {} ", printable(&picker.title)))
        .border_style(Style::new().fg(Color::Cyan));
    let inner = block.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    let width = inner.width.max(1) as usize;
    let height = inner.height as usize;

    let mut keys = vec![
        "↑↓ ".cyan().bold(),
        Span::raw("move  "),
        "Enter ".cyan().bold(),
    ];
    keys.push(Span::raw(if picker.save_key {
        "this session  "
    } else {
        "choose  "
    }));
    if picker.save_key {
        keys.push("s ".cyan().bold());
        keys.push(Span::raw("make it the default  "));
    }
    keys.push("Esc ".cyan().bold());
    keys.push(Span::raw("cancel"));

    // Choices get up to half the room (at least 3 rows); the body gets the rest.
    let choice_rows = picker
        .choices
        .len()
        .min(height.saturating_sub(2).max(1))
        .min((height / 2).max(3));
    let body_rows = height.saturating_sub(choice_rows + 2);
    let mut lines: Vec<Line<'static>> = Vec::new();
    let body = wrap_words(&printable(&picker.body), width);
    let cut = body.len() > body_rows;
    for (i, row) in body.into_iter().take(body_rows).enumerate() {
        if cut && i + 1 == body_rows {
            lines.push(Line::from("…").dark_gray());
        } else {
            lines.push(Line::from(row));
        }
    }
    while lines.len() < body_rows {
        lines.push(Line::default());
    }
    if body_rows > 0 {
        lines.push(Line::default());
    }
    let first = (picker.selected + 1).saturating_sub(choice_rows);
    for (i, choice) in picker
        .choices
        .iter()
        .enumerate()
        .skip(first)
        .take(choice_rows)
    {
        let selected = i == picker.selected;
        let mark = if selected { "› " } else { "  " };
        let label = truncate(&printable(&choice.label), width.saturating_sub(2));
        let room = width.saturating_sub(2 + label.width() + 2);
        let mut spans = vec![
            Span::styled(mark, Style::new().fg(Color::Cyan).bold()),
            if selected {
                Span::styled(label, Style::new().fg(Color::Cyan).bold())
            } else {
                Span::raw(label)
            },
        ];
        if !choice.detail.is_empty() && room > 3 {
            spans.push(Span::raw("  "));
            spans.push(truncate(&printable(&choice.detail), room).dark_gray());
        }
        lines.push(Line::from(spans));
    }
    lines.push(Line::from(keys));
    frame.render_widget(Paragraph::new(lines), inner);
}

/// A [`SecretInput`]: its body, a dot per character typed, and the keys.
pub(crate) fn draw_secret(frame: &mut Frame, area: Rect, input: &SecretInput) {
    let block = Block::bordered()
        .title(format!(" {} ", printable(&input.title)))
        .border_style(Style::new().fg(Color::Cyan));
    let inner = block.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    let width = inner.width.max(1) as usize;
    let mut lines: Vec<Line<'static>> = wrap_words(&printable(&input.body), width)
        .into_iter()
        .map(Line::from)
        .collect();
    lines.push(Line::default());
    let typed = input.chars();
    let field = if typed == 0 {
        "paste it here (it isn't shown)".dark_gray()
    } else {
        let dots = "•".repeat(typed.min(width.saturating_sub(20).max(1)));
        Span::raw(format!("{dots} ({typed} characters)"))
    };
    lines.push(Line::from(vec!["› ".cyan().bold(), field]));
    lines.push(Line::default());
    lines.push(Line::from(vec![
        "Enter ".cyan().bold(),
        Span::raw("continue  "),
        "Ctrl+U ".cyan().bold(),
        Span::raw("clear  "),
        "Esc ".cyan().bold(),
        Span::raw("back"),
    ]));
    frame.render_widget(Paragraph::new(lines), inner);
}

/// 1234 → "1.2k".
pub(crate) fn short_count(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => format!("{:.1}k", n as f64 / 1e3),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

pub(crate) fn truncate(s: &str, width: usize) -> String {
    if s.width() <= width {
        return s.to_owned();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in s.chars() {
        let w = c.width().unwrap_or(0);
        if used + w + 1 > width {
            break;
        }
        used += w;
        out.push(c);
    }
    out.push('…');
    out
}

/// Columns between tab stops.
const TAB_WIDTH: usize = 4;

/// `text` safe to put on screen: tabs become spaces (to the next tab stop), and other control characters (escape
/// sequences from a tool's output, carriage returns) are dropped.
pub(crate) fn printable(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut col = 0;
    for c in text.chars() {
        match c {
            '\n' => {
                out.push('\n');
                col = 0;
            }
            '\t' => {
                let n = TAB_WIDTH - col % TAB_WIDTH;
                out.extend(std::iter::repeat_n(' ', n));
                col += n;
            }
            c if c.is_control() => {}
            c => {
                out.push(c);
                col += c.width().unwrap_or(0);
            }
        }
    }
    out
}

/// Splits `text` into rows of at most `width` columns, breaking at spaces where it can.
pub(crate) fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut rows = Vec::new();
    for line in text.split('\n') {
        let mut row = String::new();
        let mut row_width = 0;
        for word in line.split_inclusive(' ') {
            let w = word.width();
            if row_width + word.trim_end().width() > width && row_width > 0 {
                rows.push(row.trim_end().to_owned());
                row = String::new();
                row_width = 0;
            }
            if w > width {
                // A word wider than the row: break it anywhere.
                for c in word.chars() {
                    let cw = c.width().unwrap_or(0);
                    if row_width + cw > width {
                        rows.push(std::mem::take(&mut row));
                        row_width = 0;
                    }
                    row.push(c);
                    row_width += cw;
                }
            } else {
                row.push_str(word);
                row_width += w;
            }
        }
        rows.push(row.trim_end().to_owned());
    }
    rows
}

/// Splits `text` into rows of at most `width` columns, anywhere: the prompt box, where the cursor must line up.
fn wrap_hard(text: &str, width: usize) -> Vec<String> {
    let mut rows = vec![String::new()];
    let mut used = 0;
    for c in text.chars() {
        if c == '\n' {
            rows.push(String::new());
            used = 0;
            continue;
        }
        let w = c.width().unwrap_or(0);
        if used + w > width {
            rows.push(String::new());
            used = 0;
        }
        if let Some(row) = rows.last_mut() {
            row.push(c);
        }
        used += w;
    }
    rows
}

/// The (row, column) of the cursor at char `cursor` of `text`, wrapped like [`wrap_hard`].
fn cursor_at(text: &str, cursor: usize, width: usize) -> (usize, usize) {
    let (mut row, mut col) = (0, 0);
    for c in text.chars().take(cursor) {
        if c == '\n' {
            row += 1;
            col = 0;
            continue;
        }
        let w = c.width().unwrap_or(0);
        if col + w > width {
            row += 1;
            col = 0;
        }
        col += w;
    }
    if col >= width {
        row += 1;
        col = 0;
    }
    (row, col)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let status_row = |app: &mut App, panel: &Panel| {
            let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 10))
                .expect("terminal");
            terminal.draw(|f| draw(f, app, panel)).expect("draw");
            let buffer = terminal.backend().buffer();
            (0..buffer.area.width)
                .map(|x| buffer[(x, buffer.area.height - 1)].symbol().to_owned())
                .collect::<String>()
        };
        assert!(status_row(&mut app, &Panel::default()).contains("to-do 1/2 done"));
        let mut shown = Panel::default();
        shown.shown = true;
        assert!(
            !status_row(&mut app, &shown).contains("to-do"),
            "the panel lists it"
        );
        app.todos[1].status = TodoStatus::Completed;
        assert!(
            !status_row(&mut app, &Panel::default()).contains("to-do"),
            "all done"
        );
    }

    #[test]
    fn clicks_find_their_tab() {
        let tab = |name: &str, busy| Tab {
            name: name.into(),
            busy,
            asking: false,
            model: String::new(),
        };
        // " 1 one ● " is 9 columns, " 2 two " 7.
        let tabs = [tab("one", true), tab("two", false)];
        assert_eq!(tab_at(&tabs, 0), Some(0));
        assert_eq!(tab_at(&tabs, 8), Some(0));
        assert_eq!(tab_at(&tabs, 9), Some(1));
        assert_eq!(tab_at(&tabs, 15), Some(1));
        assert_eq!(tab_at(&tabs, 16), None);
        assert_eq!(tab_at(&tabs[..1], 0), None, "no tab row with one chat");
    }

    #[test]
    fn wraps_at_spaces_and_breaks_long_words() {
        assert_eq!(wrap_words("one two three", 7), ["one two", "three"]);
        assert_eq!(wrap_words("abcdefghij", 4), ["abcd", "efgh", "ij"]);
        assert_eq!(wrap_words("a\n\nb", 10), ["a", "", "b"]);
        assert_eq!(wrap_hard("abcde", 2), ["ab", "cd", "e"]);
        assert_eq!(cursor_at("abcde", 5, 2), (2, 1));
        assert_eq!(cursor_at("ab", 2, 2), (1, 0));
        assert_eq!(cursor_at("a\nb", 3, 5), (1, 1));
    }

    #[test]
    fn tabs_expand_and_control_characters_go() {
        assert_eq!(printable("     1\t# title"), "     1  # title");
        assert_eq!(printable("a\tb\n\tc"), "a   b\n    c");
        assert_eq!(printable("\u{1b}[31mred\u{1b}[0m\r"), "[31mred[0m");
    }

    #[test]
    fn counts_are_short() {
        assert_eq!(short_count(999), "999");
        assert_eq!(short_count(12_345), "12.3k");
        assert_eq!(short_count(2_500_000), "2.5M");
    }
}
