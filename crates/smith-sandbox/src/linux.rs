//! Linux: Landlock for files, seccomp for the network, applied by the helper to itself before `exec`.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};

use landlock::{
    ABI, Access, AccessFs, CompatLevel, Compatible, RulesetAttr, RulesetCreatedAttr, RulesetStatus,
    path_beneath_rules,
};
use seccompiler::{
    BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
    SeccompRule, TargetArch,
};

use crate::{Spec, literal_prefix};

/// The file access rights handled. ABI 3 (Linux 6.2) adds truncate; newer kernels enforce the same set.
const ABI_FS: ABI = ABI::V3;

/// Device files every command may use.
const DEVICES: &[&str] = &[
    "/dev/null",
    "/dev/zero",
    "/dev/full",
    "/dev/random",
    "/dev/urandom",
    "/dev/tty",
];

/// Whether Landlock works on this kernel (without restricting this process).
pub fn available() -> bool {
    landlock::Ruleset::default()
        .set_compatibility(CompatLevel::HardRequirement)
        .handle_access(AccessFs::from_all(ABI::V1))
        .and_then(landlock::Ruleset::create)
        .is_ok()
}

/// `args`: the spec as JSON, then the program and its arguments. Returns an exit code only on failure.
pub fn helper(args: Vec<OsString>) -> i32 {
    let mut args = args.into_iter();
    let (Some(spec), Some(program)) = (args.next(), args.next()) else {
        eprintln!("smith sandbox: usage: smith __sandbox-exec <spec> <program> [args...]");
        return 126;
    };
    let spec: Spec = match spec.to_str().map(serde_json::from_str) {
        Some(Ok(spec)) => spec,
        _ => {
            eprintln!("smith sandbox: invalid spec");
            return 126;
        }
    };
    if let Err(e) = confine(&spec) {
        eprintln!("smith sandbox: {e}; not running the command");
        return 126;
    }
    let err = std::process::Command::new(&program).args(args).exec();
    eprintln!(
        "smith sandbox: cannot run {}: {err}",
        program.to_string_lossy()
    );
    127
}

fn confine(spec: &Spec) -> Result<(), String> {
    let denied = denied_prefixes(spec);
    let readable = read_roots(&denied);
    let read = AccessFs::from_read(ABI_FS);
    let all = AccessFs::from_all(ABI_FS);
    let status = landlock::Ruleset::default()
        .handle_access(all)
        .and_then(landlock::Ruleset::create)
        .and_then(|r| r.add_rules(path_beneath_rules(&readable, read)))
        .and_then(|r| r.add_rules(path_beneath_rules(&spec.writable, all)))
        .and_then(|r| r.add_rules(path_beneath_rules(DEVICES, all)))
        .and_then(landlock::RulesetCreated::restrict_self)
        .map_err(|e| format!("Landlock: {e}"))?;
    if status.ruleset == RulesetStatus::NotEnforced {
        return Err("Landlock is not supported by this kernel".into());
    }
    if !spec.network {
        deny_network()?;
    }
    Ok(())
}

/// The absolute deny patterns as directories/files to cut out of the readable tree, with symlinks resolved too.
fn denied_prefixes(spec: &Spec) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for prefix in spec.deny.iter().filter_map(|p| literal_prefix(p)) {
        if prefix == Path::new("/") {
            continue;
        }
        if let Ok(real) = prefix.canonicalize() {
            out.push(real);
        }
        out.push(prefix);
    }
    out
}

/// Directories and files to make readable: all of `/` except the denied paths. A directory that contains a
/// denied path is replaced by its entries, recursively, so only the denied paths are left out (and the
/// directory itself can't be listed).
pub(crate) fn read_roots(denied: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    grant(Path::new("/"), denied, &mut out, 0);
    out
}

fn grant(path: &Path, denied: &[PathBuf], out: &mut Vec<PathBuf>, depth: usize) {
    let real = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    if denied
        .iter()
        .any(|d| path.starts_with(d) || real.starts_with(d))
    {
        return;
    }
    let contains_denied = denied
        .iter()
        .any(|d| d.starts_with(path) || d.starts_with(&real));
    if !contains_denied {
        out.push(path.to_path_buf());
        return;
    }
    // Deeper than any default pattern: leave it out rather than risk granting a denied path.
    if depth > 12 {
        return;
    }
    if let Ok(entries) = std::fs::read_dir(path) {
        for entry in entries.flatten() {
            grant(&entry.path(), denied, out, depth + 1);
        }
    }
}

/// seccomp: no sockets except Unix-domain ones, no `connect` at all (a Unix socket such as the Docker daemon's
/// can be as good as the network), no io_uring (it can open sockets without the socket syscall).
fn deny_network() -> Result<(), String> {
    let err = |e: seccompiler::BackendError| format!("seccomp: {e}");
    let arch = TargetArch::try_from(std::env::consts::ARCH).map_err(err)?;
    let not_unix = SeccompCondition::new(
        0,
        SeccompCmpArgLen::Dword,
        SeccompCmpOp::Ne,
        u64::try_from(libc::AF_UNIX).unwrap_or(1),
    )
    .map_err(err)?;
    let mut rules: BTreeMap<i64, Vec<SeccompRule>> = BTreeMap::new();
    rules.insert(
        libc::SYS_socket,
        vec![SeccompRule::new(vec![not_unix]).map_err(err)?],
    );
    rules.insert(libc::SYS_connect, vec![]);
    rules.insert(libc::SYS_io_uring_setup, vec![]);
    let eperm = u32::try_from(libc::EPERM).unwrap_or(1);
    let filter = SeccompFilter::new(
        rules,
        SeccompAction::Allow,
        SeccompAction::Errno(eperm),
        arch,
    )
    .map_err(err)?;
    let program: BpfProgram = filter.try_into().map_err(err)?;
    seccompiler::apply_filter(&program).map_err(|e| format!("seccomp: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_roots_leave_out_only_denied_paths() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().canonicalize().expect("canonical");
        for dir in [
            ".ssh",
            ".cargo/registry",
            "projects/app",
            ".config/gh",
            ".config/git",
        ] {
            std::fs::create_dir_all(home.join(dir)).expect("mkdir");
        }
        std::fs::write(home.join(".cargo/credentials.toml"), "token").expect("write");
        std::os::unix::fs::symlink(home.join(".ssh"), home.join("keys")).expect("link");
        let denied = vec![
            home.join(".ssh"),
            home.join(".config/gh"),
            home.join(".cargo/credentials.toml"),
        ];
        let roots = read_roots(&denied);
        for granted in [
            home.join("projects"),
            home.join(".cargo/registry"),
            home.join(".config/git"),
            PathBuf::from("/usr"),
        ] {
            assert!(roots.contains(&granted), "{granted:?} missing");
        }
        for path in &roots {
            for d in &denied {
                assert!(
                    !path.starts_with(d) && !d.starts_with(path),
                    "{path:?} exposes {d:?}"
                );
            }
        }
        assert!(
            !roots.contains(&home.join("keys")),
            "a symlink to a denied dir is left out"
        );
    }
}
