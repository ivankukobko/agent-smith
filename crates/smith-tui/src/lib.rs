//! Terminal UI: a `ratatui` front end that drives a [`Session`] directly, through the same events and approvals
//! the other front ends use.

mod app;
mod ui;

use std::collections::{HashSet, VecDeque};
use std::io;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crossterm::event::{DisableBracketedPaste, EnableBracketedPaste, Event, EventStream};
use futures_util::future::{self, BoxFuture};
use futures_util::{Stream, StreamExt};
use ratatui::Terminal;
use ratatui::backend::Backend;
use smith_core::{AgentEvent, ApprovalRequest, Approver, CancellationToken, Session, TurnReport};
use tokio::sync::{mpsc, oneshot};

pub use app::{App, Entry, Status, ToolState};

/// One approval the session is waiting for.
#[derive(Debug)]
struct Ask {
    request: ApprovalRequest,
    reply: oneshot::Sender<bool>,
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
        let remembered = request.scope.as_ref().is_some_and(|scope| {
            self.always
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains(scope)
        });
        if remembered {
            return Box::pin(future::ready(true));
        }
        let (reply, answer) = oneshot::channel();
        if self.asks.send(Ask { request, reply }).is_err() {
            return Box::pin(future::ready(false));
        }
        Box::pin(async move { answer.await.unwrap_or(false) })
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
    Undo,
    Clear,
}

/// What that task reports back.
#[derive(Debug)]
enum Report {
    Event(AgentEvent),
    Finished(Result<TurnReport, String>),
    Note(String),
    Failed(String),
}

async fn worker(
    mut session: Session,
    mut jobs: mpsc::UnboundedReceiver<Job>,
    out: mpsc::UnboundedSender<Report>,
) {
    while let Some(job) = jobs.recv().await {
        match job {
            Job::Prompt(prompt, cancel) => {
                let events = out.clone();
                let mut on_event = move |e: AgentEvent| {
                    let _ = events.send(Report::Event(e));
                };
                let result = session.run(&prompt, &mut on_event, &cancel).await;
                let _ = out.send(Report::Finished(result.map_err(|e| e.to_string())));
            }
            Job::Undo => {
                let _ = out.send(undo(&session));
            }
            Job::Clear => {
                session.clear();
                let _ = out.send(Report::Note("new conversation".into()));
            }
        }
    }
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

/// Runs the TUI in this terminal until the user quits.
pub fn run(
    session: Session,
    approvals: Approvals,
    status: Status,
    notices: Vec<String>,
) -> io::Result<()> {
    let mut app = App::new(status);
    for notice in notices {
        app.entries.push(Entry::Notice(notice));
    }
    app.entries.push(Entry::Notice(
        "Type a prompt and press Enter. /help lists the keys and commands.".into(),
    ));
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let mut terminal = ratatui::try_init()?;
        let _ = crossterm::execute!(io::stdout(), EnableBracketedPaste);
        let result = run_app(&mut terminal, EventStream::new(), session, approvals, app).await;
        let _ = crossterm::execute!(io::stdout(), DisableBracketedPaste);
        ratatui::try_restore()?;
        let app = result?;
        let mut summary = format!("smith: session ended · {} tokens", app.status.tokens);
        if let Some(cost) = app.status.cost_usd {
            summary.push_str(&format!(" · ${cost:.4}"));
        }
        eprintln!("{summary}");
        Ok(())
    })
}

/// The event loop, on any backend and input stream (tests use a test backend and a list of keys). Returns when
/// the user quits, or when `input` ends and no prompt is running.
pub async fn run_app<B>(
    terminal: &mut Terminal<B>,
    input: impl Stream<Item = io::Result<Event>> + Unpin,
    session: Session,
    mut approvals: Approvals,
    mut app: App,
) -> io::Result<App>
where
    B: Backend,
    B::Error: std::error::Error + Send + Sync + 'static,
{
    let mut input = input;
    let (jobs, job_rx) = mpsc::unbounded_channel();
    let (report_tx, mut reports) = mpsc::unbounded_channel();
    let worker = tokio::spawn(worker(session, job_rx, report_tx));
    let mut asks: VecDeque<Ask> = VecDeque::new();
    let mut cancel: Option<CancellationToken> = None;
    let mut input_open = true;
    loop {
        terminal
            .draw(|frame| ui::draw(frame, &mut app))
            .map_err(io::Error::other)?;
        if !input_open && !app.busy {
            break;
        }
        tokio::select! {
            event = input.next(), if input_open => match event {
                Some(Ok(Event::Key(key))) => match app.handle_key(key) {
                    app::Action::None => {}
                    app::Action::Submit(prompt) => {
                        let token = CancellationToken::new();
                        cancel = Some(token.clone());
                        let _ = jobs.send(Job::Prompt(prompt, token));
                    }
                    app::Action::Cancel => {
                        if let Some(token) = &cancel {
                            token.cancel();
                        }
                    }
                    app::Action::Undo => {
                        let _ = jobs.send(Job::Undo);
                    }
                    app::Action::Clear => {
                        let _ = jobs.send(Job::Clear);
                    }
                    app::Action::Answer { allow, always } => {
                        answer(&mut asks, &approvals.always, allow, always);
                        show_next(&mut app, &mut asks, &approvals.always);
                    }
                    app::Action::Quit => break,
                },
                Some(Ok(Event::Paste(text))) => app.paste(&text),
                Some(Ok(_)) => {}
                Some(Err(e)) => return Err(e),
                None => {
                    input_open = false;
                    for ask in asks.drain(..) {
                        let _ = ask.reply.send(false);
                    }
                    app.pending = None;
                }
            },
            Some(report) = reports.recv() => match report {
                Report::Event(event) => app.on_event(event),
                Report::Finished(result) => {
                    app.finished(result);
                    cancel = None;
                    asks.clear();
                }
                Report::Note(text) => app.entries.push(Entry::Notice(text)),
                Report::Failed(text) => app.entries.push(Entry::Error(text)),
            },
            Some(ask) = approvals.asks.recv() => {
                if input_open {
                    asks.push_back(ask);
                    show_next(&mut app, &mut asks, &approvals.always);
                } else {
                    let _ = ask.reply.send(false);
                }
            }
        }
    }
    if let Some(token) = &cancel {
        token.cancel();
    }
    drop(jobs);
    // Let a cancelled prompt wind down, so the session (and its MCP servers) closes cleanly.
    let _ = tokio::time::timeout(Duration::from_secs(3), worker).await;
    Ok(app)
}

/// Answers the approval on screen.
fn answer(asks: &mut VecDeque<Ask>, always: &Remembered, allow: bool, remember: bool) {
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
    let _ = ask.reply.send(allow);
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
            let _ = ask.reply.send(true);
        }
    }
    app.pending = asks.front().map(|ask| app::Pending {
        request: ask.request.clone(),
    });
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
        }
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
        answer(&mut asks, &inbox.always, true, true);
        show_next(&mut app, &mut asks, &inbox.always);
        // The second ask had the same scope, so only the unscoped one is left on screen.
        assert_eq!(asks.len(), 1);
        assert!(
            app.pending
                .as_ref()
                .is_some_and(|p| p.request.scope.is_none())
        );
        assert!(first.await && second.await);
        answer(&mut asks, &inbox.always, false, false);
        assert!(!other.await);
        // Remembered from now on, without asking.
        assert!(approver.approve(request(Some("cargo test"))).await);
        assert!(inbox.asks.try_recv().is_err());
    }
}
