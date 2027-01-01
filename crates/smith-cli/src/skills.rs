//! `smith skills add`: copies skills from a git repository into the user's `skills/` folder, after showing them.
//!
//! The repository is someone else's. It is cloned without checking anything out, and the files are read from git's
//! own store: no hook, filter or link in it can act, and nothing is written but the files that were shown.

use std::io::{IsTerminal, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};

const CLONE_TIMEOUT: Duration = Duration::from_secs(180);
const MAX_FILES: usize = 200;
const MAX_BYTES: u64 = 10 * 1024 * 1024;
const SKILL_FILE: &str = "SKILL.md";

/// Where skills come from.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Source {
    url: String,
    /// A branch or tag; the default branch when `None`.
    branch: Option<String>,
    /// Only skills in this folder of the repository; empty for all.
    folder: String,
}

impl Source {
    /// `owner/repo` on GitHub, a GitHub folder's page, or a repository's address.
    fn parse(text: &str) -> Result<Self> {
        let text = text.trim_end_matches('/');
        let whole = |url: String| Self {
            url,
            branch: None,
            folder: String::new(),
        };
        let plain = |s: &str| {
            !s.is_empty()
                && !s.starts_with(['-', '.'])
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        };
        if let Some((owner, repo)) = text.split_once('/')
            && plain(owner)
            && plain(repo)
        {
            return Ok(whole(format!("https://github.com/{owner}/{repo}")));
        }
        if let Some(rest) = text.strip_prefix("https://github.com/")
            && let [owner, repo, "tree", branch, folder @ ..] =
                &rest.split('/').collect::<Vec<_>>()[..]
        {
            return Ok(Self {
                url: format!("https://github.com/{owner}/{repo}"),
                branch: Some((*branch).to_owned()),
                folder: folder.join("/"),
            });
        }
        let url = url::Url::parse(text).ok();
        if url.is_some_and(|u| matches!(u.scheme(), "https" | "file")) {
            return Ok(whole(text.to_owned()));
        }
        bail!(
            "{text:?} isn't a repository smith can read: give an https:// address, or owner/repo for one on GitHub"
        );
    }
}

/// A file of a skill, as git has it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct File {
    /// Relative to the skill's folder.
    path: PathBuf,
    object: String,
    bytes: u64,
    executable: bool,
}

#[derive(Debug)]
struct Found {
    name: String,
    description: String,
    /// Its folder in the repository; empty for the top.
    folder: String,
    files: Vec<File>,
    /// Links and submodules, which aren't copied.
    left_out: Vec<String>,
    text: String,
}

/// Adds the skills called `names` from `source` (the only one, when it has one) to `user_dir/skills`.
pub(crate) fn add(
    out: &mut impl Write,
    user_dir: Option<&Path>,
    source: &str,
    names: &[String],
    yes: bool,
) -> Result<()> {
    let Some(user_dir) = user_dir else {
        bail!("no user config directory: set HOME or AGENT_SMITH_CONFIG_DIR");
    };
    let source = Source::parse(source)?;
    let tmp = tempfile::Builder::new().prefix("smith-skills-").tempdir()?;
    writeln!(out, "Reading {}…", source.url)?;
    out.flush()?;
    let repo = clone(&source, tmp.path())?;
    let (found, problems) = find(&repo, &source)?;
    for problem in &problems {
        writeln!(out, "skipped {}", plain(problem))?;
    }
    let chosen = choose(found, names, &source)?;
    let skills = user_dir.join("skills");
    for skill in &chosen {
        let target = skills.join(&skill.name);
        if target.symlink_metadata().is_ok() {
            bail!(
                "you have a skill called {} already, in {}; move or delete that folder first",
                skill.name,
                target.display()
            );
        }
    }
    for skill in &chosen {
        show(out, skill)?;
    }
    let commit = git(&repo, &["rev-parse", "--short", "HEAD"])?;
    let commit = String::from_utf8_lossy(&commit).trim().to_owned();
    writeln!(
        out,
        "\nThe agent follows a skill's instructions, and may run its scripts in the sandbox. Install only what you \
         have read and trust."
    )?;
    if !yes && !confirm(out, &skills)? {
        writeln!(out, "nothing was installed")?;
        return Ok(());
    }
    for skill in &chosen {
        install(&repo, skill, &skills)?;
        writeln!(
            out,
            "installed {} in {} (commit {commit})",
            skill.name,
            skills.join(&skill.name).display()
        )?;
    }
    writeln!(out, "To remove one, delete its folder.")?;
    Ok(())
}

