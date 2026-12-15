//! The UI's state and how keys and agent events change it. No terminal here, so it can be tested directly.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use smith_core::{AgentEvent, ApprovalRequest, Speed, StopReason, TurnReport};

use smith_config::ApprovalMode;

use crate::appearance::Appearance;
use crate::clipboard;
use crate::complete::{self, Completion};
use crate::picker::{Choice, Picked, Picker};
use crate::toast::{self, Toast, ToastKind};
use crate::viewer::{Viewer, ViewerAction};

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
    /// A saved conversation to resume.
    Session,
    /// How hard the model thinks: the model's default, then each [`smith_config::Effort`].
    Effort,
    /// A prompt to go back to before.
    RewindTo,
    /// What goes back (the conversation, the files): for the rewind point at this place in `rewind_points`.
    RewindHow(usize),
    /// Close a chat that is working: its prompt is stopped first.
    CloseChat,
    /// Confirming the deletion of the saved conversation in `delete_target`.
    DeleteSession,
    /// Reverse search through prompt history (`Ctrl+R`).
    History,
    /// Fuzzy command palette (`Ctrl+P`).
    Palette,
}

/// An item in the `Ctrl+P` command palette.
#[derive(Debug, Clone, PartialEq, Eq)]
enum PaletteAction {
    Command(String),
    FillCommand(String),
    Mode(Mode),
    ToggleReasoning,
    SearchTranscript,
    SearchHistory,
    OpenEditor,
    OpenLastTool,
    TogglePanel,
    NewChat,
}

/// Incremental search state over the transcript (`Ctrl+F`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TranscriptSearch {
    /// Whether the search bar currently captures keystrokes.
    pub active: bool,
    /// Case-insensitive search query.
    pub query: String,
    /// Matching row indices in the rendered transcript.
    pub match_rows: Vec<usize>,
    /// Focused index into [`Self::match_rows`].
    pub current: usize,
    /// Pending scroll jump applied on the next draw.
    pub(crate) jump: bool,
}

/// What a click on a transcript row activates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TranscriptTarget {
    /// Open the tool call at this index in `App::entries`.
    Tool(usize),
    /// Expand or collapse the reasoning block at this index in `App::entries`.
    Reasoning(usize),
}

/// A clickable action button in the approval popup, paired with its drawn screen rect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ApprovalButton {
    Allow,
    ViewDiff,
    Always,
    Feedback,
    Deny,
    SendFeedback,
    CancelFeedback,
}

/// How `/panel` or `Alt+[`/`Alt+]` changes the side panel's width.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelResize {
    Delta(i16),
    Set(u16),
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
        /// What the call changes (a unified diff), when the tool said.
        diff: String,
        /// The whole output, for Ctrl+O.
        output: String,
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
    /// The answer to the open approval: allow, allow for the rest of the session, and optional denial feedback.
    Answer {
        allow: bool,
        always: bool,
        feedback: Option<String>,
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
    /// Show the workspace's changes (`git diff`).
    Diff,
    /// Run a command the user typed after `!`.
    Shell(String),
    /// Load the workspace's file list, for `@` completion.
    ListFiles,
    /// List the saved conversations, to pick one to resume.
    Sessions,
    /// Resume the saved conversation with this id.
    Resume(String),
    /// Delete the saved conversation with this id.
    DeleteSession(String),
    /// Set how hard the model thinks; `None` goes back to the model's default.
    SetEffort(Option<smith_config::Effort>),
    /// Work towards a goal over as many prompts as it takes.
    Goal(smith_core::Goal),
    /// `/compact`: what to keep especially.
    Compact(String),
    /// `/reload`: load the model again on its local server, with this context or the configured one.
    Reload(Option<u64>),
    /// List the prompts to rewind to.
    RewindPoints,
    /// Go back to before prompt `index`: the conversation, the files, or both.
    Rewind {
        index: usize,
        conversation: bool,
        files: bool,
    },
    /// Open a new chat on the same workspace (with this name, if given) and switch to it.
    NewChat(Option<String>),
    /// Open a new chat in a new git worktree (named after this, if given) and switch to it.
    NewWorktreeChat(Option<String>),
    /// `/worktree` in this chat.
    Worktree(WorktreeCommand),
    /// Switch to the chat at this index.
    SelectChat(usize),
    /// Switch to the next chat (`true`) or the previous one.
    NextChat(bool),
    /// Close this chat.
    CloseChat,
    /// Show or hide the side panel.
    TogglePanel,
    /// Resize the side panel.
    ResizePanel(PanelResize),
    /// Copy `text` to the clipboard via OSC 52, showing `label` in a toast.
    Copy {
        text: String,
        label: String,
    },
    /// Edit the current prompt in `$VISUAL` / `$EDITOR`.
    OpenEditor,
}

/// What `/worktree` asks of the chat it's typed in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorktreeCommand {
    /// Where the chat works, and its changes; or smith's worktrees of the repository.
    Status,
    /// Commit everything in the chat's worktree to its branch, with this message (empty: a default one).
    Commit(String),
    /// Delete the chat's worktree and close the chat; with `force`, even with uncommitted changes.
    Remove { force: bool },
}

/// An approval waiting for the user.
#[derive(Debug, Clone)]
pub struct Pending {
    pub request: ApprovalRequest,
    /// Whether `[f]` was pressed to type inline denial feedback.
    pub feedback_open: bool,
    /// Inline denial reason typed by the user.
    pub feedback: String,
}

impl Pending {
    pub fn new(request: ApprovalRequest) -> Self {
        Self {
            request,
            feedback_open: false,
            feedback: String::new(),
        }
    }
}

/// What the status line shows.
#[derive(Debug, Clone, Default)]
pub struct Status {
    pub model: String,
    pub mode: Mode,
    pub root: String,
    pub tokens: u64,
    pub cost_usd: Option<f64>,
    /// The last request's input tokens and the context window, when known.
    pub context: Option<(u64, Option<u64>)>,
    /// How fast the model answered the last request.
    pub speed: Option<Speed>,
    /// How hard the model thinks; `None` is the model's own default.
    pub effort: Option<smith_config::Effort>,
}

/// A local model server, as the footer shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerState {
    /// The provider's name in the config, such as `lmstudio`.
    pub provider: String,
    pub up: bool,
}

/// Whether an error from a model request means the server isn't reachable at all.
pub fn is_connection_error(error: &str) -> bool {
    let error = error.to_lowercase();
    error.contains("connection refused") || error.contains("connect error")
}

/// What to do when the model's local server isn't running.
pub fn server_hint(model: &str) -> String {
    match model.split_once('/').map(|(provider, _)| provider) {
        Some("lmstudio") => {
            "LM Studio isn't running. Start it, or run `lms server start`, then `lms load <model>`."
                .into()
        }
        Some("ollama") => "Ollama isn't running. Start it, or run `ollama serve`.".into(),
        _ => {
            "The model's server isn't running at its address. Start it, then send the prompt again."
                .into()
        }
    }
}

/// A goal, as the status line and the panel show it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoalView {
    pub text: String,
    pub round: u64,
    pub max_rounds: u64,
    pub state: smith_core::GoalState,
    /// Its rounds are still running.
    pub active: bool,
}

/// A chat, as the tab bar shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tab {
    pub name: String,
    /// Running a prompt.
    pub busy: bool,
    /// Waiting for an approval.
    pub asking: bool,
    /// Its model (`provider/model`).
    pub model: String,
}

#[derive(Debug, Default)]
pub struct App {
    pub entries: Vec<Entry>,
    pub input: String,
    /// Cursor position in `input`, in chars.
    pub cursor: usize,
    /// A prompt is running.
    pub busy: bool,
    /// When the current prompt, shell command, compaction or reload started, for the spinner and timer.
    pub busy_since: Option<std::time::Instant>,
    pub status: Status,
    /// Ephemeral UI feedback floating over the transcript.
    pub toasts: std::collections::VecDeque<Toast>,
    /// Terminal color capabilities (`NO_COLOR`, light vs. dark background).
    pub appearance: Appearance,
    /// Whether thinking/reasoning blocks are expanded by default (`Ctrl+T` toggles).
    pub show_reasoning: bool,
    /// Per-entry reasoning expand/collapse overrides toggled by clicking a block.
    reasoning_overrides: std::collections::HashSet<usize>,
    /// Last drawn transcript area and clickable targets per visible row.
    pub(crate) transcript_area: ratatui::layout::Rect,
    pub(crate) row_targets: Vec<Option<TranscriptTarget>>,
    /// Clickable button rects from the last drawn approval popup (empty when hidden or covered by the viewer).
    pub(crate) approval_buttons: Vec<(ratatui::layout::Rect, ApprovalButton)>,
    /// Cached rendered lines per transcript entry, keyed by entry hash and width.
    pub(crate) render_cache: crate::ui::RenderCache,
    /// Full prompt texts behind the open `Ctrl+R` history picker.
    history_choices: Vec<String>,
    /// Actions behind the open `Ctrl+P` command palette.
    palette_actions: Vec<PaletteAction>,
    /// Incremental search bar over the transcript (`Ctrl+F`).
    pub search: TranscriptSearch,
    pub pending: Option<Pending>,
    /// The model picker, when open.
    pub picker: Option<Picker>,
    pub picker_kind: PickerKind,
    /// A full-screen view over everything, when open.
    pub viewer: Option<Viewer>,
    /// The ids of the conversations in the resume picker, in its order.
    pub session_ids: Vec<String>,
    /// The current model's local server, when it is one; `up` says whether it answered its last check.
    pub server: Option<ServerState>,
    /// The saved conversation a delete confirmation is about.
    pub delete_target: Option<String>,
    /// The prompts `/rewind` offers, newest first.
    pub rewind_points: Vec<smith_core::RewindPoint>,
    /// The model's to-do list in this chat, newest version.
    pub todos: Vec<smith_core::Todo>,
    /// Tells you when prompts finish or approvals wait (the app sets it; tests leave it unset).
    pub notifier: Option<crate::notify::Notifier>,
    /// Copies text to the terminal clipboard via OSC 52 (the app sets it; tests can inject a mock).
    pub clipboard: Option<crate::clipboard::Clipboard>,
    /// File storing persistent prompt history (JSONL, mode 0600 on Unix); `None` keeps history in memory only.
    pub history_path: Option<std::path::PathBuf>,
    /// Custom slash commands (from `.agent-smith/commands` and the user's), as last read.
    pub custom: Vec<smith_core::CustomCommand>,
    /// The problems last reported about custom command files, so each shows once.
    custom_problems: Vec<String>,
    /// The `/` popup just opened: the custom commands should be read again.
    pub wants_commands: bool,
    /// The latest `/goal` in this chat, while it runs and after.
    pub goal: Option<GoalView>,
    /// A saved conversation to resume as the app starts.
    pub resume: Option<String>,
    /// All the chats, for the tab bar (shown with more than one), and which one this is.
    pub tabs: Vec<Tab>,
    pub active_tab: usize,
    /// Prompts typed while one runs, sent in order as each finishes.
    pub queued: std::collections::VecDeque<String>,
    /// The `@file` popup, while the cursor is in a mention.
    pub completion: Option<Completion>,
    /// The workspace's files for `@` completion, once loaded.
    pub files: Option<Vec<String>>,
    files_requested: bool,
    /// The `@` whose popup was closed with Esc: it stays closed until the cursor leaves it.
    dismissed: Option<usize>,
    /// Lines scrolled up from the bottom; 0 follows new output.
    pub scroll: usize,
    history: Vec<String>,
    /// Position while browsing `history` with Up/Down.
    history_pos: Option<usize>,
}

/// Sent when the user accepts a plan.
const PLAN_GO: &str = "Go ahead: carry out the plan.";

/// The help page, as markdown: `/help` shows it in the viewer.
pub const HELP: &str = "\
# Keys

