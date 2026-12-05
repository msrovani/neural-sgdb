#!/usr/bin/env bash
# Checklist de mudanca de TOKENIZER/NORMALIZACAO (licao audit161/tokenize-consumers).
#
# POR QUE EXISTE: `lexical::tokenize`/`normalize_query` sao consumidos por
# varios caminhos (indice BM25, ledger de negativos, consolidate_recurrences,
# hot test). Um commit que muda a normalizacao (ex.: stop-words e4e097f) muda
# TODOS eles; a arvore ficou vermelha no main com a matriz ainda verde em prosa.
#
# Uso: bash scripts/check-tokenizer-change.sh <ref-base>
#   Ex.: bash scripts/check-tokenizer-change.sh origin/main
# Sai 0 se nenhum consumidor mudou sem os testes correspondentes rodarem;
# imprime a lista de consumidores afetados para rodar a bateria certa.
set -uo pipefail
cd "$(dirname "$0")/.."

base="${1:-origin/main}"
if ! git rev-parse --verify --quiet "$base" >/dev/null; then
  echo "tokenizer-check: ref '$base' nao existe (passe uma ref valida)"
  exit 2
fi

changed=$(git diff --name-only "$base"...HEAD -- src/lexical.rs src/negative.rs src/trigger.rs 2>/dev/null)
if [ -z "$changed" ]; then
  echo "tokenizer-check: OK (nenhuma mudanca em lexical/negative/trigger desde $base)"
  exit 0
fi

echo "tokenizer-check: mudanca detectada em:"
printf '  %s\n' $changed
echo
echo "Consumidores de tokenize/normalize (verificar TODOS):"
grep -rn 'tokenize(\|normalize_query(\|consolidate_recurrences' src examples tests --include='*.rs' \
  | grep -v '^src/lexical.rs:.*fn tokenize' | sed 's/^/  /'
echo
echo "Bateria OBRIGATORIA antes do commit:"
echo "  cargo test --lib"
echo "  cargo test --test adversarial"
echo "  cargo build --release --example mcp_server && cargo run --release --example mcp_client"
echo "  bash scripts/gate-all.sh gen   # regenera docs/generated/gate-matrix.json"
echo
echo "tokenizer-check: FALHOU por pendencia de verificacao (rode a bateria acima)."
exit 1
