//! Building a session from config: shared by `smith exec` and `smith acp`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use smith_config::SandboxMode;
use smith_config::{ApprovalMode, Config, LoadOptions};
use smith_core::{Approver, Price, Session, SessionConfig};
use smith_policy::Policy;
use smith_providers::{HttpOptions, build_provider};
use smith_sandbox::{Backend, Sandbox, Spec};
use smith_tools::{AuditLog, CheckpointStore, Workspace};

const DEFAULT_MAX_OUTPUT_TOKENS: u32 = 8192;

/// A ready session and what it was built from, for status lines.
pub(crate) struct Built {
    pub session: Session,
    /// `provider/model`.
    pub model: String,
    pub approval: ApprovalMode,
    pub root: PathBuf,
    /// What the user should know about how the session was set up (ignored project settings).
    pub notices: Vec<String>,
    /// For switching models in the TUI.
    pub models: Arc<crate::models::Switcher>,
}

/// What to say when there is no model to start with.
pub(crate) const NO_MODEL: &str = "no model is set up yet: run `smith` in a terminal to pick one (a local model, or \
     a hosted one with an API key or your ChatGPT plan), or pass --model <provider>/<model>";

/// The config for `opts.cwd`. One of smith's worktrees has the level of its main checkout: it is the same project,
/// in a folder smith made.
pub(crate) fn load_config(
    opts: &LoadOptions,
) -> Result<smith_config::LoadedConfig, smith_config::ConfigError> {
    let mut opts = opts.clone();
    if opts.entry_from.is_none() {
        opts.entry_from = crate::trust::main_checkout(&opts.cwd);
    }
    let mut loaded = smith_config::load(&opts)?;
    // Commands may read most of the disk. Whatever the config says, not the tokens smith keeps.
    if let Some(state) = state_dir() {
        let deny = &mut loaded.config.policy.paths.read_deny;
        deny.extend(crate::signin::secret_paths(&state));
    }
    Ok(loaded)
}

/// Loads config for `opts.cwd` and builds a session in its workspace root.
pub(crate) fn build_session(
    opts: &LoadOptions,
    approver: Arc<dyn Approver>,
    editor: Option<Arc<dyn smith_tools::Editor>>,
    editor_servers: Vec<smith_mcp::ServerConfig>,
) -> Result<Built> {
    build_session_with(opts, approver, editor, editor_servers, None)
}

