//! Git worktrees for chats: `/worktree new` opens a chat whose workspace is a new worktree of the repository, on
//! its own branch, so it can change files while other chats do too.
//!
//! Worktrees go under `<state>/worktrees/<repo>-<hash>/<name>`, outside the workspace (the other chats can't see
//! them, and their sandboxes can't write them) and on branch `smith/<name>`, started from the current commit.
//! The agent in a worktree can't commit: the repository's `.git` is outside its sandbox. The user does, with
//! `/worktree commit`, and merges the branch as they like.
//!
//! git runs here outside the sandbox, as the user. It is pointed at the worktree's git directory as recorded
//! when the worktree was made (`--git-dir`), never at the `.git` file in the worktree, which the agent can
//! rewrite; hooks and fsmonitor are off.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Branches of chat worktrees are `smith/<name>`.
pub(crate) const BRANCH_PREFIX: &str = "smith/";

/// A chat's worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Worktree {
    pub name: String,
    /// The worktree's top directory.
    pub path: PathBuf,
    /// Where the chat works: `path`, or the same subdirectory the main workspace is in.
    pub workspace: PathBuf,
    /// Its git directory (`<repo>/.git/worktrees/<name>`).
    pub git_dir: PathBuf,
    pub branch: String,
    /// The main working tree's top directory.
    pub main: PathBuf,
}

const HARDENED: [&str; 8] = [
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "core.sshCommand=false",
    "-c",
    "protocol.ext.allow=never",
];

/// Runs git in `dir` with hooks and fsmonitor off; its stdout, or its stderr as the error.
fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .args(HARDENED)
        .arg("--no-pager")
        .args(args)
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_EXTERNAL_DIFF")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        Err(format!(
            "git {}: {}",
            args.first().copied().unwrap_or_default(),
            err.trim()
        ))
    }
}

impl Worktree {
    /// git on this worktree, through its recorded git directory.
    fn git(&self, args: &[&str]) -> Result<String, String> {
        let git_dir = format!("--git-dir={}", self.git_dir.display());
        let work_tree = format!("--work-tree={}", self.path.display());
        let mut all = vec![git_dir.as_str(), work_tree.as_str()];
        all.extend_from_slice(args);
        git(&self.path, &all)
    }

    /// The changed files, as `git status --short` lists them.
    pub(crate) fn changes(&self) -> Result<String, String> {
        self.git(&["status", "--short", "--untracked-files=all"])
    }

    /// What `/worktree` says in this chat.
    pub(crate) fn describe(&self) -> String {
        let changes = match self.changes() {
            Ok(c) if c.trim().is_empty() => "no uncommitted changes".to_owned(),
            Ok(c) => format!("uncommitted changes:\n{}", c.trim_end()),
            Err(e) => e,
        };
        format!(
            "this chat works in a git worktree\n  {}\n  branch {}, from {}\n{changes}\n\
             /worktree commit [message] commits everything to {}; merge it from the main checkout (git merge {}); \
             /worktree remove deletes the worktree and closes this chat (the branch stays)",
            self.path.display(),
            self.branch,
            self.main.display(),
            self.branch,
            self.branch,
        )
    }

    /// Commits every change in the worktree to its branch; returns what was committed.
    pub(crate) fn commit(&self, message: &str) -> Result<String, String> {
        if self.changes()?.trim().is_empty() {
            return Ok(format!("nothing to commit on {}", self.branch));
        }
        self.git(&["add", "-A"])?;
        let message = if message.trim().is_empty() {
            format!("Work from the smith chat {}", self.name)
        } else {
            message.trim().to_owned()
        };
        self.git(&["commit", "-q", "--no-verify", "-m", &message])?;
        let summary = self.git(&["log", "-1", "--stat", "--format=%h %s"])?;
        Ok(format!(
            "committed to {}:\n{}\nmerge it from {} with git merge {}",
            self.branch,
            summary.trim_end(),
            self.main.display(),
            self.branch
        ))
    }

