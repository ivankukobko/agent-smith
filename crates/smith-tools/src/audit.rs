//! The audit log: an append-only JSON-lines record of every tool call the agent asked for, what the policy and
//! the user decided, and how the call ended.
//!
//! Layout: `<state dir>/audit/<workspace key>.jsonl`, one file per workspace (the key is the same hash of the
//! canonical root that names its checkpoints). The file is created `0600`, its directory `0700`. Long strings in
//! tool inputs (file contents, replacement text) are recorded as their length and hash, not their text, so the
//! log doesn't become a second copy of the code or of anything secret the model typed.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::checkpoint::workspace_key;

/// Strings in a tool input longer than this are replaced by `"<N chars, sha256:…>"`.
const MAX_INPUT_STRING: usize = 512;
/// The start of an error message kept in a `result` entry.
const MAX_ERROR_CHARS: usize = 300;

/// One line of the log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuditEntry {
    pub ts_unix_ms: u64,
    /// The `smith` process's session (one per `smith exec`, one per ACP session).
    pub session: String,
    /// The tool call's id from the model.
    pub call: String,
    pub tool: String,
    #[serde(flatten)]
    pub event: AuditEvent,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum AuditEvent {
    /// The policy's verdict, before the call runs (or doesn't).
    Decision {
        input: Value,
        /// `allow`, `ask` or `deny`.
        decision: String,
        reason: String,
        /// For `ask`: whether the user approved.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        approved: Option<bool>,
        /// The workspace's level, when it isn't `standard`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        level: Option<String>,
    },
    /// How a call that ran ended.
    Result {
        ok: bool,
        duration_ms: u64,
        output_bytes: usize,
        /// The start of the error, for failed calls.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
}

/// Appends entries for one session to its workspace's log.
#[derive(Debug)]
pub struct AuditLog {
    path: PathBuf,
    session: String,
    file: Mutex<Option<File>>,
}

impl AuditLog {
    /// The log of the workspace at `root` (canonical) under `state_dir`, for a new session.
    pub fn new(state_dir: &Path, root: &Path) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let started = smith_util::now_millis();
        Self {
            path: Self::path_for(state_dir, root),
            session: format!(
                "{started:x}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ),
            file: Mutex::new(None),
        }
    }

    /// Where the log of the workspace at `root` lives.
    pub fn path_for(state_dir: &Path, root: &Path) -> PathBuf {
        state_dir
            .join("audit")
            .join(format!("{}.jsonl", workspace_key(root)))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn session(&self) -> &str {
        &self.session
    }

    /// Appends one event. A failure means the record is lost; callers refuse to run the call then.
    pub fn record(&self, call: &str, tool: &str, event: AuditEvent) -> io::Result<()> {
        let event = match event {
            AuditEvent::Decision {
                input,
                decision,
                reason,
                approved,
                level,
            } => AuditEvent::Decision {
                input: redact(input),
                decision,
                reason,
                approved,
                level,
            },
            other => other,
        };
        let entry = AuditEntry {
            ts_unix_ms: smith_util::now_millis_u64(),
            session: self.session.clone(),
            call: call.to_owned(),
            tool: tool.to_owned(),
            event,
        };
        let mut line = serde_json::to_vec(&entry).map_err(io::Error::other)?;
        line.push(b'\n');
        let mut file = self.file.lock().unwrap_or_else(|e| e.into_inner());
        if file.is_none() {
            *file = Some(open_append(&self.path)?);
        }
        let f = file.as_mut().expect("opened above");
        // One write per line: with O_APPEND, concurrent sessions don't interleave within a line.
        f.write_all(&line)?;
        f.flush()?;
        f.sync_data()
    }

    /// The last `n` entries of a log file, oldest first. Lines that don't parse are skipped.
    pub fn tail(path: &Path, n: usize) -> io::Result<Vec<AuditEntry>> {
        if n == 0 {
            return Ok(Vec::new());
        }
        let file = match File::open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut all = std::collections::VecDeque::with_capacity(n.min(4096));
        for line in BufReader::new(file).lines() {
            let Ok(entry) = serde_json::from_str::<AuditEntry>(&line?) else {
                continue;
            };
            if all.len() == n {
                all.pop_front();
            }
            all.push_back(entry);
        }
        Ok(all.into())
    }
}

/// The start of an error message, for a `result` entry.
pub fn error_head(message: &str) -> String {
    smith_util::truncate_chars(message, MAX_ERROR_CHARS)
}

fn open_append(path: &Path) -> io::Result<File> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        }
    }
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

