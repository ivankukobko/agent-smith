//! Linux: Landlock for files, seccomp for the network, applied by the helper to itself before `exec`.
//!
//! Without the network, a command first gets a network namespace of its own where unprivileged user namespaces
//! are allowed: its only interface is a loopback nobody else is on, so tests can start servers on localhost and
//! reach them, while the host's localhost services stay out of reach. Where that isn't possible (inside Docker
//! with its default profile, or Ubuntu's AppArmor restriction), seccomp refuses all networking as before.

use std::collections::{BTreeMap, HashSet};
use std::ffi::OsString;
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};

use landlock::{
    ABI, Access, AccessFs, CompatLevel, Compatible, RulesetAttr, RulesetCreatedAttr, RulesetStatus,
    Scope, path_beneath_rules,
};
use seccompiler::{
    BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
    SeccompRule, TargetArch,
};

use crate::{Spec, literal_prefix};

/// Target Landlock ABI: V6 (Linux 6.12) adds abstract Unix socket and signal scopes; `BestEffort` degrades
/// cleanly on older kernels down to V1 while enabling every feature the running kernel supports.
const ABI_TARGET: ABI = ABI::V6;

/// Device files every command may use. `/dev/tty` is omitted so sandboxed commands cannot inject escape
/// sequences into the controlling terminal.
const DEVICES: &[&str] = &[
    "/dev/null",
    "/dev/zero",
    "/dev/full",
    "/dev/random",
    "/dev/urandom",
];

/// Whether Landlock and seccomp work on this kernel and architecture (without restricting this process).
pub fn available() -> bool {
    TargetArch::try_from(std::env::consts::ARCH).is_ok()
        && landlock::Ruleset::default()
            .set_compatibility(CompatLevel::HardRequirement)
            .handle_access(AccessFs::from_all(ABI::V1))
            .and_then(landlock::Ruleset::create)
            .is_ok()
}

/// Whether this process looks like it runs in a container: Docker's `/.dockerenv`, Podman's
/// `/run/.containerenv`, the `container` variable systemd-nspawn and Podman set, a Kubernetes pod, or a container
/// runtime in PID 1's cgroup.
pub fn in_container() -> bool {
    let var = |name: &str| std::env::var_os(name).is_some_and(|v| !v.is_empty());
    Path::new("/.dockerenv").exists()
        || Path::new("/run/.containerenv").exists()
        || var("container")
        || var("KUBERNETES_SERVICE_HOST")
        || std::fs::read_to_string("/proc/1/cgroup").is_ok_and(|c| cgroup_says_container(&c))
}

/// Whether a `/proc/<pid>/cgroup` names a container runtime (cgroup v1 paths do; v2 inside a container is just `/`).
pub(crate) fn cgroup_says_container(cgroup: &str) -> bool {
    ["docker", "kubepods", "containerd", "libpod", "lxc"]
        .iter()
        .any(|runtime| cgroup.contains(runtime))
}

/// `args`: the spec as JSON (or `--b64 <payload>`), then the program and its arguments.
/// Returns an exit code only on failure.
pub fn helper(args: Vec<OsString>) -> i32 {
    let Some(inv) = crate::helper_args(args) else {
        return 126;
    };
    // Limits first: counting the user's processes reads /proc, which the Landlock rules may not allow.
    if inv.confine
        && let Err(e) = crate::limits::apply(&inv.spec.limits, !inv.spec.container)
            .and_then(|()| confine(&inv.spec))
    {
        eprintln!("smith sandbox: {e}; not running the command");
        return 126;
    }
    let mut cmd = std::process::Command::new(&inv.program);
    cmd.args(&inv.args);
    if let Some(env) = &inv.env {
        cmd.env_clear();
        cmd.envs(env.iter().map(|(k, v)| (k, v)));
    }
    let err = cmd.exec();
    eprintln!(
        "smith sandbox: cannot run {}: {err}",
        inv.program.to_string_lossy()
    );
    127
}

