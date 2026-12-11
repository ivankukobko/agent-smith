//! The OS sandbox for commands: Landlock + seccomp on Linux, Seatbelt on macOS.
//!
//! A [`Sandbox`] turns `program args…` into a command line that runs it confined:
//! - **Linux:** the `smith` binary re-executes itself as a helper (`smith __sandbox-exec <spec> program args…`)
//!   that restricts itself with Landlock (file access) and seccomp (network), then `exec`s the program. The
//!   restrictions are inherited by everything it starts and can't be lifted.
//! - **macOS:** `/usr/bin/sandbox-exec -p <profile> program args…` with a generated Seatbelt profile.
//!
//! What a sandboxed command may do is a [`Spec`]: read everything except denied paths, write only the writable
//! roots (workspace, temp dirs, tool caches), and no network unless enabled. See `docs/THREAT_MODEL.md` for what
//! each platform can and cannot enforce.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[cfg(target_os = "linux")]
mod linux;
mod seatbelt;

pub use seatbelt::profile as seatbelt_profile;

/// First argument of the Linux helper invocation. Hidden from `smith --help`.
pub const HELPER_ARG: &str = "__sandbox-exec";

/// Which isolation this machine provides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Backend {
    LinuxLandlock,
    MacosSeatbelt,
}

impl Backend {
    /// The backend available here, if any. Cheap enough to call once per session.
    pub fn detect() -> Option<Self> {
        #[cfg(target_os = "linux")]
        if linux::available() {
            return Some(Backend::LinuxLandlock);
        }
        #[cfg(target_os = "macos")]
        if seatbelt::available() {
            return Some(Backend::MacosSeatbelt);
        }
        None
    }

    pub fn describe(self) -> &'static str {
        match self {
            Backend::LinuxLandlock => "Linux Landlock + seccomp",
            Backend::MacosSeatbelt => "macOS Seatbelt (sandbox-exec)",
        }
    }
}

/// What a sandboxed command may do.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Spec {
    /// Directories (or files) the command may read, write and execute in: the workspace, temp dirs, caches.
    pub writable: Vec<PathBuf>,
    /// Glob patterns that must be neither read nor written: absolute (home already expanded) or starting with
    /// `**/`. Linux enforces the absolute ones outside the writable roots; macOS enforces all of them.
    pub deny: Vec<String>,
    /// Paths inside writable roots that must not be written (`.git/hooks`, `.git/config`, `.agent-smith`).
    /// macOS only: Landlock can't take away part of a writable directory.
    pub protected: Vec<PathBuf>,
    /// Allow network access.
    pub network: bool,
}

impl Spec {
    /// The usual spec for a workspace: writable workspace, temp dirs and the tool caches that exist, the given
    /// deny patterns, `.git/hooks`, `.git/config` and `.agent-smith` protected.
    pub fn for_workspace(
        workspace: &Path,
        home: Option<&Path>,
        deny: Vec<String>,
        extra_writable: &[PathBuf],
        network: bool,
    ) -> Self {
        let workspace = dunce::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
        let mut writable = vec![workspace.clone()];
        let tmpdir = std::env::var_os("TMPDIR").map(PathBuf::from);
        writable.extend(
            [
                "/tmp",
                "/var/tmp",
                "/dev/shm",
                "/private/tmp",
                "/private/var/tmp",
            ]
            .into_iter()
            .map(PathBuf::from)
            .chain(tmpdir),
        );
        if let Some(home) = home {
            // Caches that build tools write even offline (cargo takes a lock in ~/.cargo).
            writable.extend(
                [
                    ".cargo/registry",
                    ".cargo/git",
                    ".cargo/.package-cache",
                    ".cache",
                    ".npm",
                    "Library/Caches",
                ]
                .into_iter()
                .map(|p| home.join(p)),
            );
        }
        writable.extend(extra_writable.iter().cloned());
        let mut writable: Vec<PathBuf> = writable
            .into_iter()
            .filter_map(|p| dunce::canonicalize(p).ok())
            .collect();
        writable.sort();
        writable.dedup();
        let protected = [
            ".git/hooks",
            ".git/config",
            ".git/config.worktree",
            ".agent-smith",
        ]
        .into_iter()
        .map(|p| workspace.join(p))
        .collect();
        Self {
            writable,
            deny,
            protected,
            network,
        }
    }
}