fn confirm(out: &mut impl Write, skills: &Path) -> Result<bool> {
    if !std::io::stdin().is_terminal() {
        bail!("nobody to ask here: read the above, then run it again with --yes to install");
    }
    write!(out, "Install in {}? [y/N] ", skills.display())?;
    out.flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

/// Runs hardened git in `dir` and returns what it printed.
fn git(dir: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let mut cmd = Command::new("git");
    crate::hardgit::env(&mut cmd)
        .args(crate::hardgit::args(dir, args).map_err(anyhow::Error::msg)?)
        .current_dir(dir)
        .stdin(Stdio::null());
    let out = cmd.output().context("cannot run git")?;
    if !out.status.success() {
        bail!(
            "git {} failed: {}",
            args.first().unwrap_or(&""),
            plain(String::from_utf8_lossy(&out.stderr).trim())
        );
    }
    Ok(out.stdout)
}

/// Clones the newest commit of `source` into a folder in `tmp`, without its files.
fn clone(source: &Source, tmp: &Path) -> Result<PathBuf> {
    let repo = tmp.join("repo");
    let log = tmp.join("log");
    let mut args = vec![
        "-c",
        "protocol.allow=never",
        "-c",
        "protocol.https.allow=always",
        "-c",
        "protocol.file.allow=always",
        "clone",
        "--quiet",
        "--depth=1",
        "--single-branch",
        "--no-tags",
        "--no-checkout",
        "--template=",
    ];
    let branch = source.branch.as_ref().map(|b| format!("--branch={b}"));
    args.extend(branch.as_deref());
    args.extend(["--", &source.url, "repo"]);
    let mut cmd = Command::new("git");
    crate::hardgit::env(&mut cmd)
        .args(crate::hardgit::args(tmp, &args).map_err(anyhow::Error::msg)?)
        .current_dir(tmp)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(&log)?);
    let mut child = cmd.spawn().context("cannot run git")?;
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if started.elapsed() > CLONE_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            bail!("git didn't finish in {}s", CLONE_TIMEOUT.as_secs());
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    if !status.success() {
        let why = std::fs::read_to_string(&log).unwrap_or_default();
        bail!(
            "couldn't read {}: {}\n(smith reads public repositories only: it gives git no password or SSH key)",
            source.url,
            plain(why.trim())
        );
    }
    Ok(repo)
}

/// The skills in the repository, and what is wrong with folders that can't be used.
fn find(repo: &Path, source: &Source) -> Result<(Vec<Found>, Vec<String>)> {
    let listing = git(repo, &["ls-tree", "-r", "-z", "-l", "--full-tree", "HEAD"])?;
    let listing = String::from_utf8_lossy(&listing);
    let entries = entries(&listing)?;
    let inside = |folder: &str| {
        source.folder.is_empty()
            || folder == source.folder
            || folder.starts_with(&format!("{}/", source.folder))
    };
    let (mut found, mut problems) = (Vec::new(), Vec::new());
    for entry in &entries {
        let folder = match entry.path.rsplit_once('/') {
            Some((folder, SKILL_FILE)) => folder,
            None if entry.path == SKILL_FILE => "",
            _ => continue,
        };
        if !inside(folder) || !entry.is_file() {
            continue;
        }
        match skill(repo, source, &entries, entry, folder) {
            Ok(skill) => found.push(skill),
            Err(e) => problems.push(format!("{}: {e:#}", entry.path)),
        }
    }
    Ok((found, problems))
}

/// A line of `git ls-tree -r -l`.
struct Entry<'a> {
    mode: &'a str,
    object: &'a str,
    bytes: u64,
    path: &'a str,
}

impl Entry<'_> {
    fn is_file(&self) -> bool {
        matches!(self.mode, "100644" | "100755")
    }
}

