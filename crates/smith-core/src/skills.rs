//! Skills: folders with a `SKILL.md` (the Agent Skills format) that the model loads when a task matches.
//!
//! `<workspace>/.agent-smith/skills/<name>/SKILL.md` (the project's) and `<user config>/skills/<name>/SKILL.md`
//! (the user's); a project skill replaces a user one of the same name. Front matter gives `name` (default: the
//! folder's) and `description` (required: it's how the model knows when to use the skill). The model sees the
//! list in the `skill` tool's description and loads a skill's instructions, or one of its other files, with it.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use smith_providers::ToolDef;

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

    /// Runs a `skill` call: the skill's instructions and the list of its other files, or one of its files.
    pub(crate) fn call(
        &self,
        input: &Value,
        guard: Option<&smith_policy::PathGuard>,
    ) -> Result<String, String> {
        let name = input
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let skill = self.get(name).ok_or_else(|| {
            let names: Vec<&str> = self.skills.iter().map(|s| s.name.as_str()).collect();
            format!("no skill {name:?}; there are: {}", names.join(", "))
        })?;
        let canon_dir = dunce::canonicalize(&skill.dir)
            .map_err(|_| format!("skill {} folder is unavailable", skill.name))?;
        let file = input
            .get("file")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|f| !f.is_empty());
        match file {
            None => {
                let skill_file = dunce::canonicalize(canon_dir.join(SKILL_FILE))
                    .map_err(|e| format!("{SKILL_FILE}: {e}"))?;
                if !skill_file.starts_with(&canon_dir) || !skill_file.is_file() {
                    return Err(format!("{SKILL_FILE} isn't inside skill {}", skill.name));
                }
                if guard.is_some_and(|g| g.is_read_denied(&skill_file)) {
                    return Err(format!("{SKILL_FILE} is denied by policy.paths.read_deny"));
                }
                let text = read(&skill_file)?;
                let (_, body) = crate::commands::front_matter(&text);
                let safe_body = body.trim().replace("</skill>", "<\\/skill>");
                let files = files(&canon_dir);
                let mut out = format!("<skill name=\"{}\">\n{safe_body}\n</skill>", skill.name);
                if !files.is_empty() {
                    out.push_str(&format!(
                        "\n\nOther files of this skill (read them with this tool's `file`): {}",
                        files.join(", ")
                    ));
                }
                Ok(out)
            }
            Some(file) => {
                let path = canon_dir.join(file);
                // Only files inside the skill's folder; read the canonical path to avoid TOCTOU.
                let canonical = dunce::canonicalize(&path)
                    .ok()
                    .filter(|p| p.starts_with(&canon_dir) && p.is_file())
                    .ok_or_else(|| format!("{file} isn't a file of the skill {}", skill.name))?;
                if guard.is_some_and(|g| g.is_read_denied(&canonical)) {
                    return Err(format!("{file} is denied by policy.paths.read_deny"));
                }
                read(&canonical)
            }
        }
    }
}

fn read(path: &Path) -> Result<String, String> {
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if meta.len() > MAX_FILE_BYTES {
        return Err(format!(
            "{} is larger than {} KiB",
            path.display(),
            MAX_FILE_BYTES / 1024
        ));
    }
    std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))
}

/// The skill's files other than SKILL.md, relative to its folder (two levels deep, at most 50).
/// Ignores symlinks so an untrusted skill cannot list external directories.
fn files(dir: &Path) -> Vec<String> {
    let Ok(canon_dir) = dunce::canonicalize(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut stack = vec![(canon_dir.clone(), 0)];
    while let Some((at, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&at) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            if ft.is_dir() && depth < 2 {
                stack.push((path, depth + 1));
            } else if ft.is_file()
                && !(depth == 0 && name == SKILL_FILE)
                && let Ok(rel) = path.strip_prefix(&canon_dir)
            {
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
        read_dir(dir, false, &mut found);
    }
    let mut project = Skills::default();
    read_dir(&workspace.join(PROJECT_SKILLS_DIR), true, &mut project);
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

fn read_dir(dir: &Path, project: bool, found: &mut Skills) {
    let Ok(canon_dir) = dunce::canonicalize(dir) else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(&canon_dir) else {
        return;
    };
    let mut dirs: Vec<PathBuf> = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if project && ft.is_symlink() {
            found.problems.push(format!(
                "{}: symlinks are not allowed in project skills",
                entry.path().display()
            ));
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            dirs.push(path);
        }
    }
    dirs.sort();
    for skill_dir in dirs {
        let file = skill_dir.join(SKILL_FILE);
        if project {
            if file
                .symlink_metadata()
                .ok()
                .is_some_and(|m| m.file_type().is_symlink())
            {
                found.problems.push(format!(
                    "{}: symlinks are not allowed in project skills",
                    file.display()
                ));
                continue;
            }
            let Ok(real_dir) = dunce::canonicalize(&skill_dir) else {
                continue;
            };
            if !real_dir.starts_with(&canon_dir) {
                continue;
            }
        }
        if !file.is_file() {
            continue;
        }
        match read_skill(&skill_dir, &file, project) {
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

fn read_skill(dir: &Path, file: &Path, project: bool) -> Result<Skill, String> {
    let text = read(file)?;
    let (front, _) = crate::commands::front_matter(&text);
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

        let loaded = skills.call(&json!({"name": "pdf"}), None).expect("load");
        assert_eq!(
            loaded,
            "<skill name=\"pdf\">\n# PDF\nRun scripts/fill.py.\n</skill>\n\nOther files of this skill (read them with this tool's `file`): scripts/fill.py"
        );
        assert_eq!(
            skills
                .call(&json!({"name": "pdf", "file": "scripts/fill.py"}), None)
                .expect("file"),
            "print('fill')\n"
        );
        assert!(
            skills
                .call(&json!({"name": "pdf", "file": "../../secret.txt"}), None)
                .is_err()
        );
        assert!(
            skills
                .call(&json!({"name": "nope"}), None)
                .is_err_and(|e| e.contains("pdf, release"))
        );
        assert_eq!(Skills::default().tool_def(), None);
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
        let loaded = skills.call(&json!({"name": "ok"}), None).expect("load");
        assert!(
            !loaded.contains("id_rsa"),
            "symlinked dir must not be listed: {loaded}"
        );
    }
}
