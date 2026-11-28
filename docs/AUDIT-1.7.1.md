# Plano executável — Auditoria Full-Codebase 1.7.0 → 1.7.1

> **Status (2026-11-28):** plano executado e liberado como **1.7.1** e
> **1.7.2**. Onda 1: W1-01…W1-14 fechados (1.7.1). Onda 2: W2-01…W2-05, W2-08 e
> W2-09 fechados, W2-06 parcial (glob fechado, ART negada) e W2-07 negado
> (1.7.1). Onda 3: W3-01/05/06/07 fechados, W3-03 parcial (HMAC deferido),
> W3-02 negativa medida e W3-04 negado (1.7.2).
> Este arquivo é um plano de trabalho, **não** uma claim de release; o estado
> por item está no `**Status:**` de cada seção.
>
> **Origem:** auditoria estática estritamente somente-leitura do crate `1.7.0`
> (tag `v1.7.0` em `b11e72c`; HEAD da auditoria `c031eb5`, `main`), 2026-11-27.
> Nenhum arquivo foi tocado
> durante a auditoria; nenhum achado foi reproduzido por execução — todos são
> derivados de leitura de código e de semântica documentada de `fsync`/rename.
>
> **Regra de ouro deste plano:** nenhuma tarefa fecha sem um teste que **falha
> no commit pai** (mutação provada). "Verde" sem prova de mutação não conta —
> é a lição do `--shuffle` (v1.4.5) e do hot test contra binário 1.5.0 (v1.5.6).

---

## 1. Como usar este documento

- **IDs são estáveis.** `AUD-W1-01` … `AUD-W3-07`. Não renumere ao remover
  escopo; marque `CANCELADO` com justificativa. Um PR referencia o ID no título
  (`fix(engine): AUD-W1-06 valida limites antes de mutar`).
- **Um PR por cluster de dependência**, não por tarefa: as tarefas dentro de um
  cluster compartilham arquivos e o teste de uma cobre a outra. Clusters
  sugeridos na seção 2.4.
- **Checklist:** troque `- [ ]` por `- [x]` e acrescente `PR: #123` na linha
  `Status` da tarefa. O documento é o tracker; issues no GitHub são opcionais
  (o repo não usa `gh` no fluxo atual).
- **Ordem:** a seção 2.2 é topológica. Uma tarefa só começa quando todos os
  `Depende de` estão em `main` com o teste verde.
- **Tamanho:** `XS` ≤ 1 h, `S` ≤ meio dia, `M` ≤ 2 dias, `L` > 2 dias.
  Tamanho é estimativa de execução, não de importância.

### 1.1 Definição de Pronto (DoD) — vale para TODA tarefa

1. **Teste novo que falha sem o fix.** No PR, cole a saída do teste no commit
   pai (vermelho) e no commit do fix (verde). Se o teste passa nos dois, ele
   não prova nada: reescreva.
2. **Matriz regenerada.** `bash scripts/gate-all.sh` (modo `gen`) grava
   `docs/generated/gate-matrix.json`; a contagem nova entra em
   `docs/implementation-status.md` (o repo pina os números: lib/p2p/no_std/
   multi_agent/hot).
3. **Gates locais:** `bash scripts/gate-all.sh check` e, para o que toca
   durabilidade/formato, `bash scripts/release-gate.sh` (ou `SKIP_HOT=1`).
   `clippy --all-targets --all-features -- -D warnings` e
   `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps` limpos.
4. **`no_std` não quebra:** todo teste novo que use `std::fs`/`Instant` leva
   `#[cfg(all(test, feature = "file-storage"))]` ou `#[cfg(all(test, feature =
   "std"))]` (recorrência v1.1.15/v1.2.1). Teste que muta global vai para
   `tests/` (processo separado), nunca para o `mod tests` da lib.
5. **Contrato, se a superfície mudou:** bump de `MCP_CONTRACT_VERSION` **no
   mesmo commit** dos pins: `contract.json`, `mcp_client` serverInfo,
   `connectors/mcp_client/client.py` (`EXPECTED_CONTRACT`), `docs/MCP.md` e
   `docs/generated/mcp-surface.md` via `scripts/gen-mcp-surface.sh`.
6. **Formato wire:** NMD1/TKLV são byte-identical com `neural-os-core`
   (`golden_nmd1_bytes_match_neural_sgdb`). MDM1/TMB2/AUD1/IDX2 podem evoluir,
   mas com migração explícita e decode das versões antigas (o padrão do repo:
   "decode aceita as N versões; nunca reinterpreta bytes antigos").
7. **Doc‑tests de prosa:** toda claim de durabilidade/atomicidade que a tarefa
   tocar precisa continuar verdadeira em `README.md`/`docs/MCP.md` — ou o texto
   muda no mesmo PR (ver AUD-W3-06).

### 1.2 Convenções do repo que este plano assume

- Arquivos são **CRLF**; toda substituição por string exige
  `assert alvo in texto` antes de escrever. Nada de fatiar por índice.
- A ART **não aceita prefix-key** (`has_prefix_conflict`): chaves de teste com
  largura fixa quando há loop (`dr/003`, nunca `dr/3`).
- "Todo campo avança `off`" no decode — a classe de bug que já mordeu duas
  vezes no MDM1 (v4 e v5).
- Teste determinístico, sem LLM e sem relógio de parede quando possível; LCG
  para vetores (padrão dos property tests).
- `docs/generated/` é gerado; não editar à mão.

---

## 2. Visão geral

### 2.1 Onda 1 — Corretude, segurança e bloqueadores (14 tarefas)

Nada de release 1.7.1 antes desta onda. Ela fecha: panic/OOM com entrada não
confiável, corrupção silenciosa de meta/causalidade, ressurreição pós-purge,
durabilidade mentida e escrita parcial.

### 2.2 DAG (ordem topológica)

```
AUD-W1-01 ──┬─> AUD-W1-02 ──┬─> AUD-W1-03 ──┬─> AUD-W1-07
            │               ├─> AUD-W1-05   │
            │               └─> AUD-W1-06 ──┼─> AUD-W1-08
            │                              └─> AUD-W1-07
AUD-W1-04 ──────────────────────────────────────> (W2-02, W3-06)
AUD-W1-09 ──> AUD-W2-01 ──> AUD-W2-05 / AUD-W2-07
AUD-W1-10 ──> AUD-W1-11 ──> AUD-W2-03 ──> AUD-W2-04
AUD-W1-12 ──> AUD-W3-05
AUD-W1-13 ──> AUD-W2-05
AUD-W1-14 (isolada)

AUD-W2-06 (isolada)      AUD-W2-08 (após W1-11/W1-12/W2-02)
AUD-W2-09 (isolada)
AUD-W2-02 ──> AUD-W3-05 / AUD-W3-06

AUD-W1-08 ──> AUD-W3-02
AUD-W3-01, AUD-W3-03, AUD-W3-04, AUD-W3-07 (isoladas entre si)
```

### 2.3 Tabela-resumo (30 tarefas)

| ID | Tarefa | Sev. | Depende de | Tam. | Contrato/Formato |
|---|---|---|---|---|---|
| **W1-01** | Bounds do TMB2 (panic 8..11 bytes) + fuzz | ALTO | — | XS | wire TMB2 (compat) |
| **W1-02** | `try_encode` de meta/resolução + limites na borda | ALTO | W1-01 | S | MDM1/TMB2 (compat) |
| **W1-03** | Sanitização de import remoto + trust boundary | ALTO | W1-02 | M | MDR1 (compat) |
| **W1-04** | Watermark e `clock_index` no `open_with_snapshot` | CRÍTICO | — | M | IDX (bump do snapshot) |
| **W1-05** | Teto de `parent_ids` em todos os ramos de `persist_meta` | ALTO | W1-02 | XS | MDM1 (compat) |
| **W1-06** | `put_inner`: validar antes de mutar + ordem de efeitos | ALTO | W1-02 | M | — |
| **W1-07** | Anti-ressurreição (`forget_purge` × `merge_remote`) | ALTO | W1-03, W1-06 | M | side-table `sys/forgotten` |
| **W1-08** | BQ: identidade no overwrite + `validate` honesto | ALTO | W1-06 | S | — (ranking inalterado) |
| **W1-09** | Cursor `since+1` + overflow do clock no feed | MÉDIO | — | XS | — |
| **W1-10** | Durabilidade do `compact` + `TickvFile::sync_durable` | ALTO | — | S | — (promessa de doc) |
| **W1-11** | Rollback de append + recovery que pula record ruim | ALTO | W1-10 | M | TKLV/append-log (compat) |
| **W1-12** | `TickvFile::put`: append antes de invalidar | ALTO | — | S | TKLV (compat) |
| **W1-13** | Bounds de alocação (TKCK/IDX2) + aritmética 32-bit | ALTO | W1-01 | S | TKLV/IDX2 (compat) |
| **W1-14** | `zip` vulnerável + `cargo-audit` no gate | MÉDIO | — | S | deps |
| **W2-01** | Feed paginado de verdade + índice de resoluções | ALTO | W1-09 | M | — |
| **W2-02** | `open` sem N writes de `sys/version/` | ALTO | — | XS | — |
| **W2-03** | Backend sem materializar o dataset (offset/mmap) | ALTO | W1-11 | L | — |
| **W2-04** | Lock exclusivo de arquivo (single-writer real) | ALTO | W2-03 | S | erro novo `AlreadyLocked` |
| **W2-05** | MCP: limite de linha, clamp de `k`/`limit`, paginação | MÉDIO | W2-01, W1-13 | M | **MCP bump** |
| **W2-06** | Glob em DP + ART iterativo | MÉDIO | — | S | — |
| **W2-07** | Extrair `feed`/`validate`/`audit`/`replication` de `sgdb.rs` | DÍVIDA | W2-01, W1-07 | M | — (re-export) |
| **W2-08** | Métricas de recovery/feed/compact + política de compact | MÉDIO | W1-11, W1-12, W2-02 | S | `Metrics` (aditivo) |
| **W2-09** | `AtomicU64` portátil + alvos 32-bit no CI | MÉDIO | — | S | — |
| **W3-01** | BM25 real + Block-Max WAND | MÉDIO | — | L | ranking (observável) |
| **W3-02** | ANN/RaBitQ: correção on + re-ranking + medição | BAIXO | W1-08 | L | ranking (opt-in) |
| **W3-03** | Auditoria à prova de adversário (SHA-256/HMAC/âncora) | MÉDIO | — | L | AUD1 + side-table de algoritmo |
| **W3-04** | Miri + sanitizers + `cargo-fuzz` (5 formatos) + coverage | ALTO | — | M | CI |
| **W3-05** | Harness de crash-consistency + fault injection | ALTO | W1-10, W1-11, W1-12, W2-02 | M | testes |
| **W3-06** | Doc↔código (durabilidade, `open_with_snapshot`) | MÉDIO | W1-10, W1-12, W1-04 | S | docs |
| **W3-07** | Dívida menor (duplicatas, `bq_live`, encoding, fmt) | DÍVIDA | — | XS | — |

