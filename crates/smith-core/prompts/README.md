# Prompts

The fixed parts of the system prompt, built into the binary with `include_str!` (see `src/prompt.rs`). Each file
is sent as it is, so keep one instruction per line, write plain text, and end the file with a newline. The parts
that change per run (model, workspace, date, tools) are added in code, not here: these files have no placeholders.

- `base.md`: always sent.
- `editing.md`: when `edit_file` is available.
- `shell.md`: when `shell` is available.
- `plan.md`: appended in plan mode (`PLAN_MODE`); it starts with a blank line, so it can follow the rest.
