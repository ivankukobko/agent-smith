//! The shell tool on Windows: commands go to cmd.exe as written.
#![cfg(windows)]

use std::sync::Arc;

use serde_json::json;
use smith_config::PathRules;
use smith_policy::PathGuard;
use smith_tools::{Shell, Tool, Workspace};

/// Quotes in a command reach cmd.exe intact (the C runtime's argument escaping would break them).
#[tokio::test]
async fn quoted_commands_work_in_cmd_exe() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = dunce::canonicalize(tmp.path()).expect("canonical");
    let guard = PathGuard::new(&PathRules::default(), None).expect("guard");
    let ws = Arc::new(Workspace::open(&root, guard).expect("workspace"));
    let out = Shell::detect(None)
        .call(ws, json!({"command": "echo hi> \"a b.txt\""}))
        .await
        .expect("ran");
    assert!(out.ends_with("[exit code 0]"), "{out}");
    assert!(root.join("a b.txt").is_file(), "{out}");
}
