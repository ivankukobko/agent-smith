//! The single policy choke point every tool call passes through.
//!
//! See `docs/adr/0004-os-sandboxing-and-policy-choke-point.md` and `docs/adr/0005-project-rules-only-narrow.md`.

use std::path::{Path, PathBuf};

mod command;
mod rules;

pub use command::{
    CommandLine, ShellSyntax, SimpleCommand, parse_command_line, parse_command_line_with,
};

use globset::{Glob, GlobBuilder, GlobSet, GlobSetBuilder};
use serde::Serialize;
use smith_config::{ApprovalMode, CommandRules, Config, PathRules, TrustLevel};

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
    /// Talks to the network from the agent process (e.g. web fetch, a remote MCP server's tool). Always asks.
    Network,
    /// Calls a tool of an MCP server, which runs in the sandbox like a command. Approved like commands.
    External,
    /// Calls a tool of a remote MCP server the user set to `auto_approve`: runs without asking in auto mode.
    RemoteAutoApproved,
    /// Starts another agent session, with its own folder, configuration and sandbox. Always asks, in every
    /// mode, and "always allow" is never offered: each session the agent opens is the user's call.
    Spawn,
}

/// What one tool call would do, described by the tool before it runs. [`Policy::authorize`] decides on it as a
/// whole, so a tool can't skip a check by forgetting to call it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Action {
    pub kind: ToolKind,
    /// Absolute paths the call reads, symlinks resolved where the file exists.
    pub reads: Vec<PathBuf>,
    /// Absolute paths the call creates, changes or deletes, symlinks resolved where the file exists.
    pub writes: Vec<PathBuf>,
    /// Programs the call runs, as argv, one per simple command of a compound command line.
    pub commands: Vec<Vec<String>>,
    /// Why the commands can't be fully checked (command substitution, `sh -c`, …). Such calls ask, unless the
    /// workspace's level leaves them to the sandbox.
    pub opaque: Option<String>,
    /// Why the commands may act outside the sandbox (`docker`, `ssh`, …). Such calls always ask.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub escapes: Option<String>,
    /// A command has variables set in front of it (`PAGER=./x gh pr`), which can change what it runs.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub sets_env: bool,
    /// Hosts the call talks to (web fetch), checked against `policy.web`.
    pub hosts: Vec<String>,
    /// The commands asked to run outside the OS sandbox, for this reason (the model's, shown to the user).
    /// Such a call asks, whatever the mode and the allow rules, unless the user's `allow_outside` covers all of
    /// it, and is refused in read-only mode or when `sandbox.allow_unsandboxed` is off.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unsandboxed: Option<String>,
}

impl Action {
    pub fn new(kind: ToolKind) -> Self {
        Self {
            kind,
            reads: Vec::new(),
            writes: Vec::new(),
            commands: Vec::new(),
            opaque: None,
            escapes: None,
            sets_env: false,
            hosts: Vec::new(),
            unsandboxed: None,
        }
    }

    #[must_use]
    pub fn fetching(mut self, host: String) -> Self {
        self.hosts.push(host);
        self
    }

    #[must_use]
    pub fn reading(mut self, path: PathBuf) -> Self {
        self.reads.push(path);
        self
    }

    #[must_use]
    pub fn writing(mut self, path: PathBuf) -> Self {
        self.writes.push(path);
        self
    }

    #[must_use]
    pub fn running(mut self, argv: Vec<String>) -> Self {
        self.commands.push(argv);
        self
    }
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
    /// Settings with which other programs run commands: writing them always asks.
    write_ask: GlobSet,
    /// `read_deny` as compiled: `~` expanded, relative patterns prefixed with `**/`. For the OS sandbox.
    read_deny_patterns: Vec<String>,
}

impl PathGuard {
    /// `~/` in patterns expands to `home`; patterns with a `~` and no home are dropped.
    pub fn new(rules: &PathRules, home: Option<&Path>) -> Result<Self, PolicyError> {
        let (read_deny, read_deny_patterns) =
            compile("policy.paths.read_deny", &rules.read_deny, home)?;
        let (write_deny, _) = compile("policy.paths.write_deny", &rules.write_deny, home)?;
        let settings: Vec<String> = smith_util::OTHER_PROGRAMS_SETTINGS
            .iter()
            .flat_map(|path| match path.strip_suffix('/') {
                Some(folder) => vec![folder.to_owned(), format!("{folder}/**")],
                None => vec![(*path).to_owned()],
            })
            .collect();
        let (write_ask, _) = compile("settings of other programs", &settings, home)?;
        Ok(Self {
            read_deny,
            write_deny,
            write_ask,
            read_deny_patterns,
        })
    }

    /// The read-deny globs as matched: absolute, or starting with `**/`.
    pub fn read_deny_patterns(&self) -> &[String] {
        &self.read_deny_patterns
    }

    pub fn is_read_denied(&self, abs: &Path) -> bool {
        self.read_deny.is_match(abs)
    }

    /// Writes are denied for anything that can't be read, too.
    pub fn is_write_denied(&self, abs: &Path) -> bool {
        self.is_read_denied(abs) || self.write_deny.is_match(abs)
    }

    /// Whether a write here lets another program (an editor, another coding agent) run commands outside smith's
    /// sandbox, so the user has to see it in every mode.
    pub fn is_write_asked(&self, abs: &Path) -> bool {
        self.write_ask.is_match(abs)
    }
}

