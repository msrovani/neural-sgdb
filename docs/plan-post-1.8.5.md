# Plano pós-1.8.5 — revisão crítica das 9 ideias (2026-12-21)

Status: **em execução (2026-12-21).** Base: `b919680`
(`main` = `origin/main`, tag `v1.8.5` em `61a86ac`; `NEURAL_SGDB_TIE_MARGIN`
já está em `[Unreleased]`). Veja a seção "Execução" no fim.

Este documento corrige premissas das 9 ideias propostas para depois da 1.8.5,
lista os brancos e os dados que faltam, e fixa a ordem sugerida:
**6+7 (medição barata) → 2 → 8 → 3 → 9a/9b → 5 → 4 → 1**.

## Premissas corrigidas (valem para várias ideias)

- **Escopo real é `ScopeDims { user, agent, app, run }`** (`src/memory_doc.rs`),
  não `projeto`/`tarefa`. O `scope` legado é espelho de `user`
  (write-through, ADR-0013). Valores como `project/neural-sgdb` são strings
  livres no `user`. Não existe dimensão de projeto nem de tarefa no modelo.
- **Atenção já existe** (v1.7.0, EXPERIMENTAL): side-table
  `sys/attention/<storage_key>`, wire `ATN1`, classes
  `watch|verify|urgent|critical`, ops `set_attention`/`ack_attention`/
  `attention`, `health(view=attention)`. Fica local ao nó (fora de
  `export_delta`). O `recall` **não** ordena nem filtra por atenção — há teste
  pinando ordem byte-idêntica antes/depois de marcar.
- **`urgent` já é classe de atenção**; `set_ttl` já existe; `expire_ttl` faz
  **delete físico** (`src/sgdb.rs`); `supersede` só marca estado e liga
  `parent_ids` (não apaga). Não existe "des-supersede" nem reativação
  explícita.
- **Broker 1.8.5**: token único para todos os peers (sem identidade nem
  capacidade), sem teto de peers, uma thread por peer, token derivado de
  tempo+pid+endereço; o proxy faz retry só no boot (20×100 ms) e sai se o dono
  cair depois. O handshake `AUTH <token>`/`OK` não compara
  `mcp_contract`/`version`.
- **P2P/telepatia já existe**: `CrdtMemorySync` (pull CRDT sobre UDP) e
  exemplos `p2p_telepathy` / `telepathy_two_db`; cripto só como seam. Feed
  incremental `changes_since` já existe.
- **Dois DBs em uso na máquina** (o do repo e o global da IDE): "mesmo
  escopo" hoje não compartilha entre eles.
- **Os 40% de `recall_oversampled`**: hipótese (não medida) é que o problema
  não é o pool. `rank_hits_by_score_state` agrupa o score u32 em faixas de
  `margin+1` (default 50 ≈ 0,005 de cosseno) e dentro da faixa ordena por
  `created_tick` desc; no bench de clusters os cossenos quase empatam. O teste
  barato é `set_tie_margin(Some(0))` e comparar com o pool manual.
- **`NEURAL_SGDB_TIE_MARGIN` no modo broker** só vale para o dono; peers
  ignoram o env.
- **MCP não recebe o caminho do workspace**: `mcp_server` só lê
  `NEURAL_SGDB_DEFAULT_SCOPE`; não há tratamento de `roots`/cwd no
  `initialize`.

## Revisão por ideia

