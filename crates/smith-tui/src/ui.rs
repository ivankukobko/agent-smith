//! Drawing the app: the transcript, the prompt box, the status line and the approval popup.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Modifier, Style, Stylize};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

mod approval;
mod entries;

use approval::draw_approval;
use entries::entry_lines;

use crate::app::{App, ApprovalButton, Entry, ToolState, TranscriptTarget};
use crate::appearance::{Appearance, Palette, strip_colors};
use crate::complete::Completion;
pub(crate) use crate::draw_overlays::{draw_message, draw_picker, draw_secret, draw_viewer};
use crate::draw_overlays::{highlight_line_matches, line_plain_text};
use crate::panel::Panel;
use crate::tabs::draw_tabs;
pub(crate) use crate::tabs::{TabHit, tab_at};
use crate::text::{
    cursor_at, printable, short_count, truncate, truncate_spans, wrap_hard, wrap_words,
};
use crate::toast::{Toast, ToastKind};
use crate::viewer::{LineKind, diff_kind};

/// Most rows the prompt box grows to, borders included.
const MAX_INPUT_ROWS: u16 = 10;

/// Spinner frames shown while a prompt, shell command, compaction or reload is running.
const SPINNER: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

fn spinner_glyph(since: Option<std::time::Instant>) -> &'static str {
    let step = since.map_or(0, |t| (t.elapsed().as_millis() / 100) as usize);
    SPINNER[step % SPINNER.len()]
}

/// Formats an elapsed duration for the busy status indicator: empty under 1s, then `3s`, `1m 05s`, `1h 02m`.
pub(crate) fn format_elapsed(d: std::time::Duration) -> String {
    let secs = d.as_secs();
    match secs {
        0 => String::new(),
        1..60 => format!(" {secs}s"),
        60..3600 => format!(" {}m {:02}s", secs / 60, secs % 60),
        _ => format!(" {}h {:02}m", secs / 3600, (secs % 3600) / 60),
    }
}

