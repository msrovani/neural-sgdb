<#
.SYNOPSIS
  Configura um embedder de host REAL (HTTP) para o MCP neural-sgdb.

.DESCRIPTION
  O core nunca gera embeddings (ADR-0008): o MCP fala o contrato HTTP/1.1

      POST /embed {"text": "..."}  ->  {"embedding": [...]}

  quando `NEURAL_SGDB_EMBEDDER=http` + `NEURAL_SGDB_EMBEDDER_URL=http://host:port`.

  Modos:
    - `ollama` (default): modelo local do Ollama (default `qwen3-embedding:0.6b`,
      1024 dims) atras do bridge stdlib `scripts/ollama_embed_server.py`
      (traduz `POST /embed` -> Ollama `POST /api/embed`), em
      `http://127.0.0.1:8792`.
    - `http`: endpoint HTTP ja existente (`-EmbedderUrl`).

  Fluxo (idempotente):
    1. Diagnostica Ollama/modelo e o endpoint (ou sobe o bridge com
       -StartBridge / -InstallStartup).
    2. Probe real `POST /embed` (exige 1..4096 floats finitos).
    3. Configura `NEURAL_SGDB_EMBEDDER=http`, `NEURAL_SGDB_EMBEDDER_URL` e
       `NEURAL_SGDB_EMBEDDER_MODEL_ID` no launcher (`scripts/mcp-server.ps1`)
       e nas configs do IDE (`.opencode/opencode.json`, `.cursor/mcp.json`).
       O `model_id` da era (MDM1 v7) evita `mixed_models` no `era_report`.
    4. Smoke final do endpoint configurado.

  Se algo estiver bloqueado (offline, Ollama fora, modelo ausente sem -Pull,
  endpoint invalido), REPORTa e sai != 0 - nunca quebra em silencio.

.PARAMETER Mode
  `ollama` (default) ou `http`.

.PARAMETER EmbedderUrl
  URL base do endpoint. Default no modo ollama: `http://127.0.0.1:8792`.

.PARAMETER OllamaUrl
  Base do Ollama. Default: `$env:OLLAMA_HOST` ou `http://127.0.0.1:11434`.

.PARAMETER OllamaModel
  Modelo de embedding do Ollama. Default: `qwen3-embedding:0.6b`.

.PARAMETER ModelId
  `model_id` da era gravado no `remember`/`era_report`. Default no modo ollama:
  `<modelo>-<dim>` (ex.: `qwen3-embedding-0.6b-1024`); no modo http vazio =
  nao declara (o caller ainda pode passar `model_id=`).

.PARAMETER Pull
  Baixa o modelo do Ollama com `ollama pull` se faltar.

.PARAMETER StartBridge
  Sobe o bridge `scripts/ollama_embed_server.py` em background se o endpoint
  nao estiver respondendo (modo ollama, endpoint loopback).

.PARAMETER InstallStartup
  Cria um atalho na pasta Startup do usuario para subir o bridge no logon
  (modo ollama; tambem sobe agora se o endpoint ainda nao responder).

.PARAMETER Python
  Interpretador Python opcional (default: pythonw/python do PATH).

.PARAMETER TimeoutSec
  Timeout do probe `POST /embed` (primeira chamada pode carregar o modelo).

.PARAMETER Yes / No / CheckOnly
  Pula a pergunta interativa (sim / nao) ou so diagnostica sem alterar nada.
#>
param(
  [ValidateSet("ollama", "http")]
  [string]$Mode = "ollama",
  [string]$EmbedderUrl = "",
  [string]$OllamaUrl = "",
  [string]$OllamaModel = "qwen3-embedding:0.6b",
  [string]$ModelId = "",
  [switch]$Pull,
  [switch]$StartBridge,
  [switch]$InstallStartup,
  [string]$Python = "",
  [int]$TimeoutSec = 180,
  [switch]$Yes,
  [switch]$No,
  [switch]$CheckOnly
)

$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent $PSScriptRoot
$Bridge = Join-Path $Root "scripts\ollama_embed_server.py"
$Launcher = Join-Path $Root "scripts\mcp-server.ps1"
$OpencodeCfg = Join-Path $Root ".opencode\opencode.json"
$CursorCfg = Join-Path $Root ".cursor\mcp.json"
$Utf8NoBom = New-Object System.Text.UTF8Encoding($false)

function Write-Step([string]$m) { Write-Host "[install-embedding] $m" -ForegroundColor Cyan }
function Write-Warn([string]$m) { Write-Host "[install-embedding] AVISO: $m" -ForegroundColor Yellow }
function Write-Err([string]$m) { [Console]::Error.WriteLine("[install-embedding] ERRO: $m") }