/// [`build_session`]; when the config sets no model, `unset` is used for this session (and its provider added,
/// if the config hasn't got it). Nothing is written to the config.
pub(crate) fn build_session_with(
    opts: &LoadOptions,
    approver: Arc<dyn Approver>,
    editor: Option<Arc<dyn smith_tools::Editor>>,
    editor_servers: Vec<smith_mcp::ServerConfig>,
    unset: Option<&crate::models::Found>,
) -> Result<Built> {
    let loaded = load_config(opts)?;
    let mut notices: Vec<String> = ignored_notice(&loaded).into_iter().collect();
    notices.extend(crate::trust::user_only_notice(&loaded));
    notices.extend(crate::trust::level_notice(loaded.config.level));
    let mut config = loaded.config;

    let mut discovered_context = None;
    if config.default_model.is_none()
        && let Some(found) = unset
    {
        if let Some(new) = found.new_provider
            && !config.providers.contains_key(new.name())
        {
            config.providers.insert(new.name().to_owned(), new.config());
        }
        config.default_model = Some(found.id.clone());
        discovered_context = found.context_window;
    }
    let model_ref = config
        .default_model
        .clone()
        .ok_or_else(|| anyhow!("{NO_MODEL}"))?;
    let (roles, unusable) = crate::models::set_up_roles(&mut config);
    notices.extend(unusable);
    let role_notices = crate::models::role_notices(&config, &model_ref);
    notices.extend(role_notices.iter().cloned());
    let model_setup = model_setup(&config, &model_ref, discovered_context)?;
    let provider = model_setup.provider.clone();
    let configured_context = model_setup.configured_context;
    let context_probe = crate::models::context_probe(&config, &model_ref, configured_context);

    let root = smith_core::find_workspace_root(&opts.cwd);
    notices.extend(broad_workspace_warning(
        &root,
        smith_policy::home_dir().as_deref(),
    ));
    let policy = Policy::new(&config, smith_policy::home_dir().as_deref())?;
    let mut workspace = open_workspace(&root, &policy)?;
    if let Some(editor) = editor {
        workspace = workspace.with_editor(editor);
    }
    if workspace.checkpoints().is_none() {
        notices.push(
            "warning: no state directory (set HOME or AGENT_SMITH_STATE_DIR), so edits can't be undone and tool calls aren't audited".into(),
        );
    }
    let (sandbox, sandbox_notice) = command_sandbox(&config, &workspace, &policy);
    notices.extend(sandbox_notice);
    let policy = policy.with_sandbox(sandbox.is_some());
    if config.approval == ApprovalMode::Auto && !policy.sandboxed() {
        notices.push(
            "auto mode without a sandbox: commands still ask before they run (edits don't)".into(),
        );
    }
    let sandbox_note = sandbox
        .as_ref()
        .map(|sb| sandbox_prompt(sb, config.sandbox.allow_unsandboxed));
    let mcp = start_mcp(&config, &workspace, sandbox.as_deref(), editor_servers);
    notices.extend(mcp.notices);
    let sandbox_for_diff = sandbox.clone();
    let has_sandbox = sandbox.is_some();
    let mut tools = smith_tools::default_tools(sandbox, config.sandbox.allow_unsandboxed);
    match crate::web_search::tool(&config.web_search) {
        Ok(search) => tools.extend(search.map(|s| Arc::new(s) as Arc<dyn smith_tools::Tool>)),
        Err(why) => notices.push(format!("web_search is off: {why}")),
    }
    // Commands can't create `.git/hooks` / `.git/config` in the sandbox; smith makes new repositories itself.
    if has_sandbox {
        tools.push(Arc::new(crate::git_init::GitInit));
    }
    let on_demand = match config.mcp.tool_loading {
        smith_config::ToolLoading::Eager => false,
        smith_config::ToolLoading::Lazy => true,
        smith_config::ToolLoading::Auto => mcp.tools.len() > config.mcp.lazy_over,
    };
    let deferred = if on_demand && !mcp.tools.is_empty() {
        notices.push(format!(
            "mcp: {} tool(s) load on demand: the model finds them with tool_search",
            mcp.tools.len()
        ));
        mcp.tools
    } else {
        tools.extend(mcp.tools);
        Vec::new()
    };
    let tool_names: Vec<&str> = tools.iter().map(|t| t.name()).collect();
    let mut system_prompt =
        smith_core::system_prompt(&workspace, config.approval, &tool_names, &model_ref);
    system_prompt.extend(sandbox_note.clone());
    let models = Arc::new(crate::models::Switcher {
        config: std::sync::Mutex::new(config.clone()),
        user_file: opts
            .user_dir
            .as_ref()
            .map(|d| d.join(smith_config::CONFIG_FILE)),
        mode: std::sync::Mutex::new(smith_core::Mode::Approval(config.approval)),
        model: std::sync::Mutex::new(model_ref.clone()),
        plan_model: roles.plan.clone(),
        own_model: std::sync::Mutex::default(),
        told: std::sync::Mutex::new(role_notices),
        tool_names: tool_names.iter().map(|&n| n.to_owned()).collect(),
        sandbox_note: std::sync::Mutex::new(sandbox_note),
        sandbox: std::sync::Mutex::new(sandbox_for_diff),
        found: Arc::default(),
        sessions: state_dir().filter(|_| config.sessions.save).map(|state| {
            smith_core::SessionStore::new(&state, workspace.root(), config.sessions.keep)
        }),
        conversation: std::sync::Mutex::new(crate::models::new_conversation()),
        load: opts.clone(),
        root: workspace.root().to_path_buf(),
        worktree: state_dir().and_then(|state| crate::worktree::detect(workspace.root(), &state)),
    });

    let audit = state_dir().map(|state| Arc::new(AuditLog::new(&state, workspace.root())));
    let session = Session::new(
        provider,
        tools,
        Arc::new(workspace),
        Arc::new(policy),
        approver,
        model_setup.session_config(system_prompt, config.limits.clone()),
    )
    .with_role_models(roles)
    .with_deferred_tools(deferred)
    .with_servers(mcp.servers)
    .with_sources(smith_core::Sources {
        config_dir: opts.user_dir.clone(),
        home: opts.home.clone(),
        enabled: config.skills.sources.clone(),
    })
    .with_subagents(config.subagents)
    .with_edit_lock(crate::edit_locks::for_root(&root))
    .with_redactor(if config.policy.redact_secrets {
        smith_tools::Redactor::new().with_secret_env()
    } else {
        smith_tools::Redactor::off()
    })
    .with_hooks(smith_core::Hooks::new(&config.hooks).unwrap_or_else(|e| {
        notices.push(format!("hooks are off: {e}"));
        smith_core::Hooks::default()
    }));
    let session = match audit {
        Some(log) => session.with_audit(log),
        None => session,
    };
    let session = match context_probe {
        Some(probe) => session.with_context_probe(probe, configured_context),
        None => session,
    };
    Ok(Built {
        session,
        model: model_ref,
        approval: config.approval,
        models,
        root,
        notices,
    })
}

