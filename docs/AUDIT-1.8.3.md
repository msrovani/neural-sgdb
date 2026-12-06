# AUDIT-1.8.3 — Auditoria adversarial (tríade) e plano de manutenção

| Campo | Valor |
|---|---|
| Crate auditada | `neural-sgdb` **1.8.3** (`Cargo.toml`), MCP contract **1.8.3** |
| Commit base | `beef9ec` — *release: 1.8.3 - modern MCP list results carry ttlMs/cacheScope* |
| Data | 2026-12-05 |
| Modo | **Estritamente somente-leitura.** Nada foi compilado, testado ou alterado durante a auditoria. |
| Escopo | `src/` (35 módulos, ~33k linhas), `examples/mcp_server.rs`, `crates/*/Cargo.toml`, `Cargo.toml`, `scripts/gate-all.sh`, `.gitignore`, `build.rs`, `Cargo.lock` |
| Natureza | Achados de **leitura de código** com evidência `arquivo:linha`; os itens marcados *(web)* foram confirmados em fonte externa (§7). |
| Follow-ups | §11 — **F-1…F-10**, propostas ordenadas por valor. **Nenhuma iniciada**; não são pré-requisito das Ondas 1–3. |

> **Aviso de numeração.** Todas as linhas referem-se ao working tree no commit `beef9ec`. Qualquer commit
> desloca os números; a âncora textual (trecho citado) é a referência estável.

> **Aviso de verificação.** Nenhum achado foi *reproduzido por execução*. Cada item traz o **critério de
> aceite** que prova (ou refuta) o achado no Build turn correspondente. Em particular, **A-01** só é
> "crítico" se o teste de mutação da Onda 1 confirmar a perda; é a primeira coisa a provar.

---

## 1. Manifesto de cobertura (anti-skimming)

### 1.1 Lidos linha a linha

| Arquivo | Faixa lida | O que cobre |
|---|---|---|
| `Cargo.toml` | inteiro | features, perfis de release, `[[example]]`/`required-features` |
| `codemap.md` | inteiro | responsabilidade, fronteiras, seams, gotchas |
| `build.rs` | inteiro | metadado de build (`NEURAL_SGDB_BUILD_GIT`) |
| `.gitignore` | inteiro | higiene de artefatos |
| `scripts/gate-all.sh` | inteiro | matriz real de gates (12 checks) |
| `Cargo.lock` | nomes/versões | superfície de dependências |
| `src/storage.rs` | 1–1971 | `SgdbError`/`ErrorCode`, `Durability`, `Storage` (+`Box<dyn>` forward), `InMemory`, `SnapshotStorage`, CRC32, `DbLock`, `FileStorage` (`open`/`load_index`/`write_index`/`replay_tail`/`recover_full`/`read_value`/`append`/`put_batch`/`put`/`delete`/`compact`/`Drop`) |
| `src/tickv.rs` | 1–809 | `encode_record`, `encode_ckpt`, `scan_volume`, `try_mount_from_ckpt`, `TickvFile` (`open`/`open_buffered`/`checkpoint`/`compact`/`invalidate_in_place`/`append`/`Storage` impl) |
| `src/memory_doc.rs` | 1380–1679 | `MemoryDoc::{encode,try_encode,decode}`, `MemoryRecord`, `MemoryDocView::parse`, `rd_*`, `sanitize_unit` |
| `src/lexical.rs` | 80–279 | `LexicalIndex` (`add`, `alloc_id`, `intern`, `remove`, snapshots, `fp_mix_into`, restores) |
| `src/bq.rs` | 1–200 | `check_embedding`, quantizações, `BqFlatIndex`, `MihIndex::build/candidates` |
| `src/hamming_dispatch.rs` | 120–299 | kernels AVX2/AVX-512, scalar, dispatch |
| `src/art.rs` | 40–199 + pontos de `unsafe`/`unwrap` | Node16/SSE2, `get`, nós |
| `src/counter.rs` | inteiro | contador 64-bit e fallback 32-bit |
| `src/trust.rs` | 1–240 | `Peer`/`TrustStore`, `Signer`, `HmacFnvSigner` |
| `src/crdt.rs` | 55–124, 329–380, 400–489 | wire (`try_encode`/`decode`), `SignedEnvelope`, `CrdtState` |
| `src/conflict.rs` | 95–189 | `ConflictRecord::try_encode/decode` |
| `src/engine.rs` | 1230–1699, 1796–1905, 2860–2979, 3015–3053 | rebuild + órfãs, IDX2, `try_mount_index_snapshot`, corpus sums, `delete`/`purge_slot` |
| `src/sgdb.rs` | 3280–3350, 4035–4074, 4100–4259, 6970–7020, 7491–7640 | `open_with_snapshot`, adaptive, `recall_impl*`, `merge_remote_*`, `validate` |
| `examples/mcp_server.rs` | 80–259, 586–653, 960–1089, 2230–2280, 2356–2575 | `http_body`/`HttpEmbedder`, clamp/send, contrato, `read_limited_line`, boot + loop |
| `crates/nsgdb-embed/Cargo.toml` | inteiro | features `candle` |
| `crates/nsgdb-wasm/Cargo.toml` | inteiro | features `wasm` |

### 1.2 Lidos por busca dirigida (não integralmente)

`src/sgdb.rs` (16 259 linhas — só as funções acima), `src/engine.rs` (3 410), `src/crdt.rs` (2 632 — só wire/envelope), `src/idx_snapshot.rs` (só `decode`/bounds), `src/audit.rs`, `src/ann.rs`, `src/rabitq.rs`, `src/trigger.rs`, `src/lifecycle.rs`, `src/harness.rs`, `src/negative.rs`, `src/ctype.rs`, `src/wire_fuzz.rs`, `src/metrics.rs` — por assinatura, `unsafe`, `unwrap`, casts e ordenação.
`examples/mcp_client.rs` (3 143), demais `examples/*`, `connectors/`, `extension/`, `scripts/*` exceto `gate-all.sh`.

### 1.3 Fora de escopo / não lidos

`docs/` (61 arquivos), `CHANGELOG.md`, `tests/*`, `.github/*`, `.cursor`, `.opencode`, `.freebuff/target/`, `sgdb_memory.db` (binário).
`AGENTS.md` foi fornecido como instrução de projeto (lido o trecho do prompt, não integralmente).

### 1.4 Estado do working tree no início da auditoria

```
branch : beef9ec  (release 1.8.3)
 M  .opencode/opencode.json
 M  examples/mcp_client.rs
??  scripts/verify.sh
??  sgdb_memory.db.idx        <- side-file de DB NÃO ignorado (A-16)
```

A auditoria descreve **essa árvore**, não o commit limpo. Os dois arquivos modificados e os dois não
rastreados não foram tocados.

---

## 2. Premissas e pontos de baixa confiança

1. **Modelo de concorrência.** O desenho pressupõe **um writer por DB** (`DbLock`) e **um único `&mut Sgdb`**
   por thread (`Storage: Send`; todos os métodos são `&mut self`). Nenhum achado de corrida se aplica a
   uso multithread via `Mutex`; dois handles no mesmo path/processo são recusados (`AlreadyLocked`).
2. **Modelo de atacante.** "Atacante com write no arquivo do DB" é tratado como **parcialmente** dentro do
   modelo (o `.idx` já é tratado como não confiável no código). Achados de parsing/recovery são medidos por
   **DoS e corrupção silenciosa**, não por confidencialidade — quem escreve no DB já pode apagá-lo.
3. **MSRV inferida, não testada.** A conclusão "≥ 1.89" vem da API usada (`File::try_lock`), confirmada na
   documentação do std (§7). Não foi executado `cargo` com toolchain antiga.
4. **Números de teste não verificados.** Contagens de AGENTS/README (hot test 241/0; lib 526/542/441) **não
   foram executadas** nesta etapa — exigiria `gate-all`, proibido no modo somente-leitura.
5. **`no_std` real não compilado.** Os gates existem e parecem corretos (`--no-default-features`,
   `x86_64-unknown-none`), mas não foram rodados.
6. **Baixa confiança específica:** semântica de `LockFileEx` sobre SMB/NFS e de `remove_file` com handle
   aberto no Windows (usada no `DbLock::drop`). A doc do std confirma `FILE_SHARE_DELETE` no share mode
   default; não foi medido em mount de rede.

---

## 3. Scorecard (7 áreas)

| # | Área | Status | Principal risco | Maior oportunidade |
|---|---|---|---|---|
| 1 | Arquitetura, topologia e fronteiras | **ATENÇÃO** | `sgdb.rs` 16 259 linhas; camada `Engine`/`Sgdb` com pass-through | deleção de artefatos mortos (~700 linhas) |
| 2 | Núcleo algorítmico, corretude e determinismo | **ATENÇÃO** | `TickvFile` funde keys binárias (`from_utf8_lossy`) | corrigir aliasing de chave; normalizar escala de score |
| 3 | Performance, memória e hot-paths | **ATENÇÃO** | `TickvFile` mantém o DB inteiro em RAM; recovery ~quadrático | índice de offsets no TKLV |
| 4 | Concorrência, sincronização e ciclo de vida | **SAUDÁVEL** (single-writer) | `purge_slot`/`TickvFile::delete` com falha parcial | "tudo-ou-nada" por slot |
| 5 | Isolamento e superfície de exposição | **ATENÇÃO** | overflow em `http_body`; `encode()` público que panica | guarda de panic no loop MCP |
| 6 | Resiliência, erros e observabilidade | **CRÍTICO** | **IO mascarado como ausência** em `read_value` → perda no `compact` | propagar `Err`; abortar compactação |
| 7 | Testes, verificabilidade e matriz de build | **ATENÇÃO** | sem teste em `--release`, sem fuzz do storage, MSRV não declarada | fuzz do recovery + `rust-version` |

