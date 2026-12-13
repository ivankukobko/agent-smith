//! `git_init`: makes a directory of the workspace a new, empty git repository.
//!
//! Commands can't do that in the sandbox, which protects `.git/hooks` and `.git/config` even before they exist:
//! a command that could create them could also plant a hook or an `fsmonitor` setting that runs outside the
//! sandbox the next time the user runs git. So smith creates the repository itself, with hardened git
//! ([`crate::hardgit`]) and no template: no hooks, and only the config `git init` writes. Approved like an edit.

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use smith_policy::{Action, ToolKind};
use smith_tools::{Activity, CallSummary, Tool, ToolError, ToolResult, Workspace};

pub(crate) const NAME: &str = "git_init";

#[derive(Debug)]
pub(crate) struct GitInit;

fn str_arg<'a>(input: &'a Value, key: &str) -> Option<&'a str> {
    input.get(key).and_then(Value::as_str)
}

/// A branch name `git init --initial-branch` takes, and nothing that reads as an option or a path trick.
fn valid_branch(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && !name.starts_with(['-', '/', '.'])
        && !name.ends_with(['/', '.'])
        && !name.contains("..")
        && !name.contains("//")
        && !name.ends_with(".lock")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'))
}

/// Creates the repository in `dir` (absolute, inside the workspace, symlinks resolved).
fn init(dir: &Path, shown: &str, branch: Option<&str>) -> ToolResult {
    let git = dir.join(".git");
    if std::fs::symlink_metadata(&git).is_ok() {
        return Err(ToolError::InvalidInput(format!(
            "{shown} has a .git already: it is a git repository"
        )));
    }
    let mut args = vec!["init", "-q", "--template="];
    let initial = branch.map(|b| format!("--initial-branch={b}"));
    if let Some(initial) = &initial {
        args.push(initial);
    }
    let mut cmd = Command::new("git");
    let out = crate::hardgit::env(&mut cmd)
        .args(crate::hardgit::args(dir, &args).map_err(ToolError::Failed)?)
        .current_dir(dir)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| ToolError::Io(format!("cannot run git: {e}")))?;
    if !out.status.success() {
        return Err(ToolError::Failed(format!(
            "git init failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    // What was made must be a directory right where it was asked for, not through a link swapped in meanwhile.
    let made =
        std::fs::symlink_metadata(&git).map_err(|e| ToolError::Io(format!("{shown}/.git: {e}")))?;
    if !made.is_dir() {
        return Err(ToolError::Failed(format!(
            "{shown}/.git isn't a directory after git init; look at it before running git"
        )));
    }
    let on = branch
        .map(|b| format!(", on branch {b}"))
        .unwrap_or_default();
    Ok(format!(
        "created an empty git repository in {shown}{on}: no hooks, and only the config git init writes"
    ))
}

impl Tool for GitInit {
    fn name(&self) -> &str {
        NAME
    }

    fn description(&self) -> &str {
        "Make a directory of the workspace a new, empty git repository, as `git init` does. Use this instead of \
         running git init: commands can't create .git/hooks or .git/config in the sandbox. The repository gets \
         no hooks; add files and commit with the shell tool as usual."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "The directory, relative to the workspace root; it must exist and not be a \
                                    repository yet. Default: the root."
                },
                "branch": {
                    "type": "string",
                    "description": "Name of the first branch, such as main. Default: git's (init.defaultBranch)."
                }
            },
            "additionalProperties": false
        })
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Edit
    }

    fn action(&self, ws: &Workspace, input: &Value) -> Result<Action, ToolError> {
        let dir = ws.command_dir(str_arg(input, "path"))?;
        Ok(Action::new(ToolKind::Edit).writing(dir))
    }

    fn call(&self, ws: Arc<Workspace>, input: Value) -> BoxFuture<'static, ToolResult> {
        Box::pin(async move {
            let path = str_arg(&input, "path").map(str::to_owned);
            let branch = str_arg(&input, "branch").map(str::trim).map(str::to_owned);
            if let Some(b) = branch.as_deref().filter(|b| !valid_branch(b)) {
                return Err(ToolError::InvalidInput(format!(
                    "{b:?} isn't a branch name git init takes here (letters, digits, -, _, . and /)"
                )));
            }
            let dir = ws.command_dir(path.as_deref())?;
            let shown = path
                .as_deref()
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .unwrap_or(".")
                .to_owned();
            tokio::task::spawn_blocking(move || init(&dir, &shown, branch.as_deref()))
                .await
                .map_err(|e| ToolError::Io(format!("git init task failed: {e}")))?
        })
    }

    fn summarize(&self, input: &Value) -> CallSummary {
        let path = str_arg(input, "path")
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .unwrap_or(".");
        CallSummary::new(format!("Create a git repository in {path}"), Activity::Edit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smith_config::PathRules;
    use smith_policy::PathGuard;

    fn workspace() -> (tempfile::TempDir, Arc<Workspace>) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = dunce::canonicalize(tmp.path()).expect("canonical");
        std::fs::create_dir(root.join("sub")).expect("mkdir");
        let guard = PathGuard::new(&PathRules::default(), None).expect("guard");
        let ws = Arc::new(Workspace::open(&root, guard).expect("workspace"));
        (tmp, ws)
    }

    #[test]
    fn branch_names() {
        for ok in ["main", "trunk", "feature/x", "v1.0"] {
            assert!(valid_branch(ok), "{ok}");
        }
        for bad in [
            "",
            "-x",
            "--template=/tmp",
            "a..b",
            "/a",
            "a/",
            "a.lock",
            "a b",
            ".x",
            "a//b",
        ] {
            assert!(!valid_branch(bad), "{bad}");
        }
    }

    #[tokio::test]
    async fn creates_a_repository_without_hooks_once() {
        let (_tmp, ws) = workspace();
        let root = ws.root().to_path_buf();
        let out = GitInit
            .call(ws.clone(), json!({"path": "sub", "branch": "main"}))
            .await
            .expect("git init");
        assert!(out.contains("on branch main"), "{out}");
        assert!(root.join("sub/.git/HEAD").is_file());
        assert!(
            !root.join("sub/.git/hooks").exists(),
            "no template, so no hooks"
        );
        let head = std::fs::read_to_string(root.join("sub/.git/HEAD")).expect("HEAD");
        assert_eq!(head.trim(), "ref: refs/heads/main");

        let again = GitInit
            .call(ws.clone(), json!({"path": "sub"}))
            .await
            .expect_err("already a repository");
        assert!(again.to_string().contains("already"), "{again}");
        assert!(
            GitInit
                .call(ws.clone(), json!({"branch": "--bare"}))
                .await
                .is_err()
        );
        assert!(
            GitInit
                .call(ws, json!({"path": "../outside"}))
                .await
                .is_err()
        );
    }

    #[test]
    fn approved_like_an_edit_of_the_directory() {
        let (_tmp, ws) = workspace();
        let action = GitInit
            .action(&ws, &json!({"path": "sub"}))
            .expect("action");
        assert_eq!(action.kind, ToolKind::Edit);
        assert_eq!(action.writes, [ws.root().join("sub")]);
        assert!(action.commands.is_empty());
    }
}
