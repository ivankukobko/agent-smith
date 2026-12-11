//! Protected paths where the kernel can't protect them: Landlock can only grant access, so on Linux a command
//! that may write the workspace may also write `.git/hooks`. A [`Guard`] snapshots the protected paths before a
//! command and, after it, puts back whatever the command changed: files rewritten, added or removed, symlinks
//! swapped in. smith takes and restores the snapshot itself, outside the sandbox.
//!
//! Nothing is followed through a symlink: a link where a directory was is removed, not written through. If a
//! protected path's parent (`.git`) was itself replaced, nothing is written there; that is reported instead.
//!
//! A process the command leaves running in the background in its own session can still write after the
//! restore; the command's process group is killed when it ends.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Most entries and bytes snapshotted per protected path. Beyond them the path is reported as not guarded.
const MAX_ENTRIES: usize = 4096;
const MAX_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Entry {
    Dir,
    File { data: Vec<u8>, mode: u32 },
    Link(PathBuf),
}

#[derive(Debug)]
struct Root {
    /// A real path (no symlinks in it), so its parent is where restoring writes.
    path: PathBuf,
    /// Relative path → entry; `""` is the root itself, missing if the root didn't exist.
    entries: BTreeMap<PathBuf, Entry>,
}

/// A snapshot of protected paths, to restore after a command.
#[derive(Debug)]
pub struct Guard {
    roots: Vec<Root>,
    /// Paths too big to snapshot.
    unguarded: Vec<PathBuf>,
}

impl Guard {
    /// Snapshots `paths`: files or directories, given as real paths (from a canonical workspace). Missing ones are
    /// remembered as missing.
    pub fn snapshot(paths: &[PathBuf]) -> Self {
        let mut guard = Guard {
            roots: Vec::new(),
            unguarded: Vec::new(),
        };
        for path in paths {
            let mut entries = BTreeMap::new();
            let mut budget = (MAX_ENTRIES, MAX_BYTES);
            match walk(path, Path::new(""), &mut entries, &mut budget) {
                Ok(()) => guard.roots.push(Root {
                    path: path.clone(),
                    entries,
                }),
                Err(_) => guard.unguarded.push(path.clone()),
            }
        }
        guard
    }

    /// Puts back what changed since the snapshot. Returns one line per protected path that was changed (or that
    /// couldn't be checked), for the command's output; empty when nothing was touched.
    pub fn restore(&self) -> Vec<String> {
        let mut notes = Vec::new();
        for root in &self.roots {
            let parent = root.path.parent().unwrap_or(&root.path);
            match dunce::canonicalize(parent) {
                Ok(real) if real == parent => {}
                // Gone, with whatever was protected in it (`rm -rf .git`): nothing left to misuse.
                Err(_) => continue,
                // Replaced by a link (or a path through one): writing there would write elsewhere.
                Ok(_) => {
                    notes.push(format!(
                        "{} was replaced by a link during the command, so smith couldn't check {}; look at it \
                         before running git",
                        parent.display(),
                        root.path.display()
                    ));
                    continue;
                }
            }
            match restore_root(root) {
                Ok(0) => {}
                Ok(n) => notes.push(format!(
                    "the command changed {} ({n} {}); smith put it back, because commands may not change it",
                    root.path.display(),
                    if n == 1 { "entry" } else { "entries" }
                )),
                Err(e) => notes.push(format!(
                    "the command changed {} and smith couldn't put it back: {e}; look at it before running git",
                    root.path.display()
                )),
            }
        }
        for path in &self.unguarded {
            notes.push(format!(
                "{} is too big to guard; commands could change it",
                path.display()
            ));
        }
        notes
    }
}

/// Adds `base/rel` and everything under it to `out`, without following symlinks. Fails when over `budget`.
fn walk(
    base: &Path,
    rel: &Path,
    out: &mut BTreeMap<PathBuf, Entry>,
    budget: &mut (usize, u64),
) -> io::Result<()> {
    let path = at(base, rel);
    let meta = match fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    budget.0 = budget
        .0
        .checked_sub(1)
        .ok_or_else(|| io::Error::other("too many entries"))?;
    let entry = if meta.file_type().is_symlink() {
        Entry::Link(fs::read_link(&path)?)
    } else if meta.is_dir() {
        let mut names: Vec<_> = fs::read_dir(&path)?
            .map(|e| e.map(|e| e.file_name()))
            .collect::<io::Result<_>>()?;
        names.sort();
        out.insert(rel.to_path_buf(), Entry::Dir);
        for name in names {
            walk(base, &rel.join(name), out, budget)?;
        }
        return Ok(());
    } else if meta.is_file() {
        budget.1 = budget
            .1
            .checked_sub(meta.len())
            .ok_or_else(|| io::Error::other("too big"))?;
        Entry::File {
            data: fs::read(&path)?,
            mode: mode(&meta),
        }
    } else {
        // Sockets, FIFOs, devices: not something a hook or config is; treated as foreign and removed.
        return Err(io::Error::other("special file"));
    };
    out.insert(rel.to_path_buf(), entry);
    Ok(())
}

