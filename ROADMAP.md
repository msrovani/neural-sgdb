# Roadmap — neural-sgdb

Status: **v1.6.x line (crate v1.6.2)** —
stable API, zero deps, `no_std` + `std`, CI gates green. Crate version
**1.6.2**; histórico v1.1.2–v1.6.2 no `CHANGELOG.md`. This roadmap is honest
about what is DONE, what is NEXT, and what is deliberately NOT planned.

Legend: ✅ done · 🔜 next · 💤 deliberate non-goal

## Next (honest gaps — not this release)

✅ **v1.4.3 — honestidade do decide + TTL honrado no open (2026-10-02)** —
   achados do claw sandbox (`scripts/claw-sandbox.ps1`, host-side openclaw-style
   via MCP, **25/25**): `decide(evidence_sufficient)` com 0 hits →
   `sufficient:false` (fronteira vazia era vacuous — Eq.21 exige evidência);
   **TTL é promessa explícita** → `expire_ttl` no open da sessão (a consulta
   já reflete a expiração). v1.4.0: F1+F2 GO (memória relacional +
   proveniência, recall_graph + tiebreak, medidos no bench_graph). v1.4.1:
   F4 probe (AFFORDANCE GO — autonomia fica no host). v1.4.2: bugfix
   `set_ttl` (ignorava `expires_at`). Matriz **412+2 / 428 / 349+2** (+21);
   hot test **158/0**; contrato MCP **1.4.3**.

✅ **v1.3.0 — DX release (2026-10-01)** — dores do usuário-IA: P0.1 retrieval
   default `semantic`/`hybrid` conforme a fonte de vetor (`semantic_ready`/
   `retrieval_default`); P0.3 `scope_dim_labels` estruturado + `scope_issues`;
   P0.2 `contract.json` (aliases `stable`/`deprecated`) + resource
   `nsgdb://contract`; P1.1 `docs-version-gate.sh` no CI; P1.2
   `cold_start.next_actions`; P1.3 `docs/negative-results.md`; P2.2
   deprecation policy. Matriz **410+2 / 426+1 / 347+1**; hot test **150/0**;
   contrato MCP **1.3.0**.

✅ **v1.2.1 — fork/merge de memória + otimizações medidas (2026-09-25)** —
   lote pós-v1.2.0 fechado: `promote_run` (seekdb item 1 — o MERGE do
   fork/merge por scope run, `MergeStrategy{Fail,Ours,Theirs}`);
   **delete O(1)** via três índices reversos (30k deletes @60k docs:
   265 s → 43 s, ~6×); **TickvFile buffered opt-in** (~23× no write) +
   `impl Storage for Box<dyn Storage>`; **Gap 0 do seekdb fechado**
   (`bench_concurrent`: P50 sub-ms, P99 é op-time, não lock-wait);
   **delta BQ rejeitado por medição** (`bench_long_db`: órfãos custam ~0).
   Contrato MCP **1.2.1** (40 aliases); matriz **370+1 / 416+1 / 307+1**;
   hot test **150/0**.

🔜 **seekdb item 2** — ver `docs/seekdb-analysis.md` pela ordem atualizada
   (delta BQ foi REJEITADO por medição; o achado real — delete O(N) — já
   foi fixado no v1.2.1).

✅ **v1.1.27 — aquisição Jev-Mem (2026-09-23)** — mapeamento mecanismo a
   mecanismo do arXiv 2609.23986 em `docs/jev-mem-adoption.md`: o core JÁ É o
   plano de dados System-One (RRF κ=60, adaptive stopping, ADD-only,
   relações multi-view, bi-temporalidade — e o ledger de negativos que o
   paper NÃO tem). `TypeScores` (ADR-0016) fecha o memory typing sobreposto.
   Gaps adquiríveis priorizados: `recall_candidates` com sinais decompostos
   (P0), decide em lote `𝒥(S,𝒬)` (P0/P1), stop enriquecido com
   contradição/evidência obrigatória (P1), budget por relação (P2 — só com
   multi-hop no core). O controlador aprendido fica SEMPRE host-side
   (doutrina: o core não decide).

