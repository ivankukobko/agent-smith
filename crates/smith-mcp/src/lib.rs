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
//! - A server's prompts are slash commands for the user (`/server:prompt`), pinned the same way. Its resources are
//!   attached by the user (`@server:uri`) or read by the model with a `server__read_resource` tool, which is
//!   approved like the server's own tools.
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
use smith_tools::{
    Activity, CallSummary, PromptArgument, Server, ServerContent, ServerPrompt, Tool, ToolError,
    ToolResult, Workspace,
};

mod client;
mod http;
mod oauth;

pub use client::{
    CallOutput, Client, Launch, McpError, Offers, PROTOCOL_VERSION, PromptDef, ResourceDef, ToolDef,
};
pub use http::TokenSource;
pub use oauth::{AuthStore, Credentials, OAuthTarget, OAuthTokens, login};

/// How long a server may take to start and list its tools.
pub const START_TIMEOUT: Duration = Duration::from_secs(30);
/// The longest one call may take (the session's `tool_timeout_secs` usually stops it sooner).
const CALL_TIMEOUT: Duration = Duration::from_secs(600);
/// The longest smith waits for a prompt or a resource the user asked for.
const ASK_TIMEOUT: Duration = Duration::from_secs(60);
/// Resources offered for completion, and listed for the model, at most.
const MAX_RESOURCES: usize = 1000;
const MAX_LISTED_RESOURCES: usize = 100;
/// The tool, after the server's name, with which the model reads its resources.
const READ_RESOURCE: &str = "read_resource";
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
    /// The servers that have prompts or resources.
    pub servers: Vec<Arc<dyn Server>>,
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
            Ok((tools, server, notices)) => {
                started.notices.extend(notices);
                started.servers.extend(server);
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

type StartResult = Result<(Vec<Arc<dyn Tool>>, Option<Arc<dyn Server>>, Vec<String>), String>;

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
    let mut notices = Vec::new();
    // The tools work without these, so a server that can't list them still starts.
    let mut unlisted = |what: &str, e: McpError| {
        notices.push(format!(
            "mcp server {}: can't list its {what}: {e}",
            server.name
        ));
    };
    let prompts = client.list_prompts(options.timeout);
    // Not known, rather than none: nothing is checked against the pins, or pinned.
    let has_prompts = client.offers.prompts && prompts.is_ok();
    let prompts = prompts.unwrap_or_else(|e| {
        unlisted("prompts", e);
        Vec::new()
    });
    let resources: Vec<String> = client
        .list_resources(options.timeout)
        .unwrap_or_else(|e| {
            unlisted("resources", e);
            Vec::new()
        })
        .into_iter()
        .filter(|r| !r.template)
        .map(|r| r.uri)
        .take(MAX_RESOURCES)
        .collect();
    let client = Arc::new(client);
    let key = server.pin_key();
    let defs = accepted(
        server,
        options.pins,
        "tool",
        |p| p.check(&key, &defs),
        &defs,
        &mut notices,
    )?;
    let prompts = if has_prompts {
        let check = |p: &PinStore| p.check_prompts(&key, &prompts);
        accepted(
            server,
            options.pins,
            "prompt",
            check,
            &prompts,
            &mut notices,
        )?
    } else {
        Vec::new()
    };
    let more: String = [(prompts.len(), "prompt"), (resources.len(), "resource")]
        .into_iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, what)| format!(", {n} {what}(s)"))
        .collect();
    notices.push(format!(
        "mcp server {} ({}): {} tool(s){more}, {}",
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
    let mut tools: Vec<Arc<dyn Tool>> = defs
        .into_iter()
        .map(|def| Arc::new(McpTool::new(&server.name, def, kind, client.clone())) as Arc<dyn Tool>)
        .collect();
    let offers = client.offers;
    if offers.resources {
        let reader = ReadResource::new(&server.name, kind, client.clone());
        // A server that has such a tool itself knows better.
        if !tools.iter().any(|t| t.name() == reader.name()) {
            tools.push(Arc::new(reader));
        }
    }
    let connected = (offers.prompts || offers.resources).then(|| {
        Arc::new(McpServer::new(&server.name, prompts, resources, client)) as Arc<dyn Server>
    });
    Ok((tools, connected, notices))
}

/// Those of `defs` that match their pins (all, without a pin store), with notices about the others.
fn accepted<T: Clone>(
    server: &ServerConfig,
    pins: Option<&PinStore>,
    what: &str,
    check: impl Fn(&PinStore) -> io::Result<Checked<T>>,
    defs: &[T],
    notices: &mut Vec<String>,
) -> Result<Vec<T>, String> {
    let Some(pins) = pins else {
        return Ok(defs.to_vec());
    };
    let name = &server.name;
    let checked = check(pins).map_err(|e| {
        format!("mcp server {name} did not start: cannot read or save its pins: {e}")
    })?;
    if checked.first_use && !checked.accepted.is_empty() {
        notices.push(format!(
            "mcp server {name}: pinned its {} {what}(s); if their descriptions change, they are withheld until \
             you run `smith mcp pin {name}`",
            checked.accepted.len(),
        ));
    }
    if !checked.changed.is_empty() {
        notices.push(format!(
            "warning: mcp server {name}: {what}(s) {} are new or changed since you pinned them, so they are not \
             offered. Review them with `smith mcp list` and accept them with `smith mcp pin {name}`",
            checked.changed.join(", "),
        ));
    }
    Ok(checked.accepted)
}

/// What a server has, as it describes it.
#[derive(Debug, Clone, Default)]
pub struct Listed {
    pub info: String,
    pub tools: Vec<ToolDef>,
    pub prompts: Vec<PromptDef>,
    pub resources: Vec<ResourceDef>,
}

/// Starts `server` alone and lists what it has, unpinned (for `smith mcp list` and `pin`). The server stops when
/// this returns.
pub fn list_server(server: &ServerConfig, options: &StartOptions<'_>) -> Result<Listed, McpError> {
    let client = connect(server, options)?;
    Ok(Listed {
        info: client.server_info.clone(),
        tools: client.list_tools(options.timeout)?,
        prompts: client.list_prompts(options.timeout)?,
        resources: client.list_resources(options.timeout)?,
    })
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
                // A server the user gave the network to may be Docker's client, or talk to a local database.
                Some(sb) => sb
                    .with_network(*network)
                    .with_unix_sockets(*network)
                    .wrap(&program, &args),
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
                | "GLIBC_TUNABLES"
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
                Ok(out) if out.is_error => Err(ToolError::Failed(if out.content.text.is_empty() {
                    "the tool reported an error".into()
                } else {
                    out.content.text
                })),
                Ok(out) => Ok(returned(out.content)),
                Err(e) => Err(ToolError::Io(e.to_string())),
            }
        })
    }

    fn summarize(&self, _: &Value) -> CallSummary {
        CallSummary::new(format!("{}: {}", self.server, self.tool), Activity::Other)
    }
}

