# Negative results — what we measured and REJECTED

Honest record of ideas implemented, benchmarked, and **not** adopted. A
negative result is an asset: it stops the next agent from re-deriving it, and
it is the main reason to trust the positive numbers. Each entry names the
artifact that reproduces it.

## ANN + re-ranking para recall@10 (AUD-W3-02, v1.7.2) — NAO ADOTADO

- **Benchmark:** `examples/bench_ann_rerank.rs` (fixture do aceite: 10k × 256,
  LCG, 50 queries, k=10, verdade por cosseno exato).
- **Result:** alvo `recall@10 >= 0,80` NAO atingido. `recall_oversampled` satura
  em **40%** (ov=32/64/128: 40% a 2,1/4,7/9,9 ms por query). O MESMO pool montado
  a mao (`top_k_f32` ∪ `top_k_f32_minus_mean` + rescore FP32) chega a **100%**
  com 2,5x do ADC-lite 1x (599 µs). RaBitQ + rerank: **0%** (ordenando
  ascendente, 15-56% — o estimador esta ANTI-correlacionado). IVF-Flat: 88%/100%
  com nprobe=4/8, mas ~1,42 s/query (retreina k-means por query).
- **Decision:** nada ligado por default; `AnnMode::RaBitQ` e
  `tests/ann_quality.rs` nao foram criados (nao ha modo a pinar sem um caminho
  que atinja o alvo). Tabela completa em `BENCHMARKS.md` §AUD-W3-02.
- **Lesson:** o gargalo do ANN e' o **pool de candidatos**, nao a quantizacao
  nem o rerank (mesma conclusao do v1.4.4).
- **Follow-up (pos-1.8.5, 2026-12-21): a pergunta aberta dos 40% foi resolvida —
  era o RANKING, nao o pool.** A fixture ficou sem `bitvec` desde a v1.7.4 (L4
  cru sem bitvec nao entra no BQ) e passou a medir 0% em silencio; corrigida.
  Com a fixture correta o pool cobre **100%** do top-10 ja em ov=64, mas o
  `recall_oversampled` com a margem default (50) fica em 38% porque
  `rank_hits_by_score_state` agrupa o score em faixas de 50 (aprox. 0,005 de
  cosseno) e dentro da faixa ordena por `created_tick` desc — no cluster os
  cossenos do top-10 quase empatam e a memoria mais recente troca de lugar.
  Com `set_tie_margin(Some(0))` o ranking do core iguala o pool manual (99%). O
  pool manual ordenava por cosseno estrito; a comparacao anterior nao era
  maca-com-maca. Nenhum default mudou; ver `BENCHMARKS.md` secao "Diagnostico
  dos 40%".

## IDX2 como default do fast-mount (P5, v1.7.0) — NAO FLIPADO

- **Benchmark:** `examples/bench_hotpaths.rs` (`open`/rebuild em `FileStorage`)
  + `health(view=index)` para o `index_fingerprint`.
- **Result:** nao apareceu ganho >=2x com fingerprint igual nas escalas medidas
  (1k/10k). O snapshot continua **opt-in**.
- **Decision:** nao flipar default sem a evidencia que a regra da casa exige.
  O caminho P1/P2 (varredura por visita + um `entries()`) ja cortou o custo do
  rebuild; o snapshot resolveria outro gargalo (parse), nao medido aqui.
- **Lesson:** "o snapshot deve ser default" e' uma hipotese, nao um fato — o
  fingerprint e o tempo juntos decidem.

## BQ dual em passada unica (P4, v1.7.0) — implementado, ganho pequeno

- **Benchmark:** `examples/bench_hotpaths.rs` (`top_k_pair` vs `top_k`+`top_k`).
- **Result:** 1.03-1.25x. O custo e' dominado pelo hamming por vetor, nao pelo
  numero de varreduras do `flat`.
- **Decision:** mantido (nao regride, remove uma passada e tem teste
  diferencial), mas **nao** anunciado como otimizacao relevante.
- **Lesson:** duas passadas sobre memoria quente custam pouco; medir antes de
  prometer 2x.

## RaBitQ (1-bit randomized quantization) — REJECTED

- **Benchmark:** `examples/bench_rabitq_ab.rs` (A/B, same harness).
- **Result:** on dense correlated clusters, RaBitQ was **−13 .. −17 pp**
  recall@5 versus the shipped **ADC-lite dual-path** at *every* oversample,
  and **~25–45× more expensive** (~1.3 ms vs 27–60 µs/query).
