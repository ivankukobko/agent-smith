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
                ContentBlock::Image { .. } => out.push_str("An image was attached.\n\n"),
                // The summary is about what was said and done; reasoning blocks are the model's own.
                ContentBlock::Thinking { .. }
                | ContentBlock::RedactedThinking { .. }
                | ContentBlock::Reasoning { .. }
                | ContentBlock::ChatFields(_) => {}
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
    let start = smith_util::floor_char_boundary(text, half);
    let end = smith_util::ceil_char_boundary(text, text.len() - half);
    format!(
        "{} […{} bytes left out…] {}",
        &text[..start],
        end - start,
        &text[end..]
    )
}

/// The latest `keep` bytes of `transcript` (from a line start), marked as cut.
pub(crate) fn latest_part(transcript: &str, keep: usize) -> String {
    let from = transcript.len().saturating_sub(keep);
    let from = smith_util::ceil_char_boundary(transcript, from);
    let from = transcript[from..].find('\n').map_or(from, |i| from + i + 1);
    format!(
        "[…the start of the conversation is left out…]\n{}",
        &transcript[from..]
    )
}

/// Starts the notes [`pack`] writes in place of the earlier turns.
pub(crate) const PACK_HEADER: &str = "[Earlier turns were packed by smith to fit the context window; these notes \
replace them. The files on disk have every change listed. Read a file again before relying on what it said.]";

/// Starts the notes a goal's fresh step begins with.
pub(crate) const STEP_HEADER: &str = "[agent-smith starts each to-do item of this goal in a fresh context. These \
notes on the earlier work replace it; the files on disk have every change listed. Read a file again before \
relying on what it said.]";

/// Most of a user's request kept in the notes, and of one of the model's findings.
const MAX_REQUEST_CHARS: usize = 1200;
const MAX_FINDING_CHARS: usize = 300;
/// Most findings and recent commands kept.
const MAX_FINDINGS: usize = 8;
const MAX_COMMANDS: usize = 3;

