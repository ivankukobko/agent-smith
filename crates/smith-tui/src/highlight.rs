//! Lightweight, zero-dependency syntax highlighting for fenced code blocks in Markdown.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;

use crate::appearance::Palette;

/// Language family for tokenization rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lang {
    Rust,
    Python,
    JsTs,
    Go,
    CFamily,
    Shell,
    Json,
    TomlYaml,
    Sql,
    Diff,
}

impl Lang {
    pub fn parse(info: &str) -> Option<Self> {
        match info.trim().to_ascii_lowercase().as_str() {
            "rs" | "rust" => Some(Self::Rust),
            "py" | "python" | "py3" => Some(Self::Python),
            "js" | "jsx" | "ts" | "tsx" | "javascript" | "typescript" | "mjs" | "cjs" => {
                Some(Self::JsTs)
            }
            "go" | "golang" => Some(Self::Go),
            "c" | "h" | "cpp" | "cc" | "cxx" | "hpp" | "java" | "cs" | "csharp" | "swift"
            | "kt" | "kotlin" => Some(Self::CFamily),
            "sh" | "bash" | "zsh" | "shell" | "fish" => Some(Self::Shell),
            "json" | "jsonc" | "jsonl" => Some(Self::Json),
            "toml" | "yaml" | "yml" | "ini" => Some(Self::TomlYaml),
            "sql" | "postgres" | "postgresql" | "sqlite" => Some(Self::Sql),
            "diff" | "patch" => Some(Self::Diff),
            _ => None,
        }
    }

    fn has_slash_comments(self) -> bool {
        matches!(
            self,
            Self::Rust | Self::JsTs | Self::Go | Self::CFamily | Self::Json
        )
    }

    fn has_hash_comments(self) -> bool {
        matches!(self, Self::Python | Self::Shell | Self::TomlYaml)
    }

    fn has_dash_comments(self) -> bool {
        matches!(self, Self::Sql)
    }

    fn is_keyword(self, word: &str) -> bool {
        match self {
            Self::Rust => matches!(
                word,
                "as" | "async"
                    | "await"
                    | "break"
                    | "const"
                    | "continue"
                    | "crate"
                    | "dyn"
                    | "else"
                    | "enum"
                    | "extern"
                    | "false"
                    | "fn"
                    | "for"
                    | "if"
                    | "impl"
                    | "in"
                    | "let"
                    | "loop"
                    | "match"
                    | "mod"
                    | "move"
                    | "mut"
                    | "pub"
                    | "ref"
                    | "return"
                    | "self"
                    | "Self"
                    | "static"
                    | "struct"
                    | "super"
                    | "trait"
                    | "true"
                    | "type"
                    | "unsafe"
                    | "use"
                    | "where"
                    | "while"
            ),
            Self::Python => matches!(
                word,
                "and"
                    | "as"
                    | "assert"
                    | "async"
                    | "await"
                    | "break"
                    | "class"
                    | "continue"
                    | "def"
                    | "del"
                    | "elif"
                    | "else"
                    | "except"
                    | "False"
                    | "finally"
                    | "for"
                    | "from"
                    | "global"
                    | "if"
                    | "import"
                    | "in"
                    | "is"
                    | "lambda"
                    | "None"
                    | "nonlocal"
                    | "not"
                    | "or"
                    | "pass"
                    | "raise"
                    | "return"
                    | "True"
                    | "try"
                    | "while"
                    | "with"
                    | "yield"
            ),
            Self::JsTs => matches!(
                word,
                "as" | "async"
                    | "await"
                    | "break"
                    | "case"
                    | "catch"
                    | "class"
                    | "const"
                    | "continue"
                    | "default"
                    | "delete"
                    | "do"
                    | "else"
                    | "enum"
                    | "export"
                    | "extends"
                    | "false"
                    | "finally"
                    | "for"
                    | "from"
                    | "function"
                    | "if"
                    | "implements"
                    | "import"
                    | "in"
                    | "instanceof"
                    | "interface"
                    | "let"
                    | "new"
                    | "null"
                    | "of"
                    | "private"
                    | "protected"
                    | "public"
                    | "readonly"
                    | "return"
                    | "static"
                    | "super"
                    | "switch"
                    | "this"
                    | "throw"
                    | "true"
                    | "try"
                    | "type"
                    | "typeof"
                    | "undefined"
                    | "var"
                    | "void"
                    | "while"
                    | "yield"
            ),
            Self::Go => matches!(
                word,
                "break"
                    | "case"
                    | "chan"
                    | "const"
                    | "continue"
                    | "default"
                    | "defer"
                    | "else"
                    | "fallthrough"
                    | "false"
                    | "for"
                    | "func"
                    | "go"
                    | "goto"
                    | "if"
                    | "import"
                    | "interface"
                    | "map"
                    | "nil"
                    | "package"
                    | "range"
                    | "return"
                    | "select"
                    | "struct"
                    | "switch"
                    | "true"
                    | "type"
                    | "var"
            ),
            Self::CFamily => matches!(
                word,
                "auto"
                    | "bool"
                    | "break"
                    | "case"
                    | "catch"
                    | "char"
                    | "class"
                    | "const"
                    | "continue"
                    | "default"
                    | "do"
                    | "double"
                    | "else"
                    | "enum"
                    | "extern"
                    | "false"
                    | "final"
                    | "float"
                    | "for"
                    | "if"
                    | "import"
                    | "inline"
                    | "int"
                    | "interface"
                    | "long"
                    | "namespace"
                    | "new"
                    | "null"
                    | "nullptr"
                    | "override"
                    | "package"
                    | "private"
                    | "protected"
                    | "public"
                    | "return"
                    | "short"
                    | "signed"
                    | "sizeof"
                    | "static"
                    | "struct"
                    | "switch"
                    | "template"
                    | "this"
                    | "throw"
                    | "true"
                    | "try"
                    | "typedef"
                    | "typename"
                    | "unsigned"
                    | "using"
                    | "virtual"
                    | "void"
                    | "volatile"
                    | "while"
            ),
            Self::Shell => matches!(
                word,
                "case"
                    | "do"
                    | "done"
                    | "elif"
                    | "else"
                    | "esac"
                    | "export"
                    | "fi"
                    | "for"
                    | "function"
                    | "if"
                    | "in"
                    | "local"
                    | "readonly"
                    | "return"
                    | "then"
                    | "unset"
                    | "until"
                    | "while"
            ),
            Self::Json => matches!(word, "true" | "false" | "null"),
            Self::TomlYaml => matches!(word, "true" | "false" | "null" | "yes" | "no"),
            Self::Sql => matches!(
                word.to_ascii_uppercase().as_str(),
                "SELECT"
                    | "FROM"
                    | "WHERE"
                    | "INSERT"
                    | "INTO"
                    | "VALUES"
                    | "UPDATE"
                    | "SET"
                    | "DELETE"
                    | "CREATE"
                    | "TABLE"
                    | "INDEX"
                    | "DROP"
                    | "ALTER"
                    | "JOIN"
                    | "LEFT"
                    | "RIGHT"
                    | "INNER"
                    | "OUTER"
                    | "ON"
                    | "GROUP"
                    | "ORDER"
                    | "BY"
                    | "LIMIT"
                    | "AS"
                    | "AND"
                    | "OR"
                    | "NOT"
                    | "IN"
                    | "IS"
                    | "NULL"
                    | "DISTINCT"
                    | "HAVING"
                    | "UNION"
                    | "CASE"
                    | "WHEN"
                    | "THEN"
                    | "ELSE"
                    | "END"
            ),
            Self::Diff => false,
        }
    }
}