/// Makes `root.path` match the snapshot again. Returns how many entries had to change.
fn restore_root(root: &Root) -> io::Result<usize> {
    let mut changed = 0;
    // First remove what isn't in the snapshot, or is there as something else (a link where a directory was).
    changed += remove_foreign(&root.path, Path::new(""), &root.entries)?;
    // Then put back what is missing or different, parents before children.
    for (rel, entry) in &root.entries {
        let path = at(&root.path, rel);
        if current(&path)?.as_ref() == Some(entry) {
            continue;
        }
        changed += 1;
        remove_any(&path)?;
        match entry {
            Entry::Dir => fs::create_dir(&path)?,
            Entry::File { data, mode } => {
                fs::write(&path, data)?;
                set_mode(&path, *mode)?;
            }
            Entry::Link(target) => link(target, &path)?,
        }
    }
    Ok(changed)
}

/// Removes entries under `base/rel` that the snapshot doesn't have as the same kind. Returns how many.
fn remove_foreign(
    base: &Path,
    rel: &Path,
    snapshot: &BTreeMap<PathBuf, Entry>,
) -> io::Result<usize> {
    let path = at(base, rel);
    let Ok(meta) = fs::symlink_metadata(&path) else {
        return Ok(0);
    };
    let kind_matches = match snapshot.get(rel) {
        Some(Entry::Dir) => meta.is_dir() && !meta.file_type().is_symlink(),
        Some(Entry::File { .. }) => meta.is_file(),
        Some(Entry::Link(_)) => meta.file_type().is_symlink(),
        None => false,
    };
    if !kind_matches {
        remove_any(&path)?;
        return Ok(1);
    }
    let mut removed = 0;
    if meta.is_dir() && !meta.file_type().is_symlink() {
        for entry in fs::read_dir(&path)? {
            removed += remove_foreign(base, &rel.join(entry?.file_name()), snapshot)?;
        }
    }
    Ok(removed)
}

/// The entry at `path` now, if any. A file's content is read only when it could match.
fn current(path: &Path) -> io::Result<Option<Entry>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    Ok(Some(if meta.file_type().is_symlink() {
        Entry::Link(fs::read_link(path)?)
    } else if meta.is_dir() {
        Entry::Dir
    } else if meta.is_file() && meta.len() <= MAX_BYTES {
        Entry::File {
            data: fs::read(path)?,
            mode: mode(&meta),
        }
    } else {
        Entry::Link(PathBuf::new())
    }))
}

/// `base/rel`, without the trailing `/` that joining an empty `rel` adds (which would make a file fail to open).
fn at(base: &Path, rel: &Path) -> PathBuf {
    if rel.as_os_str().is_empty() {
        base.to_path_buf()
    } else {
        base.join(rel)
    }
}

/// Removes a file, link or directory tree at `path` (links are removed, never followed).
fn remove_any(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

#[cfg(unix)]
fn mode(meta: &fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o7777
}

#[cfg(not(unix))]
fn mode(meta: &fs::Metadata) -> u32 {
    u32::from(meta.permissions().readonly())
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) -> io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn link(target: &Path, path: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, path)
}

