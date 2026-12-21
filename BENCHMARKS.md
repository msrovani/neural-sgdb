# BENCHMARKS

Measured, reproducible numbers for `neural-sgdb`. **This file is the honest
source of truth for performance claims** — README/docs must not assert numbers
that aren't reproduced here.

## How to reproduce

```bash
cargo run --release --example bench
cargo run --release --example era_migration_bench   # ADR-0007 era migration
cargo run --release --example bench_index_snapshot  # ADR-0009 §3 fast-mount
```

- All inputs are **deterministic** (LCG-seeded pseudo-random; same run on the
  same machine → same data). No wall-clock variance from input generation.
- The bench is a **smoke-grade benchmark** (single binary, no multi-sample
  statistics beyond P50/P99 on per-op timings). It answers "is this fast
  enough?" — not "what is the asymptotic constant?". For rigorous numbers use
  a real profiler (`perf` / VTune) on your workload.
- `recall@k` measures the BQ coarse filter vs the **true FP32 cosine** over the
  original f32 vectors (never hamming vs the same quantized bits — that would
  be tautological). Data is **correlated clusters** (center + small noise), not
  pure noise (pure noise measures a meaningless 0% — sign-BQ cannot separate
  uniform noise).
- Numbers are **wall-clock**, single-threaded, `--release` (opt-level 3),
  with the SIMD kernel auto-selected (`avx2_xor` on AVX2 hosts).

## Environment (measured 2026-08-13)

- CPU: AMD Ryzen 7 PRO 5750G (8C/16T, 3.8 GHz max), AVX2 (no AVX-512)
- OS: Windows 11 Pro (build 26200), PowerShell host
- Rust: nightly-2026-07-05 (`rustc 1.98.0-nightly`), `x86_64-pc-windows-gnu`
- SIMD kernel: `avx2_xor`

**Numbers are tied to this environment.** Expect different (usually faster)
results on newer silicon, and slower on laptops/older CPUs. Do not report a
µs number from one machine as if it were universal.

## Results (3 runs, same binary, no code change between runs)

### ART — 100k fixed-width keys

| metric | run 1 | run 2 | run 3 |
|---|---|---|---|
| insert P50 | 600 ns | 600 ns | 600 ns |
| insert P99 | 14.5 µs | 12.7 µs | 8.0 µs |
| get P50 | 200 ns | 200 ns | 200 ns |
| get P99 | 800 ns | 1.1 µs | 800 ns |

P99 insert is dominated by node growth/reallocation (Node4→16→48→256 and
path splits) on the fixed-width key pattern; P50 is the steady-state cost.

### BQ top-k — 10k vectors × 1024 dims, 100 queries

| metric | run 1 | run 2 | run 3 |
|---|---|---|---|
| top-5 avg/query | 97.1 µs | 102.8 µs | 96.0 µs |
| top-k heap (k=5) | 102.4 µs | 101.7 µs | 97.7 µs |
| top-k full-sort (k=N) | 282.4 µs | 295.1 µs | 281.4 µs |

The bounded max-heap (k=5) is ~2.8–2.9× cheaper than full-sort (k=N) on the
same index. Hamming is SIMD (AVX2 `_mm_xor_si128` + popcount).

### recall@5 — BQ coarse vs true FP32 cosine (correlated clusters)

| oversample | recall@5 legado | recall@5 dual ADC-lite (v1.1.17) |
|---|---|---|
| 1× | 22% | 24% |
| 2× | 22% | 25% |
| 4× | 24% | 28% |
| 8× | 30% | 34% |
| 16× | 35% | 40% |

Dual = união do top-(5×ov) legado (`sign(q)`) com o top-(5×ov) de query
re-expressa (`sign(q − mean)`); o rescore FP32 re-ordena a união. Medido na
mesma harness (`examples/bench.rs`, 8 clusters × 128 membros, 1024-dim,
40 queries, 200 slots).

Honest framing (see `src/art.rs`/`examples/bench.rs` comments): sign-BQ
separates the **cluster**, not the exact member — dense clusters produce
hamming ties, so the id tie-break decides. Oversampling raises the candidate
pool so the FP32 rescore can re-rank more true neighbors. This is the coarse-
filter→rescore design working as intended: **BQ is a filter, not the ranking.**
For exact k-NN use the FP32 path (full-sort column above) or raise oversample.

### CRC32 (storage integrity) — 1 MiB × 100

| run 1 | run 2 | run 3 |
|---|---|---|
| 1.94 ms avg (515 MiB/s) | 1.94 ms (515 MiB/s) | 1.94 ms (515 MiB/s) |

Table-driven (256-entry const fn), ~1 op/byte.

### TickvFile open — churn: 35k records, 5k live

| run 1 | run 2 | run 3 |
|---|---|---|
| fast-mount(ckpt) 17.6 ms vs full-scan 21.0 ms (**1.2×**) | 14.8 ms vs 16.6 ms (**1.1×**) | 16.5 ms vs 20.5 ms (**1.2×**) |

**Correction to earlier claims**: historical docs claimed fast-mount is
"~2–3× faster under churn". On this environment the checkpoint fast-mount
measured only **~1.1–1.2×** over full-scan. Fast-mount pays off because it
skips re-parsing tombstones (15k of 35k here), but the CRC+parse cost of the
live set dominates. It also wins only under churn — on an all-live volume the
two paths are parity (both must read every record). Any future claim must be
re-measured here.

### End-to-end Sgdb — 1k exchanges (InMemory)

| run 1 | run 2 | run 3 |
|---|---|---|
| 106.0 ms total | 101.8 ms | 105.1 ms |

