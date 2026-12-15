//! `!command`: a command the user types runs in their own shell, in the workspace, like in a terminal. The user
//! typed it, so it isn't approved or sandboxed; its output goes to the model with the next prompt.

use std::collections::VecDeque;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use smith_core::CancellationToken;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

/// Most characters of the output passed to the model; the middle is cut.
const MAX_MODEL_CHARS: usize = 30_000;
/// Maximum bytes kept in memory from the start and from the end of a `!command`'s output (1 MiB each).
const KEEP_BYTES: usize = 1024 * 1024;
const DRAIN: Duration = Duration::from_secs(2);
/// A command still running after this is stopped.
const TIMEOUT: Duration = Duration::from_secs(10 * 60);

#[derive(Default)]
struct Capture {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    omitted: u64,
}

impl Capture {
    fn push(&mut self, mut bytes: &[u8]) {
        let room = KEEP_BYTES.saturating_sub(self.head.len());
        let (h, rest) = bytes.split_at(room.min(bytes.len()));
        self.head.extend_from_slice(h);
        bytes = rest;
        self.tail.extend(bytes);
        if self.tail.len() > KEEP_BYTES {
            let excess = self.tail.len() - KEEP_BYTES;
            self.tail.drain(..excess);
            self.omitted += excess as u64;
        }
    }

    fn text(&self) -> String {
        let mut bytes = self.head.clone();
        if self.omitted > 0 {
            bytes.extend_from_slice(
                format!("\n[… {} bytes of output omitted …]\n", self.omitted).as_bytes(),
            );
        }
        bytes.extend(self.tail.iter());
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

fn spawn_reader(
    mut stream: impl AsyncRead + Unpin + Send + 'static,
    capture: Arc<Mutex<Capture>>,
    live: Option<tokio::sync::mpsc::UnboundedSender<String>>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut buf = vec![0u8; 16 * 1024];
        // Bytes of a character that the next read completes; the live view never shows them half-decoded.
        let mut pending = Vec::new();
        loop {
            match stream.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    capture
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(&buf[..n]);
                    if let Some(tx) = &live {
                        pending.extend_from_slice(&buf[..n]);
                        let text = smith_tools::decode_available(&mut pending);
                        if !text.is_empty() {
                            let _ = tx.send(text);
                        }
                    }
                }
            }
        }
        if let Some(tx) = &live
            && !pending.is_empty()
        {
            let _ = tx.send(String::from_utf8_lossy(&pending).into_owned());
        }
    })
}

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
pub(crate) async fn run(
    command: &str,
    root: &Path,
    cancel: &CancellationToken,
    live: Option<tokio::sync::mpsc::UnboundedSender<String>>,
) -> Ran {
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
    let mut child = match cmd.spawn() {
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
    let capture = Arc::new(Mutex::new(Capture::default()));
    let mut stdout_task = child
        .stdout
        .take()
        .map(|s| spawn_reader(s, capture.clone(), live.clone()));
    let mut stderr_task = child
        .stderr
        .take()
        .map(|s| spawn_reader(s, capture.clone(), live));
    let (status, stopped) = tokio::select! {
        res = child.wait() => match res {
            Ok(status) => (Some(status), None),
            Err(e) => {
                if let Some(pid) = pid {
                    smith_tools::kill_process_tree(pid);
                }
                tokio::join!(drain_reader(stdout_task.take()), drain_reader(stderr_task.take()));
                return Ran { output: format!("couldn't read the output: {e}"), code: None, stopped: None };
            }
        },
        () = cancel.cancelled() => (None, Some("stopped with Ctrl+C")),
        () = tokio::time::sleep(TIMEOUT) => (None, Some("stopped after 10 minutes")),
    };
    if let Some(pid) = pid {
        smith_tools::kill_process_tree(pid);
    }
    if stopped.is_some() {
        let _ = tokio::time::timeout(DRAIN, child.wait()).await;
    }
    tokio::join!(
        drain_reader(stdout_task.take()),
        drain_reader(stderr_task.take())
    );
    let output = capture
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .text();
    Ran {
        output,
        code: status.and_then(|s| s.code()),
        stopped,
    }
}

async fn drain_reader(task: Option<tokio::task::JoinHandle<()>>) {
    if let Some(h) = task {
        let abort = h.abort_handle();
        if tokio::time::timeout(DRAIN, h).await.is_err() {
            abort.abort();
        }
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
        let ran = run(listing, tmp.path(), &CancellationToken::new(), None).await;
        assert_eq!(ran.code, Some(0), "{ran:?}");
        assert!(ran.output.contains("here.txt"));
        assert!(ran.note_for_model(listing).contains("(exit code 0)"));

        let ran = run("exit 3", tmp.path(), &CancellationToken::new(), None).await;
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
        let ran = run("sleep 30", tmp.path(), &cancel, None).await;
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