/// Cached rendered lines for each transcript entry, invalidated per entry on content/state change and
/// globally when the transcript width or terminal appearance changes.
#[derive(Debug, Default)]
pub(crate) struct RenderCache {
    width: usize,
    appearance: Appearance,
    entries: Vec<(u64, Vec<Line<'static>>)>,
}

impl RenderCache {
    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

fn entry_fingerprint(entry: &Entry, expanded: bool, spinner: &str, streaming: bool) -> u64 {
    let mut h = DefaultHasher::new();
    std::mem::discriminant(entry).hash(&mut h);
    match entry {
        Entry::User(s) | Entry::Assistant(s) | Entry::Notice(s) | Entry::Error(s) => {
            s.hash(&mut h);
        }
        Entry::Reasoning(s) => {
            expanded.hash(&mut h);
            streaming.hash(&mut h);
            s.hash(&mut h);
        }
        Entry::Tool {
            title,
            state,
            preview,
            diff,
            ..
        } => {
            title.hash(&mut h);
            std::mem::discriminant(state).hash(&mut h);
            if *state == ToolState::Running {
                spinner.hash(&mut h);
            }
            diff.hash(&mut h);
            preview.hash(&mut h);
        }
    }
    h.finish()
}

/// `area` (below the tab row) split into the main part and the side panel when docked (wide windows).
fn split_panel(area: Rect, panel: &Panel) -> Option<(Rect, Rect)> {
    if !panel.shown || area.width < crate::panel::MIN_WINDOW {
        return None;
    }
    let width = panel.width.clamp(
        crate::panel::MIN_WIDTH,
        crate::panel::MAX_WIDTH.min(area.width.saturating_sub(40).max(crate::panel::MIN_WIDTH)),
    );
    let [main, side] =
        Layout::horizontal([Constraint::Min(1), Constraint::Length(width)]).areas(area);
    Some((main, side))
}

/// Floating drawer rect for the side panel on narrow windows (`width < MIN_WINDOW`).
fn drawer_panel(area: Rect, panel: &Panel) -> Option<Rect> {
    if !panel.shown || area.width >= crate::panel::MIN_WINDOW || area.width < 26 || area.height < 6
    {
        return None;
    }
    let width = panel
        .width
        .min(area.width.saturating_sub(4))
        .max(crate::panel::MIN_WIDTH.min(area.width.saturating_sub(2)));
    Some(Rect {
        x: area.right().saturating_sub(width),
        y: area.y,
        width,
        height: area.height.saturating_sub(1),
    })
}

/// Where the side panel is drawn in a screen of `screen`, and whether it is a floating drawer (`true`) rather
/// than docked (`false`).
pub(crate) fn panel_area(screen: Rect, panel: &Panel) -> Option<(Rect, bool)> {
    let mut area = screen;
    area.y += 1;
    area.height = area.height.saturating_sub(1);
    if let Some((_, side)) = split_panel(area, panel) {
        Some((side, false))
    } else {
        drawer_panel(area, panel).map(|drawer| (drawer, true))
    }
}

pub fn draw(frame: &mut Frame, app: &mut App, panel: &mut Panel) {
    let palette = Palette::from(app.appearance);
    let [tabs, rest] =
        Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(frame.area());
    draw_tabs(frame, app, tabs, palette);
    let mut area = rest;
    let docked = split_panel(area, panel);
    if let Some((main, side)) = docked {
        crate::panel::draw(frame, side, app, panel, false);
        area = main;
    }
    let drawer = drawer_panel(rest, panel);
    // Borders take two columns and the prompt glyph two more.
    let inner_width = area.width.saturating_sub(4).max(1) as usize;
    let input_rows = wrap_hard(&app.input, inner_width)
        .len()
        .max(cursor_at(&app.input, app.cursor, inner_width).0 + 1);
    let input_height = u16::try_from(input_rows)
        .unwrap_or(u16::MAX)
        .saturating_add(2)
        .min(MAX_INPUT_ROWS);
    let bar_rows: u16 = u16::from(app.search.active || !app.search.query.is_empty())
        + u16::from(!app.queued.is_empty());
    let [transcript, bars, input, status] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(bar_rows),
        Constraint::Length(input_height),
        Constraint::Length(1),
    ])
    .areas(area);
    draw_transcript(frame, app, transcript, palette);
    if !app.toasts.is_empty() {
        draw_toasts(frame, &app.toasts, transcript, palette);
    }
    let mut bar_y = bars.y;
    if app.search.active || !app.search.query.is_empty() {
        let row = Rect {
            x: bars.x,
            y: bar_y,
            width: bars.width,
            height: 1,
        };
        draw_search_bar(frame, app, row, palette);
        bar_y = bar_y.saturating_add(1);
    }
    if !app.queued.is_empty() {
        let row = Rect {
            x: bars.x,
            y: bar_y,
            width: bars.width,
            height: 1,
        };
        draw_queued_bar(frame, app, row, palette);
    }
    draw_input(frame, app, input, palette);
    draw_status(
        frame,
        app,
        status,
        docked.is_none() && drawer.is_none(),
        palette,
    );
    if let Some(completion) = &app.completion {
        draw_completion(
            frame,
            completion,
            app.files.is_none(),
            input,
            transcript,
            palette,
        );
    }
    if let Some(drawer_rect) = drawer {
        crate::panel::draw(frame, drawer_rect, app, panel, true);
    }
    app.approval_buttons.clear();
    if let Some(viewer) = &mut app.viewer {
        draw_viewer(frame, area, viewer, palette);
    } else if app.pending.is_some() {
        draw_approval(frame, app, area, palette);
    } else if let Some(picker) = &app.picker {
        let width = area.width.saturating_sub(4).clamp(20, 100);
        let height = area.height.saturating_sub(4).clamp(6, 24);
        draw_picker(
            frame,
            area.centered(Constraint::Length(width), Constraint::Length(height)),
            picker,
            app.appearance,
        );
    }
    if palette.no_color {
        strip_colors(frame.buffer_mut());
    }
}

