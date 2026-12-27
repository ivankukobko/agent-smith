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
            let page = ws.page_bytes();
            let mut out: Vec<String> = Vec::new();
            let mut bytes = 0;
            for path in files.iter().take(MAX_GLOB_RESULTS) {
                let shown = Workspace::display(path);
                if page.is_some_and(|max| !out.is_empty() && bytes + shown.len() + 1 > max) {
                    break;
                }
                bytes += shown.len() + 1;
                out.push(shown);
            }
            if files.len() > out.len() {
                out.push(format!(
                    "({} more files not shown; narrow the pattern)",
                    files.len() - out.len()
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
    /// Maximum matching lines to return. Default 200 (fewer when the model's context is small), at most 1000.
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

/// The regex engine's error, with what to do instead for the syntax it doesn't have. Models write look-around
/// and backreferences from other engines (even Claude Haiku did, three times in one eval run).
fn regex_error(error: &str) -> String {
    let hint = if error.contains("look-around") || error.contains("backreferences") {
        "; leave that part out and search for what's left, or use two searches"
    } else {
        ""
    };
    format!("bad regex: {error}{hint}")
}

fn grep(ws: &Workspace, args: GrepArgs) -> ToolResult {
    let regex = RegexBuilder::new(&args.pattern)
        .case_insensitive(args.case_insensitive.unwrap_or(false))
        .size_limit(1 << 20)
        .build()
        .map_err(|e| ToolError::InvalidInput(regex_error(&e.to_string())))?;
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

    // Without max_results from the model, the lines also stop at the workspace's page size. Past it, matches
    // are only counted per file, and when several files match the counts are returned instead of the lines: a
    // small model can then pick a file rather than read a list cut off partway.
    let page = if args.max_results.is_none() {
        ws.page_bytes()
    } else {
        None
    };
    let mut out = Vec::new();
    let mut out_bytes = 0;
    let mut more = false;
    let mut over_page = false;
    let mut counts: Vec<(String, usize)> = Vec::new();
    let mut counted = 0;
    'files: for rel in &files {
        // Unreadable, binary and oversized files are skipped silently over a tree, but explicit single-file
        // `read_deny` errors (including symlinks pointing at denied files) must be reported.
        let text = match ws.read_text(rel) {
            Ok(text) => text,
            Err(e @ ToolError::Denied(_)) if single_file => return Err(e),
            Err(_) => continue,
        };
        let shown = Workspace::display(rel);
        let mut in_file = 0;
        for (i, line) in text.lines().enumerate() {
            if !regex.is_match(line) {
                continue;
            }
            in_file += 1;
            counted += 1;
            if over_page {
                if counted >= MAX_COUNTED_MATCHES {
                    break;
                }
                continue;
            }
            // Stops at the first match past `max`: counting every match would mean reading the whole tree.
            if out.len() == max {
                more = true;
                break 'files;
            }
            let entry = format!(
                "{shown}:{}: {}",
                i + 1,
                clip_line(line.trim_end(), MAX_MATCH_LINE_CHARS)
            );
            if page.is_some_and(|p| !out.is_empty() && out_bytes + entry.len() + 1 > p) {
                over_page = true;
                more = true;
                continue;
            }
            out_bytes += entry.len() + 1;
            out.push(entry);
        }
        if in_file > 0 {
            counts.push((shown, in_file));
        }
        if counted >= MAX_COUNTED_MATCHES {
            break;
        }
    }
    if out.is_empty() {
        return Ok(format!("No matches in {} files.", files.len()));
    }
    if over_page && counts.len() > 1 {
        return Ok(per_file_counts(
            &counts,
            counted,
            page.unwrap_or(usize::MAX),
        ));
    }
    if more {
        out.push(format!(
            "(stopped after {} matches; there are more. Narrow the pattern, path or glob)",
            out.len()
        ));
    }
    Ok(out.join("\n"))
}

/// Matches counted past the page before grep stops reading files.
const MAX_COUNTED_MATCHES: usize = 100_000;

/// grep's answer when the matching lines don't fit a page: how many matches each file has.
fn per_file_counts(counts: &[(String, usize)], counted: usize, page: usize) -> String {
    let at_least = if counted >= MAX_COUNTED_MATCHES {
        "at least "
    } else {
        ""
    };
    let mut out = vec![format!(
        "{at_least}{counted} matches in {} files, too many to list here. Matches per file (grep one of them, or \
         narrow the pattern or glob):",
        counts.len()
    )];
    let mut bytes = out[0].len();
    for (i, (path, n)) in counts.iter().enumerate() {
        let entry = format!("{path} ({n} match{})", if *n == 1 { "" } else { "es" });
        if bytes + entry.len() + 1 > page {
            out.push(format!("({} more files)", counts.len() - i));
            break;
        }
        bytes += entry.len() + 1;
        out.push(entry);
    }
    out.join("\n")
}
