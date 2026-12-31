//! Custom slash commands: Markdown files whose body is a prompt template.
//!
//! `<workspace>/.agent-smith/commands/<name>.md` (the project's) and `<user config>/commands/<name>.md` (the
//! user's, for every project); a project command replaces a user one of the same name. `.claude/commands`, in the
//! project and in the home directory, is read too (see [`Sources`]). A subdirectory makes a
//! namespace: `git/commit.md` is `/git:commit`. Optional front matter between `---` lines sets
//! `description` and `argument-hint`. In the body, `$ARGUMENTS` is everything typed after the name and `$1` to
//! `$9` the separate arguments (quotes group words); a body with neither gets the arguments appended.
//!
//! `/init` and `/review` are built in ([`builtin_commands`]); a file of the same name replaces them.
//!
//! A command only produces a prompt: what the model does with it goes through the policy like anything else.
//! A project's commands come with its files, so they are as trustworthy as its AGENTS.md; frontends say which
//! commands are the project's.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Serialize;
use smith_tools::{Server, ServerPrompt};

use crate::sources::{Folder, Sources};
use smith_util::nofollow::{self, Dir};

/// The project's commands, under the workspace root.
pub const PROJECT_COMMANDS_DIR: &str = ".agent-smith/commands";
/// Larger files are skipped.
const MAX_FILE_BYTES: u64 = 32 * 1024;
/// Commands read from one directory at most.
const MAX_COMMANDS: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandSource {
    Project,
    User,
    /// Shipped with smith (`/init`, `/review`); a file of the same name replaces it.
    Builtin,
    /// A prompt of a connected MCP server (`/server:prompt`). The server fills it in when it runs, so its
    /// `template` is empty.
    Server,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CustomCommand {
    /// Typed after `/`: the file name without `.md`, with `dir:` for a subdirectory.
    pub name: String,
    pub description: String,
    /// What to type after the name, e.g. `<file> [focus]`.
    pub argument_hint: Option<String>,
    pub template: String,
    pub source: CommandSource,
    pub path: PathBuf,
}

/// The commands found, sorted by name, and what was wrong with files that were skipped.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Commands {
    pub commands: Vec<CustomCommand>,
    pub problems: Vec<String>,
}

impl Commands {
    pub fn get(&self, name: &str) -> Option<&CustomCommand> {
        self.commands.iter().find(|c| c.name == name)
    }

    /// The prompt for `line` when it is `/<name> [arguments]` for one of these commands.
    pub fn expand(&self, line: &str) -> Option<String> {
        let (name, args) = split_command(line)?;
        self.get(name).map(|c| c.expand(args.trim()))
    }

    /// What to send for `line`: the prompt of the command it names, or `line` itself.
    pub fn prompt_for(&self, line: String) -> ExpandedPrompt<'_> {
        match split_command(&line).and_then(|(name, args)| Some((self.get(name)?, args))) {
            Some((command, args)) => ExpandedPrompt {
                prompt: command.expand(args.trim()),
                command: Some(command),
                typed: Some(line),
            },
            None => ExpandedPrompt {
                prompt: line,
                command: None,
                typed: None,
            },
        }
    }
}

/// A line the user typed, as a prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpandedPrompt<'a> {
    pub prompt: String,
    /// The custom command it came from, and what was typed: rewinding brings that back, and `@` mentions count only
    /// there, not in a command file that came with a repository.
    pub command: Option<&'a CustomCommand>,
    pub typed: Option<String>,
}

/// `/<name> <arguments>` as the name and everything after it (with its leading whitespace, so a place in the
/// arguments is a place in the line); `None` for a line that isn't a command. Every front end takes commands apart
/// with this, so the same line means the same in each.
pub fn split_command(line: &str) -> Option<(&str, &str)> {
    let rest = line.trim_start().strip_prefix('/')?;
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    Some(rest.split_at(end))
}