fn confine(spec: &Spec) -> Result<(), String> {
    if spec.container {
        return confine_in_container(spec);
    }
    let denied = denied_prefixes(spec);
    let readable = read_roots(&denied);
    let writable = writable_roots(&spec.writable, &denied);
    let read = AccessFs::from_read(ABI_TARGET);
    let all = AccessFs::from_all(ABI_TARGET);
    let mut ruleset = landlock::Ruleset::default()
        .handle_access(all)
        .map_err(|e| format!("Landlock: {e}"))?;
    if !spec.network {
        ruleset = ruleset
            .scope(Scope::AbstractUnixSocket)
            .map_err(|e| format!("Landlock: {e}"))?;
    }
    ruleset = ruleset
        .scope(Scope::Signal)
        .map_err(|e| format!("Landlock: {e}"))?;
    // Before Landlock, which takes away writes to /proc.
    let loopback = !spec.network && private_loopback().is_ok();
    let status = ruleset
        .create()
        .and_then(|r| r.add_rules(path_beneath_rules(&readable, read)))
        .and_then(|r| r.add_rules(path_beneath_rules(&writable, all)))
        .and_then(|r| r.add_rules(path_beneath_rules(DEVICES, all)))
        .and_then(landlock::RulesetCreated::restrict_self)
        .map_err(|e| format!("Landlock: {e}"))?;
    if status.ruleset == RulesetStatus::NotEnforced {
        return Err("Landlock is not supported by this kernel".into());
    }
    if !spec.network {
        deny_network(loopback)?;
    } else if !spec.unix_sockets {
        deny_local_services()?;
    }
    Ok(())
}

/// The container backend: files are left to the container, because Landlock can't grant access on some of what
/// gets mounted into one (Docker Desktop's file sharing). A Landlock domain is still required, for what it does
/// besides files: the command runs as smith's user, and the domain is what keeps it from ptracing smith or reading
/// its `/proc/<pid>/environ` and memory, where the provider keys are; on newer kernels it also can't signal
/// processes outside it or reach abstract Unix sockets. The domain handles only making device nodes, so no file
/// access is held back. Then the seccomp network filter, as in the OS backend.
fn confine_in_container(spec: &Spec) -> Result<(), String> {
    let loopback = !spec.network && private_loopback().is_ok();
    let mut ruleset = landlock::Ruleset::default()
        .handle_access(AccessFs::MakeChar | AccessFs::MakeBlock)
        .map_err(|e| format!("Landlock: {e}"))?;
    if !spec.network {
        ruleset = ruleset
            .scope(Scope::AbstractUnixSocket)
            .map_err(|e| format!("Landlock: {e}"))?;
    }
    let status = ruleset
        .scope(Scope::Signal)
        .and_then(landlock::Ruleset::create)
        .and_then(landlock::RulesetCreated::restrict_self)
        .map_err(|e| format!("Landlock: {e}"))?;
    if status.ruleset == RulesetStatus::NotEnforced {
        return Err("Landlock is not supported by this kernel".into());
    }
    if !spec.network {
        deny_network(loopback)?;
    } else if !spec.unix_sockets {
        deny_local_services()?;
    }
    Ok(())
}

/// Moves this process into a new user and network namespace and brings its loopback interface up. The user
/// namespace maps only smith's own user and group, so files keep their owners and nothing gains privileges on
/// the host; the capabilities the process holds in it are lost at `exec`, as it isn't root there. Fails where
/// unprivileged user namespaces aren't allowed; a failure after the namespace exists leaves the command in a
/// network namespace with no usable interface, which is no worse than none.
fn private_loopback() -> Result<(), String> {
    use rustix::thread::UnshareFlags;
    let (uid, gid) = (
        rustix::process::getuid().as_raw(),
        rustix::process::getgid().as_raw(),
    );
    // `unshare` is deprecated because sharing file tables (CLONE_FILES) can break other threads' invariants;
    // the helper has a single thread and doesn't use that flag.
    #[allow(deprecated)]
    rustix::thread::unshare(UnshareFlags::NEWUSER | UnshareFlags::NEWNET)
        .map_err(|e| format!("unshare: {e}"))?;
    let write = |file: &str, text: String| {
        std::fs::write(format!("/proc/self/{file}"), text).map_err(|e| format!("{file}: {e}"))
    };
    write("setgroups", "deny".into())?;
    write("uid_map", format!("{uid} {uid} 1"))?;
    write("gid_map", format!("{gid} {gid} 1"))?;
    loopback_up()
}

