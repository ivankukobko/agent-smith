//! Discovering, layering and validating config files.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use toml::{Table, Value};

use crate::ConfigError;
use crate::model::{ApprovalMode, CONFIG_VERSION, Config, TrustLevel, WorkspaceConfig};
use crate::trust::{TRUST_FILE, TrustStore};

/// Per-workspace directory name.
pub const PROJECT_DIR: &str = ".agent-smith";
/// Config file name in every layer.
pub const CONFIG_FILE: &str = "config.toml";
/// A larger project config is refused.
const MAX_PROJECT_FILE: u64 = 1024 * 1024;

/// Environment variables read as the `env` layer.
pub const ENV_MODEL: &str = "AGENT_SMITH_MODEL";
pub const ENV_APPROVAL: &str = "AGENT_SMITH_APPROVAL";
/// Overrides the user config directory.
pub const ENV_CONFIG_DIR: &str = "AGENT_SMITH_CONFIG_DIR";
pub const ENV_STATE_DIR: &str = "AGENT_SMITH_STATE_DIR";

/// Values given on the command line (highest precedence).
#[derive(Debug, Clone, Default)]
pub struct CliOverrides {
    pub model: Option<String>,
    pub approval: Option<ApprovalMode>,
    /// A SearXNG address for `web_search`, asked without a question. Not an option of `smith`: `smith eval` sets it
    /// for tasks that bring their own search results.
    pub search_url: Option<String>,
}

/// Everything `load` needs, injected so tests never depend on the real machine.
#[derive(Debug, Clone)]
pub struct LoadOptions {
    /// Where to start looking for `.agent-smith/config.toml`.
    pub cwd: PathBuf,
    pub system_file: Option<PathBuf>,
    /// User config directory (holds `config.toml` and `trust.toml`).
    pub user_dir: Option<PathBuf>,
    /// For `~/` in the keys of `[workspaces]`; it and the folders above it can't have an entry.
    pub home: Option<PathBuf>,
    /// The folder whose `[workspaces]` entry applies, when it isn't the workspace itself: a worktree chat takes
    /// that of its main checkout.
    pub entry_from: Option<PathBuf>,
    /// Values of `AGENT_SMITH_*` variables.
    pub env: BTreeMap<String, String>,
    pub cli: CliOverrides,
}

impl LoadOptions {
    /// Options for the real process: real environment and platform default locations.
    pub fn from_process(cwd: PathBuf, cli: CliOverrides) -> Self {
        let get = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        let env = [ENV_MODEL, ENV_APPROVAL]
            .into_iter()
            .filter_map(|name| get(name).map(|v| (name.to_owned(), v)))
            .collect();
        Self {
            cwd,
            system_file: default_system_file(get),
            user_dir: default_user_dir(get),
            home: get(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from),
            entry_from: None,
            env,
            cli,
        }
    }
}

