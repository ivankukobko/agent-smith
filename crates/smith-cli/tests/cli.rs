//! Runs the real `smith` binary against a temp workspace.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn smith(cwd: &Path, user_dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_smith"))
        .args(args)
        .current_dir(cwd)
        .env("AGENT_SMITH_CONFIG_DIR", user_dir)
        .env_remove("AGENT_SMITH_MODEL")
        .env_remove("AGENT_SMITH_APPROVAL")
        .output()
        .expect("run smith")
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
fn config_show_trust_and_revoke() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let work = tmp.path().join("repo");
    let user = tmp.path().join("user");
    fs::create_dir_all(work.join(".agent-smith")).expect("mkdir");
    fs::write(
        work.join(".agent-smith/config.toml"),
        "[policy.commands]\nallow = [[\"cargo\", \"test\"]]\ndeny = [[\"curl\"]]\n",
    )
    .expect("write");

    let o = smith(&work, &user, &["config", "show"]);
    assert!(o.status.success(), "{o:?}");
    let s = stdout(&o);
    assert!(s.contains("untrusted, can only narrow"), "{s}");
    assert!(s.contains("#   policy.commands.allow"), "{s}");
    assert!(s.contains("[\"curl\"]"), "{s}");
    assert!(!s.contains("[\"cargo\", \"test\"]"), "{s}");

    let o = smith(&work, &user, &["trust"]);
    assert!(o.status.success(), "{o:?}");
    assert!(stdout(&o).contains("policy.commands.allow"));

    let s = stdout(&smith(&work, &user, &["config", "show"]));
    assert!(
        s.contains("(trusted)") && s.contains("[\"cargo\", \"test\"]"),
        "{s}"
    );

    assert!(smith(&work, &user, &["trust", "--revoke"]).status.success());
    assert!(stdout(&smith(&work, &user, &["config", "show"])).contains("untrusted"));
}

#[test]
fn flags_override_and_invalid_config_fails() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let user = tmp.path().join("user");
    let s = stdout(&smith(
        tmp.path(),
        &user,
        &["--approval", "read-only", "config", "show"],
    ));
    assert!(s.contains("approval = \"read-only\""), "{s}");

    let o = smith(tmp.path(), &user, &["--approval", "yolo", "config", "show"]);
    assert!(!o.status.success());

    fs::create_dir_all(&user).expect("mkdir");
    fs::write(
        user.join("config.toml"),
        "[providers.x]\nkind = \"openai\"\napi_key = \"sk-123\"\n",
    )
    .expect("write");
    let o = smith(tmp.path(), &user, &["config", "show"]);
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("must not be written into config"));
}

#[test]
fn schema_is_json_and_unimplemented_commands_exit_2() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let o = smith(tmp.path(), tmp.path(), &["config", "schema"]);
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).expect("json");
    assert_eq!(v["title"], "agent-smith config.toml");
    assert_eq!(
        smith(tmp.path(), tmp.path(), &["doctor"]).status.code(),
        Some(2)
    );
    // `acp` with stdin closed: a clean exit, and nothing but protocol on stdout (here: nothing).
    let o = smith(tmp.path(), tmp.path(), &["acp"]);
    assert!(o.status.success(), "{o:?}");
    assert!(o.stdout.is_empty(), "{o:?}");
}
