//! Which models smith can offer (`/model`, first-run setup), and saving a choice in the user config.
//!
//! Offered: the models in the config; what local OpenAI-compatible servers (Ollama, LM Studio) report; LM Studio
//! on its default port even when it isn't configured; and Anthropic's models when `ANTHROPIC_API_KEY` is set.
//! Local servers are asked only on loopback addresses, with short timeouts.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use futures_util::future::BoxFuture;
use serde_json::Value;
use smith_config::{Config, ProviderConfig, ProviderKind, SecretRef};
use smith_core::{Session, SessionConfig};
use smith_core::{SessionInfo, SessionStore};
use smith_tui::{Choice, LoadedModel, Mode, Server};

const LMSTUDIO_URL: &str = "http://localhost:1234/v1";
const ANTHROPIC_MODELS: [(&str, &str); 3] = [
    ("claude-opus-5-5", "most capable"),
    ("claude-sonnet-5-5", "fast and capable"),
    ("claude-haiku-5-5", "fastest and cheapest"),
];

/// A model to offer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Found {
    /// `provider/model`.
    pub id: String,
    pub detail: String,
    /// What the server has it loaded with, when it says.
    pub context_window: Option<u64>,
    /// The provider to add to the config when it isn't there yet.
    pub new_provider: Option<NewProvider>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NewProvider {
    LmStudio,
    Anthropic,
}

impl NewProvider {
    pub(crate) fn name(self) -> &'static str {
        match self {
            NewProvider::LmStudio => "lmstudio",
            NewProvider::Anthropic => "anthropic",
        }
    }

    pub(crate) fn config(self) -> ProviderConfig {
        match self {
            NewProvider::LmStudio => ProviderConfig {
                kind: ProviderKind::OpenaiCompatible,
                base_url: Some(LMSTUDIO_URL.to_owned()),
                api_key: None,
                models: BTreeMap::new(),
            },
            NewProvider::Anthropic => ProviderConfig {
                kind: ProviderKind::Anthropic,
                base_url: None,
                api_key: Some(SecretRef::Env("ANTHROPIC_API_KEY".to_owned())),
                models: BTreeMap::new(),
            },
        }
    }
}

/// Everything smith could use now, configured models first.
pub(crate) async fn find(config: &Config, env: &BTreeMap<String, String>) -> Vec<Found> {
    find_at(config, env, Some(LMSTUDIO_URL)).await
}

/// [`find`], looking for an unconfigured LM Studio at `lmstudio` (tests pass `None`).
async fn find_at(
    config: &Config,
    env: &BTreeMap<String, String>,
    lmstudio: Option<&str>,
) -> Vec<Found> {
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_millis(1500))
        .no_proxy()
        .build()
    {
        Ok(c) => c,
        Err(_) => return Vec::new(),
    };
    let mut found: Vec<Found> = Vec::new();
    let mut add = |f: Found| match found.iter_mut().find(|e| e.id == f.id) {
        // A server's details (loaded, context) beat "configured".
        Some(existing) => {
            if !f.detail.is_empty() {
                existing.detail = f.detail;
            }
            existing.context_window = existing.context_window.or(f.context_window);
        }
        None => found.push(f),
    };
    let mut lmstudio_configured = false;
    for (name, provider) in &config.providers {
        for (model, info) in &provider.models {
            add(Found {
                id: format!("{name}/{model}"),
                detail: "configured".into(),
                context_window: info.context_window,
                new_provider: None,
            });
        }
        match provider.kind {
            ProviderKind::OpenaiCompatible => {
                let Some(base) = provider.base_url.as_deref().filter(|u| is_loopback(u)) else {
                    continue;
                };
                lmstudio_configured |=
                    base.trim_end_matches('/') == LMSTUDIO_URL || base.contains("127.0.0.1:1234");
                for (model, detail, context_window) in probe(&client, base).await {
                    add(Found {
                        id: format!("{name}/{model}"),
                        detail,
                        context_window,
                        new_provider: None,
                    });
                }
            }
            ProviderKind::Anthropic => {
                for (model, detail) in ANTHROPIC_MODELS {
                    add(Found {
                        id: format!("{name}/{model}"),
                        detail: detail.into(),
                        context_window: None,
                        new_provider: None,
                    });
                }
            }
            ProviderKind::Openai | ProviderKind::Gemini => {}
        }
    }
    let unused = |p: NewProvider| !config.providers.contains_key(p.name());
    if let Some(url) = lmstudio.filter(|_| !lmstudio_configured && unused(NewProvider::LmStudio)) {
        for (model, detail, context_window) in probe(&client, url).await {
            add(Found {
                id: format!("lmstudio/{model}"),
                detail: format!("LM Studio · {detail}"),
                context_window,
                new_provider: Some(NewProvider::LmStudio),
            });
        }
    }
    if env.contains_key("ANTHROPIC_API_KEY") && unused(NewProvider::Anthropic) {
        for (model, detail) in ANTHROPIC_MODELS {
            add(Found {
                id: format!("anthropic/{model}"),
                detail: format!("Anthropic · {detail}"),
                context_window: None,
                new_provider: Some(NewProvider::Anthropic),
            });
        }
    }
    found
}

