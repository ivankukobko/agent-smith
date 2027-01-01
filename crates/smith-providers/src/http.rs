//! Shared HTTP plumbing: POST with retries, then SSE bytes → provider events.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures_util::StreamExt;
use futures_util::stream::{self, BoxStream};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue, RETRY_AFTER};
use serde_json::Value;
use smith_oauth::chatgpt::{self, ChatGpt};

use crate::sse::{SseEvent, SseParser};
use crate::{EventStream, HttpOptions, ProviderError, StreamEvent};

const MAX_ERROR_BODY: usize = 2000;
const MAX_RETRY_DELAY: Duration = Duration::from_secs(60);

#[derive(Debug, Clone)]
pub(crate) struct Http {
    client: reqwest::Client,
    options: HttpOptions,
    /// The sign-in whose token goes with each request, in place of a fixed key in the headers.
    sign_in: Option<Arc<ChatGpt>>,
}

impl Http {
    pub(crate) fn new(options: HttpOptions) -> Result<Self, ProviderError> {
        let client = reqwest::Client::builder()
            .connect_timeout(options.connect_timeout)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("agent-smith/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| ProviderError::Config(format!("HTTP client: {}", error_chain(&e))))?;
        Ok(Self {
            client,
            options,
            sign_in: None,
        })
    }

    /// The same, sending `sign_in`'s token with each request.
    pub(crate) fn signed_in(mut self, sign_in: Arc<ChatGpt>) -> Self {
        self.sign_in = Some(sign_in);
        self
    }

    /// POSTs `body` and returns the provider's event stream, retrying transient failures before it starts.
    pub(crate) fn stream<D: Decoder>(
        &self,
        url: String,
        headers: HeaderMap,
        body: Value,
        decoder: D,
    ) -> EventStream {
        let this = self.clone();
        let started = async move {
            match this.post(&url, headers, &body).await {
                Ok(resp) => decode(resp, decoder, this.options.idle_timeout).boxed(),
                Err(e) => stream::iter([Err(e)]).boxed(),
            }
        };
        stream::once(started).flatten().boxed()
    }

    async fn post(
        &self,
        url: &str,
        headers: HeaderMap,
        body: &Value,
    ) -> Result<reqwest::Response, ProviderError> {
        let body = Bytes::from(
            serde_json::to_vec(body)
                .map_err(|e| ProviderError::Protocol(format!("encoding request: {e}")))?,
        );
        let mut headers = headers;
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        let mut attempt = 0;
        // The token OpenAI refused, once: the next request goes with a renewed one.
        let mut refused: Option<String> = None;
        loop {
            let mut token = None;
            if let Some(sign_in) = &self.sign_in {
                let current = sign_in
                    .access_token(refused.as_deref())
                    .await
                    .map_err(sign_in_error)?;
                let mut value = HeaderValue::from_str(&format!("Bearer {current}"))
                    .map_err(|_| ProviderError::Plan("the saved sign-in is damaged".into()))?;
                value.set_sensitive(true);
                headers.insert(AUTHORIZATION, value);
                token = Some(current);
            }
            let send = self
                .client
                .post(url)
                .headers(headers.clone())
                .body(body.clone())
                .send();
            // A server can accept the request and then say nothing (an overloaded local server, a dead proxy).
            // Not retried: a slow server would only be asked to redo the same work.
            let Ok(sent) = tokio::time::timeout(self.options.idle_timeout, send).await else {
                return Err(ProviderError::Network(format!(
                    "no response from {url} within {:.1}s",
                    self.options.idle_timeout.as_secs_f64()
                )));
            };
            let retry_in = match sent {
                Ok(resp) if resp.status().is_success() => return Ok(resp),
                Ok(resp) if resp.status() == 401 && token.is_some() && refused.is_none() => {
                    refused = token;
                    continue;
                }
                // On a plan, what the error says decides whether to ask again, not its status alone.
                Ok(resp) if self.sign_in.is_some() => {
                    let status = resp.status().as_u16();
                    let wait = retry_after(resp.headers()).unwrap_or_else(|| backoff(attempt));
                    let body = error_body(resp, self.options.idle_timeout).await;
                    let json: Value = serde_json::from_str(&body).unwrap_or_default();
                    let code = chatgpt::error_code(&json).unwrap_or_default();
                    if !retryable(status)
                        || chatgpt::is_final(&code)
                        || attempt >= self.options.max_retries
                    {
                        let param = json["error"]["param"].as_str();
                        return Err(match chatgpt::explain(&code, param) {
                            Some(why) => ProviderError::Plan(why),
                            None => ProviderError::Http {
                                url: url.to_owned(),
                                status,
                                body,
                            },
                        });
                    }
                    wait
                }
                Ok(resp) => {
                    let status = resp.status().as_u16();
                    if !retryable(status) || attempt >= self.options.max_retries {
                        let body = error_body(resp, self.options.idle_timeout).await;
                        return Err(ProviderError::Http {
                            url: url.to_owned(),
                            status,
                            body,
                        });
                    }
                    retry_after(resp.headers()).unwrap_or_else(|| backoff(attempt))
                }
                Err(e) => {
                    if attempt >= self.options.max_retries || !(e.is_connect() || e.is_timeout()) {
                        return Err(ProviderError::Network(error_chain(&e.without_url())));
                    }
                    backoff(attempt)
                }
            };
            attempt += 1;
            tokio::time::sleep(retry_in.min(MAX_RETRY_DELAY)).await;
        }
    }
}

/// "outer: cause: root cause" — reqwest's own messages ("builder error") hide the useful part.
fn error_chain(e: &dyn std::error::Error) -> String {
    let mut msg = e.to_string();
    let mut source = e.source();
    while let Some(s) = source {
        msg.push_str(": ");
        msg.push_str(&s.to_string());
        source = s.source();
    }
    msg
}

fn sign_in_error(e: chatgpt::Error) -> ProviderError {
    match e {
        chatgpt::Error::Network(_) => ProviderError::Network(e.to_string()),
        e => ProviderError::Plan(e.to_string()),
    }
}

fn retryable(status: u16) -> bool {
    matches!(status, 408 | 429 | 500 | 502 | 503 | 504 | 529)
}

fn backoff(attempt: u32) -> Duration {
    Duration::from_millis(500u64.saturating_mul(1 << attempt.min(6)))
}

fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    headers
        .get(RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()
        .map(Duration::from_secs)
}

/// The start of an error response: reads at most `MAX_ERROR_BODY` bytes within a short total deadline.
async fn error_body(mut resp: reqwest::Response, idle: Duration) -> String {
    let deadline = tokio::time::Instant::now() + idle.min(Duration::from_secs(5));
    let mut bytes = Vec::new();
    while bytes.len() <= MAX_ERROR_BODY {
        let Some(remaining) = deadline.checked_duration_since(tokio::time::Instant::now()) else {
            break;
        };
        match tokio::time::timeout(remaining, resp.chunk()).await {
            Ok(Ok(Some(chunk))) => {
                let take = (MAX_ERROR_BODY + 1)
                    .saturating_sub(bytes.len())
                    .min(chunk.len());
                bytes.extend_from_slice(&chunk[..take]);
            }
            _ => break,
        }
    }
    let mut body = String::from_utf8_lossy(&bytes).into_owned();
    smith_util::truncate_bytes(&mut body, MAX_ERROR_BODY);
    body
}

/// Turns SSE events into provider events. Implementations push into `out`.
pub(crate) trait Decoder: Send + 'static {
    fn on_event(&mut self, event: SseEvent, out: &mut VecDeque<Result<StreamEvent, ProviderError>>);
    /// Called once when the body ends.
    fn finish(&mut self, out: &mut VecDeque<Result<StreamEvent, ProviderError>>);
}

