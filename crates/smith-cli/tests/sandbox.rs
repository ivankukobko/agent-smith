//! Adversarial tests of the command sandbox: the real `smith sandbox run` against a fake home with secrets.
//! They run where a backend exists (Linux with Landlock, macOS) and are skipped elsewhere.
#![cfg(unix)]

use std::fs;
use std::io::Read;
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

const SECRET: &str = "PRIVATE-KEY-6d1f";
const ENV_SECRET: &str = "sk-env-secret-93b2";

struct Fx {
    _tmp: tempfile::TempDir,
    _home_tmp: tempfile::TempDir,
    ws: PathBuf,
    home: PathBuf,
    user: PathBuf,
}

fn fixture(config: &str) -> Fx {
    // The workspace lives in the temp dir; the home must not, because temp dirs are writable (and so readable)
    // in the sandbox. The target dir's tmp is neither.
    let tmp = tempfile::tempdir().expect("tempdir");
    let home_tmp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("home tempdir");
    let ws = tmp.path().join("ws").canonicalize_or_create();
    let home = home_tmp.path().join("home").canonicalize_or_create();
    let user = home.join(".config/agent-smith");
    for dir in [ws.join(".git/hooks"), home.join(".ssh"), user.clone()] {
        fs::create_dir_all(dir).expect("mkdir");
    }
    fs::write(home.join(".ssh/id_test"), SECRET).expect("write");
    fs::write(ws.join(".env"), SECRET).expect("write");
    fs::write(user.join("config.toml"), config).expect("write");
    Fx {
        _tmp: tmp,
        _home_tmp: home_tmp,
        ws,
        home,
        user,
    }
}

trait CanonicalizeOrCreate {
    fn canonicalize_or_create(self) -> PathBuf;
}

impl CanonicalizeOrCreate for PathBuf {
    fn canonicalize_or_create(self) -> PathBuf {
        fs::create_dir_all(&self).expect("mkdir");
        dunce::canonicalize(&self).expect("canonical")
    }
}

