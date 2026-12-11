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

The Rust tasks need `cargo` on `PATH`.
