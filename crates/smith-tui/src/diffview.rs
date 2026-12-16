//! Word-level diff emphasis (via `similar`) and side-by-side diff rendering for the Viewer and transcript.

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use similar::{ChangeTag, TextDiff};

use crate::appearance::Palette;
use crate::text::{printable, truncate};
use crate::viewer::LineKind;

/// Renders unified diff lines with intra-line word-level highlighting on paired `-`/`+` blocks.
pub(crate) fn unified_diff_lines(
    lines: &[(String, LineKind)],
    width: usize,
    palette: Palette,
) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if lines[i].1 == LineKind::Removed {
            let rem_start = i;
            while i < lines.len() && lines[i].1 == LineKind::Removed {
                i += 1;
            }
            let add_start = i;
            while i < lines.len() && lines[i].1 == LineKind::Added {
                i += 1;
            }
            let removed = &lines[rem_start..add_start];
            let added = &lines[add_start..i];
            let pairs = removed.len().min(added.len());
            let mut rem_styled: Vec<Line<'static>> = Vec::with_capacity(removed.len());
            let mut add_styled: Vec<Line<'static>> = Vec::with_capacity(added.len());
            for p in 0..pairs {
                let (old_spans, new_spans) =
                    word_diff_pair(&removed[p].0, &added[p].0, width, palette);
                rem_styled.push(Line::from(old_spans));
                add_styled.push(Line::from(new_spans));
            }
            for item in &removed[pairs..] {
                rem_styled.push(plain_diff_line(&item.0, item.1, width, palette));
            }
            for item in &added[pairs..] {
                add_styled.push(plain_diff_line(&item.0, item.1, width, palette));
            }
            out.extend(rem_styled);
            out.extend(add_styled);
        } else {
            out.push(plain_diff_line(&lines[i].0, lines[i].1, width, palette));
            i += 1;
        }
    }
    out
}

/// Renders diff lines side by side (old on the left, new on the right) with word-level change highlights.
pub(crate) fn side_by_side_diff_lines(
    lines: &[(String, LineKind)],
    width: usize,
    palette: Palette,
) -> Vec<Line<'static>> {
    if width < 24 {
        return unified_diff_lines(lines, width, palette);
    }
    let sep = Span::styled(" │ ", palette.dim());
    let col_w = (width.saturating_sub(3)) / 2;
    let right_w = width.saturating_sub(3 + col_w);
    let empty_left = || vec![Span::styled(" ".repeat(col_w), palette.dim())];
    let empty_right = || vec![Span::styled(" ".repeat(right_w), palette.dim())];

    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let (text, kind) = &lines[i];
        match kind {
            LineKind::DiffMeta | LineKind::Heading => {
                out.push(plain_diff_line(text, *kind, width, palette));
                i += 1;
            }
            LineKind::Text => {
                let body = printable(text.strip_prefix(' ').unwrap_or(text));
                let left = pad_spans(vec![Span::raw(truncate(&body, col_w))], col_w);
                let right = pad_spans(vec![Span::raw(truncate(&body, right_w))], right_w);
                let mut row = left;
                row.push(sep.clone());
                row.extend(right);
                out.push(Line::from(row));
                i += 1;
            }
            LineKind::Removed | LineKind::Added => {
                let rem_start = i;
                while i < lines.len() && lines[i].1 == LineKind::Removed {
                    i += 1;
                }
                let add_start = i;
                while i < lines.len() && lines[i].1 == LineKind::Added {
                    i += 1;
                }
                let removed = &lines[rem_start..add_start];
                let added = &lines[add_start..i];
                let rows = removed.len().max(added.len());
                for r in 0..rows {
                    let (left, right) = match (removed.get(r), added.get(r)) {
                        (Some(old), Some(new)) => {
                            let (l, r) =
                                word_diff_pair_cols(&old.0, &new.0, col_w, right_w, palette);
                            (pad_spans(l, col_w), pad_spans(r, right_w))
                        }
                        (Some(old), None) => (
                            pad_spans(
                                vec![Span::styled(
                                    truncate(&printable(&old.0), col_w),
                                    Style::new().fg(palette.err),
                                )],
                                col_w,
                            ),
                            empty_right(),
                        ),
                        (None, Some(new)) => (
                            empty_left(),
                            pad_spans(
                                vec![Span::styled(
                                    truncate(&printable(&new.0), right_w),
                                    Style::new().fg(palette.ok),
                                )],
                                right_w,
                            ),
                        ),
                        (None, None) => continue,
                    };
                    let mut spans = left;
                    spans.push(sep.clone());
                    spans.extend(right);
                    out.push(Line::from(spans));
                }
            }
        }
    }
    out
}

