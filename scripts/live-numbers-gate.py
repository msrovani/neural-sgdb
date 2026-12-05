#!/usr/bin/env python3
"""Gate dos NUMEROS VIVOS contra docs/generated/gate-matrix.json.

Licao `audit174/ghost-numbers` (memoria nsgdb/release): prosa com contagem
envelhece em silencio -- o docs-version-gate cobre VERSAO, nao contagens.
Este gate so olha as REGIOES VIVAS (cabecalho do AGENTS.md, bloco de comandos
do README, tabela do implementation-status); secoes de release/auditoria
historicas ficam de fora por construcao (os padroes abaixo so casam nas
regioes vivas).
"""
import json
import re
import sys

ROOT = "."
MATRIX = f"{ROOT}/docs/generated/gate-matrix.json"

# Caminho opcional (argv[1]): o `gate-all.sh` passa a MEDIÇÃO corrente, porque
# no modo `gen` a matriz do repo ainda é a ANTERIOR quando este gate roda
# (comparar com ela dava "clean" um release atrás).
MATRIX_ARG = sys.argv[1] if len(sys.argv) > 1 else MATRIX


def read(path):
    try:
        with open(path, encoding="utf-8", errors="replace") as fh:
            return fh.read()
    except FileNotFoundError:
        return ""


def main():
    try:
        with open(MATRIX_ARG, encoding="utf-8") as fh:
            matrix = json.load(fh)["checks"]
    except FileNotFoundError:
        # `gate-all.sh gen` remove a matriz antes de medir (o hot test nao pode
        # ler a antiga): sem matriz nao ha o que comparar. No modo `check` a
        # propria gate-all ja falha se a matriz faltar.
        print("live-numbers: SKIP (matriz ausente; modo gen)")
        return 0
    except (KeyError, json.JSONDecodeError) as exc:
        print(f"live-numbers: matriz ilegivel ({exc})")
        return 1
    want = {k: matrix[k]["total"] for k in ("lib", "p2p", "no_std", "hot_test")}
    problems = []

    agents = read(f"{ROOT}/AGENTS.md")
    m = re.search(r"Lib tests \*\*(\d+) / (\d+) / (\d+)\*\*", agents)
    if m:
        got = dict(zip(("lib", "p2p", "no_std"), map(int, m.groups())))
        for k, v in got.items():
            if v != want[k]:
                problems.append(f"AGENTS.md cabecalho: {k}={v} (matriz {want[k]})")
    m = re.search(r"Hot test \*\*(\d+)/0\*\*", agents)
    if m and int(m.group(1)) != want["hot_test"]:
        problems.append(f"AGENTS.md cabecalho: hot={m.group(1)} (matriz {want['hot_test']})")

    agents_tests = agents.split("## Running tests")
    if len(agents_tests) == 2:
        block = agents_tests[1].split("\n## ")[0]
        for key, pat in (
            ("lib", r"cargo test --lib\s+# (\d+) tests"),
            ("p2p", r"cargo test --features p2p --lib\s+# (\d+)"),
            ("no_std", r"cargo test --no-default-features --lib\s+# (\d+)"),
        ):
            m = re.search(pat, block)
            if m and int(m.group(1)) != want[key]:
                problems.append(f"AGENTS.md Running tests: {key}={m.group(1)} (matriz {want[key]})")

    readme = read(f"{ROOT}/README.md")
    m = re.search(
        r"cargo test --lib` on host: \*\*(\d+)\*\* \(p2p \*\*(\d+)\*\*, no_std \*\*(\d+)\*\*",
        readme,
    )
    if m:
        got = dict(zip(("lib", "p2p", "no_std"), map(int, m.groups())))
        for k, v in got.items():
            if v != want[k]:
                problems.append(f"README.md: {k}={v} (matriz {want[k]})")

    status = read(f"{ROOT}/docs/implementation-status.md")
    for key, label in (("lib", "Default tests"), ("p2p", "P2P tests"), ("no_std", "no_std tests")):
        m = re.search(rf"\| {label} \|[^|]*\| \*\*(\d+)\*\*", status)
        if m and int(m.group(1)) != want[key]:
            problems.append(f"implementation-status.md {label}: {m.group(1)} (matriz {want[key]})")

    if problems:
        print("STALE: numeros vivos divergem da matriz (regen: bash scripts/gate-all.sh gen):")
        for p in problems:
            print(f"  - {p}")
        return 1
    print(
        "live-numbers: OK (lib/p2p/no_std/hot iguais a docs/generated/gate-matrix.json "
        "nas regioes vivas)"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