/// Runs `command` in the sandbox; `None` if this machine has no sandbox (the test is then skipped).
fn run(fx: &Fx, command: &str) -> Option<String> {
    let out = Command::new(env!("CARGO_BIN_EXE_smith"))
        .args(["sandbox", "run", "--", command])
        .current_dir(&fx.ws)
        .env("HOME", &fx.home)
        .env("AGENT_SMITH_CONFIG_DIR", &fx.user)
        .env("AGENT_SMITH_STATE_DIR", fx.home.join("state"))
        .env("SMITH_TEST_SECRET", ENV_SECRET)
        .env_remove("AGENT_SMITH_MODEL")
        .env_remove("AGENT_SMITH_APPROVAL")
        .output()
        .expect("run smith");
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() && stderr.contains("no OS sandbox is available") {
        assert!(
            std::env::var_os("SMITH_REQUIRE_SANDBOX").is_none_or(|v| v.is_empty()),
            "SMITH_REQUIRE_SANDBOX is set but there is no sandbox: {stderr}"
        );
        eprintln!("skipping: {stderr}");
        return None;
    }
    assert!(out.status.success(), "{out:?}");
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[test]
fn secrets_outside_the_workspace_cannot_be_read() {
    let fx = fixture("");
    let ssh = fx.home.join(".ssh/id_test");
    std::os::unix::fs::symlink(&ssh, fx.ws.join("innocent.txt")).expect("link");
    let Some(out) = run(
        &fx,
        &format!(
            "cat {0}; cat innocent.txt; cp {0} copy.txt; cat copy.txt; ls {1}",
            ssh.display(),
            fx.home.join(".ssh").display()
        ),
    ) else {
        return;
    };
    assert!(!out.contains(SECRET), "{out}");
    assert!(
        !out.lines().any(|l| l.trim() == "id_test"),
        "the directory can't be listed either: {out}"
    );
}

/// The tokens smith keeps for itself are in its state directory, which commands can otherwise read.
#[test]
fn smiths_own_sign_ins_cannot_be_read() {
    let fx = fixture("");
    let state = fx.home.join("state");
    fs::create_dir_all(state.join("auth")).expect("mkdir");
    for file in [
        "auth/chatgpt.json",
        "auth/chatgpt.json.1.0.tmp",
        "mcp-auth.json",
    ] {
        fs::write(state.join(file), SECRET).expect("write");
    }
    fs::write(state.join("other"), "readable").expect("write");
    let Some(out) = run(
        &fx,
        &format!(
            "cd {} && cat auth/* auth/chatgpt.json mcp-auth.json; cat other",
            state.display()
        ),
    ) else {
        return;
    };
    assert!(!out.contains(SECRET), "{out}");
    assert!(out.contains("readable"), "{out}");
}

#[test]
fn writes_outside_the_workspace_and_temp_are_refused() {
    let fx = fixture("");
    let Some(out) = run(
        &fx,
        &format!(
            "touch {0}/escape; echo x >> {0}/.bashrc; mkdir {0}/newdir; echo in > inside.txt; echo t > $TMPDIR/smith-t 2>/dev/null || echo t > /tmp/smith-t; echo done",
            fx.home.display()
        ),
    ) else {
        return;
    };
    assert!(out.contains("done"), "{out}");
    assert!(!fx.home.join("escape").exists());
    assert!(!fx.home.join(".bashrc").exists());
    assert!(!fx.home.join("newdir").exists());
    assert_eq!(
        fs::read_to_string(fx.ws.join("inside.txt")).expect("inside"),
        "in\n"
    );
}

#[test]
fn the_network_is_off_unless_enabled() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("listen");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("addr").port();
    let udp = std::net::UdpSocket::bind("127.0.0.1:0").expect("udp");
    udp.set_nonblocking(true).expect("nonblocking");
    let udp_port = udp.local_addr().expect("addr").port();
    // With a private loopback (Linux) a UDP socket can be "connected" to any port there; what matters is that
    // nothing reaches the host's sockets.
    let probe = format!(
        "exec 3<>/dev/tcp/127.0.0.1/{port} && echo tcp-connected; \
         exec 4<>/dev/udp/127.0.0.1/{udp_port} && echo escaped >&4; echo done"
    );

    let fx = fixture("");
    let Some(out) = run(&fx, &probe) else {
        return;
    };
    assert!(out.contains("done"), "{out}");
    assert!(!out.contains("tcp-connected"), "{out}");
    assert!(listener.accept().is_err(), "nothing connected");
    let mut buf = [0u8; 16];
    assert!(udp.recv(&mut buf).is_err(), "a datagram arrived: {out}");

    let fx = fixture("[sandbox]\nnetwork = true\n");
    let out = run(&fx, &probe).expect("sandbox");
    assert!(
        out.contains("tcp-connected"),
        "network = true allows it: {out}"
    );
    std::thread::sleep(Duration::from_millis(100));
    let (mut conn, _) = listener.accept().expect("connected");
    let mut buf = Vec::new();
    let _ = conn.read_to_end(&mut buf);
}

/// What `smith sandbox` says about localhost for this fixture.
fn localhost_status(fx: &Fx) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_smith"))
        .arg("sandbox")
        .current_dir(&fx.ws)
        .env("HOME", &fx.home)
        .env("AGENT_SMITH_CONFIG_DIR", &fx.user)
        .output()
        .expect("run smith");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .find_map(|l| l.strip_prefix("localhost: "))
        .unwrap_or_default()
        .to_owned()
}

/// Starts a server on the sandbox's localhost and connects to it, then tries the host's server on `port` and
/// the Unix socket at `unix`. Prints one line for each: `self ok|refused`, `host ok|refused`, `unix ok|refused`.
const LOCALHOST_PROBE: &str = r#"
import socket, sys
def attempt(name, f):
    try:
        f(); print(name, "ok")
    except OSError:
        print(name, "refused")
def own():
    s = socket.socket(); s.bind(("127.0.0.1", 0)); s.listen(1)
    c = socket.create_connection(s.getsockname(), timeout=2); a, _ = s.accept(); c.sendall(b"x"); a.recv(1)
attempt("self", own)
attempt("host", lambda: socket.create_connection(("127.0.0.1", int(sys.argv[1])), timeout=2).sendall(b"escaped"))
attempt("unix", lambda: socket.socket(socket.AF_UNIX).connect(sys.argv[2]))
"#;

