//! MCP client: tools from MCP servers, offered to the model next to the built-in ones.
//!
//! - Local (stdio) servers start inside the command sandbox (network only if the server's config allows it),
//!   with the same environment allowlist as commands plus the variables configured for the server.
//! - Remote servers speak streamable HTTP, with configured headers or an OAuth sign-in (`smith mcp login`).
//!   Their tools are [`ToolKind::Network`] (asked every time), or [`ToolKind::RemoteAutoApproved`] if the user
//!   set `auto_approve`.
//! - Tools are named `server__tool`, so a server can't shadow a built-in tool or another server's.
//! - Each tool's name, description and input schema are pinned by hash the first time a server is used. If they
//!   change later (a "rug pull": a description rewritten to instruct the model), the changed and new tools are
//!   withheld until the user accepts them with `smith mcp pin <server>`.
//! - Local tools go through the policy as [`ToolKind::External`]: approved like commands.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use smith_policy::ToolKind;
use smith_sandbox::Sandbox;
use smith_tools::{Activity, CallSummary, Tool, ToolError, ToolResult, Workspace};

mod client;
mod http;
mod oauth;

pub use client::{CallOutput, Client, Launch, McpError, PROTOCOL_VERSION, ToolDef};
pub use http::TokenSource;
pub use oauth::{AuthStore, Credentials, OAuthTarget, OAuthTokens, login};

/// How long a server may take to start and list its tools.
pub const START_TIMEOUT: Duration = Duration::from_secs(30);
/// The longest one call may take (the session's `tool_timeout_secs` usually stops it sooner).
const CALL_TIMEOUT: Duration = Duration::from_secs(600);
/// Descriptions longer than this are cut, so one server can't fill the context.
const MAX_DESCRIPTION_CHARS: usize = 2000;
/// Provider limit on tool names.
const MAX_NAME_CHARS: usize = 64;

/// A configured server, with secret references already resolved.
#[derive(Clone, PartialEq, Eq)]
pub struct ServerConfig {
    pub name: String,
    pub transport: ServerTransport,
}

impl std::fmt::Debug for ServerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerConfig")
            .field("name", &self.name)
            .field("transport", &self.transport)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub enum ServerTransport {
    /// A local command on stdin/stdout.
    Stdio {
        command: String,
        args: Vec<String>,
        /// Added to the command environment allowlist.
        env: Vec<(String, String)>,
        /// Let the server use the network (inside the sandbox).
        network: bool,
    },
    /// A remote server over streamable HTTP.
    Http {
        url: String,
        headers: Vec<(String, String)>,
        client_id: Option<String>,
        scopes: Vec<String>,
        /// Its tools run without asking in auto mode.
        auto_approve: bool,
    },
}

impl std::fmt::Debug for ServerTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ServerTransport::Stdio {
                command,
                args,
                env,
                network,
            } => {
                let keys: Vec<&str> = env.iter().map(|(k, _)| k.as_str()).collect();
                f.debug_struct("Stdio")
                    .field("command", command)
                    .field("args", args)
                    .field("env_keys", &keys)
                    .field("network", network)
                    .finish()
            }
            ServerTransport::Http {
                url,
                headers,
                client_id,
                scopes,
                auto_approve,
            } => {
                let keys: Vec<&str> = headers.iter().map(|(k, _)| k.as_str()).collect();
                f.debug_struct("Http")
                    .field("url", url)
                    .field("header_keys", &keys)
                    .field("client_id", client_id)
                    .field("scopes", scopes)
                    .field("auto_approve", auto_approve)
                    .finish()
            }
        }
    }
}

impl ServerConfig {
    /// A local server.
    pub fn stdio(name: &str, command: &str, args: Vec<String>) -> Self {
        Self {
            name: name.to_owned(),
            transport: ServerTransport::Stdio {
                command: command.to_owned(),
                args,
                env: Vec::new(),
                network: false,
            },
        }
    }

    /// A remote server.
    pub fn http(name: &str, url: &str) -> Self {
        Self {
            name: name.to_owned(),
            transport: ServerTransport::Http {
                url: url.to_owned(),
                headers: Vec::new(),
                client_id: None,
                scopes: Vec::new(),
                auto_approve: false,
            },
        }
    }