function Normalize-BaseUrl([string]$u, [string]$Default) {
  $v = if ($u) { $u.Trim() } else { "" }
  if (-not $v) { $v = $Default }
  if (-not $v) { return "" }
  $v = $v.TrimEnd("/")
  if ($v -notmatch "^https?://") { $v = "http://$v" }
  return $v
}

function Get-UrlHost([string]$u) {
  try { return ([Uri]$u).Host.ToLowerInvariant() } catch { return "" }
}

function Test-LoopbackUrl([string]$u) {
  $h = Get-UrlHost $u
  return ($h -eq "127.0.0.1" -or $h -eq "localhost" -or $h -eq "::1")
}

function Get-UrlPort([string]$u) {
  try { return ([Uri]$u).Port } catch { return 0 }
}

function Get-OllamaStatus([string]$BaseUrl) {
  $st = [pscustomobject]@{ Reachable = $false; Models = @(); Error = "" }
  try {
    $r = Invoke-RestMethod -Uri ($BaseUrl + "/api/tags") -Method Get -TimeoutSec 8
    $st.Reachable = $true
    $st.Models = @($r.models | ForEach-Object { $_.name })
  } catch {
    $st.Error = $_.Exception.Message
  }
  return $st
}

function Test-ModelPresent([string]$Model, [string[]]$Names) {
  foreach ($n in $Names) {
    if ($n -eq $Model) { return $true }
    if ($Model -notmatch ":" -and $n.Split(":")[0] -eq $Model) { return $true }
  }
  return $false
}

function Find-OllamaExe {
  $c = Get-Command ollama -ErrorAction SilentlyContinue
  if ($c) { return $c.Source }
  $cand = Join-Path $env:LOCALAPPDATA "Programs\Ollama\ollama.exe"
  if (Test-Path $cand) { return $cand }
  return $null
}

function Find-PythonExe([string]$Requested, [bool]$Windowless) {
  if ($Requested) {
    if (Test-Path $Requested) { return (Resolve-Path $Requested).Path }
    return $null
  }
  $names = if ($Windowless) { @("pythonw", "python", "pyw", "py") } else { @("python", "pythonw", "py") }
  foreach ($n in $names) {
    $c = Get-Command $n -ErrorAction SilentlyContinue
    if ($c -and $c.Source) {
      if ($n -eq "python" -and $Windowless) {
        $sibling = Join-Path (Split-Path -Parent $c.Source) "pythonw.exe"
        if (Test-Path $sibling) { return $sibling }
      }
      return $c.Source
    }
  }
  return $null
}

# Resposta de erro HTTP -> corpo/erro legivel (PS 5.1: stream em Exception.Response).
function Read-ErrorBody($ErrRecord) {
  $msg = ""
  try {
    $resp = $ErrRecord.Exception.Response
    if ($resp) {
      $sr = New-Object System.IO.StreamReader($resp.GetResponseStream())
      $txt = $sr.ReadToEnd()
      if ($txt) {
        $msg = $txt
        try {
          $j = $txt | ConvertFrom-Json
          if ($j.error) { $msg = [string]$j.error }
        } catch {}
      }
    }
  } catch {}
  if (-not $msg) { $msg = $ErrRecord.Exception.Message }
  return $msg
}

function Get-BridgeHealth([string]$BaseUrl) {
  try {
    $r = Invoke-RestMethod -Uri ($BaseUrl + "/health") -Method Get -TimeoutSec 4
    return [pscustomobject]@{ Up = $true; Ok = ($r.ok -eq $true); Error = "" }
  } catch {
    if ($_.Exception.Response) {
      return [pscustomobject]@{ Up = $true; Ok = $false; Error = (Read-ErrorBody $_) }
    }
    return [pscustomobject]@{ Up = $false; Ok = $false; Error = $_.Exception.Message }
  }
}

function Invoke-EmbedProbe([string]$BaseUrl, [int]$Timeout) {
  $body = '{"text":"neural-sgdb embed probe"}'
  $r = Invoke-RestMethod -Uri ($BaseUrl + "/embed") -Method Post -ContentType "application/json" -Body $body -TimeoutSec $Timeout
  if ($null -eq $r.embedding) { throw "resposta sem campo embedding" }
  $vals = @($r.embedding)
  if ($vals.Count -lt 1) { throw "embedding vazio" }
  if ($vals.Count -gt 4096) { throw "dimensionalidade $($vals.Count) > MAX_EMBEDDING_DIM (4096)" }
  foreach ($x in $vals) {
    $d = [double]$x
    if ([double]::IsNaN($d) -or [double]::IsInfinity($d)) { throw "embedding com valor nao-finito" }
  }
  return $vals.Count
}

