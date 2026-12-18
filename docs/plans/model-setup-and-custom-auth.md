# Plan: adding models from the UI and custom auth for providers

- Status: proposed
- Date: 2026-12-15

## Goal

1. Let a user add and sign in to a hosted model provider from the terminal UI at any time, not only on first run.
2. Let a provider authenticate the way a company's gateway needs it: a custom header, a short-lived token from a
   command, or a browser sign-in (SAML or a custom auth link) that ends in a token.

The first use case is a work setup where Claude and Codex sit behind SAML sign-in and an internal link.

## Where things are today

- **First-run picker** (`crates/smith-cli/src/tui.rs`, `crates/smith-cli/src/models.rs`): when no model is set up,
  it offers hosted providers (Anthropic, OpenAI, Google Gemini) and takes an API key into the OS keyring. It is
  not reachable later.
- **`/model`** switches between models it can find (configured providers, local servers, hosted providers with a
  key already set). It cannot add a provider or enter a key.
- **ACP / editors** (`crates/smith-cli/src/acp.rs`): no way to enter a key or add a provider.
- **Provider auth** (`crates/smith-config/src/model.rs`, `crates/smith-providers/src/lib.rs`): one credential,
  `api_key`, a `SecretRef`. Anthropic sends it as `x-api-key`; OpenAI-style providers send
  `Authorization: Bearer`. There are no custom headers and no token-from-command option.
- **MCP servers** already support `headers` (secret values as references) and OAuth with PKCE, discovery and
  tokens in `mcp-auth.json` (`crates/smith-mcp/src/oauth.rs`). That code is the model for browser sign-in.

## Proposed phases

Each phase ships on its own and is useful alone.

### Phase 1: add a provider from the TUI

- A `/provider add` flow (and an "add provider" entry in `/model`) that reuses the first-run key code: pick a
  provider kind, enter a `base_url` where needed, enter a key, check it against the provider's own models API,
  save the key to the keyring and write the config.
- Show the config change before writing it, as first run does.
- Not in scope: editors (they keep using config and `smith secret set`).

### Phase 2: custom headers per provider

- Add `headers` to a provider, next to `api_key`. Values may be `${env:NAME}` or `keyring:NAME` references; a
  literal secret in a header is rejected, as for MCP headers today.
- Pass the headers into the Anthropic and OpenAI/Responses constructors. The header map is built once per request
  from resolved references, never stored in a file.
- Add a rule in `apply_untrusted` (`crates/smith-config/src/load.rs`) so a project config can't add headers or
  redirect `base_url` to receive a key until the workspace is trusted (ADR 0005).

### Phase 3: token from a command

- Add `token_command` to a provider: a program that prints a short-lived token, for example a company login
  helper. Smith caches the token until its expiry and re-runs the command when it is gone.
- The command runs as a child process, so it has to go through the same policy and sandbox path as any other
  command (`Session::execute` → `Policy::authorize` → sandbox). It must not be a side path (AGENTS.md: one choke
  point). Its environment uses the existing allowlist, so it can't read provider keys.
- Only user config can set it. A project config that sets it is refused.
- Fail closed: if the command fails, times out or prints nothing usable, the request fails with a message that says
  what to check. It never falls back to an unauthenticated request.

### Phase 4: browser sign-in (SAML or a custom auth link)

- Reuse the MCP OAuth machinery: a loopback redirect, PKCE, and tokens stored like `mcp-auth.json`, owned by the
  user.
- SAML is handled by the identity provider in the browser. Smith only gets the token the gateway hands back, so
  this phase depends on what the company's gateway accepts. Phase 4 is blocked until that is known.
- Expect per-company details (the gateway's auth endpoint, token lifetime, refresh) to need a short spike.

## Security notes

- Secrets stay references in config. Tokens from phases 3 and 4 are held in the core process only and never passed
  to child processes (ARCHITECTURE.md, rule 5).
- Every new config key needs an `apply_untrusted` rule and a schema regeneration
  (`cargo run -q -p smith-cli -- config schema > config.schema.json`), plus `config.example.toml`.
- Tokens and headers must not reach the transcript or audit log. Redaction (THREAT_MODEL.md) must cover them.
- The threat model needs an update when phase 2 or 3 lands: a new way for a key or token to leave the process,
  and a new child process.
- Subscription logins for Claude Code or Codex are a different thing from API access. Reusing one in another tool
  may not be allowed by its terms, so smith should only use credentials the company provides for this purpose
  (an API key, a gateway token, or a gateway URL).

## Open questions

- What does the work setup provide: an API key, a gateway URL with a token, or a sign-in page that returns a
  session? This decides whether phases 2 and 3 are enough.
- Does Codex's endpoint use the Responses API through the same gateway? To check.
- Should `/provider add` also exist in ACP, as an extension method, or stay TUI-only?

## Testing

- Phase 1: a TUI test that drives the add flow against the fake server (`smith-testkit`), and an assertion that the
  saved config contains a reference, never the key.
- Phase 2: provider tests that check the header is sent, plus a config test that a project-level header is refused
  while untrusted.
- Phase 3: a sandbox test in `crates/smith-cli/tests/sandbox.rs` that the token command runs inside the sandbox,
  without provider keys in its environment, and a failure test that shows fail-closed behaviour.
- Each fix gets a regression test that fails without the fix (AGENTS.md).
