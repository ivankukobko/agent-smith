//! Terminal UI: a `ratatui` front end that drives a [`Session`] directly, through the same events and approvals
//! the other front ends use.

mod app;
mod appearance;
pub mod clipboard;
mod complete;
mod diffview;
mod draw_overlays;
mod highlight;
pub mod history;
mod markdown;
pub mod notify;
mod panel;
mod picker;
mod shell;
mod tabs;
mod text;
mod toast;
mod ui;
mod viewer;

use std::collections::{HashSet, VecDeque};
use std::io;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crossterm::event::{
    DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
    EnableFocusChange, EnableMouseCapture, Event, EventStream, KeyboardEnhancementFlags,
    MouseButton, MouseEventKind, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
    supports_keyboard_enhancement,
};
use futures_util::future::{self, BoxFuture};
use futures_util::{Stream, StreamExt};
use ratatui::Terminal;
use ratatui::backend::Backend;
use smith_core::{
    AgentEvent, ApprovalOutcome, ApprovalRequest, Approver, CancellationToken, Session,
    SessionInfo, SessionTemplate, TurnReport,
};
use smith_providers::{ContentBlock, Role};
use tokio::sync::{mpsc, oneshot};

pub use app::{
    App, Entry, Mode, PanelResize, Status, ToolState, TranscriptSearch, WorktreeCommand,
};
pub use appearance::Appearance;
pub use clipboard::Clipboard;
pub use panel::{LoadedModel, Server};
pub use picker::{Choice, Picked, Picker, SecretInput, Typed};
pub use toast::{Toast, ToastKind};
pub use viewer::{LineKind, Viewer, ViewerAction};

/// What the TUI asks of the program hosting it, which knows the config: models to offer, and rebuilding the
/// session for another model or mode.
pub trait Host: Send + Sync {
    /// The models to offer, labelled `provider/model`. May ask local servers what they have.
    fn models(&self) -> BoxFuture<'static, Vec<Choice>>;
    /// Points `session` at model `id` (`provider/model`) for the next prompts.
    fn switch_model(&self, id: &str, session: &mut Session) -> Result<(), String>;
    /// Makes `id` the default in the user config; returns what to tell the user.
    fn save_default_model(&self, id: &str) -> Result<String, String>;
    /// Puts `session` in `mode` for the next prompts.
    fn set_mode(&self, mode: Mode, session: &mut Session) -> Result<(), String>;
    /// The changes in `session`'s workspace, as a unified diff (`git diff`, untracked files listed).
    fn diff(&self, session: &Session) -> Result<String, String>;
    /// Saves the conversation so far; called after each prompt.
    fn save_session(&self, session: &Session) -> Result<(), String> {
        let _ = session;
        Ok(())
    }
    /// This workspace's saved conversations, newest first.
    fn saved_sessions(&self) -> Vec<SessionInfo> {
        Vec::new()
    }
    /// Loads the saved conversation `id` into `session`; later saves go to it. Returns what to tell the user.
    fn resume_session(&self, id: &str, session: &mut Session) -> Result<String, String> {
        let _ = (id, session);
        Err("saved conversations aren't available here".into())
    }
    /// Deletes the saved conversation `id` from this workspace. Only the saved file goes: a chat that is open on it
    /// keeps its messages, and its next save writes the file again.
    fn delete_session(&self, id: &str) -> Result<(), String> {
        let _ = id;
        Err("deleting conversations isn't available here".into())
    }
    /// Starts a new conversation: later saves go to a new file.
    fn new_session(&self) {}
    /// The id of the saved conversation this chat saves to; `None` when nothing is saved.
    fn conversation(&self) -> Option<String> {
        None
    }
    /// A host for a new chat: the same settings, its own model, mode and saved conversation from here on.
    /// `None` leaves the new chat without one (no model switching, modes, diffs or saving).
    fn fork(&self) -> Option<Arc<dyn Host>> {
        None
    }
    /// A new chat in a new git worktree of the workspace's repository (named after `name`, if given), with
    /// its own session (asking `approver`) and host.
    fn worktree_chat(
        &self,
        name: Option<String>,
        approver: Arc<dyn Approver>,
    ) -> BoxFuture<'static, Result<Box<NewChat>, String>> {
        let _ = (name, approver);
        Box::pin(async { Err("worktrees aren't available here".into()) })
    }
    /// `/worktree` in this chat: what to tell the user, and whether the chat's worktree is gone (so the chat
    /// closes).
    fn worktree(
        &self,
        command: WorktreeCommand,
    ) -> BoxFuture<'static, Result<(String, bool), String>> {
        let _ = command;
        Box::pin(async { Err("worktrees aren't available here".into()) })
    }
    /// Loads the current model again on its local server (LM Studio) with a `tokens` context, or the
    /// configured one; returns the context it's loaded with and what to tell the user.
    fn reload_model(
        &self,
        tokens: Option<u64>,
    ) -> BoxFuture<'static, Result<(u64, String), String>> {
        let _ = tokens;
        Box::pin(async { Err("reloading the model isn't available here".into()) })
    }
    /// What the local server running the current model reports, for the side panel: `None` when the model
    /// isn't on a server on this machine, an error when that server doesn't answer.
    fn server(&self) -> BoxFuture<'static, Option<Result<Server, String>>> {
        Box::pin(async { None })
    }
    /// How long to wait between checks of the model's server while idle; `None` for no background checks.
    fn server_check_every(&self) -> Option<Duration> {
        None
    }
}

/// The transcript of `session`'s conversation, as the app shows it: prompts, answers, and tool calls with their
/// results.
pub fn transcript(session: &Session) -> Vec<Entry> {
    let mut entries = Vec::new();
    for message in session.messages() {
        for block in &message.content {
            match (message.role, block) {
                (Role::User, ContentBlock::Text { text }) => {
                    entries.push(Entry::User(text.clone()))
                }
                (Role::Assistant, ContentBlock::Text { text }) if !text.trim().is_empty() => {
                    entries.push(Entry::Assistant(text.clone()));
                }
                (_, ContentBlock::ToolUse { id, name, input }) => entries.push(Entry::Tool {
                    id: id.clone(),
                    title: session.call_title(name, input),
                    state: app::ToolState::Done,
                    preview: String::new(),
                    diff: String::new(),
                    output: String::new(),
                }),
                (
                    _,
                    ContentBlock::ToolResult {
                        tool_use_id,
                        content,
                        is_error,
                    },
                ) => {
                    let call = entries.iter_mut().rev().find_map(|e| match e {
                        Entry::Tool {
                            id,
                            state,
                            preview,
                            output,
                            ..
                        } if id == tool_use_id => Some((state, preview, output)),
                        _ => None,
                    });
                    if let Some((state, preview, output)) = call {
                        if *is_error {
                            *state = app::ToolState::Failed;
                        }
                        *preview = text::preview_of(content);
                        output.clone_from(content);
                    }
                }
                _ => {}
            }
        }
    }
    entries
}

/// How often the side panel refreshes while it's shown.
const PANEL_REFRESH: Duration = Duration::from_secs(2);
/// How often the spinner and elapsed timer redraw while a prompt or command is running.
const BUSY_TICK: Duration = Duration::from_millis(100);

enum PanelUpdate {
    Machine(panel::Machine),
    /// The model (`provider/model`) and what its server said.
    Server(String, Option<Result<Server, String>>),
    /// The workspace's saved conversations.
    Recent(Vec<SessionInfo>),
}

/// Reads the machine and asks `host` about `model`'s server, in the background; the answers come back as
/// [`PanelUpdate`]s. A reading or question still under way is not started again.
fn refresh_panel(
    sampler: &Arc<std::sync::Mutex<panel::Sampler>>,
    host: Option<Arc<dyn Host>>,
    model: &str,
    asking: &Arc<std::sync::atomic::AtomicBool>,
    updates: &mpsc::UnboundedSender<PanelUpdate>,
) {
    let sampler = sampler.clone();
    let tx = updates.clone();
    tokio::task::spawn_blocking(move || {
        let Ok(mut sampler) = sampler.try_lock() else {
            return;
        };
        let _ = tx.send(PanelUpdate::Machine(sampler.sample()));
    });
    check_server(host, model, asking, updates);
}

/// Asks `host` about `model`'s local server in the background, unless a question is still under way. The answer
/// comes back as a [`PanelUpdate::Server`].
fn check_server(
    host: Option<Arc<dyn Host>>,
    model: &str,
    asking: &Arc<std::sync::atomic::AtomicBool>,
    updates: &mpsc::UnboundedSender<PanelUpdate>,
) {
    use std::sync::atomic::Ordering;
    let Some(host) = host else {
        return;
    };
    if asking.swap(true, Ordering::AcqRel) {
        return;
    }
    let (asking, tx, model) = (asking.clone(), updates.clone(), model.to_owned());
    tokio::spawn(async move {
        let server = host.server().await;
        asking.store(false, Ordering::Release);
        let _ = tx.send(PanelUpdate::Server(model, server));
    });
}

/// What the footer says about a model's server: `None` when the model isn't on a local server.
fn server_state(
    model: &str,
    server: Option<&Result<panel::Server, String>>,
) -> Option<app::ServerState> {
    let up = server?.is_ok();
    let (provider, _) = model.split_once('/')?;
    Some(app::ServerState {
        provider: provider.to_owned(),
        up,
    })
}

/// Lines one wheel step scrolls.
const WHEEL_LINES: isize = 3;

/// Files listed for `@` completion at most.
const MAX_LISTED_FILES: usize = 50_000;
/// Largest file attached by an `@mention`, and most attached in one prompt, in bytes.
const MAX_ATTACHED_FILE: usize = 100 * 1024;
const MAX_ATTACHED_TOTAL: usize = 400 * 1024;

/// The files `@mentioned` in `mentions_source`, attached to `base_prompt`: text files appended to the prompt
/// (so the model needn't read them), images (`.png`, `.jpg`, `.gif`, `.webp`) as image blocks. Scanning
/// `mentions_source` (what the user typed) rather than an expanded custom command template ensures untrusted
/// `.agent-smith/commands/*.md` files cannot exfiltrate local files or images.
fn attach_mentions(
    session: &Session,
    base_prompt: &str,
    mentions_source: &str,
) -> (String, Vec<String>, Vec<smith_providers::ContentBlock>) {
    let workspace = session.workspace();
    let mut text = base_prompt.to_owned();
    let mut attached = Vec::new();
    let mut images = Vec::new();
    let mut total = 0usize;
    for path in complete::mentions(mentions_source) {
        if is_folder(workspace, &path) {
            attached.push(attach_folder(workspace, &path, &mut text));
            continue;
        }
        if complete::is_image_path(&path) {
            match read_image(workspace, &path) {
                Ok(Some((image, size))) => {
                    images.push(image);
                    attached.push(format!("{path} (image, {} KB)", size.div_ceil(1000)));
                }
                Ok(None) => {}
                Err(why) => attached.push(format!("{path} (not attached: {why})")),
            }
            continue;
        }
        let Ok(rel) = workspace.relative(&path) else {
            continue;
        };
        if workspace.check_read(&rel).is_err() {
            continue;
        }
        let Ok(content) = workspace.read_current(&rel) else {
            continue;
        };
        if content.len() > MAX_ATTACHED_FILE || total + content.len() > MAX_ATTACHED_TOTAL {
            text.push_str(&format!(
                "\n\n<file path=\"{path}\">(not attached: too large; read it with read_file)</file>"
            ));
            attached.push(format!("{path} (too large; only named)"));
            continue;
        }
        total += content.len();
        workspace.note_seen(&rel, &content);
        text.push_str(&format!("\n\n<file path=\"{path}\">\n{content}"));
        if !content.ends_with('\n') {
            text.push('\n');
        }
        text.push_str("</file>");
        attached.push(format!("{path} ({} lines)", content.lines().count()));
    }
    (text, attached, images)
}

