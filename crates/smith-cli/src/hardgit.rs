//! git as smith itself runs it (`/diff`, `/worktree`, `smith eval`): outside the sandbox, in a repository the
//! agent could write to. A repository's config can make git run programs: hooks, fsmonitor, filters, diff drivers,
//! signing programs, editors, credential helpers. Everything here turns those off, so these git commands only ever
//! run git.
//!
//! `-c` settings beat every config file, the repository's own included. Per-driver settings (`filter.<name>.*`)
//! can't be turned off by one setting, so the filter drivers the repository's own config defines are listed first
//! and each is overridden; those of the user's global or system config (git-lfs, say) are the user's and stay.
//! Diff drivers (`diff.<name>.textconv` / `.command`) are left to the callers' `--no-textconv --no-ext-diff`.

use std::ffi::OsString;
use std::path::Path;
use std::process::{Command, Stdio};

/// Settings that would make git run a program, turned off.
const SETTINGS: &[&str] = &[
    "core.fsmonitor=false",
    "core.hooksPath=/dev/null",
    "core.sshCommand=false",
    "core.pager=cat",
    "core.editor=false",
    "sequence.editor=false",
    "protocol.ext.allow=never",
    "diff.external=",
    // An empty value clears the list of helpers.
    "credential.helper=",
    "commit.gpgSign=false",
    "tag.gpgSign=false",
    "log.showSignature=false",
    "gpg.program=false",
    "gpg.openpgp.program=false",
    "gpg.ssh.program=false",
    "gpg.x509.program=false",
];

/// Environment that would point git elsewhere or make it run a program; the user's, but this git must only see
/// the repository it is given and run nothing.
const ENV_REMOVED: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_EXTERNAL_DIFF",
    "GIT_DIFF_OPTS",
    "GIT_SSH",
    "GIT_SSH_COMMAND",
    "GIT_ASKPASS",
    "GIT_EDITOR",
    "GIT_SEQUENCE_EDITOR",
    "GIT_PAGER",
    "GIT_EXEC_PATH",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
];

/// Global options that name the repository; they go before the `-c` settings and the subcommand alike.
fn is_repo_option(arg: &str) -> bool {
    arg.starts_with("--git-dir=") || arg.starts_with("--work-tree=")
}

/// Sets `cmd`'s environment for hardened git: what points git elsewhere or runs programs removed, no prompts.
pub(crate) fn env(cmd: &mut Command) -> &mut Command {
    for var in ENV_REMOVED {
        cmd.env_remove(var);
    }
    cmd.env("GIT_TERMINAL_PROMPT", "0")
}

/// The arguments for git in `dir` running `args` (which may start with `--git-dir=` / `--work-tree=`), with
/// everything that makes git run programs turned off. Fails when the repository defines a filter driver that
/// can't be overridden (a name with `=` in it), rather than letting git run it.
pub(crate) fn args(dir: &Path, args: &[&str]) -> Result<Vec<OsString>, String> {
    let split = args.iter().take_while(|a| is_repo_option(a)).count();
    let (repo, rest) = args.split_at(split);
    let mut out: Vec<OsString> = repo.iter().map(OsString::from).collect();
    for setting in SETTINGS {
        out.push("-c".into());
        out.push((*setting).into());
    }
    for name in repo_filters(dir, repo)? {
        for key in ["clean", "smudge", "process"] {
            out.push("-c".into());
            out.push(format!("filter.{name}.{key}=").into());
        }
        out.push("-c".into());
        out.push(format!("filter.{name}.required=false").into());
    }
    out.push("--no-pager".into());
    out.extend(rest.iter().map(OsString::from));
    Ok(out)
}

/// The filter drivers the repository's own config defines (`local` and `worktree` scope, includes too).
/// Reading config runs nothing.
fn repo_filters(dir: &Path, repo: &[&str]) -> Result<Vec<String>, String> {
    let mut cmd = Command::new("git");
    cmd.args(repo);
    for setting in SETTINGS {
        cmd.args(["-c", setting]);
    }
    let out = env(&mut cmd)
        .args([
            "config",
            "--show-scope",
            "--null",
            "--name-only",
            "--get-regexp",
            r"^filter\.",
        ])
        .current_dir(dir)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    // No filters (exit 1), or no readable config: the command itself will say what's wrong.
    if !out.status.success() {
        return Ok(Vec::new());
    }
    parse_filters(&out.stdout)
}

/// Driver names from `git config --show-scope --null --name-only` output (`scope\0name\0`…), repository scopes only.
fn parse_filters(output: &[u8]) -> Result<Vec<String>, String> {
    let text = String::from_utf8_lossy(output);
    let mut fields = text.split('\0');
    let mut names = Vec::new();
    while let (Some(scope), Some(key)) = (fields.next(), fields.next()) {
        if !matches!(scope, "local" | "worktree") {
            continue;
        }
        let Some(name) = key
            .strip_prefix("filter.")
            .and_then(|k| k.rsplit_once('.'))
            .map(|(name, _)| name)
        else {
            continue;
        };
        if name.contains('=') || name.contains('\n') {
            return Err(format!(
                "the repository's git config defines a filter smith can't turn off ({name:?}), so smith won't run \
                 git there; look at its .git/config"
            ));
        }
        if !names.iter().any(|n| n == name) {
            names.push(name.to_owned());
        }
    }
    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// For the Unix-only test below (it plants shell commands).
    #[cfg(unix)]
    fn run(dir: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .output()
            .expect("git")
            .status
            .success();
        assert!(ok, "git {args:?}");
    }

    #[test]
    fn repository_filters_are_listed_by_scope() {
        let out = b"global\0filter.lfs.clean\0local\0filter.x.clean\0local\0filter.x.process\0worktree\0filter.a.b.smudge\0";
        assert_eq!(parse_filters(out).expect("parse"), ["x", "a.b"]);
        assert!(parse_filters(b"local\0filter.a=b.clean\0").is_err());
        assert!(parse_filters(b"").expect("empty").is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_repositorys_filters_hooks_and_signing_run_nothing() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("r");
        std::fs::create_dir(&repo).expect("mkdir");
        let marker = tmp.path().join("ran");
        let touch = format!("touch {}", marker.display());
        run(&repo, &["init", "-q"]);
        std::fs::write(repo.join(".gitattributes"), "a filter=evil\n").expect("write");
        std::fs::write(repo.join("a"), "one\n").expect("write");
        run(&repo, &["config", "filter.evil.clean", &touch]);
        run(&repo, &["config", "filter.evil.process", &touch]);
        run(&repo, &["config", "commit.gpgSign", "true"]);
        run(&repo, &["config", "gpg.program", &touch]);
        std::fs::write(
            repo.join(".git/hooks/pre-commit"),
            format!("#!/bin/sh\n{touch}\n"),
        )
        .expect("hook");
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                repo.join(".git/hooks/pre-commit"),
                std::fs::Permissions::from_mode(0o755),
            )
            .expect("chmod");
        }

        for step in [
            &["status", "--short"][..],
            &["add", "-A"],
            &["commit", "-q", "-m", "x"],
            &["log", "-1", "--stat", "--no-textconv", "--no-ext-diff"],
        ] {
            let mut cmd = Command::new("git");
            let out = env(&mut cmd)
                .args(args(&repo, step).expect("args"))
                .current_dir(&repo)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@example.com")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@example.com")
                .output()
                .expect("git");
            assert!(out.status.success(), "{step:?}: {out:?}");
            assert!(
                !marker.exists(),
                "{step:?} ran a program from the repository"
            );
        }
    }
}
