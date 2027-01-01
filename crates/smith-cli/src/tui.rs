//! `smith` with no command: the interactive terminal UI. Before the chat it may ask two things: whether to trust
//! the project's config (when it sets things an untrusted project can't), and which model to use (when none is
//! set up).

use std::io::{self, IsTerminal};
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use smith_config::{Config, LoadOptions, LoadedConfig, TrustStore};
use smith_tui::{Choice, Picker, SecretInput, Tui};

use crate::hosted::{self, Hosted};
use crate::models::{self, Found, KeyFrom, NewProvider};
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
    let loaded = crate::setup::load_config(opts)?;
    let mut tui = Tui::start()?;

    if let Some(review) = trust_review(&loaded)? {
        match tui.pick(review.picker())? {
            Some((0, _)) => trust(&loaded, &review)?,
            Some((1, _)) => {}
            _ => return Ok(ExitCode::SUCCESS),
        }
    }

    let loaded = crate::setup::load_config(opts)?;
    if let Some(problem) = model_problem(&loaded.config)
        && !choose_model(&mut tui, opts, &loaded, &problem)?
    {
        drop(tui);
        eprintln!("smith: {problem}; nothing was changed");
        return Ok(ExitCode::SUCCESS);
    }

    tui.set_notifications(loaded.config.notifications);
    tui.set_history_path(
        loaded
            .config
            .sessions
            .save
            .then(crate::setup::state_dir)
            .flatten()
            .map(|dir| dir.join("history.jsonl")),
    );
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
            let latest = smith_core::SessionHost::saved_sessions(&*models)
                .into_iter()
                .next();
            if latest.is_none() {
                notices.push("no saved conversation to continue in this workspace".into());
            }
            latest.map(|s| s.id)
        }
    };
    let (level, plan_providers) = {
        let config = smith_util::lock(&models.config);
        let on_plan = config.providers.iter().filter(|(_, p)| p.uses_chatgpt());
        (
            config.level,
            on_plan.map(|(name, _)| name.clone()).collect(),
        )
    };
    let status = smith_tui::Status {
        model,
        mode: smith_tui::Mode::Approval(approval),
        level,
        plan_providers,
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
    if smith_util::sha256_hex(&bytes) != project.sha256 {
        bail!(
            "{} changed while smith started; try again",
            project.file.display()
        );
    }
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if text.len() > REVIEW_BYTES {
        let cut = smith_util::floor_char_boundary(&text, REVIEW_BYTES);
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

/// A line of the first-run picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SetupPick {
    /// The model found at this index.
    Model(usize),
    /// Sign in with ChatGPT, to use its plan.
    ChatGpt,
    /// Paste an API key for a hosted provider.
    Key(Hosted),
    /// A cloud or a gateway: [`crate::add_provider`].
    Other,
    /// Look for local models again, after starting a server.
    LookAgain,
}

/// The first-run picker's lines: the models found, then a hosted provider for each one the config hasn't got,
/// then looking again.
fn setup_choices(config: &Config, found: &[Found], chatgpt: bool) -> Vec<(SetupPick, Choice)> {
    let mut lines: Vec<(SetupPick, Choice)> = found
        .iter()
        .enumerate()
        .map(|(i, f)| (SetupPick::Model(i), Choice::new(&f.id, &f.detail)))
        .collect();
    if chatgpt {
        lines.push((
            SetupPick::ChatGpt,
            Choice::new("Continue with ChatGPT", "use your ChatGPT plan, no API key"),
        ));
    }
    for hosted in Hosted::ALL {
        if !config.providers.contains_key(hosted.name()) {
            lines.push((
                SetupPick::Key(hosted),
                Choice::new(
                    format!("{} API key…", hosted.label()),
                    "paste a key to use its models",
                ),
            ));
        }
    }
    lines.push((
        SetupPick::Other,
        Choice::new(
            "Another provider…",
            "Bedrock, Vertex AI, Azure, a company gateway",
        ),
    ));
    lines.push((
        SetupPick::LookAgain,
        Choice::new("Look again", "after starting Ollama or LM Studio"),
    ));
    lines
}

/// What came of saving a choice.
enum Saved {
    Yes,
    /// The user went back to the list.
    Back,
}

/// Lets the user pick a model, found on this machine or through an API key they paste, and saves it in the user
/// config. `false`: they quit.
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
    loop {
        tui.message("Looking for models: Ollama, LM Studio, API keys…")?;
        let found: Vec<Found> = tui.block_on(models::find(&loaded.config));
        // Not offered when the plan's models are in the list already, or where it can't be used.
        let on_plan = |f: &Found| crate::signin::on_plan(&loaded.config, &f.id);
        let chatgpt = loaded
            .config
            .providers
            .get(smith_config::CHATGPT_PROVIDER)
            .is_some_and(smith_config::ProviderConfig::uses_chatgpt)
            && !found.iter().any(on_plan)
            && crate::signin::client_for_requests().is_ok();
        let lines = setup_choices(&loaded.config, &found, chatgpt);
        let body = if found.is_empty() {
            format!(
                "Smith can't start: {problem}, and it found no models on this machine.\n\nUse a hosted model with \
                 your ChatGPT plan or an API key, or start Ollama or LM Studio with a model downloaded and look again. The choice is \
                 saved in {}; /model switches later.",
                path.display()
            )
        } else {
            format!(
                "Smith can't start: {problem}.\n\nPick a model, or use a hosted one with your ChatGPT plan or an API key. It is saved as \
                 default_model in {}; /model switches later. Local models need their server running (Ollama, LM \
                 Studio).",
                path.display()
            )
        };
        let choices = lines.iter().map(|(_, c)| c.clone()).collect();
        let Some((index, _)) =
            tui.pick(Picker::new("Choose a model", body, choices).with_filter())?
        else {
            return Ok(false);
        };
        let (chosen, key) = match lines[index].0 {
            SetupPick::Model(i) => (found[i].clone(), None),
            SetupPick::LookAgain => continue,
            SetupPick::Other => {
                let keys = crate::add_provider::Keyring;
                let config = &loaded.config;
                let added = tui.with_dialogs(async |ui| {
                    crate::add_provider::add(ui, config, &path, &keys).await
                });
                let problem = match added {
                    Ok(None) => continue,
                    Ok(Some(added)) => {
                        let chosen = Found {
                            id: added.id(),
                            detail: String::new(),
                            context_window: None,
                            new_provider: None,
                            loaded: false,
                        };
                        models::save_default(&path, &chosen)?;
                        return Ok(true);
                    }
                    Err(e) => format!("{e:#}"),
                };
                tui.pick(Picker::new(
                    "Couldn't add the provider",
                    problem,
                    vec![Choice::new("Back", "")],
                ))?;
                continue;
            }
            SetupPick::ChatGpt => match sign_in(tui)? {
                Some(chosen) => (chosen, None),
                None => continue,
            },
            SetupPick::Key(hosted) => match ask_key(tui, hosted)? {
                Some((chosen, key)) => (chosen, Some((hosted, key))),
                None => continue,
            },
        };
        match save_choice(tui, opts, &path, &chosen, key)? {
            Saved::Yes => return Ok(true),
            Saved::Back => {}
        }
    }
}

