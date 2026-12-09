//! The workspace root and capability-based access to it.

use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

use cap_std::fs::Dir;
use smith_policy::PathGuard;

use crate::ToolError;

/// Files larger than this are refused by `read_file` and skipped by `grep`.
pub const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;

/// The directory the agent works in. All built-in file access goes through a `cap_std::fs::Dir`, so `..`,
/// absolute paths and symlinks cannot reach outside it, plus the read/write deny globs from policy.
#[derive(Debug)]
pub struct Workspace {
    root: PathBuf,
    dir: Dir,
    guard: PathGuard,
}

impl Workspace {
    pub fn open(root: &Path, guard: PathGuard) -> io::Result<Self> {
        let root = root.canonicalize()?;
        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority())?;
        Ok(Self { root, dir, guard })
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

    /// Whether `rel` is a regular file (following symlinks, which cannot leave the workspace).
    pub fn is_file(&self, rel: &Path) -> bool {
        self.dir.metadata(rel).is_ok_and(|m| m.is_file())
    }

    /// Reads a text file. Refuses denied paths (checked on the path as given *and* on the symlink-resolved
    /// path, so `notes.txt -> .env` is denied too), anything but regular files (a FIFO would block),
    /// oversized and binary files.
    pub fn read_text(&self, rel: &Path) -> Result<String, ToolError> {
        self.check_read(rel)?;
        let shown = Self::display(rel);
        let io_err = |e: io::Error| match e.kind() {
            io::ErrorKind::NotFound => ToolError::NotFound(shown.clone()),
            _ => ToolError::Io(format!("{shown}: {e}")),
        };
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
        file.take(MAX_FILE_BYTES)
            .read_to_end(&mut bytes)
            .map_err(io_err)?;
        if is_binary(&bytes) {
            return Err(ToolError::InvalidInput(format!(
                "{shown} looks like a binary file"
            )));
        }
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// A directory to walk, checked to be inside the workspace after resolving symlinks.
    pub fn walk_base(&self, rel: &Path) -> Result<PathBuf, ToolError> {
        let shown = Self::display(rel);
        let abs = self
            .absolute(rel)
            .canonicalize()
            .map_err(|e| match e.kind() {
                io::ErrorKind::NotFound => ToolError::NotFound(shown.clone()),
                _ => ToolError::Io(format!("{shown}: {e}")),
            })?;
        if !abs.starts_with(&self.root) {
            return Err(outside(&shown));
        }
        Ok(abs)
    }

    /// Walks files under `base` (absolute, from [`Workspace::walk_base`]) honouring .gitignore, skipping `.git`
    /// and symlinks. Returns sorted relative paths.
    pub fn walk_files(&self, base: &Path) -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = ignore::WalkBuilder::new(base)
            .hidden(false)
            .follow_links(false)
            .require_git(false)
            .filter_entry(|e| e.file_name() != ".git")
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

fn outside(input: &str) -> ToolError {
    ToolError::Denied(format!("{input} is outside the workspace"))
}

fn is_binary(bytes: &[u8]) -> bool {
    bytes.iter().take(8192).any(|&b| b == 0)
}