fn plain_diff_line(text: &str, kind: LineKind, width: usize, palette: Palette) -> Line<'static> {
    let style = match kind {
        LineKind::Text => Style::new(),
        LineKind::Heading => palette.accent().bold(),
        LineKind::Added => Style::new().fg(palette.ok),
        LineKind::Removed => Style::new().fg(palette.err),
        LineKind::DiffMeta => palette.accent(),
    };
    Line::from(Span::styled(truncate(&printable(text), width), style))
}

fn word_diff_pair(
    old_line: &str,
    new_line: &str,
    width: usize,
    palette: Palette,
) -> (Vec<Span<'static>>, Vec<Span<'static>>) {
    word_diff_pair_cols(old_line, new_line, width, width, palette)
}

fn word_diff_pair_cols(
    old_line: &str,
    new_line: &str,
    left_width: usize,
    right_width: usize,
    palette: Palette,
) -> (Vec<Span<'static>>, Vec<Span<'static>>) {
    let old_body = printable(old_line.strip_prefix('-').unwrap_or(old_line));
    let new_body = printable(new_line.strip_prefix('+').unwrap_or(new_line));
    let rem_base = Style::new().fg(palette.err);
    let rem_hi = rem_base.add_modifier(Modifier::REVERSED);
    let add_base = Style::new().fg(palette.ok);
    let add_hi = add_base.add_modifier(Modifier::REVERSED);

    let mut old_spans = vec![Span::styled("-".to_owned(), rem_base)];
    let mut new_spans = vec![Span::styled("+".to_owned(), add_base)];
    let diff = TextDiff::from_words(&old_body, &new_body);
    for change in diff.iter_all_changes() {
        let val = change.value();
        match change.tag() {
            ChangeTag::Equal => {
                push_span(&mut old_spans, val, rem_base);
                push_span(&mut new_spans, val, add_base);
            }
            ChangeTag::Delete => push_span(&mut old_spans, val, rem_hi),
            ChangeTag::Insert => push_span(&mut new_spans, val, add_hi),
        }
    }
    (
        clip_spans(old_spans, left_width),
        clip_spans(new_spans, right_width),
    )
}

fn push_span(spans: &mut Vec<Span<'static>>, text: &str, style: Style) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = spans.last_mut()
        && last.style == style
    {
        last.content.to_mut().push_str(text);
        return;
    }
    spans.push(Span::styled(text.to_owned(), style));
}

fn clip_spans(spans: Vec<Span<'static>>, max_width: usize) -> Vec<Span<'static>> {
    let total: usize = spans.iter().map(Span::width).sum();
    if total <= max_width {
        return spans;
    }
    if max_width == 0 {
        return Vec::new();
    }
    let limit = max_width.saturating_sub(1);
    let mut used = 0usize;
    let mut out = Vec::new();
    for span in spans {
        let sw = span.width();
        if used + sw <= limit {
            used += sw;
            out.push(span);
            continue;
        }
        let mut part = String::new();
        for c in span.content.chars() {
            let cw = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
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

fn pad_spans(mut spans: Vec<Span<'static>>, target_width: usize) -> Vec<Span<'static>> {
    let used: usize = spans.iter().map(Span::width).sum();
    if used < target_width {
        spans.push(Span::raw(" ".repeat(target_width - used)));
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::appearance::Appearance;

    #[test]
    fn word_diff_highlights_changed_tokens() {
        let palette = Palette::from(Appearance::default());
        let input = vec![
            ("-let count = 1;".into(), LineKind::Removed),
            ("+let count = 2;".into(), LineKind::Added),
        ];
        let lines = unified_diff_lines(&input, 60, palette);
        assert_eq!(lines.len(), 2);
        assert!(
            lines[0]
                .spans
                .iter()
                .any(|s| s.content.contains('1')
                    && s.style.add_modifier.contains(Modifier::REVERSED)),
            "{:?}",
            lines[0].spans
        );
        assert!(
            lines[1]
                .spans
                .iter()
                .any(|s| s.content.contains('2')
                    && s.style.add_modifier.contains(Modifier::REVERSED)),
            "{:?}",
            lines[1].spans
        );
    }

    #[test]
    fn side_by_side_aligns_removed_and_added_across_divider() {
        let palette = Palette::from(Appearance::default());
        let input = vec![
            ("@@ -1 +1 @@".into(), LineKind::DiffMeta),
            ("-old value".into(), LineKind::Removed),
            ("+new value".into(), LineKind::Added),
        ];
        let lines = side_by_side_diff_lines(&input, 50, palette);
        assert_eq!(lines.len(), 2, "meta row + 1 paired row");
        let paired: String = lines[1].spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(
            paired.contains("-old value")
                && paired.contains(" │ ")
                && paired.contains("+new value"),
            "{paired}"
        );
    }
}
