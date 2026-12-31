# ADR 0007 — How far a workspace is trusted is the user's setting, and the sandbox carries it

- Status: accepted
- Date: 2026-12-31

## Context
People want fewer questions in projects they know. Before this, the choices were `auto` mode everywhere, rules that
apply to every project, or a project config, which comes with the repository (ADR 0005) and says nothing about how
far the *user* trusts the agent there. Even `auto` mode asks about every line the parser can't read (`$(…)`,
`python -c`), which small models write all the time.

## Decision
- A workspace can have a **level**: `standard`, `relaxed` (auto mode; unreadable lines run in the sandbox; no
  network) or `open` (`relaxed`, with the network, and `web_fetch` without asking).
- **A level takes away questions first, and walls only when it names them.** `relaxed` keeps every wall: without a
  network, injected text still has no way to send data out. `open` gives that one up and says so.
- Levels live in the **user** config (`[workspaces."<path>"]`), as a layer between the user's settings and the
  project's. `workspaces` and `policy.commands.allow_outside` in a project's config are ignored even when it is trusted.
- A level doesn't trust the project's config, and trusting the config gives no level: "I let the agent work freely
  here" and "I reviewed this file" are different decisions.
- An entry covers exactly one folder. No globs, and the home directory, folders above it and filesystem roots are
  refused, so a fresh clone never starts out trusted. smith's own worktrees have the level of their main checkout.
- What a level loosens holds only in `auto` mode with an active sandbox. Any other mode brings the questions back.
- "The parser can't read it" and "it acts outside the sandbox" are separate reasons to ask. The sandbox answers the
  first, never the second: `docker`, `ssh` and the like ask at every level.
- Commands never get Unix sockets, also with the network on: Docker's daemon would undo the sandbox.
- `allow_outside` is the user's way to let named commands leave the sandbox. It is stricter than `allow` (exact
  program, no variables, no redirects, nothing unreadable), because nothing contains what it lets out.

## Consequences
- At `relaxed` and `open`, `deny` and `ask` rules can't match a command hidden in an unreadable line. They were never
  a security boundary; the sandbox is.
- With `network = true`, commands can't use local services over Unix sockets (a database, an ssh agent, Docker).
  TCP on localhost still works, and so do MCP servers the user gave the network to.
- A folder deleted and replaced keeps its level. `smith doctor` lists levels and warns about folders that are gone.
