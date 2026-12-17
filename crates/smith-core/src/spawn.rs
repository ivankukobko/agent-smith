//! Sessions the agent starts: the `spawn_session` tool, and what a frontend gives it to do the starting.
//!
//! The tool is a regular [`Tool`], so a call goes through `Policy::authorize` like any other: it always asks
//! (`ToolKind::Spawn`), the folder is checked against the read rules, and nothing is remembered as "always".
//! Only a frontend that can show a new session offers it, and only to sessions the user opened: a session the
//! agent started has none, so they never chain.

use std::fmt::Debug;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use smith_policy::{Action, ToolKind};
use smith_tools::{Activity, CallSummary, Tool, ToolError, ToolResult, Workspace};

pub const SPAWN_TOOL: &str = "spawn_session";

/// Policy rules are written for files, so the folder is also checked as if it held this one: a rule for
/// `~/.ssh/**` then covers a session started in `~/.ssh`.
const PROBE: &str = ".smith-spawn-check";

/// What the agent asked for, with the folder already resolved to the one that will open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnRequest {
    /// The folder the new session works in; with `worktree`, a folder of the repository to make it from.
    pub folder: PathBuf,
    /// Work in a new git worktree of that folder's repository rather than in the folder itself.
    pub worktree: bool,
    /// What to call the session (and its worktree), when the agent said.
    pub name: Option<String>,
    /// The first message of the new session: all it knows about the task.
    pub prompt: String,
}

/// Starts sessions for one chat. The frontend decides where they show up and how many there can be; the
/// answer says what happened, for the model.
pub trait SessionSpawner: Send + Sync + Debug {
    fn spawn(&self, request: SpawnRequest) -> BoxFuture<'static, Result<String, String>>;
}

/// The folder `input` names, as it was typed: `~` is the user's home, a relative path starts from `base`.
/// The result is canonical, so a symlink is followed here, once, and the folder that opens is the one shown.
pub fn resolve_folder(base: &Path, input: &str) -> Result<PathBuf, String> {
    let input = input.trim();
    if input.is_empty() {
        return Err("give the path of a folder".into());
    }
    let home = || smith_policy::home_dir().ok_or("can't tell where your home folder is");
    let path = match input {
        "~" => home()?,
        _ => match input.strip_prefix("~/") {
            Some(rest) => home()?.join(rest),
            None => base.join(input),
        },
    };
    let canonical =
        dunce::canonicalize(&path).map_err(|e| format!("can't open {}: {e}", path.display()))?;
    if !canonical.is_dir() {
        return Err(format!("{} isn't a folder", canonical.display()));
    }
    Ok(canonical)
}

/// The call's request; an error says what is wrong with it.
fn parse(base: &Path, input: &Value) -> Result<SpawnRequest, ToolError> {
    let text = |key: &str| {
        input
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|t| !t.is_empty())
    };
    let prompt = text("prompt").ok_or_else(|| {
        ToolError::InvalidInput(
            "`prompt` is required: the new session knows nothing but what it says".into(),
        )
    })?;
    let folder =
        resolve_folder(base, text("path").unwrap_or(".")).map_err(ToolError::InvalidInput)?;
    Ok(SpawnRequest {
        folder,
        worktree: input
            .get("worktree")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        name: text("name").map(|n| n.chars().take(60).collect()),
        prompt: prompt.to_owned(),
    })
}

pub(crate) struct SpawnTool {
    spawner: Arc<dyn SessionSpawner>,
}

impl SpawnTool {
    pub(crate) fn new(spawner: Arc<dyn SessionSpawner>) -> Self {
        Self { spawner }
    }
}

impl Debug for SpawnTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpawnTool").finish_non_exhaustive()
    }
}

impl Tool for SpawnTool {
    fn name(&self) -> &str {
        SPAWN_TOOL
    }

