//! Subagent invocation and event forwarding for [`Session`].

use std::sync::Arc;

use serde_json::Value;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::Session;
use crate::{AgentEvent, StopReason};

impl Session {
    /// Runs a `subagent` call: a fresh session with this one's settings (no subagents of its own) does the
    /// task; its final answer is the result. Its usage and tool calls count towards this session's, its edits
    /// join this prompt's checkpoints (so `/undo` and `/rewind` cover them), and its tool calls are shown.
    pub(super) fn run_subagent<'a>(
        &'a mut self,
        id: &'a str,
        input: &'a Value,
        deadline: Instant,
        on_event: &'a mut (dyn FnMut(AgentEvent) + Send),
        cancel: &'a CancellationToken,
    ) -> futures_util::future::BoxFuture<'a, (String, bool)> {
        Box::pin(async move {
            let (description, prompt) = match crate::subagent::parse(input) {
                Ok(parsed) => parsed,
                Err(e) => return (e, true),
            };
            let mut sub = match self.template().session(self.approver.clone()) {
                Ok(sub) => sub,
                Err(e) => return (format!("couldn't start the subagent: {e}"), true),
            };
            sub.subagents = false;
            sub.call_id_prefix = format!("{}{id}/", self.call_id_prefix);
            sub.deadline_override = Some(deadline);
            if !sub.hooks.prompt_end.is_empty() {
                let mut hooks = (*sub.hooks).clone();
                hooks.prompt_end.clear();
                sub.hooks = Arc::new(hooks);
            }
            sub.config
                .system_prompt
                .push_str(crate::subagent::SUBAGENT_NOTE);
            sub.usage = self.usage;
            sub.cost = self.cost;
            sub.tool_calls = self.tool_calls;
            sub.acted = self.acted;
            // The subagent takes the workspace lock itself when it changes something.
            self.edit_guard = None;
            let parent_context_tokens = self.last_context_tokens;
            let mut forward = |event: AgentEvent| match event {
                AgentEvent::ToolCall {
                    id,
                    name,
                    input,
                    title,
                    activity,
                    locations,
                    preview,
                    change,
                } => on_event(AgentEvent::ToolCall {
                    id,
                    name,
                    input,
                    title: format!("{description} › {title}"),
                    activity,
                    locations,
                    preview,
                    change,
                }),
                delta @ AgentEvent::ToolOutputDelta { .. }
                | delta @ AgentEvent::ToolResult { .. } => on_event(delta),
                AgentEvent::Notice { message } => on_event(AgentEvent::Notice {
                    message: format!("subagent ({description}): {message}"),
                }),
                AgentEvent::Usage {
                    usage,
                    cost_usd,
                    context_window,
                    speed,
                    ..
                } => on_event(AgentEvent::Usage {
                    usage,
                    cost_usd,
                    context_tokens: parent_context_tokens,
                    context_window,
                    speed,
                }),
                // Its text, thinking and to-do list stay its own.
                _ => {}
            };
            let result = sub.run(&prompt, &mut forward, cancel).await;
            self.usage = sub.usage;
            self.cost = sub.cost;
            self.tool_calls = sub.tool_calls;
            self.acted = sub.acted;
            let checkpoints: Vec<String> = sub
                .marks
                .iter()
                .flat_map(|m| m.checkpoints.clone())
                .collect();
            if let Some(mark) = self.marks.last_mut() {
                mark.checkpoints.extend(checkpoints);
                // Start a fresh parent checkpoint so any subsequent parent edits record *after*
                // the subagent's checkpoints in chronological order for rewind.
                if let Some(next_cp) = self.workspace.begin_checkpoint(&mark.text) {
                    mark.checkpoints.push(next_cp);
                }
            }
            match result {
                Ok(report) => {
                    let text = report.text.trim();
                    let text = if text.is_empty() {
                        "(the subagent finished without a report)"
                    } else {
                        text
                    };
                    if report.stop == StopReason::EndTurn {
                        (text.to_owned(), false)
                    } else {
                        (
                            format!("(the subagent stopped: {})\n{text}", report.stop),
                            true,
                        )
                    }
                }
                Err(e) => (format!("the subagent failed: {e}"), true),
            }
        })
    }
}
