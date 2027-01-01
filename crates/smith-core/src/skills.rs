//! Skills: folders with a `SKILL.md` (the Agent Skills format) that the model loads when a task matches.
//!
//! `<workspace>/.agent-smith/skills/<name>/SKILL.md` (the project's) and `<user config>/skills/<name>/SKILL.md`
//! (the user's); a project skill replaces a user one of the same name. `.agents/skills` and `.claude/skills`, in the
//! project and in the home directory, are read too (see [`Sources`]). Front matter gives `name` (default: the
//! folder's) and `description` (required: it's how the model knows when to use the skill). The model sees the
//! list in the `skill` tool's description and loads a skill's instructions, or one of its other files, with it.

use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use smith_policy::{Action, ToolKind};
use smith_providers::ToolDef;
use smith_tools::{Activity, CallSummary, Tool, ToolError, ToolResult, Workspace};
use smith_util::nofollow::{self, Dir};

use crate::sources::{Folder, Sources};

pub const SKILL_TOOL: &str = "skill";
/// The project's skills, under the workspace root.
pub const PROJECT_SKILLS_DIR: &str = ".agent-smith/skills";
const SKILL_FILE: &str = "SKILL.md";
/// Skills listed at most (their descriptions cost context on every request).
const MAX_SKILLS: usize = 100;
const MAX_DESCRIPTION_CHARS: usize = 300;
/// A description cut shorter than this says nothing: the name alone is listed.
const MIN_DESCRIPTION_CHARS: usize = 20;
/// A skill's files are returned up to this size.
const MAX_FILE_BYTES: u64 = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skill {
    pub name: String,
    pub description: String,
    /// The skill's folder.
    pub dir: PathBuf,
    pub project: bool,
}

/// The skills found, sorted by name, and what was wrong with folders that were skipped.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Skills {
    pub skills: Vec<Skill>,
    pub problems: Vec<String>,
}

impl Skills {
    pub fn get(&self, name: &str) -> Option<&Skill> {
        self.skills.iter().find(|s| s.name == name)
    }

