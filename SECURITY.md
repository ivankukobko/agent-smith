# Security policy

agent-smith runs a model's tool calls on your machine, so its safety controls are the point of it. If you find a
way around them, please report it privately first.

## Reporting a vulnerability

Use GitHub's private reporting: the **Report a vulnerability** button on the repository's
[Security tab](https://github.com/ivankukobko/agent-smith/security). Please don't open a public issue or pull
request for it.

Include what you did, what you expected, what happened, the smith version (`smith --version`), the OS, and the
sandbox in use (`smith sandbox`). A proof of concept helps most: a command, a file planted in a workspace, a
model reply (the fake model server in `crates/smith-testkit` can replay one), or an MCP server.

This is a small project maintained in spare time. Expect a first reply within about a week. Fixes go into a
release, and you are credited in its notes unless you'd rather not be.

## Supported versions

Only the latest release gets fixes. `smith update` installs it.

## What counts

What smith promises, and what it doesn't, is in [docs/THREAT_MODEL.md](docs/THREAT_MODEL.md). Reports most
wanted:

- a sandboxed command or MCP server reading a protected path (`~/.ssh`, `~/.aws`, `read_deny`), writing outside
  the workspace and temp directories, reaching the network when it is off, or changing `.git/hooks`,
  `.git/config` or `.agent-smith`;
- a tool call that runs without the approval the policy and the approval mode require, or a deny rule that can be
  got around;
- an untrusted project's config widening permissions, adding MCP servers or redirecting a provider;
- secrets (provider keys, tokens) reaching the model, a sandboxed command or a log;
- smith itself (not a sandboxed command) following a symlink or path from the workspace to read or write
  elsewhere;
- `smith update` installing something the release key didn't sign or the release workflow didn't build.

Not vulnerabilities, because they are documented limits: Windows has no sandbox; `sandbox.mode = "none"`,
`sandbox.network = true` and `sandbox.allow_localhost` (macOS) do what they say; a command you approved to run
outside the sandbox has your full permissions; a trusted project's config is trusted; prompt injection that only
changes files inside the workspace (checkpoints make that recoverable); and the other
[known residual risks](docs/THREAT_MODEL.md#known-residual-risks).
