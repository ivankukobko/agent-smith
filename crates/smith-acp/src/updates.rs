//! smith's events as the updates an ACP client shows.

use super::*;

/// Sends a loaded conversation to the client as it would have streamed: prompts, the model's reasoning,
/// answers, tool calls and their results (without diffs: what the files were then isn't kept).
pub(super) fn replay(session: &Session, updates: &Updates<'_>) {
    use smith_providers::{ContentBlock, Role};
    for message in session.messages() {
        for block in &message.content {
            let update = match (&message.role, block) {
                (Role::User, ContentBlock::Text { text }) => acp::SessionUpdate::UserMessageChunk(
                    acp::ContentChunk::new(text_block(text.clone())),
                ),
                (Role::User, ContentBlock::Image { media_type, data }) => {
                    acp::SessionUpdate::UserMessageChunk(acp::ContentChunk::new(
                        acp::ContentBlock::Image(acp::ImageContent::new(
                            data.clone(),
                            media_type.clone(),
                        )),
                    ))
                }
                (_, ContentBlock::Text { text }) => acp::SessionUpdate::AgentMessageChunk(
                    acp::ContentChunk::new(text_block(text.clone())),
                ),
                (_, ContentBlock::Thinking { thinking, .. }) if !thinking.trim().is_empty() => {
                    acp::SessionUpdate::AgentThoughtChunk(acp::ContentChunk::new(text_block(
                        thinking.clone(),
                    )))
                }
                (_, ContentBlock::Reasoning { item }) => {
                    // Its readable part: a summary, or a local model's plain reasoning.
                    let text: Vec<&str> = ["summary", "content"]
                        .iter()
                        .flat_map(|k| item[*k].as_array().into_iter().flatten())
                        .filter_map(|part| part["text"].as_str())
                        .collect();
                    let text = text.join("\n");
                    if text.trim().is_empty() {
                        continue;
                    }
                    acp::SessionUpdate::AgentThoughtChunk(acp::ContentChunk::new(text_block(text)))
                }
                (_, ContentBlock::ChatFields(fields)) => {
                    let text = fields.readable();
                    if text.trim().is_empty() {
                        continue;
                    }
                    acp::SessionUpdate::AgentThoughtChunk(acp::ContentChunk::new(text_block(text)))
                }
                (_, ContentBlock::ToolUse { id, name, input }) => {
                    let (title, activity, locations) = session.describe_call(name, input);
                    acp::SessionUpdate::ToolCall(
                        acp::ToolCall::new(id.clone(), title)
                            .kind(tool_kind(activity))
                            .status(acp::ToolCallStatus::Completed)
                            .raw_input(input.clone())
                            .locations(
                                locations
                                    .into_iter()
                                    .map(acp::ToolCallLocation::new)
                                    .collect(),
                            ),
                    )
                }
                (
                    _,
                    ContentBlock::ToolResult {
                        tool_use_id,
                        content,
                        is_error,
                    },
                ) => acp::SessionUpdate::ToolCallUpdate(acp::ToolCallUpdate::new(
                    tool_use_id.clone(),
                    acp::ToolCallUpdateFields::new()
                        .status(if *is_error {
                            acp::ToolCallStatus::Failed
                        } else {
                            acp::ToolCallStatus::Completed
                        })
                        .content(vec![acp::ToolCallContent::Content(acp::Content::new(
                            text_block(fenced(content)),
                        ))]),
                )),
                _ => continue,
            };
            updates.send(update);
        }
    }
}

