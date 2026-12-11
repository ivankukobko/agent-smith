//! `web_fetch` against a local server: HTML to Markdown, text types, redirects and refusals.

use std::sync::Arc;

use serde_json::json;
use smith_config::PathRules;
use smith_policy::{PathGuard, ToolKind};
use smith_tools::{Tool, ToolError, WebFetch, Workspace};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const PAGE: &str = "<!doctype html><html><head><title>T</title><style>p{color:red}</style></head><body>\
<nav><a href=\"/\">Home</a> | <a href=\"/menu\">Menu</a></nav><h1>Release notes</h1>\
<script>alert('x')</script><p>Version <b>2.0</b> adds <a href=\"/fast\">fast mode</a>.</p>\
<ul><li>one</li><li>two</li></ul><footer>copyright</footer></body></html>";

/// Serves a few fixed responses on 127.0.0.1; returns the port.
async fn server() -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut request = Vec::new();
                let mut buf = [0; 1024];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => request.extend_from_slice(&buf[..n]),
                    }
                }
                let request = String::from_utf8_lossy(&request);
                let path = request.split_whitespace().nth(1).unwrap_or("/").to_owned();
                let (status, headers, body): (&str, String, String) = match path.as_str() {
                    "/page" => (
                        "200 OK",
                        "Content-Type: text/html; charset=utf-8".into(),
                        PAGE.into(),
                    ),
                    "/data" => (
                        "200 OK",
                        "Content-Type: application/json".into(),
                        "{\"a\": 1}".into(),
                    ),
                    "/moved" => (
                        "301 Moved Permanently",
                        "Location: /page".into(),
                        String::new(),
                    ),
                    "/away" => (
                        "302 Found",
                        format!("Location: http://localhost:{port}/page"),
                        String::new(),
                    ),
                    "/image" => (
                        "200 OK",
                        "Content-Type: image/png".into(),
                        "\u{89}PNG".into(),
                    ),
                    _ => (
                        "404 Not Found",
                        "Content-Type: text/plain".into(),
                        "no such page".into(),
                    ),
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\n{headers}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    });
    port
}

fn workspace() -> (tempfile::TempDir, Arc<Workspace>) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = dunce::canonicalize(tmp.path()).expect("canonical");
    let guard = PathGuard::new(&PathRules::default(), None).expect("guard");
    let ws = Arc::new(Workspace::open(&root, guard).expect("workspace"));
    (tmp, ws)
}

#[tokio::test]
async fn pages_are_fetched_as_markdown() {
    let port = server().await;
    let (_tmp, ws) = workspace();
    let tool = WebFetch::new().expect("client");
    let fetch = |path: &str| {
        tool.call(
            ws.clone(),
            json!({"url": format!("http://127.0.0.1:{port}{path}")}),
        )
    };

    let page = fetch("/page").await.expect("page");
    assert!(
        page.starts_with(&format!(
            "URL: http://127.0.0.1:{port}/page\nType: text/html\nTitle: T\n\n"
        )),
        "{page}"
    );
    assert!(page.contains("# Release notes"), "{page}");
    assert!(
        page.contains("Version **2.0** adds [fast mode](/fast)."),
        "{page}"
    );
    assert!(page.contains("- one"), "{page}");
    for skipped in ["alert", "color:red", "Menu", "copyright"] {
        assert!(!page.contains(skipped), "{skipped} in {page}");
    }

    assert!(fetch("/data").await.expect("json").ends_with("{\"a\": 1}"));
    let moved = fetch("/moved").await.expect("same-host redirect");
    assert!(
        moved.starts_with(&format!("URL: http://127.0.0.1:{port}/page")),
        "{moved}"
    );
    let away = fetch("/away").await.expect("other-host redirect");
    assert!(
        away.contains(&format!("redirects to http://localhost:{port}/page"))
            && away.contains("isn't followed"),
        "{away}"
    );
    let missing = fetch("/missing").await.expect("404 still reads");
    assert!(
        missing.contains("Status: 404 Not Found") && missing.ends_with("no such page"),
        "{missing}"
    );
    assert!(
        matches!(fetch("/image").await, Err(ToolError::InvalidInput(e)) if e.contains("image/png"))
    );
}

#[test]
fn the_policy_sees_the_host() {
    let (_tmp, ws) = workspace();
    let tool = WebFetch::new().expect("client");
    let action = tool
        .action(&ws, &json!({"url": "https://Docs.rs/serde/latest"}))
        .expect("action");
    assert_eq!(action.kind, ToolKind::Network);
    assert_eq!(action.hosts, ["docs.rs"]);
    assert!(
        tool.action(&ws, &json!({"url": "file:///etc/passwd"}))
            .is_err()
    );
}
