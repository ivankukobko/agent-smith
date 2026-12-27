//! TUI [`Host`] implementation for switching models, sessions, and worktrees.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures_util::future::BoxFuture;
use smith_config::Config;
use smith_core::{Session, SessionConfig, SessionInfo, SessionStore, resolve_folder};
use smith_tui::{Choice, Mode, Server};

use super::{Found, context_probe, find, reload_model, save_default, server_status};

/// `/model` in the TUI: lists what [`find`] finds, and points the session at the chosen model.
pub(crate) struct Switcher {
    /// The loaded config; providers found on the way (LM Studio, Anthropic) are added here for the session.
    pub config: Mutex<Config>,
    pub user_file: Option<PathBuf>,
    /// The mode and model the session is in, for its system prompt.
    pub mode: Mutex<Mode>,
    pub model: Mutex<String>,
    pub tool_names: Vec<String>,
    pub sandbox_note: Option<String>,
    pub sandbox: Option<Arc<smith_sandbox::Sandbox>>,
    /// What the last listing found.
    pub found: Arc<Mutex<Vec<Found>>>,
    /// Where conversations are saved; `None` when saving is off or there's no state directory.
    pub sessions: Option<SessionStore>,
    /// The conversation being saved to: its id and when it started.
    pub conversation: Mutex<(String, u64)>,
    /// What the session was loaded from, to load it again in a worktree.
    pub load: smith_config::LoadOptions,
    /// The session's workspace root.
    pub root: PathBuf,
    /// The git worktree the session works in, when it is one of smith's.
    pub worktree: Option<crate::worktree::Worktree>,
}

/// Told to the model in a worktree chat.
const WORKTREE_NOTE: &str = "\n\nThis workspace is a git worktree of its own, on a branch for this conversation; \
other conversations work in the main checkout. You can't commit here (the repository's .git is outside your \
sandbox): leave the changes uncommitted, and the user commits them.";

