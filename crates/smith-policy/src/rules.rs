//! Matching command rules against a parsed argv.
//!
//! `allow` rules match strictly, by argv prefix: `["git", "status"]` allows `git status --short`, but
//! `git -C elsewhere status` asks, because options before the subcommand can change what it does.
//!
//! `deny` and `ask` rules match the way the command means it, so spelling it differently doesn't get past them:
//! - options before a word are skipped (`git -C dir push`, `cargo +nightly publish`, `kubectl -n x delete`),
//!   including the values of the global options listed in [`VALUE_OPTIONS`];
//! - a flag in the rule is found anywhere in the command, bundled or split (`rm -rf` matches `rm -r -f`,
//!   `rm -fr`, `rm -R --force x`), with the long names in [`ALIASES`].
//!
//! They still miss what the argv doesn't show: `alias`, a variable as the subcommand (`git $X`), a program's
//! own config (`[alias] p = push`), or an unknown global option that takes a value.

use crate::normalize_program_name;

/// Global options that take a value as the next argument, per program, so the value isn't read as the
/// subcommand.
const VALUE_OPTIONS: &[(&str, &[&str])] = &[
    (
        "git",
        &[
            "-C",
            "-c",
            "--git-dir",
            "--work-tree",
            "--namespace",
            "--config-env",
            "--super-prefix",
            "--attr-source",
        ],
    ),
    (
        "cargo",
        &[
            "-Z",
            "-C",
            "--config",
            "--color",
            "--manifest-path",
            "--target-dir",
            "-p",
            "--package",
            "-j",
            "--jobs",
            "-F",
            "--features",
            "--target",
            "--profile",
        ],
    ),
    (
        "docker",
        &[
            "-H",
            "--host",
            "-c",
            "--context",
            "--config",
            "-l",
            "--log-level",
            "--tlscacert",
            "--tlscert",
            "--tlskey",
        ],
    ),
    (
        "podman",
        &["--connection", "-c", "--url", "--root", "--runroot"],
    ),
    (
        "kubectl",
        &[
            "-n",
            "--namespace",
            "--context",
            "--kubeconfig",
            "-s",
            "--server",
            "--cluster",
            "--user",
            "--as",
            "--token",
        ],
    ),
    (
        "helm",
        &["-n", "--namespace", "--kube-context", "--kubeconfig"],
    ),
    ("gh", &["-R", "--repo"]),
    ("npm", &["--prefix", "-w", "--workspace"]),
    ("pnpm", &["-C", "--dir", "--filter", "-F"]),
    ("yarn", &["--cwd"]),
    ("terraform", &["-chdir"]),
    (
        "aws",
        &["--profile", "--region", "--output", "--endpoint-url"],
    ),
];

/// Flags that mean the same, per program (`*` = any program). The first entry of a group is its name.
const ALIASES: &[(&str, &[&str])] = &[
    ("rm", &["-r", "-R", "--recursive"]),
    ("rm", &["-f", "--force"]),
    ("cp", &["-r", "-R", "--recursive"]),
    ("chmod", &["-R", "--recursive"]),
    ("chown", &["-R", "--recursive"]),
    ("git", &["-f", "--force"]),
    ("git", &["-d", "--delete"]),
    ("git", &["-D"]),
];

/// Programs whose options are words after a single dash (`find -delete`), so letters aren't bundled.
const SINGLE_DASH_LONG: &[&str] = &[
    "find",
    "terraform",
    "tofu",
    "go",
    "java",
    "openssl",
    "ffmpeg",
];

/// The strict form, for `allow`: same program, and the rule's arguments are the first arguments of the command.
pub(crate) fn prefix_match(rule: &[String], argv: &[String]) -> bool {
    !argv.is_empty()
        && rule.len() <= argv.len()
        && rule
            .first()
            .is_some_and(|p| normalize_program_name(p) == normalize_program_name(&argv[0]))
        && rule[1..] == argv[1..rule.len()]
}

/// The liberal form, for `deny` and `ask` (see the module docs).
pub(crate) fn meaning_match(rule: &[String], argv: &[String]) -> bool {
    if prefix_match(rule, argv) {
        return true;
    }
    let (Some(rule_program), Some(program)) = (rule.first(), argv.first()) else {
        return false;
    };
    let program = normalize_program_name(program);
    if normalize_program_name(rule_program) != program {
        return false;
    }
    // `--` is neither: `git checkout --` is about commands that have one, wherever it is.
    let separator = rule[1..].iter().any(|a| a == "--");
    let (flags, words): (Vec<&String>, Vec<&String>) = rule[1..]
        .iter()
        .filter(|a| *a != "--")
        .partition(|a| is_flag(a));
    let parsed = Parsed::new(&program, &argv[1..]);
    (!separator || parsed.separator)
        && words.len() <= parsed.words.len()
        && words.iter().zip(&parsed.words).all(|(w, a)| w == a)
        && flags.iter().all(|f| parsed.has_flag(&program, f))
}

fn is_flag(arg: &str) -> bool {
    arg.len() > 1 && arg.starts_with('-')
}

/// A command's arguments split into positional words and flags.
struct Parsed<'a> {
    words: Vec<&'a String>,
    /// Short flags, one char each (`-rf` gives `r` and `f`).
    short: Vec<char>,
    /// Long flags without a value (`--force=x` gives `--force`).
    long: Vec<&'a str>,
    /// Whether there is a `--`.
    separator: bool,
}

