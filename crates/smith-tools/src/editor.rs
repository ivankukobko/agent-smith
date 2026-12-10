//! The editor a session runs under, when it offers to do I/O for the agent (ACP's `fs/*` and `terminal/*`).
//!
//! Files: reading through the editor gives the text of open buffers, unsaved changes included, and writing
//! through it updates those buffers instead of changing the file behind the editor's back. Every path is still
//! resolved and checked by the [`Workspace`](crate::Workspace) first; the editor only moves the bytes.
//!
//! Commands: running in the editor's terminal shows the output live in the editor. The command is the same
//! sandbox-wrapped argv the shell tool would spawn, prefixed with `env -i` and the allowlisted environment,
//! because the editor starts it with its own environment.

use std::fmt::Debug;
use std::path::PathBuf;
use std::time::Duration;

use futures_util::future::BoxFuture;

/// I/O the editor does for the agent. Each part is optional: check `reads`, `writes` and `runs` first.
pub trait Editor: Send + Sync + Debug {
    /// `read_text` works.
    fn reads(&self) -> bool;
    /// `write_text` works.
    fn writes(&self) -> bool;
    /// `run` works.
    fn runs(&self) -> bool;

    /// The text of an absolute path as the editor has it.
    fn read_text(&self, path: PathBuf) -> BoxFuture<'static, Result<String, String>>;

    /// Replaces the text of an absolute path (creating the file if needed).
    fn write_text(&self, path: PathBuf, text: String) -> BoxFuture<'static, Result<(), String>>;

    /// Runs a command in an editor terminal until it exits or `timeout` passes, then stops it.
    fn run(&self, command: TerminalCommand) -> BoxFuture<'static, Result<TerminalOutput, String>>;
}

/// A command for [`Editor::run`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalCommand {
    pub program: String,
    pub args: Vec<String>,
    /// Absolute.
    pub cwd: PathBuf,
    /// The most output to keep (the editor keeps the end).
    pub output_limit: u64,
    pub timeout: Duration,
    /// The tool call this runs for, so the editor can show the terminal in it.
    pub call_id: Option<String>,
}

/// How an editor terminal command ended.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TerminalOutput {
    pub output: String,
    /// The editor dropped the start of the output to stay under the limit.
    pub truncated: bool,
    pub exit_code: Option<u32>,
    pub signal: Option<String>,
    pub timed_out: bool,
}