/// The chat models a local OpenAI-compatible server has: (name, detail, loaded context window).
async fn probe(client: &reqwest::Client, base: &str) -> Vec<(String, String, Option<u64>)> {
    let base = base.trim_end_matches('/');
    let origin = base.strip_suffix("/v1").unwrap_or(base);
    // LM Studio says what is loaded, and with how much context.
    if let Some(v) = get_json(client, &format!("{origin}/api/v0/models")).await {
        let models: Vec<_> = v["data"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|m| matches!(m["type"].as_str(), Some("llm" | "vlm")))
            .filter_map(|m| {
                let id = m["id"].as_str()?.to_owned();
                let loaded = m["state"].as_str() == Some("loaded");
                let context = m["loaded_context_length"].as_u64().filter(|_| loaded);
                let detail = match context {
                    Some(n) => format!("loaded · {} context", short(n)),
                    None if loaded => "loaded".to_owned(),
                    None => "not loaded".to_owned(),
                };
                Some((id, detail, context))
            })
            .collect();
        if !models.is_empty() {
            return models;
        }
    }
    let Some(v) = get_json(client, &format!("{base}/models")).await else {
        return Vec::new();
    };
    // Ollama: which models are loaded, and with how much context.
    let loaded: BTreeMap<String, Option<u64>> = get_json(client, &format!("{origin}/api/ps"))
        .await
        .map(|ps| {
            ps["models"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|m| {
                    Some((m["name"].as_str()?.to_owned(), m["context_length"].as_u64()))
                })
                .collect()
        })
        .unwrap_or_default();
    v["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m["id"].as_str())
        .filter(|id| !id.contains("embed"))
        .map(|id| match loaded.get(id) {
            Some(Some(n)) => (
                id.to_owned(),
                format!("loaded · {} context", short(*n)),
                Some(*n),
            ),
            Some(None) => (id.to_owned(), "loaded".to_owned(), None),
            None => (id.to_owned(), String::new(), None),
        })
        .collect()
}

/// Asks the local server behind model `id` (`provider/model`) what context it has the model loaded with.
#[derive(Debug)]
pub(crate) struct ServerContext {
    config: Config,
    id: String,
    configured: Option<u64>,
}

impl smith_core::ContextProbe for ServerContext {
    fn loaded_context(
        &self,
    ) -> futures_util::future::BoxFuture<'static, Option<smith_core::LoadedContext>> {
        let (config, id, configured) = (self.config.clone(), self.id.clone(), self.configured);
        Box::pin(async move {
            let Some(Ok(server)) = server_status(&config, &id).await else {
                return None;
            };
            let model = id.split_once('/').map_or(id.as_str(), |(_, m)| m);
            let loaded = server.models.iter().find(|m| same_model(&m.id, model))?;
            let reload_hint = (server.kind == "LM Studio").then(|| {
                let tokens = configured.map_or_else(|| "<tokens>".to_owned(), |c| c.to_string());
                format!("lms load {model} --context-length {tokens} -y")
            });
            Some(smith_core::LoadedContext {
                tokens: loaded.context?,
                server: server.kind,
                reload_hint,
            })
        })
    }
}

