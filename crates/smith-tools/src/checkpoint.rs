//! Checkpoints: the original content of every file the agent changes, saved before the first change in each
//! prompt, so `smith undo` can put the files back.
//!
//! Layout: `<state dir>/checkpoints/<workspace key>/<checkpoint id>/` holding `manifest.json` and one `blob-N`
//! per file that existed before. The workspace key is a hash of the canonical workspace root. Checkpoint ids sort
//! by creation time. Nothing here depends on git.

use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{ToolError, Workspace};

const MANIFEST: &str = "manifest.json";
const LABEL_CHARS: usize = 200;

/// Names a workspace's state (checkpoints, audit log): a hash of its canonical root.
pub fn workspace_key(root: &Path) -> String {
    let digest = Sha256::digest(root.to_string_lossy().as_bytes());
    digest[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// Where the checkpoints of one workspace live.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckpointStore {
    dir: PathBuf,
}

/// What a checkpoint holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub version: u32,
    /// The workspace root the paths are relative to.
    pub root: PathBuf,
    /// The prompt that made the changes, shortened.
    pub label: String,
    pub created_unix: u64,
    pub undone: bool,
    pub files: Vec<Entry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// Relative to the workspace root, with `/` separators.
    pub path: String,
    /// The blob holding the original content; `None` if the file did not exist (undo deletes it).
    pub blob: Option<String>,
}

/// A checkpoint on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkpoint {
    pub id: String,
    pub manifest: Manifest,
}

/// What [`CheckpointStore::undo_latest`] restored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Undone {
    pub label: String,
    /// Files written back to their original content.
    pub restored: Vec<String>,
    /// Files the agent had created, now deleted.
    pub removed: Vec<String>,
}

