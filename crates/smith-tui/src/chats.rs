//! Multi-chat state, routing, and lifecycle management.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use futures_util::future::BoxFuture;
use smith_core::{ApprovalOutcome, CancellationToken, Session, SessionTemplate};
use tokio::sync::{mpsc, oneshot};

use crate::approvals::{Ask, Remembered, answer, show_next};
use crate::toast::ToastKind;
use crate::worker::{Forking, Job, NewChat, Report, Spawn, worker};
use crate::{App, Entry, Host, app};

/// One chat: its screen state, the task that owns its session, and its approvals.
pub(crate) struct Chat {
    pub(crate) id: u32,
    pub(crate) name: String,
    pub(crate) app: App,
    pub(crate) jobs: mpsc::UnboundedSender<Job>,
    pub(crate) worker: tokio::task::JoinHandle<()>,
    pub(crate) asks: VecDeque<Ask>,
    pub(crate) always: Remembered,
    pub(crate) cancel: Option<CancellationToken>,
    /// Jobs other than prompts not yet done (undo, model switches): `input` ending waits for them too.
    pub(crate) waiting: usize,
    /// The approvals and name of the chat this one is opening, until its session arrives.
    pub(crate) forking: Option<Forking>,
    /// Its worktree is gone: the loop closes it.
    pub(crate) closing: bool,
    /// Since when its current prompt runs, for notifications.
    pub(crate) busy_since: Option<std::time::Instant>,
    /// Its host, asked about the model's server for the side panel while prompts run.
    pub(crate) host: Option<Arc<dyn Host>>,
    /// Its session's settings as of the last job, to open new chats from while a prompt runs.
    pub(crate) template: Arc<Mutex<SessionTemplate>>,
    /// The chat whose agent started this one, when one did.
    pub(crate) parent: Option<u32>,
    /// Sessions this chat's agent asked for that are still being opened.
    pub(crate) spawning: usize,
}

/// Merged reports and approval requests of all chats, tagged with the chat's id.
pub(crate) struct Inbox {
    pub(crate) reports: mpsc::UnboundedSender<(u32, Report)>,
    pub(crate) asks: mpsc::UnboundedSender<(u32, Ask)>,
}

/// Who a chat is: its number, its name, and the chat whose agent started it, if one did.
pub(crate) struct Identity {
    pub(crate) id: u32,
    pub(crate) name: String,
    pub(crate) parent: Option<u32>,
}

impl Chat {
    pub(crate) fn start(
        who: Identity,
        app: App,
        session: Session,
        approvals: crate::Approvals,
        host: Option<Arc<dyn Host>>,
        inbox: &Inbox,
    ) -> Self {
        let Identity { id, name, parent } = who;
        // Only a chat the user opened can have the agent start sessions: one the agent started can't.
        let session = match &host {
            Some(host) if parent.is_none() && host.max_child_sessions() > 0 => session
                .with_spawner(Arc::new(ChatSpawner {
                    chat: id,
                    reports: inbox.reports.clone(),
                })),
            _ => session,
        };
        let (jobs, job_rx) = mpsc::unbounded_channel();
        let (report_tx, mut report_rx) = mpsc::unbounded_channel();
        let template = Arc::new(Mutex::new(session.template()));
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
        let crate::Approvals {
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
            parent,
            spawning: 0,
        }
    }

