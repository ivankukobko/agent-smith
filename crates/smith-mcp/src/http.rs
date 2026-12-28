//! The streamable HTTP transport (MCP 2025-06-18): every message is a POST to one endpoint; the answer to a
//! request comes back as a JSON body or as an SSE stream that carries it (possibly after requests and
//! notifications from the server, which are answered "method not found" and ignored).
//!
//! - The session id the server assigns in its `initialize` answer is sent back on every later message; when the
//!   server forgets it (404), the client starts a new session.
//! - Redirects are not followed, so credentials can't be forwarded to another host.
//! - Credentials are configured headers and, if the user signed in, an OAuth bearer token from a
//!   [`TokenSource`]: on a 401 the token is refreshed once before giving up.
//! - The server-to-client GET stream and resumption (`Last-Event-ID`) are not used: tools don't need them.

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use futures_util::StreamExt;
use futures_util::future::BoxFuture;
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, WWW_AUTHENTICATE};
use reqwest::{Response, StatusCode, Url};
use serde_json::{Value, json};
use smith_util::lock;

use crate::client::{MAX_MESSAGE_BYTES, McpError, Transport, response_result};

/// How long a notification may take.
const NOTIFY_TIMEOUT: Duration = Duration::from_secs(30);

/// The runtime HTTP calls run on. The client is synchronous, so it blocks on this from its own threads (never a
/// runtime's worker thread); being static, it is never dropped inside an async context.
pub(crate) fn runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("smith-mcp-http")
            .enable_all()
            .build()
            .unwrap_or_else(|e| panic!("cannot start the MCP HTTP runtime: {e}"))
    })
}

