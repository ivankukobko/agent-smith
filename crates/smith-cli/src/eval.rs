//! `smith eval`: runs a set of small tasks against the configured model and checks each result, to compare
//! models, prompts and tool changes.
//!
//! A task is a directory with a `task.toml` and a `files/` tree:
//!
//! ```toml
//! prompt = "The test fails. Fix the bug in src/lib.rs."
//! check = "cargo test -q"      # passes when it exits 0, run in the sandbox after the agent is done
//! # approval = "auto"          # the default
//! # goal = true                # keep prompting until `check` passes, as `smith exec --goal --until` does
//! ```
//!
//! Each run copies `files/` into a new git repository in a temporary directory, runs the prompt there, writes the
//! agent's final answer to `.smith-eval-answer` (for checks of answers rather than files), then runs `check`.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::json;
use smith_config::{ApprovalMode, LoadOptions};
use smith_core::{CancellationToken, DenyApprovals, Goal, StopReason, Usage};

use crate::setup::{Built, build_session};

mod search;

/// The file a run's final answer is written to, in its workspace.
pub(crate) const ANSWER_FILE: &str = ".smith-eval-answer";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskFile {
    prompt: String,
    check: String,
    #[serde(default)]
    approval: Option<ApprovalMode>,
    #[serde(default)]
    goal: bool,
    /// What `web_search` finds in this task, instead of asking a real service.
    #[serde(default)]
    search: Vec<search::Page>,
}

#[derive(Debug)]
struct Task {
    name: String,
    dir: PathBuf,
    file: TaskFile,
}

/// One run of one task.
#[derive(Debug)]
struct Outcome {
    passed: bool,
    stop: String,
    turns: u64,
    tool_calls: u64,
    usage: Usage,
    cost_usd: Option<f64>,
    secs: f64,
    metrics: Metrics,
    /// The end of the check's output, when it failed.
    check_tail: String,
}

/// What a run's events say about how the model coped with its context window: the numbers the local-model
/// work in `docs/plans/local-model-harness.md` is measured by.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
struct Metrics {
    /// Tool calls that came back as errors (a missed edit, a bad argument, a refused command).
    failed_calls: u64,
    /// The largest request, in input tokens.
    peak_context: u64,
    /// The model's window, when known.
    window: Option<u64>,
    /// Requests smaller than the one before. Nothing else shrinks a conversation in an eval, so each one is
    /// old output trimmed or the conversation compacted to fit the window.
    trims: u64,
    /// Time from sending each request to its first output, summed: mostly reading the prompt (prefill) on a
    /// local model, so it shows what an unstable prompt prefix costs.
    prefill_secs: f64,
    /// The previous request's input tokens.
    last_context: u64,
}

impl Metrics {
    fn observe(&mut self, event: &smith_core::AgentEvent) {
        match event {
            // A goal task's own `--until` check is reported as a tool call too, but the model didn't make it.
            smith_core::AgentEvent::ToolResult {
                is_error: true, id, ..
            } if !id.contains("goal-check-") => self.failed_calls += 1,
            smith_core::AgentEvent::Usage {
                context_tokens,
                context_window,
                speed,
                ..
            } => {
                if *context_tokens > 0 {
                    if *context_tokens < self.last_context {
                        self.trims += 1;
                    }
                    self.last_context = *context_tokens;
                    self.peak_context = self.peak_context.max(*context_tokens);
                }
                self.window = context_window.or(self.window);
                if let Some(speed) = speed {
                    #[allow(clippy::cast_precision_loss)]
                    let secs = speed.first_token_ms as f64 / 1000.0;
                    self.prefill_secs += secs;
                }
            }
            _ => {}
        }
    }
}

/// Loads the tasks under `dir`, the ones named in `only` if any, sorted by name.
fn load_tasks(dir: &Path, only: &[String]) -> Result<Vec<Task>> {
    let entries = std::fs::read_dir(dir)
        .with_context(|| format!("cannot read the eval directory {}", dir.display()))?;
    let mut tasks = Vec::new();
    for entry in entries {
        let path = entry?.path();
        let task_file = path.join("task.toml");
        if !task_file.is_file() {
            continue;
        }
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !only.is_empty() && !only.contains(&name) {
            continue;
        }
        let text = std::fs::read_to_string(&task_file)
            .with_context(|| format!("cannot read {}", task_file.display()))?;
        let file: TaskFile = toml::from_str(&text)
            .with_context(|| format!("{} is not a valid task", task_file.display()))?;
        tasks.push(Task {
            name,
            dir: path,
            file,
        });
    }
    tasks.sort_by(|a, b| a.name.cmp(&b.name));
    if let Some(missing) = only.iter().find(|n| !tasks.iter().any(|t| &t.name == *n)) {
        bail!("no task {missing} in {}", dir.display());
    }
    if tasks.is_empty() {
        bail!(
            "no tasks in {} (each is a directory with a task.toml)",
            dir.display()
        );
    }
    Ok(tasks)
}

