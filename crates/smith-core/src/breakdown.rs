//! What fills the model's context window, by category: the data behind `/context` and the side panel.
//!
//! Nothing here asks a provider anything. Each part is a byte count of what the next request would carry,
//! turned into tokens with the bytes-per-token figure the session learned from the provider's own counts, so the
//! parts are an estimate (`calibrated` says whether the provider has had a say yet). They are not scaled to the
//! last reported total: that count belongs to the request as it was sent, and the history has grown since (the
//! reply, the tool results), so scaling to it would be wrong more often than not. The calibration already
//! carries the tokenizer's density over, and `reported` is there to compare.

use std::collections::HashMap;

use smith_providers::{ContentBlock, Message, Role, ToolDef};

use crate::context::{
    ContextBudget, INITIAL_BYTES_PER_TOKEN, block_bytes, message_overhead, tool_bytes,
};
use crate::prompt::split_agents_md;

/// Tool results listed as items: the largest ones.
const MAX_RESULT_ITEMS: usize = 20;

/// A kind of thing in the context window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartKind {
    /// The fixed guidance, the environment and the notes the session adds.
    SystemPrompt,
    /// The project's `AGENTS.md` or `CLAUDE.md`.
    ProjectInstructions,
    /// Definitions of smith's own tools (and the model-callable ones it adds: `subagent`, `tool_search`).
    Tools,
    /// Definitions of MCP tools.
    McpTools,
    /// The `skill` tool, whose description lists the skills.
    Skills,
    /// What the user wrote, and what smith attached to it (files, `!command` output, notes).
    Prompts,
    /// The model's text and reasoning.
    Replies,
    /// The model's tool calls.
    ToolCalls,
    /// What tools returned: the only part old-output eliding and `/compact` shrink without touching what
    /// anyone wrote.
    ToolResults,
    Images,
    /// Tools the model hasn't loaded with `tool_search`: not sent, so not part of what is used.
    DeferredTools,
}

impl PartKind {
    /// Whether this is part of the conversation, rather than of what each request starts with.
    pub fn is_message(self) -> bool {
        matches!(
            self,
            Self::Prompts | Self::Replies | Self::ToolCalls | Self::ToolResults | Self::Images
        )
    }
}

/// One thing inside a part: a tool, or one tool result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextItem {
    pub name: String,
    pub tokens: u64,
    /// The message it is in, for a tool result.
    pub message: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextPart {
    pub kind: PartKind,
    pub tokens: u64,
    /// Largest first.
    pub items: Vec<ContextItem>,
}

impl ContextPart {
    /// MCP tools added up by server (the part of a tool's name before `__`), largest first.
    pub fn by_server(&self) -> Vec<ContextItem> {
        let mut servers: Vec<ContextItem> = Vec::new();
        for item in &self.items {
            let server = item.name.split_once("__").map_or(&*item.name, |(s, _)| s);
            match servers.iter_mut().find(|s| s.name == server) {
                Some(found) => found.tokens += item.tokens,
                None => servers.push(ContextItem {
                    name: server.to_owned(),
                    tokens: item.tokens,
                    message: None,
                }),
            }
        }
        servers.sort_by(|a, b| b.tokens.cmp(&a.tokens).then_with(|| a.name.cmp(&b.name)));
        servers
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ContextBreakdown {
    /// The model's context window, when known; without it there is no free space and no percentage.
    pub window: Option<u64>,
    /// The provider's input token count for the last request, when it reported one.
    pub reported: Option<u64>,
    /// Whether the provider has reported a count, so the bytes-per-token figure is learned and not the first
    /// guess.
    pub calibrated: bool,
    /// What the next request would carry, largest category first within the order of [`PartKind`]; a part with
    /// nothing in it is left out.
    pub parts: Vec<ContextPart>,
    /// The tokens of `parts`.
    pub used: u64,
    /// What is kept back for the answer and as a safety margin.
    pub reserved: u64,
    /// The tokens at which the conversation is compacted before the next prompt, if automatic compaction is on.
    pub compact_at: Option<u64>,
    /// Tools not sent until `tool_search` loads them: listed for information, not in `used`.
    pub deferred: ContextPart,
}

impl ContextBreakdown {
    pub fn part(&self, kind: PartKind) -> Option<&ContextPart> {
        self.parts.iter().find(|p| p.kind == kind)
    }

    /// What is left of the window after what is used and what is reserved.
    pub fn free(&self) -> Option<u64> {
        self.window
            .map(|w| w.saturating_sub(self.reserved).saturating_sub(self.used))
    }

    /// `tokens` as a whole percent of the window.
    pub fn percent(&self, tokens: u64) -> Option<u64> {
        self.window
            .filter(|w| *w > 0)
            .map(|w| tokens.saturating_mul(100) / w)
    }
}

/// How a tool definition is counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToolClass {
    Builtin,
    Mcp,
    Skill,
}

/// What a breakdown is made of.
pub(crate) struct Inputs<'a> {
    pub system: &'a str,
    /// The tool definitions the next request carries, and how each is counted.
    pub tools: &'a [(ToolDef, ToolClass)],
    /// The ones it doesn't.
    pub deferred: &'a [ToolDef],
    pub messages: &'a [Message],
    pub budget: Option<&'a ContextBudget>,
    /// The last request's input tokens; 0 when none was reported.
    pub reported: u64,
    /// Compact automatically at this percent of the input budget.
    pub auto_compact_at: Option<u8>,
}

