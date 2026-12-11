//! Subagents: a helper agent with a fresh context, for a self-contained task (the `subagent` tool).

use serde_json::{Value, json};
use smith_providers::ToolDef;

pub const SUBAGENT_TOOL: &str = "subagent";

/// Added to a subagent's system prompt.
pub(crate) const SUBAGENT_NOTE: &str = "\n\nYou are a subagent: another agent gave you this task, and only \
your final answer goes back to it (the user doesn't see it directly). Do the task with your tools, then answer \
with a concise, specific report: what you found or did, with paths, names and line numbers. Don't ask \
questions; if something is unclear, make a sensible choice and say so in the report.";

pub(crate) fn tool_def() -> ToolDef {
    ToolDef {
        name: SUBAGENT_TOOL.into(),
        description: "Hand a self-contained task to a helper agent with a fresh context. It has your tools \
(but can't start helpers itself), works on its own, and returns only its final report, so your context stays \
small. Use it for broad searches and investigations whose details you don't need to keep (\"find where X is \
handled and how\"), or a well-defined change. It doesn't see this conversation: give it everything it needs \
in `prompt`."
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "description": {"type": "string", "description": "The task in 3-6 words, shown to the user."},
                "prompt": {"type": "string", "description": "The whole task: what to do, what to report, and any context it needs."},
            },
            "required": ["description", "prompt"],
        }),
    }
}

/// The call's short description and its prompt; an error says what's missing.
pub(crate) fn parse(input: &Value) -> Result<(String, String), String> {
    let text = |key: &str| {
        input
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
    };
    let prompt = text("prompt");
    if prompt.is_empty() {
        return Err(
            "the subagent call needs `prompt`: the whole task, as the helper sees nothing else"
                .into(),
        );
    }
    let description = match text("description") {
        "" => prompt.chars().take(40).collect(),
        d => d.to_owned(),
    };
    Ok((description, prompt.to_owned()))
}
