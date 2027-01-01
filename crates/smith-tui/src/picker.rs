//! A list to choose from: trust and setup before the chat, `/model` inside it.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use smith_core::Choice;

use crate::complete;

#[derive(Debug, Clone)]
pub struct Picker {
    pub title: String,
    /// Shown above the choices; may be long (a file to review), and is cut to fit.
    pub body: String,
    pub choices: Vec<Choice>,
    pub selected: usize,
    /// Offer `s`: choose, and save the choice for next time.
    pub save_key: bool,
    /// Whether `d` deletes the chosen row (the resume picker).
    pub delete_key: bool,
    /// Offer `/` to fuzzy-filter the choices.
    pub filterable: bool,
    /// Whether `/` filter input is currently active.
    pub filtering: bool,
    /// The current filter query when [`Self::filtering`] is true.
    pub filter: String,
}

/// What a key did to a picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Picked {
    /// Still choosing.
    Open,
    Chosen {
        index: usize,
        save: bool,
    },
    /// The row at `index` should be deleted (the `d` key, when the picker offers it).
    Delete {
        index: usize,
    },
    Cancelled,
}

impl Picker {
    pub fn new(title: impl Into<String>, body: impl Into<String>, choices: Vec<Choice>) -> Self {
        Self {
            title: title.into(),
            body: body.into(),
            choices,
            selected: 0,
            save_key: false,
            delete_key: false,
            filterable: false,
            filtering: false,
            filter: String::new(),
        }
    }

    #[must_use]
    pub fn with_filter(mut self) -> Self {
        self.filterable = true;
        self
    }

    /// Indices into [`Self::choices`] matching the current filter, in display order.
    pub fn visible_indices(&self) -> Vec<usize> {
        if self.filter.is_empty() {
            return (0..self.choices.len()).collect();
        }
        let mut scored: Vec<(i64, usize)> = self
            .choices
            .iter()
            .enumerate()
            .filter_map(|(i, choice)| {
                let label = complete::score(&self.filter, &choice.label).map(|s| s + 10_000);
                let detail = complete::score(&self.filter, &choice.detail);
                let best = match (label, detail) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (Some(a), None) => Some(a),
                    (None, Some(b)) => Some(b),
                    (None, None) => None,
                };
                best.map(|s| (s, i))
            })
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        scored.into_iter().map(|(_, i)| i).collect()
    }

    /// Moves the selection up or down by one row within the visible choices.
    pub fn move_selection(&mut self, up: bool) {
        let last = self.visible_indices().len().saturating_sub(1);
        self.selected = if up {
            self.selected.saturating_sub(1)
        } else {
            (self.selected + 1).min(last)
        };
    }

    #[must_use]
    pub fn with_delete_key(mut self) -> Self {
        self.delete_key = true;
        self
    }

    #[must_use]
    pub fn with_save_key(mut self) -> Self {
        self.save_key = true;
        self
    }

    #[must_use]
    pub fn selecting(mut self, index: usize) -> Self {
        self.selected = index.min(self.choices.len().saturating_sub(1));
        self
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Picked {
        if key.kind == KeyEventKind::Release {
            return Picked::Open;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let visible = self.visible_indices();
        let last = visible.len().saturating_sub(1);
        self.selected = self.selected.min(last);

        if self.filtering {
            match key.code {
                KeyCode::Esc => {
                    self.filtering = false;
                    self.filter.clear();
                    self.selected = 0;
                }
                KeyCode::Char('c') if ctrl => return Picked::Cancelled,
                KeyCode::Up => self.selected = self.selected.saturating_sub(1),
                KeyCode::Down => self.selected = (self.selected + 1).min(last),
                KeyCode::Char('p') if ctrl => self.selected = self.selected.saturating_sub(1),
                KeyCode::Char('n') if ctrl => self.selected = (self.selected + 1).min(last),
                KeyCode::Home => self.selected = 0,
                KeyCode::End => self.selected = last,
                KeyCode::PageUp => self.selected = self.selected.saturating_sub(10),
                KeyCode::PageDown => self.selected = (self.selected + 10).min(last),
                KeyCode::Enter => {
                    if let Some(&index) = visible.get(self.selected) {
                        return Picked::Chosen { index, save: false };
                    }
                }
                KeyCode::Char('s') if ctrl && self.save_key => {
                    if let Some(&index) = visible.get(self.selected) {
                        return Picked::Chosen { index, save: true };
                    }
                }
                KeyCode::Char('u') if ctrl => {
                    self.filter.clear();
                    self.selected = 0;
                }
                KeyCode::Backspace => {
                    self.filter.pop();
                    self.selected = 0;
                }
                KeyCode::Char(c) if !ctrl && !alt && !c.is_control() => {
                    self.filter.push(c);
                    self.selected = 0;
                }
                _ => {}
            }
            return Picked::Open;
        }

        match key.code {
            KeyCode::Char('/') if self.filterable && !ctrl && !alt => {
                self.filtering = true;
                self.selected = 0;
            }
            KeyCode::Up | KeyCode::Char('k') => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => self.selected = (self.selected + 1).min(last),
            KeyCode::Home => self.selected = 0,
            KeyCode::End => self.selected = last,
            KeyCode::PageUp => self.selected = self.selected.saturating_sub(10),
            KeyCode::PageDown => self.selected = (self.selected + 10).min(last),
            KeyCode::Enter => {
                if let Some(&index) = visible.get(self.selected) {
                    return Picked::Chosen { index, save: false };
                }
            }
            KeyCode::Char('d') if self.delete_key => {
                if let Some(&index) = visible.get(self.selected) {
                    return Picked::Delete { index };
                }
            }
            KeyCode::Char('s') if self.save_key => {
                if let Some(&index) = visible.get(self.selected) {
                    return Picked::Chosen { index, save: true };
                }
            }
            KeyCode::Char(c @ '1'..='9') => {
                let pos = usize::from(c as u8 - b'1');
                if let Some(&index) = visible.get(pos) {
                    return Picked::Chosen { index, save: false };
                }
            }
            KeyCode::Esc | KeyCode::Char('q') => return Picked::Cancelled,
            KeyCode::Char('c') if ctrl => return Picked::Cancelled,
            _ => {}
        }
        Picked::Open
    }
}

/// A line of text to type or paste. Hidden, as for an API key, unless [`Self::shown`]: only its length is shown then.
#[derive(Clone)]
pub struct SecretInput {
    pub title: String,
    /// Shown above the input.
    pub body: String,
    value: String,
    shown: bool,
}

impl std::fmt::Debug for SecretInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretInput")
            .field("title", &self.title)
            .field("chars", &self.chars())
            .finish_non_exhaustive()
    }
}

