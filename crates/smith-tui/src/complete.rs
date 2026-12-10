//! `@file` completion: fuzzy matching of workspace paths.

/// Matches shown at most.
pub const MAX_MATCHES: usize = 8;

/// The completion popup: the `@` being completed and the paths that match it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Completion {
    /// Char index of the `@` in the input.
    pub start: usize,
    pub query: String,
    pub matches: Vec<String>,
    pub selected: usize,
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

/// The paths `@mentioned` in `text`, in order, without trailing punctuation.
pub fn mentions(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        let Some(path) = word.strip_prefix('@') else {
            continue;
        };
        let path = path.trim_end_matches([',', '.', ';', ':', ')', '?', '!', '"', '\'']);
        if !path.is_empty() && !out.iter().any(|p| p == path) {
            out.push(path.to_owned());
        }
    }
    out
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
    }
}
