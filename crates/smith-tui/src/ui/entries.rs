//! The lines of each transcript entry.

use super::*;

pub(super) fn push_prefixed_lines(
    out: &mut Vec<Line<'static>>,
    width: usize,
    prefix: Span<'static>,
    text: &str,
    style: Style,
) {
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
}

pub(super) fn user_entry_lines(
    text: &str,
    width: usize,
    palette: Palette,
    out: &mut Vec<Line<'static>>,
) {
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

pub(super) fn assistant_entry_lines(
    text: &str,
    width: usize,
    palette: Palette,
    out: &mut Vec<Line<'static>>,
) {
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

pub(super) fn reasoning_entry_lines(
    text: &str,
    width: usize,
    expanded: bool,
    streaming: bool,
    palette: Palette,
    out: &mut Vec<Line<'static>>,
) {
    // A dotted dim rail groups internal model thoughts visually apart from replies and
    // smith system messages.
    let count = text.lines().count().max(1);
    let unit = if count == 1 { "line" } else { "lines" };
    let dim_italic = palette.dim().add_modifier(Modifier::ITALIC);
    let inner_width = width.saturating_sub(2).max(1);
    if !expanded {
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

pub(super) struct ToolDisplay<'a> {
    title: &'a str,
    state: &'a ToolState,
    preview: &'a str,
    diff: &'a str,
}

pub(super) fn tool_entry_lines(
    tool: ToolDisplay<'_>,
    width: usize,
    spinner: &str,
    palette: Palette,
    out: &mut Vec<Line<'static>>,
) {
    let mark = match tool.state {
        ToolState::Running => Span::styled(format!("{spinner} "), Style::new().fg(palette.warn)),
        ToolState::Done => Span::styled("✓ ", Style::new().fg(palette.ok)),
        ToolState::Failed => Span::styled("✗ ", Style::new().fg(palette.err)),
    };
    push_prefixed_lines(out, width, mark, tool.title, Style::new().fg(palette.info));
    if !tool.diff.is_empty() {
        let rows: Vec<(String, LineKind)> = tool
            .diff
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
    if !tool.preview.is_empty() {
        push_prefixed_lines(
            out,
            width,
            Span::styled("  ⎿ ", palette.dim()),
            tool.preview,
            palette.dim(),
        );
    }
}

pub(super) fn notice_entry_lines(
    text: &str,
    width: usize,
    palette: Palette,
    out: &mut Vec<Line<'static>>,
) {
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

pub(super) fn error_entry_lines(
    text: &str,
    width: usize,
    palette: Palette,
    out: &mut Vec<Line<'static>>,
) {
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

/// Wrapped, styled lines for one transcript entry.
pub(super) fn entry_lines(
    entry: &Entry,
    width: usize,
    spinner: &str,
    reasoning_expanded: bool,
    streaming: bool,
    palette: Palette,
    out: &mut Vec<Line<'static>>,
) {
    match entry {
        Entry::User(text) => user_entry_lines(text, width, palette, out),
        Entry::Assistant(text) => assistant_entry_lines(text, width, palette, out),
        Entry::Reasoning(text) => {
            reasoning_entry_lines(text, width, reasoning_expanded, streaming, palette, out);
        }
        Entry::Tool {
            title,
            state,
            preview,
            diff,
            ..
        } => tool_entry_lines(
            ToolDisplay {
                title,
                state,
                preview,
                diff,
            },
            width,
            spinner,
            palette,
            out,
        ),
        Entry::Notice(text) => notice_entry_lines(text, width, palette, out),
        Entry::Error(text) => error_entry_lines(text, width, palette, out),
    }
}

/// Diff lines shown under an edit in the transcript; Ctrl+O shows the rest.
pub(super) const TRANSCRIPT_DIFF_LINES: usize = 12;
