//! Hooks: commands from the user's config run at points of the agent's work (`[[hooks]]`).

use globset::{Glob, GlobSet, GlobSetBuilder};
use smith_config::{HookConfig, HookEvent};

/// `prompt_end` hooks send the agent back to work at most this many times a prompt.
pub const MAX_PROMPT_END_RETRIES: u32 = 3;
/// Lines of a failing hook's output given to the model.
pub(crate) const FEEDBACK_LINES: usize = 40;

static RUNS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// A number for the next hook run's call id.
pub(crate) fn next_run() -> u64 {
    RUNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

#[derive(Debug, Clone, Default)]
pub struct Hooks {
    pub(crate) after_edit: Vec<Hook>,
    pub(crate) before_command: Vec<Hook>,
    pub(crate) prompt_end: Vec<Hook>,
}

#[derive(Debug, Clone)]
pub(crate) struct Hook {
    pub command: String,
    paths: Option<GlobSet>,
}

impl Hooks {
    /// The hooks in `configs`; an error names a bad `paths` glob.
    pub fn new(configs: &[HookConfig]) -> Result<Self, String> {
        let mut hooks = Self::default();
        for config in configs {
            let paths =
                if config.paths.is_empty() {
                    None
                } else {
                    let mut set = GlobSetBuilder::new();
                    for pattern in &config.paths {
                        // A pattern without a slash matches the file name anywhere, as in .gitignore.
                        let pattern = if pattern.contains('/') {
                            pattern.clone()
                        } else {
                            format!("**/{pattern}")
                        };
                        set.add(Glob::new(&pattern).map_err(|e| {
                            format!("hook {:?}: bad path glob: {e}", config.command)
                        })?);
                    }
                    Some(set.build().map_err(|e| e.to_string())?)
                };
            let hook = Hook {
                command: config.command.clone(),
                paths,
            };
            match config.event {
                HookEvent::AfterEdit => hooks.after_edit.push(hook),
                HookEvent::BeforeCommand => hooks.before_command.push(hook),
                HookEvent::PromptEnd => hooks.prompt_end.push(hook),
            }
        }
        Ok(hooks)
    }

    pub fn is_empty(&self) -> bool {
        self.after_edit.is_empty() && self.before_command.is_empty() && self.prompt_end.is_empty()
    }
}

impl Hook {
    /// The edited files (workspace-relative) this hook is for; all of them without `paths`.
    pub(crate) fn files<'a>(&self, files: &'a [String]) -> Vec<&'a String> {
        files
            .iter()
            .filter(|f| {
                self.paths
                    .as_ref()
                    .is_none_or(|set| set.is_match(f.as_str()))
            })
            .collect()
    }

    /// Single-pass expansion of `{files}` and `{command}`, each safely quoted for the platform shell.
    /// Returns `Err` on Windows if a substituted value contains characters `cmd.exe` cannot quote safely.
    pub(crate) fn expand(&self, files: &[&String], command: &str) -> Result<String, String> {
        self.expand_for(files, command, cfg!(windows))
    }

    fn expand_for(
        &self,
        files: &[&String],
        command: &str,
        windows: bool,
    ) -> Result<String, String> {
        // Only what the template uses is quoted: a name cmd.exe can't quote mustn't stop a hook without `{files}`.
        let files_joined = if self.command.contains("{files}") {
            let quoted: Result<Vec<String>, String> =
                files.iter().map(|f| quote_for(f, windows)).collect();
            quoted?.join(" ")
        } else {
            String::new()
        };
        let mut out = String::with_capacity(self.command.len());
        let mut rest = self.command.as_str();
        while !rest.is_empty() {
            let next_files = rest.find("{files}");
            let next_cmd = rest.find("{command}");
            match (next_files, next_cmd) {
                (Some(fi), Some(ci)) if fi < ci => {
                    out.push_str(&rest[..fi]);
                    out.push_str(&files_joined);
                    rest = &rest[fi + "{files}".len()..];
                }
                (Some(fi), None) => {
                    out.push_str(&rest[..fi]);
                    out.push_str(&files_joined);
                    rest = &rest[fi + "{files}".len()..];
                }
                (_, Some(ci)) => {
                    out.push_str(&rest[..ci]);
                    out.push_str(&quote_for(command, windows)?);
                    rest = &rest[ci + "{command}".len()..];
                }
                (None, None) => {
                    out.push_str(rest);
                    break;
                }
            }
        }
        Ok(out)
    }
}

