# MCP — neural-sgdb

Guia de instalação, contrato e troubleshooting do servidor MCP
(`examples/mcp_server.rs`).

## Contrato atual (v1.8.6)

| Campo | Valor |
|-------|-------|
| Protocolo | JSON-RPC 2.0 over **stdio** (uma linha JSON por mensagem) |
| Handshake | `initialize` → `protocolVersion: 2025-11-25` |
| `serverInfo.version` | `1.8.6` (`MCP_CONTRACT_VERSION` em `examples/mcp_server.rs`) |
| Tools | **5** (`remember`, `recall`, `health`, `curate`, `decide`) — 40 nomes antigos/alias ainda funcionam em `tools/call` (`ALIAS_SURFACE`, `stable`/`deprecated` em `contract.json` + resource `nsgdb://contract`) |
| Retrieval default (v1.3.0) | `lexical` sem vetor; `hybrid` (RRF) com embedder de host REAL; `semantic` com `embedding=` do caller — `health.semantic_ready`/`retrieval_default` |
| Embedding (host HTTP real) | `NEURAL_SGDB_EMBEDDER=http` + `NEURAL_SGDB_EMBEDDER_URL=http://host:port` → `POST /embed {"text":...}` → `{"embedding":[...]}`; o modelo roda FORA do crate e `NEURAL_SGDB_EMBEDDER_MODEL_ID` (opcional) declara o `model_id` da era no `remember`. `scripts/install-embedding.ps1` + `scripts/ollama_embed_server.py` configuram Ollama (`qwen3-embedding:0.6b`, 1024-dim). `multilingual\|candle\|onnx\|local` são só rótulos de `model_id` (não carregam modelo in-process); `crates/nsgdb-embed` é stub determinístico 384-dim. Cadeia: caller `embedding=` (A) → host HTTP real → lexical (honesto, ADR-0008) |
| Escopo (v1.3.0; v1.4.3 fecha o `///x`) | `health.scope_labels` = só legacy; `scope_dim_labels` estruturado `{label,display,user,agent,app,run,count}`; `tensions.unseen_scopes` = só legacy + `unseen_scope_dims` estruturado; `tensions.scope_issues`; `empty_hint` legível (`run=release-v1.1.24`) |
| Batch write (v1.2.0) | `remember(memories=[...])` até 64 itens num round trip; `if_exists=add\|reinforce\|supersede\|reject` (default `add` — ADD-only intacta) |
| Preview (v1.2.0) | `recall(max_payload_bytes=N)` corta o text de cada hit em N bytes (marca `…`); default full |
| Stale report (v1.2.0) | `health(view=tensions)` inclui `stale_candidates` (mesma entidade + jaccard ≥ 0.7) — report, o host decide |
| Snapshot idx (v1.1.29+) | `NEURAL_SGDB_INDEX_SNAPSHOT=off\|auto\|always` (default off); auto-persist metrics-gated (v1.2.0): writes ≥ `MAX(8, open_rebuild_ms_last)` |
| Margem state-first (D9) | `NEURAL_SGDB_TIE_MARGIN=N` (default 50 ≈ 0,005 de cosseno; `0` = só score exato). Dentro da faixa de empate a memória mais recente vence; entre faixas o conteúdo domina |
| Escopo por cwd (opt-in) | `NEURAL_SGDB_SCOPE_FROM_CWD=1` deriva `project/<pasta-do-cwd>` (slug ASCII minúsculo) quando `NEURAL_SGDB_DEFAULT_SCOPE` está ausente/vazio; `scope` explícito na tool sempre vence. No broker o dono decide o default |
| Manutenção automática (opt-in) | `NEURAL_SGDB_MAINTENANCE_MS=N` (mínimo efetivo 1000 ms; 0/ausente desliga): o dono roda `expire_old` no loop; nunca por peer. `decay`/`expire_ttl`/`gc`/`compact` seguem explícitos |
| Recall default | **lexical** (ADR-0008). Cosine: `embedding=` ou host embedder real (`NEURAL_SGDB_EMBEDDER=http` + URL); `demo` é trigram explícito (não semântico) |
| Embedder host | unset = none; `NEURAL_SGDB_EMBEDDER=demo` = trigrama explícito (**não** semântico); `http` = endpoint real (`NEURAL_SGDB_EMBEDDER_URL`, `POST /embed`; `NEURAL_SGDB_EMBEDDER_MODEL_ID` opcional) |
| Write sem vetor | `remember(text=)` → **L3** (`remember_text_with`); L4 com `embedding=` ou host embedder configurado (`NEURAL_SGDB_EMBEDDER=demo` ou `http`) |
| Observabilidade | `health(view=era)` = era_report; `health(view=tensions)` = conflitos / superseded / scopes invisíveis; `health(view=staleness)` = TTL/Decay/contradicts/aging (read-only) |
| Resources | `nsgdb://doctrine`, **`nsgdb://session`** (cold-start JSON), `nsgdb://contract`, `memory://{layer}/{key}` (leitura direta; ver "Resources e URIs") |
| Harness (ADR-0010) | `curate(op=commit_run|deprecate_run)` + entities `mom/anti-pattern` |
| Ativação por caminho (v1.5.0, ADR-0020) | `curate op=set_trigger` (`pattern`, `namespaces`)/`forget_trigger`/`triggers` (`path` opcional) + `recall(path=)`: o host diz em que arquivo está, o core devolve/ativa os namespaces (as MESMAS strings de entity do `remember`). Sem regra que case = **vazio** (nunca o pool global). **v1.5.6:** honra `scope=` e `scope_user/agent/app/run` (antes descartava o filtro e memória escopada ficava invisível) |
| Cold-start em 1 chamada (v1.5.6) | `recall(all_scopes=true, query=...)`: percorre `scopes_to_probe` + `scopes_to_probe_dims` com retrieval LEXICAL e devolve cada hit com o `scope` de origem (`hit_count`, `total_before_cap`, `scopes_scanned`, `scopes_with_hits`, `errors`). Exclusivo com `path=`/`entities=`/`embedding=`/`mode` vetorial; null-scoping intacto |
| DB default | `NEURAL_SGDB_DB=.nsgdb/memory.db` (relativo ao cwd do processo) |
| Um writer por DB | O `memory.db` tem lock exclusivo (`<db>.lock`, lock de arquivo do SO), mas **varias instancias `mcp_server` no mesmo DB compartilham o writer automaticamente**: a primeira abre o DB e publica um broker local (`<db>.broker`, TCP loopback `127.0.0.1` + token); as seguintes viram proxy do mesmo processo (mesmo DB/memoria, um so escritor). O dono fica vivo enquanto houver peers. Se o endpoint do dono nao responder, a instancia seguinte recusa com `already locked` (fail-closed). Para N projetos abertos, prefira um DB por projeto. Ate 32 peers simultaneos (`MAX_BROKER_PEERS`); acima disso a conexao e' recusada. Se o `mcp_contract` do dono divergir do binario local, o proxy recusa com mensagem acionavel (fail-closed). No Unix o `.broker` e' gravado com permissao 0600. `--doctor` informa `peers` ativos do broker. Se o dono cair com a sessao aberta, o proxy tenta reconectar por ~30 s (60×500 ms) a um broker publicado para o mesmo DB; requisicoes em voo na queda se perdem e o stdin enfileirado segue. Sem dono vivo, sai com exit 1 e aponta `--doctor`. Presenca/push entre nos distintos continua fora do escopo (entre locais, `curate op=changes_since` e' o feed). |
| Versao do binario | `mcp_server --version` imprime versao+contrato e sai SEM abrir DB (descobre binario velho sem handshake). `scripts/rebuild-mcp.sh` mata o server, rebuilda e reinstala todos os caminhos. |
| Diagnostico local | `mcp_server --doctor` (alias `--status`) le `NEURAL_SGDB_DB`/`<db>.broker` e imprime binario, DB, pid/porta/versao/contrato do broker (**nunca o token**) e o teste TCP+`AUTH` do endpoint, SEM abrir o DB. Exit 0 = broker ativo ou nao publicado; 1 = `.broker` invalido/stale. |
| Default scope | Preferir **por workspace** (`.cursor/mcp.json`). Global `~\.cursor\mcp.json` **não** deve forçar `DEFAULT_SCOPE` de outro repo no mesmo DB. |

### Tools (5 + aliases)

Lista: `remember`, `recall`, `health`, `curate`, `decide`.

Dispatch: `remember(user+response)` → episódico L2; `remember(text=)` sem vetor →
L3; `recall(entities|at|rag=true|mode=causal|path=|all_scopes=true)` → 1-hop /
temporal / rag / **causal** / **ativação por caminho** (v1.5.0: glob do arquivo em
foco → as entities que as regras ligam a ele; mesmo `dist` do 1-hop; sem regra =
vazio) / **varredura de todos os escopos descobertos** (v1.5.6, lexical)
(v1.4.4: o hit vem com `ancestry` = a linha de versão que o produziu;
`causal_depth` limita quantos elos, default 4); `health(view=era|validate|tensions)`;
`curate(op=explain|reinforce|decay|consolidate|audit_checkpoint|audit_verify|audit_resolve|audit_trail|forget_purge|export_delta|set_authority|rollback_to|commit_run|deprecate_run|hygiene|set_trigger|forget_trigger|triggers|…)`
(v1.1.10: metadado cognitivo; **v1.1.19+**: harness ADR-0010 `commit_run`/`deprecate_run`;
`audit_verify` expõe `structuredContent` com o `AuditReport`;
**v1.4.4**: `op=explain` aceita `full=true`, que compõe numa resposta só a
proveniência completa — `authority` (MDM1 v8), `clock` causal, `audit_refs`
(elos da chain que tocam a memória, via `audit_for_key`) e o `version_dag`
(da `VectorClock`) — no lugar de 4 chamadas separadas).

Aliases (ainda aceitos no call): a lista abaixo e GERADA das constantes do
servidor por `scripts/gen-mcp-surface.sh` — nao editar a mao (o `check` do
gate de release falha se estiver stale):

<!-- BEGIN GENERATED: mcp-surface -->
**MCP contract `1.8.6`** · **5** tools em `tools/list` · **40** aliases em `tools/call` (21 stable, 19 deprecated)

Tools (`tools/list`): `remember`, `recall`, `health`, `curate`, `decide`

Aliases `stable` (21): `associate`, `conflicts`, `consolidate`, `decay`, `diary`, `era_report`, `expire_old`, `explain`, `feedback`, `forget`, `gc`, `profile`, `rag_context`, `recall_entities`, `recall_temporal`, `reinforce`, `related_to`, `remember_episodic`, `resolve_conflict`, `supersede`, `validate`

Aliases `deprecated` (19): `audit_checkpoint`, `audit_verify`, `close_event`, `commit_run`, `contradicts`, `deprecate_run`, `expire_ttl`, `forget_absence`, `merge_memories`, `note_absence`, `promote_run`, `recall_absences`, `recall_ann`, `recall_candidates`, `recall_ledger`, `rollback_to`, `set_event`, `set_ttl`, `timeline`
<!-- END GENERATED: mcp-surface -->

**v1.1.21 — erro de tool desconhecida e util:** a falha continua sendo erro
`-32602`, mas passa a carregar `data.did_you_mean` (ate 3 sugestoes
deterministicas), `data.listed_tools` (as 5) e `data.alias_count`. Um agente que
errou o nome conserta o schema em uma chamada em vez de queimar um turno.

**v1.1.26 — descoberta de escopo (ADR-0015).** `nsgdb://session` ganhou
`scopes_to_probe_dims`: um descritor `{label,user,agent,app,run,count}` por
escopo que `scope=` NAO alcanca (gravado so com `scope_run`/`agent`/`app`), ja no
shape dos argumentos do `recall`. O `recall` passou a HONRAR
`scope_user/agent/app/run` — o schema os anunciava desde o v1.1.14 e o handler os
ignorava (`recall(scope_run="x")` respondia igual a `recall()`); agora dims
vencem o `scope` legado, a resposta ecoa `scope_dims`, e `mode=hybrid` /
`recall_temporal` **recusam** dims em voz alta (em vez de devolver o pool global,
que vazaria escopo). `global_memory_count` deixou de contar memorias de dim
nao-`user` como globais. `scopes_to_probe` nao e mais truncado em 8.

**v1.1.25 — `payload_type` deixa de mentir sobre prosa L3.** O `format=json`
expunha `payload_type=embedding` para memória de TEXTO cujo tamanho fosse
múltiplo de 4 (25% delas) — um consumidor máquina tentaria reusar um vetor
inexistente. Agora só L4/L5 rendem `Embedding(dim)`; fora delas sai
`text`/`json`/`code`/`binary`. A prosa do `fmt_hit` ganhou o tag `payload=`
só quando ele realmente difere do `type` (ex.: companion L2 de um primário L4).

**v1.1.24 — ledger de negativos (4 aliases, JSON próprio).** `recall_ledger`
(`{query,k,now,scope}`) faz o probe lexical **e** reconcilia o ledger numa
chamada; `recall_absences` lista as ausências registradas (`{limit,scope,format}`);
`note_absence` registra explicitamente (`{query,now}`); `forget_absence` remove.
O JSON do ledger é **shape próprio** (`{query,scope,probes,first_tick,last_tick}`) —
nunca a lista de hits do `format=json`, então um consumidor de hits não vê campo
novo. Escopado: sem `scope` só as ausências globais aparecem (null-scoping).
Ver [ADR-0014](adr/0014-negative-ledger.md).

**v1.1.21 — `health(view=index)`** devolve `index_fingerprint`
(`{:016x}`), `doc_count`, `bq_len`, `indexed_embedding_dims` e o contrato de
medicao de custo de open (`open_rebuild_ms_last`, `open_rebuild_ms_max`,
`opens`). E opt-in de proposito: o fingerprint e O(n log n), entao o `health`
default nao paga esse custo.

**v1.1.23 — o `enum` anunciado agora lista todo view que o handler serve.** O
`view=index` (ADR-0011) existia desde o v1.1.21, o handler o servia e o hot test
o exercitava — mas `tools/list` anunciava o `enum` sem ele, e o modelo só lê o
schema. Feature invisível, corrigida no `enum` + descrição, com guard no hot test
(`tools/list` anuncia todos os views do `health`). Views do `health`:
`status` | `validate` | `era` | `tensions` | `staleness` | `index`.

**v1.1.22 — nenhuma mudança de superfície.** O contrato subiu junto com a versão
do crate (o `serverInfo.version` identifica a BUILD do server), mas as 5 tools,
os aliases, os parâmetros e os resources ficaram idênticos. O que entrou foi lib:
`recall_adaptive` (ADR-0012) — deliberadamente **não** exposto como tool/param
enquanto um host não medir que vale: o bench mostra que o threshold default faz
escalar quase sempre (ver `BENCHMARKS.md` §Recall adaptativo).

### Parâmetros importantes

- **`remember`**: `scope`, `entities` (lista de strings canônicas), `type`
  (`text`|`json`|`code`|`embedding`|`binary`), `embedding` opcional.
- **`recall` / `rag_context` / `recall_temporal` / `recall_entities`**:
  `scope`, `mode` (`semantic`|`lexical`|`hybrid`), `format=json` para hits
  estruturados (consumo máquina).
- **`health`**: onboarding JSON (`db_path`, `embedder`, dims indexadas,
  `mcp_tool_count`, **doctrine_scope/key**, link para embedder HTTP).
  Handshake injeta `instructions` = [`docs/doctrine.md`](doctrine.md).
  Resource `nsgdb://doctrine`. Seed no open do MCP (`ensure_doctrine`).

## Cold-start, multi-agente e 1 writer

O resource **`nsgdb://session`** inclui `cold_start`:

| Campo | Uso |
|-------|-----|
| `scopes_to_probe` | Scopes a recallar no início (inclui `unseen` do default) |
| `steps` | Ritual gather → act |
| `single_writer` | 1 WRITER por ficheiro `NEURAL_SGDB_DB` (storage: `<db>.lock` via LockFileEx/flock — `src/storage.rs`, `SgdbError::AlreadyLocked`); varias instancias MCP no mesmo DB se conectam ao broker local do dono (`<db>.broker`) e compartilham o writer |
| `telepathy_when` | Quando usar `p2p` (DBs/nós distintos) |
| `embedder_host` | Caminho semântico fora do core (ADR-0008) |

**Resources e URIs.** `resources/list` é paginado (`pageSize`/`cursor`) e
lista três recursos fixos (`nsgdb://doctrine`, `nsgdb://session`,
`nsgdb://contract`) mais as memórias como `memory://{layer}/{key}`. `{layer}` é
`L1`…`L5`/`L7`; `{key}` é a chave canônica SEM o prefixo `md/{layer}/` — ex.:
a memória `md/L3/mcp/1797...` vira `memory://L3/mcp/1797...`. Faça o
`resources/read` com o `uri` exatamente como veio de `resources/list`.
`memory://md/L3/...` é URI inválido (-32602); chave inexistente devolve -32002
("recurso nao encontrado"). Para L4/L5 (payload vetorial), o read devolve o
texto do companion `/L2/` quando existe. Para BUSCAR memória, use `recall`;
`memory://` é leitura por chave exata.

**Tamanho do `nsgdb://session`.** O JSON combina `cold_start`, `health` e
`tensions` (~10 KB num DB pequeno; cresce com escopos e tensões). Para uma
leitura parcial use `health(view=...)` ou `curate(op=...)` direto; o
`cold_start` (com `next_actions`) é a parte para começar.

**Disciplina:**

1. Dois chats no **mesmo** DB partilhado = memórias comuns via storage — use
   `scope=agent/<id>` para isolar identidade sem rede.
2. Um writer por ficheiro = **invariante** desde a 1.7.1 (AUD-W2-04):
   `FileStorage::open`/`TickvFile::open` criam `<db>.lock` com o lock de
   arquivo do SO (`LockFileEx`/`flock`); o segundo open direto recebe
   `SgdbError::AlreadyLocked` antes de tocar no append-log (o `Drop` liberta; o
   SO libera o lock quando o dono morre). Várias instâncias `mcp_server` no
   MESMO DB **não falham mais**: a primeira publica `<db>.broker` (TCP loopback
   + token) e as seguintes viram proxy desse writer único. O dono fica vivo
   enquanto houver peers; fechar o stdin do dono não derruba os peers; quando o
   último peer sai, o dono encerra limpo. Se o broker não responder (dono morto/
   binário antigo), a instância seguinte recusa com `already locked` (fail-closed).
3. Telepatia CRDT (já implementada e **verificada**):
3. Telepatia CRDT (já implementada e **verificada**):  
   `cargo run --release --example p2p_telepathy --features p2p`  
   `cargo run --release --example telepathy_two_db --features p2p` (2 ficheiros + reopen)  
   `powershell -File scripts/telepathy-demo.ps1`  
   Docs: [`telepathy-pt.md`](telepathy-pt.md) / [`telepathy.md`](telepathy.md).
4. Embedder real: `scripts/install-embedding.ps1` (bridge Ollama
   `scripts/ollama_embed_server.py`) ou `examples/embedder_http` — nunca no
   core; unset `NEURAL_SGDB_EMBEDDER` = lexical (`crates/nsgdb-embed` é só o
   stub determinístico 384-dim, não carregado pelo MCP).

Regra Cursor do repo: [`.cursor/rules/nsgdb-agent.mdc`](../.cursor/rules/nsgdb-agent.mdc).

## Self-program (qualquer LLM / IDE)

Pacote portátil para o agente **entender e auto-configurar** uso em capacidade
total (cold-start, pacote de memória, mapa write/read/curate/p2p, snippets de
user rule / system prompt):

- Playbook: [`agent-self-program.md`](agent-self-program.md)
- Harness prompts (6 pilares + auditoria): [`harness-prompts.md`](harness-prompts.md)
- Doutrina curta (MCP `instructions`): [`doctrine.md`](doctrine.md)
- Skill Cursor: [`.cursor/skills/nsgdb-full-usage/SKILL.md`](../.cursor/skills/nsgdb-full-usage/SKILL.md)

Se o cliente MCP ignorar `initialize.instructions`, a user rule + o playbook
são a rede de segurança.

## Build (obrigatório antes do IDE)

Preferir install em path fixo (não conflita com MCP rodando no Windows):

```bash
# Windows
powershell -File scripts/mcp-install.ps1
# Linux/macOS
bash scripts/mcp-install.sh
```

Binário em `.nsgdb/bin/mcp_server` (gitignored). Reload: [`MCP-RELOAD.md`](MCP-RELOAD.md).
`NEURAL_SGDB_DEFAULT_SCOPE` (launcher default `project/neural-sgdb`) aplica
escopo quando a tool omite `scope`. Core equivalente: `Sgdb::set_default_scope`.
Sem `NEURAL_SGDB_DEFAULT_SCOPE`, `NEURAL_SGDB_SCOPE_FROM_CWD=1` deriva
`project/<pasta-do-cwd>` (opt-in; no broker vale o cwd do dono).

Use `target/mcp-release` para rebuild enquanto o MCP está rodando — no Windows o
`.exe` em `target/release` fica **locked** pelo processo stdio do Cursor e o
linker não consegue sobrescrever (build “Finished” mas binário antigo).

Fallback: desligue o MCP no Cursor e rebuild normal em `target/release`.

## Cursor

### Windows (recomendado)

O repo inclui [`.cursor/mcp.json`](../.cursor/mcp.json) apontando para
[`scripts/mcp-server.ps1`](../scripts/mcp-server.ps1):

```json
{
  "mcpServers": {
    "neural-sgdb": {
      "type": "stdio",
      "command": "powershell",
      "args": [
        "-NoProfile", "-ExecutionPolicy", "Bypass", "-File",
        "${workspaceFolder}/scripts/mcp-server.ps1"
      ],
      "env": { "NEURAL_SGDB_DEFAULT_SCOPE": "project/neural-sgdb" }
    }
  }
}
```

**Troubleshooting Windows**

1. **`cargo` não encontrado no IDE** — use o script `.ps1` (binário release),
   não `cargo run` no `command`.
2. **`${workspaceFolder}` no `command`** — no Windows, mantenha `command`:
   `powershell` e o script em `args` (como acima).
3. **Binário ausente** — rode `cargo build --release --example mcp_server`.
4. **`tools/list` ≠ 5 tools** (`remember`/`recall`/`health`/`curate`/`decide`)
   — binário antigo. Rebuild + reload (a lista passou de 4 → 5 na v1.1.28,
   contrato 1.3.0 na v1.3.0).
5. **Recall vazio / dim mismatch** — chame `health(view=era)` (alias
   `era_report`); use o **mesmo** embedder/dimensão em `remember` e `recall`.
   Sem `embedding=` o default é lexical (mesmas palavras).

### macOS / Linux

[`scripts/mcp-server.sh`](../scripts/mcp-server.sh):

```bash
chmod +x scripts/mcp-server.sh
```

Config global ou `.cursor/mcp.json`:

```json
{
  "mcpServers": {
    "neural-sgdb": {
      "type": "stdio",
      "command": "/caminho/absoluto/neural-sgdb/scripts/mcp-server.sh",
      "env": { "NEURAL_SGDB_DEFAULT_SCOPE": "project/neural-sgdb" }
    }
  }
}
```

## Claude Code / OpenCode

```bash
claude mcp add neural-sgdb -- /path/to/neural-sgdb/scripts/mcp-server.sh
```

Ou defina `NEURAL_SGDB_DB` e aponte para o binário release diretamente.

## Smoke test local

```bash
bash scripts/mcp-smoke.sh
```

Verifica: `mcp_tool_count=5`, schemas `remember`/`recall`, `health` com
`onboarding`, embedder `none` (salvo `NEURAL_SGDB_EMBEDDER=demo` explícito ou
`http` + URL configurados).

## Embedder HTTP (modelo real)

O core não embute modelo de embedding (ADR-0008). O host MCP fala o contrato
HTTP/1.1 abaixo quando `NEURAL_SGDB_EMBEDDER=http` e
`NEURAL_SGDB_EMBEDDER_URL=http://host:port`:

```
POST /embed {"text": "..."}  ->  {"embedding": [...]}  // 1..4096 floats finitos
```

`HttpEmbedder` usa `NEURAL_SGDB_EMBEDDER_MODEL_ID` (opcional) como `model_id`
da era auto-declarado no `remember` — sem ele, passe `model_id=` na chamada. O
modelo roda FORA do crate.

Ollama não fala esse contrato (`/api/embed` devolve `{"embeddings":[[...]]}`);
use o bridge stdlib e o instalador:

```powershell
ollama pull qwen3-embedding:0.6b
powershell -File scripts/install-embedding.ps1 -Yes -StartBridge -InstallStartup
```

O instalador sobe `scripts/ollama_embed_server.py` em `http://127.0.0.1:8792`,
faz probe real de `POST /embed` (1024 dims, normalizado L2) e grava
`NEURAL_SGDB_EMBEDDER=http`, `NEURAL_SGDB_EMBEDDER_URL` e
`NEURAL_SGDB_EMBEDDER_MODEL_ID=qwen3-embedding-0.6b-1024` no launcher e nas
configs `.opencode/opencode.json` / `.cursor/mcp.json`. Para um endpoint já
existente: `-Mode http -EmbedderUrl http://host:port`. `-CheckOnly` só
diagnostica; `-No` não altera nada.

Mesma dimensão e modelo na escrita e na busca (S1): um DB de outra era (ex.:
256-d demo) precisa ser arquivado e recriado — `health(view=era)` aponta
`mixed_dims`/`mixed_models`. Para o contrato em Rust puro, leia
[`examples/embedder_http.rs`](../examples/embedder_http.rs); `crates/nsgdb-embed`
é apenas o stub determinístico 384-dim de teste, não o modelo do MCP.

## Erros acionáveis

Erros de dimensão/era incluem hint para chamar `era_report`. Erros de embedding
citam o contrato same-model. Exemplo:

```
Invalid: query dims not in indexed_embedding_dims()

acao: chame `health(view=era)` (alias `era_report`) para veredito empty/ok/mixed_dims...
```

## Maintenance and operations policy (Phase 4)

O host decide quando governar a memória. O core expõe operações explícitas; presets padronizados ajudam a automatizar sem hardcodificar no servidor.

### Presets de host (recomendados)

| Operação | Preset recomendado | Notas |
|----------|-------------------|-------|
| `expire_old(now)` | Ao abrir sessão / a cada 1h | Invalida janelas de validade fechadas (TTL/validity). Não deleta fisicamente. |
| `decay_importance(now, cfg)` | Diário (ou a cada 24h) | Curva Ebbinghaus. Preset conservador: `half_life_ms = 7*24*3600*1000`, `floor = 0.05`, `decay_state_at = 0.05`, `decay_confidence = true`. Ajuste por domínio. |
| `consolidate_recurrences(cfg)` | Diário | L2 episódicos verbatim repetidos → L3 fato determinístico. Preset: `min_repeats = 3`, `min_len = 24`, `max_new = 16` (limita churn). |
| `audit_checkpoint(now)` + `audit_verify()` | Por ciclo / antes de operações críticas | Anexa elo à hash-chain; `audit_verify()` deve retornar `chain_intact=true`. |
| GC/compactação | Sob demanda ou por pressão | Use `curate op=compact` (reescreve o append-log) quando houver tombstones/órfãos acumulados. `FileStorage` e `TickvFile` reescrevem de verdade; backend sem compactação responde `structuredContent {compacted:false, supported:false}` — nunca finge. `forget`/`forget_purge` são operações explícitas do host (não automáticas). |

Veja `examples/host_scheduler.rs` para um daemon pronto com estes presets.

### Backends, durabilidade e recuperação

| Backend | Persistência | Durabilidade | Recuperação | Notas |
|---------|--------------|--------------|-------------|-------|
| `InMemory` | Nenhuma | VOLATILE | N/A | Testes/prototipagem. Dados perdidos ao encerrar processo. |
| `FileStorage` | Arquivo append-log (`.db`) | FLUSHED por padrão; `sync_durable()`/`compact()` com fsync | CRC recovery (`FileStorage::open` em `src/storage.rs`): record inválido no meio é PULADO (varredura byte a byte) e a leitura continua; só a cauda sem record válido é truncada; last-wins por chave, skip tombstones. `metrics.skipped_bytes`/`recovered_after_gap` contam o que foi pulado. Rebuild de índices derivado no `open()`. | Compaction atômica e durável (`FileStorage::compact`): `sync_all` no tmp antes do rename + fsync do diretório no Unix (Windows: só o tmp, limite do std). Lazy handle após writes; tmp órfão é removido no `open()`. Append que falha faz rollback do comprimento (sem lixo parcial). |
| `TickvFile` | Volume TKLV/TKCK byte-exact | FLUSHED por padrão; `sync_durable()` faz `sync_all` (power loss) | Fast-mount via TKCK quando válido; fallback para `scan_volume`. Append primeiro, invalidação in-place do record antigo depois (append que falha preserva o valor anterior). | OS-readable, checkpoint como último registro; `compact()` reescreve live set + TKCK (v1.6.2). |

**Semântica de retenção:** `set_state`/`supersede`/`forget` são lógicas (side-tables). `delete` é físico (tombstone + limpeza de índices/side-tables). `expire_old` invalida por janela temporal. Decay marca estado `Decayed` abaixo do limiar (recall `active-only` ignora; histórico via `recall_historical`).

**Snapshot de índice:** `NEURAL_SGDB_INDEX_SNAPSHOT=off|auto|always` (default `off`). Auto-persist é *metrics-gated* (escreve quando `writes_stale >= MAX(8, open_rebuild_ms_last)`) desde v1.2.0. Com base em medições de churn/compaction/cold-open em DBs duráveis, **snapshot auto permanece opt-in por padrão** até haver evidência mais forte de ganho consistente em todos os backends; o host pode habilitar `auto` explicitamente por ambiente. Ver `BENCHMARKS.md` para custos medidos.

## Ativação por caminho (v1.5.0, ADR-0020)

O `recall` normal exige que você ESCOLHA scope/entities. Numa sessão de código
metade dessa escolha já está decidida: o arquivo em foco. Registre a associação
UMA vez e pergunte por caminho:

```json
{"name":"curate","arguments":{"op":"set_trigger",
  "pattern":"crates/**/kernel/*.rs","namespaces":["rule/no_std","rule/bare-metal"]}}
```

```json
{"name":"recall","arguments":{"path":"crates/k_nano/src/kernel/mod.rs","k":5}}
```

**Fase 2 (onboarding funcional) — regras importantes:**
- **Regras só via `curate`**: `recall(path=...)` **NÃO** cria regras nem extrai entidades de texto. As regras só são registradas com `curate op=set_trigger{pattern,namespaces}`.
- **Entities canônicos**: `namespaces` são strings de **entity** — as MESMAS usadas em `remember(entities=...)` e em `recall(entities=…)`. Formato recomendado: `kind/name` (ex.: `pref/idioma`, `mom/constraint`, `adr/index`, `doc/protocol`, `nsgdb/usage`). O core **nunca** extrai entidades de texto; quem fornece declara. 1-hop casa strings idênticas.
- `pattern` é glob: `*` **não** atravessa `/`, `**` atravessa, `?` um char.
  A identidade da regra é o **padrão** (regravar o mesmo padrão sobrescreve).
- `namespaces` são strings de **entity** — as MESMAS usadas em `remember`
  (`entities=`) e em `recall(entities=…)`: o recall por caminho é o mesmo 1-hop,
  com a mesma escala de `dist`.
- Sem regra que case, `recall(path=…)` devolve **vazio** — não é o recall
  global, e o null-scoping continua valendo (memória de outro escopo não vira
  evidência por caminho).
- `path=` é exclusivo com `entities=`/`embedding=`/`mode=semantic|hybrid|causal`
  (recusa em voz alta em vez de ignorar o argumento).
- `curate op=triggers` lista as regras; `op=triggers` com `path` mostra só as
  que casam; `op=forget_trigger` desativa.
- O core **nunca** adivinha o caminho: quem sabe onde o cursor está é o host.

## Scope e entidades (multi-agente)

```json
{"name":"remember","arguments":{
  "key":"pref/theme",
  "text":"user prefers dark mode",
  "scope":"user:alice",
  "entities":["preference/theme"]
}}
```

```json
{"name":"recall","arguments":{
  "query":"dark mode",
  "k":5,
  "scope":"user:alice"
}}
```

Recall **global** (sem `scope`) não vaza memórias escopadas. Entidades exigem
strings **idênticas** na escrita e em `recall_entities`.

## Referências

- Contrato API: [`docs/api.md`](api.md)
- Hot test: [`docs/hot_test.md`](hot_test.md)
- Contribuição: [`CONTRIBUTING.md`](../CONTRIBUTING.md)

## `explain` no `recall` híbrido (v1.5.8)

`recall` aceita `explain: true` **em `mode: "hybrid"`**. Cada hit passa a trazer:

```json
"rrf": {
  "semantic": { "rank": 1, "weight": 0.016393442 },
  "lexical": null,
  "k_rrf": 60.0,
  "fused": 0.016393442
}
```

- `rank` é 1-based no ranking **daquele** stream; `null` = o hit não veio dele.
- `weight` = `1/(k_rrf + rank)`; `fused` = soma dos pesos e é **igual** ao
  `score` do hit.
- `explain` implica resposta estruturada (mesmo sem `format=json`).
- Fora de `mode=hybrid` o pedido é recusado com `-32602`: o RRF é a única rota
  com dois streams para explicar.

## Escrita condicional no `remember` (v1.5.9)

`remember` aceita `create_only: true` **ou** `expect_version: "<versao>"`:

```json
// cria (nunca sobrescreve)
{"text": "...", "key": "cond/k1", "create_only": true}

// CAS: grava so se a versao corrente for esta
{"text": "...", "key": "cond/k1", "expect_version": "<versao>"}
```

Recusa nao e erro: a resposta traz `written: false` e
`conflict.current_version` (a versao ATUAL, para o chamador reler e refazer o
CAS). No batch (`memories[]`), a recusa entra em `results` com `written:false`
e conta como `skipped`.

Limites declarados: `author=agent` sem `embedding` (caminho textual) e
`author=system` com `layer=` (caminho operacional); em L4/L5 o CAS e recusado
em voz alta (versionar o vetor e outra release). `create_only` + `expect_version`
juntos e `-32602`. O CAS e otimista contra o
estado LOCAL do processo — nao ha lock entre processos.

## Foco/atencao (EXPERIMENTAL, v1.7.0)

> **EXPERIMENTAL** — pode mudar ou sair em release minor. Contrato completo,
> rubrica e criterio de remocao: `docs/attention-experimental.md`.

| chamada | args | devolve |
|---|---|---|
| `remember` | `attention` (`critical|urgent|verify|watch`), `attention_ttl_ms?`, `attention_reason?` | aplica a cada key escrita; `ttl`/`reason` sem `attention` = erro |
| `curate op=set_attention` | `key, class, ttl_ms?|due_at?, reason?, now?` | `{key, class, due_at, set_tick, reason, experimental:true}` |
| `curate op=ack_attention` | `key, now?` | `{key, class, ack_tick, state:"acknowledged", experimental:true}` (idempotente) |
| `curate op=attention` | `now?, class?, include_acknowledged?, limit?` | `{experimental:true, now, counts:{critical,urgent,verify,watch,overdue}, items:[...]}` |
| `health view=attention` | `now?` | `{experimental:true, counts, oldest_overdue_key, oldest_overdue_ms}` |
| `explain full=true` | — | ecoa `attention` quando existe |

Ordem: `critical > urgent > verify > watch`, depois `due_at` asc (0 por
ultimo), depois `key` asc. `state` e' **derivado** (`open|overdue|acknowledged`)
— nao existe job de expiracao. **O `recall` NAO ordena nem filtra por atencao**
(foco != relevancia): a ordem e' byte-identica com ou sem marcacao.

Sucessao: `supersede` (ou `if_exists=supersede`) **herda** a atencao aberta de
`old` para `new` como overlay (mesma classe/`due_at`/motivo, `ack_tick=0`); o
registro de `old` e' fechado e `old` segue `Superseded` (nao apaga, nao cria
TTL fisico). Se `new` ja tinha foco aberto, o dele prevalece; atencao ja ackada
em `old` nao e' herdada. Ver `docs/attention-experimental.md`.

