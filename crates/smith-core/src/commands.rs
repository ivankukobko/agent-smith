//! Custom slash commands: Markdown files whose body is a prompt template.
//!
//! `<workspace>/.agent-smith/commands/<name>.md` (the project's) and `<user config>/commands/<name>.md` (the
//! user's, for every project); a project command replaces a user one of the same name. A subdirectory makes a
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

use serde::Serialize;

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
        let rest = line.trim_start().strip_prefix('/')?;
        let (name, args) = rest
            .split_once(char::is_whitespace)
            .map_or((rest.trim(), ""), |(n, a)| (n, a.trim()));
        self.get(name).map(|c| c.expand(args))
    }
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
fn split_args(args: &str) -> Vec<String> {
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

/// Reads the user's commands from `user_dir` (`<user config>/commands`) and the project's from `workspace`;
/// the project's replace the user's of the same name.
pub fn load_commands(workspace: &Path, user_dir: Option<&Path>) -> Commands {
    let mut found = Commands::default();
    if let Some(dir) = user_dir {
        read_dir(dir, CommandSource::User, &mut found);
    }
    let builtin = builtin_commands()
        .into_iter()
        .filter(|b| found.get(&b.name).is_none())
        .collect::<Vec<_>>();
    found.commands.extend(builtin);
    let mut project = Commands::default();
    read_dir(
        &workspace.join(PROJECT_COMMANDS_DIR),
        CommandSource::Project,
        &mut project,
    );
    found.commands.retain(|c| project.get(&c.name).is_none());
    found.commands.extend(project.commands);
    found.problems.extend(project.problems);
    found.commands.sort_by(|a, b| a.name.cmp(&b.name));
    found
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

fn read_dir(dir: &Path, source: CommandSource, found: &mut Commands) {
    let Ok(canon_dir) = dunce::canonicalize(dir) else {
        return;
    };
    let restrict_symlinks = source == CommandSource::Project;
    let mut files = Vec::new();
    for entry in entries(&canon_dir) {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if restrict_symlinks && ft.is_symlink() {
            found.problems.push(format!(
                "{}: symlinks are not allowed in project commands",
                entry.path().display()
            ));
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            let Some(ns) = path.file_name().and_then(|n| n.to_str()).map(str::to_owned) else {
                continue;
            };
            if ns.starts_with('.') {
                continue;
            }
            for sub in entries(&path) {
                if restrict_symlinks && sub.file_type().is_ok_and(|t| t.is_symlink()) {
                    found.problems.push(format!(
                        "{}: symlinks are not allowed in project commands",
                        sub.path().display()
                    ));
                    continue;
                }
                files.push((sub.path(), Some(ns.clone())));
            }
        } else {
            files.push((path, None));
        }
    }
    files.sort();
    for (path, namespace) in files {
        if path.extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }
        if restrict_symlinks {
            match dunce::canonicalize(&path) {
                Ok(real) if real.starts_with(&canon_dir) && real.is_file() => {}
                _ => {
                    found.problems.push(format!(
                        "{}: must stay inside {}",
                        path.display(),
                        canon_dir.display()
                    ));
                    continue;
                }
            }
        }
        if found.commands.len() >= MAX_COMMANDS {
            found.problems.push(format!(
                "more than {MAX_COMMANDS} commands in {}; the rest are skipped",
                dir.display()
            ));
            return;
        }
        match read_command(&path, namespace.as_deref(), source) {
            Ok(command) => found.commands.push(command),
            Err(problem) => found
                .problems
                .push(format!("{}: {problem}", path.display())),
        }
    }
}

fn entries(dir: &Path) -> Vec<std::fs::DirEntry> {
    std::fs::read_dir(dir)
        .map(|rd| rd.filter_map(Result::ok).collect())
        .unwrap_or_default()
}

fn read_command(
    path: &Path,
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
    let valid = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    };
    if !name.split(':').all(valid) {
        return Err("a command name may only use letters, digits, - and _".into());
    }
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if meta.len() > MAX_FILE_BYTES {
        return Err(format!("larger than {} KiB", MAX_FILE_BYTES / 1024));
    }
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let (front, body) = front_matter(&text);
    let mut description = None;
    let mut argument_hint = None;
    for line in front.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value
            .trim()
            .trim_matches(|c| c == '"' || c == '\'')
            .to_owned();
        match key.trim() {
            "description" => description = Some(value),
            "argument-hint" | "argument_hint" => argument_hint = Some(value),
            _ => {}
        }
    }
    let template = body.trim().to_owned();
    if template.is_empty() {
        return Err("the prompt is empty".into());
    }
    let sanitize = |s: String| -> String {
        s.chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect::<String>()
            .trim()
            .to_owned()
    };
    let description = sanitize(description.filter(|d| !d.is_empty()).unwrap_or_else(|| {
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
        argument_hint: argument_hint.map(sanitize).filter(|h| !h.is_empty()),
        template,
        source,
        path: path.to_owned(),
    })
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

    #[test]
    fn loads_project_and_user_commands() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let user = tmp.path().join("user");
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

        let found = load_commands(&root, Some(&user));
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

        let found = load_commands(&root, None);
        assert!(found.get("leak").is_none());
        assert!(found.problems.iter().any(|p| p.contains("symlinks")));
    }
}

#[cfg(test)]
mod builtin_tests {
    use super::*;

    #[test]
    fn built_in_commands_take_what_follows() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let found = load_commands(tmp.path(), None);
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
