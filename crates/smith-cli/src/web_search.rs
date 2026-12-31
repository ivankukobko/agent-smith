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
}
