//! Multi-round goal loop and user-configured check/hook command execution for [`Session`].

use std::time::Duration;

use smith_tools::AuditEvent;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::{EVENT_OUTPUT_CHARS, Keep, RoundEnd, Session, redact_and_cut};
use crate::goal::{Claim, Goal, GoalOutcome, GoalReport, GoalState, check_passed, claim, tail};
use crate::{AgentEvent, CoreError, StopReason, TurnReport};

impl Session {
    /// Works towards `goal` over as many prompts ("rounds") as it takes (see [`crate::Goal`]). After each
    /// round the goal is checked: the `--until` command must pass, no to-do item may be left open, and without
    /// a command the model must say it's done. If it isn't met, the next round's prompt says why. It stops
    /// when the goal is met, the model says it's blocked, a round stops early (cancel, a limit, stuck),
    /// [`crate::STALL_ROUNDS`] rounds pass without progress, or after `max_goal_rounds`.
    pub async fn run_goal(
        &mut self,
        goal: &Goal,
        on_event: &mut (dyn FnMut(AgentEvent) + Send),
        cancel: &CancellationToken,
    ) -> Result<GoalReport, CoreError> {
        self.goal_list = None;
        let done = self.goal_rounds(goal, on_event, cancel).await;
        self.goal_list = None;
        done
    }

