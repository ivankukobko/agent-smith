//! write_file, edit_file, the write rules and checkpoints.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};
use smith_config::PathRules;
use smith_policy::PathGuard;
use smith_tools::{CheckpointStore, EditFile, ReadFile, Tool, ToolError, Workspace, WriteFile};

struct Fx {
    #[cfg_attr(not(unix), expect(dead_code, reason = "read by the symlink tests"))]
    tmp: tempfile::TempDir,
    root: PathBuf,
    ws: Arc<Workspace>,
}

impl Fx {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("repo");
        put(
            &root,
            "src/main.rs",
            "fn main() {\n    println!(\"hi\");\n}\n",
        );
        put(&root, "dup.txt", "a\nx\nb\nx\n");
        put(&root, ".git/config", "[core]\n");
        put(&root, ".env", "KEY=1\n");
        put(tmp.path(), "outside/target.txt", "outside\n");
        let root = dunce::canonicalize(&root).expect("canonical");
        let state = tmp.path().join("state");
        let guard = PathGuard::new(&PathRules::default(), None).expect("guard");
        let ws = Workspace::open(&root, guard)
            .expect("workspace")
            .with_checkpoints(CheckpointStore::new(&state, &root));
        Self {
            tmp,
            root,
            ws: Arc::new(ws),
        }
    }

    fn text(&self, rel: &str) -> String {
        fs::read_to_string(self.root.join(rel)).expect("read")
    }

    async fn read(&self, path: &str) {
        ReadFile
            .call(self.ws.clone(), json!({ "path": path }))
            .await
            .expect("read_file");
    }

    async fn write(&self, path: &str, content: &str) -> Result<String, ToolError> {
        WriteFile
            .call(self.ws.clone(), json!({ "path": path, "content": content }))
            .await
    }

    async fn edit(&self, input: Value) -> Result<String, ToolError> {
        EditFile.call(self.ws.clone(), input).await
    }
}

fn put(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
    fs::write(p, text).expect("write");
}

#[tokio::test]
async fn edit_replaces_exactly_one_occurrence_after_a_read() {
    let fx = Fx::new();
    let input = json!({"path": "src/main.rs", "old_string": "\"hi\"", "new_string": "\"hello\""});
    let err = fx.edit(input.clone()).await.expect_err("unread file");
    assert!(
        err.to_string().contains("read src/main.rs with read_file"),
        "{err}"
    );
    // It says what counts as a read, so a model that found the line with grep doesn't guess again.
    assert!(
        err.to_string().contains("grep and glob don't count"),
        "{err}"
    );

    // As the error says, reading only the lines being changed is enough.
    ReadFile
        .call(
            fx.ws.clone(),
            json!({"path": "src/main.rs", "offset": 2, "limit": 1}),
        )
        .await
        .expect("read one line");
    let out = fx.edit(input).await.expect("edit");
    assert!(out.contains("replaced 1 occurrence (line 2)"), "{out}");
    assert_eq!(
        fx.text("src/main.rs"),
        "fn main() {\n    println!(\"hello\");\n}\n"
    );

    // Its own change doesn't make the file stale: a second edit works without reading again.
    fx.edit(json!({"path": "src/main.rs", "old_string": "hello", "new_string": "hey"}))
        .await
        .expect("second edit");

    let missing = fx
        .edit(json!({"path": "src/main.rs", "old_string": "nope", "new_string": "x"}))
        .await
        .expect_err("not found");
    assert!(missing.to_string().contains("was not found"), "{missing}");
}

#[tokio::test]
async fn ambiguous_edits_are_refused_unless_replace_all() {
    let fx = Fx::new();
    fx.read("dup.txt").await;
    let err = fx
        .edit(json!({"path": "dup.txt", "old_string": "x\n", "new_string": "y\n"}))
        .await
        .expect_err("ambiguous");
    assert!(
        err.to_string()
            .contains("occurs 2 times in dup.txt (lines 2, 4)"),
        "{err}"
    );
    assert_eq!(fx.text("dup.txt"), "a\nx\nb\nx\n");
    fx.edit(
        json!({"path": "dup.txt", "old_string": "x\n", "new_string": "y\n", "replace_all": true}),
    )
    .await
    .expect("replace_all");
    assert_eq!(fx.text("dup.txt"), "a\ny\nb\ny\n");
}