## Resolucao e feed (v1.7.0)

- Layout `sys/resolution/<memory_id>/<tick:016x>` (append-only; ordem
  lexicografica = cronologica). Produtor no `put_inner` para **L4/L5** quando a
  versao muda (L0-L3 fora: medido >5% no write — `docs/BENCHMARKS.md`).
- `curate op=changes_since` ganha `include_resolution` (default `false`):
  com `true`, `structuredContent.resolutions[]` =
  `{key,tick,latest_tick,winner_version_id,lost_votes,reason}` no MESMO stream
  por tick. Com `false` a resposta e' **byte-identica** a 1.6.2.
- `recall` ganha `adaptive`/`adaptive_max_oversample` (default off) e ecoa
  `{oversample_used, escalations, boundary_decisive}`.

## Contrato de uso e limites (v1.7.0)

- **Dois canais de erro.** Pedido que nem pode ser executado (argumento
  obrigatorio faltando) responde erro JSON-RPC `-32602` (o cliente levanta);
  falha de OPERACAO responde `isError: true` + `structuredContent.error` como
  resultado normal do tool. Regra: nao executavel -> `-32602`; executado e
  falhou -> `isError`. O consumidor precisa tratar os dois.
- **Entidades sao responsabilidade do caller.** O core NUNCA extrai entidade do
  texto (ADR-0008): `remember(entities=[...])` indexa exatamente as strings
  fornecidas e `recall_entities` casa strings identicas (1-hop). Episodicos
  (`remember_episodic`) nao indexam entidades; para rastrear um trace use
  `recall(mode=lexical)` ou grave com `entities`.
