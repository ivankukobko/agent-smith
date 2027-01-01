//! The UI's state and how keys and agent events change it. No terminal here, so it can be tested directly.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use smith_core::{ApprovalRequest, Speed};

use smith_config::ApprovalMode;

use crate::appearance::Appearance;
use crate::complete::{self, Completion};
use crate::picker::{Picked, Picker};
use crate::toast::{self, Toast, ToastKind};
use crate::viewer::{Viewer, ViewerAction};
use smith_core::{Choice, Mode};

mod commands;
mod events;
mod input;
mod keys;
mod palette;
mod pickers;
#[cfg(test)]
mod tests;

pub(crate) use commands::goal_state;
use palette::PaletteAction;
use pickers::rewind_choices;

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
    /// The workspace's level: each [`smith_config::TrustLevel`].
    Level,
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
    /// Set up another model provider.
    AddProvider,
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
    /// Show what fills the context window; whether to list every item.
    Context(bool),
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
    /// Give the workspace a level, in the user config.
    SetLevel(smith_config::TrustLevel),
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
    /// Open a new chat in a new git worktree (named `name`, if given) of the repository at `repo` (this chat's
    /// own repository when `None`) and switch to it.
    NewWorktreeChat {
        name: Option<String>,
        repo: Option<String>,
    },
    /// Open a new chat in the project folder at this path and switch to it.
    OpenProject(String),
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
    /// The level the user gave the workspace; shown unless it is the usual one.
    pub level: smith_config::TrustLevel,
    /// The providers that run on the user's ChatGPT plan, which is shown next to their models.
    pub plan_providers: Vec<String>,
}

impl Status {
    /// Whether the model is used on the user's ChatGPT plan.
    pub fn on_plan(&self) -> bool {
        self.model
            .split_once('/')
            .is_some_and(|(provider, _)| self.plan_providers.iter().any(|p| p == provider))
    }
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
    /// What filled the context window after the last job, for the side panel.
    pub context: Option<Box<smith_core::ContextBreakdown>>,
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
| `/provider add` | set up another provider: an API key, a cloud, a company gateway |
| `/model [provider/name]` | pick a model, or switch to one by name |
| `/effort` | set how hard the model thinks |
| `/trust [standard\\|relaxed\\|open]` | how much the agent may do in this workspace without asking |
| `/diff` | show the workspace's changes |
| `/context` | what fills the context window, by category |
| `/copy [code\\|all]` | copy the last reply, last code block, or whole chat to clipboard |
| `/undo` | revert the files changed by the last prompt |
| `/rewind` | go back to before an earlier prompt |
| `/goal <goal> [--until \"<command>\"]` | keep working until the goal is met |
| `/compact [what to keep]` | replace the conversation with a summary |
| `/reload [tokens]` | reload the LM Studio model with that context size |
| `/new` or `/clear` | start a new conversation |
| `/resume` | pick up a saved conversation |
| `/worktree new [--repo path] [name]` | open a chat in its own git worktree (of another repository with `--repo`) |
| `/open <path>` | open a chat in another project folder |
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
        if text.starts_with('/') {
            return self.slash_command(&text);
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
    pub(crate) fn start_prompt(&mut self, text: String) -> String {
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
}

/// How the `/` popup describes a custom command: what it does, whose it is, and its arguments.
fn custom_detail(c: &smith_core::CustomCommand) -> String {
    let whose = match c.source {
        smith_core::CommandSource::Project => "project",
        smith_core::CommandSource::User => "yours",
        smith_core::CommandSource::Builtin => "built in",
        smith_core::CommandSource::Server => "from its MCP server",
    };
    match &c.argument_hint {
        Some(hint) => format!("{} · {whose} · /{} {hint}", c.description, c.name),
        None => format!("{} · {whose}", c.description),
    }
}