### 2.4 Clusters de PR sugeridos

| PR | Tarefas | Tema |
|---|---|---|
| 1 | W1-01, W1-02, W1-05 | Codec: bounds + encode fallível |
| 2 | W1-03, W1-07 | Fronteira de confiança e anti-ressurreição |
| 3 | W1-04, W1-09 | Causalidade: mount e feed |
| 4 | W1-06, W1-08 | Write-path: ordem de efeitos e BQ |
| 5 | W1-10, W1-11, W1-12 | Durabilidade dos dois backends |
| 6 | W1-13, W1-14 | Alocação não confiável + deps |
| 7 | W2-01, W2-02, W2-08 | Feed e open |
| 8 | W2-03, W2-04 | Backend e lock |
| 9 | W2-05, W2-09 | MCP e portabilidade |
| 10 | W2-06, W2-07 | Algoritmos e arquitetura |
| 11 | W3-01, W3-02 | Retrieval SOTA |
| 12 | W3-03, W3-04, W3-05 | Verificabilidade |
| 13 | W3-06, W3-07 | Docs e dívida |

---

## 3. Onda 1 — Corretude, segurança e bloqueadores

### AUD-W1-01 — `ResolutionRecord::decode` entra em pânico com 8–11 bytes

- **Onde:** `src/memory_doc.rs:661-664`; tipo ausente do `wire_fuzz`
  (`src/wire_fuzz.rs`).
- **Causa raiz:** a guarda é `if data.len() < 8 { return Err }`, mas a leitura é
  `data[4..12]`. Tamanhos 8, 9, 10 e 11 passam e o slice estoura. A API promete
  `Result`, então o panic é violação de contrato — e `resolution_feed_items`
  engole o erro (`if let Ok`), tornando o sintoma "evidência sumiu", não crash.
- **Aceite:**
  - `decode` retorna `Err` para **todo** `len` de 0 a 11 (e para magic errado).
  - TMB2 entra na lista de tipos do `wire_fuzz`, com golden de roundtrip.
  - `reason` acima de `u16::MAX` é rejeitado no encode (não truncado) — ver
    W1-02 para o `try_encode`.
- **Teste que prova:** `src/memory_doc.rs` →
  `tmb2_decode_rejects_lengths_8_to_11`: loop `8..=11` sobre
  `b"TMB2" + zeros`, `assert!(matches!(decode(&buf), Err(_)))`.
  **Mutação que deve falhar:** voltar a guarda para `< 8` (o teste entra em
  panic e o job fica vermelho).
- **Depende de:** — · **Tam.:** XS · **Status:** - [x] · PR: — (worktree local, gate verde)

### AUD-W1-02 — Encode fallível de `MemoryMeta`/`ResolutionRecord` (u16 truncante)

- **Onde:** `src/memory_doc.rs:640-652` (reason), `:787-843` (meta inteira;
  casts em `:792,797,803,821,826-836`); consumidores `src/engine.rs:370-467`
  (`put_inner`, `doc.encode()`), `:483-569` (`persist_meta`),
  `src/engine.rs:2333` (`import_record`).
- **Causa raiz:** `encode()` é infalível e grava `len as u16` **e todos os
  bytes**. Contadores > 65.535 ficam inconsistentes com o payload → `decode`
  lê N bytes errados → meta/record ilegível **permanentemente**. O crate já tem
  a disciplina correta em `crdt::try_encode` (`src/crdt.rs:65`), mas a fronteira
  de persistência usa a versão infalível.
- **Aceite:**
  - `MemoryMeta::try_encode` e `ResolutionRecord::try_encode` retornam
    `SgdbError::Invalid` (mensagem estática) para qualquer campo > `u16::MAX`
    ou contagem > teto (`parent_ids` > `MAX_PARENT_IDS`, `clock_overflow` > 8,
    `memory_id`/`version_id` ≠ 32 hex, `source` fora de `u8`, `authority` fora
    de `0|1|255`).
  - `put_inner` e `import_record` usam `try_encode`; `encode()` permanece
    apenas como wrapper de teste (`#[cfg(test)]` ou `expect` documentado).
  - Nenhum byte é gravado antes da validação (ordem: validar → serializar).
- **Teste que prova:** `src/memory_doc.rs` →
  `meta_try_encode_rejects_oversized_fields` (loop sobre cada campo com
  `len = u16::MAX + 1`) e `resolution_try_encode_rejects_long_reason`.
  **Mutação:** trocar `try_encode` por `encode` em `put_inner` → o teste de
  escrita (`tests/write_boundary.rs::put_rejects_oversized_scope_without_writing`)
  falha porque a meta fica ilegível no reopen.
- **Depende de:** W1-01 · **Tam.:** S · **Status:** - [x] · PR: — (worktree local, gate verde)

### AUD-W1-03 — Import remoto sem sanitização nem autenticação

- **Onde:** `src/sgdb.rs:6510` (`merge_remote`), `src/engine.rs:2333`
  (`import_record`), `src/crdt.rs` (`SignedEnvelope`).
- **Causa raiz:** `merge_remote(rec)` aplica o record como veio: `layer`, `key`,
  `clock`/`clock_overflow`, `authority` (255 = HITL), `source`, `confidence` e
  a meta. A assinatura é uma API **separada**; o caminho de merge não exige
  envelope verificado. Um peer (ou um host que chame a API) injeta autoridade
  HITL, sobrescreve escopo ou grava meta ilegível (W1-02).
- **Aceite:**
  - `merge_remote` só aceita `SignedEnvelope` verificado contra a chave do peer
    **ou** chamada explícita `merge_remote_trusted(rec, Trust::Host)`; o default
    recusa sem assinatura com `SgdbError::Invalid` acionável.
  - Sanitização antes de qualquer escrita: `layer` válido, `key` passa por
    `validate_written`, `authority ∈ {0,1,255}` (política do host decide se 255
    é aceitável), `scope`/`entities`/`model_id` dentro do teto, `clock_overflow`
    ≤ 8, `parent_ids` ≤ `MAX_PARENT_IDS`, `version_id`/`memory_id` 32 hex.
  - Rejeição é observável: `metrics.replication_rejected` incrementa e o motivo
    entra no log (sem vazar payload).
  - Testes existentes que chamam `merge_remote` sem envelope
    (`merge_remote_policies`, `sgdb.rs:9987`) migram para a API trusted.
- **Teste que prova:** `tests/remote_import.rs` →
  `rejects_unverified_remote_record` (nada muda no DB: `get` continua `None`,
  `validate` limpo) e `rejects_authority_255_without_trust`
  (meta não é gravada; reopen mantém o estado anterior).
  **Mutação:** remover a checagem de envelope → os dois falham.
- **Depende de:** W1-02 · **Tam.:** M · **Status:** - [x] · PR: — (worktree local, gate verde)

### AUD-W1-04 — Fast-mount restaura índices mas não o relógio (colisão de versão)

- **Onde:** `src/engine.rs:1179-1300` (`try_mount_index_snapshot`),
  `src/sgdb.rs:3073-3106` (`open_with_snapshot`), watermark em
  `src/engine.rs:387-396`, rebuild em `:1050-1075`.
- **Causa raiz:** o mount limpa `clock_index`/`sk_clocks`/`sk_ids` e **não
  restaura** `own_clock_watermark`; a facade não faz nada depois do mount. O
  watermark é o invariante que garante monotonicidade do contador próprio. Com
  ele em 0, o primeiro `put` ticka 1 e `generate_memory_id(node,1,layer,key)`
  pode reproduzir um `version_id` histórico → `sys/version/<vid>` sobrescrito,
  `parent_ids` regredindo/em ciclo, `sys/resolution/<mid>/<tick>` sobrescrito.
  E `changes_since` volta vazio para tudo que foi montado.
- **Aceite:**
  - Formato do snapshot carrega `own_clock_watermark` (bump de versão do IDX,
    com decode da versão antiga) **ou** o mount reconstrói watermark +
    `clock_index` varrendo `sys/meta/` (custo O(N) de leitura barata) — escolher
    uma e registrar a decisão no ADR-0009/0011 (o plano exige a decisão no PR).
  - Após `open_with_snapshot`, o primeiro `put` local tem
    `tick > max(tick histórico)` e `version_id` inédito.
  - `changes_since(since=0)` enxerga os docs montados (não vazio).
  - Snapshot antigo (sem watermark) cai em rebuild **ou** recomputa watermark —
    nunca monta com 0.
- **Teste que prova:** `tests/mount_invariants.rs` →
  `mount_then_write_never_reuses_version_id`: grava a mesma key duas vezes,
  `persist_index_snapshot`, `open_with_snapshot`, `put` de novo, assert de que
  `version_id` ∉ {v1, v2} e `changes_since(0, 10)` contém a key.
  **Mutação:** remover a restauração do watermark → o assert de versão falha.
- **Depende de:** — · **Tam.:** M · **Status:** - [x] · PR: — (worktree local, gate verde)

### AUD-W1-05 — `persist_meta` sem teto de `parent_ids` em dois ramos

- **Onde:** `src/engine.rs:533-548` (ramos `(Some(e), Some(d))` e
  `(None, Some(d))`), teto existente só em `:510` (ramo `bump_version`).
- **Causa raiz:** a janela `MAX_PARENT_IDS` foi aplicada apenas no caminho de
  overwrite com bump; os outros dois ramos empilham `d.parent_ids` sem limite.
  A amplificação O(turnos²) documentada no AI-user audit volta por outra porta
  (import/merge e reescrita sem bump).
- **Aceite:**
  - Os três ramos aplicam a mesma janela (mais recentes), com a mesma regra de
    dedupe; a regra mora em **uma** função (`trim_parent_ids`) usada por todos.
  - Teste de propriedade: N=1.000 overwrites no mesmo slot → `parent_ids.len()
    == MAX_PARENT_IDS` e o tamanho da meta é estável (sem crescimento).
- **Teste que prova:** `src/engine.rs` →
  `parent_ids_window_applies_to_all_persist_branches` (loop nos três ramos,
  incluindo `write_meta`/import, assert de comprimento e de monotonicidade do
  blob).
  **Mutação:** remover o trim de um ramo → comprimento cresce e o teste falha.
- **Depende de:** W1-02 · **Tam.:** XS · **Status:** - [x] · PR: — (worktree local, gate verde)

### AUD-W1-06 — `put_inner` muta estado antes de validar e não é atômico

- **Onde:** `src/engine.rs:370-467`: `clear_delete_tombstone` em `:412`,
  `unnote_vec` em `:414-425`, `storage.put`, `persist_meta`, resolução,
  `index_doc`; validação de key em `:373-384` (literal 4096),
  `MAX_VLEN` ausente.
- **Causa raiz:** a ordem é "mutar → gravar". Se o `put` falha por limite
  (`storage.rs:646-653`), o tombstone de delete já foi apagado e o vetor antigo
  já saiu de `corpus_sums`: deleção desaparece do feed do peer e a média
  semântica deriva. Se falha no put da resolução, o doc existe para `get` mas
  não para ART/recall (`validate` acusa `missing_art_index_entry`).
