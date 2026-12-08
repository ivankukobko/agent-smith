# ADR 0002 — TOML configuration with a generated JSON Schema

- Status: accepted (supersedes the initial idea of `*.yml`)
- Date: 2026-12-08

## Context
The initial requirement was YAML. YAML has implicit typing (`no` → false, `1.10` → 1.1), indentation-sensitive
errors and anchors, and the main Rust crate (`serde_yaml`) is archived. TOML is the Rust norm (Cargo, Codex) and maps
directly onto serde.

## Decision
- Config files are TOML: `config.toml`.
- Every struct uses `#[serde(deny_unknown_fields)]`; typos are errors that name the file.
- A top-level `version = 1` allows migrations.
- `smith config schema` emits a JSON Schema generated with `schemars`, for Taplo / Even Better TOML completion.
- Layers, lowest to highest: built-in defaults → system → user → project → env → CLI flags. Tables merge
  recursively; scalars and most arrays are replaced; `policy.*` rule lists are concatenated so deny rules from a lower
  layer can't be dropped by a higher one.
- Secrets are references only (`${env:NAME}`, `keyring:name`). A literal `api_key` is rejected.

## Consequences
- Long nested lists (MCP servers, rules) are slightly more verbose than in YAML.
- Error messages point at the exact file and key.
