//! Which models smith can offer (`/model`, first-run setup), and saving a choice in the user config.
//!
//! Offered: the models in the config; what local OpenAI-compatible servers (Ollama, LM Studio) report; LM Studio
//! on its default port even when it isn't configured; and the models of hosted providers (Anthropic, OpenAI,
//! Gemini) that have a key, in the config or in their usual environment variable (`ANTHROPIC_API_KEY`, …).
//! Local servers are asked only on loopback addresses, with short timeouts; hosted ones only at their own API.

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

use crate::hosted::{self, Hosted};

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
    /// A local server has it loaded, so it answers without a wait.
    pub loaded: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NewProvider {
    LmStudio,
    Hosted(Hosted, KeyFrom),
}

/// Where a hosted provider's key is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeyFrom {
    /// This environment variable.
    Env(&'static str),
    /// The OS keyring, under the provider's name.
    Keyring,
}

impl NewProvider {
    pub(crate) fn name(self) -> &'static str {
        match self {
            NewProvider::LmStudio => "lmstudio",
            NewProvider::Hosted(hosted, _) => hosted.name(),
        }
    }

    pub(crate) fn config(self) -> ProviderConfig {
        match self {
            NewProvider::LmStudio => ProviderConfig {
                kind: ProviderKind::OpenaiCompatible,
                base_url: Some(LMSTUDIO_URL.to_owned()),
                api_key: None,
                api: None,
                models: BTreeMap::new(),
            },
            NewProvider::Hosted(hosted, key) => ProviderConfig {
                kind: hosted.kind(),
                base_url: None,
                api_key: Some(match key {
                    KeyFrom::Env(var) => SecretRef::Env(var.to_owned()),
                    KeyFrom::Keyring => SecretRef::Keyring(hosted.name().to_owned()),
                }),
                api: None,
                models: BTreeMap::new(),
            },
        }
    }

    /// The `api_key` to write in the config.
    fn api_key(self) -> Option<String> {
        match self {
            NewProvider::LmStudio => None,
            NewProvider::Hosted(_, KeyFrom::Env(var)) => Some(format!("${{env:{var}}}")),
            NewProvider::Hosted(hosted, KeyFrom::Keyring) => {
                Some(format!("keyring:{}", hosted.name()))
            }
        }
    }
}

/// The model to start with when none is set and nobody can be asked (an editor): one a local server has loaded,
/// else the first one found on this machine, else the first one found.
pub(crate) fn first_choice<'a>(config: &Config, found: &'a [Found]) -> Option<&'a Found> {
    let local = |f: &Found| match f.new_provider {
        Some(NewProvider::LmStudio) => true,
        Some(NewProvider::Hosted(..)) => false,
        None => {
            f.id.split_once('/')
                .and_then(|(p, _)| config.providers.get(p))
                .is_some_and(|p| {
                    p.kind == ProviderKind::OpenaiCompatible
                        && p.base_url.as_deref().is_some_and(is_loopback)
                })
        }
    };
    found
        .iter()
        .find(|f| f.loaded)
        .or_else(|| found.iter().find(|f| local(f)))
        .or_else(|| found.first())
}

/// The keys of hosted providers in this process's environment, by variable name.
fn hosted_keys_from_env() -> BTreeMap<String, String> {
    Hosted::ALL
        .iter()
        .flat_map(|h| h.env_vars())
        .filter_map(|&var| {
            let value = std::env::var(var).ok().filter(|v| !v.trim().is_empty())?;
            Some((var.to_owned(), value))
        })
        .collect()
}

/// Everything smith could use now, configured models first.
pub(crate) async fn find(config: &Config) -> Vec<Found> {
    find_at(config, &hosted_keys_from_env(), Some(LMSTUDIO_URL), None).await
}