✅ **v1.1.23 — revisão de documentação + fix do schema anunciado (2026-09-21)** —
   auditoria dos docs de raiz e `docs/`: versões paradas em `1.1.20`/`1.1.17`
   (README, VERSIONING, api, architecture, CLAUDE), números de matriz dois
   releases atrás, e **um bug de contrato real**: `health(view=index)` era
   servido pelo handler mas **não** aparecia no `enum` anunciado em
   `tools/list` — a feature existia e era indescobrível pelo modelo, que só lê o
   schema. Guard novo no hot test: o enum anunciado deve listar todo view
   servido. Sem mudança de formato e sem mudança de comportamento.

✅ **v1.1.22 — math consolidado + recall adaptativo (2026-09-21)** — release 2/3
   do plano. `src/math.rs` unifica `sqrt_f32`/`ln_f32`/`exp_f32` (movidos SEM
   tocar na aritmética; o ranking BM25 está congelado em teste, porque `ln_f32`
   entra no IDF e no TF) e a doc mentirosa do `ln_f32` (~1e-5 → **5.9e-2**
   medido) ficou verdadeira. `recall_adaptive` (ADR-0012) escala
   `1→4→8→16` só enquanto a fronteira do top-k for ambígua, com `RecallProbe`
   separando "store acabou" de "pool faminto" — opt-in, default intacto.
   **Veredito medido: o threshold default faz escalar quase sempre** (clusters
   densos: 44% a 338 candidatos/query vs 40% a ~160 do 16× fixo), então o que
   ficou entregue é o instrumento para o host decidir, não uma promessa.

✅ **v1.1.25 — `payload_type` honra a camada (2026-09-22)** — bug de consumidor
   achado USANDO o DB: a regra do `index_doc` (`len % 4 == 0`) rotulava prosa L3
   de tamanho múltiplo de 4 como `Embedding(len/4)`; agora só L4/L5 rendem
   vetor e a decisão (antes copiada em 4 call sites) é `payload_content_type`.
   Sem mudança de formato; contrato MCP **1.1.25** (valor de campo visível).

✅ **v1.1.24 — unificação de escopo + ledger de negativos (2026-09-22)** —
   release **3/3** do plano de melhorias (itens 4 e 7), o único pedaço que
   MUDOU comportamento — por isso por último e aberto com characterization
   test. **`ScopeDims` autoritativo** ([ADR-0013](docs/adr/0013-scope-dims-is-authoritative.md)):
   `set_scope` faz write-through nos dois campos, então os bytes persistidos em
   `sys/meta/` são canônicos (`scope == scope_dims.user` nos dois sentidos) —
   antes o desacordo morava no storage e só o decode de compat o escondia;
   `validate` §6 sinaliza meta divergente. **Ledger de negativos**
   ([ADR-0014](docs/adr/0014-negative-ledger.md)): side-table
   `sys/negative/` que lembra do que foi PROCURADO e não estava lá, com
   self-healing (achou ⇒ remove a ausência) e 4 aliases MCP. Sem mudança de
   formato; matriz **337+1 / 383+1 / 281+1**, hot test **110/0**.

🔜 **Index snapshot on `Sgdb::open` — §3, agora GATED EM DADOS** — hoje rebuild
   linear de ART/BQ/lexical. TickvFile já tem TKCK fast-mount; falta
   snapshot+delta dos índices derivados. **Design: [ADR-0009](docs/adr/0009-index-snapshot-auto-adapt.md)**.
   ✅ **v1.1.21 entregou o §4 (contrato de medição)**: `open_rebuild_ms_last` /
   `_max` / `opens` no `core` + `health`, e o custo medido em
   `BENCHMARKS.md` §Open cost (12 800 docs → 119 ms de rebuild = 76% do open).
   ✅ **v1.1.21 entregou o validador do §3**: o `index_fingerprint` do
   [ADR-0011](docs/adr/0011-derived-index-integrity-oracle.md) é exatamente o
   "validate" que o fast-mount precisava (`fp(mounted) == fp(rebuilt)`).
   O snapshot em si continua **não implementado por decisão**: construa o
   instrumento, e o threshold decide — não se paga codec novo + invalidação
   sobre um formato 100% funcional por um custo que só aparece no boot.

