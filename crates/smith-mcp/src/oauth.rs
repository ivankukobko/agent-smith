//! OAuth for remote MCP servers (the MCP authorization spec, 2025-06-18): the authorization code flow with PKCE
//! as a public client, from the terminal.
//!
//! `smith mcp login <server>`:
//! 1. finds the authorization server: the `resource_metadata` of the server's 401 answer or its
//!    `/.well-known/oauth-protected-resource` (RFC 9728), then that server's metadata (RFC 8414 or OpenID);
//! 2. registers smith as a client (RFC 7591) unless `oauth.client_id` is configured;
//! 3. opens the browser on the authorization page, with a `resource` indicator (RFC 8707) naming the MCP
//!    server, and waits for the redirect on `http://127.0.0.1:<port>/callback`;
//! 4. trades the code for tokens and keeps them in `<state>/mcp-auth.json` (0600), filed under the server's
//!    name and URL, so they are never sent to another server.
//!
//! Sessions then send the access token and refresh it when it expires or the server refuses it.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use futures_util::future::BoxFuture;
use reqwest::header::{ACCEPT, CONTENT_TYPE, WWW_AUTHENTICATE};
use reqwest::{StatusCode, Url};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::client::McpError;
use crate::http::{
    OAuthHttp, TokenSource, auth_param, error_chain, oauth_endpoint_allowed, read_capped, runtime,
    url_allowed,
};

/// Tokens expiring sooner than this are refreshed before use.
const EXPIRY_MARGIN_SECS: u64 = 60;

/// A remote server, as OAuth needs it.
#[derive(Clone, PartialEq, Eq)]
pub struct OAuthTarget {
    pub name: String,
    pub url: String,
    /// Configured headers (sent while probing the server).
    pub headers: Vec<(String, String)>,
    pub client_id: Option<String>,
    pub scopes: Vec<String>,
}

impl fmt::Debug for OAuthTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let keys: Vec<&str> = self.headers.iter().map(|(k, _)| k.as_str()).collect();
        f.debug_struct("OAuthTarget")
            .field("name", &self.name)
            .field("url", &self.url)
            .field("header_keys", &keys)
            .field("client_id", &self.client_id)
            .field("scopes", &self.scopes)
            .finish()
    }
}

impl OAuthTarget {
    fn key(&self) -> String {
        format!("{} {}", self.name, self.url)
    }
}

/// What a sign-in leaves behind.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Credentials {
    pub client_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    pub token_endpoint: String,
    /// The MCP server the tokens are for (the `resource` indicator).
    pub resource: String,
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    /// Unix seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials")
            .field("client_id", &self.client_id)
            .field("token_endpoint", &self.token_endpoint)
            .field("resource", &self.resource)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// Signed-in servers: `<state dir>/mcp-auth.json`, readable by the user only.