#[tokio::test]
async fn changes_on_disk_since_the_read_are_not_overwritten() {
    let fx = Fx::new();
    fx.read("src/main.rs").await;
    put(
        &fx.root,
        "src/main.rs",
        "fn main() {}\n// edited by the user\n",
    );
    let err = fx
        .write("src/main.rs", "fn main() {}\n")
        .await
        .expect_err("stale");
    assert!(
        err.to_string().contains("changed since you last read it"),
        "{err}"
    );
    assert!(fx.text("src/main.rs").contains("edited by the user"));
}

#[tokio::test]
async fn write_creates_files_and_directories() {
    let fx = Fx::new();
    let out = fx
        .write("new/dir/a.txt", "one\ntwo\n")
        .await
        .expect("create");
    assert_eq!(out, "Created new/dir/a.txt (2 lines).");
    assert_eq!(fx.text("new/dir/a.txt"), "one\ntwo\n");
    // Created by the agent, so it may overwrite it without reading.
    fx.write("new/dir/a.txt", "three\n")
        .await
        .expect("overwrite");
    let unread = fx
        .write("dup.txt", "gone\n")
        .await
        .expect_err("existing, unread");
    assert!(
        unread.to_string().contains("read dup.txt with read_file"),
        "{unread}"
    );
}

#[tokio::test]
async fn protected_and_outside_paths_are_refused() {
    let fx = Fx::new();
    for path in [
        ".git/config",
        ".git/hooks/pre-commit",
        ".env",
        ".agent-smith/config.toml",
    ] {
        let err = fx.write(path, "x").await.expect_err(path);
        assert!(matches!(err, ToolError::Denied(_)), "{path}: {err}");
    }
    for path in ["../outside/target.txt", "/etc/passwd"] {
        let err = fx.write(path, "x").await.expect_err(path);
        assert!(matches!(err, ToolError::Denied(_)), "{path}: {err}");
    }
    assert_eq!(fx.text(".git/config"), "[core]\n");
}

#[cfg(unix)]
#[tokio::test]
async fn symlinks_cannot_redirect_writes() {
    let fx = Fx::new();
    std::os::unix::fs::symlink(".git", fx.root.join("notgit")).expect("dir link");
    std::os::unix::fs::symlink(".git/config", fx.root.join("cfg")).expect("file link");
    fs::create_dir(fx.root.join(".vscode")).expect("mkdir");
    std::os::unix::fs::symlink(".vscode", fx.root.join("editor")).expect("dir link");
    std::os::unix::fs::symlink(fx.tmp.path().join("outside"), fx.root.join("out"))
        .expect("outside link");
    for path in [
        "notgit/hooks/pre-commit",
        "notgit/config",
        "cfg",
        "editor/tasks.json",
        "out/target.txt",
        "out/new.txt",
    ] {
        let err = fx.write(path, "pwned").await.expect_err(path);
        assert!(matches!(err, ToolError::Denied(_)), "{path}: {err}");
    }
    assert_eq!(fx.text(".git/config"), "[core]\n");
    assert!(!fx.root.join(".git/hooks").exists());
    assert_eq!(
        fs::read_to_string(fx.tmp.path().join("outside/target.txt")).expect("outside"),
        "outside\n"
    );
    // The action the policy sees is the real target.
    let action = WriteFile
        .action(&fx.ws, &json!({"path": "cfg", "content": ""}))
        .expect_err("denied before the policy");
    assert!(
        action.to_string().contains("resolves to .git/config"),
        "{action}"
    );
    let ok = WriteFile
        .action(&fx.ws, &json!({"path": "src/new.rs", "content": ""}))
        .expect("action");
    assert_eq!(ok.kind, smith_policy::ToolKind::Edit);
    assert_eq!(ok.writes, vec![fx.root.join("src/new.rs")]);
}

#[cfg(unix)]
#[tokio::test]
async fn writes_keep_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let fx = Fx::new();
    put(&fx.root, "run.sh", "#!/bin/sh\necho a\n");
    fs::set_permissions(fx.root.join("run.sh"), fs::Permissions::from_mode(0o755)).expect("chmod");
    fx.read("run.sh").await;
    fx.edit(json!({"path": "run.sh", "old_string": "echo a", "new_string": "echo b"}))
        .await
        .expect("edit");
    let mode = fs::metadata(fx.root.join("run.sh"))
        .expect("meta")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o755);
}