fn draw_transcript(frame: &mut Frame, app: &mut App, area: Rect, palette: Palette) {
    let width = area.width.max(1) as usize;
    let spinner = spinner_glyph(app.busy_since);
    let entry_count = app.entries.len();
    if app.render_cache.width != width || app.render_cache.appearance != app.appearance {
        app.render_cache.width = width;
        app.render_cache.appearance = app.appearance;
        app.render_cache.entries.clear();
    }
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut targets: Vec<Option<TranscriptTarget>> = Vec::new();
    for idx in 0..entry_count {
        if !lines.is_empty() {
            lines.push(Line::default());
            targets.push(None);
        }
        let expanded =
            matches!(app.entries[idx], Entry::Reasoning(_)) && app.is_reasoning_expanded(idx);
        let streaming = app.busy && idx + 1 == entry_count;
        let fp = entry_fingerprint(&app.entries[idx], expanded, spinner, streaming);
        let hit = app
            .render_cache
            .entries
            .get(idx)
            .is_some_and(|(cached_fp, _)| *cached_fp == fp);
        if !hit {
            let mut rendered = Vec::new();
            entry_lines(
                &app.entries[idx],
                width,
                spinner,
                expanded,
                streaming,
                palette,
                &mut rendered,
            );
            if idx < app.render_cache.entries.len() {
                app.render_cache.entries[idx] = (fp, rendered);
            } else {
                app.render_cache.entries.push((fp, rendered));
            }
        }
        let cached = &app.render_cache.entries[idx].1;
        let target = match app.entries[idx] {
            Entry::Tool { .. } => Some(TranscriptTarget::Tool(idx)),
            Entry::Reasoning(_) => Some(TranscriptTarget::Reasoning(idx)),
            _ => None,
        };
        lines.extend(cached.iter().cloned());
        targets.extend(std::iter::repeat_n(target, cached.len()));
    }
    app.render_cache.entries.truncate(entry_count);

    let height = area.height as usize;
    let total_lines = lines.len();
    let max_scroll = total_lines.saturating_sub(height);

    // Incremental transcript search (`Ctrl+F`): locate matching rows and optionally jump to the active one.
    if !app.search.query.is_empty() {
        let needle = app.search.query.to_lowercase();
        let matches: Vec<usize> = lines
            .iter()
            .enumerate()
            .filter_map(|(i, line)| {
                line_plain_text(line)
                    .to_lowercase()
                    .contains(&needle)
                    .then_some(i)
            })
            .collect();
        app.search.match_rows = matches;
        if app.search.match_rows.is_empty() {
            app.search.current = 0;
        } else {
            app.search.current = app.search.current.min(app.search.match_rows.len() - 1);
            if app.search.jump && height > 0 {
                let target_row = app.search.match_rows[app.search.current];
                // `scroll` counts rows from the bottom; center `target_row` in the viewport.
                let desired_end = (target_row + height / 2 + 1).min(total_lines);
                app.scroll = total_lines.saturating_sub(desired_end).min(max_scroll);
            }
        }
        app.search.jump = false;
    } else {
        app.search.match_rows.clear();
        app.search.current = 0;
        app.search.jump = false;
    }

    app.scroll = app.scroll.min(max_scroll);
    let end = total_lines - app.scroll;
    let start = end.saturating_sub(height);
    let active_match_row = app.search.match_rows.get(app.search.current).copied();
    let mut visible: Vec<Line<'static>> = lines.drain(start..end).collect();
    if !app.search.query.is_empty() {
        for (offset, line) in visible.iter_mut().enumerate() {
            let row_idx = start + offset;
            if app.search.match_rows.binary_search(&row_idx).is_ok() {
                highlight_line_matches(
                    line,
                    &app.search.query,
                    Some(row_idx) == active_match_row,
                    palette,
                );
            }
        }
    }
    app.transcript_area = area;
    app.row_targets = targets.drain(start..end).collect();
    frame.render_widget(Paragraph::new(Text::from(visible)), area);
}