/// Persistent multi-line state across lines of one code block (e.g. `/* ... */` block comments).
#[derive(Debug)]
pub(crate) struct Highlighter {
    lang: Lang,
    in_block_comment: bool,
}

impl Highlighter {
    pub fn new(lang: Lang) -> Self {
        Self {
            lang,
            in_block_comment: false,
        }
    }

    pub fn highlight_line(&mut self, line: &str, palette: Palette) -> Vec<Span<'static>> {
        if self.lang == Lang::Diff {
            let style =
                if line.starts_with("+++ ") || line.starts_with("--- ") || line.starts_with("@@") {
                    palette.accent()
                } else if line.starts_with('+') {
                    Style::new().fg(palette.ok)
                } else if line.starts_with('-') {
                    Style::new().fg(palette.err)
                } else {
                    Style::new()
                };
            return vec![Span::styled(line.to_owned(), style)];
        }

        let kw_style = palette.accent().bold();
        let str_style = Style::new().fg(palette.ok);
        let num_style = Style::new().fg(palette.warn);
        let comment_style = palette.dim().add_modifier(Modifier::ITALIC);
        let type_style = Style::new().fg(palette.info);
        let attr_style = Style::new().fg(if palette.light {
            Color::Indexed(127)
        } else {
            Color::Magenta
        });

        let mut spans: Vec<Span<'static>> = Vec::new();
        let bytes = line.as_bytes();
        let len = bytes.len();
        let mut i = 0usize;

