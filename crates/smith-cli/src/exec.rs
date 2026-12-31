//! `smith exec`: one prompt, non-interactive, text or JSON-lines output.

use std::io::{self, IsTerminal, Read, Write};
use std::process::ExitCode;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use serde_json::json;
use smith_config::LoadOptions;
use smith_core::{
    AgentEvent, CancellationToken, DenyApprovals, Goal, GoalOutcome, GoalState, StopReason,
    TurnReport,
};

use crate::setup::{Built, build_session};

/// `goal`: run the prompt as a goal, with its `--until` command if any.
pub(crate) fn run(
    opts: &LoadOptions,
    prompt: Vec<String>,
    json: bool,
    goal: Option<Option<String>>,
) -> Result<ExitCode> {
    let prompt = read_prompt(prompt)?;
    let Built {
        mut session,
        model,
        approval,
        root,
        notices,
        ..
    } = build_session(opts, Arc::new(DenyApprovals), None, Vec::new())?;
    // `/name args` for a custom command runs its prompt (as a goal, with --goal).
    let commands = session.custom_commands();
    for problem in &commands.problems {
        eprintln!("smith: skipped a custom command: {problem}");
    }
    for notice in notices {
        eprintln!("smith: {notice}");
    }

    let mut printer = Printer {
        json,
        wrote_text: false,
        thinking: false,
    };
    if !json {
        printer.status(&format!(
            "smith · {model} · {approval} · {}",
            root.display()
        ));
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    // Before Ctrl-C is handled below, it ends the process.
    let prepared = runtime
        .block_on(session.prepare_prompt(prompt, &CancellationToken::new()))
        .map_err(|e| anyhow::anyhow!(e))?;
    let (prompt, images) = (prepared.prompt, prepared.images);
    let goal = goal.map(|check| Goal {
        text: prompt.trim().to_owned(),
        check,
    });
    let report = {
        let mut on_event = |e: AgentEvent| printer.event(&e);
        runtime.block_on(async {
            let cancel = CancellationToken::new();
            let on_ctrl_c = cancel.clone();
            tokio::spawn(async move {
                if tokio::signal::ctrl_c().await.is_ok() {
                    on_ctrl_c.cancel();
                }
            });
            match &goal {
                Some(goal) => session
                    .run_goal(goal, &mut on_event, &cancel)
                    .await
                    .map(|r| (r.last, Some((r.outcome, r.rounds)))),
                None => session
                    .run_with_images(&prompt, images, &mut on_event, &cancel)
                    .await
                    .map(|r| (r, None)),
            }
        })?
    };
    let (report, goal) = report;
    printer.finish(&report, goal.as_ref())?;
    let stop_code = |stop: &StopReason| match stop {
        StopReason::EndTurn => 0,
        StopReason::LimitReached { .. } => 3,
        StopReason::Stuck { .. } => 4,
        StopReason::Cancelled => 130,
    };
    Ok(ExitCode::from(match goal {
        None => stop_code(&report.stop),
        Some((GoalOutcome::Met, _)) => 0,
        Some((GoalOutcome::Blocked(_), _)) => 5,
        Some((GoalOutcome::Stopped(stop), _)) => stop_code(&stop),
    }))
}

fn read_prompt(args: Vec<String>) -> Result<String> {
    let joined = args.join(" ");
    if !joined.trim().is_empty() {
        return Ok(joined);
    }
    if io::stdin().is_terminal() {
        bail!("no prompt: pass it as arguments or pipe it on stdin");
    }
    let mut s = String::new();
    io::stdin()
        .read_to_string(&mut s)
        .context("reading prompt from stdin")?;
    if s.trim().is_empty() {
        bail!("empty prompt on stdin");
    }
    Ok(s)
}

struct Printer {
    json: bool,
    wrote_text: bool,
    /// Whether "thinking…" was already shown for this turn.
    thinking: bool,
}

impl Printer {
    fn line(&self, value: &serde_json::Value) {
        let mut out = io::stdout().lock();
        let _ = writeln!(out, "{value}");
        let _ = out.flush();
    }

    /// Status lines go to stderr so stdout carries only the answer.
    fn status(&mut self, msg: &str) {
        if self.wrote_text {
            let _ = writeln!(io::stdout());
            self.wrote_text = false;
        }
        let _ = writeln!(io::stderr(), "· {msg}");
    }

    fn event(&mut self, event: &AgentEvent) {
        if self.json {
            if let Ok(v) = serde_json::to_value(event) {
                self.line(&v);
            }
            return;
        }
        match event {
            AgentEvent::TextDelta { text } => {
                let mut out = io::stdout().lock();
                let _ = out.write_all(text.as_bytes());
                let _ = out.flush();
                self.wrote_text = true;
            }
            AgentEvent::ToolCall { title, .. } => self.status(title),
            AgentEvent::ToolResult {
                is_error: true,
                output,
                ..
            } => {
                let first = output.lines().next().unwrap_or("");
                self.status(&format!("  ✗ {first}"));
            }
            AgentEvent::Notice { message } => self.status(&format!("! {message}")),
            AgentEvent::Goal {
                round,
                max_rounds,
                state,
                ..
            } => match state {
                GoalState::Working => self.status(&format!("goal: round {round} of {max_rounds}")),
                GoalState::Checking => {}
                GoalState::NotYet { why } => self.status(&format!("goal not met yet: {why}")),
                GoalState::Met => self.status("goal met"),
                GoalState::Blocked { why } => self.status(&format!("goal blocked: {why}")),
                GoalState::Stopped { why } => self.status(&format!("goal stopped: {why}")),
            },
            AgentEvent::Todos { items } => {
                self.status(&format!("to-do: {}", smith_core::todo_progress(items)));
            }
            AgentEvent::ReasoningDelta { .. } => {
                if !self.thinking {
                    self.thinking = true;
                    self.status("thinking…");
                }
            }
            AgentEvent::TurnStarted { .. } => self.thinking = false,
            AgentEvent::ToolResult { .. }
            | AgentEvent::ToolOutputDelta { .. }
            | AgentEvent::Usage { .. } => {}
        }
    }

    /// `goal`: how the goal ended and after how many rounds, in goal mode.
    fn finish(&mut self, report: &TurnReport, goal: Option<&(GoalOutcome, u64)>) -> Result<()> {
        if self.json {
            let mut v = serde_json::to_value(report)?;
            v["type"] = json!("result");
            if let Some((outcome, rounds)) = goal {
                let (state, why) = match outcome {
                    GoalOutcome::Met => ("met", None),
                    GoalOutcome::Blocked(why) => ("blocked", Some(why.clone())),
                    GoalOutcome::Stopped(stop) => ("stopped", Some(stop.to_string())),
                };
                v["goal"] = json!({"outcome": state, "rounds": rounds, "why": why});
            }
            self.line(&v);
            return Ok(());
        }
        let cost = report
            .cost_usd
            .map(|c| format!(" · ${c:.4}"))
            .unwrap_or_default();
        self.status(&format!(
            "{} · {} turns · {} tool calls · {} tokens{cost} · {:.1}s",
            report.stop,
            report.turns,
            report.tool_calls,
            report.usage.total(),
            report.duration_ms as f64 / 1000.0
        ));
        Ok(())
    }
}
