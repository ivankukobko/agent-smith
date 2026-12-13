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

mod guard;
#[cfg(unix)]
mod limits;
#[cfg(target_os = "linux")]
mod linux;
mod seatbelt;

pub use guard::Guard;
pub use seatbelt::profile as seatbelt_profile;

/// First argument of the Linux helper invocation. Hidden from `smith --help`.
pub const HELPER_ARG: &str = "__sandbox-exec";

/// `smith __sandbox-loopback-probe` (Linux): whether commands here can get a private localhost.
const LOOPBACK_PROBE_ARG: &str = "__sandbox-loopback-probe";

/// Which isolation this machine provides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Backend {
    LinuxLandlock,
    MacosSeatbelt,
    /// smith itself runs in a container, which is what limits the files commands reach (`sandbox.mode =
    /// "container"`). Linux only: commands still get no network and can't reach smith's process (Landlock and
    /// seccomp, without file rules).
    Container,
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

    /// The container backend, if smith runs in a Linux container; otherwise why not.
    pub fn detect_container() -> Result<Self, String> {
        #[cfg(target_os = "linux")]
        {
            if !linux::in_container() {
                return Err("sandbox.mode is \"container\" but smith doesn't seem to run in one (no /.dockerenv, \
                     /run/.containerenv, `container` variable or container cgroup)"
                    .into());
            }
            if !linux::available() {
                return Err(
                    "the container sandbox needs Landlock (kernel 5.13+) and seccomp, \
                     which this kernel or architecture doesn't have"
                        .into(),
                );
            }
            Ok(Backend::Container)
        }
        #[cfg(not(target_os = "linux"))]
        Err(
            "sandbox.mode is \"container\", which is for smith running inside a Linux container \
             (scripts/smith-docker)"
                .into(),
        )
    }

    pub fn describe(self) -> &'static str {
        match self {
            Backend::LinuxLandlock => "Linux Landlock + seccomp",
            Backend::MacosSeatbelt => "macOS Seatbelt (sandbox-exec)",
            Backend::Container => "the container smith runs in, + seccomp",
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
    /// macOS denies the writes; Linux, where Landlock can't take away part of a writable directory, and the
    /// container backend put back what a command changed (see [`Sandbox::guard`]).
    pub protected: Vec<PathBuf>,
    /// Allow network access.
    pub network: bool,
    /// macOS, without `network`: commands may still use localhost, the same one every service on the machine
    /// listens on. Linux ignores it: there commands without the network always get a private localhost, where
    /// the kernel allows one (see [`Sandbox::localhost`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub localhost: bool,
    /// Leave files to the container smith runs in: no file rules, so `writable`, `deny` and `protected` don't
    /// apply (the container backend).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub container: bool,
    /// Resource limits for the command and everything it starts.
    #[serde(default, skip_serializing_if = "Limits::is_none")]
    pub limits: Limits,
}

/// Resource limits (`setrlimit`) for a sandboxed command; 0 means no limit. Each applies per process except
/// `processes`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    /// How many more processes (threads, on Linux) the user may have while the command runs: stops fork bombs.
    /// Not applied in the container backend, where the container's own limit (`--pids-limit`) is what counts.
    pub processes: u64,
    /// Largest file a process may write, in MiB (`RLIMIT_FSIZE`; the process gets `SIGXFSZ`).
    pub file_size_mb: u64,
    /// Memory a process may allocate, in MiB (`RLIMIT_DATA`). Linux only: macOS doesn't enforce it.
    pub memory_mb: u64,
    /// CPU time a process may use, in seconds (`RLIMIT_CPU`; the process gets `SIGXCPU`).
    pub cpu_seconds: u64,
}

impl Limits {
    pub fn is_none(&self) -> bool {
        *self == Self::default()
    }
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
        let protected = protected_paths(&workspace);
        Self {
            writable,
            deny,
            protected,
            network,
            localhost: false,
            container: false,
            limits: Limits::default(),
        }
    }

    /// The spec for the container backend: the network setting, and the workspace's protected paths, which the
    /// container can't protect (they are guarded instead, see [`Sandbox::guard`]).
    pub fn for_container(workspace: &Path, network: bool) -> Self {
        let workspace = dunce::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
        Self {
            network,
            container: true,
            protected: protected_paths(&workspace),
            ..Self::default()
        }
    }
}

/// Paths in a workspace that commands must not change: git hooks and config (which run code outside the sandbox
/// the next time *you* use git) and smith's project config.
pub fn protected_paths(workspace: &Path) -> Vec<PathBuf> {
    [
        ".git/hooks",
        ".git/config",
        ".git/config.worktree",
        ".agent-smith",
    ]
    .into_iter()
    .map(|p| workspace.join(p))
    .collect()
}