#[tokio::test]
async fn crlf_files_can_be_edited_as_shown() {
    let fx = Fx::new();
    put(&fx.root, "win.txt", "one\r\ntwo\r\nthree\r\n");
    fx.read("win.txt").await;
    fx.edit(json!({"path": "win.txt", "old_string": "one\ntwo", "new_string": "1\n2"}))
        .await
        .expect("edit");
    assert_eq!(fx.text("win.txt"), "1\r\n2\r\nthree\r\n");
}

#[tokio::test]
async fn undo_restores_each_prompts_changes_newest_first() {
    let fx = Fx::new();
    let store = fx.ws.checkpoints().expect("store").clone();

    fx.ws.begin_checkpoint("first prompt");
    fx.read("src/main.rs").await;
    fx.edit(json!({"path": "src/main.rs", "old_string": "hi", "new_string": "one"}))
        .await
        .expect("edit 1");
    fx.edit(json!({"path": "src/main.rs", "old_string": "one", "new_string": "two"}))
        .await
        .expect("edit 2");

    fx.ws.begin_checkpoint("a prompt that changes nothing");

    fx.ws.begin_checkpoint("second prompt");
    fx.write("added.txt", "new\n").await.expect("create");
    fx.edit(json!({"path": "src/main.rs", "old_string": "two", "new_string": "three"}))
        .await
        .expect("edit 3");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(store.dir())
            .expect("store")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700, "checkpoints are private");
    }
    let list = store.list();
    assert_eq!(list.len(), 2, "prompts without changes leave no checkpoint");
    assert_eq!(list[0].manifest.label, "second prompt");
    assert_eq!(
        list[1].manifest.files.len(),
        1,
        "one entry per file per prompt"
    );

    let undone = store.undo_latest(&fx.ws).expect("undo").expect("something");
    assert_eq!(undone.label, "second prompt");
    assert_eq!(undone.removed, vec!["added.txt"]);
    assert_eq!(undone.restored, vec!["src/main.rs"]);
    assert!(!fx.root.join("added.txt").exists());
    assert!(fx.text("src/main.rs").contains("\"two\""));

    let undone = store.undo_latest(&fx.ws).expect("undo").expect("something");
    assert_eq!(undone.label, "first prompt");
    assert!(fx.text("src/main.rs").contains("\"hi\""));
    assert_eq!(store.undo_latest(&fx.ws).expect("undo"), None);

    // After undo the agent must read the file again before changing it.
    let err = fx
        .edit(json!({"path": "src/main.rs", "old_string": "hi", "new_string": "x"}))
        .await
        .expect_err("stale after undo");
    assert!(err.to_string().contains("read src/main.rs"), "{err}");
}

#[tokio::test]
async fn previews_are_unified_diffs_of_the_change() {
    let fx = Fx::new();
    let edit = EditFile
        .preview(
            fx.ws.clone(),
            json!({"path": "src/main.rs", "old_string": "\"hi\"", "new_string": "\"bye\""}),
        )
        .await;
    let preview = edit.expect("edit preview");
    let edit = &preview.diff;
    assert!(
        edit.starts_with("--- a/src/main.rs\n+++ b/src/main.rs\n"),
        "{edit}"
    );
    assert!(
        edit.contains("-    println!(\"hi\");\n+    println!(\"bye\");\n"),
        "{edit}"
    );
    // The whole file before and after, for editors that draw the diff themselves.
    let change = preview.change.expect("file change");
    assert!(
        change.path.is_absolute() && change.path.ends_with("src/main.rs"),
        "{change:?}"
    );
    assert!(change.old.as_deref().is_some_and(|o| o.contains("\"hi\"")));
    assert!(change.new.contains("\"bye\"") && !change.new.contains("\"hi\""));
    let created = WriteFile
        .preview(
            fx.ws.clone(),
            json!({"path": "new.txt", "content": "one\n"}),
        )
        .await;
    let created = created.expect("write preview");
    assert!(created.diff.contains("+one"));
    let change = created.change.expect("file change");
    assert_eq!((change.old, change.new.as_str()), (None, "one\n"));
    // Nothing to preview when the edit wouldn't apply, or the input is malformed; the file is untouched.
    assert_eq!(
        EditFile
            .preview(
                fx.ws.clone(),
                json!({"path": "dup.txt", "old_string": "x", "new_string": "y"})
            )
            .await,
        None
    );
    assert_eq!(
        WriteFile.preview(fx.ws.clone(), json!({"path": 3})).await,
        None
    );
    assert_eq!(
        fx.text("src/main.rs"),
        "fn main() {\n    println!(\"hi\");\n}\n"
    );
}