/// What a key did to a [`SecretInput`].
#[derive(Clone, PartialEq, Eq)]
pub enum Typed {
    Open,
    Done(String),
    Cancelled,
}

impl std::fmt::Debug for Typed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Typed::Open => f.write_str("Open"),
            Typed::Done(_) => f.write_str("Done(<hidden>)"),
            Typed::Cancelled => f.write_str("Cancelled"),
        }
    }
}

impl SecretInput {
    pub fn new(title: impl Into<String>, body: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            body: body.into(),
            value: String::new(),
            shown: false,
        }
    }

    /// Text that isn't a secret: it is shown, may have spaces, and starts as `value`.
    #[must_use]
    pub fn shown(mut self, value: impl Into<String>) -> Self {
        self.shown = true;
        self.value = value.into();
        self
    }

    /// The text so far, when it isn't a secret.
    pub fn visible(&self) -> Option<&str> {
        self.shown.then_some(self.value.as_str())
    }

    /// How many characters have been typed.
    pub fn chars(&self) -> usize {
        self.value.chars().count()
    }

    /// Pasted text. Keys have no spaces or line breaks, so those (a copied trailing newline) are dropped.
    pub fn paste(&mut self, text: &str) {
        if self.shown {
            let text = text.trim().chars().filter(|c| !c.is_control());
            self.value.extend(text);
            return;
        }
        self.value.extend(
            text.chars()
                .filter(|c| !c.is_whitespace() && !c.is_control()),
        );
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Typed {
        if key.kind == KeyEventKind::Release {
            return Typed::Open;
        }
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Enter if !self.value.trim().is_empty() => {
                return Typed::Done(self.value.trim().to_owned());
            }
            KeyCode::Esc => return Typed::Cancelled,
            KeyCode::Char('c') if control => return Typed::Cancelled,
            KeyCode::Char('u') if control => self.value.clear(),
            KeyCode::Backspace => {
                self.value.pop();
            }
            KeyCode::Char(c) if !control && (self.shown || !c.is_whitespace()) => {
                self.value.push(c);
            }
            _ => {}
        }
        Typed::Open
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn moves_chooses_and_cancels() {
        let mut p = Picker::new("t", "", vec![Choice::new("a", ""), Choice::new("b", "")]);
        assert_eq!(p.handle_key(key(KeyCode::Up)), Picked::Open);
        p.handle_key(key(KeyCode::Down));
        p.handle_key(key(KeyCode::Down));
        assert_eq!(p.selected, 1);
        assert_eq!(
            p.handle_key(key(KeyCode::Char('s'))),
            Picked::Open,
            "no save key"
        );
        assert_eq!(
            p.handle_key(key(KeyCode::Enter)),
            Picked::Chosen {
                index: 1,
                save: false
            }
        );
        assert_eq!(
            p.handle_key(key(KeyCode::Char('1'))),
            Picked::Chosen {
                index: 0,
                save: false
            }
        );
        let mut p = p.with_save_key();
        assert_eq!(
            p.handle_key(key(KeyCode::Char('s'))),
            Picked::Chosen {
                index: 1,
                save: true
            }
        );
        assert_eq!(p.handle_key(key(KeyCode::Esc)), Picked::Cancelled);
    }

    #[test]
    fn d_deletes_only_where_the_picker_offers_it() {
        let p = Picker::new("t", "b", vec![Choice::new("a", "x")]);
        let mut plain = p.clone();
        assert_eq!(plain.handle_key(key(KeyCode::Char('d'))), Picked::Open);
        let mut p = p.with_delete_key();
        assert_eq!(
            p.handle_key(key(KeyCode::Char('d'))),
            Picked::Delete { index: 0 }
        );
    }

    #[test]
    fn filtering_narrows_choices_and_returns_original_index() {
        let mut p = Picker::new(
            "Model",
            "",
            vec![
                Choice::new("anthropic/claude-sonnet", "remote"),
                Choice::new("ollama/qwen3-coder", "local loaded"),
                Choice::new("openai/gpt-5", "remote"),
            ],
        )
        .with_save_key()
        .with_filter();

        // `/` enters filter mode; typing filters by label or detail.
        assert_eq!(p.handle_key(key(KeyCode::Char('/'))), Picked::Open);
        assert!(p.filtering);
        for c in "qwen".chars() {
            assert_eq!(p.handle_key(key(KeyCode::Char(c))), Picked::Open);
        }
        assert_eq!(p.visible_indices(), [1]);
        // Enter chooses the original index (1), not 0.
        assert_eq!(
            p.handle_key(key(KeyCode::Enter)),
            Picked::Chosen {
                index: 1,
                save: false
            }
        );
        // Ctrl+S saves as default directly from filter mode.
        assert_eq!(
            p.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)),
            Picked::Chosen {
                index: 1,
                save: true
            }
        );
        // First Esc clears the filter and exits filter mode; second Esc cancels the picker.
        assert_eq!(p.handle_key(key(KeyCode::Esc)), Picked::Open);
        assert!(!p.filtering && p.filter.is_empty());
        assert_eq!(p.handle_key(key(KeyCode::Esc)), Picked::Cancelled);

        // A non-filterable picker ignores `/`.
        let mut plain = Picker::new("Confirm", "", vec![Choice::new("Yes", "")]);
        assert_eq!(plain.handle_key(key(KeyCode::Char('/'))), Picked::Open);
        assert!(!plain.filtering);
    }

    #[test]
    fn a_secret_is_typed_or_pasted_and_never_shown() {
        let mut s = SecretInput::new("Key", "");
        assert_eq!(s.handle_key(key(KeyCode::Enter)), Typed::Open, "empty");
        s.paste("sk-ab c\n");
        assert_eq!(s.chars(), 6);
        s.handle_key(key(KeyCode::Backspace));
        s.handle_key(key(KeyCode::Char('d')));
        assert!(!format!("{s:?}").contains("sk-"), "{s:?}");
        let done = s.handle_key(key(KeyCode::Enter));
        assert_eq!(done, Typed::Done("sk-abd".into()));
        assert_eq!(format!("{done:?}"), "Done(<hidden>)");
        s.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(s.chars(), 0);
        assert_eq!(s.handle_key(key(KeyCode::Esc)), Typed::Cancelled);
    }
}
