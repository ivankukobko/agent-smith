//! Pure cursor and text-editing operations on `App`'s prompt input buffer.

use super::App;

impl App {
    pub fn set_input(&mut self, text: String) {
        self.cursor = text.chars().count();
        self.input = text;
    }

    pub(super) fn byte_index(&self, chars: usize) -> usize {
        self.input
            .char_indices()
            .nth(chars)
            .map_or(self.input.len(), |(i, _)| i)
    }

    pub(super) fn insert(&mut self, c: char) {
        if c.is_control() && c != '\n' && c != '\t' {
            return;
        }
        self.history_pos = None;
        let at = self.byte_index(self.cursor);
        self.input.insert(at, c);
        self.cursor += 1;
    }

    pub(super) fn remove_at(&mut self, chars: usize) {
        if chars < self.input.chars().count() {
            self.history_pos = None;
            let at = self.byte_index(chars);
            self.input.remove(at);
        }
    }

    pub(super) fn delete_range(&mut self, start: usize, end: usize) {
        if start >= end {
            return;
        }
        self.history_pos = None;
        let from = self.byte_index(start);
        let to = self.byte_index(end);
        self.input.replace_range(from..to, "");
        self.cursor = start;
    }

    /// Char index of the start of the logical line containing `at`.
    pub(super) fn line_start(&self, at: usize) -> usize {
        let chars: Vec<char> = self.input.chars().collect();
        let mut i = at.min(chars.len());
        while i > 0 && chars[i - 1] != '\n' {
            i -= 1;
        }
        i
    }

    /// Char index of the end of the logical line containing `at` (before its `\n`, or end of input).
    pub(super) fn line_end(&self, at: usize) -> usize {
        let chars: Vec<char> = self.input.chars().collect();
        let mut i = at.min(chars.len());
        while i < chars.len() && chars[i] != '\n' {
            i += 1;
        }
        i
    }

    /// Moves the cursor up or down one logical line, keeping the column where the target line is long enough.
    /// Returns `false` when already on the first (for `up`) or last (for `!up`) line.
    pub(super) fn move_vertical(&mut self, up: bool) -> bool {
        let chars: Vec<char> = self.input.chars().collect();
        let cur = self.cursor.min(chars.len());
        let start = self.line_start(cur);
        let col = cur - start;
        if up {
            if start == 0 {
                return false;
            }
            let prev_end = start - 1;
            let prev_start = self.line_start(prev_end);
            self.cursor = prev_start + col.min(prev_end - prev_start);
            true
        } else {
            let end = self.line_end(cur);
            if end >= chars.len() {
                return false;
            }
            let next_start = end + 1;
            let next_end = self.line_end(next_start);
            self.cursor = next_start + col.min(next_end - next_start);
            true
        }
    }

    pub(super) fn prev_word_start(&self) -> usize {
        let chars: Vec<char> = self.input.chars().collect();
        let mut i = self.cursor.min(chars.len());
        while i > 0 && chars[i - 1].is_whitespace() {
            i -= 1;
        }
        if i == 0 {
            return 0;
        }
        let word = is_word_char(chars[i - 1]);
        while i > 0 && !chars[i - 1].is_whitespace() && is_word_char(chars[i - 1]) == word {
            i -= 1;
        }
        i
    }

    pub(super) fn next_word_end(&self) -> usize {
        let chars: Vec<char> = self.input.chars().collect();
        let mut i = self.cursor.min(chars.len());
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        if i >= chars.len() {
            return chars.len();
        }
        let word = is_word_char(chars[i]);
        while i < chars.len() && !chars[i].is_whitespace() && is_word_char(chars[i]) == word {
            i += 1;
        }
        i
    }

    pub(super) fn delete_word_back(&mut self) {
        let start = self.prev_word_start();
        let end = self.cursor;
        self.delete_range(start, end);
    }

    pub(super) fn delete_word_forward(&mut self) {
        let start = self.cursor;
        let end = self.next_word_end();
        self.delete_range(start, end);
    }

    pub(super) fn kill_to_line_start(&mut self) {
        let start = self.line_start(self.cursor);
        if start == self.cursor && self.cursor > 0 {
            self.delete_range(self.cursor - 1, self.cursor);
        } else {
            self.delete_range(start, self.cursor);
        }
    }

    pub(super) fn kill_to_line_end(&mut self) {
        let end = self.line_end(self.cursor);
        let len = self.input.chars().count();
        if end == self.cursor && self.cursor < len {
            self.delete_range(self.cursor, self.cursor + 1);
        } else {
            self.delete_range(self.cursor, end);
        }
    }
}

/// Word characters for Readline-style word jumps and deletions (identifiers stay together, path separators split).
fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}