pub(crate) fn breakdown(i: &Inputs) -> ContextBreakdown {
    let bytes_per_token = i
        .budget
        .map_or(INITIAL_BYTES_PER_TOKEN, ContextBudget::bytes_per_token);
    let tokens = |bytes: usize| (bytes as f64 / bytes_per_token).ceil() as u64;
    let part = |kind: PartKind, bytes: usize, items: Vec<ContextItem>| ContextPart {
        kind,
        tokens: tokens(bytes),
        items,
    };
    let tool_items = |defs: &[&ToolDef]| {
        let mut items: Vec<ContextItem> = defs
            .iter()
            .map(|t| ContextItem {
                name: t.name.clone(),
                tokens: tokens(tool_bytes(t)),
                message: None,
            })
            .collect();
        items.sort_by(|a, b| b.tokens.cmp(&a.tokens).then_with(|| a.name.cmp(&b.name)));
        items
    };

    let (system_bytes, agents_bytes) = split_agents_md(i.system);
    let of_class = |class: ToolClass| -> Vec<&ToolDef> {
        i.tools
            .iter()
            .filter(|(_, c)| *c == class)
            .map(|(t, _)| t)
            .collect()
    };
    let mut parts = vec![
        part(PartKind::SystemPrompt, system_bytes, Vec::new()),
        part(PartKind::ProjectInstructions, agents_bytes, Vec::new()),
    ];
    for (kind, class) in [
        (PartKind::Tools, ToolClass::Builtin),
        (PartKind::McpTools, ToolClass::Mcp),
        (PartKind::Skills, ToolClass::Skill),
    ] {
        let defs = of_class(class);
        let bytes = defs.iter().map(|t| tool_bytes(t)).sum();
        parts.push(part(kind, bytes, tool_items(&defs)));
    }

    // The conversation, block by block. A message's own framing goes with its first block.
    let mut by_kind: HashMap<usize, usize> = HashMap::new();
    let order = [
        PartKind::Prompts,
        PartKind::Replies,
        PartKind::ToolCalls,
        PartKind::ToolResults,
        PartKind::Images,
    ];
    let slot = |kind: PartKind| order.iter().position(|k| *k == kind).unwrap_or(0);
    let names: HashMap<&str, &str> = i
        .messages
        .iter()
        .flat_map(|m| &m.content)
        .filter_map(|b| match b {
            ContentBlock::ToolUse { id, name, .. } => Some((id.as_str(), name.as_str())),
            _ => None,
        })
        .collect();
    let mut results: Vec<(usize, String, usize)> = Vec::new();
    for (index, message) in i.messages.iter().enumerate() {
        for (n, block) in message.content.iter().enumerate() {
            let kind = match (message.role, block) {
                (_, ContentBlock::ToolResult { .. }) => PartKind::ToolResults,
                (_, ContentBlock::ToolUse { .. }) => PartKind::ToolCalls,
                (_, ContentBlock::Image { .. }) => PartKind::Images,
                (Role::User, _) => PartKind::Prompts,
                (_, _) => PartKind::Replies,
            };
            let mut bytes = block_bytes(block);
            if n == 0 {
                bytes += message_overhead();
            }
            *by_kind.entry(slot(kind)).or_default() += bytes;
            if let ContentBlock::ToolResult { tool_use_id, .. } = block {
                let name = names.get(tool_use_id.as_str()).copied().unwrap_or("tool");
                results.push((bytes, name.to_owned(), index));
            }
        }
        if message.content.is_empty() {
            *by_kind.entry(slot(PartKind::Prompts)).or_default() += message_overhead();
        }
    }
    results.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.2.cmp(&b.2)));
    results.truncate(MAX_RESULT_ITEMS);
    for kind in order {
        let bytes = by_kind.get(&slot(kind)).copied().unwrap_or(0);
        let items = if kind == PartKind::ToolResults {
            results
                .iter()
                .map(|(bytes, name, index)| ContextItem {
                    name: name.clone(),
                    tokens: tokens(*bytes),
                    message: Some(*index),
                })
                .collect()
        } else {
            Vec::new()
        };
        parts.push(part(kind, bytes, items));
    }
    parts.retain(|p| p.tokens > 0);
    let used = parts.iter().map(|p| p.tokens).sum();

    let deferred_defs: Vec<&ToolDef> = i.deferred.iter().collect();
    let deferred = part(
        PartKind::DeferredTools,
        deferred_defs.iter().map(|t| tool_bytes(t)).sum(),
        tool_items(&deferred_defs),
    );
    ContextBreakdown {
        window: i.budget.map(ContextBudget::window),
        reported: (i.reported > 0).then_some(i.reported),
        calibrated: i.budget.is_some_and(ContextBudget::calibrated),
        parts,
        used,
        reserved: i
            .budget
            .map_or(0, |b| b.window().saturating_sub(b.input_budget())),
        compact_at: i
            .budget
            .zip(i.auto_compact_at)
            .map(|(b, at)| b.input_budget() * u64::from(at) / 100),
        deferred,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn def(name: &str, description: &str) -> ToolDef {
        ToolDef {
            name: name.into(),
            description: description.into(),
            input_schema: json!({"type": "object"}),
        }
    }

    fn call(id: &str, tool: &str) -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: id.into(),
                name: tool.into(),
                input: json!({"path": "a"}),
            }],
        }
    }

    fn result(id: &str, bytes: usize) -> Message {
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: id.into(),
                content: "x".repeat(bytes),
                is_error: false,
            }],
        }
    }

    fn inputs<'a>(
        system: &'a str,
        tools: &'a [(ToolDef, ToolClass)],
        messages: &'a [Message],
        budget: Option<&'a ContextBudget>,
    ) -> Inputs<'a> {
        Inputs {
            system,
            tools,
            deferred: &[],
            messages,
            budget,
            reported: 0,
            auto_compact_at: None,
        }
    }

    #[test]
    fn each_kind_of_thing_is_counted_in_its_own_part() {
        let system = format!(
            "{}\nProject instructions from AGENTS.md (written by the project's maintainers):\n<agents_md>\n{}\n</agents_md>\n",
            "s".repeat(700),
            "a".repeat(350)
        );
        let tools = [
            (def("read_file", &"d".repeat(100)), ToolClass::Builtin),
            (def("github__get_issue", &"d".repeat(700)), ToolClass::Mcp),
            (def("github__list_prs", &"d".repeat(300)), ToolClass::Mcp),
            (def("fs__read", &"d".repeat(100)), ToolClass::Mcp),
            (def("skill", &"d".repeat(200)), ToolClass::Skill),
        ];
        let messages = vec![
            Message::user_text("p".repeat(300)),
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Text {
                    text: "r".repeat(200),
                }],
            },
            call("a", "read_file"),
            result("a", 4000),
            call("b", "shell"),
            result("b", 1000),
            Message {
                role: Role::User,
                content: vec![ContentBlock::Image {
                    media_type: "image/png".into(),
                    data: "x".into(),
                }],
            },
        ];
        let b = breakdown(&inputs(&system, &tools, &messages, None));
        let tokens = |k| b.part(k).map(|p| p.tokens);
        for kind in [
            PartKind::SystemPrompt,
            PartKind::ProjectInstructions,
            PartKind::Tools,
            PartKind::McpTools,
            PartKind::Skills,
            PartKind::Prompts,
            PartKind::Replies,
            PartKind::ToolCalls,
            PartKind::ToolResults,
            PartKind::Images,
        ] {
            assert!(tokens(kind).is_some_and(|t| t > 0), "{kind:?}: {b:#?}");
        }
        // Each is about its own size: 4000 + 1000 bytes of results at 3.5 bytes a token.
        assert!(tokens(PartKind::ToolResults) > tokens(PartKind::Prompts));
        assert!(tokens(PartKind::McpTools) > tokens(PartKind::Tools));
        assert_eq!(b.used, b.parts.iter().map(|p| p.tokens).sum::<u64>());
        assert!(b.parts.iter().all(|p| p.kind != PartKind::DeferredTools));

        // MCP tools by server: github's two tools add up, and it is the larger.
        let servers = b.part(PartKind::McpTools).expect("mcp").by_server();
        assert_eq!(
            servers.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            ["github", "fs"]
        );
        let github = &b.part(PartKind::McpTools).expect("mcp").items;
        assert_eq!(servers[0].tokens, github[0].tokens + github[1].tokens);

        // The tool results are listed largest first, under the tool that made each.
        let items = &b.part(PartKind::ToolResults).expect("results").items;
        assert_eq!(
            items
                .iter()
                .map(|i| (i.name.as_str(), i.message))
                .collect::<Vec<_>>(),
            [("read_file", Some(3)), ("shell", Some(5))]
        );
    }

    #[test]
    fn the_estimate_matches_the_size_the_session_sends() {
        let system = "s".repeat(1000);
        let tools = [(def("read_file", &"d".repeat(500)), ToolClass::Builtin)];
        let messages = vec![
            Message::user_text("hi"),
            call("a", "read_file"),
            result("a", 3000),
        ];
        let budget = ContextBudget::new(32_768, 4096);
        let b = breakdown(&inputs(&system, &tools, &messages, Some(&budget)));
        let sent = crate::context::request_bytes(&system, &[tools[0].0.clone()], &messages);
        // One rounding up per part at most.
        let whole = budget.tokens(sent);
        assert!(
            b.used >= whole && b.used <= whole + b.parts.len() as u64,
            "{} vs {whole}",
            b.used
        );
    }

    #[test]
    fn without_a_window_there_is_no_free_space_and_no_percentage() {
        let b = breakdown(&inputs("system", &[], &[], None));
        assert_eq!(b.window, None);
        assert_eq!((b.free(), b.percent(100), b.compact_at), (None, None, None));
        assert_eq!(b.reserved, 0);
        assert!(!b.calibrated);
        assert_eq!(b.parts.len(), 1, "only the system prompt: {b:#?}");
    }

    #[test]
    fn a_window_gives_free_space_reserve_and_the_compaction_mark() {
        let budget = ContextBudget::new(10_000, 1000);
        let system = "s".repeat(3500);
        let mut i = inputs(&system, &[], &[], Some(&budget));
        i.auto_compact_at = Some(80);
        i.reported = 1234;
        let b = breakdown(&i);
        assert_eq!(b.window, Some(10_000));
        // 1000 for the answer and 5% margin.
        assert_eq!(b.reserved, 1500);
        assert_eq!(b.used, 1000);
        assert_eq!(b.free(), Some(10_000 - 1500 - 1000));
        assert_eq!(b.percent(b.used), Some(10));
        assert_eq!(b.compact_at, Some(8500 * 80 / 100));
        assert_eq!(b.reported, Some(1234));
    }

    #[test]
    fn calibration_shows_once_the_provider_has_counted() {
        let mut budget = ContextBudget::new(10_000, 1000);
        assert!(!breakdown(&inputs("s", &[], &[], Some(&budget))).calibrated);
        budget.observe(8000, 2000);
        let b = breakdown(&inputs(&"s".repeat(4000), &[], &[], Some(&budget)));
        assert!(b.calibrated);
        // 4 bytes a token now, not 3.5.
        assert_eq!(b.used, 1000);
    }

    #[test]
    fn deferred_tools_are_listed_and_not_counted() {
        let deferred = [def("github__big", &"d".repeat(900)), def("fs__small", "x")];
        let mut i = inputs("system", &[], &[], None);
        i.deferred = &deferred;
        let b = breakdown(&i);
        assert_eq!(b.deferred.items.len(), 2);
        assert_eq!(b.deferred.items[0].name, "github__big");
        assert!(b.deferred.tokens > 200);
        assert_eq!(
            b.used,
            b.part(PartKind::SystemPrompt).expect("system").tokens
        );
    }

    #[test]
    fn only_the_largest_tool_results_are_itemized() {
        let mut messages = Vec::new();
        for n in 0..30 {
            let id = format!("c{n}");
            messages.push(call(&id, "read_file"));
            messages.push(result(&id, 1000 + n * 10));
        }
        let b = breakdown(&inputs("", &[], &messages, None));
        let items = &b.part(PartKind::ToolResults).expect("results").items;
        assert_eq!(items.len(), MAX_RESULT_ITEMS);
        assert!(items.windows(2).all(|w| w[0].tokens >= w[1].tokens));
        // The total still counts all thirty.
        assert!(
            b.part(PartKind::ToolResults).expect("results").tokens
                > items.iter().map(|i| i.tokens).sum()
        );
    }
}
