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

> **Status: Phase 1 (walking skeleton).** `smith exec` answers questions about a codebase using read-only tools
> (`read_file`, `glob`, `grep`) with any OpenAI-compatible or Anthropic model, under enforced limits.
> Editing, shell commands, ACP, MCP and the TUI come next — see the roadmap in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Quick start

With [Ollama](https://ollama.com) running locally (the `ollama` provider is built in):

```bash
smith --model ollama/qwen3-coder exec "where is the config loaded, and what are the layers?"
```

```bash
echo "list the public API of crates/smith-config" | smith exec --json   # JSON lines: events, then a result
```

Local models need room: Ollama loads models with a small context window by default (4096 tokens), and an agent
fills that in a few tool calls. Start Ollama with a bigger one, e.g. `OLLAMA_CONTEXT_LENGTH=32768 ollama serve`
(or set it in the Ollama app's settings).

`smith exec` prints the answer on stdout and progress on stderr. Exit codes: `0` finished, `1` error,
`3` a limit was reached, `4` the agent got stuck, `130` cancelled (Ctrl-C).
Tools that would need approval are refused in `exec` (there is nobody to ask).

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
docker compose up -d ollama   # local model server for live smoke tests
```

On macOS, Docker has no Metal GPU access, so Ollama in the container is CPU-only. For real use, run Ollama natively.

Tests need no network or API keys: the agent loop runs against a scripted model (`smith_providers::mock`), and the
provider adapters against a fake HTTP server (`smith-testkit`) replaying SSE in each API's wire format.

## License

Not chosen yet. `MIT OR Apache-2.0` (the Rust ecosystem norm, and compatible with reusing code from
`openai/codex`, which is Apache-2.0) is the suggested default.
