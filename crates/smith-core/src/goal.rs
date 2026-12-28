//! Goal mode: keep prompting the model until a goal is met. Each round is an ordinary prompt; between rounds the
//! session checks the goal (the `--until` command, the to-do list, the model's own "GOAL: DONE") and, if it
//! isn't met, sends a "keep going" prompt that says why. See [`crate::Session::run_goal`].

use std::ops::Range;

use serde::Serialize;

use crate::{StopReason, TurnReport};

/// Rounds without progress (no successful edit or command, the same check output, the same to-do list) before
/// goal mode gives up.
pub const STALL_ROUNDS: u64 = 3;

/// The line the model ends with when the goal is met.
pub const DONE_MARK: &str = "GOAL: DONE";
/// The line the model ends with when it can't go on without the user.
pub const BLOCKED_MARK: &str = "GOAL: BLOCKED";

/// What to work towards, and optionally a command that says when it's done.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Goal {
    pub text: String,
    /// Run after each round (in the sandbox, like the model's commands); the goal is met when it exits 0.
    pub check: Option<String>,
}

impl Goal {
    /// Parses the argument of `/goal`: `<text> [--until <command>]`. The command may be quoted with `"` or `'`
    /// or run to the end of the line.
    pub fn parse(arg: &str) -> Result<Self, String> {
        Self::parse_with_mentions(arg, &[])
    }

    /// [`Goal::parse`] for text in which `mentions` (byte ranges) were filled in from file names rather than
    /// typed, as a frontend's @-mentions are. An `--until` inside one stays part of the goal's text, and the
    /// command may not include one: a file named `x --until <command>` must not become a command that runs
    /// without approval.
    pub fn parse_with_mentions(arg: &str, mentions: &[Range<usize>]) -> Result<Self, String> {
        let overlaps = |at: &Range<usize>| {
            mentions
                .iter()
                .any(|m| m.start < at.end && at.start < m.end)
        };
        let until = arg
            .match_indices("--until")
            .map(|(at, flag)| at..at + flag.len())
            .find(|at| !overlaps(at));
        let (text, check) = match until {
            Some(at) => {
                if overlaps(&(at.end..arg.len())) {
                    return Err(
                        "the --until command can't include an @-mention: type the command itself"
                            .into(),
                    );
                }
                let (text, rest) = (&arg[..at.start], &arg[at.end..]);
                let rest = rest.trim();
                let command = match rest.chars().next() {
                    Some(q @ ('"' | '\'')) => match rest[1..].find(q) {
                        Some(end) if rest[1 + end + 1..].trim().is_empty() => &rest[1..=end],
                        Some(_) => {
                            return Err("nothing may follow the quoted --until command".into());
                        }
                        None => return Err(format!("the --until command has no closing {q}")),
                    },
                    _ => rest,
                };
                let command = command.trim();
                if command.is_empty() {
                    return Err("--until needs a command, e.g. --until \"cargo test\"".into());
                }
                (text, Some(command.to_owned()))
            }
            None => (arg, None),
        };
        let text = text.trim();
        if text.is_empty() {
            return Err(
                "say what the goal is: /goal <what to achieve> [--until \"<command>\"]".into(),
            );
        }
        Ok(Self {
            text: text.to_owned(),
            check,
        })
    }

    /// As it would be typed: `/goal <text> --until "<check>"`. What rewinding to the first round brings back.
    pub fn command(&self) -> String {
        match &self.check {
            Some(check) => format!("/goal {} --until \"{check}\"", self.text),
            None => format!("/goal {}", self.text),
        }
    }

    pub(crate) fn first_prompt(&self) -> String {
        let check = match &self.check {
            Some(c) => format!(
                " It counts as met when `{c}` succeeds (exit code 0): it runs after each of your answers."
            ),
            None => String::new(),
        };
        format!(
            "Goal: {}\n\nWork on this goal until it is fully met, without waiting for me between steps.{check} For \
             work with several steps, keep a to-do list with todo_write. When the goal is met, end your answer \
             with the line \"{DONE_MARK}\". If it can't be met without me (something only I can do or decide), \
             end with \"{BLOCKED_MARK}: <why>\".",
            self.text
        )
    }