/// A sandbox ready to wrap commands.
#[derive(Debug, Clone)]
pub struct Sandbox {
    backend: Backend,
    spec: Spec,
    /// The `smith` binary, for the Linux helper.
    helper: PathBuf,
    /// Whether commands get a private localhost on Linux, found out the first time it's asked.
    loopback: std::sync::OnceLock<bool>,
}

impl Sandbox {
    pub fn new(backend: Backend, spec: Spec, helper: PathBuf) -> Self {
        Self {
            backend,
            spec,
            helper,
            loopback: std::sync::OnceLock::new(),
        }
    }

    /// Whether commands can start servers on localhost and reach them. With the network on, yes. Without it:
    /// on macOS only with [`Spec::localhost`], and then every local service is reachable too; on Linux where
    /// each command can get a network namespace of its own (checked once, by running the helper), whose
    /// loopback the host's services aren't on.
    pub fn localhost(&self) -> bool {
        if self.spec.network {
            return true;
        }
        match self.backend {
            Backend::MacosSeatbelt => self.spec.localhost,
            Backend::LinuxLandlock | Backend::Container => *self.loopback.get_or_init(|| {
                std::process::Command::new(&self.helper)
                    .arg(LOOPBACK_PROBE_ARG)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .is_ok_and(|s| s.success())
            }),
        }
    }

    /// For backends that can't deny writes to the protected paths (Linux, container): a snapshot of them to
    /// [`Guard::restore`] when the command is done. `None` where the kernel protects them (macOS).
    pub fn guard(&self) -> Option<Guard> {
        (self.backend != Backend::MacosSeatbelt && !self.spec.protected.is_empty())
            .then(|| Guard::snapshot(&self.spec.protected))
    }

    /// Lets commands use localhost on macOS while the network is off (see [`Spec::localhost`]).
    #[must_use]
    pub fn with_localhost(mut self, localhost: bool) -> Self {
        self.spec.localhost = localhost;
        self
    }

