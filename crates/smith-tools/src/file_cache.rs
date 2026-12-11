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

use sha2::{Digest, Sha256};

/// Files bigger than this are not cached; a command that changes one says it can't be undone.
pub const MAX_CACHED_BYTES: u64 = 8 * 1024 * 1024;
/// Workspaces with more files than this get no command checkpoints (each command would stat them all).
pub const MAX_FILES: usize = 100_000;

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
    pub fn before(&mut self, root: &Path, files: &[PathBuf]) -> io::Result<Option<Before>> {
        if files.len() > MAX_FILES {
            return Ok(None);
        }
        create_private_dir(&self.dir)?;
        let mut current = HashMap::with_capacity(files.len());
        let mut stored = false;
        for rel in files {
            let Ok(meta) = fs::symlink_metadata(root.join(rel)) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let stamp = Stamp::of(&meta);
            let cached = match self.files.get(rel) {
                Some(c) if c.stamp == stamp => c.clone(),
                _ => {
                    stored = true;
                    Cached {
                        stamp,
                        hash: self.store(&root.join(rel), stamp.len),
                    }
                }
            };
            current.insert(rel.clone(), cached);
        }
        self.files = current;
        if stored {
            self.prune();
        }
        Ok(Some(Before {
            files: self.files.clone(),
        }))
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
        fs::read(self.dir.join(cached.hash.as_ref()?)).ok()
    }

    /// Stores the content of `path` under its hash; `None` if too big or unreadable.
    fn store(&self, path: &Path, len: u64) -> Option<String> {
        if len > MAX_CACHED_BYTES {
            return None;
        }
        let bytes = fs::read(path).ok()?;
        let hash: String = Sha256::digest(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let blob = self.dir.join(&hash);
        if !blob.exists() {
            crate::checkpoint::write_private_atomic(&blob, &bytes).ok()?;
        }
        Some(hash)
    }

    /// Removes blobs no file refers to any more (checkpoints keep their own copies).
    fn prune(&self) {
        let live: HashSet<&str> = self
            .files
            .values()
            .filter_map(|c| c.hash.as_deref())
            .collect();
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name.to_str().is_some_and(|n| !live.contains(n)) {
                let _ = fs::remove_file(entry.path());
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
            .before(&root, &files(&root))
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
            .before(&root, &files(&root))
            .expect("io")
            .expect("some");
        assert_eq!(
            cache.changes(&root, &before, &files(&root)),
            Changes::default()
        );
        assert_eq!(
            fs::read_dir(&cache_dir).expect("ls").count(),
            3,
            "same, changed, new"
        );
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
            .before(&root, &files(&root))
            .expect("io")
            .expect("some");
        fs::write(root.join("big.bin"), "small now").expect("write");
        let changes = cache.changes(&root, &before, &files(&root));
        assert_eq!(changes.changed, vec![(PathBuf::from("big.bin"), None)]);
    }
}