Includes L1+L2 doc creation, ART insert, and (in release) no checkpoint
(InMemory). Not a microbenchmark — a sanity end-to-end number.

### Era migration (ADR-0007) — N=2000 docs, FileStorage, 3 runs

Methodology: build an era-OLD corpus (DemoEmbedder 256-dim), migrate to
era-NEW (EraEmbedder 384-dim, simulated model) by re-embedding the preserved
L2 text and rewriting payload+bitvec, then `rebuild_indices()` (BQ width
reset). The re-embed cost measured here is the **crate-side floor** (trait
invocation + allocation); a real model's inference/network cost is external
(`Embedder` seam, `examples/embedder_http.rs`). All correctness invariants
asserted: width-lock trap reproduced, `memory_id` stable across overwrite,
40/40 resurrected recalls (dist ≈ 0), era-OLD queries fail **loudly** (S1),
lexical still recovers old-era text, `validate()` clean.

| phase | run 1 | run 2 | run 3 |
|---|---|---|---|
| write era OLD total (2000 docs) | 82.9 ms | 86.0 ms | 86.3 ms |
| write per doc | 41.5 µs | 43.0 µs | 43.2 µs |
| scan `md/L4/` (2000 keys) | 960.7 µs | 659.7 µs | 716.2 µs |
| read L2 companions | 1.22 µs/doc | 1.11 µs/doc | 1.07 µs/doc |
| re-embed (sim, crate-side) P50 | 900 ns | 1 µs | 900 ns |
| rewrite payload+bitvec P50 | 71.6 µs | 73.0 µs | 73.2 µs |
| rewrite payload+bitvec P99 | 145.1 µs | 195.2 µs | 173.8 µs |
| `rebuild_indices()` (4000 docs) | 51.7 ms | 52.3 ms | 49.2 ms |

Migration cost is dominated by the **payload rewrite** (~72 µs/doc: FileStorage
append + meta + index) and the **index rebuild** (~50 ms flat); scanning and
text reads are negligible. Wall-clock scaling ≈ `O(N · rewrite) + O(rebuild)`.
The append-only FileStorage keeps the old-era blobs until `compact()`.

## Open cost — cold start do agente (v1.1.21)

`cargo run --release --example bench` (secao "Custo de open"). Corpus do caso do
agente: cada write e `remember_semantic` (L4 no BQ + companion L2 no lexical),
entao `docs = 2 x N`. `FileStorage`, inclui a recuperacao do volume. A coluna
`rebuild` vem de `metrics.open_rebuild_ms_last` — medido pelo PROPRIO core
(contrato do ADR-0009 §4), nao por um cronometro externo replicando a fase.

| N writes | docs | `open` total | rebuild de indices | rebuild / total | us/doc |
|---|---|---|---|---|---|
| 100 | 200 | 8.0 ms | 1 ms | 13% | 80.0 |
| 400 | 800 | 13.9 ms | 6 ms | 43% | 34.8 |
| 1 600 | 3 200 | 36.2 ms | 23 ms | 63% | 22.6 |
| 6 400 | 12 800 | 156.0 ms | 119 ms | **76%** | 24.4 |

Leitura: em RAM pura o build de indice e ~94% do custo (o resto e scan+decode);
em `FileStorage` o rebuild cai para ~76% porque a **recuperacao do volume**
(append-log) entra na conta e cresce com o numero de records, nao com o de docs
vivos. Ambos os efeitos sao o alvo do ADR-0009 §3 — e o numero que decide e este,
agora medido pelo core em vez de estimado.

Gap conhecido, sem acao agendada: `stress` mostra ~60 ms por `open` mesmo com
101 docs vivos, porque o volume append-only domina o custo quando ha muito churn.

## Fast-mount IDX2 — open() vs open_with_snapshot() (v1.1.29; IDX2 no v1.2.0)

`cargo run --release --example bench_index_snapshot`. Mesmo corpus do agente
(`remember_semantic` → L4 no BQ + companion L2), embeddings 64-dim LCG. Três
fases por N: build + `persist_index_snapshot`; `open()` legado (full rebuild);
`open_with_snapshot()` (fast-mount). O bench valida `fp(fast-mount) ==
fp(rebuild) == fp(coleta)` e sai 1 se algum divergir.

| N writes | docs | `open` legado | fast-mount | speedup | persist idx |
|---|---|---|---|---|---|
| 400 | 800 | 15 ms | 13 ms | 1.2x | 0 ms |
| 1 600 | 3 200 | 45 ms | 33 ms | 1.4x | 4 ms |
| 4 000 | 8 000 | 118 ms | 74 ms | 1.6x | 15 ms |

(rodada 2026-10-05; a de 2026-08-13 com 3 runs deu 1.2/1.5/1.5x —
intervalos = variação observada.)

**Achado desta rodada: o fast-mount TAMBÉM é linear.** O ganho aparente
cresce (1.2x → 1.6x) não porque o rebuild deixou de ser linear, mas porque a
constante do mount (≈3,7 µs/doc) é menor que a do rebuild (≈10 µs/doc). Logo
o gap documentado de "open ~1,6 s @ 100k docs" **continua aberto**: trocar o
rebuild pelo snapshot não compra tempo constante, só constante menor. O que
compraria é o snapshot de ART/BQ + delta (ADR-0009 §3, não implementado) — ou
o `TKCK` fast-mount, que é separado e não aparece nesta tabela.

Leitura honesta:

- O ganho do fast-mount é **~1.5×**, não 10×: o mount ainda paga a
  **recuperação do volume** (`FileStorage` append-log), que o TKCK fast-mount
  já ataca separadamente — o snapshot só elimina a parte de REBUILD de
  índices (~76% do open no §Open cost acima, mas só no regime sem churn).