    /// The `skill` tool, listing the skills; `None` without any. With `max_chars`, long descriptions are cut so that
    /// the list stays about that long: a folder shared with other agents can hold dozens of skills, and the list is
    /// sent with every request.
    pub(crate) fn tool_def(&self, max_chars: Option<usize>) -> Option<ToolDef> {
        if self.skills.is_empty() {
            return None;
        }
        let list: Vec<(&str, &str)> = self
            .skills
            .iter()
            .map(|s| (s.name.as_str(), s.description.as_str()))
            .collect();
        let list = described(&list, max_chars);
        Some(ToolDef {
            name: SKILL_TOOL.into(),
            description: format!(
                "Load a skill: instructions (and files) for a kind of task. When a task matches a skill below, \
load it first and follow it. Give `name`; give `file` too to read another file of the skill (the instructions \
list them).\n\nSkills:\n{}",
                list
            ),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "name": {"type": "string", "description": "The skill's name."},
                    "file": {"type": "string", "description": "A file of the skill, relative to its folder (optional)."},
                },
                "required": ["name"],
            }),
        })
    }

    /// The skill and the file (relative to its folder) a `skill` call asks for: `SKILL.md` without `file`.
    /// Refuses a `file` that is absolute or climbs out with `..`.
    fn target(&self, input: &Value) -> Result<(&Skill, PathBuf), String> {
        let name = input
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let skill = self.get(name).ok_or_else(|| {
            let names: Vec<&str> = self.skills.iter().map(|s| s.name.as_str()).collect();
            format!("no skill {name:?}; there are: {}", names.join(", "))
        })?;
        let file = input
            .get("file")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|f| !f.is_empty());
        let Some(file) = file else {
            return Ok((skill, PathBuf::from(SKILL_FILE)));
        };
        let mut rel = PathBuf::new();
        for part in Path::new(file).components() {
            match part {
                Component::Normal(part) => rel.push(part),
                Component::CurDir => {}
                _ => return Err(format!("{file} isn't a file of the skill {}", skill.name)),
            }
        }
        if rel.as_os_str().is_empty() {
            return Err(format!("{file} isn't a file of the skill {}", skill.name));
        }
        Ok((skill, rel))
    }

    /// Runs a `skill` call: the skill's instructions and the list of its other files, or one of its files.
    /// `workspace` is the workspace root, where the project's skills are.
    pub(crate) fn call(
        &self,
        input: &Value,
        workspace: &Path,
        guard: Option<&smith_policy::PathGuard>,
    ) -> Result<String, String> {
        let (skill, rel) = self.target(input)?;
        let shown = rel.to_string_lossy().replace('\\', "/");
        // No symlink is followed below, so the path as written is the file that is read.
        if guard.is_some_and(|g| g.is_read_denied(&skill.dir.join(&rel))) {
            return Err(format!("{shown} is denied by policy.paths.read_deny"));
        }
        let dir = open_skill(&skill.dir, skill.project.then_some(workspace))
            .map_err(|e| format!("{shown}: {e}"))?;
        let text = read_in_skill(&dir, &rel).map_err(|e| format!("{shown}: {e}"))?;
        if input
            .get("file")
            .and_then(Value::as_str)
            .is_some_and(|f| !f.trim().is_empty())
        {
            return Ok(text);
        }
        let (_, body) = crate::commands::front_matter(&text);
        let folder = skill.dir.display().to_string();
        let safe_body = body
            .trim()
            .replace("${CLAUDE_SKILL_DIR}", &folder)
            .replace("</skill>", "<\\/skill>");
        let files = files(&dir);
        let mut out = format!("<skill name=\"{}\">\n{safe_body}\n</skill>", skill.name);
        if !files.is_empty() {
            out.push_str(&format!(
                "\n\nOther files of this skill, in {folder} (read them with this tool's `file`): {}",
                files.join(", ")
            ));
        }
        Ok(out)
    }
}

/// The `skill` tool for one prompt's skills. It is a tool like the others, so its calls go through
/// `Session::execute`: the policy (which sees the file it reads), approvals, hooks and the audit log.
#[derive(Debug)]
pub(crate) struct SkillTool {
    skills: Arc<Skills>,
    def: ToolDef,
}

impl SkillTool {
    /// `None` without any skills: then there is no `skill` tool.
    pub(crate) fn new(skills: Arc<Skills>) -> Option<Self> {
        let def = skills.tool_def(None)?;
        Some(Self { skills, def })
    }
}

impl Tool for SkillTool {
    fn name(&self) -> &str {
        SKILL_TOOL
    }

    fn description(&self) -> &str {
        &self.def.description
    }

    fn input_schema(&self) -> Value {
        self.def.input_schema.clone()
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Read
    }

    fn action(&self, _: &Workspace, input: &Value) -> Result<Action, ToolError> {
        let (skill, rel) = self.skills.target(input).map_err(ToolError::Failed)?;
        Ok(Action::new(ToolKind::Read).reading(skill.dir.join(rel)))
    }

    fn call(&self, workspace: Arc<Workspace>, input: Value) -> BoxFuture<'static, ToolResult> {
        let skills = self.skills.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                skills.call(&input, workspace.root(), Some(workspace.guard()))
            })
            .await
            .unwrap_or_else(|e| Err(format!("reading the skill failed: {e}")))
            .map_err(ToolError::Failed)
        })
    }

    fn summarize(&self, input: &Value) -> CallSummary {
        let skill = input.get("name").and_then(Value::as_str).unwrap_or("?");
        let title = match input.get("file").and_then(Value::as_str) {
            Some(file) => format!("Skill {skill}: {file}"),
            None => format!("Skill {skill}"),
        };
        CallSummary::new(title, Activity::Read)
    }
}