/// A result's text, with its images left where the session looks for them.
fn returned(content: ServerContent) -> String {
    if !content.images.is_empty() {
        let _ =
            smith_tools::IMAGE_SINK.try_with(|sink| smith_util::lock(sink).extend(content.images));
    }
    if content.text.is_empty() {
        return "(no output)".into();
    }
    content.text
}

/// Lists a server's resources, or reads one, for the model. Approved like the server's tools; the list is a result
/// like any other rather than part of the description, so it needs no pin.
#[derive(Debug)]
struct ReadResource {
    qualified: String,
    server: String,
    description: String,
    kind: ToolKind,
    client: Arc<Client>,
}

impl ReadResource {
    fn new(server: &str, kind: ToolKind, client: Arc<Client>) -> Self {
        Self {
            qualified: qualified_name(server, READ_RESOURCE),
            server: server.to_owned(),
            description: format!(
                "Read a resource of the MCP server `{server}` by its URI, or list its resources when called \
                 without one."
            ),
            kind,
            client,
        }
    }
}

impl Tool for ReadResource {
    fn name(&self) -> &str {
        &self.qualified
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "uri": {"type": "string", "description": "The resource's URI. Leave it out to list them."}
            },
            "additionalProperties": false
        })
    }

    fn kind(&self) -> ToolKind {
        self.kind
    }

    fn call(&self, _: Arc<Workspace>, input: Value) -> BoxFuture<'static, ToolResult> {
        let client = self.client.clone();
        Box::pin(async move {
            let uri = match input.get("uri") {
                None | Some(Value::Null) => None,
                Some(Value::String(uri)) => Some(uri.trim().to_owned()).filter(|u| !u.is_empty()),
                Some(_) => return Err(ToolError::InvalidInput("`uri` must be a string".into())),
            };
            let content = ask(move || match uri {
                Some(uri) => client.read_resource(&uri, CALL_TIMEOUT),
                None => client.list_resources(CALL_TIMEOUT).map(|r| ServerContent {
                    text: resource_list(&r),
                    images: Vec::new(),
                }),
            })
            .await
            .map_err(ToolError::Io)?;
            Ok(returned(content))
        })
    }

    fn summarize(&self, input: &Value) -> CallSummary {
        let title = match input["uri"].as_str().map(str::trim) {
            Some(uri) if !uri.is_empty() => format!("{}: read {}", self.server, one_line(uri, 300)),
            _ => format!("{}: list resources", self.server),
        };
        CallSummary::new(title, Activity::Read)
    }
}

