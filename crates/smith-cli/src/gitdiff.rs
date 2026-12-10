//! `/diff`: the workspace's changes, from git. A repository's own config can make git run programs (external
//! diff drivers, textconv filters, fsmonitor), so those are turned off here: this runs outside the sandbox.

use std::path::Path;
use std::process::{Command, Stdio};

/// Untracked files shown in full, at most; larger ones are only listed.
const MAX_UNTRACKED: usize = 20;
const MAX_UNTRACKED_BYTES: u64 = 64 * 1024;

fn git(root: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "diff.external=",
            "--no-pager",
        ])
        .args(args)
        .current_dir(root)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        return Err(err.lines().next().unwrap_or("git failed").to_owned());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Tracked changes against `HEAD` (staged or not), then untracked files as additions.
pub(crate) fn workspace_diff(root: &Path) -> Result<String, String> {
    if git(root, &["rev-parse", "--is-inside-work-tree"]).is_err() {
        return Err(format!(
            "{} isn't a git repository; /diff needs git",
            root.display()
        ));
    }
    let flags = [
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--relative",
    ];
    let mut out = match git(root, &[&flags[..], &["HEAD"]].concat()) {
        Ok(diff) => diff,
        // No commits yet: everything staged or not is new.
        Err(_) => git(root, &flags)?,
    };
    let untracked = git(root, &["ls-files", "--others", "--exclude-standard", "-z"])?;
    let files: Vec<&str> = untracked.split('\0').filter(|f| !f.is_empty()).collect();
    for (i, file) in files.iter().enumerate() {
        let path = root.join(file);
        let small =
            std::fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= MAX_UNTRACKED_BYTES);
        let text = if i < MAX_UNTRACKED && small {
            std::fs::read(&path)
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
        } else {
            None
        };
        match text {
            Some(text) => out.push_str(&smith_tools::unified_diff(file, "", &text)),
            None => out.push_str(&format!("+++ b/{file} (untracked; not shown)\n")),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(root: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .args(args)
            .current_dir(root)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .output()
            .expect("git")
            .status
            .success();
        assert!(ok, "git {args:?}");
    }

    #[test]
    fn shows_tracked_and_untracked_changes() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        assert!(workspace_diff(root).is_err_and(|e| e.contains("isn't a git repository")));
        run(root, &["init", "-q"]);
        std::fs::write(root.join("a.txt"), "one\n").expect("write");
        run(root, &["add", "a.txt"]);
        run(root, &["commit", "-q", "-m", "first"]);
        std::fs::write(root.join("a.txt"), "two\n").expect("write");
        std::fs::write(root.join("new.txt"), "hello\n").expect("write");
        let diff = workspace_diff(root).expect("diff");
        assert!(diff.contains("-one\n+two\n"), "{diff}");
        assert!(
            diff.contains("+++ b/new.txt\n") && diff.contains("+hello"),
            "{diff}"
        );
    }
}
