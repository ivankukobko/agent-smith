//! Clipboard copying with native OS backends (`pbcopy`, `wl-copy`, `xclip`, `xsel`, `clip.exe`) and OSC 52
//! fallback (used over SSH or when no native clipboard utility is available).

use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine;

/// Largest payload encoded into an OSC 52 sequence (terminals often drop multi-megabyte sequences).
const MAX_OSC52_BYTES: usize = 512 * 1024;
/// Hard timeout for a native clipboard subprocess so a wedged display server never blocks the UI.
const NATIVE_TIMEOUT: Duration = Duration::from_secs(2);

/// Where OSC 52 escape sequences go: stdout in the app, a buffer in tests.
pub type Sink = Arc<dyn Fn(&str) + Send + Sync>;

/// One native clipboard command (`program` and fixed `args`) that reads UTF-8 text from stdin.
#[derive(Debug, Clone, PartialEq, Eq)]
struct NativeCommand {
    program: String,
    args: Vec<String>,
}

impl NativeCommand {
    fn new(program: impl Into<String>, args: &[&str]) -> Self {
        Self {
            program: program.into(),
            args: args.iter().map(|a| (*a).to_owned()).collect(),
        }
    }
}

/// Copies text to the clipboard by trying configured native OS backends in order, falling back to OSC 52.
#[derive(Clone)]
pub struct Clipboard {
    native: Vec<NativeCommand>,
    timeout: Duration,
    tmux: bool,
    osc52: Option<Sink>,
}

impl std::fmt::Debug for Clipboard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Clipboard")
            .field("native", &self.native)
            .field("tmux", &self.tmux)
            .field("osc52", &self.osc52.is_some())
            .finish()
    }
}

impl Clipboard {
    /// An OSC 52-only clipboard writing to `sink` (used by tests to inspect emitted sequences without touching
    /// the host OS clipboard).
    pub fn new(tmux: bool, sink: Sink) -> Self {
        Self {
            native: Vec::new(),
            timeout: NATIVE_TIMEOUT,
            tmux,
            osc52: Some(sink),
        }
    }

    /// Auto-detects the host OS clipboard tools for local sessions and falls back to OSC 52 on stdout (or uses
    /// OSC 52 directly over SSH).
    pub fn to_terminal() -> Self {
        Self::detect(
            current_platform(),
            |k| std::env::var(k).ok(),
            Arc::new(|seq: &str| {
                let mut out = std::io::stdout();
                let _ = out.write_all(seq.as_bytes());
                let _ = out.flush();
            }),
        )
    }

    fn detect(platform: Platform, env: impl Fn(&str) -> Option<String>, osc52: Sink) -> Self {
        let tmux = env("TMUX").is_some_and(|v| !v.is_empty());
        let native = native_commands(platform, &env);
        Self {
            native,
            timeout: NATIVE_TIMEOUT,
            tmux,
            osc52: Some(osc52),
        }
    }