    /// Deletes the worktree (refusing while it has uncommitted changes, unless `force`); keeps the branch.
    pub(crate) fn remove(&self, force: bool) -> Result<String, String> {
        if !force && !self.changes()?.trim().is_empty() {
            return Err(format!(
                "the worktree has uncommitted changes: /worktree commit keeps them on {}, /worktree remove --force \
                 throws them away",
                self.branch
            ));
        }
        let path = self.path.to_string_lossy().into_owned();
        let mut args = vec!["worktree", "remove"];
        if force {
            args.push("--force");
        }
        args.push(&path);
        git(&self.main, &args)?;
        Ok(format!(
            "removed the worktree {}; its branch {} stays (git branch -D {} deletes it)",
            self.path.display(),
            self.branch,
            self.branch
        ))
    }
}

/// Where `main`'s chat worktrees go: `<state>/worktrees/<repo name>-<hash of its path>`.
fn worktrees_dir(state: &Path, main: &Path) -> PathBuf {
    let name = main
        .file_name()
        .map(|n| sanitize(&n.to_string_lossy()))
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "repo".into());
    let hash = smith_config::sha256_hex(main.to_string_lossy().as_bytes());
    state
        .join("worktrees")
        .join(format!("{name}-{}", &hash[..8]))
}

/// A name usable as a directory and a branch: lowercase letters, digits and dashes.
fn sanitize(name: &str) -> String {
    let mut out = String::new();
    for c in name.trim().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.trim_end_matches('-').chars().take(40).collect()
}

/// The repository's top directory for `workspace`, and where `workspace` is in it.
fn repository(workspace: &Path) -> Result<(PathBuf, PathBuf), String> {
    let top = git(workspace, &["rev-parse", "--show-toplevel"])
        .map_err(|_| format!("{} isn't in a git repository", workspace.display()))?;
    let top = dunce::canonicalize(top.trim()).map_err(|e| e.to_string())?;
    let workspace = dunce::canonicalize(workspace).map_err(|e| e.to_string())?;
    let inside = workspace
        .strip_prefix(&top)
        .map(Path::to_path_buf)
        .unwrap_or_default();
    Ok((top, inside))
}

/// Makes a worktree of the repository `workspace` is in, on a new branch from its current commit, named after
/// `name` (made unique) or `chat-N`.
pub(crate) fn create(
    workspace: &Path,
    state: &Path,
    name: Option<&str>,
) -> Result<Worktree, String> {
    let (main, inside) = repository(workspace)?;
    git(&main, &["rev-parse", "--verify", "-q", "HEAD"])
        .map_err(|_| "the repository has no commits yet: commit something first".to_owned())?;
    let dir = worktrees_dir(state, &main);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let base = name.map(sanitize).filter(|n| !n.is_empty());
    let taken = |n: &str| {
        dir.join(n).exists()
            || git(
                &main,
                &[
                    "rev-parse",
                    "--verify",
                    "-q",
                    &format!("refs/heads/{BRANCH_PREFIX}{n}"),
                ],
            )
            .is_ok()
    };
    let name = (1..1000)
        .map(|i| match (&base, i) {
            (Some(b), 1) => b.clone(),
            (Some(b), i) => format!("{b}-{i}"),
            (None, i) => format!("chat-{i}"),
        })
        .find(|n| !taken(n))
        .ok_or("no free worktree name")?;
    let path = dir.join(&name);
    let branch = format!("{BRANCH_PREFIX}{name}");
    let path_arg = path.to_string_lossy().into_owned();
    git(
        &main,
        &["worktree", "add", "-q", "-b", &branch, &path_arg, "HEAD"],
    )?;
    let path = dunce::canonicalize(&path).map_err(|e| e.to_string())?;
    let git_dir = git(&path, &["rev-parse", "--absolute-git-dir"])?;
    Ok(Worktree {
        workspace: path.join(&inside),
        git_dir: PathBuf::from(git_dir.trim()),
        name,
        path,
        branch,
        main,
    })
}

