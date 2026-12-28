//! One conversation with a model, and the loop that runs a prompt to completion.

use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use serde_json::Value;
use smith_config::{ApprovalMode, Limits};
use smith_policy::{Decision, Policy, ToolKind};
use smith_providers::{
    ChatRequest, ContentBlock, FinishReason, LlmProvider, Message, Role, StreamEvent, ToolDef,
    Usage,
};
use smith_tools::{AuditEvent, AuditLog, Tool, Workspace};

use crate::rewind::PromptMark;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::context::ContextBudget;
use crate::goal::check_passed;
use crate::stuck::{StuckDetector, Verdict};
use crate::{AgentEvent, ApprovalRequest, Approver, CoreError, StopReason, TurnReport};

mod compaction;
mod goal;
mod hooks;
mod rewind;
mod subagents;
mod usage;

use hooks::PromptEndOutcome;

pub use usage::Price;

#[derive(Debug, Clone)]
pub struct SessionConfig {
    /// Model name as the provider knows it.
    pub model: String,
    pub system_prompt: String,
    pub limits: Limits,
    pub max_output_tokens: u32,
    /// Tokens the model takes in, input and output together. Requests are kept inside it by eliding old tool
    /// output; `None` turns that off.
    pub context_window: Option<u64>,
    /// Unknown price (e.g. local models) means cost is not tracked and `max_cost_usd` is not enforced.
    pub price: Option<Price>,
    /// How hard the model thinks; `None` leaves the model's default.
    pub effort: Option<smith_config::Effort>,
    /// Compact the conversation before a prompt when it fills this percentage of the context window; `None`:
    /// only on [`Session::compact`].
    pub auto_compact_at: Option<u8>,
    /// When a prompt's conversation no longer fits the window even after old tool output is elided, compact it
    /// and go on instead of stopping. Slow on a local model, but better than ending the work.
    pub compact_when_full: bool,
    /// Automatic compaction packs the earlier turns into notes smith builds itself, with no model call, and is
    /// checked before every request rather than only before a prompt (see [`crate::Session::compact`] for the
    /// summary the model writes).
    pub pack: bool,
    /// In a goal, each round after the first works on one to-do item in a fresh context seeded with notes
    /// (`[harness] step_mode = "goal"`; see [`crate::Session::run_goal`]).
    pub fresh_steps: bool,
}

/// When a goal's round with fresh steps ends early, on a successful `todo_write`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RoundEnd {
    /// The planning round: once the list is written.
    ListWritten,
    /// A step: once its item is marked completed, or the model moves on to another of the goal's open items
    /// without it.
    ItemDone {
        item: String,
        /// The goal's other open items.
        others: Vec<String>,
    },
}

impl RoundEnd {
    fn reached(&self, todo_input: &Value) -> bool {
        match self {
            Self::ListWritten => true,
            Self::ItemDone { item, others } => {
                let Ok(todos) = smith_tools::parse_todos(todo_input) else {
                    return false;
                };
                let started = |t: &smith_tools::Todo| t.status != smith_tools::TodoStatus::Pending;
                // A small model often doesn't mark the item done, but writes a list without it that starts the
                // next one: carried on, the step runs into that item in the same context. The item stays open
                // on the goal's list, so it comes round again if it isn't done.
                match todos
                    .iter()
                    .find(|t| crate::goal::same_item(&t.content, item))
                {
                    Some(t) => t.status == smith_tools::TodoStatus::Completed,
                    None => todos.iter().any(|t| {
                        started(t) && others.iter().any(|o| crate::goal::same_item(&t.content, o))
                    }),
                }
            }
        }
    }
}

/// Times one prompt may compact because the conversation stopped fitting (see `compact_when_full`).
const MAX_FULL_COMPACTIONS: u32 = 3;

/// Sent once per prompt when the model stops without answering or calling a tool.
/// Recorded after a cancelled prompt, so the model doesn't take the request up again with the next prompt.
const CANCELLED_NOTE: &str =
    "[agent-smith: the user cancelled this request. Do not continue it unless asked again.]";

const NO_ANSWER_NUDGE: &str = "[agent-smith: your last response contained no answer and no tool call. \
Answer the user's question now, based on what you have found so far.]";

/// Events in the tool output shown to frontends are cut to this many characters (the model gets the full text).
pub(super) const EVENT_OUTPUT_CHARS: usize = 2000;

#[derive(Debug)]
pub struct Session {
    provider: Arc<dyn LlmProvider>,
    tools: Vec<Arc<dyn Tool>>,
    /// Tools left out of requests until `tool_search` loads them.
    deferred: Vec<Arc<dyn Tool>>,
    loaded: crate::tool_search::Loaded,
    workspace: Arc<Workspace>,
    policy: Arc<Policy>,
    approver: Arc<dyn Approver>,
    config: SessionConfig,
    /// The whole conversation. Trimming and compaction leave it alone and change `view` instead.
    messages: Vec<Message>,
    /// What the model is sent in place of the start of `messages`, once trimming or compaction has run.
    view: Option<crate::ContextView>,
    usage: Usage,
    /// Spent so far, priced request by request (prices can depend on a request's size).
    cost: Option<f64>,
    tool_calls: u64,
    /// Successful calls that act rather than read (a `shell` call only when its command exited 0), for goal
    /// mode's progress check. Counted here from the whole output: the result events carry a clipped copy that
    /// can lose the exit status at the end.
    acted: u64,
    budget: Option<ContextBudget>,
    audit: Option<Arc<AuditLog>>,
    /// Hides secrets in tool output before the model, the audit log or a frontend sees it.
    redactor: Arc<smith_tools::Redactor>,
    /// Shared by sibling sessions (chats on one workspace): a prompt takes it before its first call that can
    /// change the workspace and keeps it to the end, so only one chat changes files or runs commands at a time.
    edit_lock: Arc<tokio::sync::Mutex<()>>,
    /// `<user config>/commands`, for custom commands (the project's are under the workspace).
    user_commands: Option<std::path::PathBuf>,
    /// `<user config>/skills`, for the user's skills (the project's are under the workspace).
    user_skills: Option<std::path::PathBuf>,
    /// The skills found when the current prompt started.
    skills: Arc<crate::Skills>,
    hooks: Arc<crate::Hooks>,
    /// Asks the model's local server what context it has loaded; with the window the config set, if it did.
    context_probe: Option<(Arc<dyn crate::ContextProbe>, Option<u64>)>,
    /// Offer the `subagent` tool (never to a subagent).
    subagents: bool,
    /// Starts sessions for the `spawn_session` tool, which is offered only while this is set. Only a frontend
    /// sets it, per session: a sibling, a template's session and a subagent never inherit it.
    spawner: Option<Arc<dyn crate::SessionSpawner>>,
    edit_guard: Option<tokio::sync::OwnedMutexGuard<()>>,
    /// Where each prompt of the conversation starts, for rewinding.
    marks: Vec<PromptMark>,
    /// What the next prompt is called in `marks` and its checkpoint, when that isn't the prompt itself.
    next_label: Option<String>,
    /// Prefix prepended to external tool call ids (events, approvals, audit, editor terminals) for subagents.
    call_id_prefix: String,
    /// Upper bound on prompt deadline inherited from a parent session (used by subagents).
    deadline_override: Option<Instant>,
    /// End the prompt early, when the model has done what a goal's round with fresh steps is for: small
    /// models otherwise go on through every item (see [`Session::run_goal`]).
    end_round_on: Option<RoundEnd>,
    /// During a goal with fresh steps, the to-do list so far: each list the model writes is merged into it,
    /// because a small model starting an item fresh often writes a list of just that item (see [`Session::todos`]).
    goal_list: Option<Vec<smith_tools::Todo>>,
    /// Last reported context token count (kept intact while a subagent reports its own usage).
    last_context_tokens: u64,
    /// Model, system prompt and tools of the last request: thinking blocks are valid only while these stay the
    /// same (and earlier messages unchanged), so they are dropped when any of them changes.
    thinking_prefix: Option<u64>,
}

/// A session's settings without its conversation: makes new sibling sessions (see [`Session::sibling`]).
#[derive(Debug, Clone)]
pub struct SessionTemplate {
    provider: Arc<dyn LlmProvider>,
    tools: Vec<Arc<dyn Tool>>,
    deferred: Vec<Arc<dyn Tool>>,
    workspace: Arc<Workspace>,
    policy: Arc<Policy>,
    config: SessionConfig,
    audit: Option<Arc<AuditLog>>,
    redactor: Arc<smith_tools::Redactor>,
    edit_lock: Arc<tokio::sync::Mutex<()>>,
    user_commands: Option<std::path::PathBuf>,
    user_skills: Option<std::path::PathBuf>,
    hooks: Arc<crate::Hooks>,
    context_probe: Option<(Arc<dyn crate::ContextProbe>, Option<u64>)>,
    subagents: bool,
}

