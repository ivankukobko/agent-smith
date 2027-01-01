# Development

[← README](../README.md)

Contributing guidelines, safety rules and the checks to run before calling a change done are in
[AGENTS.md](../AGENTS.md). Design notes: [ARCHITECTURE.md](ARCHITECTURE.md), [adr/](adr/). Releases:
[RELEASING.md](RELEASING.md).

## Dev container

No local Rust toolchain is required; everything runs in the dev container.

```bash
docker build --target dev -t agent-smith-dev .
```

```bash
docker run --rm -v "$PWD":/work -v agent-smith-cargo:/usr/local/cargo/registry -v agent-smith-target:/work/target agent-smith-dev cargo test --workspace
```

```bash
docker compose up -d ollama   # local model server for live smoke tests
```

On macOS, Docker has no Metal GPU access, so Ollama in the container is CPU-only. For real use, run Ollama
natively.

## The Docker wrapper

`scripts/install-dev.sh` builds the runtime image (`agent-smith`, the `runtime` stage of the same Dockerfile) and
installs the `smith` wrapper; see [Run in Docker](install.md#run-in-docker). Overrides:

- `AGENT_SMITH_IMAGE`
- `AGENT_SMITH_DOCKER_CONFIG`
- `AGENT_SMITH_BIN_DIR`
- `OLLAMA_HOST_URL` (default `http://localhost:11434`; used to list models and, with `localhost` swapped for
  `host.docker.internal`, as the container's Ollama endpoint)

## Tests

Tests need no network or API keys:

- the agent loop runs against a scripted model (`smith_providers::mock`);
- the provider adapters run against a fake HTTP server (`smith-testkit`) replaying SSE in each API's wire
  format: streams written from the APIs' documentation, and streams recorded from LM Studio
  (`scripts/record-fixtures.sh` records them again).

## Evals

`smith eval` runs the small tasks in [`evals/`](../evals/) against a model and checks each result, to compare
models or see whether a prompt or tool change helped.

```bash
smith --model lmstudio/google/gemma-4-e4b eval --repeat 3
```

- Each run works in a fresh temporary git repository.
- `--repeat N` runs each task N times, `--json` prints a line per run, and `--keep` leaves the workspaces for a
  look.
- A task is a directory with `task.toml` (the `prompt`, and a `check` command that passes by exiting 0) and its
  starting files in `files/`; see [evals/README.md](../evals/README.md).
- A task can bring its own search results, so `web_search` is tested without a service or the network.
- Tasks run in auto mode unless they set `approval`.
- They spend tokens like any prompt, so mind the cost on a paid API.
- Besides pass or fail, each run reports what shows how a model copes with a small window: tool calls that
  failed, the largest request (`peak`), how often the conversation was trimmed or compacted to fit, and the time
  spent waiting for the first output of each request (`prefill`, mostly the server reading the prompt). `--json`
  has them as `failed_calls`, `peak_context`, `context_window`, `trims` and `prefill_secs`.

To run them against a model in LM Studio with the settings the
[local-model plan](plans/local-model-harness.md) uses, so that results from different machines can be compared:

```bash
scripts/eval-local.sh --model qwen/qwen3.5-9b --context 16384
```

It pulls the current branch, builds smith in `target/release` (without installing it), loads the model, runs
every task three times with reasoning off and a 15-minute cap a prompt, and unloads the model again. Each run
prints a line, and everything is kept in `~/smith-evals/<date>-<model>-<context>/`: `results.jsonl`, smith's
stderr, and `info.txt` with the smith commit, the machine, and swap use before and after, since swapping slows a
local model down more than anything else. `--help` lists the options. It needs LM Studio, `git`, `cargo` and
`python3`.
