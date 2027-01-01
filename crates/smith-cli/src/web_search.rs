//! The `web_search` tool, from `[web_search]` in the user's config.

use smith_config::{SearchProvider, WebSearchConfig};
use smith_tools::WebSearch;

/// The tool for the configured service, or `None` when there is none. The error says why it can't be used.
pub(crate) fn tool(config: &WebSearchConfig) -> Result<Option<WebSearch>, String> {
    let tool = match config.provider {
        None => return Ok(None),
        Some(SearchProvider::Brave) => {
            let key = config.api_key.as_ref().ok_or("api_key isn't set")?;
            let key = key.resolve().map_err(|e| format!("api_key: {e}"))?;
            WebSearch::brave(key.expose())
        }
        Some(SearchProvider::Searxng) => {
            WebSearch::searxng(config.url.as_deref().ok_or("url isn't set")?)
                .map_err(|e| format!("url: {e}"))
        }
    };
    tool.map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tool_needs_a_service_that_works() {
        assert!(tool(&WebSearchConfig::default()).expect("off").is_none());
        let searxng = |url: &str| WebSearchConfig {
            provider: Some(SearchProvider::Searxng),
            url: Some(url.into()),
            api_key: None,
        };
        let found = tool(&searxng("http://nas.lan:8888/")).expect("tool");
        assert_eq!(found.expect("on").host(), "nas.lan");
        let error = tool(&searxng("nas.lan")).expect_err("not a URL");
        assert!(error.starts_with("url: "), "{error}");
        let error = tool(&WebSearchConfig {
            provider: Some(SearchProvider::Brave),
            url: None,
            api_key: "${env:SMITH_TEST_NO_SUCH_KEY}".parse().ok(),
        })
        .expect_err("no key");
        assert!(
            error.contains("SMITH_TEST_NO_SUCH_KEY is not set"),
            "{error}"
        );
    }

    /// The fake services in other tests answer the way we think the real ones do. This asks the real one in the
    /// user's config, with one query. It needs the network and may use up paid searches, so it only runs when asked
    /// for: see docs/RELEASING.md.
    #[test]
    #[ignore = "asks the search service in your config"]
    fn live_the_configured_service_answers_with_results() {
        let (_tmp, root) = smith_testkit::temp_workspace();
        // From an empty folder: only the user's own config counts.
        let opts = smith_config::LoadOptions::from_process(
            root.clone(),
            smith_config::CliOverrides::default(),
        );
        let config = smith_config::load(&opts).expect("your config").config;
        // Before the runtime starts: reading the keyring blocks.
        let tool = tool(&config.web_search)
            .expect("[web_search] in your config")
            .expect("choose a service first: [web_search] provider in your config");
        let policy = smith_policy::Policy::new(&config, None).expect("policy");
        let workspace = smith_tools::Workspace::open(&root, policy.paths().clone());
        let workspace = std::sync::Arc::new(workspace.expect("workspace"));

        let input = serde_json::json!({"query": "Rust programming language", "count": 3});
        let out = tokio::runtime::Runtime::new()
            .expect("runtime")
            .block_on(smith_tools::Tool::call(&tool, workspace, input))
            .expect("search");
        // For the eye, with --nocapture.
        #[allow(clippy::print_stdout)]
        {
            println!("{}\n\n{out}", tool.host());
        }

        // Each result is "N. title", an address, and an extract if the service sent one.
        let results: Vec<Vec<&str>> = out
            .split("\n\n")
            .skip(1)
            .map(|result| result.lines().collect())
            .collect();
        assert!((1..=3).contains(&results.len()), "{out}");
        for result in &results {
            assert!(!result[0].ends_with("(no title)"), "no title: {out}");
            assert!(result[1].trim_start().starts_with("http"), "{out}");
        }
        // Some pages have none, but no extract at all means its field has another name.
        assert!(results.iter().any(|r| r.len() == 3), "no extracts: {out}");
    }
}
