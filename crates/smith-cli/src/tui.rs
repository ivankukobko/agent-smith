//! `smith` with no command: the interactive terminal UI. Before the chat it may ask two things: whether to trust
//! the project's config (when it sets things an untrusted project can't), and which model to use (when none is
//! set up).

use std::io::{self, IsTerminal};
use std::process::ExitCode;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use smith_config::{Config, LoadOptions, LoadedConfig, TrustStore};
use smith_tui::{Choice, Picker, Tui};

use crate::models::{self, Found};
use crate::setup::{Built, build_session};

/// The most of a project config shown for review.
const REVIEW_BYTES: usize = 8 * 1024;

/// Which saved conversation to start with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Resume {
    No,
    Latest,
    Id(String),
}

pub(crate) fn run(opts: &LoadOptions, resume: Resume) -> Result<ExitCode> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        bail!("the interactive UI needs a terminal; for scripts and pipes use `smith exec`");
    }
    // Errors before the terminal is taken over print normally.
    let loaded = smith_config::load(opts)?;
    let mut tui = Tui::start()?;

    if let Some(review) = trust_review(&loaded)? {
        match tui.pick(review.picker())? {
            Some((0, _)) => trust(&loaded, &review)?,
            Some((1, _)) => {}
            _ => return Ok(ExitCode::SUCCESS),
        }
    }

    let loaded = smith_config::load(opts)?;
    if let Some(problem) = model_problem(&loaded.config)
        && !choose_model(&mut tui, opts, &loaded, &problem)?
    {
        drop(tui);
        eprintln!("smith: {problem}; nothing was changed");
        return Ok(ExitCode::SUCCESS);
    }

    tui.set_notifications(loaded.config.notifications);
    tui.message("Starting…")?;
    let (approver, approvals) = smith_tui::approvals();
    let Built {
        session,
        model,
        approval,
        root,
        mut notices,
        models,
    } = build_session(opts, approver, None, Vec::new())?;
    let resume = match resume {
        Resume::No => None,
        Resume::Id(id) => Some(id),
        Resume::Latest => {
            let latest = smith_tui::Host::saved_sessions(&*models).into_iter().next();
            if latest.is_none() {
                notices.push("no saved conversation to continue in this workspace".into());
            }
            latest.map(|s| s.id)
        }
    };
    let status = smith_tui::Status {
        model,
        mode: smith_tui::Mode::Approval(approval),
        root: shorten_home(&root.display().to_string()),
        effort: session.config().effort,
        ..smith_tui::Status::default()
    };
    let models: Arc<dyn smith_tui::Host> = models;
    tui.run(session, approvals, Some(models), status, notices, resume)?;
    Ok(ExitCode::SUCCESS)
}

/// What an untrusted project config would change, to show before trusting it.
struct Review {
    file: String,
    keys: Vec<String>,
    /// The file as it was hashed by the load: what gets pinned is what the user read.
    text: String,
    sha256: String,
}

impl Review {
    fn picker(&self) -> Picker {
        let mut body = format!(
            "{} sets things an untrusted project can't: {}.\n\nTrust it only if you trust where this repository \
             came from. Smith pins the file's current contents, and asks again if it changes.\n\n",
            self.file,
            self.keys.join(", ")
        );
        body.push_str(&self.text);
        Picker::new(
            "Trust this project?",
            body,
            vec![
                Choice::new("Trust it", "apply these settings"),
                Choice::new("Not now", "start without them"),
                Choice::new("Quit", ""),
            ],
        )
        .selecting(1)
    }
}

fn trust_review(loaded: &LoadedConfig) -> Result<Option<Review>> {
    let Some(project) = &loaded.project else {
        return Ok(None);
    };
    if project.trusted || loaded.ignored_project_keys.is_empty() {
        return Ok(None);
    }
    let bytes = std::fs::read(&project.file)
        .with_context(|| format!("cannot read {}", project.file.display()))?;
    if smith_config::sha256_hex(&bytes) != project.sha256 {
        bail!(
            "{} changed while smith started; try again",
            project.file.display()
        );
    }
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if text.len() > REVIEW_BYTES {
        let mut cut = REVIEW_BYTES;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
        text.push_str("\n… (cut; read the whole file before trusting it)");
    }
    Ok(Some(Review {
        file: project.file.display().to_string(),
        keys: loaded.ignored_project_keys.clone(),
        text,
        sha256: project.sha256.clone(),
    }))
}

