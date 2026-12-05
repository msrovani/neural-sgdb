#!/usr/bin/env bash
# Docs version gate (P1.1).
#
# Implements the v1.1.23 lesson mechanically: "um bump que nao passa o grep do
# estado antigo deixa a divergencia entrar em silencio". Fails when the version
# BEFORE the current one (previous release) still appears in the LIVE docs —
# README, api contract, architecture, status, codemaps — where it means drift,
# not history. CHANGELOG / hot_test / release notes / ADRs are history and are
# allowed to mention old versions.
#
# Usage: bash scripts/docs-version-gate.sh
set -uo pipefail

cur=$(grep -m1 '^version' Cargo.toml | sed -E 's/.*"([^"]+)".*/\1/')
# Previous release = a MAIOR versão do CHANGELOG estritamente menor que a
# atual. A regra antiga (2ª heading) quebrava quando o CHANGELOG tinha duas
# seções da MESMA versão (merge de linhas independentes): o gate derivava
# previous=current e acusava o próprio release como stale.
prev=""
while IFS= read -r v; do
  [ -z "$v" ] && continue
  [ "$v" = "$cur" ] && continue
  # ordena (v, cur) com -V: se v vem primeiro, v < cur.
  if [ "$(printf '%s\n%s\n' "$v" "$cur" | sort -V | head -1)" = "$v" ]; then
    prev="$v"
  fi
done < <(grep -oE '^## \[[0-9]+\.[0-9]+\.[0-9]+\]' CHANGELOG.md | tr -d '#[] ' | sort -Vu)
if [ -z "$prev" ]; then
  echo "docs-version-gate: não achei a versão anterior no CHANGELOG"; exit 0
fi
echo "docs-version-gate: current=$cur previous=$prev"

# LIVE docs: version headers here MUST track the current release.
live=(
  README.md
  docs/api.md
  docs/implementation-status.md
  docs/architecture/README.md
  codemap.md
  src/codemap.md
  examples/codemap.md
)
# Escapa o ponto do semver para regex.
pat="${prev//./\\.}"
# `\b` NAO serve aqui: em `v1.7.9` o `v` e o `1` sao ambos word chars, entao
# `\b1` nunca casa e a mencao com prefixo `v` ESCAPAVA do gate (achado
# 2026-12-05). A borda e' o token inteiro: `v?X.Y.Z` seguido de nao-digito.
vpat="v?${pat}([^0-9]|$)"
# Exceção NOMEADA: o plano da auditoria carrega a versao no FILENAME
# (`docs/AUDIT-1.7.1.md`) e citar o arquivo e' historia, nao drift (mesma regra
# do CHANGELOG/ADR). O caminho e' removido antes de casar; uma mencao solta a
# 1.7.1 na MESMA linha continua falhando.
hits=""
for f in "${live[@]}"; do
  [ -f "$f" ] || continue
  m=$(grep -nE "$vpat" "$f" | while IFS= read -r line; do
    rest=${line//AUDIT-$prev.md/}
    if printf '%s' "$rest" | grep -qE "$vpat"; then printf '%s\n' "$line"; fi
  done)
  if [ -n "$m" ]; then
    hits="${hits}${f}:\n${m}\n"
  fi
done

if [ -n "$hits" ]; then
  echo "STALE: versao anterior ($prev) ainda aparece em docs vivos:"
  printf '%b' "$hits"
  echo "Atualize esses docs para $cur (históricos em CHANGELOG/hot_test/adr são ok)."
  exit 1
fi
echo "docs-version-gate: OK (nenhuma referência stale a $prev em docs vivos)"