/// An HTTP client for MCP servers: no redirects, smith's user agent.
pub(crate) fn http_client() -> Result<reqwest::Client, McpError> {
    let _runtime = runtime().enter();
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(15))
        .user_agent(concat!("agent-smith/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| McpError::Http(format!("cannot create an HTTP client: {e}")))
}

/// Whether credentials may be sent to `url`: HTTPS, or plain HTTP to this machine only.
pub(crate) fn url_allowed(url: &Url) -> bool {
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    match url.scheme() {
        "https" => url.host().is_some(),
        "http" => is_loopback_url(url),
        _ => false,
    }
}

pub(crate) fn is_loopback_url(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(d)) => d.trim_end_matches('.').eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

/// Whether a discovered OAuth endpoint `endpoint` may be contacted for `resource`.
/// Remote `https://` MCP servers may only direct OAuth requests to remote `https://` endpoints (never
/// loopback, private or otherwise non-public IP literals). Names are checked when connecting: see [`OAuthHttp`].
pub(crate) fn oauth_endpoint_allowed(endpoint: &Url, resource: &Url) -> bool {
    if !url_allowed(endpoint) {
        return false;
    }
    if is_loopback_url(resource) {
        return true;
    }
    if endpoint.scheme() != "https" || is_loopback_url(endpoint) {
        return false;
    }
    match endpoint.host() {
        Some(url::Host::Ipv4(ip)) => smith_tools::is_public(ip.into()),
        Some(url::Host::Ipv6(ip)) => smith_tools::is_public(ip.into()),
        Some(url::Host::Domain(d)) => !d.is_empty(),
        None => false,
    }
}

/// The HTTP client for signing in to one server and refreshing its tokens. The server chooses where those
/// requests go (its metadata names the authorization server and its endpoints), so a server on the internet may
/// only send smith to public addresses: [`OAuthHttp::checked`] and the client's resolver see to that, through a
/// proxy too. A server on the user's own network (every address private, or this machine) may name endpoints
/// there as well; its own name stays pinned to the addresses it had when this was made.
pub(crate) struct OAuthHttp {
    pub(crate) client: reqwest::Client,
    /// `None` for a server on the user's own network.
    egress: Option<smith_tools::Egress>,
}

impl OAuthHttp {
    pub(crate) async fn for_resource(resource: &Url) -> Result<Self, McpError> {
        Self::with_egress(resource, smith_tools::Egress::from_env(false)).await
    }

    pub(crate) async fn with_egress(
        resource: &Url,
        egress: smith_tools::Egress,
    ) -> Result<Self, McpError> {
        let failed =
            |e: reqwest::Error| McpError::Http(format!("cannot create an HTTP client: {e}"));
        // Runs on the MCP runtime already (callers await it there), so the client needs no `enter`.
        let local = if is_loopback_url(resource) {
            Some(Vec::new())
        } else {
            match resource.host() {
                Some(url::Host::Ipv4(ip)) => (!smith_tools::is_public(ip.into())).then(Vec::new),
                Some(url::Host::Ipv6(ip)) => (!smith_tools::is_public(ip.into())).then(Vec::new),
                Some(url::Host::Domain(name)) => {
                    let port = resource.port_or_known_default().unwrap_or(443);
                    // A name that doesn't resolve here, or has any public address, gets the internet's rules.
                    egress
                        .lookup(name, port)
                        .await
                        .ok()
                        .filter(|addrs| {
                            !addrs.is_empty()
                                && addrs.iter().all(|a| !smith_tools::is_public(a.ip()))
                        })
                        .map(|addrs| vec![(name.to_owned(), addrs)])
                }
                None => None,
            }
        };
        let Some(pins) = local else {
            let client = egress
                .client_builder()
                .connect_timeout(Duration::from_secs(15))
                .user_agent(concat!("agent-smith/", env!("CARGO_PKG_VERSION")))
                .build()
                .map_err(failed)?;
            return Ok(Self {
                client,
                egress: Some(egress),
            });
        };
        let mut builder = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(15))
            .user_agent(concat!("agent-smith/", env!("CARGO_PKG_VERSION")));
        for (name, addrs) in &pins {
            builder = builder.resolve_to_addrs(name, addrs);
        }
        Ok(Self {
            client: builder.build().map_err(failed)?,
            egress: None,
        })
    }

    /// A client with no address checks, as for a server on the user's network: tests use it to check the
    /// endpoint rules on their own.
    #[cfg(test)]
    pub(crate) fn unguarded() -> Self {
        Self {
            client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(2))
                .build()
                .expect("client"),
            egress: None,
        }
    }

    /// `endpoint`, if a sign-in request may be sent there.
    pub(crate) async fn checked(&self, endpoint: &str) -> Result<Url, McpError> {
        let url = Url::parse(endpoint)
            .map_err(|e| McpError::Protocol(format!("bad endpoint {endpoint:?}: {e}")))?;
        if !url_allowed(&url) {
            return Err(McpError::Protocol(format!(
                "refusing the endpoint {endpoint:?}: it must be https://"
            )));
        }
        if let Some(egress) = &self.egress {
            egress.check(&url).await.map_err(|why| {
                McpError::Protocol(format!("refusing the endpoint {endpoint:?}: {why}"))
            })?;
        }
        Ok(url)
    }

    /// `endpoint`, if the user's browser may be sent there. smith's own requests check the address as they connect;
    /// the browser doesn't, so the name is looked up here.
    pub(crate) async fn checked_page(&self, endpoint: &str) -> Result<Url, McpError> {
        let url = self.checked(endpoint).await?;
        // Through a proxy, `checked` has done all that can be done: the name may not resolve on this machine.
        if let (Some(egress), Some(url::Host::Domain(name))) = (&self.egress, url.host())
            && egress.proxy_for(&url).is_none()
        {
            let refused = |why: String| {
                McpError::Protocol(format!("refusing the sign-in page {endpoint:?}: {why}"))
            };
            let port = url.port_or_known_default().unwrap_or(443);
            let addrs = egress
                .lookup(name, port)
                .await
                .map_err(|e| refused(format!("cannot look up {name}: {e}")))?;
            if addrs.is_empty() {
                return Err(refused(format!("{name} has no address")));
            }
            if let Some(addr) = addrs.iter().find(|a| !smith_tools::is_public(a.ip())) {
                return Err(refused(format!(
                    "{name} leads to {}, which isn't on the internet",
                    addr.ip()
                )));
            }
        }
        Ok(url)
    }
}

/// Supplies a bearer token for a server.
pub trait TokenSource: Send + Sync + fmt::Debug {
    /// The current token; `refresh` after the server refused it. The error says what the user should do.
    fn token(&self, refresh: bool) -> BoxFuture<'_, Result<String, String>>;
}

