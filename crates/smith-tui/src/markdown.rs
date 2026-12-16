//! The model's answers as Markdown: headings, emphasis, code, lists, quotes, links, rules and tables, wrapped to
//! the transcript's width. It runs on every frame over partial text while an answer streams in, so unfinished
//! constructs (an open code fence) simply render as far as they go.

use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::appearance::Palette;
use crate::highlight::{Highlighter, Lang};
use crate::text::{printable, truncate};

/// `text` rendered as Markdown into lines at most `width` columns wide, styled with `palette`.
pub(crate) fn render_with(text: &str, width: usize, palette: Palette) -> Vec<Line<'static>> {
    let mut r = Renderer::new(width.max(8), palette);
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    for event in Parser::new_ext(text, options) {
        r.event(event);
    }
    r.finish()
}

/// A block that prefixes each of its lines.
enum Container {
    /// `│ ` on every line.
    Quote,
    /// The bullet or number on the item's first line, spaces as wide on the rest.
    Item { bullet: String, used: bool },
}

struct Table {
    alignments: Vec<Alignment>,
    rows: Vec<Vec<String>>,
    /// Rows from the header.
    header: usize,
    in_head: bool,
}

struct Renderer {
    width: usize,
    palette: Palette,
    out: Vec<Line<'static>>,
    styles: Vec<Style>,
    /// The paragraph (or item text, heading, …) being collected.
    runs: Vec<(String, Style)>,
    containers: Vec<Container>,
    /// The next number of each open list (`None`: bullets).
    lists: Vec<Option<u64>>,
    /// The language and text of the open code block.
    code: Option<(String, String)>,
    table: Option<Table>,
    /// Where the open link's text starts in `runs`, and where it points.
    link: Option<(usize, String)>,
    /// A blank line goes before the next block.
    blank: bool,
}

impl Renderer {
    fn new(width: usize, palette: Palette) -> Self {
        Self {
            width,
            palette,
            out: Vec::new(),
            styles: Vec::new(),
            runs: Vec::new(),
            containers: Vec::new(),
            lists: Vec::new(),
            code: None,
            table: None,
            link: None,
            blank: false,
        }
    }

    fn code_style(&self) -> Style {
        Style::new().fg(self.palette.code)
    }

    fn dim(&self) -> Style {
        self.palette.dim()
    }

    fn style(&self) -> Style {
        self.styles
            .iter()
            .fold(Style::new(), |all, s| all.patch(*s))
    }

    fn push_style(&mut self, style: Style) {
        self.styles.push(style);
    }

    fn pop_style(&mut self) {
        self.styles.pop();
    }

    fn text(&mut self, text: &str, style: Style) {
        if let Some((_, code)) = &mut self.code {
            code.push_str(text);
        } else if let Some(table) = &mut self.table {
            if let Some(cell) = table.rows.last_mut().and_then(|row| row.last_mut()) {
                cell.push_str(text);
            }
        } else {
            self.runs.push((printable(text), style));
        }
    }

