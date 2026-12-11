//! `write_file` and `edit_file`: the tools that change files. Both go through [`Workspace`], which checks
//! `write_deny` (on the path and on where symlinks lead), refuses to change files the model hasn't read or that
//! changed since, saves the original to the prompt's checkpoint and writes atomically.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;
use smith_policy::{Action, ToolKind};

use crate::{
    Activity, CallSummary, FileChange, Preview, Tool, ToolError, ToolResult, Workspace, blocking,
    blocking_preview, parse_args, schema_of, str_arg, unified_diff,
};

/// The action of a tool that changes the file at `input.path`.
fn edit_action(ws: &Workspace, input: &Value) -> Result<Action, ToolError> {
    let path = str_arg(input, "path")
        .ok_or_else(|| ToolError::InvalidInput("missing field `path`".into()))?;
    let resolved = ws.resolve_for_write(&ws.relative(path)?)?;
    Ok(Action::new(ToolKind::Edit).writing(ws.absolute(&resolved)))
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WriteArgs {
    /// File to create or overwrite, relative to the workspace root. Missing directories are created.
    path: String,
    /// The complete new content of the file.
    content: String,
}

#[derive(Debug)]
pub struct WriteFile;

impl Tool for WriteFile {
    fn name(&self) -> &'static str {
        "write_file"
    }

    fn description(&self) -> &'static str {
        "Create a file, or replace an existing file's whole content. To change part of an existing file, use \
         edit_file instead. An existing file must have been read with read_file first."
    }

    fn input_schema(&self) -> Value {
        schema_of::<WriteArgs>()
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Edit
    }

    fn action(&self, ws: &Workspace, input: &Value) -> Result<Action, ToolError> {
        edit_action(ws, input)
    }

    fn call(&self, ws: Arc<Workspace>, input: Value) -> BoxFuture<'static, ToolResult> {
        blocking(move || write_file(&ws, parse_args(input)?))
    }

    fn preview(&self, ws: Arc<Workspace>, input: Value) -> BoxFuture<'static, Option<Preview>> {
        blocking_preview(move || write_preview(&ws, input))
    }

    fn summarize(&self, input: &Value) -> CallSummary {
        let path = str_arg(input, "path");
        CallSummary::new(format!("Write {}", path.unwrap_or("file")), Activity::Edit).path(path)
    }
}

fn write_preview(ws: &Workspace, input: Value) -> Option<Preview> {
    let args: WriteArgs = parse_args(input).ok()?;
    let resolved = ws.resolve_for_write(&ws.relative(&args.path).ok()?).ok()?;
    let before = ws.read_existing(&resolved).ok()?;
    let diff = unified_diff(
        &Workspace::display(&resolved),
        before.as_deref().unwrap_or_default(),
        &args.content,
    );
    (!diff.is_empty()).then(|| Preview {
        diff,
        change: Some(FileChange {
            path: ws.absolute(&resolved),
            old: before,
            new: args.content,
        }),
    })
}

fn write_file(ws: &Workspace, args: WriteArgs) -> ToolResult {
    let resolved = ws.resolve_for_write(&ws.relative(&args.path)?)?;
    let shown = Workspace::display(&resolved);
    let before = ws.read_existing(&resolved)?;
    if let Some(current) = &before {
        ws.check_fresh(&resolved, current)?;
        if current == &args.content {
            let lines = args.content.lines().count();
            return Ok(format!("{shown} is unchanged ({lines} lines)."));
        }
    }
    ws.write_text(&resolved, &args.content)?;
    let lines = args.content.lines().count();
    Ok(match before {
        None => format!("Created {shown} ({lines} lines)."),
        Some(old) => format!(
            "Wrote {shown} ({lines} lines, was {}).",
            old.lines().count()
        ),
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
struct EditArgs {
    /// File to change, relative to the workspace root. It must have been read with read_file.
    path: String,
    /// The exact text to replace, as it appears in the file (without read_file's line-number prefixes),
    /// including indentation. Include enough surrounding lines to make it unique.
    old_string: String,
    /// The text to put in its place.
    new_string: String,
    /// Replace every occurrence instead of requiring exactly one. Default false.
    replace_all: Option<bool>,
}

#[derive(Debug)]
pub struct EditFile;

impl Tool for EditFile {
    fn name(&self) -> &'static str {
        "edit_file"
    }

    fn description(&self) -> &'static str {
        "Change part of an existing file by replacing exact text. old_string must occur exactly once unless \
         replace_all is true. Read the file with read_file first."
    }

    fn input_schema(&self) -> Value {
        schema_of::<EditArgs>()
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Edit
    }

    fn action(&self, ws: &Workspace, input: &Value) -> Result<Action, ToolError> {
        edit_action(ws, input)
    }

    fn call(&self, ws: Arc<Workspace>, input: Value) -> BoxFuture<'static, ToolResult> {
        blocking(move || edit_file(&ws, parse_args(input)?))
    }

    fn preview(&self, ws: Arc<Workspace>, input: Value) -> BoxFuture<'static, Option<Preview>> {
        blocking_preview(move || edit_preview(&ws, input))
    }

    fn summarize(&self, input: &Value) -> CallSummary {
        let path = str_arg(input, "path");
        CallSummary::new(format!("Edit {}", path.unwrap_or("file")), Activity::Edit).path(path)
    }
}

