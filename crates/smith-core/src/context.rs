//! Keeping each request inside the model's context window.
//!
//! Servers that receive a prompt larger than their window don't always fail: Ollama, for one, silently drops the
//! start of the conversation, which is where the user's question is. So the session estimates every request before
//! sending it and, when it would not fit, makes room by eliding old tool output (the model can call the tool again),
//! then long old texts, and stops with `context_window` if that is still not enough.
//!
//! Token counts are estimated from bytes, calibrated by the input token counts the provider reports. Eliding
//! instead of summarizing keeps this free and predictable: a local model reads only ~100 tokens a second, so a
//! summarization pass over a full window would take minutes.

use smith_providers::{ContentBlock, Message, ToolDef};

/// Bytes per token assumed before the provider has reported a count (code tokenizes at ~3.5–4.5 bytes a token).
pub(crate) const INITIAL_BYTES_PER_TOKEN: f64 = 3.5;
/// Calibration never assumes more bytes per token than this, so a server that under-reports can't make the
/// estimate optimistic.
const MAX_BYTES_PER_TOKEN: f64 = 5.0;
const MIN_BYTES_PER_TOKEN: f64 = 2.0;
/// Rough per-message cost of roles and framing, in bytes.
const MESSAGE_OVERHEAD_BYTES: usize = 16;
/// Tool results shorter than this are left alone: eliding them frees little and loses a lot.
const MIN_ELIDED_RESULT_BYTES: usize = 400;
/// Old texts longer than this are cut to their start when eliding tool results was not enough.
const MAX_OLD_TEXT_BYTES: usize = 2000;
/// After making room, aim this far below the budget, so the next few turns don't trim again (each trim changes
/// the history and so defeats the provider's prompt cache).
const TARGET_FRACTION: f64 = 0.75;
/// No tool result is cut below this, however small the window.
const MIN_RESULT_CAP_BYTES: usize = 2048;

/// The token budget for one model.
#[derive(Debug, Clone)]
pub(crate) struct ContextBudget {
    window: u64,
    input_budget: u64,
    bytes_per_token: f64,
    /// Whether the provider has reported a count yet, so `bytes_per_token` is learned and not the first guess.
    calibrated: bool,
}

/// What [`ContextBudget::make_room`] did.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Trimmed {
    pub results: usize,
    pub inputs: usize,
    pub texts: usize,
    pub images: usize,
    pub reasoning: usize,
}

/// What an image is counted as: hosted models take ~1,500 tokens for a screenshot-sized one.
const IMAGE_BYTES: usize = 5600;

impl ContextBudget {
    /// Leaves room for the answer (up to a quarter of the window) and a 5% safety margin.
    pub fn new(window: u64, max_output_tokens: u32) -> Self {
        let reserve = u64::from(max_output_tokens).min(window / 4) + window / 20;
        Self {
            window,
            input_budget: window.saturating_sub(reserve),
            bytes_per_token: INITIAL_BYTES_PER_TOKEN,
            calibrated: false,
        }
    }

    pub fn window(&self) -> u64 {
        self.window
    }

    /// The same budget for another window, keeping what was learned about bytes per token.
    pub fn resized(&self, window: u64, max_output_tokens: u32) -> Self {
        Self {
            bytes_per_token: self.bytes_per_token,
            calibrated: self.calibrated,
            ..Self::new(window, max_output_tokens)
        }
    }

    /// Most input tokens a request may have.
    pub fn input_budget(&self) -> u64 {
        self.input_budget
    }

    pub fn bytes_per_token(&self) -> f64 {
        self.bytes_per_token
    }

    pub fn calibrated(&self) -> bool {
        self.calibrated
    }

    pub fn tokens(&self, bytes: usize) -> u64 {
        (bytes as f64 / self.bytes_per_token).ceil() as u64
    }

    /// About how many bytes `tokens` tokens are.
    pub(crate) fn bytes_for(&self, tokens: u64) -> usize {
        self.bytes(tokens)
    }

    fn bytes(&self, tokens: u64) -> usize {
        (tokens as f64 * self.bytes_per_token) as usize
    }

