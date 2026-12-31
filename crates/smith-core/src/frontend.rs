//! What front ends share: the modes, the models to pick from, and what they ask of the program hosting them. The
//! terminal UI and the ACP server both build on this, so neither depends on the other.

use futures_util::future::BoxFuture;
use smith_config::ApprovalMode;

use crate::{Session, SessionInfo};

/// Runs `f`, which reads or writes files, runs git or asks the keyring, without holding up the other tasks of the
/// runtime. For work that borrows the session; what owns its data goes in `spawn_blocking`.
pub fn blocking<T>(f: impl FnOnce() -> T) -> T {
    use tokio::runtime::{Handle, RuntimeFlavor};
    match Handle::try_current() {
        // Hands the other tasks of this worker thread to another one first.
        Ok(handle) if handle.runtime_flavor() == RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(f)
        }
        // Outside a runtime, or on one with a single thread (tests): nowhere to hand them to.
        _ => f(),
    }
}

/// How the agent works: plan first (read-only, ends with a plan), or one of the approval modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Plan,
    Approval(ApprovalMode),
}

impl Default for Mode {
    fn default() -> Self {
        Mode::Approval(ApprovalMode::Ask)
    }
}

impl Mode {
    /// Shift+Tab goes ask → auto-edit → auto → plan → ask. Read-only is left out (`/mode read-only`).
    pub fn next(self) -> Self {
        match self {
            Mode::Approval(ApprovalMode::Ask) => Mode::Approval(ApprovalMode::AutoEdit),
            Mode::Approval(ApprovalMode::AutoEdit) => Mode::Approval(ApprovalMode::Auto),
            Mode::Approval(ApprovalMode::Auto) => Mode::Plan,
            Mode::Plan | Mode::Approval(ApprovalMode::ReadOnly) => {
                Mode::Approval(ApprovalMode::Ask)
            }
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        if name == "plan" {
            return Some(Mode::Plan);
        }
        ApprovalMode::ALL
            .into_iter()
            .find(|m| m.as_str() == name)
            .map(Mode::Approval)
    }

    /// The approval mode the policy runs in: plan mode only reads.
    pub fn approval(self) -> ApprovalMode {
        match self {
            Mode::Plan => ApprovalMode::ReadOnly,
            Mode::Approval(m) => m,
        }
    }

    /// What the mode lets the agent do, for the user.
    pub fn describe(self) -> &'static str {
        match self {
            Mode::Plan => "reads and proposes a plan; changes nothing",
            Mode::Approval(ApprovalMode::ReadOnly) => "only reads",
            Mode::Approval(ApprovalMode::Ask) => "asks before each edit and command",
            Mode::Approval(ApprovalMode::AutoEdit) => "edits without asking; asks before commands",
            Mode::Approval(ApprovalMode::Auto) => {
                "edits and runs sandboxed commands without asking"
            }
        }
    }
}

impl std::fmt::Display for Mode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Mode::Plan => f.write_str("plan"),
            Mode::Approval(m) => f.write_str(m.as_str()),
        }
    }
}

/// A model to pick, or another choice in a list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub label: String,
    /// Shown dimmed after the label.
    pub detail: String,
}

impl Choice {
    pub fn new(label: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            detail: detail.into(),
        }
    }
}

/// What a local model server reports.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Server {
    /// "LM Studio", "Ollama", "llama.cpp" or "local server".
    pub kind: String,
    pub url: String,
    /// The models it has loaded.
    pub models: Vec<LoadedModel>,
}

/// A model a local server has loaded.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoadedModel {
    pub id: String,
    /// Its size (on disk for LM Studio, in memory for Ollama).
    pub size_bytes: Option<u64>,
    /// How much of it is in GPU memory (Ollama).
    pub gpu_bytes: Option<u64>,
    /// The context it was loaded with.
    pub context: Option<u64>,
    pub quantization: Option<String>,
    /// When it unloads if left idle.
    pub unloads_in_secs: Option<u64>,
}

/// What a front end asks of the program hosting it, which knows the config: models to offer, rebuilding the session
/// for another model or mode, and saved conversations.
///
/// The methods that aren't futures may read files, run git or ask the keyring: call them through [`blocking`] or in
/// `spawn_blocking`.
pub trait SessionHost: Send + Sync {
    /// The models to offer, labelled `provider/model`. May ask local servers what they have.
    fn models(&self) -> BoxFuture<'static, Vec<Choice>>;
    /// Points `session` at model `id` (`provider/model`) for the next prompts.
    fn switch_model(&self, id: &str, session: &mut Session) -> Result<(), String>;
    /// The model the session uses now (`provider/model`), when the host knows. Changing modes can change it.
    fn model(&self) -> Option<String> {
        None
    }
    /// What the user should know since the model was switched and wasn't told yet.
    fn new_notices(&self) -> Vec<String> {
        Vec::new()
    }
    /// Makes `id` the default in the user config; returns what to tell the user.
    fn save_default_model(&self, id: &str) -> Result<String, String>;
    /// Puts `session` in `mode` for the next prompts.
    fn set_mode(&self, mode: Mode, session: &mut Session) -> Result<(), String>;
    /// Gives the workspace this level in the user config, and `session` with it, for the next prompts. Returns the
    /// mode the session is in now and what to tell the user.
    fn set_level(
        &self,
        level: smith_config::TrustLevel,
        session: &mut Session,
    ) -> Result<(Mode, String), String> {
        let _ = (level, session);
        Err("setting a level isn't available here".into())
    }
    /// The changes in `session`'s workspace, as a unified diff (`git diff`, untracked files listed).
    fn diff(&self, session: &Session) -> Result<String, String>;
    /// Saves the conversation so far; called after each prompt.
    fn save_session(&self, session: &Session) -> Result<(), String> {
        let _ = session;
        Ok(())
    }
    /// This workspace's saved conversations, newest first.
    fn saved_sessions(&self) -> Vec<SessionInfo> {
        Vec::new()
    }
    /// Loads the saved conversation `id` into `session`; later saves go to it. Returns what to tell the user.
    fn resume_session(&self, id: &str, session: &mut Session) -> Result<String, String> {
        let _ = (id, session);
        Err("saved conversations aren't available here".into())
    }
    /// Deletes the saved conversation `id` from this workspace. Only the saved file goes: a chat that is open on it
    /// keeps its messages, and its next save writes the file again.
    fn delete_session(&self, id: &str) -> Result<(), String> {
        let _ = id;
        Err("deleting conversations isn't available here".into())
    }
    /// Starts a new conversation: later saves go to a new file.
    fn new_session(&self) {}
    /// The id of the saved conversation this chat saves to; `None` when nothing is saved.
    fn conversation(&self) -> Option<String> {
        None
    }
    /// Loads the current model again on its local server (LM Studio) with a `tokens` context, or the
    /// configured one; returns the context it's loaded with and what to tell the user.
    fn reload_model(
        &self,
        tokens: Option<u64>,
    ) -> BoxFuture<'static, Result<(u64, String), String>> {
        let _ = tokens;
        Box::pin(async { Err("reloading the model isn't available here".into()) })
    }
    /// What the local server running the current model reports, for the side panel: `None` when the model
    /// isn't on a server on this machine, an error when that server doesn't answer.
    fn server(&self) -> BoxFuture<'static, Option<Result<Server, String>>> {
        Box::pin(async { None })
    }
}
