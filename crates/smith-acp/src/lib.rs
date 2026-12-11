//! Agent Client Protocol adapter: serves agent-smith sessions to editors (Zed, Neovim, JetBrains, …) over
//! ACP v1, JSON-RPC on stdio.
//!
//! In ACP mode stdout carries protocol frames only; diagnostics go to stderr.
//!
//! When the client offers them, files are read and written through it (`fs/read_text_file`,
//! `fs/write_text_file`, so unsaved buffers count) and commands run in its terminals (`terminal/*`, shown in
//! the tool call); see [`ClientEditor`].
//!
//! Each prompt runs in a task spawned off the connection's dispatch loop, so `session/cancel` and permission
//! responses keep flowing while the model works. Cancellation goes through the core's
//! [`CancellationToken`], which leaves the session's history valid for the next prompt.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use agent_client_protocol::v1::schema as acp;
use agent_client_protocol::v1::{ConnectionTo, Responder};
use agent_client_protocol::{Agent, Client, ConnectTo, Error, ErrorCode, Stdio};
use futures_util::future::BoxFuture;
use smith_core::{
    Activity, AgentEvent, ApprovalRequest, Approver, CancellationToken, Session, StopReason,
};
use smith_tools::{Editor, TerminalCommand, TerminalOutput};

mod prompt;

pub use prompt::{prompt_images, prompt_parts, prompt_text};

/// Builds sessions for the adapter. The CLI loads config for the session's directory; tests script the model.
pub trait SessionFactory: Send + Sync + 'static {
    /// A session working in `cwd` (an absolute path from the client), talking to the client through `client`.
    fn create(&self, cwd: &Path, client: ClientIo) -> anyhow::Result<NewSession>;
}

/// What the client does for a session.
#[derive(Debug, Clone)]
pub struct ClientIo {
    /// Asks the client's user.
    pub approver: Arc<dyn Approver>,
    /// File and terminal I/O, when the client offers any; give it to the session's workspace.
    pub editor: Option<Arc<dyn Editor>>,
    /// MCP servers the client asked the session to use.
    pub mcp_servers: Vec<EditorMcpServer>,
}

/// An MCP server passed in `session/new`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditorMcpServer {
    Stdio {
        name: String,
        command: String,
        args: Vec<String>,
        env: Vec<(String, String)>,
    },
    Http {
        name: String,
        url: String,
        headers: Vec<(String, String)>,
    },
}

/// The servers smith can use, and a notice for the ones it can't.
fn editor_mcp_servers(servers: &[acp::McpServer]) -> (Vec<EditorMcpServer>, Option<String>) {
    let mut out = Vec::new();
    let mut skipped = Vec::new();
    for server in servers {
        match server {
            acp::McpServer::Stdio(s) => out.push(EditorMcpServer::Stdio {
                name: s.name.clone(),
                command: s.command.display().to_string(),
                args: s.args.clone(),
                env: s
                    .env
                    .iter()
                    .map(|e| (e.name.clone(), e.value.clone()))
                    .collect(),
            }),
            acp::McpServer::Http(s) => out.push(EditorMcpServer::Http {
                name: s.name.clone(),
                url: s.url.clone(),
                headers: s
                    .headers
                    .iter()
                    .map(|h| (h.name.clone(), h.value.clone()))
                    .collect(),
            }),
            acp::McpServer::Sse(s) => skipped.push(s.name.clone()),
            #[allow(unreachable_patterns)]
            _ => skipped.push("(an unknown kind)".to_owned()),
        }
    }
    let notice = (!skipped.is_empty()).then(|| {
        format!(
            "MCP server(s) {} from the editor use a transport smith doesn't support (SSE); skipped",
            skipped.join(", ")
        )
    });
    (out, notice)
}

/// A new session, and anything the user should be told about how it was set up.
#[derive(Debug)]
pub struct NewSession {
    pub session: Session,
    /// Sent to the client as notices right after the session is created.
    pub notices: Vec<String>,
}

impl From<Session> for NewSession {
    fn from(session: Session) -> Self {
        Self {
            session,
            notices: Vec::new(),
        }
    }
}

/// Serves ACP on this process's stdin/stdout until the client closes stdin.
pub async fn serve_stdio(factory: Arc<dyn SessionFactory>) -> Result<(), Error> {
    ConnectTo::<Client>::connect_to(agent(factory), Stdio::new()).await
}

