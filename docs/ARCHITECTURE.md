# Architecture

## Shape

```
 ┌───────────┐   ┌──────┐  ┌────────┐  ┌──────────┐
 │ smith TUI │   │ Zed  │  │ Neovim │  │ VS Code* │   * needs a thin extension (no first-party ACP)
 └─────┬─────┘   └──┬───┘  └───┬────┘  └────┬─────┘
       │            └─────┬────┴────────────┘
       │                  │ ACP (JSON-RPC over stdio)
       │           ┌──────▼─────┐
       │ in-proc   │ smith-acp  │  protocol adapter only
       │           └─────┬──────┘
       └─────────────────┤
                   ┌─────▼──────┐        ┌──────────────────┐
                   │ smith-core │◄──────►│ smith-providers  │──► Anthropic / OpenAI / Gemini /
                   │ agent loop │        └──────────────────┘    OpenAI-compatible (Ollama, vLLM…)
                   │ limits     │
                   │ sessions   │
                   └─────┬──────┘
                         │ every tool call
                   ┌─────▼──────┐
                   │smith-policy│  authorize(call) → Allow | Ask | Deny  (+ sandbox profile)
                   └─────┬──────┘
             ┌───────────┴───────────┐
       ┌─────▼──────┐          ┌─────▼─────┐
       │ smith-tools│          │ smith-mcp │──► MCP servers (stdio / HTTP), themselves sandboxed
       └─────┬──────┘          └───────────┘
       ┌─────▼────────┐
       │ smith-sandbox│  Landlock+seccomp · Seatbelt · container (Windows: none yet)
       └──────────────┘
```

Rules that hold the shape together:

1. **The core never touches a terminal.** Front ends see the same events (`AgentEvent`) and answer the same
   approvals (`Approver`): ACP maps them to JSON-RPC; the TUI drives a `Session` directly with them. The TUI may
   later speak ACP over an in-process transport. What the *agent* can do may not exist only in the TUI: tools,
   modes, models, effort, goals, compaction, custom commands and saved sessions work in every front end. What
   arranges the terminal's own workspace may: several chats and `spawn_session`, `/worktree`, `/open`, `/diff`,
   `/undo`, `/rewind`, `/reload`. An editor has its own ways to do most of these, and `smith undo` works beside it.
   What front ends share (`Mode`, `SessionHost`, `Session::resume`, `split_command`, `Commands::prompt_for`) is in
   `smith-core`, so no front end depends on another.
2. **One choke point.** Every tool call, built-in or MCP, goes through `smith-policy`, then `smith-sandbox`.
3. **stdout belongs to the protocol.** In `smith acp` mode, logs go to stderr or a file — never stdout.
4. **One binary.** `smith` has subcommands; the sandbox helper re-executes the same binary (arg0 dispatch), so
   installation is still a single file.
5. **Secrets stay in the core process.** API keys are resolved at request time, never exported to child processes,
   and never written to logs or transcripts.

## Crates

| Crate             | Responsibility                                                                     | Phase |
|-------------------|------------------------------------------------------------------------------------|-------|
| `smith-config`    | TOML loading, layering, validation, JSON Schema, secret refs, workspace trust      | 0 ✅  |
| `smith-cli`       | the `smith` binary: the TUI, `config`, `trust`, `exec`, `eval`, `update`, `acp`, `audit`, `undo`, `sandbox`, `doctor`, `secret`, `login`, `logout`, `sessions`, `skills`, `mcp` | 0–6 ✅ |
| `smith-providers` | `LlmProvider` trait (streaming); Anthropic Messages, OpenAI Chat Completions and Responses (OpenAI, Gemini, Ollama, LM Studio, llama.cpp, vLLM); Claude on Vertex AI; keys from a program (`api_key_command`); scripted mock | 1 ✅ |
| `smith-oauth`     | browser sign-in: redirect listener and PKCE (shared with `smith-mcp`), Sign in with ChatGPT (token store, renewal under a lock file, sign-out) | ✅ |
| `smith-core`      | agent loop, sessions, limits, stuck detection, system prompt + `AGENTS.md`          | 1 ✅ |
| `smith-tools`     | `read_file` / `glob` / `grep` via `cap-std` (Phase 1); edit / write / shell (Phase 3) | 1 ✅, 3 ✅ |
| `smith-policy`    | approval modes × tool kinds, argv allow/ask/deny rules, path deny globs             | 1 ✅, 3 ✅ |
| `smith-testkit`   | fake HTTP/SSE server for provider tests (dev only)                                  | 1 ✅ |
| `smith-acp`       | ACP v1 agent adapter (`agent-client-protocol` crate): sessions, updates, permissions, cancel | 2 ✅ |
| `smith-sandbox`   | per-OS backends + container backend; env scrubbing; resource limits; process-tree kill | 3 ✅ |
| `smith-mcp`       | MCP client (its own, JSON-RPC): stdio + streamable HTTP, sandboxed servers, tool pinning | 4 ✅ |
| `smith-util`      | small helpers without policy: hashing, reading files without following links, private atomic writes, poison-proof locks | – |
| `smith-tui`       | `ratatui` front end: transcript, prompt, approvals, `/undo`                        | 5 ✅ |

