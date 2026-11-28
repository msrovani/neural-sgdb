# neural-sgdb — API Contract

> Contract document for the extraction of the SGDB core from neural-os-core.
> Status: **current public contract (crate v1.7.2)** —
> this document is the current public contract; roadmap items are explicitly
> marked as such. The internal API lives in `crates/k_ai/src/sgdb/` of the
> parent OS; this doc defines the public surface the community crate exposes
> (and already ships).

## v1.7.2 — BM25 real, auditoria ancorada e ANN recusado (Onda 3, aditivo com uma mudança de ranking)

Três mudanças de superfície, todas de `docs/AUDIT-1.7.1.md` (W3-01/02/03):

- **Lexical = Okapi BM25 de verdade** (`src/lexical.rs`): `score = IDF·tf·(k1+1) /
  (tf + k1·(1 − b + b·dl/avgdl))`, `k1=1.2`, `b=0.75`, IDF no formato do Lucene
  (`ln(1 + (N−df+0.5)/(df+0.5))`) e `avgdl` mantido incrementalmente. `search` e
  `search_fast` compartilham UM scorer. **Única mudança de ranking da linha 1.7**:
  docs longos perdem prioridade e qualquer termo casado pontua (não há stopword
  list). `Hit.matched_terms` e a forma de `Hit` não mudaram.
- **Auditoria ancorada** (`Sgdb::audit_verify_anchored(expected_head)`): `AuditReport`
  ganhou `tail_truncated` e `anchor_ok`; a marca `sys/audit/head` (seq + hash do
  último elo, 16 B LE) é gravada por todo append da chain. Sem âncora **externa**
  (o head publicado pelo host), uma reescrita COMPLETA da chain continua
  indistinguível de uma legítima — limite honesto do ADR-0006; HMAC e algoritmo
  por chain ficam para 1.8.
- **MCP (contrato 1.7.2, sem tool/alias novo)**: `curate op=audit_verify` aceita
  `expected_head` e devolve `tail_truncated`/`anchor_ok` em `structuredContent`.
  `contract.json`, `serverInfo.version`, `docs/MCP.md` e o conector Python no
  mesmo commit.

**Negado com medição (W3-02)**: o modo ANN com re-ranking não atinge `recall@10 ≥
0,80` no core (o pool de candidatos satura em 40%; o rerank não é o gargalo).
Nada foi ligado por default e `AnnMode` não existe. Ver
`docs/negative-results.md`.

## v1.5.0 — ativação por contexto + trajetória (aditivo)

O `recall` sempre exigiu que o CHAMADOR escolhesse scope/entities. Num IDE
metade dessa escolha já está decidida pelo ambiente: o arquivo em foco. O
v1.5.0 deixa o host declarar essa associação UMA vez (`curate op=set_trigger`)
e perguntar por caminho (`recall(path=…)`) sem carregar a base inteira a cada
prompt. O core resolve o glob e devolve os namespaces ativados — ele **não**
adivinha o caminho nem decide o que entra no prompt (mesma postura de
`entities`/`Embedder`: quem fornece usa as mesmas strings na escrita e na
leitura).

Additive: MCP contract sobe para **1.5.0** (3 ops de `curate` + `path=` no
`recall`). Nenhum formato binário muda (`sys/trigger/` é side-table derivada,
valor `TRG1`, fora do registry de formatos wire).

## v1.4.4 — the s413 lib finally reaches the wire

Additive; this release moves the MCP contract **up one minor** (see
`contract.json`). The s413 triage shipped
nine APIs in 1.2.2 but none of them reached `tools/list` — and `index_key` was
hardcoded `false` in the handler. What a model reads is the schema, so the
surface is the contract.

### MCP: write

- `remember(author="agent"|"system", layer=)` — `system` is an **operational
  write**: it indexes (ART/lexical) but does **not** tick the clock, so
  overwriting `hw/cpu/avx2` twice at boot does not create two causal
  authorities. `layer` is mandatory with `system` (and **rejected** with
  `agent`: cognitive memory gets its layer from the type, ADR-0008). L4/L5 with
  `system` require `embedding=` — without a bitvec the payload would be
  reinterpreted as f32 and pollute the BQ.
- `remember(index_key=true)` — indexes the KEY tokens in the lexical index, so
  ops recall ("what is net_config?") finds by name. Default `false`.

### MCP: the cognitive cycle, audited

- `curate(op=forget_purge, key=, reason=)` — tombstone → delete → `AUDIT_OP_FORGET`
  elo, in that order (delete first makes the tombstone fail and the mesh
  resurrects the memory). Returns `{existed, tombstoned, deleted, audit_seq}`.
  `op=forget` stays the soft archive.
- `curate(op=audit_resolve, conflict_id=, winner_version_id=, now=, reason=)` —
  the HITL decision that picks the winner now leaves a trail in the core chain
  (`digest_kind=reason`).
- `curate(op=audit_trail, key?=, since=, limit=)` — **reads** the trail. Matches
  the raw key (suffix), so it still finds a memory **after** it is purged —
  which is when the evidence matters.
- `curate(op=export_delta, node=, since=, max=)` — directed anti-entropy pull
  (range scan over the clock index; never a full scan).
- `curate(op=set_authority, key=, authority=0..=255)` — MDM1 v8 `authority`
  (`0` learned on the mesh, `255` HITL-approved); ties a causal draw.
- `curate(op=conflicts, open_only=, limit=)` — the host no longer filters in
  memory; `health(view=tensions).open_conflicts` now counts in the core.
- `curate(op=hygiene)` — content-hygiene report (contract v1.4.6): READ-ONLY,
  reports never decides — `superseded_without_successor`, `malformed_keys`
  (`md/`-doubled layer namespace), `orphan_entities`, `duplicate_texts` (same
  BM25 tokens + same entities). Structured payload + capped prose.
- `remember(key=)` **rejects raw keys starting with `md/`** (contract v1.4.6):
  the server composes `md/L{N}/<key>` — passing a full storage key used to
  write `md/L3/md/L3/...`. Full storage keys belong to `curate`/`explain`
  follow-ups, not to `remember`.
- `supersede(old, new)` is **atomic** (contract v1.4.6): both keys must resolve
  to existing memories BEFORE any mutation; the old half-mutation (old marked,
  missing successor reported as success) is rejected. Success returns
  `structuredContent {old, new, state}` (the keys, not the echoed text).

### MCP: machine-readable errors and honesty

- Every core error carries `error.code` — `storage` | `corrupt` |
  `key_rejected` | `not_found`, plus `retryable`. JSON-RPC errors carry
  `data.code` (`invalid_params`, `unknown_tool`, …). The JSON-RPC `code` and
  `message` are untouched: the code ADDS information.
- `health.recall_degraded` → `bq_unmounted` | `mixed_eras` | `null`. "Semantic
  recall returned nothing" must not be indistinguishable from "I don't know".
- `health(view=validate)` gains `capacity_bytes` / `used_bytes` (`null` = the
  backend declares no ceiling — a declared absence, never a fake number).

### Lib

- `Sgdb::hygiene() -> Result<HygieneReport, SgdbError>` — content-hygiene
  report (same four classes as `curate(op=hygiene)`); O(docs), opt-in, never
  in the default health.
- `Sgdb::set_tie_margin(&mut self, Option<u32>)` / `tie_margin_of()` —
  per-instance state-first tie margin (`None` = default 50 ≈ 0.005 cosine).
  Was process-global; calibrating one DB leaked into every other DB in the
  process. **Lib-breaking change (unreleased): `&self` → `&mut self`.**
- `Sgdb::recall_weighted_full` pools GLOBALLY (no scope filter — same posture
  as MCP `hybrid`/`temporal`, which refuse dims rather than leak silently):
  isolate first via a scoped recall, then weigh; never weigh the raw pool for
  a tenant.
- `Sgdb::set_authority(key, u8)` / `authority_of(key)`.
- `Sgdb::storage_capacity()` / `storage_used()`; the `Storage` trait gains
  `capacity_bytes()` / `used_bytes()` (default `None`); `validate` §7.
- `Sgdb::recall_degraded_reason() -> Option<&'static str>`.
- `audit::Hasher` (`Fnv1a64` | `Sha256Trunc`) + `set_audit_hasher()` +
  `audit::sha256()` (`no_std`, zero-dep) + `audit::hash_with()` (pure).
  **The AUD1 wire is unchanged** — the seam swaps the hash function, not the
  format. 64 bits is not a signature (ADR-0006).

### Invariant worth stating

A **persistent side-table implies a persistent document**. Writing `sys/meta/`
for an L0/L1 doc (RAM tier, flushed by `checkpoint_l0l1`) used to leave the
meta in storage and the doc in RAM — after a restart the meta was orphaned and
`validate` reported a legitimate write as corruption.

## v1.4.3 — DX surface (P0/P1)

Additive; superseded by the section above; `contract.json` is the machine-readable
source of truth, served at resource `nsgdb://contract`).

- **P0.1 — retrieval default.** MCP `recall`/`rag_context` with `mode` omitted:
  `semantic` if the caller passed `embedding`; **`hybrid` (RRF) if a REAL host
  embedder** is configured (`NEURAL_SGDB_EMBEDDER` ≠ `demo`/`none`); else
  `lexical` (ADR-0008). `demo` does **not** raise the default. `health` and
  `nsgdb://session` expose `semantic_ready` + `retrieval_default`.
- **P0.3 — scope observability.**
  - `Sgdb::scope_dim_descriptors() -> Vec<ScopeDimDescriptor>` — `{label, user,
    agent, app, run, count}` from the REAL `ScopeDims` (no label reparse).
  - `Sgdb::scope_issues() -> Vec<(String, &'static str)>` — suspicious legacy
    scope labels (empty path segment). Report-only; the core never normalizes
    (ADD-only).
  - `HealthReport.scope_labels` is now **legacy only**; the multi-dim scopes
    live in `HealthReport.scope_dim_labels` (no more opaque `///run`).
- **P0.2 — surface classification + contract.** `contract.json` (tools +
  `stable`/`deprecated` aliases + retrieval defaults), pinned by
  `contract_json_is_pinned`; unknown-tool error carries `stable_aliases`,
  `deprecated_aliases`, `contract`. Deprecation window = 2 releases.
- **P1.1/P1.2/P1.3/P2.2** — `scripts/docs-version-gate.sh` (CI), cold-start
  `next_actions`, `docs/negative-results.md`, `VERSIONING.md` §deprecation.

## Wire framing for N records (ISSUE 10 — resolved: use existing wire types)

