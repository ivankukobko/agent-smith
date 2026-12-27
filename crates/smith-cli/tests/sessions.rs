//! `smith sessions`: listing and deleting saved conversations, across workspaces.

use std::path::Path;
use std::process::{Command, Output};

use smith_core::SessionStore;
use smith_providers::Message;

/// Saves a one-prompt conversation `id` in the workspace `workspace` under `state`.
fn save(state: &Path, workspace: &Path, id: &str, prompt: &str) {
    let store = SessionStore::new(state, workspace, 50);
    store
        .save(
            id,
            1_000,
            "fake/m",
            &[Message::user_text(prompt)],
            &[],
            None,
        )
        .expect("save");
}

fn smith(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_smith"))
        .args(args)
        .current_dir(home)
        .env("AGENT_SMITH_STATE_DIR", home.join("state"))
        .env("AGENT_SMITH_CONFIG_DIR", home)
        .env_remove("AGENT_SMITH_MODEL")
        .env_remove("AGENT_SMITH_APPROVAL")
        .output()
        .expect("run smith")
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn sessions_lists_every_workspace_and_deletes_by_id() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path();
    let state = home.join("state");
    save(&state, &home.join("one"), "1-aaaa", "first prompt");
    save(&state, &home.join("two"), "2-bbbb", "second prompt");

    let list = smith(home, &["sessions", "list"]);
    assert!(list.status.success(), "{}", text(&list));
    let shown = text(&list);
    let lines: Vec<&str> = shown.lines().collect();
    assert_eq!(lines.len(), 2, "{shown}");
    assert!(lines.iter().any(|l| l.starts_with("1-aaaa ")), "{shown}");
    assert!(lines.iter().any(|l| l.starts_with("2-bbbb ")), "{shown}");
    assert!(lines.iter().any(|l| l.contains("first prompt")), "{shown}");

    let deleted = smith(home, &["sessions", "delete", "1-aaaa"]);
    assert!(deleted.status.success(), "{}", text(&deleted));
    assert_eq!(text(&deleted).trim(), "deleted 1-aaaa");

    let after = text(&smith(home, &["sessions", "list"]));
    assert!(!after.contains("1-aaaa"), "{after}");
    assert!(
        after.contains("2-bbbb"),
        "the other conversation stays: {after}"
    );

    let again = smith(home, &["sessions", "delete", "1-aaaa"]);
    assert_eq!(again.status.code(), Some(1), "a missing id fails");
    assert_eq!(text(&again).trim(), "no saved conversation 1-aaaa");

    let bad = smith(home, &["sessions", "delete", "../escape"]);
    assert!(!bad.status.success(), "a path is not an id: {}", text(&bad));
}

#[test]
fn sessions_list_says_when_there_are_none() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let out = text(&smith(tmp.path(), &["sessions", "list"]));
    assert!(out.starts_with("no saved conversations"), "{out}");
}