impl SessionTemplate {
    /// A new, empty session with these settings, asking `approver`.
    pub fn session(&self, approver: Arc<dyn Approver>) -> std::io::Result<Session> {
        let loaded: crate::tool_search::Loaded = Arc::default();
        let mut tools: Vec<Arc<dyn Tool>> = self
            .tools
            .iter()
            .filter(|t| t.name() != crate::tool_search::NAME)
            .cloned()
            .collect();
        if !self.deferred.is_empty() {
            tools.push(Arc::new(crate::tool_search::ToolSearch::new(
                &self.deferred,
                loaded.clone(),
            )));
        }
        Ok(Session {
            provider: self.provider.clone(),
            tools,
            deferred: self.deferred.clone(),
            loaded,
            workspace: Arc::new(self.workspace.sibling()?),
            policy: self.policy.clone(),
            approver,
            config: self.config.clone(),
            messages: Vec::new(),
            view: None,
            usage: Usage::default(),
            cost: None,
            tool_calls: 0,
            acted: 0,
            budget: self
                .config
                .context_window
                .map(|w| ContextBudget::new(w, self.config.max_output_tokens)),
            audit: self.audit.clone(),
            redactor: self.redactor.clone(),
            edit_lock: self.edit_lock.clone(),
            user_commands: self.user_commands.clone(),
            user_skills: self.user_skills.clone(),
            skills: Arc::default(),
            hooks: self.hooks.clone(),
            context_probe: self.context_probe.clone(),
            subagents: self.subagents,
            spawner: None,
            edit_guard: None,
            marks: Vec::new(),
            next_label: None,
            call_id_prefix: String::new(),
            deadline_override: None,
            end_round_on: None,
            goal_list: None,
            last_context_tokens: 0,
            thinking_prefix: None,
        })
    }
}

/// Room left under the result cap for what a paged tool adds after its page ("lines 1-140 of 2711; continue
/// with offset 141").
const PAGE_FOOTER_BYTES: usize = 200;

/// Whether calls of this kind can change the workspace (and so take the edit lock).
fn changes_workspace(kind: ToolKind) -> bool {
    matches!(
        kind,
        ToolKind::Edit | ToolKind::Execute | ToolKind::External
    )
}

impl Session {
    pub fn new(
        provider: Arc<dyn LlmProvider>,
        tools: Vec<Arc<dyn Tool>>,
        workspace: Arc<Workspace>,
        policy: Arc<Policy>,
        approver: Arc<dyn Approver>,
        config: SessionConfig,
    ) -> Self {
        let budget = config
            .context_window
            .map(|w| ContextBudget::new(w, config.max_output_tokens));
        Self {
            provider,
            tools,
            deferred: Vec::new(),
            loaded: Arc::default(),
            workspace,
            policy,
            approver,
            config,
            messages: Vec::new(),
            view: None,
            usage: Usage::default(),
            cost: None,
            tool_calls: 0,
            acted: 0,
            budget,
            audit: None,
            redactor: Arc::default(),
            edit_lock: Arc::default(),
            user_commands: None,
            user_skills: None,
            skills: Arc::default(),
            hooks: Arc::default(),
            context_probe: None,
            subagents: false,
            spawner: None,
            edit_guard: None,
            marks: Vec::new(),
            next_label: None,
            call_id_prefix: String::new(),
            deadline_override: None,
            end_round_on: None,
            goal_list: None,
            last_context_tokens: 0,
            thinking_prefix: None,
        }
    }

    /// Another session on the same workspace, for a second chat: same model, tools, policy, audit log and
    /// checkpoints, an empty conversation, and its own record of which files it has read. The two share the
    /// edit lock, so their changes to the workspace take turns.
    pub fn sibling(&self, approver: Arc<dyn Approver>) -> std::io::Result<Self> {
        self.template().session(approver)
    }

    /// What [`Session::sibling`] copies, to make siblings later without this session (say, while it runs a
    /// prompt).
    pub fn template(&self) -> SessionTemplate {
        SessionTemplate {
            provider: self.provider.clone(),
            tools: self.tools.clone(),
            deferred: self.deferred.clone(),
            workspace: self.workspace.clone(),
            policy: self.policy.clone(),
            config: self.config.clone(),
            audit: self.audit.clone(),
            redactor: self.redactor.clone(),
            edit_lock: self.edit_lock.clone(),
            user_commands: self.user_commands.clone(),
            user_skills: self.user_skills.clone(),
            hooks: self.hooks.clone(),
            context_probe: self.context_probe.clone(),
            subagents: self.subagents,
        }
    }

    /// Reads the user's custom commands from `dir` (`<user config>/commands`).
    #[must_use]
    pub fn with_user_commands(mut self, dir: Option<std::path::PathBuf>) -> Self {
        self.user_commands = dir;
        self
    }

    /// Where the user's skills are (`<user config>/skills`); the project's are always read.
    #[must_use]
    pub fn with_user_skills(mut self, dir: Option<std::path::PathBuf>) -> Self {
        self.user_skills = dir;
        self
    }

    /// The skills the model can load (read again at the start of every prompt).
    pub fn skills(&self) -> crate::Skills {
        crate::load_skills(self.workspace.root(), self.user_skills.as_deref())
    }

    /// Takes turns changing the workspace with every other session holding this lock, instead of with the
    /// siblings of this one only.
    #[must_use]
    pub fn with_edit_lock(mut self, lock: Arc<tokio::sync::Mutex<()>>) -> Self {
        self.edit_lock = lock;
        self
    }

    /// Offers the `spawn_session` tool, starting sessions through `spawner`: the model can open another session
    /// (a folder, a git worktree) that works on its own. Every start asks the user first.
    #[must_use]
    pub fn with_spawner(mut self, spawner: Arc<dyn crate::SessionSpawner>) -> Self {
        self.spawner = Some(spawner);
        self
    }

    /// Offers the `subagent` tool: the model can hand self-contained tasks to a helper with a fresh context.
    #[must_use]
    pub fn with_subagents(mut self, on: bool) -> Self {
        self.subagents = on;
        self
    }

    /// Runs `hooks` (from `[[hooks]]`) at their points of the agent's work.
    #[must_use]
    pub fn with_hooks(mut self, hooks: crate::Hooks) -> Self {
        self.hooks = Arc::new(hooks);
        self
    }

    /// The custom slash commands for this workspace, read from disk now (so new files show up at once).
    pub fn custom_commands(&self) -> crate::Commands {
        self.commands_reader()()
    }

    /// [`Session::custom_commands`], to run on another thread.
    pub fn commands_reader(&self) -> impl FnOnce() -> crate::Commands + Send + use<> {
        let (root, user) = (
            self.workspace.root().to_path_buf(),
            self.user_commands.clone(),
        );
        move || crate::load_commands(&root, user.as_deref())
    }

    /// Starts a checkpoint of the workspace's files, labelled `label`; its id.
    async fn begin_checkpoint(&self, label: &str) -> Option<String> {
        let (workspace, label) = (self.workspace.clone(), label.to_owned());
        tokio::task::spawn_blocking(move || workspace.begin_checkpoint(&label))
            .await
            .ok()
            .flatten()
    }

    /// Records every tool call's decision and outcome in `log`. A call whose decision can't be recorded
    /// doesn't run.
    #[must_use]
    pub fn with_audit(mut self, log: Arc<AuditLog>) -> Self {
        self.audit = Some(log);
        self
    }

    /// Hides secrets in tool output with `redactor` (by default: known token formats).
    #[must_use]
    pub fn with_redactor(mut self, redactor: smith_tools::Redactor) -> Self {
        self.redactor = Arc::new(redactor);
        self
    }

    /// The redactor this session applies to tool output, so a frontend can redact text it sends to the model.
    pub fn redactor(&self) -> Arc<smith_tools::Redactor> {
        self.redactor.clone()
    }

    /// Offers `tools` on demand: they are left out of requests until the model finds them with a
    /// `tool_search` tool, which is added. Loaded tools stay for the rest of the session.
    #[must_use]
    pub fn with_deferred_tools(mut self, tools: Vec<Arc<dyn Tool>>) -> Self {
        if tools.is_empty() {
            return self;
        }
        self.deferred.extend(tools);
        self.tools.retain(|t| t.name() != crate::tool_search::NAME);
        let search = crate::tool_search::ToolSearch::new(&self.deferred, self.loaded.clone());
        self.tools.push(Arc::new(search));
        self
    }

    pub(super) fn scoped_id(&self, id: &str) -> String {
        if self.call_id_prefix.is_empty() {
            id.to_owned()
        } else {
            format!("{}{id}", self.call_id_prefix)
        }
    }

    /// A tool by name: a regular one, or a deferred one (loaded or not).
    /// The `skill` tool, when `name` asks for it: this prompt has skills and no other tool takes the name.
    /// The `spawn_session` tool, when `name` asks for it and this session has a spawner.
    fn spawn_tool(&self, name: &str) -> Option<Arc<dyn Tool>> {
        if name != crate::SPAWN_TOOL || self.find_tool(name).is_some() {
            return None;
        }
        let spawner = self.spawner.clone()?;
        Some(Arc::new(crate::spawn::SpawnTool::new(spawner)))
    }