fn compile(
    list: &'static str,
    patterns: &[String],
    home: Option<&Path>,
) -> Result<(GlobSet, Vec<String>), PolicyError> {
    let mut set = GlobSetBuilder::new();
    let mut compiled = Vec::new();
    for pattern in patterns {
        let normalized = if cfg!(windows) {
            pattern.replace('\\', "/")
        } else {
            pattern.clone()
        };
        let expanded = if normalized == "~" {
            match home {
                Some(home) => escape_glob(&home_glob_prefix(home)),
                None => continue,
            }
        } else if let Some(rest) = normalized.strip_prefix("~/") {
            match home {
                Some(home) => {
                    let prefix = escape_glob(&home_glob_prefix(home));
                    if prefix == "/" {
                        format!("/{rest}")
                    } else {
                        format!("{prefix}/{rest}")
                    }
                }
                None => continue,
            }
        } else {
            normalized
        };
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
        compiled.push(expanded);
    }
    let set = set.build().map_err(|source| PolicyError::BadGlob {
        list,
        pattern: "<set>".into(),
        source,
    })?;
    Ok((set, compiled))
}

fn home_glob_prefix(home: &Path) -> String {
    let s = home.display().to_string();
    let s = if cfg!(windows) {
        s.replace('\\', "/")
    } else {
        s
    };
    if s == "/" {
        s
    } else {
        s.trim_end_matches('/').to_owned()
    }
}

/// `path` as a pattern for `read_deny` or `write_deny` that matches it alone; `/**` can follow.
pub fn literal_pattern(path: &Path) -> String {
    escape_glob(&home_glob_prefix(path))
}

fn escape_glob(literal: &str) -> String {
    escape_glob_for(literal, cfg!(windows))
}

