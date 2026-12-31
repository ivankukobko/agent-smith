//! macOS: a Seatbelt profile for `sandbox-exec`.
//!
//! The profile starts from `(allow default)` and takes away what matters: writes outside the writable roots,
//! writes to protected paths, reads and writes of denied paths, the network, and looking at other processes.
//! (Apple deprecated `sandbox-exec`, but it still ships and is what other coding agents use too.)

use std::fmt::Write as _;
use std::path::Path;

use crate::Spec;

pub(crate) const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// Whether `sandbox-exec` exists and accepts a profile.
#[cfg(target_os = "macos")]
pub(crate) fn available() -> bool {
    std::process::Command::new(SANDBOX_EXEC)
        .args(["-p", "(version 1)(allow default)", "/usr/bin/true"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Device files every command may write. `/dev/tty` is intentionally omitted so sandboxed commands cannot
/// inject terminal escape sequences into the user's controlling terminal.
const DEVICES: &str = r#"(literal "/dev/null") (literal "/dev/zero") (literal "/dev/dtracehelper")
    (regex #"^/dev/fd/") (regex #"^/dev/std(in|out|err)$")"#;

/// The one Unix socket that commands with the network need: name lookups go through it.
const DNS_SOCKET: &str = "/private/var/run/mDNSResponder";

/// Safe system Mach services required by normal CLI tools (`git`, `cargo`, `sh`, DNS/user lookups).
/// Everything else — LaunchServices (`open`), `launchd` (`launchctl`), AppleEvents (`osascript`),
/// pasteboard (`pbpaste`), SecurityServer (`security`) and the preferences daemons (`cfprefsd`) — stays denied.
/// `cfprefsd` reads and writes every app's preferences outside the sandbox (`defaults write` would change them);
/// without it, tools that use CFPreferences see their defaults.
const ALLOWED_MACH_SERVICES: &[&str] = &[
    "com.apple.system.logger",
    "com.apple.system.notification_center",
    "com.apple.system.opendirectoryd.libinfo",
    "com.apple.system.DirectoryService.libinfo_v1",
    "com.apple.bsd.dirhelper",
];

/// With the network on, also the certificate trust services: `curl`, `git` and anything else using the system
/// TLS stack verify server certificates through `trustd` and the trust evaluation agent. They answer trust questions only; the keychain
/// (SecurityServer) stays denied.
const NETWORK_MACH_SERVICES: &[&str] = &[
    "com.apple.trustd",
    "com.apple.trustd.agent",
    // Apple's curl (LibreSSL) asks it about certificates its CA file can't verify.
    "com.apple.TrustEvaluationAgent",
];

/// The profile text for `spec`.
pub fn profile(spec: &Spec) -> String {
    let mut p = String::from("(version 1)\n(allow default)\n");
    let writable: String = spec
        .writable
        .iter()
        .map(|w| format!(" (subpath {})", quote(w)))
        .collect();
    let _ = writeln!(
        p,
        "(deny file-write* (require-not (require-any{writable}\n    {DEVICES})))"
    );
    if !spec.protected.is_empty() {
        let protected: String = spec
            .protected
            .iter()
            .map(|w| format!(" (subpath {})", quote(w)))
            .collect();
        let _ = writeln!(p, "(deny file-write*{protected})");
        // Block unlinking/renaming `.git`, `.vscode` or `.agent-smith` itself (which would otherwise let a command
        // `mv .git .git-real` and plant a `gitdir:` file pointing at attacker-controlled hooks/config).
        let mut unlink_protected: Vec<std::path::PathBuf> = Vec::new();
        for path in &spec.protected {
            if let Some(parent) = path.parent()
                && parent
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with('.'))
                && !unlink_protected.contains(&parent.to_path_buf())
            {
                unlink_protected.push(parent.to_path_buf());
            }
            if !unlink_protected.contains(path) {
                unlink_protected.push(path.clone());
            }
        }
        let unlinks: String = unlink_protected
            .iter()
            .map(|w| format!(" (literal {})", quote(w)))
            .collect();
        let _ = writeln!(p, "(deny file-write-unlink{unlinks})");
    }
    let denied: Vec<String> = spec.deny.iter().filter_map(|g| filter(g)).collect();
    if !denied.is_empty() {
        let _ = writeln!(
            p,
            "(deny file-read* file-write*\n    {})",
            denied.join("\n    ")
        );
    }
    if !spec.network {
        p.push_str("(deny network*)\n");
        if spec.localhost {
            // Servers on localhost and connections to them, nothing else. Seatbelt can't keep a command from
            // listening on every interface, but it can't send to anything but localhost, so nothing gets out.
            p.push_str(
                "(allow network-bind (local ip \"localhost:*\"))\n\
                 (allow network-inbound (local ip \"localhost:*\"))\n\
                 (allow network-outbound (remote ip \"localhost:*\"))\n",
            );
        }
    }
    if spec.network && !spec.unix_sockets {
        // The network is other machines, not this one's services: Docker's daemon would mount any folder for a
        // command, and an ssh agent would sign for it.
        let _ = writeln!(
            p,
            "(deny network-outbound (remote unix-socket))\n\
             (allow network-outbound (literal {}))",
            quote(Path::new(DNS_SOCKET))
        );
    }
    // Restrict Mach IPC so sandboxed commands cannot reach LaunchServices, launchd, AppleEvents,
    // pasteboard, or Keychain/SecurityServer.
    p.push_str("(deny mach-lookup)\n");
    let network_services: &[&str] = if spec.network {
        NETWORK_MACH_SERVICES
    } else {
        &[]
    };
    let services: String = ALLOWED_MACH_SERVICES
        .iter()
        .chain(network_services)
        .map(|s| format!(" (global-name \"{s}\")"))
        .collect();
    let _ = writeln!(p, "(allow mach-lookup{services})");
    // Other processes' arguments, environment (where provider API keys live), and signals.
    p.push_str("(deny process-info* (target others))\n");
    p.push_str("(deny signal (target others))\n");
    p.push_str(
        "(deny sysctl-read (sysctl-name \"kern.procargs\") (sysctl-name \"kern.procargs2\"))\n",
    );
    p
}

/// A Seatbelt filter for one deny glob: `subpath` for a literal path or `dir/**`, else a case-insensitive regex.
fn filter(glob: &str) -> Option<String> {
    let literal = |s: &str| !s.contains(['*', '?', '[', '{', '}']);
    if let Some(dir) = glob
        .strip_suffix("/**")
        .filter(|d| literal(d) && d.starts_with('/'))
    {
        return Some(format!("(subpath {})", quote(Path::new(dir))));
    }
    if literal(glob) && glob.starts_with('/') {
        return Some(format!("(subpath {})", quote(Path::new(glob))));
    }
    let re = glob_regex(glob).replace('"', "\\\"");
    Some(format!("(regex #\"{re}\")"))
}

/// A glob as an anchored case-insensitive POSIX ERE. `**/` matches any number of directories; relative globs
/// match at any depth. Tracks `{...}` brace depth so `,` only acts as alternation inside braces, and tracks
/// `[...]` character classes so `[!...]` becomes `[^...]` and `^` is not escaped.
fn glob_regex(glob: &str) -> String {
    let mut re = String::from("^");
    if !glob.starts_with('/') && !glob.starts_with("**") {
        re.push_str("(.*/)?");
    }
    let chars: Vec<char> = glob.chars().collect();
    let mut i = 0;
    let mut brace_depth = 0usize;
    let mut in_class = false;
    let mut class_start = false;
    while i < chars.len() {
        let ch = chars[i];
        if in_class {
            match ch {
                ']' if !class_start => {
                    in_class = false;
                    re.push(']');
                }
                '!' if class_start => {
                    re.push('^');
                    class_start = false;
                }
                c => {
                    // Either case, like everything else: the file system doesn't tell them apart.
                    class_start = false;
                    if chars.get(i + 1) == Some(&'-')
                        && let Some(&end) = chars.get(i + 2).filter(|e| **e != ']')
                    {
                        re.push_str(&format!("{c}-{end}"));
                        push_other_case_range(&mut re, c, end);
                        i += 3;
                        continue;
                    }
                    re.push(c);
                    if c.is_ascii_alphabetic() {
                        re.push(swap_case(c));
                    }
                }
            }
            i += 1;
            continue;
        }
        match ch {
            '\\' if i + 1 < chars.len() => {
                push_ci_escaped(&mut re, chars[i + 1]);
                i += 2;
                continue;
            }
            '*' if chars.get(i + 1) == Some(&'*') => {
                if chars.get(i + 2) == Some(&'/') {
                    re.push_str("(.*/)?");
                    i += 3;
                } else {
                    re.push_str(".*");
                    i += 2;
                }
                continue;
            }
            '*' => re.push_str("[^/]*"),
            '?' => re.push_str("[^/]"),
            '{' => {
                brace_depth += 1;
                re.push('(');
            }
            '}' if brace_depth > 0 => {
                brace_depth -= 1;
                re.push(')');
            }
            ',' if brace_depth > 0 => re.push('|'),
            '[' => {
                in_class = true;
                class_start = true;
                re.push('[');
            }
            c => push_ci_escaped(&mut re, c),
        }
        i += 1;
    }
    while brace_depth > 0 {
        brace_depth -= 1;
        re.push(')');
    }
    if in_class {
        re.push(']');
    }
    re.push('$');
    re
}

fn swap_case(c: char) -> char {
    if c.is_ascii_lowercase() {
        c.to_ascii_uppercase()
    } else {
        c.to_ascii_lowercase()
    }
}

/// The letters of the class range `from`-`to` in the other case. A range can reach past the letters (`0-z`).
fn push_other_case_range(re: &mut String, from: char, to: char) {
    for (first, last) in [('a', 'z'), ('A', 'Z')] {
        let (low, high) = (from.max(first), to.min(last));
        if low <= high {
            re.push_str(&format!("{}-{}", swap_case(low), swap_case(high)));
        }
    }
}

fn push_ci_escaped(re: &mut String, c: char) {
    if c.is_ascii_alphabetic() {
        re.push('[');
        re.push(c.to_ascii_lowercase());
        re.push(c.to_ascii_uppercase());
        re.push(']');
    } else if "\\.+()|^${}[]".contains(c) {
        re.push('\\');
        re.push(c);
    } else {
        re.push(c);
    }
}

fn quote(path: &Path) -> String {
    let s = path
        .to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    format!("\"{s}\"")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn globs_become_filters() {
        assert_eq!(
            filter("/Users/u/.ssh/**").as_deref(),
            Some("(subpath \"/Users/u/.ssh\")")
        );
        assert_eq!(
            filter("/Users/u/.netrc").as_deref(),
            Some("(subpath \"/Users/u/.netrc\")")
        );
        assert_eq!(
            filter("**/.env").as_deref(),
            Some("(regex #\"^(.*/)?\\.[eE][nN][vV]$\")")
        );
        assert_eq!(
            filter("**/.env.*").as_deref(),
            Some("(regex #\"^(.*/)?\\.[eE][nN][vV]\\.[^/]*$\")")
        );
        assert_eq!(
            filter("/Users/*/x/**").as_deref(),
            Some("(regex #\"^/[uU][sS][eE][rR][sS]/[^/]*/[xX]/.*$\")")
        );
        assert_eq!(
            filter("secrets/**").as_deref(),
            Some("(regex #\"^(.*/)?[sS][eE][cC][rR][eE][tT][sS]/.*$\")")
        );
        // Commas outside `{...}` must stay literal (never become `|` alternation).
        assert_eq!(filter("x,").as_deref(), Some("(regex #\"^(.*/)?[xX],$\")"));
        // Commas inside `{...}` become alternation; `[!...]` becomes `[^...]`.
        assert_eq!(
            filter("{a,b}[!0]").as_deref(),
            Some("(regex #\"^(.*/)?([aA]|[bB])[^0]$\")")
        );
        // Classes match either case too.
        assert_eq!(
            filter("[k0]ey[a-z][!M-P]").as_deref(),
            Some("(regex #\"^(.*/)?[kK0][eE][yY][a-zA-Z][^M-Pm-p]$\")")
        );
        // Quotes are escaped rather than dropping the deny rule.
        assert_eq!(
            filter("a\"b").as_deref(),
            Some("(regex #\"^(.*/)?[aA]\\\"[bB]$\")")
        );
    }

    #[test]
    fn profile_has_every_part() {
        let spec = Spec {
            writable: vec![PathBuf::from("/w"), PathBuf::from("/private/tmp")],
            deny: vec!["/h/.ssh/**".into(), "**/.env".into()],
            protected: vec![PathBuf::from("/w/.git/hooks")],
            network: false,
            unix_sockets: false,
            localhost: false,
            container: false,
            limits: crate::Limits::default(),
        };
        let p = profile(&spec);
        for part in [
            "(allow default)",
            "(require-any (subpath \"/w\") (subpath \"/private/tmp\")",
            "(deny file-write* (subpath \"/w/.git/hooks\"))",
            "(deny file-write-unlink (literal \"/w/.git\") (literal \"/w/.git/hooks\"))",
            "(subpath \"/h/.ssh\")",
            "(deny network*)",
            "(deny mach-lookup)",
            "(deny signal (target others))",
            "(target others)",
        ] {
            assert!(p.contains(part), "{part} missing from\n{p}");
        }
        assert!(!p.contains("/dev/tty"), "tty must not be writable\n{p}");
        assert!(!p.contains("localhost"), "no localhost unless asked\n{p}");
        let local = profile(&Spec {
            localhost: true,
            ..spec.clone()
        });
        assert!(local.contains("(deny network*)"));
        assert!(local.contains("(allow network-outbound (remote ip \"localhost:*\"))"));
        let server = profile(&Spec {
            network: true,
            unix_sockets: true,
            ..spec.clone()
        });
        assert!(!server.contains("unix-socket"), "{server}");
        let open = profile(&Spec {
            network: true,
            ..spec
        });
        assert!(!open.contains("(deny network*)"));
        assert!(open.contains("(deny network-outbound (remote unix-socket))"));
        assert!(open.contains("(global-name \"com.apple.trustd\")"));
        assert!(
            !p.contains("com.apple.trustd"),
            "no trust lookups without the network"
        );
        assert!(
            !open.contains("com.apple.SecurityServer"),
            "the keychain stays closed"
        );
    }
}
