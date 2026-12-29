# AGENTS.md — neural-sgdb

Guide for AI agents (OpenCode, Cursor, Windsurf, Claude Code) working in this
repo. **Read `codemap.md` (atlas), `docs/api.md` (contract) and
`docs/architecture/` (Memory Model, Lifecycle, Retrieval, Distributed,
Storage, Cognitive API; typed hits from v1.1.6; current crate = `Cargo.toml`) and
`docs/implementation-status.md` before editing code.**

**Shipped crate is 1.8.6 (agentic MCP contract 1.8.6):** Vocabulário ÚNICO
prosa/JSON (ADR-0017: `{:?}` fora do wire; tool `decide` 𝒥(S,𝒬) = 5º tool;
`recall_candidates` sinais decompostos; validate tipado; k=0 erro). `Hit.type_scores`
= **ADR-0016** (episódico/semântico/procedural/preferência sobrepostos,
derivados na leitura de layer+entities, nunca persistidos — Jev-Mem). MCP lists **5 tools**
(`remember`/`recall`/`health`/`curate`; **40** alias names live in
`ALIAS_SURFACE` em `examples/mcp_server.rs` — tabela pinada por teste, não prosa; a
superfície de `docs/MCP.md` e `docs/generated/mcp-surface.md` é GERADA por
`scripts/gen-mcp-surface.sh` (a partir das constantes), com `check` no gate).
`curate` ganhou ops de metadado cognitivo (decay/consolidate/audit_checkpoint/
audit_verify/rollback_to) e harness ADR-0010 (`commit_run`/`deprecate_run`/
`promote_run` — fork/merge de memória por scope run, v1.2.1).
Default retrieval: **lexical** without a vector; **hybrid** (RRF) with a real
host embedder; **semantic** with a caller `embedding`. Unset `NEURAL_SGDB_EMBEDDER` = none;
`=demo` only if requested (não setar no `mcp.json` global). `remember(text=)`
without a vector → L3 (`remember_text_with`). Resources: `nsgdb://doctrine` +
`nsgdb://session`. Hot test **258/0**. Lib tests **541 / 557 / 453** (+ **21** de integração
multi-agente em `tests/multi_agent.rs`, isolamento/estado — roda no gate no_std)
(default / p2p / no_std). Bump `MCP_CONTRACT_VERSION` ⇒ pin `mcp_client`
`serverInfo.version` no mesmo commit (senão hot test falha). **v1.1.17:**
ADC-lite dual-path + state-first ranking (`corpus_mean`, `bq_top_k_f32_dual`);
bitvecs/era intactos. **v1.1.18:** telepathy 2-DB + host harvest (MOM,
surprise→reinforce, paging, `health(view=staleness)`). **v1.1.19:** ADR-0010
harness `commit_run` / `deprecate_run` / `mom/anti-pattern`. **v1.1.20:**
null-scoping honra `ScopeDims`; `recall_*_dims` pool unfiltered;
consolidate herda dims. **v1.1.24:** `ScopeDims` é AUTORITATIVO (o `scope`
legado vira espelho de `user`, write-through) + ledger de negativos
(`sys/negative/`). **v1.5.0:** ativação por contexto — trigger rules por
caminho (`src/trigger.rs`, ADR-0020; `curate op=set_trigger|forget_trigger|
triggers` + `recall(path=)`, side-table `sys/trigger/`, **não** é wire type) e
aprendizado por trajetória (`examples/trajectory_learning.rs`, ADR-0019:
`remember_episodic` verbatim + `feedback` pelo desfecho).

**v1.3.0 — DX release (dores do usuário-IA, 2026-10-01):** P0.1 retrieval default
sobe para `hybrid`/`semantic` conforme a fonte de vetor (`resolve_retrieval_mode`
usa `embedder_effective`; `demo` NÃO eleva; `health.semantic_ready`/
`retrieval_default`). P0.3 `health.scope_labels` = legacy-only + novo
`scope_dim_labels` estruturado (`ScopeDimDescriptor`); `Sgdb::scope_dim_descriptors`
e `scope_issues`; `tensions.scope_issues`. P0.2 `ALIAS_SURFACE` classificada em
`CORE_ALIASES`/`DEPRECATED_ALIASES` (40 ainda funcionam) + `contract.json`
pinado por teste + resource `nsgdb://contract`. P1.1
`scripts/docs-version-gate.sh` no CI; P1.2 `cold_start.next_actions` + TL;DR na
doutrina; P1.3 `docs/negative-results.md`; P2.2 `VERSIONING.md` deprecation
policy. `MIGRATIONS.md` §MCP contract (1.2.1→1.3.0).

**Interop OS:** NMD1/TKLV byte-identical with `neural-os-core` (`k_ai` golden
`golden_nmd1_bytes_match_neural_sgdb`). See [`docs/interop-os.md`](docs/interop-os.md).

**Self-program (qualquer LLM/IDE):**
[`docs/agent-self-program.md`](docs/agent-self-program.md) +
[`docs/doctrine.md`](docs/doctrine.md); cold-start toda sessão; skill
`.cursor/skills/nsgdb-full-usage/`.

## Release 1.8.5 — compartilhamento entre instancias MCP no mesmo DB (broker local, 2026-12-18)

Dores recorrentes: a IDE sobe um `mcp_server` por agente/sessao e o 2o
processo no mesmo `memory.db` morria no boot com `already locked` (lock
exclusivo `<db>.lock`). O lock do storage continua sendo UM writer, mas agora o
dono publica um broker local e as outras instancias sao clientes dele:

- **Publicacao**: `start_broker` em `examples/mcp_server.rs` abre
  `TcpListener` em `127.0.0.1:0`, gera token (tempo+pid+stack) e grava
  `<db>.broker` atomico (tmp+rename; no Windows remove o stale antes). O guard
  remove o arquivo no shutdown normal. `.broker` entrou no `.gitignore`.
- **Proxy transparente**: `open_or_share` intercepta `SgdbError::AlreadyLocked`
  (FileStorage e TickvFile) e chama `run_as_broker_proxy`; o processo le
  `AUTH <token>`/`OK` (handshake de 2 vias — evita portas recicladas), bombardeia
  stdin->socket em chunks de 8 KB (`io` bound, sem bufferizar linha inteira) e
  repassa linhas da socket->stdout. Retry curto (2s) para dono reiniciando;
  falha final = `AlreadyLocked` fail-closed com mensagem acionavel.
- **Loop principal**: stdin e peers entram pelo MESMO canal `mpsc<Inbound>`
  (single-threaded, FIFO). `send` usa `CURRENT_PEER` (thread-local) e roteia a
  resposta ao peer que pediu; peer morto descarta (nunca vaza no stdout do
  dono). Limite de linha (`read_limited_line`) vale nos dois caminhos.
- **Ciclo de vida**: stdin do dono fechado com peers ativos NAO derruba o DB
  (o dono continua ate o ultimo peer sair); sem peers e sem stdin, encerra
  limpo (snapshot final + remove `.broker`).
- **Hot test**: fase "compartilhamento entre instancias (broker)" (+7
  assercoes: 258/0): dona inicializa/grava; 2a instancia inicializa via broker;
  peer ve escrita da dona; dona ve escrita do peer; dono fecha stdin e peer
  segue; dono encerra apos ultimo peer. Teste unitario do broker (token
  errado/certo, guard remove `.broker`): servidor 27/27.

## Pós-1.8.5 — revisão das 9 ideias (2026-12-21)

Revisão crítica das ideias pós-1.8.5 registrada em
`docs/plan-post-1.8.5.md` (nada implementado). Premissas corrigidas:
escopo real é `ScopeDims{user,agent,app,run}` (não projeto/tarefa; `scope`
legado = espelho de `user`); atenção já existe experimental (side-table
`sys/attention/` ATN1, classes watch/verify/urgent/critical, fora do
`export_delta`, recall não ordena por atenção); `set_ttl` existe e
`expire_ttl` apaga fisicamente; `supersede` só marca estado e não há
des-supersede; broker tem token único sem identidade/capacidade nem teto de
peers, e o proxy só tenta reconectar no boot; P2P/CRDT e `changes_since` já
existem; MCP não recebe workspace (só `NEURAL_SGDB_DEFAULT_SCOPE`);
hipótese dos 40% é o ranking state-first (margem default 50 ≈ 0,005 de
cosseno), não o pool — testar com `set_tie_margin(Some(0))`. Ordem
sugerida: 6+7 → 2 → 8 → 3 → 9a/9b → 5 → 4 → 1.

Executado (2026-12-21): **6** resolvido (os 40% eram o ranking state-first,
margem default 50; pool cobre 100% em ov=64; fixture do bench sem bitvec
desde a 1.7.4 corrigida); **7** medido (default 50 mantido: demo 500 0.848
vs margem 0 0.842; MiniLM 60 estratificado default=0 0.950, margem 200
0.933); **2** feito (`--doctor`/`--status` sem abrir DB); **8** baratos
feitos (teto 32 peers, `.broker` 0600 Unix, proxy recusa contrato
divergente, erro aponta `--doctor`); **9b** feito (overlay de prazo sem
apagar: atencao aberta de `old` migra para `new`; registro antigo fecha; sem
TTL fisico); **3** feito como opt-in (`NEURAL_SGDB_SCOPE_FROM_CWD=1` deriva
`project/<pasta-do-cwd>` quando `NEURAL_SGDB_DEFAULT_SCOPE` esta ausente);
**5** feito como opt-in (`NEURAL_SGDB_MAINTENANCE_MS` no dono roda so
`expire_old`; `decay` ficou fora porque `created_tick` e' tick logico e
`decay_importance(now)` compara com ms — wall-ms decai tudo de uma vez;
`expire_ttl`/`gc`/`compact` seguem explicitos); **4** parcial
(`--doctor` mostra `peers` do `.broker`; `changes_since` e' o feed entre
locais; presenca/push adiados); **1** parcial (proxy reconecta ~30 s apos
queda do dono; failover real do lock adiado).

## Release 1.8.6 — pós-1.8.5 + embedder HTTP real (PR #2) e gate do CI (2026-12-29)

Fechou a linha pós-1.8.5 e mergeou o PR #2 (`fix/mcp-http-embedder`, merge
`09b4c3d`; commits `fbc758c`, `5b31113`, `3aab009`). Sem bump de wire além
do contrato 1.8.6.

