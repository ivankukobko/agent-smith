# Plan: a context breakdown (`/context` and the side panel)

Status: all four phases implemented.

## Goal

Show what fills the model's context window, by category, the way Claude's context panel does: messages, tools
(built-in and MCP), system prompt, project instructions, skills, what is reserved for the answer, and what is
free. Two places:

1. **`/context`**: a page with a stacked bar, one row per category, and the biggest items in each (which tool
   costs most, which tool results are largest), with a hint when something is cheap to fix.
2. **The side panel** (F2): the same data as a compact section, in place of today's single `context` row. A click
   on it opens `/context`.

The point is to make the context actionable: "MCP tools take 14%" leads to `mcp.tool_loading = "lazy"`, and
"tool results take 60%" leads to `/compact`.

## What exists today

- One number. After each request the session reports the provider's input token count as `last_context_tokens`
  (`AgentEvent::Usage { context_tokens, context_window, .. }`, `crates/smith-core/src/session.rs`). The footer
  (`crates/smith-tui/src/ui.rs`, `context N% of W`) and the panel's `context` row
  (`crates/smith-tui/src/panel.rs`) show it against the window; both go yellow at 60% and red at 85%.
- Session totals: `Usage` (input, output, cached, cache-write tokens) and cost.
- An estimator, not a counter. `ContextBudget` (`crates/smith-core/src/context.rs`) turns bytes into tokens with
  a bytes-per-token figure it calibrates from each reported count (clamped to 2 to 5). `request_bytes(system,
  tools, messages)` already sizes a whole request, and `message_bytes` sizes one message. Both are private to
  the crate.
- The pieces of a request are all known to the session: `SessionConfig::system_prompt` (one string: header,
  fixed guidance, then `AGENTS.md` between `<agents_md>` tags, then sandbox and plan-mode notes), `tool_defs()`
  (regular tools, loaded deferred tools, `subagent`, `spawn_session`, `skill`), `deferred` (the tools
  `tool_search` has not loaded), and `messages`.
- Tool origin is visible through `Tool::kind()`: MCP tools are `External` or `RemoteAutoApproved` and are named
  `server__tool` (`smith_mcp::qualified_name`).
- MCP servers' `instructions` are read (`crates/smith-mcp/src/client.rs:139`) but **never put in the prompt**, so
  there is no such category to show. The plan leaves it out, and adding the category is one line if that changes.
- `auto_compact_at` (percent of the window) is in `SessionConfig`; `[compaction]` has `auto` and `at_percent`.
- The panel is rebuilt from `App`/`Status` plus data it is handed (`Panel`, `lines()` in `panel.rs`); rows can
  carry a click `Target`. It is 24 to 60 columns wide, scrolls, and turns into a drawer under 100 columns.
- The worker task owns the `Session`; the UI asks it for things with `Job`s and gets `Report`s back (`/diff`,
  `/sessions`, `Report::Todos`).
- ACP's `usage_update` carries only `used` and `size`; it has no categories.

## Design

### The data: `ContextBreakdown` (smith-core)

```rust
pub struct ContextBreakdown {
    pub window: Option<u64>,        // None when unknown: no free space, no percentages
    pub reported: Option<u64>,      // the provider's input tokens for the last request, if any
    pub parts: Vec<ContextPart>,    // in display order; tokens sum to `used`
    pub reserved: u64,              // kept for the answer (min(max_output, window/4) + 5%), from ContextBudget
    pub compact_at: Option<u64>,    // tokens at which auto-compaction starts, from auto_compact_at
    pub deferred: ContextPart,      // tools not sent until `tool_search` loads them: shown, not counted
}
pub struct ContextPart { pub kind: PartKind, pub tokens: u64, pub items: Vec<(String, u64)> }
pub enum PartKind { SystemPrompt, ProjectInstructions, Tools, McpTools, Skills, Messages { .. }, Deferred }
```

`Session::context_breakdown(&self) -> ContextBreakdown` is a pure read: no provider call, no I/O.