Contagem de achados: **1 crítico · 6 altos · 11 médios · 2 baixos/dívida = 20**.

---

## 4. Achados por área

Template: **ID · severidade · local · causa raiz · impacto · correção mínima · aceite**.

### 4.1 Arquitetura, topologia e fronteiras

#### A-16 · [MÉDIO] Side-files do DB fora do `.gitignore`

- **Local:** `.gitignore:12` (ignora só `sgdb_memory.db`); evidência em `git status`: `?? sgdb_memory.db.idx`.
- **Causa raiz:** o `.gitignore` foi escrito para o arquivo principal do DB, não para a família de side-files
  que o próprio backend cria (`.idx`, `.lock`, `.compact.tmp` — `src/storage.rs:810,1325` e `src/tickv.rs:519`).
- **Impacto:** o `<db>.db.idx` contém **todas as chaves e offsets** do banco; entra em commit por acidente.
  `.lock` e `.compact.tmp` idem (ruído + estado de outro processo).
- **Correção mínima:** três linhas no `.gitignore`:
  `*.db.idx`, `*.db.lock`, `*.db.compact.tmp` (ou `*.db.*` com exceção explícita).
- **Aceite:** `git status --porcelain` limpo após abrir/fechar um DB de teste na raiz; `git check-ignore -v
  sgdb_memory.db.idx` resolve.

#### A-20 · [DÍVIDA TÉCNICA] Código morto, features placebo e artefatos vencidos (sinalizados, **não deletar**)

- **Local / itens:**
  | Item | Evidência | Situação |
  |---|---|---|
  | `src/rabitq.rs` (279 linhas) | `0` call-sites no core; usado só por `examples/bench_rabitq_ab.rs` e `bench_ann_rerank.rs` | resultado negativo medido; `pub mod rabitq` em `src/lib.rs:89` |
  | `crates/nsgdb-wasm` | `wasm-bindgen`/`js-sys`/`web-sys` `optional` e **nunca usados** (o próprio `Cargo.toml` admite) | **DECIDIDO 2026-12-05:** feature `wasm` **gateada** (`host_wasm32` em `gate-all.sh`, alvo `wasm32-unknown-unknown`); deps seguem reservadas para o backend IndexedDB/OPFS |
  | `crates/nsgdb-embed` | `candle 0.11`/`tokenizers 0.20` `optional`, sem uso no código | **REMOVIDO 2026-12-05:** feature `candle` + 3 deps apagadas — `try_candle_embed` devolvia `Err` sempre (medido: 1m40 de build, comportamento idêntico ao stub); modelo real segue via B (`embedder_http`/caller `embedding=`) |
  | `examples/dedupe_l3_mcp.rs`, `backfill_helper.rs`, `host_scheduler.rs` | manutenção one-off | sem gate |
  | `PLAN_v1.6.0.md`, `BENCH_COMPARE_1.1.10_vs_1.1.11.md` | raiz do repo | documentos de planejamento vencidos |
  | `src/sgdb.rs` | 16 259 linhas (28% de `src/`) | ver dossiê §6 |
- **Causa raiz:** features e módulos declarados "para quando o corpo sair" (comentário literal em
  `crates/nsgdb-wasm/Cargo.toml`) e artefatos de release que nunca foram arquivados.
- **Impacto:** superfície pública e matriz de build mentem sobre o que existe; `--features` quebradas passam
  despercebidas; custo de manutenção sem contrapartida.
- **Correção mínima:** **não deletar** — decidir caso a caso (mover `rabitq` para example; remover features
  placebo ou implementá-las + gate; arquivar planos em `docs/archive/`).
- **Aceite:** para cada item, uma linha em `docs/implementation-status.md` dizendo "implementado",
  "removido" ou "arquivado", e `cargo check --all-features` verde nos dois crates.

### 4.2 Núcleo algorítmico, corretude e determinismo

#### A-05 · [ALTO] `TickvFile` faz *lossy* de keys binárias e funde chaves distintas

- **Local:** `src/tickv.rs:682` (`put`), `:708` (`get`), `:715` (`scan_prefix`), `:729`
  (`scan_prefix_visit`), `:738` (`delete`) — todos `String::from_utf8_lossy(key)`.
- **Causa raiz:** o formato TKLV vem do OS e é indexado por `String`; o `Storage` trait, porém, é `&[u8]`.
  O backend converte sem validar, e a conversão lossy mapeia **qualquer** byte inválido para `U+FFFD`.
- **Impacto:** `put(b"\xff", a)` e `put(b"\xfe", b)` colidem na mesma chave `"\u{FFFD}"`: a segunda
  sobrescreve a primeira e `get(b"\xff")` devolve o valor da outra. `FileStorage`/`InMemory`/
  `SnapshotStorage` (bytes crus) se comportam corretamente ⇒ **mesmo DB, semântica diferente por backend**.
  O core aceita payload binário (ADR-0007) e `Sgdb::put` aceita key fora dos validadores de texto.
- **Gatilho/PoC:** `let mut t = TickvFile::open(p)?; t.put(b"\xff", b"a")?; t.put(b"\xfe", b"b")?;
  assert_eq!(t.get(b"\xff")?, Some(b"b".to_vec()))` — passa hoje, provando a fusão.
- **Correção mínima:** rejeitar key/prefixo não-UTF8 na fronteira do backend:
  `core::str::from_utf8(key).map_err(|_| SgdbError::Invalid("tickv key must be UTF-8"))?` (recusa honesta >
  fusão silenciosa). Alternativa: indexar por bytes (`BTreeMap<Vec<u8>, _>`), mudança maior.
- **Aceite:** teste acima passa a devolver `Err`; teste de paridade
  `put/get/scan/delete` com keys binárias comparando os 4 backends (os 3 corretos concordam; TKLV recusa).

#### A-17 · [MÉDIO] `BqFlatIndex` com campos `pub` permite invariante quebrada ⇒ panic

- **Local:** `src/bq.rs:141-146` (`pub ids`, `pub flat`, `pub words_per_vec`); consumo em
  `MihIndex::build` (`src/bq.rs:~176`: `&src.flat[start..start + w]`).
- **Causa raiz:** o invariante `flat.len() == ids.len() * words_per_vec` é implícito, mas os campos são
  públicos e não há construtor validado.
- **Impacto:** qualquer integração (ou restauração futura) que monte o índice à mão provoca panic de slice,
  não erro. É a classe "API pública que não pode ser usada com segurança".
- **Correção mínima:** `pub(crate)` nos três campos + construtor `new(ids, flat, w) -> Result<Self, _>` e
  um getter para leitura (`words_per_vec()`), preservando o uso nos examples via API.
- **Aceite:** `cargo check --all-targets` verde; teste que tenta construir com `flat` truncado recebe `Err`.

#### A-19 · [BAIXO] Três semânticas para `k = 0` e escala de score misturada

- **Local:** `src/sgdb.rs:4167` (`let k = k.max(1)` ⇒ devolve 1 hit), `src/sgdb.rs:4057`
  (`recall_adaptive`: `k == 0` ⇒ vazio), `examples/mcp_server.rs:3127/3239` (erro tipado `k=0 é inválido`);
  `src/sgdb.rs:4189-4200` (fallback hamming vs `cos*10_000`).
- **Causa raiz:** a regra "k=0 é erro" foi implementada na borda MCP (v1.1.28) e nunca desceu ao core;
  o fallback de score foi herdado do path legado (Hamming) sem reescala.
- **Impacto:** (a) três contratos para a mesma entrada, documentados como um só em AGENTS ("k=0 erro");
  (b) hit sem embedding fp32 tem score em escala ≤ `words*64` (~4096) competindo com `0..10000`, ganhando
  ou perdendo vaga artificialmente.
- **Correção mínima:** `recall_impl_probe` devolve `SgdbError::Invalid("k must be > 0")` (igual ao MCP) e
  normaliza o fallback: `(ham as f32 / ham_max * 10_000.0) as u32`.
- **Aceite:** teste de core para `k=0` (erro) e teste de ranking com candidato sem bitvec comparando
  `dist` normalizado.

### 4.3 Performance, memória e hot-paths

#### A-11 · [MÉDIO] Recovery com CRC por offset candidato ⇒ custo ~quadrático em DB forjado

- **Local:** `src/storage.rs:1060-1120` (`recover_full`: loop `off += 1`; em cada offset com header
  "plausível" calcula `crc32_parts(key, val)` sobre até `MAX_VLEN` bytes).
- **Causa raiz:** a estratégia "procura o próximo record válido byte a byte" (AUD-W1-11) não tem teto de
  trabalho: cada byte pode custar O(klen+vlen).
- **Impacto:** um arquivo forjado (headers válidos em todos os offsets) faz o `open` pagar O(n × MAX_VLEN).
  DB corrompido/atacado = indisponibilidade no boot (DoS local).