    fn skill_tool(&self, name: &str) -> Option<Arc<dyn Tool>> {
        if name != crate::SKILL_TOOL || self.find_tool(name).is_some() {
            return None;
        }
        crate::skills::SkillTool::new(self.skills.clone()).map(|t| Arc::new(t) as Arc<dyn Tool>)
    }

    pub(super) fn find_tool(&self, name: &str) -> Option<&Arc<dyn Tool>> {
        self.tools
            .iter()
            .chain(&self.deferred)
            .find(|t| t.name() == name)
    }

    pub fn audit(&self) -> Option<&AuditLog> {
        self.audit.as_deref()
    }

    pub fn workspace(&self) -> &Arc<Workspace> {
        &self.workspace
    }

    /// Switches the model for the next prompts. The conversation stays: history holds no provider-specific
    /// blocks (thinking isn't kept), so any model can carry it on.
    /// The new model's server, if local, is asked again through [`Session::set_context_probe`].
    pub fn switch_model(&mut self, provider: Arc<dyn LlmProvider>, config: SessionConfig) {
        self.provider = provider;
        // What was sent was fitted to the old model's window and cached by its server: the new one gets the whole
        // conversation, trimmed anew if it has to be.
        self.view = None;
        self.budget = match (&self.budget, config.context_window) {
            (Some(b), Some(w)) => Some(b.resized(w, config.max_output_tokens)),
            (None, Some(w)) => Some(ContextBudget::new(w, config.max_output_tokens)),
            (_, None) => None,
        };
        self.config = config;
        self.context_probe = None;
    }

    /// Asks `probe` before each prompt what context the model is loaded with, and uses that as the context
    /// window: the server's figure is what the model can actually see. `configured` is the window the config
    /// set, which the notices compare it with.
    pub fn set_context_probe(
        &mut self,
        probe: Arc<dyn crate::ContextProbe>,
        configured: Option<u64>,
    ) {
        self.context_probe = Some((probe, configured));
    }

    /// Uses `tokens` as the context window from now on (the model was just loaded with it).
    pub fn set_context_window(&mut self, tokens: u64) {
        // Fitted to the old window: a larger one gets back what was trimmed, a smaller one is trimmed anew.
        if self.config.context_window != Some(tokens) {
            self.view = None;
        }
        self.config.context_window = Some(tokens);
        self.budget = Some(match &self.budget {
            Some(b) => b.resized(tokens, self.config.max_output_tokens),
            None => ContextBudget::new(tokens, self.config.max_output_tokens),
        });
    }

    /// See [`Session::set_context_probe`].
    #[must_use]
    pub fn with_context_probe(
        mut self,
        probe: Arc<dyn crate::ContextProbe>,
        configured: Option<u64>,
    ) -> Self {
        self.set_context_probe(probe, configured);
        self
    }

    /// Fits the window to the context the model is loaded with (see [`crate::ContextProbe`]), saying so when it
    /// changes.
    async fn check_loaded_context(&mut self, on_event: &mut (dyn FnMut(AgentEvent) + Send)) {
        let Some((probe, configured)) = self.context_probe.clone() else {
            return;
        };
        let loaded = tokio::time::timeout(Duration::from_secs(3), probe.loaded_context())
            .await
            .ok()
            .flatten();
        // Not loaded (or no answer): keep what we have; the server will load it as it did before.
        let Some(loaded) = loaded else {
            return;
        };
        // The server's figure is the real limit, larger or smaller than the config's.
        let window = loaded.tokens;
        let current = self.config.context_window;
        if current == Some(window) {
            return;
        }
        // What this session sent was fitted to the old window. (A view restored with the conversation stays: nothing
        // was sent yet, and the server may still hold what it computed for it.)
        if self.last_context_tokens > 0 {
            self.view = None;
        }
        self.config.context_window = Some(window);
        self.budget = Some(match &self.budget {
            Some(b) => b.resized(window, self.config.max_output_tokens),
            None => ContextBudget::new(window, self.config.max_output_tokens),
        });
        let model = &self.config.model;
        let server = &loaded.server;
        let message = match configured {
            Some(c) if loaded.tokens < c => {
                let mut m = format!(
                    "{server} has {model} loaded with a {} token context, less than the {c} in the config, so \
                     the conversation is kept within {}",
                    loaded.tokens, loaded.tokens
                );
                if let Some(hint) = &loaded.reload_hint {
                    m.push_str(&format!(". To use {c}: {hint}"));
                }
                m
            }
            Some(c) if loaded.tokens > c => format!(
                "{server} has {model} loaded with a {} token context, more than the {c} in the config: using {}",
                loaded.tokens, loaded.tokens
            ),
            Some(c) => {
                format!("{server} has {model} loaded with the {c} token context the config sets")
            }
            None => format!(
                "{server} has {model} loaded with a {} token context: using that as the context window",
                loaded.tokens
            ),
        };
        on_event(AgentEvent::Notice { message });
    }

    /// Changes the approval mode for the next tool calls, with the system prompt that describes it.
    pub fn set_approval(&mut self, approval: ApprovalMode, system_prompt: String) {
        self.policy = Arc::new((*self.policy).clone().with_approval(approval));
        self.config.system_prompt = system_prompt;
    }

    pub fn approval(&self) -> ApprovalMode {
        self.policy.approval()
    }

    /// The model's to-do list: from its latest `todo_write` call in this conversation, so it follows resuming
    /// and rewinding. Empty when it hasn't made one. During a goal with fresh steps, that list merged into the
    /// goal's list, so items the model left out stay on it.
    pub fn todos(&self) -> Vec<smith_tools::Todo> {
        let latest = self.latest_todos();
        match &self.goal_list {
            Some(list) => crate::goal::merge_todos(list, latest),
            None => latest,
        }
    }

    /// The goal's merged to-do list for packed notes, when there is one.
    pub(crate) fn goal_todos(&self) -> Option<Vec<smith_tools::Todo>> {
        self.goal_list.is_some().then(|| self.todos())
    }

    /// The list from the model's latest `todo_write` call, as it wrote it.
    pub(crate) fn latest_todos(&self) -> Vec<smith_tools::Todo> {
        self.messages
            .iter()
            .rev()
            .flat_map(|m| m.content.iter().rev())
            .find_map(|block| match block {
                ContentBlock::ToolUse { name, input, .. } if name == smith_tools::TODO_TOOL => {
                    smith_tools::parse_todos(input).ok()
                }
                _ => None,
            })
            .unwrap_or_default()
    }

    /// Sets how hard the model thinks from the next request on; `None` goes back to the model's default.
    pub fn set_effort(&mut self, effort: Option<smith_config::Effort>) {
        self.config.effort = effort;
    }

    pub fn config(&self) -> &SessionConfig {
        &self.config
    }

    /// Adds `text` to the conversation for the model to see with the next prompt (say, a command the user ran).
    pub fn add_context(&mut self, text: &str) {
        self.push_user_text(text);
    }

    /// The title frontends show for a call of tool `name` with `input`.
    pub fn call_title(&self, name: &str, input: &Value) -> String {
        self.summarize(name, input).title
    }

    /// How frontends show a call of tool `name` with `input`: its title, activity and the absolute paths it
    /// touches (as in [`AgentEvent::ToolCall`]), say when replaying a saved conversation.
    pub fn describe_call(
        &self,
        name: &str,
        input: &Value,
    ) -> (String, smith_tools::Activity, Vec<std::path::PathBuf>) {
        let summary = self.summarize(name, input);
        let locations = self.locations(&summary.paths);
        (summary.title, summary.activity, locations)
    }

    /// The whole conversation, as it happened: trimming and compaction change only what is sent (see
    /// [`Session::context_view`]).
    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    /// What is sent in place of the start of the conversation since trimming or compaction last ran, for saving
    /// with it. `None` when the whole conversation is sent.
    pub fn context_view(&self) -> Option<&crate::ContextView> {
        self.view.as_ref()
    }

    /// The messages the next request carries: the view, then whatever the conversation gained since.
    pub(super) fn sent_messages(&self) -> Vec<Message> {
        self.view
            .as_ref()
            .and_then(|v| v.project(&self.messages))
            .unwrap_or_else(|| self.messages.clone())
    }

