# Plan: multiple sessions across projects and worktrees

Status: implemented (steps 1 to 3), not yet committed. Where the code differs from this plan, see
[What changed from the plan](#what-changed-from-the-plan) at the end.

## Goal

Let a user run and manage several smith sessions at once, across folders, repositories and git worktrees, from
both the terminal UI and the ACP server. Later, let a session ask for a new session (with its own worktree)
through a tool, under the same approval and limit rules as every other tool call.

Three steps. Each one ships on its own and is useful without the next.

1. **Open a chat in another folder** (user-driven, TUI and ACP).
2. **Open a worktree chat in any repository**, not only the current one (user-driven).
3. **Model-callable `spawn_session`** (model-driven, approval per spawn, depth limit).

## What exists today

- The TUI keeps one tab per chat. Each chat has its own `App`, worker and approval queue
  ([docs/ARCHITECTURE.md](../ARCHITECTURE.md), item 6). `/new` and `/worktree new` open a chat and switch to it.
- A `Host` (`crates/smith-tui/src/lib.rs`) is tied to one workspace. `fork` and `worktree_chat` build new
  sessions from the same template. `worktree_chat` in `crates/smith-cli/src/models/switcher.rs` takes its repo
  from the current workspace, so it can only open worktrees of that repo.
- `build_session` (`crates/smith-cli/src/setup.rs`) loads config for a `LoadOptions` cwd and builds a session in
  its workspace root. Nothing in the TUI passes a different folder.
- `Session::sibling` (`crates/smith-core/src/session.rs`) makes another session on the same workspace and
  shares its edit lock, so changes take turns.
- ACP: each `session/new` carries a `cwd`, and the server gives it that workspace root
  (`crates/smith-acp/src/lib.rs`, `workspace_root`). Multi-folder ACP probably works already; this must be
  checked by a test before anything is built on it.
- The `subagent` tool (`crates/smith-core/src/session/subagents.rs`) runs a fresh-context helper inside the
  same workspace, returns only its report, and cannot start helpers of its own.
- Worktrees: `crates/smith-cli/src/worktree.rs` makes them under `<state>/worktrees/<repo>-<hash>/<name>`
  on branch `smith/<name>`. The agent cannot commit from one; `/worktree commit` runs as the user.

## Rules this must keep

From [AGENTS.md](../../AGENTS.md) and [docs/THREAT_MODEL.md](../THREAT_MODEL.md):

- **One choke point.** A spawn is a tool call. It goes through `Session::execute` → `Policy::authorize`. No
  side path that creates a session without the policy seeing it.
- **Untrusted project config.** A new folder's `.agent-smith/` config is untrusted until the user trusts it
  (ADR 0005). Until then it can only narrow permissions. Nothing a child session loads may widen what the
  parent could do.
- **No escalation.** A child session's policy is the parent's policy or stricter. Its sandbox is built for its
  own workspace, never the parent's.
- **Fail closed.** If a folder can't be checked (not a directory, unreadable, a symlink that leads outside what
  the user named), refuse. Ask rather than guess.
- **git through `hardgit`.** Every git call the new code makes goes through
  `crates/smith-cli/src/hardgit.rs`, with `--no-textconv --no-ext-diff` on diffs.
- **Blocking work in `spawn_blocking`.** Opening folders and running git are blocking.
- **Logs to stderr in `smith acp`.** Stdout carries protocol frames only.

## Step 1: open a chat in another folder

### Behaviour

- TUI: `/open <path>` (tab completes folders) opens a chat in that folder and switches to it. Its tab label
  shows the project name, so tabs in different folders are easy to tell apart.
- ACP: `session/new` with a different `cwd` works as a separate project session. Editors can already do this;
  the work is to make sure it is tested and documented.
- Opening a folder that isn't a directory, or that has no config, gives a clear message and creates nothing.

### Design

- Add `Host::open_workspace(path, approver) -> BoxFuture<Result<Box<NewChat>, String>>` in
  `crates/smith-tui/src/lib.rs`, next to `worktree_chat`. The default returns "not available here", like the
  other optional methods.
- The implementation in `crates/smith-cli/src/models/switcher.rs` calls `build_session` with `LoadOptions`
  whose cwd is the new folder. It takes the model, mode and saved conversation from the template, as
  `open_chat` does now ([crates/smith-tui/src/chats.rs](../../crates/smith-tui/src/chats.rs)).
- Chats in different workspaces do not share an edit lock. Chats in the same workspace keep sharing it.
  `Session::sibling` stays as it is; the new path builds a fresh session with its own lock.
- Path handling: canonicalise the path once, check it is a directory, and store the canonical path as the
  workspace root. Symlinked paths are followed only at this one step, and the result is stored and shown to
  the user.
- Config: the new folder's project config goes through the existing trust flow. Nothing new in
  `apply_untrusted` unless a new key is added.

### Tests

- `crates/smith-tui`: `/open` parses, completes folders, and reports a missing path without creating a tab.
- `crates/smith-cli`: a chat opened with `open_workspace` has the new root, its own policy and sandbox
  workspace, and a separate edit lock. A write in one folder is refused from a chat set to another folder's
  policy.
- `crates/smith-cli/tests/acp.rs`: two `session/new` calls with different `cwd` values (using
  `smith_testkit::FakeServer`) each get their own workspace; a file write in one is not visible as allowed in
  the other.
- Each fix needs a regression test that fails without it (AGENTS.md).

### Docs

- `docs/` user page for the TUI commands (`/open`), and the ACP page for multi-folder sessions.
- `docs/THREAT_MODEL.md`: a row for "chat in another folder shares no edit lock, policy or trust with the
  current one".

## Step 2: worktree chats in any repository

### Behaviour

