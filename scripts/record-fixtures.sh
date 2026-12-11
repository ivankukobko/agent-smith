#!/bin/sh
# Records the provider replay fixtures in crates/smith-providers/tests/fixtures/lmstudio from a local LM Studio.
# Usage: scripts/record-fixtures.sh [base URL, default http://localhost:1234/v1] [model, default google/gemma-4-e4b]
set -eu
base=${1:-http://localhost:1234/v1}
model=${2:-google/gemma-4-e4b}
out=$(dirname "$0")/../crates/smith-providers/tests/fixtures/lmstudio
system='Use tools when needed.'
ask='Read the file README.md'
params='{"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}'

post() { curl -sS -N --max-time 300 "$base/$1" -H 'content-type: application/json' -d "$2" > "$out/$3"; }

chat_tools='[{"type":"function","function":{"name":"read_file","description":"Read a file","parameters":'$params'}}]'
post chat/completions '{"model":"'$model'","stream":true,"stream_options":{"include_usage":true},"max_tokens":300,
  "messages":[{"role":"system","content":"'"$system"'"},{"role":"user","content":"'"$ask"'"}],
  "tools":'"$chat_tools"'}' chat-tool.sse
post chat/completions '{"model":"'$model'","stream":true,"stream_options":{"include_usage":true},"max_tokens":300,
  "messages":[{"role":"system","content":"'"$system"'"},{"role":"user","content":"'"$ask"'"},
    {"role":"assistant","content":null,"tool_calls":[{"id":"call_1","type":"function",
      "function":{"name":"read_file","arguments":"{\"path\":\"README.md\"}"}}]},
    {"role":"tool","tool_call_id":"call_1","content":"The answer is 42."}],
  "tools":'"$chat_tools"'}' chat-text.sse

responses_tools='[{"type":"function","name":"read_file","description":"Read a file","parameters":'$params'}]'
post responses '{"model":"'$model'","stream":true,"store":false,"max_output_tokens":300,"instructions":"'"$system"'",
  "input":[{"role":"user","content":[{"type":"input_text","text":"'"$ask"'"}]}],
  "tools":'"$responses_tools"'}' responses-tool.sse
post responses '{"model":"'$model'","stream":true,"store":false,"max_output_tokens":300,"instructions":"'"$system"'",
  "input":[{"role":"user","content":[{"type":"input_text","text":"'"$ask"'"}]},
    {"type":"reasoning","summary":[],"content":[{"type":"reasoning_text","text":"I should use read_file."}]},
    {"type":"function_call","call_id":"call_1","name":"read_file","arguments":"{\"path\":\"README.md\"}"},
    {"type":"function_call_output","call_id":"call_1","output":"The answer is 42."}],
  "tools":'"$responses_tools"'}' responses-text.sse
echo "recorded into $out"
