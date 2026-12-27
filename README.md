# neural-sgdb

**Persistent, transferable memory database for AI agents.**

> Memories, not data.

`neural-sgdb` is a memory substrate for AI systems: what it stores, syncs and
transfers are **memories** — with cognitive layer, vector clock and identity —
not generic data packets.

Born inside [neural-os-core](https://github.com/msrovani/neural-os-core), a
bare-metal OS with AI from boot, this project is the independent extraction of
its memory management system (SGDB) for community use.

## What it does

- **8 memory layers (L0–L7):** Sensory → Working → Short/Long-term Episodic →
  Semantic → Procedural → Identity
- **Semantic `remember` / `recall`:** binary-quantized vector search (BQ) with
  SIMD dispatch (AVX-512 / AVX2 / scalar), no external dependencies (no FAISS,
  no HNSW)
- **Memory transfer between nodes:** CRDT synchronization (last-write-wins) —
  memories travel between agents/instances with versioning, not packets
- **Power-loss safe persistence:** append-log with CRC; memory survives
  crash/restart (checkpoint/restore)
- **O(k) key/fact lookup:** ART (Adaptive Radix Tree) index Node4→16→48→256,
  no rebalancing
- **`no_std` + `std`:** runs on bare-metal and host applications — one core

## Why memories?

AI agents today have ephemeral context. `neural-sgdb` gives them a persistent
brain: memory layers with real semantics, microsecond semantic recall and the
ability to **transfer memories between instances** — no SQL, no traditional
filesystem, no external runtime.

## Status

**v1.8.5** - compartilhamento entre instâncias MCP no mesmo DB: broker local (`<db>.broker`, loopback + token) faz a 2a instância virar proxy do writer único; o dono fica vivo com peers; fail-closed se o broker não responder. Inclui o recheck de usabilidade do agente IDE (`decide` explica o shape no erro, `recall` 0 hits traz `hint`+`scopes_with_memory` no `structuredContent`, `memory://{layer}/{key}` documentado + L4/L5 devolve o texto companion), hot test 258/0; **v1.7.8**: **"cosseno forjado pelo clamp" (campanha adversarial)**: embeddings
com `f32::MAX` legítimo faziam `nq*nd` saturar f32 → `cos = dot/1e-8 = ±inf` →
clamp ±1 forjava cosseno perfeito (o real era ~0.6) e o ranking corrompia por
tie-break. Fix: normalização **max-abs** no rescore (o cosseno é invariante à
escala; sem polyfill novo). A release do hot test no ambiente — **hot test no ambiente real**: um doc
com `index_key=true` era
pesquisável **só pelo nome** — o `lexical.add(&sk, &sk)` (upsert com `remove`)
apagava os tokens do PAYLOAD indexados pelo `index_doc` (bug do ISSUE 12,
vivo desde a 1.4.4). Agora os key-terms entram como postings extras no mesmo
doc (`add_key_terms`): payload e nome pesquisáveis. E o **sanitizador de
recuperação com lacuna**: o recovery gap-aware (W1-11/12) pulava o record
corrompido e preservava a `sys/meta/` de um doc perdido → side-table órfã no
open; o rebuild agora sanitiza (a side-table morre com o doc). A release de Onda 4 — **fim do "embedding fantasma" + auditoria tríade portada**: um L4/L5
**sem bitvec** agora é "semanticização pendente" e **não entra mais no pool
vetorial** (antes os bytes do texto eram reinterpretados como f32 — lixo no BQ,
média ADC-lite enviesada e `payload_type=Embedding` que não existia); `sim_vec`
é **cosseno de verdade** (faltava o `sqrt` — servia `cos/(‖q‖·‖d‖)`, 16–36x menor
para embeddings não unitários), NaN/Inf em embedding declarado é **rejeitado no
choque único de escrita** (`put_inner` — `put`/`merge_remote`/`import_record`
desviavam do `check_embedding`), decode MDM1 **saneia**
`confidence`/`importance` (NaN não se perpetua via `reinforce`/`feedback`),
**delete do primário L4/L5 cascata para o companion `/L2/`** (o texto de memória
purgada não sobrevive mais em nenhuma rota), marcador de rollback vai no **tip
do ledger** (append-only — rollback antigo sobrescrevia elos posteriores), teto
em `crdt::conflicts` + cap no drain UDP, **`INDEX_SNAPSHOT=auto` não destrói
mais db `.tk`** (backend aberto uma vez por extensão), `[profile.release]` com
LTO + `overflow-checks`. **A release de Onda 3** — **BM25 real + auditoria ancorada + ANN medido e recusado** (Onda 3 de
`docs/AUDIT-1.7.1.md`): o lexical passou a ser **Okapi BM25** de verdade
(`k1=1.2`, `b=0.75`, IDF no formato do Lucene, penalidade de comprimento) com
`search`/`search_fast` no MESMO scorer; a audit chain ganhou marca de cauda
(`sys/audit/head`) e verificação ANCORADA (`audit_verify_anchored`,
`tail_truncated`/`anchor_ok` no MCP); o passo ANN+re-ranking foi **medido** em
10k×256 e **recusado** (o pool satura em 40% — números e veredito em
`BENCHMARKS.md`); o harness de crash-consistency virou permanente
(`tests/fault_injection.rs`). **v1.7.1** fechou os limites de entrada/saída do
MCP (linha de 8 MiB, clamp de `k`, paginação), o glob de trigger em DP e o lock
do DB pelo SO. A linha 1.7.0 trouxe **resolucao real + foco/atencao (EXPERIMENTAL) + performance medida**: a cadeia de resolucao deixou de ser decorativa (layout `sys/resolution/<id>/<tick>`, produtor no `put_inner` para L4/L5, `changes_since(include_resolution=true)` no mesmo stream por tick) e o **foco/atencao** entra marcado como **EXPERIMENTAL** — `curate op=set_attention|ack_attention|attention`, `health(view=attention)`, `remember.attention*`, side-table `ATN1`, estado derivado, e **recall intocado** (foco != relevancia; rubrica e criterio de remocao em `docs/attention-experimental.md`). Performance **medida** (`examples/bench_hotpaths.rs`): varredura de docs no rebuild 7-13x mais rapida (`scan_prefix_visit`), indice lexical com reverso `doc->termos`, BQ dual numa passada; numeros reais (inclusive o resultado modesto) em `docs/BENCHMARKS.md`. O `recall` adaptativo tambem passa a ser exposto por flag (`adaptive=true`, default off). A linha 1.6 trouxe o **`compact` honesto de ponta a ponta**: o `TickvFile` agora compacta pelo trait (`live set` + TKCK + rename atômico, o volume TKLV encolhe de verdade) e `curate op=compact` devolve `structuredContent {compacted, supported, backend}` — backend sem compactação responde `supported:false` em vez de fingir. A release anterior trouxe o **`curate op=compact` de verdade** (o forward atravessa o `Box<dyn Storage>`) + **fricções do uso real fechadas**: o probe de `if_exists` decide no
**escopo do write** (não no pool global), o **CAS cobre `author=system`** (o parse
subiu para antes do early-return), `remember_episodic` devolve
`structuredContent {user_key, asst_key}` e 0 hits filtrados vêm com `hint` do
escopo aplicado. Mais **`curate op=compact`** (o `gc` remove docs; só `compact`
encolhe o `.db`) e `gc` de volta a **`stable`**. Substrate **agêntico** (MCP 5 tools contract **1.8.5**, doutrina,
hits tipados, TTL/GC, timeline, ANN) + **ativação por contexto** (**trigger
rules por caminho de arquivo** — `curate op=set_trigger` + `recall(path=)`,
ADR-0020) + **aprendizado por trajetória** (`remember_episodic` + `feedback`
pelo desfecho real, ADR-0019) + **cold-start em 1 chamada**
(`recall(all_scopes=true)` pelos escopos descobertos) + **escopo na ativação
por caminho** (v1.5.7) + **ADC-lite** + telepatia **2-DB** +
**host harvest** + **ADR-0010 harness** (`commit_run` / `deprecate_run` /
**`promote_run`** — fork/merge de memória por scope run, `mom/anti-pattern`) +
**null-scoping `ScopeDims`** + **integridade do índice
derivado** (`index_fingerprint`, ADR-0011) + **recall adaptativo** (ADR-0012) +
**`ScopeDims` autoritativo** (ADR-0013), **ledger de negativos** (ADR-0014),
**batch write + dedup guard** (`memories[]`, `if_exists`) e **write path
agêntico** (v1.2.0). Extensão de browser / Store **estacionadas**. Crate em
`Cargo.toml`: **1.8.5**.

- `cargo test --lib` on host: **541** (p2p **557**, no_std **453**; `multi_agent` **21**)
- hot test MCP: **258/0**; `agent_protocol`: **25/0**
- `cargo check --no-default-features --target x86_64-unknown-none`: **clean**
- **Concorrência** (`bench_concurrent`, Gap 0 do seekdb): mediana sub-ms em
  write E recall (write→search imediato confirmado), P50 write ~0.5 ms /
  recall ~0.9 ms; P99 não-flat (Mutex global + flush TKLV) — honesto e
  instrumentado, ver [`BENCHMARKS.md`](BENCHMARKS.md)
- Playbooks: [`docs/agent-self-program.md`](docs/agent-self-program.md),
  [`docs/harness-prompts.md`](docs/harness-prompts.md),
  [`docs/interop-os.md`](docs/interop-os.md) (NMD1/TKLV ↔ neural-os-core)
- **Typed hits (v1.1.6)**: o recall devolve, por hit, `path` (semantic/
  lexical/entities), `content_type` (Text/Json/Code/Embedding(dim)/Binary),
  `payload_type` (o datum REAL do primário — `Embedding(dim)` para L4/L5),
  `score` bruto, `matched_terms` (grounding BM25), `validity` e `rel`
  (companion → primário). Projeção prosa só para Text/Json/Code — embeddings e
  binários NUNCA passam por `from_utf8_lossy`. **Seam de write**
  (`set_content_type`, MDM1 v6): quem fornece declara o rótulo estável e
  `declared wins` sobre o detector. **MCP `format=json`** devolve hits
  estruturados para consumo máquina. Exemplo ponta a ponta:
  `examples/two_ai_protocol.rs` (16/16 checks).
- **Recall stack**: BQ coarse → FP32 rescore, SIMD hamming (AVX-512/AVX2/
  scalar), auto-oversample by dimensionality, `recall_oversampled`,
  `recall_weighted` (recency·importance·semantic), `recall_lexical` +
  `recall_hybrid` (BM25 dual-path), `MihIndex` (multi-index hashing,
  sub-linear candidates), `recall_temporal` (bi-temporal intent),
  `recall_entities` (1-hop), `rag_context_reranked` (ancoragem lexical,
  `anchors=N`)
- **Storage**: `Storage` trait + `InMemory` + `FileStorage` (CRC32 append-log,
  persistent lazy handle ~38x, durability levels, durable atomic compaction —
  `FileStorage::compact`: fsync do tmp + diretório no Unix) +
  `TickvFile` (byte-exact TKLV **with TKCK checkpoint fast-mount + GC/compact**
  + in-place `TKL\0` invalidation)
- **Memory semantics**: 8 layers L0–L7, `MemoryState` lifecycle (incl.
  `Decayed`), temporal validity window (`sys/validity/` —
  invalidate-not-delete), physical `Sgdb::delete` (tombstone + index
  removal, distinct from logical state), **memory identity + provenance**
  (`memory_id`, source, confidence, importance, parent_ids, scope, entities,
  content_type in `sys/meta/`, exposed as `Hit.provenance`), **dynamic
  VectorClock** (8-node fast path + bounded overflow registry, NMD1 stays
  byte-identical), CRDT sync with conflict preservation + delta sending
  (`p2p`), **replication units** (`MemoryRecord` carries doc + state +
  validity + provenance; `export`/`import`/`merge_remote`), **per-layer merge
  policy** (L2/L3 multi-value, L4 causal-LWW-with-history, L0/L1 local-only),
  a **3-node partition/rejoin test harness**, and **anti-entropy** (v0.7):
  clock announce/gossip through relay nodes, directed pull of the missing
  causal range (`keys_for_clock`), durable `CrdtState` for restart-safe
  clocks, **L6 associative memory** (associate/related_to/causes/supports/
  contradicts/derived_from on ART), **provenance-aware recall** (default =
  active only; historical opt-in) and a **deterministic `MemoryLifecycle`**
  (commit/promote/semanticize/decay/archive with no hidden wall clock),
  **first-class conflict model** (deterministic id, MDR1 evidence per
  candidate, `resolve_conflict` via evidence, `dismiss_conflict`),
  **cognitive API** (`reinforce`/`forget`/`explain`/`transfer_to`/
  `merge_memories`/`conflicts`/`resolve_conflict`/`feedback`/`diary`/
   `profile`/`expire_old`) and **MCP 5 tools** (`remember`/`recall`/`health`/`curate`/`decide`;
   `health`/`validate` observability, `era_report`, `remember_episodic`,
   retrieval modes semantic/lexical/hybrid, `recall_temporal`,
   `recall_entities`, ServerInfo v1.5.7, curate ops de metadado cognitivo: `decay`/`consolidate`/`audit_checkpoint`/`audit_verify`/`rollback_to`, + `set_trigger`/`forget_trigger`/`triggers` e `recall(path=)` — **ativação por contexto**, ADR-0020) + **write-side era guard** (S1 no
   write também — `remember_semantic` fora da era do corpus vivo é `Invalid`)
   + **seams de conteúdo** (`Embedder` trait, `entities`, `content_type` —
   quem fornece declara) + **security hardening 11→1** (`engine.put_inner` choke central, `validate_written`, `WasmStorage` bounds, `MCP -32601`)
- **Interfaces**: MCP server with `memory://{layer}/{key}` + `nsgdb://doctrine`
  + `nsgdb://session` (+ `nsgdb://contract`, v1.4.3) resources, `nextCursor`
  pagination, **5 tools** (`remember`/`recall`/`health`/`curate`/`decide`;
  40 legacy names as `tools/call` aliases — `stable`/`deprecated` em
  `contract.json`); `cargo run --release --example stress` (100k-op stress) and
  `--example bench`
- Full API contract in [`docs/api.md`](docs/api.md)
- Architecture + status in [`docs/architecture/`](docs/architecture/) and
  [`docs/implementation-status.md`](docs/implementation-status.md)

The reference implementation runs on bare-metal in the parent OS
(`k_ai::sgdb`, AGPL); this repo evolves separately (MIT OR Apache-2.0).

## Quick start

```rust
use neural_sgdb::{Sgdb, FileStorage};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut db = Sgdb::open(FileStorage::open("agent_memory.db")?)?;

    // L1 + L2 (RAM; persiste com checkpoint)
    db.remember_exchange("how's the weather?", "sunny, 24 degrees")?;
    db.checkpoint()?;

    // L4 semântico — embeddings fornecidos pelo caller
    let emb = vec![1.0, -1.0, 1.0, -1.0, 1.0, -1.0, 1.0, -1.0];
    db.remember_semantic("turn:1", "sunny weather in sao paulo", &emb)?;

    // recall: BQ + FP32 rescore, auto-oversample; variantes ponderada/híbrida
    let hits = db.recall(&emb, 5)?;
    let recent = db.recall_weighted(&emb, 3, 1.0, 1.0, 0.5, 1000)?;
    let lex = db.recall_lexical("sunny weather", 3)?;

    // hits TIPADOS (v1.1.6): path/content_type/payload_type/score/matched_terms
    // — o consumidor máquina sabe QUE datum é e COMO parseá-lo
    for h in &hits {
        match h.content_type {
            neural_sgdb::ContentType::Embedding(dim) => { /* re-usa o vetor */ }
            neural_sgdb::ContentType::Json => { /* parseia verbatim */ }
            _ => { /* prosa */ }
        }
    }

    // L3 fato temporal + janela de validade (invalidar-não-deletar)
    db.remember_fact("user prefers dark mode", 42)?;
    db.set_validity("md/L3/ts/000000000000002a", 0, 1000)?;

    let ctx = db.rag_context(&emb, 3)?;
    println!("{ctx}");
    Ok(())
}
```

More: `cargo run --release --example bench` (benchmarks), `--example stress`
(100k-op stress), `--example mcp_server` (MCP), `--example two_ai_protocol`
(máquina→máquina: IA-A grava datum declarado, IA-B lê tipado, 16/16 checks),
`--example agent_protocol` (protocolo de decisão), `--example
memory_arena_eval` (utilidade da memória), `--example host_scheduler` (governança) + `--example backfill_helper` (L3→L4), `cargo run --manifest-path crates/nsgdb-embed/Cargo.toml --example demo` (embed local), and **telepathy** —
`cargo run --release --example p2p_telepathy --features p2p` exchanges
memories between two `Sgdb` instances via CRDT version sync + record pull
(`export_record` → `merge_remote` — state/validity/lineage travel too;
two instances converge with no central server). The crate doc
(`cargo doc --open`) is a runnable tour of the whole API.

**How the memory sync really works** — [docs/telepathy.md](docs/telepathy.md)
(EN) / [docs/telepathy-pt.md](docs/telepathy-pt.md) (PT-BR): the CRDT model,
the two-instance convergence flow, the honest cost (eventual consistency, no
global order, conflict preservation) and how an AI at the root of the process
arbitrates the preserved conflicts.

## Checklist pós-clone

```bash
git clone https://github.com/msrovani/neural-sgdb.git && cd neural-sgdb
git config user.name "Seu Nome"    # ver CONTRIBUTING.md
git config user.email "seu@email.com"
powershell -File scripts/mcp-install.ps1   # ou: bash scripts/mcp-install.sh
cargo test
cargo test --test multi_agent   # suíte multi-agente (isolamento/estado)
powershell -File scripts/mcp-smoke.ps1     # Windows; bash scripts/mcp-smoke.sh no Linux
```

No Windows, use `scripts\mcp-server.ps1` no lugar do `.sh`. Detalhes MCP:
[`docs/MCP.md`](docs/MCP.md) · reload: [`docs/MCP-RELOAD.md`](docs/MCP-RELOAD.md).

## MCP (AI agents)

Guia completo: **[`docs/MCP.md`](docs/MCP.md)** (Cursor/Windows, smoke test,
embedder HTTP, troubleshooting).

`cargo run --release --example mcp_server` exposes **5 tools**: `remember` /
`recall` / `health` / `curate` / `decide` (JSON-RPC 2.0 over stdio,
`2025-11-25` handshake). Legacy names (`era_report`, `recall_entities`, …)
still work on `tools/call` (`stable`/`deprecated` em `contract.json`).
Memories as **resources** (`memory://{layer}/{key}` + `nsgdb://doctrine` +
`nsgdb://session` + **`nsgdb://contract`**). Default `recall`/`rag_context`:
**lexical** without a vector (ADR-0008); **hybrid** with a real host embedder;
**semantic** with a caller `embedding` (v1.4.3). `remember(text=)` without a
vector writes **L3**. Semantic/hybrid and L4 need `embedding=` or a host
embedder. Typed hits: `format=json`. `health(view=era)` is era_report;
`view=tensions` lists conflicts / superseded / unseen scopes / `scope_issues`;
`health` exposes `semantic_ready`/`retrieval_default`/`scope_dim_labels`.
`recall(path=…)` resolve as regras de ativação do arquivo em foco e recalla
pelos namespaces delas (`curate op=set_trigger`; ADR-0020).

Host adapters for claw-like apps (Hermes provider, OpenClaw skeleton, shared
MCP client) live in [`connectors/`](connectors/README.md) — **outside** crate
SemVer; `crates/nsgdb-embed` (LocalEmbedder 384-dim, `cargo run --manifest-path crates/nsgdb-embed/Cargo.toml --example demo`) and `crates/nsgdb-wasm` (`Storage` stub) are host crates - Core SemVer = `Cargo.toml` (**1.8.5**).
Protocolo do agente: `examples/agent_protocol.rs` (25 checks), `two_ai_protocol.rs` (16), `memory_arena_eval.rs`, `trajectory_learning.rs` (aprendizado pelo desfecho, ADR-0019). Ativação por arquivo em foco: `curate(op=set_trigger)` + `recall(path=…)` (ADR-0020). Fim de tarefa: `curate(op=commit_run)` (ADR-0010).

### Cursor (Windows)

1. `cargo build --release --example mcp_server --target-dir target/mcp-release`
2. Abra o repo no Cursor — `.cursor/mcp.json` usa `scripts/mcp-server.ps1`
   (binário release, **sem** `cargo` no PATH do IDE).
3. Recarregue MCP se rebuildar o binário.

**Troubleshooting:** binário ausente → rebuild; recall vazio →
`health(view=era)` (alias `era_report`); `tools/list` ≠ 5 tools → binário
desatualizado; ver [`docs/MCP.md`](docs/MCP.md).

### Scope / entidades (exemplo)

```json
{"name":"remember","arguments":{"key":"fact/diet","text":"vegan","scope":"user:bob","entities":["preference/diet"]}}
{"name":"recall","arguments":{"query":"diet","k":3,"scope":"user:bob"}}
```

Recall global (sem `scope`) não vaza scopes. Entidades exigem strings idênticas
em escrita e `recall_entities`.

### Outros IDEs

```bash
# macOS/Linux — launcher no repo
chmod +x scripts/mcp-server.sh
# Claude Code (ajuste o caminho)
claude mcp add neural-sgdb -- /path/to/neural-sgdb/scripts/mcp-server.sh
```

⚠️ Launchers do **not** set `NEURAL_SGDB_EMBEDDER`. Unset = no host embedder
(lexical L3). `=demo` is an explicit trigram hash, **not** cosine semantics.
For real semantic recall, configure an HTTP host embedder:
`NEURAL_SGDB_EMBEDDER=http` + `NEURAL_SGDB_EMBEDDER_URL=http://host:port`
(`POST /embed`), optionally `NEURAL_SGDB_EMBEDDER_MODEL_ID`; the Windows
installer is [`scripts/install-embedding.ps1`](scripts/install-embedding.ps1)
with the stdlib Ollama bridge
[`scripts/ollama_embed_server.py`](scripts/ollama_embed_server.py). Or pass
`embedding=` (same model on write and query) — see
[`examples/embedder_http.rs`](examples/embedder_http.rs).

## Benchmarks

`cargo run --release --example bench` — deterministic, reproducible numbers.
See **[`BENCHMARKS.md`](BENCHMARKS.md)** for methodology, measured environment,
per-run tables and honest caveats (this README no longer embeds raw numbers to
avoid stale/unreproducible claims).

Concurrent write+search (`cargo run --release --example bench_concurrent`):
median sub-ms on both write and recall (write→search immediacy, confirmed);
the P99 is **not** flat (global Mutex + TKLV flush) — numbers and honest
verdict in BENCHMARKS.md.

Positioning: the first **database-native** competitor targeting the same
"state store for AI agents" audience is [seekdb](https://github.com/oceanbase/seekdb)
(OceanBase). Comparison, measured gaps and what was adopted (fork/merge of
memory → `promote_run`, v1.2.1) in
[`docs/memory-landscape.md`](docs/memory-landscape.md) and
[`docs/seekdb-analysis.md`](docs/seekdb-analysis.md).

## Docs

- **API contract** — [`docs/api.md`](docs/api.md) (Storage trait, seams,
  migration map, format versioning, feature matrix, CRDT policy)
- **arXiv preprint draft** — [`docs/paper/neural-sgdb-telepathy.tex`](docs/paper/neural-sgdb-telepathy.tex)
  (LaTeX, two-column article; **compiled [`neural-sgdb-telepathy.pdf`](docs/paper/neural-sgdb-telepathy.pdf)**,
  8 TikZ figures + design rationale, threats to validity, case study, appendix;
  upload the `.tex` source to arXiv)
- **Architecture (v1.1.12)** — [`docs/architecture/`](docs/architecture/)
  — Memory Model (01), Lifecycle (02), Retrieval (03), Distributed (04),
  Storage (05), Cognitive API (06) — documents the shipped cognitive memory
  system; [`docs/implementation-status.md`](docs/implementation-status.md)
  tracks capability vs code
- **AI agent guides** — `AGENTS.md`, `CLAUDE.md`, `codemap.md` (atlas),
  [`docs/MCP.md`](docs/MCP.md) (instalação MCP), [`docs/doctrine.md`](docs/doctrine.md) (o core não decide),
  [`docs/agent-self-program.md`](docs/agent-self-program.md) (qualquer LLM/IDE: auto-programar uso pleno + pacote de memória),
  [`docs/harness-prompts.md`](docs/harness-prompts.md) (6 pilares harness + auditoria ADR-0010, prompts corrigidos),
  [`docs/interop-os.md`](docs/interop-os.md) (NMD1/TKLV ↔ neural-os-core / AIOS)
- **Contributing** — [`CONTRIBUTING.md`](CONTRIBUTING.md)
- **Governance** — [`SECURITY.md`](SECURITY.md) (policy + trust model),
  [`VERSIONING.md`](VERSIONING.md) (SemVer + release process),
  [`MIGRATIONS.md`](MIGRATIONS.md) (format migrations),
  [`ROADMAP.md`](ROADMAP.md) (honest status + non-goals),
  [`docs/adr/`](docs/adr/) (architecture decision records)
- **Plan** — [`docs/PLAN.md`](docs/PLAN.md) (approved incremental phases and
  the current checkpoint)
- **Sensitive memory** — [`docs/sensitive-agent-memory.md`](docs/sensitive-agent-memory.md)
  (host responsibilities and limits) + [`docs/adr/0021-agent-protective-policy-connector.md`](docs/adr/0021-agent-protective-policy-connector.md)

## Sensitive-memory host limits

The core is a memory substrate, not a content classifier, consent engine or
compliance layer. It stores, scopes, links, curates and recalls — it never
evaluates what a memory says about a person, never decides consent and never
blocks recall because the context is sensitive.

If your product writes memories about other people — **minors, parental or
_guardianship context, health, education, or any third-party behavioral/data
trace** — or operates on vulnerable users, the system is **insufficient on its
own**. The host owns:

- classifying the memory before it reaches the connector
- policy metadata (`memory_category`, `subject_type`, `requires_consent`,
  `retention_rule`) — passed through by the connector, never interpreted by
  the core
- recall controls (`RecallPolicy.only_own_scope`, `allow_cross_scope=False`,
  `vulnerable_context`) so cross-scope/subject recall is refused at the host
- audit logging of sensitive writes, and `forget` / scope removal on consent
  revocation or retention expiry

See [`docs/sensitive-agent-memory.md`](docs/sensitive-agent-memory.md) for the
full list of insufficient-by-itself cases and the minimum protective setup,
and [`connectors/README.md`](connectors/README.md) for how the connector
exposes this. Scenario test: `connectors/tests/test_contract.py`.

## License

Licensed under **MIT** **or** **Apache-2.0** (dual license), your choice.

## Roadmap

- [x] Portable core extraction (ART, MemoryDoc L0–L7, BQ + Hamming SIMD)
- [x] Pluggable Storage trait (InMemory + FileStorage) and injectable clock/CPUID
- [x] CRDT memory sync as optional `p2p` feature (`CrdtMemorySync` +
      `Transport` trait + std `UdpTransport`; symmetric LWW merge)
- [x] Published benchmarks (`cargo run --release --example bench` — ART
      P50/P99, BQ top-k, recall BQ vs FP32) — `BENCHMARKS.md` + `BENCH_STABLE_1.1.10.txt` + `BENCH_COMPARE_1.1.10_vs_1.1.11.md`
- [x] MCP server layer (`cargo run --release --example mcp_server` — 5 tools
      `remember`/`recall`/`health`/`curate`/`decide`; default retrieval lexical;
      optional explicit `NEURAL_SGDB_EMBEDDER=demo`)
- [x] **Byte-exact TKLV/TKCK storage interop with the OS** (`src/tickv.rs`:
      byte-exact codec + OS-readable `TickvFile` backend; golden test +
      `scan_volume` re-parse; NMD1 and TKLV interoperable)
- [x] **v1.1.10 cognitive metadata** — `decay_importance` (Ebbinghaus) + `consolidate_recurrences` + `recall_weighted_full` (`Hit.score_breakdown`) + audit hash-chain `sys/audit/` + write-path hardening
- [x] **v1.1.11 host governance + micro-ganhos** — `host_scheduler` + `backfill_helper` + `Storage::put_many`/`put_batch` + `lexical` dedup/`search_fast` + `hamming` inline + `recall` select_nth
- [x] **v1.1.12 security hardening 11→1** — `engine.put_inner` choke central, `WasmStorage` bounds, `LocalEmbedder::new()->Result`, `MCP -32601`, `try_encode` limites
- [x] **v1.1.17 recall quality** — ADC-lite dual-path (`sign(q) ∪ sign(q−mean)`) + state-first tie-break; recall@5 dual até 40% @16×
- [x] **v1.1.18 telepathy 2-DB + host harvest** — MOM, surprise→reinforce, paging, `health(view=staleness)`
- [x] **v1.1.19 ADR-0010 harness** — `commit_run` / `deprecate_run` / `mom/anti-pattern` (sem `Deprecated` state)
- [x] **v1.1.20 null-scoping ScopeDims** — `allows_scope_filter`; consolidate herda dims; hot test **100/0**
- [x] **v1.1.21 integridade do índice derivado + medição de open** — `index_fingerprint` (ADR-0011, `fp(open) == fp(rebuild)`), invariante de `corpus_mean` no `validate`, `open_rebuild_ms`/`opens` no `health`, erro de tool desconhecida com `did_you_mean`
- [x] **v1.1.22 math consolidado + recall adaptativo** — `src/math.rs` unifica os polyfills (movidos sem tocar na aritmética); `recall_adaptive` (ADR-0012) escala `1→4→8→16` só enquanto a fronteira do top-k for ambígua, com `RecallProbe` separando "store acabou" de "pool faminto"
- [x] **v1.1.23 revisão de documentação + fix do schema anunciado** — `health(view=index)` funcionava mas o `enum` do `tools/list` não o anunciava (feature invisível ao modelo); versões/números de teste alinhados em README/VERSIONING/api/architecture
- [x] **v1.1.25 `payload_type` honra a camada** — prosa L3 deixou de ser reportada como `Embedding(len/4)` (a regra antiga marcava TODO texto de tamanho múltiplo de 4 como vetor); a decisão duplicada em 4 call sites virou `payload_content_type`
- [x] **v1.1.24 escopo unificado + ledger de negativos** — `ScopeDims` autoritativo (o `scope` legado vira espelho de `user`, write-through canônico + `validate` §6; ADR-0013); ledger `sys/negative/` do que já foi procurado e não estava lá, com self-healing e 4 aliases MCP (ADR-0014)
- [x] **v1.5.0 ativação por contexto** — trigger rules por caminho de arquivo (`sys/trigger/`, glob no_std zero-dep; `curate op=set_trigger|forget_trigger|triggers` + `recall(path=)`) — ADR-0020
- [x] **v1.5.0 aprendizado por trajetória** — `remember_episodic` (verbatim) + `feedback` pelo desfecho real: SR 50% → 100% (`examples/trajectory_learning.rs`, ADR-0019)
- [x] **Host crates** — `crates/nsgdb-embed` + `crates/nsgdb-wasm` (sem quebrar core `no_std` zero deps)
- [ ] **Browser extension** — estacionada (`extension/` stub; auto-captura comentada). Produto = agente via MCP, não scraper de abas.

## Interop with neural-os-core

- **NMD1 (document):** `MemoryDoc` encode/decode byte-identical to the OS
  (golden `golden_nmd1_bytes` ↔ OS `golden_nmd1_bytes_match_neural_sgdb`)
- **TKLV/TKCK (storage):** `tickv::encode_record`/`scan_volume` replicate the
  TickvLite format (`crates/k_nano/src/storage/tickv.rs`) — a volume written on
  either side is read by the other. `TickvFile` writes 512-aligned records with
  IEEE CRC32 over key‖val; tombstone `TKL\0`/`vlen=0`; EOF all-0x00/0xFF.
  `TickvFile` writes TKCK checkpoints (fast-mount via `try_mount_from_ckpt` with
  full `scan_volume` fallback) and supports GC/compaction (rewrites live set +
  ckpt + atomic rename). Detalhe: [`docs/interop-os.md`](docs/interop-os.md).