| # | Ideia | Premissa/realidade | Brancos e dados faltantes | Recomendação e custo |
|---|---|---|---|---|
| 6 | Fechar a pergunta dos 40% do pool | Hipótese de ranking (tie margin), não de pool; `bq_top_k_f32_dual` une os 2 paths e trunca em `2k`; `recall_impl_probe` faz `.take(cand)` | Medir `recall_oversampled` com margem 0 vs default e contra o pool manual; se não subir, isolar truncamento/`top_k_pair` | **Primeiro.** Teste no `bench_ann_rerank`, sem mudar contrato. Custo: baixo |
| 7 | Medir `NEURAL_SGDB_TIE_MARGIN` no LongMemEval-S | Env var só existe no `mcp_server`; o harness `longmemeval` não lê o env; dataset `evals/datasets/longmemeval_s` presente | Margens 0/50/200 em lexical e semantic/hybrid (demo e/ou MiniLM); hit@5/recall@5 | Expor a margem no exemplo do harness e rodar. Custo: baixo (minutos) |
| 2 | `health(view=broker)` / `--status` / doctor | `.broker` já tem pid, port, token, contrato, versão; `--version` sai sem abrir DB; não há diagnóstico externo | Novo `view` muda enum/contrato (bump de pins); subcomando CLI lê `.broker` sem DB e testa TCP/handshake — não muda contrato MCP. Não vazar token em `health` | Preferir subcomando CLI (`--status`/`--doctor`) + campos aditivos em `health` só se preciso. Custo: baixo/médio |
| 8 | Endurecer broker + matriz por usuário/projeto/tarefa | Token único, sem identidade/capacidade, sem teto de peers, thread por peer, token de tempo+pid+endereço; "projeto/tarefa" não existe no modelo de dados (só strings em `ScopeDims`); loopback, arquivo `.broker` legível pelo mesmo usuário | Caso real de ameaça (outro processo local? multi-usuário?); teto de peers; timeout de idle; checar `mcp_contract`/`version` no handshake (cuidado com update da IDE no meio da sessão); autorização por scope exige identidade de peer e muda protocolo | Fazer primeiro os baratos: teto de peers, timeouts, validação de versão com erro claro. Matriz de capacidades só com caso real. Custo: baixo (baratos) / alto (matriz) |
| 3 | Escopo automático por projeto | Não existe dim projeto; `scope` legado = `user`; MCP não recebe workspace/roots; launcher usa `NEURAL_SGDB_DEFAULT_SCOPE` | Normalização de path (Windows, case, separadores), colisão de nomes, privacidade (path absoluto no DB), dois DBs na máquina; a IDE informa o workspace ao MCP? | Enquanto não houver caminho confiável do cliente, documentar preset de env por workspace. Derivação automática só com `roots` real. Custo: médio |
| 9a | Atenção: graduar/remover e dar precedência no recall | Atenção já existe e é experimental; precedência no recall quebra contrato pinado; graduação exige `ack_rate >= 80%` em uso real (sem dado coletado); não replica | Uso real de `set_attention`/`ack_attention`; se o host quer ordenar por atenção, um modo opt-in (ex.: `attention_first`) evita quebrar o default | Coletar uso real antes de graduar; se promover, manter recall default intacto e oferecer modo opt-in. Custo: baixo (medir) / médio (modo novo) |
| 9b | Supersede herda urgência/TTL sem apagar a original | `supersede` só marca `Superseded` e `parent_ids`; `expire_ttl` apaga fisicamente; não há des-supersede; TTL herdado apagaria a memória de verdade | Comportamento desejado: overlay de prazo (atenção expira por derivados) vs TTL real; reativação explícita? | Não acoplar ao `supersede` por default; se fizer, overlay/herança na side-table com expiração derivada, sem `expire_ttl`. Custo: médio |
| 5 | Manutenção automática opt-in no DB compartilhado | Só o dono escreve; manutenção global afeta todos os peers; `expire_ttl` apaga, `compact` reescreve, `decay`/`expire_old` mudam estado visível; `host_scheduler` já existe | Consentimento/ownership, lista de ops permitidas, recusa de manutenção disparada por peer, crescimento real do DB | Só no dono, via env/flag, ops não destrutivas primeiro; `compact` não automático. Custo: médio |
| 4 | Presença/telepatia entre agentes | No mesmo DB o broker já compartilha escrita; entre nós já há CRDT pull e `changes_since`; não há presença/heartbeat nem notificação; atenção não replica | Nº de agentes simultâneos, necessidade de push vs polling, escopos iguais entre máquinas | No mesmo DB: documentar (e expor peers no doctor). Entre lugares: feed `changes_since` para "trabalho pronto"; presença/CRDT só com demanda. Custo: médio/alto |
| 1 | Failover do dono do broker | Lock do storage é um writer; proxy desiste se o dono cai depois do boot; peers não migram | Frequência real de queda do dono; custo de perder requisição em voo; pelo menos retry contínuo de reconexão no proxy já reduz a dor | Último. Começar por proxy com retry de reconexão e erro estruturado; failover real exige handoff de lock/eleição. Custo: baixo (retry) / alto (failover) |

## Ordem de ataque

1. **6 + 7 — medição barata** (tie margin no bench e no LongMemEval-S).
2. **2 — diagnóstico** (`--status`/`--doctor` + `health`).
3. **8 — endurecer broker** (teto de peers, timeouts, versão no handshake;
   matriz de capacidades depois, se houver caso real).
4. **3 — escopo automático** (só com caminho confiável do workspace).
5. **9a/9b — atenção** (medir uso real; modo opt-in; herança por overlay).
6. **5 — manutenção automática** (opt-in no dono).
7. **4 — presença/telepatia** (feed pronto entre locais; presença depois).
8. **1 — failover do dono** (retry primeiro; eleição por último).

## Perguntas que precisam do dono (quando o item começar)

- Item 6/7: se a margem 0 mudar o ranking default, preferir (a) manter 50 e
  documentar que o bench manual não é comparável, ou (b) mudar o default para
  um valor medido no LongMemEval-S? Custo: (a) zero; (b) mudança de ranking +
  re-medição.