    /// The goal in a goal's first prompt (`Goal: …` up to smith's instructions), or `None` for another prompt.
    pub(crate) fn in_first_prompt(prompt: &str) -> Option<&str> {
        let rest = prompt.strip_prefix("Goal: ")?;
        Some(rest.split("\n\n").next().unwrap_or(rest))
    }

    /// The first prompt when each to-do item gets a fresh context: this round only writes the list (it ends
    /// when the list is written).
    pub(crate) fn first_step_prompt(&self) -> String {
        let check = match &self.check {
            Some(c) => format!(" It counts as met when `{c}` succeeds (exit code 0)."),
            None => String::new(),
        };
        format!(
            "Goal: {}\n\nWork on this goal without waiting for me between steps.{check} First look at what is \
             needed and write a to-do list with todo_write: one item for each part that can be done on its own. \
             Don't start on the items yet: smith gives you each one in a fresh context. When the whole goal is met, end your answer with the line \"{DONE_MARK}\". If it \
             can't be met without me (something only I can do or decide), end with \"{BLOCKED_MARK}: <why>\".",
            self.text
        )
    }

    /// A later round's prompt when each to-do item gets a fresh context: `item` is the one to do, `why` what
    /// else is wrong (a failing check), if anything.
    pub(crate) fn step_prompt(&self, round: u64, item: &str, why: Option<&str>) -> String {
        let why = why.map_or(String::new(), |w| format!("\n\nWhere things stand: {w}"));
        format!(
            "[agent-smith goal mode, round {round}] This is a fresh context: the notes above say what was done \
             so far. The goal: {}{why}\n\nNow do this to-do item, and only this one: {item}\nRead the files you \
             need again before changing them. The other items aren't done yet, so their tests may still fail: that \
             is expected, not a reason to stop or to say you're blocked. When this item is done, mark it \
             completed with todo_write: that ends this round. End with \"{DONE_MARK}\" when the whole goal is met, or \"{BLOCKED_MARK}: <why>\" if \
             it can't be met without me.",
            self.text
        )
    }

    pub(crate) fn next_prompt(&self, round: u64, max_rounds: u64, why: &str) -> String {
        format!(
            "[agent-smith goal mode, round {round} of {max_rounds}] The goal isn't met yet: {why}\n\nKeep working \
             on it: {}\nEnd with \"{DONE_MARK}\" when it is met, or \"{BLOCKED_MARK}: <why>\" if it can't be \
             met without me.",
            self.text
        )
    }
}

/// Where a goal stands, for frontends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum GoalState {
    /// A round is running.
    Working,
    /// Running the `--until` command.
    Checking,
    /// The round ended without meeting the goal; the next one starts.
    NotYet {
        why: String,
    },
    Met,
    /// The model says it can't go on without the user.
    Blocked {
        why: String,
    },
    /// Goal mode gave up: no progress, or `max_goal_rounds`. A round that stops early (cancelled, a limit)
    /// sends no event: its report says so.
    Stopped {
        why: String,
    },
}

/// How a goal ended.
#[derive(Debug, Clone, PartialEq)]
pub enum GoalOutcome {
    Met,
    Blocked(String),
    /// Cancelled, a limit (`max_goal_rounds` among them), or stuck (no progress counts).
    Stopped(StopReason),
}

#[derive(Debug, Clone)]
pub struct GoalReport {
    pub outcome: GoalOutcome,
    pub rounds: u64,
    /// The last round's report: usage and cost are session totals.
    pub last: TurnReport,
}