struct State<D> {
    body: BoxStream<'static, reqwest::Result<Bytes>>,
    parser: SseParser,
    decoder: D,
    pending: VecDeque<Result<StreamEvent, ProviderError>>,
    idle: Duration,
    done: bool,
}

fn decode<D: Decoder>(
    resp: reqwest::Response,
    decoder: D,
    idle: Duration,
) -> impl futures_util::Stream<Item = Result<StreamEvent, ProviderError>> + Send + 'static {
    let state = State {
        body: resp.bytes_stream().boxed(),
        parser: SseParser::default(),
        decoder,
        pending: VecDeque::new(),
        idle,
        done: false,
    };
    stream::unfold(state, |mut st| async move {
        loop {
            if let Some(item) = st.pending.pop_front() {
                if item.is_err() {
                    st.done = true;
                    st.pending.clear();
                }
                return Some((item, st));
            }
            if st.done {
                return None;
            }
            match tokio::time::timeout(st.idle, st.body.next()).await {
                Err(_) => {
                    st.done = true;
                    return Some((Err(ProviderError::IdleTimeout(st.idle)), st));
                }
                Ok(Some(Ok(bytes))) => match st.parser.try_push(&bytes) {
                    Ok(events) => {
                        for ev in events {
                            st.decoder.on_event(ev, &mut st.pending);
                        }
                    }
                    Err(msg) => {
                        st.done = true;
                        return Some((Err(ProviderError::Protocol(msg.to_owned())), st));
                    }
                },
                Ok(Some(Err(e))) => {
                    st.done = true;
                    return Some((
                        Err(ProviderError::Network(error_chain(&e.without_url()))),
                        st,
                    ));
                }
                Ok(None) => {
                    if let Some(ev) = st.parser.finish() {
                        st.decoder.on_event(ev, &mut st.pending);
                    }
                    st.decoder.finish(&mut st.pending);
                    st.done = true;
                }
            }
        }
    })
}
