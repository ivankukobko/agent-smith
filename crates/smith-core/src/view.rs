//! What the model is sent of a conversation once trimming or compaction has changed its start: the conversation
//! itself ([`crate::Session::messages`]) is kept whole, for `/rewind`, a switch to a model with a larger window,
//! and saving.
//!
//! A local server reuses what it computed for the previous request only as far as the new one starts the same
//! way, so the view changes only when trimming or compaction runs again: in between, each request is the view
//! followed by whatever the conversation gained since.

use serde::{Deserialize, Serialize};
use smith_providers::Message;

/// The messages sent in place of the start of the conversation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContextView {
    /// Sent in place of the conversation's first `upto` messages: trimmed, or a summary.
    pub sent: Vec<Message>,
    pub upto: usize,
    /// How many blocks the conversation's message `upto - 1` had then. A prompt sent after a turn joins the
    /// message that holds the turn's tool results, so blocks added to it later are sent after `sent`.
    pub last_blocks: usize,
}

impl ContextView {
    /// A view of all of `conversation` as it is now, sent as `sent`.
    pub(crate) fn new(sent: Vec<Message>, conversation: &[Message]) -> Self {
        Self {
            sent,
            upto: conversation.len(),
            last_blocks: conversation.last().map_or(0, |m| m.content.len()),
        }
    }

    /// Drops the reasoning from what is sent, and keeps standing for the same part of `conversation` once the
    /// reasoning is dropped from that too: call it before that happens, since messages and blocks shift.
    pub(crate) fn strip_thinking(&mut self, conversation: &[Message]) {
        let left = |m: &Message, blocks: usize| {
            m.content
                .iter()
                .take(blocks)
                .filter(|b| !b.is_thinking())
                .count()
        };
        crate::session::strip_thinking(&mut self.sent);
        let covered = &conversation[..self.upto.min(conversation.len())];
        let Some((last, before)) = covered.split_last() else {
            return;
        };
        let before: Vec<usize> = before
            .iter()
            .map(|m| left(m, usize::MAX))
            .filter(|&n| n > 0)
            .collect();
        if left(last, usize::MAX) > 0 {
            self.upto = before.len() + 1;
            self.last_blocks = left(last, self.last_blocks);
        } else {
            // The last message goes altogether: the view now ends with the one before.
            self.upto = before.len();
            self.last_blocks = before.last().copied().unwrap_or(0);
        }
    }

    /// What to send for `conversation`, or `None` when it no longer holds what the view stands for (it was
    /// rewound past it, or the view was saved with a different conversation).
    pub(crate) fn project(&self, conversation: &[Message]) -> Option<Vec<Message>> {
        if self.upto == 0 || self.upto > conversation.len() {
            return None;
        }
        let joined = &conversation[self.upto - 1];
        let added = joined.content.get(self.last_blocks..)?;
        let mut messages = self.sent.clone();
        if !added.is_empty() {
            match messages.last_mut() {
                Some(last) if last.role == joined.role => last.content.extend_from_slice(added),
                _ => messages.push(Message {
                    role: joined.role,
                    content: added.to_vec(),
                }),
            }
        }
        let mut rest = conversation[self.upto..].iter();
        // A summary ends on a user message, and so may the next prompt start: requests take turns by role.
        if let (Some(last), Some(next)) = (messages.last_mut(), rest.as_slice().first())
            && last.role == next.role
        {
            last.content.extend_from_slice(&next.content);
            rest.next();
        }
        messages.extend(rest.cloned());
        Some(messages)
    }
}

#[cfg(test)]
mod tests {
    use smith_providers::{ContentBlock, Role};

    use super::*;

    fn text(role: Role, t: &str) -> Message {
        Message {
            role,
            content: vec![ContentBlock::Text { text: t.into() }],
        }
    }

    fn thought() -> ContentBlock {
        ContentBlock::Thinking {
            thinking: "hm".into(),
            signature: "s".into(),
        }
    }

    /// A message of nothing but reasoning goes, and those after it move up: the view still ends where it did.
    #[test]
    fn dropping_reasoning_keeps_the_view_in_step() {
        let only_thought = Message {
            role: Role::Assistant,
            content: vec![thought()],
        };
        let mut answer = text(Role::Assistant, "answer");
        answer.content.insert(0, thought());
        for (mut conversation, covered) in [
            (vec![text(Role::User, "a"), only_thought.clone(), answer], 3),
            (vec![text(Role::User, "a"), only_thought], 2),
        ] {
            assert_eq!(conversation.len(), covered);
            let mut view = ContextView::new(vec![text(Role::User, "summary")], &conversation);
            conversation.push(text(Role::User, "later"));
            view.strip_thinking(&conversation);
            crate::session::strip_thinking(&mut conversation);
            let sent = view.project(&conversation).expect("lines up");
            let sent = format!("{sent:?}");
            assert!(sent.contains("summary") && sent.contains("later"), "{sent}");
            assert!(!sent.contains("answer"), "{sent}");
        }
    }

    #[test]
    fn later_messages_and_blocks_follow_the_view() {
        let mut conversation = vec![
            text(Role::User, "first"),
            text(Role::Assistant, "long answer"),
            text(Role::User, "results"),
        ];
        let view = ContextView::new(
            vec![
                text(Role::User, "first"),
                text(Role::Assistant, "[elided]"),
                text(Role::User, "results"),
            ],
            &conversation,
        );
        // The next prompt joins the last message, then the model answers.
        conversation[2].content.push(ContentBlock::Text {
            text: "next prompt".into(),
        });
        conversation.push(text(Role::Assistant, "answer"));
        let sent = view.project(&conversation).expect("still valid");
        assert_eq!(sent.len(), 4);
        assert_eq!(sent[1], text(Role::Assistant, "[elided]"));
        assert_eq!(sent[2].content.len(), 2);
        assert_eq!(sent[3], text(Role::Assistant, "answer"));
    }

    #[test]
    fn a_summary_is_followed_by_what_came_after() {
        let mut conversation = vec![
            text(Role::User, "a"),
            text(Role::Assistant, "b"),
            text(Role::User, "c"),
        ];
        let view = ContextView::new(vec![text(Role::User, "summary")], &conversation);
        conversation[2].content.push(ContentBlock::Text {
            text: "go on".into(),
        });
        let sent = view.project(&conversation).expect("valid");
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].content.len(), 2, "the new prompt joins the summary");
    }

    #[test]
    fn a_prompt_after_a_summary_joins_it() {
        let mut conversation = vec![text(Role::User, "a"), text(Role::Assistant, "b")];
        let view = ContextView::new(vec![text(Role::User, "summary")], &conversation);
        conversation.push(text(Role::User, "next prompt"));
        conversation.push(text(Role::Assistant, "answer"));
        let sent = view.project(&conversation).expect("valid");
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0].content.len(), 2, "summary, then the prompt");
        assert_eq!(sent[1].role, Role::Assistant);
    }

    #[test]
    fn going_back_past_the_view_ends_it() {
        let conversation = vec![text(Role::User, "a"), text(Role::Assistant, "b")];
        let view = ContextView::new(vec![text(Role::User, "summary")], &conversation);
        assert!(view.project(&conversation[..1]).is_none());
        let mut shorter = conversation.clone();
        shorter[1].content.clear();
        assert!(view.project(&shorter).is_none());
        assert!(view.project(&[]).is_none());
    }
}
