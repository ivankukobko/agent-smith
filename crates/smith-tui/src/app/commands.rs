//! Slash command dispatch and built-in command handlers for `App`.

use smith_config::ApprovalMode;

use super::{Action, App, Entry, HELP, Mode, PanelResize, PickerKind, WorktreeCommand};
use crate::clipboard;
use crate::picker::Picker;
use crate::toast::ToastKind;
use crate::viewer::Viewer;
use smith_core::Choice;

impl App {
    /// Dispatches a submitted `/` line.
    pub(super) fn slash_command(&mut self, text: &str) -> Action {
        self.set_input(String::new());
        let (command, arg) = smith_core::split_command(text).unwrap_or((text, ""));
        let arg = arg.trim();
        match command {
            "quit" | "exit" | "q" => Action::Quit,
            "help" | "?" => {
                let mut help = HELP.to_owned();
                if !self.custom.is_empty() {
                    let names: Vec<String> = self
                        .custom
                        .iter()
                        .map(|c| format!("`/{}`", c.name))
                        .collect();
                    help.push_str(&format!(
                        "\n# Custom commands\n\nFrom `.agent-smith/commands` and your config's `commands/`: {}\n",
                        names.join(" · ")
                    ));
                }
                self.viewer = Some(Viewer::markdown("smith help", help));
                Action::None
            }
            "model" | "provider" | "undo" | "clear" | "new" | "resume" | "rewind" | "effort"
            | "trust"
                if self.busy =>
            {
                self.toast(
                    ToastKind::Warn,
                    "wait for the prompt to finish, or press Ctrl+C",
                );
                Action::None
            }
            "mode" if arg.is_empty() => {
                let modes: Vec<String> = [
                    Mode::Plan,
                    Mode::Approval(ApprovalMode::ReadOnly),
                    Mode::Approval(ApprovalMode::Ask),
                    Mode::Approval(ApprovalMode::AutoEdit),
                    Mode::Approval(ApprovalMode::Auto),
                ]
                .iter()
                .map(|m| format!("{m}: {}", m.describe()))
                .collect();
                self.entries.push(Entry::Notice(format!(
                    "mode: {}. Shift+Tab cycles; /mode <name> picks one:\n{}",
                    self.status.mode,
                    modes.join("\n")
                )));
                Action::None
            }
            "mode" => match Mode::parse(arg) {
                Some(mode) => self.change_mode(mode),
                None => {
                    self.entries.push(Entry::Error(format!(
                        "unknown mode {arg:?}: plan, read-only, ask, auto-edit or auto"
                    )));
                    Action::None
                }
            },
            "diff" => Action::Diff,
            "context" => match arg {
                "" => Action::Context(false),
                "all" => Action::Context(true),
                _ => {
                    self.entries
                        .push(Entry::Error("usage: /context [all]".into()));
                    Action::None
                }
            },
            "copy" => self.copy_command(arg),
            "panel" => self.panel_command(arg),
            "chat" => self.chat_command(arg),
            "worktree" => self.worktree_command(arg),
            "open" => self.open_command(arg),
            "provider" if matches!(arg, "" | "add") => Action::AddProvider,
            "provider" => {
                self.entries.push(Entry::Error(
                    "usage: /provider add (to change or remove one, edit config.toml)".into(),
                ));
                Action::None
            }
            "model" if arg.is_empty() => Action::Models,
            "model" => Action::SwitchModel {
                id: arg.to_owned(),
                save: false,
            },
            "undo" => Action::Undo,
            "clear" | "new" => {
                self.entries.clear();
                self.reset_transcript_state();
                self.status.context = None;
                Action::Clear
            }
            "rewind" => Action::RewindPoints,
            "goal" => self.goal_command(arg, text.to_owned()),
            "compact" if self.busy => {
                self.toast(
                    ToastKind::Warn,
                    "wait for the prompt to finish, or press Esc",
                );
                Action::None
            }
            "compact" => {
                self.set_busy(true);
                self.scroll = 0;
                self.toast(
                    ToastKind::Info,
                    "summarizing the conversation… (Esc cancels)",
                );
                Action::Compact(arg.to_owned())
            }
            "reload" if self.busy => {
                self.toast(
                    ToastKind::Warn,
                    "wait for the prompt to finish: reloading the model would cut it off",
                );
                Action::None
            }
            "reload" => match context_tokens(arg) {
                Ok(tokens) => {
                    self.set_busy(true);
                    self.toast(
                        ToastKind::Info,
                        "reloading the model… (this can take a minute; Esc cancels)",
                    );
                    Action::Reload(tokens)
                }
                Err(e) => {
                    self.toast(ToastKind::Warn, e);
                    Action::None
                }
            },
            "trust" if arg.is_empty() => {
                self.open_level();
                Action::None
            }
            "trust" => match arg.parse() {
                Ok(level) => Action::SetLevel(level),
                Err(e) => {
                    self.entries.push(Entry::Error(e));
                    Action::None
                }
            },
            "effort" if arg.is_empty() => {
                self.open_effort();
                Action::None
            }
            "effort" if arg == "default" => Action::SetEffort(None),
            "effort" => match smith_config::Effort::parse(arg) {
                Some(effort) => Action::SetEffort(Some(effort)),
                None => {
                    self.entries.push(Entry::Error(format!(
                        "unknown effort {arg:?}: off, low, medium, high or default"
                    )));
                    Action::None
                }
            },
            "resume" if arg.is_empty() => Action::Sessions,
            "resume" => Action::Resume(arg.to_owned()),
            // A custom command: sent like a prompt (queued while busy); the session fills in its template.
            other if self.custom.iter().any(|c| c.name == other) => {
                self.send_prompt(text.to_owned())
            }
            other => {
                self.entries
                    .push(Entry::Error(format!("unknown command /{other}; try /help")));
                Action::None
            }
        }
    }