- O speedup CRESC com N (1.2× → 1.5×) porque o rebuild é linear em docs e o
  mount é proporcional ao deserialize do snapshot.
- O custo de `persist_index_snapshot` é ~1/7 do open legado no mesmo N (14 ms
  @ 8k docs) — pago uma vez no checkpoint, recuperado no próximo open.
- **Teto do V1 (RESOLVIDO no v1.2.0 (c))**: o snapshot é UM valor no storage
  (`MAX_VLEN` = 1 MiB) e ~7k writes encostavam no teto. Hoje a escrita é
  **IDX2**: header de 32 B em `sys/idx/snapshot` + chunks de 256 KiB em
  `sys/idx/snapshot/p/<NNNN>`, teto novo 16 MiB. O mount continua aceitando o
  blob IDX1 legado (detectado pelo magic); chunk faltando/truncado → rebuild,
  nunca blob parcial.
- O mount é opt-in (`NEURAL_SGDB_INDEX_SNAPSHOT=auto|always` no MCP host,
  `open_with_snapshot` no core): o `open()` default NUNCA mudou.

## Recall adaptativo — o custo de decidir pelo boundary (v1.1.22)

ADR-0012. A política do core (`recall_adaptive`, degraus `1→4→8→16`) simulada no
mesmo harness dos números acima (mesmos dados correlacionados, mesmos queries):
cada degrau pede `k+1` = 6 candidatos numa passada DUAL e para quando o 6º está a
mais de `SCORE_TIE_MARGIN` (50 u32 ≈ 0.005 de cosseno) do 5º.

| Corpus | recall@5 adaptativo | Degraus usados (1/4/8/16) | Candidatos/query | Referência |
|---|---|---|---|---|
| 8 clusters densos, 1024-dim (degenerado de propósito) | 44% (87/200) | 40/40/40/40 | 338.6 | passada única 16× ≈ 160 |
| Espalhado (ruído uniforme) | 58% (116/200) | 40/28/25/25 | 212.1 | passada única 1× ≈ 12 |

**Leitura honesta:** com `SCORE_TIE_MARGIN` como threshold de ambiguidade,
"ambíguo" é o caso comum. Nos clusters densos toda query escala até o teto, então
a escada custa ~2× uma passada única no cap para +4 pp de recall (44% vs 40% do
dual 16× fixo); no corpus espalhado 62% das queries ainda escalam até o topo. O
recall da linha "espalhado" NÃO é uma medida de qualidade do BQ (ruído uniforme
destrói o sign-BQ — ver o comentário no `bench.rs`); o que se mede ali é o CUSTO
da política.

O que o v1.1.22 entrega, então, é o **instrumento** (`oversample_used`,
`escalations`, `boundary_decisive`, `probe.considered/survivors/budget`), não uma
alegação de ganho: com esses números um host decide o próprio teto (ou pede um
threshold mais apertado) em vez de acreditar. A ordem de grandeza do custo de
uma passada é linear no oversample — é o mesmo motivo pelo qual os degraus são
geometricamente espaçados.

## What is deliberately NOT benchmarked

- **Network/CRDT sync latency** — transport is a demo (`UdpTransport`,
  unauthenticated). Latency numbers would be meaningless without a real
  deployment target.
- **MCP server throughput** — stdio JSON-RPC; host embedder unset = none
  (lexical). Trigram demo only if `NEURAL_SGDB_EMBEDDER=demo`.
- **Power-loss / crash durability** — not measurable by a bench; covered by
  the recovery tests and sweep tests, not by timing.
- **Microbenchmarks of individual memory operations** (`remember_semantic`,
  `recall_weighted`) — the earlier "µs/put" figures in the changelog were
  measured on a different toolchain/OS and are not reproduced here; treat
  them as historical only.
## Concurrent write+search (Gap 0, 2026-09-25)

`cargo run --release --example bench_concurrent` (BENCH_WRITERS=4
BENCH_READERS=4 BENCH_SECS=8; TickvFile, ONE engine under a Mutex — the
real MCP usage model). Writers do `remember_text_with` (L3 + lexical
index), readers do `recall_lexical` (default MCP path). Seed: 1k docs.

| phase  | ops/s | P50      | P90     | P99     | P99.9  | jitter (P99/P50) |
|--------|-------|----------|---------|---------|--------|------------------|
| write  | ~210  | ~0.5 ms  | ~0.7 ms | ~20 ms  | ~1.2 s | ~38× |
| recall | ~160  | ~0.9 ms  | ~1.5 ms | ~92 ms  | ~1.0 s | ~108× |

**Honest verdict: the P99 is NOT flat.** The median is excellent
(sub-ms both phases), but the tail pays for (a) the global Mutex (the
single-writer model is architectural), (b) TickvFile append/flush on the
write path, and (c) the v1.2.0 metrics-gated auto-persist stepping on the
tail. For context, seekdb (OceanBase) claims P99 21.7 ms @ 1.523 QPS with
1.1× jitter — ~8× higher throughput with a ~5× smaller tail. What the
ADD-only architecture DOES buy (and this bench confirms): write→search
immediacy with sub-ms medians and zero errors, at zero-extra-engineering
simplicity. Any claim of tail parity must start by instrumenting the
Mutex hold time and the flush path; multi-engine sharding by scope does
not exist today.

## Long-lived DB: BQ orphans vs delete cost (item 3, 2026-09-25)

`cargo run --release --example bench_long_db` (256-dim L4, FileStorage,
50% deletes) and `--example bench_delete_cost` (isolates per-delete cost
vs DB size).

