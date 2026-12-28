//! The MCP client against fake remote servers: streamable HTTP, sessions, and OAuth sign-in and refresh.
//!
//! The fake server answers requests in order, one canned reply per request, so each test lists exactly the
//! requests the client is expected to make.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use smith_mcp::{AuthStore, ServerConfig, ServerTransport, StartOptions, Started, start_servers};
use smith_policy::ToolKind;
use smith_testkit::{FakeServer, Reply};

mod common;
use common::workspace;

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("runtime")
}

fn json_reply(body: Value) -> Reply {
    Reply::status(200, &body.to_string())
}

fn accepted() -> Reply {
    Reply::status(202, "")
}

fn initialized(id: u64) -> Reply {
    json_reply(json!({"jsonrpc": "2.0", "id": id, "result": {
        "protocolVersion": "2025-06-18",
        "capabilities": {"tools": {}},
        "serverInfo": {"name": "remote", "version": "2"},
    }}))
}

fn echo_tools(id: u64) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": {"tools": [{
        "name": "echo",
        "description": "Echoes",
        "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}},
    }]}})
}

fn remote(url: &str, auto_approve: bool) -> ServerConfig {
    ServerConfig {
        name: "remote".into(),
        transport: ServerTransport::Http {
            url: format!("{url}/mcp"),
            headers: vec![("x-api-key".into(), "k3y".into())],
            client_id: None,
            scopes: Vec::new(),
            auto_approve,
        },
    }
}

fn start(server: &ServerConfig, dir: &Path, auth: Option<&AuthStore>) -> Started {
    start_servers(
        std::slice::from_ref(server),
        &StartOptions {
            cwd: dir,
            sandbox: None,
            base_env: Vec::new(),
            pins: None,
            auth,
            timeout: Duration::from_secs(10),
        },
    )
}

#[test]
fn tools_over_http_with_a_session_and_server_requests() {
    let rt = runtime();
    let fake = rt
        .block_on(FakeServer::start(vec![
            initialized(1).header("mcp-session-id", "s-1"),
            accepted(), // notifications/initialized
            // The answer comes as a stream, after a request and a notification from the server.
            Reply::sse(&format!(
                "event: message\ndata: {}\n\ndata: {}\n\ndata: {}\n\n",
                json!({"jsonrpc": "2.0", "id": "srv-1", "method": "roots/list"}),
                json!({"jsonrpc": "2.0", "method": "notifications/message", "params": {}}),
                echo_tools(2),
            )),
            accepted(), // our "method not found" answer to roots/list
            json_reply(json!({"jsonrpc": "2.0", "id": 3, "result": {
                "content": [{"type": "text", "text": "hi back"}],
            }})),
        ]))
        .expect("fake");
    let dir = tempfile::tempdir().expect("tempdir");
    let started = start(&remote(&fake.url, false), dir.path(), None);
    assert_eq!(started.tools.len(), 1, "{:?}", started.notices);
    let echo = &started.tools[0];
    assert_eq!(echo.name(), "remote__echo");
    assert_eq!(
        echo.kind(),
        ToolKind::Network,
        "remote tools ask every time"
    );
    assert!(
        started.notices.iter().any(|n| n
            .contains("mcp server remote (remote 2): 1 tool(s), remote, asks before each call")),
        "{:?}",
        started.notices
    );
    let out = rt
        .block_on(echo.call(workspace(dir.path()), json!({"text": "hi"})))
        .expect("call");
    assert_eq!(out, "hi back");

    let requests = fake.requests();
    assert_eq!(requests.len(), 5, "{requests:#?}");
    assert!(
        requests
            .iter()
            .all(|r| r.method == "POST" && r.path == "/mcp")
    );
    assert!(
        requests
            .iter()
            .all(|r| r.header("x-api-key") == Some("k3y"))
    );
    assert_eq!(requests[0].header("mcp-session-id"), None);
    for later in &requests[1..] {
        assert_eq!(later.header("mcp-session-id"), Some("s-1"));
        assert_eq!(later.header("mcp-protocol-version"), Some("2025-06-18"));
    }
    let reply = requests[3].json();
    assert_eq!(reply["id"], "srv-1");
    assert_eq!(reply["error"]["code"], -32601);
    assert_eq!(requests[4].json()["params"]["name"], "echo");
    drop(started);
}

#[test]
fn an_expired_session_is_started_again() {
    let rt = runtime();
    let fake = rt
        .block_on(FakeServer::start(vec![
            initialized(1).header("mcp-session-id", "s-1"),
            accepted(),
            Reply::status(404, ""), // tools/list: the server forgot s-1
            initialized(3).header("mcp-session-id", "s-2"),
            accepted(),
            json_reply(echo_tools(4)),
        ]))
        .expect("fake");
    let dir = tempfile::tempdir().expect("tempdir");
    let started = start(&remote(&fake.url, true), dir.path(), None);
    assert_eq!(started.tools.len(), 1, "{:?}", started.notices);
    assert_eq!(started.tools[0].kind(), ToolKind::RemoteAutoApproved);
    let requests = fake.requests();
    assert_eq!(requests[3].header("mcp-session-id"), None, "a new session");
    assert_eq!(requests[3].json()["method"], "initialize");
    assert_eq!(requests[5].header("mcp-session-id"), Some("s-2"));
    assert_eq!(requests[5].json()["method"], "tools/list");
}