fn trust(loaded: &LoadedConfig, review: &Review) -> Result<()> {
    let (Some(project), Some(store_path)) = (&loaded.project, loaded.trust_file()) else {
        bail!("no user config directory to record trust in (set HOME or AGENT_SMITH_CONFIG_DIR)");
    };
    let mut store = TrustStore::load(&store_path)?;
    store.trust(&project.root, &review.sha256);
    store.save(&store_path)?;
    Ok(())
}

/// Why the config can't start a session, when it's the model's fault.
fn model_problem(config: &Config) -> Option<String> {
    let Some(model) = &config.default_model else {
        return Some("no model is set up yet".into());
    };
    let Some((provider, _)) = model.split_once('/') else {
        return Some(format!(
            "default_model {model:?} must look like <provider>/<model>"
        ));
    };
    (!config.providers.contains_key(provider)).then(|| {
        format!("default_model {model:?} uses provider {provider:?}, which isn't configured")
    })
}

/// Lets the user pick a model and saves it in the user config. `false`: they cancelled.
fn choose_model(
    tui: &mut Tui,
    opts: &LoadOptions,
    loaded: &LoadedConfig,
    problem: &str,
) -> Result<bool> {
    let Some(user_dir) = &opts.user_dir else {
        bail!(
            "{problem}, and there is no user config directory to save one in (set HOME or AGENT_SMITH_CONFIG_DIR)"
        );
    };
    let path = user_dir.join(smith_config::CONFIG_FILE);
    tui.message("Looking for models: Ollama, LM Studio, API keys…")?;
    let found: Vec<Found> = tui.block_on(models::find(&loaded.config, &opts.env));
    if found.is_empty() {
        bail!(
            "{problem}, and no models were found: start Ollama or LM Studio, set ANTHROPIC_API_KEY, or set \
             default_model in {}",
            path.display()
        );
    }
    let body = format!(
        "Smith can't start: {problem}.\n\nPick a model. It is saved as default_model in {}; /model switches \
         later. Local models need their server running (Ollama, LM Studio).",
        path.display()
    );
    let choices = found
        .iter()
        .map(|f| Choice::new(&f.id, &f.detail))
        .collect();
    let Some((index, _)) = tui.pick(Picker::new("Choose a model", body, choices))? else {
        return Ok(false);
    };
    let chosen = &found[index];
    let (existing, existed) = match std::fs::read_to_string(&path) {
        Ok(text) => (text, true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (String::new(), false),
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
    };
    let text = models::with_default_model(&existing, chosen)?;
    let mut body = format!("{}:\n\n{text}", path.display());
    if chosen.context_window.is_none() && chosen.id.starts_with("lmstudio/") {
        body.push_str(
            "\nThe model isn't loaded, so its context window is unknown. Load it with a large one, e.g.\n  \
             lms load <model> --context-length 16384\nand set context_window to match.",
        );
    }
    let confirm = Picker::new(
        "Save this config?",
        body,
        vec![Choice::new("Save and start", ""), Choice::new("Cancel", "")],
    );
    if tui.pick(confirm)? != Some((0, false)) {
        return Ok(false);
    }
    models::save_default(&path, chosen)?;
    // A config that doesn't load is put back the way it was.
    if let Err(e) = smith_config::load(opts) {
        if !existed {
            let _ = std::fs::remove_file(&path);
        } else {
            models::write_config(&path, &existing)?;
        }
        return Err(e).context("the saved config didn't load, so it was put back");
    }
    Ok(true)
}

/// `/Users/me/src/app` → `~/src/app`.
fn shorten_home(path: &str) -> String {
    let home = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE"));
    match home {
        Ok(home) if !home.is_empty() && path.starts_with(&home) => {
            format!("~{}", &path[home.len()..])
        }
        _ => path.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_problems() {
        let mut config = Config::default();
        assert_eq!(
            model_problem(&config).as_deref(),
            Some("no model is set up yet")
        );
        config.default_model = Some("ollama/qwen".into());
        assert_eq!(model_problem(&config), None);
        config.default_model = Some("lmstudio/gemma".into());
        assert!(model_problem(&config).is_some_and(|p| p.contains("isn't configured")));
        config.default_model = Some("gemma".into());
        assert!(model_problem(&config).is_some_and(|p| p.contains("<provider>/<model>")));
    }
}
