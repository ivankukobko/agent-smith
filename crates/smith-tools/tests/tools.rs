use std::fs;
use std::path::Path;
use std::sync::Arc;

use serde_json::json;
use smith_config::PathRules;
use smith_policy::PathGuard;
use smith_tools::{GlobTool, GrepTool, ReadFile, Tool, ToolError, Workspace};

struct Fx {
    _tmp: tempfile::TempDir,
    ws: Arc<Workspace>,
    outside: std::path::PathBuf,
}

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
    fs::write(p, text).expect("write");
}

fn fixture() -> Fx {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().join("repo");
    let outside = tmp.path().join("outside");
    write(&outside, "secret.txt", "TOP SECRET\n");
    write(
        &root,
        "src/main.rs",
        "fn main() {\n    println!(\"hello\");\n}\n",
    );
    write(
        &root,
        "src/lib.rs",
        "pub fn hello() -> &'static str {\n    \"Hello\"\n}\n",
    );
    write(&root, "README.md", "# Demo\nhello world\n");
    write(&root, ".env", "API_KEY=hunter2\n");
    write(&root, ".gitignore", "target/\n");
    write(&root, "target/debug/out.txt", "hello from build output\n");
    write(&root, ".git/config", "hello git\n");
    fs::write(root.join("blob.bin"), [0u8, 1, 2, 3, b'h']).expect("bin");
    let long: String = (1..=50).map(|i| format!("line {i}\n")).collect();
    write(&root, "long.txt", &long);
    let guard = PathGuard::new(&PathRules::default(), None).expect("guard");
    let ws = Arc::new(Workspace::open(&root, guard).expect("workspace"));
    Fx {
        _tmp: tmp,
        ws,
        outside,
    }
}

async fn run(
    tool: &dyn Tool,
    ws: &Arc<Workspace>,
    input: serde_json::Value,
) -> Result<String, ToolError> {
    tool.call(ws.clone(), input).await
}

#[tokio::test]
async fn read_file_numbers_lines_and_pages() {
    let f = fixture();
    let out = run(&ReadFile, &f.ws, json!({"path": "src/main.rs"}))
        .await
        .expect("read");
    assert_eq!(
        out,
        "     1\tfn main() {\n     2\t    println!(\"hello\");\n     3\t}\n"
    );

    let out = run(
        &ReadFile,
        &f.ws,
        json!({"path": "long.txt", "offset": 10, "limit": 2}),
    )
    .await
    .expect("read");
    assert!(
        out.starts_with("    10\tline 10\n    11\tline 11\n"),
        "{out}"
    );
    assert!(
        out.contains("(lines 10-11 of 50; continue with offset 12)"),
        "{out}"
    );

    let abs = f.ws.root().join("README.md");
    let out = run(&ReadFile, &f.ws, json!({"path": abs}))
        .await
        .expect("absolute inside workspace");
    assert!(out.contains("# Demo"));

    let err = run(&ReadFile, &f.ws, json!({"path": "long.txt", "offset": 99}))
        .await
        .expect_err("past end");
    assert!(matches!(err, ToolError::InvalidInput(_)));
}

