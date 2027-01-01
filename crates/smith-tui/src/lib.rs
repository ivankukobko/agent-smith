//! Terminal UI: a `ratatui` front end that drives a [`Session`] directly, through the same events and approvals
//! the other front ends use.

mod app;
mod appearance;
mod approvals;
mod chats;
pub mod clipboard;
mod complete;
mod context_view;
mod dialogs;
mod diffview;
mod draw_overlays;
mod editor;
mod highlight;
pub mod history;
mod markdown;
mod mentions;
pub mod notify;
mod panel;
mod picker;
mod shell;
mod tabs;
mod terminal;
mod text;
mod toast;
mod ui;
mod viewer;
mod worker;

use std::io;
use std::sync::Arc;
use std::time::Duration;

use crossterm::event::{Event, EventStream, MouseButton, MouseEventKind};
use futures_util::future::{self, BoxFuture, LocalBoxFuture};
use futures_util::{Stream, StreamExt};
use ratatui::Terminal;
use ratatui::backend::Backend;
use smith_core::{ApprovalOutcome, Approver, Session, SessionInfo};
pub use smith_core::{Choice, LoadedModel, Mode, Server, SessionHost};
use smith_providers::{ContentBlock, Role};
use tokio::sync::mpsc;

use approvals::show_next;
use chats::{
    Chat, Control, Identity, Inbox, begin_spawn, chat_name, dispatch, finish_spawn, on_report,
    open_chat, open_project_chat, open_worktree_chat, switch_to_open, tell_parent,
};
use editor::edit_in_editor;
use terminal::{
    InputStream, LiveInput, PlainInput, enter_terminal_modes, restore_terminal_modes,
    resume_from_editor, suspend_for_editor,
};
use worker::{Job, Report};

pub use app::{App, Entry, PanelResize, Status, ToolState, TranscriptSearch, WorktreeCommand};
pub use appearance::Appearance;
pub use approvals::{Approvals, approvals};
pub use clipboard::Clipboard;
pub use dialogs::Dialogs;
pub use picker::{Picked, Picker, SecretInput, Typed};
pub use toast::{Toast, ToastKind};
pub use viewer::{LineKind, Viewer, ViewerAction};
pub use worker::NewChat;

/// What the TUI asks of the program hosting it, on top of what every front end does: other chats beside this one,
/// git worktrees, and checks of the model's server.
pub trait Host: SessionHost {
    /// A host for a new chat: the same settings, its own model, mode and saved conversation from here on.
    /// `None` leaves the new chat without one (no model switching, modes, diffs or saving).
    fn fork(&self) -> Option<Arc<dyn Host>> {
        None
    }
    /// A new chat in a new git worktree (named after `name`, if given) of the repository at `repo`, or of the
    /// workspace's own repository when `None`, with its own session (asking `approver`) and host.
    fn worktree_chat(
        &self,
        name: Option<String>,
        repo: Option<String>,
        approver: Arc<dyn Approver>,
    ) -> BoxFuture<'static, Result<Box<NewChat>, String>> {
        let _ = (name, repo, approver);
        Box::pin(async { Err("worktrees aren't available here".into()) })
    }
    /// How many sessions this chat's agent may have open at once through `spawn_session`; 0 keeps the tool from
    /// being offered.
    fn max_child_sessions(&self) -> usize {
        0
    }
    /// A new chat in the project folder at `path`, with its own session (asking `approver`), configuration, policy,
    /// sandbox and host. Nothing of this chat's workspace carries over except the model and mode.
    fn open_workspace(
        &self,
        path: String,
        approver: Arc<dyn Approver>,
    ) -> BoxFuture<'static, Result<Box<NewChat>, String>> {
        let _ = (path, approver);
        Box::pin(async { Err("opening another project isn't available here".into()) })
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
    /// `/provider add`: sets up a model provider through `ui` and saves it. Returns the model to use now, or `None`
    /// when the user went back.
    fn add_provider<'a>(
        &'a self,
        ui: &'a mut dyn Dialogs,
    ) -> LocalBoxFuture<'a, Result<Option<String>, String>> {
        let _ = ui;
        Box::pin(async { Err("adding a provider isn't available here".into()) })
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
fn server_state(model: &str, server: Option<&Result<Server, String>>) -> Option<app::ServerState> {
    let up = server?.is_ok();
    let (provider, _) = model.split_once('/')?;
    Some(app::ServerState {
        provider: provider.to_owned(),
        up,
    })
}

