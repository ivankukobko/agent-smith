# Models

[← README](../README.md)

smith runs local models (Ollama, LM Studio, llama.cpp server, vLLM) and remote ones (Anthropic, OpenAI,
Gemini, OpenRouter, any OpenAI-compatible endpoint). Pick one with `--model provider/name`, `default_model` in
your config, or `/model` in the terminal UI.

- [Local models need a bigger context](#local-models-need-a-bigger-context)
- [Models without tool calling](#models-without-tool-calling)
- [The Responses API](#the-responses-api)
- [Switching models](#switching-models)
- [A model for each kind of work](#a-model-for-each-kind-of-work)
- [Effort (thinking)](#effort-thinking)
- [Cost](#cost)

## Local models need a bigger context

Ollama loads models with a small context window by default (4096 tokens), and an agent fills that in a few
tool calls. Start Ollama with a bigger one, e.g. `OLLAMA_CONTEXT_LENGTH=32768 ollama serve` (or set it in the
Ollama app's settings), and tell smith what it is:

```toml
[providers.ollama.models."qwen3-coder"]
context_window = 32768   # what `ollama ps` shows under CONTEXT, not the model's maximum
```

smith keeps every request inside that window:

- it caps large tool output;
- when the conversation grows too long, it replaces the oldest tool output with a short note (the model can
  call the tool again), and tells you;
- if even that is not enough, the prompt stops with the `context_window` limit.

Without a configured `context_window` it assumes 32768 for OpenAI-compatible servers.

> **Too high a value is the dangerous direction.** Ollama does not reject an oversized prompt: it silently drops
> the start of the conversation, question included.

**The loaded context wins.** For a server on this machine (LM Studio, Ollama, llama.cpp), smith asks before
each prompt what context the model is actually loaded with and uses that, whatever the config says, with a
notice when the two differ. This matters because a server can reload a model with another context after an idle
unload.

**LM Studio reload.** The notice says how to load the model again with your configured size. Or type `/reload`
in the terminal UI: it unloads the model and loads it again with the model's `context_window` (or
`/reload 32768`, `/reload 32k`). That needs LM Studio 0.4 or later. While a prompt is running it only says so:
reloading would cut the prompt off, so type it again when the prompt ends.

## Models without tool calling

Some local models can't take tools (Ollama answers "does not support tools"), and some small ones call them
unreliably.

For an OpenAI-compatible server, smith notices the first kind on its own: when the server refuses a request
because of its tools, it switches that model to a text protocol for the rest of the session. The tools are
described in the system prompt, the model writes
`<tool_call>{"name": "read_file", "arguments": {"path": "src/lib.rs"}}</tool_call>` in its answer, and the
results come back as text.

To use the text protocol from the start, for a model whose native calls misbehave:

```toml
[providers.lmstudio.models."google/gemma-4-e4b"]
supports_tools = false
```

The parser is forgiving: a code fence around the call, `parameters` instead of `arguments`, a missing closing
tag, and Gemma's own `<|tool_call>call:name{…}` syntax all work. A call it can't read goes back to the model as
an error that shows the format, so it can try again.

## Images from tools

Images in MCP results go to Anthropic, OpenAI and Gemini models. For a model on an OpenAI-compatible server, set
`supports_images = true` if it has vision: see [MCP](mcp.md#images).

## The Responses API

OpenAI providers (and OpenAI-compatible servers that serve `/v1/responses`: LM Studio, vLLM, Ollama) can use
OpenAI's newer API instead of Chat Completions. The model's reasoning then comes back as items smith sends with
the next request, so a reasoning model keeps its train of thought across tool calls. OpenAI's arrives encrypted;
nothing is stored on OpenAI's side.

```toml
[providers.openai]
kind = "openai"
api_key = "${env:OPENAI_API_KEY}"
api = "responses"
```

## Switching models

`/model` in the terminal UI picks another model (Enter: for this session; `s`: also make it the default), or
`/model provider/name`. It lists:

- the models in your config;
- what local Ollama and LM Studio servers have (and whether each is loaded, with how much context);
- the models of Anthropic, OpenAI and Google Gemini when their key is in your config or in the environment
  (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GEMINI_API_KEY` or `GOOGLE_API_KEY`). OpenAI and Gemini are asked which
  models the key can use, at their own API (never at a `base_url` from a config); Anthropic's are known.

To start using a hosted provider without editing the config, run `smith` with no model set up: the
[first-run list](terminal-ui.md#first-run) takes an API key and keeps it in the OS keyring.

The conversation carries on with the new model, within its context window (for a local server, the context it
has the model loaded with) and at its price: a model without one adds nothing to the cost, and what was spent
stays in the total.

## A model for each kind of work

A cheap model is enough for looking things up, and a stronger one pays off in a plan. `[models]` in your config
gives some of the work to another model; what you leave out is done by the chat's own.

```toml
[models]
subagent = "anthropic/claude-haiku-5-5"   # runs subagents
compact = "anthropic/claude-haiku-5-5"    # writes the summary when the conversation is compacted
plan = "anthropic/claude-opus-5-6"        # takes over in plan mode
```

- **Plan mode** switches to its model, with the whole conversation, and leaving it switches back. A model you pick
  with `/model` while planning stays after.
- **Compaction** with `auto = "remote"` goes by where the `compact` model runs: a local chat with a hosted one gets
  written summaries, a hosted chat with a local one is packed (see `[compaction]` in
  [`config.example.toml`](../config.example.toml)). `/compact` always uses it.
- Each model uses the `effort`, context window and price set for it; `/effort` changes only the model the chat is
  on. All of it counts towards the session's limits, `max_cost_usd` included.
- When the chat's model runs on your machine and one of these doesn't, smith says at the start what is sent to
  it. It also says when one local server has to run several models, which may not fit in memory together.
- A [named agent](customizing.md#agents) says which of these it runs on.
- If one can't be used (its key is missing, say), smith tells you and the chat's model does that work.
- These are your choice: an untrusted project's `[models]` is ignored.

## Effort (thinking)

`/effort` sets how hard the model thinks for this chat: `off`, `low`, `medium`, `high`, or `default` for the
model's own. To keep one, set `effort` under the model in `config.toml`.

Each provider gets its own option:

| Provider | What smith sends |
|---|---|
| OpenAI, Ollama, LM Studio, vLLM, Gemini | `reasoning_effort` (`off` is `"none"`); with `api = "responses"`, `reasoning.effort` |
| Claude 4.6 and later | adaptive thinking with `output_config.effort`; these can't switch thinking off, so `off` asks for `low` |
| Older Claude models | a thinking budget (none for `off` or `default`) |

Claude's reasoning goes back to it with each turn, so it keeps its train of thought across tool calls. smith
drops it when that would be refused (another model, a changed system prompt or tool list, or old messages
trimmed to fit), and if the API refuses it anyway, sends the request again without it.

`off` helps most with small local models: the answer starts sooner and leaves more context for the work.

## Cost

Cost is tracked for models with a price. Current Claude models and `gpt-5.2` have one built in (with their
cache-read and long-prompt prices, and Claude's 1M context windows). For others, set the price under the model:

```toml
[providers.openrouter.models."some/model"]
input_usd_per_mtok = 0.5
output_usd_per_mtok = 1.5
```

A cost limit can stop a session; see [limits](configuration.md#limits).
