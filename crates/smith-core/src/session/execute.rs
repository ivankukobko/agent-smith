//! Tool calls: each goes through [`Session::execute`], the one way to run anything (policy, approval, hooks,
//! sandboxed tool, audit log).

use super::*;

/// Whether calls of this kind can change the workspace (and so take the edit lock).
pub(super) fn changes_workspace(kind: ToolKind) -> bool {
    matches!(
        kind,
        ToolKind::Edit | ToolKind::Execute | ToolKind::External
    )
}

/// Room left under the result cap for what a paged tool adds after its page ("lines 1-140 of 2711; continue
/// with offset 141").
pub(super) const PAGE_FOOTER_BYTES: usize = 200;

impl Session {
    #[expect(
        clippy::too_many_arguments,
        reason = "dispatches a turn's tool calls while preserving sequential execution and rollback invariants"
    )]
    pub(super) async fn dispatch_tool_calls(
        &mut self,
        calls: Vec<(String, String, Value)>,
        limits: &Limits,
        bounds: CallBounds,
        stuck: &mut StuckDetector,
        text_verdict: Verdict,
        calls_this_prompt: &mut u64,
        on_event: &mut (dyn FnMut(AgentEvent) + Send),
        cancel: &CancellationToken,
    ) -> Option<StopReason> {
        let mut results = Vec::with_capacity(calls.len());
        self.instructions_given.clear();
        let todo_inputs: Vec<Option<Value>> = calls
            .iter()
            .map(|(_, name, input)| (name == smith_tools::TODO_TOOL).then(|| input.clone()))
            .collect();
        let mut state = CallState {
            stuck,
            text_verdict,
            stop_after: None,
        };
        for (id, name, input) in calls {
            let (output, is_error) = if let Some(reason) = &state.stop_after {
                (format!("not run: {reason}"), true)
            } else if self.tool_calls >= limits.max_tool_calls {
                state.stop_after = Some(StopReason::LimitReached {
                    limit: "max_tool_calls".into(),
                });
                (
                    "not run: the session's max_tool_calls limit was reached".to_owned(),
                    true,
                )
            } else {
                self.tool_calls += 1;
                *calls_this_prompt += 1;
                self.run_single_tool_call(
                    PendingCall {
                        id: &id,
                        name: &name,
                        input,
                        bounds,
                    },
                    &mut state,
                    on_event,
                    cancel,
                )
                .await
            };
            results.push(ContentBlock::ToolResult {
                tool_use_id: id,
                content: output,
                is_error,
            });
        }
        let round_done = self.end_round_on.as_ref().is_some_and(|end| {
            results.iter().zip(&todo_inputs).any(|(result, input)| {
                let (
                    Some(input),
                    ContentBlock::ToolResult {
                        is_error: false, ..
                    },
                ) = (input, result)
                else {
                    return false;
                };
                end.reached(input)
            })
        });
        // After all the results: providers want those first.
        results.append(&mut smith_util::lock(&self.result_images));
        // Every tool call gets a result, even when stopping, so the history stays valid for the next prompt.
        self.messages.push(Message {
            role: Role::User,
            content: results,
        });
        state
            .stop_after
            .or(round_done.then_some(StopReason::EndTurn))
    }

    pub(super) async fn run_single_tool_call(
        &mut self,
        call: PendingCall<'_>,
        state: &mut CallState<'_>,
        on_event: &mut (dyn FnMut(AgentEvent) + Send),
        cancel: &CancellationToken,
    ) -> (String, bool) {
        let PendingCall {
            id,
            name,
            input,
            bounds,
        } = call;
        let event_id = self.scoped_id(id);
        let summary = self.summarize(name, &input);
        let preview = match self.find_tool(name) {
            Some(tool) => tokio::select! {
                biased;
                () = cancel.cancelled() => None,
                p = tokio::time::timeout(
                    Duration::from_secs(5),
                    tool.preview(self.workspace.clone(), input.clone()),
                ) => p.ok().flatten(),
            },
            None => None,
        };
        let (preview, change) = match preview {
            Some(p) => (Some(p.diff), p.change),
            None => (None, None),
        };
        on_event(AgentEvent::ToolCall {
            id: event_id.clone(),
            name: name.to_owned(),
            input: input.clone(),
            title: summary.title.clone(),
            activity: summary.activity,
            locations: self.locations(&summary.paths),
            preview: preview.clone(),
            change,
        });
        let needs_lock = self
            .find_tool(name)
            .is_some_and(|tool| changes_workspace(tool.kind()));
        if needs_lock && self.edit_guard.is_none() {
            let lock = self.edit_lock.clone();
            self.edit_guard = match lock.clone().try_lock_owned() {
                Ok(guard) => Some(guard),
                Err(_) => {
                    on_event(AgentEvent::Notice {
                        message: "waiting for another chat to finish changing the workspace".into(),
                    });
                    // Cancelled while waiting: the call below sees it and stops.
                    tokio::select! {
                        biased;
                        () = cancel.cancelled() => None,
                        guard = lock.lock_owned() => Some(guard),
                    }
                }
            };
        }
        let subagent = if name == crate::SUBAGENT_TOOL && self.subagents {
            let done = self
                .audited_subagent(
                    id,
                    &input,
                    bounds.deadline,
                    bounds.output_cap,
                    on_event,
                    cancel,
                )
                .await;
            Some(done)
        } else {
            None
        };
        let executed = match subagent {
            Some(done) => Some(done),
            None => tokio::select! {
                biased;
                () = cancel.cancelled() => None,
                r = self.execute(
                    ToolCall {
                        id: &event_id,
                        name,
                        title: &summary.title,
                        input: input.clone(),
                        preview,
                    },
                    bounds,
                    on_event,
                    cancel,
                ) => Some(r),
            },
        };
        let executed = match executed {
            Some((output, false))
                if !self.hooks.after_edit.is_empty()
                    && self.find_tool(name).map(|t| t.kind()) == Some(ToolKind::Edit) =>
            {
                let notes = self
                    .after_edit_hooks(&summary.paths, on_event, cancel)
                    .await;
                Some((output + &notes, false))
            }
            other => other,
        };
        // Cancelled in a hook, a subagent or the call itself: what is done keeps its result, but the model's next
        // call isn't even announced.
        if cancel.is_cancelled() {
            state.stop_after = Some(StopReason::Cancelled);
        }
        // Every result, also a subagent's or an after-edit hook's, goes through the redactor.
        let executed =
            executed.map(|(output, is_error)| (self.redactor.redact_owned(output), is_error));
        // Before anything is appended to the output (a stuck notice), which would hide its exit status.
        if let Some((output, false)) = &executed
            && self
                .find_tool(name)
                .is_some_and(|t| t.kind() != ToolKind::Read)
            && (name != "shell" || check_passed(output))
        {
            self.acted += 1;
        }
        let Some((mut output, is_error)) = executed else {
            state.stop_after = Some(StopReason::Cancelled);
            let output = "cancelled by the user".to_owned();
            on_event(AgentEvent::ToolResult {
                id: event_id,
                name: name.to_owned(),
                is_error: true,
                output: output.clone(),
            });
            return (output, true);
        };
        let verdict = state
            .stuck
            .observe(name, &input)
            .or(state.stuck.observe_result(name, is_error, &output))
            .or(std::mem::replace(&mut state.text_verdict, Verdict::Ok));
        match verdict {
            Verdict::Ok => {}
            Verdict::Nudge(message) => {
                on_event(AgentEvent::Notice {
                    message: message.clone(),
                });
                output.push_str(&format!(
                    "\n\n[agent-smith: {message}. Doing it again will not change the result. Try a \
                     different approach, or answer with what you have.]"
                ));
            }
            Verdict::GiveUp(detail) => {
                state.stop_after = Some(StopReason::Stuck { detail });
            }
        }
        on_event(AgentEvent::ToolResult {
            id: event_id,
            name: name.to_owned(),
            is_error,
            output: smith_util::truncate_chars(&output, EVENT_OUTPUT_CHARS),
        });
        if name == smith_tools::TODO_TOOL
            && !is_error
            && let Ok(items) = smith_tools::parse_todos(&input)
        {
            on_event(AgentEvent::Todos { items });
        }
        // After the event: the user sees what the tool returned, and a line about the rest.
        if !is_error
            && self
                .find_tool(name)
                .is_some_and(|t| matches!(t.kind(), ToolKind::Read | ToolKind::Edit))
        {
            let more =
                crate::blocking(|| self.folder_instructions(&summary.paths, bounds.output_cap));
            for (path, text) in more {
                on_event(AgentEvent::Notice {
                    message: format!("following {}", Workspace::display(&path)),
                });
                output.push_str(&self.redactor.redact_owned(text));
            }
        }
        (output, is_error)
    }

    pub(super) fn summarize(&self, name: &str, input: &Value) -> smith_tools::CallSummary {
        if let Some(skill) = self.skill_tool(name) {
            return skill.summarize(input);
        }
        if let Some(spawn) = self.spawn_tool(name) {
            return spawn.summarize(input);
        }
        if name == crate::SUBAGENT_TOOL && self.subagents {
            let what = crate::subagent::parse(input);
            let title = match what {
                Ok(call) => match call.agent {
                    Some(agent) => format!("Subagent {agent}: {}", call.description),
                    None => format!("Subagent: {}", call.description),
                },
                Err(_) => "Subagent: ?".to_owned(),
            };
            return smith_tools::CallSummary::new(title, smith_tools::Activity::Other);
        }
        match self.find_tool(name) {
            Some(tool) => tool.summarize(input),
            None => smith_tools::CallSummary::new(name, smith_tools::Activity::Other),
        }
    }

    /// Absolute paths for a call's (model-given) paths; ones outside the workspace are left out.
    pub(super) fn locations(&self, paths: &[String]) -> Vec<std::path::PathBuf> {
        paths
            .iter()
            .filter_map(|p| self.workspace.relative(p).ok())
            .map(|rel| self.workspace.absolute(&rel))
            .collect()
    }

    /// Runs one tool call through policy, approval, before-command hooks, timeout and output truncation.
    pub(super) async fn execute(
        &self,
        call: ToolCall<'_>,
        bounds: CallBounds,
        on_event: &mut (dyn FnMut(AgentEvent) + Send),
        cancel: &CancellationToken,
    ) -> (String, bool) {
        let ToolCall {
            id,
            name,
            title,
            input,
            preview,
        } = call;
        if self.deferred.iter().any(|t| t.name() == name)
            && !crate::tool_search::is_loaded(&self.loaded, name)
        {
            return (
                format!("tool {name:?} is not loaded yet; load it with tool_search first"),
                true,
            );
        }
        let skill_tool = self.skill_tool(name);
        let spawn_tool = self.spawn_tool(name);
        let Some(tool) = self
            .find_tool(name)
            .or(skill_tool.as_ref())
            .or(spawn_tool.as_ref())
        else {
            let names: Vec<_> = self.tools.iter().map(|t| t.name()).collect();
            return (
                format!(
                    "unknown tool {name:?}; available tools: {}",
                    names.join(", ")
                ),
                true,
            );
        };
        // The single choke point: the tool describes the call, the policy decides on all of it.
        let action = match tool.action(&self.workspace, &input) {
            Ok(action) => action,
            Err(e) => {
                return (
                    smith_tools::with_args_example(e.to_string(), &tool.input_schema()),
                    true,
                );
            }
        };
        let verdict = self.policy.authorize(&action);
        let (approved, deny_feedback) = match verdict.decision {
            Decision::Allow | Decision::Deny => (None, None),
            Decision::Ask => {
                let request = ApprovalRequest {
                    id: id.to_owned(),
                    tool: name.to_owned(),
                    title: title.to_owned(),
                    input: input.clone(),
                    reason: verdict.reason.clone(),
                    scope: self.policy.approval_scope(name, &action),
                    preview,
                    unsandboxed: action.unsandboxed.is_some() && self.policy.sandboxed(),
                };
                match self.approver.decide(request).await {
                    crate::ApprovalOutcome::Allow => (Some(true), None),
                    crate::ApprovalOutcome::Deny(feedback) => (
                        Some(false),
                        feedback
                            .map(|f| f.trim().to_owned())
                            .filter(|f| !f.is_empty()),
                    ),
                }
            }
        };
        if let Some(audit) = &self.audit {
            let decision = match verdict.decision {
                Decision::Allow => "allow",
                Decision::Ask => "ask",
                Decision::Deny => "deny",
            };
            let event = AuditEvent::Decision {
                input: input.clone(),
                decision: decision.into(),
                reason: verdict.reason.clone(),
                approved,
                level: self.audited_level(),
            };
            if let Err(e) = record(audit, id, name, event).await {
                return (
                    format!(
                        "not run: cannot write the audit log {}: {e}",
                        audit.path().display()
                    ),
                    true,
                );
            }
        }
        match (verdict.decision, approved) {
            (Decision::Deny, _) => return (format!("denied by policy: {}", verdict.reason), true),
            (_, Some(false)) => {
                let message = match deny_feedback {
                    Some(feedback) => format!("not approved by user: {feedback}"),
                    None => format!("not approved ({})", verdict.reason),
                };
                return (message, true);
            }
            _ => {}
        }
        // Run `before_command` hooks only after policy and approval allow the command, so denied or
        // read-only commands can never trigger hook execution.
        if name == "shell"
            && !self.hooks.before_command.is_empty()
            && let Some(why) = self.before_command_hooks(&input, on_event, cancel).await
        {
            return (why, true);
        }
        let budget = bounds
            .timeout
            .min(bounds.deadline.saturating_duration_since(Instant::now()));
        let started = Instant::now();
        let (live_tx, mut live_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let sink: smith_tools::OutputSink = Arc::new(move |chunk: &str| {
            let _ = live_tx.send(chunk.to_owned());
        });
        let images = smith_tools::ImageSink::default();
        let call = smith_tools::OUTPUT_SINK.scope(sink, tool.call(self.workspace.clone(), input));
        let call = smith_tools::IMAGE_SINK.scope(images.clone(), call);
        let call = tokio::time::timeout(budget, smith_tools::CALL_ID.scope(id.to_owned(), call));
        // Redacted here, not in the reader: a secret can straddle two chunks.
        let mut live = smith_tools::StreamRedactor::new((*self.redactor).clone());
        let ran = smith_tools::drive_live(call, &mut live_rx, |raw| {
            let text = live.push(&raw);
            if !text.is_empty() {
                on_event(AgentEvent::ToolOutputDelta {
                    id: id.to_owned(),
                    text,
                });
            }
        })
        .await;
        let rest = live.finish();
        if !rest.is_empty() {
            on_event(AgentEvent::ToolOutputDelta {
                id: id.to_owned(),
                text: rest,
            });
        }
        let (output, is_error) = match ran {
            Err(_) => (
                format!("timed out after {:.1}s", budget.as_secs_f64()),
                true,
            ),
            Ok(Ok(output)) => {
                let keep = if tool.kind() == ToolKind::Execute {
                    Keep::MostlyTail
                } else {
                    Keep::MostlyHead
                };
                let mut output = redact_and_cut(&self.redactor, output, bounds.output_cap, keep);
                let images = std::mem::take(&mut *smith_util::lock(&images));
                let mut images = self.take_images(images, &mut output);
                smith_util::lock(&self.result_images).append(&mut images);
                (output, false)
            }
            Ok(Err(e)) => (
                smith_tools::with_args_example(e.to_string(), &tool.input_schema()),
                true,
            ),
        };
        let output = self.redactor.redact_owned(output);
        if let Some(audit) = &self.audit {
            let event = AuditEvent::Result {
                ok: !is_error,
                duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                output_bytes: output.len(),
                error: is_error.then(|| smith_tools::error_head(&output)),
            };
            // The call has already happened; a lost result line is reported but doesn't change the outcome.
            if let Err(e) = record(audit, id, name, event).await {
                eprintln!(
                    "smith: cannot write the audit log {}: {e}",
                    audit.path().display()
                );
            }
        }
        (output, is_error)
    }
}

