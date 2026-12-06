#!/usr/bin/env bash
# Gate total — uma passada, uma matriz.
#
# POR QUE ISTO EXISTE: fechar release era um ritual de oito comandos colados em
# prosa (AGENTS.md, docs/implementation-status.md, README), onde os numeros
# derivam em silencio. E gate que nao roda nao falha: foi o `--shuffle` do CI na
# v1.4.5 (verde sem executar nada) e os 220/0 do hot test contra um binario 1.5.0
# obsoleto (v1.5.6). Aqui a medicao vira ARQUIVO — docs/generated/gate-matrix.json
# — e o proprio hot test compara a matriz (crate, contrato e nenhum gate vazio),
# entao bump sem regerar a matriz falha em vez de passar.
#
# Uso:
#   bash scripts/gate-all.sh          # mede tudo e grava a matriz (gen)
#   bash scripts/gate-all.sh check    # mede tudo e falha se a matriz divergir
#
# Sai 0 sse TODOS os gates passarem E (no modo check) a matriz gravada bater
# byte a byte com a medicao atual.
set -uo pipefail
cd "$(dirname "$0")/.."

MODE="${1:-gen}"
OUT=docs/generated/gate-matrix.json
LOGS="${TMPDIR:-/tmp}/nsgdb-gate"
mkdir -p "$LOGS" docs/generated

