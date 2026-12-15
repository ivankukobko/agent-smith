# Plan: Local-model harness for limited-RAM models

[← Architecture](../ARCHITECTURE.md)

This plan outlines how `agent-smith` can help small local models (roughly 4B–14B, and constrained 20B–30B models) work reliably under tight RAM and small KV caches (8k–32k tokens), without adding runtime dependencies or relying on the model to manage its own context.

- [Problem and constraints](#problem-and-constraints)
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

## Core architecture: canonical history vs. sticky model view

Today `Session::messages` is both the canonical conversation record and the exact message list sent to the provider:

- `Session::fit_context` calls [`ContextBudget::make_room`](../../crates/smith-core/src/context.rs), which mutates old tool outputs and texts in `self.messages` in place.
- [`Session::compact_now`](../../crates/smith-core/src/session.rs) replaces `self.messages` with a summary and calls `self.marks.clear()`, breaking `/rewind` across compacted history.

Separating storage from presentation fixes both issues and enables every optimization below:

```text
  self.messages (append-only canonical history)
       │   owned by /rewind, /fork, session persistence, /model upgrades
       ▼
  ContextView (ephemeral, regenerable projection)
       │   [folded_prefix covering 0..cut] + messages[cut..] (verbatim tail)
       ▼
  ChatRequest.messages
```

- **Non-destructive pruning.** `self.messages` and `self.marks` stay untouched. `/rewind` truncates canonical history and invalidates the view; switching from a 16k local model to a larger hosted model with `/model` drops the aggressive view and exposes the intact history.
- **KV-cache stability (epoch-based prefix).** Local servers reuse the KV cache only while the prompt prefix stays byte-for-byte identical across turns. Rebuilding a sliding window or rewriting a summary at message 0 on every turn would force a full re-prefill each turn. Instead, `ContextView` freezes `(cut, folded_prefix)` across turns as new messages append to `messages[cut..]`. `cut` advances in one jump only when:
  1. estimated tokens cross the packing/trimming threshold (jumping back down toward a target fraction, similar to `TARGET_FRACTION` in [context.rs](../../crates/smith-core/src/context.rs));
  2. a step boundary completes (in step mode);
  3. `/rewind`, `/compact`, `/model`, or a [`ContextProbe`](../../crates/smith-core/src/lib.rs) window change invalidates the projection.
- **Reasoning blocks.** `strip_thinking` runs only on the projected view when `cut` advances or the model/prompt/tools change, leaving canonical reasoning records intact.

## Workstream 1: window-aware tool sizing and cleaner ingestion

The cheapest tokens to save are tokens never placed in the conversation:

- **Window-scaled `read_file` defaults ([read.rs](../../crates/smith-tools/src/read.rs)).** `DEFAULT_LIMIT` is currently fixed at `2000` lines, bounded afterwards only by `Session::result_cap` (up to half of `input_budget`) and `limits.max_tool_output_bytes` (default 64 KiB). Scale the default line limit when `limit` is omitted based on the loaded `context_window`—for example, ~200 lines at ≤16k, ~400 at ≤32k, and `2000` at ≥128k—while keeping `limit` optional and explicitly overridable up to `MAX_LIMIT` (`4000`). Small models get clean line-numbered pages with `(lines X-Y of Z; continue with offset ...)` instead of awkward mid-byte truncation, and large models keep large reads.
- **Window-scaled `glob` and `grep` ([search.rs](../../crates/smith-tools/src/search.rs)).** Scale `MAX_GLOB_RESULTS` (`500`) and `DEFAULT_GREP_RESULTS` (`200`) down on small windows. When `grep` matches exceed the cap, auto-collapse the output to per-file match counts (for example `crates/smith-core/src/session.rs (48 matches)`) so the model can target a path instead of reading truncated match lines. Consider an optional `files_only` flag.
- **Smart `shell` output folding ([shell.rs](../../crates/smith-tools/src/shell.rs)).** When large build or test output is shortened to fit `result_cap`, prioritize exit status, compiler/test error lines, and the tail over uniform raw byte truncation.
- **Fixed prompt overhead ([prompt.rs](../../crates/smith-core/src/prompt.rs), [tool_search.rs](../../crates/smith-core/src/tool_search.rs)).** `AGENTS.md` currently allows up to `AGENTS_MD_MAX_BYTES` (`32 KiB`), which can occupy half of a 16k window. Scale that cap proportionally on small windows (with a truncation notice) and optionally defer rarely used built-in tools (`web_fetch`, `git_init`, `subagent`) via `tool_search` when the window is small.

## Workstream 2: cut small-model retry loops

Every failed tool call on a local model wastes both context and a slow inference turn:

- **Actionable `edit_file` mismatch errors ([edit.rs](../../crates/smith-tools/src/edit.rs)).** When `old_string` is not found, locate the closest matching lines in the file and return them with line numbers so the model can correct indentation or typos without a round-trip `read_file`. Detect accidental `read_file` line-number prefixes (`   123\t`) and point them out explicitly.
- **Forgiving parameter aliases.** Follow the `#[serde(alias = ...)]` pattern already used in [`todo.rs`](../../crates/smith-tools/src/todo.rs) across high-frequency tools (`read_file`, `edit_file`, `write_file`, `grep`, `shell`), such as `file_path` for `path`, `old_text`/`new_text` for `old_string`/`new_string`, and `cmd` for `command`, and include a one-line JSON example on invalid-input errors.
- **Lightweight `outline` tool (optional).** Return top-level symbols and line ranges for a file (functions, types, `impl` blocks, classes) so a small model can jump directly to `read_file(path, offset, limit)` instead of paging through whole files.

## Workstream 3: stale-read elision and deterministic packing

- **Stale-read elision priority ([context.rs](../../crates/smith-core/src/context.rs)).** Before eliding live context, collapse older `read_file` results for files that were subsequently edited (`edit_file`/`write_file`) or re-read over overlapping lines. This saves tokens and stops small models from copying outdated code from earlier turns. Elision rewrites bytes earlier in the prompt, so it applies only when `cut` advances (see [the core architecture](#core-architecture-canonical-history-vs-sticky-model-view)), never between turns, or it invalidates the KV-cache prefix.
- **Deterministic zero-LLM `pack` mode ([compact.rs](../../crates/smith-core/src/compact.rs)).** Auto-compaction currently defaults to `remote` only (`compaction.auto = "remote"` in [`CompactionConfig`](../../crates/smith-config/src/model.rs)) because asking a local model to summarize a full window takes minutes and can lose exact paths or errors. Add a deterministic `pack` mode that rebuilds `folded_prefix` in under a millisecond from facts the harness already owns:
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
   2. **Latest `todo_write` list:** the same backward lookup as [`Session::todos`](../../crates/smith-core/src/session.rs), which `compact_now` already relies on to keep that call.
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

- **Fresh-context step runner in `/goal` ([goal.rs](../../crates/smith-core/src/goal.rs), [`Session::run_goal`](../../crates/smith-core/src/session.rs)).** `run_goal` already loops `self.run` per round with its own `PromptMark`, so once `ContextView` exists each step does not need to go through `Session::run_subagent` (which keeps `sub.messages` out of the parent's canonical history). `run_goal`'s loop is per round, decided by the model, not per `todo_write` item, so step boundaries need a scheduler around that loop; resetting the epoch alone is not enough. The scheduler can reset the `ContextView` epoch between steps (`cut = self.messages.len()`, `folded_prefix = [step_seed]`):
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

- **Allowed (narrowing only):** lowering `pack_at_percent`, but not below a fixed floor in code (proposed `50`). Values below the floor are ignored, so an untrusted repo cannot force frequent cut advances and KV-cache re-prefills. Lowering it below the user's value is still a cost trade-off, since packs fire sooner, turning `step_mode = "off"`, keeping `subagents = false`, and `scale_tool_limits = true` only in its scale-down direction (smaller defaults on small windows, never larger defaults on large ones), `defer_rare_tools = true`. Output size stays bounded by `limits.max_tool_output_bytes`, which already only tightens for untrusted configs. A new `[harness]` key needs its own `apply_untrusted` rule; unknown keys are ignored by default ([load.rs](../../crates/smith-config/src/load.rs)).
- **Ignored and reported in `ignored_project_keys`:** enabling `step_mode = "goal"` or `"auto"`, setting `pruning = "compact"` (so an untrusted repo cannot force extra LLM summarization spend or local stalls), setting `pack_at_percent` below the floor or above the value from system or user config (a higher threshold packs later, which loosens limits), setting `pruning = "elide"` or `"auto"` (their behaviour depends on the window, which the untrusted repo does not control; use the user's or default value), raising limits or output caps, enabling `subagents = true`, or overriding per-model `harness` profiles to loosen limits.

When configuration changes land in code, update `config.schema.json` (`cargo run -q -p smith-cli -- config schema > config.schema.json`), `config.example.toml`, [configuration.md](../configuration.md), [models.md](../models.md), and [THREAT_MODEL.md](../THREAT_MODEL.md) if any trust or prompt-injection surface changes.

## Phased roadmap and evaluation

1. **Phase A — Canonical history vs. sticky `ContextView`.** Decouple canonical `Session::messages` from the projected `ChatRequest` payload, add epoch-based prefix stability, and prioritize stale-read elision. Verify `/rewind` and `/model` upgrades preserve intact history.
2. **Phase B — Low-risk tool ergonomics.** Window-scaled `read_file`/`glob`/`grep` defaults, `grep` file-summary collapse on overflow, `edit_file` closest-match hints + line-prefix detection, and core tool parameter aliases.
3. **Phase C — Deterministic `pack` and `[harness]` config.** Implement zero-LLM packing in `compact.rs`, add `[harness]` and `ModelInfo.harness` in `smith-config` with `apply_untrusted` tests, and regenerate `config.schema.json`.
4. **Phase D — Fresh-context step execution and extras.** Add `step_mode = "goal"` fresh-context execution, optional lean read-only `subagent` mode, smart `shell` error folding, and evaluate whether an `outline` tool earns its schema tokens.

**Evaluation:** Benchmark each phase using `smith eval` (`evals/`, see [development.md](../development.md)) against representative local models (4B–14B at 16k and 32k context windows), tracking pass rate, turns per task, failed tool calls, peak context tokens, and wall-clock time (prefill vs. decode).

### Crate placement

Implement inside existing crates rather than creating a new `smith-harness` crate:

- **`smith-core`:** `view.rs` (next to `context.rs`) for `ContextView` and stale-read elision priority; the packing pass goes in `compact.rs` as Workstream 3 and Phase C say (split into `pack.rs` only if it grows); `session.rs`, `goal.rs`, and `prompt.rs` for projection wiring, per-step `ContextView` resets in `run_goal`, and window-scaled `AGENTS.md` caps.
- **`smith-tools`:** window-scaled defaults, `grep` collapse, `edit_file` mismatch hints, parameter aliases, and `shell` folding—keeping `smith-tools` free of a `smith-config` dependency via a lightweight shared `ToolDefaults` handle updated when the window changes.
- **`smith-config`:** `HarnessConfig`, `ModelInfo.harness`, precedence merging, and `apply_untrusted` narrowing rules in `model.rs` and `load.rs`.
- **`smith-cli`:** resolve effective harness settings from config, active `ModelInfo`, and loopback/`ContextProbe` in `setup.rs` and `models.rs` (including mid-session `/model` switches).

## Open questions

- **Window breakpoints:** What exact `context_window` thresholds and default line limits give the fewest wasted round-trips on `read_file` without blowing up 16k/32k windows?
- **Persistence of `ContextView`:** Should the `cut` epoch and `folded_prefix` be persisted in saved sessions (faster resume without re-prefill) or recomputed purely from canonical `messages` on load?
- **Default `step_mode` for small local models:** Should `step_mode = "goal"` be opt-in (`"off"` by default) or enabled automatically in `/goal` when `context_window <= 32768` on a loopback server?
- **Relation to existing `compaction.at_percent`:** [`CompactionConfig`](../../crates/smith-config/src/model.rs) already has `at_percent` (default `80`) for compaction. Should `pack_at_percent` be a separate key, an alias, or a mode of the same threshold? Compaction config is currently ignored for untrusted projects (no rule in `apply_untrusted`), so the new key should follow the same decision.
- **Shell folding heuristics:** What lightweight failure-extraction rules work reliably across `cargo`, `pytest`, `npm`/`vitest`, and `go test` without hiding needed context?
