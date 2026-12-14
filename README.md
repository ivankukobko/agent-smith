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
  Cost is tracked for models with a price: current Claude models and `gpt-5.2` have one built in (with their
  cache-read and long-prompt prices, and Claude's 1M context windows); set `input_usd_per_mtok` and
  `output_usd_per_mtok` under a model in `config.toml` for others.
- **One static binary**, no runtime dependencies.

> **Status: Phase 3 (acting safely), in progress.** `smith exec` works on a codebase from the command line, and
> `smith acp` serves the same agent to editors (Zed, Neovim's CodeCompanion, …) over the Agent Client Protocol.
> Tools: `read_file`, `glob`, `grep`, `edit_file` / `write_file` with checkpoints and `smith undo`, `shell`, and
> `todo_write` for the model's to-do list;
> works with any OpenAI-compatible or Anthropic model, under enforced limits. Commands and local MCP servers
> run in an OS sandbox on Linux and macOS; remote MCP servers work over HTTP with OAuth. Run `smith` on its own for the terminal UI. See the roadmap in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

> **Early software, not independently audited.** The sandbox and the policy are tested against escapes, and
> [docs/THREAT_MODEL.md](docs/THREAT_MODEL.md) lists what is and isn't covered. Found something? Report it
> privately, as [SECURITY.md](SECURITY.md) describes.

## Quick start

Install the latest release, a single binary with no runtime dependencies, into `~/.local/bin`
(or `$XDG_BIN_HOME`). On macOS and Linux:

```bash
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/ivankukobko/agent-smith/releases/latest/download/smith-cli-installer.sh | sh
```

On Windows (PowerShell):

```powershell
powershell -ExecutionPolicy Bypass -c "irm https://github.com/ivankukobko/agent-smith/releases/latest/download/smith-cli-installer.ps1 | iex"
```

Builds: macOS (Apple silicon and Intel), Linux (x86_64 and ARM64, static musl) and Windows (x86_64). Each
release lists SHA-256 checksums in `sha256.sum`, signed with the project's
[minisign](https://jedisct1.github.io/minisign/) key (`sha256.sum.minisig`; the public key is in
[release-keys.pub](crates/smith-cli/release-keys.pub)), and GitHub attests how each archive was built: check one
with `minisign -Vm sha256.sum -P <key>` and `sha256sum -c --ignore-missing sha256.sum`, or with
`gh attestation verify smith-cli-<target>.tar.xz --repo ivankukobko/agent-smith`. To install by hand, unpack an archive from the
[releases page](https://github.com/ivankukobko/agent-smith/releases) and put `smith` on your `PATH`. The macOS
binaries aren't notarized yet: the installer's download isn't quarantined, but one downloaded in a browser is, and
needs `xattr -d com.apple.quarantine smith` before macOS will run it.

To update, run `smith update` (`--check` only looks; `--version 0.5.0` installs that release instead). It
replaces the binary the installer put in place, and installs nothing unless the release's `sha256.sum` carries a
valid signature by the release key built into smith, made for that release, and the download matches it. The
signature shows the release was published by whoever holds the project's release key (kept as a secret that
only the release workflow, run for a version tag, can use), not just by anyone who could change the release's
files. No other tools are needed. When the [GitHub CLI](https://cli.github.com) (`gh`) is installed and signed
in, `smith update` also checks the archive's GitHub build attestation, which shows the repository's release
workflow built it; a failed attestation installs nothing either (`--skip-attestation` leaves it out).

Releases made before signing began have no signature: `smith update --skip-signature` installs one with the
attestation checked by `gh` instead, and refuses if `gh` can't check it (adding `--skip-attestation` too installs
with only the checksum checked, which shows nothing about who made the release). A `smith` you built or installed
some other way is left alone. Running sessions and editors keep the old version until they start `smith` again.

`smith doctor` then checks the setup: config, the model and each provider's key (it contacts them; `--offline`
doesn't), the sandbox, MCP server commands and the workspace, with what to do about each problem.

From source, with Rust 1.89 or newer:

```bash
cargo install --locked --git https://github.com/ivankukobko/agent-smith smith-cli
```

**In Docker**, with nothing else installed:

```bash
scripts/install-dev.sh
```

This builds the `agent-smith` image, writes `~/.config/agent-smith-docker/config.toml` (default model: the first
model Ollama lists, or `--model provider/name`; an existing file is kept), and links `~/.local/bin/smith` to
[scripts/smith-docker](scripts/smith-docker). Re-run it after `git pull` to rebuild the image.

The wrapper mounts the current git repository (or the current directory, outside a repository) at the same path
inside the container, starts in the current directory, runs as your user and drops all container capabilities.
Checkpoints for `smith undo` are kept in `~/.local/state/agent-smith-docker`. On macOS the config it writes sets
`sandbox.mode = "container"` (see "When smith itself runs in a container" below), because Docker Desktop's file sharing and the Linux
sandbox don't work together. Ollama on the host is reached
as `host.docker.internal`. `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `OPENROUTER_API_KEY`, `GEMINI_API_KEY`,
`AGENT_SMITH_MODEL` and `AGENT_SMITH_APPROVAL` are passed through when set.

With [Ollama](https://ollama.com) running locally (the `ollama` provider is built in):

```bash
smith --model ollama/qwen3-coder exec "where is the config loaded, and what are the layers?"
```

```bash
echo "list the public API of crates/smith-config" | smith exec --json   # JSON lines: events, then a result
```

Local models need room: Ollama loads models with a small context window by default (4096 tokens), and an agent
fills that in a few tool calls. Start Ollama with a bigger one, e.g. `OLLAMA_CONTEXT_LENGTH=32768 ollama serve`
(or set it in the Ollama app's settings), and tell agent-smith what it is:

```toml
[providers.ollama.models."qwen3-coder"]
context_window = 32768   # what `ollama ps` shows under CONTEXT, not the model's maximum
```

agent-smith keeps every request inside that window: it caps large tool output, and when the conversation grows too
long it replaces the oldest tool output with a short note (the model can call the tool again), telling you when it
does. If even that is not enough, the prompt stops with the `context_window` limit. Without a configured
`context_window` it assumes 32768 for OpenAI-compatible servers. Too high a value is the dangerous direction:
Ollama does not reject an oversized prompt, it silently drops the start of the conversation, question included.

For a server on this machine (LM Studio, Ollama, llama.cpp), agent-smith asks before each prompt what context the
model is actually loaded with and uses that, whatever the config says, with a notice when the two differ. This
matters because a server can reload a model with another context after an idle unload. With LM Studio the notice
says how to load the model again with your configured size, or type `/reload` in the terminal UI: it unloads the
model and loads it again with the model's `context_window` (or `/reload 32768`, `/reload 32k`). That needs LM
Studio 0.4 or later. It waits while a prompt is running on that model, since reloading would cut the prompt off.

**Models without tool calling.** Some local models can't take tools (Ollama answers "does not support tools"),
and some small ones call them unreliably. For an OpenAI-compatible server, agent-smith notices the first kind on
its own: when the server refuses a request because of its tools, it switches that model to a text protocol for the
rest of the session. The tools are described in the system prompt, the model writes
`<tool_call>{"name": "read_file", "arguments": {"path": "src/lib.rs"}}</tool_call>` in its answer, and the
results come back as text. To use the text protocol from the start, for a model whose native calls misbehave:

```toml
[providers.lmstudio.models."google/gemma-4-e4b"]
supports_tools = false
```

The parser is forgiving: a code fence around the call, `parameters` instead of `arguments`, a missing closing tag,
and Gemma's own `<|tool_call>call:name{…}` syntax all work. A call it can't read goes back to the model as an error
that shows the format, so it can try again.

**The Responses API.** OpenAI providers (and OpenAI-compatible servers that serve `/v1/responses`: LM Studio,
vLLM, Ollama) can use OpenAI's newer API instead of Chat Completions. The model's reasoning then comes back as
items smith sends with the next request, so a reasoning model keeps its train of thought across tool calls
(OpenAI's arrives encrypted; nothing is stored on OpenAI's side):

```toml
[providers.openai]
kind = "openai"
api_key = "${env:OPENAI_API_KEY}"
api = "responses"
```

`smith exec` prints the answer on stdout and progress on stderr. Exit codes: `0` finished, `1` error,
`3` a limit was reached, `4` the agent got stuck, `130` cancelled (Ctrl-C). With `--goal` (and optionally
`--until "<command>"`) the prompt is a goal, worked on as `/goal` does below: `0` means it was met, `3` the
rounds ran out, `4` no progress, `5` the agent needs you.
Tools that would need approval are refused in `exec` (there is nobody to ask).

The agent works in one folder, the *workspace*, and can't reach outside it. It is found from where you start
`smith` (or `-C <dir>`): the nearest folder above with `.agent-smith/`, else the nearest with `.git`, else the
current directory. Started outside any project, that can be your whole home directory; `smith` warns when the
workspace is your home directory, a folder above it, or a filesystem root.

The agent changes files with `edit_file` (replace exact text) and `write_file` (create or replace a file). Whether
it may depends on the approval mode: `ask` (the default) asks for each change, which `exec` can't do, so it
refuses them; `auto-edit` and `auto` allow them; `read-only` never does. A file must have been read by the agent
before it can be changed, and a change is refused if the file changed on disk since, so it never overwrites work
it hasn't seen. `.git`, `.agent-smith` and every `read_deny` path are protected, including through symlinks.

```bash
smith --approval auto-edit exec "rename parse_args to parse_cli_args"
smith undo --list   # checkpoints, newest first: one per prompt that changed files
smith undo          # put back the files the latest one changed (run again to go further back)
smith audit         # every tool call agents made here: what was decided, how it ended
```

The audit log (`~/.local/state/agent-smith/audit/<workspace>.jsonl`, private to you) records each tool call's
input, the policy's decision and reason, whether you approved it, and how it ended. File contents, the text of
edits, long strings and values under secret-looking keys (`password`, `token`, `api_key`, `authorization`,
`cookie`, …) are recorded as their length and hash. `smith audit --json` prints the raw lines.

The agent runs commands with `shell` (bash, or `sh`; `cmd` on Windows). Commands get a minimal environment
(`PATH`, `HOME`, locale and toolchain variables, never API keys), no stdin, `CI=1`, `PAGER=cat` and
`GIT_EDITOR=true`, a timeout (120 s by default), and when they finish, time out or are cancelled, everything they
started is stopped. Whether a command runs is decided by the policy:

- the command line is split into its commands (`cargo test 2>&1 | tail && git status` is `cargo test`, `tail`,
  `git status`); each is checked against your `[policy.commands]` rules, and the strictest answer wins;
- a line the parser can't see through (`$(…)`, subshells, here-documents, `sh -c`, `xargs`, `env`, `find -exec`,
  `git -c`) always asks, even in `auto` mode. So does inline code (`python -c`, `node -e`, `perl -ne`, an `awk`
  program that calls `system()`, pipes or prints to a file), setting a variable that changes what runs
  (`export PATH=…`, `LD_PRELOAD`, `GIT_*`, `NODE_OPTIONS`), and a program that runs the command somewhere the
  sandbox doesn't reach (`docker`, `ssh`, `osascript`). Scripts run like any other program: `python3 -m pytest`
  and `node build.js` are decided like `npm test`;
- files named in redirects or as arguments are checked against `read_deny` and `write_deny`, so `cat .env` or
  `echo x > .git/hooks/pre-commit` are refused outright;
- otherwise the approval mode decides: `auto` runs commands without asking, but only where a sandbox is active.

On Linux (Landlock + seccomp; kernel 5.13+, also inside Docker, but not for a project on Docker Desktop's file
sharing, which Landlock can't see into: smith then warns and asks, see `sandbox.mode = "container"` below) and
macOS (Seatbelt), every command runs in a
sandbox: it can write only in the workspace, temp directories and build caches, can't read `~/.ssh`, `~/.aws`
and the other `read_deny` paths, has no network, and can't see the agent's environment. macOS also keeps it out of
`.env` files and `.git/hooks` inside the workspace. Linux can't deny those (Landlock can only grant access), so
there smith puts `.git/hooks`, `.git/config` and `.agent-smith` back after each command that changed them, and
tells the model; `.env` stays readable (see [docs/THREAT_MODEL.md](docs/THREAT_MODEL.md)). Commands also run
under resource limits (`[sandbox.limits]`: process count, file size, and optionally memory and CPU time), so a
fork bomb or a runaway write stops there.
On macOS a command also can't reach other programs' services (the keychain, the pasteboard, opening apps, the
preferences daemon, so `defaults write` changes nothing); with `network = true` it may ask the system whether a
server's certificate is trusted. Neither sandbox lets commands write to your terminal (`/dev/tty`).
Where there is no sandbox (Windows, old kernels), commands always ask unless an allow rule matches.

Without the network, localhost depends on the system. On Linux each command gets a private localhost of its own
where unprivileged user namespaces are allowed, so tests can start a server and reach it, while servers on your
machine's localhost stay out of reach. Docker's default profile and Ubuntu's AppArmor restriction don't allow
them; commands there get no localhost at all. macOS has a single localhost for everything, so it is closed unless
you set `sandbox.allow_localhost = true`. That lets commands reach every service listening on localhost too
(local model servers, databases, other agents' servers), so turn it on only if you need it; a project can't turn
it on. `smith sandbox` and `smith doctor` say which you have.

When the sandbox is in the way of something you need (`git init`, a tool that must reach the network), the model
can ask to run that one command outside it, saying why. That always asks you, in every approval mode, `auto`
included: the prompt says "outside the sandbox" and shows the model's reason. "Always" covers only the same
program and subcommand outside the sandbox, for the session. Deny rules and `read_deny` / `write_deny` still
apply, and read-only mode refuses. Approved, the command runs with your full permissions (no file or network
limits, no resource limits), still with the reduced environment, the timeout and the audit log.
`sandbox.allow_unsandboxed = false` turns this off; a project can only turn it off. New repositories don't need
it: the `git_init` tool creates one itself (no hooks, no template), approved like an edit.

Tool output is checked for secrets before the model sees it: API keys and tokens in known formats (GitHub,
OpenAI, Anthropic, AWS, Slack, Stripe, …), private keys, and the values of smith's own secret environment
variables become `[redacted: …]`, also in the audit log. It is best effort; `policy.redact_secrets = false`
turns it off.

When smith itself runs in a container (the Docker wrapper above), `sandbox.mode = "container"` makes the container
the sandbox: smith adds no file rules, so commands can use whatever is mounted into it, and they still get no
network, a scrubbed environment, and no way to read smith's process (where the API keys are) or signal it. Use it
on Docker Desktop, where the OS sandbox can't work with the project's files. What is mounted is what's at stake:
in the wrapper that is the project, the checkpoint and session directory, and (in the interactive UI and
`smith trust`) the config directory, so a command could change your config or trusted projects for later runs.
smith refuses this mode outside a container.

```bash
smith sandbox                                   # what commands may do here
smith sandbox run -- cat ~/.ssh/id_ed25519      # try something in it: Operation not permitted
```

```toml
[sandbox]
network = true                     # let commands use the network (package installs, git fetch)
writable_roots = ["~/go/pkg/mod"]  # more writable directories
```

```toml
[policy.commands]
allow = [["cargo", "test"], ["cargo", "check"], ["git", "status"], ["git", "diff"]]
deny = [["git", "push"], ["rm", "-rf"]]
```

Allow rules match only their exact prefix (`git -C ../other status` asks). Deny and ask rules match however the
command is spelled: `git -C . push`, `git --no-pager push` and `rm -r -f`, `rm -fr` or `rm -R --force` are all
caught by the rules above.

In an editor, "Always allow" covers the program and its subcommand for the session (`cargo test`, not all of
`cargo`), and is not offered for lines that can't be checked, that matched an `ask` rule, that write a file
through a redirect, that run `rm`, `mv`, `cp`, `ln`, `chmod`, `tee` and the like, or whose program comes with
options instead of a subcommand (`git --no-pager log`; simple read-only tools such as `ls -la` excepted). For
web pages it covers the one host.

Before the first change in each prompt, the original of every file it touches is saved to a checkpoint in
`~/.local/state/agent-smith/checkpoints/` (`$XDG_STATE_HOME` or `$AGENT_SMITH_STATE_DIR` if set). Undo restores
those originals and deletes files the agent created; edits you made to those files afterwards are overwritten. Commands are covered too: before each one smith notes the state of the
workspace's files and keeps a private copy of their contents, and afterwards checkpoints every file the command
changed, removed or created. Left out: `.gitignore`d files (build output), `.git`, `read_deny` paths such as
`.env`, and the content of files over 8 MiB (the command's output says when one can't be restored).

## Terminal UI

Run `smith` with no command, in your project:

```bash
smith                          # or: smith --model ollama/qwen3-coder --approval auto-edit
```

The model's answer streams into the transcript as rendered Markdown (headings, emphasis, code blocks, lists,
quotes, links and tables), with each tool call and the first lines of its output. When a
call needs approval a popup shows what it is and why, and for file edits the diff: `y` allows it, `n` denies it,
`a` (when offered) allows that command or tool for the rest of the session, and `v` shows a long diff in full.
Edits show their diff in the transcript too.

| Key | |
|---|---|
| Enter / Alt+Enter | send / new line (pasted text keeps its newlines); while a prompt runs, Enter queues the next |
| `/` | list the commands with what each does (Enter runs one, Tab completes it to add an argument) |
| `@` | complete a workspace file path (fuzzy; Tab or Enter takes it, Esc closes) |
| Ctrl+C | cancel the running prompt; when idle, clear the input, then quit |
| Shift+Tab | switch mode: ask → auto-edit → auto → plan |
| Up / Down | earlier prompts |
| PageUp / PageDown, Shift+↑ / ↓, mouse wheel | scroll the transcript (on a Mac without PageUp: Fn+↑ in iTerm2, Shift+Fn+↑ in Terminal.app) |
| Ctrl+O | the latest tool call in full: its diff and whole output (Esc closes) |
| F2 or `/panel` | show or hide the side panel (on a Mac laptop: Fn+F2) |
| Ctrl+N | open another chat on the same workspace |
| Alt+1…9, Alt+← / →, a click on its tab | switch chats (or `/chat <n>`, for terminals where Option isn't Meta) |

smith takes the mouse for wheel scrolling, so to select text hold Option while dragging (iTerm2), Fn
(Terminal.app) or Shift (most other terminals).

**Plan mode** (Shift+Tab, or `/mode plan`): the agent only reads, then ends its answer with a numbered plan.
When it finishes, smith asks whether to carry the plan out, in auto-edit or ask mode, or to keep planning.
`/mode` lists the modes; `/mode read-only` is there too.

Commands: `/model` picks another model (Enter: for this session; `s`: also make it the default), or
`/model provider/name`; `/effort` sets how hard the model thinks for this chat (`off`, `low`, `medium`,
`high`, or `default` for the model's own; to keep one, set `effort` under the model in `config.toml`). Each
provider gets its own option: `reasoning_effort` for OpenAI, Ollama, LM Studio, vLLM and Gemini (`off` is
`"none"`); for Claude 4.6 and later, adaptive thinking with `output_config.effort` (these models can't switch
thinking off, so `off` asks for `low`), and for older Claude models a thinking budget (none for `off` or
`default`). Claude's reasoning goes back to it with each turn, so it keeps its train of thought across tool
calls; smith drops it when that would be refused (another model, a changed system prompt or tool list, or old
messages trimmed to fit), and if the API refuses it anyway, sends the request again without it. `off` helps most with small local models: the answer starts sooner and leaves more context for the
work. `/diff` shows the workspace's uncommitted changes (`git diff` against `HEAD`, plus
untracked files); `/undo` reverts the files the last prompt changed; `/rewind` goes back to before an
earlier prompt (pick it, then whether the conversation, the files the agent changed since, or both go back;
the prompt returns to the input to edit and send again); `/new` (or `/clear`) starts a new conversation;
`/resume` picks up a saved one; `/goal` keeps the agent working until a goal is met (below); your own commands (below); `/help`; `/quit`. `/model` lists the models in your config, what local Ollama and LM Studio servers have (and
whether each is loaded, with how much context), and Anthropic's models when `ANTHROPIC_API_KEY` is set.

**Goal mode.** `/goal <what to achieve> [--until "<command>"]` keeps prompting the agent until the goal is met,
for work a model tends to stop halfway through. After each round smith checks: the `--until` command must
succeed (exit code 0), the agent's to-do list must be finished, and without a command the agent must end with
`GOAL: DONE`. If not, the next round's prompt says why (the command's failing output, the open items). It
stops when the goal is met, when the agent ends with `GOAL: BLOCKED: <why>` (it needs you), after 3 rounds
with no progress (no successful edit or command, the same check result, the same to-do list), after
`limits.max_goal_rounds` (20), on any other limit, or on Esc / `/goal stop`. The `--until` command runs in the
sandbox like the agent's commands, without asking (you typed it), and is written to the audit log. Each round
is a prompt, so `/rewind` works (the first one brings `/goal …` back), and in ask mode each edit and command
still waits for you: use auto-edit or auto to let it run. `/goal` alone shows where it stands; the status line
shows the round and the side panel the goal. Editors get it as a `/goal` command over ACP.

**Custom commands.** A Markdown file in `.agent-smith/commands/` (the project's, shared with your team) or in
`commands/` of your config directory (`~/.config/agent-smith/commands/`, yours in every project) becomes a slash
command named after the file; a subdirectory makes a namespace (`git/commit.md` is `/git:commit`). The file's
text is the prompt: `$ARGUMENTS` stands for everything typed after the name and `$1`…`$9` for the separate
arguments (quotes group words); without them, what you type is added at the end.

```markdown
---
description: Check a file against our checklist
argument-hint: <file>
---
Check $1 against CHECKLIST.md. List problems by severity; don't edit anything.
```

Saved as `checklist.md`, `/checklist src/main.rs` sends that prompt. Commands show in the `/` popup (marked
"project", "yours" or "built in") and in `/help`, and new files appear without restarting. A project's command wins
over yours of the same name; a file named like one of the app's own commands (`/model`, `/goal`, …) is skipped with
a notice. They work in `smith exec "/checklist src/main.rs"` (also with `--goal`) and in editors over ACP. A
command is only a prompt: what the agent does with it is approved like anything else, and a project's commands
deserve the same trust as its `AGENTS.md`.

Two come built in, and a file of the same name replaces them: **`/init`** writes an `AGENTS.md` for the project
from what the agent finds in it (or improves the one there), and **`/review`** reviews your uncommitted changes, or
the file, commit or range you name (`/review main..HEAD`), reporting problems by severity without editing
anything.

**Skills.** A skill is a folder with a `SKILL.md` (the Agent Skills format) holding instructions, and
optionally scripts or reference files, for a kind of task. The agent sees each skill's name and description and
loads the instructions only when a task matches (or when you say "use the release skill"), so unused skills cost
little context. Put the project's in `.agent-smith/skills/<name>/`, your own in `<config dir>/skills/<name>/`;
a project skill replaces one of yours with the same name. Skills are read again at every prompt. Loading a skill
is a tool call like any other: the policy (`read_deny` included) decides on it and the audit log records it. Files
inside a skill folder are read without following symlinks; your own skill folders may themselves be symlinks.

```markdown
---
name: release
description: How to cut a release of this project
---
1. Bump the version in Cargo.toml and run `cargo check`.
2. Add the changes to CHANGELOG.md (see `template.md` in this skill).
```

**Web pages.** The agent can read a web page (docs, an issue, an API reference) with its `web_fetch` tool:
HTML comes back as Markdown, without scripts, navigation and footers, with the page title on top; long pages
come in parts. Each fetch asks first, in every mode (not at all in `read-only`), unless you allow the domain:

```toml
[policy.web]
allow = ["docs.rs", "rust-lang.org"]   # fetch without asking; subdomains included
deny = ["pastebin.com"]               # never; "*" turns web_fetch off
```

A project can add `deny` entries, but its `allow` entries are ignored. Host names that point to private or
local addresses aren't reached (`localhost` and an IP address written in the URL are, after you approve them).
A redirect to another host, another port or from https to http isn't followed: the agent gets the new URL and
fetches it as a new call. Behind a proxy (`HTTPS_PROXY`, `HTTP_PROXY`, `ALL_PROXY`, `NO_PROXY`), pages are fetched
through it; host names are still resolved and checked here first (one with any private address is refused), but
one that only the proxy can resolve is left to it. `localhost` isn't fetched through a proxy on another machine,
where it would mean that machine. `web_fetch` uses only these variables, not the proxy in the macOS or Windows
system settings.

**Subagents.** The agent can hand a self-contained task ("find where X is handled", a well-defined change) to
a helper with a fresh context, through its `subagent` tool: the helper has the same tools, rules and approvals
(but can't start helpers itself), and only its final report comes back, so the main conversation stays small.
Its tool calls show in the conversation under the task's name, its edits count as the prompt's (so `/undo` and
`/rewind` cover them), and its tokens and calls count towards the session's limits. Turn it off with
`subagents = false`.

**Hooks.** Commands you configure run at points of the agent's work, in the command sandbox, without asking
(you wrote them), shown in the conversation and recorded in the audit log:

```toml
[[hooks]]
event = "after_edit"              # after the agent changes files; {files} is them, quoted
command = "rustfmt --edition 2024 {files}"
paths = ["*.rs"]                  # only for these files (optional)

[[hooks]]
event = "before_command"          # before an approved agent command; {command} is it. Failing blocks it
command = "./scripts/allowed.sh {command}"

[[hooks]]
event = "prompt_end"              # when the agent says it's done. Failing sends it back to work
command = "cargo test -q"
```

A failing hook's output goes to the model: with the edit's result, as why the command was blocked, or as what
to fix before finishing (`prompt_end` does that at most 3 times a prompt). When an `after_edit` hook changes a
file, the model is told to read it again. A project's hooks run only once you trust the workspace.
`before_command` runs once the policy (and you, if it asks) let the command through, so a refused command never
reaches it. On Windows `{command}` and `{files}` can't carry `"`, `%`, `!` or line breaks (cmd.exe expands
`%VAR%` even inside quotes): a command containing one is blocked by a `before_command` hook that uses
`{command}`, and an `after_edit` hook using `{files}` is skipped for such a file name.

**Compacting.** `/compact` replaces the conversation with the model's summary of it (what you asked, what was
done, where things stand, what's next), freeing the context window for more work; `/compact the API design` says
what to keep especially. The to-do list stays; prompts before it can't be rewound to. It also happens on its
own before a prompt when the conversation would fill 80% of the window, for models not on your machine: a local
model can take minutes to summarize a full window, so for those smith drops old tool output instead. Set
`[compaction]` `auto` (`remote`, `always`, `never`) and `at_percent` (10 to 95) in your config. Editors get `/compact` too.

**Notifications.** When a prompt finishes or an approval is waiting while the terminal isn't in front, smith
tells you: a desktop notification in iTerm2, WezTerm, Ghostty and kitty, the terminal bell elsewhere (and inside
tmux or screen). Terminals that don't report focus get one only after prompts of 20 seconds or more. Set
`[notifications]` `when` (`unfocused`, `always`, `never`) and `method` (`auto`, `desktop`, `bell`) in your config.

**The side panel** (F2 or `/panel`, in windows at least 100 columns wide) starts with the model's to-do list
when it keeps one for multi-step work (▶ in progress, ○ to do, ✓ done; with the panel hidden, the status line
shows "to-do 2/5 done"). The list belongs to the chat's conversation: each chat has its own, and resuming or
rewinding a conversation brings back its list. Editors get it as an ACP plan. Then the panel lists the chats (● working, ? waiting
for you) and this workspace's recent saved conversations: click a chat to switch to it, or a saved one to
open it in a new chat. A conversation is only ever open in one chat; `/resume` of one that's open switches to
that chat. Below that it shows the model and how fast it
answered the last request (tokens a second, and the wait for the first one), how full its context is, and,
for a model on LM Studio, Ollama or llama.cpp on this machine, what that server has loaded: size,
quantization, the context it was loaded with (flagged when your config says otherwise) and when it unloads.
Below that: CPU, memory and GPU use with a short history (the GPU from `ioreg` on macOS, `nvidia-smi` or
the AMD driver on Linux). It refreshes every 2 seconds, and only while shown. Servers are only asked when
they're on a loopback address.

**Files and commands.** `@path` in a prompt attaches that file's contents (up to 100 KB each), and the agent
counts it as read, so it can edit it straight away; files `read_deny` covers aren't listed or attached.
`@shot.png` (PNG, JPEG, GIF or WebP, up to 3.75 MB) attaches an image for models that take them; it can be
anywhere by an absolute or `~/` path, `@"…"` quotes a path with spaces, and dragging an image file into the
terminal types its mention for you. Editors attach images over ACP too. Old images are the first thing dropped
when the context window fills up.
`!command` runs a command in your own shell in the workspace, like a terminal would (no approval and no
sandbox, since you typed it; Ctrl+C stops it), shows its output, and gives it to the model with your next
prompt. Prompts sent while one is running wait their turn; if that one fails or is cancelled, they come back
to the input. The status line shows how full the model's context is (yellow from 60%, red from 85%).

**Several chats.** Ctrl+N (or `/chat new [name]`) opens another chat on the same workspace, with the same
model and mode; a tab bar lists them, marking the ones working (●) or waiting for an approval (?). Each has
its own conversation, saved separately. Chats read freely, but only one changes the workspace at a time: the
first prompt to edit a file or run a command holds the workspace until it finishes, and another chat's edit
waits for it (and says so). `/chat` lists the chats, `/chat close` closes this one. `/undo` reverts the latest
prompt's changes, from whichever chat made them.

**Chats in their own worktree.** To have two chats change files at the same time, `/worktree new [name]` opens a
chat in a new git worktree: a separate checkout of the repository, on a new branch `smith/<name>` from the
current commit (uncommitted changes in your checkout aren't in it), kept under the state directory
(`~/.local/state/agent-smith/worktrees/`). That chat has its own sandbox, checkpoints and audit log, and never
waits for the others. Its agent can't commit (the repository's `.git` is outside its sandbox); you do:

- `/worktree` shows where the chat works and what it changed (in the main checkout: smith's worktrees of the
  repository);
- `/worktree commit [message]` commits everything in the worktree to its branch; merge it from your checkout
  (`git merge smith/<name>`) when you're happy with it;
- `/worktree remove` deletes the worktree and closes the chat, keeping the branch (`--force` even with
  uncommitted changes).

Quitting smith leaves worktrees as they are: `cd` into one and run `smith --continue` to carry on there. A
trusted project config is trusted in its worktrees too, as long as it's the same file.

**Saved conversations.** Each conversation is saved after every prompt, under the state directory
(`~/.local/state/agent-smith/sessions/`, one folder per workspace). `/resume` lists this workspace's, newest
first (editor chats over ACP too); `smith --continue` (`-c`) starts with the latest and `smith --resume <id>` with a given one. Resuming
brings back the messages, not the files: they stay as they are now. The files hold whatever the model read, so
they are readable only by you (0600) and only the newest 50 per workspace are kept; `[sessions] save = false`
turns saving off and `keep` changes the number.

**First run.** With no model set up, `smith` finds what you have (the same list) and asks which to use. It shows
the user config it would write (`default_model`, the provider if new, and the context window a local server
reports) and saves it only when you confirm; your comments in an existing file are kept. API keys are written as
`${env:…}` references, never as values.

**Untrusted projects.** When a project's `.agent-smith/config.toml` sets things an untrusted project can't (allow
rules, MCP servers…), `smith` shows the file and asks before the chat starts: trust it (the same as `smith
trust`: pinned to the file's contents, and asked again when it changes), or start without those settings.

## Editors (ACP)

`smith acp` speaks the [Agent Client Protocol](https://agentclientprotocol.com) (v1) on stdin/stdout. The editor
starts it, opens a session per chat, and shows tool calls, streamed answers and permission prompts in its own UI.
Each session loads config for the editor's project directory, so project config and `smith trust` apply as in the
terminal. Diagnostics go to stderr (the editor's agent log); stdout carries only protocol messages.

Use the full path to `smith` (GUI editors often don't see your shell's `PATH`). With the Docker wrapper that's
`~/.local/bin/smith`; it mounts the git repository of the directory the editor starts it in.

**Zed** — Agent Settings → External Agents → Add Custom Agent, or in `settings.json`:

```json
{
  "agent_servers": {
    "agent-smith": {
      "type": "custom",
      "command": "/Users/you/.local/bin/smith",
      "args": ["acp"],
      "env": {}
    }
  }
}
```

Start a thread from the Agent Panel's new-thread menu. `dev: open acp logs` shows the raw messages.

**Neovim ([CodeCompanion](https://github.com/olimorris/codecompanion.nvim))**:

```lua
require("codecompanion").setup({
  adapters = {
    acp = {
      smith = function()
        return require("codecompanion.adapters").extend("opencode", {
          name = "smith",
          formatted_name = "Agent Smith",
          commands = { default = { vim.fn.expand("~/.local/bin/smith"), "acp" } },
        })
      end,
    },
  },
  interactions = { chat = { adapter = "smith" } },
})
```

What works today: streamed answers and thinking, tool calls with titles, kinds and file locations, edits as diffs
(the editor draws them from the whole file before and after), how full the context is (and the cost, for priced
models) for the editor's meter, permission requests (allow once / always allow for the session / reject),
`session/cancel` (a prompt sent right after a cancel waits for it), images and attached files, and limit/stuck
stop reasons shown to the user.

Chats are saved as in the terminal UI (below), titled by their first prompt: the editor's history lists them
(`session/list`), reopens one with its messages shown again (`session/load`) or without (`session/resume`), and
deletes it (`session/delete`). The terminal UI's `/resume` finds editor chats too, and the other way round.

When the editor offers them, files go through it: `read_file`, `edit_file` and `write_file` see and change the
editor's buffers, unsaved changes included, instead of the file behind its back. Paths are still checked by
smith first. Commands run in the editor's terminal and show there live, still inside the sandbox and with the
same clean environment (smith starts them as `env -i … <sandbox> bash -c …`).

The editor's pickers switch the mode (ask, auto-edit, auto, plan, read-only), the model (the ones `/model` would
list: configured providers and what local servers have) and the effort, as ACP config options
(`session/set_config_option`; the mode also through `session/set_mode` for editors without them). A change made
while a prompt runs takes effect when it ends.

## MCP servers

Local [MCP](https://modelcontextprotocol.io) servers add tools. They start with each session, **inside the same
sandbox as commands** (no network unless you allow it, no access to `read_deny` paths), with the command
environment plus the variables you give them:

```toml
[mcp_servers.github]
command = "github-mcp-server"
args = ["stdio"]
env = { GITHUB_PERSONAL_ACCESS_TOKEN = "${env:GITHUB_TOKEN}" }
network = true            # it calls api.github.com
```

Their tools are offered as `server__tool` (`github__get_issue`), so they can't pose as built-in tools, and they
are approved like commands: asked in `ask` and `auto-edit` mode, run without asking in `auto` mode when sandboxed.
The first time a server is used, the name, description and input schema of each tool are pinned. If a server
later changes them (a description rewritten to instruct the model), those tools are withheld until you accept:

```bash
smith mcp list            # each server's tools; changed ones are marked
smith mcp pin github      # accept github's current tools
```

### Remote servers

Remote servers speak streamable HTTP. Give them a `url` instead of a `command`, and either headers with an API key
or nothing, and sign in:

```toml
[mcp_servers.tracker]
url = "https://mcp.tracker.example/mcp"
headers = { Authorization = "Bearer ${env:TRACKER_TOKEN}" }   # a reference, never the key itself

[mcp_servers.docs]
url = "https://mcp.docs.example/mcp"   # signs in with OAuth
```

```bash
smith mcp login docs      # opens the browser; tokens go to <state dir>/mcp-auth.json (yours only)
smith mcp logout docs
```

The sign-in discovers the server's authorization server, registers smith as a client (or uses
`oauth = { client_id = "…" }`), and uses PKCE. Tokens are kept for that server name and URL only, and refreshed
when they expire. Remote servers run outside the sandbox and every call sends its arguments to them, so their tools
**ask before each call in every mode**. To let one server's tools run without asking in `auto` mode, set
`auto_approve = true` on it. Their tool descriptions are pinned like local ones. URLs must be `https://`
(`http://` only on this machine), and redirects aren't followed. A server on the internet can't send the sign-in
anywhere on your own network: the addresses its metadata names must be public. A server on your network may use
an authorization server there too.

### Many tools, and servers from your editor

When servers offer more than 30 tools, their schemas aren't sent with every request: the model gets a
`tool_search` tool that finds MCP tools by keyword and loads them for the rest of the session. Change this in
`[mcp]` (`tool_loading = "auto" | "eager" | "lazy"`, `lazy_over = 30`).

Editors that pass their own MCP servers over ACP (Zed's context servers, for example) get them started too: local
ones sandboxed **without network**, remote ones asking before each call, all pinned like configured servers. A
server you configured under the same name wins; to give an editor's server network access, configure it in smith
with `network = true`. Turn this off with `[mcp] editor_servers = false`.

MCP servers in a project's `.agent-smith/config.toml` are ignored until you `smith trust` the workspace.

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
  `"keyring:anthropic"`. A `keyring:` reference reads the OS credential store (macOS Keychain, Windows Credential
  Manager, the Secret Service on Linux: GNOME Keyring or KWallet), service `agent-smith`. Put a key there with
  `smith secret set anthropic`, which asks for it without echo or reads it from a pipe
  (`op read op://dev/anthropic/key | smith secret set anthropic`); `smith secret check anthropic` and `smith secret
  delete anthropic` do the rest. On Linux, `secret-tool store --label=x service agent-smith username anthropic`
  works too. Sandboxed commands can't reach the keyring: the sandbox blocks the Keychain's services on macOS and
  D-Bus sockets on Linux.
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

`scripts/install-dev.sh` builds the runtime image (`agent-smith`, the `runtime` stage of the same Dockerfile) and
installs the `smith` wrapper; see [Quick start](#quick-start). Overrides: `AGENT_SMITH_IMAGE`,
`AGENT_SMITH_DOCKER_CONFIG`, `AGENT_SMITH_BIN_DIR`, `OLLAMA_HOST_URL` (default `http://localhost:11434`; used to
list models and, with `localhost` swapped for `host.docker.internal`, as the container's Ollama endpoint).

On macOS, Docker has no Metal GPU access, so Ollama in the container is CPU-only. For real use, run Ollama natively.

Tests need no network or API keys: the agent loop runs against a scripted model (`smith_providers::mock`), and the
provider adapters against a fake HTTP server (`smith-testkit`) replaying SSE in each API's wire format: streams
written from the APIs' documentation, and streams recorded from LM Studio (`scripts/record-fixtures.sh` records
them again).

### Evals

`smith eval` runs the small tasks in [`evals/`](evals/) against a model and checks each result, to compare models
or see whether a prompt or tool change helped. Each run works in a fresh temporary git repository; `--repeat N`
runs each task N times, `--json` prints a line per run, and `--keep` leaves the workspaces for a look:

```bash
smith --model lmstudio/google/gemma-4-e4b eval --repeat 3
```

A task is a directory with `task.toml` (the `prompt`, and a `check` command that passes by exiting 0) and its
starting files in `files/`; see [evals/README.md](evals/README.md). Tasks run in auto mode unless they set
`approval`. They spend tokens like any prompt, so mind the cost on a paid API.

## License

[MIT](LICENSE).