/// `literal` as a glob matching only itself. globset takes `\` as an escape on Unix but as a path separator on
/// Windows, so there each metacharacter goes in a character class instead (`[[]`). Unix keeps backslashes: the
/// sandboxes read these patterns, and they understand that form.
fn escape_glob_for(literal: &str, windows: bool) -> String {
    let mut out = String::with_capacity(literal.len());
    for c in literal.chars() {
        match c {
            '*' | '?' | '[' | ']' | '{' | '}' if windows => {
                out.push('[');
                out.push(c);
                out.push(']');
            }
            '*' | '?' | '[' | ']' | '{' | '}' | '\\' if !windows => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
    }
    out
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
    web: smith_config::WebRules,
    /// Whether commands run inside an OS sandbox. Without one, `auto` mode asks before commands.
    sandboxed: bool,
    /// Whether a command may ask to run outside the sandbox (`sandbox.allow_unsandboxed`).
    allow_unsandboxed: bool,
    /// The level the user gave this workspace, and whether its commands have the network.
    level: TrustLevel,
    network: bool,
}

impl Policy {
    pub fn new(config: &Config, home: Option<&Path>) -> Result<Self, PolicyError> {
        Ok(Self {
            approval: config.approval,
            commands: config.policy.commands.clone(),
            paths: PathGuard::new(&config.policy.paths, home)?,
            web: config.policy.web.clone(),
            sandboxed: false,
            allow_unsandboxed: config.sandbox.allow_unsandboxed,
            level: config.level,
            network: config.sandbox.network,
        })
    }

    /// Records whether commands run inside an OS sandbox.
    #[must_use]
    pub fn with_sandbox(mut self, sandboxed: bool) -> Self {
        self.sandboxed = sandboxed;
        self
    }

    /// The same policy in another approval mode.
    #[must_use]
    pub fn with_approval(mut self, approval: ApprovalMode) -> Self {
        self.approval = approval;
        self
    }

    pub fn sandboxed(&self) -> bool {
        self.sandboxed
    }

    pub fn level(&self) -> TrustLevel {
        self.level
    }

    /// Whether a line the parser can't read may run without asking: the sandbox has to hold it, so there must be
    /// one, and at `relaxed` it must have no network (a project's own config can turn that on once trusted). Only
    /// in auto mode, so going back to `ask` brings every question back.
    fn runs_unreadable(&self) -> bool {
        self.approval == ApprovalMode::Auto
            && self.sandboxed
            && match self.level {
                TrustLevel::Standard => false,
                TrustLevel::Relaxed => !self.network,
                TrustLevel::Open => true,
            }
    }

    /// Whether `web_fetch` may read any page without asking. A project that turned the network off for its
    /// commands gets the question back, and so does an address on this machine or given as a number: `web_fetch`
    /// lets those through because the user sees them in the question.
    fn fetches_freely(&self, hosts: &[String]) -> bool {
        self.approval == ApprovalMode::Auto
            && self.level == TrustLevel::Open
            && self.network
            && !hosts.iter().any(|h| is_local_or_literal(h))
    }

    /// The `allow_outside` rule that lets `action` leave the sandbox without asking, if every command on the line
    /// has one. Stricter than `allow`, because nothing contains what runs: the program must be spelled as in the
    /// rule (`./gh` isn't `gh`), and the line can't be opaque, write files, set variables or match an `ask` rule.
    fn outside_rule(&self, action: &Action) -> Option<&Vec<String>> {
        if action.opaque.is_some() || action.sets_env || !action.writes.is_empty() {
            return None;
        }
        let mut first = None;
        for argv in &action.commands {
            if first_meaning(&self.commands.ask, argv).is_some() {
                return None;
            }
            let rule = self
                .commands
                .allow_outside
                .iter()
                .find(|rule| !rule.is_empty() && argv.starts_with(rule))?;
            first.get_or_insert(rule);
        }
        first
    }

    /// What an "always allow" answer to `action` may cover for the rest of a session, or `None` if it should
    /// not be offered:
    /// - for `web_fetch` / host-bearing network calls, the single host (`web_fetch:docs.rs`), never all of the
    ///   internet;
    /// - for commands, the programs and their subcommands (`cargo test`, so `cargo publish` asks again); never
    ///   for commands with redirects/writes, `ask` matches, opaque lines, destructive mutators, or flagged
    ///   invocations of multi-subcommand/interpreter programs (e.g. `git --no-pager`, `rm -f`, `python3 -c`).
    pub fn approval_scope(&self, tool: &str, action: &Action) -> Option<String> {
        // Outside the sandbox: "always" covers only the same programs outside it, never the sandboxed scope
        // (and the other way round), and never more than the sandboxed rules would.
        if action.unsandboxed.is_some() && self.sandboxed {
            let inside = Action {
                unsandboxed: None,
                ..action.clone()
            };
            return self
                .approval_scope(tool, &inside)
                .map(|scope| format!("outside the sandbox: {scope}"));
        }
        // Every session the agent starts is asked about on its own.
        if action.kind == ToolKind::Spawn {
            return None;
        }
        if action.kind == ToolKind::Network {
            return match action.hosts.as_slice() {
                [host] => Some(format!("{tool}:{host}")),
                [] => Some(tool.to_owned()),
                _ => None,
            };
        }
        if action.kind != ToolKind::Execute {
            // An "always" for the tool doesn't cover these: each change is shown.
            if action.writes.iter().any(|p| self.paths.is_write_asked(p)) {
                return None;
            }
            return Some(tool.to_owned());
        }
        if action.opaque.is_some()
            || action.escapes.is_some()
            || !action.writes.is_empty()
            || action.commands.is_empty()
            || action
                .commands
                .iter()
                .any(|argv| argv.is_empty() || first_meaning(&self.commands.ask, argv).is_some())
        {
            return None;
        }
        // Programs whose flags can't make them run other programs or write files, so "always" for `ls -la` can
        // cover `ls` with any flags. Not `rg` (`--pre`), `fd` (`-x`), `sort` (`-o`, `--compress-program`), `tree`
        // (`-o`): their "always" is for that exact flag.
        const BARE_FLAG_SAFE: &[&str] = &[
            "ls", "cat", "head", "tail", "wc", "grep", "pwd", "echo", "stat", "file", "which",
            "uname", "date", "diff", "uniq", "cut", "tr", "true", "false",
        ];
        const NO_ALWAYS: &[&str] = &[
            "rm", "mv", "dd", "chmod", "chown", "chgrp", "ln", "cp", "truncate", "tee",
        ];
        let mut parts = Vec::with_capacity(action.commands.len());
        for argv in &action.commands {
            let program = program_name(&argv[0]);
            if NO_ALWAYS.contains(&program.as_str()) {
                return None;
            }
            match argv.get(1) {
                Some(sub) if !sub.starts_with('-') => parts.push(format!("{program} {sub}")),
                Some(_) if !BARE_FLAG_SAFE.contains(&program.as_str()) => return None,
                _ => parts.push(program),
            }
        }
        Some(parts.join(", "))
    }

    pub fn approval(&self) -> ApprovalMode {
        self.approval
    }

    pub fn paths(&self) -> &PathGuard {
        &self.paths
    }

    /// The decision for one tool call: path rules, then command rules, then the approval mode for its kind.
    /// The strictest answer wins (deny over ask over allow).
    pub fn authorize(&self, action: &Action) -> Verdict {
        use Decision::{Allow, Ask, Deny};
        for path in &action.reads {
            if self.paths.is_read_denied(path) {
                return Verdict::new(
                    Deny,
                    format!("{} matches policy.paths.read_deny", path.display()),
                );
            }
        }
        for path in &action.writes {
            if self.paths.is_write_denied(path) {
                return Verdict::new(
                    Deny,
                    format!("{} is protected (policy.paths.write_deny)", path.display()),
                );
            }
        }
        let settings = action.writes.iter().find(|p| self.paths.is_write_asked(p));
        if let Some(path) = settings
            && action.kind == ToolKind::Execute
            && self.sandboxed
            && action.unsandboxed.is_none()
        {
            return Verdict::new(
                Deny,
                format!(
                    "commands can't change {}, which can make other programs run commands; use the file tools, \
                     and the user is asked",
                    path.display()
                ),
            );
        }
        for host in &action.hosts {
            if let Some(rule) = host_rule(&self.web.deny, host) {
                return Verdict::new(Deny, format!("{host} matches policy.web.deny ({rule})"));
            }
        }
        // Structural invariant: a Read tool must not carry writes, commands, or network hosts.
        if action.kind == ToolKind::Read
            && (!action.writes.is_empty()
                || !action.commands.is_empty()
                || !action.hosts.is_empty())
        {
            return Verdict::new(
                Deny,
                "read-only tool attempted a write, command, or network action",
            );
        }
        // Read-only is a hard floor, checked before anything that could ask or allow.
        if action.kind != ToolKind::Read && self.approval == ApprovalMode::ReadOnly {
            return Verdict::new(Deny, "approval mode is read-only");
        }
        if action.kind == ToolKind::Network && !action.hosts.is_empty() {
            let rules: Vec<&str> = action
                .hosts
                .iter()
                .map_while(|h| host_rule(&self.web.allow, h))
                .collect();
            if rules.len() == action.hosts.len() {
                return Verdict::new(
                    Allow,
                    format!("allowed by policy.web.allow ({})", rules.join(", ")),
                );
            }
            if self.fetches_freely(&action.hosts) {
                return Verdict::new(Allow, "this workspace's level is open");
            }
        }
        if action.kind == ToolKind::Execute
            || !action.commands.is_empty()
            || action.opaque.is_some()
            || action.escapes.is_some()
        {
            if action.commands.is_empty() {
                return Verdict::new(Deny, "no command");
            }
            // Asked to run outside the sandbox: deny rules still apply, and only the user's `allow_outside` can
            // allow it. (Without a sandbox every command runs outside one anyway, and the rules below already
            // account for that.)
            if let Some(why) = action.unsandboxed.as_deref().filter(|_| self.sandboxed) {
                if !self.allow_unsandboxed {
                    return Verdict::new(
                        Deny,
                        "running commands outside the sandbox is turned off (sandbox.allow_unsandboxed = false)",
                    );
                }
                if let Some(v) = action
                    .commands
                    .iter()
                    .map(|argv| self.authorize_command(argv))
                    .find(|v| v.decision == Deny)
                {
                    return v;
                }
                if let Some(rule) = self.outside_rule(action) {
                    return Verdict::new(
                        Allow,
                        format!("outside the sandbox, matches allow_outside rule {rule:?}"),
                    );
                }
                return Verdict::new(
                    Ask,
                    format!(
                        "it asks to run OUTSIDE the sandbox, with your full access to files and the network. \
                         Its reason: {why}"
                    ),
                );
            }
            if action.opaque.is_some() || action.escapes.is_some() {
                // Deny and ask rules still apply to the parts that could be read.
                let mut asks = None;
                for argv in &action.commands {
                    let v = self.authorize_command(argv);
                    match v.decision {
                        Deny => return v,
                        Ask => asks = asks.or(Some(v)),
                        Allow => {}
                    }
                }
                // First, because no sandbox holds what these do.
                if let Some(why) = &action.escapes {
                    return Verdict::new(Ask, why.clone());
                }
                let why = action.opaque.as_deref().unwrap_or_default();
                if !self.runs_unreadable() {
                    return Verdict::new(
                        Ask,
                        format!("the command can't be checked against the rules: {why}"),
                    );
                }
                return asks.unwrap_or_else(|| {
                    Verdict::new(
                        Allow,
                        format!(
                            "sandboxed, and this workspace's level is {} (not checked against the rules: {why})",
                            self.level
                        ),
                    )
                });
            }
            // Every simple command must pass; the strictest one decides.
            let mut verdicts = action
                .commands
                .iter()
                .map(|argv| self.authorize_command(argv));
            let mut strictest = verdicts
                .next()
                .unwrap_or_else(|| Verdict::new(Deny, "no command"));
            for v in verdicts {
                if v.decision == Deny {
                    return v;
                }
                if strictest.decision == Allow && v.decision == Ask {
                    strictest = v;
                }
            }
            // Without a sandbox nothing else stops the write.
            if let Some(path) = settings
                && strictest.decision == Allow
            {
                return settings_verdict(path);
            }
            return strictest;
        }
        if let Some(path) = settings {
            return settings_verdict(path);
        }
        self.authorize_tool(action.kind)
    }

    /// The `policy.web` verdict for a host alone: `Some(Deny)` or `Some(Allow)` when a rule matches.
    pub fn web_rule(&self, host: &str) -> Option<Decision> {
        if host_rule(&self.web.deny, host).is_some() {
            Some(Decision::Deny)
        } else if host_rule(&self.web.allow, host).is_some() {
            Some(Decision::Allow)
        } else {
            None
        }
    }

    /// Decision for a tool by its kind and the approval mode alone. Use [`Policy::authorize`] for tool calls.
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
            (ToolKind::External, M::Ask | M::AutoEdit) => {
                Verdict::new(Ask, format!("MCP tools need approval in {mode} mode"))
            }
            (ToolKind::Execute | ToolKind::External, M::Auto) if self.sandboxed => {
                Verdict::new(Allow, "auto mode, sandboxed")
            }
            (ToolKind::Execute | ToolKind::External, M::Auto) => Verdict::new(
                Ask,
                "no sandbox is active, so this would run with your full permissions",
            ),
            (ToolKind::Network, _) => Verdict::new(Ask, "network access always needs approval"),
            (ToolKind::Spawn, _) => {
                Verdict::new(Ask, "starting another session always needs approval")
            }
            (ToolKind::RemoteAutoApproved, M::Ask | M::AutoEdit) => Verdict::new(
                Ask,
                format!("remote MCP tools need approval in {mode} mode"),
            ),
            (ToolKind::RemoteAutoApproved, M::Auto) => {
                Verdict::new(Allow, "auto mode, and the server is set to auto_approve")
            }
        }
    }

    /// Decision for a parsed command line. Deny rules beat ask rules beat allow rules.
    pub fn authorize_command(&self, argv: &[String]) -> Verdict {
        use Decision::{Allow, Ask, Deny};
        if argv.is_empty() {
            return Verdict::new(Deny, "empty command");
        }
        if let Some(rule) = first_meaning(&self.commands.deny, argv) {
            return Verdict::new(Deny, format!("matches deny rule {rule:?}"));
        }
        // Read-only is a hard floor: no rule (ask or allow, from any layer) can lift it.
        if self.approval == ApprovalMode::ReadOnly {
            return Verdict::new(Deny, "approval mode is read-only");
        }
        if let Some(rule) = first_meaning(&self.commands.ask, argv) {
            return Verdict::new(Ask, format!("matches ask rule {rule:?}"));
        }
        if let Some(rule) = first_match(&self.commands.allow, argv) {
            return Verdict::new(Allow, format!("matches allow rule {rule:?}"));
        }
        self.authorize_tool(ToolKind::Execute)
    }
}

