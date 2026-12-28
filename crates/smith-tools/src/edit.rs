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
    blocking_preview, clip_line, parse_args, schema_of, str_arg, unified_diff,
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

    fn arg_aliases(&self) -> &'static [(&'static str, &'static str)] {
        &WRITE_ALIASES
    }
}

const WRITE_ALIASES: [(&str, &str); 4] = [
    crate::PATH_ALIASES[0],
    crate::PATH_ALIASES[1],
    crate::PATH_ALIASES[2],
    ("text", "content"),
];

const EDIT_ALIASES: [(&str, &str); 9] = [
    crate::PATH_ALIASES[0],
    crate::PATH_ALIASES[1],
    crate::PATH_ALIASES[2],
    ("old_str", "old_string"),
    ("new_str", "new_string"),
    ("old_text", "old_string"),
    ("new_text", "new_string"),
    ("search", "old_string"),
    ("replace", "new_string"),
];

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
    ws.forget_line_moves(&resolved);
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
    /// When old_string occurs more than once, the 1-based line number of the occurrence to replace: as the
    /// file is now (the error for an ambiguous edit lists them), or as in your last read_file of it.
    line: Option<usize>,
}

#[derive(Debug)]
pub struct EditFile;

impl Tool for EditFile {
    fn name(&self) -> &'static str {
        "edit_file"
    }

    fn description(&self) -> &'static str {
        "Change part of an existing file by replacing exact text. old_string must occur exactly once, unless \
         line says which occurrence to replace or replace_all is true. Read the file with read_file first."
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

    fn arg_aliases(&self) -> &'static [(&'static str, &'static str)] {
        &EDIT_ALIASES
    }
}

