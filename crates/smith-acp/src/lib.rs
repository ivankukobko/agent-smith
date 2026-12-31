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
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_client_protocol::v1::schema as acp;
use agent_client_protocol::v1::{ConnectionTo, Responder};
use agent_client_protocol::{Agent, Client, ConnectTo, Error, ErrorCode, Stdio};
use futures_util::future::BoxFuture;
use smith_core::{
    Activity, AgentEvent, ApprovalRequest, Approver, CancellationToken, Session, SessionStore,
    StopReason,
};
use smith_tools::{Editor, TerminalCommand, TerminalOutput};
use smith_util::lock;

mod client_io;
mod controls;
mod prompt;
mod updates;

use client_io::{ClientApprover, ClientEditor};
use controls::Choices;
pub use controls::{MODES, SessionControls};
pub use prompt::{PromptParts, prompt_images, prompt_parts, prompt_text};
use updates::*;

/// Builds sessions for the adapter. The CLI loads config for the session's directory; tests script the model.
pub trait SessionFactory: Send + Sync + 'static {
    /// A session working in `cwd` (an absolute path from the client), talking to the client through `client`.
    fn create(&self, cwd: &Path, client: ClientIo) -> anyhow::Result<NewSession>;

    /// The state directory saved conversations are under, for `session/list` and `session/delete`; `None`
    /// when there is none.
    fn state_dir(&self) -> Option<PathBuf> {
        None
    }

    /// The workspace root a session in `cwd` works in, as saved conversations record it.
    fn workspace_root(&self, cwd: &Path) -> PathBuf {
        cwd.to_owned()
    }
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
    /// Where the conversation is saved after each prompt, and loaded from by `session/load`; `None` when
    /// saving is off.
    pub store: Option<SessionStore>,
    /// The model, as `provider/model`, recorded with the saved conversation.
    pub model: String,
    /// Model and mode switching for the client; `None` offers only the effort.
    pub controls: Option<Arc<dyn SessionControls>>,
}

