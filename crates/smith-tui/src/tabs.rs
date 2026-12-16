//! Tab bar layout, rendering, and click hit-testing.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use crate::app::{App, Tab};
use crate::appearance::Palette;
use crate::text::printable;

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

pub(crate) fn draw_tabs(frame: &mut Frame, app: &App, area: Rect, palette: Palette) {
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