fn draw_search_bar(frame: &mut Frame, app: &App, area: Rect, palette: Palette) {
    let width = area.width as usize;
    let count = if app.search.query.is_empty() {
        String::new()
    } else if app.search.match_rows.is_empty() {
        "  (no matches)".to_owned()
    } else {
        format!(
            "  ({}/{})",
            app.search.current + 1,
            app.search.match_rows.len()
        )
    };
    let hint = "  ·  ↑↓/Enter next · Esc close";
    let spans = truncate_spans(
        vec![
            Span::styled(" Find: ", palette.accent().bold()),
            Span::raw(printable(&app.search.query)),
            Span::styled(if app.search.active { "▏" } else { "" }, palette.accent()),
            Span::styled(count, palette.dim()),
            Span::styled(hint, palette.dim()),
        ],
        width,
    );
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn draw_queued_bar(frame: &mut Frame, app: &App, area: Rect, palette: Palette) {
    let width = area.width as usize;
    let count = app.queued.len();
    let preview = app
        .queued
        .front()
        .and_then(|q| q.lines().next())
        .map(printable)
        .unwrap_or_default();
    let hint = "  ·  Alt+↑ edit · Alt+X drop";
    let label = format!(" ◷ Queued ({count}): ");
    let room = width.saturating_sub(label.width() + hint.width() + 2);
    let spans = truncate_spans(
        vec![
            Span::styled(label, Style::new().fg(palette.warn).bold()),
            Span::raw(format!("\"{}\"", truncate(&preview, room))),
            Span::styled(hint, palette.dim()),
        ],
        width,
    );
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// Floating toast cards stacked in the top-right corner of the transcript.
fn draw_toasts(
    frame: &mut Frame,
    toasts: &std::collections::VecDeque<Toast>,
    area: Rect,
    palette: Palette,
) {
    if area.width < 20 || area.height < 3 {
        return;
    }
    let max_box_width = area.width.saturating_sub(2).min(56) as usize;
    let mut y = area.y;
    for toast in toasts {
        let (glyph, border_color) = match toast.kind {
            ToastKind::Info => ("· ", palette.accent),
            ToastKind::Warn => ("! ", palette.warn),
        };
        let inner_max = max_box_width.saturating_sub(4).max(1);
        let text = format!("{glyph}{}", printable(&toast.message));
        let mut wrapped = wrap_words(&text, inner_max);
        if wrapped.len() > 2 {
            wrapped.truncate(2);
            if let Some(last) = wrapped.last_mut() {
                *last = truncate(last, inner_max.saturating_sub(1));
                last.push('…');
            }
        }
        let content_width = wrapped.iter().map(|l| l.width()).max().unwrap_or(1);
        let box_width = u16::try_from(content_width + 4)
            .unwrap_or(area.width)
            .min(area.width);
        let box_height = u16::try_from(wrapped.len() + 2).unwrap_or(3);
        if y.saturating_add(box_height) > area.bottom() {
            break;
        }
        let rect = Rect {
            x: area.right().saturating_sub(box_width + 1),
            y,
            width: box_width,
            height: box_height,
        };
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().fg(border_color));
        let lines: Vec<Line<'static>> = wrapped
            .into_iter()
            .map(|l| Line::from(format!(" {l}")))
            .collect();
        frame.render_widget(Clear, rect);
        frame.render_widget(Paragraph::new(lines).block(block), rect);
        y = y.saturating_add(box_height);
    }
}

fn draw_input(frame: &mut Frame, app: &App, area: Rect, palette: Palette) {
    let accent = if app.busy {
        palette.dim
    } else {
        palette.accent
    };
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(accent));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let [glyph, text_area] =
        Layout::horizontal([Constraint::Length(2), Constraint::Min(1)]).areas(inner);
    frame.render_widget(Paragraph::new(Line::from("› ").fg(accent).bold()), glyph);
    let width = text_area.width.max(1) as usize;
    let rows = wrap_hard(&app.input, width);
    let (row, col) = cursor_at(&app.input, app.cursor, width);
    // Keep the cursor's row in view.
    let skip = (row + 1).saturating_sub(text_area.height as usize);
    let text: Vec<Line<'static>> = rows.into_iter().skip(skip).map(Line::from).collect();
    frame.render_widget(Paragraph::new(text), text_area);
    if text_area.height > 0
        && text_area.width > 0
        && app.pending.is_none()
        && app.picker.is_none()
        && app.viewer.is_none()
        && !app.search.active
    {
        let x = text_area.x.saturating_add(u16::try_from(col).unwrap_or(0));
        let y = text_area
            .y
            .saturating_add(u16::try_from(row.saturating_sub(skip)).unwrap_or(0));
        frame.set_cursor_position(Position::new(
            x.min(text_area.right().saturating_sub(1)),
            y.min(text_area.bottom().saturating_sub(1)),
        ));
    }
}