impl CustomCommand {
    /// The prompt, with `args` (everything typed after the name) filled in.
    pub fn expand(&self, args: &str) -> String {
        let words = split_args(args);
        let mut uses_args = false;
        let mut out = String::with_capacity(self.template.len() + args.len());
        let mut chars = self.template.chars().peekable();
        while let Some(c) = chars.next() {
            if c != '$' {
                out.push(c);
                continue;
            }
            match chars.peek().copied() {
                Some(d @ '1'..='9') => {
                    chars.next();
                    let i = (d as usize) - ('1' as usize);
                    out.push_str(words.get(i).map_or("", String::as_str));
                    uses_args = true;
                }
                Some('A') => {
                    let ahead: String = chars.clone().take("ARGUMENTS".len()).collect();
                    if ahead == "ARGUMENTS" {
                        for _ in 0.."ARGUMENTS".len() {
                            chars.next();
                        }
                        out.push_str(args);
                        uses_args = true;
                    } else {
                        out.push('$');
                    }
                }
                _ => out.push('$'),
            }
        }
        let mut out = out.trim().to_owned();
        if !uses_args && !args.is_empty() {
            out.push_str("\n\n");
            out.push_str(args);
        }
        out
    }
}

/// Words of `args`, with `"…"` or `'…'` grouping words.
pub(crate) fn split_args(args: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote: Option<char> = None;
    let mut in_word = false;
    for c in args.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => word.push(c),
            (None, '"' | '\'') => {
                quote = Some(c);
                in_word = true;
            }
            (None, c) if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            (None, c) => {
                word.push(c);
                in_word = true;
            }
        }
    }
    if in_word {
        words.push(word);
    }
    words
}

/// Reads the project's commands and the user's from `sources`, and adds the built-in ones. For one name the
/// project's wins, then the user's.
pub fn load_commands(workspace: &Path, sources: &Sources) -> Commands {
    let (commands, problems) = load_markdown(
        workspace,
        sources.commands(),
        "commands",
        read_command,
        |c: &CustomCommand| (c.name.as_str(), c.source == CommandSource::Project),
    );
    let mut found = Commands { commands, problems };
    let builtin: Vec<CustomCommand> = builtin_commands()
        .into_iter()
        .filter(|b| found.get(&b.name).is_none())
        .collect();
    found.commands.extend(builtin);
    found.commands.sort_by(|a, b| a.name.cmp(&b.name));
    found
}

/// Reads the Markdown files in `folders` with `read`, which gets a file's path, its text, the subfolder it is in
/// and whose it is. `key` gives an item's name, for which the first folder wins, and whether it is the project's.
/// `what` names them in problems, which come second.
pub(crate) fn load_markdown<T>(
    workspace: &Path,
    folders: Vec<Folder>,
    what: &str,
    read: impl Fn(&Path, &str, Option<&str>, CommandSource) -> Result<T, String>,
    key: impl Fn(&T) -> (&str, bool),
) -> (Vec<T>, Vec<String>) {
    let (mut found, mut problems): (Vec<T>, Vec<String>) = Default::default();
    let mut linked = Vec::new();
    for folder in folders {
        let files = match folder {
            Folder::User(dir) => Files::User(dir),
            Folder::Project(rel) => match project_files(workspace, rel) {
                Ok(Some(files)) => files,
                Ok(None) => continue,
                Err(problem) => {
                    linked.push(problem);
                    continue;
                }
            },
        };
        let mut here = read_files(&files, what, &read, &mut problems);
        here.retain(|t| !found.iter().any(|f| key(f).0 == key(t).0));
        found.extend(here);
    }
    // One folder is often a link to the other, so that several agents share it: it was read there.
    if !found.iter().any(|t| key(t).1) {
        problems.extend(linked);
    }
    (found, problems)
}

/// Adds the prompts of `servers` as commands. A command file of the same name wins.
pub(crate) fn add_server_prompts(found: &mut Commands, servers: &[Arc<dyn Server>]) {
    for prompt in servers.iter().flat_map(|s| s.prompts()) {
        if found.get(&prompt.command).is_none() {
            found.commands.push(CustomCommand {
                name: prompt.command.clone(),
                description: one_line(&prompt.description),
                argument_hint: prompt_hint(prompt),
                template: String::new(),
                source: CommandSource::Server,
                path: PathBuf::new(),
            });
        }
    }
    found.commands.sort_by(|a, b| a.name.cmp(&b.name));
}

