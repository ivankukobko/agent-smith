# LM Studio recordings

Raw SSE from LM Studio serving `google/gemma-4-e4b` (Gemma 4 E4B), recorded with `curl -N` on 2026-12-11.
Every request had the system prompt "Use tools when needed." and one `read_file(path)` tool, and asked
"Read the file README.md".

- `chat-tool.sse`, `responses-tool.sse`: the first turn. The model reasons, then calls `read_file`.
- `chat-text.sse`, `responses-text.sse`: the next turn, after the call returned "The answer is 42.". The model
  reasons, then answers.

`wire.rs` replays them. To record again, run the requests in `scripts/record-fixtures.sh` against a server that
has the model loaded.