/// Whether a mention names a folder: a trailing `/`, or a real directory (a symlink to one is not followed).
fn is_folder(workspace: &smith_tools::Workspace, path: &str) -> bool {
    path.ends_with('/')
        || workspace.relative(path).is_ok_and(|rel| {
            std::fs::symlink_metadata(workspace.absolute(&rel)).is_ok_and(|m| m.is_dir())
        })
}

/// Lists a folder the user `@mentioned` into the prompt: the names of the files in it, not their contents, so the
/// model reads only what it needs (with `read_file`). Folders outside the workspace and anything the read rules
/// deny are left out. Returns the note shown in the transcript.
fn attach_folder(workspace: &smith_tools::Workspace, path: &str, text: &mut String) -> String {
    const MAX_NAMES: usize = 200;
    let outside = format!("{path} (not attached: folders must be inside the workspace)");
    let folder = path.trim_end_matches('/');
    let folder = if folder.is_empty() { "." } else { folder };
    let Ok(rel) = workspace.relative(folder) else {
        return outside;
    };
    // Resolve links, so a folder that is a link out of the workspace is not listed.
    let Ok(canonical) = canonicalize_clean(&workspace.absolute(&rel)) else {
        return format!("{path} (not attached: no such folder)");
    };
    if !canonical.starts_with(workspace.root()) {
        return outside;
    }
    if workspace.guard().is_read_denied(&canonical) {
        return format!("{path} (not attached: the read rules deny it)");
    }
    let names: Vec<String> = workspace
        .walk_files(&canonical)
        .into_iter()
        .filter(|rel| !workspace.guard().is_read_denied(&workspace.absolute(rel)))
        .map(|rel| smith_tools::Workspace::display(&rel))
        .collect();
    text.push_str(&format!("\n\n<folder path=\"{path}\">\n"));
    if names.is_empty() {
        text.push_str("(no files)\n");
    }
    text.push_str("(the files in it, by name; read the ones you need with read_file)\n");
    for name in names.iter().take(MAX_NAMES) {
        text.push_str(name);
        text.push('\n');
    }
    if names.len() > MAX_NAMES {
        text.push_str(&format!("… and {} more\n", names.len() - MAX_NAMES));
    }
    text.push_str("</folder>");
    format!("{path} ({} files, names only)", names.len())
}

/// What the `@` popup completes: every workspace file that isn't read-denied, and each folder above them (with a
/// trailing `/`). Names with spaces are left out, since a mention can't name them.
fn listed_paths(workspace: &smith_tools::Workspace) -> Vec<String> {
    let files: Vec<std::path::PathBuf> = workspace
        .walk_files(workspace.root())
        .into_iter()
        .filter(|rel| !workspace.guard().is_read_denied(&workspace.absolute(rel)))
        .collect();
    let mut folders = std::collections::BTreeSet::new();
    for rel in &files {
        for dir in rel.ancestors().skip(1) {
            if !dir.as_os_str().is_empty() {
                folders.insert(format!("{}/", smith_tools::Workspace::display(dir)));
            }
        }
    }
    folders
        .into_iter()
        .chain(files.iter().map(|rel| smith_tools::Workspace::display(rel)))
        .filter(|path| !path.contains(char::is_whitespace))
        .take(MAX_LISTED_FILES)
        .collect()
}

/// An image the user named: in the workspace (confined and read-deny checked after symlink resolution) or
/// outside by an explicit absolute or `~/` path (still read-deny checked after canonicalization).
/// `Ok(None)`: there's no such file (the mention wasn't meant as one).
fn read_image(
    workspace: &smith_tools::Workspace,
    path: &str,
) -> Result<Option<(smith_providers::ContentBlock, usize)>, String> {
    let (file, confine_to_workspace) = match workspace.relative(path) {
        Ok(rel) => {
            if workspace.check_read(&rel).is_err() {
                return Err("the read rules deny it".into());
            }
            (workspace.absolute(&rel), true)
        }
        Err(_) => {
            let expanded = if let Some(rest) = path.strip_prefix("~/") {
                match std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
                    Some(home) => std::path::PathBuf::from(home).join(rest),
                    None => return Ok(None),
                }
            } else {
                std::path::PathBuf::from(path)
            };
            (expanded, false)
        }
    };
    if !file.is_absolute() {
        return Ok(None);
    }
    let Ok(canonical) = canonicalize_clean(&file) else {
        return Ok(None);
    };
    if confine_to_workspace && !canonical.starts_with(workspace.root()) {
        return Err("the path leaves the workspace".into());
    }
    if workspace.guard().is_read_denied(&canonical) {
        return Err("the read rules deny it".into());
    }
    let meta = std::fs::metadata(&canonical).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Ok(None);
    }
    let size = meta.len();
    if size > smith_providers::MAX_IMAGE_BYTES as u64 {
        return Err(format!(
            "{} KB is too large (at most {} KB)",
            size.div_ceil(1000),
            smith_providers::MAX_IMAGE_BYTES / 1000
        ));
    }
    let bytes = std::fs::read(&canonical).map_err(|e| e.to_string())?;
    let image = smith_providers::ContentBlock::image(&bytes)?;
    Ok(Some((image, bytes.len())))
}

fn canonicalize_clean(path: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    let p = std::fs::canonicalize(path)?;
    if cfg!(windows)
        && let Some(stripped) = p.to_str().and_then(|s| s.strip_prefix(r"\\?\"))
    {
        return Ok(std::path::PathBuf::from(stripped));
    }
    Ok(p)
}

/// One approval the session is waiting for.
#[derive(Debug)]
struct Ask {
    request: ApprovalRequest,
    reply: oneshot::Sender<ApprovalOutcome>,
}

type Remembered = Arc<Mutex<HashSet<String>>>;

/// Asks the TUI's user; give it to the session.
#[derive(Debug)]
struct TuiApprover {
    asks: mpsc::UnboundedSender<Ask>,
    always: Remembered,
}

impl Approver for TuiApprover {
    fn approve(&self, request: ApprovalRequest) -> BoxFuture<'static, bool> {
        let fut = self.decide(request);
        Box::pin(async move { matches!(fut.await, ApprovalOutcome::Allow) })
    }

    fn decide(&self, request: ApprovalRequest) -> BoxFuture<'static, ApprovalOutcome> {
        let remembered = request.scope.as_ref().is_some_and(|scope| {
            self.always
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains(scope)
        });
        if remembered {
            return Box::pin(future::ready(ApprovalOutcome::Allow));
        }
        let (reply, answer) = oneshot::channel();
        if self.asks.send(Ask { request, reply }).is_err() {
            return Box::pin(future::ready(ApprovalOutcome::Deny(None)));
        }
        Box::pin(async move { answer.await.unwrap_or(ApprovalOutcome::Deny(None)) })
    }
}

/// The TUI's end of the approver.
#[derive(Debug)]
pub struct Approvals {
    asks: mpsc::UnboundedReceiver<Ask>,
    always: Remembered,
}

/// An approver for the session, and the end the TUI answers from.
pub fn approvals() -> (Arc<dyn Approver>, Approvals) {
    let (tx, rx) = mpsc::unbounded_channel();
    let always = Remembered::default();
    let approver = TuiApprover {
        asks: tx,
        always: always.clone(),
    };
    (Arc::new(approver), Approvals { asks: rx, always })
}

/// Work for the task that owns the session.
#[derive(Debug)]
enum Job {
    Prompt(String, CancellationToken),
    Goal(smith_core::Goal, CancellationToken),
    /// `/compact`: what to keep especially.
    Compact(String, CancellationToken),
    /// `/reload`: the context to load the model with, if given.
    Reload(Option<u64>, CancellationToken),
    /// Read the custom commands again (done after every job; this one does nothing else).
    Commands,
    Undo,
    Clear,
    ListModels,
    SwitchModel {
        id: String,
        save: bool,
    },
    SetEffort(Option<smith_config::Effort>),
    Worktree(WorktreeCommand),
    SetMode {
        mode: Mode,
        previous: Mode,
    },
    SetModeAndSend {
        mode: Mode,
        previous: Mode,
        prompt: String,
        cancel: CancellationToken,
    },
    Diff,
    Sessions,
    /// Deletes a saved conversation, then shows the list again.
    DeleteSession(String),
    RewindPoints,
    Rewind {
        index: usize,
        conversation: bool,
        files: bool,
    },
    Resume(String),
    /// A sibling session and host for a new chat, asking `Arc<dyn Approver>`.
    /// A command the user typed after `!`.
    Shell(String, CancellationToken),
    ListFiles,
}

/// A new chat: its session and host, and what to call it and tell the user (a chat on the same workspace when
/// empty).
pub struct NewChat {
    pub session: Session,
    pub host: Option<Arc<dyn Host>>,
    pub name: Option<String>,
    pub notices: Vec<String>,
}

impl std::fmt::Debug for NewChat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewChat")
            .field("root", &self.session.workspace().root())
            .field("name", &self.name)
            .field("notices", &self.notices)
            .finish_non_exhaustive()
    }
}

/// A chat being opened from another, until its session arrives.
struct Forking {
    approvals: Approvals,
    name: Option<String>,
    /// Put the new chat in the mode its parent is in once it starts.
    sync_mode: bool,
}

/// What that task reports back.
enum Report {
    Event(AgentEvent),
    Finished(Result<TurnReport, String>),
    Note(String),
    Failed(String),
    Models(Vec<Choice>),
    /// Now using this model, at this effort, with this context window.
    Model(String, Option<smith_config::Effort>, Option<u64>),
    Effort(Option<smith_config::Effort>),
    /// Now in this mode.
    Mode(Mode),
    /// Still in this mode: the switch failed.
    ModeKept(Mode),
    /// Text for the viewer: title, whether it's a diff, the text.
    Show(String, bool, String),
    Sessions(Vec<SessionInfo>),
    /// A conversation was resumed: its transcript, and what to say about it.
    Resumed(Vec<Entry>, String),
    RewindPoints(Vec<smith_core::RewindPoint>),
    Todos(Vec<smith_core::Todo>),
    Commands(smith_core::Commands),
    Compacted(Result<smith_core::Compacted, String>),
    /// `/reload` is done: the context the model is loaded with and what happened.
    Reloaded(Result<(u64, String), String>),
    /// The conversation now (when it went back), whether files went back, and what happened.
    Rewound(Result<(Option<Vec<Entry>>, bool, smith_core::Rewound), String>),
    /// A `!command` finished.
    ShellDone,
    /// The workspace's files, for `@` completion.
    Files(Vec<String>),
    /// The new chat, or why there isn't one.
    Forked(Result<Box<NewChat>, String>),
    /// The chat's worktree is gone: close the chat.
    Close,
    /// A job other than a prompt is done.
    JobDone,
}

