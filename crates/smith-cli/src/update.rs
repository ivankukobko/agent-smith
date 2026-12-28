//! `smith update`: replaces this `smith` with a newer release, when the release installer put it where it is.
//!
//! The release comes from github.com: the latest is where `<repo>/releases/latest` redirects to, and its files are
//! at `<repo>/releases/download/<tag>/<file>`, as the installer fetches them. GitHub's API isn't used: without
//! signing in it allows 60 requests an hour, shared by everyone on the same network address, and nothing it says
//! is trusted anyway. The release's `sha256.sum` must carry a
//! minisign signature by a key compiled into smith (`release-keys.pub`), made by the release workflow with a
//! secret key only tag builds can use, and naming this release. Then the archive for this platform is downloaded
//! next to the binary and must match its line in the signed `sha256.sum`. When the GitHub CLI is installed and
//! signed in to github.com, the archive's GitHub build attestation (signed by the repository's `release.yml`
//! workflow) is checked as well. Then it is unpacked, the new binary is asked its version, and it is renamed
//! over this one.
//!
//! The signature shows that whoever holds the release key published this `sha256.sum`, and so these archives;
//! the attestation, when gh can check it, independently shows GitHub's release workflow built them. Without a
//! valid signature nothing is installed unless `--skip-signature` says so, and then the attestation is required.
//!
//! A `smith` the installer didn't put there (a `cargo` build, a package manager) is left alone: the installer's
//! receipt (`~/.config/smith-cli/smith-cli-receipt.json`) must name this binary's directory.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use semver::Version;
use serde::Deserialize;

/// Where releases are published.
const GITHUB: &str = "https://github.com";
/// The host gh checks attestations on, named on every call: without it gh uses its default host, which on a
/// machine signed in only to GitHub Enterprise is that server, where the release and its attestation aren't.
const GH_HOSTNAME: &str = "github.com";
/// The minisign public keys a release's `sha256.sum` may be signed with, one per line. While the file holds only
/// comments (the placeholder before the maintainer adds a key), every release is refused without
/// `--skip-signature`.
const RELEASE_KEYS: &str = include_str!("../release-keys.pub");
/// The signed list of every archive's SHA-256, and its signature.
const SUMS: &str = "sha256.sum";
const SUMS_SIG: &str = "sha256.sum.minisig";
/// Largest archive downloaded.
const MAX_ARCHIVE: usize = 256 << 20;
/// Largest release description or checksum file read.
const MAX_SMALL: usize = 8 << 20;
/// Largest binary unpacked.
#[cfg(not(windows))]
const MAX_BINARY: u64 = 512 << 20;
/// What a release archive may hold besides the binary (README, license, tar headers).
#[cfg(not(windows))]
const MAX_BESIDES: u64 = 16 << 20;

/// What `smith update` was asked.
#[derive(Debug, Default)]
pub(crate) struct Args {
    /// Only say whether there is a newer release.
    pub check: bool,
    /// This version rather than the latest.
    pub version: Option<String>,
    /// Install without checking the release's signature; the build attestation is then required.
    pub skip_signature: bool,
    /// Don't check the GitHub build attestation, even when `gh` could.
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

/// A release on github.com: its version, and where its files are.
#[derive(Debug, PartialEq)]
struct Release {
    version: Version,
    /// `…/releases/download/v<version>`, with no slash at the end.
    downloads: String,
}

impl Release {
    fn new(github: &str, repo: &str, version: Version) -> Self {
        let downloads = format!("{github}/{repo}/releases/download/v{version}");
        Self { version, downloads }
    }

    /// The URL of the release's file `name`.
    fn url(&self, name: &str) -> String {
        format!("{}/{name}", self.downloads)
    }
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

/// The client for downloads, which follows redirects: github.com sends release files from another host.
fn client() -> Result<reqwest::Client> {
    client_with(reqwest::redirect::Policy::default())
}

/// The client for finding a release, which reads the redirect itself rather than following it.
fn lookup_client() -> Result<reqwest::Client> {
    client_with(reqwest::redirect::Policy::none())
}

fn client_with(redirects: reqwest::redirect::Policy) -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .user_agent(concat!("smith/", env!("CARGO_PKG_VERSION")))
        .redirect(redirects)
        .connect_timeout(Duration::from_secs(30))
        .timeout(Duration::from_secs(600))
        .build()?)
}

/// Reads at most `cap` bytes of `url`'s body; `None` when there is nothing there (HTTP 404).
async fn fetch(client: &reqwest::Client, url: &str, cap: usize) -> Result<Option<Vec<u8>>> {
    let mut response = client
        .get(url)
        .header("accept", "application/octet-stream")
        .send()
        .await
        .with_context(|| format!("cannot reach {url}"))?;
    let status = response.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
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
    Ok(Some(body))
}

