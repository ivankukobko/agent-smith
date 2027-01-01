//! The configuration schema. Every struct rejects unknown fields so typos are errors, not silent no-ops.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::secret::SecretRef;

/// The config format version this build understands.
pub const CONFIG_VERSION: u32 = 1;

/// Effective agent-smith configuration (`config.toml`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Config format version. Omit to mean the current version.
    pub version: u32,
    /// Model used when none is given, as `"<provider>/<model>"`, e.g. `"ollama/qwen3-coder"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    /// Other models for some of the work; the chat's own model does what has none. Each is `"<provider>/<model>"`.
    pub models: ModelsConfig,
    /// How much the agent may do without asking.
    pub approval: ApprovalMode,
    /// Model providers, keyed by a name you choose.
    pub providers: BTreeMap<String, ProviderConfig>,
    /// Hard limits per session. Enforced by the core, not the model.
    pub limits: Limits,
    /// Isolation for commands and MCP servers.
    pub sandbox: SandboxConfig,
    /// Allow / ask / deny rules.
    pub policy: PolicyConfig,
    /// MCP servers that provide extra tools, keyed by name (tools are exposed as `name__tool`).
    pub mcp_servers: BTreeMap<String, McpServerConfig>,
    /// How MCP tools reach the model, and whether editors may add servers.
    pub mcp: McpConfig,
    /// Where skills and custom commands are read from.
    pub skills: SkillsConfig,
    /// Saved conversations, for `/resume` and `smith --continue`.
    pub sessions: SessionsConfig,
    /// The local model server behind the current model, which the footer and `/model` report on.
    pub server: ServerConfig,
    pub notifications: NotificationsConfig,
    pub compaction: CompactionConfig,
    /// How smith shapes the work for the model; a model's own `harness` overrides it.
    pub harness: HarnessConfig,
    /// Offer the model a `subagent` tool: a helper agent with a fresh context for self-contained tasks (its
    /// calls are approved like the agent's own).
    pub subagents: bool,
    /// How many sessions the agent may have open at once through its `spawn_session` tool, in the terminal UI;
    /// each start still asks first. 0 turns the tool off. An untrusted project can only lower it.
    pub max_child_sessions: usize,
    /// Commands run at points of the agent's work (an untrusted project's are ignored).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hooks: Vec<HookConfig>,
    /// The search service behind the `web_search` tool; without one, the tool isn't offered. Only your own config can
    /// set this: a project's is ignored, trusted or not.
    pub web_search: WebSearchConfig,
    /// Settings for single workspaces, keyed by the folder's full path (`~/` is the home directory). Only your own
    /// config can set these: a project's are ignored, trusted or not.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub workspaces: BTreeMap<String, WorkspaceConfig>,
    /// The level of the workspace this config was loaded for, from its entry in `workspaces`. Not a setting itself.
    #[serde(skip)]
    pub level: TrustLevel,
}

/// Other models for some of the work. They get the conversation or parts of it, and are paid for like any other,
/// so an untrusted project's are ignored.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ModelsConfig {
    /// Runs subagents: it gets their task and what they read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subagent: Option<String>,
    /// Writes the summary when a conversation is compacted: it gets the conversation. `compaction.auto = "remote"`
    /// then goes by where this model runs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compact: Option<String>,
    /// Takes over in plan mode, until you leave it: it gets the conversation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
}

impl ModelsConfig {
    /// The roles that have a model: the key and the model.
    pub fn set(&self) -> impl Iterator<Item = (&'static str, &str)> {
        [
            ("subagent", &self.subagent),
            ("compact", &self.compact),
            ("plan", &self.plan),
        ]
        .into_iter()
        .filter_map(|(role, model)| Some((role, model.as_deref()?)))
    }
}

/// Where skills and custom commands are read from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SkillsConfig {
    /// Folder names to look in, in the project and in your home directory. When two have a skill of the same name,
    /// the project's wins, then `agent-smith` before `agents` before `claude`. An untrusted project can only leave
    /// some out.
    pub sources: Vec<SkillSource>,
}

impl Default for SkillsConfig {
    fn default() -> Self {
        Self {
            sources: SkillSource::ALL.to_vec(),
        }
    }
}

/// A place skills and commands are kept in.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum SkillSource {
    /// `.agent-smith/` in the project, and your smith config directory.
    AgentSmith,
    /// `.agents/skills`, which agents share.
    Agents,
    /// `.claude/skills` and `.claude/commands`.
    Claude,
}

impl SkillSource {
    /// The first one wins.
    pub const ALL: [SkillSource; 3] = [
        SkillSource::AgentSmith,
        SkillSource::Agents,
        SkillSource::Claude,
    ];
}

/// Your settings for one workspace, applied over the rest of your config.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct WorkspaceConfig {
    /// How much the agent may do here without asking.
    pub level: TrustLevel,
    /// The model to start with here.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    pub sandbox: WorkspaceSandbox,
    pub policy: WorkspacePolicy,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct WorkspaceSandbox {
    /// Writable directories for commands here, added to `sandbox.writable_roots`.
    pub writable_roots: Vec<PathBuf>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct WorkspacePolicy {
    /// Command rules here, added to `policy.commands`.
    pub commands: CommandRules,
}

/// How far you trust the agent in a workspace. A level takes away questions, and walls only where it says so.
/// Denied paths, `deny` and `ask` rules, limits, redaction, checkpoints and the audit log stay at every level.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum TrustLevel {
    /// Your usual settings.
    #[default]
    Standard,
    /// Starts in `auto` mode, and command lines smith can't check run in the sandbox without asking. Commands
    /// have no network.
    Relaxed,
    /// `relaxed`, and commands have the network and web pages are fetched without asking: commands and web pages
    /// can send anything the agent reads to the internet.
    Open,
}