async fn worker(
    mut session: Session,
    models: Option<Arc<dyn Host>>,
    template: Arc<std::sync::Mutex<SessionTemplate>>,
    mut jobs: mpsc::UnboundedReceiver<Job>,
    out: mpsc::UnboundedSender<Report>,
) {
    // Saving is reported once, not after every prompt.
    let mut save_failed = false;
    let mut shells = 0u32;
    let _ = out.send(Report::Commands(session.custom_commands()));
    while let Some(job) = jobs.recv().await {
        let prompt = matches!(
            job,
            Job::Prompt(..)
                | Job::SetModeAndSend { .. }
                | Job::Shell(..)
                | Job::Goal(..)
                | Job::Compact(..)
                | Job::Reload(..)
        );
        match job {
            Job::Prompt(prompt, cancel) => {
                run_prompt_job(
                    &mut session,
                    &models,
                    &mut save_failed,
                    prompt,
                    cancel,
                    &out,
                )
                .await;
            }
            Job::SetModeAndSend {
                mode,
                previous,
                prompt,
                cancel,
            } => {
                let result = match &models {
                    None => Err("changing modes isn't available here".to_owned()),
                    Some(host) => host.set_mode(mode, &mut session),
                };
                match result {
                    Ok(()) => {
                        let _ = out.send(Report::Mode(mode));
                        run_prompt_job(
                            &mut session,
                            &models,
                            &mut save_failed,
                            prompt,
                            cancel,
                            &out,
                        )
                        .await;
                    }
                    Err(e) => {
                        let _ = out.send(Report::ModeKept(previous));
                        let _ = out.send(Report::Finished(Err(format!(
                            "can't switch to {mode} mode: {e}"
                        ))));
                    }
                }
            }
            Job::Goal(goal, cancel) => {
                let events = out.clone();
                let mut on_event = move |e: AgentEvent| {
                    let _ = events.send(Report::Event(e));
                };
                let result = session.run_goal(&goal, &mut on_event, &cancel).await;
                let _ = out.send(Report::Finished(
                    result.map(|r| r.last).map_err(|e| e.to_string()),
                ));
                if let Some(host) = &models
                    && let Err(e) = host.save_session(&session)
                    && !save_failed
                {
                    save_failed = true;
                    let _ = out.send(Report::Failed(format!(
                        "couldn't save the conversation: {e}"
                    )));
                }
            }
            Job::Compact(focus, cancel) => {
                let events = out.clone();
                let mut on_event = move |e: AgentEvent| {
                    let _ = events.send(Report::Event(e));
                };
                let result = session.compact(&focus, &mut on_event, &cancel).await;
                let ok = result.is_ok();
                let _ = out.send(Report::Compacted(result.map_err(|e| e.to_string())));
                if ok
                    && let Some(host) = &models
                    && let Err(e) = host.save_session(&session)
                    && !save_failed
                {
                    save_failed = true;
                    let _ = out.send(Report::Failed(format!(
                        "couldn't save the conversation: {e}"
                    )));
                }
            }
            Job::Reload(tokens, cancel) => {
                let result = match &models {
                    Some(host) => tokio::select! {
                        biased;
                        () = cancel.cancelled() => Err(RELOAD_CANCELLED.into()),
                        res = host.reload_model(tokens) => res,
                    },
                    None => Err("reloading the model isn't available here".into()),
                };
                if let Ok((loaded, _)) = &result {
                    session.set_context_window(*loaded);
                }
                let _ = out.send(Report::Reloaded(result));
            }
            Job::Commands => {}
            Job::Undo => {
                let _ = out.send(undo(&session));
            }
            Job::Clear => {
                session.clear();
                if let Some(host) = &models {
                    host.new_session();
                }
                let _ = out.send(Report::Note("new conversation".into()));
            }
            Job::ListModels => {
                let list = match &models {
                    Some(host) => host.models().await,
                    None => Vec::new(),
                };
                let _ = out.send(Report::Models(list));
            }
            Job::ListFiles => {
                let workspace = session.workspace().clone();
                let files = tokio::task::spawn_blocking(move || listed_paths(&workspace))
                    .await
                    .unwrap_or_default();
                let _ = out.send(Report::Files(files));
            }
            Job::Shell(command, cancel) => {
                shells += 1;
                let id = format!("shell-{shells}");
                let send = |e| {
                    let _ = out.send(Report::Event(e));
                };
                send(AgentEvent::ToolCall {
                    id: id.clone(),
                    name: "shell".into(),
                    input: serde_json::json!({ "command": command }),
                    title: format!("! {command}"),
                    activity: smith_core::Activity::Execute,
                    locations: Vec::new(),
                    preview: None,
                    change: None,
                });
                let root = session.workspace().root().to_path_buf();
                // Output is redacted before the screen and the model see it, as tool output is in the session.
                let redactor = session.redactor();
                let (live_tx, mut live_rx) = mpsc::unbounded_channel::<String>();
                let mut live = smith_tools::StreamRedactor::new((*redactor).clone());
                let ran = smith_tools::drive_live(
                    shell::run(&command, &root, &cancel, Some(live_tx)),
                    &mut live_rx,
                    |raw| {
                        let text = live.push(&raw);
                        if !text.is_empty() {
                            send(AgentEvent::ToolOutputDelta {
                                id: id.clone(),
                                text,
                            });
                        }
                    },
                )
                .await;
                let rest = live.finish();
                if !rest.is_empty() {
                    send(AgentEvent::ToolOutputDelta {
                        id: id.clone(),
                        text: rest,
                    });
                }
                session.add_context(&redactor.redact_owned(ran.note_for_model(&command)));
                let mut output = redactor.redact_owned(ran.output.clone());
                if let Some(why) = ran.stopped {
                    output.push_str(&format!("\n[{why}]"));
                } else if let Some(code) = ran.code.filter(|&c| c != 0) {
                    output.push_str(&format!("\n[exit code {code}]"));
                }
                send(AgentEvent::ToolResult {
                    id,
                    name: "shell".into(),
                    is_error: ran.failed(),
                    output,
                });
                let _ = out.send(Report::ShellDone);
            }
            Job::RewindPoints => {
                let _ = out.send(Report::RewindPoints(session.rewind_points()));
            }
            Job::Rewind {
                index,
                conversation,
                files,
            } => {
                let report = match session.rewind(index, conversation, files) {
                    Ok(rewound) => {
                        if let Some(host) = &models
                            && let Err(e) = host.save_session(&session)
                        {
                            let _ = out.send(Report::Failed(format!(
                                "couldn't save the conversation: {e}"
                            )));
                        }
                        let entries = conversation.then(|| transcript(&session));
                        Report::Rewound(Ok((entries, files, rewound)))
                    }
                    Err(e) => Report::Rewound(Err(e)),
                };
                let _ = out.send(report);
            }
            Job::Sessions => {
                let list = models
                    .as_ref()
                    .map(|h| h.saved_sessions())
                    .unwrap_or_default();
                let _ = out.send(Report::Sessions(list));
            }
            Job::DeleteSession(id) => {
                let report = match &models {
                    None => Report::Failed("saved conversations aren't available here".into()),
                    Some(host) if host.conversation().as_deref() == Some(id.as_str()) => {
                        Report::Failed(format!(
                            "{id} is this chat's conversation; start a new one with /new, then delete it"
                        ))
                    }
                    Some(host) => match host.delete_session(&id) {
                        Ok(()) => Report::Note(format!("deleted conversation {id}")),
                        Err(e) => Report::Failed(format!("can't delete {id}: {e}")),
                    },
                };
                let _ = out.send(report);
                // Show the list again without the deleted conversation.
                let list = models
                    .as_ref()
                    .map(|h| h.saved_sessions())
                    .unwrap_or_default();
                let _ = out.send(Report::Sessions(list));
            }
            Job::Resume(id) => {
                let report = match &models {
                    None => Report::Failed("saved conversations aren't available here".into()),
                    Some(host) => match host.resume_session(&id, &mut session) {
                        Ok(note) => Report::Resumed(transcript(&session), note),
                        Err(e) => Report::Failed(format!("can't resume {id}: {e}")),
                    },
                };
                let _ = out.send(report);
            }
            Job::Worktree(command) => match &models {
                None => {
                    let _ = out.send(Report::Failed("worktrees aren't available here".into()));
                }
                Some(host) => match host.worktree(command).await {
                    Ok((text, gone)) => {
                        let _ = out.send(Report::Note(text));
                        if gone {
                            let _ = out.send(Report::Close);
                        }
                    }
                    Err(e) => {
                        let _ = out.send(Report::Failed(e));
                    }
                },
            },
            Job::Diff => {
                let report = match &models {
                    None => Report::Failed("diffs aren't available here".into()),
                    Some(host) => match host.diff(&session) {
                        Ok(diff) if diff.trim().is_empty() => {
                            Report::Note("no changes in the workspace".into())
                        }
                        Ok(diff) => Report::Show("Workspace changes (git diff)".into(), true, diff),
                        Err(e) => Report::Failed(e),
                    },
                };
                let _ = out.send(report);
            }
            Job::SetMode { mode, previous } => {
                let result = match &models {
                    None => Err("changing modes isn't available here".to_owned()),
                    Some(host) => host.set_mode(mode, &mut session),
                };
                match result {
                    Ok(()) => {
                        let _ = out.send(Report::Mode(mode));
                    }
                    Err(e) => {
                        let _ =
                            out.send(Report::Failed(format!("can't switch to {mode} mode: {e}")));
                        let _ = out.send(Report::ModeKept(previous));
                    }
                }
            }
            Job::SetEffort(effort) => {
                session.set_effort(effort);
                let _ = out.send(Report::Effort(effort));
            }
            Job::SwitchModel { id, save } => {
                for report in switch_model(models.as_deref(), &mut session, &id, save) {
                    let _ = out.send(report);
                }
            }
        }
        // Model and mode changes reach new chats opened from here on.
        *template.lock().unwrap_or_else(PoisonError::into_inner) = session.template();
        // The to-do list follows the conversation: resumed, rewound or cleared.
        let _ = out.send(Report::Todos(session.todos()));
        // Custom commands are read again after every job, so new and changed files show up.
        let _ = out.send(Report::Commands(session.custom_commands()));
        if !prompt {
            let _ = out.send(Report::JobDone);
        }
    }
}