#[derive(Debug, Clone)]
pub struct AuthStore {
    path: PathBuf,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct AuthFile {
    servers: BTreeMap<String, Credentials>,
}

static AUTH_FILE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
const OAUTH_HTTP_TIMEOUT: Duration = Duration::from_secs(30);

impl AuthStore {
    pub fn new(state_dir: &Path) -> Self {
        Self {
            path: state_dir.join("mcp-auth.json"),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn get(&self, target: &OAuthTarget) -> io::Result<Option<Credentials>> {
        let _lock = smith_util::lock(&AUTH_FILE_LOCK);
        Ok(self.load()?.servers.remove(&target.key()))
    }

    pub fn put(&self, target: &OAuthTarget, credentials: Credentials) -> io::Result<()> {
        let _lock = smith_util::lock(&AUTH_FILE_LOCK);
        let mut file = self.load()?;
        file.servers.insert(target.key(), credentials);
        self.save(&file)
    }

    /// Forgets the server's tokens; whether there were any.
    pub fn remove(&self, target: &OAuthTarget) -> io::Result<bool> {
        let _lock = smith_util::lock(&AUTH_FILE_LOCK);
        let mut file = self.load()?;
        let had = file.servers.remove(&target.key()).is_some();
        if had {
            self.save(&file)?;
        }
        Ok(had)
    }

    fn load(&self) -> io::Result<AuthFile> {
        match fs::read_to_string(&self.path) {
            Ok(text) => serde_json::from_str(&text).map_err(io::Error::other),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(AuthFile::default()),
            Err(e) => Err(e),
        }
    }

    fn save(&self, file: &AuthFile) -> io::Result<()> {
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
            }
        }
        let bytes = serde_json::to_vec_pretty(file).map_err(io::Error::other)?;
        smith_util::private::write_atomic(&self.path, &bytes)
    }
}

/// Endpoints of an authorization server.
#[derive(Debug, Clone, PartialEq, Eq)]
struct AuthServer {
    authorization_endpoint: String,
    token_endpoint: String,
    registration_endpoint: Option<String>,
    /// Scopes the resource asked for or supports.
    scopes: Vec<String>,
}

/// Signs in to `target` in the browser: `open` is given the authorization URL (and should show it to the user
/// too); the redirect must arrive within `wait`.
pub fn login(
    target: &OAuthTarget,
    store: &AuthStore,
    open: &dyn Fn(&str),
    wait: Duration,
) -> Result<(), McpError> {
    let mut resource = Url::parse(&target.url)
        .map_err(|e| McpError::Http(format!("bad url {:?}: {e}", target.url)))?;
    // RFC 8707 §2: resource indicators must not include a fragment component.
    resource.set_fragment(None);
    if !url_allowed(&resource) {
        return Err(McpError::Http(format!(
            "{resource} is neither https:// nor http:// on this machine"
        )));
    }
    let client = runtime().block_on(OAuthHttp::for_resource(&resource))?;
    let server = runtime()
        .block_on(async {
            tokio::time::timeout(OAUTH_HTTP_TIMEOUT, discover(&client, target, &resource)).await
        })
        .map_err(|_| McpError::Timeout(OAUTH_HTTP_TIMEOUT))??;

    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| McpError::Http(format!("cannot listen for the sign-in redirect: {e}")))?;
    let port = listener
        .local_addr()
        .map_err(|e| McpError::Http(e.to_string()))?
        .port();
    let redirect_uri = format!("http://127.0.0.1:{port}/callback");

    let (client_id, client_secret) = match &target.client_id {
        Some(id) => (id.clone(), None),
        None => {
            let endpoint = server.registration_endpoint.as_deref().ok_or_else(|| {
                McpError::Http(format!(
                    "the authorization server of {} doesn't register clients automatically; register one and set \
                     mcp_servers.{}.oauth.client_id",
                    target.name, target.name
                ))
            })?;
            runtime()
                .block_on(async {
                    tokio::time::timeout(
                        OAUTH_HTTP_TIMEOUT,
                        register(&client, endpoint, &redirect_uri),
                    )
                    .await
                })
                .map_err(|_| McpError::Timeout(OAUTH_HTTP_TIMEOUT))??
        }
    };

    let verifier = random_token(32)?;
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let state = random_token(16)?;
    let scopes = if target.scopes.is_empty() {
        server.scopes.join(" ")
    } else {
        target.scopes.join(" ")
    };
    // A server on the internet mustn't send the browser to this machine or the local network, even by a name that
    // leads there.
    let mut authorize = runtime()
        .block_on(async {
            tokio::time::timeout(
                OAUTH_HTTP_TIMEOUT,
                client.checked_page(&server.authorization_endpoint),
            )
            .await
        })
        .map_err(|_| McpError::Timeout(OAUTH_HTTP_TIMEOUT))??;
    {
        let mut query = authorize.query_pairs_mut();
        query
            .append_pair("response_type", "code")
            .append_pair("client_id", &client_id)
            .append_pair("redirect_uri", &redirect_uri)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", &state)
            .append_pair("resource", resource.as_str());
        if !scopes.is_empty() {
            query.append_pair("scope", &scopes);
        }
    }
    open(authorize.as_str());
    let code = wait_for_code(&listener, &state, Instant::now() + wait)?;

