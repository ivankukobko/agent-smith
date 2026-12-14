//! A list to choose from: trust and setup before the chat, `/model` inside it.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub label: String,
    /// Shown dimmed after the label.
    pub detail: String,
}

impl Choice {
    pub fn new(label: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            detail: detail.into(),
        }
    }
}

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
        }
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
        let last = self.choices.len().saturating_sub(1);
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => self.selected = (self.selected + 1).min(last),
            KeyCode::Home => self.selected = 0,
            KeyCode::End => self.selected = last,
            KeyCode::PageUp => self.selected = self.selected.saturating_sub(10),
            KeyCode::PageDown => self.selected = (self.selected + 10).min(last),
            KeyCode::Enter if !self.choices.is_empty() => {
                return Picked::Chosen {
                    index: self.selected,
                    save: false,
                };
            }
            KeyCode::Char('d') if self.delete_key && !self.choices.is_empty() => {
                return Picked::Delete {
                    index: self.selected,
                };
            }
            KeyCode::Char('s') if self.save_key && !self.choices.is_empty() => {
                return Picked::Chosen {
                    index: self.selected,
                    save: true,
                };
            }
            KeyCode::Char(c @ '1'..='9') => {
                let index = usize::from(c as u8 - b'1');
                if index < self.choices.len() {
                    return Picked::Chosen { index, save: false };
                }
            }
            KeyCode::Esc | KeyCode::Char('q') => return Picked::Cancelled,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                return Picked::Cancelled;
            }
            _ => {}
        }
        Picked::Open
    }
}

/// A line of hidden text to type or paste, such as an API key. Only its length is ever shown.
#[derive(Clone)]
pub struct SecretInput {
    pub title: String,
    /// Shown above the input.
    pub body: String,
    value: String,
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
        }
    }

    /// How many characters have been typed.
    pub fn chars(&self) -> usize {
        self.value.chars().count()
    }

    /// Pasted text. Keys have no spaces or line breaks, so those (a copied trailing newline) are dropped.
    pub fn paste(&mut self, text: &str) {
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
            KeyCode::Enter if !self.value.is_empty() => return Typed::Done(self.value.clone()),
            KeyCode::Esc => return Typed::Cancelled,
            KeyCode::Char('c') if control => return Typed::Cancelled,
            KeyCode::Char('u') if control => self.value.clear(),
            KeyCode::Backspace => {
                self.value.pop();
            }
            KeyCode::Char(c) if !control && !c.is_whitespace() => self.value.push(c),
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
