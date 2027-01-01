# agent-smith

A terminal-first coding agent written in Rust, built around safety. It runs local models (Ollama, LM Studio,
llama.cpp server, vLLM) and remote ones (Anthropic, OpenAI, Gemini, OpenRouter, any OpenAI-compatible endpoint),
with an API key or, for OpenAI, your ChatGPT plan.

> **An educational project.** agent-smith was made for learning: to explore how a coding agent works and how
> one can be made safe to run. It is not a commercial product, has no support guarantees, and has not been
> independently audited. The sandbox and the policy are tested against escapes, and the
> [threat model](docs/THREAT_MODEL.md) lists what is and isn't covered. Found a security problem? Report it
> privately, as [SECURITY.md](SECURITY.md) describes.

## What it does

- **Safe by default.** Every tool call goes through one policy check. Anything that runs is sandboxed (Linux,
  macOS), with no network unless allowed and without your API keys, and secrets are redacted from what the
  model sees.
- **Terminal UI, scripts and editors.** `smith` opens a chat in the terminal, `smith exec` runs one prompt from a
  script, and `smith acp` serves editors (Zed, Neovim, JetBrains, Emacs) over the
  [Agent Client Protocol](https://agentclientprotocol.com).
- **Undo anything.** Every change, by an edit or a command, is checkpointed; `smith undo` puts it back.
- **Limits.** Turns, tool calls, tokens, cost, time, per-tool timeouts and stuck detection.
- **MCP client.** MCP servers add tools, prompts and resources, treated as untrusted code.
- **One static binary**, no runtime dependencies.

## Install

macOS and Linux:

```bash
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/ivankukobko/agent-smith/releases/latest/download/smith-cli-installer.sh | sh
```

Windows (PowerShell):

```powershell
powershell -ExecutionPolicy Bypass -c "irm https://github.com/ivankukobko/agent-smith/releases/latest/download/smith-cli-installer.ps1 | iex"
```

Then check the setup:

```bash
smith doctor
```

Update with `smith update`. Checking a download, building from source and running in Docker:
[docs/install.md](docs/install.md).

## Use

Open the terminal UI in your project:

```bash
smith
```

Pick a model on first run, or name one:

```bash
smith --model ollama/qwen3-coder
```

Run one prompt from a script:

```bash
smith exec "where is the config loaded, and what are the layers?"
```

Let it change files without asking each time, then look back and undo:

```bash
smith --approval auto-edit exec "rename parse_args to parse_cli_args"
```

```bash
smith undo
```

```bash
smith audit
```

**Using a local model?** Ollama's default context is too small for an agent: read
[local models need a bigger context](docs/models.md#local-models-need-a-bigger-context) first.

## Documentation

**Using smith**

| Page | Read it for |
|---|---|
| [Install](docs/install.md) | installing, updating, verifying releases, Docker |
| [Terminal UI](docs/terminal-ui.md) | keys, commands, plan and goal mode, chats, worktrees |
| [Scripting](docs/exec.md) | `smith exec`, JSON output, exit codes |
| [Editors](docs/editors.md) | Zed, Neovim and other ACP editors |
| [Models](docs/models.md) | local models, context windows, effort, cost |

**Setting it up**

| Page | Read it for |
|---|---|
| [Safety](docs/safety.md) | approval modes, command rules, the sandbox, undo, the audit log |
| [Configuration](docs/configuration.md) | config layers, secrets, trusting a project, limits |
| [Tools](docs/tools.md) | what the agent can do: files, commands, web pages, subagents |
| [Customizing](docs/customizing.md) | project instructions, your own slash commands, skills, agents, hooks |
| [MCP servers](docs/mcp.md) | local and remote MCP servers |

**How it's built**

| Page | Read it for |
|---|---|
| [Threat model](docs/THREAT_MODEL.md) | what is and isn't protected |
| [Architecture](docs/ARCHITECTURE.md) | how the pieces fit, and the roadmap |
| [Decisions](docs/adr/) | why things are the way they are |
| [Development](docs/development.md) | building, testing, evals |
| [Evals](evals/README.md) | the `smith eval` tasks: run against a real model, by hand, not by `cargo test` |
| [Releasing](docs/RELEASING.md) | cutting a release |

## Status

Usable every day on macOS and Linux; on Windows commands run without a sandbox, so approvals matter more there.
What is done and what is still open is in the roadmap in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## License

[MIT](LICENSE).
