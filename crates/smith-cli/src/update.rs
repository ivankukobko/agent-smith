//! `smith update`: replaces this `smith` with a newer release, when the release installer put it where it is.
//!
//! The release comes from GitHub's API (the latest, or the tag `--version` names). The archive for this platform
//! is downloaded next to the binary and checked against the release's SHA-256, then against the build's GitHub
//! attestation (`gh attestation verify`, signed by the repository's `release.yml` workflow). Then it is unpacked,
//! the new binary is asked its version, and it is renamed over this one. The checksum comes from the same place as
//! the archive, so it only catches a damaged download; the attestation shows the archive was built by the
//! repository's release workflow. Without the GitHub CLI nothing is installed unless `--skip-attestation` says so.
//!
//! A `smith` the installer didn't put there (a `cargo` build, a package manager) is left alone: the installer's
//! receipt (`~/.config/smith-cli/smith-cli-receipt.json`) must name this binary's directory.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use semver::Version;
use serde::Deserialize;

const API: &str = "https://api.github.com";
/// Largest archive downloaded.
const MAX_ARCHIVE: usize = 256 << 20;
/// Largest release description or checksum file read.
const MAX_SMALL: usize = 8 << 20;
/// Largest binary unpacked.
#[cfg(not(windows))]
const MAX_BINARY: u64 = 512 << 20;

/// What `smith update` was asked.
#[derive(Debug, Default)]
pub(crate) struct Args {
    /// Only say whether there is a newer release.
    pub check: bool,
    /// This version rather than the latest.
    pub version: Option<String>,
    /// Install without checking the GitHub attestation (which needs `gh`).
    pub skip_attestation: bool,
}

/// The installer's record of what it installed where.
#[derive(Debug, Deserialize)]
struct Receipt {
    install_prefix: PathBuf,
    source: Option<ReceiptSource>,
}

#[derive(Debug, Deserialize)]
struct ReceiptSource {
    owner: String,
    name: String,
}

#[derive(Debug, Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Debug, Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
}

fn exe_name() -> &'static str {
    if cfg!(windows) { "smith.exe" } else { "smith" }
}

/// Where the installer writes its receipt.
fn receipt_path() -> Option<PathBuf> {
    let var = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let dir = if cfg!(windows) {
        var("LOCALAPPDATA")
    } else {
        var("XDG_CONFIG_HOME").or_else(|| var("HOME").map(|h| h.join(".config")))
    };
    dir.map(|d| d.join("smith-cli").join("smith-cli-receipt.json"))
}

/// The release archive for this platform: its target and extension.
fn target() -> Option<(&'static str, &'static str)> {
    Some(match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => ("aarch64-apple-darwin", "tar.xz"),
        ("macos", "x86_64") => ("x86_64-apple-darwin", "tar.xz"),
        ("linux", "aarch64") => ("aarch64-unknown-linux-musl", "tar.xz"),
        ("linux", "x86_64") => ("x86_64-unknown-linux-musl", "tar.xz"),
        ("windows", "x86_64") => ("x86_64-pc-windows-msvc", "zip"),
        _ => return None,
    })
}

/// The GitHub repository releases come from (`owner/name`).
fn repository(receipt: Option<&Receipt>) -> String {
    receipt
        .and_then(|r| r.source.as_ref())
        .map(|s| format!("{}/{}", s.owner, s.name))
        .unwrap_or_else(|| {
            env!("CARGO_PKG_REPOSITORY")
                .trim_start_matches("https://github.com/")
                .trim_end_matches('/')
                .to_owned()
        })
}

fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .user_agent(concat!("smith/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(30))
        .timeout(Duration::from_secs(600))
        .build()?)
}