/// Switches `session` to `id`; what to tell the UI.
/// Stopping `/reload` halfway can leave LM Studio without the model, or still loading it.
const RELOAD_CANCELLED: &str = "cancelled. LM Studio may have unloaded the model already, or still be loading \
it (`lms ps` shows which): /reload again, or the next prompt loads it with LM Studio's own settings";

async fn run_prompt_job(
    session: &mut Session,
    models: &Option<Arc<dyn Host>>,
    save_failed: &mut bool,
    prompt: String,
    cancel: CancellationToken,
    out: &mpsc::UnboundedSender<Report>,
) {
    // A custom command: its template, filled in; rewinding brings back what was typed.
    let commands = session.custom_commands();
    let (prompt, typed) = match commands.expand(&prompt) {
        Some(expanded) => {
            if let Some(command) = prompt
                .trim_start()
                .strip_prefix('/')
                .and_then(|r| r.split_whitespace().next())
                .and_then(|name| commands.get(name))
                .filter(|c| c.source != smith_core::CommandSource::Builtin)
            {
                let _ = out.send(Report::Note(format!(
                    "/{}: the prompt from {}",
                    command.name,
                    command.path.display()
                )));
            }
            (expanded, Some(prompt))
        }
        None => (prompt, None),
    };
    // Expand `@mentions` only from what the user actually typed, never from an untrusted custom
    // command template.
    let mentions_source = typed.as_deref().unwrap_or(&prompt);
    let (sent, attached, images) = attach_mentions(session, &prompt, mentions_source);
    if let Some(typed) = &typed {
        session.label_next_prompt(typed);
    } else if !attached.is_empty() {
        // Rewinding brings back what was typed, not the attached files.
        session.label_next_prompt(&prompt);
    }
    let prompt = sent;
    if !attached.is_empty() {
        let _ = out.send(Report::Note(format!("attached {}", attached.join(", "))));
    }
    let events = out.clone();
    let mut on_event = move |e: AgentEvent| {
        let _ = events.send(Report::Event(e));
    };
    let result = session
        .run_with_images(&prompt, images, &mut on_event, &cancel)
        .await;
    let _ = out.send(Report::Finished(result.map_err(|e| e.to_string())));
    if let Some(host) = models
        && let Err(e) = host.save_session(session)
        && !*save_failed
    {
        *save_failed = true;
        let _ = out.send(Report::Failed(format!(
            "couldn't save the conversation: {e}"
        )));
    }
}

fn switch_model(
    host: Option<&dyn Host>,
    session: &mut Session,
    id: &str,
    save: bool,
) -> Vec<Report> {
    let Some(host) = host else {
        return vec![Report::Failed(
            "switching models isn't available here".into(),
        )];
    };
    if let Err(e) = host.switch_model(id, session) {
        return vec![Report::Failed(format!("can't switch to {id}: {e}"))];
    }
    let config = session.config();
    let mut reports = vec![Report::Model(
        id.to_owned(),
        config.effort,
        config.context_window,
    )];
    let mut note = format!("now using {id}");
    if save {
        match host.save_default_model(id) {
            Ok(saved) => note = format!("{note}; {saved}"),
            Err(e) => reports.push(Report::Failed(format!("not saved as the default: {e}"))),
        }
    }
    reports.push(Report::Note(note));
    reports
}

fn undo(session: &Session) -> Report {
    let workspace = session.workspace();
    let Some(store) = workspace.checkpoints() else {
        return Report::Failed(
            "no state directory (set HOME or AGENT_SMITH_STATE_DIR), so there are no checkpoints"
                .into(),
        );
    };
    match store.undo_latest(workspace) {
        Ok(None) => Report::Note("nothing to undo".into()),
        Ok(Some(undone)) => {
            let mut text = format!(
                "undid the changes from: {}",
                undone.label.lines().next().unwrap_or_default()
            );
            for path in &undone.restored {
                text.push_str(&format!("\n  restored {path}"));
            }
            for path in &undone.removed {
                text.push_str(&format!("\n  deleted {path} (the agent had created it)"));
            }
            Report::Note(text)
        }
        Err(e) => Report::Failed(format!("undo failed: {e}")),
    }
}

/// The terminal while smith runs: startup screens ([`Tui::pick`]), then the chat ([`Tui::run`]). Dropping it
/// gives the terminal back, also on errors.
pub struct Tui {
    runtime: tokio::runtime::Runtime,
    terminal: ratatui::DefaultTerminal,
    events: Option<EventStream>,
    notifications: smith_config::NotificationsConfig,
    history_path: Option<std::path::PathBuf>,
    appearance: Appearance,
}

impl std::fmt::Debug for Tui {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Tui")
    }
}

/// Tracks whether we pushed Kitty keyboard enhancement flags, so restore/suspend pops them cleanly.
static KITTY_KEYBOARD_ENABLED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn push_kitty_keyboard() {
    use std::sync::atomic::Ordering;
    if supports_keyboard_enhancement().unwrap_or(false)
        && crossterm::execute!(
            io::stdout(),
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        )
        .is_ok()
    {
        KITTY_KEYBOARD_ENABLED.store(true, Ordering::Release);
    }
}

fn pop_kitty_keyboard() {
    use std::sync::atomic::Ordering;
    if KITTY_KEYBOARD_ENABLED.swap(false, Ordering::AcqRel) {
        let _ = crossterm::execute!(io::stdout(), PopKeyboardEnhancementFlags);
    }
}

fn enter_terminal_modes() {
    let _ = crossterm::execute!(
        io::stdout(),
        EnableBracketedPaste,
        EnableMouseCapture,
        EnableFocusChange
    );
    push_kitty_keyboard();
}

fn suspend_for_editor() {
    pop_kitty_keyboard();
    let _ = crossterm::execute!(
        io::stdout(),
        DisableFocusChange,
        DisableMouseCapture,
        DisableBracketedPaste,
        LeaveAlternateScreen
    );
    let _ = disable_raw_mode();
}

fn resume_from_editor() {
    let _ = enable_raw_mode();
    let _ = crossterm::execute!(
        io::stdout(),
        EnterAlternateScreen,
        EnableBracketedPaste,
        EnableMouseCapture,
        EnableFocusChange
    );
    push_kitty_keyboard();
}

/// Splits an editor command line (from `$VISUAL` / `$EDITOR`) into program + arguments, respecting single and
/// double quotes without spawning a shell.
fn split_command_words(cmd: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = cmd.chars().peekable();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => cur.push(c),
            (None, q @ ('\'' | '"')) => quote = Some(q),
            (None, '\\') => {
                if let Some(next) = chars.next() {
                    cur.push(next);
                }
            }
            (None, c) if c.is_whitespace() => {
                if !cur.is_empty() {
                    words.push(std::mem::take(&mut cur));
                }
            }
            (None, c) => cur.push(c),
        }
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words
}

/// Opens `initial` in `$VISUAL` or `$EDITOR` using a private temp file and returns the edited text (`Ok(None)`
/// when unchanged).
fn edit_in_editor(initial: &str) -> Result<Option<String>, String> {
    let editor = std::env::var("VISUAL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("EDITOR")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .ok_or_else(|| "set $VISUAL or $EDITOR to edit prompts in an external editor".to_owned())?;
    edit_with_command(&editor, initial)
}

fn edit_with_command(editor_cmd: &str, initial: &str) -> Result<Option<String>, String> {
    use std::io::Write;
    let words = split_command_words(editor_cmd);
    let Some((program, args)) = words.split_first() else {
        return Err("set $VISUAL or $EDITOR to edit prompts in an external editor".into());
    };
    let mut tmp = tempfile::Builder::new()
        .prefix("smith-prompt-")
        .suffix(".md")
        .tempfile()
        .map_err(|e| format!("couldn't create temp file: {e}"))?;
    tmp.write_all(initial.as_bytes())
        .and_then(|()| tmp.flush())
        .map_err(|e| format!("couldn't write temp file: {e}"))?;
    let path = tmp.into_temp_path();
    let status = std::process::Command::new(program)
        .args(args)
        .arg(&path)
        .status()
        .map_err(|e| format!("couldn't start {program}: {e}"))?;
    if !status.success() {
        return Err(format!("{program} exited with {status}"));
    }
    let mut edited =
        std::fs::read_to_string(&path).map_err(|e| format!("couldn't read edited prompt: {e}"))?;
    // Most editors append a trailing newline; strip one if the original prompt didn't end with one.
    if !initial.ends_with('\n') {
        if edited.ends_with("\r\n") {
            edited.truncate(edited.len() - 2);
        } else if edited.ends_with('\n') {
            edited.pop();
        }
    }
    if edited == initial {
        Ok(None)
    } else {
        Ok(Some(edited))
    }
}

fn restore_terminal_modes() {
    pop_kitty_keyboard();
    let _ = crossterm::execute!(
        io::stdout(),
        DisableFocusChange,
        DisableMouseCapture,
        DisableBracketedPaste
    );
    let _ = ratatui::try_restore();
}

impl Tui {
    pub fn start() -> io::Result<Self> {
        static PANIC_HOOK: std::sync::Once = std::sync::Once::new();
        PANIC_HOOK.call_once(|| {
            let prev = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                restore_terminal_modes();
                prev(info);
            }));
        });
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()?;
        let terminal = ratatui::try_init()?;
        // The mouse is captured for wheel scrolling; selecting text then takes Option-drag (iTerm2), Fn-drag
        // (Terminal.app) or Shift-drag (most others).
        // Focus reports tell notifications whether the terminal is in front.
        enter_terminal_modes();
        Ok(Self {
            runtime,
            terminal,
            events: Some(EventStream::new()),
            notifications: smith_config::NotificationsConfig::default(),
            history_path: None,
            appearance: Appearance::from_env(),
        })
    }

    /// When and how the chat tells you a prompt finished or an approval is waiting.
    pub fn set_notifications(&mut self, config: smith_config::NotificationsConfig) {
        self.notifications = config;
    }

    /// File where prompt history is loaded from and appended to across sessions.
    pub fn set_history_path(&mut self, path: Option<std::path::PathBuf>) {
        self.history_path = path;
    }

    /// Runs `future` on the TUI's runtime (setup work between screens).
    pub fn block_on<F: std::future::Future>(&self, future: F) -> F::Output {
        self.runtime.block_on(future)
    }

    /// Shows `text` alone on screen, for work that takes a moment.
    pub fn message(&mut self, text: &str) -> io::Result<()> {
        let appearance = self.appearance;
        self.terminal
            .draw(|frame| ui::draw_message(frame, text, appearance))?;
        Ok(())
    }

    /// A full-screen choice. `None`: the user cancelled.
    pub fn pick(&mut self, picker: Picker) -> io::Result<Option<(usize, bool)>> {
        let Self {
            runtime,
            terminal,
            events,
            appearance,
            ..
        } = self;
        let stream = events.get_or_insert_with(EventStream::new);
        runtime.block_on(pick_on_with(terminal, stream, picker, *appearance))
    }

    /// A full-screen input for a secret, such as an API key. `None`: the user went back.
    pub fn ask_secret(&mut self, input: SecretInput) -> io::Result<Option<String>> {
        let Self {
            runtime,
            terminal,
            events,
            appearance,
            ..
        } = self;
        let stream = events.get_or_insert_with(EventStream::new);
        runtime.block_on(ask_secret_on_with(terminal, stream, input, *appearance))
    }

    /// The chat, until the user quits.
    pub fn run(
        mut self,
        session: Session,
        approvals: Approvals,
        models: Option<Arc<dyn Host>>,
        status: Status,
        notices: Vec<String>,
        resume: Option<String>,
    ) -> io::Result<()> {
        let mut app = App::new(status);
        app.appearance = self.appearance;
        app.resume = resume;
        app.history_path = self.history_path.clone();
        if let Some(path) = &self.history_path {
            app.load_history(history::load(path));
        }
        for notice in notices {
            app.entries.push(Entry::Notice(notice));
        }
        app.entries.push(Entry::Notice(
            "Type a prompt and press Enter. /model switches models; /help lists the keys and commands.".into(),
        ));
        app.notifier = Some(notify::Notifier::to_terminal(self.notifications));
        app.clipboard = Some(Clipboard::to_terminal());
        let Self {
            runtime,
            terminal,
            events,
            ..
        } = &mut self;
        let mut live = LiveInput { events };
        let app = runtime.block_on(run_app_inner(
            terminal, &mut live, session, approvals, models, app, true,
        ))?;
        drop(self);
        let mut summary = format!("smith: session ended · {} tokens", app.status.tokens);
        if let Some(cost) = app.status.cost_usd {
            summary.push_str(&format!(" · ${cost:.4}"));
        }
        eprintln!("{summary}");
        Ok(())
    }
}