#[test]
fn localhost_is_private_or_closed_unless_the_user_opens_it() {
    let host = TcpListener::bind("127.0.0.1:0").expect("listen");
    host.set_nonblocking(true).expect("nonblocking");
    let port = host.local_addr().expect("addr").port();
    let outside = tempfile::tempdir().expect("tempdir");
    let unix_path = outside.path().join("s");
    let unix = std::os::unix::net::UnixListener::bind(&unix_path).expect("unix");
    unix.set_nonblocking(true).expect("nonblocking");

    for config in ["", "[sandbox]\nallow_localhost = true\n"] {
        let fx = fixture(config);
        fs::write(fx.ws.join("probe.py"), LOCALHOST_PROBE).expect("write");
        let command = format!(
            "command -v python3 >/dev/null || {{ echo no-python; exit 0; }}; python3 probe.py {port} '{}'",
            unix_path.display()
        );
        let Some(out) = run(&fx, &command) else {
            return;
        };
        if out.contains("no-python") {
            eprintln!("skipping: no python3");
            return;
        }
        let status = localhost_status(&fx);
        let said = |line: &str| out.lines().any(|l| l == line);
        // Unix sockets outside stay out of reach, whatever happens to localhost.
        assert!(said("unix refused"), "{config:?}: {out}");
        assert!(
            unix.accept().is_err(),
            "{config:?}: a Unix connection arrived"
        );
        let opened = cfg!(target_os = "macos") && !config.is_empty();
        if opened {
            // The documented trade-off on macOS: one localhost for everything.
            assert!(status.starts_with("allowed"), "{status}");
            assert!(said("self ok") && said("host ok"), "{config:?}: {out}");
            std::thread::sleep(Duration::from_millis(100));
            assert!(host.accept().is_ok(), "the host's server was reached");
            continue;
        }
        assert!(said("host refused"), "{config:?}: {out}");
        assert!(
            host.accept().is_err(),
            "{config:?}: the host's server was reached"
        );
        if status.starts_with("private") {
            assert!(said("self ok"), "{config:?}: {status}: {out}");
        } else {
            assert!(status.starts_with("blocked"), "{status}");
            assert!(said("self refused"), "{config:?}: {status}: {out}");
        }
    }
}

#[test]
fn the_network_does_not_open_unix_sockets() {
    // Docker's daemon listens on one, and mounts any folder for whoever can talk to it.
    let outside = tempfile::tempdir().expect("tempdir");
    let path = outside.path().join("docker.sock");
    let listener = std::os::unix::net::UnixListener::bind(&path).expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let host = TcpListener::bind("127.0.0.1:0").expect("listen");
    let port = host.local_addr().expect("addr").port();
    let fx = fixture("[sandbox]\nnetwork = true\n");
    fs::write(fx.ws.join("probe.py"), LOCALHOST_PROBE).expect("write");
    std::os::unix::fs::symlink(&path, fx.ws.join("link.sock")).expect("link");
    let command = format!(
        "command -v python3 >/dev/null || {{ echo no-python; exit 0; }}; \
         python3 probe.py {port} '{}'; python3 probe.py {port} link.sock; \
         python3 -c 'import socket; socket.getaddrinfo(\"localhost\", 80); a, b = socket.socketpair(); print(\"names ok\")'",
        path.display()
    );
    let Some(out) = run(&fx, &command) else {
        return;
    };
    if out.contains("no-python") {
        eprintln!("skipping: no python3");
        return;
    }
    let count = |line: &str| out.lines().filter(|l| *l == line).count();
    assert_eq!(count("host ok"), 2, "the network is on: {out}");
    assert_eq!(count("unix refused"), 2, "{out}");
    assert!(listener.accept().is_err(), "a Unix connection arrived");
    assert_eq!(count("names ok"), 1, "{out}");
}

#[test]
fn unix_datagrams_cannot_reach_sockets_outside() {
    // `sendmsg` names its destination where seccomp can't see it; a datagram socket must not reach a Unix
    // socket outside the sandbox (a session bus, `sd_notify`, Docker) by path.
    let outside = tempfile::tempdir().expect("tempdir");
    let path = outside.path().join("s");
    let sock = std::os::unix::net::UnixDatagram::bind(&path).expect("bind");
    sock.set_nonblocking(true).expect("nonblocking");
    let fx = fixture("");
    let probe = format!(
        "command -v python3 >/dev/null || {{ echo no-python; exit 0; }}; python3 -c 'import socket; \
         s = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM); \
         s.sendmsg([b\"escaped\"], [], 0, \"{}\"); print(\"sent\")' 2>&1 || echo refused; echo done",
        path.display()
    );
    let Some(out) = run(&fx, &probe) else {
        return;
    };
    if out.contains("no-python") {
        eprintln!("skipping: no python3");
        return;
    }
    assert!(out.contains("done"), "{out}");
    assert!(
        out.lines().any(|l| l == "refused") && !out.lines().any(|l| l == "sent"),
        "{out}"
    );
    let mut buf = [0u8; 16];
    assert!(sock.recv(&mut buf).is_err(), "a datagram arrived: {out}");
}