| Key | What it does |
|---|---|
| Enter / Alt+Enter | send (queues while busy) / add a line |
| Shift+Tab | switch mode: ask → auto-edit → auto → plan |
| Up/Down, Ctrl+R, Ctrl+G | multiline cursor or history, search history, open `$EDITOR` |
| Ctrl+←/→, Alt+B/F, Ctrl+W, Ctrl+U/K | word jump/delete, kill to line start/end (`Ctrl+A`/`E` line ends) |
| PageUp / PageDown, Shift+↑/↓, wheel | scroll (select text with Option- or Shift-drag) |
| Ctrl+P / Ctrl+F | command palette / search transcript |
| Ctrl+O / click tool | open tool call (`/` search, `s` split diff, `c` copy) |
| Ctrl+T / click thinking | expand or collapse thinking blocks |
| Alt+↑ / Alt+X | edit or drop queued prompts while one runs |
| F2 or `/panel` | toggle side panel (`Alt+[`/`]` or drag border to resize) |
| Ctrl+N, Alt+1…9, Alt+←/→ | open or switch chats (or click a tab) |
| Ctrl+C | cancel a prompt; when idle, clear the input, then quit |

# Typing

- `/` lists the commands; Tab completes them.
- `@path` attaches a file (Tab completes).
- `!command` runs a command in your shell and shows the model its output.

# Commands

