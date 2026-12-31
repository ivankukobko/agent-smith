//! Subagent invocation and event forwarding for [`Session`].

use std::sync::Arc;

use serde_json::Value;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use smith_tools::AuditEvent;

use super::{Keep, Session, record, redact_and_cut};
use crate::{AgentEvent, StopReason};

impl Session {
    /// Runs a `subagent` call: a fresh session with this one's settings (no subagents of its own), on the model
    /// for subagents if there is one, does the task; its final answer is the result. Its usage and tool calls
    /// count towards this session's, its edits join this prompt's checkpoints (so `/undo` and `/rewind` cover
    /// them), and its tool calls are shown.
    fn run_subagent<'a>(
        &'a mut self,
        id: &'a str,
        input: &'a Value,
        deadline: Instant,
        on_event: &'a mut (dyn FnMut(AgentEvent) + Send),
        cancel: &'a CancellationToken,
    ) -> futures_util::future::BoxFuture<'a, (String, bool)> {
        Box::pin(async move {
            let call = match crate::subagent::parse(input) {
                Ok(parsed) => parsed,
                Err(e) => return (e, true),
            };
            let agent = match call
                .agent
                .as_deref()
                .map(|name| (name, self.agents.get(name)))
            {
                None => None,
                Some((_, Some(agent))) => Some(agent.clone()),
                Some((name, None)) => {
                    let names = self.agents.names();
                    let why = if names.is_empty() {
                        "there are no named agents here; leave `agent` out".to_owned()
                    } else {
                        format!("there are: {}", names.join(", "))
                    };
                    return (format!("no agent {name:?}; {why}"), true);
                }
            };
            let (description, prompt) = (call.description, call.prompt);
            let mut template = self.template();
            let model = agent.as_ref().map(|a| a.model).unwrap_or_default();
            if let Some(role) = self.roles.for_agent(model) {
                template.use_model(role);
            }
            if let Some(tools) = agent.as_ref().and_then(|a| a.tools.as_deref()) {
                let missing = template.keep_tools(tools);
                if !missing.is_empty() {
                    on_event(AgentEvent::Notice {
                        message: format!(
                            "subagent ({description}): its file lists tools that aren't here: {}",
                            missing.join(", ")
                        ),
                    });
                }
            }
            let mut sub = match template.session(self.approver.clone()) {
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
            if let Some(agent) = &agent {
                sub.config
                    .system_prompt
                    .push_str(&crate::subagent::instructions(agent));
            }
            sub.usage = self.usage;
            sub.cost = self.cost;
            sub.tool_calls = self.tool_calls;
            sub.acted = self.acted;
            // The workspace lock goes along if this prompt holds it, and comes back with whatever the subagent
            // took: no other chat changes the workspace in the middle of a prompt.
            sub.edit_guard = self.edit_guard.take();
            let parent_context_tokens = self.last_context_tokens;
            // The meter shows this conversation, whatever window the subagent's model has.
            let parent_window = self.config.context_window;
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
                    speed,
                    ..
                } => on_event(AgentEvent::Usage {
                    usage,
                    cost_usd,
                    context_tokens: parent_context_tokens,
                    context_window: parent_window,
                    speed,
                }),
                // Its text, thinking and to-do list stay its own.
                _ => {}
            };
            // Not `run`, which would let go of the lock at the end.
            let result = sub
                .run_prompt(&prompt, Vec::new(), &mut forward, cancel)
                .await;
            self.edit_guard = sub.edit_guard.take();
            self.usage = sub.usage;
            self.cost = sub.cost;
            self.tool_calls = sub.tool_calls;
            self.acted = sub.acted;
            let checkpoints: Vec<String> = sub
                .marks
                .iter()
                .flat_map(|m| m.checkpoints.clone())
                .collect();
            if let Some(label) = self.marks.last().map(|m| m.text.clone()) {
                // Start a fresh parent checkpoint so any subsequent parent edits record *after*
                // the subagent's checkpoints in chronological order for rewind.
                let next = self.begin_checkpoint(&label).await;
                if let Some(mark) = self.marks.last_mut() {
                    mark.checkpoints.extend(checkpoints);
                    mark.checkpoints.extend(next);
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

    /// A `subagent` call with what every other call gets: a line in the audit log before and after, and its
    /// output within `cap`. (Its own tool calls go through the policy and the audit log one by one.)
    pub(super) async fn audited_subagent(
        &mut self,
        id: &str,
        input: &Value,
        deadline: Instant,
        cap: usize,
        on_event: &mut (dyn FnMut(AgentEvent) + Send),
        cancel: &CancellationToken,
    ) -> (String, bool) {
        let event_id = self.scoped_id(id);
        let name = crate::SUBAGENT_TOOL;
        if let Some(audit) = &self.audit {
            let event = AuditEvent::Decision {
                input: input.clone(),
                decision: "allow".into(),
                reason: "a subagent changes nothing itself; its calls are checked one by one"
                    .into(),
                approved: None,
                level: self.audited_level(),
            };
            if let Err(e) = record(audit, &event_id, name, event).await {
                return (
                    format!(
                        "not run: cannot write the audit log {}: {e}",
                        audit.path().display()
                    ),
                    true,
                );
            }
        }
        let started = Instant::now();
        let (output, is_error) = self
            .run_subagent(id, input, deadline, on_event, cancel)
            .await;
        let output = redact_and_cut(&self.redactor, output, cap, Keep::MostlyHead);
        if let Some(audit) = &self.audit {
            let event = AuditEvent::Result {
                ok: !is_error,
                duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                output_bytes: output.len(),
                error: is_error.then(|| smith_tools::error_head(&output)),
            };
            if let Err(e) = record(audit, &event_id, name, event).await {
                eprintln!(
                    "smith: cannot write the audit log {}: {e}",
                    audit.path().display()
                );
            }
        }
        (output, is_error)
    }
}