    /// Learns the tokenizer's density from a request of `bytes` that the provider counted as `input_tokens`.
    pub fn observe(&mut self, bytes: usize, input_tokens: u64) {
        // Tiny requests are dominated by framing the estimate doesn't model; zero means "not reported".
        if input_tokens < 200 || bytes < 1000 {
            return;
        }
        self.bytes_per_token =
            (bytes as f64 / input_tokens as f64).clamp(MIN_BYTES_PER_TOKEN, MAX_BYTES_PER_TOKEN);
        self.calibrated = true;
    }

    /// How much of the budget a page of `read_file`, `glob` or `grep` output takes when the call doesn't say:
    /// an eighth, so a few reads fit beside the conversation.
    pub fn page_bytes(&self) -> usize {
        self.bytes(self.input_budget) / 8
    }

    /// Largest tool result to keep when a turn produced `calls` results: together they may take half the budget.
    pub fn result_cap(&self, calls: usize) -> usize {
        (self.bytes(self.input_budget) / (2 * calls.max(1))).max(MIN_RESULT_CAP_BYTES)
    }

    /// Elides old tool results, then shortens long old texts, until a request of `bytes` would fit with room to
    /// spare. Never touches the last message (the new prompt or the newest tool results). Returns what changed
    /// and the new request size.
    pub fn make_room(&self, messages: &mut [Message], bytes: usize) -> (Trimmed, usize) {
        let target = self.bytes((self.input_budget as f64 * TARGET_FRACTION) as u64);
        let mut size = bytes;
        let mut trimmed = Trimmed::default();
        let stale = stale_reads(messages);
        let Some((_, older)) = messages.split_last_mut() else {
            return (trimmed, size);
        };

        // Reads of files changed or read again since go first: they cost room and mislead a model that copies
        // from them.
        for block in older.iter_mut().flat_map(|m| m.content.iter_mut()) {
            if size <= target {
                return (trimmed, size);
            }
            if let ContentBlock::ToolResult {
                tool_use_id,
                content,
                ..
            } = block
                && let Some(why) = stale.get(tool_use_id.as_str())
                && content.len() >= MIN_ELIDED_RESULT_BYTES
            {
                let note = format!(
                    "[agent-smith: an earlier read, elided to fit the context window: {why}.]"
                );
                size = size.saturating_sub(content.len()) + note.len();
                *content = note;
                trimmed.results += 1;
            }
        }

        for block in older.iter_mut().flat_map(|m| m.content.iter_mut()) {
            if size <= target {
                return (trimmed, size);
            }
            if matches!(block, ContentBlock::Image { .. }) {
                let note =
                    "[agent-smith: an attached image was removed to fit the context window.]";
                size = size.saturating_sub(IMAGE_BYTES) + note.len();
                *block = ContentBlock::Text { text: note.into() };
                trimmed.images += 1;
                continue;
            }
            if let ContentBlock::ToolResult { content, .. } = block
                && content.len() >= MIN_ELIDED_RESULT_BYTES
            {
                let note = format!(
                    "[agent-smith: output elided to fit the context window (it was {} lines, {} bytes). \
                     Call the tool again if you need it.]",
                    content.lines().count(),
                    content.len()
                );
                size = size.saturating_sub(content.len()) + note.len();
                *content = note;
                trimmed.results += 1;
            }
        }

        for block in older.iter_mut().flat_map(|m| m.content.iter_mut()) {
            if size <= target {
                return (trimmed, size);
            }
            if let ContentBlock::ToolUse { input, .. } = block
                && let serde_json::Value::Object(map) = input
            {
                let mut changed = false;
                for val in map.values_mut() {
                    if let serde_json::Value::String(s) = val
                        && s.len() >= MIN_ELIDED_RESULT_BYTES
                    {
                        let old_len = s.len();
                        let note = format!(
                            "[agent-smith: tool input elided to fit the context window ({old_len} bytes).]"
                        );
                        size = size.saturating_sub(old_len) + note.len();
                        *s = note;
                        changed = true;
                    }
                }
                if changed {
                    trimmed.inputs += 1;
                }
            }
        }

        for block in older.iter_mut().flat_map(|m| m.content.iter_mut()) {
            if size <= target {
                break;
            }
            if let ContentBlock::Text { text } = block
                && text.len() > MAX_OLD_TEXT_BYTES
            {
                let cut = smith_util::floor_char_boundary(text, MAX_OLD_TEXT_BYTES / 2);
                let note = format!(
                    "\n[agent-smith: the rest ({} bytes) was elided to fit the context window.]",
                    text.len() - cut
                );
                size = size.saturating_sub(text.len() - cut) + note.len();
                text.truncate(cut);
                text.push_str(&note);
                trimmed.texts += 1;
            }
        }

        // Last, because some providers refuse a conversation without it. The signatures of tool calls stay:
        // they are short, and the calls they belong to stay too.
        for block in older.iter_mut().flat_map(|m| m.content.iter_mut()) {
            if size <= target {
                break;
            }
            if let ContentBlock::ChatFields(fields) = block
                && !fields.message.is_empty()
            {
                let before = fields.bytes();
                fields.message.clear();
                size = size.saturating_sub(before - fields.bytes());
                trimmed.reasoning += 1;
            }
        }
        (trimmed, size)
    }
}