/// `todos`: show the to-do progress (the panel, which lists it, is hidden).
fn draw_status(frame: &mut Frame, app: &App, area: Rect, todos: bool, palette: Palette) {
    let s = &app.status;
    let dim = palette.dim();
    // Right: the numbers, which matter most while working; left: model, mode, root, cut to fit.
    let mut right: Vec<Span<'static>> = Vec::new();
    let mut add = |span: Span<'static>| {
        if !right.is_empty() {
            right.push(Span::styled(" · ", dim));
        }
        right.push(span);
    };
    if let Some(server) = &app.server {
        add(if server.up {
            Span::styled(
                format!("● {}", server.provider),
                Style::new().fg(palette.ok),
            )
        } else {
            Span::styled(
                format!("○ {} not running", server.provider),
                Style::new().fg(palette.err).bold(),
            )
        });
    }
    if app.scroll > 0 {
        add(Span::styled(
            format!("↑{} lines (PageDown)", app.scroll),
            dim,
        ));
    }
    if let Some(goal) = app.goal.as_ref().filter(|g| g.active) {
        let state = match goal.state {
            smith_core::GoalState::Checking => " · checking",
            _ => "",
        };
        add(Span::styled(
            format!("goal {}/{}{state}", goal.round, goal.max_rounds),
            palette.accent(),
        ));
    }
    if todos
        && app
            .todos
            .iter()
            .any(|t| t.status != smith_core::TodoStatus::Completed)
    {
        add(Span::styled(
            format!("to-do {}", smith_core::todo_progress(&app.todos)),
            dim,
        ));
    }
    match s.context {
        Some((used, Some(window))) if window > 0 => {
            let percent = used.saturating_mul(100) / window;
            let style = match percent {
                0..60 => dim,
                60..85 => Style::new().fg(palette.warn),
                _ => Style::new().fg(palette.err),
            };
            add(Span::styled(
                format!("context {percent}% of {}", short_count(window)),
                style,
            ));
        }
        Some((used, _)) => add(Span::styled(format!("context {}", short_count(used)), dim)),
        None => {}
    }
    if s.tokens > 0 {
        add(Span::styled(
            format!("{} tokens", short_count(s.tokens)),
            dim,
        ));
    }
    if let Some(cost) = s.cost_usd {
        add(Span::styled(format!("${cost:.4}"), dim));
    }
    let right_width: usize = right.iter().map(Span::width).sum::<usize>() + 1;
    let effort = s
        .effort
        .map(|e| format!(" · effort {}", e.as_str()))
        .unwrap_or_default();
    let plan = if s.on_plan() {
        " · Using ChatGPT plan"
    } else {
        ""
    };
    let mut left_spans: Vec<Span<'static>> = vec![
        Span::styled(
            printable(&format!(" smith · {}{effort}{plan} · ", s.model)),
            dim,
        ),
        Span::styled(format!("{} mode", s.mode), palette.mode_style(s.mode)),
    ];
    if s.level != smith_config::TrustLevel::Standard {
        left_spans.push(Span::styled(
            format!(" · {}", s.level),
            Style::new().fg(palette.warn),
        ));
    }
    left_spans.push(Span::styled(printable(&format!(" · {}", s.root)), dim));
    // The hints come last so they are the first thing cut when the terminal is narrow.
    if app.busy {
        let spinner = spinner_glyph(app.busy_since);
        let elapsed = app
            .busy_since
            .map(|t| format_elapsed(t.elapsed()))
            .unwrap_or_default();
        left_spans.push(Span::styled("  ·  ", dim));
        left_spans.push(Span::styled(
            format!("{spinner} working{elapsed}"),
            Style::new().fg(palette.warn),
        ));
        left_spans.push(Span::styled(", Ctrl+C cancels", dim));
    } else {
        left_spans.push(Span::styled("  ·  /help  ·  Shift+Tab mode", dim));
    }
    let room = (area.width as usize).saturating_sub(right_width + 1);
    let left = truncate_spans(left_spans, room);
    let left_width: usize = left.iter().map(Span::width).sum();
    let gap = (area.width as usize).saturating_sub(left_width + right_width);
    let mut spans = left;
    spans.push(Span::raw(" ".repeat(gap)));
    spans.extend(right);
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// The `@file` matches, in a box sitting on the input's top edge, the selected one highlighted.
fn draw_completion(
    frame: &mut Frame,
    completion: &Completion,
    loading: bool,
    input: Rect,
    above: Rect,
    palette: Palette,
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
        vec![Line::from(note).style(palette.dim())]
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
                        Span::styled(format!("{safe_what} "), palette.dim())
                    });
                }
                let line = Line::from(spans);
                if selected {
                    line.style(palette.selection())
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
            .style(palette.dim()),
        )
        .border_style(palette.accent());
    let inner = block.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    frame.render_widget(Paragraph::new(rows), inner);
}

pub(crate) fn line_style(kind: LineKind, palette: Palette) -> Style {
    match kind {
        LineKind::Text => Style::new(),
        LineKind::Heading => palette.accent().bold(),
        LineKind::Added => Style::new().fg(palette.ok),
        LineKind::Removed => Style::new().fg(palette.err),
        LineKind::DiffMeta => palette.accent(),
    }
}

#[cfg(test)]
mod tests;