| Command | What it does |
|---|---|
| `/mode` | show the modes |
| `/model [provider/name]` | pick a model, or switch to one by name |
| `/effort` | set how hard the model thinks |
| `/diff` | show the workspace's changes |
| `/copy [code\\|all]` | copy the last reply, last code block, or whole chat to clipboard |
| `/undo` | revert the files changed by the last prompt |
| `/rewind` | go back to before an earlier prompt |
| `/goal <goal> [--until \"<command>\"]` | keep working until the goal is met |
| `/compact [what to keep]` | replace the conversation with a summary |
| `/reload [tokens]` | reload the LM Studio model with that context size |
| `/new` or `/clear` | start a new conversation |
| `/resume` | pick up a saved conversation |
| `/worktree new [name]` | open a chat in its own git worktree |
| `/chat` | list the chats; `/chat close` closes one |
| `/panel [width]` | show, hide, or resize the side panel |
| `/help` | this page |
| `/quit` | quit |
";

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
        let overlay = self.viewer.is_some()
            || self.pending.is_some()
            || self.picker.is_some()
            || self.search.active;
        if !overlay && let Some(done) = self.complete_key(key) {
            return done;
        }
        let action = self.handle_key_inner(key);
        self.update_completion();
        if action == Action::None
            && self
                .completion
                .as_ref()
                .is_some_and(|c| c.kind == complete::Kind::File)
            && self.files.is_none()
            && !self.files_requested
        {
            self.files_requested = true;
            return Action::ListFiles;
        }
        action
    }

    /// Keys for a popup that shows matches: Tab or Enter takes one (Enter runs a command), Up/Down move, Esc
    /// closes it.
    fn complete_key(&mut self, key: KeyEvent) -> Option<Action> {
        let completion = self.completion.as_mut().filter(|c| !c.matches.is_empty())?;
        if completion.kind == complete::Kind::Command {
            let name = completion.matches[completion.selected].clone();
            match key.code {
                // A custom command that takes arguments: Enter puts it in the input to type them.
                KeyCode::Enter
                    if key.modifiers.is_empty()
                        && self
                            .custom
                            .iter()
                            .any(|c| c.name == name && c.argument_hint.is_some()) =>
                {
                    self.completion = None;
                    self.set_input(format!("/{name} "));
                    return Some(Action::None);
                }
                KeyCode::Enter if key.modifiers.is_empty() => {
                    self.completion = None;
                    self.set_input(format!("/{name}"));
                    return Some(self.submit());
                }
                KeyCode::Tab if key.modifiers.is_empty() => {
                    self.completion = None;
                    self.set_input(format!("/{name} "));
                    return Some(Action::None);
                }
                _ => {}
            }
        }
        match key.code {
            KeyCode::Tab | KeyCode::Enter if key.modifiers.is_empty() => {
                let path = completion.matches[completion.selected].clone();
                let start = completion.start;
                let from = self.byte_index(start);
                let to = self.byte_index(self.cursor);
                self.input.replace_range(from..to, &format!("@{path} "));
                self.cursor = start + path.chars().count() + 2;
                self.completion = None;
            }
            KeyCode::Up => completion.selected = completion.selected.saturating_sub(1),
            KeyCode::Down => {
                completion.selected = (completion.selected + 1).min(completion.matches.len() - 1);
            }
            KeyCode::Esc => {
                self.dismissed = Some(completion.start);
                self.completion = None;
            }
            _ => return None,
        }
        Some(Action::None)
    }

    /// Opens, updates or closes the `@file` popup for where the cursor is.
    pub fn update_completion(&mut self) {
        if !self.input.contains('\n')
            && let Some(query) = complete::command_at(&self.input, self.cursor)
        {
            if self.dismissed == Some(0) {
                return;
            }
            if query.is_empty() && self.completion.is_none() {
                self.wants_commands = true;
            }
            let custom: Vec<(String, String)> = self
                .custom
                .iter()
                .map(|c| (c.name.clone(), custom_detail(c)))
                .collect();
            let (matches, details) = complete::commands(&query, &custom).into_iter().unzip();
            let selected = match &self.completion {
                Some(c) if c.kind == complete::Kind::Command && c.query == query => c.selected,
                _ => 0,
            };
            let completion = Completion {
                kind: complete::Kind::Command,
                start: 0,
                query,
                matches,
                details,
                selected,
            };
            let last = completion.matches.len().saturating_sub(1);
            self.completion = Some(Completion {
                selected: completion.selected.min(last),
                ..completion
            });
            return;
        }
        let Some((start, query)) = complete::mention_at(&self.input, self.cursor) else {
            self.completion = None;
            self.dismissed = None;
            return;
        };
        if self.dismissed == Some(start) {
            return;
        }
        let matches = self
            .files
            .as_deref()
            .map(|files| complete::best(&query, files))
            .unwrap_or_default();
        let selected = match &self.completion {
            Some(c) if c.start == start && c.query == query => {
                c.selected.min(matches.len().saturating_sub(1))
            }
            _ => 0,
        };
        self.completion = Some(Completion {
            kind: complete::Kind::File,
            start,
            query,
            matches,
            details: Vec::new(),
            selected,
        });
    }

    fn handle_key_inner(&mut self, key: KeyEvent) -> Action {
        if key.kind == KeyEventKind::Release {
            return Action::None;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Char('n')
                if ctrl
                    && !self.search.active
                    && !self.picker.as_ref().is_some_and(|p| p.filtering) =>
            {
                return Action::NewChat(None);
            }
            KeyCode::Char(c @ '1'..='9') if alt => {
                return Action::SelectChat(c as usize - '1' as usize);
            }
            KeyCode::Right if alt => return Action::NextChat(true),
            KeyCode::Left if alt => return Action::NextChat(false),
            _ => {}
        }
        if let Some(viewer) = &mut self.viewer {
            match viewer.handle_key(key) {
                ViewerAction::Stay => {}
                ViewerAction::Close => self.viewer = None,
                ViewerAction::Copy => {
                    let text = viewer.plain_text();
                    let lines = text.lines().count();
                    let unit = if lines == 1 { "line" } else { "lines" };
                    let label = format!("copied to clipboard ({lines} {unit})");
                    return Action::Copy { text, label };
                }
            }
            return Action::None;
        }
        if let Some(pending) = &mut self.pending {
            if pending.feedback_open {
                match key.code {
                    KeyCode::Esc => {
                        pending.feedback_open = false;
                        pending.feedback.clear();
                    }
                    KeyCode::Char('c') if ctrl => {
                        pending.feedback_open = false;
                        pending.feedback.clear();
                    }
                    KeyCode::Enter => {
                        let text = pending.feedback.trim().to_owned();
                        let fb = (!text.is_empty()).then_some(text);
                        return self.answer(false, false, fb);
                    }
                    KeyCode::Char('u') if ctrl => pending.feedback.clear(),
                    KeyCode::Backspace => {
                        pending.feedback.pop();
                    }
                    KeyCode::Char(c) if !ctrl && !alt && !c.is_control() => {
                        pending.feedback.push(c);
                    }
                    _ => {}
                }
                return Action::None;
            }
            if key.code == KeyCode::Char('v')
                && let Some(diff) = &pending.request.preview
            {
                self.viewer = Some(Viewer::new(pending.request.title.clone()).diff(diff));
                return Action::None;
            }
            if key.code == KeyCode::Char('f') && !ctrl && !alt {
                pending.feedback_open = true;
                return Action::None;
            }
            return match key.code {
                KeyCode::Char('y') | KeyCode::Enter => self.answer(true, false, None),
                KeyCode::Char('a') if self.always_offered() => self.answer(true, true, None),
                KeyCode::Char('n') | KeyCode::Esc => self.answer(false, false, None),
                KeyCode::Char('c') if ctrl => self.answer(false, false, None),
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
                Picked::Delete { index } if self.picker_kind == PickerKind::Session => {
                    let Some(id) = self.session_ids.get(index).cloned() else {
                        return Action::None;
                    };
                    self.delete_target = Some(id);
                    self.picker_kind = PickerKind::DeleteSession;
                    self.picker = Some(Picker::new(
                        "Delete this conversation?",
                        "It is removed from disk and can't be undone. The files it changed stay as they are.",
                        vec![
                            Choice::new("Yes, delete it", "remove the saved conversation"),
                            Choice::new("No, keep it", "leave it saved"),
                        ],
                    ));
                    Action::None
                }
                Picked::Delete { .. } => Action::None,
                Picked::Chosen { index, save } => {
                    let id = picker.choices[index].label.clone();
                    self.picker = None;
                    match self.picker_kind {
                        PickerKind::Model => Action::SwitchModel { id, save },
                        PickerKind::Session => match self.session_ids.get(index) {
                            Some(id) => Action::Resume(id.clone()),
                            None => Action::None,
                        },
                        PickerKind::Effort => match index {
                            0 => Action::SetEffort(None),
                            n => smith_config::Effort::ALL
                                .get(n - 1)
                                .map_or(Action::None, |e| Action::SetEffort(Some(*e))),
                        },
                        PickerKind::RewindTo => {
                            self.choose_rewind(index);
                            Action::None
                        }
                        PickerKind::RewindHow(at) => match self.rewind_points.get(at) {
                            Some(point) => {
                                let (conversation, files) = rewind_choices(point.files.len())
                                    .get(index)
                                    .map_or((false, false), |c| (c.2, c.3));
                                Action::Rewind {
                                    index: point.index,
                                    conversation,
                                    files,
                                }
                            }
                            None => Action::None,
                        },
                        PickerKind::DeleteSession => match index {
                            0 => self
                                .delete_target
                                .take()
                                .map_or(Action::None, Action::DeleteSession),
                            _ => {
                                self.delete_target = None;
                                Action::None
                            }
                        },
                        PickerKind::CloseChat => match index {
                            0 => Action::CloseChat,
                            _ => Action::None,
                        },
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
                        PickerKind::History => {
                            if let Some(prompt) = self.history_choices.get(index).cloned() {
                                self.history_pos = None;
                                self.set_input(prompt);
                            }
                            Action::None
                        }
                        PickerKind::Palette => {
                            let Some(item) = self.palette_actions.get(index).cloned() else {
                                return Action::None;
                            };
                            self.run_palette_action(item)
                        }
                    }
                }
            };
        }
        if self.search.active {
            match key.code {
                KeyCode::Esc => {
                    self.search = TranscriptSearch::default();
                }
                KeyCode::Char('c') if ctrl => {
                    self.search = TranscriptSearch::default();
                }
                KeyCode::Enter if key.modifiers.contains(KeyModifiers::SHIFT) => {
                    self.step_search(false);
                }
                KeyCode::Enter | KeyCode::Down => self.step_search(true),
                KeyCode::Char('n') if ctrl => self.step_search(true),
                KeyCode::Up => self.step_search(false),
                KeyCode::Char('p') if ctrl => self.step_search(false),
                KeyCode::Char('u') if ctrl => {
                    self.search.query.clear();
                    self.search.match_rows.clear();
                    self.search.current = 0;
                }
                KeyCode::Backspace => {
                    self.search.query.pop();
                    self.search.current = 0;
                    self.search.jump = !self.search.query.is_empty();
                }
                KeyCode::Char(c) if !ctrl && !alt && !c.is_control() => {
                    self.search.query.push(c);
                    self.search.current = 0;
                    self.search.jump = true;
                }
                _ => {}
            }
            return Action::None;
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
            KeyCode::Esc if self.busy => Action::Cancel,
            KeyCode::Char('d') if ctrl && self.input.is_empty() && !self.busy => Action::Quit,
            KeyCode::BackTab => self.change_mode(self.status.mode.next()),
            KeyCode::F(2) => Action::TogglePanel,
            KeyCode::Char('[') if alt => Action::ResizePanel(PanelResize::Delta(-4)),
            KeyCode::Char(']') if alt => Action::ResizePanel(PanelResize::Delta(4)),
            KeyCode::Up if key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.scroll_lines(1);
                Action::None
            }
            KeyCode::Down if key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.scroll_lines(-1);
                Action::None
            }
            KeyCode::Char('o') if ctrl => {
                self.open_last_tool();
                Action::None
            }
            KeyCode::Char('p') if ctrl => {
                self.open_palette();
                Action::None
            }
            KeyCode::Char('f') if ctrl => {
                self.search.active = true;
                self.search.jump = !self.search.query.is_empty();
                Action::None
            }
            KeyCode::Char('t') if ctrl => {
                self.toggle_all_reasoning();
                Action::None
            }
            KeyCode::Char('r') if ctrl => {
                self.open_history_search();
                Action::None
            }
            KeyCode::Char('g') if ctrl => Action::OpenEditor,
            KeyCode::Up if alt && !self.queued.is_empty() => {
                self.unqueue();
                Action::None
            }
            KeyCode::Char('x') if alt && !self.queued.is_empty() => {
                self.queued.pop_back();
                self.toast(ToastKind::Info, "dropped queued prompt");
                Action::None
            }
            KeyCode::Char('u') if ctrl => {
                self.kill_to_line_start();
                Action::None
            }
            KeyCode::Char('k') if ctrl => {
                self.kill_to_line_end();
                Action::None
            }
            KeyCode::Char('w') if ctrl => {
                self.delete_word_back();
                Action::None
            }
            KeyCode::Backspace if alt => {
                self.delete_word_back();
                Action::None
            }
            KeyCode::Char('d') if alt => {
                self.delete_word_forward();
                Action::None
            }
            KeyCode::Delete if ctrl => {
                self.delete_word_forward();
                Action::None
            }
            KeyCode::Char('b') if alt => {
                self.cursor = self.prev_word_start();
                self.history_pos = None;
                Action::None
            }
            KeyCode::Char('f') if alt => {
                self.cursor = self.next_word_end();
                self.history_pos = None;
                Action::None
            }
            KeyCode::Left if ctrl => {
                self.cursor = self.prev_word_start();
                self.history_pos = None;
                Action::None
            }
            KeyCode::Right if ctrl => {
                self.cursor = self.next_word_end();
                self.history_pos = None;
                Action::None
            }
            KeyCode::Char('a') if ctrl => {
                self.cursor = self.line_start(self.cursor);
                self.history_pos = None;
                Action::None
            }
            KeyCode::Char('e') if ctrl => {
                self.cursor = self.line_end(self.cursor);
                self.history_pos = None;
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
                self.history_pos = None;
                Action::None
            }
            KeyCode::Right => {
                self.cursor = (self.cursor + 1).min(self.input.chars().count());
                self.history_pos = None;
                Action::None
            }
            KeyCode::Home => {
                self.cursor = self.line_start(self.cursor);
                self.history_pos = None;
                Action::None
            }
            KeyCode::End => {
                self.cursor = self.line_end(self.cursor);
                self.history_pos = None;
                Action::None
            }
            KeyCode::Up => {
                if self.history_pos.is_some() || !self.move_vertical(true) {
                    self.recall(true);
                }
                Action::None
            }
            KeyCode::Down => {
                if self.history_pos.is_some() || !self.move_vertical(false) {
                    self.recall(false);
                }
                Action::None
            }
            KeyCode::PageUp => {
                self.scroll = self.scroll.saturating_add(10);
                Action::None
            }
            KeyCode::PageDown => {
                self.scroll = self.scroll.saturating_sub(10);
                Action::None
            }
            _ => Action::None,
        }
    }

    pub fn set_busy(&mut self, busy: bool) {
        self.busy = busy;
        if busy {
            self.busy_since.get_or_insert_with(std::time::Instant::now);
        } else {
            self.busy_since = None;
        }
    }

    pub fn toast(&mut self, kind: ToastKind, message: impl Into<String>) {
        toast::push(
            &mut self.toasts,
            kind,
            message.into(),
            std::time::Instant::now(),
        );
    }

    pub fn prune_toasts(&mut self, now: std::time::Instant) {
        toast::prune(&mut self.toasts, now);
    }

    pub fn dismiss_toast(&mut self, message: &str) {
        self.toasts.retain(|t| t.message != message);
    }

    pub fn next_toast_expiry(&self) -> Option<std::time::Instant> {
        self.toasts.iter().map(|t| t.expires_at).min()
    }

    /// Loads persisted prompt history (oldest first), preserving any entries already recorded in this session.
    pub fn load_history(&mut self, mut entries: Vec<String>) {
        entries.append(&mut self.history);
        self.history = entries;
    }

    /// Whether the reasoning entry at `entry_index` is currently expanded.
    pub fn is_reasoning_expanded(&self, entry_index: usize) -> bool {
        self.show_reasoning ^ self.reasoning_overrides.contains(&entry_index)
    }

    /// Toggles expansion of a single reasoning entry (from clicking it in the transcript).
    pub fn toggle_reasoning(&mut self, entry_index: usize) {
        if !self.reasoning_overrides.insert(entry_index) {
            self.reasoning_overrides.remove(&entry_index);
        }
    }

    /// Toggles all thinking/reasoning blocks globally (`Ctrl+T`).
    pub fn toggle_all_reasoning(&mut self) {
        self.show_reasoning = !self.show_reasoning;
        self.reasoning_overrides.clear();
        let note = if self.show_reasoning {
            "showing thinking"
        } else {
            "hiding thinking"
        };
        self.toast(ToastKind::Info, note);
    }

    /// Handles a left-click in the transcript: opens a clicked tool call or toggles a clicked reasoning block.
    pub fn click_transcript(&mut self, column: u16, row: u16) -> bool {
        let a = self.transcript_area;
        if column < a.x || column >= a.right() || row < a.y || row >= a.bottom() {
            return false;
        }
        let idx = usize::from(row - a.y);
        match self.row_targets.get(idx).copied().flatten() {
            Some(TranscriptTarget::Tool(entry_idx)) => self.open_tool(entry_idx),
            Some(TranscriptTarget::Reasoning(entry_idx)) => {
                self.toggle_reasoning(entry_idx);
                true
            }
            None => false,
        }
    }

    /// Resets per-entry UI state when the transcript entries are cleared or replaced.
    pub(crate) fn reset_transcript_state(&mut self) {
        self.reasoning_overrides.clear();
        self.render_cache.clear();
    }

    /// Scrolls up (positive) or down by `lines`: the viewer when it's open, the picker's selection when that is,
    /// else the transcript.
    pub fn scroll_lines(&mut self, lines: isize) {
        let up = lines > 0;
        let n = lines.unsigned_abs();
        if let Some(viewer) = &mut self.viewer {
            viewer.scroll = if up {
                viewer.scroll.saturating_sub(n)
            } else {
                viewer.scroll.saturating_add(n)
            };
        } else if let Some(picker) = &mut self.picker {
            picker.move_selection(up);
        } else if up {
            self.scroll = self.scroll.saturating_add(n);
        } else {
            self.scroll = self.scroll.saturating_sub(n);
        }
    }

    fn always_offered(&self) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|p| p.request.scope.is_some())
    }

    fn answer(&mut self, allow: bool, always: bool, feedback: Option<String>) -> Action {
        if let Some(p) = self.pending.take() {
            let how = match (allow, always, &feedback) {
                (true, true, _) => format!(
                    "allowed for this session: {}",
                    p.request.scope.as_deref().unwrap_or(&p.request.title)
                ),
                (true, false, _) => format!("allowed: {}", p.request.title),
                (false, _, Some(fb)) => format!("denied: {} ({fb})", p.request.title),
                (false, _, None) => format!("denied: {}", p.request.title),
            };
            self.entries.push(Entry::Notice(how));
        }
        self.approval_buttons.clear();
        Action::Answer {
            allow,
            always,
            feedback,
        }
    }

    /// Handles a left-click in the approval popup: activates the clicked action button if any.
    pub fn click_approval(&mut self, column: u16, row: u16) -> Action {
        if self.viewer.is_some() || self.pending.is_none() {
            return Action::None;
        }
        let Some((_, button)) = self
            .approval_buttons
            .iter()
            .find(|(r, _)| column >= r.x && column < r.right() && row >= r.y && row < r.bottom())
            .copied()
        else {
            return Action::None;
        };
        match button {
            ApprovalButton::Allow => self.answer(true, false, None),
            ApprovalButton::Always if self.always_offered() => self.answer(true, true, None),
            ApprovalButton::Deny => self.answer(false, false, None),
            ApprovalButton::ViewDiff => {
                if let Some(pending) = &self.pending
                    && let Some(diff) = &pending.request.preview
                {
                    self.viewer = Some(Viewer::new(pending.request.title.clone()).diff(diff));
                    self.approval_buttons.clear();
                }
                Action::None
            }
            ApprovalButton::Feedback => {
                if let Some(pending) = &mut self.pending {
                    pending.feedback_open = true;
                    self.approval_buttons.clear();
                }
                Action::None
            }
            ApprovalButton::SendFeedback => {
                let Some(pending) = &self.pending else {
                    return Action::None;
                };
                if !pending.feedback_open {
                    return Action::None;
                }
                let text = pending.feedback.trim().to_owned();
                let fb = (!text.is_empty()).then_some(text);
                self.answer(false, false, fb)
            }
            ApprovalButton::CancelFeedback => {
                if let Some(pending) = &mut self.pending
                    && pending.feedback_open
                {
                    pending.feedback_open = false;
                    pending.feedback.clear();
                    self.approval_buttons.clear();
                }
                Action::None
            }
            _ => Action::None,
        }
    }

    fn step_search(&mut self, forward: bool) {
        let len = self.search.match_rows.len();
        if len == 0 {
            return;
        }
        self.search.current = if forward {
            (self.search.current + 1) % len
        } else {
            (self.search.current + len - 1) % len
        };
        self.search.jump = true;
    }

    /// Opens the fuzzy command palette (`Ctrl+P`) in immediate filter mode.
    fn open_palette(&mut self) {
        let mut items: Vec<(Choice, PaletteAction)> = vec![
            (
                Choice::new("Switch model", "/model · pick another model"),
                PaletteAction::Command("/model".into()),
            ),
            (
                Choice::new("Mode: plan", "read-only; proposes a numbered plan"),
                PaletteAction::Mode(Mode::Plan),
            ),
            (
                Choice::new("Mode: ask", "asks before each edit and command"),
                PaletteAction::Mode(Mode::Approval(ApprovalMode::Ask)),
            ),
            (
                Choice::new(
                    "Mode: auto-edit",
                    "edits without asking; asks before commands",
                ),
                PaletteAction::Mode(Mode::Approval(ApprovalMode::AutoEdit)),
            ),
            (
                Choice::new(
                    "Mode: auto",
                    "edits and runs sandboxed commands without asking",
                ),
                PaletteAction::Mode(Mode::Approval(ApprovalMode::Auto)),
            ),
            (
                Choice::new("Mode: read-only", "only reads workspace files"),
                PaletteAction::Mode(Mode::Approval(ApprovalMode::ReadOnly)),
            ),
            (
                Choice::new(
                    "Set effort (thinking)",
                    "/effort · off / low / medium / high",
                ),
                PaletteAction::Command("/effort".into()),
            ),
            (
                Choice::new("Show workspace diff", "/diff · git diff against HEAD"),
                PaletteAction::Command("/diff".into()),
            ),
            (
                Choice::new("Copy last reply", "/copy · copy latest assistant answer"),
                PaletteAction::Command("/copy".into()),
            ),
            (
                Choice::new(
                    "Copy last code block",
                    "/copy code · copy latest fenced block",
                ),
                PaletteAction::Command("/copy code".into()),
            ),
            (
                Choice::new("Copy whole conversation", "/copy all · copy transcript"),
                PaletteAction::Command("/copy all".into()),
            ),
            (
                Choice::new(
                    "Toggle thinking blocks",
                    "Ctrl+T · expand or collapse reasoning",
                ),
                PaletteAction::ToggleReasoning,
            ),
            (
                Choice::new("Search transcript", "Ctrl+F · find text in this chat"),
                PaletteAction::SearchTranscript,
            ),
            (
                Choice::new(
                    "Search prompt history",
                    "Ctrl+R · fuzzy-search earlier prompts",
                ),
                PaletteAction::SearchHistory,
            ),
            (
                Choice::new(
                    "Edit prompt in external editor",
                    "Ctrl+G · $VISUAL / $EDITOR",
                ),
                PaletteAction::OpenEditor,
            ),
            (
                Choice::new(
                    "Open latest tool call",
                    "Ctrl+O · view diff and full output",
                ),
                PaletteAction::OpenLastTool,
            ),
            (
                Choice::new("Toggle side panel", "F2 · show or hide side panel"),
                PaletteAction::TogglePanel,
            ),
            (
                Choice::new("Undo last prompt's file changes", "/undo"),
                PaletteAction::Command("/undo".into()),
            ),
            (
                Choice::new("Rewind conversation or files", "/rewind"),
                PaletteAction::Command("/rewind".into()),
            ),
            (
                Choice::new(
                    "Compact conversation",
                    "/compact · summarize to free context",
                ),
                PaletteAction::Command("/compact".into()),
            ),
            (
                Choice::new("Resume saved conversation", "/resume"),
                PaletteAction::Command("/resume".into()),
            ),
            (
                Choice::new(
                    "New conversation",
                    "/new · clear transcript and start fresh",
                ),
                PaletteAction::Command("/new".into()),
            ),
            (
                Choice::new("New chat tab", "Ctrl+N · another chat on this workspace"),
                PaletteAction::NewChat,
            ),
            (
                Choice::new("New git worktree chat", "/worktree new · isolated checkout"),
                PaletteAction::Command("/worktree new".into()),
            ),
            (
                Choice::new("Close active chat tab", "/chat close"),
                PaletteAction::Command("/chat close".into()),
            ),
            (
                Choice::new("Help & keybindings", "/help"),
                PaletteAction::Command("/help".into()),
            ),
            (
                Choice::new("Quit smith", "/quit"),
                PaletteAction::Command("/quit".into()),
            ),
        ];
        for custom in &self.custom {
            let action = if custom.argument_hint.is_some() {
                PaletteAction::FillCommand(format!("/{} ", custom.name))
            } else {
                PaletteAction::Command(format!("/{}", custom.name))
            };
            items.push((
                Choice::new(format!("/{}", custom.name), custom_detail(custom)),
                action,
            ));
        }
        let (choices, actions): (Vec<_>, Vec<_>) = items.into_iter().unzip();
        self.palette_actions = actions;
        let mut picker = Picker::new(
            "Command palette",
            "Type to filter commands, modes and actions; Enter runs the selected one.",
            choices,
        )
        .with_filter();
        picker.filtering = true;
        self.picker = Some(picker);
        self.picker_kind = PickerKind::Palette;
    }

    fn run_palette_action(&mut self, action: PaletteAction) -> Action {
        match action {
            PaletteAction::Command(cmd) => {
                self.set_input(cmd);
                self.submit()
            }
            PaletteAction::FillCommand(prefix) => {
                self.set_input(prefix);
                Action::None
            }
            PaletteAction::Mode(mode) => self.change_mode(mode),
            PaletteAction::ToggleReasoning => {
                self.toggle_all_reasoning();
                Action::None
            }
            PaletteAction::SearchTranscript => {
                self.search.active = true;
                self.search.jump = !self.search.query.is_empty();
                Action::None
            }
            PaletteAction::SearchHistory => {
                self.open_history_search();
                Action::None
            }
            PaletteAction::OpenEditor => Action::OpenEditor,
            PaletteAction::OpenLastTool => {
                self.open_last_tool();
                Action::None
            }
            PaletteAction::TogglePanel => Action::TogglePanel,
            PaletteAction::NewChat => Action::NewChat(None),
        }
    }

    fn submit(&mut self) -> Action {
        let text = self.input.trim().to_owned();
        if text.is_empty() {
            return Action::None;
        }
        if let Some(command) = text.strip_prefix('!') {
            let command = command.trim().to_owned();
            if command.is_empty() {
                return Action::None;
            }
            if self.busy {
                self.toast(
                    ToastKind::Warn,
                    "wait for the prompt to finish to run a command, or press Ctrl+C",
                );
                return Action::None;
            }
            self.history.push(text.clone());
            self.history_pos = None;
            self.set_input(String::new());
            self.set_busy(true);
            self.scroll = 0;
            return Action::Shell(command);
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
                "model" | "undo" | "clear" | "new" | "resume" | "rewind" | "effort"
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
                "copy" => self.copy_command(arg),
                "panel" => self.panel_command(arg),
                "chat" => self.chat_command(arg),
                "worktree" => self.worktree_command(arg),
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
                "goal" => return self.goal_command(arg, text.clone()),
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
                    self.send_prompt(text.clone())
                }
                other => {
                    self.entries
                        .push(Entry::Error(format!("unknown command /{other}; try /help")));
                    Action::None
                }
            };
        }
        self.send_prompt(text)
    }

    /// Sends `text` as a prompt: now, or queued while one runs.
    fn send_prompt(&mut self, text: String) -> Action {
        self.history.push(text.clone());
        self.history_pos = None;
        self.set_input(String::new());
        if self.busy {
            self.toast(
                ToastKind::Info,
                format!(
                    "queued, runs after this prompt: {}",
                    text.lines().next().unwrap_or_default()
                ),
            );
            self.queued.push_back(text);
            return Action::None;
        }
        Action::Submit(self.start_prompt(text))
    }

    /// The custom commands read from disk: keeps those that don't shadow a built-in command, and says once what
    /// was wrong with any file.
    pub fn set_commands(&mut self, commands: smith_core::Commands) {
        let mut problems = commands.problems;
        let builtin = |name: &str| {
            complete::COMMANDS.iter().any(|(n, _)| *n == name)
                || matches!(name, "quit" | "exit" | "q" | "help")
        };
        let (custom, shadowed): (Vec<_>, Vec<_>) = commands
            .commands
            .into_iter()
            .partition(|c| !builtin(&c.name));
        problems.extend(shadowed.iter().map(|c| {
            format!(
                "{}: /{} is a built-in command; rename the file to use it",
                c.path.display(),
                c.name
            )
        }));
        if problems != self.custom_problems {
            for problem in &problems {
                if !self.custom_problems.contains(problem) {
                    self.entries.push(Entry::Notice(format!(
                        "skipped a custom command: {problem}"
                    )));
                }
            }
            self.custom_problems = problems;
        }
        self.custom = custom;
    }

    /// Shows `text` as the user's prompt and marks the app busy; returns it, to send.
    fn start_prompt(&mut self, text: String) -> String {
        self.entries.push(Entry::User(text.clone()));
        self.set_busy(true);
        self.scroll = 0;
        text
    }

    fn change_mode(&mut self, mode: Mode) -> Action {
        if self.busy {
            self.toast(
                ToastKind::Warn,
                "the mode can change when this prompt finishes (or press Ctrl+C)",
            );
            return Action::None;
        }
        // Shown at once, so a quick second Shift+Tab moves on from here.
        let previous = std::mem::replace(&mut self.status.mode, mode);
        Action::SetMode(mode, previous)
    }

    /// Opens the tool call at `entry_index` in the viewer: what it changed and its whole output.
    pub fn open_tool(&mut self, entry_index: usize) -> bool {
        let Some(Entry::Tool {
            title,
            diff,
            output,
            state,
            ..
        }) = self.entries.get(entry_index)
        else {
            return false;
        };
        let mut viewer = Viewer::new(title.clone());
        if !diff.is_empty() {
            viewer = viewer.heading("Changes").diff(diff);
        }
        viewer = viewer.heading(match state {
            ToolState::Running => "Output (still running)",
            ToolState::Done => "Output",
            ToolState::Failed => "Output (failed)",
        });
        viewer = viewer.text(output);
        self.viewer = Some(viewer);
        true
    }

    /// Opens the latest tool call in the viewer: what it changed and its whole output.
    fn open_last_tool(&mut self) {
        let last = self
            .entries
            .iter()
            .rposition(|e| matches!(e, Entry::Tool { .. }));
        let Some(idx) = last else {
            self.toast(
                ToastKind::Info,
                "no tool calls yet; Ctrl+O shows the latest one",
            );
            return;
        };
        self.open_tool(idx);
    }

    /// Opens reverse search over prompt history (`Ctrl+R`), starting in immediate filter mode.
    fn open_history_search(&mut self) {
        let mut unique: Vec<String> = Vec::new();
        for item in self.history.iter().rev() {
            if !item.trim().is_empty() && !unique.contains(item) {
                unique.push(item.clone());
            }
        }
        if unique.is_empty() {
            self.toast(ToastKind::Info, "no prompt history yet");
            return;
        }
        let choices = unique
            .iter()
            .map(|prompt| {
                let mut lines = prompt.lines();
                let first = lines.next().unwrap_or_default();
                let rest: Vec<&str> = lines.map(str::trim).filter(|l| !l.is_empty()).collect();
                let extra = prompt.lines().count().saturating_sub(1);
                let detail = match extra {
                    0 => String::new(),
                    1 => format!("(+1 line) {}", rest.join(" ")),
                    n => format!("(+{n} lines) {}", rest.join(" ")),
                };
                Choice::new(first, detail)
            })
            .collect();
        self.history_choices = unique;
        let mut picker = Picker::new(
            "Prompt history",
            "Type to filter earlier prompts; Enter puts the chosen one in the input.",
            choices,
        )
        .with_filter();
        picker.filtering = true;
        self.picker = Some(picker);
        self.picker_kind = PickerKind::History;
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

    /// Shows `text` in the viewer, or a notice when there's nothing to show.
    pub fn show(&mut self, title: &str, diff: bool, text: &str) {
        let viewer = Viewer::new(title);
        self.viewer = Some(if diff {
            viewer.diff(text)
        } else {
            viewer.text(text)
        });
    }

    /// Clicking × on a working chat asks first, since closing it stops the prompt.
    pub fn ask_close(&mut self) {
        self.picker_kind = PickerKind::CloseChat;
        self.picker = Some(Picker::new(
            "Close this chat?",
            "It is still working. Closing stops its prompt; the files it has changed stay changed.",
            vec![
                Choice::new(
                    "Yes, stop and close",
                    "cancel the prompt, then close the chat",
                ),
                Choice::new("No, keep it", "leave it running"),
            ],
        ));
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

    pub fn set_input(&mut self, text: String) {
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
        if c.is_control() && c != '\n' && c != '\t' {
            return;
        }
        self.history_pos = None;
        let at = self.byte_index(self.cursor);
        self.input.insert(at, c);
        self.cursor += 1;
    }

    fn remove_at(&mut self, chars: usize) {
        if chars < self.input.chars().count() {
            self.history_pos = None;
            let at = self.byte_index(chars);
            self.input.remove(at);
        }
    }

    fn delete_range(&mut self, start: usize, end: usize) {
        if start >= end {
            return;
        }
        self.history_pos = None;
        let from = self.byte_index(start);
        let to = self.byte_index(end);
        self.input.replace_range(from..to, "");
        self.cursor = start;
    }

    /// Char index of the start of the logical line containing `at`.
    fn line_start(&self, at: usize) -> usize {
        let chars: Vec<char> = self.input.chars().collect();
        let mut i = at.min(chars.len());
        while i > 0 && chars[i - 1] != '\n' {
            i -= 1;
        }
        i
    }

    /// Char index of the end of the logical line containing `at` (before its `\n`, or end of input).
    fn line_end(&self, at: usize) -> usize {
        let chars: Vec<char> = self.input.chars().collect();
        let mut i = at.min(chars.len());
        while i < chars.len() && chars[i] != '\n' {
            i += 1;
        }
        i
    }

    /// Moves the cursor up or down one logical line, keeping the column where the target line is long enough.
    /// Returns `false` when already on the first (for `up`) or last (for `!up`) line.
    fn move_vertical(&mut self, up: bool) -> bool {
        let chars: Vec<char> = self.input.chars().collect();
        let cur = self.cursor.min(chars.len());
        let start = self.line_start(cur);
        let col = cur - start;
        if up {
            if start == 0 {
                return false;
            }
            let prev_end = start - 1;
            let prev_start = self.line_start(prev_end);
            self.cursor = prev_start + col.min(prev_end - prev_start);
            true
        } else {
            let end = self.line_end(cur);
            if end >= chars.len() {
                return false;
            }
            let next_start = end + 1;
            let next_end = self.line_end(next_start);
            self.cursor = next_start + col.min(next_end - next_start);
            true
        }
    }

    fn prev_word_start(&self) -> usize {
        let chars: Vec<char> = self.input.chars().collect();
        let mut i = self.cursor.min(chars.len());
        while i > 0 && chars[i - 1].is_whitespace() {
            i -= 1;
        }
        if i == 0 {
            return 0;
        }
        let word = is_word_char(chars[i - 1]);
        while i > 0 && !chars[i - 1].is_whitespace() && is_word_char(chars[i - 1]) == word {
            i -= 1;
        }
        i
    }

    fn next_word_end(&self) -> usize {
        let chars: Vec<char> = self.input.chars().collect();
        let mut i = self.cursor.min(chars.len());
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        if i >= chars.len() {
            return chars.len();
        }
        let word = is_word_char(chars[i]);
        while i < chars.len() && !chars[i].is_whitespace() && is_word_char(chars[i]) == word {
            i += 1;
        }
        i
    }

    fn delete_word_back(&mut self) {
        let start = self.prev_word_start();
        let end = self.cursor;
        self.delete_range(start, end);
    }

    fn delete_word_forward(&mut self) {
        let start = self.cursor;
        let end = self.next_word_end();
        self.delete_range(start, end);
    }

    fn kill_to_line_start(&mut self) {
        let start = self.line_start(self.cursor);
        if start == self.cursor && self.cursor > 0 {
            self.delete_range(self.cursor - 1, self.cursor);
        } else {
            self.delete_range(start, self.cursor);
        }
    }

    fn kill_to_line_end(&mut self) {
        let end = self.line_end(self.cursor);
        let len = self.input.chars().count();
        if end == self.cursor && self.cursor < len {
            self.delete_range(self.cursor, self.cursor + 1);
        } else {
            self.delete_range(self.cursor, end);
        }
    }

    /// Opens the model picker on `models`, with the current one selected.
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

    /// `/worktree`: where this chat works; `new [name]`; `commit [message]`; `remove [--force]`.
    fn worktree_command(&mut self, arg: &str) -> Action {
        let (word, rest) = arg.split_once(' ').unwrap_or((arg, ""));
        let rest = rest.trim();
        match word {
            "" => Action::Worktree(WorktreeCommand::Status),
            "new" => {
                Action::NewWorktreeChat(Some(rest).filter(|r| !r.is_empty()).map(str::to_owned))
            }
            "commit" => Action::Worktree(WorktreeCommand::Commit(rest.to_owned())),
            "remove" if rest.is_empty() || rest == "--force" => {
                Action::Worktree(WorktreeCommand::Remove {
                    force: rest == "--force",
                })
            }
            _ => {
                self.entries.push(Entry::Error(
                    "/worktree · /worktree new [name] · /worktree commit [message] · /worktree remove [--force]"
                        .into(),
                ));
                Action::None
            }
        }
    }

    /// Offers the saved conversations to resume.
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
                    if self.status.mode == Mode::Approval(smith_config::ApprovalMode::Ask) {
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

    /// Offers `points` (newest first) to rewind to.
    pub fn open_rewind(&mut self, points: Vec<smith_core::RewindPoint>) {
        if points.is_empty() {
            self.toast(ToastKind::Info, "no earlier prompts to go back to");
            return;
        }
        let choices = points
            .iter()
            .map(|p| {
                let first = p.text.lines().next().unwrap_or_default();
                let detail = match p.files.len() {
                    0 => "no files changed since".to_owned(),
                    n => {
                        let shown: Vec<&str> = p.files.iter().take(3).map(String::as_str).collect();
                        let more = if n > 3 { ", …" } else { "" };
                        let files = if n == 1 { "file" } else { "files" };
                        format!("{n} {files} changed since: {}{more}", shown.join(", "))
                    }
                };
                Choice::new(first, detail)
            })
            .collect();
        self.rewind_points = points;
        self.picker = Some(
            Picker::new(
                "Rewind to before a prompt",
                "The conversation goes back to before the prompt you pick, and it comes back to the input to edit. \
                 Next you choose whether the files the agent changed since go back too.",
                choices,
            )
            .with_filter(),
        );
        self.picker_kind = PickerKind::RewindTo;
    }

    /// Asks what goes back for the rewind point at `at`.
    fn choose_rewind(&mut self, at: usize) {
        let Some(point) = self.rewind_points.get(at) else {
            return;
        };
        let n = point.files.len();
        let choices = rewind_choices(n)
            .iter()
            .map(|(label, detail, _, _)| Choice::new(*label, detail.replace("{n}", &n.to_string())))
            .collect();
        let first = point.text.lines().next().unwrap_or_default();
        self.picker = Some(Picker::new(
            "What goes back?",
            format!("To before: {first}"),
            choices,
        ));
        self.picker_kind = PickerKind::RewindHow(at);
    }

    /// A rewind finished: `entries` is the conversation now, when it went back; `files`, whether files did.
    pub fn rewound(
        &mut self,
        entries: Option<Vec<Entry>>,
        files: bool,
        rewound: &smith_core::Rewound,
    ) {
        let mut note = if let Some(entries) = entries {
            self.entries = entries;
            self.reset_transcript_state();
            self.scroll = 0;
            self.status.context = None;
            self.set_input(rewound.prompt.clone());
            "went back to before that prompt; it's in the input to edit and send again".to_owned()
        } else {
            "put the files back; the conversation stays as it is".to_owned()
        };
        if files && rewound.restored.is_empty() && rewound.removed.is_empty() {
            note.push_str("\nno files needed putting back");
        } else if !files {
            note.push_str("; the files stay as they are now");
        }
        for path in &rewound.restored {
            note.push_str(&format!("\n  restored {path}"));
        }
        for path in &rewound.removed {
            note.push_str(&format!("\n  deleted {path} (the agent had created it)"));
        }
        self.entries.push(Entry::Notice(note));
    }

    pub fn open_sessions(&mut self, sessions: Vec<smith_core::SessionInfo>, now: u64) {
        if sessions.is_empty() {
            self.toast(ToastKind::Info, "no saved conversations in this workspace");
            return;
        }
        let choices = sessions
            .iter()
            .map(|s| {
                let prompts = if s.prompts == 1 { "prompt" } else { "prompts" };
                Choice::new(
                    &s.title,
                    format!(
                        "{} · {} {prompts} · {}",
                        ago(now, s.updated),
                        s.prompts,
                        s.model
                    ),
                )
            })
            .collect();
        self.session_ids = sessions.into_iter().map(|s| s.id).collect();
        self.picker = Some(
            Picker::new(
                "Resume a conversation",
                "Its messages replace the current ones; the files stay as they are now.",
                choices,
            )
            .with_delete_key()
            .with_filter(),
        );
        self.picker_kind = PickerKind::Session;
    }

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
            .with_filter()
            .selecting(current),
        );
    }

    /// Pasted text goes into the prompt as typed, newlines included (it is not sent).
    pub fn paste(&mut self, text: &str) {
        if self.pending.is_some() || self.picker.is_some() || self.viewer.is_some() {
            return;
        }
        // A dropped image file arrives as its path: attach it.
        let text = complete::image_mention(text).unwrap_or_else(|| text.to_owned());
        let clean: String = text
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .chars()
            .filter(|&c| !c.is_control() || c == '\n' || c == '\t')
            .collect();
        if clean.is_empty() {
            return;
        }
        let at = self.byte_index(self.cursor);
        let added = clean.chars().count();
        self.history_pos = None;
        self.input.insert_str(at, &clean);
        self.cursor += added;
        self.update_completion();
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
            AgentEvent::ToolCall {
                id, title, preview, ..
            } => self.entries.push(Entry::Tool {
                id,
                title,
                state: ToolState::Running,
                preview: String::new(),
                diff: preview.unwrap_or_default(),
                output: String::new(),
            }),
            AgentEvent::ToolOutputDelta { id, text } => {
                const MAX_LIVE_OUTPUT: usize = 256 * 1024;
                let found = self.entries.iter_mut().rev().find_map(|e| match e {
                    Entry::Tool {
                        id: tool_id,
                        state: ToolState::Running,
                        preview,
                        output,
                        ..
                    } if *tool_id == id => Some((preview, output)),
                    _ => None,
                });
                if let Some((preview, output)) = found {
                    if output.len() < MAX_LIVE_OUTPUT {
                        let room = MAX_LIVE_OUTPUT - output.len();
                        if text.len() <= room {
                            output.push_str(&text);
                        } else {
                            let mut cut = room;
                            while !text.is_char_boundary(cut) {
                                cut -= 1;
                            }
                            output.push_str(&text[..cut]);
                        }
                    }
                    *preview = tail_preview_of(output);
                }
            }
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
                        output: full,
                        ..
                    } if *tool_id == id => Some((state, preview, full)),
                    _ => None,
                });
                if let Some((state, preview, full)) = found {
                    *state = if is_error {
                        ToolState::Failed
                    } else {
                        ToolState::Done
                    };
                    *preview = preview_of(&output);
                    *full = output;
                }
            }
            AgentEvent::Usage {
                usage,
                cost_usd,
                context_tokens,
                context_window,
                speed,
            } => {
                if speed.is_some() {
                    self.status.speed = speed;
                }
                self.status.tokens = usage.total();
                self.status.cost_usd = cost_usd;
                // Providers that don't report usage send zeros; keep the last real reading. The window still
                // counts: a local server may have just reported the context it loaded the model with.
                if context_tokens > 0 {
                    self.status.context = Some((context_tokens, context_window));
                } else if let Some((_, window)) = &mut self.status.context {
                    *window = context_window;
                }
            }
            AgentEvent::Notice { message } => self.entries.push(Entry::Notice(message)),
            AgentEvent::Todos { items } => self.todos = items,
            AgentEvent::Goal {
                goal,
                round,
                max_rounds,
                state,
            } => {
                use smith_core::GoalState;
                let note = match &state {
                    GoalState::Working | GoalState::Checking => None,
                    GoalState::NotYet { why } => Some(format!(
                        "goal not met after round {round} of {max_rounds} ({why}); going on"
                    )),
                    GoalState::Met => Some(format!(
                        "goal met in {round} {}",
                        if round == 1 { "round" } else { "rounds" }
                    )),
                    GoalState::Blocked { why } => {
                        Some(format!("the agent can't meet the goal without you: {why}"))
                    }
                    GoalState::Stopped { why } => Some(format!("goal stopped: {why}")),
                };
                if let Some(note) = note {
                    self.entries.push(Entry::Notice(note));
                }
                let active = matches!(
                    state,
                    GoalState::Working | GoalState::Checking | GoalState::NotYet { .. }
                );
                self.goal = Some(GoalView {
                    text: goal,
                    round,
                    max_rounds,
                    state,
                    active,
                });
            }
        }
    }

    /// A prompt finished.
    /// The next queued prompt, started, when the last one finished and nothing is in the way.
    pub fn next_queued(&mut self) -> Option<String> {
        if self.busy || self.picker.is_some() || self.pending.is_some() {
            return None;
        }
        let next = self.queued.pop_front()?;
        Some(self.start_prompt(next))
    }

    /// Puts the queued prompts back in the input, for the user to send or change.
    fn unqueue(&mut self) {
        if self.queued.is_empty() {
            return;
        }
        let mut texts: Vec<String> = self.queued.drain(..).collect();
        if !self.input.trim().is_empty() {
            texts.push(std::mem::take(&mut self.input));
        }
        self.set_input(texts.join("\n"));
        self.toast(ToastKind::Info, "the queued prompts are back in the input");
    }

    /// `/reload` is done: the model is loaded with a `tokens` context, or it failed.
    /// Now on model `id`. The context meter measures the conversation against the new model's window at once,
    /// rather than the old model's until the next answer; the tokens and cost spent so far stay.
    pub fn switched_model(
        &mut self,
        id: String,
        effort: Option<smith_config::Effort>,
        window: Option<u64>,
    ) {
        self.status.model = id;
        self.status.effort = effort;
        if let Some((_, old)) = &mut self.status.context {
            *old = window;
        }
    }

    pub fn reloaded(&mut self, result: Result<(u64, String), String>) {
        self.set_busy(false);
        match result {
            Ok((tokens, message)) => {
                if let Some((_, window)) = &mut self.status.context {
                    *window = Some(tokens);
                }
                self.entries.push(Entry::Notice(message));
            }
            Err(e) => self
                .entries
                .push(Entry::Notice(format!("couldn't reload the model: {e}"))),
        }
    }

    /// `/compact` is done: the model now sees only the summary.
    pub fn compacted(&mut self, result: Result<smith_core::Compacted, String>) {
        self.set_busy(false);
        match result {
            Ok(done) => self.entries.push(Entry::Notice(format!(
                "compacted the conversation (~{} → ~{} tokens); earlier prompts can't be rewound to. What the model \
                 now has:\n{}",
                done.before_tokens, done.after_tokens, done.summary
            ))),
            Err(e) => self.entries.push(Entry::Error(format!("couldn't compact: {e}"))),
        }
    }

    pub fn finished(&mut self, result: Result<TurnReport, String>) {
        self.set_busy(false);
        if let Some(goal) = &mut self.goal {
            goal.active = false;
        }
        self.pending = None;
        let ended_well = matches!(&result, Ok(r) if r.stop == StopReason::EndTurn);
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
                            self.unqueue();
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
            Err(e) => {
                let hint = is_connection_error(&e).then(|| server_hint(&self.status.model));
                self.entries.push(Entry::Error(e));
                if let Some(hint) = hint {
                    self.entries.push(Entry::Notice(hint));
                }
            }
        }
        if !ended_well {
            self.unqueue();
        }
    }
}