/// The arguments of a server's prompt, as they are typed: `<needed> [optional]`.
pub(crate) fn prompt_hint(prompt: &ServerPrompt) -> Option<String> {
    let hints = prompt.arguments.iter().map(|a| {
        let name = one_line(&a.name);
        if a.required {
            format!("<{name}>")
        } else {
            format!("[{name}]")
        }
    });
    Some(hints.collect::<Vec<_>>().join(" ")).filter(|h| !h.is_empty())
}

/// The commands shipped with smith.
pub fn builtin_commands() -> Vec<CustomCommand> {
    let command = |name: &str, description: &str, hint: &str, template: &str| CustomCommand {
        name: name.into(),
        description: description.into(),
        argument_hint: Some(hint.into()),
        template: template.trim().into(),
        source: CommandSource::Builtin,
        path: PathBuf::new(),
    };
    vec![
        command(
            "init",
            "write or update AGENTS.md for this project",
            "[what to focus on]",
            INIT_PROMPT,
        ),
        command(
            "review",
            "review the uncommitted changes, or a file, commit or branch",
            "[file, commit or range]",
            REVIEW_PROMPT,
        ),
    ]
}

const INIT_PROMPT: &str = r"
Write or update AGENTS.md at the root of this repository: the instructions an AI coding agent (or a new
contributor) needs to work here.

First look around: the README and other docs, the build files (Cargo.toml, package.json, pyproject.toml, go.mod,
Makefile, …), the CI workflows, and how the source is laid out. If AGENTS.md exists, read it and improve it instead
of starting over, keeping what is still right.

Cover, briefly and concretely:
- what the project is, in two or three sentences;
- how to build, run, test (including running a single test) and lint it, with the exact commands;
- how the code is organized: the main directories and what lives where;
- conventions that the code doesn't make obvious: style, naming, error handling, how tests are written, commit
  messages;
- what to be careful with: generated files, secrets, slow or destructive commands.

Write only what you checked in the repository; don't guess commands. Keep it under about 150 lines.
";

const REVIEW_PROMPT: &str = r"
Review code changes and report the problems you find. Don't edit any files.

What to review: if this message ends with a file, a commit, a branch or a range (such as main..HEAD), review that.
Otherwise review the uncommitted changes: run `git status`, `git diff` and `git diff --staged`, and read new
untracked files.

Read enough of the surrounding code to judge each change. Look for, most important first:
1. bugs: wrong logic, missed edge cases, error handling, races, leaks;
2. security: injection, leaked secrets, unchecked input, permissions;
3. missing or wrong tests for the changed behavior;
4. clarity and maintainability, only where it really matters.

Report each finding with its `path:line`, its severity (high, medium or low), what is wrong and how to fix it, most
severe first. Skip style nits a formatter would fix. If you find nothing worth fixing, say so plainly.
";

/// Where a source's command files are read from.
enum Files {
    /// The user's own folder, which may hold symlinks (to a dotfiles repository, say).
    User(PathBuf),
    /// The project's, which came with the repository: nothing in it, nor the way to it, may be a symlink, also
    /// not one swapped in between listing a file and reading it.
    Project { dir: Dir, shown: PathBuf },
}

/// What a folder entry is.
#[derive(PartialEq)]
enum Kind {
    File,
    Folder,
    Symlink,
}

impl Files {
    fn source(&self) -> CommandSource {
        match self {
            Files::User(_) => CommandSource::User,
            Files::Project { .. } => CommandSource::Project,
        }
    }

    fn path(&self, rel: &Path) -> PathBuf {
        match self {
            Files::User(dir) | Files::Project { shown: dir, .. } => dir.join(rel),
        }
    }

    /// The entries of the folder `rel`, sorted; empty when it can't be listed.
    fn entries(&self, rel: &Path) -> Vec<(PathBuf, Kind)> {
        let kind = |is_dir: bool| if is_dir { Kind::Folder } else { Kind::File };
        let mut out: Vec<(PathBuf, Kind)> = match self {
            Files::User(dir) => std::fs::read_dir(dir.join(rel))
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| (rel.join(e.file_name()), kind(e.path().is_dir())))
                .collect(),
            Files::Project { dir, .. } => nofollow::open_dir(dir, rel)
                .and_then(|d| d.entries())
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|e| {
                    let t = e.file_type().ok()?;
                    let kind = if t.is_symlink() {
                        Kind::Symlink
                    } else {
                        kind(t.is_dir())
                    };
                    Some((rel.join(e.file_name()), kind))
                })
                .collect(),
        };
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    fn read(&self, rel: &Path) -> Result<String, String> {
        let bytes = match self {
            Files::User(dir) => {
                let path = dir.join(rel);
                let meta = std::fs::metadata(&path).map_err(|e| e.to_string())?;
                if meta.len() > MAX_FILE_BYTES {
                    return Err(format!("larger than {} KiB", MAX_FILE_BYTES / 1024));
                }
                std::fs::read(&path)
            }
            Files::Project { dir, .. } => nofollow::read(dir, rel, MAX_FILE_BYTES),
        }
        .map_err(|e| e.to_string())?;
        String::from_utf8(bytes).map_err(|_| "not valid UTF-8 text".into())
    }
}

