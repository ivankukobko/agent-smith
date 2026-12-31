//! Protected paths where the kernel can't protect them: Landlock can only grant access, so on Linux a command
//! that may write the workspace may also write `.git/hooks`. A [`Guard`] snapshots the protected paths before a
//! command and, after it, puts back whatever the command changed: files rewritten, added or removed, symlinks
//! swapped in. smith takes and restores the snapshot itself, outside the sandbox.
//!
//! A process the command leaves running in the background can swap any of these paths for a symlink at any
//! moment, also while smith reads or writes them, so nothing here goes by a path name twice. Every directory is
//! opened from `/` one component at a time with `O_NOFOLLOW`, and everything below is done relative to those
//! open directories: files are opened `O_NOFOLLOW | O_NONBLOCK` and checked with `fstat` (no symlinks, FIFOs or
//! devices), created `O_CREAT | O_EXCL | O_NOFOLLOW`, and removed with `unlinkat`, which never follows a link. A
//! swap then makes an operation fail, which is reported, instead of reaching a file outside. If a protected
//! path's parent (`.git`) was itself replaced, nothing is written there; that is reported instead.
//!
//! A background process can still write after the restore; the command's process group is killed when it ends.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Most entries and bytes snapshotted per protected path. Beyond them the path is reported as not guarded.
const MAX_ENTRIES: usize = 4096;
const MAX_BYTES: u64 = 16 * 1024 * 1024;

// Outside Unix the guard is never used (there is no sandbox), so nothing builds an entry there.
#[cfg_attr(not(unix), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
enum Entry {
    Dir,
    File { data: Vec<u8>, mode: u32 },
    Link(PathBuf),
}

#[derive(Debug)]
struct Root {
    /// A real path (no symlinks in it): its parent is opened component by component, never through a link.
    path: PathBuf,
    /// Relative path → entry; `""` is the root itself, missing if the root didn't exist.
    entries: BTreeMap<PathBuf, Entry>,
}

/// A snapshot of protected paths, to restore after a command.
#[derive(Debug)]
pub struct Guard {
    roots: Vec<Root>,
    /// Paths that couldn't be snapshotted (too big, or not readable safely).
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
            let walked = match fsat::parent_and_name(path) {
                Ok(Some((dir, name))) => {
                    fsat::walk(&dir, &name, Path::new(""), &mut entries, &mut budget)
                }
                // No parent (`.git` missing): the root is missing too.
                Ok(None) => Ok(()),
                Err(e) => Err(e),
            };
            match walked {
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
            let (dir, name) = match fsat::parent_and_name(&root.path) {
                Ok(Some(found)) => found,
                // Gone, with whatever was protected in it (`rm -rf .git`): nothing left to misuse.
                Ok(None) => continue,
                // Replaced by a link (or a path through one): writing there would write elsewhere.
                Err(_) => {
                    notes.push(format!(
                        "{} was replaced by a link during the command, so smith couldn't check {}; look at it \
                         before you run git or open this folder in another program",
                        root.path.parent().unwrap_or(&root.path).display(),
                        root.path.display()
                    ));
                    continue;
                }
            };
            match fsat::restore(&dir, &name, Path::new(""), &root.entries) {
                Ok(0) => {}
                Ok(n) => notes.push(format!(
                    "the command changed {} ({n} {}); smith put it back, because commands may not change it",
                    root.path.display(),
                    if n == 1 { "entry" } else { "entries" }
                )),
                Err(e) => notes.push(format!(
                    "the command changed {} and smith couldn't put it back: {e}; look at it before you run git or \
                     open this folder in another program",
                    root.path.display()
                )),
            }
        }
        for path in &self.unguarded {
            notes.push(format!(
                "{} is too big to guard, or changed while smith looked at it; commands could change it",
                path.display()
            ));
        }
        notes
    }
}

/// The snapshot's entries directly under `rel`, by name.
#[cfg(unix)]
fn children<'a>(
    snapshot: &'a BTreeMap<PathBuf, Entry>,
    rel: &Path,
) -> impl Iterator<Item = (&'a std::ffi::OsStr, &'a Entry)> {
    snapshot.iter().filter_map(move |(path, entry)| {
        (path.parent() == Some(rel) && !path.as_os_str().is_empty())
            .then(|| path.file_name().map(|name| (name, entry)))
            .flatten()
    })
}

/// File-descriptor-relative operations (Unix): nothing here resolves a symlink.
#[cfg(unix)]
mod fsat {
    use super::{Entry, MAX_BYTES, children};
    use rustix::fs::{AtFlags, CWD, Dir, FileType, Mode, OFlags, RawMode};
    use std::collections::BTreeMap;
    use std::ffi::{OsStr, OsString};
    use std::io::{self, Read, Write};
    use std::os::fd::OwnedFd;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::path::{Component, Path, PathBuf};