/// Signs in with ChatGPT and lets the user pick one of the plan's models. `None`: they went back.
fn sign_in(tui: &mut Tui) -> Result<Option<Found>> {
    use crate::signin::{BROWSER_WAIT, FIRST_USE, PRIVACY, as_whom, client_for_requests};
    let notice = Picker::new(
        "Continue with ChatGPT",
        PRIVACY,
        vec![
            Choice::new("Continue with ChatGPT", "opens your browser"),
            Choice::new("Back", ""),
        ],
    );
    if tui.pick(notice)? != Some((0, false)) {
        return Ok(None);
    }
    let client = client_for_requests()?;
    let waiting = Picker::new(
        "Sign in in your browser",
        "Smith goes on when you're done there. If the browser didn't open, go back and run `smith login chatgpt` in \
         a terminal: it prints the address.",
        vec![Choice::new("Cancel", "")],
    );
    let work = async {
        let account = client.login(crate::open_browser, BROWSER_WAIT).await?;
        Ok::<_, smith_oauth::chatgpt::Error>((account, client.models().await?))
    };
    let Ok(done) = tui.pick_or(waiting, work)? else {
        return Ok(None);
    };
    let problem = match done {
        Ok((account, models)) if !models.is_empty() => {
            let choices = models
                .iter()
                .map(|(model, label)| Choice::new(model, label))
                .collect();
            let picker = Picker::new(
                "Choose a model",
                format!(
                    "{FIRST_USE} (signed in{}). /model switches later.",
                    as_whom(&account)
                ),
                choices,
            )
            .with_filter();
            let Some((index, _)) = tui.pick(picker)? else {
                return Ok(None);
            };
            let (model, label) = &models[index];
            return Ok(Some(Found {
                id: format!("{}/{model}", smith_config::CHATGPT_PROVIDER),
                detail: label.clone(),
                context_window: None,
                new_provider: None,
                loaded: false,
            }));
        }
        Ok(_) => "You're signed in, but OpenAI lists no models for your plan.".to_owned(),
        Err(e) => e.to_string(),
    };
    tui.pick(Picker::new(
        "Signing in didn't work",
        problem,
        vec![Choice::new("Back", "")],
    ))?;
    Ok(None)
}