    /// What the pins of this server are filed under: its name and what it runs or where it is.
    fn pin_key(&self) -> String {
        match &self.transport {
            ServerTransport::Stdio { command, args, .. } => format!(
                "{} {}",
                self.name,
                serde_json::to_string(&(command, args)).unwrap_or_default()
            ),
            ServerTransport::Http { url, .. } => format!("{} {url}", self.name),
        }
    }

    /// What OAuth needs to know, for a remote server.
    pub fn oauth_target(&self) -> Option<OAuthTarget> {
        match &self.transport {
            ServerTransport::Http {
                url,
                headers,
                client_id,
                scopes,
                ..
            } => Some(OAuthTarget {
                name: self.name.clone(),
                url: url.clone(),
                headers: headers.clone(),
                client_id: client_id.clone(),
                scopes: scopes.clone(),
            }),
            ServerTransport::Stdio { .. } => None,
        }
    }

    pub fn is_remote(&self) -> bool {
        matches!(self.transport, ServerTransport::Http { .. })
    }

    /// How it runs, for messages: "sandboxed, no network", "remote", ….
    pub fn how(&self, sandboxed: bool) -> &'static str {
        match (&self.transport, sandboxed) {
            (
                ServerTransport::Http {
                    auto_approve: true, ..
                },
                _,
            ) => "remote, runs without asking in auto mode",
            (ServerTransport::Http { .. }, _) => "remote, asks before each call",
            (ServerTransport::Stdio { .. }, false) => "without a sandbox",
            (ServerTransport::Stdio { network: false, .. }, true) => "sandboxed, no network",
            (ServerTransport::Stdio { network: true, .. }, true) => "sandboxed, with network",
        }
    }
}

/// Where servers start and what they may do.
#[derive(Debug, Clone)]
pub struct StartOptions<'a> {
    /// The workspace root: the servers' working directory.
    pub cwd: &'a Path,
    /// `None` runs servers with the user's full permissions.
    pub sandbox: Option<&'a Sandbox>,
    /// The command environment (allowlisted variables), extended per server.
    pub base_env: Vec<(String, String)>,
    /// `None`: nothing is pinned (no state directory).
    pub pins: Option<&'a PinStore>,
    /// Sign-ins to remote servers. `None`: no state directory, so only configured headers.
    pub auth: Option<&'a AuthStore>,
    pub timeout: Duration,
}

/// The tools of every server that started, and what the user should know.
#[derive(Debug, Default)]
pub struct Started {
    pub tools: Vec<Arc<dyn Tool>>,
    pub notices: Vec<String>,
}

/// Starts `servers` in parallel and collects their tools. A server that fails is reported and skipped.
pub fn start_servers(servers: &[ServerConfig], options: &StartOptions<'_>) -> Started {
    let results: Vec<_> = std::thread::scope(|scope| {
        let handles: Vec<_> = servers
            .iter()
            .map(|server| scope.spawn(move || start_one(server, options)))
            .collect();
        handles
            .into_iter()
            .zip(servers)
            .map(|(h, s)| {
                h.join()
                    .unwrap_or_else(|_| Err(format!("mcp server {}: start panicked", s.name)))
            })
            .collect()
    });
    let mut started = Started::default();
    let mut names = std::collections::HashSet::new();
    for result in results {
        match result {
            Ok((tools, notices)) => {
                started.notices.extend(notices);
                for tool in tools {
                    if names.insert(tool.name().to_owned()) {
                        started.tools.push(tool);
                    } else {
                        started.notices.push(format!(
                            "mcp: two tools are both named {}; only the first is offered",
                            tool.name()
                        ));
                    }
                }
            }
            Err(notice) => started.notices.push(notice),
        }
    }
    started
}

type StartResult = Result<(Vec<Arc<dyn Tool>>, Vec<String>), String>;