/// A remote server.
pub(crate) struct HttpServer {
    url: Url,
    client: reqwest::Client,
    /// Configured headers, values marked sensitive.
    headers: HeaderMap,
    auth: Option<Arc<dyn TokenSource>>,
    /// The bearer token last used.
    token: Mutex<Option<String>>,
    session: Mutex<Option<String>>,
    /// The protocol version agreed in `initialize`, sent on every later request.
    protocol: Mutex<Option<String>>,
    next_id: AtomicU64,
}

impl fmt::Debug for HttpServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpServer")
            .field("url", &self.url.as_str())
            .field("has_token", &lock(&self.token).is_some())
            .field("has_session", &lock(&self.session).is_some())
            .finish()
    }
}

impl HttpServer {
    pub(crate) fn new(
        url: &str,
        headers: &[(String, String)],
        auth: Option<Arc<dyn TokenSource>>,
    ) -> Result<Self, McpError> {
        let url = Url::parse(url).map_err(|e| McpError::Http(format!("bad url {url:?}: {e}")))?;
        if !url_allowed(&url) {
            return Err(McpError::Http(format!(
                "{url} is neither https:// nor http:// on this machine"
            )));
        }
        let mut map = HeaderMap::new();
        for (name, value) in headers {
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|e| McpError::Http(format!("bad header name {name:?}: {e}")))?;
            let mut value = HeaderValue::from_str(value)
                .map_err(|_| McpError::Http(format!("bad value for header {name}")))?;
            value.set_sensitive(true);
            map.insert(name, value);
        }
        Ok(Self {
            url,
            client: http_client()?,
            headers: map,
            auth,
            token: Mutex::new(None),
            session: Mutex::new(None),
            protocol: Mutex::new(None),
            next_id: AtomicU64::new(1),
        })
    }

    async fn post(&self, message: &Value) -> Result<Response, McpError> {
        let mut request = self
            .client
            .post(self.url.clone())
            .headers(self.headers.clone())
            .header(CONTENT_TYPE, "application/json")
            .header(ACCEPT, "application/json, text/event-stream")
            .body(message.to_string());
        if let Some(version) = lock(&self.protocol).clone() {
            request = request.header("mcp-protocol-version", version);
        }
        if let Some(session) = lock(&self.session).clone() {
            request = request.header("mcp-session-id", session);
        }
        if let Some(token) = lock(&self.token).clone() {
            request = request.bearer_auth(token);
        }
        request
            .send()
            .await
            .map_err(|e| McpError::Http(format!("cannot reach {}: {}", self.url, error_chain(&e))))
    }

    /// Sends `message`; for a request (`id`), returns its result.
    async fn exchange(&self, message: &Value, id: Option<u64>) -> Result<Option<Value>, McpError> {
        let mut refreshed = false;
        loop {
            if let Some(auth) = &self.auth {
                let token = auth
                    .token(refreshed)
                    .await
                    .map_err(McpError::Unauthorized)?;
                *lock(&self.token) = Some(token);
            }
            let response = self.post(message).await?;
            let status = response.status();
            if status == StatusCode::UNAUTHORIZED {
                if self.auth.is_some() && !refreshed {
                    refreshed = true;
                    continue;
                }
                return Err(McpError::Unauthorized(unauthorized_message(&response)));
            }
            if status == StatusCode::NOT_FOUND && lock(&self.session).is_some() {
                return Err(McpError::SessionExpired);
            }
            if !status.is_success() {
                let body = read_capped(response).await.unwrap_or_default();
                let head: String = String::from_utf8_lossy(&body).chars().take(300).collect();
                return Err(McpError::Http(format!(
                    "HTTP {status} from {}: {head}",
                    self.url
                )));
            }
            if let Some(session) = response
                .headers()
                .get("mcp-session-id")
                .and_then(|v| v.to_str().ok())
            {
                let mut current = lock(&self.session);
                if current.is_none() {
                    *current = Some(session.to_owned());
                }
            }
            let Some(id) = id else {
                return Ok(None);
            };
            if status == StatusCode::ACCEPTED {
                return Err(McpError::Protocol(
                    "the server accepted a request without answering".into(),
                ));
            }
            let is_stream = response
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.split(';').next())
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("text/event-stream"));
            return if is_stream {
                self.read_stream(response, id).await.map(Some)
            } else {
                let body = read_capped(response).await?;
                let message: Value = serde_json::from_slice(&body)
                    .map_err(|e| McpError::Protocol(format!("not JSON: {e}")))?;
                match self.answer(&message, id).await {
                    Some(result) => result.map(Some),
                    None => Err(McpError::Protocol(
                        "the answer is for another request".into(),
                    )),
                }
            };
        }
    }

    /// Reads SSE events until the answer to request `id` arrives.
    async fn read_stream(&self, response: Response, id: u64) -> Result<Value, McpError> {
        const MAX_SERVER_REQUESTS: usize = 64;
        let mut stream = response.bytes_stream();
        let mut pending: Vec<u8> = Vec::new();
        let mut data = String::new();
        let mut total = 0usize;
        let mut server_requests = 0usize;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk
                .map_err(|e| McpError::Http(format!("the stream broke: {}", error_chain(&e))))?;
            total += chunk.len();
            if total > MAX_MESSAGE_BYTES {
                return Err(McpError::Protocol("the answer is too large".into()));
            }
            pending.extend_from_slice(&chunk);
            let mut cursor = 0usize;
            while let Some(rel) = pending[cursor..].iter().position(|b| *b == b'\n') {
                let end = cursor + rel;
                let line = String::from_utf8_lossy(&pending[cursor..end]);
                let line = line.trim_end_matches('\r');
                cursor = end + 1;
                if line.is_empty() {
                    if let Some(result) = self
                        .event(&mut data, id, &mut server_requests, MAX_SERVER_REQUESTS)
                        .await
                    {
                        return result;
                    }
                } else if let Some(value) = line.strip_prefix("data:") {
                    if !data.is_empty() {
                        data.push('\n');
                    }
                    data.push_str(value.strip_prefix(' ').unwrap_or(value));
                }
            }
            if cursor > 0 {
                pending.drain(..cursor);
            }
        }
        if !pending.is_empty() {
            let line = String::from_utf8_lossy(&pending);
            let line = line.trim_end_matches('\r');
            if let Some(value) = line.strip_prefix("data:") {
                if !data.is_empty() {
                    data.push('\n');
                }
                data.push_str(value.strip_prefix(' ').unwrap_or(value));
            }
        }
        if let Some(result) = self
            .event(&mut data, id, &mut server_requests, MAX_SERVER_REQUESTS)
            .await
        {
            return result;
        }
        Err(McpError::Protocol(
            "the stream ended without an answer".into(),
        ))
    }

    async fn event(
        &self,
        data: &mut String,
        id: u64,
        server_requests: &mut usize,
        max_server_requests: usize,
    ) -> Option<Result<Value, McpError>> {
        if data.is_empty() {
            return None;
        }
        let message = serde_json::from_str::<Value>(&std::mem::take(data)).ok()?;
        if message.get("method").is_some() && message.get("id").is_some() {
            if *server_requests >= max_server_requests {
                return Some(Err(McpError::Protocol(
                    "too many server requests in one SSE stream".into(),
                )));
            }
            *server_requests += 1;
        }
        self.answer(&message, id).await
    }

    /// The result if `message` answers request `id`; server requests get "method not found".
    async fn answer(&self, message: &Value, id: u64) -> Option<Result<Value, McpError>> {
        if message.get("method").is_some() {
            if let Some(request_id) = message.get("id") {
                let reply = json!({
                    "jsonrpc": "2.0",
                    "id": request_id,
                    "error": {"code": -32601, "message": "not supported by agent-smith"},
                });
                let _ = self.post(&reply).await;
            }
            return None;
        }
        (message.get("id").and_then(Value::as_u64) == Some(id)).then(|| response_result(message))
    }
}

