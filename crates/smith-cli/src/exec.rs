//! `smith exec`: one prompt, non-interactive, text or JSON-lines output.

use std::io::{self, IsTerminal, Read, Write};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::json;
use smith_config::{Config, LoadOptions};
use smith_core::{
    AgentEvent, DenyApprovals, Price, Session, SessionConfig, StopReason, TurnReport,
};
use smith_policy::Policy;
use smith_providers::{HttpOptions, build_provider};
use smith_tools::Workspace;

const DEFAULT_MAX_OUTPUT_TOKENS: u32 = 8192;

pub(crate) fn run(opts: &LoadOptions, prompt: Vec<String>, json: bool) -> Result<ExitCode> {
    let prompt = read_prompt(prompt)?;
    let loaded = smith_config::load(opts)?;
    let config = loaded.config;

    let (provider_name, model) = split_model(&config)?;
    let provider_cfg = config
        .providers
        .get(provider_name)
        .ok_or_else(|| anyhow!("provider {provider_name:?} is not configured"))?;
    let http = HttpOptions {
        idle_timeout: Duration::from_secs(config.limits.max_duration_secs.min(600)),
        ..HttpOptions::default()
    };
    let provider = build_provider(
        provider_name,
        provider_cfg,
        http,
        smith_config::SecretRef::resolve,
    )?;
    let model_info = provider_cfg.models.get(model);
    let price = model_info.and_then(|m| match (m.input_usd_per_mtok, m.output_usd_per_mtok) {
        (Some(i), Some(o)) => Some(Price {
            input_usd_per_mtok: i,
            output_usd_per_mtok: o,
        }),
        _ => None,
    });
    let max_output_tokens = model_info
        .and_then(|m| m.max_output_tokens)
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(DEFAULT_MAX_OUTPUT_TOKENS);

    let root = smith_core::find_workspace_root(&opts.cwd);
    let policy = Policy::new(&config, smith_policy::home_dir().as_deref())?;
    let workspace = Workspace::open(&root, policy.paths().clone())
        .with_context(|| format!("opening workspace {}", root.display()))?;
    let tools = smith_tools::read_only_tools();
    let tool_names: Vec<&str> = tools.iter().map(|t| t.name()).collect();
    let system_prompt = smith_core::system_prompt(&workspace, config.approval, &tool_names);

    let session_config = SessionConfig {
        model: model.to_owned(),
        system_prompt,
        limits: config.limits.clone(),
        max_output_tokens,
        price,
    };
    let mut session = Session::new(
        provider,
        tools,
        Arc::new(workspace),
        Arc::new(policy),
        Arc::new(DenyApprovals),
        session_config,
    );

    let mut printer = Printer {
        json,
        wrote_text: false,
        thinking: false,
    };
    if !json {
        printer.status(&format!(
            "smith · {provider_name}/{model} · {} · {}",
            config.approval,
            root.display()
        ));
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let started = std::time::Instant::now();
    let outcome = {
        let mut on_event = |e: AgentEvent| printer.event(&e);
        runtime.block_on(async {
            tokio::select! {
                r = session.run(&prompt, &mut on_event) => Some(r),
                _ = tokio::signal::ctrl_c() => None,
            }
        })
    };
    let report = match outcome {
        Some(result) => result?,
        None => TurnReport {
            stop: StopReason::Cancelled,
            text: String::new(),
            turns: 0,
            tool_calls: 0,
            usage: session.usage(),
            cost_usd: session.cost_usd(),
            duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        },
    };
    printer.finish(&report)?;
    Ok(ExitCode::from(match report.stop {
        StopReason::EndTurn => 0,
        StopReason::LimitReached { .. } => 3,
        StopReason::Stuck { .. } => 4,
        StopReason::Cancelled => 130,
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

fn split_model(config: &Config) -> Result<(&str, &str)> {
    let model_ref = config.default_model.as_deref().ok_or_else(|| {
        anyhow!(
            "no model selected: set default_model in config.toml or pass --model <provider>/<model>"
        )
    })?;
    model_ref
        .split_once('/')
        .ok_or_else(|| anyhow!("model {model_ref:?} must look like <provider>/<model>"))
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
            AgentEvent::ToolCall { name, input, .. } => self.status(&format!("{name} {input}")),
            AgentEvent::ToolResult {
                is_error: true,
                output,
                ..
            } => {
                let first = output.lines().next().unwrap_or("");
                self.status(&format!("  ✗ {first}"));
            }
            AgentEvent::Notice { message } => self.status(&format!("! {message}")),
            AgentEvent::ReasoningDelta { .. } => {
                if !self.thinking {
                    self.thinking = true;
                    self.status("thinking…");
                }
            }
            AgentEvent::TurnStarted { .. } => self.thinking = false,
            AgentEvent::ToolResult { .. } | AgentEvent::Usage { .. } => {}
        }
    }

    fn finish(&mut self, report: &TurnReport) -> Result<()> {
        if self.json {
            let mut v = serde_json::to_value(report)?;
            v["type"] = json!("result");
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
