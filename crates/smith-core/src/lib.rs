//! Agent loop, sessions, limits and stuck detection.
//!
//! The core never touches a terminal; frontends observe it through [`AgentEvent`]s and cancel it through a
//! [`CancellationToken`].

use std::path::{Path, PathBuf};

pub use smith_tools::{Activity, FileChange, Todo, TodoStatus, todo_progress};
pub use tokio_util::sync::CancellationToken;

use futures_util::future::BoxFuture;
use serde::Serialize;
use serde_json::Value;

mod breakdown;
mod breakdown_text;
mod commands;
mod compact;
mod context;
mod frontend;
mod goal;
mod hooks;
mod prompt;
mod rewind;
mod session;
mod skills;
mod spawn;
mod store;
mod stuck;
mod subagent;
mod tool_search;
mod view;

pub use breakdown::{ContextBreakdown, ContextItem, ContextPart, PartKind};
pub use breakdown_text::{
    FREE, RESERVED, bar as context_bar, glyph as context_glyph, report as context_report,
};
pub use commands::{
    CommandSource, Commands, CustomCommand, ExpandedPrompt, PROJECT_COMMANDS_DIR, load_commands,
    split_command,
};
pub use compact::Compacted;
pub use frontend::{Choice, LoadedModel, Mode, Server, SessionHost, blocking};
pub use goal::{BLOCKED_MARK, DONE_MARK, Goal, GoalOutcome, GoalReport, GoalState, STALL_ROUNDS};
pub use hooks::{Hooks, MAX_PROMPT_END_RETRIES};
pub use prompt::{AGENTS_MD_MAX_BYTES, PLAN_MODE, system_prompt};
pub use rewind::{PromptMark, RewindPoint, Rewound};
pub use session::{Price, Session, SessionConfig, SessionTemplate};
pub use skills::{PROJECT_SKILLS_DIR, SKILL_TOOL, Skill, Skills, load_skills};
pub use smith_providers::Usage;
pub use spawn::{SPAWN_TOOL, SessionSpawner, SpawnRequest, resolve_folder};
pub use store::{
    SESSION_FILE_VERSION, SavedSession, SessionInfo, SessionStore, is_prompt, title_of, unix_now,
};
pub use subagent::SUBAGENT_TOOL;
pub use view::ContextView;

/// Why a prompt stopped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum StopReason {
    /// The model finished its answer.
    EndTurn,
    /// The user or client cancelled.
    Cancelled,
    /// A configured limit was hit.
    LimitReached { limit: String },
    /// The stuck detector gave up.
    Stuck { detail: String },
}

impl std::fmt::Display for StopReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StopReason::EndTurn => f.write_str("finished"),
            StopReason::Cancelled => f.write_str("cancelled"),
            StopReason::LimitReached { limit } => write!(f, "limit {limit} reached"),
            StopReason::Stuck { detail } => write!(f, "stuck: {detail}"),
        }
    }
}

/// Progress events for a frontend.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentEvent {
    TurnStarted {
        turn: u64,
    },
    TextDelta {
        text: String,
    },
    /// The model's thinking, when the provider streams it. Not part of the answer or the history.
    ReasoningDelta {
        text: String,
    },
    ToolCall {
        id: String,
        name: String,
        input: Value,
        /// Human-readable summary, e.g. "Read src/main.rs".
        title: String,
        activity: Activity,
        /// Absolute paths inside the workspace that the call touches.
        locations: Vec<PathBuf>,
        /// What the call will change (a unified diff for edits), worked out before it runs.
        preview: Option<String>,
        /// For edits, the whole file before and after (not in the JSON events: it can be large).
        #[serde(skip)]
        change: Option<FileChange>,
    },
    /// Live redacted output chunk streamed while a tool (such as `shell`) is running.
    ToolOutputDelta {
        id: String,
        text: String,
    },
    ToolResult {
        id: String,
        name: String,
        is_error: bool,
        output: String,
    },
    Usage {
        usage: Usage,
        cost_usd: Option<f64>,
        /// How full the context is: the last request's input tokens, and the model's window when known.
        context_tokens: u64,
        context_window: Option<u64>,
        /// How fast the last request was answered; `None` when nothing came back.
        speed: Option<Speed>,
    },
    Notice {
        message: String,
    },
    /// Goal mode (`Session::run_goal`): where the goal stands, at each step.
    Goal {
        goal: String,
        round: u64,
        max_rounds: u64,
        state: GoalState,
    },
    /// The model changed its to-do list (`todo_write`): the whole list, which replaces the previous one.
    Todos {
        items: Vec<Todo>,
    },
}

/// How fast one model request was answered.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Speed {
    /// From sending the request to the first text, thinking or tool call coming back: mostly reading the
    /// prompt, for a local model.
    pub first_token_ms: u64,
    /// Output tokens a second after the first one, when the provider reported them.
    pub tokens_per_second: Option<f64>,
}

