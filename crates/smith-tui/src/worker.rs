//! Background worker owning a chat's [`Session`] and running queued jobs.

use std::sync::{Arc, PoisonError};

use smith_core::{
    AgentEvent, CancellationToken, Session, SessionInfo, SessionTemplate, TurnReport,
};
use tokio::sync::mpsc;

use crate::mentions::{attach_mentions, attach_resources, listed_paths};
use smith_core::blocking;

use crate::{Choice, Entry, Host, Mode, WorktreeCommand, shell, transcript};

/// Work for the task that owns the session.
#[derive(Debug)]
pub(crate) enum Job {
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
    SetLevel(smith_config::TrustLevel),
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
    /// The context breakdown; whether to list every item.
    Context(bool),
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
    /// What the footer shows for it, when it isn't what the chat it was opened from shows: a chat in another
    /// project has its own model, mode and folder. Its token counts start at zero either way.
    pub status: Option<crate::Status>,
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

/// What a session the agent asked for waits on while it opens.
pub(crate) struct Spawn {
    pub(crate) approvals: crate::Approvals,
    pub(crate) request: smith_core::SpawnRequest,
    pub(crate) reply: tokio::sync::oneshot::Sender<Result<String, String>>,
}

/// A chat being opened from another, until its session arrives.
pub(crate) struct Forking {
    pub(crate) approvals: crate::Approvals,
    pub(crate) name: Option<String>,
    /// Put the new chat in the mode its parent is in once it starts.
    pub(crate) sync_mode: bool,
}

/// What that task reports back.
pub(crate) enum Report {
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
    /// The workspace now has this level, and the chat is in this mode; what to tell the user.
    Level(smith_config::TrustLevel, Mode, String),
    /// Text for the viewer: title, whether it's a diff, the text.
    Show(String, bool, String),
    Sessions(Vec<SessionInfo>),
    /// A conversation was resumed: its transcript, and what to say about it.
    Resumed(Vec<Entry>, String),
    RewindPoints(Vec<smith_core::RewindPoint>),
    Todos(Vec<smith_core::Todo>),
    /// What fills the context window, for `/context`; whether to list every item.
    Context(Box<smith_core::ContextBreakdown>, bool),
    /// The same, sent after every job for the side panel, which shows it without being asked.
    Breakdown(Box<smith_core::ContextBreakdown>),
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
    /// The agent of this chat asks for a session (`spawn_session`); the answer goes back through the sender.
    Spawn(
        smith_core::SpawnRequest,
        tokio::sync::oneshot::Sender<Result<String, String>>,
    ),
    /// The session the agent asked for is opened, or why it isn't.
    Spawned(Result<Box<NewChat>, String>, Spawn),
    /// The chat's worktree is gone: close the chat.
    Close,
    /// A job other than a prompt is done.
    JobDone,
}

pub(crate) async fn worker(
    mut session: Session,
    models: Option<Arc<dyn Host>>,
    template: Arc<std::sync::Mutex<SessionTemplate>>,
    mut jobs: mpsc::UnboundedReceiver<Job>,
    out: mpsc::UnboundedSender<Report>,
) {
    // Saving is reported once, not after every prompt.
    let mut save_failed = false;
    let mut shells = 0u32;
    let _ = out.send(Report::Commands(blocking(|| session.custom_commands())));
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
                handle_set_mode_and_send(
                    &mut session,
                    &models,
                    &mut save_failed,
                    mode,
                    previous,
                    prompt,
                    cancel,
                    &out,
                )
                .await;
            }
            Job::Goal(goal, cancel) => {
                handle_goal(&mut session, &models, &mut save_failed, goal, cancel, &out).await;
            }
            Job::Compact(focus, cancel) => {
                handle_compact(&mut session, &models, &mut save_failed, focus, cancel, &out).await;
            }
            Job::Reload(tokens, cancel) => {
                handle_reload(&mut session, &models, tokens, cancel, &out).await;
            }
            Job::Commands => {}
            Job::Undo => {
                let _ = out.send(blocking(|| undo(&session)));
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
                handle_list_files(&session, &out).await;
            }
            Job::Shell(command, cancel) => {
                handle_shell(&mut session, &mut shells, command, cancel, &out).await;
            }
            Job::RewindPoints => {
                let _ = out.send(Report::RewindPoints(session.rewind_points()));
            }
            Job::Rewind {
                index,
                conversation,
                files,
            } => {
                handle_rewind(&mut session, &models, index, conversation, files, &out);
            }
            Job::Sessions => {
                let list = models
                    .as_ref()
                    .map(|h| blocking(|| h.saved_sessions()))
                    .unwrap_or_default();
                let _ = out.send(Report::Sessions(list));
            }
            Job::DeleteSession(id) => {
                handle_delete_session(&models, &id, &out);
            }
            Job::Resume(id) => {
                handle_resume(&mut session, &models, &id, &out);
            }
            Job::Worktree(command) => {
                handle_worktree(&models, command, &out).await;
            }
            Job::Diff => {
                handle_diff(&session, &models, &out);
            }
            Job::Context(all) => {
                let _ = out.send(Report::Context(Box::new(session.context_breakdown()), all));
            }
            Job::SetMode { mode, previous } => {
                handle_set_mode(&mut session, &models, mode, previous, &out);
            }
            Job::SetLevel(level) => {
                let result = match &models {
                    None => Err("setting a level isn't available here".to_owned()),
                    Some(host) => blocking(|| host.set_level(level, &mut session)),
                };
                let _ = out.send(match result {
                    Ok((mode, told)) => Report::Level(level, mode, told),
                    Err(e) => Report::Failed(format!("can't set the level: {e}")),
                });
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
        // What fills the context window follows the conversation too, for the side panel.
        let _ = out.send(Report::Breakdown(Box::new(session.context_breakdown())));
        // Custom commands are read again after every job, so new and changed files show up.
        let _ = out.send(Report::Commands(blocking(|| session.custom_commands())));
        if !prompt {
            let _ = out.send(Report::JobDone);
        }
    }
}

