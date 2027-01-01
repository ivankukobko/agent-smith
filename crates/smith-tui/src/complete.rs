//! Completion popups: `@file` (fuzzy matching of workspace paths) and `/command`.

/// Matches shown at most.
pub const MAX_MATCHES: usize = 8;

/// What a popup completes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    File,
    Command,
}

/// The completion popup: the `@` or `/` being completed and what matches it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Completion {
    pub kind: Kind,
    /// Char index of the `@` or `/` in the input.
    pub start: usize,
    pub query: String,
    pub matches: Vec<String>,
    /// What each match is (commands' descriptions); empty for files.
    pub details: Vec<String>,
    pub selected: usize,
}

/// The slash commands and what they do. Each works without an argument; the description says what one adds.
pub const COMMANDS: &[(&str, &str)] = &[
    ("model", "pick a model · /model <provider/model>"),
    ("provider", "set up another model provider · /provider add"),
    (
        "mode",
        "list modes · /mode plan|read-only|ask|auto-edit|auto",
    ),
    (
        "goal",
        "keep working until done · /goal <goal> [--until \"<command>\"] · /goal stop",
    ),
    (
        "compact",
        "summarize the conversation to free context · /compact [what to keep]",
    ),
    (
        "effort",
        "how hard the model thinks · /effort off|low|medium|high|default",
    ),
    (
        "trust",
        "how much the agent may do here without asking · /trust standard|relaxed|open",
    ),
    ("diff", "the workspace's changes"),
    (
        "context",
        "what fills the context window · /context all lists every item",
    ),
    ("undo", "undo the last prompt's file changes"),
    ("resume", "continue a saved conversation"),
    (
        "rewind",
        "go back to before an earlier prompt: conversation, files or both",
    ),
    (
        "reload",
        "load the model again in LM Studio with your context size · /reload [tokens]",
    ),
    ("new", "start a new conversation"),
    ("clear", "clear the screen and start a new conversation"),
    (
        "chat",
        "list chats · /chat new [name] · /chat <n> · /chat close",
    ),
    (
        "worktree",
        "a chat in its own git worktree · /worktree new [--repo path] [name] · /worktree commit [message] · /worktree remove",
    ),
    ("open", "a chat in another project folder · /open <path>"),
    (
        "copy",
        "copy to clipboard · /copy [code|all] (default: last reply)",
    ),
    (
        "panel",
        "show, hide or resize the side panel (F2 · /panel <width>)",
    ),
    ("help", "keys and commands"),
    ("quit", "leave smith"),
];

/// The commands matching `query`: the built-in ones, then `custom` (name, description). Exactly the name first,
/// then prefix matches in that order, then the rest by score.
pub fn commands(query: &str, custom: &[(String, String)]) -> Vec<(String, String)> {
    let query = query.to_lowercase();
    let all: Vec<(String, String)> = COMMANDS
        .iter()
        .map(|(n, d)| ((*n).to_owned(), (*d).to_owned()))
        .chain(custom.iter().cloned())
        .collect();
    let mut scored: Vec<(bool, i64, usize)> = all
        .iter()
        .enumerate()
        .filter_map(|(i, (name, _))| {
            let prefix = name.to_lowercase().starts_with(&query);
            score(&query, name).map(|s| (prefix, s, i))
        })
        .collect();
    scored.sort_by(|a, b| {
        let (exact_a, exact_b) = (all[a.2].0 == query, all[b.2].0 == query);
        if exact_a != exact_b {
            return exact_b.cmp(&exact_a);
        }
        b.0.cmp(&a.0).then(if a.0 && b.0 {
            a.2.cmp(&b.2)
        } else {
            b.1.cmp(&a.1).then(a.2.cmp(&b.2))
        })
    });
    scored.into_iter().map(|(_, _, i)| all[i].clone()).collect()
}

/// The `/command` being typed: the text after the `/` up to the cursor, when the input starts with `/` and the
/// cursor is still in its first word.
pub fn command_at(input: &str, cursor: usize) -> Option<String> {
    let typed: String = input.chars().take(cursor).collect();
    let name = typed.strip_prefix('/')?;
    (!name.contains(char::is_whitespace) && !name.contains('/')).then(|| name.to_owned())
}