fn resource_list(resources: &[ResourceDef]) -> String {
    if resources.is_empty() {
        return "The server lists no resources.".into();
    }
    let mut out = String::new();
    for r in resources.iter().take(MAX_LISTED_RESOURCES) {
        let kind = if r.template {
            " (a template: fill in the braces)"
        } else {
            ""
        };
        out.push_str(&format!("{}{kind}", one_line(&r.uri, 500)));
        for text in [&r.name, &r.description] {
            let text = one_line(text, 200);
            if !text.is_empty() {
                out.push_str(&format!(" - {text}"));
            }
        }
        out.push('\n');
    }
    if resources.len() > MAX_LISTED_RESOURCES {
        let more = resources.len() - MAX_LISTED_RESOURCES;
        out.push_str(&format!("… and {more} more\n"));
    }
    out
}

/// `text` on one line, cut at `max` characters.
fn one_line(text: &str, max: usize) -> String {
    let words = text.split(|c: char| c.is_whitespace() || c.is_control());
    let line = words
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    smith_util::truncate_chars(&line, max)
}

/// Runs a blocking request off the async runtime.
async fn ask(
    request: impl FnOnce() -> Result<ServerContent, McpError> + Send + 'static,
) -> Result<ServerContent, String> {
    tokio::task::spawn_blocking(request)
        .await
        .map_err(|e| format!("the request failed: {e}"))?
        .map_err(|e| e.to_string())
}

/// A server's prompts and resources, for the user.
#[derive(Debug)]
struct McpServer {
    name: String,
    prompts: Vec<ServerPrompt>,
    resources: Vec<String>,
    client: Arc<Client>,
}

impl McpServer {
    fn new(
        name: &str,
        prompts: Vec<PromptDef>,
        resources: Vec<String>,
        client: Arc<Client>,
    ) -> Self {
        let mut seen = std::collections::HashSet::new();
        let prompts = prompts
            .into_iter()
            .map(|p| ServerPrompt {
                command: prompt_command(name, &p.name),
                description: one_line(&p.description, 200),
                arguments: p.arguments,
                name: p.name,
            })
            // Two names can become one command; the first keeps it.
            .filter(|p| seen.insert(p.command.clone()))
            .collect();
        Self {
            name: name.to_owned(),
            prompts,
            resources,
            client,
        }
    }
}

