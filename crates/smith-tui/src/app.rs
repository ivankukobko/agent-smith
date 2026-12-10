//! The UI's state and how keys and agent events change it. No terminal here, so it can be tested directly.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use smith_core::{AgentEvent, ApprovalRequest, StopReason, TurnReport};

use smith_config::ApprovalMode;

use crate::picker::{Choice, Picked, Picker};

/// How the agent works: plan first (read-only, ends with a plan), or one of the approval modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Plan,
    Approval(ApprovalMode),
}

impl Default for Mode {
    fn default() -> Self {
        Mode::Approval(ApprovalMode::Ask)
    }
}

impl Mode {
    /// Shift+Tab goes ask → auto-edit → auto → plan → ask. Read-only is left out (`/mode read-only`).
    pub fn next(self) -> Self {
        match self {
            Mode::Approval(ApprovalMode::Ask) => Mode::Approval(ApprovalMode::AutoEdit),
            Mode::Approval(ApprovalMode::AutoEdit) => Mode::Approval(ApprovalMode::Auto),
            Mode::Approval(ApprovalMode::Auto) => Mode::Plan,
            Mode::Plan | Mode::Approval(ApprovalMode::ReadOnly) => {
                Mode::Approval(ApprovalMode::Ask)
            }
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        if name == "plan" {
            return Some(Mode::Plan);
        }
        ApprovalMode::ALL
            .into_iter()
            .find(|m| m.as_str() == name)
            .map(Mode::Approval)
    }

    /// The approval mode the policy runs in: plan mode only reads.
    pub fn approval(self) -> ApprovalMode {
        match self {
            Mode::Plan => ApprovalMode::ReadOnly,
            Mode::Approval(m) => m,
        }
    }

    /// What the mode lets the agent do, for the user.
    pub fn describe(self) -> &'static str {
        match self {
            Mode::Plan => "reads and proposes a plan; changes nothing",
            Mode::Approval(ApprovalMode::ReadOnly) => "only reads",
            Mode::Approval(ApprovalMode::Ask) => "asks before each edit and command",
            Mode::Approval(ApprovalMode::AutoEdit) => "edits without asking; asks before commands",
            Mode::Approval(ApprovalMode::Auto) => {
                "edits and runs sandboxed commands without asking"
            }
        }
    }
}

impl std::fmt::Display for Mode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Mode::Plan => f.write_str("plan"),
            Mode::Approval(m) => f.write_str(m.as_str()),
        }
    }
}

/// What the open picker is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PickerKind {
    #[default]
    Model,
    /// After a plan: carry it out, and in which mode.
    Plan,
}

/// Lines of a tool's output shown under it.
const OUTPUT_PREVIEW_LINES: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolState {
    Running,
    Done,
    Failed,
}

/// One block of the transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    User(String),
    Assistant(String),
    Reasoning(String),
    Tool {
        id: String,
        title: String,
        state: ToolState,
        /// The first lines of the output.
        preview: String,
    },
    Notice(String),
    Error(String),
}

/// What the event loop should do after a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    None,
    Submit(String),
    Cancel,
    Quit,
    Undo,
    Clear,
    /// The answer to the open approval: allow, and allow for the rest of the session.
    Answer {
        allow: bool,
        always: bool,
    },
    /// Open the model picker.
    Models,
    /// Switch to `id` (`provider/model`); `save` makes it the default too.
    SwitchModel {
        id: String,
        save: bool,
    },
    /// Switch to the mode (the first); the second is the one before, to go back to if that fails.
    SetMode(Mode, Mode),
    /// Switch to the mode, then send the prompt.
    SetModeAndSend(Mode, Mode, String),
}

/// An approval waiting for the user.
#[derive(Debug, Clone)]
pub struct Pending {
    pub request: ApprovalRequest,
}

/// What the status line shows.
#[derive(Debug, Clone, Default)]
pub struct Status {
    pub model: String,
    pub mode: Mode,
    pub root: String,
    pub tokens: u64,
    pub cost_usd: Option<f64>,
}

#[derive(Debug, Default)]
pub struct App {
    pub entries: Vec<Entry>,
    pub input: String,
    /// Cursor position in `input`, in chars.
    pub cursor: usize,
    /// A prompt is running.
    pub busy: bool,
    pub status: Status,
    pub pending: Option<Pending>,
    /// The model picker, when open.
    pub picker: Option<Picker>,
    pub picker_kind: PickerKind,
    /// Lines scrolled up from the bottom; 0 follows new output.
    pub scroll: usize,
    history: Vec<String>,
    /// Position while browsing `history` with Up/Down.
    history_pos: Option<usize>,
}