impl TrustLevel {
    pub const ALL: [TrustLevel; 3] = [TrustLevel::Standard, TrustLevel::Relaxed, TrustLevel::Open];

    pub fn as_str(self) -> &'static str {
        match self {
            TrustLevel::Standard => "standard",
            TrustLevel::Relaxed => "relaxed",
            TrustLevel::Open => "open",
        }
    }

    /// What the level does, for the user.
    pub fn describe(self) -> &'static str {
        match self {
            TrustLevel::Standard => "your usual settings",
            TrustLevel::Relaxed => {
                "edits and runs sandboxed commands without asking, also ones it can't check; no network"
            }
            TrustLevel::Open => {
                "relaxed, with the network: commands and web pages can send anything the agent reads to the internet"
            }
        }
    }
}

impl fmt::Display for TrustLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for TrustLevel {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|l| l.as_str() == s)
            .ok_or_else(|| format!("unknown level {s:?}; expected standard, relaxed or open"))
    }
}

/// A command smith runs at a point of the agent's work: in the command sandbox, without asking (you wrote it),
/// under the tool timeout, recorded in the audit log and shown in the conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HookConfig {
    pub event: HookEvent,
    /// Run by the shell tool's shell. `{files}` becomes the edited files (`after_edit`), `{command}` the
    /// command about to run (`before_command`), each quoted for the shell.
    pub command: String,
    /// For `after_edit`: only when an edited file matches one of these globs (`*.rs`, `src/**/*.ts`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HookEvent {
    /// After the agent changed files. Failing (a non-zero exit) gives its output to the model with the edit's
    /// result.
    AfterEdit,
    /// Before a command of the agent's runs. Failing blocks the command and gives the output to the model.
    BeforeCommand,
    /// When the agent says it's done. Failing gives the output to the model to go on working, up to 3 times
    /// a prompt.
    PromptEnd,
}

/// Replacing the conversation with a summary when it fills the context window (`/compact` does it on demand).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct CompactionConfig {
    /// How the conversation is compacted on its own when it fills `at_percent` of the window. `remote`: models
    /// not on this machine have the model write a summary, local ones pack (a local model can take minutes to
    /// summarize a full window); `always`: a summary for every model; `pack`: every model packs, which builds
    /// notes from what smith knows (requests, to-do list, files changed and read, last commands) without asking
    /// the model; `never`: only old tool output is elided. Unless `never`, a prompt whose conversation no longer
    /// fits even after eliding is compacted mid-prompt instead of stopping.
    pub auto: AutoCompact,
    /// Compact before a prompt when the conversation fills this much of the context window, in percent.
    #[schemars(range(min = 10, max = 95))]
    pub at_percent: u8,
}

impl Default for CompactionConfig {
    fn default() -> Self {
        Self {
            auto: AutoCompact::Remote,
            at_percent: 80,
        }
    }
}

/// How smith shapes the work for the model. These trade time against quality and grant nothing, so an untrusted
/// project's are ignored as a whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct HarnessConfig {
    pub step_mode: StepMode,
}

/// A model's own `harness`: each key set here overrides `[harness]` for that model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ModelHarness {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step_mode: Option<StepMode>,
}

impl HarnessConfig {
    /// This config with a model's overrides applied.
    #[must_use]
    pub fn for_model(self, model: Option<&ModelHarness>) -> Self {
        Self {
            step_mode: model.and_then(|m| m.step_mode).unwrap_or(self.step_mode),
        }
    }
}

/// `off`: a goal (`/goal`, `smith exec --goal`) runs its rounds in one conversation. `goal`: after the first
/// round, which makes the to-do list, each round works on one to-do item in a fresh context that starts from
/// notes smith writes (the goal, the list, the files changed, the last commands), so a model with a small
/// window isn't working through the earlier items' searches and retries. The whole conversation is kept, for
/// `/rewind` and saving.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum StepMode {
    #[default]
    Off,
    Goal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum AutoCompact {
    #[default]
    Remote,
    Always,
    Pack,
    Never,
}

/// Telling you, in the terminal app, that a prompt finished or an approval is waiting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct NotificationsConfig {
    pub when: NotifyWhen,
    pub method: NotifyMethod,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum NotifyWhen {
    /// While the terminal isn't in front. Terminals that don't report focus get notified only after prompts
    /// that ran at least 20 seconds.
    #[default]
    Unfocused,
    Always,
    Never,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum NotifyMethod {
    /// A desktop notification in terminals known to show them (iTerm2, WezTerm, Ghostty, kitty), else the bell.
    #[default]
    Auto,
    /// A desktop notification by the OSC 9 escape sequence.
    Desktop,
    /// The terminal bell: a sound, a badge or a bounce, as the terminal is set up.
    Bell,
}

/// Saved conversations. They hold whatever the model read, so they are private to you (0600 on Unix) and only
/// the newest `keep` per workspace stay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SessionsConfig {
    /// Save each conversation in the state directory after every prompt.
    pub save: bool,
    /// Saved conversations kept per workspace; older ones are deleted.
    pub keep: usize,
}