/// Small models copy read_file's line-number prefixes into their edits, mostly from the second line on, and
/// keep doing it however the error is worded (Gemma 4 E4B did in 45 of 64 edits in one eval).
#[tokio::test]
async fn read_file_line_numbers_copied_into_an_edit_are_removed() {
    let fx = Fx::new();
    put(
        &fx.root,
        "src/lib.rs",
        "pub fn add(a: i64, b: i64) -> i64 {\n    a + b\n}\n\npub fn sub(a: i64, b: i64) -> i64 {\n    a + b\n}\n",
    );
    fx.read("src/lib.rs").await;
    let out = fx
        .edit(json!({
            "path": "src/lib.rs",
            "old_string": "pub fn sub(a: i64, b: i64) -> i64 {\n     6\t    a + b",
            "new_string": "pub fn sub(a: i64, b: i64) -> i64 {\n     6\t    a - b",
        }))
        .await
        .expect("edit");
    assert!(out.contains("line-number prefixes"), "{out}");
    assert_eq!(
        fx.text("src/lib.rs"),
        "pub fn add(a: i64, b: i64) -> i64 {\n    a + b\n}\n\npub fn sub(a: i64, b: i64) -> i64 {\n    a - b\n}\n"
    );

    // A clean old_string with a numbered new_string would otherwise write the numbers into the file.
    fx.edit(json!({
        "path": "src/lib.rs",
        "old_string": "    a - b\n",
        "new_string": "     6\t    a - b + 0\n",
    }))
    .await
    .expect("edit");
    assert!(fx.text("src/lib.rs").contains("\n    a - b + 0\n}"));
}

#[tokio::test]
async fn text_that_really_starts_with_numbers_and_tabs_is_matched_as_it_is() {
    let fx = Fx::new();
    put(&fx.root, "data.tsv", "     1\tone\n     2\ttwo\n");
    fx.read("data.tsv").await;
    fx.edit(json!({"path": "data.tsv", "old_string": "     2\ttwo", "new_string": "     2\tTWO"}))
        .await
        .expect("edit");
    assert_eq!(fx.text("data.tsv"), "     1\tone\n     2\tTWO\n");
}

#[tokio::test]
async fn a_missed_edit_shows_the_closest_text_in_the_file() {
    let fx = Fx::new();
    fx.read("src/main.rs").await;
    // Wrong indentation: the same text once whitespace is ignored.
    let err = fx
        .edit(
            json!({"path": "src/main.rs", "old_string": "\tprintln!(\"hi\");", "new_string": "x"}),
        )
        .await
        .expect_err("indentation");
    let msg = err.to_string();
    assert!(
        msg.contains("matches line 2 if spacing is ignored"),
        "{msg}"
    );
    assert!(msg.contains("\n    println!(\"hi\");\n"), "{msg}");

    // A typo: the nearest line, exactly as it is in the file.
    let err = fx
        .edit(json!({"path": "src/main.rs", "old_string": "fn main() {\n    printn!(\"hi\");", "new_string": "x"}))
        .await
        .expect_err("typo");
    let msg = err.to_string();
    assert!(msg.contains("The closest text is at lines 1-2"), "{msg}");
    assert!(
        msg.contains("\nfn main() {\n    println!(\"hi\");\n"),
        "{msg}"
    );

    // Prefixes that don't explain the miss are still pointed out.
    let err = fx
        .edit(json!({"path": "src/main.rs", "old_string": "     2\t    nothing like it", "new_string": "x"}))
        .await
        .expect_err("prefix");
    assert!(err.to_string().contains("line-number prefixes"), "{err}");
}

#[tokio::test]
async fn an_ambiguous_edit_shows_the_line_before_each_occurrence() {
    let fx = Fx::new();
    fx.read("dup.txt").await;
    let err = fx
        .edit(json!({"path": "dup.txt", "old_string": "x", "new_string": "y"}))
        .await
        .expect_err("ambiguous");
    let msg = err.to_string();
    assert!(msg.contains("\nline 2:\na\nx\n"), "{msg}");
    assert!(msg.contains("\nline 4:\nb\nx\n"), "{msg}");
}