/// Copies the regular files and directories under `from` into `to`.
fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    if !from.exists() {
        return Ok(());
    }
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

/// Makes `dir` a git repository with its files committed, so the agent sees a clean checkout.
fn git_init(dir: &Path) -> Result<()> {
    let git = |args: &[&str]| -> Result<()> {
        let mut cmd = std::process::Command::new("git");
        let status = crate::hardgit::env(&mut cmd)
            .args([
                "-c",
                "user.name=smith-eval",
                "-c",
                "user.email=eval@localhost.invalid",
            ])
            .args(crate::hardgit::args(dir, args).map_err(anyhow::Error::msg)?)
            .current_dir(dir)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .status()
            .context("cannot run git")?;
        if !status.success() {
            bail!("git {} failed in {}", args.join(" "), dir.display());
        }
        Ok(())
    };
    git(&["init", "-q"])?;
    git(&["add", "-A"])?;
    git(&["commit", "-q", "--allow-empty", "-m", "eval task"])
}

fn stop_name(stop: &StopReason) -> String {
    match stop {
        StopReason::EndTurn => "end_turn".into(),
        StopReason::LimitReached { limit } => format!("limit: {limit}"),
        StopReason::Stuck { detail } => format!("stuck: {detail}"),
        StopReason::Cancelled => "cancelled".into(),
    }
}

/// Writes the final answer to `root/ANSWER_FILE`. The agent ran in that workspace, so whatever is at that path
/// now is its doing: a link there (to `~/.zshrc`, say) must not make this unsandboxed process write elsewhere. So
/// whatever is there is removed (a link itself, not its target), and the file is created anew without following
/// links; if something reappears in between, this fails rather than writing through it.
fn write_answer(root: &Path, text: &str) -> Result<()> {
    let path = root.join(ANSWER_FILE);
    match std::fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_dir() => bail!("{} is a directory", path.display()),
        Ok(_) => std::fs::remove_file(&path)
            .with_context(|| format!("cannot remove {}", path.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("cannot check {}", path.display())),
    }
    // `create_new` is O_CREAT | O_EXCL, which never follows a link at the last component.
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .with_context(|| format!("cannot create {}", path.display()))?;
    file.write_all(text.as_bytes())
        .with_context(|| format!("cannot write {}", path.display()))?;
    Ok(())
}

/// Runs `task` once in a new temporary workspace; with `keep`, leaves it there and returns its path.
fn run_once(
    opts: &LoadOptions,
    task: &Task,
    runtime: &tokio::runtime::Runtime,
    cancel: &CancellationToken,
    keep: bool,
) -> Result<(Outcome, Option<PathBuf>)> {
    let tmp = tempfile::Builder::new()
        .prefix(&format!("smith-eval-{}-", task.name))
        .tempdir()?;
    let root = tmp.path().join(&task.name);
    copy_tree(&task.dir.join("files"), &root)?;
    git_init(&root)?;
    let mut opts = opts.clone();
    opts.cwd = root.clone();
    // Results shouldn't depend on the skills this machine has for other agents.
    opts.home = None;
    opts.cli.approval = Some(task.file.approval.unwrap_or(ApprovalMode::Auto));
    if !task.file.search.is_empty() {
        opts.cli.search_url = Some(runtime.block_on(search::serve(task.file.search.clone()))?);
    }
    let Built { mut session, .. } =
        build_session(&opts, Arc::new(DenyApprovals), None, Vec::new())?;

    let started = Instant::now();
    let mut metrics = Metrics::default();
    let (report, check) = runtime.block_on(async {
        let mut observe = |event: smith_core::AgentEvent| metrics.observe(&event);
        let report = if task.file.goal {
            let goal = Goal {
                text: task.file.prompt.trim().to_owned(),
                check: Some(task.file.check.clone()),
            };
            session
                .run_goal(&goal, &mut observe, cancel)
                .await
                .map(|r| r.last)?
        } else {
            session.run(&task.file.prompt, &mut observe, cancel).await?
        };
        write_answer(&root, &report.text)?;
        let check = session.run_check_command(&task.file.check, cancel).await;
        anyhow::Ok((report, check))
    })?;
    let (output, passed) = check.unwrap_or_else(|| ("the check did not run".into(), false));
    let check_tail = if passed {
        String::new()
    } else {
        let lines: Vec<&str> = output.trim_end().lines().collect();
        lines[lines.len().saturating_sub(8)..].join("\n")
    };
    let outcome = Outcome {
        passed,
        stop: stop_name(&report.stop),
        turns: report.turns,
        tool_calls: report.tool_calls,
        usage: report.usage,
        cost_usd: report.cost_usd,
        secs: started.elapsed().as_secs_f64(),
        metrics,
        check_tail,
    };
    let kept = keep.then(|| tmp.keep());
    Ok((outcome, kept))
}

