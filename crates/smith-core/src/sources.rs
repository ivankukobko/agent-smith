//! Where skills and custom commands are read from: smith's own folders, and the ones shared with other agents.

use std::path::{Path, PathBuf};

use smith_config::SkillSource;

/// The user's folders, and which kinds of folders to look in (also in the project).
#[derive(Debug, Clone)]
pub struct Sources {
    /// smith's config directory, with `skills/`, `commands/` and `agents/`.
    pub config_dir: Option<PathBuf>,
    /// The home directory, for `~/.agents` and `~/.claude`.
    pub home: Option<PathBuf>,
    pub enabled: Vec<SkillSource>,
}

impl Default for Sources {
    fn default() -> Self {
        Self {
            config_dir: None,
            home: None,
            enabled: SkillSource::ALL.to_vec(),
        }
    }
}

/// A folder to read: one of the user's, or the project's, relative to the workspace root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Folder {
    Project(&'static str),
    User(PathBuf),
}

impl Sources {
    /// The folders for skills. For one name, the first wins: the project's before the user's.
    pub(crate) fn skills(&self) -> Vec<Folder> {
        self.folders("skills", |source| match source {
            SkillSource::AgentSmith => Some(crate::PROJECT_SKILLS_DIR),
            SkillSource::Agents => Some(".agents/skills"),
            SkillSource::Claude => Some(".claude/skills"),
        })
    }

    /// The folders for commands, in the same order. `.agents` has none.
    pub(crate) fn commands(&self) -> Vec<Folder> {
        self.folders("commands", |source| match source {
            SkillSource::AgentSmith => Some(crate::PROJECT_COMMANDS_DIR),
            SkillSource::Agents => None,
            SkillSource::Claude => Some(".claude/commands"),
        })
    }

    /// The folders for named agents. Other agents' files for them name models and tools smith doesn't have.
    pub(crate) fn agents(&self) -> Vec<Folder> {
        self.folders("agents", |source| match source {
            SkillSource::AgentSmith => Some(crate::PROJECT_AGENTS_DIR),
            SkillSource::Agents | SkillSource::Claude => None,
        })
    }

    fn folders(
        &self,
        name: &str,
        in_project: impl Fn(SkillSource) -> Option<&'static str>,
    ) -> Vec<Folder> {
        let enabled = || {
            SkillSource::ALL
                .into_iter()
                .filter(|s| self.enabled.contains(s))
                .filter_map(|s| Some((s, in_project(s)?)))
        };
        let project = enabled().map(|(_, rel)| Folder::Project(rel));
        let user = enabled().filter_map(|(source, rel)| match source {
            SkillSource::AgentSmith => self.config_dir.as_deref().map(|d| d.join(name)),
            _ => self.home.as_deref().map(|h| h.join(Path::new(rel))),
        });
        project.chain(user.map(Folder::User)).collect()
    }
}
