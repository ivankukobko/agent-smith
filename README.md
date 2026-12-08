# agent-smith

A terminal-first coding agent written in Rust. It runs local models (Ollama, LM Studio, llama.cpp server, vLLM) and
remote ones (Anthropic, OpenAI, Gemini, OpenRouter, any OpenAI-compatible endpoint).

- **Headless core.** The agent is a process that speaks the [Agent Client Protocol](https://agentclientprotocol.com)
  (JSON-RPC over stdio). The bundled TUI, Zed, JetBrains IDEs, Neovim (CodeCompanion, avante.nvim) and Emacs
  (agent-shell) are all clients of it.
- **MCP client.** MCP servers add tools. They are treated as untrusted code.
- **Safe by default.** One policy choke point for every tool call, OS sandboxing for anything that executes, no network
  for sandboxed commands unless allowed, secrets kept out of the sandbox and out of the model's context.
  See [docs/THREAT_MODEL.md](docs/THREAT_MODEL.md) for what is and isn't guaranteed.
- **Limits.** Turns, tool calls, tokens, cost, wall-clock time, per-tool timeouts, output caps, stuck detection.
- **One static binary**, no runtime dependencies.

> **Status: Phase 0 (foundations).** Only configuration loading works today:
> `smith config show`, `smith config schema`, `smith trust`. See the roadmap in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Configuration

TOML, layered from lowest to highest precedence:

| Layer    | Location                                                                 |
|----------|--------------------------------------------------------------------------|
| defaults | built in                                                                 |
| system   | `/etc/agent-smith/config.toml` · `%ProgramData%\agent-smith\config.toml` |
| user     | `$XDG_CONFIG_HOME/agent-smith/config.toml` (default `~/.config/…`) · `%APPDATA%\agent-smith\config.toml` |
| project  | `.agent-smith/config.toml` in the workspace or a parent directory        |
| env      | `AGENT_SMITH_MODEL`, `AGENT_SMITH_APPROVAL`                              |
| flags    | `--model`, `--approval`                                                  |

`AGENT_SMITH_CONFIG_DIR` overrides the user config directory.

- Start from [config.example.toml](config.example.toml) (user) and
  [examples/project-config.toml](examples/project-config.toml) (project).
- Editor completion: `smith config schema > config.schema.json`, then point Taplo / Even Better TOML at it.
- **Secrets are never stored in config.** `api_key` only accepts references: `"${env:ANTHROPIC_API_KEY}"` or
  `"keyring:anthropic"`.
- **Project config is untrusted.** Until you run `smith trust` in a workspace, its project file can only *narrow*
  what the agent may do (add deny/ask rules, lower limits, pick a stricter approval mode, turn network off).
  Anything else it sets is ignored and reported. Trust is pinned to the file's hash, so editing it revokes trust.

```bash
smith config show            # effective config + where each layer came from + ignored project keys
smith config schema          # JSON Schema for config.toml
smith config paths           # where each layer is read from
smith trust                  # trust the current workspace's .agent-smith/config.toml
smith trust --revoke
```

## Development

No local Rust toolchain is required; everything runs in the dev container.

```bash
docker build -t agent-smith-dev .
```

```bash
docker run --rm -v "$PWD":/work -v agent-smith-cargo:/usr/local/cargo/registry -v agent-smith-target:/work/target agent-smith-dev cargo test --workspace
```

```bash
docker compose up -d ollama   # local model server for integration tests (later phases)
```

On macOS, Docker has no Metal GPU access, so Ollama in the container is CPU-only. For real use, run Ollama natively.

## License

Not chosen yet. `MIT OR Apache-2.0` (the Rust ecosystem norm, and compatible with reusing code from
`openai/codex`, which is Apache-2.0) is the suggested default.