    /// Copies `text` to the clipboard. Blocking when invoking a native command, so run on `spawn_blocking`.
    pub fn copy(&self, text: &str) -> Result<(), String> {
        if text.is_empty() {
            return Err("nothing to copy".into());
        }
        let mut last_error = None;
        for cmd in &self.native {
            match pipe_to_command(&cmd.program, &cmd.args, text.as_bytes(), self.timeout) {
                Ok(()) => return Ok(()),
                Err(e) => last_error = Some(e),
            }
        }
        if let Some(sink) = &self.osc52 {
            return copy_osc52(sink, self.tmux, text);
        }
        Err(last_error.unwrap_or_else(|| "no clipboard backend available".into()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Platform {
    MacOs,
    Windows,
    OtherUnix,
}

fn current_platform() -> Platform {
    if cfg!(target_os = "macos") {
        Platform::MacOs
    } else if cfg!(target_os = "windows") {
        Platform::Windows
    } else {
        Platform::OtherUnix
    }
}

/// Ordered native clipboard tools to try for `platform` and `env`. Over SSH, returns empty so OSC 52 reaches
/// the user's local terminal instead of writing to the remote host's clipboard.
fn native_commands(
    platform: Platform,
    env: &impl Fn(&str) -> Option<String>,
) -> Vec<NativeCommand> {
    let over_ssh = ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"]
        .iter()
        .any(|k| env(k).is_some_and(|v| !v.is_empty()));
    if over_ssh {
        return Vec::new();
    }
    let has = |k: &str| env(k).is_some_and(|v| !v.is_empty());
    match platform {
        Platform::MacOs => vec![NativeCommand::new("/usr/bin/pbcopy", &[])],
        Platform::Windows => vec![NativeCommand::new("clip.exe", &[])],
        Platform::OtherUnix => {
            let mut cmds = Vec::new();
            if has("WAYLAND_DISPLAY") {
                cmds.push(NativeCommand::new("wl-copy", &[]));
            }
            if has("DISPLAY") {
                cmds.push(NativeCommand::new("xclip", &["-selection", "clipboard"]));
                cmds.push(NativeCommand::new("xsel", &["--clipboard", "--input"]));
            }
            if has("WSL_DISTRO_NAME") || has("WSL_INTEROP") {
                cmds.push(NativeCommand::new("clip.exe", &[]));
            }
            cmds
        }
    }
}

/// Pipes `bytes` to `program`'s stdin with null stdout/stderr (so clipboard daemons like `xclip`/`wl-copy`
/// don't hold pipes open) and enforces a hard timeout.
fn pipe_to_command(
    program: &str,
    args: &[String],
    bytes: &[u8],
    timeout: Duration,
) -> Result<(), String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("{program}: {e}"))?;
    // Written from another thread: a tool that never reads its input must not hold the call past the deadline.
    // When the child goes away (exit, or the kill below), the write fails and the thread ends. Its result comes
    // back here, so a tool that exits 0 without reading the text (a broken pipe) is still a failure.
    let write_rx = child.stdin.take().map(|mut stdin| {
        let (write_tx, write_rx) = std::sync::mpsc::channel::<std::io::Result<()>>();
        let bytes = bytes.to_vec();
        std::thread::spawn(move || {
            let result = stdin.write_all(&bytes).and_then(|()| stdin.flush());
            // Dropping `stdin` closes the pipe so the clipboard tool sees EOF and exits.
            drop(stdin);
            let _ = write_tx.send(result);
        });
        write_rx
    });
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => {
                // The writer has seen EOF or a broken pipe by now; wait briefly for its verdict.
                if let Some(Ok(Err(e))) = write_rx
                    .as_ref()
                    .map(|rx| rx.recv_timeout(Duration::from_millis(500)))
                {
                    return Err(format!("{program}: {e}"));
                }
                return Ok(());
            }
            Ok(Some(status)) => return Err(format!("{program} exited with {status}")),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{program} timed out"));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{program}: {e}"));
            }
        }
    }
}

fn copy_osc52(sink: &Sink, tmux: bool, text: &str) -> Result<(), String> {
    if text.len() > MAX_OSC52_BYTES {
        return Err(format!(
            "text is too large for terminal clipboard ({} KB; limit {} KB)",
            text.len().div_ceil(1024),
            MAX_OSC52_BYTES / 1024
        ));
    }
    let encoded = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
    let seq = if tmux {
        format!("\x1bPtmux;\x1b\x1b]52;c;{encoded}\x07\x1b\\")
    } else {
        format!("\x1b]52;c;{encoded}\x07")
    };
    (sink)(&seq);
    Ok(())
}

