//! Originals for files that commands change. The edit tools save a file's original just before writing it; a
//! shell command gives no such moment, so before each command the workspace's files are stat'ed and the content
//! of new or changed ones is kept in a cache (`<checkpoints>/files/<sha256>`). After the command, every file
//! that changed, disappeared or appeared is recorded in the prompt's checkpoint from that cache, so undo and
//! rewind cover commands too.
//!
//! What is covered: files [`Workspace::walk_files`] sees (`.gitignore` honoured, `.git` and `read_deny` paths
//! such as `.env` left out, no symlinks), up to [`MAX_CACHED_BYTES`] each and [`MAX_FILES`] in all.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use smith_util::nofollow::{self, Dir};

/// Files bigger than this are not cached; a command that changes one says it can't be undone.
pub const MAX_CACHED_BYTES: u64 = 8 * 1024 * 1024;
/// Workspaces with more files than this get no command checkpoints (each command would stat them all).
pub const MAX_FILES: usize = 100_000;

/// How long a blob no file refers to any more is kept: another command (of another chat, or of another smith on
/// the same workspace) may have started before and still need it. Longer than any command may run.
const PRUNE_AFTER: Duration = Duration::from_secs(60 * 60);
/// Added to the name of a blob waiting to be removed; the file's modification time says since when.
const DEAD: &str = "dead";

/// How a file looked: enough to tell it changed without reading it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Stamp {
    len: u64,
    modified: Option<std::time::SystemTime>,
    /// Inode change time (Unix): catches a rewrite that kept size and modification time.
    changed: i64,
}

impl Stamp {
    fn of(meta: &fs::Metadata) -> Self {
        #[cfg(unix)]
        let changed = {
            use std::os::unix::fs::MetadataExt;
            meta.ctime().saturating_mul(1_000_000_000) + meta.ctime_nsec()
        };
        #[cfg(not(unix))]
        let changed = 0;
        Self {
            len: meta.len(),
            modified: meta.modified().ok(),
            changed,
        }
    }
}

#[derive(Debug, Clone)]
struct Cached {
    stamp: Stamp,
    /// The content's hash, the name of its blob; `None` if too big or unreadable.
    hash: Option<String>,
}

/// The cache of one workspace's files.
#[derive(Debug)]
pub(crate) struct FileCache {
    dir: PathBuf,
    files: HashMap<PathBuf, Cached>,
}

/// The workspace before a command: each file's stamp and cached content.
#[derive(Debug)]
pub struct Before {
    files: HashMap<PathBuf, Cached>,
}

/// What a command changed, against [`Before`].
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Changes {
    /// Files that existed before and were changed or removed, with their original content (`None`: not cached).
    pub changed: Vec<(PathBuf, Option<Vec<u8>>)>,
    /// Files the command created.
    pub created: Vec<PathBuf>,
}