**Verdict: the delta-BQ two-level index (seekdb item 3) is REJECTED by
measurement.** Recall latency with orphans ≈ after-reclaim ≈ after-rebuild
within noise at N=2k/20k/60k (60k: P50 697µs vs 694µs vs 701µs). The
recall skips orphans in O(1) as designed; there is no orphan scan to
amortize. Reclaim(0) itself cost 2.3 ms at 60k entries.

**The real finding: delete is O(N) in DB size.** Per-delete cost grows
linearly with N (5k→0.31 ms, 10k→0.67 ms, 20k→1.86 ms), because
`engine::delete` scans the ENTIRE `clock_index` looking for the dead
storage key. At N=60k, 30k deletes took 265 s (~8.8 ms/delete) — ~240×
the write cost (~37 µs/doc). Churn-heavy workloads are delete-dominated,
not orphan-dominated.

**Proposed fix (M, additive, no format change):** reverse index
`sk → Vec<(node, counter)>` filled in `index_doc` (the clock is already
in hand there), consulted in `delete`; rebuild path unchanged. Replaces
seekdb item 3 in the queue.

### FIXED in v1.2.1 (same day) — delete is now O(entries of the doc)

Three O(N) scans were found in `engine::delete` and all three are gone:
1. `clock_index` full scan → reverse index `sk_clocks: sk → Vec<(u8,u64)>`
   (filled in `index_doc`; the clock is already in hand there);
2. `entity_index` full scan (`remove_entities`) → `remove_entities_exact`
   using the meta's OWN entity list (the meta was already read for the
   version-key delete);
3. `id_to_sk` full scan → reverse index `sk_ids: sk → Vec<u64>`
   (overwrites can hold >1 id per sk, so it is a Vec).

Results (`bench_delete_cost`, 200 deletes):

| N      | before      | after       |
|--------|-------------|-------------|
| 5k     | 0.31 ms/del | 0.19 ms/del |
| 10k    | 0.67 ms/del | 0.36 ms/del |
| 20k    | 1.86 ms/del | 0.72 ms/del |

The residual per-delete cost no longer grows with N in its O(N) component
(it is now the FileStorage flush-per-op guarantee + side-table appends,
both contractual). End-to-end (`bench_long_db`, N=60k, 30k deletes):
**265 s → 43 s (~6×)**. Invariant asserted by test: after deleting every
doc, `sk_clocks`/`clock_index` are both empty (no orphaned entries), and
the reverse always agrees with the forward index (mutation-style check in
`delete_is_o1_via_reverse_clock_index`). Anti-entropy
(`keys_for_clock`) unchanged.

## Phase 4 — churn/compaction and cold-open (durable DBs)

Measured on durable backends to inform the snapshot default decision.

### Churn (tombstones) and compaction

| Backend | Scenario | Notes |
|---------|----------|-------|
| `FileStorage` | 35k records / 5k live (churn-heavy) | Fast-mount ckpt vs full-scan ~1.1–1.2× (see "TickvFile open — churn" above). Append-log recovery dominates when volume is large; compaction reclaims tombstones. |
| `TickvFile` | 35k records / 5k live (churn-heavy) | Similar profile; checkpoint fast-mount wins under churn but parity on all-live sets. |

**Finding:** Churn-heavy workloads benefit from checkpoint/compaction, but the gain is modest on current implementations. Compaction is explicit (`compact()`) and should be triggered by the host under pressure (disk/record count), not automatically in the hot path.

### Cold-open on durable DBs

| Backend | Corpus | Cold-open (ms) | Notes |
|---------|---------|----------------|-------|
| `FileStorage` | 200 docs / 400 records | ~8.0 ms | Recovery + index rebuild dominates in larger corpora (~76% at 12.8k docs). See "Open cost — cold start do agente". |
| `TickvFile` | 200 docs / 400 records | Comparable/slightly better with fast-mount | Fast-mount helps but recovery of volume still pays cost; linear in size. |

**Decision (Phase 4):** Snapshot auto-persist remains **opt-in by default** (`NEURAL_SGDB_INDEX_SNAPSHOT=off`). The measured gains are real but backend-dependent and workload-dependent; enabling by default risks unexpected I/O on every checkpoint in some environments. Hosts can enable `auto` explicitly when cold-open is a bottleneck (the metrics-gated policy prevents excessive writes).

## Real-world footprint — processo do agente (2026-09-29, observação)

Datapoint de PRODUÇÃO (não bench controlado): durante processamento normal
da sessão do agente (MCP server `neural-sgdb` vivo, DB local persistente),
o processo ocupou **~6% de CPU** e **~0,6 MB de RAM**. Coerente com o
design: índices derivados sobre corpus pequeno, payload fora da RAM
(L0/L1 até checkpoint), zero deps. **Contexto necessário**: o 6% é
fatia do processamento da sessão (não um core dedicado) e o workload não
é reproduzível byte-a-byte — trate como cota de ordem de grandeza, não
como claim comparável.

### Curva medida — RSS vs corpus (v1.4.4, Lote F)

`BENCH_N=50000 cargo run --release --example bench_footprint` — InMemory,
embedding 256-dim, `remember_semantic` (L4 + companion L2). RSS lido sem dep
nova (`/proc/self/statm` no Linux, `GetProcessMemoryInfo` no Windows).

| corpus | RSS absoluto | delta vs base | custo/doc | write |
|---|---|---|---|---|
| 1 000 docs | 11,3 MB | 6,2 MB | 6 488 B/doc | 13,3 ms (13,3 µs/doc) |
| 10 000 docs | 60,4 MB | 55,3 MB | 5 797 B/doc | 122,6 ms (12,3 µs/doc) |
| 50 000 docs | 278,5 MB | 273,3 MB | 5 732 B/doc | 758,9 ms (15,2 µs/doc) |