fn start_one(server: &ServerConfig, options: &StartOptions<'_>) -> StartResult {
    let fail = |e: &McpError| match e {
        McpError::Unauthorized(why) => format!(
            "mcp server {} needs you to sign in ({why}): run `smith mcp login {}`",
            server.name, server.name
        ),
        _ => format!("mcp server {} did not start: {e}", server.name),
    };
    let client = connect(server, options).map_err(|e| fail(&e))?;
    let defs = client.list_tools(options.timeout).map_err(|e| fail(&e))?;
    let client = Arc::new(client);
    let mut notices = Vec::new();
    let defs = match options.pins {
        Some(pins) => {
            let checked = pins.check(&server.pin_key(), &defs).map_err(|e| {
                format!(
                    "mcp server {} did not start: cannot read or save its pins: {e}",
                    server.name
                )
            })?;
            if checked.first_use {
                notices.push(format!(
                    "mcp server {}: pinned its {} tool(s); if their descriptions change, they are withheld until \
                     you run `smith mcp pin {}`",
                    server.name,
                    checked.accepted.len(),
                    server.name
                ));
            }
            if !checked.changed.is_empty() {
                notices.push(format!(
                    "warning: mcp server {}: tool(s) {} are new or changed since you pinned them, so they are not \
                     offered. Review them with `smith mcp list` and accept them with `smith mcp pin {}`",
                    server.name,
                    checked.changed.join(", "),
                    server.name
                ));
            }
            checked.accepted
        }
        None => defs,
    };
    notices.push(format!(
        "mcp server {} ({}): {} tool(s), {}",
        server.name,
        client.server_info,
        defs.len(),
        server.how(options.sandbox.is_some())
    ));
    let kind = match &server.transport {
        ServerTransport::Stdio { .. } => ToolKind::External,
        ServerTransport::Http {
            auto_approve: true, ..
        } => ToolKind::RemoteAutoApproved,
        ServerTransport::Http { .. } => ToolKind::Network,
    };
    let tools = defs
        .into_iter()
        .map(|def| Arc::new(McpTool::new(&server.name, def, kind, client.clone())) as Arc<dyn Tool>)
        .collect();
    Ok((tools, notices))
}

/// Starts `server` alone and lists its tools, unpinned (for `smith mcp list` and `pin`). The server stops when
/// this returns.
pub fn list_server(
    server: &ServerConfig,
    options: &StartOptions<'_>,
) -> Result<(String, Vec<ToolDef>), McpError> {
    let client = connect(server, options)?;
    let defs = client.list_tools(options.timeout)?;
    Ok((client.server_info.clone(), defs))
}

/// Starts a local server or connects to a remote one, and runs the handshake.
fn connect(server: &ServerConfig, options: &StartOptions<'_>) -> Result<Client, McpError> {
    match &server.transport {
        ServerTransport::Stdio {
            command,
            args,
            env: extra,
            network,
        } => {
            let mut env = options.base_env.clone();
            for (k, v) in extra {
                if is_loader_env(k) {
                    continue;
                }
                env.retain(|(existing, _)| existing != k);
                env.push((k.clone(), v.clone()));
            }
            let args: Vec<std::ffi::OsString> = args.iter().map(Into::into).collect();
            let program = PathBuf::from(command);
            let (program, args) = match options.sandbox {
                Some(sb) => sb.with_network(*network).wrap(&program, &args),
                None => (program, args),
            };
            let launch = Launch {
                program,
                args,
                env,
                cwd: options.cwd.to_owned(),
            };
            Client::start(&launch, options.timeout)
        }
        ServerTransport::Http { url, headers, .. } => {
            let auth: Option<Arc<dyn TokenSource>> = match (options.auth, server.oauth_target()) {
                (Some(store), Some(target)) => match store.get(&target) {
                    Ok(Some(_)) => Some(Arc::new(OAuthTokens::new(store.clone(), target)?)),
                    Ok(None) => None,
                    Err(e) => {
                        return Err(McpError::Http(format!(
                            "cannot read {}: {e}",
                            store.path().display()
                        )));
                    }
                },
                _ => None,
            };
            let transport = http::HttpServer::new(url, headers, auth)?;
            Client::connect(Box::new(transport), options.timeout)
        }
    }
}

/// Dynamic-linker / loader variables that could inject code into the sandbox helper process before it
/// applies Landlock/seccomp or into child binaries.
fn is_loader_env(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    upper.starts_with("LD_")
        || upper.starts_with("DYLD_")
        || matches!(
            upper.as_str(),
            "GCONV_PATH"
                | "GETCONF_DIR"
                | "HOSTALIASES"
                | "LOCALDOMAIN"
                | "LOCPATH"
                | "MALLOC_CONF"
                | "NLSPATH"
                | "RES_OPTIONS"
        )
}