CRATE="$(grep -m1 '^version' Cargo.toml | sed -E 's/.*"([^"]+)".*/\1/')"
CONTRACT="$(sed -n 's/^const MCP_CONTRACT_VERSION: &str = "\([^"]*\)".*/\1/p' examples/mcp_server.rs | head -1)"
if [ -z "$CRATE" ] || [ -z "$CONTRACT" ]; then
  echo "gate-all: nao consegui ler a versao do crate ou do contrato"
  exit 1
fi

FAIL=0
LIB_T=0;  LIB_F=0
P2P_T=0;  P2P_F=0
NOSTD_T=0; NOSTD_F=0
MA_T=0;   MA_F=0
ADV_T=0;  ADV_F=0
REL_T=0;  REL_F=0
SF_T=0;   SF_F=0
HOT_T=0;  HOT_F=0
BARE=failed; HOSTW=failed; CLIPPY=failed; SURFACE=failed; DOCSV=failed
CIY=failed; NUMS=failed

# Python do CI (ubuntu) e o do Windows nem sempre tem o mesmo nome.
PY=python3
if ! "$PY" --version >/dev/null 2>&1; then PY=python; fi

ok()  { printf '  %-18s %s\n' "$1" "$2"; }
bad() { printf '  %-18s FALHOU (log %s)\n' "$1" "$2"; tail -6 "$2" | sed 's/^/      /'; FAIL=1; }

# Suite de teste no formato do libtest: "test result: ok. N passed; M failed".
run_suite() { # nome logfile comando...
  local name="$1" log="$2"; shift 2
  if "$@" >"$log" 2>&1; then
    G_T="$(sed -n 's/^test result: ok\. \([0-9][0-9]*\) passed.*/\1/p' "$log" | tail -1)"
    G_F="$(sed -n 's/^test result: .* \([0-9][0-9]*\) failed.*/\1/p' "$log" | tail -1)"
    G_T="${G_T:-0}"; G_F="${G_F:-0}"
    ok "$name" "$G_T passed, $G_F failed"
    if [ "$G_T" -eq 0 ]; then
      printf '      GATE VAZIO: nenhuma assercao executada\n'
      FAIL=1
    fi
  else
    G_T=0; G_F=-1
    bad "$name" "$log"
  fi
}

# Hot test: o client NAO fala libtest — imprime "asserções: N total, M falhas".
# Um parser generico aqui leria 0 e a guarda de GATE VAZIO mataria o gate (ou
# pior: passaria com "0 assercoes" no arquivo, que foi o bug desta primeira
# versao — matriz vazia comparada com matriz vazia da "OK").
run_hot() { # logfile
  local log="$1"
  if cargo run --example mcp_client >"$log" 2>&1; then
    HOT_T="$(sed -n 's/^.*: \([0-9][0-9]*\) total, \([0-9][0-9]*\) falhas.*/\1/p' "$log" | tail -1)"
    HOT_F="$(sed -n 's/^.*: [0-9][0-9]* total, \([0-9][0-9]*\) falhas.*/\1/p' "$log" | tail -1)"
    HOT_T="${HOT_T:-0}"; HOT_F="${HOT_F:-0}"
    ok "hot_test" "$HOT_T asserções, $HOT_F falhas"
    if [ "$HOT_T" -eq 0 ]; then
      printf '      GATE VAZIO: nao achei o resumo do hot test no log\n'
      FAIL=1
    fi
  else
    HOT_T=0; HOT_F=-1
    bad "hot_test" "$log"
  fi
}

# `gen` REGENERA: a matriz no repo pode estar stale (bump de versao, contagem
# nova) e o hot test compara com ela — deixar o arquivo velho no lugar faria o
# proprio `gen` falhar por drift, que e justamente o que ele veio consertar.
# A anterior vai para o temp (nao para o repo) e so serve de diff no log.
if [ "$MODE" != "check" ] && [ -f "$OUT" ]; then
  mv "$OUT" "$LOGS/gate-matrix.previous.json"
fi

echo "gate-all: crate=$CRATE contrato=$CONTRACT modo=$MODE"
echo "gate-all: build do mcp_server (o hot test recusa binario mais antigo que o fonte)"
if cargo build --example mcp_server >"$LOGS/build-server.log" 2>&1; then
  ok "build mcp_server" "clean"
else
  bad "build mcp_server" "$LOGS/build-server.log"
  echo "gate-all: ABORTADO — sem servidor fresco o hot test seria um gate falso"
  exit 1
fi

run_suite lib         "$LOGS/lib.log"         cargo test --lib
LIB_T=$G_T;   LIB_F=$G_F
run_suite p2p         "$LOGS/p2p.log"         cargo test --features p2p --lib
P2P_T=$G_T;   P2P_F=$G_F
run_suite no_std      "$LOGS/no_std.log"      cargo test --no-default-features --lib
NOSTD_T=$G_T; NOSTD_F=$G_F
run_suite multi_agent "$LOGS/multi_agent.log" cargo test --test multi_agent
MA_T=$G_T;    MA_F=$G_F
# Campanha adversarial (1.7.5): so' rodava de carona em `cargo test --features p2p`;
# sem chave propria na matriz o drift de contagem (teste sumindo/ignorado) era
# invisivel. `file-storage` esta' no default, entao conta 12 aqui.
# 2026-12-04: a varredura de truncamento domina o tempo do gate; aqui ela roda
# AMOSTRADA (stride 4) e o release-gate.sh roda exaustiva (default 1).
ADV_TRUNCATE_STRIDE="${ADV_TRUNCATE_STRIDE:-4}" \
  run_suite adversarial "$LOGS/adversarial.log" cargo test --test adversarial
ADV_T=$G_T;   ADV_F=$G_F
# AUDIT-1.8.3 A-15: (a) nada rodava em `--release` (onde LTO/codegen-units=1/
# overflow-checks mudam comportamento — A-02 só existia lá); (c) o fuzz de wire
# não cobria o parser do append-log/TKLV. Dois checks novos na matriz.
run_suite release      "$LOGS/release.log"      cargo test --release --lib
REL_T=$G_T;   REL_F=$G_F
run_suite storage_fuzz "$LOGS/storage_fuzz.log" cargo test --test storage_fuzz
SF_T=$G_T;    SF_F=$G_F
run_hot "$LOGS/hot_test.log"

if cargo check --no-default-features --target x86_64-unknown-none >"$LOGS/bare_metal.log" 2>&1; then
  BARE=clean;  ok bare_metal clean
else
  bad bare_metal "$LOGS/bare_metal.log"
fi
# AUDIT-1.8.3 A-15 (2026-12-05): o check do `nsgdb-wasm --features wasm` em
# `wasm32-unknown-unknown` era a lacuna da matriz (so existia no release-gate).
# E' a razao da crate existir e custa ~10s com as deps do Cargo.lock. Alvo
# ausente FALHA (nao skip): `rustup target add wasm32-unknown-unknown`.
# O `--features candle` do `nsgdb-embed` NAO entra: a feature foi REMOVIDA
# (A-20) por ser placebo - `try_candle_embed` devolvia `Err` sempre.
if cargo check --manifest-path crates/nsgdb-wasm/Cargo.toml --features wasm \
    --target wasm32-unknown-unknown >"$LOGS/host_wasm32.log" 2>&1; then
  HOSTW=clean; ok host_wasm32 clean
else
  bad host_wasm32 "$LOGS/host_wasm32.log"
fi
# MESMA invocacao do CI (`--all-targets --all-features`), nao um subconjunto: a
# versao anterior olhava so os dois exemplos do MCP e o `utility_bench` (novo na
# 1.5.6) entrou na main com 4 lints sob `-D warnings` — o gate local dizia
# "clippy clean" e o CI ficou vermelho em 7d5217e. Gate que mede menos que o CI
# nao e um gate mais rapido, e um gate falso.
if cargo clippy --all-targets --all-features -- -D warnings >"$LOGS/clippy.log" 2>&1; then
  CLIPPY=clean; ok clippy clean
else
  bad clippy "$LOGS/clippy.log"
fi
if bash scripts/gen-mcp-surface.sh check >"$LOGS/surface.log" 2>&1; then
  SURFACE=clean; ok gen_mcp_surface clean
else
  bad gen_mcp_surface "$LOGS/surface.log"
fi
if bash scripts/docs-version-gate.sh >"$LOGS/docs.log" 2>&1; then
  DOCSV=clean; ok docs_version_gate clean
else
  bad docs_version_gate "$LOGS/docs.log"
fi
# 2026-12-04: ci.yml com YAML invalido = runs com ZERO jobs (sem log).
if bash scripts/ci-yml-gate.sh >"$LOGS/ci_yml.log" 2>&1; then
  CIY=clean; ok ci_yml clean
else
  bad ci_yml "$LOGS/ci_yml.log"
fi
# Licao audit174/ghost-numbers: numero vivo em prosa diverge da matriz.
# Compara contra a MEDIÇÃO corrente (não contra a matriz do repo: no modo
# `gen` ela ainda é a anterior e o gate daria "clean" um release atrás).
LIVE_CAND="$LOGS/live-numbers-candidate.json"
cat >"$LIVE_CAND" <<EOF
{"checks":{"lib":{"total":$LIB_T},"p2p":{"total":$P2P_T},"no_std":{"total":$NOSTD_T},"hot_test":{"total":$HOT_T}}}
EOF
if "$PY" scripts/live-numbers-gate.py "$LIVE_CAND" >"$LOGS/live_numbers.log" 2>&1; then
  NUMS=clean; ok live_numbers clean
else
  bad live_numbers "$LOGS/live_numbers.log"
fi

TMP_MATRIX="$LOGS/gate-matrix.json"
cat >"$TMP_MATRIX" <<EOF
{
  "generated_by": "scripts/gate-all.sh",
  "crate": "$CRATE",
  "mcp_contract": "$CONTRACT",
  "checks": {
    "lib": { "command": "cargo test --lib", "total": $LIB_T, "failed": $LIB_F },
    "p2p": { "command": "cargo test --features p2p --lib", "total": $P2P_T, "failed": $P2P_F },
    "no_std": { "command": "cargo test --no-default-features --lib", "total": $NOSTD_T, "failed": $NOSTD_F },
    "multi_agent": { "command": "cargo test --test multi_agent", "total": $MA_T, "failed": $MA_F },
    "adversarial": { "command": "cargo test --test adversarial", "total": $ADV_T, "failed": $ADV_F },
    "release": { "command": "cargo test --release --lib", "total": $REL_T, "failed": $REL_F },
    "storage_fuzz": { "command": "cargo test --test storage_fuzz", "total": $SF_T, "failed": $SF_F },
    "hot_test": { "command": "cargo run --example mcp_client", "total": $HOT_T, "failed": $HOT_F },
    "bare_metal": { "command": "cargo check --no-default-features --target x86_64-unknown-none", "result": "$BARE" },
    "host_wasm32": { "command": "cargo check --manifest-path crates/nsgdb-wasm/Cargo.toml --features wasm --target wasm32-unknown-unknown", "result": "$HOSTW" },
    "clippy": { "command": "cargo clippy --all-targets --all-features -- -D warnings", "result": "$CLIPPY" },
    "gen_mcp_surface": { "command": "bash scripts/gen-mcp-surface.sh check", "result": "$SURFACE" },
    "docs_version_gate": { "command": "bash scripts/docs-version-gate.sh", "result": "$DOCSV" },
    "ci_yml": { "command": "bash scripts/ci-yml-gate.sh", "result": "$CIY" },
    "live_numbers": { "command": "python scripts/live-numbers-gate.py", "result": "$NUMS" }
  }
}
EOF

# A matriz tem de ser um documento COMPLETO: quinze gates, nada de arquivo
# vazio (o bug do "check OK" comparando dois vazios). Se faltar chave, o gate
# falhou. AUDIT-1.8.3 A-15: 12 -> 14 (release + storage_fuzz) -> 15 (host_wasm32).
# O terceiro check do A-15 (candle) foi RESOLVIDO removendo a feature: A-20.
if ! grep -q '"checks"' "$TMP_MATRIX" || [ "$(grep -c '"command"' "$TMP_MATRIX")" -ne 15 ]; then
  echo "gate-all: matriz incompleta em $TMP_MATRIX — abortando"
  exit 1
fi

if [ "$FAIL" -ne 0 ]; then
  echo "gate-all: FALHOU — matriz NAO atualizada (candidata em $TMP_MATRIX)"
  exit 1
fi

if [ "$MODE" = "check" ]; then
  if [ ! -s "$OUT" ]; then
    echo "gate-all: $OUT ausente ou vazio — rode 'bash scripts/gate-all.sh' e commite a matriz"
    exit 1
  fi
  if ! diff -u --strip-trailing-cr "$OUT" "$TMP_MATRIX" >"$LOGS/matrix.diff" 2>&1; then
    echo "gate-all: STALE — a matriz gravada divergiu da medicao atual"
    sed 's/^/      /' "$LOGS/matrix.diff" | head -30
    echo "      rode: bash scripts/gate-all.sh  (e commite $OUT)"
    exit 1
  fi
  echo "gate-all: OK (todos os gates verdes e matriz em dia: $OUT)"
  exit 0
fi

cp "$TMP_MATRIX" "$OUT"
echo "gate-all: OK (todos os gates verdes; matriz gravada em $OUT)"