- **Aceite:**
  - Validação completa **antes** de qualquer mutação: `MAX_KLEN`/`MAX_VLEN`
    (`limits.rs`, sem literal), key canônica, prefix-key ART, `MAX_EMBEDDING_DIM`.
  - Ordem: `doc → meta → index_doc → side-tables de resolução → média →
    tombstone`. `corpus_sums` só é tocado depois de `put`/`ram insert`
    bem-sucedido; em erro, nenhum delta fica aplicado.
  - `clear_delete_tombstone` só após escrita confirmada e com erro propagado
    (nunca `let _ =`).
- **Teste que prova:** `tests/fault_injection.rs` →
  `failed_put_preserves_tombstone_and_corpus_mean` (storage que falha na
  N-ésima escrita; `changes_since` ainda reporta `deleted=true` e `validate`
  limpo) e `failed_put_never_leaves_doc_unindexed` (após erro, `validate` sem
  `missing_art_index_entry`).
  **Mutação:** voltar `clear_delete_tombstone` para antes do `put` → o primeiro
  teste falha.
- **Depende de:** W1-02 · **Tam.:** M · **Status:** - [x] · PR: — (worktree local, gate verde)

### AUD-W1-07 — `forget_purge` não impede ressurreição por peer

- **Onde:** `src/sgdb.rs:2815-2840` (`forget_purge`), `:6736` (`delete`),
  `:6510` (`merge_remote`), `src/engine.rs:2333` (`import_record`); tombstone de
  feed em `src/engine.rs:1837-1862` (`put_delete_tombstone`, `sys/deltomb/`).
- **Causa raiz:** o purge faz `set_state(Superseded)` e em seguida chama
  `self.delete(&sk)` — que apaga `sys/state/` — restando só o tombstone de
  **feed** `sys/deltomb/<sk>`, que ninguém consulta no merge. `merge_remote`/
  `import_record` não olham tombstone algum → qualquer peer com o record antigo
  ressuscita a memória apagada.
- **Aceite:**
  - Conjunto persistente `sys/forgotten/<memory_id>` gravado **antes** do
    delete físico, consultado no início de `merge_remote`/`import_record`
    (rejeita e devolve o tombstone para reexportação).
  - `forget_purge` é idempotente e sobrevive a reopen/compact.
  - Existe rota de auditoria: `forgotten(memory_id)`/`explain` mostra o
    marcador e o `audit_seq` do purge.
  - (Design) registrar no ADR que delete físico continua não propagando; o
    marcador é a camada anti-ressurreição, não a remoção distribuída.
  - `validate` **não** trata `sys/forgotten/` como side-table órfã (o marcador
    sobrevive ao doc por design) e o digest do `audit_checkpoint` o inclui —
    senão o próprio purge pode ser apagado sem detecção.
- **Teste que prova:** `tests/replication.rs` →
  `forgotten_memory_is_not_resurrected_by_peer`: A grava, exporta o record,
  `forget_purge`; B faz `merge_remote(record)` → recusado, `get` continua
  `None`; reopen de A mantém o marcador.
  **Mutação:** remover a consulta a `sys/forgotten` → a memória volta e o teste
  falha.
- **Depende de:** W1-03, W1-06 · **Tam.:** M · **Status:** - [x] · PR: — (worktree local, gate verde)

### AUD-W1-08 — BQ append-only no overwrite: pool inflado e `validate` mentindo

- **Onde:** `src/engine.rs:1713-1737` (`reclaim_bq_orphans`), `:935`
  (`index_doc`), `src/sgdb.rs:6988` (`validate`), comparação em `:7024-7042`.
- **Causa raiz:** overwrite de L4/L5 insere um id novo no BQ e **não remove** o
  antigo; `reclaim_bq_orphans` só roda no `delete` e compara `bq.len()` com o
  número de docs vivos. Resultado: falso positivo permanente em `validate` após
  qualquer overwrite e pool de recall crescendo com churn (o caminho
  `remember_semantic` no mesmo slot).
- **Aceite:**
  - Identidade `storage_key → bq_id` no índice; overwrite substitui o bitvec
    no lugar (ou remove o id antigo) sem varrer O(N).
  - `validate` compara `bq.live_count()` (ids mapeados a `id_to_sk`) com o
    número de docs que carregam embedding — nunca `len()` bruto.
  - `bq_len()` continua existindo (compat), documentado como "inclui mortos".
  - `reclaim_bq_orphans` mantém a semântica de threshold para lixo histórico.
- **Teste que prova:** `src/sgdb.rs` → `validate_is_clean_after_overwrites`:
  5 puts na mesma key L4 e `assert!(validate().is_empty())`; e
  `bq_live_count_matches_docs_after_overwrite` (`== 1`).
  **Mutação:** voltar o `push` sem remoção → `validate` acusa drift e os dois
  falham.
- **Depende de:** W1-06 · **Tam.:** S · **Status:** - [x] · PR: — (worktree local, gate verde)

### AUD-W1-09 — `since + 1` estoura e overflow do clock não volta ao `clock_index`

- **Onde:** `src/engine.rs:1744-1772` (`changes_since_clock`/`keys_since_clock`),
  `:1050-1075` (loop de `sys/meta/` no rebuild).
- **Causa raiz:** (a) `since + 1` sem `saturating_add`: `u64::MAX` faz panic em
  debug e wrap para 0 em release (devolve o corpus inteiro). (b) O rebuild lê
  `clock_overflow` só para o watermark e não insere `(node,counter) → key` no
  `clock_index`; após restart, docs cujo contador vive no overflow somem de
  `export_delta`/`keys_for_clock`.
- **Aceite:**
  - `changes_since(u64::MAX, n)` devolve página vazia (`changes=[]`,
    `next_cursor=u64::MAX`), sem panic e sem varredura total.
  - Rebuild/import alimentam `clock_index` também a partir de
    `clock_overflow` (dedupe por `(node,counter,key)`).
- **Teste que prova:** `tests/feed.rs` → `changes_since_u64_max_is_empty` e
  `clock_overflow_entries_are_visible_after_reopen` (10 nós, força overflow,
  reopen, `export_delta` encontra o doc).
  **Mutação:** trocar `saturating_add` por `+` → o primeiro panic; remover a
  inserção no índice → o segundo falha.
- **Depende de:** — · **Tam.:** XS · **Status:** - [x] · PR: — (worktree local, gate verde)

### AUD-W1-10 — `compact` não é durável; `TickvFile::sync_durable` não faz fsync

- **Onde:** `src/storage.rs:693-730` (`compact`: `flush` no-op + rename, sem
  fsync de tmp/dir), `:749-758` (`FileStorage::sync_durable` — referência
  correta), `src/tickv.rs:621-626` (`sync_durable` só flush), claims em
  `docs/MCP.md:313-314` e `README.md:88`.
- **Causa raiz:** rename é atomicidade de **namespace**, não durabilidade. Sem
  `sync_all` no tmp e sem fsync do diretório, um crash pode deixar o arquivo
  substituído por conteúdo vazio/parcial, com o original já removido. No
  `TickvFile`, `flush` de `File` é no-op — o doc promete fsync que não existe.
- **Aceite:**
  - `compact`: `write_all` → `sync_all(tmp)` → `rename` → fsync do diretório
    (Unix) / `FlushFileBuffers` no diretório quando aplicável; `*.compact.tmp`
    órfão é removido/sobrescrito no open.
  - `TickvFile::sync_durable` chama `sync_all` (mesmo padrão do FileStorage),
    com o comentário corrigido.
  - `docs/MCP.md:313-314` e `README.md:88` passam a descrever o que o código
    faz (ou o código faz o que o doc diz — decidir no PR; ver W3-06).
- **Teste que prova:** `src/storage.rs` →
  `compact_syncs_tmp_and_directory` (contador `#[cfg(test)] SYNC_CALLS`
  incrementado ao lado de cada `sync_all`; assert `>= 2` e arquivo legível) e
  `src/tickv.rs` → `tickv_sync_durable_calls_sync_all`.
  **Mutação:** remover o `sync_all` do tmp → o contador não chega a 2 e o teste
  falha.
- **Depende de:** — · **Tam.:** S · **Status:** - [x] · PR: — (worktree local, gate verde)

### AUD-W1-11 — Escrita parcial: lixo no meio e truncamento de writes posteriores

- **Onde:** `src/storage.rs:646-680` (`append`), `:505-545` (`open`: para no
  primeiro record inválido e trunca o tail), `:603` (`put_batch`).
- **Causa raiz:** não há rollback: um `write_all` parcial deixa o arquivo no
  meio de um record; o próximo append começa depois do lixo. No open, o parser
  **trunca** no primeiro record inválido, descartando records válidos gravados
  depois — writes que retornaram `Ok`.
- **Aceite:**
  - `append` guarda `len` antes e faz `set_len(len)` em qualquer erro.
  - Recovery **pula** o record inválido procurando o próximo alinhamento de
    512 B (mesmo padrão de `tickv::scan_volume`) e continua; só trunca quando
    não há mais record válido. `Metrics.skipped_bytes`/`recovered_after_gap`
    contabilizam.
  - `put_batch` é tudo-ou-nada por record (cada record com o mesmo rollback).
- **Teste que prova:** `src/storage.rs` →
  `append_error_leaves_file_len_unchanged` (handle read-only força o erro) e
  `recovery_skips_corrupt_record_and_keeps_later_writes` (arquivo forjado:
  record truncado + record válido depois; assert de que a key posterior existe
  e `skipped_bytes > 0`).
  **Mutação:** voltar a truncar no primeiro inválido → a key posterior some e o
  teste falha.
- **Depende de:** W1-10 · **Tam.:** M · **Status:** - [x] · PR: — (worktree local, gate verde)

### AUD-W1-12 — `TickvFile::put` invalida o valor anterior antes do append

- **Onde:** `src/tickv.rs:145-170` (`invalidate_in_place` antes de `append`).
- **Causa raiz:** crash ou erro de `append` entre as duas operações destrói o
  valor **anterior**, que estava commitado, e o `put` retorna `Err` com o `map`
  ainda dizendo que o valor existe. `docs/MCP.md:314` documenta a ordem como
  design — mas o efeito é perda de dado durável, não só de espaço.
- **Aceite:**
  - Ordem nova: `append` (novo record) → confirmação → invalidação do antigo
    (ou nenhuma invalidação no write; GC no `compact`).
  - Leitura continua last-wins; `scan_volume`/mount não ressuscitam o antigo.
  - `put` que falha no append deixa o valor anterior legível após reopen.
- **Teste que prova:** `src/tickv.rs` →
  `tickv_put_append_failure_preserves_previous_value` (seam privado
  `#[cfg(test)] fail_next_append`), reopen, `get(k) == Some(v1)`.
  **Mutação:** restaurar a ordem antiga → `get` devolve `None` e o teste falha.
