//! A full-screen, scrollable view of long text: a diff (unified or side-by-side), a tool call's whole output,
//! or the help page, with incremental `/` search (`n`/`N`) and `c` clipboard copy.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

/// How a line of the viewer is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    Text,
    /// A section heading.
    Heading,
    Added,
    Removed,
    /// `@@ … @@` and `---`/`+++` lines.
    DiffMeta,
}

#[derive(Debug, Clone, Default)]
pub struct Viewer {
    pub title: String,
    pub lines: Vec<(String, LineKind)>,
    /// Markdown to render at the width the viewer is drawn at; when set, `lines` is not shown.
    pub markdown: Option<String>,
    /// Whether this viewer contains a unified diff (enables word-level highlights and `s` side-by-side toggle).
    pub is_diff: bool,
    /// Show diff side-by-side instead of unified (`s` toggles when [`Self::is_diff`]).
    pub side_by_side: bool,
    /// First row shown (of the wrapped rows).
    pub scroll: usize,
    /// Whether `/` search input is currently focused.
    pub searching: bool,
    /// Active case-insensitive search query.
    pub query: String,
    /// Row indices in the last rendered view matching [`Self::query`].
    pub match_rows: Vec<usize>,
    /// Index into [`Self::match_rows`] of the currently focused match.
    pub active_match: usize,
    /// Pending jump direction to apply on the next render after a search update or `n`/`N`.
    pub(crate) jump_to_match: bool,
}

/// What a key did to a [`Viewer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewerAction {
    Stay,
    Close,
    Copy,
}

impl Viewer {
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            ..Self::default()
        }
    }

    /// A page of markdown (headings, lists, tables, code), rendered when drawn.
    pub fn markdown(title: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            markdown: Some(text.into()),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn heading(mut self, text: &str) -> Self {
        if !self.lines.is_empty() {
            self.lines.push((String::new(), LineKind::Text));
        }
        self.lines.push((text.to_owned(), LineKind::Heading));
        self
    }

    #[must_use]
    pub fn text(mut self, text: &str) -> Self {
        self.lines
            .extend(text.lines().map(|l| (l.to_owned(), LineKind::Text)));
        self
    }

    /// Lines of a unified diff, coloured by their first character, with word-level and side-by-side support.
    #[must_use]
    pub fn diff(mut self, diff: &str) -> Self {
        self.is_diff = true;
        self.lines
            .extend(diff.lines().map(|l| (l.to_owned(), diff_kind(l))));
        self
    }

    /// The viewer's full text, for copying to the clipboard.
    pub fn plain_text(&self) -> String {
        if let Some(markdown) = &self.markdown {
            return markdown.clone();
        }
        self.lines
            .iter()
            .map(|(line, _)| line.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Handles a key in the viewer.
    pub fn handle_key(&mut self, key: KeyEvent) -> ViewerAction {
        if key.kind == KeyEventKind::Release {
            return ViewerAction::Stay;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        if self.searching {
            match key.code {
                KeyCode::Esc => {
                    self.searching = false;
                    self.query.clear();
                    self.match_rows.clear();
                    self.active_match = 0;
                    self.jump_to_match = false;
                }
                KeyCode::Char('c') if ctrl => return ViewerAction::Close,
                KeyCode::Enter => {
                    self.searching = false;
                    if !self.query.is_empty() {
                        self.jump_to_match = true;
                    }
                }
                KeyCode::Char('u') if ctrl => {
                    self.query.clear();
                    self.active_match = 0;
                }
                KeyCode::Backspace => {
                    self.query.pop();
                    self.active_match = 0;
                    self.jump_to_match = !self.query.is_empty();
                }
                KeyCode::Char(c) if !ctrl && !alt && !c.is_control() => {
                    self.query.push(c);
                    self.active_match = 0;
                    self.jump_to_match = true;
                }
                _ => {}
            }
            return ViewerAction::Stay;
        }

        match key.code {
            KeyCode::Esc if !self.query.is_empty() => {
                self.query.clear();
                self.match_rows.clear();
                self.active_match = 0;
                self.jump_to_match = false;
            }
            KeyCode::Esc | KeyCode::Char('q') => return ViewerAction::Close,
            KeyCode::Char('c') if ctrl => return ViewerAction::Close,
            KeyCode::Char('o') if ctrl => return ViewerAction::Close,
            KeyCode::Char('c') if key.modifiers.is_empty() => return ViewerAction::Copy,
            KeyCode::Char('s') if self.is_diff && key.modifiers.is_empty() => {
                self.side_by_side = !self.side_by_side;
            }
            KeyCode::Char('/') if key.modifiers.is_empty() => {
                self.searching = true;
                self.query.clear();
                self.active_match = 0;
            }
            KeyCode::Char('n') if !self.match_rows.is_empty() && key.modifiers.is_empty() => {
                self.active_match = (self.active_match + 1) % self.match_rows.len();
                self.jump_to_match = true;
            }
            KeyCode::Char('N') if !self.match_rows.is_empty() => {
                self.active_match =
                    (self.active_match + self.match_rows.len() - 1) % self.match_rows.len();
                self.jump_to_match = true;
            }
            KeyCode::Up | KeyCode::Char('k') => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => self.scroll = self.scroll.saturating_add(1),
            KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(20),
            KeyCode::PageDown | KeyCode::Char(' ') => self.scroll = self.scroll.saturating_add(20),
            KeyCode::Home | KeyCode::Char('g') => self.scroll = 0,
            // Clamped to the end when drawn.
            KeyCode::End | KeyCode::Char('G') => self.scroll = usize::MAX,
            _ => {}
        }
        ViewerAction::Stay
    }
}

pub(crate) fn diff_kind(line: &str) -> LineKind {
    if line.starts_with("+++ ") || line.starts_with("--- ") || line.starts_with("@@") {
        LineKind::DiffMeta
    } else if line.starts_with('+') {
        LineKind::Added
    } else if line.starts_with('-') {
        LineKind::Removed
    } else {
        LineKind::Text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn toggles_side_by_side_and_searches() {
        let mut v = Viewer::new("Diff").diff("-old\n+new\n");
        assert!(v.is_diff && !v.side_by_side);
        v.handle_key(key(KeyCode::Char('s')));
        assert!(v.side_by_side);

        v.handle_key(key(KeyCode::Char('/')));
        assert!(v.searching);
        v.handle_key(key(KeyCode::Char('n')));
        v.handle_key(key(KeyCode::Char('e')));
        v.handle_key(key(KeyCode::Enter));
        assert!(!v.searching && v.query == "ne");

        // First Esc clears active search; second Esc closes the viewer.
        assert_eq!(v.handle_key(key(KeyCode::Esc)), ViewerAction::Stay);
        assert!(v.query.is_empty());
        assert_eq!(v.handle_key(key(KeyCode::Esc)), ViewerAction::Close);
    }
}
