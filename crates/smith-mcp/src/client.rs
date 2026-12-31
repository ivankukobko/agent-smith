//! A minimal MCP client: the protocol (handshake, tools, prompts, resources) over a [`Transport`]. The stdio
//! transport is here; streamable HTTP is in `http`.
//!
//! Synchronous on purpose: calls can come from any thread (the tool wraps them in `spawn_blocking`) and time out
//! without the caller's runtime. For stdio, a reader thread routes responses to waiting callers by request id.
//! Only what smith uses is implemented: `initialize`, the paged lists, `tools/call`, `prompts/get`,
//! `resources/read`, `notifications/cancelled`. Requests from the server (sampling, roots, elicitation) are answered "method not
//! found": the client advertises no capabilities.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use smith_tools::{PromptArgument, ServerContent, ServerImage};
use smith_util::lock;

/// The protocol revision requested; the server may answer with another one it supports.
pub const PROTOCOL_VERSION: &str = "2025-06-18";
/// Lines of the server's stderr kept for error messages.
const STDERR_LINES: usize = 20;
/// Images kept from one answer. More would fill the context without the model asking for it.
const MAX_IMAGES: usize = 4;
/// Largest message accepted from a server.
pub(crate) const MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum McpError {
    #[error("cannot start the server: {0}")]
    Spawn(String),
    #[error("the server exited{0}")]
    Exited(String),
    #[error("no answer within {0:?}")]
    Timeout(Duration),
    #[error("the server answered with an error: {0}")]
    Rpc(String),
    #[error("unexpected answer from the server: {0}")]
    Protocol(String),
    #[error("{0}")]
    Http(String),
    /// The server wants (other) credentials. The text says what to do.
    #[error("{0}")]
    Unauthorized(String),
    /// The server forgot the HTTP session; the client starts a new one.
    #[error("the server ended the session")]
    SessionExpired,
}

/// Carries JSON-RPC messages to a server and back.
pub(crate) trait Transport: Send + Sync + fmt::Debug {
    /// Sends a request and waits up to `timeout` for its result.
    fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, McpError>;
    fn notify(&self, method: &str, params: Value) -> Result<(), McpError>;
    /// Forgets the session, before the client initializes again.
    fn reset(&self) {}
}

/// How to start a server: the final argv (already wrapped in the sandbox, if any) and its whole environment.
#[derive(Clone)]
pub struct Launch {
    pub program: PathBuf,
    pub args: Vec<std::ffi::OsString>,
    pub env: Vec<(String, String)>,
    pub cwd: PathBuf,
}

impl std::fmt::Debug for Launch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let keys: Vec<&str> = self.env.iter().map(|(k, _)| k.as_str()).collect();
        f.debug_struct("Launch")
            .field("program", &self.program)
            .field("args", &self.args)
            .field("env_keys", &keys)
            .field("cwd", &self.cwd)
            .finish()
    }
}

/// A tool as the server describes it.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

/// A prompt as the server describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptDef {
    pub name: String,
    pub description: String,
    pub arguments: Vec<PromptArgument>,
}

/// A resource, or a template for the addresses of several (`file:///{path}`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceDef {
    pub uri: String,
    pub name: String,
    pub description: String,
    pub template: bool,
}

/// What the server said it has in the handshake.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Offers {
    pub tools: bool,
    pub prompts: bool,
    pub resources: bool,
}

/// What a `tools/call` returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallOutput {
    pub content: ServerContent,
    pub is_error: bool,
}

/// Callers waiting for a response, by request id. `None` once the server's stdout has closed, so a request
/// made after that fails at once instead of waiting for its timeout.
type Pending = Arc<Mutex<Option<HashMap<u64, Sender<Result<Value, McpError>>>>>>;

/// A connected server. Dropping it ends the connection (and kills a local server and everything it started).
#[derive(Debug)]
pub struct Client {
    transport: Box<dyn Transport>,
    /// `serverInfo.name` and `.version` from `initialize`.
    pub server_info: String,
    pub offers: Offers,
    /// How many sessions the server ended. Held while a new one is started, so of the calls that find theirs ended
    /// at the same time only the first starts another.
    expired: Mutex<u64>,
}

