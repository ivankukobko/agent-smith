//! Drawing the app: the transcript, the prompt box, the status line and the approval popup.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Modifier, Style, Stylize};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::app::{App, ApprovalButton, Entry, Tab, ToolState, TranscriptTarget};
use crate::appearance::{Appearance, Palette, strip_colors};
use crate::complete::Completion;
use crate::panel::Panel;
use crate::picker::{Picker, SecretInput};
use crate::toast::{Toast, ToastKind};
use crate::viewer::{LineKind, Viewer, diff_kind};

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

/// Wrapped, styled lines for one transcript entry.
fn entry_lines(
    entry: &Entry,
    width: usize,
    spinner: &str,
    reasoning_expanded: bool,
    streaming: bool,
    palette: Palette,
    out: &mut Vec<Line<'static>>,
) {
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
        Entry::User(text) => {
            // A full-width shaded card with a left accent bar and top/bottom padding rows sets the
            // prompt apart from the replies.
            let bar_style = palette.accent();
            let band_style = palette.user_band();
            let pad_line = || {
                Line::from(vec![
                    Span::styled("▎", bar_style),
                    Span::raw(" ".repeat(width.saturating_sub(1))),
                ])
                .style(band_style)
            };
            out.push(pad_line());
            let first_prefix_width = 4; // "▎ › "
            let text_style = Style::new().add_modifier(Modifier::BOLD);
            let wrap_width = width.saturating_sub(first_prefix_width + 1).max(1);
            let printable_text = printable(text);
            let mut first = true;
            for wrapped in wrap_words(&printable_text, wrap_width) {
                let mut line = if first {
                    first = false;
                    Line::from(vec![
                        Span::styled("▎ ", bar_style),
                        Span::styled("› ", bar_style.bold()),
                        Span::styled(wrapped, text_style),
                    ])
                } else {
                    Line::from(vec![
                        Span::styled("▎   ", bar_style),
                        Span::styled(wrapped, text_style),
                    ])
                };
                let used = line.width();
                line.spans
                    .push(Span::raw(" ".repeat(width.saturating_sub(used))));
                out.push(line.style(band_style));
            }
            out.push(pad_line());
        }
        Entry::Assistant(text) => {
            // Lead model replies with an accent marker and 2-column gutter so they stand apart
            // from smith notices, errors, and tool blocks.
            let body_width = width.saturating_sub(2);
            for (i, mut line) in crate::markdown::render_with(text, body_width, palette)
                .into_iter()
                .enumerate()
            {
                let lead = if i == 0 {
                    Span::styled("● ", palette.accent())
                } else {
                    Span::raw("  ")
                };
                line.spans.insert(0, lead);
                out.push(line);
            }
        }
        Entry::Reasoning(text) => {
            // A dotted dim rail groups internal model thoughts visually apart from replies and
            // smith system messages.
            let count = text.lines().count().max(1);
            let unit = if count == 1 { "line" } else { "lines" };
            let dim_italic = palette.dim().add_modifier(Modifier::ITALIC);
            let inner_width = width.saturating_sub(2).max(1);
            if !reasoning_expanded {
                let verb = if streaming {
                    "▸ thinking…"
                } else {
                    "▸ thinking"
                };
                let summary = format!("{verb} ({count} {unit} · click or Ctrl+T)");
                out.push(Line::from(vec![
                    Span::styled("┆ ", palette.dim()),
                    Span::styled(truncate(&summary, inner_width), dim_italic),
                ]));
            } else {
                let header = format!("▾ thinking ({count} {unit} · click or Ctrl+T)");
                out.push(Line::from(vec![
                    Span::styled("┆ ", palette.dim()),
                    Span::styled(truncate(&header, inner_width), palette.dim()),
                ]));
                let body = printable(text);
                for wrapped in wrap_words(&body, inner_width) {
                    out.push(Line::from(vec![
                        Span::styled("┆ ", palette.dim()),
                        Span::styled(wrapped, dim_italic),
                    ]));
                }
            }
        }
        Entry::Tool {
            title,
            state,
            preview,
            diff,
            ..
        } => {
            let mark = match state {
                ToolState::Running => {
                    Span::styled(format!("{spinner} "), Style::new().fg(palette.warn))
                }
                ToolState::Done => Span::styled("✓ ", Style::new().fg(palette.ok)),
                ToolState::Failed => Span::styled("✗ ", Style::new().fg(palette.err)),
            };
            push(out, mark, title, Style::new().fg(palette.info));
            if !diff.is_empty() {
                let rows: Vec<(String, LineKind)> = diff
                    .lines()
                    .filter(|l| !l.starts_with("--- ") && !l.starts_with("+++ "))
                    .map(|l| (l.to_owned(), diff_kind(l)))
                    .collect();
                let diff_width = width.saturating_sub(4).max(1);
                let rendered = crate::diffview::unified_diff_lines(&rows, diff_width, palette);
                for mut line in rendered.into_iter().take(TRANSCRIPT_DIFF_LINES) {
                    line.spans.insert(0, Span::raw("    "));
                    out.push(line);
                }
                if rows.len() > TRANSCRIPT_DIFF_LINES {
                    out.push(
                        Line::from(format!(
                            "    … {} more lines (Ctrl+O)",
                            rows.len() - TRANSCRIPT_DIFF_LINES
                        ))
                        .style(palette.dim()),
                    );
                }
            }
            if !preview.is_empty() {
                push(
                    out,
                    Span::styled("  ⎿ ", palette.dim()),
                    preview,
                    palette.dim(),
                );
            }
        }
        Entry::Notice(text) => {
            // Tag harness messages explicitly as `smith` so they never read as model prose.
            let body = printable(text);
            let prefix_width = 10; // "ℹ smith · "
            let mut first = true;
            for wrapped in wrap_words(&body, width.saturating_sub(prefix_width).max(1)) {
                if first {
                    first = false;
                    out.push(Line::from(vec![
                        Span::styled("ℹ ", Style::new().fg(palette.info)),
                        Span::styled("smith · ", palette.dim().bold()),
                        Span::styled(wrapped, palette.dim()),
                    ]));
                } else {
                    out.push(Line::from(vec![
                        Span::raw("  "),
                        Span::styled(wrapped, palette.dim()),
                    ]));
                }
            }
        }
        Entry::Error(text) => {
            // A solid error rail on every line plus `smith` attribution sets harness and provider
            // errors clearly apart from model output.
            let err_style = Style::new().fg(palette.err);
            let body = printable(text);
            let prefix_width = 12; // "▎ ✗ smith · "
            let mut first = true;
            for wrapped in wrap_words(&body, width.saturating_sub(prefix_width).max(1)) {
                if first {
                    first = false;
                    out.push(Line::from(vec![
                        Span::styled("▎ ", err_style),
                        Span::styled("✗ smith · ", err_style.bold()),
                        Span::styled(wrapped, err_style),
                    ]));
                } else {
                    out.push(Line::from(vec![
                        Span::styled("▎   ", err_style),
                        Span::styled(wrapped, err_style),
                    ]));
                }
            }
        }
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
    let mut left_spans: Vec<Span<'static>> = vec![
        Span::styled(printable(&format!(" smith · {}{effort} · ", s.model)), dim),
        Span::styled(format!("{} mode", s.mode), palette.mode_style(s.mode)),
        Span::styled(printable(&format!(" · {}", s.root)), dim),
    ];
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