fn edit_preview(ws: &Workspace, input: Value) -> Option<Preview> {
    let args: EditArgs = parse_args(input).ok()?;
    let resolved = ws.resolve_for_write(&ws.relative(&args.path).ok()?).ok()?;
    let shown = Workspace::display(&resolved);
    let current = ws.read_existing(&resolved).ok()??;
    let (updated, _) = replaced(&current, args, &shown).ok()?;
    let diff = unified_diff(&shown, &current, &updated);
    (!diff.is_empty()).then(|| Preview {
        diff,
        change: Some(FileChange {
            path: ws.absolute(&resolved),
            old: Some(current),
            new: updated,
        }),
    })
}

fn edit_file(ws: &Workspace, args: EditArgs) -> ToolResult {
    let resolved = ws.resolve_for_write(&ws.relative(&args.path)?)?;
    let shown = Workspace::display(&resolved);
    let current = ws.read_existing(&resolved)?.ok_or_else(|| {
        ToolError::NotFound(format!(
            "{shown} does not exist; use write_file to create it"
        ))
    })?;
    ws.check_fresh(&resolved, &current)?;
    let (updated, starts) = replaced(&current, args, &shown)?;
    ws.write_text(&resolved, &updated)?;
    Ok(format!(
        "Edited {shown}: replaced {} occurrence{} (line{} {}).",
        starts.len(),
        if starts.len() == 1 { "" } else { "s" },
        if starts.len() == 1 { "" } else { "s" },
        line_list(&current, &starts)
    ))
}

/// `current` with the edit applied, and where the replaced text started.
fn replaced(current: &str, args: EditArgs, shown: &str) -> Result<(String, Vec<usize>), ToolError> {
    if args.old_string.is_empty() {
        return Err(ToolError::InvalidInput(
            "old_string is empty; to create a file use write_file".into(),
        ));
    }
    if args.old_string == args.new_string {
        return Err(ToolError::InvalidInput(
            "old_string and new_string are the same; nothing to change".into(),
        ));
    }
    // read_file shows lines without their `\r`; match CRLF files the way the model saw them,
    // normalizing `\r\n` first so we never produce `\r\r\n` or mixed LF/CRLF endings.
    let to_crlf = |s: &str| s.replace("\r\n", "\n").replace('\n', "\r\n");
    let (old, new) = if current.contains("\r\n") {
        let old = if current.contains(&args.old_string) {
            args.old_string
        } else {
            to_crlf(&args.old_string)
        };
        let new = to_crlf(&args.new_string);
        (old, new)
    } else {
        (args.old_string, args.new_string)
    };
    let starts: Vec<usize> = current.match_indices(&old).map(|(i, _)| i).collect();
    let replace_all = args.replace_all.unwrap_or(false);
    match starts.len() {
        0 => {
            return Err(ToolError::InvalidInput(format!(
                "old_string was not found in {shown}. Copy it exactly from the file, including whitespace, \
                 without read_file's line numbers"
            )));
        }
        n if n > 1 && !replace_all => {
            return Err(ToolError::InvalidInput(format!(
                "old_string occurs {n} times in {shown} (lines {}); include more surrounding text to make it \
                 unique, or set replace_all",
                line_list(current, &starts)
            )));
        }
        _ => {}
    }
    Ok((current.replace(&old, &new), starts))
}

/// 1-based line numbers of byte offsets, as "3, 17, 40".
fn line_list(text: &str, offsets: &[usize]) -> String {
    offsets
        .iter()
        .take(20)
        .map(|&i| (text[..i].matches('\n').count() + 1).to_string())
        .collect::<Vec<_>>()
        .join(", ")
}