- **`created_tick` e contador deterministico, nao relogio de parede.** Ele
  ordena versoes (maior = mais nova) e alimenta o state-first. Para wall-clock,
  use o `now` do `remember_episodic` (codificado na key) ou grave um timestamp
  como entidade (`ts/<epoch_ms>`).
- **Limites de paginacao.** `k`/`limit`/`pageSize`/`max` sao aparados em
  **1.000** (AUD-W2-05): pedir mais nao fica mais preciso, so mais caro, e o
  pedido aparado e REPORTADO no `structuredContent` (`clamped: true` + o valor
  efetivo) — nunca aplicado em silencio. "Listar tudo" e paginacao:
  `export_delta`/`audit_trail`/`conflicts` respondem uma pagina com
  `nextCursor`/`truncated`; nao existe dump numa unica resposta.
- **Teto de linha do stream.** Uma linha JSON-RPC acima de **8 MiB** e recusada
  com `error.code = -32602` e `data.code = "invalid_params"`, a linha e drenada
  e o servidor continua atendendo (antes, `lines()` alocava a linha inteira).
- **`NEURAL_SGDB_EMBEDDER=demo` NAO e semantico.** O demo e hash de trigramas
  (ADR-0008): bom para palavra-chave, nao para parafrase. Use um embedder HTTP
  real (`scripts/install-embedding.ps1` / `examples/embedder_http`) ou passe
  `embedding=`. `crates/nsgdb-embed` e so o stub 384-dim de teste.