/// A sandbox ready to wrap commands.
#[derive(Debug, Clone)]
pub struct Sandbox {
    backend: Backend,
    spec: Spec,
    /// The `smith` binary, for the Linux helper.
    helper: PathBuf,
}

impl Sandbox {
    pub fn new(backend: Backend, spec: Spec, helper: PathBuf) -> Self {
        Self {
            backend,
            spec,
            helper,
        }
    }

    /// The same sandbox with network access turned on or off.
    #[must_use]
    pub fn with_network(&self, network: bool) -> Self {
        let mut sb = self.clone();
        sb.spec.network = network;
        sb
    }

    pub fn backend(&self) -> Backend {
        self.backend
    }

    pub fn spec(&self) -> &Spec {
        &self.spec
    }

    /// The program and arguments that run `program args` inside the sandbox.
    pub fn wrap(&self, program: &Path, args: &[OsString]) -> (PathBuf, Vec<OsString>) {
        let mut out: Vec<OsString> = Vec::new();
        let runner = match self.backend {
            Backend::LinuxLandlock => {
                out.push(HELPER_ARG.into());
                out.push(serde_json::to_string(&self.spec).unwrap_or_default().into());
                self.helper.clone()
            }
            Backend::MacosSeatbelt => {
                out.push("-p".into());
                out.push(seatbelt::profile(&self.spec).into());
                PathBuf::from(seatbelt::SANDBOX_EXEC)
            }
        };
        out.push(program.as_os_str().to_owned());
        out.extend(args.iter().cloned());
        (runner, out)
    }
}

/// Call first thing in `main`. If this process was started as the sandbox helper, it confines itself and
/// becomes the command; it never returns then. Otherwise it returns at once.
pub fn run_helper_if_requested() {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new(HELPER_ARG)) {
        return;
    }
    #[cfg(target_os = "linux")]
    std::process::exit(linux::helper(args.collect()));
    #[cfg(not(target_os = "linux"))]
    {
        let _ = args;
        eprintln!("smith sandbox: the helper only runs on Linux");
        std::process::exit(126);
    }
}

/// The literal directory a glob starts with (`/home/u/.ssh` for `/home/u/.ssh/**`), if it is absolute.
pub fn literal_prefix(pattern: &str) -> Option<PathBuf> {
    if !pattern.starts_with('/') {
        return None;
    }
    let mut prefix = PathBuf::from("/");
    for part in pattern.split('/').filter(|p| !p.is_empty()) {
        if part.contains(['*', '?', '[', '{']) {
            break;
        }
        prefix.push(part);
    }
    Some(prefix)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_prefixes() {
        assert_eq!(
            literal_prefix("/home/u/.ssh/**"),
            Some(PathBuf::from("/home/u/.ssh"))
        );
        assert_eq!(
            literal_prefix("/home/u/.netrc"),
            Some(PathBuf::from("/home/u/.netrc"))
        );
        assert_eq!(literal_prefix("/home/*/x"), Some(PathBuf::from("/home")));
        assert_eq!(literal_prefix("**/.env"), None);
    }

    #[test]
    fn linux_wrap_passes_the_spec_to_the_helper() {
        let sb = Sandbox::new(
            Backend::LinuxLandlock,
            Spec::default(),
            PathBuf::from("/bin/smith"),
        );
        let (program, args) = sb.wrap(Path::new("/bin/bash"), &["-c".into(), "ls".into()]);
        assert_eq!(program, PathBuf::from("/bin/smith"));
        assert_eq!(args[0], HELPER_ARG);
        let spec: Spec = serde_json::from_str(args[1].to_str().expect("utf-8")).expect("spec");
        assert_eq!(spec, Spec::default());
        assert_eq!(&args[2..], ["/bin/bash", "-c", "ls"]);
    }
}