impl<'a> Parsed<'a> {
    fn new(program: &str, args: &'a [String]) -> Self {
        let takes_value = VALUE_OPTIONS
            .iter()
            .find(|(p, _)| *p == program)
            .map_or(&[][..], |(_, opts)| *opts);
        let mut out = Parsed {
            words: Vec::new(),
            short: Vec::new(),
            long: Vec::new(),
            separator: false,
        };
        let mut iter = args.iter();
        while let Some(arg) = iter.next() {
            if arg == "--" {
                out.separator = true;
                out.words.extend(iter.by_ref());
                break;
            }
            // `cargo +nightly publish`, `rustup +beta …`: a toolchain, not a word.
            if out.words.is_empty() && arg.starts_with('+') && matches!(program, "cargo" | "rustup")
            {
                continue;
            }
            if !is_flag(arg) {
                out.words.push(arg);
                continue;
            }
            // Before the first word, a global option's value is not a word.
            if out.words.is_empty() && takes_value.contains(&arg.as_str()) {
                iter.next();
            }
            if let Some(long) = arg.strip_prefix("--") {
                out.long
                    .push(&arg[..2 + long.split_once('=').map_or(long.len(), |(n, _)| n.len())]);
            } else {
                // `-chdir=dir` style single-dash long options are recorded whole too.
                out.long
                    .push(&arg[..arg.split_once('=').map_or(arg.len(), |(n, _)| n.len())]);
                out.short.extend(arg[1..].chars().take_while(|c| *c != '='));
            }
        }
        out
    }

    fn has_flag(&self, program: &str, flag: &str) -> bool {
        fn group<'f>(program: &str, f: &'f str) -> Vec<&'f str> {
            ALIASES
                .iter()
                .find(|(p, names)| *p == program && names.contains(&f))
                .map_or_else(|| vec![f], |(_, names)| names.to_vec())
        }
        if let Some(long) = flag.strip_prefix("--") {
            let name = &flag[..2 + long.split_once('=').map_or(long.len(), |(n, _)| n.len())];
            return group(program, name).iter().any(|g| self.has_one(g));
        }
        // `-delete`, `-chdir=prod`: one option, not letters. Its value isn't compared, as with `--long=value`.
        if SINGLE_DASH_LONG.contains(&program) || flag.contains('=') {
            return self.has_one(flag.split_once('=').map_or(flag, |(name, _)| name));
        }
        // A short flag in the rule: every letter must be there (`-rf` = `-r` and `-f`).
        flag[1..].chars().all(|c| {
            group(program, &format!("-{c}"))
                .iter()
                .any(|g| self.has_one(g))
        })
    }

    fn has_one(&self, flag: &str) -> bool {
        if flag.starts_with("--") {
            self.long.contains(&flag)
        } else {
            let mut chars = flag[1..].chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) => self.short.contains(&c),
                _ => self.long.contains(&flag),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_owned).collect()
    }

    fn deny(rule: &str, cmd: &str) -> bool {
        meaning_match(&v(rule), &v(cmd))
    }

    #[test]
    fn global_options_do_not_hide_the_subcommand() {
        for cmd in [
            "git push",
            "git -C . push origin main",
            "git -c core.sshCommand=x push",
            "git --git-dir=.git --work-tree . push",
            "git --no-pager -P push",
            "cargo +nightly publish",
            "cargo -Z unstable-options --locked publish",
            "/usr/bin/git -C /tmp push",
        ] {
            let rule = if cmd.contains("cargo") {
                "cargo publish"
            } else {
                "git push"
            };
            assert!(deny(rule, cmd), "{rule} should match {cmd}");
        }
        assert!(deny(
            "kubectl delete",
            "kubectl -n prod --context x delete pod a"
        ));
        assert!(deny("gh pr merge", "gh -R o/r pr merge 1"));
        assert!(deny("terraform destroy", "terraform -chdir=infra destroy"));
    }

    #[test]
    fn flags_match_bundled_split_reordered_or_long() {
        for cmd in [
            "rm -rf /",
            "rm -fr x",
            "rm -r -f x",
            "rm -R --force x",
            "rm --recursive --force x",
            "rm x -rf",
            "rm -rfv x",
        ] {
            assert!(deny("rm -rf", cmd), "{cmd}");
        }
        assert!(deny("git push --force", "git push -f origin main"));
        assert!(deny("git push --force", "git -C . push origin --force"));
        assert!(deny("git branch -D", "git branch -D topic"));
    }

    #[test]
    fn different_commands_do_not_match() {
        for (rule, cmd) in [
            ("git push", "git commit -m push"),
            ("git push", "git log --grep push"),
            ("git push", "git"),
            ("git push", "gitk push"),
            ("rm -rf", "rm -r x"),
            ("rm -rf", "rm x"),
            ("rm -rf", "rm -- -rf"),
            ("git push --force", "git push origin"),
            ("git push --force", "git push --force-with-lease"),
            ("cargo publish", "cargo build -p publish"),
        ] {
            assert!(!deny(rule, cmd), "{rule} should not match {cmd}");
        }
    }

    #[test]
    fn single_dash_words_and_separators_are_not_letters() {
        assert!(deny("find -delete", "find . -name x -delete"));
        assert!(
            !deny("find -delete", "find . -type l -name x -depth"),
            "its letters, but not the option"
        );
        assert!(deny("terraform -chdir=prod", "terraform -chdir=prod plan"));
        assert!(deny(
            "terraform -chdir=prod",
            "terraform -no-color -chdir=prod plan"
        ));
        assert!(!deny("terraform -chdir=prod", "terraform plan"));
        assert!(deny("git checkout --", "git -C sub checkout HEAD -- a.rs"));
        assert!(!deny("git checkout --", "git -C sub checkout main"));
    }

    #[test]
    fn allow_rules_stay_strict() {
        assert!(prefix_match(&v("git status"), &v("git status --short")));
        assert!(!prefix_match(&v("git status"), &v("git -C x status")));
        assert!(!prefix_match(&v("git status"), &v("git")));
        assert!(!prefix_match(&v("git status"), &[]));
    }
}