fn draw_approval(frame: &mut Frame, app: &mut App, area: Rect, palette: Palette) {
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
            Line::from(l).fg(palette.err)
        } else {
            Line::from(l).style(palette.dim())
        });
    }
    let input = serde_json::to_string_pretty(&request.input).unwrap_or_default();
    let room = (area.height as usize)
        .saturating_sub(lines.len() + 9)
        .clamp(3, 24);
    if let Some(diff) = &request.preview {
        lines.push(Line::default());
        let rows: Vec<&str> = diff.lines().collect();
        for row in rows.iter().take(room) {
            lines.push(
                Line::from(truncate(&printable(row), inner_width))
                    .style(line_style(diff_kind(row), palette)),
            );
        }
        if rows.len() > room {
            lines.push(
                Line::from(format!(
                    "… {} more lines: [v] shows them all",
                    rows.len() - room
                ))
                .style(palette.dim()),
            );
        }
    } else if input != "{}" && input != "null" {
        lines.push(Line::default());
        let input_lines: Vec<&str> = input.lines().collect();
        for l in input_lines.iter().take(8) {
            lines.push(Line::from(truncate(&printable(l), inner_width)).fg(palette.info));
        }
        if input_lines.len() > 8 {
            lines.push(
                Line::from(format!("… {} more lines", input_lines.len() - 8)).style(palette.dim()),
            );
        }
    }
    lines.push(Line::default());

    let mut buttons: Vec<(ApprovalButton, &'static str, String, ratatui::style::Color)> =
        Vec::new();
    if pending.feedback_open {
        let prompt = truncate(
            &printable(&pending.feedback),
            inner_width.saturating_sub(14).max(1),
        );
        lines.push(Line::from(vec![
            Span::styled("Feedback: ", palette.accent().bold()),
            Span::raw(prompt),
            Span::styled("▏", palette.accent()),
        ]));
        buttons.push((
            ApprovalButton::SendFeedback,
            "[Enter]",
            "deny & send".into(),
            palette.err,
        ));
        buttons.push((
            ApprovalButton::CancelFeedback,
            "[Esc]",
            "back".into(),
            palette.accent,
        ));
    } else {
        buttons.push((ApprovalButton::Allow, "[y]", "allow".into(), palette.ok));
        if request.preview.is_some() {
            buttons.push((
                ApprovalButton::ViewDiff,
                "[v]",
                "view diff".into(),
                palette.accent,
            ));
        }
        if let Some(scope) = &request.scope {
            buttons.push((
                ApprovalButton::Always,
                "[a]",
                format!("always allow {}", truncate(&printable(scope), 30)),
                palette.ok,
            ));
        }
        buttons.push((
            ApprovalButton::Feedback,
            "[f]",
            "deny with feedback".into(),
            palette.warn,
        ));
        buttons.push((ApprovalButton::Deny, "[n]", "deny".into(), palette.err));
    }

    let pill_bg = if palette.no_color {
        Style::new()
    } else {
        Style::new().bg(palette.user_band)
    };
    let mut placed: Vec<(usize, usize, usize, ApprovalButton)> = Vec::new();
    let mut row_spans: Vec<Span<'static>> = Vec::new();
    let mut col = 0usize;
    for (button, key, label, color) in buttons {
        let max_label = inner_width.saturating_sub(key.width() + 3).max(1);
        let label = truncate(&label, max_label);
        let key_span = Span::styled(format!(" {key} "), pill_bg.fg(color).bold());
        let label_span = Span::styled(format!("{label} "), pill_bg);
        let pill_w = key_span.width() + label_span.width();
        if col > 0 && col + 1 + pill_w > inner_width {
            lines.push(Line::from(std::mem::take(&mut row_spans)));
            col = 0;
        }
        if col > 0 {
            row_spans.push(Span::raw(" "));
            col += 1;
        }
        placed.push((lines.len(), col, pill_w, button));
        row_spans.push(key_span);
        row_spans.push(label_span);
        col += pill_w;
    }
    if !row_spans.is_empty() {
        lines.push(Line::from(row_spans));
    }

    let height = u16::try_from(lines.len())
        .unwrap_or(u16::MAX)
        .saturating_add(2)
        .min(area.height);
    let popup = area.centered(Constraint::Length(width), Constraint::Length(height));
    let block = if request.unsandboxed {
        Block::bordered()
            .title(" Allow this OUTSIDE the sandbox? ".bold())
            .border_style(Style::new().fg(palette.err))
    } else {
        Block::bordered()
            .title(" Allow this? ")
            .border_style(Style::new().fg(palette.warn))
    };
    let inner = block.inner(popup);
    frame.render_widget(Clear, popup);
    frame.render_widget(Paragraph::new(lines).block(block), popup);

    for (line_idx, x_off, pill_w, button) in placed {
        if line_idx < inner.height as usize && x_off < inner.width as usize {
            let w = u16::try_from(pill_w)
                .unwrap_or(u16::MAX)
                .min(inner.width.saturating_sub(x_off as u16));
            if w > 0 {
                app.approval_buttons.push((
                    Rect::new(inner.x + x_off as u16, inner.y + line_idx as u16, w, 1),
                    button,
                ));
            }
        }
    }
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

/// What a click on the tab row does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TabHit {
    /// Switch to this chat.
    Chat(usize),
    /// Close the active chat (shown when there is more than one).
    Close,
    /// Open a new chat.
    New,
    /// Scroll / switch toward earlier tabs hidden off the left edge.
    Prev,
    /// Scroll / switch toward later tabs hidden off the right edge.
    Next,
}

