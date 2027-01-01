# Models

[← README](../README.md)

smith runs local models (Ollama, LM Studio, llama.cpp server, vLLM) and remote ones (Anthropic, OpenAI,
Gemini, OpenRouter, any OpenAI-compatible endpoint), also through your company's cloud or
gateway. Pick one with `--model provider/name`, `default_model` in your config, or `/model` in the terminal UI.

- [Local models need a bigger context](#local-models-need-a-bigger-context)
- [Models without tool calling](#models-without-tool-calling)
- [The Responses API](#the-responses-api)
- [Adding a provider](#adding-a-provider)
- [Cloud providers and gateways](#cloud-providers-and-gateways)
- [Your ChatGPT plan](#your-chatgpt-plan)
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

## Adding a provider

Type `/provider add` in the terminal UI, or choose **Add a provider…** at the end of `/model`'s list. smith asks for:

1. the service: Anthropic, OpenAI, Gemini, one of the clouds below, or another server with Anthropic's or OpenAI's API;
2. its address, built from what you know: a region, a project, a resource name;
3. the key: pasted (kept in the OS keyring), from an environment variable, or printed by a program such as `gcloud`.

It asks the service for its models where that is possible, shows what it will add to your config, and saves it when you
confirm. The chat then uses the model you picked. Other chats that are open see the new provider after a restart.

## Cloud providers and gateways

> These follow each service's documentation and are tested against a stand-in for it. None has been tried with a real
> account yet. If something doesn't work, please report it.

`/provider add` writes these for you. By hand, in your own config:

```toml
# Claude on Amazon Bedrock, with a Bedrock API key. Models: "bedrock/anthropic.claude-…"
[providers.bedrock]
kind = "anthropic"
base_url = "https://bedrock-mantle.us-east-1.api.aws/anthropic"
api_key = "keyring:bedrock"

# Claude on Google Cloud (Vertex AI), with gcloud's sign-in. Models: "vertex/claude-…"
[providers.vertex]
kind = "vertex"
base_url = "https://aiplatform.googleapis.com/v1/projects/my-project/locations/global"
api_key_command = ["gcloud", "auth", "print-access-token"]

# Claude in Microsoft Foundry
[providers.foundry]
kind = "anthropic"
base_url = "https://my-resource.services.ai.azure.com/anthropic"
api_key = "keyring:foundry"

# Azure OpenAI
[providers.azure]
kind = "openai"
base_url = "https://my-resource.openai.azure.com/openai/v1"
auth_header = "api-key"
api_key = "keyring:azure"
```

- **Bedrock** takes API keys only; smith doesn't sign requests with AWS access keys.
- **Vertex AI:** for the locations `us` and `eu` the host is `aiplatform.us.rep.googleapis.com` (or `.eu.`), for a region
  `us-east5-aiplatform.googleapis.com`. Google has no list of the models your project can use, so smith offers the
  Claude models it knows.
- **Cost.** smith counts Claude at Anthropic's own prices. Regional and multi-region addresses cost 10% more than that,
  so set the prices [under the model](#cost) if the limit has to be exact.

### Keys that expire

`api_key_command` names a program that prints the key, in place of `api_key`:

```toml
api_key_command = ["az", "account", "get-access-token", "--resource", "https://ai.azure.com", "--query", "accessToken", "-o", "tsv"]
auth_header = "authorization"   # an Azure token is sent as a bearer token, a key isn't
```

It also fits a password manager (`["op", "read", "op://dev/anthropic/key"]`) or your company's sign-in helper.

- **It runs outside the sandbox**, as you, because it needs the network and your sign-ins. So only your own config (or
  the system's) can set it: a project's can't, even when you trust it.
- There is no shell, so `|` and `$VAR` do nothing. Give the program's name or its full path.
- It starts in your home folder and has 60 seconds. smith never shows what it prints, not even in an error.
- The key is kept in memory for five minutes, and asked for again once if the service refuses it. If the program fails,
  the request fails.

### Headers for a gateway

`auth_header` says where the key goes: `x-api-key` (the default for `anthropic`), `authorization` (`Bearer …`, the default
for the rest) or `api-key`. `headers` adds more:

```toml
[providers.work]
kind = "anthropic"
base_url = "https://llm.corp.example/anthropic"
api_key_command = ["corp-login", "token"]
headers = { X-Team = "search", X-Gateway-Token = "${env:GATEWAY_TOKEN}" }
```

Secrets in them are references, as for `api_key`. A header whose name says it holds one (`…-key`, `…-token`) is refused
with the secret itself in it.

## Your ChatGPT plan

With a ChatGPT plan you can use OpenAI's models in smith without an API key:

```sh
smith login chatgpt      # opens your browser
smith logout chatgpt
```

Or choose **Continue with ChatGPT** when smith starts without a model. Then pick a model with `/model`: they are
listed as `chatgpt/<model>`. Which ones there are depends on your plan.

**Not every plan can be used.** OpenAI decides which, and its documentation has no full list. If yours can't, the
sign-in page says "A required permission is unavailable" and offers an upgrade. Cancel there if you don't want one:
local models and API keys work without it.

> This has been tested against a stand-in for OpenAI, and with a real account up to that page, but not yet with a plan
> that qualifies. If something doesn't work, please report it.

**What is shared.** smith gets your name, your email address, an id for your account and permission to use your plan.
It keeps them in `<state dir>/auth/chatgpt.json`, which only you can read and commands can't (see
[safety](safety.md#the-sandbox)); agent-smith's developers get nothing. OpenAI gets your prompts and what the model needs
for the work, such as the files and command output it reads, as with an API key; here ChatGPT's terms and your data
settings there apply.

- **Limits.** Use counts towards your plan's limits, which
  [chatgpt.com/settings/usage](https://chatgpt.com/settings/usage) shows. When you reach one, smith says so and
  stops. It never goes on with an API key by itself.
- **Cost.** There is no price per request, so smith shows no cost and `max_cost_usd` doesn't count these models. The
  other [limits](configuration.md#limits) apply.
- **Output length.** OpenAI doesn't let a request on a plan set `max_output_tokens`, so smith's setting isn't sent.
- **Context window.** smith assumes 128000 tokens. Set `context_window` under
  `[providers.chatgpt.models."<model>"]` if yours has another.
- **Only on your own machine.** `smith exec` works there, also from your scripts, but not in CI (when the `CI`
  variable is set): use an API key for that. Don't copy the sign-in to a shared machine.
- **Signing out** ends the sign-in at OpenAI too. If OpenAI can't be reached, the tokens are still removed here, and
  smith tells you to disconnect agent-smith in ChatGPT's settings.

OpenAI calls using a plan in other apps a preview, so it may change. For any other use, an API key works as before;
both can be set up at once (`openai/<model>` and `chatgpt/<model>`).

Claude plans can't be used this way: Anthropic doesn't allow other apps to sign in with them.

## Switching models

`/model` in the terminal UI picks another model (Enter: for this session; `s`: also make it the default), or
`/model provider/name`. It lists:

- the models in your config;
- what local Ollama and LM Studio servers have (and whether each is loaded, with how much context);
- the models of your ChatGPT plan, when you are signed in;
- the models of Anthropic, OpenAI and Google Gemini when their key is in your config or in the environment
  (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GEMINI_API_KEY` or `GOOGLE_API_KEY`). OpenAI and Gemini are asked which
  models the key can use, at their own API (never at a `base_url` from a config); Anthropic's are known.

To start using another one without editing the config, [add a provider](#adding-a-provider).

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

Over Chat Completions, what a provider adds to its answer and wants back goes back too, to the model that wrote it:
Gemini's thought signatures (Gemini 3 refuses a tool call without one), `reasoning_content` (DeepSeek, Kimi,
MiniMax), OpenRouter's `reasoning_details` and Mistral's thinking. It counts toward the context window, and is the
last thing trimmed when a conversation no longer fits.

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
