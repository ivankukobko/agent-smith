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

use crate::rewind::{PromptMark, RewindPoint, Rewound};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::context::{ContextBudget, request_bytes};
use crate::goal::{Claim, Goal, GoalOutcome, GoalReport, GoalState, check_passed, claim, tail};
use crate::stuck::{StuckDetector, Verdict};
use crate::{AgentEvent, ApprovalRequest, Approver, CoreError, StopReason, TurnReport};

/// What writing input to the prompt cache costs, as a multiple of the input price: Anthropic's for the default
/// five-minute cache, the only one smith asks for (and Anthropic the only provider that reports cache writes).
const CACHE_WRITE_PRICE_FACTOR: f64 = 1.25;

/// Price per million tokens, for cost limits.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Price {
    pub input_usd_per_mtok: f64,
    pub output_usd_per_mtok: f64,
    /// Input read from the prompt cache; `None`: the input price.
    pub cached_input_usd_per_mtok: Option<f64>,
    /// Other prices for a request with a long prompt.
    pub long_context: Option<smith_config::LongContextPrice>,
}

impl Price {
    /// What one request cost.
    fn cost(&self, usage: Usage) -> f64 {
        let (input, output, cached) = match self.long_context {
            Some(long) if usage.input_tokens > long.above_input_tokens => (
                long.input_usd_per_mtok,
                long.output_usd_per_mtok,
                long.cached_input_usd_per_mtok,
            ),
            _ => (
                self.input_usd_per_mtok,
                self.output_usd_per_mtok,
                self.cached_input_usd_per_mtok
                    .unwrap_or(self.input_usd_per_mtok),
            ),
        };
        let cached_tokens = usage.cached_input_tokens.min(usage.input_tokens);
        let written_tokens = usage
            .cache_write_input_tokens
            .min(usage.input_tokens - cached_tokens);
        let plain_tokens = usage.input_tokens - cached_tokens - written_tokens;
        (plain_tokens as f64 * input
            + cached_tokens as f64 * cached
            + written_tokens as f64 * input * CACHE_WRITE_PRICE_FACTOR
            + usage.output_tokens as f64 * output)
            / 1_000_000.0
    }
}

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
}

/// Sent once per prompt when the model stops without answering or calling a tool.
/// Recorded after a cancelled prompt, so the model doesn't take the request up again with the next prompt.
const CANCELLED_NOTE: &str =
    "[agent-smith: the user cancelled this request. Do not continue it unless asked again.]";

const NO_ANSWER_NUDGE: &str = "[agent-smith: your last response contained no answer and no tool call. \
Answer the user's question now, based on what you have found so far.]";

