//! Keys that a program prints (`api_key_command`): a cloud's short-lived token, or one from a password manager.
//!
//! The program is the user's own choice and needs the network and their sign-ins (`gcloud`, `az`, `op`), so it runs
//! outside the sandbox. That is why only the user's config can name one: nothing the model or a project writes ends
//! up here. It doesn't start in the workspace either, where a repository could leave files for it to pick up.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use tokio::io::AsyncReadExt;

/// How long a key is used before the program runs again. Programs rarely say when a key expires, and cloud tokens
/// last at least this long after they are handed out.
const KEEP: Duration = Duration::from_secs(5 * 60);
/// Long enough to unlock a password manager with a fingerprint.
const TIMEOUT: Duration = Duration::from_secs(60);
const MAX_OUTPUT: u64 = 64 * 1024;

#[derive(Default)]
struct Kept {
    key: Option<(String, Instant)>,
}

pub(crate) struct KeyCommand {
    argv: Vec<String>,
    timeout: Duration,
    /// Held while the program runs, so requests at the same time wait for one run instead of starting their own.
    kept: tokio::sync::Mutex<Kept>,
}

impl std::fmt::Debug for KeyCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyCommand")
            .field("program", &self.argv.first())
            .finish_non_exhaustive()
    }
}

impl KeyCommand {
    fn new(argv: &[String], timeout: Duration) -> Self {
        Self {
            argv: argv.to_vec(),
            timeout,
            kept: tokio::sync::Mutex::default(),
        }
    }

    /// The one for `argv` in this process: subagents and other chats use the same key instead of asking a password
    /// manager again.
    pub(crate) fn shared(argv: &[String]) -> Arc<Self> {
        static ALL: LazyLock<Mutex<HashMap<Vec<String>, Arc<KeyCommand>>>> =
            LazyLock::new(Mutex::default);
        smith_util::lock(&ALL)
            .entry(argv.to_vec())
            .or_insert_with(|| Arc::new(Self::new(argv, TIMEOUT)))
            .clone()
    }

    /// The key, from the last run if that was recent. `refused`: a key the server didn't take, so not that one.
    pub(crate) async fn key(&self, refused: Option<&str>) -> Result<String, String> {
        let mut kept = self.kept.lock().await;
        if let Some((key, since)) = &kept.key
            && since.elapsed() < KEEP
            && refused != Some(key)
        {
            return Ok(key.clone());
        }
        kept.key = None;
        let key = self.run().await?;
        kept.key = Some((key.clone(), Instant::now()));
        Ok(key)
    }

    /// Runs the program. Errors say what went wrong but never what it printed, which may be the key.
    async fn run(&self) -> Result<String, String> {
        let (program, args) = self.argv.split_first().ok_or("it is empty")?;
        let found = if cfg!(windows) {
            let path = std::env::var_os("PATH").unwrap_or_default();
            on_path(program, std::env::split_paths(&path))
        } else {
            None
        };
        let mut command =
            tokio::process::Command::new(found.unwrap_or_else(|| PathBuf::from(program)));
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let home = std::env::home_dir().filter(|h| h.is_dir());
        command.current_dir(home.ok_or("there is no home folder to run it in")?);
        let mut child = command
            .spawn()
            .map_err(|e| format!("{program} couldn't be started: {e}"))?;
        let mut stdout = child.stdout.take().ok_or("its output can't be read")?;
        let work = async {
            let mut out = Vec::new();
            (&mut stdout).take(MAX_OUTPUT).read_to_end(&mut out).await?;
            // Closed before waiting: a program that prints more than that would wait for a reader forever.
            drop(stdout);
            Ok::<_, std::io::Error>((out, child.wait().await?))
        };
        let (out, status) = tokio::time::timeout(self.timeout, work)
            .await
            .map_err(|_| format!("{program} didn't finish in {}s", self.timeout.as_secs()))?
            .map_err(|e| format!("{program}: {e}"))?;
        if !status.success() {
            return Err(format!(
                "{program} failed ({status}); run it yourself to see why"
            ));
        }
        let key = std::str::from_utf8(&out).unwrap_or_default().trim();
        if key.is_empty() || !key.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(format!(
                "{program} must print the key and nothing else; run it yourself to see what it prints"
            ));
        }
        Ok(key.to_owned())
    }
}

