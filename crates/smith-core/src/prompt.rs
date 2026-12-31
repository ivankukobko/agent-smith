//! The system prompt.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use smith_config::ApprovalMode;
use smith_tools::Workspace;

const BASE: &str = include_str!("../prompts/base.md");
const EDITING: &str = include_str!("../prompts/editing.md");
const SHELL: &str = include_str!("../prompts/shell.md");
/// Appended to the system prompt in plan mode (the policy is read-only meanwhile).
pub const PLAN_MODE: &str = include_str!("../prompts/plan.md");

/// Files with a project's instructions for agents. In each folder the first one there is used.
pub const INSTRUCTION_FILES: [&str; 2] = ["AGENTS.md", "CLAUDE.md"];
/// Folders with other people's code, whose instructions are for working on that code, and none of the project's.
const NOT_THE_PROJECTS: [&str; 4] = ["node_modules", "vendor", "third_party", "site-packages"];

/// Larger AGENTS.md files are cut to this size.
pub const AGENTS_MD_MAX_BYTES: usize = 32 * 1024;
/// Instructions from subfolders added to one tool result, at most.
pub(crate) const FOLDER_INSTRUCTIONS_MAX_BYTES: usize = 8 * 1024;

/// How the system prompt starts, up to the model's name.
const MODEL_LINE: &str =
    "You are agent-smith, a coding agent working in a software project. You run on the model ";

/// `prompt` for another model: the same, but for the name it gives the model.
pub(crate) fn on_model(prompt: &str, model: &str) -> String {
    match prompt
        .strip_prefix(MODEL_LINE)
        .and_then(|rest| rest.split_once('\n'))
    {
        Some((_, rest)) => format!("{MODEL_LINE}{model}.\n{rest}"),
        None => prompt.to_owned(),
    }
}

/// Before the list of tools in the system prompt.
const TOOLS_LINE: &str = "Available tools: ";

/// `prompt` for a session with only the tools `keep` accepts.
pub(crate) fn with_tools(prompt: &str, keep: impl Fn(&str) -> bool) -> String {
    let line = format!("\n{TOOLS_LINE}");
    let Some((before, rest)) = prompt.split_once(&line) else {
        return prompt.to_owned();
    };
    let (tools, after) = rest.split_once('\n').unwrap_or((rest, ""));
    let tools: Vec<&str> = tools.split(", ").filter(|t| keep(t)).collect();
    format!("{before}{line}{}\n{after}", tools.join(", "))
}

/// Builds the system prompt, including the workspace's `AGENTS.md` (or `CLAUDE.md`) if readable. `model` is what
/// runs the agent (`provider/model`), so the model can say what it is.
pub fn system_prompt(
    workspace: &Workspace,
    approval: ApprovalMode,
    tool_names: &[&str],
    model: &str,
) -> String {
    let os = std::env::consts::OS;
    let git = if workspace.root().join(".git").exists() {
        "yes"
    } else {
        "no"
    };
    // What changes per run is filled in here; the fixed guidance lives in `prompts/`.
    let mut s = format!(
        "{MODEL_LINE}{model}.\n\
         \n\
         Workspace root: {root}\n\
         Git repository: {git}\n\
         Operating system: {os}\n\
         Today's date (UTC): {today}\n\
         Approval mode: {approval}\n\
         {TOOLS_LINE}{tools}\n\
         \n",
        root = workspace.root().display(),
        today = utc_date(SystemTime::now()),
        tools = tool_names.join(", "),
    );
    s.push_str(BASE);
    if tool_names.contains(&"edit_file") {
        s.push('\n');
        s.push_str(EDITING);
    }
    if tool_names.contains(&"shell") {
        s.push('\n');
        s.push_str(SHELL);
    }
    if let Some((path, agents)) = instructions(workspace, Path::new(""), AGENTS_MD_MAX_BYTES) {
        s.push_str(&agents_open(&path.to_string_lossy()));
        s.push_str(&agents);
        s.push_str(AGENTS_CLOSE);
    }
    s
}

/// What goes before and after the project's `AGENTS.md` in the system prompt.
fn agents_open(file: &str) -> String {
    format!(
        "\nProject instructions from {file} (written by the project's maintainers):\n<agents_md>\n"
    )
}
const AGENTS_CLOSE: &str = "\n</agents_md>\n";

/// How many bytes of a system prompt the project's `AGENTS.md` takes (its wrapper included), and how many
/// everything else does. The file's own text is the project's, so it can contain the closing tag: the last one
/// is the real one, because what the session appends after it (the sandbox and plan-mode notes) is smith's.
pub(crate) fn split_agents_md(system: &str) -> (usize, usize) {
    // The earliest: the file itself may contain the line for the other name.
    let found = INSTRUCTION_FILES
        .iter()
        .filter_map(|file| {
            let open = agents_open(file);
            system.find(&open).map(|at| (at, open.len()))
        })
        .min();
    let Some((start, open)) = found else {
        return (system.len(), 0);
    };
    let end = match system.rfind(AGENTS_CLOSE) {
        Some(close) if close >= start + open => close + AGENTS_CLOSE.len(),
        _ => system.len(),
    };
    (system.len() - (end - start), end - start)
}