/// Whether a server's loaded model `loaded` is `model`: the same, or with an instance number (LM Studio's
/// `name:2`) or tag (Ollama's `name:latest`) after it.
fn same_model(loaded: &str, model: &str) -> bool {
    loaded == model
        || loaded
            .strip_prefix(model)
            .is_some_and(|rest| rest.starts_with(':'))
}

/// A [`ServerContext`] for model `id`, when its provider is an OpenAI-compatible server on this machine.
pub(crate) fn context_probe(
    config: &Config,
    id: &str,
    configured: Option<u64>,
) -> Option<Arc<dyn smith_core::ContextProbe>> {
    let (provider, _) = id.split_once('/')?;
    let provider = config.providers.get(provider)?;
    let local = provider.kind == ProviderKind::OpenaiCompatible
        && provider.base_url.as_deref().is_some_and(is_loopback);
    local.then(|| {
        Arc::new(ServerContext {
            config: config.clone(),
            id: id.to_owned(),
            configured,
        }) as Arc<dyn smith_core::ContextProbe>
    })
}

/// What the local server behind model `id` (`provider/model`) reports: `None` when that provider isn't an
/// OpenAI-compatible server on this machine (only loopback addresses are asked).
pub(crate) async fn server_status(config: &Config, id: &str) -> Option<Result<Server, String>> {
    let (provider, _) = id.split_once('/')?;
    let provider = config.providers.get(provider)?;
    if provider.kind != ProviderKind::OpenaiCompatible {
        return None;
    }
    let base = provider.base_url.as_deref().filter(|u| is_loopback(u))?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_millis(1500))
        .no_proxy()
        .build()
        .ok()?;
    Some(query_server(&client, base).await)
}

