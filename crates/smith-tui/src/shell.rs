//! `!command`: a command the user types runs in their own shell, in the workspace, like in a terminal. The user
//! typed it, so it isn't approved or sandboxed; its output goes to the model with the next prompt.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use smith_core::CancellationToken;
use tokio::process::Command;

/// Most characters of the output passed to the model; the middle is cut.
const MAX_MODEL_CHARS: usize = 30_000;
/// A command still running after this is stopped.
const TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// How a command ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Ran {
    /// Standard output, then standard error.
    pub output: String,
    /// The exit code; `None` when it was stopped or killed by a signal.
    pub code: Option<i32>,
    /// Why it was stopped, if it was.
    pub stopped: Option<&'static str>,
}

impl Ran {
    pub fn failed(&self) -> bool {
        self.code != Some(0)
    }

    /// What the model is told: the command, how it ended, and its output (cut in the middle when long).
    pub fn note_for_model(&self, command: &str) -> String {
        let ended = match (self.stopped, self.code) {
            (Some(why), _) => why.to_owned(),
            (None, Some(code)) => format!("exit code {code}"),
            (None, None) => "killed by a signal".to_owned(),
        };
        format!(
            "I ran this command in the workspace myself ({ended}):\n$ {command}\n```\n{}\n```",
            middle_cut(self.output.trim_end(), MAX_MODEL_CHARS)
        )
    }
}

/// Runs `command` with the platform shell in `root`, with the user's environment and no input.
pub(crate) async fn run(command: &str, root: &Path, cancel: &CancellationToken) -> Ran {
    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.arg("/C").arg(command);
        c
    } else {
        let mut c = Command::new("sh");
        c.arg("-c").arg(command);
        c
    };
    cmd.current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    let child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            return Ran {
                output: format!("couldn't start the shell: {e}"),
                code: None,
                stopped: Some("not started"),
            };
        }
    };
    let pid = child.id();
    let stop = |why| {
        if let Some(pid) = pid {
            smith_tools::kill_process_tree(pid);
        }
        Ran {
            output: String::new(),
            code: None,
            stopped: Some(why),
        }
    };
    tokio::select! {
        out = child.wait_with_output() => match out {
            Ok(out) => {
                let mut output = String::from_utf8_lossy(&out.stdout).into_owned();
                output.push_str(&String::from_utf8_lossy(&out.stderr));
                Ran { output, code: out.status.code(), stopped: None }
            }
            Err(e) => Ran { output: format!("couldn't read the output: {e}"), code: None, stopped: None },
        },
        () = cancel.cancelled() => stop("stopped with Ctrl+C"),
        () = tokio::time::sleep(TIMEOUT) => stop("stopped after 10 minutes"),
    }
}

/// `text` with its middle replaced by a marker when it's longer than `max` chars.
fn middle_cut(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_owned();
    }
    let half = max / 2;
    let head: String = text.chars().take(half).collect();
    let tail: String = text.chars().skip(count - half).collect();
    format!("{head}\n[… {} characters cut …]\n{tail}", count - 2 * half)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn runs_in_the_workspace_and_reports_how_it_ended() {
        let tmp = tempfile::tempdir().expect("tempdir");
        std::fs::write(tmp.path().join("here.txt"), "x").expect("write");
        let listing = if cfg!(windows) { "dir /b" } else { "ls" };
        let ran = run(listing, tmp.path(), &CancellationToken::new()).await;
        assert_eq!(ran.code, Some(0), "{ran:?}");
        assert!(ran.output.contains("here.txt"));
        assert!(ran.note_for_model(listing).contains("(exit code 0)"));

        let ran = run("exit 3", tmp.path(), &CancellationToken::new()).await;
        assert_eq!(ran.code, Some(3));
        assert!(ran.failed());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancelling_stops_it() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let cancel = CancellationToken::new();
        let stopper = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            stopper.cancel();
        });
        let ran = run("sleep 30", tmp.path(), &cancel).await;
        assert_eq!(ran.stopped, Some("stopped with Ctrl+C"));
    }

    #[test]
    fn long_output_is_cut_in_the_middle() {
        let text = "a".repeat(10) + &"b".repeat(10);
        let cut = middle_cut(&text, 8);
        assert!(
            cut.starts_with("aaaa\n[… 12 characters cut …]\nbbbb"),
            "{cut}"
        );
        assert_eq!(middle_cut("short", 8), "short");
    }
}