/// Word characters for Readline-style word jumps and deletions (identifiers stay together, path separators split).
fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// How long before `now` the unix time `then` was, roughly.
/// What `/rewind` offers to take back, after a prompt with `files` files changed since, in order: the picker's
/// label and detail, and whether the conversation and the files go back.
fn rewind_choices(files: usize) -> Vec<(&'static str, &'static str, bool, bool)> {
    if files == 0 {
        vec![("The conversation", "no files changed since", true, false)]
    } else {
        vec![
            (
                "The conversation and the files",
                "puts back the {n} changed files too",
                true,
                true,
            ),
            (
                "The conversation only",
                "the files stay as they are now",
                true,
                false,
            ),
            (
                "The files only",
                "the conversation stays as it is",
                false,
                true,
            ),
        ]
    }
}

/// How the `/` popup describes a custom command: what it does, whose it is, and its arguments.
fn custom_detail(c: &smith_core::CustomCommand) -> String {
    let whose = match c.source {
        smith_core::CommandSource::Project => "project",
        smith_core::CommandSource::User => "yours",
        smith_core::CommandSource::Builtin => "built in",
    };
    match &c.argument_hint {
        Some(hint) => format!("{} · {whose} · /{} {hint}", c.description, c.name),
        None => format!("{} · {whose}", c.description),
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

pub(crate) fn ago(now: u64, then: u64) -> String {
    let secs = now.saturating_sub(then);
    match secs {
        0..60 => "just now".to_owned(),
        60..3600 => format!("{} min ago", secs / 60),
        3600..86_400 => format!("{} h ago", secs / 3600),
        86_400..172_800 => "yesterday".to_owned(),
        _ => format!("{} days ago", secs / 86_400),
    }
}

pub(crate) fn preview_of(output: &str) -> String {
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

/// Last lines of live output while a tool is still running, so progress scrolls into view in real time.
fn tail_preview_of(output: &str) -> String {
    let lines: Vec<&str> = output.lines().filter(|l| !l.trim().is_empty()).collect();
    let skip = lines.len().saturating_sub(OUTPUT_PREVIEW_LINES);
    let mut preview: Vec<String> = Vec::new();
    if skip > 0 {
        preview.push(format!("… ({skip} earlier lines)"));
    }
    preview.extend(
        lines[skip..]
            .iter()
            .map(|l| l.chars().take(300).collect::<String>()),
    );
    preview.join("\n")
}

/// The context size given to `/reload`: none, a number of tokens, or thousands of them (`16k` is 16384).
fn context_tokens(arg: &str) -> Result<Option<u64>, String> {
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

#[cfg(test)]
mod tests {

    #[test]
    fn reload_takes_a_context_size() {
        assert_eq!(context_tokens(""), Ok(None));
        assert_eq!(context_tokens("16384"), Ok(Some(16384)));
        assert_eq!(context_tokens("16K"), Ok(Some(16384)));
        assert!(context_tokens("lots").is_err());
        assert!(context_tokens("0").is_err());
        assert!(context_tokens("16").is_err(), "too small to be a context");
    }

    use super::*;
    use serde_json::json;

    #[test]
    fn a_failed_request_says_how_to_start_a_local_server() {
        let status = Status {
            model: "lmstudio/google/gemma".into(),
            ..Status::default()
        };
        let mut app = App::new(status.clone());
        app.finished(Err(
            "network error: error sending request: tcp connect error: Connection refused (os error 61)"
                .into(),
        ));
        assert!(
            app.entries
                .iter()
                .any(|e| matches!(e, Entry::Notice(n) if n.contains("lms server start"))),
            "{:#?}",
            app.entries
        );
        let mut other = App::new(status);
        other.finished(Err("invalid api key".into()));
        assert!(
            !other
                .entries
                .iter()
                .any(|e| matches!(e, Entry::Notice(n) if n.contains("lms"))),
            "{:#?}",
            other.entries
        );
    }

    #[test]
    fn deleting_a_saved_conversation_asks_first() {
        let mut app = App {
            session_ids: vec!["1-a".into(), "2-b".into()],
            picker_kind: PickerKind::Session,
            ..App::default()
        };
        let choices = vec![Choice::new("1", "a"), Choice::new("2", "b")];
        app.picker = Some(Picker::new("Resume", "", choices.clone()).with_delete_key());
        assert_eq!(app.handle_key(key(KeyCode::Char('d'))), Action::None);
        assert!(
            app.picker
                .as_ref()
                .is_some_and(|p| p.title == "Delete this conversation?")
        );
        assert_eq!(
            app.handle_key(key(KeyCode::Enter)),
            Action::DeleteSession("1-a".into())
        );
        // "No" keeps it, and the list isn't touched.
        app.session_ids = vec!["1-a".into(), "2-b".into()];
        app.picker_kind = PickerKind::Session;
        app.picker = Some(Picker::new("Resume", "", choices).with_delete_key());
        app.handle_key(key(KeyCode::Char('d')));
        app.handle_key(key(KeyCode::Down));
        assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::None);
    }

    #[test]
    fn closing_a_working_chat_asks_first() {
        let mut app = App {
            busy: true,
            ..App::default()
        };
        app.ask_close();
        assert!(app.picker.is_some(), "the confirmation shows");
        assert_eq!(app.handle_key(key(KeyCode::Down)), Action::None);
        assert_eq!(
            app.handle_key(key(KeyCode::Enter)),
            Action::None,
            "no keeps it"
        );
        app.ask_close();
        assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::CloseChat);
    }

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

    /// After `/model`, the status line measures the context against the new model's window, not the old one's,
    /// and keeps what was spent.
    #[test]
    fn a_model_switch_moves_the_context_meter_to_the_new_window() {
        let usage = |context_tokens, context_window| AgentEvent::Usage {
            usage: smith_providers::Usage {
                input_tokens: 4000,
                output_tokens: 100,
                ..Default::default()
            },
            cost_usd: Some(0.5),
            context_tokens,
            context_window,
            speed: None,
        };
        let mut app = App::default();
        app.on_event(usage(4000, Some(1_000_000)));
        assert_eq!(app.status.context, Some((4000, Some(1_000_000))));

        app.switched_model("lmstudio/gemma".into(), None, Some(8192));
        assert_eq!(app.status.model, "lmstudio/gemma");
        assert_eq!(app.status.context, Some((4000, Some(8192))));
        assert_eq!(app.status.cost_usd, Some(0.5), "spent stays spent");

        // A server that reports no usage still brings the window it loaded the model with.
        app.on_event(usage(0, Some(16384)));
        assert_eq!(app.status.context, Some((4000, Some(16384))));
    }

    #[test]
    fn command_palette_search_queued_bar_and_deny_with_feedback() {
        let mut app = App::default();
        // Ctrl+P opens command palette in immediate filter mode; typing "mode: plan" switches mode.
        assert_eq!(app.handle_key(ctrl('p')), Action::None);
        assert!(app.picker.as_ref().is_some_and(|p| p.filtering));
        typed(&mut app, "mode: plan");
        assert_eq!(
            app.handle_key(key(KeyCode::Enter)),
            Action::SetMode(Mode::Plan, Mode::Approval(ApprovalMode::Ask))
        );
        assert_eq!(app.status.mode, Mode::Plan);

        // Ctrl+F activates transcript search; typing updates query; Esc clears.
        app.handle_key(ctrl('f'));
        assert!(app.search.active);
        typed(&mut app, "needle");
        assert_eq!(app.search.query, "needle");
        app.handle_key(key(KeyCode::Esc));
        assert!(!app.search.active && app.search.query.is_empty());

        // Queued prompts can be dropped with Alt+X or pulled back into input with Alt+Up.
        app.busy = true;
        typed(&mut app, "first queued");
        app.handle_key(key(KeyCode::Enter));
        typed(&mut app, "second queued");
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(app.queued.len(), 2);
        app.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT));
        assert_eq!(app.queued, ["first queued"]);
        app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
        assert!(app.queued.is_empty());
        assert_eq!(app.input, "first queued");
        app.set_input(String::new());
        app.busy = false;

        // Live streaming tool output updates preview while running.
        app.on_event(AgentEvent::ToolCall {
            id: "s1".into(),
            name: "shell".into(),
            input: json!({}),
            title: "Run cargo test".into(),
            activity: smith_core::Activity::Execute,
            locations: vec![],
            preview: None,
            change: None,
        });
        app.on_event(AgentEvent::ToolOutputDelta {
            id: "s1".into(),
            text: "line 1\nline 2\nline 3\nline 4\nline 5\n".into(),
        });
        assert!(matches!(
            app.entries.last(),
            Some(Entry::Tool { state: ToolState::Running, preview, output, .. })
            if preview.contains("line 5") && output.contains("line 1")
        ));

        // Approval popup `[f]` collects inline feedback and attaches it to denial.
        app.pending = Some(Pending::new(ApprovalRequest {
            id: "a1".into(),
            tool: "shell".into(),
            title: "Run rm -rf".into(),
            input: json!({}),
            reason: "commands ask".into(),
            scope: None,
            preview: None,
            unsandboxed: false,
        }));
        assert_eq!(app.handle_key(key(KeyCode::Char('f'))), Action::None);
        assert!(app.pending.as_ref().is_some_and(|p| p.feedback_open));
        typed(&mut app, "use cargo clean");
        assert_eq!(
            app.handle_key(key(KeyCode::Enter)),
            Action::Answer {
                allow: false,
                always: false,
                feedback: Some("use cargo clean".into()),
            }
        );
        assert!(matches!(
            app.entries.last(),
            Some(Entry::Notice(n)) if n.contains("denied: Run rm -rf (use cargo clean)")
        ));
    }

    #[test]
    fn copy_history_search_panel_resize_and_editor_actions() {
        let mut app = App::default();
        app.load_history(vec![
            "fix parser bug".into(),
            "add unit tests\nfor auth".into(),
        ]);
        // Ctrl+R opens history search in immediate filter mode; typing filters and Enter loads it.
        assert_eq!(app.handle_key(ctrl('r')), Action::None);
        assert!(app.picker.as_ref().is_some_and(|p| p.filtering));
        typed(&mut app, "auth");
        assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::None);
        assert_eq!(app.input, "add unit tests\nfor auth");

        // Ctrl+G asks to open $EDITOR.
        assert_eq!(app.handle_key(ctrl('g')), Action::OpenEditor);

        // Alt+[ / Alt+] and `/panel 44` resize the panel.
        assert_eq!(
            app.handle_key(KeyEvent::new(KeyCode::Char(']'), KeyModifiers::ALT)),
            Action::ResizePanel(PanelResize::Delta(4))
        );
        assert_eq!(
            app.handle_key(KeyEvent::new(KeyCode::Char('['), KeyModifiers::ALT)),
            Action::ResizePanel(PanelResize::Delta(-4))
        );
        app.set_input("/panel 44".into());
        assert_eq!(
            app.handle_key(key(KeyCode::Enter)),
            Action::ResizePanel(PanelResize::Set(44))
        );

        // `/copy` copies last reply, `/copy code` copies last fenced block, Viewer `c` copies viewer text.
        app.entries.push(Entry::Assistant(
            "Here:\n```rust\nlet x = 1;\n```\nDone.".into(),
        ));
        app.set_input("/copy".into());
        assert!(matches!(
            app.handle_key(key(KeyCode::Enter)),
            Action::Copy { text, .. } if text.contains("let x = 1;")
        ));
        app.set_input("/copy code".into());
        assert!(matches!(
            app.handle_key(key(KeyCode::Enter)),
            Action::Copy { text, label } if text == "let x = 1;" && label.contains("rust")
        ));

        app.show("Diff", true, "+hello\n-world");
        assert!(matches!(
            app.handle_key(key(KeyCode::Char('c'))),
            Action::Copy { text, .. } if text == "+hello\n-world"
        ));

        // Ctrl+T toggles reasoning globally.
        assert!(!app.show_reasoning);
        app.handle_key(key(KeyCode::Esc));
        app.handle_key(ctrl('t'));
        assert!(app.show_reasoning);
    }

    #[test]
    fn multiline_navigation_and_readline_editing() {
        let alt = |code| KeyEvent::new(code, KeyModifiers::ALT);
        let mut app = App::default();
        typed(&mut app, "first line");
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
        typed(&mut app, "second");
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
        typed(&mut app, "third line here");

        // Up moves from line 2 (col 15) to line 1 (clamped to col 6), then to line 0 (col 6).
        app.handle_key(key(KeyCode::Up));
        assert_eq!(app.cursor, "first line\nsecond".chars().count());
        app.handle_key(key(KeyCode::Up));
        assert_eq!(app.cursor, 6);
        app.handle_key(key(KeyCode::Down));
        assert_eq!(app.cursor, "first line\nsecond".chars().count());
        app.handle_key(key(KeyCode::Down));
        assert_eq!(app.cursor, "first line\nsecond\nthird ".chars().count());

        // Ctrl+A / Ctrl+E stay on the current logical line.
        app.handle_key(ctrl('a'));
        assert_eq!(app.cursor, "first line\nsecond\n".chars().count());
        app.handle_key(ctrl('e'));
        assert_eq!(app.cursor, app.input.chars().count());

        // Ctrl+W deletes a word backward; Alt+B jumps backward; Ctrl+K kills to end of line.
        app.handle_key(ctrl('w'));
        assert_eq!(app.input, "first line\nsecond\nthird line ");
        app.handle_key(alt(KeyCode::Char('b')));
        app.handle_key(ctrl('k'));
        assert_eq!(app.input, "first line\nsecond\nthird ");

        // Ctrl+U kills only to the start of the current line, leaving earlier lines intact.
        app.handle_key(ctrl('u'));
        assert_eq!(app.input, "first line\nsecond\n");

        // Word-jump and delete-forward on path separators.
        app.set_input("src/app.rs test".into());
        app.cursor = 0;
        app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL));
        assert_eq!(app.cursor, 3, "stops after `src`");
        app.handle_key(alt(KeyCode::Char('d')));
        assert_eq!(app.input, "srcapp.rs test", "deletes `/` separator");
        app.handle_key(KeyEvent::new(KeyCode::Delete, KeyModifiers::CONTROL));
        assert_eq!(app.input, "src.rs test", "deletes `app`");
        app.handle_key(alt(KeyCode::Backspace));
        assert_eq!(app.input, ".rs test", "deletes `src` backward");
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
        // Busy: Enter queues the prompt, Ctrl+C cancels.
        typed(&mut app, "next");
        assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::None);
        assert_eq!(app.queued, ["next"]);
        assert!(app.input.is_empty());
        assert_eq!(app.handle_key(ctrl('c')), Action::Cancel);
        app.finished(Err("boom".into()));
        // It failed, so the queued prompt is back in the input rather than sent.
        assert!(app.entries.contains(&Entry::Error("boom".into())));
        assert_eq!(app.input, "next");
        assert!(app.queued.is_empty() && app.next_queued().is_none());
        // Idle: Ctrl+C clears the input, then quits.
        assert_eq!(app.handle_key(ctrl('c')), Action::None);
        assert!(app.input.is_empty());
        // History has the queued prompt too, newest first.
        app.handle_key(key(KeyCode::Up));
        assert_eq!(app.input, "next");
        app.handle_key(key(KeyCode::Up));
        assert_eq!(app.input, "hél\nxo");
        app.handle_key(key(KeyCode::Down));
        app.handle_key(key(KeyCode::Down));
        assert!(app.input.is_empty());
        assert_eq!(app.handle_key(ctrl('c')), Action::Quit);
    }

    #[test]
    fn queued_prompts_run_after_a_finished_one() {
        let mut app = App::default();
        typed(&mut app, "first");
        app.handle_key(key(KeyCode::Enter));
        typed(&mut app, "second");
        app.handle_key(key(KeyCode::Enter));
        assert!(
            matches!(app.toasts.back(), Some(t) if t.message.contains("queued") && t.message.contains("second"))
        );
        assert_eq!(app.next_queued(), None, "busy");
        app.finished(Ok(TurnReport {
            stop: StopReason::EndTurn,
            text: "ok".into(),
            turns: 1,
            tool_calls: 0,
            usage: smith_core::Usage::default(),
            cost_usd: None,
            duration_ms: 1,
        }));
        assert_eq!(app.next_queued(), Some("second".into()));
        assert!(app.busy);
        assert_eq!(app.entries.last(), Some(&Entry::User("second".into())));

        // `!command` while idle runs it; while busy, it waits.
        app.busy = false;
        typed(&mut app, "!ls -la");
        assert_eq!(
            app.handle_key(key(KeyCode::Enter)),
            Action::Shell("ls -la".into())
        );
        assert!(app.busy);
        typed(&mut app, "!pwd");
        assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::None);
        assert_eq!(app.input, "!pwd");
    }

    fn custom(name: &str, hint: Option<&str>) -> smith_core::CustomCommand {
        smith_core::CustomCommand {
            name: name.into(),
            description: format!("does {name}"),
            argument_hint: hint.map(str::to_owned),
            template: "x".into(),
            source: smith_core::CommandSource::Project,
            path: format!(".agent-smith/commands/{name}.md").into(),
        }
    }

    #[test]
    fn custom_commands_complete_run_and_never_shadow_built_ins() {
        let mut app = App::default();
        let commands = smith_core::Commands {
            commands: vec![
                custom("review", Some("<file>")),
                custom("standup", None),
                custom("model", None),
            ],
            problems: vec!["bad.md: the prompt is empty".into()],
        };
        app.set_commands(commands.clone());
        let names: Vec<&str> = app.custom.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["review", "standup"]);
        let notices = app.entries.len();
        assert_eq!(
            notices, 2,
            "the empty file and the shadowed /model: {:#?}",
            app.entries
        );
        app.set_commands(commands);
        assert_eq!(app.entries.len(), notices, "each problem shows once");

        // The popup lists them with whose they are; Enter on one that takes arguments puts it in the input.
        typed(&mut app, "/rev");
        let completion = app.completion.clone().expect("popup");
        assert_eq!(completion.matches[0], "review");
        assert_eq!(
            completion.details[0],
            "does review · project · /review <file>"
        );
        assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::None);
        assert_eq!(app.input, "/review ");
        typed(&mut app, "src/lib.rs");
        assert_eq!(
            app.handle_key(key(KeyCode::Enter)),
            Action::Submit("/review src/lib.rs".into())
        );
        // Without arguments, Enter in the popup runs it; while busy it queues like a prompt.
        typed(&mut app, "/stand");
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(app.queued.front().map(String::as_str), Some("/standup"));
    }

    #[test]
    fn goal_starts_reports_and_stops() {
        let mut app = App::default();
        app.status.mode = Mode::Approval(smith_config::ApprovalMode::AutoEdit);
        let run = |app: &mut App, line: &str| {
            typed(app, line);
            app.handle_key(key(KeyCode::Esc));
            app.handle_key(key(KeyCode::Enter))
        };
        let Action::Goal(goal) = run(&mut app, "/goal fix it --until \"cargo test\"") else {
            panic!("a goal: {:#?}", app.entries)
        };
        assert_eq!(goal.check.as_deref(), Some("cargo test"));
        assert!(app.busy);
        assert!(
            matches!(app.entries.last(), Some(Entry::User(u)) if u.starts_with("/goal fix it"))
        );
        app.on_event(AgentEvent::Goal {
            goal: "fix it".into(),
            round: 1,
            max_rounds: 20,
            state: smith_core::GoalState::NotYet {
                why: "`cargo test` failed".into(),
            },
        });
        assert!(
            matches!(app.entries.last(), Some(Entry::Notice(n)) if n.contains("round 1 of 20"))
        );
        assert_eq!(run(&mut app, "/goal stop"), Action::Cancel);
        assert_eq!(run(&mut app, "/goal again"), Action::None, "busy");
        app.finished(Ok(TurnReport {
            stop: StopReason::Cancelled,
            text: String::new(),
            turns: 1,
            tool_calls: 0,
            usage: smith_core::Usage::default(),
            cost_usd: None,
            duration_ms: 0,
        }));
        assert!(!app.goal.as_ref().expect("goal").active);
        assert_eq!(run(&mut app, "/goal stop"), Action::None);
        assert!(matches!(app.toasts.back(), Some(t) if t.message == "no goal is running"));
        assert_eq!(run(&mut app, "/goal x --until"), Action::None);
        assert!(matches!(app.entries.last(), Some(Entry::Error(_))));
        app.status.mode = Mode::Plan;
        assert_eq!(run(&mut app, "/goal x"), Action::None, "not in plan mode");
    }

    #[test]
    fn effort_is_picked_or_typed() {
        use smith_config::Effort;
        let mut app = App::default();
        app.status.effort = Some(Effort::Low);
        typed(&mut app, "/effort");
        app.handle_key(key(KeyCode::Esc));
        app.handle_key(key(KeyCode::Enter));
        let picker = app.picker.as_ref().expect("picker");
        assert_eq!(picker.selected, 2, "low, after default and off");
        app.handle_key(key(KeyCode::Up));
        assert_eq!(
            app.handle_key(key(KeyCode::Enter)),
            Action::SetEffort(Some(Effort::Off))
        );
        typed(&mut app, "/effort default");
        app.handle_key(key(KeyCode::Esc));
        assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::SetEffort(None));
        typed(&mut app, "/effort high");
        app.handle_key(key(KeyCode::Esc));
        assert_eq!(
            app.handle_key(key(KeyCode::Enter)),
            Action::SetEffort(Some(Effort::High))
        );
        typed(&mut app, "/effort huge");
        app.handle_key(key(KeyCode::Esc));
        assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::None);
        assert!(matches!(app.entries.last(), Some(Entry::Error(e)) if e.contains("huge")));
    }

    #[test]
    fn slash_lists_commands() {
        let mut app = App::default();
        typed(&mut app, "/");
        let names = |app: &App| {
            app.completion
                .as_ref()
                .map(|c| c.matches.clone())
                .unwrap_or_default()
        };
        assert_eq!(names(&app).len(), complete::COMMANDS.len());
        assert_eq!(
            app.completion.as_ref().map(|c| c.details.len()),
            Some(complete::COMMANDS.len())
        );
        typed(&mut app, "mo");
        assert_eq!(names(&app), ["model", "mode"]);
        // Down, then Enter runs the selected command.
        app.handle_key(key(KeyCode::Down));
        assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::None);
        assert!(app.input.is_empty() && app.completion.is_none());
        assert!(matches!(app.entries.last(), Some(Entry::Notice(n)) if n.starts_with("mode:")));
        // The whole name typed: Enter runs that one, not a longer one.
        typed(&mut app, "/mode");
        app.handle_key(key(KeyCode::Enter));
        assert!(matches!(app.entries.last(), Some(Entry::Notice(n)) if n.starts_with("mode:")));
        // Tab completes the name, to type an argument; the popup closes past the name.
        typed(&mut app, "/pa");
        assert_eq!(app.handle_key(key(KeyCode::Tab)), Action::None);
        assert_eq!(app.input, "/panel ");
        typed(&mut app, "x");
        assert!(app.completion.is_none());
        // Esc closes it; Enter then sends what's typed.
        app.set_input(String::new());
        typed(&mut app, "/zz");
        assert_eq!(names(&app), Vec::<String>::new());
        app.set_input("/u".into());
        app.update_completion();
        app.handle_key(key(KeyCode::Esc));
        assert!(app.completion.is_none());
        typed(&mut app, "x");
        assert!(
            app.completion.is_none(),
            "stays closed while typing the same command"
        );
        app.handle_key(key(KeyCode::Enter));
        assert!(matches!(app.entries.last(), Some(Entry::Error(e)) if e.contains("/ux")));
    }

    #[test]
    fn at_completes_workspace_files() {
        let mut app = App::default();
        typed(&mut app, "look at @ap");
        assert_eq!(
            app.completion.as_ref().map(|c| c.query.as_str()),
            Some("ap")
        );
        // The first `@` asks for the file list (here, the last key's action).
        app.set_input("look at @a".into());
        app.files_requested = false;
        assert_eq!(app.handle_key(key(KeyCode::Char('p'))), Action::ListFiles);
        app.files = Some(vec![
            "src/app.rs".into(),
            "docs/api.md".into(),
            "src/ui.rs".into(),
        ]);
        app.update_completion();
        let matches = app
            .completion
            .as_ref()
            .map(|c| c.matches.clone())
            .unwrap_or_default();
        assert_eq!(matches, ["src/app.rs", "docs/api.md"]);
        app.handle_key(key(KeyCode::Down));
        assert_eq!(app.handle_key(key(KeyCode::Tab)), Action::None);
        assert_eq!(app.input, "look at @docs/api.md ");
        assert!(app.completion.is_none());

        // Esc closes the popup for this mention; Enter then sends.
        typed(&mut app, "and @s");
        assert!(app.completion.is_some());
        app.handle_key(key(KeyCode::Esc));
        assert!(app.completion.is_none());
        typed(&mut app, "r");
        assert!(app.completion.is_none(), "stays closed for the same @");
        assert_eq!(
            app.handle_key(key(KeyCode::Enter)),
            Action::Submit("look at @docs/api.md and @sr".into())
        );
    }

    #[test]
    fn shift_arrows_and_the_wheel_scroll() {
        let mut app = App::default();
        typed(&mut app, "draft");
        let shift = |code| KeyEvent::new(code, KeyModifiers::SHIFT);
        app.handle_key(shift(KeyCode::Up));
        app.handle_key(shift(KeyCode::Up));
        assert_eq!(app.scroll, 2);
        assert_eq!(app.input, "draft", "not history recall");
        app.handle_key(shift(KeyCode::Down));
        assert_eq!(app.scroll, 1);
        app.scroll_lines(-5);
        assert_eq!(app.scroll, 0);
        // With the viewer open, the wheel moves it instead.
        app.show("t", false, "a\nb\nc");
        app.scroll_lines(-3);
        assert_eq!(app.viewer.as_ref().map(|v| v.scroll), Some(3));
        assert_eq!(app.scroll, 0);
    }

    #[test]
    fn chat_keys_and_commands() {
        let mut app = App {
            tabs: vec![Tab::default(), Tab::default()],
            ..App::default()
        };
        let alt = |code| KeyEvent::new(code, KeyModifiers::ALT);
        assert_eq!(app.handle_key(ctrl('n')), Action::NewChat(None));
        assert_eq!(
            app.handle_key(alt(KeyCode::Char('2'))),
            Action::SelectChat(1)
        );
        assert_eq!(app.handle_key(alt(KeyCode::Right)), Action::NextChat(true));
        assert_eq!(app.handle_key(alt(KeyCode::Left)), Action::NextChat(false));
        let mut command = |text: &str| {
            app.input = text.to_owned();
            app.cursor = text.chars().count();
            app.handle_key(key(KeyCode::Enter))
        };
        assert_eq!(
            command("/chat new docs"),
            Action::NewChat(Some("docs".into()))
        );
        assert_eq!(command("/chat 2"), Action::SelectChat(1));
        assert_eq!(command("/chat close"), Action::CloseChat);
        assert_eq!(
            command("/worktree new Fix parser"),
            Action::NewWorktreeChat(Some("Fix parser".into()))
        );
        assert_eq!(command("/worktree new"), Action::NewWorktreeChat(None));
        assert_eq!(
            command("/worktree"),
            Action::Worktree(WorktreeCommand::Status)
        );
        assert_eq!(
            command("/worktree commit fix the parser"),
            Action::Worktree(WorktreeCommand::Commit("fix the parser".into()))
        );
        assert_eq!(
            command("/worktree remove --force"),
            Action::Worktree(WorktreeCommand::Remove { force: true })
        );
        assert_eq!(command("/chat 3"), Action::None);
        assert_eq!(command("/chat"), Action::None);
        assert!(
            matches!(&app.entries[..], [Entry::Error(e), Entry::Notice(list)]
            if e.contains("no chat \"3\"") && list.contains("1 ") && list.contains("(this one)"))
        );
        app.input = "/worktree delete".into();
        app.cursor = app.input.chars().count();
        assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::None);
        assert!(
            matches!(app.entries.last(), Some(Entry::Error(e)) if e.contains("/worktree new [name]"))
        );
    }

    #[test]
    fn diffs_open_in_the_viewer() {
        let mut app = App {
            pending: Some(Pending::new(ApprovalRequest {
                id: "1".into(),
                tool: "edit_file".into(),
                title: "Edit a.rs".into(),
                input: json!({}),
                reason: "edits ask".into(),
                scope: None,
                preview: Some("--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-x\n+y\n".into()),
                unsandboxed: false,
            })),
            ..App::default()
        };
        assert_eq!(app.handle_key(key(KeyCode::Char('v'))), Action::None);
        let viewer = app.viewer.as_ref().expect("viewer");
        assert_eq!(
            viewer.lines[3],
            ("-x".to_owned(), crate::viewer::LineKind::Removed)
        );
        // The viewer takes the keys; `y` doesn't answer the approval behind it.
        assert_eq!(app.handle_key(key(KeyCode::Char('y'))), Action::None);
        app.handle_key(key(KeyCode::Esc));
        assert!(app.viewer.is_none() && app.pending.is_some());
        assert_eq!(
            app.handle_key(key(KeyCode::Char('y'))),
            Action::Answer {
                allow: true,
                always: false,
                feedback: None,
            }
        );

        // Ctrl+O: the latest tool call, changes and whole output.
        app.on_event(AgentEvent::ToolCall {
            id: "t".into(),
            name: "edit_file".into(),
            input: json!({}),
            title: "Edit a.rs".into(),
            activity: smith_core::Activity::Edit,
            locations: vec![],
            preview: Some("@@ -1 +1 @@\n-x\n+y\n".into()),
            change: None,
        });
        app.on_event(AgentEvent::ToolResult {
            id: "t".into(),
            name: "edit_file".into(),
            is_error: false,
            output: "Edited a.rs".into(),
        });
        app.handle_key(ctrl('o'));
        let lines: Vec<&str> = app
            .viewer
            .as_ref()
            .expect("viewer")
            .lines
            .iter()
            .map(|(l, _)| l.as_str())
            .collect();
        assert_eq!(
            lines,
            [
                "Changes",
                "@@ -1 +1 @@",
                "-x",
                "+y",
                "",
                "Output",
                "Edited a.rs"
            ]
        );
    }

    #[test]
    fn approvals_take_the_keys() {
        let mut app = App {
            pending: Some(Pending::new(ApprovalRequest {
                id: "1".into(),
                tool: "exec".into(),
                title: "Run cargo test".into(),
                input: json!({}),
                reason: "commands ask".into(),
                scope: None,
                preview: None,
                unsandboxed: false,
            })),
            ..App::default()
        };
        // No scope: "always" isn't offered, so `a` does nothing.
        assert_eq!(app.handle_key(key(KeyCode::Char('a'))), Action::None);
        assert!(app.input.is_empty());
        assert_eq!(
            app.handle_key(key(KeyCode::Char('n'))),
            Action::Answer {
                allow: false,
                always: false,
                feedback: None,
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
            preview: None,
            change: None,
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
                diff: String::new(),
                output: "1\n2\n3\n4\n5\n6".into(),
            }
        );
    }
}