/// Whether two to-do items are the same: models often change the case or spacing when they write a list again.
pub(crate) fn same_item(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

/// `latest`, the list the model just wrote, merged into `list`, a goal's list so far. An item keeps its place and
/// takes its status from `latest` when it is there; one the model left out stays as it was, so a list rewritten to
/// hold only the current item doesn't drop the rest; new items go at the end.
pub(crate) fn merge_todos(
    list: &[smith_tools::Todo],
    latest: Vec<smith_tools::Todo>,
) -> Vec<smith_tools::Todo> {
    let mut merged: Vec<smith_tools::Todo> = list.to_vec();
    for todo in latest {
        match merged
            .iter_mut()
            .find(|t| same_item(&t.content, &todo.content))
        {
            Some(old) => old.status = todo.status,
            None => merged.push(todo),
        }
    }
    merged
}

/// What the model's answer says about the goal: done, blocked (with why), or neither.
pub(crate) fn claim(answer: &str) -> Claim {
    // The last line that carries a mark counts, so "GOAL: DONE" quoted earlier doesn't.
    for line in answer.lines().rev() {
        let line = line.trim().trim_matches(|c| c == '*' || c == '`').trim();
        if let Some(rest) = line.strip_prefix(BLOCKED_MARK) {
            let why = rest.trim_start_matches([':', ' ', '-', '—']).trim();
            return Claim::Blocked(if why.is_empty() {
                "no reason given".into()
            } else {
                why.to_owned()
            });
        }
        if line.starts_with(DONE_MARK) {
            return Claim::Done;
        }
    }
    Claim::None
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Claim {
    Done,
    Blocked(String),
    None,
}

/// Whether a `shell` tool output reports success: it ends with `[exit code 0]`.
pub(crate) fn check_passed(output: &str) -> bool {
    output.trim_end().ends_with("[exit code 0]")
}

/// The end of a failing check's output, for the next prompt: the last `lines` lines.
pub(crate) fn tail(output: &str, lines: usize) -> String {
    let all: Vec<&str> = output.trim_end().lines().collect();
    let start = all.len().saturating_sub(lines);
    let mut out = String::new();
    if start > 0 {
        out.push_str(&format!("[… {start} earlier lines]\n"));
    }
    out.push_str(&all[start..].join("\n"));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_goal_and_its_check() {
        let g = Goal::parse("fix the build --until \"cargo test -q\"").expect("parse");
        assert_eq!(g.text, "fix the build");
        assert_eq!(g.check.as_deref(), Some("cargo test -q"));
        assert_eq!(g.command(), "/goal fix the build --until \"cargo test -q\"");
        let g = Goal::parse("make it fast --until cargo bench").expect("parse");
        assert_eq!(g.check.as_deref(), Some("cargo bench"));
        assert_eq!(Goal::parse("tidy up").expect("parse").check, None);
        assert!(Goal::parse("  ").is_err());
        assert!(Goal::parse("x --until").is_err());
        assert!(Goal::parse("x --until \"cargo test").is_err());
        assert!(Goal::parse("--until true").is_err());
    }

    /// An `--until` inside an @-mention (a file name) is part of the goal, and a typed command may not reach
    /// into one.
    #[test]
    fn an_until_in_a_mention_is_not_a_check() {
        let arg = "tidy @/w/a --until touch x.rs";
        let mention = 5..arg.len();
        let g = Goal::parse_with_mentions(arg, std::slice::from_ref(&mention)).expect("parse");
        assert_eq!((g.text.as_str(), g.check), (arg, None));

        let arg = "tidy @/w/a --until touch x.rs --until \"cargo test\"";
        let mention = 5..29;
        let g = Goal::parse_with_mentions(arg, std::slice::from_ref(&mention)).expect("parse");
        assert_eq!(g.text, "tidy @/w/a --until touch x.rs");
        assert_eq!(g.check.as_deref(), Some("cargo test"));

        let arg = "tidy --until cat @/w/secret";
        let mention = 17..arg.len();
        assert!(Goal::parse_with_mentions(arg, std::slice::from_ref(&mention)).is_err());
    }

    #[test]
    fn reads_the_models_claim_from_its_last_marked_line() {
        assert_eq!(claim("all fixed.\n\nGOAL: DONE"), Claim::Done);
        assert_eq!(claim("**GOAL: DONE**\n"), Claim::Done);
        assert_eq!(
            claim("GOAL: BLOCKED: needs your API key"),
            Claim::Blocked("needs your API key".into())
        );
        assert_eq!(claim("I'll say \"GOAL: DONE\" when finished."), Claim::None);
        assert_eq!(claim("still working"), Claim::None);
    }

    #[test]
    fn checks_read_the_exit_code() {
        assert!(check_passed("ok\n[exit code 0]\n"));
        assert!(!check_passed("1 failed\n[exit code 101]"));
        assert!(!check_passed(
            "[timed out after 300s; the command was stopped]"
        ));
        assert_eq!(tail("a\nb\nc\nd", 2), "[… 2 earlier lines]\nc\nd");
    }
}
