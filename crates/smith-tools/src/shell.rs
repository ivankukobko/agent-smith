//! `shell`: runs a command line in the workspace.
//!
//! The child gets a short allowlist of environment variables (never the provider keys), a closed stdin, and
//! variables that keep tools from waiting for input (`CI=1`, `GIT_EDITOR=true`, `PAGER=cat`, …). On Unix it runs in
//! its own process group, which is killed on timeout, on cancellation and once the command exits (so background
//! processes don't outlive it). Output is merged in arrival order and bounded in memory.
//!
//! What the command may *do* is up to the policy (which asks, using the parsed command line) and, from slice 3,
//! the OS sandbox.

use std::collections::VecDeque;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::BoxFuture;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;
use smith_policy::{
    Action, ShellSyntax, ToolKind, expand_tilde, normalize_program_name, parse_command_line_with,
};
use smith_sandbox::Sandbox;
use smith_util::lock;
use tokio::io::{AsyncRead, AsyncReadExt};

use crate::editor::{Editor, TerminalCommand};
use crate::{
    Activity, CallSummary, Tool, ToolError, ToolResult, Workspace, clip_line, parse_args,
    schema_of, str_arg,
};

/// Default and largest per-command timeout. The session's `tool_timeout_secs` applies on top.
const DEFAULT_TIMEOUT_SECS: u64 = 120;
const MAX_TIMEOUT_SECS: u64 = 600;
/// Output kept in memory: this much from the start and this much from the end.
const KEEP_BYTES: usize = 512 * 1024;
/// How long to wait for output pipes after the command is gone.
const DRAIN: Duration = Duration::from_secs(2);

/// Environment variables passed through to commands, plus any `LC_*`.
const PASSED_ENV: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "LANG",
    "LANGUAGE",
    "TZ",
    "TMPDIR",
    "TEMP",
    "TMP",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "RUSTUP_TOOLCHAIN",
    "GOPATH",
    "GOROOT",
    "GOCACHE",
    "GOMODCACHE",
    "JAVA_HOME",
    "NVM_DIR",
    "PYENV_ROOT",
    "VIRTUAL_ENV",
    "CONDA_PREFIX",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "no_proxy",
    // Windows
    "SystemRoot",
    "SYSTEMROOT",
    "windir",
    "ComSpec",
    "PATHEXT",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "ProgramData",
    "ProgramFiles",
    "ProgramFiles(x86)",
    "HOMEDRIVE",
    "HOMEPATH",
    "NUMBER_OF_PROCESSORS",
    "PROCESSOR_ARCHITECTURE",
    "OS",
];

/// Set for every command, so tools never wait for a person.
const FIXED_ENV: &[(&str, &str)] = &[
    ("CI", "1"),
    ("TERM", "dumb"),
    ("NO_COLOR", "1"),
    ("PAGER", "cat"),
    ("GIT_PAGER", "cat"),
    ("GIT_EDITOR", "true"),
    ("EDITOR", "true"),
    ("VISUAL", "true"),
    ("GIT_TERMINAL_PROMPT", "0"),
    ("GIT_ASKPASS", "true"),
    ("SSH_ASKPASS", "true"),
    ("DEBIAN_FRONTEND", "noninteractive"),
    ("PIP_NO_INPUT", "1"),
    ("AGENT_SMITH", "1"),
];

/// Programs whose path arguments are treated as written, so `write_deny` applies to them.
const MUTATORS: &[&str] = &[
    "rm", "rmdir", "mv", "cp", "ln", "touch", "chmod", "chown", "truncate", "tee", "install",
    "mkdir", "sed", "perl", "patch", "unzip", "tar",
];