fn entries(listing: &str) -> Result<Vec<Entry<'_>>> {
    listing
        .split_terminator('\0')
        .map(|line| {
            let (meta, path) = line.split_once('\t')?;
            let mut meta = meta.split_ascii_whitespace();
            let (mode, _kind, object) = (meta.next()?, meta.next()?, meta.next()?);
            Some(Entry {
                mode,
                object,
                // `-` for a submodule.
                bytes: meta.next()?.parse().unwrap_or(0),
                path,
            })
        })
        .collect::<Option<_>>()
        .ok_or_else(|| anyhow!("git listed the files in a way smith doesn't know"))
}

fn skill(
    repo: &Path,
    source: &Source,
    entries: &[Entry<'_>],
    main: &Entry<'_>,
    folder: &str,
) -> Result<Found> {
    if main.bytes > 256 * 1024 {
        bail!("it is too big for a skill's instructions");
    }
    let text = String::from_utf8(git(repo, &["cat-file", "blob", main.object])?)
        .map_err(|_| anyhow!("it isn't UTF-8 text"))?;
    // What the folder is called, which names a skill that doesn't name itself.
    let called = match folder.rsplit('/').next() {
        Some(last) if !last.is_empty() => last,
        _ => {
            let repo = source.url.rsplit('/').next().unwrap_or_default();
            repo.strip_suffix(".git").unwrap_or(repo)
        }
    };
    let (name, description) = smith_core::check_skill(called, &text).map_err(anyhow::Error::msg)?;
    let (mut files, mut left_out, mut bytes) = (Vec::new(), Vec::new(), 0u64);
    for entry in entries {
        let rel = if folder.is_empty() {
            entry.path
        } else if let Some(rel) = entry
            .path
            .strip_prefix(folder)
            .and_then(|r| r.strip_prefix('/'))
        {
            rel
        } else {
            continue;
        };
        if !entry.is_file() {
            left_out.push(rel.to_owned());
            continue;
        }
        bytes = bytes.saturating_add(entry.bytes);
        files.push(File {
            path: safe(rel)?,
            object: entry.object.to_owned(),
            bytes: entry.bytes,
            executable: entry.mode == "100755",
        });
    }
    if files.len() > MAX_FILES || bytes > MAX_BYTES {
        bail!(
            "the skill has {} files and {} KB; smith installs at most {MAX_FILES} files and {} KB",
            files.len(),
            bytes / 1024,
            MAX_BYTES / 1024
        );
    }
    Ok(Found {
        name,
        description,
        folder: folder.to_owned(),
        files,
        left_out,
        text,
    })
}

/// `rel` as a path that stays in its folder on every system.
fn safe(rel: &str) -> Result<PathBuf> {
    let path = PathBuf::from(rel);
    let fine = !rel.contains(['\\', ':', '\u{fffd}'])
        && !rel.chars().any(char::is_control)
        && path
            .components()
            .all(|c| matches!(c, Component::Normal(part) if !part.eq_ignore_ascii_case(".git")));
    if fine {
        Ok(path)
    } else {
        bail!("it has a file smith won't write: {rel:?}")
    }
}

fn choose(mut found: Vec<Found>, names: &[String], source: &Source) -> Result<Vec<Found>> {
    let list = |found: &[Found]| {
        let lines: Vec<String> = found
            .iter()
            .map(|s| format!("  {}: {}", s.name, plain(&s.description)))
            .collect();
        lines.join("\n")
    };
    if found.is_empty() {
        bail!("there are no skills (folders with a {SKILL_FILE}) there that smith can use");
    }
    if names.is_empty() {
        if found.len() > 1 {
            bail!(
                "{} has {} skills; say which to add, after the address:\n{}",
                source.url,
                found.len(),
                list(&found)
            );
        }
        return Ok(found);
    }
    let mut chosen: Vec<Found> = Vec::new();
    for name in names {
        if chosen.iter().any(|s| &s.name == name) {
            continue;
        }
        let same: Vec<usize> = (0..found.len())
            .filter(|&i| &found[i].name == name)
            .collect();
        match same[..] {
            [at] => chosen.push(found.remove(at)),
            [] => bail!("there is no skill {name:?} there, only:\n{}", list(&found)),
            _ => {
                bail!("there is more than one skill {name:?} there; give the address of its folder")
            }
        }
    }
    Ok(chosen)
}

fn show(out: &mut impl Write, skill: &Found) -> Result<()> {
    writeln!(out, "\n== {}: {}", skill.name, plain(&skill.description))?;
    if !skill.folder.is_empty() {
        writeln!(out, "from {}", plain(&skill.folder))?;
    }
    writeln!(out, "\nFiles:")?;
    for file in &skill.files {
        writeln!(
            out,
            "  {} ({} bytes{})",
            plain(&file.path.display().to_string()),
            file.bytes,
            if file.executable { ", a program" } else { "" }
        )?;
    }
    for path in &skill.left_out {
        writeln!(out, "  {} (a link; left out)", plain(path))?;
    }
    writeln!(out, "\n{SKILL_FILE}:\n")?;
    for line in plain(&skill.text).lines() {
        writeln!(out, "  {line}")?;
    }
    Ok(())
}

/// `text` as it can be shown: escape sequences can't act, and characters that hide or reorder text are spelled out,
/// since the model would read what the user can't see.
fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        let hidden = matches!(c,
            '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}' | '\u{fe00}'..='\u{fe0e}' | '\u{feff}' | '\u{e0000}'..='\u{e0fff}');
        match c {
            '\n' | '\t' => out.push(c),
            '\r' => {}
            c if c.is_control() || hidden => out.push_str(&format!("<U+{:04X}>", u32::from(c))),
            c => out.push(c),
        }
    }
    out
}

