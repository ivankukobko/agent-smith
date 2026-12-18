use std::sync::Arc;

use futures_util::future::BoxFuture;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;
use smith_policy::ToolKind;

use crate::{
    Activity, CallSummary, Tool, ToolError, ToolResult, Workspace, blocking, clip_line, parse_args,
    schema_of, str_arg,
};

const DEFAULT_LIMIT: usize = 2000;
const MAX_LIMIT: usize = 4000;
const MAX_LINE_CHARS: usize = 2000;

#[derive(Debug, Deserialize, JsonSchema)]
struct Args {
    /// File path, relative to the workspace root (absolute paths inside the workspace also work).
    path: String,
    /// 1-based line to start from. Default 1.
    offset: Option<usize>,
    /// Maximum number of lines. Default 2000.
    limit: Option<usize>,
}

#[derive(Debug)]
pub struct ReadFile;

impl Tool for ReadFile {
    fn name(&self) -> &'static str {
        "read_file"
    }

    fn description(&self) -> &'static str {
        "Read a text file from the workspace. Output lines are prefixed with their line number and a tab. \
         Use offset/limit to page through long files."
    }

    fn input_schema(&self) -> Value {
        schema_of::<Args>()
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Read
    }

    fn call(&self, ws: Arc<Workspace>, input: Value) -> BoxFuture<'static, ToolResult> {
        let args = parse_args::<Args>(input);
        blocking(move || read_file(&ws, args?))
    }

    fn summarize(&self, input: &Value) -> CallSummary {
        let path = str_arg(input, "path");
        let lines = match (
            input.get("offset").and_then(Value::as_u64),
            input.get("limit").and_then(Value::as_u64),
        ) {
            (Some(o), Some(l)) => format!(" (lines {o}-{})", o.saturating_add(l.saturating_sub(1))),
            (Some(o), None) => format!(" (from line {o})"),
            (None, Some(l)) => format!(" (first {l} lines)"),
            (None, None) => String::new(),
        };
        CallSummary::new(
            format!("Read {}{lines}", path.unwrap_or("file")),
            Activity::Read,
        )
        .path(path)
    }

    fn arg_aliases(&self) -> &'static [(&'static str, &'static str)] {
        &crate::PATH_ALIASES
    }
}

fn read_file(ws: &Workspace, args: Args) -> ToolResult {
    let rel = ws.relative(&args.path)?;
    let text = ws.read_current(&rel)?;
    let total = text.lines().count();
    if total == 0 {
        ws.note_seen(&rel, &text);
        return Ok(format!("({} is empty)", Workspace::display(&rel)));
    }
    let start = args.offset.unwrap_or(1).max(1);
    if start > total {
        return Err(ToolError::InvalidInput(format!(
            "offset {start} is past the end of the file ({total} lines)"
        )));
    }
    ws.note_seen(&rel, &text);
    let limit = args.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let mut out = String::new();
    for (i, line) in text.lines().enumerate().skip(start - 1).take(limit) {
        out.push_str(&format!(
            "{:>6}\t{}\n",
            i + 1,
            clip_line(line, MAX_LINE_CHARS)
        ));
    }
    let end = (start - 1).saturating_add(limit).min(total);
    if start > 1 || end < total {
        out.push_str(&format!("(lines {start}-{end} of {total}"));
        if end < total {
            out.push_str(&format!("; continue with offset {}", end + 1));
        }
        out.push_str(")\n");
    }
    Ok(out)
}