    pub(crate) fn send(&mut self, job: Job) {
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

    pub(crate) fn prompt(&mut self, prompt: String) {
        self.send(Job::Prompt(prompt, CancellationToken::new()));
    }

    pub(crate) fn tab(&self) -> app::Tab {
        app::Tab {
            name: self.name.clone(),
            busy: self.app.busy,
            asking: !self.asks.is_empty(),
            model: self.app.status.model.clone(),
        }
    }

    pub(crate) fn conversation(&self) -> Option<String> {
        self.host.as_ref().and_then(|h| h.conversation())
    }

    pub(crate) fn deny_all(&mut self) {
        for ask in self.asks.drain(..) {
            let _ = ask.reply.send(ApprovalOutcome::Deny(None));
        }
        self.app.pending = None;
    }

    /// Stops the chat: cancels its prompt and lets its task wind down.
    pub(crate) fn stop(mut self) -> tokio::task::JoinHandle<()> {
        if let Some(token) = &self.cancel {
            token.cancel();
        }
        self.deny_all();
        self.worker
    }
}

/// What a key or command asks of the chat list rather than of one chat.
pub(crate) enum Control {
    Stay,
    Quit,
    New(Option<String>),
    /// A new chat in a new git worktree, of the repository at `repo` when given.
    NewWorktree {
        name: Option<String>,
        repo: Option<String>,
    },
    /// A new chat in the project folder at this path.
    OpenProject(String),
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
    /// `/provider add`.
    AddProvider,
    /// Continue this saved conversation in this chat (`/resume`).
    Resume(String),
    /// Open this saved conversation in a new chat (the panel).
    OpenSaved(String),
}

/// A new chat on `chat`'s workspace, from its settings rather than its session (which may be busy with a
/// prompt).
pub(crate) fn open_chat(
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
                status: None,
            })
        })
        .map_err(|e| format!("can't open another chat: {e}"));
    on_report(chat, Report::Forked(forked), inbox, next_id)
}

/// Starts opening a chat in a new git worktree; it arrives as a [`Report::Forked`] to `chat`.
pub(crate) fn open_worktree_chat(
    chat: &mut Chat,
    name: Option<String>,
    repo: Option<String>,
    inbox: &Inbox,
) {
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
        // A worktree of another repository is another project: it keeps its own mode.
        sync_mode: repo.is_none(),
    });
    chat.app.entries.push(Entry::Notice(
        "making a git worktree for the new chat…".into(),
    ));
    let opening = host.worktree_chat(name, repo, approver);
    let (reports, id) = (inbox.reports.clone(), chat.id);
    tokio::spawn(async move {
        let _ = reports.send((id, Report::Forked(opening.await)));
    });
}

/// Starts opening a chat in another project folder; it arrives as a [`Report::Forked`] to `chat`.
pub(crate) fn open_project_chat(chat: &mut Chat, path: String, inbox: &Inbox) {
    let Some(host) = chat.host.clone() else {
        chat.app.entries.push(Entry::Error(
            "opening another project isn't available here".into(),
        ));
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
        // Another project has its own configuration, mode included: it isn't started in this chat's mode.
        sync_mode: false,
    });
    chat.app
        .entries
        .push(Entry::Notice(format!("opening a chat in {path}…")));
    let opening = host.open_workspace(path, approver);
    let (reports, id) = (inbox.reports.clone(), chat.id);
    tokio::spawn(async move {
        let _ = reports.send((id, Report::Forked(opening.await)));
    });
}

/// Shows chat `open`, which already has the conversation asked for: a conversation is open in one chat at most,
/// or two would save over each other.
pub(crate) fn switch_to_open(chats: &mut [Chat], active: &mut usize, open: usize) {
    *active = open;
    chats[open]
        .app
        .toast(ToastKind::Info, "that conversation is open in this chat");
}

/// Runs one chat's action.
pub(crate) fn dispatch(chat: &mut Chat, action: app::Action) -> Control {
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
        app::Action::SetLevel(level) => chat.send(Job::SetLevel(level)),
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
        app::Action::Context(all) => chat.send(Job::Context(all)),
        app::Action::Shell(command) => chat.send(Job::Shell(command, CancellationToken::new())),
        app::Action::ListFiles => chat.send(Job::ListFiles),
        app::Action::NewChat(name) => return Control::New(name),
        app::Action::NewWorktreeChat { name, repo } => return Control::NewWorktree { name, repo },
        app::Action::OpenProject(path) => return Control::OpenProject(path),
        app::Action::Worktree(command) => chat.send(Job::Worktree(command)),
        app::Action::SelectChat(i) => return Control::Select(i),
        app::Action::TogglePanel => return Control::TogglePanel,
        app::Action::ResizePanel(resize) => return Control::ResizePanel(resize),
        app::Action::Copy { text, label } => return Control::Copy { text, label },
        app::Action::AddProvider => return Control::AddProvider,
        app::Action::OpenEditor => return Control::OpenEditor,
        app::Action::NextChat(forward) => return Control::Next(forward),
        app::Action::CloseChat => return Control::Close,
        app::Action::Quit => return Control::Quit,
    }
    Control::Stay
}

