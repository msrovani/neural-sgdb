#!/usr/bin/env bash
# Rebuild + reinstala o mcp_server (lock do .exe no Windows, item 17/19).
#
# POR QUE EXISTE: no Windows o `.exe` em execucao fica LOCKED e o linker nao
# consegue sobrescrever `target/release/examples/mcp_server.exe` (build
# "Finished" com binario antigo). E existem varios pontos de instalacao do
# binario apontando para o mesmo `memory.db`; instalar um deles deixa o outro
# velho em silencio (o `.nsgdb/bin` ficou 30 dias desatualizado).
#
# Uso: bash scripts/rebuild-mcp.sh [destinos...]
#   default: $HOME/.local/share/opencode/mcp/neural-sgdb/mcp_server.exe e .nsgdb/bin/mcp_server.exe
set -uo pipefail
cd "$(dirname "$0")/.."

# 1) Para qualquer servidor vivo (libera o .exe e o memory.db).
if command -v taskkill >/dev/null 2>&1; then
  taskkill //IM mcp_server.exe //F >/dev/null 2>&1 || true
else
  pkill -f mcp_server >/dev/null 2>&1 || true
fi

# 2) Build.
cargo build --release --example mcp_server || exit 1
bin=target/release/examples/mcp_server.exe
[ -x "$bin" ] || bin=target/release/examples/mcp_server
[ -x "$bin" ] || { echo "rebuild-mcp: binario nao encontrado"; exit 1; }

# 3) Instala nos destinos (default: global + .nsgdb/bin).
if [ "$#" -eq 0 ]; then
  set -- "$HOME/.local/share/opencode/mcp/neural-sgdb/mcp_server.exe" ".nsgdb/bin/mcp_server.exe"
fi
for dest in "$@"; do
  mkdir -p "$(dirname "$dest")"
  cp -f "$bin" "$dest" || { echo "rebuild-mcp: falha copiando para $dest"; exit 1; }
  echo "instalado: $dest"
done

# 4) Prova a versao instalada SEM handshake (--version sai antes de abrir DB).
for dest in "$@"; do
  "$dest" --version 2>/dev/null | sed "s|^|  $(basename "$(dirname "$dest")")/|" || true
done
