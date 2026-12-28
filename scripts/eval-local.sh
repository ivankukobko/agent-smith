#!/bin/sh
# Updates this checkout, builds smith and runs the evals against a model in LM Studio, with the settings the
# local-model plan uses (docs/plans/local-model-harness.md), so results from different machines compare.
#
# Usage: scripts/eval-local.sh [options] [task ...]
#   --model ID      LM Studio model key (default qwen/qwen3.5-9b)
#   --context N     context window to load it with (default 16384)
#   --repeat N      runs per task (default 3)
#   --minutes N     time cap for each prompt (default 15)
#   --no-update     don't pull or build; use the smith already built here
# A copy of the model that is already loaded with that window is used, and left loaded afterwards.
# With no tasks it runs all of evals/. Results go to ~/smith-evals/<date>-<model>-<context>/ (or $SMITH_EVAL_OUT).
set -eu

model=qwen/qwen3.5-9b
context=16384
repeat=3
minutes=15
update=1
while [ $# -gt 0 ]; do
  case $1 in
    --model) model=$2; shift 2 ;;
    --context) context=$2; shift 2 ;;
    --repeat) repeat=$2; shift 2 ;;
    --minutes) minutes=$2; shift 2 ;;
    --no-update) update=0; shift ;;
    -h|--help) sed -n '2,12p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    --*) echo "unknown option $1 (see --help)" >&2; exit 2 ;;
    *) break ;;
  esac
done

repo=$(cd "$(dirname "$0")/.." && pwd)
cd "$repo"
lms=${LMS:-$HOME/.lmstudio/bin/lms}
url=${LMSTUDIO_URL:-http://localhost:1234/v1}

for tool in git cargo python3; do
  command -v "$tool" > /dev/null || { echo "$tool is needed but not on PATH" >&2; exit 1; }
done
[ -x "$lms" ] || { echo "LM Studio's lms isn't at $lms: install LM Studio and run it once, or set LMS" >&2; exit 1; }

if [ "$update" = 1 ]; then
  echo "== updating $(git rev-parse --abbrev-ref HEAD)"
  git pull --ff-only
  echo "== building smith"
  # Built here and run from target/, never installed, so it can't shadow the smith on PATH.
  cargo build --release -q -p smith-cli
fi
smith=$repo/target/release/smith
[ -x "$smith" ] || { echo "no smith built at $smith: run without --no-update" >&2; exit 1; }

# A second copy would take the memory twice, and requests could go to the first one, whatever window it has. So use
# a loaded copy with the right window (by its own name, which may end in ":2"), and stop if there are only others.
loaded=$("$lms" ps --json | python3 -I -c '
import json, sys
model, context = sys.argv[1], int(sys.argv[2])
copies = [m for m in json.load(sys.stdin) if model in (m.get("modelKey"), m.get("identifier"))]
same = [m for m in copies if m.get("contextLength") == context]
if same:
    print(same[0]["identifier"])
elif copies:
    sizes = ", ".join("%s (%s tokens)" % (m["identifier"], m.get("contextLength")) for m in copies)
    sys.exit("already loaded with another window: %s. Unload it with `lms unload %s`, or pass its window with --context."
             % (sizes, copies[0]["identifier"]))
' "$model" "$context")
served=${loaded:-$model}

slug=$(printf '%s' "$model" | tr '/:' '--')
out=${SMITH_EVAL_OUT:-$HOME/smith-evals}/$(date +%Y-%m-%d-%H%M)-$slug-$context
mkdir -p "$out/config" "$out/state"
cat > "$out/config/config.toml" <<EOF
default_model = "lmstudio/$served"

[providers.lmstudio]
kind = "openai-compatible"
base_url = "$url"

[providers.lmstudio.models."$served"]
context_window = $context
max_output_tokens = 4096
effort = "off"

[limits]
max_duration_secs = $((minutes * 60))
max_goal_rounds = 5
EOF

{
  echo "$("$smith" --version 2>/dev/null) at $(git rev-parse --short HEAD)"
  echo "model $model, context $context, repeat $repeat, $minutes min a prompt"
  echo "machine $(sysctl -n machdep.cpu.brand_string), $(($(sysctl -n hw.memsize) / 1073741824)) GB"
  echo "swap before: $(sysctl -n vm.swapusage)"
} | tee "$out/info.txt"

if [ -n "$loaded" ]; then
  echo "== using $loaded, already loaded with a $context-token window"
else
  echo "== loading $model with a $context-token window"
  "$lms" load "$model" --context-length "$context" -y
  # Only what this script loaded: a copy that was there before stays.
  trap '"$lms" unload "$model" > /dev/null 2>&1 || true' EXIT INT TERM
fi

echo "== running evals (results in $out)"
# --json keeps every number for comparing; the filter prints a readable line per run as it finishes.
AGENT_SMITH_CONFIG_DIR=$out/config AGENT_SMITH_STATE_DIR=$out/state \
  "$smith" eval --repeat "$repeat" --json "$@" 2> "$out/stderr.txt" | tee "$out/results.jsonl" |
  python3 -I -u -c '
import json, sys
for line in sys.stdin:
    r = json.loads(line)
    if r["type"] == "task":
        stop = "" if r["stop"] == "end_turn" else "  (%s)" % r["stop"]
        print("%-24s #%d  %s  %3d turns  %2d failed calls  peak %6d  %5.0fs (%.0fs prefill)%s" % (
            r["name"], r["run"], "pass" if r["passed"] else "FAIL", r["turns"], r["failed_calls"],
            r["peak_context"], r["secs"], r["prefill_secs"], stop))
    else:
        print("passed %d/%d, %d failed calls, %d trims, %.0fs (%.0fs prefill)" % (
            r["passed"], r["runs"], r["failed_calls"], r["trims"], r["secs"], r["prefill_secs"]))
'

echo "swap after: $(sysctl -n vm.swapusage)" | tee -a "$out/info.txt"
echo "== done: $out"