/// Notes on `earlier` (the turns being packed), built from what smith knows without asking the model: the
/// user's requests, the latest to-do list, the files changed and read, the last commands and how they ended, and
/// the model's own short conclusions. At most about `max_bytes`: the oldest reads, findings and requests go first.
/// A local model takes minutes to summarize a full window and can lose exact paths; this takes no time.
/// `todos`, when given, is the to-do list to show instead of the latest one in `earlier` (a goal's merged list).
pub(crate) fn pack(
    earlier: &[Message],
    todos: Option<Vec<smith_tools::Todo>>,
    max_bytes: usize,
) -> String {
    let given_todos = todos;
    use std::collections::HashMap;
    let results: HashMap<&str, (&str, bool)> = earlier
        .iter()
        .flat_map(|m| &m.content)
        .filter_map(|b| match b {
            ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
            } => Some((tool_use_id.as_str(), (content.as_str(), *is_error))),
            _ => None,
        })
        .collect();
    let mut requests: Vec<String> = Vec::new();
    let mut todos = None;
    let mut changed: Vec<(String, usize)> = Vec::new();
    let mut read: Vec<String> = Vec::new();
    let mut commands: Vec<String> = Vec::new();
    let mut findings: Vec<String> = Vec::new();
    for message in earlier {
        for block in &message.content {
            match (message.role, block) {
                (Role::User, ContentBlock::Text { text }) => {
                    let text = text.trim();
                    // smith's own notes, and earlier notes or summaries (what they hold is rebuilt here).
                    if text.is_empty()
                        || text.starts_with("[agent-smith")
                        || text.starts_with(PACK_HEADER)
                        || text.starts_with(SUMMARY_HEADER)
                    {
                        continue;
                    }
                    // A goal's first prompt: the goal, without smith's instructions around it.
                    let text = match crate::goal::Goal::in_first_prompt(text) {
                        Some(goal) => clip(&format!("Goal: {goal}"), MAX_REQUEST_CHARS),
                        None => clip(text, MAX_REQUEST_CHARS),
                    };
                    if !requests.contains(&text) {
                        requests.push(text);
                    }
                }
                (Role::Assistant, ContentBlock::Text { text }) if !text.trim().is_empty() => {
                    findings.push(clip(text.trim(), MAX_FINDING_CHARS));
                }
                (_, ContentBlock::ToolUse { id, name, input }) => {
                    let Some((output, failed)) = results.get(id.as_str()).copied() else {
                        continue;
                    };
                    let path = input
                        .get("path")
                        .and_then(serde_json::Value::as_str)
                        .map(|p| p.trim_start_matches("./").to_owned());
                    match (name.as_str(), path) {
                        (smith_tools::TODO_TOOL, _) if !failed => {
                            todos = smith_tools::parse_todos(input).ok();
                        }
                        ("edit_file" | "write_file", Some(path)) if !failed => {
                            match changed.iter_mut().find(|(p, _)| *p == path) {
                                Some((_, times)) => *times += 1,
                                None => changed.push((path, 1)),
                            }
                        }
                        ("read_file", Some(path)) if !failed => {
                            let offset = input.get("offset").and_then(serde_json::Value::as_u64);
                            let limit = input.get("limit").and_then(serde_json::Value::as_u64);
                            let entry = match (offset, limit) {
                                (None, None) => path,
                                (Some(o), Some(l)) => {
                                    format!(
                                        "{path} (lines {o}–{})",
                                        o.saturating_add(l.saturating_sub(1))
                                    )
                                }
                                (Some(o), None) => format!("{path} (from line {o})"),
                                (None, Some(l)) => format!("{path} (lines 1–{l})"),
                            };
                            read.retain(|r| *r != entry);
                            read.push(entry);
                        }
                        ("shell", _) => {
                            let command = input
                                .get("command")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or_default();
                            commands.push(command_outcome(command, output, failed));
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }
    // A file changed since it was read is listed once, as changed.
    read.retain(|r| {
        !changed
            .iter()
            .any(|(p, _)| r == p || r.starts_with(&format!("{p} (")))
    });
    let commands = commands.split_off(commands.len().saturating_sub(MAX_COMMANDS));
    let mut findings = findings.split_off(findings.len().saturating_sub(MAX_FINDINGS));

    let todos = given_todos.or(todos);
    let render = |requests: &[String], read: &[String], findings: &[String]| {
        let mut out = String::new();
        let mut section = |title: &str, lines: Vec<String>| {
            if !lines.is_empty() {
                out.push_str(&format!("## {title}\n{}\n\n", lines.join("\n")));
            }
        };
        section(
            "What the user asked",
            requests.iter().map(|r| format!("- {r}")).collect(),
        );
        if let Some(todos) = &todos {
            section(
                "To-do list",
                todos
                    .iter()
                    .map(|t| {
                        let mark = match t.status {
                            smith_tools::TodoStatus::Completed => "x",
                            smith_tools::TodoStatus::InProgress => "~",
                            smith_tools::TodoStatus::Pending => " ",
                        };
                        format!("- [{mark}] {}", t.content)
                    })
                    .collect(),
            );
        }
        section(
            "Files changed",
            changed
                .iter()
                .map(|(p, n)| match n {
                    1 => format!("- {p}"),
                    n => format!("- {p} ({n} changes)"),
                })
                .collect(),
        );
        section(
            "Files read (read them again if you need them)",
            read.iter().map(|r| format!("- {r}")).collect(),
        );
        section("Last commands", commands.clone());
        section(
            "What you found and said",
            findings.iter().map(|f| format!("- {f}")).collect(),
        );
        out.trim_end().to_owned()
    };
    loop {
        let notes = render(&requests, &read, &findings);
        if notes.len() <= max_bytes {
            return notes;
        }
        if !read.is_empty() {
            read.remove(0);
        } else if !findings.is_empty() {
            findings.remove(0);
        } else if requests.len() > 2 {
            // The first request says what the work is, the latest what is being asked now.
            requests.remove(1);
        } else {
            let end = smith_util::floor_char_boundary(&notes, max_bytes);
            return notes[..end].to_owned();
        }
    }
}

/// A shell command and how it ended: its exit status, and its last lines when it failed.
fn command_outcome(command: &str, output: &str, failed: bool) -> String {
    let lines: Vec<&str> = output
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.is_empty())
        .collect();
    let status = lines
        .last()
        .filter(|l| l.starts_with("[exit") || l.starts_with("[timed out"))
        .copied()
        .unwrap_or(if failed { "[failed]" } else { "[done]" });
    let mut out = format!("- `{}` {status}", clip(command.trim(), 200));
    if failed || (status.starts_with("[exit code") && status != "[exit code 0]") {
        let body = &lines[..lines.len().saturating_sub(1)];
        for line in &body[body.len().saturating_sub(3)..] {
            out.push_str(&format!("\n    {}", clip(line, 200)));
        }
    }
    out
}

/// `text` cut to `max` characters, marked when cut.
fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let cut: String = text.chars().take(max).collect();
    format!("{cut}…")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(id: &str, name: &str, input: serde_json::Value) -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: id.into(),
                name: name.into(),
                input,
            }],
        }
    }

    fn result(id: &str, content: &str, is_error: bool) -> Message {
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: id.into(),
                content: content.into(),
                is_error,
            }],
        }
    }

    #[test]
    fn packing_keeps_requests_todos_changes_reads_and_commands() {
        use serde_json::json;
        let earlier = vec![
            Message::user_text("make the parser accept tabs"),
            call("1", "read_file", json!({"path": "./src/lex.rs"})),
            result("1", "fn lex() {}", false),
            call(
                "2",
                "read_file",
                json!({"path": "src/parse.rs", "offset": 10, "limit": 20}),
            ),
            result("2", "...", false),
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Text {
                    text: "The lexer drops tabs in lex().".into(),
                }],
            },
            call(
                "3",
                "edit_file",
                json!({"path": "src/lex.rs", "old": "a", "new": "b"}),
            ),
            result("3", "edited", false),
            call(
                "4",
                "edit_file",
                json!({"path": "src/gone.rs", "old": "a", "new": "b"}),
            ),
            result("4", "no such file", true),
            call(
                "5",
                "todo_write",
                json!({"todos": [
                    {"content": "fix lex", "status": "completed"},
                    {"content": "add a test", "status": "in_progress"}
                ]}),
            ),
            result("5", "ok", false),
            call("6", "shell", json!({"command": "cargo test"})),
            result(
                "6",
                "running 3 tests\ntest tabs ... FAILED\nassertion failed: tabs\n[exit code 101]",
                false,
            ),
        ];
        let notes = pack(&earlier, None, 10_000);
        let expected = "\
## What the user asked
- make the parser accept tabs

## To-do list
- [x] fix lex
- [~] add a test

## Files changed
- src/lex.rs

## Files read (read them again if you need them)
- src/parse.rs (lines 10–29)

## Last commands
- `cargo test` [exit code 101]
    running 3 tests
    test tabs ... FAILED
    assertion failed: tabs

## What you found and said
- The lexer drops tabs in lex().";
        assert_eq!(notes, expected);
        // Short of room, reads and findings go before the requests.
        let short = pack(&earlier, None, 200);
        assert!(short.len() <= 200, "{short}");
        assert!(short.contains("make the parser accept tabs"), "{short}");
        assert!(!short.contains("src/parse.rs"), "{short}");
    }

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

    #[test]
    fn a_huge_range_from_the_model_is_packed() {
        use serde_json::json;
        let input = json!({"path": "a.txt", "offset": u64::MAX, "limit": u64::MAX});
        let earlier = [call("1", "read_file", input), result("1", "", false)];
        let notes = pack(&earlier, None, 10_000);
        assert!(notes.contains("a.txt"), "{notes}");
    }
}
