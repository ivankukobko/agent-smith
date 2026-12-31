//! Command palette (`Ctrl+P`) population and action dispatch.

use smith_config::ApprovalMode;

use super::{Action, App, Mode, PickerKind, custom_detail};
use crate::picker::Picker;
use smith_core::Choice;

/// An item in the `Ctrl+P` command palette.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PaletteAction {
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

impl App {
    /// Opens the fuzzy command palette (`Ctrl+P`) in immediate filter mode.
    pub(super) fn open_palette(&mut self) {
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
                Choice::new(
                    "Trust level of this workspace",
                    "/trust · standard / relaxed / open",
                ),
                PaletteAction::Command("/trust".into()),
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

    pub(super) fn run_palette_action(&mut self, action: PaletteAction) -> Action {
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
}
