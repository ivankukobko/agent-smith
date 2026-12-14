//! Ephemeral status toasts: transient UI feedback (mode changes, busy warnings, queued notices) that floats
//! over the transcript and expires on its own without polluting the conversation.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// How long a toast stays on screen before disappearing.
pub const TOAST_DURATION: Duration = Duration::from_secs(4);
/// Most toasts shown at once; older ones drop when newer ones arrive.
pub const MAX_TOASTS: usize = 3;

/// Severity of a toast, determining its accent border and glyph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Warn,
}

/// One floating toast notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Toast {
    pub message: String,
    pub kind: ToastKind,
    pub expires_at: Instant,
}

/// Pushes a toast onto `queue`, refreshing an identical latest toast instead of duplicating it and capping the
/// queue at [`MAX_TOASTS`].
pub(crate) fn push(queue: &mut VecDeque<Toast>, kind: ToastKind, message: String, now: Instant) {
    let expires_at = now + TOAST_DURATION;
    if let Some(last) = queue.back_mut()
        && last.message == message
        && last.kind == kind
    {
        last.expires_at = expires_at;
        return;
    }
    queue.push_back(Toast {
        message,
        kind,
        expires_at,
    });
    while queue.len() > MAX_TOASTS {
        queue.pop_front();
    }
}

/// Removes toasts whose expiry has passed.
pub(crate) fn prune(queue: &mut VecDeque<Toast>, now: Instant) {
    queue.retain(|t| t.expires_at > now);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deduplicates_caps_and_expires() {
        let mut q = VecDeque::new();
        let t0 = Instant::now();
        push(&mut q, ToastKind::Info, "one".into(), t0);
        push(
            &mut q,
            ToastKind::Info,
            "one".into(),
            t0 + Duration::from_secs(1),
        );
        assert_eq!(q.len(), 1, "identical back-to-back toast refreshes");
        assert_eq!(
            q[0].expires_at,
            t0 + Duration::from_secs(1) + TOAST_DURATION
        );

        push(&mut q, ToastKind::Warn, "two".into(), t0);
        push(&mut q, ToastKind::Info, "three".into(), t0);
        push(&mut q, ToastKind::Info, "four".into(), t0);
        let msgs: Vec<&str> = q.iter().map(|t| t.message.as_str()).collect();
        assert_eq!(msgs, ["two", "three", "four"], "capped at MAX_TOASTS");

        prune(&mut q, t0 + TOAST_DURATION);
        assert!(q.is_empty(), "all expired");
    }
}
