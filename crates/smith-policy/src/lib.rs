//! The single policy choke point every tool call passes through.
//!
//! See `docs/adr/0004-os-sandboxing-and-policy-choke-point.md` and `docs/adr/0005-project-rules-only-narrow.md`.

use std::path::{Path, PathBuf};

use globset::{Glob, GlobBuilder, GlobSet, GlobSetBuilder};
use serde::Serialize;
use smith_config::{ApprovalMode, CommandRules, Config, PathRules};

/// What a tool does, which decides how the approval mode treats it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    /// Reads workspace files. Never modifies anything.
    Read,
    /// Modifies workspace files.
    Edit,
    /// Runs a program.
    Execute,
    /// Talks to the network from the agent process (e.g. web fetch).
    Network,
}

/// The outcome of authorizing one tool call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    /// Run without asking (still inside the sandbox where one exists).
    Allow,
    /// Ask the user through the client (ACP `session/request_permission`).
    Ask,
    /// Refuse and tell the model why.
    Deny,
}

/// A decision plus a reason that is shown to the user and the model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Verdict {
    pub decision: Decision,
    pub reason: String,
}

impl Verdict {
    fn new(decision: Decision, reason: impl Into<String>) -> Self {
        Self {
            decision,
            reason: reason.into(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PolicyError {
    #[error("invalid path pattern {pattern:?} in {list}: {source}")]
    BadGlob {
        list: &'static str,
        pattern: String,
        source: globset::Error,
    },
}

/// Compiled read/write deny globs, matched against absolute paths.
#[derive(Debug, Clone)]
pub struct PathGuard {
    read_deny: GlobSet,
    write_deny: GlobSet,
}

impl PathGuard {
    /// `~/` in patterns expands to `home`; patterns with a `~` and no home are dropped.
    pub fn new(rules: &PathRules, home: Option<&Path>) -> Result<Self, PolicyError> {
        Ok(Self {
            read_deny: compile("policy.paths.read_deny", &rules.read_deny, home)?,
            write_deny: compile("policy.paths.write_deny", &rules.write_deny, home)?,
        })
    }

    pub fn is_read_denied(&self, abs: &Path) -> bool {
        self.read_deny.is_match(abs)
    }

    /// Writes are denied for anything that can't be read, too.
    pub fn is_write_denied(&self, abs: &Path) -> bool {
        self.is_read_denied(abs) || self.write_deny.is_match(abs)
    }
}

fn compile(
    list: &'static str,
    patterns: &[String],
    home: Option<&Path>,
) -> Result<GlobSet, PolicyError> {
    let mut set = GlobSetBuilder::new();
    for pattern in patterns {
        let expanded = match pattern.strip_prefix("~/") {
            Some(rest) => match home {
                Some(home) => format!("{}/{rest}", home.display()),
                None => continue,
            },
            None => pattern.clone(),
        };
        let expanded = expanded.replace('\\', "/");
        // Relative patterns ("secrets/**") apply at any depth, like .gitignore entries.
        let expanded =
            if expanded.starts_with('/') || expanded.starts_with("**") || is_windows_abs(&expanded)
            {
                expanded
            } else {
                format!("**/{expanded}")
            };
        let glob: Glob = GlobBuilder::new(&expanded)
            .literal_separator(true)
            .case_insensitive(cfg!(any(windows, target_os = "macos")))
            .build()
            .map_err(|source| PolicyError::BadGlob {
                list,
                pattern: pattern.clone(),
                source,
            })?;
        set.add(glob);
    }
    set.build().map_err(|source| PolicyError::BadGlob {
        list,
        pattern: "<set>".into(),
        source,
    })
}

fn is_windows_abs(p: &str) -> bool {
    let b = p.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'/'
}

/// The policy for one session.
#[derive(Debug, Clone)]
pub struct Policy {
    approval: ApprovalMode,
    commands: CommandRules,
    paths: PathGuard,
}

impl Policy {
    pub fn new(config: &Config, home: Option<&Path>) -> Result<Self, PolicyError> {
        Ok(Self {
            approval: config.approval,
            commands: config.policy.commands.clone(),
            paths: PathGuard::new(&config.policy.paths, home)?,
        })
    }

    pub fn approval(&self) -> ApprovalMode {
        self.approval
    }

    pub fn paths(&self) -> &PathGuard {
        &self.paths
    }

    /// Decision for a tool by its kind and the approval mode. Command and path rules are applied on top
    /// by [`Policy::authorize_command`] and by the tools themselves via [`PathGuard`].
    pub fn authorize_tool(&self, kind: ToolKind) -> Verdict {
        use ApprovalMode as M;
        use Decision::{Allow, Ask, Deny};
        let mode = self.approval;
        match (kind, mode) {
            (ToolKind::Read, _) => Verdict::new(Allow, "read-only tool"),
            (_, M::ReadOnly) => Verdict::new(Deny, "approval mode is read-only"),
            (ToolKind::Edit, M::Ask) => Verdict::new(Ask, "edits need approval in ask mode"),
            (ToolKind::Edit, M::AutoEdit | M::Auto) => {
                Verdict::new(Allow, format!("edits allowed in {mode} mode"))
            }
            (ToolKind::Execute, M::Ask | M::AutoEdit) => {
                Verdict::new(Ask, format!("commands need approval in {mode} mode"))
            }
            (ToolKind::Execute, M::Auto) => Verdict::new(Allow, "auto mode"),
            (ToolKind::Network, _) => Verdict::new(Ask, "network access always needs approval"),
        }
    }

    /// Decision for a parsed command line. Deny rules beat ask rules beat allow rules.
    pub fn authorize_command(&self, argv: &[String]) -> Verdict {
        use Decision::{Allow, Ask, Deny};
        if argv.is_empty() {
            return Verdict::new(Deny, "empty command");
        }
        if let Some(rule) = first_match(&self.commands.deny, argv) {
            return Verdict::new(Deny, format!("matches deny rule {rule:?}"));
        }
        // Read-only is a hard floor: no rule (ask or allow, from any layer) can lift it.
        if self.approval == ApprovalMode::ReadOnly {
            return Verdict::new(Deny, "approval mode is read-only");
        }
        if let Some(rule) = first_match(&self.commands.ask, argv) {
            return Verdict::new(Ask, format!("matches ask rule {rule:?}"));
        }
        if let Some(rule) = first_match(&self.commands.allow, argv) {
            return Verdict::new(Allow, format!("matches allow rule {rule:?}"));
        }
        self.authorize_tool(ToolKind::Execute)
    }
}

/// `git` matches `/usr/bin/git` and, on Windows, `git.exe` / `GIT.EXE`.
fn program_name(arg0: &str) -> String {
    let base = arg0.rsplit(['/', '\\']).next().unwrap_or(arg0);
    if cfg!(windows) {
        let lower = base.to_ascii_lowercase();
        lower
            .strip_suffix(".exe")
            .map(str::to_owned)
            .unwrap_or(lower)
    } else {
        base.to_owned()
    }
}

fn first_match<'a>(rules: &'a [Vec<String>], argv: &[String]) -> Option<&'a Vec<String>> {
    let program = program_name(&argv[0]);
    rules.iter().find(|rule| {
        rule.len() <= argv.len()
            && rule.first().is_some_and(|p| program_name(p) == program)
            && rule[1..] == argv[1..rule.len()]
    })
}

/// The user's home directory, canonicalized when possible, for `~/` patterns.
pub fn home_dir() -> Option<PathBuf> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let home = PathBuf::from(std::env::var_os(var).filter(|v| !v.is_empty())?);
    Some(home.canonicalize().unwrap_or(home))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_owned).collect()
    }

    fn policy(mode: ApprovalMode) -> Policy {
        let mut cfg = Config {
            approval: mode,
            ..Config::default()
        };
        cfg.policy.commands = CommandRules {
            allow: vec![argv("git status"), argv("cargo test")],
            ask: vec![argv("git commit")],
            deny: vec![argv("git push"), argv("curl")],
        };
        Policy::new(&cfg, Some(Path::new("/home/u"))).expect("policy")
    }

    #[test]
    fn tool_kinds_by_mode() {
        use ApprovalMode as M;
        use Decision::{Allow, Ask, Deny};
        let table = [
            (M::ReadOnly, [Allow, Deny, Deny, Deny]),
            (M::Ask, [Allow, Ask, Ask, Ask]),
            (M::AutoEdit, [Allow, Allow, Ask, Ask]),
            (M::Auto, [Allow, Allow, Allow, Ask]),
        ];
        let kinds = [
            ToolKind::Read,
            ToolKind::Edit,
            ToolKind::Execute,
            ToolKind::Network,
        ];
        for (mode, expected) in table {
            let p = policy(mode);
            for (kind, want) in kinds.iter().zip(expected) {
                assert_eq!(p.authorize_tool(*kind).decision, want, "{mode} {kind:?}");
            }
        }
    }

    #[test]
    fn read_only_denies_commands_even_with_ask_or_allow_rules() {
        let p = policy(ApprovalMode::ReadOnly);
        for cmd in ["git commit -m x", "git status", "make"] {
            assert_eq!(
                p.authorize_command(&argv(cmd)).decision,
                Decision::Deny,
                "{cmd}"
            );
        }
    }

    #[test]
    fn command_rules_deny_beats_ask_beats_allow() {
        let p = policy(ApprovalMode::Auto);
        assert_eq!(
            p.authorize_command(&argv("git push origin main")).decision,
            Decision::Deny
        );
        assert_eq!(
            p.authorize_command(&argv("/usr/bin/curl x")).decision,
            Decision::Deny
        );
        assert_eq!(
            p.authorize_command(&argv("git commit -m x")).decision,
            Decision::Ask
        );
        assert_eq!(
            p.authorize_command(&argv("git status --short")).decision,
            Decision::Allow
        );
        assert_eq!(
            p.authorize_command(&argv("make")).decision,
            Decision::Allow,
            "auto mode"
        );
        let p = policy(ApprovalMode::Ask);
        assert_eq!(
            p.authorize_command(&argv("cargo test -p x")).decision,
            Decision::Allow
        );
        assert_eq!(
            p.authorize_command(&argv("cargo build")).decision,
            Decision::Ask
        );
        assert_eq!(
            p.authorize_command(&argv("git")).decision,
            Decision::Ask,
            "prefix longer than argv"
        );
        let p = policy(ApprovalMode::ReadOnly);
        assert_eq!(
            p.authorize_command(&argv("git status")).decision,
            Decision::Deny
        );
        assert_eq!(p.authorize_command(&[]).decision, Decision::Deny);
    }

    #[test]
    fn path_guard_matches_defaults_and_relative_patterns() {
        let rules = PathRules {
            write_deny: vec!["secrets/**".into(), "**/.git/hooks/**".into()],
            ..PathRules::default()
        };
        let g = PathGuard::new(&rules, Some(Path::new("/home/u"))).expect("guard");
        assert!(g.is_read_denied(Path::new("/home/u/.ssh/id_ed25519")));
        assert!(g.is_read_denied(Path::new("/work/repo/.env")));
        assert!(g.is_read_denied(Path::new("/work/repo/app/.env.local")));
        assert!(!g.is_read_denied(Path::new("/work/repo/src/env.rs")));
        assert!(!g.is_read_denied(Path::new("/work/repo/.envrc")));
        assert!(g.is_write_denied(Path::new("/work/repo/secrets/key.pem")));
        assert!(g.is_write_denied(Path::new("/work/repo/.git/hooks/pre-commit")));
        assert!(
            g.is_write_denied(Path::new("/work/repo/.env")),
            "read-denied implies write-denied"
        );
        assert!(!g.is_write_denied(Path::new("/work/repo/src/main.rs")));
    }

    #[test]
    fn tilde_patterns_are_dropped_without_home() {
        let g = PathGuard::new(&PathRules::default(), None).expect("guard");
        assert!(!g.is_read_denied(Path::new("/home/u/.ssh/id_rsa")));
        assert!(g.is_read_denied(Path::new("/x/.env")));
    }

    #[test]
    fn bad_glob_is_reported() {
        let rules = PathRules {
            read_deny: vec!["a/[".into()],
            write_deny: vec![],
        };
        assert!(PathGuard::new(&rules, None).is_err());
    }
}
