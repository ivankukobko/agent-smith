//! Saved conversations, so a session can be picked up later (`/resume`, `smith --continue`).
//!
//! One JSON file per conversation under `<state>/sessions/<workspace key>/`, rewritten after each prompt (context
//! management rewrites old messages, so appending wouldn't do). Transcripts hold whatever the model read, secrets
//! included: the directory is 0700 and the files 0600 on Unix, and only the newest `keep` per workspace stay.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use smith_providers::{ContentBlock, Message, Role};

/// The saved-file format this build writes and reads.
pub const SESSION_FILE_VERSION: u32 = 1;

/// Characters of the first prompt kept as a conversation's title.
const TITLE_CHARS: usize = 80;

/// A saved conversation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedSession {
    pub version: u32,
    pub id: String,
    pub workspace: PathBuf,
    /// The model last used, as `provider/model`.
    pub model: String,
    /// Unix seconds.
    pub created: u64,
    pub updated: u64,
    /// The first prompt, shortened.
    pub title: String,
    pub messages: Vec<Message>,
    /// Where each prompt starts, for rewinding (absent in files saved before rewind existed).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub marks: Vec<crate::PromptMark>,
    /// What was being sent in place of the start of the conversation (see [`crate::ContextView`]), so a resumed
    /// session sends the same and a local server can reuse what it computed. Older files have none, and older
    /// versions of smith ignore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<crate::ContextView>,
}

/// A saved conversation without its messages, for listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionInfo {
    pub id: String,
    /// The workspace it was in.
    pub workspace: PathBuf,
    pub title: String,
    pub model: String,
    pub updated: u64,
    /// Prompts the user sent.
    pub prompts: usize,
}

/// The saved conversations of one workspace.
#[derive(Debug, Clone)]
pub struct SessionStore {
    dir: PathBuf,
    workspace: PathBuf,
    keep: usize,
}

impl SessionStore {
    /// The store for `workspace` (a canonical root) under `state_dir`, keeping the newest `keep` conversations.
    pub fn new(state_dir: &Path, workspace: &Path, keep: usize) -> Self {
        Self {
            dir: state_dir
                .join("sessions")
                .join(smith_tools::workspace_key(workspace)),
            workspace: workspace.to_owned(),
            keep: keep.max(1),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// A new conversation id: the time it started, plus a salt and counter so two started at once don't collide.
    pub fn new_id() -> String {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        let salt =
            (now.subsec_nanos() ^ std::process::id().rotate_left(16) ^ (seq as u32)) & 0xffff;
        format!("{}-{salt:04x}-{seq:x}", now.as_secs())
    }

    /// Saves the conversation `id` (created at `created`) with `messages`, then drops the oldest beyond `keep`.
    /// Does nothing for an empty conversation.
    pub fn save(
        &self,
        id: &str,
        created: u64,
        model: &str,
        messages: &[Message],
        marks: &[crate::PromptMark],
        view: Option<&crate::ContextView>,
    ) -> io::Result<()> {
        static NEXT_TMP: AtomicU64 = AtomicU64::new(0);
        let path = self.path(id)?;
        if messages.is_empty() {
            return Ok(());
        }
        let saved = SavedSession {
            version: SESSION_FILE_VERSION,
            id: id.to_owned(),
            workspace: self.workspace.clone(),
            model: model.to_owned(),
            created,
            updated: unix_now(),
            title: title_of(messages),
            messages: messages.to_vec(),
            marks: marks.to_vec(),
            view: view.cloned(),
        };
        let json = serde_json::to_vec(&saved).map_err(io::Error::other)?;
        self.make_dir()?;
        let tmp = self.dir.join(format!(
            ".{id}.{}.{}.tmp",
            std::process::id(),
            NEXT_TMP.fetch_add(1, Ordering::Relaxed)
        ));
        let written = (|| -> io::Result<()> {
            let mut file = private_new_file(&tmp)?;
            file.write_all(&json)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp, &path)
        })();
        if let Err(e) = written {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
        self.prune(id);
        Ok(())
    }

    /// The saved conversation `id`.
    pub fn load(&self, id: &str) -> io::Result<SavedSession> {
        let text = fs::read(self.path(id)?)?;
        let saved: SavedSession = serde_json::from_slice(&text).map_err(io::Error::other)?;
        if saved.version > SESSION_FILE_VERSION {
            return Err(io::Error::other(format!(
                "saved by a newer smith (format {}; this one reads {SESSION_FILE_VERSION})",
                saved.version
            )));
        }
        Ok(saved)
    }

    /// This workspace's saved conversations, newest first. Unreadable files are skipped.
    pub fn list(&self) -> Vec<SessionInfo> {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut all: Vec<SessionInfo> = entries
            .filter_map(Result::ok)
            .filter_map(|e| {
                let name = e.file_name().into_string().ok()?;
                let id = name.strip_suffix(".json")?;
                let saved = self.load(id).ok()?;
                Some(SessionInfo {
                    prompts: saved.messages.iter().filter(|m| is_prompt(m)).count(),
                    id: saved.id,
                    workspace: saved.workspace,
                    title: saved.title,
                    model: saved.model,
                    updated: saved.updated,
                })
            })
            .collect();
        all.sort_by(|a, b| b.updated.cmp(&a.updated).then_with(|| b.id.cmp(&a.id)));
        all
    }

    /// The newest saved conversation, if any.
    pub fn latest(&self) -> Option<SessionInfo> {
        self.list().into_iter().next()
    }

    /// Deletes the saved conversation `id`: `false` if there was none.
    pub fn delete(&self, id: &str) -> io::Result<bool> {
        match fs::remove_file(self.path(id)?) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// The stores of every workspace with saved conversations under `state_dir`.
    fn every(state_dir: &Path) -> Vec<Self> {
        let Ok(entries) = fs::read_dir(state_dir.join("sessions")) else {
            return Vec::new();
        };
        entries
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| Self {
                dir: e.path(),
                workspace: PathBuf::new(),
                keep: usize::MAX,
            })
            .collect()
    }

    /// The saved conversations of every workspace under `state_dir`, newest first.
    pub fn list_everywhere(state_dir: &Path) -> Vec<SessionInfo> {
        let mut all: Vec<SessionInfo> =
            Self::every(state_dir).iter().flat_map(Self::list).collect();
        all.sort_by(|a, b| b.updated.cmp(&a.updated).then_with(|| b.id.cmp(&a.id)));
        all
    }

    /// Deletes the saved conversation `id`, whichever workspace it's in: `false` if there was none.
    pub fn delete_everywhere(state_dir: &Path, id: &str) -> io::Result<bool> {
        let mut deleted = false;
        for store in Self::every(state_dir) {
            deleted |= store.delete(id)?;
        }
        Ok(deleted)
    }

    fn path(&self, id: &str) -> io::Result<PathBuf> {
        let valid = !id.is_empty()
            && id.len() <= 64
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if !valid {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{id:?} isn't a session id"),
            ));
        }
        Ok(self.dir.join(format!("{id}.json")))
    }