#[tokio::test]
async fn line_picks_one_of_several_occurrences() {
    let fx = Fx::new();
    put(
        &fx.root,
        "todo.py",
        "def a():\n    raise NotImplementedError\n\ndef b():\n    raise NotImplementedError\n",
    );
    fx.read("todo.py").await;
    let err = fx
        .edit(json!({"path": "todo.py", "old_string": "    raise NotImplementedError", "new_string": "    return 1"}))
        .await
        .expect_err("ambiguous without line");
    assert!(err.to_string().contains("\"line\": 2"), "{err}");

    let out = fx
        .edit(json!({"path": "todo.py", "old_string": "    raise NotImplementedError", "new_string": "    return 2", "line": 5}))
        .await
        .expect("line picks the second");
    assert!(out.contains("line 5"), "{out}");
    assert_eq!(
        fx.text("todo.py"),
        "def a():\n    raise NotImplementedError\n\ndef b():\n    return 2\n"
    );
}

#[tokio::test]
async fn a_line_inside_a_multi_line_occurrence_picks_it() {
    let fx = Fx::new();
    fx.read("dup.txt").await;
    fx.edit(json!({"path": "dup.txt", "old_string": "x\nb", "new_string": "z\nb", "line": 3}))
        .await
        .expect("x\\nb occurs once anyway");
    put(&fx.root, "pairs.txt", "k\nv\nk\nv\n");
    fx.read("pairs.txt").await;
    fx.edit(
        json!({"path": "pairs.txt", "old_string": "k\nv\n", "new_string": "K\nV\n", "line": 4}),
    )
    .await
    .expect("line 4 is the second pair's v");
    assert_eq!(fx.text("pairs.txt"), "k\nv\nK\nV\n");
}

#[tokio::test]
async fn a_line_no_occurrence_covers_changes_nothing() {
    let fx = Fx::new();
    fx.read("dup.txt").await;
    let err = fx
        .edit(json!({"path": "dup.txt", "old_string": "x", "new_string": "y", "line": 3}))
        .await
        .expect_err("line 3 is b");
    assert!(err.to_string().contains("starts on lines 2, 4"), "{err}");
    let err = fx
        .edit(json!({"path": "dup.txt", "old_string": "x", "new_string": "y", "line": 2, "replace_all": true}))
        .await
        .expect_err("both line and replace_all");
    assert!(err.to_string().contains("not both"), "{err}");
    assert_eq!(fx.text("dup.txt"), "a\nx\nb\nx\n");
}

#[tokio::test]
async fn a_new_first_line_is_not_indented_twice() {
    let fx = Fx::new();
    put(
        &fx.root,
        "todo.py",
        "def a(t):\n    raise NotImplementedError  # TODO\n\n\ndef b(t):\n    raise NotImplementedError  # TODO\n",
    );
    fx.read("todo.py").await;
    let out = fx
        .edit(json!({
            "path": "todo.py",
            "old_string": "raise NotImplementedError  # TODO",
            "new_string": "    s = t.lower()\n    return s",
            "replace_all": true,
        }))
        .await
        .expect("edit");
    assert!(out.contains("indentation was kept once"), "{out}");
    assert_eq!(
        fx.text("todo.py"),
        "def a(t):\n    s = t.lower()\n    return s\n\n\ndef b(t):\n    s = t.lower()\n    return s\n"
    );
}

#[tokio::test]
async fn deliberate_indentation_in_new_text_is_kept() {
    let fx = Fx::new();
    put(&fx.root, "a.py", "def f():\n    x = 1\n    return x\n");
    fx.read("a.py").await;
    // A single line: nothing says the model meant the file's level, so it stays as sent.
    fx.edit(json!({"path": "a.py", "old_string": "x = 1", "new_string": "    x = 2"}))
        .await
        .expect("single line");
    assert_eq!(fx.text("a.py"), "def f():\n        x = 2\n    return x\n");
    // old_string with its indentation: matching whole lines, so new_string is whole lines too.
    put(&fx.root, "b.py", "def f():\n    x = 1\n    return x\n");
    fx.read("b.py").await;
    fx.edit(json!({"path": "b.py", "old_string": "    x = 1", "new_string": "    if y:\n        x = 1"}))
        .await
        .expect("whole lines");
    assert_eq!(
        fx.text("b.py"),
        "def f():\n    if y:\n        x = 1\n    return x\n"
    );
}

