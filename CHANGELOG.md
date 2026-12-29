# Changelog — neural-sgdb

All notable changes to this project. Format based on
[Keep a Changelog](https://keepachangelog.com/), versions follow
[SemVer](https://semver.org/).

## [Unreleased]

Nada em arvore.

## [1.8.6] - 2026-12-29 (pós-1.8.5 + embedder HTTP real (PR #2) e gate do CI)

### Adicionado

- **Embedder HTTP do MCP configurável e mais duro**: `NEURAL_SGDB_EMBEDDER=http`
  + `NEURAL_SGDB_EMBEDDER_URL=http://host:port` (`POST /embed` →
  `{"embedding":[...]}`) agora declara o `model_id` da era via
  `NEURAL_SGDB_EMBEDDER_MODEL_ID` (opcional); `HttpEmbedder` usa
  connect/read/write timeout, teto de 1 MiB, checagem de status != 200 e erros
  distintos (sem Content-Length, truncado, timeout, não-UTF8/não-JSON).
  `scripts/ollama_embed_server.py` (bridge stdlib `/embed` → Ollama
  `/api/embed`, normaliza L2) + `scripts/install-embedding.ps1` reescrito
  configuram o modelo real (`qwen3-embedding:0.6b`, 1024-dim) no launcher e nas
  configs `.opencode`/`.cursor`; docs corrigem as alegações de embedder
  in-process. O seed da doutrina também declara o mesmo `model_id`
  (`ensure_doctrine_with_model_id`), então um DB novo termina `health(view=era)`
  `ok` em vez de `mixed_models`/`unknown`. Testes do servidor 37/37.
  `no_std` volta a compilar a sonda de tie margin (`println!` só com `std`) e
  a matriz/contagens vivas são regeradas (lib 541 / p2p 557 / no_std 453).
- **`NEURAL_SGDB_TIE_MARGIN`** no servidor MCP: o host calibra a margem de
  empate do state-first (`Sgdb::set_tie_margin`) sem recompilar; valor ausente
  ou não numérico mantém o default de 50 (≈0,005 de cosseno). Nenhuma mudança
  de wire e nenhum ranking default alterado (`parse_tie_margin` com teste).
- **Plano pós-1.8.5 revisado** em `docs/plan-post-1.8.5.md`: premissas
  corrigidas, brancos, dados faltantes e ordem de ataque (6+7 → 2 → 8 → 3 →
  9a/9b → 5 → 4 → 1).
- **`mcp_server --doctor` / `--status`**: diagnóstico local do DB e do broker
  sem abrir o DB (não disputa o lock): lê `NEURAL_SGDB_DB`/`<db>.broker`,
  imprime binário, pid/porta/versão/contrato do broker (nunca o token) e o
  resultado do handshake TCP+`AUTH`. Exit 0 = broker ativo ou não publicado;
  1 = `.broker` inválido/stale.
- **Broker local mais duro**: teto de 32 peers simultâneos
  (`MAX_BROKER_PEERS`, vaga reservada antes do handshake e devolvida no Drop),
  `.broker` com permissão 0600 no Unix, e o proxy recusa quando o
  `mcp_contract` do dono diverge do binário local (fail-closed, mensagem
  acionável apontando `--doctor`). Testes do servidor 30/30.
- **`NEURAL_SGDB_TIE_MARGIN` no harness `longmemeval`**: o exemplo lê o env
  (mesma semântica do MCP), imprime a margem e a grava no JSON. Medido no
  LongMemEval-S: default 50 mantido (demo 500: default 0.848 vs 0 0.842;
  MiniLM 60 estratificado: default e 0 empatam em 0.950; 200 fica em 0.933).
  Ver `BENCHMARKS.md`.
- **Escopo opt-in por cwd no servidor MCP**: `NEURAL_SGDB_SCOPE_FROM_CWD=1`
  deriva `project/<slug>` do nome da pasta do cwd quando
  `NEURAL_SGDB_DEFAULT_SCOPE` está ausente/vazio; tool com `scope` explícito
  continua vencendo e no broker o dono decide. `project_scope_from_path` /
  `resolve_default_scope` com testes.
- **Herança de atenção no `supersede` (overlay com prazo, sem apagar)**: se
  `old` tem atenção aberta, ela migra para `new` (mesma classe, `set_tick`,
  `due_at`, motivo; `ack_tick=0`) e o registro de `old` fecha (`ack_tick` >
  0); se `new` já tem foco aberto, o dele prevalece; `old` ackada não herda;
  `old` continua `Superseded`, sem `set_ttl` físico e sem tocar `expire_ttl`.
  Testes `supersede_inherits_open_attention_without_ttl` e
  `supersede_keeps_existing_new_attention_and_ignores_acked_old`.
- **Manutenção automática opt-in no dono do DB**:
  `NEURAL_SGDB_MAINTENANCE_MS=N` (mínimo efetivo 1000 ms; 0/ausente/inválido
  desliga) roda `expire_old` (marca `Invalidated`, nunca apaga) no loop do
  processo dono — nunca por peer; `decay`/`expire_ttl`/`gc`/`compact` ficam
  explícitos (host scheduler/`curate`) porque `decay_importance(now)` compara
  `created_tick` lógico com `half_life_ms` e TTL/GC apagam. `host_scheduler`
  segue disponível.
- **Broker: `peers` no `.broker`/`--doctor` e reconexão no proxy**: o dono
  publica a contagem de peers ativos no `<db>.broker` (escrita atômica) e o
  `--doctor` mostra `peers N`; se o dono cair com a sessão aberta, o proxy
  tenta reconectar por ~30 s (60×500 ms) a um broker publicado para o mesmo
  DB, mantendo o stdin enfileirado; requisições em voo na queda se perdem.
  Sem dono vivo, exit 1 com mensagem acionável e `--doctor`. Teste
  `broker_publishes_peers_and_proxy_rejects_contract`.

### Corrigido

- **`bench_ann_rerank` voltou a medir**: desde a v1.7.4 L4 sem `bitvec` não
  entra no BQ e a fixture media 0% em silêncio; agora marca
  `bitvec = quantize_f32(v)` e imprime `diag 40%` (pool vs ranking com
  margem default vs margem 0). A pergunta dos 40% está resolvida: o pool
  cobre 100% do top-10 em ov=64 e a saturação era o ranking state-first
  (margem default 50), não o pool. Nenhum default mudou.
- **CI de volta ao verde**: `cargo fmt --all` em todo o repo (drift em
  `examples/mcp_server.rs`, `src/sgdb.rs`, `src/lexical.rs`, `src/tickv.rs`),
  contagens/matriz regeneradas (lib 541 / p2p 557 / no_std 453; hot 258/0) e
  o job `gate-total` passa a instalar `wasm32-unknown-unknown` (o
  `gate-all.sh` roda `host_wasm32`; sem o alvo o gate falhava no CI).

## [1.8.5] - 2026-12-18 (compartilhamento entre instancias MCP no mesmo DB)

### Adicionado (compartilhamento entre instancias no mesmo DB)

- **Broker local entre processos `mcp_server`**: com o lock exclusivo do
  storage (`<db>.lock`), a 2a instancia no mesmo `NEURAL_SGDB_DB` morria com
  `AlreadyLocked`. Agora quem segura o lock publica `<db>.broker` (TCP loopback
  `127.0.0.1` + token aleatorio) e as instancias seguintes viram proxy do mesmo
  writer: mesmo DB/memoria, um so processo escreve. O dono fica vivo enquanto
  houver peers; ao sair o ultimo peer (com o stdin do dono fechado) encerra
  limpo. Se o endpoint nao responder, a instancia seguinte recusa com
  `AlreadyLocked` (fail-closed). Hot test +7 assercoes (258/0).
- **Teste de timing estavel**: `open_metrics_measure_a_real_rebuild` assumia
  open de DB vazio em 0 ms (falhava sob carga quando o relogio media 1 ms);
  agora compara a metrica antes/depois das escritas (escrita nao reindexa).

## [1.8.4] - 2026-12-18 (recheck de usabilidade do agente IDE)

### Corrigido (DX do agente IDE — recheck dos achados de usabilidade)

- **`decide`**: shape "natural" `{questions:[{q, options}]}` agora explica o
  contrato no erro por item (`ask ausente` + exemplo `{"ask":...,"query":...}` +
  atalho `{"question":"..."}`); `ask` desconhecida tambem cita o shape. Schema
  anuncia `scope`, `a_key`, `b_key`, `required_keys` e as descricoes por ask
  (antes so o handler os aceitava). Doutrina cita o shape minimo.
- **`recall` 0 hits**: o `structuredContent` passa a carregar `hint` e
  `scopes_with_memory` (`[{scope,count}]`, mesma forma em `recall`,
  `recall_entities` e `recall(path=)`), sem depender de ler a prosa.
- **`memory://`**: documentado o padrao exato `memory://{layer}/{key}` (key
  canonica sem `md/{layer}/`) em `docs/MCP.md`; `resources/read` de L4/L5
  devolve o texto do companion /L2/ em vez do vetor binario.
- **Hot test**: +6 assercoes (instructions UTF-8 limpo, shape do decide,
  hint/escopos no structuredContent, memory://L3 e L4).

## [1.8.3] - 2026-12-05 (resultados de lista no MCP moderno)

### Corrigido

- **Cliente MODERNO recusava os resultados de LISTA**: na revisão MCP
  2026-07-28 o resultado de `tools/list`/`resources/list` precisa de `ttlMs`
  (number) e `cacheScope` (public|private); sem eles o cliente derrubava a
  conexão com "Invalid result for tools/list". `modern_cache_fields` injeta
  os campos em pedido moderno (o legado não os conhece). Hot test cobre
  `resultType` + `ttlMs` + `cacheScope`.

### Matriz

- lib / p2p / no_std / adversarial / hot: ver `docs/generated/gate-matrix.json`.
## [1.8.2] - 2026-12-05 (interning do lexical + acumulador denso, ordem do live-numbers)

### Performance

- **Lexical: doc keys internadas em u32** (`key_to_id`/`keys` + free-list; o
  overwrite quente recicla ids) e **acumulador denso por id** no lugar do
  `BTreeMap` por entrada de posting. Medido (`bench_hotpaths`, k=10,
  n=10000): **9,57 -> 3,2-3,4 ms (~2,9x)**; ranking BM25 inalterado (goldens
  de ranking verdes).

### Corrigido

- **docs-version-gate**: borda do token e `v?X.Y.Z` seguido de nao-digito (o
  `\b` nao casava `v1.7.9` porque `v` e `1` sao word chars).
- **live-numbers no modo `gen`**: compara com a MEDICAO corrente (arquivo
  candidato), nao com a matriz anterior (que ainda esta no repo antes do gen).

### Matriz

- lib / p2p / no_std / adversarial / hot: ver `docs/generated/gate-matrix.json`.
## [1.8.1] - 2026-12-05 (dual-era MCP 2026-07-28, embedder HTTP, snapshot dirty-marker)

### MCP (dual-era, aditivo)

- **server/discover** (MCP 2026-07-28): o servidor anuncia `supportedVersions`
  [`2026-07-28`, `2025-11-25`] + capabilities + serverInfo. Pedidos MODERNOS
  (revisao em `_meta`, sem `initialize`) sao servidos stateless e o resultado
  carrega `resultType: "complete"`; o caminho legado (`initialize` 2025-11-25)
  segue intacto. Habilita conexao compartilhada (`pool`) no cliente.
- **Embedder HTTP zero-dep** (`NEURAL_SGDB_EMBEDDER=http` +
  `NEURAL_SGDB_EMBEDDER_URL=http://host:port`): `POST /embed` -> embedding.
  O modelo roda FORA do crate (ADR-0008); timeout de 10s, dim e finitude
  validadas.

### Corrigido

- **Seed da doutrina usava DemoEmbedder (256) sempre**: num DB novo isso
  definia a era do BQ e recusava todo embedding de modelo real (ex.: 384).
  Agora usa o embedder ATIVO (contrato P4); Demo so quando nao ha embedder.
- **Snapshot de indice sem prova de atualidade**: marcador
  `sys/idx/snapshot/state` - open grava `dirty`, encerramento LIMPO grava
  `clean` (apos o persist final), mount exige `clean`. Crash/writes nao
  persistidos => rebuild. Com isso `NEURAL_SGDB_INDEX_SNAPSHOT` default vira
  **auto** (fast-mount medido 1.7-2.3x no open).

### Matriz

- lib / p2p / no_std / adversarial / hot: ver `docs/generated/gate-matrix.json`.
## [1.8.0] — 2026-12-05 (30 itens aprovados: contratos MCP aditivos, gates novos, perf)

### MCP (contratos ADITIVOS)

- **`decide` aceita `question: "..."`** (atalho = `questions:[{ask:"evidence_sufficient", query}]`);
  o schema documenta que `ask` é INTENÇÃO (enum), não a pergunta.
- **`recall` sempre devolve `hits[]` no `structuredContent`** (antes só com
  `format=json`); `all_scopes` declara `note` lexical-only.
- **Hints de zero-hit**: `entities` sem scope avisa null-scoping; `path=` sem
  regra avisa "nenhuma trigger rule casa".
- **`health(view=era)`** devolve objeto NOMEADO no `structuredContent`
  (`verdict/indexed_dims/docs_per_dim/...`) além da prosa.
- **`mcp_server --version` / `-V`**: imprime versão+contrato e sai SEM abrir DB
  (descobre binário velho sem handshake).

### Corrigido

- **Falso positivo de era** (`put_inner`): a comparação era `words*64 != dim`,
  que acusa TODO embedding de dim < 64 (1 word cobre 1..=64). Agora compara por
  bucket (`ceil(dim/64)`), com teste. Era o ruído `era divergente` do bench.
- **`docs-version-gate`**: `previous` = maior versão do CHANGELOG estritamente
  menor que a atual (a regra da 2ª heading quebrava com duas seções da mesma
  versão, exatamente o caso do merge 1.7.8).
- **CI inválido**: `ci.yml:150` tinha `: ` em scalar não-quotado → workflow
  rejeitado, runs `failure` com ZERO jobs desde `b640d63`. Nome quotado +
  actions do job `no-std-32bit` pinadas por SHA.
- **`tests/adversarial.rs`**: dir temp por PID + limpeza `.lock`/`.idx`; a
  varredura de truncamento aceita `ADV_TRUNCATE_STRIDE` (gate usa 4, release
  gate exaustivo) e o dir por PID não é apagado (testes rodam em paralelo).

### Performance

- **Lexical sem clone por posting**: `accumulate` usa `&str` emprestado das
  postings; só os k hits finais viram `String`. Ranking BM25 inalterado
  (golden de ranking verde).
- **Fast-mount IDX2 medido** (nao promovido a default): 1.7-2.3x no open
  (`bench_index_snapshot`, fingerprint identico nos 3 caminhos; 89->51 ms @ 8k).
  O mount NAO valida atualidade do snapshot: apos crash/restart com writes
  posteriores ao persist, docs ficam fora do ART (hot test: `validate` acusou).
  Default segue `off` ate existir dirty-marker ou prova O(1) de atualidade.

### Ferramentas / gates

- `scripts/ci-yml-gate.sh` (YAML dos workflows) e `scripts/live-numbers-gate.py`
  (contagens vivas vs `gate-matrix.json`) entram no `gate-all.sh` (12 gates) e
  no `release-gate.sh`.
- `scripts/check-tokenizer-change.sh` (checklist da lição tokenize-consumers),
  `scripts/audit-divergence.sh` (auditorias divergentes fix-a-fix),
  `scripts/rebuild-mcp.sh` (mata o server, rebuilda e reinstala os binários,
  imprime `--version`).
- Guard do `Box<dyn Storage>` cobre TODO o trait (não só compact/put_many).

### Adequações

- `connectors/README.md`: stderr do server no PowerShell vira
  `NativeCommandError` com exit falso não-zero (use `$LASTEXITCODE`).
- Curadoria do DB vivo: `expire_old`, `consolidate`, `audit_checkpoint`
  (decay omitido de propósito: counter-tick ≠ wall-clock). `hygiene` reporta
  33 grupos de textos duplicados em `md/L3/mcp/...` (append-history de outros
  projetos) — NÃO apagados: decisão do host.
- Embedder real (`multilingual`) segue não plugado no exemplo MCP: exige linkar
  `crates/nsgdb-embed` (crate host). O servidor avisa honestamente quando o
  label não está plugado.

## [1.7.9] — 2026-12-04 (robustez adversarial + memória)

### Corrigido

- **`tests/adversarial.rs` `tmp_path`**: temp dir por PID
  (`neural_sgdb_adversarial_<pid>`) + limpeza `.lock`/`.idx`. Fecha a falha
  `filestorage_truncated_at_every_offset_stays_consistent`
  (`Storage("open recover")`) quando `cargo test --all-features` rodava
  concorrente com `scripts/gate-all.sh check`. Não há mudança de produção.

### Contrato

- **MCP contract → 1.7.9** (`MCP_CONTRACT_VERSION == CARGO_PKG_VERSION`),
  `contract.json`, `EXPECTED_CONTRACT`, `examples/mcp_client.rs`,
  `docs/generated/mcp-surface.md`, `docs/generated/gate-matrix.json`, pins de
  versão. Sem mudança de wire (NMD1/TKLV byte-idêntico).

### Processo / memória

- Lição `docs-version-gate`: `previous` = 2ª heading `[x.y.z]`; manter **uma
  seção por release**; bump atual + pins no mesmo commit.
- Lição lock: `DbLock` **um writer por `memory.db`**; `memory.db.lock` +
  lock de arquivo OS; PID só diagnóstico; `mcp_server` duplicado / `opencode`
  em vários projetos / `cargo test` concorrente → `AlreadyLocked`. Reiniciar
  `mcp_server`/`opencode service restart`; **não** apagar `memory.db`.
- Lição PowerShell: `2>&1 | Select-String` + NativeCommandError cosmético;
  `$LASTEXITCODE`, `cmd /v:on /c ... !errorlevel!`. `opencode` não no PATH;
  `/reload`, `/mcps`. `neural-sgdb` indisponível → não memorizar via MCP.
- Lição `adversarial`: caminhos temp fixos + `.lock`/`.idx`; não rodar `cargo`
  concorrente.

## [1.7.8] — 2026-12-03 (auditoria tríade: half-write, NaN no rescore, hybrid dedupe, teto NO read do MCP)

### Corrigido

- **V-1 — half-write em `put_inner`**: o doc ia para o storage ANTES de
  `persist_meta` validar a meta COMPOSTA (que copia `doc.clock.overflow`);
  uma falha de encode/storage deixava doc persistido sem meta e sem índice,
  com `Err` devolvido. `persist_meta` agora valida e devolve os writes; doc +
  `sys/version/` + `sys/meta/` vão num ÚNICO `put_many` (rollback do lote no
  FileStorage). Testes: `overflow_clock_beyond_eight_persists_meta`,
  `failing_meta_batch_leaves_doc_and_meta_consistent`.
- **V-1b — bound falso do overflow de clock**: `MemoryMeta::try_encode`
  recusava `clock_overflow.len() > 8` com o comentário "impossível pela
  construção" — FALSO (`MAX_OVERFLOW_NODES` = 248 e `set_counter` registra
  nós 9..=255). Qualquer relógio de 9+ nós não conseguia persistir meta.
- **V-2 — NaN no rescore pelo caminho cru**: payload envenenado via
  `put_many_raw` + `rebuild` (ou `.db` alterado — CRC32 sem chave) dava
  `sqrt_f32(NaN)=0 → cos=NaN → (NaN*1e4) as u32 = 0` = melhor score de TODO
  recall. O rescore agora volta ao fallback Hamming (bounded).
  Teste: `nan_payload_via_raw_write_never_ranks_first`.
- **V-3 — `recall_hybrid` devolvia a memória 2×**: dedupe por `key`, não por
  memória — o hit semântico é `md/L4/<id>` e o lexical é o companion
  `md/L2/<id>`. Dedupe pela MESMA regra da 1.5.10 (`fusion_key`, `rel ?? key`),
  reusada (não duplicada). Teste: `hybrid_dedupes_by_memory_not_by_key`.

> Nota do merge: o remote pousou uma OUTRA seção `[1.7.8]` logo abaixo
> (higiene de gate + adversarial na matriz + perf medida) — as duas correntes
> de trabalho são independentes e ambas com gates RODADOS, não leitura.
- **V-4 — `.idx` não-confiado sem validação de faixa**: um `vlen`/`rec_off`
  mentiroso (CRC32 recalculável) chegava a `read_value`, que aloca
  `12 + key.len() + vlen` ANTES de revalidar — até 4 GiB de alocação, e o
  valor vivo virava `None`. `load_index` valida `vlen ≤ MAX_VLEN` e
  `rec_off+12+klen+vlen ≤ file_len`; entrada inválida cai no recovery
  completo. Teste: `forged_idx_vlen_falls_back_to_full_recovery`.
- **V-5 — teto NO read do MCP**: `read_until` cru lia a linha INTEIRA antes
  do check `> MCP_MAX_LINE` — o pico de memória continuava sendo o tamanho
  da linha. Novo `read_limited_line` (`take(MCP_MAX_LINE+1)` + `skip_until`
  para drenar), com 7 testes de unidade no exemplo.
- **V-6 — TOCTOU no `Drop` do `DbLock`**: soltar o flock e SÓ DEPOIS remover
  o `.lock` permitia dois donos de inode (B locka entre o `take()` e o
  `remove_file`; C faz `create_new` e locka um inode NOVO). Unlink agora
  acontece com o lock vivo (o default `share_mode` do std no Windows inclui
  `FILE_SHARE_DELETE` — doc de `OpenOptionsExt`). Teste:
  `drop_leaves_no_orphan_lock_and_reacquire_is_clean`.

### Corrigido (mecânico)

- **A-1b/A-4/A-6/A-7/A-8/A-10/A-11/A-15/A-16/A-22**: bound do overflow de
  clock em `try_encode`; oversample 4× no `recall_lexical` (o top-k do BM25
  era consumido por docs filtrados sem reabastecer); `checked_add` nos 15
  sítios sem disciplina (MDM1/TMB2/CFL1); `put_delete_tombstone` recusa em
  vez de truncar silenciosamente; `try_encode` em `AbsenceEntry`/`TriggerRule`;
  log de era divergente (bitvec vs payload) no `put`; `put(k, b"")` ==
  tombstone em TODOS os backends (o contrato do bughunt #11 faltava em
  `InMemory`/`SnapshotStorage`); scratch buffer reusado no rescore FP32
  (zero alloc por candidato); scope+estado checam 1× por DOC (não por par
  entity×doc) no `recall_entities`; `#[doc(hidden)]` + aviso nos 5
  `encode()` que panica em overflow de wire.
- **Gate no_std quebrado no HEAD** (classe v1.1.15/v1.2.1):
  `tests/adversarial.rs` importava `FileStorage`/`TickvFile` sem
  `#![cfg(feature = "file-storage")]` — entrou no próprio commit de release
  1.7.7. Padrão da casa aplicado.
- **Clippy 1.100**: `assertions_on_constants` em `crdt.rs` virou
  `const { assert! }` (verificação em tempo de compilação).

### Notas

- **Contrato MCP → 1.7.8**, fechando o drift pré-existente: `MCP_CONTRACT_VERSION`,
  `contract.json` e `EXPECTED_CONTRACT` estavam em **1.7.6** contra um crate
  1.7.7 — o hot test (`serverInfo.version == CARGO_PKG_VERSION`) falharia na
  1.7.7. Os quatro pins vão no mesmo commit.
- **Comportamento observável que muda** (patch de bug): `put`/`import_record`
  de relógio com 9–256 nós PERSISTE a meta (antes: `Err` pós-escrita; o lado
  OS precisa ler `noverflow` variável — o decoder deste crate nunca teve
  cap); `recall_hybrid` devolve a memória 1× (antes: 2×); `recall_lexical`
  reabastece após filtros.
- `wire_fuzz` cobre 11 wire types (prosa de `ci.yml`/`AGENTS.md`/`codemap.md`
  atualizada de 9/10 para 11).

*(Sessão do remote — higiene de gate + adversarial na matriz + perf medida, integrada ao mesmo release; os itens de no-std gate e clippy const-assert abaixo foram achados INDEPENDENTEMENTE pelas duas sessões.)*

O release gate do 1.7.6 estava **vermelho** ao ser rodado numa máquina limpa:
20/21 grupos verdes e `no-std-tests` falhando no **compile**. Cada item abaixo
foi verificado pelo caminho real (gate rodado, não leitura).

### Fixed

- **`no-std-tests` quebrado (release gate redondo)**: `tests/adversarial.rs`
  importava `TickvFile`/`FileStorage` sem gate, então
  `cargo test --no-default-features` nem compilava o alvo — o grupo inteiro
  morria antes de rodar um teste. O arquivo (usa fs/threads/FileStorage) passa
  a ser `#![cfg(feature = "file-storage")]`, como os outros alvos de teste que
  tocam disco.
- **`FileStorage::open` limpava `index_dirty` mesmo quando `write_index`
  falhava**: o `.idx` ficava velho no disco e o flag dizia "limpo" — silencioso
  até o próximo open pagar replay. Agora o flag só limpa em sucesso e a falha
  é logada com o path (o drop tenta de novo).
- **PID do lock do DB escrito com `let _ =`**: o PID é diagnóstico, mas no
  fallback de FS sem lock de arquivo é o ÚNICO sinal — escrita/fync falhando em
  silêncio liberava um segundo `open`. Passa a logar com contexto.
- **Sanitizador de side-tables órfãs contava falha como sucesso**: cinco
  `let _ = storage.delete(...)` incrementavam `orphans_removed` mesmo quando o
  delete era recusado — o log afirmava "sanitizada" para uma órfã que voltaria
  no próximo open. Agora separa `orphans_removed`/`orphans_failed` e loga as
  duas contagens.

### Changed (performance, medida)

- **`LexicalIndex::search` sem alocar por doc e sem ordenar o pool inteiro**
  (C2.2): o grounding (`matched_terms`) era coletado num `Vec<String>` para
  CADA doc do pool (~10k allocs por query) e o ranking ordenava o `BTreeMap`
  inteiro. Agora o acumulador só pontua, os termos casados são derivados apenas
  para os **k** hits devolvidos, e o top-k usa `select_nth_unstable_by` (O(n))
  + `sort` dos k escolhidos. `bench_hotpaths`, `BENCH_N=10000`, 10 hits:
  **25,2 ms → 13,8 ms por query lexical (1,8×)**, ranking idêntico —
  `top_k_selection_matches_full_sort_with_ties` prova que
  `search(k)` ≡ `search(todos)[..k]` inclusive no empate (score igual → key
  asc). O custo restante é o `key.clone()` + `BTreeMap` por posting casado
  (próximo passo: interning de doc-id; não entrou nesta rodada).

### Added

- **`adversarial` na matriz e no release gate**: os 13 testes (12 antes) só
  rodavam de carona em `cargo test --features p2p`; a matriz não tinha chave
  própria, então um teste sumindo/ignorado era invisível. `gate-all.sh` mede
  **10** gates agora (`adversarial: 13/0`).
- **Prova de profundidade no framing JSON-RPC**
  (`deeply_nested_json_line_is_rejected_by_depth_limit_not_abort`): 10k níveis
  de array (20 KB, bem abaixo do `MCP_MAX_LINE` de 8 MiB) têm de virar `Err`
  do parser — o teto de linha não protege profundidade; quem protege é o limite
  de recursão do `serde_json` (128). Se alguém ligar
  `unbounded_depth`/`disable_recursion_limit`, o teste vira stack overflow.
- **`cargo fmt --check` como gate** (CI + release gate), com o commit isolado
  de formatação que a árvore devia: 1165 hunks em 70 arquivos. Sem mudança
  semântica; contagens idênticas antes e depois.
- Matriz (árvore pré-merge, pré-auditoria-tríade): lib **517**, p2p **533**, no_std **433**, multi_agent **21**,
  adversarial **13**, hot test **236/0**.

## [1.7.7] — 2026-12-01 (auditoria de fronteira: doutrina local e telepatia)

### Corrigido

- `sanitize_remote_record` rejeita `nsgdb/doctrine` por chave **ou** scope, mesmo
  via `merge_remote_trusted`. Doutrina é âncora local, nunca vem de um peer.
- `UdpTransport::recv_crdt` passa a respeitar `TELEPHONY_MAX_INBOUND = 256`
  dentro do `MAX_DRAIN_PER_SYNC`.

### Notas

- `contract.json` permanece em `1.7.6`: as mudanças não alteram o wire MCP.
- Testes de regressão em `tests/adversarial.rs` e `src/crdt.rs`.

## [1.7.6] — 2026-11-30 (campanha adversarial: "cosseno forjado pelo clamp" em magnitudes extremas)

Terceiro achado da campanha adversarial (`tests/adversarial.rs`), o único que
as magnitudes extremas pegaram de verdade — os dois testes de extremos
passavam POR TIE-BREAK (empate forjado resolvido por `created_tick`), o que
inviabilizava o pin original.

### Fixed

- **"Cosseno forjado pelo clamp"**: embeddings com `f32::MAX` legítimo
  (passam no `check_embedding`) faziam `nq*nd` saturar f32 → `sqrt_f32(inf)`
  devolve 0.0 (guard) → `denom = 1e-8` → `cos = dot/1e-8 = ±inf` → clamp ±1:
  o cosseno REAL (ex.: ~0.6 entre o alvo e um vetor de magnitude extrema)
  era forjado para ±1 e o ranking corrompia (o extremo empatava/vencia por
  tie-break). Fix: normalização **max-abs** antes do dot no `fp32_dist_u32`
  — o cosseno é INVARIANTE à escala, os termos ficam ≤1, as somas ≤ n
  (f32-safe até `MAX_EMBEDDING_DIM`), sem polyfill novo, mesmo custo O(n).
  Prova: `mixed_magnitude_embeddings_rank_correctly` com **oráculo f64 no
  teste** (dist entregue ≡ cosseno real, tolerância 0.02) — morre sem o fix;
  o `extreme_magnitude` (paralelo/anti-paralelo exatos) pina o sinal
  preservado no clamp (dist 0.0 / 2.0).

### Changed

- `CrdtState` entra no re-export público `p2p` (o teste adversarial-p2p o
  usa; a superfície pública fica íntegra).

## [1.7.5] — 2026-11-28 (hot test no ambiente real: `index_key` apagava o payload do índice)

Achado rodando o teste a quente PELO PRÓPRIO MCP do ambiente (o consumidor
real, não a suíte): um doc gravado com `index_key=true` era pesquisável
**só pelo nome** — nenhuma palavra do payload o encontrava.

### Fixed

- **`index_key=true` apagava o PAYLOAD do índice lexical** (bug do ISSUE 12,
  vivo desde a 1.4.4): o `finish_remember` fazia `lexical.add(&sk, &sk)` — e o
  `add` é UPSERT (`remove` antes): apagava os tokens do payload que o
  `index_doc` havia indexado segundos antes, deixando só os tokens da key. O
  comentário "BM25 reconta o doc inteiro" era falso desde a origem; o teste do
  ISSUE 12 só verificava que a KEY era achável — nunca o payload (a mesma
  classe "teste na rota errada/pin incompleto"). Fix: `LexicalIndex::
  add_key_terms(&sk, tokens)` — key-terms como postings EXTRAS no MESMO doc
  (`or_insert` preserva o tf do payload; `terms_of` acumula os dois grupos;
  o `remove` limpa tudo no overwrite). Testes: assersão nova no teste do
  ISSUE 12 + `index_key_indexes_payload_and_key_together` (payload e key
  acháveis, overwrite íntegro — ambos morrem sem o fix).

## [1.7.4] — 2026-11-28 (auditoria tríade portada + fim do "embedding fantasma")

Porta do merge com a auditoria full-repo independente (4 commits, cada fix com
prova de mutação). Itens que a linha 1.7.x JÁ tinha resolvido
independentemente ficam nas seções [1.6.1]/[1.6.2]/[1.7.x] abaixo (Box
forwarding, `supports_compact`, `saturating_add` do clock, pin do
`normalize_query`, actions por SHA, reverso do lexical). O que o merge
PORTOU de novo:

### Fixed

- **"Embedding fantasma" eliminado (Opção A — decisão de contrato)**: um
  L4/L5 **sem bitvec** é "semanticização pendente" (o lifecycle L3→L4 cria o
  doc com o TEXTO do fato e `bitvec=None`) e **NÃO entra mais no pool
  vetorial**. Antes o `index_doc` reinterpretava os bytes do texto como f32
  (`payload_floats_truncated`): lixo determinístico no pool do BQ, média
  ADC-lite enviesada (`note_vec`) e `payload_type=Embedding(len/4)` que não
  existia (25% dos textos casavam a aritmética). `recompute_corpus_sums`,
  `validate` (§BQ count e §5) e `era_report` (docs_per_dim →
  `docs_to_reembed`) seguem a MESMA regra (só bitvec declarado é vetor);
  `embedding_dim_of` sem bitvec → `None`. O texto pendente volta ao pool
  pelo `backfill_helper` (re-embed → put com bitvec); o core nunca gera
  representação semântica (doutrina intacta). `payload_floats_truncated`
  removida (sem call-sites).
- **`CandidateSignals.sim_vec` era `dot/(nq*nd)` sem `sqrt`**: servia
  `cos/(‖q‖·‖d‖)` (16–36x menor para embeddings reais) com contrato "cosseno
  0..1" — limiares do consumidor nunca disparavam. Agora cosseno de verdade.
- **MCP `INDEX_SNAPSHOT=auto|always` truncava db `.tk` para ZERO no boot**: o
  ramo abria `FileStorage::open` direto no caminho (o lock do 1.7.1 evita o
  double-handle, NÃO a abertura com formato errado) — o recovery do append-log
  lia o header `TKLV` como klen absurdo → truncate. Agora usa o backend já
  aberto por extensão (`open_storage`); smoke mantém fase
  write→restart→read-back.
- **NaN/Inf em embedding declarado (bitvec) rejeitado no choke `put_inner`**:
  `put`/`put_operational`/`import_record`/`merge_remote` desviavam do
  `check_embedding`; record replicado com payload NaN virava score 0 (cast
  `as u32` saturante) e liderava TODO recall. Largura de bitvec de propósito
  NÃO é guardada aqui (put cru + rebuild = migração de era, ADR-0007).
- **MDM1 decode saneia `confidence`/`importance`** (não-finito → 0.5; clamp
  [0,1]): `reinforce`/`feedback` preservavam NaN de bytes hostis e o
  gravavam de volta.
- **Delete do primário L4/L5 cascata para o companion `/L2/`** (mesmo datum):
  o TEXTO de memória "purgada" sobrevivia por recall lexical / `text_of` /
  resources / changes_since, contradizendo o contrato do `forget_purge`.
  Corpo extraído para `purge_slot` (regra única).
- **Marcador de rollback vai no TIP do ledger** (`last+1`), não em `seq+1`:
  rollback para checkpoint antigo sobrescrevia elos posteriores (destruindo
  evidência de forget e quebrando a chain). Ledger é append-only.
- **crdt**: teto `MAX_CONFLICTS` (4096) + `conflicts_saturated`; cap
  `MAX_DRAIN_PER_SYNC` (1024) no `recv_crdt` — flood UDP não autenticado
  crescia `conflicts` sem limite.
- **Hot test (consolidate)**: "resposta variavel 0/1/2" colapsava para o MESMO
  texto normalizado (tokenizer derruba 1-char) e formava um segundo grupo com
  `min_repeats` → a asserção "1 episodios" falhava SEMPRE com este código — o
  236/0 anunciado na 1.7.2 era fantasma na fase (mesma classe do 229/0
  fantasma). Marcador >= 2 chars: respostas distintas não consolidam juntas.

### Changed

- **`reindex_entities` remove SÓ as entidades da meta antiga** (reverso,
  O(entidades do doc)) em vez de varrer o `entity_index` INTEIRO por
  put/`write_meta` (O(E)) — o mesmo padrão que a v1.2.1 trouxe para o delete e
  que a 1.7.0 (P3) trouxe para o lexical. Assinatura interna ganhou
  `old_entities` (engine é módulo privado — sem quebra de API); a meta antiga
  é capturada ANTES do put da nova (depois dele a lista de entidades a remover
  sumia do disco — pegue pela suíte).
- **Recall semântico lê a meta UMA vez por candidato** (`scope_view_of_meta`
  sobre a meta já anexada pelo `attach_meta_checked`); o filtro de scope não
  re-lê mais o storage duas vezes por candidato.
- **`[profile.release]`**: `lto = "thin"`, `codegen-units = 1`,
  `overflow-checks = true` (aritmética fora de contrato vira panic
  diagnosticável, não wrap silencioso).

Matriz nesta árvore: lib **515**/0, p2p **531**/0, no_std **431**/0,
multi_agent **21**/0, hot test **236/0**; bare-metal, clippy `-D warnings`,
`gen-mcp-surface` (byte-exato) e `docs-version-gate` limpos.

## [1.7.2] — 2026-11-28 (Onda 3: BM25 real, auditoria ancorada, ANN medido e recusado)

Onda 3 de `docs/AUDIT-1.7.1.md` (W3-01…W3-07) — o que entrou, com o que foi
medido e o que foi negado de proposito. **Contrato MCP 1.7.2**: `curate
op=audit_verify` ganhou `expected_head` e devolve `tail_truncated`/`anchor_ok`
(pins no mesmo commit: `contract.json`, `serverInfo.version`, `docs/MCP.md`,
`connectors/mcp_client/client.py`).

### Added

- **AUD-W3-01 — BM25 de verdade no lexical.** `score = IDF·tf·(k1+1) /
  (tf + k1·(1 − b + b·dl/avgdl))` com `k1=1.2`, `b=0.75` e IDF Lucene
  (`ln(1+(N−df+0.5)/(df+0.5))`); `dl`/`avgdl` mantidos incrementalmente por
  add/remove/overwrite. `search` e `search_fast` delegam ao MESMO scorer
  (regra duplicada diverge). **Mudanca de comportamento**: o golden de ranking
  foi atualizado de proposito (`[2.250_216_7, 1.989_030_8]`, mesma ordem) e o
  fixture "recall vazio" do hot test perdeu o token `nao` — palavra real do
  corpus semeado, que o BM25 pontua como casamento legitimo (sem stopwords).
- **AUD-W3-03 — audit chain detecta truncamento de cauda e reescrita
  ancorada.** `AuditReport` ganhou `tail_truncated` e `anchor_ok`;
  `Sgdb::audit_verify_anchored(expected_head)` compara o head publicado pelo
  host; a marca `sys/audit/head` (seq + hash do ultimo elo) e escrita por
  `write_audit_elo` nos 4 caminhos de escrita da chain. MCP
  `curate op=audit_verify` aceita `expected_head` e devolve os dois campos.
  Sem ancora externa, uma reescrita COMPLETA da chain segue indistinguivel de
  uma legitima (limite do ADR-0006); HMAC e algoritmo por chain ficam para a
  proxima (precisam de chave/contrato).
- **AUD-W3-05 — harness de crash-consistency permanente.**
  `tests/fault_injection.rs` (`CrashStorage`/`CrashKey`/`CrashFlag`) e roda no
  `scripts/release-gate.sh`; 6 testes, incluindo queda no put do doc, no put
  de meta, no checkpoint de auditoria e no persist do snapshot (fallback para o
  storage).
- **AUD-W3-06 — prosa alinhada ao codigo.** `open_with_snapshot` documenta o
  que o snapshot restaura e o que nao restaura (o BQ **viaja**: `bq_entries`);
  `docs/MCP.md`/`README.md` apontam para `FileStorage::open`,
  `FileStorage::compact` e para o lock `<db>.lock` que impoe `single_writer`.
- **AUD-W3-07 — divida menor.** `collect_clock_range` unico para
  `changes_since`/`keys_since`; `bq_live` deixa de ser lido-e-descartado (o
  mount compara com a contagem viva e cai no rebuild se o snapshot mente);
  mojibake de `examples/mcp_server.rs`/`mcp_client.rs` corrigido.

### Denied / deferred (Onda 3, com medicao)

- **AUD-W3-02 (ANN com re-ranking)**: medido em 10k × 256 (`bench_ann_rerank`),
  alvo `recall@10 >= 0,80` NAO atingido no core. `recall_oversampled` satura em
  40% com 32x-128x de orcamento, enquanto o mesmo pool montado a mao chega a
  100% a 2,5x do ADC-lite 1x — o rerank nao e o gargalo, o pool e (mesma
  conclusao do v1.4.4). RaBitQ+rerank fica em 0% (estimador anti-correlacionado)
  e o IVF-Flat acerta o recall a 1,4 s/query (retreina k-means por query).
  Nada ligado por default; numeros em `BENCHMARKS.md`.
- **AUD-W3-04 (Miri/ASan/fuzz/coverage)**: negado — toolchain ausente no host e
  step de CI nao verificado e gate falso (licao do v1.4.5).
- **`cargo fmt --check` no CI**: nao gateado; a arvore precisa de um commit
  isolado de `fmt` antes do job.

## [1.7.1] — 2026-11-27 (durabilidade, limites do MCP, performance medida)

Ondas 1 e 2 de `docs/AUDIT-1.7.1.md` — o que entrou, com o que foi medido e
o que foi negado de proposito (ver o tracker e `BENCHMARKS.md`).

### Added

- **`Sgdb::keys_since_clock(node, since)`** — leitura derivada dos keys com
  `counter > since` na ordem do `clock_index`; base do cursor de pagina do
  `export_delta` sem materializar records.
- **`src/counter.rs`** — `Counter` portatil: `AtomicU64` quando
  `target_has_atomic = "64"`, senao par `hi`/`lo` `AtomicU32` com CAS
  (`Acquire`/`Release`). Remove o `AtomicU64` global que impedia alvos 32-bit
  (AUD-W2-09). CI ganhou o job `no-std-32bit`.

### Changed (MCP, contrato 1.7.1)

- **AUD-W2-05 — limites de entrada e saida.** Leitura do stdin passa a
  `BufReader::read_until` com teto `MCP_MAX_LINE = 8 MiB`: acima disso a linha e
  drenada e o cliente recebe erro estruturado (`data.code=invalid_params`), com
  o servidor vivo. `k`/`limit`/`pageSize`/`max` sao aparados em `MCP_MAX_K =
  1.000` num ponto unico antes do dispatch e o aparo e ecoado
  (`clamped: true` + valor efetivo). `export_delta` (cursor `"<since>:<skip>"`),
  `audit_trail` (`cursor` = proximo seq) e `conflicts` (offset) paginam com
  `nextCursor`/`truncated` — antes o `limit=0` devolvia tudo.
- Pins no mesmo commit: `contract.json`, `MCP_CONTRACT_VERSION`/`serverInfo`,
  `connectors/mcp_client/client.py`, `docs/MCP.md` + superficie gerada.

### Fixed

- **AUD-W2-06 (glob).** `glob_match` era recursivo sem memoizacao: `*a*a*a…`
  contra um caminho longo e exponencial (medido: 10 estrelas nao termina em
  5 min; `curate op=set_trigger` e superficie MCP). Agora e DP de duas linhas,
  `O(tokens × |texto|)`, sem recursao — 24 `*a` × 64 chars = 3.120 celulas,
  ~1,5 µs nos casos que antes nao terminavam. Semantica pinada por matriz de
  28 casos.
- **Lock do DB: primitivo do SO, nao PID.** A primeira versao (AUD-W2-04) era
  `create_new` + heuristica de PID; o gate de release mostrou duas falhas reais:
  `pid_alive` no Windows usava `OpenProcess` como prova de vida (o objeto de um
  processo morto continua enderecavel → reclaim de lock VIVO) e um lock orfao
  cujo PID foi reciclado por um processo qualquer recusava o `open` para sempre.
  Agora o lock e o de ARQUIVO do SO (`File::try_lock` → `LockFileEx`/`flock`),
  liberado pelo SO quando o dono morre; o PID no arquivo e so diagnostico.
  Fallback (FS sem lock de arquivo) = heuristica de PID + registro em processo.
- **`mcp_server` abria o DB duas vezes com `NEURAL_SGDB_INDEX_SNAPSHOT=auto`.**
  O `storage` do caminho comum era construido antes do `match` e o braco de
  snapshot abria um segundo `FileStorage` no mesmo path — com o lock exclusivo
  correto isso virou `panic: db: AlreadyLocked` na inicializacao (achado do gate
  de release; antes passava porque o reclaim de PID era frouxo e os dois handles
  escreviam no mesmo log). Agora cada braco abre UM handle.
- **`tests/lock.rs`/`mcp_client`**: a fase de fast-mount IDX1 abre um segundo
  servidor no mesmo arquivo — ganhou DB proprio, porque o lock exclusivo
  (AUD-W2-04) agora recusa corretamente dois processos no mesmo path.

### Denied (nao entregue, com medicao)

- **AUD-W2-06 (ART recursiva)**: frame do `insert_rec` ~6 KB; cadeia adversarial
  estoura a stack a ~60 niveis com 256 KB e ~2.000 com 8 MiB, e `MAX_KLEN`
  (4.096) permite mais — risco real. O conserto e rewrite do indice quente;
  ficou fora desta release (numeros em `BENCHMARKS.md`).
- **AUD-W2-07 (split de `sgdb.rs`)**: refactor de manutencao sem ganho de
  runtime mensuravel; diff de 14k linhas com sinal de erro fraco. Negado.

## [1.7.0] — 2026-11-27 (resolucao real, foco/atencao EXPERIMENTAL, performance medida)

### Added (EXPERIMENTAL)

- **Foco/atencao (`curate op=set_attention|ack_attention|attention`,
  `health(view=attention)`, `remember.attention*`)** — marcado **EXPERIMENTAL:
  pode mudar ou sair em minor**. A classe vem da **consequencia para a proxima
  acao**, nao da importancia do tema: `critical` (bloqueia/risco, sem prazo),
  `urgent` (agir nesta sessao, 24h), `verify` (premissa a conferir, 72h),
  `watch` (acompanhar, 7d). Side-table `sys/attention/<storage_key>` (codec
  `ATN1`, 32B de header + reason <=512B), estado **derivado** de `now`/`due_at`/
  `ack_tick` (`open|overdue|acknowledged`) — sem job de escrita. `ack` e
  idempotente e preserva historico; `delete` limpa a side-table; `validate`
  varre orfas; `explain(full=true)` ecoa o registro; `nsgdb://session`
  publica `next_actions` com `op=attention` quando ha abertos.
  **`recall` NAO ordena nem filtra por atencao** (foco != relevancia) — a
  ordem e byte-identica; a side-table e local ao no (fora do `export_delta`).
  Rubrica, contrato e criterios de graduacao/remocao em
  `docs/attention-experimental.md`; instrumento em `examples/attention_eval.rs`
  (PASS em 1.7.0: 5/5 classes, foco em 1 chamada vs 5 leituras ad-hoc, 0 stale
  apos ack).
- **`changes_since(include_resolution=true)`** — `structuredContent.resolutions[]`
  (`key,tick,latest_tick,winner_version_id,lost_votes,reason`) no MESMO stream
  por tick; `next_cursor` cobre docs e resolucoes. Default `false` = resposta
  1.6.x **byte-identica** (a chave `resolutions` nem aparece).
- **`recall(adaptive=true, adaptive_max_oversample=8)`** — recall adaptativo
  exposto, com echo `{oversample_used, escalations, boundary_decisive}`.
  Default **off**: escalar o pool muda a ORDEM dos hits. `recall(adaptive=true)`
  exige embedding.
- `examples/bench_hotpaths.rs` — bench de hot paths (write/recall/delete/
  changes/open/compact + comparacoes P1/P4 no mesmo processo).

### Changed

- **Cadeia de resolucao de verdade.** O layout era `sys/resolution/<memory_id>`
  (sem tick) e o produtor so gravava "se ausente" — no maximo UM record por
  memoria, e `resolution_chain` varria a ART (onde records nunca entram):
  devolvia vazio. Agora `sys/resolution/<memory_id>/<tick:016x>` (append-only,
  ordem lexicografica = cronologica) e o **produtor roda no `put_inner`** quando
  ja havia meta e a versao mudou.
- **Escopo do produtor: L4/L5** (nao L0-L3). Medido em `bench_hotpaths`
  (release): incluir L3 custava **+27..46%** no write L3 (0.013 -> 0.019 ms/op
  em 10k) — acima do teto de 5% da release; pela regra do plano, a cadeia fica
  no conhecimento vetorial (overwrite raro e significativo) e L0-L3 saem do
  caminho quente. `persist_meta` passou a devolver `(prior, escrita)` para o
  produtor nao pagar leituras extras.
- **`Storage::scan_prefix_visit`** (default delega a `scan_prefix`; `InMemory`,
  `FileStorage`, `SnapshotStorage` e `TickvFile` emprestam `(k,v)` do proprio
  mapa). O `rebuild_indices_from_storage` deixou de clonar todos os docs:
  varredura medida **7-13x** mais rapida (10k: 1.576 -> 0.121 ms) — ver
  `docs/BENCHMARKS.md`.
- **Rebuild:** um unico `clock.entries()` (antes dois) e sem temporarios no
  `clock_index`.
- **`LexicalIndex`** ganhou o reverso `doc -> termos`: `remove` e O(termos do
  doc) em vez de O(vocabulario); indice restaurado de snapshot continua
  correto (fallback com varredura). Goldens BM25 e `index_fingerprint`
  intocados.
- **BQ dual (ADC-lite)** passou a fazer as duas consultas numa **unica
  passada** sobre o `flat` (`top_k_pair`), com teste diferencial contra
  `top_k`+`top_k` (mesma ordem `(dist,id)`). Ganho medido modesto
  (1.03-1.25x): o custo e dominado pelo hamming, nao pelo numero de passadas.
- `recall_adaptive_default` deixou de passar `max_oversample=1` (nunca
  escalava); o default do `recall` continua intocado.

### Fixed

- `resolution_chain` lia a ART; agora le a storage (`sys/resolution/`), a fonte
  real dos records.

## [1.6.2] — 2026-11-27 (fix: `compact` honesto no `TickvFile` + drift de docs)

### Fixed

- **`compact` no `TickvFile` era no-op pelo trait** (1.6.1): o `impl Storage`
  nao declarava `compact`, entao `Sgdb::compact()`/`curate op=compact` caia no
  default no-op do trait mesmo com o `TickvFile::compact` inerente pronto —
  o volume TKLV nunca encolhia. O trait impl agora delega ao rewrite real
  (live set + TKCK + rename atomico); o teste
  `tickvfile_compact_through_box_shrinks_volume` prova pelo dispatch do trait.
- **`curate op=compact` reporta o backend** em vez de afirmar sucesso sempre:
  o trait ganhou `Storage::supports_compact()` (default `false`; `true` em
  `FileStorage`/`TickvFile`, com forward pelo `Box<dyn Storage>`) e o retorno
  passou a `structuredContent {compacted, supported, backend}`. Backend
  RAM/append-only puro responde `{compacted:false, supported:false}` — nao e
  falha, e ausencia declarada.
- **Drift de versao nos docs vivos**: `ROADMAP.md`, `docs/PLAN.md`,
  `docs/implementation-status.md` e `docs/architecture/README.md` ainda
  anunciavam 1.5.x; o bloco v1.6.0 do ROADMAP foi reconciliado com o codigo
  (ResolutionRecord/`resolution_chain`/validacao de dims entregues;
  auto-resolution sem call site, `include_resolution` e adaptive default
  seguem abertos).

## [1.6.1] — 2026-11-27 (fix: `curate op=compact` era placebo)

### Fixed

- **`curate op=compact` era placebo** (1.6.0): o `Engine` guarda
  `Box<dyn Storage>` e o `impl Storage for Box<dyn Storage>` nao encaminhava
  `compact`, entao a chamada caia no default no-op do trait e o `.db` nunca
  encolhia. O Box agora encaminha `compact` e `put_many` (batch unico dos
  backends `Flushed` preservado), e o teste
  `compact_through_engine_shrinks_file_storage` prova que um `FileStorage` com
  overwrites + deletes encolhe de fato via `Sgdb::compact()`.

## [1.6.0] — 2026-11-24 (friccoes do uso real + 5 issues: probe escopado, CAS em system, entidades, created_tick, GC/compact)

### Added

- **`remember(if_exists=...)` decide no ESCOPO do write** (friccao #1): o probe
  era GLOBAL, entao duas memorias com a mesma key em escopos diferentes faziam o
  `add` pular escrita legitima e o `supersede` casar com a memoria do outro
  escopo. Passa por `resolve_scope_param` + `mcp_scope_filter` (lexical/entities,
  scoped/dims) antes de decidir.

- **CAS cobre `author=system`** (issue #2): `expect_version`/`create_only` eram
  parseados DEPOIS do early-return da escrita operacional, entao
  `remember(author=system, layer=...)` aceitava versao velha em silencio. O parse
  sobe para antes do return, a checagem roda sobre `md/{layer}/{key}`, e
  `create_only` + `expect_version` juntos viram erro em vez de precedencia
  silenciosa. Teste `cas_applies_to_operational_layer_path` (vermelho sem o fix).

- **`remember_episodic` devolve as keys** (friccao #2): `structuredContent
  {user_key, asst_key}` — a prosa ja dizia onde a memoria caiu, o campo faltava e
  o consumidor tinha de parsear texto para achar a key.

- **0 hits sob filtro agora se explica** (friccao #1): `recall(path=)` e
  `recall_entities` sem resultado devolvem `hint` (`zero_hit_scope_hint`) com o
  escopo aplicado. 0 hits sob null-scoping nao e "nao existe".

- **`curate op=compact`** (issue #10): `gc` remove docs, mas o append-log nao
  encolhe — o `.db` so cresce. `Storage::compact` (default no-op) +
  `FileStorage::compact` (rewrite atomico) + `Engine::storage_compact` +
  `Sgdb::compact`, roteados por `curate op=compact`.

- **`gc` volta a `stable`** (issue #10): e a unica rotina de coleta do core e
  estava anunciada como `deprecated` em `contract.json`; voltou para
  `CORE_ALIASES` (o alias nunca deixou de funcionar).

- **`changes_since` reporta AUSENCIA: delecao vira tombstone `deleted=true`**
  (v1.5.12). `Sgdb::delete` (e por consequencia `forget_purge`) grava
  `sys/deltomb/<storage_key>` = `TMB1` + tick + `memory_id` + `version_id` e
  avanca o relogio local em 1 tick; o feed mescla upserts vivos e tombstones,
  ordena por `(tick, key)` e mantem a regra de pagina (corta no inicio de um
  tick, nunca no meio). `ChangeEntry` ganhou o campo publico `deleted`; o MCP
  (`curate op=changes_since`) devolve `deleted` em cada item. Recriar a mesma
  key limpa o tombstone. Teste `changes_since_reports_deletion_as_tombstone`
  com **mutacao provada** nos dois sentidos: omitir o tombstone do feed
  (`delecao ausente do feed`) e marcar `deleted:false` (`delecao veio como
  upsert`) derrubam o teste. Limites documentados em `docs/MCP.md` (tombstones
  acumulam sem GC, uma entrada por key, so delecao fisica, feed local ao no,
  caminhos que nao passam por `Sgdb::delete` nao geram tombstone).

- **Harness `longmemeval` ganhou `--mode hybrid --embed-url http://host:port`**:
  usa um embedder REAL via HTTP (contrato do trait `Embedder` + `/embed_batch`)
  em vez do `demo`, e `scripts/embed_server.py` serve um modelo
  sentence-transformers local. Medicao em `BENCHMARKS.md`: hybrid com
  `all-MiniLM-L6-v2` (384d) hit@5 **0.974** vs lexical 0.950 vs demo 0.840 — a
  fusao por memoria ajuda quando o sinal semantico presta. Sem mudanca de
  biblioteca nem de contrato MCP.

### Docs

- **`docs/MCP.md` §"Contrato de uso e limites (v1.6.0)"**: os dois canais de erro
  (`-32602` para pedido nao executavel vs `isError` para operacao que falhou),
  entidades sao responsabilidade do caller (ADR-0008), `created_tick` e contador
  deterministico (nao relogio de parede), limites de paginacao (`k`/`pageSize`
  ate 20, `nextCursor`), `NEURAL_SGDB_EMBEDDER=demo` NAO e semantico, um escritor
  por DB, e a diferenca `gc` (remove docs) vs `compact` (devolve espaco).
- **Contrato MCP 1.6.0 em todos os pins**: `contract.json`,
  `MCP_CONTRACT_VERSION` (`examples/mcp_server.rs`),
  `connectors/mcp_client/client.py` (`EXPECTED_CONTRACT` — estava parado em
  1.5.11 desde a 1.5.11) e `docs/MCP.md`. Crate 1.6.0 no `Cargo.toml`: o hot test
  exige `serverInfo.version == CARGO_PKG_VERSION`.
- `curate` anunciado no schema passa a listar `op=compact` (enum + handler +
  `description` juntos; ver a licao da 1.4.4 sobre `index_key`).
- **Licoes da linha 1.5.7–1.5.11 registradas** (documentacao apenas, sem mudanca
  de versao/contrato): `docs/negative-results.md` ganhou o resultado medido da
  fusao RRF por memoria (hit@5 0.932 -> 0.840 no modo `hybrid` do LongMemEval-S,
  com a explicacao pelo `--dump` e a decisao de nao tunar pesos) e `AGENTS.md`
  uma secao com as armadilhas de processo (identidade de fusao `rel ?? key`,
  teste que codifica o comportamento antigo, mutacao em ramo inalcancavel,
  `large_enum_variant`, cursor de feed = tick, ancoras CRLF, rate limit do CI).


- **`scripts/gate-all.sh` — gate total numa passada, com matriz versionada.** Mede lib, p2p, no_std, multi_agent, hot test, bare-metal, clippy e as duas checagens de docs, grava `docs/generated/gate-matrix.json` e (no modo `check`) falha se a matriz divergir da medicao. O hot test compara a matriz: `crate`/`mcp_contract` errados ou gate com 0 assercoes falham em vez de passar em silencio.

## [1.5.11] — 2026-11-12 (feed incremental: changes_since)

### Added

- **`Sgdb::changes_since(since, limit) -> ChangePage`** + `ChangeEntry`: "o que
  mudou desde o meu cursor" num round trip, para o host sincronizar sem
  varrer o banco. Estado, nao log — cada memoria aparece UMA vez, com o tick da
  sua ultima escrita local e o `version_id` dela (quem guarda a versao da ultima
  sync descarta o que ja tem). O cursor e o tick: `next_cursor` volta para a
  chamada seguinte e nao repete nada.
- Construido sobre o `clock_index` que ja existia (`Engine::changes_since_clock`
  devolve `(tick, key)`; `keys_since_clock` perdia o tick, e o tick E o cursor).
  Uma pagina corta no INICIO de um tick, nunca no meio — o cursor e o tick, e
  cortar no meio perderia as mudancas restantes para sempre.
- MCP: `curate op=changes_since` (`since?`, `limit?`, default 100) devolvendo
  `{changes:[{key,tick,memory_id,version_id}], next_cursor, more}`.
- Testes: lib **457** (+2) e hot test **229** (+2). Mutacao provada: fazer o
  cursor nao avancar (`next_cursor = tick` -> `= since`) derruba os dois testes.

### Notes

Limite declarado no metodo: `delete` **nao** gera evento — o feed responde "o
que existe mudou", nao "o que deixou de existir"; quem replica tem de cruzar com
o proprio inventario (ou com `audit_checkpoint`) para ver ausencia. O feed
tambem e local ao NO: escrita recebida por replicacao entra com o counter do no
de origem.

## [1.5.10] — 2026-11-12 (fusao RRF por MEMORIA, nao por storage key)

### Fixed

- **O hibrido devolvia o mesmo dado duas vezes e nunca somava os votos.** Um
  doc semantico tem duas storage keys — o primario `md/L4/<id>` e o companion
  `md/L2/<id>` (que e o que o indice lexical indexa). A fusao era por key, entao
  o mesmo item ocupava DUAS vagas no top-k e cada voto caia numa key diferente.
  Achado na 1.5.8, quando o `explain` mostrou um stream por vez.
- `Sgdb::rrf_fuse` agora funde por identidade de memoria (`Hit.rel ?? Hit.key`,
  `rel` ja carrega o primario de um hit de companion) e **delega** a
  `rrf_fuse_explained` — uma regra de fusao so, sem copia (licao v1.1.25).
- Teste de lib novo com mutacao provada: com a fusao por key o doc aparece como
  `md/L2/dup/a` + `md/L4/dup/a`; com a identidade aparece uma vez, recebendo
  `sem.weight + lex.weight` e `fused == score`.

### Notes — resultado NEGATIVO medido (honesto)

O benchmark publico ganhou um modo `hybrid` (`examples/longmemeval.rs`) porque
`component`/`pipeline` sao lexicais e nao passam pelo RRF. LongMemEval-S, 500
perguntas, k=5, mesmo dataset/sha256/modo, so o codigo da fusao muda:

| metrica | antes (por key) | depois (por memoria) |
|---|---|---|
| hit@5 | **0.932** | **0.840** |
| recall@5 | 0.847 | 0.705 |
| recall-all@5 | 0.752 | 0.566 |

Os dumps mostram a causa: antes o top-5 misturava `md/L2` e `md/L4` da mesma
sessao (a mesma evidencia aparecia, contada duas vezes); depois o voto lexical
de uma sessao se soma ao semantico dela e o top-5 fica coerente — mas com o
embedder `demo` (trigram de 256-dim, ruido alto) dois votos MEDIOCRES passam a
bater um voto lexical FORTE, e a evidencia sai do top-5. Ou seja: a fusao
correta expos que a qualidade do sinal semantico e o gargalo. Nao se ajustou
peso nem constante para "consertar" o numero — isso seria tunar o benchmark com
o proprio benchmark. Candidatos: RRF ponderado por stream, ou so fundir quando o
embedder for real (nao-`demo`).

## [1.5.9] — 2026-11-12 (escrita condicional: CAS otimista)

### Added

- **`Sgdb::remember_text_if_match`** + `ConditionalWrite` — escrita condicional
  em cima de `version_of` (fase 3 das ideias copiadas do ai-memory). Dois modos,
  exclusivos: `create_only` (grava so se a key nao existe) e `expect_version`
  (CAS: grava so se a versao corrente e a esperada). Recusa devolve
  `Conflict { current_version }` — **nao e erro**: e o resultado normal de uma
  corrida perdida, e o chamador decide. `Conflict` carrega a versao ATUAL para
  nao custar uma segunda leitura a quem perdeu.
- MCP `remember(expect_version=, create_only=)` no single **e** no batch
  (`memories[]` herda do topo). Recusa -> `written=false` +
  `conflict.current_version`, `isError` false; no batch conta como `skipped`
  (pulada com motivo), nao como falha. Sem campo em `RememberOptions` (143
  sitios de construcao: o metodo novo e quem carrega o modo).
- Recusa em voz alta quando o modo nao existe: caminho semantico (embedding do
  host) e `author=system`. No L4 a versao depende do vetor, entao "casar
  versao" ali exigiria versionar tambem o embedding — fora do escopo.
- Testes: lib **454** (+3) e hot test **227** (+2). Mutacao provada: inverter o
  CAS (`!=` -> `==`) derruba `expect_version_is_compare_and_swap`.

### Notes

**Limite honesto, documentado no metodo:** o par (ler versao, escrever) nao e
atomico entre PROCESSOS. `Sgdb` e single-writer por instancia; dois processos
escrevendo a mesma key podem ambos passar pelo check. O que a release entrega e
CAS otimista contra o estado local e contra escritas concorrentes no mesmo
processo — nao um lock distribuido.

## [1.5.8] — 2026-11-12 (explain por stream no recall híbrido)

### Added

- **`explain` por stream no `recall` híbrido** (`recall(mode=hybrid,
  explain=true)`), ideia copiada do ai-memory: cada hit traz `rrf` com o rank
  (1-based) e o peso `1/(60+rank)` de cada stream, mais o `fused`. Sem isso,
  quando o ranking surpreende só resta adivinhar de onde veio o voto.
  No core: `RrfBreakdown`, `RrfContribution`, `Sgdb::rrf_fuse_explained`,
  `recall_hybrid_rrf_explained` e `_scoped` — métodos novos, **sem campo novo
  no `Hit`** (default byte-idêntico; nada muda para quem não pede).
- `explain=true` fora de `mode=hybrid` recusa em voz alta (`-32602`) em vez de
  devolver hits sem o campo pedido — a família de bug do anunciado≠servido
  (v1.1.23).
- `explain` implica payload estruturado; `MCP_CONTRACT_VERSION` 1.5.8.
- Testes: lib **451** (+3: ordem com/sem explain, escopo, e o dobro de voto na
  fusão) e hot test **225** (+2: conta do `rrf` por hit, recusa fora de hybrid).

### Notes

**Achado medido ao escrever o teste (não corrigido aqui):** uma memória
semântica tem duas storage keys — `md/L4/<id>` e o companion `md/L2/<id>` — e o
recall lexical devolve a do companion. Como a fusão RRF é por key, o MESMO dado
aparece como **dois hits** no híbrido e os dois votos **nunca somam**: na
prática a "fusão" é união. O ramo que soma dois votos existe e está testado
direto na fusão (`rrf_fuse_explained_double_vote_sums`), mas não é alcançável
por corpus hoje. Unificar as keys (ou fundir por id de memória) é candidato para
1.5.11 (tier+breadth) ou 1.6.0.

Mutação provada: trocar `a.score += s` por `a.score += 0.0 * s` na fusão
derruba `rrf_fuse_explained_double_vote_sums` (`fused` 0.0164 vs 0.0328).

## [1.5.7] — 2026-11-12 (benchmark público: o primeiro número comparável)

### Added

- **Benchmark público LongMemEval-S** (`examples/longmemeval.rs`,
  `scripts/bench-longmemeval.sh`, `scripts/fetch-longmemeval.sh`): 500 perguntas,
  dataset com sha256 pinado (278 MB, fora do repo — `evals/datasets/` é
  gitignored). Dois modos: `component` (sessão inteira indexada) e `pipeline`
  (teto de 2 KB **por turno**, como na captura real). `hit@5` **0.956**
  component / **0.950** pipeline; `recall@5` 0.894 / 0.891; `recall-all@5`
  0.808 / 0.814. Proveniência (commit, sha256, máquina, data) no JSON do run.
  Fora do `gate-all`: rede + minutos.
- `--dump N` no harness: evidência e keys dos hits das N primeiras perguntas.

### Notes

Dois achados do próprio harness, ambos registrados no fonte: (a) `Hit.key` é a
key CANÔNICA (`md/L3/sess/<sid>`), não a crua do `remember` — comparar com a
crua dava **0.000 em tudo com o ranking perfeito**; (b) as session ids do
dataset se sobrepõem por prefixo (`..._1` × `..._10`) e a ART recusa prefix-key,
o que exigiu key com terminador (`sess/<sid>/s`).

## [1.5.6] — 2026-11-10 (consumidor real: path+scope, envelope unico, cold-start em 1 chamada)

### Fixed

- **`recall(path=)` descartava o filtro de escopo.** A rota chamava `recall_for_path` (escopo global), entao memoria escopada — o caso normal de workspace — era invisivel mesmo com `scope=` explicito. Novos `Sgdb::recall_for_path_scoped` / `recall_for_path_dims`; o MCP resolve `scope`/dims e ecoa `scope`, `scope_dims` e `filter_applied`. Teste de lib com mutacao provada.
- **Recusas de `path=` usavam erro JSON-RPC, nao envelope de tool.** `path+entities`, `path+mode=semantic` e `path+k=0` agora devolvem `isError` + `structuredContent.error.code = invalid_params`, como o resto da Fase 1 (dois formatos na mesma tool era o buraco).
- **Gate de build do hot test.** O teste podia rodar contra um `mcp_server` mais antigo que o fonte (foi o que aconteceu no bump 1.5.5: passou 220/0 validando um debug 1.5.0). Agora o pin de versao e derivado de `CARGO_PKG_VERSION` e o mtime do binario e verificado contra `examples/mcp_server.rs`.
- **`DEFAULT_SCOPE` inconsistente entre tools.** `recall` filtrava pelo default e `decide` varria o pool global; agora `decide` (evidence_sufficient) aplica o mesmo default e aceita `scope` por pergunta. `nsgdb://session` deixa de mandar sondar um default scope sem memoria e publica `next_actions.default_scope_empty`.

### Added

- **`recall(all_scopes=true, query=...)`**: varre `scopes_to_probe` + `scopes_to_probe_dims` numa chamada, com hits anotados pelo scope de origem (`hit_count`, `total_before_cap`, `scopes_scanned`, `scopes_with_hits`, `errors`). E o cold-start em 1 round trip; null-scoping intacto.

## [1.5.5] — 2026-10-29 (phases 1-5 completas: contrato, onboarding, utilidade, manutenção, distribuição)

### Changed

- **Phase 1 (Contract reliability)**: erros de recall sem conversão silenciosa para vazio; erros MCP uniformes e estruturados com `structuredContent`; `recall`/`rag_context` propagam falhas de storage/corrupção; respostas distinguem vazio vs filtro aplicado vs rota/modalidade (`status`/`mode`/`route`/`filter_applied`/`filter`); cobertura de contrato para todos os modos e falhas de storage.
- **Phase 2 (Functional onboarding)**: cold-start ritual com pré-requisitos para triggers/entities/scope; documentado que `recall(path=...)` não cria regras nem extrai entidades (só via `curate op=set_trigger`); caminho end-to-end verificado; formato recomendado de entities (`kind/name`).
- **Phase 3 (Real utility measurement)**: `examples/utility_bench.rs` mede qualidade de decisão (não hit count) em perguntas exatas, paráfrases, evidência conflitante, escopos e evolução temporal; compara lexical/semantic/hybrid/path com latência e volume de candidatos; cobre ao menos dois domínios.
- **Phase 4 (Maintenance and operations policy)**: presets de host para decay/expire_old/consolidate/audit/checkpoint/GC documentados em `examples/host_scheduler.rs` e `docs/MCP.md`; semânticas de durabilidade/recuperação por backend (InMemory/FileStorage/TickvFile); medições de churn/compaction/cold-open em `BENCHMARKS.md`; snapshot auto permanece **opt-in por padrão** (`NEURAL_SGDB_INDEX_SNAPSHOT=off`) com auto-persist metrics-gated quando habilitado.
- **Phase 5 (Distribution)**: gaps de distribuição (tombstone/purge propagation, amnesiac-peer recovery, transport identity/authentication, partial topologies/prolonged partitions) documentados com restrições e pontos de extensão; mantido atrás de requisito explícito.

### Documentation

- Atualizados `docs/MCP.md`, `docs/PLAN.md`, `BENCHMARKS.md` com política de manutenção, backends/durabilidade e medições.
- Versões alinhadas: crate `1.5.5`, MCP contract `1.5.5`.

## [1.5.0] — 2026-10-29 (ativação por contexto + aprendizado por trajetória)

### Sensitive-memory host policy (ADR-0021) — 2026-10-29

O core permanece um SUBSTRATO de memória: não avalia conteúdo, não classifica
terceiro, não decide consentimento e não bloqueia recall por sensibilidade.
A política vive toda no host/connector (`VERSIONING.md` §Host connectors —
sem bump de crate por isso; o contrato MCP segue 1.5.0 e a superfície não muda):

- **Docs de limite visíveis**: `docs/sensitive-agent-memory.md` (o que o core
  faz/não faz e os casos em que o sistema é INSUFICIENTE sozinho — menores,
  contexto parental, saúde, educação, dado comportamental de terceiro) +
  `docs/adr/0021-agent-protective-policy-connector.md` + seção no README raiz
  e em `connectors/README.md`.
- **Metadado de política opcional no connector** (`MemoryConnector.store`):
  `memory_category`, `subject_type`, `requires_consent`, `retention_rule` —
  repassado pelo connector, nunca interpretado pelo core. O host filtra,
  expira e audita por categoria sem tocar no modelo do core.
- **Controle de recall sensível** (`RecallPolicy`): `only_own_scope`,
  `allow_cross_scope`, `block_sensitive_recall`, `vulnerable_context`,
  `warn_on_sensitive`; `auto_recall_context` aceita `recall_context` e avisa
  quando o host opera em contexto vulnerável. Escopo de fora é FILTRADO no
  host antes de virar contexto do prompt.
- **Rastreabilidade**: log leve quando a escrita é sobre terceiro/sensível
  (categoria ou `requires_consent=true`); `forget`/remoção de escopo é o hook
  de revogação de consentimento e fim de prazo de retenção.
- **Cenario de teste host-side**: `connectors/tests/test_contract.py`
  (`test_sensitive_policy_metadata_and_cross_scope_protection`) — escrita com
  categoria sensível, recall fora de escopo filtrado e aviso de contexto
  vulnerável. 5/5 verdes.

### Aderentes (pós-1.4.6 — revisão externa, commits d2e869d)

- **P1**: paridade FileStorage/TickvFile dos invariantes (delete + reopen/
  remount); `validate` §8 cobre `sys/rel/` estruturalmente (fantasma por
  design segue calado).
- **P2**: ensaio mesh de 3 nós (partição/duplicata/Stale/restart) com
  comparação de estado completo; limite honesto: restart-amnésico de AUTOR
  não suportado (Doc 04 §7).
- **8.3/P0**: matriz de rastreabilidade por subsistema + julgamento de
  aderência em `docs/implementation-status.md`.

Duas dores do agente que USA o DB (levantamento Ruflo): (1) o `recall` exigia
que EU escolhesse scope/entities mesmo quando o ARQUIVO EM FOCO já determinava
metade da decisão — o host sabe onde está o cursor e o DB não perguntava; (2) o
DESFECHO real de uma tarefa não voltava para o peso das memórias que eu usei —
acumular não é aprender. **Nenhuma mudança de formato:** NMD1 / MDM1 (v8) /
TKLV / AUD1 intocados. As regras de ativação são side-table DERIVADA
(`sys/trigger/`, valor `TRG1` — **não** é wire type) e o aprendizado por
trajetória é disciplina de uso de duas APIs que já existiam
(`remember_episodic` + `feedback`), documentada por ADR + exemplo determinista.

### Added

- **Trigger rules por caminho de arquivo (ADR-0020, `src/trigger.rs`)** —
  "em que arquivo o cursor está ⇒ quais namespaces ativar". Core:
  `set_trigger(pattern, namespaces)` / `forget_trigger` / `trigger_rules` /
  `triggers_for_path` / `namespaces_for_path` / `recall_for_path(path, k)`.
  Matching glob no core (`no_std`, zero-dep): `*` **não** atravessa `/`, `**`
  atravessa, `?` um char — nenhuma crate de regex. Identidade da regra = o
  **padrão** (regravar o mesmo padrão sobrescreve; key
  `sys/trigger/<fnv1a64(pattern):016x>`, largura fixa 16 hex — regra 4/ART).
  `namespaces` são strings de **entity**: o recall por caminho é o MESMO 1-hop
  de `recall_entities`, logo a MESMA escala de `dist` (o path novo não inventa
  uma terceira) e o null-scoping continua valendo — sem regra que case,
  `recall_for_path` devolve **vazio**, nunca o pool global.
  `trigger_rules()` ordena por padrão (ordem é contrato; o scan do storage vem
  na ordem do HASH e sem o sort o host ativaria em ordem diferente a cada
  execução). MCP: `curate op=set_trigger|forget_trigger|triggers` +
  `recall(path=)`.
- **Aprendizado por trajetória (ADR-0019, `examples/trajectory_learning.rs`)** —
  a convenção do HOST: `remember_episodic` guarda a trajetória **verbatim**
  (tarefa + desfecho, nunca resumida) e `feedback(key, positivo, amount)`
  re-pondera importance **e** confidence da memória que foi USADA. O exemplo
  mede o efeito na MESMA bateria determinística: Config A (hoarder, sem
  re-ponderação) fica em SR 50% em toda época; Config B (trajetória) paga o
  custo de exploração UMA vez e satura em 100%, acertando desde a PRIMEIRA
  tarefa na sessão seguinte. Auto-checks: contraste nos dois sentidos
  (vencedor sobe, perdedor desce abaixo do inicial), trilha verbatim contável
  por braço, e exploração como política do host (o core nunca explora sozinho).

### Changed

- MCP contract **1.4.6 → 1.5.0** (superfície aditiva: 3 ops de `curate` +
  `path=` no `recall`; nenhum alias novo, nenhum tool novo). O default do
  `recall` permanece **lexical** sem vetor (ADR-0008) — ativação por caminho é
  opt-in e exclusiva com `entities=`/`embedding=`/`mode=semantic|hybrid|causal`
  (recusa em voz alta em vez de ignorar o argumento).



Fix de um caminho de escrita que **mentia** para o consumidor: `remember` com
`author=system` em L4/L5. Nenhuma mudanca de formato (NMD1/MDM1/TKLV
intocados); o contrato MCP sobe porque os VALORES devolvidos pelo `remember`
mudaram de "vazio/eco" para o que foi gravado.

### Fixed — escrita operacional

- **`author=system` em L4/L5 perdia o TEXTO.** O handler montava o
  `MemoryDoc` com o texto e logo SOBRESCREVIA `payload` com os f32 do vetor —
  em L4/L5 o payload É o embedding — e nao gravava companion `/L2/`, que é de
  onde `Hit.text`, `text_of` e o índice lexical leem. A memória virava um
  vetor mudo: o recall semântico achava, o consumidor recebia `text=""`.
- **os metadados eram dropados em silêncio.** `scope`, `scope_dims`,
  `entities`, `content_type`, `model_id` e `index_key` nunca chegavam ao
  `finish_remember`: a memória ia para o escopo GLOBAL (vazava no recall
  global e desaparecia do `recall(scope=...)`), sem entidades (invisível ao
  1-hop), sem tipo declarado e sem os tokens da key no lexical. Pior: o
  `RememberOutcome` **ecoava** `content_type` — o consumidor não tinha como
  saber que a declaração sumiu.
- **o `storage_key` do outcome não era o canônico.** O handler devolvia
  `resolve_known_key(&key)`; para uma chave `sys/…` (que o próprio schema
  sugere como dado de sistema) isso responde a chave de SIDE-TABLE, e o
  consumidor que seguisse o outcome acertava um path vazio. Agora o outcome
  carrega `md/L{N}/<key>` — a chave do doc.
- **era guard ausente no caminho operacional.** `remember_semantic` recusava
  embedding de outra dim (o BQ trunca em silêncio, bughunt #11); o caminho
  operacional entrava direto no `put_operational`. A regra virou
  `Sgdb::check_era_dims`, chamada pelos DOIS caminhos.

### Added — escrita operacional

- **`Sgdb::remember_operational(layer, key, text, emb, opts)`**: escrita
  operacional com texto + metadados, devolvendo o que foi GRAVADO. Em L4/L5 o
  texto vai para o companion `/L2/` (o mesmo lugar que `remember_semantic`
  usa); `emb` em camada de payload-texto é recusado em voz alta. Continua sem
  tick do relógio — uma escrita de boot não cria duas autorias causais.

### Testes — escrita operacional

- lib: `remember_operational_l4_keeps_text_and_metadata` e
  `remember_operational_refuses_layer_and_era_mismatch` (texto, scope,
  entidades, type, lexical, null-scoping e as recusas).
- hot test (MCP), o mesmo caminho ponta a ponta: outcome com
  scope/entities/type/companion reais, hit tipado e verbatim, 1-hop,
  null-scoping, `index_key` e o era guard.

## [1.4.6] — 2026-10-10 (triagem do consumidor #2 + consolidação)

### Triagem do consumidor #2 (contrato MCP → 1.4.6; pins no mesmo commit)

Seis de sete alegações de uso real (6 papers / 86 memórias via MCP)
confirmadas e corrigidas; a sétima (default lexical) rejeitada por design
(ADR-0008). Pins no mesmo commit: `contract.json`, `serverInfo.version`,
`EXPECTED_CONTRACT` do conector, `docs/MCP.md`. Detalhe em
`docs/consumer-report-triage-2.md`.

- **P0 `supersede` atômico**: AMBAS as keys validadas ANTES de mutar (a ordem
  antiga marcava old e reportava sucesso sem sucessora — perda de conteúdo).
  Sucesso devolve `structuredContent {old,new,state}` (as keys, não o texto).
- **P0 key `md/`**: `validate_written` recusa key iniciada em `md/` (namespace
  que o servidor compõe; antes gravava `md/L3/md/L3/...`).
- **Verificabilidade**: `recall_entities`/`recall_temporal` com sentinela k+1
  (`truncated` + `nextCursor`), `structuredContent` SEMPRE,
  `format=json` → `[]` no vazio; `recall` ganha `truncated`; erros de
  mode/recall/rag com `structuredContent`.
- **`curate(op=hygiene)`** (nova, READ-ONLY) + `Sgdb::hygiene()` /
  `HygieneReport`: superseded sem sucessora, keys `md/` malformadas, entities
  órfãs, texto duplicado. REPORTA, não decide.

### Consolidação pós-revisão arquitetural externa (2026-10-09)

- **Fix 8.1 — `tie_margin` por instância**: o override era um `static` de
  processo e `set_tie_margin` de um banco alterava o ranking de todos os
  outros. Campo em `Sgdb` + teste de 2 instâncias (mutação provada).
  **Quebra de API lib ainda não-relançada: `set_tie_margin(&self)` →
  `(&mut self)`.** Superfície MCP intocada (sem bump de contrato por isso).
- **P1 — invariantes**: delete físico limpa relações/entidades/lexical e o
  `validate` segue limpo; export→import preserva `memory_id` e entidades
  (mutação provada contra aresta pendurada; `validate` §3 não cobre
  `sys/rel/` — o teste cobre).
- **P2 — convergência**: writes independentes particionados convergem a
  `MemoryRecord` byte-idêntico por key; duplicata em nível de record →
  `Duplicate`. Limite honesto em Doc 04 §7: **delete físico NÃO propaga**
  (rejoin re-adota a cópia do peer); estado/validade viajam.
- **P3 — isolamento**: sweep escopado nos 3 paths (semântico/lexical/
  entidades concordam na pertinência); `recall_weighted_full` documentado
  como pool GLOBAL (isolar antes de ponderar).

Gates do lote: lib **431** (+2 doc-tests), p2p **447**, no_std **364**,
integração **21**, goldens **4**, hot test **185/0**; clippy/rustdoc
`-D warnings`; `x86_64-unknown-none` + `wasm32` ok.

## [1.4.5] — 2026-10-05 (o gate do CI estava quebrado desde o 1.4.4)

Release de conserto. Nenhuma API nova: o que mudou foi um **gate que nunca
rodou** e três conclusoes que o repo carregava sem numero.

### Fixed

- **5 lints novos do clippy moderno travavam o gate (`-D warnings`)**:
  `needless_range_loop` no decode do `VectorClock` ([memory_doc.rs](src/memory_doc.rs),
  caminho quente do NMD1) e no anuncio de nos + 4 loops de teste em
  [crdt.rs](src/crdt.rs). Nao e bug — as transformacoes preservam offset, ordem
  e observabilidade (`enumerate` mantem o `i` das mensagens de assert), e as
  goldens NMD1/MDM1 v8/AUD1/TKLV passam, que e o gate desenhado para pegar
  exatamente um decode que muda um byte. Achados porque o toolchain da maquina
  foi recriado **3 meses mais novo** do que o da sessao anterior: o CI (stable)
  ja reprovava e ninguem tinha rodado.

- **`scripts/release-gate.sh` (novo)**: a matriz completa em UM comando local —
  clippy, lib (+ em serie), p2p, no_std, integracao, goldens, wire_fuzz,
  rustdoc, target `x86_64-unknown-none`, host crates, `wasm32` de verdade,
  conectores e hot test. Imprime o resumo de **todas** as quebras (nao para na
  primeira) e sai != 0 se alguma falhar; `SKIP_HOT=1` pula o hot test.
  Nasceu dos TRES gates do CI que estavam vermelhos e nunca tinham rodado —
  um gate que ninguem executa nao e gate, e "lembre-se de rodar" nao sobrevive
  a um release fechado.
- **O check do `nsgdb-wasm` dava confianca falsa**: a feature `wasm` (que e a
  razao da crate existir) nunca era compilada — o default dela e vazio. Agora
  o CI compila em `wasm32-unknown-unknown`, que e o que o crate promete. As
  deps (`wasm-bindgen`/`js-sys`/`web-sys`) sao **reservadas** de proposito
  (o esqueleto esta comentado em `src/lib.rs`); o comment no manifest diz isso,
  senao o aviso de `unused_dependencies` parece esquecimento.

- **O conector host estava pinado no contrato de 4 tools desde o 1.4.3**:
  `assert_contract` recusava o servidor **proprio** (`esperado [...4 tools],
  recebido [... decide]`) e os 4 testes de `connectors/` morriam no import
  (`Ran 0 tests`). Nao era bug do crate — era o host parando de acompanhar o
  contrato, invisivel porque nenhum gate rodava os testes do conector. Agora
  `EXPECTED_TOOLS` tem as 5 tools e ha um **pin de versao**
  (`EXPECTED_CONTRACT = 1.4.5`), que faz a proxima divergencia estourar em vez
  de virar "tool nova = erro".

- **O job de dependencia de ordem no CI NUNCA rodou.** Escrevi
  `cargo test --lib -- --shuffle` no Lote E e ele quebrava em **toda** execucao:
  `--shuffle` e instavel no libtest e exige `-Z unstable-options`, e o libtest
  pre-compilado do toolchain nao aceita nem em nightly (nem com
  `RUSTC_BOOTSTRAP=1`). Trocado por `cargo test --lib -- --test-threads=1`,
  que cobre a mesma classe — estado global vazado entre testes, que era
  exatamente o risco introduzido pelo seam `set_audit_hasher` (`AtomicU8`) — e
  roda no stable. Para ordem embaralhada de verdade o gate exige um toolchain
  nightly com libtest unstable de fato; fica escrito no `ci.yml` para o
  proximo nao "consertar" de volta.
  Licao: **um step de CI nao verificado e um gate falso** — falha barulhenta
  seria bom; aqui ele nem falhava em lugar nenhum, porque ninguem rodou.

### Documentacao corrigida (prosa que divergia do codigo)

- `BENCHMARKS.md` dizia que o teto do snapshot IDX1 (~7k writes) era bug
  conhecido e que a paginacao era "o proximo passo" — **ja era IDX2 desde o
  v1.2.0 (c)**. O `persist_index_snapshot` e o `bench_index_snapshot` se
  anunciavam como IDX1 enquanto escreviam IDX2.
- `docs/MCP.md` dizia **38** aliases; a tabela `ALIAS_SURFACE` pinada por teste
  tem **40**.

### Medido (Lote F, fechado)

- `bench_footprint` (novo): RSS @ 1k/10k/50k docs = 11,3 / 60,4 / 278,5 MB,
  custo por doc convergindo em **~5,7 KB** — total linear, gargalo no vetor em
  RAM. RSS sem dep nova (procfs / `GetProcessMemoryInfo`).
- **recall@5**: ADC-lite 35–40% a oversample 1, **89–93% a 16** — o recall e
  majoritariamente *pool de candidatos*, nao quantizacao. RaBitQ volta
  negativo com a escala do custo (0–6% a ~1343 µs/query, **50×** o ADC-lite);
  resultado ja pinado em `src/rabitq.rs`, agora com o numero.
- **open IDX2-vs-rebuild**: o fast-mount e **tambem linear** (~3,7 µs/doc
  contra ~10 do rebuild) — o 1,2x→1,6x e constante menor, nao tempo
  constante. O gap de "open ~1,6 s @ 100k" **segue aberto**.

### Conteudo herdado do 1.4.4 (ja commitado, documentado aqui)

- **Lote D**: `Sgdb::recall_causal` + `CausalHit` + `RecallPath::Causal` —
  o hit semantico acompanhado da linhagem que o produziu. MCP
  `recall(mode=causal)` + `causal_depth`.
- **B1**: `curate op=explain full=true` — `version_dag` + `audit_refs` +
  `authority` + `clock` numa resposta.

### Manutencao do banco nsgdb (pos-release, auditoria de 21 itens)

Auditoria completa pos-task confirmou que os 17 itens de codigo da sessao
estavam de fato fechados nos commits acima. Do banco real
(`.nsgdb/memory.db`, 93 docs) restavam problemas de ESTADO, reportados sem
acao (pendentes de decisao de contrato, candidatos ao 1.4.6): escopo padrao
`project/neural-sgdb` com 0 hits no recall default; **27 memorias globais
sem rota de recall** (classe ADR-0015 um nivel acima); eras de embedding
misturadas `[4, 256]` (`semantic_ready: false`, so lexical). O item
acionavel foi fechado: **duplicata `md/L3/mcp/1790975709980000` arquivada**
(via `forget`, precedendo o proprio banco — "historia preservada"),
parafraase da curadoria de `…535000`, que fica. Exemplo one-off de
manutencao: `examples/dedupe_l3_mcp.rs` (com guarda de conteudo — ABORT se
os textos divergirem de assunto). `src/rabitq.rs` (268 linhas, zero
call-sites, bench negativo pinado) mantido por decisao: resultado negativo
nao se apaga, se registra. **Item 21 fechado (2026-10-07):** o status dos
runs no runner GitHub Actions, que ninguem tinha lido (sem gh CLI), foi
lido via API publica — `e493d76`, `da57c5a` e `16c0c29` (pos-task) todos
SUCCESS no runner, incluindo os steps novos de conectores, host crates,
wasm32 e mcp-windows. A incognita era so observacao, nao execucao.

Gates: lib **423**, p2p **439**, no_std **356**, `wire_fuzz` (4), goldens (4),
`clippy -D warnings`, rustdoc `-D warnings`, `x86_64-unknown-none`, hot test
**177/0** (exit 0).

## [1.4.4] — 2026-10-02 (a lib inteira finalmente chega ao MCP)

O lote consumer-triage s413 (1.2.2) entregou nove APIs na **lib**. Nenhuma
chegou ao schema: o consumidor que só le `tools/list` nunca as viu. O
`index_key` estava literalmente `false` fixo no handler. Esta release fecha o
gap — e, ao fazê-lo, o hot test achou **dois bugs reais** de persistência.

### Novas APIs (lib)

- `Sgdb::set_authority(key, u8)` / `authority_of(key)` — MDM1 v8 no wire (o
  campo existia desde 1.2.2, sem setter p/ o host marcar HITL).
- `Sgdb::storage_capacity()` / `storage_used()` + seam `Storage::capacity_bytes()`
  e `used_bytes()` (default `None` = sem teto declarado) + `validate` §7.
- `Sgdb::recall_degraded_reason()` → `bq_unmounted` | `mixed_eras` | `None`.
- `audit::Hasher` + `set_audit_hasher()` + `sha256()` (`no_std`, zero-dep) — seam
  da hash-chain, **wire AUD1 intocado**. `Sha256Trunc` eleva a tamper-evidence;
  64 bits continua não sendo assinatura (ADR-0006).
- `audit::hash_with()` — a função pura (testável sem global).

### Mudança de contrato (MCP 1.4.3 → **1.4.4**)

- `remember` ganha `author` (`agent` default | `system`), `layer` (enum L0–L7,
  só com `author=system`) e `index_key` (opt-in, antes fixo em `false`).
- `curate` ganha as ops `forget_purge`, `audit_resolve`, `audit_trail`,
  `export_delta`, `set_authority`; `conflicts` ganha `open_only` e `limit`.
- **Todo erro do core carrega código machine-readable** (`error.code`:
  `storage` | `corrupt` | `key_rejected` | `not_found`, com `retryable`), e os
  erros JSON-RPC carregam `data.code` (`invalid_params`, `unknown_tool`, …).
  `code`/`message` seguem intactos — o código ADICIONA, não substitui.
- `health` ganha `recall_degraded`; `health(view=validate)` ganha
  `capacity_bytes`/`used_bytes`.

### Fixed (achados pelo hot test, não por leitura)

- **Side-table órfãa através restart**: `sys/meta/` de um doc do tier RAM
  (L0/L1 antes do `checkpoint_l0l1`) ia para o storage enquanto o doc ficava em
  RAM — no restart a meta sobrevivia órfã e o `validate` acusava "side-table
  targets missing doc" para uma escrita legítima. Rega nova e única:
  *side-table persistente implica doc persistente* (`materialize_ram_doc`).
  A mesma regra vivia duplicada (`ensure_meta` olhava o RAM, `validate` não) —
  regra copiada em N lugares diverge; a N-ésima foi o `validate`.
- **`audit_for_key` perdia a trilha da memória apagada**: filtrava por storage key
  exata, e depois do purge o doc já não existe — devolvia "nenhum elo" justo
  quando a evidência importava. Passa a casar pela key crua do host.

### Processo

- **Erro meu de edição de arquivo, com lição**: duas edições por índice (sem
  `assert`) duplicaram 11 mil linhas do `sgdb.rs` e apagaram as structs do
  `audit.rs`. Regra: **toda substituição por string exige `assert alvo in texto`
  antes de escrever**; nada de fatiar por índice (o arquivo é CRLF).
- **O golden AUD1 pegou um off-by-one meu** (esqueci o byte de versão no offset
  4) — exatamente o que ele existe para pegar.
- **A paridade do FNV pegou a prima errada**: escrevi `0x1000_0000_01b3` (um zero a
  mais) e o hash "funcionava" sem erro visível; so a comparação byte-a-byte
  com `tickv::fnv1a64` denunciou — teria invalidado toda chain gravada.
- **Teste que muta global vai para binário separado** (`tests/audit_hasher_seam.rs`):
  `set_audit_hasher` é um `AtomicU8`, e um teste de lib que o mutasse correria em
  paralelo com os testes da chain.
- Gate `no_std` quebrado de novo (recorrência v1.1.15/v1.2.1): teste novo com
  `std::fs` precisa de `#[cfg(all(test, feature = "file-storage"))]`.

### Complemento pós-release (mesma 1.4.4) — `explain full`, recall causal, Lote F

- **`Sgdb::recall_causal(emb, k, max_ancestry)` + `CausalHit`** (Lote D): o hit
  semântico **acompanhado da linhagem que o produziu** (`Sgdb::lineage`, do mais
  novo ao mais antigo). Responde a pergunta que o recall puro não responde —
  "por que o DB acredita nisso?" — e `ancestry.len() > 1` diz que a memória
  corrente é resultado de revisões, com a trilha auditável delas.
  `RecallPath::Causal` novo; `dist` mantém a **escala do semântico** (cosseno),
  porque o que muda é o conteúdo do hit, não a métrica.
- **MCP: `recall(mode=causal)` + `causal_depth`** (default 4). O filtro de scope
  continua vindo do `recall_for_mcp` — o `recall_causal` do core não filtra, e
  null-scoping é doutrina, não opção. `format=json` acrescenta `ancestry[]`
  (`version_id`/`created_tick`/`source`/`storage_key`); em prosa a trilha entra
  indentada sob o hit com `↳`.



- **`curate op=explain` aceita `full=true`** (ISSUE 22): compõe numa resposta
  só o que já existia em quatro lugares — `version_dag` (a cadeia de versões via
  `VectorClock::entries()`), `audit_refs` (os elos da chain que tocam a memória,
  via `audit_for_key`), `authority` (MDM1 v8) e o `clock` causal. Sem `full`,
  o comportamento é byte-idêntico ao anterior (default = aditivo, sem
  quebrar consumidor). O gain real é de LATÊNCIA: uma pergunta que exigia 4
  `curate` calls agora custa 1.
- **Lote F — as três medições que faltavam, agora com número:**
  - `examples/bench_footprint.rs` (novo, `BENCH_N`): curva de RSS do processo
    @ 1k/10k/50k docs = 11,3 / 60,4 / 278,5 MB. O **custo por doc converge**
    em ~5,7 KB (a 256-dim), então o total é linear e o gargalo é o vetor em
    RAM, não o índice derivado. RSS lido sem dep nova (`/proc/self/statm` /
    `GetProcessMemoryInfo`).
  - **recall@5 pós-RaBitQ**: ADC-lite entrega 35–40% a 1× de oversample mas
    **89–93% a 16×** — o recall é majoritariamente problema de *pool de
    candidatos*, não de quantização (é o que o `recall_adaptive` paga caro para
    resolver). RaBitQ confirma 0–6% de overlap a ~1343 µs/query (**50×** a
    latência do ADC-lite): resultado negativo já pinado em `src/rabitq.rs`,
    agora com a escala do custo medida.
  - **open IDX2-vs-rebuild**: o fast-mount é **também linear** (≈3,7 µs/doc
    contra ≈10 µs/doc do rebuild). O speedup 1,2x→1,6x é constante menor, não
    tempo constante — o gap de "open ~1,6 s @ 100k" **continua aberto** e só o
    snapshot de ART/BQ + delta o fecharia.

### Documentação corrigida (prosa que divergia do código)

- O BENCHMARKS.md ainda dizia que o teto do snapshot IDX1 (~7k writes) era um
  bug conhecido e que a paginação era "o próximo passo" — **já era IDX2 desde o
  v1.2.0 (c)**. Bullet corrigido; o bench e o `persist_index_snapshot` se
  anunciavam como IDX1 e escrevem IDX2.

### Infra

- CI ganha três jobs: `wire_fuzz` (o fuzz existia no src e nunca rodava no CI),
  `cargo test --lib -- --shuffle` (a suíte passa por acidente dependente da ordem)
  e o gate de goldens.
- Goldens novos: **MDM1 v8** (`authority` como último byte) e **AUD1** (ordem de
  campos da chain). Já havia NMD1 e TKLV.

### Gates

- Matriz **422** (lib) / **438** (p2p) / **355** (`no_std`), clippy `-D warnings`,
  rustdoc `-D warnings`, `x86_64-unknown-none`, hot test **170/0** (12 novas
  asserções: fases 6f e 7e + guard "anunciado == servido" estendido ao enum do
  `curate op` e aos args do `remember`).
- NMD1/TKLV/AUD1 byte-identicalos; MDM1 v8 é o único bump (migração explícita).

## [1.4.3] — 2026-10-02 (honestidade do decide + TTL honrado no open)

Contrato MCP **1.4.3** (PATCH: dois comportamentos de servidor corrigidos).

- **`decide(evidence_sufficient)` com 0 hits → `sufficient:false`** (era `true`
  por `boundary_decisive` vacuous — decidir no vácuo era má-contrato; a Eq.21
  `s_d ≥ θ` exige evidência). Fix: `!hits.is_empty()` na conjunção. Regressão
  no hot test (0 hits → `sufficient:false`, `hits:0`).
- **TTL é promessa explícita → honrada no OPEN da sessão**: `expire_ttl(now)`
  roda no `open` do mcp_server (uma vez por sessão, determinístico por relógio —
  o DB não decide, apenas cumpre o `expires_at`). A consulta pós-open já
  reflete a expiração. Mesmo nos helpers `open_session` de `agent_protocol.rs`
  e `memory_arena_eval.rs`. Regressão no hot test: TTL vencido some após o
  restart do processo. Doutrina regra 9 atualizada.
- `scripts/claw-sandbox.ps1`: cobre os dois lados do contrato (TTL futuro
  visível; vencido some no open) + decide com `ask`. **25/25**.
- Gates: hot **158/0**; lib/p2p/no_std/clippy verdes.

## [1.4.2] — 2026-10-02 (bugfix set_ttl achado pelo claw sandbox)

Contrato MCP **1.4.2** (PATCH: comportamento do op `set_ttl` corrigido).

- **BUGFIX (achado "using the DB for real")**: o handler MCP `curate(op=set_ttl)`
  lia `args["seq"]`/`args["now"]` (herança do `rollback_to`) e IGNORAVA
  `expires_at` — um claw que passasse o argumento natural `expires_at` setava
  TTL=0 silenciosamente (no-op). Agora honra `expires_at` absoluto (ms), com
  fallback `now` (expirar imediatamente); `seq` removido. Regressão no hot
  test: set_ttl→expire_ttl em duas janelas (154/0).
- **`scripts/claw-sandbox.ps1`**: sandbox host-side de um app "claw"
  (openclaw-style) contra a superfície MCP — onboarding (nsgdb://session),
  write escopado+entidades, recall exato/paráfrase/entities, decide
  (`ask` obrigatório), multi-tenant isolation, null-scoping, TTL+expire_ttl,
  supersede DAG, auditoria, curadoria, reopen. **25/25**. Achados:
  (1) `decide` exige `ask` por question (erro -32602 acionável lista as
  válidas); (2) recall active-only filtra por STATE, não TTL — o host roda
  `expire_ttl`/`expire_old` (DB informa via health(view=staleness), nunca
  auto-forget); (3) `if_exists=supersede` é DAG (a versão antiga permanece
  Active no historical — `tensions.superseded` é state-based, lista vazia);
  (4) `decide(evidence_sufficient)` com 0 hits retorna `sufficient:true`
  (a suficiência mede a fronteira do top-k, não a presença de evidência).

## [1.4.1] — 2026-10-02 (F4 probe — o host "sabe o que fazer"?)

Exemplo + docs (PATCH; sem mudança de API). Contrato MCP **1.4.1** (build marker).

- **`examples/self_policy_probe.rs`** (F4): sonda determinística B0 (verbos
  passivos) vs B1 (verbos + sinais do DB) em 3 tarefas de gestão
  (supersede/consolidate/expire). **MEDIDO: B1 SR 3/3 sPS 2.25 vs B0 SR 0/3
  sPS 0.50 → AFFORDANCE GO.** Combinado com `memory_arena_eval` (naive 0/3 vs
  protocolo 3/3): o DB TEM o que o host precisa para se auto-gerir, mas a
  COMPETÊNCIA (saber usar) exige ENSINO (doutrina) → **autonomia fica no
  host; o DB expõe verbos+sinais**.
- `docs/research-2026-10.md`: achado #4 (auto-evolutiva) atualizado com o
  resultado medido.
- Gates: lib **412+2** / p2p **428** / no_std **349+2** / multi_agent **21** /
  exemplo **14** / hot test **150/0**.

## [1.4.0] — 2026-10-02 (F1+F2 GO — memória relacional + proveniência)

GO/NOGO medido no `examples/bench_graph.rs` (corpus determinístico,
`docs/benchmark-hygiene.md`): **F2 GO** (recall@3 multi-hop 0.000→0.750–1.000,
12× mais rápido que o baseline), **F1v2 GO** (MRR saliência 0.000→0.467),
**JUNTOS GO** (complementares). Contrato MCP → **1.4.0** (marca a build; a
superfície MCP não muda — só o vocabulário `path` ganha `graph`).

- **`Sgdb::recall_graph(entity_label, hops, k)`** (F2 no core): BFS multi-hop a
  partir do nó cuja entidade casa, seguindo `related_to` (L6), active-only,
  ordenado por profundidade asc. `path=graph`, `dist` = profundidade
  normalizada. `RecallPath` ganhou `Graph`.
- **`Sgdb::recall_provenance_tiebreak(query, k, w, trust, now)`** (F1v2 no
  core): 2 estágios — agrupa por proximidade semântica (tie-margin) e, DENTRO
  do grupo, ranqueia por penalidade de proveniência `w_imp·(1−imp) +
  w_conf·(1−conf) + w_src·(1−trust[source])`. Desempate, não re-ponderação
  global (o `recall_weighted_full` default fica intacto).
- **Testes**: lib `recall_graph_multi_hop_finds_distant_fact`; integração
  `graph_and_provenance_tiebreak_across_agents` (fontes 1/2 + trust).
- **`docs/research-2026-10.md`**: achado da pesquisa (MAGMA/SAGE/LGM/MemCodex/
  FluctlightDB/MemDelta) mapeado área↔nsgdb.
- Gates: lib **412+2** / p2p **428** / no_std **349** / multi_agent **21** /
  exemplo **14** / hot test **150/0**.

## [1.3.3] — 2026-10-02 (F5: higiene de avaliação)

Contrato MCP → **1.3.3** (marca a build; sem mudança de superfície).

- **`docs/benchmark-hygiene.md`** (F5): regras de medição — pinar `model_id`+dim
  em todo bench, fixar embedding entre comparações, estratificar por modelo,
  reportar custo de escrita (`metrics.memory_writes`). Números medidos do
  MemDelta (2606.29914): trocar SÓ o embedding = **+6.2pp** (p=0.004);
  verbatim RAG ≈ full-context (p=0.34); memória auto-gravada 42% < retrieval 47%.
- **`examples/bench.rs`**: cabeçalho imprime `embedding-model: none (synthetic)`
  — o recall@5 mede QUANTIZAÇÃO, nunca inferir qualidade de modelo real.
- Gates: lib **411+2** / p2p **427** / no_std **348** / multi_agent **20** /
  exemplo **14** / hot test **150/0**.

## [1.3.2] — 2026-10-01 (embedding via B — provisionamento in-process)

Embedding LOCAL (via B, multilíngue) sem fugir das premissas: core zero-dep/
no_std intactos, core nunca gera vetor (ADR-0002/0008), mesmo-modelo na
escrita e busca (ADR-0007). Contrato MCP → **1.3.2** (o `remember` passa a
auto-declarar `model_id` do embedder de host ativo).

- **`crates/nsgdb-embed`**: `MULTILINGUAL_MODEL_ID =
  "paraphrase-multilingual-MiniLM-L12-v2-384"`, `MULTILINGUAL_DIM = 384`,
  `model_id_for(label)` (rótulos `candle|multilingual|onnx|local` → o model_id;
  `demo` → `demo-256`); doc do corpo candle + o bloqueio de toolchain
  (`dlltool` no Windows GNU) verificado. Teste: contrato model_id/dim/fallback.
- **MCP**: `remember_one` preenche `model_id` automaticamente quando há
  embedder de host real (`embedder_model_id_for` — espelho do crate host);
  `era_report` passa a ver a era correta. Teste do mapeamento no exemplo.
- **`scripts/install-embedding.ps1`** (novo): pergunta se quer instalar
  embedding local; checa deps (toolchain/rede/modelo/admin); instala modelo HF
  → toolchain (winget/choco mingw, admin+rede) → `cargo build --features
  candle`; adequa o host (`NEURAL_SGDB_EMBEDDER` no `mcp-server.ps1` +
  `.opencode/opencode.json` + `.cursor/mcp.json`, idempotente); smoke do crate
  host; fail HONESTO com exit code (3/4/5) — nunca quebra em silêncio.
  `-CheckOnly` para CI/offline (validado: reporta dlltool ausente).
- **Docs**: doutrina + `docs/MCP.md` com a cadeia de fallback (A caller
  `embedding=` → B in-process → lexical; sem via C).
- Gates: lib **411+2** / p2p **427** / no_std **348** / multi_agent **20** /
  exemplo **14** / hot test **150/0**; crate host **4+1**.

## [1.3.1] — 2026-10-01 (fix DX: fim do `///x` nas superfícies restantes)

Correção da P0.3: a opacidade do escopo NÃO tinha sido eliminada por inteiro —
`health.scope_labels` fora corrigido, mas `tensions.unseen_scopes`,
`cold_start.unseen_scopes` e `recall_empty_hint` ainda usavam
`scope_distribution()` (que FUNDE legacy+dims) e exibiam `///release-v1.1.24`.
Contrato MCP → **1.3.1** (valor visível muda + campos novos):

- **`ScopeDims::display()`** — rótulo legível só das dims preenchidas
  (`run=release-v1.1.24`, `user=nsgdb/release+run=adr`); `label()` canônico
  intocado (chave de agrupamento).
- **`ScopeDimDescriptor.display`** — exposto no `health.scope_dim_labels`,
  `tensions.unseen_scope_dims` e `session.scopes_to_probe_dims`.
- **`tensions.unseen_scopes` = SÓ legacy** (sem `///x`); dims vão em
  **`unseen_scope_dims`** estruturado `{label,display,user,agent,app,run,count}`.
- **`recall_empty_hint`** lista legacy + `display()` (nunca `///x`).
- Testes: `scope_dims_display_renders_only_filled_dims`; atualizado
  `scope_dim_descriptors_are_structured_not_opaque` (assert `display`).
- **Nova suíte de integração `tests/multi_agent.rs` (20 cenários)**: o nsgdb
  testado COMO SE várias IAs dividissem o mesmo banco — isolamento por escopo
  legado e dims, entidades 1-hop, fato compartilhado × privado, supersede entre
  agentes, fork/merge `promote_run` (Ours/Theirs/Fail), sessões intercaladas
  (backend compartilhado Arc/Mutex), modos lexical/semântico/RRF por agente,
  validade temporal, feedback, ledger de ausências, TTL/GC, auditoria+rollback,
  `scope_dim_descriptors`/`scope_issues`, timeline, snapshot de sessão,
  doutrina escopada. Roda também no gate `--no-default-features`.
- Gates: lib **411+2** / p2p **427+1** / no_std **348+1** / multi_agent **20**;
  hot test **150/0**.

## [1.3.0] — 2026-10-01 (DX release: dores do usuário-IA)

Fecha as maiores dores de um consumidor-IA (memória semântica dormente,
superfície inchada, escopo ilegível, doc drift). Aditivo; contrato MCP → **1.3.0**.

### P0.1 — semântico ligado com embedder real
- `resolve_retrieval_mode` (MCP): default quando `mode` é omitido = `semantic`
  se o caller passou `embedding`; **`hybrid` (RRF) se há embedder de host REAL**
  (≠ `demo`/`none`); senão `lexical` (ADR-0008). `demo` NÃO eleva o default
  (não é semântico).
- `health` ganha `semantic_ready: bool` e `retrieval_default`; `nsgdb://session`
  idem. Erro de `mode=semantic|hybrid` cita TODAS as rotas de vetor.
- Novo `embedder_effective`: `NEURAL_SGDB_EMBEDDER=local` sem host plugado não
  eleva o default (evita hybrid sem vetor).

### P0.3 — escopo legível e auditável
- `HealthReport.scope_labels` volta a ser **só legacy** (alcançável por
  `scope=`); novo `HealthReport.scope_dim_labels: Vec<ScopeDimDescriptor>` com
  `user/agent/app/run` REAIS (fim do label `///run` opaco no `health`).
- `Sgdb::scope_dim_descriptors()` (campos reais, não reparse do label) e
  `Sgdb::scope_issues()` (segmento vazio `//` etc.) — report-only, ADD-only.
- `health(view=tensions)` publica `scope_issues`; o cold-start usa os
  descritores estruturados no `scopes_to_probe_dims`.

### P0.2 — superfície classificada + contrato publicado
- `ALIAS_SURFACE` (40) classificada em `CORE_ALIASES` (20, estáveis) e
  `DEPRECATED_ALIASES` (20, janela de 2 releases) — nada removido.
- Novo `contract.json` (raiz), pinado pelo teste `contract_json_is_pinned` e
  servido em `nsgdb://contract`; o erro de tool desconhecida carrega
  `stable_aliases`/`deprecated_aliases`/`contract`.

### P1.1 — gate de documentação
- `scripts/docs-version-gate.sh` + step no CI: falha se a versão ANTERIOR
  aparecer em docs vivos (a lição v1.1.23 vira gate). Docs vivos → 1.3.0.

### P1.2 — cold-start acionável
- `nsgdb://session.cold_start.next_actions`: o que fazer AGORA (sondar escopos,
  habilitar semântico, gather-then-write). Doutrina (`docs/doctrine.md`) ganha
  TL;DR e corrige "4 tools" → 5.

### P1.3 / P2.2 — honestidade e política
- `docs/negative-results.md`: RaBitQ, delta BQ, post-RRF scoring — medidos e
  rejeitados, com o artefato que reproduz.
- `VERSIONING.md` §MCP contract deprecation policy (contract.json + 2 janelas).

### Testes
- Core: `scope_dim_descriptors_are_structured_not_opaque`,
  `scope_issues_flags_empty_segments`.
- Exemplo: `adr0008_recall_default_is_lexical` (hybrid com embedder real, demo
  não eleva), `contract_json_is_pinned`, `alias_surface_is_consistent` (partição
  CORE/DEPRECATED == superfície), tool count 5.

## [1.2.2] — 2026-09-29 (lote consumer-triage s413)

### Novas APIs
- `Sgdb::put_operational(doc)` — escrita OPERACIONAL de sistema: indexa sem
  tickar o relógio (sem inflação causal por overwrite de boot).
- `Sgdb::forget_purge(key, reason) -> ForgetOutcome` — forget purgativo
  canônico: tombstone → delete físico → elo `AUDIT_OP_FORGET`.
- `Sgdb::audit_resolve(conflict_id, winner_vid, ts, reason) -> seq` —
  decisão HITL de conflito na hash-chain (`AUDIT_OP_RESOLVE`, op=3).
- `Sgdb::audit_entries(since_seq, limit)` / `Sgdb::audit_for_key(sk)` —
  leitura da trilha sem full-scan do consumidor.
- `Sgdb::conflicts_open()` / `Sgdb::conflicts_count_open()`.
- `Sgdb::count_prefix(prefix)` — contagem sem materializar.
- `RememberOptions::index_key: bool` — tokens da KEY no lexical (opt-in).
- `VectorClock::is_vacuous()` / `is_zero_at(node)`; `Default` agora é
  canônico (= `new()`, slots 0xFF).
- `MemoryLayer::from_label("L4" | "L4Semantic")`.
- `SgdbError::code() -> ErrorCode` (`storage|corrupt|key_rejected|not_found`,
  `#[non_exhaustive]`).

### Mudanças de contrato
- `AUD1` aceita op=3 (RESOLVE); decoders antigos rejeitam — atualizar junto.
- Log do fast-mount mudou de "BQ vazio até rebuild" para "BQ restaurado do
  snapshot" (a frase era falsa desde o IDX2; consumers que parseiam stderr
  do exemplo devem saber).

### Deprecated
- (nada ainda; `Sgdb::put` p/ writes operacionais será marcado quando o
  `put_operational` estiver na superfície MCP)

## [1.2.1] — 2026-09-25 (fork/merge de memória — seekdb item 1)

### Fixed (fechamento do release)
- Gate no_std restaurado: `bench_tickv_buffered` e `mcp_server` agora
  têm `[[example]]` com `required-features = ["file-storage"]` (o novo
  exemplo sem entrada reativou o bug do v1.1.15; o mcp_server estava
  latente). Docs de arquitetura atualizados de 1.2.0 → 1.2.1.
  Matriz re-verificada 370+1 / 416+1 / 307+1.

- **`Sgdb::promote_run(filter, base_dims, strategy)`** (`src/harness.rs`,
  ADR-0010 + seekdb-analysis item 1): PROMOVE as memórias ATIVAS de um
  run (sandbox) para o escopo base — o MERGE do fork/merge de memória que
  o seekdb (OceanBase) traz como feature-assinatura (FORK DATABASE /
  MERGE TABLE / DROP). ~80% já existia (scopes/dims + commit_run + DAG);
  faltava o merge. Regras: key nova no base → escreve (re-escopada, run
  vazio); texto igual → dedup sem version bump; texto diferente →
  estratégia do host (`MergeStrategy::Fail` recusa em voz alta / `Ours`
  run vence com overwrite preservando memory_id / `Theirs` base vence e
  a memória fica no run, listada em `conflicts_kept`). ADD-only
  preservada; o core reporta, nunca decide. Convenção de identidade:
  keys do run derivam da base por prefixo `<run>/` (`base_key_of`
  reverte). Companion L2 copiado para primários L4/L5. 6 testes de lib
  (incl. guarda de episódicos /ts/ fora do merge e guardas de
  global/base-global).
- **MCP `curate op=promote_run`** (superfície anunciada == servida): o
  schema anuncia `merge_strategy` (`fail|ours|theirs`) + `base_user/`
  `base_agent`/`base_app` + alias `promote_run` na `ALIAS_SURFACE` (40).
- **`remember` aceita `key=` explícita opt-in** — o host nomeia a memória
  (ex.: prefixo do sandbox run); default segue gerando `mcp/…`. O handler
  single delega ao MESMO `remember_one` do batch (regra copiada divergia
  — a lição v1.1.25 de novo).
- **`Storage: Send`** (`src/storage.rs`): o trait agora exige `Send` —
  exigido por `Arc<Mutex<Sgdb>>` no bench concorrente; semântica
  inalterada.
- **Delete O(1) — três índices reversos** (achado do
  `bench_delete_cost`): `engine::delete` varria TRÊS índices inteiros por
  delete (`clock_index`, `entity_index`, `id_to_sk`) — 0,31→1,86
  ms/delete com N=5k→20k (linear, ~240× o write). Trocados por
  `sk_clocks` (sk → clock entries), `remove_entities_exact` (usa as
  entidades da PRÓPRIA meta, já lida no delete) e `sk_ids` (sk → ids;
  overwrites podem ter >1 id). 30k deletes @ 60k docs: **265 s → 43 s
  (~6×)**. Teste de invariante/mutação
  `delete_is_o1_via_reverse_clock_index`; anti-entropy
  (`keys_for_clock`) intocado; rebuild limpa os reversos.
- **`impl Storage for Box<dyn Storage>`** — forward impl p/ hosts que
  escolhem o backend em runtime (o MCP com TickvFile buffered).
- **TickvFile buffered opt-in no MCP** — `NEURAL_SGDB_TICKV_BUFFERED=1`
  + db com extensão `.tk`/`.tickv` = `TickvFile::open_buffered` (handle
  persistente, ~23× no write); default (`.db` = FileStorage) inalterado.
- **`bench_concurrent` instrumentado (passo 0)** — separa lock-wait vs
  op-time: o tail P99 é OP-TIME (lock-wait P99 ~0,2 µs) — a fila do
  Mutex é desprezível; o remédio é encurtar o próprio op, não refactor
  de lock.
- **Gap 0 medido** (`examples/bench_concurrent.rs`, Gap 0 do
  seekdb-analysis): P50 sub-ms nas duas fases, mas **P99 NÃO é flat**
  (Mutex global + flush TKLV). Ver BENCHMARKS.md.
- Contrato MCP → **1.2.1**; hot test **150/0**; matriz
  **370+1 / 416+1 / 307+1**.

## [1.2.0] — 2026-09-25 (agentic write path + fast-mount sem teto)

- **Batch write (`memories[]`)**: `remember` aceita até 64 memórias num
  round trip; cada item herda scope/dims/entities/type do topo com override.
  Helper `remember_one` fatora a lógica single — batch reusa, sem duplicação.
- **Dedup guard (`if_exists=add|reinforce|supersede|reject`)**: probe de
  equivalência por 1-hop de entidades (ou tokens + texto igual sem
  entidades). Default `add` — a doutrina ADD-only fica intacta; `supersede`
  usa a API oficial (DAG causal), não `set_state` cru.
- **decide inline**: as respostas tipadas agora TAMBÉM no `content[0].text`
  (JSON na 2ª linha) — o consumidor que lê só o text não perde o payload.
- **Preview de payload**: `recall` aceita `max_payload_bytes` (opt-in,
  default full) — corta o text de cada hit em N bytes com marca `…`.
- **Stale candidates (REPORT)**: `health(view=tensions)` lista pares de
  memórias ativas com mesma entidade + jaccard ≥ 0.7 (teto 20). O host
  decide: desatualização ou conteúdo distinto — o core nunca decide.
- **`Sgdb::text_of(key)`**: texto do L3 direto, do L4/L5 via companion
  `/L2/` (o report não faz N consultas de recall).
- **IDX2 — snapshot paginado (c)**: o teto MAX_VLEN (1 MiB, ~7k writes)
  sai. Header de 32B em `sys/idx/snapshot` (magic+fp+total/chunk/parts,
  coerência validada) + chunks de 256 KiB em `sys/idx/snapshot/p/%04x`
  (largura fixa — regra ART prefix-key). Blob IDX1 intocado; mount junta
  os chunks e qualquer chunk faltando/truncado → rebuild. Teto novo: 16 MiB.
- **Auto-persist metrics-gated (d, ADR-0009 §5 completo)**: política ≠ off
  persiste o snapshot quando os writes desde o último persist atingem
  `MAX(8, open_rebuild_ms_last)` — open barato não paga persist por put;
  open caro persiste proporcional ao custo do próximo restart. Falha é
  log-only (o rebuild de fallback é a garantia).
- Hot test: fases 7c (batch/dedup/decide) + 7d (preview/stale) — **146/0**.
- Matriz: **362+1 / 408+1 / 300+1**; gates clippy/doc/bare-metal verdes.

## [1.1.29] — 2026-09-25 (fast-mount IDX1, ADR-0009 §3)

- **Fast-mount do índice derivado (IDX1)**: novo wire type (10º do fuzz
  harness) em `src/idx_snapshot.rs` — snapshot do estado derivado (art_keys
  sem ids — NEXT_ID é de processo, entity_index, indexed_dims,
  corpus_counts — somas f64 FORA, não-associativas — e são recomputadas no
  mount; bug do hot test: corpus_sums vazio → drift fantasma no `validate`),
  `bq_entries` (sk→bitvec, pareado por storage key) e lexical COMPLETO
  (postings/doc_len/n_docs), com `fingerprint` como oráculo do mount.
  `Sgdb::open_with_snapshot(node_id, backend)` monta SEM ler docs; qualquer
  divergência/corrupção/ausência → full rebuild (mesma garantia). `open()`
  default inalterado.
- **MCP seam**: `NEURAL_SGDB_INDEX_SNAPSHOT=off|auto|always` (default off);
  auto/always → `open_with_snapshot`; persist do snapshot no
  `curate op=audit_checkpoint` ("+ snapshot idx persistido" na resposta).
- **Bench** (`examples/bench_index_snapshot.rs`, BENCHMARKS.md §Fast-mount
  IDX1): ~1.2×@800 docs, ~1.5×@8k (102–109 ms → 65–75 ms); persist do idx
  12–14 ms @ 8k docs. Teto MAX_VLEN (1 MiB): ~7k writes estouram o snapshot
  único — paginação é próximo passo se houver demanda.
- **RaBitQ A/B: REJEITADO nos dois critérios** (`src/rabitq.rs` mantido como
  registro; `examples/bench_rabitq_ab.rs` reproduzível): clusters densos
  −13..−17 pp recall@5 vs ADC-lite em todos os oversamples; custo ~25–45×
  pior (~1.3 ms vs 27–60 µs/query). ADC-lite permanece o caminho oficial.
- **ADR-0018**: budget allocation per view (Jev-Mem Eq. 13–14) DEFERRED —
  reativação só com multi-hop real + evidência medida.
- **Auditoria dos projetos base** (ROADMAP): tickv = port byte-exato do
  TickvLite (nada a portar); noproto congelado 0.9.x (NMD1 é layout próprio);
  art 2025–26 ataca concorrência/NVM que não temos. Todos 💤.
- Hot test: fase 9b (fast-mount IDX1) — **139/0**.

## [1.1.28] — 2026-09-23 (linguagem de máquina, ADR-0017)

- **Vocabulário ÚNICO prosa/JSON**: `state_label`/`path_label`/`layer_label`
  tabelas únicas em `ctype.rs`; o `{:?}` do Rust SAIU do wire (D1/D8). Prosa
  agora diz `state=active`/`path=lexical`/`type=text` — idêntico ao JSON.
- **`dist: null` no lexical** (D2): campo distância constante 0.0 enganava.
- **Tool `decide` (5º tool listado)** — 𝒥(S,𝒬) do Jev-Mem: N perguntas com
  espaços fechados → respostas tipadas em 1 round trip (suficiência de
  evidência, relação temporal, vigência, relevância de candidatos).
- **`recall_candidates`** (Movimento 3, Eq. 8/23): prefetch com sinais
  DECOMPOSTOS (`sim_vec`, `lex_overlap`, `shared_entities`, `recency`, `rrf`).
- **validate com gêmeo tipado** (D3): `structuredContent{healthy,issues[]}`.
- **k=0 é erro tipado** (D6).
- **D4/D5 fechados**: onboarding e cold_start.steps viram `{step,text}`
  tipados (ordinal fora da string); `unseen_scopes` virou tupla
  `{label,count}` (não mais `"scope(count)"` achatada).
- **D9 — calibração exposta**: `set_tie_margin(Some(m))/tie_margin_of()` —
  a margem de empate do state-first deixou de ser constante interna; o host
  calibra ao próprio corpus (`None` = default 50; `0` = state-first só em
  score exato). Teste prova que a calibração muda o ranking.
  Matrix **347+1 / 393+1 / 291+1**; hot test **135/0** (+16 asserções);
  contrato MCP → **1.1.28**.
- **v1.1.28.1 — gaps do Jev-Mem fechados**: `temporal_relation` com o
  vocabulário COMPLETO de 7 valores (before/after/same_time por timestamp;
  during/contains/overlaps por janelas de validade bi-temporal; aceita
  `a_key/b_key` e resolve `created_tick` via `created_tick_of`); stop de
  `evidence_sufficient` ENRIQUECIDO com `c_d` (contradições não-resolvidas
  de `conflicts()`) e `m_d` (`required_keys` ausentes) — Eq. 21 completa.
  Os 4 gaps de `docs/jev-mem-adoption.md` estão fechados (P2 segue
  deliberadamente registrado).

## [1.1.27] — 2026-09-23 (scores de tipo sobrepostos, ADR-0016)

- **`TypeScores` (ADR-0016)**: os quatro eixos do Jev-Mem (arXiv 2609.23986) —
  episódico/semântico/procedural/preferência — derivados **na leitura** de
  `layer` + `entities`, nunca persistidos (NMD1/MDM1 intocados). Sobrepostos,
  não exclusivos: L3 pontua episodic=0.7 E semantic=0.4. Preferência via
  convenção `pref/*` e L7. `Hit.type_scores: Option<TypeScores>`; MCP
  `format=json` expõe `type_scores` com vocabulary estável de `fields()`
  (nunca o `Debug` do Rust). Contrato MCP → **1.1.27** (novo campo visível).
- Testes: derivação completa (sobreposição, pref, L7, L0 zero, vocabulary) +
  fluxo end-to-end no recall lexical; teste de mutação prova que morre sem a
  regra. Matrix **344+1 / 390+1 / 288+1**; hot test **119/0**.

## [1.1.26] — 2026-09-22 (descoberta de escopo + anunciado == servido)

Sem mudança de formato (NMD1/TKLV intocados, MDM1 sem bump). `MCP_CONTRACT_VERSION`
→ **1.1.26**: o VALOR de dois campos visíveis mudou (`global_memory_count`,
`scope_labels`) e um parâmetro que o schema anunciava desde o v1.1.14 passou a
fazer alguma coisa. ADR-0015.

### Fixed
- **Ponto cego de escopo: a memória gravada não era alcançável por NENHUMA rota
  documentada.** Descoberto USANDO o DB (flush do harness contra o banco real),
  não lendo código. `curate(op=commit_run, scope_run="release-x")` — o caminho
  natural do ADR-0010 — grava `ScopeDims{user:"",run:"release-x"}`; como o
  legado espelha `user` (ADR-0013), `scope == ""` e o `scope_distribution`
  classificava com esse campo. Medido: `global_count = 1` (contado como GLOBAL),
  ausente de `scope_labels`/`scopes_to_probe`, `recall(scope=…)` → 0 hits,
  `recall` global → 0 hits (null-scoping correto), e a única rota
  (`scope_distribution_dims`) **não exposta por nenhuma superfície**. Agora
  global = `scope == ""` **e** dims globais; a classificação roda em um scan
  único (`scan_scope_metas`); `Sgdb::scope_probes` devolve as duas rotas com
  procedência (`legacy` vs `dims_only` — as labels são ambíguas por forma, um
  `scope` legado pode conter `/`); e `nsgdb://session` publica
  `scopes_to_probe_dims` com descritores prontos para o `recall`.
- **`recall` ignorava `scope_user/scope_agent/scope_app/scope_run`, que o schema
  ANUNCIA desde o v1.1.14.** `recall(scope_run="x")` respondia igual a
  `recall()`: 0 hits, `isError:false`, mais um hint mandando usar
  `recall(scope=…)` — que também dava 0. Pior, o sub-modo `entities` **já honrava**
  dims (roteado para `recall_entities`), então dois usos do mesmo tool se
  comportavam diferente. Mesma família do `view=index` do v1.1.23, invertida: o
  modelo lê o schema, não o código. Agora o caminho principal roteia para
  `recall_lexical_dims`/`recall_scoped_dims` (dims vencem o `scope` legado, que é
  menos específico), a resposta ecoa o `scope_dims` efetivo, e onde o core não
  tem rota (`hybrid` RRF, `temporal`) a chamada é **recusada com erro acionável**
  em vez de responder o pool global (que vazaria escopo).
- **A invariante do ADR-0013 quebrava na escrita com AMBOS os escopos.**
  `remember(scope="proj/x", scope_run="r1")` gravava `scope="proj/x"` com
  `dims.user == ""`: o `finish_remember` promovia o legado para `dims.user`
  apenas quando as dims estavam TODAS vazias, então o `set_scope_dims` seguinte
  clobberava o write-through do `set_scope`. Como `effective_scope_dims` prefere
  dims não-globais, a dimensão `user` era **perdida**: quem filtrasse por
  `scope_user` não achava a memória e quem filtrasse por `run` a achava sob
  outro user. A promoção agora preenche um `user` vazio sempre que `scope` é
  não-vazio. Teste com mutação provada.

### Changed
- **`scope_distribution()` e `scope_distribution_dims()` passam a ser projeções
  de uma classificação única** (`scan_scope_metas`), e o rótulo de dims vem de
  `ScopeDims::label()` — a mesma regra estava copiada em três funções e a
  formatação em duas.
- **`scopes_to_probe` não é mais truncado.** Era derivado de
  `health.scope_labels`, que faz `truncate(8)` por EXIBIÇÃO — o 9º escopo mais
  populoso era indescobrível ao cold-start. Descoberta não pode ser limitada
  por uma decisão de formatação.

### Testes
- 9 asserções novas no hot test (fase 7): `scope_run` alcança o doc gravado,
  run errado não vaza, global não vaza, `hybrid`+dims recusa, `global_memory_count`
  não se move, `scopes_to_probe_dims` publicado, e `scope`+`scope_run` juntos
  concordam. Hot test **119/0**.
- 3 testes de lib novos (um com mutação provada). O exemplo
  `scope_blind_spot_probe` foi promovido a teste de regressão e removido.
- Matrix **342+1 / 388+1 / 286+1** (default / p2p / no_std); clippy/rustdoc
  `-D warnings` e no_std bare-metal verdes; `agent_protocol` 25/0,
  `two_ai_protocol` 16/0, `audit` 25/0.

## [1.1.25] — 2026-09-22 (payload_type honra a camada)

Sem mudança de formato (NMD1/TKLV intocados, MDM1 sem bump). `MCP_CONTRACT_VERSION`
→ **1.1.25**: o VALOR de um campo visível ao consumidor mudou (`Hit.payload_type`
no `format=json`), e dois builds diferentes não podem se chamar 1.1.24.

### Fixed
- **`payload_type` declarava `Embedding(dim)` para prosa L3.** O campo promete "o
  datum REAL do payload"; a regra em uso era a do `index_doc`
  (`len % 4 == 0 && len >= 4`), que **qualquer texto de tamanho múltiplo de 4**
  satisfaz — 25% deles. Um `remember(text="dezesseis bytes!")` (16 B) respondia
  `payload_type = Embedding(4)`, e um consumidor máquina que confiasse no campo
  tentaria reusar um vetor que não existe — exatamente o erro que os hits
  tipados (v1.1.6) existem para evitar. Agora só **L4/L5** (as camadas que o BQ
  indexa) rendem `Embedding`; fora delas o payload passa pelo detector normal
  (Text/Json/Code/Binary). Descoberto **usando** o DB (flush do harness contra o
  banco real), não lendo código.
- A decisão — que estava duplicada em **quatro** call sites (recall semântico,
  `recall_impl_dims`, recall de entidades e `primary_of`, este último com um
  branch explícito para L3) — virou uma função nomeada em `src/ctype.rs`:
  `payload_content_type(key, payload, has_bitvec)` + `key_carries_embedding(key)`.
  `embedding_dim_of` ganhou a precondição de camada na doc.

### Testes
- `payload_type_honors_the_layer_not_the_byte_count` (ctype): L3/L2 de prosa de
  16 B → Text; o MESMO payload em L4 → `Embedding(4)`; L5 com bitvec →
  `Embedding(4)`; L3 não-UTF8 continua Binary; L4 com payload curto não inventa
  vetor.
- `l3_prose_is_never_typed_as_embedding_in_any_path` (sgdb): cobre os caminhos de
  entidades, lexical, `primary_of` (companion L2 com primário L3) e confirma que
  o semântico L4 segue reportando o vetor. **Verificado com mutação**: removida a
  guarda de camada, o teste falha com a asserção exata; restaurada, passa.
- Matrix **339+1 / 385+1 / 283+1** (default / p2p / no_std); clippy/rustdoc
  `-D warnings` e no_std bare-metal verdes; hot test **110/0**.

## [1.1.24] — 2026-09-22 (unificação de escopo + ledger de negativos)

Release **3/3** do plano de melhorias (itens 4 e 7) — os dois únicos itens que
**mudam comportamento**, por isso por último e abertos com characterization
test. Sem mudança de formato (NMD1/TKLV intocados, MDM1 sem bump).
`MCP_CONTRACT_VERSION` → **1.1.24** (4 aliases novos na superfície anunciada).

### Added
- **Ledger de negativos (item 7, [ADR-0014](docs/adr/0014-negative-ledger.md))**
  — "o que já verifiquei e NÃO existe". Side-table
  `sys/negative/<fnv1a64(scope‖0x1f‖query):016x>` (wire de valor `NDG1`,
  **não** é wire type; NMD1/TKLV intactos), com `src/negative.rs`
  (`AbsenceEntry`, `normalize_query`, `negative_key`). APIs:
  `note_absence` (reforça em vez de duplicar), `forget_absence`,
  `recall_absences` (recentes primeiro, null-scoping respeitado),
  `absence_count`, `prune_absences` (retenção do host; `0` desliga) e
  `recall_with_ledger` — probe lexical + ledger numa chamada, com
  **self-healing**: ao achar memória, a ausência registrada é removida.
  Identidade normalizada pelos tokens do BM25 (caixa/pontuação não fragmentam;
  paráfrase e acento ainda fragmentam — documentado). Escopado: a ausência de um
  tenant nunca vira evidência do outro. MCP: `recall_ledger`,
  `recall_absences`, `note_absence`, `forget_absence` (JSON **próprio**, o shape
  de `format=json` dos hits fica intacto).

### Changed
- **`ScopeDims` é AUTORITATIVO; o `scope` legado é o espelho de `user`
  (item 4, [ADR-0013](docs/adr/0013-scope-dims-is-authoritative.md)).**
  O read-side já unificava (o decode promove o legado para `user` com dims
  vazias; `effective_scope_dims` faz o mesmo nos filtros) — o desacordo morava
  nos **bytes**: `set_scope` gravava só o campo legado, então o `sys/meta/`
  persistido tinha as 4 dims vazias e `encode(decode(raw)) != raw`. Quem lesse
  `scope_dims` como campo (outra implementação, um peer, o OS) via escopo
  global. Agora `set_scope` faz **write-through** nos dois campos, o storage
  fica canônico e o invariante `scope == scope_dims.user` vale nos dois
  sentidos. A promoção no decode **permanece** (registros pré-v7 e payloads de
  peer seguem corretos) — é canonicalização de escrita, não reinterpretação de
  bytes.
- **`validate()` §6 novo**: sinaliza `legacy scope disagrees with scope_dims.user`
  em qualquer `sys/meta/` de primário com os dois campos preenchidos e
  divergentes. O caminho de API não consegue mais produzir esse estado; uma meta
  montada à mão (`put` com `doc.meta`) ou importada de um escritor divergente
  agora é **observável**. `scope_dims_of` documentado como o acessor
  autoritativo; `scope_of` como sua projeção `user`.
- **Caracterization test antes de tocar no comportamento**: o teste pinou o
  estado v1.1.23 (dims vazias no storage, `encode∘decode != raw`, distribuição
  `user/ana///`), foi verificado verde **antes** da mudança e atualizado junto,
  com o "antes" medido preservado no cabeçalho do teste e no ADR-0013.

### Testes
- Matriz de testes: **337+1 / 383+1 / 281+1** (default / p2p / no_std);
  hot test MCP **110/0** (fase nova "ledger de negativos", 6 asserções);
  protocolos `agent_protocol` 25/0, `two_ai_protocol` 16/0, `audit` 25/0,
  `memory_arena_eval` PASS. 7 testes novos no lib (1 de escopo +
  3 de ledger + 3 do codec em `src/negative.rs`).

## [1.1.23] — 2026-09-21 (revisão de documentação + fix do schema anunciado)

Sem mudança de formato (NMD1/TKLV) e **sem mudança de comportamento**. Bump de
contrato porque a superfície MCP **visível** mudou (o `enum` anunciado).

### Fixed
- **`health(view=index)` era indescobrível (bug de contrato real).** O handler do
  v1.1.21 servia o view e o hot test o exercitava, mas `tools/list` anunciava o
  `enum` **sem** `index` — e o modelo só lê o schema. A feature existia e estava
  invisível. Corrigido no `enum` + na descrição da tool, com guard no hot test:
  **o enum anunciado deve listar TODO view que o handler serve** (asserção nova,
  falha se divergirem). É o caso mais claro do problema que este repo já tratou
  antes: prosa/superfície divergindo do código sem nada quebrar.

### Changed (auditoria de documentação)
- **Versões paradas em `1.1.20`/`1.1.17`** corrigidas em `README.md`,
  `VERSIONING.md`, `ROADMAP.md`, `CLAUDE.md`, `docs/api.md`,
  `docs/architecture/*` (status dos 6 docs) e `docs/harness-prompts.md` — a
  linha **v1.1.21 não tinha atualizado README/VERSIONING/api/architecture**, e
  os números de matriz de teste tinham ficado dois releases atrás.
- **`docs/api.md`**: a superfície aditiva estava rotulada `v1.1.2–v1.1.17`;
  agora cobre até `v1.1.22` e documenta de fato o `index_fingerprint`,
  o contrato de custo de `open`, `recall_adaptive`/`AdaptiveRecall`/`RecallProbe`.
  O placeholder `pub struct RecallProbe;` que eu tinha deixado no bloco de
  `recall` foi substituído pela definição real.
- **`docs/architecture/03-retrieval-architecture.md`**: seção nova sobre quanto
  esforço um recall merece (ADR-0012), incluindo a medição que mostra que o
  threshold default escala quase sempre.
- **`docs/architecture/06-cognitive-api.md`**: observabilidade atualizada
  (custo de `open`, §5 do `validate`, `index_fingerprint`, `recall_adaptive`) e
  o contrato MCP corrigido (dizia `1.1.10`, e listava `health(view=validate)` —
  `validate` é tool/alias, não view).
- **Números de teste** alinhados ao estado corrente nos 4 lugares onde apareciam
  (`AGENTS.md`, `CLAUDE.md`, `README.md`, `ROADMAP.md`): **330+1 / 376+1 /
  274+1**, hot test **103/0**.
- **`MIGRATIONS.md` — o registro de formato estava MENTINDO**: dizia `MDM1 v6`
  quando o código tem `META_VERSION = 7` (v1.1.15, `scope_dims` + `model_id`) —
  contradizendo o próprio `docs/interop-os.md`. Faltavam também a entrada da
  migração `v6 → v7`, três side-tables no registro (`sys/audit/` v1.1.10,
  `sys/ttl/` e `sys/event/` v1.1.15) e o wire type `AUD1` na tabela de
  formatos. Num arquivo cuja única função é ser autoritativo sobre versão de
  formato, isso é o defeito mais alto da auditoria depois do schema do MCP.
- **`src/wire_fuzz.rs` dizia "8 wire types" e listava 8** — o `AUD1` (v1.1.10)
  entrou no harness e a enumeração do module-doc não acompanhou (o teste
  decodifica 9). Corrigido no doc do módulo e nos 4 lugares que repetiam o
  número (`AGENTS.md`, `docs/api.md`, `src/codemap.md`, `ROADMAP.md`).

## [1.1.22] — 2026-09-21 (math consolidado + recall adaptativo)

Sem mudança de formato (NMD1/TKLV). **`MCP_CONTRACT_VERSION` → 1.1.22**
(superfície MCP inalterada — o pin marca a build do server). Release 2 de 3 do
plano de melhorias (itens 5 e 8).

### Added
- **`Sgdb::recall_adaptive` / `recall_adaptive_scoped` + `AdaptiveRecall` +
  `RecallProbe` (ADR-0012, item 8)** — o esforço de recall passa a ser
  consequência da AMBIGUIDADE da fronteira do top-k, não de uma constante.
  Degraus `1 → 4 → 8 → 16` (cortados no teto `max_oversample`); em cada degrau
  o core pede `k+1` hits (o sentinela de fronteira) e para quando
  `|score(k) − score(k+1)| > SCORE_TIE_MARGIN`, medido no **score cru u32** e
  não no bucket `score/(MARGIN+1)` do state-first — buckets têm bordas
  arbitrárias e dois docs a 0.0026 de cosseno caíam em buckets diferentes,
  parecendo "decididos" (pego pelo teste que o próprio item exigia).
  **`RecallProbe`** distingue **"o store acabou"** de **"o pool acabou antes
  dos docs válidos"** (`survivors <= k` só é decisivo se `!saturated()`): sem
  isso, um `scope` cujos docs ficam fundo na ordem do BQ devolveria top-k
  truncado em silêncio. Opt-in por desenho — escalar adiciona candidatos e
  PODE mudar a ordem, então o `recall` default fica intacto
  (`max_oversample = 1` degrada para o comportamento clássico).
  `recall_impl` virou wrapper fino sobre `recall_impl_probe` (mesma passada,
  dois contadores de observabilidade a mais). **Veredito MEDIDO** (2 regimes,
  `examples/bench.rs`): em clusters densos 44% de recall@5 (vs 40% do dual
  16× fixo) a 338.6 candidatos/query contra ~160 de uma passada única;
  62% das queries de um corpus espalhado ainda escalam até o teto. Ou seja:
  **o threshold default (`SCORE_TIE_MARGIN`) faz "ambíguo" ser o caso comum**
  — o valor entregue é o INSTRUMENTO (`oversample_used` / `escalations` /
  `boundary_decisive` / `probe`), não uma promessa de ganho. Os 8 testes pinam
  o mecanismo: recuperação do melhor fora do pool barato, no-op quando
  decisivo, convergência ao cap, determinismo, escopo, entradas degeneradas e
  ausência de regressão no `recall` default.

### Changed
- **Math consolidado em `src/math.rs` (item 5)** — `sqrt_f32`/`ln_f32`/
  `exp_f32` saíram de `sgdb.rs`/`lexical.rs` para um módulo único (o `sgdb.rs`
  re-exporta `pub(crate)`), **movidos sem tocar na aritmética**: o teste
  `bm25_ranking_is_frozen_across_math_move` congela ordem E scores do BM25,
  que é onde `ln_f32` entra (IDF e TF). `Embedder`/decay/rescore seguem nos
  mesmos call sites.

### Fixed
- **Doc mentirosa do `ln_f32`** — o comentário prometia "precisão ~1e-5"; o
  erro relativo MEDIDO é **5.9e-2** (x=1.85), três ordens de grandeza pior.
  Não é bug (o BM25 só precisa de ORDEM consistente, e o ranking está
  congelado em teste), mas a documentação agora carrega o número real e os
  testes comparam contra `std` sob bound de regressão (`worst < 1e-1`).
- **Gate `--no-default-features` quebrado pela mudança de math**: os testes de
  `math.rs` usam `println!` + `f32::ln`/`exp` (que NÃO existem no core
  bare-metal) e o módulo de testes do `lexical.rs` usava `vec!` sem import —
  ambos passaram a ser explicitamente host-only (`#[cfg(all(test, feature =
  "std"))]` / `use alloc::vec`). Matrix no_std de volta a verde.

## [1.1.21] — 2026-09-21 (integridade do índice derivado + medição de open)

Sem mudança de formato (NMD1/TKLV). **`MCP_CONTRACT_VERSION` → 1.1.21**.
Release 1 de 3 do plano de melhorias (itens 1, 2, 3, 6): tudo aditivo, nada
muda o comportamento do recall.

### Added
- **`Sgdb::index_fingerprint()` + ADR-0011** — oráculo canônico do estado
  derivado. Invariante central: **`fp(open) == fp(rebuild_indices())`**, mais
  ordem de inserção irrelevante, deleção simétrica, equivalência
  `export → import` e estabilidade entre reopens. **Três exclusões
  deliberadas**: ids do ART/BQ (`NEXT_ID` é global de PROCESSO — o mesmo
  corpus dá ids diferentes a cada open, então hashear id não seria estável
  entre processos: o fingerprint resolve `id → storage_key` e hasheia a
  chave), órfãos do BQ (inertes por design; hashear `bq.len()` quebrou a
  simetria de deleção — pego pelo teste) e floats. MCP: `health(view=index)`.
- **`Sgdb::validate()` §5 — invariante de `corpus_mean` (ADR-0011 §float)**: a
  soma mantida incrementalmente é comparada com a recomputada do storage;
  **counts por igualdade exata** (divergência é bug duro), **somas com
  tolerância relativa `1e-9`** — a adição `f64` não é associativa e o rebuild
  acumula noutra ordem, logo igualdade exata daria falso positivo em
  produção. `Engine::corpus_sums_drift` / `recompute_corpus_sums` reusam a
  MESMA acumulação (`corpus_add`) e a MESMA leitura de payload
  (`payload_floats_truncated`, extraído do ramo "sem bitvec" do `index_doc`)
  — comparar dois critérios diferentes seria inútil por construção.
- **Métricas de `open` (ADR-0009 §4 — contrato de medição)**:
  `open_rebuild_ms_last` / `open_rebuild_ms_max` / `opens`, expostos em
  `Metrics::snapshot`, `HealthReport` e `health(view=index)`. Mede o rebuild
  de índices que domina o cold start (`no_std` reporta `0`: não existe
  `Instant` no core do alvo — ausência declarada, não número falso; nenhum
  seam global de relógio foi inventado). `opens` é contador de PROCESSO
  (host conta o histórico entre restarts, como o ADR atribui).
- **Superfície de alias como TABELA** (`ALIAS_SURFACE`, 34 nomes) + **erro
  enriquecido**: tool desconhecida continua sendo erro `-32602`, mas com
  `data.did_you_mean` (prefixo/substring, senão distância de edição ≤3, máx. 3
  sugestões, determinístico) + `listed_tools` + `alias_count`. A contagem
  documentada era **23** (rework v1.1.8) e estava velha — cresceu com as ops
  cognitivas (v1.1.10) e o harness (v1.1.19); agora é pinada por teste.

### Notas
- Sem mudança de comportamento de recall; nenhuma tool nova LISTADA (segue 4).
- `BENCHMARKS.md`: seção "Open cost" com o custo medido `open` vs rebuild
  (12800 docs → 156 ms total, 119 ms de rebuild = **76%**).
- Verificado: lib **315+1**, p2p **361+1**, no_std **265+1**; clippy e rustdoc
  `-D warnings` verdes; bare-metal ok; hot test **102/0** (2 asserções novas).

## [1.1.20] — 2026-09-18 (null-scoping ScopeDims + harness tests)

Sem mudança de formato (NMD1/TKLV). **MCP_CONTRACT_VERSION → 1.1.20**.

- **Null-scoping + `ScopeDims`:** `allows_scope_filter` — recall global
  (`scope=None`) exige `effective_scope` vazio **e** `dims.is_global()`.
  Memórias só com `scope_run`/`scope_user`/… deixam de vazar no lexical/
  semântico/entities default (ADR-0010 / doutrina).
- **`recall_*_dims`:** pool sem filtro legado (`enforce_legacy_scope=false`);
  filtro multi-dim aplica-se depois (evita pool vazio pós-fix).
- **`consolidate_recurrences`:** L3 consolidado herda `ScopeDims` do grupo
  (não vaza global).
- Harness: +8 testes (isolamento A≠B, idempotência, TTL, companion L4,
  anti-pattern dedup, null-scoping, consolidate scoped).
- `scripts/mcp-install.ps1`: rename-then-copy se o `.exe` estiver locked.
- Docs: [`docs/harness-prompts.md`](docs/harness-prompts.md) — prompts
  globais/auditoria corrigidos (sem `Deprecated`; anti-pattern via entities;
  `commit_run` shipped); self-program + doctrine + skill alinhados;
  [`docs/interop-os.md`](docs/interop-os.md) — paridade NMD1 com neural-os-core.
- Verificado: lib **292/0**, p2p **338/0**, no_std **244/0**; hot test
  **100/0**; bare-metal ok. Embedder host default permanece unset/`none`.
- **Gate de clippy restaurado (2026-09-21):** o código do ADR-0010 entrou com
  4 erros de lint — `derivable_impls` / `match` usado como teste de igualdade /
  `manual_contains` em `src/harness.rs` e `redundant_closure` em
  `examples/mcp_server.rs` — e `clippy --all-targets --all-features -D warnings`
  **não fechava no `main`**. Correções semanticamente neutras: derive `Default`
  em `CommitRunPlan<'a>` (mais geral que o impl manual `'static`), `if`
  colapsado, `contains`, `map_err(mcp_actionable_error)`. Sem mudança de
  formato (NMD1/TKLV) nem de contrato MCP — `MCP_CONTRACT_VERSION` permanece
  **1.1.20**. Ver [`docs/hot_test.md`](docs/hot_test.md) §2026-09-21.

## [1.1.19] — 2026-09-18 (ADR-0010 harness: commit_run)

Sem mudança de formato (NMD1/TKLV). **MCP_CONTRACT_VERSION → 1.1.19**.

- **`src/harness.rs`**: `commit_run`, `deprecate_run`,
  `consolidate_recurrences_scoped`, `remember_episodic_scoped`;
  entity canónica `mom/anti-pattern`.
- MCP `curate` ops `commit_run` / `deprecate_run`; episodic honour
  `scope_*`; `recall_entities` aceita `scope_run` via `ScopeFilter`.
- Docs: ADR-0010 marked implemented; agent-self-program MOM table;
  architecture lifecycle/cognitive API.
- Tests: 6 harness unit + hot-test fase harness.

## [1.1.18] — 2026-09-16 (telepathy 2-DB + host harvest + MCP 1.1.18)

Sem mudança de formato (NMD1/TKLV). **MCP_CONTRACT_VERSION → 1.1.18**.

- **`examples/telepathy_two_db`**: dois `FileStorage` distintos + CRDT +
  recall cruzado + supersede/validade + **reopen** do disco. Features
  `p2p` + `file-storage`.
- **Verificado (host harvest):** lib **278/0**, p2p **324/0**, no_std **230/0**;
  bare-metal OK; `agent_protocol` **25/0**; hot test **96/0**.
- Docs: `telepathy-pt.md` / `telepathy.md` §5; `scripts/telepathy-demo.ps1`
  corre InMemory + 2-DB.
- **Agent self-program (qualquer LLM/IDE):**
  [`docs/agent-self-program.md`](docs/agent-self-program.md) — checklist de
  auto-config, cold-start, pacote de memória, mapa de capacidade, snippets
  user-rule/system-prompt; skill `.cursor/skills/nsgdb-full-usage/`; ponteiros
  em `doctrine.md`, `MCP.md`, `README`, `.cursor/rules/nsgdb-agent.mdc`.
- **Host harvest 1–4:** ontologia MOM (`mom/*`); surprise→reinforce em
  `agent_protocol`; paging host `page_context`; `Sgdb::staleness_report` +
  `health(view=staleness)` (read-only). MCP contract pin **1.1.18**.

## [1.1.17] — 2026-09-16 (recall quality: ADC-lite dual-path + state-first)

Sem mudança de formato (NMD1/TKLV intactos), sem mudança de contrato MCP
(tipos/rotas idênticos); APIs novas aditivas. **MCP_CONTRACT_VERSION → 1.1.17**.

- **ADC-lite dual-path** (`sign(q − mean)`): engine mantém a média dos
  embeddings L4/L5 por dim (`corpus_sums`: insert soma, delete/overwrite
  subtrai, rebuild reconstrói); recall une top-k legado + top-k centrado e o
  rescore FP32 decide. Bitvecs intactos (era/`words_per_vec`/S1 intactos).
  Medido (`examples/bench.rs`, mesma harness): recall@5 22→24 / 22→25 /
  24→28 / 30→34 / 35→40% (oversample 1/2/4/8/16×). APIs:
  `quantize_f32_minus_mean`, `top_k_f32_minus_mean`, `bq_top_k_f32_dual`,
  `Sgdb::corpus_mean`.
- **State-first**: ordenação final `(grupo de score, created_tick desc,
  score, key)` — margem `SCORE_TIE_MARGIN=50` (≈0.005 cosseno); versão
  corrente vence empates, conteúdo distinto continua dominando. Vale para
  `recall_impl` e `recall_impl_dims`. Teste `recall_tie_break_by_key`
  atualizado para o novo contrato.
- **13 testes de validação rec2+rec3** (edge cases, interação, regressão):
  dual-path: corpus vazio, single doc, query=mean, dims mismatch, dedup,
  mean preservada em rebuild (FileStorage). State-first: same tick→key,
  content dominates, superseded filtered, deterministic. Interação:
  dual-path honra state-first. Paridade recall/hybrid_rrf. Regressão:
  1-dim e weighted. Matrix: **275+1 / 321+1 / 227+1**, gates verdes.

## [1.1.16] — 2026-09-10 (AI-user audit: hardening + write-amplification fix)

Avaliação agêntica completa (gates + stress/bench + protocolos + simulação de
loop de agente). Duas correções com regressão; sem quebra de API (PATCH):

- **no_std gate restaurado**: `wasm_backend` sem entrada `[[example]]` era
  auto-buildado em `cargo test --no-default-features` e falhava
  (`SgdbError: std::error::Error`) — `required-features = ["std"]`. Matriz:
  **257+1 / 303+1 / 209+1**.
- **Bomba de write-amplification no lineage (crítico p/ agentes)**:
  `persist_meta` empilhava 1 parent por overwrite do mesmo slot e re-encodava
  o meta inteiro — `remember_exchange` (last_user/last_asst, o caminho mais
  quente do agente) crescia O(turns²): meta 68 KB aos 2k turnos, ~13 GB de
  lixo aos 20k (OOM no stress), 22.5 ms/op. Janela `MAX_PARENT_IDS` (64,
  `limits.rs`) mantém os ancestrais MAIS RECENTES; histórico completo
  permanece em `sys/version/`. Pós-fix: meta 2.3 KB flat, **68.6 µs/op
  (35×)**, 45 MiB em vez de 1.6 GiB no mesmo workload. Teste:
  `overwrite_lineage_window_bounded`.
- **Novo harness**: `examples/agent_sim.rs` — loop de agente real (latência
  P50/P99 por turno, exact vs paraphrase, isolamento de scope). Paraphrase
  MISSA no lexical (BM25, by design). Medição de gap (roadmap, não bug):
  `Sgdb::open` rebuilda índices linearmente (~16 ms/500 docs) — falta
  snapshot de índice no estilo fast-mount do TKCK.
- **MCP**: `MCP_CONTRACT_VERSION` → 1.1.16; pin do `mcp_client` no mesmo
  commit (disciplina do AGENTS.md — hot test 95/0).

## [Unreleased]

- **Docs ADR hygiene:** ADR-0007 updated — `model_id` / `mixed_models` are
  **shipped** (MDM1 v7), not “optional future”; architecture `01-memory-model`
  documents MDM1 v7 + side-tables ttl/event/audit; ADR-0008 consequence line
  aligned; index ADR-0007 row refreshed.
- **ADR-0009** — Index snapshot on open; metrics-gated auto-adapt (design
  Accepted; implementação ROADMAP Next). Ver
  [`docs/adr/0009-index-snapshot-auto-adapt.md`](docs/adr/0009-index-snapshot-auto-adapt.md).
- **Parked (browser):** extensão / Chrome Web Store **não** são produto nem
  gate de release. Auto-captura em `extension/background.js` comentada.
  Foco: NSGDB **agêntico** — MCP 4 tools, doutrina (`nsgdb://doctrine`),
  `agent_protocol` / `two_ai_protocol` / `memory_arena_eval`.
- **Hot test pin:** `examples/mcp_client.rs` `serverInfo.version` deve
  igualar `MCP_CONTRACT_VERSION` (**1.1.17**). Bump sem pin → 94/1.
- **Agent ops (MCP):** `nsgdb://session` ganha `cold_start` (scopes_to_probe,
  single_writer, telepathy_when, embedder_host); onboarding multi-agente;
  regra `.cursor/rules/nsgdb-agent.mdc`; `docs/MCP.md` §cold-start;
  `scripts/telepathy-demo.ps1`. Fix example `p2p_telepathy`: key `rev_of_m1`
  (ADR-0005 — `m1b`/`m1_rev` eram prefixos de `m1`). Snapshot de índices →
  **ADR-0009** / ROADMAP Next.

## [1.1.15] — 2026-09-08 (leva 2: TTL/GC + timeline + ANN + WASM)

MDM1 v7 (v1.1.14) + governança/temporal/escala:

- **MDM1 v7**: `ScopeDims{user,agent,app,run}` + `model_id` (ADR-0007 fecha
  misma-dim-mesmo-modelo: veredito `mixed_models`); legado `scope` mapeia
  `user`; decode v1-7.
- **Retrieval**: `recall_hybrid_rrf(_scoped)` (RRF k=60), `Reranker` seam +
  `LexicalAnchorReranker` + `recall_reranked`, `recall_scoped_dims/
  lexical_dims/entities_dims`, `recall_ann_ivf` (IVF-Flat) + `ann::HnswLite`.
- **Temporal/GC**: `sys/ttl/` (`set_ttl/ttl_of/expire_ttl`), `sys/event/`
  (`set_event/event_of/close_event/recall_timeline`), `GcConfig/GcReport/
  collect_garbage`; `validate` cobre `sys/ttl|event`; `delete` limpa.
- **WASM**: `SnapshotStorage::to_bytes/from_bytes` + `src/wasm_storage.rs`
  + `examples/wasm_backend.rs`; `nsgdb-embed` 384 local (`LOCAL_MODEL_ID`).
- **MCP**: `remember/recall(scope_user/agent/app/run, model_id)`,
  `hybrid=RRF`, `curate=set_ttl|expire_ttl|set_event|close_event|timeline|
  gc|recall_ann`; contract `1.1.15`.
- Gates: 256 lib / 302 p2p / 208 no_std +1 doc-test, no_std target ok,
  clippy lib `-D warnings`, doc `-D warnings`, `wasm_backend` OK.

## [1.1.14] — 2026-09-08 (MDM1 v7 base, RRF, rerank, embedder)

## [1.1.13] — 2026-08-21 (chrome web store obrigatório)

Docs: `VERSIONING.md` passo 6 torna obrigatório republicar `extension/` na Chrome Web Store a cada nova versão `v*`; `extension/README.md` com sync `manifest.json` `version` = `Cargo.toml`.

## [1.1.12] — 2026-08-21 (security hardening 11→1 ordem inversa de custo)

Hardening baseado nas premissas (no_std zero deps, NMD1/TKLV byte-idêntico, sem crypto no core) em ordem inversa de custo (do BAIXO ao ALTO): 11 remember_episodic docs, 10 lexical cap 1024 termos (DoS), 9 `MemoryDoc::try_encode()` com `MAX_KLEN`/`MAX_VLEN`, 8 `LocalEmbedder::new()->Result` Err se `0`/`>MAX_EMBEDDING_DIM` (era clamp silencioso), 7 `backfill_helper` sem duplicar `md/L4/md/L4/`, 6 `write_side_bytes` host-only docs, 5 MCP `-32601` já tinha, 4 `WasmStorage::put` com `validate_ws_key`, 3 `engine.put_inner` choke central (fecha import/merge_memories/remember_episodic), 2 `associate` valida `a`/`b` completo, 1 `merge_memories target` via 3. Gates 243/289/195+1 clippy/no_std/doc hot 95/0. Rebased com `3cc3010` fix simd.

## [1.1.11] — 2026-08-21 (host governance + micro-ganhos core)

Stable **1.1.10** guardada como tag `v1.1.10` (BENCH_STABLE_1.1.10.txt).
Bench baseline em `BENCHMARKS.md` §Environment 2026-08-13 + nova captura.

**Host (sugestões sem quebrar contratos):**
- `examples/host_scheduler.rs` — daemon que governa: `expire_old` + `decay_importance` (Ebbinghaus) + `consolidate_recurrences` + `audit_checkpoint`/`audit_verify` + `health`/`validate`. 5/5 checks PASS.
- `examples/backfill_helper.rs` — migra L3 lexical → L4 semântico via re-embed do texto preservado em `md/L2/<id>` + `rebuild_indices()` (caminho explícito de era migration, não `remember_semantic` guarded).
- `Storage::put_many` + `FileStorage::put_batch` — batch `write_all` único para `remember_exchange` (L1+L2) e scheduler; `Flushed` por lote, não por record.

**Core micro-ganhos (sem quebrar NMD1/TKLV/MDM1, no_std, zero deps):**
- **MG1** `sgdb.rs:recall_weighted_full` — `select_nth_unstable_by` + truncate para top-k (`O(N)+O(k log k)` vs `O(N log N)`), heap já existia em `BqFlatIndex::top_k`.
- **MG2** `lexical.rs:search` — dedup de query termos + `search_fast` sem `matched_terms` (evita `Vec<String>` por hit no rerank interno).
- **MG3** `hamming_dispatch.rs` — `#[inline(always)]` em `hamming`/`hamming_1024`/`ensure_selected`/`path_name` + `active_kernel` (hot path).
- **MG4** `storage.rs` — `FileStorage::put_batch` + `Storage::put_many` trait (default loop, FileStorage sobrescreve).

Gates: 243+1 / 289+1 / 195+1, clippy `-D warnings`, no_std `x86_64-unknown-none`, `cargo doc -D warnings`, hot test 95/0.

### Added (host layer — does **not** bump crate SemVer)
- **`connectors/`** — adapters claw — `mcp_server` without touching `src/`,
  NMD1, or TKLV. Shared Python MCP/stdio client (handshake `2025-11-25`,
  cooperative `.connector.lock`), Hermes `MemoryProvider` (tools + bounded
  auto-recall; auto-capture OFF by default), OpenClaw TypeScript skeleton,
  contract tests (`python -m unittest discover -s connectors/tests -v`, 4/4).
  Docs: [`connectors/README.md`](connectors/README.md). Crate remains **1.1.9**.

## [1.1.10] — 2026-08-20 (cognitive metadata: decay, consolidation, audit)

Crate now **1.1.10**. Five future-horizon items landed (each with a lib
regression + hot-test coverage; matrix **243+1 / 289+1 / 195+1** green,
clippy `-D warnings`, `no_std` bare-metal, `cargo doc -D warnings`, hot test
**95/0** exit 0).

### Added
- **Item 1 — Ebbinghaus decay** `Sgdb::decay_importance(now, &DecayConfig)`:
  importância decai exponencialmente com a idade (desde `last_reinforced` ou
  `created_tick`) em direção ao `floor`, sem nunca subir; abaixo de
  `decay_state_at` o estado vira `Decayed` (recall active-only ignora,
  história preservada). Idempotente para o mesmo `now` (relógio = input).
  `exp_f32` (IEEE + série, no_std-safe) junto de `sqrt_f32`/`ln_f32`.
- **Item 2 — Consolidação por recorrência** `Sgdb::consolidate_recurrences`:
  episódicos L2 (`md/L2/<ts>/…`) com MESMO texto normalizado (BM25 tokenize)
  repetido `min_repeats`+ → fato L3 determinístico
  (`md/L3/consolidated/<fnv1a>`) VERBATIM do episódio mais antigo, com
  `parent_ids` (version_ids) + relação `derived_from`. Dedup idempotente
  (mesmo payload = no-op, sem bump de versão); churn bounded por `max_new`.
- **Item 3 — Breakdown de score + ponderação** `Sgdb::recall_weighted_full`:
  pesos por sinal — semântico, recência, importância, **confiança** e
  **fonte** — e `Hit.score_breakdown` expõe cada sinal em penalidade + o
  total (o consumidor vê o "porquê" do ranking). `trust: &[(node_id, 0..1)]`
  penaliza fonte não confiável (p2p); fora do mapa = 0.5 neutro.
  `recall_weighted` legado delega (w_conf=w_src=0 → comportamento idêntico).
- **Item 5 — Auditoria hash-chain + rollback** `src/audit.rs` (wire `AUD1`):
  `Sgdb::audit_checkpoint(now)` anexa elo `sys/audit/<seq:016x>` com
  `prev_hash` (FNV-1a do elo anterior), `digest` (FNV-1a do estado ordenado
  docs+side-tables) e SNAPSHOT das side-tables cognitivas;
  `Sgdb::audit_verify()` → `AuditReport` (chain_intact + digest_matches_last
  — tamper-evidence sem cripto, ADR-0006); `Sgdb::rollback_to(seq)` restaura
  `sys/meta/`+`sys/state/`+`sys/validity/` e remove metas de memórias criadas
  após o checkpoint (payloads ficam — ADD-only; undo de conteúdo é o DAG
  causal). Ledger cobre o `wire_fuzz` (nunca-panic/roundtrip/truncation/magic).
- **Item 6 — Write-path hardening** `validate_written`: rejeita chave/
  scope/entidade com path traversal (`..`/`.`), NUL/control chars, separador
  reservado `#` (sys/rel/) ou acima de `MAX_KLEN` — em `remember_semantic`,
  `remember_text_with`, `set_scope`, `set_entities` e `Sgdb::put`. Nada é
  gravado (MPBench/MemAudit lesson).
- MCP `curate` (ferramentas listadas continuam **4**) ganhou ops
  `decay`/`consolidate`/`audit_checkpoint`/`audit_verify`/`rollback_to`
  (schema + dispatch; hot test fase 6b).

## [1.1.9] — 2026-08-20 (ADR-0008: lexical-first MCP)

### Changed
- **MCP default recall is lexical** when the caller does not pass `embedding`.
  `mode=semantic` / `hybrid` require a vector or explicit
  `NEURAL_SGDB_EMBEDDER=demo`.
- **`remember(text=)` without a vector writes L3** (`remember_text_with`) —
  does not open a fake BQ era. L4 only with `embedding=` or demo embedder.
- **ADR-0008 Accepted** (was Proposed): embeddings are a host-side era.

### Added
- MCP resource **`nsgdb://session`** — cold-start JSON (health + tensions).
- **`health(view=tensions)`** — conflicts, superseded keys, unseen scopes.
- Core **`Sgdb::remember_text_with`**.

### Fixed
- Launchers and `.cursor/mcp.json` no longer set `NEURAL_SGDB_EMBEDDER=demo`
  by default (that made host embedder “explicit” and kept L4 writes).

### Notes
- Hot test: **84/0**. Lib tests **235+**.
- MCP `tools/list`: 4 tools; 23 legacy names remain `tools/call` aliases.

## [1.1.8] — 2026-08-20 (agent doctrine + 4 MCP tools)

### Added
- **`docs/doctrine.md` / `src/doctrine.rs`**: compact protocol for the LLM above
  (memories not RAG, null-scoping, ADD-only, two-pass, typed hits, era).
- **`Sgdb::ensure_doctrine(emb)`**: idempotent seed at `md/L4/nsgdb/doctrine`,
  `scope=nsgdb/doctrine`, entities `doc/protocol`+`nsgdb/usage`. Not called from
  `open` (tests stay clean). MCP calls it after embed.
- **MCP surface 4 tools**: `remember` / `recall` / `health` / `curate`.
  Dispatch by args (`user+response`, `entities`, `at`, `rag`, `view=era|validate`,
  `curate.op`). The previous 23 names remain valid aliases on `tools/call`.

### Fixed
- **Windows Cursor launchers**: PowerShell 5.1 rejects `>&2` (parse error → MCP
  never starts) and treats native `cargo` stderr as terminating under
  `$ErrorActionPreference = Stop`. `scripts/mcp-server.ps1` / `mcp-install.ps1`
  now use `[Console]::Error.WriteLine` and `Continue` around cargo.

### Changed
- **ADR-0008 Accepted** (decision record). MCP default flip shipped in **1.1.9**.

## [1.1.7] — 2026-08-20 (agent ergonomics — core + MCP)

### Added (core)
- **`ScopeDistribution`**, **`RememberOptions`**, **`RememberOutcome`**, **`Sgdb::remember_semantic_with`**
  — write L4+L2 + scope/entities/content_type numa operação; retorno estruturado p/ SDK/agentes.
- **`Sgdb::scope_distribution`**, **`Sgdb::recall_empty_hint`** — diagnóstico multi-tenant quando recall
  vazio (null-scoping mem0).
- **`Sgdb::set_default_scope` / `resolve_scope_param`** — escopo default por instância (host/MCP).
- **`HealthReport`**: `global_memory_count`, `scoped_memory_count`, `scope_labels`, `indexed_embedding_dims`.
- **`embedder::DEMO_EMBED_DIM` / `DEMO_EMBED_NOTE`** — contrato explícito do demo trigram (256-dim, não semântico).
- **`build.rs`** — `NEURAL_SGDB_BUILD_GIT` para diagnóstico runtime.

### Added (MCP / ops)
- Install fixo: `scripts/mcp-install.{ps1,sh}` → `.nsgdb/bin/mcp_server`; launchers com auto-build.
- `scripts/mcp-smoke.ps1`, CI job `mcp-windows`, `docs/MCP-RELOAD.md`.
- MCP: `structuredContent` em health/remember/recall; hints de escopo; `NEURAL_SGDB_DEFAULT_SCOPE`.

## [1.1.6] — 2026-08-20 (hits TIPADOS + ergonomia MCP)

O retorno de recall é lido por OUTRA inteligência (não por humano) — e o canal
carrega dados que NÃO são palavras humanas (JSON de intenção máquina→máquina,
embeddings da era, código, binários). Antes, tudo passava por
`String::from_utf8_lossy` e o consumidor não sabia nem QUE datum era nem COMO
parseá-lo. Cada item com regressão; matrix **229+1 / 181+1 / 275+1**, gates
verdes, hot test 90/0 exit 0.

### Added
- **`src/ctype.rs` (no_std-safe)**: `ContentType` = Text | Json | Code |
  Embedding(dim) | Binary — HINT derivado na LEITURA (nunca persistido; o
  writer pode declarar via seam, mesmo contrato de `entities`/`Embedder`);
  `RecallPath` = Semantic | Lexical | Entities (o campo `dist` tem escala
  DIFERENTE por path — cosseno 0..1 vs BM25 normalizado; em `hybrid` o
  consumidor precisa saber qual é qual); `detect_content_type` (JSON =
  `{…}`/`[…]` delimitado; código = keyword + um segundo sinal estrutural;
  não-UTF8 → Binary), `embedding_dim_of` (len%4==0 e ≥4 — mesma regra do
  `index_doc`/S1), `stable_label`/`parse_stable_label` (rótulos estáveis do
  seam de write), `renders_prose` (Embedding/Binary NUNCA viram prosa).
- **`Hit` (v1.1.6)**: + `path`, `content_type`, `score` (bruto, ranking
  auditável), `matched_terms` (grounding BM25), `validity: Option<(u64,u64)>`
  (janela bi-temporal por hit), `rel: Option<String>` (companion `/L2/` → key
  do primário `/L4|L5|L3/`), `payload_type` (datum REAL do primário). `Hit`
  NÃO é tipo wire (MDR1 é) → sem quebra de formato. `recall_weighted`/
  `recall_temporal` CARREGAM o Hit (campos novos fluem de graça).
- **Projeção prosa só para Text/Json/Code**: Embedding/Binary → `text` vazio;
  o consumidor vê `type=Embedding(4)` e sabe que o datum é o payload binário
  (era ADR-0007), nunca `from_utf8_lossy`.
- **Seam de WRITE — `set_content_type` (item 2)**: `MemoryMeta.content_type:
  Option<String>` = **MDM1 v6** (migração explícita: v1–v5 decodificam com
  `None`; NMD1/TKLV intocados). Quem fornece declara o rótulo ESTÁVEL
  (`text`/`json`/`code`/`embedding`/`binary`); rótulo inválido →
  `SgdbError::Invalid` na escrita. A declaração PROPAGA para o companion
  `/L2/` do primário (L4/L5); **declared wins** nos 3 sites de construção do
  Hit (`resolve_content_type`): Embedding declarado absorve a dim do payload;
  Embedding/Binary declarado NUNCA rende prosa. `content_type_of(key)` lê a
  declaração; `meta_for_import` carrega na replicação (o tipo viaja no MDR1).
- **`rag_context_reranked` (item 4 — lição P1/P5)**: o gargalo é ESCOLHER o
  que entra no prompt. Pool AMPLIADO (`recall_oversampled` oversample 8,
  top-4k) + rerank por ancoragem lexical (tokens do query no texto do hit) →
  score desc → dist asc. Linha expõe `anchors=N`; mesmo teto de bytes.
- **`examples/two_ai_protocol.rs` (item 5)**: contrato COMPLETO máquina→
  máquina, ponta a ponta (16 auto-checks): IA-A grava JSON de intenção, JSON
  NÚMERO `"42"` (o detector diria Text — o seam remove a adivinhação), binário
  não-UTF8 e vetor da era — todos DECLARADOS; IA-B consome os hits TIPADOS
  (`content_type` declarado vence, `payload_type`, `rel`, `matched_terms`),
  parseia JSON verbatim, segue `rel=` e re-lê o payload do primário, consome o
  binário cru pela key (nunca `from_utf8_lossy`). Determinístico (InMemory,
  sem LLM, embedding LCG do exemplo). Exit 0 sse 16/16.
- **MCP ergonomics (instalação Cursor/Windows)**: [`docs/MCP.md`](docs/MCP.md)
  (guia completo), [`.cursor/mcp.json`](.cursor/mcp.json) +
  [`scripts/mcp-server.ps1`](scripts/mcp-server.ps1) /
  [`scripts/mcp-server.sh`](scripts/mcp-server.sh) (launchers stdio via binário
  release — não dependem de `cargo` no PATH do IDE), [`scripts/mcp-smoke.sh`](
  scripts/mcp-smoke.sh) (23 tools + `era_report` + schemas + `health`
  onboarding), step de smoke no CI, [`CONTRIBUTING.md`](CONTRIBUTING.md)
  (identidade Git + gates locais).
- **MCP `health` onboarding**: JSON com `db_path`, `embedder`, dims indexadas,
  `mcp_tool_count`, `mcp_contract_version`, passos iniciais e link para
  embedder HTTP (`examples/embedder_http.rs`).
- **`mcp_actionable_error`**: erros de dim/era apontam `era_report`; erros de
  embedding citam contrato same-model-on-write-and-query.

### Changed
- **MCP `remember(type=)`** (item 2): declara o tipo no write (schema enum).
- **MCP `format=json`** (item 1): recall/recall_temporal/recall_entities/
  rag_context devolvem hits ESTRUTURADOS
  (`[{key,text,dist,score,path,type,dim,matched_terms,validity,rel,
  provenance}]`) com strings ESTÁVEIS (`path= semantic|lexical|entities`,
  `type= text|json|code|embedding(bin)`). Default continua a prosa
  (invariantes de paginação preservadas).
- **MCP `rag_context`**: + `rerank=true` (item 4) e + `mode`
  (semantic/lexical/hybrid) devolvendo hits tipados no lexical/hybrid.
- **MCP `fmt_hit`** unificado p/ recall (todos os modes) + temporal +
  entities; `payload=..` só aparece quando difere de `type` (datum real ≠
  projeção).
- **`Cargo.toml` → 1.1.6**; `serverInfo.version` → 1.1.6; README checklist
  pós-clone; docs de versão alinhados (`VERSIONING.md`, `docs/api.md`).

### Fixed
- **BUGFIX companion L5 (bughunt #13)**: o lookup do texto companion fazia
  `sk.replacen("/L4/","/L2/",1)` — no-op para keys `md/L5/` → o batch lia o
  PRÓPRIO doc L5 e projetava floats como prosa lossy. Agora `companion_key()`
  mapeia L4 E L5 → `md/L2/<id>`; sem companion, o tipo cai para o payload e o
  texto fica vazio (batch com texto vazio NÃO sobrescreve o tipo).
- **`LexicalIndex::search`** agora retorna `(key, score, matched_terms)` —
  termos da query que casaram, deduplicados por doc.

## [Unreleased] — v1.1.5 (era guard + era_report)

The write side of ADR-0007 hardened (guinea-pig path: the agent hits S1 on
query; now the WRITE is loud too and the DB tells the managing LLM exactly
what to do + how much it costs).

### Added
- **Write-side era guard (ADR-0007)**: `remember_semantic` rejects an
  embedding whose dimension is outside `indexed_dims` on a LIVE corpus with
  `SgdbError::Invalid` (message cites the era + `era_report()`; NOTHING is
  written — the BQ width-lock would truncate the new vector silently,
  bughunt #11). The first write of an EMPTY DB defines the era (a fresh DB
  per era remains the free path). Deliberate migration uses the raw path
  (`db.put(MemoryDoc)` + `quantize_f32` + `rebuild_indices()`) — the guarded
  API deliberately does NOT serve it.
- **`Sgdb::era_report()`/`era_report_lines()`** (`src/era.rs`, no_std-safe):
  read-only diagnostic that reports the corpus era state — indexed dims,
  per-dim doc counts (L4+L5 embedding-declared, same rule as `index_doc`),
  BQ width lock, `/L2/` companion coverage + text bytes (migration
  viability), verdict `empty`/`ok`/`mixed_dims`, the ADR plan, and the
  ESTIMATED db-side migration cost (`estimate_era_migration`: the measured
  formula from BENCHMARKS.md §Era applied to the real totals, ~86 µs/doc).
  The MODEL-side cost is external: the report hands over
  `docs_to_reembed`×`text_bytes` for the LLM to multiply by its own model's
  throughput/price. The core does not decide — it reports.
- **MCP `era_report` tool**: read-only (tool 23); the manager LLM calls it
  after an S1/write-guard error to decide migrate/keep/new-base.

### Changed
- S1 query error message now points at `era_report()`.

## [Unreleased] — v1.1.4 (memory landscape, item 1–10)

Ideas ported from the memory-landscape benchmark (mem0/mempalace/Zep/Letta/
Supermemory/cognee — see `docs/memory-landscape.md`).

### Changed
- **ADD-only is now an official contract** (item 1, from mem0): the BQ is
  append-only — new facts accumulate and confront the existing pool via
  deterministic ranking, never by silent overwrite. Conflict resolution is a
  retrieval-time concern (`recall_weighted`/`supersede`/`resolve_conflict`),
  not a write-time mutation. This was the behavior all along; it is now
  documented so callers can rely on it (see AGENTS.md §ADD-only).

### Added
- **`Sgdb::set_scope`/`scope_of` + recall scoping** (item 7, from mem0
  multi-tenancy): `MemoryMeta.scope: String` (MDM1 v4 — migration is
  explicit; v1/v2/v3 records decode with `scope = ""`). The scope filter runs
  INSIDE the candidate pool of `recall_impl`: a scoped memory never competes
  for top-k slots of another scope, and the unscoped global recall does not
  leak scoped memories (mem0's implicit null-scoping). New surface:
  `recall_scoped`/`recall_scoped_historical` + `Sgdb::set_scope`/`scope_of`.
  MCP `remember` gained `scope=`, `recall` gained `scope=`.
- **Retrieval modes** (item 8, from cognee `search_type`): `recall` in MCP
  now accepts `mode` = `semantic` (default, BQ+FP32), `lexical` (BM25 over
  L2/L3 texts, no embedding required) or `hybrid` (semantic first, then
  non-duplicated lexical). New core surface:
  `recall_lexical_scoped(_historical)`/`recall_hybrid_scoped`; the lexical
  and hybrid paths now honor the same scope filter as `recall` (they leaked
  scoped memories before). Companion `/L2/` docs resolve their effective
  scope from the primary `/L4/`/`/L5/`/`/L3/` doc (`Engine::effective_scope`).
- **Temporal-intent retrieval** (item 9, from mem0/Graphiti bi-temporal):
  `Sgdb::recall_temporal(query, k, at, w_sem, w_time)` re-ranks the
  semantic pool by proximity to the intent instant `at` — memories VALID at
  `at` (validity window covers it) rank first, memories that did not apply
  drop out, windowless memories fall back to recency relative to `at`.
  Answers "quando mudou X?" / "qual era o estado em T?". Scoped variant:
  `recall_temporal_scoped`. MCP tool `recall_temporal` (with `at`).
- **1-hop entity recall** (item 10, low-cost/low-risk port): named entities
  as an explicit, caller-supplied metadata seam — `MemoryMeta.entities:
  Vec<String>` (MDM1 v5 — migration is explicit; v1–v4 records decode with an
  empty list). The core NEVER extracts entities from text (same contract as
  `Embedder`: whoever supplies them uses the SAME strings on write and query).
  Derived `entity_index` (entity → storage keys, rebuilt from `sys/meta/` on
  open, maintained by `persist_meta`/`write_meta`, cleaned on `delete`).
  New surface: `Sgdb::set_entities`/`entities_of`/`recall_entities`
  (`_historical`/`_scoped`/`_scoped_historical`), ranked by overlap desc →
  importance desc → key asc. MCP `remember` gained `entities=`, new tool
  `recall_entities` (with `scope`/`historical`).
- **Agent decision protocol v2 (P1–P6)** (`examples/agent_protocol.rs`, now 23
  self-checks): the research-backed discipline for USING memory (SmartSearch
  2603.15599, MemoryArena 2602.16313, "Memory for Autonomous LLM Agents"
  2603.07670, FSFM 2604.20300). P1/P5 — `rerank_gate`: hybrid pool
  (semantic BQ ∪ lexical) re-ranked by lexical grounding BEFORE compiling the
  prompt (the "compilation bottleneck": recall 98.6% but only ~22% of gold
  evidence survives truncation without reranking); exact facts stay VERBATIM
  in L2 (`remember_episodic`) because the BQ only indexes L4/L5 — the lexical
  path recovers them (verbatim > abstraction, MemoryArena). P2 —
  `remember_fact_checked`: write-path filter that proves via the 1-hop entity
  index whether `subject predicate` already exists — identical object → DEDUP
  (no version bump, no maintenance churn), changed object → write (version
  bump, stable identity). P3 — `store_reflection` grounds every lesson in ≥1
  episodic evidence (`DerivedFrom` + `Supports`, auditable trail) and
  `recheck_for_contradiction` actively searches for evidence AGAINST the
  belief (`Contradicts` — anti self-reinforcing-error). P4 — `open_session`
  runs `expire_old` on open (FSFM/Ebbinghaus) and `recall_temporal` answers
  "qual era o estado em T?" (window covering `at` = penalty 0). P6 —
  `open_session` loads the scope's LATENT constraints via `recall_scoped`
  (the environment does not restate them — MemoryArena); global recall never
  leaks scoped memory.
- **`examples/memory_arena_eval.rs` (P7)**: a MemoryArena-style evaluation of
  memory UTILITY (not recall): a memory–agent–environment loop over
  interdependent multi-session subtasks measuring SR (binary success rate)
  and sPS (soft progress). Config A (naive hoarder: global, semantic-only,
  append with timestamps) vs Config B (protocol v2). Section 1 — static
  recall quiz: BOTH saturate 3/3 (memorization alone does not discriminate,
  the LoCoMo effect). Section 2 — three agentic tasks: B 3/3, A 0/3 (scoped
  shopping constraint, exact verbatim intermediate value, current state after
  lifecycle update). Deterministic (InMemory, no LLM); exit 0 iff the quiz
  ties AND SR(B) > SR(A) AND sPS(B) > sPS(A).
- **Model eras + era migration (ADR-0007)** (`examples/era_migration_bench.rs`):
  the embedding model is an **era invariant per corpus** — the S1 guard checks
  DIMENSIONS, not model identity, so same-dim model swaps are silently
  undetectable, and `BqFlatIndex` locks `words_per_vec` on the first insert
  (bughunt #11) — writing a different-dim embedding into a live BQ silently
  truncates it. The ADR codifies the switch policy (new DB file per era, or an
  explicit re-embed migration) and the benchmark measures the migration cost
  (N=2000, FileStorage): payload rewrite ~72 µs/doc, `rebuild_indices()` ~50 ms,
  scan/text-read negligible, all invariants asserted (width-lock trap
  reproduced, `memory_id` stable across overwrite, 40/40 resurrected recalls,
  era-OLD queries now fail loudly via S1, lexical still recovers old text,
  `validate()` clean).

### Fixed
- **MDM1 v4 decode**: the `last_reinforced` branch (v3) never advanced `off`
  after reading the u64 — harmless while it was the last field, but the v4
  `scope` field read from the wrong offset. Same discipline as the
  `metaflag=0` bug: every flag branch must advance `off` (regression:
  `meta_roundtrip` with non-empty scope).
- **MDM1 v4 decode (bis)**: the `scope` branch read `off..off+slen` but never
  advanced `off` past the scope bytes — harmless while v4 was the last field,
  but the v5 `entities` field read from the wrong offset. Same discipline:
  every field branch advances `off` (regression: `meta_roundtrip` with
  entities).
- **no_std gate**: `profile` used `std::cmp::Ordering` (pre-existing, item 5)
  — now `core::cmp::Ordering`.
- **Scope durability** (item 7 hardening): regression
  `scope_persists_across_reopen_and_rebuild` proves `MemoryMeta.scope` (MDM1
  v4, `sys/meta/`) survives disk reopen AND index rebuild — the filter never
  "forgets" tenants after a restart.
- **Agent decision protocol** (`examples/agent_protocol.rs`): the discipline
  of using the DB for decisions, encoded as reusable functions + 12
  self-checks. Ontology of entities (canonical `kind/name` strings, same on
  write and query), structured `Fact {subject, predicate, object}` +
  verbatim via `remember_episodic`, provenance-weighted evidence
  (`recall_weighted` with strong w_imp pulls the trustworthy memory ahead of
  the legacy one), memory lifecycle (`learn_fact` supersedes the old fact,
  positive feedback, periodic `expire_old`) and a two-pass protocol
  (`gather_evidence` collects without writing; pass 2 records the learning).
  Golden rule: a memory from another scope is NEVER evidence (filtered in
  every recall). Exit code 0 iff all checks pass.

## [Unreleased] — v1.1.3 (WIP)

Co-author ergonomics (S1–S5): the things that would annoy me as an agent
using this DB for real.

### Added
- **`Sgdb::indexed_embedding_dims()`** (S1): dimensionalities (nº of f32) of
  the embeddings currently indexed in the BQ — derived from L4/L5 payloads,
  rebuilt on remount.
- **`examples/embedder_http.rs`** (S2): the `Embedder` trait plugged into a
  real HTTP endpoint, end-to-end, with zero new deps (raw HTTP/1.1 via
  `std::net` + the existing `serde_json` dev-dep). Ships a self-contained mock
  embedding server (thread-local) plus an `HttpEmbedder` that POSTs text and
  parses the JSON response — the stand-in for BGE/OpenAI/ONNX behind an HTTP
  gateway. Proves the same-model contract (write+query through HTTP, 8 dims)
  and the S1 guard (a 256-dim demo query against an 8-dim corpus → `Invalid`).
  `cargo run --release --example embedder_http` → 4/4 PASS, exit 0.
- **Proactive BQ reclamation** (S4): `Sgdb::reclaim_bq_orphans(threshold)` +
  `BqFlatIndex::retain`. The BQ flat is append-only — physical `delete`
  left orphan ids in the index (harmless — recall skips them — but they
  inflated the candidate pool). `Sgdb::delete` now recompacts on the spot
  once orphans cross `DEFAULT_BQ_ORPHAN_THRESHOLD` (64) in `limits.rs`;
  `threshold = 0` always recompacts. Regression:
  `reclaim_bq_orphans_recompacts_after_delete`.

### Changed
- **`recall`/`recall_historical`/`recall_weighted` no longer return hamming
  noise on dimension mismatch** (S1): if the query dims match NONE of the
  indexed embeddings (e.g. 4-dim agent vector vs 256-dim demo), the recall
  returns `SgdbError::Invalid` with an actionable message instead of silently
  returning garbage — the P4 contract ("same model on write and query") is now
  enforced loudly. Text-payload L4/L5 docs (no bitvec) don't feed the
  detection (they're noise, not a dimension). Regressions:
  `recall_dim_mismatch_is_loud_not_silent`,
  `recall_dim_mismatch_survives_rebuild`.
- **`recall` companion texts load in batch** (S3): `Hit.text` was filled with
  one `get_by_storage_key` per hit — N×(doc NMD1 + `sys/meta/`) reads, even
  though the companion text needs no meta. New `Engine::get_texts_batch`
  reads all companion keys in one deduplicated pass (payload only, no
  `attach_meta`). Same contract, fewer reads. Regression:
  `recall_companion_texts_batch_parity`.
- **MCP `recall` pagination is lazy** (S5): the server fetched a hard-coded
  top-100 and paginated over it — fixed cost on every page plus an
  artificial 100-hit ceiling. It now computes only `off+size+1` hits for the
  requested page (the `+1` is a sentinel that makes a full page report a
  `nextCursor`). Deterministic top-k (score, key) means each lazy page slices
  the same ranking as the full fetch. Hot test phase 4c (60/60) exercises the
  real handler: page 1 = 2 hits + `nextCursor`, page 2 follows it with no
  repeats. Regressions: `lazy_recall_pages_match_full_topk` (server),
  hot-test phase 4c (client).
- Matrix: 197+1 / 243+1 / 151+1 tests (default / p2p / no-default).
- Hot test: 60/60 exit 0 (new phase 4c).

## [1.1.2] — 2026-08-14

Guinea-pig plan (v1.1 P1–P4): the fixes for what irritated me using it.

### Added
- **`Sgdb::associate_checked`** (P3): defensive variant of `associate` that
  validates BOTH sides exist (ghost key → `Err`, no orphan `sys/rel/`). The
  raw `associate` keeps the design (relation affirmed by the upper layer).
  Regression: `associate_checked_rejects_ghost_keys_no_orphan_relation`.
- **`neural_sgdb::Embedder` trait + `DemoEmbedder` + `demo_embed`**
  (P4, `src/embedder.rs`): `no_std`-safe, zero-dep seam for plugging a real
  embedding model (BGE/OpenAI/ONNX) without touching the core. The MCP server
  now accepts agent-supplied `embedding` in `remember`/`recall`/`rag_context`
  payloads (real-model path), falling back to the configured embedder
  (`NEURAL_SGDB_EMBEDDER`, default demo trigram). Hot test: +4 checks
  (embedding do agente grava/busca, contrato dimensional, caminho demo) —
  **49/49 exit 0**.

### Changed
- **`Sgdb::resolve_known_key`** (P1): raw keys now resolve to the existing
  canonical storage key by deterministic layer priority (L4 semantic first) —
  `meta`/`set_importance`/`set_confidence`/`reinforce`/`add_parents`/`forget`/
  `explain`/`transfer_to`/`merge_memories`/`supersede`/`get_state`/
  `set_state`/`memory_id`/`version_of`/`lineage`/`set_validity`/`validity_at`/
  `invalidate`/`delete`/`export_record` no longer silently miss with the right
  key and wrong form. `ensure_meta` errors now carry the canonical-key hint.
  Regression: `resolve_known_key_finds_layer_for_raw_key`.
- **`recall_weighted` now uses DOC importance** (P2): the score uses
  `Hit.provenance.importance` (from `set_importance`/`reinforce`) converted to
  the penalty space (`1 − imp`); records without meta fall back to the layer
  default. The name now tells the truth. Regression:
  `recall_weighted_uses_doc_importance_not_layer`.
- Matrix: 193+1 / 239+1 / 148+1 tests (default / p2p / no-default).

## [1.1.1] — 2026-08-14

### Added
- **`examples/audit.rs`** — the Cognitive QA audit, the mission test
  ("returns MEMORIES, not data"): 3 batteries, 59 assertions, exit 0.
  - Battery 1 (ATTACK, 23): hostile embeddings (NaN/Inf/empty), malformed
    keys (`/`, `#`, `sys/`, ART prefix-collision), invalid states, side-table
    overwrite, ghost-key relations.
  - Battery 2 (CORRUPTION, 11): deterministic bit-flip inside FileStorage
    L4 records → recovery truncates at the first invalid record; corrupted
    docs NEVER resurrect with mangled bytes; tail truncation + physical
    mid-file cut reopen cleanly; `rebuild_indices` reconciles.
  - Battery 3 (FIDELITY, 25): recall returns text + `HitProvenance` (not
    bytes); `forget` archives (history via `recall_historical`/`get`/
    `explain`, default recall ignores); `supersede` builds a DAG (lineage +
    `parent_ids`); validity window gates `recall_at`; `invalidate` = validity
    until `now` (not a state); `recall_weighted` ranks by LAYER importance
    (L4 penalty 0.0 vs L5 0.2).
- **Two more real bugs found & fixed by the audit**:
  1. `engine::set_state` accepted ghost keys for state ≠ Active, creating
     orphan `sys/state/` side-tables (validate flagged them) — same family
     as the hot-test MCP bughunt. Now rejects no-doc keys with `Invalid`
     BEFORE writing; `Active` stays remove-only (supersede marks new→Active
     before it exists). Regression: `set_state_rejects_ghost_key_no_orphan_
     side_table`.
  2. `validate()` BQ count only counted `md/L4/` but `put_inner` indexes
     L4 **and** L5 (bitvec or payload ≥4B reinterpreted as f32) — a legit
     L5 procedural embedding broke validate() with a false positive. Rule
     replicated exactly. Regression: `validate_accepts_l5_procedural_
     embedding`.

### Changed
- Matrix: 186+1 / 232+1 / 141+1 tests (default / p2p / no-default).

## [1.1.0] — 2026-08-13

### Added
- **`Sgdb::health()` / `Sgdb::validate()`** (P2-3): `ready()` (hardcoded
  `true`) replaced by observable `HealthReport` + aggregated integrity checks
  (see P2-3 entry below). New public types `HealthReport`, `ValidateIssue`.
- **MCP `health`/`validate` tools** (`examples/mcp_server.rs`).
- **`examples/signed_peer.rs`** — signed-transport reference flow.
- **`examples/mesh_simulation.rs`** — layered multi-AI telepathy (P2-5).
- **`examples/mcp_client.rs`** + **`docs/hot_test.md`** — the Hot SGDB Test:
  the agent as guinea pig driving the MCP server like an IDE (45 assertions,
  10 phases, cross-process persistence). Found and fixed two real bugs:
  (1) `remember` returned the raw `mcp/...` key that `resolve_storage_key`
  mapped to `md/mcp/...` (nonexistent) — side-table orphans were silently
  created (caught by `validate`!); now returns the full `md/L4/...` key and
  `recall` prints `h.key | text`. (2) `demo_embed` was position-dependent
  (seed mutated per n-gram window), so the same trigram at different offsets
  landed on different bins and keyword recall failed (`d≈1.0`); now
  position-independent.

### Changed
- `MemoryDelta`/`MemorySnapshot` now carry `Vec<MemoryRecord>` (v0.6
  breaking change already documented; kept here for release history).
- Matrix: 182+1 / 228+1 / 139+1 tests.

### P2 — Governance & security hardening (2026-08-13)
- **CRDT convergence in random topologies (P2-1)**: LCG-generated directed
  meshes (ring spine + random edges) converge to byte-identical content
  records; partitions/rejoins preserve concurrent writes with no lost
  versions. Documented semantics: `node_versions` is gossip knowledge (not
  converged state); `ConflictRecord` is LOCAL merge evidence (not a
  replicated unit) — content converges, authors keep their own values.
  API unchanged (tests only).
- **Governance docs (P2-2)**: new `SECURITY.md`, `VERSIONING.md`,
  `MIGRATIONS.md`, `ROADMAP.md` and `docs/adr/` (index + template + ADRs
  0001–0006) capturing the zero-deps/no_std contract, BQ-vs-FAISS, side-table
  metadata, byte-contract formats, ART prefix-key rejection and the
  no-crypto-in-core trust seam.
- **Health/validate + signed-transport reference (P2-3)**: `ready()` (hardcoded
  `true`, low value) replaced by `Sgdb::health()` (observable `HealthReport`:
  backend, node_id, storage probe, doc/BQ/RAM counts, open conflicts) and
  `Sgdb::validate()` (aggregated integrity checks: storage `md/` walk + NMD1
  decode + ART/BQ index cross-check + side-table orphan detection — returns
  every issue, empty = healthy). Both `no_std`-safe. Crypto stays OUT of the
  core: a reference signed-transport flow test (`trust.rs`, p2p) proves the
  `Signer`/`TrustStore`/`SignedEnvelope` seam end-to-end (sign → envelope →
  verify → reject tampered payload → reject untrusted peer) — the host plugs
  real Ed25519/HMAC at the boundary (ADR-0006).
- **Layered multi-AI telepathy simulation (P2-5)**: honest deterministic
  stubs (no LLM/real embeddings) demonstrate the memory substrate: 8 agents
  in 5 cognitive layers (L1 surface → L5 consolidation/identity) on a
  directed mesh; an "external AI" writes at L1, each layer answers via its
  own recall, telepathy (anti-entropy) propagates L1→L5, and a deep layer
  recovers by semantic recall the exact memory that entered at L1 (seed
  102 → "deploy quebrou a CI"), consolidates it, and re-converges to
  byte-identical content with fixed point. New p2p test
  `layered_ai_telepathy_mesh` + runnable `examples/mesh_simulation.rs`
  (`--features p2p`). API unchanged (tests + example only).
- **Central wire-codec fuzz harness (P2-4)**: `src/wire_fuzz.rs` closes the
  "fuzz-tested" promise from `docs/api.md` with ONE deterministic LCG harness
  (zero deps) over all 8 wire types — NMD1 (`MemoryDoc`), MDR1
  (`MemoryRecord`), MDM1 (`MemoryMeta`), CFL1 (`ConflictRecord`), MDLT
  (`MemoryDelta`), MSNP (`MemorySnapshot`), `SignedEnvelope`, `CrdtState`
  (last 4 p2p-gated). Properties per type: never-panic on random bytes
  (lengths 0..128 ×8 rounds), `decode∘encode` roundtrip (500 LCG samples),
  truncation safety on every prefix of a valid encoding, and
  corrupt-magic/version → `Err`, never panic. Post-audit regression pass:
  full matrix green (bughunt oracle #1–#11 re-verified).
- **MCP health/validate tools (P2-3 surface)**: `examples/mcp_server.rs` now
  exposes 2 read-only tools — `health` (observable `HealthReport`: backend,
  node_id, storage probe, doc/BQ/RAM counts, open conflicts) and `validate`
  (integrity issues aggregated from `Sgdb::validate`; empty = healthy) — so
  agents monitoring the DB get immediate observability over MCP.
- **Signed-transport example (ADR-0006)**: `examples/signed_peer.rs` (p2p)
  is the documentary "where to plug real crypto" runnable — proves the full
  reference flow end-to-end with the `HmacFnvSigner` demo: sign payload →
  `SignedEnvelope` → verify → reject tampered payload → reject untrusted peer
  via `TrustStore`, while `CrdtMemorySync` stays crypto-free. Production swap:
  implement `trust::Signer` with Ed25519/HMAC at the transport boundary.

### P0 — Hardening & tooling (delivered 2026-08-13)
- **Docs aligned to v1.0.0**: README, docs/api.md, CHANGELOG, MCP
  ServerInfo, tickv module docs, storage architecture — test counts, tool
  count (13), checkpoint/GC claims now match the code (P0-1/2/3).
- **Clippy zero-warnings** across all targets/features (P0-5): 13 files
  cleaned (needless loops, manual find, doc-list indentation, `?` blocks,
  `is_empty`, type aliases, struct-update Default, SIMD loops). New gate:
  `cargo clippy --all-targets --all-features -- -D warnings`.
- **CI gates** (P0-4): added `cargo test --no-default-features`, clippy
  `-D warnings`, and `cargo doc --no-deps` (RUSTDOCFLAGS `-D warnings`) to
  `.github/workflows/ci.yml`. `cargo fmt` intentionally NOT gated (repo not
  rustfmt-clean).
- **MCP paginate overflow** (P0-8): `paginate` clamps `pageSize` to
  `MAX_PAGE_SIZE=1000` and uses saturating offset arithmetic — hostile
  `pageSize` can no longer panic the server. Regression test added.
- **Arbitration empty-scores panic** (P0-9): `HeuristicArbitration` returns
  `Escalate` when a conflict has records but no candidates (empty `scores`)
  instead of panicking on `scores[0]`. Regression test added.
- **FileStorage recovery sweep test** (P0-7): open() recovery truncation
  verified deterministic for every cut offset (preserves complete records,
  truncates to `valid_end`, never panics).
- **SAFETY comments + differential SIMD test** (P0-10): all 9 unsafe sites
  documented (hamming_dispatch.rs ×7, art.rs ×2); new
  `differential_scalar_vs_all_kernels` proves scalar == AVX2 == AVX-512 over
  17 lengths + unequal-length pairs. `hamming_scalar`/BQ have no remaining
  clippy/lint issues.
- Matriz: default **157+1**, p2p **192+1**, no-default **114+1**,
  `x86_64-unknown-none` ok, clippy `-D warnings` ok, doc `-D warnings` ok.

## [1.0.0] — 2026-08-13

### v1.0 — Arbitration + trust seam + observability (Phase 16/28/32)
- **Arbitration layer** (`src/arbitration.rs`) — pluggable policy, NO LLM in
  core: `ArbitrationPolicy` trait (prefer/invalidate/merge/escalate by
  confidence/importance/recency) + `Arbitrator::arbitrate(db, conflict)`
  returning a structured `ArbitrationDecision` (winner, action, reasons).
  Deterministic, evidence-driven — the cognitive layer stays a consumer, the
  core never decides semantic truth.
- **Trust seam** (`src/trust.rs`, Phase 23/28) — `Peer` (node_id + identity +
  auth status + trust level + capabilities), bounded `TrustStore` (upsert,
  revoke, set_trust, trusted_peers), `Signer` trait with `HmacFnvSigner`
  DEMO (keyed FNV-1a, explicitly non-cryptographic — production hosts plug a
  real Ed25519/HMAC at the transport boundary; the core stays clean).
- **Observability** (`src/metrics.rs`, Phase 32) — structured counters wired
  into Sgdb: `memory_writes`, `recalls`, `lifecycle_transitions`,
  `conflicts_detected/resolved`, `replication_sent/received/rejected/stale/
  duplicate`, `clock_changes`, `storage_recoveries`, `index_rebuilds`;
  `db.metrics().snapshot()` for monitoring/diffing. `LifecycleReport` now
  carries `transitions`.
- Testes (+8 default, +4 no_std): `trust.rs` (bounded upsert, revoke,
  signer tamper/determinism), `metrics.rs` (snapshot), `sgdb.rs` (writes/
  recalls/lifecycle counted), `arbitration.rs` (4 policies under `p2p`).
  Matriz: default **155+1**, p2p **189+1**, no-default-features **113+1**,
  `x86_64-unknown-none` ok.

### v0.9 — Conflict model + reinforce + cognitive API + MCP surface (Phase 14/15/17/23)
- **First-class conflict model** (`src/conflict.rs`, `ConflictRecord`, `ConflictStatus`) — deterministic `conflict_id` (FNV-1a 128 sobre subject+candidates ordenados), re-merge upserta (nunca duplica). Persistido em `sys/conflict/<id>` com evidência completa: `records: Vec<Vec<u8>>` (MDR1 dos candidatos paralelos a `candidates`) — a resolução NÃO depende de re-buscar o nó remoto (item 14: conflict preservation).
- **`Sgdb::merge_remote` grava conflito** — branch CONCORRENTE: paraleliza (vid, MDR1) dos candidatos, ordena, deduplica; nós fonte únicos; upsert idempotente.
- **`resolve_conflict(cid, winner_vid)`** — decisão EXPLÍCITA da camada superior: importa o record do vencedor (via evidência), vira versão corrente do slot, perdedores viram `parent_ids`; conflito marcado `Resolved` (idempotente). Nenhuma decisão semântica no core (item 15/21).
- **`conflicts()` / `conflict(id)` / `dismiss_conflict(id)`** — enumeração e limpeza explícita.
- **`reinforce(key, delta)`** — `importance += delta` (clamp [0,1]), `last_reinforced = own_counter`. MDM1 v3 (decode retrocompatível v1/v2). Não ticka relógio — metadado cognitivo local.
- **`forget(key)`** — ARQUIVA (preserva história; recall default ignora).
- **`explain(key)` → `MemoryExplanation`** — machine-readable: state/layer/importance/confidence/source/version_id/parents/validity/children/last_reinforced (roadmap §17).
- **`transfer_to(key, target_layer)`** — move camada com linhagem: parent_ids + relation `derived_from`; fonte `Archived` (nada deletado).
- **`merge_memories(a, b, target)`** — C nasce com `parent_ids=[A,B]`, payload concatenado, importance/confidence = max. Fontes intactas (roadmap §16).
- **`engine.add_parents` / `engine.scan_versions` / `engine.own_counter`** — helpers internos.
- **`engine` conflict side-tables** — `put_conflict`, `get_conflict`, `list_conflicts`, `delete_conflict` (sys/conflict/).
- **MCP server** (`examples/mcp_server.rs`) expõe 11 tools cognitivas: `explain`, `reinforce`, `forget`, `associate`, `related_to`, `contradicts`, `supersede`, `conflicts`, `resolve_conflict`, `merge_memories` + `recall` com proveniência por hit (state/imp/conf/src). ServerInfo v0.9.0.
- **Bug fix**: MDM1 decode — `off += vid_len` ausente no branch `ver >= 2` (latente desde v0.7; o field v3 `last_reinforced` expôs).
- Testes (+10 default, +3 p2p, +2 no_std): `conflict.rs` (roundtrip open/resolved, determinismo de id, fuzz decode), `sgdb.rs` (reinforce clamping, persistência across reopen, concurrent merge cria conflito, resolve importa vencedor + preserva loser + idempotente, dismiss remove registro, merge_memories com parents, forget arqueia, explain expõe lineage, transfer_to move layer, `v0.9` tests). Matriz: default **147+1**, p2p **177+1**, no-default-features **105+1**, `x86_64-unknown-none` ok.

### v0.8 — L6 associations + provenance-aware recall + lifecycle engine (Phase 8/9/15/16)
- **L6 associative memory** (`RelationKind` + `associate`/`related_to`/
  `causes`/`supports`/`contradicts`/`derived_from`) — topologia cognitiva
  memória-NATIVA: side-table `sys/rel/<kind>/<a>#<b>` (storage = fonte da
  verdade) + índice ART forward/reverse (derivado, reconstruído no rebuild,
  removido no delete — memória morta não mantém topologia). Relações
  sobrevivem a reopen; `#` é separador reservado (rejeitado na entrada).
  NENHUMA inferência: a camada superior afirma, o SGDB armazena.
- **Provenance-aware recall (P0-9b)** — o recall default agora devolve só
  memórias **ATIVAS**: `Superseded`/`Archived`/`Decayed`/`Invalidated` são
  filtradas ANTES do ranking (não consomem vagas do top-k) — memória
  superseded nunca se finge de ativa (item 13). `recall_historical` e
  `recall_lexical_historical` incluem as inativas com `provenance.state`
  exposto (histórico explícito). `recall_at` continua compondo validade.
- **`MemoryLifecycle` determinístico** (`src/lifecycle.rs`, P0-8) —
  `tick(db, now)` sem relógio de parede oculto nem thread; `LifecycleConfig`
  + `LifecycleReport` estruturado (observabilidade). Transições: L1→L2
  commit (origem Archived), L2→L3 promoção por importância+idade, L3→L4
  semanticização heurística (L4 nasce SEM bitvec — embeddings são da camada
  superior; o core nunca gera representação semântica), L4→L5 NUNCA
  automática (HITL), decay configurável (Decayed, nunca delete) e archive
  de superseded envelhecido. Toda promoção registra `parent_ids` + relação
  L6 `derived_from` (DAG + topologia). Idempotente: fonte só promove se
  `Active`.
- **`Sgdb::add_parents`** — anexa `parent_ids` à meta (linhagem; base da
  fusão do v0.9).
- Testes (+10 lib, +5 no_std): relações (direções, determinismo, reopen,
  delete limpa topologia, derived_from, chave `#` rejeitada), recall
  active/histórico (semântico + lexical), lifecycle (commit idempotente,
  promoção por idade, semanticização com linhagem, decay sem delete,
  archive, determinismo, contador explícito). Matriz: default **136+1**,
  p2p **163+1**, no-default-features **95+1**, `x86_64-unknown-none` ok.

### v0.7 — Causal DAG + anti-entropy (Phase 3/6)
- **Anti-entropy de verdade (P0-7, Phase 6)** — o mesh não faz mais
  diff/pull doc-a-doc: cada ronda **anuncia o clock completo** (próprio +
  relayado — `CrdtMemorySync::announce`) e cada nó puxa SÓ a **faixa causal
  faltante** do peer (`known+1..=v` por nó), localizada pelo novo índice
  `(node, counter) → storage keys` (`AiosDatabaseEngine::clock_index`,
  `keys_for_clock`; derivado, reconstruído no rebuild, removido no delete).
  Versões e docs atravessam nós intermediários (gossip/relay); entrega
  duplicada/atrasada/fora-de-ordem é idempotente.
- **Estado de replicação DURÁVEL (P0-11)** — `CrdtState` (node_id +
  contadores + versões conhecidas, wire "CRDT" bounds-checked) com
  `state()`/`restore()`; restore recusa identidade alheia (nunca adota
  node_id de outro nó); persistível via escape hatch `Sgdb::read_side_bytes`/
  `write_side_bytes` (`sys/…`). Um nó reiniciado não regride o relógio nem
  re-anuncia versões antigas como novas.
- **Um write lógico = uma versão causal** — `remember_semantic` grava o
  companion de texto L2 sob o MESMO contador do L4 (`put_companion`): antes,
  cada put tickava o relógio e o contador do doc divergia da versão do CRDT
  (o pull direcionado perdia docs). `CrdtMemorySync::node_id()`/`known_clock`
  públicos.
- Testes (+5 p2p, +4 default/+5 no_std pelas novas APIs no core):
  `crdt_state_roundtrip_and_restore` (truncamento em todo ponto, restore
  recusa node_id alheio), `restart_preserves_clock_no_regression`,
  `versions_relay_through_intermediate_node` (gossip A→C→B sem aresta
  A→B), `directed_pull_fetches_full_version_range` (peer entra depois de 3
  escritas e puxa 1..=v). Matriz: default **126+1**, p2p **153+1**,
  no-default-features **86+1**, `x86_64-unknown-none` ok.

### v0.7 — Causal DAG (per-version identity) (Phase 3)
- **Identidade POR VERSÃO** (`MemoryMeta.version_id`, wire **MDM1 v2** com
  decode retrocompatível de v1 — migração explícita: version_id = memory_id):
  `memory_id` continua sendo a identidade estável do SLOT (layer,key);
  `version_id` identifica a VERSÃO corrente do DAG causal. Cada put local que
  muda o slot avança `version_id` e registra a versão anterior em
  `parent_ids` (linhagem causal).
- **Índice reverso `sys/version/<version_id>`** → (storage key + meta DA
  PRÓPRIA versão) — base de lineage consultável; derivado (escrito no
  persist_meta/ensure_meta, reconstruído no rebuild, removido no delete).
- **`Sgdb::version_of(key)`** e **`Sgdb::lineage(key) -> Vec<LineageEntry>`**
  — caminha o DAG para trás (parent mais recente, guarda de ciclos);
  `LineageEntry` expõe version_id/memory_id/storage_key/source/created_tick/
  parents (ramos de merge exploráveis pelo caller). `supersede` agora linka a
  VERSÃO corrente (não só o slot); `HitProvenance` ganhou `version_id`.
- Testes (+6 lib): overwrite cria versão nova com slot estável, lineage em
  mesma chave (multi-version), lineage cruzando chaves via supersede,
  version_id viaja na replicação e muda em overwrite local do receptor,
  persistência cross-reopen (índice reconstruído), MDM1 v1→v2 migration +
  fuzz truncado. Matriz: default **126+1**, p2p **149+1**, no-default-
  features **86+1**, `x86_64-unknown-none` ok.

### v0.6 — Memory identity + provenance + dynamic VectorClock + delta replication + layer-aware merge policy (Phase 1–5)
- **`MemoryRecord`** (`memory_doc.rs`) — memória como UNIDADE de replicação:
  doc NMD1 + estado lógico + janela de validade + meta, serializados juntos
  (wire "MDR1", bounds-checked, nunca panics). Fecha a contradição #2: o
  antigo diff/pull doc-a-doc descartava `sys/state/`/`sys/validity/` — agora
  o side-metadata viaja com o doc.
- **`AiosDatabaseEngine::export_record/import_record`** (`engine.rs`) —
  exporta/importa o record completo. Import NÃO ticka o relógio local (o
  receptor nunca vira "escritor" de memória alheia — sem inflação causal) e
  deriva identidade determinística do AUTOR do relógio para registros
  pré-v0.6 (nunca reivindica autoria local).
- **`Sgdb::export_record/import_record`** públicos + **`Sgdb::merge_remote`**
  (p2p) — merge de record remoto sob a política da camada: Applied/Stale/
  Duplicate/Conflict/Rejected; concorrentes NUNCA sobrescritas (conflito
  exposto, camada superior decide).
- **`MergePolicy`** (`crdt.rs`) — tabela explícita camada → política
  (L0 LocalOnly, L1 LocalWorking, L2/L3 MultiValueRegister, L4
  CausalLwwWithHistory, L5/L7 ControlledLww, L6 Reserved) + veredicto
  `Rejected`. Consultada em `apply_remote_version_with_policy` e no
  `merge_remote` — a regra LWW universal morreu (item 8).
- **`MemoryDelta`/`MemorySnapshot` reais** (`crdt.rs`) — agora carregam
  `records: Vec<MemoryRecord>` (não só NMD1) com codecs "MDLT"/"MSNP"
  bounds-checked; **`CrdtMemorySync::missing_after(peer)`** computa a faixa
  causal faltante (o que pedir num protocolo de delta). A substituição dos
  stubs `docs: Vec<Vec<u8>>` é quebra de API documentada (tipos marcados
  como "futuro/NÃO implementado" desde v0.3).
- **Hardening de versões** (`crdt.rs`): versão 0 (nó sem escritas) é
  ignorada — antes, um relay que só publica heartbeat virava "concorrente"
  de todos (conflito fantasma); `local_version` NUNCA adota versão de peer
  (adotar fazia um nó fresh re-broadcastar versão alheia como autoria).
- **Harness de 3 nós + partition/rejoin** (`crdt.rs` tests) — malha com
  arestas, duplicatas, atraso e partições: convergência em triângulo,
  A∥B com C-relay → reconexão preserva AMBAS as escritas concorrentes,
  entrega duplicada/atrasada idempotente, nó novo (restart) alcança tudo,
  sync repetido é ponto-fixo. Testes de propriedade: merge associativo,
  `missing_after`, política exaustiva, codecs malformados (fuzz LCG).
- **`examples/p2p_telepathy.rs`** — pull agora via `export_record` +
  `merge_remote`; cenário novo: A supersede + marca validade, B vê
  estado/validade/lineage replicados.
- Matriz: default **120+1**, p2p **143+1**, no-default-features **81+1**,
  `x86_64-unknown-none` ok.
- **`VectorClock` dinâmico** (`memory_doc.rs`) — fast path de 8 nós em arrays
  fixos + `overflow` para nós além do 8º; `set_counter` = registro dinâmico
  de nós (política bounded: máx. 248 no overflow); `happens_before`/
  `concurrent`/`merge`/igualdade consideram fixos + overflow. O NMD1
  continua 72B fixos byte-idênticos ao OS (o overflow persiste em
  `sys/meta/` e é re-fundido no `get`). Testes: >8 nós, concorrência via
  overflow, merge monotônico/comutativo/idempotente, política bounded.
- **`MemoryMeta`** (`memory_doc.rs`) — identidade + proveniência compactas
  (wire "MDM1", bounds-checked, nunca panics): `memory_id` (32 hex),
  `source`, `confidence` [0..1], `importance` [0..1], `created_tick`,
  `parent_ids` (DAG causal), `clock_overflow`. Persistido em side-table
  `sys/meta/` — o NMD1 NÃO muda (decisão de formato documentada em
  `docs/api.md`).
- **`generate_memory_id`** — FNV-1a 128 bits sobre (node_id, created_tick,
  layer, key), determinístico, independente de node_id, nunca re-derivado.
  Watermark do contador próprio reconstruído no recovery (docs 72B + metas)
  garante ids monotônicos através de restarts — re-criação pós-delete não
  colide.
- **Identidade estável** (`engine.rs`) — overwrite = mesma memória: a meta
  existente vence (memory_id/source/created nunca mudam); doc replicado com
  `meta` preserva a identidade do criador; `Sgdb::put(doc)` escreve a meta
  junto (base do fechamento do gap de replicação).
- **Provenance no recall** (`sgdb.rs`) — `Hit.provenance`
  (`HitProvenance`: memory_id, layer, state, source, confidence, importance,
  created_tick, parent_ids) em `recall*` e `recall_lexical`; memórias
  superseded não se fingem de ativas (Phase 9 parcial).
- **API pública nova**: `Sgdb::memory_id/meta/set_importance/set_confidence`;
  `MemoryState::Decayed` (o estado existe; o motor de decay é fase posterior);
  `SgdbError::Invalid` (contrato: não-finita é rejeitada, fora de 0..1 é
  clampada). `supersede` agora registra `new.parent_ids += [old.memory_id]`.
- **Migração pré-v0.6**: registros antigos retornam `meta: None` até o
  próximo put/`set_importance` (que atribui identidade determinística) —
  nunca reinterpreta bytes antigos.
- Testes (+18 lib): identidade estável/colisão, meta viaja na replicação,
  contrato importance/confidence, parents no supersede, proveniência no
  recall, persistência cross-reopen (identidade + overflow do clock),
  Decayed roundtrip. Matriz: default **113+1**, p2p **125+1**,
  no-default-features **74+1**, `x86_64-unknown-none` ok.

### Maturation v0.2 (robustez, determinismo, durabilidade)
- **`Sgdb::delete`** (`sgdb.rs`/`engine.rs`) — deleção FÍSICA (tombstone +
  side-tables `sys/state|validity` + ART/lexical/id→sk), idempotente, distinta
  do estado lógico (invalidar-não-deletar). O BQ (índice flat append-only) fica
  com entradas inertes: o recall pula candidatos sem doc vivo — memória
  deletada nunca ressuscita. Testes: consistência de índices, persistência
  cross-reopen, re-add pós-delete.
- **`SignedEnvelope`** (`crdt.rs`) — envelope de transporte autenticável
  (payload + node_id + auth opaco), wire length-prefixed bounds-checked (nunca
  panics em input malformado). Fronteira de segurança explícita: o core não
  implementa crypto; `UdpTransport` segue DEMO não autenticado.
- **Recall hardening** (`sgdb.rs`) — candidatos cujo doc sumiu/corrompeu são
  pulados no `recall_oversampled` (antes caíam em fallback hamming). Estágios
  do pipeline documentados: candidate generation (BQ) → filtragem → rerank
  FP32 → finalização determinística.
- **Teste de estágios de retrieval** — caso onde hamming e cosseno FP32
  discordam (A hamming 7/cos 0.869 vs B hamming 0/cos 0.243): prova que o
  rerank reordena e que o resultado é determinístico.
- **`cargo test --no-default-features` agora passa** (58+1) — exemplos
  `bench`/`stress` ganharam `required-features = ["file-storage"]`;
  imports `alloc::vec`/`alloc::format` nos testes no_std; `unused_mut` e
  variáveis mortas limpos (deny(warnings) no no_std).
- Docs atualizadas: `docs/api.md` (API `delete` + fronteira de segurança
  CRDT), `AGENTS.md`/`README.md` (contagens de teste reais).

### Telepathy (p2p memory exchange demo)
- **`examples/p2p_telepathy.rs`** — two `Sgdb` instances exchange memories via
  CRDT version sync + diff pull (`Sgdb::get` → `Sgdb::put`): A and B converge
  with no central server. `required-features = ["p2p"]`. Demo shows concurrent
  writes being preserved (`CONFLITO` verdict), never LWW-discarded.
- **`Sgdb::put(doc)`** — public restore/import primitive (indexes any
  `MemoryDoc`), the replication hook for the pull side.

### Interface for use (study / AI-assisted IDEs)
- `MihIndex` and `LexicalIndex` now re-exported at the crate root; new
  read-only `Sgdb::bq()` accessor (feeds `MihIndex::build`).
- Crate doc is a runnable **quick tour** (doctest) covering remember/recall/
  weighted/lexical/validity/MIH — `cargo doc --open`.
- README refreshed to v0.5 (92 tests, recall variants, checkpoint/GC storage,
  MCP resources/pagination, honest bench numbers).
- `docs/api.md` "Target public API" extended with the v0.5 surface
  (`recall_oversampled`/`recall_weighted`/`recall_lexical`/`recall_hybrid`,
  validity window, `MihIndex`/`LexicalIndex`).
- Doctest exposed a real bug in `MihIndex::build` (blocks > vector width
  panicked on `vec[lo..hi]`) — fixed with a bounds guard + `break`.

## [0.5.0] — 2026-08-10

### Added (pesquisa de ponta 2026 — 10 itens, cada um com teste de medição)
- **#1 `MihIndex`** (`bq.rs`) — Multi-Index Hashing (Norouzi) sobre os bitvecs
  existentes: candidatos ∝ N/2^(bits/bloco) em vez de O(N), match exato sempre
  recuperado, ranking por hamming completo. Teste: pool < N/8 e top-1 = exato.
- **#2 ART range-scan pruning** (`art.rs`) — `scan_prefix` só desce em filhos
  que podem casar com o prefixo (poda por byte de borda + `path_matches`).
  `scan_prefix_stats` mede nós visitados: scan estreito visita < 1/3 da árvore.
- **#3 `recall_weighted`** (`sgdb.rs`) — `score = w_sem·dist + w_rec·recência
  + w_imp·importância` (padrão Mem0/MemGPT); recência do `/ts/<hex>` da key,
  importância da camada `md/LX/`. Teste: recente vence com w_rec alto; L4
  vence L5 com w_imp alto.
- **#4 `quantize_f32_centered` / `top_k_f32_centered`** (`bq.rs`) — query
  re-centrada pela própria média; bitvecs armazenados intactos. Teste: query
  com offset (+5) recupera o exato que o `sign(x)>0` perde.
- **#5 auto-oversample por dimensionalidade** (`sgdb.rs`) — `recall` usa
  ov=16 (1 word) / 8 (2-4) / 4 (≥5); BQ degrada abaixo de ~768 dims. Teste:
  recupera ~285/286 do exato em 16-dim vs o pool fixo antigo.
- **#6 invalidação in-place no `TickvFile::put`/`delete`** (`tickv.rs`) —
  `magic[3]` do record anterior vira 0 (`TKL\0`) antes do append (parity OS);
  dead-space detectável, GC-ready. Teste: bytes `TKL\0` no offset antigo.
- **#7 path lexical contextual** (`lexical.rs` + engine + `recall_lexical`/
  `recall_hybrid`) — índice invertido BM25-style (alloc-only, no_std) sobre
  textos L2/L3; recupera termos que o BQ perde (dual-path Anthropic). Teste:
  "ordenacao" acha só o doc certo; híbrido não duplica. Custo ~6µs/put.
- **#8 MCP resources + paginação + annotations** (`examples/mcp_server.rs`) —
  `resources/list`/`resources/read` (`memory://{layer}/{key}`), `nextCursor`
  opaco em recall/resources, `readOnlyHint`/`destructiveHint`/`idempotentHint`.
  Testes: parse de URI + paginação por cursor.
- **#9 janela de validade** (`engine`/`sgdb`) — side-table `sys/validity/`
  (`from ≤ now < until`), **invalidar-não-deletar** (Zep/Graphiti);
  `set_validity`/`invalidate`/`validity_at`/`recall_at`. Teste: persiste no
  reopen e `recall_at` filtra inválidos.
- **#10 delta CRDT** (`crdt.rs`) — `record_change` registra deltas; `sync`
  envia SÓ o não-visto pelo peer (`send_delta`, default cai p/ `send_crdt`);
  `pending_deltas()` mede. Teste: peer convergido até v2 recebe só v3.

## [0.4.0] — 2026-08-10

### Fixed (bughunt #11)
- **FileStorage oversized write = silent tail data loss**: `put` with a value
  > `MAX_VLEN` (or key > `MAX_KLEN`) was accepted, but `open()` recovery
  rejects it and **truncates the file** — every record written after it was
  silently destroyed. `append` now bounds-checks before writing (parity with
  `TickvFile`); oversized puts fail with `Err`.
- **`put(k, &[])` inconsistent with reopen** (both `FileStorage` and
  `TickvFile`): empty value writes a tombstone on disk (vlen `u32::MAX` /
  `0`) but kept `k → []` in the in-memory map — `get(k)` returned `Some([])`
  in-session and `None` after reopen. Empty value now behaves as delete at
  both read points.
- **`BqFlatIndex::insert_1024` broke the flat-index invariant**: it appended
  16 words unconditionally even when `words_per_vec` was already another
  value — `top_k` then read out-of-bounds (panic) or returned wrong results
  when mixed with narrower `insert_f32`/`insert`. It now truncates/pads to
  the established width (like `insert`).
- **`scan_volume` hid torn tails**: a partial header of 1..15 bytes at EOF
  was silently ignored (`truncated = false`), unlike `FileStorage` recovery.
  A clean pre-zeroed EOF region is still treated as clean EOF (not truncation).
- **`scan_volume` indexed the checkpoint record as memory**: `sys/tickv_ckpt`
  was surfaced as a live key (`vlen != 0`) in the backend map. Now skipped
  (parity with the OS `recover()`); exposed when `TickvFile` began writing
  checkpoints.
- **`encode_ckpt` count mismatch**: entries skipped in the body (key > 65535
  or `sys/tickv_ckpt`) still inflated the `n` field — an OS decoder reading
  `n` entries would desync. `n` now counts only the entries actually written
  (hash already covered only those).
- **`Hit.dist` scale contract**: the hamming fallback in `recall` returned a
  raw distance in `0..64` while `Hit.dist` documents `1−cos` on `0..1`; it is
  now normalized by `words_per_vec × 64`.

### Added
- **`Sgdb::recall_oversampled(query, k, oversample)`** (upstream BQ/Qdrant): the
  coarse Hamming filter now fetches `oversample·k` candidates before the FP32
  rescore. With low-dim embeddings the BQ filter collides on bits and the exact
  match escapes a small top-k (stress measured exact@1 ≈ 42% at 100k × 16-dim);
  raising the oversample recovers it **without any format change**. `recall()`
  delegates with oversample=4 (unchanged behavior); `rag_context_oversampled`
  added. Test: exact match recovers at 64× on low dims.
- **`TickvFile::checkpoint()` + fast-mount TKCK** (OS TickvLite parity, roadmap
  v0.1 gap): `checkpoint()` writes the `sys/tickv_ckpt` record (TKCK,
  byte-identical to the OS) as the LAST record; `open()` now tries
  `try_mount_from_ckpt` (header-only scan, FNV-1a index verification, per-entry
  CRC + `TKL V` stale check, ckpt-must-be-last guard) and falls back to the
  full `scan_volume` on any anomaly (torn/stale ckpt, post-ckpt appends).
  `ScanResult` gains `offsets` + `append_off`. Bench (churn, 35k recs / 5k
  live): fast-mount 14.8ms vs full-scan 43.2ms (**~2.9x**); in an all-live
  volume both read the same bytes so it's parity — the win is not re-processing
  tombstones/dead records. Torn ckpt degrades to the previous-mount semantics.
- **`TickvFile::compact()`** (GC, roadmap v0.2, OS `maybe_gc` parity): rewrites
  the live set as fresh TKLV records + a final TKCK checkpoint, atomic rename.
  Removes tombstones/obsolete versions and leaves the volume fast-mountable.
- **ART shrink on delete** (Leis paper / artful parity): `delete` now removes
  leaves and shrinks nodes 256→48→16→4 when `n` drops below threshold instead
  of leaving dead leaves — memory is reclaimed under churn. `delete_rec` now
  returns `Option<Box<Node>>` (None = empty subtree); the `dead` leaf tombstone
  is gone. Tests: 200-key→1-key shrink, 100k-op churn, re-insert after empty.
- **Fault-injection for fast-mount**: deterministic fuzz (in-memory) truncating
  at every offset + corrupting every byte of a valid TKCK volume → never
  panics and falls back to full scan; plus file-level torn/corrupt ckpt tests.
- **CI (GitHub Actions)**: test (default + `p2p`), `no_std` gate
  (`x86_64-unknown-none`), examples build, stress and bench smoke on every push.
- **Honest BQ benchmark**: bench recall@5 now uses correlated cluster data
  (not pure noise, which measured a meaningless 0%) and reports the oversample
  curve — 22% (1×) → 35% (16×) on dense 1024-dim clusters, documenting that
  sign-BQ separates the cluster but not the exact member (FP32 rescore then
  re-ranks the candidates).

### Performance
- **Hamming dispatch hot path**: `ensure_selected()` used a `SELECTED.swap(true)`
  (locked RMW) on **every** `hamming()` call — it dominated short-vector scans.
  Now `load`+`store` (benign double-select race, `set_cpu_caps` still rearms).
  Measured: BQ top-5 (10k vec × 1024 dim) 213µs → **160µs** (~25%).
- **CRC32 table (256)**: `const fn` table, zero-dep, no_std-safe, same bytes
  (golden tests pin). 1 op/byte instead of 8. Plus `crc32_parts` computes
  CRC over key‖val without concatenating (1 fewer allocation per record in
  FileStorage append/recovery/compact). 1MiB bench is serial/bandwidth-bound
  on this host (no change there); the win is per-record write/recovery.
- **FileStorage append with a persistent lazy handle**: `put`/`delete` no
  longer open+close the file on every write (one `CreateFile`+`CloseHandle`
  syscall pair per op). Measured (stress 100k, release): `Storage::put` raw
  185µs → **4.8µs** (~38x), `remember_semantic` 422µs → **22µs** (~19x),
  `remember_exchange` 201µs → 8.4µs (~24x). The handle opens on first append
  and is closed before `compact()`'s atomic rename (reopened lazily) — writes
  after compaction always target the new file. `open()` stays O(file) without
  extra syscalls (no regression on open/close stress).

### Planned (v0.3+)
- CRDT per-layer merge policy (roadmap): LWW for config/state, multi-value
  register for episodic, causal merge via VectorClock (`docs/api.md`)
- `TickvFile` GC/compaction + TKCK checkpoint in the backend
- L6 Associative/Metacognitive + Memory Graph (Doc 01/03)

## [0.3.0] — 2026-08-10

### Added (maturation sprint)
- **VectorClock semantics**: semantic `PartialEq` (map node→counter, order-
  independent), `happens_before` (causal), `concurrent` (excludes equality),
  `merge` (element-wise max + saturation), `counter_of`; 8 tests
- **CRDT conflict preservation**: `MergeVerdict` (SelfPacket/Stale/Duplicate/
  Applied/Conflict), `conflicts` (concurrent versions never LWW-discarded),
  `own_writes` (concurrency base — peer causal successor converges), self-packet
  ignored; `MemoryVersion`/`MemoryDelta`/`MemorySnapshot` abstractions; tests
- **Deterministic retrieval**: recall dedupes by storage key (best score) +
  tie-break by key — same DB+query+k ⇒ same ordered results; tests
- **Bounded BQ top-k**: max-heap (O(N·D/64 + N log k)) instead of full sort;
  k==0/k>=len/empty handled; deterministic (dist,id); bench heap(k=5)=320µs vs
  full-sort(k=N)=592µs; 6 tests
- **Durability semantics**: `Durability` (Buffered/Flushed/Durable),
  `Storage::durability()` + `sync_durable()` (fsync real no FileStorage,
  read+write handle p/ Windows); InMemory = Buffered; test
- **FileStorage compaction**: `compact()` — live set rewritten to temp +
  atomic rename; removes tombstones/obsolete; crash-safe; empty value = TOMBSTONE
  (aligned com append); 3 tests
- **Index rebuild público**: `Sgdb::rebuild_indices()` + `open_with_node_id`/
  `node_id()`; teste write→close→reopen→rebuild→recall
- **MemoryState model**: Active/Superseded/Archived/Invalidated — NÃO serializado
  no NMD1 (contrato byte-idêntico com o OS intacto); side-table `sys/state/`
  via Storage cru; `Sgdb::get_state/set_state/supersede`; `MemoryLayer::from_u8`
  = ponto único de validação; 2 testes
- **Adversarial tests**: fuzz determinístico LCG para MemoryDoc decode/view,
  TKLV scan_volume, CRDT apply_remote_version — nunca panics em malformed input

### Fixed
- **Baseline**: `cargo test --no-default-features` quebrava (30 erros) —
  imports alloc nos testes, gates `#[cfg(feature="file-storage")]`, exemplo
  mcp_server com backend por feature
- **FileStorage recovery**: bounds sanitizados (klen≤4KiB/vlen≤1MiB, checked_add),
  le32() sem unwrap, truncação determinística da cauda; CRÍTICO tombstone
  (vlen=u32::MAX) era tratado como length absurdo e chave deletada RESSUSCITAVA;
  HIGH tombstone truncado panicava (slice sem bounds); tombstone agora com CRC
- **CRDT**: has_other_state usava local_version (adotado de peers) — sucessor
  causal do mesmo peer virava Conflict para sempre; fix own_writes
- **Parsing safety**: rd_u32/rd_u64/le32 checados (sem `try_into().unwrap()`)
  em MemoryDoc decode/view, tickv scan, CRDT recv
- **compact**: valor vazio gravava vlen=0 vs append TOMBSTONE — mesma chave
  mudaria de significado pós-compactação
- **set_state(Active)**: deletava sys/state/ incondicionalmente (log crescia);
  só deleta se existir
- **recall**: overwrite em L4 re-inseria no BQ — mesma memória voltava 2x;
  dedupe por storage key + tie-break determinístico

### Changed
- Top-k BQ: full sort → bounded heap (resultado idêntico, mais rápido)
- `Sgdb::open` propaga erro de rebuild (P1); `recovered_records()` expõe contagem
- Bench honesto: baseline recall@5 agora é cosseno FP32 real (dados sintéticos
  pseudo-aleatórios → 0%, documentando o trade-off do sign-BQ em ruído)

## [0.2.0] — 2026-08-10

### Fixed
- **CRITICAL — in-place tombstone resurrection** (`scan_volume`): OS-written
  deletes (`TKL\0`, magic[3]=0) were re-inserted as live data; now skipped
  before CRC, matching OS `recover()` (bughunt #1).
- **FileStorage CRC** now covers key‖val, not just the key — value bit rot is
  detected on open (bughunt #2).
- **Recall sort** uses the raw u32 score (OS parity: FP32 0..10000 vs ham
  0..64); companion-text lookup uses `replacen("/L4/", "/L2/", 1)` (bughunt #3/#6).
- **clamp** truncates at a char boundary — no panic on mid multi-byte cut (bughunt #7).
- **`set_cpu_caps`** rearms the SIMD kernel selection latch — no_std injection
  after first use now takes effect (bughunt #9).
- **MCP `remember`** keys are ms×1000+seq (no collision in the same ms);
  `demo_embed` falls back to individual bytes for text < 3 chars (bughunt #10).
- **Bench recall@k** baseline is true FP32 cosine over the original f32
  vectors — the previous "FP32-exact" comparison was tautological (bughunt #4).
- **`Sgdb::open`** propagates rebuild errors — an unreadable storage no longer
  opens as a silent "ready" (P1); `recovered_records()` exposes the reindexed
  count.

### Changed
- `scan_volume` bounds checks run before the record-size check, matching the OS
  (a mid-volume corrupt header no longer stops the scan — bughunt #5).
- `Sgdb::open` is now strict about storage scan errors (best-effort rebuild is
  gone; recovery is observable).
- Features split: file backends behind `file-storage`, SIMD auto-detect behind
  `simd-runtime` (defaults unchanged).
- Documentation 100% English: README, `docs/api.md`, AGENTS.md, CLAUDE.md,
  codemaps, release notes; all PT-BR doc-comments translated.

## [0.1.0] — 2026-08-10

### Added
- **Portable core extraction** from neural-os-core (`k_ai::sgdb`, ADR-0063):
  `ArtIndex` (Radix Tree Node4/16/48/256 + SSE2), `MemoryDoc`/`MemoryDocView`
  (NMD1 format, byte-identical to the OS), `BqFlatIndex` (1-bit quantization +
  Hamming top-k), `hamming_dispatch` (scalar/AVX2/AVX-512, `#[target_feature]`),
  instance-based `AiosDatabaseEngine` (RAM L0/L1 + Storage L2–L7, ART/BQ
  indexing, rebuild), `Sgdb` facade (remember_exchange/_full, remember_semantic,
  recall, rag_context, remember_fact, scan_prefix, checkpoint, prune_working_ram,
  get, recovered_records).
- **`Storage` trait** (put/get/scan_prefix/delete) + `SgdbError` with three
  shipped backends: `InMemory`, `FileStorage` (CRC32 append-log, crash-safe),
  `TickvFile` (byte-exact TKLV records, OS-readable).
- **TKLV/TKCK codec** (`src/tickv.rs`): `encode_record`, `scan_volume` (OS
  `recover()` semantics: 512-aligned corrupt hunt, EOF all-0x00/0xFF, in-place
  `TKL\0` tombstone skip, last-wins), `encode_ckpt`, `fnv1a64` — byte-exact
  storage interop with neural-os-core.
- **CRDT memory sync** (feature `p2p`, opt-in): `CrdtMemorySync` (symmetric
  LWW), `Transport` trait, `UdpTransport` (std, unauthenticated demo).
- **Examples**: `bench` (ART P50/P99, BQ top-k, recall@5 BQ vs FP32 cosine,
  zero-dep) and `mcp_server` (MCP over stdio, handshake `2025-11-25`, tools
  remember/recall/rag_context, trigram demo embedding).
- **Features**: `std`, `file-storage`, `simd-runtime` (default), `p2p`
  (opt-in). Dual-mode `no_std` + `std`, zero runtime dependencies.
- **Docs**: README, `docs/api.md` (contract, seams, migration map, format
  versioning, feature matrix, CRDT policy), `AGENTS.md`, `CLAUDE.md`, codemaps,
  release notes — all English.

### Fixed
- **CRITICAL — in-place tombstone resurrection** (`scan_volume`): OS-written
  deletes (`TKL\0`, magic[3]=0) were re-inserted as live data; now skipped
  before CRC, matching OS `recover()` (bughunt #1).
- **FileStorage CRC** now covers key‖val, not just the key — value bit rot is
  detected on open (bughunt #2).
- **Recall sort** uses the raw u32 score (OS parity: FP32 0..10000 vs ham
  0..64); companion-text lookup uses `replacen("/L4/", "/L2/", 1)` (bughunt #3/#6).
- **clamp** truncates at a char boundary — no panic on mid multi-byte cut (bughunt #7).
- **`set_cpu_caps`** rearms the SIMD kernel selection latch — no_std injection
  after first use now takes effect (bughunt #9).
- **MCP `remember`** keys are ms×1000+seq (no collision in the same ms);
  `demo_embed` falls back to individual bytes for text < 3 chars (bughunt #10).
- **Bench recall@k** baseline is true FP32 cosine over the original f32
  vectors — the previous "FP32-exact" comparison was tautological (bughunt #4).
- **`Sgdb::open`** propagates rebuild errors — an unreadable storage no longer
  opens as a silent "ready" (P1); `recovered_records()` exposes the reindexed
  count.

### Changed
- `scan_volume` bounds checks run before the record-size check, matching the OS
  (a mid-volume corrupt header no longer stops the scan — bughunt #5).
- `Sgdb::open` is now strict about storage scan errors (best-effort rebuild is
  gone; recovery is observable).
- Features split: file backends behind `file-storage`, SIMD auto-detect behind
  `simd-runtime` (defaults unchanged).

## [0.0.0] — 2026-08-09

### Added
- Initial scaffold: dual license (MIT OR Apache-2.0), README, `.gitignore`,
  `docs/api.md` (design target).