/// The OS sandbox for commands in `workspace`, per `[sandbox]`, or a notice saying why there is none.
pub(crate) fn command_sandbox(
    config: &Config,
    workspace: &Workspace,
    policy: &Policy,
) -> (Option<Arc<Sandbox>>, Option<String>) {
    let backend = match config.sandbox.mode {
        SandboxMode::None => {
            return (
                None,
                Some("sandbox.mode is \"none\": commands run with your full permissions, so they always ask unless an allow rule matches".into()),
            );
        }
        SandboxMode::Container => Backend::detect_container(),
        SandboxMode::Os => Backend::detect().ok_or_else(|| {
            "no OS sandbox is available here (Linux needs Landlock, kernel 5.13+; macOS needs sandbox-exec)".into()
        }),
    };
    let without = |why: &str| {
        format!(
            "warning: {why}, so commands always ask unless an allow rule matches, and run with your full permissions"
        )
    };
    let (backend, helper) = match (backend, std::env::current_exe()) {
        (Ok(backend), Ok(helper)) => (backend, helper),
        (Err(why), _) => return (None, Some(without(&why))),
        (_, Err(e)) => {
            return (
                None,
                Some(without(&format!("smith can't find its own binary ({e})"))),
            );
        }
    };
    if backend == Backend::Container {
        let spec = Spec::for_container(workspace.root(), config.sandbox.network);
        let sandbox = Sandbox::new(backend, spec, helper).with_limits(limits(config));
        return (Some(Arc::new(sandbox)), None);
    }
    let home = smith_policy::home_dir();
    // `~/x` in writable_roots is relative to the home directory.
    let writable: Vec<PathBuf> = config
        .sandbox
        .writable_roots
        .iter()
        .filter_map(|p| match (p.strip_prefix("~").ok(), home.as_deref()) {
            (Some(rest), Some(h)) => Some(h.join(rest)),
            (Some(_), None) => None,
            (None, _) => Some(p.clone()),
        })
        .collect();
    let spec = Spec::for_workspace(
        workspace.root(),
        home.as_deref(),
        policy.paths().read_deny_patterns().to_vec(),
        &writable,
        config.sandbox.network,
    );
    let sandbox = Sandbox::new(backend, spec, helper)
        .with_limits(limits(config))
        .with_localhost(config.sandbox.allow_localhost);
    if let Err(why) = sandbox.check_dir(workspace.root()) {
        return (None, Some(without(&why)));
    }
    (Some(Arc::new(sandbox)), None)
}

fn limits(config: &Config) -> smith_sandbox::Limits {
    let l = config.sandbox.limits;
    smith_sandbox::Limits {
        processes: l.max_processes,
        file_size_mb: l.max_file_size_mb,
        memory_mb: l.max_memory_mb,
        cpu_seconds: l.max_cpu_seconds,
    }
}