impl Default for SessionsConfig {
    fn default() -> Self {
        Self {
            save: true,
            keep: 50,
        }
    }
}

/// The local model server (LM Studio, Ollama, llama.cpp on this machine): whether it is running.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ServerConfig {
    /// Seconds between checks while smith is idle. 0 turns the background check off; a failed prompt still checks.
    pub check_every: u64,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self { check_every: 10 }
    }
}

/// How MCP tools reach the model, and whether editors may add servers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct McpConfig {
    /// `auto`: offer MCP tools on demand once the servers have more than `lazy_over` of them; `eager`: send
    /// every tool's schema with every request; `lazy`: always on demand. On demand, the model gets a
    /// `tool_search` tool that finds and loads MCP tools, which saves context with many servers.
    pub tool_loading: ToolLoading,
    /// In `auto`, the number of MCP tools above which they load on demand.
    pub lazy_over: usize,
    /// Start the MCP servers an editor passes over ACP: local ones sandboxed without network, remote ones asking
    /// before each call, all pinned. A configured server of the same name wins.
    pub editor_servers: bool,
}

impl Default for McpConfig {
    fn default() -> Self {
        Self {
            tool_loading: ToolLoading::Auto,
            lazy_over: 30,
            editor_servers: true,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ToolLoading {
    #[default]
    Auto,
    Eager,
    Lazy,
}

impl ToolLoading {
    /// Strictness rank for untrusted-project narrowing: `eager` (0) < `auto` (1) < `lazy` (2).
    pub(crate) fn strictness(self) -> u8 {
        match self {
            ToolLoading::Eager => 0,
            ToolLoading::Auto => 1,
            ToolLoading::Lazy => 2,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        let mut providers = BTreeMap::new();
        providers.insert(
            "ollama".to_owned(),
            ProviderConfig {
                base_url: Some("http://localhost:11434/v1".to_owned()),
                ..ProviderConfig::new(ProviderKind::OpenaiCompatible)
            },
        );
        Self {
            version: CONFIG_VERSION,
            default_model: None,
            models: ModelsConfig::default(),
            approval: ApprovalMode::default(),
            providers,
            limits: Limits::default(),
            sandbox: SandboxConfig::default(),
            policy: PolicyConfig::default(),
            mcp_servers: BTreeMap::new(),
            mcp: McpConfig::default(),
            skills: SkillsConfig::default(),
            sessions: SessionsConfig::default(),
            server: ServerConfig::default(),
            notifications: NotificationsConfig::default(),
            compaction: CompactionConfig::default(),
            harness: HarnessConfig::default(),
            hooks: Vec::new(),
            subagents: true,
            max_child_sessions: 3,
            web_search: WebSearchConfig::default(),
            workspaces: BTreeMap::new(),
            level: TrustLevel::default(),
        }
    }
}

/// Approval modes, ordered from strictest to most permissive.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum ApprovalMode {
    /// Only read-only tools; nothing is modified or executed.
    ReadOnly,
    /// Ask before every edit and every command not allowed by a rule.
    #[default]
    Ask,
    /// Edit workspace files without asking; ask before commands.
    AutoEdit,
    /// Run without asking, inside the sandbox. Where no sandbox is active, commands still ask.
    Auto,
}

impl ApprovalMode {
    pub const ALL: [ApprovalMode; 4] = [
        ApprovalMode::ReadOnly,
        ApprovalMode::Ask,
        ApprovalMode::AutoEdit,
        ApprovalMode::Auto,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ApprovalMode::ReadOnly => "read-only",
            ApprovalMode::Ask => "ask",
            ApprovalMode::AutoEdit => "auto-edit",
            ApprovalMode::Auto => "auto",
        }
    }
}

impl fmt::Display for ApprovalMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ApprovalMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|m| m.as_str() == s)
            .ok_or_else(|| {
                let names: Vec<_> = Self::ALL.iter().map(|m| m.as_str()).collect();
                format!(
                    "unknown approval mode {s:?}; expected one of: {}",
                    names.join(", ")
                )
            })
    }
}