/// How well `path` matches `query`: every query char in order (case-insensitive), more for runs of chars, for
/// chars that start a path segment or word, and for matches in the file name; `None` when it doesn't match.
pub fn score(query: &str, path: &str) -> Option<i64> {
    let path_chars: Vec<char> = path.chars().collect();
    let lower: Vec<char> = path_chars.iter().flat_map(|c| c.to_lowercase()).collect();
    if lower.len() != path_chars.len() {
        return None;
    }
    let name_start = path.rfind('/').map_or(0, |i| path[..=i].chars().count());
    let mut score = 0i64;
    let mut at = 0usize;
    let mut previous: Option<usize> = None;
    for q in query.chars().flat_map(char::to_lowercase) {
        let found = (at..lower.len()).find(|&i| lower[i] == q)?;
        let starts_word =
            found == 0 || matches!(path_chars[found - 1], '/' | '_' | '-' | '.' | ' ');
        score += 1;
        if previous.is_some_and(|p| p + 1 == found) {
            score += 5;
        }
        if starts_word {
            score += 8;
        }
        if found >= name_start {
            score += 3;
        }
        previous = Some(found);
        at = found + 1;
    }
    // Shorter paths first among equals.
    Some(score * 100 - i64::try_from(path_chars.len()).unwrap_or(i64::MAX / 200))
}

/// The best matches for `query` among `files`; with no query, the shallowest paths.
pub fn best(query: &str, files: &[String]) -> Vec<String> {
    if query.is_empty() {
        let mut shallow: Vec<&String> = files.iter().collect();
        shallow.sort_by_key(|f| (f.matches('/').count(), f.len()));
        return shallow.into_iter().take(MAX_MATCHES).cloned().collect();
    }
    let mut scored: Vec<(i64, &String)> = files
        .iter()
        .filter_map(|f| score(query, f).map(|s| (s, f)))
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
    scored
        .into_iter()
        .take(MAX_MATCHES)
        .map(|(_, f)| f.clone())
        .collect()
}

/// The `@mention` the cursor is in: the char index of its `@` and the text after it up to the cursor. An `@` only
/// starts a mention at the start of the input or after whitespace (so `a@b.c` isn't one).
pub fn mention_at(input: &str, cursor: usize) -> Option<(usize, String)> {
    let chars: Vec<char> = input.chars().collect();
    let cursor = cursor.min(chars.len());
    let mut i = cursor;
    while i > 0 && !chars[i - 1].is_whitespace() {
        i -= 1;
        if chars[i] == '@' && (i == 0 || chars[i - 1].is_whitespace()) {
            return Some((i, chars[i + 1..cursor].iter().collect()));
        }
    }
    None
}

/// The paths `@mentioned` in `text`: `@path`, or `@"path with spaces"`.
pub fn mentions(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find('@') {
        let starts_word = at == 0 || rest[..at].ends_with(char::is_whitespace);
        let after = &rest[at + 1..];
        let (path, next) = match after.strip_prefix('"') {
            Some(quoted) if starts_word => match quoted.find('"') {
                Some(end) => (quoted[..end].to_owned(), &quoted[end + 1..]),
                None => (String::new(), after),
            },
            _ => {
                let end = after.find(char::is_whitespace).unwrap_or(after.len());
                let word = &after[..end];
                let path = if starts_word {
                    word.trim_end_matches([',', '.', ';', ':', ')', '?', '!', '"', '\''])
                } else {
                    ""
                };
                (path.to_owned(), &after[end..])
            }
        };
        if !path.is_empty() && !out.contains(&path) {
            out.push(path);
        }
        rest = next;
    }
    out
}

/// Image files attach as images.
pub fn is_image_path(path: &str) -> bool {
    let lower = path.to_lowercase();
    [".png", ".jpg", ".jpeg", ".gif", ".webp"]
        .iter()
        .any(|ext| lower.ends_with(ext))
}