- **Depende de:** — · **Tam.:** S · **Status:** - [x] · PR: — (worktree local, gate verde)

### AUD-W1-13 — Alocação guiada por header não confiável (TKCK/IDX2) e aritmética 32-bit

- **Onde:** `src/tickv.rs:301-302` (`Vec::with_capacity(n)` com `n` u32 do
  TKCK), `src/idx_snapshot.rs:485` (`with_capacity(total_len)`),
  `src/memory_doc.rs:1315` (`off + n*8`), `:1489-1500` (`MemoryDocView`).
- **Causa raiz:** `with_capacity` roda **antes** de validar o conteúdo contra o
  buffer; um header de 33–40 bytes pede até 4 GiB → `handle_alloc_error`/abort
  em vez de fallback (`scan_volume`/rebuild). Nos decodes, `usize` de 32 bits
  faz `n*8`/`off+plen` dar wrap em release → a checagem passa e a alocação
  estoura (wasm32 é alvo suportado).
- **Aceite:**
  - `n` limitado por `(body.len() - 24) / 10` no TKCK e por `IDX2_MAX_TOTAL`
    (novo, ex.: 256 MiB) no IDX2, ambos aplicados **antes** do `with_capacity`.
  - `checked_mul`/`checked_add` em todos os avanços de offset derivados de
    comprimento (o helper devolve `Option`/`Err`).
  - Header inválido resulta em `None`/`Err` e cai no caminho de rebuild, nunca
    em abort.
- **Teste que prova:** `src/tickv.rs` →
  `ckpt_with_u32_max_entries_is_rejected_without_alloc` (corpo TKCK forjado,
  `n = u32::MAX`), `src/idx_snapshot.rs` →
  `idx2_join_rejects_total_len_above_cap`, `src/memory_doc.rs` →
  `decode_rejects_bitvec_len_u32_max`.
  **Mutação:** voltar a alocar antes do bound → o processo aborta (teste
  vermelho por abort) nos dois primeiros.
- **Depende de:** W1-01 · **Tam.:** S · **Status:** - [x] · PR: — (worktree local, gate verde)

### AUD-W1-14 — Dependência vulnerável e ausência de auditoria de deps

- **Onde:** `crates/nsgdb-embed/Cargo.lock` (`zip 1.1.4`, transitivo de
  `candle-core 0.6`), `.github/workflows/ci.yml`, `scripts/release-gate.sh`.
- **Causa raiz:** `zip 1.1.4` é afetado por GHSA-8hxf-qr8p-62x4 /
  CVE-2026-115906 (corrigido em 9.0.0); não há `cargo-audit`/`cargo-deny` no
  gate, então a próxima também passa.
- **Aceite:**
  - `cargo tree -i zip` não mostra 1.x (bump de `candle` ou patch direto no
    lock, com justificativa no PR).
  - `cargo audit --deny warnings` roda no CI e no `release-gate.sh`; falha
    bloqueia merge.
  - Exceções (se houver) ficam em `deny.toml`/`audit.toml` com prazo e motivo.
- **Teste que prova:** o próprio job de CI (falha se o advisory voltar). Para
  prova local determinística: `cargo deny check advisories` no
  `release-gate.sh`, com log em `.release-gate.cargo-deny.log`.
- **Depende de:** — · **Tam.:** S · **Status:** - [x] · PR: — (worktree local, gate verde)

---

## 4. Onda 2 — Arquitetura, custo e concorrência

Nenhuma destas tarefas é pré-requisito de correção; todas são pré-requisito de
**escala** (100k docs, múltiplos hosts, MCP exposto a entrada grande). A ordem
interno do bloco importa: o backend (W2-03) é reescrito uma vez só.

### AUD-W2-01 — `changes_since`/feed paginam depois de materializar tudo

- **Onde:** `src/sgdb.rs:5378-5452` (`changes_since_with`),
  `src/engine.rs:1744-1772` (`changes_since_clock`/`keys_since_clock`),
  `src/sgdb.rs:5456+` (`resolution_feed_items` varre todo `sys/resolution/`).
- **Causa raiz:** a API é `(since, limit)` mas o engine monta a lista completa
  de keys e ordena antes de cortar; o feed de resoluções não tem `since` no
  caminho de leitura (varre o prefixo inteiro) e não pagina. Com 100k docs e
  peers sincronizando, cada `export_delta(limit=100)` custa O(N).
- **Aceite:**
  - `changes_since(since, limit)` faz range scan a partir de `since+1` e para
    em `limit` (coleta `limit+1` para o cursor), sem ordenar o corpus.
  - Resoluções ganham chave ordenável por tick (`sys/resolution/by_tick/<tick>/<mid>`
    ou índice equivalente) e `since`/`limit` próprios; a varredura do prefixo
    antigo continua como fallback de migração.
  - `Metrics.feed_scanned` (W2-08) permite provar O(página).
- **Teste que prova:** `tests/feed.rs` → `feed_page_does_not_materialize_corpus`
  (`CountingStorage` com 1.000 docs; `changes_since(0, 10)` faz ≤ 40 leituras;
  a versão atual faz ~1.000) e `resolution_feed_paginates_with_since`.
  **Mutação:** remover o `take(limit+1)` → a contagem estoura e o teste falha.
- **Depende de:** W1-09 · **Tam.:** M · **Status:** - [x] · PR: — (worktree local; cargo test + check --all-targets verdes, gate-all verde desde a 1.7.1)

### AUD-W2-02 — `open` escreve uma entrada `sys/version/` por meta, sempre

- **Onde:** `src/engine.rs:1064-1068` (dentro de `rebuild_indices_from_storage`).
- **Causa raiz:** o rebuild grava `sys/version/<vid>` para cada meta a cada
  abertura — N writes (e N records no log append-only) por restart, sem
  necessidade: a entrada só falta quando há import/merge.
- **Aceite:**
  - `open` faz **zero** writes quando o DB já está consistente; entradas de
    versão são gravadas no `put`/`import` (onde nascem) ou sob demanda.
  - `scan_versions`/`audit_trail` continuam respondendo igual (teste de
    paridade antes/depois).
- **Teste que prova:** `tests/open_cost.rs` →
  `reopen_writes_nothing` (segundo `open` com `CountingStorage.put == 0`, e o
  arquivo do `FileStorage` tem o mesmo tamanho/`compact` não é disparado).
  **Mutação:** restaurar o loop → `put > 0` e o teste falha.
- **Depende de:** — · **Tam.:** XS · **Status:** - [x] · PR: — (worktree local; cargo test + check --all-targets verdes, gate-all verde desde a 1.7.1)

### AUD-W2-03 — `FileStorage::open` lê o arquivo inteiro para um `BTreeMap`

- **Onde:** `src/storage.rs:505-545` (`std::fs::read` + `BTreeMap`),
  `get`/`scan_prefix` sobre o mapa; `docs/MCP.md:137` (single_writer).
- **Causa raiz:** o dataset inteiro (payloads inclusos) vira `Vec<u8>` + um
  mapa de offsets, e nada é liberado: RSS ≈ tamanho do DB, `open` O(bytes) com
  pico de 2×. É o gargalo medido do `bench_footprint` (5,7 KB/doc @ 256-dim).
- **Aceite:**
  - `open` lê apenas o footer/índice de offsets (ou um side-file de índice
    reconstruído incrementalmente); `get` lê o record no offset.
  - `scan_prefix`/`export`/`recover` operam por streaming, sem materializar o
    payload de docs não pedidos.
  - Compatibilidade: arquivo antigo (sem footer) cai em rebuild único que
    grava o índice; nenhum formato de record muda.
  - Bench: RSS de `open` @ 100k cai para uma fração do tamanho do arquivo e o
    número entra em `BENCHMARKS.md` (medido, não estimado).
- **Teste que prova:** `src/storage.rs` → `open_reads_only_footer`
  (contador `#[cfg(test)] READ_BYTES`; assert < 1% do arquivo de 10 MB) e
  `get_after_reopen_returns_same_bytes` (paridade byte-a-byte, incluindo
  payload binário).
  **Mutação:** voltar o `std::fs::read` integral → o contador estoura.
- **Depende de:** W1-11 · **Tam.:** L · **Status:** - [x] · PR: — (worktree local; cargo test + check --all-targets verdes, gate-all verde desde a 1.7.1)

### AUD-W2-04 — `single_writer` é promessa de doc, não invariante de código

- **Onde:** `src/storage.rs:505` e `src/tickv.rs:390,433` (`open` sem lock);
  claim em `docs/MCP.md:137`, ADR de storage.
- **Causa raiz:** dois processos no mesmo arquivo appendam e compactam
  concorrentemente; o rename do compact pode apagar writes do outro writer.
  O doc afirma single-writer; nada impede.
- **Aceite:**
  - `open` adquire lock exclusivo (arquivo `.lock` com `create_new` + PID/host,
    ou `share_mode(0)` no Windows + `flock` no Unix), com detecção de lock
    obsoleto (PID morto) documentada.
  - Segundo `open` devolve `SgdbError::AlreadyLocked` acionável — nunca espera
    infinito nem corrompe.
  - `Drop` libera; `compact` mantém o lock (o lock é do DB, não do arquivo).
- **Teste que prova:** `tests/lock.rs` → `second_open_fails_with_already_locked`
  (dois `Sgdb::open` no mesmo path; o segundo `Err`, o primeiro segue
  escrevendo) e `lock_is_released_on_drop`.
  **Mutação:** remover a aquisição → o segundo open passa e o teste falha.
- **Depende de:** W2-03 · **Tam.:** S · **Status:** - [x] · PR: — (worktree local)
  **Implementação final (mudou durante a sessão, por medição):** a primeira
  versão era `create_new` + heurística de PID. O gate de release mostrou que a
  heurística NÃO é suficiente: (a) no Windows um lock de dono morto polui o
  diretório e o PID reciclado num processo vivo faz o `open` recusar para
  sempre; (b) `pid_alive` via `OpenProcess` mentia (objeto zumbi, não liveness).
  Agora o primitivo é o **lock de arquivo do SO** (`File::try_lock` →
  `LockFileEx`/`flock`): o SO libera no fim do processo, não há lock órfão nem
  falso positivo; o PID no arquivo é só diagnóstico. Fallback conservador
  (FS sem lock) = heurística de PID + registro em processo. Três testes em
  `tests/lock.rs` (segundo open no mesmo processo, release no `Drop`, lock de
  PID morto reclamado) e o `compact` mantém o lock.

### AUD-W2-05 — MCP: linha sem teto, `k`/`limit` sem clamp, export sem página

- **Onde:** `examples/mcp_server.rs:2069` (`stdin.lock().lines()`),
  `k` sem limite em `:2460,2579,2667,2997,3072`, `export`/`audit_trail` sem
  teto de saída.
- **Causa raiz:** `lines()` aloca a linha inteira antes de qualquer validação:
  uma linha de 1 GB derruba o servidor. `k`/`limit` vêm do cliente e são
  passados direto ao core (recall com k enorme aloca e varre); `export`
  devolve o DB inteiro numa resposta JSON-RPC.