impl CheckpointStore {
    /// The store for `root` (canonical) under `state_dir`.
    pub fn new(state_dir: &Path, root: &Path) -> Self {
        Self {
            dir: state_dir.join("checkpoints").join(workspace_key(root)),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// All checkpoints, newest first. Unreadable ones are skipped.
    pub fn list(&self) -> Vec<Checkpoint> {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut all: Vec<Checkpoint> = entries
            .filter_map(Result::ok)
            .filter_map(|e| {
                let id = e.file_name().to_str()?.to_owned();
                let text = fs::read_to_string(e.path().join(MANIFEST)).ok()?;
                let manifest = serde_json::from_str(&text).ok()?;
                Some(Checkpoint { id, manifest })
            })
            .collect();
        all.sort_by(|a, b| b.id.cmp(&a.id));
        all
    }

    /// The checkpoint `id`, if it exists (a prompt that changed nothing leaves none).
    pub fn get(&self, id: &str) -> Option<Checkpoint> {
        if id.contains(['/', '\\']) || id.starts_with('.') {
            return None;
        }
        let text = fs::read_to_string(self.dir.join(id).join(MANIFEST)).ok()?;
        let manifest = serde_json::from_str(&text).ok()?;
        Some(Checkpoint {
            id: id.to_owned(),
            manifest,
        })
    }

    /// Restores the files of the newest checkpoint that hasn't been undone, through `workspace` (so its write
    /// rules still apply), and marks it undone. `None` if there is nothing to undo.
    pub fn undo_latest(&self, workspace: &Workspace) -> Result<Option<Undone>, ToolError> {
        match self.list().into_iter().find(|c| !c.manifest.undone) {
            Some(checkpoint) => self.undo_checkpoint(checkpoint, workspace).map(Some),
            None => Ok(None),
        }
    }

    /// [`CheckpointStore::undo_latest`] for checkpoint `id`; `None` if it doesn't exist or was undone already.
    pub fn undo(&self, id: &str, workspace: &Workspace) -> Result<Option<Undone>, ToolError> {
        match self.get(id).filter(|c| !c.manifest.undone) {
            Some(checkpoint) => self.undo_checkpoint(checkpoint, workspace).map(Some),
            None => Ok(None),
        }
    }

    fn undo_checkpoint(
        &self,
        Checkpoint { id, mut manifest }: Checkpoint,
        workspace: &Workspace,
    ) -> Result<Undone, ToolError> {
        let dir = self.dir.join(&id);
        let mut undone = Undone {
            label: manifest.label.clone(),
            restored: Vec::new(),
            removed: Vec::new(),
        };
        for entry in manifest.files.iter().rev() {
            let rel = workspace.relative(&entry.path)?;
            match &entry.blob {
                Some(blob) => {
                    if !is_valid_blob_name(blob) {
                        return Err(ToolError::Denied(format!(
                            "checkpoint {id}: invalid blob name {blob:?}"
                        )));
                    }
                    let bytes = fs::read(dir.join(blob)).map_err(|e| {
                        ToolError::Io(format!("checkpoint {id}: reading {blob}: {e}"))
                    })?;
                    workspace.restore(&rel, &bytes)?;
                    undone.restored.push(entry.path.clone());
                }
                None => {
                    if workspace.remove_file(&rel)? {
                        undone.removed.push(entry.path.clone());
                    }
                }
            }
        }
        manifest.undone = true;
        write_manifest(&dir, &manifest)
            .map_err(|e| ToolError::Io(format!("checkpoint {id}: {e}")))?;
        Ok(undone)
    }
}

/// Records originals for one prompt. The checkpoint directory is created on the first change, so prompts that
/// change nothing leave nothing behind.
#[derive(Debug)]
pub(crate) struct Recorder {
    /// The checkpoint's id, chosen when the prompt starts.
    pub id: String,
    store: CheckpointStore,
    root: PathBuf,
    label: String,
    dir: Option<PathBuf>,
    manifest: Option<Manifest>,
    recorded: HashSet<PathBuf>,
}

impl Recorder {
    pub fn new(store: CheckpointStore, root: &Path, label: &str) -> Self {
        let mut short: String = label.chars().take(LABEL_CHARS).collect();
        if short.len() < label.len() {
            short.push('…');
        }
        let label = short;
        Self {
            id: new_id(),
            store,
            root: root.to_owned(),
            label,
            dir: None,
            manifest: None,
            recorded: HashSet::new(),
        }
    }

    /// Saves `original` (`None`: the file doesn't exist yet) for `rel`, unless this prompt already did.
    pub fn record(&mut self, rel: &Path, original: Option<&[u8]>) -> io::Result<()> {
        if self.recorded.contains(rel) {
            return Ok(());
        }
        let dir = match &self.dir {
            Some(dir) => dir.clone(),
            None => {
                let dir = self.store.dir.join(&self.id);
                fs::create_dir_all(&dir)?;
                // Copies of project files: private to the user, like the files they came from should be.
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    fs::set_permissions(&self.store.dir, fs::Permissions::from_mode(0o700))?;
                    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
                }
                self.dir = Some(dir.clone());
                dir
            }
        };
        let manifest = self.manifest.get_or_insert_with(|| Manifest {
            version: 1,
            root: self.root.clone(),
            label: self.label.clone(),
            created_unix: unix_now(),
            undone: false,
            files: Vec::new(),
        });
        let blob = match original {
            Some(bytes) => {
                let name = format!("blob-{}", manifest.files.len());
                write_private(&dir.join(&name), bytes)?;
                Some(name)
            }
            None => None,
        };
        manifest.files.push(Entry {
            path: Workspace::display(rel),
            blob,
        });
        if let Err(e) = write_manifest(&dir, manifest) {
            manifest.files.pop();
            return Err(e);
        }
        self.recorded.insert(rel.to_owned());
        Ok(())
    }
}

fn is_valid_blob_name(name: &str) -> bool {
    name.strip_prefix("blob-")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(path)?;
    file.write_all(bytes)?;
    file.sync_data()
}

/// Writes `bytes` to `path` (0600) through a temporary file, so a reader never sees half of it.
pub(crate) fn write_private_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let tmp = path.with_extension(format!(
        "{}.{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let written = write_private(&tmp, bytes).and_then(|()| fs::rename(&tmp, path));
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

fn write_manifest(dir: &Path, manifest: &Manifest) -> io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let tmp = dir.join(format!(
        "{MANIFEST}.{}.{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let json = serde_json::to_vec_pretty(manifest).map_err(io::Error::other)?;
    let write_res = (|| -> io::Result<()> {
        write_private(&tmp, &json)?;
        fs::rename(&tmp, dir.join(MANIFEST))
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// Sortable and unique across processes: milliseconds, zero-padded process id and counter.
fn new_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    format!(
        "{millis:015}-{:010}-{:06}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}