NÃO invente `[len u32le][NMD1]` no transporte (contrato hoje vivo só no
kernel). O crate JÁ tem framing canônico, bounds-checked e fuzzado
(`wire_fuzz.rs`):

- **`MemoryDelta` (MDP1)** — N records + versões base: anti-entropy/pull
  direcionado, o caso do mesh 2-nós.
- **`MemorySnapshot` (MSNP)** — N records + TODAS as versões conhecidas:
  bootstrap de nó novo / restauração completa.

Política de corrupção: `decode` nunca panics — truncado/malformado retorna
`Err("trunc …"/"bad …")` (fail-stop). Encode truncating-seguo via
`try_encode` (nunca silenciosamente corta). Golden vectors vivem no
`wire_fuzz` (prop tests de roundtrip/truncation sobre os 9 wire types).

## Write-path decision table (consumer triage s413, ISSUE 2)

Qual rota de escrita usar — a tabela que só existia lendo `engine.rs`:

| Rota | Quando | Tick do relógio | Índices | Identidade |
|---|---|---|---|---|
| `remember_*` / `remember_semantic_with` | memória COGNITIVA criada aqui | sim (+watermark) | ART+BQ+lexical | estável por key |
| `Sgdb::put(doc)` | doc NMD1 cru de autoria local | sim (+watermark) | todos | estável por key |
| `Sgdb::put_operational(doc)` | dado de SISTEMA próprio (`sys/`, `hw/`, config) | **não** | todos | estável por key |
| `import_record(rec)` | memória ALHEIA replicada (P0-5) | não | todos | DO REMETENTE |
| `merge_remote_trusted(rec)` / `merge_remote_verified(rec, signer)` | decisão CRDT de merge ATESTADA (conflito → `Conflict`); `merge_remote` puro recusa (AUD-W1-03) | não | todos | vencedor do clock |
| `put_many_raw(items)` | NMD1 CRU em massa (replicação/checkpoint) | não | **nenhum** (reindexar depois) | a do blob |

Regra: overwrite operacional repetido (`hw/cpu/avx2` a cada boot) usa
`put_operational` — cada `put` criaria uma autoria causal nova.

## Principles

1. **Memories, not data.** The API speaks `remember` / `recall`, L0–L7 layers
   and memory transfer (CRDT) — not generic `put` / `get`.
2. **Instance, not global.** The OS uses a global static (`ENGINE`); the
   community crate exposes `Sgdb::open(backend)` — the developer can open as
   many databases as they want.
3. **Storage by trait.** No kernel dependency: implement 4 methods and you're
   integrated. We ship `InMemory` and `FileStorage` ready to use.
4. **Everything injectable.** Clock, SIMD detection and logging are seams, not
   dependencies.
5. **`no_std` + `std`.** The same core runs on bare-metal and on host.

## Memory layers (L0–L7)

| Layer | Name | Typical use |
|-------|------|-------------|
| L0 | Sensory | raw input (sensors, network) |
| L1 | Working | current turn, immediate context |
| L2 | Short-term episodic | recent timestamped turns |
| L3 | Long-term episodic | persistent facts and episodes |
| L4 | Semantic | BQ embeddings + vector recall |
| L5 | Procedural | skills / procedures |
| L6 | Associative | relations (`sys/rel/`), `associate`/`related_to`/… |
| L7 | Identity | persona, preferences, global state |

## `Storage` trait (the central contract)

```rust
pub trait Storage {
    fn put(&mut self, key: &[u8], val: &[u8]) -> Result<(), SgdbError>;
    fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>, SgdbError>;
    fn scan_prefix(&mut self, prefix: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>, SgdbError>;
    fn delete(&mut self, key: &[u8]) -> Result<(), SgdbError>;
}
```

- **Semantics:** append-log, power-loss safe. `put` is idempotent; `delete`
  writes a tombstone. The crate guarantees CRC + crash recovery over any impl
  that follows this semantics.
- **Impls shipped in v0.1:**
  - `InMemory` — RAM, for tests and prototyping.
  - `FileStorage` — file append-log, for std/desktop applications.
  - `TickvFile` — byte-exact TKLV records, OS-readable (see Interop).
- **Embedded:** implement over your flash (SPI/NOR/NVMe). The pattern follows
  the embedded-storage ecosystem: implement the trait = integrated.

## Target public API

```rust
pub struct Sgdb { /* engine + art + bq + storage */ }

impl Sgdb {
    pub fn open(backend: impl Storage) -> Result<Self, SgdbError>;

    // ---- turn memory (L1/L2) ----
    pub fn remember_exchange(&mut self, user: &str, response: &str) -> Result<(), SgdbError>;
    pub fn remember_exchange_full(
        &mut self, user: &str, response: &str,
        emb_u: &[f32], emb_a: &[f32], now: u64,
    ) -> Result<(), SgdbError>;

    // ---- semantic (L4, BQ + FP32 rescore) ----
    /// Embedding input policy (P1-1): `emb` must be non-empty, all-finite, and
    /// `emb.len() <= MAX_EMBEDDING_DIM` (4096). NaN/±Inf/empty/oversized →
    /// `SgdbError::Invalid`. A non-finite vector would silently corrupt
    /// ranking (NaN → `x > 0.0` false → bit 0, and FP32 rescore NaN → score 0).
    /// The same policy applies to every `query: &[f32]` parameter on recall*:
    /// non-finite/oversized → `Invalid`; **empty query stays a no-op** (returns
    /// `Ok(Vec::new())`, not an error). `recall_weighted` ranks with `total_cmp`
    /// (total order — NaN weights are legal, sorted deterministically).
    ///
    /// **Centralized limits (P1-3)**: the storage ceilings (`MAX_KLEN` 4096,
    /// `MAX_VLEN` 1 MiB) and the embedding ceiling (`MAX_EMBEDDING_DIM` 4096)
    /// live in one module `neural_sgdb::limits` (re-exported at crate root and
    /// via `tickv::*` / `bq::*` for API compat). Every reader of external data
    /// (FileStorage recovery, `scan_volume`, fast-mount, wire decode) validates
    /// a length field against its ceiling BEFORE allocating — an oversized
    /// field is treated as corrupted tail, never a huge allocation.
    ///
    /// **Property tests (P1-4)**: deterministic LCG harnesses (zero deps —
    /// see src/art.rs, src/conflict.rs, src/memory_doc.rs, src/crdt.rs
    /// `mod prop_tests`) pin: decode∘encode roundtrips (NMD1 doc/record/meta,
    /// CFL1, MDLT/MSNP/SignedEnvelope/CrdtState), ART-vs-BTreeMap differential
    /// (fixed-width keys — no prefix relationship), and the LWW semilattice
    /// laws of `VectorClock::merge` (associative, commutative, idempotent,
    /// monotonic). **P2-4**: `src/wire_fuzz.rs` is a single LCG harness over
    /// all 10 wire types (never-panic on random bytes, roundtrip, truncation-
    /// safe prefixes, corrupt magic/version rejected) — the centralized
    /// "fuzz-tested" gate.
    pub fn remember_semantic(&mut self, key: &str, text: &str, emb: &[f32]) -> Result<(), SgdbError>;
    /// L4+L2 + scope/entities/type numa operação; `RememberOutcome` p/ follow-up.
    pub fn remember_semantic_with(
        &mut self, key: &str, text: &str, emb: &[f32], opts: RememberOptions<'_>,
    ) -> Result<RememberOutcome, SgdbError>;
    /// L3 lexical write (v1.1.9 / ADR-0008) — no BQ era. MCP `remember(text=)` without embedding.
    pub fn remember_text_with(
        &mut self, key: &str, text: &str, opts: RememberOptions<'_>,
    ) -> Result<RememberOutcome, SgdbError>;
    /// Escrita OPERACIONAL com texto + metadados (v1.5.0; `remember_operational`): dado de SISTEMA do
    /// host (`sys/`, `hw/`, config) — indexa mas NAO ticka o relogio (sem
    /// autoria causal: nao entra no `export_delta`). Em L4/L5 `emb` e
    /// OBRIGATORIO e o TEXTO vai para o companion `/L2/` (e de la que
    /// `Hit.text`, `text_of` e o lexical leem — antes se perdia); nas outras
    /// camadas o payload e o texto e `emb` e recusado. Aplica
    /// scope/scope_dims/entities/content_type/model_id/index_key e devolve o
    /// que foi GRAVADO (`RememberOutcome`).
    pub fn remember_operational(
        &mut self, layer: MemoryLayer, key: &str, text: &str, emb: Option<&[f32]>,
        opts: RememberOptions<'_>,
    ) -> Result<RememberOutcome, SgdbError>;

    /// L4 recall: coarse BQ top-k -> FP32 rescore -> fine top-k.
    /// Auto-oversample by dimensionality (1 word→16, 2-4→8, else 4).
    pub fn recall(&mut self, query: &[f32], k: usize) -> Result<Vec<Hit>, SgdbError>;

    /// Explicit candidate pool: `oversample·k` Hamming candidates before rescore
    /// (raise the pool when low-dim BQ collides; don't lower `k`).
    pub fn recall_oversampled(&mut self, query: &[f32], k: usize, oversample: usize)
        -> Result<Vec<Hit>, SgdbError>;

    /// Adaptive effort (v1.1.22, ADR-0012): escalates `1 → 4 → 8 → 16` (clamped
    /// to `max_oversample`) only while the top-k BOUNDARY is ambiguous — the
    /// raw u32 gap between hits[k-1] and hits[k] within `SCORE_TIE_MARGIN`.
    /// Opt-in: a bigger pool can reorder results, so `recall` is untouched
    /// (`max_oversample = 1` degenerates into the classic behaviour).
    pub fn recall_adaptive(&mut self, query: &[f32], k: usize, max_oversample: usize)
        -> Result<AdaptiveRecall, SgdbError>;
    pub fn recall_adaptive_scoped(&mut self, query: &[f32], k: usize,
        max_oversample: usize, scope: &str) -> Result<AdaptiveRecall, SgdbError>;

    /// `AdaptiveRecall { hits, oversample_used, escalations, boundary_decisive,
    /// probe }` — `boundary_decisive = false` means the cap was reached while
    /// the boundary was still ambiguous (the result is at the resolution limit
    /// of the filter, not wrong). Full definitions in §Additive public surface.
    pub struct AdaptiveRecall;
    pub struct RecallProbe;

    /// Weighted scoring: `w_sem·dist + w_rec·recency(/ts/<hex>) + w_imp·importance(layer)`.
    pub fn recall_weighted(&mut self, query: &[f32], k: usize, w_sem: f32, w_rec: f32,
        w_imp: f32, now: u64) -> Result<Vec<Hit>, SgdbError>;

    /// Lexical BM25 path over L2/L3 texts (dual-path, complements BQ).
    pub fn recall_lexical(&mut self, query_text: &str, k: usize) -> Result<Vec<Hit>, SgdbError>;
    pub fn recall_hybrid(&mut self, query_emb: &[f32], query_text: &str, k: usize)
        -> Result<Vec<Hit>, SgdbError>;

    /// Temporal validity window (`sys/validity/`): invalidate-not-delete.
    pub fn set_validity(&mut self, key: &str, from: u64, until: u64) -> Result<(), SgdbError>;
    pub fn validity_at(&mut self, key: &str, now: u64) -> Result<bool, SgdbError>;
    pub fn invalidate(&mut self, key: &str, now: u64) -> Result<(), SgdbError>;
    pub fn recall_at(&mut self, query: &[f32], k: usize, now: u64) -> Result<Vec<Hit>, SgdbError>;

    /// Read-only access to the BQ index (e.g. `MihIndex::build(&db.bq(), 4)`).
    pub fn bq(&self) -> &BqFlatIndex;

    // ---- RAG: recall + text fetch + formatted string ready for the prompt. ----
    pub fn rag_context(&mut self, query: &[f32], k: usize) -> Result<String, SgdbError>;
    /// Tetos: `rag_context_limited(q, k, oversample, max_bytes)` — contexto
    /// acumulado nunca excede `max_bytes` (0 = sem teto). Defaults:
    /// `rag_context` usa `MAX_RAG_CONTEXT_BYTES` (8192); oversample 0 = padrão.
    pub fn rag_context_limited(
        &mut self,
        query: &[f32],
        k: usize,
        oversample: usize,
        max_bytes: usize,
    ) -> Result<String, SgdbError>;

    // ---- facts (L3, ART by timestamp) ----
    pub fn remember_fact(&mut self, fact: &str, now: u64) -> Result<(), SgdbError>;

    // ---- key index (ART, O(k)) ----
    pub fn scan_prefix(&mut self, prefix: &str) -> Result<Vec<(String, u64)>, SgdbError>;
    /// Página lexicográfica determinística (P1-6): `scan_prefix_page(prefix,
    /// offset, limit)` — offset crescente (0, 100, …) sem materializar tudo.
    /// Ordem garantida entre chamadas; `scan_prefix` legado NÃO garante
    /// lexicográfica (ordem de travessia da ART).
    pub fn scan_prefix_page(
        &mut self,
        prefix: &str,
        offset: usize,
        limit: usize,
    ) -> Result<Vec<(String, u64)>, SgdbError>;

    // ---- lifecycle ----
    pub fn checkpoint(&mut self) -> Result<(), SgdbError>;
    pub fn prune_working_ram(&mut self) -> Result<usize, SgdbError>;
    pub fn backend(&self) -> &'static str;
    /// Observability (P2-3, replaces the v0.1 `ready()`): observable state —
    /// backend, node_id, storage probe, doc/BQ/RAM counts, open conflicts.
    pub fn health(&mut self) -> HealthReport;
    /// Integrity checks (P2-3): walk storage `md/` + decode NMD1 + cross-check
    /// derived indexes (ART/BQ) and side-tables. Empty vec = healthy.
    pub fn validate(&mut self) -> Vec<ValidateIssue>;

    // ---- memory identity + provenance (v0.6) ----
    /// Stable identity of the memory at `key` (32-hex). `None` if no doc or
    /// pre-v0.6 record without meta yet (a re-put / `set_importance` assigns).
    pub fn memory_id(&mut self, key: &str) -> Result<Option<String>, SgdbError>;
    /// Full metadata: memory_id, source, confidence, importance,
    /// created_tick, parent_ids, clock_overflow.
    pub fn meta(&mut self, key: &str) -> Result<Option<MemoryMeta>, SgdbError>;
    /// Importance [0..1] (normalized; out-of-range clamped, non-finite
    /// rejected). Persistent, queryable, modifiable (Phase 1.3).
    pub fn set_importance(&mut self, key: &str, importance: f32) -> Result<(), SgdbError>;
    /// Confidence [0..1] (same contract as importance).
    pub fn set_confidence(&mut self, key: &str, confidence: f32) -> Result<(), SgdbError>;

    // ---- physical deletion (distinct from logical state) ----
    /// Tombstone + removal from derived indexes (ART/lexical/id→sk) and
    /// side-tables (`sys/state/`, `sys/validity/`, `sys/meta/`). The BQ is a
    /// derived, append-only index: orphan candidates are skipped at recall,
    /// never resurrected. Idempotent (second call = `false`).
    pub fn delete(&mut self, key: &str) -> Result<bool, SgdbError>;
}