/// The worktree `workspace` is in, when it is one of smith's (under `<state>/worktrees`) and its git directory
/// points back to it: so `/worktree` works in a chat started there. The `.git` file can have been rewritten by
/// an agent, so where it leads is checked against what git recorded for the worktree.
pub(crate) fn detect(workspace: &Path, state: &Path) -> Option<Worktree> {
    let state = dunce::canonicalize(state.join("worktrees")).ok()?;
    let workspace = dunce::canonicalize(workspace).ok()?;
    if !workspace.starts_with(&state) {
        return None;
    }
    let path = dunce::canonicalize(
        git(&workspace, &["rev-parse", "--show-toplevel"])
            .ok()?
            .trim(),
    )
    .ok()?;
    let git_dir = PathBuf::from(
        git(&path, &["rev-parse", "--absolute-git-dir"])
            .ok()?
            .trim(),
    );
    let common = dunce::canonicalize(git_dir.parent()?.parent()?).ok()?;
    if git_dir.parent()?.file_name()? != "worktrees" || common.file_name()? != ".git" {
        return None;
    }
    let back = std::fs::read_to_string(git_dir.join("gitdir")).ok()?;
    if dunce::canonicalize(back.trim()).ok()? != path.join(".git") {
        return None;
    }
    let main = common.parent()?.to_path_buf();
    let probe = Worktree {
        name: String::new(),
        path: path.clone(),
        workspace: workspace.clone(),
        git_dir,
        branch: String::new(),
        main,
    };
    let branch = probe.git(&["rev-parse", "--abbrev-ref", "HEAD"]).ok()?;
    let branch = branch.trim().to_owned();
    Some(Worktree {
        name: branch
            .strip_prefix(BRANCH_PREFIX)
            .unwrap_or(&branch)
            .to_owned(),
        branch,
        ..probe
    })
}

/// smith's worktrees of the repository `workspace` is in: path and branch.
pub(crate) fn list(workspace: &Path, state: &Path) -> Vec<(PathBuf, String)> {
    let Ok((main, _)) = repository(workspace) else {
        return Vec::new();
    };
    let Ok(dir) = dunce::canonicalize(worktrees_dir(state, &main)) else {
        return Vec::new();
    };
    let Ok(porcelain) = git(&main, &["worktree", "list", "--porcelain"]) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    let mut path: Option<PathBuf> = None;
    for line in porcelain.lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            path = Some(PathBuf::from(p));
        } else if let Some(b) = line.strip_prefix("branch refs/heads/")
            && let Some(p) = path.take()
            && p.starts_with(&dir)
        {
            found.push((p, b.to_owned()));
        }
    }
    found
}

/// Trusts the worktree's project config when the main workspace's is trusted with the same contents: it is the
/// same file at the same commit.
pub(crate) fn carry_trust(user_dir: Option<&Path>, main_workspace: &Path, worktree: &Path) {
    let Some(file) = user_dir.map(|d| d.join(smith_config::TRUST_FILE)) else {
        return;
    };
    let (Some((main_root, main_file)), Some((wt_root, wt_file))) = (
        smith_config::find_project(main_workspace),
        smith_config::find_project(worktree),
    ) else {
        return;
    };
    let (Ok(main_text), Ok(wt_text)) = (std::fs::read(main_file), std::fs::read(wt_file)) else {
        return;
    };
    let sha = smith_config::sha256_hex(&wt_text);
    let Ok(mut store) = smith_config::TrustStore::load(&file) else {
        return;
    };
    if smith_config::sha256_hex(&main_text) == sha && store.is_trusted(&main_root, &sha) {
        store.trust(&wt_root, &sha);
        let _ = store.save(&file);
    }
}