function Start-Bridge([string]$OllamaBase, [string]$Model, [string]$BaseUrl) {
  $py = Find-PythonExe $Python $false
  if (-not $py) { return [pscustomobject]@{ Ok = $false; Error = "python nao encontrado no PATH; passe -Python <caminho>" } }
  if (-not (Test-Path $Bridge)) { return [pscustomobject]@{ Ok = $false; Error = "bridge ausente: $Bridge" } }
  $port = Get-UrlPort $BaseUrl
  if ($port -le 0) { return [pscustomobject]@{ Ok = $false; Error = "URL sem porta: $BaseUrl" } }
  $argList = @(('"{0}"' -f $Bridge), "--port", "$port", "--model", $Model, "--ollama-url", $OllamaBase)
  $p = Start-Process -FilePath $py -ArgumentList $argList -WorkingDirectory $Root -WindowStyle Hidden -PassThru
  Write-Step "bridge iniciado em background (pid $($p.Id)): http://127.0.0.1:$port -> $OllamaBase (model=$Model)"
  for ($i = 0; $i -lt 60; $i++) {
    Start-Sleep -Milliseconds 250
    $h = Get-BridgeHealth $BaseUrl
    if ($h.Up) {
      if ($h.Ok) { return [pscustomobject]@{ Ok = $true; Error = "" } }
      return [pscustomobject]@{ Ok = $false; Error = "bridge no ar mas /health falhou: $($h.Error)" }
    }
    if ($p.HasExited) {
      return [pscustomobject]@{ Ok = $false; Error = "bridge encerrou no boot (exit $($p.ExitCode)); porta $port em uso?" }
    }
  }
  return [pscustomobject]@{ Ok = $false; Error = "bridge nao ficou pronto em 15s" }
}

function Install-StartupShortcut([string]$OllamaBase, [string]$Model, [string]$BaseUrl) {
  $py = Find-PythonExe $Python $true
  if (-not $py) { return "pythonw/python nao encontrado; passe -Python <caminho>" }
  $port = Get-UrlPort $BaseUrl
  $startup = [Environment]::GetFolderPath("Startup")
  if (-not $startup -or -not (Test-Path $startup)) { return "pasta Startup do usuario nao encontrada" }
  $lnk = Join-Path $startup "neural-sgdb-ollama-embed.lnk"
  $ws = New-Object -ComObject WScript.Shell
  $sc = $ws.CreateShortcut($lnk)
  $sc.TargetPath = $py
  $sc.Arguments = ('"{0}" --port {1} --model "{2}" --ollama-url "{3}"' -f $Bridge, $port, $Model, $OllamaBase)
  $sc.WorkingDirectory = $Root
  $sc.WindowStyle = 7
  $sc.Description = "neural-sgdb ollama embedding bridge"
  $sc.Save()
  return "ok:$lnk"
}

function Set-EnvField($Map, [string]$Name, [string]$Value) {
  if ($Value) { $Map | Add-Member -Force -NotePropertyName $Name -NotePropertyValue $Value }
  else { $Map.PSObject.Properties.Remove($Name) }
}

function Update-Launcher([string]$Url, [string]$Model) {
  if (-not (Test-Path $Launcher)) { return "launcher ausente" }
  $text = [System.IO.File]::ReadAllText($Launcher, [System.Text.Encoding]::UTF8)
  $lines = @($text -split "\r?\n")
  while ($lines.Count -gt 0 -and $lines[$lines.Count - 1] -eq "") { $lines = @($lines[0..($lines.Count - 2)]) }
  $kept = @($lines | Where-Object { $_ -notmatch '^\s*if \(-not \$env:NEURAL_SGDB_EMBEDDER(_URL|_MODEL_ID)?\)' })
  $block = @(
    'if (-not $env:NEURAL_SGDB_EMBEDDER) { $env:NEURAL_SGDB_EMBEDDER = "http" }',
    ('if (-not $env:NEURAL_SGDB_EMBEDDER_URL) {{ $env:NEURAL_SGDB_EMBEDDER_URL = "{0}" }}' -f $Url)
  )
  if ($Model) {
    $block += ('if (-not $env:NEURAL_SGDB_EMBEDDER_MODEL_ID) {{ $env:NEURAL_SGDB_EMBEDDER_MODEL_ID = "{0}" }}' -f $Model)
  }
  $idx = -1
  for ($i = 0; $i -lt $kept.Count; $i++) {
    if ($kept[$i] -match '^\s*& \$Exe\s*$') { $idx = $i; break }
  }
  if ($idx -lt 0) { return "launcher sem '& `$Exe'" }
  $out = @()
  if ($idx -gt 0) { $out += $kept[0..($idx - 1)] }
  $out += $block
  $out += $kept[$idx..($kept.Count - 1)]
  [System.IO.File]::WriteAllText($Launcher, (($out -join "`r`n") + "`r`n"), $Utf8NoBom)
  return "ok"
}

