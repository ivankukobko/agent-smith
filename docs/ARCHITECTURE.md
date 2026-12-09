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
| `smith-cli`       | the `smith` binary: `config`, `trust`, `exec`, `acp`; later `doctor`, `mcp`, TUI      | 0–2 ✅ |
| `smith-providers` | `LlmProvider` trait (streaming); Anthropic Messages, OpenAI Chat Completions (OpenAI, Gemini, Ollama, LM Studio, llama.cpp, vLLM); scripted mock | 1 ✅ |
| `smith-core`      | agent loop, sessions, limits, stuck detection, system prompt + `AGENTS.md`          | 1 ✅ |
| `smith-tools`     | `read_file` / `glob` / `grep` via `cap-std` (Phase 1); edit / write / shell (Phase 3) | 1 ✅, 3 |
| `smith-policy`    | approval modes × tool kinds, argv allow/ask/deny rules, path deny globs             | 1 ✅, 3 |
| `smith-testkit`   | fake HTTP/SSE server for provider tests (dev only)                                  | 1 ✅ |
| `smith-acp`       | ACP v1 agent adapter (`agent-client-protocol` crate): sessions, updates, permissions, cancel | 2 ✅ |
| `smith-sandbox`   | per-OS backends + container backend; env scrubbing; resource limits; process-tree kill | 3 |
| `smith-mcp`       | MCP client (`rmcp`): stdio + streamable HTTP, sandboxed servers, tool pinning       | 4 |
| `smith-tui`       | `ratatui` client speaking ACP                                                      | 5 |

## Roadmap

- **Phase 0 — foundations:** workspace, CI on Linux/macOS/Windows, cargo-deny, dev container, Ollama compose,
  threat model, ADRs, config + schema + trust. *(done)*
- **Phase 1 — walking skeleton:** OpenAI-compatible + Anthropic providers, agent loop, read-only tools,
  `smith exec "task" --json`, limits (turns/tool calls/tokens/cost/time), mock provider + replay tests. *(done)*
  Verified live against Ollama (`qwen3.5:9b-mlx`), which surfaced two fixes: reasoning streamed in
  `delta.reasoning` / `reasoning_content` is now decoded (shown to frontends, not sent back), and a response with
  neither an answer nor a tool call gets one "answer now" nudge before the prompt ends.
  Known gaps, carried forward: reasoning isn't round-tripped to the model (Anthropic extended thinking isn't
  requested); `keyring:` references
  don't resolve yet; cost is tracked only for models with prices in config (no built-in price table); the replay
  fixtures are hand-written from the documented wire formats, not yet recorded from live APIs; no OpenAI
  Responses API (Chat Completions only).
- **Phase 2 — ACP:** `smith acp`, permission requests over ACP. *(done)*
  Stable ACP v1 via the official `agent-client-protocol` crate (5.x). Each prompt runs in a task off the dispatch
  loop; cancellation is cooperative (the core's `CancellationToken`), records results for interrupted tool calls
  and a "cancelled" note, so the session continues with a valid history. Tool calls carry a title, kind and
  locations (`Tool::summarize`). Verified end to end with CodeCompanion's ACP client (headless Neovim) against
  Ollama, and in CI by driving `smith acp` over pipes and by an in-process client.
  Known gaps, carried forward: MCP servers sent by the client are ignored with a notice (Phase 4); no
  `session/load`/resume, modes or model selection; no images; the client's `fs/*` and `terminal/*` capabilities
  aren't used yet (they matter once the agent edits and runs commands, Phase 3); not yet tried in Zed itself.
  Found along the way: the ACP crates turn on serde_json's `preserve_order` for the whole build, so nothing may
  rely on sorted JSON keys (the stuck detector now canonicalizes); and the largest practical limit for local
  models is the context window.
- **Context window (between Phases 2 and 3):** *(done)* every request is estimated before it is sent (bytes,
  calibrated by the provider's reported input tokens) against `context_window` minus room for the answer. Tool
  output is capped relative to the window; when a request would not fit, the oldest tool results are replaced
  with a note (then long old texts are shortened), aiming at 75% of the budget so the next turns don't trim again
  and defeat the prompt cache; if it still won't fit, the prompt stops with `context_window` (a prompt that never
  got sent is taken back). Measured on Ollama: it reports full prompt sizes even on cache hits, accepts prompts
  over its window without error, and processes ~120 prompt tokens a second on a 9B model, which is why trimming
  is mechanical rather than a summarizing model call. Later: summarizing compaction for hosted models, asking
  Ollama for the window (`/api/ps`) instead of configuring it, and showing context use in frontends.
- **Phase 3 — acting safely:** edit/write/shell inside the Linux and macOS sandboxes, network off by default, env scrubbing,
  checkpoints + `/undo`, audit log, adversarial sandbox test suite. Windows: rules + approvals + Job objects.
  Settle first (from the 2026-12-09 review):
  - one policy choke point: each tool describes its action (kind, argv, paths) and a single `Policy::authorize`
    decides, so command rules and path rules can't be skipped by a tool that forgets to call them;
  - "always allow" over ACP keyed narrower than the tool name (e.g. tool + command prefix), and never offered
    when an `ask` rule matched;
  - default `write_deny` covering `**/.git/**` (`.git/config` can set `core.fsmonitor`, `core.hooksPath`…);
  - argv rules are prefix matches, so `git push -f` or `git -C . push` slip past `deny = [["git", "push",
    "--force"]]`: keep rules at program + subcommand level and rely on the sandbox, or add flag-aware matching;
  - write paths resolved through symlinks before the deny check, like reads now are;
- **Phase 4 — MCP:** stdio + HTTP, sandboxed servers, namespaced tools, description pinning, output caps, lazy tool loading.
- **Phase 5 — TUI.**
- **Phase 6:** Windows sandbox / WSL backend, compaction, advanced stuck detection, session resume, VS Code extension,
  eval harness, `dist` releases with signing + notarization.

## Limits

Configured in `[limits]`. Enforced by the core, not the model. `max_turns` and `max_duration_secs` apply per prompt;
the rest per session. Every tool call always gets a result (a "not run: …" error when a limit stops the batch), so
the conversation stays valid. Implemented today: all eight limits, and stuck detection for identical repeated tool
calls (a nudge at `stuck_repeat_threshold`, a stop at twice that).
`max_turns`, `max_tool_calls`, `max_tokens` (session total), `max_cost_usd`, `max_duration_secs`,
`tool_timeout_secs`, `max_tool_output_bytes`, `stuck_repeat_threshold`.

Planned stuck-detection signals: identical tool call + args hash repeated N times *(done)*; A→B→A→B edit oscillation; identical error
output repeated; no workspace change across K turns; repeated assistant text; a command blocked on stdin
(mitigated up front with `CI=1`, `GIT_EDITOR=true`, `PAGER=cat`, closed stdin).
Escalation: nudge the model → ask the user → abort with a recorded reason.

## Things deliberately not in the core

- Running inference. Local models are reached over HTTP ([ADR 0006](adr/0006-connect-only-local-models.md)).
- Docker as a requirement ([ADR 0003](adr/0003-native-binary-docker-for-dev-and-sandbox.md)).
- Our own project-instructions format. We read `AGENTS.md`.
