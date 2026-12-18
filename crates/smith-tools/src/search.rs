use std::path::Path;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use globset::{GlobBuilder, GlobMatcher};
use regex::RegexBuilder;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;
use smith_policy::ToolKind;

use crate::{
    Activity, CallSummary, Tool, ToolError, ToolResult, Workspace, blocking, clip_line, parse_args,
    schema_of, str_arg,
};

const MAX_GLOB_RESULTS: usize = 500;
const DEFAULT_GREP_RESULTS: usize = 200;
const MAX_GREP_RESULTS: usize = 1000;
const MAX_MATCH_LINE_CHARS: usize = 300;

/// A pattern without `/` matches file names at any depth (`*.rs`); with `/` it matches the path relative to
/// the search directory (`src/**/*.rs`).
struct PathPattern {
    matcher: GlobMatcher,
    name_only: bool,
}

impl PathPattern {
    fn new(pattern: &str) -> Result<Self, ToolError> {
        let pattern = pattern.trim().replace('\\', "/");
        let matcher = GlobBuilder::new(&pattern)
            .literal_separator(true)
            .build()
            .map_err(|e| ToolError::InvalidInput(format!("bad glob {pattern:?}: {e}")))?
            .compile_matcher();
        Ok(Self {
            matcher,
            name_only: !pattern.contains('/'),
        })
    }

    fn matches(&self, rel_to_base: &Path) -> bool {
        if self.name_only {
            rel_to_base
                .file_name()
                .is_some_and(|n| self.matcher.is_match(n))
        } else {
            self.matcher.is_match(rel_to_base)
        }
    }
}

/// Files under `path` (default: the workspace root) that pass the pattern and aren't read-denied.
fn candidate_files(
    ws: &Workspace,
    path: Option<&str>,
    pattern: Option<&PathPattern>,
) -> Result<Vec<std::path::PathBuf>, ToolError> {
    let base_rel = ws.relative(path.unwrap_or("."))?;
    let base_abs = ws.walk_base(&base_rel)?;
    let base_in_root = base_abs
        .strip_prefix(ws.root())
        .map(Path::to_path_buf)
        .unwrap_or_default();
    Ok(ws
        .walk_files(&base_abs)
        .into_iter()
        .filter(|rel| {
            pattern.is_none_or(|p| p.matches(rel.strip_prefix(&base_in_root).unwrap_or(rel)))
        })
        .filter(|rel| !ws.guard().is_read_denied(&ws.absolute(rel)))
        .collect())
}

#[derive(Debug, Deserialize, JsonSchema)]
struct GlobArgs {
    /// Glob such as `*.rs` (file names at any depth) or `src/**/*.rs` (paths relative to `path`).
    pattern: String,
    /// Directory to search, relative to the workspace root. Default: the root.
    path: Option<String>,
}

#[derive(Debug)]
pub struct GlobTool;

impl Tool for GlobTool {
    fn name(&self) -> &'static str {
        "glob"
    }

    fn description(&self) -> &'static str {
        "Find files in the workspace by glob pattern. Honours .gitignore. Returns workspace-relative paths, sorted."
    }

    fn input_schema(&self) -> Value {
        schema_of::<GlobArgs>()
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Read
    }

    fn call(&self, ws: Arc<Workspace>, input: Value) -> BoxFuture<'static, ToolResult> {
        let args = parse_args::<GlobArgs>(input);
        blocking(move || {
            let args = args?;
            let pattern = PathPattern::new(&args.pattern)?;
            let files = candidate_files(&ws, args.path.as_deref(), Some(&pattern))?;
            if files.is_empty() {
                return Ok("No files matched.".to_owned());
            }
            let mut out: Vec<String> = files
                .iter()
                .take(MAX_GLOB_RESULTS)
                .map(|p| Workspace::display(p))
                .collect();
            if files.len() > MAX_GLOB_RESULTS {
                out.push(format!(
                    "({} more files not shown; narrow the pattern)",
                    files.len() - MAX_GLOB_RESULTS
                ));
            }
            Ok(out.join("\n"))
        })
    }

    fn summarize(&self, input: &Value) -> CallSummary {
        let path = str_arg(input, "path");
        let pattern = str_arg(input, "pattern").unwrap_or("");
        CallSummary::new(
            format!("Find `{pattern}`{}", in_path(path)),
            Activity::Search,
        )
        .path(path)
    }
}