/// `ip link set lo up`, as one netlink request (`RTM_NEWLINK` with `IFF_UP`), checked by its acknowledgement.
fn loopback_up() -> Result<(), String> {
    use rustix::net::{AddressFamily, RecvFlags, SendFlags, SocketFlags, SocketType};
    const RTM_NEWLINK: u16 = 16;
    const NLM_F_REQUEST: u16 = 1;
    const NLM_F_ACK: u16 = 4;
    const NLMSG_ERROR: u16 = 2;
    const IFF_UP: u32 = 1;
    let err = |what: &str, e: rustix::io::Errno| format!("bringing up the loopback: {what}: {e}");
    let inet = rustix::net::socket(AddressFamily::INET, SocketType::DGRAM, None)
        .map_err(|e| err("socket", e))?;
    let index = rustix::net::netdevice::name_to_index(&inet, "lo").map_err(|e| err("lo", e))?;
    // NETLINK_ROUTE is protocol 0.
    let nl = rustix::net::socket_with(
        AddressFamily::NETLINK,
        SocketType::RAW,
        SocketFlags::CLOEXEC,
        None,
    )
    .map_err(|e| err("netlink", e))?;
    // struct nlmsghdr (16 bytes), then struct ifinfomsg (16 bytes), in the machine's byte order.
    let mut msg = Vec::with_capacity(32);
    msg.extend_from_slice(&32u32.to_ne_bytes());
    msg.extend_from_slice(&RTM_NEWLINK.to_ne_bytes());
    msg.extend_from_slice(&(NLM_F_REQUEST | NLM_F_ACK).to_ne_bytes());
    msg.extend_from_slice(&1u32.to_ne_bytes()); // sequence number
    msg.extend_from_slice(&0u32.to_ne_bytes()); // port id: the kernel fills it in
    msg.extend_from_slice(&[0, 0]); // family AF_UNSPEC, padding
    msg.extend_from_slice(&0u16.to_ne_bytes()); // device type
    msg.extend_from_slice(&index.to_ne_bytes());
    msg.extend_from_slice(&IFF_UP.to_ne_bytes()); // flags
    msg.extend_from_slice(&IFF_UP.to_ne_bytes()); // which flags change
    rustix::net::send(&nl, &msg, SendFlags::empty()).map_err(|e| err("send", e))?;
    let mut reply = [0u8; 256];
    let (got, _) =
        rustix::net::recv(&nl, &mut reply[..], RecvFlags::empty()).map_err(|e| err("recv", e))?;
    let word = |at: usize| {
        reply
            .get(at..at + 4)
            .and_then(|b| <[u8; 4]>::try_from(b).ok())
    };
    let kind = reply
        .get(4..6)
        .and_then(|b| <[u8; 2]>::try_from(b).ok())
        .map(u16::from_ne_bytes);
    // An acknowledgement is an NLMSG_ERROR message whose error code is 0.
    match (got >= 20, kind, word(16).map(i32::from_ne_bytes)) {
        (true, Some(NLMSG_ERROR), Some(0)) => Ok(()),
        (true, Some(NLMSG_ERROR), Some(code)) => Err(format!(
            "bringing up the loopback: {}",
            std::io::Error::from_raw_os_error(-code)
        )),
        _ => Err("bringing up the loopback: unexpected netlink reply".into()),
    }
}

/// For `smith __sandbox-loopback-probe`: exit 0 when a process here can get a private loopback and talk to
/// itself over it, 1 otherwise. Run by smith at startup to tell the model and `smith doctor` what to expect.
pub fn probe_loopback() -> i32 {
    let works = private_loopback().is_ok()
        && std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr().map(|a| (l, a)))
            .and_then(|(_l, addr)| std::net::TcpStream::connect(addr))
            .is_ok();
    i32::from(!works)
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
    let mut visited = HashSet::new();
    grant(Path::new("/"), denied, &mut visited, &mut out, 0);
    out
}

/// Splits any writable root that is an ancestor of a denied path (e.g. when the workspace is `$HOME`) so
/// `spec.writable` never silently overrides `read_deny`.
fn writable_roots(roots: &[PathBuf], denied: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut visited = HashSet::new();
    for root in roots {
        grant(root, denied, &mut visited, &mut out, 0);
    }
    out
}

fn grant(
    path: &Path,
    denied: &[PathBuf],
    visited: &mut HashSet<(u64, u64)>,
    out: &mut Vec<PathBuf>,
    depth: usize,
) {
    // Skip dangling symlinks or disappeared entries so `PathFd::new` never fails with ENOENT.
    let Ok(meta) = std::fs::metadata(path) else {
        return;
    };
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
    // Deeper than any default pattern or symlink cycle: leave it out rather than risk granting a denied path.
    if depth > 12 || !meta.is_dir() || !visited.insert((meta.dev(), meta.ino())) {
        return;
    }
    if let Ok(entries) = std::fs::read_dir(path) {
        for entry in entries.flatten() {
            grant(&entry.path(), denied, visited, out, depth + 1);
        }
    }
}

