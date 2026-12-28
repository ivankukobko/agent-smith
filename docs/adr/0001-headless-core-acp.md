# ADR 0001 — Headless core speaking ACP; TUI is just a client

- Status: accepted, amended 2026-12-28
- Date: 2026-12-08

## Context
We want a terminal UI like Claude Code / Codex / opencode **and** first-class editor integration (Zed, JetBrains,
Neovim, VS Code). Building a separate integration per editor doesn't scale.

## Decision
- The agent is a headless core. Its only interface is the **Agent Client Protocol** (JSON-RPC 2.0 over stdio),
  implemented with the official `agent-client-protocol` crate.
- `smith acp` runs the core as a stdio ACP agent for editors.
- The bundled TUI talks to the same core through an **in-process transport** using the same ACP message types.
- When the client advertises capabilities (`fs/read_text_file`, `fs/write_text_file`, `terminal/*`,
  `session/request_permission`), the core uses them, so edits see unsaved buffers and approvals render in the editor.
- `smith exec "task" --json` is a non-interactive mode for CI and scripts.
- The core is also an MCP **client** (ADR 0004 covers how MCP tools are sandboxed).

## Consequences
- Zed, JetBrains, Neovim (CodeCompanion, avante.nvim) and Emacs (agent-shell) work without per-editor code.
- VS Code has no first-party ACP support → a thin extension is needed (Phase 6). Classic Vim has no ACP client → out of scope.
- No TUI-only features: anything the TUI shows must be expressible in ACP (possibly via extension methods).
- In ACP mode stdout is reserved for protocol frames; all logging goes to stderr or a file.
- ACP is young; we pin the protocol version and negotiate capabilities.

## Amendments
- 2026-12-28: The TUI drives a `smith_core::Session` directly, with the events and approvals the ACP adapter uses,
  not through ACP over an in-process transport.
- 2026-12-28: "No TUI-only features" covers what the agent can do. Commands that arrange the terminal's own workspace
  (several chats and `spawn_session`, `/worktree`, `/open`, `/diff`, `/undo`, `/rewind`, `/reload`) are in the TUI only; see rule 1 in
  [ARCHITECTURE.md](../ARCHITECTURE.md).
- 2026-12-28: The VS Code extension is still open after Phase 6.