    fn event(&mut self, event: Event<'_>) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(text) => {
                let style = self.style();
                self.text(&text, style);
            }
            Event::Code(text) => {
                let style = self.style().patch(self.code_style());
                self.text(&text, style);
            }
            Event::InlineMath(text) | Event::DisplayMath(text) => {
                let style = self.style().patch(self.code_style());
                self.text(&text, style);
            }
            Event::Html(text) | Event::InlineHtml(text) => self.text(&text, self.dim()),
            Event::SoftBreak => self.text(" ", Style::new()),
            Event::HardBreak => self.text("\n", Style::new()),
            Event::Rule => {
                self.start_block();
                let rule = "─".repeat(self.width.saturating_sub(self.prefix_width()));
                let mut spans = self.prefix(false);
                spans.push(Span::styled(rule, self.dim()));
                self.out.push(Line::from(spans));
                self.blank = true;
            }
            Event::TaskListMarker(done) => {
                let mark = if done { "[x] " } else { "[ ] " };
                self.text(mark, self.palette.accent());
            }
            Event::FootnoteReference(name) => self.text(&format!("[^{name}]"), self.dim()),
        }
    }

    fn start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph | Tag::HtmlBlock => self.start_block(),
            Tag::Heading { level, .. } => {
                self.start_block();
                self.push_style(match level {
                    HeadingLevel::H1 | HeadingLevel::H2 => self.palette.accent().bold(),
                    _ => Style::new().bold(),
                });
            }
            Tag::BlockQuote(_) => {
                self.start_block();
                self.containers.push(Container::Quote);
            }
            Tag::CodeBlock(kind) => {
                self.start_block();
                let lang = match kind {
                    CodeBlockKind::Fenced(info) => {
                        printable(info.split_whitespace().next().unwrap_or(""))
                    }
                    CodeBlockKind::Indented => String::new(),
                };
                self.code = Some((lang, String::new()));
            }
            Tag::List(first) => {
                self.flush();
                if self.lists.is_empty() {
                    self.start_block();
                }
                self.lists.push(first);
            }
            Tag::Item => {
                self.start_block();
                let bullet = match self.lists.last_mut() {
                    Some(Some(n)) => {
                        let bullet = format!("{n}. ");
                        *n += 1;
                        bullet
                    }
                    _ => match self.lists.len() {
                        1 => "• ".to_owned(),
                        2 => "◦ ".to_owned(),
                        _ => "▪ ".to_owned(),
                    },
                };
                self.containers.push(Container::Item {
                    bullet,
                    used: false,
                });
            }
            Tag::Table(alignments) => {
                self.start_block();
                self.table = Some(Table {
                    alignments,
                    rows: Vec::new(),
                    header: 0,
                    in_head: false,
                });
            }
            Tag::TableHead => {
                if let Some(table) = &mut self.table {
                    table.in_head = true;
                    table.rows.push(Vec::new());
                }
            }
            Tag::TableRow => {
                if let Some(table) = &mut self.table {
                    table.rows.push(Vec::new());
                }
            }
            Tag::TableCell => {
                if let Some(row) = self.table.as_mut().and_then(|t| t.rows.last_mut()) {
                    row.push(String::new());
                }
            }
            Tag::Emphasis => self.push_style(Style::new().add_modifier(Modifier::ITALIC)),
            Tag::Strong => self.push_style(Style::new().add_modifier(Modifier::BOLD)),
            Tag::Strikethrough => self.push_style(Style::new().add_modifier(Modifier::CROSSED_OUT)),
            Tag::Link { dest_url, .. } => {
                self.link = Some((self.runs.len(), dest_url.to_string()));
                self.push_style(
                    Style::new()
                        .fg(self.palette.info)
                        .add_modifier(Modifier::UNDERLINED),
                );
            }
            Tag::Image { .. } => self.text("[image: ", self.dim()),
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph | TagEnd::HtmlBlock => {
                self.flush();
                self.blank = true;
            }
            TagEnd::Heading(_) => {
                self.flush();
                self.pop_style();
                self.blank = true;
            }
            TagEnd::BlockQuote(_) => {
                self.flush();
                self.containers.pop();
                self.blank = true;
            }
            TagEnd::CodeBlock => {
                if let Some((lang, code)) = self.code.take() {
                    self.code_block(&lang, &code);
                }
                self.blank = true;
            }
            TagEnd::List(_) => {
                self.flush();
                self.lists.pop();
                // Nested lists sit tight in their item.
                self.blank = self.lists.is_empty();
            }
            TagEnd::Item => {
                self.flush();
                self.containers.pop();
            }
            TagEnd::Table => {
                if let Some(table) = self.table.take() {
                    self.table_lines(&table);
                }
                self.blank = true;
            }
            TagEnd::TableHead => {
                if let Some(table) = &mut self.table {
                    table.in_head = false;
                    table.header = table.rows.len();
                }
            }
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => self.pop_style(),
            TagEnd::Link => {
                self.pop_style();
                if let Some((start, dest)) = self.link.take() {
                    let label: String = self.runs[start.min(self.runs.len())..]
                        .iter()
                        .map(|(t, _)| t.as_str())
                        .collect();
                    if !dest.is_empty() && !dest.starts_with('#') && label.trim() != dest {
                        self.text(&format!(" ({dest})"), self.dim());
                    }
                }
            }
            TagEnd::Image => self.text("]", self.dim()),
            _ => {}
        }
    }

    /// Before a block: what's collected so far goes out, then a blank line if one is due.
    fn start_block(&mut self) {
        self.flush();
        if self.blank && !self.out.is_empty() {
            let spans = self.prefix(true);
            self.out.push(Line::from(spans));
        }
        self.blank = false;
    }

    /// The containers' prefix for the next line. On a blank line bullets aren't used up.
    fn prefix(&mut self, blank: bool) -> Vec<Span<'static>> {
        let dim = self.dim();
        let accent = self.palette.accent();
        let mut spans = Vec::new();
        for container in &mut self.containers {
            match container {
                Container::Quote => spans.push(Span::styled("│ ", dim)),
                Container::Item { bullet, used } => {
                    if *used || blank {
                        spans.push(Span::raw(" ".repeat(bullet.width())));
                    } else {
                        spans.push(Span::styled(bullet.clone(), accent));
                        *used = true;
                    }
                }
            }
        }
        spans
    }

    fn prefix_width(&self) -> usize {
        self.containers
            .iter()
            .map(|c| match c {
                Container::Quote => 2,
                Container::Item { bullet, .. } => bullet.width(),
            })
            .sum()
    }

    /// Wraps the collected runs into lines.
    fn flush(&mut self) {
        let runs = std::mem::take(&mut self.runs);
        if runs.iter().all(|(t, _)| t.trim().is_empty()) {
            return;
        }
        let room = self.width.saturating_sub(self.prefix_width()).max(4);
        for row in wrap_runs(&runs, room) {
            let mut spans = self.prefix(false);
            spans.extend(row.into_iter().map(|(t, s)| Span::styled(t, s)));
            self.out.push(Line::from(spans));
        }
    }

    fn code_block(&mut self, lang: &str, code: &str) {
        let room = self.width.saturating_sub(self.prefix_width() + 2).max(4);
        let dim = self.dim();
        let code_style = self.code_style();
        let gutter = || Span::styled("▎ ", dim);
        let safe_lang = printable(lang);
        if !safe_lang.is_empty() {
            let mut spans = self.prefix(false);
            spans.push(gutter());
            spans.push(Span::styled(
                safe_lang.clone(),
                dim.add_modifier(Modifier::ITALIC),
            ));
            self.out.push(Line::from(spans));
        }
        let mut highlighter = Lang::parse(&safe_lang).map(Highlighter::new);
        for line in code.strip_suffix('\n').unwrap_or(code).split('\n') {
            let clean = printable(line);
            if let Some(hl) = &mut highlighter {
                let highlighted = hl.highlight_line(&clean, self.palette);
                for row in wrap_code_spans(highlighted, room) {
                    let mut spans = self.prefix(false);
                    spans.push(gutter());
                    spans.extend(row);
                    self.out.push(Line::from(spans));
                }
            } else {
                for row in hard_rows(&clean, room) {
                    let mut spans = self.prefix(false);
                    spans.push(gutter());
                    spans.push(Span::styled(row, code_style));
                    self.out.push(Line::from(spans));
                }
            }
        }
    }

    fn table_lines(&mut self, table: &Table) {
        let columns = table.rows.iter().map(Vec::len).max().unwrap_or(0);
        if columns == 0 {
            return;
        }
        let cell =
            |row: &[String], i: usize| row.get(i).map(|c| printable(c.trim())).unwrap_or_default();
        let mut widths: Vec<usize> = (0..columns)
            .map(|i| {
                table
                    .rows
                    .iter()
                    .map(|r| cell(r, i).width())
                    .max()
                    .unwrap_or(0)
                    .max(1)
            })
            .collect();
        let room = self.width.saturating_sub(self.prefix_width());
        let separators = 3 * (columns - 1);
        while widths.iter().sum::<usize>() + separators > room {
            let Some((widest, w)) = widths.iter().copied().enumerate().max_by_key(|&(_, w)| w)
            else {
                break;
            };
            if w <= 3 {
                break;
            }
            widths[widest] -= 1;
        }
        let dim = self.dim();
        for (r, row) in table.rows.iter().enumerate() {
            let mut spans = self.prefix(false);
            for (i, &w) in widths.iter().enumerate() {
                if i > 0 {
                    spans.push(Span::styled(" │ ", dim));
                }
                let text = truncate(&cell(row, i), w);
                let pad = w.saturating_sub(text.width());
                let (left, right) = match table.alignments.get(i) {
                    Some(Alignment::Right) => (pad, 0),
                    Some(Alignment::Center) => (pad / 2, pad - pad / 2),
                    _ => (0, pad),
                };
                let padded = format!("{}{text}{}", " ".repeat(left), " ".repeat(right));
                spans.push(if r < table.header {
                    Span::styled(padded, Style::new().bold())
                } else {
                    Span::raw(padded)
                });
            }
            self.out.push(Line::from(spans));
            if r + 1 == table.header {
                let mut spans = self.prefix(false);
                let rule: Vec<String> = widths.iter().map(|&w| "─".repeat(w)).collect();
                spans.push(Span::styled(rule.join("─┼─"), dim));
                self.out.push(Line::from(spans));
            }
        }
    }

    fn finish(mut self) -> Vec<Line<'static>> {
        if let Some((lang, code)) = self.code.take() {
            self.code_block(&lang, &code);
        }
        if let Some(table) = self.table.take() {
            self.table_lines(&table);
        }
        self.flush();
        self.out
    }
}

