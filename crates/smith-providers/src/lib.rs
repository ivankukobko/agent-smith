//! LLM provider adapters.
//!
//! Every provider turns a [`ChatRequest`] into a stream of [`StreamEvent`]s. Three wire formats: Anthropic
//! Messages; OpenAI Chat Completions, which also serves Gemini (its OpenAI-compatible endpoint) and local servers
//! (Ollama, LM Studio, llama.cpp, vLLM); and OpenAI Responses (`api = "responses"`). See ADR 0006.

use std::sync::Arc;
use std::time::Duration;

use futures_util::stream::BoxStream;
use smith_config::{ProviderConfig, ProviderKind, Secret, SecretError, SecretRef, WireApi};
use smith_oauth::chatgpt::ChatGpt;

mod anthropic;
mod http;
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
    ChatRequest, ContentBlock, FinishReason, MAX_IMAGE_BYTES, Message, Role, StreamEvent, ToolDef,
    Usage, image_type,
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
        ProviderKind::OpenaiCompatible => None,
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
        None,
        OpenAiFlavor::ChatGpt,
        http,
    )))
}

/// Builds a provider from config. `resolve` turns secret references into values (injected for tests).
pub fn build_provider(
    name: &str,
    config: &ProviderConfig,
    options: HttpOptions,
    resolve: impl Fn(&SecretRef) -> Result<Secret, SecretError>,
) -> Result<Arc<dyn LlmProvider>, ProviderError> {
    let key = |required: bool| -> Result<Option<Secret>, ProviderError> {
        match &config.api_key {
            Some(r) => resolve(r)
                .map(Some)
                .map_err(|e| ProviderError::Config(format!("providers.{name}.api_key: {e}"))),
            None if required => Err(ProviderError::Config(format!(
                "providers.{name} needs api_key (e.g. \"${{env:...}}\")"
            ))),
            None => Ok(None),
        }
    };
    let base = |default: Option<&str>| -> Result<String, ProviderError> {
        config
            .base_url
            .as_deref()
            .or(default)
            .map(|u| u.trim_end_matches('/').to_owned())
            .ok_or_else(|| ProviderError::Config(format!("providers.{name} needs base_url")))
    };
    if config.uses_chatgpt() {
        return Err(ProviderError::Config(format!(
            "providers.{name} uses a ChatGPT sign-in, which isn't available here"
        )));
    }
    let http = http::Http::new(options)?;
    Ok(match config.kind {
        ProviderKind::Anthropic => Arc::new(AnthropicProvider::new(
            name,
            base(Some(ANTHROPIC_URL))?,
            key(true)?,
            http,
        )),
        ProviderKind::Openai if config.api == Some(WireApi::Responses) => {
            Arc::new(ResponsesProvider::new(
                name,
                base(Some(OPENAI_URL))?,
                key(true)?,
                OpenAiFlavor::OpenAi,
                http,
            ))
        }
        ProviderKind::Openai => Arc::new(OpenAiProvider::new(
            name,
            base(Some(OPENAI_URL))?,
            key(true)?,
            OpenAiFlavor::OpenAi,
            http,
        )),
        ProviderKind::Gemini => Arc::new(OpenAiProvider::new(
            name,
            base(Some(GEMINI_OPENAI_URL))?,
            key(true)?,
            OpenAiFlavor::Compatible,
            http,
        )),
        ProviderKind::OpenaiCompatible if config.api == Some(WireApi::Responses) => {
            Arc::new(ResponsesProvider::new(
                name,
                base(None)?,
                key(false)?,
                OpenAiFlavor::Compatible,
                http,
            ))
        }
        ProviderKind::OpenaiCompatible => Arc::new(OpenAiProvider::new(
            name,
            base(None)?,
            key(false)?,
            OpenAiFlavor::Compatible,
            http,
        )),
    })
}