impl Transport for HttpServer {
    fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, McpError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        // The timer is made inside the runtime: it needs its time driver.
        let answer = runtime().block_on(async {
            tokio::time::timeout(timeout, self.exchange(&message, Some(id))).await
        });
        match answer {
            Err(_) => {
                // Best-effort cancellation with a short timeout so a hung server doesn't double wait time.
                let message = json!({
                    "jsonrpc": "2.0",
                    "method": "notifications/cancelled",
                    "params": {"requestId": id, "reason": "timed out"},
                });
                let _ = runtime().block_on(async {
                    tokio::time::timeout(Duration::from_secs(2), self.exchange(&message, None))
                        .await
                });
                Err(McpError::Timeout(timeout))
            }
            Ok(Err(e)) => Err(e),
            Ok(Ok(result)) => {
                let result = result.unwrap_or(Value::Null);
                if method == "initialize"
                    && let Some(version) = result["protocolVersion"].as_str()
                {
                    *lock(&self.protocol) = Some(version.to_owned());
                }
                Ok(result)
            }
        }
    }

    fn notify(&self, method: &str, params: Value) -> Result<(), McpError> {
        let message = json!({"jsonrpc": "2.0", "method": method, "params": params});
        match runtime().block_on(async {
            tokio::time::timeout(NOTIFY_TIMEOUT, self.exchange(&message, None)).await
        }) {
            Ok(result) => result.map(|_| ()),
            Err(_) => Err(McpError::Timeout(NOTIFY_TIMEOUT)),
        }
    }

    fn reset(&self) {
        *lock(&self.session) = None;
        *lock(&self.protocol) = None;
    }
}