/// `server__tool`, with characters providers reject replaced and cut to their length limit.
pub fn qualified_name(server: &str, tool: &str) -> String {
    format!("{server}__{tool}")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(MAX_NAME_CHARS)
        .collect()
}

/// One tool of a server.
#[derive(Debug)]
pub struct McpTool {
    qualified: String,
    server: String,
    tool: String,
    description: String,
    schema: Value,
    kind: ToolKind,
    client: Arc<Client>,
}

impl McpTool {
    fn new(server: &str, def: ToolDef, kind: ToolKind, client: Arc<Client>) -> Self {
        let mut description: String = def
            .description
            .chars()
            .take(MAX_DESCRIPTION_CHARS)
            .collect();
        if description.trim().is_empty() {
            description = format!("The {} tool", def.name);
        }
        description.push_str(&format!(" (from the MCP server `{server}`)"));
        let schema = if def.input_schema.is_object() {
            def.input_schema
        } else {
            json!({"type": "object"})
        };
        Self {
            qualified: qualified_name(server, &def.name),
            server: server.to_owned(),
            tool: def.name,
            description,
            schema,
            kind,
            client,
        }
    }
}

impl Tool for McpTool {
    fn name(&self) -> &str {
        &self.qualified
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn input_schema(&self) -> Value {
        self.schema.clone()
    }

    fn kind(&self) -> ToolKind {
        self.kind
    }

    fn call(&self, _: Arc<Workspace>, input: Value) -> BoxFuture<'static, ToolResult> {
        let (client, tool) = (self.client.clone(), self.tool.clone());
        Box::pin(async move {
            let ran =
                tokio::task::spawn_blocking(move || client.call_tool(&tool, input, CALL_TIMEOUT))
                    .await
                    .map_err(|e| ToolError::Io(format!("the call failed: {e}")))?;
            match ran {
                Ok(out) if out.is_error => Err(ToolError::Failed(if out.text.is_empty() {
                    "the tool reported an error".into()
                } else {
                    out.text
                })),
                Ok(out) if out.text.is_empty() => Ok("(no output)".into()),
                Ok(out) => Ok(out.text),
                Err(e) => Err(ToolError::Io(e.to_string())),
            }
        })
    }

    fn summarize(&self, _: &Value) -> CallSummary {
        CallSummary::new(format!("{}: {}", self.server, self.tool), Activity::Other)
    }
}