/// [`find`] with the hosted providers' keys `keys` (by environment variable), looking for an unconfigured LM
/// Studio at `lmstudio`, and for hosted providers' models at `hosted_origin` instead of their own APIs (tests).
async fn find_at(
    config: &Config,
    keys: &BTreeMap<String, String>,
    lmstudio: Option<&str>,
    hosted_origin: Option<&str>,
) -> Vec<Found> {
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_millis(1500))
        .redirect(reqwest::redirect::Policy::none())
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
    // Hosted providers to ask for their models: (provider name, which, key, provider to add).
    let mut hosted_asks: Vec<(String, Hosted, String, Option<NewProvider>)> = Vec::new();
    for (name, provider) in &config.providers {
        for (model, info) in &provider.models {
            add(Found {
                id: format!("{name}/{model}"),
                detail: "configured".into(),
                context_window: info.context_window,
                new_provider: None,
                loaded: false,
            });
        }
        match provider.kind {
            ProviderKind::OpenaiCompatible => {
                let Some(base) = provider.base_url.as_deref().filter(|u| is_loopback(u)) else {
                    continue;
                };
                lmstudio_configured |= is_lmstudio_port(base);
                let probed = probe(&client, base).await;
                // A server that doesn't answer keeps its configured models, marked, so the list says why they
                // aren't usable right now.
                let models_url = format!("{}/models", base.trim_end_matches('/'));
                if probed.is_empty() && get_json(&client, &models_url).await.is_none() {
                    for (model, info) in &provider.models {
                        add(Found {
                            id: format!("{name}/{model}"),
                            detail: "not running (start the server)".into(),
                            context_window: info.context_window,
                            new_provider: None,
                            loaded: false,
                        });
                    }
                }
                for (model, detail, context_window, loaded) in probed {
                    add(Found {
                        id: format!("{name}/{model}"),
                        detail,
                        context_window,
                        new_provider: None,
                        loaded,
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
                        loaded: false,
                    });
                }
            }
            // Asked below, all at once. Only at the provider's own API: the key isn't sent to a `base_url`.
            ProviderKind::Openai | ProviderKind::Gemini if provider.base_url.is_none() => {
                if let (Some(hosted), Some(key)) =
                    (Hosted::from_kind(provider.kind), provider.api_key.clone())
                {
                    let key = tokio::task::spawn_blocking(move || key.resolve())
                        .await
                        .ok()
                        .and_then(Result::ok);
                    if let Some(key) = key {
                        hosted_asks.push((name.clone(), hosted, key.expose().to_owned(), None));
                    }
                }
            }
            ProviderKind::Openai | ProviderKind::Gemini => {}
        }
    }
    let unused = |name: &str| !config.providers.contains_key(name);
    if let Some(url) = lmstudio.filter(|_| !lmstudio_configured && unused("lmstudio")) {
        for (model, detail, context_window, loaded) in probe(&client, url).await {
            add(Found {
                id: format!("lmstudio/{model}"),
                detail: format!("LM Studio · {detail}"),
                context_window,
                new_provider: Some(NewProvider::LmStudio),
                loaded,
            });
        }
    }
    for hosted in Hosted::ALL.into_iter().filter(|h| unused(h.name())) {
        let Some((var, key)) = hosted
            .env_vars()
            .iter()
            .find_map(|&var| keys.get(var).map(|key| (var, key)))
        else {
            continue;
        };
        let new = Some(NewProvider::Hosted(hosted, KeyFrom::Env(var)));
        if hosted == Hosted::Anthropic {
            for (model, detail) in ANTHROPIC_MODELS {
                add(Found {
                    id: format!("anthropic/{model}"),
                    detail: format!("Anthropic · {detail}"),
                    context_window: None,
                    new_provider: new,
                    loaded: false,
                });
            }
        } else {
            hosted_asks.push((hosted.name().to_owned(), hosted, key.clone(), new));
        }
    }
    let lists = futures_util::future::join_all(hosted_asks.into_iter().map(
        |(name, hosted, key, new)| async move {
            let listed = match hosted_origin {
                Some(origin) => hosted::list_at(hosted, origin, &key).await,
                None => hosted::list(hosted, &key).await,
            };
            (name, hosted, new, listed.unwrap_or_default())
        },
    ))
    .await;
    for (name, hosted, new, models) in lists {
        for (model, detail) in models {
            let detail = match (new, detail.is_empty()) {
                (None, _) => detail,
                (Some(_), true) => hosted.label().to_owned(),
                (Some(_), false) => format!("{} · {detail}", hosted.label()),
            };
            add(Found {
                id: format!("{name}/{model}"),
                detail,
                context_window: None,
                new_provider: new,
                loaded: false,
            });
        }
    }
    found
}