- **Um escritor por DB.** O servidor MCP fala stdio e cada consumidor abre o
  proprio processo; dois processos escrevendo no MESMO arquivo e uma corrida
  silenciosa. De um DB por consumidor (ou um unico dono do arquivo).
- **Manutencao.** `curate op=gc` remove docs mortos; `curate op=compact`
  reescreve o append-log e devolve o espaco ao disco (o arquivo so encolhe com
  compact). Rode `compact` apos limpezas grandes — o `structuredContent` diz `compacted`/`supported`/`backend`, entao `supported:false` significa que o backend nao tem live set a reescrever.

## Feed incremental: `curate op=changes_since` (v1.5.12)

```json
{"op": "changes_since", "since": 0, "limit": 100}
```

Resposta:

```json
{"changes": [{"key": "md/L3/x", "tick": 12, "memory_id": "...", "version_id": "...",
              "deleted": false}],
 "next_cursor": 12, "more": false}
```

- `since` = `next_cursor` da pagina anterior (`0` = desde o inicio).
- Estado, nao log: reescrever a mesma memoria duas vezes antes da sync devolve
  **um** item, com o tick da ultima escrita.
- `more: true` = ficou coisa para tras; siga com o `next_cursor` devolvido.
- `deleted: true` (v1.5.12) = TOMBSTONE: a memoria existia e foi removida
  (`delete`/`forget_purge`). O host deve **descartar** `key` localmente em vez
  de re-le-la; `memory_id`/`version_id` sao os da ultima versao viva e servem
  para casar o tombstone com o que o host guardou.
