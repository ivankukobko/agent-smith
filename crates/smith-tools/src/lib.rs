//! Built-in tools: `read_file`, `glob`, `grep`, the editing tools `write_file` and `edit_file`, `shell`, and
//! `todo_write` for the model's to-do list.

use std::fmt::Debug;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use schemars::JsonSchema;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use smith_policy::{Action, ToolKind};

mod audit;
mod checkpoint;
mod diff;
mod edit;
mod editor;
mod file_cache;
mod net;
mod read;
mod redact;
mod search;
mod server;
mod shell;
mod todo;
mod web;
mod web_search;
mod workspace;

pub use audit::{AuditEntry, AuditEvent, AuditLog, error_head};
pub use checkpoint::{Checkpoint, CheckpointStore, Entry, Manifest, Undone, workspace_key};
pub use diff::unified_diff;
pub use edit::{EditFile, WriteFile};
pub use editor::{Editor, TerminalCommand, TerminalOutput};
pub use file_cache::Before;
pub use net::{Egress, is_public};
pub use read::ReadFile;
pub use redact::{Redactor, StreamRedactor};
pub use search::{GlobTool, GrepTool};
pub use server::{ImageSink, PromptArgument, Server, ServerContent, ServerImage, ServerPrompt};
pub use shell::{Shell, command_action, command_env, kill_process_tree};
pub use todo::{TODO_TOOL, Todo, TodoStatus, TodoWrite, parse_todos, todo_progress};
pub use web::WebFetch;
pub use web_search::WebSearch;
pub use workspace::{LineMove, MAX_FILE_BYTES, Workspace};

/// What a call would change, worked out before it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preview {
    /// A unified diff, shown in approvals and with the call.
    pub diff: String,
    /// The whole file before and after, for frontends that draw their own diff (editors over ACP).
    pub change: Option<FileChange>,
}

/// One file's content before and after an edit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    /// Absolute path of the file.
    pub path: std::path::PathBuf,
    /// `None` for a new file.
    pub old: Option<String>,
    pub new: String,
}

/// Errors are returned to the model as the tool result, so their text should help it recover.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ToolError {
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("denied: {0}")]
    Denied(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("i/o error: {0}")]
    Io(String),
    /// The tool ran and reported a failure (an MCP tool's `isError`).
    #[error("{0}")]
    Failed(String),
}

pub type ToolResult = Result<String, ToolError>;

/// Live output chunk sink for long-running tools (such as `shell`).
pub type OutputSink = Arc<dyn Fn(&str) + Send + Sync>;

/// Decodes the bytes of a live output stream that are complete UTF-8. A character split across two reads stays
/// in `pending` until the rest arrives, so it isn't shown as replacement characters. Invalid bytes become U+FFFD.
pub fn decode_available(pending: &mut Vec<u8>) -> String {
    let mut out = String::new();
    loop {
        match std::str::from_utf8(pending) {
            Ok(text) => {
                out.push_str(text);
                pending.clear();
                return out;
            }
            Err(e) => {
                let valid = e.valid_up_to();
                out.push_str(&String::from_utf8_lossy(&pending[..valid]));
                match e.error_len() {
                    // The stream ends inside a character: keep those bytes for the next read.
                    None => {
                        pending.drain(..valid);
                        return out;
                    }
                    Some(bad) => {
                        out.push('\u{FFFD}');
                        pending.drain(..valid + bad);
                    }
                }
            }
        }
    }
}

/// Runs `call` to completion, handing each live output chunk to `on_chunk` as it arrives. Chunks still queued
/// when `call` finishes are handed over too, before this returns, so the last output isn't dropped.
pub async fn drive_live<T>(
    call: impl std::future::Future<Output = T>,
    live: &mut tokio::sync::mpsc::UnboundedReceiver<String>,
    mut on_chunk: impl FnMut(String),
) -> T {
    tokio::pin!(call);
    let out = loop {
        tokio::select! {
            res = &mut call => break res,
            Some(text) = live.recv() => on_chunk(text),
        }
    };
    while let Ok(text) = live.try_recv() {
        on_chunk(text);
    }
    out
}

