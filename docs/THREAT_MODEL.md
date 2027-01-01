# Threat model

"The agent cannot damage the machine or leak secrets even if the model tries" is not a property any agent can promise.
This document states what agent-smith **does** guarantee, per platform and per mode, and what it does not.

## Assets

1. The user's files outside the workspace (home directory, other repos, system files).
2. Secrets: provider API keys, SSH keys, cloud credentials (`~/.aws`, `~/.config/gcloud`, `~/.kube`),
   `gh`/git credential helpers, `.env` files, OS keychains, browser profiles.
3. The workspace itself (it can be damaged, but it must be recoverable).
4. The machine's availability (CPU, memory, disk, processes).
5. The user's money (API spend).

## Adversaries

| Adversary | How it acts |
|---|---|
| **Prompt injection** (the main one) | Instructions hidden in files, READMEs, issues, web pages, dependency source, tool output, MCP tool descriptions. The model obeys them. |
| **Malicious repository** | A cloned repo ships `.agent-smith/config.toml`, `AGENTS.md`, git hooks, build scripts, test files designed to run when the agent "just runs the tests". |
| **Malicious or compromised MCP server** | Arbitrary code running as the user; can also change its tool descriptions after approval ("rug pull") or shadow another server's tool names. |
| **Confused or looping model** | No malice: deletes the wrong directory, runs `rm -rf` on a bad path, loops forever burning tokens. |
| **Compromised dependency of agent-smith** | Supply chain. |

Out of scope: a user who deliberately disables protections; root/admin compromise of the host; kernel sandbox escapes
(we rely on the OS sandbox being correct); side channels.

## The lethal trifecta

Exfiltration needs three things at once: access to private data, exposure to untrusted content, and a channel to send
data out. An agent working on real code always has the first two. agent-smith therefore **removes the third by
default**: sandboxed commands have no network, `web_fetch` and `web_search` ask before each request unless the user
allowed the domain (the `open` level, which the user sets per workspace, gives this up and says so), network-capable MCP servers are behind policy, and secrets are kept out of the sandbox entirely.

## Controls