/// Stopping `/reload` halfway can leave LM Studio without the model, or still loading it.
const RELOAD_CANCELLED: &str = "cancelled. LM Studio may have unloaded the model already, or still be loading \
it (`lms ps` shows which): /reload again, or the next prompt loads it with LM Studio's own settings";

fn save_session_once(
    models: &Option<Arc<dyn Host>>,
    session: &Session,
    save_failed: &mut bool,
    out: &mpsc::UnboundedSender<Report>,
) {
    if let Some(host) = models
        && let Err(e) = blocking(|| host.save_session(session))
        && !*save_failed
    {
        *save_failed = true;
        let _ = out.send(Report::Failed(format!(
            "couldn't save the conversation: {e}"
        )));
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "worker job handler takes explicit session and UI channel state"
)]
async fn handle_set_mode_and_send(
    session: &mut Session,
    models: &Option<Arc<dyn Host>>,
    save_failed: &mut bool,
    mode: Mode,
    previous: Mode,
    prompt: String,
    cancel: CancellationToken,
    out: &mpsc::UnboundedSender<Report>,
) {
    let result = match models {
        None => Err("changing modes isn't available here".to_owned()),
        Some(host) => blocking(|| set_mode(host.as_ref(), mode, session)),
    };
    match result {
        Ok(reports) => {
            let _ = out.send(Report::Mode(mode));
            for report in reports {
                let _ = out.send(report);
            }
            run_prompt_job(session, models, save_failed, prompt, cancel, out).await;
        }
        Err(e) => {
            let _ = out.send(Report::ModeKept(previous));
            let _ = out.send(Report::Finished(Err(format!(
                "can't switch to {mode} mode: {e}"
            ))));
        }
    }
}

async fn handle_goal(
    session: &mut Session,
    models: &Option<Arc<dyn Host>>,
    save_failed: &mut bool,
    goal: smith_core::Goal,
    cancel: CancellationToken,
    out: &mpsc::UnboundedSender<Report>,
) {
    let events = out.clone();
    let mut on_event = move |e: AgentEvent| {
        let _ = events.send(Report::Event(e));
    };
    let result = session.run_goal(&goal, &mut on_event, &cancel).await;
    let _ = out.send(Report::Finished(
        result.map(|r| r.last).map_err(|e| e.to_string()),
    ));
    save_session_once(models, session, save_failed, out);
}