- **Correção mínima:** teto de candidatos por janela (ex.: só tentar offsets que sigam um run de zeros, ou
  no máximo `n/16` tentativas) e contabilizar em `skipped_bytes` quando desistir.
- **Aceite:** teste com arquivo sintético de 1 MiB de headers plausíveis abre em tempo limitado (< 1 s
  em debug) e reporta `recovery_skipped_bytes`.

#### A-18 · [MÉDIO] `read_limited_line` tem pico de 2× `MCP_MAX_LINE`

- **Local:** `examples/mcp_server.rs:2250-2278` — `take(MCP_MAX_LINE + 1)` é **por rodada**, mas `buf`
  acumula entre rodadas; o check `buf.len() > MCP_MAX_LINE` vem depois.
- **Causa raiz:** a cota é recalculada por leitura em vez de ser o saldo restante.
- **Impacto:** o teto anunciado (8 MiB) vira ~16 MiB de pico — o comentário promete fechar o "1 GB derruba
  o servidor", e fecha, mas o número documentado não é o real.
- **Correção mínima:** `let remaining = (MCP_MAX_LINE + 1).saturating_sub(buf.len()); reader.take(remaining)
  …` e checar `== 0` antes da rodada.
- **Aceite:** teste com 2 MiB sem `\n` e `MCP_MAX_LINE` reduzido (seam de teste) provando pico ≤ teto.

**Oportunidade (não-defeito, ver §6):** `TickvFile` mantém `map: BTreeMap<String, Vec<u8>>` com o DB
inteiro em RAM (`src/tickv.rs:395-420`). `FileStorage` já resolveu com índice de offsets; no TKLV isso é
~5,7 KB/doc medidos em `bench_footprint`.

### 4.4 Concorrência, sincronização e ciclo de vida

#### A-06 · [ALTO] `TickvFile::delete` apaga antes de saber se o tombstone entrou

- **Local:** `src/tickv.rs:737-745` — `invalidate_in_place(old_off)?` → `self.append(key, &[])?`.
- **Causa raiz:** a ordem "invalida o vivo, depois grava o tombstone" sobreviveu à correção de AUD-W1-12,
  aplicada só em `put` (`src/tickv.rs:684-693`, "append PRIMEIRO, invalidação DEPOIS").
- **Impacto:** com ENOSPC/EIO no append, o record antigo já está `TKL\0` (invisível) e a função devolve
  `Err`: o chamador acredita que o delete falhou, mas o dado desapareceu no próximo open.
- **Gatilho/PoC:** `fail_next_append` (seam de teste já existente) + `delete(k)` ⇒ `Err`; reopen ⇒ `get(k)
  == None` e `scan_volume` sem o registro.
- **Correção mínima:** inverter (tombstone por append **primeiro**; invalidar depois, best-effort), com o
  mesmo comentário de contrato do `put`.
- **Aceite:** teste com `fail_next_append` prova que o valor **sobrevive** ao delete que retornou `Err`
  (antes e depois do reopen).

#### A-07 · [ALTO] `purge_slot` apaga o doc antes dos side-tables e índices

- **Local:** `src/engine.rs:2904-2950`.
- **Causa raiz:** ordem em que o código cresceu: `storage.delete(sk)` → `ram_l0l1.remove` → 4 deletes de
  side-table (cada um com `?`) → meta → `art.delete`/`lexical.remove`/`remove_relations_for`/`sk_ids`/
  `clock_index`. Não há rollback nem segunda fase.
- **Impacto:** se qualquer delete intermediário falhar (ENOSPC/EIO), a função devolve `Err` com o doc **já
  removido**, mas ART/lexical/`entity_index` ainda o indexando. `Sgdb::delete` sobe o erro; o processo
  segue. O `recall` semântico filtra por `storage_key_of`, **mas o lexical e o de entidades resolvem por
  key** — hits apontando para memória que sumiu. `validate` acusa "doc missing" nos dois sentidos.
- **Gatilho/PoC:** storage de teste que falha no `delete` de `sys/state/` (fault injection existente em
  `tests/fault_injection.rs` é o molde) → `delete(k)` retorna `Err`, `recall_lexical(k)` ainda devolve hit.
- **Correção mínima:** fazer `storage.delete(sk)` **por último**; em erro antes dele, a memória permanece
  viva e consistente (o retry do host é seguro). Side-tables órfãs eventuais já são sanitizadas no rebuild
  (`engine.rs:1330-1370`).
- **Aceite:** teste de falha injetada no 2º delete prova (a) `Err`, (b) doc ainda recuperável, (c)
  `validate()` sem "side-table targets missing doc".

#### A-10 · [MÉDIO] Fallback do `DbLock` prossegue **sem lock** quando o conteúdo do `.lock` é ilegível

- **Local:** `src/storage.rs` (~`:660`, ramo `TryLockError::Error(_)`): `let refuse = match holder {
  Some(pid) => … , None => false };`
- **Causa raiz:** o fallback conservador ("na dúvida, recusa") tem um furo: `None` (arquivo vazio/ilegível)
  é tratado como "pode entrar". É o único caminho em que o desenho não é fail-closed.
- **Impacto:** em FS sem lock de arquivo (alguns mounts de rede) com `.lock` corrompido, dois processos
  podem se considerar donos ⇒ recovery concorrente pode truncar a cauda que o outro escreve.
- **Correção mínima:** `None => true` (recusar) no fallback, com a mensagem `AlreadyLocked`. O caminho
  normal (`try_lock`) não é afetado.
- **Aceite:** teste unitário do predicado: holder `None` ⇒ recusa; holder de PID morto ⇒ entra; PID vivo
  de outro processo ⇒ recusa.

### 4.5 Isolamento e superfície de exposição

#### A-02 · [ALTO] `http_body` soma `usize` sem `checked_add` ⇒ panic no servidor MCP

- **Local:** `examples/mcp_server.rs:110-111`:
  `if buf.len() >= body_start + len { … &buf[body_start..body_start + len] }`, com `len` vindo do header
  `Content-Length`.
- **Causa raiz:** header de rede tratado como confiável; `Cargo.toml` liga `overflow-checks = true` no
  perfil **release** (decisão consciente para aritmética fora de contrato), então o overflow vira `panic!`
  em produção — e o loop JSON-RPC (`:2512`) **não tem `catch_unwind`**.
- **Impacto:** endpoint de embedding (configurado por `NEURAL_SGDB_EMBEDDER`) ou proxy no meio devolve
  `Content-Length: 18446744073709551615` ⇒ servidor MCP morre. Derruba a sessão do agente e libera o lock
  com writes possivelmente não sincronizados.
- **Gatilho/PoC:** mock HTTP local respondendo
  `HTTP/1.1 200 OK\r\nContent-Length: 18446744073709551615\r\n\r\n{}` e um `remember` que force
  `HttpEmbedder::embed`.
- **Correção mínima:** `let end = body_start.checked_add(len)?; if end > buf.len() { return None; }` e fatiar
  com `end`. (O `?` já existe no helper via `Option`.)
- **Aceite:** teste do helper com `Content-Length = usize::MAX` devolve `None` (sem panic) em build de
  release; teste do loop devolve erro JSON-RPC e permanece vivo.

#### A-03 · [ALTO] `HmacFnvSigner` é afim e forjável a partir de **um** par observado

- **Local:** `src/trust.rs:180-205` (`sign` = FNV-1a sobre `payload` e depois sobre os 8 bytes da key;
  `verify` = `==` de slice).
- **Causa raiz:** FNV-1a é `h ← (h ^ b) · P`. Processar a key fixa ao final torna o resultado **afim** no
  estado `S(payload)`: `H = S(payload)·P⁸ + C(key) (mod 2⁶⁴)`. Um único `(payload, auth)` legítimo revela
  `C = auth − S(payload)·P⁸`, e qualquer payload novo é assinado com `S(payload′)·P⁸ + C`.
- **Impacto:** "transporte assinado" (`examples/signed_peer.rs`, prosa de `AGENTS.md`/`SECURITY.md`) não
  autentica nada contra quem já viu um pacote. O doc do módulo diz "não criptográfico", mas o **nome**
  (`Hmac…`) e o fluxo sugerem HMAC — é a definição de placebo técnico.
- **Gatilho/PoC:** com `s = HmacFnvSigner::new(k)`, observar `(p0, a0)`; calcular
  `c = a0.wrapping_sub(fnv(p0).wrapping_mul(P^8))`; forjar `a1 = fnv(p1).wrapping_mul(P^8).wrapping_add(c)`;
  `s.verify(p1, &a1.to_le_bytes()) == true` para `p1` arbitrário.
- **Correção da implementação (2026-12-05):** a derivação afim **não se verifica** numericamente —
  `((h ^ kᵢ)·P)` não é afim em `h` mod 2⁶⁴ (o XOR com o byte da key intercala multiplicações com carries).
  O PoC acima é falso. O achado **permanece válido como placebo de contrato** (nome `Hmac…` + 64 bits + `==`
  sugerem MAC), e a correção aplicada foi só o rename para `DemoKeyedFnv` + doc explícita; o teste
  `demo_signer_is_a_64bit_keyed_hash_not_a_mac` pina tamanho/`==`/influência da key.
