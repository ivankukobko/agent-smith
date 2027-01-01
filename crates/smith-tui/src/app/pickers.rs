//! Picker flows for models, saved sessions, rewind points, and prompt history search.

use super::{App, Entry, PickerKind};
use crate::picker::Picker;
use crate::text::ago;
use crate::toast::ToastKind;
use smith_core::Choice;

/// The last line of `/model`'s list. Models are `provider/name`, so none is called this.
pub(super) const ADD_PROVIDER: &str = "Add a provider…";

impl App {
    /// Opens reverse search over prompt history (`Ctrl+R`), starting in immediate filter mode.
    pub(super) fn open_history_search(&mut self) {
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
    pub(super) fn choose_rewind(&mut self, at: usize) {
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

    pub fn open_models(&mut self, mut models: Vec<Choice>) {
        if models.is_empty() {
            self.entries.push(Entry::Error(
                "no models found: add a provider with /provider add, or start Ollama or LM Studio"
                    .into(),
            ));
            return;
        }
        let current = models
            .iter()
            .position(|m| m.label == self.status.model)
            .unwrap_or(0);
        models.push(Choice::new(
            ADD_PROVIDER,
            "an API key, a cloud or a company gateway",
        ));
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
}

/// What `/rewind` offers to take back, after a prompt with `files` files changed since, in order: the picker's
/// label and detail, and whether the conversation and the files go back.
pub(super) fn rewind_choices(files: usize) -> Vec<(&'static str, &'static str, bool, bool)> {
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