/// The configured MCP servers, ready to start: enabled ones, with secret references in `env` and `headers`
/// resolved. Notices say what was skipped and why.
pub(crate) fn mcp_servers(config: &Config) -> (Vec<smith_mcp::ServerConfig>, Vec<String>) {
    let mut servers = Vec::new();
    let mut notices = Vec::new();
    let resolve = |values: &std::collections::BTreeMap<String, String>| {
        values
            .iter()
            .map(|(k, v)| {
                smith_config::expand_secrets(v, |name| std::env::var(name).ok())
                    .map(|secret| (k.clone(), secret.expose().to_owned()))
                    .map_err(|e| format!("{k}: {e}"))
            })
            .collect::<Result<Vec<_>, String>>()
    };
    for (name, s) in &config.mcp_servers {
        if !s.enabled {
            continue;
        }
        let transport = match (&s.command, &s.url) {
            (Some(command), _) => match resolve(&s.env) {
                Ok(env) => smith_mcp::ServerTransport::Stdio {
                    command: command.clone(),
                    args: s.args.clone(),
                    env,
                    network: s.network,
                },
                Err(why) => {
                    notices.push(format!("mcp server {name}: skipped, its env {why}"));
                    continue;
                }
            },
            (None, Some(url)) => match resolve(&s.headers) {
                Ok(headers) => smith_mcp::ServerTransport::Http {
                    url: url.clone(),
                    headers,
                    client_id: s.oauth.as_ref().and_then(|o| o.client_id.clone()),
                    scopes: s
                        .oauth
                        .as_ref()
                        .map(|o| o.scopes.clone())
                        .unwrap_or_default(),
                    auto_approve: s.auto_approve,
                },
                Err(why) => {
                    notices.push(format!("mcp server {name}: skipped, its header {why}"));
                    continue;
                }
            },
            // Rejected by config validation.
            (None, None) => continue,
        };
        servers.push(smith_mcp::ServerConfig {
            name: name.clone(),
            transport,
        });
    }
    (servers, notices)
}

/// Starts the configured MCP servers for a session in `workspace`.
pub(crate) fn start_mcp(
    config: &Config,
    workspace: &Workspace,
    sandbox: Option<&Sandbox>,
    editor_servers: Vec<smith_mcp::ServerConfig>,
) -> smith_mcp::Started {
    let (mut servers, mut notices) = mcp_servers(config);
    if !editor_servers.is_empty() {
        if config.mcp.editor_servers {
            let mut added = Vec::new();
            for server in editor_servers {
                if servers.iter().any(|s| s.name == server.name) {
                    notices.push(format!(
                        "mcp server {}: the editor passed one too; using the configured one",
                        server.name
                    ));
                } else {
                    added.push(server.name.clone());
                    servers.push(server);
                }
            }
            if !added.is_empty() {
                notices.push(format!(
                    "mcp: server(s) from the editor: {} (local ones sandboxed without network; remote ones ask \
                     before each call)",
                    added.join(", ")
                ));
            }
        } else {
            notices.push(format!(
                "mcp: ignored {} server(s) from the editor (mcp.editor_servers = false)",
                editor_servers.len()
            ));
        }
    }
    if servers.is_empty() {
        return smith_mcp::Started {
            notices,
            ..smith_mcp::Started::default()
        };
    }
    let pins = state_dir().map(|s| smith_mcp::PinStore::new(&s));
    let auth = state_dir().map(|s| smith_mcp::AuthStore::new(&s));
    if pins.is_none() {
        notices.push(
            "warning: no state directory, so MCP tool descriptions are not pinned and changes go unnoticed"
                .into(),
        );
    }
    if sandbox.is_none() && servers.iter().any(|s| !s.is_remote()) {
        notices
            .push("warning: MCP servers run without a sandbox, with your full permissions".into());
    }
    let options = smith_mcp::StartOptions {
        cwd: workspace.root(),
        sandbox,
        base_env: smith_tools::command_env(std::env::vars()),
        pins: pins.as_ref(),
        auth: auth.as_ref(),
        timeout: smith_mcp::START_TIMEOUT,
    };
    let mut started = smith_mcp::start_servers(&servers, &options);
    notices.append(&mut started.notices);
    started.notices = notices;
    started
}

/// What `localhost` means for sandboxed commands, for `smith sandbox` and `smith doctor`.
pub(crate) fn localhost_status(sandbox: &Sandbox) -> &'static str {
    let macos = sandbox.backend() == smith_sandbox::Backend::MacosSeatbelt;
    match (sandbox.spec().network, sandbox.localhost(), macos) {
        (true, _, _) => "allowed, with the network",
        (false, true, true) => {
            "allowed, and with it every service listening on this Mac's localhost (sandbox.allow_localhost)"
        }
        (false, false, true) => {
            "blocked; sandbox.allow_localhost = true opens it, and with it every service listening on this Mac's \
             localhost"
        }
        (false, true, false) => {
            "private to each command: servers it starts work, the host's aren't there"
        }
        (false, false, false) => {
            "blocked: a private one needs unprivileged user namespaces, which this system doesn't allow"
        }
    }
}