- **Embedder HTTP real no MCP (PR #2)**: `HttpEmbedder` com connect/read/write
  timeout (30 s), teto de resposta 1 MiB, checagem de status != 200 e erros
  distintos (sem Content-Length, truncado, timeout, não-UTF8/não-JSON);
  `NEURAL_SGDB_EMBEDDER_MODEL_ID` declara o `model_id` da era no `remember` e
  no seed da doutrina (`ensure_doctrine_with_model_id`);
  `scripts/ollama_embed_server.py` (stdlib, `/embed` -> Ollama `/api/embed`,
  L2) e `scripts/install-embedding.ps1` configuram o modelo real
  (`qwen3-embedding:0.6b`, 1024-dim). `crates/nsgdb-embed` é explicitado como
  stub 384-dim (não carregado pelo MCP). Servidor 37/37.
- **fmt + contagens**: `cargo fmt --all` no repo inteiro (a branch do PR
tinha drift em `examples/mcp_server.rs`, `src/sgdb.rs`, `src/lexical.rs`,
`src/tickv.rs`); matriz/contagens vivas em lib 541 / p2p 557 / no_std 453
(hot 258/0). `docs/plan-post-1.8.5.md` registra a execução (itens 6,7,2,8,3,
9b,5 feitos; 4 e 1 parciais; 9a e decay adiados).
- **CI**: o `main` vinha vermelho por drift de fmt (o job `test` parava no
  passo `fmt` em ~10 s) e pela matriz stale; o job `gate-total` falhava
  sempre porque o `gate-all.sh` roda `host_wasm32` e o job só instalava
  `x86_64-unknown-none` — agora instala `wasm32-unknown-unknown`. O `test`
  do PR #2 passou todos os passos; `gate-total` verde em `3aab009`.
- **Lição**: cópia local do gate-all passa mesmo quando o job do CI não
  tem os alvos que o script usa; conferir os `targets:` do job contra o
  `gate-all.sh`. Run do `main` com `test` em ~10-17 s = falha de fmt, não
  de teste.

## Release 1.8.4 — recheck de usabilidade do agente IDE (2026-12-18)

Recheck das 6 fricções de DX reportadas pela sessão anterior (perspectiva
IDE/agente). Local estava 10 commits atrás: `git pull --ff-only` alinhou em
`e51cdab` (1.8.3) antes de qualquer correção. O que permanecia foi corrigido:

- **`decide` com shape natural**: `{questions:[{q, options}]}` recebia só
  "ask ausente". O erro por item agora distingue `ask ausente` (mostra o shape
  `{"ask":...,"query":...}` e o atalho `{"question":"..."}`, avisa que
  `q`/`options` não é o contrato) de `ask desconhecida` (cita o shape e o
  atalho); `questions` vazio traz exemplo. O schema anuncia o que o handler
  aceita: `scope`, `a_key`, `b_key`, `required_keys` e descrição por ask.
- **`recall` 0 hits legível para máquina**: `structuredContent` ganhou `hint`
  e `scopes_with_memory` (`[{scope,count}]`) em `recall` normal, `recall(path=)`
  e `recall_entities` (helper único `scope_memory_counts`, dedupe por label,
  legacy + dims_only). Antes o hint só existia na prosa.
- **`memory://` sem contrato**: documentado o padrão `memory://{layer}/{key}`
  (key canônica SEM `md/{layer}/`; `memory://md/...` → `-32602`, chave ausente
  → `-32002`); `resources/read` de L4/L5 devolve o texto do companion `/L2/`
  (o payload é vetor binário — não é prosa). Seção "Resources e URIs" em
  `docs/MCP.md`.
- **Encoding**: o mojibake de `instructions` não se reproduziu no servidor —
  era decodificação cp1252 do probe (`docs/doctrine.md` é UTF-8 limpo). Hot
  test ganhou guard de UTF-8 (`Ã¢/Ã£/Ã©/Ã§`).
- **Características documentadas, não bugs**: `nsgdb://session` (~9,6 KB) e
  embedder ausente (= lexical) estão em `docs/MCP.md`.
- **Gate**: hot test **251/0** (+6 asserções), servidor 26/26, clippy equivalente
  limpo (`-A clippy::while_let_loop` pré-existente em `mcp_server.rs:2567`),
  `live-numbers` + `docs-version-gate` verdes, superfície `--print-surface` ==
  `docs/generated/mcp-surface.md`.
- **Lock do `.exe` no Windows**: com o servidor MCP ativo, o `.exe` release fica
  travado e `cargo build --release`/`gen-mcp-surface.sh check` falham com
  "Acesso negado (os error 5)". Para medir sem matar o servidor do usuário,
  builde num `CARGO_TARGET_DIR` alternativo; ativação do binário novo exige
  `bash scripts/rebuild-mcp.sh` ou reiniciar a IDE.

## Pós-pull 1.7.6 — higiene de gate (2026-11-30)

Rodei o `release-gate.sh` do 1.7.6 numa máquina limpa: **20/21 grupos
verdes**, `no-std-tests` vermelho no COMPILE (`tests/adversarial.rs` importa
`FileStorage`/`TickvFile` sem gate → `cargo test --no-default-features` nem
compila o alvo). Correções, cada uma verificada pelo caminho real:

- `tests/adversarial.rs` agora é `#![cfg(feature = "file-storage")]`.
- `adversarial` entrou na matriz (`gate-all.sh` mede **10** gates,
  `adversarial: 13/0`) e como grupo próprio do `release-gate.sh`. Antes só
  rodava de carona em `cargo test --features p2p`, sem contagem pinada.
- Teste novo `deeply_nested_json_line_is_rejected_by_depth_limit_not_abort`:
  10k níveis de array (20 KB << `MCP_MAX_LINE` 8 MiB) → `Err` do parser. O teto
  de linha NÃO protege profundidade; quem protege é o limite de recursão do
  `serde_json` (128). Ligar `unbounded_depth`/`disable_recursion_limit` vira
  stack overflow no teste.
- `cargo fmt --check` agora é gate (CI + release gate); a árvore precisava de
  um commit isolado de formatação (1165 hunks em 70 arquivos) e ele existe —
  contagens idênticas antes/depois.
- `let _ =` em caminhos de produção: `FileStorage::open` só limpa `index_dirty`
  em sucesso (falha logada; o drop tenta de novo), PID do lock do DB e
  sanitizador de side-tables órfãs não engolem mais erro (`orphans_failed`).
- **Perf medida (C2.2)**: `LexicalIndex::search` coletava `matched_terms` para
  TODO doc do pool (~10k `Vec` por query) e ordenava tudo. Agora os termos saem
  só dos k devolvidos + top-k por `select_nth_unstable_by`. `bench_hotpaths`
  (`BENCH_N=10000`, k=10): **25,2 → 13,8 ms/query (1,8×)**, ranking idêntico
  (`top_k_selection_matches_full_sort_with_ties`). Gargalo restante: `key.clone()`
  + `BTreeMap` por posting (interning de doc-id é o próximo passo).

## Merge com o remote NA MESMA release (2026-12-03 — auditoria tríade × Codebuff)

O remote pousou a própria **1.7.8** em paralelo (sessão Codebuff: higiene de
gate + adversarial na matriz + perf do lexical + rustfmt integral como gate),
enquanto a sessão local fechava a auditoria tríade (V-1..V-6). O `b5ba004`
dellES já continha o `c54b228` MEU — as histórias não divergem de verdade; o
que fica fora do remote são só os commits novos locais. Lições:

- **`docs-version-gate.sh` deriva `previous` da 2ª heading de versão do
  CHANGELOG** — duas seções `[1.7.8]` no CHANGELOG fazem o gate derivar
  `previous=1.7.8` e acusar TODO "1.7.8" em doc vivo como stale. **Uma seção
  por release é pré-requisito**: no merge, funda os dois H2 (o conteúdo de
  ambos vira subsection de um único heading) antes de rodar o gate.
- **Trabalho paralelo independente repete fix**: as DUAS sessões
  implementaram o `const { assert! }` do clippy 1.100 em `crdt.rs` e o gate
  no_std de `tests/adversarial.rs` — o merge conflita no MESMO lugar e a
  resolução escolhe a versão estritamente melhor (a deles: ambos os asserts
  em const-block).
- **rustfmt integral como gate no remote muda a estratégia de merge**: rebase
  conflitaria no crate INTEIRO; merge conflita só onde os dois tocaram as
  mesmas linhas. Resolva a SEMÂNTICA (meu scratch/no pool na indentação
  deles) e rode `cargo fmt` depois — indentação é cosmética, o `fmt --check`
  normaliza.
- **Mojibake era display, não arquivo**: o console/Read exibiam `�?` no
  CHANGELOG do remote, mas o byte dump mostrou em-dash E2 80 94 limpo. Dump
  de bytes antes de declarar mojibake.
- **O hot test provou o seu desenho**: a matriz de gates NUNCA regenerada
  pelo release 1.7.7 anterior (crate 1.7.7, pins do contrato em 1.7.6) fez o
  hot test falhar na PRIMEIRA asserção (`serverInfo.version ==
  CARGO_PKG_VERSION`) — gate-atual-falha-em-vez-de-passar funcionando.

## Release 1.7.2 — Onda 3 da auditoria: BM25 real, auditoria ancorada, ANN recusado (2026-11-28)

Onda 3 de `docs/AUDIT-1.7.1.md` (W3-01…W3-07), sem bump de formato de wire.
Contrato MCP **1.7.2** (superfície visível: `curate op=audit_verify` ganhou
`expected_head` e devolve dois campos). Matriz: lib **505**, p2p **521**, no_std
**422**, multi_agent **21**, hot test **236/0**.

- **W3-01 — lexical virou Okapi BM25** (`src/lexical.rs`): `k1=1.2`, `b=0.75`,
  IDF Lucene `ln(1+(N−df+0.5)/(df+0.5))`, `avgdl` incremental; `search` e
  `search_fast` delegam ao MESMO `accumulate` (a regra duplicada divergia). É a
  única mudança de RANKING da linha 1.7 e está no CHANGELOG: todo termo casado
  pontua (sem stopwords) e doc longo perde prioridade. Golden de ranking
  atualizado de propósito; Block-Max WAND não entrou.
- **W3-02 — ANN com re-ranking: NEGADO com medição.** `examples/bench_ann_rerank.rs`
  (10k×256, 50 queries, k=10): `recall_oversampled` satura em **40%** mesmo com
  128× de orçamento, enquanto o mesmo pool montado à mão chega a 100% com 2,5× do
  ADC-lite; RaBitQ+rerank 0% (estimador anti-correlacionado); IVF-Flat acerta a
  1,4 s/query. O gargalo é o POOL, não o rerank — nada ligado por default.
- **W3-03 — auditoria: verificação fechada, HMAC deferido.** `tail_truncated`/
  `anchor_ok`, `sys/audit/head` (seq+hash do último elo, 16 B LE) gravado em todo
  append, `audit_verify_anchored`; `tests/audit_chain.rs` 3/3 no release gate.
  HMAC/chave do host e algoritmo por chain ficam para 1.8 (contrato novo).
- **W3-05 — crash harness permanente**: `tests/fault_injection.rs` (`CrashStorage`
  + 6 testes) no `release-gate.sh`.
- **W3-06/W3-07 — prosa e dívida menor**: `open_with_snapshot` diz o que viaja
  (o BQ **viaja**), `docs/MCP.md`/README apontam `FileStorage::open|compact` e o
  lock `<db>.lock`; `collect_clock_range` único; `bq_live` deixa de ser
  lido-e-descartado (mount valida e cai no rebuild); mojibake de
  `mcp_server.rs`/`mcp_client.rs` corrigido.
- **W3-04 — negado**: Miri/ASan/fuzz/coverage sem toolchain no host; step de CI
  não executado é gate falso (v1.4.5). `cargo fmt --check` segue fora do gate
  (árvore precisa de um commit isolado de `fmt`).
- **Lição nova**: fixture de hot test com palavra do corpus não é "query vazia" —
  `consulta-que-nao-existe-xyz-123` casava o `nao` de um doc semeado e só passava
  por acidente de ordem. Fixture de vazio tem de usar token inexistente.

## Release 1.5.6 — o que o uso real apontou (2026-11-10)

Primeira release decidida pelo agente que USA o MCP (instalou 1.5.5, consumiu o
DB real e reportou), não por leitura de código. Cinco correções, cada uma com
evidência:

- **`recall(path=)` descartava escopo.** A rota chamava `recall_for_path`
  (global-only): memória escopada — o caso normal — era invisível mesmo com
  `scope=` explícito. Entraram `Sgdb::recall_for_path_scoped`/`_dims`; o MCP
  resolve `scope`/dims e ecoa `scope`+`scope_dims`+`filter_applied`. Mutação
  provada (`Some(scope)`→`None` falha o teste de lib).
- **Envelope único de erro**: as recusas de `path=` (`+entities`,
  `+mode=semantic`, `k=0`) eram erro JSON-RPC solto; agora `isError` +
  `error.code=invalid_params`, como o resto da superfície.
- **Gate de build do hot test**: o pin de `serverInfo.version` deriva de
  `CARGO_PKG_VERSION` e o `mcp_client` compara o mtime do binário com o fonte.
  O gate nasceu do achado desta sessão: **220/0 passando contra um debug 1.5.0
  obsoleto** — o teste existia e não olhava o que testava.
- **`DEFAULT_SCOPE` consistente**: `decide` (evidence_sufficient) aplica o mesmo
  default, com `scope` por pergunta — e o filtro tem de estar NO recall, não
  depois: `recall_adaptive_lexical` é global-only, então pós-filtrar devolvia
  `hits=0` para toda memória escopada. Sem variante adaptive lexical escopada,
  o orçamento não-saturado faz o papel do `boundary_decisive` (ADR-0012).
  `nsgdb://session` deixa de sondar default scope vazio e publica
  `next_actions.default_scope_empty`.
- **`recall(all_scopes=true, query=…)`**: cold-start em UMA chamada — varre
  `scope_probes().legacy` + `scope_dim_descriptors()` com
  `recall_lexical_scoped`/`recall_lexical_dims`, dedupe por key e hit anotado
  com o scope de origem (`scopes_scanned`, `scopes_with_hits`, `errors`). No DB
  real: **10 hits em 10 escopos varridos** contra 0 do recall default. Lexical
  por desenho; combinar com `path`/`entities`/embedding/modo vetorial é recusa.

Lição de rota (a mesma de v1.1.25/v1.4.4): flag novo precisa de linha própria no
`expand_tool`, senão cai no handler vizinho e é ignorado EM SILÊNCIO — o hot test
pegou (`all_scopes + entities` virava `recall_entities`); com a linha, a recusa
roda. Estado verificado nesta sessão: lib **448/0**, hot test **223/0**, clippy
`-D warnings` limpo, `gen-mcp-surface.sh check` e `docs-version-gate.sh` verdes.

## Release 1.5.0 — ativação por contexto + trajetória (2026-10-26)

Duas dores do agente que USA o DB, ambas vindas do uso real (levantamento
Ruflo) e não de leitura de código:

1. **O `recall` não perguntava onde o cursor estava.** Num IDE metade da
   escolha de contexto já está decidida pelo arquivo em foco, e o agente
   tinha que adivinhar scope/entities a cada prompt. **Trigger rules por
   caminho (ADR-0020, `src/trigger.rs`)**: `curate op=set_trigger`
   (`pattern` glob + `namespaces`), `recall(path=)` resolve as regras e recalla
   pelo 1-hop das entities delas. Side-table `sys/trigger/` (valor `TRG1`) —
   **não** é wire type, nenhum formato muda. Três decisões que valem registro:
   (a) **glob no core**, zero-dep e `no_std` — `*` sem `/`, `**` atravessa, `?`
   um char (nenhuma crate de regex num crate sem dependências); (b) **ordem é
   contrato** — o scan do storage vem na ordem do HASH da key (`fnv1a64`), então
   `trigger_rules()` ordena por padrão (sem o sort o host ativaria namespaces em
   ordem diferente a cada execução, e há teste pinando); (c) **sem regra que
   case o recall por caminho devolve VAZIO** — nunca cai para o pool global
   (ativar por caminho não é um recall sem filtro, e o null-scoping continua).
2. **O desfecho não voltava para o peso da memória.** **Aprendizado por
   trajetória (ADR-0019, `examples/trajectory_learning.rs`)**: `remember_episodic`
   guarda a trajetória VERBATIM (tarefa + desfecho) e `feedback` re-pondera
   importance **e** confidence da memória que foi usada. Nada de primitivo novo
   — a disciplina é do host, medida na mesma bateria: A (hoarder) 50% em toda
   época; B (trajetória) satura em 100% e acerta desde a 1ª tarefa na sessão 2.

A lição de release que se repetiu: o hot test pegou (de novo) o que a leitura
não pegaria — a fase nova só existiu de verdade depois de o `mcp_client` provar
o caminho inteiro (`curate op=set_trigger` → `recall(path=)` acha só o caminho
certo → `path`+`entities` juntos recusa em voz alta → `forget_trigger` desativa).

## Triagem do consumidor #2 — P0 de dados + verificabilidade (2026-10-08)

Segundo relatório de uso real (6 papers / 86 memórias via MCP;
`docs/consumer-report-triage-2.md`): 7 alegações, 6 confirmadas e CORRIGIDAS,
1 rejeitada por design (ADR-0008, lexical default). Contrato MCP → **1.4.6** —
pins no MESMO commit: `contract.json`, `mcp_client` serverInfo,
`connectors/mcp_client/client.py` (`EXPECTED_CONTRACT`), `docs/MCP.md`.

- **P0 `supersede` atômico**: valida que AMBAS as keys existem ANTES de mutar.
  A ordem antiga gravava Superseded em `old` e marcava `new` Active (remove-only,
  nunca erra em fantasma) → `Ok(())` com old escondido do recall e a sucessora
  em lugar nenhum — o consumidor perdeu conteúdo lendo sucesso. `examples/audit.rs`
  pinava a meia-mutação como design (atualizado); MCP devolve
  `structuredContent {old,new,state}` (as KEYS, não o texto ecoado).
- **P0 key `md/`**: `validate_written` recusa key iniciada em `md/` (namespace que o
  SERVIDOR compõe — antes gravava `md/L3/md/L3/...`). `sys/` segue permitido (pinado
  em `examples/audit.rs`).
- **Verificabilidade**: `recall_entities`/`recall_temporal` ganharam sentinela `k+1` +
  paginação (`truncated` + `nextCursor`), `structuredContent` SEMPRE (o routing
  `recall`+`entities[]` respondia só `content[0].text`) e `format=json` → `[]` no vazio;
  `recall` ganhou `truncated`; erros de mode/recall/rag ganharam `structuredContent`.
- **`curate(op=hygiene)`** (nova, READ-ONLY): `Sgdb::hygiene()` / `HygieneReport` —
  superseded sem sucessora, keys `md/` malformadas, entities órfãs, texto duplicado
  (mesmos tokens + entities). REPORTA, não decide.
- **Lições**: grep raso (glob `connectors/*.py`) perdeu o pin `EXPECTED_CONTRACT` em
  subdiretório — `grep -rn` SEM glob; pin de versão tem casa própria (serverInfo,
  contract.json, conector). Hot test **185/0** (+8 da fase "triagem consumidor #2").

## Sessão pós-1.4.6 — revisão externa + consolidação P0–P3 (2026-10-09)

Revisão arquitetural externa achou 1 bug real de código (**8.1**,
`TIE_MARGIN_OVERRIDE` global com doc "por instância") + 3 divergências de
prosa/números. Executado em 4 commits, gate verde em todos:

- **P0.2 fix 8.1**: `tie_margin` virou campo de `Sgdb`
  (`set_tie_margin(&mut self)` — quebra lib não-relançada); teste de 2
  instâncias com mutação provada.
- **P1**: delete-limpa-derivados e export-import-preserva-`memory_id`
  (mutação provada; `validate` §3 não cobre `sys/rel/` — o teste cobre).
- **P2**: convergência byte-idêntica particionada + duplicata em nível de
  record; limite honesto: **delete físico NÃO propaga** (Doc 04 §7).
- **P3**: sweep de isolamento nos 3 paths escopados; `recall_weighted_full`
  = pool global por construção (isolar antes de ponderar).
- **Docs**: matriz **431+2 / 447 / 364+2**, hot **185/0**; `[Unreleased]` no
  CHANGELOG (triagem nunca tinha sido registrada); `implementation-status`
  com linhas da sessão. Lição: `[Unreleased]` existe para isso — a triagem
  1.4.6 foi commitada sem registro e só apareceu aqui.

## Release 1.4.5 — o gate do CI estava quebrado (2026-10-05)

**Pos-task (auditoria de 21 itens, 2026-10-07):** 17 itens de codigo
confirmados nos commits acima. Banco real = `.nsgdb/memory.db` (93 docs;
o `sgdb_memory.db` da raiz e teste). Duplicata `md/L3/mcp/1790975709980000`
arquivada via `examples/dedupe_l3_mcp.rs` (guarda de conteudo). Pendentes
de decisao de contrato (candidatos 1.4.6): escopo padrao com 0 hits, 27
globais sem rota de recall, eras `[4, 256]`. `rabitq.rs` mantido (negativo
pinado). Tag `v1.4.5` REALINHADA ao HEAD (estava em `d6b9ccc`, sem os 3
commits finais do release). **Item 21 FECHADO (2026-10-07):** runs lidos
via API pública do GitHub (sem gh CLI) — `e493d76`, `da57c5a` e o run do
pós-task `16c0c29` todos SUCCESS no runner, incluindo os steps novos
(conectores, host crates, wasm32, mcp-windows).

Release de conserto, sem API nova. O achado: **o job de dependencia de ordem que
eu adicionei no Lote E nunca rodou**. `cargo test --lib -- --shuffle` quebra em
toda execucao — `--shuffle` e instavel no libtest, exige `-Z unstable-options`, e
o libtest pre-compilado do toolchain nao aceita nem em nightly (nem com
`RUSTC_BOOTSTRAP=1`). Trocado por `--test-threads=1`, que cobre a mesma classe
(estado global vazado entre testes — o risco que o seam `set_audit_hasher`, um
`AtomicU8`, introduziu) e roda no stable.

**Licao**: um step de CI nao verificado e um gate FALSO. Nao falhava alto nem
baixo — nao rodava. O `scripts/docs-version-gate.sh` pega esse tipo de coisa
por execucao; o resto do gate eu tenho que rodar na mao.

## Release 1.4.4 — a lib inteira finalmente chega ao MCP (2026-10-02)

O lote consumer-triage s413 (1.2.2) entregou **nove APIs na lib** e **nenhuma
no schema**. O consumidor que só lê `tools/list` — que é o modelo — nunca as
viu. O `index_key` estava `false` **fixo no handler** ([mcp_server.rs:214]
(é 1.4.4)). Isso é o bug de contrato do v1.1.23 (`health(view=index)` servido e
não anunciado) repetido em outra forma: feature entregue, testada na lib,
invisível para quem decide.

**Regra que fecha a classe:** o guard "anunciado == servido" do hot test cobria
só o enum `view` do health. Estendido ao **enum do `curate op`** e aos **args do
`remember`** — que é o que teria pego o `index_key` fixo 3 releases depois.

### O que entrou no contrato MCP (1.4.3 → 1.4.4)

`remember(author=system|agent)`, `remember(layer=)`, `remember(index_key=)`;
`curate op=forget_purge|audit_resolve|audit_trail|export_delta|set_authority`;
`conflicts(open_only, limit)`; `error.code` machine-readable em **todo** erro do
core (38 sítios migrados de uma vez) + `data.code` nos erros JSON-RPC;
`health.recall_degraded`; `health(view=validate).capacity_bytes/used_bytes`.

### Dois bugs REAIS que o hot test achou (nao leitura)

1. **Side-table órfãa através restart.** `sys/meta/` de um doc do tier RAM
   (L0/L1 antes do `checkpoint_l0l1`) ia para o storage enquanto o doc ficava em
   RAM. No restart a meta sobrevivia órfã e o `validate` acusava "side-table
   targets missing doc" para uma escrita legítima. Rega nova, em `engine.rs`:
   **side-table persistente implica doc persistente** (`materialize_ram_doc`).
   A mesma regra vivia duplicada — `ensure_meta` olhava o tier RAM, `validate`
   olhava só `storage`. Regra copiada em N lugares diverge; a N-ésima foi o
   `validate`. Ambos os testes **morrem sem o fix** (mutção verificada: o arquivo
   é CRLF — mutações por índice/sem assert eram no-op e davam "verde" falso).
2. **`audit_for_key` perdia a trilha da memória apagada.** Filtrava por storage key
   exata; depois do purge o doc não existe, e devolvia "nenhum elo" — justo
   quando a evidência importa mais. Passa a casar pela key **crua** do host.

### Complemento (mesma 1.4.4) — `explain full`, recall causal, as 3 medições do Lote F

- **`recall_causal` + `RecallPath::Causal`** (Lote D): o hit semântico vem
  acompanhado da **linhagem** que o produziu (`Sgdb::lineage`). `dist` segue na
  escala do semântico — `dist` tem escala DIFERENTE por path, e o path novo não
  inventa uma terceira. MCP: `recall(mode=causal)` + `causal_depth` (default 4).
- **A arm do `causal` foi escrita primeiro no lugar ERRADO** (o `rag_context`) e
  o `recall` continuou servindo `path=semantic` sem trilha — o hot test pegou.
  Causa: o dispatch de `mode` existe em **dois** handlers e o segundo esquece.
  Agora a regra mora em `causal_rows`/`causal_prose`,called pelos dois.


- **`curate op=explain full=true`** (ISSUE 22): `version_dag` + `audit_refs` +
  `authority` + `clock` causal numa resposta (4 chamadas → 1). Default
  byte-idêntico ao anterior.
- **`examples/bench_footprint.rs` (novo)**: RSS do processo @ 1k/10k/50k docs =
  11,3 / 60,4 / 278,5 MB — **custo por doc converge em ~5,7 KB** (a 256-dim), ou
  seja total linear e gargalo no vetor em RAM. RSS sem dep nova
  (`/proc/self/statm` / `GetProcessMemoryInfo`); `BENCH_N` corta o topo.
- **recall@5 pós-RaBitQ (medido)**: ADC-lite 35–40% a ov=1 mas **89–93% a
  ov=16** — o recall é majoritariamente *pool de candidatos*, não quantização
  (é o que o `recall_adaptive` paga caro). RaBitQ 0–6% a ~1343 µs/query
  (**50×** o ADC-lite): resultado negativo já pinado em `src/rabitq.rs`, agora
  com a escala do custo. `src/rabitq.rs` segue `pub mod` mas com **zero
  call-sites no core**.
- **open IDX2-vs-rebuild (medido)**: o fast-mount é **também linear** (≈3,7
  µs/doc vs ≈10 do rebuild) — o 1,2x→1,6x é constante menor, não tempo
  constante. O gap de "open ~1,6 s @ 100k" **segue aberto**.
- **Prosa corrigida (lição v1.1.23)**: o BENCHMARKS.md ainda tratava o teto do
  snapshot IDX1 como bug futuro — era IDX2 desde o v1.2.0 (c); `docs/MCP.md`
  dizia 38 aliases quando a tabela pinada tem 40.

### Lote C — seam de hash da audit chain

`audit::Hasher` (`Fnv1a64` | `Sha256Trunc`) + `set_audit_hasher`, wire **AUD1
intocado**. SHA-256 `no_std` zero-dep no próprio crate. **Honesto:** 64 bits não
é assinatura (ADR-0006) — isto eleva tamper-evidence, não cria autenticidade.

Duas armadilhas que os testes pegaram, ambas silenciosas:
- **a prima do FNV-64**: escrevi `0x1000_0000_01b3` (um zero a mais) e o hash
  "funcionava" sem erro visível. A comparação byte-a-byte com `tickv::fnv1a64`
  denunciou — teria invalidado **toda chain já gravada**. O default tem que ser
  byte-idêntico ao histórico, e agora há teste que diz isso.
- **teste que muta global**: `set_audit_hasher` é `AtomicU8`; um teste de lib que o
  mutasse correria em paralelo com os testes da chain. Vai para
  `tests/audit_hasher_seam.rs` (processo separado).

### Lote E — CI

`wire_fuzz` (existia no src, nunca rodou no CI), `cargo test --lib -- --shuffle`
(a suíte passa por acidente dependente da ordem) e gate de goldens. Goldens
novos: **MDM1 v8** e **AUD1** — o do AUD1 pegou um off-by-one meu (esqueci o byte
de versão no offset 4), que é exatamente o que um golden existe pra pegar.

### Lição de processo (custou caro)

Duas edições por índice, sem `assert`, duplicaram 11 mil linhas do
`sgdb.rs` e apagaram as structs do `audit.rs`. **Toda substituição por string
exige `assert alvo in texto` antes de escrever**; nada de fatiar por índice
(o repo é CRLF). Recuperar exigiu `git show HEAD:arquivo > local` e reaplicar
numa passada única com âncoras verificadas.

### Matriz desta release

lib **422+2** / p2p **438** / no_std **355**; clippy e rustdoc `-D warnings`;
`x86_64-unknown-none` ok; hot test **170/0**. Gate `no_std` quebrou de novo
(recorrência v1.1.15/v1.2.1): teste novo com `std::fs` precisa de
`#[cfg(all(test, feature = "file-storage"))]`.

## Post-P2 hardening state (2026-08-13)

P0 (committed in `feat(v1.0): P0 hardening…`): docs aligned to v1.0.0, clippy
zero-warnings (13 files), CI gates (clippy/doc/no-default — **fmt deliberately
NOT gated**), MCP paginate overflow fix, arbitration empty-scores fix,
FileStorage truncation sweep test, SAFETY comments on all 9 unsafe sites,
differential SIMD test.

P1 (committed in `feat(v1.0): P1 hardening…`): wire encode safety
(`try_encode` — no silent truncation), centralized `limits.rs`, deterministic
LCG property tests (P1-4), honest benchmarks + `BENCHMARKS.md`, scan
pagination + RAG size caps, ART prefix-key rejection (`has_prefix_conflict`).

P2 (committed `feat(v1.0): …P2-*…`): CRDT convergence in random topologies
(P2-1), governance docs + ADRs 0001–0006 (P2-2), `health()`/`validate()` +
signed-transport reference flow (P2-3), central wire-codec fuzz harness
`src/wire_fuzz.rs` over all **11** wire types (P2-4 + AUD1), layered multi-AI telepathy
mesh (P2-5). MCP server now exposes `health`/`validate` tools; new p2p
examples: `mesh_simulation`, `signed_peer`. Matriz: **193+1 / 239+1 / 148+1**,
no_std gate ok. `.freebuff/` is tool state — gitignored, never commit.

## Post-audit v1.1.2 (guinea-pig plan, 2026-08-14)

The fixes for what the guinea pig hit using the DB for real (each committed
with a regression test, hot test 49/49 exit 0):

- **`resolve_known_key` (sgdb.rs)**: raw keys resolve to the existing
  canonical storage key by deterministic layer priority (L4 semantic first).
  Side-table reads/writes (meta/set_importance/confidence/reinforce/
  add_parents/forget/explain/transfer_to/merge_memories/supersede/state/
  validity/delete/export_record) no longer silently miss with the right key
  and wrong form. `ensure_meta` errors carry a canonical-key hint.
- **`recall_weighted` uses DOC importance** (not layer): score =
  `w_imp·(1−provenance.importance)`; records without meta fall back to the
  layer default (`layer_importance`). The name now tells the truth.
- **`associate_checked`** validates both sides exist (ghost → `Err`, no
  orphan `sys/rel/`); raw `associate` keeps the no-validation design.
- **`Embedder` trait (`src/embedder.rs`)** + `DemoEmbedder` + `demo_embed`
  (moved from mcp_server): `no_std`-safe zero-dep seam for a real model. MCP
  accepts agent-supplied `embedding` in `remember`/`recall`/`rag_context`,
  falling back to `NEURAL_SGDB_EMBEDDER` if set. **v1.1.9:** unset = none
  (lexical L3); `=demo` is explicit, not the launcher default. Contract:
  whoever supplies embeddings uses the SAME model on write and query (4-dim
  agent vector ≠ 256-dim demo — they don't cross-match, by design).
- `sqrt_f32` is now `pub(crate)` — Newton, reused by embedder (desde v1.1.22,
  em `src/math.rs`)
  (regra 3 no_std: no `f32::sqrt` in core).

## Post-audit v1.1.3 (co-author ergonomics, 2026-08-14)

The things that would annoy the agent USING the DB (each committed with a
regression test; hot test 60/60 exit 0; matrix 206+1 / 252+1 / 159+1):

- **`recall` is loud on dimension mismatch (S1)**: query dims matching NONE
  of the indexed embeddings → `SgdbError::Invalid` (message references
  `indexed_embedding_dims()`), not silent hamming garbage — the P4 contract
  ("same model on write and query") is enforced loudly. Text-payload L4/L5
  (no bitvec) don't feed the detection. New accessor
  `Sgdb::indexed_embedding_dims()`. Wire-dims live in
  `Engine::indexed_dims: BTreeSet<usize>` (built in `index_doc`, cleared on
  rebuild).
- **`examples/embedder_http.rs` (S2)**: the `Embedder` trait plugged into a
  real HTTP endpoint (raw HTTP/1.1 + existing `serde_json` dev-dep, zero new
  deps). `HttpEmbedder` + self-contained mock embedding server; proves the
  same-model contract and the S1 guard end-to-end. 4/4 PASS.
- **`recall` companion texts in batch (S3)**: `Engine::get_texts_batch` reads
  all `/L2/` companions in one deduplicated pass (payload only, no
  `attach_meta`) — was N×(NMD1 + meta) reads per recall. Contract parity:
  missing companion → empty `Hit.text`.
- **Proactive BQ reclamation (S4)**: the BQ flat is append-only — physical
  `delete` left orphan ids in the index forever (harmless but inflating the
  candidate pool). `BqFlatIndex::retain` recompacts; `Sgdb::delete` fires
  `reclaim_bq_orphans(DEFAULT_BQ_ORPHAN_THRESHOLD=64)` on the spot (bounded
  churn — only recompacts when the payout justifies O(N)); `threshold=0`
  always recompacts.
- **MCP `recall` pagination is lazy (S5)**: the server computes only
  `off+size+1` hits per page (the `+1` sentinel makes a full page report a
  `nextCursor`) instead of a hard-coded top-100 with an artificial ceiling.
  Deterministic top-k ⇒ each lazy page slices the same ranking. Hot test
  phase 4c exercises the real handler (raw `rpc` — `tool()` only returns
  `content[0].text`, not the top-level `nextCursor`).

## Post-audit v1.1.4 (memory landscape, items 1–10)

Ported from the memory-landscape benchmark (mem0/mempalace/Zep/Letta/
Supermemory/cognee — see `docs/memory-landscape.md`). Matrix: **210+1 /
252+1 → 256+1 / 159+1 → 162+1**, clippy/no_std/doc gates green, hot test
exit 0 (23 MCP tools).

- **ADD-only é contrato oficial** (item 1): o BQ é append-only — novos fatos
  acumulam e confrontam o pool via ranking determinístico, nunca overwrite
  silencioso. Resolução de conflito é questão de retrieval-time
  (`recall_weighted`/`supersede`/`resolve_conflict`), não mutação de write.
- **`remember_episodic` (item 2, mempalace)**: guarda o par user/response
  CRU em L2 timestamped (`md/L2/<ts>/u` e `/a`), sem extração/resumo — o
  antídoto à perda de contexto da extração. Devolve as keys. MCP:
  `remember_episodic`.
- **`feedback(key, positive, amount)` (item 3, cognee improve)**: re-pondera
  importance E confidence pelo resultado real (sobe/desce ambas, clamp
  [0,1], non-finite rejeitado, não ticka relógio). MCP: `feedback`.
- **`diary(node_id, limit)` (item 4, mempalace)**: episódicos L2 do agente,
  recentes primeiro (keys `ts/{:016x}` sortable — reverter). MCP: `diary`.
- **`profile(node_id, limit)` (item 5, supermemory)**: fatos L3/L4/L5 do
  agente por importância desc; texto via companion L2 quando o payload é
  embedding. MCP: `profile`.
- **`expire_old(now)` (item 6, supermemory)**: varre `sys/validity/` e marca
  `Invalidated` as janelas fechadas em `now`; idempotente; recall default
  (active-only) ignora; história via recall_historical. MCP: `expire_old`.
- **Scoping multi-agente (item 7, mem0 multi-tenancy)**: `MemoryMeta.scope:
  String` = **MDM1 v4** (migração explícita — v1/v2/v3 decodificam com
  `scope=""`; NMD1/TKLV intocados). O filtro de scope roda DENTRO do pool de
  candidatos do `recall_impl`: memória escopada nunca compete por vagas de
  outro scope; o recall global (sem scope) NÃO vaza de scopes (null-scoping
  implícito mem0). APIs: `set_scope`/`scope_of`/`recall_scoped(_historical)`.
  MCP `remember(scope=)`/`recall(scope=)`. **BUG FIX**: decode MDM1 não
  avançava `off` após `last_reinforced` (v3 era último campo; o v4 `scope`
  lia do offset errado) — disciplina "todo flag avança off".
- **Modos de retrieval (item 8, cognee `search_type`)**: MCP `recall` ganha
  `mode` = `semantic` (BQ+FP32) | `lexical` (BM25 sobre textos
  L2/L3, SEM embedding) | `hybrid` (semântico + lexical não-duplicados).
  **v1.1.9 / ADR-0008:** default MCP é **lexical**; semantic/hybrid exigem
  `embedding=` ou `NEURAL_SGDB_EMBEDDER=demo`.
  Core: `recall_lexical_scoped(_historical)`/`recall_hybrid_scoped`. O path
  lexical/hybrid agora honra o mesmo filtro de scope do recall (vazava
  antes). **`Engine::effective_scope(sk)`**: o scope do companion `/L2/`
  vem do primário `/L4/`/`/L5/`/`/L3/` do mesmo id (a meta do companion não
  carrega scope). Usar `effective_scope`, NÃO `doc.meta.scope`, em filtros
  de recall.
- **Retrieval temporal com intenção (item 9, mem0/Graphiti bi-temporal)**:
  `recall_temporal(query, k, at, w_sem, w_time)` re-ranqueia o pool
  semântico pela proximidade ao instante `at` — memórias VÁLIDAS em `at`
  (janela `from ≤ at < until`) sobem, as que não vigoravam descem, sem
  janela usa recência relativa a `at`. Responde "quando mudou X?" /
  "qual era o estado em T?". Escopado: `recall_temporal_scoped`. MCP:
  `recall_temporal` (`at` obrigatório).
- **Entidades 1-hop (item 10, Graphiti/cognee — modo barato)**: entidades são
  **metadado explícito fornecido pela camada superior** —
  `MemoryMeta.entities: Vec<String>` = **MDM1 v5** (migração explícita:
  v1–v4 decodificam com lista vazia; NMD1/TKLV intocados). O core **NUNCA
  extrai entidade de texto** (mesmo contrato do `Embedder`: quem fornece usa
  as MESMAS strings na escrita e na busca — 1-hop só casa strings idênticas).
  Índice derivado `Engine::entity_index` (entidade → storage keys),
  reconstruído do `sys/meta/` no rebuild, mantido por `persist_meta`/
  `write_meta`, limpo em `delete` (`remove_entities`). APIs:
  `set_entities`/`entities_of`/`recall_entities`/`_historical`/`_scoped`/
  `_scoped_historical` (rank por overlap desc → importância desc → key asc;
  `dist` = fração de entidades não cobertas). MCP `remember(entities=)` +
  tool `recall_entities`. **BUG FIX (bis)**: decode MDM1 não avançava `off`
  após o SCOPE (v4 era último campo; o v5 `entities` lia do offset errado) —
  disciplina "todo campo avança off", não só flags.
- **Testes/duração**: regressões por item (10 novos + scoped + temporal +
  modes + scope/entities reopen+rebuild). Hot test MCP cobre `recall_temporal`,
  os modos e `recall_entities`; tools = 22 (itens 2–6 adicionaram
  remember_episodic/feedback/diary/profile/expire_old; item 10 adicionou
  recall_entities).

## Post-audit v1.1.6 (hits TIPADOS para o consumidor máquina, 2026-08-19)

O retorno de recall é lido por OUTRA inteligência (não por humano) — e o canal
carrega dados que NÃO são palavras humanas (JSON de intenção máquina→máquina,
embeddings da era, código, binários). Antes, tudo passava por
`String::from_utf8_lossy` e o consumidor não sabia nem QUE datum era nem COMO
parseá-lo. Cada item com regressão; matrix **229+1 / 181+1 / 275+1**, gates
verdes, hot test 90/0 exit 0.

- **`src/ctype.rs` (no_std-safe)**: `ContentType` = Text | Json | Code |
  Embedding(dim) | Binary — HINT derivado na LEITURA (nunca persistido; o
  writer pode declarar via seam, mesmo contrato de `entities`/`Embedder`);
  `RecallPath` = Semantic | Lexical | Entities (o campo `dist` tem escala
  DIFERENTE por path — cosseno 0..1 vs BM25 normalizado; em `hybrid` o
  consumidor precisa saber qual é qual); `detect_content_type` (JSON =
  `{…}`/`[…]` delimitado; código = keyword (`fn `/`impl `/`return `/`=> `…) +
  UM segundo sinal estrutural (chave/semicolon/arrow/outra keyword) ou
  braces≥2 + semis/arrows — um `-> ` isolado em prosa ("L5 -> md/L2") NÃO vira
  code, o custo de rotular prosa como code (consumidor com menos contexto pode
  tentar parsear o texto) é maior que o de rotular code como text (verbatim);
  não-UTF8 → Binary), `embedding_dim_of` (len%4==0 e ≥4 — mesma regra do
  `index_doc`/S1).
- **`Hit` (v1.1.6)**: + `path`, `content_type`, `score` (bruto, ranking
  auditável), `matched_terms` (grounding BM25 — o "porquê" do casamento),
  `validity: Option<(u64,u64)>` (janela bi-temporal por hit), `rel: Option<
  String>` (companion `/L2/` → key do primário `/L4|L5|L3/`). `HitProvenance`
  + `last_reinforced`/`scope`/`entities`. **`Hit` NÃO é tipo wire** (MDR1 é)
  → sem quebra de formato. `recall_weighted`/`recall_temporal` CARREGAM o Hit
  (novos campos fluem de graça).
- **Projeção prosa só para Text/Json/Code**: Embedding/Binary → `text`
  vazio; o consumidor vê `type=Embedding(4)` e sabe que o datum é o payload
  binário (era ADR-0007), nunca `from_utf8_lossy`.
- **BUGFIX companion L5 (bughunt #13)**: o lookup do texto companion fazia
  `sk.replacen("/L4/","/L2/",1)` — no-op para keys `md/L5/` → o batch lia o
  PRÓPRIO doc L5 e projetava floats como prosa lossy (o bug exato que o
  pedido apontou). Agora `companion_key()` mapeia L4 E L5 → `md/L2/<id>`;
  sem companion, o tipo cai para o payload (Embedding/Binary) e o texto fica
  vazio (batch com texto vazio NÃO sobrescreve o tipo).
- **`LexicalIndex::search`** retorna `(key, score, matched_terms)` — termos
  da query que casaram, deduplicados por doc.
- **`Sgdb::primary_of`**: `md/L2/<id>` → primário existente (`/L4/`→`/L5/`→
  `/L3/`) para follow-ups (`explain`/`supersede` miram o primário).
- **`Hit.payload_type` (v1.1.6 item 3)**: o datum REAL do primário — para um
  hit semântico L4/L5 (com ou sem companion) é `Embedding(dim)` do payload; o
  consumidor re-usa o vetor com o MESMO modelo (era ADR-0007), mesmo quando a
  projeção `content_type` é Text (companion). Para um companion `/L2/` via
  lexical/entities, `primary_of` agora devolve `Option<(String, ContentType)>`
  (tipo do payload do primário) — 3 sites de construção (recall_impl,
  recall_lexical_impl, recall_entities_impl) preenchem `payload_type`.
- **`rag_context_reranked` (v1.1.6 item 4 — lição P1/P5)**: o gargalo é
  ESCOLHER o que entra no prompt. `Sgdb::rag_context_reranked(emb, query_text,
  k)` = pool AMPLIADO (`recall_oversampled` oversample 8, top-4k) + rerank por
  ancoragem lexical (tokens do query — `lexical::tokenize`, agora `pub(crate)`
  — presentes no texto do hit, substring lowercased) → score desc → dist asc.
  Linha expõe `anchors=N` (o "porquê" é auditável); mesmo teto de bytes do
  `rag_context_limited`. MCP `rag_context` ganhou `rerank=true` (só no mode
  semantic default).
- **MCP `fmt_hit`** (unificado p/ recall todos os modes + recall_temporal +
  recall_entities): `- {key} | {text} (d=..) [state=.. imp=.. conf=.. src=..
  path=.. type=.. terms=.. rel=.. valid=..]` — invariantes preservadas
  (prefixo `- {key} | ` = paginação `split(" | ")`; sufixo abre ` [state=`).
  `payload=..` só aparece quando difere de `type` (datum real ≠ projeção).
  `rag_context` ganhou `mode` (semantic/lexical/hybrid) devolvendo hits
  tipados no lexical/hybrid. Nenhum tool NOVO (22 permanece).
- **MCP `format=json`** (v1.1.6 item 1): recall, recall_temporal,
  recall_entities e rag_context aceitam `format=json` → hits ESTRUTURADOS
  (`[{key,text,dist,score,path,type,dim,matched_terms,validity,rel,provenance}]`)
  com strings ESTÁVEIS (`path= semantic|lexical|entities`, `type=
  text|json|code|embedding(bin)`) — o consumidor máquina parseia sem depender
  da projeção prosa nem do `Debug`. Default continua a prosa (invariantes).
  Em `rag_context` semantic + `format=json` usa `recall` (hits) em vez do
  core `rag_context` (string). Hot test 86/0 (2 novos: recall json + rag json).
- **Seam de WRITE — `set_content_type` (v1.1.6 item 2)**: `MemoryMeta.
  content_type: Option<String>` = **MDM1 v6** (migração explícita: v1–v5
  decodificam com `None`; NMD1/TKLV intocados). Quem fornece declara o rótulo
  ESTÁVEL (`text`/`json`/`code`/`embedding`/`binary` — `stable_label`/
  `parse_stable_label` em `ctype.rs`); o consumidor deixa de depender do
  detector heurístico (a saga type=Code era adivinhação). Rótulo inválido →
  `SgdbError::Invalid` na escrita. A declaração PROPAGA para o companion
  `/L2/` do primário (L4/L5) — semântico e lexical tipam igual. **declared
  wins** nos 3 sites de construção do Hit (`resolve_content_type` em sgdb.rs):
  Embedding declarado absorve a dim do payload; Embedding/Binary declarado
  NUNCA rende prosa (`renders_prose` guarda `Hit.text`). MCP `remember(type=)`.
  `content_type_of(key)` lê a declaração. `meta_for_import` carrega a
  declaração na replicação (o tipo viaja no MDR1).
- **`examples/two_ai_protocol.rs` (v1.1.6 item 5)**: o contrato COMPLETO
  máquina→máquina, ponta a ponta (16 auto-checks): IA-A (writer) grava JSON de
  intenção, JSON NÚMERO `"42"` (o detector diria Text — o seam remove a
  adivinhação), binário não-UTF8 (L3 + entidade `datum/checksum`) e vetor da
  era — todos DECLARADOS via `set_content_type`; IA-B (reader) consome os hits
  TIPADOS: `content_type` (declarado vence), `payload_type` (Embedding(dim) do
  primário), `rel` (companion → primário), `matched_terms`; parseia JSON
  verbatim, segue `rel=` e re-lê o payload do primário, consome o binário cru
  pela key (bytes idênticos, nunca `from_utf8_lossy`). Determinístico
  (InMemory, sem LLM, embedding LCG do exemplo). Exit 0 sse 16/16.

## Post-audit v1.1.10 (cognitive metadata, 2026-08-20)

Itens 1/2/3/5/6 de `docs/future-horizons.md` entregues com regressão cada;
matrix **243+1 / 289+1 / 195+1**, gates verdes, hot test **95/0**.

- **Decay de importância Ebbinghaus (item 1)**: `Sgdb::decay_importance(
  now, &DecayConfig)` — importância decai exponencialmente com a idade
  (desde `last_reinforced` ou `created_tick`) em direção ao `floor`, nunca
  sobe; abaixo de `decay_state_at` o estado vira `Decayed` (recall
  active-only ignora; história via `recall_historical`). IDEMPOTENTE para o
  mesmo `now` (relógio = input; 2ª passada → 0). `exp_f32` = IEEE + série
  (mesmo ponteiro de `sqrt_f32`/`ln_f32`); `f32::round` NÃO existe no core
  deste alvo — arredondar por sinal (`+0.5`/`−0.5` + trunc `as i32`).
- **Consolidação por recorrência (item 2)**: `consolidate_recurrences` —
  episódicos L2 timestamped com MESMO texto normalizado (BM25 `tokenize`)
  repetido `min_repeats`+ → fato L3 determinístico
  `md/L3/consolidated/<fnv1a(norm):016x>` VERBATIM (episódio mais antigo),
  `parent_ids` (version_ids) + `derived_from`. Dedup: payload igual → NO-OP
  (sem bump de versão); `made` conta CRIADOS (não grupos — lição do teste).
  Normalização colide `ONDE`/`onde` e pontuação — sem extração de entidade.
- **`recall_weighted_full` + breakdown (item 3)**: pesos por sinal (sem,
  rec, imp, **conf**, **src**) e `Hit.score_breakdown: Option<ScoreBreakdown>`
  (penalidades 0..1 + total). `trust: &[(node_id, f32)]` = confiabilidade da
  fonte (fora do mapa → 0.5 neutro; `Sgdb::open` usa node_id **1**, não 0).
  `recall_weighted` legado delega com `RecallWeights::legacy` (w_conf=w_src=0
  → ordem idêntica, garantido por teste). Breakdown SEMPRE preenchido no
  recall_weighted_full (também no recall_weighted via delegação).
- **Auditoria hash-chain (item 5)**: `src/audit.rs` (wire `AUD1`, fuzzado em
  `wire_fuzz`). `audit_checkpoint(now)` → elo `sys/audit/<seq:016x>` com
  `prev_hash` (FNV-1a do elo anterior), `digest` (FNV-1a do estado ordenado
  `md/`+`sys/meta|state|validity`; `sys/audit/` NÃO assina a si mesmo) e
  SNAPSHOT das side-tables. `audit_verify` → `AuditReport` (`chain_intact`,
  `digest_matches_last` = tamper-evidence sem cripto, ADR-0006). `rollback_to
  (seq)` restaura o snapshot + remove metas de memórias pós-checkpoint;
  **payloads NÃO são revertidos** (ADD-only; undo de conteúdo = DAG causal)
  e um marcador de rollback fecha a chain. `audit_seq_from_key` lê **hex**
  (`u64::from_str_radix`, não `parse`). Chaves do ledger têm largura fixa
  16-hex (regra ART: sem prefix keys).
- **Write-path hardening (item 6)**: `validate_written` rejeita chave/scope/
  entidade com `..`/`.` (componente), NUL/control (`<0x20`/`0x7F`), `#`
  (separador reservado de `sys/rel/`) ou > `MAX_KLEN` — em `remember_semantic`,
  `remember_text_with`, `set_scope`, `set_entities`, `Sgdb::put`. Mensagens
  `SgdbError::Invalid` ESTÁTICAS. Nada é gravado.
- **MCP**: `curate` ganhou ops `decay`/`consolidate`/`audit_checkpoint`/
  `audit_verify`/`rollback_to` (4 tools listadas permanecem; expand_tool
  mapeia `curate`→op e o dispatch tem arms por nome). Hot test fase 6b:
  episódicos precisam de `now` DISTINTO por chamada (senão as chaves
  `md/L2/ts/<hex>` colidem no mesmo ms e sobrescrevem — grupo nunca chega a
  `min_repeats`).

## Agent decision protocol (v1.1.4, exemplo `agent_protocol.rs`)

O core NÃO decide — ele dá o MATERIAL da decisão. O exemplo
`examples/agent_protocol.rs` codifica a disciplina de uso da camada superior
(itens 2–6, 12 auto-checks): **ontologia de entidades** (strings canônicas
`kind/name` — mesmas na escrita e na busca; 1-hop só casa strings idênticas),
**fato estruturado** (`Fact {subject, predicate, object}` + entities + scope;
verbatim via `remember_episodic`), **evidência ponderada por provenance**
(`recall_weighted` com w_imp forte puxa memória confiável antes de legada),
**ciclo de vida** (`learn_fact` supersede o antigo, feedback positivo, 
`expire_old` periódico) e **protocolo de duas passadas** (`gather_evidence`
coleta SEM escrever; passada 2 registra o aprendizado). Regra de ouro do
protocolo: memória de outro scope NUNCA vira evidência (filtro em todos os
recalls).

## Agent decision protocol v2 (P1–P7, exemplo `memory_arena_eval.rs`)

Protocolo v2 = o que a pesquisa de 2026 (SmartSearch 2603.15599, MemoryArena
2602.16313, survey "Memory for Autonomous LLM Agents" 2603.07670, FSFM
2604.20300) diz sobre o USO da memória. `agent_protocol.rs` agora tem **23
auto-checks** (itens 2–6 + P1–P6):

- **P1/P5 — rerank gate + verbatim**: o gargalo não é achar, é ESCOLHER o que
  entra no prompt (SmartSearch: recall 98.6% mas só 22.5% da evidência dourada
  sobrevive ao truncamento sem rerank). `rerank_gate` = pool HÍBRIDO
  (`recall_oversampled` semântico ∪ `recall_lexical`) + rerank por ancoragem
  lexical (tokens do query no texto do hit) ANTES de compilar. Fato EXATO fica
  VERBATIM em L2 (`remember_episodic`): o BQ só indexa L4/L5 — a via lexical
  recupera (verbatim > abstração, achado MemoryArena).
- **P2 — write-path filter**: `remember_fact_checked` prova pelo 1-hop de
  entidades se `subject predicate` já existe; objeto igual → DEDUP (sem version
  bump, sem churn de manutenção), mudou → escreve (version bump, identidade
  estável) — o estágio de "memory management" do unified framework.
- **P3 — reflection grounding**: `store_reflection` cita ≥1 evidência
  episódica (`DerivedFrom` do hit + `Supports` da evidência — trilha
  auditável); `recheck_for_contradiction` busca ATIVAMENTE evidência contra a
  crença e marca `Contradicts` (anti erro auto-reforçado).
- **P4 — esquecimento + bi-temporal**: `open_session` roda `expire_old` na
  abertura (FSFM/Ebbinghaus); "qual era o estado em T?" vira
  `recall_temporal` (janela que cobre `at` = penalty 0; não cobre = penalty 1).
- **P6 — checkpoint multi-sessão**: `open_session` carrega as restrições
  LATENTES do scope via `recall_scoped` (o ambiente não as reestateia —
  MemoryArena); recall global não vaza de scopes.

**P7 — `memory_arena_eval.rs`**: avaliação da UTILIDADE (não do recall) da
memória, estilo MemoryArena: loop memória–agente–ambiente com subtarefas
INTERDEPENDENTES em múltiplas sessões, medindo SR (success rate binário) e sPS
(soft progress). Config A (naive hoarder: global, semântico puro, append com
timestamp) vs Config B (protocolo v2). Seção 1: quiz de recall estático —
AMBOS saturam 3/3 (memorização não distingue). Seção 2: 3 tarefas agênticas —
B 3/3, A 0/3 (shopping/restrição escopada, formal/verbatim exato,
lifecycle/estado corrente). Determinístico (InMemory, sem LLM), exit 0 sse
quiz empata E SR(B) > SR(A) E sPS(B) > sPS(A).

## AI-user audit (2026-09-10)

Full agentic evaluation (all gates + stress/bench/protocols + agent-loop sim).
Two production bugs found and fixed, each with a regression test:

- **no_std gate broken (v1.1.15 regression)**: `examples/wasm_backend.rs` had
  no `[[example]]` entry — auto-discovery built it under `cargo test
  --no-default-features` and the `?` on `SgdbError` failed
  (`std::error::Error` needs `std`). Fix: `required-features = ["std"]` in
  `Cargo.toml`. Matrix restored: 257+1 / 303+1 / 209+1.
- **Meta lineage write-amplification bomb (crítico p/ agentes)**:
  `persist_meta` (bump_version) empilhava 1 parent em `parent_ids` por
  overwrite e re-encodea o blob inteiro — `remember_exchange` (last_user/
  last_asst, o caminho mais quente) crescia O(turns²): 68 KB de meta aos 2k
  turnos, ~13 GB de lixo aos 20k (stress OOM), 22.5 ms/op. Fix: janela
  `MAX_PARENT_IDS` (64, `limits.rs`) mantém os ancestrais MAIS RECENTES;
  histórico completo permanece em `sys/version/`. Pós-fix: meta 2.3 KB flat,
  68.6 µs/op (35×), 45 MiB em vez de 1.6 GiB no mesmo workload. Teste:
  `overwrite_lineage_window_bounded`.

Gaps medidos (NÃO bugs — roadmap):
- **`Sgdb::open` rebuilda TODOS os índices**: ~16 ms/500 docs, linear
  (~1.6 s @ 100k) pago em cada restart de sessão. O TickvFile já tem fast-mount
  (TKCK) — falta o mesmo para ART/BQ (persistir snapshot do índice + delta).
- **`stress` default (`STRESS_REOPEN=100k`) roda ~40 min** — cada open/rebuild
  custa ~24 ms até num DB de 101 docs. Documentado no examples/codemap.
- **recall@5 BQ coarse (legado) 22–35%** — **v1.1.17 ADC-lite dual-path**
  sobe para **24–40%** (1×…16×) sem mudar bitvecs; ainda é filtro+rescore,
  não ANN denso. Gap residual: ADC full-precision / random rotation.

Harness novo: `examples/agent_sim.rs` — loop de agente real (P50/P99 por
turno, exact vs paraphrase, isolamento de scope). Paraphrase MISSA no lexical
(BM25, by design — agents precisam de rerank/semântico para paráfrase).

## Post-audit v1.1.17 (recall quality, 2026-09-16)

- **ADC-lite dual-path**: `corpus_sums` por dim; `bq_top_k_f32_dual` =
  `top_k_f32(q) ∪ top_k_f32_minus_mean(q, mean)`; FP32 rescore decide.
  APIs: `quantize_f32_minus_mean`, `Sgdb::corpus_mean`.
- **State-first**: empates dentro de `SCORE_TIE_MARGIN` ordenam por
  `created_tick` desc (versão corrente antes do legado).
- Matrix: **275+1 / 321+1 / 227+1**; `MCP_CONTRACT_VERSION` = **1.1.17**.

## Post-audit v1.1.21 (integridade do índice derivado + medição de open)

Release 1/3 do plano de melhorias (itens 1, 2, 3, 6) — **tudo aditivo, nada muda
comportamento de recall**. Sem mudança de formato. Contrato MCP → **1.1.21**.
Matrix corrente (pós-v1.2.0): **362+1 / 408+1 / 300+1**. D4/D5/D9 fechados
(`set_tie_margin` calibra o state-first; onboarding/steps `{step,text}`;
unseen_scopes `{label,count}`)..

- **`index_fingerprint` (ADR-0011)** — oráculo canônico do estado derivado;
  invariante `fp(open) == fp(rebuild_indices())`. **Três exclusões que são o
  design, não otimização:** (a) **ids** — `NEXT_ID` é contador GLOBAL DE PROCESSO,
  logo o mesmo corpus dá ids diferentes a cada open; hashear id seria instável
  entre processos (o fingerprint resolve `id → storage_key` e hasheia a CHAVE);
  (b) **órfãos do BQ** — hashear `bq.len()` contava os inertes e quebrava a
  simetria de deleção **e** a estabilidade da recompacção (bug pego pelo teste
  `index_fingerprint_ignores_bq_orphans`); (c) **floats**. Custo O(n log n):
  NUNCA no `health` default — use `Sgdb::index_fingerprint()` ou
  `health(view=index)`.
- **`corpus_mean` com invariante (`validate` §5)** — counts por **igualdade
  exata** (divergência = algum caminho de delete/overwrite não subtraiu), somas
  com **tolerância relativa `1e-9`**: a adição `f64` **não é associativa**, o
  rebuild acumula noutra ordem, então igualdade exata daria **falso positivo em
  produção**. `corpus_add` e `payload_floats_truncated` são compartilhados entre
  o caminho incremental e o recompute — comparar critérios diferentes seria
  inútil por construção. `corrupt_corpus_sums_for_test` é `#[cfg(test)]`
  (não se cria API pública que "mente" só para ser testável).
- **Métricas de `open` (ADR-0009 §4)** — `open_rebuild_ms_last`/`_max`/`opens` no
  `Metrics`, no `HealthReport` e em `health(view=index)`. **`no_std` reporta 0**:
  não existe `Instant` no core do alvo e **não se inventa seam global de
  relógio por métrica** — ausência declarada, não número falso. `opens` é
  contador de PROCESSO (o histórico entre restarts é do host, como o ADR diz).
- **`ALIAS_SURFACE` + `did_you_mean`** — a superfície de alias virou TABELA (34
  nomes, pinada por teste); a contagem documentada era 23 (rework v1.1.8) e
  estava velha. Tool desconhecida segue erro `-32602`, agora com
  `data.did_you_mean` + `listed_tools` + `alias_count`.
- Corpo de teste: **chave com largura fixa** quando há loop (`dr/003`, não
  `dr/3`) — a ART não suporta prefix-key (regra 4) e `dr/3` é prefixo de `dr/15`.
- Verificado: lib **315+1**, p2p **361+1**, no_std **265+1**; clippy/rustdoc
  `-D warnings` verdes; bare-metal ok; hot test **102/0**.

## Post-audit v1.1.22 (math consolidado + recall adaptativo — itens 5 e 8)

Release 2/3 do plano de melhorias. Sem mudança de formato (NMD1/TKLV);
`MCP_CONTRACT_VERSION` → **1.1.22** (superfície MCP inalterada — o pin marca a
build do server). Matrix **330+1 / 376+1 / 274+1**, gates verdes.

- **`src/math.rs` (item 5)**: `sqrt_f32`/`ln_f32`/`exp_f32` num módulo único,
  **movidos sem tocar na aritmética**. O guard de "mover não tocou" é
  `bm25_ranking_is_frozen_across_math_move` (ordering E scores): `ln_f32` entra
  no IDF **e** no TF do BM25, logo o ranking congela o polyfill.
  **Doc corrigida**: o `ln_f32` prometia "~1e-5" e o erro relativo medido é
  **5.9e-2** (x=1.85) — 3 ordens pior. Não é bug (o BM25 só precisa de ORDEM
  consistente), mas o bound de regressão agora é o valor medido (5.9e-2), não o
  aspiracional. Testes de `math.rs` são **host-only** (`#[cfg(all(test, feature
  = "std"))]`): o oráculo é `f32::ln`/`exp` do `std`, que não existe no core.
- **`recall_adaptive` + `AdaptiveRecall` + `RecallProbe` (item 8, ADR-0012)**:
  o esforço de recall vira consequência da **ambiguidade da fronteira do
  top-k**. Degraus `1→4→8→16`; em cada um pede `k+1` hits (sentinela) e para
  quando o gap CRU entre `hits[k-1]` e `hits[k]` passa de `SCORE_TIE_MARGIN`.
  Duas armadilhas que os testes pegaram: (a) comparar pelo **bucket**
  `score/(MARGIN+1)` do state-first — buckets têm bordas arbitrárias e dois
  docs a 0.0026 de cosseno caíam em buckets diferentes, "parecendo decididos";
  usar `abs_diff` no score cru. (b) `survivors <= k` é AMBÍGUO: só é decisivo
  se o orçamento **não saturou** (`RecallProbe::saturated`) — senão um `scope`
  cujos docs ficam fundo na ordem do BQ devolveria top-k truncado em silêncio.
  **Opt-in obrigatório**: escalar adiciona candidatos e pode mudar a ORDEM,
  então o `recall` default fica intacto. `recall_impl` virou wrapper sobre
  `recall_impl_probe` (mesma passada + 2 contadores); `metrics.recalls` conta
  RECALL LÓGICO (as passadas internas do adaptativo somam 1).
  **VEREDITO MEDIDO (bench, 2 regimes)**: clusters densos 44% de recall@5 vs
  40% do dual 16× fixo, a 338.6 candidatos/query contra ~160 de uma passada —
  e 62% das queries de um corpus espalhado ainda escalam até o teto. Ou seja,
  com `SCORE_TIE_MARGIN` como threshold **"ambíguo" é o caso comum**: o valor
  entregue é o INSTRUMENTO (o host vê `oversample_used`/`escalations`/
  `boundary_decisive`/`probe` e decide o próprio teto), não um ganho.

## Post-audit v1.1.23 (revisão de documentação + superfície anunciada)

Auditoria de `docs/` + raiz. Sem mudança de formato; `MCP_CONTRACT_VERSION` →
**1.1.23** porque a superfície VISÍVEL mudou (o `enum` anunciado).

- **BUG DE CONTRATO (o achado que importa): `health(view=index)` era
  indescobrível.** O handler do v1.1.21 servia o view, o hot test o exercitava
  com sucesso — e o `enum` do schema em `tools/list` NÃO o listava. Quem lê o
  schema é o MODELO, não o código: feature entregue, testada e invisível.
  Guard novo no hot test: **o `enum` anunciado deve listar todo view que o
  handler serve** (análogo, para o schema, do que o `ALIAS_SURFACE` faz para os
  nomes de tool).
- **Lição de processo, e agora regra: docs fazem parte de fechar o release.**
  Os cinco releases anteriores deixaram para trás `README.md`,
  `VERSIONING.md`, `docs/api.md`, `docs/architecture/*` (status em `v1.1.11` e
  `v1.1.17`) e `docs/memory-landscape.md` (hot test 84/0). O que achou tudo foi
  um `grep` pelo número de versão ANTERIOR: **um bump que não passa o grep do
  estado antigo deixa a divergência entrar em silêncio.** Antes de fechar
  release: `grep -rn "<versão anterior>" --include=*.md .` e conferir cada hit
  (os históricos — CHANGELOG, seções de auditoria — ficam).
- **Três lugares onde o mesmo tipo de erro apareceu**, todos por prosa divergir
  do código: contagem de aliases (23 vs 34, v1.1.21), precisão do `ln_f32`
  (~1e-5 vs 5.9e-2, v1.1.22) e o `enum` do `health` (v1.1.23). A defesa que
  funcionou nas três foi **tabela pinada por teste** (`ALIAS_SURFACE`) ou
  **schema anunciado checado por asserção** — não documentação em prosa.
- Matrix: **330+1 / 376+1 / 274+1**; hot test **103/0**.

## Post-audit v1.1.26 (descoberta de escopo + anunciado == servido)

Bug de consumidor achado **usando** o DB (flush do harness contra o banco real),
não lendo código — o mesmo método do v1.1.25, e o segundo achado seguido que veio
do ritual de fim de tarefa em vez da leitura. Sem mudança de formato; contrato
MCP → **1.1.26** (dois campos visíveis mudaram de VALOR). ADR-0015.

- **O ponto cego:** `curate(op=commit_run, scope_run="release-x")` — o caminho
  natural do ADR-0010 — grava `ScopeDims{user:"", run:"release-x"}`. Como o
  legado espelha `user` (ADR-0013), `scope == ""`, e o `scope_distribution`
  classificava escopo com exatamente esse campo: o doc era contado como
  **GLOBAL**, `global_memory_count` mentia, `scope_labels`/`scopes_to_probe`
  nunca o listavam, `recall(scope=…)` dava 0, o global dava 0 (null-scoping
  correto) — e a única função que o enxergava (`scope_distribution_dims`) **não
  era exposta por superfície nenhuma**. A memória recém-gravada não tinha
  NENHUMA rota documentada até ela.
- **O terceiro mecanismo (o que faltava): `scan_scope_metas`.** Global é
  `scope == ""` **e** dims globais. Um scan, uma classificação: `global`,
  `legacy` (alcançável por `scope=`), `dims_only` (só por filtro multi-dim).
  `scope_distribution`, `scope_distribution_dims` e `scope_probes` viraram
  projeções dela — a regra estava **copiada em três funções** e a cópia divergiu
  (era a lição do v1.1.25, no mesmo padrão: regra duplicada → N-ésima diverge).
- **Procedência viaja, porque forma não carrega informação.** `ScopeProbes{
  legacy, dims_only}` — duas listas, duas rotas. A label sozinha é ambígua: um
  `scope` legado pode conter `/` (os conectores usam
  `tenant/x/agent/y/workspace/z`), então por forma não se distinguem de uma
  label de dims. Quem sabe qual rota usar é quem a produziu.
- **`announced == served`, invertido.** O schema do `recall` anuncia
  `scope_user/agent/app/run` desde o v1.1.14 e o handler lia só `scope`:
  `recall(scope_run="x")` respondia **igual** a `recall()` — 0 hits,
  `isError:false`, mais um hint mandando usar `recall(scope=…)`, que também dava
  0. E o sub-modo `entities` **já honrava** dims (roteado para `recall_entities`):
  dois usos do MESMO tool com comportamentos diferentes. É o achado do v1.1.23
  (`view=index`) na direção oposta — mesma raiz: **o modelo lê o schema, não o
  código**.
- **Recusar em voz alta é parte do contrato.** Onde o core não tem rota de dims
  (`hybrid` RRF, `temporal`) a chamada falha com erro acionável em vez de
  responder o pool global — que vazaria escopo, exatamente o que o null-scoping
  existe para impedir. Mesma postura do S1 (dim mismatch).
- **A invariante do ADR-0013 tinha um furo na escrita com AMBOS.**
  `remember(scope="proj/x", scope_run="r1")` gravava `scope="proj/x"` com
  `dims.user == ""`: o `finish_remember` promovia o legado para `dims.user` só
  quando as dims estavam TODAS vazias, e o `set_scope_dims` seguinte clobberava
  o write-through do `set_scope`. Como `effective_scope_dims` prefere dims
  não-globais, a dim `user` era **perdida** — filtrar por `scope_user` não achava
  e filtrar por `run` achava sob outro user. Terceiro bug do mesmo dia nessa
  família, cada um com teste de mutação.
- **Descoberta não pode ser limitada por formatação.** `scopes_to_probe` vinha
  de `health.scope_labels`, que faz `truncate(8)` por EXIBIÇÃO: o 9º escopo mais
  populoso era indescobrível. Agora vem da distribuição completa, e
  `scopes_to_probe_dims` carrega descritores `{label,user,agent,app,run,count}`
  já no shape dos argumentos do `recall`.
- Matrix **342+1 / 388+1 / 286+1**; gates verdes; hot test **119/0** (+9
  asserções). O `scope_blind_spot_probe` foi promovido a teste de regressão e
  removido.

## Post-audit v1.1.25 (payload_type honra a camada)

Bug de consumidor achado **usando** o DB (flush do harness contra o banco real),
não lendo código. Sem mudança de formato; contrato MCP → **1.1.25** (o VALOR de
um campo visível mudou).

- **`Hit.payload_type` declarava `Embedding(dim)` para prosa L3.** A regra em uso
  era a do `index_doc` (`len % 4 == 0 && >= 4`) — que **qualquer texto de tamanho
  múltiplo de 4 satisfaz** (25% deles). Um L3 de 16 B respondia
  `Embedding(4)`: um consumidor máquina reusaria um vetor inexistente. Agora só
  **L4/L5** rendem `Embedding`; fora delas o payload passa pelo detector normal.
  `embedding_dim_of` ganhou a precondição de camada na doc.
- **A decisão estava duplicada em 4 call sites** (recall semântico,
  `recall_impl_dims`, entidades, `primary_of` — este com branch explícito para
  L3). Virou função nomeada em `src/ctype.rs`: `payload_content_type(key,
  payload, has_bitvec)` + `key_carries_embedding(key)`. Lição: quando a MESMA
  regra aparece copiada em N lugares, o N-ésimo divergirá — e o consumidor acha.
- **Teste com mutação**: removida a guarda de camada, o teste falha com a
  asserção exata; restaurada, passa. Regra de casa: teste de fix de tipo/contrato
  só vale depois de provar que ele morre sem o fix.
- Matrix: **339+1 / 385+1 / 283+1**; hot test **110/0**.

## Post-release v1.2.1 (fork/merge de memória — seekdb item 1, 2026-09-25)

Item 1 do plano seekdb (`docs/seekdb-analysis.md`). Contrato MCP → **1.2.1**.
Matriz **370+1 / 416+1 / 307+1**; hot test **150/0** (fase 6e fork/merge).

## Post-v1.2.1 batch (otimizações medidas, 2026-09-25)

Após o fork/merge, o lote de otimizações apontado pelos benches (tudo
medido, nada especulativo):

- **Delete O(1) — três índices reversos** (o achado maior da sessão):
  `engine::delete` varria `clock_index` + `entity_index` + `id_to_sk`
  INTEIROS por delete (3 × O(N)). Reversos: `sk_clocks` (sk → clock
  entries, preenchido no `index_doc` junto do forward),
  `remove_entities_exact` (entidades da própria meta — ela já é lida no
  delete) e `sk_ids` (sk → ids; overwrites podem ter >1 id). 30k deletes
  @ 60k docs: **265 s → 43 s (~6×)**. Teste
  `delete_is_o1_via_reverse_clock_index` (invariante reverso ⊆ forward +
  índices esvaziam após delete total). `keys_for_clock` intocado.
- **`impl Storage for Box<dyn Storage>`** — forward impl (hosts que
  escolhem backend em runtime; o MCP agora usa `Box<dyn Storage>`).
- **TickvFile buffered no MCP** — `NEURAL_SGDB_TICKV_BUFFERED=1` +
  db `.tk`/`.tickv` = `open_buffered` (~23× no write). Default `.db` =
  FileStorage inalterado.
- **bench_concurrent passo 0** — lock-wait vs op-time: tail P99 é
  OP-TIME (lock-wait ~0,2 µs); refactor de lock seria esforço perdido.
- Lição de sessão: um bench que "não vale" (delta BQ rejeitado) pode
  esconder o achado real (delete O(N)) — medir SEMPRE antes de descartar.
- **no_std gate quebrou no fechamento do release (recorrência do
  v1.1.15)**: `bench_tickv_buffered` novo sem entrada `[[example]]` —
  auto-discovery constrói ele no `cargo test --no-default-features` e o
  import de `TickvFile` falha (gated). E `mcp_server` JÁ estava sem
  required-features (latente — nenhum exemplo novo tocava `TickvFile`
  desde que virou gated... o gate só não tinha rodado depois). Fix:
  `[[example]]` + `required-features = ["file-storage"]` para ambos.
  REGRA: **todo exemplo novo que importa tipo gated (TickvFile/
  FileStorage) precisa de entrada `[[example]]` com required-features** —
  verificado rodando o gate no_std ANTES do commit de release.

- **`Sgdb::promote_run(filter, base_dims, strategy)`** — o MERGE do
  fork/merge: promove memórias ATIVAS do run (sandbox) ao escopo base.
  Convenção de identidade: keys do run derivam da base por prefixo
  `<run>/` (`base_key_of` reverte; keys sem o prefixo NÃO são
  promovidas). Key nova → escreve re-escopada (run vazio); texto igual →
  dedup sem version bump; texto diferente → estratégia do host
  (`Fail` recusa em voz alta / `Ours` run vence, overwrite preserva
  memory_id / `Theirs` base vence, fica no run em `conflicts_kept`).
  ADD-only preservada; core reporta, nunca decide.
- **Gotchas pegos**: (1) `doc.key` é a key CRUA (sem `md/L{N}/`) — o
  `engine.put` monta o storage key sozinho; passar o sk completo gerava
  `md/L3/md/L3/...`; (2) companion copy: L3 não tem companion — copiar o
  próprio doc com layer L2 não trocada gravava em cima do primário;
  agora só L4/L5 copiam companion (com `cd.layer` setado); (3) o handler
  single do `remember` duplicava a lógica do batch — delegou ao
  `remember_one` (lição v1.1.25); (4) `SgdbError::Invalid` é
  `&'static str` — mensagens estáticas, sem format!.
- **Gap 0 (bench_concurrent)** fechado antes: P50 sub-ms, **P99 NÃO é
  flat** (Mutex global + flush TKLV). Números no BENCHMARKS.md.
- **`remember` aceita `key=` explícita** (opt-in; default gera `mcp/…`).
- **`Storage: Send`** (1 linha) — exigido pelo bench concorrente.

## Integração s410 (commits do remote, 2026-09-29)

Quatro commits da sessão s410 (kernel/neural-os-core) pousados no remote e
reintegrados PÓS-release 1.2.1 — todos aditivos, sem mudança de formato:

- **`feat(s410f)`** — core CRDT (`merge_remote`/`MergePolicy`/
  `MergeVerdict`) disponível SEM feature `p2p`: hosts embutidos (`no_std`,
  Ring 0) não precisam de transporte UDP para decidir merge.
- **`feat(s410g)`** — `pub const VERSION` (`CARGO_PKG_VERSION`) para o host
  logar a versão do crate no init (telemetria honesta de build).
- **`perf(MG4)`** — `checkpoint_l0l1` via `put_many` + `Sgdb::put_many_raw`
  (replicação em massa: 1 operação de storage para N NMD1 crus).
- **`feat(s410m-b)`** — `AUDIT_OP_FORGET` (op=2): `Sgdb::audit_forget(sk, ts,
  reason)` anexa elo de esquecimento à hash-chain — a memória some do recall,
  a EVIDÊNCIA de que existiu sobrevive. `reason` viaja no `digest` (hash do
  reason) + no `meta` do snapshot-item; semântica do `digest` POR OP
  documentada no módulo `audit.rs` (CHECKPOINT = estado, FORGET = reason).

**Gate no_std quebrou na integração (recorrência v1.1.15/v1.2.1, 3ª vez) —
sabor diferente**: os TESTES do módulo `crdt.rs` usavam `String`/`format!`/
`vec!` sem import de `alloc` — no host com `std` compila (prelude), no gate
`cargo test --no-default-features` não. REGRA ampliada: **em módulos
no_std, imports de `alloc::string::String`/`alloc::format`/`alloc::vec`
valem TAMBÉM para `mod tests`** — não confie no prelude; o gate no_std é
o único que pega. Matriz pós-integração: **401+1 / 417+1 / 338+1**; hot
test **150/0** (contrato MCP 1.2.1 intocado).

## Post-release v1.2.0 (agentic write path + fast-mount sem teto, 2026-09-25)

Lote de 4 itens em 5 commits + release. Contrato MCP → **1.2.0**. Matriz
**362+1 / 408+1 / 300+1**; hot test **146/0** (fases 7c batch/dedup/decide
+ 7d preview/stale).

- **(a) Batch + dedup + decide inline** — `remember` aceita `memories[]`
  (teto 64; item herda scope/dims do topo com override; helper
  `remember_one` fatora a lógica single — batch reusa sem duplicação).
  `if_exists=add|reinforce|supersede|reject` (default `add` — ADD-only
  intacta): probe de equivalência por **1-hop de entidades** (com
  entidades) ou **tokens + texto igual** (sem); `supersede` usa a API
  oficial do DAG, NUNCA `set_state` cru. `decide` carrega as respostas
  tipadas TAMBÉM no `content[0].text` (JSON na 2ª linha) — o consumidor
  que lê só o text não perde o payload (o `structuredContent` é secundário
  no canal padrão).
- **(b) Preview + stale candidates** — `recall` aceita `max_payload_bytes`
  (opt-in, default full, char-boundary safe, marca `…`);
  `health(view=tensions)` lista `stale_candidates`: pares de memórias
  ATIVAS com mesma entidade + jaccard ≥ 0.7 (teto 20). REPORT, não decisão
  — o ADD-only torna múltiplas memórias por entidade legítimo. Nova API
  core `Sgdb::text_of(key)`: L3 direto, L4/L5 via companion `/L2/` —
  reports que precisam de texto NÃO fazem N consultas de recall.
- **(c) IDX2 — snapshot paginado** — o teto MAX_VLEN (1 MiB, ~7k writes)
  saiu. Key primária `sys/idx/snapshot` = header IDX2 de 32B
  (magic+ver+fp+written_at+total/chunk_len/n_parts, coerência
  `total == ceil` validada no decode); blob IDX1 (v1, intocado) fatiado em
  chunks de 256 KiB em `sys/idx/snapshot/p/%04x` (largura fixa 4 hex —
  regra 4: ART prefix keys). Mount detecta IDX1 vs IDX2 pelo magic e junta
  os chunks; chunk faltando/truncado → rebuild (nunca blob parcial);
  header hostil → `Idx2Error` (clippy rejeita `Result<_, ()>` público).
  Teto novo: 16 MiB (64 KiB partes).
- **(d) Auto-persist metrics-gated (ADR-0009 §5 completo)** — política ≠
  off persiste quando writes desde o último persist ≥ `MAX(8,
  open_rebuild_ms_last)`: open barato (< 8 ms) não paga persist por put;
  open caro persiste proporcional ao custo do próximo restart. Contador =
  `metrics.memory_writes` (cobre L4/L3/fact/replicação); baseline open_ms
  capturado no boot (`open_ms_at_start`). Falha de persist é LOG-ONLY — o
  snapshot é derivado e o rebuild de fallback é a garantia; nunca quebra o
  round trip da tool que só queria escrever.
- **Lição de sessão (queda de luz)**: revalidar `git status` + `cargo
  build` ANTES de prosseguir — o código parcial no disco pode compilar
  (foi o caso) e a âncora de str_replace falhada deixa struct quebrado;
  `grep -an` (arquivo pode ficar "binary" para o grep após sed com CRLF).
- **Gotchas pegos**: clippy `needless_borrow` (`db.meta(&k)` quando `k` já
  é `String` da iteração — usar `k`); `u32.div_ceil(usize)` não compila
  (tipos têm de casar); mover `existing: Option<String>` no match antes do
  segundo uso (`.clone()` antes do `if let`).

## Lote consumer-triage s413 (issues aceitas do relatório do consumidor, 2026-09-29)

Implementação do resumo acionável aprovado (docs/consumer-report-triage.md).
Matriz **408+2 / 424+2 / 345+2**; clippy `-D warnings` verdes; no_std target
ok; hot test **150/0** (contrato MCP 1.2.1 intocado — nenhuma superfície MCP
nova; as novas APIs são só de lib). **MDM1 → v8** (authority; NMD1/TKLV
intactos). Sem bump de `MCP_CONTRACT_VERSION` (wire AUD1 op=3 é aditivo e
os decoders do hot test não envelhecem no fluxo).

- **ISSUE 1** — `VectorClock`: `Default` manual = `new()` (o derive criava
  `nodes: [0u8; 8]` = nó 0 implícito) + `is_vacuous()`/`is_zero_at(node)`.
  Teste golden `default() == new()`.
- **ISSUE 2** — `Sgdb::put_operational(doc)`: escrita de SISTEMA próprio
  (indexa, NÃO ticka o relógio — sem inflação causal por overwrite de
  boot). Tabela de decisão de escrita em `docs/api.md`.
- **ISSUE 5** — `Sgdb::forget_purge(key, reason) -> ForgetOutcome`:
  tombstone → delete físico → elo `AUDIT_OP_FORGET` numa chamada (a ordem
  importa: delete antes do tombstone deixa o mesh ressuscitar).
- **ISSUE 6** — semântica do `digest` POR OP documentada no módulo
  `audit.rs`; `Sgdb::audit_entries(since, limit)` + `audit_for_key(sk)`
  (trilha sem full-scan do consumidor).
- **ISSUE 7** — `AUDIT_OP_RESOLVE` (op=3) + `Sgdb::audit_resolve`: a
  decisão HITL de conflito deixa rastro na chain do core.
- **ISSUE 8** — `SgdbError::code() -> ErrorCode`
  (`storage|corrupt|key_rejected|not_found`, `#[non_exhaustive]`): o
  consumidor IA branqueia por código, sem string-match. As strings
  `&'static str` seguem como Display (doutrina intacta).
- **ISSUE 9** — `MemoryLayer::from_label("L4" | "L4Semantic")` + roundtrip.
- **ISSUE 11** — `conflicts_open()`/`conflicts_count_open()`;
  `resolve_conflict` devolve `ResolveOutcome{already_resolved, imported,
  superseded}` (quebra o call-site do MCP — atualizado junto).
- **ISSUE 12** — `RememberOptions::index_key: bool` (opt-in): tokens da
  KEY no lexical — busca por NOME de key acha o que o payload não tem.
  28 call-sites de `RememberOptions` em lib/examples atualizados.
- **ISSUE 14** — `Sgdb::count_prefix(prefix)` (contagem O(1)-memória;
  `scan_prefix_page` já existia — o relatório errou esse detalhe).
- **ISSUE 16** — log do fast-mount corrigido: "BQ restaurado do snapshot"
  (a frase "BQ vazio até rebuild" era FALSA desde o IDX2).
- **ISSUE 10 (resolvida sem código)** — o crate JÁ tem framing canônico
  de N records: `MemoryDelta` (MDP1) e `MemorySnapshot` (MSNP),
  bounds-checked e fuzzados. O OS inventou `[len u32le][NMD1]` porque não
  os usou. Documentado em `docs/api.md` — NÃO criar FrameWriter novo.
- **ISSUE 21** — `MemoryMeta.authority: u8` (MDM1 **v8**; v1–v7 decodificam
  com 0 = learned, migração explícita). `merge_remote`: remoto
  causalmente dominante com authority MENOR que o local → novo veredito
  `MergeVerdict::RejectedByAuthority` (decisão HITL não é antecipada por
  peer learned). O promote/curadoria pode setar authority 255.
- **ISSUE 20** — trait `CognitiveOps` (forget/resolve/audit_decision) +
  `ResolveOutcome`: os verbos HITL numa superfície única e explicável;
  hosts tomam `impl CognitiveOps` genérico (mockável).
- **ISSUE 23** — `Sgdb::export_delta(node, since, max)`: pull DIRECIONADO
  do anti-entropy via range-scan no `clock_index` (`keys_since_clock`) —
  O(keys novas), NUNCA O(range de counters) (a 1ª versão varria counters
  vazios e travou o teste — lição: BTreeMap range, não loop por counter).
- **Lição de mutação aplicada**: o teste que pina "versão desconhecida →
  Err" do MDM1 quebrou com o bump v7→v8 (o correto — o teste SERVE para
  isso); atualizado para v9.

## Post-audit v1.1.24 (unificação de escopo + ledger de negativos)

Release **3/3** do plano de melhorias (itens 4 e 7) — os dois únicos itens que
MUDAM comportamento, por isso por último. Sem mudança de formato (NMD1/TKLV
intocados; MDM1 **sem** bump). Contrato MCP → **1.1.24**.

- **`ScopeDims` autoritativo, `scope` legado é espelho de `user` (ADR-0013).**
  O read-side já unificava (o decode promove o legado → `user` com dims vazias;
  `effective_scope_dims` idem nos filtros); o desacordo morava nos **bytes**
  persistidos: `set_scope` gravava só o campo legado, então
  `encode(decode(raw)) != raw` e quem lesse `scope_dims` como campo (peer, OS,
  outra implementação) via escopo global. Agora `set_scope` faz **write-through**
  nos dois campos; `validate` §6 sinaliza
  `legacy scope disagrees with scope_dims.user` (só alcançável por meta montada
  à mão / import divergente). **Caracterization test antes de tocar**: o teste
  pinou o estado v1.1.23, foi verde ANTES da mudança e foi atualizado junto.
- **Ledger de negativos (ADR-0014)**: side-table
  `sys/negative/<fnv1a64(scope‖0x1f‖query):016x>` (valor `NDG1`, **não** é wire
  type) para "o que já procurei e não estava lá". Identidade = tokens do BM25
  (caixa/pontuação não fragmentam; **acento e paráfrase fragmentam** — mesma
  limitação do BM25, documentada). Escopado (ausência de um tenant nunca é
  evidência de outro). `note_absence` **reforça** (probes++) em vez de duplicar;
  `recall_with_ledger` = probe lexical + ledger numa chamada, com
  **self-healing** (achou ⇒ remove a ausência). `prune_absences` é a retenção do
  host (`max_age_ticks == 0` DESLIGA, convenção do `DecayConfig`).
  MCP: `recall_ledger` / `recall_absences` / `note_absence` / `forget_absence`
  com **JSON próprio** — o shape de `format=json` dos hits fica intacto.
  Lição de teste: o BM25 casa por **sobreposição parcial**, então um probe só é
  "vazio" se NENHUM token existir (a primeira versão do teste usou
  `…neste-banco` e achou um doc por causa de `banco`).

## Release 1.8.0 - 30 itens aprovados (2026-12-05)

Contratos MCP ADITIVOS (sem quebra): `decide` aceita `question: "..."` (atalho
de evidence_sufficient; `ask` e um enum de INTENCAO), `recall` sempre devolve
`hits[]` no structuredContent, hints de zero-hit para entities/path,
`health(view=era)` com objeto nomeado, `mcp_server --version` (sai antes de
abrir o DB).

- **Falso positivo de era** em `put_inner`: `words*64 != dim` acusa todo
  embedding de dim < 64; a regra certa e por BUCKET (`ceil(dim/64)`).
- **docs-version-gate**: previous = maior versao do CHANGELOG < atual (a 2a
  heading quebrava com duas secoes da mesma versao).
- **CI invalido**: `: ` em scalar YAML = workflow rejeitado, runs com ZERO
  jobs. Gate novo `scripts/ci-yml-gate.sh` (e actions pinadas por SHA).
- **Gates novos**: `scripts/live-numbers-gate.py` (contagens vivas vs
  gate-matrix), `scripts/check-tokenizer-change.sh`, `scripts/audit-divergence.sh`,
  `scripts/rebuild-mcp.sh` (mata server, rebuilda, reinstala, `--version`).
- **Adversarial**: dir temp por PID + `.lock`/`.idx`; `ADV_TRUNCATE_STRIDE`
  (gate=4 amostrado; release-gate exaustivo).
- **Perf**: lexical `accumulate` com `&str` (sem clone por posting); fast-mount
  IDX2 medido 1.7-2.3x no open, mas NAO promovido a default: o mount nao
  valida atualidade (restart com writes pos-persist deixa docs fora do ART).
- **Regra permanente**: toda fachada publica com >=1 teste que passe POR ela
  (rote-errada-5a); guard do Box cobre TODO o trait (box-forwarding).

## Repository Map

A full codemap is available at `codemap.md` in the project root.

Before working on any task, read `codemap.md` to understand:
- Project architecture and entry points
- Directory responsibilities and design patterns
- Data flow and integration points between modules

For deep work on a specific folder, also read that folder's `codemap.md`
(`src/codemap.md`, `examples/codemap.md`).

## What it is

Memory database for AI agents (**memories, not data**): documents with a
cognitive layer L0–L7, semantic recall BQ + FP32 rescore (no FAISS/HNSW), O(k)
ART index, pluggable storage, optional CRDT sync, MCP server. Extracted from
neural-os-core as a community project: **zero deps, `no_std` + `std`, MIT OR
Apache-2.0**. OS interop via byte-identical NMD1 and TKLV formats.

## Development rules

1. **Zero dependencies in the lib** — only `alloc` (no_std) / `std`. Examples
   may use dev-deps (`serde_json`). Do not add deps to `[dependencies]`.
2. **`no_std` is a contract** — `cargo check --no-default-features --target
   x86_64-unknown-none` must ALWAYS pass. `deny(warnings)` in no_std elevates
   dead-code to error: use explicit `#[allow(dead_code)]` on port-parity.
3. **`f32::sqrt` does NOT exist in core** for that target — use `sqrt_f32`
   (Newton, em `src/math.rs` desde o v1.1.22; antes vivia em `sgdb.rs`) ou `libm`
   (não está neste crate).
4. **ART does not support prefix keys** — keys where one is a prefix of another
   break silently; use fixed-width suffixes. **Hardened (P1-7)**: `ArtIndex::
   has_prefix_conflict` + guards in `engine::put`/`engine::associate` reject a
   prefix-key with `SgdbError::Invalid` BEFORE writing (no more silent loss).
5. **Formats are contracts** — NMD1 (`memory_doc.rs`) and TKLV (`tickv.rs`) are
   byte-identical to the OS; do NOT change encode/decode/layout without
   updating the OS.
6. **Seams, not globals** — clock via `now: u64`, SIMD via `cpu_caps()`/
   `set_cpu_caps()`, log via `sgdb_log!`. No global engine statics.
7. **Verification** — **`bash scripts/release-gate.sh`** antes de fechar
   release (não antes de cada commit). Ele roda a matriz completa + clippy +
   rustdoc + goldens + wire_fuzz + target no_std + conectores + host crates +
   hot test, imprime o resumo de **todas** as quebras (não para na primeira) e
   sai != 0 se qualquer uma falhar. `SKIP_HOT=1` pula o hot test (o lento).
   Matriz atual: **524** default, **540** `--features p2p`, **439**
   `--no-default-features`, **21** integração, **4** goldens, hot test
   **236/0**. Clippy/rustdoc com `-D warnings`; `cargo fmt` **não** é gate (o
   repo não é rustfmt-clean).
   *Por que um script e não "lembre-se de rodar": na 1.4.5, três gates do CI
   estavam vermelhos e nenhum tinha rodado (job `--shuffle` quebrado,
   docs-gate reprovando o release fechado, 5 lints novos). Gate que ninguém
   executa não é gate.*

## Quick API

```rust
use neural_sgdb::{Sgdb, InMemory, FileStorage, Storage, SgdbError};
use neural_sgdb::{MemoryLayer, MemoryDoc, ArtIndex, BqFlatIndex};

// open (InMemory for tests; FileStorage to persist; TickvFile for OS format)
let mut db = Sgdb::open(FileStorage::open("mem.db")?)?;

// memories
db.remember_exchange("user", "response")?;             // L1 + L2
db.remember_text_with("note", "same words", RememberOptions {
    scope: None, entities: &[], content_type: None,
})?; // L3, no BQ era
db.remember_semantic("k", "text", &emb)?;              // L4 BQ (emb: &[f32])
db.remember_semantic_with("k2", "text", &emb, RememberOptions {
    scope: Some("user/ana"), entities: &["pref/theme"], content_type: Some("text"),
})?;
db.set_default_scope(Some("project/foo".into()));
let _ = db.ensure_doctrine(&emb)?;                 // seed doutrina (hosts/MCP)
let _ = db.recall_empty_hint("", "semantic");          // hint se recall global vazio
db.remember_fact("fact", now)?;                        // L3 timestamped
db.checkpoint()?; db.prune_working_ram()?;             // flush L0/L1 RAM
db.delete("md/L4/k1")?;                     // deleção FÍSICA (tombstone + índices)

// recall (requires caller-supplied embeddings)
let hits: Vec<Hit> = db.recall(&query_emb, 5)?;        // coarse BQ + FP32 rescore
let ctx = db.rag_context(&query_emb, 3)?;              // string ready for the prompt
let facts = db.scan_prefix("md/L3/")?;                 // ART prefix scan
```

## Testing the examples

```bash
cargo run --release --example bench        # benchmarks (ART/BQ/recall vs FP32)
cargo run --release --example mcp_server   # MCP server for AI agents
cargo run --release --example mcp_client   # HOT TEST: drives mcp_server like an IDE (258/0)
cargo run --release --example agent_protocol  # DECISION PROTOCOL (itens 2–6 + P1–P6): como o agente USA o DB
cargo run --release --example two_ai_protocol # PROTOCOLO MÁQUINA→MÁQUINA (v1.1.6 itens 1–5): IA-A grava datum declarado, IA-B lê tipado
cargo run --release --example memory_arena_eval # MEMORY-ARENA EVAL (P7): utilidade da memória em tarefas interdependentes
cargo run --release --example trajectory_learning # APRENDIZADO POR TRAJETÓRIA (ADR-0019): desfecho real re-pondera a memória usada
cargo run --release --example mesh_simulation --features p2p  # layered AI telepathy mesh
cargo run --release --example signed_peer --features p2p      # signed-transport seam flow
```

## Agent self-memory (hot test, v1.1)

The project agent is a test subject: `.opencode/opencode.json` registers the
MCP server as a local server (`NEURAL_SGDB_DB=.nsgdb/memory.db`, gitignored),
giving the agent `mcp__neural-sgdb__*` tools (4 listed: remember/recall/health/curate;
legacy names still work on tools/call). Audit
log in
`docs/hot_test.md`. Lessons learned (2026-08-13): `remember` returns the FULL
storage key (`md/L4/...`), always use it for follow-up (`explain`/`reinforce`
on the raw `mcp/...` key fails — was fixed); recall hits print `h.key | text`;
use the SAME words in queries as in the stored text (demo_embed is a trigram
hash, not a semantic model). Restart opencode after changing the config.

## Running tests

```bash
cargo test --lib                           # 524 tests
cargo test --features p2p --lib            # 540 (includes CRDT sync + mesh harness)
cargo test --no-default-features --lib     # 439 (no_std core, host test harness)
cargo check --no-default-features --target x86_64-unknown-none   # no_std gate
cargo clippy --all-targets --all-features -- -D warnings          # lint gate (P0-5)
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps                   # doc gate (P0-6/P0-10)
```

## Repo-specific gotchas

- **no_std test matrix**: `cargo test --no-default-features` (host) é o gate de
  TESTE no_std (compila os testes do lib sem `std`); `cargo test --lib` é o gate
  de referência com `std`. **Testes que usam o `std` como ORÁCULO precisam ser
  host-only** — `#[cfg(all(test, feature = "std"))]` no módulo (ex.: `math.rs`
  compara os polyfills contra `f32::ln`/`exp`), e `println!`/`vec!` exigem
  `use alloc::vec;` no teste. Sem isso o gate no_std quebra (aconteceu no
  v1.1.22 com os testes do math e do lexical). `cargo check
  --no-default-features --target x86_64-unknown-none` gate o lib. NÃO rode
  `--tests`/`--all-targets` no target bare-metal: dev-deps (`serde_json` →
  `memchr`) não compilam para ele — falha é do toolchain, não do crate.
  Exemplos que precisam de arquivo têm `required-features = ["file-storage"]`
  (bench, stress) — sem isso `cargo test --no-default-features` quebra.

- **MCP server** (`examples/mcp_server.rs`): stdout JSON-RPC ONLY (logs →
  stderr), one message per `\n` line, `2025-11-25` handshake, do not gate tools
  on `notifications/initialized` (Claude Code sends tools/list first), echo the
  id verbatim, `-32601` for unknown methods (modern-client fallback). **5 tools**
  listed (`remember`/`recall`/`health`/`curate`/`decide`); legacy names work on
  `tools/call` (`stable`/`deprecated` em `contract.json`, resource
  `nsgdb://contract`). Default recall: **lexical** without a vector;
  **hybrid** with a real host embedder; **semantic** with a caller `embedding`
  (v1.3.0). Unset `NEURAL_SGDB_EMBEDDER` = none; `=demo` is an explicit trigram
  hash — NOT cosine. `health(view=era)` = era_report;
  `health(view=tensions)` = conflicts/superseded/unseen scopes/`scope_issues`.
  Resources `nsgdb://doctrine` + `nsgdb://session` + `nsgdb://contract`. **Pin:** `examples/mcp_client.rs` `serverInfo.version`
  deve igualar `MCP_CONTRACT_VERSION` (`mcp_server.rs`) no mesmo bump.
  **Rebuild antes do hot test:** `cargo run --example mcp_client` reconstrói o
  CLIENT mas resolve o SERVER por caminho — rode
  `cargo build --release --example mcp_server` antes (binário stale de versão
  antiga → 6 falhas fantasma). Ao investigar hot test quebrado, leia o banner
  `mcp=… git=…` do server antes de suspeitar do código; a 1ª asserção
  (`serverInfo version`) falha alto quando o binário está velho.
  Windows launchers: PowerShell 5.1 — no `>&2`; use
  `[Console]::Error.WriteLine`. **instalação**: [`docs/MCP.md`](docs/MCP.md);
  reload: [`docs/MCP-RELOAD.md`](docs/MCP-RELOAD.md).
- **Wire-codec fuzz harness** (`src/wire_fuzz.rs`, P2-4): the single LCG
  never-panic/roundtrip/truncation gate over ALL **11** wire types (NMD1, MDR1,
  MDM1, CFL1, AUD1, IDX1, MDLT, MSNP, SignedEnvelope, CrdtState, TMB2). A enumeração do
  module-doc tem de bater com os decoders de fato chamados no teste: o `AUD1`
  (v1.1.10) entrou no harness e a lista continuou dizendo 8 — adicionar um tipo
  wire é adicioná-lo AQUI (mais o `prop_tests` do próprio módulo) e manter a
  matrix (**342+1 / 388+1 / 286+1**) verde. `SignedEnvelope::decode` returns
  `Option<(Self, usize)>` (no magic byte — corrupt via field lengths, not
  byte 0).
- **TickvFile** (`src/tickv.rs`): 512-aligned records, tombstone `vlen=0` or
  `TKL\0`. **`scan_volume` MUST skip in-place tombstones (`hdr[3]==0`) before
  CRC** — otherwise OS-written deletes resurrect (bughunt #1 CRÍTICO, fixed),
  **and skip the `sys/tickv_ckpt` record** (checkpoint = metadata, never a
  live key). `checkpoint()` writes the TKCK record as the LAST record;
  `open()` fast-mounts via `try_mount_from_ckpt` (FNV-1a index check, per-entry
  CRC + `TKL V` stale check, ckpt-must-be-last) with full `scan_volume`
  fallback; `compact()` rewrites live set + ckpt + atomic rename. Fast-mount
  only wins under churn (tombstones) — all-live is parity.
- **CRDT** (`src/crdt.rs`): rate-limit uses `Option<u64>` (the 0 sentinel fails
  on first sync at now=0); `UdpTransport` is an unauthenticated demo — use a
  signed transport in production (`SignedEnvelope` é o formato de envelope
  autenticável p/ transportes assinados; o core não implementa crypto).
  `set_cpu_caps` must rearm `SELECTED` (bughunt #9).
- **Storage CRC** (`src/storage.rs`): FileStorage CRC covers **key‖val**, not
  just the key — bit rot in values must be detected (bughunt #2). Append uses
  a **persistent lazy handle** (perf ~38x): `compact()` must drop it BEFORE the
  atomic rename and reopen lazy, or writes after rename hit the old inode/file
  object (data loss). Bounds-check oversized keys/vals at write time (recovery
  would truncate the file otherwise).
- **Recall** (`src/sgdb.rs`): sort by the raw u32 score (FP32 0..10000 vs ham
  0..64 share the OS ordering space); `sk.replacen("/L4/", "/L2/", 1)` for the
  companion-text lookup — a key containing `/L4/` must not be corrupted
  (bughunt #3/#6). Use `recall_oversampled(query, k, oversample)` when the
  coarse BQ filter collides (low dims): raise the candidate pool, don't lower
  `k`. `Hit.dist` fallback hamming is normalized to 0..1 (bughunt #11).
- **clamp** (`src/sgdb.rs`): truncate at a char boundary — `&s[..max]` panics
  mid multi-byte char (bughunt #7).
- **`Sgdb::delete`** (`src/sgdb.rs`/`engine.rs`): deleção FÍSICA (tombstone +
  side-tables `sys/state|validity` + ART/lexical/id→sk). O BQ é append-only
  flat — entradas órfãs ficam inertes: o recall pula candidatos cujo doc
  sumiu (`Ok(None) | Err(_) => continue`), então nunca ressuscita memória
  deletada; rebuild/compactação reclama o espaço.
- **ART** (`src/art.rs`): `delete` now reclaims nodes (no leaf tombstone) —
  `delete_rec` returns `Option<Box<Node>>` (None = empty subtree) and shrinks
  256→48→16→4 when `n` drops. Match on `*node` (Box doesn't auto-deref in
  patterns); rebuild the box instead of returning the moved `node`.
- **Hamming dispatch** (`src/hamming_dispatch.rs`): `ensure_selected` uses
  `load`+`store`, NOT `SELECTED.swap(true)` (locked RMW on every `hamming` was
  the hot-path bottleneck); benign double-select race, `set_cpu_caps` still
  rearms (bughunt #9).
- **Bench baseline** (`examples/bench.rs`): recall@k must compare against true
  FP32 cosine over the original f32 vectors, never hamming over the same
  quantized bits (tautological, bughunt #4), and must use **correlated cluster
  data** — pure noise measures a meaningless 0%. Sign-BQ separates the cluster,
  not the exact member (dense clusters → hamming ties → id tie-break wins).
- **Features** (Cargo.toml): `std`, `file-storage`, `simd-runtime`, `p2p`
  (opt-in). Default = `["std","file-storage","simd-runtime"]`. no_std gate:
  `cargo check --no-default-features --target x86_64-unknown-none`.
- **BQ recall-time extras (2026)**: `MihIndex` (multi-index hashing sobre os
  bitvecs existentes — candidatos sub-lineares, `candidates()`/`top_k` com
  probes); `quantize_f32_centered`/`top_k_f32_centered` (query re-centrada pela
  média — bitvecs armazenados intactos); **v1.1.17 ADC-lite**:
  `quantize_f32_minus_mean` / `bq_top_k_f32_dual` / `corpus_mean` (união
  legado ∪ `sign(q−mean)`); `recall()` usa auto-oversample por
  dimensionalidade (1 word→16, 2-4→8, senão 4); `recall_weighted` =
  `w_sem·dist + w_rec·recência(/ts/hex) + w_imp·importância(doc, penalty 1−imp)`
— v1.1.2 P2.
- **Model = era invariant (ADR-0007)**: o S1 checa DIMENSÃO, não identidade do
  modelo — trocar para outro modelo de MESMA dim degrada silenciosamente (sem
  cross-match). E o BQ trava `words_per_vec` no primeiro insert (bughunt #11):
  **escrever dim diferente num BQ vivo TRUNCA silenciosamente o vetor novo**.
  Troca de modelo = era: base nova por era, OU migração explícita (re-embed do
  texto preservado em `/L2/` + put cru no mesmo id — overwrite preserva
  memory_id — + `rebuild_indices()` para resetar a largura do BQ). Custos
  medidos em `examples/era_migration_bench.rs` (BENCHMARKS.md):
  rewrite ~72µs/doc, rebuild ~50ms/4k docs. `recall_lexical`/`recall_entities`
  são a rede embedding-free do passado; `recall_temporal` NÃO é (re-ranqueia o
  pool semântico). `compact()` reclama os blobs antigos (FileStorage append-only).
- **Write-side era guard (ADR-0007, v1.1.5)**: `remember_semantic` agora é
  LOUD no WRITE também — dim fora de `indexed_dims` num corpus vivo →
  `SgdbError::Invalid` (mensagem cita era + `era_report()`, nada é escrito);
  a primeira escrita de um DB vazio DEFINE a era (base nova por era continua
  livre). Migração deliberada = put cru (`MemoryDoc` + `quantize_f32`) +
  `rebuild_indices()` — o caminho guarded NÃO serve. `Sgdb::era_report()`
  (MCP `era_report`, read-only) reporta dims indexadas, contagem por dim,
  largura do BQ, cobertura `/L2/` e o CUSTO ESTIMADO (fórmula BENCHMARKS §Era
  aplicada ao total real: ~86µs/doc db-side; o custo do MODELO é externo — a
  LLM multiplica `docs_to_reembed`×`text_bytes` pelo próprio modelo). Veredito:
  `empty`/`ok`/`mixed_dims`. O core NÃO decide — reporta.
- **Lexical dual-path** (`src/lexical.rs`): índice invertido BM25-style sobre
  textos L2/L3 (alloc-only, no_std). `recall_lexical`/`recall_hybrid` no Sgdb.
  **`f32::ln` não existe no core bare-metal** → `ln_f32` (ponteiro: expoente
  IEEE + série no mantissa, precisão ~1e-5 — suficiente p/ ranking). Custo
  ~6µs/put (L2/L3 tokenizados no `index_doc`).
- **TickvFile** (`src/tickv.rs`): `put`/`delete` agora **invalidam o record
  antigo in-place** (`magic[3]='V'→0`, TKL\0) antes do append (parity OS) —
  `scan_volume` pula sem CRC. `compact()` reescreve live set + ckpt.
- **Validade temporal** (`sys/validity/`, engine/sgdb): `set_validity`/
  `invalidate`/`validity_at`/`recall_at` — **invalidar-não-deletar** (Zep/
  Graphiti); side-table 16B `from|until u64le`, NMD1 intacto.
- **Identidade/proveniência (v0.6)** (`sys/meta/`, engine/sgdb): `MemoryMeta`
  (memory_id 32-hex, source, confidence, importance, created_tick,
  parent_ids, clock_overflow) é side-table — o NMD1 **não mudou** (decisão de
  formato: sem version bump; `docs/api.md` §Format decision). Regra de
  identidade: **memory_id é estável por chave** — overwrite preserva
  memory_id/source/created; doc replicado com `meta` preserva a identidade
  do criador; re-criação pós-delete ganha id NOVO (watermark do contador
  próprio, reconstruído no rebuild de docs 72B + metas `sys/meta/`).
  Registros pré-v0.6 → `meta: None` até re-put/`set_importance`.
- **Clock dinâmico (v0.6)**: `VectorClock` = 8 nós fixos + `overflow`
  (bounded 248). O NMD1 serializa SÓ 72B — overflow persiste em
  `sys/meta/` e é re-fundido no `get` (`attach_meta`). `encode`/`decode` do
  clock **não mudaram** (golden test intacto); quem mudar semântica precisa
  cobrir fixos + overflow (eq/happens_before/merge usam `iter_nodes`).
- **`Hit.provenance` (v0.6)**: recall* expõe `Option<HitProvenance>`
  (memory_id/layer/state/source/confidence/importance/created/parents).
  `set_importance`/`set_confidence`: fora de 0..1 é clampado, não-finita é
  `SgdbError::Invalid` (variante nova — atualizar matches exaustivos).
- **CRDT delta** (`src/crdt.rs`): `record_change` acumula `pending` deltas;
  `sync` envia só o não-visto pelo peer via `send_delta` (trait default cai p/
  `send_crdt`); `pending_deltas()` mede. Wire = protocol-interno (OK mudar).
- **Replicação v0.6** (`memory_doc.rs`/`engine.rs`/`sgdb.rs`/`crdt.rs`):
  `MemoryRecord` (doc NMD1 + state + validade + meta, wire `MDR1`) é a
  UNIDADE de replicação — fecha a contradição #2 (side-tables viajam).
  `import_record` **não ticka o relógio local** (receptor nunca vira autor)
  e deriva identidade do AUTOR do relógio p/ docs pré-v0.6 (nunca
  `self.node_id`). `merge_remote` (p2p): mesmo clock+payload+bitvec com
  estado/validade iguais → Duplicate; conteúdo igual mas side-metadata novo →
  reimporta (Applied) para propagar supersede/validade; clocks concorrentes →
  **Conflict, nunca sobrescreve**. `MemoryDelta`/`MemorySnapshot` agora
  carregam `Vec<MemoryRecord>` (codecs `MDLT`/`MSNP` bounds-checked) —
  substituem os stubs `docs: Vec<Vec<u8>>` (quebra de API documentada).
- **MergePolicy (v0.6)** (`crdt.rs`): tabela camada→política explícita
  (L0/L1/L6 não aceitam remoto → `MergeVerdict::Rejected`).
- **Hardening de versões (v0.6)**: `apply_remote_version` ignora `v==0`
  (heartbeat de relay não cria conflito fantasma) e **não adota** versão de
  peer em `local_version` (senão um nó fresh re-broadcasta versão alheia como
  autoria). `missing_after(peer)` devolve a faixa causal faltante (watermark
  por nó — versões são contíguas por construção).
- **Mesh harness** (`crdt.rs` tests, feature p2p): `Mesh` com arestas
  direcionais (partição = sem aresta), `round()` = TX→RX→pull via
  `merge_remote`; use `split_at_mut` para pares (i,j) (borrow checker não vê
  `i != j`). Cenários: triângulo, partition/rejoin preservando concorrentes,
  duplicata/atraso idempotente, nó novo alcançando tudo.
- **Anti-entropy v0.7** (`crdt.rs`/`engine.rs`): o pull direcionado precisa
  do clock **pré-ronda** do destino — medir a faixa faltante com o
  `known_clock()` corrente (já atualizado pelos anúncios da própria ronda)
  "esconde" a lacuna e nada é puxado (bug real: `applied=0` no mesh).
  `pull_delta` puxa `known+1..=v` por nó (anúncio anuncia o MÁXIMO; peer
  tardio precisa da série inteira).
- **Convergência mesh (P2-1)**: o que CONVERGE é o conteúdo causal
  (byte-idêntico por storage key: NMD1 + clock + state + validade + meta) e
  nenhuma-versão-perdida (autor preserva o próprio valor). **`node_versions`
  do CRDT é conhecimento de GOSSIP** — parcial em topologias direcionais, NÃO
  converge necessariamente (testes de clique comparam, topologias aleatórias
  não). **`ConflictRecord` é evidência LOCAL do merge** (onde o merge
  concorrente aconteceu) — não é a unidade MDR1 de replicação, então também
  não converge entre nós. Testar convergência = comparar `export_record`
  encode por key (exceto chaves em conflito, que preservam versões
  distintas por design) + `db.conflicts()` não-vazio + conteúdo do autor.
- **Um write lógico = uma versão causal** (v0.7): `remember_semantic` grava
  L4+L2 com puts separados e cada put ticka o relógio do doc — sem
  `put_companion` (mesmo contador, sem tick), o contador por-put diverge da
  versão do CRDT e `keys_for_clock(node, v)` perde o companion. Mudar o
  número de docs por write lógico exige revisar esse acoplamento.
- **Estado CRDT durável (P0-11)**: `CrdtState::decode` usa `Result` — `?`
  sobre `Option` (`.get()`) não compila nessa assinatura (`ok_or` antes);
  truncamento em `bytes.len()` não é truncamento. `restore` recusa node_id
  alheio.
- **L6 relations (v0.8)** (`engine.rs`/`sgdb.rs`): persistidas em
  `sys/rel/<kind>/<a>#<b>` + índice ART forward (`rel/…`) e reverse
  (`rev/…`) — AMBOS derivados (rebuild reindexa de `sys/rel/`; delete chama
  `remove_relations_for`). `#` é separador reservado (associate rejeita).
  `related_to` devolve o OUTRO lado da aresta (a--causes-->b visto de b = a).
- **AUDIT set_state (1.1)** (`engine.rs`): `set_state` com estado ≠ Active
  recusa chave sem doc (`Invalid`) — antes criava side-table `sys/state/`
  órfã (validate flagga "side-table targets missing doc"; mesma família do
  bughunt do hot-test via MCP). `Active` é remove-only e inócuo: supersede
  marca new→Active antes do new existir. `associate` NÃO valida existência
  (design: relação é afirmada pela camada superior). `merge_memories`/
  `transfer_to` já validavam via `export_record`. Teste: `set_state_rejects_
  ghost_key_no_orphan_side_table`; exemplo `examples/audit.rs` (battery 1:
  attack).
- **AUDIT validate BQ (1.1)** (`sgdb.rs`): o check de contagem do BQ contava
  só `md/L4/`, mas o `put_inner` indexa L4 **E** L5 (bitvec ou payload ≥4B
  reinterpretado como f32) — um doc L5 legítimo com embedding quebrava o
  `validate()` com falso positivo. Regra replicada: decode e conta docs
  `md/L4/`+`md/L5/` com `bitvec.is_some() || payload.len() >= 4`. Teste:
  `validate_accepts_l5_procedural_embedding`. `invalidate(key, now)` NÃO
  muda o estado (é validade até `now`; `until <= from` APAGA a marcação —
  usar now > from). `recall_weighted` pondera a importância do DOC
  (`Hit.provenance.importance`, penalty `1−imp`); sem meta, cai para a
  default da camada (`layer_importance`: L4=0.0, L5=0.2) — v1.1.2 P2.
- **Recall active-only (v0.8)**: o filtro de estado roda DENTRO do
  `recall_impl`/`recall_lexical_impl` (antes do ranking); estado é POR DOC —
  marcar `md/L4/k` não marca o companion `md/L2/k` (testes devem marcar
  ambos se quiserem sumir dos dois índices). `recall_historical` opta-in.
- **Lifecycle (v0.8)** (`src/lifecycle.rs`): `tick(db, now)` é determinístico
  e idempotente por construção (fonte só promove se `Active`); promoção
  grava `parent_ids` (via `add_parents`, `ensure_meta` cria meta p/ registros
  pré-v0.6) + relação `derived_from`. L3→L4 cria L4 SEM bitvec (embedding é
  da camada superior — nunca gerar embedding no core). no_std: `vec!` e
  `to_string` precisam de `use alloc::vec;` / `alloc::string::ToString` nos
  testes.
- **`MemoryRecord::decode`**: cuidado com flags — cada flag (vflag/metaflag)
  avança `off` mesmo no ramo 0 (bug real: metaflag=0 não avançava e o NMD1
  começava no byte errado).
- **ART** (`src/art.rs`): `scan_prefix_stats` expõe nós visitados (pruning de
  range — só desce em filhos que casam o prefixo). `MCP` (example): resources
  `memory://{layer}/{key}`, `nextCursor` paginação opaca, annotations
  `readOnlyHint`/`destructiveHint`/`idempotentHint`.
- **MDM1 decode (v0.9 bug fix)**: o branch `ver >= 2` do `version_id` não
  avançava `off` (`off += vid_len` faltava) — inofensivo no v2 (último
  campo), mas o v3 `last_reinforced` expôs o bug. Correção: `off += vid_len`
  dentro do branch. Sempre testar decode com versões intermediárias (v1,
  v2) e com v3.
- **Conflict model (v0.9)** (`src/conflict.rs`): `ConflictRecord.records` são
  `Vec<Vec<u8>>` (MDR1 paralelos a `candidates`) — re-merge upserta (id
  determinístico FNV-1a sobre subject+candidates ordenados, nunca duplica).
  `resolve_conflict` importa o winner via evidência e sobrescreve
  `version_id` no slot (decisão explícita ≠ overwrite implícito, que
  preserva identidade local). `dismiss_conflict` remove só o marcador;
  história permanece via `sys/version/`.
- **Reinforce (v0.9)**: `importance += delta` clampada a [0,1],
  `last_reinforced = engine.own_counter()`. Não ticka relógio — metadado
  local. Decode MDM1 v1/v2 sem `last_reinforced` → 0 (migração explícita,
  nunca reinterpreta bytes antigos).
- **`merge_remote` Conflict branch (v0.9)**: paraleliza (vid, MDR1) dos
  candidatos, ordena por vid, deduplica; nós fonte únicos e ordenados;
  `CrdtMemorySync::apply_remote_version` NÃO atualiza `local_version` do
  nó relay (evita poluição de broadcast).
- **`MemoryRecord` encode/decode**: cada flag (vflag/metaflag) avança `off`
  MESMO no ramo 0 — o bug real do `MemoryRecord` (v0.8, `metaflag=0` não
  avançava) foi corrigido; aplicar a mesma discipline em codecs novos.
- **Format contracts**: NMD1/TKLV byte-identical to the OS — golden tests
  (`golden_nmd1_bytes`, `golden_record_bytes`, `fnv1a64_known_vector`) pin the
  layout; change them in the same commit as any format change.

## Sessao 1.5.7 -> 1.5.11 — licoes que custaram tempo (2026-11-12)

Registro do que se repetiu ou surpreendeu nesta linha de releases (benchmark
publico, `explain` por stream, escrita condicional, fusao por memoria, feed
incremental). Vale como checklist para a proxima.

- **Fundir por storage key != fundir por memoria.** Um doc L4/L5 tem DUAS keys:
  o primario (`md/L4/<id>`) e o companion textual (`md/L2/<id>`, o que o indice
  lexical indexa). `Hit.rel` ja aponta do companion para o primario, entao a
  identidade de fusao e `rel ?? key`. Antes disso o hibrido devolvia o mesmo dado
  duas vezes e nunca somava os dois votos (achado exposto pelo `explain` da
  1.5.8, corrigido na 1.5.10). Detalhe do efeito medido: `docs/negative-results.md`.
  **Seguimento 1.5.12:** a queda 0.932 -> 0.840 do hybrid com `demo` NAO era a
  fusao — era o embedder. Com `all-MiniLM-L6-v2` (384d, HTTP via
  `scripts/embed_server.py`) o hybrid sobe para hit@5 **0.974** contra 0.950 do
  lexical. Antes de condenar um mecanismo de fusao, rode-o com um sinal que
  preste; e continue sem ajustar peso/`k_rrf` para "consertar" o numero.
- **Um teste que codifica o comportamento ANTIGO vira falha na release certa.**
  `recall_impl_and_recall_impl_dims_same_state_first_order` exigia "ordem
  semantica preservada" no hibrido; com a fusao correta quem casa nos dois
  streams sobe, e o teste *tinha* de mudar. Atualizar expectativa e legitimo —
  mas **fortaleca** a assercao (sem duplicata, dois votos no mesmo hit) e diga
  isso no commit. Nunca afrouxe para passar.
- **Mutacao pode sobreviver porque o ramo e INALCANCAVEL.** O teste do dobro de
  voto no RRF falhava em provar mutacao no corpus (L4 e L2 sao keys distintas);
  a prova saiu de chamar a fusao DIRETO com a mesma lista nos dois streams. Se a
  mutacao sobrevive, a pergunta e "meu teste executa esse ramo?".
- **`clippy::large_enum_variant` em enum novo que carrega `RememberOutcome`.**
  O conserto e boxar a variante (`Box<RememberOutcome>`), nao `#[allow]`. Aconteceu
  duas vezes na 1.5.9 (lib e depois o exemplo) — o gate so acusa o proximo.
- **Benchmark sem o caminho que voce mudou nao mede nada.** `component`/`pipeline`
  do LongMemEval sao lexicais: nenhuma mudanca no RRF aparece ali. Antes de
  afirmar efeito, prove que o harness EXERCITA o codigo e meca antes/depois com
  so a variavel em questao mudando (mesmo dataset, sha256, k, modo).
- **Cursor de feed e um tick, nao um offset.** `changes_since` pagina cortando no
  INICIO de um tick (`next_cursor = tick`), nunca no meio — senao as mudancas
  restantes daquele tick se perdem para sempre. `keys_since_clock` existia mas
  descartava o tick; por isso `changes_since_clock`.
- **Ancora de substituicao: use a LINHA INTEIRA e `assert count==1`.** O arquivo e
  CRLF e `str_replace` falha por detalhe invisivel; `pub struct X {` casa dentro
  de `impl` e o `#[derive(...)]` logo acima pode grudar na struct nova (aconteceu
  ao inserir `RrfContribution`: o `Default` do `ScoreBreakdown` foi para a struct
  errada). Enum so existe em escopo de modulo: inserir "antes de version_of"
  coloca o `enum` DENTRO do `impl` e o compilador recusa.
- **Python nativo (Windows) nao ve `/tmp` do Git Bash.** Arquivos temporarios de
  analise vao para dentro do repo e sao apagados depois.
- **API anonima do GitHub: 60 req/h.** Ao estourar, badge (`ci.yml/badge.svg`) e
  pagina do commit NAO provam a run corrente (badge pode refletir a anterior, e a
  pagina carrega checks via JS). Espere o `reset` do `/rate_limit` e confirme
  `runs/<id>` + `jobs` pela API; `head_sha` curto devolve vazio (40 chars).
- **O job `test` do CI leva ~10 min** e o `run_terminal_command` corta em 295 s:
  faca laco de `sleep` curto e verifique o status, nunca um `sleep 600`.
- **`git checkout -- arquivo` + restore por copia** e uma forma segura de medir
  "HEAD vs worktree" (usada para provar que a falha de um teste era minha) —
  copie para fora do repo antes e restaure logo depois.

## v1.6.0 — friccoes do uso real + 5 issues (2026-11-24)

Lote decidido pelo uso do MCP (nao por leitura de codigo): cinco issues de plano e
doze friccoes relatadas. Entrou o que era defeito de contrato; o que mudaria
contrato de storage ficou registrado como pendencia.

- **Early-return engole validacao que vem depois.** `remember(author=system, layer=)`
  retornava antes do bloco que parseava `expect_version`/`create_only`: o CAS era
  anunciado, testado no caminho agent, e nao rodava no caminho operacional.
  Regra: parse/validacao ANTES de qualquer `return` de modo alternativo, e o teste
  tem de exercitar o caminho que retorna cedo (`cas_applies_to_operational_layer_path`).
- **Probe de dedupe e uma LEITURA: usa o filtro do write.** `if_exists` consultava a
  key no pool global; com a mesma key em dois escopos, `add` pulava escrita
  legitima. Mesma familia do `recall(path=)` global-only da 1.5.6 — resolver o
  escopo num lugar so e reaproveitar essa resolucao, nunca reimplementar.
- **0 hits sob filtro nao e "nao existe".** O silencio custou rodadas de depuracao
  ao consumidor; `recall(path=)`/`recall_entities` agora devolvem `hint` com o
  escopo aplicado (`zero_hit_scope_hint`).
- **`gc` nao encolhe arquivo.** Remover doc deixa espaco morto no append-log; sem
  `curate op=compact` o `.db` so cresce. `compact` = reescrever o live set; o
  default no-op do trait mantem backends sem append-log sem custo.
- **"Servido mas nao anunciado", de novo.** `op=compact` entrou no enum e no
  handler e NAO no `description` do schema — mesma classe da 1.1.23 (`view` do
  health) e da 1.4.4 (`index_key` fixo no handler). Enum, handler e `description`
  andam no mesmo commit; o modelo so ve o schema.
- **`MCP_CONTRACT_VERSION` == `CARGO_PKG_VERSION`.** O hot test compara os dois
  (`serverInfo.version`), entao bumpar so o `Cargo.toml` deixa o gate vermelho.
  Pins que andam no MESMO commit: `contract.json`,
  `connectors/mcp_client/client.py` (`EXPECTED_CONTRACT`), `docs/MCP.md` e a matriz
  `docs/generated/gate-matrix.json` (regenerada por `bash scripts/gate-all.sh`).
- **Matriz e medicao, nao prosa.** `docs/generated/gate-matrix.json` registra
  crate/contrato e as contagens; `gate-all.sh check` falha se a medicao divergir.

## Auditoria tríade — lições da auditoria completa (2026-11-28)

Auditoria full-repo (arquitetura/bug hunt/simplificação, modo somente-leitura
na fase 1, implementação em 3 ondas na fase 2 — os fixes foram PORTADOS sobre
a linha 1.7.x no merge com o remote, que implementou o mesmo plano
independentemente até a 1.7.2). Cada fix com teste que MORRE sem ele
(mutação rodada). O que a sessão ensinou de novo:

- **`impl Storage for Box<dyn Storage>` exige forwarding de TODO método novo
  do trait.** `compact` (1.6.0) e `put_many` (MG4) não foram encaminhados: a
  resolução de métodos do Rust acha `<Box<dyn Storage> as Storage>::metodo`
  (o DEFAULT do trait) ANTES do deref para `dyn Storage` — o override real do
  tipo concreto fica inalcançável. Resultado: `Sgdb::compact()` era no-op
  silencioso e o `curate op=compact` respondia `compacted: true` sem
  reescrever nada. REGRA: método novo no trait = linha de forwarding no Box
  no MESMO commit + teste que prova o EFEITO FÍSICO (arquivo encolhe), não o
  `Ok(())`.
- **A 5ª ocorrência da classe "teste na rota errada".** A compactação era
  testada chamando `FileStorage::compact` direto — a rota de produção
  (`Sgdb::compact` → Box → trait) estava quebrada e nenhum teste viu.
  Mesma família de v1.4.4 (hot), 1.5.6 (all_scopes) e 1.6.0 (early-return):
  todo método público da fachada precisa de ≥1 teste QUE PASSE PELA FACHADA.
- **Commit que muda o tokenizer muda TODO consumidor de `tokenize` — e o
  grep dos callers é parte do ritual.** `e4e097f` (stop-words) mexeu só no
  `lexical.rs`; quebrou o pino de `normalize_query` (`negative.rs`) e o
  `consolidate_recurrences` do hot test ("resposta variavel 0/1/2" colapsou
  para o MESMO texto normalizado porque o dígito era token de 1 char) —
  a árvore ficou VERMELHA no main (464/1) com a matriz de gate comitada
  alegando 465/0. REGRA: mudança de normalização = grep `tokenize|normalize`
  + suíte lib + hot test + regen da matriz ANTES do commit; matriz stale
  é gate mentindo.
- **Abrir o backend UMA vez e reusar.** O MCP com `INDEX_SNAPSHOT=auto|always`
  reabria o MESMO caminho como `FileStorage` num db `.tk`: o recovery do
  append-log lia o header `TKLV` como klen absurdo e TRUNCAVA o volume para
  zero (perda total no boot). O backend Box escolhido por extensão implementa
  `Storage` (forward impl) e serve aos dois policies.
- **Cast float→int satura: NaN vira 0 = "melhor hit".** Score NaN no rescore
  (`as u32`) ordena em primeiro. Guardas de finitude têm de morrer no CHOQUE
  ÚNICO de escrita (`put_inner`) — `remember_semantic`/`check_embedding`
  sozinhos deixavam `put`/`put_operational`/`import_record`/`merge_remote`
  desviarem (peer hostil injeta memória que lidera TODO recall). E o decode
  MDM1 saneia `confidence`/`importance` — `(NaN + d).clamp(0,1)` preserva
  NaN e o regrava (o NaN se perpetua pelo reinforce).
- **Companion é o mesmo datum: delete do primário L4/L5 cascata para `/L2/`.**
  O TEXTO de memória "purgada" sobrevivia por recall lexical/`text_of`/
  resources/`changes_since`, contradizendo o contrato do `forget_purge`
  ("a evidência que sobrevive é o elo de auditoria"). Corpo extraído para
  `purge_slot` — regra única para os dois slots.
- **Ledger é APPEND-ONLY: marcador no TIP (`last+1`), nunca em `seq+1`.**
  Rollback para checkpoint antigo sobrescrevia elos posteriores (forget/
  resolve/checkpoints), destruindo evidência e quebrando a chain.
- **Write path com índice reverso, como o delete.** `reindex_entities` varria
  o `entity_index` INTEIRO por put/write_meta (O(E)) e o `LexicalIndex::
  remove` varria TODAS as postings a cada overwrite de L2/L3 — o overwrite
  quente (`remember_exchange` a cada turno) pagava varredura total. O padrão
  que a 1.2.1 trouxe para o delete (reverso + remoção exata) fechou os dois.
  Detalhe que a suíte pegou: a meta ANTIGA tem de ser lida ANTES do put da
  nova (depois dele a lista de entidades a remover sumiu do disco).
- **L4/L5 sem bitvec = "semanticização pendente", nunca vetor (v1.7.4).** O
  `index_doc` reinterpretava os bytes do payload como f32 quando não havia
  bitvec — e o lifecycle L3→L4 cria o L4 com o TEXTO do fato: "embedding
  fantasma" (lixo no pool do BQ, média ADC-lite enviesada,
  `payload_type=Embedding(len/4)` que não existia). REGRA: só o bitvec
  DECLARADO é vetor (`index_doc`, `recompute_corpus_sums`, `validate`,
  `era_report`, `embedding_dim_of` — os CINCO mudam JUNTOS, senão o `validate`
  diverge por construção); o pendente volta ao pool pelo `backfill_helper`.
- **"Cosseno forjado pelo clamp" (1.7.6, campanha adversarial).** Magnitudes
  extremas (`f32::MAX` legítimo — passa no `check_embedding`) fazem
  `nq*nd` saturar f32 → `sqrt_f32(inf)` devolve 0.0 (o guard) →
  `denom = 1e-8` → `cos = dot/1e-8 = ±inf` → clamp ±1: o cosseno REAL
  (ex.: ~0.6) era forjado para ±1 e o ranking corrompia. Os DOIS testes de
  extremos passavam POR TIE-BREAK (empate forjado resolvido por
  `created_tick`) — pin "passando" não é prova quando o empate decide.
  REGRA: o cosseno é INVARIANTE à escala — normalizar pelo max-abs antes do
  dot (termos ≤1, somas ≤ n, f32-safe) corrige sem polyfill novo; e o pin
  correto é contra ORÁCULO (cosseno real em f64 no teste), não contra
  "passa hoje".
- **`index_key=true` apagava o PAYLOAD do índice lexical (1.4.4→1.7.4).** O
  `finish_remember` fazia `lexical.add(&sk, &sk)` — e o `add` é UPSERT
  (`remove` antes): apagava os tokens do payload que o `index_doc` havia
  indexado segundos antes; o doc ficava pesquisável SÓ pelo nome. O teste do
  ISSUE 12 verificava só a key, nunca o payload (pin incompleto — a classe
  "teste na rota errada" em forma de asserção faltante). Achado rodando o
  teste a quente PELO PRÓPRIO MCP do ambiente, não pela suíte. REGRA: `add`
  é upsert de doc-inteiro; tokens EXTRAS (key, âncoras) entram por
  `add_key_terms` (postings extras, `or_insert` preserva tf do payload), e o
  teste do opt-in prova os DOIS caminhos (nome E conteúdo).
- **Windows/PowerShell na auditoria:** `>` de stdout converte para UTF-16
  (use `cmd /c` para capturar bytes crus); `Get-Content`/console CP1252
  mascaram UTF-8 e quebram âncoras de comparação byte a byte (compare via
  bytes .NET, não via strings de console). `examples/mcp_client.rs` está
  double-encoded no disco — âncoras de edição devem usar os bytes como
  estão (e um cleanup de encoding é pendência estética). **`cmd /c "... &
  echo %errorlevel%"` é GREEN FALSO**: o `%errorlevel%` expande em PARSE
  time (valor antigo), não depois do comando — a rodada da auditoria
  tríade viu `DEFAULT=0` num cargo test que tinha 1 falha. Delayed
  expansion: `cmd /v:on /c "... & echo !errorlevel!"` (ou
  `$LASTEXITCODE` direto no PowerShell, sem redirecionar stderr para o
  pipeline — o `2>&1` em NativeCommandError devolve -1 cosmético). **O
  `bash` do PATH aqui é o stub `C:\WINDOWS\system32\bash.exe` (WSL) SEM
  coreutils** — `scripts/*.sh` morrem com "dirname/sed/grep: command not
  found". Use o bash do Git: `C:\Users\msrov\.local\share\git\bin\bash.exe
  -lc 'cd <repo> && bash scripts/gate-all.sh'`. E a mesma rodada provou o
  inverso: `git diff --check` pega inserções CRLF
  num arquivo que o índice trata como LF (`mcp_server.rs`) — normalizar
  byte-a-byte antes do commit.

## Fix 1.6.1 — drift de numeros vivos no cabecalho (2026-11-27)

O cabecalho deste arquivo ainda anunciava `Shipped crate is 1.5.11` (contrato
1.5.11, hot test 229/0) e, na mesma regiao, `Hot test 223/0` + `Lib tests 457 /
473 / 387` — tres numeros diferentes para o mesmo gate — enquanto `Cargo.toml`,
`MCP_CONTRACT_VERSION`, `contract.json` e a matriz ja estavam em **1.6.1**
(lib 467 / p2p 483 / no_std 396, hot test 230/0). A regra 7 (`Matriz e medicao,
nao prosa`) e o `## Running tests` tambem carregavam a matriz antiga
(448 / 464 / 378).

- **Por que passou:** `scripts/docs-version-gate.sh` NAO cobre `AGENTS.md`
  (lista README, `docs/api.md`, `implementation-status.md`,
  `architecture/README.md`, `codemap.md`, `src/codemap.md`,
  `examples/codemap.md`) e procura a versao ANTERIOR, nao contagens. Prosa com
  numero nao e checada por gate nenhum; `gate-matrix.json` e medicao, o texto
  ao redor nao.
- **Regra ao fechar release:** alem do `grep` da versao anterior, `grep` pelos
  NUMEROS antigos (lib/p2p/no_std, hot test, contagem de tools/aliases) e
  comparar com `docs/generated/gate-matrix.json` + `Cargo.toml`. Numero vivo
  que diverge da matriz e drift, mesmo quando a versao esta certa.
- **Cuidado com o histórico:** as mesmas cifras aparecem em secoes de release
  passadas (snapshot "Estado verificado nesta sessao", matrizes por release) e
  DEVEM ficar. Julgar por contexto (cabecalho, regra de verification, bloco de
  comandos = vivo; "## Release ..." / "## Sessao ..." = historico), nunca
  substituir em massa.

Nao muda codigo nem formato: so prosa. `docs-version-gate.sh` verde e
`git diff --check` limpo depois da correcao.
## Release 1.7.0 — resolucao real + foco/atencao EXPERIMENTAL + performance (2026-11-27)

- Cadeia de resolucao: `sys/resolution/<memory_id>/<tick:016x>`, produtor no
  `put_inner` para **L4/L5** (L0-L3 fora por medicao >5%; ver
  `docs/BENCHMARKS.md`), `changes_since_with(since, limit, include_resolution)`,
  `ChangePage.resolutions[]` (default vazio; `ChangeEntry` intacto).
- Atencao **EXPERIMENTAL** (`src/attention.rs`, `ATN1`): `set/ack/attention_of/
  list_attention`, `delete`/`forget_purge` limpam a side-table, `validate`
  varre orfas, `explain` ecoa, `session.next_actions` sugere `op=attention`.
  **`recall` NAO ordena por atencao** (teste pina). Contrato/rubrica:
  `docs/attention-experimental.md`; instrumento: `examples/attention_eval.rs`.
- Performance: `scan_prefix_visit` (P1), rebuild com um `entries()` (P2),
  lexical com reverso (P3), BQ `top_k_pair` (P4). Bench:
  `cargo run --release --example bench_hotpaths` (`BENCH_N=...`).
- Gate da release: rodar `bash scripts/gen-mcp-surface.sh gen` e
  `bash scripts/gate-all.sh gen|check`; a matriz em `docs/generated/` e' a
  fonte dos numeros citados em prosa.

## Release 1.6.2 — `compact` honesto no TickvFile + drift de docs (2026-11-27)

Release de correcao que fecha a linha 1.6.x como estavel. Dois achados de
codigo e um de prosa:

- **`compact` no `TickvFile` era no-op pelo trait.** O `TickvFile::compact`
  inerente existia (live set + TKCK + rename atomico), mas o
  `impl Storage for TickvFile` nao declarava `compact` — o mesmo modo de falha
  do 1.6.1, agora do lado do BACKEND e nao do `Box`. `Sgdb::compact()` /
  `curate op=compact` caia no default no-op e o volume TKLV so crescia.
  Regra: **implementar o metodo inerente nao basta; o `impl Storage` precisa
  declara-lo**, e o teste tem de passar pelo dispatch do trait
  (`tickvfile_compact_through_box_shrinks_volume`).
- **Sucesso so onde ha rewrite.** Novo `Storage::supports_compact()` (default
  `false`; `true` em `FileStorage`/`TickvFile`, com forward no
  `Box<dyn Storage>`). `curate op=compact` passou a devolver
  `structuredContent {compacted, supported, backend}`; backend RAM/append-only
  puro responde `{compacted:false, supported:false}` — ausencia declarada, nao
  erro. O default do trait e o que impede a prosa de mentir.
- **Drift de versao nos docs vivos:** `ROADMAP.md` (cabecalho e bloco v1.6.0
  `PLANNED`), `docs/PLAN.md` (release line e fase 6 `nsgdb-hook`, prometida
  para 1.6.0 e nunca entregue), `docs/implementation-status.md` (snapshot
  1.5.11, matriz 448/464/378/223 e `no_std 364+2`), `docs/architecture/README.md`
  (v1.5.0) e `docs/api.md` (v1.5.0).

Reconciliacao do bloco v1.6.0 do ROADMAP com o codigo: `ResolutionRecord`
(TMB2), `Sgdb::resolution_chain` e a validacao de dims em `MemoryDoc::try_encode`
estao ENTREGUES; seguem abertos a auto-resolution (`Engine::create_resolution_record_if_concurrent`
existe mas e `#[allow(dead_code)]`, sem call site), `include_resolution` em
`changes_since` (nao existe) e o adaptive default com `embedding=` (continua
opt-in).

Estado verificado: crate/contrato **1.6.2**; lib **468/0**, p2p **484/0**,
no_std **396/0**, multi_agent **21/0**, hot test **230/0**; bare-metal, clippy,
`gen-mcp-surface.sh check` e `docs-version-gate.sh` limpos; conectores 5/5.

**Lição 1.7.9 — adversarial + memória:** `tests/adversarial.rs` `tmp_path` usa temp dir por PID + remove `.lock`/`.idx`; `filestorage_truncated_at_every_offset_stays_consistent` falhava com `Storage("open recover")` quando `cargo test --all-features` corria concorrente com `gate-all`. Não rodar `cargo` concorrente. `memory.db` = **um writer por DB**; `memory.db.lock` side-file + lock OS; PID só diagnóstico; `mcp_server` duplicado → `AlreadyLocked`; reiniciar `mcp_server`/`opencode service restart`; não apagar `memory.db`. `docs-version-gate previous` = maior versao < atual (e `v?X.Y.Z`, nao `\b`); bump `MCP_CONTRACT_VERSION`==`CARGO_PKG_VERSION` + pins no mesmo commit. PowerShell `2>&1` NativeCommandError cosmético; `$LASTEXITCODE`. `neural-sgdb` indisponível → memorizar em `AGENTS.md`.

**Licao de EOL (corrige a nota anterior):** `AGENTS.md` e CRLF como o resto do
repo (1628/1628 linhas), NAO LF; e o repo NAO e uniformemente CRLF — `src/tickv.rs`
esta em LF enquanto `src/storage.rs` esta em CRLF. Script de edicao deve
detectar por arquivo/ancora (tentar CRLF e LF, exigir `count == 1`) em vez de
assumir; e nunca cortar a ancora no meio de uma linha (uma ancora que parava em
`// Pareado com a realidade do modo` falhou porque a linha continua com
`: buffered = ...`).
