//! Local model server probing, context detection, and LM Studio model reloading.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use smith_config::{Config, ProviderKind};
use smith_core::{LoadedModel, Server};

/// How long loading a model may take.
const LOAD_TIMEOUT: Duration = Duration::from_secs(300);

/// Maximum response body read from a local model server API (4 MiB).
const MAX_LOCAL_API_BYTES: usize = 4 * 1024 * 1024;

/// The chat models a local OpenAI-compatible server has: (name, detail, loaded context window, loaded).
pub(super) async fn probe(
    client: &reqwest::Client,
    base: &str,
) -> Vec<(String, String, Option<u64>, bool)> {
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
    // The keyring may ask the user first.
    let key = match provider.api_key.clone() {
        Some(key) => tokio::task::spawn_blocking(move || key.resolve())
            .await
            .ok()
            .and_then(Result::ok)
            .map(|s| s.expose().to_owned()),
        None => None,
    };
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
            format!(
                "{origin} didn't answer as LM Studio 0.4 or later ({e}); reloading needs its /api/v1 API"
            )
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
            .body(
                serde_json::json!({
                    "model": model,
                    "context_length": tokens,
                    "echo_load_config": true,
                })
                .to_string(),
            ),
    )
    .await
    .map_err(|e| {
        let unloaded = if instances.is_empty() {
            ""
        } else {
            "unloaded it, but "
        };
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
pub(super) async fn query_server(client: &reqwest::Client, base: &str) -> Result<Server, String> {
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

pub(super) async fn get_json(client: &reqwest::Client, url: &str) -> Option<Value> {
    let response = client.get(url).send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    serde_json::from_str(&read_bounded_text(response, MAX_LOCAL_API_BYTES).await?).ok()
}

/// Whether the loopback `url` is on LM Studio's default port (1234); `127.0.0.1:12345` is not.
pub(super) fn is_lmstudio_port(url: &str) -> bool {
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