🔜 **Recall@k residual pós ADC-lite** — dual-path v1.1.17 sobe legado 22–35%
   → 24–40% @1–16×; ainda é filtro+rescore. ANN IVF/`HnswLite` já existem
   (v1.1.15); FAISS/HNSW externo continua 💤 (ADR-0002). Próximo salto =
   host-side / oversample / ANN, não deps no core.

✅ **Re-sync no neural-os-core — por SUBMODULE pinado (2026-10-21)** — o OS
   consome `crates/neural-sgdb` como submodule em **v1.4.5** (`16c0c29`), com
   `META_VERSION = 8` dos dois lados. O pin vive em `tools/sgdb_pin.toml` do OS
   e é verificado por `tools/check_sgdb_pin.py` (CI): gitlink, checkout limpo,
   versão, `META_VERSION` e `sha256` do codec. A junction/pull-tip + cópia
   gitignored que deixou o OS em 1.1.13/v6 foi aposentada. Ver
   [`docs/interop-os.md`](docs/interop-os.md) §"Pin do codec MDM1".

✅ **Ativação por contexto (v1.5.0, ADR-0020)** — trigger rules por caminho de
   arquivo: `curate op=set_trigger` grava `pattern` glob → `namespaces` (strings
   de entity) em side-table `sys/trigger/`, e `recall(path=)` resolve as regras
   do arquivo em foco (mesmo 1-hop de `recall_entities`; sem regra que case =
   vazio, nunca o pool global). Glob no core, zero-dep e `no_std`.

✅ **Aprendizado por trajetória (v1.5.0, ADR-0019)** — `remember_episodic`
   (trajetória verbatim) + `feedback` pelo DESFECHO real re-ponderam a memória
   que foi usada; medido em `examples/trajectory_learning.rs` (SR 50% → 100%).

## v1.x maintenance (2026-08-13 — ongoing)

✅ **v1.1.21 — integridade do índice derivado + medição de open (2026-09-21)**
   — release 1/3 do plano de melhorias (itens 1, 2, 3, 6 — aditivo).
   `index_fingerprint` (ADR-0011) com ids/órfãos/floats fora;
   `validate` §5 checa `corpus_mean` (counts exatos, somas com tolerância
   relativa); métricas `open_rebuild_ms_*`/`opens` (ADR-0009 §4);
   `ALIAS_SURFACE` (34 nomes) + `did_you_mean` no erro de tool desconhecida.
   **2 bugs de design pegos pelos próprios testes** (hashear `bq.len()` contava
   órfãos; corpo de teste com chave prefixo quebrava a regra 4 da ART).

✅ **v1.1.20 — null-scoping ScopeDims (2026-09-18)** — `allows_scope_filter`
   (global exige `dims.is_global()`); `recall_*_dims` pool unfiltered;
   consolidate herda dims; + harness isolation tests; MCP contract **1.1.20**;
   hot **100/0**; lib **292 / 338 / 244**.

✅ **v1.1.19 — ADR-0010 harness (2026-09-18)** — `commit_run` /
   `deprecate_run` / `mom/anti-pattern`; sem `MemoryState::Deprecated`; sem
   MDM1 v8. Docs: `docs/harness-prompts.md`.

✅ **v1.1.18 — telepathy 2-DB (2026-09-16)** — `examples/telepathy_two_db`
   (dois FileStorage + CRDT + reopen); verificado p2p; `p2p_telepathy`,
   `mesh_simulation`. Multi-agente: DB partilhado MCP ≠ telepatia; 2 ficheiros = p2p.