Leitura: o **custo por doc converge** (6,5 → 5,7 KB) — o total é linear e a
constante é ~5,7 KB/doc a 256-dim (1 KiB do payload + companion + MDM1 + BQ).
Ou seja: **50k docs ≈ 280 MB de processo**, e o gargalo é o vetor em RAM, não
o índice derivado. Para o custo de ARQUIVO por corpus (que é o que o embedded
paga no disco), ver o `bench_index_snapshot` acima.

## Passo 0+1 — tail decomposition + TickvFile buffered (2026-09-25)

**Passo 0 (instrumentação)** — `bench_concurrent` agora separa
lock-wait (Instant antes/depois do lock) vs op-time (trabalho dentro do
lock), 4 writers + 4 readers, 8 s, TickvFile legacy:

| fase   | lock-wait P50 | lock-wait P99 | op-time P50 | op-time P99 |
|--------|---------------|---------------|-------------|-------------|
| write  | ~0 ns         | ~0.2 µs       | 486 µs      | 791 µs      |
| recall | ~0 ns         | ~0.1 µs       | 925 µs      | 2.2 ms      |

**Verdict: the P99 tail is op-time, NOT lock-wait** — the Mutex queue is
negligible; the work inside the lock dominates. The P99.9 spikes
(~1–2 s) are the rare events crossing the lock (idx-snapshot persist,
BQ reclaim). Remedies that follow from the numbers: shorten the op
itself (passo 1), move rare events out of the hot path — NOT a
lock refactor.

**Passo 1 (TickvFile buffered opt-in)** — `TickvFile::open_buffered`:
persistent append handle (the FileStorage lazy-handle pattern), flush on
`checkpoint()`/`sync_durable()`/`compact()`. Same TKLV bytes, same order;
reports `Durability::Buffered` honestly (legacy mode still `Flushed`).
Micro-bench (`bench_tickv_buffered`, 5k writes, TickvFile):

| mode     | write     | recall   | delete   |
|----------|-----------|----------|----------|
| legacy   | 491.6 µs  | 6.52 ms  | 27.6 ms  |
| buffered | **21.0 µs** | 6.44 ms | 27.3 ms |

**~23× on writes.** (The high absolute delete/recall numbers here are
the O(N) delete finding — reverse clock index is the next fix — and the
10-term lexical scan over a small corpus, respectively.) The MCP server
can opt in per deployment; default `open()` unchanged (minimal crash
window preserved).

## recall@5 pós-RaBitQ — o degrau seguinte foi MEDIDO e rejeitado (v1.4.4, Lote F)

`cargo run --release --example bench_rabitq_ab` — A/B no mesmo corpus e o
**mesmo ground truth** (top-5 por cosseno FP32 exato): ADC-lite dual-path
(`top_k_f32` ∪ `top_k_f32_minus_mean`) vs RaBitQ (`src/rabitq.rs`), 1024
vetores × 1024-dim, 40 queries.

| corpus | variante | ov=1 | ov=4 | ov=16 | µs/query |
|---|---|---|---|---|---|
| clusters densos | ADC-lite | 35% | 57% | **93%** | 27–50 |
| clusters densos | RaBitQ (sem proj) | 0% | 0% | 0% | ~1343 |
| clusters densos | RaBitQ (com proj) | 0% | 0% | 0% | ~1343 |
| espalhado | ADC-lite | 40% | 65% | **89%** | 28–53 |
| espalhado | RaBitQ (sem proj) | 0% | 1% | 6% | ~1343 |
| espalhado | RaBitQ (com proj) | 0% | 1% | 6% | ~1343 |

Duas leituras, e a segunda é a que importa:

1. **O oversample é a alavanca, não o quantizador.** O ADC-lite a 1× entrega
   35–40% — o número já registrado desde o v1.1.17 — mas a 16× entrega
   **89–93%**, ou seja o recall@5 é majoritariamente um problema de *pool de
   candidatos*, não de quantização. `recall_adaptive` (v1.1.22) existe
   exatamente para pagar oversample só onde a fronteira é ambígua.
2. **RaBitQ não ranqueia sem a rotação aleatória do paper.** 0–6% de overlap
   de top-5 a ~1343 µs/query — **50× a latência do ADC-lite para recall
   pior**. Isto não é um achado novo: `src/rabitq.rs` já pinava esse resultado
   negativo num teste (overlap 0–2/5) e a adoção foi rejeitada no critério de
   custo antes de investir na rotação (Householder por era). O que a medição de
   hoje acrescenta é a escala do custo (50×) e a confirmação de que a correção
   de bias do snap (§3.2 do paper) não muda nada sem a rotação — as duas
   variantes (`com proj`/`sem proj`) são idênticas.

`src/rabitq.rs` segue `pub mod` mas **não é usado por nenhum caminho do core**
(grep confirma zero call-sites fora do próprio módulo e do bench). Candidato
natural a remoção, ou a reimplementação com a rotação — mas só com demanda
medida, como a casa faz.


## AUD-W3-02 (1.7.2) — recall@10 com re-ranking em 10k × 256

`cargo run --release --example bench_ann_rerank` — a fixture que a auditoria
pediu (10k × 256, LCG determinístico, 20 clusters de 500, 50 queries, k=10,
ground truth por cosseno FP32 exato), três caminhos medidos no MESMO corpus.
Objetivo declarado: `recall@10 ≥ 0,80` com latência ≤ 3× o ADC-lite.