/// Wraps `&mut Option<EventStream>` so external editors (`$EDITOR`) can drop the crossterm reader cleanly before
/// taking over stdin, then recreate it when returning to the TUI.
struct LiveInput<'a> {
    events: &'a mut Option<EventStream>,
}

impl LiveInput<'_> {
    fn suspend(&mut self) {
        *self.events = None;
    }

    fn resume(&mut self) {
        *self.events = Some(EventStream::new());
    }
}

impl Stream for LiveInput<'_> {
    type Item = io::Result<Event>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        let stream = self.events.get_or_insert_with(EventStream::new);
        std::pin::Pin::new(stream).poll_next(cx)
    }
}

trait InputStream: Stream<Item = io::Result<Event>> + Unpin {
    fn suspend(&mut self) {}
    fn resume(&mut self) {}
}

impl InputStream for LiveInput<'_> {
    fn suspend(&mut self) {
        LiveInput::suspend(self);
    }
    fn resume(&mut self) {
        LiveInput::resume(self);
    }
}

struct PlainInput<S>(S);

impl<S: Stream<Item = io::Result<Event>> + Unpin> Stream for PlainInput<S> {
    type Item = io::Result<Event>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        std::pin::Pin::new(&mut self.0).poll_next(cx)
    }
}

impl<S: Stream<Item = io::Result<Event>> + Unpin> InputStream for PlainInput<S> {}

impl Drop for Tui {
    fn drop(&mut self) {
        restore_terminal_modes();
    }
}

/// [`Tui::pick`] on any backend and input stream.
pub async fn pick_on<B>(
    terminal: &mut Terminal<B>,
    input: impl Stream<Item = io::Result<Event>> + Unpin,
    picker: Picker,
) -> io::Result<Option<(usize, bool)>>
where
    B: Backend,
    B::Error: std::error::Error + Send + Sync + 'static,
{
    pick_on_with(terminal, input, picker, Appearance::default()).await
}

async fn pick_on_with<B>(
    terminal: &mut Terminal<B>,
    mut input: impl Stream<Item = io::Result<Event>> + Unpin,
    mut picker: Picker,
    appearance: Appearance,
) -> io::Result<Option<(usize, bool)>>
where
    B: Backend,
    B::Error: std::error::Error + Send + Sync + 'static,
{
    loop {
        terminal
            .draw(|frame| ui::draw_picker(frame, frame.area(), &picker, appearance))
            .map_err(io::Error::other)?;
        match input.next().await {
            Some(Ok(Event::Key(key))) => match picker.handle_key(key) {
                // This picker doesn't offer the delete key, so Delete never comes back.
                Picked::Open | Picked::Delete { .. } => {}
                Picked::Chosen { index, save } => return Ok(Some((index, save))),
                Picked::Cancelled => return Ok(None),
            },
            Some(Ok(_)) => {}
            Some(Err(e)) => return Err(e),
            None => return Ok(None),
        }
    }
}

/// [`Tui::ask_secret`] on any backend and input stream.
pub async fn ask_secret_on<B>(
    terminal: &mut Terminal<B>,
    input: impl Stream<Item = io::Result<Event>> + Unpin,
    secret: SecretInput,
) -> io::Result<Option<String>>
where
    B: Backend,
    B::Error: std::error::Error + Send + Sync + 'static,
{
    ask_secret_on_with(terminal, input, secret, Appearance::default()).await
}

async fn ask_secret_on_with<B>(
    terminal: &mut Terminal<B>,
    mut input: impl Stream<Item = io::Result<Event>> + Unpin,
    mut secret: SecretInput,
    appearance: Appearance,
) -> io::Result<Option<String>>
where
    B: Backend,
    B::Error: std::error::Error + Send + Sync + 'static,
{
    loop {
        terminal
            .draw(|frame| ui::draw_secret(frame, frame.area(), &secret, appearance))
            .map_err(io::Error::other)?;
        match input.next().await {
            Some(Ok(Event::Key(key))) => match secret.handle_key(key) {
                Typed::Open => {}
                Typed::Done(value) => return Ok(Some(value)),
                Typed::Cancelled => return Ok(None),
            },
            Some(Ok(Event::Paste(text))) => secret.paste(&text),
            Some(Ok(_)) => {}
            Some(Err(e)) => return Err(e),
            None => return Ok(None),
        }
    }
}

/// The event loop, on any backend and input stream (tests use a test backend and a list of keys). Returns when
/// the user quits, or when `input` ends and no prompt is running.
/// One chat: its screen state, the task that owns its session, and its approvals.
struct Chat {
    id: u32,
    name: String,
    app: App,
    jobs: mpsc::UnboundedSender<Job>,
    worker: tokio::task::JoinHandle<()>,
    asks: VecDeque<Ask>,
    always: Remembered,
    cancel: Option<CancellationToken>,
    /// Jobs other than prompts not yet done (undo, model switches): `input` ending waits for them too.
    waiting: usize,
    /// The approvals and name of the chat this one is opening, until its session arrives.
    forking: Option<Forking>,
    /// Its worktree is gone: the loop closes it.
    closing: bool,
    /// Since when its current prompt runs, for notifications.
    busy_since: Option<std::time::Instant>,
    /// Its host, asked about the model's server for the side panel while prompts run.
    host: Option<Arc<dyn Host>>,
    /// Its session's settings as of the last job, to open new chats from while a prompt runs.
    template: Arc<std::sync::Mutex<SessionTemplate>>,
}

/// Merged reports and approval requests of all chats, tagged with the chat's id.
struct Inbox {
    reports: mpsc::UnboundedSender<(u32, Report)>,
    asks: mpsc::UnboundedSender<(u32, Ask)>,
}

impl Chat {
    fn start(
        id: u32,
        name: String,
        app: App,
        session: Session,
        approvals: Approvals,
        host: Option<Arc<dyn Host>>,
        inbox: &Inbox,
    ) -> Self {
        let (jobs, job_rx) = mpsc::unbounded_channel();
        let (report_tx, mut report_rx) = mpsc::unbounded_channel();
        let template = Arc::new(std::sync::Mutex::new(session.template()));
        let worker = tokio::spawn(worker(
            session,
            host.clone(),
            template.clone(),
            job_rx,
            report_tx,
        ));
        let reports = inbox.reports.clone();
        tokio::spawn(async move {
            while let Some(report) = report_rx.recv().await {
                if reports.send((id, report)).is_err() {
                    break;
                }
            }
        });
        let Approvals {
            asks: mut ask_rx,
            always,
        } = approvals;
        let asks = inbox.asks.clone();
        tokio::spawn(async move {
            while let Some(ask) = ask_rx.recv().await {
                if let Err(mpsc::error::SendError((_, ask))) = asks.send((id, ask)) {
                    let _ = ask.reply.send(ApprovalOutcome::Deny(None));
                }
            }
        });
        Self {
            id,
            name,
            app,
            jobs,
            worker,
            asks: VecDeque::new(),
            always,
            cancel: None,
            waiting: 0,
            forking: None,
            closing: false,
            busy_since: None,
            host,
            template,
        }
    }

    fn send(&mut self, job: Job) {
        match &job {
            Job::Prompt(_, token)
            | Job::SetModeAndSend { cancel: token, .. }
            | Job::Shell(_, token)
            | Job::Goal(_, token)
            | Job::Compact(_, token)
            | Job::Reload(_, token) => {
                self.cancel = Some(token.clone());
            }
            _ => self.waiting += 1,
        }
        let _ = self.jobs.send(job);
    }

    fn prompt(&mut self, prompt: String) {
        self.send(Job::Prompt(prompt, CancellationToken::new()));
    }

    fn tab(&self) -> app::Tab {
        app::Tab {
            name: self.name.clone(),
            busy: self.app.busy,
            asking: !self.asks.is_empty(),
            model: self.app.status.model.clone(),
        }
    }

    fn conversation(&self) -> Option<String> {
        self.host.as_ref().and_then(|h| h.conversation())
    }

    fn deny_all(&mut self) {
        for ask in self.asks.drain(..) {
            let _ = ask.reply.send(ApprovalOutcome::Deny(None));
        }
        self.app.pending = None;
    }

    /// Stops the chat: cancels its prompt and lets its task wind down.
    fn stop(mut self) -> tokio::task::JoinHandle<()> {
        if let Some(token) = &self.cancel {
            token.cancel();
        }
        self.deny_all();
        self.worker
    }
}

/// What a key or command asks of the chat list rather than of one chat.
enum Control {
    Stay,
    Quit,
    New(Option<String>),
    /// A new chat in a new git worktree.
    NewWorktree(Option<String>),
    Select(usize),
    Next(bool),
    Close,
    TogglePanel,
    ResizePanel(app::PanelResize),
    Copy {
        text: String,
        label: String,
    },
    OpenEditor,
    /// Continue this saved conversation in this chat (`/resume`).
    Resume(String),
    /// Open this saved conversation in a new chat (the panel).
    OpenSaved(String),
}