/// Styled runs word-wrapped into rows of at most `width` columns; `\n` in a run breaks the row. Words wider
/// than a row are broken anywhere; spaces at the start of a wrapped row are dropped.
fn wrap_runs(runs: &[(String, Style)], width: usize) -> Vec<Vec<(String, Style)>> {
    let mut rows: Vec<Vec<(String, Style)>> = vec![Vec::new()];
    let mut used = 0usize;
    let push = |rows: &mut Vec<Vec<(String, Style)>>, text: &str, style: Style| {
        let row = rows.last_mut().expect("a row");
        match row.last_mut() {
            Some((last, s)) if *s == style => last.push_str(text),
            _ => row.push((text.to_owned(), style)),
        }
    };
    for (text, style) in runs {
        for (i, line) in text.split('\n').enumerate() {
            if i > 0 {
                rows.push(Vec::new());
                used = 0;
            }
            for word in split_words(line) {
                let w = word.width();
                if word.trim().is_empty() {
                    if used > 0 && used + w <= width {
                        push(&mut rows, word, *style);
                        used += w;
                    }
                    continue;
                }
                if used + w > width && used > 0 {
                    rows.push(Vec::new());
                    used = 0;
                }
                if w > width {
                    for c in word.chars() {
                        let cw = c.width().unwrap_or(0);
                        if used + cw > width {
                            rows.push(Vec::new());
                            used = 0;
                        }
                        push(&mut rows, &c.to_string(), *style);
                        used += cw;
                    }
                } else {
                    push(&mut rows, word, *style);
                    used += w;
                }
            }
        }
    }
    for row in &mut rows {
        if let Some((last, _)) = row.last_mut() {
            let trimmed = last.trim_end().len();
            last.truncate(trimmed);
        }
    }
    rows
}

