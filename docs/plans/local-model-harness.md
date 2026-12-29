# Plan: Local-model harness for limited-RAM models

[← Architecture](../ARCHITECTURE.md)

Status: proposed; nothing implemented. Code references were checked against 0.12.0.

This plan outlines how `agent-smith` can help small local models (roughly 4B–14B, and constrained 20B–30B models) work reliably under tight RAM and small KV caches (8k–32k tokens), without adding runtime dependencies or relying on the model to manage its own context.

- [Problem and constraints](#problem-and-constraints)
- [What the code does today](#what-the-code-does-today)
- [Core architecture: canonical history vs. sticky model view](#core-architecture-canonical-history-vs-sticky-model-view)
- [Workstream 1: window-aware tool sizing and cleaner ingestion](#workstream-1-window-aware-tool-sizing-and-cleaner-ingestion)
- [Workstream 2: cut small-model retry loops](#workstream-2-cut-small-model-retry-loops)
- [Workstream 3: stale-read elision and deterministic packing](#workstream-3-stale-read-elision-and-deterministic-packing)
- [Workstream 4: harness-driven fresh contexts per step](#workstream-4-harness-driven-fresh-contexts-per-step)
- [Configuration: per-model and per-project](#configuration-per-model-and-per-project)
- [Phased roadmap and evaluation](#phased-roadmap-and-evaluation)
- [Decisions and how other agents do it](#decisions-and-how-other-agents-do-it)
- [Still open](#still-open)

## Problem and constraints

Running local models with limited RAM creates two coupled bottlenecks:

- **Small KV cache and slow prefill.** Context windows are typically 8k–32k tokens, and smaller models lose coherence well before reaching 100% utilization. Any change to the prompt prefix forces a slow re-prefill on local servers (llama.cpp, Ollama, LM Studio).
- **Weaker metacognition.** Small models rarely track how full their window is, struggle to write self-contained `subagent` briefs, and frequently get stuck retrying exact-match edits or re-reading large files.

All changes must preserve `agent-smith`'s core invariants:

- **One choke point.** Every tool call still goes through `Session::execute` → `Policy::authorize` → the sandbox ([architecture](../ARCHITECTURE.md)).
- **Untrusted project configs only narrow.** Any new per-project option must only narrow, or be ignored, in [`apply_untrusted`](../../crates/smith-config/src/load.rs) until `smith trust` ([ADR 0005](../adr/0005-project-rules-only-narrow.md)).
- **One resident local model.** Do not require loading a second helper or summarizer model in RAM ([ADR 0006](../adr/0006-connect-only-local-models.md)).

## What the code does today

The baseline every phase is measured against:

- **One message list.** `Session::messages` is both the canonical conversation record and the exact list sent to the provider: `run_prompt` builds each `ChatRequest` from `self.messages.clone()` ([session.rs](../../crates/smith-core/src/session.rs)).
- **Trimming is destructive but already in one jump.** Before each request, [`Session::fit_context`](../../crates/smith-core/src/session/compaction.rs) calls [`ContextBudget::make_room`](../../crates/smith-core/src/context.rs) only when the request no longer fits `input_budget`. `make_room` rewrites old messages in place, in this order: it removes images, elides tool results, elides long tool inputs, and then shortens long texts, until the request is down to `TARGET_FRACTION` (`0.75`) of the budget. The last message is never touched. Then `strip_thinking` runs over the whole history. Between overflows the prefix does not change, so the KV cache is already reused across most turns. Each overflow costs one full re-prefill and loses the elided content for good, including for `/rewind`, a later `/model` switch to a larger window, and the saved session.
- **Compaction loses `/rewind`.** [`Session::compact_now`](../../crates/smith-core/src/session/compaction.rs) asks the model for a summary, replaces `self.messages` with it plus the latest `todo_write` call and its result, and calls `self.marks.clear()`. `compact_if_full` runs it before a prompt when `auto_compact_at` is set. [`setup.rs`](../../crates/smith-cli/src/setup.rs) sets that from `compaction.auto` (`remote` by default, meaning hosted providers only, or `always` / `never`) and `compaction.at_percent` (default `80`).
- **Tool output is cut in the middle.** Every tool result is passed through `redact_and_cut` → `truncate_middle` at `Session::result_cap`. That cap is the smaller of `limits.max_tool_output_bytes` and `ContextBudget::result_cap`: half the input budget, shared by the turn's calls, with a floor. The cut keeps the first two thirds and the last third, and puts an "ask for less, e.g. a line range" note in between. `shell` also keeps only a head and a tail of very large output while the command runs ([shell.rs](../../crates/smith-tools/src/shell.rs)).
- **`/context` reads the canonical list.** [`Session::context_breakdown`](../../crates/smith-core/src/session.rs) ([breakdown.rs](../../crates/smith-core/src/breakdown.rs), shown by the TUI's `/context` and side panel and by ACP's `/context`) measures `self.messages`, so it shows what the next request carries only because the two lists are the same.
- **The window can change mid-session.** `check_loaded_context` asks the [`ContextProbe`](../../crates/smith-core/src/lib.rs) before each prompt, and `set_context_window` resizes the `ContextBudget`.

## Core architecture: canonical history vs. sticky model view

Separating storage from presentation fixes the loss of history and of `/rewind`, and makes packing (Workstream 3) and per-step contexts (Workstream 4) possible:

```text
  self.messages (append-only canonical history)
       │   owned by /rewind, /fork, session persistence, /model upgrades
       ▼
  ContextView (ephemeral, regenerable projection)
       │   [folded_prefix covering 0..cut] + messages[cut..] (verbatim tail)
       ▼
  ChatRequest.messages
```

- **Non-destructive pruning.** `fit_context` trims the view, not `self.messages`, so `self.messages` and `self.marks` stay untouched. `/rewind` truncates canonical history, and drops the view only when it goes back past `cut`. Switching with `/model` from a 16k local model to a larger hosted one drops the aggressive view and exposes the intact history.
- **Keep the prefix stable, as today.** Local servers reuse the KV cache only while the prompt prefix stays byte-for-byte identical across turns. `make_room` already gets this right by trimming in one jump and leaving the prefix alone until the next overflow. The view must not lose that: rebuilding a sliding window or rewriting a summary at message 0 on every turn would force a full re-prefill each turn. `ContextView` freezes `(cut, folded_prefix)` across turns as new messages are appended to `messages[cut..]`. `cut` advances in one jump only when:
  1. estimated tokens cross `compaction.at_percent` (automatic compaction, by packing or by a summary) or the window itself (`make_room`), jumping back down to a target fraction, as `TARGET_FRACTION` does in [context.rs](../../crates/smith-core/src/context.rs);
  2. a step boundary completes (in step mode);
  3. `/compact` runs (it advances `cut` instead of replacing history);
  4. `/rewind` to before `cut`, `/model`, or a [`ContextProbe`](../../crates/smith-core/src/lib.rs) window change (`set_context_window`) invalidates the view, which is rebuilt from canonical history.
- **Compaction keeps history and `/rewind`.** `/compact` and automatic compaction no longer replace `self.messages` or clear `marks`. They set `cut` and write the summary (or the packed prefix) into `folded_prefix`. `/rewind` to a prompt after `cut` keeps the view; to a prompt before it, the view is dropped and the full history is sent again (and packed again if it doesn't fit).
- **The view is saved with the session.** `SavedSession` gets an optional `view` (`cut` and the `folded_prefix` text), and `SESSION_FILE_VERSION` goes up. Saving the exact text means a resumed session sends the same prefix, so a server that still holds the cache (llama.cpp's `--cache-ram`, LM Studio) can reuse it. Older files load without a view. Saved session files keep the whole history and so grow larger than today; `sessions.keep` still limits how many are kept.
- **Reasoning blocks.** `strip_thinking` runs on the projected view when `cut` advances, leaving canonical reasoning intact. The existing checks stay on canonical history: a change of model, system prompt or tools (`thinking_prefix`), and a provider refusing earlier reasoning (`is_thinking_rejection`).

### What reads `self.messages` today

Each of these has to choose between canonical history and the view. Most keep canonical history:

| Reader | Where | Reads |
| --- | --- | --- |
| Request building, `fit_context` | [session.rs](../../crates/smith-core/src/session.rs), [session/compaction.rs](../../crates/smith-core/src/session/compaction.rs) | the view |
| `context_breakdown` (`/context` in the TUI, the side panel, ACP) | [session.rs](../../crates/smith-core/src/session.rs), [breakdown.rs](../../crates/smith-core/src/breakdown.rs) | the view, plus the packed part as its own category (how many messages it replaced, its size), so `/context` keeps showing what is sent |
| `compact_if_full` threshold | [session/compaction.rs](../../crates/smith-core/src/session/compaction.rs) | the view, or compaction fires on history that is no longer sent |
| `compact_now` transcript | [session/compaction.rs](../../crates/smith-core/src/session/compaction.rs) | the view (what the model currently knows), and it writes the result into the view; `marks` stay |
| Saving and resuming (`SessionStore::save`, `Session::restore`, `title_of`) | [store.rs](../../crates/smith-core/src/store.rs), [session/rewind.rs](../../crates/smith-core/src/session/rewind.rs), ACP `save` in [smith-acp](../../crates/smith-acp/src/lib.rs), [models/switcher.rs](../../crates/smith-cli/src/models/switcher.rs) | canonical history, plus the saved view |
| `/rewind`, `todos`, `rewind_points` | [session/rewind.rs](../../crates/smith-core/src/session/rewind.rs), [session.rs](../../crates/smith-core/src/session.rs) | canonical history |
| Subagents | [session/subagents.rs](../../crates/smith-core/src/session/subagents.rs) | their own `Session`, so their own view |
| ACP history replay | [smith-acp](../../crates/smith-acp/src/lib.rs) | canonical history |

`Session::messages()` keeps returning canonical history. Many tests in `crates/smith-core/tests/agent_loop/` assert on it. Any test that expects trimmed content in `messages()` must check the request the fake server received instead, as `old_tool_output_is_elided_to_fit_the_window` already does.

## Workstream 1: window-aware tool sizing and cleaner ingestion

The cheapest tokens to save are tokens never placed in the conversation:

- **Window-scaled `read_file` defaults ([read.rs](../../crates/smith-tools/src/read.rs)).** `DEFAULT_LIMIT` is fixed at `2000` lines. Afterwards the output is bounded only by `Session::result_cap` (see [today](#what-the-code-does-today)), which cuts it in the middle. When `limit` is omitted, a page ends at whichever comes first: `DEFAULT_LIMIT` lines, or a byte budget that is a share of the input budget (proposed ⅛, tuned by evals), always on a line boundary and with at least 100 lines. At a 16k window that is roughly 150–200 lines; at 128k and up the 2000-line limit applies as today. This is a share of the budget rather than fixed window breakpoints, so it needs no table to maintain. `limit` stays optional and can be set explicitly up to `MAX_LIMIT` (`4000`), still bounded by `result_cap`. Small models then get whole line-numbered pages ending in `(lines X-Y of Z; continue with offset ...)` instead of a file with its middle cut out, and large models keep large reads.
- **Window-scaled `glob` and `grep` ([search.rs](../../crates/smith-tools/src/search.rs)).** Bound `glob` and `grep` output by the same share of the input budget, under the existing `MAX_GLOB_RESULTS` (`500`) and `DEFAULT_GREP_RESULTS` (`200`, up to `MAX_GREP_RESULTS` `1000` when asked). `grep` stops at the first match past its limit, so it doesn't know the total. When `grep` matches exceed the cap, auto-collapse the output to per-file match counts (for example `crates/smith-core/src/session.rs (48 matches)`) so the model can target a path instead of reading truncated match lines. Consider an optional `files_only` flag.
- **Tail-weighted `shell` output ([shell.rs](../../crates/smith-tools/src/shell.rs)).** Today large build or test output is cut by `truncate_middle` to the first two thirds and the last third of `result_cap`, whatever the content. Build and test tools print their errors and summaries last, so for `shell` keep the exit status, a short head and mostly the tail (proposed ⅓ head, ⅔ tail). Don't extract error lines by pattern: no other agent found does, and the patterns differ for every tool. Reconsider only if evals show failures lost in the cut.
- **Fixed prompt overhead ([prompt.rs](../../crates/smith-core/src/prompt.rs), [tool_search.rs](../../crates/smith-core/src/tool_search.rs)).** `AGENTS.md` currently allows up to `AGENTS_MD_MAX_BYTES` (`32 KiB`), which can occupy half of a 16k window. Scale that cap proportionally on small windows (with a truncation notice) and optionally defer rarely used built-in tools (`web_fetch`, `git_init`, `subagent`) via `tool_search` when the window is small.
- **How tools learn the window.** `Tool::call` gets only `(workspace, input)` ([lib.rs](../../crates/smith-tools/src/lib.rs)), and `default_tools` / `read_only_tools` build `ReadFile`, `GlobTool` and `GrepTool` as unit structs. Window-scaled defaults need a small shared `ToolDefaults` handle (for example `Arc` of an atomic or a lock) passed to those constructors. The session updates it whenever the budget changes (`set_context_window`, `/model`). That keeps `smith-tools` free of a `smith-config` dependency.

## Workstream 2: cut small-model retry loops

Every failed tool call on a local model wastes both context and a slow inference turn:

- **Actionable `edit_file` mismatch errors ([edit.rs](../../crates/smith-tools/src/edit.rs)).** Today a missing `old_string` gets one generic message ("Copy it exactly from the file, including whitespace, without read_file's line numbers"). A string that occurs more than once already gets its line numbers, and CRLF files are matched the way `read_file` showed them. Add three things: return the closest matching lines with line numbers, so the model can fix indentation or a typo without another `read_file`; say "this looks like read_file line numbers" only when `old_string` actually starts with such prefixes (`   123\t`); and say when the match succeeds once surrounding whitespace is ignored. Matching stays exact: the hint only tells the model what to send next.
- **Forgiving parameter aliases.** Follow the `#[serde(alias = ...)]` pattern already used for the status values in [`todo.rs`](../../crates/smith-tools/src/todo.rs), this time on argument fields, across high-frequency tools (`read_file`, `edit_file`, `write_file`, `grep`, `shell`), such as `file_path` for `path`, `old_text`/`new_text` for `old_string`/`new_string`, and `cmd` for `command`, and include a one-line JSON example on invalid-input errors.
- **Lightweight `outline` tool (optional).** Return top-level symbols and line ranges for a file (functions, types, `impl` blocks, classes) so a small model can jump directly to `read_file(path, offset, limit)` instead of paging through whole files.

## Workstream 3: stale-read elision and deterministic packing

- **Stale-read elision priority ([context.rs](../../crates/smith-core/src/context.rs)).** Before eliding live context, collapse older `read_file` results for files that were subsequently edited (`edit_file`/`write_file`) or re-read over overlapping lines. This saves tokens and stops small models from copying outdated code from earlier turns. Elision rewrites bytes earlier in the prompt, so it applies only when `cut` advances (see [the core architecture](#core-architecture-canonical-history-vs-sticky-model-view)), never between turns, or it invalidates the KV-cache prefix.
- **Deterministic zero-LLM `pack` mode ([compact.rs](../../crates/smith-core/src/compact.rs)).** Auto-compaction defaults to hosted providers only (`compaction.auto = "remote"` in [`CompactionConfig`](../../crates/smith-config/src/model.rs); [`setup.rs`](../../crates/smith-cli/src/setup.rs) turns it off for local servers), because asking a local model to summarize a full window takes minutes and can lose exact paths or errors. So local models today fall back to `make_room` elision only. Add packing as a second way to compact, chosen by `compaction.auto` (see [configuration](#configuration-per-model-and-per-project)): by default hosted models keep the model-written summary and local models pack. Packing builds `folded_prefix` in under a millisecond from facts the harness already owns:
  - the user's original prompt(s) and constraints verbatim;
  - the latest `todo_write` checklist;
  - files changed so far (paths and short diff stats from `Workspace` / checkpoints);
  - the latest shell command's exit code and error lines if failing;
  - brief assistant conclusion text from earlier turns (dropping noisy intermediate tool calls/results) plus the last 1–2 exchanges verbatim.

  *Trade-off:* purely verbal observations from discarded read-only exploration can be lost unless echoed in the assistant's turn text or `todo_write`, which keeping brief assistant conclusions largely mitigates.

### How deterministic packing works

Deterministic packing is a pure-Rust pass over canonical `self.messages` (no model call, sub-millisecond runtime):

1. **Trigger and safe `cut` selection.** Packing runs only when the view crosses `compaction.at_percent`, the same threshold model-written compaction uses (keeping the prompt prefix frozen between packs so the local server reuses its KV cache). Walk backward from the end of `self.messages` to retain a verbatim recent tail (`messages[cut..]`) targeting ~25–35% of `input_budget`. Land `cut` on a clean turn boundary—never splitting an `Assistant(ToolUse)` from its matching `User(ToolResult)`—and always keep at least the latest user prompt and current tool turn intact.
2. **Single linear scan over `messages[0..cut]`.** Pair each `ToolUse` by `id` with its matching `ToolResult` (`is_error`) to populate five bounded buckets:
   1. **User prompts:** all genuine `Role::User` text messages verbatim (excluding `ToolResult`-only messages), preserving task requirements and constraints.
   2. **Latest `todo_write` list:** the latest `todo_write` call and its result, found the way `compact_now` keeps them ([session/compaction.rs](../../crates/smith-core/src/session/compaction.rs)), and parsed as [`Session::todos`](../../crates/smith-core/src/session.rs) does.
   3. **Workspace edits and reads:** deduplicated successful `edit_file`/`write_file` changes (enriched with [`CheckpointStore`](../../crates/smith-tools/src/checkpoint.rs) metadata if needed; failed edits and superseded reads of edited files are dropped), plus a compact list of unedited `read_file` paths and line ranges.
   4. **Recent shell outcomes:** only the last 2–3 `shell` commands with exit status and a short error tail when failing.
   5. **Earlier findings:** short capped snippets (e.g., ≤250 chars per round) from prompt-ending assistant turns (skipping tool-prelude filler) to retain key read-only conclusions.
3. **Bounded `folded_prefix` rendering.** Format the five buckets into one structured `Role::User` message capped at ~15–20% of `input_budget`, trimming the oldest unedited read-file entries and oldest findings first if needed so packing always fits:

```text
[Earlier turns were packed automatically to fit the context window. Files on disk reflect all changes below.]

## User requests
- Add per-model harness config and untrusted project narrowing rules.

## To-do list
- [x] Inspect config loading in smith-config
- [~] Add [harness] table and ModelInfo override
- [ ] Add apply_untrusted rules and tests

## Files changed
- crates/smith-config/src/model.rs (edited 2 times, lines 45, 392)

## Files read earlier (re-read if needed)
- crates/smith-config/src/load.rs (lines 380–460)

## Recent commands
- `cargo test -p smith-config` -> FAILED: missing field `harness` in test fixture

## Earlier findings
- Untrusted project keys are filtered in crates/smith-config/src/load.rs:apply_untrusted; unknown keys are ignored by default.
```

4. **Wire validity, epoch freeze, and tail fallback.** Join `folded_prefix` with `messages[cut..]`, inserting a tiny synthetic `Role::Assistant` acknowledgment if `messages[cut]` is also `Role::User` (for APIs and chat templates that require alternating roles). Freeze `(cut, folded_prefix)` in `ContextView` until the next threshold crossing; if a single huge recent turn in `messages[cut..]` still overflows, fall back to `ContextBudget::make_room` elision on the tail (stale reads first).

## Workstream 4: harness-driven fresh contexts per step

Small models are noticeably sharper in a fresh 4k–10k token context doing one step than in a 24k context full of earlier searches and retries. Rather than expecting a weak model to notice context pressure and write self-contained `subagent` prompts ([subagent.rs](../../crates/smith-core/src/subagent.rs)):

- **Fresh-context step runner in `/goal` ([goal.rs](../../crates/smith-core/src/goal.rs), [`Session::run_goal`](../../crates/smith-core/src/session/goal.rs)).** `run_goal` already calls `self.run` once per round, and each round gets its own `PromptMark`. So once `ContextView` exists, a step does not need to go through `Session::run_subagent` ([session/subagents.rs](../../crates/smith-core/src/session/subagents.rs)), which keeps `sub.messages` out of the parent's canonical history. `run_goal`'s loop is per round, and the model decides what a round covers, not one `todo_write` item each. So step boundaries need a scheduler around that loop; resetting the epoch alone is not enough. The scheduler can reset the `ContextView` epoch between steps (`cut = self.messages.len()`, `folded_prefix = [step_seed]`):
  1. Round 0 inspects the workspace and produces a `todo_write` checklist.
  2. Each pending item runs sequentially with a fresh `ContextView` (reusing the single loaded model, keeping KV cache small) seeded deterministically by the harness with: the overall goal, the checklist (including short reports from completed steps), files modified so far, and the single active step to complete. Each reset costs one full re-prefill of the seed and tool schemas, so the evaluation (see below) should count prefill per step, not just per run.
  3. Edits, checkpoints, intermediate reads, and failed edits all stay in canonical `self.messages` and per-round `PromptMark`s, so `/undo`, the audit log, and per-step `/rewind` still see them, while earlier steps' noisy reads are excluded from the next step's projection.
This is opt-in (`step_mode = "goal"`, default `"off"`; see [configuration](#harness)). Cline's `new_task` hand-off and Roo's orchestrator subtasks are likewise started by the model or the user, never by the harness alone.

- **Lean search subagent mode.** Optionally restrict exploratory `subagent` calls to read-only search tools (`glob`, `grep`, `read_file`) to shrink schema prefill overhead when local models do use `subagent` directly.

## Configuration: per-model and per-project

Context size and model capability vary **per model**, while codebase size and workflow rules vary **per project**. The design keeps new keys to a minimum: most of the behaviour follows from the loaded `context_window` and whether the server is local, so it needs no setting.

### Compaction: one threshold, two ways

Packing extends the existing [`CompactionConfig`](../../crates/smith-config/src/model.rs) instead of adding a second threshold next to `compaction.at_percent`:

| `compaction.auto` | Hosted model | Local model | Today |
| --- | --- | --- | --- |
| `"remote"` (default) | model-written summary | **pack** | local models only elide |
| `"always"` | summary | summary | unchanged |
| `"pack"` (new) | pack | pack | — |
| `"never"` | no automatic compaction; `make_room` elision only | same | unchanged |

`compaction.at_percent` (default `80`) stays the one threshold for both, so `/context` keeps a single "compacts at" mark (`auto_compact_at` in [breakdown.rs](../../crates/smith-core/src/breakdown.rs)). `/compact` by hand keeps asking the model for a summary (its argument is already the focus text, so packing by hand, if wanted, needs a separate command). The default changes behaviour only for local models, which get packing where they had only elision: say so in the release notes.

### `[harness]`

Three keys, in a new top-level `[harness]` table in `crates/smith-config/src/model.rs`, with the same table allowed on a model entry (`ModelInfo.harness`) to override it for that model:

```toml
# User config (~/.config/agent-smith/config.toml)

[harness]
scale_tool_limits = true   # size read_file / glob / grep pages by the input budget (default true)
defer_rare_tools = false   # offer web_fetch / git_init / subagent through tool_search on small windows
step_mode = "off"          # "off" | "goal": a fresh context for each to-do item in /goal

[providers.ollama.models."qwen3:8b"]
context_window = 16384
effort = "off"
harness = { step_mode = "goal" }
```

`step_mode` defaults to `"off"` and has no automatic setting: no other agent found starts fresh contexts per step on its own, and it should earn a default through evals first. Named profiles (`"aggressive"` and the like) are left out until there is something to name.

### Precedence

From lowest to highest precedence (consistent with [configuration layers](../configuration.md#layers)):

1. Built-in defaults, and what follows from the loaded `context_window` (via [`ContextProbe`](../../crates/smith-core/src/lib.rs)) and whether the server is local.
2. System `[harness]` and `[compaction]`.
3. User `[harness]` and `[compaction]`.
4. Trusted project `[harness]` and `[compaction]`. Untrusted projects: see below.
5. The active model's `harness` (user model entry, then a trusted project's).
6. A mid-session `/model` switch rebuilds the `ContextView` from canonical history with the new model's settings.

### Untrusted projects (ADR 0005)

Until `smith trust` is run, an untrusted project's `[harness]` is ignored as a whole and reported in `ignored_project_keys`, as `[compaction]` already is. These settings trade cost against quality; they grant no permissions, so per-key narrowing rules would add code and tests without protecting anything, and ignoring a key is the strictest narrowing ADR 0005 allows. Codex does the same with a whole untrusted `.codex/` layer.

How `apply_untrusted` ([load.rs](../../crates/smith-config/src/load.rs)) works today: it walks the project's top-level keys, applies a rule to each known one (`approval`, `limits` via `Limits::tighten_from`, `mcp`, `sandbox`, `sessions`, `policy`, `subagents`, `max_child_sessions`), and ignores every other key. Add `harness` as an explicit arm that ignores it, with a comment saying why, rather than leaving it to the catch-all. The test `config_keys_are_accounted_for_in_untrusted_policy` lists every top-level key and fails until `harness` is added to it. A per-model `harness` comes from `providers`, which untrusted projects can't set at all. Output size stays bounded by `limits.max_tool_output_bytes`, which only tightens for untrusted configs.

When configuration changes land in code, update `config.schema.json` (`cargo run -q -p smith-cli -- config schema > config.schema.json`), `config.example.toml`, [configuration.md](../configuration.md), [models.md](../models.md), and [THREAT_MODEL.md](../THREAT_MODEL.md) if any trust or prompt-injection surface changes.

## Phased roadmap and evaluation

0. **Before any phase: baselines.** Done for one model: [`evals/`](../../evals/) now has nine tasks, five of them added for this plan (long files, several edits, noisy test output, a goal), and `smith eval` reports failed calls, peak context, trims and prefill time. See [Baselines](#baselines). Repeat on more of the local models below when there is time.
1. **Phase A — Canonical history vs. sticky `ContextView`.** Decouple canonical `Session::messages` from the projected `ChatRequest` payload, keep the prefix stable between cut advances as `make_room` does today, and elide stale reads first. Move `fit_context`, `compact_if_full`, `compact_now` and `context_breakdown` onto the view (see [what reads `self.messages`](#what-reads-selfmessages-today)); compaction stops clearing `marks`; save the view in `SavedSession`. Verify that `/rewind` (including across a compaction), `/model` upgrades and resumed sessions keep the intact history, and that `/context` matches the request sent. Done ([view.rs](../../crates/smith-core/src/view.rs)). It differs from this plan in four ways:
   - The view holds the whole list sent in place of the conversation's first `upto` messages, not a `cut` and a `folded_prefix` followed by verbatim messages: `make_room` rewrites old results anywhere in the conversation, not only at its start. A request is the view, then whatever the conversation gained since, and the two are joined where a summary and the next prompt are both user messages.
   - `SESSION_FILE_VERSION` stays 1: `view` is an optional field, which older versions of smith ignore, so a downgrade can still read the file.
   - A `/model` switch and a new window from the server drop the view rather than rebuild it; the next request sends the whole conversation and trims it anew if it must.
   - Stale reads are judged by path and line range: a read goes first when a later successful `edit_file` or `write_file` changed its file, or a later read covered the same lines (whole, or the same `offset` and `limit`). `/context` measures the view, but doesn't show a summary as its own category yet.
2. **Phase B — Low-risk tool ergonomics.** It doesn't depend on Phase A and can land first. Budget-sized `read_file`/`glob`/`grep` pages, `grep` file-summary collapse on overflow, tail-weighted `shell` output, `edit_file` closest-match hints and line-prefix detection, and core tool parameter aliases. Done; see [After Phase B](#after-phase-b). It differs from this plan in four ways:
   - `edit_file` doesn't only hint at copied `read_file` line numbers: when `old_string` matches exactly once after they are removed, it removes them from both strings and says so. The logs showed Gemma ignores the hint.
   - The page size is held on `Workspace`, not on a `ToolDefaults` handle.
   - A page is at least one line, not 100, so it never ends inside a line.
   - Invalid-input errors don't show a JSON example yet, because the baseline had only one failure of that kind.
3. **Phase C — Packing and config.** Implement packing in `compact.rs`, add `"pack"` to `compaction.auto` and make `"remote"` pack on local servers, add `[harness]` and `ModelInfo.harness` in `smith-config` with the `apply_untrusted` arm and test, and regenerate `config.schema.json`. Packing is done; see [After Phase C](#after-phase-c). It differs from this plan in four ways:
   - `[harness]` is left for Phase D: `scale_tool_limits` has no off switch to wire (Phase B sizes pages always), `defer_rare_tools` has no code, and `step_mode` is Phase D. Adding keys that change nothing would only need documenting.
   - Packing is checked before each request, not before each prompt, since it costs nothing; the frozen `ContextView` keeps the request start stable until the view fills `at_percent` again.
   - The kept tail starts at an assistant message, so the notes (a user message) are followed by the model's turn and no synthetic acknowledgement is needed. It is taken from the conversation as it happened, not from the trimmed view.
   - Notes don't use `CheckpointStore` diff stats: a path and how many times it changed is enough to say what to re-read.
4. **Phase D — Fresh-context steps and extras.** Add `step_mode = "goal"`, the optional lean read-only `subagent` mode, and evaluate whether an `outline` tool earns its schema tokens. Fresh steps are done, with `[harness]` holding only `step_mode` (and `ModelInfo.harness` overriding it). It differs from this plan in five ways:
   - The step scheduler is the round loop, not a new one: round 1 ends as soon as the to-do list is written, and each later round names one open item it hasn't had yet, even if the model never marked the last one done. Asking Gemma to do the first item and stop didn't work: in all three eval runs it went on through every item until the time cap, never marking one done.
   - The seed is the packing notes (with the goal taken from the first prompt without smith's instructions), up to 25% of the input budget, so steps and packing share one format.
   - A step also ends as soon as its item is marked completed, and its prompt says the other items' failing tests are expected. Qwen 3.5 9B with steps passed implement-todos-goal once in three runs (the first local pass of it), but did every item in one step, and in another run most likely said it was blocked after finishing `slugify` because the other functions' tests failed. With those fixes Qwen again passed once in three, and that run went as designed: planning in 19 s, then one item per step in about 50 s each. In both failures, the first step rewrote the to-do list as just its own item, marked completed, so no items were left open and the harness fell back to ordinary rounds until the time cap. Each list the model writes is now merged into the goal's list, so the items it leaves out stay open. That made it 2/3 (released in 0.14.0): every run did the first three items one per step in about 50 s each, and the fourth took 6 to 10 minutes. In the failure, Qwen never marked the fourth item done but wrote a list of the last two items with the fifth in progress, so the step ran on into the fifth until the time cap. A step now also ends when a list leaves its item out and starts another of the goal's open items; the left-out item stays open and comes round again.
   - A round that makes progress doesn't count against `max_goal_rounds`, up to one per item; without that, a six-item goal could never finish in the 5 rounds the evals allow.
   - The lean `subagent` mode and the `outline` check are left until fresh steps are measured: small models rarely call `subagent` in the evals, and neither change is needed for steps.

**Evaluation:** Benchmark each phase using `smith eval` (`evals/`, see [development.md](../development.md)) against representative local models (4B–14B at 16k and 32k context windows), tracking pass rate, turns per task, failed tool calls, peak context tokens, and wall-clock time (prefill vs. decode).

### Baselines

Recorded on 2026-12-18, before any phase: Gemma 4 E4B in LM Studio on an M1 Pro (about 25 tokens/s), a 16k window with 4,096 output tokens, reasoning off (`effort = "off"`), `[limits] max_duration_secs = 900` and `max_goal_rounds = 5`, `smith eval --repeat 3`. Later phases must use the same model, settings and caps to compare.

**13 of 27 runs passed** in 2 h 6 min, with 122 failed tool calls and 32 trims; prefill took about 30% of the time.

| Task | Passed | Calls | Failed calls | Peak context | Trims | Time | How runs that failed ended |
|---|---|---|---|---|---|---|---|
| `edit-config` | 3/3 | 4 | 1.3 | 3.2k | 0 | 0.6 min | |
| `answer-from-many-files` | 2/3 | 13 | 0 | 6.2k | 0 | 3.7 min | answer did not name `refunds` |
| `fix-subtraction` | 2/3 | 41 | 9.3 | 11.4k | 1 | 6.2 min | 15-minute cap after 95 turns |
| `fix-with-noisy-tests` | 2/3 | 11 | 0.7 | 15.3k | 2.3 | 5.2 min | check failed (tests failing or test file changed) |
| `rename-function` | 2/3 | 19 | 4.7 | 11.3k | 0 | 2.6 min | one import left with the old name |
| `add-field-across-files` | 1/3 | 46 | 13 | 11.5k | 2.3 | 10.7 min | broken edit (argument added twice); 15-minute cap |
| `fix-deep-in-long-file` | 1/3 | 14 | 1.7 | 15.3k | 3 | 5.7 min | stopped after 5 turns with the bug unfixed; `limit: context_window` |
| `implement-todos-goal` | 0/3 | 24 | 10 | 11.9k | 2 | 7.2 min | 15-minute cap; twice stopped after 6 calls failed the same way |
| `answer-from-code` | 0/3 | 0 | 0 | 2.7k | 0 | 7 s | answered without reading a file |

Calls, failed calls, trims and time are means over three runs; peak context is the highest of the three.

What it shows:

- **Failed edits cost the most.** The tasks that edit several places average 5–13 failed calls a run, nearly all `edit_file` mismatches and retries. They cause the 15-minute caps, the stuck stops and the broken edits, so Workstream 2 matters as much as the context work.
- **Long files and noisy output fill the window.** `fix-deep-in-long-file` and `fix-with-noisy-tests` peak at 15.3k of 16k with 2–3 trims, and one run hit `limit: context_window`. These are the tasks that budget-sized pages and tail-weighted `shell` output (Phase B) should move.
- **The goal task fails before step mode would matter.** Two runs stopped on repeated identical failures, so Workstream 4 needs Workstream 2 first.
- **Small models search narrowly.** One `answer-from-many-files` run grepped for `retry|max_retries` case-sensitively and missed `MAX_RETRIES`.
- **Small models don't assume "this service" means the workspace.** In `answer-from-code` Gemma usually replies at once, asking the user to share the code, so the answer in `config/production.toml` is never read. Ten runs each on the same setup:

  | Variant | Passed | Runs with no tool call |
  |---|---|---|
  | unchanged | 0/10 | 10 |
  | a line in [`base.md`](../../crates/smith-core/prompts/base.md): questions about "this service", "the app" or "this code" are about the workspace; search it before asking for files | 3/10 | 4 |
  | the task asking about "the service in this repository" | 7/10 | 2 |
  | both | 9/10 | 0 |

  The `base.md` line is now in smith, so later phases include it; the task keeps its wording so the eval still measures how a user phrases the question.

### After Phase B

Recorded on 2026-12-19 with the same model, settings and caps, on the Phase B build (which also has the `base.md` line above).

**11 of 27 runs passed**, against 13, in 2 h 15 min, with 147 failed tool calls and 42 trims; prefill took about 36% of the time.

| Task | Passed | Calls | Failed calls | Peak context | Trims | Time |
|---|---|---|---|---|---|---|
| `edit-config` | 3/3 (3/3) | 2 | 0 (1.3) | 3.0k | 0 | 0.2 min |
| `answer-from-code` | 2/3 (0/3) | 2 | 0 | 3.2k | 0 | 0.2 min |
| `rename-function` | 2/3 (2/3) | 9 | 0.3 (4.7) | 5.0k (11.3k) | 0 | 2.3 min |
| `answer-from-many-files` | 1/3 (2/3) | 6 | 0 | 4.8k | 0 | 1.7 min |
| `fix-deep-in-long-file` | 1/3 (1/3) | 10 | 0 (1.7) | 11.6k (15.3k) | 1 (3) | 3.3 min |
| `fix-subtraction` | 1/3 (2/3) | 39 | 14 (9.3) | 10.9k | 1.7 | 7.1 min |
| `fix-with-noisy-tests` | 1/3 (2/3) | 5 | 0 (0.7) | 13.2k (15.3k) | 1.7 (2.3) | 3.5 min |
| `add-field-across-files` | 0/3 (1/3) | 58 | 13 (13) | 12.0k | 5.3 (2.3) | 11.8 min |
| `implement-todos-goal` | 0/3 (0/3) | 41 | 21.7 (10) | 12.0k | 4.3 (2) | 15 min (7.2) |

Baseline values are in brackets where they differ. With three runs a task, a change of one run is within noise, so the totals don't show whether Phase B helped or hurt.

What it shows:

- **Where Phase B aimed, it worked.** The tasks that read long files or noisy output no longer come near the window (peaks of 11.6k and 13.2k instead of 15.3k), and neither hit `limit: context_window`. Two runs of the multi-edit tasks did, after 40–70 calls. `edit-config`, `rename-function` and `fix-deep-in-long-file` had almost no failed calls instead of 1–5 a run. Copied line numbers, 45 of the baseline's 64 failed edits, now fail 16 times, all where the stripped text still didn't match.
- **Ambiguous edits are now the main failure.** 73 of the 147 failed calls were `edit_file` calls whose `old_string` occurs more than once. Gemma sends a single repeated line, such as `    raise NotImplementedError  # TODO` (six times in `textkit.py`) or `    a + b` (twice in `lib.rs`), and sends it again after the error shows the line before each occurrence. They make up most of `implement-todos-goal` and `fix-subtraction`. The next step for edits is a way to pick an occurrence, for example a line number from the error, rather than more text in the error. That belongs with Workstream 2.
- **The goal task now runs out of time instead of getting stuck.** Its three runs hit the 15-minute cap. In the baseline, two stopped after six identical failures. With the closest-text and line-before messages, the errors no longer repeat exactly, so the stuck check doesn't fire. Workstream 2 should count failures of the same kind, not identical text.
- **Some runs now stop early.** `fix-with-noisy-tests` and `answer-from-many-files` used about half the calls and lost a run each by ending with the tests still failing or the answer incomplete. It isn't clear yet whether the shorter pages or tails are the cause; look at those transcripts before Phase C.

#### `line` for repeated text

After that run `edit_file` got an optional `line`: when `old_string` occurs more than once, the occurrence on that line is replaced, and the ambiguous-edit error names the argument with an example. A line that no occurrence covers changes nothing. The two tasks it was aimed at were rerun on 2026-12-26 with the same setup, three runs each:

| Task | Baseline | Phase B | With `line` |
|---|---|---|---|
| `fix-subtraction` | 2/3, 9.3 failed calls | 1/3, 14 | 3/3, 0 failed calls, under a minute each |
| `implement-todos-goal` | 0/3, 10 | 0/3, 21.7 | 0/3, 11.7 |

Gemma passed `line` in 69 edits, and no edit failed as ambiguous. Six named a line no occurrence covered and were refused. `implement-todos-goal` still fails: two runs hit the 15-minute cap with an `IndentationError` left in the file, and one hit `limit: context_window` with 3 of 13 tests failing. What remains there is indentation in replacement text and the time cap, which belong to Workstream 2.

### Workstream 2: is it the model or smith?

Recorded on 2026-12-26, to decide what Workstream 2 should fix.

**A bigger model, same harness.** Qwen 3.5 9B in LM Studio, otherwise the baseline setup (16k, effort off, 15-minute cap), on smith 0.13.0, three runs each:

| Task | Gemma 4B | Qwen 9B |
|---|---|---|
| `fix-subtraction` | 3/3 (with `line`) | 3/3, 0 failed calls, 0.7 min |
| `add-field-across-files` | 0/3 | 3/3, 0 failed calls, about 2 min |
| `implement-todos-goal` | 0/3, about 12 failed calls a run | 0/3, about 4 failed calls a run, all three ended on `limit: context_window` after about 44 calls |

The multi-file edits are Gemma's limit, not smith's. The goal task is limited by the window: Qwen edited almost without mistakes and got within one or two failing tests.

**Other agents, same model.** The TODO task as one prompt (the goal task's prompt plus "run the tests and keep fixing until they pass", no goal mode) with Gemma 4B at 32k, a 15-minute limit and the same check, three runs each. Claude Code ran with an empty config directory through LM Studio's Anthropic-compatible endpoint, opencode through its OpenAI-compatible one, each allowed to edit and to run only the tests:

| Agent | Passed | How the runs ended |
|---|---|---|
| smith 0.13.0 | 0/3 | the stuck check after 3 min; the 15-minute cap; ended itself with an `IndentationError` in the file |
| opencode 2.5.1 | 0/3 | ended itself after 5–7 min: an `IndentationError`, then 4 and 3 of 13 tests failing |
| Claude Code 2.1.332 | 0/3 | ended itself after 5–9 min, saying it was done: 10 and 3 of 13 tests failing, then an `IndentationError` |

With this model no harness passes. Two differences against smith: smith used more of the window (a peak of 26.8k of 32k) and failed more calls, and Claude Code got 92% of its input tokens from LM Studio's prompt cache, while smith reports none. Prefill is 30–50% of smith's time on these runs, so keeping the request prefix stable (Phase A) is worth more than it looked.

**Fixed in Workstream 2 so far:**

- The stuck check compares the kind of failure (the tool and the first sentence of the error, numbers aside) instead of the whole error, because `edit_file`'s errors quote different lines on each attempt.
- `edit_file` doesn't indent a new first line twice. Gemma sends old_string from where the code starts (`raise NotImplementedError  # TODO`) but writes new_string as whole indented lines, so the first line got the file's indentation and its own. This broke files in smith and in opencode and Claude Code alike.

**A 30-minute cap doesn't help.** With both fixes, `implement-todos-goal` on Gemma at 16k in goal mode with `max_duration_secs = 1800`: 0/3, and every run ended on `limit: context_window` after 9–14 minutes and 40–58 calls, none of them with an `IndentationError`. 17 of the 59 failed calls were `todo_write` calls with plain strings where items should be objects.

`limit: context_window` comes from `fit_context`: within one prompt nothing compacts (`compact_if_full` runs only before a prompt, and `compaction.auto = "remote"` doesn't apply to a local server), so once `make_room` has elided every old result and input, a long prompt stops. That is what deterministic packing (Workstream 3, Phase C) has to fix, and it now looks like the next step for the goal task on both models, ahead of more tool work. Left in Workstream 2: accepting plain strings as `todo_write` items, and the JSON example in invalid-input errors.

#### Compacting mid-prompt

Like Codex (which compacts after a response when the model still wants to call tools) and opencode (which compacts near the limit and once more after an overflow error), smith now compacts mid-prompt when eliding can't fit the request any more, at most three times a prompt and not on the first turn, unless `compaction.auto = "never"`. It applies to local models too. `edit_file` also translates a `line` from the model's last read through its own edits since; a Gemma run had asked six times for a TODO by its line as read, after an earlier edit had moved it.

`implement-todos-goal`, three runs each:

| Setup | Passed | How the runs ended |
|---|---|---|
| Gemma 4B, 16k, 30-minute cap, compaction (no line translation) | 0/3 | the stuck check on a moved line after 2.4 min; ended itself after 43 min with an `IndentationError`; the 30-minute cap with `table` deleted |
| Qwen 9B, 16k, 15-minute cap, before (smith 0.13.0) | 0/3 | `limit: context_window` after 12–15 min, 1–2 tests failing |
| Qwen 9B, 16k, 15-minute cap, compaction and line translation | 0/3 | the 15-minute cap each time, 3–7 failed calls a run, 1–3 tests failing |

No run ends on the window any more. Gemma uses the time to break the file in ways no tool fix catches. Qwen keeps working and fails few calls, but runs out of time. `smith eval` counted 31–47% of its runs as prefill.

#### Where Qwen's time goes

To check whether Phase A would speed this up, one more Qwen run went through a proxy that logged every request and the time to its first token (2026-12-27, main after PR 13):

- **The prefix is already stable.** Of 33 requests after the first, 31 began with the whole previous request. LM Studio reused its cache: the first token came in about 0.7 s, or a few seconds when a long tool result was new. LM Studio doesn't report cached tokens, which is why smith always showed 0 cached.
- **Only trims re-read the conversation.** The 2 other requests followed a trim, and each took about 27 s to the first token. That is 55 of the run's 117 s to first token. The rest is reading new text, which no prefix can save. `smith eval`'s prefill time is the sum of time to first token, so it counts both.
- **Memory is the bigger cost on this laptop.** One request took 1,900 s for 832 tokens, and LM Studio timed out another after 10 minutes, while swap grew from 3.7 to 8.2 GB. Without those two requests the run took 479 s. With a 9B model on 16 GB, the earlier 15-minute caps were probably partly swap too.

So Phase A, as planned, would not make Qwen faster: `make_room` already trims in one jump and leaves the prefix alone until the next trim. Phase A is still worth doing for what it keeps: `/rewind` across a compaction, a `/model` switch to a larger window, and the full history in saved sessions. What would cut the re-reads is trimming further in each jump, so that trims happen less often, at the cost of less old context.

#### A hosted model on the same tasks

To tell problems in smith or the tasks from the limits of small models, Claude Haiku 5.5 ran all nine tasks three times on the same settings (reasoning off, 15 minutes and 5 goal rounds a prompt), once at its full window and once with `context_window = 16384`:

| Window | Passed | Failed calls | Trims | Time | Cost |
|---|---|---|---|---|---|
| full (1M) | 27/27 | 9 | 0 | 172 s | $0.043 |
| 16k | 27/27 | 11 | 2 | 193 s | $0.043 |

- **The tasks and tools work.** Every task passed every time, `implement-todos-goal` included, in about 10 s.
- **The goal task fits in 16k.** Haiku's largest request on it was about 9k tokens, with no trim. The local models fill the window with retries and re-reads, not because the task needs the room.
- **Two rules cost even Haiku a call.** 16 failed edits were files Haiku had seen only through `grep`, refused because `edit_file` needs a `read_file` first; it read them and went on. 3 failed searches used regex look-ahead, which smith's regex engine doesn't support. Small models make both mistakes too, so both errors are worth a look.

So what fails on Gemma and Qwen is the models and the laptop, not smith or the tasks. The 16k run is also a quick, cheap check of trimming and compaction for later changes.

### After Phase C

Recorded on 2026-12-27 with the same model, settings and caps (Gemma 4 E4B, 16k, reasoning off, 15 minutes a prompt), on the packing build, which also has Phase A and the tool fixes. Only the three tasks that trimmed most in the baseline ran, three times each. Earlier columns are the same tasks from the [baselines](#baselines) and [After Phase B](#after-phase-b).

| Task | Baseline | Phase B | Phase C | Peak context (Phase C) | Context drops |
|---|---|---|---|---|---|
| `fix-with-noisy-tests` | 2/3 | 1/3 | **3/3** | 13.2k–13.9k | 4–10 |
| `fix-deep-in-long-file` | 1/3 | 1/3 | 1/3 | 9.4k (the pass) | 1 |
| `add-field-across-files` | 1/3 | 0/3 | 0/3 | 8.5k–9.4k | 0–6 |

**4 of 9 passed**, against 4 of 9 in the baseline and 2 of 9 after Phase B, in 69 min, with 43 failed calls; prefill took about 24% of the time.

- **Packing helped where the window was the problem.** `fix-with-noisy-tests` fills the window with test output. Gemma passed every run with one failed call each, packing 4–10 times a run.
- **No run ended on `context_window`.** One baseline run of these tasks (`fix-deep-in-long-file`) and one Phase B run (`add-field-across-files`) did.
- **Requests stayed smaller.** On `add-field-across-files` the peak fell from about 11.4k to about 9k, and prefill from about 3.5–4.3 s to about 3.0 s a turn.
- **What still fails isn't context.** Both `fix-deep-in-long-file` failures answered after one turn without a tool call, at about 2.8k tokens, as in Phase B. On `add-field-across-files` Gemma broke the files it edited (an unclosed `(`, an undefined name) and ran into the time cap twice and the stuck check once.

Three runs a task is too few to call anything but the `fix-with-noisy-tests` result. Swap went from 3.7 to 6.6 GB during the run, so the times are rough; `scripts/eval-local.sh` on a 32 GB Mac would give cleaner ones.

### After Phase D

Recorded on 2026-12-28 and 2026-12-29 on 0.14.0 plus the step that ends when the model moves on, except where noted. All local runs use a 16k window, 4,096 output tokens and three runs a task. Unless a row says otherwise, reasoning is off and the cap is 15 minutes a prompt.

#### What each model does well

| Task | Gemma 4B, latest | Qwen 9B, 32 GB Mac |
|---|---|---|
| `edit-config` | 3/3 | 3/3 |
| `fix-subtraction` | 3/3 | 3/3 |
| `fix-with-noisy-tests` | 3/3 | 3/3 |
| `answer-from-code` | 2/3 | 3/3 |
| `rename-function` | 2/3 | 3/3 |
| `answer-from-many-files` | 1/3 | 2/3 |
| `fix-deep-in-long-file` | 1/3 | 3/3 |
| `add-field-across-files` | 0/3 | 3/3 |
| `implement-todos-goal` | 0/3 | 1/3 (steps off) |

Gemma's column takes each task's latest result, so it mixes builds: the goal task is from the experiments below, the others from [After Phase B](#after-phase-b), [`line`](#line-for-repeated-text) and [After Phase C](#after-phase-c). Qwen's is one run of all nine tasks on an M1 Pro with 32 GB: 24/27 in 83 minutes. It isn't a clean 16k result, because a copy of Qwen with a larger window was already loaded and served it (one task peaked at 22k), and it was a smaller build of the model. On the 16 GB Mac, Qwen 6-bit at 16k passed the three tasks tried (`add-field-across-files`, `fix-deep-in-long-file`, `fix-with-noisy-tests`) 9/9.

- **Qwen 9B handles everyday edits:** one focused change with a test it can run, across several files or deep in a long one.
- **Gemma 4B handles small, contained jobs:** a config edit or a simple bug fix. Multi-file edits are past it.
- **Neither is reliable on several functions with exact rules at once.** Haiku passes that task every time, also at 16k, so the task and the window aren't what stops them.

#### The goal task: what moves the result

`implement-todos-goal` with `step_mode = "goal"`, on the 16 GB Mac:

| Model | What changed | Passed | Time | Failed calls |
|---|---|---|---|---|
| Qwen 9B, 6-bit | nothing (0.14.0) | 2/3 | 57 min | 20 |
| Qwen 9B, 6-bit | a step also ends when the model moves on | 2/3 | 52 min | 21 |
| Qwen 9B, 4-bit | smaller build of the model | 1/3 | 52 min | 27 |
| Qwen 9B, 6-bit | 30-minute cap | 2/3 | 83 min | 25 |
| Qwen 9B, 6-bit | reasoning on (`effort = "low"`) | 0/3 | 61 min | 9 |
| Qwen 9B, 6-bit | clearer docstrings for two functions | 1/3 | 50 min | 16 |
| Gemma 4B, 4-bit | clearer docstrings for two functions | 0/3 | 47 min | 22 |

Before steps, Qwen passed this task 0/3. With three runs a row, a difference of one pass is within noise; none of the changes after steps shows a gain.

- **Finding its own bug is what stops Qwen, not writing the code.** It usually writes `slugify`, `wrap` and `roman` in about a minute each. `parse_duration` and `table`, which have several exact rules, take the rest of the time, and a run fails when it can't repair one of them.
- **More time doesn't help.** Both passes with the 30-minute cap had no round over 12 minutes, so they would have passed with 15. The failure spent 13 minutes on `table`, moved on, and used its whole last 30 minutes without fixing it.
- **A smaller build isn't faster.** The 4-bit Qwen read and wrote at about the same speed as the 6-bit one and ended with 3 GB less swap.
- **Reasoning costs more than it gives here.** Every run hit the cap in its fourth step, after 19–25 turns. Fewer calls failed, but far less got done.
- **Clearer wording changes which mistakes are made.** The copy said that units can be left out, to strip every line, and how to count the dashes. All three Qwen runs then accepted "45s" and "90m", and both tables it finished had no trailing spaces, but one counted a separator too many and one `parse_duration` rejected minutes after hours. Gemma still broke both functions: two runs drew separate dashes for each column, although the text asks for one line and gives its length.
- **Steps help Qwen, not Gemma.** Gemma writes the to-do list once and never marks an item done, so the first step runs until the cap.
- **The rule for a model that moves on has fired once,** in the 30-minute failure. It ended the step as intended, and the run still failed.

What follows from this:

- Keep 15 minutes, reasoning off and the task's original wording as the setup to compare against. An easier task would raise the score without smith or the model getting better.
- Stop tuning steps against this one task. It stays in the evals as the hard one; the other eight say more about smith on local models.
- Before `step_mode = "goal"` becomes a default anywhere, it needs a clean 16k run of all nine tasks on the 32 GB Mac. `scripts/eval-local.sh` doesn't turn steps on yet.

### Crate placement

Implement inside existing crates rather than creating a new `smith-harness` crate:

- **`smith-core`:** `view.rs` (next to `context.rs`) for `ContextView` and stale-read elision priority. The packing pass goes in `compact.rs`, as Workstream 3 and Phase C say (split it into `pack.rs` only if it grows). Projection wiring goes in `session.rs` (request building, `context_breakdown`) and `session/compaction.rs` (`fit_context`, `compact_if_full`, `compact_now`). The saved view goes in `store.rs` (`SavedSession`) and `session/rewind.rs` (`restore`). Per-step `ContextView` resets go in `session/goal.rs` (`run_goal`), with any step-scheduling logic in `goal.rs`. The window-scaled `AGENTS.md` cap goes in `prompt.rs`, and `breakdown.rs` reports the packed prefix.
- **`smith-tools`:** budget-sized pages, `grep` collapse, tail-weighted `shell` output, `edit_file` mismatch hints and parameter aliases, keeping `smith-tools` free of a `smith-config` dependency through the shared `ToolDefaults` handle.
- **`smith-config`:** the `"pack"` value of `AutoCompact`, `HarnessConfig`, `ModelInfo.harness`, and the `apply_untrusted` arm in `model.rs` and `load.rs`.
- **`smith-cli`:** resolve the effective compaction mode and harness settings from config, the active `ModelInfo`, and whether the server is local in `setup.rs` (where `compaction.auto` is resolved today). Mid-session `/model` switches go in `models/` (`switcher.rs`).

## Decisions and how other agents do it

Questions an earlier draft left open, decided by what other coding agents do. Several sources are third-party descriptions of those agents, not their official docs.

| Question | Decision | Precedent |
| --- | --- | --- |
| Save the view, or rebuild it on resume? | Save `cut` and the `folded_prefix` text in `SavedSession` ([core architecture](#core-architecture-canonical-history-vs-sticky-model-view)). | The compaction point goes in the saved log as a marker. Claude Code is reported to append a `compact_boundary` record to its transcript and rebuild from the latest one on resume ([1], [2]); Codex keeps compacted history in its rollout file ([3]); OpenHands records a `Condensation` event in its event stream and derives the model's `View` from it ([4]). |
| Does `/compact` still break `/rewind`? | No: compaction advances `cut` and keeps history and `marks`. Saved sessions grow. | Nobody found deletes history on compaction ([2], [3], [4]). |
| `pack_at_percent` or `compaction.at_percent`? | One threshold, `compaction.at_percent`; packing is a way to compact, chosen by `compaction.auto` ([compaction](#compaction-one-threshold-two-ways)). | Codex has a single threshold, `model_auto_compact_token_limit`, which a user can only lower ([5]); Cline summarizes on models that support it and falls back to rule-based truncation ([16]). opencode does have a separate model-free pruning pass, with fixed token counts rather than a second percentage ([7]). |
| `"pack"` in untrusted projects? | Ignore `[harness]` (and `[compaction]`, as today) until trusted. | Codex loads a project's `.codex/` layer only for trusted projects, and some keys not even then ([8]). |
| `step_mode` on by default for small windows? | No: `"off"`, opt-in `"goal"`, no `"auto"`. | Cline's `new_task` and Roo's orchestrator subtasks are started by the model or the user; Cline doesn't hand off on its own when the context fills ([9], [10]). |
| `read_file` breakpoints by window? | No table: a page ends at 2000 lines or a share of the input budget, whichever comes first ([Workstream 1](#workstream-1-window-aware-tool-sizing-and-cleaner-ingestion)). | Claude Code and most agents modelled on it use a fixed 2000-line default and an error that names `offset`/`limit` ([11]); Aider sizes its chat-history budget as a share of the window (reportedly `max_input_tokens / 16`, clamped) ([12]). |
| Error extraction for `shell` output? | No: tail-weighted cut; revisit if evals show lost failures. | No agent found extracts errors by pattern. SWE-agent replaces old outputs with "Old output omitted (N lines)" ([13]), and a NeurIPS 2025 study found such masking as effective as LLM summaries at about half the cost ([14]). |

The same sources support decisions the plan already made: Cline drops older reads of a file and keeps the latest ([6]), as stale-read elision does; [14] supports packing without a model; and llama.cpp reuses its cache only up to the first changed token ([15]), which is why the view freezes its prefix between cut advances.

[1]: https://blog.fsck.com/agent-blog/2026/02/22/claude-code-session-continuation/
[2]: https://dev.to/rigby_/what-actually-happens-when-you-run-compact-in-claude-code-3kl9
[3]: https://codex.danielvaughan.com/2026/03/31/codex-cli-context-compaction-architecture/
[4]: https://docs.openhands.dev/sdk/arch/condenser
[5]: https://github.com/openai/codex/issues/4106
[6]: https://cline.bot/blog/inside-clines-framework-for-optimizing-context-maintaining-narrative-integrity-and-enabling-smarter-ai
[7]: https://lin-guanguo.github.io/llm-memory-research/opencode.research/
[8]: https://developers.openai.com/codex/config-advanced
[9]: https://docs.cline.bot/exploring-clines-tools/new-task-tool
[10]: https://docs.roocode.com/features/boomerang-tasks
[11]: https://claudeissues.com/issue/6910-bug-read-tool-does-not-limit-itself-to-2000-lines-by-default
[12]: https://openoxide.pages.dev/features/context/token-budgeting/
[13]: https://arxiv.org/pdf/2405.15793
[14]: https://arxiv.org/html/2508.21433v3
[15]: https://github.com/ggml-org/llama.cpp/discussions/13606
[16]: https://docs.cline.bot/features/auto-compact

## Still open

Numbers for the evals to settle, not design questions:

- **Budget shares:** the share of the input budget for a `read_file`/`glob`/`grep` page (proposed ⅛), the verbatim tail kept when packing (~25–35%), and the packed prefix cap (~15–20%).
- **`shell` split:** head and tail proportions for large output (proposed ⅓ and ⅔).
- **`defer_rare_tools`:** whether it should turn on by itself below some window size, once evals show what deferring saves.
