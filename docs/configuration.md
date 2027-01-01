# Configuration

[← README](../README.md)

- [Layers](#layers)
- [Where to start](#where-to-start)
- [Secrets](#secrets)
- [Settings for one workspace](#settings-for-one-workspace)
- [Project config is untrusted](#project-config-is-untrusted)
- [Limits](#limits)
- [Commands](#commands)

Other pages cover their own settings: [models](models.md), [safety](safety.md),
[customizing](customizing.md), [MCP](mcp.md), [terminal UI](terminal-ui.md).

## Layers

TOML, layered from lowest to highest precedence:

| Layer    | Location                                                                 |
|----------|--------------------------------------------------------------------------|
| defaults | built in                                                                 |
| system   | `/etc/agent-smith/config.toml` · `%ProgramData%\agent-smith\config.toml` |
| user     | `$XDG_CONFIG_HOME/agent-smith/config.toml` (default `~/.config/…`) · `%APPDATA%\agent-smith\config.toml` |
| workspace | this folder's entry in `[workspaces]` in the user config, see [below](#settings-for-one-workspace) |
| project  | `.agent-smith/config.toml` in the workspace or a parent directory        |
| env      | `AGENT_SMITH_MODEL`, `AGENT_SMITH_APPROVAL`                              |
| flags    | `--model`, `--approval`                                                  |

`AGENT_SMITH_CONFIG_DIR` overrides the user config directory.

## Where to start

- [config.example.toml](../config.example.toml) for your user config;
- [examples/project-config.toml](../examples/project-config.toml) for a project.

For editor completion: `smith config schema > config.schema.json`, then point Taplo / Even Better TOML at it.

## Secrets

**Secrets are never stored in config.** `api_key` only accepts references:

- `"${env:ANTHROPIC_API_KEY}"`: an environment variable;
- `"keyring:anthropic"`: the OS credential store (macOS Keychain, Windows Credential Manager, the Secret Service
  on Linux: GNOME Keyring or KWallet), service `agent-smith`.

```bash
smith secret set anthropic      # asks for it without echo
op read op://dev/anthropic/key | smith secret set anthropic   # or reads it from a pipe
smith secret check anthropic
smith secret delete anthropic
```

For keys that expire or live in a password manager, `api_key_command` names a program that prints one: see
[keys that expire](models.md#keys-that-expire). It runs outside the sandbox, so only your own config can set it, never a
project's, trusted or not.

OpenAI's models also work without a key, on [your ChatGPT plan](models.md#your-chatgpt-plan).

On Linux, `secret-tool store --label=x service agent-smith username anthropic` works too.

Sandboxed commands can't reach the keyring: the sandbox blocks the Keychain's services on macOS and D-Bus
sockets on Linux.

## Settings for one workspace

`[workspaces."<folder>"]` in your user config applies over the rest of it, in that folder only:

```toml
[workspaces."~/projects/app"]
level = "relaxed"                                    # standard | relaxed | open
default_model = "anthropic/claude-opus-5-6"
sandbox.writable_roots = ["~/go/pkg/mod"]            # added to your own
policy.commands.allow = [["cargo", "test"]]          # added to your own
policy.commands.allow_outside = [["gh", "pr"]]       # may leave the sandbox without asking
```

`smith trust --level …` and `/trust` write `level` for you. What the levels do, and what never to put in
`allow_outside`: [safety](safety.md#trust-levels).

- The folder is a full path, or starts with `~/`. It must be the workspace itself: the folder with
  `.agent-smith/` or `.git`. There are no patterns, and your home directory and folders above it are refused.
- A project's config can't have `workspaces`, `allow_outside` or `web_search`, trusted or not. Why:
  [ADR 0007](adr/0007-workspace-levels-belong-to-the-user.md).

## Project config is untrusted

A cloned repository can carry `.agent-smith/config.toml`. Until you run `smith trust` in a workspace, that file
can only **narrow** what the agent may do: add deny/ask rules, lower limits, pick a stricter approval mode, turn
network off, leave out skill sources. Anything else it sets, `[models]`, `[compaction]` and
`[harness]` included, is ignored and reported.

The file must be a regular file of at most 1 MiB: `smith` refuses one that is a symlink.

Trust is pinned to the file's hash, so editing it revokes trust. Why it works this way:
[ADR 0005](adr/0005-project-rules-only-narrow.md).

## Limits

Every session runs under limits; reaching one stops the prompt (`smith exec` exits with `3`). Stuck detection
stops an agent repeating the same call (exit `4`).

```toml
[limits]
max_turns = 100
max_tool_calls = 500
max_tokens = 5_000_000
max_cost_usd = 10.0              # only for models with a price, see models.md
max_duration_secs = 3600
tool_timeout_secs = 300
max_tool_output_bytes = 65536
stuck_repeat_threshold = 3
max_goal_rounds = 20             # prompts one /goal may take
```

`max_child_sessions = 3` (a top-level key) is how many sessions the agent may have open at once through its
`spawn_session` tool in the terminal UI, each started only after you approve it; 0 turns the tool off
([details](terminal-ui.md#sessions-the-agent-starts)). A project's config can lower it, and
raise it only once you trust the project.

## Commands

```bash
smith config show            # effective config + where each layer came from + ignored project keys
smith config schema          # JSON Schema for config.toml
smith config paths           # where each layer is read from
smith trust                  # trust the current workspace's .agent-smith/config.toml
smith trust --revoke
smith trust --level relaxed  # how much the agent may do here without asking: standard | relaxed | open
smith trust --show           # this workspace's level and what it means
```