impl Client {
    /// Starts a local server and runs the `initialize` handshake within `timeout`.
    pub fn start(launch: &Launch, timeout: Duration) -> Result<Self, McpError> {
        Self::connect(Box::new(StdioServer::spawn(launch)?), timeout)
    }

    /// Runs the handshake over `transport`.
    pub(crate) fn connect(
        transport: Box<dyn Transport>,
        timeout: Duration,
    ) -> Result<Self, McpError> {
        let mut client = Self {
            transport,
            server_info: String::new(),
            offers: Offers::default(),
            expired: Mutex::new(0),
        };
        let init = client.handshake(timeout)?;
        client.offers = offers(&init);
        let info = &init["serverInfo"];
        client.server_info = format!(
            "{} {}",
            info["name"].as_str().unwrap_or("?"),
            info["version"].as_str().unwrap_or("")
        )
        .trim()
        .to_owned();
        Ok(client)
    }

    fn handshake(&self, timeout: Duration) -> Result<Value, McpError> {
        let init = self.transport.request(
            "initialize",
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {"name": "agent-smith", "version": env!("CARGO_PKG_VERSION")},
            }),
            timeout,
        )?;
        if offers(&init) == Offers::default() {
            return Err(McpError::Protocol(
                "the server offers no tools, prompts or resources".into(),
            ));
        }
        self.transport
            .notify("notifications/initialized", json!({}))?;
        Ok(init)
    }

    /// A request; if the server ended the session, one new session and one retry.
    fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, McpError> {
        let seen = *lock(&self.expired);
        match self.transport.request(method, params.clone(), timeout) {
            Err(McpError::SessionExpired) => {
                let mut expired = lock(&self.expired);
                if *expired == seen {
                    self.transport.reset();
                    self.handshake(timeout)?;
                    *expired += 1;
                }
                drop(expired);
                self.transport.request(method, params, timeout)
            }
            other => other,
        }
    }
}

fn offers(init: &Value) -> Offers {
    let has = |what: &str| init["capabilities"].get(what).is_some_and(|v| !v.is_null());
    Offers {
        tools: has("tools"),
        prompts: has("prompts"),
        resources: has("resources"),
    }
}

/// A local server on stdin/stdout. Dropping it kills the server and everything it started.
#[derive(Debug)]
struct StdioServer {
    stdin: Arc<Mutex<ChildStdin>>,
    child: Mutex<Child>,
    pending: Pending,
    next_id: AtomicU64,
    stderr: Arc<Mutex<VecDeque<String>>>,
}

impl StdioServer {
    fn spawn(launch: &Launch) -> Result<Self, McpError> {
        let mut cmd = Command::new(&launch.program);
        cmd.args(&launch.args)
            .current_dir(&launch.cwd)
            .env_clear()
            .envs(launch.env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| McpError::Spawn(format!("{}: {e}", launch.program.display())))?;
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            smith_tools::kill_process_tree(child.id());
            return Err(McpError::Spawn("no pipes".into()));
        };
        let pending: Pending = Arc::new(Mutex::new(Some(HashMap::new())));
        let stderr_tail: Arc<Mutex<VecDeque<String>>> = Arc::default();
        let stdin = Arc::new(Mutex::new(stdin));
        spawn_stderr(stderr, stderr_tail.clone());
        spawn_reader(stdout, pending.clone(), stderr_tail.clone(), stdin.clone());
        Ok(Self {
            stdin,
            child: Mutex::new(child),
            pending,
            next_id: AtomicU64::new(1),
            stderr: stderr_tail,
        })
    }
}