/// Asks the server at `base` what it has loaded, trying LM Studio's, Ollama's and llama.cpp's own APIs.
async fn query_server(client: &reqwest::Client, base: &str) -> Result<Server, String> {
    let base = base.trim_end_matches('/');
    let origin = base.strip_suffix("/v1").unwrap_or(base);
    let server = |kind: &str, models| Server {
        kind: kind.to_owned(),
        url: origin.to_owned(),
        models,
    };
    // LM Studio 0.3.x and later: sizes, and each loaded instance's context.
    if let Some(v) = get_json(client, &format!("{origin}/api/v1/models")).await
        && let Some(list) = v["models"].as_array()
    {
        let models = list
            .iter()
            .flat_map(|m| {
                let instances = m["loaded_instances"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                instances.into_iter().map(move |i| LoadedModel {
                    id: i["id"]
                        .as_str()
                        .or(m["key"].as_str())
                        .unwrap_or("?")
                        .to_owned(),
                    size_bytes: m["size_bytes"].as_u64(),
                    gpu_bytes: None,
                    context: i["config"]["context_length"].as_u64(),
                    quantization: m["quantization"]["name"].as_str().map(str::to_owned),
                    unloads_in_secs: i["remaining_ttl_seconds"].as_u64(),
                })
            })
            .collect();
        return Ok(server("LM Studio", models));
    }
    // Older LM Studio.
    if let Some(v) = get_json(client, &format!("{origin}/api/v0/models")).await
        && let Some(list) = v["data"].as_array()
    {
        let models = list
            .iter()
            .filter(|m| m["state"].as_str() == Some("loaded"))
            .map(|m| LoadedModel {
                id: m["id"].as_str().unwrap_or("?").to_owned(),
                context: m["loaded_context_length"].as_u64(),
                quantization: m["quantization"].as_str().map(str::to_owned),
                ..LoadedModel::default()
            })
            .collect();
        return Ok(server("LM Studio", models));
    }
    // Ollama: what's loaded, its size in memory and how much of it is on the GPU.
    if let Some(v) = get_json(client, &format!("{origin}/api/ps")).await
        && let Some(list) = v["models"].as_array()
    {
        let models = list
            .iter()
            .map(|m| LoadedModel {
                id: m["name"].as_str().unwrap_or("?").to_owned(),
                size_bytes: m["size"].as_u64(),
                gpu_bytes: m["size_vram"].as_u64(),
                context: m["context_length"].as_u64(),
                quantization: m["details"]["quantization_level"]
                    .as_str()
                    .map(str::to_owned),
                unloads_in_secs: None,
            })
            .collect();
        return Ok(server("Ollama", models));
    }
    // llama.cpp's server runs one model.
    if let Some(v) = get_json(client, &format!("{origin}/props")).await
        && v["default_generation_settings"].is_object()
    {
        let path = v["model_path"].as_str().unwrap_or("?");
        let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
        let context = v["default_generation_settings"]["n_ctx"]
            .as_u64()
            .or(v["n_ctx"].as_u64());
        let models = vec![LoadedModel {
            id: name.to_owned(),
            context,
            ..LoadedModel::default()
        }];
        return Ok(server("llama.cpp", models));
    }
    if get_json(client, &format!("{base}/models")).await.is_some() {
        return Ok(server("local server", Vec::new()));
    }
    Err(format!("{origin} isn't answering"))
}

async fn get_json(client: &reqwest::Client, url: &str) -> Option<Value> {
    let response = client.get(url).send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    serde_json::from_str(&response.text().await.ok()?).ok()
}

pub(crate) fn is_loopback(url: &str) -> bool {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let host = if let Some(v6) = rest.strip_prefix('[') {
        v6.split(']').next().unwrap_or_default()
    } else {
        rest.split([':', '/']).next().unwrap_or_default()
    };
    matches!(host, "localhost" | "127.0.0.1" | "::1")
}

/// 16384 → "16K".
fn short(tokens: u64) -> String {
    if tokens >= 1024 && tokens.is_multiple_of(1024) {
        format!("{}K", tokens / 1024)
    } else {
        tokens.to_string()
    }
}

/// `existing` (a user config file, or "") with `found` as the default model: its provider is added if needed, and
/// the context window the server reported is recorded unless one is set. Comments and layout are kept.
pub(crate) fn with_default_model(existing: &str, found: &Found) -> Result<String> {
    use toml_edit::{DocumentMut, Item, Table, value};

    let mut doc: DocumentMut = existing
        .parse()
        .context("the user config isn't valid TOML")?;
    let fresh = doc.as_table().is_empty();
    if fresh {
        doc.decor_mut().set_prefix(
            "# agent-smith user config. `smith config show` prints the effective config.\n",
        );
        doc["version"] = value(i64::from(smith_config::CONFIG_VERSION));
    }
    doc["default_model"] = value(found.id.as_str());
    let (provider, model) = found
        .id
        .split_once('/')
        .ok_or_else(|| anyhow!("{} isn't <provider>/<model>", found.id))?;

    if doc.get("providers").is_none() {
        let mut t = Table::new();
        t.set_implicit(true);
        doc["providers"] = Item::Table(t);
    }
    let providers = doc["providers"]
        .as_table_mut()
        .ok_or_else(|| anyhow!("`providers` in the user config isn't a table"))?;
    if let Some(new) = found.new_provider
        && !providers.contains_key(provider)
    {
        let mut t = Table::new();
        match new {
            NewProvider::LmStudio => {
                t["kind"] = value("openai-compatible");
                t["base_url"] = value(LMSTUDIO_URL);
            }
            NewProvider::Anthropic => {
                t["kind"] = value("anthropic");
                t["api_key"] = value("${env:ANTHROPIC_API_KEY}");
            }
        }
        providers.insert(provider, Item::Table(t));
    }
    if let Some(window) = found.context_window.and_then(|n| i64::try_from(n).ok()) {
        let entry = providers
            .entry(provider)
            .or_insert_with(|| Item::Table(Table::new()))
            .as_table_mut()
            .ok_or_else(|| anyhow!("providers.{provider} isn't a table"))?;
        let models = entry.entry("models").or_insert_with(|| {
            let mut t = Table::new();
            t.set_implicit(true);
            Item::Table(t)
        });
        let models = models
            .as_table_mut()
            .ok_or_else(|| anyhow!("providers.{provider}.models isn't a table"))?;
        let info = models
            .entry(model)
            .or_insert_with(|| Item::Table(Table::new()))
            .as_table_mut()
            .ok_or_else(|| anyhow!("providers.{provider}.models.{model:?} isn't a table"))?;
        if !info.contains_key("context_window") {
            info["context_window"] = value(window);
        }
    }
    Ok(doc.to_string())
}

/// Writes `text` to `path` in one step (a temporary file, then a rename).
pub(crate) fn write_config(path: &Path, text: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    }
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, text).with_context(|| format!("cannot write {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("cannot replace {}", path.display()))
}

/// `/model` in the TUI: lists what [`find`] finds, and points the session at the chosen model.
pub(crate) struct Switcher {
    /// The loaded config; providers found on the way (LM Studio, Anthropic) are added here for the session.
    pub config: Mutex<Config>,
    pub env: BTreeMap<String, String>,
    pub user_file: Option<PathBuf>,
    /// The mode and model the session is in, for its system prompt.
    pub mode: Mutex<Mode>,
    pub model: Mutex<String>,
    pub tool_names: Vec<String>,
    pub sandbox_note: Option<String>,
    /// What the last listing found.
    pub found: Arc<Mutex<Vec<Found>>>,
    /// Where conversations are saved; `None` when saving is off or there's no state directory.
    pub sessions: Option<SessionStore>,
    /// The conversation being saved to: its id and when it started.
    pub conversation: Mutex<(String, u64)>,
}

/// A new conversation's id and start time.
pub(crate) fn new_conversation() -> (String, u64) {
    (SessionStore::new_id(), smith_core::unix_now())
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Switcher {
    fn found(&self, id: &str) -> Option<Found> {
        lock(&self.found).iter().find(|f| f.id == id).cloned()
    }
}

impl Switcher {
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
        let env = self.env.clone();
        let found = self.found.clone();
        Box::pin(async move {
            let list = find(&config, &env).await;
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
        });
        save_default(path, &found).map_err(|e| format!("{e:#}"))?;
        Ok(format!("saved as default_model in {}", path.display()))
    }

    fn diff(&self, session: &Session) -> Result<String, String> {
        crate::gitdiff::workspace_diff(session.workspace().root())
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
            )
            .map_err(|e| format!("{}: {e}", store.dir().display()))
    }

    fn saved_sessions(&self) -> Vec<SessionInfo> {
        self.sessions
            .as_ref()
            .map(SessionStore::list)
            .unwrap_or_default()
    }

    fn resume_session(&self, id: &str, session: &mut Session) -> Result<String, String> {
        let Some(store) = &self.sessions else {
            return Err("saving conversations is off ([sessions] save = false) or there is no state directory".into());
        };
        let saved = store.load(id).map_err(|e| e.to_string())?;
        session.restore(saved.messages, saved.marks);
        *lock(&self.conversation) = (saved.id, saved.created);
        let model = lock(&self.model).clone();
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
        Some(Arc::new(Self {
            config: Mutex::new(lock(&self.config).clone()),
            env: self.env.clone(),
            user_file: self.user_file.clone(),
            mode: Mutex::new(*lock(&self.mode)),
            model: Mutex::new(lock(&self.model).clone()),
            tool_names: self.tool_names.clone(),
            sandbox_note: self.sandbox_note.clone(),
            found: self.found.clone(),
            sessions: self.sessions.clone(),
            conversation: Mutex::new(new_conversation()),
        }))
    }

    fn server(&self) -> BoxFuture<'static, Option<Result<Server, String>>> {
        let config = lock(&self.config).clone();
        let id = lock(&self.model).clone();
        Box::pin(async move { server_status(&config, &id).await })
    }

    fn set_mode(&self, mode: Mode, session: &mut Session) -> Result<(), String> {
        *lock(&self.mode) = mode;
        let model = lock(&self.model).clone();
        let prompt = self.prompt(session, &model);
        session.set_approval(mode.approval(), prompt);
        Ok(())
    }
}