/// Applies a report to its chat; may start a new chat (returned).
pub(crate) fn on_report(
    chat: &mut Chat,
    report: Report,
    inbox: &Inbox,
    next_id: &mut u32,
) -> Option<Chat> {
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
        Report::Level(level, mode, told) => {
            app.status.level = level;
            app.status.mode = mode;
            app.entries.push(Entry::Notice(told));
        }
        Report::Show(title, diff, text) => app.show(&title, diff, &text),
        Report::Sessions(list) => app.open_sessions(list, smith_core::unix_now()),
        Report::RewindPoints(points) => app.open_rewind(points),
        Report::Todos(items) => app.todos = items,
        Report::Breakdown(breakdown) => app.context = Some(breakdown),
        Report::Context(breakdown, all) => {
            app.viewer = Some(crate::context_view::page(&breakdown, all));
        }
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
        // The chat list answers these before a report gets here (`handle_worker_report`).
        Report::Spawn(_, reply) => {
            let _ = reply.send(Err("not started: the chat list wasn't ready".into()));
        }
        Report::Spawned(_, spawn) => {
            let _ = spawn
                .reply
                .send(Err("not started: the chat list wasn't ready".into()));
        }
        Report::Forked(result) => {
            let forking = chat.forking.take();
            match (result, forking) {
                (Ok(forked), Some(forking)) => {
                    return Some(start_forked(
                        *forked, forking, None, &chat.app, inbox, next_id,
                    ));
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

/// Starts the chat for a session another chat opened (`from`): the screen state it begins with, a notice of what
/// it is, and, when `forking` says so, the mode of the chat it came from. `parent` is the chat whose agent asked
/// for it, if one did.
pub(crate) fn start_forked(
    forked: NewChat,
    forking: Forking,
    parent: Option<u32>,
    from: &App,
    inbox: &Inbox,
    next_id: &mut u32,
) -> Chat {
    let NewChat {
        session,
        host,
        name: given,
        notices,
        status: given_status,
    } = forked;
    let Forking {
        approvals,
        name,
        sync_mode,
    } = forking;
    let id = *next_id;
    *next_id += 1;
    let has_status = given_status.is_some();
    let mut new_app = App::new(app::Status {
        tokens: 0,
        cost_usd: None,
        context: None,
        speed: None,
        ..given_status.unwrap_or_else(|| from.status.clone())
    });
    new_app.appearance = from.appearance;
    if notices.is_empty() {
        new_app.entries.push(Entry::Notice(
            "a new chat on the same workspace; only one chat changes files or runs commands at a time"
                .into(),
        ));
    } else {
        if !has_status {
            new_app.status.root = session.workspace().root().display().to_string();
        }
        new_app
            .entries
            .extend(notices.into_iter().map(Entry::Notice));
    }
    let mode = from.status.mode;
    let name = chat_name(id, name.or(given));
    let who = Identity { id, name, parent };
    let mut new = Chat::start(who, new_app, session, approvals, host, inbox);
    if sync_mode && new.host.is_some() {
        new.send(Job::SetMode {
            mode,
            previous: mode,
        });
    }
    new
}

pub(crate) fn chat_name(id: u32, name: Option<String>) -> String {
    name.unwrap_or_else(|| format!("chat {}", id + 1))
}

/// Starts sessions for the agent of one chat: asks the chat list to open them, then waits for the answer.
#[derive(Debug)]
struct ChatSpawner {
    chat: u32,
    reports: mpsc::UnboundedSender<(u32, Report)>,
}

impl smith_core::SessionSpawner for ChatSpawner {
    fn spawn(
        &self,
        request: smith_core::SpawnRequest,
    ) -> BoxFuture<'static, Result<String, String>> {
        let (reply, answer) = oneshot::channel();
        let sent = self
            .reports
            .send((self.chat, Report::Spawn(request, reply)))
            .is_ok();
        Box::pin(async move {
            if !sent {
                return Err("the terminal UI is closing".into());
            }
            answer
                .await
                .unwrap_or_else(|_| Err("the chat was closed before the session started".into()))
        })
    }
}

/// The agent of chat `id` asked for a session (the user has approved it): opens it, unless that chat's agent
/// already has as many as `max_child_sessions` allows. The answer for the model goes back through `reply`.
pub(crate) fn begin_spawn(
    chats: &mut [Chat],
    id: u32,
    request: smith_core::SpawnRequest,
    reply: oneshot::Sender<Result<String, String>>,
    inbox: &Inbox,
) {
    let open = chats.iter().filter(|c| c.parent == Some(id)).count();
    let Some(parent) = chats.iter_mut().find(|c| c.id == id) else {
        let _ = reply.send(Err("that chat is closed".into()));
        return;
    };
    let Some(host) = parent.host.clone() else {
        let _ = reply.send(Err("opening sessions isn't available here".into()));
        return;
    };
    let max = host.max_child_sessions();
    if open + parent.spawning >= max {
        let _ = reply.send(Err(format!(
            "not started: {open} session(s) this chat started are still open, and the limit is {max}; ask \
             the user to close one (/chat close in its tab)"
        )));
        return;
    }
    parent.spawning += 1;
    let (approver, approvals) = crate::approvals();
    let folder = request.folder.display().to_string();
    let opening = if request.worktree {
        host.worktree_chat(request.name.clone(), Some(folder), approver)
    } else {
        host.open_workspace(folder, approver)
    };
    let reports = inbox.reports.clone();
    tokio::spawn(async move {
        let result = opening.await;
        let spawn = Spawn {
            approvals,
            request,
            reply,
        };
        // Nobody left to hear it: the sender in `spawn` drops, and the agent's call ends with that.
        let _ = reports.send((id, Report::Spawned(result, spawn)));
    });
}

/// The session the agent of chat `id` asked for is open (or isn't): shows it as a tab without taking the screen,
/// starts it on its prompt, and tells the agent.
pub(crate) fn finish_spawn(
    chats: &mut Vec<Chat>,
    id: u32,
    result: Result<Box<NewChat>, String>,
    spawn: Spawn,
    inbox: &Inbox,
    next_id: &mut u32,
) {
    let Spawn {
        approvals,
        request,
        reply,
    } = spawn;
    let Some(i) = chats.iter().position(|c| c.id == id) else {
        let _ = reply.send(Err("that chat was closed before the session started".into()));
        return;
    };
    chats[i].spawning = chats[i].spawning.saturating_sub(1);
    match result {
        Ok(forked) => {
            let forking = Forking {
                approvals,
                name: request.name.clone(),
                // Another project, or a worktree of one: it starts as its own configuration says.
                sync_mode: false,
            };
            let mut new = start_forked(*forked, forking, Some(id), &chats[i].app, inbox, next_id);
            let prompt = new.app.start_prompt(request.prompt);
            new.prompt(prompt);
            let tab = chats.len() + 1;
            let told = format!(
                "started a session named \"{}\" in {}, as tab {tab}. It works on its own, with its own \
                 approvals, and sends nothing back: tell the user it is running.",
                new.name,
                request.folder.display(),
            );
            chats[i].app.entries.push(Entry::Notice(format!(
                "the agent started a session: {} (tab {tab}, in {})",
                new.name,
                request.folder.display()
            )));
            chats.push(new);
            let _ = reply.send(Ok(told));
        }
        Err(e) => {
            chats[i].app.entries.push(Entry::Error(format!(
                "couldn't start the session the agent asked for: {e}"
            )));
            let _ = reply.send(Err(format!("not started: {e}")));
        }
    }
}

/// A session the agent started has finished a prompt: says so in the chat that started it, as a note for the
/// user. The agent isn't told; it gets nothing back from a session it started.
pub(crate) fn tell_parent(
    chats: &mut [Chat],
    id: u32,
    result: &Result<smith_core::TurnReport, String>,
) {
    let Some((name, parent)) = chats
        .iter()
        .find(|c| c.id == id)
        .and_then(|c| c.parent.map(|p| (c.name.clone(), p)))
    else {
        return;
    };
    let outcome = match result {
        Ok(report) if report.stop == smith_core::StopReason::EndTurn => {
            let first = report.text.lines().find(|l| !l.trim().is_empty());
            let first: String = first.unwrap_or("done").chars().take(100).collect();
            format!("finished: {first}")
        }
        Ok(report) => format!("stopped: {}", report.stop),
        Err(e) => format!("failed: {e}"),
    };
    if let Some(parent) = chats.iter_mut().find(|c| c.id == parent) {
        parent
            .app
            .entries
            .push(Entry::Notice(format!("session {name} {outcome}")));
    }
}