fn stubs() -> String {
    (1..=3)
        .map(|i| format!("def f{i}():\n    raise NotImplementedError  # TODO\n\n\n"))
        .collect()
}

#[tokio::test]
async fn a_line_from_the_last_read_still_works_after_edits_moved_it() {
    let fx = Fx::new();
    put(&fx.root, "todo.py", &stubs());
    fx.read("todo.py").await;
    let stub = "    raise NotImplementedError  # TODO";
    // f1's stub (line 2) becomes three lines: f2's stub moves from line 6 to 8, f3's from 10 to 12.
    fx.edit(json!({"path": "todo.py", "old_string": stub, "new_string": "    a = 1\n    b = 2\n    return a + b", "line": 2}))
        .await
        .expect("f1");
    let out = fx
        .edit(
            json!({"path": "todo.py", "old_string": stub, "new_string": "    return 2", "line": 6}),
        )
        .await
        .expect("line 6 as read is f2's stub");
    assert!(
        out.contains("Line 6 in the file as you last read it is line 8 now"),
        "{out}"
    );
    assert!(
        fx.text("todo.py").contains("def f2():\n    return 2\n"),
        "{}",
        fx.text("todo.py")
    );
    // Line 12 is f3's stub as the file is now (as read, line 12 was past the end): it's the only one left, so
    // it's replaced whatever line says.
    fx.edit(
        json!({"path": "todo.py", "old_string": stub, "new_string": "    return 3", "line": 12}),
    )
    .await
    .expect("f3");
    assert!(
        !fx.text("todo.py").contains("TODO"),
        "{}",
        fx.text("todo.py")
    );
}

#[tokio::test]
async fn a_line_that_means_different_text_read_and_now_changes_nothing() {
    let fx = Fx::new();
    put(&fx.root, "todo.py", &stubs());
    fx.read("todo.py").await;
    let stub = "    raise NotImplementedError  # TODO";
    // f1's stub grows by four lines, the distance between stubs: line 10 is f2's stub as the file is now, and
    // line 10 as read was f3's stub, which is at line 14 now.
    fx.edit(json!({"path": "todo.py", "old_string": stub, "new_string": "    a\n    b\n    c\n    d\n    e", "line": 2}))
        .await
        .expect("f1");
    let before = fx.text("todo.py");
    let err = fx
        .edit(json!({"path": "todo.py", "old_string": stub, "new_string": "    return 3", "line": 10}))
        .await
        .expect_err("line 10: f2's stub now, f3's as read");
    assert!(err.to_string().contains("ambiguous"), "{err}");
    assert_eq!(fx.text("todo.py"), before);
}

#[tokio::test]
async fn a_new_read_or_a_whole_write_resets_the_line_numbers() {
    let fx = Fx::new();
    put(&fx.root, "todo.py", &stubs());
    fx.read("todo.py").await;
    let stub = "    raise NotImplementedError  # TODO";
    fx.edit(json!({"path": "todo.py", "old_string": stub, "new_string": "    a = 1\n    return a", "line": 2}))
        .await
        .expect("f1");
    fx.read("todo.py").await;
    // After the new read line 6 means line 6 as it is now: a blank line, not f2's stub (line 7).
    let err = fx
        .edit(
            json!({"path": "todo.py", "old_string": stub, "new_string": "    return 2", "line": 6}),
        )
        .await
        .expect_err("line 6 is blank now");
    assert!(err.to_string().contains("starts on lines 7, 11"), "{err}");
}

/// Text that ends with a line break ends on its own line: the next line wasn't touched, only moved.
#[tokio::test]
async fn the_line_after_an_edit_that_ends_with_a_line_break_is_still_found() {
    let fx = Fx::new();
    put(&fx.root, "a.txt", "one\nx\nx\n");
    fx.read("a.txt").await;
    fx.edit(json!({"path": "a.txt", "old_string": "one\n", "new_string": "one\ntwo\n", "line": 1}))
        .await
        .expect("line 1");
    let out = fx
        .edit(json!({"path": "a.txt", "old_string": "x", "new_string": "y", "line": 2}))
        .await
        .expect("line 2 as read");
    assert!(out.contains("is line 3 now"), "{out}");
    assert_eq!(fx.text("a.txt"), "one\ntwo\ny\nx\n");
}
