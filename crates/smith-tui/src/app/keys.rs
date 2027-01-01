//! What each key does.

use super::*;

impl App {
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
    pub(super) fn complete_key(&mut self, key: KeyEvent) -> Option<Action> {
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

    pub(super) fn handle_key_inner(&mut self, key: KeyEvent) -> Action {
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
                        PickerKind::Model if id == super::pickers::ADD_PROVIDER => {
                            Action::AddProvider
                        }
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
                        PickerKind::Level => smith_config::TrustLevel::ALL
                            .get(index)
                            .map_or(Action::None, |l| Action::SetLevel(*l)),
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

    pub(super) fn answer(&mut self, allow: bool, always: bool, feedback: Option<String>) -> Action {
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

    pub(super) fn step_search(&mut self, forward: bool) {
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
}