/// A new chat on `chat`'s workspace, from its settings rather than its session (which may be busy with a
/// prompt).
fn open_chat(
    chat: &mut Chat,
    name: Option<String>,
    inbox: &Inbox,
    next_id: &mut u32,
) -> Option<Chat> {
    let template = chat
        .template
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    if chat.forking.is_some() {
        chat.app
            .toast(ToastKind::Info, "still opening the last chat");
        return None;
    }
    let (approver, approvals) = crate::approvals();
    // A mode change queued behind a running prompt isn't in the settings yet.
    let sync_mode = chat.app.busy || chat.waiting > 0;
    chat.forking = Some(Forking {
        approvals,
        name,
        sync_mode,
    });
    let forked = template
        .session(approver)
        .map(|session| {
            Box::new(NewChat {
                session,
                host: chat.host.as_ref().and_then(|h| h.fork()),
                name: None,
                notices: Vec::new(),
            })
        })
        .map_err(|e| format!("can't open another chat: {e}"));
    on_report(chat, Report::Forked(forked), inbox, next_id)
}

/// Starts opening a chat in a new git worktree; it arrives as a [`Report::Forked`] to `chat`.
fn open_worktree_chat(chat: &mut Chat, name: Option<String>, inbox: &Inbox) {
    let Some(host) = chat.host.clone() else {
        chat.app
            .entries
            .push(Entry::Error("worktrees aren't available here".into()));
        return;
    };
    if chat.forking.is_some() {
        chat.app
            .toast(ToastKind::Info, "still opening the last chat");
        return;
    }
    let (approver, approvals) = crate::approvals();
    chat.forking = Some(Forking {
        approvals,
        name: None,
        sync_mode: true,
    });
    chat.app.entries.push(Entry::Notice(
        "making a git worktree for the new chat…".into(),
    ));
    let opening = host.worktree_chat(name, approver);
    let (reports, id) = (inbox.reports.clone(), chat.id);
    tokio::spawn(async move {
        let _ = reports.send((id, Report::Forked(opening.await)));
    });
}

/// Shows chat `open`, which already has the conversation asked for: a conversation is open in one chat at most,
/// or two would save over each other.
fn switch_to_open(chats: &mut [Chat], active: &mut usize, open: usize) {
    *active = open;
    chats[open]
        .app
        .toast(ToastKind::Info, "that conversation is open in this chat");
}

/// Runs one chat's action.
fn dispatch(chat: &mut Chat, action: app::Action) -> Control {
    match action {
        app::Action::None => {}
        app::Action::Submit(prompt) => chat.prompt(prompt),
        app::Action::Goal(goal) => chat.send(Job::Goal(goal, CancellationToken::new())),
        app::Action::Compact(focus) => chat.send(Job::Compact(focus, CancellationToken::new())),
        app::Action::Reload(tokens) => chat.send(Job::Reload(tokens, CancellationToken::new())),
        app::Action::Cancel => {
            if let Some(token) = &chat.cancel {
                token.cancel();
            }
        }
        app::Action::Undo => chat.send(Job::Undo),
        app::Action::Clear => chat.send(Job::Clear),
        app::Action::Answer {
            allow,
            always,
            feedback,
        } => {
            answer(&mut chat.asks, &chat.always, allow, always, feedback);
            show_next(&mut chat.app, &mut chat.asks, &chat.always);
        }
        app::Action::Models => {
            chat.app.toast(ToastKind::Info, "looking for models…");
            chat.send(Job::ListModels);
        }
        app::Action::SwitchModel { id, save } => chat.send(Job::SwitchModel { id, save }),
        app::Action::SetMode(mode, previous) => chat.send(Job::SetMode { mode, previous }),
        app::Action::SetModeAndSend(mode, previous, prompt) => {
            chat.send(Job::SetModeAndSend {
                mode,
                previous,
                prompt,
                cancel: CancellationToken::new(),
            });
        }
        app::Action::Sessions => chat.send(Job::Sessions),
        app::Action::RewindPoints => chat.send(Job::RewindPoints),
        app::Action::SetEffort(effort) => chat.send(Job::SetEffort(effort)),
        app::Action::Rewind {
            index,
            conversation,
            files,
        } => chat.send(Job::Rewind {
            index,
            conversation,
            files,
        }),
        app::Action::Resume(id) => return Control::Resume(id),
        app::Action::DeleteSession(id) => chat.send(Job::DeleteSession(id)),
        app::Action::Diff => chat.send(Job::Diff),
        app::Action::Shell(command) => chat.send(Job::Shell(command, CancellationToken::new())),
        app::Action::ListFiles => chat.send(Job::ListFiles),
        app::Action::NewChat(name) => return Control::New(name),
        app::Action::NewWorktreeChat(name) => return Control::NewWorktree(name),
        app::Action::Worktree(command) => chat.send(Job::Worktree(command)),
        app::Action::SelectChat(i) => return Control::Select(i),
        app::Action::TogglePanel => return Control::TogglePanel,
        app::Action::ResizePanel(resize) => return Control::ResizePanel(resize),
        app::Action::Copy { text, label } => return Control::Copy { text, label },
        app::Action::OpenEditor => return Control::OpenEditor,
        app::Action::NextChat(forward) => return Control::Next(forward),
        app::Action::CloseChat => return Control::Close,
        app::Action::Quit => return Control::Quit,
    }
    Control::Stay
}

/// Applies a report to its chat; may start a new chat (returned).
fn on_report(chat: &mut Chat, report: Report, inbox: &Inbox, next_id: &mut u32) -> Option<Chat> {
    let app = &mut chat.app;
    match report {
        Report::Event(event) => app.on_event(event),
        Report::Finished(result) => {
            app.finished(result);
            chat.cancel = None;
            chat.asks.clear();
            if let Some(next) = chat.app.next_queued() {
                chat.prompt(next);
            }
        }
        Report::Files(files) => {
            app.files = Some(files);
            app.update_completion();
        }
        Report::ShellDone => {
            app.set_busy(false);
            chat.cancel = None;
            if let Some(next) = chat.app.next_queued() {
                chat.prompt(next);
            }
        }
        Report::Note(text) => app.entries.push(Entry::Notice(text)),
        Report::Failed(text) => app.entries.push(Entry::Error(text)),
        Report::Models(list) => {
            app.dismiss_toast("looking for models…");
            app.open_models(list);
        }
        Report::Model(id, effort, window) => app.switched_model(id, effort, window),
        Report::Effort(effort) => {
            app.status.effort = effort;
            app.toast(
                ToastKind::Info,
                match effort {
                    Some(e) => format!(
                        "effort: {} for this chat, from the next request",
                        e.as_str()
                    ),
                    None => {
                        "effort: the model's default for this chat, from the next request".into()
                    }
                },
            );
        }
        Report::Mode(mode) => {
            app.toast(ToastKind::Info, format!("{mode} mode: {}", mode.describe()));
        }
        Report::ModeKept(mode) => app.status.mode = mode,
        Report::Show(title, diff, text) => app.show(&title, diff, &text),
        Report::Sessions(list) => app.open_sessions(list, smith_core::unix_now()),
        Report::RewindPoints(points) => app.open_rewind(points),
        Report::Todos(items) => app.todos = items,
        Report::Commands(commands) => app.set_commands(commands),
        Report::Compacted(result) => {
            app.compacted(result);
            chat.cancel = None;
            if let Some(next) = chat.app.next_queued() {
                chat.prompt(next);
            }
        }
        Report::Rewound(Ok((entries, files, rewound))) => app.rewound(entries, files, &rewound),
        Report::Rewound(Err(e)) => app.entries.push(Entry::Error(format!("can't rewind: {e}"))),
        Report::Resumed(entries, note) => {
            app.entries = entries;
            app.reset_transcript_state();
            app.entries.push(Entry::Notice(note));
            app.scroll = 0;
        }
        Report::Forked(result) => {
            let forking = chat.forking.take();
            match (result, forking) {
                (Ok(forked), Some(forking)) => {
                    let NewChat {
                        session,
                        host,
                        name: given,
                        notices,
                    } = *forked;
                    let Forking {
                        approvals,
                        name,
                        sync_mode,
                    } = forking;
                    let id = *next_id;
                    *next_id += 1;
                    let mut new_app = App::new(app::Status {
                        tokens: 0,
                        cost_usd: None,
                        context: None,
                        speed: None,
                        ..app.status.clone()
                    });
                    new_app.appearance = app.appearance;
                    if notices.is_empty() {
                        new_app.entries.push(Entry::Notice(
                            "a new chat on the same workspace; only one chat changes files or runs commands at a time"
                                .into(),
                        ));
                    } else {
                        new_app.status.root = session.workspace().root().display().to_string();
                        new_app
                            .entries
                            .extend(notices.into_iter().map(Entry::Notice));
                    }
                    let mode = app.status.mode;
                    let name = chat_name(id, name.or(given));
                    let mut new = Chat::start(id, name, new_app, session, approvals, host, inbox);
                    if sync_mode && new.host.is_some() {
                        new.send(Job::SetMode {
                            mode,
                            previous: mode,
                        });
                    }
                    return Some(new);
                }
                (Err(e), _) => app.entries.push(Entry::Error(e)),
                (Ok(_), None) => {}
            }
        }
        Report::Reloaded(result) => {
            chat.app.reloaded(result);
            chat.cancel = None;
            if let Some(next) = chat.app.next_queued() {
                chat.prompt(next);
            }
        }
        Report::JobDone => chat.waiting = chat.waiting.saturating_sub(1),
        Report::Close => chat.closing = true,
    }
    None
}

fn chat_name(id: u32, name: Option<String>) -> String {
    name.unwrap_or_else(|| format!("chat {}", id + 1))
}

/// Runs the UI until the user quits or `input` ends (and the chats' work is done). Returns the active chat's
/// app (its `tabs` list every chat).
pub async fn run_app<B>(
    terminal: &mut Terminal<B>,
    input: impl Stream<Item = io::Result<Event>> + Unpin,
    session: Session,
    approvals: Approvals,
    models: Option<Arc<dyn Host>>,
    app: App,
) -> io::Result<App>
where
    B: Backend,
    B::Error: std::error::Error + Send + Sync + 'static,
{
    let mut input = PlainInput(input);
    run_app_inner(terminal, &mut input, session, approvals, models, app, false).await
}

