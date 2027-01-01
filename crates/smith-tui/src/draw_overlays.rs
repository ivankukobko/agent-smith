//! Full-screen and modal overlay rendering: viewer, centered message, picker, and secret prompt.

use ratatui::Frame;
use ratatui::layout::{Constraint, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::appearance::{Appearance, Palette, strip_colors};
use crate::picker::{Picker, SecretInput};
use crate::text::{printable, truncate, truncate_spans, wrap_hard, wrap_words};
use crate::ui::line_style;
use crate::viewer::Viewer;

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

pub(crate) fn line_plain_text(line: &Line<'_>) -> String {
    line.spans.iter().map(|s| s.content.as_ref()).collect()
}

/// Highlights case-insensitive occurrences of `query` inside `line` without breaking UTF-8 boundaries.
pub(crate) fn highlight_line_matches(
    line: &mut Line<'static>,
    query: &str,
    active: bool,
    palette: Palette,
) {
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
    let field = if let Some(text) = input.visible() {
        // The end of a long line, where the typing is.
        let text = printable(text);
        let skip = text
            .chars()
            .count()
            .saturating_sub(width.saturating_sub(3).max(1));
        Span::raw(format!("{}▏", text.chars().skip(skip).collect::<String>()))
    } else if typed == 0 {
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
