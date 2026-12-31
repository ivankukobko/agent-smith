//! Skills: folders with a `SKILL.md` (the Agent Skills format) that the model loads when a task matches.
//!
//! `<workspace>/.agent-smith/skills/<name>/SKILL.md` (the project's) and `<user config>/skills/<name>/SKILL.md`
//! (the user's); a project skill replaces a user one of the same name. Front matter gives `name` (default: the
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

pub const SKILL_TOOL: &str = "skill";
/// The project's skills, under the workspace root.
pub const PROJECT_SKILLS_DIR: &str = ".agent-smith/skills";
const SKILL_FILE: &str = "SKILL.md";
/// Skills listed at most (their descriptions cost context on every request).
const MAX_SKILLS: usize = 100;
const MAX_DESCRIPTION_CHARS: usize = 300;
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

    /// The `skill` tool, listing the skills; `None` without any.
    pub(crate) fn tool_def(&self) -> Option<ToolDef> {
        if self.skills.is_empty() {
            return None;
        }
        let list: Vec<String> = self
            .skills
            .iter()
            .map(|s| format!("- {}: {}", s.name, s.description))
            .collect();
        Some(ToolDef {
            name: SKILL_TOOL.into(),
            description: format!(
                "Load a skill: instructions (and files) for a kind of task. When a task matches a skill below, \
load it first and follow it. Give `name`; give `file` too to read another file of the skill (the instructions \
list them).\n\nSkills:\n{}",
                list.join("\n")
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
        let safe_body = body.trim().replace("</skill>", "<\\/skill>");
        let files = files(&dir);
        let mut out = format!("<skill name=\"{}\">\n{safe_body}\n</skill>", skill.name);
        if !files.is_empty() {
            out.push_str(&format!(
                "\n\nOther files of this skill (read them with this tool's `file`): {}",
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
        let def = skills.tool_def()?;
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

/// Reads the user's skills from `user_dir` (`<user config>/skills`) and the project's from `workspace`.
pub fn load_skills(workspace: &Path, user_dir: Option<&Path>) -> Skills {
    let mut found = Skills::default();
    if let Some(dir) = user_dir {
        read_dir(dir, None, &mut found);
    }
    let mut project = Skills::default();
    read_dir(
        &workspace.join(PROJECT_SKILLS_DIR),
        Some(workspace),
        &mut project,
    );
    found.skills.retain(|s| project.get(&s.name).is_none());
    found.skills.extend(project.skills);
    found.problems.extend(project.problems);
    found.skills.sort_by(|a, b| a.name.cmp(&b.name));
    if found.skills.len() > MAX_SKILLS {
        found.problems.push(format!(
            "more than {MAX_SKILLS} skills; the rest are left out"
        ));
        found.skills.truncate(MAX_SKILLS);
    }
    found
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
fn project_folders(workspace: &Path) -> io::Result<SkillFolders> {
    let workspace = dunce::canonicalize(workspace)?;
    let root = nofollow::open_root(&workspace)?;
    let names = nofollow::open_dir(&root, Path::new(PROJECT_SKILLS_DIR))?
        .entries()?
        .filter_map(Result::ok)
        .filter_map(|e| {
            let ft = e.file_type().ok()?;
            (ft.is_dir() || ft.is_symlink()).then(|| (e.file_name(), ft.is_symlink()))
        })
        .collect();
    Ok((workspace.join(PROJECT_SKILLS_DIR), names))
}

/// The skills in `dir`: the project's when `workspace` is given, else the user's.
fn read_dir(dir: &Path, workspace: Option<&Path>, found: &mut Skills) {
    let listed = match workspace {
        Some(workspace) => project_folders(workspace),
        None => user_folders(dir),
    };
    let (dir, mut names) = match listed {
        Ok(listed) => listed,
        Err(e) => {
            if e.kind() != io::ErrorKind::NotFound {
                found.problems.push(format!("{}: {e}", dir.display()));
            }
            return;
        }
    };
    names.sort();
    for (name, symlink) in names {
        let skill_dir = dir.join(name);
        if symlink {
            found.problems.push(format!(
                "{}: symlinks are not allowed in project skills",
                skill_dir.display()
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
            Ok(skill) => {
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

fn read_skill(dir: &Path, text: &str, project: bool) -> Result<Skill, String> {
    let (front, _) = crate::commands::front_matter(text);
    let mut name = None;
    let mut description = None;
    for line in front.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value
            .trim()
            .trim_matches(|c| c == '"' || c == '\'')
            .to_owned();
        match key.trim() {
            "name" => name = Some(value),
            "description" => description = Some(value),
            _ => {}
        }
    }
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
    Ok(Skill {
        name,
        description,
        dir: dir.to_owned(),
        project,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn skills_load_list_and_read_their_files() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let user = tmp.path().join("user");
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

        let skills = load_skills(&root, Some(&user));
        let names: Vec<&str> = skills.skills.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["pdf", "release"]);
        assert!(skills.get("release").expect("release").project);
        assert_eq!(skills.problems.len(), 1, "{:?}", skills.problems);
        let def = skills.tool_def().expect("tool");
        assert!(
            def.description
                .contains("- pdf: Fill and read PDF forms\n- release: How we cut a release")
        );

        let loaded = skills
            .call(&json!({"name": "pdf"}), &root, None)
            .expect("load");
        assert_eq!(
            loaded,
            "<skill name=\"pdf\">\n# PDF\nRun scripts/fill.py.\n</skill>\n\nOther files of this skill (read them with this tool's `file`): scripts/fill.py"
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
        assert_eq!(Skills::default().tool_def(), None);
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
        let skills = load_skills(&root, None);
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
        let skills = load_skills(&root, None);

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
        let skills = load_skills(&root, None);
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

        let skills = load_skills(&root, None);
        assert!(skills.get("ext").is_none(), "symlinked skill dir rejected");
        let loaded = skills
            .call(&json!({"name": "ok"}), &root, None)
            .expect("load");
        assert!(
            !loaded.contains("id_rsa"),
            "symlinked dir must not be listed: {loaded}"
        );
    }
}