impl FileCache {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            files: HashMap::new(),
        }
    }

    /// Brings the cache up to date with `files` (relative to `root`) and returns the state to compare with
    /// after the command. `None` when there are too many files to track.
    ///
    /// Contents are read through `dir` (the open `root`) without following links: a command left running can
    /// swap a file for a symlink to one that commands may not read, and the cache is readable to them.
    pub fn before(
        &mut self,
        root: &Path,
        dir: &Dir,
        files: &[PathBuf],
    ) -> io::Result<Option<Before>> {
        if files.len() > MAX_FILES {
            return Ok(None);
        }
        create_private_dir(&self.dir)?;
        let mut current = HashMap::with_capacity(files.len());
        let mut stored = false;
        let mut blobs = self.blobs();
        for rel in files {
            let Ok(meta) = fs::symlink_metadata(root.join(rel)) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let stamp = Stamp::of(&meta);
            let cached = match self.files.get(rel) {
                Some(c) if c.stamp == stamp && self.kept(c, &mut blobs) => c.clone(),
                _ => {
                    stored = true;
                    Cached {
                        stamp,
                        hash: self.store(dir, rel),
                    }
                }
            };
            current.insert(rel.clone(), cached);
        }
        self.files = current;
        if stored {
            self.prune(PRUNE_AFTER);
        }
        Ok(Some(Before {
            files: self.files.clone(),
        }))
    }

    /// The names in the cache directory: `<hash>`, or `<hash>.dead` for a blob waiting to be removed.
    fn blobs(&self) -> HashSet<String> {
        fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect()
    }

    /// Whether the content of an unchanged file is still in the cache. Another smith on the same workspace doesn't
    /// know which blobs this one refers to: it may have marked the blob dead (it is taken back) or, later, have
    /// removed it (the file has to be stored again).
    fn kept(&self, cached: &Cached, blobs: &mut HashSet<String>) -> bool {
        let Some(hash) = &cached.hash else {
            return true;
        };
        if blobs.contains(hash) {
            return true;
        }
        let blob = self.dir.join(hash);
        let back = blobs.contains(&format!("{hash}.{DEAD}"))
            && fs::rename(blob.with_extension(DEAD), &blob).is_ok();
        if back {
            blobs.insert(hash.clone());
        }
        back
    }

    /// What changed in `files` (the workspace after the command) since `before`, with originals.
    pub fn changes(&self, root: &Path, before: &Before, files: &[PathBuf]) -> Changes {
        let mut out = Changes::default();
        let mut seen = HashSet::with_capacity(files.len());
        for rel in files {
            seen.insert(rel.as_path());
            let now = fs::symlink_metadata(root.join(rel))
                .ok()
                .filter(fs::Metadata::is_file)
                .map(|m| Stamp::of(&m));
            match (before.files.get(rel), now) {
                (None, Some(_)) => out.created.push(rel.clone()),
                (Some(was), Some(now)) if was.stamp != now => {
                    out.changed.push((rel.clone(), self.original(was)));
                }
                _ => {}
            }
        }
        for (rel, was) in &before.files {
            if !seen.contains(rel.as_path()) {
                out.changed.push((rel.clone(), self.original(was)));
            }
        }
        out.changed.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    fn original(&self, cached: &Cached) -> Option<Vec<u8>> {
        let blob = self.dir.join(cached.hash.as_ref()?);
        fs::read(&blob)
            .or_else(|_| fs::read(blob.with_extension(DEAD)))
            .ok()
    }

    /// Stores the content of `rel` under its hash; `None` if too big or unreadable.
    fn store(&self, dir: &Dir, rel: &Path) -> Option<String> {
        let bytes = nofollow::read(dir, rel, MAX_CACHED_BYTES).ok()?;
        let hash = smith_util::sha256_hex(&bytes);
        let blob = self.dir.join(&hash);
        if !blob.exists() {
            smith_util::private::write_atomic(&blob, &bytes).ok()?;
        }
        Some(hash)
    }

    /// Removes blobs no file has referred to for `after` (checkpoints keep their own copies), and temporary
    /// files as old, left by a smith that was killed.
    fn prune(&self, after: Duration) {
        let live: HashSet<&str> = self
            .files
            .values()
            .filter_map(|c| c.hash.as_deref())
            .collect();
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        let now = SystemTime::now();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some() {
                // Marked dead by another smith while this one still needs it.
                let needed = path.extension().is_some_and(|e| e == DEAD)
                    && path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .is_some_and(|hash| live.contains(hash));
                let old = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .is_ok_and(|t| now.duration_since(t).is_ok_and(|age| age >= after));
                if old && !needed {
                    let _ = fs::remove_file(path);
                }
            } else if entry
                .file_name()
                .to_str()
                .is_some_and(|n| !live.contains(n))
            {
                // Stamped first, so it is never seen as dead for as long as it has existed.
                let stamped = fs::OpenOptions::new()
                    .write(true)
                    .open(&path)
                    .and_then(|f| f.set_modified(now));
                if stamped.is_ok() {
                    let _ = fs::rename(&path, path.with_extension(DEAD));
                }
            }
        }
    }
}