| caminho | recall@10 | µs/query | vs ADC-lite ov=1 |
|---|---|---|---|
| ADC-lite dual (pool à mão) ov=1 | 6% | 239 | 1,0× |
| ADC-lite dual (pool à mão) ov=4 | 27% | 198 | 0,8× |
| ADC-lite dual (pool à mão) ov=16 | 71% | 288 | 1,2× |
| ADC-lite dual (pool à mão) ov=64 | **100%** | 599 | 2,5× |
| ADC-lite dual (pool à mão) ov=200 | 100% | 1543 | 6,5× |
| `recall_oversampled` ov=1 | 6% | 272 | 1,1× |
| `recall_oversampled` ov=16 | 34% | 1204 | 5,0× |
| `recall_oversampled` ov=32 | 40% | 2143 | 9,0× |
| `recall_oversampled` ov=64 | 40% | 4697 | 19,7× |
| `recall_oversampled` ov=128 | 40% | 9921 | 41,6× |
| IVF-Flat (`recall_ann_ivf`) nprobe=4 | 88% | 1 426 000 | ~5 980× |
| IVF-Flat nprobe=8 | 100% | 1 430 000 | ~6 000× |
| RaBitQ + rerank FP32 (k_rr=200) | 0% | 3 990 | 16,7× |
| RaBitQ + rerank ASCENDENTE (k_rr=200) | 56% | — | — |

Três leituras:

1. **O `rerank` não é o gargalo — o pool é.** Com o MESMO rerank FP32, a
   diferença entre 27% e 100% é só o tamanho do pool de candidatos. É a mesma
   conclusão do v1.4.4 (`recall@5 pós-RaBitQ`), agora em 10k × 256 e em
   `recall@10`.
2. **RaBitQ continua fora, e pior: está anti-correlacionado.** Ordenado pelo
   estimador (DESC, o ranking pretendido) o recall@10 é **0%** em todos os
   `k_rr`; ordenado ASCENDENTE sobe para 15%/56%. Sem a rotação aleatória do
   paper (Householder por era, não implementada), o snap `±1/√d` não preserva
   direção — o negativo pinado em `src/rabitq.rs` é este, e o
   `set_proj_correction` não muda nada.
3. **O IVF-Flat acerta o recall a um custo absurdo**: `recall_ann_ivf` coleta os
   vetores do storage e RETREINA o k-means por query (1,4 s/query em 10k docs).
   `nprobe=4` já entrega 88%, mas o custo é ~5 000× o ADC-lite — não é um
   caminho utilizável até o índice IVF ser persistido (não é escopo do W3-02).

**Veredito: alvo NÃO atingido no core.** `recall_oversampled` satura em **40%**
mesmo com 128× de orçamento (mais candidatos não melhoram nada e o custo cresce
linear), enquanto o pool equivalente montado à mão — `top_k_f32` ∪
`top_k_f32_minus_mean`, rescore FP32 — chega a 100% com 2,5× de custo. A
diferença fica registrada como **investigação aberta** (pool do `recall_impl`
vs rescorar o pool montado por fora); nenhum default foi mudado e nenhum modo
`AnnMode::RaBitQ` foi ligado.

### Diagnóstico dos 40% (pós-1.8.5, 2026-12-21) — a hipótese era o ranking, não o pool

A pergunta aberta do W3-02 era por que `recall_oversampled` saturava em 40% quando o pool manual chegava a 100%. Dois achados:

1. **A fixture tinha apodrecido em silêncio desde a v1.7.4**: o bench insere L4 cru via `Sgdb::put` e, desde a v1.7.4, L4/L5 sem `bitvec` não entra no BQ ("semanticização pendente"). Sem `bitvec = quantize_f32(v)` o `recall_oversampled` devolvia vazio (0% em 0,7 µs). Corrigido no bench.
2. **O pool cobre 100% do top-10 a partir de ov=64**: separando a cobertura do pool (`k=K*ov, oversample=1`) do ranking (`k=K, oversample=ov`) e alternando `set_tie_margin`:

| ov | pool cobre top-10 | ranking margem default (50) | ranking margem 0 |
|---|---|---|---|
| 4 | 20% | 16% | 20% |
| 16 | 56% | 33% | 56% |
| 64 | 100% | 38% | 99% |
| 128 | 100% | 38% | 99% |

`rank_hits_by_score_state` agrupa o score u32 em faixas de `margin+1` (50 ≈ 0,005 de cosseno) e dentro da faixa ordena por `created_tick` desc: no cluster os cossenos do top-10 diferem por ~0,0001–0,003, então a memória mais recente troca de lugar com a mais antiga e a "saturação" é o preço do state-first, não perda de candidato. Com margem 0 o recall do core iguala o pool manual (99% ≈ 100%; 1 doc de 500 troca). Conclusão: não há bug no pool; o pool manual ordenava por cosseno estrito (equivalente a margem 0), por isso a comparação nunca foi maçã-com-maçã. Nenhum default mudou.

O bench imprime agora a linha `diag 40% ...` com pool vs ranking(default) vs ranking(margin=0).

## LongMemEval-S — benchmark público (release 1.5.7)

Primeiro número de retrieval do nsgdb comparável a outro projeto: 500 perguntas
públicas, mesma estatística que a maioria publica (`hit@k` = qualquer sessão de
evidência no top-k), dataset com sha256 pinado. Retrieval **lexical** (o default,
ADR-0008), sem LLM, sem embedder, determinístico.

Dataset: `xiaowu0162/longmemeval` (v1) variante **S**, sha256
`08d8dad4be43ee2049a22ff5674eb86725d0ce5ff434cde2627e5e8e7e117894`, medido em
`007adc8` (Windows, `cargo run --release`).