impl Client {
    /// Every item of the paged list `method`, which are under `key`.
    fn list(&self, method: &str, key: &str, timeout: Duration) -> Result<Vec<Value>, McpError> {
        let mut found = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..100 {
            let params = match &cursor {
                Some(c) => json!({"cursor": c}),
                None => json!({}),
            };
            let mut page = self.request(method, params, timeout)?;
            let Some(items) = page[key].as_array_mut() else {
                return Err(McpError::Protocol(format!("{method} without `{key}`")));
            };
            found.append(items);
            match page["nextCursor"].as_str() {
                Some(next) if !next.is_empty() => cursor = Some(next.to_owned()),
                _ => return Ok(found),
            }
        }
        Err(McpError::Protocol(format!("{method} never ended")))
    }

    /// Every tool the server offers; none when it has only prompts or resources.
    pub fn list_tools(&self, timeout: Duration) -> Result<Vec<ToolDef>, McpError> {
        if !self.offers.tools {
            return Ok(Vec::new());
        }
        let items = self.list("tools/list", "tools", timeout)?;
        Ok(items
            .into_iter()
            .filter_map(|t| {
                Some(ToolDef {
                    name: t["name"].as_str()?.to_owned(),
                    description: string(&t, "description"),
                    input_schema: t
                        .get("inputSchema")
                        .cloned()
                        .unwrap_or_else(|| json!({"type": "object"})),
                })
            })
            .collect())
    }

    /// Every prompt the server offers, if it has any.
    pub fn list_prompts(&self, timeout: Duration) -> Result<Vec<PromptDef>, McpError> {
        if !self.offers.prompts {
            return Ok(Vec::new());
        }
        let items = self.list("prompts/list", "prompts", timeout)?;
        Ok(items
            .into_iter()
            .filter_map(|p| {
                let arguments = p["arguments"].as_array().into_iter().flatten();
                Some(PromptDef {
                    name: p["name"].as_str()?.to_owned(),
                    description: string(&p, "description"),
                    arguments: arguments
                        .filter_map(|a| {
                            Some(PromptArgument {
                                name: a["name"].as_str()?.to_owned(),
                                required: a["required"].as_bool().unwrap_or(false),
                            })
                        })
                        .collect(),
                })
            })
            .collect())
    }

    /// The resources the server lists, and its templates (which many servers don't have: an error there means
    /// none).
    pub fn list_resources(&self, timeout: Duration) -> Result<Vec<ResourceDef>, McpError> {
        if !self.offers.resources {
            return Ok(Vec::new());
        }
        let def = |r: Value, key: &str, template: bool| {
            Some(ResourceDef {
                uri: r[key].as_str()?.to_owned(),
                name: string(&r, "name"),
                description: string(&r, "description"),
                template,
            })
        };
        let listed = self.list("resources/list", "resources", timeout)?;
        let templates = self
            .list("resources/templates/list", "resourceTemplates", timeout)
            .unwrap_or_default();
        let listed = listed.into_iter().filter_map(|r| def(r, "uri", false));
        let templates = templates
            .into_iter()
            .filter_map(|r| def(r, "uriTemplate", true));
        Ok(listed.chain(templates).collect())
    }

    /// Calls a tool. Text content is returned as is; other content is described.
    pub fn call_tool(
        &self,
        name: &str,
        arguments: Value,
        timeout: Duration,
    ) -> Result<CallOutput, McpError> {
        let result = self.request(
            "tools/call",
            json!({"name": name, "arguments": arguments}),
            timeout,
        )?;
        let mut content = ServerContent::default();
        for item in result["content"].as_array().into_iter().flatten() {
            add_content(&mut content, item);
        }
        if content.text.is_empty()
            && let Some(structured) = result.get("structuredContent").filter(|v| !v.is_null())
        {
            content.text = structured.to_string();
        }
        Ok(CallOutput {
            content,
            is_error: result["isError"].as_bool().unwrap_or(false),
        })
    }