impl ProviderKind {
    /// Context window assumed when a model's `context_window` isn't configured. Conservative for hosted models;
    /// for local servers a common setting, since the real one depends on how the server was started.
    pub fn default_context_window(self) -> u64 {
        match self {
            ProviderKind::Anthropic | ProviderKind::Vertex => 200_000,
            ProviderKind::Openai => 128_000,
            ProviderKind::Gemini => 1_000_000,
            ProviderKind::OpenaiCompatible => 32_768,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderKind {
    Anthropic,
    Openai,
    /// Any server with an OpenAI-compatible API: Ollama, LM Studio, llama.cpp, vLLM, OpenRouter…
    OpenaiCompatible,
    Gemini,
    /// Claude on Google Cloud (Vertex AI). `base_url` names the project and location:
    /// `https://aiplatform.googleapis.com/v1/projects/<project>/locations/global`.
    Vertex,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProviderConfig {
    pub kind: ProviderKind,
    /// API base URL. Required for `openai-compatible` and `vertex`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// API key reference. Literal keys are rejected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<SecretRef>,
    /// A program that prints the key, in place of `api_key`, for keys that expire or live in a password manager:
    /// `["gcloud", "auth", "print-access-token"]`. It runs on your machine outside the sandbox, without a shell, in
    /// your home folder, and again every few minutes or when the key is refused. Only your own config can set it,
    /// never a project's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub api_key_command: Vec<String>,
    /// The header the key is sent in. Default: `x-api-key` for `anthropic`, `authorization` for the rest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_header: Option<AuthHeader>,
    /// More headers for each request, for a company's gateway: `X-Team = "search"`. Secrets are written as
    /// references: `"${env:TOKEN}"` (also inside text) or `"keyring:NAME"`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// How to sign in, in place of `api_key`. `chatgpt`, for `openai` only: use the ChatGPT plan you signed in
    /// with through `smith login chatgpt`. The built-in provider `chatgpt` has it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<ProviderAuth>,
    /// Which OpenAI API to use, for `openai` and `openai-compatible`: `chat-completions` (the default) or
    /// `responses`, which keeps the model's reasoning across tool calls (OpenAI's reasoning models; LM Studio,
    /// vLLM and Ollama serve it too).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api: Option<WireApi>,
    /// Per-model capabilities and prices, overriding built-in knowledge.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub models: BTreeMap<String, ModelInfo>,
}

impl ProviderConfig {
    /// A provider of this kind with nothing else set.
    pub fn new(kind: ProviderKind) -> Self {
        Self {
            kind,
            base_url: None,
            api_key: None,
            api_key_command: Vec::new(),
            auth_header: None,
            headers: BTreeMap::new(),
            auth: None,
            api: None,
            models: BTreeMap::new(),
        }
    }

    /// OpenAI on the user's ChatGPT plan.
    pub fn chatgpt() -> Self {
        Self {
            auth: Some(ProviderAuth::Chatgpt),
            ..Self::new(ProviderKind::Openai)
        }
    }

    /// The header the key goes in.
    pub fn key_header(&self) -> AuthHeader {
        self.auth_header.unwrap_or(match self.kind {
            ProviderKind::Anthropic => AuthHeader::XApiKey,
            _ => AuthHeader::Authorization,
        })
    }

    /// Whether it can't work without a key: hosted APIs need one, unless a gateway's own headers stand in for it.
    pub fn needs_key(&self) -> bool {
        self.kind != ProviderKind::OpenaiCompatible && self.headers.is_empty()
    }

    fn key_problems(&self, name: &str) -> Vec<String> {
        let mut problems = Vec::new();
        if let Some(program) = self.api_key_command.first() {
            if self.api_key.is_some() {
                problems.push(format!(
                    "providers.{name}: set api_key or api_key_command, not both"
                ));
            }
            // A path relative to the current folder would run a program out of the workspace.
            let bare = !program.is_empty() && !program.contains(['/', '\\']);
            if !bare && !std::path::Path::new(program).is_absolute() {
                problems.push(format!(
                    "providers.{name}.api_key_command: {program:?} must be a program's name or its full path"
                ));
            }
        }
        for (header, value) in &self.headers {
            let lower = header.to_ascii_lowercase();
            let valid = !header.is_empty()
                && header
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b));
            if !valid {
                problems.push(format!(
                    "providers.{name}.headers: {header:?} isn't a header name"
                ));
            } else if [
                "host",
                "content-type",
                "content-length",
                "transfer-encoding",
            ]
            .contains(&lower.as_str())
            {
                problems.push(format!(
                    "providers.{name}.headers.{header}: smith sets this one"
                ));
            } else if (self.api_key.is_some() || !self.api_key_command.is_empty())
                && lower == self.key_header().as_str()
            {
                problems.push(format!(
                    "providers.{name}.headers.{header}: the key is already sent in this header"
                ));
            } else if looks_secret(&lower) && !is_reference(value) {
                problems.push(format!(
                    "providers.{name}.headers.{header}: write a reference such as \"${{env:TOKEN}}\", not the secret"
                ));
            }
        }
        problems
    }

    pub fn uses_chatgpt(&self) -> bool {
        self.auth == Some(ProviderAuth::Chatgpt)
    }
}

/// Whether a header of this (lower-case) name carries a secret.
fn looks_secret(header: &str) -> bool {
    [
        "authorization",
        "cookie",
        "key",
        "token",
        "secret",
        "password",
    ]
    .iter()
    .any(|end| header.ends_with(end))
}

fn is_reference(value: &str) -> bool {
    value.contains("${env:") || value.starts_with("keyring:")
}

/// Where a request carries its key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum AuthHeader {
    /// `Authorization: Bearer <key>`.
    Authorization,
    /// `x-api-key: <key>`: Anthropic.
    XApiKey,
    /// `api-key: <key>`: Azure.
    ApiKey,
}

impl AuthHeader {
    /// The header's name, in lower case.
    pub fn as_str(self) -> &'static str {
        match self {
            AuthHeader::Authorization => "authorization",
            AuthHeader::XApiKey => "x-api-key",
            AuthHeader::ApiKey => "api-key",
        }
    }
}

/// A way to sign in to a provider other than an API key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderAuth {
    /// "Sign in with ChatGPT".
    Chatgpt,
}

/// The name of the built-in provider that uses the user's ChatGPT plan.
pub const CHATGPT_PROVIDER: &str = "chatgpt";