/// The ACP agent, ready to connect to any transport (stdio in production, an in-memory client in tests).
pub fn agent(factory: Arc<dyn SessionFactory>) -> impl ConnectTo<Client> {
    let shared = Arc::new(Shared::new(factory));
    let (s1, s2, s3, s4) = (
        shared.clone(),
        shared.clone(),
        shared.clone(),
        shared.clone(),
    );
    Agent
        .v1()
        .name("agent-smith")
        .on_receive_request(
            async move |req: acp::InitializeRequest,
                        responder: Responder<acp::InitializeResponse>,
                        _cx: ConnectionTo<Client>| { s1.initialize(req, responder) },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: acp::NewSessionRequest,
                        responder: Responder<acp::NewSessionResponse>,
                        cx: ConnectionTo<Client>| {
                s2.new_session(req, responder, &cx)
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: acp::PromptRequest,
                        responder: Responder<acp::PromptResponse>,
                        cx: ConnectionTo<Client>| { s3.prompt(req, responder, &cx) },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_notification(
            async move |n: acp::CancelNotification, _cx: ConnectionTo<Client>| {
                s4.cancel(&n.session_id);
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn error(code: ErrorCode, message: impl Into<String>) -> Error {
    Error::new(code, message)
}

struct Shared {
    factory: Arc<dyn SessionFactory>,
    sessions: Mutex<HashMap<Arc<str>, Arc<Slot>>>,
    /// Session ids are `<process start>-<n>`, so ids from an earlier agent process never collide.
    id_prefix: String,
    next_id: AtomicU64,
    /// The client advertised `session.notices`, so `Notice` updates may be sent.
    notices: AtomicBool,
    /// What the client said it can do, from `initialize`.
    capabilities: Mutex<acp::ClientCapabilities>,
}

struct Slot {
    session: tokio::sync::Mutex<Session>,
    /// The latest prompt's number and token; `None` when idle.
    running: Mutex<Option<(u64, CancellationToken)>>,
    prompts: AtomicU64,
    /// Tool calls whose command ran in a client terminal, by call id.
    terminals: Terminals,
}

type Terminals = Arc<Mutex<HashMap<String, acp::TerminalId>>>;

impl Shared {
    fn new(factory: Arc<dyn SessionFactory>) -> Self {
        let started = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        Self {
            factory,
            sessions: Mutex::new(HashMap::new()),
            id_prefix: format!("{started:x}"),
            next_id: AtomicU64::new(1),
            notices: AtomicBool::new(false),
            capabilities: Mutex::new(acp::ClientCapabilities::new()),
        }
    }

    fn slot(&self, id: &acp::SessionId) -> Option<Arc<Slot>> {
        lock(&self.sessions).get(&id.0).cloned()
    }

    fn initialize(
        &self,
        req: acp::InitializeRequest,
        responder: Responder<acp::InitializeResponse>,
    ) -> Result<(), Error> {
        let notices = req
            .client_capabilities
            .session
            .as_ref()
            .is_some_and(|s| s.notices.is_some());
        self.notices.store(notices, Ordering::Relaxed);
        *lock(&self.capabilities) = req.client_capabilities.clone();
        let capabilities = acp::AgentCapabilities::new()
            .prompt_capabilities(
                acp::PromptCapabilities::new()
                    .embedded_context(true)
                    .image(true),
            )
            .mcp_capabilities(acp::McpCapabilities::new().http(true));
        responder.respond(
            // We speak v1 only. The spec: echo the client's version if supported, else answer with ours and
            // let the client decide whether to go on.
            acp::InitializeResponse::new(agent_client_protocol::schema::ProtocolVersion::V1)
                .agent_capabilities(capabilities)
                .agent_info(
                    acp::Implementation::new("agent-smith", env!("CARGO_PKG_VERSION"))
                        .title("Agent Smith".to_owned()),
                ),
        )
    }

    fn new_session(
        self: &Arc<Self>,
        req: acp::NewSessionRequest,
        responder: Responder<acp::NewSessionResponse>,
        cx: &ConnectionTo<Client>,
    ) -> Result<(), Error> {
        if !req.cwd.is_absolute() {
            return responder.respond_with_error(error(
                ErrorCode::INVALID_PARAMS,
                format!("cwd must be an absolute path, got {}", req.cwd.display()),
            ));
        }
        let n = self.next_id.fetch_add(1, Ordering::Relaxed);
        let id = acp::SessionId::new(format!("{}-{n}", self.id_prefix));
        let approver = Arc::new(ClientApprover {
            cx: cx.clone(),
            session_id: id.clone(),
            always: Arc::new(Mutex::new(HashSet::new())),
        });
        let terminals = Terminals::default();
        let editor = ClientEditor::new(
            cx.clone(),
            id.clone(),
            &lock(&self.capabilities),
            terminals.clone(),
        )
        .map(|e| Arc::new(e) as Arc<dyn Editor>);
        let (mcp_servers, skipped) = editor_mcp_servers(&req.mcp_servers);
        let client = ClientIo {
            approver,
            editor,
            mcp_servers,
        };
        let shared = Arc::clone(self);
        let factory = Arc::clone(&self.factory);
        let cwd = req.cwd;
        let cx = cx.clone();
        // Run session/MCP startup off the JSON-RPC dispatch loop so other sessions and `session/cancel`
        // keep flowing while servers start.
        cx.clone().spawn(async move {
            let cwd_for_create = cwd.clone();
            let created = tokio::task::spawn_blocking(move || factory.create(&cwd_for_create, client))
                .await
                .map_err(|e| anyhow::anyhow!("session startup task failed: {e}"))
                .and_then(|r| r);
            let NewSession { session, notices } = match created {
                Ok(created) => created,
                Err(e) => {
                    return responder.respond_with_error(error(
                        ErrorCode::INTERNAL_ERROR,
                        format!("cannot start a session in {}: {e:#}", cwd.display()),
                    ));
                }
            };
            let custom = session.custom_commands();
            lock(&shared.sessions).insert(
                id.0.clone(),
                Arc::new(Slot {
                    session: tokio::sync::Mutex::new(session),
                    running: Mutex::new(None),
                    prompts: AtomicU64::new(0),
                    terminals,
                }),
            );
            responder.respond(acp::NewSessionResponse::new(id.clone()))?;
            let updates = Updates {
                cx: &cx,
                session_id: &id,
                notices: shared.notices.load(Ordering::Relaxed),
                terminals: None,
            };
            let mut commands = vec![
                acp::AvailableCommand::new(
                    "goal",
                    "Keep working until the goal is met: --until \"<command>\" passes, the to-do list is done, and the agent says so",
                )
                .input(acp::AvailableCommandInput::Unstructured(
                    acp::UnstructuredCommandInput::new("what to achieve [--until \"<command>\"]"),
                )),
                acp::AvailableCommand::new(
                    "compact",
                    "Replace the conversation with a summary of it, to free the context window",
                )
                .input(acp::AvailableCommandInput::Unstructured(
                    acp::UnstructuredCommandInput::new("[what to keep especially]"),
                )),
            ];
            // The custom commands of this workspace and the user's (`/goal` and `/compact` are built in).
            commands.extend(
                custom
                    .commands
                    .iter()
                    .filter(|c| c.name != "goal" && c.name != "compact")
                    .map(|c| {
                        let command = acp::AvailableCommand::new(&c.name, &c.description);
                        match &c.argument_hint {
                            Some(hint) => command.input(acp::AvailableCommandInput::Unstructured(
                                acp::UnstructuredCommandInput::new(hint),
                            )),
                            None => command,
                        }
                    }),
            );
            updates.send(acp::SessionUpdate::AvailableCommandsUpdate(
                acp::AvailableCommandsUpdate::new(commands),
            ));
            for problem in &custom.problems {
                updates.notice(&format!("skipped a custom command: {problem}"));
            }
            for notice in &notices {
                updates.notice(notice);
            }
            if let Some(skipped) = skipped {
                updates.notice(&skipped);
            }
            Ok(())
        })
    }

    fn prompt(
        &self,
        req: acp::PromptRequest,
        responder: Responder<acp::PromptResponse>,
        cx: &ConnectionTo<Client>,
    ) -> Result<(), Error> {
        let Some(slot) = self.slot(&req.session_id) else {
            return responder.respond_with_error(error(
                ErrorCode::INVALID_PARAMS,
                format!("unknown session {}", req.session_id.0),
            ));
        };
        let (typed_text, embedded_context) = prompt_parts(&req.prompt);
        let images = prompt_images(&req.prompt);
        if typed_text.trim().is_empty() && embedded_context.trim().is_empty() && images.is_empty() {
            return responder.respond_with_error(error(
                ErrorCode::INVALID_PARAMS,
                "empty prompt: send at least one text block",
            ));
        }
        // Claimed here, inside the dispatch loop, so a `session/cancel` that follows always finds this token.
        // A prompt sent right after a cancel (some clients don't wait for the `cancelled` response) queues
        // behind the cancelled one on the session lock; overlapping a live prompt is an error.
        let cancel = CancellationToken::new();
        let number = slot.prompts.fetch_add(1, Ordering::Relaxed);
        {
            let mut running = lock(&slot.running);
            if running.as_ref().is_some_and(|(_, t)| !t.is_cancelled()) {
                return responder.respond_with_error(error(
                    ErrorCode::INVALID_REQUEST,
                    "a prompt is already running in this session",
                ));
            }
            *running = Some((number, cancel.clone()));
        }
        let notices = self.notices.load(Ordering::Relaxed);
        let cx = cx.clone();
        cx.clone().spawn(async move {
            // `$/cancel_request` on the prompt request means the same as `session/cancel`.
            let request_cancelled = responder.cancellation();
            let on_request_cancel = cancel.clone();
            let result = tokio::select! {
                result = run_prompt(&slot, &cx, &req.session_id, &typed_text, &embedded_context, images, &cancel, notices) => result,
                () = async move {
                    request_cancelled.cancelled().await;
                    on_request_cancel.cancel();
                    std::future::pending::<()>().await;
                } => unreachable!("never completes"),
            };
            {
                let mut running = lock(&slot.running);
                if running.as_ref().is_some_and(|(n, _)| *n == number) {
                    *running = None;
                }
            }
            responder.respond_with_result(result)
        })
    }

    fn cancel(&self, id: &acp::SessionId) {
        if let Some(slot) = self.slot(id)
            && let Some((_, token)) = lock(&slot.running).as_ref()
        {
            token.cancel();
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_prompt(
    slot: &Slot,
    cx: &ConnectionTo<Client>,
    session_id: &acp::SessionId,
    typed_text: &str,
    embedded_context: &str,
    images: Vec<smith_providers::ContentBlock>,
    cancel: &CancellationToken,
    notices: bool,
) -> Result<acp::PromptResponse, Error> {
    let mut session = slot.session.lock().await;
    let updates = Updates {
        cx,
        session_id,
        notices,
        terminals: Some(&slot.terminals),
    };
    // Built-in `/goal` and `/compact` are parsed strictly from `typed_text` (never from embedded file
    // context) and cannot be shadowed by untrusted project commands.
    let matches_cmd = |t: &str, cmd: &str| {
        t.trim_start()
            .strip_prefix(cmd)
            .is_some_and(|r| r.is_empty() || r.starts_with(char::is_whitespace))
    };
    let is_builtin = matches_cmd(typed_text, "/goal") || matches_cmd(typed_text, "/compact");
    let expanded = if is_builtin {
        None
    } else {
        session.custom_commands().expand(typed_text)
    };
    // A custom command's prompt runs as a prompt, even if it starts with "/goal" (as in the TUI and exec).
    let goal = match expanded
        .is_none()
        .then(|| typed_text.trim_start().strip_prefix("/goal"))
        .flatten()
    {
        Some(rest) if rest.is_empty() || rest.starts_with(char::is_whitespace) => {
            let mut g =
                smith_core::Goal::parse(rest).map_err(|e| error(ErrorCode::INVALID_PARAMS, e))?;
            if !embedded_context.is_empty() {
                g.text.push_str(embedded_context);
            }
            Some(g)
        }
        _ => None,
    };
    let mut on_event = |event| updates.event(event);
    // `/compact [what to keep]`: the conversation replaced by its summary.
    if expanded.is_none()
        && let Some(focus) = typed_text
            .trim_start()
            .strip_prefix("/compact")
            .filter(|r| r.is_empty() || r.starts_with(char::is_whitespace))
    {
        let message = match session.compact(focus, &mut on_event, cancel).await {
            Ok(done) => format!(
                "Compacted the conversation (~{} → ~{} tokens). What the model now has:\n\n{}",
                done.before_tokens, done.after_tokens, done.summary
            ),
            Err(e) => format!("Couldn't compact: {e}"),
        };
        updates.stop_message(&message);
        return Ok(acp::PromptResponse::new(if cancel.is_cancelled() {
            acp::StopReason::Cancelled
        } else {
            acp::StopReason::EndTurn
        }));
    }
    let full_text = format!(
        "{}{embedded_context}",
        expanded.as_deref().unwrap_or(typed_text)
    );
    let report = match &goal {
        Some(goal) => session
            .run_goal(goal, &mut on_event, cancel)
            .await
            .map(|r| r.last),
        None => {
            session
                .run_with_images(&full_text, images, &mut on_event, cancel)
                .await
        }
    }
    .map_err(|e| error(ErrorCode::INTERNAL_ERROR, e.to_string()))?;
    match &report.stop {
        StopReason::EndTurn | StopReason::Cancelled => {}
        StopReason::LimitReached { limit } => {
            updates.stop_message(&format!("Stopped: the `{limit}` limit was reached."));
        }
        StopReason::Stuck { detail } => {
            updates.stop_message(&format!("Stopped: the agent seems stuck ({detail})."));
        }
    }
    Ok(acp::PromptResponse::new(stop_reason(&report.stop)))
}

fn stop_reason(stop: &StopReason) -> acp::StopReason {
    match stop {
        StopReason::EndTurn | StopReason::Stuck { .. } => acp::StopReason::EndTurn,
        StopReason::Cancelled => acp::StopReason::Cancelled,
        StopReason::LimitReached { limit } => match limit.as_str() {
            "max_turns" | "max_tool_calls" => acp::StopReason::MaxTurnRequests,
            "max_tokens" => acp::StopReason::MaxTokens,
            // Time and cost limits have no ACP equivalent; the stop message explains them.
            _ => acp::StopReason::EndTurn,
        },
    }
}

/// Sends `session/update` notifications for one session.
struct Updates<'a> {
    cx: &'a ConnectionTo<Client>,
    session_id: &'a acp::SessionId,
    notices: bool,
    terminals: Option<&'a Terminals>,
}

impl Updates<'_> {
    fn send(&self, update: acp::SessionUpdate) {
        let notification = acp::SessionNotification::new(self.session_id.clone(), update);
        if let Err(e) = self.cx.send_notification(notification) {
            eprintln!("smith acp: cannot send session update: {e}");
        }
    }

    fn event(&self, event: AgentEvent) {
        let update = match event {
            AgentEvent::TextDelta { text } => {
                acp::SessionUpdate::AgentMessageChunk(acp::ContentChunk::new(text_block(text)))
            }
            AgentEvent::ReasoningDelta { text } => {
                acp::SessionUpdate::AgentThoughtChunk(acp::ContentChunk::new(text_block(text)))
            }
            AgentEvent::ToolCall {
                id,
                input,
                title,
                activity,
                locations,
                preview,
                ..
            } => {
                let mut call = acp::ToolCall::new(id, title)
                    .kind(tool_kind(activity))
                    .status(acp::ToolCallStatus::InProgress)
                    .raw_input(input)
                    .locations(
                        locations
                            .into_iter()
                            .map(acp::ToolCallLocation::new)
                            .collect(),
                    );
                if let Some(preview) = preview {
                    call = call.content(vec![acp::ToolCallContent::Content(acp::Content::new(
                        text_block(fenced(&preview)),
                    ))]);
                }
                acp::SessionUpdate::ToolCall(call)
            }
            AgentEvent::ToolResult {
                id,
                is_error,
                output,
                ..
            } => {
                let status = if is_error {
                    acp::ToolCallStatus::Failed
                } else {
                    acp::ToolCallStatus::Completed
                };
                // A command that ran in a client terminal keeps showing it; the client already has the output.
                let terminal = self.terminals.and_then(|t| lock(t).remove(&id));
                let content = match terminal {
                    Some(terminal_id) => {
                        acp::ToolCallContent::Terminal(acp::Terminal::new(terminal_id))
                    }
                    None => acp::ToolCallContent::Content(acp::Content::new(text_block(fenced(
                        &output,
                    )))),
                };
                acp::SessionUpdate::ToolCallUpdate(acp::ToolCallUpdate::new(
                    id,
                    acp::ToolCallUpdateFields::new()
                        .status(status)
                        .content(vec![content]),
                ))
            }
            AgentEvent::Notice { message } => return self.notice(&message),
            AgentEvent::Todos { items } => acp::SessionUpdate::Plan(acp::Plan::new(
                items
                    .into_iter()
                    .map(|t| {
                        let status = match t.status {
                            smith_core::TodoStatus::Pending => acp::PlanEntryStatus::Pending,
                            smith_core::TodoStatus::InProgress => acp::PlanEntryStatus::InProgress,
                            smith_core::TodoStatus::Completed => acp::PlanEntryStatus::Completed,
                        };
                        acp::PlanEntry::new(t.content, acp::PlanEntryPriority::Medium, status)
                    })
                    .collect(),
            )),
            AgentEvent::Goal {
                round,
                max_rounds,
                state,
                ..
            } => {
                use smith_core::GoalState;
                match state {
                    GoalState::Working | GoalState::Checking => {}
                    GoalState::NotYet { why } => self.notice(&format!(
                        "goal not met after round {round} of {max_rounds} ({why}); going on"
                    )),
                    GoalState::Met => self.notice(&format!("goal met in {round} round(s)")),
                    GoalState::Blocked { why } => {
                        self.stop_message(&format!(
                            "The agent can't meet the goal without you: {why}"
                        ));
                    }
                    GoalState::Stopped { why } => {
                        self.stop_message(&format!("Goal stopped: {why}."));
                    }
                }
                return;
            }
            AgentEvent::TurnStarted { .. } | AgentEvent::Usage { .. } => return,
        };
        self.send(update);
    }

    /// Something the user should know that isn't part of the answer.
    fn notice(&self, message: &str) {
        if self.notices {
            self.send(acp::SessionUpdate::Notice(acp::Notice::new(
                acp::NoticeSeverity::Info,
                message,
            )));
        } else {
            self.send(acp::SessionUpdate::AgentThoughtChunk(
                acp::ContentChunk::new(text_block(format!("[agent-smith] {message}\n"))),
            ));
        }
    }

    /// Why a prompt stopped early. Visible even in clients without notices: it goes into the answer.
    fn stop_message(&self, message: &str) {
        if self.notices {
            self.send(acp::SessionUpdate::Notice(acp::Notice::new(
                acp::NoticeSeverity::Warning,
                message,
            )));
        } else {
            self.send(acp::SessionUpdate::AgentMessageChunk(
                acp::ContentChunk::new(text_block(format!("\n\n> agent-smith: {message}\n"))),
            ));
        }
    }
}

fn text_block(text: impl Into<String>) -> acp::ContentBlock {
    acp::ContentBlock::Text(acp::TextContent::new(text))
}

fn tool_kind(activity: Activity) -> acp::ToolKind {
    match activity {
        Activity::Read => acp::ToolKind::Read,
        Activity::Search => acp::ToolKind::Search,
        Activity::Edit => acp::ToolKind::Edit,
        Activity::Delete => acp::ToolKind::Delete,
        Activity::Move => acp::ToolKind::Move,
        Activity::Execute => acp::ToolKind::Execute,
        Activity::Fetch => acp::ToolKind::Fetch,
        Activity::Other => acp::ToolKind::Other,
    }
}

/// Tool output inside a Markdown code fence longer than any backtick run in it, so clients that render
/// Markdown show it verbatim.
fn fenced(output: &str) -> String {
    let longest = output.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}\n{output}\n{fence}")
}

/// The client's file system and terminals, as far as it offers them.
struct ClientEditor {
    cx: ConnectionTo<Client>,
    session_id: acp::SessionId,
    reads: bool,
    writes: bool,
    runs: bool,
    terminals: Terminals,
}

impl std::fmt::Debug for ClientEditor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientEditor")
            .field("session_id", &self.session_id.0)
            .field("reads", &self.reads)
            .field("writes", &self.writes)
            .field("runs", &self.runs)
            .finish_non_exhaustive()
    }
}

impl ClientEditor {
    /// `None` if the client offers neither files nor terminals.
    fn new(
        cx: ConnectionTo<Client>,
        session_id: acp::SessionId,
        capabilities: &acp::ClientCapabilities,
        terminals: Terminals,
    ) -> Option<Self> {
        let editor = Self {
            cx,
            session_id,
            reads: capabilities.fs.read_text_file,
            writes: capabilities.fs.write_text_file,
            runs: capabilities.terminal,
            terminals,
        };
        (editor.reads || editor.writes || editor.runs).then_some(editor)
    }
}

const EDITOR_RPC_TIMEOUT: Duration = Duration::from_secs(30);

impl Editor for ClientEditor {
    fn reads(&self) -> bool {
        self.reads
    }

    fn writes(&self) -> bool {
        self.writes
    }

    fn runs(&self) -> bool {
        self.runs
    }

    fn read_text(&self, path: PathBuf) -> BoxFuture<'static, Result<String, String>> {
        let request = self
            .cx
            .send_request(acp::ReadTextFileRequest::new(self.session_id.clone(), path));
        Box::pin(async move {
            tokio::time::timeout(EDITOR_RPC_TIMEOUT, request.block_task())
                .await
                .map_err(|_| "editor fs/read_text_file timed out".to_owned())?
                .map(|r| r.content)
                .map_err(|e| e.to_string())
        })
    }

    fn write_text(&self, path: PathBuf, text: String) -> BoxFuture<'static, Result<(), String>> {
        let request = self.cx.send_request(acp::WriteTextFileRequest::new(
            self.session_id.clone(),
            path,
            text,
        ));
        Box::pin(async move {
            tokio::time::timeout(EDITOR_RPC_TIMEOUT, request.block_task())
                .await
                .map_err(|_| "editor fs/write_text_file timed out".to_owned())?
                .map(|_| ())
                .map_err(|e| e.to_string())
        })
    }

    fn run(&self, command: TerminalCommand) -> BoxFuture<'static, Result<TerminalOutput, String>> {
        let (cx, session_id, terminals) = (
            self.cx.clone(),
            self.session_id.clone(),
            self.terminals.clone(),
        );
        Box::pin(async move {
            let create = acp::CreateTerminalRequest::new(session_id.clone(), command.program)
                .args(command.args)
                .cwd(command.cwd)
                .output_byte_limit(command.output_limit);
            let terminal_id =
                tokio::time::timeout(EDITOR_RPC_TIMEOUT, cx.send_request(create).block_task())
                    .await
                    .map_err(|_| "editor terminal/create timed out".to_owned())?
                    .map_err(|e| e.to_string())?
                    .terminal_id;
            // Released however this ends, including when the call is dropped (timeout, cancellation):
            // releasing kills the command if it is still running.
            let _release = Release {
                cx: cx.clone(),
                session_id: session_id.clone(),
                terminal_id: terminal_id.clone(),
            };
            if let Some(call) = &command.call_id {
                lock(&terminals).insert(call.clone(), terminal_id.clone());
                let show = acp::SessionUpdate::ToolCallUpdate(acp::ToolCallUpdate::new(
                    call.clone(),
                    acp::ToolCallUpdateFields::new().content(vec![acp::ToolCallContent::Terminal(
                        acp::Terminal::new(terminal_id.clone()),
                    )]),
                ));
                let _ =
                    cx.send_notification(acp::SessionNotification::new(session_id.clone(), show));
            }
            let wait = cx.send_request(acp::WaitForTerminalExitRequest::new(
                session_id.clone(),
                terminal_id.clone(),
            ));
            let exited = tokio::time::timeout(command.timeout, wait.block_task()).await;
            let timed_out = exited.is_err();
            if timed_out {
                let kill = acp::KillTerminalRequest::new(session_id.clone(), terminal_id.clone());
                let _ =
                    tokio::time::timeout(EDITOR_RPC_TIMEOUT, cx.send_request(kill).block_task())
                        .await;
            }
            let output = tokio::time::timeout(
                EDITOR_RPC_TIMEOUT,
                cx.send_request(acp::TerminalOutputRequest::new(session_id, terminal_id))
                    .block_task(),
            )
            .await
            .map_err(|_| "editor terminal/output timed out".to_owned())?
            .map_err(|e| e.to_string())?;
            let status = output
                .exit_status
                .or_else(|| exited.ok().and_then(Result::ok).map(|r| r.exit_status));
            Ok(TerminalOutput {
                output: output.output,
                truncated: output.truncated,
                exit_code: status.as_ref().and_then(|s| s.exit_code),
                signal: status.and_then(|s| s.signal),
                timed_out,
            })
        })
    }
}