/// `text` as one shell word: single quotes on Unix; on Windows `cmd.exe`, rejects characters that break out
/// of double-quoted strings (`"`, `%`, `!`, `\r`, `\n`).
fn quote_for(text: &str, windows: bool) -> Result<String, String> {
    if windows {
        // Inside double quotes cmd.exe still expands `%VAR%` (and `!VAR!` with delayed expansion on), and a `"`
        // ends the quoting: no escaping makes these safe, so the hook can't be given such a value.
        if let Some(c) = text
            .chars()
            .find(|c| matches!(c, '"' | '%' | '!' | '\r' | '\n'))
        {
            let shown = match c {
                '\r' | '\n' => "a line break".to_owned(),
                c => format!("`{c}`"),
            };
            return Err(format!(
                "cmd.exe can't be given a value with {shown} safely, so the hook couldn't check it \
                 (on Windows, `{{command}}` and `{{files}}` can't carry `\"`, `%`, `!` or line breaks)"
            ));
        }
        Ok(format!("\"{text}\""))
    } else {
        Ok(format!("'{}'", text.replace('\'', r"'\''")))
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn windows_quoting_refuses_only_what_the_template_uses() {
        let hook = |command: &str| Hook {
            command: command.into(),
            paths: None,
        };
        let odd = "100%.rs".to_owned();
        assert_eq!(
            hook("cargo fmt").expand_for(&[&odd], "", true).as_deref(),
            Ok("cargo fmt")
        );
        let err = hook("fmt {files}")
            .expand_for(&[&odd], "", true)
            .expect_err("% can't be quoted");
        assert!(err.contains("`%`"), "{err}");
        assert_eq!(
            hook("check {command}")
                .expand_for(&[], "cargo test", true)
                .as_deref(),
            Ok("check \"cargo test\"")
        );
        assert!(
            hook("check {command}")
                .expand_for(&[], "git commit -m \"x\"", true)
                .is_err()
        );
        assert_eq!(
            hook("check {command}")
                .expand_for(&[], "git commit -m \"x\"", false)
                .as_deref(),
            Ok("check 'git commit -m \"x\"'")
        );
    }

    use super::*;

    #[test]
    fn hooks_match_paths_and_fill_in_placeholders() {
        let hooks = Hooks::new(&[
            HookConfig {
                event: HookEvent::AfterEdit,
                command: "rustfmt {files}".into(),
                paths: vec!["*.rs".into()],
            },
            HookConfig {
                event: HookEvent::BeforeCommand,
                command: "check {command}".into(),
                paths: vec![],
            },
        ])
        .expect("hooks");
        let files = vec![
            "src/a.rs".to_owned(),
            "README.md".to_owned(),
            "it's.rs".to_owned(),
        ];
        let hook = &hooks.after_edit[0];
        let matched = hook.files(&files);
        assert_eq!(matched, [&files[0], &files[2]]);
        if !cfg!(windows) {
            assert_eq!(
                hook.expand(&matched, "").expect("expand"),
                r"rustfmt 'src/a.rs' 'it'\''s.rs'"
            );
            assert_eq!(
                hooks.before_command[0]
                    .expand(&[], "rm -rf x")
                    .expect("expand"),
                "check 'rm -rf x'"
            );
            // Single-pass substitution must not re-expand `{command}` inside a filename.
            let tricky = "a{command}b.rs".to_owned();
            assert_eq!(
                hook.expand(&[&tricky], ";id;").expect("expand"),
                "rustfmt 'a{command}b.rs'"
            );
        }
        assert!(
            Hooks::new(&[HookConfig {
                event: HookEvent::AfterEdit,
                command: "x".into(),
                paths: vec!["[".into()],
            }])
            .is_err()
        );
    }
}