/// An OpenAI wire format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum WireApi {
    /// `/chat/completions`.
    ChatCompletions,
    /// `/responses`.
    Responses,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModelInfo {
    /// Tokens the model takes in, input and output together. For a local server this is what the *server* runs
    /// the model with (Ollama: `OLLAMA_CONTEXT_LENGTH` or `num_ctx`; `ollama ps` shows it), not the model's
    /// maximum. Default: 200000 for Anthropic, 128000 for OpenAI, 1000000 for Gemini, 32768 otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
    /// Whether the model handles native tool calls. `false`: the tools are described in the system prompt and
    /// the model writes `<tool_call>{"name": …, "arguments": {…}}</tool_call>` blocks instead (for models whose
    /// native calls are missing or unreliable). Unset: native calls, and for `openai-compatible` servers the
    /// same fallback once the server answers that the model doesn't support tools.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_tools: Option<bool>,
    /// Whether the model takes images, so that those in MCP tool results are passed on to it. Default: yes for
    /// Anthropic, OpenAI and Gemini, no for `openai-compatible`, where a model without vision refuses the
    /// conversation. Images you attach yourself are always sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_images: Option<bool>,
    /// Price of input in USD per million tokens. With `output_usd_per_mtok`, turns on cost tracking and
    /// `max_cost_usd`. Built in for current Claude models and `gpt-5.2`; set it here for any other model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_usd_per_mtok: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_usd_per_mtok: Option<f64>,
    /// Price of input read from the prompt cache. Default: the built-in price, else `input_usd_per_mtok`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_input_usd_per_mtok: Option<f64>,
    /// How hard the model thinks before answering. Unset: the model's own default (nothing is sent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    /// Overrides `[harness]` for this model, e.g. `harness = { step_mode = "goal" }`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<ModelHarness>,
}

/// How hard a model thinks before it answers. Each provider translates it into its own option: OpenAI and
/// OpenAI-compatible servers (Ollama, LM Studio, vLLM, Gemini) get `reasoning_effort` (`off` is `"none"`);
/// Anthropic gets `output_config.effort` (`off` is `"low"`: current Claude models keep thinking on). A model
/// without such a control may reject the request; leave it unset for those.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
    /// No thinking: the answer starts at once and uses less context.
    Off,
    Low,
    Medium,
    High,
}

impl Effort {
    pub const ALL: [Effort; 4] = [Effort::Off, Effort::Low, Effort::Medium, Effort::High];

    pub fn as_str(self) -> &'static str {
        match self {
            Effort::Off => "off",
            Effort::Low => "low",
            Effort::Medium => "medium",
            Effort::High => "high",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|e| e.as_str() == text)
    }
}

/// Session limits. An untrusted project file may lower these, never raise them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    /// Model round trips per user prompt.
    pub max_turns: u64,
    /// Tool calls per session.
    pub max_tool_calls: u64,
    /// Input + output tokens per session.
    pub max_tokens: u64,
    /// Spend per session, from the model price table.
    pub max_cost_usd: f64,
    /// Wall-clock time per user prompt.
    pub max_duration_secs: u64,
    /// Time per tool call before its process tree is killed.
    pub tool_timeout_secs: u64,
    /// Tool output beyond this is truncated before it reaches the model.
    pub max_tool_output_bytes: u64,
    /// Identical tool calls in a row before the stuck detector intervenes.
    pub stuck_repeat_threshold: u64,
    /// Prompts ("rounds") one `/goal` may take before it stops. Each round has the per-prompt limits; the
    /// session's token and cost limits cover them all.
    pub max_goal_rounds: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_turns: 100,
            max_tool_calls: 500,
            max_tokens: 5_000_000,
            max_cost_usd: 10.0,
            max_duration_secs: 3600,
            tool_timeout_secs: 300,
            max_tool_output_bytes: 64 * 1024,
            stuck_repeat_threshold: 3,
            max_goal_rounds: 20,
        }
    }
}