// ---- recall-time index extras ----
pub struct MihIndex { /* multi-index hashing over existing bitvecs */ }
impl MihIndex {
    pub fn build(src: &BqFlatIndex, blocks: usize) -> Self;
    pub fn candidates(&self, query: &[u64], probes: usize) -> Vec<usize>;
    pub fn top_k(&self, src: &BqFlatIndex, query: &[u64], k: usize, probes: usize) -> Vec<(u64, u32)>;
    pub fn top_k_f32(&self, src: &BqFlatIndex, query: &[f32], k: usize, probes: usize) -> Vec<(u64, u32)>;
}
pub struct LexicalIndex { /* inverted BM25 over L2/L3 texts (no_std, alloc-only) */ }
impl LexicalIndex {
    pub fn add(&mut self, key: &str, text: &str);
    pub fn remove(&mut self, key: &str);
    pub fn search(&self, query: &str, k: usize) -> Vec<(String, f32)>;
}

pub struct Hit {
    pub key: String,
    /// Projeção prosa do datum (não-vazio ⟺ `content_type` rende prosa —
    /// Text/Json/Code; Embedding/Binary → vazio, NUNCA `from_utf8_lossy`).
    pub text: String,
    /// distância 1−cos (0 = idêntico) em escala 0..1 — escala DIFERENTE por
    /// `path` (cosseno 0..1 vs BM25 normalizado vs overlap de entidades).
    pub dist: f32,
    /// Proveniência (v0.6) — `None` para hits sem metadados.
    pub provenance: Option<HitProvenance>,
    /// Caminho de retrieval (v1.1.6) — Semantic | Lexical | Entities.
    pub path: RecallPath,
    /// Tipo do datum (v1.1.6) — Text/Json/Code/Embedding(dim)/Binary.
    pub content_type: ContentType,
    /// Tipo do payload do doc PRIMÁRIO que o hit representa (v1.1.6 item 3) —
    /// para um hit semântico L4/L5 é `Embedding(dim)`: o consumidor re-usa o
    /// vetor com o MESMO modelo (era ADR-0007).
    pub payload_type: ContentType,
    /// Score bruto (BM25 p/ lexical; rescore u32 p/ semântico) — ranking
    /// auditable além do `dist` normalizado.
    pub score: f32,
    /// Termos da query que casaram (só lexical; vazio nos demais paths) —
    /// o "porquê" do casamento (grounding BM25).
    pub matched_terms: Vec<String>,
    /// Janela de validade bi-temporal `[from, until)` (`sys/validity/`;
    /// `None` = sem janela).
    pub validity: Option<(u64, u64)>,
    /// Para um companion `/L2/`: a storage key do doc PRIMÁRIO
    /// (`md/L4|L5|L3/<id>`) — follow-ups miram o primário. `None` para docs
    /// primários.
    pub rel: Option<String>,
    /// Scores de tipo SOBREPOSTOS (v1.1.27, ADR-0016) — episódico/semântico/
    /// procedural/preferência derivados na leitura de layer+entities, nunca
    /// persistidos. `None` sem meta. Consumidores System-One (Jev/Laya)
    /// re-ponderam os eixos; o core não decide.
    pub type_scores: Option<TypeScores>,
}

pub struct HitProvenance {
    pub memory_id: String,
    pub version_id: String,
    pub layer: MemoryLayer,
    pub state: MemoryState,
    pub source: u8,
    pub confidence: f32,
    pub importance: f32,
    pub created_tick: u64,
    pub parent_ids: Vec<String>,
    pub last_reinforced: u64,   // v0.9 (`reinforce`); 0 = nunca
    pub scope: String,          // v1.1.4 item 7 — tenant do datum
    pub entities: Vec<String>,  // v1.1.4 item 10 — entidades declaradas
}

/// Tipagem de payload dos hits (v1.1.6, `src/ctype.rs`, no_std-safe).
pub enum ContentType {
    Text,                 // prosa/verbatim — renderiza na projeção
    Json,                 // objeto/array — máquina→máquina parseável
    Code,                 // código-fonte (heurística HINT)
    Embedding(u32),       // payload f32 (L4/L5) — dim = len/4
    Binary,               // não-UTF8 — nunca `from_utf8_lossy`
}

/// Caminho de retrieval que produziu o hit (escala do `dist` por path).
pub enum RecallPath {
    Semantic,             // cosseno 0..1
    Lexical,              // BM25 normalizado
    Entities,             // fração de entidades não cobertas
}

/// Detector na LEITURA (HINT, nunca persistido): JSON = `{…}`/`[…]`
/// delimitado; código = keyword + segundo sinal estrutural; não-UTF8 →
/// Binary. `embedding_dim = Some(dim)` para L4/L5 com bitvec/payload f32.
pub fn detect_content_type(payload: &[u8], embedding_dim: Option<u32>) -> ContentType;

/// Rótulo ESTÁVEL do tipo (seam de write): `stable_label`/`parse_stable_label`
/// mapeiam `ContentType` ↔ "text"|"json"|"code"|"embedding"|"binary".
/// `renders_prose(ct)` diz se `Hit.text` será preenchido.
pub fn stable_label(ct: ContentType) -> &'static str;
pub fn parse_stable_label(s: &str) -> Option<ContentType>;
pub fn renders_prose(ct: ContentType) -> bool;

pub struct MemoryMeta { /* memory_id, source, confidence, importance,
    created_tick, parent_ids, clock_overflow, scope, entities,
    content_type: Option<String>,  // MDM1 v6 — rótulo declarado (None = detector)
    scope_dims: ScopeDims,         // MDM1 v7 — user/agent/app/run
    model_id: String,              // MDM1 v7 — era/model (ADR-0007)
    authority: u8                  // MDM1 v8 — 0 = learned, 255 = HITL
    — persisted in `sys/meta/` (MDM1 current = v8; v1–v8 decodificam com
      migração explícita — mapa autoritativo em `MIGRATIONS.md`
      §"MDM1 — evolução dos campos") */ }