/// The answer for a write to another program's settings (see [`PathGuard::is_write_asked`]).
fn settings_verdict(path: &Path) -> Verdict {
    Verdict::new(
        Decision::Ask,
        format!(
            "{} can make another program (an editor or another agent) run commands outside smith's sandbox",
            path.display()
        ),
    )
}

/// Normalizes a program name for rule/wrapper matching: basename only, folded to ASCII lowercase on
/// case-insensitive platforms (Windows, macOS), and without Windows executable extensions (`.exe`, `.cmd`,
/// `.bat`, `.com`, `.ps1`).
pub fn normalize_program_name(arg0: &str) -> String {
    let base = arg0.rsplit(['/', '\\']).next().unwrap_or(arg0);
    if cfg!(windows) {
        let lower = base.to_ascii_lowercase();
        for ext in [".exe", ".cmd", ".bat", ".com", ".ps1"] {
            if let Some(stem) = lower.strip_suffix(ext) {
                return stem.to_owned();
            }
        }
        lower
    } else if cfg!(target_os = "macos") {
        base.to_ascii_lowercase()
    } else {
        base.to_owned()
    }
}

/// Expands `~` and `~/` (and `~\` on Windows) to `home`; other paths are unchanged.
pub fn expand_tilde(path: &str, home: Option<&Path>) -> PathBuf {
    let Some(h) = home else {
        return PathBuf::from(path);
    };
    if path == "~" {
        return h.to_path_buf();
    }
    if let Some(rest) = path.strip_prefix("~/") {
        return h.join(rest);
    }
    if cfg!(windows)
        && let Some(rest) = path.strip_prefix("~\\")
    {
        return h.join(rest);
    }
    PathBuf::from(path)
}