/// `YYYY-MM-DD` in UTC.
fn utc_date(now: SystemTime) -> String {
    let secs = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    // Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

/// The instructions in the folder `dir` of the workspace, cut to `max` bytes, and the file they are from.
fn instructions(workspace: &Workspace, dir: &Path, max: usize) -> Option<(PathBuf, String)> {
    let (path, mut text) = INSTRUCTION_FILES.iter().find_map(|name| {
        let path = dir.join(name);
        let text = workspace.read_text(&path).ok()?;
        Some((path, text))
    })?;
    if text.len() > max {
        let cut = smith_util::floor_char_boundary(&text, max);
        text.truncate(cut);
        text.push_str(&format!("\n[{} truncated]", Workspace::display(&path)));
    }
    Some((path, text))
}

/// How instructions from a subfolder start in a tool's result. Also tells whether the model has them already.
pub(crate) fn folder_marker(path: &Path) -> String {
    format!("<agents_md path=\"{}\">", Workspace::display(path))
}

/// Instructions in the folders on the way to `file` (relative to the workspace, whose own are in the system
/// prompt), outermost first: each with its file's path, and as text to put after a tool's result. `known` says
/// which the model has. All together are at most about `max` bytes.
pub(crate) fn folder_instructions(
    workspace: &Workspace,
    file: &Path,
    max: usize,
    known: impl Fn(&Path) -> bool,
) -> Vec<(PathBuf, String)> {
    let own = |dir: &Path| {
        dir.components().all(|part| {
            let name = part.as_os_str().to_string_lossy();
            !name.starts_with('.') && !NOT_THE_PROJECTS.contains(&name.as_ref())
        })
    };
    let mut dirs: Vec<&Path> = file
        .ancestors()
        .skip(1)
        .filter(|dir| !dir.as_os_str().is_empty() && own(dir))
        .collect();
    dirs.reverse();
    let mut left = max;
    let mut found = Vec::new();
    for dir in dirs {
        // A few cut-off words are no instructions.
        if left < 200 {
            break;
        }
        let Some((path, text)) = instructions(workspace, dir, left) else {
            continue;
        };
        // The model just read or wrote that file itself.
        if path == file || known(&path) || text.trim().is_empty() {
            continue;
        }
        left = left.saturating_sub(text.len());
        let text = format!(
            "\n\nProject instructions for files under {}/:\n{}\n{}\n</agents_md>",
            Workspace::display(dir),
            folder_marker(&path),
            text.trim().replace("</agents_md>", "<\\/agents_md>")
        );
        found.push((path, text));
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn the_prompt_lists_only_the_tools_there_are() {
        let prompt = "head\nAvailable tools: grep, shell, glob\n\nAvailable tools: shell\n";
        assert_eq!(
            with_tools(prompt, |t| t != "shell"),
            "head\nAvailable tools: grep, glob\n\nAvailable tools: shell\n"
        );
    }

    #[test]
    fn the_prompt_names_the_model_it_is_for() {
        let prompt =
            format!("{MODEL_LINE}local/qwen3.6.\n\nThe rest, on the model local/qwen3.6.\n");
        assert_eq!(
            on_model(&prompt, "a/b-5.5"),
            format!("{MODEL_LINE}a/b-5.5.\n\nThe rest, on the model local/qwen3.6.\n")
        );
        assert_eq!(on_model("my own prompt\n", "a/b"), "my own prompt\n");
    }

    #[test]
    fn agents_md_is_told_apart_from_the_rest_of_the_prompt() {
        let open = agents_open("CLAUDE.md");
        let wrap = |body: &str| format!("head{open}{body}{AGENTS_CLOSE}tail");
        let plain = wrap("rules");
        let (rest, agents) = split_agents_md(&plain);
        assert_eq!(agents, open.len() + "rules".len() + AGENTS_CLOSE.len());
        assert_eq!(rest, "headtail".len());
        // A file that carries the closing tag itself can't end its own span early.
        let hostile = wrap(&format!("a{AGENTS_CLOSE}b{}", agents_open("AGENTS.md")));
        let (rest, agents) = split_agents_md(&hostile);
        assert_eq!(rest, "headtail".len());
        assert_eq!(hostile.len(), rest + agents);
        // Without one, it is all the rest.
        assert_eq!(split_agents_md("just a prompt"), (13, 0));
    }

    #[test]
    fn prompt_files_are_plain_lines() {
        for (name, text) in [
            ("base", BASE),
            ("editing", EDITING),
            ("shell", SHELL),
            ("plan", PLAN_MODE),
        ] {
            assert!(
                text.ends_with('\n') && !text.ends_with("\n\n"),
                "{name}.md: end with one newline"
            );
            assert!(!text.contains('\r'), "{name}.md: LF line endings");
            assert!(
                !text.contains('{'),
                "{name}.md: no placeholders; fill those in code"
            );
        }
    }

    #[test]
    fn dates_are_utc_calendar_days() {
        let at = |secs: u64| utc_date(UNIX_EPOCH + Duration::from_secs(secs));
        assert_eq!(at(0), "1970-01-01");
        assert_eq!(at(951_782_400), "2000-02-29");
        assert_eq!(at(1_798_761_599), "2026-12-31");
        assert_eq!(at(1_798_761_600), "2027-01-01");
    }
}