/// The environment for a command, given the current one: the allowlisted variables, then the fixed ones.
pub fn command_env(vars: impl Iterator<Item = (String, String)>) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = vars
        .filter(|(k, _)| {
            if cfg!(windows) {
                PASSED_ENV.iter().any(|p| p.eq_ignore_ascii_case(k))
                    || k.get(..3).is_some_and(|p| p.eq_ignore_ascii_case("LC_"))
            } else {
                PASSED_ENV.contains(&k.as_str()) || k.starts_with("LC_")
            }
        })
        .collect();
    env.extend(
        FIXED_ENV
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned())),
    );
    env
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ShellArgs {
    /// The command line. Runs with `bash -c` (or `sh -c`) on Unix and `cmd /C` on Windows, in a clean
    /// environment with no terminal and no input: don't start interactive programs, pagers or servers that
    /// never exit.
    command: String,
    /// Directory to run in, relative to the workspace root. Default: the root.
    cwd: Option<String>,
    /// Seconds before the command and everything it started is stopped. Default 120, at most 600.
    timeout_secs: Option<u64>,
    /// Run outside the OS sandbox, with the user's full permissions (files, network). Only when the sandbox is
    /// what stops a command the user needs (`git init` is denied, a command needs the network). The user is
    /// always asked first and sees `justification`.
    outside_sandbox: Option<bool>,
    /// Why the command must run outside the sandbox, for the user. Required with `outside_sandbox`.
    #[allow(dead_code)] // `action` reads it, for the policy and the user.
    justification: Option<String>,
}

/// Longest justification passed on to the user.
const MAX_JUSTIFICATION_CHARS: usize = 500;

/// The description's addition when commands may ask to run outside the sandbox.
const ESCALATION_NOTE: &str = " Commands run in a sandbox: they can write only in the workspace and temp \
     directories, not `.git/hooks` or `.git/config`, and have no network. If the sandbox stops something the user \
     needs, call again with outside_sandbox: true and a justification; the user is always asked.";

/// Runs command lines, inside `sandbox` when there is one.
#[derive(Debug)]
pub struct Shell {
    program: PathBuf,
    flag: &'static str,
    sandbox: Option<Arc<Sandbox>>,
    /// Whether a call may ask to run outside the sandbox (`outside_sandbox`). Only with a sandbox.
    escalation: bool,
    description: String,
}

impl Shell {
    /// bash if it's installed in a usual place, else `/bin/sh`; `cmd.exe` on Windows.
    pub fn detect(sandbox: Option<Arc<Sandbox>>) -> Self {
        let description = DESCRIPTION.to_owned();
        if cfg!(windows) {
            return Self {
                program: PathBuf::from("cmd.exe"),
                flag: "/C",
                sandbox,
                escalation: false,
                description,
            };
        }
        let program = [
            "/bin/bash",
            "/usr/bin/bash",
            "/usr/local/bin/bash",
            "/opt/homebrew/bin/bash",
        ]
        .into_iter()
        .map(PathBuf::from)
        .find(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("/bin/sh"));
        Self {
            program,
            flag: "-c",
            sandbox,
            escalation: false,
            description,
        }
    }

    /// Lets calls ask to run outside the sandbox (`outside_sandbox` with a justification), when there is a
    /// sandbox to leave. The policy still asks the user every time.
    #[must_use]
    pub fn allowing_escalation(mut self, allowed: bool) -> Self {
        self.escalation = allowed && self.sandbox.is_some();
        self.description = if self.escalation {
            format!("{DESCRIPTION}{ESCALATION_NOTE}")
        } else {
            DESCRIPTION.to_owned()
        };
        self
    }
}

const DESCRIPTION: &str = "Run a shell command line in the workspace and get its output and exit code: builds, \
     tests, linters, git. Use read_file, grep and glob to look at files, and edit_file or write_file to change them, \
     rather than cat, sed or echo. Commands may need the user's approval; simple commands (no $(...), subshells, \
     here-documents or sh -c) are easier to approve.";

/// Whether `input` asks to run outside the sandbox.
fn outside_sandbox(input: &Value) -> bool {
    input.get("outside_sandbox").and_then(Value::as_bool) == Some(true)
}

/// Words in a failed command's output that suggest the sandbox refused something.
fn looks_sandbox_denied(output: &str) -> bool {
    [
        "Operation not permitted",
        "Permission denied",
        "Read-only file system",
        "Could not resolve host",
        "Network is unreachable",
        "Temporary failure in name resolution",
    ]
    .iter()
    .any(|w| output.contains(w))
}

impl Tool for Shell {
    fn name(&self) -> &'static str {
        "shell"
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn input_schema(&self) -> Value {
        let mut schema = schema_of::<ShellArgs>();
        // Not offered where it can't work: no sandbox to leave, or the user turned it off.
        if !self.escalation
            && let Some(props) = schema.get_mut("properties").and_then(Value::as_object_mut)
        {
            props.remove("outside_sandbox");
            props.remove("justification");
        }
        schema
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Execute
    }