/// The project's command files in its folder `rel`, if it has any; a problem when they can't be used.
fn project_files(workspace: &Path, rel: &str) -> Result<Option<Files>, String> {
    let shown = workspace.join(rel);
    let opened =
        nofollow::open_root(workspace).and_then(|root| nofollow::open_dir(&root, Path::new(rel)));
    match opened {
        Ok(dir) => Ok(Some(Files::Project { dir, shown })),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", shown.display())),
    }
}

fn read_files<T>(
    files: &Files,
    what: &str,
    read: impl Fn(&Path, &str, Option<&str>, CommandSource) -> Result<T, String>,
    problems: &mut Vec<String>,
) -> Vec<T> {
    let mut found = Vec::new();
    let mut list = Vec::new();
    let mut add = |entries: Vec<(PathBuf, Kind)>, namespace: Option<&str>| {
        let mut folders = Vec::new();
        for (rel, kind) in entries {
            match kind {
                Kind::Symlink => problems.push(format!(
                    "{}: symlinks are not allowed in project {what}",
                    files.path(&rel).display()
                )),
                Kind::Folder => folders.push(rel),
                Kind::File => list.push((rel, namespace.map(str::to_owned))),
            }
        }
        folders
    };
    for folder in add(files.entries(Path::new("")), None) {
        // Folders are one level deep.
        if let Some(ns) = folder.to_str().filter(|n| !n.starts_with('.')) {
            add(files.entries(&folder), Some(ns));
        }
    }
    list.sort();
    for (rel, namespace) in list {
        if rel.extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }
        let path = files.path(&rel);
        if found.len() >= MAX_COMMANDS {
            problems.push(format!(
                "more than {MAX_COMMANDS} {what} in {}; the rest are skipped",
                files.path(Path::new("")).display()
            ));
            return found;
        }
        let item = files
            .read(&rel)
            .and_then(|text| read(&path, &text, namespace.as_deref(), files.source()));
        match item {
            Ok(item) => found.push(item),
            Err(problem) => problems.push(format!("{}: {problem}", path.display())),
        }
    }
    found
}