/// What the model should know about the sandbox, so it doesn't fight it.
pub(crate) fn sandbox_prompt(sandbox: &Sandbox, allow_unsandboxed: bool) -> String {
    let spec = sandbox.spec();
    let network = match (spec.network, sandbox.localhost()) {
        (true, _) => "they have network access",
        (false, true) => {
            "they have no network access (no downloads, package installs or git fetch/push), but servers they \
             start on localhost work"
        }
        (false, false) => {
            "they have no network access (no downloads, package installs or git fetch/push), not even to \
             localhost, so tests that start a local server fail"
        }
    };
    // What to do when the sandbox is in the way: never work around it; ask to leave it where that's allowed.
    let way_out = if allow_unsandboxed {
        "don't try to get around it. If the user needs the command, run it again with outside_sandbox: true and \
         a justification; the user is asked and decides"
    } else {
        "tell the user what you needed instead of trying to get around it"
    };
    if spec.container {
        return format!(
            "- Commands run in the container you run in, which limits what they can reach, and {network}. \
             A network error comes from the sandbox: {way_out}.\n"
        );
    }
    format!(
        "- Commands run in a sandbox: they can write only inside the workspace, temp directories and build caches \
         (not .git/hooks or .git/config), can't read credentials, and {network}. A \"Permission denied\" or \
         \"Operation not permitted\", or a network error, comes from the sandbox: {way_out}. To make a directory \
         a git repository, use git_init.\n"
    )
}

/// The workspace at `root`, saving checkpoints under the state directory when there is one.
pub(crate) fn open_workspace(root: &Path, policy: &Policy) -> Result<Workspace> {
    let workspace = Workspace::open(root, policy.paths().clone())
        .with_context(|| format!("opening workspace {}", root.display()))?;
    Ok(match checkpoint_store(workspace.root()) {
        Some(store) => workspace.with_checkpoints(store),
        None => workspace,
    })
}

/// Where the checkpoints of the workspace at `root` (canonical) are kept.
pub(crate) fn checkpoint_store(root: &Path) -> Option<CheckpointStore> {
    Some(CheckpointStore::new(&state_dir()?, root))
}

