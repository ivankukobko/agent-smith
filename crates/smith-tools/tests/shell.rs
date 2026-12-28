//! The shell tool: process handling and what the policy sees. Unix only (the commands are POSIX shell).
#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use smith_config::{ApprovalMode, Config, PathRules};
use smith_policy::{Decision, PathGuard, Policy};
use smith_tools::{Shell, Tool, Workspace, command_action, command_env};

struct Fx {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    ws: Arc<Workspace>,
}

fn fixture() -> Fx {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().join("repo");
    fs::create_dir_all(root.join("sub")).expect("mkdir");
    fs::create_dir_all(root.join(".git/hooks")).expect("mkdir");
    fs::write(root.join(".env"), "KEY=1\n").expect("write");
    fs::write(root.join("sub/a.txt"), "a\n").expect("write");
    let root = dunce::canonicalize(&root).expect("canonical");
    let guard = PathGuard::new(&PathRules::default(), None).expect("guard");
    let ws = Arc::new(Workspace::open(&root, guard).expect("workspace"));
    Fx {
        _tmp: tmp,
        root,
        ws,
    }
}

async fn sh(fx: &Fx, input: Value) -> String {
    Shell::detect(None)
        .call(fx.ws.clone(), input)
        .await
        .expect("shell")
}

fn alive(pid: &str) -> bool {
    std::process::Command::new("kill")
        .args(["-0", pid.trim()])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Waits a little for a process to be reaped after its group was killed.
async fn gone(pid: &str) -> bool {
    for _ in 0..50 {
        if !alive(pid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

#[tokio::test]
async fn reports_output_and_exit_code() {
    let fx = fixture();
    let out = sh(&fx, json!({"command": "echo out; echo err >&2; exit 3"})).await;
    assert!(out.contains("out\n") && out.contains("err\n"), "{out}");
    assert!(out.ends_with("[exit code 3]"), "{out}");
    let out = sh(&fx, json!({"command": "pwd; cat a.txt", "cwd": "sub"})).await;
    assert!(out.contains("/repo/sub\na\n"), "{out}");
    assert_eq!(
        sh(&fx, json!({"command": "true"})).await,
        "(no output)\n[exit code 0]"
    );
    let err = Shell::detect(None)
        .call(fx.ws.clone(), json!({"command": "ls", "cwd": "../"}))
        .await
        .expect_err("outside");
    assert!(err.to_string().contains("outside the workspace"), "{err}");
}

#[tokio::test]
async fn stdin_is_closed_and_tools_dont_wait_for_people() {
    let fx = fixture();
    let start = Instant::now();
    let out = sh(
        &fx,
        json!({"command": "cat; read x; echo \"CI=$CI PAGER=$PAGER GIT_EDITOR=$GIT_EDITOR\""}),
    )
    .await;
    assert!(start.elapsed() < Duration::from_secs(5));
    assert!(out.contains("CI=1 PAGER=cat GIT_EDITOR=true"), "{out}");
}

#[test]
fn the_environment_is_an_allowlist() {
    let env = command_env(
        [
            ("PATH", "/usr/bin"),
            ("HOME", "/h"),
            ("LC_ALL", "C"),
            ("ANTHROPIC_API_KEY", "sk-secret"),
            ("AWS_SECRET_ACCESS_KEY", "x"),
            ("GITHUB_TOKEN", "x"),
            ("LD_PRELOAD", "x.so"),
            ("CI", "0"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned())),
    );
    let get = |k: &str| {
        env.iter()
            .rev()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.as_str())
    };
    assert_eq!(get("PATH"), Some("/usr/bin"));
    assert_eq!(get("LC_ALL"), Some("C"));
    assert_eq!(get("CI"), Some("1"), "fixed values win");
    for secret in [
        "ANTHROPIC_API_KEY",
        "AWS_SECRET_ACCESS_KEY",
        "GITHUB_TOKEN",
        "LD_PRELOAD",
    ] {
        assert_eq!(get(secret), None, "{secret}");
    }
}

#[tokio::test]
async fn background_processes_do_not_outlive_the_command() {
    let fx = fixture();
    let start = Instant::now();
    // The background sleep holds stdout open; without killing the group this would hang for 300s.
    let out = sh(
        &fx,
        json!({"command": "sleep 300 & echo $! > bg.pid; echo done"}),
    )
    .await;
    assert!(
        start.elapsed() < Duration::from_secs(10),
        "took {:?}",
        start.elapsed()
    );
    assert!(out.contains("done"), "{out}");
    let pid = fs::read_to_string(fx.root.join("bg.pid")).expect("pid");
    assert!(gone(&pid).await, "background process {pid} survived");
}

#[tokio::test]
async fn timeouts_stop_everything_and_keep_the_output() {
    let fx = fixture();
    let start = Instant::now();
    let out = sh(
        &fx,
        json!({"command": "echo before; sleep 300 & echo $! > bg.pid; sleep 300", "timeout_secs": 1}),
    )
    .await;
    assert!(
        start.elapsed() < Duration::from_secs(10),
        "took {:?}",
        start.elapsed()
    );
    assert!(out.starts_with("before\n"), "{out}");
    assert!(out.contains("[timed out after 1s"), "{out}");
    let pid = fs::read_to_string(fx.root.join("bg.pid")).expect("pid");
    assert!(
        gone(&pid).await,
        "background process {pid} survived the timeout"
    );
}

#[tokio::test]
async fn dropping_the_call_kills_the_command() {
    let fx = fixture();
    let call = Shell::detect(None).call(
        fx.ws.clone(),
        json!({"command": "sleep 300 & echo $! > bg.pid; sleep 300"}),
    );
    let pid_file = fx.root.join("bg.pid");
    let res = tokio::time::timeout(Duration::from_secs(1), call).await;
    assert!(res.is_err(), "should still be running");
    let pid = fs::read_to_string(pid_file).expect("pid");
    assert!(
        gone(&pid).await,
        "background process {pid} survived cancellation"
    );
}

#[tokio::test]
async fn huge_output_is_bounded() {
    let fx = fixture();
    let out = sh(
        &fx,
        json!({"command": "yes 0123456789 | head -c 3000000; echo; echo the-end"}),
    )
    .await;
    assert!(out.len() < 1_100_000, "{}", out.len());
    assert!(out.contains("bytes of output omitted"));
    assert!(
        out.contains("the-end\n[exit code 0]"),
        "{}",
        &out[out.len() - 100..]
    );
}

fn decision(root: &Path, mode: ApprovalMode, command: &str) -> Decision {
    let config = Config {
        approval: mode,
        ..Config::default()
    };
    let policy = Policy::new(&config, Some(Path::new("/nonexistent-home")))
        .expect("policy")
        .with_sandbox(true);
    policy
        .authorize(&command_action(command, root, None))
        .decision
}

#[tokio::test]
async fn protected_paths_in_commands_are_denied() {
    let fx = fixture();
    let auto = ApprovalMode::Auto;
    assert_eq!(
        decision(&fx.root, auto, "cargo test 2>&1 | tail"),
        Decision::Allow
    );
    for cmd in [
        "cat .env",
        "cd sub && cat ../.env",
        "sort < .env",
        "echo x > .git/hooks/pre-commit",
        "touch .git/hooks/post-checkout",
        "rm -rf .git",
        "cp evil .git/config",
        "echo x >> .agent-smith/config.toml",
    ] {
        assert_eq!(decision(&fx.root, auto, cmd), Decision::Deny, "{cmd}");
    }
    std::os::unix::fs::symlink(".git/hooks", fx.root.join("hooks")).expect("link");
    assert_eq!(
        decision(&fx.root, auto, "echo x > hooks/pre-commit"),
        Decision::Deny,
        "through a symlink"
    );
    // The words inside a substitution are still checked for paths, so this is denied, not just asked about.
    assert_eq!(decision(&fx.root, auto, "echo $(cat .env)"), Decision::Deny);
    assert_eq!(decision(&fx.root, auto, "echo $(date)"), Decision::Ask);
    assert_eq!(
        decision(&fx.root, ApprovalMode::ReadOnly, "ls"),
        Decision::Deny
    );
}

#[tokio::test]
async fn command_changes_are_checkpointed_and_undone() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().join("repo");
    fs::create_dir_all(root.join("src")).expect("mkdir");
    fs::write(root.join("src/main.rs"), "fn main() {}\n").expect("write");
    fs::write(root.join("notes.txt"), "keep me\n").expect("write");
    fs::write(root.join(".gitignore"), "target/\n").expect("write");
    let root = dunce::canonicalize(&root).expect("canonical");
    let store = smith_tools::CheckpointStore::new(&tmp.path().join("state"), &root);
    let guard = PathGuard::new(&PathRules::default(), None).expect("guard");
    let ws = Arc::new(
        Workspace::open(&root, guard)
            .expect("workspace")
            .with_checkpoints(store.clone()),
    );
    ws.begin_checkpoint("format and clean up");
    let out = Shell::detect(None)
        .call(
            ws.clone(),
            json!({"command": "echo 'fn main() { }' > src/main.rs; rm notes.txt; echo new > added.txt; \
                    mkdir -p target && echo build > target/out"}),
        )
        .await
        .expect("shell");
    assert!(!out.contains("agent-smith:"), "{out}");
    let undone = store.undo_latest(&ws).expect("undo").expect("a checkpoint");
    assert_eq!(undone.label, "format and clean up");
    assert_eq!(
        fs::read_to_string(root.join("src/main.rs")).expect("read"),
        "fn main() {}\n"
    );
    assert_eq!(
        fs::read_to_string(root.join("notes.txt")).expect("read"),
        "keep me\n"
    );
    assert!(!root.join("added.txt").exists());
    assert!(
        root.join("target/out").exists(),
        "ignored files are not checkpointed"
    );
}

#[test]
fn leaving_the_sandbox_is_offered_only_with_one_and_needs_a_reason() {
    let fx = fixture();
    // No sandbox to leave: not offered, whatever the setting.
    let shell = Shell::detect(None).allowing_escalation(true);
    let props = shell.input_schema()["properties"].clone();
    assert!(props.get("outside_sandbox").is_none(), "{props}");
    assert!(!shell.description().contains("outside_sandbox"));

    // The policy hears the reason, cleaned up; no reason is an error.
    let input = json!({"command": "git init", "outside_sandbox": true, "justification": "  needs\n.git/hooks "});
    let action = shell.action(&fx.ws, &input).expect("action");
    assert_eq!(action.unsandboxed.as_deref(), Some("needs .git/hooks"));
    let err = shell
        .action(
            &fx.ws,
            &json!({"command": "git init", "outside_sandbox": true}),
        )
        .expect_err("no justification");
    assert!(err.to_string().contains("justification"), "{err}");
    assert!(
        shell
            .action(&fx.ws, &json!({"command": "git init"}))
            .expect("action")
            .unsandboxed
            .is_none()
    );
    assert_eq!(
        shell.summarize(&input).title,
        "Run outside the sandbox `git init`"
    );
}

/// The rule names the path as given, also when it is a link to a folder that is allowed, and whether a denied
/// path exists isn't told.
#[cfg(unix)]
#[tokio::test]
async fn a_read_denied_cwd_is_refused_by_its_own_name() {
    let fx = fixture();
    std::os::unix::fs::symlink("sub", fx.root.join("private")).expect("link");
    let rules = PathRules {
        read_deny: vec!["**/private".into(), "**/absent".into()],
        ..PathRules::default()
    };
    let ws = Workspace::open(&fx.root, PathGuard::new(&rules, None).expect("guard")).expect("ws");
    assert!(ws.command_dir(Some("sub")).is_ok());
    for dir in ["private", "absent"] {
        let err = ws.command_dir(Some(dir)).expect_err(dir).to_string();
        assert!(err.contains("read_deny"), "{err}");
    }
}