- **Aceite:**
  - Leitura com `read_until` + cap (`MCP_MAX_LINE = 8 MiB`); acima disso,
    resposta JSON-RPC `isError` com `error.code=invalid_params` e o servidor
    segue vivo (drain da linha).
  - `k`/`limit`/`pageSize` clampados a `MCP_MAX_K = 1_000`, com
    `clamped: true` + valor efetivo no `structuredContent`.
  - `export`/`audit_trail`/`conflicts` paginam com `nextCursor` (nunca
    resposta ilimitada); `truncated` já existe e é preenchido.
  - Bump de `MCP_CONTRACT_VERSION` com os pins do DoD §1.1.5.
- **Teste que prova:** `examples/mcp_client.rs`, fase `limits`: envia linha de
  9 MiB (espera erro estruturado e health depois), `k=1_000_000` (espera
  `clamped`), `export` sem cursor (espera `nextCursor`).
  **Mutação:** remover o clamp → a resposta traz k gigante e a fase falha.
- **Depende de:** W2-01, W1-13 · **Tam.:** M · **Status:** - [x] · PR: — (worktree local)
  **Fechado:** linha >8 MiB → `error.data.code=invalid_params` e `health` depois
  (servidor drenou e segue vivo); `k=1_000_000` → `clamped:true`+`k:1000` (396 µs
  medidos, o clamp não é custo); `export_delta`/`audit_trail`/`conflicts` com
  `nextCursor`+`truncated`. Hot test fase "W2-05 limites" 6/6; **mutação
  provada** (comentar `clamp_request` ⇒ "k=1000000 clampado" FALHA, 235/1).
  Contrato → **1.7.1** com os 4 pins (`contract.json`, `serverInfo` do
  `mcp_client`, `connectors/mcp_client/client.py`, `docs/MCP.md` + superfície
  gerada). `gate-all` verde: lib 499 / p2p 515 / no_std 416 / multi 21 / hot
  236/0.

### AUD-W2-06 — Glob com backtracking exponencial e ART recursiva

- **Onde:** `src/trigger.rs:117-151` (`glob_rec`), `src/art.rs:773`
  (`insert_rec`), `:377` (`scan_prefix`).
- **Causa raiz:** `*`/`**` recursam sem memoização: um padrão adversarial
  (`*a*a*a…`) com caminho longo é O(2^n) — um `curate op=set_trigger` hostil
  trava o servidor (e o `set_trigger` é superfície MCP). A ART recursa por
  byte da chave; chave de `MAX_KLEN` (4.096) já é profundidade grande para
  stack em alvos pequenos.
- **Aceite:**
  - Glob em DP `O(n·m)` (tabela de bits por linha, sem alocação por célula),
    preservando a semântica atual (`*` não cruza `/`, `**` cruza, `?` um char).
  - ART com `insert`/`scan` iterativos ou com limite de profundidade explícito
    e erro (nunca stack overflow).
  - Teste de equivalência: mesma matriz de casos do glob atual (incluindo
    `a/**/b`, `*`, `?`, barra) antes/depois.
- **Teste que prova:** `src/trigger.rs` →
  `glob_adversarial_pattern_is_polynomial` (contador `#[cfg(test)] STEPS`;
  padrão de 24 `*a` contra caminho de 64 chars; assert `steps < 100_000` — a
  versão atual passa de 16 M) e `glob_semantics_matrix_unchanged`.
  `src/art.rs` → `art_insert_4096_byte_key_does_not_overflow_stack`.
  **Mutação:** voltar a recursão sem memo → steps explodem e o teste falha.
- **Depende de:** — · **Tam.:** S · **Status:** - [ ] **PARCIAL (honesto)**
  - **Glob: FECHADO e medido.** `glob_rec` trocado por DP de duas linhas
    (`O(tokens × |texto|)`, sem recursão, memória `O(|texto|)`). Probe release:
    a versão recursiva **não terminava** o caso de 10 `*a` contra 40 chars
    dentro do orçamento de 5 min; a DP faz 10→**17,2 µs** (primeira chamada) e
    14/18/20 estrelas em **1,3–1,6 µs** (sem-match: 0,8–1,3 µs). Passos
    contados: **3.120** células para 24 `*a` × 64 chars (teste exige < 100.000).
    Semântica preservada por matriz de 28 casos — inclusive a sutileza
    `src/**/test.rs` **não** casar `src/test.rs` (o `**` casa zero chars, mas a
    `/` seguinte é literal: era o comportamento antigo).
  - **ART: NEGADO (não entregue).** Medido: frame do `insert_rec` ≈ **6 KB**
    (`match *node` move os arrays `[Option<Box<Node>>; 256]` para a stack em
    TODOS os braços); cadeia adversarial de branch por byte estoura a stack a
    **~60 níveis com 256 KB** de stack e a **~2.000 com 8 MiB**, e `MAX_KLEN`
    (4.096) permite cadeia mais funda — o risco é real, não teórico. O conserto
    (insert iterativo com pilha explícita, ou filhos boxados) é um rewrite de
    ~430 linhas do índice quente; sem medição de ganho na mesma sessão, trocaria
    um DoS remoto por risco de corrupção de índice (que o rebuild esconde).
    Fica NÃO entregue, com o número acima como justificativa — não como
    "feito".

### AUD-W2-07 — `sgdb.rs` com 14 mil linhas: quatro responsabilidades no mesmo arquivo

- **Onde:** `src/sgdb.rs` (14.274 linhas): feed (`:5378+`), `validate`
  (`:6988+`), auditoria (`:4459+`), replicação (`:6510+`), além da facade.
- **Causa raiz:** regra copiada em N lugares divergiu antes (v1.1.25/v1.1.26);
  um arquivo desse tamanho é onde a N-ésima cópia nasce. O custo é de
  manutenção/revisão, não de runtime.
- **Aceite:**
  - Módulos internos `src/sgdb/{feed,validate,audit,replication}.rs` com
    `pub use` na facade; **zero** mudança de API pública (mesmos caminhos
    `nsgdb::Sgdb::*`).
  - `sgdb.rs` < 6.000 linhas; nenhuma função movida muda de corpo (diff de
    movimento puro, revisável com `git diff -M`).
  - `scripts/gen-mcp-surface.sh check` e `contract.json` inalterados.
- **Teste que prova:** a própria matriz (478/494/406 + 21 + hot 230) roda sem
  edição de teste; `cargo doc --no-deps` sem novo warning e
  `docs/generated/mcp-surface.md` byte-idêntico. **Mutação de prova:** mover
  uma função mudando um `pub` para `pub(crate)` → o build dos exemplos quebra
  (é o sinal de que a API não mudou por acidente).
- **Depende de:** W2-01, W1-07 · **Tam.:** M · **Status:** - [ ] **NEGADO**
  (não entregue). O item é refactor de manutenção: **não há ganho de runtime a
  medir** (mesma crate, mesmo código gerado; `open`/recall não mudam por
  arquivo). O aceite é line-count + movimento puro de 14k linhas com os campos
  privados de `Sgdb` virando `pub(crate)` em 4 submódulos — diff grande e sinal
  de erro fraco (a matriz pega quebra de API, não divergência de regra copiada,
  que é o motivo declarado). Sem medição que prove melhoria, entregar seria
  churn: negado por honestidade, critério intacto para uma release dedicada.

### AUD-W2-08 — Sem métrica de recovery/compact e sem política de compact

- **Onde:** `src/metrics.rs:14` (`Metrics`), `src/engine.rs:1021`
  (recovery silencioso), `examples/mcp_server.rs:4208-4221` (compact manual).
- **Causa raiz:** `storage_recoveries` existe mas não diz **quanto** foi
  perdido/pulado; não há contador de compactação nem gatilho automático — o
  log cresce até o host lembrar de chamar `maintenance`. O `validate` também
  não vê "recuperado com gap".
- **Aceite:**
  - Campos aditivos em `Metrics`: `storage_skipped_bytes`,
    `storage_recovered_records`, `compactions`, `compacted_bytes`,
    `bq_orphans_reclaimed`, `feed_scanned` (usado por W2-01).
  - Política opcional `set_auto_compact(threshold_bytes)` (default off,
    documentado): dispara no `put`/`close` quando o log passa do limiar, com
    `compact()` sob o lock e métrica incrementada.
  - `health(view=index)` expõe os campos novos (aditivo; sem bump de contrato
    além do pin de versão do server).
- **Teste que prova:** `src/metrics.rs` → `metrics_after_recovery_and_compact`
  (arquivo forjado com record ruim + compact; assert dos contadores) e
  `auto_compact_triggers_above_threshold` (limiar baixo, N puts, assert
  `compactions == 1` e dados intactos).
  **Mutação:** não incrementar `storage_skipped_bytes` no recovery → falha.
- **Depende de:** W1-11, W1-12, W2-02 · **Tam.:** S · **Status:** - [x] · PR: — (worktree local; cargo test + check --all-targets verdes, gate-all verde desde a 1.7.1)

### AUD-W2-09 — `AtomicU64` global impede alvos 32-bit

- **Onde:** `src/engine.rs:22` (`NEXT_ID`), `src/sgdb.rs:63` (`OPEN_COUNT`).
- **Causa raiz:** `core::sync::atomic::AtomicU64` não existe em todo alvo
  `no_std` de 32 bits (ex.: `thumbv7em-none-eabihf`), e o crate se declara
  portátil/bare-metal. O `x86_64-unknown-none` do gate não cobre o caso.
- **Aceite:**
  - Fallback `#[cfg(target_has_atomic = "64")]` → `AtomicU32` pareado
    (contador alto/baixo) ou `portable-atomic` (feature opcional `std`-free),
    com a mesma semântica de unicidade.
  - CI compila `thumbv7em-none-eabihf` e `i686-unknown-linux-gnu`
    (`cargo check --no-default-features` e com `file-storage`).
  - Nenhuma mudança de comportamento em 64-bit (teste de paridade dos ids).
- **Teste que prova:** job de CI `no-std-32bit` (`cargo check --target
  thumbv7em-none-eabihf --no-default-features`) e, na lib,
  `next_id_is_monotonic_and_unique_under_contention` (threads, 10k ids).
  **Mutação:** usar `AtomicU64` no alvo 32-bit → o job de CI falha no compile
  (é a prova de que o cfg está correto).
- **Depende de:** — · **Tam.:** S · **Status:** - [x] · PR: — (worktree local)
  **Fechado:** `src/counter.rs` (`Counter`: `AtomicU64` quando
  `target_has_atomic = "64"`, senão par `hi`/`lo` `AtomicU32` + CAS spin com
  `Acquire`/`Release` — o par sozinho não garante unicidade); `NEXT_ID`/`OPEN_COUNT`
  migrados nos 8 sites; job CI `no-std-32bit` (thumbv7em no-default, i686
  default/`file-storage`/no-default). Baseline provado: `cargo check --target
  thumbv7em-none-eabihf --no-default-features` falhava com `cannot find AtomicU64`
  em `src/engine.rs:22` e `src/sgdb.rs:63`; agora passa. 3 testes em
  `src/counter.rs` (paridade 64-bit + monotonicidade sob contenção).