tokio::task_local! {
    /// The id of the tool call running in this task, set by the session around [`Tool::call`]. Lets a tool tie
    /// what it shows the user (an editor terminal) to the call.
    pub static CALL_ID: String;
    /// Optional live output sink set by the session around [`Tool::call`].
    pub static OUTPUT_SINK: OutputSink;
    /// Where a tool leaves images that belong to its result, set by the session around [`Tool::call`].
    pub static IMAGE_SINK: ImageSink;
}

/// What a tool call does, for frontends (ACP maps it to its tool kinds). Finer-grained than the policy's
/// [`ToolKind`], which only decides approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Activity {
    Read,
    Search,
    Edit,
    Delete,
    Move,
    Execute,
    Fetch,
    Other,
}

/// How one call is shown to the user: "Read src/main.rs" rather than raw JSON.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CallSummary {
    pub title: String,
    pub activity: Activity,
    /// Paths the call touches, as the model gave them (workspace-relative or absolute).
    pub paths: Vec<String>,
}

impl CallSummary {
    pub fn new(title: impl Into<String>, activity: Activity) -> Self {
        Self {
            title: title.into(),
            activity,
            paths: Vec::new(),
        }
    }

    #[must_use]
    pub fn path(mut self, path: Option<&str>) -> Self {
        if let Some(p) = path.map(str::trim).filter(|p| !p.is_empty()) {
            self.paths.push(p.to_owned());
        }
        self
    }
}

pub trait Tool: Send + Sync + Debug {
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    /// JSON Schema of the input object.
    fn input_schema(&self) -> Value;
    fn kind(&self) -> ToolKind;

    /// What a call would do, for the policy to decide on before it runs: the kind plus the paths it reads or
    /// writes (resolved through the workspace) and the commands it runs. The default is the kind alone, for
    /// tools that check paths themselves (the read tools filter denied files out of their results).
    fn action(&self, workspace: &Workspace, input: &Value) -> Result<Action, ToolError> {
        let _ = (workspace, input);
        Ok(Action::new(self.kind()))
    }

    fn call(&self, workspace: Arc<Workspace>, input: Value) -> BoxFuture<'static, ToolResult>;

    /// What the call would change, shown before it runs (in approvals) and with it: a unified diff, and the
    /// file before and after, for the edit tools. `None` when there is nothing to show or the input doesn't
    /// work out; the call reports the error. Async like `call`: reading the file may go through the editor.
    fn preview(
        &self,
        workspace: Arc<Workspace>,
        input: Value,
    ) -> BoxFuture<'static, Option<Preview>> {
        let _ = (workspace, input);
        Box::pin(std::future::ready(None))
    }

    /// A short description of one call for frontends. Must not fail: the input may be malformed.
    fn summarize(&self, input: &Value) -> CallSummary {
        let _ = input;
        CallSummary::new(self.name(), Activity::Other)
    }

    /// Other names models give this tool's arguments, as `(alias, name)`. Small models often use the names of
    /// another agent's tools (`file_path`, `old_str`, `cmd`). The session renames them with [`canonical_args`]
    /// once, as the call arrives, so the policy, previews, history and the call itself all see one input.
    fn arg_aliases(&self) -> &'static [(&'static str, &'static str)] {
        &[]
    }
}

