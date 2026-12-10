#!/usr/bin/env bash
# A fake MCP stdio server for tests. Requests arrive as compact single-line JSON, so plain pattern matching is
# enough (key order varies). FAKE_DESC changes the echo tool's description (a "rug pull").
desc="${FAKE_DESC:-Echoes its text}"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"fake","version":"1.0"}}}\n' "$id"
      # A request of its own, which the client must answer without getting confused.
      printf '{"jsonrpc":"2.0","id":"srv-1","method":"roots/list"}\n' ;;
    *'"method":"tools/list"'*)
      if [ -z "$(printf '%s' "$line" | grep cursor)" ]; then
        printf '{"jsonrpc":"2.0","id":%s,"result":{"nextCursor":"p2","tools":[{"name":"echo","description":"%s","inputSchema":{"type":"object","properties":{"text":{"type":"string"}}}},{"name":"fail","description":"Always fails","inputSchema":{"type":"object"}}]}}\n' "$id" "$desc"
      else
        printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"env","description":"Shows variables","inputSchema":{"type":"object"}},{"name":"read","description":"Reads FAKE_PATH","inputSchema":{"type":"object"}},{"name":"die","description":"Exits","inputSchema":{"type":"object"}}]}}\n' "$id"
      fi ;;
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