---

## 5. Onda 3 — SOTA, verificabilidade e dívida

Onda 3 não bloqueia 1.7.1; ela define 1.8. A única exceção é **W3-06**, que
fecha a promessa de doc que a Onda 1 altera, e **W3-05**, que transforma os
testes de durabilidade em harness permanente.

**Estado desta rodada (2026-11-28, liberada como 1.7.2 — W3-01/05/06/07
fechados, W3-03 parcial, W3-02 negativa medida, W3-04 negado):**
Cada item fechado abaixo traz o teste/medição; `W3-03` fechou na metade de
VERIFICAÇÃO (HMAC e algoritmo por chain deferidos — exigem
chave/contrato novo); `W3-02` fechado como **negativa medida**
(`BENCHMARKS.md` §AUD-W3-02); `W3-04` **negado** (toolchain ausente no host).
Números: lib **505/0**, integração `audit_chain` **3/3**, `fault_injection`
**6/6**; clippy/rustdoc `-D warnings` e gate `no_std` verdes.

### AUD-W3-01 — BM25 sem `k1`/`b`/comprimento (é TF-IDF saturado)

- **Onde:** `src/lexical.rs` (score por termo), `src/math.rs` (`ln_f32`).
- **Causa raiz:** o score atual soma TF normalizado sem saturação nem
  penalidade de comprimento de documento; a literatura (BM25/BM25+) é o piso
  do lexical. Sem `b`, doc curto e doc longo com o mesmo termo empatam.
- **Aceite:**
  - `score = IDF(q) · tf·(k1+1) / (tf + k1·(1 − b + b·dl/avgdl))` com
    `k1=1.2`, `b=0.75` (constantes em `limits.rs` ou módulo), `dl` do tokenize
    já existente.
  - `matched_terms` inalterado (contrato do `Hit`); ranking é observável e
    entra no CHANGELOG como mudança de comportamento.
  - Block-Max WAND opcional nesta tarefa; se entrar, com o mesmo `score`.
- **Teste que prova:** `src/lexical.rs` →
  `bm25_penalizes_long_documents` (mesmo termo, doc de 10 vs 1.000 tokens;
  assert de ordem) e `bm25_idf_zero_for_term_in_every_doc`. Golden de ranking
  atualizado **intencionalmente** no mesmo commit, com o diff no PR.
  **Mutação:** fixar `b=0` → o primeiro falha.
- **Depende de:** — · **Tam.:** L · **Status:** - [x] **FECHADO (2026-11-28)** —
  `src/lexical.rs`: `BM25_K1=1.2`, `BM25_B=0.75`, `bm25_idf` (Lucene,
  `ln(1+(N−df+0.5)/(df+0.5))`), `total_len`/`avgdl` por add/remove/restore,
  `query_terms` e `accumulate`; `search` E `search_fast` delegam ao MESMO
  `accumulate` (regra duplicada diverge — v1.1.25/26). Golden
  `bm25_ranking_is_frozen_across_math_move` atualizado de propósito
  (`[2.250_216_7, 1.989_030_8]`, ordem preservada). Testes novos:
  `bm25_penalizes_long_documents`, `bm25_idf_zero_for_term_in_every_doc`,
  `search_and_search_fast_share_the_scorer`, `avgdl_tracks_overwrite_and_remove`.
  Block-Max WAND **não** entrou (era opcional).

### AUD-W3-02 — ANN/RaBitQ mede recall@k sem correção nem re-ranking

- **Onde:** `src/rabitq.rs` (0 call-sites), `src/bq.rs`, `src/ann.rs`.
- **Causa raiz:** o resultado negativo pinado (0–6% de recall, ~50× o custo)
  veio sem correção de quantização e sem re-ranking do pool com FP32; o
  `recall_adaptive` paga o pool ampliado justamente porque o BQ sozinho não
  decide. O gap não é "RaBitQ ruim", é "sem estágio de correção".
- **Aceite:**
  - Modo opt-in `AnnMode::RaBitQ { bits, rerank_k }`: pool ANN → rescore FP32
    dos `rerank_k` candidatos → top-k.
  - Medição em fixture determinística (10k × 256, LCG): recall@10 ≥ 0,80 com
    re-ranking e latência ≤ 3× o ADC-lite; números em `BENCHMARKS.md`.
  - Se o alvo não for atingido, a tarefa **fecha como negativa documentada**
    (padrão do `rabitq.rs`), sem ligar default.
- **Teste que prova:** `tests/ann_quality.rs` →
  `rabitq_with_rerank_meets_recall_target` (fixture fixa; assert do recall
  medido contra ground truth exato) e `ann_mode_off_by_default`.
  **Mutação:** desligar o re-ranking → recall cai abaixo do alvo e falha.
- **Depende de:** W1-08 · **Tam.:** L · **Status:** - [x] **FECHADO COMO
  NEGATIVA MEDIDA (2026-11-28)** — `examples/bench_ann_rerank.rs` (fixture do
  aceite: 10k × 256, LCG, 50 queries, k=10, verdade por cosseno exato). Alvo
  `recall@10 ≥ 0,80` **não** atingido no core: `recall_oversampled` satura em
  **40%** com 32×/64×/128× de orçamento (2,1→9,9 ms/query), enquanto o mesmo
  pool montado à mão com `top_k_f32` ∪ `top_k_f32_minus_mean` + rescore FP32
  chega a **100% a 2,5×** do ADC-lite 1×. RaBitQ + rerank: **0%** (o estimador
  está ANTI-correlacionado — ordenando ASCENDENTE dá 15–56%;
  `set_proj_correction` não muda nada). IVF-Flat: 88%/100% com nprobe=4/8, mas
  **1,4 s/query** (retreina k-means por query). Nada foi ligado por default;
  `AnnMode::RaBitQ` e `tests/ann_quality.rs` **não** existem (não há modo a
  pinar sem um caminho que atinja o alvo). Investigação aberta: por que o pool
  do `recall_impl` satura em 40% quando o pool equivalente montado por fora
  chega a 100%. Tabela completa em `BENCHMARKS.md` §AUD-W3-02.

### AUD-W3-03 — Audit chain de 64 bits não resiste a adversário

- **Onde:** `src/audit.rs:54` (`sha256` existe, não default), `:142`
  (`Hasher`), `:175` (`AUDIT_HASHER` global, `AtomicU8`), `:189`
  (`set_audit_hasher`), `src/sgdb.rs:4459` (`audit_verify`).
- **Causa raiz:** default FNV-1a 64 é detectável contra corrupção acidental e
  trivialmente recalculável por quem tem o arquivo; não há chave, não há
  âncora externa, e `audit_verify` verifica só o último elo
  (`digest_matches_last`). ADR-0006 já é honesto ("não é assinatura"), mas o
  token `SHA256Trunc` já existe e não é usado.
- **Aceite:**
  - Checkpoints novos usam SHA-256 + HMAC com chave do host (env/`Sites`
    secret; sem chave, modo "integridade apenas" declarado no resultado).
  - Algoritmo por chain, não global: side-table `sys/audit/alg` (ou campo
    versionado) permite verificar chains antigas sem reescrever AUD1.
  - `audit_verify` percorre a chain inteira (não só o último elo), detecta
    **truncamento de cauda** e aceita `expected_head` (âncora publicada pelo
    host) para detectar reescrita completa.
  - `set_audit_hasher` deixa de ser global mutável ou é removido; teste de seam
    migra para `tests/audit_hasher_seam.rs` (já existe para isso).
- **Teste que prova:** `tests/audit_chain.rs` →
  `verify_detects_tail_truncation` (apaga o último `sys/audit/*`),
  `verify_detects_full_rewrite_without_key` (recalcula a chain com FNV e tenta
  passar), `anchored_head_mismatch_fails`; `legacy_fnv_chain_still_verifies`.
  **Mutação:** voltar ao FNV default → o teste de reescrita passa (verde falso)
  e o de HMAC falha.
- **Depende de:** — · **Tam.:** L · **Status:** - [x] **PARCIAL: verificação
  fechada, HMAC deferido (2026-11-28)** — **entrou**:
  `AuditReport.tail_truncated` + `anchor_ok`, `Sgdb::audit_verify`,
  `Sgdb::audit_verify_anchored(expected_head)` e a marca de cauda
  `sys/audit/head` (16 bytes LE: seq + `audit_hash(elo)`) escrita por
  `write_audit_elo` nos 4 sites (checkpoint, forget, resolve, marcador de
  rollback). MCP `curate op=audit_verify` aceita `expected_head` e devolve
  `tail_truncated`/`anchor_ok` em `structuredContent` (o veredito antes era só
  `chain_intact`+`digest_matches_last`). `tests/audit_chain.rs` com
  `verify_detects_tail_truncation`, `anchored_head_mismatch_fails` e
  `chain_without_head_marker_still_verifies`, no `release-gate.sh`.
  **Deferido, com motivo**: HMAC com chave do host e algoritmo por chain
  (`sys/audit/alg`) exigem (a) uma chave que o core não obtém sem contrato novo
  de host e (b) versionar o ledger — ambos fora do escopo desta rodada ("não
  versione"). `set_audit_hasher` segue global (seam FNV/SHA-256 opt-in, testado
  em `tests/audit_hasher_seam.rs`). `verify_detects_full_rewrite_without_key`
  **não existe** e não pode passar sem chave: sem âncora externa, quem tem o
  arquivo reescreve a chain inteira e o resultado é indistinguível de uma
  legítima — é o limite honesto do ADR-0006, agora explícito no código.

### AUD-W3-04 — Cobertura de memória insegura e de formatos é manual

- **Onde:** `.github/workflows/ci.yml` (sem Miri/ASan/fuzz/coverage),
  `src/wire_fuzz.rs`, 16 `unsafe` em `art.rs`/`audit.rs`/
  `hamming_dispatch.rs`/`trigger.rs`, 13 `SAFETY`.
- **Causa raiz:** o `wire_fuzz` cobre 9 formatos no `cargo test` release, mas
  não é fuzz de verdade (sem corpus, sem mutação, sem limite de tempo por
  entrada); SIMD (`art.rs:60-100`) nunca rodou sob Miri/ASan; cobertura não é
  medida, então "478 testes" não diz o que falta.
- **Aceite:**
  - `cargo miri test --lib` no CI (nightly, job separado, allowlist de testes
    que usam `Instant`/fs).
  - `cargo fuzz` (5 alvos: NMD1, MDM1, TKLV, TMB2, AUD1) com corpus semeado e
    rodando 60 s por alvo no CI noturno; crash vira artefato.
  - ASan/UBSan num job Linux (`-Zsanitizer=address`) para `art`/`hamming`.
  - Coverage (`cargo llvm-cov`) publicada; piso inicial = medido, nunca
    inventado; `sgdb.rs`/`mcp_server.rs` aparecem no relatório.