    async fn goal_rounds(
        &mut self,
        goal: &Goal,
        on_event: &mut (dyn FnMut(AgentEvent) + Send),
        cancel: &CancellationToken,
    ) -> Result<GoalReport, CoreError> {
        if goal.check.is_some() && self.find_tool("shell").is_none() {
            return Err(CoreError::Goal(
                "--until needs the shell tool, which this session doesn't have".into(),
            ));
        }
        let max_rounds = self.config.limits.max_goal_rounds.max(1);
        let steps = self.config.fresh_steps;
        let mut prompt = if steps {
            goal.first_step_prompt()
        } else {
            goal.first_prompt()
        };
        // With fresh steps, a step round that changes something doesn't count against `max_goal_rounds`, up to
        // one per to-do item: a goal of six items takes about seven rounds. Rounds without progress still end it.
        let mut free_rounds = 0;
        // The items given to step rounds so far: small models often don't mark an item done, so each round gets
        // the next item it hasn't had, and only then do open ones come round again.
        let mut given: Vec<String> = Vec::new();
        // The item the current step round is for; `None` in the planning round.
        let mut current_item: Option<String> = None;
        let mut last_todos = self.todos();
        let mut last_check: Option<String> = None;
        let mut stalled = 0;
        let mut round = 0;
        loop {
            round += 1;
            let limit = max_rounds + free_rounds;
            let update = |state| AgentEvent::Goal {
                goal: goal.text.clone(),
                round,
                max_rounds: limit,
                state,
            };
            on_event(update(GoalState::Working));
            self.label_next_prompt(&if round == 1 {
                goal.command()
            } else {
                format!("(goal, round {round}) {}", goal.text)
            });
            let acted_before = self.acted;
            // The first round only plans, and a step ends when its item is marked done: small models told to
            // stop there go on through every item, in one ever longer context.
            self.end_round_on = match (&current_item, steps) {
                (_, false) => None,
                (None, true) => Some(RoundEnd::ListWritten),
                (Some(item), true) => Some(RoundEnd::ItemDone {
                    item: item.clone(),
                    others: self
                        .todos()
                        .into_iter()
                        .filter(|t| {
                            t.status != smith_tools::TodoStatus::Completed
                                && !crate::goal::same_item(&t.content, item)
                        })
                        .map(|t| t.content)
                        .collect(),
                }),
            };
            let report = self.run(&prompt, on_event, cancel).await;
            self.end_round_on = None;
            let mut report = report?;
            let mut progressed = self.acted > acted_before;
            let stop = |report: TurnReport, outcome: GoalOutcome, why: String| {
                (
                    update(match &outcome {
                        GoalOutcome::Met => GoalState::Met,
                        GoalOutcome::Blocked(why) => GoalState::Blocked { why: why.clone() },
                        GoalOutcome::Stopped(_) => GoalState::Stopped { why },
                    }),
                    GoalReport {
                        outcome,
                        rounds: round,
                        last: report,
                    },
                )
            };
            // The round stopped early (cancel, a limit, stuck): frontends report that from `last.stop`.
            if report.stop != StopReason::EndTurn {
                let (_, done) = stop(
                    report.clone(),
                    GoalOutcome::Stopped(report.stop),
                    String::new(),
                );
                return Ok(done);
            }
            let claimed = claim(&report.text);
            if let Claim::Blocked(why) = claimed {
                let (event, done) = stop(report, GoalOutcome::Blocked(why), String::new());
                on_event(event);
                return Ok(done);
            }
            let mut reasons = Vec::new();
            let mut short = Vec::new();
            let mut check_failed = None;
            let mut check_output = None;
            if let Some(command) = &goal.check {
                on_event(update(GoalState::Checking));
                let Some((output, passed)) = self.run_check(command, round, on_event, cancel).await
                else {
                    report.stop = StopReason::Cancelled;
                    let (_, done) = stop(
                        report,
                        GoalOutcome::Stopped(StopReason::Cancelled),
                        String::new(),
                    );
                    return Ok(done);
                };
                if !passed {
                    let failed = format!("`{command}` failed:\n```\n{}\n```", tail(&output, 40));
                    check_failed = Some(failed.clone());
                    reasons.push(failed);
                    short.push(format!("`{command}` failed"));
                }
                check_output = Some(without_digits(&output));
            }
            if steps {
                self.keep_goal_list(on_event);
            }
            let todos = self.todos();
            let open: Vec<&str> = todos
                .iter()
                .filter(|t| t.status != smith_tools::TodoStatus::Completed)
                .map(|t| t.content.as_str())
                .collect();
            if !open.is_empty() {
                reasons.push(format!(
                    "these to-do items aren't completed: {}",
                    open.join("; ")
                ));
                short.push(format!(
                    "{} to-do {} open",
                    open.len(),
                    if open.len() == 1 { "item" } else { "items" }
                ));
            }
            if goal.check.is_none() && claimed != Claim::Done {
                reasons.push(format!(
                    "your answer didn't end with \"{}\"",
                    crate::DONE_MARK
                ));
                short.push("no \"done\" from the model".into());
            }
            if reasons.is_empty() {
                let (event, done) = stop(report, GoalOutcome::Met, String::new());
                on_event(event);
                return Ok(done);
            }
            progressed |= todos != last_todos
                || (last_check.is_some() && check_output.is_some() && check_output != last_check);
            if steps && round > 1 && progressed && free_rounds < todos.len() as u64 {
                free_rounds += 1;
            }
            stalled = if progressed { 0 } else { stalled + 1 };
            last_todos = todos;
            last_check = check_output;
            let ended = if stalled >= crate::STALL_ROUNDS {
                Some(StopReason::Stuck {
                    detail: format!(
                        "no progress toward the goal in {} rounds",
                        crate::STALL_ROUNDS
                    ),
                })
            } else if round >= max_rounds + free_rounds {
                Some(StopReason::LimitReached {
                    limit: "max_goal_rounds".into(),
                })
            } else {
                None
            };
            if let Some(reason) = ended {
                let why = format!("{reason}; still: {}", short.join(", "));
                let (event, done) = stop(report, GoalOutcome::Stopped(reason), why);
                on_event(event);
                return Ok(done);
            }
            on_event(update(GoalState::NotYet {
                why: short.join(", "),
            }));
            let open_items: Vec<&str> = last_todos
                .iter()
                .filter(|t| t.status != smith_tools::TodoStatus::Completed)
                .map(|t| t.content.as_str())
                .collect();
            let next = open_items
                .iter()
                .find(|item| !given.iter().any(|g| g == *item))
                .or(open_items.first())
                .map(|item| (*item).to_owned());
            prompt = match next {
                Some(item) if steps => {
                    given.push(item.clone());
                    current_item = Some(item.clone());
                    self.start_fresh_context(on_event);
                    goal.step_prompt(round + 1, &item, check_failed.as_deref())
                }
                _ => goal.next_prompt(round + 1, max_rounds + free_rounds, &reasons.join("\n")),
            };
        }
    }

    /// Keeps the to-do list so far as the goal's list, which the next lists the model writes are merged into,
    /// and shows the merged list when it differs from what the model wrote.
    fn keep_goal_list(&mut self, on_event: &mut (dyn FnMut(AgentEvent) + Send)) {
        let merged = self.todos();
        if merged.is_empty() {
            return;
        }
        if merged != self.latest_todos() {
            on_event(AgentEvent::Todos {
                items: merged.clone(),
            });
        }
        self.goal_list = Some(merged);
    }

    /// Runs a goal's `--until` command with the shell tool, in its sandbox, without asking: the user gave it.
    /// The output and whether it passed; `None` when cancelled.
    async fn run_check(
        &mut self,
        command: &str,
        round: u64,
        on_event: &mut (dyn FnMut(AgentEvent) + Send),
        cancel: &CancellationToken,
    ) -> Option<(String, bool)> {
        self.run_user_command(
            command,
            format!("goal-check-{round}"),
            format!("goal check: {command}"),
            "the goal's --until command, given by the user",
            on_event,
            cancel,
        )
        .await
    }