/// A new conversation's id and start time.
pub(crate) fn new_conversation() -> (String, u64) {
    (SessionStore::new_id(), smith_core::unix_now())
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Switcher {
    /// The same settings, for another chat: its own mode, model and conversation from here on.
    fn copy(&self) -> Self {
        Self {
            config: Mutex::new(lock(&self.config).clone()),
            user_file: self.user_file.clone(),
            mode: Mutex::new(*lock(&self.mode)),
            model: Mutex::new(lock(&self.model).clone()),
            tool_names: self.tool_names.clone(),
            sandbox_note: self.sandbox_note.clone(),
            sandbox: self.sandbox.clone(),
            found: self.found.clone(),
            sessions: self.sessions.clone(),
            conversation: Mutex::new(new_conversation()),
            load: self.load.clone(),
            root: self.root.clone(),
            worktree: self.worktree.clone(),
        }
    }

    fn found(&self, id: &str) -> Option<Found> {
        lock(&self.found).iter().find(|f| f.id == id).cloned()
    }

    /// The system prompt for `model` in the current mode.
    fn prompt(&self, session: &Session, model: &str) -> String {
        let mode = *lock(&self.mode);
        let names: Vec<&str> = self.tool_names.iter().map(String::as_str).collect();
        let mut prompt =
            smith_core::system_prompt(session.workspace(), mode.approval(), &names, model);
        prompt.extend(self.sandbox_note.clone());
        if mode == Mode::Plan {
            prompt.push_str(smith_core::PLAN_MODE);
        }
        prompt
    }
}

impl smith_tui::Host for Switcher {
    fn models(&self) -> BoxFuture<'static, Vec<Choice>> {
        let config = lock(&self.config).clone();
        let found = self.found.clone();
        Box::pin(async move {
            let list = find(&config).await;
            let choices = list.iter().map(|f| Choice::new(&f.id, &f.detail)).collect();
            *lock(&found) = list;
            choices
        })
    }

    fn switch_model(&self, id: &str, session: &mut Session) -> Result<(), String> {
        let found = self.found(id);
        let provider = id
            .split_once('/')
            .map(|(p, _)| p)
            .ok_or_else(|| format!("{id} isn't <provider>/<model>"))?;
        let setup = {
            let mut config = lock(&self.config);
            if !config.providers.contains_key(provider)
                && let Some(new) = found.as_ref().and_then(|f| f.new_provider)
            {
                config.providers.insert(new.name().to_owned(), new.config());
            }
            crate::setup::model_setup(&config, id, found.and_then(|f| f.context_window))
                .map_err(|e| format!("{e:#}"))?
        };
        let system_prompt = self.prompt(session, id);
        let limits = session.config().limits.clone();
        session.switch_model(
            setup.provider,
            SessionConfig {
                model: setup.model,
                system_prompt,
                limits,
                max_output_tokens: setup.max_output_tokens,
                context_window: Some(setup.context_window),
                price: setup.price,
                effort: setup.effort,
                auto_compact_at: setup.auto_compact_at,
                compact_when_full: setup.compact_when_full,
                pack: setup.pack,
                fresh_steps: setup.fresh_steps,
            },
        );
        if let Some(probe) = context_probe(&lock(&self.config), id, setup.configured_context) {
            session.set_context_probe(probe, setup.configured_context);
        }
        *lock(&self.model) = id.to_owned();
        Ok(())
    }

    fn save_default_model(&self, id: &str) -> Result<String, String> {
        let Some(path) = &self.user_file else {
            return Err(
                "there is no user config directory (set HOME or AGENT_SMITH_CONFIG_DIR)".into(),
            );
        };
        let found = self.found(id).unwrap_or_else(|| Found {
            id: id.to_owned(),
            detail: String::new(),
            context_window: None,
            new_provider: None,
            loaded: false,
        });
        save_default(path, &found).map_err(|e| format!("{e:#}"))?;
        Ok(format!("saved as default_model in {}", path.display()))
    }

    fn diff(&self, session: &Session) -> Result<String, String> {
        crate::gitdiff::workspace_diff(
            session.workspace().root(),
            Some(session.workspace().guard()),
            self.sandbox.as_deref(),
        )
    }

    fn save_session(&self, session: &Session) -> Result<(), String> {
        let Some(store) = &self.sessions else {
            return Ok(());
        };
        let (id, created) = lock(&self.conversation).clone();
        let model = lock(&self.model).clone();
        store
            .save(
                &id,
                created,
                &model,
                session.messages(),
                session.prompt_marks(),
                session.context_view(),
            )
            .map_err(|e| format!("{}: {e}", store.dir().display()))
    }

    fn delete_session(&self, id: &str) -> Result<(), String> {
        let Some(store) = &self.sessions else {
            return Err("saving conversations is off, so there are none to delete".into());
        };
        match store.delete(id) {
            Ok(true) => Ok(()),
            Ok(false) => Err("there is no saved conversation with that id".into()),
            Err(e) => Err(e.to_string()),
        }
    }

    fn saved_sessions(&self) -> Vec<SessionInfo> {
        self.sessions
            .as_ref()
            .map(SessionStore::list)
            .unwrap_or_default()
    }

    fn resume_session(&self, id: &str, session: &mut Session) -> Result<String, String> {
        let Some(store) = &self.sessions else {
            return Err(
                "saving conversations is off ([sessions] save = false) or there is no state directory"
                    .into(),
            );
        };
        let saved = store.load(id).map_err(|e| e.to_string())?;
        session.restore(saved.messages, saved.marks);
        *lock(&self.conversation) = (saved.id, saved.created);
        let model = lock(&self.model).clone();
        // What was sent fits the model it was made for.
        if saved.model == model {
            session.restore_view(saved.view);
        }
        let used = if saved.model == model {
            String::new()
        } else {
            format!(" (saved with {}; continuing with {model})", saved.model)
        };
        Ok(format!(
            "resumed \"{}\"{used}; the files are as they are now, not as they were then",
            saved.title
        ))
    }

    fn new_session(&self) {
        *lock(&self.conversation) = new_conversation();
    }

    fn conversation(&self) -> Option<String> {
        self.sessions
            .as_ref()
            .map(|_| lock(&self.conversation).0.clone())
    }

    fn fork(&self) -> Option<Arc<dyn smith_tui::Host>> {
        Some(Arc::new(self.copy()))
    }

    fn worktree_chat(
        &self,
        name: Option<String>,
        repo: Option<String>,
        approver: Arc<dyn smith_core::Approver>,
    ) -> BoxFuture<'static, Result<Box<smith_tui::NewChat>, String>> {
        let load = self.load.clone();
        let root = self.root.clone();
        // From a worktree chat, another worktree of the same repository.
        let from = match &self.worktree {
            Some(w) => w
                .main
                .join(w.workspace.strip_prefix(&w.path).unwrap_or(Path::new(""))),
            None => self.root.clone(),
        };
        let config = lock(&self.config).clone();
        let found = lock(&self.found).clone();
        let model = lock(&self.model).clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                // A repository the user named is another project: it gets its own configuration.
                let (from, foreign) = match repo {
                    Some(repo) => (resolve_folder(&root, &repo)?, true),
                    None => (from, false),
                };
                let opener = Opener {
                    config,
                    found,
                    model,
                };
                open_worktree_chat(&load, &from, foreign, name, approver, opener)
            })
            .await
            .map_err(|e| e.to_string())?
        })
    }

    fn max_child_sessions(&self) -> usize {
        lock(&self.config).max_child_sessions
    }

    fn open_workspace(
        &self,
        path: String,
        approver: Arc<dyn smith_core::Approver>,
    ) -> BoxFuture<'static, Result<Box<smith_tui::NewChat>, String>> {
        let load = self.load.clone();
        let root = self.root.clone();
        let found = lock(&self.found).clone();
        let model = lock(&self.model).clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let folder = resolve_folder(&root, &path)?;
                open_project_chat(&load, &folder, approver, found, &model)
            })
            .await
            .map_err(|e| e.to_string())?
        })
    }

    fn worktree(
        &self,
        command: smith_tui::WorktreeCommand,
    ) -> BoxFuture<'static, Result<(String, bool), String>> {
        use smith_tui::WorktreeCommand;
        let (worktree, root) = (self.worktree.clone(), self.root.clone());
        let user_dir = self.load.user_dir.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || match (command, worktree) {
                (WorktreeCommand::Status, Some(w)) => Ok((w.describe(), false)),
                (WorktreeCommand::Status, None) => {
                    let listed = crate::setup::state_dir()
                        .map(|state| crate::worktree::list(&root, &state))
                        .unwrap_or_default();
                    let list: Vec<String> = listed
                        .iter()
                        .map(|(path, branch)| format!("  {branch}  {}", path.display()))
                        .collect();
                    let have = if list.is_empty() {
                        "smith has no worktrees of this repository".to_owned()
                    } else {
                        format!(
                            "smith's worktrees of this repository (cd there and run smith to continue in one):\n{}",
                            list.join("\n")
                        )
                    };
                    Ok((
                        format!(
                            "this chat works in the main checkout; /worktree new [name] opens a chat in a new worktree\n{have}"
                        ),
                        false,
                    ))
                }
                (WorktreeCommand::Commit(message), Some(w)) => {
                    w.commit(&message).map(|t| (t, false))
                }
                (WorktreeCommand::Remove { force }, Some(w)) => {
                    let text = w.remove(force)?;
                    crate::worktree::drop_trust(user_dir.as_deref(), &w);
                    Ok((text, true))
                }
                (_, None) => Err(
                    "this chat isn't in a worktree: /worktree new [name] opens one".to_owned(),
                ),
            })
            .await
            .map_err(|e| e.to_string())?
        })
    }

    fn server_check_every(&self) -> Option<Duration> {
        let secs = lock(&self.config).server.check_every;
        (secs > 0).then(|| Duration::from_secs(secs))
    }

    fn server(&self) -> BoxFuture<'static, Option<Result<Server, String>>> {
        let config = lock(&self.config).clone();
        let id = lock(&self.model).clone();
        Box::pin(async move { server_status(&config, &id).await })
    }

    fn reload_model(
        &self,
        tokens: Option<u64>,
    ) -> BoxFuture<'static, Result<(u64, String), String>> {
        let config = lock(&self.config).clone();
        let id = lock(&self.model).clone();
        Box::pin(async move { reload_model(&config, &id, tokens).await })
    }

    fn set_mode(&self, mode: Mode, session: &mut Session) -> Result<(), String> {
        *lock(&self.mode) = mode;
        let model = lock(&self.model).clone();
        let prompt = self.prompt(session, &model);
        session.set_approval(mode.approval(), prompt);
        Ok(())
    }
}