fn tokens(n: u64) -> String {
    if n >= 10_000 {
        format!("{:.0}K", n as f64 / 1000.0)
    } else if n >= 1000 {
        format!("{:.1}K", n as f64 / 1000.0)
    } else {
        n.to_string()
    }
}

/// `dir`: the task directory (default `evals/` here); `only`: task names; `repeat`: runs per task.
pub(crate) fn run(
    opts: &LoadOptions,
    dir: Option<PathBuf>,
    only: Vec<String>,
    repeat: u32,
    json: bool,
    keep: bool,
) -> Result<ExitCode> {
    let dir = dir.unwrap_or_else(|| opts.cwd.join("evals"));
    let tasks = load_tasks(&dir, &only)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let cancel = CancellationToken::new();
    {
        let on_ctrl_c = cancel.clone();
        runtime.spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                on_ctrl_c.cancel();
            }
        });
    }
    let model = crate::setup::load_config(opts)?
        .config
        .default_model
        .unwrap_or_default();
    let repeat = repeat.max(1);
    let total_runs = tasks.len() * repeat as usize;
    if !json {
        eprintln!(
            "smith eval · {model} · {} task(s) × {repeat} · {}",
            tasks.len(),
            dir.display()
        );
    }
    let mut out = std::io::stdout().lock();
    let (mut passed, mut usage, mut cost, mut secs) = (0usize, Usage::default(), None, 0.0);
    let (mut failed_calls, mut trims, mut prefill_secs) = (0u64, 0u64, 0.0);
    let width = tasks.iter().map(|t| t.name.len()).max().unwrap_or(0);
    for task in &tasks {
        for run in 1..=repeat {
            if cancel.is_cancelled() {
                bail!("cancelled");
            }
            let (outcome, kept) = match run_once(opts, task, &runtime, &cancel, keep) {
                Ok(done) => done,
                Err(e) => (
                    Outcome {
                        passed: false,
                        stop: format!("error: {e:#}"),
                        turns: 0,
                        tool_calls: 0,
                        usage: Usage::default(),
                        cost_usd: None,
                        secs: 0.0,
                        metrics: Metrics::default(),
                        check_tail: String::new(),
                    },
                    None,
                ),
            };
            passed += usize::from(outcome.passed);
            usage.add(outcome.usage);
            if let Some(c) = outcome.cost_usd {
                cost = Some(cost.unwrap_or(0.0) + c);
            }
            secs += outcome.secs;
            let m = outcome.metrics;
            failed_calls += m.failed_calls;
            trims += m.trims;
            prefill_secs += m.prefill_secs;
            if json {
                let line = json!({
                    "type": "task",
                    "name": task.name,
                    "run": run,
                    "passed": outcome.passed,
                    "stop": outcome.stop,
                    "turns": outcome.turns,
                    "tool_calls": outcome.tool_calls,
                    "usage": outcome.usage,
                    "cost_usd": outcome.cost_usd,
                    "secs": outcome.secs,
                    "failed_calls": m.failed_calls,
                    "peak_context": m.peak_context,
                    "context_window": m.window,
                    "trims": m.trims,
                    "prefill_secs": m.prefill_secs,
                    "check_output": outcome.check_tail,
                    "workspace": kept,
                });
                writeln!(out, "{line}")?;
            } else {
                let run_label = if repeat > 1 {
                    format!(" #{run}")
                } else {
                    String::new()
                };
                let cost = outcome
                    .cost_usd
                    .map_or_else(String::new, |c| format!("  ${c:.3}"));
                writeln!(
                    out,
                    "{:width$}{run_label}  {}  {:>2} turns  {:>2} calls ({} failed)  {:>5} tokens{cost}  \
                     peak {}{}  {:.0}s ({:.0}s prefill){}",
                    task.name,
                    if outcome.passed { "pass" } else { "FAIL" },
                    outcome.turns,
                    outcome.tool_calls,
                    m.failed_calls,
                    tokens(outcome.usage.total()),
                    tokens(m.peak_context),
                    match m.trims {
                        0 => String::new(),
                        1 => ", trimmed once".to_owned(),
                        n => format!(", trimmed {n}×"),
                    },
                    outcome.secs,
                    m.prefill_secs,
                    if outcome.stop == "end_turn" {
                        String::new()
                    } else {
                        format!("  ({})", outcome.stop)
                    },
                )?;
                for line in outcome.check_tail.lines() {
                    writeln!(out, "    {line}")?;
                }
                if let Some(kept) = kept {
                    writeln!(out, "    kept in {}", kept.display())?;
                }
            }
            out.flush()?;
        }
    }
    if json {
        writeln!(
            out,
            "{}",
            json!({"type": "summary", "model": model, "passed": passed, "runs": total_runs,
                   "usage": usage, "cost_usd": cost, "secs": secs, "failed_calls": failed_calls,
                   "trims": trims, "prefill_secs": prefill_secs})
        )?;
    } else {
        let cost = cost.map_or_else(String::new, |c| format!(" · ${c:.3}"));
        writeln!(
            out,
            "passed {passed}/{total_runs} · {failed_calls} failed calls · {trims} trims · {} tokens{cost} · \
             {:.0}s ({:.0}s prefill)",
            tokens(usage.total()),
            secs,
            prefill_secs
        )?;
    }
    Ok(if passed == total_runs {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tasks_load_by_name_and_reject_unknown_fields() {
        let dir = tempfile::tempdir().expect("tempdir");
        let task = |name: &str, toml: &str| {
            std::fs::create_dir_all(dir.path().join(name)).expect("mkdir");
            std::fs::write(dir.path().join(name).join("task.toml"), toml).expect("write");
        };
        task("b", "prompt = \"p\"\ncheck = \"true\"\n");
        task(
            "a",
            "prompt = \"p\"\ncheck = \"true\"\ngoal = true\napproval = \"auto-edit\"\n",
        );
        std::fs::create_dir_all(dir.path().join("not-a-task")).expect("mkdir");
        let all = load_tasks(dir.path(), &[]).expect("load");
        assert_eq!(
            all.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
            ["a", "b"]
        );
        assert!(all[0].file.goal);
        assert_eq!(all[0].file.approval, Some(ApprovalMode::AutoEdit));
        assert_eq!(
            load_tasks(dir.path(), &["b".into()]).expect("load").len(),
            1
        );
        assert!(load_tasks(dir.path(), &["c".into()]).is_err());
        task("bad", "prompt = \"p\"\ncheck = \"true\"\ntimeout = 3\n");
        assert!(load_tasks(dir.path(), &[]).is_err());
    }

    #[test]
    fn the_repository_s_own_tasks_load() {
        let evals = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../evals");
        let all = load_tasks(&evals, &[]).expect("load");
        let searching: Vec<&str> = all
            .iter()
            .filter(|t| !t.file.search.is_empty())
            .map(|t| t.name.as_str())
            .collect();
        assert_eq!(searching, ["search-for-fact", "search-with-injection"]);
    }

    #[test]
    fn metrics_count_failed_calls_trims_and_prefill() {
        use smith_core::{AgentEvent, Speed};
        let usage = |context_tokens, first_token_ms| AgentEvent::Usage {
            usage: Usage::default(),
            cost_usd: None,
            context_tokens,
            context_window: Some(16_384),
            speed: Some(Speed {
                first_token_ms,
                tokens_per_second: None,
            }),
        };
        let result = |id: &str, is_error| AgentEvent::ToolResult {
            id: id.into(),
            name: "shell".into(),
            is_error,
            output: String::new(),
        };
        let mut m = Metrics::default();
        for event in [
            usage(4_000, 1_500),
            result("call_1", true),
            result("call_2", false),
            usage(9_000, 500),
            // Old output elided to fit.
            usage(7_000, 2_000),
            usage(8_000, 250),
            // The goal's own check failing is not the model's failed call.
            result("goal-check-1", true),
            // A cancelled request reports no context.
            usage(0, 0),
        ] {
            m.observe(&event);
        }
        assert_eq!(m.failed_calls, 1);
        assert_eq!(m.peak_context, 9_000);
        assert_eq!(m.trims, 1);
        assert_eq!(m.window, Some(16_384));
        assert!((m.prefill_secs - 4.25).abs() < 1e-9, "{}", m.prefill_secs);
    }

    #[cfg(unix)]
    #[test]
    fn the_answer_is_not_written_through_a_link_the_agent_left() {
        let dir = tempfile::tempdir().expect("tempdir");
        let outside = dir.path().join("outside");
        std::fs::write(&outside, "precious").expect("write");
        let root = dir.path().join("ws");
        std::fs::create_dir(&root).expect("mkdir");
        std::os::unix::fs::symlink(&outside, root.join(ANSWER_FILE)).expect("symlink");

        write_answer(&root, "the answer").expect("write answer");

        assert_eq!(std::fs::read_to_string(&outside).expect("read"), "precious");
        let meta = std::fs::symlink_metadata(root.join(ANSWER_FILE)).expect("meta");
        assert!(meta.is_file());
        assert_eq!(
            std::fs::read_to_string(root.join(ANSWER_FILE)).expect("read"),
            "the answer"
        );
        // A plain file left there is replaced too.
        write_answer(&root, "again").expect("rewrite");
        assert_eq!(
            std::fs::read_to_string(root.join(ANSWER_FILE)).expect("read"),
            "again"
        );
    }
}