fn in_path(path: Option<&str>) -> String {
    match path.map(str::trim) {
        Some(p) if !p.is_empty() && p != "." => format!(" in {p}"),
        _ => String::new(),
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
struct GrepArgs {
    /// Regular expression (Rust `regex` syntax), matched per line.
    pattern: String,
    /// Directory or file to search, relative to the workspace root. Default: the root.
    path: Option<String>,
    /// Only search files matching this glob, e.g. `*.rs`.
    glob: Option<String>,
    /// Case-insensitive match. Default false.
    case_insensitive: Option<bool>,
    /// Maximum matching lines to return. Default 200, at most 1000.
    max_results: Option<usize>,
}

#[derive(Debug)]
pub struct GrepTool;

impl Tool for GrepTool {
    fn name(&self) -> &'static str {
        "grep"
    }

    fn description(&self) -> &'static str {
        "Search file contents in the workspace with a regular expression. Honours .gitignore, skips binary files. \
         Returns `path:line: text` per matching line."
    }

    fn input_schema(&self) -> Value {
        schema_of::<GrepArgs>()
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Read
    }

    fn call(&self, ws: Arc<Workspace>, input: Value) -> BoxFuture<'static, ToolResult> {
        let args = parse_args::<GrepArgs>(input);
        blocking(move || grep(&ws, args?))
    }

    fn summarize(&self, input: &Value) -> CallSummary {
        let path = str_arg(input, "path");
        let pattern = str_arg(input, "pattern").unwrap_or("");
        let filter = str_arg(input, "glob")
            .map(|g| format!(" ({g})"))
            .unwrap_or_default();
        CallSummary::new(
            format!("Search `{pattern}`{}{filter}", in_path(path)),
            Activity::Search,
        )
        .path(path)
    }

    fn arg_aliases(&self) -> &'static [(&'static str, &'static str)] {
        &[
            ("regex", "pattern"),
            ("query", "pattern"),
            ("include", "glob"),
            ("ignore_case", "case_insensitive"),
        ]
    }
}

fn grep(ws: &Workspace, args: GrepArgs) -> ToolResult {
    let regex = RegexBuilder::new(&args.pattern)
        .case_insensitive(args.case_insensitive.unwrap_or(false))
        .size_limit(1 << 20)
        .build()
        .map_err(|e| ToolError::InvalidInput(format!("bad regex: {e}")))?;
    let filter = args.glob.as_deref().map(PathPattern::new).transpose()?;
    let max = args
        .max_results
        .unwrap_or(DEFAULT_GREP_RESULTS)
        .clamp(1, MAX_GREP_RESULTS);

    // A single file is allowed as `path`.
    let mut single_file = false;
    let files = match args.path.as_deref().map(|p| ws.relative(p)).transpose()? {
        Some(rel) if ws.is_file(&rel) => {
            ws.check_read(&rel)?;
            single_file = true;
            if filter.as_ref().is_some_and(|p| !p.matches(&rel)) {
                Vec::new()
            } else {
                vec![rel]
            }
        }
        _ => candidate_files(ws, args.path.as_deref(), filter.as_ref())?,
    };

    // Stops at the first match past `max`: counting every match would mean reading the whole tree.
    let mut out = Vec::new();
    let mut more = false;
    'files: for rel in &files {
        // Unreadable, binary and oversized files are skipped silently over a tree, but explicit single-file
        // `read_deny` errors (including symlinks pointing at denied files) must be reported.
        let text = match ws.read_text(rel) {
            Ok(text) => text,
            Err(e @ ToolError::Denied(_)) if single_file => return Err(e),
            Err(_) => continue,
        };
        let shown = Workspace::display(rel);
        for (i, line) in text.lines().enumerate() {
            if regex.is_match(line) {
                if out.len() == max {
                    more = true;
                    break 'files;
                }
                out.push(format!(
                    "{shown}:{}: {}",
                    i + 1,
                    clip_line(line.trim_end(), MAX_MATCH_LINE_CHARS)
                ));
            }
        }
    }
    if out.is_empty() {
        return Ok(format!("No matches in {} files.", files.len()));
    }
    if more {
        out.push(format!(
            "(stopped after {max} matches; there are more. Narrow the pattern, path or glob)"
        ));
    }
    Ok(out.join("\n"))
}
