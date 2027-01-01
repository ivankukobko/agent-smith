# Working on agent-smith

agent-smith (`smith`) is an AI coding agent in Rust: a headless core with a terminal UI and an ACP server for
editors. Its selling point is safety, so most changes touch something security-relevant. Read
[docs/THREAT_MODEL.md](docs/THREAT_MODEL.md) before changing the policy, the sandbox, tools, config loading or
anything that runs programs; [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) and [docs/adr/](docs/adr/) say why
things are the way they are.

## Layout

- `smith-core`: agent loop, sessions, limits, prompts. `smith-tools`: built-in tools (files via `cap-std`,
  `shell`, `web_fetch`), redaction, audit log, checkpoints. `smith-policy`: allow/ask/deny for every tool call,
  the shell command-line parser. `smith-sandbox`: Landlock + seccomp (Linux), Seatbelt (macOS), container mode.
- `smith-config`: layered TOML config, trust store, secrets. `smith-providers`: model APIs. `smith-oauth`:
  browser sign-in, the ChatGPT plan's tokens. `smith-mcp`: MCP client. `smith-acp`: editor protocol.
  `smith-tui`: terminal UI. `smith-cli`: the `smith` binary and its subcommands. `smith-testkit`: fake model server
  for tests. `smith-util`: shared helpers (hashing, reading files without following links, private atomic writes).

## Rules that keep it safe

- **One choke point.** Every tool call goes through `Session::execute` → `Policy::authorize` → the sandbox. Don't
  add a path that runs a tool, a command or a hook around it. The one exception is a provider's `api_key_command`
  (`crates/smith-providers/src/key_command.rs`): it runs outside the sandbox because it needs the user's sign-ins, so
  only the user's config may set it, never a project's, and nothing from the model may reach it.
- **Untrusted input everywhere.** Model output, tool results, files in the workspace, `.agent-smith/` in a cloned
  repo, MCP servers and their descriptions are all attacker-controlled. A project's config may only narrow
  permissions until it is trusted (ADR 0005); a new config key needs a rule in `apply_untrusted` in
  `crates/smith-config/src/load.rs`.
- **Nothing outside the sandbox follows the workspace.** Code that runs in the `smith` process itself (not in a
  sandboxed command) must not trust paths in the workspace: use the `cap-std` `Workspace`, `O_NOFOLLOW` /
  `create_new`, and check `symlink_metadata`. `smith_util::nofollow` reads files that way. A command can leave a background process running that swaps a file
  for a symlink at any moment.
- **git run by smith goes through `crates/smith-cli/src/hardgit.rs`**, which turns off hooks, filters, signing,
  editors and credential helpers. Diffs also need `--no-textconv --no-ext-diff`.
- **Fail closed.** When something can't be checked (an opaque command line, a missing verifier, an unknown
  filter), ask or refuse rather than allow.
- Command-line parsing is not a security boundary, the sandbox is. Parser fixes still matter, because allow rules
  and Windows (no sandbox) rely on it.

## Code

- `unsafe` is denied; `unwrap` warns. In tests use `expect("what")`; elsewhere return errors.
- One binary: the sandbox helper re-executes `smith` itself. New dependencies must pass `cargo deny check`
  ([deny.toml](deny.toml)), which CI runs.
- Comments and doc comments say why, in plain sentences. User-facing messages say what happened and what to do,
  without jargon.
- In `smith acp`, stdout carries only protocol frames: log to stderr.
- Blocking work (files, git, keyring) belongs in `spawn_blocking`, not on a Tokio worker; when it borrows the
  session, use `smith_core::blocking`.

## Before you call it done

1. `cargo fmt --all`
2. `cargo clippy --workspace --all-targets` with no warnings (CI uses `RUSTFLAGS=-D warnings`).
3. `SMITH_REQUIRE_SANDBOX=1 cargo test --workspace`. With the variable set, sandbox tests fail instead of
   skipping when no sandbox is available.
4. On Linux too, when the change touches the sandbox, `smith-cli`, git or anything `#[cfg(target_os = "linux")]`
   (it doesn't compile on macOS):
   `docker compose --profile dev run --rm -e SMITH_REQUIRE_SANDBOX=1 dev sh -c 'cargo clippy --workspace --all-targets && cargo test --workspace'`
5. A config change: regenerate the schema with `cargo run -q -p smith-cli -- config schema > config.schema.json`
   (CI checks it), and update `config.example.toml`.
6. A change in behaviour: update the user docs in [docs/](docs/) (the README lists which page covers what; keep
   the README itself to the intro, install, basic usage and that list), and
   [docs/THREAT_MODEL.md](docs/THREAT_MODEL.md) when it changes what is protected or a known risk.

Every fix gets a regression test, and the test must fail without the fix: check that it does. Sandbox escapes
go in `crates/smith-cli/tests/sandbox.rs` (the real `smith sandbox run` against a fake home with secrets);
whole sessions over ACP with a fake model in `crates/smith-cli/tests/acp.rs` (`smith_testkit::FakeServer`).
Assert on lines rather than substrings when a command echoes its own source.

## Running smith

- Try changes with `target/debug/smith`. Don't `cargo install` it: the user runs the release build from
  `~/.local/bin/smith`, and a `~/.cargo/bin/smith` would shadow it.
- `smith doctor --offline` checks the setup without contacting providers.
- Inside smith's own sandbox there is no network and no Docker socket, and `~/.config/gh` can't be read: the
  Linux check above, `gh` and `git push` need to run outside the sandbox (the user is asked). Don't `git init`
  in a command; use the `git_init` tool.

## Git

- Commit subjects are short and say what changed, sentence case, no full stop, often with an area prefix
  (`ACP: …`, `smith update: …`). The body says why and what was tested, wrapped at about 72 columns.
- Don't push, tag or release unless asked. Releases follow [docs/RELEASING.md](docs/RELEASING.md);
  `.github/workflows/release.yml` is generated by `dist generate`, so don't edit it by hand.
- Leave unrelated untracked files (reports, notes) out of commits.
