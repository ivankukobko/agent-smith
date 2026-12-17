//! One edit lock per workspace folder in this process.
//!
//! Chats on one workspace take turns changing files (see `Session::sibling`). A chat opened with `/open`, or an
//! ACP session for a folder another one already has, is built from scratch, so without this it would get a lock
//! of its own and two chats could change the same folder at once.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, Weak};

type Lock = Arc<tokio::sync::Mutex<()>>;

static LOCKS: Mutex<Option<HashMap<PathBuf, Weak<tokio::sync::Mutex<()>>>>> = Mutex::new(None);

/// The edit lock of the workspace at `root`: the same one for as long as any session holds it. Chats in
/// different folders, including a worktree and its main checkout, don't share one.
pub(crate) fn for_root(root: &Path) -> Lock {
    let root = dunce::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut guard = LOCKS.lock().unwrap_or_else(PoisonError::into_inner);
    let locks = guard.get_or_insert_with(HashMap::new);
    locks.retain(|_, lock| lock.strong_count() > 0);
    if let Some(lock) = locks.get(&root).and_then(Weak::upgrade) {
        return lock;
    }
    let lock = Lock::default();
    locks.insert(root, Arc::downgrade(&lock));
    lock
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_has_one_lock_and_each_folder_its_own() {
        let a = tempfile::tempdir().expect("tempdir a");
        let b = tempfile::tempdir().expect("tempdir b");
        let first = for_root(a.path());
        assert!(Arc::ptr_eq(&first, &for_root(a.path())));
        assert!(!Arc::ptr_eq(&first, &for_root(b.path())));
    }

    #[test]
    fn the_same_folder_by_another_path_is_the_same_lock() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(dir.path().join("sub")).expect("subdir");
        let direct = for_root(dir.path());
        let roundabout = for_root(&dir.path().join("sub").join(".."));
        assert!(Arc::ptr_eq(&direct, &roundabout));
    }

    #[test]
    fn a_lock_nobody_holds_is_replaced() {
        let dir = tempfile::tempdir().expect("tempdir");
        let weak = Arc::downgrade(&for_root(dir.path()));
        assert!(weak.upgrade().is_none());
        assert!(Arc::strong_count(&for_root(dir.path())) == 1);
    }
}
