# ADR 0005 — Project config can only narrow permissions until the workspace is trusted

- Status: accepted, amended 2026-12-28
- Date: 2026-12-08

## Context
Per-project allow/deny rules are useful, especially on Windows where v1 relies on rules + approvals instead of a
sandbox. But `.agent-smith/config.toml` arrives with a cloned repository, so it is attacker-controlled input. A
malicious one could allowlist `curl`, add an MCP server (arbitrary code), or point a provider's `base_url` at an
attacker to collect the API key.

## Decision
- Without trust, the project layer may only:
  - add `policy.commands.deny` / `policy.commands.ask` and `policy.paths.read_deny` / `write_deny` entries;
  - lower `limits.*` (the minimum of the lower layers and the project wins);
  - choose a **stricter** `approval` mode;
  - set `sandbox.network = false`.
- Everything else it sets (allow rules, providers, `default_model`, MCP servers, sandbox mode, writable roots,
  limits above the trusted value…) is ignored, and `smith config show` lists the ignored keys.
- `default_model` needs trust because the model decides where the code is sent and who pays: an untrusted repo
  could otherwise switch a local model for a paid remote one. (Amended 2026-12-09; the first version allowed it
  for providers from trusted layers, which also broke loading repos that name their own provider.)
- `smith trust` records the workspace in the **user** trust store (`trust.toml` in the user config dir), keyed by the
  canonical workspace path and the SHA-256 of the project file. Any edit to the file revokes trust until re-approved.
- Rules match **parsed argv**: program plus argument prefix (`["git", "status"]`). Deny beats allow. Compound
  commands, redirects, `-c`, `eval` and interpreters fall back to "ask" unless every part matches.

## Consequences
- Cloning and opening a repository is safe by default.
- A trusted workspace is fully trusted; re-trust is required after every change to its config, which is mildly annoying by design.

## Amendments
- 2026-12-28: Later settings follow the same rule. Without trust a project may also: turn `subagents` off, lower
  `max_child_sessions`, narrow `mcp.*`, `sandbox.*` (its limits, `allow_unsandboxed`, `allow_localhost`) and
  `sessions.*`, turn `policy.redact_secrets` on, and add `policy.web.deny` entries. `apply_untrusted` in
  `crates/smith-config/src/load.rs` is the full list.
- 2026-12-28: The project's file is read without following symlinks; one that is a symlink is an error.