/// Unix seconds as an ISO 8601 UTC timestamp, `2026-12-11T17:30:00Z`.
pub(super) fn iso8601(secs: u64) -> String {
    // Days to a civil date (Howard Hinnant's algorithm), proleptic Gregorian.
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

pub(super) fn stop_reason(stop: &StopReason) -> acp::StopReason {
    match stop {
        StopReason::EndTurn | StopReason::Stuck { .. } => acp::StopReason::EndTurn,
        StopReason::Cancelled => acp::StopReason::Cancelled,
        StopReason::LimitReached { limit } => match limit.as_str() {
            "max_turns" | "max_tool_calls" => acp::StopReason::MaxTurnRequests,
            "max_tokens" => acp::StopReason::MaxTokens,
            // Time and cost limits have no ACP equivalent; the stop message explains them.
            _ => acp::StopReason::EndTurn,
        },
    }
}

/// Sends `session/update` notifications for one session.
pub(super) struct Updates<'a> {
    pub(super) cx: &'a ConnectionTo<Client>,
    pub(super) session_id: &'a acp::SessionId,
    pub(super) notices: bool,
    pub(super) terminals: Option<&'a Terminals>,
    pub(super) diffs: Option<&'a Diffs>,
}

impl<'a> Updates<'a> {
    /// For updates outside a prompt: no terminals or diffs to show.
    pub(super) fn bare(
        cx: &'a ConnectionTo<Client>,
        session_id: &'a acp::SessionId,
        notices: bool,
    ) -> Self {
        Self {
            cx,
            session_id,
            notices,
            terminals: None,
            diffs: None,
        }
    }

    pub(super) fn send(&self, update: acp::SessionUpdate) {
        let notification = acp::SessionNotification::new(self.session_id.clone(), update);
        if let Err(e) = self.cx.send_notification(notification) {
            eprintln!("smith acp: cannot send session update: {e}");
        }
    }

    pub(super) fn event(&self, event: AgentEvent) {
        let update = match event {
            AgentEvent::TextDelta { text } => {
                acp::SessionUpdate::AgentMessageChunk(acp::ContentChunk::new(text_block(text)))
            }
            AgentEvent::ReasoningDelta { text } => {
                acp::SessionUpdate::AgentThoughtChunk(acp::ContentChunk::new(text_block(text)))
            }
            AgentEvent::ToolCall {
                id,
                input,
                title,
                activity,
                locations,
                preview,
                change,
                ..
            } => {
                let diff = change.map(|c| acp::Diff::new(c.path, c.new).old_text(c.old));
                let mut call = acp::ToolCall::new(id.clone(), title)
                    .kind(tool_kind(activity))
                    .status(acp::ToolCallStatus::InProgress)
                    .raw_input(input)
                    .locations(
                        locations
                            .into_iter()
                            .map(acp::ToolCallLocation::new)
                            .collect(),
                    );
                if let Some(diff) = diff {
                    // Editors draw the diff from the whole file before and after.
                    if let Some(diffs) = self.diffs {
                        lock(diffs).insert(id, diff.clone());
                    }
                    call = call.content(vec![acp::ToolCallContent::Diff(diff)]);
                } else if let Some(preview) = preview {
                    call = call.content(vec![acp::ToolCallContent::Content(acp::Content::new(
                        text_block(fenced(&preview)),
                    ))]);
                }
                acp::SessionUpdate::ToolCall(call)
            }
            AgentEvent::ToolResult {
                id,
                is_error,
                output,
                ..
            } => {
                let status = if is_error {
                    acp::ToolCallStatus::Failed
                } else {
                    acp::ToolCallStatus::Completed
                };
                // A command that ran in a client terminal keeps showing it; the client already has the output.
                let terminal = self.terminals.and_then(|t| lock(t).remove(&id));
                // The result's content replaces the call's, so a made edit shows its diff again; a failed
                // one shows only why.
                let diff = self
                    .diffs
                    .and_then(|d| lock(d).remove(&id))
                    .filter(|_| !is_error);
                let mut content: Vec<_> =
                    diff.map(acp::ToolCallContent::Diff).into_iter().collect();
                content.push(match terminal {
                    Some(terminal_id) => {
                        acp::ToolCallContent::Terminal(acp::Terminal::new(terminal_id))
                    }
                    None => acp::ToolCallContent::Content(acp::Content::new(text_block(fenced(
                        &output,
                    )))),
                });
                acp::SessionUpdate::ToolCallUpdate(acp::ToolCallUpdate::new(
                    id,
                    acp::ToolCallUpdateFields::new()
                        .status(status)
                        .content(content),
                ))
            }
            AgentEvent::Notice { message } => return self.notice(&message),
            AgentEvent::Todos { items } => acp::SessionUpdate::Plan(acp::Plan::new(
                items
                    .into_iter()
                    .map(|t| {
                        let status = match t.status {
                            smith_core::TodoStatus::Pending => acp::PlanEntryStatus::Pending,
                            smith_core::TodoStatus::InProgress => acp::PlanEntryStatus::InProgress,
                            smith_core::TodoStatus::Completed => acp::PlanEntryStatus::Completed,
                        };
                        acp::PlanEntry::new(t.content, acp::PlanEntryPriority::Medium, status)
                    })
                    .collect(),
            )),
            AgentEvent::Goal {
                round,
                max_rounds,
                state,
                ..
            } => {
                use smith_core::GoalState;
                match state {
                    GoalState::Working | GoalState::Checking => {}
                    GoalState::NotYet { why } => self.notice(&format!(
                        "goal not met after round {round} of {max_rounds} ({why}); going on"
                    )),
                    GoalState::Met => self.notice(&format!("goal met in {round} round(s)")),
                    GoalState::Blocked { why } => {
                        self.stop_message(&format!(
                            "The agent can't meet the goal without you: {why}"
                        ));
                    }
                    GoalState::Stopped { why } => {
                        self.stop_message(&format!("Goal stopped: {why}."));
                    }
                }
                return;
            }
            // How full the context is, for the editor's meter: only when the window is known and the server
            // reported the tokens.
            AgentEvent::Usage {
                cost_usd,
                context_tokens,
                context_window: Some(window),
                ..
            } if context_tokens > 0 => acp::SessionUpdate::UsageUpdate(
                acp::UsageUpdate::new(context_tokens, window)
                    .cost(cost_usd.map(|usd| acp::Cost::new(usd, "USD"))),
            ),
            AgentEvent::TurnStarted { .. }
            | AgentEvent::Usage { .. }
            | AgentEvent::ToolOutputDelta { .. } => return,
        };
        self.send(update);
    }