    fn action(&self, ws: &Workspace, input: &Value) -> Result<Action, ToolError> {
        let command = str_arg(input, "command")
            .ok_or_else(|| ToolError::InvalidInput("missing field `command`".into()))?;
        let start = ws.command_dir(str_arg(input, "cwd"))?;
        let mut action = command_action(command, &start, smith_policy::home_dir().as_deref());
        if outside_sandbox(input) {
            let why = str_arg(input, "justification").unwrap_or("").trim();
            if why.is_empty() {
                return Err(ToolError::InvalidInput(
                    "outside_sandbox needs a justification: say why the command must run outside the sandbox"
                        .into(),
                ));
            }
            action.unsandboxed = Some(clip_line(
                &why.split_whitespace().collect::<Vec<_>>().join(" "),
                MAX_JUSTIFICATION_CHARS,
            ));
        }
        Ok(action)
    }

    fn call(&self, ws: Arc<Workspace>, input: Value) -> BoxFuture<'static, ToolResult> {
        let (program, flag, escalation) = (self.program.clone(), self.flag, self.escalation);
        let sandbox = self.sandbox.clone();
        Box::pin(async move {
            let args: ShellArgs = parse_args(input)?;
            // The policy asked the user before any call that runs outside the sandbox (or refused it).
            let unsandboxed = escalation && args.outside_sandbox == Some(true);
            let active_sandbox = sandbox.as_ref().filter(|_| !unsandboxed);
            if args.command.trim().is_empty() {
                return Err(ToolError::InvalidInput("command is empty".into()));
            }
            let dir = {
                let (ws, cwd) = (ws.clone(), args.cwd.clone());
                tokio::task::spawn_blocking(move || ws.command_dir(cwd.as_deref()))
                    .await
                    .map_err(|e| ToolError::Failed(e.to_string()))??
            };
            let timeout = Duration::from_secs(
                args.timeout_secs
                    .unwrap_or(DEFAULT_TIMEOUT_SECS)
                    .clamp(1, MAX_TIMEOUT_SECS),
            );
            let argv = [flag.into(), args.command.clone().into()];
            // Reading the protected paths is blocking work. Without the snapshot nothing would put them back, so
            // then the command doesn't run.
            let guard = match active_sandbox.cloned() {
                Some(sb) => tokio::task::spawn_blocking(move || sb.guard())
                    .await
                    .map_err(|e| {
                        ToolError::Failed(format!("could not read the protected paths: {e}"))
                    })?,
                None => None,
            };
            // So is stat'ing (and on the first command, reading) the workspace.
            let before = {
                let ws = ws.clone();
                tokio::task::spawn_blocking(move || ws.before_command())
                    .await
                    .ok()
                    .flatten()
            };
            let result = match ws.editor().filter(|e| e.runs() && cfg!(unix)) {
                Some(editor) => {
                    run_in_editor(
                        editor.as_ref(),
                        sandbox.as_deref(),
                        unsandboxed,
                        &program,
                        &argv,
                        &dir,
                        timeout,
                    )
                    .await
                }
                None => {
                    let (program, argv) = match active_sandbox {
                        Some(sb) => sb.wrap(&program, &argv),
                        None => (program, argv.to_vec()),
                    };
                    run(&program, &argv, &dir, timeout).await
                }
            };
            // Protected paths first, so a hook the command planted (and smith removed) isn't checkpointed.
            let mut notes = match guard {
                Some(guard) => tokio::task::spawn_blocking(move || guard.restore())
                    .await
                    .unwrap_or_else(|e| vec![format!("could not check the protected paths: {e}")]),
                None => Vec::new(),
            };
            if unsandboxed {
                notes.push("ran outside the sandbox, as the user allowed".into());
            } else if escalation
                && let Ok(out) | Err(ToolError::Failed(out)) = &result
                && !out.trim_end().ends_with("[exit code 0]")
                && looks_sandbox_denied(out)
            {
                notes.push(
                    "if the sandbox refused this and the user needs it, the command can ask to run outside the \
                     sandbox (outside_sandbox: true, with a justification); the user decides"
                        .into(),
                );
            }
            if let Some(before) = before {
                let ws = ws.clone();
                notes.extend(
                    tokio::task::spawn_blocking(move || ws.after_command(&before))
                        .await
                        .unwrap_or_default(),
                );
            }
            if notes.is_empty() {
                return result;
            }
            let notes = format!("\n[agent-smith: {}]", notes.join("; "));
            match result {
                Ok(out) => Ok(out + &notes),
                Err(ToolError::Failed(out)) => Err(ToolError::Failed(out + &notes)),
                Err(e) => Err(ToolError::Failed(format!("{e}{notes}"))),
            }
        })
    }

    fn summarize(&self, input: &Value) -> CallSummary {
        let command = str_arg(input, "command").unwrap_or("").trim();
        let first = command.lines().next().unwrap_or("");
        let more = if command.lines().nth(1).is_some() {
            " …"
        } else {
            ""
        };
        let verb = if outside_sandbox(input) {
            "Run outside the sandbox"
        } else {
            "Run"
        };
        CallSummary::new(
            format!("{verb} `{}{more}`", clip_line(first, 80)),
            Activity::Execute,
        )
    }

    // Not `timeout`: other agents take it in milliseconds.
    fn arg_aliases(&self) -> &'static [(&'static str, &'static str)] {
        &[("cmd", "command"), ("workdir", "cwd")]
    }
}