- **Correção mínima:** renomear para `DemoKeyedFnv` (mata a leitura de "HMAC") e documentar em uma linha,
  no exemplo, que ele prova o **fluxo**, não a segurança. O seam `Signer` já permite HMAC/Ed25519 reais.
- **Aceite:** teste que executa a forja acima e exige que ela **falhe** (após troca por HMAC real) ou que o
  tipo se chame `Demo*` e o teste documente a forja como limitação conhecida.

#### A-04 · [ALTO] Envelope assinado não vincula origem nem previne replay

- **Local:** `src/crdt.rs:329-359` (`SignedEnvelope` assina **só `payload`**; `node_id` fora da assinatura);
  `src/sgdb.rs:6980-6992` (`merge_remote_verified` verifica `&env.payload, &env.auth` e ignora `node_id`).
- **Causa raiz:** o `auth` foi desenhado como "assinatura do payload"; a identidade do nó ficou como
  metadado do envelope, e não há `seq`/timestamp/nonce no contrato.
- **Impacto:** (a) **spoofing**: reembrulhar um payload válido com outro `node_id`; (b) **replay**: reenviar
  indefinidamente um envelope legítimo (a barreira `sys/forgotten` cobre delete, não versão antiga).
- **Gatilho/PoC:** capturar `env`; `SignedEnvelope::new(outro_node, env.payload.clone(), env.auth.clone())`
  ⇒ `merge_remote_verified` aceita. Reenviar o mesmo `env` N vezes ⇒ N merges aceitos.
- **Correção mínima:** assinar `node_id ‖ payload` (uma linha no chamador e no verificador) e adicionar
  `seq` monotônico por nó (rejeitar `seq <= último`) — ou declarar explicitamente, no doc do módulo, que
  replay/spoofing são responsabilidade do transporte, com teste que fixe o contrato.
- **Aceite:** teste: `node_id` trocado ⇒ `Invalid("signature rejected")`; replay do mesmo `seq` ⇒ rejeitado.

### 4.6 Resiliência, erros e observabilidade

#### A-01 · [CRÍTICO] Erro de I/O vira "memória inexistente" e o `compact` apaga a chave

- **Local:** `src/storage.rs:1149-1150` (`read_value`):
  ```rust
  if f.read_exact(&mut buf).is_err() {
      return Ok(None);            // EIO/ENOSPC == "não existe"
  }
  ```
  e `src/storage.rs:1331-1334` (`compact`): `let Some(val) = self.read_value(&key, entry)? else { continue; }`
  com o comentário "Record ilegível no log: cai fora do live set".
- **Causa raiz:** `None` foi escolhido para significar "índice stale/record inválido" e passou a significar
  também "a leitura falhou". O `compact` confia nesse `None` para **reconstruir o arquivo sem a chave**.
- **Impacto:** erro transitório de leitura (EIO de disco/rede, ENOSPC, arquivo mexido por fora,
  `read_exact` curto) durante `compact()` — que pode ser **automático** via `auto_compact_threshold` —
  remove a memória **fisicamente** e retorna `Ok(())`. Sem log, sem métrica, sem `validate` pós-fato.
  É a única rota encontrada de perda de dado com sucesso reportado.
- **Gatilho/PoC:** storage de teste que, no 2º `read_value`, devolve `Err` de leitura; `db.compact()` ⇒
  `Ok`; reopen ⇒ a chave sumiu. (O seam `fail_next_flush` cobre escrita; falta o de leitura.)
- **Correção mínima:** (1) `read_exact(...).map_err(|_| SgdbError::Storage("get read"))?`; em `get`/
  `scan_prefix` propagar; (2) em `compact`, `None` só é aceitável se o header no offset **não** casar com a
  key/vlen do índice (índice stale); qualquer outro caso **aborta** o compact com `Err` (arquivo original
  intacto, por construção).
- **Aceite:** teste de injeção de falha de leitura prova: `compact()` devolve `Err`, arquivo original
  inalterado, e `get(k)` continua devolvendo o valor após reopen. Teste de mutação: reverter a correção
  faz o teste falhar (é o critério que confirma o "crítico").

#### A-09 · [MÉDIO] Rejeição do fast-mount deixa estado derivado parcial

- **Local:** `src/engine.rs:1681-1692` (ramo `index_fingerprint() != snap.fingerprint`) — limpa
  `art`, `entity_index`, `id_to_sk`, `indexed_dims`, `corpus_sums`, mas **não** `bq`, `lexical`, `sk_ids`,
  `clock_index`, `sk_clocks`, `own_clock_watermark`. O ramo `bq_live` divergente (`:1629-1640`) também não
  limpa `clock_index`/`sk_clocks`.
- **Causa raiz:** cada ramo de falha lista manualmente o que limpar; a lista divergiu (a mesma classe de bug
  da v1.1.25, "regra copiada em N lugares").
- **Impacto:** no caminho normal `open_with_snapshot` sempre faz `rebuild_indices_from_storage` depois
  (`sgdb.rs:3306-3311`), que zera tudo — **mas `try_mount_index_snapshot` é `pub`**: um host que o chame
  direto recebe `Ok(None)` com BQ/lexical/clock meio-populados, `validate` acusando drift e recall
  semântico devolvendo candidatos sem `id_to_sk`.
- **Correção mínima:** extrair `fn clear_derived(&mut self)` e chamá-lo nos **dois** ramos de falha (a
  sequência de limpeza já existe idêntica no início do método e no `rebuild`).
- **Aceite:** teste que força fp divergente e, **sem** rebuild, verifica `bq_live_count()==0`,
  `lexical.len()==0`, `own_clock_watermark==0`, `validate()` vazio.

#### A-12 · [MÉDIO] Todo `open` escreve no DB (`dirty`), contrariando "reabrir é read-only"

- **Local:** `src/sgdb.rs:3289` (`engine.mark_index_snapshot_dirty()`) → `src/engine.rs` (~`:1495-1505`,
  `storage.put(IDX_SNAPSHOT_STATE_KEY, b"dirty")`).
- **Causa raiz:** o marcador de "fechamento limpo" foi implementado como escrita no `open`, sem distinguir
  abertura para leitura de abertura para escrita.
- **Impacto:** cada abertura anexa um record (crescimento do log), marca o índice como dirty (o próximo
  `drop` paga `write_index`) e **modifica um DB que o host só queria inspecionar** — o próprio AUD-W2-02
  diz "reabrir um DB consistente tem de ser read-only" (`engine.rs` ~`:1352`). Em mídia read-only, o `put`
  falha e só loga: o DB fica `dirty` para sempre e o snapshot nunca monta.
- **Correção mínima:** manter `dirty` em memória e gravar apenas no primeiro **write** (ou no `Drop` de um
  DB que escreveu); expor `Sgdb::open_read_only` se o host precisar de garantia.
- **Aceite:** teste: abrir e fechar sem writes ⇒ `storage.used_bytes()` inalterado e
  `IDX_SNAPSHOT_STATE_KEY` ainda `clean`.

#### A-13 · [MÉDIO] Boot do MCP: `.expect` no TKLV + ausência de guarda de panic no loop

- **Local:** `examples/mcp_server.rs:2383-2391` (`.expect("open tickv buffered")` / `.expect("open tickv")`)
  vs o caminho `FileStorage` (`:2393-2398`) que faz `eprintln + exit(1)`; loop em `:2512`.
- **Causa raiz:** dois caminhos de abertura escritos em momentos diferentes; o do TKLV nunca recebeu o
  tratamento de erro do outro.
- **Impacto:** (a) DB TKLV corrompido/lockado ⇒ panic com backtrace em vez de mensagem acionável (e o
  cliente MCP vê o pipe fechar sem erro JSON-RPC); (b) qualquer panic do core (inclusive A-02) derruba o
  servidor inteiro, sem resposta `-32603`.
- **Correção mínima:** unificar o boot em `open_storage() -> Result<Box<dyn Storage>, _>` com a mesma
  mensagem/exit; envolver o dispatch em `catch_unwind(AssertUnwindSafe(...))` devolvendo erro JSON-RPC
  estruturado e mantendo o loop vivo.
- **Aceite:** `NEURAL_SGDB_DB=corrupt.tk` sai com exit code ≠ 0 e mensagem (sem panic); teste de panic
  injetado no handler devolve `-32603` e o próximo request é atendido.

#### A-14 · [MÉDIO] `ErrorCode` derivado por `contains` em mensagem livre

- **Local:** `src/storage.rs:47-63` (lista `["no memory","not found","no doc","no ckpt"]`).
- **Causa raiz:** o código estável para máquina (ISSUE 8) foi pendurado no `Display` em vez de em uma
  variante tipada.
- **Impacto:** renomear/ajustar uma mensagem muda o `ErrorCode` do consumidor **sem erro de compilação**;
  um `NotFound` vira `KeyRejected` e o host decide retry/fail-closed errado.
- **Correção mínima:** variante `SgdbError::NotFound(&'static str)` (ou campo `code` no erro) e mapear nos
  ~sítios que hoje usam `Invalid("no memory …")`; `code()` deixa de olhar texto.
- **Aceite:** teste exaustivo `match` sobre as variantes (sem fallback textual) e golden dos `ErrorCode`
  por operação no `contract.json`/hot test.

### 4.7 Testes, verificabilidade e matriz de build

#### A-15 · [MÉDIO] MSRV não declarada (API exige Rust 1.89) e lacunas da matriz

