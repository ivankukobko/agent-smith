//! Which models smith can offer (`/model`, first-run setup), and saving a choice in the user config.
//!
//! Offered: the models in the config; what local OpenAI-compatible servers (Ollama, LM Studio) report; LM Studio
//! on its default port even when it isn't configured; and the models of hosted providers (Anthropic, OpenAI,
//! Gemini) that have a key, in the config or in their usual environment variable (`ANTHROPIC_API_KEY`, …).
//! Local servers are asked only on loopback addresses, with short timeouts; hosted ones only at their own API.

mod config;
mod probe;
mod roles;
mod switcher;

use std::collections::BTreeMap;
use std::time::Duration;

use smith_config::{Config, ProviderConfig, ProviderKind, SecretRef};

use crate::hosted::{self, Hosted};
pub(crate) use config::{
    provider_text, save_default, with_default_model, with_provider, write_config,
};
pub(crate) use probe::{
    context_probe, is_loopback, read_bounded_text, reload_model, same_model, server_status,
};
use probe::{get_json, is_lmstudio_port, probe};
pub(crate) use roles::{notices as role_notices, set_up as set_up_roles};
pub(crate) use switcher::{Switcher, new_conversation};

const LMSTUDIO_URL: &str = "http://localhost:1234/v1";
pub(crate) const ANTHROPIC_MODELS: [(&str, &str); 3] = [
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
                base_url: Some(LMSTUDIO_URL.to_owned()),
                ..ProviderConfig::new(ProviderKind::OpenaiCompatible)
            },
            NewProvider::Hosted(hosted, key) => ProviderConfig {
                api_key: Some(match key {
                    KeyFrom::Env(var) => SecretRef::Env(var.to_owned()),
                    KeyFrom::Keyring => SecretRef::Keyring(hosted.name().to_owned()),
                }),
                ..ProviderConfig::new(hosted.kind())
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

/// What Claude's model ids start with at `provider`: Amazon Bedrock puts the maker's name first.
pub(crate) fn bedrock_prefix(provider: &ProviderConfig) -> &'static str {
    let bedrock = |url: &str| url.starts_with("https://bedrock-mantle.");
    if provider.base_url.as_deref().is_some_and(bedrock) {
        "anthropic."
    } else {
        ""
    }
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

/// How long the list waits for the ChatGPT plan's models.
const PLAN_TIMEOUT: Duration = Duration::from_secs(8);

/// Everything smith could use now, configured models first.
pub(crate) async fn find(config: &Config) -> Vec<Found> {
    let chatgpt = crate::signin::client_for_requests()
        .ok()
        .filter(|c| matches!(c.account(), Ok(Some(_))));
    let keys = hosted_keys_from_env();
    find_at(config, &keys, Some(LMSTUDIO_URL), None, chatgpt.as_deref()).await
}

/// [`find`] with the hosted providers' keys `keys` (by environment variable), looking for an unconfigured LM
/// Studio at `lmstudio`, and for hosted providers' models at `hosted_origin` instead of their own APIs (tests).
async fn find_at(
    config: &Config,
    keys: &BTreeMap<String, String>,
    lmstudio: Option<&str>,
    hosted_origin: Option<&str>,
    chatgpt: Option<&smith_oauth::chatgpt::ChatGpt>,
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
    let mut plans: Vec<&String> = Vec::new();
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
        if provider.uses_chatgpt() {
            plans.push(name);
            continue;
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
            ProviderKind::Anthropic | ProviderKind::Vertex => {
                let prefix = bedrock_prefix(provider);
                for (model, detail) in ANTHROPIC_MODELS {
                    add(Found {
                        id: format!("{name}/{prefix}{model}"),
                        detail: detail.into(),
                        context_window: None,
                        new_provider: None,
                        loaded: false,
                    });
                }
            }
            // Asked below, all at once. Only at the provider's own API: the key isn't sent to a `base_url`.
            ProviderKind::Openai | ProviderKind::Gemini if provider.base_url.is_none() => {
                let key = match provider.api_key.clone() {
                    Some(key) => tokio::task::spawn_blocking(move || key.resolve())
                        .await
                        .ok()
                        .and_then(Result::ok)
                        .map(|key| key.expose().to_owned()),
                    None if provider.api_key_command.is_empty() => None,
                    None => smith_providers::printed_key(&provider.api_key_command)
                        .await
                        .ok(),
                };
                if let (Some(hosted), Some(key)) = (Hosted::from_kind(provider.kind), key) {
                    hosted_asks.push((name.clone(), hosted, key, None));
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
    // The models of the ChatGPT plan, when the user is signed in with one.
    if let Some(client) = chatgpt.filter(|_| !plans.is_empty()) {
        // Renewing the sign-in goes on by itself when this gives up.
        let asked = tokio::time::timeout(PLAN_TIMEOUT, client.models()).await;
        for (model, label) in asked.ok().and_then(Result::ok).unwrap_or_default() {
            for name in &plans {
                let detail = match label.as_str() {
                    "" => "ChatGPT plan".to_owned(),
                    label => format!("ChatGPT plan · {label}"),
                };
                add(Found {
                    id: format!("{name}/{model}"),
                    detail,
                    context_window: None,
                    new_provider: None,
                    loaded: false,
                });
            }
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

#[cfg(test)]
mod tests {
    use smith_core::LoadedModel;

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

    #[tokio::test]
    async fn the_models_of_a_chatgpt_plan_are_listed() {
        use smith_testkit::{FakeServer, Reply};
        let models =
            r#"{"models": [{"slug": "gpt-6.1-sol", "display_name": "Sol", "visibility": "list"}]}"#;
        let server = FakeServer::start(vec![Reply::status(200, models)])
            .await
            .expect("server");
        let tmp = tempfile::tempdir().expect("tmp");
        std::fs::create_dir(tmp.path().join("auth")).expect("mkdir");
        std::fs::write(
            tmp.path().join("auth/chatgpt.json"),
            r#"{"client_id": "c", "tokens": {"issuer": "i", "subject": "s", "id_token": "t", "access_token": "a",
                "refresh_token": "r", "scope": "x", "saved_at": 0, "expires_at": 32503680000}}"#,
        )
        .expect("write");
        let client = smith_oauth::chatgpt::ChatGpt::new(
            tmp.path(),
            smith_oauth::chatgpt::Endpoints::fake(&server.url),
        )
        .expect("client");
        let mut config = Config::default();
        config
            .providers
            .insert("chatgpt".into(), ProviderConfig::chatgpt());
        config.providers.remove("ollama");
        let found = find_at(&config, &BTreeMap::new(), None, None, Some(&client)).await;
        let found: Vec<(&str, &str)> = found
            .iter()
            .map(|f| (f.id.as_str(), f.detail.as_str()))
            .collect();
        assert_eq!(found, [("chatgpt/gpt-6.1-sol", "ChatGPT plan · Sol")]);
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
                base_url: Some(format!("{}/v1", lm.url)),
                models: BTreeMap::from([("gemma".to_owned(), smith_config::ModelInfo::default())]),
                ..ProviderConfig::new(ProviderKind::OpenaiCompatible)
            },
        );
        let env = BTreeMap::from([("ANTHROPIC_API_KEY".to_owned(), "x".to_owned())]);
        let found = find_at(&config, &env, None, None, None).await;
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
                base_url: Some(format!("http://127.0.0.1:{port}/v1")),
                models: BTreeMap::from([("gemma".to_owned(), smith_config::ModelInfo::default())]),
                ..ProviderConfig::new(ProviderKind::OpenaiCompatible)
            },
        );
        let found = find_at(&config, &BTreeMap::new(), None, None, None).await;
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
        let found = find_at(&config, &keys, None, Some(&api.url), None).await;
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
                base_url: Some(format!("{url}/v1")),
                ..ProviderConfig::new(ProviderKind::OpenaiCompatible)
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
