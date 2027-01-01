//! Hosted model APIs (Anthropic, OpenAI, Gemini): their names and keys in the config, and which models a key can
//! use, for first-run setup and `/model`. A key is only ever sent to the provider's own API at its standard
//! address, never to a `base_url` from a config.

use std::time::Duration;

use serde_json::Value;
use smith_config::ProviderKind;

/// A hosted provider smith can set up from an API key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Hosted {
    Anthropic,
    Openai,
    Gemini,
}

/// How long asking a provider for its models may take.
const LIST_TIMEOUT: Duration = Duration::from_secs(8);

impl Hosted {
    pub(crate) const ALL: [Hosted; 3] = [Hosted::Anthropic, Hosted::Openai, Hosted::Gemini];

    /// The provider's name in the config, and the keyring entry its key is stored as.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Hosted::Anthropic => "anthropic",
            Hosted::Openai => "openai",
            Hosted::Gemini => "gemini",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Hosted::Anthropic => "Anthropic",
            Hosted::Openai => "OpenAI",
            Hosted::Gemini => "Google Gemini",
        }
    }

    pub(crate) fn kind(self) -> ProviderKind {
        match self {
            Hosted::Anthropic => ProviderKind::Anthropic,
            Hosted::Openai => ProviderKind::Openai,
            Hosted::Gemini => ProviderKind::Gemini,
        }
    }

    pub(crate) fn from_kind(kind: ProviderKind) -> Option<Self> {
        match kind {
            ProviderKind::Anthropic => Some(Hosted::Anthropic),
            ProviderKind::Openai => Some(Hosted::Openai),
            ProviderKind::Gemini => Some(Hosted::Gemini),
            ProviderKind::OpenaiCompatible | ProviderKind::Vertex => None,
        }
    }

    /// `kind` as the config spells it.
    pub(crate) fn kind_str(self) -> &'static str {
        self.name()
    }

    /// The environment variables its key is commonly kept in, in the order they are looked at.
    pub(crate) fn env_vars(self) -> &'static [&'static str] {
        match self {
            Hosted::Anthropic => &["ANTHROPIC_API_KEY"],
            Hosted::Openai => &["OPENAI_API_KEY"],
            Hosted::Gemini => &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
        }
    }

    /// Where to make a key.
    pub(crate) fn keys_page(self) -> &'static str {
        match self {
            Hosted::Anthropic => "https://console.anthropic.com/settings/keys",
            Hosted::Openai => "https://platform.openai.com/api-keys",
            Hosted::Gemini => "https://aistudio.google.com/apikey",
        }
    }

    /// The provider's own API, where its model list is.
    pub(crate) fn origin(self) -> &'static str {
        match self {
            Hosted::Anthropic => "https://api.anthropic.com",
            Hosted::Openai => "https://api.openai.com",
            Hosted::Gemini => "https://generativelanguage.googleapis.com",
        }
    }
}

/// The chat models `key` can use with `hosted`, as (model, detail), asked of the provider's own API. Also tells
/// whether the key works: a rejected key is an error that says so.
pub(crate) async fn list(hosted: Hosted, key: &str) -> Result<Vec<(String, String)>, String> {
    list_at(hosted, hosted.origin(), key).await
}

/// [`list`], asking the API at `origin` (tests use a fake server).
pub(crate) async fn list_at(
    hosted: Hosted,
    origin: &str,
    key: &str,
) -> Result<Vec<(String, String)>, String> {
    let client = reqwest::Client::builder()
        .timeout(LIST_TIMEOUT)
        // A redirect would carry the key somewhere else.
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| e.to_string())?;
    let request = match hosted {
        Hosted::Anthropic => client
            .get(format!("{origin}/v1/models?limit=100"))
            .header("x-api-key", key)
            .header("anthropic-version", "2023-06-01"),
        Hosted::Openai => client.get(format!("{origin}/v1/models")).bearer_auth(key),
        Hosted::Gemini => client
            .get(format!("{origin}/v1beta/models?pageSize=1000"))
            .header("x-goog-api-key", key),
    };
    let label = hosted.label();
    let response = request.send().await.map_err(|e| {
        let why = if e.is_timeout() {
            "it didn't answer in time".to_owned()
        } else {
            e.without_url().to_string()
        };
        format!("couldn't reach {label} ({why}); check the network connection")
    })?;
    let status = response.status();
    let body = crate::models::read_bounded_text(response, 4 * 1024 * 1024)
        .await
        .unwrap_or_default();
    if matches!(status.as_u16(), 400 | 401 | 403) {
        return Err(format!(
            "{label} didn't accept the key ({status}); check that it was copied whole"
        ));
    }
    if !status.is_success() {
        return Err(format!(
            "{label} answered {status} when asked for its models"
        ));
    }
    let json: Value = serde_json::from_str(&body)
        .map_err(|_| format!("{label} answered with something that isn't a model list"))?;
    let models = parse(hosted, &json);
    if models.is_empty() {
        return Err(format!(
            "{label} accepted the key but lists no chat models for it"
        ));
    }
    Ok(models)
}