async fn run_app_inner<B, S>(
    terminal: &mut Terminal<B>,
    input: &mut S,
    session: Session,
    approvals: Approvals,
    models: Option<Arc<dyn Host>>,
    mut app: App,
    live_terminal: bool,
) -> io::Result<App>
where
    B: Backend,
    B::Error: std::error::Error + Send + Sync + 'static,
    S: InputStream,
{
    let (report_tx, mut reports) = mpsc::unbounded_channel();
    let (ask_tx, mut asks) = mpsc::unbounded_channel();
    let inbox = Inbox {
        reports: report_tx,
        asks: ask_tx,
    };
    let resume = app.resume.take();
    let mut notifier = app.notifier.take();
    let clipboard = app.clipboard.take();
    let history_path = app.history_path.take();
    let mut chats = vec![Chat::start(
        0,
        chat_name(0, None),
        app,
        session,
        approvals,
        models,
        &inbox,
    )];
    let mut next_id = 1u32;
    let mut active = 0usize;
    if let Some(id) = resume {
        chats[0].send(Job::Resume(id));
    }
    let mut input_open = true;
    let mut stopped = Vec::new();
    let mut panel = panel::Panel::default();
    let mut sampler: Option<Arc<std::sync::Mutex<panel::Sampler>>> = None;
    let asking_server = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let server_every = chats[0].host.as_ref().and_then(|h| h.server_check_every());
    let mut server_tick = tokio::time::interval(server_every.unwrap_or(PANEL_REFRESH));
    server_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let (panel_tx, mut panel_updates) = mpsc::unbounded_channel();
    let mut tick = tokio::time::interval(PANEL_REFRESH);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut busy_tick = tokio::time::interval(BUSY_TICK);
    busy_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        let now = std::time::Instant::now();
        for chat in &mut chats {
            if chat.app.busy {
                let started = *chat.busy_since.get_or_insert(now);
                chat.app.busy_since.get_or_insert(started);
            } else {
                chat.app.busy_since = None;
            }
        }
        let tabs: Vec<app::Tab> = chats.iter().map(Chat::tab).collect();
        if panel.shown {
            panel.open = chats.iter().filter_map(Chat::conversation).collect();
        }
        let shown = &mut chats[active].app;
        shown.prune_toasts(now);
        shown.tabs = tabs;
        shown.active_tab = active;
        terminal
            .draw(|frame| ui::draw(frame, shown, &mut panel))
            .map_err(io::Error::other)?;
        if !input_open
            && chats
                .iter()
                .all(|c| !c.app.busy && c.waiting == 0 && c.forking.is_none())
        {
            break;
        }
        let toast_expiry = chats[active].app.next_toast_expiry();
        let control = tokio::select! {
            event = input.next(), if input_open => match event {
                Some(Ok(Event::Key(key))) => {
                    // On narrow windows where the panel floats as a drawer, Esc closes the drawer first.
                    let size = terminal.size().map_err(io::Error::other)?;
                    let screen = ratatui::layout::Rect::new(0, 0, size.width, size.height);
                    let drawer_open = ui::panel_area(screen, &panel).is_some_and(|(_, is_drawer)| is_drawer);
                    let app_ref = &chats[active].app;
                    let has_modal = app_ref.viewer.is_some()
                        || app_ref.pending.is_some()
                        || app_ref.picker.is_some();
                    if drawer_open
                        && !has_modal
                        && key.kind != crossterm::event::KeyEventKind::Release
                        && key.code == crossterm::event::KeyCode::Esc
                    {
                        panel.shown = false;
                        Control::Stay
                    } else {
                        let mut action = chats[active].app.handle_key(key);
                        // Persist submitted prompts and shell commands to disk in the background.
                        if let Some(path) = &history_path {
                            let to_save = match &action {
                                app::Action::Submit(p) => Some(p.clone()),
                                app::Action::Shell(cmd) => Some(format!("!{cmd}")),
                                app::Action::Goal(g) => Some(format!("/goal {}", g.text)),
                                _ => None,
                            };
                            if let Some(text) = to_save {
                                let path = path.clone();
                                tokio::task::spawn_blocking(move || {
                                    let _ = history::append(&path, &text);
                                });
                            }
                        }
                        // Reloading the model cuts off a prompt another chat is running on it.
                        if matches!(action, app::Action::Reload(_)) {
                            let model = chats[active].app.status.model.clone();
                            let other_busy = chats.iter().enumerate().any(|(i, c)| {
                                i != active && c.app.status.model == model && (c.app.busy || c.waiting > 0)
                            });
                            if other_busy {
                                chats[active].app.set_busy(false);
                                chats[active].app.toast(
                                    ToastKind::Warn,
                                    "another chat is running a prompt on this model; reload when it's done",
                                );
                                action = app::Action::None;
                            }
                        }
                        let chat = &mut chats[active];
                        // The `/` popup opened: read the custom commands again (a running prompt's end does it).
                        if std::mem::take(&mut chat.app.wants_commands) && !chat.app.busy {
                            chat.send(Job::Commands);
                        }
                        dispatch(chat, action)
                    }
                }
                Some(Ok(Event::FocusGained | Event::FocusLost)) => {
                    let focused = matches!(event, Some(Ok(Event::FocusGained)));
                    if let Some(notifier) = &mut notifier {
                        notifier.focused = Some(focused);
                    }
                    Control::Stay
                }
                Some(Ok(Event::Paste(text))) => {
                    chats[active].app.paste(&text);
                    Control::Stay
                }
                Some(Ok(Event::Mouse(mouse))) => {
                    let size = terminal.size().map_err(io::Error::other)?;
                    let screen = ratatui::layout::Rect::new(0, 0, size.width, size.height);
                    let panel_rect = ui::panel_area(screen, &panel);
                    let in_panel = panel_rect.is_some_and(|(r, _)| {
                        mouse.column >= r.x
                            && mouse.column < r.right()
                            && mouse.row >= r.y
                            && mouse.row < r.bottom()
                    });
                    match mouse.kind {
                        MouseEventKind::ScrollUp => {
                            let has_modal = chats[active].app.pending.is_some()
                                || chats[active].app.picker.is_some()
                                || chats[active].app.viewer.is_some();
                            if !has_modal && in_panel {
                                panel.scroll_lines(WHEEL_LINES);
                            } else {
                                chats[active].app.scroll_lines(WHEEL_LINES);
                            }
                            Control::Stay
                        }
                        MouseEventKind::ScrollDown => {
                            let has_modal = chats[active].app.pending.is_some()
                                || chats[active].app.picker.is_some()
                                || chats[active].app.viewer.is_some();
                            if !has_modal && in_panel {
                                panel.scroll_lines(-WHEEL_LINES);
                            } else {
                                chats[active].app.scroll_lines(-WHEEL_LINES);
                            }
                            Control::Stay
                        }
                        MouseEventKind::Drag(MouseButton::Left) if panel.dragging => {
                            panel.set_width(size.width.saturating_sub(mouse.column), size.width);
                            Control::Stay
                        }
                        MouseEventKind::Up(MouseButton::Left) if panel.dragging => {
                            panel.dragging = false;
                            Control::Stay
                        }
                        MouseEventKind::Down(MouseButton::Left) => {
                            let has_modal = chats[active].app.pending.is_some()
                                || chats[active].app.picker.is_some()
                                || chats[active].app.viewer.is_some();
                            if chats[active].app.viewer.is_none()
                                && chats[active].app.pending.is_some()
                            {
                                let action =
                                    chats[active].app.click_approval(mouse.column, mouse.row);
                                dispatch(&mut chats[active], action)
                            } else if has_modal {
                                Control::Stay
                            } else if let Some((side, false)) = panel_rect
                                && mouse.column == side.x
                                && mouse.row >= side.y
                            {
                                // Left border of the docked side panel: begin drag-resize.
                                panel.dragging = true;
                                Control::Stay
                            } else {
                                let tab = (mouse.row == 0)
                                    .then(|| {
                                        ui::tab_at(
                                            &chats[active].app.tabs,
                                            chats[active].app.active_tab,
                                            size.width,
                                            mouse.column,
                                        )
                                    })
                                    .flatten();
                                let row = panel_rect.and_then(|(side, drawer)| {
                                    panel::target_at(
                                        side,
                                        drawer,
                                        &chats[active].app,
                                        &panel,
                                        mouse.column,
                                        mouse.row,
                                    )
                                });
                                let drawer_open = panel_rect.is_some_and(|(_, d)| d);
                                match (tab, row) {
                                    (Some(ui::TabHit::Chat(i)), _) => Control::Select(i),
                                    (None, Some(panel::Target::Chat(i))) => {
                                        if drawer_open {
                                            panel.shown = false;
                                        }
                                        Control::Select(i)
                                    }
                                    (Some(ui::TabHit::Prev), _) => Control::Next(false),
                                    (Some(ui::TabHit::Next), _) => Control::Next(true),
                                    (Some(ui::TabHit::New), _) => Control::New(None),
                                    (Some(ui::TabHit::Close), _) => {
                                        // Closing a working chat stops its prompt, so ask first.
                                        if chats[active].app.busy {
                                            chats[active].app.ask_close();
                                            Control::Stay
                                        } else {
                                            Control::Close
                                        }
                                    }
                                    (None, Some(panel::Target::Saved(id))) => {
                                        if drawer_open {
                                            panel.shown = false;
                                        }
                                        Control::OpenSaved(id)
                                    }
                                    (None, None) => {
                                        if drawer_open && !in_panel && mouse.row > 0 {
                                            panel.shown = false;
                                        } else if !in_panel {
                                            chats[active]
                                                .app
                                                .click_transcript(mouse.column, mouse.row);
                                        }
                                        Control::Stay
                                    }
                                }
                            }
                        }
                        _ => Control::Stay,
                    }
                }
                Some(Ok(_)) => Control::Stay,
                Some(Err(e)) => return Err(e),
                None => {
                    input_open = false;
                    chats.iter_mut().for_each(Chat::deny_all);
                    Control::Stay
                }
            },
            Some((id, report)) = reports.recv() => {
                if matches!(report, Report::Finished(_))
                    && let Some(chat) = chats.iter().find(|c| c.id == id)
                {
                    check_server(chat.host.clone(), &chat.app.status.model, &asking_server, &panel_tx);
                }
                // A prompt's end saves its conversation; a resume changes which one a chat has.
                if matches!(report, Report::Finished(_) | Report::Resumed(..)) {
                    panel.recent_stale = true;
                }
                if let Report::Finished(result) = &report
                    && let Some(chat) = chats.iter_mut().find(|c| c.id == id)
                {
                    let ran = chat.busy_since.take().map_or_else(Default::default, |t| t.elapsed());
                    if let Some(notifier) = &notifier {
                        let outcome = match result {
                            Ok(r) if r.stop == smith_core::StopReason::EndTurn => "done".to_owned(),
                            Ok(r) => format!("stopped: {}", r.stop),
                            Err(e) => format!("failed: {e}"),
                        };
                        notifier.notify(&format!("smith · {}: {outcome}", chat.name), ran);
                    }
                }
                if let Some(i) = chats.iter().position(|c| c.id == id)
                    && let Some(new) = on_report(&mut chats[i], report, &inbox, &mut next_id)
                {
                    chats.push(new);
                    active = chats.len() - 1;
                }
                if let Some(i) = chats.iter().position(|c| c.closing) {
                    if chats.len() > 1 {
                        let closed = chats.remove(i);
                        let said = closed.app.entries.last().cloned();
                        stopped.push(closed.stop());
                        active = if active > i {
                            active - 1
                        } else {
                            active.min(chats.len() - 1)
                        };
                        chats[active].app.entries.extend(said);
                        panel.recent_stale = true;
                    } else {
                        chats[i].closing = false;
                        chats[i].app.entries.push(Entry::Notice(
                            "this chat's workspace is gone; /quit exits".into(),
                        ));
                    }
                }
                Control::Stay
            }
            _ = busy_tick.tick(), if chats[active].app.busy => Control::Stay,
            _ = async {
                if let Some(deadline) = toast_expiry {
                    tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await;
                }
            }, if toast_expiry.is_some() => Control::Stay,
            _ = server_tick.tick(), if server_every.is_some() && !panel.shown => {
                let chat = &chats[active];
                check_server(chat.host.clone(), &chat.app.status.model, &asking_server, &panel_tx);
                Control::Stay
            }
            _ = tick.tick(), if panel.shown => {
                let sampler = sampler.get_or_insert_with(Default::default).clone();
                let chat = &chats[active];
                refresh_panel(&sampler, chat.host.clone(), &chat.app.status.model, &asking_server, &panel_tx);
                if std::mem::take(&mut panel.recent_stale)
                    && let Some(host) = chat.host.clone()
                {
                    let tx = panel_tx.clone();
                    tokio::task::spawn_blocking(move || {
                        let _ = tx.send(PanelUpdate::Recent(host.saved_sessions()));
                    });
                }
                Control::Stay
            }
            Some(update) = panel_updates.recv() => {
                match update {
                    PanelUpdate::Machine(machine) => panel.record(machine),
                    PanelUpdate::Recent(list) => panel.recent = list,
                    PanelUpdate::Server(model, server) => {
                        for chat in chats.iter_mut().filter(|c| c.app.status.model == model) {
                            chat.app.server = server_state(&model, server.as_ref());
                        }
                        panel.server_for = model;
                        panel.server = server;
                    }
                }
                Control::Stay
            }
            Some((id, ask)) = asks.recv() => {
                match chats.iter_mut().find(|c| c.id == id) {
                    Some(chat) if input_open => {
                        if let Some(notifier) = &notifier {
                            let ran = chat.busy_since.map_or_else(Default::default, |t| t.elapsed());
                            notifier.notify(
                                &format!("smith · {}: approve? {}", chat.name, ask.request.title),
                                ran,
                            );
                        }
                        chat.asks.push_back(ask);
                        show_next(&mut chat.app, &mut chat.asks, &chat.always);
                    }
                    _ => {
                        let _ = ask.reply.send(ApprovalOutcome::Deny(None));
                    }
                }
                Control::Stay
            }
        };
        match control {
            Control::Stay => {}
            Control::Quit => break,
            Control::NewWorktree(name) => open_worktree_chat(&mut chats[active], name, &inbox),
            Control::New(name) => {
                if let Some(mut new) = open_chat(&mut chats[active], name, &inbox, &mut next_id) {
                    if let Some(path) = &history_path {
                        new.app.load_history(history::load(path));
                    }
                    chats.push(new);
                    active = chats.len() - 1;
                    panel.recent_stale = true;
                }
            }
            Control::Resume(id) => match chats
                .iter()
                .position(|c| c.conversation().as_deref() == Some(&id))
            {
                Some(open) if open != active => switch_to_open(&mut chats, &mut active, open),
                _ => chats[active].send(Job::Resume(id)),
            },
            Control::OpenSaved(id) => {
                match chats
                    .iter()
                    .position(|c| c.conversation().as_deref() == Some(&id))
                {
                    Some(open) => switch_to_open(&mut chats, &mut active, open),
                    None => {
                        if let Some(mut new) =
                            open_chat(&mut chats[active], None, &inbox, &mut next_id)
                        {
                            new.send(Job::Resume(id));
                            chats.push(new);
                            active = chats.len() - 1;
                        }
                    }
                }
                panel.recent_stale = true;
            }
            Control::TogglePanel => {
                panel.shown = !panel.shown;
                panel.scroll = 0;
                panel.dragging = false;
                panel.recent_stale = panel.shown;
            }
            Control::ResizePanel(resize) => {
                let width = terminal.size().map_err(io::Error::other)?.width;
                if !panel.shown {
                    panel.shown = true;
                    panel.recent_stale = true;
                }
                match resize {
                    app::PanelResize::Delta(delta) => panel.nudge_width(delta, width),
                    app::PanelResize::Set(target) => panel.set_width(target, width),
                }
                chats[active].app.toast(
                    ToastKind::Info,
                    format!("panel width: {} cols", panel.width),
                );
            }
            Control::Copy { text, label } => match &clipboard {
                Some(cb) => {
                    let cb = cb.clone();
                    let res = tokio::task::spawn_blocking(move || cb.copy(&text))
                        .await
                        .unwrap_or_else(|e| Err(format!("clipboard task failed: {e}")));
                    match res {
                        Ok(()) => chats[active].app.toast(ToastKind::Info, label),
                        Err(e) => chats[active].app.toast(ToastKind::Warn, e),
                    }
                }
                None => chats[active]
                    .app
                    .toast(ToastKind::Warn, "clipboard isn't available here"),
            },
            Control::OpenEditor => {
                if !live_terminal {
                    chats[active]
                        .app
                        .toast(ToastKind::Warn, "external editor isn't available here");
                } else {
                    let initial = chats[active].app.input.clone();
                    input.suspend();
                    suspend_for_editor();
                    let result = tokio::task::spawn_blocking(move || edit_in_editor(&initial))
                        .await
                        .unwrap_or_else(|e| Err(format!("editor task failed: {e}")));
                    resume_from_editor();
                    let _ = terminal.clear();
                    input.resume();
                    match result {
                        Ok(Some(edited)) => {
                            chats[active].app.set_input(edited);
                            chats[active].app.update_completion();
                        }
                        Ok(None) => {}
                        Err(e) => chats[active].app.toast(ToastKind::Warn, e),
                    }
                }
            }
            Control::Select(i) if i < chats.len() => active = i,
            Control::Select(_) => {}
            Control::Next(forward) => {
                let n = chats.len();
                active = if forward {
                    (active + 1) % n
                } else {
                    (active + n - 1) % n
                };
            }
            Control::Close => {
                if chats.len() == 1 {
                    chats[0]
                        .app
                        .toast(ToastKind::Info, "this is the only chat; /quit exits");
                } else {
                    stopped.push(chats.remove(active).stop());
                    active = active.min(chats.len() - 1);
                    panel.recent_stale = true;
                }
            }
        }
    }
    let mut workers = stopped;
    let mut shown = None;
    for (i, mut chat) in chats.into_iter().enumerate() {
        let app = std::mem::take(&mut chat.app);
        if i == active {
            shown = Some(app);
        }
        workers.push(chat.stop());
    }
    // Let cancelled prompts wind down, so the sessions (and their MCP servers) close cleanly.
    let _ = tokio::time::timeout(Duration::from_secs(3), future::join_all(workers)).await;
    Ok(shown.unwrap_or_default())
}