async fn handle_compact(
    session: &mut Session,
    models: &Option<Arc<dyn Host>>,
    save_failed: &mut bool,
    focus: String,
    cancel: CancellationToken,
    out: &mpsc::UnboundedSender<Report>,
) {
    let events = out.clone();
    let mut on_event = move |e: AgentEvent| {
        let _ = events.send(Report::Event(e));
    };
    let result = session.compact(&focus, &mut on_event, &cancel).await;
    let ok = result.is_ok();
    let _ = out.send(Report::Compacted(result.map_err(|e| e.to_string())));
    if ok {
        save_session_once(models, session, save_failed, out);
    }
}

async fn handle_reload(
    session: &mut Session,
    models: &Option<Arc<dyn Host>>,
    tokens: Option<u64>,
    cancel: CancellationToken,
    out: &mpsc::UnboundedSender<Report>,
) {
    let result = match models {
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

async fn handle_list_files(session: &Session, out: &mpsc::UnboundedSender<Report>) {
    let workspace = session.workspace().clone();
    let mut files = tokio::task::spawn_blocking(move || listed_paths(&workspace))
        .await
        .unwrap_or_default();
    files.extend(session.server_resources());
    let _ = out.send(Report::Files(files));
}

async fn handle_shell(
    session: &mut Session,
    shells: &mut u32,
    command: String,
    cancel: CancellationToken,
    out: &mpsc::UnboundedSender<Report>,
) {
    *shells += 1;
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

fn handle_rewind(
    session: &mut Session,
    models: &Option<Arc<dyn Host>>,
    index: usize,
    conversation: bool,
    files: bool,
    out: &mpsc::UnboundedSender<Report>,
) {
    let report = match blocking(|| session.rewind(index, conversation, files)) {
        Ok(rewound) => {
            if let Some(host) = models
                && let Err(e) = blocking(|| host.save_session(session))
            {
                let _ = out.send(Report::Failed(format!(
                    "couldn't save the conversation: {e}"
                )));
            }
            let entries = conversation.then(|| transcript(session));
            Report::Rewound(Ok((entries, files, rewound)))
        }
        Err(e) => Report::Rewound(Err(e)),
    };
    let _ = out.send(report);
}

fn handle_delete_session(
    models: &Option<Arc<dyn Host>>,
    id: &str,
    out: &mpsc::UnboundedSender<Report>,
) {
    let report = match models {
        None => Report::Failed("saved conversations aren't available here".into()),
        Some(host) if host.conversation().as_deref() == Some(id) => Report::Failed(format!(
            "{id} is this chat's conversation; start a new one with /new, then delete it"
        )),
        Some(host) => match blocking(|| host.delete_session(id)) {
            Ok(()) => Report::Note(format!("deleted conversation {id}")),
            Err(e) => Report::Failed(format!("can't delete {id}: {e}")),
        },
    };
    let _ = out.send(report);
    // Show the list again without the deleted conversation.
    let list = models
        .as_ref()
        .map(|h| blocking(|| h.saved_sessions()))
        .unwrap_or_default();
    let _ = out.send(Report::Sessions(list));
}

fn handle_resume(
    session: &mut Session,
    models: &Option<Arc<dyn Host>>,
    id: &str,
    out: &mpsc::UnboundedSender<Report>,
) {
    let report = match models {
        None => Report::Failed("saved conversations aren't available here".into()),
        Some(host) => match blocking(|| host.resume_session(id, session)) {
            Ok(note) => Report::Resumed(transcript(session), note),
            Err(e) => Report::Failed(format!("can't resume {id}: {e}")),
        },
    };
    let _ = out.send(report);
}

async fn handle_worktree(
    models: &Option<Arc<dyn Host>>,
    command: WorktreeCommand,
    out: &mpsc::UnboundedSender<Report>,
) {
    match models {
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
    }
}

fn handle_diff(
    session: &Session,
    models: &Option<Arc<dyn Host>>,
    out: &mpsc::UnboundedSender<Report>,
) {
    let report = match models {
        None => Report::Failed("diffs aren't available here".into()),
        Some(host) => match blocking(|| host.diff(session)) {
            Ok(diff) if diff.trim().is_empty() => {
                Report::Note("no changes in the workspace".into())
            }
            Ok(diff) => Report::Show("Workspace changes (git diff)".into(), true, diff),
            Err(e) => Report::Failed(e),
        },
    };
    let _ = out.send(report);
}

/// Changes the mode; what to tell the UI when that changed the model too (`[models] plan`).
fn set_mode(host: &dyn Host, mode: Mode, session: &mut Session) -> Result<Vec<Report>, String> {
    let before = host.model();
    host.set_mode(mode, session)?;
    Ok(match host.model() {
        Some(id) if before.as_ref() != Some(&id) => {
            let config = session.config();
            vec![
                Report::Model(id.clone(), config.effort, config.context_window),
                Report::Note(format!("{mode} mode: now using {id}")),
            ]
        }
        _ => Vec::new(),
    })
}

fn handle_set_mode(
    session: &mut Session,
    models: &Option<Arc<dyn Host>>,
    mode: Mode,
    previous: Mode,
    out: &mpsc::UnboundedSender<Report>,
) {
    let result = match models {
        None => Err("changing modes isn't available here".to_owned()),
        Some(host) => blocking(|| set_mode(host.as_ref(), mode, session)),
    };
    match result {
        Ok(reports) => {
            let _ = out.send(Report::Mode(mode));
            for report in reports {
                let _ = out.send(report);
            }
        }
        Err(e) => {
            let _ = out.send(Report::Failed(format!("can't switch to {mode} mode: {e}")));
            let _ = out.send(Report::ModeKept(previous));
        }
    }
}

async fn run_prompt_job(
    session: &mut Session,
    models: &Option<Arc<dyn Host>>,
    save_failed: &mut bool,
    prompt: String,
    cancel: CancellationToken,
    out: &mpsc::UnboundedSender<Report>,
) {
    // A custom command or a server's prompt, filled in; rewinding brings back what was typed.
    let prepared = match session.prepare_prompt(prompt, &cancel).await {
        Ok(prepared) => prepared,
        Err(e) => {
            let _ = out.send(Report::Finished(Err(e)));
            return;
        }
    };
    let smith_core::PreparedPrompt {
        prompt,
        command,
        typed,
        images: mut prompt_images,
    } = prepared;
    let from = command.as_ref().and_then(|c| match c.source {
        smith_core::CommandSource::Builtin => None,
        smith_core::CommandSource::Server => Some("its MCP server, which wrote it".to_owned()),
        smith_core::CommandSource::Project | smith_core::CommandSource::User => {
            Some(c.path.display().to_string())
        }
    });
    if let (Some(command), Some(from)) = (&command, from) {
        let _ = out.send(Report::Note(format!(
            "/{}: the prompt from {from}",
            command.name
        )));
    }
    // Expand `@mentions` only from what the user actually typed, never from an untrusted custom
    // command template.
    let mentions_source = typed.as_deref().unwrap_or(&prompt);
    let (mut sent, mut attached, mut images) =
        blocking(|| attach_mentions(session, &prompt, mentions_source));
    attach_resources(
        session,
        mentions_source,
        &cancel,
        &mut sent,
        &mut attached,
        &mut images,
    )
    .await;
    images.append(&mut prompt_images);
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
    save_session_once(models, session, save_failed, out);
}

/// Switches `session` to `id`; what to tell the UI.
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
    if let Err(e) = blocking(|| host.switch_model(id, session)) {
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
        match blocking(|| host.save_default_model(id)) {
            Ok(saved) => note = format!("{note}; {saved}"),
            Err(e) => reports.push(Report::Failed(format!("not saved as the default: {e}"))),
        }
    }
    reports.push(Report::Note(note));
    reports.extend(host.new_notices().into_iter().map(Report::Note));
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
