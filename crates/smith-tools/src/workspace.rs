//! The workspace root and capability-based access to it.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use cap_std::fs::Dir;
use smith_policy::PathGuard;
use smith_util::{lock, nofollow};

use crate::ToolError;
use crate::checkpoint::{CheckpointStore, Recorder};
use crate::editor::Editor;
use crate::file_cache::{Before, FileCache};

/// Files larger than this are refused by `read_file` and skipped by `grep`.
pub const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;

/// One replacement by `edit_file`, in 1-based lines of the file as it was before the edit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineMove {
    /// The first and last line the replaced text was on.
    pub first: usize,
    pub last: usize,
    /// How many lines the replacement added (negative: removed).
    pub delta: isize,
}

/// The directory the agent works in. All built-in file access goes through a `cap_std::fs::Dir`, so `..`,
/// absolute paths and symlinks cannot reach outside it, plus the read/write deny globs from policy.
#[derive(Debug)]
pub struct Workspace {
    root: PathBuf,
    dir: Dir,
    guard: PathGuard,
    /// Hash of each file's content as the model last saw it (read with `read_file`, or written), by resolved
    /// relative path. Changing a file needs a current entry, so the model can't overwrite what it hasn't seen
    /// or what changed since.
    seen: Mutex<HashMap<PathBuf, u64>>,
    /// How `edit_file` moved each file's lines since the model last read it, one entry per edit, so a line number
    /// from that read can still be found (see [`Workspace::line_now`]).
    line_moves: Mutex<HashMap<PathBuf, Vec<Vec<LineMove>>>>,
    checkpoints: Option<CheckpointStore>,
    recorder: Mutex<Option<Recorder>>,
    /// Contents of the workspace's files, so a command's changes can be checkpointed (shared by siblings).
    file_cache: Arc<Mutex<Option<FileCache>>>,
    /// The editor doing file and terminal I/O for the agent, and the runtime its requests run on.
    editor: Option<(Arc<dyn Editor>, tokio::runtime::Handle)>,
    /// See [`Workspace::page_bytes`]; 0 for none.
    page_bytes: AtomicUsize,
}

