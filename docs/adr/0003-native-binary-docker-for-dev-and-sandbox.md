# ADR 0003 — Ship a native static binary; use Docker for dev, tests and as an optional sandbox

- Status: accepted, amended 2026-12-28
- Date: 2026-12-08

## Context
The initial requirement was "dockerized from day 0 if it fits". The product is a terminal agent that edits the user's
files and speaks stdio to their editor, and it must install with no runtime dependencies. Docker Desktop on macOS and
Windows is a VM, needs a licence in larger companies, and has no Metal GPU (local models in Docker on a Mac are CPU-only).

## Decision
- The primary artifact is a single static binary per target: `{x86_64,aarch64}-unknown-linux-musl`,
  `{aarch64,x86_64}-apple-darwin`, `x86_64-pc-windows-msvc` (static CRT). TLS via `rustls`, no OpenSSL.
- Releases via `dist` (cargo-dist): shell + PowerShell installers, Homebrew, MSI; SHA-256 checksums, signatures,
  GitHub build attestations, macOS notarization, Windows Authenticode.
- Docker is used for:
  1. the dev/CI image (`Dockerfile`), so no local Rust toolchain is needed;
  2. `compose.yml` with Ollama for integration tests against a real local model;
  3. (Phase 3+) an optional **container sandbox backend** and a "fully contained" mode
     (`docker run -i --rm -v "$PWD":/work agent-smith acp`).

## Consequences
- Users never need Docker. Contributors may use it or a local toolchain.
- Signing and notarization need accounts and secrets the project owner must provide before the first release.

## Amendments
- 2026-12-28: Releases have the shell and PowerShell installers, checksums, a minisign signature and GitHub build
  attestations. Homebrew, MSI, macOS notarization and Windows Authenticode are still open: they need the
  maintainer's accounts.