| Control | What it stops | Where |
|---|---|---|
| Single policy choke point: each tool describes its call (kind, resolved paths, commands) and `Policy::authorize` decides on all of it | Tools bypassing rules | all OSes |
| Allow/deny/ask rules on **parsed argv**; deny beats allow; deny and ask rules match what the command means (global options such as `git -C x`, `cargo +nightly`, `kubectl -n x` skipped; flags bundled, split, reordered or long: `rm -r -f`, `rm -R --force` match `rm -rf`), allow rules only their exact prefix; compound commands (`&&`, pipes, redirects, `-c`, `eval`), inline code (`python -c`, `node -e`, risky `awk`), `export` of `PATH`/`LD_*`/`GIT_*`-like variables, → ask; programs that act outside the sandbox (`docker`, `ssh`, `sudo`) → ask at every level | Accidental auto-approval | all OSes |
| **Trust levels** (`relaxed`, `open`) are kept in the user's config, for one exact folder, never taken from a project's config even when trusted; the home directory and above are refused. They loosen things only in auto mode with an active sandbox: `relaxed` leaves unreadable lines to the sandbox while commands have no network, `open` adds the network and `web_fetch` without asking (not for localhost or IP addresses). `allow_outside` (user config only) lets exact commands leave the sandbox: same program name as written, no variables, redirects or unreadable parts. The audit log records the level | A repository raising its own trust; a level reaching a fresh clone; `./gh` posing as `gh` outside the sandbox | Linux, macOS (elsewhere there is no sandbox, so commands keep asking) |
| **Project config can only narrow** until the workspace is trusted; trust pinned to the file hash | Malicious repo widening permissions, adding MCP servers, redirecting `base_url` to steal API keys | all OSes |
| Secrets only as references (`${env:X}`, `keyring:x`); config with a literal `api_key` is rejected. A key pasted at first run goes to the OS keyring; to list models, keys are sent only to the provider's own API, never to a `base_url` from a config, without following redirects. A provider the user adds with `/provider add` is asked at the address they typed | Secrets in dotfiles, transcripts, screenshots; keys sent to a server a config names | all OSes |
| `api_key_command` (a program that prints a provider's key) runs outside the sandbox and not through the policy, as the exception to "one choke point": it needs the user's sign-ins and the network. Only the user's or the system's config can name it (it is taken out of every project's, trusted or not), and nothing from the model reaches it. No shell, a bare program name or a full path only, started in the home folder rather than the workspace, 60 s at most; what it prints is never shown or logged, and is kept in memory only. If it fails, the request fails | A cloned repo or a prompt injection running a program as the user through the provider settings | all OSes |
| A provider's `headers` take secrets only as references, can't replace the key's header or the ones smith sets, and come from the same layers as the provider: an untrusted project's `providers` are ignored. Keys and headers aren't sent on after a redirect | Secrets in dotfiles; a repository sending the user's keys to its own server | all OSes |
| `smith skills add` copies a skill from a public repository after showing its `SKILL.md` and list of files. git runs hardened (`hardgit`) with only `https` and `file` allowed, no password or key, and nothing checked out: files are read from git's store by object id, so what is shown is what is written. Links, submodules and paths that leave the folder are refused or left out, sizes are limited, characters that hide or reorder text are spelled out, and an existing skill is never replaced. The model can't start it | A skill repository running code at install, writing outside the skills folder, or hiding instructions from the reader | all OSes |
| OS sandbox: write only to workspace + temp, deny reads of secret paths, **no network**, no `/dev/tty`; on macOS only a few system Mach services (no keychain, pasteboard, LaunchServices, preferences daemon; certificate trust only with the network on) | Damage outside workspace, exfiltration via commands | Linux (Landlock + seccomp), macOS (Seatbelt) |
| Environment allowlist for commands (`PATH`, `HOME`, locale, toolchain and proxy variables; never provider keys or tokens); closed stdin; process group killed on exit, timeout and cancellation | Keys leaking via `env`; commands waiting for input; background processes outliving the call | all OSes (process groups: Unix; Windows: `taskkill /T`) |
| Command lines parsed into simple commands; opaque lines (`$(…)`, subshells, here-documents, `sh -c`, `xargs`, `env`, `find -exec`, `git -c`) ask unless the workspace's level leaves them to the sandbox; redirect targets and file arguments checked against path rules | Auto-approving a line whose real effect can't be seen; `cat .env`, `> .git/hooks/x` | all OSes |
| Capability-based file access (`cap-std` / `openat2 RESOLVE_BENEATH`) for built-in tools; `read_deny` checked on the path as given and after resolving symlinks; only regular files are read | `..`, symlink, junction and TOCTOU escapes; `notes.txt -> .env`; FIFOs that block | all OSes |
| Workspace checkpoints: the original of every file an edit tool or a command changes, removes or creates is saved per prompt, outside the workspace (for commands: files not ignored by `.gitignore`, not `read_deny`, up to 8 MiB each, from a private cache of file contents taken before each command, read without following symlinks, so a link swapped in never copies a file from outside to where a command can read it); `smith undo`, `/undo` and `/rewind` restore them | Damage inside the workspace by the agent | all OSes |
| Edit tools: `write_deny` (default `.git`, `.agent-smith` and everything in `read_deny`) checked on the path and on where symlinks lead; no change to a file the agent hasn't read or that changed since; atomic replace keeping permissions | Planting git hooks or `core.fsmonitor`, editing its own config, clobbering the user's concurrent edits | all OSes |
| Resource limits (`[sandbox.limits]`): process count over the user's current one (default +4096), file size (4 GiB), opt-in memory and CPU time per process; set by the sandbox helper with `setrlimit` before the command starts, so it can't raise them. Timeouts, process-tree kill | Fork bombs, runaway processes, disk-filling files, hangs | Linux, macOS (memory: Linux only); container backend: `--pids-limit` |
| Edit tools ask in every mode, showing the change, before writing settings with which an editor or another coding agent runs commands (`smith_util::OTHER_PROGRAMS_SETTINGS`), and refuse a link that leads to one | The agent leaving its sandbox through another program's hooks, tasks or MCP servers | all OSes |
| Session limits (turns, tool calls, tokens, cost, time), stuck detection | Runaway spend, loops | all OSes |
| The TUI's side panel asks only the current model's server, and only on a loopback address (no proxy); it runs `/usr/sbin/ioreg` on macOS and `nvidia-smi` from `PATH` elsewhere, with fixed arguments, and only while shown | Resource monitoring reaching the network or running model-chosen commands | all OSes |
| Worktree chats (`/worktree new`) live outside the workspace, under the state directory, with the worktree as their only writable root, so the repository's `.git` (objects, refs, hooks, config) is out of their reach and they can't commit. `/worktree commit` and `remove` run git as the user but through the git directory recorded when the worktree was made, not the worktree's `.git` file (which the agent can rewrite to point at a config of its own), with hooks, fsmonitor and ssh off; clean filters from the repository's or the worktree's config are turned off, so `git add -A` there runs only the user's and the system's (such as Git LFS) | A worktree chat changing the main checkout or the repository; a planted `.git` file making smith run code | Linux, macOS |
| Chats in other projects (`/open`, `/worktree new --repo`) and sessions the agent starts (`spawn_session`) are built like `smith` started in that folder: its own config, trust, policy, sandbox and audit log, so nothing the opening chat was allowed carries over (not its mode or its trust). An untrusted project's config still can only narrow. `spawn_session` always asks in every mode (refused in read-only), is never remembered as "always allow", shows the resolved folder and the first prompt, is checked against `policy.paths.read_deny` for that folder, is offered only to chats the user opened (a session the agent started has no such tool, so they don't chain), and is capped by `max_child_sessions` (an untrusted project can only lower it). The folder is resolved when it is approved and again when it opens (symlinks followed once, then shown); the new session's own policy applies either way. Sessions for one folder share an edit lock | An agent or a prompt-injected file opening sessions without the user knowing; a session in a folder with looser rules inheriting this chat's permissions; two chats changing one folder at once; unbounded chains of sessions | Linux, macOS |
| `smith eval` runs each task in a new temporary directory, in auto mode unless the task says otherwise, so the agent's commands run in the sandbox without asking; the task's `check` runs there too, sandboxed, without approval. Run only tasks you trust: a task is a prompt and a command | A downloaded task set acting outside its temporary workspace | Linux, macOS |
| A goal's `--until` command runs without approval because the user typed it (in an editor, only from typed text: not from an embedded file's contents or an @-mentioned file's name), but in the OS sandbox like the agent's commands (it runs after the agent changed files, so it may run code the agent wrote), under the tool timeout, and is recorded in the audit log | Model-written code running unsandboxed through a check | Linux, macOS |
| Custom slash commands only turn into a prompt: whatever the model then does goes through the policy, approvals and sandbox like any prompt. A project's commands come with its files, so they are as trusted as its `AGENTS.md`, and are read without following symlinks (the commands folder included) up to a size limit; the popup marks them "project", the conversation names the file, and they can't replace built-in commands | A malicious repository's command steering the agent (prompt injection by a file the user chose to run) | all OSes |
| Which models get the user's code is the user's choice: an untrusted project's `default_model` and `[models]` (subagents, summaries, plan mode) are ignored, and a chat on a local model whose `[models]` names one elsewhere says at the start what goes there | A cloned repo sending code to a model of its choosing, or a local chat leaving the machine unnoticed | all OSes |
| A project's named agents (`.agent-smith/agents/`) can only narrow: they name a role from the user's `[models]` (never a model or provider), their tool list only takes tools away, and their calls go through the policy, approvals and audit log like any other. Files are read without following symlinks up to a size limit, and the agent's tools can't write there. Their instructions are project text, as trustworthy as `AGENTS.md`, and they can pick the costliest configured role, within the session's limits | A cloned repo widening its reach, or sending code to a model of its choosing, through an agent file | all OSes |
| Hooks (`[[hooks]]`) run commands from the user's config without approval but in the command sandbox, under the tool timeout, audited and shown; the model can't add or change them, a failing hook's output reaches the model only as feedback, and an untrusted project's hooks are ignored | A cloned repo running commands through hooks; hooks escaping the sandbox | Linux, macOS (elsewhere hooks run unsandboxed, like commands) |
| `web_fetch` is `ToolKind::Network`: it asks before every request in every mode, unless the workspace's level is `open` or the user's `policy.web.allow` covers the host (an untrusted project can only add `deny`); a deny rule or read-only mode refuses it. Only http(s) without credentials; host names must resolve to public addresses (DNS checked in the resolver, so DNS rebinding can't reach the local network), with `localhost` and loopback addresses reachable only as written in the approved URL, and any other private or local IP address in a URL refused before asking; redirects are followed by smith only on the same host (with or without `www.`), each hop checked like the first, others go back to the model as a new call; responses are capped at 5 MiB and 30 s. Proxies come only from `HTTPS_PROXY`/`HTTP_PROXY`/`ALL_PROXY`/`NO_PROXY`, never the system settings, so smith knows which requests a proxy carries: for those it resolves the name first and refuses it if *any* address is private, refuses `localhost` unless the proxy is on this machine, and never fetches from the proxy's own host (`smith_tools::Egress`) | Exfiltration to an attacker's server through a fetched URL (the approval shows it); SSRF into the user's network or cloud metadata | All. Through a proxy, a name only the proxy can resolve isn't checked, and the proxy may resolve a name differently from this machine (it's left to the proxy's own rules) |
| `web_search` exists only when the user's own config names a service (`[web_search]`, taken out of every project's config, trusted or not). It is `ToolKind::Network` with that service's host, so it asks, is refused or is allowed like a fetch, and the question shows the query (400 characters at most). Only that one host may be on the user's network (`Egress::for_user_host`); redirects aren't followed, so the key goes nowhere else; the key is never in an error or the log. Answers are capped at 2 MiB, only `http(s)` results are kept, each field on one line with a length limit | Code or secrets leaving in a query; a project pointing searches, and the key, at its own server; a result faking other results or reaching an internal service | All. What the user approves or allows by host does leave: a query is a small channel to the service, and the results are untrusted text the model reads |
| Skills are text: loading one only returns its files (inside its folder, no symlink followed on the way, so a command left running can't swap one in; at most 256 KiB; through the policy and the audit log like any call) to the model, running nothing; a project's skills are untrusted content like the rest of the repository, so whatever they ask for still goes through the policy and approvals | A cloned repo's skill telling the model to run something | All |
| Images attach only from the user's own `@` mention, a dropped file or the editor, never from the model; outside the workspace only by an absolute or `~/` path the user typed, and only PNG, JPEG, GIF or WebP by their first bytes (anything else is refused); inside it the read rules apply | The model or a file's text pulling arbitrary local files into a request | all OSes |
| `!command` in the TUI runs only what the user types, in their own shell with their environment, unsandboxed (like their terminal); the model can't produce one, and its output reaches the model only as the user's message, redacted like tool output | The model running commands without the policy | all OSes |
| Saved conversations (which hold whatever the model read, and its reasoning: Claude's thinking with its signatures, Responses API reasoning items, which OpenAI sends encrypted, and what Chat Completions providers want back, such as Gemini's thought signatures) are files only the user can read (0600, directory 0700), the newest `sessions.keep` per workspace; `sessions.save = false` turns them off, and an untrusted project can only turn them off or lower `keep` | Other local users reading transcripts; transcripts piling up forever | Unix (Windows: the profile's ACLs) |
| ACP editor I/O: paths are resolved and checked by smith before the editor reads or writes them; sandboxed editor terminals pass the allowlisted environment, sandbox spec, and command inside a URL-safe base64 payload to `smith __sandbox-exec --b64` (falling back to `env -i` when no sandbox helper is in use), and are released (killed) when the call ends | Unsaved work clobbered; the editor's environment (its tokens) leaking to commands; an editor that joins `terminal/create` args in a shell evaluating model metacharacters or failing on the Seatbelt profile | all OSes (terminals: Unix) |
| ACP: stdout carries protocol frames only; permission prompts go to the editor; "always allow" is per session and per tool, never persisted; MCP servers sent by the editor run like configured ones but always sandboxed without network (stdio) or asking before each call (HTTP), pinned, and can be turned off with `mcp.editor_servers = false` | Log lines corrupting the protocol, silent approvals outliving the session, unvetted servers | all OSes |
| Local MCP servers run in the command sandbox (network only per server opt-in) with the command environment plus their own configured variables; tools namespaced `server__tool` and approved like commands; name, description and schema pinned by hash on first use, new or changed tools withheld until `smith mcp pin`; project-config servers ignored until trusted | Malicious or compromised MCP servers, tool poisoning and rug pulls, shadowing built-in tools | Linux, macOS (elsewhere servers run unsandboxed, with a warning) |
| Remote MCP servers: tools ask before every call in every mode unless the user sets `auto_approve` on that server; `https://` only (plain HTTP to loopback only), redirects not followed; header secrets only as references; OAuth with PKCE and a `resource` indicator, tokens stored 0600 per server name + URL and never sent elsewhere; the resource metadata must name the server (RFC 9728) and the authorization server metadata its issuer (RFC 8414); for a server with a public address, every URL its metadata names (metadata, issuer, endpoints) must lead to public addresses, at sign-in and on each refresh, through a proxy too (`smith_tools::Egress`), while a server whose every address is on the user's network (or this machine) may name endpoints there, its own name pinned to the addresses it had; tool descriptions pinned like local servers | Exfiltration through tool arguments, token theft or replay to another server, credentials in config files; a server sending smith's sign-in requests into the user's network or to cloud metadata | all OSes |
| ChatGPT sign-in (`smith login chatgpt`): authorization code with PKCE, `state` and `nonce`; the redirect listener is on 127.0.0.1 and takes only the answer with this sign-in's `state`; the ID token's signature (RS256, OpenAI's published keys), issuer, audience, nonce and expiry are checked before anything is saved; OpenAI's addresses are compiled in, so no config can send the tokens elsewhere, and redirects aren't followed; tokens are stored 0600 in a 0700 folder that commands and file tools can't read; renewals hold a lock file, since a refresh token used twice ends the sign-in; signing out revokes them; refused when `CI` is set; an untrusted project can't choose a provider or model | Stolen or misdirected tokens, a sign-in swapped for an attacker's, use of the plan from shared machines | All OSes; commands are kept from the tokens where there is a sandbox |
| MCP prompts and resources: a prompt runs only when the user types `/server:prompt`, and a resource is attached only when they type `@server:uri`; neither is expanded from a file's or a server's text, and `@` in a server's prompt attaches nothing. Prompt names, descriptions and arguments are pinned like tools. The model is told that the server wrote the prompt; the text is redacted and cut at 100,000 characters. The model reads resources only through `server__read_resource`, which has the approval kind of the server's tools. Images in results are checked (type, size, at most four per answer) and dropped for models not set to take them | A server passing its text off as the user's words, or getting files attached; an image that makes the model refuse every later request | All. The prompt's text and the resources aren't pinned and can carry an injection; images aren't redacted; what the user types after a prompt goes to the server without a question, and so does a prompt the agent wrote for a session (`spawn_session`), which is shown when that asks |
| Best-effort secret redaction of every tool result (built-in, MCP, subagent, hook) before the model, the audit log or a frontend sees it: known token formats (AWS, GitHub, GitLab, OpenAI, Anthropic, Slack, Google, Stripe, Hugging Face, npm, PyPI, JWTs, private-key blocks) and the values of smith's own secret-looking environment variables; `policy.redact_secrets` (on; an untrusted project can only turn it on) | Accidental secret exposure to the model/provider, e.g. `cat .env` where the sandbox can't deny it (Linux) | all OSes |
| Audit log of every tool call: input (long strings as length + hash), decision, reason, approval, outcome; `0600`, appended per line; no decision record, no call | Undetected misuse; not knowing what an agent did | all OSes |
| cargo-deny (advisories, licenses, sources) / pinned toolchain / signed, attested releases | Supply chain | build |
| `smith update` installs only over a binary the release installer put there; the release's `sha256.sum` must carry a minisign signature by a key compiled into smith (`release-keys.pub`) whose trusted comment names that release, and the archive must match its line there, all before anything is unpacked; when `gh` is installed and signed in to github.com, the archive's GitHub build attestation from `release.yml` must verify too; an archive that unpacks to more than a release holds is refused; the new binary must report the expected version before it's renamed into place. The secret key is a secret of a `release` environment that only version tags can use, and the release isn't published until the signature is made and checked | A tampered release (changed files on GitHub, a compromised account or token that can edit releases, a malicious mirror) or a broken download replacing smith | all OSes (attestation needs `gh`) |

## Guarantees by platform

What each platform has today. Verified by the adversarial suite in `crates/smith-cli/tests/sandbox.rs`, which
runs on Linux (Landlock ABI 8 in Docker) and macOS and must not skip in CI.

| | Linux (Landlock + seccomp) | macOS (Seatbelt) | Windows v1 |
|---|---|---|---|
| Commands write only to the workspace, temp dirs, build caches (`~/.cargo/registry`, `~/.cache`, `~/.npm`, …) and `sandbox.writable_roots` | ✅ | ✅ | ❌ relies on approvals |
| Commands can't read `read_deny` paths outside those writable dirs (`~/.ssh`, `~/.aws`, …), also through symlinks | ✅ | ✅ | ❌ |
| Commands can't read smith's own sign-ins (`auth/` and `mcp-auth.json` in the state directory); always denied, whatever `read_deny` says | ✅ | ✅ | ❌ |
| … nor inside them (`**/.env` in the workspace) | ❌ Landlock can only grant, so a writable dir is wholly readable | ✅ | ❌ |
| Commands can't change `.git/hooks`, `.git/config`, `.agent-smith` (the edit tools can't on any OS), nor other programs' settings that run commands (`.vscode/tasks.json`, `.claude/settings.json`, `.mcp.json` and others, at the top of the workspace; the edit tools always ask) | ⚠️ the writes succeed, but smith snapshots these paths before each command and puts them back after it, telling the model; it reads and writes them only through directories opened without following links, so a link swapped in meanwhile makes it fail rather than read or write outside; a process the command leaves running in its own session, or a stdio MCP server, can still write them | ✅ denied; when the folder doesn't exist yet, one renamed into place is caught after the command, as on Linux | ❌ |
| No network by default: no TCP/UDP sockets, no `connect` (also not to Unix sockets such as Docker's), no io_uring | ✅ seccomp | ✅ `deny network*` | ❌ |
| With `network = true`, commands still can't connect to Unix sockets (Docker's daemon, an ssh agent) | ✅ seccomp refuses the socket kind | ✅ all but the DNS one | ❌ |
| Commands can't read the agent's environment (API keys): not passed to them, and other processes' `/proc/*/environ` / `ps -E` blocked | ✅ (Landlock blocks ptrace-class access to processes outside the sandbox) | ✅ (`process-info*`, `kern.procargs*`) | env allowlist only |
| Auto mode runs commands without asking only inside a sandbox | ✅ | ✅ | asks |
| Without the network, localhost is private to each command (Linux, its own network namespace; other Unix sockets refused) or closed (macOS, unless `sandbox.allow_localhost`, which only the user can set) | ✅ where user namespaces are allowed, otherwise closed | ✅ closed by default | n/a |
| A command the model asks to run outside the sandbox asks the user in every mode, with the model's reason, unless the user's `allow_outside` covers all of it; deny rules, path rules and read-only mode still refuse it; `sandbox.allow_unsandboxed = false` (which a project can only set) refuses it | ✅ | ✅ | n/a (no sandbox) |
| Process-tree kill on exit, timeout, cancel | ✅ process groups | ✅ process groups | `taskkill /T` |
| Process-count, file-size, CPU-time limits (rlimits) | ✅ (process count not for root, and in the container backend left to `--pids-limit`) | ✅ | ❌ |
| Memory limit | ✅ opt-in, per process (`RLIMIT_DATA`) | ❌ not enforced by macOS | ❌ |
| Built-in file tools confined to the workspace | ✅ | ✅ | ✅ |

Side effects of the Linux approach: directories on the way to a denied path (`/`, `/home`, your home) can't be
listed by commands, though everything in them that isn't denied can be opened. If no backend is available
(old kernel, `sandbox.mode = "none"`), commands always ask unless an allow rule matches, and `smith` says so at
startup. The same holds for a workspace on a filesystem where Landlock rules don't take effect: on Docker
Desktop's file sharing (`fakeowner`, what a macOS or Windows folder mounted into a container is on) the files a
command opens aren't the inodes a rule was put on, so every existing file of the project would be refused. At
startup a sandboxed `ls` of the workspace detects that, and the sandbox is reported unavailable there instead.
Docker volumes and Docker on a Linux host aren't affected.

### `sandbox.mode = "container"`

For smith running inside a container (scripts/smith-docker), mainly on Docker Desktop. The container is the file
boundary; smith adds no file rules of its own, so every file row of the Linux column above becomes "whatever is
mounted". What still holds, checked by `container_mode_leaves_files_to_the_container_but_not_the_network_or_smith`:
the seccomp network filter, the scrubbed environment, and a Landlock domain without file rules, which blocks
ptrace-class access to smith (its `/proc/<pid>/environ` and memory, where the API keys are) and, on Linux 6.12+,
signals and abstract Unix sockets outside the sandbox. Without Landlock the mode is refused, since commands run as
smith's user and could read its environment otherwise. smith also refuses it when it finds no sign of a container
(`/.dockerenv`, `/run/.containerenv`, the `container` variable, a Kubernetes pod, a runtime in PID 1's cgroup), so a
host config can't silently drop the file rules; a project config can't set `sandbox.mode` without trust.

Residual risk: commands can write whatever is mounted. In smith-docker that is the project, `/state` (checkpoints,
sessions, audit log, and sign-ins, which they can also read: the container has no file rules, so don't sign in with
ChatGPT there) and, for the interactive UI and `smith trust`, `/config`, so a command could change the user
config or the trust store for later sessions (e.g. turn on `sandbox.network`, or trust a project config it wrote).
Such a change takes effect only in a later session, and smith reports an untrusted or changed project config at
startup, but nothing stops it within the container.

On Windows v1 an allow rule means "run this **without asking and without a sandbox**". `smith doctor` says so
when allow rules exist and there is no sandbox, and the approval UI must too. Keep Windows allowlists to read-only commands, or use the container/WSL backend.

## What allow rules are not

An allow rule decides **whether to ask**. It does not make a command safe: `cargo test`, `npm test`, `make`, `pytest`
execute code from the repository (build scripts, test files, git hooks). On Linux/macOS that code still runs inside
the sandbox; on Windows v1 it does not.

## Known residual risks

- Data the model reads **is sent to the model provider**. For remote providers that is by design; use a local model
  for code that must not leave the machine.
- Prompt injection can still make the agent do wrong things *inside the workspace*. Checkpoints make that recoverable,
  not impossible.
- Redaction is pattern-based and will miss secrets: a password in a config file looks like any other string. It
  also hides a secret only when it appears whole; output that splits or encodes one gets through.
- Seatbelt (`sandbox-exec`) is deprecated by Apple, though still functional and widely used.
- A trusted workspace's config is fully trusted.
- The list of other programs' settings can't be complete, and commands can write those in subfolders. A project's own
  files (a Makefile, `package.json` scripts, `.husky/`) also run when *you* use them: review changes first.
- Skills and commands from `.agents` and `.claude`, `CLAUDE.md`, and `AGENTS.md` files in subfolders steer the agent
  like the project's `AGENTS.md`: whoever can write them can try to misuse it. Instructions in hidden folders,
  `node_modules`, `vendor`, `third_party` and `site-packages` are not followed.
- At `relaxed` and `open`, `deny` and `ask` rules don't see a command hidden in a line smith can't read; the sandbox
  still holds it. In such lines `docker`, `ssh` and the like are only searched for by name, which a line can hide
  from; what stops them then is that commands reach no Unix sockets, and at `relaxed` no network.
- At `open`, or with `network = true`, a prompt injection can send out anything the agent can read, and commands can
  reach every service on localhost and the local network over TCP. That includes a Docker daemon listening on TCP,
  which gives full access to the machine.
- MCP servers with `network = true` can use Unix sockets, Docker's included, so such a server can leave the sandbox.
- A program named in `api_key_command` has the user's full permissions, like one they start themselves. If the agent
  can write to that program (a script in the workspace, named by its full path), it can get out of the sandbox.
- A skill added with `smith skills add` is someone else's text that steers the agent in every project. Its `SKILL.md` is
  shown before it is installed, but of its other files only the names and sizes.
- A level belongs to a path: a folder deleted and replaced by another keeps it (`smith doctor` warns when it's gone).
- What `allow_outside` lists runs with the user's full permissions and no question. A listed program that runs code
  from the project (build scripts, hooks, a config with commands) lets the agent out of the sandbox.
- Approving `spawn_session` approves the session's first prompt, not what that session then does: it runs in its
  own folder under that folder's rules and asks in its own tab, but a model prompt-injected into asking for a
  session in a folder you didn't expect depends on you reading the folder in the prompt. A background process in
  the workspace can swap a symlink between the approval and the opening, so the session may open in another
  folder than the one shown; it still runs under that folder's own policy (`read_deny` included), not the
  parent's. The model gets no result from a session it started, so a hostile project can't use one to feed text
  back into the parent.
- With `sandbox.allow_localhost` on macOS, commands can reach every service listening on localhost (local model
  servers, databases, other agents' servers, a browser's debugging port), and can listen on every interface;
  Seatbelt only keeps them from sending to anything but localhost.
- A command run outside the sandbox (the model asked, the user approved) has the user's full permissions: the
  approval prompt is the only control, and the model's reason in it can come from a prompt injection. A
  prompt-injected model can also ask for that repeatedly; `sandbox.allow_unsandboxed = false` removes the option.
- Inside the sandbox, commands still run the project's own code (`cargo test` runs build scripts and tests)
  with full access to the workspace: they can change any file there (checkpointed, except `.gitignore`d files such as
  build output and files over 8 MiB), and on Linux read
  `.env` (redaction hides recognizable keys, not every secret). On Linux `.git/hooks` and `.git/config` are put
  back after each command, but a background process started with `setsid` can write them later, and a planted
  hook runs outside the sandbox when *you* run git. Review `git status` after letting an agent run commands in an
  untrusted repository.
- Where no sandbox is available, an approved or allow-listed command runs with the user's full permissions.
  Path checks on command lines only see what is written on the line, not what the programs do.
- Build caches are writable so offline builds work; a command could poison them (e.g. a crate in
  `~/.cargo/registry`) to affect later builds outside the sandbox.
- Deny and ask rules see through global options and flag spellings, but not through what the argv doesn't
  show: a variable (`git $X`), a program's own aliases (`[alias] p = push`), or an unknown global option that
  takes a value (`git --unknown x push`) gets past `deny = [["git", "push"]]` and falls through to the approval
  mode. Rules decide when to ask; they are not a security boundary.
- File contents an editor embeds in an ACP prompt (an @-mention) reach the model as typed, without the
  `read_deny` check the built-in tools apply: the user attached them. Path mentions without contents still go
  through `read_file` and its checks.
- An ACP client is trusted as the user's agent: it answers permission requests and chooses the session directory.
- Through an editor (ACP), the editor does the final read or write itself and follows symlinks as it likes. smith
  checks the resolved path first, but a symlink swapped in between (by a background process the sandbox let
  run) would not be seen. Editor terminals: stopping background processes a command left behind is up to the
  editor, unlike smith's own process-group kill.
- `smith update` trusts whoever holds the release-signing key. Anyone with the secret key, or able to run a
  workflow in the `release` environment (push a version tag, or change the workflow in a tagged commit), can sign
  a release every installed smith accepts; the GitHub build attestation, when `gh` checks it, would still show
  which workflow built the archive. The key is only rotated by a release signed with the old key that adds the new
  one, so a leaked key can't be revoked from a distance: a release that drops it protects only those who install
  it, and everyone else must reinstall with the installer, which trusts HTTPS and GitHub rather than the key.
  Nor does it stop a freeze: whoever controls where github.com's `releases/latest` redirects can hide newer
  releases, and `smith update` then says there is nothing newer. (It can't point at an older release: smith
  refuses to go back a version unless `--version` asks for it.)
- The audit log is append-only by convention, not enforced: anything running as you can edit it. Sandboxed
  commands can't (the state directory isn't writable for them). It has no retention limit yet.
- Pinning is trust on first use: a server that is malicious from the start gets pinned as it is. Tool *results*
  are not pinned or filtered and can carry prompt injection like any file content; a server with `network = true`
  is a way out for data, so give network only to servers that need it.
- Remote MCP tokens and the ChatGPT sign-in are stored in files readable only by the user, not in the OS keychain: a
  ChatGPT token is renewed every hour, and macOS would ask for the Keychain again after each update. Anything running
  as you outside the sandbox can read them, a command you let out of it included (`keyring:` secrets
  in config do use it, but OAuth tokens haven't moved there yet). A remote server sees every argument the model sends it; `auto_approve` removes the human
  check on that, so give it only to servers you would trust with the workspace's contents.