/// seccomp: no sockets except Unix-domain stream ones, no `connect`/`bind`/`listen`/`accept*`, no unconnected
/// `sendto` datagrams (abstract/filesystem Unix sockets), no io_uring, and on `x86_64` no x32 ABI syscalls.
///
/// Unix datagram (and seqpacket) sockets are refused at `socket`: `sendmsg`/`sendmmsg` name their destination
/// inside a struct seccomp can't read, so an unconnected datagram socket could reach any Unix socket (a session
/// bus, `sd_notify`, Docker) by path. Without `connect` such a socket has no other use, so nothing that worked is
/// lost; `socketpair` (pipes between processes) is untouched.
///
/// With a private `loopback` (the command is in a network namespace of its own) IP sockets are allowed, with
/// everything that goes with them, since all they can reach is that loopback; every other kind of socket is
/// refused, Unix ones included, because with `connect` allowed they could reach the host's Unix sockets by path.
fn deny_network(loopback: bool) -> Result<(), String> {
    install(if loopback {
        loopback_rules()?
    } else {
        no_network_rules()?
    })
}

/// With the network on: no Unix sockets, nor `vsock` ones (to the virtual machine's host). The network is other
/// machines, not this one's services: Docker's daemon would mount any folder for a command. seccomp can't see
/// which socket file a `connect` names and Landlock has no rule for it on the kernels in use, so the whole kind is
/// refused, as it already is without the network. `socketpair` is untouched, and name lookups fall back from the
/// local cache's socket to DNS.
fn deny_local_services() -> Result<(), String> {
    let family = |family: i32| {
        SeccompCondition::new(
            0,
            SeccompCmpArgLen::Dword,
            SeccompCmpOp::Eq,
            u64::try_from(family).unwrap_or(0),
        )
        .and_then(|c| SeccompRule::new(vec![c]))
        .map_err(seccomp_err)
    };
    install(BTreeMap::from([(
        libc::SYS_socket,
        vec![family(libc::AF_UNIX)?, family(libc::AF_VSOCK)?],
    )]))
}

/// Puts `rules` in force for this process and what it runs: a call that matches one fails with `EPERM`.
fn install(mut rules: BTreeMap<i64, Vec<SeccompRule>>) -> Result<(), String> {
    let err = |e: seccompiler::BackendError| format!("seccomp: {e}");
    let arch = TargetArch::try_from(std::env::consts::ARCH).map_err(err)?;
    // io_uring does its I/O outside the reach of seccomp.
    rules.insert(libc::SYS_io_uring_setup, vec![]);
    rules.insert(libc::SYS_io_uring_enter, vec![]);
    rules.insert(libc::SYS_io_uring_register, vec![]);
    let eperm = u32::try_from(libc::EPERM).unwrap_or(1);
    let filter = SeccompFilter::new(
        rules,
        SeccompAction::Allow,
        SeccompAction::Errno(eperm),
        arch,
    )
    .map_err(err)?;
    let program: BpfProgram = filter.try_into().map_err(err)?;
    let program = guard_x32(program, eperm);
    seccompiler::apply_filter(&program).map_err(|e| format!("seccomp: {e}"))
}

fn seccomp_err(e: seccompiler::BackendError) -> String {
    format!("seccomp: {e}")
}

/// `socket` is refused unless it makes an IPv4 or IPv6 socket.
fn loopback_rules() -> Result<BTreeMap<i64, Vec<SeccompRule>>, String> {
    let family_isnt = |family: i32| {
        SeccompCondition::new(
            0,
            SeccompCmpArgLen::Dword,
            SeccompCmpOp::Ne,
            u64::try_from(family).unwrap_or(0),
        )
        .map_err(seccomp_err)
    };
    let not_ip = SeccompRule::new(vec![
        family_isnt(libc::AF_INET)?,
        family_isnt(libc::AF_INET6)?,
    ])
    .map_err(seccomp_err)?;
    Ok(BTreeMap::from([(libc::SYS_socket, vec![not_ip])]))
}