/// A pasted or dropped path to an image file, as a mention: terminals paste dropped files as paths, quoted or
/// with `\ ` for spaces. `None` when `pasted` isn't one path to an existing image.
pub fn image_mention(pasted: &str) -> Option<String> {
    let text = pasted.trim();
    if text.contains('\n') {
        return None;
    }
    let path = if let Some(inner) = text
        .strip_prefix('\'')
        .and_then(|t| t.strip_suffix('\''))
        .or_else(|| text.strip_prefix('"').and_then(|t| t.strip_suffix('"')))
    {
        inner.to_owned()
    } else {
        text.replace("\\ ", " ")
    };
    let path = path.strip_prefix("file://").unwrap_or(&path).to_owned();
    if !is_image_path(&path) || !std::path::Path::new(&path).is_absolute() {
        return None;
    }
    if !std::path::Path::new(&path).is_file() || path.contains('"') {
        return None;
    }
    Some(if path.contains(char::is_whitespace) {
        format!("@\"{path}\" ")
    } else {
        format!("@{path} ")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn fuzzy_prefers_file_names_word_starts_and_runs() {
        let all = files(&[
            "crates/smith-tui/src/app.rs",
            "crates/smith-core/src/session.rs",
            "docs/ARCHITECTURE.md",
            "crates/smith-tui/src/ui.rs",
        ]);
        assert_eq!(best("app", &all)[0], "crates/smith-tui/src/app.rs");
        assert_eq!(best("sess", &all)[0], "crates/smith-core/src/session.rs");
        assert_eq!(best("arch", &all)[0], "docs/ARCHITECTURE.md");
        assert_eq!(best("tuiui", &all)[0], "crates/smith-tui/src/ui.rs");
        assert!(best("zzz", &all).is_empty());
        assert_eq!(best("", &all)[0], "docs/ARCHITECTURE.md");
    }

    #[test]
    fn finds_the_mention_at_the_cursor() {
        assert_eq!(
            mention_at("look at @src/ma", 15),
            Some((8, "src/ma".into()))
        );
        assert_eq!(mention_at("@", 1), Some((0, String::new())));
        assert_eq!(mention_at("mail a@b.c", 10), None);
        assert_eq!(mention_at("@a done", 7), None);
    }

    #[test]
    fn lists_mentions_without_punctuation() {
        assert_eq!(
            mentions("compare @src/a.rs, @b.md and @src/a.rs. a@b.c @"),
            ["src/a.rs", "b.md"]
        );
        assert_eq!(
            mentions(r#"see @"/Users/me/Desktop/Screenshot at 10.15.png" and @x.rs"#),
            ["/Users/me/Desktop/Screenshot at 10.15.png", "x.rs"]
        );
    }

    #[test]
    fn dropped_image_paths_become_mentions() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let shot = tmp.path().join("Screen Shot 1.png");
        std::fs::write(&shot, b"x").expect("write");
        let path = shot.display().to_string();
        let quoted = format!("@\"{path}\" ");
        assert_eq!(
            image_mention(&path.replace(' ', "\\ ")).as_deref(),
            Some(quoted.as_str())
        );
        assert_eq!(
            image_mention(&format!("'{path}'")).as_deref(),
            Some(quoted.as_str())
        );
        assert_eq!(
            image_mention(&format!("file://{path}\n")).as_deref(),
            Some(quoted.as_str())
        );
        assert_eq!(image_mention("Screen Shot 1.png"), None, "relative");
        assert_eq!(image_mention(&format!("{path}\nmore")), None);
        let text = tmp.path().join("notes.txt");
        std::fs::write(&text, b"x").expect("write");
        assert_eq!(image_mention(&text.display().to_string()), None);
    }

    #[test]
    fn commands_match_by_prefix_then_fuzzily() {
        let names = |q: &str| {
            commands(q, &[])
                .into_iter()
                .map(|c| c.0)
                .collect::<Vec<_>>()
        };
        assert_eq!(names("").len(), COMMANDS.len());
        assert_eq!(names("")[0], "model");
        assert_eq!(names("m")[..2], ["model", "mode"], "prefix matches first");
        assert_eq!(names("mode"), ["mode", "model"], "the exact name first");
        assert_eq!(names("re")[0], "resume");
        assert_eq!(names("pnl"), ["panel"]);
        assert!(names("zz").is_empty());
        assert_eq!(command_at("/mo", 3), Some("mo".into()));
        assert_eq!(command_at("/model x", 8), None, "past the command's name");
        assert_eq!(command_at("/usr/bin", 8), None, "a path, not a command");
        assert_eq!(command_at("hi /mo", 6), None);
    }
}
