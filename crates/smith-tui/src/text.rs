//! Pure text formatting, wrapping, truncation, and preview helpers for the TUI.

use ratatui::text::Span;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Columns between tab stops.
const TAB_WIDTH: usize = 4;

/// Maximum number of lines shown in a collapsed tool preview.
const OUTPUT_PREVIEW_LINES: usize = 4;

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
pub(crate) fn truncate_spans(spans: Vec<Span<'static>>, width: usize) -> Vec<Span<'static>> {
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
pub(crate) fn wrap_hard(text: &str, width: usize) -> Vec<String> {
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
pub(crate) fn cursor_at(text: &str, cursor: usize, width: usize) -> (usize, usize) {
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

pub(crate) fn ago(now: u64, then: u64) -> String {
    let secs = now.saturating_sub(then);
    match secs {
        0..60 => "just now".to_owned(),
        60..3600 => format!("{} min ago", secs / 60),
        3600..86_400 => format!("{} h ago", secs / 3600),
        86_400..172_800 => "yesterday".to_owned(),
        _ => format!("{} days ago", secs / 86_400),
    }
}

pub(crate) fn preview_of(output: &str) -> String {
    let lines: Vec<&str> = output.lines().collect();
    let mut preview: Vec<String> = lines
        .iter()
        .take(OUTPUT_PREVIEW_LINES)
        .map(|l| l.chars().take(300).collect())
        .collect();
    if lines.len() > OUTPUT_PREVIEW_LINES {
        preview.push(format!(
            "… {} more lines",
            lines.len() - OUTPUT_PREVIEW_LINES
        ));
    }
    preview.join("\n")
}

/// Last lines of live output while a tool is still running, so progress scrolls into view in real time.
pub(crate) fn tail_preview_of(output: &str) -> String {
    let lines: Vec<&str> = output.lines().filter(|l| !l.trim().is_empty()).collect();
    let skip = lines.len().saturating_sub(OUTPUT_PREVIEW_LINES);
    let mut preview: Vec<String> = Vec::new();
    if skip > 0 {
        preview.push(format!("… ({skip} earlier lines)"));
    }
    preview.extend(
        lines[skip..]
            .iter()
            .map(|l| l.chars().take(300).collect::<String>()),
    );
    preview.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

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