    /// The text of a prompt. One made of several messages says who speaks in each.
    pub fn get_prompt(
        &self,
        name: &str,
        arguments: &[(String, String)],
        timeout: Duration,
    ) -> Result<ServerContent, McpError> {
        let arguments: serde_json::Map<String, Value> = arguments
            .iter()
            .map(|(k, v)| (k.clone(), Value::from(v.as_str())))
            .collect();
        let params = json!({"name": name, "arguments": arguments});
        let result = self.request("prompts/get", params, timeout)?;
        let Some(messages) = result["messages"].as_array() else {
            return Err(McpError::Protocol("prompts/get without `messages`".into()));
        };
        let mut content = ServerContent::default();
        for message in messages {
            if messages.len() > 1 {
                new_line(&mut content.text);
                content.text.push_str(match message["role"].as_str() {
                    Some("assistant") => "Assistant:\n",
                    _ => "User:\n",
                });
            }
            // One block by the specification; some servers send a list, as for tools.
            match &message["content"] {
                Value::Array(items) => items.iter().for_each(|i| add_content(&mut content, i)),
                item => add_content(&mut content, item),
            }
        }
        Ok(content)
    }

    pub fn read_resource(&self, uri: &str, timeout: Duration) -> Result<ServerContent, McpError> {
        let result = self.request("resources/read", json!({"uri": uri}), timeout)?;
        let Some(parts) = result["contents"].as_array() else {
            return Err(McpError::Protocol(
                "resources/read without `contents`".into(),
            ));
        };
        let mut content = ServerContent::default();
        for part in parts {
            new_line(&mut content.text);
            add_resource(&mut content, part);
        }
        Ok(content)
    }
}

fn string(value: &Value, key: &str) -> String {
    value[key].as_str().unwrap_or_default().to_owned()
}

fn new_line(text: &mut String) {
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
}

/// Adds one content block: its text, or an image, or a note about what smith can't pass on.
fn add_content(content: &mut ServerContent, item: &Value) {
    new_line(&mut content.text);
    match item["type"].as_str() {
        Some("text") => content
            .text
            .push_str(item["text"].as_str().unwrap_or_default()),
        Some("image") => add_image(content, &string(item, "mimeType"), item["data"].as_str()),
        Some("resource") => add_resource(content, &item["resource"]),
        Some("resource_link") => content.text.push_str(&format!(
            "[resource link: {}]",
            item["uri"].as_str().unwrap_or("?")
        )),
        Some(other) => content.text.push_str(&format!("[{other} content omitted]")),
        None => {}
    }
}

/// Adds a resource's content: `text`, or a base64 `blob`, of which only images can be passed on.
fn add_resource(content: &mut ServerContent, resource: &Value) {
    let media_type = string(resource, "mimeType");
    match resource["text"].as_str() {
        Some(text) => content.text.push_str(text),
        None if media_type.starts_with("image/") => {
            add_image(content, &media_type, resource["blob"].as_str());
        }
        None => content.text.push_str("[binary resource omitted]"),
    }
}

fn add_image(content: &mut ServerContent, media_type: &str, data: Option<&str>) {
    match data {
        Some(data) if content.images.len() < MAX_IMAGES => {
            content.images.push(ServerImage {
                media_type: media_type.to_owned(),
                data: data.to_owned(),
            });
            content
                .text
                .push_str(&format!("[image {}]", content.images.len()));
        }
        Some(_) => content.text.push_str("[image left out: too many]"),
        None => content.text.push_str("[image without data]"),
    }
}

impl Transport for StdioServer {
    fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, McpError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        match lock(&self.pending).as_mut() {
            Some(pending) => pending.insert(id, tx),
            None => return Err(self.exited()),
        };
        let sent =
            self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        if let Err(e) = sent {
            self.forget(id);
            return Err(e);
        }
        match rx.recv_timeout(timeout) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.forget(id);
                let _ = self.notify(
                    "notifications/cancelled",
                    json!({"requestId": id, "reason": "timed out"}),
                );
                Err(McpError::Timeout(timeout))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(self.exited()),
        }
    }

    fn notify(&self, method: &str, params: Value) -> Result<(), McpError> {
        self.send(&json!({"jsonrpc": "2.0", "method": method, "params": params}))
    }
}