✅ **v1.1.17 — recall quality (2026-09-16)** — ADC-lite dual-path
   (`sign(q) ∪ sign(q−mean)`, `corpus_mean` / `bq_top_k_f32_dual`) +
   ranking state-first (`SCORE_TIE_MARGIN`); bitvecs/era/S1 intactos.
   recall@5 dual 24–40% (1×…16×).

✅ **v1.1.13 — docs Store/extensão (2026-08-21)** — track **estacionado**:
   não é gate de release; produto = agente via MCP. Ver non-goals abaixo.

✅ **v1.1.12 — Security hardening 11→1 ordem inversa de custo (2026-08-21)** — 11 remember_episodic docs, 10 lexical cap 1024, 9 `MemoryDoc::try_encode` com `MAX_KLEN`/`MAX_VLEN`, 8 `LocalEmbedder::new()->Result`, 7 `backfill_helper` sem `md/L4/md/L4/`, 6 `write_side_bytes` host-only, 5 MCP `-32601` já tinha, 4 `WasmStorage` validate, 3 `engine.put_inner` choke central, 2 `associate` valida `a`/`b`, 1 `merge_memories` via 3. Gates 243/289/195+1, hot 95/0.

✅ **v1.1.11 — Host governance + micro-ganhos core (2026-08-21)** — stable `v1.1.10` guardada como tag + bench baseline (`BENCH_STABLE_1.1.10.txt`); host: `host_scheduler` (expire/decay/consolidate/audit) + `backfill_helper` (L3→L4 re-embed) + `Storage::put_many`/`FileStorage::put_batch`; core MG1-4: `recall_weighted_full` select_nth, `lexical` dedup+search_fast, `hamming` inline. Gates 243/289/195+1, hot 95/0. Bench compare em `BENCH_COMPARE_1.1.10_vs_1.1.11.md`.

✅ **v1.1.10 — Cognitive metadata (2026-08-20)** — cinco itens de
   `docs/future-horizons.md` entregues com regressão cada: (1) decay de
   importância Ebbinghaus (`decay_importance`, estado `Decayed`),
   (2) consolidação por recorrência L2→L3 determinística
   (`consolidate_recurrences`, linhagem causal), (3) `recall_weighted_full`
   com breakdown de score (`Hit.score_breakdown`) + ponderação por
   confiança/fonte (trust p2p), (5) auditoria hash-chain `sys/audit/`
   (`audit_checkpoint`/`audit_verify`/`rollback_to` — tamper-evidence sem
   cripto, ADR-0006), (6) write-path hardening (`validate_written`).
   MCP `curate` ganhou as 5 ops (4 tools listadas permanecem). Matriz
   **243+1 / 289+1 / 195+1**, hot test **95/0**.

✅ **P0 — Hardening & tooling** (docs aligned to v1.0.0, clippy zero-warnings,
   CI gates, MCP paginate clamp, arbitration empty-scores fix, storage
   truncation sweep test, SAFETY comments on all unsafe sites, differential
   SIMD test).
✅ **P1 — Robustness** (wire encode safety, centralized limits, deterministic
   LCG property tests, honest benchmarks + `BENCHMARKS.md`, scan pagination +
   RAG size caps, ART prefix-key rejection).
✅ **P2-1 — CRDT convergence** in random topologies + conflict semantics
   documented (evidence is local; content converges).
✅ **P2-2 — Governance docs** (this file, `SECURITY.md`, `VERSIONING.md`,
   `MIGRATIONS.md`, `docs/adr/`).