    /// What fills the context window, by category, as the next request would carry it (see
    /// [`ContextBreakdown`]). Reads what the session holds: no request is made and nothing changes.
    pub fn context_breakdown(&self) -> crate::ContextBreakdown {
        use crate::breakdown::{Inputs, ToolClass, breakdown};
        let class = |name: &str| {
            if name == crate::SKILL_TOOL {
                return ToolClass::Skill;
            }
            let external = self
                .tools
                .iter()
                .chain(&self.deferred)
                .find(|t| t.name() == name)
                .is_some_and(|t| {
                    matches!(t.kind(), ToolKind::External | ToolKind::RemoteAutoApproved)
                });
            if external {
                ToolClass::Mcp
            } else {
                ToolClass::Builtin
            }
        };
        let tools: Vec<(ToolDef, ToolClass)> = self
            .tool_defs()
            .into_iter()
            .map(|def| {
                let class = class(&def.name);
                (def, class)
            })
            .collect();
        let deferred: Vec<ToolDef> = self
            .deferred
            .iter()
            .filter(|t| !crate::tool_search::is_loaded(&self.loaded, t.name()))
            .map(|t| ToolDef {
                name: t.name().to_owned(),
                description: t.description().to_owned(),
                input_schema: t.input_schema(),
            })
            .collect();
        breakdown(&Inputs {
            system: &self.config.system_prompt,
            tools: &tools,
            deferred: &deferred,
            messages: &self.sent_messages(),
            budget: self.budget.as_ref(),
            reported: self.last_context_tokens,
            auto_compact_at: self.config.auto_compact_at,
        })
    }

    /// What the model is offered now: the regular tools and the deferred ones loaded so far.
    pub(super) fn tool_defs(&self) -> Vec<ToolDef> {
        let mut defs: Vec<ToolDef> = self
            .tools
            .iter()
            .chain(
                self.deferred
                    .iter()
                    .filter(|t| crate::tool_search::is_loaded(&self.loaded, t.name())),
            )
            .map(|t| ToolDef {
                name: t.name().to_owned(),
                description: t.description().to_owned(),
                input_schema: t.input_schema(),
            })
            .collect();
        if self.subagents {
            defs.push(crate::subagent::tool_def());
        }
        defs.extend(self.skills.tool_def());
        if let Some(tool) = self.spawn_tool(crate::SPAWN_TOOL) {
            defs.push(ToolDef {
                name: tool.name().to_owned(),
                description: tool.description().to_owned(),
                input_schema: tool.input_schema(),
            });
        }
        defs
    }

    /// Runs one user prompt until the model answers without tool calls, a limit is hit, the stuck detector
    /// gives up, or `cancel` fires.
    ///
    /// Cancel through the token rather than by dropping the future: the token stops the model stream or the
    /// running tool, records what happened in the history and returns [`StopReason::Cancelled`], so the session
    /// can take another prompt. A dropped future can leave a tool call without its result in the history.
    pub async fn run(
        &mut self,
        prompt: &str,
        on_event: &mut (dyn FnMut(AgentEvent) + Send),
        cancel: &CancellationToken,
    ) -> Result<TurnReport, CoreError> {
        self.run_with_images(prompt, Vec::new(), on_event, cancel)
            .await
    }

    /// [`Session::run`] with images the user attached (made with [`ContentBlock::image`]), sent before the
    /// prompt's text.
    pub async fn run_with_images(
        &mut self,
        prompt: &str,
        images: Vec<ContentBlock>,
        on_event: &mut (dyn FnMut(AgentEvent) + Send),
        cancel: &CancellationToken,
    ) -> Result<TurnReport, CoreError> {
        let result = self.run_prompt(prompt, images, on_event, cancel).await;
        self.edit_guard = None;
        result
    }

    async fn run_prompt(
        &mut self,
        prompt: &str,
        images: Vec<ContentBlock>,
        on_event: &mut (dyn FnMut(AgentEvent) + Send),
        cancel: &CancellationToken,
    ) -> Result<TurnReport, CoreError> {
        self.check_loaded_context(on_event).await;
        self.compact_if_full(prompt, on_event, cancel).await;
        let (root, user) = (
            self.workspace.root().to_path_buf(),
            self.user_skills.clone(),
        );
        let skills =
            tokio::task::spawn_blocking(move || crate::load_skills(&root, user.as_deref()))
                .await
                .unwrap_or_default();
        for problem in &skills.problems {
            if !self.skills.problems.contains(problem) {
                on_event(AgentEvent::Notice {
                    message: format!("skill left out: {problem}"),
                });
            }
        }
        self.skills = Arc::new(skills);
        let started = Instant::now();
        if cancel.is_cancelled() {
            return Ok(TurnReport {
                stop: StopReason::Cancelled,
                text: String::new(),
                turns: 0,
                tool_calls: 0,
                usage: self.usage,
                cost_usd: self.cost_usd(),
                duration_ms: 0,
            });
        }
        let own_deadline = started
            .checked_add(Duration::from_secs(self.config.limits.max_duration_secs))
            .unwrap_or_else(|| started + Duration::from_secs(10 * 365 * 24 * 3600));
        let deadline = self
            .deadline_override
            .map_or(own_deadline, |d| d.min(own_deadline));
        // The prompt may be merged into a trailing user message (tool results or a note from an interrupted
        // prompt), so roles keep alternating; remember both lengths to undo it exactly.
        let rollback = (
            self.messages.len(),
            self.messages.last().map_or(0, |m| m.content.len()),
        );
        let label = self.next_label.take().unwrap_or_else(|| prompt.to_owned());
        for image in images {
            self.push_user_block(image);
        }
        self.push_user_text(prompt);
        let checkpoint = self.begin_checkpoint(&label).await;
        self.marks.push(PromptMark {
            text: label,
            messages: rollback.0,
            blocks: rollback.1,
            checkpoints: checkpoint.into_iter().collect(),
        });

        let limits = self.config.limits.clone();
        let mut tool_defs = self.tool_defs();
        let mut stuck = StuckDetector::new(limits.stuck_repeat_threshold);
        let mut turns = 0u64;
        let mut calls_this_prompt = 0u64;
        let mut last_text = String::new();
        let mut nudged_for_answer = false;
        let mut thinking_retried = false;
        let mut prompt_end_retries = 0u32;
        let mut full_compactions = 0u32;

        let stop = 'run: loop {
            if cancel.is_cancelled() {
                break StopReason::Cancelled;
            }
            if let Some(limit) = self.exhausted(&limits, turns) {
                break StopReason::LimitReached {
                    limit: limit.into(),
                };
            }
            // `tool_search` may have loaded tools in the last step.
            if !self.deferred.is_empty() {
                tool_defs = self.tool_defs();
            }
            // Reasoning is valid only with the model, system prompt and tools it was written under (after a
            // resume too: they may have changed since).
            let prefix =
                thinking_prefix(&self.config.model, &self.config.system_prompt, &tool_defs);
            if self.thinking_prefix != Some(prefix) {
                self.strip_thinking();
                self.thinking_prefix = Some(prefix);
            }
            // What was sent before this prompt, so a failed or unfit first request leaves it as it was instead
            // of trimmed for a prompt that is taken back.
            let view_before = (turns == 0).then(|| self.view.clone());
            self.pack_if_full(&tool_defs, on_event);
            let mut fitted = self.fit_context(&tool_defs, on_event);
            // Mid-prompt, a conversation that eliding can't fit any more is packed or compacted rather than ended,
            // as Codex and opencode compact: the work so far survives as notes or a summary. Not on the first
            // turn, where the prompt is taken back instead, and only a few times a prompt, so a window too small
            // for the work can't turn into a loop of summaries.
            if fitted.is_err()
                && turns > 0
                && self.config.compact_when_full
                && self.config.pack
                && full_compactions < MAX_FULL_COMPACTIONS
                && self.pack_now(on_event)
            {
                full_compactions += 1;
                fitted = self.fit_context(&tool_defs, on_event);
            }
            if fitted.is_err()
                && turns > 0
                && self.config.compact_when_full
                && full_compactions < MAX_FULL_COMPACTIONS
            {
                full_compactions += 1;
                on_event(AgentEvent::Notice {
                    message: "the conversation no longer fits the context window; compacting it to go on…".into(),
                });
                match self.compact_now("", true, on_event, cancel).await {
                    Ok(done) => {
                        on_event(AgentEvent::Notice {
                            message: format!(
                                "compacted the conversation: ~{} → ~{} tokens",
                                done.before_tokens, done.after_tokens
                            ),
                        });
                        fitted = self.fit_context(&tool_defs, on_event);
                    }
                    Err(e) => on_event(AgentEvent::Notice {
                        message: format!("couldn't compact the conversation ({e})"),
                    }),
                }
            }
            let (sent, request_size) = match fitted {
                Ok(fitted) => fitted,
                Err(stop) => {
                    self.report_overflow(on_event);
                    // Nothing was sent for this prompt: take it back, so the session stays usable.
                    if turns == 0 {
                        if let Some(view) = view_before {
                            self.view = view;
                        }
                        self.take_back_prompt(rollback);
                    }
                    break stop;
                }
            };
            turns += 1;
            on_event(AgentEvent::TurnStarted { turn: turns });

            let request = ChatRequest {
                model: self.config.model.clone(),
                system: self.config.system_prompt.clone(),
                messages: sent,
                tools: tool_defs.clone(),
                max_output_tokens: self.config.max_output_tokens,
                effort: self.config.effort,
            };
            let sent = std::time::Instant::now();
            let mut turn = match self.stream_turn(request, deadline, on_event, cancel).await {
                Ok(turn) => turn,
                Err((e, step_usage)) => {
                    // What the provider reported before failing was still billed, and the limits must see it.
                    self.add_usage(step_usage);
                    // A provider that checks reasoning blocks against the conversation refused one: send
                    // the conversation again without any (removing all of them is always accepted).
                    if !thinking_retried && is_thinking_rejection(&e) && self.has_thinking() {
                        thinking_retried = true;
                        self.strip_thinking();
                        turns -= 1;
                        on_event(AgentEvent::Notice {
                            message:
                                "the provider refused the model's earlier reasoning; sending the \
                                      conversation again without it"
                                    .into(),
                        });
                        continue 'run;
                    }
                    // Leave history as it was before a failed first request, so the prompt can be retried.
                    if turns == 1 {
                        if let Some(view) = view_before {
                            self.view = view;
                        }
                        self.take_back_prompt(rollback);
                    }
                    return Err(e.into());
                }
            };
            if let Some(budget) = &mut self.budget {
                budget.observe(request_size, turn.step_usage.input_tokens);
            }
            self.add_usage(turn.step_usage);
            self.last_context_tokens = turn.step_usage.input_tokens;
            on_event(AgentEvent::Usage {
                usage: self.usage,
                cost_usd: self.cost_usd(),
                context_tokens: turn.step_usage.input_tokens,
                context_window: self.config.context_window,
                speed: crate::Speed::measure(
                    sent,
                    turn.first_output,
                    std::time::Instant::now(),
                    turn.step_usage.output_tokens,
                ),
            });

            if let Some(stop_reason) = turn.interrupted {
                // Keep whatever text arrived; drop half-received tool calls (they never ran).
                if !turn.text.trim().is_empty() {
                    self.messages.push(Message {
                        role: Role::Assistant,
                        content: vec![ContentBlock::Text {
                            text: turn.text.clone(),
                        }],
                    });
                    last_text = turn.text;
                }
                break stop_reason;
            }

            last_text = self.record_assistant_turn(&mut turn);
            let calls = turn.calls;
            // Repeated text goes with the turn's first tool result.
            let text_verdict = if calls.is_empty() {
                Verdict::Ok
            } else {
                stuck.observe_text(&last_text)
            };

            if calls.is_empty() {
                match self
                    .finish_no_tool_turn(
                        &last_text,
                        turn.finish,
                        turn.reasoning_chars,
                        &mut nudged_for_answer,
                        &mut prompt_end_retries,
                        on_event,
                        cancel,
                    )
                    .await
                {
                    TurnControl::Continue => continue,
                    TurnControl::Stop(reason) => break reason,
                }
            }

            let bounds = CallBounds {
                deadline,
                timeout: Duration::from_secs(limits.tool_timeout_secs),
                output_cap: self.result_cap(calls.len(), &limits),
            };
            // A page that fits the cap (with its footer) is read whole instead of being cut in the middle.
            self.workspace.set_page_bytes(self.budget.as_ref().map(|b| {
                b.page_bytes()
                    .min(bounds.output_cap.saturating_sub(PAGE_FOOTER_BYTES))
                    .max(1)
            }));
            if let Some(stop) = self
                .dispatch_tool_calls(
                    calls,
                    &limits,
                    bounds,
                    &mut stuck,
                    text_verdict,
                    &mut calls_this_prompt,
                    on_event,
                    cancel,
                )
                .await
            {
                break 'run stop;
            }
            if Instant::now() >= deadline {
                break StopReason::LimitReached {
                    limit: "max_duration_secs".into(),
                };
            }
        };