/// Sent when the user accepts a plan.
const PLAN_GO: &str = "Go ahead: carry out the plan.";

pub const HELP: &str = "Shift+Tab switches mode (ask → auto-edit → auto → plan) · Enter sends · Alt+Enter adds a line · Ctrl+C cancels a running prompt, clears the input, or \
quits · PageUp/PageDown scroll · Up/Down recall earlier prompts\n\
/mode shows the modes · /model picks a model (or /model provider/name) · /undo reverts the files changed by the last prompt · /clear starts \
a new conversation · /help · /quit";

impl App {
    pub fn new(status: Status) -> Self {
        Self {
            status,
            ..Self::default()
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Action {
        if key.kind == KeyEventKind::Release {
            return Action::None;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if self.pending.is_some() {
            return match key.code {
                KeyCode::Char('y') | KeyCode::Enter => self.answer(true, false),
                KeyCode::Char('a') if self.always_offered() => self.answer(true, true),
                KeyCode::Char('n') | KeyCode::Esc => self.answer(false, false),
                KeyCode::Char('c') if ctrl => self.answer(false, false),
                _ => Action::None,
            };
        }
        if let Some(picker) = &mut self.picker {
            return match picker.handle_key(key) {
                Picked::Open => Action::None,
                Picked::Cancelled => {
                    self.picker = None;
                    Action::None
                }
                Picked::Chosen { index, save } => {
                    let id = picker.choices[index].label.clone();
                    self.picker = None;
                    match self.picker_kind {
                        PickerKind::Model => Action::SwitchModel { id, save },
                        PickerKind::Plan => {
                            let mode = match index {
                                0 => Mode::Approval(ApprovalMode::AutoEdit),
                                1 => Mode::Approval(ApprovalMode::Ask),
                                _ => return Action::None,
                            };
                            let previous = std::mem::replace(&mut self.status.mode, mode);
                            Action::SetModeAndSend(
                                mode,
                                previous,
                                self.start_prompt(PLAN_GO.to_owned()),
                            )
                        }
                    }
                }
            };
        }
        match key.code {
            KeyCode::Char('c') if ctrl => {
                if self.busy {
                    Action::Cancel
                } else if !self.input.is_empty() {
                    self.set_input(String::new());
                    Action::None
                } else {
                    Action::Quit
                }
            }
            KeyCode::Char('d') if ctrl && self.input.is_empty() && !self.busy => Action::Quit,
            KeyCode::BackTab => self.change_mode(self.status.mode.next()),
            KeyCode::Char('u') if ctrl => {
                self.set_input(String::new());
                Action::None
            }
            KeyCode::Char('a') if ctrl => {
                self.cursor = 0;
                Action::None
            }
            KeyCode::Char('e') if ctrl => {
                self.cursor = self.input.chars().count();
                Action::None
            }
            KeyCode::Enter
                if key
                    .modifiers
                    .intersects(KeyModifiers::ALT | KeyModifiers::SHIFT) =>
            {
                self.insert('\n');
                Action::None
            }
            KeyCode::Enter => self.submit(),
            KeyCode::Char(c) if !ctrl => {
                self.insert(c);
                Action::None
            }
            KeyCode::Backspace => {
                if self.cursor > 0 {
                    self.cursor -= 1;
                    self.remove_at(self.cursor);
                }
                Action::None
            }
            KeyCode::Delete => {
                self.remove_at(self.cursor);
                Action::None
            }
            KeyCode::Left => {
                self.cursor = self.cursor.saturating_sub(1);
                Action::None
            }
            KeyCode::Right => {
                self.cursor = (self.cursor + 1).min(self.input.chars().count());
                Action::None
            }
            KeyCode::Home => {
                self.cursor = 0;
                Action::None
            }
            KeyCode::End => {
                self.cursor = self.input.chars().count();
                Action::None
            }
            KeyCode::Up if self.history_pos.is_some() || !self.input.contains('\n') => {
                self.recall(true);
                Action::None
            }
            KeyCode::Down if self.history_pos.is_some() || !self.input.contains('\n') => {
                self.recall(false);
                Action::None
            }
            KeyCode::PageUp => {
                self.scroll += 10;
                Action::None
            }
            KeyCode::PageDown => {
                self.scroll = self.scroll.saturating_sub(10);
                Action::None
            }
            _ => Action::None,
        }
    }

    fn always_offered(&self) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|p| p.request.scope.is_some())
    }

    fn answer(&mut self, allow: bool, always: bool) -> Action {
        if let Some(p) = self.pending.take() {
            let how = match (allow, always) {
                (true, true) => format!(
                    "allowed for this session: {}",
                    p.request.scope.as_deref().unwrap_or(&p.request.title)
                ),
                (true, false) => format!("allowed: {}", p.request.title),
                (false, _) => format!("denied: {}", p.request.title),
            };
            self.entries.push(Entry::Notice(how));
        }
        Action::Answer { allow, always }
    }

    fn submit(&mut self) -> Action {
        let text = self.input.trim().to_owned();
        if text.is_empty() {
            return Action::None;
        }
        if let Some(command) = text.strip_prefix('/') {
            self.set_input(String::new());
            let (command, arg) = command
                .trim()
                .split_once(' ')
                .map_or((command.trim(), ""), |(c, a)| (c, a.trim()));
            return match command {
                "quit" | "exit" | "q" => Action::Quit,
                "help" | "?" => {
                    self.entries.push(Entry::Notice(HELP.to_owned()));
                    Action::None
                }
                "model" | "undo" | "clear" if self.busy => {
                    self.entries.push(Entry::Notice(
                        "wait for the prompt to finish, or press Ctrl+C".into(),
                    ));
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
                "model" if arg.is_empty() => Action::Models,
                "model" => Action::SwitchModel {
                    id: arg.to_owned(),
                    save: false,
                },
                "undo" => Action::Undo,
                "clear" => {
                    self.entries.clear();
                    Action::Clear
                }
                other => {
                    self.entries
                        .push(Entry::Error(format!("unknown command /{other}; try /help")));
                    Action::None
                }
            };
        }
        if self.busy {
            return Action::None;
        }
        self.history.push(text.clone());
        self.history_pos = None;
        self.set_input(String::new());
        Action::Submit(self.start_prompt(text))
    }

    /// Shows `text` as the user's prompt and marks the app busy; returns it, to send.
    fn start_prompt(&mut self, text: String) -> String {
        self.entries.push(Entry::User(text.clone()));
        self.busy = true;
        self.scroll = 0;
        text
    }

    fn change_mode(&mut self, mode: Mode) -> Action {
        if self.busy {
            self.entries.push(Entry::Notice(
                "the mode can change when this prompt finishes (or press Ctrl+C)".into(),
            ));
            return Action::None;
        }
        // Shown at once, so a quick second Shift+Tab moves on from here.
        let previous = std::mem::replace(&mut self.status.mode, mode);
        Action::SetMode(mode, previous)
    }

    /// After a prompt in plan mode: offer to carry the plan out.
    fn offer_plan(&mut self) {
        self.picker_kind = PickerKind::Plan;
        self.picker = Some(Picker::new(
            "Carry out this plan?",
            "The agent proposed a plan above. Carrying it out leaves plan mode.",
            vec![
                Choice::new(
                    "Yes, in auto-edit mode",
                    "edits without asking; asks before commands",
                ),
                Choice::new("Yes, in ask mode", "asks before each edit and command"),
                Choice::new("No, keep planning", "stay in plan mode; say what to change"),
            ],
        ));
    }

    fn recall(&mut self, older: bool) {
        if self.history.is_empty() {
            return;
        }
        let pos = match (self.history_pos, older) {
            (None, true) => self.history.len() - 1,
            (None, false) => return,
            (Some(p), true) => p.saturating_sub(1),
            (Some(p), false) if p + 1 < self.history.len() => p + 1,
            (Some(_), false) => {
                self.history_pos = None;
                self.set_input(String::new());
                return;
            }
        };
        self.history_pos = Some(pos);
        self.set_input(self.history[pos].clone());
    }

    fn set_input(&mut self, text: String) {
        self.cursor = text.chars().count();
        self.input = text;
    }

    fn byte_index(&self, chars: usize) -> usize {
        self.input
            .char_indices()
            .nth(chars)
            .map_or(self.input.len(), |(i, _)| i)
    }

    fn insert(&mut self, c: char) {
        let at = self.byte_index(self.cursor);
        self.input.insert(at, c);
        self.cursor += 1;
    }

    fn remove_at(&mut self, chars: usize) {
        if chars < self.input.chars().count() {
            let at = self.byte_index(chars);
            self.input.remove(at);
        }
    }

    /// Opens the model picker on `models`, with the current one selected.
    pub fn open_models(&mut self, models: Vec<Choice>) {
        if models.is_empty() {
            self.entries.push(Entry::Error(
                "no models found: configure one in config.toml, or start Ollama or LM Studio"
                    .into(),
            ));
            return;
        }
        let current = models
            .iter()
            .position(|m| m.label == self.status.model)
            .unwrap_or(0);
        self.picker_kind = PickerKind::Model;
        self.picker = Some(
            Picker::new(
                "Model",
                format!(
                    "Now: {}. The conversation carries on with the model you pick.",
                    self.status.model
                ),
                models,
            )
            .with_save_key()
            .selecting(current),
        );
    }

    /// Pasted text goes into the prompt as typed, newlines included (it is not sent).
    pub fn paste(&mut self, text: &str) {
        if self.pending.is_some() || self.picker.is_some() {
            return;
        }
        for c in text.replace("\r\n", "\n").replace('\r', "\n").chars() {
            self.insert(c);
        }
    }

    pub fn on_event(&mut self, event: AgentEvent) {
        match event {
            AgentEvent::TurnStarted { .. } => {}
            AgentEvent::TextDelta { text } => match self.entries.last_mut() {
                Some(Entry::Assistant(s)) => s.push_str(&text),
                _ => self.entries.push(Entry::Assistant(text)),
            },
            AgentEvent::ReasoningDelta { text } => match self.entries.last_mut() {
                Some(Entry::Reasoning(s)) => s.push_str(&text),
                _ => self.entries.push(Entry::Reasoning(text)),
            },
            AgentEvent::ToolCall { id, title, .. } => self.entries.push(Entry::Tool {
                id,
                title,
                state: ToolState::Running,
                preview: String::new(),
            }),
            AgentEvent::ToolResult {
                id,
                is_error,
                output,
                ..
            } => {
                let found = self.entries.iter_mut().rev().find_map(|e| match e {
                    Entry::Tool {
                        id: tool_id,
                        state,
                        preview,
                        ..
                    } if *tool_id == id => Some((state, preview)),
                    _ => None,
                });
                if let Some((state, preview)) = found {
                    *state = if is_error {
                        ToolState::Failed
                    } else {
                        ToolState::Done
                    };
                    *preview = preview_of(&output);
                }
            }
            AgentEvent::Usage { usage, cost_usd } => {
                self.status.tokens = usage.total();
                self.status.cost_usd = cost_usd;
            }
            AgentEvent::Notice { message } => self.entries.push(Entry::Notice(message)),
        }
    }

    /// A prompt finished.
    pub fn finished(&mut self, result: Result<TurnReport, String>) {
        self.busy = false;
        self.pending = None;
        match result {
            Ok(report) => {
                self.status.tokens = report.usage.total();
                self.status.cost_usd = report.cost_usd;
                let why = match report.stop {
                    StopReason::EndTurn => {
                        if self.status.mode == Mode::Plan
                            && matches!(self.entries.last(), Some(Entry::Assistant(_)))
                        {
                            self.offer_plan();
                        }
                        return;
                    }
                    StopReason::Cancelled => "cancelled".to_owned(),
                    StopReason::LimitReached { limit } => format!("stopped: {limit} limit reached"),
                    StopReason::Stuck { detail } => {
                        format!("stopped, the agent looks stuck: {detail}")
                    }
                };
                self.entries.push(Entry::Notice(why));
            }
            Err(e) => self.entries.push(Entry::Error(e)),
        }
    }
}

fn preview_of(output: &str) -> String {
    let lines: Vec<&str> = output.lines().collect();
    let mut preview: Vec<String> = lines
        .iter()
        .take(OUTPUT_PREVIEW_LINES)
        .map(|l| l.chars().take(300).collect())
        .collect();
    if lines.len() > OUTPUT_PREVIEW_LINES {
        preview.push(format!(
            "… {} more lines",
            lines.len() - OUTPUT_PREVIEW_LINES
        ));
    }
    preview.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    fn typed(app: &mut App, text: &str) {
        for c in text.chars() {
            app.handle_key(key(KeyCode::Char(c)));
        }
    }

    #[test]
    fn editing_and_history() {
        let mut app = App::default();
        typed(&mut app, "héllo");
        app.handle_key(key(KeyCode::Left));
        app.handle_key(key(KeyCode::Backspace));
        assert_eq!(app.input, "hélo");
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
        typed(&mut app, "x");
        assert_eq!(app.input, "hél\nxo");
        assert_eq!(
            app.handle_key(key(KeyCode::Enter)),
            Action::Submit("hél\nxo".into())
        );
        assert!(app.busy && app.input.is_empty());
        // Busy: Enter doesn't send, Ctrl+C cancels.
        typed(&mut app, "next");
        assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::None);
        assert_eq!(app.handle_key(ctrl('c')), Action::Cancel);
        app.finished(Err("boom".into()));
        assert_eq!(app.entries.last(), Some(&Entry::Error("boom".into())));
        // Idle: Ctrl+C clears the input, then quits.
        assert_eq!(app.handle_key(ctrl('c')), Action::None);
        assert!(app.input.is_empty());
        app.handle_key(key(KeyCode::Up));
        assert_eq!(app.input, "hél\nxo");
        app.handle_key(key(KeyCode::Down));
        assert!(app.input.is_empty());
        assert_eq!(app.handle_key(ctrl('c')), Action::Quit);
    }

    #[test]
    fn approvals_take_the_keys() {
        let mut app = App {
            pending: Some(Pending {
                request: ApprovalRequest {
                    id: "1".into(),
                    tool: "exec".into(),
                    title: "Run cargo test".into(),
                    input: json!({}),
                    reason: "commands ask".into(),
                    scope: None,
                },
            }),
            ..App::default()
        };
        // No scope: "always" isn't offered, so `a` does nothing.
        assert_eq!(app.handle_key(key(KeyCode::Char('a'))), Action::None);
        assert!(app.input.is_empty());
        assert_eq!(
            app.handle_key(key(KeyCode::Char('n'))),
            Action::Answer {
                allow: false,
                always: false
            }
        );
        assert!(app.pending.is_none());
        assert_eq!(
            app.entries.last(),
            Some(&Entry::Notice("denied: Run cargo test".into()))
        );
    }

    #[test]
    fn accepting_a_plan_switches_mode_and_sends_the_go_ahead() {
        let mut app = App::new(Status {
            mode: Mode::Plan,
            ..Status::default()
        });
        app.handle_key(key(KeyCode::Char('x')));
        app.handle_key(key(KeyCode::Enter));
        app.on_event(AgentEvent::TextDelta {
            text: "1. Do it".into(),
        });
        app.finished(Ok(TurnReport {
            stop: StopReason::EndTurn,
            text: "1. Do it".into(),
            turns: 1,
            tool_calls: 0,
            usage: smith_core::Usage::default(),
            cost_usd: None,
            duration_ms: 1,
        }));
        assert!(app.picker.is_some());
        assert_eq!(
            app.handle_key(key(KeyCode::Enter)),
            Action::SetModeAndSend(
                Mode::Approval(ApprovalMode::AutoEdit),
                Mode::Plan,
                PLAN_GO.to_owned()
            )
        );
        assert_eq!(app.status.mode, Mode::Approval(ApprovalMode::AutoEdit));
        assert!(app.busy);
        assert_eq!(app.entries.last(), Some(&Entry::User(PLAN_GO.to_owned())));
        assert_eq!(
            Mode::parse("auto-edit"),
            Some(Mode::Approval(ApprovalMode::AutoEdit))
        );
        assert_eq!(Mode::parse("nope"), None);
    }

    #[test]
    fn events_build_the_transcript() {
        let mut app = App::default();
        app.on_event(AgentEvent::TextDelta { text: "Hel".into() });
        app.on_event(AgentEvent::TextDelta { text: "lo".into() });
        app.on_event(AgentEvent::ToolCall {
            id: "t".into(),
            name: "read_file".into(),
            input: json!({}),
            title: "Read a".into(),
            activity: smith_core::Activity::Read,
            locations: vec![],
        });
        app.on_event(AgentEvent::ToolResult {
            id: "t".into(),
            name: "read_file".into(),
            is_error: true,
            output: "1\n2\n3\n4\n5\n6".into(),
        });
        assert_eq!(app.entries[0], Entry::Assistant("Hello".into()));
        assert_eq!(
            app.entries[1],
            Entry::Tool {
                id: "t".into(),
                title: "Read a".into(),
                state: ToolState::Failed,
                preview: "1\n2\n3\n4\n… 2 more lines".into(),
            }
        );
    }
}