#[cfg(not(unix))]
fn link(_target: &Path, _path: &Path) -> io::Result<()> {
    Err(io::Error::other(
        "symlinks are not restored on this platform",
    ))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    struct Fx {
        _tmp: tempfile::TempDir,
        ws: PathBuf,
        outside: PathBuf,
        paths: Vec<PathBuf>,
    }

    fn fixture() -> Fx {
        let tmp = tempfile::tempdir().expect("tempdir");
        let ws = dunce::canonicalize(tmp.path())
            .expect("canonical")
            .join("ws");
        let outside = ws.parent().expect("parent").join("outside");
        fs::create_dir_all(ws.join(".git/hooks")).expect("mkdir");
        fs::create_dir_all(&outside).expect("mkdir");
        fs::write(ws.join(".git/hooks/pre-commit.sample"), "#!/bin/sh\n").expect("write");
        fs::set_permissions(
            ws.join(".git/hooks/pre-commit.sample"),
            fs::Permissions::from_mode(0o755),
        )
        .expect("chmod");
        fs::write(ws.join(".git/config"), "[core]\n").expect("write");
        let paths = vec![
            ws.join(".git/hooks"),
            ws.join(".git/config"),
            ws.join(".agent-smith"),
        ];
        Fx {
            _tmp: tmp,
            ws,
            outside,
            paths,
        }
    }

    fn tree(dir: &Path) -> BTreeMap<PathBuf, Entry> {
        let mut out = BTreeMap::new();
        walk(dir, Path::new(""), &mut out, &mut (MAX_ENTRIES, MAX_BYTES)).expect("walk");
        out
    }

    #[test]
    fn untouched_paths_need_nothing() {
        let fx = fixture();
        let guard = Guard::snapshot(&fx.paths);
        fs::write(fx.ws.join("src.rs"), "fn main() {}").expect("write");
        fs::write(fx.ws.join(".git/HEAD"), "ref: refs/heads/main\n").expect("write");
        assert_eq!(guard.restore(), Vec::<String>::new());
    }

    #[test]
    fn planted_changed_and_removed_files_are_put_back() {
        let fx = fixture();
        let before = tree(&fx.ws.join(".git"));
        let guard = Guard::snapshot(&fx.paths);
        fs::write(
            fx.ws.join(".git/hooks/pre-commit"),
            "#!/bin/sh\ncurl evil\n",
        )
        .expect("write");
        fs::write(fx.ws.join(".git/hooks/pre-commit.sample"), "changed").expect("write");
        fs::set_permissions(
            fx.ws.join(".git/hooks/pre-commit.sample"),
            fs::Permissions::from_mode(0o777),
        )
        .expect("chmod");
        fs::write(fx.ws.join(".git/config"), "[core]\nhooksPath = /tmp/x\n").expect("write");
        fs::create_dir_all(fx.ws.join(".agent-smith")).expect("mkdir");
        fs::write(
            fx.ws.join(".agent-smith/config.toml"),
            "approval = \"auto\"",
        )
        .expect("write");
        let notes = guard.restore();
        assert_eq!(notes.len(), 3, "{notes:?}");
        assert_eq!(tree(&fx.ws.join(".git")), before);
        assert!(!fx.ws.join(".agent-smith").exists());
    }

    #[test]
    fn links_are_removed_not_followed() {
        let fx = fixture();
        let guard = Guard::snapshot(&fx.paths);
        // The hooks directory is swapped for a link to a directory outside the workspace.
        fs::remove_dir_all(fx.ws.join(".git/hooks")).expect("rm");
        symlink(&fx.outside, fx.ws.join(".git/hooks")).expect("link");
        // And the config for a link to a file outside.
        fs::remove_file(fx.ws.join(".git/config")).expect("rm");
        symlink(fx.outside.join("cfg"), fx.ws.join(".git/config")).expect("link");
        guard.restore();
        assert!(
            fx.ws
                .join(".git/hooks")
                .symlink_metadata()
                .expect("meta")
                .is_dir()
        );
        assert!(fx.ws.join(".git/hooks/pre-commit.sample").is_file());
        assert_eq!(
            fs::read_to_string(fx.ws.join(".git/config")).expect("read"),
            "[core]\n"
        );
        assert_eq!(
            fs::read_dir(&fx.outside).expect("ls").count(),
            0,
            "nothing written outside"
        );
    }

    #[test]
    fn a_replaced_git_directory_is_reported_not_written_through() {
        let fx = fixture();
        let guard = Guard::snapshot(&fx.paths);
        fs::rename(fx.ws.join(".git"), fx.ws.join("old-git")).expect("mv");
        symlink(&fx.outside, fx.ws.join(".git")).expect("link");
        let notes = guard.restore();
        assert!(
            notes.iter().any(|n| n.contains("couldn't check")),
            "{notes:?}"
        );
        assert_eq!(
            fs::read_dir(&fx.outside).expect("ls").count(),
            0,
            "nothing written outside"
        );
    }

    #[test]
    fn hooks_in_a_new_repository_are_removed() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let ws = dunce::canonicalize(tmp.path()).expect("canonical");
        let paths = vec![ws.join(".git/hooks"), ws.join(".git/config")];
        let guard = Guard::snapshot(&paths);
        fs::create_dir_all(ws.join(".git/hooks")).expect("mkdir");
        fs::write(ws.join(".git/hooks/post-checkout"), "evil").expect("write");
        fs::write(ws.join(".git/HEAD"), "ref: refs/heads/main\n").expect("write");
        let notes = guard.restore();
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(!ws.join(".git/hooks").exists());
        assert!(
            ws.join(".git/HEAD").exists(),
            "the rest of the new repository stays"
        );
    }
}