/// Makes `found` the default model in the user config at `path`, checking the result before writing it.
pub(crate) fn save_default(path: &Path, found: &Found) -> Result<()> {
    let existing = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
    };
    let text = with_default_model(&existing, found)?;
    toml::from_str::<Config>(&text).context("the result wouldn't be a valid config")?;
    write_config(path, &text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(id: &str, context: Option<u64>, new: Option<NewProvider>) -> Found {
        Found {
            id: id.into(),
            detail: String::new(),
            context_window: context,
            new_provider: new,
        }
    }

    #[test]
    fn loopback_hosts() {
        assert!(is_loopback("http://localhost:11434/v1"));
        assert!(is_loopback("http://127.0.0.1:1234/v1"));
        assert!(is_loopback("http://[::1]:8080"));
        assert!(!is_loopback("https://openrouter.ai/api/v1"));
        assert!(!is_loopback("http://localhost.evil.example/v1"));
    }

    #[test]
    fn a_new_config_gets_the_model_and_its_provider() {
        let text = with_default_model(
            "",
            &found(
                "lmstudio/google/gemma-4-e4b",
                Some(16384),
                Some(NewProvider::LmStudio),
            ),
        )
        .expect("toml");
        let config: Config = toml::from_str(&text).expect("valid config");
        assert_eq!(
            config.default_model.as_deref(),
            Some("lmstudio/google/gemma-4-e4b")
        );
        let lm = &config.providers["lmstudio"];
        assert_eq!(lm.base_url.as_deref(), Some(LMSTUDIO_URL));
        assert_eq!(lm.models["google/gemma-4-e4b"].context_window, Some(16384));
        assert!(text.starts_with("# agent-smith user config"), "{text}");
    }

    #[test]
    fn an_existing_config_keeps_its_comments_and_settings() {
        let existing = "# mine\nversion = 1\ndefault_model = \"ollama/old\"\napproval = \"auto-edit\"\n\n\
                        [providers.lmstudio]\nkind = \"openai-compatible\"\nbase_url = \"http://localhost:1234/v1\"\n\n\
                        [providers.lmstudio.models.\"m\"]\ncontext_window = 8192 # loaded with this\n";
        let text =
            with_default_model(existing, &found("lmstudio/m", Some(4096), None)).expect("toml");
        assert!(text.contains("# mine"), "{text}");
        assert!(
            text.contains("context_window = 8192 # loaded with this"),
            "kept: {text}"
        );
        let config: Config = toml::from_str(&text).expect("valid config");
        assert_eq!(config.default_model.as_deref(), Some("lmstudio/m"));
        assert_eq!(config.approval, smith_config::ApprovalMode::AutoEdit);

        let text = with_default_model(
            &text,
            &found(
                "anthropic/claude-opus-5-5",
                None,
                Some(NewProvider::Anthropic),
            ),
        )
        .expect("toml");
        assert!(
            text.contains("api_key = \"${env:ANTHROPIC_API_KEY}\""),
            "{text}"
        );
        let config: Config = toml::from_str(&text).expect("valid config");
        assert_eq!(config.providers["anthropic"].kind, ProviderKind::Anthropic);
    }

    #[tokio::test]
    async fn lists_configured_models_and_what_local_servers_report() {
        use smith_testkit::{FakeServer, Reply};
        let lm = FakeServer::start(vec![Reply::status(
            200,
            &serde_json::json!({"data": [
                {"id": "gemma", "type": "llm", "state": "loaded", "loaded_context_length": 16384},
                {"id": "qwen", "type": "llm", "state": "not-loaded"},
                {"id": "nomic-embed", "type": "embeddings", "state": "not-loaded"},
            ]})
            .to_string(),
        )])
        .await
        .expect("server");
        let mut config = Config::default();
        config.providers.clear();
        config.providers.insert(
            "lm".into(),
            ProviderConfig {
                kind: ProviderKind::OpenaiCompatible,
                base_url: Some(format!("{}/v1", lm.url)),
                api_key: None,
                models: BTreeMap::from([("gemma".to_owned(), smith_config::ModelInfo::default())]),
            },
        );
        let env = BTreeMap::from([("ANTHROPIC_API_KEY".to_owned(), "x".to_owned())]);
        let found = find_at(&config, &env, None).await;
        let ids: Vec<&str> = found.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(ids[..2], ["lm/gemma", "lm/qwen"], "{found:#?}");
        assert_eq!(found[0].detail, "loaded · 16K context");
        assert_eq!(found[0].context_window, Some(16384));
        assert_eq!(found[1].detail, "not loaded");
        assert!(ids.contains(&"anthropic/claude-opus-5-5"));
        assert!(!ids.iter().any(|id| id.contains("embed")));
    }

    fn local(url: &str) -> Config {
        let mut config = Config::default();
        config.providers.clear();
        config.providers.insert(
            "lm".into(),
            ProviderConfig {
                kind: ProviderKind::OpenaiCompatible,
                base_url: Some(format!("{url}/v1")),
                api_key: None,
                models: BTreeMap::new(),
            },
        );
        config
    }

    #[tokio::test]
    async fn the_probe_reads_the_context_the_model_is_loaded_with() {
        use smith_testkit::{FakeServer, Reply};
        let loaded = serde_json::json!({"models": [
            {"key": "gemma", "loaded_instances": [{"id": "gemma:2", "config": {"context_length": 8192}}]},
            {"key": "qwen", "loaded_instances": [{"id": "qwen", "config": {"context_length": 32768}}]},
        ]})
        .to_string();
        let lm = FakeServer::start(vec![
            Reply::status(200, &loaded),
            Reply::status(200, &loaded),
        ])
        .await
        .expect("server");
        let config = local(&lm.url);
        let probe = context_probe(&config, "lm/gemma", Some(16384)).expect("local server");
        assert_eq!(
            probe.loaded_context().await,
            Some(smith_core::LoadedContext {
                tokens: 8192,
                server: "LM Studio".into(),
                reload_hint: Some("lms load gemma --context-length 16384 -y".into()),
            })
        );
        let other = context_probe(&config, "lm/llama", None).expect("local server");
        assert_eq!(other.loaded_context().await, None, "not loaded");

        let remote = local("https://api.example.com");
        assert!(
            context_probe(&remote, "lm/gemma", None).is_none(),
            "only local servers are asked"
        );
        assert!(same_model("qwen3:latest", "qwen3") && !same_model("qwen3-coder", "qwen3"));
    }

    #[tokio::test]
    async fn reports_what_lm_studio_and_ollama_have_loaded() {
        use smith_testkit::{FakeServer, Reply};
        let lm = FakeServer::start(vec![Reply::status(
            200,
            &serde_json::json!({"models": [
                {"key": "gemma", "size_bytes": 6_861_915_950_u64, "quantization": {"name": "4bit"},
                 "loaded_instances": [{"id": "gemma", "config": {"context_length": 8192},
                                       "remaining_ttl_seconds": 3000}]},
                {"key": "qwen", "size_bytes": 1, "loaded_instances": []},
            ]})
            .to_string(),
        )])
        .await
        .expect("server");
        let server = server_status(&local(&lm.url), "lm/gemma")
            .await
            .expect("local")
            .expect("answered");
        assert_eq!(server.kind, "LM Studio");
        assert_eq!(
            server.models,
            [LoadedModel {
                id: "gemma".into(),
                size_bytes: Some(6_861_915_950),
                gpu_bytes: None,
                context: Some(8192),
                quantization: Some("4bit".into()),
                unloads_in_secs: Some(3000),
            }]
        );

        let ollama = FakeServer::start(vec![
            Reply::status(404, ""),
            Reply::status(404, ""),
            Reply::status(
                200,
                &serde_json::json!({"models": [{"name": "qwen3:8b", "size": 6_000, "size_vram": 5_000,
                    "context_length": 4096, "details": {"quantization_level": "Q4_K_M"}}]})
                .to_string(),
            ),
        ])
        .await
        .expect("server");
        let server = server_status(&local(&ollama.url), "lm/qwen3:8b")
            .await
            .expect("local")
            .expect("answered");
        assert_eq!(server.kind, "Ollama");
        assert_eq!(server.models[0].gpu_bytes, Some(5_000));
        assert_eq!(server.models[0].context, Some(4096));

        // Not a server on this machine: nothing is asked.
        let mut remote = local("https://api.example.com");
        assert!(server_status(&remote, "lm/x").await.is_none());
        remote.providers.clear();
        assert!(server_status(&remote, "lm/x").await.is_none());
    }
}