impl Drop for HttpServer {
    /// Ends the session, without waiting (this may run inside an async context).
    fn drop(&mut self) {
        let Some(session) = lock(&self.session).take() else {
            return;
        };
        let mut request = self
            .client
            .delete(self.url.clone())
            .headers(self.headers.clone())
            .header("mcp-session-id", session);
        if let Some(version) = lock(&self.protocol).clone() {
            request = request.header("mcp-protocol-version", version);
        }
        if let Some(token) = lock(&self.token).clone() {
            request = request.bearer_auth(token);
        }
        runtime().spawn(async move {
            let _ = tokio::time::timeout(Duration::from_secs(5), request.send()).await;
        });
    }
}

/// Reads a body, refusing one larger than a message may be.
pub(crate) async fn read_capped(response: Response) -> Result<Vec<u8>, McpError> {
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| McpError::Http(format!("cannot read the answer: {e}")))?;
        if body.len() + chunk.len() > MAX_MESSAGE_BYTES {
            return Err(McpError::Protocol("the answer is too large".into()));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn unauthorized_message(response: &Response) -> String {
    let detail = response
        .headers()
        .get(WWW_AUTHENTICATE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| auth_param(v, "error_description"));
    match detail {
        Some(d) => format!("the server refused the credentials ({d})"),
        None => "the server needs credentials".to_owned(),
    }
}

/// A parameter of a `WWW-Authenticate` header: `name="value"` or `name=token`.
pub(crate) fn auth_param(header: &str, name: &str) -> Option<String> {
    let mut rest = header;
    while let Some(at) = rest.find(name) {
        let before = rest[..at].chars().next_back();
        let after = &rest[at + name.len()..];
        rest = after;
        if before.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        let Some(value) = after.trim_start().strip_prefix('=') else {
            continue;
        };
        let value = value.trim_start();
        return Some(match value.strip_prefix('"') {
            Some(quoted) => quoted.split('"').next().unwrap_or_default().to_owned(),
            None => value
                .split([',', ' '])
                .next()
                .unwrap_or_default()
                .to_owned(),
        });
    }
    None
}

/// An error with its causes, which reqwest keeps out of `Display`.
pub(crate) fn error_chain(e: &dyn std::error::Error) -> String {
    let mut text = e.to_string();
    let mut source = e.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_params_are_parsed() {
        let header = r#"Bearer realm="mcp", resource_metadata="https://a.example/.well-known/oauth-protected-resource", scope="read write""#;
        assert_eq!(
            auth_param(header, "resource_metadata").as_deref(),
            Some("https://a.example/.well-known/oauth-protected-resource")
        );
        assert_eq!(auth_param(header, "scope").as_deref(), Some("read write"));
        assert_eq!(auth_param(header, "realm").as_deref(), Some("mcp"));
        assert_eq!(
            auth_param(r#"Bearer error=invalid_token, x=1"#, "error").as_deref(),
            Some("invalid_token")
        );
        assert_eq!(auth_param(header, "metadata"), None);
    }

    #[test]
    fn credentials_go_only_to_https_or_this_machine() {
        let ok = |u: &str| url_allowed(&Url::parse(u).expect("url"));
        assert!(ok("https://mcp.example.com/mcp"));
        assert!(ok("http://127.0.0.1:8080/mcp"));
        assert!(ok("http://localhost/mcp"));
        assert!(!ok("http://mcp.example.com/mcp"));
        assert!(!ok("ftp://mcp.example.com"));
    }

    #[test]
    fn a_server_on_the_internet_names_only_public_endpoints() {
        let resource = Url::parse("https://mcp.example.com/mcp").expect("url");
        let ok = |u: &str| oauth_endpoint_allowed(&Url::parse(u).expect("url"), &resource);
        assert!(ok("https://auth.example.com/token"));
        assert!(ok("https://93.184.215.14/token"));
        for refused in [
            "https://localhost./token",
            "https://LOCALHOST/token",
            "https://127.0.0.1/token",
            "https://169.254.169.254/latest/meta-data/",
            "https://10.0.0.1/token",
            "https://192.0.2.1/token",
            "https://198.18.0.1/token",
            "https://255.255.255.255/token",
            "https://[2001:db8::1]/token",
            "https://[2002:a9fe:a9fe::1]/token",
            "https://[2001::1]/token",
            "https://[64:ff9b::a9fe:a9fe]/token",
            "http://auth.example.com/token",
        ] {
            assert!(!ok(refused), "{refused}");
        }
        // A server on this machine may use endpoints here too.
        let local = Url::parse("http://localhost.:8080/mcp").expect("url");
        assert!(oauth_endpoint_allowed(
            &Url::parse("http://127.0.0.1:9000/token").expect("url"),
            &local
        ));
    }

    #[tokio::test]
    async fn names_lead_only_to_public_addresses_for_a_server_on_the_internet() {
        let ip = |s: &str| -> std::net::IpAddr { s.parse().expect("ip") };
        let hosts = [
            ("mcp.example.com", vec![ip("93.184.215.14")]),
            ("auth.example.com", vec![ip("93.184.215.15")]),
            ("internal.example.com", vec![ip("169.254.169.254")]),
            (
                "mixed.example.com",
                vec![ip("93.184.215.16"), ip("10.0.0.1")],
            ),
            ("mcp.corp", vec![ip("10.1.2.3")]),
            ("sso.corp", vec![ip("10.1.2.4")]),
        ];
        let hosts: Vec<(&str, &[std::net::IpAddr])> =
            hosts.iter().map(|(n, ips)| (*n, ips.as_slice())).collect();
        let egress = || smith_tools::Egress::with_hosts(false, &hosts);

        let public = Url::parse("https://mcp.example.com/mcp").expect("url");
        let http = OAuthHttp::with_egress(&public, egress())
            .await
            .expect("client");
        assert!(
            http.egress.is_some(),
            "a public server gets the internet's rules"
        );
        assert!(http.checked("https://auth.example.com/token").await.is_ok());
        // Without a proxy, the resolver checks names as it connects.
        let refused = http
            .client
            .post("https://internal.example.com/token")
            .send()
            .await
            .expect_err("a name for the metadata service");
        assert!(
            error_chain(&refused).contains("169.254.169.254"),
            "{}",
            error_chain(&refused)
        );

        // Any public address, or none known, means the internet's rules.
        for resource in [
            "https://mixed.example.com/mcp",
            "https://unknown.example.com/mcp",
        ] {
            let resource = Url::parse(resource).expect("url");
            let http = OAuthHttp::with_egress(&resource, egress())
                .await
                .expect("client");
            assert!(http.egress.is_some(), "{resource}");
        }
        // A server on the user's network may use endpoints there.
        for resource in [
            "https://mcp.corp/mcp",
            "http://127.0.0.1:8080/mcp",
            "https://10.0.0.7/mcp",
        ] {
            let resource = Url::parse(resource).expect("url");
            let http = OAuthHttp::with_egress(&resource, egress())
                .await
                .expect("client");
            assert!(http.egress.is_none(), "{resource}");
        }
    }
}