✅ **P2-3 — Security-by-backend** (delivered 2026-08-13): the reference
   signed-transport flow (sign → envelope → verify → reject tampered/untrusted)
   is proven end-to-end in `trust.rs` via the existing `Signer`/`Transport`/
   `TrustStore`/`SignedEnvelope` seams — the core stays `no_std`-clean and
   crypto-free (ADR-0006); `ready()` replaced by `Sgdb::health()` (observable
   state) and `Sgdb::validate()` (aggregated integrity checks); MCP server
   exposes `health`/`validate` tools; `examples/signed_peer.rs` is the
   "where to plug Ed25519" runnable.
✅ **P2-4 — Post-P2 audit**: bughunt oracle #1–#11 re-run green; `src/
   wire_fuzz.rs` fuzzes all wire types com um harness LCG determinístico
   (na entrega eram 8: `MDR1`/`CFL1`/`MDLT`/`MSNP`/NMD1/MDM1/`SignedEnvelope`/
   `CrdtState`; hoje são **9**, com o `AUD1` do v1.1.10).
✅ **P2-5 — Layered multi-AI telepathy mesh** (delivered 2026-08-13): 8 agents
   in 5 cognitive layers on a directed mesh; an external AI writes at L1, each
   layer answers via its own recall, telepathy propagates L1→L5, and a deep
   layer recovers by semantic recall the exact memory that entered at L1 —
   `layered_ai_telepathy_mesh` test + `examples/mesh_simulation.rs`.
✅ **v1.1.2 — Guinea-pig plan** (guinea-pig user): `resolve_known_key`,
   `recall_weighted` por importância de DOC, `associate_checked`, trait
   `Embedder` + `DemoEmbedder`, `sqrt_f32` pub(crate). Hot test 49/49.
✅ **v1.1.3 — Co-author ergonomics** (S1–S5): recall LOUD em dim mismatch
   (`indexed_embedding_dims`), `examples/embedder_http.rs`, `get_texts_batch`,
   `BqFlatIndex::retain` + `reclaim_bq_orphans`, MCP recall lazy-paginado.
   Hot test 60/60.
✅ **v1.1.4 — Memory landscape** (itens 1–10): ADD-only contrato,
   `remember_episodic`/`feedback`/`diary`/`profile`/`expire_old`, scoping
   multi-agente (MDM1 v4), retrieval modes (semantic/lexical/hybrid),
   `recall_temporal`, entidades 1-hop (MDM1 v5). Hot test 90/0; MCP 23 tools.
✅ **v1.1.5 — Era guard (ADR-0007, write-side)**: `remember_semantic` fora da
   era → `Invalid`; `Sgdb::era_report()` (src/era.rs) + MCP `era_report`
   (tool 23). Hot test 81/0.
✅ **v1.1.6 — Hits TIPADOS p/ consumidor máquina** (itens 1–5): `src/ctype.rs`
   (ContentType/RecallPath), `Hit` + path/content_type/payload_type/score/
   matched_terms/validity/rel, projeção prosa só Text/Json/Code, seam de write
   `set_content_type` (MDM1 v6, declared wins), MCP `format=json` +
   `remember(type=)` + `rag_context rerank=/mode=`, `rag_context_reranked`
   (ancoragem lexical, `anchors=N`), `examples/two_ai_protocol.rs` (16/16).
   Hot test 90/0; matrix 229/181/275.
✅ **v1.1.8 — Agent doctrine + 4 MCP tools**: `docs/doctrine.md` seeded via
   `ensure_doctrine`; `tools/list` = remember/recall/health/curate (23 names
   remain `tools/call` aliases); `nsgdb://doctrine`.
✅ **v1.1.9 — Lexical-first (ADR-0008 Accepted)**: MCP default `mode=lexical`;
   `remember(text=)` without vector → L3 (`remember_text_with`); unset
   `NEURAL_SGDB_EMBEDDER` = none; `nsgdb://session`; `health(view=tensions)`.
   Launchers do not default `EMBEDDER=demo`. Hot test **84/0**.
🔜 **CI hardening** (remaining tail of P2-4): cross-target checks and an
   examples gate in `.github/workflows/ci.yml`.

## Medium-term