    let mut form = vec![
        ("grant_type", "authorization_code".to_owned()),
        ("code", code),
        ("redirect_uri", redirect_uri),
        ("client_id", client_id.clone()),
        ("code_verifier", verifier),
        ("resource", resource.to_string()),
    ];
    if let Some(secret) = &client_secret {
        form.push(("client_secret", secret.clone()));
    }
    let tokens = runtime()
        .block_on(async {
            tokio::time::timeout(
                OAUTH_HTTP_TIMEOUT,
                token_request(&client, &server.token_endpoint, &form),
            )
            .await
        })
        .map_err(|_| McpError::Timeout(OAUTH_HTTP_TIMEOUT))??;
    let credentials = Credentials {
        client_id,
        client_secret,
        token_endpoint: server.token_endpoint,
        resource: resource.to_string(),
        access_token: tokens.access_token,
        refresh_token: tokens.refresh_token,
        expires_at: tokens.expires_at,
    };
    store
        .put(target, credentials)
        .map_err(|e| McpError::Http(format!("cannot save the tokens: {e}")))
}

/// Finds the authorization server of `resource`.
async fn discover(
    http: &OAuthHttp,
    target: &OAuthTarget,
    resource: &Url,
) -> Result<AuthServer, McpError> {
    let challenge = probe_www_authenticate(http, target, resource).await?;
    let challenge_scopes: Vec<String> = auth_param(&challenge, "scope")
        .map(|s| s.split_whitespace().map(str::to_owned).collect())
        .unwrap_or_default();
    let (issuer, supported) = discover_resource_metadata(http, resource, &challenge).await?;
    let server = discover_auth_server(http, resource, &issuer).await?;
    validate_auth_endpoints(&server, resource)?;
    Ok(AuthServer {
        scopes: if challenge_scopes.is_empty() {
            supported
        } else {
            challenge_scopes
        },
        ..server
    })
}

async fn probe_www_authenticate(
    http: &OAuthHttp,
    target: &OAuthTarget,
    resource: &Url,
) -> Result<String, McpError> {
    // An unauthenticated request should get a 401 naming the resource metadata.
    let mut probe = http
        .client
        .post(http.checked(resource.as_str()).await?)
        .header(CONTENT_TYPE, "application/json")
        .header(ACCEPT, "application/json, text/event-stream")
        .body(
            json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
                "protocolVersion": crate::PROTOCOL_VERSION, "capabilities": {},
                "clientInfo": {"name": "agent-smith", "version": env!("CARGO_PKG_VERSION")}}})
            .to_string(),
        );
    for (name, value) in &target.headers {
        probe = probe.header(name.as_str(), value.as_str());
    }
    let probe = probe
        .send()
        .await
        .map_err(|e| McpError::Http(format!("cannot reach {resource}: {}", error_chain(&e))))?;
    if probe.status().is_success() {
        return Err(McpError::Http(format!(
            "{} answers without signing in; there is nothing to log in to",
            target.name
        )));
    }
    Ok(probe
        .headers()
        .get(WWW_AUTHENTICATE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned())
}

async fn discover_resource_metadata(
    http: &OAuthHttp,
    resource: &Url,
    challenge: &str,
) -> Result<(String, Vec<String>), McpError> {
    let origin = resource.origin().ascii_serialization();
    let path = resource.path().trim_end_matches('/');
    let mut candidates = Vec::new();
    if let Some(url) = auth_param(challenge, "resource_metadata") {
        candidates.push(url);
    }
    if !path.is_empty() {
        candidates.push(format!(
            "{origin}/.well-known/oauth-protected-resource{path}"
        ));
    }
    candidates.push(format!("{origin}/.well-known/oauth-protected-resource"));
    match &first_json(http, resource, &candidates).await {
        Some((from, m)) => {
            // RFC 9728 §3.3: metadata for another resource (another server's, say) must not be used.
            let claimed = m["resource"].as_str().unwrap_or_default();
            if !describes(claimed, resource) {
                return Err(McpError::Protocol(format!(
                    "the resource metadata at {from} is for {claimed:?}, not {resource}; refusing to sign in"
                )));
            }
            Ok((
                m["authorization_servers"][0]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| origin.clone()),
                strings(&m["scopes_supported"]),
            ))
        }
        // Servers from before RFC 9728 are their own authorization server.
        None => Ok((origin, Vec::new())),
    }
}