    /// `/copy`: copies the last reply, last fenced code block (`code`), or whole transcript (`all`).
    fn copy_command(&mut self, arg: &str) -> Action {
        match arg {
            "" => {
                let Some(text) = self.entries.iter().rev().find_map(|e| match e {
                    Entry::Assistant(t) if !t.trim().is_empty() => Some(t.clone()),
                    _ => None,
                }) else {
                    self.toast(ToastKind::Info, "no assistant reply to copy yet");
                    return Action::None;
                };
                let chars = text.chars().count();
                Action::Copy {
                    text,
                    label: format!("copied last reply ({chars} chars)"),
                }
            }
            "code" => {
                let found = self.entries.iter().rev().find_map(|e| match e {
                    Entry::Assistant(t) => clipboard::last_code_block(t),
                    _ => None,
                });
                let Some((lang, code)) = found else {
                    self.toast(ToastKind::Info, "no code block to copy");
                    return Action::None;
                };
                let lines = code.lines().count();
                let unit = if lines == 1 { "line" } else { "lines" };
                let label = if lang.is_empty() {
                    format!("copied last code block ({lines} {unit})")
                } else {
                    format!("copied last {lang} code block ({lines} {unit})")
                };
                Action::Copy { text: code, label }
            }
            "all" => {
                let mut parts = Vec::new();
                for entry in &self.entries {
                    match entry {
                        Entry::User(t) => parts.push(format!("User:\n{t}")),
                        Entry::Assistant(t) => parts.push(format!("Assistant:\n{t}")),
                        Entry::Tool { title, output, .. } => {
                            if output.is_empty() {
                                parts.push(format!("Tool: {title}"));
                            } else {
                                parts.push(format!("Tool: {title}\n{output}"));
                            }
                        }
                        Entry::Error(t) => parts.push(format!("Error: {t}")),
                        Entry::Reasoning(_) | Entry::Notice(_) => {}
                    }
                }
                if parts.is_empty() {
                    self.toast(ToastKind::Info, "nothing in the conversation to copy yet");
                    return Action::None;
                }
                let text = parts.join("\n\n");
                let lines = text.lines().count();
                Action::Copy {
                    text,
                    label: format!("copied conversation ({lines} lines)"),
                }
            }
            other => {
                self.toast(
                    ToastKind::Warn,
                    format!("unknown /copy target {other:?}: use /copy, /copy code, or /copy all"),
                );
                Action::None
            }
        }
    }

    /// `/panel`: toggles the panel, or resizes it (`/panel <width>`, `/panel wider`, `/panel narrower`).
    fn panel_command(&mut self, arg: &str) -> Action {
        match arg {
            "" => Action::TogglePanel,
            "wider" | "+" => Action::ResizePanel(PanelResize::Delta(6)),
            "narrower" | "-" => Action::ResizePanel(PanelResize::Delta(-6)),
            n => match n.parse::<u16>() {
                Ok(width) if width >= crate::panel::MIN_WIDTH => {
                    Action::ResizePanel(PanelResize::Set(width))
                }
                _ => {
                    self.toast(
                        ToastKind::Warn,
                        format!(
                            "/panel takes a width ({}–{}), wider, or narrower",
                            crate::panel::MIN_WIDTH,
                            crate::panel::MAX_WIDTH
                        ),
                    );
                    Action::None
                }
            },
        }
    }