impl Workspace {
    pub fn open(root: &Path, guard: PathGuard) -> io::Result<Self> {
        let root = dunce::canonicalize(root)?;
        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority())?;
        Ok(Self {
            root,
            dir,
            guard,
            seen: Mutex::new(HashMap::new()),
            line_moves: Mutex::default(),
            checkpoints: None,
            recorder: Mutex::new(None),
            file_cache: Arc::default(),
            editor: None,
            page_bytes: AtomicUsize::new(0),
        })
    }

    /// Another handle on the same workspace (root, rules, checkpoints, editor) with its own record of which files
    /// it has read, for a second session working alongside this one.
    pub fn sibling(&self) -> io::Result<Self> {
        Ok(Self {
            root: self.root.clone(),
            dir: self.dir.try_clone()?,
            guard: self.guard.clone(),
            seen: Mutex::new(HashMap::new()),
            line_moves: Mutex::default(),
            checkpoints: self.checkpoints.clone(),
            recorder: Mutex::new(None),
            file_cache: self.file_cache.clone(),
            editor: self.editor.clone(),
            page_bytes: AtomicUsize::new(0),
        })
    }

    /// About how many bytes `read_file`, `glob` and `grep` return when the call doesn't ask for an amount, so that
    /// one read can't fill a small model's context. The session sets it from the model's context window; `None`
    /// leaves the tools' own limits.
    pub fn page_bytes(&self) -> Option<usize> {
        match self.page_bytes.load(Ordering::Relaxed) {
            0 => None,
            n => Some(n),
        }
    }

    /// See [`Workspace::page_bytes`].
    pub fn set_page_bytes(&self, bytes: Option<usize>) {
        self.page_bytes.store(bytes.unwrap_or(0), Ordering::Relaxed);
    }

    /// Reads and writes files through `editor` where it can (see [`Editor`]). Must be called inside a Tokio
    /// runtime, which runs the editor's requests; outside one, the editor is not used.
    #[must_use]
    pub fn with_editor(mut self, editor: Arc<dyn Editor>) -> Self {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            self.editor = Some((editor, handle));
        }
        self
    }

    pub fn editor(&self) -> Option<&Arc<dyn Editor>> {
        self.editor.as_ref().map(|(e, _)| e)
    }

    /// Waits for an editor request from synchronous file code (the tools run it on blocking threads).
    fn wait<T>(handle: &tokio::runtime::Handle, f: impl Future<Output = T>) -> T {
        if tokio::runtime::Handle::try_current().is_ok() {
            tokio::task::block_in_place(|| handle.block_on(f))
        } else {
            handle.block_on(f)
        }
    }

    /// Saves the original of every changed file in `store`, per [`Workspace::begin_checkpoint`].
    #[must_use]
    pub fn with_checkpoints(mut self, store: CheckpointStore) -> Self {
        self.checkpoints = Some(store);
        self
    }

    pub fn checkpoints(&self) -> Option<&CheckpointStore> {
        self.checkpoints.as_ref()
    }

    /// Starts a new checkpoint (one per prompt): the next change to each file saves its original first.
    /// Returns its id, when there's a checkpoint store.
    pub fn begin_checkpoint(&self, label: &str) -> Option<String> {
        let store = self.checkpoints.as_ref()?;
        let recorder = Recorder::new(store.clone(), &self.root, label);
        let id = recorder.id.clone();
        *lock(&self.recorder) = Some(recorder);
        Some(id)
    }

    /// Before a command: brings the cache of file contents up to date, so [`Workspace::after_command`] can
    /// checkpoint what the command changes. `None` when nothing is being checkpointed (no store, or no prompt
    /// started one) or the workspace has too many files.
    pub fn before_command(&self) -> Option<Before> {
        let store = self.checkpoints.as_ref()?;
        lock(&self.recorder).as_ref()?;
        let files = self.walk_files(&self.root);
        let mut cache = lock(&self.file_cache);
        let cache = cache.get_or_insert_with(|| FileCache::new(store.dir().join("files")));
        cache.before(&self.root, &self.dir, &files).ok().flatten()
    }

    /// After a command: saves the original of every file it changed, removed or created in the prompt's
    /// checkpoint. Returns notes for the command's output about what couldn't be saved.
    pub fn after_command(&self, before: &Before) -> Vec<String> {
        let files = self.walk_files(&self.root);
        let changes = match lock(&self.file_cache).as_ref() {
            Some(cache) => cache.changes(&self.root, before, &files),
            None => return Vec::new(),
        };
        let mut recorder = lock(&self.recorder);
        let Some(recorder) = recorder.as_mut() else {
            return Vec::new();
        };
        let mut lost = Vec::new();
        let mut failed = None;
        for (rel, original) in &changes.changed {
            match original {
                Some(bytes) => {
                    if let Err(e) = recorder.record(rel, Some(bytes)) {
                        failed = Some(e);
                    }
                }
                None => lost.push(Self::display(rel)),
            }
        }
        for rel in &changes.created {
            if let Err(e) = recorder.record(rel, None) {
                failed = Some(e);
            }
        }
        let mut notes = Vec::new();
        if !lost.is_empty() {
            notes.push(format!(
                "undo can't restore {} (too big to keep a copy of)",
                lost.join(", ")
            ));
        }
        if let Some(e) = failed {
            notes.push(format!(
                "some of the command's changes have no checkpoint: {e}"
            ));
        }
        notes
    }

    /// Canonical absolute root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn guard(&self) -> &PathGuard {
        &self.guard
    }

    /// Maps a path given by the model (relative, or absolute inside the root) to a normalized relative path.
    /// Rejects anything that leaves the workspace lexically; symlink escapes are stopped by `cap-std` on open.
    pub fn relative(&self, input: &str) -> Result<PathBuf, ToolError> {
        let input = input.trim();
        let path = Path::new(if input.is_empty() { "." } else { input });
        let rel = if path.is_absolute() {
            self.strip_root(path).ok_or_else(|| outside(input))?
        } else {
            path
        };
        let mut out = PathBuf::new();
        for component in rel.components() {
            match component {
                Component::CurDir => {}
                Component::Normal(part) => out.push(part),
                Component::ParentDir => {
                    if !out.pop() {
                        return Err(outside(input));
                    }
                }
                Component::RootDir | Component::Prefix(_) => return Err(outside(input)),
            }
        }
        Ok(out)
    }

    fn strip_root<'a>(&self, path: &'a Path) -> Option<&'a Path> {
        if let Ok(rel) = path.strip_prefix(&self.root) {
            return Some(rel);
        }
        // Windows canonical paths carry a `\\?\` prefix the model won't write.
        let root = self.root.to_str()?.strip_prefix(r"\\?\")?;
        path.strip_prefix(root).ok()
    }

    /// Absolute path of a relative one (for display and glob matching; never for opening files).
    pub fn absolute(&self, rel: &Path) -> PathBuf {
        self.root.join(rel)
    }

    /// The absolute directory a command runs in: the root, or `rel` inside it, symlinks resolved.
    pub fn command_dir(&self, rel: Option<&str>) -> Result<PathBuf, ToolError> {
        let Some(input) = rel.map(str::trim).filter(|r| !r.is_empty() && *r != ".") else {
            return Ok(self.root.clone());
        };
        let rel = self.relative(input)?;
        // Before anything touches it: whether a denied path exists isn't told either.
        self.check_read(&rel)?;
        let shown = Self::display(&rel);
        let io_err = |e: io::Error| match e.kind() {
            io::ErrorKind::NotFound => ToolError::NotFound(shown.clone()),
            _ => io_error(&shown, e),
        };
        if !self.dir.metadata(&rel).map_err(io_err)?.is_dir() {
            return Err(ToolError::InvalidInput(format!(
                "{shown} is not a directory"
            )));
        }
        let resolved = self.dir.canonicalize(&rel).map_err(io_err)?;
        self.check_read(&resolved)?;
        Ok(self.root.join(resolved))
    }

    /// Forward-slash display form of a relative path.
    pub fn display(rel: &Path) -> String {
        let s = rel.to_string_lossy().replace('\\', "/");
        if s.is_empty() { ".".to_owned() } else { s }
    }

    pub fn check_read(&self, rel: &Path) -> Result<(), ToolError> {
        if self.guard.is_read_denied(&self.absolute(rel)) {
            return Err(ToolError::Denied(format!(
                "{} matches policy.paths.read_deny",
                Self::display(rel)
            )));
        }
        Ok(())
    }

    pub fn check_write(&self, rel: &Path) -> Result<(), ToolError> {
        if self.guard.is_write_denied(&self.absolute(rel)) {
            return Err(ToolError::Denied(format!(
                "{} is protected (policy.paths.write_deny)",
                Self::display(rel)
            )));
        }
        Ok(())
    }

    /// The path a write to `rel` really lands on: symlinks resolved for the file or, for a new file, for its
    /// deepest existing ancestor. Checks `write_deny` on both, and refuses anything but a regular file.
    pub fn resolve_for_write(&self, rel: &Path) -> Result<PathBuf, ToolError> {
        let shown = Self::display(rel);
        if rel.as_os_str().is_empty() {
            return Err(ToolError::InvalidInput("a file path is required".into()));
        }
        self.check_write(rel)?;
        let io_err = |e: io::Error| match e.kind() {
            io::ErrorKind::NotFound => {
                ToolError::NotFound(format!("{shown} (a symlink to a missing file?)"))
            }
            _ => io_error(&shown, e),
        };
        let resolved = if self.dir.symlink_metadata(rel).is_ok() {
            self.ensure_file_or_dir(rel, &shown, io_err)?;
            self.dir.canonicalize(rel).map_err(io_err)?
        } else {
            // A new file: resolve the part of the path that exists, then append the rest.
            let mut existing = rel;
            let mut rest = Vec::new();
            while let Some(parent) = existing.parent() {
                rest.push(existing.file_name().unwrap_or_default().to_owned());
                existing = parent;
                if existing.as_os_str().is_empty() || self.dir.symlink_metadata(existing).is_ok() {
                    break;
                }
            }
            let mut base = if existing.as_os_str().is_empty() {
                PathBuf::new()
            } else {
                let meta = self.dir.metadata(existing).map_err(io_err)?;
                if !meta.is_dir() {
                    return Err(ToolError::InvalidInput(format!(
                        "{} is not a directory",
                        Self::display(existing)
                    )));
                }
                self.dir.canonicalize(existing).map_err(io_err)?
            };
            base.extend(rest.iter().rev());
            base
        };
        if resolved != rel {
            self.check_write(&resolved).map_err(|_| {
                ToolError::Denied(format!(
                    "{shown} resolves to {}, which is protected (policy.paths.write_deny)",
                    Self::display(&resolved)
                ))
            })?;
            // The user is asked about these by name: a link, also one swapped in after the answer, must not lead
            // to one.
            if self.guard.is_write_asked(&self.absolute(&resolved))
                && !self.guard.is_write_asked(&self.absolute(rel))
            {
                return Err(ToolError::Denied(format!(
                    "{shown} resolves to {}, which can make other programs run commands; write to that path itself, \
                     and the user is asked",
                    Self::display(&resolved)
                )));
            }
        }
        if let Ok(meta) = self.dir.metadata(&resolved)
            && !meta.is_file()
        {
            return Err(ToolError::InvalidInput(format!(
                "{shown} is not a regular file"
            )));
        }
        Ok(resolved)
    }

    /// Refuses FIFOs, sockets and devices without opening them.
    fn ensure_file_or_dir(
        &self,
        rel: &Path,
        shown: &str,
        io_err: impl Fn(io::Error) -> ToolError,
    ) -> Result<(), ToolError> {
        let meta = self.dir.metadata(rel).map_err(io_err)?;
        if meta.is_file() || meta.is_dir() {
            Ok(())
        } else {
            Err(ToolError::InvalidInput(format!(
                "{shown} is not a regular file"
            )))
        }
    }

    /// The text the model should see for `rel`: the editor's (unsaved changes included) when it reads files,
    /// else the file's. All of [`Workspace::read_text`]'s checks apply either way.
    pub fn read_current(&self, rel: &Path) -> Result<String, ToolError> {
        let Some((editor, handle)) = self.editor.as_ref().filter(|(e, _)| e.reads()) else {
            return self.read_text(rel);
        };
        let shown = Self::display(rel);
        let resolved = self.resolve_readable_file(rel)?;
        let text = Self::wait(handle, editor.read_text(self.absolute(&resolved)))
            .map_err(|e| ToolError::Io(format!("{shown}: the editor could not read it: {e}")))?;
        if text.len() as u64 > MAX_FILE_BYTES {
            return Err(ToolError::InvalidInput(format!(
                "{shown} is {} bytes in the editor; files over {MAX_FILE_BYTES} bytes are not read",
                text.len()
            )));
        }
        Ok(text)
    }

    /// The current text of a resolved path (as [`Workspace::read_current`]), or `None` if it doesn't exist.
    pub fn read_existing(&self, resolved: &Path) -> Result<Option<String>, ToolError> {
        match self.read_current(resolved) {
            Ok(text) => Ok(Some(text)),
            Err(ToolError::NotFound(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Records that the model has seen `text` as the content of `rel`.
    pub fn note_seen(&self, rel: &Path, text: &str) {
        let resolved = self
            .dir
            .canonicalize(rel)
            .unwrap_or_else(|_| rel.to_owned());
        lock(&self.line_moves).remove(&resolved);
        lock(&self.seen).insert(resolved, content_hash(text));
    }

    /// Records how one edit of a resolved path moved its lines: each replacement in the file as it was before
    /// the edit.
    pub fn note_line_moves(&self, resolved: &Path, moves: Vec<LineMove>) {
        lock(&self.line_moves)
            .entry(resolved.to_owned())
            .or_default()
            .push(moves);
    }

    /// Forgets how a path's lines moved: after it was rewritten whole, a line number from an earlier read means
    /// nothing.
    pub fn forget_line_moves(&self, resolved: &Path) {
        lock(&self.line_moves).remove(resolved);
    }

    /// Where 1-based `line` of a resolved path, as the model last read it, is now after the edits made since.
    /// `None` when nothing moved it or it was inside replaced text.
    pub fn line_now(&self, resolved: &Path, line: usize) -> Option<usize> {
        let moves = lock(&self.line_moves);
        let mut now = line;
        for edit in moves.get(resolved)? {
            let mut shift: isize = 0;
            for m in edit {
                if (m.first..=m.last).contains(&now) {
                    return None;
                }
                if now > m.last {
                    shift += m.delta;
                }
            }
            now = now.checked_add_signed(shift)?;
        }
        (now != line).then_some(now)
    }

    /// Refuses to change an existing file the model hasn't read, or that changed since it did.
    pub fn check_fresh(&self, resolved: &Path, current: &str) -> Result<(), ToolError> {
        let shown = Self::display(resolved);
        match lock(&self.seen).get(resolved) {
            // Models often edit straight from grep's matches; saying what counts saves another refusal.
            None => Err(ToolError::InvalidInput(format!(
                "read {shown} with read_file before changing it (grep and glob don't count; reading just the \
                 lines you change, with offset and limit, does)"
            ))),
            Some(&hash) if hash != content_hash(current) => Err(ToolError::InvalidInput(format!(
                "{shown} changed since you last read it; read it again before changing it"
            ))),
            Some(_) => Ok(()),
        }
    }

    /// Writes `text` to a path from [`Workspace::resolve_for_write`]: saves the original to the current
    /// checkpoint, creates missing directories, then has the editor write it (when it writes files) or replaces
    /// the file atomically, keeping its permissions.
    pub fn write_text(&self, resolved: &Path, text: &str) -> Result<(), ToolError> {
        self.check_write(resolved)?;
        self.record_original(resolved)?;
        match self.editor.as_ref().filter(|(e, _)| e.writes()) {
            Some((editor, handle)) => {
                let shown = Self::display(resolved);
                if let Some(parent) = resolved.parent().filter(|p| !p.as_os_str().is_empty()) {
                    self.dir
                        .create_dir_all(parent)
                        .map_err(|e| ToolError::Io(format!("{shown}: {e}")))?;
                }
                Self::wait(
                    handle,
                    editor.write_text(self.absolute(resolved), text.to_owned()),
                )
                .map_err(|e| {
                    ToolError::Io(format!("{shown}: the editor could not write it: {e}"))
                })?;
            }
            None => self.write_atomic(resolved, text.as_bytes())?,
        }
        lock(&self.seen).insert(resolved.to_owned(), content_hash(text));
        Ok(())
    }

    /// Puts back a file's original bytes (undo). Not recorded in a checkpoint.
    pub(crate) fn restore(&self, rel: &Path, bytes: &[u8]) -> Result<(), ToolError> {
        if self
            .dir
            .symlink_metadata(rel)
            .is_ok_and(|m| m.file_type().is_symlink())
        {
            return Err(ToolError::Denied(format!(
                "{} is a symlink; refusing to overwrite it during undo",
                Self::display(rel)
            )));
        }
        let resolved = self.resolve_for_write(rel)?;
        self.write_atomic(&resolved, bytes)?;
        lock(&self.seen).remove(&resolved);
        lock(&self.line_moves).remove(&resolved);
        Ok(())
    }

    /// Deletes a file the agent created (undo). Returns whether it existed.
    pub(crate) fn remove_file(&self, rel: &Path) -> Result<bool, ToolError> {
        if self
            .dir
            .symlink_metadata(rel)
            .is_ok_and(|m| m.file_type().is_symlink())
        {
            return Err(ToolError::Denied(format!(
                "{} is a symlink; refusing to remove it during undo",
                Self::display(rel)
            )));
        }
        let resolved = self.resolve_for_write(rel)?;
        lock(&self.seen).remove(&resolved);
        lock(&self.line_moves).remove(&resolved);
        match self.dir.remove_file(&resolved) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(ToolError::Io(format!("{}: {e}", Self::display(rel)))),
        }
    }

    fn record_original(&self, resolved: &Path) -> Result<(), ToolError> {
        let mut recorder = lock(&self.recorder);
        let Some(recorder) = recorder.as_mut() else {
            return Ok(());
        };
        let original = match nofollow::read(&self.dir, resolved, MAX_FILE_BYTES) {
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => {
                return Err(ToolError::Io(format!("{}: {e}", Self::display(resolved))));
            }
        };
        // No checkpoint, no change: undo must always be possible.
        recorder
            .record(resolved, original.as_deref())
            .map_err(|e| ToolError::Io(format!("cannot save a checkpoint: {e}")))
    }

    fn write_atomic(&self, resolved: &Path, bytes: &[u8]) -> Result<(), ToolError> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let shown = Self::display(resolved);
        let io_err = |e: io::Error| ToolError::Io(format!("{shown}: {e}"));
        let parent = resolved.parent().unwrap_or(Path::new(""));
        if !parent.as_os_str().is_empty() {
            self.dir.create_dir_all(parent).map_err(io_err)?;
        }
        let name = resolved.file_name().unwrap_or_default().to_string_lossy();
        let nanos = smith_util::now_nanos();
        let tmp = parent.join(format!(
            ".{name}.smith-{}-{}-{nanos:x}.tmp",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let permissions = self.dir.metadata(resolved).ok().map(|m| m.permissions());
        let mut opts = cap_std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        if permissions.is_some() {
            use cap_std::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let written = self
            .dir
            .open_with(&tmp, &opts)
            .and_then(|mut file| {
                file.write_all(bytes)?;
                file.flush()
            })
            .and_then(|()| match permissions {
                Some(p) => self.dir.set_permissions(&tmp, p),
                None => Ok(()),
            })
            .and_then(|()| self.dir.rename(&tmp, &self.dir, resolved));
        if let Err(e) = written {
            let _ = self.dir.remove_file(&tmp);
            return Err(io_err(e));
        }
        Ok(())
    }

    /// Whether `rel` is a regular file (following symlinks, which cannot leave the workspace).
    pub fn is_file(&self, rel: &Path) -> bool {
        self.dir.metadata(rel).is_ok_and(|m| m.is_file())
    }

    /// Checks `read_deny` on `rel` and its symlink-resolved target, and ensures it is a regular file.
    fn resolve_readable_file(&self, rel: &Path) -> Result<PathBuf, ToolError> {
        self.check_read(rel)?;
        let shown = Self::display(rel);
        let io_err = |e: io::Error| match e.kind() {
            io::ErrorKind::NotFound => ToolError::NotFound(shown.clone()),
            _ => io_error(&shown, e),
        };
        // Check the type before resolving: on macOS cap-std's canonicalize opens the file, and opening a FIFO
        // blocks. `metadata` follows symlinks without opening anything.
        self.ensure_file_or_dir(rel, &shown, io_err)?;
        let resolved = self.dir.canonicalize(rel).map_err(io_err)?;
        if resolved != rel {
            self.check_read(&resolved).map_err(|_| {
                ToolError::Denied(format!(
                    "{shown} resolves to {}, which matches policy.paths.read_deny",
                    Self::display(&resolved)
                ))
            })?;
        }
        let meta = self.dir.metadata(&resolved).map_err(io_err)?;
        if meta.is_dir() {
            return Err(ToolError::InvalidInput(format!(
                "{shown} is a directory; use glob to list it"
            )));
        }
        if !meta.is_file() {
            return Err(ToolError::InvalidInput(format!(
                "{shown} is not a regular file"
            )));
        }
        Ok(resolved)
    }

    /// Reads a text file. Refuses denied paths (checked on the path as given *and* on the symlink-resolved
    /// path, so `notes.txt -> .env` is denied too), anything but regular files (a FIFO would block),
    /// oversized and binary files.
    pub fn read_text(&self, rel: &Path) -> Result<String, ToolError> {
        let shown = Self::display(rel);
        let io_err = |e: io::Error| match e.kind() {
            io::ErrorKind::NotFound => ToolError::NotFound(shown.clone()),
            _ => io_error(&shown, e),
        };
        let resolved = self.resolve_readable_file(rel)?;
        // Opening the resolved path reads exactly what was checked, unless the tree changes in between;
        // cap-std still keeps that inside the workspace.
        let file = self.dir.open(&resolved).map_err(io_err)?;
        let meta = file.metadata().map_err(io_err)?;
        if !meta.is_file() {
            return Err(ToolError::InvalidInput(format!(
                "{shown} is not a regular file"
            )));
        }
        if meta.len() > MAX_FILE_BYTES {
            return Err(ToolError::InvalidInput(format!(
                "{shown} is {} bytes; files over {MAX_FILE_BYTES} bytes are not read",
                meta.len()
            )));
        }
        let mut bytes = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
        file.take(MAX_FILE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(io_err)?;
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(ToolError::InvalidInput(format!(
                "{shown} grew past {MAX_FILE_BYTES} bytes while reading; files over {MAX_FILE_BYTES} bytes are not read"
            )));
        }
        if is_binary(&bytes) {
            return Err(ToolError::InvalidInput(format!(
                "{shown} looks like a binary file"
            )));
        }
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// A hash of what the file `rel` holds now, to tell whether something changed it; `None` when it can't be
    /// read (see [`Workspace::read_text`]).
    pub fn fingerprint(&self, rel: &Path) -> Option<String> {
        let resolved = self.resolve_readable_file(rel).ok()?;
        let bytes = nofollow::read(&self.dir, &resolved, MAX_FILE_BYTES).ok()?;
        Some(smith_util::sha256_hex(&bytes))
    }

    /// A directory to walk, checked to be inside the workspace after resolving symlinks.
    pub fn walk_base(&self, rel: &Path) -> Result<PathBuf, ToolError> {
        let shown = Self::display(rel);
        self.check_read(rel)?;
        if rel.components().any(|c| c.as_os_str() == ".git") {
            return Err(ToolError::Denied(format!(
                "{shown} is inside .git, which search tools skip"
            )));
        }
        let abs = dunce::canonicalize(self.absolute(rel)).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => ToolError::NotFound(shown.clone()),
            _ => ToolError::Io(format!("{shown}: {e}")),
        })?;
        let Ok(canon_rel) = abs.strip_prefix(&self.root) else {
            return Err(outside(&shown));
        };
        self.check_read(canon_rel)?;
        if canon_rel.components().any(|c| c.as_os_str() == ".git") {
            return Err(ToolError::Denied(format!(
                "{shown} resolves into .git, which search tools skip"
            )));
        }
        Ok(abs)
    }

    /// Walks files under `base` (absolute, from [`Workspace::walk_base`]) honouring .gitignore, skipping `.git`,
    /// `read_deny` entries and symlinks. Returns sorted relative paths.
    pub fn walk_files(&self, base: &Path) -> Vec<PathBuf> {
        let guard = self.guard.clone();
        let mut files: Vec<PathBuf> = ignore::WalkBuilder::new(base)
            .hidden(false)
            .follow_links(false)
            .require_git(false)
            .filter_entry(move |e| e.file_name() != ".git" && !guard.is_read_denied(e.path()))
            .build()
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
            .filter_map(|e| {
                e.path()
                    .strip_prefix(&self.root)
                    .ok()
                    .map(Path::to_path_buf)
            })
            .collect();
        files.sort();
        files
    }
}

/// cap-std reports a path that leads out of the workspace (through `..` or a symlink) as PermissionDenied.
fn io_error(shown: &str, e: io::Error) -> ToolError {
    if e.kind() == io::ErrorKind::PermissionDenied {
        ToolError::Denied(format!("{shown}: {e} (it may lead outside the workspace)"))
    } else {
        ToolError::Io(format!("{shown}: {e}"))
    }
}

fn content_hash(text: &str) -> u64 {
    let mut h = DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

fn outside(input: &str) -> ToolError {
    ToolError::Denied(format!("{input} is outside the workspace"))
}

fn is_binary(bytes: &[u8]) -> bool {
    bytes.iter().take(8192).any(|&b| b == 0)
}