impl StdioServer {
    fn forget(&self, id: u64) {
        if let Some(pending) = lock(&self.pending).as_mut() {
            pending.remove(&id);
        }
    }

    fn send(&self, message: &Value) -> Result<(), McpError> {
        write_line(&self.stdin, message).map_err(|_| self.exited())
    }

    fn exited(&self) -> McpError {
        exited_error(&self.stderr)
    }
}

impl Drop for StdioServer {
    fn drop(&mut self) {
        let mut child = lock(&self.child);
        smith_tools::kill_process_tree(child.id());
        let _ = child.kill();
        let _ = child.wait();
    }
}

fn write_line(stdin: &Mutex<ChildStdin>, message: &Value) -> std::io::Result<()> {
    let mut line = message.to_string();
    line.push('\n');
    let mut stdin = lock(stdin);
    stdin.write_all(line.as_bytes())?;
    stdin.flush()
}

fn exited_error(stderr: &Mutex<VecDeque<String>>) -> McpError {
    let tail: Vec<String> = lock(stderr).iter().cloned().collect();
    if tail.is_empty() {
        McpError::Exited(String::new())
    } else {
        McpError::Exited(format!("; its last output: {}", tail.join(" | ")))
    }
}

fn spawn_stderr(stderr: impl Read + Send + 'static, tail: Arc<Mutex<VecDeque<String>>>) {
    const MAX_STDERR_LINE: usize = 4096;
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stderr);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            let mut line_reader = (&mut reader).take(MAX_STDERR_LINE as u64);
            match line_reader.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            // If the line exceeded MAX_STDERR_LINE without a newline, discard the remainder so a noisy
            // server cannot grow RAM unboundedly.
            if !buf.ends_with(b"\n") {
                let mut discard = [0u8; 4096];
                loop {
                    match reader.read(&mut discard) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if discard[..n].contains(&b'\n') {
                                break;
                            }
                        }
                    }
                }
            }
            let line = String::from_utf8_lossy(&buf)
                .trim_end_matches(['\r', '\n'])
                .chars()
                .take(500)
                .collect();
            let mut tail = lock(&tail);
            if tail.len() == STDERR_LINES {
                tail.pop_front();
            }
            tail.push_back(line);
        }
    });
}

/// Routes responses to their callers and answers the server's own requests. When stdout closes, every waiting
/// caller gets "exited".
fn spawn_reader(
    stdout: impl Read + Send + 'static,
    pending: Pending,
    stderr: Arc<Mutex<VecDeque<String>>>,
    stdin: Arc<Mutex<ChildStdin>>,
) {
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut line = Vec::new();
        let mut protocol_error: Option<McpError> = None;
        loop {
            line.clear();
            if line.capacity() > 256 * 1024 {
                line.shrink_to(64 * 1024);
            }
            match (&mut reader)
                .take(MAX_MESSAGE_BYTES as u64)
                .read_until(b'\n', &mut line)
            {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if n >= MAX_MESSAGE_BYTES && !line.ends_with(b"\n") {
                        protocol_error = Some(McpError::Protocol(
                            "server message exceeded 16 MiB limit".into(),
                        ));
                        break;
                    }
                }
            }
            // A byte that isn't UTF-8 (a log line, or text a tool passed on) spoils that text, not the connection.
            let text = String::from_utf8_lossy(&line);
            let Ok(message) = serde_json::from_str::<Value>(text.trim()) else {
                continue;
            };
            let id = message.get("id").and_then(Value::as_u64);
            if message.get("method").is_some() {
                // A request from the server (it has an id) gets "method not found"; notifications are ignored.
                if let Some(id) = message.get("id").cloned() {
                    let _ = write_line(
                        &stdin,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": {"code": -32601, "message": "not supported by agent-smith"},
                        }),
                    );
                }
                continue;
            }
            let Some(id) = id else { continue };
            let Some(tx) = lock(&pending).as_mut().and_then(|p| p.remove(&id)) else {
                continue;
            };
            let _ = tx.send(response_result(&message));
        }
        // Give the stderr thread a moment to catch the last words of a server that died.
        std::thread::sleep(Duration::from_millis(100));
        let error = protocol_error.unwrap_or_else(|| exited_error(&stderr));
        let waiting = lock(&pending).take().unwrap_or_default();
        for (_, tx) in waiting {
            let _ = tx.send(Err(error.clone()));
        }
    });
}