/// The close button after the active chat's label.
const CLOSE_LABEL: &str = " × ";
/// The button that opens a new chat.
const NEW_LABEL: &str = " + ";
/// Overflow buttons shown when tabs don't all fit in one row.
const PREV_LABEL: &str = " ‹ ";
const NEXT_LABEL: &str = " › ";

/// One chat's tab cells: its label, plus ` × ` when active and more than one chat is open.
fn tab_group(tabs: &[Tab], active: usize, i: usize) -> Vec<(TabHit, String)> {
    let mut group = vec![(TabHit::Chat(i), tab_label(i, &tabs[i]))];
    if i == active && tabs.len() > 1 {
        group.push((TabHit::Close, CLOSE_LABEL.to_owned()));
    }
    group
}

fn group_width(group: &[(TabHit, String)]) -> usize {
    group.iter().map(|(_, s)| s.width()).sum()
}

/// The tab row's visible cells within `width` columns: keeps the active tab (and its `×`) plus `+` visible,
/// adding `‹` / `›` indicators when tabs overflow.
fn tab_layout(tabs: &[Tab], active: usize, width: usize) -> Vec<(TabHit, String)> {
    if tabs.is_empty() {
        return vec![(TabHit::New, NEW_LABEL.to_owned())];
    }
    let groups: Vec<Vec<(TabHit, String)>> = (0..tabs.len())
        .map(|i| tab_group(tabs, active, i))
        .collect();
    let total: usize = groups.iter().map(|g| group_width(g)).sum::<usize>() + NEW_LABEL.width();
    if total <= width {
        let mut all = Vec::new();
        for g in groups {
            all.extend(g);
        }
        all.push((TabHit::New, NEW_LABEL.to_owned()));
        return all;
    }
    let active = active.min(tabs.len() - 1);
    let mut start = active;
    let mut end = active;
    let mut used = group_width(&groups[active]);
    let fits = |s: usize, e: usize, u: usize| -> bool {
        let left_arrow = if s > 0 { PREV_LABEL.width() } else { 0 };
        let right_arrow = if e + 1 < tabs.len() {
            NEXT_LABEL.width()
        } else {
            0
        };
        u + left_arrow + right_arrow + NEW_LABEL.width() <= width
    };
    loop {
        let mut grew = false;
        if end + 1 < tabs.len() {
            let next_w = group_width(&groups[end + 1]);
            if fits(start, end + 1, used + next_w) {
                end += 1;
                used += next_w;
                grew = true;
            }
        }
        if start > 0 {
            let prev_w = group_width(&groups[start - 1]);
            if fits(start - 1, end, used + prev_w) {
                start -= 1;
                used += prev_w;
                grew = true;
            }
        }
        if !grew {
            break;
        }
    }
    let mut cells = Vec::new();
    if start > 0 {
        cells.push((TabHit::Prev, PREV_LABEL.to_owned()));
    }
    for group in &groups[start..=end] {
        cells.extend(group.iter().cloned());
    }
    if end + 1 < tabs.len() {
        cells.push((TabHit::Next, NEXT_LABEL.to_owned()));
    }
    cells.push((TabHit::New, NEW_LABEL.to_owned()));
    cells
}