    fn make_dir(&self) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Some(sessions) = self.dir.parent() {
                fs::set_permissions(sessions, fs::Permissions::from_mode(0o700))?;
            }
            fs::set_permissions(&self.dir, fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    }

    /// Removes the oldest conversations beyond `keep`, never `current`, using file metadata and
    /// filenames rather than deserializing every session file on disk.
    fn prune(&self, current: &str) {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        let mut files: Vec<(SystemTime, String, PathBuf)> = entries
            .filter_map(Result::ok)
            .filter_map(|e| {
                let name = e.file_name().into_string().ok()?;
                let id = name.strip_suffix(".json")?.to_owned();
                let modified = e
                    .metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(UNIX_EPOCH);
                Some((modified, id, e.path()))
            })
            .collect();
        files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
        for (_, id, path) in files.into_iter().skip(self.keep) {
            if id != current {
                let _ = fs::remove_file(path);
            }
        }
    }
}

pub fn unix_now() -> u64 {
    smith_util::now_secs()
}

/// A message the user typed (not one carrying tool results).
pub fn is_prompt(message: &Message) -> bool {
    message.role == Role::User
        && message
            .content
            .iter()
            .any(|b| matches!(b, ContentBlock::Text { .. }))
}

/// A conversation's title: its first prompt on one line, shortened.
pub fn title_of(messages: &[Message]) -> String {
    let first = messages
        .iter()
        .find(|m| is_prompt(m))
        .map(Message::text)
        .unwrap_or_default();
    let line = first.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut title = smith_util::truncate_chars(&line, TITLE_CHARS);
    if title.is_empty() {
        title = "(no prompt)".to_owned();
    }
    title
}

