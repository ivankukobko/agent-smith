//! A full-screen, scrollable view of long text: a diff, a tool call's whole output.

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
    /// First row shown (of the wrapped rows).
    pub scroll: usize,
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

    /// Lines of a unified diff, coloured by their first character.
    #[must_use]
    pub fn diff(mut self, diff: &str) -> Self {
        self.lines
            .extend(diff.lines().map(|l| (l.to_owned(), diff_kind(l))));
        self
    }

    /// Handles a key; `false` when the viewer should close.
    pub fn handle_key(&mut self, key: KeyEvent) -> bool {
        if key.kind == KeyEventKind::Release {
            return true;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => return false,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => return false,
            KeyCode::Char('o') if key.modifiers.contains(KeyModifiers::CONTROL) => return false,
            KeyCode::Up | KeyCode::Char('k') => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => self.scroll = self.scroll.saturating_add(1),
            KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(20),
            KeyCode::PageDown | KeyCode::Char(' ') => self.scroll = self.scroll.saturating_add(20),
            KeyCode::Home | KeyCode::Char('g') => self.scroll = 0,
            // Clamped to the end when drawn.
            KeyCode::End | KeyCode::Char('G') => self.scroll = usize::MAX,
            _ => {}
        }
        true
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