#[tokio::test]
async fn read_file_refuses_escapes_secrets_binaries_and_bad_input() {
    let f = fixture();
    let cases = [
        json!({"path": "../outside/secret.txt"}),
        json!({"path": "src/../../outside/secret.txt"}),
        json!({"path": f.outside.join("secret.txt")}),
        json!({"path": ".env"}),
    ];
    for input in cases {
        let err = run(&ReadFile, &f.ws, input.clone())
            .await
            .expect_err("must be denied");
        assert!(matches!(err, ToolError::Denied(_)), "{input}: {err}");
    }
    assert!(matches!(
        run(&ReadFile, &f.ws, json!({"path": "blob.bin"})).await,
        Err(ToolError::InvalidInput(_))
    ));
    assert!(matches!(
        run(&ReadFile, &f.ws, json!({"path": "nope.txt"})).await,
        Err(ToolError::NotFound(_))
    ));
    assert!(matches!(
        run(&ReadFile, &f.ws, json!({"path": "src"})).await,
        Err(ToolError::InvalidInput(_))
    ));
    assert!(matches!(
        run(&ReadFile, &f.ws, json!({"file": "x"})).await,
        Err(ToolError::InvalidInput(_))
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn symlinks_inside_the_workspace_cannot_reach_denied_files() {
    let f = fixture();
    let root = f.ws.root();
    write(root, "secrets/key.pem", "PRIVATE KEY\n");
    std::os::unix::fs::symlink(".env", root.join("notes.txt")).expect("symlink");
    std::os::unix::fs::symlink("secrets", root.join("docs")).expect("symlink");
    let guard = PathGuard::new(
        &PathRules {
            read_deny: vec!["**/.env".into(), "secrets/**".into()],
            ..PathRules::default()
        },
        None,
    )
    .expect("guard");
    let ws = Arc::new(Workspace::open(root, guard).expect("workspace"));

    for path in ["notes.txt", "docs/key.pem"] {
        let err = run(&ReadFile, &ws, json!({"path": path}))
            .await
            .expect_err(path);
        assert!(matches!(err, ToolError::Denied(_)), "{path}: {err}");
    }
    for path in ["notes.txt", "docs/key.pem", "docs", "."] {
        let out = run(
            &GrepTool,
            &ws,
            json!({"pattern": "hunter2|PRIVATE", "path": path}),
        )
        .await
        .unwrap_or_else(|e| e.to_string());
        assert!(
            !out.contains("hunter2") && !out.contains("PRIVATE KEY"),
            "{path}: {out}"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn special_files_are_refused_without_blocking() {
    let f = fixture();
    let status = std::process::Command::new("mkfifo")
        .arg(f.ws.root().join("pipe"))
        .status()
        .expect("mkfifo");
    assert!(status.success());
    let read = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        run(&ReadFile, &f.ws, json!({"path": "pipe"})),
    )
    .await
    .expect("read_file must not block on a FIFO");
    assert!(matches!(read, Err(ToolError::InvalidInput(_))), "{read:?}");
    let grep = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        run(&GrepTool, &f.ws, json!({"pattern": "x"})),
    )
    .await
    .expect("grep must not block on a FIFO");
    assert!(grep.is_ok(), "{grep:?}");
}

#[cfg(unix)]
#[tokio::test]
async fn symlinks_cannot_escape() {
    let f = fixture();
    std::os::unix::fs::symlink(f.outside.join("secret.txt"), f.ws.root().join("link.txt"))
        .expect("symlink");
    std::os::unix::fs::symlink(&f.outside, f.ws.root().join("linkdir")).expect("symlink");
    let err = run(&ReadFile, &f.ws, json!({"path": "link.txt"}))
        .await
        .expect_err("escape via file symlink");
    assert!(!err.to_string().contains("TOP SECRET"));
    assert!(
        run(&ReadFile, &f.ws, json!({"path": "linkdir/secret.txt"}))
            .await
            .is_err()
    );
    assert!(
        run(
            &GrepTool,
            &f.ws,
            json!({"pattern": "SECRET", "path": "linkdir"})
        )
        .await
        .is_err()
    );
    let out = run(&GrepTool, &f.ws, json!({"pattern": "SECRET"}))
        .await
        .expect("grep");
    assert!(!out.contains("TOP SECRET"), "{out}");
}

#[tokio::test]
async fn glob_honours_gitignore_and_deny_rules() {
    let f = fixture();
    let out = run(&GlobTool, &f.ws, json!({"pattern": "*.rs"}))
        .await
        .expect("glob");
    assert_eq!(out, "src/lib.rs\nsrc/main.rs");
    let all = run(&GlobTool, &f.ws, json!({"pattern": "*"}))
        .await
        .expect("glob");
    for hidden in ["target/", ".git/", ".env"] {
        assert!(!all.contains(hidden), "{hidden} leaked: {all}");
    }
    assert!(all.contains(".gitignore"));
    let out = run(&GlobTool, &f.ws, json!({"pattern": "*.rs", "path": "src"}))
        .await
        .expect("glob");
    assert_eq!(out, "src/lib.rs\nsrc/main.rs");
    let out = run(&GlobTool, &f.ws, json!({"pattern": "src/*.rs"}))
        .await
        .expect("glob");
    assert_eq!(out, "src/lib.rs\nsrc/main.rs");
    assert_eq!(
        run(&GlobTool, &f.ws, json!({"pattern": "*.py"}))
            .await
            .expect("glob"),
        "No files matched."
    );
    assert!(matches!(
        run(&GlobTool, &f.ws, json!({"pattern": "*", "path": ".."})).await,
        Err(ToolError::Denied(_))
    ));
}

#[tokio::test]
async fn grep_finds_lines_and_skips_ignored_denied_and_binary() {
    let f = fixture();
    let out = run(
        &GrepTool,
        &f.ws,
        json!({"pattern": "hello", "case_insensitive": true}),
    )
    .await
    .expect("grep");
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(
        lines,
        [
            "README.md:2: hello world",
            "src/lib.rs:1: pub fn hello() -> &'static str {",
            "src/lib.rs:2:     \"Hello\"",
            "src/main.rs:2:     println!(\"hello\");"
        ]
    );
    let out = run(&GrepTool, &f.ws, json!({"pattern": "hunter2|API_KEY"}))
        .await
        .expect("grep");
    assert!(out.starts_with("No matches"), "{out}");
    let out = run(
        &GrepTool,
        &f.ws,
        json!({"pattern": "hello", "glob": "*.md"}),
    )
    .await
    .expect("grep");
    assert_eq!(out, "README.md:2: hello world");
    let out = run(
        &GrepTool,
        &f.ws,
        json!({"pattern": "line", "path": "long.txt", "max_results": 3}),
    )
    .await
    .expect("grep");
    assert!(
        out.ends_with(
            "(stopped after 3 matches; there are more. Narrow the pattern, path or glob)"
        ),
        "{out}"
    );
    assert_eq!(out.lines().count(), 4, "{out}");
    assert!(matches!(
        run(&GrepTool, &f.ws, json!({"pattern": "KEY", "path": ".env"})).await,
        Err(ToolError::Denied(_))
    ));
    assert!(matches!(
        run(&GrepTool, &f.ws, json!({"pattern": "("})).await,
        Err(ToolError::InvalidInput(_))
    ));
}

#[tokio::test]
async fn huge_numbers_from_the_model_do_not_panic() {
    let f = fixture();
    let s = ReadFile.summarize(&json!({"path": "a", "offset": u64::MAX, "limit": u64::MAX}));
    assert!(s.title.starts_with("Read a"), "{}", s.title);
    let out = run(
        &ReadFile,
        &f.ws,
        json!({"path": "long.txt", "offset": 2, "limit": u64::MAX}),
    )
    .await
    .expect("read");
    assert!(out.starts_with("     2\tline 2"), "{out}");
}

#[test]
fn schemas_are_plain_objects() {
    for tool in smith_tools::read_only_tools() {
        let s = tool.input_schema();
        assert_eq!(s["type"], "object", "{}", tool.name());
        assert!(s.get("$schema").is_none());
        assert!(s["properties"].is_object());
    }
}

/// With a page size (set by the session from the model's window), calls that don't ask for an amount get
/// whole lines up to about that size; calls that do get what they asked for.
#[tokio::test]
async fn small_pages_end_on_whole_lines() {
    let f = fixture();
    f.ws.set_page_bytes(Some(100));
    let out = run(&ReadFile, &f.ws, json!({"path": "long.txt"}))
        .await
        .expect("read");
    let (page, footer) = out.rsplit_once("(lines").expect("footer");
    assert!(page.len() <= 100, "{out}");
    assert!(page.ends_with("\n"), "{out}");
    let shown = page.lines().count();
    assert_eq!(
        format!("(lines{footer}"),
        format!(
            "(lines 1-{shown} of 50; continue with offset {})\n",
            shown + 1
        )
    );
    let out = run(&ReadFile, &f.ws, json!({"path": "long.txt", "limit": 30}))
        .await
        .expect("read");
    assert!(out.contains("(lines 1-30 of 50"), "{out}");

    // One line longer than the page is still shown.
    f.ws.set_page_bytes(Some(5));
    let out = run(&ReadFile, &f.ws, json!({"path": "long.txt"}))
        .await
        .expect("read");
    assert!(out.starts_with("     1\tline 1\n(lines 1-1 of 50"), "{out}");

    let out = run(&GlobTool, &f.ws, json!({"pattern": "*"}))
        .await
        .expect("glob");
    assert!(out.contains("more files not shown"), "{out}");
}

#[tokio::test]
async fn grep_over_a_page_counts_matches_per_file() {
    let f = fixture();
    for i in 0..5 {
        let text: String = (0..20).map(|j| format!("needle {i} {j}\n")).collect();
        write(f.ws.root(), &format!("hay/f{i}.txt"), &text);
    }
    f.ws.set_page_bytes(Some(300));
    let out = run(
        &GrepTool,
        &f.ws,
        json!({"pattern": "needle", "path": "hay"}),
    )
    .await
    .expect("grep");
    let lines: Vec<&str> = out.lines().collect();
    assert!(
        lines[0].starts_with("100 matches in 5 files, too many to list here"),
        "{out}"
    );
    assert_eq!(lines[1], "hay/f0.txt (20 matches)", "{out}");

    // One file: its first matches, and a note that there are more.
    let out = run(
        &GrepTool,
        &f.ws,
        json!({"pattern": "needle", "path": "hay/f1.txt"}),
    )
    .await
    .expect("grep");
    assert!(out.starts_with("hay/f1.txt:1: needle 1 0\n"), "{out}");
    assert!(
        out.ends_with("there are more. Narrow the pattern, path or glob)"),
        "{out}"
    );

    // Asking for an amount gets the lines.
    let out = run(
        &GrepTool,
        &f.ws,
        json!({"pattern": "needle", "path": "hay", "max_results": 50}),
    )
    .await
    .expect("grep");
    assert_eq!(out.lines().count(), 51, "{out}");

    // Without a page size, the lines up to the default limit, as before.
    f.ws.set_page_bytes(None);
    let out = run(
        &GrepTool,
        &f.ws,
        json!({"pattern": "needle", "path": "hay"}),
    )
    .await
    .expect("grep");
    assert_eq!(out.lines().count(), 100, "{out}");
}

#[tokio::test]
async fn a_regex_with_look_around_says_what_to_do_instead() {
    let f = fixture();
    for pattern in ["retries=(?!MAX)", r"(a)\1"] {
        let err = run(&GrepTool, &f.ws, json!({ "pattern": pattern }))
            .await
            .expect_err("unsupported syntax");
        assert!(
            err.to_string()
                .ends_with("leave that part out and search for what's left, or use two searches"),
            "{err}"
        );
    }
    let err = run(&GrepTool, &f.ws, json!({"pattern": "("}))
        .await
        .expect_err("unclosed group");
    assert!(!err.to_string().contains("two searches"), "{err}");
}