    /// Something the user should know that isn't part of the answer.
    pub(super) fn notice(&self, message: &str) {
        if self.notices {
            self.send(acp::SessionUpdate::Notice(acp::Notice::new(
                acp::NoticeSeverity::Info,
                message,
            )));
        } else {
            self.send(acp::SessionUpdate::AgentThoughtChunk(
                acp::ContentChunk::new(text_block(format!("[agent-smith] {message}\n"))),
            ));
        }
    }

    /// Why a prompt stopped early. Visible even in clients without notices: it goes into the answer.
    pub(super) fn stop_message(&self, message: &str) {
        if self.notices {
            self.send(acp::SessionUpdate::Notice(acp::Notice::new(
                acp::NoticeSeverity::Warning,
                message,
            )));
        } else {
            self.send(acp::SessionUpdate::AgentMessageChunk(
                acp::ContentChunk::new(text_block(format!("\n\n> agent-smith: {message}\n"))),
            ));
        }
    }
}

pub(super) fn text_block(text: impl Into<String>) -> acp::ContentBlock {
    acp::ContentBlock::Text(acp::TextContent::new(text))
}

pub(super) fn tool_kind(activity: Activity) -> acp::ToolKind {
    match activity {
        Activity::Read => acp::ToolKind::Read,
        Activity::Search => acp::ToolKind::Search,
        Activity::Edit => acp::ToolKind::Edit,
        Activity::Delete => acp::ToolKind::Delete,
        Activity::Move => acp::ToolKind::Move,
        Activity::Execute => acp::ToolKind::Execute,
        Activity::Fetch => acp::ToolKind::Fetch,
        Activity::Other => acp::ToolKind::Other,
    }
}

/// Tool output inside a Markdown code fence longer than any backtick run in it, so clients that render
/// Markdown show it verbatim.
pub(super) fn fenced(output: &str) -> String {
    let longest = output.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}\n{output}\n{fence}")
}