/// Lines one wheel step scrolls.
const WHEEL_LINES: isize = 3;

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

    /// [`Self::pick`] while `work` goes on: `Ok` with its result if that comes first, `Err` with the choice (`None`:
    /// cancelled) if the user makes one, which drops `work`.
    #[allow(clippy::type_complexity)]
    pub fn pick_or<F: std::future::Future>(
        &mut self,
        picker: Picker,
        work: F,
    ) -> io::Result<Result<F::Output, Option<(usize, bool)>>> {
        let Self {
            runtime,
            terminal,
            events,
            appearance,
            ..
        } = self;
        let stream = events.get_or_insert_with(EventStream::new);
        runtime.block_on(async {
            tokio::select! {
                done = work => Ok(Ok(done)),
                picked = pick_on_with(terminal, stream, picker, *appearance) => Ok(Err(picked?)),
            }
        })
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

    /// Runs `steps`, which asks its questions full-screen.
    pub fn with_dialogs<T>(&mut self, steps: impl AsyncFnOnce(&mut dyn Dialogs) -> T) -> T {
        let Self {
            runtime,
            terminal,
            events,
            appearance,
            ..
        } = self;
        let mut screen = dialogs::Screen {
            terminal,
            input: events.get_or_insert_with(EventStream::new),
            appearance: *appearance,
        };
        runtime.block_on(steps(&mut screen))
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
    let who = Identity {
        id: 0,
        name: chat_name(0, None),
        parent: None,
    };
    let mut chats = vec![Chat::start(who, app, session, approvals, models, &inbox)];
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
            event = input.next(), if input_open => {
                handle_input_event(
                    event,
                    terminal,
                    &mut chats,
                    active,
                    &mut panel,
                    &history_path,
                    &mut notifier,
                    &mut input_open,
                )?
            }
            Some((id, report)) = reports.recv() => {
                handle_worker_report(
                    id,
                    report,
                    &mut chats,
                    &mut active,
                    &mut stopped,
                    &mut panel,
                    &notifier,
                    &asking_server,
                    &panel_tx,
                    &inbox,
                    &mut next_id,
                );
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
                handle_panel_tick(&mut sampler, &chats[active], &mut panel, &asking_server, &panel_tx);
                Control::Stay
            }
            Some(update) = panel_updates.recv() => {
                handle_panel_update(update, &mut chats, &mut panel);
                Control::Stay
            }
            Some((id, ask)) = asks.recv() => {
                handle_approval_ask(id, ask, &mut chats, input_open, &notifier);
                Control::Stay
            }
        };
        if apply_control(
            control,
            terminal,
            input,
            &mut chats,
            &mut active,
            &mut stopped,
            &mut panel,
            &inbox,
            &mut next_id,
            &history_path,
            &clipboard,
            live_terminal,
        )
        .await?
        {
            break;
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

#[expect(
    clippy::too_many_arguments,
    reason = "select! branch handler updates terminal loop state explicitly"
)]
fn handle_input_event<B>(
    event: Option<io::Result<Event>>,
    terminal: &Terminal<B>,
    chats: &mut [Chat],
    active: usize,
    panel: &mut panel::Panel,
    history_path: &Option<std::path::PathBuf>,
    notifier: &mut Option<notify::Notifier>,
    input_open: &mut bool,
) -> io::Result<Control>
where
    B: Backend,
    B::Error: std::error::Error + Send + Sync + 'static,
{
    match event {
        Some(Ok(Event::Key(key))) => {
            handle_key_event(key, terminal, chats, active, panel, history_path)
        }
        Some(Ok(Event::FocusGained | Event::FocusLost)) => {
            let focused = matches!(event, Some(Ok(Event::FocusGained)));
            if let Some(notifier) = notifier {
                notifier.focused = Some(focused);
            }
            Ok(Control::Stay)
        }
        Some(Ok(Event::Paste(text))) => {
            chats[active].app.paste(&text);
            Ok(Control::Stay)
        }
        Some(Ok(Event::Mouse(mouse))) => handle_mouse_event(mouse, terminal, chats, active, panel),
        Some(Ok(_)) => Ok(Control::Stay),
        Some(Err(e)) => Err(e),
        None => {
            *input_open = false;
            chats.iter_mut().for_each(Chat::deny_all);
            Ok(Control::Stay)
        }
    }
}