/// Asks for an API key for `hosted`, checks it by listing the provider's models, and lets the user pick one.
/// `None`: they went back.
fn ask_key(tui: &mut Tui, hosted: Hosted) -> Result<Option<(Found, String)>> {
    let label = hosted.label();
    loop {
        let input = SecretInput::new(
            format!("{label} API key"),
            format!(
                "Paste an API key for {label}. You can make one at {}.\n\nSmith checks it with {label}, then keeps \
                 it in the OS keyring (as keyring:{}); the config file only names it. Use of hosted models is \
                 billed to the key's account.",
                hosted.keys_page(),
                hosted.name()
            ),
        );
        let Some(key) = tui.ask_secret(input)? else {
            return Ok(None);
        };
        tui.message(&format!("Checking the key with {label}…"))?;
        match tui.block_on(hosted::list(hosted, &key)) {
            Ok(listed) => {
                let choices = listed
                    .iter()
                    .map(|(model, detail)| Choice::new(model, detail))
                    .collect();
                let picker = Picker::new(
                    format!("Choose a {label} model"),
                    "The key works. Pick a model; /model switches later.",
                    choices,
                )
                .with_filter();
                let Some((index, _)) = tui.pick(picker)? else {
                    return Ok(None);
                };
                let (model, detail) = &listed[index];
                let chosen = Found {
                    id: format!("{}/{model}", hosted.name()),
                    detail: detail.clone(),
                    context_window: None,
                    new_provider: Some(NewProvider::Hosted(hosted, KeyFrom::Keyring)),
                    loaded: false,
                };
                return Ok(Some((chosen, key)));
            }
            Err(e) => {
                let picker = Picker::new(
                    "The key didn't work",
                    e,
                    vec![Choice::new("Try again", ""), Choice::new("Back", "")],
                );
                if tui.pick(picker)? != Some((0, false)) {
                    return Ok(None);
                }
            }
        }
    }
}

/// Shows the config that `chosen` makes and, if the user agrees, stores `key` in the keyring and saves it.
fn save_choice(
    tui: &mut Tui,
    opts: &LoadOptions,
    path: &std::path::Path,
    chosen: &Found,
    key: Option<(Hosted, String)>,
) -> Result<Saved> {
    let (existing, existed) = match std::fs::read_to_string(path) {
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
    if let Some((hosted, _)) = &key {
        body.push_str(&format!(
            "\nThe key goes in the OS keyring as keyring:{}.",
            hosted.name()
        ));
    }
    let confirm = Picker::new(
        "Save this config?",
        body,
        vec![Choice::new("Save and start", ""), Choice::new("Back", "")],
    );
    if tui.pick(confirm)? != Some((0, false)) {
        return Ok(Saved::Back);
    }
    if let Some((hosted, key)) = &key
        && let Err(e) = smith_config::keyring::set(hosted.name(), key)
    {
        let vars = hosted.env_vars().join(" or ");
        let picker = Picker::new(
            "Couldn't store the key",
            format!(
                "The OS keyring didn't take the key: {e}.\n\nNothing was saved. Instead, set {vars} in your shell \
                 and start smith again: it then offers {}'s models.",
                hosted.label()
            ),
            vec![Choice::new("Back", "")],
        );
        tui.pick(picker)?;
        return Ok(Saved::Back);
    }
    models::save_default(path, chosen)?;
    // A config that doesn't load is put back the way it was.
    if let Err(e) = crate::setup::load_config(opts) {
        if !existed {
            let _ = std::fs::remove_file(path);
        } else {
            models::write_config(path, &existing)?;
        }
        return Err(e).context("the saved config didn't load, so it was put back");
    }
    Ok(Saved::Yes)
}

/// `/Users/me/src/app` → `~/src/app`.
pub(crate) fn shorten_home(path: &str) -> String {
    let home = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE"));
    match home {
        Ok(home) if !home.is_empty() => shorten(path, Path::new(&home)),
        _ => path.to_owned(),
    }
}

fn shorten(path: &str, home: &Path) -> String {
    match Path::new(path).strip_prefix(home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Ok(rest) => Path::new("~").join(rest).display().to_string(),
        Err(_) => path.to_owned(),
    }
}

#[cfg(all(test, unix))]
mod shorten_tests {
    use super::*;

    #[test]
    fn only_paths_in_the_home_directory_are_shortened() {
        let home = Path::new("/Users/alice");
        assert_eq!(shorten("/Users/alice/src/app", home), "~/src/app");
        assert_eq!(shorten("/Users/alice", home), "~");
        assert_eq!(shorten("/Users/alice2/app", home), "/Users/alice2/app");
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

    #[test]
    fn with_nothing_found_the_picker_still_offers_api_keys() {
        let config = Config::default();
        let picks: Vec<SetupPick> = setup_choices(&config, &[], true)
            .into_iter()
            .map(|(p, _)| p)
            .collect();
        assert_eq!(
            picks,
            [
                SetupPick::ChatGpt,
                SetupPick::Key(Hosted::Anthropic),
                SetupPick::Key(Hosted::Openai),
                SetupPick::Key(Hosted::Gemini),
                SetupPick::Other,
                SetupPick::LookAgain
            ]
        );

        let mut config = Config::default();
        config.providers.insert(
            "openai".into(),
            NewProvider::Hosted(Hosted::Openai, KeyFrom::Keyring).config(),
        );
        let found = [Found {
            id: "ollama/qwen3".into(),
            detail: "loaded".into(),
            context_window: None,
            new_provider: None,
            loaded: true,
        }];
        let lines = setup_choices(&config, &found, false);
        assert_eq!(lines[0].0, SetupPick::Model(0));
        assert_eq!(lines[0].1.label, "ollama/qwen3");
        assert!(
            !lines
                .iter()
                .any(|(p, _)| *p == SetupPick::Key(Hosted::Openai)),
            "OpenAI is already set up"
        );
    }
}