/// Answers the approval on screen.
fn answer(
    asks: &mut VecDeque<Ask>,
    always: &Remembered,
    allow: bool,
    remember: bool,
    feedback: Option<String>,
) {
    let Some(ask) = asks.pop_front() else {
        return;
    };
    if allow
        && remember
        && let Some(scope) = &ask.request.scope
    {
        always
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(scope.clone());
    }
    let outcome = if allow {
        ApprovalOutcome::Allow
    } else {
        ApprovalOutcome::Deny(feedback)
    };
    let _ = ask.reply.send(outcome);
}

/// Puts the next waiting approval on screen, answering the ones an "always" already covers.
fn show_next(app: &mut App, asks: &mut VecDeque<Ask>, always: &Remembered) {
    while let Some(ask) = asks.front() {
        let covered = ask.request.scope.as_ref().is_some_and(|scope| {
            always
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains(scope)
        });
        if !covered {
            break;
        }
        if let Some(ask) = asks.pop_front() {
            let _ = ask.reply.send(ApprovalOutcome::Allow);
        }
    }
    app.pending = asks
        .front()
        .map(|ask| app::Pending::new(ask.request.clone()));
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn request(scope: Option<&str>) -> ApprovalRequest {
        ApprovalRequest {
            id: "1".into(),
            tool: "exec".into(),
            title: "Run cargo test".into(),
            input: json!({}),
            reason: "commands ask".into(),
            scope: scope.map(str::to_owned),
            preview: None,
            unsandboxed: false,
        }
    }

    #[test]
    fn splits_editor_command_words() {
        assert_eq!(split_command_words("code --wait"), ["code", "--wait"]);
        assert_eq!(
            split_command_words(r#""/Applications/My Editor" -w 'a b'"#),
            ["/Applications/My Editor", "-w", "a b"]
        );
        assert!(split_command_words("   ").is_empty());
    }

    #[tokio::test]
    async fn always_covers_the_scope_for_the_rest_of_the_session() {
        let (approver, mut inbox) = approvals();
        let mut app = App::default();
        let mut asks = VecDeque::new();
        let first = approver.approve(request(Some("cargo test")));
        let second = approver.approve(request(Some("cargo test")));
        let other = approver.approve(request(None));
        for _ in 0..3 {
            asks.push_back(inbox.asks.recv().await.expect("ask"));
        }
        show_next(&mut app, &mut asks, &inbox.always);
        assert!(app.pending.is_some());
        answer(&mut asks, &inbox.always, true, true, None);
        show_next(&mut app, &mut asks, &inbox.always);
        // The second ask had the same scope, so only the unscoped one is left on screen.
        assert_eq!(asks.len(), 1);
        assert!(
            app.pending
                .as_ref()
                .is_some_and(|p| p.request.scope.is_none())
        );
        assert!(first.await && second.await);
        answer(&mut asks, &inbox.always, false, false, None);
        assert!(!other.await);
        // Remembered from now on, without asking.
        assert!(approver.approve(request(Some("cargo test"))).await);
        assert!(inbox.asks.try_recv().is_err());
    }
}

#[cfg(test)]
mod listing_tests {
    use super::listed_paths;

    #[test]
    fn the_mention_popup_offers_folders_with_a_trailing_slash() {
        let tmp = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(tmp.path().join("src/deep")).expect("dirs");
        std::fs::create_dir_all(tmp.path().join("docs")).expect("dirs");
        std::fs::write(tmp.path().join("src/deep/b.rs"), "x").expect("write");
        std::fs::write(tmp.path().join("docs/guide.md"), "x").expect("write");
        std::fs::write(tmp.path().join("my notes.txt"), "x").expect("write");
        let cfg = smith_config::Config {
            approval: smith_config::ApprovalMode::Ask,
            ..smith_config::Config::default()
        };
        let policy = smith_policy::Policy::new(&cfg, None)
            .expect("policy")
            .with_sandbox(true);
        let ws = smith_tools::Workspace::open(tmp.path(), policy.paths().clone()).expect("ws");
        let listed = listed_paths(&ws);
        for want in [
            "src/",
            "src/deep/",
            "src/deep/b.rs",
            "docs/",
            "docs/guide.md",
        ] {
            assert!(listed.iter().any(|p| p == want), "{want} in {listed:?}");
        }
        assert!(
            !listed.iter().any(|p| p.contains("notes")),
            "names with spaces can't be mentioned: {listed:?}"
        );
    }
}