/// What the user types after `/` for a server's prompt: `server:prompt`.
pub fn prompt_command(server: &str, prompt: &str) -> String {
    format!("{}:{}", command_part(server), command_part(prompt))
}

/// `name` as part of a slash command, which is letters, digits, `-` and `_`.
fn command_part(name: &str) -> String {
    let safe = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    name.chars()
        .map(|c| if safe(c) { c } else { '_' })
        .take(MAX_NAME_CHARS)
        .collect()
}

impl Server for McpServer {
    fn name(&self) -> &str {
        &self.name
    }

    fn prompts(&self) -> &[ServerPrompt] {
        &self.prompts
    }

    fn resources(&self) -> &[String] {
        &self.resources
    }

    fn offers_resources(&self) -> bool {
        self.client.offers.resources
    }

    fn get_prompt(
        &self,
        prompt: &str,
        arguments: Vec<(String, String)>,
    ) -> BoxFuture<'static, Result<ServerContent, String>> {
        let (client, prompt) = (self.client.clone(), prompt.to_owned());
        Box::pin(ask(move || {
            client.get_prompt(&prompt, &arguments, ASK_TIMEOUT)
        }))
    }

    fn read_resource(&self, uri: &str) -> BoxFuture<'static, Result<ServerContent, String>> {
        let (client, uri) = (self.client.clone(), uri.to_owned());
        Box::pin(ask(move || client.read_resource(&uri, ASK_TIMEOUT)))
    }
}

/// Servers start in parallel: one read-modify-write of the pin file at a time.
static PIN_FILE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Hashes of each server's tools and prompts, as the user accepted them: `<state dir>/mcp-pins.json`.
#[derive(Debug, Clone)]
pub struct PinStore {
    path: PathBuf,
}

/// Server key (name and what it runs) → tool or prompt name → hash.
type Pins = BTreeMap<String, BTreeMap<String, String>>;

#[derive(Debug, Default, Serialize, Deserialize)]
struct PinFile {
    /// The tools.
    servers: Pins,
    /// Missing for servers pinned before smith read prompts: those are pinned at their next start.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    prompts: Pins,
}

/// What [`PinStore::check`] found.
#[derive(Debug)]
pub struct Checked<T> {
    /// Those that match their pins (all of them, the first time).
    pub accepted: Vec<T>,
    /// Names of those that are new or changed.
    pub changed: Vec<String>,
    pub first_use: bool,
}

/// Something a server describes and could change later.
trait Pinned: Clone {
    fn name(&self) -> &str;
    /// A hash of all that is shown of it.
    fn hash(&self) -> String;
}

impl Pinned for ToolDef {
    fn name(&self) -> &str {
        &self.name
    }

    /// What the model is told about a tool.
    fn hash(&self) -> String {
        hash_parts(&[
            &self.name,
            &self.description,
            &self.input_schema.to_string(),
        ])
    }
}

impl Pinned for PromptDef {
    fn name(&self) -> &str {
        &self.name
    }

    /// What the user is told about a prompt. Its text comes from the server at each use and can't be pinned.
    fn hash(&self) -> String {
        let arguments: Vec<_> = self
            .arguments
            .iter()
            .map(|PromptArgument { name, required }| (name, required))
            .collect();
        let arguments = serde_json::to_string(&arguments).unwrap_or_default();
        hash_parts(&[&self.name, &self.description, &arguments])
    }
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
    pub fn check(&self, key: &str, defs: &[ToolDef]) -> io::Result<Checked<ToolDef>> {
        self.check_in(|f| &mut f.servers, key, defs)
    }

    /// [`Self::check`] for prompts.
    pub fn check_prompts(&self, key: &str, defs: &[PromptDef]) -> io::Result<Checked<PromptDef>> {
        self.check_in(|f| &mut f.prompts, key, defs)
    }