/// Events in the tool output shown to frontends are cut to this many characters (the model gets the full text).
const EVENT_OUTPUT_CHARS: usize = 2000;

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
    messages: Vec<Message>,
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
    edit_guard: Option<tokio::sync::OwnedMutexGuard<()>>,
    /// Where each prompt of the conversation starts, for rewinding.
    marks: Vec<PromptMark>,
    /// What the next prompt is called in `marks` and its checkpoint, when that isn't the prompt itself.
    next_label: Option<String>,
    /// Prefix prepended to external tool call ids (events, approvals, audit, editor terminals) for subagents.
    call_id_prefix: String,
    /// Upper bound on prompt deadline inherited from a parent session (used by subagents).
    deadline_override: Option<Instant>,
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
            edit_guard: None,
            marks: Vec::new(),
            next_label: None,
            call_id_prefix: String::new(),
            deadline_override: None,
            last_context_tokens: 0,
            thinking_prefix: None,
        })
    }
}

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
            edit_guard: None,
            marks: Vec::new(),
            next_label: None,
            call_id_prefix: String::new(),
            deadline_override: None,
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
        crate::load_commands(self.workspace.root(), self.user_commands.as_deref())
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

    fn scoped_id(&self, id: &str) -> String {
        if self.call_id_prefix.is_empty() {
            id.to_owned()
        } else {
            format!("{}{id}", self.call_id_prefix)
        }
    }

    /// A tool by name: a regular one, or a deferred one (loaded or not).
    /// The `skill` tool, when `name` asks for it: this prompt has skills and no other tool takes the name.
    fn skill_tool(&self, name: &str) -> Option<Arc<dyn Tool>> {
        if name != crate::SKILL_TOOL || self.find_tool(name).is_some() {
            return None;
        }
        crate::skills::SkillTool::new(self.skills.clone()).map(|t| Arc::new(t) as Arc<dyn Tool>)
    }

    fn find_tool(&self, name: &str) -> Option<&Arc<dyn Tool>> {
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

    /// Works towards `goal` over as many prompts ("rounds") as it takes (see [`crate::Goal`]). After each
    /// round the goal is checked: the `--until` command must pass, no to-do item may be left open, and without
    /// a command the model must say it's done. If it isn't met, the next round's prompt says why. It stops
    /// when the goal is met, the model says it's blocked, a round stops early (cancel, a limit, stuck),
    /// [`crate::STALL_ROUNDS`] rounds pass without progress, or after `max_goal_rounds`.
    pub async fn run_goal(
        &mut self,
        goal: &Goal,
        on_event: &mut (dyn FnMut(AgentEvent) + Send),
        cancel: &CancellationToken,
    ) -> Result<GoalReport, CoreError> {
        if goal.check.is_some() && self.find_tool("shell").is_none() {
            return Err(CoreError::Goal(
                "--until needs the shell tool, which this session doesn't have".into(),
            ));
        }
        let max_rounds = self.config.limits.max_goal_rounds.max(1);
        let mut prompt = goal.first_prompt();
        let mut last_todos = self.todos();
        let mut last_check: Option<String> = None;
        let mut stalled = 0;
        let mut round = 0;
        loop {
            round += 1;
            let update = |state| AgentEvent::Goal {
                goal: goal.text.clone(),
                round,
                max_rounds,
                state,
            };
            on_event(update(GoalState::Working));
            self.label_next_prompt(&if round == 1 {
                goal.command()
            } else {
                format!("(goal, round {round}) {}", goal.text)
            });
            let acted_before = self.acted;
            let mut report = self.run(&prompt, on_event, cancel).await?;
            let mut progressed = self.acted > acted_before;
            let stop = |report: TurnReport, outcome: GoalOutcome, why: String| {
                (
                    update(match &outcome {
                        GoalOutcome::Met => GoalState::Met,
                        GoalOutcome::Blocked(why) => GoalState::Blocked { why: why.clone() },
                        GoalOutcome::Stopped(_) => GoalState::Stopped { why },
                    }),
                    GoalReport {
                        outcome,
                        rounds: round,
                        last: report,
                    },
                )
            };
            // The round stopped early (cancel, a limit, stuck): frontends report that from `last.stop`.
            if report.stop != StopReason::EndTurn {
                let (_, done) = stop(
                    report.clone(),
                    GoalOutcome::Stopped(report.stop),
                    String::new(),
                );
                return Ok(done);
            }
            let claimed = claim(&report.text);
            if let Claim::Blocked(why) = claimed {
                let (event, done) = stop(report, GoalOutcome::Blocked(why), String::new());
                on_event(event);
                return Ok(done);
            }
            let mut reasons = Vec::new();
            let mut short = Vec::new();
            let mut check_output = None;
            if let Some(command) = &goal.check {
                on_event(update(GoalState::Checking));
                let Some((output, passed)) = self.run_check(command, round, on_event, cancel).await
                else {
                    report.stop = StopReason::Cancelled;
                    let (_, done) = stop(
                        report,
                        GoalOutcome::Stopped(StopReason::Cancelled),
                        String::new(),
                    );
                    return Ok(done);
                };
                if !passed {
                    reasons.push(format!(
                        "`{command}` failed:
```
{}
```",
                        tail(&output, 40)
                    ));
                    short.push(format!("`{command}` failed"));
                }
                check_output = Some(without_digits(&output));
            }
            let todos = self.todos();
            let open: Vec<&str> = todos
                .iter()
                .filter(|t| t.status != smith_tools::TodoStatus::Completed)
                .map(|t| t.content.as_str())
                .collect();
            if !open.is_empty() {
                reasons.push(format!(
                    "these to-do items aren't completed: {}",
                    open.join("; ")
                ));
                short.push(format!(
                    "{} to-do {} open",
                    open.len(),
                    if open.len() == 1 { "item" } else { "items" }
                ));
            }
            if goal.check.is_none() && claimed != Claim::Done {
                reasons.push(format!(
                    "your answer didn't end with \"{}\"",
                    crate::DONE_MARK
                ));
                short.push("no \"done\" from the model".into());
            }
            if reasons.is_empty() {
                let (event, done) = stop(report, GoalOutcome::Met, String::new());
                on_event(event);
                return Ok(done);
            }
            progressed |= todos != last_todos
                || (last_check.is_some() && check_output.is_some() && check_output != last_check);
            stalled = if progressed { 0 } else { stalled + 1 };
            last_todos = todos;
            last_check = check_output;
            let ended = if stalled >= crate::STALL_ROUNDS {
                Some(StopReason::Stuck {
                    detail: format!(
                        "no progress toward the goal in {} rounds",
                        crate::STALL_ROUNDS
                    ),
                })
            } else if round >= max_rounds {
                Some(StopReason::LimitReached {
                    limit: "max_goal_rounds".into(),
                })
            } else {
                None
            };
            if let Some(reason) = ended {
                let why = format!("{reason}; still: {}", short.join(", "));
                let (event, done) = stop(report, GoalOutcome::Stopped(reason), why);
                on_event(event);
                return Ok(done);
            }
            on_event(update(GoalState::NotYet {
                why: short.join(", "),
            }));
            prompt = goal.next_prompt(round + 1, max_rounds, &reasons.join("\n"));
        }
    }

    /// Runs a goal's `--until` command with the shell tool, in its sandbox, without asking: the user gave it.
    /// The output and whether it passed; `None` when cancelled.
    async fn run_check(
        &mut self,
        command: &str,
        round: u64,
        on_event: &mut (dyn FnMut(AgentEvent) + Send),
        cancel: &CancellationToken,
    ) -> Option<(String, bool)> {
        self.run_user_command(
            command,
            format!("goal-check-{round}"),
            format!("goal check: {command}"),
            "the goal's --until command, given by the user",
            on_event,
            cancel,
        )
        .await
    }

    /// Runs the user's own check `command` (an eval task's) in the sandbox, without asking. Its output and
    /// whether it exited 0; `None` when cancelled or there's no shell tool.
    pub async fn run_check_command(
        &self,
        command: &str,
        cancel: &CancellationToken,
    ) -> Option<(String, bool)> {
        self.run_user_command(
            command,
            "check".into(),
            format!("check: {command}"),
            "the eval task's check, given by the user",
            &mut |_| {},
            cancel,
        )
        .await
    }

    /// Runs a command the user configured or typed (a goal check, a hook) with the shell tool, in its sandbox,
    /// without asking, audited and shown as a tool call. The output and whether it exited 0; `None` when
    /// cancelled or there's no shell tool.
    async fn run_user_command(
        &self,
        command: &str,
        id: String,
        title: String,
        reason: &str,
        on_event: &mut (dyn FnMut(AgentEvent) + Send),
        cancel: &CancellationToken,
    ) -> Option<(String, bool)> {
        let tool = self.find_tool("shell")?.clone();
        let id = self.scoped_id(&id);
        let input = serde_json::json!({ "command": command });
        on_event(AgentEvent::ToolCall {
            id: id.clone(),
            name: "shell".into(),
            input: input.clone(),
            title,
            activity: smith_tools::Activity::Execute,
            locations: Vec::new(),
            preview: None,
            change: None,
        });
        if let Some(audit) = &self.audit {
            let event = AuditEvent::Decision {
                input: input.clone(),
                decision: "allow".into(),
                reason: reason.into(),
                approved: None,
            };
            if let Err(e) = audit.record(&id, "shell", event) {
                let output = format!(
                    "not run: cannot write the audit log {}: {e}",
                    audit.path().display()
                );
                on_event(AgentEvent::ToolResult {
                    id,
                    name: "shell".into(),
                    is_error: true,
                    output: output.clone(),
                });
                return Some((output, false));
            }
        }
        // Like any command: one chat changes the workspace at a time (inside a prompt it may hold the lock already).
        let _guard = if self.edit_guard.is_none() {
            let lock = self.edit_lock.clone();
            match tokio::select! {
                biased;
                () = cancel.cancelled() => None,
                guard = lock.lock_owned() => Some(guard),
            } {
                Some(guard) => Some(guard),
                None => {
                    on_event(AgentEvent::ToolResult {
                        id,
                        name: "shell".into(),
                        is_error: true,
                        output: "cancelled by the user".into(),
                    });
                    return None;
                }
            }
        } else {
            None
        };
        let timeout = Duration::from_secs(self.config.limits.tool_timeout_secs);
        let started = Instant::now();
        let ran = match tokio::select! {
            biased;
            () = cancel.cancelled() => None,
            ran = tokio::time::timeout(
                timeout,
                smith_tools::CALL_ID.scope(id.clone(), tool.call(self.workspace.clone(), input)),
            ) => Some(ran),
        } {
            Some(ran) => ran,
            None => {
                on_event(AgentEvent::ToolResult {
                    id,
                    name: "shell".into(),
                    is_error: true,
                    output: "cancelled by the user".into(),
                });
                return None;
            }
        };
        let cap = usize::try_from(self.config.limits.max_tool_output_bytes).unwrap_or(usize::MAX);
        let (output, passed) = match ran {
            Err(_) => (format!("timed out after {}s", timeout.as_secs()), false),
            Ok(Ok(output)) => {
                let passed = check_passed(&output);
                (redact_and_cut(&self.redactor, output, cap), passed)
            }
            Ok(Err(e)) => (e.to_string(), false),
        };
        let output = self.redactor.redact_owned(output);
        if let Some(audit) = &self.audit {
            let event = AuditEvent::Result {
                ok: passed,
                duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                output_bytes: output.len(),
                error: (!passed).then(|| smith_tools::error_head(&output)),
            };
            if let Err(e) = audit.record(&id, "shell", event) {
                eprintln!(
                    "smith: cannot write the audit log {}: {e}",
                    audit.path().display()
                );
            }
        }
        on_event(AgentEvent::ToolResult {
            id,
            name: "shell".into(),
            is_error: !passed,
            output: clip_chars(&output, EVENT_OUTPUT_CHARS),
        });
        Some((output, passed))
    }

    /// The model's to-do list: from its latest `todo_write` call in this conversation, so it follows resuming
    /// and rewinding. Empty when it hasn't made one.
    pub fn todos(&self) -> Vec<smith_tools::Todo> {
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

    /// Runs one hook command.
    async fn run_hook(
        &self,
        event: &str,
        command: &str,
        on_event: &mut (dyn FnMut(AgentEvent) + Send),
        cancel: &CancellationToken,
    ) -> Option<(String, bool)> {
        let n = crate::hooks::next_run();
        self.run_user_command(
            command,
            format!("hook-{n}"),
            format!("{event} hook: {command}"),
            "a [[hooks]] command from the user's config",
            on_event,
            cancel,
        )
        .await
    }

    /// `before_command` hooks for a shell call: what blocks it, when one fails.
    async fn before_command_hooks(
        &self,
        input: &Value,
        on_event: &mut (dyn FnMut(AgentEvent) + Send),
        cancel: &CancellationToken,
    ) -> Option<String> {
        let command = input.get("command").and_then(Value::as_str)?;
        for hook in &self.hooks.before_command {
            let expanded = match hook.expand(&[], command) {
                Ok(cmd) => cmd,
                Err(why) => {
                    return Some(format!(
                        "blocked by the user's before_command hook `{}`: {why}",
                        hook.command
                    ));
                }
            };
            let (output, passed) = self
                .run_hook("before_command", &expanded, on_event, cancel)
                .await?;
            if !passed {
                return Some(format!(
                    "blocked by the user's before_command hook `{}`:\n{}",
                    hook.command,
                    tail(&output, crate::hooks::FEEDBACK_LINES)
                ));
            }
        }
        None
    }

    /// `after_edit` hooks for the files an edit changed: what to add to the edit's result (a failure's output,
    /// or that the hook changed the files).
    async fn after_edit_hooks(
        &self,
        paths: &[String],
        on_event: &mut (dyn FnMut(AgentEvent) + Send),
        cancel: &CancellationToken,
    ) -> String {
        let files: Vec<String> = paths
            .iter()
            .filter_map(|p| self.workspace.relative(p).ok())
            .map(|rel| rel.to_string_lossy().replace('\\', "/"))
            .collect();
        let mut notes = String::new();
        for hook in &self.hooks.after_edit {
            let matched = hook.files(&files);
            if matched.is_empty() {
                continue;
            }
            let read =
                |f: &String| std::fs::read(self.workspace.absolute(std::path::Path::new(f))).ok();
            let before: Vec<_> = matched.iter().map(|f| read(f)).collect();
            let expanded = match hook.expand(&matched, "") {
                Ok(cmd) => cmd,
                Err(why) => {
                    notes.push_str(&format!(
                        "\n\n[the user's after_edit hook `{}` skipped: {why}]",
                        hook.command
                    ));
                    continue;
                }
            };
            let Some((output, passed)) = self
                .run_hook("after_edit", &expanded, on_event, cancel)
                .await
            else {
                break;
            };
            if !passed {
                notes.push_str(&format!(
                    "\n\n[the user's after_edit hook `{}` failed:]\n{}",
                    hook.command,
                    tail(&output, crate::hooks::FEEDBACK_LINES)
                ));
            }
            let changed: Vec<&str> = matched
                .iter()
                .zip(&before)
                .filter(|(f, was)| read(f) != **was)
                .map(|(f, _)| f.as_str())
                .collect();
            if !changed.is_empty() {
                notes.push_str(&format!(
                    "\n\n[the user's after_edit hook `{}` changed {}; read again before editing]",
                    hook.command,
                    changed.join(", ")
                ));
            }
        }
        notes
    }

    /// `prompt_end` hooks when the model says it's done: what to send it back to work with, when one fails.
    async fn prompt_end_hooks(
        &self,
        on_event: &mut (dyn FnMut(AgentEvent) + Send),
        cancel: &CancellationToken,
    ) -> PromptEndOutcome {
        for hook in &self.hooks.prompt_end {
            let Some((output, passed)) = self
                .run_hook("prompt_end", &hook.command, on_event, cancel)
                .await
            else {
                return if cancel.is_cancelled() {
                    PromptEndOutcome::Cancelled
                } else {
                    PromptEndOutcome::Done
                };
            };
            if !passed {
                return PromptEndOutcome::Retry(format!(
                    "The user's prompt_end hook `{}` failed, so the work isn't done yet. Fix what it reports, \
                     then finish:\n{}",
                    hook.command,
                    tail(&output, crate::hooks::FEEDBACK_LINES)
                ));
            }
        }
        PromptEndOutcome::Done
    }

    /// Replaces the conversation with the model's summary of it, to free the context window; `focus` says
    /// what to keep especially. The to-do list stays. Earlier prompts can't be rewound to afterwards. On
    /// failure or cancellation the conversation is unchanged.
    pub async fn compact(
        &mut self,
        focus: &str,
        on_event: &mut (dyn FnMut(AgentEvent) + Send),
        cancel: &CancellationToken,
    ) -> Result<crate::Compacted, CoreError> {
        self.compact_now(focus, false, on_event, cancel).await
    }

    async fn compact_now(
        &mut self,
        focus: &str,
        automatic: bool,
        on_event: &mut (dyn FnMut(AgentEvent) + Send),
        cancel: &CancellationToken,
    ) -> Result<crate::Compacted, CoreError> {
        if self.messages.is_empty() {
            return Err(CoreError::Compact("there's nothing to compact yet".into()));
        }
        let tools = self.tool_defs();
        let system = self.config.system_prompt.clone();
        let tokens =
            |s: &Self, bytes: usize| s.budget.as_ref().map_or(bytes as u64, |b| b.tokens(bytes));
        let before_tokens = tokens(self, request_bytes(&system, &tools, &self.messages));
        // The conversation goes as a transcript in one message, with the instructions as the system prompt:
        // small models otherwise tend to summarize the instructions (the last message) instead.
        let mut transcript = crate::compact::transcript(&self.messages);
        let request_text = |t: &str| crate::compact::request_text(t, focus);
        let system = crate::compact::COMPACT_SYSTEM.to_owned();
        let mut bytes = system.len() + request_text(&transcript).len();
        if let Some(budget) = &self.budget {
            let available = budget.input_budget();
            // Leave out the start until it fits; the latest part matters most for going on.
            while budget.tokens(bytes) > available {
                let keep = transcript.len() * 4 / 5;
                if keep < 1000 {
                    return Err(CoreError::Compact(
                        "the context window is too small to summarize the conversation; start a new chat \
                         with /new"
                            .into(),
                    ));
                }
                transcript = crate::compact::latest_part(&transcript, keep);
                bytes = system.len() + request_text(&transcript).len();
            }
        }
        let request = ChatRequest {
            model: self.config.model.clone(),
            system,
            messages: vec![Message::user_text(request_text(&transcript))],
            tools: Vec::new(),
            max_output_tokens: self.config.max_output_tokens,
            effort: self.config.effort,
        };
        let mut stream = self.provider.stream(request);
        let mut summary = String::new();
        let mut usage = Usage::default();
        loop {
            let next = tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    // Whatever the provider reported so far was still billed, and the limits must see it.
                    self.add_usage(usage);
                    return Err(CoreError::Compact("cancelled; the conversation is unchanged".into()));
                }
                next = stream.next() => next,
            };
            match next {
                None => break,
                Some(Err(e)) => {
                    self.add_usage(usage);
                    return Err(e.into());
                }
                Some(Ok(StreamEvent::TextDelta(delta))) => summary.push_str(&delta),
                Some(Ok(StreamEvent::Usage(u))) => usage.add(u),
                Some(Ok(_)) => {}
            }
        }
        drop(stream);
        if let Some(budget) = &mut self.budget {
            budget.observe(bytes, usage.input_tokens);
        }
        self.add_usage(usage);
        let summary = summary.trim().to_owned();
        if summary.is_empty() {
            return Err(CoreError::Compact(
                "the model returned no summary; the conversation is unchanged".into(),
            ));
        }

        let mut compacted = vec![Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: format!("{}\n\n{summary}", crate::compact::SUMMARY_HEADER),
            }],
        }];
        // The to-do list lives in the model's latest `todo_write` call: keep that call and its result.
        let latest_todos = self
            .messages
            .iter()
            .flat_map(|m| &m.content)
            .filter_map(|block| match block {
                ContentBlock::ToolUse { id, name, .. } if name == smith_tools::TODO_TOOL => {
                    Some((id.clone(), block.clone()))
                }
                _ => None,
            })
            .next_back();
        if let Some((id, call)) = latest_todos {
            let result = self
                .messages
                .iter()
                .flat_map(|m| &m.content)
                .find(|b| matches!(b, ContentBlock::ToolResult { tool_use_id, .. } if *tool_use_id == id))
                .cloned()
                .unwrap_or(ContentBlock::ToolResult {
                    tool_use_id: id,
                    content: "ok".into(),
                    is_error: false,
                });
            compacted.push(Message {
                role: Role::Assistant,
                content: vec![call],
            });
            compacted.push(Message {
                role: Role::User,
                content: vec![result],
            });
        }
        self.messages = compacted;
        self.marks.clear();
        let after_tokens = tokens(
            self,
            request_bytes(&self.config.system_prompt, &tools, &self.messages),
        );
        self.last_context_tokens = after_tokens;
        on_event(AgentEvent::Usage {
            usage: self.usage,
            cost_usd: self.cost_usd(),
            context_tokens: after_tokens,
            context_window: self.config.context_window,
            speed: None,
        });
        Ok(crate::Compacted {
            summary,
            before_tokens,
            after_tokens,
            automatic,
        })
    }

    /// Compacts before a prompt when the conversation, with `prompt`, fills `auto_compact_at` percent of the
    /// window. Failing is only reported: old tool output gets elided instead.
    async fn compact_if_full(
        &mut self,
        prompt: &str,
        on_event: &mut (dyn FnMut(AgentEvent) + Send),
        cancel: &CancellationToken,
    ) {
        let (Some(at), Some(budget)) = (self.config.auto_compact_at, &self.budget) else {
            return;
        };
        if self.messages.is_empty() {
            return;
        }
        let bytes = request_bytes(
            &self.config.system_prompt,
            &self.tool_defs(),
            &self.messages,
        ) + prompt.len();
        let used = budget.tokens(bytes);
        let available = budget.input_budget().max(1);
        if used * 100 < available * u64::from(at) {
            return;
        }
        on_event(AgentEvent::Notice {
            message: format!(
                "the conversation fills ~{}% of the context window; compacting it first…",
                used * 100 / available
            ),
        });
        let message = match self.compact_now("", true, on_event, cancel).await {
            Ok(done) => format!(
                "compacted the conversation: ~{} → ~{} tokens (earlier prompts can't be rewound to)",
                done.before_tokens, done.after_tokens
            ),
            Err(e) => format!("couldn't compact the conversation ({e}); going on without"),
        };
        on_event(AgentEvent::Notice { message });
    }

    /// Starts a new conversation: the history goes, the totals (usage, tool calls) and loaded tools stay.
    pub fn clear(&mut self) {
        self.messages.clear();
        self.marks.clear();
    }

    /// The next prompt is shown (and rewound to) as `label`: the prompt as typed, when what's sent adds to it
    /// (attached files).
    pub fn label_next_prompt(&mut self, label: &str) {
        self.next_label = Some(label.to_owned());
    }

    /// Where each prompt starts, for saving with the conversation.
    pub fn prompt_marks(&self) -> &[PromptMark] {
        &self.marks
    }

    /// The prompts the conversation can go back to, newest first, each with the files changed since.
    pub fn rewind_points(&self) -> Vec<RewindPoint> {
        let store = self.workspace.checkpoints();
        let mut files: Vec<String> = Vec::new();
        let mut points = Vec::new();
        for (index, mark) in self.marks.iter().enumerate().rev() {
            for id in mark.checkpoints.iter().rev() {
                let Some(checkpoint) = store.and_then(|s| s.get(id)) else {
                    continue;
                };
                if checkpoint.manifest.undone {
                    continue;
                }
                for entry in checkpoint.manifest.files {
                    if !files.contains(&entry.path) {
                        files.push(entry.path);
                    }
                }
            }
            points.push(RewindPoint {
                index,
                text: mark.text.clone(),
                files: files.clone(),
            });
        }
        points
    }

    /// Goes back to before prompt `index` (see [`Session::rewind_points`]): the conversation as it was then
    /// (`conversation`), and the files the agent changed since put back (`files`). Changing files waits for no
    /// one: if another chat is changing the workspace, this fails.
    pub fn rewind(
        &mut self,
        index: usize,
        conversation: bool,
        files: bool,
    ) -> Result<Rewound, String> {
        let mark = self
            .marks
            .get(index)
            .cloned()
            .ok_or_else(|| format!("there's no prompt {index} to go back to"))?;
        let mut rewound = Rewound {
            prompt: mark.text.clone(),
            ..Rewound::default()
        };
        if files {
            let store = self.workspace.checkpoints().cloned().ok_or(
                "there are no checkpoints (no state directory), so files can't be put back",
            )?;
            let _turn = self.edit_lock.clone().try_lock_owned().map_err(|_| {
                "another chat is changing the workspace; rewind when it's done".to_owned()
            })?;
            let ids: Vec<&String> = self.marks[index..]
                .iter()
                .flat_map(|m| &m.checkpoints)
                .collect();
            for id in ids.into_iter().rev() {
                if let Some(undone) = store.undo(id, &self.workspace).map_err(|e| e.to_string())? {
                    for path in undone.restored {
                        if !rewound.restored.contains(&path) {
                            rewound.restored.push(path);
                        }
                    }
                    rewound.removed.extend(undone.removed);
                }
            }
            rewound.restored.retain(|p| !rewound.removed.contains(p));
        }
        if conversation {
            self.roll_back((mark.messages, mark.blocks));
            // Changes made by the prompts dropped here came after the prompt before them: rewinding to that one
            // later still puts them back.
            let dropped: Vec<String> = self
                .marks
                .drain(index..)
                .flat_map(|m| m.checkpoints)
                .collect();
            if let Some(before) = self.marks.last_mut() {
                before.checkpoints.extend(dropped);
            }
        }
        Ok(rewound)
    }

    /// Picks up a saved conversation: its messages replace the history. Files the model read before aren't
    /// remembered as read, so it reads them again before changing them.
    pub fn restore(&mut self, messages: Vec<Message>, marks: Vec<PromptMark>) {
        let len = messages.len();
        self.messages = messages;
        // Marks past the conversation (a file edited by hand) can't be gone back to.
        self.marks = marks.into_iter().filter(|m| m.messages <= len).collect();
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

    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    /// Session totals.
    pub fn usage(&self) -> Usage {
        self.usage
    }

    /// The input tokens of the latest request: how much of the context window the conversation fills. Zero
    /// before the first answer, and when the server doesn't report usage.
    pub fn context_tokens(&self) -> u64 {
        self.last_context_tokens
    }

    /// Spent so far; `None` while no model in this session had a price.
    pub fn cost_usd(&self) -> Option<f64> {
        self.cost.or(self.config.price.map(|_| 0.0))
    }

    fn add_usage(&mut self, usage: Usage) {
        self.usage.add(usage);
        if let Some(price) = self.config.price {
            self.cost = Some(self.cost.unwrap_or(0.0) + price.cost(usage));
        }
    }

    /// What the model is offered now: the regular tools and the deferred ones loaded so far.
    fn tool_defs(&self) -> Vec<ToolDef> {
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
        defs
    }

    /// Runs a `subagent` call: a fresh session with this one's settings (no subagents of its own) does the
    /// task; its final answer is the result. Its usage and tool calls count towards this session's, its edits
    /// join this prompt's checkpoints (so `/undo` and `/rewind` cover them), and its tool calls are shown.
    fn run_subagent<'a>(
        &'a mut self,
        id: &'a str,
        input: &'a Value,
        deadline: Instant,
        on_event: &'a mut (dyn FnMut(AgentEvent) + Send),
        cancel: &'a CancellationToken,
    ) -> futures_util::future::BoxFuture<'a, (String, bool)> {
        Box::pin(async move {
            let (description, prompt) = match crate::subagent::parse(input) {
                Ok(parsed) => parsed,
                Err(e) => return (e, true),
            };
            let mut sub = match self.template().session(self.approver.clone()) {
                Ok(sub) => sub,
                Err(e) => return (format!("couldn't start the subagent: {e}"), true),
            };
            sub.subagents = false;
            sub.call_id_prefix = format!("{}{id}/", self.call_id_prefix);
            sub.deadline_override = Some(deadline);
            if !sub.hooks.prompt_end.is_empty() {
                let mut hooks = (*sub.hooks).clone();
                hooks.prompt_end.clear();
                sub.hooks = Arc::new(hooks);
            }
            sub.config
                .system_prompt
                .push_str(crate::subagent::SUBAGENT_NOTE);
            sub.usage = self.usage;
            sub.cost = self.cost;
            sub.tool_calls = self.tool_calls;
            sub.acted = self.acted;
            // The subagent takes the workspace lock itself when it changes something.
            self.edit_guard = None;
            let parent_context_tokens = self.last_context_tokens;
            let mut forward = |event: AgentEvent| match event {
                AgentEvent::ToolCall {
                    id,
                    name,
                    input,
                    title,
                    activity,
                    locations,
                    preview,
                    change,
                } => on_event(AgentEvent::ToolCall {
                    id,
                    name,
                    input,
                    title: format!("{description} › {title}"),
                    activity,
                    locations,
                    preview,
                    change,
                }),
                delta @ AgentEvent::ToolOutputDelta { .. }
                | delta @ AgentEvent::ToolResult { .. } => on_event(delta),
                AgentEvent::Notice { message } => on_event(AgentEvent::Notice {
                    message: format!("subagent ({description}): {message}"),
                }),
                AgentEvent::Usage {
                    usage,
                    cost_usd,
                    context_window,
                    speed,
                    ..
                } => on_event(AgentEvent::Usage {
                    usage,
                    cost_usd,
                    context_tokens: parent_context_tokens,
                    context_window,
                    speed,
                }),
                // Its text, thinking and to-do list stay its own.
                _ => {}
            };
            let result = sub.run(&prompt, &mut forward, cancel).await;
            self.usage = sub.usage;
            self.cost = sub.cost;
            self.tool_calls = sub.tool_calls;
            self.acted = sub.acted;
            let checkpoints: Vec<String> = sub
                .marks
                .iter()
                .flat_map(|m| m.checkpoints.clone())
                .collect();
            if let Some(mark) = self.marks.last_mut() {
                mark.checkpoints.extend(checkpoints);
                // Start a fresh parent checkpoint so any subsequent parent edits record *after*
                // the subagent's checkpoints in chronological order for rewind.
                if let Some(next_cp) = self.workspace.begin_checkpoint(&mark.text) {
                    mark.checkpoints.push(next_cp);
                }
            }
            match result {
                Ok(report) => {
                    let text = report.text.trim();
                    let text = if text.is_empty() {
                        "(the subagent finished without a report)"
                    } else {
                        text
                    };
                    if report.stop == StopReason::EndTurn {
                        (text.to_owned(), false)
                    } else {
                        (
                            format!("(the subagent stopped: {})\n{text}", report.stop),
                            true,
                        )
                    }
                }
                Err(e) => (format!("the subagent failed: {e}"), true),
            }
        })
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
        let skills = self.skills();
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
        let checkpoint = self.workspace.begin_checkpoint(&label);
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
            // Snapshot messages before turn-1 context trimming so a failed or unfit first request restores
            // the original history intact instead of leaving trimmed messages behind.
            let pre_turn1_messages = if turns == 0 && self.budget.is_some() {
                Some(self.messages.clone())
            } else {
                None
            };
            let request_size = match self.fit_context(&tool_defs, on_event) {
                Ok(size) => size,
                Err(stop) => {
                    // Nothing was sent for this prompt: take it back, so the session stays usable.
                    if turns == 0 {
                        if let Some(orig) = pre_turn1_messages {
                            self.messages = orig;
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
                messages: self.messages.clone(),
                tools: tool_defs.clone(),
                max_output_tokens: self.config.max_output_tokens,
                effort: self.config.effort,
            };
            let sent = std::time::Instant::now();
            let mut first_output = None;
            let mut stream = self.provider.stream(request);
            let mut text = String::new();
            let mut calls: Vec<(String, String, Value)> = Vec::new();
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
                    Ok(Some(Err(e))) => {
                        // What the provider reported before failing was still billed, and the limits must see it.
                        self.add_usage(std::mem::take(&mut step_usage));
                        // A provider that checks reasoning blocks against the conversation refused one: send
                        // the conversation again without any (removing all of them is always accepted).
                        if !thinking_retried && is_thinking_rejection(&e) && self.has_thinking() {
                            thinking_retried = true;
                            self.strip_thinking();
                            turns -= 1;
                            on_event(AgentEvent::Notice {
                                message: "the provider refused the model's earlier reasoning; sending the \
                                          conversation again without it"
                                    .into(),
                            });
                            continue 'run;
                        }
                        // Leave history as it was before a failed first request, so the prompt can be retried.
                        if turns == 1 {
                            if let Some(orig) = pre_turn1_messages {
                                self.messages = orig;
                            }
                            self.take_back_prompt(rollback);
                        }
                        return Err(e.into());
                    }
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
                                calls.push((id, name, input))
                            }
                            StreamEvent::Thinking(block) => thinking.push(block),
                            StreamEvent::Usage(u) => step_usage.add(u),
                            StreamEvent::Finish(reason) => finish = Some(reason),
                        }
                    }
                }
            }
            drop(stream);
            if let Some(budget) = &mut self.budget {
                budget.observe(request_size, step_usage.input_tokens);
            }
            self.add_usage(step_usage);
            self.last_context_tokens = step_usage.input_tokens;
            on_event(AgentEvent::Usage {
                usage: self.usage,
                cost_usd: self.cost_usd(),
                context_tokens: step_usage.input_tokens,
                context_window: self.config.context_window,
                speed: crate::Speed::measure(
                    sent,
                    first_output,
                    std::time::Instant::now(),
                    step_usage.output_tokens,
                ),
            });

            if timed_out || cancelled {
                // Keep whatever text arrived; drop half-received tool calls (they never ran).
                if !text.trim().is_empty() {
                    self.messages.push(Message {
                        role: Role::Assistant,
                        content: vec![ContentBlock::Text { text: text.clone() }],
                    });
                    last_text = text;
                }
                break if cancelled {
                    StopReason::Cancelled
                } else {
                    StopReason::LimitReached {
                        limit: "max_duration_secs".into(),
                    }
                };
            }

            let mut content = Vec::new();
            // Reasoning goes first, as the model wrote it, and only with something it led to: a turn of nothing
            // but reasoning is dropped (removing trailing reasoning is always accepted).
            if !text.trim().is_empty() || !calls.is_empty() {
                content.append(&mut thinking);
            }
            if !text.trim().is_empty() {
                content.push(ContentBlock::Text { text: text.clone() });
            }
            for (id, name, input) in &calls {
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
            last_text = text;
            // Repeated text goes with the turn's first tool result.
            let mut text_verdict = if calls.is_empty() {
                Verdict::Ok
            } else {
                stuck.observe_text(&last_text)
            };

            if calls.is_empty() && last_text.trim().is_empty() {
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
                if nudged_for_answer {
                    on_event(AgentEvent::Notice {
                        message: format!("{message}; giving up"),
                    });
                    break StopReason::EndTurn;
                }
                nudged_for_answer = true;
                on_event(AgentEvent::Notice {
                    message: format!("{message}; asking it to answer"),
                });
                self.push_user_text(NO_ANSWER_NUDGE);
                continue;
            }

            if calls.is_empty() {
                if finish == Some(FinishReason::MaxTokens) {
                    on_event(AgentEvent::Notice {
                        message: format!(
                            "the answer was cut off at {} output tokens",
                            self.config.max_output_tokens
                        ),
                    });
                }
                if !self.hooks.prompt_end.is_empty() {
                    if prompt_end_retries >= crate::MAX_PROMPT_END_RETRIES {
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
                                prompt_end_retries += 1;
                                self.push_user_text(&feedback);
                                continue;
                            }
                            PromptEndOutcome::Cancelled => break StopReason::Cancelled,
                        }
                    }
                }
                break StopReason::EndTurn;
            }

            let bounds = CallBounds {
                deadline,
                timeout: Duration::from_secs(limits.tool_timeout_secs),
                output_cap: self.result_cap(calls.len(), &limits),
            };
            let mut results = Vec::with_capacity(calls.len());
            let mut stop_after = None;
            for (id, name, input) in calls {
                let (output, is_error) = if let Some(reason) = &stop_after {
                    (format!("not run: {reason}"), true)
                } else if self.tool_calls >= limits.max_tool_calls {
                    stop_after = Some(StopReason::LimitReached {
                        limit: "max_tool_calls".into(),
                    });
                    (
                        "not run: the session's max_tool_calls limit was reached".to_owned(),
                        true,
                    )
                } else {
                    self.tool_calls += 1;
                    calls_this_prompt += 1;
                    let event_id = self.scoped_id(&id);
                    let summary = self.summarize(&name, &input);
                    let preview = match self.find_tool(&name) {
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
                        name: name.clone(),
                        input: input.clone(),
                        title: summary.title.clone(),
                        activity: summary.activity,
                        locations: self.locations(&summary.paths),
                        preview: preview.clone(),
                        change,
                    });
                    let needs_lock = self
                        .find_tool(&name)
                        .is_some_and(|tool| changes_workspace(tool.kind()));
                    if needs_lock && self.edit_guard.is_none() {
                        let lock = self.edit_lock.clone();
                        self.edit_guard = match lock.clone().try_lock_owned() {
                            Ok(guard) => Some(guard),
                            Err(_) => {
                                on_event(AgentEvent::Notice {
                                    message:
                                        "waiting for another chat to finish changing the workspace"
                                            .into(),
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
                            .run_subagent(&id, &input, deadline, on_event, cancel)
                            .await;
                        if cancel.is_cancelled() {
                            stop_after = Some(StopReason::Cancelled);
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
                            r = self.execute(&event_id, &name, &summary.title, input.clone(), preview, bounds, on_event, cancel) => Some(r),
                        },
                    };
                    let executed = match executed {
                        Some((output, false))
                            if !self.hooks.after_edit.is_empty()
                                && self.find_tool(&name).map(|t| t.kind())
                                    == Some(ToolKind::Edit) =>
                        {
                            let notes = self
                                .after_edit_hooks(&summary.paths, on_event, cancel)
                                .await;
                            Some((output + &notes, false))
                        }
                        other => other,
                    };
                    // Every result, also a subagent's or an after-edit hook's, goes through the redactor.
                    let executed = executed
                        .map(|(output, is_error)| (self.redactor.redact_owned(output), is_error));
                    // Before anything is appended to the output (a stuck notice), which would hide its exit status.
                    if let Some((output, false)) = &executed
                        && self
                            .find_tool(&name)
                            .is_some_and(|t| t.kind() != ToolKind::Read)
                        && (name != "shell" || check_passed(output))
                    {
                        self.acted += 1;
                    }
                    let Some((mut output, is_error)) = executed else {
                        stop_after = Some(StopReason::Cancelled);
                        let output = "cancelled by the user".to_owned();
                        on_event(AgentEvent::ToolResult {
                            id: event_id,
                            name: name.clone(),
                            is_error: true,
                            output: output.clone(),
                        });
                        results.push(ContentBlock::ToolResult {
                            tool_use_id: id,
                            content: output,
                            is_error: true,
                        });
                        continue;
                    };
                    let verdict = stuck
                        .observe(&name, &input)
                        .or(stuck.observe_result(is_error, &output))
                        .or(std::mem::replace(&mut text_verdict, Verdict::Ok));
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
                            stop_after = Some(StopReason::Stuck { detail });
                        }
                    }
                    on_event(AgentEvent::ToolResult {
                        id: event_id,
                        name: name.clone(),
                        is_error,
                        output: clip_chars(&output, EVENT_OUTPUT_CHARS),
                    });
                    if name == smith_tools::TODO_TOOL
                        && !is_error
                        && let Ok(items) = smith_tools::parse_todos(&input)
                    {
                        on_event(AgentEvent::Todos { items });
                    }
                    (output, is_error)
                };
                results.push(ContentBlock::ToolResult {
                    tool_use_id: id,
                    content: output,
                    is_error,
                });
            }
            // Every tool call gets a result, even when stopping, so the history stays valid for the next prompt.
            self.messages.push(Message {
                role: Role::User,
                content: results,
            });
            if let Some(stop) = stop_after {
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

    /// Adds text to the conversation as the user, merging into a trailing user message (tool results) so roles
    /// keep alternating, as Anthropic requires.
    /// Undoes everything after the `(message count, content count of the last message)` taken earlier.
    /// Takes back the prompt just sent (nothing was answered): its messages and its mark.
    fn take_back_prompt(&mut self, rollback: (usize, usize)) {
        self.roll_back(rollback);
        self.marks.pop();
    }

    fn roll_back(&mut self, (len, last_content): (usize, usize)) {
        self.messages.truncate(len);
        if let Some(last) = self.messages.last_mut() {
            last.content.truncate(last_content);
        }
    }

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
    }

    fn has_thinking(&self) -> bool {
        self.messages
            .iter()
            .any(|m| m.content.iter().any(ContentBlock::is_thinking))
    }

    fn fit_context(
        &mut self,
        tools: &[ToolDef],
        on_event: &mut (dyn FnMut(AgentEvent) + Send),
    ) -> Result<usize, StopReason> {
        let bytes = request_bytes(&self.config.system_prompt, tools, &self.messages);
        let Some(budget) = &self.budget else {
            return Ok(bytes);
        };
        let available = budget.input_budget();
        let before = budget.tokens(bytes);
        if before <= available {
            return Ok(bytes);
        }
        let (trimmed, bytes) = budget.make_room(&mut self.messages, bytes);
        let after = budget.tokens(bytes);
        if trimmed.results + trimmed.inputs + trimmed.texts + trimmed.images > 0 {
            // Earlier messages changed, which invalidates the reasoning that came after them.
            strip_thinking(&mut self.messages);
            let mut what = Vec::new();
            if trimmed.images > 0 {
                what.push(format!("removed {} old image(s)", trimmed.images));
            }
            if trimmed.results > 0 {
                what.push(format!("elided {} old tool result(s)", trimmed.results));
            }
            if trimmed.inputs > 0 {
                what.push(format!("elided {} old tool input(s)", trimmed.inputs));
            }
            if trimmed.texts > 0 {
                what.push(format!("shortened {} old message(s)", trimmed.texts));
            }
            on_event(AgentEvent::Notice {
                message: format!(
                    "{} to fit the context window (~{before} → ~{after} of {available} input tokens)",
                    what.join(" and ")
                ),
            });
        }
        if after <= available {
            return Ok(bytes);
        }
        on_event(AgentEvent::Notice {
            message: format!(
                "the conversation no longer fits the model's context window (~{after} tokens, {available} available \
                 of {}); start a new session, or ask for less at once",
                budget.window()
            ),
        });
        Err(StopReason::LimitReached {
            limit: "context_window".into(),
        })
    }

    /// Largest tool result to keep when a turn made `calls` calls.
    fn result_cap(&self, calls: usize, limits: &Limits) -> usize {
        let configured = usize::try_from(limits.max_tool_output_bytes).unwrap_or(usize::MAX);
        self.budget
            .as_ref()
            .map_or(configured, |b| configured.min(b.result_cap(calls)))
    }

    fn summarize(&self, name: &str, input: &Value) -> smith_tools::CallSummary {
        if let Some(skill) = self.skill_tool(name) {
            return skill.summarize(input);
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
    #[allow(clippy::too_many_arguments)]
    async fn execute(
        &self,
        id: &str,
        name: &str,
        title: &str,
        input: Value,
        preview: Option<String>,
        bounds: CallBounds,
        on_event: &mut (dyn FnMut(AgentEvent) + Send),
        cancel: &CancellationToken,
    ) -> (String, bool) {
        if self.deferred.iter().any(|t| t.name() == name)
            && !crate::tool_search::is_loaded(&self.loaded, name)
        {
            return (
                format!("tool {name:?} is not loaded yet; load it with tool_search first"),
                true,
            );
        }
        let skill_tool = self.skill_tool(name);
        let Some(tool) = self.find_tool(name).or(skill_tool.as_ref()) else {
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
            Err(e) => return (e.to_string(), true),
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
            if let Err(e) = audit.record(id, name, event) {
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
            Ok(Ok(output)) => (
                redact_and_cut(&self.redactor, output, bounds.output_cap),
                false,
            ),
            Ok(Err(e)) => (e.to_string(), true),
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
            if let Err(e) = audit.record(id, name, event) {
                eprintln!(
                    "smith: cannot write the audit log {}: {e}",
                    audit.path().display()
                );
            }
        }
        (output, is_error)
    }
}

enum PromptEndOutcome {
    Done,
    Retry(String),
    Cancelled,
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

/// `s` without digits: check outputs compared across rounds, ignoring timings and counts that change anyway.
fn without_digits(s: &str) -> String {
    s.chars().filter(|c| !c.is_ascii_digit()).collect()
}

/// Keeps the head and tail of an oversized tool output, marking what was cut.
fn strip_thinking(messages: &mut Vec<Message>) {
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
/// `thinking` block").
fn is_thinking_rejection(e: &smith_providers::ProviderError) -> bool {
    matches!(e, smith_providers::ProviderError::Http { status: 400, body, .. }
        if body.contains("thinking") && body.contains("signature"))
}

/// Tool output as the model may see it: secrets hidden, then cut to `cap`. In that order, because a cut through a
/// secret (a PEM block's header, say) leaves the rest of it unrecognizable to the redactor.
fn redact_and_cut(redactor: &smith_tools::Redactor, output: String, cap: usize) -> String {
    truncate_middle(redactor.redact_owned(output), cap)
}

pub(crate) fn truncate_middle(s: String, max: usize) -> String {
    if s.len() <= max {
        return s;
    }
    let floor = |mut i: usize| {
        while !s.is_char_boundary(i) {
            i -= 1;
        }
        i
    };
    let head_end = floor(max * 2 / 3);
    let tail_start = floor(s.len() - (max - max * 2 / 3));
    let tail_start = tail_start.max(head_end);
    format!(
        "{}\n[... {} bytes omitted: output is limited to {max} bytes; ask for less, e.g. a line range ...]\n{}",
        &s[..head_end],
        tail_start - head_end,
        &s[tail_start..]
    )
}

fn clip_chars(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_owned(),
    }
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
        let out = redact_and_cut(&smith_tools::Redactor::default(), output, 200);
        assert!(!out.contains("secretsecret"), "{out}");
    }

    #[test]
    fn truncate_middle_keeps_head_and_tail() {
        assert_eq!(truncate_middle("short".into(), 10), "short");
        let s: String = (0..100)
            .map(|i| char::from(b'a' + (i % 26) as u8))
            .collect();
        let t = truncate_middle(s.clone(), 30);
        assert!(t.starts_with(&s[..20]), "{t}");
        assert!(t.ends_with(&s[90..]), "{t}");
        assert!(t.contains("[... 70 bytes omitted"), "{t}");
        let multibyte = "é".repeat(50);
        let t = truncate_middle(multibyte, 31);
        assert!(t.contains("omitted"));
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