/// `error` with a one-line example of the arguments the tool takes, built from its schema, when the error is about
/// their shape (a missing or unknown field, a wrong type). Small models fix a call faster from an example than
/// from a parser message; other errors are returned as they are.
pub fn with_args_example(error: String, schema: &Value) -> String {
    const SHAPE: [&str; 5] = [
        "missing field",
        "unknown field",
        "invalid type",
        "unknown variant",
        "invalid value",
    ];
    // An error that already shows the shape (todo_write's does) needs no second example.
    if !error.starts_with("invalid input:")
        || !SHAPE.iter().any(|s| error.contains(s))
        || error.contains("{\"")
    {
        return error;
    }
    let (Some(properties), Some(required)) = (
        schema.get("properties").and_then(Value::as_object),
        schema.get("required").and_then(Value::as_array),
    ) else {
        return error;
    };
    // Written out in the schema's order: a JSON map's own order depends on serde_json's features, which other
    // crates in the build can turn on.
    let mut fields = Vec::new();
    for name in required.iter().filter_map(Value::as_str) {
        let kind = properties
            .get(name)
            .and_then(|p| p.get("type"))
            .and_then(|t| t.as_str().or_else(|| t.as_array()?.first()?.as_str()));
        let value = match kind {
            Some("integer" | "number") => "1",
            Some("boolean") => "true",
            Some("array") => "[]",
            Some("object") => "{}",
            _ => "\"...\"",
        };
        fields.push(format!("{}: {value}", Value::from(name)));
    }
    if fields.is_empty() {
        return error;
    }
    format!("{error}. Send the arguments like {{{}}}", fields.join(", "))
}

/// `input` with each alias in `aliases` renamed to the argument it stands for. When the input already has that
/// argument, the alias is left as it is (and ignored by the tool). Anything but an object is returned as it is.
pub fn canonical_args(aliases: &[(&str, &str)], mut input: Value) -> Value {
    if let Some(args) = input.as_object_mut() {
        for (alias, name) in aliases {
            if !args.contains_key(*name)
                && let Some(value) = args.remove(*alias)
            {
                args.insert((*name).to_owned(), value);
            }
        }
    }
    input
}

/// Other names for a file path argument.
const PATH_ALIASES: [(&str, &str); 3] = [
    ("file_path", "path"),
    ("filepath", "path"),
    ("file", "path"),
];

/// A string argument of a tool call, if present.
pub(crate) fn str_arg<'a>(input: &'a Value, key: &str) -> Option<&'a str> {
    input.get(key).and_then(Value::as_str)
}

/// Tools that only read. Every tool here is [`ToolKind::Read`].
pub fn read_only_tools() -> Vec<Arc<dyn Tool>> {
    vec![Arc::new(ReadFile), Arc::new(GlobTool), Arc::new(GrepTool)]
}

/// The read tools, the editing tools, `shell` (inside `sandbox`, if any; with `allow_unsandboxed`, a command
/// may ask to run outside it) and `web_fetch`. Whether edits and commands run, ask or are refused is up to the
/// policy.
pub fn default_tools(
    sandbox: Option<Arc<smith_sandbox::Sandbox>>,
    allow_unsandboxed: bool,
) -> Vec<Arc<dyn Tool>> {
    let mut tools = read_only_tools();
    tools.push(Arc::new(WriteFile));
    tools.push(Arc::new(EditFile));
    tools.push(Arc::new(
        Shell::detect(sandbox).allowing_escalation(allow_unsandboxed),
    ));
    tools.push(Arc::new(TodoWrite));
    if let Ok(fetch) = WebFetch::new() {
        tools.push(Arc::new(fetch));
    }
    tools
}

/// Schema for an args struct, without the `$schema`/`title` keys providers don't want.
pub(crate) fn schema_of<T: JsonSchema>() -> Value {
    let mut v = serde_json::to_value(schemars::schema_for!(T)).unwrap_or_default();
    if let Some(obj) = v.as_object_mut() {
        obj.remove("$schema");
        obj.remove("title");
    }
    v
}

pub(crate) fn parse_args<T: DeserializeOwned>(input: Value) -> Result<T, ToolError> {
    serde_json::from_value(input).map_err(|e| ToolError::InvalidInput(e.to_string()))
}