    /// `/chat`: list the chats; `/chat new [name]`; `/chat <n>`; `/chat close`.
    fn chat_command(&mut self, arg: &str) -> Action {
        let (word, rest) = arg.split_once(' ').unwrap_or((arg, ""));
        match word {
            "" => {
                let list: Vec<String> = self
                    .tabs
                    .iter()
                    .enumerate()
                    .map(|(i, tab)| {
                        let mark = if i == self.active_tab {
                            " (this one)"
                        } else {
                            ""
                        };
                        format!("  {} {}{mark}", i + 1, tab.name)
                    })
                    .collect();
                self.entries.push(Entry::Notice(format!(
                    "chats:\n{}\nCtrl+N or /chat new opens one; Alt+1…9, Alt+←/→, a click on a tab or /chat <n> switch; /chat close \
                     closes this one",
                    list.join("\n")
                )));
                Action::None
            }
            "new" => Action::NewChat(
                Some(rest.trim())
                    .filter(|n| !n.is_empty())
                    .map(str::to_owned),
            ),
            "close" => Action::CloseChat,
            n => match n.parse::<usize>() {
                Ok(n) if (1..=self.tabs.len().max(1)).contains(&n) => Action::SelectChat(n - 1),
                _ => {
                    self.entries
                        .push(Entry::Error(format!("no chat {n:?}; /chat lists them")));
                    Action::None
                }
            },
        }
    }

    /// `/open <path>`: a chat in another project folder.
    fn open_command(&mut self, arg: &str) -> Action {
        let path = arg.trim();
        if path.is_empty() {
            self.entries.push(Entry::Error(
                "/open <path> opens a chat in that project folder".into(),
            ));
            return Action::None;
        }
        Action::OpenProject(path.to_owned())
    }

    /// `/worktree`: where this chat works; `new [--repo path] [name]`; `commit [message]`;
    /// `remove [--force]`.
    fn worktree_command(&mut self, arg: &str) -> Action {
        let (word, rest) = arg.split_once(' ').unwrap_or((arg, ""));
        let rest = rest.trim();
        match word {
            "" => Action::Worktree(WorktreeCommand::Status),
            "new" => match worktree_new_args(rest) {
                Ok((name, repo)) => Action::NewWorktreeChat { name, repo },
                Err(e) => {
                    self.entries.push(Entry::Error(e));
                    Action::None
                }
            },
            "commit" => Action::Worktree(WorktreeCommand::Commit(rest.to_owned())),
            "remove" if rest.is_empty() || rest == "--force" => {
                Action::Worktree(WorktreeCommand::Remove {
                    force: rest == "--force",
                })
            }
            _ => {
                self.entries.push(Entry::Error(
                    "/worktree · /worktree new [--repo path] [name] · /worktree commit [message] · /worktree remove [--force]"
                        .into(),
                ));
                Action::None
            }
        }
    }

    /// `/goal`: alone, where the goal stands; `stop`, stops it; otherwise starts one. `typed` is the whole line.
    fn goal_command(&mut self, arg: &str, typed: String) -> Action {
        let running = self.goal.as_ref().is_some_and(|g| g.active);
        match arg {
            "" => {
                let note = match &self.goal {
                    Some(g) => format!(
                        "goal: {}\nround {} of {}, {}{}",
                        g.text,
                        g.round,
                        g.max_rounds,
                        goal_state(&g.state),
                        if g.active { "" } else { " (ended)" }
                    ),
                    None => "/goal <what to achieve> [--until \"<command>\"] keeps the agent working until \
                             it's done: the command passes (exit code 0), its to-do list is finished, and \
                             without a command, it says so. /goal stop (or Esc) stops it."
                        .into(),
                };
                self.entries.push(Entry::Notice(note));
                Action::None
            }
            "stop" if running => Action::Cancel,
            "stop" => {
                self.toast(ToastKind::Info, "no goal is running");
                Action::None
            }
            _ if self.busy => {
                self.toast(
                    ToastKind::Warn,
                    "a prompt is running: start the goal when it ends (or press Esc)",
                );
                Action::None
            }
            _ if self.status.mode == Mode::Plan => {
                self.toast(
                    ToastKind::Warn,
                    "plan mode only reads and plans; Shift+Tab to another mode to work on a goal",
                );
                Action::None
            }
            _ => match smith_core::Goal::parse(arg) {
                Ok(goal) => {
                    if self.status.mode == Mode::Approval(ApprovalMode::Ask) {
                        self.entries.push(Entry::Notice(
                            "ask mode: each edit and command still waits for you; Shift+Tab to auto-edit \
                             or auto to let the goal run on its own"
                                .into(),
                        ));
                    }
                    self.history.push(typed.clone());
                    self.history_pos = None;
                    self.start_prompt(typed);
                    Action::Goal(goal)
                }
                Err(e) => {
                    self.entries.push(Entry::Error(e));
                    Action::None
                }
            },
        }
    }