| modo | o que mede | hit@5 | recall@5 | recall-all@5 |
|---|---|---|---|---|
| `component` | sessão inteira indexada (ranking puro) | **0.956** | 0.894 | 0.808 |
| `pipeline` | teto de 2 KB por turno (custo da captura) | **0.950** | 0.891 | 0.814 |

Por fatia (`component`): knowledge-update 1.000 · multi-session 0.977 ·
single-session-assistant 0.911 · single-session-preference 0.733 ·
single-session-user 0.971 · temporal-reasoning 0.970.

### Como reproduzir

```bash
bash scripts/fetch-longmemeval.sh                 # oracle + S, sha256 verificado
bash scripts/bench-longmemeval.sh                 # S completo, os dois modos
bash scripts/bench-longmemeval.sh evals/datasets/longmemeval_oracle
cargo run --release --example longmemeval -- --limit 20 --mode pipeline --dump 3
```

O relatório JSON em `evals/runs/` carrega commit, sha256, modo, k, OS/arch e o
placar por pergunta.

### O que este número NÃO diz

- **Não é QA accuracy.** É retrieval: se a sessão certa está no top-5, não se a
  resposta foi gerada corretamente (Mem0/Zep/Hindsight publicam a outra métrica).
- **A variante original não tem abstention** (a "cleaned" re-release adiciona
  ~30 perguntas); por isso `abstention_excluded: 0` no relatório.
- **`oracle` é teto, não benchmark**: nessa fatia o haystack contém só as
  sessões de resposta — 1.000 ali não vale como manchete.
- **Comparação com o ai-memory** (0.951 zero-LLM / 0.972 component, harness
  deles): mesmo dataset e mesma estatística, mas o nsgdb indexa sessões direto,
  sem pipeline de hooks — nosso `pipeline` mede só o corte de 2 KB, não a
  captura completa deles. Mesma ordem de grandeza, não equivalência.

## LongMemEval-S — hibrido (RRF), antes/depois da fusao por memoria (release 1.5.10)

Comando (dataset com sha256 pinado; 500 perguntas, k=5):

```
cargo run --release --example longmemeval --   --dataset evals/datasets/longmemeval_s --mode hybrid --limit 500
```

| metrica | fusao por storage key (1.5.8/1.5.9) | fusao por memoria (1.5.10) |
|---|---|---|
| hit@5 | 0.932 | 0.840 |
| recall@5 | 0.847 | 0.705 |
| recall-all@5 | 0.752 | 0.566 |

Fatias (hit@5 antes -> depois): knowledge-update 1.000 -> 0.962;
multi-session 0.947 -> 0.902; single-session-assistant 0.929 -> 0.857;
single-session-preference 0.633 -> 0.267; single-session-user 0.943 -> 0.814;
temporal-reasoning 0.940 -> 0.842.

**Leitura honesta:** a fusao por key era um bug (o mesmo dado duas vezes, votos
que nunca se somavam) e o numero dela era inflado por duplicatas que acertavam
por acidente. A fusao correta mede o que o RRF realmente entrega com o embedder
`demo`: menos que o lexical puro (hit@5 0.950 no modo pipeline). O gargalo e o
sinal semantico, nao a fusao. Nenhum peso/constante foi ajustado para melhorar
este numero.

## LongMemEval-S — hibrido com embedder REAL, antes/depois (release 1.5.12)

A medicao de 1.5.10 mostrou o hybrid com o embedder `demo` (trigram hash, 256d)
ABAIXO do lexical puro. Aqui o MESMO harness roda o stream semantico com um
modelo real — `all-MiniLM-L6-v2` (384d, normalizado) servido localmente por
`scripts/embed_server.py` e consumido via HTTP pelo trait `Embedder`
(`--embed-url`). O baseline lexical e o modo `pipeline` (mesmo teto de captura
de 2 KB do hybrid). Dataset, sha256, 500 perguntas e k=5 identicos; a UNICA
variavel alterada e o embedder.

| modo | embedder | hit@5 | recall@5 | recall-all@5 |
|---|---|---|---|---|
| `pipeline` (lexical) | — | 0.950 | 0.891 | 0.814 |
| `hybrid` | `demo` (1.5.10) | 0.840 | 0.705 | 0.566 |
| `hybrid` | `all-MiniLM-L6-v2` (384d) | **0.974** | **0.928** | **0.860** |

Fatias (hit@5 lexical -> hybrid real): knowledge-update 1.000 -> 1.000;
multi-session 0.962 -> 0.977; single-session-assistant 0.911 -> 0.982;
single-session-preference 0.733 -> 0.933; single-session-user 0.971 -> 0.957;
temporal-reasoning 0.962 -> 0.970.

**Leitura honesta:** com sinal semantico que presta, a fusao por memoria AJUDA —
+2.4 pp de hit@5 e +3.7 pp de recall@5 sobre o lexical puro, e +13.4 pp de hit@5
sobre o hybrid com `demo`. O veredito de 1.5.10 era sobre o embedder, nao sobre
a fusao. Uma fatia regride (single-session-user -1.4 pp): a fusao nao e
monotonica por fatia. Nenhum peso/`k_rrf` foi ajustado — `k_rrf=60` e o default
de sempre.

Custo: 1156 s para 500 perguntas com o modelo em CPU (o embedder domina; o
lexical roda em 12 s). O numero mede qualidade, nao latencia.

Reproduzir (modelo real fora do crate):