/// The release `version` names, or the latest one. `client` must not follow redirects (`lookup_client`).
async fn release(
    client: &reqwest::Client,
    github: &str,
    repo: &str,
    version: Option<&Version>,
) -> Result<Release> {
    let tags = format!("{github}/{repo}/releases/tag/");
    if let Some(v) = version {
        let url = format!("{tags}v{v}");
        let status = client
            .head(&url)
            .send()
            .await
            .with_context(|| format!("cannot reach {url}"))?
            .status();
        return match status {
            s if s.is_success() => Ok(Release::new(github, repo, v.clone())),
            reqwest::StatusCode::NOT_FOUND => bail!("there is no release {v} of {repo}"),
            s => bail!("{url}: HTTP {s}"),
        };
    }
    // `releases/latest` redirects to the latest release's page, `releases/tag/<tag>`.
    let url = format!("{github}/{repo}/releases/latest");
    let response = client
        .head(&url)
        .send()
        .await
        .with_context(|| format!("cannot reach {url}"))?;
    let status = response.status();
    if !status.is_redirection() {
        bail!("{url}: HTTP {status}, not the redirect to the latest release");
    }
    let location = response
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|l| l.to_str().ok())
        .and_then(|l| response.url().join(l).ok())
        .ok_or_else(|| anyhow!("{url} redirects nowhere"))?;
    let tag = location
        .as_str()
        .strip_prefix(&tags)
        .filter(|t| !t.contains(['/', '?', '#']))
        .ok_or_else(|| {
            anyhow!("{repo} has no latest release: {url} leads to {location}, not a release")
        })?;
    let latest = tag
        .strip_prefix('v')
        .and_then(|v| Version::parse(v).ok())
        .ok_or_else(|| anyhow!("the latest release's tag {tag} isn't a version"))?;
    Ok(Release::new(github, repo, latest))
}

/// The keys in a `release-keys.pub` text: one base64 minisign public key per line; blank lines, `#` comments and
/// `untrusted comment:` lines (as in a `minisign.pub`) are skipped.
fn parse_keys(text: &str) -> Result<Vec<minisign_verify::PublicKey>> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with("untrusted comment:"))
        .map(|l| {
            minisign_verify::PublicKey::from_base64(l)
                .map_err(|e| anyhow!("{l:?} in release-keys.pub isn't a minisign public key: {e}"))
        })
        .collect()
}

/// The release-signing keys compiled into this smith.
pub(crate) fn release_keys() -> Result<Vec<minisign_verify::PublicKey>> {
    parse_keys(RELEASE_KEYS)
}

/// What the release workflow puts in the signature's trusted comment (which the signature covers), so a
/// `sha256.sum` signed for one release can't be passed off as another's.
fn trusted_comment(version: &Version) -> String {
    format!("smith v{version} {SUMS}")
}

/// Checks that `sig` is a minisign signature of `sums` by one of `keys`, made for release `version`. Fails
/// closed: no keys, an unreadable signature, an unknown key or a signature that doesn't verify all refuse.
fn verify_sums(
    sums: &[u8],
    sig: &[u8],
    keys: &[minisign_verify::PublicKey],
    version: &Version,
) -> Result<()> {
    use minisign_verify::Error;
    if keys.is_empty() {
        bail!(
            "this smith has no key to check release signatures with (it was built before releases were signed)"
        );
    }
    let sig = std::str::from_utf8(sig)
        .ok()
        .and_then(|s| minisign_verify::Signature::decode(s).ok())
        .ok_or_else(|| anyhow!("{SUMS_SIG} of release {version} isn't a minisign signature"))?;
    // A signature names its key by ID; a key with another ID (or algorithm) says so without checking anything.
    // Legacy (not pre-hashed) signatures are refused: the release workflow's minisign doesn't make them.
    let mut result = Err(Error::UnexpectedKeyId);
    for key in keys {
        result = key.verify(sums, &sig, false);
        if !matches!(
            result,
            Err(Error::UnexpectedKeyId | Error::UnexpectedAlgorithm)
        ) {
            break;
        }
    }
    match result {
        Ok(()) => {}
        Err(Error::UnexpectedKeyId | Error::UnexpectedAlgorithm) => bail!(
            "release {version}'s {SUMS} isn't signed by a key this smith trusts. If the project has since \
             changed its release key, install the release with the installer again (see the README)"
        ),
        Err(_) => bail!(
            "the signature on release {version}'s {SUMS} doesn't verify: the file or its signature was changed \
             after it was signed"
        ),
    }
    let expected = trusted_comment(version);
    if sig.trusted_comment() != expected {
        bail!(
            "release {version}'s {SUMS} was signed as {:?}, not {expected:?}",
            sig.trusted_comment()
        );
    }
    Ok(())
}