        if stop == StopReason::Cancelled {
            self.push_user_text(CANCELLED_NOTE);
        }

        Ok(TurnReport {
            stop,
            text: last_text,
            turns,
            tool_calls: calls_this_prompt,
            usage: self.usage,
            cost_usd: self.cost_usd(),
            duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        })
    }

    async fn stream_turn(
        &self,
        request: ChatRequest,
        deadline: Instant,
        on_event: &mut (dyn FnMut(AgentEvent) + Send),
        cancel: &CancellationToken,
    ) -> Result<TurnStream, (smith_providers::ProviderError, Usage)> {
        let mut first_output = None;
        let mut stream = self.provider.stream(request);
        let mut text = String::new();
        let mut calls = Vec::new();
        let mut step_usage = Usage::default();
        let mut finish = None;
        let mut timed_out = false;
        let mut cancelled = false;
        let mut reasoning_chars = 0usize;
        let mut thinking = Vec::new();
        loop {
            let next = tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    cancelled = true;
                    break;
                }
                next = tokio::time::timeout_at(deadline, stream.next()) => next,
            };
            match next {
                Err(_) => {
                    timed_out = true;
                    break;
                }
                Ok(None) => break,
                Ok(Some(Err(e))) => return Err((e, step_usage)),
                Ok(Some(Ok(event))) => {
                    if first_output.is_none()
                        && matches!(
                            event,
                            StreamEvent::TextDelta(_)
                                | StreamEvent::ReasoningDelta(_)
                                | StreamEvent::ToolCall { .. }
                        )
                    {
                        first_output = Some(std::time::Instant::now());
                    }
                    match event {
                        StreamEvent::TextDelta(delta) => {
                            text.push_str(&delta);
                            on_event(AgentEvent::TextDelta { text: delta });
                        }
                        StreamEvent::ReasoningDelta(delta) => {
                            reasoning_chars += delta.chars().count();
                            on_event(AgentEvent::ReasoningDelta { text: delta });
                        }
                        StreamEvent::ToolCall { id, name, input } => {
                            // Renamed once here, so everything after (policy, history) sees the same input.
                            let input = match self.find_tool(&name) {
                                Some(tool) => {
                                    smith_tools::canonical_args(tool.arg_aliases(), input)
                                }
                                None => input,
                            };
                            calls.push((id, name, input));
                        }
                        StreamEvent::Thinking(block) => thinking.push(block),
                        StreamEvent::Usage(u) => step_usage.add(u),
                        StreamEvent::Finish(reason) => finish = Some(reason),
                    }
                }
            }
        }
        let interrupted = if cancelled {
            Some(StopReason::Cancelled)
        } else if timed_out {
            Some(StopReason::LimitReached {
                limit: "max_duration_secs".into(),
            })
        } else {
            None
        };
        Ok(TurnStream {
            text,
            calls,
            thinking,
            step_usage,
            finish,
            reasoning_chars,
            first_output,
            interrupted,
        })
    }

    fn record_assistant_turn(&mut self, turn: &mut TurnStream) -> String {
        let mut content = Vec::new();
        // Reasoning goes first, as the model wrote it, and only with something it led to: a turn of nothing
        // but reasoning is dropped (removing trailing reasoning is always accepted).
        if !turn.text.trim().is_empty() || !turn.calls.is_empty() {
            content.append(&mut turn.thinking);
        }
        if !turn.text.trim().is_empty() {
            content.push(ContentBlock::Text {
                text: turn.text.clone(),
            });
        }
        for (id, name, input) in &turn.calls {
            content.push(ContentBlock::ToolUse {
                id: id.clone(),
                name: name.clone(),
                input: input.clone(),
            });
        }
        if !content.is_empty() {
            self.messages.push(Message {
                role: Role::Assistant,
                content,
            });
        }
        std::mem::take(&mut turn.text)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "handles empty-answer nudge and prompt_end hooks with explicit loop counters"
    )]
    async fn finish_no_tool_turn(
        &mut self,
        last_text: &str,
        finish: Option<FinishReason>,
        reasoning_chars: usize,
        nudged_for_answer: &mut bool,
        prompt_end_retries: &mut u32,
        on_event: &mut (dyn FnMut(AgentEvent) + Send),
        cancel: &CancellationToken,
    ) -> TurnControl {
        if last_text.trim().is_empty() {
            // Local models in particular sometimes stop after thinking, or when their context fills up.
            let why = match &finish {
                Some(FinishReason::MaxTokens) => {
                    "it hit a token limit (often the server's context window)".to_owned()
                }
                Some(other) => format!("finish reason: {other:?}"),
                None => "the stream ended without a finish reason".to_owned(),
            };
            let thought = if reasoning_chars > 0 {
                format!(" after {reasoning_chars} characters of reasoning")
            } else {
                String::new()
            };
            let message = format!("the model returned no answer{thought} ({why})");
            if *nudged_for_answer {
                on_event(AgentEvent::Notice {
                    message: format!("{message}; giving up"),
                });
                return TurnControl::Stop(StopReason::EndTurn);
            }
            *nudged_for_answer = true;
            on_event(AgentEvent::Notice {
                message: format!("{message}; asking it to answer"),
            });
            self.push_user_text(NO_ANSWER_NUDGE);
            return TurnControl::Continue;
        }

        if finish == Some(FinishReason::MaxTokens) {
            on_event(AgentEvent::Notice {
                message: format!(
                    "the answer was cut off at {} output tokens",
                    self.config.max_output_tokens
                ),
            });
        }
        if !self.hooks.prompt_end.is_empty() {
            if *prompt_end_retries >= crate::MAX_PROMPT_END_RETRIES {
                on_event(AgentEvent::Notice {
                    message: format!(
                        "the prompt_end hooks still fail after {} tries; stopping",
                        crate::MAX_PROMPT_END_RETRIES
                    ),
                });
            } else {
                match self.prompt_end_hooks(on_event, cancel).await {
                    PromptEndOutcome::Done => {}
                    PromptEndOutcome::Retry(feedback) => {
                        *prompt_end_retries += 1;
                        self.push_user_text(&feedback);
                        return TurnControl::Continue;
                    }
                    PromptEndOutcome::Cancelled => {
                        return TurnControl::Stop(StopReason::Cancelled);
                    }
                }
            }
        }
        TurnControl::Stop(StopReason::EndTurn)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "dispatches a turn's tool calls while preserving sequential execution and rollback invariants"
    )]
    async fn dispatch_tool_calls(
        &mut self,
        calls: Vec<(String, String, Value)>,
        limits: &Limits,
        bounds: CallBounds,
        stuck: &mut StuckDetector,
        text_verdict: Verdict,
        calls_this_prompt: &mut u64,
        on_event: &mut (dyn FnMut(AgentEvent) + Send),
        cancel: &CancellationToken,
    ) -> Option<StopReason> {
        let mut results = Vec::with_capacity(calls.len());
        let todo_inputs: Vec<Option<Value>> = calls
            .iter()
            .map(|(_, name, input)| (name == smith_tools::TODO_TOOL).then(|| input.clone()))
            .collect();
        let mut state = CallState {
            stuck,
            text_verdict,
            stop_after: None,
        };
        for (id, name, input) in calls {
            let (output, is_error) = if let Some(reason) = &state.stop_after {
                (format!("not run: {reason}"), true)
            } else if self.tool_calls >= limits.max_tool_calls {
                state.stop_after = Some(StopReason::LimitReached {
                    limit: "max_tool_calls".into(),
                });
                (
                    "not run: the session's max_tool_calls limit was reached".to_owned(),
                    true,
                )
            } else {
                self.tool_calls += 1;
                *calls_this_prompt += 1;
                self.run_single_tool_call(
                    PendingCall {
                        id: &id,
                        name: &name,
                        input,
                        bounds,
                    },
                    &mut state,
                    on_event,
                    cancel,
                )
                .await
            };
            results.push(ContentBlock::ToolResult {
                tool_use_id: id,
                content: output,
                is_error,
            });
        }
        let round_done = self.end_round_on.as_ref().is_some_and(|end| {
            results.iter().zip(&todo_inputs).any(|(result, input)| {
                let (
                    Some(input),
                    ContentBlock::ToolResult {
                        is_error: false, ..
                    },
                ) = (input, result)
                else {
                    return false;
                };
                end.reached(input)
            })
        });
        // Every tool call gets a result, even when stopping, so the history stays valid for the next prompt.
        self.messages.push(Message {
            role: Role::User,
            content: results,
        });
        state
            .stop_after
            .or(round_done.then_some(StopReason::EndTurn))
    }

    async fn run_single_tool_call(
        &mut self,
        call: PendingCall<'_>,
        state: &mut CallState<'_>,
        on_event: &mut (dyn FnMut(AgentEvent) + Send),
        cancel: &CancellationToken,
    ) -> (String, bool) {
        let PendingCall {
            id,
            name,
            input,
            bounds,
        } = call;
        let event_id = self.scoped_id(id);
        let summary = self.summarize(name, &input);
        let preview = match self.find_tool(name) {
            Some(tool) => tokio::select! {
                biased;
                () = cancel.cancelled() => None,
                p = tokio::time::timeout(
                    Duration::from_secs(5),
                    tool.preview(self.workspace.clone(), input.clone()),
                ) => p.ok().flatten(),
            },
            None => None,
        };
        let (preview, change) = match preview {
            Some(p) => (Some(p.diff), p.change),
            None => (None, None),
        };
        on_event(AgentEvent::ToolCall {
            id: event_id.clone(),
            name: name.to_owned(),
            input: input.clone(),
            title: summary.title.clone(),
            activity: summary.activity,
            locations: self.locations(&summary.paths),
            preview: preview.clone(),
            change,
        });
        let needs_lock = self
            .find_tool(name)
            .is_some_and(|tool| changes_workspace(tool.kind()));
        if needs_lock && self.edit_guard.is_none() {
            let lock = self.edit_lock.clone();
            self.edit_guard = match lock.clone().try_lock_owned() {
                Ok(guard) => Some(guard),
                Err(_) => {
                    on_event(AgentEvent::Notice {
                        message: "waiting for another chat to finish changing the workspace".into(),
                    });
                    // Cancelled while waiting: the call below sees it and stops.
                    tokio::select! {
                        biased;
                        () = cancel.cancelled() => None,
                        guard = lock.lock_owned() => Some(guard),
                    }
                }
            };
        }
        let subagent = if name == crate::SUBAGENT_TOOL && self.subagents {
            let done = self
                .audited_subagent(
                    id,
                    &input,
                    bounds.deadline,
                    bounds.output_cap,
                    on_event,
                    cancel,
                )
                .await;
            if cancel.is_cancelled() {
                state.stop_after = Some(StopReason::Cancelled);
            }
            Some(done)
        } else {
            None
        };
        let executed = match subagent {
            Some(done) => Some(done),
            None => tokio::select! {
                biased;
                () = cancel.cancelled() => None,
                r = self.execute(
                    ToolCall {
                        id: &event_id,
                        name,
                        title: &summary.title,
                        input: input.clone(),
                        preview,
                    },
                    bounds,
                    on_event,
                    cancel,
                ) => Some(r),
            },
        };
        let executed = match executed {
            Some((output, false))
                if !self.hooks.after_edit.is_empty()
                    && self.find_tool(name).map(|t| t.kind()) == Some(ToolKind::Edit) =>
            {
                let notes = self
                    .after_edit_hooks(&summary.paths, on_event, cancel)
                    .await;
                // The edit is done and keeps its result, but nothing comes after it.
                if cancel.is_cancelled() {
                    state.stop_after = Some(StopReason::Cancelled);
                }
                Some((output + &notes, false))
            }
            other => other,
        };
        // Every result, also a subagent's or an after-edit hook's, goes through the redactor.
        let executed =
            executed.map(|(output, is_error)| (self.redactor.redact_owned(output), is_error));
        // Before anything is appended to the output (a stuck notice), which would hide its exit status.
        if let Some((output, false)) = &executed
            && self
                .find_tool(name)
                .is_some_and(|t| t.kind() != ToolKind::Read)
            && (name != "shell" || check_passed(output))
        {
            self.acted += 1;
        }
        let Some((mut output, is_error)) = executed else {
            state.stop_after = Some(StopReason::Cancelled);
            let output = "cancelled by the user".to_owned();
            on_event(AgentEvent::ToolResult {
                id: event_id,
                name: name.to_owned(),
                is_error: true,
                output: output.clone(),
            });
            return (output, true);
        };
        let verdict = state
            .stuck
            .observe(name, &input)
            .or(state.stuck.observe_result(name, is_error, &output))
            .or(std::mem::replace(&mut state.text_verdict, Verdict::Ok));
        match verdict {
            Verdict::Ok => {}
            Verdict::Nudge(message) => {
                on_event(AgentEvent::Notice {
                    message: message.clone(),
                });
                output.push_str(&format!(
                    "\n\n[agent-smith: {message}. Doing it again will not change the result. Try a \
                     different approach, or answer with what you have.]"
                ));
            }
            Verdict::GiveUp(detail) => {
                state.stop_after = Some(StopReason::Stuck { detail });
            }
        }
        on_event(AgentEvent::ToolResult {
            id: event_id,
            name: name.to_owned(),
            is_error,
            output: smith_util::truncate_chars(&output, EVENT_OUTPUT_CHARS),
        });
        if name == smith_tools::TODO_TOOL
            && !is_error
            && let Ok(items) = smith_tools::parse_todos(&input)
        {
            on_event(AgentEvent::Todos { items });
        }
        (output, is_error)
    }

    /// Adds text to the conversation as the user, merging into a trailing user message (tool results) so roles
    /// keep alternating, as Anthropic requires.
    fn push_user_text(&mut self, text: &str) {
        self.push_user_block(ContentBlock::Text {
            text: text.to_owned(),
        });
    }

    fn push_user_block(&mut self, block: ContentBlock) {
        match self.messages.last_mut() {
            Some(last) if last.role == Role::User => last.content.push(block),
            _ => self.messages.push(Message {
                role: Role::User,
                content: vec![block],
            }),
        }
    }

    /// The first exhausted limit checked before each model request, if any.
    fn exhausted(&self, limits: &Limits, turns: u64) -> Option<&'static str> {
        if turns >= limits.max_turns {
            return Some("max_turns");
        }
        if self.usage.total() >= limits.max_tokens {
            return Some("max_tokens");
        }
        if self.cost_usd().is_some_and(|c| c >= limits.max_cost_usd) {
            return Some("max_cost_usd");
        }
        None
    }

    /// Makes sure the next request fits the context window, trimming old history if needed. Returns the
    /// request's estimated size in bytes, or the stop reason when it cannot fit.
    /// Removes every reasoning block from the conversation, which providers always accept, unlike blocks whose
    /// conversation or model changed.
    fn strip_thinking(&mut self) {
        strip_thinking(&mut self.messages);
        if let Some(view) = &mut self.view {
            strip_thinking(&mut view.sent);
            // Messages of nothing but reasoning are gone from both, so the view may no longer line up.
            if view.project(&self.messages).is_none() {
                self.view = None;
            }
        }
    }

    fn has_thinking(&self) -> bool {
        self.sent_messages()
            .iter()
            .any(|m| m.content.iter().any(ContentBlock::is_thinking))
    }

    fn summarize(&self, name: &str, input: &Value) -> smith_tools::CallSummary {
        if let Some(skill) = self.skill_tool(name) {
            return skill.summarize(input);
        }
        if let Some(spawn) = self.spawn_tool(name) {
            return spawn.summarize(input);
        }
        if name == crate::SUBAGENT_TOOL && self.subagents {
            let what = crate::subagent::parse(input).map_or_else(|_| "?".to_owned(), |(d, _)| d);
            return smith_tools::CallSummary::new(
                format!("Subagent: {what}"),
                smith_tools::Activity::Other,
            );
        }
        match self.find_tool(name) {
            Some(tool) => tool.summarize(input),
            None => smith_tools::CallSummary::new(name, smith_tools::Activity::Other),
        }
    }

    /// Absolute paths for a call's (model-given) paths; ones outside the workspace are left out.
    fn locations(&self, paths: &[String]) -> Vec<std::path::PathBuf> {
        paths
            .iter()
            .filter_map(|p| self.workspace.relative(p).ok())
            .map(|rel| self.workspace.absolute(&rel))
            .collect()
    }

    /// Runs one tool call through policy, approval, before-command hooks, timeout and output truncation.
    async fn execute(
        &self,
        call: ToolCall<'_>,
        bounds: CallBounds,
        on_event: &mut (dyn FnMut(AgentEvent) + Send),
        cancel: &CancellationToken,
    ) -> (String, bool) {
        let ToolCall {
            id,
            name,
            title,
            input,
            preview,
        } = call;
        if self.deferred.iter().any(|t| t.name() == name)
            && !crate::tool_search::is_loaded(&self.loaded, name)
        {
            return (
                format!("tool {name:?} is not loaded yet; load it with tool_search first"),
                true,
            );
        }
        let skill_tool = self.skill_tool(name);
        let spawn_tool = self.spawn_tool(name);
        let Some(tool) = self
            .find_tool(name)
            .or(skill_tool.as_ref())
            .or(spawn_tool.as_ref())
        else {
            let names: Vec<_> = self.tools.iter().map(|t| t.name()).collect();
            return (
                format!(
                    "unknown tool {name:?}; available tools: {}",
                    names.join(", ")
                ),
                true,
            );
        };
        // The single choke point: the tool describes the call, the policy decides on all of it.
        let action = match tool.action(&self.workspace, &input) {
            Ok(action) => action,
            Err(e) => {
                return (
                    smith_tools::with_args_example(e.to_string(), &tool.input_schema()),
                    true,
                );
            }
        };
        let verdict = self.policy.authorize(&action);
        let (approved, deny_feedback) = match verdict.decision {
            Decision::Allow | Decision::Deny => (None, None),
            Decision::Ask => {
                let request = ApprovalRequest {
                    id: id.to_owned(),
                    tool: name.to_owned(),
                    title: title.to_owned(),
                    input: input.clone(),
                    reason: verdict.reason.clone(),
                    scope: self.policy.approval_scope(name, &action),
                    preview,
                    unsandboxed: action.unsandboxed.is_some() && self.policy.sandboxed(),
                };
                match self.approver.decide(request).await {
                    crate::ApprovalOutcome::Allow => (Some(true), None),
                    crate::ApprovalOutcome::Deny(feedback) => (
                        Some(false),
                        feedback
                            .map(|f| f.trim().to_owned())
                            .filter(|f| !f.is_empty()),
                    ),
                }
            }
        };
        if let Some(audit) = &self.audit {
            let decision = match verdict.decision {
                Decision::Allow => "allow",
                Decision::Ask => "ask",
                Decision::Deny => "deny",
            };
            let event = AuditEvent::Decision {
                input: input.clone(),
                decision: decision.into(),
                reason: verdict.reason.clone(),
                approved,
            };
            if let Err(e) = record(audit, id, name, event).await {
                return (
                    format!(
                        "not run: cannot write the audit log {}: {e}",
                        audit.path().display()
                    ),
                    true,
                );
            }
        }
        match (verdict.decision, approved) {
            (Decision::Deny, _) => return (format!("denied by policy: {}", verdict.reason), true),
            (_, Some(false)) => {
                let message = match deny_feedback {
                    Some(feedback) => format!("not approved by user: {feedback}"),
                    None => format!("not approved ({})", verdict.reason),
                };
                return (message, true);
            }
            _ => {}
        }
        // Run `before_command` hooks only after policy and approval allow the command, so denied or
        // read-only commands can never trigger hook execution.
        if name == "shell"
            && !self.hooks.before_command.is_empty()
            && let Some(why) = self.before_command_hooks(&input, on_event, cancel).await
        {
            return (why, true);
        }
        let budget = bounds
            .timeout
            .min(bounds.deadline.saturating_duration_since(Instant::now()));
        let started = Instant::now();
        let (live_tx, mut live_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let sink: smith_tools::OutputSink = Arc::new(move |chunk: &str| {
            let _ = live_tx.send(chunk.to_owned());
        });
        let call = tokio::time::timeout(
            budget,
            smith_tools::CALL_ID.scope(
                id.to_owned(),
                smith_tools::OUTPUT_SINK.scope(sink, tool.call(self.workspace.clone(), input)),
            ),
        );
        // Redacted here, not in the reader: a secret can straddle two chunks.
        let mut live = smith_tools::StreamRedactor::new((*self.redactor).clone());
        let ran = smith_tools::drive_live(call, &mut live_rx, |raw| {
            let text = live.push(&raw);
            if !text.is_empty() {
                on_event(AgentEvent::ToolOutputDelta {
                    id: id.to_owned(),
                    text,
                });
            }
        })
        .await;
        let rest = live.finish();
        if !rest.is_empty() {
            on_event(AgentEvent::ToolOutputDelta {
                id: id.to_owned(),
                text: rest,
            });
        }
        let (output, is_error) = match ran {
            Err(_) => (
                format!("timed out after {:.1}s", budget.as_secs_f64()),
                true,
            ),
            Ok(Ok(output)) => {
                let keep = if tool.kind() == ToolKind::Execute {
                    Keep::MostlyTail
                } else {
                    Keep::MostlyHead
                };
                (
                    redact_and_cut(&self.redactor, output, bounds.output_cap, keep),
                    false,
                )
            }
            Ok(Err(e)) => (
                smith_tools::with_args_example(e.to_string(), &tool.input_schema()),
                true,
            ),
        };
        let output = self.redactor.redact_owned(output);
        if let Some(audit) = &self.audit {
            let event = AuditEvent::Result {
                ok: !is_error,
                duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                output_bytes: output.len(),
                error: is_error.then(|| smith_tools::error_head(&output)),
            };
            // The call has already happened; a lost result line is reported but doesn't change the outcome.
            if let Err(e) = record(audit, id, name, event).await {
                eprintln!(
                    "smith: cannot write the audit log {}: {e}",
                    audit.path().display()
                );
            }
        }
        (output, is_error)
    }
}