/// What the chat a new one is opened from has: its configuration (providers found on the way included), the
/// models found, and the one it uses.
struct Opener {
    config: Config,
    found: Vec<Found>,
    model: String,
}

/// Makes a worktree of the repository `from` is in and a session there, on the model the opening chat uses
/// (`config` and `found` are its, with providers it found along the way).
fn open_worktree_chat(
    load: &smith_config::LoadOptions,
    from: &Path,
    foreign: bool,
    name: Option<String>,
    approver: Arc<dyn smith_core::Approver>,
    opener: Opener,
) -> Result<Box<smith_tui::NewChat>, String> {
    let Opener {
        config,
        found,
        model,
    } = opener;
    let model = model.as_str();
    let state = crate::setup::state_dir()
        .ok_or("no state directory for worktrees (set HOME or AGENT_SMITH_STATE_DIR)")?;
    let worktree = crate::worktree::create(from, &state, name.as_deref())?;
    crate::worktree::carry_trust(load.user_dir.as_deref(), from, &worktree.workspace);
    let mut opts = load.clone();
    opts.cwd = worktree.workspace.clone();
    let unset = found.iter().find(|f| f.id == model);
    let built = match crate::setup::build_session_with(&opts, approver, None, Vec::new(), unset) {
        Ok(built) => built,
        Err(e) => {
            let _ = worktree.remove(true);
            crate::worktree::drop_trust(load.user_dir.as_deref(), &worktree);
            return Err(format!("can't start a chat in the worktree: {e:#}"));
        }
    };
    let crate::setup::Built {
        mut session,
        models,
        notices,
        ..
    } = built;
    let mut host = models.copy();
    // The same project: the opening chat's settings carry over, providers it found on the way included. Another
    // repository keeps what its own configuration says.
    if !foreign {
        *lock(&host.config) = config;
    }
    host.found = Arc::new(Mutex::new(found));
    host.sandbox_note = Some(host.sandbox_note.unwrap_or_default() + WORKTREE_NOTE);
    host.worktree = Some(worktree.clone());
    let mut told = vec![format!(
        "a new chat in its own git worktree, on branch {}: {}\nit starts from the last commit (uncommitted changes in \
         the main checkout aren't in it); /worktree shows its changes, /worktree commit commits them",
        worktree.branch,
        worktree.path.display()
    )];
    if !foreign
        && *lock(&host.model) != model
        && let Err(e) = smith_tui::Host::switch_model(&host, model, &mut session)
    {
        told.push(format!("still on {}: {e}", lock(&host.model)));
    }
    told.extend(notices);
    let status = foreign.then(|| status_of(&host, &session));
    Ok(Box::new(smith_tui::NewChat {
        session,
        host: Some(Arc::new(host)),
        name: Some(worktree.name),
        notices: told,
        status,
    }))
}

