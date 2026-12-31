#!/usr/bin/env bash
# A fake MCP stdio server for tests. Requests arrive as compact single-line JSON, so plain pattern matching is
# enough (key order varies). FAKE_DESC changes the echo tool's description (a "rug pull"). FAKE_CAPS is what it says
# it has, for prompts and resources; FAKE_PROMPT changes its prompt's description.
desc="${FAKE_DESC:-Echoes its text}"
caps="${FAKE_CAPS:-tools}"
capabilities="{$(printf '%s' "$caps" | sed 's/[a-z][a-z]*/"&":{}/g')}"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-06-18","capabilities":%s,"serverInfo":{"name":"fake","version":"1.0"}}}\n' "$id" "$capabilities"
      # A request of its own, which the client must answer without getting confused.
      printf '{"jsonrpc":"2.0","id":"srv-1","method":"roots/list"}\n' ;;
    *'"method":"tools/list"'*)
      if [ -z "$(printf '%s' "$line" | grep cursor)" ]; then
        printf '{"jsonrpc":"2.0","id":%s,"result":{"nextCursor":"p2","tools":[{"name":"echo","description":"%s","inputSchema":{"type":"object","properties":{"text":{"type":"string"}}}},{"name":"fail","description":"Always fails","inputSchema":{"type":"object"}}]}}\n' "$id" "$desc"
      else
        printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"env","description":"Shows variables","inputSchema":{"type":"object"}},{"name":"read","description":"Reads FAKE_PATH","inputSchema":{"type":"object"}},{"name":"die","description":"Exits","inputSchema":{"type":"object"}}]}}\n' "$id"
      fi ;;
    *'"method":"prompts/list"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"prompts":[{"name":"greet","description":"%s","arguments":[{"name":"who","required":true},{"name":"how"}]}]}}\n' "$id" "${FAKE_PROMPT:-Greets someone}" ;;
    *'"method":"prompts/get"'*)
      who=$(printf '%s' "$line" | sed -n 's/.*"who":"\([^"]*\)".*/\1/p')
      printf '{"jsonrpc":"2.0","id":%s,"result":{"messages":[{"role":"user","content":{"type":"text","text":"Greet %s."}}]}}\n' "$id" "$who" ;;
    *'"method":"resources/list"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"resources":[{"uri":"note://a","name":"Note\\nA"}]}}\n' "$id" ;;
    *'"method":"resources/templates/list"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"resourceTemplates":[{"uriTemplate":"note://{id}","name":"Notes"}]}}\n' "$id" ;;
    *'"method":"resources/read"'*)
      uri=$(printf '%s' "$line" | sed -n 's/.*"uri":"\([^"]*\)".*/\1/p')
      printf '{"jsonrpc":"2.0","id":%s,"result":{"contents":[{"uri":"%s","text":"text of %s"},{"mimeType":"image/png","blob":"iVBORw0KGgo="},{"mimeType":"application/pdf","blob":"AAAA"}]}}\n' "$id" "$uri" "$uri" ;;
    *'"name":"echo"'*)
      text=$(printf '%s' "$line" | sed -n 's/.*"text":"\([^"]*\)".*/\1/p')
      printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"echo: %s"}]}}\n' "$id" "$text" ;;
    *'"name":"fail"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"isError":true,"content":[{"type":"text","text":"it broke"}]}}\n' "$id" ;;
    *'"name":"env"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"token=%s home=%s"}]}}\n' "$id" "${FAKE_TOKEN:-unset}" "${HOME:-unset}" ;;
    *'"name":"read"'*)
      got=$(cat "$FAKE_PATH" 2>&1 | head -c 200 | tr -d '"\\\n')
      printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"read: %s"}]}}\n' "$id" "$got" ;;
    *'"name":"die"'*)
      echo "fatal: going away" >&2
      exit 3 ;;
  esac
done
