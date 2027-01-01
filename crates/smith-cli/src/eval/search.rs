//! The search service for eval tasks that bring their own results: it answers `web_search` on this machine, so a
//! run is the same every time and needs no account and no network.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// The longest request read; a search is one line and a few headers.
const MAX_REQUEST: usize = 16 * 1024;

/// A page the service knows, in the form SearXNG answers with.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Page {
    title: String,
    url: String,
    content: String,
}

/// Starts the service with `pages` on the current runtime and returns its address. It stops with the runtime.
pub(super) async fn serve(pages: Vec<Page>) -> Result<String> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .context("cannot start the task's search service")?;
    let url = format!("http://{}", listener.local_addr()?);
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let pages = pages.clone();
            tokio::spawn(async move {
                // The client reports a search that failed.
                let _ = answer(stream, &pages).await;
            });
        }
    });
    Ok(url)
}

async fn answer(mut stream: TcpStream, pages: &[Page]) -> std::io::Result<()> {
    let mut request = Vec::new();
    let mut buf = [0u8; 2048];
    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = stream.read(&mut buf).await?;
        if n == 0 || request.len() + n > MAX_REQUEST {
            return Ok(());
        }
        request.extend_from_slice(&buf[..n]);
    }
    let request = String::from_utf8_lossy(&request);
    let target = request.split(' ').nth(1).unwrap_or_default();
    let query = url::Url::parse("http://localhost")
        .and_then(|base| base.join(target))
        .ok()
        .and_then(|url| {
            url.query_pairs()
                .find(|(key, _)| key == "q")
                .map(|(_, value)| value.into_owned())
        })
        .unwrap_or_default();
    let body = json!({ "results": matching(pages, &query) }).to_string();
    let head = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body.as_bytes()).await?;
    stream.shutdown().await
}

/// The pages that share a word with `query`, those that share most first.
fn matching<'a>(pages: &'a [Page], query: &str) -> Vec<&'a Page> {
    let words = |text: &str| -> std::collections::BTreeSet<String> {
        text.split(|c: char| !c.is_alphanumeric())
            .filter(|w| w.chars().count() > 2)
            .map(str::to_lowercase)
            .collect()
    };
    let wanted = words(query);
    let mut found: Vec<(usize, &Page)> = pages
        .iter()
        .map(|page| {
            let text = words(&format!("{} {}", page.title, page.content));
            (text.intersection(&wanted).count(), page)
        })
        .filter(|(shared, _)| *shared > 0)
        .collect();
    found.sort_by_key(|(shared, _)| std::cmp::Reverse(*shared));
    found.into_iter().map(|(_, page)| page).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(title: &str, content: &str) -> Page {
        Page {
            title: title.into(),
            url: "https://a.example/".into(),
            content: content.into(),
        }
    }

    #[test]
    fn pages_are_found_by_their_words_best_first() {
        let pages = [
            page("Gardening", "How to grow tomatoes"),
            page("Port list", "Known ports"),
            page("Quillmark", "Its default port"),
        ];
        let titles = |query: &str| -> Vec<&str> {
            matching(&pages, query)
                .iter()
                .map(|p| p.title.as_str())
                .collect()
        };
        assert_eq!(titles("quillmark default PORT"), ["Quillmark", "Port list"]);
        assert!(titles("weather").is_empty());
    }

    /// The whole way: the config made for the task, the policy, and the tool that asks the service.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_tool_asks_the_task_s_service_without_a_question() {
        let (_tmp, root) = smith_testkit::temp_workspace();
        let url = serve(vec![page("Quillmark", "Its default port is 7413")])
            .await
            .expect("serve");
        let mut opts = smith_config::LoadOptions::from_process(
            root.clone(),
            smith_config::CliOverrides {
                search_url: Some(url),
                approval: Some(smith_config::ApprovalMode::Auto),
                ..Default::default()
            },
        );
        opts.user_dir = None;
        opts.system_file = None;
        let config = smith_config::load(&opts).expect("config").config;
        let policy = smith_policy::Policy::new(&config, None).expect("policy");
        let workspace = smith_tools::Workspace::open(&root, policy.paths().clone());
        let workspace = std::sync::Arc::new(workspace.expect("workspace"));
        let tool = crate::web_search::tool(&config.web_search)
            .expect("tool")
            .expect("on");
        let input = json!({"query": "quillmark port & more"});
        let action = smith_tools::Tool::action(&tool, &workspace, &input).expect("action");
        assert_eq!(
            policy.authorize(&action).decision,
            smith_policy::Decision::Allow
        );
        let out = smith_tools::Tool::call(&tool, workspace, input)
            .await
            .expect("results");
        assert!(out.contains("7413"), "{out}");
    }
}
