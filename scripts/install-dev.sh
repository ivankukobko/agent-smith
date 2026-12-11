#!/usr/bin/env bash
# Developer install: builds the agent-smith Docker image, writes a starter config (never overwrites one),
# and installs the `smith` command (a symlink to scripts/smith-docker).
#
#   scripts/install-dev.sh                         # model: first one installed in Ollama
#   scripts/install-dev.sh --model ollama/qwen3-coder
#
# Re-run it after pulling changes to rebuild the image. Safe to run repeatedly.
set -euo pipefail

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
image="${AGENT_SMITH_IMAGE:-agent-smith}"
config_dir="${AGENT_SMITH_DOCKER_CONFIG:-$HOME/.config/agent-smith-docker}"
bin_dir="${AGENT_SMITH_BIN_DIR:-$HOME/.local/bin}"
ollama_url="${OLLAMA_HOST_URL:-http://localhost:11434}"
ollama_url="${ollama_url%/}"
# The same server as seen from inside the container: a loopback host becomes host.docker.internal.
container_ollama_url="$(printf '%s' "$ollama_url" \
  | sed -E 's#^(https?://)(localhost|127\.0\.0\.1|\[::1\])([:/]|$)#\1host.docker.internal\3#')"
model=""

while [ $# -gt 0 ]; do
  case "$1" in
    --model) model="${2:?--model needs a value like ollama/qwen3-coder}"; shift 2 ;;
    -h|--help) sed -n '2,8p' "$0"; exit 0 ;;
    *) printf 'unknown option: %s\n' "$1" >&2; exit 2 ;;
  esac
done

step() { printf '\n==> %s\n' "$*"; }
die() { printf 'install-dev: %s\n' "$*" >&2; exit 1; }

step "Checking Docker"
command -v docker >/dev/null 2>&1 || die "docker is not installed (https://docs.docker.com/get-docker/)"
docker info >/dev/null 2>&1 || die "the Docker daemon is not running; start Docker and retry"

step "Building image '$image' (first build takes a few minutes)"
docker build --tag "$image" "$repo"

step "Config in $config_dir"
config="$config_dir/config.toml"
if [ -f "$config" ]; then
  echo "kept existing $config"
else
  if [ -z "$model" ] && command -v curl >/dev/null 2>&1; then
    # First locally installed Ollama model, if Ollama is running.
    first="$(curl -fsS -m 3 "$ollama_url/api/tags" 2>/dev/null \
      | grep -o '"name":"[^"]*"' | head -n 1 | cut -d '"' -f 4 || true)"
    if [ -n "$first" ]; then model="ollama/$first"; fi
  fi
  mkdir -p "$config_dir"
  {
    echo "# agent-smith config used by the Docker wrapper (scripts/smith-docker)."
    echo "# Full reference: $repo/config.example.toml"
    if [ -n "$model" ]; then
      echo "default_model = \"$model\""
    else
      echo "# No model found. Start Ollama and pull one, then set e.g.:"
      echo "# default_model = \"ollama/qwen3-coder\""
    fi
    echo
    echo "# Inside the container, the host's Ollama is host.docker.internal, not localhost."
    echo "[providers.ollama]"
    echo "base_url = \"$container_ollama_url/v1\""
    if [ "$(uname -s)" = "Darwin" ]; then
      echo
      echo "# Docker Desktop's file sharing and the Linux sandbox don't work together: the container is the sandbox."
      echo "[sandbox]"
      echo "mode = \"container\""
    fi
  } > "$config"
  echo "wrote $config${model:+ (default_model = $model)}"
fi

step "Installing the smith command in $bin_dir"
mkdir -p "$bin_dir"
target="$repo/scripts/smith-docker"
link="$bin_dir/smith"
if [ -L "$link" ] || [ ! -e "$link" ]; then
  ln -sfn "$target" "$link"
  echo "$link -> $target"
else
  echo "left $link alone: it exists and is not a symlink (a native install?)."
  echo "run the wrapper directly instead: $target"
fi
case ":$PATH:" in
  *":$bin_dir:"*) ;;
  *) echo "note: $bin_dir is not on your PATH; add this to your shell profile:"
     echo "  export PATH=\"$bin_dir:\$PATH\"" ;;
esac

step "Done"
echo "From any project folder:  smith exec \"what does this project do?\""
echo "Tip: start Ollama with a bigger context window for agent work:  OLLAMA_CONTEXT_LENGTH=32768 ollama serve"
