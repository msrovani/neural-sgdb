# neural-sgdb — Implementation Status

> **Current snapshot (2026-12-29, v1.8.6 - embedder HTTP real (PR #2: timeouts, teto de 1 MiB, `model_id` da era, bridge Ollama) e itens pós-release: broker com teto de 32 peers/`peers` no `.broker`/reconexão do proxy, `--doctor`/`--status`, herança de atenção no `supersede`, escopo opt-in por cwd e manutenção opt-in no dono; mantem o broker local entre instancias MCP no mesmo DB e o recheck de usabilidade do agente IDE (`decide` shape, `recall` 0 hits com `hint`+`scopes_with_memory`, `memory://{layer}/{key}`, L4/L5 companion), hot test 258/0; mantem a auditoria D-3/D-5 e o MCP moderno (`ttlMs`/`cacheScope`) da linha anterior (30 itens aprovados: contratos MCP
> aditivos (`decide question=`, `recall hits[]` sempre, hints de zero-hit, era
> nomeado, `--version`), gates novos (ci-yml, live-numbers, tokenizer,
> audit-divergence), lexical sem clone por posting, snapshot AUTO; mantem a
> auditoria triade da 1.7.8 e a higiene de gate do remote).** Capability matrix vs the shipped
> codebase. For the public contract see [`docs/api.md`](api.md); for architecture
> narrative see [`docs/architecture/README.md`](architecture/README.md).
> v1.4.3 = DX release (P0.1 semantic-on with a real embedder; P0.3 structured
> `scope_dim_labels` + `scope_issues`; P0.2 `contract.json` + alias
> classification + `nsgdb://contract`; P1.1 docs gate; P1.2 cold-start
> `next_actions`; P1.3 `docs/negative-results.md`; P2.2 deprecation policy).
> v1.5.0 = ativação por contexto (trigger rules por caminho de arquivo,
> `recall(path=)`, ADR-0020) + aprendizado por trajetória (`remember_episodic` +
> `feedback`, ADR-0019).
> v1.5.6 = o que o uso real apontou: `recall(path=)` honra escopo, envelope
> único de erro nas recusas de `path`, gate de build do hot test (pin derivado de
> `CARGO_PKG_VERSION` + mtime), `DEFAULT_SCOPE` consistente (`decide` filtra no
> recall, não depois) e `recall(all_scopes=true)` — cold-start em 1 chamada.

## Status labels

| Label | Meaning |
|---|---|
| **IMPLEMENTED** | Shipped, exercised by tests, in the public API. |
| **PARTIAL** | Core exists; a stated requirement remains open. |
| **EXPERIMENTAL** | Works but demo-grade / not production-safe. |
| **REMAINING** | Honest gap on the roadmap — not a bug. |

## Verification matrix (current)

| Check | Command | Result |
|---|---|---|
| Default tests | `cargo test --lib` | **541** (+2 doc-tests) |
| P2P tests | `cargo test --features p2p --lib` | **557** |
| no_std tests | `cargo test --no-default-features --lib` | **453** |
| Multi-agent integration | `cargo test --test multi_agent` | **21** (também no gate no_std) |
| no_std target | `cargo check --no-default-features --target x86_64-unknown-none` | **ok** |
| Hot test (MCP) | `cargo run --release --example mcp_client` | **258/0 exit 0** |
| AI-user sim | `cargo run --release --example agent_sim` | loop real, scope isolado |
| Machine protocol | `cargo run --release --example two_ai_protocol` | **16/16 exit 0** |
| Agent protocol | `cargo run --release --example agent_protocol` | **25/25 exit 0** |
| Claw sandbox | `scripts/claw-sandbox.ps1` (host-side, MCP) | **25/25 exit 0** |
| Clippy / doc gates | `-D warnings` | green |
| Benchmark público (v1.5.7) | IMPLEMENTED | `examples/longmemeval.rs` + `scripts/bench-longmemeval.sh`: LongMemEval-S, 500 perguntas, hit@5 **0.956** component / **0.950** pipeline (lexical), sha256 pinado |
| Gate total numa passada | `bash scripts/gate-all.sh check` | matriz em `docs/generated/gate-matrix.json` (lib/p2p/no_std/multi_agent/**adversarial**/release/**storage_fuzz**/hot/bare-metal/**host_wasm32**/clippy/surface/docs/**ci-yml**/**live-numbers** = **15** gates) |
| Formatação | `cargo fmt --all -- --check` | gate no CI e no `release-gate.sh` (árvore formatada no commit isolado da pós-pull) |
| Campanha adversarial | `cargo test --test adversarial` | **14** testes (13 default + 1 `p2p`); entra na matriz desde pós-pull |

## Capability matrix

| Capability | State | Evidence |
|---|---|---|
| MemoryDoc NMD1 | IMPLEMENTED | `src/memory_doc.rs`, golden tests |
| Trigger rules por caminho (ADR-0020, v1.5.0) | IMPLEMENTED | `src/trigger.rs` (`TRG1`, value codec); glob no_std zero-dep (`*` sem `/`, `**` atravessa, `?` um char); `set_trigger`/`forget_trigger`/`trigger_rules`/`triggers_for_path`/`namespaces_for_path`/`recall_for_path`; side-table `sys/trigger/` (não é wire type); ordem determinística + matching + persistência no reopen (2 testes de lib) + fase própria no hot test |
| Escopo na ativação por caminho (v1.5.6) | IMPLEMENTED | `Sgdb::recall_for_path_scoped`/`_dims`; MCP resolve `scope`/dims e ecoa `scope`+`scope_dims`+`filter_applied`; teste de lib com mutação provada (`Some(scope)`→`None` falha); sonda MCP: `proj/x`→1 hit, `proj/y`→1 hit, default vazio→0 |
| Cold-start em 1 chamada (v1.5.6) | IMPLEMENTED | `recall(all_scopes=true, query)` percorre `scope_probes().legacy` + `scope_dim_descriptors()` com `recall_lexical_scoped`/`recall_lexical_dims`, dedupe por key, anota o scope de cada hit; banco real: 10 hits em 10 escopos varridos numa chamada (antes: 1 chamada por probe no `next_actions`) |
| Aprendizado por trajetória (ADR-0019, v1.5.0) | IMPLEMENTED | `examples/trajectory_learning.rs` — `remember_episodic` (trajetória verbatim) + `feedback` (contraste nos dois sentidos); Config A SR 50% vs Config B 100%, sessão 2 acerta desde a 1ª tarefa; determinístico |
| MDM1 v8 side-table meta (corrente) | IMPLEMENTED | v1–v8 decodificam com migração explícita: `scope` [v4], `entities` [v5], `content_type` [v6], `scope_dims`+`model_id` [v7], `authority` [v8]; mapa autoritativo em `MIGRATIONS.md` §"MDM1 — evolução dos campos" |
| MDM1 v7 scope_dims+model_id (v1.1.14) | IMPLEMENTED | `ScopeDims{user,agent,app,run}`, `model_id`, `mixed_models` verdict |
| Harness commit_run (ADR-0010, v1.1.19) | IMPLEMENTED | `src/harness.rs`: `commit_run`/`deprecate_run`/`consolidate_recurrences_scoped`/`remember_episodic_scoped`; MCP `curate` ops; `mom/anti-pattern` |
| Fork/merge de memória (v1.2.1, seekdb item 1) | IMPLEMENTED | `promote_run` + `MergeStrategy` (Fail/Ours/Theirs): promove memórias ativas do run (sandbox) ao escopo base; dedup sem version bump; keys `<run>/<base>`; MCP `curate op=promote_run` + `remember(key=)` |
| Delete O(1) — reversos (v1.2.1, bench_delete_cost) | IMPLEMENTED | `sk_clocks` + `sk_ids` + `remove_entities_exact` (3 scans O(N) eliminados do delete); 30k deletes @ 60k docs 265s→43s; teste de invariante+mutação |
| Null-scoping ScopeDims (v1.1.20) | IMPLEMENTED | `allows_scope_filter`; `recall_*_dims` pool; consolidate herda dims; 14 harness tests |
| ScopeDims autoritativo (ADR-0013, v1.1.24) | IMPLEMENTED | `set_scope` write-through (`scope == scope_dims.user`); `validate` §6 sinaliza divergência; characterization test com o "antes" no cabeçalho |
| Ledger de negativos (ADR-0014, v1.1.24) | IMPLEMENTED | `src/negative.rs` (`NDG1`), `sys/negative/`; `note_absence`/`forget_absence`/`recall_absences`/`recall_with_ledger` (self-healing)/`prune_absences`; 4 aliases MCP com JSON próprio |
| Descoberta de escopo + anunciado == servido (ADR-0015, v1.1.26) | IMPLEMENTED | `scan_scope_metas` (global = `scope==""` **e** dims globais), `scope_probes{legacy,dims_only}`, `ScopeDims::label()`; `nsgdb://session` publica `scopes_to_probe_dims`; `recall` honra `scope_user/agent/app/run` (hybrid/temporal RECUSAM em voz alta); `scope`+dims na escrita preserva `scope == dims.user`; 3 testes de lib (1 com mutação provada) + 9 asserções no hot test |
| `payload_type` por camada (v1.1.25) | IMPLEMENTED | `ctype::payload_content_type`/`key_carries_embedding`; `Embedding(dim)` só p/ L4/L5 (antes, prosa com `len % 4 == 0` saía como `Embedding(len/4)`); teste c/ mutação provada |
| Hybrid RRF + rerank seam (v1.1.14) | IMPLEMENTED | `recall_hybrid_rrf`, `Reranker`, `recall_reranked` |
| Local embedder crate (v1.1.14) | IMPLEMENTED | `nsgdb-embed` 384d, `LOCAL_MODEL_ID` |
| Onda 3 da auditoria (2026-12-05) | IMPLEMENTED | A-11 teto de recovery (`n/16+1024`; 1 MiB forjado 86,4→30,3 ms); A-17 `BqFlatIndex::from_parts` validado + getters; A-18 cota de linha como saldo; A-19 `k=0` tipado + fallback hamming normalizado; A-20/D-2 `rabitq` vira feature (279 linhas fora do default) + docs vencidos em `docs/archive/`; D-1 `SnapshotStorage` = `InMemory` (~90→56 linhas); D-4 teste de streaming do rebuild; D-6 `corpus_add(sign)`. **D-3/D-5 implementados (2026-12-06):** TickvFile map→offsets on-demand (`read_value_at`); LexicalIndex term interning + postings por term_id. **Adiados:** D-7, D-8 |
| Features host: gate vs remoção (A-15/A-20, 2026-12-05) | DECIDED | `nsgdb-wasm --features wasm` **entrou no gate** (`host_wasm32`, `wasm32-unknown-unknown`, 10,5s); `nsgdb-embed --features candle` **removida** (compilava em 1m40 mas `try_candle_embed` devolvia `Err` sempre — nenhuma API de candle chamada); matriz 14 → 15 |
| TTL per-key + GC (v1.1.15) | IMPLEMENTED | `sys/ttl/`, `expire_ttl`, `GcConfig/collect_garbage` |
| Temporal event timeline (v1.1.15) | IMPLEMENTED | `sys/event/`, `set_event/close_event/recall_timeline` |
| ANN IVF-Flat + HNSW-lite (v1.1.15) | IMPLEMENTED | `src/ann.rs`, `recall_ann_ivf`, no_std zero-dep |
| Snapshot/WASM seam (v1.1.15) | IMPLEMENTED | `SnapshotStorage`, `src/wasm_storage.rs`, `examples/wasm_backend.rs` |
| L0–L7 layers | IMPLEMENTED | `MemoryLayer`, layer-aware merge policy |
| L6 associative memory | IMPLEMENTED | `sys/rel/`, `associate`/`related_to`/… |
| MemoryState lifecycle | IMPLEMENTED | `sys/state/`, active-only recall default |
| Temporal validity | IMPLEMENTED | `sys/validity/`, `recall_temporal`, `expire_old` |
| Dynamic VectorClock | IMPLEMENTED | 8-node + overflow; NMD1 72B unchanged |
| Provenance / identity | IMPLEMENTED | `memory_id`, `Hit.provenance`, MDM1 |
| ART index | IMPLEMENTED | prefix guard, rebuild, delete reclaim |
| BQ + FP32 recall | IMPLEMENTED | oversample, heap, MihIndex, era guard |
| ADC-lite dual-path (v1.1.17) | IMPLEMENTED | `corpus_mean`, `bq_top_k_f32_dual`, `sign(q−mean)`; state-first ties |
| Lexical BM25 | IMPLEMENTED | L2/L3, matched_terms, scoped |
| Entity 1-hop recall | IMPLEMENTED | `entity_index`, exact string match |
| Multi-hop graph (v1.4.3, F2 GO) | IMPLEMENTED | `Sgdb::recall_graph` (BFS sobre `related_to`), `RecallPath::Graph`, `dist`=profundidade |
| Provenance tie-break (v1.4.3, F1v2 GO) | IMPLEMENTED | `Sgdb::recall_provenance_tiebreak` (2 estágios, tie-margin, trust) |
| Typed hits (v1.1.6) | IMPLEMENTED | `ContentType`, `RecallPath`, MCP json |
| Scoping multi-agent | IMPLEMENTED | MDM1 v4, scoped recall variants |
| Storage trait + backends | IMPLEMENTED | InMemory, FileStorage, TickvFile |
| Durability levels | IMPLEMENTED | `Durability` enum, `sync_durable` |
| CRDT + record replication | IMPLEMENTED | MDR1, MDLT, anti-entropy (p2p) |
| Conflict model | IMPLEMENTED | CFL1, resolve/dismiss |
| MemoryLifecycle tick | IMPLEMENTED | promote/decay/archive deterministic |
| Cognitive API | IMPLEMENTED | reinforce, supersede, explain, merge, … |
| Ebbinghaus decay (v1.1.10) | IMPLEMENTED | `decay_importance`, state `Decayed`, idempotent per `now` |
| Recurrence consolidation (v1.1.10) | IMPLEMENTED | `consolidate_recurrences`, deterministic L3, lineage |
| Derived-index oracle (v1.1.21) | IMPLEMENTED | ADR-0011: `index_fingerprint` (`fp(open)==fp(rebuild)`), `health(view=index)`; ids/órfãos/floats fora |
| `corpus_mean` invariant (v1.1.21) | IMPLEMENTED | `validate` §5: counts exatos + somas com tolerância relativa `1e-9` |
| Open cost metrics (v1.1.21) | IMPLEMENTED | ADR-0009 §4: `open_rebuild_ms_last`/`_max`/`opens` no core, health e bench |
| MCP alias surface (v1.1.21) | IMPLEMENTED | `ALIAS_SURFACE` (40) + `did_you_mean` no erro de tool desconhecida |
| Consolidated math (v1.1.22) | IMPLEMENTED | `src/math.rs`: `sqrt_f32`/`ln_f32`/`exp_f32` movidos sem tocar a aritmética; ranking BM25 congelado por teste; doc do `ln_f32` corrigida (~1e-5 → **5.9e-2** medido) |
| Adaptive recall (v1.1.22) | EXPERIMENTAL | ADR-0012: `recall_adaptive` + `AdaptiveRecall` + `RecallProbe`; opt-in, default intacto. **O bench mostra que o threshold default escala quase sempre** — o valor é o instrumento, não um ganho medido |
| Score breakdown (v1.1.10) | IMPLEMENTED | `recall_weighted_full`, `Hit.score_breakdown`, trust weights |
| Audit hash-chain (v1.1.10) | IMPLEMENTED | `sys/audit/` (AUD1), `audit_verify`, `rollback_to` |
| Audit hash-chain — seam de hasher (v1.4.4) | IMPLEMENTED | `audit::Hasher` (`Fnv1a64`/`Sha256Trunc`) + `set_audit_hasher`; SHA-256 `no_std` zero-dep; **wire AUD1 intocado**; 64 bits NAO e assinatura (ADR-0006) |
| Erro machine-readable no wire (v1.4.4) | IMPLEMENTED | `error.code` (`storage`/`corrupt`/`key_rejected`/`not_found`) + `retryable`; `data.code` nos erros JSON-RPC |
| Superficie MCP do lote s413 (v1.4.4) | IMPLEMENTED | `remember(author/layer/index_key)`; `curate op=forget_purge/audit_resolve/audit_trail/export_delta/set_authority`; `conflicts(open_only,limit)` |
| Seam de capacidade do storage (v1.4.4) | IMPLEMENTED | `Storage::capacity_bytes()`/`used_bytes()` (default `None`), `Sgdb::storage_capacity()`, `validate` §7 |
| Honestidade do recall (v1.4.4) | IMPLEMENTED | `Sgdb::recall_degraded_reason()` → `bq_unmounted`/`mixed_eras`; `health.recall_degraded` |
| Authority HITL (v1.4.4) | IMPLEMENTED | `Sgdb::set_authority`/`authority_of` (MDM1 v8); MCP `curate op=set_authority` |
| Write-path hardening (v1.1.10) | IMPLEMENTED | `validate_written` on all write seams |
| Tie margin per-instance (unreleased, fix 8.1) | IMPLEMENTED | `tie_margin` moved off the process-global `static` into `Sgdb`; `set_tie_margin(&mut self)`; 2-DB isolation test (mutation-proven) |
| Delete/invariant properties (unreleased, P1) | IMPLEMENTED | delete clears rel/entity/lexical + `validate` stays clean; export→import preserves `memory_id`/entities (mutation-proven vs dangling edge) |
| Byte-identical mesh convergence (unreleased, P2) | IMPLEMENTED | partitioned independent writes converge to identical `MemoryRecord` bytes per key; record-level duplicate → `Duplicate` |
| Delete propagation | REMAINING | physical delete does NOT replicate — rejoin re-adopts the peer copy; state/validity DO travel (see Doc 04 §7) |
| Cross-mode scope sweep (unreleased, P3) | IMPLEMENTED | semantic/lexical/entities scoped recalls agree on membership; `recall_weighted_full` documented global-pool (isolate-then-weigh) |
| Backend parity (v1.4.7, P1) | IMPLEMENTED | delete/invariant properties on FileStorage + TickvFile across reopen/remount |
| `validate` §8 relations (v1.4.7, P1) | IMPLEMENTED | `sys/rel/` structural check (malformed key/encoding, ART parity); ghost endpoints stay silent by design |
| Mesh fault-injection essay (v1.4.7, P2) | IMPLEMENTED | 3-node partition/dup/Stale/author-restart with full-state compare; amnesiac-author restart NOT supported (Doc 04 §7) |
| Host scheduler (v1.1.11) | IMPLEMENTED | `examples/host_scheduler.rs` (expire/decay/consolidate/audit) |
| Backfill helper (v1.1.11) | IMPLEMENTED | `examples/backfill_helper.rs` (L3→L4 re-embed + rebuild) |
| Storage batch (v1.1.11) | IMPLEMENTED | `Storage::put_many` + `FileStorage::put_batch` (1 write por remember_exchange) |
| Lexical fast (v1.1.11) | IMPLEMENTED | `LexicalIndex::search_fast` (dedup, sem matched_terms) |
| Recall heap (v1.1.11) | IMPLEMENTED | `recall_weighted_full` select_nth_unstable |
| Arbitration policy seam | IMPLEMENTED | `ArbitrationPolicy`, no LLM in core |
| Embedder seam | IMPLEMENTED | trait + DemoEmbedder + HTTP example |
| MCP server | IMPLEMENTED | 5 tools (+ 40 aliases `stable`/`deprecated`), `contract.json` + `nsgdb://contract`, default lexical/hybrid/semantic por fonte de vetor (v1.4.3), `nsgdb://session` |
| Host connectors (claw) | PARTIAL | `connectors/`: Hermes provider + MCP client + 4/4 contract tests; OpenClaw TS skeleton (wire into host checkout next) |
| Signed transport seam | IMPLEMENTED | `SignedEnvelope`, `signed_peer` example |
| UdpTransport | EXPERIMENTAL | unauthenticated demo |
| Overlay mesh routing | REMAINING | edge-directed pull today |
| Production crypto transport | REMAINING | seam only (ADR-0006) |
| Residual BQ / sharding | REMAINING | benchmark-driven, not scheduled |
| Relation inference | REMAINING | deliberate non-goal |
| Automatic lifecycle scheduler | PARTIAL | core explicit `tick()` only; host `host_scheduler.rs` (v1.1.11) automates expire/decay/consolidate/audit; v1.1.15 adds `collect_garbage` (TTL+GC) |
| State-driven retention GC | IMPLEMENTED | v1.1.15 `GcConfig/collect_garbage` (Decayed/Archived + TTL); compaction reclaims tombstones |

## Subsystem notes

### Memory model
NMD1 byte-identical to neural-os-core. All v0.6–v1.1.10 metadata in side-tables
(ADR-0003). Pre-v0.6 records decode with safe defaults (`scope=""`, empty
entities, `content_type=None`).

### Retrieval
Three paths (semantic / lexical / entities) + hybrid + temporal + weighted +
scoped. Hits typed for machine consumers; prose projection only Text/Json/Code.
BQ append-only with orphan reclaim on delete.

### Storage
CRC append-log, crash recovery, TickvFile TKCK fast-mount, compaction. Indexes
derived — rebuild on open.

### CRDT (feature `p2p`)
Full `MemoryRecord` replication, merge policy per layer, conflict preservation,
mesh harness tests. `node_versions` gossip may not converge in directed
topologies; **content** does.

### MCP
5 tools (`remember`/`recall`/`health`/`curate`/`decide`); 40 legacy names as
`tools/call` aliases — `stable`/`deprecated` em `contract.json` (resource
`nsgdb://contract`). Default recall: **lexical** sem vetor; **hybrid** com
embedder de host REAL; **semantic** com `embedding=` (v1.4.3). Unset
`NEURAL_SGDB_EMBEDDER` = none (`=demo` explicit only). `remember(text=)`
without vector → L3. Resources `nsgdb://doctrine` + `nsgdb://session`.
`health(view=tensions|staleness|era)`. Harness ADR-0010:
`curate(op=commit_run|deprecate_run)`. Fast-mount IDX1 (ADR-0009 §3,
v1.1.29) paginado IDX2 (v1.2.0, teto 16 MiB): seam
`NEURAL_SGDB_INDEX_SNAPSHOT=off|auto|always` (default off); persist no
`curate op=audit_checkpoint` + auto-persist metrics-gated (§5: writes ≥
MAX(8, open_rebuild_ms_last)). Batch write `memories[]` + dedup
`if_exists` + decide inline + recall `max_payload_bytes` + stale_candidates
report no tensions (v1.2.0). Fork/merge: `curate op=promote_run`
(`merge_strategy=fail|ours|theirs`) + `remember(key=)` (v1.2.1). Consumer
triage batch (v1.2.2): put_operational/forget_purge/audit_resolve/index_key
+ MDM1 v8 authority. DX release (v1.4.3): semantic default with a real embedder
+ `contract.json` / `nsgdb://contract` + structured `scope_dim_labels`.
**Previous contract**: o lote do s413 chegou ao *schema* (`remember
author/layer/index_key`, `curate forget_purge|audit_resolve|audit_trail/
export_delta|set_authority`, `error.code`), + `explain full=true` e
`recall(mode=causal)`, seam `Storage::capacity_*`, seam de hash da audit chain
(SHA-256 `no_std`, wire AUD1 intocado).
**Contract 1.5.0**: une as duas entregas anteriores — a triagem do consumidor
#2 (publicada na v1.4.6: `supersede` ATÔMICO com `structuredContent
{old,new,state}`, `remember(key=)` recusa prefixo `md/`, recall family SEMPRE
`structuredContent` + `truncated`/`nextCursor` + `[]` no vazio de
`format=json`, `curate(op=hygiene)` READ-ONLY) e a ativação por contexto
(v1.5.0: `curate op=set_trigger|forget_trigger|triggers` + `recall(path=)` — o
arquivo em foco ativa namespaces, mesmas strings de entity, sem varrer a base
a cada prompt). `author=system` em L4/L5 não perde mais o texto (companion
`/L2/`) nem dropa scope/entities/type/index_key em silêncio — a escrita
operacional é `Sgdb::remember_operational` (outcome = o que foi GRAVADO) e o
era guard vale nos dois caminhos. A convenção de aprendizado por trajetória
(ADR-0019) é exemplo determinista, não primitivo novo.
MCP contract corrente = **1.8.6**.
> v1.7.0 = cadeia de resolucao REAL (`sys/resolution/<id>/<tick>`, produtor em L4/L5,
> `changes_since(include_resolution=true)`) + **foco/atencao EXPERIMENTAL** (side-table
> `ATN1`, rubrica e criterio de remocao em `docs/attention-experimental.md`) +
> performance medida (`docs/BENCHMARKS.md`).
> v1.7.1 (Onda 2, em arvore) = limites de entrada/saida no MCP (linha de 8 MiB,
> `k` clampado a 1.000 com `clamped` ecoado, paginacao de `export_delta`/
> `audit_trail`/`conflicts`), glob de trigger em DP (exponencial -> ~1,5 µs),
> lock do DB pelo SO (`File::try_lock`, sem heuristica de PID), contador
> portatil para alvos 32-bit e storage que nao relê payloads no `open`.
> Negados com medicao: ART recursiva (stack) e split de `sgdb.rs` (refactor sem
> ganho) — ver o tracker.
> A release de Onda 3 = lexical em **Okapi BM25** (k1=1.2, b=0.75, IDF Lucene,
> avgdl incremental; `search`/`search_fast` num scorer so), audit chain com
> **marca de cauda** + verificacao ancorada (`tail_truncated`/`anchor_ok`,
> `audit_verify_anchored`, MCP `expected_head`), harness de crash-consistency
> permanente (`tests/fault_injection.rs`, 6 testes) e prospa alinhada ao storage
> (snapshot/BQ, `FileStorage::compact`, lock `<db>.lock`). **Negados com medicao**:
> ANN+rerank (recall@10 satura em 40%, ver `docs/negative-results.md`) e
> Miri/ASan/fuzz (toolchain ausente no host — step nao verificado seria gate falso).

### Host connectors
`connectors/` is host-side (not crate SemVer). Hermes `MemoryProvider` is
executable against current `mcp_server` (5 tools, lexical/hybrid/semantic default, scoped, lockfile).
OpenClaw adapter is a documented skeleton pending Node MCP transport.
Contract: `python -m unittest discover -s connectors/tests -v`. Keep adapter
notes in sync with `MCP_CONTRACT_VERSION` (not frozen at 1.1.9).

## Compatibility constraints

1. **NMD1 / TKLV / TKCK** — byte contracts; golden tests pin layout.
2. **no_std core** — verified on `x86_64-unknown-none`.
3. **Zero lib dependencies** — only `alloc`/`std`.
4. **Additive API** — v1.1.x features do not break v1.0 signatures.

## Rastreabilidade por subsistema (revisão 2026-10-10, v1.4.6 — item 8.3/P0)

Cada linha liga contrato → código exportado → testes → docs. Estado segue os
rótulos acima; "histórico" = número de versão de subsistema inalterado (não é
drift — drift é número de *release* em doc vivo, pego pelo docs-version-gate).

| Subsistema | Contrato | Código exportado | Testes | Docs | Estado |
|---|---|---|---|---|---|
| Modelo L0–L7 + transição | `docs/api.md`, Doc 01 | `MemoryLayer`, `lifecycle::tick`, `consolidate_recurrences` | lifecycle tests, `memory_arena_eval` 3/3 | Doc 01/02, ADR-0010 | IMPLEMENTED |
| Identidade/proveniência | `docs/api.md` §Lib, Doc 01 | `memory_id`, `Hit.provenance`, MDM1 v8 (`authority`) | `export_import_roundtrip_preserves_identity…`, authority tests | Doc 01, `MIGRATIONS.md` | IMPLEMENTED |
| Escopo multi-agente | `recall(scope=/dims)` schema, Doc 01 | `ScopeDims`, `ScopeFilter`, `*_scoped(_dims)` | `scoped_paths_agree_on_isolation…`, blind-spot regressions | ADR-0013/0015 | IMPLEMENTED |
| Retrieval (BQ/lexical/entities/weighted) | `recall(mode=)` schema | `recall*`, `recall_adaptive`, `recall_weighted_full`, `MihIndex` | recall benches + isolation sweep; `tie_margin` per-instance (2-DB) | Doc 03, `BENCHMARKS.md`, ADR-0012 | IMPLEMENTED (weighted = pool global, documentado) |
| Ciclo de vida + retenção | `curate(op=decay/consolidate/…)` | `decay_importance`, `collect_garbage`, `expire_old`, `forget/forget_purge` | lifecycle + `delete_cleans_relations…` (3 backends) | Doc 02 | IMPLEMENTED |
| Relações L6 | `associate` (sem endpoint MCP próprio) | `associate(_checked)`, `related_to`, `sys/rel/` | relations tests + `validate` §8 | Doc 01 §8 | IMPLEMENTED |
| CRDT/replicação | `export_delta`, `MemoryRecord` (MDR1) | `merge_remote`, `CrdtMemorySync`, `MemoryDelta` | mesh essay (3 nós, falhas) + byte-identical + dup record-level | Doc 04, §7 limites | IMPLEMENTED c/ limites |
| Conflitos | `curate(op=conflicts/audit_resolve)` | `ConflictRecord` (CFL1), `resolve_conflict`, `RejectedByAuthority` | partition/conflict/authority tests | Doc 04 §5 | IMPLEMENTED |
| Auditoria | `curate(op=audit_*)` | `audit_checkpoint/verify/rollback_to/audit_forget`, `Hasher` | audit tests, AUD1 golden | ADR-0006 | IMPLEMENTED |
| Storage backends | `Storage` trait (`docs/api.md`) | `InMemory`, `FileStorage`, `TickvFile`, IDX2 snapshot | parity tests + recovery/compaction tests; `TickvFile::compact` pelo trait (linha 1.6; `supports_compact` = `true` só onde reescreve) | Doc 05 | IMPLEMENTED |
| Compartilhamento entre instancias MCP (2026-12-18) | `examples/mcp_server.rs` (`<db>.broker` loopback+token; proxy stdio) | broker local; dono fica vivo com peers; fail-closed | hot test fase SHARE (+7) | `docs/MCP.md` | IMPLEMENTED |
| MCP surface | `contract.json` + `nsgdb://contract` (1.8.6) | `examples/mcp_server.rs` (5 tools + `ALIAS_SURFACE`) | hot test **258/0** (anunciado==servido) | `docs/MCP.md`, `docs/doctrine.md` | IMPLEMENTED |
| `no_std` + zero-dep | `VERSIONING.md`, `SECURITY.md` | `alloc`-only lib, `x86_64-unknown-none` | gate no_std **422+2** + target check | `docs/api.md` §compat | IMPLEMENTED |
| Observabilidade | `health(view=*)`, `validate` §§1-8 | `HealthReport`, `ValidateIssue`, `HygieneReport`, metrics | validate/hygiene tests | Doc 06 | IMPLEMENTED |
| Política de memória sensível (host) | — (core não interpreta conteúdo) | `MemoryConnector` policy metadata + `RecallPolicy` (only_own_scope / vulnerable_context) + log de escrita sobre terceiro | `connectors/tests/test_contract.py::test_sensitive_policy_metadata_and_cross_scope_protection` (5/5) | ADR-0021, `docs/sensitive-agent-memory.md` | IMPLEMENTED (host-side) |
| Cadeia de resolucao | `sys/resolution/<id>/<tick>`, `changes_since(include_resolution)` | `ResolutionRecord`, `resolution_chain`, produtor no `put_inner` | `v170_resolution_chain_appends_per_version`, `v170_changes_since_with_resolution_is_opt_in_and_shares_cursor` | `MIGRATIONS.md`, `docs/BENCHMARKS.md` | IMPLEMENTED (L4/L5; L0-L3 fora por medição) |
| Foco/atencao | `curate op=set_attention/ack_attention/attention`, `health(view=attention)` | `attention::*` (ATN1), `Sgdb::{set,ack,attention_of,list}_attention` | `attention_eval` PASS; golden/roundtrip/estado/ciclo | `docs/attention-experimental.md`, `docs/MCP.md` | **EXPERIMENTAL** (graduacao pendente) |
| Delete replicado (tombstone set) | — | — | — | Doc 04 §7 | REMAINING (exige desenho de formato) |
| Transporte autenticado | `SignedEnvelope` seam | referência em `signed_peer` | reference flow | `SECURITY.md`, ADR-0006 | REMAINING (host-side) |
| Avaliação agêntica (P4) | — | `memory_arena_eval` (protocolo v2) | quiz 3/3 + SR/sPS | `docs/doctrine.md` | PARTIAL (harness ok, sem eval real) |

### Julgamento de aderência do backlog (2026-10-10 — memorizado)

Nada do backlog aberto exige violar regra; dois itens têm forma de
implementação proibida e forma aderente: **transporte autenticado** (proibido
no core por ADR-0006/zero-dep → implementar no host via `SignedEnvelope`) e
**corpus real com embeddings** (proibido no core por zero-dep/`no_std` → host
fornece `&[f32]`, contrato da era ADR-0007). **Tombstone replicado** só é
aderente com desenho de formato versionado + goldens + `MIGRATIONS.md` no
mesmo commit. **P4** só é aderente em `examples/`+harness (o core nunca
decide). Todo o resto acima (docs, matriz, paridade de backend, `validate`
em `sys/rel/`, ensaio mesh) é integralmente aderente — executado nos commits
desta sessão.

## How this document is maintained

Update when a capability moves from REMAINING → IMPLEMENTED (code + tests
required). Historical Phase-0 audit content (v0.5 baseline) was superseded
by this snapshot on 2026-08-20.