/// What a command line does, as far as the policy can tell: each simple command's argv, files written by
/// redirects and by programs that change their arguments (`rm`, `mv`, `touch`, …), and existing files named as
/// arguments (read). `start` is the absolute directory it runs in.
pub fn command_action(command: &str, start: &Path, home: Option<&Path>) -> Action {
    let parsed = parse_command_line_with(command, home, ShellSyntax::native());
    let mut action = Action::new(ToolKind::Execute);
    action.opaque = parsed.opaque;
    action.escapes = parsed.escapes;
    action.sets_env = parsed.sets_env;
    for p in &parsed.writes {
        action.writes.extend(forms(&start.join(p)));
    }
    for p in &parsed.reads {
        action.reads.extend(forms(&start.join(p)));
    }
    for cmd in parsed.commands {
        if let Some(program) = cmd.argv.first() {
            let program = normalize_program_name(program);
            let mutates = MUTATORS.contains(&program.as_str());
            for arg in cmd.argv.iter().skip(1) {
                if arg.contains('$') || arg.is_empty() {
                    continue;
                }
                // Extract path value from `--flag=path` or `key=path` operands as well as plain args.
                let candidate = if arg.starts_with('-') {
                    match arg.split_once('=') {
                        Some((_, val)) if !val.is_empty() => val,
                        _ => continue,
                    }
                } else if let Some((_, val)) = arg.split_once('=')
                    && !val.is_empty()
                    && !arg.starts_with('/')
                {
                    val
                } else {
                    arg.as_str()
                };
                let expanded = expand_tilde(candidate, home);
                let path = if expanded.is_absolute() {
                    expanded
                } else if let Some(dir) = &cmd.dir {
                    start.join(dir).join(expanded)
                } else {
                    continue;
                };
                let exists = path.symlink_metadata().is_ok();
                if exists {
                    action.reads.extend(forms(&path));
                }
                if mutates
                    && (!arg.starts_with('-')
                        || exists
                        || candidate.contains('/')
                        || candidate.starts_with('.'))
                {
                    action.writes.extend(forms(&path));
                }
            }
        }
        action.commands.push(cmd.argv);
    }
    action
}

/// A path as written (`..` removed lexically) and, with symlinks resolved at the deepest existing ancestor.
fn forms(path: &Path) -> Vec<PathBuf> {
    let lexical = normalize(path);
    let mut out = vec![lexical.clone()];
    let resolved = dunce::canonicalize(&lexical).ok().or_else(|| {
        let mut cur = lexical.as_path();
        let mut tail = Vec::new();
        while let (Some(parent), Some(name)) = (cur.parent(), cur.file_name()) {
            tail.push(name);
            cur = parent;
            if let Ok(real) = dunce::canonicalize(cur) {
                let mut full = real;
                for part in tail.into_iter().rev() {
                    full.push(part);
                }
                return Some(full);
            }
        }
        None
    });
    if let Some(r) = resolved.filter(|r| *r != lexical) {
        out.push(r);
    }
    out
}

fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// Runs in the editor's terminal with the allowlisted command environment, since the editor would
/// otherwise pass on its own environment.
///
/// When a sandbox is configured, the command, sandbox spec, and clean environment travel inside a
/// URL-safe base64 payload to `smith __sandbox-exec --b64`: some ACP clients join `terminal/create`
/// `args` into a shell string without quoting, which would otherwise fail on Seatbelt's `(version 1)`
/// profile or evaluate model-supplied shell metacharacters outside the sandbox. When no sandbox is
/// configured, it falls back to `/usr/bin/env -i`.
async fn run_in_editor(
    editor: &dyn Editor,
    sandbox: Option<&Sandbox>,
    unsandboxed: bool,
    program: &Path,
    args: &[std::ffi::OsString],
    dir: &Path,
    timeout: Duration,
) -> ToolResult {
    let text = |s: &std::ffi::OsStr| {
        s.to_str()
            .map(str::to_owned)
            .ok_or_else(|| ToolError::InvalidInput(format!("{} is not valid UTF-8", s.display())))
    };
    let env: Vec<(String, String)> = command_env(std::env::vars())
        .into_iter()
        .filter(|(k, v)| !proxy_has_credentials(k, v))
        .collect();
    let (program, argv) = match sandbox {
        Some(sb) => {
            let prog = text(program.as_os_str())?;
            let arg_strs = args
                .iter()
                .map(|a| text(a.as_os_str()))
                .collect::<Result<Vec<_>, _>>()?;
            let (helper, helper_args) = if unsandboxed {
                sb.wrap_for_terminal_unsandboxed(&prog, &arg_strs, &env)
            } else {
                sb.wrap_for_terminal(&prog, &arg_strs, &env)
            }
            .map_err(ToolError::Io)?;
            (text(helper.as_os_str())?, helper_args)
        }
        None => {
            let mut argv = vec!["-i".to_owned()];
            argv.extend(env.into_iter().map(|(k, v)| format!("{k}={v}")));
            argv.push(text(program.as_os_str())?);
            for a in args {
                argv.push(text(a)?);
            }
            (ENV_PROGRAM.to_owned(), argv)
        }
    };
    let command = TerminalCommand {
        program,
        args: argv,
        cwd: dir.to_owned(),
        output_limit: (2 * KEEP_BYTES) as u64,
        timeout,
        call_id: crate::CALL_ID.try_with(Clone::clone).ok(),
    };
    let out = editor
        .run(command)
        .await
        .map_err(|e| ToolError::Io(format!("the editor could not run the command: {e}")))?;
    let mut text = if out.output.trim().is_empty() {
        "(no output)\n".to_owned()
    } else {
        let mut s = String::new();
        if out.truncated {
            s.push_str("[… earlier output dropped by the editor]\n");
        }
        s.push_str(&out.output);
        if !s.ends_with('\n') {
            s.push('\n');
        }
        s
    };
    text.push_str(&if out.timed_out {
        format!(
            "[timed out after {}s; the command was stopped]",
            timeout.as_secs()
        )
    } else {
        match (out.exit_code, out.signal) {
            (Some(code), _) => format!("[exit code {code}]"),
            (None, Some(signal)) => format!("[killed by {signal}]"),
            (None, None) => "[exit status unknown]".to_owned(),
        }
    });
    Ok(text)
}

/// Starts editor-terminal commands with a clean environment.
const ENV_PROGRAM: &str = "/usr/bin/env";

/// Proxy URLs containing embedded userinfo must not be placed into `/usr/bin/env -i` argv (visible in `ps` / editor UI).
fn proxy_has_credentials(key: &str, value: &str) -> bool {
    matches!(
        key.to_ascii_lowercase().as_str(),
        "http_proxy" | "https_proxy"
    ) && {
        // Programs also take a proxy without a scheme (`user:pass@proxy:3128`), as an http one.
        let url = if value.contains("://") {
            url::Url::parse(value)
        } else {
            url::Url::parse(&format!("http://{value}"))
        };
        // What doesn't parse can't be checked, unless it has no place for credentials.
        url.map_or(value.contains('@'), |u| {
            !u.username().is_empty() || u.password().is_some()
        })
    }
}

/// The raw command line for `cmd.exe /C <command>`, so quotes in the command reach cmd as written.
#[cfg_attr(not(windows), allow(dead_code))]
fn cmd_exe_line(program: &Path, args: &[std::ffi::OsString]) -> Option<std::ffi::OsString> {
    let is_cmd = program
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("cmd.exe") || n.eq_ignore_ascii_case("cmd"));
    match args {
        [flag, command] if is_cmd && flag == "/C" => {
            let mut line = std::ffi::OsString::from("/S /C \"");
            line.push(command);
            line.push("\"");
            Some(line)
        }
        _ => None,
    }
}

