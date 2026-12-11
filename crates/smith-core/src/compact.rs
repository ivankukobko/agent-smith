//! Compaction: the conversation replaced by the model's summary of it, to free the context window.

use serde::Serialize;
use smith_providers::{ContentBlock, Message, Role};

/// The summarizer's instructions (the system prompt of the summary request).
pub(crate) const COMPACT_SYSTEM: &str = "\
You summarize a conversation between a user and a coding agent, so that the agent can go on with the work from \
your summary alone: it replaces the conversation. Write it as notes to the agent (\"you\").

Include:
- what the user asked for, in their words where it matters, and any preferences or constraints they gave;
- what has been done: the files read, created or changed (with paths) and the commands run, with the results \
that matter;
- decisions made and why, and what was tried and didn't work;
- where things stand: what works, what's broken, and any open errors (quoted exactly);
- what's next: the remaining steps, and what the agent was in the middle of.

Be specific (paths, names, commands, numbers) and brief: well under 1,000 words. Answer with the summary only.";

/// Tool output longer than this is shortened in the transcript (its start and end kept).
const MAX_RESULT_BYTES: usize = 2000;

/// Starts the conversation after compaction.
pub(crate) const SUMMARY_HEADER: &str =
    "[The conversation so far was compacted to save context. This is its summary:]";

/// What [`crate::Session::compact`] did.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Compacted {
    pub summary: String,
    /// The conversation's estimated size before and after, in tokens (bytes when the window is unknown).
    pub before_tokens: u64,
    pub after_tokens: u64,
    /// Whether it ran on its own (the context window filling up) rather than on `/compact`.
    pub automatic: bool,
}

/// The summary request's one message: the conversation as a transcript, and what to keep especially.
pub(crate) fn request_text(transcript: &str, focus: &str) -> String {
    let focus = focus.trim();
    let mut text = format!(
        "<conversation>\n{transcript}\n</conversation>\n\nWrite the summary of the conversation above."
    );
    if !focus.is_empty() {
        text.push_str(&format!(" Keep especially: {focus}"));
    }
    text
}

/// The conversation as plain text: each message labelled, tool calls with their input, long tool output
/// shortened.
pub(crate) fn transcript(messages: &[Message]) -> String {
    let mut out = String::new();
    for message in messages {
        for block in &message.content {
            match block {
                ContentBlock::Text { text } => {
                    let who = match message.role {
                        Role::User => "User",
                        Role::Assistant => "Agent",
                    };
                    out.push_str(&format!("{who}: {}\n\n", text.trim()));
                }
                ContentBlock::ToolUse { name, input, .. } => {
                    out.push_str(&format!("Agent called {name} {input}\n\n"));
                }
                ContentBlock::Image { .. } => out.push_str("User attached an image.\n\n"),
                // The summary is about what was said and done; reasoning blocks are the model's own.
                ContentBlock::Thinking { .. }
                | ContentBlock::RedactedThinking { .. }
                | ContentBlock::Reasoning { .. } => {}
                ContentBlock::ToolResult {
                    content, is_error, ..
                } => {
                    let what = if *is_error {
                        "Tool error"
                    } else {
                        "Tool result"
                    };
                    out.push_str(&format!("{what}: {}\n\n", shorten(content.trim())));
                }
            }
        }
    }
    out.trim_end().to_owned()
}

/// `text` cut to about [`MAX_RESULT_BYTES`], keeping its start and end.
fn shorten(text: &str) -> String {
    if text.len() <= MAX_RESULT_BYTES {
        return text.to_owned();
    }
    let half = MAX_RESULT_BYTES / 2;
    let start = floor_boundary(text, half);
    let end = ceil_boundary(text, text.len() - half);
    format!(
        "{} […{} bytes left out…] {}",
        &text[..start],
        end - start,
        &text[end..]
    )
}

/// The char boundary at or before `i` (`str::floor_char_boundary` needs a newer Rust than we support).
fn floor_boundary(text: &str, mut i: usize) -> usize {
    i = i.min(text.len());
    while !text.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// The char boundary at or after `i`.
fn ceil_boundary(text: &str, mut i: usize) -> usize {
    i = i.min(text.len());
    while !text.is_char_boundary(i) {
        i += 1;
    }
    i
}

/// The latest `keep` bytes of `transcript` (from a line start), marked as cut.
pub(crate) fn latest_part(transcript: &str, keep: usize) -> String {
    let from = transcript.len().saturating_sub(keep);
    let from = ceil_boundary(transcript, from);
    let from = transcript[from..].find('\n').map_or(from, |i| from + i + 1);
    format!(
        "[…the start of the conversation is left out…]\n{}",
        &transcript[from..]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transcripts_label_and_shorten() {
        let messages = vec![
            Message::user_text("fix it"),
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::ToolUse {
                    id: "1".into(),
                    name: "read_file".into(),
                    input: serde_json::json!({"path": "a.rs"}),
                }],
            },
            Message {
                role: Role::User,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: "1".into(),
                    content: "é".repeat(3000),
                    is_error: false,
                }],
            },
        ];
        let text = transcript(&messages);
        assert!(text.starts_with(
            "User: fix it\n\nAgent called read_file {\"path\":\"a.rs\"}\n\nTool result: é"
        ));
        assert!(text.contains("bytes left out"));
        assert!(text.len() < 2200, "{}", text.len());
        let cut = latest_part("one\ntwo\nthree\n", 7);
        assert_eq!(
            cut,
            "[…the start of the conversation is left out…]\nthree\n"
        );
    }
}