/// What the tab row's cell at `column` does (the top row, which is always shown).
pub(crate) fn tab_at(tabs: &[Tab], active: usize, width: u16, column: u16) -> Option<TabHit> {
    let mut end = 0usize;
    for (hit, label) in tab_layout(tabs, active, usize::from(width)) {
        end += label.width();
        if usize::from(column) < end {
            return Some(hit);
        }
    }
    None
}

fn draw_tabs(frame: &mut Frame, app: &App, area: Rect, palette: Palette) {
    let mut spans = Vec::new();
    for (hit, label) in tab_layout(&app.tabs, app.active_tab, usize::from(area.width)) {
        spans.push(match hit {
            TabHit::Chat(i) if i == app.active_tab => Span::styled(label, palette.selection()),
            TabHit::Chat(i) if app.tabs[i].asking => {
                Span::styled(label, Style::new().fg(palette.warn).bold())
            }
            TabHit::Prev | TabHit::Next => Span::styled(label, palette.accent().bold()),
            TabHit::Chat(_) | TabHit::Close | TabHit::New => Span::styled(label, palette.dim()),
        });
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// Diff lines shown under an edit in the transcript; Ctrl+O shows the rest.
const TRANSCRIPT_DIFF_LINES: usize = 12;

fn line_style(kind: LineKind, palette: Palette) -> Style {
    match kind {
        LineKind::Text => Style::new(),
        LineKind::Heading => palette.accent().bold(),
        LineKind::Added => Style::new().fg(palette.ok),
        LineKind::Removed => Style::new().fg(palette.err),
        LineKind::DiffMeta => palette.accent(),
    }
}

/// The viewer over the whole screen; clamps its scroll to the text.
pub(crate) fn draw_viewer(frame: &mut Frame, area: Rect, viewer: &mut Viewer, palette: Palette) {
    let inner_width = area.width.saturating_sub(2).max(1) as usize;
    let mut rows: Vec<Line<'static>> = Vec::new();
    if let Some(markdown) = &viewer.markdown {
        // The renderer wraps to the width itself, so each line is already a screen row.
        rows = crate::markdown::render_with(&printable(markdown), inner_width, palette);
    } else if viewer.is_diff && viewer.side_by_side {
        rows = crate::diffview::side_by_side_diff_lines(&viewer.lines, inner_width, palette);
    } else if viewer.is_diff {
        rows = crate::diffview::unified_diff_lines(&viewer.lines, inner_width, palette);
    } else {
        for (text, kind) in &viewer.lines {
            let style = line_style(*kind, palette);
            for row in wrap_hard(&printable(text), inner_width) {
                rows.push(Line::from(row).style(style));
            }
        }
    }

    let inner_height = area.height.saturating_sub(2) as usize;
    if !viewer.query.is_empty() {
        let needle = viewer.query.to_lowercase();
        viewer.match_rows = rows
            .iter()
            .enumerate()
            .filter_map(|(i, l)| {
                line_plain_text(l)
                    .to_lowercase()
                    .contains(&needle)
                    .then_some(i)
            })
            .collect();
        if viewer.match_rows.is_empty() {
            viewer.active_match = 0;
        } else {
            viewer.active_match = viewer.active_match.min(viewer.match_rows.len() - 1);
            if viewer.jump_to_match {
                let target = viewer.match_rows[viewer.active_match];
                viewer.scroll = target.saturating_sub(inner_height / 3);
            }
        }
        viewer.jump_to_match = false;
    } else {
        viewer.match_rows.clear();
        viewer.active_match = 0;
        viewer.jump_to_match = false;
    }

    let bottom = if viewer.searching || !viewer.query.is_empty() {
        let count = if viewer.query.is_empty() {
            String::new()
        } else if viewer.match_rows.is_empty() {
            " (no matches)".to_owned()
        } else {
            format!(" ({}/{})", viewer.active_match + 1, viewer.match_rows.len())
        };
        let cursor = if viewer.searching { "▏" } else { "" };
        Line::from(vec![
            Span::styled(" / ", palette.accent().bold()),
            Span::raw(printable(&viewer.query)),
            Span::styled(cursor, palette.accent()),
            Span::styled(format!("{count} · n/N next · Esc clear "), palette.dim()),
        ])
    } else if viewer.is_diff {
        let mode = if viewer.side_by_side {
            "unified"
        } else {
            "split"
        };
        Line::from(format!(
            " ↑↓ PgUp/PgDn · / search · s {mode} · c copy · Esc closes "
        ))
        .style(palette.dim())
    } else {
        Line::from(" ↑↓ PgUp/PgDn · / search · g/G top/end · c copy · Esc closes ")
            .style(palette.dim())
    };
    let mode_tag = if viewer.is_diff && viewer.side_by_side {
        " [split]"
    } else {
        ""
    };
    let block = Block::bordered()
        .title(format!(
            " {}{mode_tag} ",
            truncate(
                &printable(&viewer.title),
                area.width.saturating_sub(6 + mode_tag.len() as u16) as usize
            )
        ))
        .title_bottom(bottom)
        .border_style(palette.accent());
    let inner = block.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    let height = inner.height as usize;
    viewer.scroll = viewer.scroll.min(rows.len().saturating_sub(height));
    let active_row = viewer.match_rows.get(viewer.active_match).copied();
    let mut shown: Vec<Line<'static>> = rows.into_iter().skip(viewer.scroll).take(height).collect();
    if !viewer.query.is_empty() {
        for (offset, line) in shown.iter_mut().enumerate() {
            let row_idx = viewer.scroll + offset;
            if viewer.match_rows.binary_search(&row_idx).is_ok() {
                highlight_line_matches(line, &viewer.query, Some(row_idx) == active_row, palette);
            }
        }
    }
    frame.render_widget(Paragraph::new(shown), inner);
}

fn line_plain_text(line: &Line<'_>) -> String {
    line.spans.iter().map(|s| s.content.as_ref()).collect()
}

/// Highlights case-insensitive occurrences of `query` inside `line` without breaking UTF-8 boundaries.
fn highlight_line_matches(line: &mut Line<'static>, query: &str, active: bool, palette: Palette) {
    let needle = query.to_lowercase();
    if needle.is_empty() {
        return;
    }
    let hi = if active {
        Style::new()
            .fg(palette.warn)
            .add_modifier(Modifier::REVERSED | Modifier::BOLD)
    } else {
        Style::new().add_modifier(Modifier::REVERSED)
    };
    let plain = line_plain_text(line);
    let lower = plain.to_lowercase();
    // If case-folding changes byte length (rare Unicode chars), emphasize the whole matching row safely.
    if lower.len() != plain.len() {
        for span in &mut line.spans {
            span.style = span.style.patch(hi);
        }
        return;
    }
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut from = 0;
    while let Some(pos) = lower[from..].find(&needle) {
        let start = from + pos;
        let end = start + needle.len();
        ranges.push((start, end));
        from = end;
    }
    if ranges.is_empty() {
        return;
    }
    let mut out: Vec<Span<'static>> = Vec::new();
    let mut byte_pos = 0usize;
    for span in std::mem::take(&mut line.spans) {
        let text = span.content.into_owned();
        let span_start = byte_pos;
        let span_end = byte_pos + text.len();
        byte_pos = span_end;
        let mut cursor = span_start;
        for &(ms, me) in &ranges {
            if me <= cursor || ms >= span_end {
                continue;
            }
            let ov_s = ms.max(cursor);
            let ov_e = me.min(span_end);
            if ov_s > cursor {
                out.push(Span::styled(
                    text[cursor - span_start..ov_s - span_start].to_owned(),
                    span.style,
                ));
            }
            out.push(Span::styled(
                text[ov_s - span_start..ov_e - span_start].to_owned(),
                span.style.patch(hi),
            ));
            cursor = ov_e;
        }
        if cursor < span_end {
            out.push(Span::styled(
                text[cursor - span_start..].to_owned(),
                span.style,
            ));
        }
    }
    line.spans = out;
}

/// `text` in the middle of an empty screen.
pub(crate) fn draw_message(frame: &mut Frame, text: &str, appearance: Appearance) {
    let palette = Palette::from(appearance);
    let area = frame.area();
    let rows = wrap_words(
        &printable(text),
        area.width.saturating_sub(4).max(1) as usize,
    );
    let height = u16::try_from(rows.len()).unwrap_or(1).min(area.height);
    let lines: Vec<Line<'static>> = rows
        .into_iter()
        .map(|r| Line::from(r).style(palette.dim()))
        .collect();
    let middle = area.centered(Constraint::Percentage(100), Constraint::Length(height));
    frame.render_widget(Paragraph::new(lines).centered(), middle);
    if palette.no_color {
        strip_colors(frame.buffer_mut());
    }
}

/// A picker in `area`: its body (cut to fit), optional filter line, the choices (scrolled to the selected one)
/// and the keys.
pub(crate) fn draw_picker(frame: &mut Frame, area: Rect, picker: &Picker, appearance: Appearance) {
    let palette = Palette::from(appearance);
    let accent_bold = palette.accent().bold();
    let block = Block::bordered()
        .title(format!(" {} ", printable(&picker.title)))
        .border_style(palette.accent());
    let inner = block.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    let width = inner.width.max(1) as usize;
    let height = inner.height as usize;

    let mut keys = if picker.filtering {
        let mut k = vec![
            Span::styled("type ", accent_bold),
            Span::raw("filter  "),
            Span::styled("↑↓ ", accent_bold),
            Span::raw("move  "),
            Span::styled("Enter ", accent_bold),
            Span::raw(if picker.save_key {
                "this session  "
            } else {
                "choose  "
            }),
        ];
        if picker.save_key {
            k.push(Span::styled("Ctrl+S ", accent_bold));
            k.push(Span::raw("make it the default  "));
        }
        k.push(Span::styled("Esc ", accent_bold));
        k.push(Span::raw("clear filter"));
        k
    } else {
        let mut k = vec![
            Span::styled("↑↓ ", accent_bold),
            Span::raw("move  "),
            Span::styled("Enter ", accent_bold),
            Span::raw(if picker.save_key {
                "this session  "
            } else {
                "choose  "
            }),
        ];
        if picker.save_key {
            k.push(Span::styled("s ", accent_bold));
            k.push(Span::raw("make it the default  "));
        }
        if picker.delete_key {
            k.push(Span::styled("d ", accent_bold));
            k.push(Span::raw("delete  "));
        }
        if picker.filterable {
            k.push(Span::styled("/ ", accent_bold));
            k.push(Span::raw("filter  "));
        }
        k.push(Span::styled("Esc ", accent_bold));
        k.push(Span::raw("cancel"));
        k
    };
    keys = truncate_spans(keys, width);

    let visible = picker.visible_indices();
    let filter_rows = usize::from(picker.filtering);
    let displayed_count = visible.len().max(1);
    // Choices get up to half the room (at least 3 rows); the body gets the rest.
    let choice_rows = displayed_count
        .min(height.saturating_sub(2 + filter_rows).max(1))
        .min((height / 2).max(3));
    let body_rows = height.saturating_sub(choice_rows + 2 + filter_rows);
    let mut lines: Vec<Line<'static>> = Vec::new();
    let body = wrap_words(&printable(&picker.body), width);
    let cut = body.len() > body_rows;
    for (i, row) in body.into_iter().take(body_rows).enumerate() {
        if cut && i + 1 == body_rows {
            lines.push(Line::from("…").style(palette.dim()));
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
    if picker.filtering {
        let count = format!("  ({}/{})", visible.len(), picker.choices.len());
        let query = truncate(
            &printable(&picker.filter),
            width.saturating_sub(count.width() + 4),
        );
        lines.push(Line::from(vec![
            Span::styled("/ ", accent_bold),
            Span::raw(query),
            Span::styled("▏", palette.accent()),
            Span::styled(count, palette.dim()),
        ]));
    }
    if visible.is_empty() {
        lines.push(Line::from(Span::styled(
            "  no matching choices",
            palette.dim(),
        )));
    } else {
        let selected_pos = picker.selected.min(visible.len().saturating_sub(1));
        let first = (selected_pos + 1).saturating_sub(choice_rows);
        for (pos, &choice_idx) in visible.iter().enumerate().skip(first).take(choice_rows) {
            let choice = &picker.choices[choice_idx];
            let selected = pos == selected_pos;
            let mark = if selected { "› " } else { "  " };
            let label = truncate(&printable(&choice.label), width.saturating_sub(2));
            let room = width.saturating_sub(2 + label.width() + 2);
            let mut spans = vec![
                Span::styled(mark, accent_bold),
                if selected {
                    Span::styled(
                        label,
                        if palette.no_color {
                            Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD)
                        } else {
                            accent_bold
                        },
                    )
                } else {
                    Span::raw(label)
                },
            ];
            if !choice.detail.is_empty() && room > 3 {
                spans.push(Span::raw("  "));
                spans.push(Span::styled(
                    truncate(&printable(&choice.detail), room),
                    palette.dim(),
                ));
            }
            lines.push(Line::from(spans));
        }
    }
    lines.push(Line::from(keys));
    frame.render_widget(Paragraph::new(lines), inner);
    if palette.no_color {
        strip_colors(frame.buffer_mut());
    }
}

/// A [`SecretInput`]: its body, a dot per character typed, and the keys.
pub(crate) fn draw_secret(
    frame: &mut Frame,
    area: Rect,
    input: &SecretInput,
    appearance: Appearance,
) {
    let palette = Palette::from(appearance);
    let accent_bold = palette.accent().bold();
    let block = Block::bordered()
        .title(format!(" {} ", printable(&input.title)))
        .border_style(palette.accent());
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
        Span::styled("paste it here (it isn't shown)", palette.dim())
    } else {
        let dots = "•".repeat(typed.min(width.saturating_sub(20).max(1)));
        Span::raw(format!("{dots} ({typed} characters)"))
    };
    lines.push(Line::from(vec![Span::styled("› ", accent_bold), field]));
    lines.push(Line::default());
    lines.push(Line::from(vec![
        Span::styled("Enter ", accent_bold),
        Span::raw("continue  "),
        Span::styled("Ctrl+U ", accent_bold),
        Span::raw("clear  "),
        Span::styled("Esc ", accent_bold),
        Span::raw("back"),
    ]));
    frame.render_widget(Paragraph::new(lines), inner);
    if palette.no_color {
        strip_colors(frame.buffer_mut());
    }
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

/// Truncates a list of styled spans to fit within `width` display columns, preserving each span's style and
/// appending `…` if any text was dropped.
fn truncate_spans(spans: Vec<Span<'static>>, width: usize) -> Vec<Span<'static>> {
    let total: usize = spans.iter().map(Span::width).sum();
    if total <= width {
        return spans;
    }
    if width == 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut used = 0usize;
    let limit = width.saturating_sub(1);
    for span in spans {
        let sw = span.width();
        if used + sw <= limit {
            used += sw;
            out.push(span);
            continue;
        }
        let mut part = String::new();
        for c in span.content.chars() {
            let cw = c.width().unwrap_or(0);
            if used + cw > limit {
                break;
            }
            used += cw;
            part.push(c);
        }
        part.push('…');
        out.push(Span::styled(part, span.style));
        return out;
    }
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
        let status_row = |app: &mut App, panel: &mut Panel| {
            let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 10))
                .expect("terminal");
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
    fn clicks_find_their_tab() {
        let tab = |name: &str, busy| Tab {
            name: name.into(),
            busy,
            asking: false,
            model: String::new(),
        };
        // " 1 one ● " is 9 columns, the active chat's × 3, " 2 two " 7, " + " 3.
        let tabs = [tab("one", true), tab("two", false)];
        assert_eq!(tab_at(&tabs, 0, 80, 0), Some(TabHit::Chat(0)));
        assert_eq!(tab_at(&tabs, 0, 80, 8), Some(TabHit::Chat(0)));
        assert_eq!(tab_at(&tabs, 0, 80, 9), Some(TabHit::Close));
        assert_eq!(tab_at(&tabs, 0, 80, 11), Some(TabHit::Close));
        assert_eq!(tab_at(&tabs, 0, 80, 12), Some(TabHit::Chat(1)));
        assert_eq!(tab_at(&tabs, 0, 80, 18), Some(TabHit::Chat(1)));
        assert_eq!(tab_at(&tabs, 0, 80, 19), Some(TabHit::New));
        assert_eq!(tab_at(&tabs, 0, 80, 21), Some(TabHit::New));
        assert_eq!(tab_at(&tabs, 0, 80, 22), None);
        // With the second chat active, its × follows " 2 two ".
        assert_eq!(tab_at(&tabs, 1, 80, 9), Some(TabHit::Chat(1)));
        assert_eq!(tab_at(&tabs, 1, 80, 16), Some(TabHit::Close));
        // One chat: no × (it can't be closed), just the new-chat button after it.
        assert_eq!(tab_at(&tabs[..1], 0, 80, 3), Some(TabHit::Chat(0)));
        assert_eq!(
            tab_at(&tabs[..1], 0, 80, 9),
            Some(TabHit::New),
            "no × with one chat"
        );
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

    #[test]
    fn elapsed_formatting_and_busy_spinner() {
        use std::time::{Duration, Instant};
        assert_eq!(format_elapsed(Duration::from_millis(500)), "");
        assert_eq!(format_elapsed(Duration::from_secs(7)), " 7s");
        assert_eq!(format_elapsed(Duration::from_secs(65)), " 1m 05s");
        assert_eq!(format_elapsed(Duration::from_secs(3720)), " 1h 02m");

        let mut app = App::new(crate::app::Status {
            model: "fake/m".into(),
            mode: crate::app::Mode::Approval(smith_config::ApprovalMode::Auto),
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
            mode: crate::app::Mode::Plan,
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
        use crate::picker::Choice;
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
    fn tab_bar_overflow_keeps_active_tab_and_plus_visible() {
        let tabs: Vec<Tab> = (1..=8)
            .map(|i| Tab {
                name: format!("feature-{i}"),
                ..Tab::default()
            })
            .collect();
        // On a 45-column screen, 8 tabs overflow: active tab (index 4), its ×, ‹, ›, and + stay visible.
        let layout = tab_layout(&tabs, 4, 45);
        let hits: Vec<TabHit> = layout.iter().map(|(h, _)| *h).collect();
        assert_eq!(hits.first(), Some(&TabHit::Prev));
        assert_eq!(hits.last(), Some(&TabHit::New));
        assert!(hits.contains(&TabHit::Next));
        assert!(hits.contains(&TabHit::Chat(4)));
        assert!(hits.contains(&TabHit::Close));
        let total: usize = layout.iter().map(|(_, s)| s.width()).sum();
        assert!(total <= 45, "fits within width: {total}");
        assert_eq!(tab_at(&tabs, 4, 45, 1), Some(TabHit::Prev));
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
}