async fn discover_auth_server(
    http: &OAuthHttp,
    resource: &Url,
    issuer: &str,
) -> Result<AuthServer, McpError> {
    let issuer_url = Url::parse(issuer)
        .map_err(|e| McpError::Protocol(format!("bad issuer {issuer:?}: {e}")))?;
    if !oauth_endpoint_allowed(&issuer_url, resource) {
        return Err(McpError::Protocol(format!(
            "refusing the authorization server {issuer:?}: it must be a valid https:// address"
        )));
    }
    let issuer_origin = issuer_url.origin().ascii_serialization();
    let issuer_path = issuer_url.path().trim_end_matches('/');
    let candidates: Vec<String> = if issuer_path.is_empty() {
        vec![
            format!("{issuer_origin}/.well-known/oauth-authorization-server"),
            format!("{issuer_origin}/.well-known/openid-configuration"),
        ]
    } else {
        vec![
            format!("{issuer_origin}/.well-known/oauth-authorization-server{issuer_path}"),
            format!("{issuer_origin}/.well-known/openid-configuration{issuer_path}"),
            format!("{issuer_origin}{issuer_path}/.well-known/openid-configuration"),
        ]
    };
    match first_json(http, resource, &candidates).await {
        Some((from, m)) => {
            // RFC 8414 §3.3: the metadata must be the issuer's own, or another server could pose as it.
            let claimed = m["issuer"].as_str().unwrap_or_default();
            if claimed.trim_end_matches('/') != issuer.trim_end_matches('/') {
                return Err(McpError::Protocol(format!(
                    "the authorization server metadata at {from} is for issuer {claimed:?}, not {issuer:?}; \
                     refusing to sign in"
                )));
            }
            // The MCP spec: without `code_challenge_methods_supported` the server doesn't support PKCE, and the
            // client must not go on (the code could then be redeemed by whoever intercepts it).
            if !supports_s256(&m) {
                return Err(McpError::Protocol(
                    "the authorization server doesn't support PKCE with S256".into(),
                ));
            }
            Ok(AuthServer {
                authorization_endpoint: m["authorization_endpoint"]
                    .as_str()
                    .ok_or_else(|| McpError::Protocol("no authorization_endpoint".into()))?
                    .to_owned(),
                token_endpoint: m["token_endpoint"]
                    .as_str()
                    .ok_or_else(|| McpError::Protocol("no token_endpoint".into()))?
                    .to_owned(),
                registration_endpoint: m["registration_endpoint"].as_str().map(str::to_owned),
                scopes: Vec::new(),
            })
        }
        // The defaults of the 2025-03-26 spec.
        None => Ok(AuthServer {
            authorization_endpoint: format!("{issuer_origin}/authorize"),
            token_endpoint: format!("{issuer_origin}/token"),
            registration_endpoint: Some(format!("{issuer_origin}/register")),
            scopes: Vec::new(),
        }),
    }
}

fn validate_auth_endpoints(server: &AuthServer, resource: &Url) -> Result<(), McpError> {
    for endpoint in [&server.authorization_endpoint, &server.token_endpoint]
        .into_iter()
        .chain(server.registration_endpoint.as_ref())
    {
        let ok = Url::parse(endpoint).is_ok_and(|u| oauth_endpoint_allowed(&u, resource));
        if !ok {
            return Err(McpError::Protocol(format!(
                "refusing the endpoint {endpoint:?}: it must be a valid https:// endpoint"
            )));
        }
    }
    Ok(())
}