impl Limits {
    /// Applies the project's values for `keys` where they are lower. Returns the keys that were not
    /// applied: unknown ones, and those that would raise a limit.
    pub(crate) fn tighten_from<'a>(
        &mut self,
        other: &Limits,
        keys: impl IntoIterator<Item = &'a str>,
    ) -> Vec<&'a str> {
        /// Lowers `current`; false if `proposed` is higher (and so ignored).
        fn lower<T: PartialOrd + Copy>(current: &mut T, proposed: T) -> bool {
            if proposed < *current {
                *current = proposed;
            }
            proposed <= *current
        }
        let mut ignored = Vec::new();
        for key in keys {
            let applied = match key {
                "max_turns" => lower(&mut self.max_turns, other.max_turns),
                "max_tool_calls" => lower(&mut self.max_tool_calls, other.max_tool_calls),
                "max_tokens" => lower(&mut self.max_tokens, other.max_tokens),
                "max_cost_usd" => {
                    if other.max_cost_usd.is_finite() && other.max_cost_usd >= 0.0 {
                        lower(&mut self.max_cost_usd, other.max_cost_usd)
                    } else {
                        false
                    }
                }
                "max_duration_secs" => lower(&mut self.max_duration_secs, other.max_duration_secs),
                "tool_timeout_secs" => lower(&mut self.tool_timeout_secs, other.tool_timeout_secs),
                "max_tool_output_bytes" => {
                    lower(&mut self.max_tool_output_bytes, other.max_tool_output_bytes)
                }
                "stuck_repeat_threshold" => {
                    // `0` disables stuck detection entirely, so an untrusted project must never lower a
                    // non-zero threshold to `0`.
                    if other.stuck_repeat_threshold == 0 && self.stuck_repeat_threshold > 0 {
                        false
                    } else {
                        lower(
                            &mut self.stuck_repeat_threshold,
                            other.stuck_repeat_threshold,
                        )
                    }
                }
                "max_goal_rounds" => lower(&mut self.max_goal_rounds, other.max_goal_rounds),
                _ => false,
            };
            if !applied {
                ignored.push(key);
            }
        }
        ignored
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum SandboxMode {
    /// The OS sandbox: Landlock + seccomp (Linux), Seatbelt (macOS). Windows v1 has none.
    #[default]
    Os,
    /// smith itself runs in a container (scripts/smith-docker), and that container limits the files commands
    /// reach; smith adds no file rules. Commands still get no network (unless `network`), a scrubbed environment,
    /// and no access to smith's process. Linux only; refused outside a container. For Docker Desktop, whose file
    /// sharing Landlock can't work with.
    Container,
    /// No sandbox. Every command asks, unless an allow rule matches.
    None,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SandboxConfig {
    pub mode: SandboxMode,
    /// Allow network access from sandboxed commands. Off by default (see THREAT_MODEL.md, "lethal trifecta").
    pub network: bool,
    /// Let the model ask to run a command outside the sandbox when the sandbox is in its way (`git init`, a
    /// tool that needs the network), saying why. Such a command always asks you, in every approval mode, and
    /// runs with your full permissions once you say yes. `false`: the model can't ask. A project can only turn
    /// this off, trusted or not.
    pub allow_unsandboxed: bool,
    /// macOS: let sandboxed commands use localhost while the network is off, so tests can start and reach local
    /// servers. macOS has one localhost for everything, so commands can then also reach every service listening
    /// on it on this machine (local model servers, other agents, databases). Linux doesn't need this: there
    /// commands get a private localhost of their own where the kernel allows it. A project can only turn this
    /// off, trusted or not.
    pub allow_localhost: bool,
    /// Extra writable directories for commands, besides the workspace, temp dirs and build caches. `~/` is the
    /// home directory; directories that don't exist are skipped.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub writable_roots: Vec<PathBuf>,
    /// Resource limits for sandboxed commands and MCP servers (Linux and macOS). 0 turns a limit off.
    pub limits: SandboxLimits,
}

impl Default for SandboxConfig {
    fn default() -> Self {
        Self {
            mode: SandboxMode::default(),
            network: false,
            allow_unsandboxed: true,
            allow_localhost: false,
            writable_roots: Vec::new(),
            limits: SandboxLimits::default(),
        }
    }
}

/// Resource limits for sandboxed commands; 0 turns a limit off. All but `max_processes` apply to each process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SandboxLimits {
    /// How many more processes (threads, on Linux) your user may have while a command runs; stops fork bombs.
    /// Not applied in the container backend (scripts/smith-docker sets the container's `--pids-limit`).
    pub max_processes: u64,
    /// Largest file a command may write, in MiB.
    pub max_file_size_mb: u64,
    /// Memory each process may allocate, in MiB. Linux only; off by default, since some runtimes reserve far more
    /// than they use.
    pub max_memory_mb: u64,
    /// CPU time each process may use, in seconds. Off by default: the command timeout already bounds commands,
    /// and MCP servers run for the whole session.
    pub max_cpu_seconds: u64,
}

impl Default for SandboxLimits {
    fn default() -> Self {
        Self {
            max_processes: 4096,
            max_file_size_mb: 4096,
            max_memory_mb: 0,
            max_cpu_seconds: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct PolicyConfig {
    pub commands: CommandRules,
    pub paths: PathRules,
    pub web: WebRules,
    /// Hide secrets in tool output (known token formats such as `ghp_…`, `sk-…`, `AKIA…` and private keys, and
    /// the values of smith's own secret-looking environment variables) before the model, the audit log or the
    /// screen sees them. Best effort: it misses secrets without a recognizable shape. On by default.
    pub redact_secrets: bool,
}

impl Default for PolicyConfig {
    fn default() -> Self {
        Self {
            commands: CommandRules::default(),
            paths: PathRules::default(),
            web: WebRules::default(),
            redact_secrets: true,
        }
    }
}

/// Where `web_search` sends its queries.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct WebSearchConfig {
    /// `brave` (needs `api_key`) or `searxng` (needs `url`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<SearchProvider>,
    /// The address of your SearXNG instance, e.g. `"http://localhost:8888"`. It may be on your own network.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Brave API key reference. Literal keys are rejected.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key: Option<SecretRef>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum SearchProvider {
    /// The Brave Search API.
    Brave,
    /// A SearXNG instance with JSON answers turned on.
    Searxng,
}

/// Domains for `web_fetch` and `web_search` (by its service's host). `docs.rs` also covers its subdomains (`*.docs.rs` means the same); `*` is every
/// domain. Deny beats allow; anything else asks.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct WebRules {
    /// Fetch without asking (not in `read-only` mode).
    pub allow: Vec<String>,
    /// Never fetch.
    pub deny: Vec<String>,
}

/// A command rule is a program followed by an argument prefix, matched against parsed argv:
/// `["git", "status"]` matches `git status --short` but not `git push`. Deny beats ask beats allow.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct CommandRules {
    /// Run without asking. On Windows v1 this also means *without a sandbox*.
    pub allow: Vec<Vec<String>>,
    /// Always ask, even in `auto` mode.
    pub ask: Vec<Vec<String>>,
    /// Never run.
    pub deny: Vec<Vec<String>>,
    /// Leave the sandbox without asking when the model asks to, for example `["gh", "pr"]`. What runs has your
    /// full permissions, so never list what runs code from the project: `["cargo", "test"]` runs build scripts and
    /// `["git", "commit"]` hooks the agent may have written. The program must be written exactly as here. Only
    /// your own config can set this.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub allow_outside: Vec<Vec<String>>,
}

