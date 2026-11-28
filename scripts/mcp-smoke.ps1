# Smoke test MCP (Windows) — 5 tools, structured health, onboarding.
$ErrorActionPreference = "Continue"
$Root = Split-Path -Parent $PSScriptRoot
& (Join-Path $Root "scripts\mcp-install.ps1") | Out-Null
$Db = Join-Path $env:TEMP "neural-sgdb-mcp-smoke-$PID.db"
$env:NEURAL_SGDB_DB = $Db
$Bin = Join-Path $Root ".nsgdb\bin\mcp_server.exe"
$init = '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"smoke","version":"0"}}}'
$list = '{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}'
$health = '{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"health","arguments":{}}}'
$raw = @($init, $list, $health) | & $Bin 2>&1
$lines = @($raw | Where-Object { $_ -is [string] -and $_.TrimStart().StartsWith("{") })
if ($lines.Count -lt 3) { throw "expected 3 JSON lines, got $($lines.Count): $raw" }
$listJson = $lines[1] | ConvertFrom-Json
$count = $listJson.result.tools.Count
if ($count -ne 5) { throw "tools/list: expected 5, got $count" }
if (-not ($listJson.result.tools.name -contains "curate")) { throw "missing curate" }
if (-not ($listJson.result.tools.name -contains "decide")) { throw "missing decide (ADR-0017)" }
$healthRes = ($lines[2] | ConvertFrom-Json).result
$structured = $healthRes.structuredContent
if (-not $structured.mcp_tool_count -or $structured.mcp_tool_count -ne 5) {
  throw "health missing mcp_tool_count=5"
}
if (-not $structured.onboarding) { throw "health missing onboarding" }
Remove-Item -Force $Db -ErrorAction SilentlyContinue

# v1.6.0-fix (auditoria): db .tk + INDEX_SNAPSHOT=auto — o bug abria o MESMO
# caminho como FileStorage e o recovery truncava o volume TKLV para ZERO no
# boot (perda total do DB). Prova: write → restart → read back no MESMO .tk.
$DbTk = Join-Path $env:TEMP "neural-sgdb-mcp-smoke-tk-$PID.tk"
$env:NEURAL_SGDB_DB = $DbTk
$env:NEURAL_SGDB_INDEX_SNAPSHOT = "auto"
$write = '{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"remember","arguments":{"text":"tickv sobrevive ao snapshot auto","key":"smoke_tk"}}}'
$read = '{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"recall","arguments":{"query":"tickv sobrevive","k":3}}}'
@($init, $write) | & $Bin > $null 2>&1
$rawTk = @($init, $read) | & $Bin 2>&1
$linesTk = @($rawTk | Where-Object { $_ -is [string] -and $_.TrimStart().StartsWith("{") })
if ($linesTk.Count -lt 2) { throw "tk+auto: esperava 2 linhas JSON, tive $($linesTk.Count): $rawTk" }
$recallTk = $linesTk[1] | ConvertFrom-Json
$txtTk = ($recallTk.result.content | ForEach-Object { $_.text }) -join " "
if ($txtTk -notmatch "tickv sobrevive ao snapshot auto") {
  throw "tk+auto: memoria nao sobreviveu ao restart (volume truncado? backend errado?)"
}
Remove-Item -Force $DbTk -ErrorAction SilentlyContinue
Remove-Item Env:NEURAL_SGDB_INDEX_SNAPSHOT -ErrorAction SilentlyContinue

Write-Host "MCP smoke OK ($count tools, structured health + tk/auto restart)"