/// Deterministic memory id: FNV-1a 128 over (node_id, created_tick, layer,
/// key) → 32 hex chars. Assigned once at creation, never re-derived.
pub fn generate_memory_id(node_id: u8, created_tick: u64, layer: MemoryLayer,
    key: &str) -> String;
```

> **Hit NÃO é tipo wire** (MDR1 é) — novos campos do `Hit` fluem para
> `recall_weighted`/`recall_temporal`/`recall_lexical`/`recall_entities` de
> graça, sem quebra de formato.

## Typed hits — o contrato do consumidor máquina (v1.1.6)

O retorno de recall é lido por OUTRA inteligência (não por humano) — e o canal
carrega dados que NÃO são palavras humanas (JSON de intenção, embeddings,
código, binários). Duas regras tornam o consumo determinístico:

1. **Projeção prosa só para Text/Json/Code** — Embedding/Binary → `Hit.text`
   vazio; o consumidor vê `content_type = Embedding(dim)` e sabe que o datum é
   o payload binário do primário (era ADR-0007), nunca `from_utf8_lossy`.
2. **Quem fornece declara** — o writer pode declarar o tipo via
   `set_content_type` (rótulo estável persistido em `MemoryMeta`, MDM1 v6);
   `declared wins` sobre o detector nos 3 sites de construção do hit
   (`resolve_content_type`): Embedding declarado absorve a dim do payload;
   Embedding/Binary declarado NUNCA rende prosa. Rótulo inválido →
   `SgdbError::Invalid` na escrita. Mesmo contrato de `entities` (item 10) e
   `Embedder` (v1.1.2): o core sugere, o fornecedor decide.
3. **Escala de `dist` é por `path`** — em `hybrid` cosseno 0..1 e BM25
   normalizado compartilham o campo; o consumidor lê `path` antes de comparar.
4. **`rel` liga companion → primário** — um hit `/L2/` (lexical/entities)
   carrega a key do primário `/L4|L5|L3/` e `payload_type` (o datum real);
   `Sgdb::primary_of(key)` resolve `md/L2/<id>` → primário existente para
   follow-ups.
5. **`payload_type` honra a CAMADA (v1.1.25)** — `Embedding(dim)` só para
   **L4/L5**, as camadas que o BQ indexa (`key_carries_embedding`). A aritmética
   antiga (`len % 4 == 0 && >= 4`) rotulava como vetor **qualquer prosa cujo
   tamanho fosse múltiplo de 4** (25% dos textos): um `remember(text=…)` L3 com
   `len % 4 == 0` devolvia `payload_type = Embedding(len/4)` e um consumidor
   máquina tentava reusar um vetor inexistente — o erro que os hits tipados
   existem para evitar. Fora de L4/L5 o payload passa pelo detector normal
   (Text/Json/Code/Binary). `content_type` (a projeção) não mudou.
6. **Descoberta de escopo tem PROCEDÊNCIA (v1.1.26, ADR-0015)** — `scope` é uma
   label (alcançada por `recall(scope=…)`) e dims são um filtro; um doc com
   `run`/`agent`/`app` sem `user` **não é global** (o recall global o filtra por
   null-scoping) e **não é alcançável por `scope=`**. `ScanScope` classifica uma
   vez (`global` = `scope=="" && dims.is_global()`), e `ScopeProbes` publica as
   duas rotas separadas: `legacy` (por label) e `dims_only` (só por
   `scope_user/agent/app/run`). A label sozinha não identifica a rota — um
   `scope` legado pode conter `/`.

## Additive public surface (v1.1.2–v1.5.0)

Everything below is **additive** (MINOR per VERSIONING.md) — no signature of a
v1.0 method changed; crate version **1.5.0** in `Cargo.toml`. Key additions since the contract above:

```rust
// ---- trigger rules por caminho (v1.5.0, ADR-0020; src/trigger.rs) ----
// "em que arquivo o cursor esta => quais namespaces ativar". `namespaces` sao
// strings de ENTITY: `recall_for_path` = o MESMO 1-hop de `recall_entities`
// (mesma escala de `dist`), e sem regra que case devolve VAZIO (nunca o pool
// global). Side-table `sys/trigger/<fnv1a64(pattern):016x>` (valor `TRG1`,
// NAO e wire type); identidade da regra = o PADRAO (regravar sobrescreve).
pub struct TriggerRule { pub pattern: String, pub namespaces: Vec<String> }
pub fn glob_match(pattern: &str, text: &str) -> bool; // '*' sem '/', '**' com, '?' um char
impl Sgdb {
    pub fn set_trigger(&mut self, pattern: &str, namespaces: &[&str]) -> Result<(), SgdbError>;
    pub fn forget_trigger(&mut self, pattern: &str) -> Result<bool, SgdbError>;
    pub fn trigger_rules(&mut self) -> Result<Vec<TriggerRule>, SgdbError>;   // ordem: padrao asc (contrato)
    pub fn triggers_for_path(&mut self, path: &str) -> Result<Vec<TriggerRule>, SgdbError>;
    pub fn namespaces_for_path(&mut self, path: &str) -> Result<Vec<String>, SgdbError>;
    pub fn recall_for_path(&mut self, path: &str, k: usize) -> Result<Vec<Hit>, SgdbError>;
}
// MCP: curate op=set_trigger(pattern,namespaces)|forget_trigger(pattern)|triggers([path]);
// recall(path=) — ativacao por caminho (exclusivo com entities=/embedding=/mode=semantic|hybrid|causal).

// ---- fork/merge de memória (v1.2.1, seekdb item 1; src/harness.rs) ----
pub enum MergeStrategy { Fail, Ours, Theirs }
pub struct PromoteRunReport {
    pub promoted: Vec<String>,   // storage keys promovidas (re-escopadas p/ base)
    pub deduped: usize,          // texto idêntico no base: no-op sem version bump
    pub conflicts: Vec<String>,  // resolvidos com a estratégia (Ours)
    pub conflicts_kept: Vec<String>, // THEIRS: ficaram no run
}
impl Sgdb {
    /// Promove memórias ATIVAS do run (sandbox) ao escopo base. Convenção:
    /// keys do run = `<run>/<base>` (prefixo revertido no merge). Episódicos
    /// L2 `/ts/` nunca são promovidos. Requer filter e base_dims não-globais.
    pub fn promote_run(
        &mut self,
        filter: &ScopeFilter,
        base_dims: &ScopeDims,
        strategy: MergeStrategy,
    ) -> Result<PromoteRunReport, SgdbError>;
}
// MCP: curate op=promote_run (merge_strategy=fail|ours|theirs; base_user/agent/app)
// remember aceita key= explícita opt-in (ex.: prefixo do sandbox run).