impl Speed {
    /// The speed of a request sent at `sent`, whose first output came at `first` and last at `done`, with
    /// `output_tokens` (0 when not reported).
    pub fn measure(
        sent: std::time::Instant,
        first: Option<std::time::Instant>,
        done: std::time::Instant,
        output_tokens: u64,
    ) -> Option<Self> {
        let first = first?;
        let generating = done.saturating_duration_since(first).as_secs_f64();
        #[allow(clippy::cast_precision_loss)]
        let tokens_per_second = (output_tokens > 1 && generating >= 0.05)
            .then(|| (output_tokens - 1) as f64 / generating);
        Some(Self {
            first_token_ms: u64::try_from(first.saturating_duration_since(sent).as_millis())
                .unwrap_or(u64::MAX),
            tokens_per_second,
        })
    }
}

/// Summary of one prompt.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TurnReport {
    pub stop: StopReason,
    /// The model's final answer (text of its last response).
    pub text: String,
    pub turns: u64,
    /// Tool calls in this prompt.
    pub tool_calls: u64,
    /// Session totals.
    pub usage: Usage,
    pub cost_usd: Option<f64>,
    pub duration_ms: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error(transparent)]
    Provider(#[from] smith_providers::ProviderError),
    /// A goal that can't run as asked.
    #[error("{0}")]
    Goal(String),
    /// Compaction that couldn't be done (nothing to compact, no summary).
    #[error("{0}")]
    Compact(String),
}

/// A request to approve one tool call.
#[derive(Debug, Clone, Serialize)]
pub struct ApprovalRequest {
    /// The tool call's id, as in [`AgentEvent::ToolCall`].
    pub id: String,
    pub tool: String,
    pub title: String,
    pub input: Value,
    pub reason: String,
    /// What an "always allow" answer may cover for the rest of the session (`cargo test`, `edit_file`), or
    /// `None` when it must not be offered. Approvers that remember answers key them by this.
    pub scope: Option<String>,
    /// What the call will change (a unified diff for edits), when the tool can say.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
    /// The call runs outside the OS sandbox, with the user's full permissions: frontends make that stand out.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unsandboxed: bool,
}

/// What a local model server says about the model it has loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedContext {
    /// The context length the model is loaded with, in tokens: the most it can see per request.
    pub tokens: u64,
    /// The server, for notices ("LM Studio").
    pub server: String,
    /// How to load the model with a larger context, when the server has a way.
    pub reload_hint: Option<String>,
}

/// Asks a local model server how large a context it has loaded the session's model with. A server like LM
/// Studio may load (or reload, after an idle unload) a model with another context than the config says, and
/// cuts or refuses requests that don't fit; the session checks before each prompt and uses the server's figure.
pub trait ContextProbe: Send + Sync + std::fmt::Debug {
    /// `None` when the server doesn't answer or doesn't have the model loaded.
    fn loaded_context(&self) -> BoxFuture<'static, Option<LoadedContext>>;
}

/// Outcome of an approval prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalOutcome {
    Allow,
    /// Denied, with an optional message from the user explaining why or what to do instead.
    Deny(Option<String>),
}

/// Decides "ask" verdicts. ACP clients and the TUI will prompt the user; `smith exec` refuses.
pub trait Approver: Send + Sync + std::fmt::Debug {
    fn approve(&self, request: ApprovalRequest) -> BoxFuture<'static, bool>;

    /// Decides an "ask" verdict, optionally returning user feedback when denied. Defaults to delegating to
    /// [`Self::approve`], so existing approvers need no changes.
    fn decide(&self, request: ApprovalRequest) -> BoxFuture<'static, ApprovalOutcome> {
        let fut = self.approve(request);
        Box::pin(async move {
            if fut.await {
                ApprovalOutcome::Allow
            } else {
                ApprovalOutcome::Deny(None)
            }
        })
    }
}

/// Refuses everything that needs approval (non-interactive mode).
#[derive(Debug, Clone, Copy, Default)]
pub struct DenyApprovals;

impl Approver for DenyApprovals {
    fn approve(&self, _request: ApprovalRequest) -> BoxFuture<'static, bool> {
        Box::pin(async { false })
    }
}

/// The directory the agent works in: the nearest ancestor of `cwd` with `.agent-smith/config.toml`, else the
/// nearest with `.git`, else `cwd` itself.
pub fn find_workspace_root(cwd: &Path) -> PathBuf {
    let cwd = dunce::canonicalize(cwd).unwrap_or_else(|_| cwd.to_owned());
    if let Some((root, _)) = smith_config::find_project(&cwd) {
        return root;
    }
    cwd.ancestors()
        .find(|d| d.join(".git").exists())
        .map_or_else(|| cwd.clone(), Path::to_path_buf)
}

#[cfg(test)]
mod speed_tests {
    use std::time::{Duration, Instant};

    use super::Speed;

    #[test]
    fn speed_counts_from_the_first_output() {
        let sent = Instant::now();
        let first = sent + Duration::from_millis(800);
        let done = first + Duration::from_secs(2);
        let speed = Speed::measure(sent, Some(first), done, 41).expect("speed");
        assert_eq!(speed.first_token_ms, 800);
        assert!((speed.tokens_per_second.expect("rate") - 20.0).abs() < 1e-9);
        // No usage reported: the wait is still known.
        assert_eq!(
            Speed::measure(sent, Some(first), done, 0).and_then(|s| s.tokens_per_second),
            None
        );
        assert_eq!(Speed::measure(sent, None, done, 41), None);
    }
}