fn edit_preview(ws: &Workspace, input: Value) -> Option<Preview> {
    let args: EditArgs = parse_args(input).ok()?;
    let resolved = ws.resolve_for_write(&ws.relative(&args.path).ok()?).ok()?;
    let shown = Workspace::display(&resolved);
    let current = ws.read_existing(&resolved).ok()??;
    let line_now = args.line.and_then(|line| ws.line_now(&resolved, line));
    let edit = replaced(&current, args, &shown, line_now).ok()?;
    let diff = unified_diff(&shown, &current, &edit.text);
    (!diff.is_empty()).then(|| Preview {
        diff,
        change: Some(FileChange {
            path: ws.absolute(&resolved),
            old: Some(current),
            new: edit.text,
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
    let line_now = args.line.and_then(|line| ws.line_now(&resolved, line));
    let edit = replaced(&current, args, &shown, line_now)?;
    ws.write_text(&resolved, &edit.text)?;
    let delta = edit.new_breaks as isize - edit.old_breaks as isize;
    let moves = edit
        .starts
        .iter()
        .map(|&start| {
            let first = current[..start].matches('\n').count() + 1;
            // A trailing newline ends the replaced text on its line rather than starting the next one.
            crate::LineMove {
                first,
                last: first + edit.old_breaks - usize::from(edit.old_ends_line),
                delta,
            }
        })
        .collect();
    ws.note_line_moves(&resolved, moves);
    let n = edit.starts.len();
    let plural = if n == 1 { "" } else { "s" };
    let mut out = format!(
        "Edited {shown}: replaced {n} occurrence{plural} (line{plural} {}).",
        line_list(&current, &edit.starts)
    );
    if edit.stripped_prefixes {
        out.push_str(
            " The line-number prefixes that read_file shows were removed from old_string and new_string; \
             leave them out next time.",
        );
    }
    if let Some((asked, now)) = edit.moved_line {
        out.push_str(&format!(
            " Line {asked} in the file as you last read it is line {now} now, after your edits since."
        ));
    }
    if edit.reindented {
        out.push_str(
            " old_string started after the line's indentation but new_string's first line repeated it, so that \
             indentation was kept once.",
        );
    }
    Ok(out)
}

/// An edit applied to a file's text.
struct Replaced {
    /// The file's new text.
    text: String,
    /// Where the replaced text started in the old text.
    starts: Vec<usize>,
    /// Whether read_file's line-number prefixes had to be removed from the arguments.
    stripped_prefixes: bool,
    /// Whether new_string's first line lost indentation the file already had (see [`first_line_fitted`]).
    reindented: bool,
    /// Line breaks in the replaced text and in what replaced it.
    old_breaks: usize,
    new_breaks: usize,
    /// Whether the replaced text ends with a line break.
    old_ends_line: bool,
    /// The line the model asked for and where that line is now, when earlier edits had moved it.
    moved_line: Option<(usize, usize)>,
}

/// `current` with the edit applied.
///
/// Matching is exact, with one exception. Small models often copy the `   123\t` prefixes that read_file puts
/// before each line into old_string and new_string, and keep doing it however the error is worded. When
/// old_string only matches without them, they are removed from both strings, which can't change which text is
/// replaced: what remains must still match exactly.
///
/// `line_now` is where `args.line` is after the edits made since the model's last read, if they moved it.
fn replaced(
    current: &str,
    args: EditArgs,
    shown: &str,
    line_now: Option<usize>,
) -> Result<Replaced, ToolError> {
    if args.old_string.is_empty() {
        return Err(ToolError::InvalidInput(
            "old_string is empty; to create a file use write_file".into(),
        ));
    }
    // read_file shows lines without their `\r`; match CRLF files the way the model saw them,
    // normalizing `\r\n` first so we never produce `\r\r\n` or mixed LF/CRLF endings.
    let crlf = current.contains("\r\n");
    let to_crlf = |s: &str| s.replace("\r\n", "\n").replace('\n', "\r\n");
    let as_in_file = |s: String| {
        if crlf && !current.contains(&s) {
            to_crlf(&s)
        } else {
            s
        }
    };
    let (mut old, mut new) = (args.old_string, args.new_string);
    let mut stripped_prefixes = false;
    if !current.contains(&as_in_file(old.clone())) {
        if let Some(bare) = without_line_prefixes(&old, Prefix::Any)
            && !bare.trim().is_empty()
            && current.contains(&as_in_file(bare.clone()))
        {
            old = bare;
            new = without_line_prefixes(&new, Prefix::Any).unwrap_or(new);
            stripped_prefixes = true;
        }
    } else if without_line_prefixes(&old, Prefix::ReadFile).is_none()
        && let Some(bare) = without_line_prefixes(&new, Prefix::ReadFile)
    {
        // old_string was copied without the prefixes but new_string kept them: writing it as it is would put
        // line numbers into the file.
        new = bare;
        stripped_prefixes = true;
    }
    if old == new {
        return Err(ToolError::InvalidInput(
            "old_string and new_string are the same; nothing to change".into(),
        ));
    }
    let old = as_in_file(old);
    let new = if crlf { to_crlf(&new) } else { new };
    let starts: Vec<usize> = current.match_indices(&old).map(|(i, _)| i).collect();
    let replace_all = args.replace_all.unwrap_or(false);
    if replace_all && args.line.is_some() {
        return Err(ToolError::InvalidInput(
            "set either line (to replace one occurrence) or replace_all (to replace every one), not both".into(),
        ));
    }
    match starts.len() {
        0 => return Err(ToolError::InvalidInput(not_found(current, &old, shown))),
        // One match is unambiguous whatever line says, so a wrong line number doesn't fail the edit.
        1 => {}
        _ if replace_all => {}
        _ => {
            let Some(line) = args.line else {
                return Err(ToolError::InvalidInput(ambiguous(
                    current, &old, &starts, shown,
                )));
            };
            // Models keep using the line numbers of their last read after they've changed the file, or take
            // them from an error that lists where things are now. Either reading is fine when only one finds an
            // occurrence; when both find different ones, guessing could change the wrong text.
            let as_now = occurrence_at(current, &old, &starts, line);
            let as_read =
                line_now.and_then(|now| Some((now, occurrence_at(current, &old, &starts, now)?)));
            let (start, moved_line) = match (as_now, as_read) {
                (Some(a), Some((now, b))) if a != b => {
                    return Err(ToolError::InvalidInput(format!(
                        "line {line} is ambiguous: in {shown} as it is now it's one occurrence, and line {line} of \
                         the file as you last read it is line {now} now, another. The occurrences start on lines {}; \
                         set line to one of those.",
                        line_list(current, &starts)
                    )));
                }
                (Some(a), _) => (Some(a), None),
                (None, Some((now, b))) => (Some(b), Some((line, now))),
                (None, None) => (None, None),
            };
            let Some(start) = start else {
                return Err(ToolError::InvalidInput(format!(
                    "No occurrence of old_string in {shown} is on line {line}. It starts on lines {}; set line to \
                     one of those.",
                    line_list(current, &starts)
                )));
            };
            let mut edit = applied(current, &old, &new, vec![start], stripped_prefixes);
            edit.moved_line = moved_line;
            return Ok(edit);
        }
    }
    Ok(applied(current, &old, &new, starts, stripped_prefixes))
}

/// `current` with `old` replaced by `new` at each of `starts`, which don't overlap.
fn applied(
    current: &str,
    old: &str,
    new: &str,
    starts: Vec<usize>,
    stripped_prefixes: bool,
) -> Replaced {
    let mut text = String::with_capacity(current.len());
    let mut reindented = false;
    let mut done = 0;
    for &start in &starts {
        text.push_str(&current[done..start]);
        match first_line_fitted(current, start, old, new) {
            Some(fitted) => {
                text.push_str(&fitted);
                reindented = true;
            }
            None => text.push_str(new),
        }
        done = start + old.len();
    }
    text.push_str(&current[done..]);
    Replaced {
        text,
        starts,
        stripped_prefixes,
        reindented,
        old_breaks: old.matches('\n').count(),
        new_breaks: new.matches('\n').count(),
        old_ends_line: old.ends_with('\n'),
        moved_line: None,
    }
}

/// `new` without the indentation its first line repeats, when the edit would otherwise indent it twice.
///
/// Small models often send old_string from where the code starts (`raise NotImplementedError`, without the
/// indentation before it) but write new_string as whole lines, each indented. The file keeps the indentation
/// before the match, so the first new line would get it twice and the lines after it once: an IndentationError
/// in Python, misleading code elsewhere. This only applies when the match is preceded by nothing but
/// indentation on its line, old_string doesn't start with whitespace itself, and every later non-blank line of
/// new_string starts with that same indentation, which says the model wrote the block at the file's level.
fn first_line_fitted(current: &str, start: usize, old: &str, new: &str) -> Option<String> {
    let line_start = current[..start].rfind('\n').map_or(0, |i| i + 1);
    let indent = &current[line_start..start];
    if indent.is_empty()
        || !indent.chars().all(|c| c == ' ' || c == '\t')
        || old.starts_with([' ', '\t'])
    {
        return None;
    }
    let (first, rest) = new.split_once('\n')?;
    let first = first.strip_prefix(indent)?;
    let mut later = rest.split('\n').filter(|l| !l.trim().is_empty()).peekable();
    later.peek()?;
    later
        .all(|l| l.starts_with(indent))
        .then(|| format!("{first}\n{rest}"))
}

/// The start of the occurrence of `old` that covers 1-based `line`, preferring one that starts on it.
///
/// Matches can overlap (`aa` in `aaa`), but only the first one that covers the line is taken, so the edit
/// replaces exactly one stretch of text. A line that no occurrence covers fails rather than picking the nearest,
/// because the model may have miscounted in either direction.
fn occurrence_at(current: &str, old: &str, starts: &[usize], line: usize) -> Option<usize> {
    let span = |start: usize| {
        let first = current[..start].matches('\n').count() + 1;
        // A trailing newline ends the match on its line rather than starting the next one.
        let body = old.strip_suffix('\n').unwrap_or(old);
        (first, first + body.matches('\n').count())
    };
    starts
        .iter()
        .copied()
        .find(|&s| span(s).0 == line)
        .or_else(|| {
            starts.iter().copied().find(|&s| {
                let (first, last) = span(s);
                (first..=last).contains(&line)
            })
        })
}

/// Which line-number prefixes [`without_line_prefixes`] removes.
#[derive(Clone, Copy)]
enum Prefix {
    /// Exactly read_file's: the number right-aligned in six columns, then a tab. Used where nothing checks
    /// the result against the file.
    ReadFile,
    /// Any number of spaces, digits and a tab, as models also send them; the result must then match the file.
    Any,
}

/// `text` with read_file's line-number prefixes removed, or `None` if no line has one.
fn without_line_prefixes(text: &str, kind: Prefix) -> Option<String> {
    let mut found = false;
    let lines: Vec<&str> = text
        .split('\n')
        .map(|line| match line_prefix_end(line, kind) {
            Some(end) => {
                found = true;
                &line[end..]
            }
            None => line,
        })
        .collect();
    found.then(|| lines.join("\n"))
}

/// Where the line-number prefix of `line` ends, if it has one.
fn line_prefix_end(line: &str, kind: Prefix) -> Option<usize> {
    let tab = line.find('\t')?;
    let head = &line[..tab];
    let digits = head.trim_start_matches(' ');
    let wide_enough = match kind {
        Prefix::ReadFile => head.len() >= 6,
        Prefix::Any => true,
    };
    (wide_enough && !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
        .then_some(tab + 1)
}

/// The error for an old_string that isn't in the file: what went wrong, and the file's own text nearest to it,
/// so the model can copy that instead of reading the file again.
fn not_found(current: &str, old: &str, shown: &str) -> String {
    let mut msg = format!("old_string was not found in {shown}.");
    if without_line_prefixes(old, Prefix::Any).is_some() {
        msg.push_str(
            " It contains line-number prefixes like the `     7\\t` that read_file shows; leave them out.",
        );
    }
    match closest_lines(current, old) {
        Some(near) => {
            let (first, last) = (near.start + 1, near.start + near.lines.len());
            let range = if first == last {
                format!("line {first}")
            } else {
                format!("lines {first}-{last}")
            };
            if near.same_but_whitespace {
                msg.push_str(&format!(
                    " It matches {range} if spacing is ignored, but the whitespace differs. The exact text there \
                     is:\n"
                ));
            } else {
                msg.push_str(&format!(
                    " The closest text is at {range}, exactly as it is in the file:\n"
                ));
            }
            for line in &near.lines {
                msg.push_str(&clip_line(line, 200));
                msg.push('\n');
            }
            msg.push_str("Copy old_string from that text, including its indentation.");
        }
        None => msg.push_str(
            " Copy it exactly from the file, including whitespace, or read the part of the file you want to \
             change again.",
        ),
    }
    msg
}

/// The error for an old_string found more than once, with the line before each occurrence so the model can
/// add it to make old_string unique.
fn ambiguous(current: &str, old: &str, starts: &[usize], shown: &str) -> String {
    let mut msg = format!(
        "old_string occurs {} times in {shown} (lines {}). Set line to the one to change (for example \"line\": {}), \
         include more surrounding text to make it unique, or set replace_all.",
        starts.len(),
        line_list(current, starts),
        line_list(current, &starts[..1])
    );
    if old.lines().count() > 5 {
        return msg;
    }
    let lines: Vec<&str> = current.lines().collect();
    msg.push_str(" Each one with the line before it, exactly as in the file:");
    for &start in starts.iter().take(3) {
        let line = current[..start].matches('\n').count();
        let from = line.saturating_sub(1);
        let to = (line + old.lines().count().max(1)).min(lines.len());
        msg.push_str(&format!("\nline {}:\n", line + 1));
        for text in &lines[from..to] {
            msg.push_str(&clip_line(text, 200));
            msg.push('\n');
        }
    }
    msg
}

/// Lines of a file that come closest to an old_string that wasn't found.
struct Near<'a> {
    /// 0-based index of the first line.
    start: usize,
    lines: Vec<&'a str>,
    /// Whether they match old_string once runs of whitespace are ignored.
    same_but_whitespace: bool,
}

/// The run of lines in `current` most like `old`, if any is close enough to help. Compares lines with their
/// whitespace collapsed, scoring each pair by how much of it is shared at the start and the end, so that
/// indentation, a typo or a changed word still find their place. Long strings and files are skipped: the
/// search is quadratic.
fn closest_lines<'a>(current: &'a str, old: &str) -> Option<Near<'a>> {
    const MAX_OLD_LINES: usize = 40;
    const MAX_FILE_LINES: usize = 20_000;
    const MIN_SCORE: f64 = 0.6;
    let squash = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let wanted: Vec<String> = old.lines().map(squash).collect();
    let file: Vec<&str> = current.lines().collect();
    if wanted.is_empty()
        || wanted.len() > MAX_OLD_LINES
        || file.len() < wanted.len()
        || file.len() > MAX_FILE_LINES
    {
        return None;
    }
    let squashed: Vec<String> = file.iter().map(|l| squash(l)).collect();
    let mut best: Option<(f64, usize)> = None;
    for start in 0..=file.len() - wanted.len() {
        let total: f64 = wanted
            .iter()
            .zip(&squashed[start..])
            .map(|(w, f)| similarity(w, f))
            .sum();
        #[allow(clippy::cast_precision_loss)]
        let score = total / wanted.len() as f64;
        if best.is_none_or(|(b, _)| score > b) {
            best = Some((score, start));
        }
    }
    let (score, start) = best?;
    if score < MIN_SCORE {
        return None;
    }
    let lines = file[start..start + wanted.len()].to_vec();
    let same_but_whitespace = wanted.iter().zip(&squashed[start..]).all(|(w, f)| w == f);
    Some(Near {
        start,
        lines,
        same_but_whitespace,
    })
}

/// How alike two lines are, from 0 to 1: the share of the longer one covered by what they have in common at
/// the start and at the end.
fn similarity(a: &str, b: &str) -> f64 {
    if a == b {
        return 1.0;
    }
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let longest = a.len().max(b.len());
    if longest == 0 {
        return 1.0;
    }
    let shortest = a.len().min(b.len());
    let prefix = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let suffix = a
        .iter()
        .rev()
        .zip(b.iter().rev())
        .take(shortest - prefix)
        .take_while(|(x, y)| x == y)
        .count();
    #[allow(clippy::cast_precision_loss)]
    let share = (prefix + suffix) as f64 / longest as f64;
    share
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_file_prefixes_are_recognised() {
        assert_eq!(
            without_line_prefixes("     7\tfn a() {\n     8\t    1\n}", Prefix::ReadFile)
                .as_deref(),
            Some("fn a() {\n    1\n}")
        );
        // Only read_file's own width counts where nothing checks the result.
        assert_eq!(without_line_prefixes("7\tx", Prefix::ReadFile), None);
        assert_eq!(
            without_line_prefixes("7\tx", Prefix::Any).as_deref(),
            Some("x")
        );
        assert_eq!(without_line_prefixes("a\tb\n  x1\ty", Prefix::Any), None);
    }

    #[test]
    fn similarity_rewards_shared_ends() {
        assert!((similarity("let x = 1;", "let x = 1;") - 1.0).abs() < f64::EPSILON);
        assert!(similarity("return a + b", "return a - b") > 0.8);
        assert!(similarity("abc", "xyz") < 0.1);
        // Overlapping prefix and suffix are not counted twice.
        assert!(similarity("aa", "aaa") <= 1.0);
    }
}