- Item 2: `--status`/`--doctor` como subcomando CLI (sem bump de contrato) ou
  `health(view=broker)` (bump dos pins)? Recomendado: subcomando CLI.
- Item 8: o risco é outro processo do mesmo usuário (loopback) ou multi-usuário
  na mesma máquina? Isso decide se "identidade/capacidade por peer" vale o
  custo.
- Item 3: a IDE passa o workspace de alguma forma confiável? Se não, preset de
  env por workspace.
- Item 9: herdar TTL no supersede deve expirar de verdade (delete) ou só virar
  `overdue` numa side-table (overlay, sem apagar)? Recomendado: overlay.
- Item 5: manutenção automática só no dono via env? Quais ops entram no
  primeiro corte (sugerido: `expire_ttl`? não — `decay`/`expire_old`/`gc`, sem
  `compact`).

## Execução (2026-12-21)

- **6 — RESOLVIDO**: os 40% eram o ranking state-first (margem default 50),
  não o pool. A fixture do bench estava sem `bitvec` desde a v1.7.4 (media 0%
  em silêncio); corrigida. Pool cobre 100% do top-10 em ov=64; margem 0
  iguala o pool manual (99%). Ver `BENCHMARKS.md` §Diagnóstico dos 40% e
  `docs/negative-results.md`.
- **7 — MEDIDO**: `NEURAL_SGDB_TIE_MARGIN` no LongMemEval-S (demo 500 +
  MiniLM 60 estratificado). Default 50 mantido: 0 e 50 empatam no embedder
  real (0.950), 0 fica 0,6 pp abaixo no demo e 200 piora. Harness lê o env;
  ver `BENCHMARKS.md`.
- **2 — FEITO**: `mcp_server --doctor`/`--status` sem abrir o DB e sem mudar o
  contrato MCP (token nunca impresso; exit 0/1).
- **8 — FEITO (baratos, escolha do dono)**: teto de 32 peers, `.broker` 0600
  no Unix, proxy recusa contrato divergente com erro acionável e aponta
  `--doctor` no erro final. Identidade/capacidade por peer: adiado.
- **9b — DECISÃO DO DONO**: herança no supersede será overlay com prazo
  (side-table), sem apagar e sem TTL físico.
- **3 — FEITO (opt-in, escolha do dono)**: `NEURAL_SGDB_SCOPE_FROM_CWD=1`
  deriva `project/<slug>` do nome da pasta do cwd quando
  `NEURAL_SGDB_DEFAULT_SCOPE` não está setado; tool com `scope` explícito
  vence; no broker o dono decide. Sem `roots` do cliente nao ha derivacao
  automatica por workspace.
- **9b — FEITO**: herança no `supersede` e' overlay na side-table de atencao
  (classe/prazo/motivo migram para `new`, registro de `old` fecha, sem
  `set_ttl` e sem apagar; `new` com foco aberto prevalece; `old` ackada nao
  herda).
- **5 — FEITO (opt-in, escolha do dono)**: `NEURAL_SGDB_MAINTENANCE_MS`
  (minimo 1000 ms) roda `expire_old` no loop do dono (nunca por peer);
  `host_scheduler` continua disponivel no host. `decay` ficou FORA: sonda
  mostrou `created_tick` logico (1,2,...) e `decay_importance(now=wall-ms)`
  marca tudo `Decayed` de uma vez (mesma pegadinha do exemplo
  `host_scheduler`, que passa wall-ms); `gc`/`compact`/`expire_ttl` apagam e
  seguem explicitos. Corrigir a unidade do decay (relogio wall por meta) e'
  divida aberta para decisao futura.
- **4 — PARCIAL (low-cost, recomendacao do plano)**: no mesmo DB o broker
  compartilha escrita; `--doctor` agora mostra `peers` ativos do broker (campo
  no `.broker`, escrita atomica) e o plano documenta `changes_since` como feed
  de "trabalho pronto" entre locais. Presenca/heartbeat/push entre nos e CRDT
  de atencao ficam adiados (custo medio/alto, sem demanda medida).
- **1 — PARCIAL (low-cost, recomendacao do plano)**: proxy com reconexao
  apos queda do dono (~30 s, 60×500 ms) e erro acionavel apontando
  `--doctor`; boot continua 20×100 ms. Failover real (handoff do lock/
  eleicao de novo dono) segue adiado (custo alto, exige lock/eleicao).

Fechamento da 1.8.6 (2026-12-29): o fix do embedder HTTP real (PR #2) foi
mergeado na main (`HttpEmbedder` com timeouts/1 MiB, `model_id` da era,
bridge Ollama), junto com `cargo fmt --all` e a correção do job `gate-total`
(instala `wasm32-unknown-unknown`); o `gate-all.sh check` local no merge
passou 15/15 e o CI do PR ficou verde.