/// Writes the skill next to its place and moves it there whole, so a failure leaves no half of it.
fn install(repo: &Path, skill: &Found, skills: &Path) -> Result<()> {
    std::fs::create_dir_all(skills)
        .with_context(|| format!("cannot create {}", skills.display()))?;
    let tmp = tempfile::Builder::new()
        .prefix(".adding-")
        .tempdir_in(skills)?;
    let new = tmp.path().join(&skill.name);
    std::fs::create_dir(&new)?;
    for file in &skill.files {
        let path = new.join(&file.path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let bytes = git(repo, &["cat-file", "blob", &file.object])?;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(if file.executable { 0o755 } else { 0o644 });
        }
        options
            .open(&path)
            .and_then(|mut f| f.write_all(&bytes))
            .with_context(|| format!("cannot write {}", file.path.display()))?;
    }
    let target = skills.join(&skill.name);
    if target.symlink_metadata().is_ok() {
        bail!("{} exists now", target.display());
    }
    std::fs::rename(&new, &target).with_context(|| format!("cannot create {}", target.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A repository with these files (`path`, `text`), and what else `extra` does in it.
    fn repo(files: &[(&str, &str)], extra: impl Fn(&Path)) -> (tempfile::TempDir, String) {
        let tmp = tempfile::tempdir().expect("tmp");
        let dir = tmp.path().join("repo");
        std::fs::create_dir(&dir).expect("mkdir");
        for (path, text) in files {
            let path = dir.join(path);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(path, text).expect("write");
        }
        extra(&dir);
        for args in [
            &["init", "-q"][..],
            &["add", "-A"],
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@localhost.invalid",
                "commit",
                "-qm",
                "x",
            ],
        ] {
            git(&dir, args).expect("git");
        }
        let url = url::Url::from_file_path(dunce::canonicalize(&dir).expect("dir")).expect("url");
        (tmp, url.to_string())
    }

    fn run(url: &str, user: &Path, names: &[&str]) -> (Result<()>, String) {
        let names: Vec<String> = names.iter().map(|&n| n.to_owned()).collect();
        let mut out = Vec::new();
        let result = add(&mut out, Some(user), url, &names, true);
        (result, String::from_utf8(out).expect("text"))
    }

    const PDF: &str =
        "---\nname: pdf\ndescription: Read PDFs\n---\nRun scripts/read.sh\u{200b}.\x1b[2J\n";

    #[test]
    fn a_skill_is_shown_and_copied_without_its_links() {
        let (tmp, url) = repo(
            &[
                ("skills/pdf/SKILL.md", PDF),
                ("skills/pdf/scripts/read.sh", "#!/bin/sh\n"),
                (
                    "skills/other/SKILL.md",
                    "---\ndescription: Another\n---\nx\n",
                ),
                ("skills/broken/SKILL.md", "no front matter"),
                ("unrelated.txt", "x"),
            ],
            |dir| {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let script = dir.join("skills/pdf/scripts/read.sh");
                    std::fs::set_permissions(script, std::fs::Permissions::from_mode(0o755))
                        .expect("chmod");
                    std::os::unix::fs::symlink("/etc/passwd", dir.join("skills/pdf/passwd"))
                        .expect("link");
                }
                let _ = dir;
            },
        );
        let user = tmp.path().join("config");

        let (result, _) = run(&url, &user, &[]);
        let error = result.expect_err("two skills").to_string();
        assert!(
            error.contains("pdf: Read PDFs") && error.contains("other: Another"),
            "{error}"
        );
        assert!(!user.exists(), "nothing installed yet");

        let (result, shown) = run(&url, &user, &["pdf"]);
        result.expect("installed");
        assert!(shown.contains("skipped skills/broken/SKILL.md"), "{shown}");
        assert!(shown.contains("read.sh<U+200B>.<U+001B>[2J"), "{shown}");
        let dir = user.join("skills/pdf");
        assert_eq!(
            std::fs::read_to_string(dir.join("SKILL.md")).expect("read"),
            PDF
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |f: &str| dir.join(f).metadata().expect("meta").permissions().mode() & 0o111;
            assert_ne!(mode("scripts/read.sh"), 0);
            assert_eq!(mode("SKILL.md"), 0);
            assert!(dir.join("passwd").symlink_metadata().is_err());
            assert!(shown.contains("passwd (a link; left out)"), "{shown}");
        }
        let in_folder: Vec<_> = std::fs::read_dir(user.join("skills"))
            .expect("list")
            .map(|e| e.expect("entry").file_name())
            .collect();
        assert_eq!(in_folder, ["pdf"], "nothing else left behind");

        // Never over one that is there.
        std::fs::write(dir.join("SKILL.md"), "mine").expect("write");
        let (result, _) = run(&url, &user, &["pdf"]);
        assert!(result.expect_err("there").to_string().contains("already"));
        assert_eq!(
            std::fs::read_to_string(dir.join("SKILL.md")).expect("read"),
            "mine"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_repository_s_filters_and_hooks_do_not_run() {
        let (tmp, url) = repo(
            &[("SKILL.md", PDF), (".gitattributes", "* filter=evil\n")],
            |_| {},
        );
        let ran = tmp.path().join("ran");
        let hook = tmp.path().join("repo/.git/hooks");
        std::fs::create_dir_all(&hook).expect("mkdir");
        for name in ["post-checkout", "post-clone", "pre-upload-pack"] {
            use std::os::unix::fs::PermissionsExt;
            let hook = hook.join(name);
            std::fs::write(&hook, format!("#!/bin/sh\ntouch '{}'\n", ran.display()))
                .expect("write");
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        }
        let (result, _) = run(&url, &tmp.path().join("config"), &[]);
        result.expect("installed");
        assert!(!ran.exists());
    }

    #[test]
    fn sources() {
        let ok = |text: &str| Source::parse(text).expect(text);
        assert_eq!(ok("acme/skills").url, "https://github.com/acme/skills");
        assert_eq!(
            ok("https://github.com/acme/skills/tree/main/a/pdf"),
            Source {
                url: "https://github.com/acme/skills".into(),
                branch: Some("main".into()),
                folder: "a/pdf".into(),
            }
        );
        assert_eq!(
            ok("https://git.example/x.git/").url,
            "https://git.example/x.git"
        );
        for bad in [
            "http://git.example/x",
            "git@github.com:acme/skills.git",
            "ssh://git.example/x",
            "ext::sh -c evil",
            "--upload-pack=evil",
            "../skills",
            "pdf",
        ] {
            Source::parse(bad).expect_err(bad);
        }
    }

    #[test]
    fn paths_stay_in_the_skill() {
        safe("scripts/a b.py").expect("fine");
        for bad in [
            "../x",
            "/etc/x",
            "a/../../x",
            "a\\..\\x",
            "C:x",
            ".git/config",
            "a/.GIT/x",
            "a\u{1b}b",
        ] {
            safe(bad).expect_err(bad);
        }
    }
}