## Roadmap

- **Phase 0 — foundations:** workspace, CI on Linux/macOS/Windows, cargo-deny, dev container, Ollama compose,
  threat model, ADRs, config + schema + trust. *(done)*
- **Phase 1 — walking skeleton:** OpenAI-compatible + Anthropic providers, agent loop, read-only tools,
  `smith exec "task" --json`, limits (turns/tool calls/tokens/cost/time), mock provider + replay tests. *(done)*
  Verified live against Ollama (`qwen3.5:9b-mlx`), which surfaced two fixes: reasoning streamed in
  `delta.reasoning` / `reasoning_content` is now decoded (shown to frontends, not sent back), and a response with
  neither an answer nor a tool call gets one "answer now" nudge before the prompt ends.
  The gaps it left are closed (Phase 6): reasoning goes back to the model, prices are built in for current
  Claude models and `gpt-5.2`, the OpenAI Responses API is there, and Chat Completions and Responses replays are
  recorded from LM Studio. The Anthropic, OpenAI and Gemini replays are still written from the documented wire
  formats: recording them means paying for the calls.
- **Phase 2 — ACP:** `smith acp`, permission requests over ACP. *(done)*
  Stable ACP v1 via the official `agent-client-protocol` crate (5.x). Each prompt runs in a task off the dispatch
  loop; cancellation is cooperative (the core's `CancellationToken`), records results for interrupted tool calls
  and a "cancelled" note, so the session continues with a valid history. Tool calls carry a title, kind and
  locations (`Tool::summarize`). Verified end to end with CodeCompanion's ACP client (headless Neovim) against
  Ollama, and in CI by driving `smith acp` over pipes and by an in-process client.
  The gaps it left were closed later: the client's MCP servers (Phase 4.3), its `fs/*` and `terminal/*` (Phase
  3.4), images (below), saved sessions with `session/list`/`load`/`resume`/`delete` (Phase 5.5), and the mode,
  model and effort as config options (Phase 6). Used in Zed.
  Found along the way: the ACP crates turn on serde_json's `preserve_order` for the whole build, so nothing may
  rely on sorted JSON keys (the stuck detector now canonicalizes); and the largest practical limit for local
  models is the context window.
