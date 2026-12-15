//! Resource limits (`setrlimit`) the helper puts on itself before it runs the command; the command and
//! everything it starts inherit them and can't raise them.

#[cfg(not(target_os = "linux"))]
use std::ffi::OsString;

use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};

use crate::Limits;

const MIB: u64 = 1024 * 1024;

/// Applies `limits` to this process. `count_processes`: whether this process can see all of its user's
/// processes, which the process limit is added to (not in a container, where the host's count for the same user
/// isn't visible).
pub(crate) fn apply(limits: &Limits, count_processes: bool) -> Result<(), String> {
    if limits.processes > 0
        && count_processes
        && let Some(running) = user_processes()
    {
        set(Resource::Nproc, running.saturating_add(limits.processes))?;
    }
    if limits.file_size_mb > 0 {
        set(Resource::Fsize, limits.file_size_mb.saturating_mul(MIB))?;
    }
    if limits.cpu_seconds > 0 {
        set(Resource::Cpu, limits.cpu_seconds)?;
    }
    // macOS doesn't enforce memory rlimits.
    #[cfg(target_os = "linux")]
    if limits.memory_mb > 0 {
        set(Resource::Data, limits.memory_mb.saturating_mul(MIB))?;
    }
    Ok(())
}

/// Sets the soft and hard limit, so the command can't raise it; never above the current hard limit.
fn set(resource: Resource, value: u64) -> Result<(), String> {
    let value = getrlimit(resource)
        .maximum
        .map_or(value, |max| max.min(value));
    setrlimit(
        resource,
        Rlimit {
            current: Some(value),
            maximum: Some(value),
        },
    )
    .map_err(|e| format!("cannot set the {resource:?} limit: {e}"))
}

/// How many processes count against this user's `RLIMIT_NPROC` now: tasks (threads) of the real user on Linux,
/// processes on macOS. `None` when they can't be counted; the process limit is skipped then.
#[cfg(target_os = "linux")]
fn user_processes() -> Option<u64> {
    let uid = rustix::process::getuid().as_raw().to_string();
    let mut tasks = 0u64;
    for entry in std::fs::read_dir("/proc").ok()?.flatten() {
        if !entry
            .file_name()
            .to_string_lossy()
            .bytes()
            .all(|b| b.is_ascii_digit())
        {
            continue;
        }
        // Processes come and go while this reads; those are skipped.
        let Ok(status) = std::fs::read_to_string(entry.path().join("status")) else {
            continue;
        };
        let field = |name: &str| {
            status
                .lines()
                .find_map(|l| l.strip_prefix(name))
                .map(str::trim)
        };
        let real_uid = field("Uid:").and_then(|v| v.split_whitespace().next());
        if real_uid == Some(uid.as_str()) {
            tasks += field("Threads:").and_then(|v| v.parse().ok()).unwrap_or(1);
        }
    }
    Some(tasks)
}

#[cfg(not(target_os = "linux"))]
fn user_processes() -> Option<u64> {
    let uid = rustix::process::getuid().as_raw().to_string();
    let out = std::process::Command::new("/bin/ps")
        .args(["-A", "-o", "ruid="])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let count = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.trim() == uid)
        .count();
    u64::try_from(count).ok().filter(|n| *n > 0)
}

/// The helper outside Linux (macOS, in front of `sandbox-exec`): limits only, then `exec`.
#[cfg(not(target_os = "linux"))]
pub(crate) fn helper(args: Vec<OsString>) -> i32 {
    use std::os::unix::process::CommandExt;
    let Some(inv) = crate::helper_args(args) else {
        return 126;
    };
    if inv.confine
        && let Err(e) = apply(&inv.spec.limits, true)
    {
        eprintln!("smith sandbox: {e}; not running the command");
        return 126;
    }
    let mut cmd = if inv.confine && inv.run_seatbelt {
        #[cfg(target_os = "macos")]
        {
            let mut c = std::process::Command::new(crate::seatbelt::SANDBOX_EXEC);
            c.arg("-p")
                .arg(crate::seatbelt::profile(&inv.spec))
                .arg(&inv.program)
                .args(&inv.args);
            c
        }
        #[cfg(not(target_os = "macos"))]
        {
            eprintln!("smith sandbox: Seatbelt is only supported on macOS");
            return 126;
        }
    } else {
        let mut c = std::process::Command::new(&inv.program);
        c.args(&inv.args);
        c
    };
    if let Some(env) = &inv.env {
        cmd.env_clear();
        cmd.envs(env.iter().map(|(k, v)| (k, v)));
    }
    let target = cmd.get_program().to_os_string();
    let err = cmd.exec();
    eprintln!(
        "smith sandbox: cannot run {}: {err}",
        target.to_string_lossy()
    );
    127
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_user_has_processes() {
        assert!(user_processes().is_some_and(|n| n >= 1));
    }
}
