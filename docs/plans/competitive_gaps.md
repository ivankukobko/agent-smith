# Plan: closing the market gaps, and looser security for workspaces you trust

[← Architecture](../ARCHITECTURE.md)

Status: phases 0 to 7 done, phase 8 measured and not built. Code checked at `31e01f9`, provider
pages read on 2026-12-31.

Out of scope for now: a VS Code extension, a Homebrew tap, signed and notarized binaries, Windows sandboxing.

- [What exists today](#what-exists-today)
- [Order](#order)
- [Phase 0: open review findings](#phase-0-open-review-findings)
- [Phase 1: trust levels](#phase-1-trust-levels)
- [Phase 2: other agents' files](#phase-2-other-agents-files)
- [Phase 3: cloud providers](#phase-3-cloud-providers)
- [Phase 4: a model per role](#phase-4-a-model-per-role)
- [Phase 5: ChatGPT sign-in](#phase-5-chatgpt-sign-in)
- [Phase 6: web search](#phase-6-web-search)
- [Phase 7: MCP prompts and resources](#phase-7-mcp-prompts-and-resources)
- [Phase 8: language servers](#phase-8-language-servers)
- [Not planned](#not-planned)
- [Decisions to make](#decisions-to-make)

## What exists today

| Gap | Today |
|---|---|
| Looser trusted workspaces | `smith trust` only accepts the repository's own `.agent-smith/config.toml`. A folder without one can't be trusted, and loosening one folder means putting your preferences in its repository. Even in `auto`, `$(…)`, here-documents and `python -c` ask, although they run in the sandbox. |
| Cloud providers | No named support. From the code, Claude on Bedrock and Foundry should already work with `kind = "anthropic"` and a `base_url`, because smith posts to `{base_url}/v1/messages` with `x-api-key`, which both accept. Untested. Vertex can't work: other URL, other body, tokens that expire. |
| Subscription sign-in | None (before phase 5). The OAuth code (PKCE, loopback callback, refresh) is in `smith-mcp`. |
| Several models | One per chat. Subagents, summaries and plan mode use the chat's model. |
| Web search | None built in. A search MCP server works today. |
| Code navigation | `grep` and `glob` only. |
| Other agents' files | `AGENTS.md` at the root is read. `.agents/skills`, `.claude/skills` and `CLAUDE.md` aren't. |
| MCP | Tools only. A server without tools is refused (`Client::handshake`). |

## Order

Each phase ships on its own. Sizes are relative.

| Phase | Size | Why here |
|---|---|---|
| 0. Open review findings | S | Phases 1 and 2 build on the code they are in |
| 1. Trust levels | M | The most daily friction |
| 2. Other agents' files | S | Cheap, and makes trying smith free |
| 3. Cloud providers | M | Mostly testing and docs, plus Vertex |
| 4. A model per role | M | Saves money on hosted models |
| 5. ChatGPT sign-in | M | The largest group of users without an API key; shares the token code of phase 3 |
| 6. Web search | S | MCP covers it meanwhile |
| 7. MCP prompts and resources | S–M | Completeness |
| 8. Language servers | L | Largest, and its value was unproven: measured first, and not built |

## Phase 0: open review findings

*(done)* Every item of the 2026-12-29 follow-up review is fixed: among them inline code hidden behind an attached
option value (`python3 -Xa=X -c '…'`), a skill's file listing that could follow a swapped-in symlink, and undo
originals another smith could remove. `known.rs` also has `claude-opus-5-6` and `claude-sonnet-5-6` now, so their
cost is tracked and `max_cost_usd` stops them.

## Phase 1: trust levels

*(done)* As described below, except: Unix sockets are closed to commands altogether, not only the known container
ones, on both systems (MCP servers with the network keep them); editors show the level but can't set it; `allow_outside`
also refuses lines that set variables or name the program by a path.

**Principle: a level removes questions first, and walls only when you name the wall.**

### Levels

| | `standard` (today) | `relaxed` | `open` |
|---|---|---|---|
| Approval mode | your setting | `auto` | `auto` |
| Lines the parser can't read (`$(…)`, `python -c`), sandboxed | ask | run | run |
| Network for commands | off | off | on |
| `web_fetch` | asks | asks | runs |
| Files outside the workspace | blocked | blocked | blocked |
| Leaving the sandbox | asks | asks, except your own rules | asks, except your own rules |

At every level: `read_deny`, `write_deny`, your `deny` and `ask` rules, the scrubbed environment, redaction,
checkpoints, limits and the audit log stay. `spawn_session` still asks.

`relaxed` is the one to recommend: without a network, an injected prompt still has no way to send data out.
`open` gives that up. Setting it says so: *"Commands and web pages can send anything the agent reads to the
internet."*

### Where a level is kept

In the **user** config, never in the repository:

```toml
[workspaces."~/projects/agent-smith"]
level = "relaxed"
default_model = "anthropic/claude-opus-5-5"          # optional
sandbox.writable_roots = ["~/go/pkg/mod"]            # optional
policy.commands.allow = [["cargo", "test"]]          # optional
policy.commands.allow_outside = [["gh", "pr"]]       # optional, see below
```

- Layers become defaults → system → user → **this workspace's entry** → project → env → flags. An untrusted
  project can still narrow the result.
- `workspaces` and `allow_outside` are ignored in a project's config **even when it is trusted**, like
  `allow_unsandboxed` today.
- A level doesn't trust the project's config, and `smith trust` doesn't set a level. "I trust this folder" and
  "I reviewed this file" are separate decisions.
- Paths match exactly after canonicalizing. No globs: a fresh clone under `~/work` must not start out trusted.
- The home directory, folders above it and filesystem roots are refused.
- Worktree chats get the level of their main checkout.

### Setting it

- `smith trust --level relaxed` works without a project config. `smith trust` alone keeps its meaning, and
  `smith trust --show` prints the level, where it comes from and what it changes.
- `/trust` in the terminal UI opens a picker. The footer shows any level but `standard`.
- `smith doctor` lists the workspaces with a level. The audit log records the level with each decision.

### Commands outside the sandbox

`allow_outside` lets exact prefixes leave the sandbox without a question, for example `["gh", "pr"]`. It never
covers a line the parser can't read. It needs a clear warning: `["cargo", "test"]` or `["git", "commit"]` there
runs code the agent may have written (build scripts, a `core.hooksPath` inside the repository) with your full
permissions.

### Two holes to close first

1. **Not every opaque line is contained.** `Action::opaque` covers both `$(…)`, which the sandbox contains, and
   `docker` or `ssh`, which act outside it. Split it into *unreadable* and *leaves the sandbox*. Only the first may
   run without asking, and only when a sandbox is active. When a line has both, the second wins.
2. **The network setting opens Docker's socket.** With `network = true`, Seatbelt drops all network rules and
   Linux installs no seccomp filter, so a script can reach the Docker daemon, which can mount your home directory.
   This holds today for `auto` with the network on, and `open` would make it common. On macOS, deny the known
   sockets in the profile. On Linux, find out what Landlock can do about socket files. Until that works, `open`
   there must say that a reachable Docker socket means full access.

A cost to document: in `relaxed`, a `deny` rule can't match a command hidden inside `$(…)`. The sandbox still
holds.

### Work

1. `smith-policy`: split `opaque`; add the level to `Policy`; `allow_outside`.
2. `smith-config`: `[workspaces]`, the new layer, rules in `apply_untrusted`, schema and example.
3. `smith-sandbox`: container sockets.
4. `smith-cli`, `smith-tui`, `smith-acp`: setting and showing it.
5. ADR 0007 (levels belong to the user), `safety.md`, `THREAT_MODEL.md`.

Tests that matter most: a trusted project can't set a level; an opaque line with `docker` still asks in `relaxed`;
an opaque line asks when there is no sandbox; a sandboxed command can't connect to a container socket with the
network on; `read_deny` holds in `open`.

## Phase 2: other agents' files

*(done)* As described below, except: the file tools ask before changing other programs' settings instead of refusing
(a `write_deny` default can't be removed by the user), and the list of skills is cut to fit a small context window.
`smith skills add` is done too: nothing is checked out, and the files are read from git's own store.

- **Skills** from `.agents/skills` and `.claude/skills`, in the project and in the home directory. The Agent Skills
  guide recommends `.agents/skills` for sharing between clients. For one name, the project beats the user, and then
  `.agent-smith` beats `.agents` beats `.claude`.
- **Commands** from `.claude/commands`, in the same order.
- **Instructions:** `CLAUDE.md` when there is no `AGENTS.md`, then `AGENTS.md` files in subfolders, added when the
  agent first reads a file there. The second must not change the system prompt, or local servers lose their cache.
- `/context` already shows what skills cost. `skills.sources` turns sources off.

**Protect other agents' settings.** Files such as `.claude/settings.json`, `.mcp.json`, `.codex/` and
`.vscode/tasks.json` can make another program run commands, outside smith's sandbox. The agent can write them
today. Add them to the default `write_deny`, to the paths Seatbelt protects and to the ones Linux restores.

Installing skills from a git URL (`smith skills add`) can follow, going through `hardgit` and showing the files
first. A marketplace isn't planned.

## Phase 3: cloud providers

*(done)* As described below, together with most of an older plan from December
([PR 9](https://github.com/ivankukobko/agent-smith/pull/9)). **No service has been tried with a real account yet.** Where
the two plans differed, this one won:

| | December plan | Built |
|---|---|---|
| A program that prints the key | `token_command`, in the sandbox | `api_key_command`, outside it: `gcloud`, `az` and password managers need the network and the user's sign-ins |
| Who can set it | the user's config | the same, and not even a trusted project |
| Headers for a gateway | `headers` | the same, plus `auth_header` for the key's own |
| Adding a provider in the terminal UI | `/provider add`, and a line in `/model` | the same, plus the clouds, and in the first-run list |
| Browser sign-in for a company's gateway | its phase 4 | not built: it depends on what a gateway accepts. A sign-in helper that prints a token works with `api_key_command` |

There is no `kind = "bedrock"`: `/provider add` writes the plain form. Vertex has a kind of its own because its requests
differ.

| Service | Endpoint | Work |
|---|---|---|
| Claude on Bedrock | `https://bedrock-mantle.{region}.api.aws/anthropic` | Test it. Strip `anthropic.` in `known_model` so windows and prices are found. |
| Other models on Bedrock | `https://bedrock-runtime.{region}.amazonaws.com/openai/v1` | Test it |
| Claude in Foundry | `https://{resource}.services.ai.azure.com/anthropic` | Test it |
| Azure OpenAI | `https://{resource}.openai.azure.com/openai/v1` | Add `auth_header = "api-key"`: the documented form for keys |
| Claude on Vertex | `…/publishers/anthropic/models/{model}:streamRawPredict` | New: the model goes in the URL, `anthropic_version` in the body |

**Tokens that expire.** Vertex, Entra ID and short-term Bedrock keys need a fresh token during a session. Add
`api_key_command = ["gcloud", "auth", "print-access-token"]`:

- user and system config only, never a project's, trusted or not, because it runs outside the sandbox;
- run without a shell, with a timeout, and never logged;
- kept for a few minutes, and run again once after a 401.

That avoids the AWS and Google SDKs. SigV4 signing isn't planned, since Bedrock takes API keys. Presets
(`kind = "bedrock"` with a `region`) come after the plain form is tested against real accounts.

## Phase 4: a model per role

*(done)* As described below; `.claude/agents` files aren't read. Each role's model is set up when the session
starts; one that can't be used leaves its work to the chat's model, with a notice. `compaction.auto = "remote"` goes
by where the `compact` model runs.

```toml
[models]
subagent = "anthropic/claude-haiku-5-5"
compact = "anthropic/claude-haiku-5-5"
plan = "anthropic/claude-opus-5-5"
```

- **Subagents:** `run_subagent` builds a session from the template, so it takes another provider and
  `SessionConfig`. Its cost then uses its own price.
- **Summaries:** `compact_now` prices its usage as the chat's model. That has to change, or `max_cost_usd` is wrong.
- **Plan mode:** entering switches the model and leaving switches back, through `switch_model`. A choice made with
  `/model` wins.
- An untrusted project's `[models]` is ignored: a model decides where code is sent and who pays.
- Sending a local chat's content to a hosted model needs a notice at the start of the session.
- Two different models on one local server also get a notice: loading both may not fit in memory
  ([ADR 0006](../adr/0006-connect-only-local-models.md)).

Then **named agents**: `.agent-smith/agents/<name>.md` with a description, instructions, a model role and a shorter
tool list. The main model picks one by name. A project's file can choose only among roles you configured and can
only remove tools.

## Phase 5: ChatGPT sign-in

*(done)* As described, in `smith-oauth`, but not yet tried with a plan that OpenAI lets other apps use. Except:

- The tokens are in a private file that commands can't read, not in the OS keyring: they are renewed every hour, and
  macOS asks for the Keychain again after each update.
- The command is `smith login chatgpt` (`openai` works too), and the provider is `chatgpt`, next to `openai` with a key.
- `max_output_tokens` is indeed refused, and so are several other settings. OpenAI's devkit has a noncommercial
  license, so none of it is used.
- OpenAI's terms were read and accepted: an open-source app that runs on the user's machine is allowed; smith refuses
  a plan in CI.

OpenAI opened "Sign in with ChatGPT" to other apps in September 2026. Its documentation says using a plan's
allowance is available to open-source projects, with no client secret. The flow is OAuth with PKCE and a callback on
`127.0.0.1`. Requests go to the normal Responses API, which smith already speaks.

- Move the OAuth code out of `smith-mcp` into a crate both can use. Keep the tokens in the OS keyring.
- `smith login openai`, `smith logout openai`, and an entry in the first-run list.
- A request variant without `max_output_tokens` (reported as refused; confirm it).
- Show plan use instead of dollars, and explain "limit reached" and "not eligible".

**Check first:** the terms allow a plan only for the connected app, from the user's own machine. An interactive
coding agent looks like the intended use, and OpenCode is a launch partner, but `smith exec` in CI probably isn't.
Read the terms and the devkit's license before writing code.

**Claude subscriptions: no.** Anthropic's page says third-party developers may not offer Claude.ai login or route
requests through plan credentials. Press reports from May 2026 describe an exception with Agent SDK credit, which
the page doesn't mention. Claude stays on API keys and phase 3 unless Anthropic says otherwise.

## Phase 6: web search

*(done)* As described, with Brave and SearXNG. Tried against a real SearXNG, not yet against
Brave. `docs/tools.md` offers a hosted MCP server (Exa) first, which needs no key or download.

A `web_search` tool with one backend you choose: Brave, Tavily, Exa, or your own SearXNG.

```toml
[web_search]
provider = "brave"
api_key = "keyring:brave"
```

- `ToolKind::Network` with the backend's host, so it asks unless `policy.web.allow` has that host. Requests go
  through `smith_tools::Egress`. A SearXNG address on your own network needs an exception only the user can set.
- It isn't offered without a configured backend.
- Results are untrusted text: title, URL and snippet, capped. Opening one is a separate `web_fetch`.
- Not the providers' own hosted search: it runs on their side, past the policy and the audit log.

Start with Brave and SearXNG. Until then, document a search MCP server in `mcp.md`.

## Phase 7: MCP prompts and resources

*(done)* As described. In editors, resources are read by the agent; `@server:uri` is for the terminal UI. Images go to
models set up to take them (`supports_images`).

- Accept servers that offer prompts or resources but no tools.
- Prompts become slash commands (`/server:prompt`), marked as the server's, and pinned like tools.
- Resources attach with `@server:uri`. A `read_resource` tool, approved like the server's tools, comes second.
- Pass image results to models that take images.
- Sampling and elicitation aren't planned: they let a server spend your money or ask you for data.

## Phase 8: language servers

*(measured on 2027-01-01, not built)* Compile errors after each edit didn't make tasks pass more often or take fewer
turns, which was the condition for going on. Going to definitions and finding references wasn't tested with an agent.

### What was measured

**Do compile errors after an edit help?** Three tasks on a small Rust crate (11 source files, no dependencies), each
needing changes in several files, with a hidden test for the result. Qwen 3.5 9B (6-bit, LM Studio, 16k window, effort
off) did each three times with and three times without an `after_edit` hook running `cargo check`.

| | Without the hook | With the hook |
|---|---|---|
| Add an enum variant | 2/3 | 2/3 |
| Make a field optional | 2/3 | 0/3 |
| Add a parameter | 2/3 | 3/3 |
| **Passed** | **6/9** | **5/9** |
| Turns, average | 33.1 | 33.2 |
| Time, average | 389 s | 421 s |
| Failed tool calls | 12 | 104 |

All seven failures compiled and did the wrong thing: a label missing from a list, a price missing from an export, the
wrong reason on a stock entry, an order on hold that could still be picked. No compiler or language server reports
those. The extra failed calls are probably the hook failing while a change across several files was half done.

**Is rust-analyzer faster or better than `cargo check`?** Version 1.100.1, one run each, no model loaded, on the small
crate and on smith itself (81,000 lines, dependencies already built):

| | Small crate | smith |
|---|---|---|
| Ready after start | 1.6 s | 1.7 s |
| First search for references | 1.9 s | 11 s |
| Later searches for references | 0.02 s or less | 0.14 s or less |
| Its own errors after an edit, every file using the name | 0.01 s | 0.25–0.29 s |
| `cargo check` after the same edit | 0.11–0.13 s | 0.6 s |
| `cargo check` once the code compiles again | 0.1 s | 1.6–1.9 s |
| Memory | 540 MB | 2.4 GB |

- It is faster, but the wait it saves is a second or two in a turn that takes a local model about twelve.
- Its own errors aren't complete. On the small crate it found 22 of the 24 lines `cargo check` reports, and 20 with
  its default settings. For the rest it runs `cargo check` itself.
- It does see more at once: `cargo check` stops at crates whose dependencies are broken. After a changed signature in
  `smith-util`, `cargo check --keep-going` reported 5 lines and rust-analyzer 11.
- References are more exact than `grep` when a name is common: 47 uses of `authorize` against 69 matching lines. For
  a rare name (`truncate_chars`) both found the same 12. `grep` took 0.04 s.

**Limits.** Nine runs a side show only a large difference, so 6 against 5 is a tie. It was one small model, one language
and one small crate. Part of the first round without the hook ran next to other timing work, so compare its times
with care.

### What follows

- No `smith-lsp` crate for now: 2.4 GB next to a local model and a long-running process in the sandbox are a high
  price for no measured gain.
- Anyone who wants compile errors after edits can use an `after_edit` hook ([customizing](../customizing.md)).
- Look again if navigation turns out to be the problem: test a `references` tool against `grep` on a large project with
  common names before building the rest.

### The design, if it is ever built

Step 1 was diagnostics after edits for one server, rust-analyzer, compared on
`smith eval` with the `after_edit` hook running `cargo check`, which does much of this today. The condition for
going on was that tasks pass more often or take fewer turns.

- A `smith-lsp` crate, with servers configured like MCP servers (`[language_servers.rust]`). Nothing is downloaded.
- They run in the command sandbox without network: rust-analyzer runs build scripts and procedural macros. A
  project's entries are ignored until it is trusted.
- Paths in answers go through the workspace and `read_deny` before the model sees them.
- One `code` tool (`definition`, `references`, `symbols`, `diagnostics`), not four: every schema costs a small model
  context. Off by default below a window size the evals settle.
- Server edits (rename) come later, applied by smith's edit tool so checkpoints and policy cover them.

On Linux a language server is a long-running process that could write `.git/hooks`, like a stdio MCP server: a known
risk that would now apply to more people.

## Not planned

- A level with no sandbox and no questions. `sandbox.mode = "none"` plus allow rules covers special cases, and a
  container is the better place for it.
- A project setting its own trust level.
- Claude subscription login, SigV4, provider-hosted tools, a plugin marketplace.

## Decisions to make

The plan assumes the first answer to each.

1. **Is there a "no sandbox, no questions" level?** No. Other agents have one, so users will ask, but it would undo
   the reason to choose smith.
2. **Does `open` include `web_fetch` without asking?** Yes: once commands have the network, asking for pages
   protects nothing.
3. **Is `allow_outside` in the first version?** Yes, because `gh` and `git push` are the questions left in `relaxed`.
   Leaving it out makes phase 1 smaller.
4. **Which cloud accounts can be tested?** Phase 3 shouldn't claim support for a service nobody has run.

## Sources

- Sign in with ChatGPT: [guide](https://developers.openai.com/cookbook/articles/sign-in-with-chatgpt.md),
  [terms](https://openai.com/policies/sign-in-with-chatgpt-terms/)
- Claude subscriptions: [legal and compliance](https://code.claude.com/docs/en/legal-and-compliance.md),
  [May 2026 report](https://venturebeat.com/technology/anthropic-reinstates-openclaw-and-third-party-agent-usage-on-claude-subscriptions-with-a-catch)
- Bedrock: [Claude](https://platform.claude.com/docs/en/build-with-claude/claude-in-amazon-bedrock),
  [API keys](https://docs.aws.amazon.com/bedrock/latest/userguide/api-keys-use.html)
- [Claude on Vertex](https://platform.claude.com/docs/en/build-with-claude/claude-on-vertex-ai),
  [Claude in Foundry](https://platform.claude.com/docs/en/build-with-claude/claude-in-microsoft-foundry),
  [Azure OpenAI v1](https://learn.microsoft.com/en-us/azure/foundry/openai/api-version-lifecycle)
- Skills: [adding support to a client](https://agentskills.io/client-implementation/adding-skills-support)
