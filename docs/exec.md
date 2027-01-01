# Scripting with `smith exec`

[← README](../README.md)

`smith exec` runs one prompt from the command line and exits: for scripts, CI, or a quick question.

```bash
smith --model ollama/qwen3-coder exec "where is the config loaded, and what are the layers?"
```

```bash
echo "list the public API of crates/smith-config" | smith exec --json   # JSON lines: events, then a result
```

- The answer goes to stdout, progress to stderr.
- Tools that would need approval are refused: there is nobody to ask. Use `--approval auto-edit` or `auto` to
  let it change files or run commands (see [approval modes](safety.md#approval-modes)).
- A model on [your ChatGPT plan](models.md#your-chatgpt-plan) works on your own machine, but not in CI (where `CI` is
  set): use an API key there.
- Custom commands work too: `smith exec "/checklist src/main.rs"` (see [customizing](customizing.md)).

## Exit codes

| Code | Meaning |
|---|---|
| `0` | finished |
| `1` | error |
| `3` | a limit was reached |
| `4` | the agent got stuck |
| `130` | cancelled (Ctrl-C) |

## Goals

With `--goal` (and optionally `--until "<command>"`) the prompt is a goal, worked on in rounds until it is met,
as [`/goal`](terminal-ui.md#goal-mode) does in the terminal UI. The exit codes then mean:

| Code | Meaning |
|---|---|
| `0` | the goal was met |
| `3` | the rounds ran out |
| `4` | no progress |
| `5` | the agent needs you |

```bash
smith --approval auto exec --goal "make the tests pass" --until "cargo test -q"
```
