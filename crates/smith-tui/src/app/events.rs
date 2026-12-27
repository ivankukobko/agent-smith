//! Agent event stream handling, turn completion, model reload/switch, and compaction callbacks.

use smith_core::{AgentEvent, StopReason, TurnReport};

use super::{App, Entry, GoalView, Mode, ToolState, is_connection_error, server_hint};
use crate::text::{preview_of, tail_preview_of};
use crate::toast::ToastKind;

impl App {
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
                            let cut = smith_util::floor_char_boundary(&text, room);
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

    /// The next queued prompt, started, when the last one finished and nothing is in the way.
    pub fn next_queued(&mut self) -> Option<String> {
        if self.busy || self.picker.is_some() || self.pending.is_some() {
            return None;
        }
        let next = self.queued.pop_front()?;
        Some(self.start_prompt(next))
    }

    /// Puts the queued prompts back in the input, for the user to send or change.
    pub(super) fn unqueue(&mut self) {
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

    /// `/reload` is done: the model is loaded with a `tokens` context, or it failed.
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
                "compacted the conversation (~{} → ~{} tokens); /rewind can still go back to earlier prompts. \
                 What the model now has:\n{}",
                done.before_tokens, done.after_tokens, done.summary
            ))),
            Err(e) => self.entries.push(Entry::Error(format!("couldn't compact: {e}"))),
        }
    }

    /// A prompt finished.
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
