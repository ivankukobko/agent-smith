//! Drawing the app: the transcript, the prompt box, the status line and the approval popup.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Clear, Paragraph};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::app::{App, Entry, ToolState};

/// Most rows the prompt box grows to, borders included.
const MAX_INPUT_ROWS: u16 = 10;

pub fn draw(frame: &mut Frame, app: &mut App) {
    let area = frame.area();
    let inner_width = area.width.saturating_sub(2).max(1) as usize;
    let input_rows = wrap_hard(&app.input, inner_width)
        .len()
        .max(cursor_at(&app.input, app.cursor, inner_width).0 + 1);
    let input_height = (u16::try_from(input_rows).unwrap_or(u16::MAX) + 2).min(MAX_INPUT_ROWS);
    let [transcript, input, status] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(input_height),
        Constraint::Length(1),
    ])
    .areas(area);
    draw_transcript(frame, app, transcript);
    draw_input(frame, app, input);
    draw_status(frame, app, status);
    if app.pending.is_some() {
        draw_approval(frame, app, area);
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
    let mut push = |prefix: Span<'static>, text: &str, style: Style| {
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
            "› ".cyan().bold(),
            text,
            Style::new().add_modifier(Modifier::BOLD),
        ),
        Entry::Assistant(text) => push(Span::raw(""), text, Style::new()),
        Entry::Reasoning(text) => push(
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
            ..
        } => {
            let mark = match state {
                ToolState::Running => "… ".yellow(),
                ToolState::Done => "✓ ".green(),
                ToolState::Failed => "✗ ".red(),
            };
            push(mark, title, Style::new().fg(Color::Blue));
            if !preview.is_empty() {
                push(
                    "  ⎿ ".dark_gray(),
                    preview,
                    Style::new().fg(Color::DarkGray),
                );
            }
        }
        Entry::Notice(text) => push("· ".dark_gray(), text, Style::new().fg(Color::DarkGray)),
        Entry::Error(text) => push("error: ".red().bold(), text, Style::new().fg(Color::Red)),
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
    if app.pending.is_none() {
        let x = inner.x + u16::try_from(col).unwrap_or(0);
        let y = inner.y + u16::try_from(row - skip).unwrap_or(0);
        frame.set_cursor_position(Position::new(x.min(inner.right().saturating_sub(1)), y));
    }
}

fn draw_status(frame: &mut Frame, app: &App, area: Rect) {
    let s = &app.status;
    let mut parts = vec![
        format!("smith · {}", s.model),
        s.approval.clone(),
        s.root.clone(),
    ];
    if s.tokens > 0 {
        parts.push(format!("{} tokens", short_count(s.tokens)));
    }
    if let Some(cost) = s.cost_usd {
        parts.push(format!("${cost:.4}"));
    }
    if app.scroll > 0 {
        parts.push(format!("↑{} lines (PageDown)", app.scroll));
    }
    let line = Line::from(format!(" {}", parts.join(" · "))).dark_gray();
    frame.render_widget(Paragraph::new(line), area);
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
        lines.push(Line::from(l).dark_gray());
    }
    let input = serde_json::to_string_pretty(&request.input).unwrap_or_default();
    if input != "{}" && input != "null" {
        lines.push(Line::default());
        let input_lines: Vec<&str> = input.lines().collect();
        for l in input_lines.iter().take(8) {
            lines.push(Line::from(truncate(l, inner_width)).fg(Color::Blue));
        }
        if input_lines.len() > 8 {
            lines.push(Line::from(format!("… {} more lines", input_lines.len() - 8)).dark_gray());
        }
    }
    lines.push(Line::default());
    let mut keys = vec!["[y] ".green().bold(), Span::raw("allow  ")];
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

    let height = (u16::try_from(lines.len()).unwrap_or(u16::MAX) + 2).min(area.height);
    let popup = area.centered(Constraint::Length(width), Constraint::Length(height));
    let block = Block::bordered()
        .title(" Allow this? ")
        .border_style(Style::new().fg(Color::Yellow));
    frame.render_widget(Clear, popup);
    frame.render_widget(Paragraph::new(lines).block(block), popup);
}

/// 1234 → "1.2k".
fn short_count(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => format!("{:.1}k", n as f64 / 1e3),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

fn truncate(s: &str, width: usize) -> String {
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
