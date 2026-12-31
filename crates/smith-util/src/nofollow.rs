//! Opening files below a directory without following symlinks. Code in the `smith` process reads the workspace
//! outside the sandbox, and a command left running there can swap a file or folder for a symlink (or a FIFO) at
//! any moment, so a path is walked one part at a time and what was opened must be what was checked.

use std::io::{self, Read};
use std::path::{Component, Path};

pub use cap_std::fs::Dir;
use cap_std::fs::{File, Metadata, OpenOptions};

/// Opens the directory `path` itself (its symlinks are followed: the caller chose it) to read below it.
pub fn open_root(path: &Path) -> io::Result<Dir> {
    Dir::open_ambient_dir(path, cap_std::ambient_authority())
}

/// Opens the directory `rel` under `root`, refusing a symlink in any part of it.
pub fn open_dir(root: &Dir, rel: &Path) -> io::Result<Dir> {
    walk(root, &parts(rel)?)
}

/// Opens the regular file `rel` under `root`, refusing a symlink in any part of it.
pub fn open_file(root: &Dir, rel: &Path) -> io::Result<File> {
    let parts = parts(rel)?;
    let Some((name, dirs)) = parts.split_last() else {
        return Err(refused("no file name"));
    };
    let dir = walk(root, dirs)?;
    let seen = dir.symlink_metadata(name)?;
    if !seen.is_file() {
        return Err(refused("not a regular file"));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    // A file swapped for a FIFO after the check would block the open forever; one swapped for a symlink is refused
    // by the open itself, before the comparison below.
    #[cfg(unix)]
    cap_std::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK | libc::O_NOFOLLOW);
    let file = dir.open_with(name, &options)?;
    same_file(&seen, &file.metadata()?)?;
    Ok(file)
}

/// The content of the regular file `rel` under `root`, following no symlink. More than `max` bytes is an error
/// of kind [`io::ErrorKind::FileTooLarge`], and no more than that is ever read.
pub fn read(root: &Dir, rel: &Path, max: u64) -> io::Result<Vec<u8>> {
    let too_large = || {
        io::Error::new(
            io::ErrorKind::FileTooLarge,
            format!("larger than {} KiB", max / 1024),
        )
    };
    let file = open_file(root, rel)?;
    let len = file.metadata()?.len();
    if len > max {
        return Err(too_large());
    }
    let mut bytes = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
    file.take(max.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err(too_large());
    }
    Ok(bytes)
}

fn refused(what: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!("{what} (symlinks are not followed here)"),
    )
}

fn parts(rel: &Path) -> io::Result<Vec<&std::ffi::OsStr>> {
    let mut parts = Vec::new();
    for part in rel.components() {
        match part {
            Component::Normal(part) => parts.push(part),
            Component::CurDir => {}
            _ => return Err(refused("not a plain relative path")),
        }
    }
    Ok(parts)
}

fn walk(root: &Dir, dirs: &[&std::ffi::OsStr]) -> io::Result<Dir> {
    let mut dir = root.try_clone()?;
    for part in dirs {
        let seen = dir.symlink_metadata(part)?;
        if !seen.is_dir() {
            return Err(refused("a part of the path is not a folder"));
        }
        let next = dir.open_dir(part)?;
        same_file(&seen, &next.dir_metadata()?)?;
        dir = next;
    }
    Ok(dir)
}

/// Whether what was opened is what was checked before: a symlink swapped in between (which the open would
/// follow) is a different file. Without a sandbox (Windows) a command can read any file itself, so there is
/// nothing for this to protect.
fn same_file(seen: &Metadata, opened: &Metadata) -> io::Result<()> {
    #[cfg(unix)]
    {
        use cap_std::fs::MetadataExt;
        if (seen.dev(), seen.ino()) != (opened.dev(), opened.ino()) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "the file changed while it was being opened",
            ));
        }
    }
    #[cfg(not(unix))]
    let _ = (seen, opened);
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    #[test]
    fn reads_plain_files_only() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("ws");
        fs::create_dir_all(root.join("sub")).expect("mkdir");
        fs::create_dir_all(tmp.path().join("out")).expect("mkdir");
        fs::write(tmp.path().join("out/secret"), "secret").expect("write");
        fs::write(root.join("sub/a"), "hello").expect("write");
        symlink(tmp.path().join("out/secret"), root.join("link")).expect("link");
        symlink(root.join("sub/a"), root.join("inner")).expect("link");
        symlink(tmp.path().join("out"), root.join("dir")).expect("link");
        let dir = open_root(&root).expect("open");
        let get = |p: &str, max| read(&dir, Path::new(p), max);

        assert_eq!(get("sub/a", 5).expect("read"), b"hello");
        assert_eq!(get("./sub/a", 5).expect("read"), b"hello");
        assert_eq!(
            get("sub/a", 4).expect_err("too large").kind(),
            io::ErrorKind::FileTooLarge
        );
        for refused in ["link", "inner", "dir/secret", "../out/secret", "sub", ""] {
            assert_eq!(
                get(refused, 100).expect_err(refused).kind(),
                io::ErrorKind::PermissionDenied,
                "{refused}"
            );
        }
        assert_eq!(
            get("none", 100).expect_err("absent").kind(),
            io::ErrorKind::NotFound
        );
        assert!(open_dir(&dir, Path::new("sub")).is_ok());
        assert!(open_dir(&dir, Path::new("dir")).is_err());
    }
}
