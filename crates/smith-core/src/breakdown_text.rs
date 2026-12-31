//! The `/context` page as text: what fills the model's context window, as a bar and a table. The terminal UI
//! shows it in a viewer and editors get it as a message, so it is plain lines.
//!
//! Every category has its own glyph and its numbers are always written out, so the bar reads without colour.

use crate::breakdown::{ContextBreakdown, ContextPart, PartKind};

/// 1234 → "1.2k".
pub fn short_count(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => format!("{:.1}k", n as f64 / 1e3),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

/// A name from a tool or a server, safe to print: control characters (escape sequences) are dropped and it is cut
/// to `max` characters.
fn clean(name: &str, max: usize) -> String {
    let printable: String = name.chars().filter(|c| !c.is_control()).collect();
    smith_util::truncate_chars(&printable, max)
}

/// Cells in the bar.
const BAR: usize = 48;
/// Items listed under a category, unless `/context all`.
const TOP: usize = 5;
/// Names are cut to this many columns: they come from MCP servers and project files.
const NAME: usize = 36;
/// A category taking this percent of the window or more is worth a hint.
const NOTABLE_PERCENT: u64 = 10;
/// Past this percent of the window, the conversation is close to full.
const FULL_PERCENT: u64 = 80;

pub fn glyph(kind: PartKind) -> char {
    match kind {
        PartKind::SystemPrompt => '█',
        PartKind::ProjectInstructions => '▓',
        PartKind::Tools => '▒',
        PartKind::McpTools => '░',
        PartKind::Skills => '▚',
        PartKind::Prompts => '▞',
        PartKind::Replies => '▙',
        PartKind::ToolCalls => '▜',
        PartKind::ToolResults => '▟',
        PartKind::Images => '▛',
        PartKind::DeferredTools => '·',
    }
}

fn label(kind: PartKind) -> &'static str {
    match kind {
        PartKind::SystemPrompt => "System prompt",
        PartKind::ProjectInstructions => "Project instructions",
        PartKind::Tools => "Tools",
        PartKind::McpTools => "MCP tools",
        PartKind::Skills => "Skills",
        PartKind::Prompts => "Your prompts",
        PartKind::Replies => "Model replies",
        PartKind::ToolCalls => "Tool calls",
        PartKind::ToolResults => "Tool results",
        PartKind::Images => "Images",
        PartKind::DeferredTools => "Not loaded yet (tool_search)",
    }
}

pub const FREE: char = '·';
pub const RESERVED: char = '~';
const COMPACT_MARK: char = '|';

/// The bar: one run of cells per category, then the reserve, then what is free, with `|` where automatic
/// compaction starts. Without a window the bar is the used part only.
pub fn bar(b: &ContextBreakdown, width: usize) -> String {
    let width = width.max(1);
    let total = b.window.unwrap_or(b.used).max(1);
    let mut cells: Vec<char> = Vec::with_capacity(width);
    let mut sofar = 0u64;
    let push_to = |cells: &mut Vec<char>, upto: u64, c: char| {
        let end = ((upto as f64 / total as f64) * width as f64).round() as usize;
        while cells.len() < end.min(width) {
            cells.push(c);
        }
    };
    for part in &b.parts {
        sofar += part.tokens;
        push_to(&mut cells, sofar, glyph(part.kind));
    }
    if let Some(window) = b.window {
        // What is left once the reserve is taken out, then the reserve at the end.
        let reserve_start = window.saturating_sub(b.reserved);
        push_to(&mut cells, reserve_start, FREE);
        push_to(&mut cells, window, RESERVED);
    }
    cells.resize(width, FREE);
    if let (Some(at), Some(window)) = (b.compact_at, b.window) {
        let i = ((at as f64 / window.max(1) as f64) * width as f64) as usize;
        if let Some(cell) = cells.get_mut(i.min(width - 1)) {
            *cell = COMPACT_MARK;
        }
    }
    cells.into_iter().collect()
}

fn percent(b: &ContextBreakdown, tokens: u64) -> String {
    match b.percent(tokens) {
        Some(p) => format!("{p}%"),
        None => String::new(),
    }
}

fn row(name: &str, tokens: u64, percent: &str) -> String {
    format!("  {name:<34} {:>7}  {percent:>4}", short_count(tokens))
}

fn item_rows(out: &mut Vec<String>, part: &ContextPart, all: bool) {
    let items = if part.kind == PartKind::McpTools {
        part.by_server()
    } else {
        part.items.clone()
    };
    let shown = if all {
        items.len()
    } else {
        TOP.min(items.len())
    };
    for item in &items[..shown] {
        let name = clean(&item.name, NAME);
        let name = match item.message {
            Some(n) => format!("{name} (message {})", n + 1),
            None => name,
        };
        out.push(format!("      {name:<30} {:>7}", short_count(item.tokens)));
    }
    if items.len() > shown {
        out.push(format!(
            "      … and {} more (/context all)",
            items.len() - shown
        ));
    }
}

