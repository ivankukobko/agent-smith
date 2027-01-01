//! Conversation compaction and context-window fitting for [`Session`].

use futures_util::StreamExt;
use smith_config::Limits;
use smith_providers::{ChatRequest, ContentBlock, Message, Role, StreamEvent, ToolDef, Usage};
use tokio_util::sync::CancellationToken;

use super::{Session, strip_thinking};

/// When packing, the share of the input budget kept as the latest turns, and the most the notes may take, in
/// percent. Together well under `compaction.at_percent`, so packing again waits for a good stretch of new work.
const KEPT_PERCENT: u64 = 30;
const NOTES_PERCENT: u64 = 15;
/// The most a fresh step's notes may take, in percent of the input budget, or in bytes when the window is
/// unknown. More than a pack's: nothing else from before is sent.
const STEP_NOTES_PERCENT: u64 = 25;
const STEP_NOTES_BYTES: usize = 8000;
use crate::context::{ContextBudget, request_bytes};
use crate::{AgentEvent, CoreError, StopReason};

impl Session {
    /// Sends the model's summary of the conversation in place of it from now on, to free the context window;
    /// `focus` says what to keep especially. The to-do list stays. The conversation itself is kept, so earlier
    /// prompts can still be rewound to (the whole conversation is then sent again). On failure or cancellation
    /// nothing changes.
    pub async fn compact(
        &mut self,
        focus: &str,
        on_event: &mut (dyn FnMut(AgentEvent) + Send),
        cancel: &CancellationToken,
    ) -> Result<crate::Compacted, CoreError> {
        self.compact_now(focus, false, on_event, cancel).await
    }