/// The result of a JSON-RPC response, or its error. Errors take precedence even when `"result": null` is also
/// serialized.
pub(crate) fn response_result(message: &Value) -> Result<Value, McpError> {
    if let Some(e) = message.get("error").filter(|v| !v.is_null()) {
        return Err(McpError::Rpc(
            e["message"].as_str().unwrap_or("unknown error").to_owned(),
        ));
    }
    match message.get("result") {
        Some(r) => Ok(r.clone()),
        None => Err(McpError::Protocol("neither result nor error".into())),
    }
}

#[cfg(test)]
mod session_tests {
    use super::*;
    use std::sync::Barrier;

    /// A server that ended session 1: calls made in it fail, however late they do.
    #[derive(Debug)]
    struct Restarted {
        session: Mutex<u64>,
        started: AtomicU64,
        both_sent: Barrier,
    }

    impl Transport for Restarted {
        fn request(&self, method: &str, _: Value, _: Duration) -> Result<Value, McpError> {
            if method == "initialize" {
                *lock(&self.session) = self.started.fetch_add(1, Ordering::SeqCst) + 1;
                return Ok(json!({"capabilities": {"tools": {}}}));
            }
            let session = *lock(&self.session);
            if session == 1 {
                self.both_sent.wait();
                return Err(McpError::SessionExpired);
            }
            assert_ne!(session, 0, "a request without a session");
            Ok(json!({}))
        }
        fn notify(&self, _: &str, _: Value) -> Result<(), McpError> {
            Ok(())
        }
        fn reset(&self) {
            *lock(&self.session) = 0;
        }
    }

    #[test]
    fn calls_that_find_the_session_ended_together_start_one_new_one() {
        let transport = Arc::new(Restarted {
            session: Mutex::new(0),
            started: AtomicU64::new(0),
            both_sent: Barrier::new(2),
        });
        #[derive(Debug)]
        struct Shared(Arc<Restarted>);
        impl Transport for Shared {
            fn request(&self, m: &str, p: Value, t: Duration) -> Result<Value, McpError> {
                self.0.request(m, p, t)
            }
            fn notify(&self, m: &str, p: Value) -> Result<(), McpError> {
                self.0.notify(m, p)
            }
            fn reset(&self) {
                self.0.reset();
            }
        }
        let timeout = Duration::from_secs(5);
        let client =
            Client::connect(Box::new(Shared(transport.clone())), timeout).expect("connect");
        std::thread::scope(|s| {
            let calls =
                [(); 2].map(|()| s.spawn(|| client.request("tools/call", json!({}), timeout)));
            for call in calls {
                call.join().expect("thread").expect("answered");
            }
        });
        assert_eq!(transport.started.load(Ordering::SeqCst), 2);
    }

    #[cfg(unix)]
    #[test]
    fn output_that_is_not_utf8_does_not_end_the_connection() {
        let script = r#"printf 'log \377 line\n'; read -r l; printf '{"jsonrpc":"2.0","id":1,"result":{"capabilities":{"tools":{}},"serverInfo":{"name":"x\377"}}}\n'; read -r l; sleep 5"#;
        let client = Client::start(
            &Launch {
                program: "/bin/sh".into(),
                args: vec!["-c".into(), script.into()],
                env: Vec::new(),
                cwd: "/".into(),
            },
            Duration::from_secs(5),
        )
        .expect("the handshake works");
        assert!(
            client.server_info.starts_with('x'),
            "{}",
            client.server_info
        );
    }
}
