# Terminal UI

[← README](../README.md)

Run `smith` with no command, in your project:

```bash
smith                          # or: smith --model ollama/qwen3-coder --approval auto-edit
```

- [Approvals](#approvals)
- [Keys](#keys)
- [Commands](#commands)
- [Plan mode](#plan-mode)
- [Goal mode](#goal-mode)
- [Attaching files and running commands](#attaching-files-and-running-commands)
- [Compacting](#compacting)
- [Several chats](#several-chats)
- [Chats in other projects](#chats-in-other-projects)
- [Chats in their own worktree](#chats-in-their-own-worktree)
- [Sessions the agent starts](#sessions-the-agent-starts)
- [Saved conversations](#saved-conversations)
- [The side panel](#the-side-panel)
- [Reading the context page](#reading-the-context-page)
- [Notifications](#notifications)
- [First run](#first-run)
- [Untrusted projects](#untrusted-projects)

The model's answer streams into the transcript as rendered Markdown (headings, emphasis, code blocks, lists,
quotes, links and tables), with each tool call and the first lines of its output. Edits show their diff in the
transcript too.

## Approvals

When a call needs approval, a popup shows what it is and why, and for file edits the diff:

| Key | |
|---|---|
| `y` | allow it |
| `n` | deny it |
| `f` | deny it and send inline feedback telling the agent why or what to do instead |
| `a` | (when offered) allow that command or tool for the rest of the session |
| `v` | show a long diff in full (`s` toggles side-by-side split view, `/` searches, `c` copies) |

What needs approval depends on the [approval mode](safety.md#approval-modes).

## Keys

The bottom line shows the model, mode and project, then the key hints (`/help`, Shift+Tab mode, or Ctrl+C while
working). On a narrow terminal the hints go first. When the model runs on a local server, the footer shows `● lmstudio` while
that server answers and `○ lmstudio not running` when it doesn't. smith checks while idle (every `[server] check_every`
seconds, 10 by default) and after each prompt. In `/model`, a configured local server that isn't running keeps its
models, marked "not running", and a prompt that fails because the server is down says how to start it. Your prompts show shaded across the row in the transcript.

| Key | |
|---|---|
| Enter / Alt+Enter | send / new line (pasted text keeps its newlines); while a prompt runs, Enter queues the next |
| `/` | list the commands with what each does (Enter runs one, Tab completes it to add an argument) |
| `@` | complete a workspace file or folder path (fuzzy; folders end in `/`; Tab or Enter takes it, Esc closes) |
| Ctrl+C | cancel the running prompt; when idle, clear the input, then quit |
| Shift+Tab | switch mode: ask → auto-edit → auto → plan |
| Up / Down | move across lines in a multiline prompt, or recall earlier prompts |
| Ctrl+← / →, Alt+B / F | jump a word backward / forward |
| Ctrl+W, Alt+Backspace, Alt+D | delete a word backward / forward |
| Ctrl+A / E, Ctrl+U / K | line start / end, kill to line start / end |
| `/` (in `/model`, `/resume`, `/rewind`) | fuzzy-filter the list (Esc clears the filter) |
| PageUp / PageDown, Shift+↑ / ↓, mouse wheel | scroll the transcript (on a Mac without PageUp: Fn+↑ in iTerm2, Shift+Fn+↑ in Terminal.app) |
| Ctrl+P | open the command palette (fuzzy-search commands, modes and actions) |
| Ctrl+F | search the transcript (`↑↓`/Enter step through matches, Esc closes) |
| Ctrl+O / click a tool call | open the latest (or clicked) tool call in full (`/` searches, `s` toggles split diff, `c` copies, Esc closes) |
| Ctrl+T / click thinking | expand or collapse thinking blocks |
| Ctrl+R | fuzzy-search prompt history (persisted across sessions when saving is on) |
| Ctrl+G | edit the prompt in `$VISUAL` or `$EDITOR` |
| Alt+↑ / Alt+X | edit or drop queued prompts shown in the queue bar while a prompt runs |
| F2 or `/panel [width]` | show or hide the side panel (floats as a drawer on narrow windows; drag its left border or press `Alt+[` / `Alt+]` to resize; wheel scrolls) |
| Ctrl+N | open another chat on the same workspace |
| Alt+1…9, Alt+← / →, a click on its tab | switch chats (or `/chat <n>`, for terminals where Option isn't Meta; `‹` / `›` scroll overflowing tabs) |

smith takes the mouse for wheel scrolling, so to select text hold Option while dragging (iTerm2), Fn
(Terminal.app) or Shift (most other terminals).

Prompt history is saved as typed, without redaction, so a secret pasted into a prompt is stored in plain text in
`history.jsonl`. Keep secrets out of prompts, or turn saving off if you paste them.

## Commands

| Command | |
|---|---|
| `/model` | pick another model; see [switching models](models.md#switching-models) |
| `/provider add` | add a model provider: an API key, a cloud, a company gateway; see [adding a provider](models.md#adding-a-provider) |
| `/trust` | how much the agent may do in this workspace without asking; see [trust levels](safety.md#trust-levels) |
| `/effort` | how hard the model thinks; see [effort](models.md#effort-thinking) |
| `/reload` | reload an LM Studio model with the configured context; see [models](models.md#local-models-need-a-bigger-context) |
| `/mode` | list or switch modes (`/mode plan`, `/mode read-only`, …) |
| `/diff` | the workspace's uncommitted changes (`git diff` against `HEAD`, plus untracked files) |
| `/context [all]` | what fills the context window: a bar and a table by category (system prompt, `AGENTS.md`, tools, MCP tools, skills, your prompts, replies, tool calls, tool results, images), the largest tools and tool results, and tips where a category is large. `all` lists every item. The numbers are estimated from sizes and calibrated by the token counts the provider reports; the page says so. It runs after a running prompt finishes |
| `/copy [code\|all]` | copy the last reply, last fenced code block, or whole conversation to clipboard (native OS clipboard locally, OSC 52 over SSH) |
| `/undo` | revert the files the last prompt changed |
| `/rewind` | go back to before an earlier prompt (below) |
| `/new` or `/clear` | start a new conversation |
| `/resume` | pick up a saved conversation |
| `/goal` | keep the agent working until a goal is met (below) |
| `/compact` | summarize the conversation to free context (below) |
| `/chat`, `/open`, `/worktree` | several chats, in other projects too (below) |
| `/panel [width]` | show, hide, or resize the side panel |
| `/init`, `/review` | built-in prompts; see [customizing](customizing.md#built-in-commands) |
| `/help` | the keys and commands, as a page you scroll (Esc closes) |
| `/quit` | |

Your own commands show up here too: see [custom commands](customizing.md#custom-commands).

**`/rewind`** lets you pick an earlier prompt, then whether the conversation, the files the agent changed since,
or both go back. The prompt returns to the input to edit and send again.

## Plan mode

Shift+Tab, or `/mode plan`: the agent only reads, then ends its answer with a numbered plan. When it finishes,
smith asks whether to carry the plan out, in auto-edit or ask mode, or to keep planning.

Plan mode can have a model of its own, `[models] plan` ([models](models.md#a-model-for-each-kind-of-work)).

## Goal mode

```
/goal <what to achieve> [--until "<command>"]
```

Keeps prompting the agent until the goal is met, for work a model tends to stop halfway through.

**After each round smith checks:**

- the `--until` command must succeed (exit code 0);
- the agent's to-do list must be finished;
- without a command, the agent must end with `GOAL: DONE`.

If not, the next round's prompt says why (the command's failing output, the open items).

**It stops when:**

- the goal is met;
- the agent ends with `GOAL: BLOCKED: <why>` (it needs you);
- 3 rounds pass with no progress (no successful edit or command, the same check result, the same to-do list);
- `limits.max_goal_rounds` (20) is reached, or any other limit;
- you press Esc or type `/goal stop`.

The `--until` command runs in the sandbox like the agent's commands, without asking (you typed it), and is
written to the audit log.

Each round is a prompt, so `/rewind` works (the first one brings `/goal …` back), and in ask mode each edit and
command still waits for you: use auto-edit or auto to let it run. `/goal` alone shows where it stands; the
status line shows the round and the side panel the goal. Editors get it as a `/goal` command over ACP, and
scripts as [`smith exec --goal`](exec.md#goals).

**One item at a time.** With `[harness] step_mode = "goal"` (off by default), the first round only makes the
to-do list (it ends as soon as the list is written), and each later round does one item in a fresh context: instead of the whole
conversation, the model gets notes smith writes on the work so far (the goal, the to-do list, the files changed
and read, the last commands) and the item to do. A small model is often sharper that way than in a window full of
the earlier items' searches and retries. The conversation is still kept whole, for `/rewind` and saving. Each round
gets an item it hasn't had yet, even if the model didn't mark the last one done, and ends as soon as the model
marks its item completed, or writes a list without it that starts another item, so the next item also starts
fresh. A model that writes the list again with only some
of the items (often just the one it was given) doesn't lose the rest: smith keeps the goal's list and merges
each new list into it, and the left-out items stay open. A round that makes progress
doesn't count against `max_goal_rounds` (up to one per item), so a goal of six items takes about seven rounds;
rounds without progress still end it. Set it for one model with `harness = { step_mode = "goal" }` on its entry.

## Attaching files and running commands

**`@path`** in a prompt attaches that file's contents (up to 100 KB each), and the agent counts it as read, so
it can edit it straight away. Files `read_deny` covers aren't listed or attached.

**`@server:uri`** attaches a resource of an [MCP server](mcp.md#prompts-and-resources).

**`@folder/`** lists the files in that folder by name (up to 200, from the workspace only), so the agent knows what is
there and reads the ones it needs. The contents aren't attached, to keep the prompt small.

**Images.** `@shot.png` (PNG, JPEG, GIF or WebP, up to 3.75 MB) attaches an image for models that take them. It
can be anywhere by an absolute or `~/` path, `@"…"` quotes a path with spaces, and dragging an image file into
the terminal types its mention for you. Old images are the first thing dropped when the context window fills up.

**`!command`** runs a command in your own shell in the workspace, like a terminal would (no approval and no
sandbox, since you typed it; Ctrl+C stops it), shows its output, and gives it to the model with your next
prompt. Secrets in that output are redacted on screen and for the model, as in any tool result.

Prompts sent while one is running wait their turn; if that one fails or is cancelled, they come back to the
input. The status line shows how full the model's context is (yellow from 60%, red from 85%).

## Compacting

`/compact` replaces the conversation with the model's summary of it (what you asked, what was done, where things
stand, what's next), freeing the context window for more work. `/compact the API design` says what to keep
especially. The to-do list stays. The conversation itself is kept: `/rewind` can still go back to a prompt before
the compaction, and then the whole conversation from there is sent again.

It also happens on its own before a prompt when the conversation would fill 80% of the window, for models not on
your machine. A local model can take minutes to summarize a full window, so for those smith **packs** instead:
before any request that would fill 80%, it replaces the earlier turns with notes it writes itself, with no
model call, and keeps the latest turns as they are (about a third of the window). The notes list what you asked,
the latest to-do list, the files changed and the files read (to read again if needed), the last commands with
how they ended and the error lines of a failing one, and short pieces of what the model said. What the model
read in a file it didn't change is not kept, only that it read it. When even that isn't enough in the middle of
a prompt, smith packs or compacts and goes on rather than stopping (at most three times a prompt).

Packing is optional. Settings, under `[compaction]`: `auto` is `remote` (the default: summaries for models not
on your machine, packing for local ones), `always` (a summary for every model), `pack` (packing for every model)
or `never` (neither; only old tool output is elided, and a prompt that no longer fits stops); `at_percent` (10
to 95) sets when. `/compact` always asks the model for a summary. Editors get `/compact` too.

## Several chats

Ctrl+N (or `/chat new [name]`) opens another chat on the same workspace, with the same model and mode. A tab bar
lists them, marking the ones working (●) or waiting for an approval (?). Its **+** opens a chat, and the **×** after
the active chat closes it; closing a working chat asks first, since it stops that chat's prompt. Each has its own
conversation, saved separately.

Chats read freely, but **only one changes the workspace at a time**: the first prompt to edit a file or run a
command holds the workspace until it finishes, and another chat's edit waits for it (and says so).

- `/chat` lists the chats;
- `/chat close` closes this one;
- `/undo` reverts the latest prompt's changes, from whichever chat made them.

## Chats in other projects

`/open <path>` opens a chat in another folder and switches to it: `~` is your home, a relative path starts from
this chat's workspace, and a symlink is followed once, so the folder shown is the one that opens. Press Alt+1…9
or click a tab to move between projects, as with any chats.

The new chat is a session of its own, built from that folder as if you had started `smith` there: its
configuration, trust, rules, sandbox, audit log and saved conversations are the folder's, and its tab and footer
show its own model, mode and folder. Nothing carries over from the chat you opened it from, **not even its
mode**: a chat opened in a project whose config asks for `auto` mode starts in the mode its trusted settings
give (an untrusted project's config can only narrow what you allow, and says what it ignored). Chats in
different folders change files independently; chats on the *same* folder still take turns, even when one
was opened with `/open`.

## Chats in their own worktree

To have two chats change files at the same time, `/worktree new [name]` opens a chat in a new git worktree: a
separate checkout of the repository, on a new branch `smith/<name>` from the current commit (uncommitted changes
in your checkout aren't in it), kept under the state directory (`~/.local/state/agent-smith/worktrees/`).

That chat has its own sandbox, checkpoints and audit log, and never waits for the others. Its agent can't commit
(the repository's `.git` is outside its sandbox); you do:

- `/worktree` shows where the chat works and what it changed (in the main checkout: smith's worktrees of the
  repository);
- `/worktree commit [message]` commits everything in the worktree to its branch; merge it from your checkout
  (`git merge smith/<name>`) when you're happy with it;
- `/worktree remove` deletes the worktree and closes the chat, keeping the branch (`--force` even with
  uncommitted changes).

`/worktree new --repo <path> [name]` makes the worktree from another repository instead (the path in double
quotes if it has spaces). That chat is a session of that project, like one from `/open`, and starts in its own
configured mode and model.

Quitting smith leaves worktrees as they are: `cd` into one and run `smith --continue` to carry on there. A
trusted project config is trusted in its worktrees too, as long as it's the same file.

## Sessions the agent starts

With `max_child_sessions` above 0 (the default is 3), the agent has a `spawn_session` tool for work that should
run in parallel: another project, or a separate git branch. It takes a `prompt` (the new session sees nothing
else), a `path` (default: this workspace), `worktree` (a new git worktree of that folder's repository) and a
`name` for the tab.

- **Every start asks you first, in every mode but read-only (where it's refused), and "always allow" is never
  offered.** The prompt shows the folder and the new session's first message.
- The new session opens as a tab next to the chat, without taking the screen, and runs its prompt on its own.
  It has the folder's own configuration and approvals; they ask in its tab (marked **?**).
- The agent gets back only where the session is. It isn't told what the session does or finds: you read that in
  its tab, and the chat that started it notes when it finishes.
- A session the agent started can't start more, and a chat's agent can have at most `max_child_sessions` of them
  open at once; close one with `/chat close` to make room. `max_child_sessions = 0` turns the tool off. An
  untrusted project's config can lower the number, never raise it.
- Editors (`smith acp`) and `smith exec` don't offer the tool: they have no place to show a new session.

## Saved conversations

Each conversation is saved after every prompt, under the state directory
(`~/.local/state/agent-smith/sessions/`, one folder per workspace).

- `/resume` lists this workspace's, newest first (editor chats over ACP too);
- `smith --continue` (`-c`) starts with the latest;
- `smith --resume <id>` starts with a given one.

Resuming brings back the messages, not the files: they stay as they are now. With the same model, it also sends
what was sent before (old output trimmed, or a summary), so a local server that still holds its work for that
can carry on without reading it all again. With a model with a larger window, the trimmed output comes back.

The files hold whatever the model read, so they are readable only by you (0600) and only the newest 50 per
workspace are kept. `[sessions] save = false` turns saving off and `keep` changes the number.

To delete one, open `/resume`, pick it, and press **d**. A confirmation comes first, since the file can't be recovered.
The conversation your chat is in can't be deleted this way: start a new one with `/new` first. If another open chat
is on the deleted conversation, its next save writes it again.

From the shell, `smith sessions list` shows every workspace's saved conversations, newest first, and
`smith sessions delete <id>` removes one.

## The side panel

F2 or `/panel` (docked on the right in windows at least 100 columns wide, or as a floating drawer on narrower windows; drag its left border, press `Alt+[` / `Alt+]`, or run `/panel <width>` to resize, and scroll with the mouse wheel). From top to bottom:

1. **To-do list**, when the model keeps one for multi-step work (▶ in progress, ○ to do, ✓ done; with the panel
   hidden, the status line shows "to-do 2/5 done"). The list belongs to the chat's conversation: each chat has
   its own, and resuming or rewinding a conversation brings back its list. Editors get it as an ACP plan.
2. **Chats** (● working, ? waiting for you) and this workspace's recent saved conversations. Click a chat to
   switch to it, or a saved one to open it in a new chat. A conversation is only ever open in one chat;
   `/resume` of one that's open switches to that chat.
3. **Model**: how fast it answered the last request (tokens a second, and the wait for the first one) and how
   full its context is. For a model on LM Studio, Ollama or llama.cpp on this machine: what that server has
   loaded (size, quantization, the context it was loaded with, flagged when your config says otherwise, and
   when it unloads). Under the gauge, a bar and a row per category of what fills the window (system prompt,
   `AGENTS.md`, tools, MCP tools, results, and so on, with the answer's reserve and what is free); click it for
   the `/context` page. It is read after each prompt or command, so while a prompt runs it shows the state
   before it. On a narrow panel the percentages drop first.
4. **System**: CPU, memory and GPU use with a short history (the GPU from `ioreg` on macOS, `nvidia-smi` or the
   AMD driver on Linux).

It refreshes every 2 seconds, and only while shown. Servers are only asked when they're on a loopback address.

## Reading the context page

`/context` (or a click on the panel's context rows) answers "what is using my window?". A sample:

```text
7.7k of 10.0k tokens used (77%)
[██████▓▓▓▓▓▒▒▒▒░░░░░░░░▟▟▟▟▟▟▟▟▟▟▟▟▟▟·|····~~~~~]
  | compacts automatically here   ~ kept for the answer   · free

█ System prompt                         1.2k   12%
▓ Project instructions                  1.1k   11%
▒ Tools                                  900    9%
      shell                              300
░ MCP tools                             1.5k   15%
      github                             900
▟ Tool results                          3.0k   30%
      read_file                         2.0k
~ Kept for the answer                   1.0k   10%
· Free                                  1.3k   13%
```

- **The bar** is the whole window, left to right, one glyph per category (the same glyph marks its row). Colour
  isn't used, so it reads the same in any terminal and copies cleanly (`c`).
- **Used** is what the next request would carry: the system prompt, `AGENTS.md`, the definitions of tools, MCP
  tools and skills, and the conversation split into your prompts, the model's replies, its tool calls, tool
  results and images. Tool and MCP lists show the largest few (MCP tools by server); `/context all` lists every
  item, and tool results name the message they are in.
- **Kept for the answer** is room held back for the reply and a safety margin, so a request never fills the
  window. The `|` in the bar is where automatic compaction starts (see [`/compact`](#commands)).
- **Not loaded yet**: MCP tools that load on demand aren't sent until the model asks for them with
  `tool_search`, so they aren't counted; the page lists them under the table.
- **The numbers are estimates.** smith sizes each part and converts bytes to tokens with a figure it learns from
  the token counts your provider reports, so after the first request they track the real tokenizer. The page says
  whether a count has been learned yet and shows the provider's last count for comparison. Totals can be off by
  tens of percent with an unusual tokenizer, but the shares between categories stay meaningful.
- **Tips** appear only when a category is large:
  - MCP tools over 10% of the window: set `tool_loading = "lazy"` under `[mcp]` so they load on demand;
  - tool results over half of what is used: `/compact`, or let old output drop out when the window fills;
  - `AGENTS.md` (or `CLAUDE.md`) over 10%: a shorter file leaves more room;
  - a nearly full window: `/compact`.

In an editor, `/context [all]` gives the same table as a message ([Editors](editors.md)). Nothing is sent to the
model to make it.

## Notifications

When a prompt finishes or an approval is waiting while the terminal isn't in front, smith tells you: a desktop
notification in iTerm2, WezTerm, Ghostty and kitty, the terminal bell elsewhere (and inside tmux or screen).
Terminals that don't report focus get one only after prompts of 20 seconds or more.

Settings, under `[notifications]`: `when` (`unfocused`, `always`, `never`) and `method` (`auto`, `desktop`,
`bell`).

## First run

With no model set up, `smith` finds what you have (the same list as `/model`) and asks which to use. The list
also offers an API key for each hosted provider not yet in your config (Anthropic, OpenAI, Google Gemini), and
**Look again** for after you start Ollama or LM Studio, so nothing has to be edited by hand.

**Continue with ChatGPT** uses your ChatGPT plan instead of a key: see [models](models.md#your-chatgpt-plan).

**Another provider…** adds a cloud (Bedrock, Vertex AI, Foundry, Azure), a company gateway or another server: see
[adding a provider](models.md#adding-a-provider). Later, `/provider add` does the same.

For an API key, paste it into the hidden input. smith checks it by asking the provider for the models it can use
(at the provider's own API) and lets you pick one; the key is stored in the OS keyring under the provider's name
(`keyring:openai`), and the config only names it. If the keyring isn't available (Linux without a Secret
Service), smith says so: set the provider's environment variable (`OPENAI_API_KEY`…) instead and start again.

Either way smith shows the user config it would write (`default_model`, the provider if new, and the context
window a local server reports) and saves it only when you confirm; your comments in an existing file are kept.
API keys are written as `${env:…}` or `keyring:…` references, never as values. In an editor, see
[Editors](editors.md) ("No model set up yet").

## Untrusted projects

When a project's `.agent-smith/config.toml` sets things an untrusted project can't (allow rules, MCP servers…),
`smith` shows the file and asks before the chat starts: trust it (the same as `smith trust`: pinned to the
file's contents, and asked again when it changes), or start without those settings. See
[project config](configuration.md#project-config-is-untrusted).