🔜 **Scalability signals, not architecture**:
- Incremental BQ maintenance (the flat index is append-only; compaction
  reclaims space — revisit only on benchmark evidence).
- Oversampling auto-tuning feedback loop (raise candidate pool on collision,
  lower `k`, never hard-fail).
- Benchmark-driven ART/batch improvements — no premature redesign.

### Auditoria dos projetos base (2026-09-24) — o que seguir, o que não

Os "projetos base" do crate não são dependências (regra zero-dep, ADR-0001)
— são PORTAS com proveniência explícita: TickvLite (`src/tickv.rs`), layout
NoProto-inspired do NMD1 (`src/memory_doc.rs`), ART de Leis 2013
(`src/art.rs`), sign-BQ/MIH (`src/bq.rs`). Auditoria do upstream em 2026-09:

- 🔜 **bq → RaBitQ (única atualização com ganho plausível, com critério de
  entrada)**: RaBitQ (Gao & Long, SIGMOD'24; Extended-RaBitQ 2024-25;
  adotado por LanceDB/Milvus/Elastic) dá estimador NÃO-biasado de distância
  sobre 1-bit + normalização/rotação — ataca exatamente o recall@k residual
  do filtro (medido: 24–40% com ADC-lite). ADERENTE porque é só matemática
  no `bq.rs` (zero-dep, `no_std`-safe com `math.rs`), o BQ flat existente
  não muda (estimador é um SEGUNDO caminho sobre os mesmos bits + escala
  por vetor) e o rescore FP32 final permanece. **Critério de entrada
  (ambos obrigatórios):**  (1) bench A/B contra o ADC-lite nos corpora do
  `bench.rs` (clusters densos + espalhado) mostrar recall@5 do filtro
  **≥ +10 pp**; (2) custo por query **≤ +10%**. Rotação/matriz precisa ser
  determinística por era (mesmo contrato de seeds do LCG). Caso não passe,
  registrado como avaliado-e-rejeitado-com-números.
  **VEREDITO MEDIDO (2026-09-24, protótipo `src/rabitq.rs` +
  `examples/bench_rabitq_ab.rs`): REJEITADO — falhou nos DOIS critérios.**
  No corpus de clusters densos, recall@5 RaBitQ 22–40/78–80% vs ADC-lite
  35–57/93% (Pior em TODOS os oversamples: −13 pp @ ov=1, −17 @ ov=4,
  −13..−15 @ ov=16); no espalhado, empate técnico (±1 pp). Custo: ~1.3
  ms/query vs 27–60 µs do ADC-lite (**~25–45× MAIS LENTO** — o estimador
  per-bit com clamp/branching não vetORIZA como o Hamming AVX2, e a
  reconstrução int8 por dim é O(d) em escalar). A correção de bias `proj`
  não mudou nada (±1 pp). Nota honesta: o protótipo NÃO inclui a rotação
  aleatória do paper (matriz de Householder por era) — parte do gap de
  recall pode vir daí; mas o gap de CUSTO (~25×) é estrutural no design
  escalar sem SIMD dedicado, e implementar kernel SIMD próprio viola o
  esforço/risco aceitável para o ganho incerto. Protótipo mantido em
  `src/rabitq.rs` com testes (3) para o registro; não integrado ao core.
  Reabrir somente com evidência de kernel SIMD barato (popcount-assisted
  int8) ou dataset onde sign-BQ comprovadamente degrada.
- ✅ **tickv → nada a portar, problema mapeado para o dono certo**: o
  TickvLite é do repo privado do OS (não há upstream público a seguir).
  O custo real medido é NOSSO: volume append-only domina o open com churn
  (~60 ms @ 101 docs no stress) — mesma família da paginação do snapshot
  IDX1 (teto `MAX_VLEN`, BENCHMARKS §Fast-mount). Acompanha esse item, não
  é "atualização do tickv".