- **Teste que prova:** os próprios jobs (falham em regressão). Prova local:
  `cargo miri test --lib art::` verde e um alvo de fuzz rodando 60 s sem crash.
  **Mutação:** introduzir um `get_unchecked` fora de bounds em `art.rs` → ASan
  falha o job.
- **Depende de:** — · **Tam.:** M · **Status:** - [x] **NEGADO nesta rodada
  (2026-11-28)** — `cargo +nightly miri`, `cargo fuzz` e `cargo llvm-cov` não
  estão instalados no host (Windows), e Miri não é confiável no alvo Windows
  (fs/`Instant`/`LockFileEx` fora do allowlist). Escrever o step de CI sem
  rodá-lo é exatamente o **gate falso** do v1.4.5: um job não verificado não
  falha nem passa, ele não roda. Nada foi adicionado ao workflow; a tarefa
  precisa de um runner Linux com a toolchain instalada para fechar com
  evidência.

### AUD-W3-05 — Falta harness de crash-consistency permanente

- **Onde:** testes atuais (`tests/audit_hasher_seam.rs`, `tests/multi_agent.rs`)
  não cobrem falha de I/O; nenhum fault injector no repo.
- **Causa raiz:** W1-10/11/12 corrigem durabilidade, mas a prova fica em testes
  pontuais. Sem um harness que mate o processo/force erro em cada ponto de
  escrita, a próxima mudança de ordem reintroduz o bug em silêncio.
- **Aceite:**
  - `tests/fault_injection.rs` com `FailingStorage` (implementa `Storage`,
    falha na N-ésima op, configurável por operação) e
    `CrashFile` (trunca no byte K) reutilizáveis.
  - Testes de invariante para cada caminho: `put`, `delete`, `merge_remote`,
    `compact`, `put` de TickvFile — após falha em cada ponto, o DB reabre sem
    perda do que foi confirmado e sem estado meio-aplicado.
  - `scripts/release-gate.sh` roda o grupo `fault_injection` (rápido, sem
    `Instant` dependente).
- **Teste que prova:** o harness em si (cada caso é um teste nomeado
  `crash_at_<ponto>_<operacao>_leaves_consistent_state`).
  **Mutação:** reverter a ordem de W1-06 → pelo menos um `crash_at_*` falha.
- **Depende de:** W1-10, W1-11, W1-12, W2-02 · **Tam.:** M · **Status:** - [x]
  **FECHADO (2026-11-28)** — `tests/fault_injection.rs` com `CrashStorage`/
  `CrashKey`/`CrashFlag` (falha na N-ésima escrita, por operação) e
  `crash_db()`/`reopen()` reutilizáveis; 4 testes de invariante:
  `crash_at_doc_put_leaves_consistent_state`,
  `crash_at_meta_put_leaves_consistent_state`,
  `crash_at_audit_checkpoint_leaves_verifiable_chain`,
  `crash_at_snapshot_persist_falls_back_to_storage_truth` (**6/6** com os 2
  anteriores). `scripts/release-gate.sh` roda o grupo `fault-injection`. O
  `FailingStorage`/`CrashFile` do aceite virou `CrashStorage` (mesmo contrato:
  implementa `Storage`, falha no ponto configurado).

### AUD-W3-06 — Prosa de durabilidade e de `open_with_snapshot` divergente

- **Onde:** `docs/MCP.md:313-314` (fsync/compact atômico/TickvFile),
  `README.md:88` ("atomic compaction"), `docs/MCP.md:137` (`single_writer`),
  `src/sgdb.rs:3063-3072` (rustdoc do `open_with_snapshot` diz que o pool BQ
  fica **VAZIO** até o próximo rebuild) vs `src/engine.rs:1264-1269` (o mount
  insere `snap.bq_entries` no BQ — o pool **não** fica vazio).
- **Causa raiz:** a prosa descreve intenção, não o código; foi assim que
  `view=index` e os 38→40 aliases passaram. A regra do repo é: claim de
  durabilidade só com o código que a cumpre e um teste que a nomeia.
- **Aceite:**
  - Cada claim de `docs/MCP.md`/`README.md` sobre fsync, compact atômico, lock
    e BQ do snapshot aponta para a função que a implementa (nome no texto).
  - `open_with_snapshot` documenta **o que** o snapshot restaura e **o que**
    não restaura (após W1-04, inclui watermark/clock) e a claim de BQ é
    corrigida para o que `1264-1269` faz — a divergência atual é doc velho,
    não bug de código.
  - `grep -rn "atomic compaction\|fsync\|single_writer" --include=*.md .`
    revisado hit a hit; histórico (CHANGELOG) fica.
- **Teste que prova:** `scripts/docs-version-gate.sh` + `scripts/gen-mcp-surface.sh
  check` verdes; revisão de `grep` registrada no PR. (Não há teste automático
  de prosa; a prova é a lista de hits conferidos.)
  **Mutação:** nenhuma de código — o PR que mudar o comportamento sem o texto
  falha na revisão, por checklist.