/// The file that `program` names on Windows, which starts only `.exe` files by their bare name: gcloud and az are
/// `.cmd` files. A folder that depends on where smith was started, which could be a repository, is left out.
fn on_path(program: &str, folders: impl Iterator<Item = PathBuf>) -> Option<PathBuf> {
    if program.contains(['/', '\\']) {
        return None;
    }
    let names: Vec<String> = match Path::new(program).extension() {
        Some(_) => vec![program.to_owned()],
        None => ["exe", "cmd", "bat"]
            .map(|ext| format!("{program}.{ext}"))
            .into(),
    };
    folders
        .filter(|folder| folder.is_absolute())
        .flat_map(|folder| {
            names
                .iter()
                .map(move |name| folder.join(name))
                .collect::<Vec<_>>()
        })
        .find(|file| file.is_file())
}

#[cfg(test)]
mod path_tests {
    use super::*;

    #[test]
    fn windows_scripts_are_found_by_their_bare_name() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        for folder in [&a, &b] {
            std::fs::create_dir(folder).expect("mkdir");
        }
        // gcloud's folder has a shell script of the same name next to it, which Windows can't start.
        std::fs::write(a.join("gcloud"), "").expect("write");
        std::fs::write(a.join("gcloud.cmd"), "").expect("write");
        std::fs::write(b.join("gcloud.exe"), "").expect("write");
        let find = |program| on_path(program, [a.clone(), b.clone()].into_iter());
        assert_eq!(find("gcloud"), Some(a.join("gcloud.cmd")), "PATH's order");
        assert_eq!(find("gcloud.exe"), Some(b.join("gcloud.exe")));
        assert_eq!(find("az"), None);
        assert_eq!(find("a/gcloud"), None, "a path is used as it is");
        assert_eq!(on_path("Cargo", [PathBuf::from(".")].into_iter()), None);
        assert_eq!(
            on_path("Cargo.toml", [PathBuf::from(".")].into_iter()),
            None
        );
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn a_script_prints_the_key() {
        let dir = tempfile::tempdir().expect("tempdir");
        let script = dir.path().join("key.cmd");
        std::fs::write(&script, "@echo key-%1\r\n").expect("write");
        let argv = [script.display().to_string(), "1".to_owned()];
        let key = KeyCommand::new(&argv, TIMEOUT).key(None).await;
        assert_eq!(key.as_deref(), Ok("key-1"));
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn sh(script: &str, timeout: Duration) -> KeyCommand {
        KeyCommand::new(&["/bin/sh", "-c", script].map(str::to_owned), timeout)
    }

    #[tokio::test]
    async fn a_key_is_kept_until_it_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let count = dir.path().join("runs");
        let command = sh(
            &format!(
                "echo x >> {0}; echo \"key-$(wc -l < {0} | tr -d ' ')\"",
                count.display()
            ),
            TIMEOUT,
        );
        assert_eq!(command.key(None).await.as_deref(), Ok("key-1"));
        assert_eq!(command.key(None).await.as_deref(), Ok("key-1"), "kept");
        assert_eq!(command.key(Some("key-1")).await.as_deref(), Ok("key-2"));
        // Another request that was refused with the old key gets the new one without a run of its own.
        assert_eq!(command.key(Some("key-1")).await.as_deref(), Ok("key-2"));
    }

    #[tokio::test]
    async fn failures_never_show_what_was_printed() {
        for script in [
            "echo secret-key; echo secret-key >&2; exit 3",
            "echo secret-key; echo two",
            "echo 'secret key'",
            "true",
        ] {
            let error = sh(script, TIMEOUT).key(None).await.expect_err(script);
            assert!(!error.contains("secret"), "{error}");
        }
        let slow = sh("sleep 30", Duration::from_millis(200));
        let error = slow.key(None).await.expect_err("too slow");
        assert!(error.contains("didn't finish"), "{error}");
    }

    #[tokio::test]
    async fn it_runs_in_the_home_folder() {
        let home = dunce::canonicalize(std::env::home_dir().expect("home")).expect("home");
        let script = format!("[ \"$(pwd -P)\" = '{}' ] && echo yes", home.display());
        assert_eq!(sh(&script, TIMEOUT).key(None).await.as_deref(), Ok("yes"));
    }
}