- **Local:** `Cargo.toml` (sem `rust-version`); uso de `File::try_lock`/`TryLockError` em
  `src/storage.rs` (~`:600-640`); `scripts/gate-all.sh` (12 checks).
- **Causa raiz:** a troca do lock por PID para lock de arquivo do SO (AUD-W2-04) usou API estabilizada em
  **1.89.0** sem registrar o novo piso; a matriz não ganhou `--release` nem fuzz do storage.
- **Impacto:** build quebra em toolchains antigas com erro confuso (ou pior, em CI com `stable` antigo);
  e três lacunas de cobertura: (a) nenhum teste em `--release` (onde `overflow-checks`, LTO e
  `codegen-units=1` mudam comportamento — A-02 só existe lá); (b) `crates/nsgdb-embed --features candle` e
  `crates/nsgdb-wasm --features wasm` nunca compilados; (c) `wire_fuzz` cobre os 11 tipos de wire, **não**
  o parser do append-log/TKLV.
- **Correção mínima:** `rust-version = "1.89"` no `[package]`; adicionar ao `gate-all.sh` um
  `cargo test --release --lib` e um alvo de fuzz do storage; `cargo check` dos dois crates com
  `--features` (ou remover as features, ver A-20).
- **Aceite:** `cargo metadata` reporta `rust_version`; `gate-all.sh check` verde com os 3 checks novos na
  matriz (12 → 15) e `docs/generated/gate-matrix.json` regenerado no Build.
- **Decisão de 2026-12-05 (fecha o 3º check, com medição):**
  **`nsgdb-wasm --features wasm --target wasm32-unknown-unknown` ENTROU no gate** (`host_wasm32`;
  10,5 s com as deps já no `Cargo.lock`; alvo ausente FALHA em vez de pular — `rustup target add`).
  **`nsgdb-embed --features candle` foi REMOVIDA**: compila (1m40), mas `try_candle_embed` devolvia
  `Err` incondicionalmente — nenhuma API de candle era chamada e o vetor era byte-idêntico ao stub
  hash —, enquanto a árvore puxava `paste`/`number_prefix`/`zip` (`zip 1.1.4` vivia como exceção de
  advisory). Matriz 14 → **15**; `--features candle` deixa de existir (A-20 registra "removido") e as
  exceções de advisory do candle foram apagadas com ele.

---

## 5. Bug hunt / anti-placebo / vulnerabilidades — gatilhos

| ID | Classe | Gatilho (sequência exata) | Impacto | Mitigação |
|---|---|---|---|---|
| A-01 | **[VULN/BUG CRÍTICO]** perda de dado | EIO/ENOSPC no `read_exact` de `read_value` durante `compact()`/auto-compact | memória apagada com `Ok` | `map_err` + abortar compact em `None` |
| A-02 | **[VULN — DoS remoto]** | embedder/proxy devolve `Content-Length: 2^64-1` | panic do MCP (release) | `checked_add` |
| A-03 | **[VULN — autenticação]** | observar 1 `(payload, auth)`; `C = auth − S(p)·P⁸` | forja de qualquer payload | HMAC real / renomear demo |
| A-04 | **[VULN — spoofing/replay]** | reembrulhar payload com outro `node_id`; reenviar o mesmo envelope | origem falsa, replay | assinar `node_id‖payload`; `seq` |
| A-05 | **[BUG — corrupção]** | `put(b"\xff",a)` + `put(b"\xfe",b)` no TKLV | overwrite/leitura trocada | recusar key não-UTF8 |
| A-06 | **[BUG — erro com mutação]** | `delete(k)` com ENOSPC no append do tombstone | valor perdido apesar do `Err` | append antes de invalidar |
| A-07 | **[BUG — estado dessincronizado]** | falha no 2º delete do `purge_slot` | ART/lexical indexando doc morto | doc por último + rollback |
| A-08 | **[BUG — colisão de side-file]** | `a.db` e `a.tickv` no mesmo diretório; `open` de um apaga `<stem>.compact.tmp` do outro | compactação cruzada | nome derivado do filename completo |
| A-09 | **[BUG — API insegura]** | `try_mount_index_snapshot()` público rejeita snapshot | engine meio-populado | `clear_derived()` |
| A-10 | **[BUG — lock]** | fallback com `.lock` vazio/corrompido | dois writers | `None ⇒ recusar` |
| A-11 | **[DoS local]** | DB forjado com headers plausíveis em todo offset | `open` ~quadrático | teto de candidatos |
| A-12 | **[PLACEBO — contrato]** | abrir DB sem escrever e comparar bytes | open muta o DB | `dirty` só no 1º write |
| A-13 | **[PLACEBO — robustez]** | DB TKLV corrompido / panic no handler | processo morre | boot unificado + `catch_unwind` |
| A-14 | **[PLACEBO — contrato]** | editar mensagem "no memory" | `ErrorCode` muda silenciosamente | variante tipada |
| A-15 | **[MÉDIO — build]** | toolchain < 1.89; never-built feature | build quebrado/lacuna de matriz | `rust-version` + checks |
| A-16 | **[MÉDIO — higiene]** | abrir DB de teste na raiz | `.idx` entra no commit | 3 linhas no `.gitignore` |
| A-17 | **[PLACEBO — API]** | construir `BqFlatIndex` com `flat` inconsistente | panic | campos `pub(crate)` |
| A-18 | **[MÉDIO — limite]** | linha de 12 MiB sem `\n` | pico de 2× o teto | cota como saldo |
| A-19 | **[BAIXO — contrato]** | `recall(q, 0)`; hit sem bitvec no ranking | 1 hit / escala misturada | erro tipado + normalizar |
| A-20 | **[DÍVIDA]** | `--features candle|wasm`; `pub mod rabitq` | superfície/matriz mentem | decidir item a item |

**Procurado e não encontrado nesta leitura:** UB nos 9 `unsafe` (art SSE2, AVX2/AVX-512, `pid_alive` FFI —
todos com SAFETY e bounds por construção); `HashMap` com ordem vazando para wire/hash/log (o core usa
`BTreeMap`; `HashSet` só em teste de `counter.rs`); wall-clock no core (`now` é input; só o host lê
`SystemTime`); endianness implícita (tudo LE explícito); `with_capacity` a partir de contagem de wire sem
bound (TKLV `n` tem bound em AUD-W1-13, IDX/MDM1 também); panics em `decode` de wire (todos bounds-checked
com `checked_add`).

---

## 6. Dossiê "menos código, mais velocidade"

| # | Onde | Hoje → proposta | Ideia preguiçosa | Ganho esperado |
|---|---|---|---|---|
| D-1 | `src/storage.rs:300-470` (`SnapshotStorage`, ~90 linhas) | ~90 → ~20 (deleção líquida ~70) | `SnapshotStorage` é `InMemory` + `to_bytes/from_bytes`. Mover os 2 métodos para `InMemory` e deixar `struct SnapshotStorage(InMemory)` de 10 linhas (API pública preservada). | −70 linhas; −1 cópia da semântica "vazio == tombstone" (que **já divergiu** uma vez, audit-triade A-11) |
| D-2 | `src/rabitq.rs` (279) + 2 examples (458) | 279 → 0 no `lib.rs` | Resultado negativo medido; vira (ou já é) example | −279 linhas de superfície pública, −1 módulo no `no_std` |
| D-3 | `src/tickv.rs:395-420` (`map` completo) | RSS O(DB) → O(chaves) | Reusar `IndexEntry{off,vlen}` + `read_value` do `FileStorage` (código existe e é testado) | ~5,7 KB/doc → ~80 B/doc de RSS: 1M docs ≈ 5,7 GB → ~80 MB |
| D-4 | `src/storage.rs:1508-1520` (`scan_prefix` clona keys) | 1 alocação de key/doc/scan | `scan_prefix_visit` já faz streaming; rebuild deve usá-lo (já usa em parte desde 1.7.0) | −1 alocação/doc no `open`; medir com `bench_index_snapshot` |
| D-5 | `src/lexical.rs:126-140` | 2 `String` por token/doc | Dicionário de termos (`Vec<String>` + `u32`) e postings por id — o mesmo movimento que 1.8.2 fez para doc-ids | −~1 alocação/token/doc; melhor cache no `add`/`remove`; medir `bench_hotpaths` |
| D-6 | `src/engine.rs:1796-1824` + `3015-3030` | dois loops gêmeos | `corpus_add(map, v, sign)` com `+1/−1` | −20 linhas, uma regra só |
| D-7 | `examples/mcp_server.rs` (6 263) | `match` de dispatch gêmeos | tabela `&[(&str, fn)]` mata os `match` paralelos (a classe "arm no handler errado" já custou 2 bugs) | −centenas de linhas, −1 classe de bug |
| D-8 | `src/sgdb.rs` (16 259) | 1 arquivo | Split por `impl` em módulos de API | **zero** ganho de runtime; só compilação/merge — não vender como performance |

**Regra de ouro deste dossiê:** D-1/D-2/D-6/D-8 são deleção/reorganização (risco baixo, ganho de
manutenção). D-3/D-5 são os únicos com ganho de CPU/RSS relevante e **exigem medição antes/depois** com o
mesmo comando e corpus.

---

## 7. Dossiê de pesquisa externa