/// Releases a client terminal when dropped.
struct Release {
    cx: ConnectionTo<Client>,
    session_id: acp::SessionId,
    terminal_id: acp::TerminalId,
}

impl Drop for Release {
    fn drop(&mut self) {
        self.cx
            .send_request(acp::ReleaseTerminalRequest::new(
                self.session_id.clone(),
                self.terminal_id.clone(),
            ))
            .detach();
    }
}

const ALLOW_ONCE: &str = "allow_once";
const ALLOW_ALWAYS: &str = "allow_always";
const REJECT_ONCE: &str = "reject_once";

/// Asks the client's user with `session/request_permission`. "Always allow" lasts for the session and covers
/// the request's scope (a tool, or for commands the programs and subcommands such as `cargo test`); it is not
/// offered when the request has no scope. Persistent rules belong in policy config.
struct ClientApprover {
    cx: ConnectionTo<Client>,
    session_id: acp::SessionId,
    always: Arc<Mutex<HashSet<String>>>,
}

impl std::fmt::Debug for ClientApprover {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientApprover")
            .field("session_id", &self.session_id.0)
            .finish_non_exhaustive()
    }
}

impl Approver for ClientApprover {
    fn approve(&self, request: ApprovalRequest) -> BoxFuture<'static, bool> {
        if request
            .scope
            .as_ref()
            .is_some_and(|scope| lock(&self.always).contains(scope))
        {
            return Box::pin(async { true });
        }
        let (cx, session_id, always) = (
            self.cx.clone(),
            self.session_id.clone(),
            self.always.clone(),
        );
        Box::pin(async move {
            let mut content = Vec::new();
            if !request.reason.is_empty() {
                content.push(acp::ToolCallContent::Content(acp::Content::new(
                    text_block(request.reason),
                )));
            }
            if let Some(preview) = request.preview {
                content.push(acp::ToolCallContent::Content(acp::Content::new(
                    text_block(fenced(&preview)),
                )));
            }
            let mut fields = acp::ToolCallUpdateFields::new()
                .title(request.title)
                .raw_input(request.input);
            if !content.is_empty() {
                fields = fields.content(content);
            }
            let tool_call = acp::ToolCallUpdate::new(request.id, fields);
            let mut options = vec![acp::PermissionOption::new(
                ALLOW_ONCE,
                "Allow",
                acp::PermissionOptionKind::AllowOnce,
            )];
            if let Some(scope) = &request.scope {
                options.push(acp::PermissionOption::new(
                    ALLOW_ALWAYS,
                    format!("Always allow {scope} in this session"),
                    acp::PermissionOptionKind::AllowAlways,
                ));
            }
            options.push(acp::PermissionOption::new(
                REJECT_ONCE,
                "Reject",
                acp::PermissionOptionKind::RejectOnce,
            ));
            let ask = acp::RequestPermissionRequest::new(session_id, tool_call, options);
            // Runs in the prompt's spawned task, never in the dispatch loop, so waiting here is safe.
            let response = match cx.send_request(ask).block_task().await {
                Ok(response) => response,
                Err(e) => {
                    eprintln!("smith acp: permission request failed: {e}");
                    return false;
                }
            };
            match response.outcome {
                acp::RequestPermissionOutcome::Selected(selected) => match &*selected.option_id.0 {
                    ALLOW_ONCE => true,
                    ALLOW_ALWAYS => {
                        if let Some(scope) = request.scope {
                            lock(&always).insert(scope);
                        }
                        true
                    }
                    _ => false,
                },
                _ => false,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fences_are_longer_than_any_backtick_run() {
        assert_eq!(fenced("plain"), "```\nplain\n```");
        assert_eq!(fenced("a ```` b"), "`````\na ```` b\n`````");
    }

    #[test]
    fn limits_map_to_acp_stop_reasons() {
        let limit = |l: &str| StopReason::LimitReached { limit: l.into() };
        assert_eq!(
            stop_reason(&limit("max_turns")),
            acp::StopReason::MaxTurnRequests
        );
        assert_eq!(
            stop_reason(&limit("max_tokens")),
            acp::StopReason::MaxTokens
        );
        assert_eq!(
            stop_reason(&limit("max_cost_usd")),
            acp::StopReason::EndTurn
        );
        assert_eq!(
            stop_reason(&StopReason::Cancelled),
            acp::StopReason::Cancelled
        );
    }
}