/// The SHA-256 `sums` (`<hex> [*]<name>` per line, as in `sha256.sum`) lists for `name`.
fn listed_sum(sums: &[u8], name: &str) -> Result<String> {
    let text = std::str::from_utf8(sums).map_err(|_| anyhow!("{SUMS} isn't text"))?;
    let mut found: Option<String> = None;
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let (Some(hex), Some(file), None) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        if file.strip_prefix('*').unwrap_or(file) != name {
            continue;
        }
        let hex = hex.to_ascii_lowercase();
        if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            bail!("{SUMS} has a malformed line for {name}");
        }
        if found.as_ref().is_some_and(|f| *f != hex) {
            bail!("{SUMS} lists {name} twice, with different checksums");
        }
        found = Some(hex);
    }
    found.ok_or_else(|| anyhow!("{SUMS} has no checksum for {name}"))
}

/// Checks `bytes`, the file `name`, against its line in `sums`.
fn check_sum(bytes: &[u8], sums: &[u8], name: &str) -> Result<()> {
    let expected = listed_sum(sums, name)?;
    let actual = smith_util::sha256_hex(bytes);
    if expected != actual {
        bail!("the download doesn't match its checksum (expected {expected}, got {actual})");
    }
    Ok(())
}

/// Why the GitHub CLI can't check an attestation here (it isn't installed, won't run, or isn't signed in to
/// github.com), or `None` when it can. `signed_in`: also check that an account is signed in, which contacts
/// GitHub.
pub(crate) fn gh_unready(signed_in: bool) -> Option<String> {
    gh_unready_with("gh", signed_in)
}

/// [`gh_unready`] with `gh` at `program`. `gh auth status --hostname github.com` exits non-zero when no account
/// is signed in there (it also takes `GH_TOKEN`); an account on another host, such as GitHub Enterprise, can't
/// check a github.com attestation.
fn gh_unready_with(program: &str, signed_in: bool) -> Option<String> {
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
            return Some("the GitHub CLI (gh) isn't installed".into());
        }
        Err(e) => return Some(format!("the GitHub CLI (gh) won't run: {e}")),
        Ok(_) if !signed_in => return None,
        Ok(_) => {}
    }
    match run(&["auth", "status", "--hostname", GH_HOSTNAME]) {
        Ok(status) if status.success() => None,
        _ => Some(format!(
            "the GitHub CLI (gh) isn't signed in to {GH_HOSTNAME} (`gh auth login --hostname {GH_HOSTNAME}`)"
        )),
    }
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
        "--hostname".into(),
        GH_HOSTNAME.into(),
    ]
}

/// Checks the archive's GitHub build attestation with `gh` at `program`. Only called when gh is ready, so any
/// failure refuses the release: an attestation that doesn't verify is a reason not to install, whatever the
/// signature says.
fn attest_with(program: &str, archive: &Path, repo: &str) -> Result<()> {
    let out = Command::new(program)
        .args(attest_args(archive, repo))
        .stdin(Stdio::null())
        .output()
        .map_err(|e| anyhow!("cannot run gh to check the build attestation: {e}"))?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr);
        bail!(
            "gh couldn't verify the archive's build attestation, so nothing was installed:\n{}\n\
             (smith update --skip-attestation leaves that check out)",
            why.trim()
        );
    }
    Ok(())
}

/// Downloads the release's `sha256.sum` and, unless `skip_signature`, its signature, which must verify with
/// one of `keys`; returns the checksums. The signature comes first, so an unsigned release is refused before
/// anything else is downloaded.
async fn signed_sums(
    client: &reqwest::Client,
    release: &Release,
    keys: &[minisign_verify::PublicKey],
    skip_signature: bool,
) -> Result<Vec<u8>> {
    let version = &release.version;
    let sig = if skip_signature {
        None
    } else {
        let sig = fetch(client, &release.url(SUMS_SIG), MAX_SMALL)
            .await?
            .ok_or_else(|| {
                anyhow!(
                    "release {version} has no signature ({SUMS_SIG}), so nothing was installed. Releases made \
                     before signing began have none: smith update --skip-signature installs one with its GitHub \
                     build attestation checked by gh instead"
                )
            })?;
        Some(sig)
    };
    let sums = fetch(client, &release.url(SUMS), MAX_SMALL)
        .await?
        .ok_or_else(|| anyhow!("release {version} has no {SUMS}"))?;
    if let Some(sig) = &sig {
        verify_sums(&sums, sig, keys, version).context("nothing was installed")?;
    }
    Ok(sums)
}

/// Unpacks the binary from a release archive into `dir`; returns its path.
#[cfg(not(windows))]
fn unpack(archive: &[u8], dir: &Path) -> Result<PathBuf> {
    unpack_within(archive, dir, MAX_BINARY)
}

/// Collects at most `left` more bytes; one more is an error, so a small archive can't unpack to fill the memory.
#[cfg(not(windows))]
struct Capped {
    bytes: Vec<u8>,
    left: u64,
}