/// `line` split into words and the runs of spaces between them.
fn split_words(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut in_space = None;
    for (i, c) in line.char_indices() {
        let space = c == ' ';
        if in_space.is_some_and(|s| s != space) {
            out.push(&line[start..i]);
            start = i;
        }
        in_space = Some(space);
    }
    if start < line.len() {
        out.push(&line[start..]);
    }
    out
}

/// `text` cut into rows of at most `width` columns, anywhere (for code, whose spacing matters).
fn hard_rows(text: &str, width: usize) -> Vec<String> {
    let mut rows = vec![String::new()];
    let mut used = 0;
    for c in text.chars() {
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

/// Hard-wraps syntax-highlighted spans into rows of at most `width` display columns, preserving styles.
fn wrap_code_spans(spans: Vec<Span<'static>>, width: usize) -> Vec<Vec<Span<'static>>> {
    let mut rows: Vec<Vec<Span<'static>>> = vec![Vec::new()];
    let mut used = 0usize;
    for span in spans {
        let style = span.style;
        for c in span.content.chars() {
            let w = c.width().unwrap_or(0);
            if used + w > width && used > 0 {
                rows.push(Vec::new());
                used = 0;
            }
            if let Some(row) = rows.last_mut() {
                if let Some(last) = row.last_mut()
                    && last.style == style
                {
                    last.content.to_mut().push(c);
                } else {
                    row.push(Span::styled(c.to_string(), style));
                }
            }
            used += w;
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::appearance::Appearance;
    use ratatui::style::Color;

    fn render(text: &str, width: usize) -> Vec<Line<'static>> {
        render_with(text, width, Palette::from(Appearance::default()))
    }

    fn plain(lines: &[Line<'_>]) -> Vec<String> {
        lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect()
    }

    fn style_of(lines: &[Line<'_>], text: &str) -> Option<Style> {
        lines
            .iter()
            .flat_map(|l| &l.spans)
            .find(|s| s.content.contains(text))
            .map(|s| s.style)
    }

    #[test]
    fn headings_emphasis_and_inline_code() {
        let lines = render("## Summary\n\nThis is **bold**, *soft* and `code`.", 80);
        assert_eq!(
            plain(&lines),
            ["Summary", "", "This is bold, soft and code."]
        );
        assert!(
            style_of(&lines, "Summary").is_some_and(|s| s.add_modifier.contains(Modifier::BOLD))
        );
        assert!(style_of(&lines, "bold").is_some_and(|s| s.add_modifier.contains(Modifier::BOLD)));
        assert!(
            style_of(&lines, "soft").is_some_and(|s| s.add_modifier.contains(Modifier::ITALIC))
        );
        assert_eq!(
            style_of(&lines, "code").map(|s| s.fg),
            Some(Some(Color::Yellow))
        );
    }

    #[test]
    fn lists_wrap_under_their_bullets() {
        let lines = render(
            "1. **First** point that is long enough to wrap\n2. Second\n   - nested\n",
            24,
        );
        assert_eq!(
            plain(&lines),
            [
                "1. First point that is",
                "   long enough to wrap",
                "2. Second",
                "   ◦ nested"
            ]
        );
    }

    #[test]
    fn code_blocks_keep_their_spacing() {
        let lines = render(
            "Look:\n\n```rust\nfn main() {\n    run();\n}\n```\nDone.",
            40,
        );
        assert_eq!(
            plain(&lines),
            [
                "Look:",
                "",
                "▎ rust",
                "▎ fn main() {",
                "▎     run();",
                "▎ }",
                "",
                "Done."
            ]
        );
        // Still streaming: an open fence renders what's there.
        assert_eq!(plain(&render("```\nlet x", 40)), ["▎ let x"]);
    }

    #[test]
    fn quotes_links_rules_and_tables() {
        let lines = render(
            "> careful\n\nSee [the docs](https://example.com).\n\n---\n\n| a | bb |\n|---|---:|\n| 1 | 2 |\n",
            40,
        );
        let text = plain(&lines);
        assert_eq!(text[0], "│ careful");
        assert_eq!(text[2], "See the docs (https://example.com).");
        assert!(text[4].starts_with("────"));
        assert_eq!(&text[6..], ["a │ bb", "──┼───", "1 │  2"]);
    }

    #[test]
    fn long_words_and_wide_tables_fit() {
        for line in plain(&render(&"x".repeat(50), 20)) {
            assert!(line.width() <= 20, "{line}");
        }
        let wide = "| aaaaaaaaaaaaaaaa | bbbbbbbbbbbbbbbbbbbb |\n|---|---|\n| 1 | 2 |\n";
        for line in plain(&render(wide, 20)) {
            assert!(line.width() <= 20, "{line}");
        }
    }
}