async fn run(
    program: &Path,
    args: &[std::ffi::OsString],
    dir: &Path,
    timeout: Duration,
) -> ToolResult {
    let mut cmd = tokio::process::Command::new(program);
    // cmd.exe doesn't understand the C runtime's argument quoting (`"a b"` arrives as `\"a b\"`), so it gets
    // the command line as written: `/S /C "<command>"`, where /S strips exactly the outer quotes.
    #[cfg(windows)]
    match cmd_exe_line(program, args) {
        Some(line) => {
            cmd.raw_arg(line);
        }
        None => {
            cmd.args(args);
        }
    }
    #[cfg(not(windows))]
    cmd.args(args);
    cmd.current_dir(dir)
        .env_clear()
        .envs(command_env(std::env::vars()))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = cmd
        .spawn()
        .map_err(|e| ToolError::Io(format!("cannot start {}: {e}", program.display())))?;
    // Kills the whole group if this future is dropped (session timeout, cancellation).
    let mut group = Group(child.id());
    let capture = Arc::new(Mutex::new(Capture::default()));
    let live = crate::OUTPUT_SINK.try_with(Arc::clone).ok();
    let mut stdout_reader = ReaderGuard(
        child
            .stdout
            .take()
            .map(|s| reader(s, capture.clone(), live.clone())),
    );
    let mut stderr_reader = ReaderGuard(
        child
            .stderr
            .take()
            .map(|s| reader(s, capture.clone(), live)),
    );

    let status = tokio::time::timeout(timeout, child.wait()).await;
    // Background processes it started go too, so they can't outlive the call or hold the pipes open.
    group.kill();
    let status = match status {
        Ok(status) => {
            Some(status.map_err(|e| ToolError::Io(format!("waiting for the command: {e}")))?)
        }
        Err(_) => {
            let _ = tokio::time::timeout(DRAIN, child.wait()).await;
            None
        }
    };
    tokio::join!(stdout_reader.drain(), stderr_reader.drain());
    let output = lock(&capture).text();
    let mut text = if output.trim().is_empty() {
        "(no output)\n".to_owned()
    } else if output.ends_with('\n') {
        output
    } else {
        output + "\n"
    };
    text.push_str(&match status {
        None => format!(
            "[timed out after {}s; the command and everything it started were stopped]",
            timeout.as_secs()
        ),
        Some(s) => match s.code() {
            Some(code) => format!("[exit code {code}]"),
            None => format!("[{s}]"),
        },
    });
    Ok(text)
}

fn reader(
    mut stream: impl AsyncRead + Unpin + Send + 'static,
    capture: Arc<Mutex<Capture>>,
    live: Option<crate::OutputSink>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut buf = vec![0u8; 16 * 1024];
        // Bytes of a character that the next read completes; the live view never shows them half-decoded.
        let mut pending = Vec::new();
        loop {
            match stream.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    lock(&capture).push(&buf[..n]);
                    if let Some(sink) = &live {
                        pending.extend_from_slice(&buf[..n]);
                        let text = crate::decode_available(&mut pending);
                        if !text.is_empty() {
                            sink(&text);
                        }
                    }
                }
            }
        }
        if let Some(sink) = &live
            && !pending.is_empty()
        {
            sink(&String::from_utf8_lossy(&pending));
        }
    })
}

/// The first and last [`KEEP_BYTES`] of the output.
#[derive(Debug, Default)]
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
        if self.omitted == 0 {
            let mut bytes = self.head.clone();
            bytes.extend(self.tail.iter());
            return String::from_utf8_lossy(&bytes).into_owned();
        }
        let head = trim_trailing_utf8(&self.head);
        let tail_vec: Vec<u8> = self.tail.iter().copied().collect();
        let tail = trim_leading_utf8(&tail_vec);
        let mut bytes = Vec::with_capacity(head.len() + tail.len() + 64);
        bytes.extend_from_slice(head);
        bytes.extend_from_slice(
            format!("\n[... {} bytes of output omitted ...]\n", self.omitted).as_bytes(),
        );
        bytes.extend_from_slice(tail);
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