- 💤 **noproto → deliberadamente NÃO seguir**: upstream congelado em 0.9.x
  (refactor 0.10 abandonado pelo autor). O NMD1 não é "noproto melhorado" —
  é layout próprio de 72B fixos pinado byte-exato com o OS (ADR-0004);
  portar features quebraria interop por zero ganho. A menção
  "NoProto-inspired" no doc comment é histórico, não dependência viva.
- 💤 **art → sem avanço aderente**: o que há de novo em 2025–26 (ALT-Index
  ICDE'25, PermART, ART concorrente com optimistic locking) ataca
  concorrência (somos single-writer), NVM e hot reads massivos — problemas
  que não temos (P50 200 ns, O(k), fora do gargalo). Regra vigente:
  "Benchmark-driven ART/batch improvements — no premature redesign".

🔜 **Distributed maturity**:
- Overlay routing / partial-mesh anti-entropy (currently edge-directed pull).
- Signed transport reference impl (see P2-3).
- Conflict resolution policy bundles (deterministic arbiters outside the
  core; the core never decides semantic truth).

🔜 **Agentic substrate (north star):**
  o produto é o agente **usando** o DB — duas passadas (gather evidence,
  depois remember), doutrina MCP (`nsgdb://doctrine` / `nsgdb://session`),
  hits tipados `format=json`, `examples/agent_protocol.rs` (23),
  `two_ai_protocol.rs` (16), `memory_arena_eval.rs`. Não hoarding.

🔜 **Cognitive surface** (all policy-pluggable, none inside the core):
- Real embedding backfill for L3→L4 consolidation (core never generates
  embeddings).
- Repetition/similarity-density consolidation **signals** (the mechanism —
  `consolidate_recurrences` por repetição EXATA — já existe em v1.1.10;
  densidade semântica é da camada).
- Reinforcement scheduling (`reinforce` exists; scheduling is the layer's
  job; `decay_importance` v1.1.10 usa `last_reinforced`).

## Documentation / interop

✅ Architecture docs aligned to v1.1.9 (`docs/architecture/`), API contract
   (`docs/api.md`), implementation status (`docs/implementation-status.md`),
   arXiv preprint draft (`docs/paper/`).
✅ **Host connectors (claw)** — `connectors/`: Hermes MemoryProvider + shared
   Python MCP client + contract tests 4/4; OpenClaw TS skeleton. Outside crate
   SemVer (see `VERSIONING.md`). Next: wire OpenClaw Node MCP transport in host
   checkout; optional HTTP/UDS single-writer broker.
🔜 True bidirectional format test with the OS's own reader — blocked on
   `neural-os-core` publishing its TickvLite reader as a crate.

## Deliberate non-goals (💤 — do not propose without a written ADR)

- **No FAISS/HNSW/external vector index** — BQ + FP32 rescore is the design
  (ADR-0002); revisit only on benchmark evidence.
- **No crypto in the core** — transport seam + `SignedEnvelope` (ADR-0006).
- **No LLM in the core** — arbitration/lifecycle are policy consumers.
- **No global engine statics** — seams, not globals (clock/SIMD/log).
- **No dependency on `std`** — `no_std` is a contract.
- **No silent format reinterpretation** — formats are byte-contracts
  (ADR-0004), side-tables are the extension mechanism.
- **No prefix keys in the ART** — rejected at the API boundary (ADR-0005).
- **No Chrome Web Store / browser auto-capture as product** — `extension/`
  is parked (stub). Agents speak MCP; the core does not scrape tabs.
## v1.7.0 — Resolucao real, foco/atencao (EXPERIMENTAL) e performance medida (SHIPPED 2026-11-27)

✅ **Cadeia de resolucao de verdade**
   - Layout `sys/resolution/<memory_id>/<tick:016x>` (append-only, ordem
     lexicografica = cronologica); `storage_key()` inclui o tick
   - Produtor no `put_inner` (**L4/L5**; L0-L3 fora por medicao >5% no write)
   - `changes_since(include_resolution=true)` -> `resolutions[]` no MESMO
     stream por tick; default byte-identico a 1.6.2
   - `resolution_chain` le a storage (antes varria a ART e devolvia vazio)

✅ **Foco/atencao — EXPERIMENTAL**
   - `curate op=set_attention|ack_attention|attention`, `health(view=attention)`,
     `remember.attention*`, side-table `ATN1`, estado derivado
   - Teste pina: **recall nao muda de ordem** ao marcar
   - Rubrica + eval + criterio de graduacao/remocao:
     `docs/attention-experimental.md`, `examples/attention_eval.rs`

✅ **Performance medida** (`examples/bench_hotpaths.rs`, `docs/BENCHMARKS.md`)
   - P1 `Storage::scan_prefix_visit`: varredura do rebuild 7-13x
   - P2 rebuild: um `clock.entries()`, sem temporarios
   - P3 `LexicalIndex` reverso `doc->termos` (remove O(termos))
   - P4 BQ dual numa passada (`top_k_pair`) — ganho modesto, reportado
   - P5 IDX2: **nao flipado** (sem evidencia >=2x) — resultado negativo

✅ **Recall adaptativo exposto** (`adaptive=true`, `adaptive_max_oversample`,
   echo `oversample_used/escalations/boundary_decisive`; default off)

🔜 **1.8.0**: `nsgdb-hook` (fase 6), delete replicado, transporte autenticado,
   P4 com corpus real, graduacao da atencao (promover ou remover com numero)

## v1.6.0 — Append-Evolution & Chain-of-Truth Release (SHIPPED 2026-11-24)

✅ **ResolutionRecord struct with TMB2 encode/decode — Phase 4 innovation**
   - `new()`, `encode()`, `decode()`, `latest_tick()`, `storage_key()`
   - 4 unit tests verified passing
   - no_std compatible

🔜 **Auto-resolution on put_inner** — When concurrent knowledge for same key,
   auto-create ResolutionRecord in `sys/resolution/<memory_id>`
   (**status 1.6.2:** a função existe — `Engine::create_resolution_record_if_concurrent`
   — mas é `#[allow(dead_code)]` e NÃO tem call site; hoje só `resolution_chain`
   lê `sys/resolution/`)
   - Policy: highest tick wins; record lost_votes and reason
   - Maintain backward compat: `sys/deltomb/` still works

🔜 **ResolutionRecord in changes_since** — Optional inclusion of resolution
   chain entries in incremental feed
   - New `include_resolution: bool` parameter on changes_since
   - Returns `(ChangeEntry + optional ResolutionEntry)` per key
   - **Status 1.6.2:** `include_resolution` NÃO existe no código; o feed
     continua sem entradas de resolução

✅ **Sgdb::resolution_chain(key)** — Query full evolution history
   - Returns `(latest_tick, Vec<ResolutionRecord>)` for a given memory_id
   - Useful for analysis, not hot path

✅ **Embedding dimension validation** — `MemoryDoc::try_encode()` validates
   payload dimensions when `content_type = Embedding`

🔜 **Adaptive recall default** — When `embedding=` provided, use adaptive
   recall (start 1×, scale to max_oversample only when frontier ambiguous)
   - **Status 1.6.2:** continua opt-in — `embedding=` NÃO ativa o
     `recall_adaptive` por default

✅ **Backward compatibility** — v1.5.12 contract fully preserved
   - All existing tools/aliases unchanged
   - ResolutionRecord is opt-in via `sys/resolution/` namespace
   - `changes_since` defaults unchanged (no resolution entries by default)

✅ **All gates pass** — lib 468/p2p 484/no_std 396/multi_agent 21/hot_test 230/
   bare_metal clean/clippy clean/gen_mcp_surface clean/docs_version_gate clean

## Next (beyond v1.6.0)
- Delete replication design with versioned tombstones
- Full transport authentication (ADR-0006, host-side)
- RaBitQ integration (reopen with SIMD kernel evidence)