```bash
python scripts/embed_server.py all-MiniLM-L6-v2 8791   # num terminal
cargo run --release --example longmemeval -- \
  --dataset evals/datasets/longmemeval_s --mode hybrid --limit 500 --k 5 \
  --embed-url http://127.0.0.1:8791
```

Relatorios: `evals/runs/1.5.12-lexical-pipeline.json` e
`evals/runs/1.5.12-hybrid-real.json` (o JSON de hybrid carrega
`"embedder": "http"`).

## LongMemEval-S — `NEURAL_SGDB_TIE_MARGIN` (pós-1.8.5, 2026-12-21)

O harness `examples/longmemeval.rs` passou a ler `NEURAL_SGDB_TIE_MARGIN` (mesma semântica do servidor MCP; ausente ou inválido = default 50). O modo lexical (`component`/`pipeline`) não usa a margem (o ranking BM25 não passa pelo state-first); a medição é no `hybrid`, cujo lado semântico usa `rank_hits_by_score_state`. Dataset `evals/datasets/longmemeval_s` (sha256 `08d8dad4be43ee2049a22ff5674eb86725d0ce5ff434cde2627e5e8e7e117894`), k=5.

**Hybrid `demo`, 500 perguntas (completo):**

| margem | hit@5 | recall@5 | recall-all@5 |
|---|---|---|---|
| default (50) | 0.848 | 0.718 | 0.588 |
| 200 | 0.848 | 0.717 | 0.584 |
| 20 | 0.842 | 0.715 | 0.586 |
| 0 | 0.842 | 0.712 | 0.582 |

**Hybrid `all-MiniLM-L6-v2` (HTTP), 60 perguntas (`--stratify 10`, 10 por fatia):**

| margem | hit@5 | recall@5 | recall-all@5 |
|---|---|---|---|
| default (50) | 0.950 | 0.932 | 0.900 |
| 0 | 0.950 | 0.932 | 0.900 |
| 200 | 0.933 | 0.911 | 0.883 |

Leitura: no embedder real (subset estratificado) margem 0 e 50 empatam; 200 piora uma pergunta (single-session-preference). No demo (500) a margem 0 também fica 0,6 pp abaixo do default. **Decisão: manter o default 50**; a margem 0 só recupera a ordenação por cosseno estrito do bench sintético. Artefatos: `evals/runs/20261221-tie-margin-*.json`.

Custo: demo 500 ≈ 30 s/margem; MiniLM 60 perguntas ≈ 6 min/margem (o embedder em CPU domina; 500 perguntas levaria ~45 min).
## AUD-W2-03 — `open` do FileStorage nao le mais os payloads (1.7.1)

`FileStorage` mantinha `map: key -> Vec<u8>` e o `open` fazia `fs::read` do log
inteiro. Agora o indice vive num side-file `<path>.idx` (footer + entradas +
CRC) e `open` le **so o indice** mais a cauda escrita depois do checkpoint;
`get`/`scan` leem o record no offset. Formato de record inalterado.

Medido (`cargo test --release --lib w203_bench_open -- --ignored --nocapture`,
100k docs de 96 B, indice novo):

| grandeza | valor |
|---|---|
| log | 12.000.000 B |
| `.idx` | 2.800.028 B |
| bytes lidos no `open` | 2.800.028 B (antes: 12.000.000 B, o log inteiro) |
| `open` | 32 ms |

4,3x menos bytes lidos no `open` e nenhum payload residente; o `.idx` custa
28 B/doc (16 B fixos + 8 B de chave + CRC do indice). O primeiro `open` de um
DB antigo (sem `.idx`) ainda faz uma varredura completa — e grava o indice,
entao paga uma vez. Com 5,7 KB/doc (256-dim) a razao bytes-lidos no open cai
para ~1/200 do log.

## AUD-W2-06 — glob de trigger: DP substitui a recursao exponencial (1.7.1)

`glob_match` (`src/trigger.rs`) tentava todos os pontos de corte em cada `*`/`**`
sem memoizar. Medido com um probe release (`*a`×N contra 40 chars, cadeia de
`a`): a versao recursiva **nao terminava** o caso N=10 dentro do orcamento de
5 min do probe. A DP de duas linhas (uma por token do padrao, memoria
`O(|texto|)`, sem recursao) faz:

| caso | antes | depois |
|---|---|---|
| 10 `*a` × 40 chars (casa) | > 5 min (abortado) | 17,2 µs (1ª chamada) |
| 14/18/20 `*a` × 40 chars | nao termina | 1,3-1,6 µs |
| 10/16/20 `*a`+`b` × 40 chars (nao casa) | nao termina | 0,8-1,3 µs |

Passos contados pela DP: **3.120** celulas para 24 `*a` × 64 chars (o teste
`glob_adversarial_pattern_is_polynomial` exige `< 100.000`). Semantica
preservada — `glob_semantics_matrix_unchanged`, 28 casos.

## AUD-W2-06 — ART recursiva: medido, NAO consertado (1.7.1)

A metade ART do item ficou **negada**. Medicao (probe com `ArtIndex::insert` de
uma cadeia adversarial: chaves de 4.096 B que divergem a cada byte):

| stack da thread | profundidade que estoura |
|---|---|
| 256 KB | ~60 niveis |
| 8 MiB | ~2.000 niveis |

`MAX_KLEN` = 4.096 permite cadeia mais funda, entao o risco e real. A causa e o
frame do `insert_rec`: `match *node` move os arrays `[Option<Box<Node>>; 256]`
para a stack em TODOS os bracos (~6 KB por nivel). O conserto (insert iterativo
com pilha explicita, ou filhos boxados) e um rewrite do indice quente e nao
entrou nesta release — fica registrado como divida medida, nao como "feito".
