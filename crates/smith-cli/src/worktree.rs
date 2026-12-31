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
//! rewrite; hooks and fsmonitor are off. When smith starts in a worktree, `detect` reads that `.git` file itself
//! (a plain file, not a link) and trusts the git directory it names only if it lies outside the worktrees
//! directory and its repository's own worktrees directory is this one.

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

/// Runs git in `dir` with everything that makes git run programs turned off (see [`crate::hardgit`]); its
/// stdout, or its stderr as the error.
fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let mut cmd = Command::new("git");
    let out = crate::hardgit::env(&mut cmd)
        .args(crate::hardgit::args(dir, args)?)
        .current_dir(dir)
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
        let summary = self.git(&[
            "log",
            "-1",
            "--stat",
            "--no-textconv",
            "--no-ext-diff",
            "--format=%h %s",
        ])?;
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
    let hash = smith_util::sha256_hex(main.to_string_lossy().as_bytes());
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

/// The directory a worktree's `.git` file names, when `.git` is a plain file holding one `gitdir: <path>` line.
/// A symlink, a directory or anything else is refused: the agent can write this file, so it is read here, never
/// by git, and only as far as it is safe to.
fn gitfile_target(dot_git: &Path) -> Option<PathBuf> {
    use std::io::Read;
    let plain = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file());
    if !plain(dot_git) {
        return None;
    }
    let mut text = String::new();
    std::fs::File::open(dot_git)
        .ok()?
        .take(4096)
        .read_to_string(&mut text)
        .ok()?;
    // Swapped for a symlink while it was read: don't trust what was read.
    if !plain(dot_git) {
        return None;
    }
    let target = Path::new(
        text.strip_suffix('\n')
            .unwrap_or(&text)
            .strip_prefix("gitdir: ")?,
    );
    if target.as_os_str().to_string_lossy().contains(['\n', '\r']) || !target.is_absolute() {
        return None;
    }
    Some(target.to_path_buf())
}

/// The worktree `workspace` is in, when it is one smith made (`<state>/worktrees/<repo>-<hash>/<name>`) for the
/// repository its `.git` file leads to: so `/worktree` works in a chat started there.
///
/// The agent can write anything in the worktree, including `.git` and whole fake repositories, so nothing it
/// can write decides. The worktree is the directory two levels under `<state>/worktrees`. Its `.git` file is
/// read here, and the git directory it names must be outside `<state>/worktrees` (so outside every worktree),
/// belong to a repository whose `worktrees_dir` is exactly this worktree's parent (smith made it for that
/// repository), and record this worktree's `.git` as its own. Anything else, or anything unreadable, is not a
/// worktree. git only runs after that, on the verified git directory.
pub(crate) fn detect(workspace: &Path, state: &Path) -> Option<Worktree> {
    let worktrees = dunce::canonicalize(state.join("worktrees")).ok()?;
    let workspace = dunce::canonicalize(workspace).ok()?;
    let mut parts = workspace.strip_prefix(&worktrees).ok()?.components();
    let (repo_dir, name) = (parts.next()?, parts.next()?);
    let path = worktrees.join(repo_dir).join(name);
    let git_dir = dunce::canonicalize(gitfile_target(&path.join(".git"))?).ok()?;
    let worktrees_of_repo = git_dir.parent()?;
    let common = worktrees_of_repo.parent()?;
    if worktrees_of_repo.file_name()? != "worktrees" || common.file_name()? != ".git" {
        return None;
    }
    for dir in [&git_dir, common] {
        if dir.starts_with(&worktrees) || dir.starts_with(&path) {
            return None;
        }
    }
    let main = common.parent()?.to_path_buf();
    if dunce::canonicalize(worktrees_dir(state, &main)).ok()? != path.parent()? {
        return None;
    }
    let back = std::fs::read_to_string(git_dir.join("gitdir")).ok()?;
    if dunce::canonicalize(back.trim()).ok()? != path.join(".git") {
        return None;
    }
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
    let (Some((main_root, _)), Some((wt_root, _))) = (
        smith_config::find_project(main_workspace),
        smith_config::find_project(worktree),
    ) else {
        return;
    };
    let (Ok(main_text), Ok(wt_text)) = (
        smith_config::read_project_file(&main_root),
        smith_config::read_project_file(&wt_root),
    ) else {
        return;
    };
    let sha = smith_util::sha256_hex(wt_text.as_bytes());
    let Ok(mut store) = smith_config::TrustStore::load(&file) else {
        return;
    };
    if smith_util::sha256_hex(main_text.as_bytes()) == sha && store.is_trusted(&main_root, &sha) {
        store.trust(&wt_root, &sha);
        let _ = store.save(&file);
    }
}