    fn errno(e: rustix::io::Errno) -> io::Error {
        io::Error::from_raw_os_error(e.raw_os_error())
    }

    fn not_found(e: &io::Error) -> bool {
        e.kind() == io::ErrorKind::NotFound
    }

    /// `st_mode` is 16 bits on macOS and 32 on Linux.
    #[allow(clippy::unnecessary_cast)]
    fn mode(raw: u32) -> Mode {
        Mode::from_raw_mode((raw & 0o7777) as RawMode)
    }

    /// Opens the directory `name` in `dir`, refusing a symlink.
    fn open_dir(dir: &OwnedFd, name: &OsStr) -> io::Result<OwnedFd> {
        rustix::fs::openat(
            dir,
            name,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(errno)
    }

    /// `path`'s parent directory, opened from `/` one component at a time without following symlinks, and
    /// `path`'s last component. `None` when the parent doesn't exist; an error when a component is a symlink
    /// or not a directory.
    pub(super) fn parent_and_name(path: &Path) -> io::Result<Option<(OwnedFd, OsString)>> {
        let name = path
            .file_name()
            .ok_or_else(|| io::Error::other("no file name"))?
            .to_owned();
        let parent = path.parent().ok_or_else(|| io::Error::other("no parent"))?;
        let mut dir = rustix::fs::openat(
            CWD,
            "/",
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(errno)?;
        for component in parent.components() {
            match component {
                Component::RootDir => {}
                Component::Normal(part) => match open_dir(&dir, part) {
                    Ok(next) => dir = next,
                    Err(e) if not_found(&e) => return Ok(None),
                    Err(e) => return Err(e),
                },
                _ => return Err(io::Error::other("not a real absolute path")),
            }
        }
        Ok(Some((dir, name)))
    }

    /// What `name` in `dir` is, without following it; `None` if it doesn't exist.
    fn kind(dir: &OwnedFd, name: &OsStr) -> io::Result<Option<FileType>> {
        match rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(st) => Ok(Some(FileType::from_raw_mode(st.st_mode))),
            Err(rustix::io::Errno::NOENT) => Ok(None),
            Err(e) => Err(errno(e)),
        }
    }

    /// Reads the regular file `name` in `dir`, up to `limit` bytes: a symlink, FIFO or device is refused, and
    /// opening never blocks. Returns the contents and permission bits.
    fn read_file(dir: &OwnedFd, name: &OsStr, limit: u64) -> io::Result<(Vec<u8>, u32)> {
        let fd = rustix::fs::openat(
            dir,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(errno)?;
        let st = rustix::fs::fstat(&fd).map_err(errno)?;
        if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
            return Err(io::Error::other("not a regular file"));
        }
        let mut data = Vec::new();
        std::fs::File::from(fd)
            .take(limit.saturating_add(1))
            .read_to_end(&mut data)?;
        if data.len() as u64 > limit {
            return Err(io::Error::other("too big"));
        }
        Ok((data, perm_bits(st.st_mode)))
    }

    /// The permission bits of an `st_mode`, which is 16 bits on macOS and 32 on Linux.
    #[allow(clippy::useless_conversion)]
    fn perm_bits(st_mode: RawMode) -> u32 {
        u32::from(st_mode) & 0o7777
    }

    fn read_link(dir: &OwnedFd, name: &OsStr) -> io::Result<PathBuf> {
        let target = rustix::fs::readlinkat(dir, name, Vec::new()).map_err(errno)?;
        Ok(PathBuf::from(OsString::from_vec(target.into_bytes())))
    }

    /// The names in `dir`, sorted, without `.` and `..`.
    fn list(dir: &OwnedFd) -> io::Result<Vec<OsString>> {
        let mut names = Vec::new();
        for entry in Dir::read_from(dir).map_err(errno)? {
            let entry = entry.map_err(errno)?;
            let name = entry.file_name().to_bytes();
            if name != b"." && name != b".." {
                names.push(OsStr::from_bytes(name).to_owned());
            }
        }
        names.sort();
        Ok(names)
    }

    /// Adds `name` in `dir` (at `rel`) and everything under it to `out`. Fails when over `budget`, or when
    /// something isn't what it was a moment ago (a swap while reading).
    pub(super) fn walk(
        dir: &OwnedFd,
        name: &OsStr,
        rel: &Path,
        out: &mut BTreeMap<PathBuf, Entry>,
        budget: &mut (usize, u64),
    ) -> io::Result<()> {
        let Some(kind) = kind(dir, name)? else {
            return Ok(());
        };
        budget.0 = budget
            .0
            .checked_sub(1)
            .ok_or_else(|| io::Error::other("too many entries"))?;
        let entry = match kind {
            FileType::Symlink => Entry::Link(read_link(dir, name)?),
            FileType::Directory => {
                let child = open_dir(dir, name)?;
                out.insert(rel.to_path_buf(), Entry::Dir);
                for child_name in list(&child)? {
                    walk(&child, &child_name, &rel.join(&child_name), out, budget)?;
                }
                return Ok(());
            }
            FileType::RegularFile => {
                let (data, mode) = read_file(dir, name, budget.1)?;
                budget.1 -= data.len() as u64;
                Entry::File { data, mode }
            }
            // Sockets, FIFOs, devices: not something a hook or config is.
            _ => return Err(io::Error::other("special file")),
        };
        out.insert(rel.to_path_buf(), entry);
        Ok(())
    }

    /// What `name` in `dir` is now, comparable with the snapshot. Anything unreadable compares unequal.
    fn current(dir: &OwnedFd, name: &OsStr) -> io::Result<Option<Entry>> {
        Ok(match kind(dir, name)? {
            None => None,
            Some(FileType::Symlink) => Some(Entry::Link(read_link(dir, name)?)),
            Some(FileType::Directory) => Some(Entry::Dir),
            Some(FileType::RegularFile) => Some(match read_file(dir, name, MAX_BYTES) {
                Ok((data, mode)) => Entry::File { data, mode },
                Err(_) => Entry::Link(PathBuf::new()),
            }),
            Some(_) => Some(Entry::Link(PathBuf::new())),
        })
    }

    /// Removes `name` from `dir`: a file or link with `unlinkat`, a directory with everything in it, each level
    /// opened without following links.
    fn remove(dir: &OwnedFd, name: &OsStr) -> io::Result<()> {
        match kind(dir, name)? {
            None => Ok(()),
            Some(FileType::Directory) => {
                let child = open_dir(dir, name)?;
                for child_name in list(&child)? {
                    remove(&child, &child_name)?;
                }
                rustix::fs::unlinkat(dir, name, AtFlags::REMOVEDIR).map_err(errno)
            }
            Some(_) => rustix::fs::unlinkat(dir, name, AtFlags::empty()).map_err(errno),
        }
    }

    /// Creates the file `name` in `dir`, which must not exist (a link put there meanwhile makes this fail).
    fn create_file(dir: &OwnedFd, name: &OsStr, data: &[u8], perm: u32) -> io::Result<()> {
        let fd = rustix::fs::openat(
            dir,
            name,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            mode(0o600),
        )
        .map_err(errno)?;
        // Set after creating, so the umask doesn't change them.
        rustix::fs::fchmod(&fd, mode(perm)).map_err(errno)?;
        std::fs::File::from(fd).write_all(data)
    }

    /// Makes `name` in `dir` (at `rel`) match the snapshot again. Returns how many entries had to change.
    pub(super) fn restore(
        dir: &OwnedFd,
        name: &OsStr,
        rel: &Path,
        snapshot: &BTreeMap<PathBuf, Entry>,
    ) -> io::Result<usize> {
        let want = snapshot.get(rel);
        let have = current(dir, name)?;
        if want.is_none() {
            if have.is_none() {
                return Ok(0);
            }
            remove(dir, name)?;
            return Ok(1);
        }
        let mut changed = 0;
        if have.as_ref() != want {
            changed += 1;
            remove(dir, name)?;
            match want {
                Some(Entry::Dir) => {
                    rustix::fs::mkdirat(dir, name, mode(0o755)).map_err(errno)?;
                }
                Some(Entry::File { data, mode }) => create_file(dir, name, data, *mode)?,
                Some(Entry::Link(target)) => {
                    rustix::fs::symlinkat(target.as_path(), dir, name).map_err(errno)?;
                }
                None => {}
            }
        }
        if want == Some(&Entry::Dir) {
            // Inside: remove what the snapshot doesn't have, then put back each entry it has.
            let child = open_dir(dir, name)?;
            let wanted: BTreeMap<&OsStr, &Entry> = children(snapshot, rel).collect();
            for present in list(&child)? {
                if !wanted.contains_key(present.as_os_str()) {
                    remove(&child, &present)?;
                    changed += 1;
                }
            }
            for child_name in wanted.keys() {
                changed += restore(&child, child_name, &rel.join(child_name), snapshot)?;
            }
        }
        Ok(changed)
    }
}

/// No sandbox uses the guard outside Unix: everything is reported as unguarded.
#[cfg(not(unix))]
mod fsat {
    use super::Entry;
    use std::collections::BTreeMap;
    use std::ffi::{OsStr, OsString};
    use std::io;
    use std::path::{Path, PathBuf};