/// Extracts the last fenced code block from a Markdown reply: `(optional language, code body)`.
pub(crate) fn last_code_block(markdown: &str) -> Option<(String, String)> {
    use pulldown_cmark::{CodeBlockKind, Event, Parser, Tag, TagEnd};
    let mut current: Option<(String, String)> = None;
    let mut last: Option<(String, String)> = None;
    for event in Parser::new(markdown) {
        match event {
            Event::Start(Tag::CodeBlock(kind)) => {
                let lang = match kind {
                    CodeBlockKind::Fenced(info) => {
                        info.split_whitespace().next().unwrap_or("").to_owned()
                    }
                    CodeBlockKind::Indented => String::new(),
                };
                current = Some((lang, String::new()));
            }
            Event::Text(text) => {
                if let Some((_, body)) = &mut current {
                    body.push_str(&text);
                }
            }
            Event::End(TagEnd::CodeBlock) => {
                if let Some((lang, mut body)) = current.take() {
                    if body.ends_with('\n') {
                        body.pop();
                    }
                    last = Some((lang, body));
                }
            }
            _ => {}
        }
    }
    if let Some((lang, mut body)) = current {
        if body.ends_with('\n') {
            body.pop();
        }
        last = Some((lang, body));
    }
    last
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect();
        move |k: &str| {
            pairs
                .iter()
                .find(|(key, _)| key == k)
                .map(|(_, v)| v.clone())
        }
    }

    #[test]
    fn encodes_osc52_and_tmux_passthrough() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let sink = {
            let log = log.clone();
            Arc::new(move |s: &str| log.lock().expect("lock").push(s.to_owned()))
        };
        let plain = Clipboard::new(false, sink.clone());
        plain.copy("hello").expect("copy");
        let tmux = Clipboard::new(true, sink);
        tmux.copy("hello").expect("copy");
        assert_eq!(
            *log.lock().expect("lock"),
            [
                "\x1b]52;c;aGVsbG8=\x07",
                "\x1bPtmux;\x1b\x1b]52;c;aGVsbG8=\x07\x1b\\"
            ]
        );
        assert!(plain.copy("").is_err());
    }

    #[test]
    fn selects_native_backends_by_platform_and_skips_over_ssh() {
        let progs = |p, env: &[(&str, &str)]| -> Vec<String> {
            native_commands(p, &env_of(env))
                .into_iter()
                .map(|c| c.program)
                .collect()
        };
        assert_eq!(progs(Platform::MacOs, &[]), ["/usr/bin/pbcopy"]);
        assert!(progs(Platform::MacOs, &[("SSH_CONNECTION", "1.2.3.4 22")]).is_empty());
        assert_eq!(
            progs(Platform::OtherUnix, &[("WAYLAND_DISPLAY", "wayland-0")]),
            ["wl-copy"]
        );
        assert_eq!(
            progs(Platform::OtherUnix, &[("DISPLAY", ":0")]),
            ["xclip", "xsel"]
        );
        assert_eq!(
            progs(Platform::OtherUnix, &[("WSL_DISTRO_NAME", "Ubuntu")]),
            ["clip.exe"]
        );
        assert_eq!(progs(Platform::Windows, &[]), ["clip.exe"]);
    }

    #[cfg(unix)]
    #[test]
    fn native_backend_pipes_stdin_and_falls_back_on_failure_or_timeout() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let out_file = tmp.path().join("clip.txt");
        let log = Arc::new(Mutex::new(Vec::new()));
        let sink = {
            let log = log.clone();
            Arc::new(move |s: &str| log.lock().expect("lock").push(s.to_owned()))
        };

        // First backend missing, second writes stdin to a temp file: succeeds without touching OSC 52.
        let cb = Clipboard {
            native: vec![
                NativeCommand::new("/nonexistent/clipboard-tool", &[]),
                NativeCommand::new("sh", &["-c", &format!("cat > '{}'", out_file.display())]),
            ],
            timeout: NATIVE_TIMEOUT,
            tmux: false,
            osc52: Some(sink.clone()),
        };
        cb.copy("copied via native\nline 2").expect("native copy");
        assert_eq!(
            std::fs::read_to_string(&out_file).expect("read"),
            "copied via native\nline 2"
        );
        assert!(
            log.lock().expect("lock").is_empty(),
            "OSC 52 not emitted when native succeeds"
        );

        // Hanging native command times out and falls back to OSC 52 cleanly.
        let slow = Clipboard {
            native: vec![NativeCommand::new("sleep", &["10"])],
            timeout: Duration::from_millis(50),
            tmux: false,
            osc52: Some(sink),
        };
        slow.copy("fallback").expect("fallback copy");
        assert_eq!(*log.lock().expect("lock"), ["\x1b]52;c;ZmFsbGJhY2s=\x07"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_native_tool_that_never_reads_stdin_cannot_hold_the_copy_past_its_timeout() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let sink = {
            let log = log.clone();
            Arc::new(move |s: &str| log.lock().expect("lock").push(s.to_owned()))
        };
        // Bigger than a pipe buffer, so writing it would block on a tool that never reads it.
        let text = "y".repeat(200 * 1024);
        let stuck = Clipboard {
            native: vec![NativeCommand::new("sleep", &["5"])],
            timeout: Duration::from_millis(100),
            tmux: false,
            osc52: Some(sink),
        };
        let started = Instant::now();
        stuck.copy(&text).expect("falls back to OSC 52");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "copy waited {:?} for a tool that never reads",
            started.elapsed()
        );
        assert_eq!(log.lock().expect("lock").len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_tool_that_exits_without_reading_the_text_is_a_failed_copy() {
        // `true` exits 0 at once; the unread text must not count as copied.
        let text = vec![b'y'; 200 * 1024];
        assert!(
            pipe_to_command("true", &[], &text, Duration::from_secs(2)).is_err(),
            "a tool that never read the text reported success"
        );
    }

    #[test]
    fn finds_the_last_fenced_code_block() {
        let md = "First:\n```sh\necho 1\n```\nSecond:\n```rust\nfn main() {}\n```\nDone.";
        assert_eq!(
            last_code_block(md),
            Some(("rust".into(), "fn main() {}".into()))
        );
        assert_eq!(last_code_block("plain text"), None);
    }
}
