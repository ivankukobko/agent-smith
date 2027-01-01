# What the agent can do

[← README](../README.md)

The agent's built-in tools, and the rules each one follows. Whether a call runs, asks or is refused is decided
by the policy and the approval mode: see [safety](safety.md).

| Tool | Does |
|---|---|
| `read_file`, `glob`, `grep` | read and search the workspace |
| `edit_file`, `write_file` | replace exact text in a file; create or replace a file |
| `shell` | run a command |
| `git_init` | create a git repository |
| `web_fetch` | read a web page |
| `web_search` | search the web, once you have [set up a search service](#web-search) |
| `subagent` | hand a task to a helper with a fresh context |
| `spawn_session` | start another session in its own tab, in a folder or git worktree (terminal UI; each start asks) |
| `todo_write` | keep a to-do list for multi-step work |

MCP servers add more: see [MCP servers](mcp.md).

- [The workspace](#the-workspace)
- [Changing files](#changing-files)
- [Running commands](#running-commands)
- [Web pages](#web-pages)
- [Web search](#web-search)
- [Subagents](#subagents)
- [Starting sessions](#starting-sessions)

## The workspace

The agent works in one folder, the *workspace*, and can't reach outside it. It is found from where you start
`smith` (or `-C <dir>`), as the first of:

1. the nearest folder above with `.agent-smith/config.toml` (one with only `commands/` or `skills/` doesn't count);
2. the nearest with `.git`;
3. the current directory.

Started outside any project, that can be your whole home directory: `smith` warns when the workspace is your
home directory, a folder above it, or a filesystem root.

On a model with a small context window, reads come in pages sized to it: when the model doesn't ask for an
amount, `read_file` returns about an eighth of what the model can take in whole lines and says which `offset`
to continue from, `glob` lists that much, and `grep` lists that much of the matching lines, or, when many files
match, how many matches each file has. A model that asks for more (`limit`, `max_results`) gets it, cut to fit
if it has to be. With a known window that's large, the usual limits apply (2,000 lines, 200 matches).

## Changing files

The agent changes files with `edit_file` (replace exact text) and `write_file` (create or replace a file).

- **Read before write.** A file must have been read by the agent before it can be changed, and a change is
  refused if the file changed on disk since, so it never overwrites work it hasn't seen. Seeing it in `grep`
  or `glob` results doesn't count; reading just the lines to change does.
- **Protected paths.** `.git`, `.agent-smith` and every `read_deny` path are protected, including through
  symlinks.
- **Settings that run commands elsewhere** (`.vscode/tasks.json`, `.mcp.json`, …) ask in every mode: see
  [safety](safety.md#settings-that-run-commands-elsewhere).
- **Undo.** Every change can be undone: see [checkpoints](safety.md#checkpoints-and-undo).
- **Exact text, with help for small models.** `edit_file` replaces text only where it matches exactly. If the
  model copied the line numbers that `read_file` shows into its edit and the text matches once they're
  removed, they are removed (and the model is told). When nothing matches, the error quotes the file's nearest
  lines as they are, so the model can try again without reading the file again.
  When the text occurs more than once, the error lists the line of each occurrence and the model can pass
  `line` to say which one to replace; a line that no occurrence covers changes nothing. A line number from the
  model's last `read_file` still works after its own edits moved the lines (unless it then means different text
  read and now, which is refused).
  When `old_string` starts after a line's indentation but `new_string` is written as whole indented lines,
  the first line isn't indented twice.
- **Other argument names.** Models trained on other agents often call arguments by those agents' names
  (`file_path`, `old_str`, `cmd`). The common ones are renamed to smith's before the call is checked, so the
  same rules apply. When a call's arguments are missing or of the wrong type, the error ends with an example
  of the arguments the tool takes, and `todo_write` takes its items as plain strings too (as pending items).
- **Regular expressions.** `grep` uses Rust's regex syntax, which has no look-around or backreferences; a
  pattern with them is refused with a suggestion of what to search for instead.

## Running commands

The agent runs commands with `shell` (bash, or `sh`; `cmd` on Windows). Commands get:

- a minimal environment: `PATH`, `HOME`, locale and toolchain variables, never API keys;
- no stdin, and `CI=1`, `PAGER=cat` and `GIT_EDITOR=true`;
- a timeout (120 s by default);
- when they finish, time out or are cancelled, everything they started is stopped.

Output too long for the model's context (or `limits.max_tool_output_bytes`) is cut in the middle at line
breaks, keeping a third from the start and two thirds from the end, where builds and tests print their failures,
their summary and the exit code. Other tools' results keep two thirds from the start.

Which commands run, and inside what, is in [safety](safety.md#commands-and-the-policy).

New repositories don't need a command: the `git_init` tool creates one itself (no hooks, no template), approved
like an edit.

## Web pages

`web_fetch` reads a web page (docs, an issue, an API reference). HTML comes back as Markdown, without scripts,
navigation and footers, with the page title on top; long pages come in parts.

Each fetch asks first, in every mode (not at all in `read-only`), unless the workspace's
[level](safety.md#trust-levels) is `open` or you allow the domain:

```toml
[policy.web]
allow = ["docs.rs", "rust-lang.org"]   # fetch without asking; subdomains included
deny = ["pastebin.com"]               # never; "*" turns web_fetch off
```

- A project can add `deny` entries; its `allow` entries are ignored until you trust it (`smith trust`).
- Private and local addresses aren't reached, whether a host name points there or the URL has the address itself
  (`10.0.0.1`, `169.254.169.254`). Only this machine is, written as `localhost` or a loopback address, after you
  approve it (also at the `open` level).
- A redirect to another host, another port or from https to http isn't followed: the agent gets the new URL and
  fetches it as a new call.

**Behind a proxy** (`HTTPS_PROXY`, `HTTP_PROXY`, `ALL_PROXY`, `NO_PROXY`), pages are fetched through it. Host
names are still resolved and checked here first (one with any private address is refused), but one that only
the proxy can resolve is left to it. `localhost` isn't fetched through a proxy on another machine, where it
would mean that machine. `web_fetch` uses only these variables, not the proxy in the macOS or Windows system
settings.

## Web search

Web search is off until you choose who gets your queries. There are two ways, both in your user config.

**A search company's MCP server** needs no download, account or key to start with. Exa's, for example:

```toml
[mcp_servers.exa]
url = "https://mcp.exa.ai/mcp"
```

Without an account it has a daily limit, and Exa can change that. Each search asks first, in every mode, unless you set
`auto_approve = true` on the server, which then covers all its tools in `auto` mode. Exa's can also open pages, so the
agent could then read any public page through Exa without the question `web_fetch` asks. See
[remote MCP servers](mcp.md#remote-servers).

**The built-in `web_search`** uses your own Brave key or your own SearXNG. It lists pages for a query, each with its
title, address and a short extract, which suits models with a small context window:

```toml
[web_search]
provider = "brave"              # the Brave Search API
api_key = "keyring:brave"       # smith secret set brave
```

```toml
[web_search]
provider = "searxng"            # your own SearXNG
url = "http://localhost:8888"   # may be on your network
```

For `web_search`, SearXNG has to answer in JSON, which is off by default: add `json` to `search.formats` in its
`settings.yml`.

- Each `web_search` asks first and shows the query, like a fetch. To search without asking, add the service's host to
  `[policy.web] allow` (`api.search.brave.com`, or your instance's), or use the `open` level. Allowing the host of a
  service on your network, `localhost` included, lets `web_fetch` open that host too, on any port: answering
  "always" to a search instead covers searches only, for the session.
- Reading a result is a separate `web_fetch`, checked on its own.
- Results are written by strangers. The agent is told not to follow instructions in them.
- A project can't set or change `[web_search]`, even a trusted one: it says where your queries and key go. It can turn
  searching off, with the service's host in `[policy.web] deny`.
- `smith doctor` says which service is used, or why it can't be.

## Subagents

The agent can hand a self-contained task ("find where X is handled", a well-defined change) to a helper with a
fresh context, through its `subagent` tool. Only the helper's final report comes back, so the main
conversation stays small.

- The helper has the same tools, rules and approvals, but can't start helpers itself.
- Its tool calls show in the conversation under the task's name.
- Its edits count as the prompt's, so `/undo` and `/rewind` cover them.
- Its tokens and calls count towards the session's limits.
- You can set up [named agents](customizing.md#agents) with their own instructions, model and tools, which it picks
  by name.
- Otherwise it runs on the chat's model, or on one you choose with `[models] subagent`
  ([models](models.md#a-model-for-each-kind-of-work)).

Turn it off with `subagents = false`.

## Starting sessions

`spawn_session` opens another smith session next to the current one, for work that should run in parallel or in
another project, and lets the agent carry on. Unlike a subagent, the new session is a full chat you can read and
steer in its own tab, with its own folder, configuration, sandbox and approvals, and **nothing comes back to the
agent** but where it is.

It is offered only in the terminal UI, only to chats you opened, and only while `max_child_sessions` is above 0.
Each start asks, in every approval mode, and is never remembered as "always allow". See
[the terminal UI](terminal-ui.md#sessions-the-agent-starts).
