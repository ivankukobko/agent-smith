//! `/diff`: the workspace's changes, from git. A repository's own config can make git run programs (external
//! diff drivers, textconv filters, fsmonitor), so those are turned off here: this runs outside the sandbox.

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use smith_policy::PathGuard;
use smith_sandbox::Sandbox;

/// Untracked files shown in full, at most; larger ones are only listed.
const MAX_UNTRACKED: usize = 20;
const MAX_UNTRACKED_BYTES: u64 = 64 * 1024;
/// Maximum stdout read from a single `git` invocation (4 MiB).
const MAX_GIT_STDOUT: u64 = 4 * 1024 * 1024;
const MAX_GIT_STDERR: u64 = 8 * 1024;
const GIT_TIMEOUT: Duration = Duration::from_secs(15);

fn git(root: &Path, args: &[&str], sandbox: Option<&Sandbox>) -> Result<String, String> {
    let mut full_args: Vec<OsString> = [
        "-c",
        "core.fsmonitor=false",
        "-c",
        "diff.external=",
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "core.sshCommand=false",
        "-c",
        "protocol.ext.allow=never",
        "--no-pager",
    ]
    .into_iter()
    .map(OsString::from)
    .collect();
    full_args.extend(args.iter().map(OsString::from));

    let (program, cmd_args) = match sandbox {
        Some(sb) => sb.wrap(Path::new("git"), &full_args),
        None => (PathBuf::from("git"), full_args),
    };

    let mut child = Command::new(program)
        .args(cmd_args)
        .current_dir(root)
        .env_remove("GIT_EXTERNAL_DIFF")
        .env_remove("GIT_SSH")
        .env_remove("GIT_SSH_COMMAND")
        .env_remove("GIT_EXEC_PATH")
        .env_remove("GIT_PAGER")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run git: {e}"))?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let out_thread = std::thread::spawn(move || -> Vec<u8> {
        let mut buf = Vec::new();
        if let Some(pipe) = stdout_pipe {
            let _ = pipe.take(MAX_GIT_STDOUT).read_to_end(&mut buf);
        }
        buf
    });
    let err_thread = std::thread::spawn(move || -> Vec<u8> {
        let mut buf = Vec::new();
        if let Some(pipe) = stderr_pipe {
            let _ = pipe.take(MAX_GIT_STDERR).read_to_end(&mut buf);
        }
        buf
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

    let stdout = out_thread.join().unwrap_or_default();
    let stderr = err_thread.join().unwrap_or_default();
    if !status.success() {
        let err = String::from_utf8_lossy(&stderr);
        return Err(err.lines().next().unwrap_or("git failed").to_owned());
    }
    Ok(String::from_utf8_lossy(&stdout).into_owned())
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
    for (i, file) in files.iter().enumerate() {
        let path = root.join(file);
        if guard.is_some_and(|g| g.is_read_denied(&path)) {
            out.push_str(&format!("+++ b/{file} (untracked; read-denied)\n"));
            continue;
        }
        // Check symlink_metadata (not metadata) so untracked symlinks can never pull in files outside the repo.
        let regular_small = std::fs::symlink_metadata(&path)
            .is_ok_and(|m| m.file_type().is_file() && m.len() <= MAX_UNTRACKED_BYTES);
        let text = if i < MAX_UNTRACKED && regular_small {
            std::fs::File::open(&path).ok().and_then(|f| {
                let mut bytes = Vec::new();
                f.take(MAX_UNTRACKED_BYTES + 1)
                    .read_to_end(&mut bytes)
                    .ok()?;
                (bytes.len() as u64 <= MAX_UNTRACKED_BYTES)
                    .then(|| String::from_utf8(bytes).ok())
                    .flatten()
            })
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
}
