# Safety: approvals, policy and sandbox

[← README](../README.md)

Every tool call goes through one choke point: the **policy** decides allow, ask or deny, and anything that runs
does so in an OS **sandbox**. This page is how to use that. For what is and isn't guaranteed, read the
[threat model](THREAT_MODEL.md).

- [Approval modes](#approval-modes)
- [Trust levels](#trust-levels)
- [Commands and the policy](#commands-and-the-policy)
- [Your own rules](#your-own-rules)
- [The sandbox](#the-sandbox)
- [Localhost](#localhost)
- [Settings that run commands elsewhere](#settings-that-run-commands-elsewhere)
- [Running a command outside the sandbox](#running-a-command-outside-the-sandbox)
- [When smith itself runs in a container](#when-smith-itself-runs-in-a-container)
- [Secrets in tool output](#secrets-in-tool-output)
- [Checkpoints and undo](#checkpoints-and-undo)
- [The audit log](#the-audit-log)

## Approval modes

| Mode | File changes | Commands |
|---|---|---|
| `ask` (default) | asks for each | asks for each |
| `auto-edit` | allowed | asks |
| `auto` | allowed | run without asking, but only where a sandbox is active |
| `plan` | none: the agent reads, then proposes a plan | none |
| `read-only` | never | never |

Set it with `--approval`, `AGENT_SMITH_APPROVAL`, the config, or Shift+Tab in the terminal UI. `plan` is chosen
inside a chat only (Shift+Tab, `/mode plan` or the editor's mode picker), not on the command line or in the config:
there it would be `read-only`. `smith exec` can't ask anyone, so in `ask` mode it refuses changes.

```bash
smith --approval auto-edit exec "rename parse_args to parse_cli_args"
```

## Trust levels

A level says how much the agent may do in **one workspace** without asking. It is saved in your own config, never
in the repository.

```bash
smith trust --level relaxed   # for the workspace you are in; standard goes back
smith trust --show            # the level here, and what it means
```

In the terminal UI, `/trust` does the same and applies to the open chat at once.

| | `standard` | `relaxed` | `open` |
|---|---|---|---|
| Approval mode a chat starts in | your setting | `auto` | `auto` |
| Lines smith can't see through (`$(…)`, `python -c`) | ask | run in the sandbox | run in the sandbox |
| Network for commands | your setting | off | **on** |
| `web_fetch`, `web_search` | asks | asks | runs |
| `docker`, `ssh`, `sudo` and others that act outside the sandbox | ask | ask | ask |
| Leaving the sandbox | asks | asks | asks |

- **`relaxed`** is the one to use in projects you know: without a network, text that tricks the agent still has no
  way to send your files anywhere.
- **`open`** gives that up. Commands and web pages can send anything the agent reads to the internet.

At every level the denied files, your `deny` and `ask` rules, limits, redaction, checkpoints and the audit log
stay. A `deny` rule can't see a command hidden inside a line smith can't read, though; there only the sandbox holds.

- A level works in `auto` mode, and where a sandbox is active. Switch to `ask` mode and every question is back.
- It covers exactly that folder, not projects inside or beside it. Your home directory can't have one. Chats in
  smith's worktrees have the level of the main checkout.
- It doesn't trust the project's own config (that is `smith trust` alone), and an untrusted project can still make
  things stricter.

More can be set for one workspace; see [configuration](configuration.md#settings-for-one-workspace).

## Commands and the policy

For each `shell` call the policy decides:

1. **The line is split into its commands.** `cargo test 2>&1 | tail && git status` is `cargo test`, `tail`,
   `git status`. Each is checked against your `[policy.commands]` rules, and the strictest answer wins.
2. **Lines it can't see through ask, even in `auto` mode** (unless the workspace's [level](#trust-levels) leaves them
   to the sandbox):
   - `$(…)`, subshells, here-documents, `sh -c`, `xargs`, `env`, `find -exec`, `git -c`;
   - inline code: `python -c`, `node -e`, `perl -ne`, an `awk` program that calls `system()`, pipes or prints
     to a file;
   - setting a variable that changes what runs: `export PATH=…`, `LD_PRELOAD`, `GIT_*`, `NODE_OPTIONS`.

   Scripts run like any other program: `python3 -m pytest` and `node build.js` are decided like `npm test`.
3. **Programs that act outside the sandbox always ask**: `docker`, `ssh`, `osascript`, `sudo` and the like.
4. **Files are checked.** Files named in redirects or as arguments are checked against `read_deny` and
   `write_deny`, so `cat .env` or `echo x > .git/hooks/pre-commit` are refused outright.
5. **Otherwise the approval mode decides.**

Where there is no sandbox (Windows, old kernels), commands always ask unless an allow rule matches.

## Your own rules

```toml
[policy.commands]
allow = [["cargo", "test"], ["cargo", "check"], ["git", "status"], ["git", "diff"]]
deny = [["git", "push"], ["rm", "-rf"]]
```

- **Allow rules** match only their exact prefix: `git -C ../other status` asks.
- **Deny and ask rules** match however the command is spelled: `git -C . push`, `git --no-pager push` and
  `rm -r -f`, `rm -fr` or `rm -R --force` are all caught by the rules above.

**"Always allow"** in an editor covers the program and its subcommand for the session (`cargo test`, not all of
`cargo`). It is not offered for lines that:

- can't be checked, or matched an `ask` rule;
- write a file through a redirect;
- run `rm`, `mv`, `cp`, `ln`, `chmod`, `tee` and the like;
- start with options instead of a subcommand (`git --no-pager log`; simple read-only tools such as `ls -la`
  excepted).

For web pages it covers the one host.

## The sandbox

On **Linux** (Landlock + seccomp; kernel 5.13+, also inside Docker) and **macOS** (Seatbelt), every command
runs in a sandbox. A command:

- can write only in the workspace, temp directories and build caches;
- can't read `~/.ssh`, `~/.aws` and the other `read_deny` paths, nor the sign-ins smith keeps (ChatGPT, MCP
  servers), whatever `read_deny` says;
- has no network;
- can't see the agent's environment;
- can't write to your terminal (`/dev/tty`);
- runs under resource limits (`[sandbox.limits]`: process count, file size, and optionally memory and CPU time),
  so a fork bomb or a runaway write stops there.

**macOS** also keeps it out of `.env` files, `.git/hooks` and
[other programs' settings](#settings-that-run-commands-elsewhere) inside the workspace, and out of other programs'
services (the keychain, the pasteboard, opening apps, the preferences daemon, so `defaults write` changes
nothing). With `network = true` it may ask the system whether a server's certificate is trusted.

**Linux** can't deny those (Landlock can only grant access), so there smith puts `.git/hooks`, `.git/config`,
`.agent-smith` and other programs' settings back after each command that changed them, and tells the model. A change
*you* make to one of these while a command runs is put back too.
 `.env` stays readable (see the
[threat model](THREAT_MODEL.md)).

**`network = true` opens the network, not this machine's services.** Commands still can't connect to Unix sockets,
so Docker's daemon (which could mount any folder for them), an ssh agent or a database's socket stay out of reach.
Reach a local database over TCP (`localhost:5432`). For `docker`, let the model ask to run the command outside the
sandbox, or allow it there with [`allow_outside`](#running-a-command-outside-the-sandbox).

**Docker Desktop.** Landlock can't see into a project on Docker Desktop's file sharing: smith then warns and
asks. Use [container mode](#when-smith-itself-runs-in-a-container) there.

```bash
smith sandbox                                   # what commands may do here
smith sandbox run -- cat ~/.ssh/id_ed25519      # try something in it: Operation not permitted
```

```toml
[sandbox]
network = true                     # let commands use the network (package installs, git fetch)
writable_roots = ["~/go/pkg/mod"]  # more writable directories
```

## Localhost

Without the network, localhost depends on the system:

- **Linux:** each command gets a private localhost of its own where unprivileged user namespaces are allowed, so
  tests can start a server and reach it, while servers on your machine's localhost stay out of reach. Docker's
  default profile and Ubuntu's AppArmor restriction don't allow them; commands there get no localhost at all.
- **macOS:** there is a single localhost for everything, so it is closed unless you set
  `sandbox.allow_localhost = true`. That lets commands reach every service listening on localhost too (local
  model servers, databases, other agents' servers), so turn it on only if you need it. A project can't turn it
  on.

`smith sandbox` and `smith doctor` say which you have.

## Settings that run commands elsewhere

Some files in a project make *another* program run commands, outside smith's sandbox: a VS Code task that starts
when the folder opens, a hook of another coding agent, an MCP server in `.mcp.json`. So for these files:

- the agent's file tools always ask, in every mode, and show the change. "Always" doesn't cover them.
- commands can't change them. If you want one that does (switching to a branch with other VS Code settings, say),
  run it yourself, or let the model ask to run it outside the sandbox.

`.mcp.json`, `opencode.json`, `.opencode/`, `.codex/`; `settings.json`, `settings.local.json` and `hooks/` in
`.claude/`; `mcp.json` and `hooks.json` in `.cursor/`; `settings.json` in `.gemini/`; `settings.json`, `tasks.json`
and `mcp.json` in `.vscode/`; `settings.json` and `tasks.json` in `.zed/`.

The file tools ask about them in any folder; commands are kept from the ones at the top of the workspace.

## Running a command outside the sandbox

When the sandbox is in the way of something you need (`git init`, a tool that must reach the network), the
model can ask to run that one command outside it, saying why.

- **That asks you**, in every approval mode, `auto` included, unless you listed the command in `allow_outside`. The prompt says "outside the sandbox" and
  shows the model's reason.
- "Always" covers only the same program and subcommand outside the sandbox, for the session.
- Deny rules and `read_deny` / `write_deny` still apply, and read-only mode refuses.
- Approved, the command runs with your full permissions (no file or network limits, no resource limits), still
  with the reduced environment, the timeout and the audit log.

`sandbox.allow_unsandboxed = false` turns this off; a project can only turn it off.

To stop being asked about a command you always approve, list it in your config, best for one workspace:

```toml
[workspaces."~/projects/app"]
policy.commands.allow_outside = [["gh", "pr"], ["docker", "compose", "ps"]]
```

The line must start exactly like that: `./gh pr`, `PAGER=x gh pr` and `gh pr list > file` still ask, and so does a
line with any other command in it. A project can't set this, trusted or not.

> [!WARNING]
> Nothing contains what runs this way. Don't list anything that runs code from the project: `["cargo", "test"]`
> runs build scripts, `["git", "commit"]` runs hooks, and the agent can write both. `["docker"]` alone gives it your
> whole disk.

## When smith itself runs in a container

With `sandbox.mode = "container"` (as the [Docker wrapper](install.md#run-in-docker) sets on macOS), the
container is the sandbox. smith adds no file rules, so commands can use whatever is mounted into it. They still
get no network, a scrubbed environment, and no way to read smith's process (where the API keys are) or signal
it. Use it on Docker Desktop, where the OS sandbox can't work with the project's files.

What is mounted is what's at stake. In the wrapper that is the project, the checkpoint and session directory,
and (in the interactive UI and `smith trust`) the config directory, so a command could change your config or
trusted projects for later runs.

smith refuses this mode outside a container.

## Secrets in tool output

Tool output is checked for secrets before the model sees it. These become `[redacted: …]`, also in the audit
log:

- API keys and tokens in known formats (GitHub, OpenAI, Anthropic, AWS, Slack, Stripe, …);
- private keys;
- the values of smith's own secret environment variables.

Output that streams in while a command runs is redacted too. A secret split across two reads is still caught:
text that could be the start of one is held back until the rest arrives. Output of `!command` in the TUI is
redacted the same way.

It is best effort; `policy.redact_secrets = false` turns it off. How keys are stored is in
[configuration](configuration.md#secrets).

## Checkpoints and undo

```bash
smith undo --list   # checkpoints, newest first: one per prompt that changed files
smith undo          # put back the files the latest one changed (run again to go further back)
```

Before the first change in each prompt, the original of every file it touches is saved to a checkpoint in
`~/.local/state/agent-smith/checkpoints/` (`$XDG_STATE_HOME` or `$AGENT_SMITH_STATE_DIR` if set). Undo restores
those originals and deletes files the agent created. Edits you made to those files afterwards are overwritten.

**Commands are covered too.** Before each one smith notes the state of the workspace's files and keeps a private
copy of their contents, and afterwards checkpoints every file the command changed, removed or created. Left
out:

- `.gitignore`d files (build output);
- `.git`;
- `read_deny` paths such as `.env`;
- the content of files over 8 MiB (the command's output says when one can't be restored).

## The audit log

```bash
smith audit         # every tool call agents made here: what was decided, how it ended
smith audit --json  # the raw lines
```

The log (`~/.local/state/agent-smith/audit/<workspace>.jsonl`, private to you) records each tool call's input,
the policy's decision and reason, whether you approved it, and how it ended. File contents, the text of edits,
long strings and values under secret-looking keys (`password`, `token`, `api_key`, `authorization`, `cookie`,
…) are recorded as their length and hash.
