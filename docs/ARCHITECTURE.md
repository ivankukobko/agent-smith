# Architecture

## Shape

```
 ┌───────────┐  ┌──────┐  ┌────────┐  ┌──────────┐
 │ smith TUI │  │ Zed  │  │ Neovim │  │ VS Code* │      * needs a thin extension (no first-party ACP)
 └─────┬─────┘  └──┬───┘  └───┬────┘  └────┬─────┘
       │ in-proc   │ ACP (JSON-RPC over stdio)  │
       └───────────┴─────┬─────┴──────────────┘
                   ┌─────▼──────┐
                   │ smith-acp  │  protocol adapter only
                   └─────┬──────┘
                   ┌─────▼──────┐        ┌──────────────────┐
                   │ smith-core │◄──────►│ smith-providers  │──► Anthropic / OpenAI / Gemini /
                   │ agent loop │        └──────────────────┘    OpenAI-compatible (Ollama, vLLM…)
                   │ limits     │
                   │ sessions   │
                   └─────┬──────┘
                         │ every tool call
                   ┌─────▼──────┐
                   │smith-policy│  authorize(call) → Allow | Ask | Deny  (+ sandbox profile)
                   └─────┬──────┘
             ┌───────────┴───────────┐
       ┌─────▼──────┐          ┌─────▼─────┐
       │ smith-tools│          │ smith-mcp │──► MCP servers (stdio / HTTP), themselves sandboxed
       └─────┬──────┘          └───────────┘
       ┌─────▼────────┐
       │ smith-sandbox│  Landlock+seccomp · Seatbelt · Job objects/AppContainer · container
       └──────────────┘
```

Rules that hold the shape together:

1. **The core never touches a terminal.** All UI goes through ACP. The TUI is an ACP client over an in-process
   transport using the same message types, so no feature can exist only in the TUI.
2. **One choke point.** Every tool call, built-in or MCP, goes through `smith-policy`, then `smith-sandbox`.
3. **stdout belongs to the protocol.** In `smith acp` mode, logs go to stderr or a file — never stdout.
4. **One binary.** `smith` has subcommands; the sandbox helper re-executes the same binary (arg0 dispatch), so
   installation is still a single file.
5. **Secrets stay in the core process.** API keys are resolved at request time, never exported to child processes,
   and never written to logs or transcripts.

## Crates

| Crate             | Responsibility                                                                     | Phase |
|-------------------|------------------------------------------------------------------------------------|-------|
| `smith-config`    | TOML loading, layering, validation, JSON Schema, secret refs, workspace trust      | 0 ✅  |
| `smith-cli`       | the `smith` binary: `config`, `trust`, later `exec`, `acp`, `doctor`, `mcp`, TUI    | 0 ✅  |
| `smith-providers` | `LlmProvider` trait; Anthropic, OpenAI (Responses + Chat), Gemini, OpenAI-compatible; capability registry | 1 |
| `smith-core`      | agent loop (state machine), sessions, context management, limits, stuck detection   | 1 |
| `smith-tools`     | read / glob / grep (Phase 1); edit / write / shell (Phase 3); `cap-std` based       | 1, 3 |
| `smith-policy`    | allow/deny/ask rule engine over parsed argv and paths; approval modes               | 1, 3 |
| `smith-acp`       | ACP agent adapter (`agent-client-protocol` crate)                                  | 2 |
| `smith-sandbox`   | per-OS backends + container backend; env scrubbing; resource limits; process-tree kill | 3 |
| `smith-mcp`       | MCP client (`rmcp`): stdio + streamable HTTP, sandboxed servers, tool pinning       | 4 |
| `smith-tui`       | `ratatui` client speaking ACP                                                      | 5 |

## Roadmap

- **Phase 0 — foundations:** workspace, CI on Linux/macOS/Windows, cargo-deny, dev container, Ollama compose,
  threat model, ADRs, config + schema + trust. *(done)*
- **Phase 1 — walking skeleton:** OpenAI-compatible + Anthropic providers, agent loop, read-only tools,
  `smith exec "task" --json`, limits (turns/tool calls/tokens/cost/time), mock provider + record/replay tests.
- **Phase 2 — ACP:** `smith acp`, permission requests over ACP, client-provided MCP servers; verified in Zed and Neovim.
- **Phase 3 — acting safely:** edit/write/shell inside the Linux and macOS sandboxes, network off by default, env scrubbing,
  checkpoints + `/undo`, audit log, adversarial sandbox test suite. Windows: rules + approvals + Job objects.
- **Phase 4 — MCP:** stdio + HTTP, sandboxed servers, namespaced tools, description pinning, output caps, lazy tool loading.
- **Phase 5 — TUI.**
- **Phase 6:** Windows sandbox / WSL backend, compaction, advanced stuck detection, session resume, VS Code extension,
  eval harness, `dist` releases with signing + notarization.

## Limits (Phase 1+)

Configured in `[limits]`. Enforced by the core, not the model:
`max_turns`, `max_tool_calls`, `max_tokens` (session total), `max_cost_usd`, `max_duration_secs`,
`tool_timeout_secs`, `max_tool_output_bytes`, `stuck_repeat_threshold`.

Stuck detection signals: identical tool call + args hash repeated N times; A→B→A→B edit oscillation; identical error
output repeated; no workspace change across K turns; repeated assistant text; a command blocked on stdin
(mitigated up front with `CI=1`, `GIT_EDITOR=true`, `PAGER=cat`, closed stdin).
Escalation: nudge the model → ask the user → abort with a recorded reason.

## Things deliberately not in the core

- Running inference. Local models are reached over HTTP ([ADR 0006](adr/0006-connect-only-local-models.md)).
- Docker as a requirement ([ADR 0003](adr/0003-native-binary-docker-for-dev-and-sandbox.md)).
- Our own project-instructions format. We read `AGENTS.md`.