fn handle_key_event<B>(
    key: crossterm::event::KeyEvent,
    terminal: &Terminal<B>,
    chats: &mut [Chat],
    active: usize,
    panel: &mut panel::Panel,
    history_path: &Option<std::path::PathBuf>,
) -> io::Result<Control>
where
    B: Backend,
    B::Error: std::error::Error + Send + Sync + 'static,
{
    // On narrow windows where the panel floats as a drawer, Esc closes the drawer first.
    let size = terminal.size().map_err(io::Error::other)?;
    let screen = ratatui::layout::Rect::new(0, 0, size.width, size.height);
    let drawer_open = ui::panel_area(screen, panel).is_some_and(|(_, is_drawer)| is_drawer);
    let app_ref = &chats[active].app;
    let has_modal =
        app_ref.viewer.is_some() || app_ref.pending.is_some() || app_ref.picker.is_some();
    if drawer_open
        && !has_modal
        && key.kind != crossterm::event::KeyEventKind::Release
        && key.code == crossterm::event::KeyCode::Esc
    {
        panel.shown = false;
        return Ok(Control::Stay);
    }

    let mut action = chats[active].app.handle_key(key);
    // Persist submitted prompts and shell commands to disk in the background.
    if let Some(path) = history_path {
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
    Ok(dispatch(chat, action))
}

fn handle_mouse_event<B>(
    mouse: crossterm::event::MouseEvent,
    terminal: &Terminal<B>,
    chats: &mut [Chat],
    active: usize,
    panel: &mut panel::Panel,
) -> io::Result<Control>
where
    B: Backend,
    B::Error: std::error::Error + Send + Sync + 'static,
{
    let size = terminal.size().map_err(io::Error::other)?;
    let screen = ratatui::layout::Rect::new(0, 0, size.width, size.height);
    let panel_rect = ui::panel_area(screen, panel);
    let in_panel = panel_rect.is_some_and(|(r, _)| {
        mouse.column >= r.x
            && mouse.column < r.right()
            && mouse.row >= r.y
            && mouse.row < r.bottom()
    });
    let control = match mouse.kind {
        MouseEventKind::ScrollUp => {
            scroll_wheel(&mut chats[active].app, panel, in_panel, WHEEL_LINES);
            Control::Stay
        }
        MouseEventKind::ScrollDown => {
            scroll_wheel(&mut chats[active].app, panel, in_panel, -WHEEL_LINES);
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
        MouseEventKind::Down(MouseButton::Left) => handle_left_click(
            mouse.column,
            mouse.row,
            size.width,
            &mut chats[active],
            panel,
            panel_rect,
            in_panel,
        ),
        _ => Control::Stay,
    };
    Ok(control)
}

fn scroll_wheel(app: &mut App, panel: &mut panel::Panel, in_panel: bool, lines: isize) {
    let has_modal = app.pending.is_some() || app.picker.is_some() || app.viewer.is_some();
    if !has_modal && in_panel {
        panel.scroll_lines(lines);
    } else {
        app.scroll_lines(lines);
    }
}

fn handle_left_click(
    column: u16,
    row_pos: u16,
    screen_width: u16,
    chat: &mut Chat,
    panel: &mut panel::Panel,
    panel_rect: Option<(ratatui::layout::Rect, bool)>,
    in_panel: bool,
) -> Control {
    let has_modal =
        chat.app.pending.is_some() || chat.app.picker.is_some() || chat.app.viewer.is_some();
    if chat.app.viewer.is_none() && chat.app.pending.is_some() {
        let action = chat.app.click_approval(column, row_pos);
        return dispatch(chat, action);
    }
    if has_modal {
        return Control::Stay;
    }
    if let Some((side, false)) = panel_rect
        && column == side.x
        && row_pos >= side.y
    {
        // Left border of the docked side panel: begin drag-resize.
        panel.dragging = true;
        return Control::Stay;
    }

    let tab = (row_pos == 0)
        .then(|| ui::tab_at(&chat.app.tabs, chat.app.active_tab, screen_width, column))
        .flatten();
    let target = panel_rect.and_then(|(side, drawer)| {
        panel::target_at(side, drawer, &chat.app, panel, column, row_pos)
    });
    let drawer_open = panel_rect.is_some_and(|(_, d)| d);
    match (tab, target) {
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
            if chat.app.busy {
                chat.app.ask_close();
                Control::Stay
            } else {
                Control::Close
            }
        }
        (None, Some(panel::Target::Context)) => {
            if drawer_open {
                panel.shown = false;
            }
            chat.send(worker::Job::Context(false));
            Control::Stay
        }
        (None, Some(panel::Target::Saved(id))) => {
            if drawer_open {
                panel.shown = false;
            }
            Control::OpenSaved(id)
        }
        (None, None) => {
            if drawer_open && !in_panel && row_pos > 0 {
                panel.shown = false;
            } else if !in_panel {
                chat.app.click_transcript(column, row_pos);
            }
            Control::Stay
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "select! branch handler updates chat list, panel, and active tab explicitly"
)]
fn handle_worker_report(
    id: u32,
    report: Report,
    chats: &mut Vec<Chat>,
    active: &mut usize,
    stopped: &mut Vec<tokio::task::JoinHandle<()>>,
    panel: &mut panel::Panel,
    notifier: &Option<notify::Notifier>,
    asking_server: &Arc<std::sync::atomic::AtomicBool>,
    panel_tx: &mpsc::UnboundedSender<PanelUpdate>,
    inbox: &Inbox,
    next_id: &mut u32,
) {
    // What the agent asks of the chat list, rather than of one chat.
    let report = match report {
        Report::Spawn(request, reply) => {
            begin_spawn(chats, id, request, reply, inbox);
            return;
        }
        Report::Spawned(result, spawn) => {
            finish_spawn(chats, id, result, spawn, inbox, next_id);
            return;
        }
        other => other,
    };
    if matches!(report, Report::Finished(_))
        && let Some(chat) = chats.iter().find(|c| c.id == id)
    {
        check_server(
            chat.host.clone(),
            &chat.app.status.model,
            asking_server,
            panel_tx,
        );
    }
    // A prompt's end saves its conversation; a resume changes which one a chat has.
    if matches!(report, Report::Finished(_) | Report::Resumed(..)) {
        panel.recent_stale = true;
    }
    if let Report::Finished(result) = &report {
        tell_parent(chats, id, result);
    }
    if let Report::Finished(result) = &report
        && let Some(chat) = chats.iter_mut().find(|c| c.id == id)
    {
        let ran = chat
            .busy_since
            .take()
            .map_or_else(Default::default, |t| t.elapsed());
        if let Some(notifier) = notifier {
            let outcome = match result {
                Ok(r) if r.stop == smith_core::StopReason::EndTurn => "done".to_owned(),
                Ok(r) => format!("stopped: {}", r.stop),
                Err(e) => format!("failed: {e}"),
            };
            notifier.notify(&format!("smith · {}: {outcome}", chat.name), ran);
        }
    }
    if let Some(i) = chats.iter().position(|c| c.id == id)
        && let Some(new) = on_report(&mut chats[i], report, inbox, next_id)
    {
        chats.push(new);
        *active = chats.len() - 1;
    }
    if let Some(i) = chats.iter().position(|c| c.closing) {
        if chats.len() > 1 {
            let closed = chats.remove(i);
            let said = closed.app.entries.last().cloned();
            stopped.push(closed.stop());
            *active = if *active > i {
                *active - 1
            } else {
                (*active).min(chats.len() - 1)
            };
            chats[*active].app.entries.extend(said);
            panel.recent_stale = true;
        } else {
            chats[i].closing = false;
            chats[i].app.entries.push(Entry::Notice(
                "this chat's workspace is gone; /quit exits".into(),
            ));
        }
    }
}

fn handle_panel_tick(
    sampler: &mut Option<Arc<std::sync::Mutex<panel::Sampler>>>,
    chat: &Chat,
    panel: &mut panel::Panel,
    asking_server: &Arc<std::sync::atomic::AtomicBool>,
    panel_tx: &mpsc::UnboundedSender<PanelUpdate>,
) {
    let sampler = sampler.get_or_insert_with(Default::default).clone();
    refresh_panel(
        &sampler,
        chat.host.clone(),
        &chat.app.status.model,
        asking_server,
        panel_tx,
    );
    if std::mem::take(&mut panel.recent_stale)
        && let Some(host) = chat.host.clone()
    {
        let tx = panel_tx.clone();
        tokio::task::spawn_blocking(move || {
            let _ = tx.send(PanelUpdate::Recent(host.saved_sessions()));
        });
    }
}

fn handle_panel_update(update: PanelUpdate, chats: &mut [Chat], panel: &mut panel::Panel) {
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
}

fn handle_approval_ask(
    id: u32,
    ask: approvals::Ask,
    chats: &mut [Chat],
    input_open: bool,
    notifier: &Option<notify::Notifier>,
) {
    match chats.iter_mut().find(|c| c.id == id) {
        Some(chat) if input_open => {
            if let Some(notifier) = notifier {
                let ran = chat
                    .busy_since
                    .map_or_else(Default::default, |t| t.elapsed());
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
}

#[expect(
    clippy::too_many_arguments,
    reason = "control dispatcher updates terminal, chats, panel, and active index"
)]
async fn apply_control<B, S>(
    control: Control,
    terminal: &mut Terminal<B>,
    input: &mut S,
    chats: &mut Vec<Chat>,
    active: &mut usize,
    stopped: &mut Vec<tokio::task::JoinHandle<()>>,
    panel: &mut panel::Panel,
    inbox: &Inbox,
    next_id: &mut u32,
    history_path: &Option<std::path::PathBuf>,
    clipboard: &Option<Clipboard>,
    live_terminal: bool,
) -> io::Result<bool>
where
    B: Backend,
    B::Error: std::error::Error + Send + Sync + 'static,
    S: InputStream,
{
    match control {
        Control::Stay => {}
        Control::Quit => return Ok(true),
        Control::NewWorktree { name, repo } => {
            open_worktree_chat(&mut chats[*active], name, repo, inbox);
        }
        Control::OpenProject(path) => open_project_chat(&mut chats[*active], path, inbox),
        Control::New(name) => {
            if let Some(mut new) = open_chat(&mut chats[*active], name, inbox, next_id) {
                if let Some(path) = history_path {
                    new.app.load_history(history::load(path));
                }
                chats.push(new);
                *active = chats.len() - 1;
                panel.recent_stale = true;
            }
        }
        Control::Resume(id) => match chats
            .iter()
            .position(|c| c.conversation().as_deref() == Some(&id))
        {
            Some(open) if open != *active => switch_to_open(chats, active, open),
            _ => chats[*active].send(Job::Resume(id)),
        },
        Control::OpenSaved(id) => {
            match chats
                .iter()
                .position(|c| c.conversation().as_deref() == Some(&id))
            {
                Some(open) => switch_to_open(chats, active, open),
                None => {
                    if let Some(mut new) = open_chat(&mut chats[*active], None, inbox, next_id) {
                        new.send(Job::Resume(id));
                        chats.push(new);
                        *active = chats.len() - 1;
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
            chats[*active].app.toast(
                ToastKind::Info,
                format!("panel width: {} cols", panel.width),
            );
        }
        Control::Copy { text, label } => match clipboard {
            Some(cb) => {
                let cb = cb.clone();
                let res = tokio::task::spawn_blocking(move || cb.copy(&text))
                    .await
                    .unwrap_or_else(|e| Err(format!("clipboard task failed: {e}")));
                match res {
                    Ok(()) => chats[*active].app.toast(ToastKind::Info, label),
                    Err(e) => chats[*active].app.toast(ToastKind::Warn, e),
                }
            }
            None => chats[*active]
                .app
                .toast(ToastKind::Warn, "clipboard isn't available here"),
        },
        Control::AddProvider => {
            // Full-screen until it is done: the other chats' work goes on, and what they ask waits.
            let chat = &mut chats[*active];
            let Some(host) = chat.host.clone() else {
                chat.app
                    .toast(ToastKind::Warn, "adding a provider isn't available here");
                return Ok(false);
            };
            let mut screen = dialogs::Screen {
                terminal,
                input,
                appearance: chat.app.appearance,
            };
            match host.add_provider(&mut screen).await {
                Ok(Some(id)) => chat.send(Job::SwitchModel { id, save: false }),
                Ok(None) => {}
                Err(e) => chat
                    .app
                    .entries
                    .push(Entry::Error(format!("can't add the provider: {e}"))),
            }
        }
        Control::OpenEditor => {
            open_in_editor(terminal, input, &mut chats[*active].app, live_terminal).await;
        }
        Control::Select(i) if i < chats.len() => *active = i,
        Control::Select(_) => {}
        Control::Next(forward) => {
            let n = chats.len();
            *active = if forward {
                (*active + 1) % n
            } else {
                (*active + n - 1) % n
            };
        }
        Control::Close => {
            if chats.len() == 1 {
                chats[0]
                    .app
                    .toast(ToastKind::Info, "this is the only chat; /quit exits");
            } else {
                stopped.push(chats.remove(*active).stop());
                *active = (*active).min(chats.len() - 1);
                panel.recent_stale = true;
            }
        }
    }
    Ok(false)
}

async fn open_in_editor<B, S>(
    terminal: &mut Terminal<B>,
    input: &mut S,
    app: &mut App,
    live_terminal: bool,
) where
    B: Backend,
    B::Error: std::error::Error + Send + Sync + 'static,
    S: InputStream,
{
    if !live_terminal {
        app.toast(ToastKind::Warn, "external editor isn't available here");
        return;
    }
    let initial = app.input.clone();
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
            app.set_input(edited);
            app.update_completion();
        }
        Ok(None) => {}
        Err(e) => app.toast(ToastKind::Warn, e),
    }
}