/// Forgets the trust [`carry_trust`] gave a worktree that is gone.
pub(crate) fn drop_trust(user_dir: Option<&Path>, worktree: &Worktree) {
    let Some(file) = user_dir.map(|d| d.join(smith_config::TRUST_FILE)) else {
        return;
    };
    // The trusted folder is the one with the config, which can be above the workspace when that is a folder
    // inside the checkout. The worktree may be gone already, so this can't look for the config.
    let Ok(mut store) = smith_config::TrustStore::load(&file) else {
        return;
    };
    let mut revoked = false;
    for dir in worktree
        .workspace
        .ancestors()
        .take_while(|dir| dir.starts_with(&worktree.path))
    {
        revoked |= store.revoke(dir);
    }
    if revoked {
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
        // Git for Windows checks files out with CRLF by default: a worktree's copy would then differ from the file
        // a test wrote here, and with it the hash trust is pinned to.
        run(dir.path(), &["config", "core.autocrlf", "false"]);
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

    #[test]
    fn a_real_worktree_is_detected_from_its_top_and_from_inside() {
        let repo = repo();
        let state = tempfile::tempdir().expect("state");
        let wt = create(repo.path(), state.path(), Some("real")).expect("create");
        std::fs::create_dir(wt.path.join("sub")).expect("mkdir");
        for dir in [wt.path.clone(), wt.path.join("sub")] {
            let found = detect(&dir, state.path()).expect("detected");
            assert_eq!(
                (
                    &found.path,
                    &found.git_dir,
                    &found.main,
                    found.branch.as_str()
                ),
                (&wt.path, &wt.git_dir, &wt.main, "smith/real")
            );
        }
    }

    #[test]
    fn a_forged_git_dir_inside_the_worktree_is_not_a_worktree() {
        let repo = repo();
        let state = tempfile::tempdir().expect("state");
        let wt = create(repo.path(), state.path(), Some("forged")).expect("create");
        // What an agent can write: a fake repository whose worktree entry points back at the worktree's `.git`.
        let fake = wt.path.join("fake").join(".git");
        let entry = fake.join("worktrees").join("x");
        for dir in [&entry, &fake.join("objects"), &fake.join("refs")] {
            std::fs::create_dir_all(dir).expect("mkdir");
        }
        let head = "ref: refs/heads/smith/forged\n";
        std::fs::write(fake.join("HEAD"), head).expect("write");
        std::fs::write(entry.join("HEAD"), head).expect("write");
        std::fs::write(entry.join("commondir"), "../..\n").expect("write");
        std::fs::write(
            entry.join("gitdir"),
            format!("{}\n", wt.path.join(".git").display()),
        )
        .expect("write");
        // Let git read the real objects, so the fake repository is complete enough for it.
        let alternates = fake.join("objects/info");
        std::fs::create_dir_all(&alternates).expect("mkdir");
        std::fs::write(
            alternates.join("alternates"),
            format!("{}\n", wt.main.join(".git/objects").display()),
        )
        .expect("write");
        let heads = fake.join("refs/heads/smith");
        std::fs::create_dir_all(&heads).expect("mkdir");
        let sha = git(&wt.main, &["rev-parse", "HEAD"]).expect("rev-parse");
        std::fs::write(heads.join("forged"), sha).expect("write");
        std::fs::write(
            wt.path.join(".git"),
            format!("gitdir: {}\n", entry.display()),
        )
        .expect("write");
        // The forgery works as far as git goes.
        let shown = git(&wt.path, &["rev-parse", "--absolute-git-dir"]).expect("git accepts it");
        assert_eq!(Path::new(shown.trim()), entry);
        assert!(detect(&wt.path, state.path()).is_none());
        assert!(detect(&wt.path.join("fake"), state.path()).is_none());
    }

    #[test]
    fn a_git_file_that_is_a_symlink_is_not_a_worktree() {
        let repo = repo();
        let state = tempfile::tempdir().expect("state");
        let wt = create(repo.path(), state.path(), Some("linked")).expect("create");
        assert!(detect(&wt.path, state.path()).is_some());
        // A symlink to a real, correct `.git` file elsewhere is still refused.
        let copy = state.path().join("dot-git");
        std::fs::copy(wt.path.join(".git"), &copy).expect("copy");
        std::fs::remove_file(wt.path.join(".git")).expect("remove");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&copy, wt.path.join(".git")).expect("symlink");
        #[cfg(unix)]
        assert!(detect(&wt.path, state.path()).is_none());
        // So is a directory.
        #[cfg(unix)]
        std::fs::remove_file(wt.path.join(".git")).expect("remove");
        std::fs::create_dir(wt.path.join(".git")).expect("mkdir");
        assert!(detect(&wt.path, state.path()).is_none());
    }

    /// Started in a folder of the repository, the config (and so the trust) is the checkout's top.
    #[test]
    fn trust_carried_to_a_worktree_goes_with_it() {
        let repo = repo();
        let state = tempfile::tempdir().expect("state");
        let user = tempfile::tempdir().expect("user");
        let config = repo.path().join(".agent-smith/config.toml");
        std::fs::create_dir_all(repo.path().join("sub")).expect("mkdir");
        std::fs::create_dir_all(config.parent().expect("dir")).expect("mkdir");
        std::fs::write(&config, "approval = \"auto\"\n").expect("write");
        std::fs::write(repo.path().join("sub/b.txt"), "b\n").expect("write");
        run(repo.path(), &["add", "-A"]);
        run(repo.path(), &["commit", "-q", "-m", "config"]);
        let sub = repo.path().join("sub");
        let (root, _) = smith_config::find_project(&sub).expect("project");
        let file = user.path().join(smith_config::TRUST_FILE);
        let sha = smith_util::sha256_hex(&std::fs::read(&config).expect("read"));
        let mut store = smith_config::TrustStore::default();
        store.trust(&root, &sha);
        store.save(&file).expect("save");

        let wt = create(&sub, state.path(), Some("t")).expect("create");
        assert_ne!(wt.workspace, wt.path);
        carry_trust(Some(user.path()), &sub, &wt.workspace);
        let trusted = |root: &Path| {
            smith_config::TrustStore::load(&file)
                .expect("load")
                .is_trusted(root, &sha)
        };
        let (wt_root, _) = smith_config::find_project(&wt.workspace).expect("project");
        assert!(trusted(&wt_root));
        wt.remove(true).expect("remove");
        drop_trust(Some(user.path()), &wt);
        assert!(!trusted(&wt_root));
        assert!(trusted(&root), "the main checkout keeps its own");
    }

    #[test]
    fn a_worktree_stands_for_its_main_checkout() {
        let repo = repo();
        let state = tempfile::tempdir().expect("state");
        std::fs::create_dir_all(repo.path().join("sub/.agent-smith")).expect("mkdir");
        std::fs::write(
            repo.path().join("sub/.agent-smith/config.toml"),
            "version = 1\n",
        )
        .expect("write");
        run(repo.path(), &["add", "-A"]);
        run(repo.path(), &["commit", "-q", "-m", "config"]);
        let canonical = |p: &Path| dunce::canonicalize(p).expect("canonical");
        let main = |cwd: &Path| crate::trust::main_checkout_in(cwd, state.path());

        let top = create(repo.path(), state.path(), Some("top")).expect("create");
        assert_eq!(
            main(&top.workspace).as_deref().map(canonical),
            Some(canonical(repo.path()))
        );
        // A project inside the repository stands for itself, not for the repository.
        let sub = create(&repo.path().join("sub"), state.path(), Some("sub")).expect("create");
        assert_eq!(
            main(&sub.workspace).as_deref().map(canonical),
            Some(canonical(&repo.path().join("sub")))
        );
        assert_eq!(main(repo.path()), None);
        // The agent can rewrite the worktree's `.git` file: it can't claim another project's level that way.
        let other = super::tests::repo();
        std::fs::write(
            top.path.join(".git"),
            format!("gitdir: {}\n", other.path().join(".git").display()),
        )
        .expect("write");
        assert_eq!(main(&top.workspace), None);
    }
}