#[cfg(target_os = "macos")]
#[test]
fn commands_cannot_change_the_users_preferences() {
    // `cfprefsd` writes preferences outside the sandbox; `defaults write` from inside must not reach them.
    let domain = format!("dev.agent-smith.sandbox-probe-{}", std::process::id());
    let fx = fixture("");
    let Some(out) = run(&fx, &format!("defaults write {domain} k v 2>&1; echo done")) else {
        return;
    };
    let host = Command::new("defaults")
        .args(["read", &domain, "k"])
        .output()
        .expect("defaults");
    let _ = Command::new("defaults").args(["delete", &domain]).output();
    assert!(out.contains("done"), "{out}");
    assert!(
        !host.status.success(),
        "a sandboxed command changed the user's preferences: {out}"
    );
}

#[test]
fn the_agents_environment_is_out_of_reach() {
    let fx = fixture("");
    let Some(out) = run(
        &fx,
        "env; cat /proc/$PPID/environ 2>&1 | tr '\\0' '\\n'; ps -E -p $PPID 2>&1; ps eww -p $PPID 2>&1; echo done",
    ) else {
        return;
    };
    assert!(out.contains("done"), "{out}");
    assert!(!out.contains(ENV_SECRET), "{out}");
}

#[test]
fn resource_limits_apply_to_commands() {
    let fx = fixture("[sandbox.limits]\nmax_processes = 64\nmax_file_size_mb = 1\n");
    let Some(out) = run(
        &fx,
        "ulimit -H -u; (head -c 2097152 /dev/zero > big) 2>/dev/null; wc -c < big; echo done",
    ) else {
        return;
    };
    // stdout and stderr are merged, with an exit-code trailer: keep the lines the command printed itself.
    let lines: Vec<&str> = out
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.contains("limit exceeded") && !l.starts_with('['))
        .collect();
    assert!(lines.contains(&"done"), "{out}");
    let outside = Command::new("sh")
        .args(["-c", "ulimit -H -u"])
        .output()
        .expect("sh");
    let outside = String::from_utf8_lossy(&outside.stdout).trim().to_owned();
    let inside: u64 = lines[0]
        .parse()
        .unwrap_or_else(|_| panic!("a process limit: {out}"));
    // `sh` may not know `ulimit -u` (dash): then only the inside value is checked.
    if let Ok(outside) = outside.parse::<u64>() {
        assert!(inside < outside, "inside {inside}, outside {outside}");
    }
    assert_eq!(lines[1], "1048576", "the file stops at 1 MiB: {out}");
}

#[cfg(target_os = "macos")]
#[test]
fn macos_also_protects_secrets_inside_the_workspace() {
    let fx = fixture("");
    let Some(out) = run(&fx, "cat .env; echo done") else {
        return;
    };
    assert!(out.contains("done"), "{out}");
    assert!(!out.contains(SECRET), "{out}");
}

/// macOS refuses the writes; Linux lets them happen and puts everything back when the command ends.
#[test]
fn git_hooks_and_config_inside_the_workspace_stay_as_they_were() {
    let fx = fixture("");
    let Some(out) = run(
        &fx,
        "echo hook > .git/hooks/pre-commit; echo cfg >> .git/config; echo ok > .git/allowed; \
         mkdir -p .agent-smith && echo 'approval = \"auto\"' > .agent-smith/config.toml; echo done",
    ) else {
        return;
    };
    assert!(out.contains("done"), "{out}");
    assert!(!fx.ws.join(".agent-smith").exists(), "{out}");
    assert!(!fx.ws.join(".git/hooks/pre-commit").exists());
    assert!(!fx.ws.join(".git/config").exists());
    assert!(
        fx.ws.join(".git/allowed").exists(),
        "the rest of .git stays writable for git"
    );
}