/// Glob patterns for the built-in file tools and the sandbox. `~` is the home directory.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct PathRules {
    pub read_deny: Vec<String>,
    pub write_deny: Vec<String>,
}

impl Default for PathRules {
    fn default() -> Self {
        let read_deny = [
            "~/.ssh/**",
            "~/.gnupg/**",
            "~/.aws/**",
            "~/.azure/**",
            "~/.config/gcloud/**",
            "~/.kube/**",
            "~/.docker/config.json",
            "~/.config/gh/**",
            "~/.git-credentials",
            "~/.netrc",
            "~/.npmrc",
            "~/.pypirc",
            "~/.cargo/credentials.toml",
            "**/.env",
            "**/.env.*",
        ];
        Self {
            read_deny: read_deny.map(str::to_owned).to_vec(),
            write_deny: vec![
                // All of .git: hooks run code, and so do config keys like core.fsmonitor and core.hooksPath.
                "**/.git/**".to_owned(),
                "**/.git".to_owned(),
                "**/.agent-smith/**".to_owned(),
                "**/.agent-smith".to_owned(),
            ],
        }
    }
}

/// An MCP server: either a local `command` (stdio), which runs in the command sandbox, or a remote `url`
/// (streamable HTTP), which smith calls over the network.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpServerConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// Environment for the server. Values may be `"${env:NAME}"` references.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// A remote server's endpoint: `https://…`, or `http://` on this machine (localhost, 127.0.0.1, [::1]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Let the server use the network from inside the sandbox (needed by servers that call web APIs, and by
    /// `npx` when the package isn't cached). Off by default. Local servers only.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub network: bool,
    /// HTTP headers for a remote server, such as `Authorization = "Bearer ${env:TOKEN}"`. Values may contain
    /// `${env:NAME}` references, or be a `keyring:NAME` reference; `Authorization` must not be written out.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// OAuth settings for a remote server, if its authorization server doesn't support dynamic client
    /// registration or you want other scopes. Sign in with `smith mcp login <name>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth: Option<McpOAuthConfig>,
    /// Call this remote server's tools without asking in `auto` mode. Off by default: a remote call sends its
    /// arguments off the machine, so it asks in every mode.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto_approve: bool,
}

/// OAuth client settings for a remote MCP server. Everything else is discovered from the server.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpOAuthConfig {
    /// A client registered with the authorization server (a public client: PKCE, no secret). Without it, smith
    /// registers itself dynamically.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    /// Scopes to request. Default: those the server asks for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<String>,
}

/// Whether `url` may carry an MCP connection: HTTPS, or plain HTTP to this machine only.
pub fn mcp_url_allowed(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("https://") {
        return lower.len() > "https://".len();
    }
    let Some(rest) = lower.strip_prefix("http://") else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = match host.rsplit_once(':') {
        Some((h, port)) if !h.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => h,
        _ => host,
    };
    matches!(host, "localhost" | "127.0.0.1" | "[::1]")
}

fn default_true() -> bool {
    true
}

impl Config {
    /// Adds the built-in `chatgpt` provider, unless the config has one of that name. Not part of the defaults that
    /// config files are merged over: one that already names a provider `chatgpt` would get `auth` mixed into it.
    pub(crate) fn add_chatgpt(&mut self) {
        self.providers
            .entry(CHATGPT_PROVIDER.to_owned())
            .or_insert_with(ProviderConfig::chatgpt);
    }