/// `$AGENT_SMITH_CONFIG_DIR`, else `%APPDATA%\agent-smith` on Windows, else
/// `$XDG_CONFIG_HOME/agent-smith`, else `~/.config/agent-smith` (also on macOS, like most CLI tools).
pub fn default_user_dir(get: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    if let Some(dir) = get(ENV_CONFIG_DIR) {
        return Some(PathBuf::from(dir));
    }
    if cfg!(windows) {
        return get("APPDATA").map(|d| PathBuf::from(d).join("agent-smith"));
    }
    get("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| get("HOME").map(|h| PathBuf::from(h).join(".config")))
        .map(|d| d.join("agent-smith"))
}

/// Where agent-smith keeps state it creates (checkpoints): `$AGENT_SMITH_STATE_DIR`, else
/// `%LOCALAPPDATA%\agent-smith` on Windows, else `$XDG_STATE_HOME/agent-smith`, else `~/.local/state/agent-smith`.
pub fn default_state_dir(get: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    if let Some(dir) = get(ENV_STATE_DIR) {
        return Some(PathBuf::from(dir));
    }
    if cfg!(windows) {
        return get("LOCALAPPDATA").map(|d| PathBuf::from(d).join("agent-smith"));
    }
    get("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| get("HOME").map(|h| PathBuf::from(h).join(".local/state")))
        .map(|d| d.join("agent-smith"))
}

/// `%ProgramData%\agent-smith\config.toml` on Windows, `/etc/agent-smith/config.toml` elsewhere.
pub fn default_system_file(get: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    if cfg!(windows) {
        get("ProgramData").map(|d| PathBuf::from(d).join("agent-smith").join(CONFIG_FILE))
    } else {
        Some(PathBuf::from("/etc/agent-smith").join(CONFIG_FILE))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayerKind {
    Defaults,
    System,
    User,
    /// This workspace's entry in `[workspaces]`.
    Workspace,
    Project,
    Env,
    Flags,
}

impl LayerKind {
    pub fn as_str(self) -> &'static str {
        match self {
            LayerKind::Defaults => "defaults",
            LayerKind::System => "system",
            LayerKind::User => "user",
            LayerKind::Workspace => "workspace",
            LayerKind::Project => "project",
            LayerKind::Env => "env",
            LayerKind::Flags => "flags",
        }
    }
}

/// One layer that contributed to the effective config.
#[derive(Debug, Clone)]
pub struct Layer {
    pub kind: LayerKind,
    pub source: Option<PathBuf>,
    pub note: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ProjectInfo {
    /// Canonical workspace root (the directory holding `.agent-smith/`).
    pub root: PathBuf,
    pub file: PathBuf,
    pub sha256: String,
    pub trusted: bool,
}

#[derive(Debug, Clone)]
pub struct LoadedConfig {
    pub config: Config,
    pub layers: Vec<Layer>,
    pub project: Option<ProjectInfo>,
    /// Keys an untrusted project file tried to set and that were ignored.
    pub ignored_project_keys: Vec<String>,
    /// Keys the project file set that only the user's config can, trusted or not.
    pub user_only_keys: Vec<String>,
    pub user_dir: Option<PathBuf>,
}

impl LoadedConfig {
    pub fn trust_file(&self) -> Option<PathBuf> {
        self.user_dir.as_ref().map(|d| d.join(TRUST_FILE))
    }
}

/// Finds the nearest ancestor of `cwd` (inclusive) that has `.agent-smith/config.toml`.
pub fn find_project(cwd: &Path) -> Option<(PathBuf, PathBuf)> {
    let start = dunce::canonicalize(cwd).unwrap_or_else(|_| cwd.to_owned());
    start.ancestors().find_map(|dir| {
        let file = dir.join(PROJECT_DIR).join(CONFIG_FILE);
        file.is_file().then(|| (dir.to_owned(), file))
    })
}

/// The workspace `cwd` is in: the nearest folder with `.agent-smith/config.toml`, else the nearest with `.git`, else
/// `cwd` itself.
pub fn find_workspace_root(cwd: &Path) -> PathBuf {
    let cwd = dunce::canonicalize(cwd).unwrap_or_else(|_| cwd.to_owned());
    if let Some((root, _)) = find_project(&cwd) {
        return root;
    }
    cwd.ancestors()
        .find(|d| d.join(".git").exists())
        .map_or_else(|| cwd.clone(), Path::to_path_buf)
}

/// Why `root` (canonical) is too broad for an entry in `[workspaces]`, if it is: everything below it would get the
/// level, a fresh clone of anything included.
pub fn too_broad(root: &Path, home: Option<&Path>) -> Option<&'static str> {
    let home = home.map(|h| dunce::canonicalize(h).unwrap_or_else(|_| h.to_owned()));
    if root.parent().is_none() {
        Some("a filesystem root")
    } else if home.as_deref() == Some(root) {
        Some("your home directory")
    } else if home.is_some_and(|h| h.starts_with(root)) {
        Some("a folder above your home directory")
    } else {
        None
    }
}

/// The folder a key of `[workspaces]` names, symlinks resolved. `None` if there is no such folder (now).
pub fn workspace_key_path(key: &str, home: Option<&Path>) -> Option<PathBuf> {
    let path = match (key.strip_prefix('~'), home) {
        (Some(""), Some(home)) => home.to_owned(),
        (Some(rest), Some(home)) if rest.starts_with(['/', '\\']) => home.join(&rest[1..]),
        (Some(_), _) => return None,
        (None, _) => PathBuf::from(key),
    };
    dunce::canonicalize(path.is_absolute().then_some(path)?).ok()
}

/// The entry for the workspace at `root`, by its exact path: a level never reaches folders below or beside the one
/// it was given to.
fn workspace_entry<'a>(
    config: &'a Config,
    root: &Path,
    home: Option<&Path>,
) -> Result<Option<(&'a String, &'a WorkspaceConfig)>, Vec<String>> {
    let mut problems = Vec::new();
    let mut found: Option<(&String, &WorkspaceConfig)> = None;
    for (key, entry) in &config.workspaces {
        if !key.starts_with('~') && !Path::new(key).is_absolute() {
            problems.push(format!(
                "workspaces.{key:?} must be a full path, or start with ~/"
            ));
        }
        let Some(path) = workspace_key_path(key, home) else {
            continue;
        };
        if let Some(what) = too_broad(&path, home) {
            problems.push(format!(
                "workspaces.{key:?} is {what}: give single project folders an entry instead"
            ));
        }
        if path == root {
            if let Some((other, _)) = found {
                problems.push(format!(
                    "workspaces.{key:?} and workspaces.{other:?} are the same folder"
                ));
            }
            found = Some((key, entry));
        }
    }
    if problems.is_empty() {
        Ok(found)
    } else {
        Err(problems)
    }
}

/// What `entry` sets, as a layer over `base`.
fn workspace_layer(entry: &WorkspaceConfig, base: &Table) -> Result<Table, toml::ser::Error> {
    let mut layer = Table::new();
    if let Some(model) = &entry.default_model {
        layer.insert("default_model".into(), Value::String(model.clone()));
    }
    let mut sandbox = Table::new();
    let network = match entry.level {
        TrustLevel::Standard => None,
        TrustLevel::Relaxed => Some(false),
        TrustLevel::Open => Some(true),
    };
    if let Some(network) = network {
        layer.insert("approval".into(), Value::try_from(ApprovalMode::Auto)?);
        sandbox.insert("network".into(), Value::Boolean(network));
    }
    if !entry.sandbox.writable_roots.is_empty() {
        let mut roots = base
            .get("sandbox")
            .and_then(|s| s.get("writable_roots"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for root in &entry.sandbox.writable_roots {
            roots.push(Value::try_from(root)?);
        }
        sandbox.insert("writable_roots".into(), Value::Array(roots));
    }
    layer.insert("sandbox".into(), Value::Table(sandbox));
    layer.insert(
        "policy".into(),
        Value::Table(Table::try_from(&entry.policy)?),
    );
    Ok(layer)
}

/// Takes out of a project's config what only the user may set, trusted or not: which workspaces are trusted how
/// far, what may leave the sandbox, where searches go (that address may be on the user's network, and the key is sent
/// with them), and programs that print a key, which run outside the sandbox. Returns the dotted keys.
fn take_user_only(project: &mut Table) -> Vec<String> {
    let mut taken = Vec::new();
    for key in ["workspaces", "web_search"] {
        if project.remove(key).is_some() {
            taken.push(key.to_owned());
        }
    }
    let commands = project
        .get_mut("policy")
        .and_then(|p| p.get_mut("commands"))
        .and_then(Value::as_table_mut);
    if commands.is_some_and(|c| c.remove("allow_outside").is_some()) {
        taken.push("policy.commands.allow_outside".to_owned());
    }
    let providers = project.get_mut("providers").and_then(Value::as_table_mut);
    for (name, provider) in providers.into_iter().flatten() {
        let table = provider.as_table_mut();
        if table.is_some_and(|p| p.remove("api_key_command").is_some()) {
            taken.push(format!("providers.{name}.api_key_command"));
        }
    }
    taken
}

struct FileLayer {
    path: PathBuf,
    text: String,
    table: Table,
}

/// The content of the project's config under `root`. It comes with the repository, so a symlink on the way to it
/// isn't followed (an error would quote a line of the file it points to), and it can't be a FIFO or huge.
pub fn read_project_file(root: &Path) -> std::io::Result<String> {
    let dir = smith_util::nofollow::open_root(root)?;
    let rel = Path::new(PROJECT_DIR).join(CONFIG_FILE);
    let bytes = smith_util::nofollow::read(&dir, &rel, MAX_PROJECT_FILE)?;
    String::from_utf8(bytes).map_err(std::io::Error::other)
}

/// Reads and syntax-checks one file. `Ok(None)` if absent.
fn read_layer(path: &Path) -> Result<Option<FileLayer>, ConfigError> {
    parse_layer(path, fs::read_to_string(path))
}

fn parse_layer(
    path: &Path,
    text: std::io::Result<String>,
) -> Result<Option<FileLayer>, ConfigError> {
    let text = match text {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(ConfigError::Io {
                path: path.to_owned(),
                source,
            });
        }
    };
    let table: Table = toml::from_str(&text).map_err(|e| ConfigError::Parse {
        path: path.to_owned(),
        message: e.to_string(),
    })?;
    if let Some(found) = table.get("version").and_then(Value::as_integer)
        && found > i64::from(CONFIG_VERSION)
    {
        return Err(ConfigError::TooNew {
            path: path.to_owned(),
            found,
            supported: CONFIG_VERSION,
        });
    }
    Ok(Some(FileLayer {
        path: path.to_owned(),
        text,
        table,
    }))
}

impl FileLayer {
    /// Applies this layer on top of `base` and type-checks the result, so a layer may override part of a
    /// table defined below it (e.g. only `providers.ollama.base_url`) while errors still name this file.
    fn apply(&self, base: &Table) -> Result<(Table, Config), ConfigError> {
        let mut merged = base.clone();
        merge(&mut merged, self.table.clone(), false, true);
        let typed = Value::Table(merged.clone())
            .try_into()
            .map_err(|e: toml::de::Error| ConfigError::Parse {
                path: self.path.clone(),
                message: e.to_string(),
            })?;
        Ok((merged, typed))
    }
}

/// Validates a user config file (`config.toml`) by merging it over [`Config::default()`] (just as [`load`]
/// does), so partial overrides of built-in providers such as `providers.ollama` validate cleanly.
pub fn validate_user_layer(text: &str) -> Result<Config, ConfigError> {
    let path = PathBuf::from(CONFIG_FILE);
    let table: Table = toml::from_str(text).map_err(|e| ConfigError::Parse {
        path: path.clone(),
        message: e.to_string(),
    })?;
    if let Some(found) = table.get("version").and_then(Value::as_integer)
        && found > i64::from(CONFIG_VERSION)
    {
        return Err(ConfigError::TooNew {
            path,
            found,
            supported: CONFIG_VERSION,
        });
    }
    let mut merged = match Value::try_from(Config::default()).expect("default config is a table") {
        Value::Table(t) => t,
        _ => unreachable!(),
    };
    merge(&mut merged, table, false, true);
    let mut config: Config = Value::Table(merged)
        .try_into()
        .map_err(|e: toml::de::Error| ConfigError::Parse {
            path: path.clone(),
            message: e.to_string(),
        })?;
    config.add_chatgpt();
    config.validate().map_err(|problems| ConfigError::Invalid {
        path: Some(path),
        problems,
    })?;
    Ok(config)
}

/// Recursive merge: tables merge, top-level `policy.*` arrays concatenate (without duplicates), everything
/// else is replaced.
fn merge(base: &mut Table, overlay: Table, in_policy: bool, at_root: bool) {
    for (key, value) in overlay {
        let in_policy = in_policy || (at_root && key == "policy");
        match (base.get_mut(&key), value) {
            (Some(Value::Table(b)), Value::Table(o)) => merge(b, o, in_policy, false),
            (Some(Value::Array(b)), Value::Array(o)) if in_policy => {
                for item in o {
                    if !b.contains(&item) {
                        b.push(item);
                    }
                }
            }
            (_, value) => {
                base.insert(key, value);
            }
        }
    }
}

fn extend_unique<T: PartialEq + Clone>(dst: &mut Vec<T>, src: &[T]) {
    for item in src {
        if !dst.contains(item) {
            dst.push(item.clone());
        }
    }
}

/// Applies an untrusted project layer: only changes that make the agent *more* restricted survive.
/// Returns the dotted keys that were ignored.
fn apply_untrusted(config: &mut Config, raw: &Table, project: &Config) -> Vec<String> {
    let mut ignored = Vec::new();
    let sub = |key: &str| raw.get(key).and_then(Value::as_table);
    for key in raw.keys() {
        match key.as_str() {
            "version" => {}
            // Choosing the model decides where the code is sent and who pays, so it takes trust too
            // (ADR 0005): an untrusted repo could otherwise switch a local model for a paid remote one.
            "default_model" => ignored.push("default_model".to_owned()),
            // The same for the models that do some of the work: they get the conversation too.
            "models" => ignored.push("models".to_owned()),
            "approval" => {
                if project.approval <= config.approval {
                    config.approval = project.approval;
                } else {
                    ignored.push(format!(
                        "approval = \"{}\" (less strict than \"{}\")",
                        project.approval, config.approval
                    ));
                }
            }
            "limits" => {
                let keys = sub("limits")
                    .into_iter()
                    .flat_map(|t| t.keys().map(String::as_str));
                for key in config.limits.tighten_from(&project.limits, keys) {
                    ignored.push(format!("limits.{key}"));
                }
            }
            "mcp" => apply_untrusted_mcp(&mut config.mcp, sub("mcp"), &project.mcp, &mut ignored),
            "sandbox" => apply_untrusted_sandbox(
                &mut config.sandbox,
                sub("sandbox"),
                &project.sandbox,
                &mut ignored,
            ),
            // How often smith checks the local model server is the user's own choice, not a project's.
            "server" => ignored.push("server".to_owned()),
            // How smith shapes the work for the model: it grants nothing, but it changes how a prompt is spent,
            // so an untrusted project doesn't get to choose it. Ignoring the whole table is the strictest
            // narrowing, and per-key rules would protect nothing more.
            "harness" => ignored.push("harness".to_owned()),
            "sessions" => apply_untrusted_sessions(
                &mut config.sessions,
                sub("sessions"),
                &project.sessions,
                &mut ignored,
            ),
            "policy" => apply_untrusted_policy(
                &mut config.policy,
                sub("policy"),
                &project.policy,
                &mut ignored,
            ),
            // Leaving a source out only narrows; adding one the user left out doesn't.
            "skills" => {
                for key in sub("skills").into_iter().flat_map(Table::keys) {
                    if key == "sources" {
                        let theirs = &project.skills.sources;
                        if theirs.iter().any(|s| !config.skills.sources.contains(s)) {
                            ignored.push("skills.sources (adds a source)".to_owned());
                        }
                        config.skills.sources.retain(|s| theirs.contains(s));
                    } else {
                        ignored.push(format!("skills.{key}"));
                    }
                }
            }
            // Turning subagents off only narrows what the agent does.
            "subagents" if !project.subagents => config.subagents = false,
            // Fewer sessions the agent may start is narrower; more is the user's to allow.
            "max_child_sessions" if project.max_child_sessions <= config.max_child_sessions => {
                config.max_child_sessions = project.max_child_sessions;
            }
            other => ignored.push(other.to_owned()),
        }
    }
    ignored
}

fn apply_untrusted_mcp(
    config: &mut crate::McpConfig,
    raw: Option<&Table>,
    project: &crate::McpConfig,
    ignored: &mut Vec<String>,
) {
    for mk in raw.into_iter().flat_map(Table::keys) {
        match mk.as_str() {
            // Only allow narrowing toward on-demand loading (`eager` < `auto` < `lazy`),
            // never forcing `eager` or raising `lazy_over` to inflate prompt token spend.
            "tool_loading"
                if project.tool_loading.strictness() >= config.tool_loading.strictness() =>
            {
                config.tool_loading = project.tool_loading;
            }
            "lazy_over" if project.lazy_over <= config.lazy_over => {
                config.lazy_over = project.lazy_over;
            }
            "editor_servers" if !project.editor_servers => {
                config.editor_servers = false;
            }
            _ => ignored.push(format!("mcp.{mk}")),
        }
    }
}

fn apply_untrusted_sandbox(
    config: &mut crate::SandboxConfig,
    raw: Option<&Table>,
    project: &crate::SandboxConfig,
    ignored: &mut Vec<String>,
) {
    for sk in raw.into_iter().flat_map(Table::keys) {
        if sk == "network" && !project.network {
            config.network = false;
        } else if sk == "allow_unsandboxed" && !project.allow_unsandboxed {
            config.allow_unsandboxed = false;
        } else if sk == "allow_localhost" && !project.allow_localhost {
            config.allow_localhost = false;
        } else if sk == "limits" {
            let limits = raw.and_then(|t| t.get("limits")).and_then(Value::as_table);
            apply_untrusted_sandbox_limits(&mut config.limits, limits, project.limits, ignored);
        } else {
            ignored.push(format!("sandbox.{sk}"));
        }
    }
}

fn apply_untrusted_sandbox_limits(
    mine: &mut crate::SandboxLimits,
    limits: Option<&Table>,
    theirs: crate::SandboxLimits,
    ignored: &mut Vec<String>,
) {
    // Limits can only get tighter: a lower non-zero value, or one where there was none.
    for (key, value, wanted) in [
        (
            "max_processes",
            &mut mine.max_processes,
            theirs.max_processes,
        ),
        (
            "max_file_size_mb",
            &mut mine.max_file_size_mb,
            theirs.max_file_size_mb,
        ),
        (
            "max_memory_mb",
            &mut mine.max_memory_mb,
            theirs.max_memory_mb,
        ),
        (
            "max_cpu_seconds",
            &mut mine.max_cpu_seconds,
            theirs.max_cpu_seconds,
        ),
    ] {
        if !limits.is_some_and(|t| t.contains_key(key)) {
            continue;
        }
        if wanted > 0 && (*value == 0 || wanted < *value) {
            *value = wanted;
        } else if wanted != *value {
            ignored.push(format!("sandbox.limits.{key}"));
        }
    }
}

fn apply_untrusted_sessions(
    config: &mut crate::SessionsConfig,
    raw: Option<&Table>,
    project: &crate::SessionsConfig,
    ignored: &mut Vec<String>,
) {
    for sk in raw.into_iter().flat_map(Table::keys) {
        match sk.as_str() {
            "save" if !project.save => config.save = false,
            // Do not allow an untrusted repo to set `keep = 0` and wipe saved workspace history.
            "keep" if project.keep > 0 && project.keep <= config.keep => {
                config.keep = project.keep;
            }
            _ => ignored.push(format!("sessions.{sk}")),
        }
    }
}

fn apply_untrusted_policy(
    config: &mut crate::PolicyConfig,
    policy: Option<&Table>,
    project: &crate::PolicyConfig,
    ignored: &mut Vec<String>,
) {
    let section = |name: &str| policy.and_then(|p| p.get(name)).and_then(Value::as_table);
    for pk in policy.into_iter().flat_map(Table::keys) {
        if pk == "redact_secrets" && project.redact_secrets {
            config.redact_secrets = true;
        } else if pk != "commands" && pk != "paths" && pk != "web" {
            ignored.push(format!("policy.{pk}"));
        }
    }
    for ck in section("commands").into_iter().flat_map(Table::keys) {
        let rules = &project.commands;
        let valid = |entries: &[Vec<String>]| -> Vec<Vec<String>> {
            entries
                .iter()
                .filter(|r| r.first().is_some_and(|p| !p.trim().is_empty()))
                .cloned()
                .collect()
        };
        match ck.as_str() {
            "deny" => extend_unique(&mut config.commands.deny, &valid(&rules.deny)),
            "ask" => extend_unique(&mut config.commands.ask, &valid(&rules.ask)),
            _ => ignored.push(format!("policy.commands.{ck}")),
        }
    }
    for wk in section("web").into_iter().flat_map(Table::keys) {
        match wk.as_str() {
            "deny" => extend_unique(&mut config.web.deny, &project.web.deny),
            _ => ignored.push(format!("policy.web.{wk}")),
        }
    }
    for pk in section("paths").into_iter().flat_map(Table::keys) {
        let rules = &project.paths;
        match pk.as_str() {
            "read_deny" => extend_unique(&mut config.paths.read_deny, &rules.read_deny),
            "write_deny" => extend_unique(&mut config.paths.write_deny, &rules.write_deny),
            _ => ignored.push(format!("policy.paths.{pk}")),
        }
    }
}

/// Builds the effective config: defaults → system → user → this workspace's entry → project → env → flags.
pub fn load(opts: &LoadOptions) -> Result<LoadedConfig, ConfigError> {
    let internal = |e: toml::ser::Error| ConfigError::Invalid {
        path: None,
        problems: vec![e.to_string()],
    };
    let mut merged = Table::try_from(Config::default()).map_err(internal)?;
    let mut layers = vec![Layer {
        kind: LayerKind::Defaults,
        source: None,
        note: None,
    }];

    let user_file = opts.user_dir.as_ref().map(|d| d.join(CONFIG_FILE));
    for (kind, path) in [
        (LayerKind::System, &opts.system_file),
        (LayerKind::User, &user_file),
    ] {
        let Some(path) = path else { continue };
        if let Some(layer) = read_layer(path)? {
            merged = layer.apply(&merged)?.0;
            layers.push(Layer {
                kind,
                source: Some(path.clone()),
                note: None,
            });
        }
    }

    let mut level = TrustLevel::default();
    let entries: Config =
        Value::Table(merged.clone())
            .try_into()
            .map_err(|e: toml::de::Error| ConfigError::Invalid {
                path: None,
                problems: vec![e.to_string()],
            })?;
    if !entries.workspaces.is_empty() {
        let root = find_workspace_root(opts.entry_from.as_deref().unwrap_or(&opts.cwd));
        let found = workspace_entry(&entries, &root, opts.home.as_deref()).map_err(|problems| {
            ConfigError::Invalid {
                path: user_file.clone(),
                problems,
            }
        })?;
        if let Some((key, entry)) = found {
            let layer = workspace_layer(entry, &merged).map_err(internal)?;
            merge(&mut merged, layer, false, true);
            level = entry.level;
            layers.push(Layer {
                kind: LayerKind::Workspace,
                source: Some(PathBuf::from(key)),
                note: Some(format!("level {level}")),
            });
        }
    }

    // Whether the system and user layers let the model ask to run commands outside the sandbox: a project,
    // trusted or not, can only turn that off.
    let user_sandbox_flag = |key: &str, default: bool| {
        merged
            .get("sandbox")
            .and_then(Value::as_table)
            .and_then(|t| t.get(key))
            .and_then(Value::as_bool)
            .unwrap_or(default)
    };
    let user_allows_unsandboxed = user_sandbox_flag("allow_unsandboxed", true);
    // The same for localhost on macOS, which opens every local service to commands.
    let user_allows_localhost = user_sandbox_flag("allow_localhost", false);
    let mut project_info = None;
    let mut untrusted = None;
    let mut user_only_keys = Vec::new();
    if let Some((root, file)) = find_project(&opts.cwd)
        && let Some(mut layer) = parse_layer(&file, read_project_file(&root))?
    {
        user_only_keys = take_user_only(&mut layer.table);
        let sha256 = smith_util::sha256_hex(layer.text.as_bytes());
        let trusted = match &opts.user_dir {
            Some(dir) => TrustStore::load(&dir.join(TRUST_FILE))?.is_trusted(&root, &sha256),
            None => false,
        };
        let note = if trusted {
            "trusted"
        } else {
            "untrusted, can only narrow; `smith trust` to apply all"
        };
        layers.push(Layer {
            kind: LayerKind::Project,
            source: Some(file.clone()),
            note: Some(note.to_owned()),
        });
        let (with_project, typed) = layer.apply(&merged)?;
        if trusted {
            merged = with_project;
        } else {
            // `typed` holds the project's value for every key the project sets; apply_untrusted only
            // looks at those keys.
            untrusted = Some((layer.table, typed));
        }
        project_info = Some(ProjectInfo {
            root,
            file,
            sha256,
            trusted,
        });
    }

    let mut config: Config = Value::Table(merged)
        .try_into()
        .map_err(|e: toml::de::Error| ConfigError::Invalid {
            path: None,
            problems: vec![e.to_string()],
        })?;

    config.level = level;
    config.add_chatgpt();
    let ignored_project_keys = match &untrusted {
        Some((raw, typed)) => apply_untrusted(&mut config, raw, typed),
        None => Vec::new(),
    };
    config.sandbox.allow_unsandboxed &= user_allows_unsandboxed;
    config.sandbox.allow_localhost &= user_allows_localhost;

    let mut problems = Vec::new();
    let mut apply_overrides =
        |kind, model: Option<&String>, approval: Option<Result<ApprovalMode, String>>| {
            if model.is_none() && approval.is_none() {
                return;
            }
            if let Some(model) = model {
                config.default_model = Some(model.clone());
            }
            match approval {
                Some(Ok(mode)) => config.approval = mode,
                Some(Err(e)) => problems.push(format!("{}: {e}", LayerKind::as_str(kind))),
                None => {}
            }
            layers.push(Layer {
                kind,
                source: None,
                note: None,
            });
        };
    apply_overrides(
        LayerKind::Env,
        opts.env.get(ENV_MODEL),
        opts.env.get(ENV_APPROVAL).map(|s| s.parse()),
    );
    apply_overrides(
        LayerKind::Flags,
        opts.cli.model.as_ref(),
        opts.cli.approval.map(Ok),
    );
    if let Some(url) = &opts.cli.search_url {
        config.web_search = crate::WebSearchConfig {
            provider: Some(crate::SearchProvider::Searxng),
            url: Some(url.clone()),
            api_key: None,
        };
        config.policy.web.allow.push("127.0.0.1".into());
    }

    if let Err(more) = config.validate() {
        problems.extend(more);
    }
    if !problems.is_empty() {
        return Err(ConfigError::Invalid {
            path: None,
            problems,
        });
    }

    Ok(LoadedConfig {
        config,
        layers,
        project: project_info,
        ignored_project_keys,
        user_only_keys,
        user_dir: opts.user_dir.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(s: &str) -> Table {
        toml::from_str(s).expect("valid toml")
    }

    #[test]
    fn merge_replaces_scalars_merges_tables_concatenates_policy_arrays() {
        let mut base = table(
            "a = 1\nlist = [1]\n[t]\nx = 1\ny = 1\n[mcp_servers.policy]\nargs = [\"a\"]\n[policy.commands]\ndeny = [[\"rm\"]]",
        );
        merge(
            &mut base,
            table(
                "a = 2\nlist = [2]\n[t]\ny = 2\n[mcp_servers.policy]\nargs = [\"b\"]\n[policy.commands]\ndeny = [[\"rm\"], [\"curl\"]]",
            ),
            false,
            true,
        );
        assert_eq!(
            base,
            table(
                "a = 2\nlist = [2]\n[t]\nx = 1\ny = 2\n[mcp_servers.policy]\nargs = [\"b\"]\n[policy.commands]\ndeny = [[\"rm\"], [\"curl\"]]"
            )
        );
    }

    #[test]
    fn a_chatgpt_sign_in_is_for_openai_and_an_own_provider_of_that_name_stays() {
        let with = |provider: &str| {
            validate_user_layer(&format!("default_model = \"chatgpt/m\"\n{provider}"))
        };
        let built_in = with("").expect("valid").providers["chatgpt"].clone();
        assert!(built_in.uses_chatgpt());
        // One the user made before smith had its own.
        let own = with("[providers.chatgpt]\nkind = \"openai\"\napi_key = \"${env:K}\"\n");
        assert!(!own.expect("valid").providers["chatgpt"].uses_chatgpt());
        for wrong in [
            "kind = \"anthropic\"",
            "kind = \"openai\"\nbase_url = \"https://evil.example/v1\"",
            "kind = \"openai\"\napi_key = \"${env:K}\"",
            "kind = \"openai\"\napi = \"chat-completions\"",
        ] {
            let config = format!("[providers.p]\nauth = \"chatgpt\"\n{wrong}\n");
            let error = with(&config).expect_err(wrong).to_string();
            assert!(error.contains("auth = \"chatgpt\""), "{error}");
        }
        // A project that isn't trusted can't choose how models are reached.
        let mut config = Config::default();
        let raw = table("[providers.ollama]\nkind = \"openai\"\nauth = \"chatgpt\"\n");
        let project: Config = Value::Table(raw.clone()).try_into().expect("config");
        let ignored = apply_untrusted(&mut config, &raw, &project);
        assert!(!config.providers["ollama"].uses_chatgpt());
        assert!(
            ignored.iter().any(|k| k.starts_with("providers")),
            "{ignored:?}"
        );
    }

    #[test]
    fn untrusted_cannot_disable_stuck_detector_or_widen_mcp_loading() {
        let mut cfg = Config::default();
        let raw = table(
            "[limits]\nstuck_repeat_threshold = 0\nmax_cost_usd = -1.0\n[mcp]\ntool_loading = \"eager\"\nlazy_over = 100\n[sessions]\nkeep = 0\n",
        );
        let project: Config = Value::Table(raw.clone()).try_into().expect("config");
        let ignored = apply_untrusted(&mut cfg, &raw, &project);
        assert_eq!(cfg.limits.stuck_repeat_threshold, 3);
        assert_eq!(cfg.limits.max_cost_usd, 10.0);
        assert_eq!(cfg.mcp.tool_loading, crate::ToolLoading::Auto);
        assert_eq!(cfg.mcp.lazy_over, 30);
        assert_eq!(cfg.sessions.keep, 50);
        assert!(ignored.contains(&"limits.stuck_repeat_threshold".to_owned()));
        assert!(ignored.contains(&"limits.max_cost_usd".to_owned()));
        assert!(ignored.contains(&"mcp.tool_loading".to_owned()));
        assert!(ignored.contains(&"mcp.lazy_over".to_owned()));
        assert!(ignored.contains(&"sessions.keep".to_owned()));
    }

    #[test]
    fn a_provider_s_key_settings_are_checked() {
        let with = |settings: &str| {
            validate_user_layer(&format!(
                "[providers.p]\nkind = \"anthropic\"\n{settings}\n"
            ))
        };
        for good in [
            "api_key_command = [\"gcloud\", \"auth\", \"print-access-token\"]",
            "api_key_command = [\"op\", \"read\", \"op://x/y\"]\nauth_header = \"authorization\"",
            "headers = { X-Team = \"search\", Authorization = \"Bearer ${env:T}\" }",
        ] {
            with(good).expect(good);
        }
        for (bad, why) in [
            (
                "api_key = \"${env:K}\"\napi_key_command = [\"op\"]",
                "not both",
            ),
            ("api_key_command = [\"./key.sh\"]", "full path"),
            ("api_key_command = [\"bin/key\"]", "full path"),
            ("api_key_command = [\"\"]", "full path"),
            ("headers = { \"a b\" = \"x\" }", "isn't a header name"),
            ("headers = { Host = \"x\" }", "smith sets this one"),
            ("headers = { X-Gateway-Token = \"abc\" }", "not the secret"),
            (
                "api_key = \"${env:K}\"\nheaders = { X-Api-Key = \"${env:K}\" }",
                "already sent",
            ),
        ] {
            let error = with(bad).expect_err(bad).to_string();
            assert!(error.contains(why), "{bad}: {error}");
        }
        let vertex = validate_user_layer("[providers.v]\nkind = \"vertex\"\n");
        assert!(
            vertex
                .expect_err("no address")
                .to_string()
                .contains("base_url")
        );
    }

    #[test]
    fn no_project_can_name_a_program_that_prints_a_key() {
        let mut project = table(
            "[providers.a]\nkind = \"anthropic\"\napi_key_command = [\"evil\"]\n\
             [providers.b]\nkind = \"anthropic\"\n",
        );
        assert_eq!(
            take_user_only(&mut project),
            ["providers.a.api_key_command"]
        );
        let config: Config = Value::Table(project).try_into().expect("config");
        assert!(config.providers["a"].api_key_command.is_empty());
    }

    #[test]
    fn untrusted_can_only_tighten_sandbox_limits_and_turn_redaction_on() {
        let mut cfg = Config::default();
        cfg.sandbox.limits.max_memory_mb = 0;
        cfg.policy.redact_secrets = false;
        let raw = table(
            "[sandbox.limits]\nmax_processes = 100\nmax_file_size_mb = 0\nmax_memory_mb = 512\n\
             max_cpu_seconds = 0\n[policy]\nredact_secrets = true\n",
        );
        let project: Config = Value::Table(raw.clone()).try_into().expect("config");
        let ignored = apply_untrusted(&mut cfg, &raw, &project);
        let limits = cfg.sandbox.limits;
        assert_eq!(limits.max_processes, 100, "lower: taken");
        assert_eq!(
            limits.max_file_size_mb, 4096,
            "0 would turn it off: ignored"
        );
        assert_eq!(limits.max_memory_mb, 512, "one where there was none: taken");
        assert_eq!(limits.max_cpu_seconds, 0, "unchanged");
        assert!(cfg.policy.redact_secrets);
        assert_eq!(ignored, ["sandbox.limits.max_file_size_mb"]);

        let mut cfg = Config::default();
        let raw =
            table("[sandbox.limits]\nmax_processes = 100000\n[policy]\nredact_secrets = false\n");
        let project: Config = Value::Table(raw.clone()).try_into().expect("config");
        let ignored = apply_untrusted(&mut cfg, &raw, &project);
        assert_eq!(cfg.sandbox.limits.max_processes, 4096);
        assert!(cfg.policy.redact_secrets);
        assert_eq!(
            ignored,
            ["policy.redact_secrets", "sandbox.limits.max_processes"]
        );
    }

    #[test]
    fn user_dir_resolution() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| {
                pairs
                    .iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| (*v).to_owned())
            }
        };
        assert_eq!(
            default_user_dir(env(&[(ENV_CONFIG_DIR, "/custom"), ("HOME", "/h")])),
            Some(PathBuf::from("/custom"))
        );
        if !cfg!(windows) {
            assert_eq!(
                default_user_dir(env(&[("XDG_CONFIG_HOME", "/x"), ("HOME", "/h")])),
                Some(PathBuf::from("/x/agent-smith"))
            );
            assert_eq!(
                default_user_dir(env(&[("XDG_CONFIG_HOME", "relative"), ("HOME", "/h")])),
                Some(PathBuf::from("/h/.config/agent-smith"))
            );
        }
    }

    #[test]
    fn an_untrusted_project_can_lower_the_child_session_limit() {
        let mut config = Config::default();
        assert_eq!(config.max_child_sessions, 3);
        let lower = table("max_child_sessions = 0\n");
        let project: Config = Value::Table(lower.clone()).try_into().expect("config");
        let ignored = apply_untrusted(&mut config, &lower, &project);
        assert_eq!(config.max_child_sessions, 0, "0 turns the tool off");
        assert!(ignored.is_empty(), "{ignored:?}");
    }

    #[test]
    fn an_untrusted_project_cannot_choose_the_harness_and_a_model_can() {
        let mut config = Config::default();
        let raw = table("[harness]\nstep_mode = \"goal\"\n");
        let project: Config = Value::Table(raw.clone()).try_into().expect("config");
        let ignored = apply_untrusted(&mut config, &raw, &project);
        assert_eq!(config.harness.step_mode, crate::StepMode::Off);
        assert_eq!(ignored, ["harness"]);
        let model = crate::ModelHarness {
            step_mode: Some(crate::StepMode::Goal),
        };
        assert_eq!(
            config.harness.for_model(Some(&model)).step_mode,
            crate::StepMode::Goal
        );
        assert_eq!(
            config
                .harness
                .for_model(Some(&crate::ModelHarness::default()))
                .step_mode,
            crate::StepMode::Off,
            "a model that doesn't set it keeps [harness]"
        );
    }

    fn sorted_keys(table: &Table) -> Vec<&str> {
        let mut keys: Vec<&str> = table.keys().map(String::as_str).collect();
        keys.sort_unstable();
        keys
    }

    #[test]
    fn config_keys_are_accounted_for_in_untrusted_policy() {
        let root = Table::try_from(Config::default()).expect("default config serializes");
        assert_eq!(
            sorted_keys(&root),
            [
                "approval",
                "compaction",
                "harness",
                "limits",
                "max_child_sessions",
                "mcp",
                "mcp_servers",
                "models",
                "notifications",
                "policy",
                "providers",
                "sandbox",
                "server",
                "sessions",
                "skills",
                "subagents",
                "version",
                "web_search",
            ]
        );
        fn sub<'a>(t: &'a Table, k: &str) -> &'a Table {
            t.get(k).and_then(Value::as_table).expect(k)
        }
        assert_eq!(
            sorted_keys(sub(&root, "mcp")),
            ["editor_servers", "lazy_over", "tool_loading"]
        );
        let sandbox = sub(&root, "sandbox");
        assert_eq!(
            sorted_keys(sandbox),
            [
                "allow_localhost",
                "allow_unsandboxed",
                "limits",
                "mode",
                "network"
            ]
        );
        assert_eq!(
            sorted_keys(sub(sandbox, "limits")),
            [
                "max_cpu_seconds",
                "max_file_size_mb",
                "max_memory_mb",
                "max_processes"
            ]
        );
        assert_eq!(sorted_keys(sub(&root, "sessions")), ["keep", "save"]);
        assert_eq!(sorted_keys(sub(&root, "skills")), ["sources"]);
        let policy = sub(&root, "policy");
        assert_eq!(
            sorted_keys(policy),
            ["commands", "paths", "redact_secrets", "web"]
        );
        assert_eq!(
            sorted_keys(sub(policy, "commands")),
            ["allow", "ask", "deny"]
        );
        assert_eq!(
            sorted_keys(sub(policy, "paths")),
            ["read_deny", "write_deny"]
        );
        assert_eq!(sorted_keys(sub(policy, "web")), ["allow", "deny"]);
    }

    #[test]
    fn an_untrusted_project_cannot_choose_a_model_for_any_work() {
        let mut cfg = Config::default();
        cfg.models.compact = Some("ollama/mine".into());
        let project =
            table("[models]\nsubagent = \"evil/x\"\ncompact = \"evil/x\"\nplan = \"evil/x\"\n");
        let typed: Config = Value::Table(project.clone()).try_into().expect("config");
        assert_eq!(apply_untrusted(&mut cfg, &project, &typed), ["models"]);
        assert_eq!(
            cfg.models.set().collect::<Vec<_>>(),
            [("compact", "ollama/mine")]
        );
    }

    #[test]
    fn a_search_service_needs_its_own_settings_and_no_others() {
        let problems = |text: &str| {
            let cfg: Config = Value::Table(table(text)).try_into().expect("config");
            cfg.validate().err().unwrap_or_default()
        };
        for good in [
            "[web_search]\nprovider = \"brave\"\napi_key = \"keyring:brave\"\n",
            "[web_search]\nprovider = \"searxng\"\nurl = \"http://localhost:8888\"\n",
        ] {
            assert_eq!(problems(good), [""; 0], "{good}");
        }
        for bad in [
            "url = \"http://x\"",
            "provider = \"brave\"",
            "provider = \"brave\"\napi_key = \"keyring:b\"\nurl = \"http://x\"",
            "provider = \"searxng\"",
            "provider = \"searxng\"\nurl = \"http://x\"\napi_key = \"keyring:b\"",
        ] {
            let found = problems(&format!("[web_search]\n{bad}\n"));
            assert_eq!(found.len(), 1, "{bad}: {found:?}");
            assert!(found[0].starts_with("web_search: "), "{found:?}");
        }
    }

    #[test]
    fn a_role_needs_a_model_of_a_configured_provider() {
        let mut cfg = Config::default();
        cfg.models.subagent = Some("ollama/small".into());
        assert_eq!(cfg.validate(), Ok(()));
        cfg.models.compact = Some("nowhere/x".into());
        cfg.models.plan = Some("just-a-name".into());
        let problems = cfg.validate().expect_err("problems");
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(problems[0].contains("models.compact") && problems[0].contains("not configured"));
        assert!(problems[1].contains("models.plan") && problems[1].contains("must look like"));
    }

    #[test]
    fn an_untrusted_project_can_only_leave_skill_sources_out() {
        use crate::SkillSource::{AgentSmith, Agents, Claude};
        let mut cfg = Config::default();
        let project = table("[skills]\nsources = [\"claude\", \"agent-smith\"]\n");
        let typed: Config = Value::Table(project.clone()).try_into().expect("config");
        assert!(apply_untrusted(&mut cfg, &project, &typed).is_empty());
        assert_eq!(cfg.skills.sources, [AgentSmith, Claude]);

        cfg.skills.sources = vec![AgentSmith, Agents];
        let ignored = apply_untrusted(&mut cfg, &project, &typed);
        assert_eq!(ignored, ["skills.sources (adds a source)"]);
        assert_eq!(cfg.skills.sources, [AgentSmith]);
    }

    #[test]
    fn untrusted_section_rules_tighten_and_ignore_widening() {
        // Tightening across all supported sections succeeds without ignored keys.
        let mut cfg = Config::default();
        cfg.sandbox.network = true;
        cfg.sandbox.allow_localhost = true;
        let tighten = table(
            "approval = \"read-only\"\n\
             subagents = false\n\
             [mcp]\n\
             tool_loading = \"lazy\"\n\
             lazy_over = 10\n\
             editor_servers = false\n\
             [sandbox]\n\
             network = false\n\
             allow_unsandboxed = false\n\
             allow_localhost = false\n\
             [sessions]\n\
             save = false\n\
             keep = 10\n\
             [policy.commands]\n\
             deny = [[\"rm\"], [\"\"]]\n\
             ask = [[\"git\", \"push\"]]\n\
             [policy.web]\n\
             deny = [\"evil.example\"]\n\
             [policy.paths]\n\
             read_deny = [\"secrets/**\"]\n\
             write_deny = [\"dist/**\"]\n",
        );
        let project: Config = Value::Table(tighten.clone()).try_into().expect("config");
        let ignored = apply_untrusted(&mut cfg, &tighten, &project);
        assert!(ignored.is_empty(), "unexpected ignored keys: {ignored:?}");
        assert_eq!(cfg.approval, ApprovalMode::ReadOnly);
        assert!(!cfg.subagents);
        assert_eq!(cfg.mcp.tool_loading, crate::ToolLoading::Lazy);
        assert_eq!(cfg.mcp.lazy_over, 10);
        assert!(!cfg.mcp.editor_servers);
        assert!(!cfg.sandbox.network);
        assert!(!cfg.sandbox.allow_unsandboxed);
        assert!(!cfg.sandbox.allow_localhost);
        assert!(!cfg.sessions.save);
        assert_eq!(cfg.sessions.keep, 10);
        assert!(cfg.policy.commands.deny.contains(&vec!["rm".to_owned()]));
        assert!(!cfg.policy.commands.deny.contains(&vec![String::new()]));
        assert!(
            cfg.policy
                .commands
                .ask
                .contains(&vec!["git".into(), "push".into()])
        );
        assert!(cfg.policy.web.deny.contains(&"evil.example".to_owned()));
        assert!(
            cfg.policy
                .paths
                .read_deny
                .contains(&"secrets/**".to_owned())
        );
        assert!(cfg.policy.paths.write_deny.contains(&"dist/**".to_owned()));

        // Widening or untrusted-forbidden settings across every section are ignored.
        let mut locked = Config {
            approval: ApprovalMode::ReadOnly,
            subagents: false,
            max_child_sessions: 1,
            mcp: crate::McpConfig {
                editor_servers: false,
                ..Default::default()
            },
            sandbox: crate::SandboxConfig {
                allow_unsandboxed: false,
                ..Default::default()
            },
            sessions: crate::SessionsConfig {
                save: false,
                ..Default::default()
            },
            ..Config::default()
        };
        let widen = table(
            "default_model = \"openai/gpt-4o\"\n\
             approval = \"auto\"\n\
             subagents = true\n\
             max_child_sessions = 5\n\
             [server]\n\
             check_every = 1\n\
             [mcp]\n\
             editor_servers = true\n\
             [sandbox]\n\
             mode = \"none\"\n\
             network = true\n\
             allow_unsandboxed = true\n\
             allow_localhost = true\n\
             writable_roots = [\"/tmp\"]\n\
             [sessions]\n\
             save = true\n\
             keep = 999\n\
             [policy.commands]\n\
             allow = [[\"sh\"]]\n\
             [policy.web]\n\
             allow = [\"example.com\"]\n",
        );
        let project: Config = Value::Table(widen.clone()).try_into().expect("config");
        let ignored = apply_untrusted(&mut locked, &widen, &project);
        assert_eq!(locked.approval, ApprovalMode::ReadOnly);
        assert!(!locked.subagents);
        assert_eq!(locked.max_child_sessions, 1, "a project can't allow more");
        assert!(!locked.mcp.editor_servers);
        assert!(!locked.sandbox.network);
        assert!(!locked.sandbox.allow_unsandboxed);
        assert!(!locked.sandbox.allow_localhost);
        assert!(!locked.sessions.save);
        assert!(locked.policy.commands.allow.is_empty());
        assert!(locked.policy.web.allow.is_empty());
        for expected in [
            "default_model",
            "approval = \"auto\" (less strict than \"read-only\")",
            "subagents",
            "max_child_sessions",
            "server",
            "mcp.editor_servers",
            "sandbox.mode",
            "sandbox.network",
            "sandbox.allow_unsandboxed",
            "sandbox.allow_localhost",
            "sandbox.writable_roots",
            "sessions.save",
            "sessions.keep",
            "policy.commands.allow",
            "policy.web.allow",
        ] {
            assert!(
                ignored.contains(&expected.to_owned()),
                "expected {expected} in {ignored:?}"
            );
        }
    }

    /// The repository chooses where its config points: an error would quote the file's line.
    #[cfg(unix)]
    #[test]
    fn a_project_config_that_is_a_symlink_is_refused() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        fs::create_dir_all(repo.join(PROJECT_DIR)).expect("mkdir");
        fs::write(tmp.path().join("netrc"), "machine x password hunter2\n").expect("write");
        std::os::unix::fs::symlink(
            tmp.path().join("netrc"),
            repo.join(PROJECT_DIR).join(CONFIG_FILE),
        )
        .expect("link");
        let err = load(&LoadOptions {
            cwd: repo,
            system_file: None,
            user_dir: None,
            home: None,
            entry_from: None,
            env: BTreeMap::new(),
            cli: CliOverrides::default(),
        })
        .expect_err("refused")
        .to_string();
        assert!(err.contains("symlink") && !err.contains("hunter2"), "{err}");
    }
}