fn program_name(arg0: &str) -> String {
    normalize_program_name(arg0)
}

/// The first `allow` rule that is a prefix of `argv`.
fn first_match<'a>(rules: &'a [Vec<String>], argv: &[String]) -> Option<&'a Vec<String>> {
    rules.iter().find(|rule| rules::prefix_match(rule, argv))
}

/// The first `deny`/`ask` rule that `argv` means, however it is spelled (`git -C x push`, `rm -r -f`).
fn first_meaning<'a>(rules: &'a [Vec<String>], argv: &[String]) -> Option<&'a Vec<String>> {
    rules.iter().find(|rule| rules::meaning_match(rule, argv))
}

/// The user's home directory, canonicalized when possible, for `~/` patterns.
pub fn home_dir() -> Option<PathBuf> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let home = PathBuf::from(std::env::var_os(var).filter(|v| !v.is_empty())?);
    Some(dunce::canonicalize(&home).unwrap_or(home))
}

fn is_local_or_literal(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    host == "localhost"
        || host.ends_with(".localhost")
        || host
            .trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .is_ok()
}

/// The first of `rules` that covers `host`: the domain itself or a subdomain (`*.` or `.` in front changes
/// nothing), or `*` for every host. Case and a trailing dot don't matter.
fn host_rule<'a>(rules: &'a [String], host: &str) -> Option<&'a str> {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    rules.iter().map(String::as_str).find(|rule| {
        let trimmed = rule.trim();
        let domain = trimmed
            .strip_prefix("*.")
            .unwrap_or(trimmed)
            .trim_start_matches('.')
            .trim_end_matches('.')
            .to_ascii_lowercase();
        domain == "*"
            || (!domain.is_empty()
                && (host == domain
                    || host
                        .strip_suffix(&domain)
                        .is_some_and(|rest| rest.ends_with('.'))))
    })
}

#[cfg(test)]
mod tests {

