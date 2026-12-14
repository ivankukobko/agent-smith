# Installing and updating

[← README](../README.md)

- [Install a release](#install-a-release)
- [Check a download](#check-a-download)
- [Update](#update)
- [Check your setup](#check-your-setup)
- [Build from source](#build-from-source)
- [Run in Docker](#run-in-docker)

## Install a release

A single binary with no runtime dependencies, installed into `~/.local/bin` (or `$XDG_BIN_HOME`).

macOS and Linux:

```bash
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/ivankukobko/agent-smith/releases/latest/download/smith-cli-installer.sh | sh
```

Windows (PowerShell):

```powershell
powershell -ExecutionPolicy Bypass -c "irm https://github.com/ivankukobko/agent-smith/releases/latest/download/smith-cli-installer.ps1 | iex"
```

Builds: macOS (Apple silicon and Intel), Linux (x86_64 and ARM64, static musl) and Windows (x86_64).

To install by hand, unpack an archive from the
[releases page](https://github.com/ivankukobko/agent-smith/releases) and put `smith` on your `PATH`.

The macOS binaries aren't notarized yet. The installer's download isn't quarantined, but one downloaded in a
browser is, and needs `xattr -d com.apple.quarantine smith` before macOS will run it.

## Check a download

Each release lists SHA-256 checksums in `sha256.sum`, signed with the project's
[minisign](https://jedisct1.github.io/minisign/) key (`sha256.sum.minisig`; the public key is in
[release-keys.pub](../crates/smith-cli/release-keys.pub)). GitHub also attests how each archive was built.

Check one with minisign:

```bash
minisign -Vm sha256.sum -P <key>
```

```bash
sha256sum -c --ignore-missing sha256.sum
```

Or with the GitHub CLI:

```bash
gh attestation verify smith-cli-<target>.tar.xz --repo ivankukobko/agent-smith
```

## Update

```bash
smith update            # install the latest release
smith update --check    # only look
smith update --version 0.5.0
```

`smith update` replaces the binary the installer put in place. It installs nothing unless:

- the release's `sha256.sum` carries a valid signature by the release key built into smith, made for that
  release, and
- the download matches it.

The signature shows the release was published by whoever holds the project's release key (kept as a secret
that only the release workflow, run for a version tag, can use), not just by anyone who could change the
release's files. No other tools are needed.

When the [GitHub CLI](https://cli.github.com) (`gh`) is installed and signed in to github.com, `smith update`
also checks the archive's GitHub build attestation, which shows the repository's release workflow built it. A
failed attestation installs nothing either (`--skip-attestation` leaves it out). An account on GitHub
Enterprise doesn't count: with gh signed in only there, `smith update` checks the signature alone, and
`gh auth login --hostname github.com` adds the attestation.

**Older releases.** Releases made before signing began have no signature. `smith update --skip-signature`
installs one with the attestation checked by `gh` instead, and refuses if `gh` can't check it. Adding
`--skip-attestation` too installs with only the checksum checked, which shows nothing about who made the
release.

`smith update` talks to github.com the way the installer does, not to GitHub's API, so the API's limit of 60
requests an hour (shared by everyone on the same network address) doesn't stop it.

A `smith` you built or installed some other way is left alone. Running sessions and editors keep the old version
until they start `smith` again.

## Check your setup

```bash
smith doctor            # contacts each provider
smith doctor --offline  # doesn't
```

It checks the config, the model and each provider's key, the sandbox, MCP server commands and the workspace,
and says what to do about each problem.

## Build from source

With Rust 1.89 or newer:

```bash
cargo install --locked --git https://github.com/ivankukobko/agent-smith smith-cli
```

## Run in Docker

With nothing else installed:

```bash
scripts/install-dev.sh
```

This:

- builds the `agent-smith` image;
- writes `~/.config/agent-smith-docker/config.toml` (default model: the first model Ollama lists, or
  `--model provider/name`; an existing file is kept);
- links `~/.local/bin/smith` to [scripts/smith-docker](../scripts/smith-docker).

Re-run it after `git pull` to rebuild the image.

What the wrapper does:

- mounts the current git repository (or the current directory, outside a repository) at the same path inside
  the container, and starts in the current directory;
- runs as your user and drops all container capabilities;
- keeps checkpoints for `smith undo` in `~/.local/state/agent-smith-docker`;
- reaches Ollama on the host as `host.docker.internal`;
- passes through `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `OPENROUTER_API_KEY`, `GEMINI_API_KEY`,
  `AGENT_SMITH_MODEL` and `AGENT_SMITH_APPROVAL` when set.

On macOS the config it writes sets `sandbox.mode = "container"`, because Docker Desktop's file sharing and the
Linux sandbox don't work together. See [container mode](safety.md#when-smith-itself-runs-in-a-container).

Build overrides are in [development.md](development.md#the-docker-wrapper).