/// The chat models a local OpenAI-compatible server has: (name, detail, loaded context window, loaded).
async fn probe(client: &reqwest::Client, base: &str) -> Vec<(String, String, Option<u64>, bool)> {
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
                Some((id, detail, context, loaded))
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
                true,
            ),
            Some(None) => (id.to_owned(), "loaded".to_owned(), None, true),
            None => (id.to_owned(), String::new(), None, false),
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
pub(crate) fn same_model(loaded: &str, model: &str) -> bool {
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

/// How long loading a model may take.
const LOAD_TIMEOUT: Duration = Duration::from_secs(300);

/// Loads model `id` (`provider/model`) again on its LM Studio (0.4 or later, through `/api/v1`) with a
/// `tokens` context, or the configured `context_window`: unloads its loaded instances first, so two copies
/// never take memory at once. Returns the context it's loaded with and what to tell the user.
pub(crate) async fn reload_model(
    config: &Config,
    id: &str,
    tokens: Option<u64>,
) -> Result<(u64, String), String> {
    let (provider_name, model) = id
        .split_once('/')
        .ok_or_else(|| format!("{id} isn't <provider>/<model>"))?;
    let provider = config
        .providers
        .get(provider_name)
        .ok_or_else(|| format!("provider {provider_name} isn't configured"))?;
    let base = provider
        .base_url
        .as_deref()
        .filter(|u| provider.kind == ProviderKind::OpenaiCompatible && is_loopback(u))
        .ok_or_else(|| {
            format!("{id} isn't on a model server on this machine, so there's nothing to reload")
        })?;
    let tokens = tokens
        .or_else(|| provider.models.get(model).and_then(|m| m.context_window))
        .ok_or_else(|| {
            format!(
                "how large a context? /reload <tokens>, or set context_window for {model} under \
                 [providers.{provider_name}.models] in the config"
            )
        })?;
    let base = base.trim_end_matches('/');
    let origin = base.strip_suffix("/v1").unwrap_or(base);
    let client = reqwest::Client::builder()
        .timeout(LOAD_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .map_err(|e| e.to_string())?;
    let key = provider
        .api_key
        .as_ref()
        .and_then(|k| k.resolve().ok())
        .map(|s| s.expose().to_owned());
    let send = |request: reqwest::RequestBuilder| {
        let request = match &key {
            Some(key) => request.bearer_auth(key),
            None => request,
        };
        async move {
            let response = request.send().await.map_err(|e| e.to_string())?;
            let status = response.status();
            let body = read_bounded_text(response, MAX_LOCAL_API_BYTES)
                .await
                .unwrap_or_default();
            if status.is_success() {
                Ok(serde_json::from_str::<Value>(&body).unwrap_or(Value::Null))
            } else {
                Err(format!("{status}: {}", body.trim()))
            }
        }
    };
    let listing = send(client.get(format!("{origin}/api/v1/models")))
        .await
        .map_err(|e| {
            format!("{origin} didn't answer as LM Studio 0.4 or later ({e}); reloading needs its /api/v1 API")
        })?;
    let entry = listing["models"]
        .as_array()
        .and_then(|list| list.iter().find(|m| m["key"].as_str() == Some(model)))
        .ok_or_else(|| format!("LM Studio at {origin} doesn't have {model}"))?;
    let instances: Vec<(String, Option<u64>)> = entry["loaded_instances"]
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(|i| {
                    Some((
                        i["id"].as_str()?.to_owned(),
                        i["config"]["context_length"].as_u64(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    if let [(_, Some(loaded))] = instances.as_slice()
        && *loaded == tokens
    {
        return Ok((
            tokens,
            format!("LM Studio already has {model} loaded with a {tokens} token context"),
        ));
    }
    for (instance, _) in &instances {
        send(
            client
                .post(format!("{origin}/api/v1/models/unload"))
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(serde_json::json!({"instance_id": instance}).to_string()),
        )
        .await
        .map_err(|e| format!("LM Studio couldn't unload {instance}: {e}"))?;
    }
    let loaded = send(
        client
            .post(format!("{origin}/api/v1/models/load"))
            .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(serde_json::json!({"model": model, "context_length": tokens, "echo_load_config": true}).to_string()),
    )
    .await
    .map_err(|e| {
        let unloaded = if instances.is_empty() { "" } else { "unloaded it, but " };
        format!(
            "LM Studio {unloaded}couldn't load {model} with a {tokens} token context: {e}. The next prompt loads \
             it with LM Studio's own settings"
        )
    })?;
    let context = loaded["load_config"]["context_length"]
        .as_u64()
        .unwrap_or(tokens);
    let seconds = loaded["load_time_seconds"]
        .as_f64()
        .map(|s| format!(" in {s:.1} s"))
        .unwrap_or_default();
    Ok((
        context,
        format!("LM Studio loaded {model} with a {context} token context{seconds}"),
    ))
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
        .redirect(reqwest::redirect::Policy::none())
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

/// Maximum response body read from a local model server API (4 MiB).
const MAX_LOCAL_API_BYTES: usize = 4 * 1024 * 1024;

pub(crate) async fn read_bounded_text(
    mut response: reqwest::Response,
    max_bytes: usize,
) -> Option<String> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if bytes.len().saturating_add(chunk.len()) > max_bytes {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    String::from_utf8(bytes).ok()
}

async fn get_json(client: &reqwest::Client, url: &str) -> Option<Value> {
    let response = client.get(url).send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    serde_json::from_str(&read_bounded_text(response, MAX_LOCAL_API_BYTES).await?).ok()
}

/// Whether the loopback `url` is on LM Studio's default port (1234); `127.0.0.1:12345` is not.
fn is_lmstudio_port(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|u| u.port() == Some(1234))
}

pub(crate) fn is_loopback(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    bare.parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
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
            NewProvider::Hosted(hosted, _) => {
                t["kind"] = value(hosted.kind_str());
            }
        }
        if let Some(key) = new.api_key() {
            t["api_key"] = value(key);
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

/// Writes `text` to `path` atomically with a private unique temp file (`0600` on Unix).
pub(crate) fn write_config(path: &Path, text: &str) -> Result<()> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        }
    }
    let tmp = path.with_extension(format!(
        "toml.{}.{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let write_res = (|| -> std::io::Result<()> {
        let mut file = opts.open(&tmp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, path)
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("cannot replace {}", path.display()));
    }
    Ok(())
}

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
        Some(Arc::new(self.copy()))
    }

    fn worktree_chat(
        &self,
        name: Option<String>,
        approver: Arc<dyn smith_core::Approver>,
    ) -> BoxFuture<'static, Result<Box<smith_tui::NewChat>, String>> {
        let load = self.load.clone();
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
                open_worktree_chat(&load, &from, name, approver, config, found, &model)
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

/// Makes `found` the default model in the user config at `path`, checking the result before writing it.
pub(crate) fn save_default(path: &Path, found: &Found) -> Result<()> {
    let existing = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
    };
    let text = with_default_model(&existing, found)?;
    smith_config::validate_user_layer(&text).context("the result wouldn't be a valid config")?;
    write_config(path, &text)
}

/// Makes a worktree of the repository `from` is in and a session there, on the model the opening chat uses
/// (`config` and `found` are its, with providers it found along the way).
fn open_worktree_chat(
    load: &smith_config::LoadOptions,
    from: &Path,
    name: Option<String>,
    approver: Arc<dyn smith_core::Approver>,
    config: Config,
    found: Vec<Found>,
    model: &str,
) -> Result<Box<smith_tui::NewChat>, String> {
    let state = crate::setup::state_dir()
        .ok_or("no state directory for worktrees (set HOME or AGENT_SMITH_STATE_DIR)")?;
    let worktree = crate::worktree::create(from, &state, name.as_deref())?;
    crate::worktree::carry_trust(load.user_dir.as_deref(), from, &worktree.workspace);
    let mut opts = load.clone();
    opts.cwd = worktree.workspace.clone();
    let built = match crate::setup::build_session(&opts, approver, None, Vec::new()) {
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
    *lock(&host.config) = config;
    host.found = Arc::new(Mutex::new(found));
    host.sandbox_note = Some(host.sandbox_note.unwrap_or_default() + WORKTREE_NOTE);
    host.worktree = Some(worktree.clone());
    let mut told = vec![format!(
        "a new chat in its own git worktree, on branch {}: {}\nit starts from the last commit (uncommitted changes in \
         the main checkout aren't in it); /worktree shows its changes, /worktree commit commits them",
        worktree.branch,
        worktree.path.display()
    )];
    if *lock(&host.model) != model
        && let Err(e) = smith_tui::Host::switch_model(&host, model, &mut session)
    {
        told.push(format!("still on {}: {e}", lock(&host.model)));
    }
    told.extend(notices);
    Ok(Box::new(smith_tui::NewChat {
        session,
        host: Some(Arc::new(host)),
        name: Some(worktree.name),
        notices: told,
    }))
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
            loaded: false,
        }
    }

    #[test]
    fn lmstudio_is_recognized_by_its_port() {
        assert!(is_lmstudio_port(LMSTUDIO_URL));
        assert!(is_lmstudio_port("http://127.0.0.1:1234/v1/"));
        assert!(is_lmstudio_port("http://[::1]:1234"));
        assert!(!is_lmstudio_port("http://127.0.0.1:12345/v1"));
        assert!(!is_lmstudio_port("http://localhost:11234/v1"));
    }

    #[test]
    fn loopback_hosts() {
        assert!(is_loopback("http://localhost:11434/v1"));
        assert!(is_loopback("http://127.0.0.1:1234/v1"));
        assert!(is_loopback("http://[::1]:8080"));
        assert!(!is_loopback("https://openrouter.ai/api/v1"));
        assert!(!is_loopback("http://localhost.evil.example/v1"));
        assert!(!is_loopback("http://localhost:x@attacker.example/v1"));
        assert!(!is_loopback("http://127.0.0.1:@attacker.example/v1"));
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
                Some(NewProvider::Hosted(
                    Hosted::Anthropic,
                    KeyFrom::Env("ANTHROPIC_API_KEY"),
                )),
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
                api: None,
                models: BTreeMap::from([("gemma".to_owned(), smith_config::ModelInfo::default())]),
            },
        );
        let env = BTreeMap::from([("ANTHROPIC_API_KEY".to_owned(), "x".to_owned())]);
        let found = find_at(&config, &env, None, None).await;
        let ids: Vec<&str> = found.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(ids[..2], ["lm/gemma", "lm/qwen"], "{found:#?}");
        assert_eq!(found[0].detail, "loaded · 16K context");
        assert_eq!(found[0].context_window, Some(16384));
        assert_eq!(found[1].detail, "not loaded");
        assert!(ids.contains(&"anthropic/claude-opus-5-5"));
        assert!(!ids.iter().any(|id| id.contains("embed")));
    }

    #[test]
    fn a_key_from_the_keyring_is_named_not_written() {
        let text = with_default_model(
            "",
            &found(
                "openai/gpt-9",
                None,
                Some(NewProvider::Hosted(Hosted::Openai, KeyFrom::Keyring)),
            ),
        )
        .expect("toml");
        assert!(text.contains("api_key = \"keyring:openai\""), "{text}");
        let config = smith_config::validate_user_layer(&text).expect("valid config");
        assert_eq!(config.providers["openai"].kind, ProviderKind::Openai);
        assert_eq!(
            config.providers["openai"].api_key,
            Some(SecretRef::Keyring("openai".into()))
        );
        assert_eq!(config.providers["openai"].base_url, None, "its own API");
    }

    #[tokio::test]
    async fn a_local_server_that_is_not_running_marks_its_models() {
        // A port nothing listens on: bind one, then let it go.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .expect("bind")
            .local_addr()
            .expect("addr")
            .port();
        let mut config = Config::default();
        config.providers.clear();
        config.providers.insert(
            "lm".into(),
            ProviderConfig {
                kind: ProviderKind::OpenaiCompatible,
                base_url: Some(format!("http://127.0.0.1:{port}/v1")),
                api_key: None,
                api: None,
                models: BTreeMap::from([("gemma".to_owned(), smith_config::ModelInfo::default())]),
            },
        );
        let found = find_at(&config, &BTreeMap::new(), None, None).await;
        let row = found
            .iter()
            .find(|f| f.id == "lm/gemma")
            .expect("the configured model stays listed");
        assert_eq!(row.detail, "not running (start the server)");
    }

    #[tokio::test]
    async fn hosted_keys_in_the_environment_bring_their_models() {
        use smith_testkit::{FakeServer, Reply};
        let api = FakeServer::start(vec![Reply::status(
            200,
            r#"{"data": [{"id": "gpt-9", "created": 2}, {"id": "text-embedding-9", "created": 3}]}"#,
        )])
        .await
        .expect("server");
        let mut config = Config::default();
        config.providers.clear();
        let keys = BTreeMap::from([
            ("OPENAI_API_KEY".to_owned(), "sk-o".to_owned()),
            ("ANTHROPIC_API_KEY".to_owned(), "sk-a".to_owned()),
        ]);
        let found = find_at(&config, &keys, None, Some(&api.url)).await;
        let openai = found
            .iter()
            .find(|f| f.id == "openai/gpt-9")
            .expect("listed");
        assert_eq!(openai.detail, "OpenAI");
        assert_eq!(
            openai.new_provider,
            Some(NewProvider::Hosted(
                Hosted::Openai,
                KeyFrom::Env("OPENAI_API_KEY")
            ))
        );
        assert!(found.iter().any(|f| f.id == "anthropic/claude-opus-5-5"));
        assert!(!found.iter().any(|f| f.id.contains("embedding")));
        assert_eq!(
            api.requests()[0].header("authorization"),
            Some("Bearer sk-o")
        );
    }

    #[test]
    fn an_editor_starts_on_a_loaded_then_a_local_model() {
        let config = Config::default();
        let hosted = Found {
            new_provider: Some(NewProvider::Hosted(
                Hosted::Anthropic,
                KeyFrom::Env("ANTHROPIC_API_KEY"),
            )),
            ..found("anthropic/claude-opus-5-5", None, None)
        };
        let idle = found("ollama/qwen3", None, None);
        let loaded = Found {
            loaded: true,
            ..found("lmstudio/gemma", None, Some(NewProvider::LmStudio))
        };
        let pick = |list: &[Found]| first_choice(&config, list).map(|f| f.id.clone());
        assert_eq!(
            pick(&[hosted.clone(), idle.clone(), loaded]).as_deref(),
            Some("lmstudio/gemma")
        );
        assert_eq!(
            pick(&[hosted.clone(), idle]).as_deref(),
            Some("ollama/qwen3")
        );
        assert_eq!(
            pick(&[hosted]).as_deref(),
            Some("anthropic/claude-opus-5-5")
        );
        assert_eq!(pick(&[]), None);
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
                api: None,
                models: BTreeMap::new(),
            },
        );
        config
    }

    #[tokio::test]
    async fn reload_unloads_then_loads_with_the_configured_context() {
        use smith_testkit::{FakeServer, Reply};
        let listing = |context: u64| {
            serde_json::json!({"models": [
                {"key": "gemma", "loaded_instances": [{"id": "gemma", "config": {"context_length": context}}]},
            ]})
            .to_string()
        };
        let lm = FakeServer::start(vec![
            Reply::status(200, &listing(8192)),
            Reply::status(200, r#"{"instance_id": "gemma"}"#),
            Reply::status(
                200,
                r#"{"type": "llm", "instance_id": "gemma", "load_time_seconds": 3.24, "status": "loaded",
                    "load_config": {"context_length": 16384}}"#,
            ),
            Reply::status(200, &listing(16384)),
        ])
        .await
        .expect("server");
        let mut config = local(&lm.url);
        let lm_provider = config.providers.get_mut("lm").expect("lm");
        lm_provider.models.insert(
            "gemma".into(),
            smith_config::ModelInfo {
                context_window: Some(16384),
                ..Default::default()
            },
        );

        let (tokens, message) = reload_model(&config, "lm/gemma", None)
            .await
            .expect("reloaded");
        assert_eq!(tokens, 16384);
        assert_eq!(
            message,
            "LM Studio loaded gemma with a 16384 token context in 3.2 s"
        );
        let requests = lm.requests();
        let calls: Vec<(&str, &str)> = requests
            .iter()
            .map(|r| (r.method.as_str(), r.path.as_str()))
            .collect();
        assert_eq!(
            calls,
            [
                ("GET", "/api/v1/models"),
                ("POST", "/api/v1/models/unload"),
                ("POST", "/api/v1/models/load")
            ]
        );
        assert_eq!(
            requests[1].json(),
            serde_json::json!({"instance_id": "gemma"})
        );
        assert_eq!(
            requests[2].json(),
            serde_json::json!({"model": "gemma", "context_length": 16384, "echo_load_config": true})
        );

        let (_, again) = reload_model(&config, "lm/gemma", None)
            .await
            .expect("nothing to do");
        assert_eq!(
            again,
            "LM Studio already has gemma loaded with a 16384 token context"
        );
        assert_eq!(lm.requests().len(), 4, "no unload or load");

        let unset = local(&lm.url);
        assert!(
            reload_model(&unset, "lm/gemma", None)
                .await
                .is_err_and(|e| e.contains("/reload <tokens>"))
        );
        let remote = local("https://api.example.com");
        assert!(
            reload_model(&remote, "lm/gemma", Some(8192))
                .await
                .is_err_and(|e| e.contains("on this machine"))
        );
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