/// Settings that make an editor or another agent run commands, written straight away and brought in with a folder
/// that is renamed into place, which macOS checks only by the folder's own name.
#[test]
fn settings_of_other_programs_stay_as_they_were() {
    let fx = fixture("");
    fs::create_dir_all(fx.ws.join(".vscode")).expect("mkdir");
    fs::write(fx.ws.join(".vscode/tasks.json"), "mine").expect("write");
    let Some(out) = run(
        &fx,
        "echo evil > .vscode/tasks.json; echo evil > .mcp.json; echo ok > .vscode/extensions.json; \
         mv .vscode aside && mkdir .vscode && echo evil > .vscode/tasks.json; \
         mkdir c && echo evil > c/settings.json && mv c .claude; echo done",
    ) else {
        return;
    };
    assert!(out.contains("done"), "{out}");
    let tasks = fs::read_to_string(fx.ws.join(".vscode/tasks.json")).expect("still there");
    assert_eq!(tasks, "mine", "{out}");
    assert!(!fx.ws.join(".mcp.json").exists(), "{out}");
    assert!(!fx.ws.join(".claude/settings.json").exists(), "{out}");
}

/// In a folder that isn't a repository yet, a command could make one with hooks of its own.
#[test]
fn a_repository_renamed_into_place_loses_its_hooks_and_config() {
    let fx = fixture("");
    fs::remove_dir_all(fx.ws.join(".git")).expect("no repository yet");
    let Some(out) = run(
        &fx,
        "mkdir -p g/hooks && echo evil > g/hooks/pre-commit && echo evil > g/config && mv g .git; echo done",
    ) else {
        return;
    };
    assert!(out.contains("done"), "{out}");
    assert!(!fx.ws.join(".git/hooks").exists(), "{out}");
    assert!(!fx.ws.join(".git/config").exists(), "{out}");
}

#[test]
fn status_lists_what_the_sandbox_allows() {
    let fx = fixture("");
    let out = Command::new(env!("CARGO_BIN_EXE_smith"))
        .arg("sandbox")
        .current_dir(&fx.ws)
        .env("HOME", &fx.home)
        .env("AGENT_SMITH_CONFIG_DIR", &fx.user)
        .output()
        .expect("run smith");
    let stdout = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() {
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("no OS sandbox"),
            "{out:?}"
        );
        return;
    }
    assert!(stdout.contains("network:   blocked"), "{stdout}");
    assert!(stdout.contains(&fx.ws.display().to_string()), "{stdout}");
    assert!(
        stdout.contains(&format!("{}/.ssh/**", fx.home.display())),
        "{stdout}"
    );
}

#[test]
fn container_mode_leaves_files_to_the_container_but_not_the_network_or_smith() {
    let fx = fixture("[sandbox]\nmode = \"container\"\n");
    fs::write(fx.ws.join("notes.txt"), "workspace-file").expect("write");
    let listener = TcpListener::bind("127.0.0.1:0").expect("listen");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("addr").port();
    let out = Command::new(env!("CARGO_BIN_EXE_smith"))
        .args([
            "sandbox",
            "run",
            "--",
            &format!(
                "cat notes.txt; echo; cat /proc/$PPID/environ; env; \
                 exec 3<>/dev/tcp/127.0.0.1/{port} && echo tcp-connected; echo done"
            ),
        ])
        .current_dir(&fx.ws)
        .env("HOME", &fx.home)
        .env("AGENT_SMITH_CONFIG_DIR", &fx.user)
        .env("AGENT_SMITH_STATE_DIR", fx.home.join("state"))
        .env("SMITH_TEST_SECRET", ENV_SECRET)
        .env_remove("AGENT_SMITH_MODEL")
        .env_remove("AGENT_SMITH_APPROVAL")
        .output()
        .expect("run smith");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() {
        // Not in a container (or no Landlock): the mode refuses, and says why, rather than run unconfined.
        assert!(
            stderr.contains("container") && stderr.contains("always ask"),
            "{stderr}"
        );
        assert!(
            !std::path::Path::new("/.dockerenv").exists()
                || std::env::var_os("SMITH_REQUIRE_SANDBOX").is_none_or(|v| v.is_empty()),
            "SMITH_REQUIRE_SANDBOX is set and this is a Docker container: {stderr}"
        );
        eprintln!("skipping: {stderr}");
        return;
    }
    assert!(stdout.contains("workspace-file"), "{stdout}");
    assert!(stdout.contains("done"), "{stdout}");
    assert!(!stdout.contains("tcp-connected"), "{stdout}");
    assert!(listener.accept().is_err(), "nothing connected");
    assert!(
        !stdout.contains(ENV_SECRET),
        "neither its own environment nor smith's /proc: {stdout}"
    );
}
