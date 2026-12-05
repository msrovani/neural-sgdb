#!/usr/bin/env bash
# Compara auditorias DIVERGENTES fix-a-fix (licao audit174/divergent-audits).
#
# Duas sessoes que rodam o MESMO plano em linhas diferentes criam commits
# paralelos para o mesmo mecanismo; o push cego rejeita (non-fast-forward) e o
# merge conflita no mesmo lugar. Este script lista, por ARQUIVO tocado nas
# DUAS linhas desde o merge-base, os commits de cada lado — para casar fix a
# fix antes de integrar.
#
# Uso: bash scripts/audit-divergence.sh [ref]   (default: origin/main)
set -uo pipefail
cd "$(dirname "$0")/.."

ref="${1:-origin/main}"
git rev-parse --verify --quiet "$ref" >/dev/null || { echo "audit-divergence: ref '$ref' nao existe"; exit 2; }
base=$(git merge-base HEAD "$ref") || { echo "audit-divergence: sem merge-base com $ref"; exit 2; }

echo "audit-divergence: base=$base local=HEAD remoto=$ref"
echo
local_files=$(git diff --name-only "$base"..HEAD)
remote_files=$(git diff --name-only "$base".."$ref")
both=$(comm -12 <(printf '%s\n' $local_files | sort -u) <(printf '%s\n' $remote_files | sort -u))

if [ -z "$both" ]; then
  echo "OK: nenhum arquivo tocado nas DUAS linhas desde $base"
  exit 0
fi

echo "Arquivos tocados nas DUAS linhas (possivel fix repetido):"
for f in $both; do
  echo
  echo "== $f"
  echo "  local:"
  git log --oneline "$base"..HEAD -- "$f" | sed 's/^/    /'
  echo "  remoto:"
  git log --oneline "$base".."$ref" -- "$f" | sed 's/^/    /'
done
echo
echo "Regra: casar cada fix local com o equivalente remoto (grep do MECANISMO no"
echo "$ref) antes do merge; quando os dois implementam o mesmo, manter a"
echo "versao estritamente melhor e registrar a escolha no AGENTS.md."
echo
echo "audit-divergence: revisao MANUAL necessaria (lista acima)."
exit 1