/// No network at all: only Unix stream sockets, which can't connect.
fn no_network_rules() -> Result<BTreeMap<i64, Vec<SeccompRule>>, String> {
    let not_unix = SeccompCondition::new(
        0,
        SeccompCmpArgLen::Dword,
        SeccompCmpOp::Ne,
        u64::try_from(libc::AF_UNIX).unwrap_or(1),
    )
    .map_err(seccomp_err)?;
    let has_dest = SeccompCondition::new(4, SeccompCmpArgLen::Qword, SeccompCmpOp::Ne, 0)
        .map_err(seccomp_err)?;
    // The socket type without its SOCK_NONBLOCK / SOCK_CLOEXEC flags. AF_UNIX turns SOCK_RAW into SOCK_DGRAM.
    let unix_type = |kind: i32| -> Result<SeccompRule, String> {
        let cond = SeccompCondition::new(
            1,
            SeccompCmpArgLen::Dword,
            SeccompCmpOp::MaskedEq(0xf),
            u64::try_from(kind).unwrap_or(0),
        )
        .map_err(seccomp_err)?;
        SeccompRule::new(vec![cond]).map_err(seccomp_err)
    };
    let mut rules: BTreeMap<i64, Vec<SeccompRule>> = BTreeMap::new();
    rules.insert(
        libc::SYS_socket,
        vec![
            SeccompRule::new(vec![not_unix]).map_err(seccomp_err)?,
            unix_type(libc::SOCK_DGRAM)?,
            unix_type(libc::SOCK_RAW)?,
            unix_type(libc::SOCK_SEQPACKET)?,
        ],
    );
    for call in [
        libc::SYS_connect,
        libc::SYS_bind,
        libc::SYS_listen,
        libc::SYS_accept,
        libc::SYS_accept4,
    ] {
        rules.insert(call, vec![]);
    }
    rules.insert(
        libc::SYS_sendto,
        vec![SeccompRule::new(vec![has_dest]).map_err(seccomp_err)?],
    );
    Ok(rules)
}

#[cfg(target_arch = "x86_64")]
fn guard_x32(program: BpfProgram, eperm: u32) -> BpfProgram {
    use seccompiler::sock_filter;
    // Reject x32 ABI syscalls (`nr & 0x4000_0000 != 0`), which share AUDIT_ARCH_X86_64.
    const BPF_LD: u16 = 0x00;
    const BPF_W: u16 = 0x00;
    const BPF_ABS: u16 = 0x20;
    const BPF_JMP: u16 = 0x05;
    const BPF_JGE: u16 = 0x30;
    const BPF_K: u16 = 0x00;
    const BPF_RET: u16 = 0x06;
    const SECCOMP_RET_ERRNO: u32 = 0x0005_0000;
    const X32_SYSCALL_BIT: u32 = 0x4000_0000;
    let prefix = [
        sock_filter {
            code: BPF_LD | BPF_W | BPF_ABS,
            jt: 0,
            jf: 0,
            k: 0, // offsetof(seccomp_data, nr)
        },
        sock_filter {
            code: BPF_JMP | BPF_JGE | BPF_K,
            jt: 0,
            jf: 1,
            k: X32_SYSCALL_BIT,
        },
        sock_filter {
            code: BPF_RET | BPF_K,
            jt: 0,
            jf: 0,
            k: SECCOMP_RET_ERRNO | eperm,
        },
    ];
    let mut combined = Vec::with_capacity(prefix.len() + program.len());
    combined.extend_from_slice(&prefix);
    combined.extend(program);
    combined
}

#[cfg(not(target_arch = "x86_64"))]
fn guard_x32(program: BpfProgram, _eperm: u32) -> BpfProgram {
    program
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_runtimes_in_the_cgroup() {
        assert!(cgroup_says_container("12:pids:/docker/3f1a9c\n"));
        assert!(cgroup_says_container(
            "0::/kubepods.slice/kubepods-burstable.slice/cri-containerd-1.scope\n"
        ));
        assert!(!cgroup_says_container("0::/\n"));
        assert!(!cgroup_says_container(
            "0::/user.slice/user-1000.slice/session-2.scope\n"
        ));
    }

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
        // Dangling symlink and symlink cycle must not cause failures or infinite recursion.
        std::os::unix::fs::symlink(home.join("does-not-exist"), home.join("dangling"))
            .expect("dangling");
        std::os::unix::fs::symlink(&home, home.join("loop")).expect("loop");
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
        assert!(
            !roots.contains(&home.join("dangling")),
            "a dangling symlink is skipped"
        );
        // Writable root equal to home splits around denied paths instead of exposing .ssh.
        let w = writable_roots(std::slice::from_ref(&home), &denied);
        assert!(w.contains(&home.join("projects")));
        assert!(!w.iter().any(|p| p.starts_with(home.join(".ssh"))));
    }
}