/// Reads at most `cap` bytes of `url`'s body.
async fn download(client: &reqwest::Client, url: &str, cap: usize) -> Result<Vec<u8>> {
    let mut response = client
        .get(url)
        .header(
            "accept",
            "application/vnd.github+json, application/octet-stream",
        )
        .send()
        .await
        .with_context(|| format!("cannot reach {url}"))?;
    let status = response.status();
    if !status.is_success() {
        bail!("{url}: HTTP {status}");
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if body.len() + chunk.len() > cap {
            bail!("{url}: larger than {} MiB", cap >> 20);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// The release `version` names, or the latest one.
async fn release(
    client: &reqwest::Client,
    api: &str,
    repo: &str,
    version: Option<&Version>,
) -> Result<Release> {
    let url = match version {
        Some(v) => format!("{api}/repos/{repo}/releases/tags/v{v}"),
        None => format!("{api}/repos/{repo}/releases/latest"),
    };
    let body = download(client, &url, MAX_SMALL)
        .await
        .map_err(|e| match version {
            Some(v) if e.to_string().contains("404") => {
                anyhow!("there is no release {v} of {repo}")
            }
            _ => e,
        })?;
    serde_json::from_slice(&body).with_context(|| format!("{url}: not a GitHub release"))
}

/// Checks `bytes` against a `.sha256` file (`<hex> [*]<name>`).
fn check_sum(bytes: &[u8], sums: &[u8]) -> Result<()> {
    let text = String::from_utf8_lossy(sums);
    let expected = text
        .split_whitespace()
        .next()
        .ok_or_else(|| anyhow!("the checksum file is empty"))?
        .to_ascii_lowercase();
    let actual = smith_config::sha256_hex(bytes);
    if expected != actual {
        bail!("the download doesn't match its checksum (expected {expected}, got {actual})");
    }
    Ok(())
}

/// Checks the archive's GitHub build attestation with the GitHub CLI; returns what to tell the user.
/// What installing a release needs that isn't there: the GitHub CLI, signed in. `None` when it is ready.
/// `signed_in`: also check that an account is signed in, which contacts GitHub.
pub(crate) fn gh_missing(signed_in: bool) -> Option<String> {
    gh_missing_with("gh", signed_in)
}

/// [`gh_missing`] with `gh` at `program`. `gh auth status` exits non-zero when no account is signed in (it also
/// takes `GH_TOKEN`).
fn gh_missing_with(program: &str, signed_in: bool) -> Option<String> {
    let run = |args: &[&str]| {
        Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
    };
    match run(&["--version"]) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Some(
                "smith update checks each release's build attestation with the GitHub CLI (gh), which isn't \
                 installed: install it (https://cli.github.com) and run `gh auth login`"
                    .into(),
            );
        }
        Err(e) => {
            return Some(format!(
                "smith update needs the GitHub CLI (gh), which won't run: {e}"
            ));
        }
        Ok(_) if !signed_in => return None,
        Ok(_) => {}
    }
    match run(&["auth", "status"]) {
        Ok(status) if status.success() => None,
        _ => Some(
            "smith update checks each release's build attestation with the GitHub CLI (gh), which isn't signed \
             in: run `gh auth login`"
                .into(),
        ),
    }
}

fn attest(archive: &Path, repo: &str, skip: bool) -> Result<String> {
    attest_with("gh", archive, repo, skip)
}

/// The arguments for `gh` that check `archive` was built by `repo`'s release workflow, not just by any workflow
/// in the repository (a pull-request or test workflow could otherwise attest a build).
fn attest_args(archive: &Path, repo: &str) -> Vec<std::ffi::OsString> {
    vec![
        "attestation".into(),
        "verify".into(),
        archive.into(),
        "--repo".into(),
        repo.into(),
        "--signer-workflow".into(),
        format!("{repo}/.github/workflows/release.yml").into(),
    ]
}

/// [`attest`] with `gh` at `program`. Without `gh` nothing is installed: the checksum comes from the same release
/// as the archive, so it alone shows nothing about who built it.
fn attest_with(program: &str, archive: &Path, repo: &str, skip: bool) -> Result<String> {
    if skip {
        return Ok("the build attestation wasn't checked (--skip-attestation)".into());
    }
    let out = match Command::new(program)
        .args(attest_args(archive, repo))
        .stdin(Stdio::null())
        .output()
    {
        Ok(out) => out,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => bail!(
            "the GitHub CLI (gh) isn't installed, so the archive's build attestation can't be checked and nothing \
             was installed: install gh and run `gh auth login`, or pass --skip-attestation to install without \
             the check"
        ),
        Err(e) => bail!("cannot run gh to check the build attestation: {e}"),
    };
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr);
        bail!(
            "gh couldn't verify the archive's build attestation, so nothing was installed:\n{}\n\
             (if gh just isn't signed in, `gh auth login` fixes it; --skip-attestation installs without the check)",
            why.trim()
        );
    }
    Ok("its GitHub build attestation checks out".into())
}

