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

/// Device files every command may write.
const DEVICES: &str = r#"(literal "/dev/null") (literal "/dev/zero") (literal "/dev/dtracehelper")
    (regex #"^/dev/fd/") (regex #"^/dev/tty") (regex #"^/dev/std(in|out|err)$")"#;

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
    }
    // Other processes' arguments and environment (where the provider API keys live).
    p.push_str("(deny process-info* (target others))\n");
    p.push_str(
        "(deny sysctl-read (sysctl-name \"kern.procargs\") (sysctl-name \"kern.procargs2\"))\n",
    );
    p
}

/// A Seatbelt filter for one deny glob: `subpath` for a literal path or `dir/**`, else a regex.
fn filter(glob: &str) -> Option<String> {
    if glob.contains('"') {
        return None;
    }
    let literal = |s: &str| !s.contains(['*', '?', '[', '{']);
    if let Some(dir) = glob
        .strip_suffix("/**")
        .filter(|d| literal(d) && d.starts_with('/'))
    {
        return Some(format!("(subpath {})", quote(Path::new(dir))));
    }
    if literal(glob) && glob.starts_with('/') {
        return Some(format!("(subpath {})", quote(Path::new(glob))));
    }
    Some(format!("(regex #\"{}\")", glob_regex(glob)))
}

/// A glob as an anchored regex. `**/` matches any number of directories; relative globs match at any depth.
fn glob_regex(glob: &str) -> String {
    let mut re = String::from("^");
    if !glob.starts_with('/') && !glob.starts_with("**") {
        re.push_str("(.*/)?");
    }
    let chars: Vec<char> = glob.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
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
            '{' => re.push('('),
            '}' => re.push(')'),
            ',' => re.push('|'),
            '[' | ']' => re.push(chars[i]),
            c if "\\.+()|^$".contains(c) => {
                re.push('\\');
                re.push(c);
            }
            c => re.push(c),
        }
        i += 1;
    }
    re.push('$');
    re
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
            Some("(regex #\"^(.*/)?\\.env$\")")
        );
        assert_eq!(
            filter("**/.env.*").as_deref(),
            Some("(regex #\"^(.*/)?\\.env\\.[^/]*$\")")
        );
        assert_eq!(
            filter("/Users/*/x/**").as_deref(),
            Some("(regex #\"^/Users/[^/]*/x/.*$\")")
        );
        assert_eq!(
            filter("secrets/**").as_deref(),
            Some("(regex #\"^(.*/)?secrets/.*$\")")
        );
        assert_eq!(filter("a\"b"), None);
    }

    #[test]
    fn profile_has_every_part() {
        let spec = Spec {
            writable: vec![PathBuf::from("/w"), PathBuf::from("/private/tmp")],
            deny: vec!["/h/.ssh/**".into(), "**/.env".into()],
            protected: vec![PathBuf::from("/w/.git/hooks")],
            network: false,
        };
        let p = profile(&spec);
        for part in [
            "(allow default)",
            "(require-any (subpath \"/w\") (subpath \"/private/tmp\")",
            "(deny file-write* (subpath \"/w/.git/hooks\"))",
            "(subpath \"/h/.ssh\")",
            "(deny network*)",
            "(target others)",
        ] {
            assert!(p.contains(part), "{part} missing from\n{p}");
        }
        let open = profile(&Spec {
            network: true,
            ..spec
        });
        assert!(!open.contains("(deny network*)"));
    }
}