    /// Runs the user's own check `command` (an eval task's) in the sandbox, without asking. Its output and
    /// whether it exited 0; `None` when cancelled or there's no shell tool.
    pub async fn run_check_command(
        &self,
        command: &str,
        cancel: &CancellationToken,
    ) -> Option<(String, bool)> {
        self.run_user_command(
            command,
            "check".into(),
            format!("check: {command}"),
            "the eval task's check, given by the user",
            &mut |_| {},
            cancel,
        )
        .await
    }

    /// Runs a command the user configured or typed (a goal check, a hook) with the shell tool, in its sandbox,
    /// without asking, audited and shown as a tool call. The output and whether it exited 0; `None` when
    /// cancelled or there's no shell tool.
    pub(super) async fn run_user_command(
        &self,
        command: &str,
        id: String,
        title: String,
        reason: &str,
        on_event: &mut (dyn FnMut(AgentEvent) + Send),
        cancel: &CancellationToken,
    ) -> Option<(String, bool)> {
        let tool = self.find_tool("shell")?.clone();
        let id = self.scoped_id(&id);
        let input = serde_json::json!({ "command": command });
        on_event(AgentEvent::ToolCall {
            id: id.clone(),
            name: "shell".into(),
            input: input.clone(),
            title,
            activity: smith_tools::Activity::Execute,
            locations: Vec::new(),
            preview: None,
            change: None,
        });
        if let Some(audit) = &self.audit {
            let event = AuditEvent::Decision {
                input: input.clone(),
                decision: "allow".into(),
                reason: reason.into(),
                approved: None,
                level: self.audited_level(),
            };
            if let Err(e) = super::record(audit, &id, "shell", event).await {
                let output = format!(
                    "not run: cannot write the audit log {}: {e}",
                    audit.path().display()
                );
                on_event(AgentEvent::ToolResult {
                    id,
                    name: "shell".into(),
                    is_error: true,
                    output: output.clone(),
                });
                return Some((output, false));
            }
        }
        // Like any command: one chat changes the workspace at a time (inside a prompt it may hold the lock already).
        let _guard = if self.edit_guard.is_none() {
            let lock = self.edit_lock.clone();
            match tokio::select! {
                biased;
                () = cancel.cancelled() => None,
                guard = lock.lock_owned() => Some(guard),
            } {
                Some(guard) => Some(guard),
                None => {
                    on_event(AgentEvent::ToolResult {
                        id,
                        name: "shell".into(),
                        is_error: true,
                        output: "cancelled by the user".into(),
                    });
                    return None;
                }
            }
        } else {
            None
        };
        let timeout = Duration::from_secs(self.config.limits.tool_timeout_secs);
        let started = Instant::now();
        let ran = match tokio::select! {
            biased;
            () = cancel.cancelled() => None,
            ran = tokio::time::timeout(
                timeout,
                smith_tools::CALL_ID.scope(id.clone(), tool.call(self.workspace.clone(), input)),
            ) => Some(ran),
        } {
            Some(ran) => ran,
            None => {
                on_event(AgentEvent::ToolResult {
                    id,
                    name: "shell".into(),
                    is_error: true,
                    output: "cancelled by the user".into(),
                });
                return None;
            }
        };
        let cap = usize::try_from(self.config.limits.max_tool_output_bytes).unwrap_or(usize::MAX);
        let (output, passed) = match ran {
            Err(_) => (format!("timed out after {}s", timeout.as_secs()), false),
            Ok(Ok(output)) => {
                let passed = check_passed(&output);
                (
                    redact_and_cut(&self.redactor, output, cap, Keep::MostlyTail),
                    passed,
                )
            }
            Ok(Err(e)) => (e.to_string(), false),
        };
        let output = self.redactor.redact_owned(output);
        if let Some(audit) = &self.audit {
            let event = AuditEvent::Result {
                ok: passed,
                duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                output_bytes: output.len(),
                error: (!passed).then(|| smith_tools::error_head(&output)),
            };
            if let Err(e) = super::record(audit, &id, "shell", event).await {
                eprintln!(
                    "smith: cannot write the audit log {}: {e}",
                    audit.path().display()
                );
            }
        }
        on_event(AgentEvent::ToolResult {
            id,
            name: "shell".into(),
            is_error: !passed,
            output: smith_util::truncate_chars(&output, EVENT_OUTPUT_CHARS),
        });
        Some((output, passed))
    }
}

/// `s` without digits: check outputs compared across rounds, ignoring timings and counts that change anyway.
fn without_digits(s: &str) -> String {
    s.chars().filter(|c| !c.is_ascii_digit()).collect()
}