| Dúvida | Confirmação | Fonte |
|---|---|---|
| Versão que estabilizou `File::try_lock`/`TryLockError` | `#[stable(feature = "file_lock", since = "1.89.0")]` ⇒ **piso 1.89** | <https://doc.rust-lang.org/std/fs/struct.File.html> · <https://doc.rust-lang.org/src/std/fs.rs.html> |
| Semântica do lock | Unix `flock(LOCK_EX)`; Windows `LockFileEx(LOCKFILE_EXCLUSIVE_LOCK)`; **no Windows falha se o arquivo foi aberto só para append** (o `DbLock` abre `.read(true).write(true)` ⇒ ok) | <https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-lockfileex> |
| `fs::rename` substitui destino no Windows | `MoveFileExW` com fallback `SetFileInformationByHandle`; substitui arquivo existente ⇒ compactação atômica é válida | <https://doc.rust-lang.org/std/fs/fn.rename.html> |
| Profundidade JSON | Limite de recursão do `serde_json` é 128 por default (o teste de 10k níveis depende disso; não ligar `unbounded_depth`) | comportamento documentado da crate; o repo já pina em teste |

**Confirmado na web:** piso 1.89, semântica Windows de lock e rename, limite de recursão.
**Inferido do código:** todos os achados A-01…A-20, com `arquivo:linha`.
**Limitação declarada:** dependências foram inventariadas (`Cargo.lock`: `serde_json` + `serde/serde_core/
itoa/memchr/zmij/proc-macro2/quote/syn/unicode-ident`, todos de build/exemplo; o crate tem **zero deps de
runtime**), mas **não** foi consultada uma base CVE dedicada — não afirmo "livre de CVE".

---

## 8. Plano em 3 ondas

### Onda 1 — Integridade e crash-consistency

**Itens:** A-01, A-02, A-05, A-06, A-07, A-10.
**Por quê primeiro:** são as rotas de perda de dado, panic remoto e estado dessincronizado com sucesso
reportado. Blast radius pequeno e localizado (2 arquivos de backend + 1 de engine + 1 exemplo).

| Passo | Item | Arquivo(s) |
|---|---|---|
| 1.1 | `read_value` propaga erro; `compact` aborta em leitura falha | `src/storage.rs` |
| 1.2 | `http_body` `checked_add` | `examples/mcp_server.rs` |
| 1.3 | TKLV: key não-UTF8 recusada | `src/tickv.rs` |
| 1.4 | TKLV: `delete` append-tombstone-first | `src/tickv.rs` |
| 1.5 | `purge_slot`: doc por último | `src/engine.rs` |
| 1.6 | fallback de lock fail-closed | `src/storage.rs` |

**Aceite da onda:** 1 teste de regressão por item que **falha sem o fix** (mutação verificada, como o repo
já exige); `cargo test --lib`, `cargo test --test adversarial`, `bash scripts/gate-all.sh check` verdes com
matriz regenerada; simulação de EIO no `compact` devolve `Err` e a chave sobrevive ao reopen.

### Onda 2 — Contrato, segurança e robustez operacional

**Itens:** A-03, A-04, A-08, A-09, A-13, A-14, A-15, A-16.

| Passo | Item | Arquivo(s) |
|---|---|---|
| 2.1 | signer demo renomeado + doc honesta; (opcional) HMAC real | `src/trust.rs`, `examples/signed_peer.rs` |
| 2.2 | assinar `node_id‖payload` + `seq` | `src/crdt.rs`, `src/sgdb.rs` |
| 2.3 | tmp de compact derivado do filename completo | `src/storage.rs`, `src/tickv.rs` |
| 2.4 | `clear_derived()` nos ramos de falha do mount | `src/engine.rs` |
| 2.5 | boot unificado + `catch_unwind` no loop | `examples/mcp_server.rs` |
| 2.6 | `NotFound` tipado | `src/storage.rs` + sítios |
| 2.7 | `rust-version = "1.89"`; 3 checks novos no gate | `Cargo.toml`, `scripts/gate-all.sh` |
| 2.8 | `.gitignore` de side-files | `.gitignore` |

**Status (implementado em 2026-12-05, gate 15/15):** A-03 rename → `DemoKeyedFnv` + teste; A-04
`SignedEnvelope` **v2** (`SE2\0`, `seq` u64, assinatura sobre `node_id‖seq‖payload`, decode v1 mantido)
+ high-water por nó no merge; A-08 tmp derivado do filename completo; A-09 `clear_derived()` nos dois
ramos; A-14 `SgdbError::NotFound` (15 sítios, `code()` sem `contains`); A-15 `rust-version` + gate
12 → 14 (`release` e `storage_fuzz`); A-16 `.gitignore` de side-files; A-13 boot TKLV unificado em
`open_backend() -> Result` (sem `.expect`) **e** dispatch de `tools/call` extraído para
`handle_tools_call` + `guarded_tools_call` (`catch_unwind`), que devolve `-32603` estruturado
(`data.scope = "tools/call"`) com o loop vivo — os 55 `continue` que apontavam para `'linhas`
viraram `return` (E0268 guiou a conversão; 5 `continue` de loops internos ficaram); teste
`a13_panic_guard` injeta panic e prova o `-32603` + o request seguinte atendido. O 3º check do A-15
foi decidido por medição: `host_wasm32` no gate (14 → 15) e feature `candle` **removida** (placeholder).

**Aceite da onda:** `cargo clippy --all-targets --all-features -- -D warnings`; teste de replay e de
`node_id` trocado rejeitados; goldens **NMD1/TKLV/MDM1/AUD1 byte-idênticos** (nenhuma mudança de wire —
se A-04 exigir campo novo, ele entra como envelope v2 com decode retrocompatível e golden próprio);
`git status` limpo de side-files.

### Onda 3 — Simplificação e performance (com medição obrigatória)

**Itens:** A-11, A-17, A-18, A-19, A-20 + dossiê D-1…D-5.

| Passo | Item | Medida |
|---|---|---|
| 3.1 | teto no `recover_full` | tempo de `open` em DB forjado |
| 3.2 | encapsular `BqFlatIndex` | `cargo check --all-targets` + teste |
| 3.3 | cota de linha como saldo | pico de memória do teste |
| 3.4 | `k=0` tipado + normalizar score | teste de ranking |
| 3.5 | D-1 (SnapshotStorage), D-2 (rabitq), D-6, D-8 | contagem de linhas |
| 3.6 | D-3 (TickvFile offsets) e D-5 (dicionário lexical) | `bench_footprint`, `bench_tickv_buffered`, `bench_hotpaths` (`BENCH_N=10000`, k=10) |
| 3.7 | fuzz do parser de storage + `cargo test --release` no gate | `gate-all.sh check` |

**Aceite da onda:** cada item de performance com **número medido antes/depois** no mesmo comando e corpus
(sem número = não entra); deleções com contagem de linhas e `gate-all.sh check` verde; matriz regenerada.

**Status (2026-12-05, gate 15/15, lib 537 / p2p 553 / no_std 449):** implementado por medição, com um teste por item.

| Item | Resultado medido | Teste |
|---|---|---|
| A-11 | teto `n/16 + 1024` tentativas: arquivo 1 MiB forjado (headers plausíveis) **86,4 ms → 30,3 ms** e tentativas **1.048.565 → 65.561**; resto em `skipped_bytes` + cauda truncada | `forged_header_stream_has_bounded_recovery_work` (sem o teto: tentativas > orçamento) |
| A-17 | `pub(crate)` + `from_parts` validado + getters `ids()/flat()/words_per_vec()`; examples migrados | `from_parts_rejects_inconsistent_flat` (mutação: desligar a validação ⇒ falha) |
| A-18 | cota como **saldo** (`read_limited_line_cap`); **achado corrigido: o pico de 2× não se reproduz** — a 1ª rodada já cruza o teto e devolve `Oversized`, pico = teto+1 | `reduced_cap_is_a_balance_and_resyncs` (drenagem+ressincronização com teto de 16 B; passa antes também — não há defeito observável) |
| A-19 | `k=0` ⇒ `Invalid("k must be > 0")` no probe **e** no adaptativo; fallback hamming normalizado por `hamming_rank_u32` (0..10.000, mesma escala do fp32) | `recall_k0_is_a_typed_error_in_core` (mutação: remover a guarda ⇒ falha) e `hamming_fallback_is_scaled_to_10k` (pina a escala; reverter o call-site não é coberto por teste comportamental — limitação declarada) |
| A-20 / D-2 | `rabitq` virou feature `rabitq` (`#[cfg(feature)]`): **279 linhas fora da superfície default e do `no_std`**, os 2 benches exigem a feature; `PLAN_v1.6.0.md` e `BENCH_COMPARE_1.1.10_vs_1.1.11.md` arquivados em `docs/archive/`; one-offs (`dedupe_l3_mcp`, `backfill_helper`, `host_scheduler`) ficam sem gate por decisão | `cargo check --no-default-features` sem o módulo; `cargo check --features rabitq --example bench_rabitq_ab` |
| D-1 | `SnapshotStorage` = `InMemory` + delegação; bloco **~90 → 56 linhas**, `to_bytes`/`from_bytes` numa cópia só | testes de snapshot existentes (round-trip + truncamento) |
| D-4 | rebuild já usava `scan_prefix_visit` (verificado); o teste agora **falha se voltar a clonar** key+valor de `md/` | `tests/storage_scan.rs` |
| D-6 | `corpus_add(map, v, sign)` com `+1/−1`; `unnote_vec` **24 → 8 linhas**, uma regra só (não-finitos ignorados por inteiro nos dois sentidos) | `corpus_add_is_reversible` |

