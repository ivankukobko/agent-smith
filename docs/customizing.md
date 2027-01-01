# Customizing: instructions, commands, skills, agents and hooks

[← README](../README.md)

- [Project instructions](#project-instructions): `AGENTS.md`, or `CLAUDE.md`
- [Custom commands](#custom-commands): your own slash commands, as Markdown prompts
- [Built-in commands](#built-in-commands): `/init` and `/review`
- [Skills](#skills): instructions the agent loads when a task needs them
- [Agents](#agents): helpers set up for one kind of task
- [Folders shared with other agents](#folders-shared-with-other-agents): `.agents` and `.claude`
- [Hooks](#hooks): your commands, run at points of the agent's work

## Project instructions

`AGENTS.md` at the top of the workspace is sent with every request: how to build and test, conventions, what to be
careful with. Without one, `CLAUDE.md` is used. `/init` writes one.

A subfolder can have its own. The agent gets it with the first file it reads or changes there, and a line in the
conversation says so ("following app/AGENTS.md").

- In each folder `AGENTS.md` comes before `CLAUDE.md`; only one is used.
- They are cut at 32 KiB, and in subfolders at 8 KiB. `@file` imports are not followed.
- Files in hidden folders, `node_modules`, `vendor`, `third_party` and `site-packages` are left out: they are for
  working on someone else's code.

## Custom commands

A Markdown file becomes a slash command named after the file:

| Where | Whose |
|---|---|
| `.agent-smith/commands/` | the project's, shared with your team |
| `~/.config/agent-smith/commands/` (`commands/` of your config directory) | yours, in every project |
| `.claude/commands/`, in the project and in your home directory | [shared](#folders-shared-with-other-agents) with Claude Code |

A project's commands are read without following symlinks (the `commands` folder included), since they come with
the repository; yours may be symlinks.

A subdirectory makes a namespace: `git/commit.md` is `/git:commit`.

The file's text is the prompt:

- `$ARGUMENTS` stands for everything typed after the name;
- `$1`…`$9` for the separate arguments (quotes group words);
- without them, what you type is added at the end.

```markdown
---
description: Check a file against our checklist
argument-hint: <file>
---
Check $1 against CHECKLIST.md. List problems by severity; don't edit anything.
```

Saved as `checklist.md`, `/checklist src/main.rs` sends that prompt.

- Commands show in the `/` popup (marked "project", "yours" or "built in") and in `/help`, and new files appear
  without restarting.
- A project's command wins over yours of the same name.
- A file named like one of the app's own commands (`/model`, `/goal`, …) is skipped with a notice.
- They work in `smith exec "/checklist src/main.rs"` (also with `--goal`) and in editors over ACP.

> A command is only a prompt: what the agent does with it is approved like anything else. Still, a project's
> commands deserve the same trust as its `AGENTS.md`.

[MCP servers](mcp.md#prompts-and-resources) can add commands too: `/server:prompt`.

## Built-in commands

Two come built in, and a file of the same name replaces them:

- **`/init`** writes an `AGENTS.md` for the project from what the agent finds in it (or improves the one there).
- **`/review`** reviews your uncommitted changes, or the file, commit or range you name (`/review main..HEAD`),
  reporting problems by severity without editing anything.

## Skills

A skill is a folder with a `SKILL.md` (the Agent Skills format) holding instructions, and optionally scripts or
reference files, for a kind of task. The agent sees each skill's name and description and loads the
instructions only when a task matches (or when you say "use the release skill"), so unused skills cost little
context.

| Where | Whose |
|---|---|
| `.agent-smith/skills/<name>/` | the project's |
| `<config dir>/skills/<name>/` | yours |
| `.agents/skills/<name>/` and `.claude/skills/<name>/`, in the project and in your home directory | [shared](#folders-shared-with-other-agents) with other agents |

```markdown
---
name: release
description: How to cut a release of this project
---
1. Bump the version in Cargo.toml and run `cargo check`.
2. Add the changes to CHANGELOG.md (see `template.md` in this skill).
```

### Adding skills from a repository

```bash
smith skills add acme/skills pdf     # the skill called pdf, from a repository on GitHub
smith skills add https://github.com/acme/skills/tree/main/skills/pdf
smith skills add https://git.example/team/skills.git pdf release
```

smith shows the skill's files and its whole `SKILL.md`, and copies it to your own skills folder when you say yes. **Read
it first:** the agent follows what it says and may run its scripts (in the sandbox). Hidden characters are spelled out, so
what you read is what the model gets; the other files are only listed.

- Without a name, a repository with one skill gives you that one, and one with several lists them.
- Only public repositories, over `https://`: git gets no password or SSH key.
- Links in a skill are left out, and a skill you already have is never replaced: delete its folder first.
- Nothing is updated later. To update a skill, delete it and add it again.
- `--yes` installs without asking, for scripts.

### Details

- A project skill replaces one of yours with the same name.
- Skills are read again at every prompt.
- The list of skills takes about a twentieth of the context window at most: with many skills on a small model,
  descriptions are cut, and names stay. `/context` shows what the list costs.
- A skill with `disable-model-invocation: true` isn't offered to the model.
- Loading a skill is a tool call like any other: the policy (`read_deny` included) decides on it and the audit
  log records it.
- Files inside a skill folder are read without following symlinks; your own skill folders may themselves be
  symlinks.

## Agents

The agent can hand a task to a helper with a fresh context ([subagents](tools.md#subagents)). A named agent is such
a helper set up for one kind of task: a Markdown file with its instructions, and optionally its model and tools.

| Where | Whose |
|---|---|
| `.agent-smith/agents/<name>.md` | the project's |
| `<config dir>/agents/<name>.md` | yours |

```markdown
---
description: Reviews a change for bugs. Use it after a larger edit.
model: plan
tools: read_file, grep, glob
---
Look for wrong logic, missed edge cases and missing tests. Report each problem with its path and line, most severe
first. Say so if you find none.
```

The agent sees each name and description, and picks one when a task matches or when you ask ("have the reviewer look
at this").

- `description` is required.
- `model` is a kind of work, not a model: `subagent` (the default), `plan`, `compact`, or `chat` for the model the
  chat is on. Your `[models]` says which model that is ([models](models.md#a-model-for-each-kind-of-work)). A kind
  you haven't set goes to your `subagent` model, or the chat's.
- `tools` are the only tools it gets, by the names in [tools](tools.md); without it, it has all of the chat's. A list
  can only take tools away, and every call is still checked and approved as usual. Names that don't exist are
  reported.
- A project agent replaces one of yours with the same name. Files are read again at every prompt, and ones with a
  mistake are left out with a notice.
- `[skills] sources` without `"agent-smith"` leaves these out too. Agents written for other tools
  (`.claude/agents`) aren't read.

> A project's agents came with the repository: they deserve the same trust as its `AGENTS.md`. They can't choose a
> model you haven't configured or gain a tool or permission, but they can use the most expensive model in your
> `[models]`; `max_cost_usd` still applies.

## Folders shared with other agents

Skills and commands you have for other agents work in smith as they are. For one name, the project's wins over
yours, and then `.agent-smith` over `.agents` over `.claude`.

To leave some out, for example to save context on a small model:

```toml
[skills]
sources = ["agent-smith", "agents"]   # default: also "claude"
```

- This goes for skills and for commands. An untrusted project can only leave sources out.
- Links are not followed in a project. A link from one of these folders to another is fine: the skill is read where
  it really is.
- What a file says about another agent's permissions (`allowed-tools`) has no effect here: smith's policy decides.
- ``!`command` `` in a command file isn't run beforehand; the model sees it as text.
- smith reads these folders only. It doesn't use other agents' settings, hooks or MCP servers, and
  [asks before changing them](safety.md#settings-that-run-commands-elsewhere).

## Hooks

Commands you configure run at points of the agent's work, in the command sandbox, without asking (you wrote
them), shown in the conversation and recorded in the audit log.

| Event | When | `{…}` | If it fails |
|---|---|---|---|
| `after_edit` | after the agent changes files | `{files}`, quoted | its output goes to the model with the edit's result |
| `before_command` | before an approved agent command | `{command}` | the command is blocked, and the model is told why |
| `prompt_end` | when the agent says it's done | | the agent is sent back to work (at most 3 times a prompt) |

```toml
[[hooks]]
event = "after_edit"
command = "rustfmt --edition 2024 {files}"
paths = ["*.rs"]                  # only for these files (optional)

[[hooks]]
event = "before_command"
command = "./scripts/allowed.sh {command}"

[[hooks]]
event = "prompt_end"
command = "cargo test -q"
```

- When an `after_edit` hook changes a file, the model is told to read it again.
- `before_command` runs once the policy (and you, if it asks) let the command through, so a refused command
  never reaches it.
- **A project's hooks run only once you trust the workspace** (`smith trust`).
- On Windows `{command}` and `{files}` can't carry `"`, `%`, `!` or line breaks (cmd.exe expands `%VAR%` even
  inside quotes): a command containing one is blocked by a `before_command` hook that uses `{command}`, and an
  `after_edit` hook using `{files}` is skipped for such a file name.