/// Opens the skill folder `dir` without following a symlink anywhere on the way. A project's skills
/// (`workspace` is given) are in the workspace, where a command left running can swap a file or folder for a
/// symlink at any moment, so the path is walked from the workspace root one part at a time, and each part that
/// is opened must be the one that was checked. The user's skill folders may be symlinks (to a dotfiles
/// repository, say); the files in them may not.
fn open_skill(dir: &Path, workspace: Option<&Path>) -> io::Result<Dir> {
    let Some(workspace) = workspace else {
        return nofollow::open_root(&dunce::canonicalize(dir)?);
    };
    let workspace = dunce::canonicalize(workspace)?;
    let inside = dir
        .strip_prefix(&workspace)
        .map_err(|_| io::Error::new(io::ErrorKind::NotFound, "the skill isn't in the workspace"))?;
    nofollow::open_dir(&nofollow::open_root(&workspace)?, inside)
}

/// The text of `rel` in the opened skill folder `dir`; no symlink on the way is followed.
fn read_in_skill(dir: &Dir, rel: &Path) -> io::Result<String> {
    let bytes = nofollow::read(dir, rel, MAX_FILE_BYTES)?;
    String::from_utf8(bytes).map_err(|_| io::Error::other("not valid UTF-8 text"))
}

/// The skill's files other than SKILL.md, relative to its folder (two levels deep, at most 50). Symlinks are left
/// out, and folders are opened below `dir` without following one swapped in meanwhile, so nothing outside the
/// skill is listed.
fn files(dir: &Dir) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![(PathBuf::new(), 0)];
    while let Some((at, depth)) = stack.pop() {
        let Ok(entries) = nofollow::open_dir(dir, &at).and_then(|d| d.entries()) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let rel = at.join(entry.file_name());
            if ft.is_dir() && depth < 2 {
                stack.push((rel, depth + 1));
            } else if ft.is_file() && !(depth == 0 && name == SKILL_FILE) {
                out.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    out.sort();
    out.truncate(50);
    out
}

/// A line for each name and its description. With `max_chars`, long descriptions are cut so that the list stays
/// about that long.
pub(crate) fn described(items: &[(&str, &str)], max_chars: Option<usize>) -> String {
    let lengths: Vec<usize> = items.iter().map(|(_, d)| d.chars().count()).collect();
    let names: usize = items.iter().map(|(name, _)| name.len() + 5).sum();
    let room = max_chars.unwrap_or(usize::MAX).saturating_sub(names);
    // The most that fits: short descriptions leave their room to the long ones.
    let longest = (0..=MAX_DESCRIPTION_CHARS + 1)
        .rev()
        .find(|&cap| lengths.iter().map(|&l| l.min(cap)).sum::<usize>() <= room)
        .unwrap_or(0);
    let lines: Vec<String> = items
        .iter()
        .map(|(name, description)| match clip(description, longest) {
            None => format!("- {name}"),
            Some(description) => format!("- {name}: {description}"),
        })
        .collect();
    lines.join("\n")
}

/// `text` up to `max` characters; `None` when nothing useful is left of it.
fn clip(text: &str, max: usize) -> Option<String> {
    if text.chars().count() <= max {
        return Some(text.to_owned());
    }
    (max >= MIN_DESCRIPTION_CHARS).then(|| {
        let cut: String = text.chars().take(max - 1).collect();
        format!("{}…", cut.trim_end())
    })
}

/// Reads the project's skills in `workspace` and the user's, from `sources`. For one name the first folder wins.
pub fn load_skills(workspace: &Path, sources: &Sources) -> Skills {
    let mut found = Skills::default();
    let mut links = Links::default();
    for folder in sources.skills() {
        let mut here = Skills::default();
        read_dir(&folder, workspace, &mut here, &mut links);
        here.skills.retain(|s| found.get(&s.name).is_none());
        found.skills.extend(here.skills);
        found.problems.extend(here.problems);
    }
    // Agents share skills by linking one folder to another. A link isn't followed in a project, but there is
    // nothing to report when the skill was found where it really is.
    for (name, problem) in links.skills {
        if found.get(&name).is_none() {
            found.problems.push(problem);
        }
    }
    if !found.skills.iter().any(|s| s.project) {
        found.problems.extend(links.folders);
    }
    if found.skills.len() > MAX_SKILLS {
        found.problems.push(format!(
            "more than {MAX_SKILLS} skills; the rest are left out"
        ));
        found.skills.truncate(MAX_SKILLS);
    }
    found.skills.sort_by(|a, b| a.name.cmp(&b.name));
    found
}

/// Symlinks in a project's skill folders, which are not followed: single skills by name, and whole folders.
#[derive(Default)]
struct Links {
    skills: Vec<(String, String)>,
    folders: Vec<String>,
}

/// A folder with skills in it, and the names of the folders and symlinks there.
type SkillFolders = (PathBuf, Vec<(std::ffi::OsString, bool)>);

/// The user's skill folders. They may be symlinks, and are listed as folders.
fn user_folders(dir: &Path) -> io::Result<SkillFolders> {
    let dir = dunce::canonicalize(dir)?;
    let names = std::fs::read_dir(&dir)?
        .filter_map(Result::ok)
        .filter(|e| e.path().is_dir())
        .map(|e| (e.file_name(), false))
        .collect();
    Ok((dir, names))
}

/// The project's skill folders, listed without following a symlink on the way to them; `true` marks a symlink.
fn project_folders(workspace: &Path, rel: &str) -> io::Result<SkillFolders> {
    let workspace = dunce::canonicalize(workspace)?;
    let root = nofollow::open_root(&workspace)?;
    let names = nofollow::open_dir(&root, Path::new(rel))?
        .entries()?
        .filter_map(Result::ok)
        .filter_map(|e| {
            let ft = e.file_type().ok()?;
            (ft.is_dir() || ft.is_symlink()).then(|| (e.file_name(), ft.is_symlink()))
        })
        .collect();
    Ok((workspace.join(rel), names))
}

/// The skills in `folder`.
fn read_dir(folder: &Folder, workspace: &Path, found: &mut Skills, links: &mut Links) {
    let (listed, workspace, shown) = match folder {
        Folder::Project(rel) => (
            project_folders(workspace, rel),
            Some(workspace),
            workspace.join(rel),
        ),
        Folder::User(dir) => (user_folders(dir), None, dir.clone()),
    };
    let (dir, mut names) = match listed {
        Ok(listed) => listed,
        Err(e) => {
            let problem = format!("{}: {e}", shown.display());
            match e.kind() {
                io::ErrorKind::NotFound => {}
                io::ErrorKind::PermissionDenied if workspace.is_some() => {
                    links.folders.push(problem);
                }
                _ => found.problems.push(problem),
            }
            return;
        }
    };
    names.sort();
    for (name, symlink) in names {
        let skill_dir = dir.join(&name);
        if symlink {
            links.skills.push((
                name.to_string_lossy().into_owned(),
                format!(
                    "{}: symlinks are not allowed in project skills",
                    skill_dir.display()
                ),
            ));
            continue;
        }
        let file = skill_dir.join(SKILL_FILE);
        let text = match open_skill(&skill_dir, workspace)
            .and_then(|d| read_in_skill(&d, Path::new(SKILL_FILE)))
        {
            Ok(text) => Ok(text),
            // A folder without a SKILL.md isn't a skill.
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => Err(e.to_string()),
        };
        match text.and_then(|text| read_skill(&skill_dir, &text, workspace.is_some())) {
            // Meant to be started by the user, not the model.
            Ok(None) => {}
            Ok(Some(skill)) => {
                if found.get(&skill.name).is_some() {
                    found.problems.push(format!(
                        "{}: duplicate skill name {:?}",
                        file.display(),
                        skill.name
                    ));
                } else {
                    found.skills.push(skill);
                }
            }
            Err(problem) => found
                .problems
                .push(format!("{}: {problem}", file.display())),
        }
    }
}

/// The name and description of the skill whose `SKILL.md` is `text`, in a folder called `folder`; an error says why
/// smith can't use it.
pub fn check_skill(folder: &str, text: &str) -> Result<(String, String), String> {
    match read_skill(Path::new(folder), text, false)? {
        Some(skill) => Ok((skill.name, skill.description)),
        None => Err("the model isn't to load it by itself (disable-model-invocation)".into()),
    }
}

/// The skill in `dir`; `None` for one the model isn't to load by itself.
fn read_skill(dir: &Path, text: &str, project: bool) -> Result<Option<Skill>, String> {
    let (front, _) = crate::commands::front_matter(text);
    let value = |key| crate::commands::front_value(front, key);
    if value("disable-model-invocation").as_deref() == Some("true") {
        return Ok(None);
    }
    let (name, description) = (value("name"), value("description"));
    let name = name
        .filter(|n| !n.is_empty())
        .or_else(|| dir.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_default();
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err("a skill name may only use letters, digits, - and _".into());
    }
    let description = description.filter(|d| !d.is_empty()).ok_or(
        "the front matter needs a description: it's how the model knows when to use the skill",
    )?;
    let description = if description.chars().count() > MAX_DESCRIPTION_CHARS {
        let cut: String = description.chars().take(MAX_DESCRIPTION_CHARS).collect();
        format!("{cut}…")
    } else {
        description
    };
    Ok(Some(Skill {
        name,
        description,
        dir: dir.to_owned(),
        project,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn skills_load_list_and_read_their_files() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let config = tmp.path().join("config");
        let user = config.join("skills");
        let root = tmp.path().join("repo");
        let pdf = user.join("pdf");
        fs::create_dir_all(pdf.join("scripts")).expect("mkdir");
        fs::write(
            pdf.join("SKILL.md"),
            "---\nname: pdf\ndescription: Fill and read PDF forms\n---\n# PDF\nRun scripts/fill.py.\n",
        )
        .expect("write");
        fs::write(pdf.join("scripts/fill.py"), "print('fill')\n").expect("write");
        fs::create_dir_all(user.join("nodesc")).expect("mkdir");
        fs::write(user.join("nodesc/SKILL.md"), "just text").expect("write");
        let project = root.join(PROJECT_SKILLS_DIR).join("release");
        fs::create_dir_all(&project).expect("mkdir");
        fs::write(
            project.join("SKILL.md"),
            "---\ndescription: How we cut a release\n---\nTag it.\n",
        )
        .expect("write");
        fs::write(tmp.path().join("secret.txt"), "no").expect("write");

        let skills = load_skills(&root, &from(Some(&config), None));
        let names: Vec<&str> = skills.skills.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["pdf", "release"]);
        assert!(skills.get("release").expect("release").project);
        assert_eq!(skills.problems.len(), 1, "{:?}", skills.problems);
        let def = skills.tool_def(None).expect("tool");
        assert!(
            def.description
                .contains("- pdf: Fill and read PDF forms\n- release: How we cut a release")
        );

        let loaded = skills
            .call(&json!({"name": "pdf"}), &root, None)
            .expect("load");
        assert_eq!(
            loaded,
            format!(
                "<skill name=\"pdf\">\n# PDF\nRun scripts/fill.py.\n</skill>\n\nOther files of this skill, in {} (read them with this tool's `file`): scripts/fill.py",
                dunce::canonicalize(&pdf).expect("canonical").display()
            )
        );
        assert_eq!(
            skills
                .call(
                    &json!({"name": "pdf", "file": "scripts/fill.py"}),
                    &root,
                    None
                )
                .expect("file"),
            "print('fill')\n"
        );
        assert!(
            skills
                .call(
                    &json!({"name": "pdf", "file": "../../secret.txt"}),
                    &root,
                    None
                )
                .is_err()
        );
        assert!(
            skills
                .call(&json!({"name": "nope"}), &root, None)
                .is_err_and(|e| e.contains("pdf, release"))
        );
        assert_eq!(Skills::default().tool_def(None), None);
    }

    /// A command left running in the workspace swaps a skill's file for a symlink to a secret outside it, over
    /// and over. Reading the skill must never return the secret: once the path was checked and then read, which
    /// followed the link if it was swapped in between.
    #[cfg(unix)]
    #[test]
    fn a_file_swapped_for_a_symlink_is_never_followed() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("repo");
        let dir = root.join(PROJECT_SKILLS_DIR).join("ok");
        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(dir.join("SKILL.md"), "---\ndescription: ok\n---\nhi\n").expect("write");
        fs::write(dir.join("notes.md"), "plain notes").expect("write");
        let secret = tmp.path().join("id_rsa");
        fs::write(&secret, "TOPSECRET").expect("write");
        let skills = load_skills(&root, &Sources::default());
        assert!(skills.get("ok").is_some(), "{:?}", skills.problems);

        let stop = Arc::new(AtomicBool::new(false));
        let swapper = {
            let (stop, dir) = (stop.clone(), dir.clone());
            std::thread::spawn(move || {
                let (plain, link) = (dir.join(".plain"), dir.join(".link"));
                while !stop.load(Ordering::Relaxed) {
                    let _ = fs::write(&plain, "plain notes");
                    let _ = fs::rename(&plain, dir.join("notes.md"));
                    let _ = std::os::unix::fs::symlink(&secret, &link);
                    let _ = fs::rename(&link, dir.join("notes.md"));
                }
            })
        };
        let input = json!({"name": "ok", "file": "notes.md"});
        let mut plain = 0;
        for _ in 0..3000 {
            match skills.call(&input, &root, None) {
                Ok(text) if text.contains("TOPSECRET") => {
                    stop.store(true, Ordering::Relaxed);
                    panic!("read the secret through a swapped-in symlink");
                }
                Ok(_) => plain += 1,
                Err(_) => {}
            }
        }
        stop.store(true, Ordering::Relaxed);
        swapper.join().expect("swapper");
        assert!(plain > 0, "the plain file was never read");
    }

    /// The same with a folder of the skill: its listing must never show what is in the folder outside.
    #[cfg(unix)]
    #[test]
    fn a_folder_swapped_for_a_symlink_is_never_listed() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("repo");
        let dir = root.join(PROJECT_SKILLS_DIR).join("ok");
        fs::create_dir_all(dir.join("sub")).expect("mkdir");
        fs::write(dir.join("SKILL.md"), "---\ndescription: ok\n---\nhi\n").expect("write");
        fs::write(dir.join("sub/plain.md"), "plain").expect("write");
        // Folders to go through between listing `sub` and opening it, which is when the swap matters.
        for i in 0..200 {
            fs::create_dir(dir.join(format!("empty{i}"))).expect("mkdir");
        }
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&outside).expect("mkdir");
        fs::write(outside.join("id_rsa"), "secret").expect("write");
        let skills = load_skills(&root, &Sources::default());

        let stop = Arc::new(AtomicBool::new(false));
        let swapper = {
            let (stop, dir) = (stop.clone(), dir.clone());
            std::thread::spawn(move || {
                let (sub, aside, link) = (dir.join("sub"), dir.join(".aside"), dir.join(".link"));
                while !stop.load(Ordering::Relaxed) {
                    let _ = std::os::unix::fs::symlink(&outside, &link);
                    let _ = fs::rename(&sub, &aside);
                    let _ = fs::rename(&link, &sub);
                    let _ = fs::remove_file(&sub);
                    let _ = fs::rename(&aside, &sub);
                }
            })
        };
        let input = json!({"name": "ok"});
        let (mut plain, mut leaked) = (0, false);
        for _ in 0..120 {
            let text = skills.call(&input, &root, None).unwrap_or_default();
            leaked |= text.contains("id_rsa");
            plain += usize::from(text.contains("sub/plain.md"));
        }
        stop.store(true, Ordering::Relaxed);
        swapper.join().expect("swapper");
        assert!(!leaked, "listed a folder outside the skill");
        assert!(plain > 0, "the skill's own folder was never listed");
    }

    /// The skills folder itself, or `.agent-smith`, may be a link to skills elsewhere: nothing there is offered.
    #[cfg(unix)]
    #[test]
    fn a_symlinked_project_skills_folder_is_refused() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("repo");
        let external = tmp.path().join("external");
        fs::create_dir_all(external.join("ext")).expect("mkdir");
        fs::write(external.join("ext/SKILL.md"), "---\ndescription: x\n---\n").expect("write");
        fs::create_dir_all(root.join(".agent-smith")).expect("mkdir");
        std::os::unix::fs::symlink(&external, root.join(PROJECT_SKILLS_DIR)).expect("symlink");
        let skills = load_skills(&root, &Sources::default());
        assert_eq!(skills.skills, []);
        assert_eq!(skills.problems.len(), 1, "{:?}", skills.problems);
        assert!(
            !skills.problems[0].contains("ext/"),
            "{:?}",
            skills.problems
        );
    }

    #[cfg(unix)]
    #[test]
    fn project_skills_reject_symlinks_and_do_not_list_symlinked_dirs() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("repo");
        let external = tmp.path().join("external");
        fs::create_dir_all(&external).expect("mkdir");
        fs::write(external.join("id_rsa"), "secret").expect("write");
        fs::write(
            external.join("SKILL.md"),
            "---\ndescription: external\n---\nbody\n",
        )
        .expect("write");
        let skills_root = root.join(PROJECT_SKILLS_DIR);
        fs::create_dir_all(skills_root.join("ok")).expect("mkdir");
        fs::write(
            skills_root.join("ok/SKILL.md"),
            "---\ndescription: ok skill\n---\nhello\n",
        )
        .expect("write");
        std::os::unix::fs::symlink(&external, skills_root.join("ext")).expect("symlink");
        std::os::unix::fs::symlink(&external, skills_root.join("ok/linked")).expect("symlink");

        let skills = load_skills(&root, &Sources::default());
        assert!(skills.get("ext").is_none(), "symlinked skill dir rejected");
        let loaded = skills
            .call(&json!({"name": "ok"}), &root, None)
            .expect("load");
        assert!(
            !loaded.contains("id_rsa"),
            "symlinked dir must not be listed: {loaded}"
        );
    }

    fn from(config_dir: Option<&Path>, home: Option<&Path>) -> Sources {
        Sources {
            config_dir: config_dir.map(Path::to_owned),
            home: home.map(Path::to_owned),
            ..Sources::default()
        }
    }

    fn write_skill(folder: &Path, name: &str, description: &str) {
        let dir = folder.join(name);
        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(
            dir.join(SKILL_FILE),
            format!("---\ndescription: {description}\n---\nIn ${{CLAUDE_SKILL_DIR}}.\n"),
        )
        .expect("write");
    }

    #[test]
    fn skills_shared_with_other_agents_are_read_in_order() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (root, home) = (tmp.path().join("repo"), tmp.path().join("home"));
        write_skill(&root.join(PROJECT_SKILLS_DIR), "a", "project smith");
        write_skill(&root.join(".agents/skills"), "a", "project agents");
        write_skill(&root.join(".agents/skills"), "b", "project agents");
        write_skill(&root.join(".claude/skills"), "b", "project claude");
        write_skill(&root.join(".claude/skills"), "c", "project claude");
        write_skill(&home.join(".agents/skills"), "c", "user agents");
        write_skill(&home.join(".agents/skills"), "d", "user agents");
        write_skill(&home.join(".claude/skills"), "d", "user claude");
        write_skill(&home.join(".claude/skills"), "e", "user claude");
        write_skill(
            &home.join(".claude/skills"),
            "deploy",
            "x\ndisable-model-invocation: true",
        );
        let mut sources = from(None, Some(&home));
        let listed = |sources: &Sources| -> Vec<String> {
            let skills = load_skills(&root, sources);
            assert_eq!(skills.problems, [""; 0]);
            skills
                .skills
                .iter()
                .map(|s| format!("{} {}", s.name, s.description))
                .collect()
        };
        assert_eq!(
            listed(&sources),
            [
                "a project smith",
                "b project agents",
                "c project claude",
                "d user agents",
                "e user claude"
            ]
        );
        sources.enabled = vec![smith_config::SkillSource::Claude];
        assert_eq!(
            listed(&sources),
            [
                "b project claude",
                "c project claude",
                "d user claude",
                "e user claude"
            ]
        );

        let text = load_skills(&root, &sources)
            .call(&json!({"name": "e"}), &root, None)
            .expect("load");
        let folder = dunce::canonicalize(home.join(".claude/skills/e")).expect("canonical");
        assert!(
            text.contains(&format!("In {}.", folder.display())),
            "{text}"
        );
    }

    /// `npx skills` keeps a skill in `.agents/skills` and links it from `.claude/skills`.
    #[cfg(unix)]
    #[test]
    fn links_between_shared_folders_are_no_problem_but_are_not_followed() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("repo");
        write_skill(&root.join(".agents/skills"), "shared", "x");
        write_skill(&tmp.path().join("outside"), "stolen", "x");
        fs::create_dir_all(root.join(".claude/skills")).expect("mkdir");
        let link = |to: &str, at: &str| {
            std::os::unix::fs::symlink(to, root.join(at)).expect("symlink");
        };
        link("../../.agents/skills/shared", ".claude/skills/shared");
        link("../../../outside/stolen", ".claude/skills/stolen");
        let skills = load_skills(&root, &Sources::default());
        assert_eq!(skills.skills.len(), 1);
        assert_eq!(skills.problems.len(), 1, "{:?}", skills.problems);
        assert!(skills.problems[0].contains("stolen"));

        // The whole folder.
        fs::remove_dir_all(root.join(".claude")).expect("remove");
        fs::create_dir(root.join(".claude")).expect("mkdir");
        link("../.agents/skills", ".claude/skills");
        let skills = load_skills(&root, &Sources::default());
        assert_eq!(skills.skills.len(), 1);
        assert_eq!(skills.problems, [""; 0]);
    }

    #[test]
    fn the_list_of_many_skills_is_cut_to_fit_a_small_window() {
        let skill = |name: &str, description: String| Skill {
            name: name.into(),
            description,
            dir: PathBuf::new(),
            project: false,
        };
        let mut skills = Skills::default();
        skills.skills.push(skill("short", "Fits as it is".into()));
        for i in 0..20 {
            skills
                .skills
                .push(skill(&format!("long-{i:02}"), "d".repeat(280)));
        }
        let list = |max| {
            let def = skills.tool_def(max).expect("tool").description;
            def.split_once("Skills:\n").expect("list").1.to_owned()
        };
        assert!(list(None).contains(&"d".repeat(280)));
        assert_eq!(list(Some(100_000)), list(None));
        let cut = list(Some(2_000));
        assert!(cut.chars().count() <= 2_020, "{}", cut.chars().count());
        assert!(cut.contains("- short: Fits as it is\n"), "{cut}");
        assert!(cut.contains("- long-19: ddd"), "{cut}");
        // No room for descriptions: every skill can still be found by its name.
        assert_eq!(list(Some(10)).lines().last(), Some("- long-19"));
    }
}