/// One-line advice, only where the numbers call for it.
fn hints(b: &ContextBreakdown) -> Vec<String> {
    let mut out = Vec::new();
    let notable = |tokens: u64| b.percent(tokens).is_some_and(|p| p >= NOTABLE_PERCENT);
    if let Some(mcp) = b.part(PartKind::McpTools)
        && notable(mcp.tokens)
        && b.deferred.items.is_empty()
    {
        out.push(format!(
            "MCP tools take {} of the window and are sent with every request. Setting tool_loading = \"lazy\" \
             under [mcp] loads them on demand.",
            percent(b, mcp.tokens)
        ));
    }
    if let Some(results) = b.part(PartKind::ToolResults)
        && notable(results.tokens)
        && results.tokens * 2 > b.used
    {
        out.push(format!(
            "Tool results are {} of the window, over half of what is used. /compact summarizes the \
             conversation; when the window fills, old tool output is dropped first.",
            percent(b, results.tokens)
        ));
    }
    if let Some(agents) = b.part(PartKind::ProjectInstructions)
        && notable(agents.tokens)
    {
        out.push(format!(
            "The project's instructions (AGENTS.md or CLAUDE.md) take {} of the window and are sent with every \
             request. A shorter file leaves more room.",
            percent(b, agents.tokens)
        ));
    }
    match (b.compact_at, b.percent(b.used)) {
        (Some(at), _) if b.used >= at => out.push(
            "The conversation is past the automatic compaction mark: it is compacted before your next prompt."
                .into(),
        ),
        (None, Some(p)) if p >= FULL_PERCENT => {
            out.push("The window is nearly full. /compact frees room.".into());
        }
        _ => {}
    }
    out
}