    /// The same sandbox with these resource limits.
    #[must_use]
    pub fn with_limits(mut self, limits: Limits) -> Self {
        self.spec.limits = limits;
        self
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

    /// Whether sandboxed commands can use `dir` (the workspace). Landlock attaches its rules to inodes, and on
    /// some filesystems the files a command opens aren't the inodes a rule was put on: Docker Desktop's file
    /// sharing (`fakeowner`) is one, where every existing file of the project is then refused. So on Linux this
    /// lists `dir` once through the sandbox; when that fails but works outside it, the sandbox can't be used here.
    /// Other backends, and a `dir` this process can't list either, pass.
    pub fn check_dir(&self, dir: &Path) -> Result<(), String> {
        if self.backend != Backend::LinuxLandlock || std::fs::read_dir(dir).is_err() {
            return Ok(());
        }
        let (program, args) =
            self.wrap(Path::new("ls"), &["-a".into(), dir.as_os_str().to_owned()]);
        let status = std::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        match status {
            Ok(status) if !status.success() => {
                let fs = fs_type(dir).map_or_else(String::new, |t| format!(" (a {t} filesystem)"));
                let hint = if fs.contains("fakeowner") {
                    "; Docker Desktop's file sharing does this, a Docker volume or Docker on a Linux host doesn't \
                     (in scripts/smith-docker, `sandbox.mode = \"container\"` uses the container as the sandbox)"
                } else {
                    ""
                };
                Err(format!(
                    "the sandbox can't give commands access to {}{fs}: Landlock rules don't apply there{hint}",
                    dir.display()
                ))
            }
            // Ran fine, or `ls` couldn't be started: nothing learned, so nothing to report.
            _ => Ok(()),
        }
    }

    /// The program and arguments that run `program args` inside the sandbox.
    pub fn wrap(&self, program: &Path, args: &[OsString]) -> (PathBuf, Vec<OsString>) {
        let mut out: Vec<OsString> = Vec::new();
        let runner = match self.backend {
            Backend::LinuxLandlock | Backend::Container => {
                out.push(HELPER_ARG.into());
                out.push(serde_json::to_string(&self.spec).unwrap_or_default().into());
                self.helper.clone()
            }
            // Resource limits need the helper in front of `sandbox-exec`, which has no options for them.
            Backend::MacosSeatbelt if !self.spec.limits.is_none() => {
                let only_limits = Spec {
                    limits: self.spec.limits,
                    ..Spec::default()
                };
                out.push(HELPER_ARG.into());
                out.push(
                    serde_json::to_string(&only_limits)
                        .unwrap_or_default()
                        .into(),
                );
                out.push(seatbelt::SANDBOX_EXEC.into());
                out.push("-p".into());
                out.push(seatbelt::profile(&self.spec).into());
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
    let first = args.next();
    #[cfg(target_os = "linux")]
    if first.as_deref() == Some(std::ffi::OsStr::new(LOOPBACK_PROBE_ARG)) {
        std::process::exit(linux::probe_loopback());
    }
    if first.as_deref() != Some(std::ffi::OsStr::new(HELPER_ARG)) {
        return;
    }
    #[cfg(target_os = "linux")]
    std::process::exit(linux::helper(args.collect()));
    #[cfg(all(unix, not(target_os = "linux")))]
    std::process::exit(limits::helper(args.collect()));
    #[cfg(not(unix))]
    {
        let _ = args;
        eprintln!("smith sandbox: the helper only runs on Linux and macOS");
        std::process::exit(126);
    }
}

/// The helper's arguments: the spec as JSON, then the program and its arguments. Says what's wrong on stderr.
#[cfg(unix)]
fn helper_args(args: Vec<OsString>) -> Option<(Spec, OsString, std::vec::IntoIter<OsString>)> {
    let mut args = args.into_iter();
    let (Some(spec), Some(program)) = (args.next(), args.next()) else {
        eprintln!("smith sandbox: usage: smith {HELPER_ARG} <spec> <program> [args...]");
        return None;
    };
    match spec.to_str().map(serde_json::from_str) {
        Some(Ok(spec)) => Some((spec, program, args)),
        _ => {
            eprintln!("smith sandbox: invalid spec");
            None
        }
    }
}

/// The type of the filesystem `dir` is on (`ext4`, `overlay`, `fakeowner`, …), from `/proc/self/mountinfo`.
fn fs_type(dir: &Path) -> Option<String> {
    let dir = dir.canonicalize().ok()?;
    let mountinfo = std::fs::read_to_string("/proc/self/mountinfo").ok()?;
    mount_fs_type(&mountinfo, &dir)
}

/// The filesystem type of the deepest mount in `mountinfo` that contains `dir`.
fn mount_fs_type(mountinfo: &str, dir: &Path) -> Option<String> {
    mountinfo
        .lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split(' ').collect();
            let mount_point = unescape_mount(fields.get(4)?);
            let dash = fields.iter().position(|f| *f == "-")?;
            let fs = fields.get(dash + 1)?;
            dir.starts_with(&mount_point)
                .then(|| (mount_point.as_os_str().len(), (*fs).to_owned()))
        })
        .max_by_key(|(len, _)| *len)
        .map(|(_, fs)| fs)
}

/// Mount points in mountinfo write space, tab, newline and backslash as octal escapes (`\040`).
fn unescape_mount(field: &str) -> PathBuf {
    let mut out = String::with_capacity(field.len());
    let mut chars = field.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            let code: String = chars.by_ref().take(3).collect();
            match u8::from_str_radix(&code, 8) {
                Ok(b) => out.push(b as char),
                Err(_) => {
                    out.push('\\');
                    out.push_str(&code);
                }
            }
        } else {
            out.push(c);
        }
    }
    PathBuf::from(out)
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
    fn the_container_spec_keeps_only_the_network_setting_and_guarded_paths() {
        let spec = Spec::for_container(Path::new("/w"), false);
        assert!(spec.container && !spec.network);
        assert!(spec.writable.is_empty() && spec.deny.is_empty());
        assert!(spec.protected.contains(&PathBuf::from("/w/.git/hooks")));
        // The helper reads the spec back as JSON: an OS spec must not come back as a container one.
        let os = Spec::for_workspace(Path::new("/"), None, vec![], &[], false);
        let json = serde_json::to_string(&os).expect("json");
        assert!(!json.contains("container"));
        let back: Spec = serde_json::from_str(&json).expect("spec");
        assert!(!back.container);
        let back: Spec =
            serde_json::from_str(&serde_json::to_string(&spec).expect("json")).expect("spec");
        assert!(back.container);
    }

    #[test]
    fn the_deepest_mount_decides_the_filesystem() {
        let mountinfo = "\
1 0 0:1 / / rw - overlay overlay rw
2 1 0:2 / /Users/me/my\\040project rw,nosuid - fakeowner /run/host_mark/Users rw
3 2 0:3 / /Users/me/my\\040project/target rw - ext4 /dev/vda1 rw
";
        let fs = |p: &str| mount_fs_type(mountinfo, Path::new(p));
        assert_eq!(fs("/usr/bin").as_deref(), Some("overlay"));
        assert_eq!(
            fs("/Users/me/my project/.git").as_deref(),
            Some("fakeowner")
        );
        assert_eq!(
            fs("/Users/me/my project/target/debug").as_deref(),
            Some("ext4")
        );
        assert_eq!(
            fs("/Users/me/my projects").as_deref(),
            Some("overlay"),
            "a prefix by component"
        );
    }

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
