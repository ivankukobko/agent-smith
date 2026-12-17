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
- [Open questions](#open-questions)

## Problem and constraints

Running local models with limited RAM creates two coupled bottlenecks:

- **Small KV cache and slow prefill.** Context windows are typically 8k–32k tokens, and smaller models lose coherence well before reaching 100% utilization. Any change to the prompt prefix forces a slow re-prefill on local servers (llama.cpp, Ollama, LM Studio).
- **Weaker metacognition.** Small models rarely track how full their window is, struggle to write self-contained `subagent` briefs, and frequently get stuck retrying exact-match edits or re-reading large files.

All changes must preserve `agent-smith`'s core invariants:

- **One choke point.** Every tool call still goes through `Session::execute` → `Policy::authorize` → the sandbox ([architecture](../ARCHITECTURE.md)).
- **Untrusted project configs only narrow.** Any new per-project option must enforce narrowing rules in [`apply_untrusted`](../../crates/smith-config/src/load.rs) until `smith trust` ([ADR 0005](../adr/0005-project-rules-only-narrow.md)).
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

- **Non-destructive pruning.** `fit_context` trims the view, not `self.messages`, so `self.messages` and `self.marks` stay untouched. `/rewind` truncates canonical history and invalidates the view. Switching with `/model` from a 16k local model to a larger hosted one drops the aggressive view and exposes the intact history.
- **Keep the prefix stable, as today.** Local servers reuse the KV cache only while the prompt prefix stays byte-for-byte identical across turns. `make_room` already gets this right by trimming in one jump and leaving the prefix alone until the next overflow. The view must not lose that: rebuilding a sliding window or rewriting a summary at message 0 on every turn would force a full re-prefill each turn. `ContextView` freezes `(cut, folded_prefix)` across turns as new messages are appended to `messages[cut..]`. `cut` advances in one jump only when:
  1. estimated tokens cross the packing or trimming threshold, jumping back down to a target fraction, as `TARGET_FRACTION` does in [context.rs](../../crates/smith-core/src/context.rs);
  2. a step boundary completes (in step mode);
  3. `/rewind`, `/compact`, `/model`, or a [`ContextProbe`](../../crates/smith-core/src/lib.rs) window change (`set_context_window`) invalidates the projection.
- **Reasoning blocks.** `strip_thinking` runs on the projected view when `cut` advances, leaving canonical reasoning intact. The existing checks stay on canonical history: a change of model, system prompt or tools (`thinking_prefix`), and a provider refusing earlier reasoning (`is_thinking_rejection`).

### What reads `self.messages` today

Each of these has to choose between canonical history and the view. Most keep canonical history:

| Reader | Where | Reads |
| --- | --- | --- |
| Request building, `fit_context` | [session.rs](../../crates/smith-core/src/session.rs), [session/compaction.rs](../../crates/smith-core/src/session/compaction.rs) | the view |
| `context_breakdown` (`/context` in the TUI, the side panel, ACP) | [session.rs](../../crates/smith-core/src/session.rs), [breakdown.rs](../../crates/smith-core/src/breakdown.rs) | the view, plus the packed part as its own category (how many messages it replaced, its size), so `/context` keeps showing what is sent |
| `compact_if_full` threshold | [session/compaction.rs](../../crates/smith-core/src/session/compaction.rs) | the view, or compaction fires on history that is no longer sent |
| `compact_now` transcript | [session/compaction.rs](../../crates/smith-core/src/session/compaction.rs) | canonical history; whether it still clears `marks` once the view exists is a decision for Phase A |
| Saving and resuming (`SessionStore::save`, `Session::restore`, `title_of`) | [store.rs](../../crates/smith-core/src/store.rs), [session/rewind.rs](../../crates/smith-core/src/session/rewind.rs), ACP `save` in [smith-acp](../../crates/smith-acp/src/lib.rs), [models/switcher.rs](../../crates/smith-cli/src/models/switcher.rs) | canonical history (see [open questions](#open-questions) for the view) |
| `/rewind`, `todos`, `rewind_points` | [session/rewind.rs](../../crates/smith-core/src/session/rewind.rs), [session.rs](../../crates/smith-core/src/session.rs) | canonical history |
| Subagents | [session/subagents.rs](../../crates/smith-core/src/session/subagents.rs) | their own `Session`, so their own view |
| ACP history replay | [smith-acp](../../crates/smith-acp/src/lib.rs) | canonical history |

`Session::messages()` keeps returning canonical history. Many tests in `crates/smith-core/tests/agent_loop/` assert on it. Any test that expects trimmed content in `messages()` must check the request the fake server received instead, as `old_tool_output_is_elided_to_fit_the_window` already does.

## Workstream 1: window-aware tool sizing and cleaner ingestion

The cheapest tokens to save are tokens never placed in the conversation:

- **Window-scaled `read_file` defaults ([read.rs](../../crates/smith-tools/src/read.rs)).** `DEFAULT_LIMIT` is fixed at `2000` lines. Afterwards the output is bounded only by `Session::result_cap` (see [today](#what-the-code-does-today)), which cuts it in the middle. When `limit` is omitted, scale the default line limit with the loaded `context_window`, for example ~200 lines at ≤16k, ~400 at ≤32k, and `2000` at ≥128k. `limit` stays optional and can be set explicitly up to `MAX_LIMIT` (`4000`). Small models then get whole line-numbered pages ending in `(lines X-Y of Z; continue with offset ...)` instead of a file with its middle cut out, and large models keep large reads.
- **Window-scaled `glob` and `grep` ([search.rs](../../crates/smith-tools/src/search.rs)).** Scale `MAX_GLOB_RESULTS` (`500`) and `DEFAULT_GREP_RESULTS` (`200`, up to `MAX_GREP_RESULTS` `1000` when asked) down on small windows. `grep` stops at the first match past its limit, so it doesn't know the total. When `grep` matches exceed the cap, auto-collapse the output to per-file match counts (for example `crates/smith-core/src/session.rs (48 matches)`) so the model can target a path instead of reading truncated match lines. Consider an optional `files_only` flag.
- **Smart `shell` output folding ([shell.rs](../../crates/smith-tools/src/shell.rs)).** Today large build or test output is cut by `truncate_middle` to the first two thirds and the last third of `result_cap`, whatever the content. Instead, keep the exit status, compiler and test error lines, and the tail, and drop progress and passing-test lines first.
- **Fixed prompt overhead ([prompt.rs](../../crates/smith-core/src/prompt.rs), [tool_search.rs](../../crates/smith-core/src/tool_search.rs)).** `AGENTS.md` currently allows up to `AGENTS_MD_MAX_BYTES` (`32 KiB`), which can occupy half of a 16k window. Scale that cap proportionally on small windows (with a truncation notice) and optionally defer rarely used built-in tools (`web_fetch`, `git_init`, `subagent`) via `tool_search` when the window is small.
- **How tools learn the window.** `Tool::call` gets only `(workspace, input)` ([lib.rs](../../crates/smith-tools/src/lib.rs)), and `default_tools` / `read_only_tools` build `ReadFile`, `GlobTool` and `GrepTool` as unit structs. Window-scaled defaults need a small shared `ToolDefaults` handle (for example `Arc` of an atomic or a lock) passed to those constructors. The session updates it whenever the budget changes (`set_context_window`, `/model`). That keeps `smith-tools` free of a `smith-config` dependency.

## Workstream 2: cut small-model retry loops

Every failed tool call on a local model wastes both context and a slow inference turn:

- **Actionable `edit_file` mismatch errors ([edit.rs](../../crates/smith-tools/src/edit.rs)).** Today a missing `old_string` gets one generic message ("Copy it exactly from the file, including whitespace, without read_file's line numbers"). A string that occurs more than once already gets its line numbers, and CRLF files are matched the way `read_file` showed them. Add three things: return the closest matching lines with line numbers, so the model can fix indentation or a typo without another `read_file`; say "this looks like read_file line numbers" only when `old_string` actually starts with such prefixes (`   123\t`); and say when the match succeeds once surrounding whitespace is ignored. Matching stays exact: the hint only tells the model what to send next.
- **Forgiving parameter aliases.** Follow the `#[serde(alias = ...)]` pattern already used for the status values in [`todo.rs`](../../crates/smith-tools/src/todo.rs), this time on argument fields, across high-frequency tools (`read_file`, `edit_file`, `write_file`, `grep`, `shell`), such as `file_path` for `path`, `old_text`/`new_text` for `old_string`/`new_string`, and `cmd` for `command`, and include a one-line JSON example on invalid-input errors.
- **Lightweight `outline` tool (optional).** Return top-level symbols and line ranges for a file (functions, types, `impl` blocks, classes) so a small model can jump directly to `read_file(path, offset, limit)` instead of paging through whole files.

## Workstream 3: stale-read elision and deterministic packing

- **Stale-read elision priority ([context.rs](../../crates/smith-core/src/context.rs)).** Before eliding live context, collapse older `read_file` results for files that were subsequently edited (`edit_file`/`write_file`) or re-read over overlapping lines. This saves tokens and stops small models from copying outdated code from earlier turns. Elision rewrites bytes earlier in the prompt, so it applies only when `cut` advances (see [the core architecture](#core-architecture-canonical-history-vs-sticky-model-view)), never between turns, or it invalidates the KV-cache prefix.
- **Deterministic zero-LLM `pack` mode ([compact.rs](../../crates/smith-core/src/compact.rs)).** Auto-compaction defaults to hosted providers only (`compaction.auto = "remote"` in [`CompactionConfig`](../../crates/smith-config/src/model.rs); [`setup.rs`](../../crates/smith-cli/src/setup.rs) turns it off for local servers), because asking a local model to summarize a full window takes minutes and can lose exact paths or errors. So local models today fall back to `make_room` elision only. Add a deterministic `pack` mode that rebuilds `folded_prefix` in under a millisecond from facts the harness already owns:
  - the user's original prompt(s) and constraints verbatim;
  - the latest `todo_write` checklist;
  - files changed so far (paths and short diff stats from `Workspace` / checkpoints);
  - the latest shell command's exit code and error lines if failing;
  - brief assistant conclusion text from earlier turns (dropping noisy intermediate tool calls/results) plus the last 1–2 exchanges verbatim.

  *Trade-off:* purely verbal observations from discarded read-only exploration can be lost unless echoed in the assistant's turn text or `todo_write`, which keeping brief assistant conclusions largely mitigates.

### How deterministic packing works

Deterministic packing is a pure-Rust pass over canonical `self.messages` (no model call, sub-millisecond runtime):

1. **Trigger and safe `cut` selection.** Packing runs only when projected tokens cross `pack_at_percent` (keeping the prompt prefix frozen between packs so the local server reuses its KV cache). Walk backward from the end of `self.messages` to retain a verbatim recent tail (`messages[cut..]`) targeting ~25–35% of `input_budget`. Land `cut` on a clean turn boundary—never splitting an `Assistant(ToolUse)` from its matching `User(ToolResult)`—and always keep at least the latest user prompt and current tool turn intact.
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
- **Lean search subagent mode.** Optionally restrict exploratory `subagent` calls to read-only search tools (`glob`, `grep`, `read_file`) to shrink schema prefill overhead when local models do use `subagent` directly.

## Configuration: per-model and per-project

Context size and model capability vary **per model**, while codebase size and workflow rules vary **per project**. Both layers should be configurable without breaking [ADR 0005](../adr/0005-project-rules-only-narrow.md).

### Proposed schema

Add a top-level `[harness]` table in `crates/smith-config/src/model.rs` and an optional `harness` override on `ModelInfo` (supporting either a full table or a shorthand profile such as `"standard"` or `"aggressive"`):

```toml
# User config (~/.config/agent-smith/config.toml)

[harness]
pruning = "auto"           # "auto" (pack on local/small, elide on large) | "elide" | "pack" | "compact"
pack_at_percent = 70       # advance ContextView cut when projected usage crosses this %
scale_tool_limits = true   # scale default read_file / glob / grep limits with context_window
step_mode = "off"          # "off" | "goal" (fresh context per todo_write step in /goal) | "auto"
defer_rare_tools = false   # defer web_fetch / git_init via tool_search on small windows

[providers.ollama.models."qwen3:8b"]
context_window = 16384
effort = "off"
harness = "aggressive"     # shorthand, or [providers.ollama.models."qwen3:8b".harness]
```

Project config (`.agent-smith/config.toml`):

```toml
[harness]
scale_tool_limits = true
pruning = "pack"
step_mode = "goal"         # applied only after `smith trust`
defer_rare_tools = true
```

### Precedence

From lowest to highest precedence (consistent with [configuration layers](../configuration.md#layers)):

1. Built-in defaults derived from the loaded `context_window` (via [`ContextProbe`](../../crates/smith-core/src/lib.rs)) and whether the provider is loopback.
2. System `[harness]`.
3. User `[harness]`.
4. Project `[harness]` (filtered through `apply_untrusted` unless the project is trusted).
5. Per-model `harness` (user model entry, then trusted project model entry).
6. Mid-session `/model` switch recomputes `ContextView` from canonical history using the new model's effective harness settings.

### Untrusted project rules (ADR 0005)

Until `smith trust` is run, [`apply_untrusted`](../../crates/smith-config/src/load.rs) must treat `.agent-smith/config.toml` as attacker-controlled:

How `apply_untrusted` works today: it walks the project's top-level keys. Each known key has its own rule (`approval`, `limits` via `Limits::tighten_from`, `mcp`, `sandbox`, `sessions`, `policy`, `subagents`, `max_child_sessions`). Every other key, `compaction` included, is ignored and reported in `ignored_project_keys`. The test `config_keys_are_accounted_for_in_untrusted_policy` lists every top-level key, so adding `harness` fails it until the key gets a rule (or is deliberately left to the ignore branch). Write the rule as an `apply_untrusted_harness` function, like the `mcp` and `sandbox` ones.

Proposed rules, key by key:

| Key | Allowed from an untrusted project | Ignored and reported |
| --- | --- | --- |
| `pack_at_percent` | lowering it, down to a fixed floor in code (proposed `50`) | any value above the effective system/user value (packing later loosens limits), or below the floor (frequent cut advances force KV-cache re-prefills) |
| `scale_tool_limits` | `true`, and only in the direction that makes defaults smaller on small windows | `false`, and anything that makes defaults larger on large windows |
| `step_mode` | `"off"` | `"goal"`, `"auto"` |
| `defer_rare_tools` | `true` | `false` |
| `pruning` | open: see `"pack"` in [open questions](#open-questions) | `"compact"` (forces model calls for summaries: spend, and stalls on local servers); `"elide"` and `"auto"` (their effect depends on the window, which the project doesn't control) |
| per-model `harness` | nothing: `providers` is ignored as a whole for untrusted projects | all of it |

Output size stays bounded by `limits.max_tool_output_bytes`, which already only tightens for untrusted configs. `subagents` keeps its existing rule (turning it off is allowed).

When configuration changes land in code, update `config.schema.json` (`cargo run -q -p smith-cli -- config schema > config.schema.json`), `config.example.toml`, [configuration.md](../configuration.md), [models.md](../models.md), and [THREAT_MODEL.md](../THREAT_MODEL.md) if any trust or prompt-injection surface changes.

## Phased roadmap and evaluation

0. **Before any phase: baselines.** [`evals/`](../../evals/) has four tasks (`answer-from-code`, `edit-config`, `fix-subtraction`, `rename-function`), too few and too small to show a change in turns or failed tool calls. Add tasks that need long files, several edits and a failing build, then record baselines on the local models below.
1. **Phase A — Canonical history vs. sticky `ContextView`.** Decouple canonical `Session::messages` from the projected `ChatRequest` payload, keep the prefix stable between cut advances as `make_room` does today, and elide stale reads first. Move `fit_context`, `compact_if_full` and `context_breakdown` onto the view (see [what reads `self.messages`](#what-reads-selfmessages-today)). Verify that `/rewind`, `/model` upgrades and saved sessions keep the intact history, and that `/context` matches the request sent.
2. **Phase B — Low-risk tool ergonomics.** It doesn't depend on Phase A and can land first. Window-scaled `read_file`/`glob`/`grep` defaults, `grep` file-summary collapse on overflow, `edit_file` closest-match hints + line-prefix detection, and core tool parameter aliases.
3. **Phase C — Deterministic `pack` and `[harness]` config.** Implement zero-LLM packing in `compact.rs`, add `[harness]` and `ModelInfo.harness` in `smith-config` with `apply_untrusted` tests, and regenerate `config.schema.json`.
4. **Phase D — Fresh-context step execution and extras.** Add `step_mode = "goal"` fresh-context execution, optional lean read-only `subagent` mode, smart `shell` error folding, and evaluate whether an `outline` tool earns its schema tokens.

**Evaluation:** Benchmark each phase using `smith eval` (`evals/`, see [development.md](../development.md)) against representative local models (4B–14B at 16k and 32k context windows), tracking pass rate, turns per task, failed tool calls, peak context tokens, and wall-clock time (prefill vs. decode).

### Crate placement

Implement inside existing crates rather than creating a new `smith-harness` crate:

- **`smith-core`:** `view.rs` (next to `context.rs`) for `ContextView` and stale-read elision priority. The packing pass goes in `compact.rs`, as Workstream 3 and Phase C say (split it into `pack.rs` only if it grows). Projection wiring goes in `session.rs` (request building, `context_breakdown`) and `session/compaction.rs` (`fit_context`, `compact_if_full`, `compact_now`). Per-step `ContextView` resets go in `session/goal.rs` (`run_goal`), with any step-scheduling logic in `goal.rs`. The window-scaled `AGENTS.md` cap goes in `prompt.rs`, and `breakdown.rs` reports the packed prefix.
- **`smith-tools`:** window-scaled defaults, `grep` collapse, `edit_file` mismatch hints, parameter aliases, and `shell` folding—keeping `smith-tools` free of a `smith-config` dependency via a lightweight shared `ToolDefaults` handle updated when the window changes.
- **`smith-config`:** `HarnessConfig`, `ModelInfo.harness`, precedence merging, and `apply_untrusted` narrowing rules in `model.rs` and `load.rs`.
- **`smith-cli`:** resolve the effective harness settings from config, the active `ModelInfo`, and loopback/`ContextProbe` in `setup.rs` (next to where `compaction.auto` is resolved today). Mid-session `/model` switches go in `models/` (`switcher.rs`).

## Open questions

- **Window breakpoints:** What exact `context_window` thresholds and default line limits give the fewest wasted round-trips on `read_file` without blowing up 16k/32k windows?
- **Persistence of `ContextView`:** Should the `cut` epoch and `folded_prefix` be saved with the session, so a resume reuses the same prefix, or rebuilt from canonical `messages` on load? Saving them means a new field in `SavedSession` and a `SESSION_FILE_VERSION` bump. Rebuilding is simpler, and a resume re-prefills anyway once the server has dropped its cache. Decide before Phase A, because it sets what `SessionStore::save` and `Session::restore` take.
- **`/compact` and `/rewind` with a view:** `compact_now` clears `marks` because it replaces history. With a view, it could fold into `folded_prefix` and keep canonical history and marks. That makes `/rewind` work across compactions, but saved sessions keep growing. Decide in Phase A.
- **`pruning = "pack"` for untrusted projects:** packing narrows what is sent and costs no model calls, but it drops content the user's `"elide"` would have kept. Allow it, or leave it to the user's config?
- **Default `step_mode` for small local models:** Should `step_mode = "goal"` be opt-in (`"off"` by default) or enabled automatically in `/goal` when `context_window <= 32768` on a loopback server?
- **Relation to existing `compaction.at_percent`:** [`CompactionConfig`](../../crates/smith-config/src/model.rs) already has `at_percent` (default `80`) for compaction. Should `pack_at_percent` be a separate key, an alias, or a mode of the same threshold? It also shows up in `/context` (`auto_compact_at` in [breakdown.rs](../../crates/smith-core/src/breakdown.rs) marks where compaction fires), so the breakdown needs to know which threshold applies. The whole `compaction` table is ignored for untrusted projects (it has no rule in `apply_untrusted`). If the two thresholds merge, an untrusted project can't set either; if they stay separate, `pack_at_percent` gets the rule above.
- **Shell folding heuristics:** What lightweight failure-extraction rules work reliably across `cargo`, `pytest`, `npm`/`vitest`, and `go test` without hiding needed context?
