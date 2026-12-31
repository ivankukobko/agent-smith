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
fn schema_is_json_and_acp_keeps_stdout_for_the_protocol() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let o = smith(tmp.path(), tmp.path(), &["config", "schema"]);
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).expect("json");
    assert_eq!(v["title"], "agent-smith config.toml");
    // `acp` with stdin closed: a clean exit, and nothing but protocol on stdout (here: nothing).
    let o = smith(tmp.path(), tmp.path(), &["acp"]);
    assert!(o.status.success(), "{o:?}");
    assert!(o.stdout.is_empty(), "{o:?}");
}

#[test]
fn doctor_reports_problems_and_exits_by_them() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let work = tmp.path().join("repo");
    let user = tmp.path().join("user");
    fs::create_dir_all(&work).expect("mkdir");
    fs::create_dir_all(&user).expect("mkdir");

    fs::write(
        user.join("config.toml"),
        "default_model = \"local/m\"\n[providers.local]\nkind = \"openai-compatible\"\n\
         base_url = \"http://127.0.0.1:9/v1\"\n",
    )
    .expect("write");
    let fine = smith(&work, &user, &["doctor", "--offline"]);
    let out = stdout(&fine);
    assert!(fine.status.success(), "{out}");
    assert!(out.contains("✓ default model local/m"), "{out}");
    assert!(out.contains("not contacted: --offline"), "{out}");
    assert!(
        out.contains("\nSandbox\n") && out.contains("\nWorkspace\n"),
        "{out}"
    );

    fs::write(
        user.join("config.toml"),
        "default_model = \"remote/m\"\n[providers.remote]\nkind = \"anthropic\"\n\
         api_key = \"${env:SMITH_DOCTOR_TEST_UNSET_KEY}\"\n\
         [mcp_servers.missing]\ncommand = \"surely-not-a-real-mcp-server-6b1f\"\n",
    )
    .expect("write");
    let broken = smith(&work, &user, &["doctor", "--offline"]);
    let out = stdout(&broken);
    assert_eq!(broken.status.code(), Some(1), "{out}");
    assert!(
        out.contains(
            "✗ remote: api_key: environment variable SMITH_DOCTOR_TEST_UNSET_KEY is not set"
        ),
        "{out}"
    );
    assert!(
        out.contains("✗ missing: `surely-not-a-real-mcp-server-6b1f` isn't installed"),
        "{out}"
    );
    assert!(out.contains("2 problems"), "{out}");
}

#[test]
fn trust_sets_shows_and_takes_back_a_level() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let work = tmp.path().join("repo");
    let user = tmp.path().join("user");
    fs::create_dir_all(work.join(".git")).expect("mkdir");
    fs::create_dir_all(&user).expect("mkdir");
    let config = user.join("config.toml");
    fs::write(&config, "# mine\napproval = \"ask\"\n").expect("write");

    let show = || stdout(&smith(&work, &user, &["trust", "--show"]));
    assert!(show().contains("level:           standard"), "{}", show());

    // No project config is needed, and none becomes trusted.
    let o = smith(&work, &user, &["trust", "--level", "open"]);
    assert!(o.status.success(), "{o:?}");
    assert!(stdout(&o).contains("to the internet"), "{o:?}");
    let s = show();
    for line in [
        "approval mode:   auto",
        "command network: on",
        "project config:  none",
    ] {
        assert!(s.lines().any(|l| l == line), "{line}: {s}");
    }
    assert!(!user.join("trust.toml").exists());

    assert!(
        smith(&work, &user, &["trust", "--level", "standard"])
            .status
            .success()
    );
    assert_eq!(
        fs::read_to_string(&config).expect("read"),
        "# mine\napproval = \"ask\"\n"
    );
    assert!(
        !smith(&work, &user, &["trust", "--level", "yolo"])
            .status
            .success()
    );
}

#[cfg(unix)]
#[test]
fn the_home_directory_cannot_get_a_level() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let user = home.join("config");
    fs::create_dir_all(&user).expect("mkdir");
    let o = Command::new(env!("CARGO_BIN_EXE_smith"))
        .args(["trust", "--level", "relaxed"])
        .current_dir(&home)
        .env("HOME", &home)
        .env("AGENT_SMITH_CONFIG_DIR", &user)
        .output()
        .expect("run smith");
    assert!(!o.status.success());
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("your home directory"), "{err}");
    assert!(!user.join("config.toml").exists());
}
