//! Hook execution (`before_command`, `after_edit`, `prompt_end`) for [`Session`].

use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::Session;
use crate::AgentEvent;
use crate::goal::tail;

pub(super) enum PromptEndOutcome {
    Done,
    Retry(String),
    Cancelled,
}

impl Session {
    /// Runs one hook command.
    async fn run_hook(
        &self,
        event: &str,
        command: &str,
        on_event: &mut (dyn FnMut(AgentEvent) + Send),
        cancel: &CancellationToken,
    ) -> Option<(String, bool)> {
        let n = crate::hooks::next_run();
        self.run_user_command(
            command,
            format!("hook-{n}"),
            format!("{event} hook: {command}"),
            "a [[hooks]] command from the user's config",
            on_event,
            cancel,
        )
        .await
    }

    /// `before_command` hooks for a shell call: what blocks it, when one fails.
    pub(super) async fn before_command_hooks(
        &self,
        input: &Value,
        on_event: &mut (dyn FnMut(AgentEvent) + Send),
        cancel: &CancellationToken,
    ) -> Option<String> {
        let command = input.get("command").and_then(Value::as_str)?;
        for hook in &self.hooks.before_command {
            let expanded = match hook.expand(&[], command) {
                Ok(cmd) => cmd,
                Err(why) => {
                    return Some(format!(
                        "blocked by the user's before_command hook `{}`: {why}",
                        hook.command
                    ));
                }
            };
            // A hook that was cancelled hasn't passed, so the command it guards must not run.
            let Some((output, passed)) = self
                .run_hook("before_command", &expanded, on_event, cancel)
                .await
            else {
                return Some("cancelled by the user".into());
            };
            if !passed {
                return Some(format!(
                    "blocked by the user's before_command hook `{}`:\n{}",
                    hook.command,
                    tail(&output, crate::hooks::FEEDBACK_LINES)
                ));
            }
        }
        None
    }

    /// `after_edit` hooks for the files an edit changed: what to add to the edit's result (a failure's output,
    /// or that the hook changed the files).
    pub(super) async fn after_edit_hooks(
        &self,
        paths: &[String],
        on_event: &mut (dyn FnMut(AgentEvent) + Send),
        cancel: &CancellationToken,
    ) -> String {
        let files: Vec<String> = paths
            .iter()
            .filter_map(|p| self.workspace.relative(p).ok())
            .map(|rel| rel.to_string_lossy().replace('\\', "/"))
            .collect();
        let mut notes = String::new();
        for hook in &self.hooks.after_edit {
            let matched = hook.files(&files);
            if matched.is_empty() {
                continue;
            }
            let before = self.fingerprints(&matched).await;
            let expanded = match hook.expand(&matched, "") {
                Ok(cmd) => cmd,
                Err(why) => {
                    notes.push_str(&format!(
                        "\n\n[the user's after_edit hook `{}` skipped: {why}]",
                        hook.command
                    ));
                    continue;
                }
            };
            let Some((output, passed)) = self
                .run_hook("after_edit", &expanded, on_event, cancel)
                .await
            else {
                break;
            };
            if !passed {
                notes.push_str(&format!(
                    "\n\n[the user's after_edit hook `{}` failed:]\n{}",
                    hook.command,
                    tail(&output, crate::hooks::FEEDBACK_LINES)
                ));
            }
            let after = self.fingerprints(&matched).await;
            let changed: Vec<&str> = matched
                .iter()
                .zip(before.iter().zip(&after))
                .filter(|(_, (was, now))| was != now)
                .map(|(f, _)| f.as_str())
                .collect();
            if !changed.is_empty() {
                notes.push_str(&format!(
                    "\n\n[the user's after_edit hook `{}` changed {}; read again before editing]",
                    hook.command,
                    changed.join(", ")
                ));
            }
        }
        notes
    }

    /// What each of `files` holds now, to compare. Read like the tools read: a command left running can swap a
    /// file for a link or a FIFO, and this runs outside the sandbox.
    async fn fingerprints(&self, files: &[&String]) -> Vec<Option<String>> {
        let workspace = self.workspace.clone();
        let files: Vec<String> = files.iter().map(|f| (*f).clone()).collect();
        let count = files.len();
        tokio::task::spawn_blocking(move || {
            files
                .iter()
                .map(|f| workspace.fingerprint(std::path::Path::new(f)))
                .collect()
        })
        .await
        .unwrap_or_else(|_| vec![None; count])
    }

    /// `prompt_end` hooks when the model says it's done: what to send it back to work with, when one fails.
    pub(super) async fn prompt_end_hooks(
        &self,
        on_event: &mut (dyn FnMut(AgentEvent) + Send),
        cancel: &CancellationToken,
    ) -> PromptEndOutcome {
        for hook in &self.hooks.prompt_end {
            let Some((output, passed)) = self
                .run_hook("prompt_end", &hook.command, on_event, cancel)
                .await
            else {
                return if cancel.is_cancelled() {
                    PromptEndOutcome::Cancelled
                } else {
                    PromptEndOutcome::Done
                };
            };
            if !passed {
                return PromptEndOutcome::Retry(format!(
                    "The user's prompt_end hook `{}` failed, so the work isn't done yet. Fix what it reports, \
                     then finish:\n{}",
                    hook.command,
                    tail(&output, crate::hooks::FEEDBACK_LINES)
                ));
            }
        }
        PromptEndOutcome::Done
    }
}