/// The first of `urls` that answers 200 with a JSON object, and where it came from. The server named the first of
/// them, so each is held to the rules for endpoints before it is asked.
async fn first_json(http: &OAuthHttp, resource: &Url, urls: &[String]) -> Option<(String, Value)> {
    for url in urls {
        let Ok(parsed) = Url::parse(url) else {
            continue;
        };
        if !oauth_endpoint_allowed(&parsed, resource) {
            continue;
        }
        let Ok(parsed) = http.checked(parsed.as_str()).await else {
            continue;
        };
        let Ok(response) = http
            .client
            .get(parsed)
            .header(ACCEPT, "application/json")
            .send()
            .await
        else {
            continue;
        };
        if response.status() != StatusCode::OK {
            continue;
        }
        let Ok(body) = read_capped(response).await else {
            continue;
        };
        if let Ok(value @ Value::Object(_)) = serde_json::from_slice::<Value>(&body) {
            return Some((url.clone(), value));
        }
    }
    None
}

/// Whether protected resource metadata claiming to be for `claimed` describes `resource` (RFC 9728 §3.3): the
/// same origin, and `resource` at or under its path, as the MCP SDKs accept.
fn describes(claimed: &str, resource: &Url) -> bool {
    let Ok(claimed) = Url::parse(claimed) else {
        return false;
    };
    if claimed.origin() != resource.origin() {
        return false;
    }
    let base = claimed.path().trim_end_matches('/');
    let path = resource.path().trim_end_matches('/');
    path == base
        || path
            .strip_prefix(base)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Whether authorization server metadata `m` says it does PKCE with S256; a missing list means it doesn't.
fn supports_s256(m: &Value) -> bool {
    strings(&m["code_challenge_methods_supported"])
        .iter()
        .any(|x| x == "S256")
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect()
}

/// Dynamic client registration: a public client for this redirect URI.
async fn register(
    http: &OAuthHttp,
    endpoint: &str,
    redirect_uri: &str,
) -> Result<(String, Option<String>), McpError> {
    let response = http
        .client
        .post(http.checked(endpoint).await?)
        .header(CONTENT_TYPE, "application/json")
        .body(
            json!({
                "client_name": "agent-smith",
                "redirect_uris": [redirect_uri],
                "grant_types": ["authorization_code", "refresh_token"],
                "response_types": ["code"],
                "token_endpoint_auth_method": "none",
            })
            .to_string(),
        )
        .send()
        .await
        .map_err(|e| McpError::Http(format!("cannot register: {}", error_chain(&e))))?;
    let status = response.status();
    let body = read_capped(response).await?;
    if !status.is_success() {
        return Err(McpError::Http(format!(
            "client registration failed (HTTP {status}): {}",
            String::from_utf8_lossy(&body)
                .chars()
                .take(300)
                .collect::<String>()
        )));
    }
    let value: Value = serde_json::from_slice(&body)
        .map_err(|e| McpError::Protocol(format!("client registration: {e}")))?;
    let id = value["client_id"]
        .as_str()
        .ok_or_else(|| McpError::Protocol("client registration without client_id".into()))?;
    Ok((
        id.to_owned(),
        value["client_secret"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
    ))
}

struct Tokens {
    access_token: String,
    refresh_token: Option<String>,
    expires_at: Option<u64>,
}

impl fmt::Debug for Tokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tokens")
            .field("access_token", &"<redacted>")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "<redacted>"),
            )
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