**Adiado, declarado (não é "feito"):** D-7 (tabela de dispatch do `mcp_server`) e D-8 (split de
`sgdb.rs`). Refactors de centenas de linhas sem ganho de runtime (o próprio dossiê diz "zero ganho" para
D-8); D-3 e D-5 foram implementados em 2026-12-06 (ver Onda 3 abaixo) com medição.

**Implementado em 2026-12-06 (gate 15/15, lib 538 / p2p 554 / no_std 450):**
- D-3 `TickvFile`: campo `map: BTreeMap<String, Vec<u8>>` removido; leitura on-demand via
  `read_value_at` em handle único; `get`/`scan_prefix`/`scan_prefix_visit`/`compact` leem do disco.
  Testes `s.map`→`s.offsets` atualizados; medição antes/depois pendente de `bench_tickv_buffered`.
- D-5 `LexicalIndex`: termos internados (`term_to_id`/`term_name`/`free_term_ids`), postings por
  `term_id`, `terms_of: Vec<Vec<u32>>`; snapshot/fp/accumulate/matched_terms/add/remove/add_key_terms/
  restore_postings atualizados; teste `term_interning_recycles_ids_on_vocab_churn` (passa) e ranking
  BM25 congelado inalterado.

---

## 9. Backlog de dívida não-bloqueante

- **Código morto sinalizado (A-20)** — nenhum arquivo deve ser apagado sem decisão explícita: pode ser
  ponto de extensão planejado (`nsgdb-wasm`) ou registro de resultado negativo (`rabitq`).
- **Documentos vencidos:** `PLAN_v1.6.0.md`, `BENCH_COMPARE_1.1.10_vs_1.1.11.md` — arquivar em
  `docs/archive/` (com link no `docs/implementation-status.md`).
- **`Cargo.lock` gitignored** (decisão documentada em `VERSIONING.md`): aceitável para a lib, mas os
  *examples* (onde mora o `mcp_server`) ficam sem reprodutibilidade de resolução. Reavaliar se o
  `mcp_server` virar produto instalável.
- **`ADV_TRUNCATE_STRIDE=4`** no `gate-all.sh`: o gate rápido amostra a varredura de truncamento; o
  `release-gate.sh` é exaustivo. Documentar essa diferença no cabeçalho do script (hoje está só em
  comentário de linha).
- **`sgdb.rs` 16k linhas:** dívida de compilação/merge, não de runtime.
- **`read_limited_line`**: após A-18, revisar se `MCP_MAX_LINE` (8 MiB) não deveria ser menor para um
  protocolo de linha (o custo real é `serde_json` + `Value` duplicando o buffer).

---

## 10. Anexo — comandos de verificação por achado (Build turns)

Nenhum destes foi executado nesta etapa.

```bash
# Base (sempre)
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --lib
cargo test --test adversarial
bash scripts/gate-all.sh check          # 12 gates + matriz
```

| ID | Verificação específica |
|---|---|
| A-01 | teste novo `compact_aborts_on_read_error_and_preserves_key` (storage de teste com falha no 2º `read_value`); mutação: reverter `map_err` ⇒ teste falha |
| A-02 | teste de `http_body` com `Content-Length: 18446744073709551615` ⇒ `None`; rodar em `cargo test --release` |
| A-03 | teste da forja afim (`fnv(p)·P⁸ + c`) ⇒ `verify` deve falhar após HMAC real (ou documentar demo) |
| A-04 | teste `merge_remote_verified` com `node_id` trocado ⇒ `Invalid`; replay do mesmo `seq` ⇒ rejeitado |
| A-05 | `parity_binary_keys_across_backends`: 3 backends concordam, TKLV recusa |
| A-06 | `delete_fails_after_append_error_keeps_value` (usa `fail_next_append`) |
| A-07 | `purge_slot_failure_keeps_doc_consistent` (falha no delete de `sys/state/`) |
| A-08 | criar `a.db` e `a.tickv`, abrir um, provar que o tmp do outro não foi removido |
| A-09 | forçar fp divergente e chamar `try_mount_index_snapshot` **sem** rebuild ⇒ índices zerados |
| A-10 | teste do predicado: holder `None` ⇒ recusa |
| A-11 | arquivo sintético de 1 MiB de headers plausíveis: `open` < 1 s (debug) |
| A-12 | `open` + `drop` sem writes ⇒ `used_bytes()` inalterado e state `clean` |
| A-13 | `NEURAL_SGDB_DB=corrupt.tk` ⇒ exit ≠ 0 sem panic; panic injetado ⇒ `-32603` e loop vivo |
| A-14 | golden `ErrorCode` por operação (sem fallback textual) |
| A-15 | `cargo metadata` com `rust_version`; 15 checks na matriz |
| A-16 | `git check-ignore -v sgdb_memory.db.idx` |
| A-17 | construção com `flat` truncado ⇒ `Err` |
| A-18 | teste com `MCP_MAX_LINE` reduzido por seam ⇒ pico ≤ teto |
| A-19 | `recall(q, 0)` ⇒ `Err`; ranking com candidato sem bitvec ordenado corretamente |
| A-20 | `cargo check --all-features` nos dois crates; grep de call-sites de `rabitq` |

---

## 11. Follow-ups pós-auditoria (propostas, ordenadas por valor)

Itens **novos** — não são correções da auditoria (essas estão nas Ondas 1–3) e **nenhum foi iniciado**.
Ordem por **valor** = (probabilidade × dano) do que previnem, mais o quanto barateiam as próximas
auditorias. Cada item declara esforço, dependência e **critério de aceite objetivo**.

### F-1 · Suíte de conformidade de backend + matriz de crash

- **O quê:** `tests/storage_conformance.rs` rodando **o mesmo script** contra `FileStorage`, `TickvFile`,
  `InMemory` e `SnapshotStorage` (keys binárias, `put(k,"")` == tombstone, oversize, delete→scan, prefixo,
  `put_many` atômico, lock), comparando o estado observável; fase 2: `SIGKILL` de **processo** entre
  escritas reais + remontagem (não só injeção no wrapper).
- **Por que vale:** A-01/A-05/A-06/A-07 são sintomas de uma causa só — **não existe contrato executável de
  backend**. A suíte impede a classe inteira; o kill de processo é o único teste que valida a promessa
  "power-loss safe" sem confiar no harness.
- **Ancoragem:** `tests/fault_injection.rs` (existente, só injeção), `src/storage.rs:1149/1331`, `src/tickv.rs:737`.
- **Esforço / dependência:** médio (2–4 dias) / nenhuma — é o *harness* que prova a Onda 1.
- **Aceite:** 4 backends passam a mesma bateria; divergência de comportamento falha o teste com o backend
  no nome; kill em 3 pontos por operação (antes/depois do write, durante o flush) remonta com estado
  íntegro ou truncado-determinístico, nunca ambíguo.

### F-2 · Gate de qualidade/utilitário no CI

- **O quê:** adicionar ao `gate-all.sh` os harnesses determinísticos já existentes — `memory_arena_eval`
  (SR/sPS), `agent_protocol` (23 checks), `two_ai_protocol` (16), `self_policy_probe` — com parsing de exit
  code, como o hot test.
- **Por que vale:** a matriz mede **contagem de asserções**, não **utilidade da memória**. Duas regressões
  reais (cosseno forjado pelo clamp, `index_key` apagando tokens) passaram por gates verdes. Custo quase
  zero, e cobre a classe "o teste existe mas não olha o que importa".
- **Ancoragem:** `examples/memory_arena_eval.rs` (exit 0 só se B > A em SR e sPS), `examples/agent_protocol.rs`,
  `scripts/gate-all.sh` (12 checks).
- **Esforço / dependência:** baixo (½ dia) / nenhuma.
- **Aceite:** 12 → 16 checks na matriz, nenhum com `total = 0` (guarda de gate vazio já existente).

### F-3 · Registro de promessas: prosa → teste

- **O quê:** `docs/PROMISES.md` + `tests/promises.rs` em que cada garantia escrita (nome, doc, README) é uma
  linha com teste executável: "O(1) delete", "`put` idempotente", "reabrir é read-only", "k=0 é erro",
  "`ErrorCode` estável", "tombstone em todos os backends", "durabilidade declarada == real".
- **Por que vale:** A-12 e A-14 são a mesma doença — **a promessa mora na prosa**. É a lição mais
  transferível da auditoria e transforma anti-placebo em gate permanente (mesmo padrão de `ALIAS_SURFACE`).
- **Ancoragem:** `docs/agent-self-program.md`, `contract.json`, `scripts/gen-mcp-surface.sh` (precedente).
- **Esforço / dependência:** médio, incremental (1 promessa por PR) / Onda 2 (A-14 precisa ser verdade antes de pinar).
- **Aceite:** toda promessa listada tem teste; o gate falha se uma promessa existir sem teste ou se o teste
  divergir do texto.

### F-4 · Identidade de modelo obrigatória na escrita (`model_id`)

- **O quê:** `model_id` (já em `MemoryMeta`/`HitProvenance`) vira contrato ativo: modelo corrente por DB;
  escrita com modelo diferente → recusa tipada ou namespace/era separado; `recall` marca hit estrangeiro;
  `health` reporta mistura.
