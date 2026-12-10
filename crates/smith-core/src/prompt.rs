//! The system prompt.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use smith_config::ApprovalMode;
use smith_tools::Workspace;

const BASE: &str = include_str!("../prompts/base.md");
const EDITING: &str = include_str!("../prompts/editing.md");
const SHELL: &str = include_str!("../prompts/shell.md");
/// Appended to the system prompt in plan mode (the policy is read-only meanwhile).
pub const PLAN_MODE: &str = include_str!("../prompts/plan.md");

/// Larger AGENTS.md files are cut to this size.
pub const AGENTS_MD_MAX_BYTES: usize = 32 * 1024;

/// Builds the system prompt, including the workspace's `AGENTS.md` if present and readable. `model` is what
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
        "You are agent-smith, a coding agent working in a software project. You run on the model {model}.\n\
         \n\
         Workspace root: {root}\n\
         Git repository: {git}\n\
         Operating system: {os}\n\
         Today's date (UTC): {today}\n\
         Approval mode: {approval}\n\
         Available tools: {tools}\n\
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
    if let Some(agents) = agents_md(workspace) {
        s.push_str("\nProject instructions from AGENTS.md (written by the project's maintainers):\n<agents_md>\n");
        s.push_str(&agents);
        s.push_str("\n</agents_md>\n");
    }
    s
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

fn agents_md(workspace: &Workspace) -> Option<String> {
    let mut text = workspace.read_text(Path::new("AGENTS.md")).ok()?;
    if text.len() > AGENTS_MD_MAX_BYTES {
        let mut cut = AGENTS_MD_MAX_BYTES;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
        text.push_str("\n[AGENTS.md truncated]");
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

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
