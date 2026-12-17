# Evals

Small tasks for `smith eval`, to see how a model (or a prompt or tool change) does:

```bash
smith eval                      # every task here, with the default model
smith --model lmstudio/google/gemma-4-e4b eval --repeat 3 fix-subtraction
smith eval --json > results.jsonl
```

Each task is a directory with `task.toml` (`prompt`, `check`, optionally `approval` and `goal`) and the starting
files in `files/`. A run copies them into a fresh git repository, runs the prompt (in auto mode unless the task
says otherwise), and passes when `check` exits 0. The check runs in the sandbox, in the workspace; the agent's
final answer is in `.smith-eval-answer` there, for tasks that ask a question.

The Rust tasks need `cargo` on `PATH`, the Python ones `python3`.

| Task | What it tests |
| --- | --- |
| `answer-from-code` | answering a question from two files (read-only) |
| `edit-config` | a small, exact edit |
| `fix-subtraction` | a one-line bug in a tiny Rust crate |
| `rename-function` | a rename across a Rust crate |
| `fix-deep-in-long-file` | a one-character bug near the end of a 2700-line file that doesn't fit a small window |
| `answer-from-many-files` | finding one value among 80 similar modules (read-only) |
| `add-field-across-files` | a feature that needs edits in three files, described by tests |
| `fix-with-noisy-tests` | a bug found through 260 tests' worth of log output |
| `implement-todos-goal` | six functions over several goal rounds, enough to fill a 16k window |

The last five were added for the local-model work in
[docs/plans/local-model-harness.md](../docs/plans/local-model-harness.md); their files were generated, and each
`task.toml` says where the bug or the answer is.