- `/worktree new [name] [--repo <path>]` opens a worktree chat of the given repository. Without `--repo` it
  uses the current workspace's repo, as now.
- A chat in a worktree can open a worktree of another repo, but only a repo the user names (step 2 does not add
  model-chosen repos).
- `/worktree` commit, remove and list keep working for any worktree smith made.

### Design

- `worktree_chat` takes an optional repo path. The repo is resolved from that path (its `.git` directory, not
  its worktree), and must be a git repository that the user named.
- The existing rule that a worktree is one smith made (`<state>/worktrees/...`, checked in
  `crates/smith-cli/src/worktree.rs`) stays. Reading a worktree's repo through its `.git` file already
  validates this.
- Worktree names are checked for path separators and `..` before use.

### Tests

- A worktree of repo B is created from a chat in repo A, under the state folder, on branch `smith/<name>`.
- A name with `/`, `..` or a leading `-` is refused.
- A `.git` file that points outside the state folder is refused for `/worktree commit`.
- Sandbox: a worktree chat can't write into the main checkout (sandbox test in
  `crates/smith-cli/tests/sandbox.rs`).

## Step 3: model-callable `spawn_session`

This is the part that changes what the model can do. It is worth a separate decision before any code.

### Behaviour

- A new tool `spawn_session` with arguments: `path` or `repo` + `name`, `prompt`, optional `mode`.
- The user sees the request in the approval queue with the folder, the repo, the branch name and the first
  prompt. Each spawn needs the user's approval. No "always allow" for spawns in this step.
- The spawned session opens as a tab, runs its prompt, and reports back to the parent as a short message when
  it finishes. The parent never sees the child's full transcript.

### Limits

- **Depth 1.** A child session has no `spawn_session` tool. Chains are not possible.
- **Count.** At most N live children per session (default 3, configurable and tied to `subagents`-style
  limits in `smith-config`). New config keys need a rule in `apply_untrusted` and an update to
  `config.schema.json` and `config.example.toml` (AGENTS.md, step 5).
- **Budget.** Child tokens and calls count toward the parent's limits (as subagents do now).
- **Permissions.** The child gets the parent's policy or a stricter one. It cannot be given a mode looser than
  the parent's current mode.
- **Local models.** If the child would use the same loaded local model as a busy session, it queues, and the
  TUI says so.

### Approval and audit

- Spawn decisions go to the audit log, with the parent, the child, the folder, the branch and the prompt.
- The approval prompt must name the folder and branch in plain text, so a prompt-injected spawn is visible.
- Spawns from ACP go through the editor's permission request, as tool calls already do.

### Tests

- A fake model (`smith-testkit::FakeServer`) asks for `spawn_session`; with approval denied, no session or
  worktree is created.
- Approved spawn creates one worktree, one session and one audit entry.
- A child session that tries to spawn is refused.
- The count limit refuses the N+1th spawn with a message the model can read.
- A spawn with a path outside the allowed repos is refused before any git call.

## Open questions

1. Should step 1 accept only folders that are already git repos, or any folder? Recommendation: any folder for
   `/open`; worktrees only for git repos.
2. What is the default child limit: 3 or 5? Recommendation: 3.
3. Should a trusted folder let spawns skip approval? Recommendation: no, not in this plan.
4. Should child sessions persist after the parent closes? Recommendation: yes, as saved conversations, so
   nothing is lost, but they stop accepting new prompts when the parent closes.
5. How does a manager view look? A list of sessions with status (idle, busy, waiting for approval, error) is
   enough for step 1. Anything richer is a later plan.

## Order and checks

1. Write the ACP multi-folder test first. If it fails, fix it before step 1 builds on it.
2. Step 1 behind `/open`. Run the full check list in AGENTS.md, including the Linux container check, because
   the change touches `smith-cli`.
3. Step 2.
4. Step 3 only after the decisions in open questions 2 and 4 are made.

Each step is a separate commit series. Nothing is pushed unless asked.

## What changed from the plan

- **Step 1.** `/open <path>` and the ACP multi-folder test are as planned. Added, because opening a project is
  more than building a session: a shared edit lock per folder (`smith-cli/src/edit_locks.rs`, wired in
  `build_session_with`), so chats on one folder take turns however they were opened, and `NewChat::status`, so
  the footer shows the new project's own model, mode and folder. A chat opened with `/open` does **not** start in
  the opening chat's mode (the plan didn't say): it starts in the mode its own configuration gives, so opening a
  project can't carry `auto` mode into it.
- **Step 2.** `/worktree new --repo <path> [name]`, as planned. A worktree of another repository is a project of
  its own (own config, model and mode), like `/open`; a worktree of the chat's own repository still inherits
  model and mode.
- **Step 3.** The tool is `spawn_session`, with `prompt`, `path`, `worktree` and `name`. Differences:
  - It does **not report back to the model.** The plan said the parent gets a short message when the child
    finishes; waking an idle parent would let a model start a loop on its own, so the user gets a note in the
    parent's transcript instead and the model is told only where the session is.
  - **TUI only.** ACP has no way to show a session the agent opened, so editors and `smith exec` don't offer it.
  - **Config**: `max_child_sessions` (default 3, 0 turns the tool off; an untrusted project can only lower it).
    The open questions were settled as recommended: limit 3, children saved as ordinary conversations.
  - Policy: a new `ToolKind::Spawn` that asks in every mode, is refused in read-only, and has no "always
    allow" scope. The folder is passed to the policy as a read (with a probe path under it, since deny rules are
    written for files), so `read_deny` applies.
- **Not covered by a test that fails without it:** the line in `build_session_with` that gives every session of
  a folder the same edit lock (the registry itself is tested; the wiring would need a state directory, which
  the in-process tests can't set). Checked by hand with the real binary instead.