/// Writes `event` to the audit log, away from the runtime's worker threads.
async fn record(
    audit: &Arc<AuditLog>,
    id: &str,
    name: &str,
    event: AuditEvent,
) -> std::io::Result<()> {
    let (audit, id, name) = (Arc::clone(audit), id.to_owned(), name.to_owned());
    tokio::task::spawn_blocking(move || audit.record(&id, &name, event))
        .await
        .unwrap_or_else(|e| Err(std::io::Error::other(e)))
}

struct TurnStream {
    text: String,
    calls: Vec<(String, String, Value)>,
    thinking: Vec<ContentBlock>,
    step_usage: Usage,
    finish: Option<FinishReason>,
    reasoning_chars: usize,
    first_output: Option<std::time::Instant>,
    interrupted: Option<StopReason>,
}

enum TurnControl {
    Continue,
    Stop(StopReason),
}

struct PendingCall<'a> {
    id: &'a str,
    name: &'a str,
    input: Value,
    bounds: CallBounds,
}

struct CallState<'a> {
    stuck: &'a mut StuckDetector,
    text_verdict: Verdict,
    stop_after: Option<StopReason>,
}

struct ToolCall<'a> {
    id: &'a str,
    name: &'a str,
    title: &'a str,
    input: Value,
    preview: Option<String>,
}