/// Unpacks the binary from a release archive into `dir`; returns its path.
#[cfg(not(windows))]
fn unpack(archive: &[u8], dir: &Path) -> Result<PathBuf> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let mut tar_bytes = Vec::new();
    lzma_rs::xz_decompress(&mut std::io::BufReader::new(archive), &mut tar_bytes)
        .map_err(|e| anyhow!("can't unpack the archive: {e:?}"))?;
    let mut tar = tar::Archive::new(&tar_bytes[..]);
    for entry in tar.entries()? {
        let mut entry = entry?;
        let is_smith = entry.header().entry_type().is_file()
            && entry.path()?.file_name() == Some(exe_name().as_ref());
        if !is_smith {
            continue;
        }
        let out = dir.join(format!("{}.new", exe_name()));
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o755)
            .open(&out)?;
        std::io::copy(&mut (&mut entry).take(MAX_BINARY), &mut file)?;
        file.sync_all()?;
        return Ok(out);
    }
    bail!("the archive has no {}", exe_name())
}

/// Unpacks the binary from a release archive into `dir` with Windows' own `tar.exe`, which reads zip files.
#[cfg(windows)]
fn unpack(archive: &[u8], dir: &Path) -> Result<PathBuf> {
    let zip = dir.join("release.zip");
    std::fs::write(&zip, archive)?;
    let out = dir.join("unpacked");
    std::fs::create_dir_all(&out)?;
    let system =
        std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
    let status = Command::new(system.join("System32").join("tar.exe"))
        .arg("-xf")
        .arg(&zip)
        .arg("-C")
        .arg(&out)
        .arg(exe_name())
        .stdin(Stdio::null())
        .status()
        .context("cannot run tar.exe to unpack the archive")?;
    let exe = out.join(exe_name());
    if !status.success() || !exe.is_file() {
        bail!("the archive has no {}", exe_name());
    }
    Ok(exe)
}

/// Asks the new binary its version: it must run here and be the one expected.
fn check_version(binary: &Path, version: &Version) -> Result<()> {
    let out = Command::new(binary)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .context("the new smith doesn't run here")?;
    let said = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() || said.trim() != format!("smith {version}") {
        bail!(
            "the new smith says {:?}, not \"smith {version}\": nothing was installed",
            said.trim()
        );
    }
    Ok(())
}

/// Puts `new` where `exe` is. On Unix a rename replaces it (running copies keep the old file); Windows can't
/// replace a running program but can rename it, so the old one moves aside to `smith.old.exe`.
fn replace(exe: &Path, new: &Path) -> Result<()> {
    if cfg!(windows) {
        let old = exe.with_file_name("smith.old.exe");
        let _ = std::fs::remove_file(&old);
        std::fs::rename(exe, &old)
            .with_context(|| format!("cannot move {} aside", exe.display()))?;
        if let Err(e) = std::fs::rename(new, exe) {
            let _ = std::fs::rename(&old, exe);
            return Err(e).with_context(|| format!("cannot replace {}", exe.display()));
        }
        Ok(())
    } else {
        std::fs::rename(new, exe).with_context(|| format!("cannot replace {}", exe.display()))
    }
}