/// Drops an incomplete trailing UTF-8 multibyte sequence caused by splitting at a byte boundary.
fn trim_trailing_utf8(bytes: &[u8]) -> &[u8] {
    let mut cut = bytes.len();
    let mut cont = 0;
    while cut > 0 && cont < 3 && (bytes[cut - 1] & 0xC0) == 0x80 {
        cut -= 1;
        cont += 1;
    }
    if cut == 0 {
        return bytes;
    }
    let lead = bytes[cut - 1];
    let needed = if lead < 0x80 {
        1
    } else if (lead & 0xE0) == 0xC0 {
        2
    } else if (lead & 0xF0) == 0xE0 {
        3
    } else if (lead & 0xF8) == 0xF0 {
        4
    } else {
        return bytes;
    };
    if cont + 1 < needed {
        &bytes[..cut - 1]
    } else {
        bytes
    }
}

/// Drops orphaned leading UTF-8 continuation bytes caused by splitting at a byte boundary.
fn trim_leading_utf8(bytes: &[u8]) -> &[u8] {
    let skip = bytes
        .iter()
        .take(3)
        .take_while(|&&b| (b & 0xC0) == 0x80)
        .count();
    &bytes[skip..]
}

/// Aborts an output-reader task if the command future is dropped or draining times out.
struct ReaderGuard(Option<tokio::task::JoinHandle<()>>);

impl ReaderGuard {
    async fn drain(&mut self) {
        if let Some(handle) = self.0.take() {
            let abort = handle.abort_handle();
            if tokio::time::timeout(DRAIN, handle).await.is_err() {
                abort.abort();
            }
        }
    }
}

impl Drop for ReaderGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

/// A command's process group (Unix) or process tree (Windows), killed at most once.
#[derive(Debug)]
struct Group(Option<u32>);

impl Group {
    fn kill(&mut self) {
        if let Some(pid) = self.0.take() {
            kill_process_tree(pid);
        }
    }
}

/// Kills a process started in its own process group (Unix) and everything it started; on Windows the process
/// tree.
pub fn kill_process_tree(pid: u32) {
    {
        #[cfg(unix)]
        {
            use rustix::process::{Pid, Signal, kill_process_group};
            if let Some(pid) = i32::try_from(pid).ok().and_then(Pid::from_raw) {
                let _ = kill_process_group(pid, Signal::KILL);
            }
        }
        #[cfg(windows)]
        {
            let _ = std::process::Command::new("taskkill")
                .args(["/PID", &pid.to_string(), "/T", "/F"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.kill();
    }
}

#[cfg(test)]
mod cmd_exe_tests {
    use super::*;

    #[test]
    fn cmd_exe_gets_the_command_line_as_written() {
        let args = [
            std::ffi::OsString::from("/C"),
            "echo hi> \"a b.txt\"".into(),
        ];
        assert_eq!(
            cmd_exe_line(Path::new("cmd.exe"), &args),
            Some("/S /C \"echo hi> \"a b.txt\"\"".into())
        );
        assert_eq!(cmd_exe_line(Path::new("/bin/bash"), &args), None);
    }
}

#[cfg(test)]
mod live_tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    #[tokio::test]
    async fn a_character_split_across_reads_is_shown_whole() {
        let (mut writer, read_end) = tokio::io::duplex(64);
        let shown = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink_shown = shown.clone();
        let sink: crate::OutputSink = Arc::new(move |text: &str| {
            sink_shown.lock().expect("lock").push(text.to_owned());
        });
        let capture = Arc::new(Mutex::new(Capture::default()));
        let task = reader(read_end, capture, Some(sink));
        // "é" is two bytes; the first one arrives alone, and the reader must wait for the second.
        writer.write_all(b"caf\xC3").await.expect("write");
        tokio::time::sleep(Duration::from_millis(20)).await;
        writer.write_all(b"\xA9!\n").await.expect("write");
        drop(writer);
        task.await.expect("reader");
        let text: String = shown.lock().expect("lock").concat();
        assert_eq!(text, "café!\n");
    }
}

#[cfg(test)]
mod proxy_tests {
    use super::*;

    #[test]
    fn credentials_in_a_proxy_are_found_with_and_without_a_scheme() {
        for value in [
            "http://user:pass@proxy:3128",
            "user:pass@proxy:3128",
            "token@proxy:3128",
            "http://user:p ss@[bad",
        ] {
            assert!(proxy_has_credentials("HTTPS_PROXY", value), "{value}");
        }
        for value in ["http://proxy:3128", "proxy:3128", "10.0.0.1:3128"] {
            assert!(!proxy_has_credentials("http_proxy", value), "{value}");
        }
    }
}