/// The chat models in a provider's model list, newest first where the provider says.
fn parse(hosted: Hosted, json: &Value) -> Vec<(String, String)> {
    let items = |key: &str| json[key].as_array().cloned().unwrap_or_default();
    match hosted {
        Hosted::Anthropic => items("data")
            .iter()
            .filter_map(|m| {
                let id = m["id"].as_str()?.to_owned();
                let name = m["display_name"].as_str().unwrap_or_default().to_owned();
                Some((id, name))
            })
            .collect(),
        Hosted::Openai => {
            let mut models: Vec<(String, i64)> = items("data")
                .iter()
                .filter_map(|m| Some((m["id"].as_str()?.to_owned(), m["created"].as_i64()?)))
                .filter(|(id, _)| openai_chat_model(id))
                .collect();
            models.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            models
                .into_iter()
                .map(|(id, _)| (id, String::new()))
                .collect()
        }
        Hosted::Gemini => items("models")
            .iter()
            .filter(|m| {
                m["supportedGenerationMethods"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|v| v == "generateContent"))
            })
            .filter_map(|m| {
                let id = m["name"].as_str()?.strip_prefix("models/")?.to_owned();
                let name = m["displayName"].as_str().unwrap_or_default().to_owned();
                Some((id, name))
            })
            .filter(|(id, _)| gemini_chat_model(id))
            .collect(),
    }
}

/// OpenAI lists every model it has: keep the chat models smith can use through Chat Completions, without dated
/// snapshots of the same model.
fn openai_chat_model(id: &str) -> bool {
    const NOT_CHAT: [&str; 11] = [
        "audio",
        "realtime",
        "tts",
        "transcribe",
        "image",
        "search",
        "embedding",
        "instruct",
        "moderation",
        "codex",
        "deep-research",
    ];
    let family = id.starts_with("gpt-")
        || id.starts_with("chatgpt-")
        || (id.starts_with('o') && id[1..].starts_with(|c: char| c.is_ascii_digit()));
    // `-pro` models answer only through the Responses API.
    family && !id.ends_with("-pro") && !NOT_CHAT.iter().any(|w| id.contains(w)) && !dated(id)
}

/// `gpt-4o-2024-08-06`, `gpt-4-0613`.
fn dated(id: &str) -> bool {
    let parts: Vec<&str> = id.rsplitn(4, '-').collect();
    let digits = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
    match parts.as_slice() {
        [d, m, y, _] if digits(y, 4) && digits(m, 2) && digits(d, 2) => true,
        [last, ..] => digits(last, 4),
        [] => false,
    }
}

fn gemini_chat_model(id: &str) -> bool {
    id.starts_with("gemini")
        && !["embedding", "image", "tts", "live", "audio"]
            .iter()
            .any(|w| id.contains(w))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn keeps_the_chat_models_of_each_list() {
        let anthropic = json!({"data": [
            {"id": "claude-opus-5-5", "display_name": "Claude Opus 5.5"},
            {"id": "claude-haiku-5-5", "display_name": "Claude Haiku 5.5"},
        ]});
        assert_eq!(
            parse(Hosted::Anthropic, &anthropic),
            [
                ("claude-opus-5-5".to_owned(), "Claude Opus 5.5".to_owned()),
                ("claude-haiku-5-5".to_owned(), "Claude Haiku 5.5".to_owned())
            ]
        );

        let openai = json!({"data": [
            {"id": "gpt-4o", "created": 10},
            {"id": "gpt-4o-2024-08-06", "created": 11},
            {"id": "gpt-4-0613", "created": 1},
            {"id": "text-embedding-3-large", "created": 12},
            {"id": "gpt-4o-realtime-preview", "created": 13},
            {"id": "o3", "created": 20},
            {"id": "o3-pro", "created": 21},
            {"id": "gpt-5-codex", "created": 22},
            {"id": "dall-e-3", "created": 5},
            {"id": "omni-moderation-latest", "created": 6},
        ]});
        let ids: Vec<String> = parse(Hosted::Openai, &openai)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(ids, ["o3", "gpt-4o"], "newest first");

        let gemini = json!({"models": [
            {"name": "models/gemini-2.5-pro", "displayName": "Gemini 2.5 Pro",
             "supportedGenerationMethods": ["generateContent", "countTokens"]},
            {"name": "models/gemini-embedding-001", "supportedGenerationMethods": ["embedContent"]},
            {"name": "models/gemini-2.5-flash-preview-tts", "supportedGenerationMethods": ["generateContent"]},
            {"name": "models/imagen-4", "supportedGenerationMethods": ["predict"]},
        ]});
        assert_eq!(
            parse(Hosted::Gemini, &gemini),
            [("gemini-2.5-pro".to_owned(), "Gemini 2.5 Pro".to_owned())]
        );
    }

    #[tokio::test]
    async fn the_key_goes_in_the_providers_own_header() {
        use smith_testkit::{FakeServer, Reply};
        let server = FakeServer::start(vec![
            Reply::status(200, r#"{"data": [{"id": "claude-x", "display_name": "X"}]}"#),
            Reply::status(200, r#"{"data": [{"id": "gpt-9", "created": 1}]}"#),
            Reply::status(
                200,
                r#"{"models": [{"name": "models/gemini-9", "supportedGenerationMethods": ["generateContent"]}]}"#,
            ),
            Reply::status(401, r#"{"error": {"message": "invalid x-api-key"}}"#),
        ])
        .await
        .expect("server");
        for hosted in Hosted::ALL {
            let models = list_at(hosted, &server.url, "k-123").await.expect("listed");
            assert_eq!(models.len(), 1, "{hosted:?}");
        }
        let requests = server.requests();
        assert_eq!(requests[0].path, "/v1/models?limit=100");
        assert_eq!(requests[0].header("x-api-key"), Some("k-123"));
        assert_eq!(requests[1].header("authorization"), Some("Bearer k-123"));
        assert_eq!(requests[2].header("x-goog-api-key"), Some("k-123"));
        assert!(!requests[2].path.contains("k-123"), "not in the URL");

        let rejected = list_at(Hosted::Anthropic, &server.url, "bad")
            .await
            .expect_err("rejected");
        assert!(rejected.contains("didn't accept the key"), "{rejected}");
    }
}