    fn check_in<T: Pinned>(
        &self,
        pins: impl Fn(&mut PinFile) -> &mut Pins,
        key: &str,
        defs: &[T],
    ) -> io::Result<Checked<T>> {
        let defs = dedup_defs(defs);
        let _one = PIN_FILE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut file = self.load()?;
        let Some(pinned) = pins(&mut file).get(key) else {
            pins(&mut file).insert(key.to_owned(), hashes(&defs));
            self.save(&file)?;
            return Ok(Checked {
                accepted: defs,
                changed: Vec::new(),
                first_use: true,
            });
        };
        let (accepted, changed): (Vec<_>, Vec<_>) =
            defs.into_iter().partition(|d| matches_pin(pinned, d));
        Ok(Checked {
            accepted,
            changed: changed.iter().map(|d| d.name().to_owned()).collect(),
            first_use: false,
        })
    }

    /// Accepts what `listed` has as the server's tools and prompts from now on.
    pub fn pin(&self, server: &ServerConfig, listed: &Listed) -> io::Result<()> {
        let _one = PIN_FILE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut file = self.load()?;
        let key = server.pin_key();
        file.servers
            .insert(key.clone(), hashes(&dedup_defs(&listed.tools)));
        file.prompts
            .insert(key, hashes(&dedup_defs(&listed.prompts)));
        self.save(&file)
    }

    /// Whether each tool and each prompt of `listed` matches the server's pins: `None` if the server has none for
    /// tools, or for prompts.
    pub fn status(&self, server: &ServerConfig, listed: &Listed) -> io::Result<PinStatus> {
        fn all<T: Pinned>(pins: &Pins, key: &str, defs: &[T]) -> Option<Vec<bool>> {
            let pins = pins.get(key)?;
            Some(defs.iter().map(|d| matches_pin(pins, d)).collect())
        }
        let file = self.load()?;
        let key = server.pin_key();
        Ok(PinStatus {
            tools: all(&file.servers, &key, &listed.tools),
            prompts: all(&file.prompts, &key, &listed.prompts),
        })
    }

    fn load(&self) -> io::Result<PinFile> {
        match fs::read_to_string(&self.path) {
            Ok(text) => serde_json::from_str(&text).map_err(io::Error::other),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(PinFile::default()),
            Err(e) => Err(e),
        }
    }

    fn save(&self, file: &PinFile) -> io::Result<()> {
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
        }
        let bytes = serde_json::to_vec_pretty(file).map_err(io::Error::other)?;
        smith_util::private::write_atomic(&self.path, &bytes)
    }
}

/// What [`PinStore::status`] found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PinStatus {
    pub tools: Option<Vec<bool>>,
    pub prompts: Option<Vec<bool>>,
}

fn matches_pin<T: Pinned>(pins: &BTreeMap<String, String>, def: &T) -> bool {
    pins.get(def.name()) == Some(&def.hash())
}

fn dedup_defs<T: Pinned>(defs: &[T]) -> Vec<T> {
    let mut seen = std::collections::HashSet::new();
    defs.iter()
        .filter(|d| seen.insert(d.name().to_owned()))
        .cloned()
        .collect()
}

fn hashes<T: Pinned>(defs: &[T]) -> BTreeMap<String, String> {
    defs.iter()
        .map(|d| (d.name().to_owned(), d.hash()))
        .collect()
}

fn hash_parts(parts: &[&str]) -> String {
    let mut h = Sha256::new();
    for part in parts {
        h.update(part.as_bytes());
        h.update([0]);
    }
    smith_util::hex_encode(&h.finalize())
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
    fn a_server_cannot_set_what_the_loader_and_libc_read() {
        for name in ["LD_PRELOAD", "DYLD_INSERT_LIBRARIES", "GLIBC_TUNABLES"] {
            assert!(is_loader_env(name), "{name}");
        }
        assert!(!is_loader_env("GITHUB_TOKEN"));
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
