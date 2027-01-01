//! LLM provider adapters.
//!
//! Every provider turns a [`ChatRequest`] into a stream of [`StreamEvent`]s. Three wire formats: Anthropic
//! Messages; OpenAI Chat Completions, which also serves Gemini (its OpenAI-compatible endpoint) and local servers
//! (Ollama, LM Studio, llama.cpp, vLLM); and OpenAI Responses (`api = "responses"`). See ADR 0006.

use std::sync::Arc;
use std::time::Duration;

use futures_util::stream::BoxStream;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use smith_config::{
    ProviderConfig, ProviderKind, Secret, SecretError, SecretRef, WireApi, expand_secrets_with,
};
use smith_oauth::chatgpt::ChatGpt;

mod anthropic;
mod http;
mod key_command;
pub mod mock;
mod openai;
mod responses;
mod sse;
mod text_tools;
mod types;

pub use anthropic::AnthropicProvider;
pub use openai::{OpenAiFlavor, OpenAiProvider};
pub use responses::ResponsesProvider;
pub use sse::{SseEvent, SseParser};
pub use text_tools::{TextTools, TextToolsMode, rejects_tools, to_text_request};
pub use types::{
    ChatFields, ChatRequest, ContentBlock, FinishReason, MAX_IMAGE_BYTES, Message, Role,
    StreamEvent, ToolDef, Usage, image_type,
};

pub type EventStream = BoxStream<'static, Result<StreamEvent, ProviderError>>;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProviderError {
    #[error("HTTP {status} from {url}: {body}")]
    Http {
        url: String,
        status: u16,
        body: String,
    },
    #[error("network error: {0}")]
    Network(String),
    #[error("no data from the model for {0:?}")]
    IdleTimeout(Duration),
    #[error("unexpected response: {0}")]
    Protocol(String),
    #[error("provider reported an error: {0}")]
    Api(String),
    /// A problem with the user's ChatGPT sign-in or plan, in words for the user.
    #[error("{0}")]
    Plan(String),
    #[error("{0}")]
    Config(String),
}

pub trait LlmProvider: Send + Sync + std::fmt::Debug {
    /// The configured provider name (e.g. `ollama`).
    fn name(&self) -> &str;
    fn stream(&self, request: ChatRequest) -> EventStream;
}

/// Connection settings shared by HTTP providers.
#[derive(Debug, Clone)]
pub struct HttpOptions {
    pub connect_timeout: Duration,
    /// Longest gap between bytes of a response, including time to first token. Local models need a lot.
    pub idle_timeout: Duration,
    /// Retries for 408/429/5xx/529 and connection errors before the stream starts.
    pub max_retries: u32,
}

impl Default for HttpOptions {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(30),
            idle_timeout: Duration::from_secs(300),
            max_retries: 3,
        }
    }
}

const OPENAI_URL: &str = "https://api.openai.com/v1";
const ANTHROPIC_URL: &str = "https://api.anthropic.com";
const GEMINI_OPENAI_URL: &str = "https://generativelanguage.googleapis.com/v1beta/openai";

/// Where a provider kind's API is when `base_url` isn't set (`None`: it must be set).
pub fn default_base_url(kind: ProviderKind) -> Option<&'static str> {
    match kind {
        ProviderKind::Anthropic => Some(ANTHROPIC_URL),
        ProviderKind::Openai => Some(OPENAI_URL),
        ProviderKind::Gemini => Some(GEMINI_OPENAI_URL),
        ProviderKind::OpenaiCompatible | ProviderKind::Vertex => None,
    }
}

/// OpenAI on the ChatGPT plan that `sign_in` is for. Requests go to OpenAI's own API, whatever the config says.
pub fn chatgpt_provider(
    name: &str,
    sign_in: Arc<ChatGpt>,
    options: HttpOptions,
) -> Result<Arc<dyn LlmProvider>, ProviderError> {
    let base = sign_in.api().to_owned();
    let http = http::Http::new(options)?.signed_in(sign_in);
    Ok(Arc::new(ResponsesProvider::new(
        name,
        base,
        OpenAiFlavor::ChatGpt,
        http,
    )))
}