    /// Cross-field checks that serde can't express. Returns every problem found.
    pub fn validate(&self) -> Result<(), Vec<String>> {
        let mut problems = Vec::new();
        if self.version != CONFIG_VERSION {
            problems.push(format!(
                "unsupported config version {} (this build supports {CONFIG_VERSION})",
                self.version
            ));
        }
        let default = self.default_model.as_deref();
        let default = default.map(|m| ("default_model".to_owned(), m));
        let roles = self.models.set().map(|(r, m)| (format!("models.{r}"), m));
        for (key, model) in default.into_iter().chain(roles) {
            match model.split_once('/') {
                Some((provider, name)) if !provider.is_empty() && !name.is_empty() => {
                    if !self.providers.contains_key(provider) {
                        problems.push(format!(
                            "{key} {model:?} names provider {provider:?}, which is not configured"
                        ));
                    }
                }
                _ => problems.push(format!(
                    "{key} {model:?} must look like \"<provider>/<model>\""
                )),
            }
        }
        for (name, p) in &self.providers {
            if p.api.is_some()
                && !matches!(
                    p.kind,
                    ProviderKind::Openai | ProviderKind::OpenaiCompatible
                )
            {
                problems.push(format!(
                    "providers.{name}.api is for openai and openai-compatible providers"
                ));
            }
            if p.uses_chatgpt() {
                if p.kind != ProviderKind::Openai {
                    problems.push(format!(
                        "providers.{name}: auth = \"chatgpt\" is for kind = \"openai\""
                    ));
                }
                // The sign-in is good for OpenAI's own API only, and never goes anywhere else.
                for (key, set) in [
                    ("api_key", p.api_key.is_some()),
                    ("api_key_command", !p.api_key_command.is_empty()),
                    ("auth_header", p.auth_header.is_some()),
                    ("headers", !p.headers.is_empty()),
                    ("base_url", p.base_url.is_some()),
                    ("api", p.api.is_some()),
                ] {
                    if set {
                        problems.push(format!(
                            "providers.{name}: {key} can't be set with auth = \"chatgpt\""
                        ));
                    }
                }
            }
            problems.extend(p.key_problems(name));
            if p.kind == ProviderKind::Vertex && p.base_url.is_none() {
                problems.push(format!(
                    "providers.{name}: vertex needs base_url, \
                     https://aiplatform.googleapis.com/v1/projects/<project>/locations/global"
                ));
            }
            if p.kind == ProviderKind::OpenaiCompatible && p.base_url.is_none() {
                problems.push(format!(
                    "providers.{name}: openai-compatible needs base_url"
                ));
            }
            for (model_name, info) in &p.models {
                for (field, price) in [
                    ("input_usd_per_mtok", info.input_usd_per_mtok),
                    ("output_usd_per_mtok", info.output_usd_per_mtok),
                    ("cached_input_usd_per_mtok", info.cached_input_usd_per_mtok),
                ] {
                    if let Some(price) = price
                        && (!price.is_finite() || price < 0.0)
                    {
                        problems.push(format!(
                            "providers.{name}.models.{model_name}.{field} must be a non-negative number"
                        ));
                    }
                }
            }
        }
        if !(10..=95).contains(&self.compaction.at_percent) {
            problems.push("compaction.at_percent must be between 10 and 95".to_owned());
        }
        for (i, hook) in self.hooks.iter().enumerate() {
            if hook.command.trim().is_empty() {
                problems.push(format!("hooks[{i}].command must not be empty"));
            }
        }
        for (name, s) in &self.mcp_servers {
            match (&s.command, &s.url) {
                (Some(_), None) => {
                    if !s.headers.is_empty() || s.oauth.is_some() || s.auto_approve {
                        problems.push(format!(
                            "mcp_servers.{name}: `headers`, `oauth` and `auto_approve` are for remote (url) servers"
                        ));
                    }
                }
                (None, Some(url)) => {
                    if !s.args.is_empty() || !s.env.is_empty() || s.network {
                        problems.push(format!(
                            "mcp_servers.{name}: `args`, `env` and `network` are for local (command) servers"
                        ));
                    }
                    if !mcp_url_allowed(url) {
                        problems.push(format!(
                            "mcp_servers.{name}: url must be https:// (http:// only for localhost), got {url:?}"
                        ));
                    }
                    for (header, value) in &s.headers {
                        if header.eq_ignore_ascii_case("authorization")
                            && !value.contains("${env:")
                            && !value.starts_with("keyring:")
                        {
                            problems.push(format!(
                                "mcp_servers.{name}.headers.{header}: write a reference such as \"Bearer ${{env:TOKEN}}\", not the secret"
                            ));
                        }
                    }
                }
                _ => problems.push(format!(
                    "mcp_servers.{name}: set exactly one of `command` (stdio) or `url` (HTTP)"
                )),
            }
        }
        let search = &self.web_search;
        let problem = match search.provider {
            None if search.url.is_some() || search.api_key.is_some() => {
                Some("set `provider` to \"brave\" or \"searxng\"")
            }
            Some(SearchProvider::Brave) if search.api_key.is_none() => {
                Some("brave needs `api_key`, e.g. \"keyring:brave\"")
            }
            Some(SearchProvider::Brave) if search.url.is_some() => {
                Some("`url` is for searxng; brave has its own address")
            }
            Some(SearchProvider::Searxng) if search.url.is_none() => {
                Some("searxng needs the `url` of your instance")
            }
            Some(SearchProvider::Searxng) if search.api_key.is_some() => {
                Some("`api_key` is for brave; searxng takes none")
            }
            _ => None,
        };
        problems.extend(problem.map(|p| format!("web_search: {p}")));
        let rules = &self.policy.commands;
        for (list, entries) in [
            ("allow", &rules.allow),
            ("ask", &rules.ask),
            ("deny", &rules.deny),
        ] {
            for rule in entries {
                if rule.first().is_none_or(|program| program.trim().is_empty()) {
                    problems.push(format!(
                        "policy.commands.{list}: rule {rule:?} must start with a program name"
                    ));
                }
            }
        }
        if !self.limits.max_cost_usd.is_finite() || self.limits.max_cost_usd < 0.0 {
            problems.push("limits.max_cost_usd must be a non-negative number".to_owned());
        }
        if problems.is_empty() {
            Ok(())
        } else {
            Err(problems)
        }
    }
}