fn private_new_file(path: &Path) -> io::Result<fs::File> {
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn convo(prompt: &str) -> Vec<Message> {
        vec![
            Message::user_text(prompt),
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Text { text: "ok".into() }],
            },
        ]
    }

    #[test]
    fn saves_lists_loads_and_prunes() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let store = SessionStore::new(tmp.path(), Path::new("/repo"), 2);
        assert!(store.list().is_empty());
        store.save("1-a", 5, "m/x", &[], &[], None).expect("empty");
        assert!(store.list().is_empty(), "empty conversations aren't saved");

        let long = format!("fix   the\nbug {}", "x".repeat(100));
        store
            .save("1-a", 5, "m/x", &convo(&long), &[], None)
            .expect("save");
        let saved = store.load("1-a").expect("load");
        assert_eq!(saved.messages, convo(&long));
        assert_eq!(saved.created, 5);
        assert!(saved.title.starts_with("fix the bug xxx") && saved.title.ends_with('…'));
        assert_eq!(saved.title.chars().count(), TITLE_CHARS + 1);

        store
            .save("2-b", 6, "m/y", &convo("second"), &[], None)
            .expect("save");
        store
            .save("3-c", 7, "m/y", &convo("third"), &[], None)
            .expect("save");
        let ids: Vec<String> = store.list().into_iter().map(|s| s.id).collect();
        assert_eq!(ids.len(), 2, "keep = 2: {ids:?}");
        assert!(ids.contains(&"3-c".to_owned()));
        assert_eq!(store.latest().map(|s| s.prompts), Some(1));

        assert!(store.load("../etc/passwd").is_err());
        assert!(store.save("a/b", 1, "m", &convo("x"), &[], None).is_err());
    }

    #[test]
    fn every_workspace_can_be_listed_and_deleted_from() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let a = SessionStore::new(tmp.path(), Path::new("/a"), 10);
        let b = SessionStore::new(tmp.path(), Path::new("/b"), 10);
        a.save("1-a", 1, "m", &convo("in a"), &[], None)
            .expect("save");
        b.save("2-b", 2, "m", &convo("in b"), &[], None)
            .expect("save");
        let all = SessionStore::list_everywhere(tmp.path());
        let found: Vec<(&str, &Path)> = all
            .iter()
            .map(|s| (s.id.as_str(), s.workspace.as_path()))
            .collect();
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(
            found.contains(&("1-a", Path::new("/a"))) && found.contains(&("2-b", Path::new("/b")))
        );

        assert!(SessionStore::delete_everywhere(tmp.path(), "2-b").expect("delete"));
        assert!(!SessionStore::delete_everywhere(tmp.path(), "2-b").expect("again"));
        assert!(b.list().is_empty() && a.list().len() == 1);
        assert!(SessionStore::delete_everywhere(tmp.path(), "../x").is_err());
        assert!(SessionStore::list_everywhere(&tmp.path().join("nothing")).is_empty());
    }

    #[test]
    fn prompt_marks_are_saved_and_older_files_still_load() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let store = SessionStore::new(tmp.path(), Path::new("/w"), 10);
        let mark = crate::PromptMark {
            text: "hi".into(),
            messages: 0,
            blocks: 0,
            checkpoints: vec!["123-1-0".into()],
        };
        store
            .save(
                "1-a",
                1,
                "m",
                &convo("hi"),
                std::slice::from_ref(&mark),
                None,
            )
            .expect("save");
        assert_eq!(store.load("1-a").expect("load").marks, [mark]);
        // Saved before rewind existed: no marks.
        let path = store.dir.join("1-a.json");
        let mut json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
        json.as_object_mut().expect("object").remove("marks");
        std::fs::write(&path, json.to_string()).expect("write");
        assert!(store.load("1-a").expect("load").marks.is_empty());
    }

    #[test]
    fn the_view_is_saved_and_older_files_have_none() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let store = SessionStore::new(tmp.path(), Path::new("/w"), 10);
        let messages = convo("hi");
        let view = crate::ContextView {
            sent: convo("summary"),
            upto: messages.len(),
            last_blocks: 1,
        };
        store
            .save("1-a", 1, "m", &messages, &[], Some(&view))
            .expect("save");
        let saved = store.load("1-a").expect("load");
        assert_eq!(saved.view, Some(view));
        assert_eq!(
            saved.version, 1,
            "older versions of smith can still read it"
        );
        store
            .save("1-a", 1, "m", &messages, &[], None)
            .expect("save");
        let text = std::fs::read_to_string(store.dir.join("1-a.json")).expect("read");
        assert!(!text.contains("\"view\""), "{text}");
        assert_eq!(store.load("1-a").expect("load").view, None);
    }

    #[cfg(unix)]
    #[test]
    fn files_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().expect("tempdir");
        let store = SessionStore::new(tmp.path(), Path::new("/repo"), 5);
        store
            .save("1-a", 1, "m", &convo("hi"), &[], None)
            .expect("save");
        let mode = |p: &Path| fs::metadata(p).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode(&store.dir().join("1-a.json")), 0o600);
        assert_eq!(mode(store.dir()), 0o700);
        assert_eq!(mode(&tmp.path().join("sessions")), 0o700);
    }

    #[test]
    fn ids_are_valid() {
        let id = SessionStore::new_id();
        let tmp = tempfile::tempdir().expect("tempdir");
        let store = SessionStore::new(tmp.path(), Path::new("/repo"), 5);
        assert!(store.path(&id).is_ok(), "{id}");
    }
}