    pub(super) async fn compact_now(
        &mut self,
        focus: &str,
        automatic: bool,
        on_event: &mut (dyn FnMut(AgentEvent) + Send),
        cancel: &CancellationToken,
    ) -> Result<crate::Compacted, CoreError> {
        if self.messages.is_empty() {
            return Err(CoreError::Compact("there's nothing to compact yet".into()));
        }
        let tools = self.tool_defs();
        let system = self.config.system_prompt.clone();
        let tokens =
            |s: &Self, bytes: usize| s.budget.as_ref().map_or(bytes as u64, |b| b.tokens(bytes));
        // What the model knows now, an earlier summary included.
        let sent = self.sent_messages();
        let role = self.roles.compact.clone();
        let before_tokens = tokens(self, request_bytes(&system, &tools, &sent));
        // The conversation goes as a transcript in one message, with the instructions as the system prompt:
        // small models otherwise tend to summarize the instructions (the last message) instead.
        let mut transcript = crate::compact::transcript(&sent);
        let request_text = |t: &str| crate::compact::request_text(t, focus);
        let system = crate::compact::COMPACT_SYSTEM.to_owned();
        let mut bytes = system.len() + request_text(&transcript).len();
        // The summary has to fit the window of the model that writes it.
        let budget = match &role {
            Some(role) => role
                .window()
                .await
                .map(|w| ContextBudget::new(w, role.config.max_output_tokens)),
            None => self.budget.clone(),
        };
        if let Some(budget) = &budget {
            let available = budget.input_budget();
            // Leave out the start until it fits; the latest part matters most for going on.
            while budget.tokens(bytes) > available {
                let keep = transcript.len() * 4 / 5;
                if keep < 1000 {
                    return Err(CoreError::Compact(
                        "the context window is too small to summarize the conversation; start a new chat \
                         with /new"
                            .into(),
                    ));
                }
                transcript = crate::compact::latest_part(&transcript, keep);
                bytes = system.len() + request_text(&transcript).len();
            }
        }
        let (provider, writer) = match &role {
            Some(role) => (&role.provider, &role.config),
            None => (&self.provider, &self.config),
        };
        let price = writer.price;
        let request = ChatRequest {
            model: writer.model.clone(),
            system,
            messages: vec![Message::user_text(request_text(&transcript))],
            tools: Vec::new(),
            max_output_tokens: writer.max_output_tokens,
            effort: writer.effort,
        };
        let mut stream = provider.stream(request);
        let mut summary = String::new();
        let mut usage = Usage::default();
        loop {
            let next = tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    // Whatever the provider reported so far was still billed, and the limits must see it.
                    self.add_usage_at(usage, price);
                    return Err(CoreError::Compact("cancelled; the conversation is unchanged".into()));
                }
                next = stream.next() => next,
            };
            match next {
                None => break,
                Some(Err(e)) => {
                    self.add_usage_at(usage, price);
                    return Err(e.into());
                }
                Some(Ok(StreamEvent::TextDelta(delta))) => summary.push_str(&delta),
                Some(Ok(StreamEvent::Usage(u))) => usage.add(u),
                Some(Ok(_)) => {}
            }
        }
        drop(stream);
        // What another model counts says nothing about this one's tokens.
        if role.is_none()
            && let Some(budget) = &mut self.budget
        {
            budget.observe(bytes, usage.input_tokens);
        }
        self.add_usage_at(usage, price);
        let summary = summary.trim().to_owned();
        if summary.is_empty() {
            return Err(CoreError::Compact(
                "the model returned no summary; the conversation is unchanged".into(),
            ));
        }

        let mut compacted = vec![Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: format!("{}\n\n{summary}", crate::compact::SUMMARY_HEADER),
            }],
        }];
        // The to-do list lives in the model's latest `todo_write` call: keep that call and its result.
        let latest_todos = self
            .messages
            .iter()
            .flat_map(|m| &m.content)
            .filter_map(|block| match block {
                ContentBlock::ToolUse { id, name, .. } if name == smith_tools::TODO_TOOL => {
                    Some((id.clone(), block.clone()))
                }
                _ => None,
            })
            .next_back();
        if let Some((id, call)) = latest_todos {
            let result = self
                .messages
                .iter()
                .flat_map(|m| &m.content)
                .find(|b| matches!(b, ContentBlock::ToolResult { tool_use_id, .. } if *tool_use_id == id))
                .cloned()
                .unwrap_or(ContentBlock::ToolResult {
                    tool_use_id: id,
                    content: "ok".into(),
                    is_error: false,
                });
            compacted.push(Message {
                role: Role::Assistant,
                content: vec![call],
            });
            compacted.push(Message {
                role: Role::User,
                content: vec![result],
            });
        }
        let after_tokens = tokens(
            self,
            request_bytes(&self.config.system_prompt, &tools, &compacted),
        );
        self.view = Some(crate::ContextView::new(compacted, &self.messages));
        self.last_context_tokens = after_tokens;
        on_event(AgentEvent::Usage {
            usage: self.usage,
            cost_usd: self.cost_usd(),
            context_tokens: after_tokens,
            context_window: self.config.context_window,
            speed: None,
        });
        Ok(crate::Compacted {
            summary,
            before_tokens,
            after_tokens,
            automatic,
        })
    }

    /// Packs the turns before the latest ones into notes (see [`crate::compact::pack`]) and sends those in their
    /// place from now on: no model call, so it takes no time. The latest turns are kept as they are, up to about
    /// a third of the window. Returns whether it packed anything: not when the latest turns already fill that
    /// much, or packing wouldn't make the request smaller.
    pub(super) fn pack_now(&mut self, on_event: &mut (dyn FnMut(AgentEvent) + Send)) -> bool {
        let Some(budget) = &self.budget else {
            return false;
        };
        let tools = self.tool_defs();
        let system = &self.config.system_prompt;
        let input = budget.input_budget();
        let kept_bytes = budget.bytes_for(input * KEPT_PERCENT / 100);
        let notes_bytes = budget.bytes_for(input * NOTES_PERCENT / 100);
        // The latest turns are kept from the conversation itself, as they happened: trimming may have shortened
        // them in what was sent, and packing changes how the request starts anyway. They start with the model's
        // turn, after the notes (a user message); anything left too big is trimmed as usual.
        let mut start = None;
        let mut bytes = 0;
        for i in (1..self.messages.len()).rev() {
            bytes += crate::context::request_bytes("", &[], &self.messages[i..=i]);
            if self.messages[i].role == Role::Assistant {
                if bytes > kept_bytes && start.is_some() {
                    break;
                }
                start = Some(i);
            }
        }
        let Some(start) = start else {
            return false;
        };
        let notes = crate::compact::pack(&self.messages[..start], self.goal_todos(), notes_bytes);
        let mut sent = vec![Message::user_text(format!(
            "{}\n\n{notes}",
            crate::compact::PACK_HEADER
        ))];
        sent.extend_from_slice(&self.messages[start..]);
        // Earlier messages changed, which invalidates the reasoning that came after them.
        strip_thinking(&mut sent);
        let before = budget.tokens(request_bytes(system, &tools, &self.sent_messages()));
        let after = budget.tokens(request_bytes(system, &tools, &sent));
        if after >= before {
            return false;
        }
        self.view = Some(crate::ContextView::new(sent, &self.messages));
        self.last_context_tokens = after;
        on_event(AgentEvent::Notice {
            message: format!(
                "packed {start} earlier message(s) into notes to fit the context window (~{before} → ~{after} \
                 tokens)"
            ),
        });
        true
    }

    /// Starts a fresh context for a goal's next step: from now on the model is sent notes on the whole
    /// conversation so far (see [`crate::compact::pack`]) in its place, then what comes next. The conversation
    /// itself is kept.
    pub(super) fn start_fresh_context(&mut self, on_event: &mut (dyn FnMut(AgentEvent) + Send)) {
        if self.messages.is_empty() {
            return;
        }
        let notes_bytes = self.budget.as_ref().map_or(STEP_NOTES_BYTES, |b| {
            b.bytes_for(b.input_budget() * STEP_NOTES_PERCENT / 100)
        });
        let notes = crate::compact::pack(&self.messages, self.goal_todos(), notes_bytes);
        let sent = vec![Message::user_text(format!(
            "{}\n\n{notes}",
            crate::compact::STEP_HEADER
        ))];
        self.view = Some(crate::ContextView::new(sent, &self.messages));
        on_event(AgentEvent::Notice {
            message: "starting the next to-do item in a fresh context".into(),
        });
    }

    /// Packs when what is sent fills `auto_compact_at` percent of the window. Packing is quick, so this runs
    /// before every request, where a summary waits for the next prompt.
    pub(super) fn pack_if_full(
        &mut self,
        tools: &[ToolDef],
        on_event: &mut (dyn FnMut(AgentEvent) + Send),
    ) {
        let (true, Some(at), Some(budget)) =
            (self.config.pack, self.config.auto_compact_at, &self.budget)
        else {
            return;
        };
        let used = budget.tokens(request_bytes(
            &self.config.system_prompt,
            tools,
            &self.sent_messages(),
        ));
        if used * 100 >= budget.input_budget() * u64::from(at) {
            self.pack_now(on_event);
        }
    }

    /// Compacts before a prompt when the conversation, with `prompt`, fills `auto_compact_at` percent of the
    /// window. Failing is only reported: old tool output gets elided instead. With packing, nothing happens here:
    /// [`Session::pack_if_full`] checks before each request.
    pub(super) async fn compact_if_full(
        &mut self,
        prompt: &str,
        on_event: &mut (dyn FnMut(AgentEvent) + Send),
        cancel: &CancellationToken,
    ) {
        let (false, Some(at), Some(budget)) =
            (self.config.pack, self.config.auto_compact_at, &self.budget)
        else {
            return;
        };
        if self.messages.is_empty() {
            return;
        }
        let bytes = request_bytes(
            &self.config.system_prompt,
            &self.tool_defs(),
            &self.sent_messages(),
        ) + prompt.len();
        let used = budget.tokens(bytes);
        let available = budget.input_budget().max(1);
        if used * 100 < available * u64::from(at) {
            return;
        }
        on_event(AgentEvent::Notice {
            message: format!(
                "the conversation fills ~{}% of the context window; compacting it first…",
                used * 100 / available
            ),
        });
        let message = match self.compact_now("", true, on_event, cancel).await {
            Ok(done) => format!(
                "compacted the conversation: ~{} → ~{} tokens",
                done.before_tokens, done.after_tokens
            ),
            Err(e) => format!("couldn't compact the conversation ({e}); going on without"),
        };
        on_event(AgentEvent::Notice { message });
    }

    /// The messages for the next request, fitted to the context window, and the request's estimated size in
    /// bytes; or the stop reason when it can't fit. Trimming changes the view (see [`crate::ContextView`]), never
    /// the conversation, and only when the request no longer fits, so the start of each request stays the same
    /// from one trim to the next and a local server can reuse what it computed for it.
    pub(super) fn fit_context(
        &mut self,
        tools: &[ToolDef],
        on_event: &mut (dyn FnMut(AgentEvent) + Send),
    ) -> Result<(Vec<Message>, usize), StopReason> {
        let mut sent = self.sent_messages();
        let bytes = request_bytes(&self.config.system_prompt, tools, &sent);
        let Some(budget) = &self.budget else {
            return Ok((sent, bytes));
        };
        let available = budget.input_budget();
        let before = budget.tokens(bytes);
        if before <= available {
            return Ok((sent, bytes));
        }
        let (trimmed, mut bytes) = budget.make_room(&mut sent, bytes);
        let mut after = budget.tokens(bytes);
        if trimmed != crate::context::Trimmed::default() {
            // Earlier messages changed, which invalidates the reasoning that came after them.
            strip_thinking(&mut sent);
            // The size of what is really sent: it calibrates the estimate against the server's token count.
            bytes = request_bytes(&self.config.system_prompt, tools, &sent);
            after = budget.tokens(bytes);
            self.view = Some(crate::ContextView::new(sent.clone(), &self.messages));
            let mut what = Vec::new();
            if trimmed.images > 0 {
                what.push(format!("removed {} old image(s)", trimmed.images));
            }
            if trimmed.results > 0 {
                what.push(format!("elided {} old tool result(s)", trimmed.results));
            }
            if trimmed.inputs > 0 {
                what.push(format!("elided {} old tool input(s)", trimmed.inputs));
            }
            if trimmed.texts > 0 {
                what.push(format!("shortened {} old message(s)", trimmed.texts));
            }
            if trimmed.reasoning > 0 {
                what.push(format!(
                    "dropped the reasoning of {} old message(s)",
                    trimmed.reasoning
                ));
            }
            on_event(AgentEvent::Notice {
                message: format!(
                    "{} to fit the context window (~{before} → ~{after} of {available} input tokens)",
                    what.join(" and ")
                ),
            });
        }
        if after <= available {
            return Ok((sent, bytes));
        }
        Err(StopReason::LimitReached {
            limit: "context_window".into(),
        })
    }

    /// Tells the user that the conversation doesn't fit, once nothing more can be done about it.
    pub(super) fn report_overflow(&self, on_event: &mut (dyn FnMut(AgentEvent) + Send)) {
        let Some(budget) = &self.budget else {
            return;
        };
        let tools = self.tool_defs();
        let used = budget.tokens(request_bytes(
            &self.config.system_prompt,
            &tools,
            &self.sent_messages(),
        ));
        on_event(AgentEvent::Notice {
            message: format!(
                "the conversation no longer fits the model's context window (~{used} tokens, {} available of {}); \
                 start a new session, or ask for less at once",
                budget.input_budget(),
                budget.window()
            ),
        });
    }

    /// Largest tool result to keep when a turn made `calls` calls.
    pub(super) fn result_cap(&self, calls: usize, limits: &Limits) -> usize {
        let configured = usize::try_from(limits.max_tool_output_bytes).unwrap_or(usize::MAX);
        self.budget
            .as_ref()
            .map_or(configured, |b| configured.min(b.result_cap(calls)))
    }
}