impl From<Session> for NewSession {
    fn from(session: Session) -> Self {
        Self {
            session,
            notices: Vec::new(),
            store: None,
            model: String::new(),
            controls: None,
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
    let [s1, s2, s3, s4, s5, s6, s7, s8, s9, s10, s11] = std::array::from_fn(|_| shared.clone());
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
        .on_receive_request(
            async move |req: acp::LoadSessionRequest,
                        responder: Responder<acp::LoadSessionResponse>,
                        cx: ConnectionTo<Client>| {
                s5.open(
                    req.session_id,
                    req.cwd,
                    &req.mcp_servers,
                    Open::Load(responder),
                    &cx,
                )
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: acp::ResumeSessionRequest,
                        responder: Responder<acp::ResumeSessionResponse>,
                        cx: ConnectionTo<Client>| {
                s6.open(
                    req.session_id,
                    req.cwd,
                    &req.mcp_servers,
                    Open::Resume(responder),
                    &cx,
                )
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: acp::ListSessionsRequest,
                        responder: Responder<acp::ListSessionsResponse>,
                        cx: ConnectionTo<Client>| {
                s7.list_sessions(req, responder, &cx)
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: acp::CloseSessionRequest,
                        responder: Responder<acp::CloseSessionResponse>,
                        _cx: ConnectionTo<Client>| {
                s8.close(&req.session_id);
                responder.respond(acp::CloseSessionResponse::new())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: acp::DeleteSessionRequest,
                        responder: Responder<acp::DeleteSessionResponse>,
                        cx: ConnectionTo<Client>| {
                s9.delete_session(&req.session_id, responder, &cx)
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: acp::SetSessionModeRequest,
                        responder: Responder<acp::SetSessionModeResponse>,
                        cx: ConnectionTo<Client>| { s10.set_mode(req, responder, &cx) },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: acp::SetSessionConfigOptionRequest,
                        responder: Responder<acp::SetSessionConfigOptionResponse>,
                        cx: ConnectionTo<Client>| {
                s11.set_config_option(req, responder, &cx)
            },
            agent_client_protocol::on_receive_request!(),
        )
}

/// How a session is being opened, with the reply to send once it is.
enum Open {
    New(Responder<acp::NewSessionResponse>),
    /// A saved conversation, replayed to the client first.
    Load(Responder<acp::LoadSessionResponse>),
    /// A saved conversation, without the replay.
    Resume(Responder<acp::ResumeSessionResponse>),
}

impl Open {
    fn saved(&self) -> bool {
        !matches!(self, Open::New(_))
    }

    fn fail(self, e: Error) -> Result<(), Error> {
        match self {
            Open::New(r) => r.respond_with_error(e),
            Open::Load(r) => r.respond_with_error(e),
            Open::Resume(r) => r.respond_with_error(e),
        }
    }

    fn succeed(self, id: &acp::SessionId, slot: &Slot) -> Result<(), Error> {
        let choices = lock(&slot.choices);
        let switching = slot.controls.is_some();
        let modes = switching.then(|| choices.modes());
        let options = choices.options(switching);
        match self {
            Open::New(r) => r.respond(
                acp::NewSessionResponse::new(id.clone())
                    .modes(modes)
                    .config_options(options),
            ),
            Open::Load(r) => r.respond(
                acp::LoadSessionResponse::new()
                    .modes(modes)
                    .config_options(options),
            ),
            Open::Resume(r) => r.respond(
                acp::ResumeSessionResponse::new()
                    .modes(modes)
                    .config_options(options),
            ),
        }
    }
}

/// Saved conversations listed per `session/list` page.
const LIST_PAGE: usize = 100;

fn error(code: ErrorCode, message: impl Into<String>) -> Error {
    Error::new(code, message)
}

struct Shared {
    factory: Arc<dyn SessionFactory>,
    sessions: Mutex<HashMap<Arc<str>, Arc<Slot>>>,
    /// The client advertised `session.notices`, so `Notice` updates may be sent.
    notices: AtomicBool,
    /// What the client said it can do, from `initialize`.
    capabilities: Mutex<acp::ClientCapabilities>,
}

struct Slot {
    session: Arc<tokio::sync::Mutex<Session>>,
    /// The latest prompt's number and token; `None` when idle.
    running: Mutex<Option<(u64, CancellationToken)>>,
    prompts: AtomicU64,
    /// Tool calls whose command ran in a client terminal, by call id.
    terminals: Terminals,
    /// Edits in flight, by call id: their diff is shown again with the result.
    diffs: Diffs,
    /// Where the conversation is saved (its file is named by the session id), and since when.
    store: Option<SessionStore>,
    created: u64,
    /// Mode, model and effort, as the client sees them.
    choices: Mutex<Choices>,
    controls: Option<Arc<dyn SessionControls>>,
    /// The title last sent to the client.
    title: Mutex<String>,
    /// Closed or deleted: a prompt still finishing doesn't save it again.
    closed: AtomicBool,
}

impl Slot {
    /// Sets config option `option` to `value`, once no prompt is running. Returns an update for the client to
    /// have once it has the answer, if the change needs one.
    async fn choose(
        self: &Arc<Self>,
        option: &str,
        value: &str,
    ) -> Result<Option<acp::SessionUpdate>, Error> {
        let mut session = Arc::clone(&self.session).lock_owned().await;
        let (slot, option, value) = (Arc::clone(self), option.to_owned(), value.to_owned());
        // A switch reads the prompt's files, asks the keyring for a key and may save the config.
        tokio::task::spawn_blocking(move || slot.apply(&mut session, &option, &value))
            .await
            .map_err(|e| error(ErrorCode::INTERNAL_ERROR, e.to_string()))?
    }

    fn apply(
        &self,
        session: &mut Session,
        option: &str,
        value: &str,
    ) -> Result<Option<acp::SessionUpdate>, Error> {
        let invalid = |message: String| error(ErrorCode::INVALID_PARAMS, message);
        match (option, &self.controls) {
            (controls::MODE, Some(controls)) => {
                if !MODES.iter().any(|(id, _, _)| *id == value) {
                    return Err(invalid(format!("unknown mode {value:?}")));
                }
                controls
                    .set_mode(value, session)
                    .map_err(|e| invalid(format!("cannot switch to {value}: {e}")))?;
                let model = controls.model();
                let mut choices = lock(&self.choices);
                choices.mode = value.to_owned();
                // Plan mode can have a model of its own.
                if let Some(id) = model
                    && id != choices.model
                {
                    return Ok(switched(&mut choices, id, session));
                }
            }
            (controls::MODEL, Some(controls)) => {
                controls
                    .switch_model(value, session)
                    .map_err(|e| invalid(format!("cannot switch to {value}: {e}")))?;
                return Ok(switched(
                    &mut lock(&self.choices),
                    value.to_owned(),
                    session,
                ));
            }
            (controls::EFFORT, _) => {
                let effort = controls::parse_effort(value).map_err(invalid)?;
                session.set_effort(effort);
                lock(&self.choices).effort = effort;
            }
            _ => return Err(invalid(format!("unknown config option {option:?}"))),
        }
        Ok(None)
    }
}

/// Records that `session` is on model `id` now; what to tell the editor.
fn switched(
    choices: &mut controls::Choices,
    id: String,
    session: &Session,
) -> Option<acp::SessionUpdate> {
    choices.model = id;
    // The new model's own setting.
    choices.effort = session.config().effort;
    // The editor's context meter shows the old model's window until the next answer otherwise.
    let tokens = session.context_tokens();
    let window = session.config().context_window.filter(|_| tokens > 0)?;
    Some(acp::SessionUpdate::UsageUpdate(
        acp::UsageUpdate::new(tokens, window)
            .cost(session.cost_usd().map(|usd| acp::Cost::new(usd, "USD"))),
    ))
}

fn unknown_session(id: &acp::SessionId) -> Error {
    error(
        ErrorCode::INVALID_PARAMS,
        format!("unknown session {}", id.0),
    )
}

type Terminals = Arc<Mutex<HashMap<String, acp::TerminalId>>>;
type Diffs = Arc<Mutex<HashMap<String, acp::Diff>>>;

impl Shared {
    fn new(factory: Arc<dyn SessionFactory>) -> Self {
        Self {
            factory,
            sessions: Mutex::new(HashMap::new()),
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
            .mcp_capabilities(acp::McpCapabilities::new().http(true))
            .load_session(true)
            .session_capabilities(
                acp::SessionCapabilities::new()
                    .list(acp::SessionListCapabilities::new())
                    .delete(acp::SessionDeleteCapabilities::new())
                    .resume(acp::SessionResumeCapabilities::new())
                    .close(acp::SessionCloseCapabilities::new()),
            );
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
        // The id names the saved file too, so `session/list` and the terminal UI's `/resume` find it.
        let id = acp::SessionId::new(SessionStore::new_id());
        self.open(id, req.cwd, &req.mcp_servers, Open::New(responder), cx)
    }

    /// Starts session `id` in `cwd`: new, or a saved conversation picked up again.
    fn open(
        self: &Arc<Self>,
        id: acp::SessionId,
        cwd: PathBuf,
        mcp_servers: &[acp::McpServer],
        open: Open,
        cx: &ConnectionTo<Client>,
    ) -> Result<(), Error> {
        if !cwd.is_absolute() {
            return open.fail(error(
                ErrorCode::INVALID_PARAMS,
                format!("cwd must be an absolute path, got {}", cwd.display()),
            ));
        }
        if open.saved() {
            // Opened again: the old one stops, the saved conversation takes over.
            self.close(&id);
        }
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
        let (mcp_servers, skipped) = editor_mcp_servers(mcp_servers);
        let client = ClientIo {
            approver,
            editor,
            mcp_servers,
        };
        let shared = Arc::clone(self);
        let factory = Arc::clone(&self.factory);
        let cx = cx.clone();
        // Run session/MCP startup off the JSON-RPC dispatch loop so other sessions and `session/cancel`
        // keep flowing while servers start.
        cx.clone().spawn(async move {
            let cwd_for_create = cwd.clone();
            let saved_id = open.saved().then(|| id.0.to_string());
            let created = tokio::task::spawn_blocking(move || {
                let mut created = factory.create(&cwd_for_create, client)?;
                // A saved conversation: its messages replace the new session's (empty) history.
                let saved = match saved_id {
                    None => None,
                    Some(saved_id) => {
                        let store = created.store.as_ref().ok_or_else(|| {
                            anyhow::anyhow!(
                                "saving conversations is off ([sessions] save = false) or there is no state directory"
                            )
                        })?;
                        let saved = store.load(&saved_id).map_err(|e| {
                            anyhow::anyhow!("no saved conversation {saved_id} for this workspace ({e})")
                        })?;
                        let known = (saved.created, saved.title.clone());
                        created.session.resume(saved, &created.model);
                        Some(known)
                    }
                };
                let custom = created.session.custom_commands();
                anyhow::Ok((created, saved, custom))
            })
            .await
            .map_err(|e| anyhow::anyhow!("session startup task failed: {e}"))
            .and_then(|r| r);
            let (
                NewSession {
                    session,
                    notices,
                    store,
                    model,
                    controls,
                },
                saved,
                custom,
            ) = match created {
                Ok(created) => created,
                Err(e) => {
                    return open.fail(error(
                        ErrorCode::INTERNAL_ERROR,
                        format!("cannot start a session in {}: {e:#}", cwd.display()),
                    ));
                }
            };
            let updates = Updates {
                cx: &cx,
                session_id: &id,
                notices: shared.notices.load(Ordering::Relaxed),
                terminals: None,
                diffs: None,
            };
            // `session/load` replays the conversation before answering.
            if matches!(open, Open::Load(_)) {
                replay(&session, &updates);
            }
            let (created, title) = saved.unwrap_or_else(|| (smith_core::unix_now(), String::new()));
            let choices = Choices {
                mode: session.approval().as_str().to_owned(),
                model,
                models: Vec::new(),
                effort: session.config().effort,
            };
            let slot = Arc::new(Slot {
                session: Arc::new(tokio::sync::Mutex::new(session)),
                running: Mutex::new(None),
                prompts: AtomicU64::new(0),
                terminals,
                diffs: Diffs::default(),
                store,
                created,
                title: Mutex::new(title.clone()),
                closed: AtomicBool::new(false),
                choices: Mutex::new(choices),
                controls,
            });
            lock(&shared.sessions).insert(id.0.clone(), Arc::clone(&slot));
            open.succeed(&id, &slot)?;
            if !title.is_empty() {
                updates.send(acp::SessionUpdate::SessionInfoUpdate(
                    acp::SessionInfoUpdate::new().title(title),
                ));
            }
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
                acp::AvailableCommand::new(
                    "context",
                    "Show what fills the context window, by category: system prompt, tools, skills, messages",
                )
                .input(acp::AvailableCommandInput::Unstructured(
                    acp::UnstructuredCommandInput::new("[all]"),
                )),
            ];
            // The custom commands of this workspace and the user's (`/goal`, `/compact` and `/context` are built in).
            commands.extend(
                custom
                    .commands
                    .iter()
                    .filter(|c| !BUILTIN_COMMANDS.contains(&c.name.as_str()))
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
            // The models to switch to, once the host has listed them.
            if let Some(controls) = &slot.controls {
                let models = controls.models().await;
                let options = {
                    let mut choices = lock(&slot.choices);
                    choices.models = models;
                    choices.options(true)
                };
                updates.send(acp::SessionUpdate::ConfigOptionUpdate(
                    acp::ConfigOptionUpdate::new(options),
                ));
            }
            Ok(())
        })
    }

    /// `session/set_mode`: the older way to pick a mode, kept for clients without config options.
    fn set_mode(
        &self,
        req: acp::SetSessionModeRequest,
        responder: Responder<acp::SetSessionModeResponse>,
        cx: &ConnectionTo<Client>,
    ) -> Result<(), Error> {
        let Some(slot) = self.slot(&req.session_id) else {
            return responder.respond_with_error(unknown_session(&req.session_id));
        };
        let notices = self.notices.load(Ordering::Relaxed);
        let cx = cx.clone();
        cx.clone().spawn(async move {
            let after = match slot.choose(controls::MODE, &req.mode_id.0).await {
                Ok(after) => after,
                Err(e) => return responder.respond_with_error(e),
            };
            responder.respond(acp::SetSessionModeResponse::new())?;
            let options = lock(&slot.choices).options(true);
            let updates = Updates::bare(&cx, &req.session_id, notices);
            updates.send(acp::SessionUpdate::ConfigOptionUpdate(
                acp::ConfigOptionUpdate::new(options),
            ));
            if let Some(update) = after {
                updates.send(update);
            }
            Ok(())
        })
    }

    /// `session/set_config_option`: mode, model or effort. Waits for a running prompt to finish.
    fn set_config_option(
        &self,
        req: acp::SetSessionConfigOptionRequest,
        responder: Responder<acp::SetSessionConfigOptionResponse>,
        cx: &ConnectionTo<Client>,
    ) -> Result<(), Error> {
        let Some(slot) = self.slot(&req.session_id) else {
            return responder.respond_with_error(unknown_session(&req.session_id));
        };
        let Some(value) = req.value.as_value_id() else {
            return responder.respond_with_error(error(
                ErrorCode::INVALID_PARAMS,
                format!("{} takes one of its listed values", req.config_id.0),
            ));
        };
        let value = value.0.to_string();
        let notices = self.notices.load(Ordering::Relaxed);
        let cx = cx.clone();
        cx.clone().spawn(async move {
            let after = match slot.choose(&req.config_id.0, &value).await {
                Ok(after) => after,
                Err(e) => return responder.respond_with_error(e),
            };
            let (options, mode) = {
                let choices = lock(&slot.choices);
                (
                    choices.options(slot.controls.is_some()),
                    choices.mode.clone(),
                )
            };
            responder.respond(acp::SetSessionConfigOptionResponse::new(options))?;
            let updates = Updates::bare(&cx, &req.session_id, notices);
            if &*req.config_id.0 == controls::MODE {
                updates.send(acp::SessionUpdate::CurrentModeUpdate(
                    acp::CurrentModeUpdate::new(mode),
                ));
            }
            if let Some(update) = after {
                updates.send(update);
            }
            if &*req.config_id.0 == controls::MODEL
                && let Some(controls) = &slot.controls
            {
                for notice in controls.new_notices() {
                    updates.notice(&notice);
                }
            }
            Ok(())
        })
    }

    /// Stops session `id`, if it's open: a running prompt is cancelled and nothing is saved after.
    fn close(&self, id: &acp::SessionId) {
        if let Some(slot) = lock(&self.sessions).remove(&id.0) {
            slot.closed.store(true, Ordering::Relaxed);
            if let Some((_, token)) = lock(&slot.running).as_ref() {
                token.cancel();
            }
        }
    }

    fn delete_session(
        &self,
        id: &acp::SessionId,
        responder: Responder<acp::DeleteSessionResponse>,
        cx: &ConnectionTo<Client>,
    ) -> Result<(), Error> {
        let was_open = self.slot(id).is_some();
        self.close(id);
        let (state, id) = (self.factory.state_dir(), id.clone());
        // Looks through every workspace's saved files: off the dispatch loop.
        cx.spawn(async move {
            let name = id.0.clone();
            let deleted = tokio::task::spawn_blocking(move || match state {
                Some(state) => SessionStore::delete_everywhere(&state, &name),
                None => Ok(false),
            })
            .await
            .unwrap_or_else(|e| Err(std::io::Error::other(e)));
            match deleted {
                Ok(found) if found || was_open => {
                    responder.respond(acp::DeleteSessionResponse::new())
                }
                Ok(_) => responder.respond_with_error(error(
                    ErrorCode::INVALID_PARAMS,
                    format!("no saved session {}", id.0),
                )),
                Err(e) => responder.respond_with_error(error(
                    ErrorCode::INTERNAL_ERROR,
                    format!("cannot delete session {}: {e}", id.0),
                )),
            }
        })
    }

    fn list_sessions(
        self: &Arc<Self>,
        req: acp::ListSessionsRequest,
        responder: Responder<acp::ListSessionsResponse>,
        cx: &ConnectionTo<Client>,
    ) -> Result<(), Error> {
        let shared = Arc::clone(self);
        // Reading every saved file is file I/O: off the dispatch loop.
        cx.spawn(async move {
            let listed = tokio::task::spawn_blocking(move || {
                shared.saved_sessions(req.cwd.as_deref(), req.cursor.as_deref())
            })
            .await
            .unwrap_or_else(|e| Err(error(ErrorCode::INTERNAL_ERROR, e.to_string())));
            responder.respond_with_result(listed)
        })
    }

    /// A page of saved conversations, newest first: of the workspace `cwd` is in, or of all of them.
    fn saved_sessions(
        &self,
        cwd: Option<&Path>,
        cursor: Option<&str>,
    ) -> Result<acp::ListSessionsResponse, Error> {
        if let Some(cwd) = cwd
            && !cwd.is_absolute()
        {
            return Err(error(
                ErrorCode::INVALID_PARAMS,
                format!("cwd must be an absolute path, got {}", cwd.display()),
            ));
        }
        let start = match cursor {
            None => 0,
            Some(c) => c
                .parse::<usize>()
                .map_err(|_| error(ErrorCode::INVALID_PARAMS, format!("bad cursor {c:?}")))?,
        };
        let Some(state) = self.factory.state_dir() else {
            return Ok(acp::ListSessionsResponse::new(Vec::new()));
        };
        let root = cwd.map(|c| self.factory.workspace_root(c));
        let all: Vec<_> = SessionStore::list_everywhere(&state)
            .into_iter()
            .filter(|s| root.as_ref().is_none_or(|r| &s.workspace == r))
            .collect();
        let page = all
            .iter()
            .skip(start)
            .take(LIST_PAGE)
            .map(|s| {
                acp::SessionInfo::new(s.id.clone(), s.workspace.clone())
                    .title((!s.title.is_empty()).then(|| s.title.clone()))
                    .updated_at(iso8601(s.updated))
            })
            .collect();
        let next = (start + LIST_PAGE < all.len()).then(|| (start + LIST_PAGE).to_string());
        Ok(acp::ListSessionsResponse::new(page).next_cursor(next))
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
        let parts = prompt_parts(&req.prompt);
        let images = prompt_images(&req.prompt);
        if parts.typed.trim().is_empty() && parts.context.trim().is_empty() && images.is_empty() {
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
                result = run_prompt(PromptJob {
                    slot: &slot,
                    cx: &cx,
                    session_id: &req.session_id,
                    parts: &parts,
                    images,
                    cancel: &cancel,
                    notices,
                }) => result,
                () = async move {
                    request_cancelled.cancelled().await;
                    on_request_cancel.cancel();
                    std::future::pending::<()>().await;
                } => unreachable!("never completes"),
            };
            let updates = Updates {
                cx: &cx,
                session_id: &req.session_id,
                notices,
                terminals: None,
                diffs: None,
            };
            save(&slot, &req.session_id, &updates).await;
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

/// The commands smith itself answers in an editor; a custom command can't take their names.
const BUILTIN_COMMANDS: [&str; 3] = ["goal", "compact", "context"];

/// Reads the workspace's custom commands and the user's.
async fn custom_commands(session: &Session) -> smith_core::Commands {
    let template = session.commands_reader();
    tokio::task::spawn_blocking(template)
        .await
        .unwrap_or_default()
}

/// Saves the conversation after a prompt and tells the client its title and when it was last active.
async fn save(slot: &Slot, session_id: &acp::SessionId, updates: &Updates<'_>) {
    let Some(store) = slot.store.clone() else {
        return;
    };
    let session = Arc::clone(&slot.session).lock_owned().await;
    if slot.closed.load(Ordering::Relaxed) || session.messages().is_empty() {
        return;
    }
    let title = smith_core::title_of(session.messages());
    let dir = store.dir().display().to_string();
    let (id, created) = (session_id.0.clone(), slot.created);
    let model = lock(&slot.choices).model.clone();
    let saved = tokio::task::spawn_blocking(move || {
        store.save(
            &id,
            created,
            &model,
            session.messages(),
            session.prompt_marks(),
            session.context_view(),
        )
    })
    .await
    .unwrap_or_else(|e| Err(std::io::Error::other(e)));
    if let Err(e) = saved {
        updates.notice(&format!("couldn't save the conversation in {dir}: {e}"));
        return;
    }
    let mut info = acp::SessionInfoUpdate::new().updated_at(iso8601(smith_core::unix_now()));
    {
        let mut sent = lock(&slot.title);
        if !title.is_empty() && *sent != title {
            info = info.title(title.clone());
            *sent = title;
        }
    }
    updates.send(acp::SessionUpdate::SessionInfoUpdate(info));
}

struct PromptJob<'a> {
    slot: &'a Slot,
    cx: &'a ConnectionTo<Client>,
    session_id: &'a acp::SessionId,
    parts: &'a PromptParts,
    images: Vec<smith_providers::ContentBlock>,
    cancel: &'a CancellationToken,
    notices: bool,
}

async fn run_prompt(job: PromptJob<'_>) -> Result<acp::PromptResponse, Error> {
    let PromptJob {
        slot,
        cx,
        session_id,
        parts,
        images,
        cancel,
        notices,
    } = job;
    let (typed_text, embedded_context) = (parts.typed.as_str(), parts.context.as_str());
    let mut session = slot.session.lock().await;
    let updates = Updates {
        cx,
        session_id,
        notices,
        terminals: Some(&slot.terminals),
        diffs: Some(&slot.diffs),
    };
    // Built-in `/goal`, `/compact` and `/context` are parsed strictly from `typed_text` (never from embedded file
    // context) and cannot be shadowed by untrusted project commands.
    let builtin =
        smith_core::split_command(typed_text).filter(|(name, _)| BUILTIN_COMMANDS.contains(name));
    let expanded = match builtin {
        // Reading the command files is only worth it for a line that could name one.
        None if smith_core::split_command(typed_text).is_some() => {
            custom_commands(&session).await.expand(typed_text)
        }
        _ => None,
    };
    // A custom command's prompt runs as a prompt, even if it starts with "/goal" (as in the TUI and exec).
    let goal = match builtin {
        Some(("goal", rest)) => {
            // A file name in an @-mention may contain `--until`: it mustn't become the check command.
            let offset = typed_text.len() - rest.len();
            let mentions: Vec<std::ops::Range<usize>> = parts
                .mentions
                .iter()
                .filter(|m| m.end > offset)
                .map(|m| m.start.saturating_sub(offset)..m.end - offset)
                .collect();
            let mut g = smith_core::Goal::parse_with_mentions(rest, &mentions)
                .map_err(|e| error(ErrorCode::INVALID_PARAMS, e))?;
            if !embedded_context.is_empty() {
                g.text.push_str(embedded_context);
            }
            Some(g)
        }
        _ => None,
    };
    let mut on_event = |event| updates.event(event);
    // `/compact [what to keep]`: the conversation replaced by its summary.
    if let Some(("compact", focus)) = builtin {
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
    // `/context [all]`: what fills the window, from what the session holds (no model call). A code block keeps
    // the bar and columns as they are; no line of the report starts with a fence.
    if let Some(("context", arg)) = builtin {
        let message = match arg.trim() {
            "" | "all" => format!(
                "```text\n{}\n```\n",
                smith_core::context_report(&session.context_breakdown(), arg.trim() == "all")
            ),
            _ => "Usage: /context [all]\n".to_owned(),
        };
        updates.send(acp::SessionUpdate::AgentMessageChunk(
            acp::ContentChunk::new(text_block(message)),
        ));
        return Ok(acp::PromptResponse::new(acp::StopReason::EndTurn));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_are_iso_8601_utc() {
        assert_eq!(iso8601(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso8601(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(iso8601(1_797_010_245), "2026-12-11T17:30:45Z");
        assert_eq!(iso8601(4_102_444_799), "2099-12-31T23:59:59Z");
    }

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