    pub(super) struct Dir;

    pub(super) fn parent_and_name(_path: &Path) -> io::Result<Option<(Dir, OsString)>> {
        Err(io::Error::other("not supported on this platform"))
    }

    pub(super) fn walk(
        _dir: &Dir,
        _name: &OsStr,
        _rel: &Path,
        _out: &mut BTreeMap<PathBuf, Entry>,
        _budget: &mut (usize, u64),
    ) -> io::Result<()> {
        Err(io::Error::other("not supported on this platform"))
    }

    pub(super) fn restore(
        _dir: &Dir,
        _name: &OsStr,
        _rel: &Path,
        _snapshot: &BTreeMap<PathBuf, Entry>,
    ) -> io::Result<usize> {
        Err(io::Error::other("not supported on this platform"))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;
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
        let (parent, name) = fsat::parent_and_name(dir).expect("open").expect("parent");
        fsat::walk(
            &parent,
            &name,
            Path::new(""),
            &mut out,
            &mut (MAX_ENTRIES, MAX_BYTES),
        )
        .expect("walk");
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

    /// Runs `swap` in a loop on another thread for about a second while `check` runs in a loop here, the way a
    /// command's background process races smith.
    /// Writes a new file at `path`, never through a link (as the swapper must, so that only smith is tested).
    fn plant(path: &Path, text: &str) {
        use std::io::Write;
        if let Ok(mut f) = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
        {
            let _ = f.write_all(text.as_bytes());
        }
    }

    fn race(swap: impl Fn() + Send + 'static, mut check: impl FnMut()) {
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stopped = stop.clone();
        let swapper = std::thread::spawn(move || {
            while !stopped.load(std::sync::atomic::Ordering::Relaxed) {
                swap();
            }
        });
        let until = std::time::Instant::now() + std::time::Duration::from_millis(1200);
        while std::time::Instant::now() < until {
            check();
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        swapper.join().expect("swapper");
    }

    #[test]
    fn a_link_swapped_in_while_reading_is_never_read_through() {
        let fx = fixture();
        let secret = fx.outside.join("id_rsa");
        fs::write(&secret, "SECRET-KEY").expect("write");
        let hook = fx.ws.join(".git/hooks/x");
        fs::write(&hook, "hook").expect("write");
        let (h, s) = (hook.clone(), secret.clone());
        race(
            move || {
                let _ = fs::remove_file(&h);
                let _ = symlink(&s, &h);
                let _ = fs::remove_file(&h);
                plant(&h, "hook");
            },
            || {
                Guard::snapshot(&fx.paths).restore();
                // The swapper only ever writes "hook"; the key in a regular file there came from smith. Read
                // without following a link, or the swapper's own link would be read through here.
                let fd = rustix::fs::open(
                    &hook,
                    rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::NOFOLLOW,
                    rustix::fs::Mode::empty(),
                );
                if let Ok(fd) = fd {
                    let mut text = String::new();
                    let _ = std::io::Read::read_to_string(&mut fs::File::from(fd), &mut text);
                    assert!(
                        !text.contains("SECRET"),
                        "the key was copied into the workspace"
                    );
                }
            },
        );
        assert_eq!(fs::read_to_string(&secret).expect("read"), "SECRET-KEY");
    }

    #[test]
    fn a_link_swapped_in_while_restoring_is_never_written_through() {
        let fx = fixture();
        let target = fx.outside.join("bashrc");
        fs::write(&target, "original").expect("write");
        let guard = Guard::snapshot(&fx.paths);
        let config = fx.ws.join(".git/config");
        let (c, t) = (config.clone(), target.clone());
        race(
            move || {
                let _ = fs::remove_file(&c);
                let _ = symlink(&t, &c);
                let _ = fs::remove_file(&c);
                plant(&c, "[core]\nhooksPath = /tmp/x\n");
            },
            || {
                guard.restore();
            },
        );
        assert_eq!(
            fs::read_to_string(&target).expect("read"),
            "original",
            "the restore wrote through a link"
        );
        assert!(
            fs::symlink_metadata(&target)
                .expect("meta")
                .permissions()
                .mode()
                & 0o777
                != 0o777,
            "permissions changed through a link"
        );
    }

    #[test]
    fn a_fifo_is_removed_without_blocking() {
        let fx = fixture();
        let guard = Guard::snapshot(&fx.paths);
        let fifo = fx.ws.join(".git/hooks/pipe");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("mkfifo");
        assert!(made.success());
        // A snapshot of a FIFO would block on opening it for reading: it is refused instead.
        let blocked = Guard::snapshot(&fx.paths);
        assert!(
            blocked.unguarded.contains(&fx.ws.join(".git/hooks")),
            "{blocked:?}"
        );
        let notes = guard.restore();
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(fifo.symlink_metadata().is_err(), "the FIFO is gone");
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