/// The page. `all` lists every item instead of the largest few.
pub fn report(b: &ContextBreakdown, all: bool) -> String {
    let mut lines: Vec<String> = Vec::new();
    lines.push(match (b.window, b.percent(b.used)) {
        (Some(w), Some(p)) => format!(
            "{} of {} tokens used ({p}%)",
            short_count(b.used),
            short_count(w)
        ),
        _ => format!(
            "{} tokens used (the window isn't known)",
            short_count(b.used)
        ),
    });
    lines.push(format!("[{}]", bar(b, BAR)));
    if b.compact_at.is_some() {
        lines.push(format!(
            "  {COMPACT_MARK} compacts automatically here   {RESERVED} kept for the answer   {FREE} free"
        ));
    }
    lines.push(String::new());

    for part in &b.parts {
        lines.push(format!(
            "{} {}",
            glyph(part.kind),
            row(label(part.kind), part.tokens, &percent(b, part.tokens)).trim_start()
        ));
        if matches!(
            part.kind,
            PartKind::Tools | PartKind::McpTools | PartKind::ToolResults
        ) {
            item_rows(&mut lines, part, all);
        }
    }
    if b.window.is_some() {
        lines.push(format!(
            "{RESERVED} {}",
            row("Kept for the answer", b.reserved, &percent(b, b.reserved)).trim_start()
        ));
        let free = b.free().unwrap_or(0);
        lines.push(format!(
            "{FREE} {}",
            row("Free", free, &percent(b, free)).trim_start()
        ));
    }
    if !b.deferred.items.is_empty() {
        lines.push(String::new());
        lines.push(format!(
            "{} tokens in {} MCP tools aren't sent until the model loads them with tool_search, so they aren't counted above.",
            short_count(b.deferred.tokens),
            b.deferred.items.len()
        ));
        item_rows(&mut lines, &b.deferred, all);
    }

    lines.push(String::new());
    lines.push(match b.reported {
        Some(reported) if b.calibrated => format!(
            "The provider counted {} tokens for the last request. The split is estimated from sizes, \
             scaled by what the provider has counted so far.",
            short_count(reported)
        ),
        Some(reported) => format!(
            "The provider counted {} tokens for the last request. The split is estimated from sizes.",
            short_count(reported)
        ),
        None => "No request has been counted yet, so every number is estimated from sizes.".into(),
    });
    let hints = hints(b);
    if !hints.is_empty() {
        lines.push(String::new());
        lines.extend(hints.into_iter().map(|h| format!("Tip: {h}")));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use crate::breakdown::ContextItem;

    use super::*;

    fn part(kind: PartKind, tokens: u64, items: &[(&str, u64)]) -> ContextPart {
        ContextPart {
            kind,
            tokens,
            items: items
                .iter()
                .map(|(name, tokens)| ContextItem {
                    name: (*name).into(),
                    tokens: *tokens,
                    message: None,
                })
                .collect(),
        }
    }

    fn breakdown(parts: Vec<ContextPart>) -> ContextBreakdown {
        let used = parts.iter().map(|p| p.tokens).sum();
        ContextBreakdown {
            window: Some(10_000),
            reported: None,
            calibrated: false,
            parts,
            used,
            reserved: 1_000,
            compact_at: None,
            deferred: part(PartKind::DeferredTools, 0, &[]),
        }
    }

    fn text(report: &str) -> String {
        report.to_owned()
    }

    #[test]
    fn the_bar_is_always_the_same_width_and_ends_in_the_reserve() {
        let b = breakdown(vec![
            part(PartKind::SystemPrompt, 2_000, &[]),
            part(PartKind::ToolResults, 3_000, &[]),
        ]);
        let bar = bar(&b, BAR);
        assert_eq!(bar.chars().count(), BAR);
        assert!(bar.starts_with("█████████"), "{bar}");
        assert!(bar.ends_with("~~~~"), "{bar}");
        assert!(bar.contains('▟') && bar.contains(FREE));
        // Even a full window keeps to the width.
        let full = breakdown(vec![part(PartKind::Tools, 50_000, &[])]);
        assert_eq!(super::bar(&full, BAR).chars().count(), BAR);
    }

    #[test]
    fn the_compaction_mark_sits_at_its_share_of_the_window() {
        let mut b = breakdown(vec![part(PartKind::SystemPrompt, 1_000, &[])]);
        b.compact_at = Some(5_000);
        let bar = bar(&b, BAR);
        assert_eq!(bar.chars().position(|c| c == COMPACT_MARK), Some(BAR / 2));
    }

    #[test]
    fn rows_give_tokens_and_percent_and_the_largest_items() {
        let b = breakdown(vec![
            part(PartKind::SystemPrompt, 1_200, &[]),
            part(
                PartKind::McpTools,
                1_500,
                &[("github__a", 900), ("github__b", 300), ("fs__c", 300)],
            ),
        ]);
        let page = text(&report(&b, false));
        assert!(page.contains("2.7k of 10.0k tokens used (27%)"), "{page}");
        assert!(
            page.contains("System prompt") && page.contains("12%"),
            "{page}"
        );
        // MCP tools by server, not by tool.
        assert!(
            page.contains("github") && !page.contains("github__a"),
            "{page}"
        );
        assert!(
            page.contains("Kept for the answer") && page.contains("Free"),
            "{page}"
        );
    }

    #[test]
    fn only_the_top_items_show_unless_all_is_asked() {
        let items: Vec<(String, u64)> = (0..8).map(|n| (format!("tool{n}"), 100 - n)).collect();
        let refs: Vec<(&str, u64)> = items.iter().map(|(n, t)| (n.as_str(), *t)).collect();
        let b = breakdown(vec![part(PartKind::Tools, 800, &refs)]);
        let short = text(&report(&b, false));
        assert!(
            short.contains("tool4") && !short.contains("tool5"),
            "{short}"
        );
        assert!(short.contains("and 3 more (/context all)"), "{short}");
        let all = text(&report(&b, true));
        assert!(all.contains("tool7") && !all.contains("more"), "{all}");
    }

    #[test]
    fn names_from_servers_are_cleaned_and_cut() {
        let hostile = format!("evil\x1b[31m{}", "x".repeat(200));
        let b = breakdown(vec![part(PartKind::Tools, 100, &[(&hostile, 100)])]);
        let page = report(&b, false);
        assert!(page.lines().all(|l| !l.contains('\x1b')));
        assert!(page.lines().all(|l| l.chars().count() < 80), "{page}");
    }

    #[test]
    fn hints_appear_only_when_their_numbers_do() {
        let quiet = breakdown(vec![
            part(PartKind::SystemPrompt, 500, &[]),
            part(PartKind::McpTools, 300, &[("a__b", 300)]),
        ]);
        assert!(!text(&report(&quiet, false)).contains("Tip:"));

        let busy = breakdown(vec![
            part(PartKind::McpTools, 1_500, &[("a__b", 1_500)]),
            part(PartKind::ToolResults, 5_000, &[]),
            part(PartKind::ProjectInstructions, 1_100, &[]),
        ]);
        let tips = text(&report(&busy, false));
        assert!(tips.contains("tool_loading = \"lazy\""), "{tips}");
        assert!(tips.contains("Tool results are 50%"), "{tips}");
        assert!(tips.contains("CLAUDE.md) take 11%"), "{tips}");

        // Tools already loaded on demand need no advice to do it.
        let mut lazy = busy.clone();
        lazy.deferred = part(PartKind::DeferredTools, 4_000, &[("x__y", 4_000)]);
        let lazy = text(&report(&lazy, false));
        assert!(!lazy.contains("tool_loading"), "{lazy}");
        assert!(
            lazy.contains("aren't sent until the model loads them"),
            "{lazy}"
        );
    }

    #[test]
    fn a_nearly_full_window_says_what_to_do() {
        let b = breakdown(vec![part(PartKind::Replies, 8_500, &[])]);
        assert!(text(&report(&b, false)).contains("/compact frees room"));
        let mut auto = b.clone();
        auto.compact_at = Some(8_000);
        assert!(text(&report(&auto, false)).contains("compacted before your next prompt"));
        auto.compact_at = Some(9_000);
        assert!(!text(&report(&auto, false)).contains("Tip:"));
    }

    #[test]
    fn without_a_window_the_page_still_reads() {
        let mut b = breakdown(vec![part(PartKind::SystemPrompt, 700, &[])]);
        b.window = None;
        b.reserved = 0;
        let page = text(&report(&b, false));
        assert!(page.contains("the window isn't known"), "{page}");
        assert!(!page.contains("Free"), "{page}");
        assert!(page.contains("every number is estimated"), "{page}");
    }
}