- **Context window (between Phases 2 and 3):** *(done)* every request is estimated before it is sent (bytes,
  calibrated by the provider's reported input tokens) against `context_window` minus room for the answer. Tool
  output is capped relative to the window; when a request would not fit, old tool results are replaced with a
  note, reads of files changed or read again since first, then the oldest (then long old texts are shortened),
  aiming at 75% of the budget so the next turns don't trim again and defeat the prompt cache; if it still won't
  fit, the prompt stops with `context_window` (a prompt that never
  got sent is taken back). Measured on Ollama: it reports full prompt sizes even on cache hits, accepts prompts
  over its window without error, and processes ~120 prompt tokens a second on a 9B model, which is why trimming
  is mechanical rather than a summarizing model call. *(done)* Summarizing compaction
  (`Session::compact`, `/compact` in the TUI and over ACP): the conversation goes to the model as one transcript
  message, with the instructions as the system prompt and no tools (small models otherwise summarize the
  instructions), its oldest part cut if it won't fit; the summary, with the latest `todo_write` call and result,
  is sent in place of the history from then on. `[compaction] auto` runs it before a prompt that would
  fill `at_percent` of the window: by default for models not on a loopback address. Mid-prompt, when `make_room`
  can't fit the request any more, the loop compacts and retries (up to three times a prompt) unless `auto` is
  `never` (`SessionConfig::compact_when_full`), instead of stopping on `limit: context_window`. *(done)* Packing
  (`compact::pack`, `Session::pack_now`), the default for local servers (`auto = "remote"`) and for every model
  with `auto = "pack"` (`SessionConfig::pack`): no model call, so it is checked before each request rather than
  before a prompt. The latest turns (about 30% of the input budget, starting with an assistant message) are kept
  from the conversation as they happened, and the turns before them become one user message of notes (at most
  15%) built from the conversation alone: user requests, the latest `todo_write` list, successful edits and
  writes, reads of files not changed since, the last three shell commands with their exit status and failing
  tail, and the model's short text. It is stored as a `ContextView`, so the next pack waits until the view fills
  `at_percent` again; mid-prompt it is tried before a summary. *(done)* Fresh steps (`[harness] step_mode =
  "goal"`, `SessionConfig::fresh_steps`): a goal's first round ends as soon as the to-do list is written
  (`Session::end_round_on`), then `run_goal` gives each round one open to-do item it hasn't had yet, and the
  round ends as soon as that item is marked completed, or a list leaves it out and starts another open item. Each list the model writes is merged into the goal's list
  (`Session::goal_list`, `goal::merge_todos`), so items it leaves out stay open. `Session::start_fresh_context` replaces the view with notes packed from the whole conversation (up to
  25% of the input budget), so the round starts from those notes and its prompt. Rounds that make progress don't
  count against `max_goal_rounds`, up to one per item. The window a local server
  actually runs the model with (LM Studio's API, Ollama's `/api/ps`) is read before each prompt (Phase 5.17).
  *(done)* Trimming and compaction change what is sent, not the conversation: `Session::messages` stays whole,
  and a `ContextView` (`crates/smith-core/src/view.rs`) holds the trimmed or summarized messages sent in place
  of its first `upto` messages. Each request is the view followed by whatever the conversation gained since, so
  between trims its start stays byte for byte the same and a local server reuses its cache (measured on LM
  Studio: 31 of 33 requests reused it, only the two after a trim didn't). `/rewind` to before `upto`, and a new
  context window (a `/model` switch, or the server loading the model differently), drop the view and send the
  whole conversation again; prompt marks survive compaction. The view is saved with the conversation
  (`SavedSession::view`, optional, so older versions of smith still read the file) and restored for the same
  model.
  *(done)* Images: `ContentBlock::Image` (base64, PNG/JPEG/GIF/WebP sniffed from the bytes, ≤ 3.75 MB) goes to
  Anthropic as a base64 source and to OpenAI-compatible servers as a `data:` URL content part;
  `Session::run_with_images` sends them before the prompt's text. The TUI attaches `@image` mentions and
  dropped image paths, ACP the editor's image blocks (`promptCapabilities.image`). The context estimate counts
  an image as ~1,600 tokens, and `make_room` drops old images first.
- **Phase 3 — acting safely:** edit/write/shell inside the Linux and macOS sandboxes, network off by default, env scrubbing,
  checkpoints + `/undo`, audit log, adversarial sandbox test suite. Windows: rules + approvals, process trees killed with `taskkill`. *(done)*
  Slices:
  1. *(done)* One policy choke point: each tool describes its call as an `Action` (kind, resolved read/write
     paths, commands) and `Policy::authorize` decides on all of it: path rules, then command rules (every part
     of a compound command; the strictest wins), then the approval mode, with read-only as a hard floor.
     `write_file` and `edit_file` (exact-text replace, must be unique unless `replace_all`); a file must have
     been read before it is changed and is refused if it changed on disk since; default `write_deny` covers
     `.git` entirely (`.git/config` can set `core.fsmonitor`, `core.hooksPath`…); write paths are resolved
     through symlinks (for new files, the deepest existing parent) before the deny check; atomic replace keeping
     permissions. Checkpoints per prompt in the state directory, `smith undo [--list]`. Edits go to disk
     directly, also under ACP, for now.
  2. *(done)* `shell` tool. A small parser (`smith_policy::parse_command_line`) splits a line into simple
     commands, redirect targets and `cd` moves; command substitution, subshells, here-documents, control flow
     and programs that run other commands make it *opaque*, which asks unless the workspace's level leaves it to the
     sandbox (ADR 0007); programs that act outside the sandbox (`docker`, `ssh`) always ask (deny rules still apply to the
     parts it could read). Redirect targets, existing files named as arguments and arguments of mutating programs
     (`rm`, `mv`, `cp`, `touch`, …) are checked against the path rules, symlinks resolved. Without a sandbox,
     `auto` mode asks before commands; allow rules still allow. Children get an env allowlist plus `CI=1`,
     `PAGER=cat`, `GIT_EDITOR=true`…, no stdin, their own process group (killed on exit, timeout and
     cancellation, so background processes can't outlive the call), and output bounded to the first and last
     512 KiB. ACP "always allow" is keyed by program + subcommand and not offered for opaque lines or `ask`
     matches.
  3. *(done)* `smith-sandbox`. Linux: `smith` re-executes itself as `smith __sandbox-exec <spec> program…`,
     which applies Landlock (up to ABI 6, as far as the kernel has it: read everywhere except denied paths, found by splitting
     directories that contain them; read/write/execute in the writable roots) and seccomp (no non-Unix
     sockets, no `connect`, no io_uring) to itself, then `exec`s. macOS: `sandbox-exec` with a generated profile
     (`allow default`, then deny writes outside the writable roots, writes to `.git/hooks`/`.git/config`/
     `.agent-smith`, reads of denied globs as regexes, network, and access to other processes). With a backend,
     `auto` mode runs commands without asking. `smith sandbox` shows the spec; `smith sandbox run -- …` runs a
     line in it. Adversarial suite in `crates/smith-cli/tests/sandbox.rs` (`SMITH_REQUIRE_SANDBOX=1` in CI).
     Since: rlimits for sandboxed commands and MCP servers (`[sandbox.limits]`: processes, file size, memory on
     Linux, CPU time); on Linux, where Landlock can't deny inside a writable root, `smith_sandbox::Guard`
     snapshots `.git/hooks`, `.git/config` and `.agent-smith` before each command and puts back what it changed;
     `mode = "container"` for smith running inside a container. Still open: cgroup limits for a command's whole
     process tree.
  4. *(done)* Audit log: `smith-tools::AuditLog`, JSON lines per workspace under the state dir, a `decision`
     entry before each call runs (input with long strings hashed, verdict, reason, approval) and a `result`
     entry after; a call whose decision can't be recorded doesn't run. `smith audit`. ACP editor I/O through a
     `smith_tools::Editor` the ACP adapter builds from the client's capabilities: the workspace reads and
     writes file text through it after its own checks (blocking tool threads wait on the async request), and
     `shell` runs `smith __sandbox-exec --b64 <spec>` (`env -i` when no sandbox helper is in use) in a client terminal, shown in the tool call via
     the `CALL_ID` task-local. The terminal is released (killing the command) however the call ends.
  Since: deny and ask rules match a command however it is spelled (`git -C dir push`, `git push -f`, `rm -r
  -f`), allow rules only their exact prefix; tool output is scanned for secrets before the model sees it
  (`policy.redact_secrets`); and checkpoints cover commands as well as edits: `Workspace::before_command` stats
  the workspace's files (keeping copies of new or changed ones, up to 8 MiB each, under the checkpoint store)
  and `after_command` records the originals of whatever the command changed, removed or created.
- **Phase 4 — MCP:**
  1. *(done)* `smith-mcp`: a small synchronous JSON-RPC client for the stdio transport (reader thread routing
     responses by id; server requests answered "method not found"; paged `tools/list`; `tools/call` text
     content). Servers start in parallel per session, wrapped in the command sandbox (`network` per server),
     with the command environment plus their configured `env` (secret references resolved). Tools are
     `server__tool`, kind `External` (approved like commands), descriptions capped. Name + description + schema
     are pinned by SHA-256 in `<state>/mcp-pins.json` on first use; new or changed tools are withheld until
     `smith mcp pin`. `smith mcp list`. Output size is capped by the session like any tool.
  2. *(done)* Remote servers: the client is split into the protocol and a `Transport` (stdio, streamable HTTP).
     HTTP runs on a static tokio runtime inside `smith-mcp` that the synchronous client blocks on: JSON or SSE
     answers, server requests answered "method not found", `Mcp-Session-Id` kept and renewed on 404,
     `MCP-Protocol-Version` sent, no redirects, DELETE on drop. Credentials: configured `headers`
     (`${env:…}` templates) or OAuth (`smith mcp login`): RFC 9728 resource metadata → RFC 8414/OpenID metadata →
     RFC 7591 registration → authorization code + PKCE S256 with an RFC 8707 `resource`, redirect to a loopback
     listener; tokens in `<state>/mcp-auth.json` (0600) per server name + URL, refreshed on expiry or a 401.
     Remote tools are `ToolKind::Network` (always ask), or `RemoteAutoApproved` with `auto_approve` (auto mode
     runs them).
  3. *(done)* On-demand tools: `Session::with_deferred_tools` keeps tools out of requests and adds a
     `tool_search` tool (keyword or `select:` names, read-only) that loads matches for the rest of the session;
     the tool list is rebuilt each turn. `[mcp] tool_loading` (`auto` past `lazy_over` tools). Servers passed in
     ACP `session/new` (stdio and HTTP; `mcpCapabilities.http` advertised; SSE reported as skipped) start with the
     configured ones: stdio sandboxed without network, HTTP never auto-approved, configured names win,
     `[mcp] editor_servers` to turn off (an untrusted project may only turn it off).
- **Phase 5 — TUI.**
  1. *(done)* `smith` with no command: a `ratatui` + `crossterm` UI on the alternate screen. The session runs in
     its own task and streams `AgentEvent`s to the UI; approvals arrive on a channel and show as a popup
     (allow, deny, or always allow the request's scope); Ctrl+C cancels a prompt; `/undo`, `/clear`, `/help`,
     `/quit`; prompt history, multi-line input and bracketed paste. The event loop is generic over the backend
     and input stream, so tests run it on `TestBackend` with scripted keys.
  2. *(done)* Startup and models. A generic `Picker` (full screen via `Tui::pick`, or over the chat) drives:
     the trust prompt (shows the project file; trusting pins the hash of the bytes shown); first-run setup when
     `default_model` is missing or names an unknown provider (the CLI's `models::find` lists configured models,
     loopback OpenAI-compatible servers' models via LM Studio's `/api/v0/models` or `/v1/models` + Ollama's
     `/api/ps`, an unconfigured LM Studio on :1234, and hosted providers with a key in the config or the
     environment, asked at their own API only; the list also takes an API key through a hidden `SecretInput`,
     checked by listing the provider's models and stored in the OS keyring; the choice is written with
     `toml_edit`, validated, and put back if it doesn't load; `smith acp` starts on `models::first_choice` instead,
     since an editor can't show the picker); and `/model`, through the
     `SessionHost` trait the CLI implements (`models`, `switch_model`): `Session::switch_model` swaps provider and settings and keeps the conversation.
  3. *(done)* Modes. Shift+Tab and `/mode` switch between ask, auto-edit, auto and plan (read-only via
     `/mode`): `SessionHost::set_mode` rebuilds the policy (`Policy::with_approval`) and the system prompt
     (`Session::set_approval`). Plan mode runs read-only with `prompts/plan.md` appended; a finished answer
     there opens a picker to carry the plan out, which switches mode and sends the go-ahead.
  4. *(done)* Diffs. `Tool::preview` works out an edit's unified diff before it runs (`smith_tools::unified_diff`,
     on `similar`); it rides on `AgentEvent::ToolCall` and `ApprovalRequest`, so approvals and the transcript
     show it. A full-screen viewer shows long diffs (`v` in an approval), the latest tool call (Ctrl+O) and
     `/diff`, which runs git with external diff drivers, textconv and fsmonitor off (it runs unsandboxed).
  5. *(done)* Saved conversations. `smith_core::SessionStore` writes one JSON file per conversation
     (`<state>/sessions/<workspace key>/<id>.json`, rewritten atomically after each prompt, 0600, newest
     `sessions.keep` kept). `SessionHost::{save_session, saved_sessions, resume_session, new_session}`; resuming
     calls `Session::restore` and rebuilds the transcript from the messages. `/resume`, `/new`, `--continue`,
     `--resume <id>`. ACP sessions use the same store, ids and all: `session/list`, `session/load` (replays the
     messages as updates), `session/resume`, `session/close`, `session/delete`.
  6. *(done)* Several chats. `Session::sibling` makes another session on the workspace (same provider, tools,
     policy, audit log, checkpoints; its own conversation and `Workspace::sibling` read-tracking). Siblings
     share an edit lock: a prompt takes it before its first Edit / Execute / External call and holds it to the
     end, so changes take turns; a waiting chat gets a notice. In the TUI each chat has its own `App`, worker
     and approval queue, tagged into one event loop; `Host::fork` gives each its own model, mode and saved
     conversation. Since: a chat can work in its own git worktree (`/worktree new`), for parallel edits:
     `smith-cli/src/worktree.rs` adds it under `<state>/worktrees/<repo>-<hash>/<name>` on branch
     `smith/<name>`, and `Host::worktree_chat` builds a whole new session there (`build_session` with the
     worktree as the working directory: its own policy, sandbox, edit lock, checkpoints and audit log), then
     moves it to the opening chat's model and mode. The agent can't commit (the main `.git` is outside the
     sandbox); `/worktree commit` and `/worktree remove` run git as the user, through the git directory recorded
     when the worktree was made rather than the worktree's `.git` file, with hooks and fsmonitor off.
  7. *(done)* Smaller wins. `@file` completion (fuzzy, over `Workspace::walk_files` minus `read_deny`) and
     attachment, which marks the file as read; `!command` runs in the user's shell (`Session::add_context`
     hands the output to the next prompt); queued prompts; Ctrl+O for a call's whole output; a context gauge
     from `AgentEvent::Usage`'s last-request input tokens and the window.
     Answers render as Markdown (`smith-tui/src/markdown.rs`, on `pulldown-cmark`), wrapped by the TUI itself
     so scrolling still counts lines.
     A side panel (`smith-tui/src/panel.rs`; F2): `AgentEvent::Usage` carries each request's `Speed`;
     `SessionHost::server` asks the current model's loopback server (LM Studio's `/api/v1/models`, Ollama's
     `/api/ps`, llama.cpp's `/props`); `sysinfo` plus `ioreg`/`nvidia-smi`/sysfs read the machine. Its Chats section lists the chats and
     `SessionHost::saved_sessions` minus those open (`SessionHost::conversation`); clicks map to rows via `panel::target_at`.
  8. *(done)* Rewind. `Session` keeps a `PromptMark` per prompt (where it starts in the conversation, as
     typed, and its checkpoints; saved with the conversation). `Session::rewind` truncates the conversation
     and/or undoes those checkpoints newest first, under the edit lock; marks a conversation-only rewind
     drops hand their checkpoints to the prompt before, so earlier rewinds still reach those changes.
  9. *(done)* To-do list. `todo_write` (a `Read`-kind tool, so never asks) only checks and acknowledges the
     list; the list is the latest call in the conversation (`Session::todos`), so resume, rewind and new chats
     need no other state. The session emits `AgentEvent::Todos` after a successful call: the TUI shows it in
     the side panel, ACP sends a `plan` update, `smith exec` a status line.
  10. *(done)* Goal mode. `Session::run_goal` runs prompts ("rounds") until the goal is met: the `--until`
      command passes (run with the `shell` tool, in its sandbox, without approval, audited), no to-do item is
      open, and without a command the model ends with `GOAL: DONE`. Otherwise the next round's prompt gives the
      reasons. It stops on `GOAL: BLOCKED`, `STALL_ROUNDS` rounds without progress, `max_goal_rounds`, or a
      round that stops early. `AgentEvent::Goal` reports each step; the TUI (`/goal`), `smith exec --goal
      [--until]` and ACP (`/goal`, advertised as an available command) share it.
  11. *(done)* Custom slash commands. `smith_core::load_commands` reads `<workspace>/.agent-smith/commands/*.md`
      and `<user config>/commands/*.md` (a subdirectory is a `dir:` namespace; the project's replace the user's;
      front matter gives `description` and `argument-hint`). `Commands::expand` fills `$ARGUMENTS` and `$1`–`$9`
      (or appends the arguments). Files are read again after every prompt and when the `/` popup opens. The TUI
      lists them in the popup and `/help` (never over a built-in name) and labels the prompt with what was typed,
      so `/rewind` brings the command back; `smith exec "/name args"` and ACP expand them too, and ACP
      advertises them. A command only makes a prompt: everything it leads to goes through the policy.
      `/init` (write or update `AGENTS.md`) and `/review` (review uncommitted changes or a named target,
      without editing) ship as `builtin_commands`, replaced by a file of the same name.
  12. *(done)* Hooks (`[[hooks]]`, `smith_core::Hooks`): `after_edit` (after a successful `ToolKind::Edit` call,
      matched by `paths` globs, `{files}` filled in; failures and changed files are appended to the result),
      `before_command` (before a `shell` call, `{command}` filled in; failing blocks it), `prompt_end` (when the
      model ends without tool calls; failing pushes the output as a user message, at most
      `MAX_PROMPT_END_RETRIES` times). They run through `Session::run_user_command`, shared with the goal check:
      the shell tool, sandboxed, unapproved, audited, under the edit lock unless the prompt holds it.
  13. *(done)* Subagents: the `subagent` tool (`subagents = true`), handled by the session rather than a
      `Tool`: `Session::run_subagent` starts a session from the template (same provider, tools, policy,
      approver, hooks; no `subagent` tool; a note added to the system prompt), runs the task, and returns its
      final text. Usage and tool-call counts carry over both ways, its checkpoints join the parent's prompt
      mark, the parent hands it the edit lock and takes it back at the end, and its tool calls are forwarded with
      `<call id>/` ids.
      `[models]` gives some of the work to other models (`smith_core::RoleModel`), all set up when the session
      starts (`models::set_up_roles`), so a missing key shows then and not in the middle of the work. `subagent` and
      `compact` are the session's (`with_role_models`), and their usage is priced as theirs. For `plan` the host
      calls `Session::lend_to` and `take_back`: the session keeps the chat's own model with what it was sent of the
      conversation, so passing through plan mode doesn't lose a summary, and `switch_model` forgets it.
      Named agents (`smith_core::agents`, `.agent-smith/agents/*.md`) are read with the skills at each prompt and
      listed in the `subagent` tool. One names a role, never a model, and `SessionTemplate::keep_tools` drops the
      tools it doesn't list before its session is made, so a call to one is an unknown tool.
  14. *(done)* Skills (`smith_core::skills`): `load_skills` reads `<user config>/skills/*/SKILL.md` and
      `.agent-smith/skills/*/SKILL.md` at the start of each prompt; with any, the session offers a `skill` tool
      whose description lists them. It's handled by the session (like `subagent`): it returns the instructions
      and the list of the skill's other files, or one of them. Skills and commands are also read from `.agents` and
      `.claude`, in the project and the home directory (`smith_core::Sources`, `[skills] sources`); the first
      folder with a name wins. The list's descriptions are cut to fit the context window.
      Instructions from subfolders (`AGENTS.md`, else `CLAUDE.md`) are put after the first result from there,
      never into the system prompt, whose change would make a local server read the conversation again.
      Prompts and resources of MCP servers reach a session through the `smith_tools::Server` trait
      (`Session::with_servers`, `session/servers.rs`), which `smith-mcp` implements. `Session::prepare_prompt` turns
      a typed line into what is sent, for every front end. A tool leaves images of its result in `IMAGE_SINK`; they
      follow the turn's results in the same message.
  15. *(done)* Web search (`smith_tools::WebSearch`, `web_search`, made in `smith-cli/src/web_search.rs` when
      `[web_search]` names a service): Brave or SearXNG, through an `Egress` that lets that one host be private.
      Web fetch (`smith_tools::WebFetch`, `web_fetch`): reqwest through `smith_tools::Egress` (a resolver
      that returns only public addresses, `localhost` excepted; proxies from the environment only, checked per
      request), redirects followed by hand only on the same host and checked per hop, a
      5 MiB cap, htmd for HTML → Markdown (skipping scripts, navigation, footers, forms), and pages of 40 000
      characters through `start`. Its `Action` carries the host; `Policy::authorize` checks `policy.web`
      (deny, then the read-only floor, then allow) before the `Network` kind's "always ask".
  16. *(done)* Installers: `dist` builds release archives for macOS, Linux (musl) and Windows on a version tag,
      with shell and PowerShell installers, checksums signed with minisign and GitHub attestations
      ([RELEASING.md](RELEASING.md)).
      Signing, notarization and a Homebrew tap wait for the maintainer's accounts.
  17. *(done)* Loaded context: `smith_core::ContextProbe`, implemented by the CLI for OpenAI-compatible servers
      on loopback (the side panel's `server_status`). Before each prompt the session asks what context the
      model is loaded with and uses it as the window (resizing the budget, keeping the bytes-per-token estimate),
      with a notice comparing it with the configured `context_window`. `/reload [tokens]` (`SessionHost::reload_model`) loads the model
      again through LM Studio's `/api/v1/models/unload` and `/load` (unload first, so two copies never share
      memory) and sets the session's window to the loaded `context_length`.
  18. *(done)* Several projects. `Host::open_workspace` (`/open <path>`) and `Host::worktree_chat` with a
      repository (`/worktree new --repo`) build a session from that folder's own configuration
      (`build_session_with` with its `cwd`: its trust, policy, sandbox, audit log; the opening chat's model is used
      only when the folder names none), and `NewChat::status` gives the footer that project's model, mode and
      folder. `smith-cli/src/edit_locks.rs` hands every session built for the same folder the same edit lock, so
      chats on one folder take turns however they were opened, and chats on different folders don't wait.
      The agent can start sessions with `spawn_session`: a `Tool` made per session by `Session::spawn_tool` when a
      frontend gave it a `SessionSpawner` (`with_spawner`; siblings, template sessions and subagents never inherit
      one), so a call goes through `Policy::authorize` like any other. Its `ToolKind::Spawn` always asks (even in
      auto mode), is refused in read-only, has no "always allow" scope, and carries the folder (and a probe child
      path) as reads so `read_deny` applies. The TUI's `ChatSpawner` sends `Report::Spawn` to the chat list, which
      checks `max_child_sessions` against the chat's open children, opens the session through the same host
      methods, starts it on its prompt as a tab (the screen stays), and answers the call. A child chat has no
      spawner, so they never chain; the parent gets a note when a child's prompt ends, but the model is never told
      its result.
  19. *(done)* Context breakdown. `Session::context_breakdown` sizes what the next request would carry, by
      category (system prompt, `AGENTS.md`, built-in, MCP and skill tool definitions, and the history split into
      prompts, replies, tool calls, tool results and images), from the session's own data: no request, no tool,
      no approval. Bytes become tokens with the bytes-per-token figure the provider's counts taught the budget.
      `/context` shows it as a page (the text comes from `smith_core::context_report`, so editors get the same table over ACP as a message); the worker also sends it after every job for the side panel.
- **Phase 6.** *(done)* Compaction and session resume (above); stuck detection beyond identical calls (below).
  *(done)* Reasoning round-trip: Anthropic models get adaptive thinking on 4.6 and later (a `budget_tokens`
  budget from the effort before that); `thinking` and `redacted_thinking` blocks keep their signatures and go
  back unchanged. Responses API reasoning items (`api = "responses"`; encrypted from OpenAI, `store: false`)
  do the same. Since such blocks are valid only for the conversation and model that produced them, the session
  strips them all when the model, system prompt or tools change, or when trimming edits old messages, and
  resends once without them if a provider still refuses one. What Chat Completions providers want back
  (`ChatFields`: Gemini's thought signatures, `reasoning_content`, `reasoning_details`, Mistral's thinking) isn't
  bound to the prompt, and Gemini 3 and DeepSeek refuse a conversation without it, so it is tagged with its
  provider and model instead: it stays through those changes and goes only to the model that wrote it. Gemini
  calls with no signature (from another model, or an older save) carry Google's documented stand-in.
  *(done)* Built-in prices and context windows (`smith_config::known_model`), priced request by request so
  cache reads and long-prompt tiers count; config overrides them field by field.
  *(done)* ACP config options: mode, model (what `/model` lists, through `smith_acp::SessionControls`, which
  the CLI implements with the `SessionHost` the TUI uses too) and effort, plus session modes for older clients.
  *(done)* `smith eval`: tasks in `evals/` (`task.toml` + `files/`), each run in a fresh temporary git
  repository and judged by a check command run in the sandbox.
  *(done)* `smith update`: the release for this platform from github.com (the tag `releases/latest` redirects
  to, not GitHub's rate-limited API), checked against its minisign-signed
  `sha256.sum` (key compiled in, `minisign-verify`) and, when `gh` is ready, its build attestation, unpacked in-process (`tar` + `lzma-rs`; Windows' `tar.exe` for zip),
  version-checked, and renamed over the binary the installer's receipt names.
  Open: a native Windows sandbox (AppContainer) or a WSL backend; a VS Code extension of its own; signing and
  notarizing releases (needs the maintainer's accounts).

## Limits

Configured in `[limits]`. Enforced by the core, not the model. `max_turns` and `max_duration_secs` apply per prompt;
the rest per session. Every tool call always gets a result (a "not run: …" error when a limit stops the batch), so
the conversation stays valid. `max_cost_usd` needs the model's price: built in for current Claude models and
`gpt-5.2`, otherwise from config.
`max_turns`, `max_tool_calls`, `max_tokens` (session total), `max_cost_usd`, `max_duration_secs`,
`tool_timeout_secs`, `max_tool_output_bytes`, `stuck_repeat_threshold`, `max_goal_rounds` (prompts per `/goal`).

Stuck-detection signals (`smith-core/src/stuck.rs`), each nudging the model at `stuck_repeat_threshold`
repetitions and stopping the prompt at twice that: the same tool call with the same arguments; the same two or
three calls repeated in a cycle (an edit and its revert, edit → build → test); failing calls of one tool that keep
failing the same way, whatever their arguments (the same first sentence of the error, numbers aside); the same text before each turn's tool calls. A command
blocked on stdin is prevented up front (`CI=1`, `GIT_EDITOR=true`, `PAGER=cat`, closed stdin). Not a signal:
"no workspace change across K turns", since reading and searching for a while is normal.

## Things deliberately not in the core

- Running inference. Local models are reached over HTTP ([ADR 0006](adr/0006-connect-only-local-models.md)).
- Docker as a requirement ([ADR 0003](adr/0003-native-binary-docker-for-dev-and-sandbox.md)).
- Our own project-instructions format. We read `AGENTS.md`, or `CLAUDE.md` without one.