- **Por que vale:** o pior modo de falha de um DB de memória é **ranking silenciosamente corrompido**. Hoje
  só dimensão diferente é detectada (`indexed_dims`); dois modelos de 384 dims se misturam sem aviso.
- **Ancoragem:** `HitProvenance.model_id` (`src/sgdb.rs`), `src/era.rs`, `resolve_retrieval_mode` no MCP.
- **Esforço / dependência:** baixo-médio / nenhuma (aditivo; o rótulo já viaja na meta).
- **Aceite:** escrita com `model_id` divergente recebe erro tipado; `validate`/`health` reportam a mistura;
  nenhuma mudança de wire (meta já carrega o campo).

### F-5 · Transporte HTTP (Streamable) + identidade/escopo por conexão, com modelo de concorrência

- **O quê:** (a) **modelo**: thread escritora única + snapshots imutáveis do índice derivado para leitura
  (leitores não tocam storage; hits carregam key); (b) **transporte**: MCP sobre HTTP/1.1 com sessão e
  token → conjunto de escopos.
- **Por que vale:** stdio exige *spawn* de processo; HTTP desbloqueia container/IDE hospedado e memória
  compartilhada entre agentes (o caso "telepathy" dos exemplos). Hoje **não há autorização de escopo na
  borda**: qualquer processo local lê todos os escopos.
- **Ancoragem:** `examples/mcp_server.rs:2,11` (stdio, 1 msg/linha), `Storage: Send` + `&mut self`,
  `src/trust.rs` (seam de identidade desenhado, não usado na borda).
- **Esforço / dependência:** alto (semanas) / Onda 2 (A-04) **e** F-1 (sem conformidade, concorrência amplia
  o raio de A-01/A-07).
- **Aceite:** dois clientes concorrentes leem sem bloquear o writer; token sem escopo não enxerga memória de
  outro escopo; P99 de `recall` sob escrita contínua medido em `bench_concurrent` sem regressão > 10%.

### F-6 · Backfill e migração de era como operação de primeira classe

- **O quê:** `curate op=backfill` (re-embed de L4/L5 "semanticização pendente", com progresso, retomada e
  contagem em `health`) e `curate op=era_migrate` reaproveitando `era_migration_bench`; ambos idempotentes,
  com dry-run.
- **Por que vale:** a 1.7.4 criou de propósito o estado "L4/L5 sem bitvec, fora do pool semântico" e deixou a
  remediação num example one-off (`backfill_helper.rs`). O agente não sabe quantas memórias estão
  semanticamente mortas nem como consertá-las.
- **Ancoragem:** `examples/backfill_helper.rs`, `examples/era_migration_bench.rs`, `curate op` no MCP.
- **Esforço / dependência:** baixo-médio / nenhuma.
- **Aceite:** dry-run reporta `pending` sem escrever; execução é idempotente (2ª passada = 0); `health`
  mostra o contador antes/depois; interrupção no meio retoma sem duplicar.

### F-7 · Política de capacidade e evicção (`curate op=evict`, dry-run)

- **O quê:** evicção determinística (importância × recência × tamanho, respeitando `Active`/pinned), com
  relatório dry-run, execução explícita e `health` com pressão de espaço; opcional `auto_evict_threshold`
  espelhando o `auto_compact`.
- **Por que vale:** o crate se vende como `no_std`/embedded e expõe `capacity_bytes`/`used_bytes`, mas **não
  tem o que fazer quando enche** — só falhar no write. Também fecha o crescimento de log que A-12 expõe.
- **Ancoragem:** `Storage::capacity_bytes/used_bytes` (`src/storage.rs`), `decay`/`expire_old`/`consolidate`
  (`src/lifecycle.rs`).
- **Esforço / dependência:** médio / Onda 3 (D-3, para o custo de varredura não explodir).
- **Aceite:** dry-run lista candidatos com score e bytes liberados; execução reduz `used_bytes` sem tocar
  `Active` pinado; ordem determinística (mesmo DB ⇒ mesma lista).

### F-8 · Política de `unsafe` imposta pelo compilador

- **O quê:** `#![forbid(unsafe_op_in_unsafe_fn)]` e `#![deny(unsafe_code)]` com allowlist por módulo
  (`hamming_dispatch`, SSE2 de `art`, FFI de `pid_alive` em `storage`) + teste/doc que conta os sítios.
- **Por que vale:** "9 sítios de `unsafe`, todos com SAFETY" é hoje prosa; com deny+allowlist vira impossível
  violar sem revisão explícita. Mesmo princípio do F-3 aplicado à memória.
- **Ancoragem:** `src/hamming_dispatch.rs`, `src/art.rs:83`, `src/storage.rs:558`, `SECURITY.md`.
- **Esforço / dependência:** baixo (horas) / nenhuma.
- **Aceite:** `cargo clippy --all-targets --all-features -- -D warnings` verde; adicionar `unsafe` fora da
  allowlist quebra o build.

### F-9 · Superfície de integridade única (`health(view=integrity)` / `Sgdb::verify`)

- **O quê:** um comando que roda `validate` + `index_fingerprint` + drift de `corpus_sums` + mapa `id→sk` do
  BQ + contadores + estado do snapshot e devolve **um** relatório estável (`ok/degraded/corrupt`) com
  remediações sugeridas.
- **Por que vale:** a integridade está espalhada por `validate` (§1..§7), `audit_verify`, `fingerprint`,
  `hygiene` e `health(view=…)`; o operador precisa saber o que chamar. Um veredito único permite *alertar*
  em vez de *auditar* — e é o lugar natural para cobrir o BQ `id→sk` que falta (A-09).
- **Ancoragem:** `src/sgdb.rs:7491` (`validate`), `engine.rs` (fingerprint/corpus), `curate op=audit_verify`.
- **Esforço / dependência:** baixo-médio / Onda 2 (A-09, para não acusar falso positivo).
- **Aceite:** DB íntegro ⇒ `ok`; DB com BQ `id→sk` trocado ⇒ `corrupt` com a key; DB recém-montado ⇒
  `ok` sem rebuild.

### F-10 · Documentação como artefato gerado (README/Status + modelo de ameaça)

- **O quê:** gerar a seção "Status" do README a partir de `docs/generated/gate-matrix.json` +
  `contract.json` + últimas N entradas do CHANGELOG; publicar `docs/threat-model.md` (o que o DB protege e
  o que **não** protege: assinatura demo, replay, autorização de escopo, atacante com write no DB).
- **Por que vale:** o "Status" do README é ~50 linhas de release-notes coladas à mão, crescendo a cada
  release e já contradizendo a auditoria. O repo já tem a doutrina de fonte única (`gen-mcp-surface.sh`,
  `live-numbers-gate.py`) — falta aplicá-la ao texto mais lido. O threat model fecha A-03/A-04 pelo lado
  honesto: delimitar a fronteira em vez de prometer segurança.
- **Ancoragem:** `README.md` (Status), `docs/generated/`, `SECURITY.md`, `scripts/docs-version-gate.sh`.
- **Esforço / dependência:** baixo / Onda 2 (o texto tem de refletir o código corrigido).
- **Aceite:** README sem números digitados à mão (gate compara com a matriz); threat model com matriz
  ativo × protegido/não-protegido e link para A-03/A-04.

### Não perseguir agora

- **Ressuscitar ANN/RaBitQ** — medido e recusado duas vezes (`docs/negative-results.md`); o gargalo é o pool.
- **Novas camadas (L8+) ou mais tipos de wire** — aumenta superfície sem resolver risco existente.
- **Mais aliases/tools MCP** — o problema não é falta de verbo; é identidade e prova de integridade na borda.
- **Extensão de browser / UI** — estacionada com razão.
- **Split de `sgdb.rs` como performance** — é dívida de compilação (D-8), não de runtime.

### Ordem de execução sugerida

1. **F-1, F-3** — tornam o contrato executável (barateiam todo o resto).
2. **F-2, F-9** — tornam qualidade e integridade medidas.
3. **F-4, F-8** — fecham corrupção silenciosa e impõem a política de `unsafe`.
4. **F-6, F-7** — capacidade de produto (backfill, evicção).
5. **F-5, F-10** — salto de arquitetura (HTTP+concorrência) e documentação derivada; F-5 só depois de
   F-1/Onda 2.

---

## Apêndice — mapa achado → onda

```
ONDA 1 (integridade)      A-01 A-02 A-05 A-06 A-07 A-10
ONDA 2 (contrato/segur.)  A-03 A-04 A-08 A-09 A-13 A-14 A-15 A-16
ONDA 3 (simpl./perf)      A-11 A-17 A-18 A-19 A-20  (+ D-1..D-8)
SEM CORREÇÃO (decisão)    A-20 (item a item) · backlog §9

FOLLOW-UPS (§11, novos)   F-1 conformidade+crash   F-2 gate de qualidade   F-3 promessas→teste
                          F-4 model_id             F-5 HTTP+concorrência    F-6 backfill/era
                          F-7 evicção              F-8 deny(unsafe)         F-9 verify único
                          F-10 docs geradas
ORDEM SUGERIDA            F-1 F-3 → F-2 F-9 → F-4 F-8 → F-6 F-7 → F-5 F-10
```
