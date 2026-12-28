# ADR 0004 — OS sandboxing behind a single policy choke point

- Status: accepted, amended 2026-12-28
- Date: 2026-12-08

## Context
Permission prompts and command-string parsing are not a security boundary: `npm test`, `make`, `git` (hooks,
`core.pager`), `find -exec` and `python -c` all execute arbitrary code. The main adversary is prompt injection
(see [THREAT_MODEL.md](../THREAT_MODEL.md)).

## Decision
- Every tool call — built-in or MCP — goes through `smith-policy::authorize`, which returns Allow / Ask / Deny plus a
  sandbox profile, and then through `smith-sandbox`. There is no other path to execution.
- Sandbox backends: Linux = Landlock (filesystem) + seccomp (network/syscalls), falling back to bubblewrap/user
  namespaces; macOS = Seatbelt profiles; Windows = Job objects (limits, process-tree kill) in v1, AppContainer later;
  container backend on every OS.
- Defaults: writes only to the workspace and a private temp dir; reads denied for known secret locations; **no network**;
  environment reduced to an allowlist; stdin closed; `CI=1`, `GIT_EDITOR=true`, `PAGER=cat`.
- MCP stdio servers run under the same sandbox. Tools are namespaced `server__tool`; their descriptions are pinned by
  hash and changes require re-approval.
- Built-in file tools use capability-based access (`cap-std`), not path-string checks.
- Workspace checkpoints (shadow git repo) before each edit; `/undo`.
- Approval modes: `read-only` < `ask` < `auto-edit` < `auto`. `auto` is only offered where a sandbox backend is active.
- We study and, with attribution, reuse code from `openai/codex` (`codex-rs`, Apache-2.0).

## Consequences
- Per-OS code and a cross-platform adversarial test suite are required.
- Windows v1 has weaker guarantees, documented explicitly.

## Amendments
- 2026-12-28: Linux has no bubblewrap fallback: without Landlock, commands ask, as on Windows.
- 2026-12-28: Windows has no Job objects: a command's process tree is ended with `taskkill /T`, and there are no
  resource limits.
- 2026-12-28: The container backend is for smith running inside a Linux container, not a backend on every OS.
- 2026-12-28: Checkpoints are a `manifest.json` and the original files' contents per prompt in the state directory,
  not a shadow git repository. They cover what commands change as well as edits.