```rust
// ---- S1: recall is LOUD on dimension mismatch (v1.1.3) ----
// query dims matching NONE of the indexed embeddings → SgdbError::Invalid
// (message cites `indexed_embedding_dims()`). Text-payload L4/L5 (no bitvec)
// don't feed the detection. Same-model-on-write-and-query is enforced loudly.
pub fn indexed_embedding_dims(&self) -> BTreeSet<usize>;

// ---- Embedder seam (v1.1.2, src/embedder.rs, no_std-safe) ----
// trait Embedder { fn embed(&self, text: &str) -> Vec<f32>; }
// Contract: whoever supplies embeddings uses the SAME model on write and
// query (4-dim agent vector ≠ 256-dim demo — they don't cross-match).

// ---- Descoberta de escopo com procedencia (v1.1.26, ADR-0015) ----
// O que `recall(scope=...)` alcanca (legacy) e o que SO o filtro multi-dim
// alcanca (dims_only) -- duas listas porque a label nao identifica a rota.
pub struct ScopeProbes { pub legacy: Vec<(String, usize)>, pub dims_only: Vec<(String, usize)> }
pub fn scope_probes(&mut self) -> Result<ScopeProbes, SgdbError>;
// Global deixou de ser `scope.is_empty()`: e `scope == ""` E dims globais.
// `global_memory_count` e `scope_labels` (health) seguem esta definicao.
pub fn scope_distribution(&mut self) -> Result<ScopeDistribution, SgdbError>;
// `ScopeDims::label()` = "user/agent/app/run" (fonte unica do rotulo).
// Escrita com `scope=` legado E dims: `dims.user` vazio e preenchido com o
// `scope`, preservando `scope == dims.user` (ADR-0013).

// ---- Scoping multi-agente (v1.1.4 item 7) ----
pub fn set_scope(&mut self, key: &str, scope: &str) -> Result<(), SgdbError>;
pub fn scope_of(&mut self, key: &str) -> Result<String, SgdbError>;
pub fn recall_scoped(&mut self, query: &[f32], k: usize, scope: &str)
    -> Result<Vec<Hit>, SgdbError>;
pub fn recall_scoped_historical(&mut self, query: &[f32], k: usize, scope: &str)
    -> Result<Vec<Hit>, SgdbError>;
// scoped recall NEVER competes for slots of another scope; global recall
// does not leak scoped memories. Lexical/hybrid honor the same filter
// (recall_lexical_scoped/recall_hybrid_scoped; scope of a companion /L2/
// comes from its primary via Engine::effective_scope).

// ---- Retrieval modes (v1.1.4 item 8) ----
pub fn recall_lexical_scoped(&mut self, q: &str, k: usize, scope: &str) -> Result<Vec<Hit>, SgdbError>;
pub fn recall_hybrid_scoped(&mut self, emb: &[f32], q: &str, k: usize, scope: &str) -> Result<Vec<Hit>, SgdbError>;

// ---- Entidades 1-hop (v1.1.4 item 10) ----
// MemoryMeta.entities: Vec<String> = MDM1 v5. The core NEVER extracts
// entities from text — exact-string match (same contract as Embedder).
pub fn set_entities(&mut self, key: &str, entities: &[String]) -> Result<(), SgdbError>;
pub fn entities_of(&mut self, key: &str) -> Result<Vec<String>, SgdbError>;
pub fn recall_entities(&mut self, entities: &[String], k: usize) -> Result<Vec<Hit>, SgdbError>;
pub fn recall_entities_historical(&mut self, entities: &[String], k: usize) -> Result<Vec<Hit>, SgdbError>;
pub fn recall_entities_scoped(&mut self, entities: &[String], k: usize, scope: &str) -> Result<Vec<Hit>, SgdbError>;
pub fn recall_entities_scoped_historical(&mut self, entities: &[String], k: usize, scope: &str) -> Result<Vec<Hit>, SgdbError>;
// rank: overlap desc → importância desc → key asc; dist = fração não coberta.

// ---- Retrieval temporal (v1.1.4 item 9) ----
pub fn recall_temporal(&mut self, query: &[f32], k: usize, at: u64, w_sem: f32, w_time: f32)
    -> Result<Vec<Hit>, SgdbError>;
pub fn recall_temporal_scoped(&mut self, query: &[f32], k: usize, at: u64, w_sem: f32, w_time: f32, scope: &str)
    -> Result<Vec<Hit>, SgdbError>;
// re-ranks the semantic pool by proximity to `at`: valid in the window
// covering `at` rise (penalty 0), not covering = penalty 1, no window uses
// recency relative to `at`.

// ---- Episodic VERBATIM (v1.1.4 item 2) ----
pub fn remember_episodic(&mut self, user: &str, response: &str, now: u64) -> Result<(String, String), SgdbError>;
// L2 timestamped md/L2/<ts>/u and /a — no extraction/resume (mempalace).

// ---- Feedback (v1.1.4 item 3), diary (item 4), profile (item 5) ----
pub fn feedback(&mut self, key: &str, positive: bool, amount: f32) -> Result<(), SgdbError>;
// re-weights importance AND confidence by real outcome (clamped [0,1],
// non-finite rejected, does NOT tick the clock).
pub fn diary(&mut self, node_id: u8, limit: usize) -> Result<Vec<(String, String)>, SgdbError>;
pub fn profile(&mut self, node_id: u8, limit: usize) -> Result<Vec<(String, f32, f32, String)>, SgdbError>;

// ---- Expiração (v1.1.4 item 6) ----
pub fn expire_old(&mut self, now: u64) -> Result<usize, SgdbError>;
// marks Invalidated the memories whose validity window closed at `now`
// (idempotent; default active-only recall ignores them; history via
// recall_historical).

// ---- Seam de WRITE — content_type (v1.1.6 item 2) ----
pub fn set_content_type(&mut self, key: &str, ct: ContentType) -> Result<(), SgdbError>;
pub fn content_type_of(&mut self, key: &str) -> Result<Option<ContentType>, SgdbError>;
// persists the stable label (MDM1 v6) and PROPAGATES to the /L2/ companion
// of an L4/L5 primary; invalid label → SgdbError::Invalid.

// ---- Rerank por ancoragem lexical (v1.1.6 item 4) ----
pub fn rag_context_reranked(&mut self, emb: &[f32], query_text: &str, k: usize)
    -> Result<String, SgdbError>;
// amplified pool (recall_oversampled oversample 8, top-4k) + rerank by
// lexical anchoring (query tokens present in the hit text) → score desc →
// dist asc. Line exposes `anchors=N` (the "why" is auditable).

// ---- Resolução canônica (v1.1.2) ----
pub fn primary_of(&mut self, key: &str) -> Result<Option<(String, ContentType)>, SgdbError>;
// md/L2/<id> → primary md/L4|L5|L3/<id> (existing) + payload type.

// ================= v1.1.10 — cognitive metadata =================

// ---- Decay Ebbinghaus (item 1) ----
pub struct DecayConfig {
    pub half_life_ms: u64,     // curve half-life (ms); 0 disables decay
    pub floor: f32,            // importance floor (never decays below)
    pub decay_state_at: f32,   // below this the doc state becomes Decayed
    pub decay_confidence: bool,// decay confidence too (same factor, floor 0.0)
}
pub fn decay_importance(&mut self, now: u64, cfg: &DecayConfig) -> Result<usize, SgdbError>;
// importance decays exponentially with age (since last_reinforced or
// created_tick) toward `floor`, never rises; below `decay_state_at` the state
// becomes `Decayed` (active-only recall ignores; history via
// recall_historical). IDEMPOTENT for the same `now` (clock = input).

// ---- Consolidação por recorrência (item 2) ----
pub struct ConsolidateConfig {
    pub min_repeats: usize, // identical normalized text repeated N+ times
    pub min_len: usize,     // skip tiny episodes (bytes)
    pub max_new: usize,     // bounded churn per pass
}
pub fn consolidate_recurrences(&mut self, cfg: &ConsolidateConfig) -> Result<usize, SgdbError>;
// timestamped L2 episodics with the SAME normalized text (BM25 tokenize)
// repeated `min_repeats`+ → deterministic L3 fact
// md/L3/consolidated/<fnv1a>:016x VERBATIM of the oldest episode, with
// parent_ids (version_ids) + derived_from relation. Dedup: identical payload
// → no-op (no version bump); returns # of NEW facts.

// ---- Harness flush (ADR-0010, src/harness.rs) ----
// Upper layer supplies facts; core does not LLM-summarise. Archive/TTL
// require non-empty ScopeFilter (typically run=…). Anti-patterns auto-tag
// mom/anti-pattern. MCP: curate(op=commit_run|deprecate_run).
pub fn commit_run(&mut self, filter: &ScopeFilter, plan: &CommitRunPlan<'_>)
    -> Result<CommitRunReport, SgdbError>;
pub fn deprecate_run(&mut self, filter: &ScopeFilter, archive_episodic: bool,
    ttl_expires_at: Option<u64>) -> Result<DeprecateRunReport, SgdbError>;
pub fn consolidate_recurrences_scoped(&mut self, cfg: &ConsolidateConfig,
    filter: &ScopeFilter) -> Result<usize, SgdbError>;
pub fn remember_episodic_scoped(&mut self, user: &str, response: &str, now: u64,
    dims: &ScopeDims) -> Result<(String, String), SgdbError>;

// ---- Recall ponderado com breakdown (item 3) ----
pub struct RecallWeights { pub w_sem: f32, pub w_rec: f32, pub w_imp: f32,
                           pub w_conf: f32, pub w_src: f32 }
impl RecallWeights { pub fn legacy(w_sem: f32, w_rec: f32, w_imp: f32) -> Self; }
pub struct ScoreBreakdown { pub semantic: Option<f32>, pub recency: Option<f32>,
    pub importance: Option<f32>, pub confidence: Option<f32>,
    pub source: Option<f32>, pub total: f32 } // all penalties 0..1, lower = better
pub fn recall_weighted_full(&mut self, query: &[f32], k: usize,
    w: &RecallWeights, trust: &[(u8, f32)], now: u64)
    -> Result<Vec<Hit>, SgdbError>;
// per-signal weights + Hit.score_breakdown ALWAYS filled. trust: &[(node_id,
// reliability 0..1)] — nodes outside the map = 0.5 neutral (Sgdb::open uses
// node_id 1, not 0). recall_weighted delegates with RecallWeights::legacy
// (w_conf=w_src=0 → identical ordering, regression-tested).

// ---- Auditoria hash-chain + rollback (item 5, src/audit.rs, wire AUD1) ----
pub fn audit_checkpoint(&mut self, now: u64) -> Result<u64, SgdbError>;
// appends sys/audit/<seq:016x> link: prev_hash (FNV-1a of previous link),
// digest (FNV-1a of ordered md/+sys/meta|state|validity — sys/audit/ does NOT
// sign itself) and SNAPSHOT of the cognitive side-tables. Returns the seq.
pub struct AuditReport { pub entries: usize, pub chain_intact: bool,
    pub digest_matches_last: bool, pub last_seq: Option<u64> }
pub fn audit_verify(&mut self) -> Result<AuditReport, SgdbError>;
pub fn rollback_to(&mut self, seq: u64) -> Result<usize, SgdbError>;
// restores meta/state/validity from the snapshot + removes side-tables of
// memories created AFTER the checkpoint; PAYLOADS are NOT reverted (ADD-only;
// content undo = causal DAG) and a rollback marker closes the chain.

// ---- Write-path hardening (item 6) ----
// validate_written (internal) rejects key/scope/entity with `..`/`.` component,
// NUL/control (<0x20 or 0x7F), reserved `#` (sys/rel/ separator) or > MAX_KLEN
// — in remember_semantic, remember_text_with, set_scope, set_entities,
// Sgdb::put. SgdbError::Invalid with a STATIC message; nothing is written.

// ---- ADC-lite dual-path + state-first (v1.1.17) ----
// Candidate pool = top_k_f32(q) ∪ top_k_f32_minus_mean(q, corpus_mean);
// FP32 rescore ranks the union. Bitvecs / words_per_vec / era / S1 unchanged.
pub fn quantize_f32_minus_mean(query: &[f32], mean: &[f32]) -> Vec<u64>;
pub fn corpus_mean(&self, dim: usize) -> Option<Vec<f32>>;
// Engine::bq_top_k_f32_dual used by recall_impl / recall_impl_dims.
// Final sort: score-group (SCORE_TIE_MARGIN) → created_tick desc → score → key.

// ---- Derivação verificável + custo de open (v1.1.21, ADR-0011) ----
// Oráculo do estado DERIVADO: invariante fp(open) == fp(rebuild_indices()).
// ids do ART/BQ FICAM FORA (NEXT_ID é contador de PROCESSO), assim como órfãos
// do BQ e floats; o fingerprint resolve id → storage_key e hasheia a CHAVE.
// MCP: health(view=index) — opt-in, porque o custo é O(n log n).
pub fn index_fingerprint(&self) -> u64;
pub struct HealthReport { /* + opens, open_rebuild_ms_last, open_rebuild_ms_max */ }
// `Sgdb::validate` §5: counts de `corpus_sums` por igualdade EXATA, somas com
// tolerância relativa 1e-9 (adição f64 não é associativa — igualdade exata
// daria falso positivo em produção).