async fn token_request(
    http: &OAuthHttp,
    endpoint: &str,
    form: &[(&str, String)],
) -> Result<Tokens, McpError> {
    let endpoint = http.checked(endpoint).await?;
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(form.iter().map(|(k, v)| (*k, v.as_str())))
        .finish();
    let response = http
        .client
        .post(endpoint)
        .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(ACCEPT, "application/json")
        .body(body)
        .send()
        .await
        .map_err(|e| {
            McpError::Http(format!(
                "cannot reach the token endpoint: {}",
                error_chain(&e)
            ))
        })?;
    let status = response.status();
    let body = read_capped(response).await?;
    let value: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    if !status.is_success() {
        let reason = value["error_description"]
            .as_str()
            .or(value["error"].as_str())
            .unwrap_or("no reason given");
        return Err(McpError::Unauthorized(format!(
            "the authorization server refused (HTTP {status}): {reason}"
        )));
    }
    let access_token = value["access_token"]
        .as_str()
        .filter(|t| !t.is_empty())
        .ok_or_else(|| McpError::Protocol("token answer without access_token".into()))?;
    if let Some(kind) = value["token_type"].as_str()
        && !kind.eq_ignore_ascii_case("bearer")
    {
        return Err(McpError::Protocol(format!(
            "unsupported token type {kind:?}"
        )));
    }
    Ok(Tokens {
        access_token: access_token.to_owned(),
        refresh_token: value["refresh_token"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        expires_at: value["expires_in"]
            .as_u64()
            .map(|secs| smith_util::now_secs().saturating_add(secs)),
    })
}

/// Waits for the browser to come back with `?code=…&state=…`.
fn wait_for_code(
    listener: &TcpListener,
    state: &str,
    deadline: Instant,
) -> Result<String, McpError> {
    listener
        .set_nonblocking(true)
        .map_err(|e| McpError::Http(e.to_string()))?;
    loop {
        if Instant::now() >= deadline {
            return Err(McpError::Http(
                "no sign-in arrived in time; run the login again".into(),
            ));
        }
        match listener.accept() {
            Ok((stream, _)) => {
                if let Some(result) = handle_callback(stream, state) {
                    return result;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => return Err(McpError::Http(format!("sign-in redirect: {e}"))),
        }
    }
}

/// One request to the callback listener: `None` if it wasn't the sign-in (a favicon, a wrong state).
fn handle_callback(mut stream: TcpStream, state: &str) -> Option<Result<String, McpError>> {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let read_deadline = Instant::now() + Duration::from_secs(5);
    let mut buf = Vec::new();
    let mut chunk = [0u8; 2048];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n")
        && buf.len() < 16 * 1024
        && Instant::now() < read_deadline
    {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    let head = String::from_utf8_lossy(&buf);
    let mut req_line = head.split_whitespace();
    let method = req_line.next().unwrap_or("");
    let target = req_line.next().unwrap_or("/");
    let reply = |stream: &mut TcpStream, status: &str, text: &str| {
        let body = format!(
            "<!doctype html><meta charset=utf-8><title>agent-smith</title><p style=\"font:16px sans-serif\">{text}</p>"
        );
        let _ = write!(
            stream,
            "HTTP/1.1 {status}\r\ncontent-type: text/html; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
    };
    if method != "GET" || !target.starts_with('/') {
        reply(&mut stream, "400 Bad Request", "Bad request.");
        return None;
    }
    let Ok(url) = Url::parse(&format!("http://127.0.0.1{target}")) else {
        reply(&mut stream, "400 Bad Request", "Bad request.");
        return None;
    };
    if url.path() != "/callback" {
        reply(&mut stream, "404 Not Found", "Not found.");
        return None;
    }
    let params: BTreeMap<String, String> = url.query_pairs().into_owned().collect();
    if params.get("state").map(String::as_str) != Some(state) {
        reply(
            &mut stream,
            "400 Bad Request",
            "This sign-in is not the one smith is waiting for.",
        );
        return None;
    }
    if let Some(error) = params.get("error") {
        let detail = params.get("error_description").unwrap_or(error);
        reply(
            &mut stream,
            "200 OK",
            "Sign-in failed. You can close this tab.",
        );
        return Some(Err(McpError::Unauthorized(format!(
            "sign-in failed: {detail}"
        ))));
    }
    let Some(code) = params.get("code").filter(|c| !c.is_empty()).cloned() else {
        reply(
            &mut stream,
            "400 Bad Request",
            "Missing authorization code.",
        );
        return None;
    };
    reply(
        &mut stream,
        "200 OK",
        "Signed in. You can close this tab and go back to the terminal.",
    );
    Some(Ok(code))
}

/// `bytes` random bytes, base64url.
fn random_token(bytes: usize) -> Result<String, McpError> {
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf)
        .map_err(|e| McpError::Http(format!("no random numbers from the OS: {e}")))?;
    Ok(URL_SAFE_NO_PAD.encode(buf))
}

/// Tokens from a sign-in, refreshed when needed.
#[derive(Debug)]
pub struct OAuthTokens {
    store: AuthStore,
    target: OAuthTarget,
    /// One refresh at a time.
    refreshing: tokio::sync::Mutex<()>,
}

impl OAuthTokens {
    pub fn new(store: AuthStore, target: OAuthTarget) -> Result<Self, McpError> {
        Ok(Self {
            store,
            target,
            refreshing: tokio::sync::Mutex::new(()),
        })
    }

    /// Runs `f`, which reads or writes the token file, away from the runtime's few worker threads.
    async fn stored<T: Send + 'static>(
        &self,
        f: impl FnOnce(&AuthStore, &OAuthTarget) -> io::Result<T> + Send + 'static,
    ) -> io::Result<T> {
        let (store, target) = (self.store.clone(), self.target.clone());
        tokio::task::spawn_blocking(move || f(&store, &target))
            .await
            .unwrap_or_else(|e| Err(io::Error::other(e)))
    }

    fn hint(&self, what: &str) -> String {
        format!(
            "{what}; sign in again with `smith mcp login {}`",
            self.target.name
        )
    }
}

impl TokenSource for OAuthTokens {
    fn token(&self, refresh: bool) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let _one = self.refreshing.lock().await;
            let credentials = self
                .stored(|store, target| store.get(target))
                .await
                .map_err(|e| format!("cannot read {}: {e}", self.store.path().display()))?
                .ok_or_else(|| self.hint("not signed in"))?;
            let fresh = credentials
                .expires_at
                .is_none_or(|at| at > smith_util::now_secs().saturating_add(EXPIRY_MARGIN_SECS));
            if fresh && !refresh {
                return Ok(credentials.access_token);
            }
            let Some(refresh_token) = credentials.refresh_token.clone() else {
                return Err(self.hint("the sign-in expired"));
            };
            let mut form = vec![
                ("grant_type", "refresh_token".to_owned()),
                ("refresh_token", refresh_token.clone()),
                ("client_id", credentials.client_id.clone()),
                ("resource", credentials.resource.clone()),
            ];
            if let Some(secret) = &credentials.client_secret {
                form.push(("client_secret", secret.clone()));
            }
            let resource_url =
                Url::parse(&self.target.url).map_err(|e| format!("bad server url: {e}"))?;
            let token_url = Url::parse(&credentials.token_endpoint)
                .map_err(|e| format!("bad token_endpoint: {e}"))?;
            if !oauth_endpoint_allowed(&token_url, &resource_url) {
                return Err(format!(
                    "refusing token_endpoint {:?}",
                    credentials.token_endpoint
                ));
            }
            let http = OAuthHttp::for_resource(&resource_url)
                .await
                .map_err(|e| e.to_string())?;
            let tokens = token_request(&http, &credentials.token_endpoint, &form)
                .await
                .map_err(|e| self.hint(&format!("cannot refresh the sign-in ({e})")))?;
            let access_token = tokens.access_token.clone();
            let updated = Credentials {
                access_token: tokens.access_token,
                refresh_token: tokens.refresh_token.or(Some(refresh_token)),
                expires_at: tokens.expires_at,
                ..credentials
            };
            self.stored(move |store, target| store.put(target, updated))
                .await
                .map_err(|e| format!("cannot save the refreshed tokens: {e}"))?;
            Ok(access_token)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target() -> OAuthTarget {
        OAuthTarget {
            name: "remote".into(),
            url: "https://mcp.example.com/mcp".into(),
            headers: Vec::new(),
            client_id: None,
            scopes: Vec::new(),
        }
    }

    #[test]
    fn pkce_s256_must_be_advertised() {
        assert!(supports_s256(
            &serde_json::json!({"code_challenge_methods_supported": ["plain", "S256"]})
        ));
        assert!(!supports_s256(
            &serde_json::json!({"code_challenge_methods_supported": ["plain"]})
        ));
        assert!(!supports_s256(
            &serde_json::json!({"authorization_endpoint": "https://a.example/authorize"})
        ));
    }

    #[test]
    fn credentials_are_private_and_filed_by_name_and_url() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = AuthStore::new(dir.path());
        let creds = Credentials {
            client_id: "c".into(),
            client_secret: None,
            token_endpoint: "https://auth.example.com/token".into(),
            resource: "https://mcp.example.com/mcp".into(),
            access_token: "secret-access".into(),
            refresh_token: Some("secret-refresh".into()),
            expires_at: Some(1),
        };
        store.put(&target(), creds.clone()).expect("put");
        assert_eq!(store.get(&target()).expect("get"), Some(creds.clone()));
        let moved = OAuthTarget {
            url: "https://evil.example.com/mcp".into(),
            ..target()
        };
        assert_eq!(
            store.get(&moved).expect("get"),
            None,
            "a new URL needs a new sign-in"
        );
        assert!(!format!("{creds:?}").contains("secret"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(store.path())
                .expect("meta")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert!(store.remove(&target()).expect("remove"));
        assert!(!store.remove(&target()).expect("remove again"));
    }

    #[test]
    fn metadata_must_describe_this_server() {
        let resource = Url::parse("https://mcp.example.com/mcp").expect("url");
        assert!(describes("https://mcp.example.com/mcp", &resource));
        assert!(describes("https://mcp.example.com/mcp/", &resource));
        assert!(describes("https://mcp.example.com", &resource));
        assert!(!describes("https://other.example.com/mcp", &resource));
        assert!(!describes("https://mcp.example.com:8443/mcp", &resource));
        assert!(!describes("https://mcp.example.com/mc", &resource));
        assert!(!describes("https://mcp.example.com/mcp/other", &resource));
        assert!(!describes("", &resource));
    }

    #[tokio::test]
    async fn discovery_urls_the_server_names_follow_the_endpoint_rules() {
        // Something on this machine that must never be asked.
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.set_nonblocking(true).expect("nonblocking");
        let port = listener.local_addr().expect("addr").port();
        let resource = Url::parse("https://mcp.example.com/mcp").expect("url");
        let urls = [
            format!("http://127.0.0.1:{port}/.well-known/oauth-protected-resource"),
            format!("http://localhost:{port}/.well-known/oauth-authorization-server"),
            "https://169.254.169.254/latest/meta-data/".to_owned(),
        ];
        assert_eq!(
            first_json(&OAuthHttp::unguarded(), &resource, &urls).await,
            None
        );
        assert!(
            listener.accept().is_err(),
            "a server on the internet sent smith to this machine"
        );
    }

    #[test]
    fn random_tokens_differ() {
        let a = random_token(32).expect("random");
        assert_eq!(a.len(), 43);
        assert_ne!(a, random_token(32).expect("random"));
    }

    #[tokio::test]
    async fn the_browser_is_not_sent_to_the_local_network() {
        let public: &[std::net::IpAddr] = &["93.184.215.14".parse().expect("ip")];
        let private: &[std::net::IpAddr] = &["10.0.0.1".parse().expect("ip")];
        let egress = smith_tools::Egress::with_hosts(
            false,
            &[("mcp.example.com", public), ("router.example.com", private)],
        );
        let resource = Url::parse("https://mcp.example.com/mcp").expect("url");
        let client = OAuthHttp::with_egress(&resource, egress)
            .await
            .expect("client");
        assert!(
            client
                .checked_page("https://mcp.example.com/authorize")
                .await
                .is_ok()
        );
        let refused = client
            .checked_page("https://router.example.com/reboot")
            .await
            .expect_err("refused");
        assert!(refused.to_string().contains("10.0.0.1"));
    }
}
