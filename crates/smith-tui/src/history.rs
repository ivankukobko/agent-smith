//! Persistent prompt history stored as JSONL under the user's state directory (mode 0600 on Unix, never
//! following symlinks).

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

/// Most prompts kept on disk.
pub const MAX_HISTORY: usize = 500;
/// Largest history file read on startup (2 MiB).
const MAX_READ_BYTES: u64 = 2 * 1024 * 1024;

/// Loads prompt history from `path` (oldest first). Missing, unreadable or symlinked files return an empty list.
pub fn load(path: &Path) -> Vec<String> {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return Vec::new();
    };
    if !meta.file_type().is_file() || meta.len() > MAX_READ_BYTES {
        return Vec::new();
    }
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut entries: Vec<String> = text
        .lines()
        .filter_map(|line| serde_json::from_str::<String>(line).ok())
        .filter(|s| !s.trim().is_empty())
        .collect();
    if entries.len() > MAX_HISTORY {
        let drop = entries.len() - MAX_HISTORY;
        entries.drain(..drop);
    }
    entries
}

/// Appends `prompt` to `path` (skipping consecutive duplicates and trimming when the file grows past
/// [`MAX_HISTORY`]). Refuses to write through a symlink.
pub fn append(path: &Path, prompt: &str) -> std::io::Result<()> {
    let prompt = prompt.trim();
    if prompt.is_empty() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    if let Ok(meta) = fs::symlink_metadata(path)
        && !meta.file_type().is_file()
    {
        return Err(std::io::Error::other(
            "refusing to write history to a non-regular file",
        ));
    }
    let mut entries = load(path);
    if entries.last().is_some_and(|last| last == prompt) {
        return Ok(());
    }
    entries.push(prompt.to_owned());
    if entries.len() > MAX_HISTORY {
        let drop = entries.len() - MAX_HISTORY;
        entries.drain(..drop);
    }
    let mut buf = String::new();
    for entry in &entries {
        if let Ok(line) = serde_json::to_string(entry) {
            buf.push_str(&line);
            buf.push('\n');
        }
    }
    write_private(path, buf.as_bytes())
}

fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = opts.open(path)?;
    file.write_all(bytes)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_multiline_prompts_and_deduplicates() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("history.jsonl");
        append(&path, "first prompt").expect("append 1");
        append(&path, "first prompt").expect("dedup");
        append(&path, "line one\nline two").expect("append multiline");
        assert_eq!(load(&path), ["first prompt", "line one\nline two"]);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlinks() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("target");
        fs::write(&target, "secret").expect("write");
        let link = dir.path().join("history.jsonl");
        std::os::unix::fs::symlink(&target, &link).expect("symlink");
        assert!(append(&link, "hello").is_err());
        assert!(load(&link).is_empty());
        assert_eq!(fs::read_to_string(&target).expect("read"), "secret");
    }
}