function Update-JsonConfig([string]$Path, [string]$Url, [string]$Model) {
  if (-not (Test-Path $Path)) { return "ausente" }
  $raw = [System.IO.File]::ReadAllText($Path, [System.Text.Encoding]::UTF8)
  $json = $raw | ConvertFrom-Json
  $map = $null
  if ($json.PSObject.Properties["mcp"] -and $json.mcp.PSObject.Properties["neural-sgdb"]) {
    if ($null -ne $json.mcp."neural-sgdb".environment) { $map = $json.mcp."neural-sgdb".environment }
  } elseif ($json.PSObject.Properties["mcpServers"] -and $json.mcpServers.PSObject.Properties["neural-sgdb"]) {
    if ($null -ne $json.mcpServers."neural-sgdb".env) { $map = $json.mcpServers."neural-sgdb".env }
  }
  if ($null -eq $map) { return "sem bloco neural-sgdb" }
  Set-EnvField $map "NEURAL_SGDB_EMBEDDER" "http"
  Set-EnvField $map "NEURAL_SGDB_EMBEDDER_URL" $Url
  Set-EnvField $map "NEURAL_SGDB_EMBEDDER_MODEL_ID" $Model
  $txt = $json | ConvertTo-Json -Depth 12
  [System.IO.File]::WriteAllText($Path, $txt, $Utf8NoBom)
  return "ok"
}

# --- defaults / pergunta ------------------------------------------------
if (-not $EmbedderUrl -and $Mode -eq "ollama") { $EmbedderUrl = "http://127.0.0.1:8792" }
$EmbedderUrl = Normalize-BaseUrl $EmbedderUrl ""
$ollamaDefault = if ($env:OLLAMA_HOST) { $env:OLLAMA_HOST } else { "http://127.0.0.1:11434" }
$OllamaUrl = Normalize-BaseUrl $OllamaUrl $ollamaDefault

if (-not $Yes -and -not $No -and -not $CheckOnly) {
  $ans = Read-Host "Configurar embedder HTTP real (modo $Mode, $EmbedderUrl) para o MCP neural-sgdb? [s/N]"
  if ($ans -notmatch "^(s|sim|y|yes)$") { $No = $true }
}
if ($No) {
  Write-Step "nada foi alterado. Default lexical (ADR-0008) permanece."
  exit 0
}
if (-not $EmbedderUrl) {
  Write-Err "modo http exige -EmbedderUrl http://host:port (ex.: http://127.0.0.1:8791). Nada foi alterado."
  exit 2
}

Write-Step "modo=$Mode endpoint=$EmbedderUrl timeout=${TimeoutSec}s"

# --- diagnostico Ollama (modo ollama) -----------------------------------
if ($Mode -eq "ollama") {
  Write-Step "diagnostico Ollama em $OllamaUrl (modelo $OllamaModel)..."
  $ost = Get-OllamaStatus $OllamaUrl
  if (-not $ost.Reachable) {
    Write-Err "Ollama inacessivel em ${OllamaUrl}: $($ost.Error). Suba o Ollama e rode de novo (ou use -Mode http). Nada foi alterado."
    exit 5
  }
  $hasModel = Test-ModelPresent $OllamaModel $ost.Models
  Write-Step "  Ollama ok; modelos: $($ost.Models -join ', ')"
  Write-Step "  modelo $OllamaModel presente: $hasModel"
  if (-not $hasModel) {
    if ($Pull -and -not $CheckOnly) {
      $ollamaExe = Find-OllamaExe
      if (-not $ollamaExe) {
        Write-Err "ollama.exe nao encontrado para -Pull; rode 'ollama pull $OllamaModel' manualmente. Nada foi alterado."
        exit 5
      }
      Write-Step "baixando modelo: ollama pull $OllamaModel ..."
      & $ollamaExe pull $OllamaModel
      if ($LASTEXITCODE -ne 0) { Write-Err "ollama pull falhou (exit $LASTEXITCODE). Nada foi alterado."; exit 5 }
      $ost = Get-OllamaStatus $OllamaUrl
      if (-not (Test-ModelPresent $OllamaModel $ost.Models)) {
        Write-Err "modelo $OllamaModel continua ausente depois do pull. Nada foi alterado."
        exit 5
      }
    } else {
      Write-Err "modelo $OllamaModel ausente no Ollama. Rode 'ollama pull $OllamaModel' (ou de novo com -Pull). Nada foi alterado."
      exit 5
    }
  }
}