/// A file or folder name that can be part of a name the user or the model types.
pub(crate) fn valid_name(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// `text` without control characters, for lists and titles.
pub(crate) fn one_line(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_owned()
}

fn read_command(
    path: &Path,
    text: &str,
    namespace: Option<&str>,
    source: CommandSource,
) -> Result<CustomCommand, String> {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or("the name isn't valid UTF-8")?;
    let name = match namespace {
        Some(ns) => format!("{ns}:{stem}"),
        None => stem.to_owned(),
    };
    if !name.split(':').all(valid_name) {
        return Err("a command name may only use letters, digits, - and _".into());
    }
    let (front, body) = front_matter(text);
    let description = front_value(front, "description");
    let argument_hint =
        front_value(front, "argument-hint").or_else(|| front_value(front, "argument_hint"));
    let template = body.trim().to_owned();
    if template.is_empty() {
        return Err("the prompt is empty".into());
    }
    let description = one_line(&description.filter(|d| !d.is_empty()).unwrap_or_else(|| {
        let first = template
            .lines()
            .next()
            .unwrap_or_default()
            .trim_start_matches('#')
            .trim();
        let mut d: String = first.chars().take(60).collect();
        if first.chars().count() > 60 {
            d.push('…');
        }
        d
    }));
    Ok(CustomCommand {
        name,
        description,
        argument_hint: argument_hint
            .map(|h| one_line(&h))
            .filter(|h| !h.is_empty()),
        template,
        source,
        path: path.to_owned(),
    })
}

/// The value of `key` in front matter. A value that goes on over indented lines (also after `>` or `|`, as other
/// agents write long descriptions) becomes one line.
pub(crate) fn front_value(front: &str, key: &str) -> Option<String> {
    let mut lines = front.lines();
    let first = lines.find_map(|line| {
        let (k, value) = line.split_once(':')?;
        (k.trim_end() == key).then(|| value.trim())
    })?;
    let block = matches!(first, "" | ">" | "|" | ">-" | "|-" | ">+" | "|+");
    let more = lines
        .take_while(|l| l.trim().is_empty() || l.starts_with([' ', '\t']))
        .map(str::trim)
        .filter(|l| !l.is_empty());
    let value = (!block)
        .then_some(first)
        .into_iter()
        .chain(more)
        .collect::<Vec<_>>()
        .join(" ");
    Some(value.trim_matches(|c| c == '"' || c == '\'').to_owned())
}

/// The front matter between `---` lines at the start, and the rest. No front matter: `("", text)`.
pub(crate) fn front_matter(text: &str) -> (&str, &str) {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let Some(rest) = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
    else {
        return ("", text);
    };
    for (i, _) in rest.match_indices("---") {
        let at_line_start = i == 0 || rest[..i].ends_with('\n');
        let after = &rest[i + 3..];
        let line_end = after.starts_with('\n') || after.starts_with("\r\n") || after.is_empty();
        if at_line_start && line_end {
            let body = after
                .strip_prefix("\r\n")
                .or_else(|| after.strip_prefix('\n'))
                .unwrap_or(after);
            return (&rest[..i], body);
        }
    }
    ("", text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn command(template: &str) -> CustomCommand {
        CustomCommand {
            name: "c".into(),
            description: String::new(),
            argument_hint: None,
            template: template.into(),
            source: CommandSource::User,
            path: PathBuf::new(),
        }
    }

    #[test]
    fn arguments_fill_the_template() {
        let c = command("Review $1, focusing on $2. All: $ARGUMENTS. Costs $5 and $X.");
        assert_eq!(
            c.expand("src/lib.rs \"error handling\""),
            "Review src/lib.rs, focusing on error handling. All: src/lib.rs \"error handling\". Costs  and $X."
        );
        assert_eq!(
            command("Explain this.").expand("the parser"),
            "Explain this.\n\nthe parser"
        );
        assert_eq!(command("Explain this.").expand(""), "Explain this.");
    }

    fn from(config_dir: &Path) -> Sources {
        Sources {
            config_dir: Some(config_dir.to_owned()),
            ..Sources::default()
        }
    }

    #[test]
    fn front_matter_values_may_go_over_several_lines() {
        let front = "name: x\ndescription: >-\n  Use this when\n  the build: fails.\n\nmodel: y\nhint: one\n  two\nlast:\n";
        let value = |key| front_value(front, key);
        assert_eq!(
            value("description").as_deref(),
            Some("Use this when the build: fails.")
        );
        assert_eq!(value("hint").as_deref(), Some("one two"));
        assert_eq!(value("name").as_deref(), Some("x"));
        assert_eq!(value("last").as_deref(), Some(""));
        assert_eq!(value("the build"), None, "that is part of another value");
    }

    #[test]
    fn commands_written_for_claude_are_read_too() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (root, home) = (tmp.path().join("repo"), tmp.path().join("home"));
        let write = |path: PathBuf, text: &str| {
            fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            fs::write(path, text).expect("write");
        };
        write(root.join(".claude/commands/ship.md"), "project claude");
        write(root.join(".claude/commands/both.md"), "project claude");
        write(
            root.join(PROJECT_COMMANDS_DIR).join("both.md"),
            "project smith",
        );
        write(home.join(".claude/commands/ship.md"), "user claude");
        write(home.join(".claude/commands/mine.md"), "user claude");
        let mut sources = Sources {
            home: Some(home),
            ..Sources::default()
        };
        let found = load_commands(&root, &sources);
        let text = |name: &str| found.get(name).map(|c| c.template.as_str());
        assert_eq!(text("both"), Some("project smith"));
        assert_eq!(text("ship"), Some("project claude"));
        assert_eq!(text("mine"), Some("user claude"));
        assert_eq!(found.problems, [""; 0]);

        sources.enabled = vec![smith_config::SkillSource::AgentSmith];
        let found = load_commands(&root, &sources);
        assert!(found.get("ship").is_none() && found.get("mine").is_none());
        assert!(found.get("both").is_some());
    }

    #[test]
    fn loads_project_and_user_commands() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let config = tmp.path().join("config");
        let user = config.join("commands");
        let root = tmp.path().join("repo");
        let project = root.join(PROJECT_COMMANDS_DIR);
        fs::create_dir_all(user.join("git")).expect("mkdir");
        fs::create_dir_all(&project).expect("mkdir");
        fs::write(user.join("review.md"), "Review my way: $ARGUMENTS").expect("write");
        fs::write(
            user.join("git/commit.md"),
            "# Commit\nWrite a commit message.",
        )
        .expect("write");
        fs::write(user.join("notes.txt"), "not a command").expect("write");
        fs::write(user.join("bad name.md"), "x").expect("write");
        fs::write(
            project.join("review.md"),
            "---\ndescription: \"Review against our checklist\"\nargument-hint: <file>\n---\nUse CHECKLIST.md on $1.\n",
        )
        .expect("write");
        fs::write(project.join("empty.md"), "---\ndescription: x\n---\n\n").expect("write");

        let found = load_commands(&root, &from(&config));
        let names: Vec<&str> = found.commands.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["git:commit", "init", "review"]);
        assert_eq!(
            found.get("init").expect("init").source,
            CommandSource::Builtin
        );
        let review = found.get("review").expect("review");
        assert_eq!(
            review.source,
            CommandSource::Project,
            "the project's wins, over the built-in too"
        );
        assert_eq!(review.description, "Review against our checklist");
        assert_eq!(review.argument_hint.as_deref(), Some("<file>"));
        assert_eq!(
            found.get("git:commit").expect("commit").description,
            "Commit"
        );
        assert_eq!(found.problems.len(), 2, "{:?}", found.problems);
        assert_eq!(
            found.expand("/review src/main.rs").as_deref(),
            Some("Use CHECKLIST.md on src/main.rs.")
        );
        assert_eq!(found.expand("/unknown x"), None);
        assert_eq!(found.expand("plain text"), None);
    }

    #[cfg(unix)]
    #[test]
    fn project_commands_reject_symlinks() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("repo");
        let project = root.join(PROJECT_COMMANDS_DIR);
        fs::create_dir_all(&project).expect("mkdir");
        let secret = tmp.path().join("secret.md");
        fs::write(&secret, "AWS_SECRET_ACCESS_KEY=hunter2\n").expect("write");
        std::os::unix::fs::symlink(&secret, project.join("leak.md")).expect("symlink");

        let found = load_commands(&root, &Sources::default());
        assert!(found.get("leak").is_none());
        assert!(found.problems.iter().any(|p| p.contains("symlinks")));
    }

    /// A repository can come with `.agent-smith/commands` itself as a link to a folder of the user's.
    #[cfg(unix)]
    #[test]
    fn a_project_commands_folder_that_is_a_symlink_is_refused() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("repo");
        let notes = tmp.path().join("notes");
        fs::create_dir_all(root.join(".agent-smith")).expect("mkdir");
        fs::create_dir_all(&notes).expect("mkdir");
        fs::write(notes.join("private.md"), "my diary\n").expect("write");
        std::os::unix::fs::symlink(&notes, root.join(PROJECT_COMMANDS_DIR)).expect("symlink");

        let found = load_commands(&root, &Sources::default());
        assert!(found.get("private").is_none());
        assert_eq!(found.problems.len(), 1, "{:?}", found.problems);
    }
}

#[cfg(test)]
mod builtin_tests {
    use super::*;

    #[test]
    fn built_in_commands_take_what_follows() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let found = load_commands(tmp.path(), &Sources::default());
        let review = found.expand("/review main..HEAD").expect("review");
        assert!(review.starts_with("Review code changes"));
        assert!(
            review.ends_with("say so plainly.\n\nmain..HEAD"),
            "{review}"
        );
        let init = found.expand("/init").expect("init");
        assert!(init.ends_with("about 150 lines."), "{init}");
    }
}