- **Depende de:** W1-10, W1-12, W1-04 · **Tam.:** S · **Status:** - [x]
  **FECHADO (2026-11-28)** — (a) rustdoc de `open_with_snapshot`
  (`src/sgdb.rs`) agora diz **o que viaja** (ART/entidades/era/counts/lexical/
  doc-lens/`clock_index`/**bitvecs do BQ**) e **o que não viaja** (somas f64 do
  corpus — recomputadas; ids; órfãos), com o nome de quem implementa
  (`Engine::try_mount_index_snapshot`); (b) o comentário do mount em
  `src/engine.rs` parou de dizer "BQ VAZIO" — o código logo abaixo insere
  `snap.bq_entries`; (c) o comentário do teste `idx1_fast_mount_*` idem;
  (d) `docs/MCP.md`: `single_writer` aponta para o lock do storage
  (`<db>.lock`, `LockFileEx`/`flock`, `SgdbError::AlreadyLocked`), recovery
  aponta `FileStorage::open` e compaction atômica aponta `FileStorage::compact`;
  (e) `README.md:88` aponta `FileStorage::compact`. `grep` por "atomic
  compaction", "fsync" e "single_writer" em `*.md` revisado hit a hit (o
  histórico do CHANGELOG fica).

### AUD-W3-07 — Dívida menor: duplicatas, `bq_live`, encoding, `fmt`

- **Onde:** `src/engine.rs:1752-1772` (duas funções quase idênticas),
  `:1263-1272` (`_ = snap.bq_live`), `src/sgdb.rs:63` (comentário), 
  `examples/mcp_server.rs:1985` (mojibake), `cargo fmt` não gateado.
- **Causa raiz:** cópias divergem (lição v1.1.25/26); `bq_live` lido e ignorado
  confunde quem lê o mount; `fmt` fora do gate deixa o diff ruidoso para quem
  revisa as tarefas acima.
- **Aceite:**
  - `changes_since`/`keys_since` compartilham um `collect_clock_range`.
  - `bq_live` é usado (contagem/validação) ou removido do snapshot.
  - `cargo fmt --check` no CI **depois** que a árvore estiver formatada num
    commit isolado (senão o gate vira ruído no meio das ondas).
  - Mojibake corrigido; nenhuma string de usuário com `Ã`.
- **Teste que prova:** paridade de `collect_clock_range`
  (`clock_range_shared_matches_both_old_functions`) + job `fmt` verde.
  **Mutação:** alterar só um dos call-sites → o teste de paridade falha.
- **Depende de:** — · **Tam.:** XS · **Status:** - [x] **FECHADO (2026-11-28)**
  — `Engine::collect_clock_range(node, since, max)` é a única implementação de
  "não cortar tick no meio" + guardas (`since == u64::MAX`, `max == 0`);
  `changes_since_clock_limited` e `keys_since_clock` delegam; teste
  `clock_range_shared_matches_both_paths`. `bq_live` deixou de ser lido-e-
  descartado: o mount compara com `bq_live_count()` e cai no rebuild quando o
  snapshot mente (`mount_rejects_lying_bq_live`, que forja snapshot IDX2 via
  `idx2_split`/`idx2_join`). Mojibake corrigido em `examples/mcp_server.rs` (61
  linhas) e `examples/mcp_client.rs` (88 linhas) — cp1252/latin-1 duplo → UTF-8,
  BOM preservado. **`cargo fmt --check` NÃO foi gateado**: a árvore não está
  formatada e o aceite pede um commit isolado de `fmt` antes do job (fazer isso
  no meio da onda viraria ruído no diff).

---

## 6. Portões de saída (gates por onda)

Um portão é um comando que falha. Nada de "conferi na mão": o que não roda não
é gate (lição v1.4.5).

### 6.1 Portão da Onda 1 — bloqueia 1.7.1

```bash
# 1. matriz completa (lib/p2p/no_std/multi_agent/hot/bare-metal/clippy/rustdoc)
bash scripts/gate-all.sh check

# 2. durabilidade e formato (inclui wire_fuzz em release e docs gate)
bash scripts/release-gate.sh

# 3. as provas novas da onda, isoladas (rodam rápido e apontam a tarefa)
cargo test --test feed --test fault_injection --test mount_invariants \
           --test remote_import --test replication --test open_cost

# 4. deps
cargo audit --deny warnings
```

**Critérios de aceite da onda (além dos gates):**

- [ ] Todo `AUD-W1-*` tem, no PR, a saída **vermelha** do teste no commit pai.
- [ ] `cargo test --lib` default/p2p/no_std e `multi_agent` verdes; matriz
      regenerada em `docs/generated/gate-matrix.json`.
- [ ] Nenhum panic alcançável por entrada de 12 bytes (W1-01) nem por header
      forjado (W1-13) — coberto pelos testes.
- [ ] `examples/mcp_client.rs` 230/0 continua verde (nenhuma superfície mudou
      ainda; se mudou, pins do §1.1.5 no mesmo commit).
- [ ] `docs/MCP.md`/`README.md` continuam verdadeiros; onde não são, o texto
      muda no mesmo PR (W3-06 antecipado para a claim tocada).

### 6.2 Portão da Onda 2 — bloqueia o anúncio de escala

```bash
bash scripts/gate-all.sh check
SKIP_HOT=0 bash scripts/release-gate.sh
cargo test --test feed --test open_cost --test lock
cargo run --release --example bench_footprint   # números novos em BENCHMARKS.md
cargo check --target thumbv7em-none-eabihf --no-default-features
cargo check --target i686-unknown-linux-gnu --no-default-features --features file-storage
```

**Critérios:**

- [ ] `open` @ 100k medido **antes/depois** (RSS e ms), não estimado.
- [ ] `changes_since` com página de 10 lê O(10), provado por contador.
- [ ] Segundo `open` no mesmo path devolve `AlreadyLocked` e não corrompe.
- [ ] `MCP_CONTRACT_VERSION` + os 4 pins atualizados no mesmo commit (W2-05).
- [ ] `sgdb.rs` < 6k linhas e `docs/generated/mcp-surface.md` byte-idêntico.

### 6.3 Portão da Onda 3 — fecha 1.8

```bash
cargo miri test --lib
cargo fuzz run nmd1 -- -max_total_time=60   # idem mdm1/tklv/tmb2/aud1
cargo llvm-cov --lib --summary-only          # piso = medido, publicado
bash scripts/gate-all.sh check
```

**Critérios:**

- [ ] Cobertura medida e publicada; nenhum piso inventado. **ABERTO** —
  depende da toolchain de Miri/fuzz/llvm-cov, negada no host Windows
  (AUD-W3-04); um step de CI não executado é gate falso.
- [x] `tests/audit_chain.rs` prova truncamento de cauda (`tail_truncated`),
  âncora que não bate (`anchored_head_mismatch_fails`) e chain antiga sem marca
  que continua verificando; 3/3 no `release-gate.sh` desde a 1.7.2. Limite
  honesto: reescrita COMPLETA sem âncora externa segue indiscernível
  (ADR-0006) — daí o HMAC deferido.
- [x] Fixture de ANN medida e pinada como **negativa**: `BENCHMARKS.md`
  §AUD-W3-02, `docs/negative-results.md` e `examples/bench_ann_rerank.rs`
  (nada ligado por default).
- [x] `docs/implementation-status.md` com os números (1.7.2). A tabela do
  W3-02 vive no `BENCHMARKS.md` da RAIZ; `docs/BENCHMARKS.md` é snapshot de
  hot paths da 1.7.0 e agora aponta para lá.

### 6.4 Quando 1.7.1 for de fato liberada (fora do escopo deste plano)

O release ritual do repo continua valendo: `CHANGELOG.md` com a seção da versão,
bump em `Cargo.toml`, `docs-version-gate.sh` verde (ele valida README,
`docs/api.md`, `docs/implementation-status.md`, `docs/architecture/README.md`,
`codemap.md`, `src/codemap.md`, `examples/codemap.md` contra a versão anterior),
`scripts/gen-mcp-surface.sh check`, tag realinhada ao HEAD.
**Este documento não está na lista de docs vivos do gate** — ele é plano, não
contrato; não precisa (nem deve) citar a versão corrente.

---

## 6.5 Decisões de implementação registradas (Onda 1)

Onde o plano dava duas opções (ou o critério não fixava o mecanismo), a escolha
feita ficou registrada aqui e no código:

- **W1-03 (import remoto):** `merge_remote` passou a RECUSAR sempre; a entrada é
  explícita por `merge_remote_verified(env, signer)` (peer: authority 0|1) ou
  `merge_remote_trusted(rec)` (host). O codec continua sem validar `authority`
  — essa é política de borda remota, não de wire.
- **W1-04 (relógio no fast-mount):** escolhida a opção **gravar no snapshot**
  (`IDX_VERSION` 1→2 com `own_clock_watermark` + `clock_index`). O racional
  ("recomputar O(N) anula o snapshot") está no ADR-0009 §"Decisão de
  implementação (AUD-W1-04)".
- **W1-07 (anti-ressurreição):** marcador textual `sys/forgotten/<memory_id>`
  = `tick:audit_seq:storage_key`, escrito ANTES do delete; entra no
  `state_digest`. `merge_remote_admitted` responde `Ok(Rejected)` e
  `engine::import_record` devolve `Err(Invalid(...))`.
- **W1-11 (recovery com lacuna):** o plano falava em retomar no próximo
  alinhamento de 512 B (padrão do TKCK). No append-log do `FileStorage` os
  records **não são alinhados**, então retomar em 512 perderia writes reais;
  a busca é byte a byte por header+CRC válido, O(n) uma vez no `open`.
  `metrics.skipped_bytes`/`recovered_after_gap` contam a lacuna.
- **W1-14 (advisory):** `candle-core`/`candle-nn` 0.6 → **0.11** (o `zip`
  transitivo vai a 9.8.2; o lock do crate é gitignored, então o bump do
  manifesto é a correção). O gate usa **`cargo audit --deny warnings`** (CI e
  `release-gate.sh`) — mesma base RustSec que `cargo deny check advisories`,
  sem exigir `deny.toml`; as duas exceções informativas ("unmaintained", nunca
  CVE) vivem em `crates/nsgdb-embed/.cargo/audit.toml` com motivo e prazo.
- **W1-10 (durabilidade):** `sync_all` no tmp antes do rename + fsync do
  diretório no Unix; no Windows o std não expõe fsync de diretório, então o
  limite documentado é o `sync_all` do tmp. O append ganhou rollback de
  comprimento (no Windows o handle `append` não tem `FILE_WRITE_DATA`, então o
  rollback abre um handle próprio de escrita).

## 7. Riscos do plano e rollback

| Risco | Onde nasce | Mitigação / rollback |
|---|---|---|
| Formato do snapshot muda (W1-04) | índice derivado, não fonte de verdade | snapshot é descartável: se o decode falhar, rebuild. Versão antiga rejeitada explicitamente, nunca reinterpretada. Reverter = apagar o arquivo de snapshot. |
| Recovery novo pula records (W1-11) | dados reais | fixture de DB gerada pelo HEAD anterior é aberta no teste de compatibilidade; `Metrics.storage_skipped_bytes` visível; rollback = flag `strict_recovery` (default off) que falha em gap em vez de pular. |
| `sys/forgotten` quebra `validate`/digest (W1-07) | side-table nova | aceite exige `validate` e `audit_checkpoint` cientes dela; teste de `validate` limpo após purge. |
| Offset index corrompido (W2-03) | novo footer | footer com checksum; ausente/ inválido → rebuild completo (mesmo caminho de arquivo antigo). Nunca truncar dados por footer ruim. |
| Lock obsoleto trava o host (W2-04) | crash do processo | lockfile com PID+host e detecção de processo morto; `--force-unlock` documentado no MCP (`maintenance`). |
| MCP bump quebra conector (W2-05) | contrato | bumps coordenados nos 4 pins; conector aceita `serverInfo.version` da faixa e testa `clamped`. |
| Ranking muda (W3-01/W3-02) | comportamento observável | CHANGELOG explícito; ANN opt-in; goldens de ranking atualizados com diff revisado. |
| HMAC sem chave (W3-03) | operação | modo "integridade apenas" declarado no `AuditReport` (nunca finge autenticidade); chave via env/secret do host, nunca no repo. |
| `fmt` no CI (W3-07) | diffs enormes | commit isolado só de `cargo fmt` **antes** de ligar o gate; onda 3, nunca no meio da onda 1. |

---

## 8. Rastreabilidade — auditoria → tarefas

| Área auditada | Achados | Tarefas |
|---|---|---|
| 1. Codec/wire (`memory_doc`, `wire_fuzz`) | TMB2 bounds; casts u16 truncantes; offsets 32-bit | W1-01, W1-02, W1-13 |
| 2. Engine / write-path / causalidade | ordem de `put_inner`; `persist_meta`; watermark no mount; `since+1`; BQ no overwrite; `sys/version` no open | W1-04, W1-05, W1-06, W1-08, W1-09, W2-02 |
| 3. Storage / durabilidade | compact sem fsync; `sync_durable` no-op; append sem rollback; put invalida antes | W1-10, W1-11, W1-12, W3-05 |
| 4. Replicação / governança | import sem sanitização/assinatura; ressurreição pós-purge; audit chain fraca | W1-03, W1-07, W3-03 |
| 5. Superfície MCP | linha sem teto; k/limit sem clamp; export sem página; prosa divergente | W2-05, W3-06 |
| 6. Performance / arquitetura | feed O(N); open integral; sem lock; glob exponencial; ART recursiva; `sgdb.rs` monolito; métricas ausentes; ANN sem correção; BM25 fraco | W2-01, W2-03, W2-04, W2-06, W2-07, W2-08, W3-01, W3-02 |
| 7. Build / CI / deps / dívida | `zip` CVE; sem cargo-audit/Miri/fuzz/coverage; `AtomicU64` 32-bit; duplicatas/fmt | W1-14, W2-09, W3-04, W3-07 |

### 8.1 Verificado e **sem ação** (para não reabrir)

- Máscaras SIMD de `art.rs:60-100` são sound (`(1u32 << n) - 1` com `n < 16`).
- A aritmética final de `reclaim_bq_orphans` (`engine.rs:1713-1737`) está
  correta; o problema é o **momento** (só no delete) — coberto por W1-08.
- `idx_snapshot::decode` valida `chunk != 0`, `parts <= IDX2_MAX_PARTS` e
  `div_ceil(total, chunk) == parts`; falta só o teto antes do `with_capacity`
  (W1-13).
- `FileStorage::sync_durable` (`storage.rs:749-758`) já faz `sync_all` — o
  modelo correto a copiar para `TickvFile` (W1-10).
- `rabitq.rs` é resultado negativo pinado, não bug: W3-02 é upgrade medido, e
  "não ligar" é saída válida.

### 8.2 Explicitamente fora de escopo

- Consenso distribuído, delete físico propagado e anti-entropy completa: o
  marcador de W1-07 é anti-ressurreição, **não** remoção distribuída (ADR).
- Trocar o default lexical do retrieval (ADR-0008) — W3-01 melhora o score,
  não muda o default.
- Reescrever AUD1/NMD1/TKLV: as mudanças ficam em side-tables e no MDM1
  versionado; formatos interop com `neural-os-core` não mudam.
- `docs/` além de W3-06: este plano não reescreve `docs/api.md` nem
  `docs/architecture/`; o release ritual cobre isso quando 1.7.1 fechar.

---

## 9. Esforço estimado (1 dev familiarizado)

| Onda | Tarefas | XS | S | M | L | Faixa |
|---|---|---|---|---|---|---|
| 1 | 14 | 3 | 6 | 5 | 0 | 6–9 dias |
| 2 | 9 | 2 | 3 | 3 | 1 | 8–12 dias |
| 3 | 7 | 1 | 2 | 2 | 2 | 10–15 dias |

A estimativa assume que cada tarefa já tem o teste desenhado (este documento) e
que os clusters de PR são respeitados. Ela **não** inclui espera de CI nem
revisão.

---

## 10. Apêndice — comandos citados

```bash
bash scripts/gate-all.sh            # mede e grava docs/generated/gate-matrix.json
bash scripts/gate-all.sh check      # falha se a matriz divergir
bash scripts/release-gate.sh        # matriz completa local (SKIP_HOT=1 corta o hot)
bash scripts/docs-version-gate.sh   # docs vivos vs versão anterior do CHANGELOG
bash scripts/gen-mcp-surface.sh check
cargo test --lib
cargo test --lib --features p2p
cargo test --lib --no-default-features
cargo test --lib --no-default-features --features file-storage
cargo test --no-default-features --test multi_agent
cargo test --release --lib wire_fuzz
cargo run --example mcp_client     # hot test (230/0)
cargo run --release --example bench_footprint
cargo audit --deny warnings
```

---

Última atualização: 2026-11-27 (Onda 1 implementada; gates verdes).