#[test]
fn a_server_that_wants_a_sign_in_says_how() {
    let rt = runtime();
    let fake = rt
        .block_on(FakeServer::start(vec![Reply::status(401, "").header(
            "www-authenticate",
            "Bearer resource_metadata=\"{{url}}/.well-known/oauth-protected-resource/mcp\"",
        )]))
        .expect("fake");
    let dir = tempfile::tempdir().expect("tempdir");
    let started = start(&remote(&fake.url, false), dir.path(), None);
    assert!(started.tools.is_empty());
    assert!(
        started
            .notices
            .iter()
            .any(|n| n.contains("mcp server remote needs you to sign in")
                && n.contains("smith mcp login remote")),
        "{:?}",
        started.notices
    );
}

/// Plays the browser: follows the redirect back to smith's callback with the code.
fn browser(seen: Arc<Mutex<Option<String>>>) -> impl Fn(&str) {
    move |url: &str| {
        *seen.lock().expect("lock") = Some(url.to_owned());
        let url = url::Url::parse(url).expect("authorization url");
        let param = |name: &str| {
            url.query_pairs()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.into_owned())
                .unwrap_or_default()
        };
        let redirect = url::Url::parse(&param("redirect_uri")).expect("redirect");
        let state = param("state");
        std::thread::spawn(move || {
            let mut stream = TcpStream::connect((
                redirect.host_str().expect("host"),
                redirect.port().expect("port"),
            ))
            .expect("connect to the callback");
            write!(
                stream,
                "GET {}?code=c0de&state={state} HTTP/1.1\r\nhost: 127.0.0.1\r\n\r\n",
                redirect.path()
            )
            .expect("write");
            let mut answer = String::new();
            let _ = stream.read_to_string(&mut answer);
            assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        });
    }
}

/// Signs in to a fake server that answers discovery with `metadata` (protected resource, then authorization
/// server); returns the error and the paths the server was asked for.
fn sign_in_refused(metadata: [Value; 2]) -> (String, Vec<String>) {
    let rt = runtime();
    let [resource, server] = metadata;
    let fake = rt
        .block_on(FakeServer::start(vec![
            Reply::status(401, "").header(
                "www-authenticate",
                "Bearer resource_metadata=\"{{url}}/.well-known/oauth-protected-resource/mcp\"",
            ),
            json_reply(resource),
            json_reply(server),
            json_reply(json!({"client_id": "cid-1"})),
            json_reply(json!({"access_token": "at-1", "token_type": "Bearer"})),
        ]))
        .expect("fake");
    let dir = tempfile::tempdir().expect("tempdir");
    let target = remote(&fake.url, false).oauth_target().expect("remote");
    let seen = Arc::new(Mutex::new(None));
    let error = smith_mcp::login(
        &target,
        &AuthStore::new(dir.path()),
        &browser(seen.clone()),
        Duration::from_secs(10),
    )
    .expect_err("refused")
    .to_string();
    assert!(
        seen.lock().expect("lock").is_none(),
        "no browser was opened"
    );
    let paths = fake.requests().iter().map(|r| r.path.clone()).collect();
    (error, paths)
}

#[test]
fn metadata_for_another_server_or_issuer_is_refused() {
    let server = json!({
        "issuer": "{{url}}",
        "authorization_endpoint": "{{url}}/authorize",
        "token_endpoint": "{{url}}/token",
        "registration_endpoint": "{{url}}/register",
        "code_challenge_methods_supported": ["S256"],
    });
    // Resource metadata copied from another server (RFC 9728 §3.3).
    let (error, paths) = sign_in_refused([
        json!({"resource": "https://other.example/mcp", "authorization_servers": ["{{url}}"]}),
        server.clone(),
    ]);
    assert!(error.contains("other.example"), "{error}");
    assert_eq!(paths, ["/mcp", "/.well-known/oauth-protected-resource/mcp"]);

    // A sign-in page that isn't https: the browser doesn't go there.
    let mut plain = server.clone();
    plain["authorization_endpoint"] = json!("http://192.168.0.9/authorize");
    let (error, _) = sign_in_refused([
        json!({"resource": "{{url}}/mcp", "authorization_servers": ["{{url}}"]}),
        plain,
    ]);
    assert!(error.contains("192.168.0.9"), "{error}");

    // Authorization server metadata that names another issuer (RFC 8414 §3.3).
    let mut posing = server;
    posing["issuer"] = json!("https://auth.other.example");
    let (error, paths) = sign_in_refused([
        json!({"resource": "{{url}}/mcp", "authorization_servers": ["{{url}}"]}),
        posing,
    ]);
    assert!(error.contains("auth.other.example"), "{error}");
    assert_eq!(
        paths,
        [
            "/mcp",
            "/.well-known/oauth-protected-resource/mcp",
            "/.well-known/oauth-authorization-server"
        ]
    );
}