/// How long one tool call may run and how much of its output is kept.
#[derive(Debug, Clone, Copy)]
struct CallBounds {
    /// The prompt's deadline (`max_duration_secs`).
    deadline: Instant,
    /// `tool_timeout_secs`.
    timeout: Duration,
    output_cap: usize,
}

/// Keeps the head and tail of an oversized tool output, marking what was cut.
pub(super) fn strip_thinking(messages: &mut Vec<Message>) {
    for message in messages.iter_mut() {
        message.content.retain(|b| !b.is_thinking());
    }
    messages.retain(|m| !m.content.is_empty());
}

/// What reasoning blocks are bound to besides the messages before them: the model, the system prompt and the
/// tools.
fn thinking_prefix(model: &str, system: &str, tools: &[ToolDef]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    model.hash(&mut h);
    system.hash(&mut h);
    for tool in tools {
        tool.name.hash(&mut h);
        tool.description.hash(&mut h);
        tool.input_schema.to_string().hash(&mut h);
    }
    h.finish()
}

/// Whether a provider refused a request because of a reasoning block (Anthropic: "Invalid `signature` in
/// `thinking` block"; OpenAI: code `invalid_encrypted_content`, or a reasoning item "without its required
/// following item").
fn is_thinking_rejection(e: &smith_providers::ProviderError) -> bool {
    matches!(e, smith_providers::ProviderError::Http { status: 400, body, .. }
        if (body.contains("thinking") && body.contains("signature"))
            || body.contains("invalid_encrypted_content")
            || (body.contains("reasoning") && body.contains("required following item")))
}