- Recriar a mesma `key` limpa o tombstone: o proximo feed daquela key vem com
  `deleted: false`.

### Limite honesto das delecoes (v1.5.12)

- **Tombstones acumulam.** Cada `sys/deltomb/<storage_key>` fica no banco ate a
  key ser recriada (que limpa) — nao ha compactacao/GC no `changes_since`. O
  custo por tombstone e pequeno (tick + dois ids), mas o numero cresce com o
  total de delecoes da historia do no. Quem quiser um feed enxuto tem de cruzar
  com `audit_trail`/`audit_checkpoint` e recriar o inventario por fora.
- **Uma entrada por key.** O tombstone guarda o tick da ULTIMA remocao; deletar
  a mesma key de novo (idempotente, `delete` devolve `false`) nao cria evento.
  O feed continua sendo estado, nao log — nao ha historico de "sumiu, voltou,
  sumiu".
- **So delecao fisica.** `forget`/`supersede`/`invalidate` (invalidar-nao-
  deletar) nao geram tombstone: o doc continua existindo e aparece como upsert
  (`deleted: false`) quando o estado muda. O que vira ausencia e `delete` e
  `forget_purge`.
- **Local ao NO.** O tick e o contador local; uma delecao replicada de outro no
  entra com o counter da origem (mesma regra dos upserts). Delecoes feitas em
  outro no que nunca chegaram por replicacao so aparecem no cruzamento com o
  inventario — o tombstone nao substitui anti-entropy.
- **`key` sem meta viva.** Se o doc sumiu por um caminho que nao passou por
  `Sgdb::delete` (ex.: GC de TTL, `reclaim_bq_orphans` de indice derivado),
  nao existe tombstone: a ausencia so aparece no cruzamento com o inventario.