#[test]
fn sign_in_with_oauth_then_refresh_a_refused_token() {
    let rt = runtime();
    let fake = rt
        .block_on(FakeServer::start(vec![
            // Discovery: the server's 401 names its metadata, which names the authorization server.
            Reply::status(401, "").header(
                "www-authenticate",
                "Bearer resource_metadata=\"{{url}}/.well-known/oauth-protected-resource/mcp\", scope=\"tools\"",
            ),
            json_reply(json!({
                "resource": "{{url}}/mcp",
                "authorization_servers": ["{{url}}"],
            })),
            json_reply(json!({
                "issuer": "{{url}}",
                "authorization_endpoint": "{{url}}/authorize",
                "token_endpoint": "{{url}}/token",
                "registration_endpoint": "{{url}}/register",
                "code_challenge_methods_supported": ["S256"],
            })),
            json_reply(json!({"client_id": "cid-1"})),
            json_reply(json!({
                "access_token": "at-1", "token_type": "Bearer", "expires_in": 3600, "refresh_token": "rt-1",
            })),
            // A session: the first token is refused, refreshed, and the request repeated.
            Reply::status(401, ""),
            json_reply(json!({"access_token": "at-2", "token_type": "bearer", "expires_in": 3600})),
            initialized(1),
            accepted(),
            json_reply(echo_tools(2)),
        ]))
        .expect("fake");
    let dir = tempfile::tempdir().expect("tempdir");
    let store = AuthStore::new(dir.path());
    let server = remote(&fake.url, false);
    let target = server.oauth_target().expect("remote");
    let seen = Arc::new(Mutex::new(None));
    smith_mcp::login(
        &target,
        &store,
        &browser(seen.clone()),
        Duration::from_secs(10),
    )
    .expect("login");

    let requests = fake.requests();
    let paths: Vec<_> = requests
        .iter()
        .map(|r| (r.method.as_str(), r.path.as_str()))
        .collect();
    assert_eq!(
        paths,
        [
            ("POST", "/mcp"),
            ("GET", "/.well-known/oauth-protected-resource/mcp"),
            ("GET", "/.well-known/oauth-authorization-server"),
            ("POST", "/register"),
            ("POST", "/token"),
        ]
    );
    assert_eq!(requests[3].json()["token_endpoint_auth_method"], "none");
    let authorize =
        url::Url::parse(seen.lock().expect("lock").as_deref().expect("opened")).expect("url");
    let param = |url: &url::Url, name: &str| {
        url.query_pairs()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.into_owned())
    };
    assert_eq!(authorize.path(), "/authorize");
    assert_eq!(param(&authorize, "client_id").as_deref(), Some("cid-1"));
    assert_eq!(
        param(&authorize, "code_challenge_method").as_deref(),
        Some("S256")
    );
    assert_eq!(param(&authorize, "scope").as_deref(), Some("tools"));
    let resource = format!("{}/mcp", fake.url);
    assert_eq!(
        param(&authorize, "resource").as_deref(),
        Some(resource.as_str())
    );
    // The code is traded with the verifier behind the challenge.
    let form: Vec<(String, String)> = url::form_urlencoded::parse(requests[4].body.as_bytes())
        .into_owned()
        .collect();
    let field = |name: &str| {
        form.iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    };
    assert_eq!(field("grant_type"), "authorization_code");
    assert_eq!(field("code"), "c0de");
    assert_eq!(field("resource"), resource);
    assert_eq!(
        URL_SAFE_NO_PAD.encode(Sha256::digest(field("code_verifier").as_bytes())),
        param(&authorize, "code_challenge").expect("challenge")
    );
    let saved = store.get(&target).expect("read").expect("signed in");
    assert_eq!(saved.access_token, "at-1");
    assert_eq!(saved.refresh_token.as_deref(), Some("rt-1"));

    let started = start(&server, dir.path(), Some(&store));
    assert_eq!(started.tools.len(), 1, "{:?}", started.notices);
    let requests = fake.requests();
    assert_eq!(requests[5].header("authorization"), Some("Bearer at-1"));
    assert_eq!(requests[6].path, "/token");
    assert!(requests[6].body.contains("grant_type=refresh_token"));
    assert!(requests[6].body.contains("refresh_token=rt-1"));
    for later in &requests[7..] {
        assert_eq!(later.header("authorization"), Some("Bearer at-2"));
    }
    let saved = store.get(&target).expect("read").expect("signed in");
    assert_eq!(saved.access_token, "at-2");
    assert_eq!(
        saved.refresh_token.as_deref(),
        Some("rt-1"),
        "kept when not replaced"
    );
}
