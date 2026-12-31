//! Conversation rewind, checkpoint restoration, and history rollback for [`Session`].

use smith_providers::Message;

use super::Session;
use crate::rewind::{PromptMark, RewindPoint, Rewound};

impl Session {
    /// Starts a new conversation: the history goes, the totals (usage, tool calls) and loaded tools stay.
    pub fn clear(&mut self) {
        self.messages.clear();
        self.forget_views();
        self.last_context_tokens = 0;
        self.marks.clear();
    }

    /// The next prompt is shown (and rewound to) as `label`: the prompt as typed, when what's sent adds to it
    /// (attached files).
    pub fn label_next_prompt(&mut self, label: &str) {
        self.next_label = Some(label.to_owned());
    }

    /// Where each prompt starts, for saving with the conversation.
    pub fn prompt_marks(&self) -> &[PromptMark] {
        &self.marks
    }

    /// The prompts the conversation can go back to, newest first, each with the files changed since.
    pub fn rewind_points(&self) -> Vec<RewindPoint> {
        let store = self.workspace.checkpoints();
        let mut files: Vec<String> = Vec::new();
        let mut points = Vec::new();
        for (index, mark) in self.marks.iter().enumerate().rev() {
            for id in mark.checkpoints.iter().rev() {
                let Some(checkpoint) = store.and_then(|s| s.get(id)) else {
                    continue;
                };
                if checkpoint.manifest.undone {
                    continue;
                }
                for entry in checkpoint.manifest.files {
                    if !files.contains(&entry.path) {
                        files.push(entry.path);
                    }
                }
            }
            points.push(RewindPoint {
                index,
                text: mark.text.clone(),
                files: files.clone(),
            });
        }
        points
    }

    /// Goes back to before prompt `index` (see [`Session::rewind_points`]): the conversation as it was then
    /// (`conversation`), and the files the agent changed since put back (`files`). Changing files waits for no
    /// one: if another chat is changing the workspace, this fails.
    pub fn rewind(
        &mut self,
        index: usize,
        conversation: bool,
        files: bool,
    ) -> Result<Rewound, String> {
        let mark = self
            .marks
            .get(index)
            .cloned()
            .ok_or_else(|| format!("there's no prompt {index} to go back to"))?;
        let mut rewound = Rewound {
            prompt: mark.text.clone(),
            ..Rewound::default()
        };
        if files {
            let store = self.workspace.checkpoints().cloned().ok_or(
                "there are no checkpoints (no state directory), so files can't be put back",
            )?;
            let _turn = self.edit_lock.clone().try_lock_owned().map_err(|_| {
                "another chat is changing the workspace; rewind when it's done".to_owned()
            })?;
            let ids: Vec<&String> = self.marks[index..]
                .iter()
                .flat_map(|m| &m.checkpoints)
                .collect();
            for id in ids.into_iter().rev() {
                if let Some(undone) = store.undo(id, &self.workspace).map_err(|e| e.to_string())? {
                    for path in undone.restored {
                        if !rewound.restored.contains(&path) {
                            rewound.restored.push(path);
                        }
                    }
                    rewound.removed.extend(undone.removed);
                }
            }
            rewound.restored.retain(|p| !rewound.removed.contains(p));
        }
        if conversation {
            self.roll_back((mark.messages, mark.blocks));
            // Measured with the prompts that are gone; the next answer says anew.
            self.last_context_tokens = 0;
            // Changes made by the prompts dropped here came after the prompt before them: rewinding to that one
            // later still puts them back.
            let dropped: Vec<String> = self
                .marks
                .drain(index..)
                .flat_map(|m| m.checkpoints)
                .collect();
            if let Some(before) = self.marks.last_mut() {
                before.checkpoints.extend(dropped);
            }
        }
        Ok(rewound)
    }

    /// Picks up a saved conversation: its messages replace the history, and the whole of it is sent until
    /// [`Session::restore_view`] says otherwise. Files the model read before aren't remembered as read, so it
    /// reads them again before changing them.
    pub fn restore(&mut self, messages: Vec<Message>, marks: Vec<PromptMark>) {
        let len = messages.len();
        self.messages = messages;
        self.forget_views();
        self.last_context_tokens = 0;
        // Marks past the conversation (a file edited by hand) can't be gone back to.
        self.marks = marks.into_iter().filter(|m| m.messages <= len).collect();
    }

    /// Continues the saved conversation `saved` on `model`, the one this session uses.
    pub fn resume(&mut self, saved: crate::SavedSession, model: &str) {
        self.restore(saved.messages, saved.marks);
        // What was sent fits the model it was made for.
        if saved.model == model {
            self.restore_view(saved.view);
        }
    }

    /// Sends `view` in place of the start of the restored conversation, as was sent when it was saved, so a server
    /// that still holds what it computed for that can reuse it. Pass it only for the model it was made for. A
    /// view that doesn't fit the conversation is ignored.
    pub fn restore_view(&mut self, view: Option<crate::ContextView>) {
        self.view = view.filter(|v| v.project(&self.messages).is_some());
        self.view_restored = self.view.is_some();
    }

    /// Takes back the prompt just sent (nothing was answered): its messages and its mark.
    pub(super) fn take_back_prompt(&mut self, rollback: (usize, usize)) {
        self.roll_back(rollback);
        self.marks.pop();
    }

    /// Undoes everything after the `(message count, content count of the last message)` taken earlier.
    pub(super) fn roll_back(&mut self, (len, last_content): (usize, usize)) {
        self.messages.truncate(len);
        if let Some(last) = self.messages.last_mut() {
            last.content.truncate(last_content);
        }
        // Gone back to before what the view stands for: the whole conversation from there is sent again.
        if self
            .view
            .as_ref()
            .is_some_and(|v| v.project(&self.messages).is_none())
        {
            self.view = None;
        }
        if let Some(own) = &mut self.own_model
            && own
                .view
                .as_ref()
                .is_some_and(|v| v.project(&self.messages).is_none())
        {
            own.view = None;
        }
    }

    /// The conversation is another one now: nothing that was sent stands for it.
    fn forget_views(&mut self) {
        self.view = None;
        if let Some(own) = &mut self.own_model {
            own.view = None;
        }
    }
}
