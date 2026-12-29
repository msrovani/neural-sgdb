# MCP reload checklist (neural-sgdb)

Use após `git pull`, mudanças em `examples/mcp_server.rs`, ou recall/health desatualizados.

## Windows (Cursor)

1. **Build/install** (rename-then-copy se o `.exe` estiver locked pelo MCP vivo):
   ```powershell
   powershell -File scripts/mcp-install.ps1
   ```
2. **Cursor → Settings → MCP → Reload** (ou reinicie o IDE) — obrigatório
   para o processo usar o binário novo.
3. **Verifique** (agente ou manual):
   - tool `health` → `mcp_tool_count: 5`, `onboarding` presente, `embedder` = `none` (a menos que `NEURAL_SGDB_EMBEDDER=demo` ou `http` + URL), `semantic_ready`, `retrieval_default`, `scope_dim_labels`
   - `health(view=tensions)` e resource `nsgdb://session`
   - `build_git` corresponde ao commit local (`git rev-parse --short HEAD`)
   - **Não** setar `NEURAL_SGDB_EMBEDDER=demo` no `~\.cursor\mcp.json` global
     (ADR-0008; workspace `.cursor/mcp.json` já omite)
4. Se `tools/list` ainda não mostra 5 tools: desligue o MCP, apague
   `target/release/examples/mcp_server.exe` se locked, reinstale.
5. Se o MCP falha na subida (`failed during live tool discovery`): o Cursor
   usa **PowerShell 5.1** — `>&2` é erro de parse e stderr do `cargo` dispara
   `Stop`. Os launchers `.ps1` devem usar `[Console]::Error.WriteLine`.

## macOS / Linux

```bash
bash scripts/mcp-install.sh
# reload MCP no IDE
bash scripts/mcp-smoke.sh
```

## Config Cursor: workspace vs global

| Arquivo | Escopo |
|---------|--------|
| `.cursor/mcp.json` | Só este repo (commitado) |
| `~/.cursor/mcp.json` | Todos os projetos |

Se ambos definem `neural-sgdb`, o comportamento depende da versão do Cursor — prefira **workspace** para path relativo ao repo. Global: use caminho absoluto para `scripts/mcp-server.ps1`.

## Variáveis de ambiente (launcher)

| Var | Default | Uso |
|-----|---------|-----|
| `NEURAL_SGDB_DB` | `.nsgdb/memory.db` | Persistência |
| `NEURAL_SGDB_EMBEDDER` | unset (`none`) | Só `demo` se você **pedir** o trigrama; senão L3 lexical. `http` = embedder HTTP real (exige `_URL`) |
| `NEURAL_SGDB_EMBEDDER_URL` | unset | Base do endpoint HTTP (`http://host:port`, `POST /embed`) quando `NEURAL_SGDB_EMBEDDER=http` |
| `NEURAL_SGDB_EMBEDDER_MODEL_ID` | unset | `model_id` da era declarado no `remember` pelo host `http` (opcional; ex.: `qwen3-embedding-0.6b-1024`) |
| `NEURAL_SGDB_DEFAULT_SCOPE` | `project/neural-sgdb` | Scope quando tool omite `scope` |
| `NEURAL_SGDB_SCOPE_FROM_CWD` | unset | `1` deriva `project/<pasta-do-cwd>` se `NEURAL_SGDB_DEFAULT_SCOPE` estiver ausente/vazio |
| `NEURAL_SGDB_MAINTENANCE_MS` | unset | Intervalo (ms, minimo 1000) do `expire_old` automatico no dono; 0/ausente desliga |

## Core (não só MCP)

- `Sgdb::remember_semantic_with` — write L4+L2 + scope/entities/type numa operação
- `Sgdb::recall_empty_hint` — diagnóstico quando recall vazio
- `Sgdb::scope_distribution` / `HealthReport.scope_labels` — observabilidade multi-agente
- `Sgdb::set_default_scope` — tenant default no host (MCP, SDK, examples)

Ver [`docs/MCP.md`](MCP.md) e [`docs/api.md`](api.md).
