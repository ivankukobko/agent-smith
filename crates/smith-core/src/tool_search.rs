//! On-demand tools: with many MCP tools, sending every schema with every request wastes context. Deferred tools
//! are left out of requests until the model finds them with `tool_search`, which loads the matches for the rest
//! of the session.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, PoisonError};

use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use smith_policy::ToolKind;
use smith_tools::{Activity, CallSummary, Tool, ToolError, ToolResult, Workspace};

pub(crate) const NAME: &str = "tool_search";
const DEFAULT_LIMIT: usize = 5;
const MAX_LIMIT: usize = 20;

/// Names of the deferred tools loaded so far.
pub(crate) type Loaded = Arc<Mutex<BTreeSet<String>>>;

pub(crate) fn is_loaded(loaded: &Loaded, name: &str) -> bool {
    loaded
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .contains(name)
}

/// Finds deferred tools and loads them.
#[derive(Debug)]
pub(crate) struct ToolSearch {
    /// Name and description of every deferred tool.
    catalog: Arc<Vec<(String, String)>>,
    loaded: Loaded,
    description: String,
}

impl ToolSearch {
    pub(crate) fn new(deferred: &[Arc<dyn Tool>], loaded: Loaded) -> Self {
        let catalog: Vec<(String, String)> = deferred
            .iter()
            .map(|t| (t.name().to_owned(), t.description().to_owned()))
            .collect();
        let mut servers: Vec<(String, usize)> = Vec::new();
        for (name, _) in &catalog {
            let server = name.split_once("__").map_or(name.as_str(), |(s, _)| s);
            match servers.iter_mut().find(|(s, _)| s == server) {
                Some((_, n)) => *n += 1,
                None => servers.push((server.to_owned(), 1)),
            }
        }
        let servers: Vec<String> = servers.iter().map(|(s, n)| format!("{s} ({n})")).collect();
        let description = format!(
            "Finds and loads more tools. {} tools from MCP servers are not loaded yet: {}. Search with keywords \
             (\"create issue\") or exact names (\"select:server__tool,server__other\"); the tools found are \
             loaded and can be called from your next step on. Load a tool before using it.",
            catalog.len(),
            servers.join(", ")
        );
        Self {
            catalog: Arc::new(catalog),
            loaded,
            description,
        }
    }
}

/// The catalog entries for `query`, best first.
fn search(catalog: &[(String, String)], query: &str, limit: usize) -> Vec<usize> {
    if let Some(names) = query.trim().strip_prefix("select:") {
        let wanted: Vec<&str> = names.split(',').map(str::trim).collect();
        return catalog
            .iter()
            .enumerate()
            .filter(|(_, (name, _))| wanted.contains(&name.as_str()))
            .take(limit)
            .map(|(i, _)| i)
            .collect();
    }
    let terms: Vec<String> = query
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(str::to_lowercase)
        .collect();
    let mut scored: Vec<(usize, usize)> = catalog
        .iter()
        .enumerate()
        .map(|(i, (name, description))| {
            let (name, description) = (name.to_lowercase(), description.to_lowercase());
            let score = terms
                .iter()
                .map(|t| {
                    if name.contains(t.as_str()) {
                        3
                    } else if description.contains(t.as_str()) {
                        1
                    } else {
                        0
                    }
                })
                .sum();
            (i, score)
        })
        .filter(|(_, score)| *score > 0)
        .collect();
    scored.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    scored.into_iter().take(limit).map(|(i, _)| i).collect()
}

impl Tool for ToolSearch {
    fn name(&self) -> &str {
        NAME
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "Keywords, or \"select:\" and exact tool names separated by commas",
                },
                "limit": {
                    "type": "integer",
                    "description": format!("Most tools to load (default {DEFAULT_LIMIT}, at most {MAX_LIMIT})"),
                },
            },
            "required": ["query"],
        })
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Read
    }

    fn call(&self, _: Arc<Workspace>, input: Value) -> BoxFuture<'static, ToolResult> {
        let (catalog, loaded) = (self.catalog.clone(), self.loaded.clone());
        Box::pin(async move {
            let query = input["query"]
                .as_str()
                .ok_or_else(|| ToolError::InvalidInput("`query` is required".into()))?;
            let limit = input["limit"]
                .as_u64()
                .map_or(DEFAULT_LIMIT, |n| usize::try_from(n).unwrap_or(MAX_LIMIT))
                .clamp(1, MAX_LIMIT);
            let found = search(&catalog, query, limit);
            if found.is_empty() {
                return Ok(format!(
                    "No tools match {query:?}. Try other words, or fewer of them."
                ));
            }
            let mut out = String::new();
            let mut set = loaded.lock().unwrap_or_else(PoisonError::into_inner);
            for i in &found {
                let (name, description) = &catalog[*i];
                set.insert(name.clone());
                let first = description.lines().next().unwrap_or_default();
                out.push_str(&format!(
                    "- {name}: {}\n",
                    first.chars().take(200).collect::<String>()
                ));
            }
            out.push_str(&format!(
                "Loaded {} tool(s); call them by name from your next step on.",
                found.len()
            ));
            Ok(out)
        })
    }

    fn summarize(&self, input: &Value) -> CallSummary {
        CallSummary::new(
            format!(
                "Find tools: {}",
                input["query"].as_str().unwrap_or_default()
            ),
            Activity::Search,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog() -> Vec<(String, String)> {
        [
            ("github__create_issue", "Opens an issue in a repository"),
            ("github__list_issues", "Lists issues"),
            ("github__get_pull_request", "Reads a pull request"),
            (
                "docs__search",
                "Searches the documentation for an issue or topic",
            ),
        ]
        .iter()
        .map(|(n, d)| ((*n).to_owned(), (*d).to_owned()))
        .collect()
    }

    #[test]
    fn names_count_more_than_descriptions() {
        let c = catalog();
        let names =
            |found: Vec<usize>| -> Vec<&str> { found.iter().map(|i| c[*i].0.as_str()).collect() };
        assert_eq!(
            names(search(&c, "create issue", 5)),
            [
                "github__create_issue",
                "github__list_issues",
                "docs__search"
            ]
        );
        assert_eq!(names(search(&c, "issue", 1)), ["github__create_issue"]);
        assert_eq!(
            names(search(&c, "select:docs__search, github__list_issues", 5)),
            ["github__list_issues", "docs__search"]
        );
        assert!(search(&c, "deploy", 5).is_empty());
    }
}