/// Forgets the trust [`carry_trust`] gave a worktree that is gone.
pub(crate) fn drop_trust(user_dir: Option<&Path>, worktree: &Worktree) {
    let Some(file) = user_dir.map(|d| d.join(smith_config::TRUST_FILE)) else {
        return;
    };
    if let Ok(mut store) = smith_config::TrustStore::load(&file)
        && store.revoke(&worktree.workspace)
    {
        let _ = store.save(&file);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(dir: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@localhost.invalid"])
            .args(args)
            .current_dir(dir)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("git")
            .success();
        assert!(ok, "git {args:?}");
    }

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        run(dir.path(), &["init", "-q"]);
        // Commits need an identity, which CI machines don't have; worktrees share this config.
        run(dir.path(), &["config", "user.name", "t"]);
        run(dir.path(), &["config", "user.email", "t@localhost.invalid"]);
        std::fs::write(dir.path().join("a.txt"), "one\n").expect("write");
        run(dir.path(), &["add", "-A"]);
        run(dir.path(), &["commit", "-q", "-m", "first"]);
        dir
    }

    #[test]
    fn names_become_safe_and_unique() {
        assert_eq!(sanitize("  Fix the Parser! "), "fix-the-parser");
        assert_eq!(sanitize("../../etc"), "etc");
        assert_eq!(sanitize("日本"), "");
        let repo = repo();
        let state = tempfile::tempdir().expect("state");
        let a = create(repo.path(), state.path(), Some("Parser fix")).expect("first");
        let b = create(repo.path(), state.path(), Some("parser fix")).expect("second");
        let c = create(repo.path(), state.path(), None).expect("unnamed");
        assert_eq!(
            (a.branch.as_str(), b.branch.as_str(), c.branch.as_str()),
            ("smith/parser-fix", "smith/parser-fix-2", "smith/chat-1")
        );
        assert!(
            a.path
                .starts_with(dunce::canonicalize(state.path()).expect("canon"))
        );
        assert!(a.path.join("a.txt").is_file());
        let mut listed: Vec<String> = list(repo.path(), state.path())
            .into_iter()
            .map(|(_, b)| b)
            .collect();
        listed.sort();
        assert_eq!(
            listed,
            ["smith/chat-1", "smith/parser-fix", "smith/parser-fix-2"]
        );
    }

    #[test]
    fn work_is_committed_to_the_branch_and_the_worktree_removed() {
        let repo = repo();
        let state = tempfile::tempdir().expect("state");
        let wt = create(repo.path(), state.path(), Some("x")).expect("create");
        assert!(wt.describe().contains("no uncommitted changes"));
        std::fs::write(wt.path.join("a.txt"), "two\n").expect("write");
        std::fs::write(wt.path.join("new.txt"), "new\n").expect("write");
        // A rewritten .git file must not redirect the commit.
        std::fs::write(wt.path.join(".git"), "gitdir: /nonexistent\n").expect("write");
        assert!(wt.remove(false).is_err(), "uncommitted changes are kept");
        let committed = wt.commit("change a").expect("commit");
        assert!(committed.contains("change a"), "{committed}");
        assert_eq!(
            std::fs::read_to_string(repo.path().join("a.txt")).expect("read"),
            "one\n",
            "the main checkout is untouched"
        );
        let shown = git(repo.path(), &["show", "smith/x:a.txt"]).expect("show");
        assert_eq!(shown, "two\n");
        // git checks that a worktree's .git file points back before removing it.
        std::fs::write(
            wt.path.join(".git"),
            format!("gitdir: {}\n", wt.git_dir.display()),
        )
        .expect("write");
        let found = detect(&wt.path, state.path()).expect("detected");
        assert_eq!((found.branch.as_str(), &found.main), ("smith/x", &wt.main));
        assert!(
            detect(repo.path(), state.path()).is_none(),
            "the main checkout isn't one"
        );
        wt.remove(false).expect("remove");
        assert!(!wt.path.exists());
        assert!(git(repo.path(), &["rev-parse", "--verify", "-q", "smith/x"]).is_ok());
    }
}
