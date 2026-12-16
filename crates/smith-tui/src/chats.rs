//! Multi-chat state, routing, and lifecycle management.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use smith_core::{ApprovalOutcome, CancellationToken, Session, SessionTemplate};
use tokio::sync::mpsc;

use crate::approvals::{Ask, Remembered, answer, show_next};
use crate::toast::ToastKind;
use crate::worker::{Forking, Job, NewChat, Report, worker};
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
}

/// Merged reports and approval requests of all chats, tagged with the chat's id.
pub(crate) struct Inbox {
    pub(crate) reports: mpsc::UnboundedSender<(u32, Report)>,
    pub(crate) asks: mpsc::UnboundedSender<(u32, Ask)>,
}

impl Chat {
    pub(crate) fn start(
        id: u32,
        name: String,
        app: App,
        session: Session,
        approvals: crate::Approvals,
        host: Option<Arc<dyn Host>>,
        inbox: &Inbox,
    ) -> Self {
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
            })
        })
        .map_err(|e| format!("can't open another chat: {e}"));
    on_report(chat, Report::Forked(forked), inbox, next_id)
}

/// Starts opening a chat in a new git worktree; it arrives as a [`Report::Forked`] to `chat`.
pub(crate) fn open_worktree_chat(chat: &mut Chat, name: Option<String>, inbox: &Inbox) {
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

pub(crate) fn chat_name(id: u32, name: Option<String>) -> String {
    name.unwrap_or_else(|| format!("chat {}", id + 1))
}
