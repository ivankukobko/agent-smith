//! Approval bridge between the async session and the TUI event loop.

use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};

use futures_util::future::{self, BoxFuture};
use smith_core::{ApprovalOutcome, ApprovalRequest, Approver};
use tokio::sync::{mpsc, oneshot};

use crate::app::{self, App};

/// One approval the session is waiting for.
#[derive(Debug)]
pub(crate) struct Ask {
    pub(crate) request: ApprovalRequest,
    pub(crate) reply: oneshot::Sender<ApprovalOutcome>,
}

pub(crate) type Remembered = Arc<Mutex<HashSet<String>>>;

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
    pub(crate) asks: mpsc::UnboundedReceiver<Ask>,
    pub(crate) always: Remembered,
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

/// Answers the approval on screen.
pub(crate) fn answer(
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
pub(crate) fn show_next(app: &mut App, asks: &mut VecDeque<Ask>, always: &Remembered) {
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