#[cfg(not(windows))]
impl std::io::Write for Capped {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.left = self
            .left
            .checked_sub(buf.len() as u64)
            .ok_or_else(|| std::io::Error::other("it unpacks to more than a release holds"))?;
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// [`unpack`] for a binary of at most `max` bytes.
#[cfg(not(windows))]
fn unpack_within(archive: &[u8], dir: &Path, max: u64) -> Result<PathBuf> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut unpacked = Capped {
        bytes: Vec::new(),
        left: max.saturating_add(MAX_BESIDES),
    };
    lzma_rs::xz_decompress(&mut std::io::BufReader::new(archive), &mut unpacked)
        .map_err(|e| anyhow!("can't unpack the archive: {e:?}"))?;
    let mut tar = tar::Archive::new(&unpacked.bytes[..]);
    for entry in tar.entries()? {
        let mut entry = entry?;
        let is_smith = entry.header().entry_type().is_file()
            && entry.path()?.file_name() == Some(exe_name().as_ref());
        if !is_smith {
            continue;
        }
        if entry.size() > max {
            bail!(
                "the archive's {} is larger than {} MiB",
                exe_name(),
                max >> 20
            );
        }
        let out = dir.join(format!("{}.new", exe_name()));
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o755)
            .open(&out)?;
        std::io::copy(&mut entry, &mut file)?;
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
    let mut command = Command::new(binary);
    command.arg("--version").stdin(Stdio::null());
    let out = retry_while_busy(|| command.output(), Duration::from_millis(10))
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

/// Runs `run` again while it fails with "Text file busy", for up to about half a second (with `pause` of 10 ms).
///
/// Linux refuses to run a program while any process has it open for writing. Just after smith writes the new
/// binary, a process that another thread starts at that moment can still hold a copy of the file it wrote,
/// until that process runs its own program. That lasts milliseconds, so waiting is enough.
fn retry_while_busy<T>(
    mut run: impl FnMut() -> std::io::Result<T>,
    pause: Duration,
) -> std::io::Result<T> {
    const ATTEMPTS: u32 = 10;
    let mut attempt = 1;
    loop {
        match run() {
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy && attempt < ATTEMPTS => {
                std::thread::sleep(pause * attempt);
                attempt += 1;
            }
            result => return result,
        }
    }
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

/// Everything after the download: checks the archive against `sums` (already verified, unless
/// `--skip-signature`), unpacks it in `work` and puts the binary in place of `exe`. `attest` checks the archive
/// (written to `work` as `name`) before anything is unpacked.
fn install(
    exe: &Path,
    work: &Path,
    name: &str,
    archive: &[u8],
    sums: &[u8],
    version: &Version,
    attest: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    check_sum(archive, sums, name)?;
    let saved = work.join(name);
    std::fs::write(&saved, archive)?;
    attest(&saved)?;
    let new = unpack(archive, work)?;
    check_version(&new, version)?;
    replace(exe, &new)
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
    let release = runtime.block_on(release(&lookup_client()?, GITHUB, &repo, wanted.as_ref()))?;
    let version = release.version.clone();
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
        if release_keys().is_ok_and(|k| k.is_empty()) {
            writeln!(
                out,
                "note: this smith can't check release signatures (it has no release key), so smith update \
                 refuses to install without --skip-signature; reinstalling with the installer fixes that"
            )?;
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
    // Everything that would refuse the release regardless of what it holds is said before downloading it.
    let keys = release_keys()?;
    if !args.skip_signature && keys.is_empty() {
        bail!(
            "this smith has no key to check release signatures with, so nothing was downloaded. Install the \
             release with the installer (see the README), or run smith update --skip-signature to rely on its \
             GitHub build attestation, checked by gh, instead"
        );
    }
    // The attestation is an extra check when gh can make it, and the only one left with --skip-signature.
    let gh_unready = if args.skip_attestation {
        None
    } else {
        gh_unready(true)
    };
    if args.skip_signature
        && !args.skip_attestation
        && let Some(why) = &gh_unready
    {
        bail!(
            "with --skip-signature, smith update checks the release's GitHub build attestation instead, but \
             {why}. Nothing was downloaded. Install gh (https://cli.github.com) and sign in, or add \
             --skip-attestation to install with only the checksum checked, which shows nothing about who made \
             the release"
        );
    }
    let attest = !args.skip_attestation && gh_unready.is_none();
    let (triple, ext) =
        target().ok_or_else(|| anyhow!("there are no release builds for this platform"))?;
    let name = format!("smith-cli-{triple}.{ext}");
    let dir = exe
        .parent()
        .ok_or_else(|| anyhow!("{} has no directory", exe.display()))?;
    let client = client()?;
    let sums = runtime.block_on(signed_sums(&client, &release, &keys, args.skip_signature))?;
    let work = tempfile::Builder::new()
        .prefix(".smith-update-")
        .tempdir_in(dir)
        .with_context(|| format!("cannot write in {}", dir.display()))?;
    writeln!(std::io::stderr(), "downloading smith {version} ({name})…")?;
    let archive = runtime
        .block_on(fetch(&client, &release.url(&name), MAX_ARCHIVE))?
        .ok_or_else(|| anyhow!("release {version} has no {name}"))?;
    install(
        &exe,
        work.path(),
        &name,
        &archive,
        &sums,
        &version,
        |file| {
            if attest {
                attest_with("gh", file, &repo)
            } else {
                Ok(())
            }
        },
    )?;
    if let Some(path) = &receipt_file {
        update_receipt(path, &version);
    }
    let checked = match (args.skip_signature, attest) {
        (false, true) => {
            "its signature, checksum and GitHub build attestation check out".to_owned()
        }
        (false, false) => format!(
            "its signature and checksum check out (the GitHub build attestation wasn't checked: {})",
            gh_unready.as_deref().unwrap_or("--skip-attestation")
        ),
        (true, true) => {
            "its checksum and GitHub build attestation check out; its signature wasn't checked \
                         (--skip-signature)"
                .to_owned()
        }
        (true, false) => {
            "only its checksum was checked (--skip-signature --skip-attestation), which shows \
                          nothing about who made it"
                .to_owned()
        }
    };
    writeln!(
        out,
        "updated smith {current} → {version} in {}; {checked}.\n\
         Running smith sessions (and editors using smith acp) keep the old version until they start it again.",
        dir.display()
    )?;
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test fixtures made with minisign (see tests/data/minisign/README.md).
    macro_rules! fixture {
        ($name:literal) => {
            include_bytes!(concat!("../tests/data/minisign/", $name)).as_slice()
        };
    }
    const SIGNED_SUMS: &[u8] = fixture!("sha256.sum");

    fn test_keys() -> Vec<minisign_verify::PublicKey> {
        let text = std::str::from_utf8(fixture!("test-key.pub")).expect("utf-8");
        parse_keys(text).expect("test key")
    }

    fn v(version: &str) -> Version {
        Version::parse(version).expect("version")
    }

    #[test]
    fn the_built_in_release_keys_parse() {
        release_keys().expect("release-keys.pub");
        // A minisign.pub pasted whole (comment line included) works too, and junk doesn't.
        assert_eq!(test_keys().len(), 1);
        assert!(parse_keys("# comment\n\nnot a key\n").is_err());
    }

    #[test]
    fn a_valid_signature_for_this_release_verifies() {
        // A checkout that converts line endings changes the signed bytes; .gitattributes keeps them as they are.
        assert!(
            !SIGNED_SUMS.contains(&b'\r'),
            "the minisign fixtures were checked out with CRLF line endings (see .gitattributes)"
        );
        verify_sums(
            SIGNED_SUMS,
            fixture!("sha256.sum.minisig"),
            &test_keys(),
            &v("9.9.9"),
        )
        .expect("valid");
    }

    #[test]
    fn a_tampered_sha256_sum_is_refused() {
        let tampered = String::from_utf8(SIGNED_SUMS.to_vec())
            .expect("utf-8")
            .replacen("0123", "4567", 1);
        let err = verify_sums(
            tampered.as_bytes(),
            fixture!("sha256.sum.minisig"),
            &test_keys(),
            &v("9.9.9"),
        )
        .expect_err("tampered");
        assert!(err.to_string().contains("doesn't verify"), "{err}");
    }

    #[test]
    fn a_signature_by_another_key_is_refused() {
        let err = verify_sums(
            SIGNED_SUMS,
            fixture!("other-key.minisig"),
            &test_keys(),
            &v("9.9.9"),
        )
        .expect_err("other key");
        assert!(err.to_string().contains("key this smith trusts"), "{err}");
    }

    #[test]
    fn a_signature_for_another_release_is_refused() {
        let err = verify_sums(
            SIGNED_SUMS,
            fixture!("other-version.minisig"),
            &test_keys(),
            &v("9.9.9"),
        )
        .expect_err("other version");
        assert!(err.to_string().contains("smith v9.9.8"), "{err}");
        // The same signature is fine for the release it names.
        verify_sums(
            SIGNED_SUMS,
            fixture!("other-version.minisig"),
            &test_keys(),
            &v("9.9.8"),
        )
        .expect("its own release");
    }

    #[test]
    fn a_missing_or_unreadable_signature_or_key_is_refused() {
        let keys = test_keys();
        for sig in [&b""[..], b"untrusted comment: x\nnot base64\n", b"\xff\xfe"] {
            let err = verify_sums(SIGNED_SUMS, sig, &keys, &v("9.9.9")).expect_err("unreadable");
            assert!(
                err.to_string().contains("isn't a minisign signature"),
                "{err}"
            );
        }
        // No key at all (the placeholder release-keys.pub): nothing verifies.
        let err = verify_sums(
            SIGNED_SUMS,
            fixture!("sha256.sum.minisig"),
            &[],
            &v("9.9.9"),
        )
        .expect_err("no keys");
        assert!(err.to_string().contains("no key"), "{err}");
    }

    #[test]
    fn checksums_must_match_the_archives_line() {
        let sums = format!(
            "{} *a.tar.xz\n{}  b.zip\n",
            smith_util::sha256_hex(b"archive"),
            smith_util::sha256_hex(b"other")
        );
        check_sum(b"archive", sums.as_bytes(), "a.tar.xz").expect("matches");
        check_sum(b"other", sums.as_bytes(), "b.zip").expect("matches without *");
        let err = check_sum(b"tampered", sums.as_bytes(), "a.tar.xz").expect_err("differs");
        assert!(err.to_string().contains("doesn't match"), "{err}");
        // Another archive's checksum doesn't do.
        assert!(check_sum(b"other", sums.as_bytes(), "a.tar.xz").is_err());
        let err = check_sum(b"archive", sums.as_bytes(), "c.tar.xz").expect_err("not listed");
        assert!(
            err.to_string().contains("no checksum for c.tar.xz"),
            "{err}"
        );
        assert!(check_sum(b"archive", b"", "a.tar.xz").is_err());
        let twice = format!("{sums}{} *a.tar.xz\n", smith_util::sha256_hex(b"evil"));
        let err = check_sum(b"archive", twice.as_bytes(), "a.tar.xz").expect_err("twice");
        assert!(err.to_string().contains("twice"), "{err}");
        assert!(check_sum(b"archive", b"abc *a.tar.xz\n", "a.tar.xz").is_err());
    }

    #[test]
    fn attestation_is_pinned_to_the_release_workflow() {
        let args = attest_args(Path::new("a.tar.xz"), "o/n");
        let pos = args
            .iter()
            .position(|a| a == "--signer-workflow")
            .expect("--signer-workflow");
        assert_eq!(args[pos + 1], "o/n/.github/workflows/release.yml");
        // gh vanishing between the readiness check and the attestation refuses the release.
        let err = attest_with("smith-test-no-such-gh-binary", Path::new("a.tar.xz"), "o/n")
            .expect_err("no gh");
        assert!(err.to_string().contains("cannot run gh"), "{err}");
    }

    #[test]
    fn a_missing_or_signed_out_gh_is_named() {
        let missing = gh_unready_with("smith-test-no-such-gh-binary", false).expect("missing");
        assert!(missing.contains("isn't installed"), "{missing}");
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
                gh_unready_with(&gh, false),
                None,
                "installed is all --offline checks"
            );
            let signed_out = gh_unready_with(&gh, true).expect("signed out");
            assert!(
                signed_out.contains("gh auth login") && signed_out.contains("isn't signed in"),
                "{signed_out}"
            );
            std::fs::write(dir.path().join("gh"), "#!/bin/sh\nexit 0\n").expect("write");
            assert_eq!(gh_unready_with(&gh, true), None);
            // A failing attestation refuses the release.
            std::fs::write(
                dir.path().join("gh"),
                "#!/bin/sh\necho 'no attestation' >&2\nexit 1\n",
            )
            .expect("write");
            let err = attest_with(&gh, Path::new("a.tar.xz"), "o/n").expect_err("unattested");
            assert!(err.to_string().contains("no attestation"), "{err}");
        }
    }

    /// gh signed in only to GitHub Enterprise defaults to that server, which can't check a github.com release.
    #[cfg(unix)]
    #[test]
    fn gh_is_asked_about_github_com_not_its_default_host() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let gh = dir.path().join("gh");
        let write = |script: &str| {
            std::fs::write(&gh, script).expect("write");
            std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        };
        let program = gh.to_string_lossy().into_owned();
        // Signed in to an enterprise host only: plain `gh auth status` succeeds, github.com's doesn't.
        write("#!/bin/sh\ncase \" $* \" in *\" --hostname github.com \"*) exit 1;; esac\nexit 0\n");
        let why = gh_unready_with(&program, true).expect("not signed in to github.com");
        assert!(why.contains("isn't signed in to github.com"), "{why}");
        // The attestation is checked on github.com whatever gh's default host is.
        write(
            "#!/bin/sh\ncase \" $* \" in *\" --hostname github.com \"*) exit 0;; esac\n\
             echo 'An unsupported host was detected.' >&2\nexit 1\n",
        );
        attest_with(&program, Path::new("a.tar.xz"), "o/n").expect("checked on github.com");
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
    fn an_archive_that_unpacks_to_too_much_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let archive = release_archive("#!/bin/sh\n");
        let err = unpack_within(&archive, dir.path(), 5).expect_err("a bigger binary");
        assert!(err.to_string().contains("larger than"), "{err}");
        assert_eq!(
            std::fs::read_dir(dir.path()).expect("ls").count(),
            0,
            "nothing cut short is left"
        );
        // Zeros compress to nearly nothing.
        let bomb = release_archive(&"\0".repeat(MAX_BESIDES as usize + 4096));
        let err = unpack_within(&bomb, dir.path(), 5).expect_err("too much in all");
        assert!(err.to_string().contains("unpack"), "{err}");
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
        let sums = format!("{} *a.tar.xz\n", smith_util::sha256_hex(&archive));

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
        let liar_sums = format!("{} *a.tar.xz\n", smith_util::sha256_hex(&liar));
        let err = install(
            &exe,
            work.path(),
            "a.tar.xz",
            &liar,
            liar_sums.as_bytes(),
            &version,
            |_| Ok(()),
        )
        .expect_err("wrong version");
        assert!(err.to_string().contains("smith 1.0.0"), "{err:#}");
        assert_eq!(std::fs::read_to_string(&exe).expect("read"), "old");

        // Nor does an archive that doesn't match its line in sha256.sum.
        let work = tempfile::tempdir_in(dir.path()).expect("work");
        let err = install(
            &exe,
            work.path(),
            "a.tar.xz",
            &liar,
            sums.as_bytes(),
            &version,
            |_| Ok(()),
        )
        .expect_err("checksum");
        assert!(err.to_string().contains("doesn't match"), "{err:#}");
        assert_eq!(std::fs::read_to_string(&exe).expect("read"), "old");

        let work = tempfile::tempdir_in(dir.path()).expect("work");
        let mut attested = false;
        install(
            &exe,
            work.path(),
            "a.tar.xz",
            &archive,
            sums.as_bytes(),
            &version,
            |file| {
                assert!(file.is_file());
                attested = true;
                Ok(())
            },
        )
        .expect("install");
        assert!(attested);
        let out = Command::new(&exe).arg("--version").output().expect("run");
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "smith 9.9.9");
    }

    /// A process started by another thread can keep the new binary open for writing for a moment, which makes
    /// Linux refuse to run it ("Text file busy"). That made the test above fail now and then in CI.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_new_binary_still_open_for_writing_is_run_once_it_is_closed() {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let binary = dir.path().join("smith.new");
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o755)
            .open(&binary)
            .expect("create");
        file.write_all(b"#!/bin/sh\necho 'smith 9.9.9'\n")
            .expect("write");
        file.sync_all().expect("sync");
        let busy = Command::new(&binary)
            .output()
            .expect_err("Linux refuses to run a file open for writing");
        assert_eq!(busy.kind(), std::io::ErrorKind::ExecutableFileBusy);
        let closer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            drop(file);
        });
        let version = Version::parse("9.9.9").expect("version");
        let checked = check_version(&binary, &version);
        closer.join().expect("join");
        checked.expect("runs once the file is closed");
    }

    #[test]
    fn a_busy_program_is_retried_and_other_errors_are_not() {
        use std::io::{Error, ErrorKind};
        let pause = Duration::from_millis(1);

        let mut calls = 0;
        let ran = retry_while_busy(
            || {
                calls += 1;
                if calls < 3 {
                    Err(Error::from(ErrorKind::ExecutableFileBusy))
                } else {
                    Ok("ran")
                }
            },
            pause,
        );
        assert_eq!(ran.expect("third try"), "ran");
        assert_eq!(calls, 3);

        let mut calls = 0;
        let busy = retry_while_busy(
            || -> std::io::Result<()> {
                calls += 1;
                Err(Error::from(ErrorKind::ExecutableFileBusy))
            },
            pause,
        );
        assert_eq!(
            busy.expect_err("gives up").kind(),
            ErrorKind::ExecutableFileBusy
        );
        assert_eq!(calls, 10);

        let mut calls = 0;
        let missing = retry_while_busy(
            || -> std::io::Result<()> {
                calls += 1;
                Err(Error::from(ErrorKind::NotFound))
            },
            pause,
        );
        assert_eq!(
            missing.expect_err("not retried").kind(),
            ErrorKind::NotFound
        );
        assert_eq!(calls, 1);
    }

    #[tokio::test]
    async fn the_latest_release_is_where_github_redirects() {
        use smith_testkit::Reply;
        let server = smith_testkit::FakeServer::start(vec![
            // An absolute Location, as github.com sends it.
            Reply::status(302, "").header("location", "{{url}}/o/n/releases/tag/v0.7.0"),
            // A relative one works as well.
            Reply::status(302, "").header("location", "/o/n/releases/tag/v0.8.1"),
        ])
        .await
        .expect("server");
        let client = lookup_client().expect("client");
        let latest = release(&client, &server.url, "o/n", None)
            .await
            .expect("latest");
        assert_eq!(
            latest,
            Release {
                version: v("0.7.0"),
                downloads: format!("{}/o/n/releases/download/v0.7.0", server.url),
            }
        );
        assert_eq!(
            latest.url("sha256.sum"),
            format!("{}/o/n/releases/download/v0.7.0/sha256.sum", server.url)
        );
        let relative = release(&client, &server.url, "o/n", None)
            .await
            .expect("relative");
        assert_eq!(relative.version, v("0.8.1"));
        let requests = server.requests();
        assert!(requests.iter().all(|r| r.method == "HEAD"), "{requests:?}");
        assert!(requests.iter().all(|r| r.path == "/o/n/releases/latest"));
    }

    #[tokio::test]
    async fn a_redirect_anywhere_but_a_release_tag_is_refused() {
        use smith_testkit::Reply;
        let server = smith_testkit::FakeServer::start(vec![
            // What github.com does for a repository without releases.
            Reply::status(302, "").header("location", "{{url}}/o/n/releases"),
            // Another repository's release.
            Reply::status(302, "").header("location", "{{url}}/evil/n/releases/tag/v9.0.0"),
            // Another host.
            Reply::status(302, "")
                .header("location", "https://example.com/o/n/releases/tag/v9.0.0"),
            // A tag that isn't a version, or that has more path after it.
            Reply::status(302, "").header("location", "{{url}}/o/n/releases/tag/nightly"),
            Reply::status(302, "").header("location", "{{url}}/o/n/releases/tag/v1.0.0/x"),
            // No redirect at all.
            Reply::status(200, "<html>"),
            Reply::status(302, ""),
        ])
        .await
        .expect("server");
        let client = lookup_client().expect("client");
        let mut errors = Vec::new();
        for _ in 0..7 {
            let err = release(&client, &server.url, "o/n", None)
                .await
                .expect_err("not a release");
            errors.push(err.to_string());
        }
        assert!(
            errors[0].contains("o/n has no latest release"),
            "{}",
            errors[0]
        );
        assert!(errors[1].contains("not a release"), "{}", errors[1]);
        assert!(errors[2].contains("not a release"), "{}", errors[2]);
        assert!(
            errors[3].contains("tag nightly isn't a version"),
            "{}",
            errors[3]
        );
        assert!(errors[4].contains("not a release"), "{}", errors[4]);
        assert!(
            errors[5].contains("HTTP 200 OK, not the redirect"),
            "{}",
            errors[5]
        );
        assert!(errors[6].contains("redirects nowhere"), "{}", errors[6]);
    }

    #[tokio::test]
    async fn a_release_named_by_version_must_exist() {
        use smith_testkit::Reply;
        let server =
            smith_testkit::FakeServer::start(vec![Reply::status(200, ""), Reply::status(404, "")])
                .await
                .expect("server");
        let client = lookup_client().expect("client");
        let found = release(&client, &server.url, "o/n", Some(&v("0.5.0")))
            .await
            .expect("found");
        assert_eq!(found.version, v("0.5.0"));
        assert_eq!(
            found.url("a.zip"),
            format!("{}/o/n/releases/download/v0.5.0/a.zip", server.url)
        );
        let err = release(&client, &server.url, "o/n", Some(&v("0.1.0")))
            .await
            .expect_err("no such release");
        assert_eq!(err.to_string(), "there is no release 0.1.0 of o/n");
        let paths: Vec<String> = server.requests().into_iter().map(|r| r.path).collect();
        assert_eq!(
            paths,
            ["/o/n/releases/tag/v0.5.0", "/o/n/releases/tag/v0.1.0"]
        );
    }

    #[tokio::test]
    async fn a_release_is_checked_against_its_signature_without_gh() {
        use smith_testkit::Reply;
        let sig = std::str::from_utf8(fixture!("sha256.sum.minisig")).expect("utf-8");
        let sums = std::str::from_utf8(SIGNED_SUMS).expect("utf-8");
        let tampered = sums.replacen("0123", "4567", 1);
        let server = smith_testkit::FakeServer::start(vec![
            // Signed: the signature first, then the checksums.
            Reply::status(200, sig),
            Reply::status(200, sums),
            // Tampered with.
            Reply::status(200, sig),
            Reply::status(200, &tampered),
            // Unsigned: refused before the checksums are downloaded.
            Reply::status(404, ""),
            // Unsigned, with --skip-signature: only the checksums.
            Reply::status(200, sums),
            // Signed, but without checksums.
            Reply::status(200, sig),
            Reply::status(404, ""),
        ])
        .await
        .expect("server");
        let release = Release::new(&server.url, "o/n", v("9.9.9"));
        let client = client().expect("client");
        let got = signed_sums(&client, &release, &test_keys(), false)
            .await
            .expect("signed");
        assert_eq!(got, SIGNED_SUMS);
        let err = signed_sums(&client, &release, &test_keys(), false)
            .await
            .expect_err("tampered");
        assert!(
            format!("{err:#}").contains("nothing was installed"),
            "{err:#}"
        );
        let err = signed_sums(&client, &release, &test_keys(), false)
            .await
            .expect_err("unsigned");
        assert!(err.to_string().contains("has no signature"), "{err}");
        let got = signed_sums(&client, &release, &test_keys(), true)
            .await
            .expect("skipped");
        assert_eq!(got, SIGNED_SUMS);
        let err = signed_sums(&client, &release, &test_keys(), false)
            .await
            .expect_err("no checksums");
        assert_eq!(err.to_string(), "release 9.9.9 has no sha256.sum");
        let download = "/o/n/releases/download/v9.9.9";
        let paths: Vec<String> = server.requests().into_iter().map(|r| r.path).collect();
        let sig_path = format!("{download}/sha256.sum.minisig");
        let sums_path = format!("{download}/sha256.sum");
        let expected = [
            &sig_path, &sums_path, &sig_path, &sums_path, &sig_path, &sums_path, &sig_path,
            &sums_path,
        ]
        .map(String::clone);
        assert_eq!(paths, expected);
    }
}
