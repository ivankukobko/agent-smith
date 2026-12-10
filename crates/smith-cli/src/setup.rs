//! Building a session from config: shared by `smith exec` and `smith acp`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use smith_config::{ApprovalMode, Config, LoadOptions};
use smith_core::{Approver, Price, Session, SessionConfig};
use smith_policy::Policy;
use smith_providers::{HttpOptions, build_provider};
use smith_tools::{CheckpointStore, Workspace};

const DEFAULT_MAX_OUTPUT_TOKENS: u32 = 8192;

/// A ready session and what it was built from, for status lines.
pub(crate) struct Built {
    pub session: Session,
    /// `provider/model`.
    pub model: String,
    pub approval: ApprovalMode,
    pub root: PathBuf,
    /// What the user should know about how the session was set up (ignored project settings).
    pub notices: Vec<String>,
}

/// Loads config for `opts.cwd` and builds a session in its workspace root.
pub(crate) fn build_session(opts: &LoadOptions, approver: Arc<dyn Approver>) -> Result<Built> {
    let loaded = smith_config::load(opts)?;
    let mut notices: Vec<String> = ignored_notice(&loaded).into_iter().collect();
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
    let context_window = model_info
        .and_then(|m| m.context_window)
        .unwrap_or_else(|| provider_cfg.kind.default_context_window());
    let max_output_tokens = model_info
        .and_then(|m| m.max_output_tokens)
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(DEFAULT_MAX_OUTPUT_TOKENS);

    let root = smith_core::find_workspace_root(&opts.cwd);
    notices.extend(broad_workspace_warning(
        &root,
        smith_policy::home_dir().as_deref(),
    ));
    let policy = Policy::new(&config, smith_policy::home_dir().as_deref())?;
    let workspace = open_workspace(&root, &policy)?;
    if workspace.checkpoints().is_none() {
        notices.push(
            "warning: no state directory (set HOME or AGENT_SMITH_STATE_DIR), so edits can't be undone".into(),
        );
    }
    if config.approval == ApprovalMode::Auto && !policy.sandboxed() {
        notices.push(
            "auto mode: no sandbox is active yet, so commands still ask before they run (edits don't)".into(),
        );
    }
    let tools = smith_tools::default_tools();
    let tool_names: Vec<&str> = tools.iter().map(|t| t.name()).collect();
    let system_prompt = smith_core::system_prompt(&workspace, config.approval, &tool_names);

    let session = Session::new(
        provider,
        tools,
        Arc::new(workspace),
        Arc::new(policy),
        approver,
        SessionConfig {
            model: model.to_owned(),
            system_prompt,
            limits: config.limits.clone(),
            max_output_tokens,
            context_window: Some(context_window),
            price,
        },
    );
    Ok(Built {
        session,
        model: format!("{provider_name}/{model}"),
        approval: config.approval,
        root,
        notices,
    })
}

/// The workspace at `root`, saving checkpoints under the state directory when there is one.
pub(crate) fn open_workspace(root: &Path, policy: &Policy) -> Result<Workspace> {
    let workspace = Workspace::open(root, policy.paths().clone())
        .with_context(|| format!("opening workspace {}", root.display()))?;
    Ok(match checkpoint_store(workspace.root()) {
        Some(store) => workspace.with_checkpoints(store),
        None => workspace,
    })
}

/// Where the checkpoints of the workspace at `root` (canonical) are kept.
pub(crate) fn checkpoint_store(root: &Path) -> Option<CheckpointStore> {
    let state =
        smith_config::default_state_dir(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))?;
    Some(CheckpointStore::new(&state, root))
}

/// Warns when the workspace is the home directory, one of its parents, or a filesystem root: that happens when
/// `smith` starts outside any project (no `.git` or `.agent-smith/` above the current directory), and gives the
/// agent far more to read than the user probably meant.
fn broad_workspace_warning(root: &Path, home: Option<&Path>) -> Option<String> {
    let what = if root.parent().is_none() {
        "a filesystem root"
    } else if home == Some(root) {
        "your home directory"
    } else if home.is_some_and(|h| h.starts_with(root)) {
        "a folder above your home directory"
    } else {
        return None;
    };
    Some(format!(
        "warning: the workspace is {what} ({}), because no .git or .agent-smith/ was found above the current \
         directory. The agent can read everything under it except denied paths. Start smith inside a project \
         folder, or pass -C <project>.",
        root.display()
    ))
}

/// Says which settings of an untrusted project config were ignored, if any.
fn ignored_notice(loaded: &smith_config::LoadedConfig) -> Option<String> {
    let project = loaded.project.as_ref()?;
    if loaded.ignored_project_keys.is_empty() {
        return None;
    }
    Some(format!(
        "ignored settings from the untrusted project config {}: {} (review it, then run `smith trust` to apply them)",
        project.file.display(),
        loaded.ignored_project_keys.join(", ")
    ))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warns_only_for_home_its_parents_and_roots() {
        let home = Path::new("/home/u");
        let warn = |root: &str| broad_workspace_warning(Path::new(root), Some(home));
        assert!(warn("/home/u").is_some_and(|w| w.contains("your home directory")));
        assert!(warn("/home").is_some_and(|w| w.contains("above your home")));
        assert!(warn("/").is_some_and(|w| w.contains("filesystem root")));
        assert_eq!(warn("/home/u/code/app"), None);
        assert_eq!(warn("/tmp/scratch"), None);
        assert!(broad_workspace_warning(Path::new("/"), None).is_some());
    }
}