/// An HTTP client that sends what `config` says: its key, fixed or printed by a program, and its headers.
fn http_for(
    name: &str,
    config: &ProviderConfig,
    options: HttpOptions,
    resolve: impl Fn(&SecretRef) -> Result<Secret, SecretError>,
) -> Result<http::Http, ProviderError> {
    if config.uses_chatgpt() {
        return Err(ProviderError::Config(format!(
            "providers.{name} uses a ChatGPT sign-in, which isn't available here"
        )));
    }
    let mut headers = HeaderMap::new();
    for (header, value) in &config.headers {
        let wrong = |why: String| {
            ProviderError::Config(format!("providers.{name}.headers.{header}: {why}"))
        };
        let value = expand_secrets_with(value, &resolve).map_err(|e| wrong(e.to_string()))?;
        let mut sent = HeaderValue::from_str(value.expose())
            .map_err(|_| wrong("the value can't be sent in a header".into()))?;
        sent.set_sensitive(true);
        let header = HeaderName::from_bytes(header.as_bytes())
            .map_err(|_| wrong("that isn't a header name".into()))?;
        headers.insert(header, sent);
    }
    let http = http::Http::new(options)?;
    if !config.api_key_command.is_empty() {
        let command = key_command::KeyCommand::shared(&config.api_key_command);
        return Ok(http
            .with_headers(headers)
            .with_key_command(name, command, config.key_header()));
    }
    match &config.api_key {
        Some(reference) => {
            let key = resolve(reference)
                .map_err(|e| ProviderError::Config(format!("providers.{name}.api_key: {e}")))?;
            let (header, value) =
                http::key_header(config.key_header(), key.expose()).ok_or_else(|| {
                    ProviderError::Config(format!(
                        "providers.{name}: API key is not a valid header value"
                    ))
                })?;
            headers.insert(header, value);
        }
        None if config.needs_key() => {
            return Err(ProviderError::Config(format!(
                "providers.{name} needs api_key (e.g. \"${{env:...}}\") or api_key_command"
            )));
        }
        None => {}
    }
    Ok(http.with_headers(headers))
}

/// The headers a request to the provider carries, its key included: for checking a setup without a model. Runs
/// `api_key_command` when there is one.
pub async fn credentials(
    name: &str,
    config: &ProviderConfig,
    resolve: impl Fn(&SecretRef) -> Result<Secret, SecretError>,
) -> Result<HeaderMap, ProviderError> {
    http_for(name, config, HttpOptions::default(), resolve)?
        .credentials()
        .await
}

/// The key that `api_key_command` prints, run at most every few minutes.
pub async fn printed_key(command: &[String]) -> Result<String, String> {
    key_command::KeyCommand::shared(command).key(None).await
}

fn is_google(base_url: &str) -> bool {
    reqwest::Url::parse(base_url)
        .ok()
        .and_then(|url| url.host_str().map(|h| h.ends_with(".googleapis.com")))
        .unwrap_or(false)
}

/// Builds a provider from config. `resolve` turns secret references into values (injected for tests).
pub fn build_provider(
    name: &str,
    config: &ProviderConfig,
    options: HttpOptions,
    resolve: impl Fn(&SecretRef) -> Result<Secret, SecretError>,
) -> Result<Arc<dyn LlmProvider>, ProviderError> {
    let http = http_for(name, config, options, resolve)?;
    let base = config
        .base_url
        .as_deref()
        .or(default_base_url(config.kind))
        .map(|u| u.trim_end_matches('/').to_owned())
        .ok_or_else(|| ProviderError::Config(format!("providers.{name} needs base_url")))?;
    let flavor = match config.kind {
        ProviderKind::Openai => OpenAiFlavor::OpenAi,
        ProviderKind::Gemini => OpenAiFlavor::Google,
        // Gemini on Vertex AI, set up as an OpenAI-compatible server.
        ProviderKind::OpenaiCompatible if is_google(&base) => OpenAiFlavor::Google,
        _ => OpenAiFlavor::Compatible,
    };
    Ok(match config.kind {
        ProviderKind::Anthropic => Arc::new(AnthropicProvider::new(name, base, http)),
        ProviderKind::Vertex => Arc::new(AnthropicProvider::vertex(name, base, http)),
        ProviderKind::Openai | ProviderKind::OpenaiCompatible
            if config.api == Some(WireApi::Responses) =>
        {
            Arc::new(ResponsesProvider::new(name, base, flavor, http))
        }
        ProviderKind::Openai | ProviderKind::OpenaiCompatible | ProviderKind::Gemini => {
            Arc::new(OpenAiProvider::new(name, base, flavor, http))
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn google_is_told_by_its_host() {
        for (url, google) in [
            (
                "https://aiplatform.googleapis.com/v1/projects/p/locations/global/endpoints/openapi",
                true,
            ),
            ("https://us-east5-aiplatform.googleapis.com/v1", true),
            (
                "https://openrouter.ai/api/v1?x=aiplatform.googleapis.com",
                false,
            ),
            ("https://evilgoogleapis.com/v1", false),
            ("http://127.0.0.1:1234/v1", false),
        ] {
            assert_eq!(is_google(url), google, "{url}");
        }
    }
}
