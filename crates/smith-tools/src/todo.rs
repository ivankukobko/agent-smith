//! `todo_write`: the model's to-do list for multi-step work, which frontends show. The tool only checks and
//! acknowledges the list; the list itself lives in the conversation (the latest call), so resuming, rewinding
//! and forking a conversation bring the matching list back with no state here.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use smith_policy::ToolKind;

use crate::{Activity, CallSummary, Tool, ToolError, ToolResult, Workspace};

/// The tool's name, for frontends and the session to recognise its calls.
pub const TODO_TOOL: &str = "todo_write";

const MAX_ITEMS: usize = 50;
const MAX_ITEM_CHARS: usize = 300;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    #[default]
    #[serde(alias = "todo", alias = "not_started")]
    Pending,
    #[serde(alias = "in-progress", alias = "active", alias = "doing")]
    InProgress,
    #[serde(alias = "done", alias = "complete", alias = "finished")]
    Completed,
}

/// One item of the list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Todo {
    /// What to do, as a short imperative ("Add the config option").
    // Small models often name it after the schema's "description" or call it a task or title.
    #[serde(
        alias = "description",
        alias = "task",
        alias = "title",
        alias = "text",
        alias = "step"
    )]
    pub content: String,
    /// pending, in_progress or completed. Missing: pending.
    #[serde(default)]
    pub status: TodoStatus,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct Args {
    /// The whole list, in order. It replaces the previous one.
    todos: Vec<Todo>,
}

/// The list in a `todo_write` call's input, checked.
pub fn parse_todos(input: &Value) -> Result<Vec<Todo>, ToolError> {
    let mut input = input.clone();
    // Small models often send the items as plain strings; in one Gemma eval, 17 of 59 failed calls. Each is
    // read as a pending item, while the schema keeps asking for objects.
    if let Some(items) = input.get_mut("todos").and_then(Value::as_array_mut) {
        for item in items {
            if let Value::String(text) = item {
                *item = serde_json::json!({ "content": std::mem::take(text) });
            }
        }
    }
    let args: Args = serde_json::from_value(input).map_err(|e| {
        ToolError::InvalidInput(format!(
            "{e}. Expected {{\"todos\": [{{\"content\": \"what to do\", \"status\": \"pending\" | \
             \"in_progress\" | \"completed\"}}]}}"
        ))
    })?;
    if args.todos.len() > MAX_ITEMS {
        return Err(ToolError::InvalidInput(format!(
            "{} items; keep the list to {MAX_ITEMS} or fewer",
            args.todos.len()
        )));
    }
    let mut todos = args.todos;
    for todo in &mut todos {
        let content = todo
            .content
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if content.is_empty() {
            return Err(ToolError::InvalidInput("an item has no content".into()));
        }
        todo.content = if content.chars().count() > MAX_ITEM_CHARS {
            content.chars().take(MAX_ITEM_CHARS).collect::<String>() + "…"
        } else {
            content
        };
    }
    Ok(todos)
}

/// "2/5 done".
pub fn todo_progress(todos: &[Todo]) -> String {
    let done = todos
        .iter()
        .filter(|t| t.status == TodoStatus::Completed)
        .count();
    format!("{done}/{} done", todos.len())
}

/// What the model gets back: the progress and the next step, which keeps it on track.
fn acknowledge(todos: &[Todo]) -> String {
    let next = todos
        .iter()
        .find(|t| t.status == TodoStatus::InProgress)
        .or_else(|| todos.iter().find(|t| t.status == TodoStatus::Pending));
    match next {
        Some(t) => format!(
            "to-do list saved ({}); next: {}",
            todo_progress(todos),
            t.content
        ),
        None if todos.is_empty() => "to-do list cleared".to_owned(),
        None => format!("to-do list saved ({})", todo_progress(todos)),
    }
}

#[derive(Debug)]
pub struct TodoWrite;

impl Tool for TodoWrite {
    fn name(&self) -> &'static str {
        TODO_TOOL
    }

    fn description(&self) -> &'static str {
        "Keep a to-do list for work with several steps; the user sees it beside the conversation. Send the \
         whole list each time: it replaces the previous one. Mark an item in_progress when you start it and \
         completed as soon as it is done, and add items you discover along the way. Skip it for a simple \
         request that takes one or two steps."
    }

    fn input_schema(&self) -> Value {
        crate::schema_of::<Args>()
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Read
    }

    fn call(&self, _ws: Arc<Workspace>, input: Value) -> BoxFuture<'static, ToolResult> {
        let result = parse_todos(&input).map(|todos| acknowledge(&todos));
        Box::pin(std::future::ready(result))
    }

    fn summarize(&self, input: &Value) -> CallSummary {
        let title = match parse_todos(input) {
            Ok(todos) if !todos.is_empty() => format!("To-do list: {}", todo_progress(&todos)),
            _ => "To-do list".to_owned(),
        };
        CallSummary::new(title, Activity::Other)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn checks_the_list_and_accepts_common_status_spellings() {
        let todos = parse_todos(&json!({"todos": [
            {"content": "  read   the code ", "status": "done"},
            {"content": "fix it", "status": "in-progress"},
            {"content": "test it", "status": "pending"},
        ]}))
        .expect("parse");
        assert_eq!(todos[0].content, "read the code");
        assert_eq!(
            todos.iter().map(|t| t.status).collect::<Vec<_>>(),
            [
                TodoStatus::Completed,
                TodoStatus::InProgress,
                TodoStatus::Pending
            ]
        );
        assert_eq!(todo_progress(&todos), "1/3 done");
        assert!(parse_todos(&json!({"todos": [{"content": " ", "status": "pending"}]})).is_err());
        assert!(parse_todos(&json!({"todos": [{"content": "x", "status": "maybe"}]})).is_err());
        assert!(parse_todos(&json!({"items": []})).is_err());
        // As Gemma 4 sent it.
        let todos =
            parse_todos(&json!({"todos": [{"description": "name three", "status": "todo"}]}))
                .expect("parse");
        assert_eq!(todos[0].content, "name three");
        assert_eq!(todos[0].status, TodoStatus::Pending);
        let todos = parse_todos(&json!({"todos": [{"content": "no status"}]})).expect("parse");
        assert_eq!(todos[0].status, TodoStatus::Pending);
        let err = parse_todos(&json!({"todos": [{"status": "todo"}]})).expect_err("no content");
        assert!(
            err.to_string().contains(r#""content": "what to do""#),
            "{err}"
        );
    }

    #[test]
    fn items_sent_as_plain_strings_are_pending_items() {
        // As Gemma 4 sent it in the implement-todos-goal eval.
        let todos = parse_todos(&json!({"todos": [
            "Implement slugify",
            {"content": "Implement parse_duration", "status": "in_progress"},
        ]}))
        .expect("parse");
        assert_eq!(todos[0].content, "Implement slugify");
        assert_eq!(todos[0].status, TodoStatus::Pending);
        assert_eq!(todos[1].status, TodoStatus::InProgress);
        assert!(parse_todos(&json!({"todos": ["  "]})).is_err());
        assert!(parse_todos(&json!({"todos": [7]})).is_err());
    }

    #[test]
    fn the_result_names_the_next_step() {
        let list = parse_todos(&json!({"todos": [
            {"content": "a", "status": "completed"},
            {"content": "b", "status": "pending"},
        ]}))
        .expect("parse");
        assert_eq!(acknowledge(&list), "to-do list saved (1/2 done); next: b");
        assert_eq!(acknowledge(&[]), "to-do list cleared");
    }
}
