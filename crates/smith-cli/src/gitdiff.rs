//! `/diff`: the workspace's changes, from git. A repository's own config can make git run programs (external
//! diff drivers, textconv and clean filters, fsmonitor), so those are turned off here ([`crate::hardgit`]): this
//! can run outside the sandbox.

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use smith_policy::PathGuard;
use smith_sandbox::Sandbox;
use smith_util::nofollow;

/// Untracked files shown in full, at most; larger ones are only listed.
const MAX_UNTRACKED: usize = 20;
const MAX_UNTRACKED_BYTES: u64 = 64 * 1024;
/// Maximum stdout read from a single `git` invocation (4 MiB).
const MAX_GIT_STDOUT: u64 = 4 * 1024 * 1024;
const MAX_GIT_STDERR: u64 = 8 * 1024;
const GIT_TIMEOUT: Duration = Duration::from_secs(15);

fn git(root: &Path, args: &[&str], sandbox: Option<&Sandbox>) -> Result<String, String> {
    let full_args: Vec<OsString> = crate::hardgit::args(root, args)?;

    let (program, cmd_args) = match sandbox {
        Some(sb) => sb.wrap(Path::new("git"), &full_args),
        None => (PathBuf::from("git"), full_args),
    };

    let mut cmd = Command::new(program);
    let mut child = crate::hardgit::env(&mut cmd)
        .args(cmd_args)
        .current_dir(root)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run git: {e}"))?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let out_thread = std::thread::spawn(move || {
        stdout_pipe
            .map(|p| read_capped(p, MAX_GIT_STDOUT))
            .unwrap_or_default()
    });
    let err_thread = std::thread::spawn(move || {
        stderr_pipe
            .map(|p| read_capped(p, MAX_GIT_STDERR))
            .unwrap_or_default()
    });

    let deadline = Instant::now() + GIT_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = out_thread.join();
                    let _ = err_thread.join();
                    return Err(format!("git timed out after {}s", GIT_TIMEOUT.as_secs()));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = out_thread.join();
                let _ = err_thread.join();
                return Err(format!("waiting for git: {e}"));
            }
        }
    };

    let (stdout, cut) = out_thread.join().unwrap_or_default();
    let (stderr, _) = err_thread.join().unwrap_or_default();
    if !status.success() {
        let err = String::from_utf8_lossy(&stderr);
        return Err(err.lines().next().unwrap_or("git failed").to_owned());
    }
    let mut text = String::from_utf8_lossy(&stdout).into_owned();
    if cut > 0 {
        text.push_str(&format!(
            "\n[… {cut} more bytes of git output left out: over {} MiB]\n",
            MAX_GIT_STDOUT / (1024 * 1024)
        ));
    }
    Ok(text)
}

/// Up to `cap` bytes of `pipe`, and how many more there were. Reads to the end either way: a pipe that stops
/// being read fills up and leaves git waiting forever (which looked like a timeout).
fn read_capped(pipe: impl Read, cap: u64) -> (Vec<u8>, u64) {
    let mut pipe = std::io::BufReader::new(pipe);
    let mut buf = Vec::new();
    let _ = (&mut pipe).take(cap).read_to_end(&mut buf);
    let rest = std::io::copy(&mut pipe, &mut std::io::sink()).unwrap_or(0);
    (buf, rest)
}

/// Tracked changes against `HEAD` (staged or not), then untracked files as additions.
pub(crate) fn workspace_diff(
    root: &Path,
    guard: Option<&PathGuard>,
    sandbox: Option<&Sandbox>,
) -> Result<String, String> {
    if git(root, &["rev-parse", "--is-inside-work-tree"], sandbox).is_err() {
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
    let mut out = match git(root, &[&flags[..], &["HEAD"]].concat(), sandbox) {
        Ok(diff) => diff,
        // No commits yet: everything staged or not is new.
        Err(_) => git(root, &flags, sandbox)?,
    };
    let untracked = git(
        root,
        &["ls-files", "--others", "--exclude-standard", "-z"],
        sandbox,
    )?;
    let files: Vec<&str> = untracked.split('\0').filter(|f| !f.is_empty()).collect();
    let dir = nofollow::open_root(root).ok();
    for (i, file) in files.iter().enumerate() {
        let path = root.join(file);
        if guard.is_some_and(|g| g.is_read_denied(&path)) {
            out.push_str(&format!("+++ b/{file} (untracked; read-denied)\n"));
            continue;
        }
        // Without following links, so an untracked symlink (or a file or folder swapped for one meanwhile) can
        // never pull in files outside the repo.
        let text = dir
            .as_ref()
            .filter(|_| i < MAX_UNTRACKED)
            .and_then(|dir| nofollow::read(dir, Path::new(file), MAX_UNTRACKED_BYTES).ok())
            .and_then(|bytes| String::from_utf8(bytes).ok());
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
    fn output_past_the_cap_is_drained_and_counted() {
        let (kept, rest) = read_capped(&[7u8; 10_000][..], 4096);
        assert_eq!((kept.len(), rest), (4096, 10_000 - 4096));
        let (kept, rest) = read_capped(&b"small"[..], 4096);
        assert_eq!((kept.as_slice(), rest), (&b"small"[..], 0));
    }

    #[test]
    fn shows_tracked_and_untracked_changes() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        assert!(
            workspace_diff(root, None, None).is_err_and(|e| e.contains("isn't a git repository"))
        );
        run(root, &["init", "-q"]);
        std::fs::write(root.join("a.txt"), "one\n").expect("write");
        run(root, &["add", "a.txt"]);
        run(root, &["commit", "-q", "-m", "first"]);
        std::fs::write(root.join("a.txt"), "two\n").expect("write");
        std::fs::write(root.join("new.txt"), "hello\n").expect("write");
        let diff = workspace_diff(root, None, None).expect("diff");
        assert!(diff.contains("-one\n+two\n"), "{diff}");
        assert!(
            diff.contains("+++ b/new.txt\n") && diff.contains("+hello"),
            "{diff}"
        );
    }

    #[test]
    fn a_diff_over_the_cap_is_cut_short_not_timed_out() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        run(root, &["init", "-q"]);
        std::fs::write(root.join("big.txt"), "").expect("write");
        run(root, &["add", "big.txt"]);
        run(root, &["commit", "-q", "-m", "empty"]);
        let line = "x".repeat(99) + "\n";
        std::fs::write(root.join("big.txt"), line.repeat(60_000)).expect("write");
        let started = Instant::now();
        let diff = workspace_diff(root, None, None).expect("diff");
        assert!(
            started.elapsed() < GIT_TIMEOUT,
            "took {:?}",
            started.elapsed()
        );
        assert!(
            diff.contains("more bytes of git output left out"),
            "{}",
            &diff[diff.len() - 200..]
        );
    }

    /// git lists what is in a folder; by the time it is read, the folder can be a link to another one.
    #[cfg(unix)]
    #[test]
    fn untracked_links_are_listed_but_not_read() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("repo");
        std::fs::create_dir(&root).expect("mkdir");
        run(&root, &["init", "-q"]);
        std::fs::write(tmp.path().join("key"), "hunter2\n").expect("write");
        std::os::unix::fs::symlink(tmp.path().join("key"), root.join("link")).expect("link");
        let diff = workspace_diff(&root, None, None).expect("diff");
        assert!(
            diff.contains("+++ b/link (untracked; not shown)") && !diff.contains("hunter2"),
            "{diff}"
        );
    }
}