/// Where checkpoints and audit logs are kept, if there is a home or a configured state directory.
pub(crate) fn state_dir() -> Option<PathBuf> {
    smith_config::default_state_dir(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
}

/// Warns when the workspace is the home directory, one of its parents, or a filesystem root: that happens when
/// `smith` starts outside any project (no `.git` or `.agent-smith/` above the current directory), and gives the
/// agent far more to read than the user probably meant.
fn broad_workspace_warning(root: &Path, home: Option<&Path>) -> Option<String> {
    let what = if root.parent().is_none() {
        "a filesystem root"
    } else if home == Some(root) {
        "your home directory"
    } else if home.is_some_and(|h| h.starts_with(root)) {
        "a folder above your home directory"
    } else {
        return None;
    };
    Some(format!(
        "warning: the workspace is {what} ({}), because no .git or .agent-smith/ was found above the current \
         directory. The agent can read everything under it except denied paths. Start smith inside a project \
         folder, or pass -C <project>.",
        root.display()
    ))
}

/// Says which settings of an untrusted project config were ignored, if any.
/// The provider and settings for model `model_ref` (`provider/model`).
pub(crate) struct ModelSetup {
    pub provider: Arc<dyn smith_providers::LlmProvider>,
    /// The model as the provider knows it.
    pub model: String,
    pub context_window: u64,
    /// The window the config sets for this model, if it does.
    pub configured_context: Option<u64>,
    pub max_output_tokens: u32,
    pub price: Option<Price>,
    /// From the model's config; `None` leaves the model's default.
    pub effort: Option<smith_config::Effort>,
    /// When to compact the conversation on its own, in percent of the context window.
    pub auto_compact_at: Option<u8>,
    /// Whether a conversation that no longer fits is compacted rather than stopped: unless compaction is `never`.
    pub compact_when_full: bool,
    /// Whether compaction packs (no model call) rather than asks the model for a summary.
    pub pack: bool,
    /// Whether a goal's rounds each start a fresh context (`[harness] step_mode`, or the model's own).
    pub fresh_steps: bool,
    /// Whether images in tool results are passed on.
    pub images: bool,
}

impl ModelSetup {
    /// The session settings for this model.
    pub fn session_config(
        self,
        system_prompt: String,
        limits: smith_config::Limits,
    ) -> SessionConfig {
        SessionConfig {
            model: self.model,
            system_prompt,
            limits,
            max_output_tokens: self.max_output_tokens,
            context_window: Some(self.context_window),
            price: self.price,
            effort: self.effort,
            auto_compact_at: self.auto_compact_at,
            compact_when_full: self.compact_when_full,
            pack: self.pack,
            fresh_steps: self.fresh_steps,
            images: self.images,
        }
    }
}

/// Builds the provider for `model_ref`. `discovered_context` is what a local server reported, used when the
/// config doesn't say.
pub(crate) fn model_setup(
    config: &Config,
    model_ref: &str,
    discovered_context: Option<u64>,
) -> Result<ModelSetup> {
    let (provider_name, model) = model_ref
        .split_once('/')
        .ok_or_else(|| anyhow!("model {model_ref:?} must look like <provider>/<model>"))?;
    let provider_cfg = config
        .providers
        .get(provider_name)
        .ok_or_else(|| anyhow!("provider {provider_name:?} is not configured"))?;
    let http = HttpOptions {
        idle_timeout: Duration::from_secs(config.limits.max_duration_secs.min(600)),
        ..HttpOptions::default()
    };
    let provider = if provider_cfg.uses_chatgpt() {
        let sign_in = crate::signin::client_for_requests()?;
        smith_providers::chatgpt_provider(provider_name, sign_in, http)?
    } else {
        build_provider(
            provider_name,
            provider_cfg,
            http,
            smith_config::SecretRef::resolve,
        )?
    };
    let model_info = provider_cfg.models.get(model);
    // The fallback tool protocol: always for `supports_tools = false`; for local and other OpenAI-compatible
    // servers, once the server rejects tools for this model.
    let text_tools = match model_info.and_then(|m| m.supports_tools) {
        Some(false) => Some(smith_providers::TextToolsMode::Always),
        None if provider_cfg.kind == smith_config::ProviderKind::OpenaiCompatible => {
            Some(smith_providers::TextToolsMode::OnRejection)
        }
        _ => None,
    };
    let provider: Arc<dyn smith_providers::LlmProvider> = match text_tools {
        Some(mode) => Arc::new(smith_providers::TextTools::new(provider, mode)),
        None => provider,
    };
    let known = smith_config::known_model(provider_cfg.kind, model);
    // The model that writes this one's summaries, when that is another: what matters is how slow it is.
    let summarizer = config
        .models
        .compact
        .as_deref()
        .and_then(|id| config.providers.get(id.split_once('/')?.0))
        .unwrap_or(provider_cfg);
    // A plan isn't billed by the token, so there is no cost to count or limit.
    let price = price(model_info, known).filter(|_| !provider_cfg.uses_chatgpt());
    let context_window = model_info
        .and_then(|m| m.context_window)
        .or(discovered_context)
        .or(known.and_then(|k| k.context_window))
        .unwrap_or_else(|| provider_cfg.kind.default_context_window());
    let max_output_tokens = model_info
        .and_then(|m| m.max_output_tokens)
        .or(known.and_then(|k| k.max_output_tokens))
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(DEFAULT_MAX_OUTPUT_TOKENS);

    Ok(ModelSetup {
        provider,
        model: model.to_owned(),
        context_window,
        configured_context: model_info.and_then(|m| m.context_window),
        max_output_tokens,
        price,
        effort: model_info.and_then(|m| m.effort),
        auto_compact_at: auto_compact_at(&config.compaction),
        compact_when_full: config.compaction.auto != smith_config::AutoCompact::Never,
        pack: packs(&config.compaction, summarizer),
        fresh_steps: config
            .harness
            .for_model(model_info.and_then(|m| m.harness.as_ref()))
            .step_mode
            == smith_config::StepMode::Goal,
        images: model_info
            .and_then(|m| m.supports_images)
            .unwrap_or(provider_cfg.kind != smith_config::ProviderKind::OpenaiCompatible),
    })
}

/// The model's price: what config says, field by field over what smith knows. Configured input and output prices
/// replace the built-in ones whole (the long-prompt prices with them).
fn price(
    info: Option<&smith_config::ModelInfo>,
    known: Option<smith_config::KnownModel>,
) -> Option<Price> {
    let configured = info.and_then(|m| m.input_usd_per_mtok.zip(m.output_usd_per_mtok));
    let cached = info.and_then(|m| m.cached_input_usd_per_mtok);
    match (configured, known) {
        (Some((input, output)), _) => Some(Price {
            input_usd_per_mtok: input,
            output_usd_per_mtok: output,
            cached_input_usd_per_mtok: cached,
            long_context: None,
        }),
        (None, Some(k)) => Some(Price {
            input_usd_per_mtok: k.input_usd_per_mtok,
            output_usd_per_mtok: k.output_usd_per_mtok,
            cached_input_usd_per_mtok: cached.or(Some(k.cached_input_usd_per_mtok)),
            long_context: k.long_context,
        }),
        (None, None) => None,
    }
}

/// When a model's conversations compact on their own (`[compaction]`), in percent of the window.
fn auto_compact_at(compaction: &smith_config::CompactionConfig) -> Option<u8> {
    (compaction.auto != smith_config::AutoCompact::Never)
        .then_some(compaction.at_percent.clamp(10, 95))
}

/// Whether they compact by packing rather than by the model's summary: `pack`, or `remote` on a server on a
/// loopback address, where a summary of a full window can take minutes.
fn packs(
    compaction: &smith_config::CompactionConfig,
    provider: &smith_config::ProviderConfig,
) -> bool {
    let local = provider
        .base_url
        .as_deref()
        .is_some_and(crate::models::is_loopback);
    match compaction.auto {
        smith_config::AutoCompact::Pack => true,
        smith_config::AutoCompact::Remote => local,
        smith_config::AutoCompact::Always | smith_config::AutoCompact::Never => false,
    }
}

fn ignored_notice(loaded: &smith_config::LoadedConfig) -> Option<String> {
    let project = loaded.project.as_ref()?;
    if loaded.ignored_project_keys.is_empty() {
        return None;
    }
    Some(format!(
        "ignored settings from the untrusted project config {}: {} (review it, then run `smith trust` to apply them)",
        project.file.display(),
        loaded.ignored_project_keys.join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_prices_win_over_built_in_ones() {
        use smith_config::{ModelInfo, ProviderKind, known_model};
        let known = known_model(ProviderKind::Anthropic, "claude-haiku-5-5");
        let built_in = price(None, known).expect("built in");
        assert_eq!(built_in.input_usd_per_mtok, 0.10);
        assert!(built_in.long_context.is_some());

        let cached_only = ModelInfo {
            cached_input_usd_per_mtok: Some(0.0),
            ..ModelInfo::default()
        };
        let p = price(Some(&cached_only), known).expect("price");
        assert_eq!(
            (p.input_usd_per_mtok, p.cached_input_usd_per_mtok),
            (0.10, Some(0.0))
        );

        let own = ModelInfo {
            input_usd_per_mtok: Some(1.0),
            output_usd_per_mtok: Some(2.0),
            ..ModelInfo::default()
        };
        let p = price(Some(&own), known).expect("price");
        assert_eq!((p.input_usd_per_mtok, p.long_context), (1.0, None));
        assert_eq!(price(None, None), None);
    }

    #[test]
    fn warns_only_for_home_its_parents_and_roots() {
        let home = Path::new("/home/u");
        let warn = |root: &str| broad_workspace_warning(Path::new(root), Some(home));
        assert!(warn("/home/u").is_some_and(|w| w.contains("your home directory")));
        assert!(warn("/home").is_some_and(|w| w.contains("above your home")));
        assert!(warn("/").is_some_and(|w| w.contains("filesystem root")));
        assert_eq!(warn("/home/u/code/app"), None);
        assert_eq!(warn("/tmp/scratch"), None);
        assert!(broad_workspace_warning(Path::new("/"), None).is_some());
    }

    #[test]
    fn a_models_effort_comes_from_its_config() {
        let config: Config = toml::from_str(
            r#"
            version = 1
            [providers.lm]
            kind = "openai-compatible"
            base_url = "http://localhost:1234/v1"
            [providers.lm.models."google/gemma"]
            effort = "off"
            "#,
        )
        .expect("config");
        let effort = |id| model_setup(&config, id, None).expect("setup").effort;
        assert_eq!(effort("lm/google/gemma"), Some(smith_config::Effort::Off));
        assert_eq!(effort("lm/other"), None);
    }
}