        let push = |spans: &mut Vec<Span<'static>>, text: &str, style: Style| {
            if text.is_empty() {
                return;
            }
            if let Some(last) = spans.last_mut()
                && last.style == style
            {
                last.content.to_mut().push_str(text);
                return;
            }
            spans.push(Span::styled(text.to_owned(), style));
        };

        while i < len {
            if self.in_block_comment {
                if let Some(end) = line[i..].find("*/") {
                    let next = i + end + 2;
                    push(&mut spans, &line[i..next], comment_style);
                    i = next;
                    self.in_block_comment = false;
                } else {
                    push(&mut spans, &line[i..], comment_style);
                    return spans;
                }
                continue;
            }

            let rest = &line[i..];

            // Line comments.
            if (self.lang.has_slash_comments() && rest.starts_with("//"))
                || (self.lang.has_hash_comments() && rest.starts_with('#'))
                || (self.lang.has_dash_comments() && rest.starts_with("--"))
            {
                push(&mut spans, rest, comment_style);
                return spans;
            }

            // Block comments (`/* ... */`).
            if self.lang.has_slash_comments() && rest.starts_with("/*") {
                if let Some(end) = rest[2..].find("*/") {
                    let next = i + 2 + end + 2;
                    push(&mut spans, &line[i..next], comment_style);
                    i = next;
                } else {
                    push(&mut spans, rest, comment_style);
                    self.in_block_comment = true;
                    return spans;
                }
                continue;
            }

            // Rust attributes (`#[...]` / `#![...]`).
            if self.lang == Lang::Rust
                && (rest.starts_with("#[") || rest.starts_with("#!["))
                && let Some(end) = rest.find(']')
            {
                let next = i + end + 1;
                push(&mut spans, &line[i..next], attr_style);
                i = next;
                continue;
            }

            // Strings (`"..."`, `'...'`, `` `...` ``). Skip Rust lifetimes like `'a`.
            let b = bytes[i];
            if b == b'"'
                || b == b'`'
                || (b == b'\''
                    && (self.lang != Lang::Rust
                        || (i + 2 < len && bytes[i + 2] == b'\'')
                        || (i + 3 < len && bytes[i + 1] == b'\\' && bytes[i + 3] == b'\'')))
            {
                let quote = b;
                let mut j = i + 1;
                while j < len {
                    if bytes[j] == b'\\' && j + 1 < len {
                        j += 2;
                        continue;
                    }
                    if bytes[j] == quote {
                        j += 1;
                        break;
                    }
                    j += 1;
                }
                // JSON object keys (`"key":`) get accent styling so structure stands out from values.
                let after = line[j..].trim_start();
                let style = if self.lang == Lang::Json && after.starts_with(':') {
                    palette.accent()
                } else {
                    str_style
                };
                push(&mut spans, &line[i..j], style);
                i = j;
                continue;
            }

            // TOML section headers (`[section]`).
            if self.lang == Lang::TomlYaml
                && i == 0
                && rest.trim_start().starts_with('[')
                && rest.trim_end().ends_with(']')
            {
                push(&mut spans, rest, kw_style);
                return spans;
            }

            // Numbers.
            if b.is_ascii_digit() {
                let mut j = i + 1;
                while j < len
                    && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_' || bytes[j] == b'.')
                {
                    j += 1;
                }
                push(&mut spans, &line[i..j], num_style);
                i = j;
                continue;
            }

            // Identifiers, keywords, macros, types, and decorators.
            if b.is_ascii_alphabetic() || b == b'_' || (b == b'@' && self.lang == Lang::Python) {
                let mut j = i + 1;
                while j < len && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
                    j += 1;
                }
                let word = &line[i..j];
                let style = if b == b'@' {
                    attr_style
                } else if self.lang == Lang::Rust && j < len && bytes[j] == b'!' {
                    j += 1;
                    attr_style
                } else if self.lang.is_keyword(word) {
                    kw_style
                } else if self.lang == Lang::TomlYaml
                    && line[j..].trim_start().starts_with(['=', ':'])
                    && line[..i].trim().is_empty()
                {
                    palette.accent()
                } else if word.chars().next().is_some_and(char::is_uppercase)
                    && matches!(
                        self.lang,
                        Lang::Rust | Lang::Go | Lang::JsTs | Lang::CFamily
                    )
                {
                    type_style
                } else {
                    Style::new()
                };
                push(&mut spans, &line[i..j], style);
                i = j;
                continue;
            }

            // Any other character (UTF-8 safe).
            let ch = rest.chars().next().map_or(1, char::len_utf8);
            push(&mut spans, &line[i..i + ch], Style::new());
            i += ch;
        }
        spans
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::appearance::Appearance;

    #[test]
    fn highlights_rust_keywords_strings_macros_and_comments() {
        let palette = Palette::from(Appearance::default());
        let mut h = Highlighter::new(Lang::Rust);
        let spans = h.highlight_line("fn main() { println!(\"hi\"); // note", palette);
        assert!(
            spans
                .iter()
                .any(|s| s.content == "fn" && s.style == palette.accent().bold())
        );
        assert!(
            spans
                .iter()
                .any(|s| s.content == "println!" && s.style.fg == Some(Color::Magenta))
        );
        assert!(
            spans
                .iter()
                .any(|s| s.content == "\"hi\"" && s.style.fg == Some(palette.ok))
        );
        assert!(
            spans
                .iter()
                .any(|s| s.content == "// note" && s.style.add_modifier.contains(Modifier::ITALIC))
        );
    }

    #[test]
    fn tracks_multiline_block_comments() {
        let palette = Palette::from(Appearance::default());
        let mut h = Highlighter::new(Lang::Rust);
        let first = h.highlight_line("/* start", palette);
        let second = h.highlight_line("middle */ let x = 42;", palette);
        assert_eq!(first.len(), 1);
        assert!(first[0].style.add_modifier.contains(Modifier::ITALIC));
        assert!(second.iter().any(|s| s.content == "middle */"));
        assert!(
            second
                .iter()
                .any(|s| s.content == "let" && s.style == palette.accent().bold())
        );
        assert!(
            second
                .iter()
                .any(|s| s.content == "42" && s.style.fg == Some(palette.warn))
        );
    }
}