/// Runs blocking file work off the async runtime.
/// Runs a preview on the blocking pool, as [`blocking`] does a call.
pub(crate) fn blocking_preview<F>(f: F) -> BoxFuture<'static, Option<Preview>>
where
    F: FnOnce() -> Option<Preview> + Send + 'static,
{
    Box::pin(async move { tokio::task::spawn_blocking(f).await.ok().flatten() })
}

pub(crate) fn blocking<F>(f: F) -> BoxFuture<'static, ToolResult>
where
    F: FnOnce() -> ToolResult + Send + 'static,
{
    Box::pin(async move {
        tokio::task::spawn_blocking(f)
            .await
            .unwrap_or_else(|e| Err(ToolError::Io(format!("tool task failed: {e}"))))
    })
}

/// Shortens a single line for listings.
pub(crate) fn clip_line(line: &str, max_chars: usize) -> String {
    if line.chars().count() <= max_chars {
        return line.to_owned();
    }
    let mut s: String = line.chars().take(max_chars).collect();
    s.push('…');
    s
}

#[cfg(test)]
mod live_output_tests {
    use super::*;

    #[test]
    fn decoding_keeps_a_split_character_until_it_is_complete() {
        let mut pending = b"caf\xC3".to_vec();
        assert_eq!(decode_available(&mut pending), "caf");
        assert_eq!(pending, b"\xC3");
        pending.extend_from_slice(b"\xA9");
        assert_eq!(decode_available(&mut pending), "é");
        assert!(pending.is_empty());
    }

    #[test]
    fn invalid_bytes_become_replacement_characters() {
        let mut pending = b"a\xFFb".to_vec();
        assert_eq!(decode_available(&mut pending), "a\u{FFFD}b");
        assert!(pending.is_empty());
    }

    #[tokio::test]
    async fn chunks_queued_when_the_call_finishes_are_still_delivered() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        // The call sends two chunks and finishes in its first poll, so both are still queued at that point.
        let call = async move {
            tx.send("first ".into()).expect("send");
            tx.send("second".into()).expect("send");
            7
        };
        let mut got = Vec::new();
        let out = drive_live(call, &mut rx, |text| got.push(text)).await;
        assert_eq!(out, 7);
        assert_eq!(got, ["first ", "second"]);
    }
}

#[cfg(test)]
mod alias_tests {
    use serde_json::json;

    use super::{canonical_args, with_args_example};

    #[test]
    fn errors_about_the_arguments_shape_get_an_example() {
        let schema = json!({
            "type": "object",
            "properties": {
                "path": {"type": "string"},
                "offset": {"type": ["integer", "null"]},
                "all": {"type": "boolean"}
            },
            "required": ["path", "all"]
        });
        assert_eq!(
            with_args_example("invalid input: missing field `path`".into(), &schema),
            r#"invalid input: missing field `path`. Send the arguments like {"path": "...", "all": true}"#
        );
        // Errors about what the call asked for, not how it was written, are left alone.
        let other = "invalid input: read a.py with read_file before changing it".to_owned();
        assert_eq!(with_args_example(other.clone(), &schema), other);
        assert_eq!(
            with_args_example("not found: missing field".into(), &schema),
            "not found: missing field"
        );
        assert_eq!(
            with_args_example("invalid input: missing field `x`".into(), &json!({})),
            "invalid input: missing field `x`"
        );
    }

    #[test]
    fn aliases_are_renamed_unless_the_real_name_is_there() {
        let aliases = [("file_path", "path"), ("cmd", "command")];
        assert_eq!(
            canonical_args(&aliases, json!({"file_path": "a", "x": 1})),
            json!({"path": "a", "x": 1})
        );
        assert_eq!(
            canonical_args(&aliases, json!({"file_path": "a", "path": "b"})),
            json!({"file_path": "a", "path": "b"})
        );
        assert_eq!(canonical_args(&aliases, json!("x")), json!("x"));
    }
}