/// Makes a session in the project folder `folder` from that folder's own configuration (its trust, rules,
/// sandbox and model), and not from the chat it is opened from. `found` and `model` are that chat's: they are
/// used only when the folder's configuration names no model.
fn open_project_chat(
    load: &smith_config::LoadOptions,
    folder: &Path,
    approver: Arc<dyn smith_core::Approver>,
    found: Vec<Found>,
    model: &str,
) -> Result<Box<smith_tui::NewChat>, String> {
    let mut opts = load.clone();
    opts.cwd = folder.to_path_buf();
    let unset = found.iter().find(|f| f.id == model);
    let crate::setup::Built {
        session,
        models,
        notices,
        ..
    } = crate::setup::build_session_with(&opts, approver, None, Vec::new(), unset)
        .map_err(|e| format!("can't start a chat in {}: {e:#}", folder.display()))?;
    let mut host = models.copy();
    host.found = Arc::new(Mutex::new(found));
    let status = status_of(&host, &session);
    let root = session.workspace().root().to_path_buf();
    let name = root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty());
    let mut told = vec![format!(
        "a new chat in {}\nit has its own settings, rules and sandbox: model {}; {}",
        root.display(),
        status.model,
        status.mode.describe(),
    )];
    told.extend(notices);
    Ok(Box::new(smith_tui::NewChat {
        session,
        host: Some(Arc::new(host)),
        name,
        notices: told,
        status: Some(status),
    }))
}

/// What the footer shows for a chat on `host`'s project.
fn status_of(host: &Switcher, session: &Session) -> smith_tui::Status {
    smith_tui::Status {
        model: lock(&host.model).clone(),
        mode: *lock(&host.mode),
        root: crate::tui::shorten_home(&session.workspace().root().display().to_string()),
        effort: session.config().effort,
        ..smith_tui::Status::default()
    }
}
