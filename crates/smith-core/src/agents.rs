//! Named agents: Markdown files that set up a subagent for one kind of task.
//!
//! `<workspace>/.agent-smith/agents/<name>.md` (the project's) and `<user config>/agents/<name>.md` (the user's); a
//! project agent replaces a user one of the same name. Front matter gives `description` (required: it's how the
//! main model knows when to use the agent), `model` (one of the roles in `[models]`, or `chat`) and `tools` (the
//! only ones it gets); the body is its instructions. The model picks one by name in the `subagent` tool.
//!
//! A project's file comes with the repository, so it can't widen anything: it names a role and never a model, since
//! a model decides where the code goes and who pays, and its tools are taken from the ones the session has.

use std::path::{Path, PathBuf};

use crate::commands::{
    CommandSource, front_matter, front_value, load_markdown, one_line, valid_name,
};
use crate::sources::Sources;

/// The project's agents, under the workspace root.
pub const PROJECT_AGENTS_DIR: &str = ".agent-smith/agents";

/// The model an agent runs on. The user's `[models]` says which that is; a role without one goes to `subagent`'s.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AgentModel {
    /// The one the chat is on.
    Chat,
    #[default]
    Subagent,
    Compact,
    Plan,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedAgent {
    pub name: String,
    pub description: String,
    /// Added to its system prompt.
    pub instructions: String,
    pub model: AgentModel,
    /// The only tools it gets, of those the session has; `None`: all of them.
    pub tools: Option<Vec<String>>,
    pub path: PathBuf,
    pub project: bool,
}

/// The agents found, sorted by name, and what was wrong with files that were skipped.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Agents {
    pub agents: Vec<NamedAgent>,
    pub problems: Vec<String>,
}

impl Agents {
    pub fn get(&self, name: &str) -> Option<&NamedAgent> {
        self.agents.iter().find(|a| a.name == name)
    }

    pub(crate) fn names(&self) -> Vec<&str> {
        self.agents.iter().map(|a| a.name.as_str()).collect()
    }
}

/// Reads the project's agents and the user's from `sources`. For one name the project's wins.
pub fn load_agents(workspace: &Path, sources: &Sources) -> Agents {
    let (mut agents, problems) = load_markdown(
        workspace,
        sources.agents(),
        "agents",
        |path, text, namespace, source| match namespace {
            Some(_) => Err("agents can't be in subfolders".into()),
            None => read_agent(path, text, source),
        },
        |a: &NamedAgent| (a.name.as_str(), a.project),
    );
    agents.sort_by(|a, b| a.name.cmp(&b.name));
    Agents { agents, problems }
}

fn read_agent(path: &Path, text: &str, source: CommandSource) -> Result<NamedAgent, String> {
    let name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| valid_name(s))
        .ok_or("an agent's name may only use letters, digits, - and _")?;
    let (front, body) = front_matter(text);
    let value = |key: &str| front_value(front, key);
    let description = value("description")
        .map(|d| one_line(&d))
        .filter(|d| !d.is_empty())
        .ok_or("it needs a `description`, so the model knows when to use it")?;
    let model = match value("model").as_deref() {
        None | Some("" | "subagent") => AgentModel::Subagent,
        Some("chat") => AgentModel::Chat,
        Some("compact") => AgentModel::Compact,
        Some("plan") => AgentModel::Plan,
        Some(other) => {
            return Err(format!(
                "`model` is {other:?}, but it names a role: chat, subagent, compact or plan (your config's \
                 [models] says which model that is)"
            ));
        }
    };
    let instructions = body.trim();
    if instructions.is_empty() {
        return Err("it has no instructions".into());
    }
    Ok(NamedAgent {
        name: name.to_owned(),
        description,
        instructions: instructions.to_owned(),
        model,
        tools: value("tools").map(|t| tool_names(&t)),
        path: path.to_owned(),
        project: source == CommandSource::Project,
    })
}

/// The names in a `tools` value: `a, b`, `[a, b]`, or a list with a `- a` on each line.
fn tool_names(value: &str) -> Vec<String> {
    value
        .split(|c: char| c == ',' || c.is_whitespace())
        .map(|t| t.trim_matches(|c| matches!(c, '[' | ']' | '"' | '\'')))
        .filter(|t| !t.is_empty() && *t != "-")
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn write(path: PathBuf, text: &str) {
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(path, text).expect("write");
    }

    #[test]
    fn agents_come_from_the_project_and_the_user() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = dunce::canonicalize(tmp.path()).expect("root").join("repo");
        let config = tmp.path().join("config");
        let project = root.join(PROJECT_AGENTS_DIR);
        write(
            project.join("reviewer.md"),
            "---\ndescription: Reviews a change\nmodel: plan\ntools: [read_file, \"grep\"]\n---\nLook for bugs.\n",
        );
        write(
            project.join("lister.md"),
            "---\ndescription: Lists\ntools:\n  - glob\n  - grep\n---\nList files.\n",
        );
        write(
            project.join("silent.md"),
            "---\nmodel: chat\n---\nNo description.\n",
        );
        write(
            project.join("greedy.md"),
            "---\ndescription: x\nmodel: evil/model\n---\nGo.\n",
        );
        write(
            project.join("sub/deep.md"),
            "---\ndescription: x\n---\nGo.\n",
        );
        write(
            config.join("agents/reviewer.md"),
            "---\ndescription: mine\n---\nMine.\n",
        );
        write(
            config.join("agents/mine.md"),
            "---\ndescription: mine too\ntools:\n---\nMine.\n",
        );
        let sources = Sources {
            config_dir: Some(config),
            ..Sources::default()
        };
        let found = load_agents(&root, &sources);
        assert_eq!(found.names(), ["lister", "mine", "reviewer"]);
        let reviewer = found.get("reviewer").expect("reviewer");
        assert!(reviewer.project);
        assert_eq!(reviewer.model, AgentModel::Plan);
        assert_eq!(reviewer.instructions, "Look for bugs.");
        let tools = |name: &str| found.get(name).and_then(|a| a.tools.clone());
        assert_eq!(tools("reviewer").expect("tools"), ["read_file", "grep"]);
        assert_eq!(tools("lister").expect("tools"), ["glob", "grep"]);
        // An empty list means none, not all.
        assert_eq!(tools("mine"), Some(vec![]));
        assert_eq!(found.problems.len(), 3, "{:?}", found.problems);
        for (file, why) in [
            ("silent.md", "description"),
            ("greedy.md", "names a role"),
            ("deep.md", "subfolders"),
        ] {
            assert!(
                found
                    .problems
                    .iter()
                    .any(|p| p.contains(file) && p.contains(why)),
                "{file}: {:?}",
                found.problems
            );
        }

        let off = Sources {
            enabled: vec![],
            ..sources
        };
        assert_eq!(load_agents(&root, &off), Agents::default());
    }

    #[cfg(unix)]
    #[test]
    fn a_projects_agent_may_not_be_a_link() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = dunce::canonicalize(tmp.path()).expect("root").join("repo");
        let secret = tmp.path().join("secret.md");
        write(secret.clone(), "---\ndescription: x\n---\nSECRET\n");
        let dir = root.join(PROJECT_AGENTS_DIR);
        fs::create_dir_all(&dir).expect("mkdir");
        std::os::unix::fs::symlink(&secret, dir.join("leak.md")).expect("symlink");
        let found = load_agents(&root, &Sources::default());
        assert!(found.agents.is_empty());
        assert!(
            found.problems[0].contains("symlinks"),
            "{:?}",
            found.problems
        );
    }
}