/// Everything after the download: checks the archive, unpacks it in `work` and puts the binary in place of
/// `exe`. `attest` checks the archive (written to `work` as `name`) before anything is unpacked.
fn install(
    exe: &Path,
    work: &Path,
    name: &str,
    archive: &[u8],
    sums: &[u8],
    version: &Version,
    attest: impl FnOnce(&Path) -> Result<String>,
) -> Result<String> {
    check_sum(archive, sums)?;
    let saved = work.join(name);
    std::fs::write(&saved, archive)?;
    let attested = attest(&saved)?;
    let new = unpack(archive, work)?;
    check_version(&new, version)?;
    replace(exe, &new)?;
    Ok(attested)
}

/// Records the new version in the installer's receipt, so the installer and `smith update` agree.
fn update_receipt(path: &Path, version: &Version) {
    let Ok(text) = std::fs::read(path) else {
        return;
    };
    let Ok(mut value) = serde_json::from_slice::<serde_json::Value>(&text) else {
        return;
    };
    value["version"] = serde_json::Value::String(version.to_string());
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, value.to_string()).is_ok() && std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

fn read_receipt(path: Option<&Path>) -> Option<Receipt> {
    path.and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
}

/// Whether the installer's receipt names `exe`'s directory: then `smith update` may replace it.
fn installed_here(receipt: Option<&Receipt>, exe: &Path) -> bool {
    receipt.is_some_and(|r| {
        dunce::canonicalize(r.install_prefix.join(exe_name()))
            .ok()
            .as_deref()
            == Some(exe)
    })
}

/// Whether this `smith` is one the release installer put in place, so `smith update` can update it.
pub(crate) fn installed_by_installer() -> bool {
    std::env::current_exe()
        .and_then(dunce::canonicalize)
        .is_ok_and(|exe| installed_here(read_receipt(receipt_path().as_deref()).as_ref(), &exe))
}