    fn description(&self) -> &str {
        "Start another agent session that works on its own, in its own tab, and carry on. Use it only when the \
user asked for parallel work, or the task needs another project or a separate git branch. The session starts \
with nothing but `prompt` (it can't see this conversation), has its own settings and approvals, and does not \
report back: you get no result from it, so don't wait for one; tell the user it is running. `path` is the \
folder it works in (default: this workspace). With `worktree` it works in a new git worktree of that folder's \
repository, on its own branch, so it can't clash with this session's edits. The user approves each start."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "prompt": {"type": "string", "description": "The whole task for the new session: what to do and any context it needs."},
                "path": {"type": "string", "description": "The folder it works in (default: this workspace)."},
                "worktree": {"type": "boolean", "description": "Work in a new git worktree of that folder's repository."},
                "name": {"type": "string", "description": "A short name for its tab (and its worktree and branch)."},
            },
            "required": ["prompt"],
        })
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Spawn
    }

    fn action(&self, workspace: &Workspace, input: &Value) -> Result<Action, ToolError> {
        let request = parse(workspace.root(), input)?;
        let probe = request.folder.join(PROBE);
        Ok(Action::new(ToolKind::Spawn)
            .reading(request.folder)
            .reading(probe))
    }

    fn call(&self, workspace: Arc<Workspace>, input: Value) -> BoxFuture<'static, ToolResult> {
        let spawner = self.spawner.clone();
        let request = parse(workspace.root(), &input);
        Box::pin(async move { spawner.spawn(request?).await.map_err(ToolError::Failed) })
    }

    fn summarize(&self, input: &Value) -> CallSummary {
        let text = |key: &str| input.get(key).and_then(Value::as_str).unwrap_or_default();
        let prompt: String = text("prompt").chars().take(60).collect();
        let place = match (text("path"), input.get("worktree").and_then(Value::as_bool)) {
            ("", Some(true)) => "a new worktree".to_owned(),
            ("", _) => "this workspace".to_owned(),
            (path, Some(true)) => format!("a new worktree of {path}"),
            (path, _) => path.to_owned(),
        };
        CallSummary::new(
            format!("Start a session in {place}: {prompt}"),
            Activity::Other,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_is_found_from_the_chats_workspace_and_comes_back_canonical() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let base = dunce::canonicalize(tmp.path()).expect("canonical");
        std::fs::create_dir_all(base.join("work/app")).expect("mkdir");
        std::fs::create_dir_all(base.join("work/docs")).expect("mkdir");
        let app = base.join("work/app");
        // Relative to the workspace, with `..` and surrounding spaces.
        assert_eq!(
            resolve_folder(&app, "  ../docs ").expect("relative"),
            base.join("work/docs")
        );
        // Absolute paths ignore the workspace.
        assert_eq!(
            resolve_folder(&app, &base.join("work").display().to_string()).expect("absolute"),
            base.join("work")
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_folder_opens_the_folder_it_points_to() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let base = dunce::canonicalize(tmp.path()).expect("canonical");
        std::fs::create_dir(base.join("real")).expect("mkdir");
        std::os::unix::fs::symlink(base.join("real"), base.join("link")).expect("symlink");
        assert_eq!(
            resolve_folder(&base, "link").expect("link"),
            base.join("real"),
            "the workspace smith opens, and shows, is the real one"
        );
    }

    #[test]
    fn what_is_not_a_folder_is_refused_with_a_reason() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let base = dunce::canonicalize(tmp.path()).expect("canonical");
        std::fs::write(base.join("notes.txt"), "x").expect("write");
        let missing = resolve_folder(&base, "nope").expect_err("missing");
        assert!(
            missing.contains("can't open") && missing.contains("nope"),
            "{missing}"
        );
        let file = resolve_folder(&base, "notes.txt").expect_err("file");
        assert!(file.contains("isn't a folder"), "{file}");
        assert!(resolve_folder(&base, "   ").is_err());
    }

    #[test]
    fn a_call_needs_a_prompt_and_defaults_to_the_workspace() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let base = dunce::canonicalize(tmp.path()).expect("canonical");
        assert!(parse(&base, &json!({})).is_err());
        assert!(parse(&base, &json!({"prompt": "  "})).is_err());
        let request = parse(&base, &json!({"prompt": "do it", "name": "fix"})).expect("request");
        assert_eq!(request.folder, base);
        assert!(!request.worktree);
        assert_eq!(request.name.as_deref(), Some("fix"));
        assert!(parse(&base, &json!({"prompt": "x", "path": "missing"})).is_err());
    }
}