    /// Offers the effort levels, the current one selected.
    fn open_effort(&mut self) {
        use smith_config::Effort;
        let describe = |e: Effort| match e {
            Effort::Off => "no thinking: answers start at once and use less context",
            Effort::Low => "a little thinking",
            Effort::Medium => "more thinking",
            Effort::High => "the most thinking: slower, for hard problems",
        };
        let mut choices = vec![Choice::new(
            "default",
            "whatever the model does on its own (smith sends nothing)",
        )];
        choices.extend(
            Effort::ALL
                .iter()
                .map(|e| Choice::new(e.as_str(), describe(*e))),
        );
        let current = self
            .status
            .effort
            .and_then(|e| Effort::ALL.iter().position(|x| *x == e))
            .map_or(0, |i| i + 1);
        self.picker = Some(
            Picker::new(
                "How hard the model thinks",
                "For this chat, from the next request. Each provider gets its own option (reasoning_effort, \
                 Claude's effort); Claude models can't switch thinking off, so off asks for low. To keep a \
                 setting, put effort = \"off\" under the model in config.toml.",
                choices,
            )
            .selecting(current),
        );
        self.picker_kind = PickerKind::Effort;
    }

    /// Offers the levels for this workspace.
    fn open_level(&mut self) {
        use smith_config::TrustLevel;
        let current = self.status.level;
        let choices = TrustLevel::ALL
            .iter()
            .map(|l| Choice::new(l.as_str(), l.describe()))
            .collect();
        self.picker = Some(
            Picker::new(
                "How much the agent may do in this workspace without asking",
                "Saved in your own config, for this folder only. Denied files, your deny and ask rules, limits and \
                 the audit log stay at every level, and leaving the sandbox still asks. It doesn't trust the \
                 project's own config.",
                choices,
            )
            .selecting(TrustLevel::ALL.iter().position(|l| *l == current).unwrap_or(0)),
        );
        self.picker_kind = PickerKind::Level;
    }
}

/// A goal's state in a few words.
pub(crate) fn goal_state(state: &smith_core::GoalState) -> String {
    use smith_core::GoalState;
    match state {
        GoalState::Working => "working".into(),
        GoalState::Checking => "running the check".into(),
        GoalState::NotYet { why } => format!("not met yet: {why}"),
        GoalState::Met => "met".into(),
        GoalState::Blocked { why } => format!("blocked: {why}"),
        GoalState::Stopped { why } => format!("stopped: {why}"),
    }
}

/// The context size given to `/reload`: none, a number of tokens, or thousands of them (`16k` is 16384).
pub(super) fn context_tokens(arg: &str) -> Result<Option<u64>, String> {
    let arg = arg.trim().to_ascii_lowercase();
    if arg.is_empty() {
        return Ok(None);
    }
    let (digits, scale) = match arg.strip_suffix('k') {
        Some(d) => (d, 1024),
        None => (arg.as_str(), 1),
    };
    match digits.trim().parse::<u64>() {
        Ok(n) if n > 0 && n.checked_mul(scale).is_some_and(|v| v >= 512) => {
            Ok(n.checked_mul(scale))
        }
        _ => Err(format!(
            "/reload takes a context size in tokens, like /reload 16384 or /reload 16k (not {arg:?})"
        )),
    }
}

/// The arguments of `/worktree new`: `[--repo <path>] [name]`. The path is one word, or in double quotes when it
/// has spaces; the rest is the worktree's name.
pub(super) fn worktree_new_args(rest: &str) -> Result<(Option<String>, Option<String>), String> {
    let rest = rest.trim();
    let name = |text: &str| {
        Some(text.trim())
            .filter(|n| !n.is_empty())
            .map(str::to_owned)
    };
    let Some(after) = rest.strip_prefix("--repo") else {
        return Ok((name(rest), None));
    };
    // `--repository` and the like aren't this flag.
    if !after.is_empty() && !after.starts_with(char::is_whitespace) {
        return Ok((name(rest), None));
    }
    let after = after.trim_start();
    let (path, left) = match after.strip_prefix('"') {
        Some(quoted) => quoted
            .split_once('"')
            .ok_or("the path after --repo has an opening quote but no closing one")?,
        None => after.split_once(char::is_whitespace).unwrap_or((after, "")),
    };
    if path.is_empty() {
        return Err("/worktree new --repo needs the path of a repository".into());
    }
    Ok((name(left), Some(path.to_owned())))
}