    #[test]
    fn web_rules_match_domains_and_subdomains() {
        let mut config = Config {
            approval: ApprovalMode::Ask,
            ..Config::default()
        };
        config.policy.web.allow = vec!["docs.rs".into(), "*.rust-lang.org".into()];
        config.policy.web.deny = vec!["evil.docs.rs".into()];
        let p = Policy::new(&config, None).expect("policy");
        let fetch = |host: &str| {
            p.authorize(&Action::new(ToolKind::Network).fetching(host.into()))
                .decision
        };
        assert_eq!(fetch("docs.rs"), Decision::Allow);
        assert_eq!(fetch("Docs.RS."), Decision::Allow);
        assert_eq!(fetch("doc.rust-lang.org"), Decision::Allow);
        assert_eq!(fetch("rust-lang.org"), Decision::Allow);
        assert_eq!(fetch("notdocs.rs"), Decision::Ask, "not a subdomain");
        assert_eq!(fetch("evil.docs.rs"), Decision::Deny, "deny wins");
        assert_eq!(fetch("example.com"), Decision::Ask);
        assert_eq!(p.web_rule("x.docs.rs"), Some(Decision::Allow));

        config.approval = ApprovalMode::ReadOnly;
        let p = Policy::new(&config, None).expect("policy");
        assert_eq!(
            p.authorize(&Action::new(ToolKind::Network).fetching("docs.rs".into()))
                .decision,
            Decision::Deny
        );
        config.policy.web.deny = vec!["*".into()];
        config.approval = ApprovalMode::Auto;
        let p = Policy::new(&config, None).expect("policy");
        assert_eq!(p.web_rule("docs.rs"), Some(Decision::Deny));
    }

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
            ..CommandRules::default()
        };
        Policy::new(&cfg, Some(Path::new("/home/u")))
            .expect("policy")
            .with_sandbox(true)
    }

    fn line(s: &str) -> Action {
        let parsed = parse_command_line(s, None);
        let mut action = Action::new(ToolKind::Execute);
        action.commands = parsed.commands.into_iter().map(|c| c.argv).collect();
        action.opaque = parsed.opaque;
        action.escapes = parsed.escapes;
        action.sets_env = parsed.sets_env;
        action
    }

    fn outside(s: &str) -> Action {
        Action {
            unsandboxed: Some("git init needs .git/hooks".into()),
            ..line(s)
        }
    }

    #[test]
    fn running_outside_the_sandbox_always_asks() {
        // Even auto mode, even an allow rule: the user decides, and sees the reason.
        for mode in [
            ApprovalMode::Auto,
            ApprovalMode::AutoEdit,
            ApprovalMode::Ask,
        ] {
            let v = policy(mode).authorize(&outside("git status"));
            assert_eq!(v.decision, Decision::Ask, "{mode}");
            assert!(v.reason.contains("OUTSIDE the sandbox"), "{}", v.reason);
            assert!(
                v.reason.contains("git init needs .git/hooks"),
                "{}",
                v.reason
            );
        }
        // Deny rules and read-only mode still refuse.
        assert_eq!(
            policy(ApprovalMode::Auto)
                .authorize(&outside("git push"))
                .decision,
            Decision::Deny
        );
        assert_eq!(
            policy(ApprovalMode::ReadOnly)
                .authorize(&outside("git status"))
                .decision,
            Decision::Deny
        );
        // Turned off by the user: refused.
        let mut cfg = Config::default();
        cfg.sandbox.allow_unsandboxed = false;
        let off = Policy::new(&cfg, None).expect("policy").with_sandbox(true);
        let v = off.authorize(&outside("git init"));
        assert_eq!(v.decision, Decision::Deny);
        assert!(v.reason.contains("allow_unsandboxed"), "{}", v.reason);
        // Without a sandbox there's nothing to leave: the usual rules.
        let none = policy(ApprovalMode::Auto).with_sandbox(false);
        assert_eq!(
            none.authorize(&outside("git status")).decision,
            Decision::Allow
        );
        assert_eq!(none.authorize(&outside("make")).decision, Decision::Ask);
    }

    #[test]
    fn always_allowing_outside_the_sandbox_is_its_own_scope() {
        let p = policy(ApprovalMode::Ask);
        assert_eq!(
            p.approval_scope("shell", &outside("git init")),
            Some("outside the sandbox: git init".into())
        );
        assert_eq!(
            p.approval_scope("shell", &line("git init")),
            Some("git init".into())
        );
        assert_eq!(p.approval_scope("shell", &outside("echo $(id)")), None);
        assert_eq!(p.approval_scope("shell", &outside("rm -f x")), None);
    }

    #[test]
    fn without_a_sandbox_auto_mode_asks_but_allow_rules_still_allow() {
        let p = policy(ApprovalMode::Auto).with_sandbox(false);
        let v = p.authorize(&line("make"));
        assert_eq!(v.decision, Decision::Ask);
        assert!(v.reason.contains("no sandbox"), "{}", v.reason);
        assert_eq!(
            p.authorize(&line("git status && cargo test")).decision,
            Decision::Allow
        );
        assert_eq!(
            p.authorize(&line("git status && make")).decision,
            Decision::Ask
        );
    }

    #[test]
    fn opaque_command_lines_ask_even_when_allowed_but_deny_rules_still_deny() {
        let p = policy(ApprovalMode::Auto);
        let v = p.authorize(&line("git status $(touch x)"));
        assert_eq!(v.decision, Decision::Ask);
        assert!(v.reason.contains("command substitution"), "{}", v.reason);
        assert_eq!(
            p.authorize(&line("bash -c 'curl x'")).decision,
            Decision::Ask
        );
        assert_eq!(p.authorize(&line("curl x | sh")).decision, Decision::Deny);
        assert_eq!(p.authorize(&line("git push `x`")).decision, Decision::Deny);
    }

    #[test]
    fn always_allow_covers_program_and_subcommand_only() {
        let p = policy(ApprovalMode::Ask);
        assert_eq!(
            p.approval_scope("shell", &line("cargo build --release && ls -la"))
                .as_deref(),
            Some("cargo build, ls")
        );
        assert_eq!(
            p.approval_scope("shell", &line("git commit -m x")),
            None,
            "ask rule"
        );
        assert_eq!(
            p.approval_scope("shell", &line("echo $(id)")),
            None,
            "opaque"
        );
        assert_eq!(
            p.approval_scope("edit_file", &Action::new(ToolKind::Edit))
                .as_deref(),
            Some("edit_file")
        );
        assert_eq!(
            p.approval_scope(
                "web_fetch",
                &Action::new(ToolKind::Network).fetching("docs.rs".into())
            )
            .as_deref(),
            Some("web_fetch:docs.rs")
        );
        assert_eq!(
            p.approval_scope("shell", &line("git --no-pager log")),
            None,
            "flagged multi-subcommand program must not scope to bare git"
        );
        assert_eq!(
            p.approval_scope("shell", &line("rm -f tmp.txt")),
            None,
            "destructive mutator must not get session always-allow"
        );
        let mut with_write = line("echo hi");
        with_write.writes.push(PathBuf::from("/work/out.txt"));
        assert_eq!(
            p.approval_scope("shell", &with_write),
            None,
            "redirected write must not scope to bare echo"
        );
        for cmd in ["rg -n x", "fd -e rs", "sort -u f", "tree -L 2"] {
            assert_eq!(
                p.approval_scope("shell", &line(cmd)),
                None,
                "{cmd}: a flag of this program can run commands or write files"
            );
        }
        assert_eq!(
            p.approval_scope("shell", &line("ls -la")),
            Some("ls".into())
        );
    }

    #[test]
    fn tool_kinds_by_mode() {
        use ApprovalMode as M;
        use Decision::{Allow, Ask, Deny};
        let table = [
            (M::ReadOnly, [Allow, Deny, Deny, Deny, Deny, Deny]),
            (M::Ask, [Allow, Ask, Ask, Ask, Ask, Ask]),
            (M::AutoEdit, [Allow, Allow, Ask, Ask, Ask, Ask]),
            (M::Auto, [Allow, Allow, Allow, Ask, Allow, Ask]),
        ];
        let kinds = [
            ToolKind::Read,
            ToolKind::Edit,
            ToolKind::Execute,
            ToolKind::Network,
            ToolKind::RemoteAutoApproved,
            ToolKind::Spawn,
        ];
        for (mode, expected) in table {
            let p = policy(mode);
            for (kind, want) in kinds.iter().zip(expected) {
                assert_eq!(p.authorize_tool(*kind).decision, want, "{mode} {kind:?}");
            }
        }
    }

    #[test]
    fn a_spawned_session_asks_in_every_mode_and_is_never_remembered() {
        let spawn = Action::new(ToolKind::Spawn).reading(PathBuf::from("/work/other"));
        for mode in [
            ApprovalMode::Ask,
            ApprovalMode::AutoEdit,
            ApprovalMode::Auto,
        ] {
            let p = policy(mode);
            assert_eq!(p.authorize(&spawn).decision, Decision::Ask, "{mode}");
            assert_eq!(p.approval_scope("spawn_session", &spawn), None, "{mode}");
        }
        assert_eq!(
            policy(ApprovalMode::ReadOnly).authorize(&spawn).decision,
            Decision::Deny
        );
        // The paths it reads are checked against the read rules like any other call's.
        let denied = Action::new(ToolKind::Spawn).reading(PathBuf::from("/home/u/.ssh/key"));
        assert_eq!(
            policy(ApprovalMode::Auto).authorize(&denied).decision,
            Decision::Deny
        );
    }

    #[test]
    fn settings_that_run_commands_elsewhere_ask_in_every_mode() {
        let p = policy(ApprovalMode::Auto).with_sandbox(true);
        let edit = |path: &str| Action::new(ToolKind::Edit).writing(PathBuf::from(path));
        for path in [
            "/work/.mcp.json",
            "/work/.claude/settings.local.json",
            "/work/.claude/hooks/pre.sh",
            "/work/sub/.vscode/tasks.json",
            "/work/.codex/config.toml",
        ] {
            assert_eq!(p.authorize(&edit(path)).decision, Decision::Ask, "{path}");
            assert_eq!(p.approval_scope("edit_file", &edit(path)), None, "{path}");
            assert_eq!(
                policy(ApprovalMode::ReadOnly)
                    .authorize(&edit(path))
                    .decision,
                Decision::Deny
            );
            // The sandbox refuses it, so the answer says what works instead of asking for nothing.
            let mut command = Action::new(ToolKind::Execute).writing(PathBuf::from(path));
            command.commands = vec![vec!["touch".into(), path.into()]];
            assert_eq!(p.authorize(&command).decision, Decision::Deny, "{path}");
            command.unsandboxed = Some("needed".into());
            assert_eq!(p.authorize(&command).decision, Decision::Ask, "{path}");
        }
        for path in [
            "/work/.vscode/extensions.json",
            "/work/.claude/skills/x/SKILL.md",
            "/work/mcp.json",
        ] {
            assert_eq!(p.authorize(&edit(path)).decision, Decision::Allow, "{path}");
        }
    }

    #[test]
    fn authorize_checks_paths_then_commands_then_mode() {
        let p = policy(ApprovalMode::AutoEdit);
        let edit = |path: &str| Action::new(ToolKind::Edit).writing(PathBuf::from(path));
        assert_eq!(
            p.authorize(&edit("/work/src/a.rs")).decision,
            Decision::Allow
        );
        for protected in [
            "/work/.git/config",
            "/work/.git",
            "/work/sub/.git/hooks/pre-commit",
            "/work/.env",
            "/work/.agent-smith/config.toml",
        ] {
            assert_eq!(
                p.authorize(&edit(protected)).decision,
                Decision::Deny,
                "{protected}"
            );
        }
        let read = Action::new(ToolKind::Read).reading(PathBuf::from("/home/u/.ssh/id_rsa"));
        assert_eq!(p.authorize(&read).decision, Decision::Deny);

        let run = |cmds: &[&str]| {
            cmds.iter()
                .fold(Action::new(ToolKind::Execute), |a, c| a.running(argv(c)))
        };
        let auto = policy(ApprovalMode::Auto);
        assert_eq!(auto.authorize(&run(&["make"])).decision, Decision::Allow);
        assert_eq!(
            auto.authorize(&run(&["make", "git commit -m x"])).decision,
            Decision::Ask
        );
        assert_eq!(
            auto.authorize(&run(&["git status", "curl x", "make"]))
                .decision,
            Decision::Deny,
            "one denied part denies the whole line"
        );
        assert_eq!(auto.authorize(&run(&[])).decision, Decision::Deny);
        assert_eq!(p.authorize(&run(&["git status"])).decision, Decision::Allow);
        assert_eq!(p.authorize(&run(&["make"])).decision, Decision::Ask);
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
        // Deny and ask rules see through global options and flag spelling; allow rules don't.
        assert_eq!(
            p.authorize_command(&argv("git -C .. push origin")).decision,
            Decision::Deny
        );
        assert_eq!(
            p.authorize_command(&argv("git --no-pager commit -m x"))
                .decision,
            Decision::Ask
        );
        assert_eq!(
            policy(ApprovalMode::Ask)
                .authorize_command(&argv("git -C .. status"))
                .decision,
            Decision::Ask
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

    #[test]
    fn escaped_globs_match_only_themselves_with_either_escaping() {
        let home = "/Users/dev[1]{x}*?";
        for windows in [false, true] {
            let glob = GlobBuilder::new(&format!("{}/.ssh/**", escape_glob_for(home, windows)))
                .literal_separator(true)
                .backslash_escape(!windows)
                .build()
                .expect("glob")
                .compile_matcher();
            assert!(
                glob.is_match("/Users/dev[1]{x}*?/.ssh/id"),
                "windows={windows}"
            );
            assert!(
                !glob.is_match("/Users/dev1x__/.ssh/id"),
                "windows={windows}"
            );
        }
    }

    #[test]
    fn home_with_glob_metacharacters_and_read_invariants() {
        let g = PathGuard::new(&PathRules::default(), Some(Path::new("/Users/dev[1]")))
            .expect("escaped home glob");
        assert!(g.is_read_denied(Path::new("/Users/dev[1]/.ssh/id_ed25519")));

        let p = policy(ApprovalMode::Auto);
        let bad_read = Action::new(ToolKind::Read).writing(PathBuf::from("/work/a.rs"));
        assert_eq!(p.authorize(&bad_read).decision, Decision::Deny);
    }

    fn leveled(level: TrustLevel, network: bool) -> Policy {
        let mut cfg = Config {
            approval: ApprovalMode::Auto,
            level,
            ..Config::default()
        };
        cfg.sandbox.network = network;
        cfg.policy.commands.deny = vec![argv("git push")];
        cfg.policy.commands.ask = vec![argv("git commit")];
        cfg.policy.commands.allow_outside = vec![argv("gh pr"), argv("docker compose")];
        Policy::new(&cfg, Some(Path::new("/home/u")))
            .expect("policy")
            .with_sandbox(true)
    }

    #[test]
    fn a_level_leaves_unreadable_lines_to_the_sandbox() {
        let decide = |p: &Policy, s: &str| p.authorize(&line(s)).decision;
        let unreadable = "python3 -c 'print(open(\"f\").read())' && echo $(date)";
        let standard = leveled(TrustLevel::Standard, false);
        let relaxed = leveled(TrustLevel::Relaxed, false);
        let open = leveled(TrustLevel::Open, true);
        assert_eq!(decide(&standard, unreadable), Decision::Ask);
        assert_eq!(decide(&relaxed, unreadable), Decision::Allow);
        assert_eq!(decide(&open, unreadable), Decision::Allow);

        // Deny and ask rules still see the parts that can be read.
        assert_eq!(decide(&open, "echo $(date); git push"), Decision::Deny);
        assert_eq!(decide(&open, "echo $(date); git commit"), Decision::Ask);

        // Without a sandbox, with a network `relaxed` doesn't come with, or in another mode, they ask.
        let bare = relaxed.clone().with_sandbox(false);
        assert_eq!(decide(&bare, unreadable), Decision::Ask);
        let networked = leveled(TrustLevel::Relaxed, true);
        assert_eq!(decide(&networked, unreadable), Decision::Ask);
        for mode in [ApprovalMode::Ask, ApprovalMode::AutoEdit] {
            let p = open.clone().with_approval(mode);
            assert_eq!(decide(&p, unreadable), Decision::Ask, "{mode}");
        }
    }

    #[test]
    fn programs_that_act_outside_the_sandbox_ask_at_every_level() {
        for level in TrustLevel::ALL {
            let p = leveled(level, level == TrustLevel::Open);
            for s in [
                "docker run -v /:/host alpine",
                "ssh host true",
                "sudo make",
                "echo $(docker ps)",
                "sh -c 'docker ps'",
                "env do\"\"cker ps",
                "x=$(date) /usr/bin/ssh host",
            ] {
                let v = p.authorize(&line(s));
                assert_eq!(v.decision, Decision::Ask, "{level}: {s}");
                assert!(
                    v.reason.contains("outside the sandbox"),
                    "{s}: {}",
                    v.reason
                );
            }
            assert_eq!(p.approval_scope("shell", &line("docker ps")), None);
        }
    }

    #[test]
    fn web_fetch_runs_freely_only_at_open() {
        let fetch = |p: &Policy| {
            p.authorize(&Action::new(ToolKind::Network).fetching("example.com".into()))
                .decision
        };
        assert_eq!(fetch(&leveled(TrustLevel::Relaxed, false)), Decision::Ask);
        let open = leveled(TrustLevel::Open, true);
        assert_eq!(fetch(&open), Decision::Allow);
        assert_eq!(fetch(&leveled(TrustLevel::Open, false)), Decision::Ask);
        assert_eq!(
            fetch(&open.clone().with_approval(ApprovalMode::Ask)),
            Decision::Ask
        );
        for local in ["localhost", "x.localhost.", "127.0.0.1", "::1", "10.0.0.1"] {
            let fetch = Action::new(ToolKind::Network).fetching(local.into());
            assert_eq!(open.authorize(&fetch).decision, Decision::Ask, "{local}");
        }
        // A remote MCP server's tool has no host to show, and starting a session is always the user's call.
        for kind in [ToolKind::Network, ToolKind::Spawn] {
            assert_eq!(open.authorize(&Action::new(kind)).decision, Decision::Ask);
        }
    }

    #[test]
    fn read_deny_holds_at_open() {
        let open = leveled(TrustLevel::Open, true);
        let read = Action::new(ToolKind::Execute)
            .running(argv("cat /home/u/.ssh/id"))
            .reading("/home/u/.ssh/id".into());
        assert_eq!(open.authorize(&read).decision, Decision::Deny);
    }

    #[test]
    fn allow_outside_covers_only_exactly_what_it_names() {
        let p = leveled(TrustLevel::Standard, false);
        let decide = |s: &str| p.authorize(&outside(s)).decision;
        assert_eq!(decide("gh pr list"), Decision::Allow);
        assert_eq!(decide("gh pr list && gh pr view 1"), Decision::Allow);
        assert_eq!(decide("docker compose up -d"), Decision::Allow);
        for s in [
            "gh repo delete x",
            "./gh pr list",
            "/tmp/gh pr list",
            "gh pr list && make",
            "PAGER=./x gh pr view 1",
            "gh pr view $(cat x)",
            "docker run alpine",
        ] {
            assert_eq!(decide(s), Decision::Ask, "{s}");
        }
        let mut writes = outside("gh pr list");
        writes.writes.push("/ws/out".into());
        assert_eq!(p.authorize(&writes).decision, Decision::Ask);
        // It says nothing about the same command inside the sandbox, and read-only mode still refuses.
        let ask = p.clone().with_approval(ApprovalMode::Ask);
        assert_eq!(ask.authorize(&line("gh pr list")).decision, Decision::Ask);
        let read_only = p.clone().with_approval(ApprovalMode::ReadOnly);
        assert_eq!(
            read_only.authorize(&outside("gh pr list")).decision,
            Decision::Deny
        );
    }
}