fn create_private_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(root: &Path) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = walkdir(root, root);
        out.sort();
        out
    }

    fn walkdir(root: &Path, dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for e in fs::read_dir(dir).expect("ls").flatten() {
            let p = e.path();
            if p.is_dir() {
                out.extend(walkdir(root, &p));
            } else {
                out.push(p.strip_prefix(root).expect("rel").to_path_buf());
            }
        }
        out
    }

    fn open(root: &Path) -> Dir {
        nofollow::open_root(root).expect("open")
    }

    fn blobs(dir: &Path, dead: bool) -> usize {
        fs::read_dir(dir)
            .expect("ls")
            .flatten()
            .filter(|e| e.path().extension().is_some() == dead)
            .count()
    }

    #[test]
    fn changes_come_with_their_originals() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (root, cache_dir) = (tmp.path().join("ws"), tmp.path().join("cache"));
        fs::create_dir_all(root.join("src")).expect("mkdir");
        fs::write(root.join("src/a.rs"), "a").expect("write");
        fs::write(root.join("b.txt"), "b").expect("write");
        fs::write(root.join("same.txt"), "same").expect("write");
        let mut cache = FileCache::new(cache_dir.clone());
        let before = cache
            .before(&root, &open(&root), &files(&root))
            .expect("io")
            .expect("some");

        fs::write(root.join("src/a.rs"), "changed").expect("write");
        fs::remove_file(root.join("b.txt")).expect("rm");
        fs::write(root.join("new.txt"), "new").expect("write");
        let changes = cache.changes(&root, &before, &files(&root));
        assert_eq!(
            changes,
            Changes {
                changed: vec![
                    (PathBuf::from("b.txt"), Some(b"b".to_vec())),
                    (PathBuf::from("src/a.rs"), Some(b"a".to_vec())),
                ],
                created: vec![PathBuf::from("new.txt")],
            }
        );

        // The next command starts from the new state; blobs of files that changed are pruned.
        let before = cache
            .before(&root, &open(&root), &files(&root))
            .expect("io")
            .expect("some");
        assert_eq!(
            cache.changes(&root, &before, &files(&root)),
            Changes::default()
        );
        assert_eq!(blobs(&cache_dir, false), 3, "same, changed, new");
        assert_eq!(blobs(&cache_dir, true), 2, "a and b, kept for a while");
        cache.prune(Duration::ZERO);
        assert_eq!(blobs(&cache_dir, false), 3);
        assert_eq!(blobs(&cache_dir, true), 0);
    }

    #[test]
    fn another_command_keeps_the_originals_of_one_still_running() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (root, cache_dir) = (tmp.path().join("ws"), tmp.path().join("cache"));
        fs::create_dir_all(&root).expect("mkdir");
        fs::write(root.join("a"), "original").expect("write");
        let mut one = FileCache::new(cache_dir.clone());
        let before = one
            .before(&root, &open(&root), &files(&root))
            .expect("io")
            .expect("some");
        fs::write(root.join("a"), "changed").expect("write");
        // A second smith on the same workspace starts a command meanwhile.
        FileCache::new(cache_dir)
            .before(&root, &open(&root), &files(&root))
            .expect("io")
            .expect("some");
        assert_eq!(
            one.changes(&root, &before, &files(&root)).changed,
            vec![(PathBuf::from("a"), Some(b"original".to_vec()))]
        );
    }

    /// Another smith on the workspace marks a blob dead, or removes it, while this one's file hasn't changed.
    #[test]
    fn a_blob_another_smith_retired_is_there_for_the_next_command() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (root, cache_dir) = (tmp.path().join("ws"), tmp.path().join("cache"));
        fs::create_dir_all(&root).expect("mkdir");
        fs::write(root.join("a"), "original").expect("write");
        let mut cache = FileCache::new(cache_dir.clone());
        let mut before = || {
            cache
                .before(&root, &open(&root), &files(&root))
                .expect("io")
                .expect("some")
        };
        before();
        let blob = cache_dir.join(smith_util::sha256_hex(b"original"));
        fs::rename(&blob, blob.with_extension(DEAD)).expect("retire");
        before();
        assert!(blob.exists(), "taken back while it was only marked");
        fs::remove_file(&blob).expect("remove");
        let last = before();
        fs::write(root.join("a"), "changed").expect("write");
        assert_eq!(
            cache.changes(&root, &last, &files(&root)).changed,
            vec![(PathBuf::from("a"), Some(b"original".to_vec()))]
        );
    }

    #[test]
    fn pruning_leaves_a_dead_blob_this_smith_needs() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (root, cache_dir) = (tmp.path().join("ws"), tmp.path().join("cache"));
        fs::create_dir_all(&root).expect("mkdir");
        fs::write(root.join("a"), "original").expect("write");
        let mut cache = FileCache::new(cache_dir.clone());
        cache
            .before(&root, &open(&root), &files(&root))
            .expect("io")
            .expect("some");
        let blob = cache_dir.join(smith_util::sha256_hex(b"original"));
        fs::rename(&blob, blob.with_extension(DEAD)).expect("retire");
        cache.prune(Duration::ZERO);
        assert_eq!(blobs(&cache_dir, true), 1);
    }

    /// A file that was a regular one when it was listed and stat'ed may be a symlink when it is read.
    #[cfg(unix)]
    #[test]
    fn a_file_swapped_for_a_symlink_is_not_copied() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (root, cache_dir) = (tmp.path().join("ws"), tmp.path().join("cache"));
        fs::create_dir_all(root.join("sub")).expect("mkdir");
        fs::create_dir_all(tmp.path().join("out")).expect("mkdir");
        fs::create_dir_all(&cache_dir).expect("mkdir");
        fs::write(tmp.path().join("out/key"), "secret").expect("write");
        std::os::unix::fs::symlink(tmp.path().join("out/key"), root.join("key")).expect("link");
        std::os::unix::fs::symlink(tmp.path().join("out"), root.join("dir")).expect("link");
        fs::write(root.join("sub/ok"), "ok").expect("write");
        let cache = FileCache::new(cache_dir.clone());
        assert_eq!(cache.store(&open(&root), Path::new("key")), None);
        assert_eq!(cache.store(&open(&root), Path::new("dir/key")), None);
        assert_eq!(blobs(&cache_dir, false), 0);
        assert!(cache.store(&open(&root), Path::new("sub/ok")).is_some());
        // The same through `before`: a parent folder that is a link passes the stat, not the read.
        let mut cache = cache;
        let before = cache
            .before(&root, &open(&root), &[PathBuf::from("dir/key")])
            .expect("io")
            .expect("some");
        assert!(before.files.values().all(|c| c.hash.is_none()));
    }

    #[test]
    fn big_files_are_tracked_without_content() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("ws");
        fs::create_dir_all(&root).expect("mkdir");
        fs::write(
            root.join("big.bin"),
            vec![0u8; MAX_CACHED_BYTES as usize + 1],
        )
        .expect("write");
        let mut cache = FileCache::new(tmp.path().join("cache"));
        let before = cache
            .before(&root, &open(&root), &files(&root))
            .expect("io")
            .expect("some");
        fs::write(root.join("big.bin"), "small now").expect("write");
        let changes = cache.changes(&root, &before, &files(&root));
        assert_eq!(changes.changed, vec![(PathBuf::from("big.bin"), None)]);
    }
}