- **Decision:** ADC-lite (`quantize_f32_minus_mean` + `bq_top_k_f32_dual`) is
  the official path. `src/rabitq.rs` is kept only as a reproducible record.
- **Lesson:** a fancier quantizer loses to a query-side re-expression when the
  stored bitvecs are already fixed by the era contract (ADR-0007).

## BQ candidate delta (incremental top-k) — REJECTED

- **Where:** session note (post-v1.2.1 batch). Maintaining a delta of the BQ
  flat did not beat a full Hamming scan with the bounded heap at the corpus
  sizes measured.
- **Lesson:** measure before optimizing; the real win that session was
  `delete` being O(N) (fixed to O(1), ~6×).

## Post-RRF scoring (frequency + decay / cross-encoder) — no gain

- **Source:** vstash-style experiment (see `docs/memory-landscape.md`
  references): post-RRF frequency+decay and off-the-shelf cross-encoder
  reranking **degraded** NDCG on the tested corpora while adding latency.
- **Where in nsgdb:** `rag_context_reranked` uses lexical **anchoring** (cheap,
  deterministic) rather than a learned cross-encoder, which the core cannot
  host (ADR-0001). The `Reranker` seam (v1.1.14) lets a host inject one — we
  do not ship one.

## BQ coarse on pure-noise vectors — meaningless 0%

- **Not a bug, a methodology trap:** sign-BQ separates the **cluster**, not the
  exact member; on uniform noise it measures nothing. The honest bench uses
  correlated clusters (`examples/bench.rs`). Recorded so nobody "fixes" the
  benchmark back to noise and reports 0% as a regression.

## Frozen / parked (not rejected, just not scheduled)

- **Full HNSW / IVF-PQ** beyond the shipped `ann.rs` (IVF-Flat + HNSW-lite):
  benchmark-driven, gated on larger corpora.
- **Overlay mesh routing / production crypto transport:** seam only (ADR-0006).
- **Relation inference / multi-hop graph:** deliberate non-goal (ADR + roadmap).

## RRF hybrid fused by memory (1.5.10) — the fix is right, the number got WORSE

- **What changed:** the hybrid fused streams by *storage key*, so a semantic
  memory (`md/L4/<id>`) and its text companion (`md/L2/<id>`, the one the
  lexical index holds) were counted as two different hits: the same memory
  occupied two of the top-k slots and its two votes never met. 1.5.10 fused by
  **memory identity** (`Hit.rel ?? Hit.key`).
- **Artifact:** `examples/longmemeval.rs --mode hybrid` (new mode; the
  `component`/`pipeline` modes are lexical and never touch the RRF, so the
  published benchmark could not measure this at all before).
  LongMemEval-S, 500 questions, k=5, same dataset/sha256 — only the fusion code
  differs.
- **Result:** hit@5 **0.932 → 0.840**, recall@5 0.847 → 0.705,
  recall-all@5 0.752 → 0.566.
- **Why (from `--dump`):** before, the top-5 mixed `md/L2` and `md/L4` of the
  same session — the right evidence appeared because duplicates were *double
  counted*. After the fix the ranking is coherent, and with the `demo` embedder
  (256-dim trigram, noisy) **two mediocre votes outrank one strong lexical
  vote**, pushing the evidence out of the top-5.
- **Decision:** keep the fix (returning the same datum twice and never summing
  its votes is a bug regardless of the score), and publish the honest number.
  **No weight or `k_rrf` tuning** was done to recover the metric — that would be
  fitting the benchmark with the benchmark itself.
- **Follow-up (1.5.12) — measured with a REAL embedder:** the same harness,
  same dataset/sha256, ran `hybrid` with `all-MiniLM-L6-v2` (384d, local HTTP
  endpoint via `scripts/embed_server.py`). hit@5 **0.840 -> 0.974** (lexical
  baseline 0.950), recall@5 0.705 -> 0.928, recall-all 0.566 -> 0.860. So the
  fusion DOES help when the semantic signal is real: the 1.5.10 verdict was
  about the `demo` embedder, not the fusion. No weights or `k_rrf` were tuned
  (`k_rrf=60` unchanged). One slice regressed (single-session-user 0.971 ->
  0.957). Artifacts: `evals/runs/1.5.12-hybrid-real.json` and
  `1.5.12-lexical-pipeline.json`; see `BENCHMARKS.md`.
- **Lesson:** a correctness fix can lower a metric whose previous value came
  from the bug. Measure the *mechanism* too (`--dump` showed duplicates), not
  only the aggregate — and never quote a fused-retrieval number whose harness
  never exercises the fusion.
