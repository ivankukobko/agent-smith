//! Unified diffs of file changes, to show before and after an edit.

/// Most lines of a diff kept; the rest is summarized, so a rewrite of a large file can't flood a frontend.
const MAX_DIFF_LINES: usize = 400;

/// A unified diff of `path` from `old` to `new` (3 lines of context), with `--- a/path` / `+++ b/path` headers.
/// Empty when nothing changes.
pub fn unified_diff(path: &str, old: &str, new: &str) -> String {
    if old == new {
        return String::new();
    }
    let diff = similar::TextDiff::from_lines(old, new);
    let text = diff
        .unified_diff()
        .context_radius(3)
        .header(&format!("a/{path}"), &format!("b/{path}"))
        .to_string();
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() <= MAX_DIFF_LINES {
        return text;
    }
    let mut cut = lines[..MAX_DIFF_LINES].join("\n");
    cut.push_str(&format!(
        "\n… {} more diff lines\n",
        lines.len() - MAX_DIFF_LINES
    ));
    cut
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_changed_lines_with_context() {
        let d = unified_diff("src/a.rs", "one\ntwo\nthree\n", "one\n2\nthree\n");
        assert!(
            d.starts_with("--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1,3 +1,3 @@\n"),
            "{d}"
        );
        assert!(d.contains("\n-two\n+2\n"), "{d}");
        assert_eq!(unified_diff("a", "same\n", "same\n"), "");
        let created = unified_diff("new.txt", "", "hello\n");
        assert!(created.contains("+hello"), "{created}");
    }

    #[test]
    fn long_diffs_are_cut() {
        let new: String = (0..1000).map(|i| format!("{i}\n")).collect();
        let d = unified_diff("big", "", &new);
        assert_eq!(d.lines().count(), MAX_DIFF_LINES + 1);
        assert!(d.ends_with("more diff lines\n"), "{}", &d[d.len() - 40..]);
    }
}