/// Which end of a long tool result to keep more of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Keep {
    /// Two thirds from the start: files and search results, read from the top.
    MostlyHead,
    /// Two thirds from the end: command output, where builds and tests print their errors, their summary and
    /// the exit code last.
    MostlyTail,
}

/// Tool output as the model may see it: secrets hidden, then cut to `cap`. In that order, because a cut through a
/// secret (a PEM block's header, say) leaves the rest of it unrecognizable to the redactor.
pub(super) fn redact_and_cut(
    redactor: &smith_tools::Redactor,
    output: String,
    cap: usize,
    keep: Keep,
) -> String {
    cut_output(redactor.redact_owned(output), cap, keep)
}

/// `s` cut to about `max` bytes: its start and end, with a note in between. The cuts move to line breaks when
/// one is near, so the model doesn't see half lines.
pub(crate) fn cut_output(s: String, max: usize, keep: Keep) -> String {
    if s.len() <= max {
        return s;
    }
    let head = match keep {
        Keep::MostlyHead => max * 2 / 3,
        Keep::MostlyTail => max / 3,
    };
    let mut head_end = smith_util::floor_char_boundary(&s, head);
    if let Some(nl) = s[..head_end].rfind('\n')
        && nl >= head_end / 2
    {
        head_end = nl + 1;
    }
    let mut tail_start = smith_util::floor_char_boundary(&s, s.len() - (max - head)).max(head_end);
    let tail_len = s.len() - tail_start;
    if let Some(nl) = s[tail_start..].find('\n')
        && nl < tail_len / 2
    {
        tail_start += nl + 1;
    }
    let advice = match keep {
        Keep::MostlyHead => "ask for less, e.g. a line range",
        Keep::MostlyTail => {
            "to see it, run the command again with its output filtered, e.g. through grep"
        }
    };
    let head = &s[..head_end];
    let gap = if head.ends_with('\n') { "" } else { "\n" };
    format!(
        "{head}{gap}[... {} bytes omitted: output is limited to {max} bytes; {advice} ...]\n{}",
        tail_start - head_end,
        &s[tail_start..]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_is_redacted_before_it_is_cut() {
        let body = "MIIEowIBAAKCAQEAsecretsecretsecret".repeat(40);
        let pem =
            format!("-----BEGIN RSA PRIVATE KEY-----\n{body}\n-----END RSA PRIVATE KEY-----\n");
        // Long enough that a cut to 200 bytes drops the PEM header from the kept head.
        let output = format!("{}{pem}", "x".repeat(150));
        let out = redact_and_cut(
            &smith_tools::Redactor::default(),
            output,
            200,
            Keep::MostlyHead,
        );
        assert!(!out.contains("secretsecret"), "{out}");
    }

    #[test]
    fn cut_output_keeps_head_and_tail() {
        assert_eq!(cut_output("short".into(), 10, Keep::MostlyHead), "short");
        let s: String = (0..100)
            .map(|i| char::from(b'a' + (i % 26) as u8))
            .collect();
        let t = cut_output(s.clone(), 30, Keep::MostlyHead);
        assert!(t.starts_with(&s[..20]), "{t}");
        assert!(t.ends_with(&s[90..]), "{t}");
        assert!(t.contains("[... 70 bytes omitted"), "{t}");
        let t = cut_output(s.clone(), 30, Keep::MostlyTail);
        assert!(t.starts_with(&format!("{}\n[...", &s[..10])), "{t}");
        assert!(t.ends_with(&s[80..]), "{t}");
        let multibyte = "é".repeat(50);
        let t = cut_output(multibyte, 31, Keep::MostlyTail);
        assert!(t.contains("omitted"));
    }

    /// Builds and tests print their failures, their summary and the exit code last: a long run's output keeps
    /// mostly its end, cut at line breaks.
    #[test]
    fn command_output_keeps_mostly_its_end_in_whole_lines() {
        let lines: Vec<String> = (1..=200).map(|i| format!("line {i:03} ........")).collect();
        let output = format!("{}\nFAILED (failures=1)\n[exit code 1]", lines.join("\n"));
        let t = cut_output(output, 600, Keep::MostlyTail);
        let kept: Vec<&str> = t.lines().collect();
        assert_eq!(kept[0], "line 001 ........");
        assert!(
            kept.ends_with(&["FAILED (failures=1)", "[exit code 1]"]),
            "{t}"
        );
        let (before, after) = t.split_once("omitted").expect("a note");
        assert!(after.len() > 2 * before.len(), "{t}");
        assert!(
            kept.iter()
                .filter(|l| l.starts_with("line "))
                .all(|l| l.len() == "line 001 ........".len()),
            "{t}"
        );
    }

    #[test]
    fn price_cost() {
        let p = Price {
            input_usd_per_mtok: 3.0,
            output_usd_per_mtok: 15.0,
            ..Price::default()
        };
        let u = Usage {
            input_tokens: 1_000_000,
            output_tokens: 100_000,
            cached_input_tokens: 0,
            cache_write_input_tokens: 0,
        };
        assert!((p.cost(u) - 4.5).abs() < 1e-9);

        // Cached input at its own price; a long prompt at the long-context prices.
        let p = Price {
            input_usd_per_mtok: 1.0,
            output_usd_per_mtok: 5.0,
            cached_input_usd_per_mtok: Some(0.1),
            long_context: Some(smith_config::LongContextPrice {
                above_input_tokens: 200_000,
                input_usd_per_mtok: 2.0,
                output_usd_per_mtok: 10.0,
                cached_input_usd_per_mtok: 0.2,
            }),
        };
        let u = |input, cached| Usage {
            input_tokens: input,
            output_tokens: 100_000,
            cached_input_tokens: cached,
            cache_write_input_tokens: 0,
        };
        assert!((p.cost(u(100_000, 50_000)) - (0.05 + 0.005 + 0.5)).abs() < 1e-9);
        assert!((p.cost(u(1_000_000, 0)) - (2.0 + 1.0)).abs() < 1e-9);

        // Input written to the prompt cache costs 1.25 times the input price.
        let written = Usage {
            input_tokens: 100_000,
            output_tokens: 0,
            cached_input_tokens: 20_000,
            cache_write_input_tokens: 40_000,
        };
        // 40k plain at 1.0, 20k cached at 0.1, 40k written at 1.25.
        assert!((p.cost(written) - (0.04 + 0.002 + 0.05)).abs() < 1e-9);
    }
}

#[cfg(test)]
mod rejection_tests {
    use super::*;

    #[test]
    fn refused_reasoning_is_recognized_for_each_provider() {
        let refused = |status, body: &str| {
            is_thinking_rejection(&smith_providers::ProviderError::Http {
                status,
                body: body.into(),
                url: "https://api.example".into(),
            })
        };
        assert!(refused(400, "Invalid `signature` in `thinking` block"));
        assert!(refused(
            400,
            r#"{"error":{"message":"The encrypted content could not be verified.","code":"invalid_encrypted_content"}}"#
        ));
        assert!(refused(
            400,
            "Item 'rs_1' of type 'reasoning' was provided without its required following item."
        ));
        assert!(!refused(400, "reasoning_effort is not supported"));
        assert!(!refused(500, "invalid_encrypted_content"));
    }
}
