# Benchmarks — hot paths (v1.7.0)

Medido com `cargo run --release --example bench_hotpaths`, `BENCH_N=1000,10000`,
num Windows 11 (host de desenvolvimento), 2026-11-27. Numeros sao **deste**
processo/maquina, nao promessa: rode voce mesmo antes de comparar. A regra da
casa e' medir — resultado negativo tambem entra.

## Onde ficam os numeros da release corrente (1.7.2)

Este arquivo e' o snapshot de **hot paths da 1.7.0** (`bench_hotpaths`). O que
depende da release vive no `BENCHMARKS.md` da RAIZ:

- **AUD-W3-02** (ANN + re-ranking, 10k x 256, 50 queries, k=10): recall@10 por
  orcamento, RaBitQ e IVF-Flat em §AUD-W3-02; a decisao de NAO adotar esta em
  `docs/negative-results.md`.
- **Atencao (1.7.2):** o lexical virou Okapi BM25 (`k1=1.2`, `b=0.75`, IDF
  Lucene, `avgdl` incremental). Numeros de `lexical`/recall lexical deste
  snapshot sao **pre-1.7.2** — nao comparar com a arvore atual sem remedir.

## Antes/depois na MESMA execucao (comparacao direta, mesmo dado)

| caminho | n | antes | depois | ganho |
|---|---|---|---|---|
| P1 varredura de docs (`scan_prefix` com clone vs `scan_prefix_visit`) | 1.000 | 0.146 ms | 0.021 ms | ~7x |
| P1 idem | 10.000 | 1.576 ms | 0.121 ms | ~13x |
| P4 BQ dual (2 varreduras vs `top_k_pair`) | 1.000 | 0.028 ms | 0.022 ms | 1.25x |
| P4 idem | 10.000 | 0.199 ms | 0.154 ms | ~1.0-1.1x |

P1 e' ganho estrutural (o caminho antigo alocava/movia ~1 MB em 10k docs). P4 e'
**modesto**: o custo do dual e' dominado pelo hamming por vetor, nao pelo numero
de passadas — reportado como ganho pequeno, nao como vitoria.

## Custos absolutos (release, InMemory salvo indicado)

| operacao | n=1.000 | n=10.000 |
|---|---|---|
| write L3 (novo) | 0.011-0.014 ms/op | 0.013 ms/op |
| overwrite L3 **com** produtor de resolucao | 0.024 ms/op | 0.019 ms/op |
| overwrite L3 **sem** produtor (escopo final) | ~= write novo | ~= write novo |
| recall lexical (k=10) | 1.7 ms | 20.2 ms |
| recall semantico (k=10, demo 256d) | 0.9 ms | 0.8 ms |
| delete (1 doc) | 0.011-0.014 ms/op | 0.013 ms/op |
| `changes_since(include_resolution=true)` | 4.6 ms | 83.8 ms |
| open/rebuild (FileStorage) | 20.8 ms (1k docs) | 156.5 ms (10k docs) |
| `compact` (FileStorage) | 10.7 ms | 103.6 ms |

## Decisao que veio da medicao

O produtor de resolucao incluia **L3** na primeira implementacao. Custo medido:
**+27..46%** no write L3 (0.013 -> 0.019 ms/op em 10k), acima do teto de 5%
aprovado para a release. Pela regra do plano ("se >5%, restringir"), a cadeia
ficou em **L4/L5** (conhecimento vetorial, overwrite raro e significativo);
L0-L3 saem do caminho quente. Detalhe em `CHANGELOG.md` e
`docs/attention-experimental.md` (para o eixo de atencao, que nao tem custo no
write de recall).

## P5 (IDX2 default) — nao flipado

O snapshot IDX2 continua opt-in. Nao houve evidencia de >=2x com
`index_fingerprint` igual neste bench; flipar o default sem essa evidencia
violaria a regra da casa. Fica registrado como **resultado negativo**.
