#!/usr/bin/env bash
# Gate de YAML dos workflows (.github/workflows/*.yml).
#
# POR QUE EXISTE (2026-12-04): `ci.yml:150` tinha `- name: i686 (32-bit com
# std: default + file-storage)` — `: ` num scalar NAO-quotado invalida o YAML.
# O GitHub rejeita o workflow INTEIRO e os runs terminam `failure` com ZERO
# jobs: nenhum step roda, nenhum log explica. Ficou vermelho por dias.
#
# Usa PyYAML quando disponivel; sem ele, imprime SKIP (limite honesto: nao se
# inventa um parser YAML em bash).
set -uo pipefail
cd "$(dirname "$0")/.."

PY=python3
if ! "$PY" --version >/dev/null 2>&1; then PY=python; fi

if ! "$PY" -c 'import yaml' >/dev/null 2>&1; then
  echo "ci-yml: SKIP (PyYAML ausente; instale python3-yaml para validar)"
  exit 0
fi

fail=0
for f in .github/workflows/*.yml .github/workflows/*.yaml; do
  [ -f "$f" ] || continue
  if "$PY" - "$f" <<'EOF'
import sys, yaml
path = sys.argv[1]
with open(path, encoding="utf-8") as fh:
    doc = yaml.safe_load(fh)
if not isinstance(doc, dict) or "jobs" not in doc:
    print(f"{path}: sem 'jobs' no topo")
    sys.exit(1)
print(f"{path}: OK ({len(doc['jobs'])} job(s))")
EOF
  then :; else fail=1; fi
done

if [ "$fail" -ne 0 ]; then
  echo "ci-yml: FALHOU (workflow invalido = runs com 0 jobs, sem log)"
  exit 1
fi
echo "ci-yml: OK"