/// Approximate size of a request in bytes: what the tokenizer will see, give or take framing.
/// The `read_file` calls in `messages` whose result is out of date, by call id, with why: the file was changed
/// by a later successful `edit_file` or `write_file`, or read again whole or over the same lines.
fn stale_reads(messages: &[Message]) -> std::collections::HashMap<String, &'static str> {
    use std::collections::HashMap;
    let failed: std::collections::HashSet<&str> = messages
        .iter()
        .flat_map(|m| &m.content)
        .filter_map(|b| match b {
            ContentBlock::ToolResult {
                tool_use_id,
                is_error: true,
                ..
            } => Some(tool_use_id.as_str()),
            _ => None,
        })
        .collect();
    let path_of = |input: &serde_json::Value| {
        input
            .get("path")
            .and_then(serde_json::Value::as_str)
            .map(|p| p.trim_start_matches("./").to_owned())
    };
    // The lines a read asked for: `offset` and `limit`.
    type Lines = (Option<u64>, Option<u64>);
    // Each file's reads not yet out of date: call id and lines.
    let mut reads: HashMap<String, Vec<(String, Lines)>> = HashMap::new();
    let mut stale = HashMap::new();
    for block in messages.iter().flat_map(|m| &m.content) {
        let ContentBlock::ToolUse { id, name, input } = block else {
            continue;
        };
        let Some(path) = path_of(input) else {
            continue;
        };
        match name.as_str() {
            "read_file" => {
                let range = (
                    input.get("offset").and_then(serde_json::Value::as_u64),
                    input.get("limit").and_then(serde_json::Value::as_u64),
                );
                let earlier = reads.entry(path).or_default();
                earlier.retain(|(earlier_id, earlier_range)| {
                    let covered = range == (None, None) || *earlier_range == range;
                    if covered {
                        stale.insert(earlier_id.clone(), "the file was read again later");
                    }
                    !covered
                });
                earlier.push((id.clone(), range));
            }
            "edit_file" | "write_file" if !failed.contains(id.as_str()) => {
                for (earlier_id, _) in reads.remove(&path).unwrap_or_default() {
                    stale.insert(earlier_id, "the file was changed later");
                }
            }
            _ => {}
        }
    }
    stale
}

pub(crate) fn request_bytes(system: &str, tools: &[ToolDef], messages: &[Message]) -> usize {
    let tools: usize = tools.iter().map(tool_bytes).sum();
    system.len() + tools + messages.iter().map(message_bytes).sum::<usize>()
}

/// Approximate size of one tool definition in bytes.
pub(crate) fn tool_bytes(t: &ToolDef) -> usize {
    t.name.len() + t.description.len() + t.input_schema.to_string().len()
}

fn message_bytes(m: &Message) -> usize {
    MESSAGE_OVERHEAD_BYTES + m.content.iter().map(block_bytes).sum::<usize>()
}