// ---- Fast-mount do índice derivado (v1.1.29, ADR-0009 §3, wire IDX1) ----
// Snapshot do estado derivado (art_keys sem ids, entity_index, indexed_dims,
// corpus_counts — somas f64 FORA e RECOMPUTADAS no mount —, bq_entries
// sk→bitvec, lexical completo) + fingerprint como oráculo. Monta SEM ler docs;
// divergência/corrupção/ausência → full rebuild (mesma garantia).
pub fn open_with_snapshot(node_id: u8, backend: impl Storage + 'static)
    -> Result<Sgdb, SgdbError>;
pub fn persist_index_snapshot(&mut self, now: u64) -> Result<(), SgdbError>; // sys/idx/snapshot
// ---- v1.2.0 (b): texto de uma memória sem N consultas de recall ----
// L3/L2/L1 → payload direto; L4/L5 → companion /L2/. Vazio se não há texto.
pub fn text_of(&mut self, key: &str) -> Result<String, SgdbError>;
// MCP: NEURAL_SGDB_INDEX_SNAPSHOT=off|auto|always (default off; auto/always →
// open_with_snapshot; persist no curate op=audit_checkpoint E auto-persist
// metrics-gated: writes desde o último persist >= MAX(8, open_rebuild_ms_last)).
// v1.2.0 (c) IDX2: snapshot PAGINADO — header 32B na key primária + chunks de
// 256 KiB em sys/idx/snapshot/p/%04x; blob IDX1 intocado; chunk faltando →
// rebuild. Teto novo: 16 MiB (64 KiB partes).

// ---- Recall adaptativo (v1.1.22, ADR-0012) ----
// O esforço é consequência da AMBIGUIDADE da fronteira do top-k, não de uma
// constante: degraus 1→4→8→16, `k+1` hits pedidos por degrau (sentinela) e
// parada quando |score(k) − score(k+1)| > SCORE_TIE_MARGIN no score CRU u32.
// Opt-in: escalar adiciona candidatos e pode mudar a ORDEM, logo o `recall`
// default fica intacto (`max_oversample = 1` degrada para o clássico).
pub fn recall_adaptive(&mut self, query: &[f32], k: usize, max_oversample: usize)
    -> Result<AdaptiveRecall, SgdbError>;
pub fn recall_adaptive_scoped(&mut self, query: &[f32], k: usize,
    max_oversample: usize, scope: &str) -> Result<AdaptiveRecall, SgdbError>;
pub struct AdaptiveRecall {
    pub hits: Vec<Hit>,
    pub oversample_used: usize,
    pub escalations: u8,
    pub boundary_decisive: bool,   // false = teto atingido com fronteira ambígua
    pub probe: RecallProbe,        // o "porquê" de boundary_decisive
}
pub struct RecallProbe { pub considered: usize, pub survivors: usize, pub budget: usize }
// RecallProbe::saturated(): orçamento esgotado ⇒ pode haver VÁLIDO além do pool.
// Sem isso, `survivors <= k` confundiria "store acabou" com "pool faminto".

// ---- Escopo: ScopeDims AUTORITATIVO (v1.1.24, ADR-0013) ----
// O `scope` legado (MDM1 v4) é o ESPELHO de `scope_dims.user` (MDM1 v7):
// `scope == scope_dims.user` é o invariante, e vale nos DOIS sentidos.
// `set_scope` faz write-through nos dois campos (os bytes de `sys/meta/`
// ficam canônicos); `set_scope_dims` já espelhava o contrário. A promoção do
// decode (legado → user quando as dims vêm vazias) PERMANECE — é o que mantém
// registros pré-v7 e payloads de peer corretos. Sem bump de MDM1: é
// canonicalização de escrita, não reinterpretação de bytes.
pub fn scope_of(&mut self, key: &str) -> Result<String, SgdbError>;      // projeção `user`
pub fn scope_dims_of(&mut self, key: &str) -> Result<ScopeDims, SgdbError>; // AUTORITATIVO
// validate() §6: "legacy scope disagrees with scope_dims.user" quando os dois
// campos vêm preenchidos e diferentes (só alcançável por meta montada à mão ou
// import de escritor divergente — o caminho de API é canônico).

// ---- Ledger de negativos (v1.1.24, ADR-0014, src/negative.rs) ----
// "O que já procurei e NÃO estava lá" — side-table
// `sys/negative/<fnv1a64(scope ‖ 0x1f ‖ query):016x>` (valor `NDG1`; NÃO é
// wire type — NMD1/TKLV intactos). Identidade = tokens do BM25 re-unidos
// (caixa/pontuação não fragmentam; acento e paráfrase ainda fragmentam).
pub struct AbsenceEntry { pub query: String, pub scope: String,
                          pub probes: u32, pub first_tick: u64, pub last_tick: u64 }
pub fn normalize_query(s: &str) -> String;                 // tokens BM25 re-unidos
pub fn negative_key(scope: &str, norm_query: &str) -> String; // largura fixa (regra 4 ART)
pub fn note_absence(&mut self, query: &str, scope: &str, now: u64) -> Result<u32, SgdbError>;
// reforça (probes++) em vez de duplicar; `first_tick` preservado; u32 saturante.
pub fn forget_absence(&mut self, query: &str, scope: &str) -> Result<bool, SgdbError>;
pub fn recall_absences(&mut self, scope: Option<&str>, limit: usize) -> Result<Vec<AbsenceEntry>, SgdbError>;
// `None` = só as globais (null-scoping); recentes primeiro (last_tick desc, key asc).
pub fn absence_count(&mut self) -> Result<usize, SgdbError>;
pub fn prune_absences(&mut self, now: u64, max_age_ticks: u64, max_remove: usize)
    -> Result<usize, SgdbError>;   // retenção do host; max_age_ticks == 0 DESLIGA
pub struct RecallLedger { pub hits: Vec<Hit>, pub absences: Vec<AbsenceEntry>, pub recorded: bool }
pub fn recall_with_ledger(&mut self, query_text: &str, k: usize,
    scope: Option<&str>, now: u64) -> Result<RecallLedger, SgdbError>;
// Probe lexical (sem embedding, ADR-0008) + ledger numa chamada. Sem hits ⇒
// registra/reforça (`recorded = true`); com hits ⇒ REMOVE a ausência
// (self-healing: o fato agora existe). O `recall` default NÃO tem efeito
// colateral — mutar uma leitura só por API que diz que escreve.
```

## Format decision (v0.6)

**NMD1 stays v1, byte-identical with `neural-os-core`.** Identity/provenance
metadata (`MemoryMeta`, incl. VectorClock overflow beyond 8 nodes) is NOT
serialized into the NMD1 record; it lives in the `sys/meta/<sk>` side-table
(the same pattern already proven by `sys/state/` and `sys/validity/`), is
attached by the engine on `get`, and travels with the doc on replication
(`Sgdb::put` preserves `doc.meta`). No format version bump was needed;
migration of pre-v0.6 records is lazy (identity is assigned on next put or
via `set_importance`/`set_confidence`).

## Injectable seams

| Seam | Today (kernel) | Becomes |
|------|---------------|---------|
| Clock | `k_nano::interrupts::TIMER_TICKS` | `now: u64` parameter on timestamped methods |
| CPU/SIMD | `k_nano::platform_probe::hw_info()` | `std::arch::is_x86_feature_detected!` on host; injectable `cpu_caps()` in no_std |
| Logging | `k_nano::slog_kai!` (serial) | internal macro + optional `log` hook |
| Storage | `k_nano::storage` (NVMe/RAM) | `Storage` trait (above) |

**Content seams (v1.1.2–v1.1.6)** — three seams share the same philosophy
*the provider declares, the core suggests*:

- **`Embedder`** (`src/embedder.rs`, no_std-safe zero-dep seam): a real model
  supplies embeddings on write and query. Whoever supplies them uses the SAME
  model on both sides; different dims don't cross-match (S1 guards loudly).
- **`entities`** (MDM1 v5): the upper layer declares the entity strings; the
  core NEVER extracts entities from text — 1-hop recall matches exact strings.
- **`content_type`** (MDM1 v6): the writer declares the stable label
  (`text`/`json`/`code`/`embedding`/`binary`); declared wins over the
  heuristic detector on read.
- **`scope_dims` / `model_id`** (MDM1 v7): multi-dim scope + embedding era
  label; NMD1 unchanged. Null-scoping (v1.1.20) also honors non-global dims.

## On-disk format (OS interop)

Byte-identical with neural-os-core / AIOS for **NMD1** and **TKLV** — see
[`interop-os.md`](interop-os.md). Golden: `golden_nmd1_bytes` ↔ OS
`golden_nmd1_bytes_match_neural_sgdb`.

- **Records:** `TKLV` (klen/vlen/crc32, tombstone V=0) and `TKCK` (checkpoint).
- **MemoryDoc:** `NMD1` (layer, key, 8-node VectorClock, payload, bitvec).
- **Contract:** a volume written by neural-os-core **is read** by neural-sgdb
  and vice versa. Formats are self-describing in the source code; this
  compatibility is an extraction acceptance requirement.

## Format versioning (P2)

Binary layouts are contracts — documented by byte offsets in the source
(`src/memory_doc.rs` for NMD1, `src/tickv.rs` for TKLV/TKCK) and pinned by
**golden byte tests**:

| Format | Golden test | Covers |
|--------|-------------|--------|
| NMD1 | `golden_nmd1_bytes` | magic, layer, klen/key, VectorClock 72B, plen/payload, bitflag |
| TKLV | `golden_record_bytes` | magic, klen/vlen u32le, CRC over key‖val, body pad 16, record pad 512 |
| MDM1 | `golden_mdm1_v8_layout_pins_authority_as_last_field` (+ `meta_v8_authority_roundtrip_and_v7_migration`, `meta_v1_decodes_with_slot_version_migration`) | side-table meta codec — **v8** (`version_id` [v2], `last_reinforced` [v3], `scope` [v4], `entities` [v5], `content_type` [v6], `scope_dims`+`model_id` [v7], `authority` [v8]) |
| FNV-1a 64 | `fnv1a64_known_vector` | offset basis + prime (vector `"a"` = `0xaf63dc4c8601ec8c`) |

**Cross-direction tests (P2):**
- OS → crate: golden bytes are derived from the OS spec (`crates/k_nano/src/
  storage/tickv.rs`); `scan_volume` re-parse proves the crate reads OS-written
  streams (incl. tombstones `TKL\0`/`vlen=0` and corrupt-hunt).
- crate → OS: `TickvFile` writes 512-aligned TKLV records byte-exact, with
  TKCK checkpoint fast-mount (`try_mount_from_ckpt`) and full `scan_volume`
  fallback; the OS mounts by full scan (`recover()`).
- A true bidirectional test running the OS's own reader on host is deferred
  until the OS publishes its TickvLite reader as a crate.

**Format changelog:** initial public release v0.1 — NMD1 and TKLV/TKCK as
extracted from the OS (ADR-0063). v0.7 — **MDM1 v1 → v2** (side-table meta
codec): adds `version_id` (per-version identity, Phase 3); v1 records decode
with `version_id = memory_id` (explicit migration, never silent). NMD1 and
TKLV/TKCK unchanged. Any layout change MUST bump a version marker and update
the golden tests in the same commit.

**MDM1 side-table meta codec (all backward-decodable, explicit migration):**
v3 (v0.9) adds `last_reinforced` (v1/v2 decode → 0); **v4** (v1.1.4 item 7)
adds `scope` (v1–v3 decode → `""`); **v5** (v1.1.4 item 10) adds `entities`
(v1–v4 decode → empty list); **v6** (v1.1.6 item 2) adds `content_type`
(v1–v5 decode → `None`); **v7** (v1.1.14, ADR-0007) adds `scope_dims` +
`model_id` (v1–v6 decode → dims vazias + `""`, e `scope != ""` legado promove
`user`); **v8** (1.2.2, triagem s413) adds `authority` (v1–v7 decode → `0`,
learned). Decode discipline: EVERY field advances `off`, even when the value is
the default (the v4/v5/v6 bugs were exactly this). NMD1 and TKLV/TKCK remain
untouched. **Mapa autoritativo versão → campo → default: `MIGRATIONS.md`
§"MDM1 — evolução dos campos".**

## Feature matrix (P2)

| Feature | Gates | Default |
|---------|-------|---------|
| `std` | base std support (`sgdb_log!` eprintln, `SgdbError: std::error::Error`) | ✅ |
| `file-storage` | `FileStorage` + `TickvFile` backends | ✅ |
| `simd-runtime` | `cpu_caps()` auto-detect via `std::arch::is_x86_feature_detected!` | ✅ |
| `p2p` | CRDT sync (`CrdtMemorySync`, `Transport`, `UdpTransport`) | ❌ opt-in |

`mcp_server` and `bench`/`stress` are examples (dev-dep `serde_json`);
`bench` and `stress` require `file-storage` (`required-features` in
Cargo.toml).

**CRDT transport security boundary:** the core is transport-agnostic
(`trait Transport`) and implements NO cryptography. `SignedEnvelope`
(payload + node identity + opaque `auth`) is the wire envelope for
*authenticated* transports (HMAC/ed25519/TLS, verified outside the core); the
shipped `UdpTransport` is an **unauthenticated development demo** that does
not use it — replace in production.

**Reference signed-transport flow (P2-3):** the `Signer`/`TrustStore`/
`SignedEnvelope` seam is exercised end-to-end in `trust.rs`
(`signed_transport_reference_flow`, p2p): sign → envelope → verify →
reject tampered payload → reject untrusted peer. The host plugs a real
signer (Ed25519/HMAC) at this boundary; the core stays crypto-free
(ADR-0006).

**Observability (P2-3, replaces `ready()`):** `Sgdb::health()` returns a
`HealthReport` (backend, node_id, storage probe, doc/BQ/RAM counts, open
conflicts, **scope distribution**, **indexed_embedding_dims**);
`Sgdb::scope_distribution()` and `Sgdb::recall_empty_hint()` help multi-agent
callers when scoped memories do not appear in global recall (mem0 null-scoping);
`Sgdb::ensure_doctrine(emb)` seeds the agent protocol text (`docs/doctrine.md`)
at `md/L4/nsgdb/doctrine` (scoped; idempotent). MCP injects the same text as
`initialize.instructions` and as resource `nsgdb://doctrine`. Resource
`nsgdb://session` is the MCP cold-start packet. MCP lists **5 tools**
(`remember`/`recall`/`health`/`curate`/`decide`); default recall is
**lexical** without a vector, **hybrid** with a real host embedder,
**semantic** with a caller `embedding` (v1.4.3); `contract.json` is the
machine-readable surface (resource `nsgdb://contract`).
`health(view=era)` is `era_report`; `health(view=tensions)` reports conflicts,
superseded keys, unseen scopes, and `scope_issues`.

`Sgdb::remember_semantic_with(RememberOptions)` returns `RememberOutcome` (key,
scope, entities, recall hint); `Sgdb::remember_text_with` writes **L3** without
opening a BQ era (ADR-0008). `Sgdb::set_default_scope` sets a tenant default
for hosts that omit `scope`. `Sgdb::validate()` runs integrity checks (storage
`md/` walk + NMD1 decode + cross-check derived indexes and side-tables)
returning every `ValidateIssue` found (empty = healthy). Both are
`no_std`-safe.

## CRDT per-layer merge policy (IMPLEMENTED v0.6)

`MergePolicy::for_layer(layer)` is the single point of truth (explicit table,
not one universal LWW rule):

| Layer | Policy | Semantics |
|---|---|---|
| L0 Sensory | `LocalOnly` | strictly local — remote never adopted (`Rejected`) |
| L1 Working | `LocalWorking` | local-only working memory |
| L2/L3 Episodic | `MultiValueRegister` | concurrent versions BOTH retained |
| L4 Semantic | `CausalLwwWithHistory` | causally-dominant wins; older superseded |
| L5 Procedural | `ControlledLww` | LWW with safeguards, history preserved |
| L6 Reserved | `Reserved` | no merge semantics defined |
| L7 Identity | `ControlledLww` | controlled identity state |

The policy is consulted at two levels: version sync
(`apply_remote_version_with_policy`; local layers return `MergeVerdict::Rejected`)
and record merge (`Sgdb::merge_remote_trusted`/`merge_remote_verified` —
Applied/Stale/Duplicate/Conflict/Rejected; o `merge_remote` sem atestação
recusa, AUD-W1-03). **Concurrent same-key memories are never silently overwritten** —
`merge_remote_trusted` returns `Conflict`, preserves the local value and leaves the
resolution to the cognitive layer (roadmap Phase 14/15).

## Causal DAG (v0.7 — Phase 3)

- **`MemoryMeta.version_id`** — per-version identity, distinct from
  `memory_id` (stable slot identity). Every local overwrite of a slot
  advances `version_id` and records the previous version in `parent_ids`
  (lineage). Replicated docs keep the creator's version.
- **`sys/version/<version_id>`** reverse index → (storage key + the version's
  OWN meta), so a parent resolves to the version it actually was, not the
  slot's current meta. Derived state: written on persist, rebuilt on
  `rebuild_indices`, removed on delete.
- **`Sgdb::version_of(key)` / `Sgdb::lineage(key)`** — current version id and
  the causal chain (version_id, memory_id, key, source, created_tick,
  parents per entry; cycle-guarded). `supersede` links the current version;
  `HitProvenance.version_id` exposes it in recall.

## Replication primitives (v0.6)

- **`MemoryRecord`** — one memory as a unit: doc NMD1 + `MemoryState` +
  validity window + `MemoryMeta` (identity/provenance). Wire `MDR1`,
  bounds-checked decode (never panics).
- **`Sgdb::export_record(key)` / `Sgdb::import_record(record)`** — export a
  record with its side-tables; import WITHOUT ticking the local clock (the
  receiver never becomes an author of someone else's memory). Pre-v0.6
  records get a deterministic identity derived from the clock's author.
- **`Sgdb::merge_remote(record)`** — recusa SEMPRE (AUD-W1-03): um MDR1 sem
  procedência não pode forjar `authority`. A entrada é
  `merge_remote_verified(record, signer)` (transporte assinado) ou
  `merge_remote_trusted(record)` (o próprio host) — policy-aware (tabela acima).
- **`MemoryDelta` / `MemorySnapshot`** — wire codecs (`MDLT`/`MSNP`) that
  carry `Vec<MemoryRecord>`, replacing the pre-v0.6 stubs (`docs: Vec<u8>`).
  **Wire-safety (P1-2)**: every wire type (`ConflictRecord`, `MemoryDelta`,
  `MemorySnapshot`, `SignedEnvelope`, `CrdtState`) exposes `try_encode() ->
  Result<Vec<u8>, &'static str>` which validates every length/count field
  before casting — a field that does not fit the wire format returns `Err`
  instead of silently truncating (which would desynchronize the stream on
  decode). `encode()` remains as the infallible convenience (panics on
  overflow); production write paths use `try_encode()` and propagate the
  error. `decode()` stays bounds-checked (never panics).
- **`CrdtMemorySync::missing_after(peer_versions)`** — the causal range a
  peer lacks (what to request in a delta protocol).
- Version 0 packets are ignored (a relay node's heartbeat never creates
  phantom conflicts); `local_version` counts only own writes.

## Anti-entropy (v0.7 — Phase 6)

- **`CrdtMemorySync::announce()` / `known_clock()` / `node_id()`** — the
  full known clock (own version + relayed peer versions) is what each node
  publishes each round; versions and records cross intermediate nodes
  (gossip/relay).
- **`Sgdb::keys_for_clock(node, counter)`** — derived index `(node, counter)
  → storage keys`: the docs of a specific causal version, the basis of the
  directed pull. Rebuilt on `rebuild_indices`, removed on delete.
- **Directed pull of the missing causal range** — for each announced
  `(node, v)` the receiver pulls only `known+1..=v`, so a peer joining after
  several writes fetches the whole series and repeated sync is idempotent.
- **`CrdtState` (`state()` / `restore()`)** — durable replication metadata:
  node identity, local counters, known peer versions (wire `CRDT`,
  bounds-checked). `restore` refuses a foreign node_id. Persist via
  `Sgdb::read_side_bytes`/`write_side_bytes` (e.g. `sys/crdt/…`) so a
  restarted node does not regress its clock.
- **One logical write = one causal version** — `remember_semantic` writes its
  L2 text companion under the same counter as L4 (`put_companion`), keeping
  the CRDT version aligned with the per-doc clock (without this the directed
  pull loses companion docs).

## L6 associative memory (v0.8 — Phase 8)

- **`RelationKind`** — `RelatedTo`, `Causes`, `Supports`, `Contradicts`,
  `DerivedFrom`, `Supersedes`. Memory-native relations: persisted in
  side-table `sys/rel/<kind>/<a>#<b>` (storage = source of truth) and
  indexed in the ART (forward `rel/…` + reverse `rev/…`, derived, rebuilt
  on open, pruned on delete — a deleted memory never keeps topology).
- **`Sgdb::associate(a, rel, b)`** — asserts `a --rel--> b` (idempotent;
  rejects keys containing the reserved `#`). **No inference**: the upper
  layer (agent/LLM) asserts, SGDB stores.
- **`Sgdb::related_to(key)`** — both directions, all kinds, deterministic by
  `(kind, target)`. **`causes` / `supports` / `contradicts` /
  `derived_from(key)`** — outgoing targets per kind.
- Relations survive reopen (reindexed from storage); no doc is required for
  either endpoint.

## Provenance-aware recall (v0.8 — Phase 9)

- **`recall(query, k)` defaults to ACTIVE memories only** — `Superseded` /
  `Archived` / `Decayed` / `Invalidated` are filtered *before* ranking (they
  never consume top-k slots). A superseded memory is never silently
  presented as active.
- **`recall_historical(query, k)`** — includes inactive memories with
  `Hit.provenance.state` exposed (explicit historical query). Same for
  `recall_lexical` vs `recall_lexical_historical`.
- `recall_at` (validity) composes on top; `recall_weighted` and
  `rag_context` inherit the active-only default.

## Lifecycle engine (v0.8 — Phase 15/16)

- **`MemoryLifecycle::new(config)` / `tick(&mut db, now)`** — deterministic
  (`now` is explicit; no hidden wall clock, no background thread; the caller
  schedules). Returns a structured `LifecycleReport` (tick, committed,
  promoted, semanticized, archived, decayed).
- **`LifecycleConfig`** — `l1_commit_after_ticks`, `l2_to_l3_importance` /
  `l2_to_l3_min_age_ticks`, `l3_to_l4_importance` /
  `l3_to_l4_min_age_ticks`, `decay_per_tick` (0.0 = off),
  `decayed_below`, `archive_superseded_after_ticks` (None = off).
- Transitions per tick: **L1→L2 commit** (origin Archived), **L2→L3
  promotion** (importance + age), **L3→L4 heuristic semanticization** (the
  L4 doc is created WITHOUT a bitvec — embeddings are the upper layer's job;
  the core never generates semantic representations), **decay**
  (importance decays; below threshold → `Decayed`, never deleted),
  **archive** (aged superseded → Archived). **L4→L5 is never automatic**
  (proceduralization requires explicit upper-layer/HITL decision).
- Every promotion wires `parent_ids += [source version]` and the L6
  relation `new --derived_from--> old` (causal DAG + topology).
  Idempotent: a source is only promoted while `Active`.
- **`Sgdb::add_parents(key, ids)`** — appends lineage parents to a memory's
  meta (also the base of v0.9's `merge_memories`).

## Conflict model (v0.9 — Phase 14/15)

- **`ConflictRecord`** — first-class conflict: deterministic `conflict_id`
  (FNV-1a 128 over subject + sorted candidates), `subject` (storage key),
  `candidates` (version IDs), `nodes` (source nodes), `created_tick`,
  `status` (Open/Resolved), `resolved_winner`, and `records: Vec<Vec<u8>>`
  (MDR1-encoded `MemoryRecord` per candidate, parallel to `candidates`) —
  evidence is self-contained: resolving does not require re-fetching the
  remote node. Wire `CFL1 v1`, bounds-checked decode.
- **`Sgdb::merge_remote_trusted`/`_verified`** — on CONCURRENT verdict, upserts a
  `ConflictRecord` in `sys/conflict/<id>` with both candidates' evidence;
  re-delivery of the same concurrent pair upserts (never duplicates).
- **`Sgdb::conflicts()` / `conflict(id)` / `dismiss_conflict(id)`** —
  enumerate open/resolved conflicts, inspect, or clean up after resolution.
  **Convergence note (P2-1)**: a `ConflictRecord` is LOCAL evidence, created
  where the concurrent merge happened — it is NOT the replication unit
  (`MemoryRecord` MDR1), so conflict records do not necessarily converge
  across a mesh. What converges is the causal content (byte-identical
  `MemoryRecord` per key in all nodes) plus no-lost-version (each author
  keeps its own value). Convergence is verified by random-topology mesh
  tests (LCG-generated directed graphs, partitions/rejoins).
- **`Sgdb::resolve_conflict(conflict_id, winner_vid)`** — explicit
  upper-layer decision: imports the winner's `MemoryRecord` via evidence,
  sets it as the current version of the slot (`version_id = winner_vid`),
  appends all losers to `parent_ids` (causal lineage), marks the conflict
  `Resolved`. Idempotent (already Resolved = `Ok`). Winner validation:
  must be a candidate or `Err`.
- **`engine.put_conflict` / `get_conflict` / `list_conflicts` /
  `delete_conflict`** — raw side-table helpers (`sys/conflict/<id>`).
- The core never decides semantic truth; it detects, preserves, and executes
  explicit decisions.

## Cognitive API (v0.9 — Phase 12/17/23)

- **`reinforce(key, delta)`** — `importance += delta` (clamped [0, 1]);
  `last_reinforced = own_counter` (MDM1 v3). Does NOT tick the clock —
  reinforcement is local cognitive metadata. Persisted in `sys/meta/`.
  Decay (v0.8 lifecycle) uses importance, so reinforced memories decay
  slower.
- **`forget(key)`** — archives a memory (`MemoryState::Archived`). History
  is preserved (accessible via `recall_historical`, `lineage`); the memory
  is removed from default active recall. For physical removal, use
  `delete`.
- **`explain(key)` → `MemoryExplanation`** — structured, machine-readable
  explanation of a memory's current state: `key`, `layer`, `state`,
  `memory_id`, `version_id`, `source`, `confidence`, `importance`,
  `created_tick`, `last_reinforced`, `parents`, `validity`, `children`
  (versions that list this as parent — derived from the `sys/version/`
  index). No human-readable narrative: the upper layer formats.
- **`transfer_to(key, target_layer)`** — moves a memory to another layer
  with full lineage: the new doc gets `parent_ids += [source version_id]`
  and the L6 relation `new --derived_from--> old` is asserted; the source
  is archived (never deleted). Idempotent (same layer = no-op). Generalizes
  lifecycle promotion for arbitrary layer moves.
- **`merge_memories(a, b, target)`** — creates a new memory C at `target`
  (or auto-generated key) with `parent_ids = [A.version_id, B.version_id]`,
  payload = A payload + 0x1F separator + B payload, `importance = max(A, B)`,
  `confidence = max(A, B)`. A and B remain intact (history preserved).
  Roadmap Phase 16 — no semantic merging; concatenation + lineage.
- **`engine.add_parents(sk, parents)`** — low-level lineage append
  (also the base of `merge_memories` and lifecycle promotion).
- **`engine.scan_versions()`** — iterates `sys/version/` index;
  returns `(version_id, storage_key, MemoryMeta)` tuples (used by `explain`
  for children enumeration).
- **`engine.own_counter()`** — current own-clock watermark (used by
  `reinforce`).
- **`MemoryExplanation`** struct — `key`, `layer`, `state`, `memory_id`,
  `version_id`, `source`, `confidence`, `importance`, `created_tick`,
  `last_reinforced`, `parents`, `validity`, `children`.

## What does NOT go public

- **OS namespaces:** `hanr/`, `pkg/`, `audit/`, `sys/`, `hw/` are AIOS-specific
  and stay internal to the kernel. The community crate exposes only the memory
  model (`md/L0`–`md/L7`).
- **CRDT sync (network):** becomes the optional `p2p` feature — degrades to
  local-only when off.
- **OS residuals:** 10M/100k benchmark, HW kill-9, AVX-512 CI — are parent-OS
  goals; the crate publishes its own benchmarks when they exist.

## Example (README showcase)

```rust
use neural_sgdb::{Sgdb, FileStorage};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut db = Sgdb::open(FileStorage::open("agent_memory.db")?)?;

    db.remember_exchange("how's the weather?", "sunny, 24 degrees")?;
    db.remember_semantic("turn:1", "sunny weather in sao paulo", &emb)?;

    let hits = db.recall(&query_emb, 5)?;
    let ctx = db.rag_context(&query_emb, 3)?;
    println!("{ctx}");
    Ok(())
}
```

## Migration map (internal → public)

| Internal (`k_ai::sgdb`) | Public (`neural_sgdb`) | Change |
|--------------------------|--------------------------|--------|
| `init_global(1)` / `ensure_ready()` | `Sgdb::open(backend)` | global static → instance |
| `remember_exchange(u, r)` | `Sgdb::remember_exchange(u, r)` | wrapper |
| `remember_semantic(k, t, emb)` | `Sgdb::remember_semantic(k, t, emb)` | wrapper |
| `recall_semantic(q, k) -> (Vec<(String,u32)>, &'static str)` | `recall(q, k) -> Vec<Hit>` | return type |
| `rag_context(q, k) -> String` | `rag_context(q, k) -> Result<String>` | error |
| `remember_fact(f)` (uses TIMER_TICKS) | `remember_fact(f, now)` | injected clock |
| `put_kv` / `get_kv` | via `Storage` trait | backend |
| `slog_kai!` | internal `log` macro | seam |
| `store::ns::{hanr,pkg,...}` | removed | OS-only |

## Extraction acceptance criteria

- [x] `cargo test` in the neural-sgdb repo passes (host) with `InMemory` + `FileStorage` + `TickvFile`
- [x] `cargo check --no-default-features --target x86_64-unknown-none` passes (no_std, alloc-only, zero deps)
- [x] `FileStorage` roundtrip: put → reopen → get, survives a simulated crash
- [x] **Document interop (v0.1):** `MemoryDoc` (NMD1) — encode/decode
      byte-identical to the OS (`crates/k_ai/src/sgdb/memory_doc.rs`); a
      document written by one is read by the other
- [x] **Storage interop (v0.1.1):** byte-exact TKLV/TKCK codec of the OS
      TickvLite in `src/tickv.rs` (`encode_record`/`scan_volume`/`encode_ckpt`/
      `fnv1a64`) + `TickvFile` backend (512-aligned records, IEEE CRC32 over
      key‖val, tombstone `TKL\0`/`vlen=0`, EOF all-0x00/0xFF). Verified by a
      golden bytes test + `scan_volume` re-parse (same semantics as the OS
      `recover()`) + InMemory parity. Note: `TickvFile` writes TKCK
      checkpoints (v0.7+) with fast-mount (`try_mount_from_ckpt`, FNV-1a index
      check, per-entry CRC + stale check, ckpt-must-be-last) and a full
      `scan_volume` fallback; GC/compaction rewrites live set + ckpt + atomic
      rename.
- [x] Zero `k_nano` / kernel dependency in the crate code

## Note — relationship with the OS (Mode 1)

Separate repo, independent evolution. neural-os-core **keeps** its internal
`k_ai::sgdb` (AGPL) — there is no wiring (path dep or version) at this point.
The two compatibility points are: **NMD1 document format** (byte-identical) and
**TKLV/TKCK storage format** (`src/tickv.rs`, byte-exact). If the OS ever
consumes the repo's product, it will be via a published crates.io version, not
filesystem coupling.