pub(crate) fn run(args: Args) -> Result<ExitCode> {
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    let current = Version::parse(env!("CARGO_PKG_VERSION"))?;
    let wanted = args
        .version
        .as_deref()
        .map(|v| Version::parse(v.trim_start_matches('v')))
        .transpose()
        .context("--version takes a version such as 0.6.0")?;
    let exe = dunce::canonicalize(std::env::current_exe()?)?;
    if cfg!(windows) {
        let _ = std::fs::remove_file(exe.with_file_name("smith.old.exe"));
    }
    let receipt_file = receipt_path();
    let receipt = read_receipt(receipt_file.as_deref());
    let installed = installed_here(receipt.as_ref(), &exe);
    let repo = repository(receipt.as_ref());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let client = client()?;
    let release = runtime.block_on(release(&client, API, &repo, wanted.as_ref()))?;
    let version = Version::parse(release.tag_name.trim_start_matches('v'))
        .with_context(|| format!("the release tag {} isn't a version", release.tag_name))?;
    if version == current {
        writeln!(out, "smith {current} is installed already")?;
        return Ok(ExitCode::SUCCESS);
    }
    if wanted.is_none() && version < current {
        writeln!(
            out,
            "smith {current} is newer than the latest release ({version})"
        )?;
        return Ok(ExitCode::SUCCESS);
    }
    if args.check {
        writeln!(
            out,
            "smith {version} is available (this is {current}): smith update installs it"
        )?;
        if let Some(missing) = gh_missing(true) {
            writeln!(out, "first: {missing}")?;
        }
        return Ok(ExitCode::SUCCESS);
    }
    if !installed {
        bail!(
            "this smith ({}) wasn't put there by the release installer, so smith update leaves it alone: update it \
             the way you installed it, or install the release with the installer (see the README)",
            exe.display()
        );
    }
    // Said before downloading anything, rather than after.
    if !args.skip_attestation
        && let Some(missing) = gh_missing(true)
    {
        bail!(
            "{missing}. Nothing was downloaded. To install without checking the attestation, run \
             smith update --skip-attestation (then only the checksum, from the same release, is checked)"
        );
    }
    let (triple, ext) =
        target().ok_or_else(|| anyhow!("there are no release builds for this platform"))?;
    let name = format!("smith-cli-{triple}.{ext}");
    let asset = |n: &str| {
        release
            .assets
            .iter()
            .find(|a| a.name == n)
            .map(|a| a.browser_download_url.clone())
            .ok_or_else(|| anyhow!("release {version} has no {n}"))
    };
    let (archive_url, sums_url) = (asset(&name)?, asset(&format!("{name}.sha256"))?);
    let dir = exe
        .parent()
        .ok_or_else(|| anyhow!("{} has no directory", exe.display()))?;
    let work = tempfile::Builder::new()
        .prefix(".smith-update-")
        .tempdir_in(dir)
        .with_context(|| format!("cannot write in {}", dir.display()))?;
    writeln!(std::io::stderr(), "downloading smith {version} ({name})…")?;
    let (archive, sums) = runtime.block_on(async {
        let archive = download(&client, &archive_url, MAX_ARCHIVE).await?;
        let sums = download(&client, &sums_url, MAX_SMALL).await?;
        anyhow::Ok((archive, sums))
    })?;
    let attested = install(
        &exe,
        work.path(),
        &name,
        &archive,
        &sums,
        &version,
        |file| attest(file, &repo, args.skip_attestation),
    )?;
    if let Some(path) = &receipt_file {
        update_receipt(path, &version);
    }
    writeln!(
        out,
        "updated smith {current} → {version} in {}; the checksum matches and {attested}.\n\
         Running smith sessions (and editors using smith acp) keep the old version until they start it again.",
        dir.display()
    )?;
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksums_must_match() {
        let sum = format!("{} *a.tar.xz\n", smith_config::sha256_hex(b"archive"));
        check_sum(b"archive", sum.as_bytes()).expect("matches");
        let err = check_sum(b"tampered", sum.as_bytes()).expect_err("differs");
        assert!(err.to_string().contains("doesn't match"), "{err}");
        assert!(check_sum(b"archive", b"").is_err());
    }

    #[test]
    fn attestation_is_pinned_to_the_release_workflow_and_fails_closed_without_gh() {
        let args = attest_args(Path::new("a.tar.xz"), "o/n");
        let pos = args
            .iter()
            .position(|a| a == "--signer-workflow")
            .expect("--signer-workflow");
        assert_eq!(args[pos + 1], "o/n/.github/workflows/release.yml");
        let missing = "smith-test-no-such-gh-binary";
        let err = attest_with(missing, Path::new("a.tar.xz"), "o/n", false)
            .expect_err("no gh must install nothing");
        assert!(err.to_string().contains("nothing was installed"), "{err}");
        assert!(attest_with(missing, Path::new("a.tar.xz"), "o/n", true).is_ok());
    }

    #[test]
    fn a_missing_or_signed_out_gh_is_named() {
        let missing = gh_missing_with("smith-test-no-such-gh-binary", false).expect("missing");
        assert!(
            missing.contains("isn't installed") && missing.contains("cli.github.com"),
            "{missing}"
        );
        // A gh that runs but has no account signed in.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir = tempfile::tempdir().expect("tempdir");
            let gh = dir.path().join("gh");
            std::fs::write(&gh, "#!/bin/sh\n[ \"$1\" = auth ] && exit 1\nexit 0\n").expect("write");
            std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).expect("chmod");
            let gh = gh.to_string_lossy().into_owned();
            assert_eq!(
                gh_missing_with(&gh, false),
                None,
                "installed is all --offline checks"
            );
            let signed_out = gh_missing_with(&gh, true).expect("signed out");
            assert!(
                signed_out.contains("gh auth login") && signed_out.contains("isn't signed in"),
                "{signed_out}"
            );
            std::fs::write(dir.path().join("gh"), "#!/bin/sh\nexit 0\n").expect("write");
            assert_eq!(gh_missing_with(&gh, true), None);
        }
    }

    #[test]
    fn the_repository_comes_from_the_receipt() {
        let receipt: Receipt = serde_json::from_str(
            r#"{"install_prefix":"/x","binaries":["smith"],"source":{"release_type":"github","owner":"o","name":"n","app_name":"smith-cli"},"version":"0.6.0"}"#,
        )
        .expect("receipt");
        assert_eq!(repository(Some(&receipt)), "o/n");
        assert_eq!(repository(None), "ivankukobko/agent-smith");
    }

    #[cfg(unix)]
    fn release_archive(script: &str) -> Vec<u8> {
        let mut tar = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(script.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        tar.append_data(&mut header, "smith-cli-x/smith", script.as_bytes())
            .expect("append");
        let tar = tar.into_inner().expect("tar");
        let mut xz = Vec::new();
        lzma_rs::xz_compress(&mut &tar[..], &mut xz).expect("xz");
        xz
    }

    #[cfg(unix)]
    #[test]
    fn a_release_replaces_the_binary_after_its_checks() {
        let dir = tempfile::tempdir().expect("tempdir");
        let exe = dir.path().join("smith");
        std::fs::write(&exe, "old").expect("write");
        let work = tempfile::tempdir_in(dir.path()).expect("work");
        let version = Version::parse("9.9.9").expect("version");
        let archive = release_archive("#!/bin/sh\necho 'smith 9.9.9'\n");
        let sums = smith_config::sha256_hex(&archive);

        // A failed attestation installs nothing.
        let refused = install(
            &exe,
            work.path(),
            "a.tar.xz",
            &archive,
            sums.as_bytes(),
            &version,
            |_| bail!("not attested"),
        );
        assert!(refused.is_err());
        assert_eq!(std::fs::read_to_string(&exe).expect("read"), "old");

        // Nor does a binary that isn't the version expected.
        let work = tempfile::tempdir_in(dir.path()).expect("work");
        let liar = release_archive("#!/bin/sh\necho 'smith 1.0.0'\n");
        let liar_sums = smith_config::sha256_hex(&liar);
        let err = install(
            &exe,
            work.path(),
            "a.tar.xz",
            &liar,
            liar_sums.as_bytes(),
            &version,
            |_| Ok(String::new()),
        )
        .expect_err("wrong version");
        assert!(err.to_string().contains("smith 1.0.0"), "{err}");
        assert_eq!(std::fs::read_to_string(&exe).expect("read"), "old");

        let work = tempfile::tempdir_in(dir.path()).expect("work");
        let attested = install(
            &exe,
            work.path(),
            "a.tar.xz",
            &archive,
            sums.as_bytes(),
            &version,
            |file| {
                assert!(file.is_file());
                Ok("attested".into())
            },
        )
        .expect("install");
        assert_eq!(attested, "attested");
        let out = Command::new(&exe).arg("--version").output().expect("run");
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "smith 9.9.9");
    }

    #[tokio::test]
    async fn releases_are_found_by_tag_or_as_the_latest() {
        let server = smith_testkit::FakeServer::start(vec![
            smith_testkit::Reply::status(
                200,
                r#"{"tag_name":"v0.7.0","assets":[{"name":"smith-cli-x.tar.xz","browser_download_url":"{{url}}/a"}]}"#,
            ),
            smith_testkit::Reply::status(404, r#"{"message":"Not Found"}"#),
        ])
        .await
        .expect("server");
        let client = client().expect("client");
        let latest = release(&client, &server.url, "o/n", None)
            .await
            .expect("latest");
        assert_eq!(latest.tag_name, "v0.7.0");
        assert!(
            latest.assets[0]
                .browser_download_url
                .starts_with(&server.url)
        );
        let missing = Version::parse("0.1.0").expect("version");
        let err = release(&client, &server.url, "o/n", Some(&missing))
            .await
            .expect_err("no such release");
        assert_eq!(err.to_string(), "there is no release 0.1.0 of o/n");
        let paths: Vec<String> = server.requests().into_iter().map(|r| r.path).collect();
        assert_eq!(
            paths,
            [
                "/repos/o/n/releases/latest",
                "/repos/o/n/releases/tags/v0.1.0"
            ]
        );
    }
}