/// Approximate size of one content block in bytes (without the message's own framing).
pub(crate) fn block_bytes(b: &ContentBlock) -> usize {
    match b {
        ContentBlock::Text { text } => text.len(),
        ContentBlock::ToolUse { id, name, input } => {
            id.len() + name.len() + input.to_string().len()
        }
        ContentBlock::ToolResult {
            tool_use_id,
            content,
            ..
        } => tool_use_id.len() + content.len(),
        ContentBlock::Image { .. } => IMAGE_BYTES,
        ContentBlock::Thinking {
            thinking,
            signature,
        } => thinking.len() + signature.len(),
        ContentBlock::RedactedThinking { data } => data.len(),
        ContentBlock::Reasoning { item } => item.to_string().len(),
        ContentBlock::ChatFields(fields) => fields.bytes(),
    }
}

/// Bytes a message adds on top of its blocks (roles and framing).
pub(crate) const fn message_overhead() -> usize {
    MESSAGE_OVERHEAD_BYTES
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use smith_providers::Role;

    use super::*;

    fn result(id: &str, bytes: usize) -> ContentBlock {
        ContentBlock::ToolResult {
            tool_use_id: id.into(),
            content: "x".repeat(bytes),
            is_error: false,
        }
    }

    fn history() -> Vec<Message> {
        let call = |id: &str| Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: id.into(),
                name: "read_file".into(),
                input: json!({"path": id}),
            }],
        };
        vec![
            Message::user_text("the question"),
            call("a"),
            Message {
                role: Role::User,
                content: vec![result("a", 40_000)],
            },
            call("b"),
            Message {
                role: Role::User,
                content: vec![result("b", 100)],
            },
            call("c"),
            Message {
                role: Role::User,
                content: vec![result("c", 40_000)],
            },
        ]
    }

    #[test]
    fn budget_reserves_output_and_margin() {
        let b = ContextBudget::new(32_768, 8192);
        assert_eq!(b.input_budget(), 32_768 - 8192 - 1638);
        // A huge max_output_tokens can't eat the whole window.
        let b = ContextBudget::new(8192, 100_000);
        assert_eq!(b.input_budget(), 8192 - 2048 - 409);
    }

    #[test]
    fn calibration_is_bounded() {
        let mut b = ContextBudget::new(32_768, 8192);
        assert_eq!(b.tokens(3500), 1000);
        b.observe(45_000, 10_000);
        assert_eq!(b.tokens(4500), 1000);
        b.observe(100_000, 1000); // a server that under-reports (or truncated)
        assert_eq!(b.tokens(5000), 1000, "capped at 5 bytes a token");
        b.observe(10, 0); // not reported
        assert_eq!(b.tokens(5000), 1000);
    }

    #[test]
    fn make_room_elides_oldest_results_first_and_keeps_the_last_message() {
        let b = ContextBudget::new(20_000, 4000); // budget 15_000 tokens, target ~39 KB
        let mut messages = history();
        let bytes = request_bytes("", &[], &messages);
        assert!(b.tokens(bytes) > b.input_budget() / 2);
        let (trimmed, size) = b.make_room(&mut messages, bytes);
        assert_eq!(
            trimmed,
            Trimmed {
                results: 1,
                inputs: 0,
                texts: 0,
                images: 0,
                reasoning: 0
            }
        );
        assert_eq!(size, request_bytes("", &[], &messages));
        let ContentBlock::ToolResult { content, .. } = &messages[2].content[0] else {
            panic!()
        };
        assert!(
            content.contains("elided") && content.contains("40000 bytes"),
            "{content}"
        );
        let ContentBlock::ToolResult { content, .. } = &messages[6].content[0] else {
            panic!()
        };
        assert_eq!(content.len(), 40_000, "the newest results stay");
        assert_eq!(messages[0], Message::user_text("the question"));
    }

    #[test]
    fn reads_of_changed_or_reread_files_go_first() {
        let tool = |id: &str, name: &str, input: serde_json::Value| Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: id.into(),
                name: name.into(),
                input,
            }],
        };
        let user = |block: ContentBlock| Message {
            role: Role::User,
            content: vec![block],
        };
        let mut messages = vec![
            Message::user_text("the question"),
            // The oldest read, still current: it would go first by age.
            tool("old", "read_file", json!({"path": "other.rs"})),
            user(result("old", 20_000)),
            tool("edited", "read_file", json!({"path": "./a.rs"})),
            user(result("edited", 20_000)),
            tool("e1", "edit_file", json!({"path": "a.rs"})),
            user(result("e1", 10)),
            tool(
                "first",
                "read_file",
                json!({"path": "b.rs", "offset": 1, "limit": 50}),
            ),
            user(result("first", 20_000)),
            tool(
                "again",
                "read_file",
                json!({"path": "b.rs", "offset": 1, "limit": 50}),
            ),
            user(result("again", 20_000)),
            // Another part of the file: not covered by the first read.
            tool("part", "read_file", json!({"path": "b.rs", "offset": 400})),
            user(result("part", 20_000)),
            tool("failed", "read_file", json!({"path": "c.rs"})),
            user(result("failed", 20_000)),
            tool("e2", "edit_file", json!({"path": "c.rs"})),
            user(ContentBlock::ToolResult {
                tool_use_id: "e2".into(),
                content: "no match".into(),
                is_error: true,
            }),
            Message::user_text("last"),
        ];
        let b = ContextBudget::new(40_000, 4000);
        let bytes = request_bytes("", &[], &messages);
        let (trimmed, _) = b.make_room(&mut messages, bytes);
        let content = |i: usize| match &messages[i].content[0] {
            ContentBlock::ToolResult { content, .. } => content.clone(),
            other => panic!("{other:?}"),
        };
        assert_eq!(trimmed.results, 2, "two stale reads were enough");
        assert!(
            content(4).contains("the file was changed later"),
            "{}",
            content(4)
        );
        assert!(
            content(8).contains("the file was read again later"),
            "{}",
            content(8)
        );
        assert_eq!(content(2).len(), 20_000, "the oldest current read stays");
        assert_eq!(content(10).len(), 20_000);
        assert_eq!(content(12).len(), 20_000, "another part of the file");
        assert_eq!(content(14).len(), 20_000, "a failed edit changed nothing");
    }

    #[test]
    fn make_room_shortens_long_old_texts_when_results_are_not_enough() {
        let b = ContextBudget::new(4000, 500); // target ~8.8 KB
        let mut messages = vec![
            Message::user_text("y".repeat(20_000)),
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Text { text: "ok".into() }],
            },
            Message::user_text("new question"),
        ];
        let bytes = request_bytes("", &[], &messages);
        let (trimmed, size) = b.make_room(&mut messages, bytes);
        assert_eq!(trimmed.texts, 1);
        assert!(size < 2000, "{size}");
        assert_eq!(messages[2], Message::user_text("new question"));
    }

    /// Old reasoning goes only when nothing else is left to trim, and tool calls keep their signatures.
    #[test]
    fn make_room_drops_old_reasoning_last() {
        let fields = || {
            let mut fields = smith_providers::ChatFields::default();
            fields
                .message
                .insert("reasoning_content".into(), json!("r".repeat(20_000)));
            fields.calls.insert("c1".into(), json!({"sig": "s"}));
            fields
        };
        let b = ContextBudget::new(4000, 500); // target ~8.8 KB
        let mut messages = vec![
            Message::user_text("question"),
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::ChatFields(fields())],
            },
            Message::user_text("new question"),
        ];
        let bytes = request_bytes("", &[], &messages);
        let (trimmed, size) = b.make_room(&mut messages, bytes);
        assert_eq!(trimmed.reasoning, 1);
        assert_eq!(size, request_bytes("", &[], &messages));
        let ContentBlock::ChatFields(left) = &messages[1].content[0] else {
            panic!("{messages:?}")
        };
        assert!(left.message.is_empty());
        assert_eq!(left.calls, fields().calls);
    }

    #[test]
    fn result_cap_shares_half_the_budget() {
        let b = ContextBudget::new(32_768, 8192);
        assert_eq!(b.result_cap(1), (22_938.0 * 3.5) as usize / 2);
        assert_eq!(b.result_cap(1000), MIN_RESULT_CAP_BYTES);
    }
}
