#!/usr/bin/env bash
# Smoke test do MCP server: install + initialize + tools/list + health structured.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
bash scripts/mcp-install.sh >/dev/null
DB="${TMPDIR:-/tmp}/neural-sgdb-mcp-smoke-$$.db"
export NEURAL_SGDB_DB="$DB"
BIN="$ROOT/.nsgdb/bin/mcp_server"
INIT='{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"smoke","version":"0"}}}'
LIST='{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}'
HEALTH='{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"health","arguments":{}}}'
out=$(printf '%s\n' "$INIT" "$LIST" "$HEALTH" | "$BIN" 2>/dev/null)
count=$(echo "$out" | sed -n '2p' | jq '.result.tools | length')
if [[ "$count" -ne 5 ]]; then
  echo "tools/list: expected 5 tools, got $count" >&2
  exit 1
fi
echo "$out" | sed -n '2p' | jq -e '.result.tools[] | select(.name=="curate")' >/dev/null
echo "$out" | sed -n '2p' | jq -e '.result.tools[] | select(.name=="decide")' >/dev/null
echo "$out" | sed -n '3p' | jq -e '.result.structuredContent.mcp_tool_count == 5' >/dev/null
echo "$out" | sed -n '3p' | jq -e '.result.structuredContent.onboarding != null' >/dev/null
rm -f "$DB"

# v1.6.0-fix (auditoria): db `.tk` + INDEX_SNAPSHOT=auto — o bug abria o MESMO
# caminho como FileStorage (formato append-log) e o recovery truncava o volume
# TKLV para ZERO no boot (perda total do DB). Prova: write → restart → read
# back no MESMO volume .tk.
DB_TK="${TMPDIR:-/tmp}/neural-sgdb-mcp-smoke-tk-$$.tk"
export NEURAL_SGDB_DB="$DB_TK"
export NEURAL_SGDB_INDEX_SNAPSHOT=auto
WRITE='{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"remember","arguments":{"text":"tickv sobrevive ao snapshot auto","key":"smoke_tk"}}}'
READ='{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"recall","arguments":{"query":"tickv sobrevive","k":3}}}'
printf '%s\n' "$INIT" "$WRITE" | "$BIN" >/dev/null 2>&1
out_tk=$(printf '%s\n' "$INIT" "$READ" | "$BIN" 2>/dev/null)
if ! echo "$out_tk" | sed -n '2p' | grep -q 'tickv sobrevive ao snapshot auto'; then
  echo "tk+auto: memoria nao sobreviveu ao restart (volume truncado? backend errado?)" >&2
  exit 1
fi
rm -f "$DB_TK"
unset NEURAL_SGDB_INDEX_SNAPSHOT

echo "MCP smoke OK ($count tools, structured health + tk/auto restart)"