pub(super) struct PendingCall<'a> {
    id: &'a str,
    name: &'a str,
    input: Value,
    bounds: CallBounds,
}

pub(super) struct CallState<'a> {
    stuck: &'a mut StuckDetector,
    text_verdict: Verdict,
    stop_after: Option<StopReason>,
}

pub(super) struct ToolCall<'a> {
    id: &'a str,
    name: &'a str,
    title: &'a str,
    input: Value,
    preview: Option<String>,
}

/// How long one tool call may run and how much of its output is kept.
#[derive(Debug, Clone, Copy)]
pub(super) struct CallBounds {
    /// The prompt's deadline (`max_duration_secs`).
    pub(super) deadline: Instant,
    /// `tool_timeout_secs`.
    pub(super) timeout: Duration,
    pub(super) output_cap: usize,
}

/// Writes `event` to the audit log, away from the runtime's worker threads.
pub(super) async fn record(
    audit: &Arc<AuditLog>,
    id: &str,
    name: &str,
    event: AuditEvent,
) -> std::io::Result<()> {
    let (audit, id, name) = (Arc::clone(audit), id.to_owned(), name.to_owned());
    tokio::task::spawn_blocking(move || audit.record(&id, &name, event))
        .await
        .unwrap_or_else(|e| Err(std::io::Error::other(e)))
}