# --- endpoint: probe / sobe bridge --------------------------------------
$dim = 0
try {
  $dim = Invoke-EmbedProbe $EmbedderUrl $TimeoutSec
} catch {
  $probeErr = Read-ErrorBody $_
  if ($Mode -eq "ollama" -and -not $CheckOnly -and ($StartBridge -or $InstallStartup)) {
    if (-not (Test-LoopbackUrl $EmbedderUrl)) {
      Write-Err "so da para subir o bridge local em URL loopback (recebido $EmbedderUrl). Nada foi alterado."
      exit 4
    }
    Write-Step "endpoint ainda nao responde ($probeErr); subindo bridge..."
    $b = Start-Bridge $OllamaUrl $OllamaModel $EmbedderUrl
    if (-not $b.Ok) { Write-Err "bridge falhou: $($b.Error). Nada foi alterado."; exit 4 }
    try {
      $dim = Invoke-EmbedProbe $EmbedderUrl $TimeoutSec
    } catch {
      Write-Err "endpoint $EmbedderUrl nao passou no probe POST /embed: $(Read-ErrorBody $_). Nada foi alterado."
      exit 4
    }
  } else {
    if ($CheckOnly) {
      Write-Err "endpoint $EmbedderUrl nao respondeu ao probe POST /embed: $probeErr"
      if ($Mode -eq "ollama" -and (Test-LoopbackUrl $EmbedderUrl)) {
        Write-Err "suba o bridge: python scripts/ollama_embed_server.py --port $(Get-UrlPort $EmbedderUrl) --model $OllamaModel"
      }
      exit 4
    }
    Write-Err "endpoint $EmbedderUrl nao passou no probe POST /embed: $probeErr. Nada foi alterado."
    exit 4
  }
}
Write-Step "probe POST /embed ok: dim=$dim"

if (-not $ModelId -and $Mode -eq "ollama") {
  $slug = (($OllamaModel -replace "[:/]", "-") -replace "[^A-Za-z0-9._-]", "-")
  $ModelId = "$slug-$dim"
}
$shownModel = if ($ModelId) { $ModelId } else { "<nenhum>" }

if ($CheckOnly) {
  Write-Step "CheckOnly: endpoint pronto (dim=$dim, model_id=$shownModel); nada foi alterado."
  exit 0
}

# --- configura o host ---------------------------------------------------
$step = Update-Launcher $EmbedderUrl $ModelId
if ($step -ne "ok") {
  Write-Err "falha ao atualizar launcher ${Launcher}: $step"
  exit 6
}
Write-Step "launcher scripts/mcp-server.ps1: NEURAL_SGDB_EMBEDDER=http URL=$EmbedderUrl MODEL_ID=$shownModel"
foreach ($cfg in @($OpencodeCfg, $CursorCfg)) {
  $st = Update-JsonConfig $cfg $EmbedderUrl $ModelId
  if ($st -eq "ok") {
    Write-Step ("{0}: NEURAL_SGDB_EMBEDDER=http URL={1} MODEL_ID={2}" -f $cfg, $EmbedderUrl, $shownModel)
  } elseif ($st -eq "ausente") {
    Write-Step ("{0}: ausente (pulado)" -f $cfg)
  } else {
    Write-Warn ("{0}: {1} (pulado)" -f $cfg, $st)
  }
}

if ($InstallStartup) {
  if ($Mode -ne "ollama") {
    Write-Err "-InstallStartup so vale no modo ollama (nada a subir no boot para um endpoint http externo)"
    exit 6
  }
  $s = Install-StartupShortcut $OllamaUrl $OllamaModel $EmbedderUrl
  if ($s -like "ok:*") {
    Write-Step ("startup (logon): {0}" -f $s.Substring(3))
  } else {
    Write-Err "nao criei o atalho de startup: $s"
    exit 6
  }
}

Write-Step "Pronto. O MCP passa a usar semantica real: embedder=http ($EmbedderUrl, dim=$dim, model_id=$shownModel)."
Write-Step "O DB precisa ser da MESMA era (dim/model_id): se o DB atual for de outra era, o MCP recusa com Invalid -"
Write-Step "  faca backup e mova o DB para recriar a era com este embedder."
Write-Step "Reinicie o cliente MCP (Cursor/OpenCode) e confira: health.semantic_ready=true + health(view=era)."
exit 0