/// Keys whose string values are always hashed regardless of length (file contents, edits, credentials).
fn is_sensitive_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "content" | "old_string" | "new_string" | "authorization" | "cookie" | "cookies"
    ) || lower.contains("password")
        || lower.contains("secret")
        || lower.contains("token")
        || lower.contains("api_key")
        || lower.contains("apikey")
}

fn hash_string(s: &str) -> Value {
    let hex = &smith_util::sha256_hex(s.as_bytes())[..16];
    Value::String(format!("<{} chars, sha256:{hex}…>", s.chars().count()))
}

/// Every string in `value`, however deep, as its length and hash.
fn hash_strings(value: Value) -> Value {
    match value {
        Value::String(s) => hash_string(&s),
        Value::Array(items) => Value::Array(items.into_iter().map(hash_strings).collect()),
        Value::Object(map) => {
            Value::Object(map.into_iter().map(|(k, v)| (k, hash_strings(v))).collect())
        }
        other => other,
    }
}

/// Long strings and sensitive fields become their length and hash, recursively.
fn redact(value: Value) -> Value {
    match value {
        Value::String(s) if s.chars().count() > MAX_INPUT_STRING => hash_string(&s),
        Value::Array(items) => Value::Array(items.into_iter().map(redact).collect()),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(k, v)| {
                    let v = match v {
                        v if is_sensitive_key(&k) => hash_strings(v),
                        other => redact(other),
                    };
                    (k, v)
                })
                .collect(),
        ),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn entries_round_trip_and_long_strings_are_hashed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log = AuditLog::new(dir.path(), Path::new("/work/project"));
        let long = "x".repeat(MAX_INPUT_STRING + 1);
        log.record(
            "c1",
            "write_file",
            AuditEvent::Decision {
                input: json!({"path": "a.txt", "content": long}),
                decision: "ask".into(),
                reason: "auto-edit".into(),
                approved: Some(true),
                level: None,
            },
        )
        .expect("record");
        log.record(
            "c1",
            "write_file",
            AuditEvent::Result {
                ok: true,
                duration_ms: 3,
                output_bytes: 20,
                error: None,
            },
        )
        .expect("record");

        let entries = AuditLog::tail(log.path(), 10).expect("tail");
        assert_eq!(entries.len(), 2);
        let AuditEvent::Decision {
            input, approved, ..
        } = &entries[0].event
        else {
            panic!("{entries:?}");
        };
        assert_eq!(input["path"], "a.txt");
        let content = input["content"].as_str().expect("string");
        assert!(content.starts_with("<513 chars, sha256:"), "{content}");
        assert_eq!(*approved, Some(true));
        assert_eq!(entries[1].session, log.session());
        assert_eq!(AuditLog::tail(log.path(), 1).expect("tail").len(), 1);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(log.path()).expect("meta").permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn a_missing_log_is_empty() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(
            AuditLog::tail(&dir.path().join("none.jsonl"), 5)
                .expect("tail")
                .is_empty()
        );
    }

    #[test]
    fn everything_under_a_sensitive_key_is_hashed() {
        let shown = redact(json!({
            "password": ["hunter2", {"old": "hunter1"}],
            "path": ["a.txt"],
        }))
        .to_string();
        assert!(!shown.contains("hunter"), "{shown}");
        assert!(shown.contains("a.txt"), "{shown}");
    }
}
