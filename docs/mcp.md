# MCP servers

[← README](../README.md)

[MCP](https://modelcontextprotocol.io) servers add tools, prompts and resources. smith treats them as untrusted code.

- [Local servers](#local-servers)
- [Prompts and resources](#prompts-and-resources)
- [Images](#images)
- [Pinned descriptions](#pinned-descriptions)
- [Remote servers](#remote-servers)
- [Many tools](#many-tools)
- [Servers from your editor](#servers-from-your-editor)

> MCP servers in a project's `.agent-smith/config.toml` are ignored until you `smith trust` the workspace.

## Local servers

They start with each session, **inside the same sandbox as commands** (no network unless you allow it, no access
to `read_deny` paths), with the command environment plus the variables you give them:

```toml
[mcp_servers.github]
command = "github-mcp-server"
args = ["stdio"]
env = { GITHUB_PERSONAL_ACCESS_TOKEN = "${env:GITHUB_TOKEN}" }
network = true            # it calls api.github.com
```

- Their tools are offered as `server__tool` (`github__get_issue`), so they can't pose as built-in tools.
- They are approved like commands: asked in `ask` and `auto-edit` mode, run without asking in `auto` mode when
  sandboxed.

## Prompts and resources

**A server's prompts are slash commands**: `/github:summarize_issue 42`. The `/` list shows them with their
arguments and says they come from the server.

- Words after the name fill the prompt's arguments in order; quotes group words, and the last argument takes the rest
  of the line. They are sent to the server, which writes the prompt.
- The model is told that the server wrote the text, not you. `@` mentions in it attach nothing.
- They work in the terminal UI, in editors and in `smith exec`. Your own command file of the same name (`github/…`)
  wins.

**Resources** (files, records, pages a server offers) reach the agent in two ways:

- In the terminal UI, `@github:repo://owner/name/readme` in a prompt attaches one, up to 100,000 characters. `@`
  completes those the server lists, and others work if the server knows them.
- The agent reads them with the tool `server__read_resource`, approved like that server's other tools. Called without
  an address, it lists what there is.

Typing a prompt's or a resource's name is asking for it, so there is no further question, also for a remote server.

## Images

Images in tool results and resources are passed on to models that take them, up to four at a time. smith assumes that
Anthropic, OpenAI and Gemini models do. For others, say so; a model without vision would refuse the conversation:

```toml
[providers.lmstudio.models."google/gemma-4-e4b"]
supports_images = true
```

## Pinned descriptions

The first time a server is used, the name, description and input schema of each tool are pinned, and the name,
description and arguments of each prompt. If a server later changes them (a description rewritten to instruct the
model), those tools or prompts are withheld until you accept:

```bash
smith mcp list            # each server's tools and prompts; changed ones are marked
smith mcp pin github      # accept github's current tools and prompts
```

A prompt's text and a resource's content come fresh from the server each time and can't be pinned.

## Remote servers

Remote servers speak streamable HTTP. Give them a `url` instead of a `command`, and either headers with an API
key, or nothing and sign in:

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

**Sign-in.** It discovers the server's authorization server, registers smith as a client (or uses
`oauth = { client_id = "…" }`), and uses PKCE. Tokens are kept for that server name and URL only, and refreshed
when they expire.

**Approvals.** Remote servers run outside the sandbox and every call sends its arguments to them, so their tools
**ask before each call in every mode**. To let one server's tools run without asking in `auto` mode, set
`auto_approve = true` on it. Their tool descriptions are pinned like local ones.

For web search without an account or key, see [Web search](tools.md#web-search).

**Addresses.**

- URLs must be `https://` (`http://` only on this machine), and redirects aren't followed.
- A server on the internet can't send the sign-in anywhere on your own network: the addresses its metadata names
  must be public. A server on your network may use an authorization server there too.

## Many tools

When servers offer more than 30 tools, their schemas aren't sent with every request: the model gets a
`tool_search` tool that finds MCP tools by keyword and loads them for the rest of the session. Change this in
`[mcp]` (`tool_loading = "auto" | "eager" | "lazy"`, `lazy_over = 30`).

## Servers from your editor

Editors that pass their own MCP servers over ACP (Zed's context servers, for example) get them started too:

- local ones sandboxed **without network**;
- remote ones asking before each call;
- all pinned like configured servers.

A server you configured under the same name wins; to give an editor's server network access, configure it in
smith with `network = true`. Turn this off with `[mcp] editor_servers = false`.