- **System prompt**: the system string minus the `AGENTS.md` span (found by its `<agents_md>` tags, with a small
  helper in `prompt.rs` that owns those tags so the two can't drift apart).
- **Project instructions**: the `AGENTS.md` span.
- **Built-in tools**: `tool_defs()` entries whose tool is not `External`/`RemoteAutoApproved` and that are not
  `skill`. Items are per tool (name, tokens).
- **MCP tools**: the rest, grouped by server (the prefix before `__`) as items.
- **Skills**: the `skill` tool's definition (its description lists every skill).
- **Messages**, split into rows: your prompts, replies (text and reasoning), tool calls, tool results, images.
  Tool results are the biggest and the only part `make_room` can elide, so they get their own row, with the
  largest ones as items (tool name, size, message index).
- **Deferred tools**: the unloaded catalogue, as `ContextPart` outside the sum.

**Accuracy.** Each part is a byte count converted with the session's bytes-per-token figure, which it learns from
the provider's own counts (`calibrated` says whether it has yet). The parts are not scaled to the last reported
total: that count describes the request as it was sent, and the history has grown since, so scaling would skew the
proportions. `reported` is exposed next to the estimate for comparison. A tokenizer the estimate suits badly makes
the total wrong by tens of percent but keeps the proportions, which is what the view is for. An exact count
(Anthropic's `count_tokens`) is possible later for that provider only; local servers have no such endpoint.

### `/context` (smith-tui)

- `Job::Context` makes the worker call `context_breakdown` and send `Report::Context(ContextBreakdown)`, which
  the app keeps (`app.context`) and, for the command, shows in the viewer.
- A stacked bar (48 cells, a glyph per category, the reserve and free space at the end, a `|` at the
  auto-compact mark), then rows: `label  tokens  percent`. The viewer shows plain text, so there is no colour on
  this page; the glyphs and numbers carry it, and the page copies cleanly with `c`. The panel (phase 3) can use
  colour.
- Under each of tools, MCP tools, skills and tool results, the top five items, with `/context all` for the
  full list.
- Hints, only when they apply, one line each:
  - MCP tools over 10% of the window and `mcp.tool_loading` is not `lazy`: "set `mcp.tool_loading = \"lazy\"` to
    load them on demand";
  - tool results over half of what is used: "`/compact` frees this; old tool output is dropped first when the
    window fills";
  - `AGENTS.md` over 10% of the window (the size cap is not visible from the breakdown, only tokens);
  - over 80% used and auto-compact off or far away: "`/compact` now".

### The side panel

- Replace the `context` row with a section: a one-line bar, then `Messages`, `Tools`, `MCP tools`, `System`,
  `Skills`, `Free`, each `label  12.3k  7%`; rows with 0 tokens and the deferred row are left out. The existing
  "server loaded with a different context" warning stays under it.
- A click on the section (a new `Target::Context`) opens `/context`.
- Narrow panel (24 columns): labels shorten, the bar keeps its length, the percent drops before the label does.
  It scrolls like the rest.
- Refresh (as built): the worker sends a breakdown after every job, so it is always current when the panel is
  opened and nothing tracks staleness; the cost is a byte count over the history per job. The original design
  (below) asked only while shown (`context_stale`, set on `Report::Finished`, compaction, `/clear`, `/undo`, `/rewind`, resume and a
  model switch, the way `recent_stale` works). The request queues behind a running prompt, so during a prompt the
  panel keeps its last breakdown while the footer gauge keeps moving from `Usage` events.
- The footer stays as it is.

### Not in scope

- ACP: editors get `usage_update` only. A `/context` slash command for editors that answers with the same table as
  plain text is cheap once the formatter exists (phase 4), but the protocol has no place for the bar.
- `smith exec` output.
- A config key. Nothing here needs one, so there is no `apply_untrusted` rule and no schema change.

## Safety

- No new way to run anything, no network, no new file access: the breakdown is computed from what the session
  already holds. It goes through no tool and needs no approval.
- Names of tools and skills come from MCP servers and project files, which are attacker-controlled. They are
  shown through `printable()` (the panel already does this for other text) and truncated; a test covers a tool
  name with escape sequences and a very long one.
- Sizes of project files (`AGENTS.md`, skills) are shown, never their contents.

## Phases

Each phase ships on its own.

1. **Core.** `ContextBreakdown`, `ContextPart`, `Session::context_breakdown`, the `AGENTS.md` helper in
   `prompt.rs`, scaling to the reported total. Unit tests in `smith-core`:
   - parts sum to the reported total, and to the estimate when nothing is reported;
   - a session with an `External` tool, a skill and an `AGENTS.md` puts each in its own part;
   - deferred tools are listed and not counted;
   - no window gives no percentages or free space;
   - the empty session has a system prompt and tools and no messages.
2. **`/context`.** `Job::Context`, `Report::Context`, the bar and rows, items, hints, `/context all`, the command
   in the popup and `/help`. TUI tests with `FakeModels` and a scripted session: the page shows each category, a
   hint appears only when its condition holds, hostile names are cleaned.
3. **Panel.** The section, `Target::Context`, staleness and refresh, narrow layout. Panel tests next to the
   existing ones (`shows_the_server_and_flags_a_context_mismatch` is the model).
4. **Editors (done).** The page text moved into `smith-core` (`context_report`) so both frontends share it. `/context` as a text reply over ACP, in `crates/smith-acp` and
   `crates/smith-cli/src/acp.rs`, plus an `acp.rs` test.

After each phase: `cargo fmt --all`, `RUSTFLAGS="-D warnings" cargo clippy --workspace --all-targets`,
`SMITH_REQUIRE_SANDBOX=1 cargo test --workspace`, and the Linux container check when `smith-cli` changed. Docs:
`docs/terminal-ui.md` (the command and the panel), `docs/ARCHITECTURE.md` (a new numbered item), and
`docs/THREAT_MODEL.md` only for the name-cleaning rule if it isn't already covered.

## Open questions

1. **Scale to the reported total, or show raw estimates?** Decided in phase 1: raw estimates, calibrated; the
   reported total is shown beside them.
2. **Per-message detail.** The top tool results by size are enough for now; a full list of messages with a way to
   drop one is a separate, bigger feature (it changes history, and so the provider's prompt cache).
3. **Colour of reserved and free space.** Recommendation: dim for both, so the used categories stand out.
4. **Does the footer gauge also gain the bar?** Recommendation: no; the footer is one line and already
   readable.
5. **Exact counts for Anthropic through `count_tokens`.** Recommendation: later, if the estimate proves too far
   off for hosted models; it costs a request and covers one provider.