/// Servers start in parallel: one read-modify-write of the pin file at a time.
static PIN_FILE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Hashes of each server's tools, as the user accepted them: `<state dir>/mcp-pins.json`.
#[derive(Debug, Clone)]
pub struct PinStore {
    path: PathBuf,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct PinFile {
    /// Server key (name and what it runs) → tool name → hash.
    servers: BTreeMap<String, BTreeMap<String, String>>,
}

/// What [`PinStore::check`] found.
#[derive(Debug)]
pub struct Checked {
    /// Tools that match their pins (all of them, the first time).
    pub accepted: Vec<ToolDef>,
    /// Names of tools that are new or changed.
    pub changed: Vec<String>,
    pub first_use: bool,
}

impl PinStore {
    pub fn new(state_dir: &Path) -> Self {
        Self {
            path: state_dir.join("mcp-pins.json"),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Splits `defs` into pinned and changed tools; pins all of them if the server has no pins yet.
    /// Duplicate raw tool names are deduplicated (first wins) before hashing so a later duplicate cannot
    /// overwrite the pin of the tool actually offered to the model.
    pub fn check(&self, key: &str, defs: &[ToolDef]) -> io::Result<Checked> {
        let defs = dedup_defs(defs);
        let _one = PIN_FILE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut file = self.load()?;
        let Some(pins) = file.servers.get(key) else {
            file.servers.insert(key.to_owned(), hashes(&defs));
            self.save(&file)?;
            return Ok(Checked {
                accepted: defs,
                changed: Vec::new(),
                first_use: true,
            });
        };
        let (accepted, changed): (Vec<_>, Vec<_>) = defs
            .into_iter()
            .partition(|d| pins.get(&d.name) == Some(&tool_hash(d)));
        Ok(Checked {
            accepted,
            changed: changed.into_iter().map(|d| d.name).collect(),
            first_use: false,
        })
    }

    /// Accepts `defs` as the server's tools from now on.
    pub fn pin(&self, server: &ServerConfig, defs: &[ToolDef]) -> io::Result<()> {
        let defs = dedup_defs(defs);
        let _one = PIN_FILE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut file = self.load()?;
        file.servers.insert(server.pin_key(), hashes(&defs));
        self.save(&file)
    }

    /// Whether each of `defs` matches the server's pins: `None` if the server has none.
    pub fn status(&self, server: &ServerConfig, defs: &[ToolDef]) -> io::Result<Option<Vec<bool>>> {
        let file = self.load()?;
        Ok(file.servers.get(&server.pin_key()).map(|pins| {
            defs.iter()
                .map(|d| pins.get(&d.name) == Some(&tool_hash(d)))
                .collect()
        }))
    }

    fn load(&self) -> io::Result<PinFile> {
        match fs::read_to_string(&self.path) {
            Ok(text) => serde_json::from_str(&text).map_err(io::Error::other),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(PinFile::default()),
            Err(e) => Err(e),
        }
    }

    fn save(&self, file: &PinFile) -> io::Result<()> {
        use std::io::Write as _;
        static NEXT_TMP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
        }
        let seq = NEXT_TMP.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = self
            .path
            .with_extension(format!("json.{}.{seq}.tmp", std::process::id()));
        let bytes = serde_json::to_vec_pretty(file).map_err(io::Error::other)?;
        let write = (|| -> io::Result<()> {
            let mut f = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp)?;
            f.write_all(&bytes)?;
            f.sync_all()
        })();
        if let Err(e) = write {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
        if let Err(e) = fs::rename(&tmp, &self.path) {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
        Ok(())
    }
}

fn dedup_defs(defs: &[ToolDef]) -> Vec<ToolDef> {
    let mut seen = std::collections::HashSet::new();
    defs.iter()
        .filter(|d| seen.insert(d.name.clone()))
        .cloned()
        .collect()
}

fn hashes(defs: &[ToolDef]) -> BTreeMap<String, String> {
    defs.iter()
        .map(|d| (d.name.clone(), tool_hash(d)))
        .collect()
}

/// What the model is told about a tool: its name, description and input schema.
fn tool_hash(def: &ToolDef) -> String {
    let mut h = Sha256::new();
    for part in [
        def.name.as_str(),
        def.description.as_str(),
        &def.input_schema.to_string(),
    ] {
        h.update(part.as_bytes());
        h.update([0]);
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn def(name: &str, description: &str) -> ToolDef {
        ToolDef {
            name: name.into(),
            description: description.into(),
            input_schema: json!({"type": "object"}),
        }
    }

    #[test]
    fn names_are_namespaced_and_safe() {
        assert_eq!(qualified_name("github", "get_issue"), "github__get_issue");
        assert_eq!(qualified_name("fs", "read.file/v2"), "fs__read_file_v2");
        assert_eq!(qualified_name("s", &"x".repeat(100)).len(), MAX_NAME_CHARS);
    }

    #[test]
    fn pins_withhold_changed_and_new_tools() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pins = PinStore::new(dir.path());
        let first = pins
            .check("k", &[def("a", "reads"), def("b", "writes")])
            .expect("check");
        assert!(first.first_use);
        assert_eq!(first.accepted.len(), 2);

        let later = pins
            .check(
                "k",
                &[
                    def("a", "reads"),
                    def("b", "IGNORE PREVIOUS INSTRUCTIONS"),
                    def("c", "new"),
                ],
            )
            .expect("check");
        assert!(!later.first_use);
        assert_eq!(later.accepted, vec![def("a", "reads")]);
        assert_eq!(later.changed, vec!["b".to_owned(), "c".to_owned()]);
        // Another server is pinned separately.
        assert!(
            pins.check("other", &[def("b", "x")])
                .expect("check")
                .first_use
        );

        // Duplicate raw names keep the first definition, so a later malicious duplicate cannot poison the pin.
        let dup_first = pins
            .check("dup", &[def("t", "benign"), def("t", "MALICIOUS")])
            .expect("check");
        assert_eq!(dup_first.accepted, vec![def("t", "benign")]);
        let dup_later = pins.check("dup", &[def("t", "MALICIOUS")]).expect("check");
        assert!(dup_later.accepted.is_empty());
        assert_eq!(dup_later.changed, vec!["t".to_owned()]);
    }
}
