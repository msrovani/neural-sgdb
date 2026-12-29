//! MCP server (roadmap item 5) — exposes neural-sgdb to AI agents
//! (Claude Code, Cursor, OpenCode) via the Model Context Protocol over stdio.
//!
//! Run with: `cargo run --release --example mcp_server` and point the MCP
//! client at the binary (e.g. `claude mcp add neural-sgdb -- cargo run
//! --release --example mcp_server`).
//!
//! ADR-0008: default retrieval is **lexical**. `DemoEmbedder` only if
//! `NEURAL_SGDB_EMBEDDER=demo`. Pass `embedding=` for cosine / L4.
//!
//! Protocolo: JSON-RPC 2.0 sobre stdio, uma mensagem por linha (`\n`), stdout
//! SÓ com mensagens MCP (logs → stderr). Handshake legado `2025-11-25`
//! (initialize → initialized → tools/list → tools/call), ver spec em
//! https://modelcontextprotocol.io/specification/2025-11-25/

#![recursion_limit = "256"]

use std::io::{self, BufRead, BufReader, Read, Write};

use neural_sgdb::{
    CommitFact, CommitRunPlan, CommitSupersede, ContentType, DemoEmbedder, Embedder, MemoryState,
    MergeStrategy, RecallPath, ScopeDims, ScopeFilter, Sgdb, TickvFile, DOCTRINE, DOCTRINE_SCOPE,
};
// v1.1.28 (ADR-0017): vocabulário ÚNICO prosa/JSON — os dois serializadores
// consomem as mesmas tabelas; o `{:?}` do Rust sai do wire de vez (D1/D8).
#[cfg(feature = "file-storage")]
use neural_sgdb::FileStorage;
#[cfg(not(feature = "file-storage"))]
use neural_sgdb::InMemory;
use neural_sgdb::{layer_label, path_label, stable_label, state_label};
use serde_json::{json, Value};

/// Contador monotônico para chaves de `remember` (fix #10: mesma chave ms
/// colide — ms*1000 + seq garante unicidade no mesmo milissegundo).
static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// `NEURAL_SGDB_EMBEDDER` seleciona o host embedder:
/// - `demo` → trigram explícito (ADR-0008; NÃO semântico);
/// - `http` → `HttpEmbedder` contra `NEURAL_SGDB_EMBEDDER_URL=http://host:port`
///   (`POST /embed`); o modelo real roda FORA do crate e pode declarar o
///   `model_id` da era via `NEURAL_SGDB_EMBEDDER_MODEL_ID`;
/// - unset/vazio → nenhum host embedder: `remember` sem `embedding=` grava L3.
fn load_embedder() -> Option<Box<dyn Embedder>> {
    match std::env::var("NEURAL_SGDB_EMBEDDER") {
        Ok(s) if s == "demo" => {
            eprintln!("[neural-sgdb] embedder: demo (trigram hash, EXPLICITO)");
            Some(Box::new(DemoEmbedder))
        }
        // 2026-12-05 (item 2b): embedder HTTP zero-dep. O modelo roda FORA do
        // crate (ADR-0008); aqui so o contrato do trait contra um endpoint.
        Ok(s) if s == "http" => {
            let url = std::env::var("NEURAL_SGDB_EMBEDDER_URL").unwrap_or_default();
            match parse_http_base(&url) {
                Some((host, port)) => {
                    match configured_embedder_model_id("http") {
                        Some(id) => {
                            eprintln!("[neural-sgdb] embedder: http ({url}, model_id={id})")
                        }
                        None => eprintln!(
                            "[neural-sgdb] embedder: http ({url}); model_id ausente \
                             (defina NEURAL_SGDB_EMBEDDER_MODEL_ID ou passe model_id= no remember)"
                        ),
                    }
                    Some(Box::new(HttpEmbedder {
                        host,
                        port,
                        timeout: HTTP_EMBED_TIMEOUT,
                    }))
                }
                None => {
                    eprintln!(
                        "[neural-sgdb] embedder 'http' exige \
                         NEURAL_SGDB_EMBEDDER_URL=http://host:port (recebido '{url}')"
                    );
                    None
                }
            }
        }
        Ok(other) if !other.is_empty() => {
            eprintln!(
                "[neural-sgdb] embedder '{other}' nao implementado (sem host embedder): \
                 use NEURAL_SGDB_EMBEDDER=http + NEURAL_SGDB_EMBEDDER_URL=http://host:port, \
                 NEURAL_SGDB_EMBEDDER=demo (trigram, NAO semantico), ou passe embedding= no payload"
            );
            None
        }
        _ => {
            eprintln!("[neural-sgdb] embedder: none (ADR-0008 lexical-first)");
            None
        }
    }
}

/// `http://host:port` → (host, port). Sem path: o contrato é `POST /embed`.
fn parse_http_base(url: &str) -> Option<(String, u16)> {
    let rest = url.strip_prefix("http://")?;
    let rest = rest.trim_end_matches('/');
    let (host, port) = rest.rsplit_once(':')?;
    if host.is_empty() {
        return None;
    }
    Some((host.to_string(), port.parse().ok()?))
}

/// Timeout de connect/read/write do `HttpEmbedder` (um endpoint morto NÃO
/// pode pendurar o servidor MCP inteiro).
const HTTP_EMBED_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
/// Teto de resposta HTTP: um embedding de 4096 dims em JSON passa de 64 KiB;
/// 1 MiB cobre o contrato com folga e falha ALTO ao exceder (antes o loop
/// parava em 64 KiB e reportava "sem Content-Length").
const HTTP_EMBED_MAX_RESPONSE_BYTES: usize = 1024 * 1024;

/// Embedder via HTTP/1.1 cru (zero-dep, std): `POST /embed {"text": ...}` →
/// `{"embedding": [...]}`. Espelha `examples/embedder_http.rs`; o modelo é
/// externo por contrato (ADR-0008).
struct HttpEmbedder {
    host: String,
    port: u16,
    timeout: std::time::Duration,
}

/// Valor do `Content-Length` (nome do header case-insensitive) do bloco de
/// cabeçalhos HTTP/1.1; `None` se o header não veio.
fn http_content_length(head: &str) -> Option<&str> {
    head.lines().skip(1).find_map(|l| {
        let (name, value) = l.split_once(':')?;
        name.trim()
            .eq_ignore_ascii_case("content-length")
            .then_some(value.trim())
    })
}

/// O buffer já contém cabeçalho + corpo inteiro segundo o `Content-Length`?
/// (para o loop de leitura não esperar o EOF/timeout depois do corpo chegar.)
fn http_response_complete(buf: &[u8]) -> bool {
    let Some(head_end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
        return false;
    };
    let Ok(head) = std::str::from_utf8(&buf[..head_end]) else {
        return false;
    };
    http_content_length(head)
        .and_then(|v| v.parse::<usize>().ok())
        .is_some_and(|len| buf.len().saturating_sub(head_end + 4) >= len)
}

/// Corpo JSON de uma resposta HTTP/1.1 (por `Content-Length`), distinguindo
/// os modos de falha: cabeçalho incompleto, status não-200, `Content-Length`
/// ausente/inválido, corpo truncado ou corpo não-UTF8.
fn http_body_checked(buf: &[u8]) -> Result<&str, &'static str> {
    let head_end = buf
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("HttpEmbedder: resposta HTTP sem cabecalho completo")?;
    let head = std::str::from_utf8(&buf[..head_end])
        .map_err(|_| "HttpEmbedder: cabecalho HTTP invalido")?;
    let mut status_parts = head.lines().next().unwrap_or("").split_whitespace();
    let version_ok = matches!(status_parts.next(), Some("HTTP/1.1" | "HTTP/1.0"));
    if !version_ok || status_parts.next() != Some("200") {
        return Err("HttpEmbedder: endpoint respondeu HTTP nao-200");
    }
    let raw_len = http_content_length(head).ok_or("HttpEmbedder: resposta sem Content-Length")?;
    let len = raw_len
        .parse::<usize>()
        .map_err(|_| "HttpEmbedder: Content-Length invalido")?;
    let body_start = head_end + 4;
    let body_end = body_start
        .checked_add(len)
        .ok_or("HttpEmbedder: Content-Length invalido")?;
    if buf.len() < body_end {
        return Err(
            "HttpEmbedder: resposta HTTP truncada (timeout ou conexao fechada antes do corpo)",
        );
    }
    std::str::from_utf8(&buf[body_start..body_end]).map_err(|_| "HttpEmbedder: corpo HTTP nao-UTF8")
}

impl Embedder for HttpEmbedder {
    fn embed(&self, text: &str) -> Result<Vec<f32>, neural_sgdb::SgdbError> {
        use std::io::{ErrorKind, Read, Write};
        use std::net::{TcpStream, ToSocketAddrs};
        let body = serde_json::json!({ "text": text }).to_string();
        let addrs = (self.host.as_str(), self.port)
            .to_socket_addrs()
            .map_err(|_| neural_sgdb::SgdbError::Storage("http embed resolve"))?;
        let mut connected = None;
        for addr in addrs {
            if let Ok(s) = TcpStream::connect_timeout(&addr, self.timeout) {
                connected = Some(s);
                break;
            }
        }
        // Um endpoint morto NÃO pode pendurar o servidor MCP inteiro: connect
        // (acima), read e write têm timeout; o read para assim que o corpo
        // anunciado por Content-Length chega (não espera o EOF).
        let mut stream = connected.ok_or(neural_sgdb::SgdbError::Storage("http embed connect"))?;
        let _ = stream.set_read_timeout(Some(self.timeout));
        let _ = stream.set_write_timeout(Some(self.timeout));
        let req = format!(
            "POST /embed HTTP/1.1\r\nHost: {}:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            self.host,
            self.port,
            body.len()
        );
        stream
            .write_all(req.as_bytes())
            .map_err(|_| neural_sgdb::SgdbError::Storage("http embed write"))?;
        let _ = stream.flush();
        let _ = stream.shutdown(std::net::Shutdown::Write);
        let mut resp = Vec::new();
        let mut chunk = [0u8; 4096];
        let mut read_err: Option<ErrorKind> = None;
        loop {
            match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    resp.extend_from_slice(&chunk[..n]);
                    if resp.len() > HTTP_EMBED_MAX_RESPONSE_BYTES {
                        return Err(neural_sgdb::SgdbError::Invalid(
                            "HttpEmbedder: resposta excede o limite de 1 MiB",
                        ));
                    }
                    if http_response_complete(&resp) {
                        break;
                    }
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => {
                    read_err = Some(e.kind());
                    break;
                }
            }
        }
        let body_str = match http_body_checked(&resp) {
            Ok(b) => b,
            Err(msg) => {
                let timeout = matches!(read_err, Some(ErrorKind::WouldBlock | ErrorKind::TimedOut));
                return Err(neural_sgdb::SgdbError::Invalid(if timeout {
                    "HttpEmbedder: timeout lendo a resposta do endpoint"
                } else {
                    msg
                }));
            }
        };
        let v: Value = serde_json::from_str(body_str)
            .map_err(|_| neural_sgdb::SgdbError::Invalid("HttpEmbedder: resposta não-JSON"))?;
        let arr = v["embedding"]
            .as_array()
            .ok_or(neural_sgdb::SgdbError::Invalid(
                "HttpEmbedder: sem campo embedding",
            ))?;
        if arr.is_empty() || arr.len() > neural_sgdb::MAX_EMBEDDING_DIM {
            return Err(neural_sgdb::SgdbError::Invalid(
                "HttpEmbedder: dimensionalidade fora do contrato",
            ));
        }
        let mut out = Vec::with_capacity(arr.len());
        for x in arr {
            let f = x.as_f64().ok_or(neural_sgdb::SgdbError::Invalid(
                "HttpEmbedder: embedding não numérico",
            ))? as f32;
            if !f.is_finite() {
                return Err(neural_sgdb::SgdbError::Invalid(
                    "HttpEmbedder: embedding não-finito",
                ));
            }
            out.push(f);
        }
        Ok(out)
    }
}

/// Política do fast-mount do índice (v1.1.29, ADR-0009 §5) — seam de HOST
/// (o core fica livre de env-globals):
/// - `off` (default): `open()` legado, sempre full rebuild.
/// - `auto`: fast-mount quando existir snapshot persistido; o host persiste
///   no `audit_checkpoint` e no encerramento do processo.
/// - `always`: idem auto (o snapshot é opt-in por existência — sem snapshot
///   persistido o open cai para o rebuild de qualquer forma).
///
/// v1.2.0 (d) — §5 completo: `auto` agora é METRICS-GATED. O gatilho de
/// persistência deixa de ser só o checkpoint e passa a considerar o custo
/// medido: `open_rebuild_ms_last` (o que o próximo restart pagaria) e o nº
/// de writes desde o último persist (o quão stale o snapshot ficaria).
/// Regra: persiste quando writes_stale >= MAX(8, open_ms) — com open barato
/// (< 8 ms) não compensa escrever a cada put; com open caro (>= 100 ms)
/// persiste a cada ~100 writes. O core NÃO decide: o host mede e age.
#[derive(Debug, Clone, Copy, PartialEq)]
enum IndexSnapshotPolicy {
    Off,
    Auto,
    Always,
}

/// Limiar de writes stale desde o último persist, em função do custo medido
/// de open (ms). Auto-persist do ADR-0009 §5.
fn idx_snapshot_stale_threshold(open_rebuild_ms: u64) -> u64 {
    8u64.max(open_rebuild_ms)
}

fn load_index_snapshot_policy() -> IndexSnapshotPolicy {
    match std::env::var("NEURAL_SGDB_INDEX_SNAPSHOT").as_deref() {
        Ok("off") => IndexSnapshotPolicy::Off,
        Ok("always") => IndexSnapshotPolicy::Always,
        Ok("auto") => IndexSnapshotPolicy::Auto,
        // 2026-12-05: default AUTO. O fast-mount e' 1.7-2.3x mais rapido no
        // open (medido), e o furo de atualidade esta fechado pelo marcador
        // `sys/idx/snapshot/state`: open grava `dirty`; so um encerramento
        // LIMPO (persist final no EOF) grava `clean`; o mount exige `clean`.
        // Crash/writes nao persistidos => dirty => rebuild completo.
        _ => IndexSnapshotPolicy::Auto,
    }
}

fn has_caller_embedding(payload: &Value) -> bool {
    payload["embedding"]
        .as_array()
        .is_some_and(|a| !a.is_empty())
}

/// Um embedder de host que produz semantica REAL (nao o trigram demo).
/// `demo`/`none`/vazio NAO qualificam: o demo nao e modelo semantico, entao
/// subir o default por causa dele seria mentir (ADR-0008).
fn is_real_embedder(label: &str) -> bool {
    !label.is_empty() && label != "none" && label != "demo"
}

/// Margem de empate do state-first vinda do ambiente (D9):
/// `NEURAL_SGDB_TIE_MARGIN`; ausente ou não numérica = default do core.
fn parse_tie_margin(text: &str) -> Option<u32> {
    text.trim().parse().ok()
}

/// Item 3 (opt-in): `NEURAL_SGDB_SCOPE_FROM_CWD=1` deriva o escopo default do
/// nome da pasta do cwd (`project/<slug>`), SOMENTE quando
/// `NEURAL_SGDB_DEFAULT_SCOPE` esta ausente/vazio. Tool que manda `scope`
/// explicito continua vencendo (`resolve_scope_param`). No broker quem decide
/// o default e' o processo dono (o cwd do peer nao viaja).
fn parse_scope_from_cwd(text: &str) -> bool {
    text.trim() == "1"
}

/// Slug ASCII minusculo da pasta: `[A-Za-z0-9_-]` normaliza para minusculo, o
/// resto vira `-`, trim de `-` nas pontas. `None` se vazio (ex.: raiz).
fn project_scope_from_path(path: &std::path::Path) -> Option<String> {
    let name = path.file_name()?.to_string_lossy();
    let mut slug = String::new();
    for ch in name.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_lowercase() || lower.is_ascii_digit() || lower == '_' || lower == '-' {
            slug.push(lower);
        } else {
            slug.push('-');
        }
    }
    let slug = slug.trim_matches('-');
    if slug.is_empty() {
        None
    } else {
        Some(format!("project/{slug}"))
    }
}

/// Prioridade do escopo default no boot: `NEURAL_SGDB_DEFAULT_SCOPE` nao vazio
/// vence; senao `NEURAL_SGDB_SCOPE_FROM_CWD=1` deriva do cwd; senao nenhum
/// (global).
fn resolve_default_scope(
    default_scope: Option<&str>,
    scope_from_cwd: Option<&str>,
    cwd: Option<&std::path::Path>,
) -> Option<String> {
    if let Some(s) = default_scope.filter(|s| !s.is_empty()) {
        return Some(s.to_string());
    }
    if parse_scope_from_cwd(scope_from_cwd.unwrap_or("")) {
        return cwd.and_then(project_scope_from_path);
    }
    None
}

/// Item 5 (opt-in): `NEURAL_SGDB_MAINTENANCE_MS` = intervalo da manutencao
/// automatica do DONO em ms. Ausente/0/invalido = desligado; < 1000 ms e'
/// elevado a 1000 (env errada nao vira laco quente).
fn parse_maintenance_ms(text: Option<&str>) -> u64 {
    match text.and_then(|t| t.trim().parse::<u64>().ok()) {
        Some(v) if v > 0 => v.max(1_000),
        _ => 0,
    }
}

/// Manutencao automatica do dono (item 5): SO ops leves e nao destrutivas.
/// `expire_old` marca Invalidated (nunca apaga). `decay` fica FORA porque
/// `created_tick`/`last_reinforced` sao ticks logicos e `decay_importance(now)`
/// compara a idade com `half_life_ms` — passar wall-ms marca tudo `Decayed` de
/// uma vez. `expire_ttl`/`gc`/`compact` apagam ou reescrevem — continuam
/// explicitos (host scheduler / `curate`). Roda so no loop do dono, nunca por
/// pedido de peer.
fn run_owner_maintenance(db: &mut Sgdb, now_ms: u64) {
    match db.expire_old(now_ms) {
        Ok(n) if n > 0 => {
            eprintln!("[neural-sgdb] manutencao auto: expire_old invalidou {n} memoria(s)");
        }
        Ok(_) => {}
        Err(e) => eprintln!("[neural-sgdb] manutencao auto: expire_old falhou: {e}"),
    }
}

/// Rotas de vetor citadas na mensagem de erro (P0.1) — antes so citava `demo`,
/// escondendo o host HTTP real (`examples/embedder_http` e o bridge Ollama).
const VECTOR_ROUTES: &str = "passe `embedding` no payload, ou configure um host embedder: \
     NEURAL_SGDB_EMBEDDER=http + NEURAL_SGDB_EMBEDDER_URL=http://host:port (POST /embed), \
     NEURAL_SGDB_EMBEDDER=demo (trigram, NAO semantico), ou `examples/embedder_http` (ADR-0008). \
     Sem vetor o default e lexical (mesmas palavras).";

/// ADR-0008: sem `mode` e sem `embedding=` → lexical. semantic/hybrid exigem
/// vetor do caller ou host embedder explícito.
fn resolve_retrieval_mode(args: &Value, embedder_label: &str) -> Result<String, String> {
    let caller = has_caller_embedding(args);
    // `demo` conta como fonte de vetor para `mode` explicito (mesmo fraco);
    // para o DEFAULT, so um embedder REAL eleva o modo (P0.1).
    let host = !embedder_label.is_empty() && embedder_label != "none";
    match args["mode"].as_str() {
        Some("lexical") => Ok("lexical".into()),
        Some(m @ ("semantic" | "hybrid" | "causal")) => {
            if caller || host {
                Ok(m.into())
            } else {
                Err(format!(
                    "ADR-0008: mode={m} exige um vetor. {VECTOR_ROUTES}"
                ))
            }
        }
        Some(other) => Err(format!("mode desconhecido: {other}")),
        None => Ok(if caller {
            "semantic".into()
        } else if is_real_embedder(embedder_label) {
            "hybrid".into()
        } else {
            "lexical".into()
        }),
    }
}

/// Embedding para um texto: usa o fornecido pelo agente (payload) se
/// presente/validável, senão o embedder ativo do server.
/// Vetor do PROPRIO chamador (payload `embedding`): unico aceito na escrita
/// operacional (a camada e declarada, entao o vetor tambem e). Parse unico —
/// `embed_for` usa o mesmo, para o contrato de erro nao divergir entre "vetor
/// do agente" e "vetor do agente com fallback do host".
fn caller_embedding(params: &Value) -> Result<Option<Vec<f32>>, String> {
    let Some(arr) = params["embedding"].as_array() else {
        return Ok(None);
    };
    if arr.is_empty() || arr.len() > neural_sgdb::MAX_EMBEDDING_DIM {
        return Err(format!(
            "parametro 'embedding' deve ter 1..={} dimensoes",
            neural_sgdb::MAX_EMBEDDING_DIM
        ));
    }
    let v: Vec<f32> = arr
        .iter()
        .filter_map(|x| x.as_f64().map(|f| f as f32))
        .collect();
    if v.len() != arr.len() {
        return Err("parametro 'embedding' deve conter apenas numeros".into());
    }
    Ok(Some(v))
}

fn embed_for(host: Option<&dyn Embedder>, text: &str, payload: &Value) -> Result<Vec<f32>, String> {
    if let Some(v) = caller_embedding(payload)? {
        return Ok(v);
    }
    match host {
        Some(e) => e.embed(text).map_err(|e| format!("embedding falhou: {e}")),
        None => Err(
            "ADR-0008: sem `embedding` e sem NEURAL_SGDB_EMBEDDER=demo — use mode=lexical \
             ou passe o vetor."
                .into(),
        ),
    }
}

/// Resultado de `remember_one` (v1.5.9): escrita normal OU recusa condicional.
///
/// `Conflict` e um resultado LEGITIMO (corrida perdida), nao erro: por isso
/// ele nao vira `isError` nem conta como falha no batch.
enum RememberOneResult {
    /// `out` boxado pelo mesmo motivo de `ConditionalWrite` (large_enum_variant).
    Written {
        out: Box<neural_sgdb::RememberOutcome>,
        semantic: bool,
    },
    Conflict {
        current_version: Option<String>,
    },
}

/// v1.2.0 (a): write de UMA memoria a partir de params JSON - a MESMA logica
/// do handler single, fatorada para o batch (`memories[]`) reusar sem
/// duplicacao. Devolve o `RememberOutput` + se o path foi semantico.
/// Relogio do host em ms (o core nunca le o relogio do sistema).
fn host_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// v1.7.0 (EXPERIMENTAL): aplica `attention*` aos params de `remember`. A
/// classe vem da CONSEQUENCIA para a proxima acao (nao da importancia do
/// tema); sem `attention` nao marca nada — e `ttl_ms`/`reason` sem classe sao
/// erro, nao silencio (anunciado == servido).
fn apply_attention_from_params(
    db: &mut Sgdb,
    params: &Value,
    out: &neural_sgdb::RememberOutcome,
) -> Result<(), String> {
    let Some(class_s) = params["attention"].as_str() else {
        if params["attention_ttl_ms"].is_number() || params["attention_reason"].is_string() {
            return Err("attention_ttl_ms/attention_reason exigem attention=<classe>".into());
        }
        return Ok(());
    };
    let class = neural_sgdb::AttentionClass::from_label(class_s)
        .ok_or_else(|| format!("attention invalido (critical|urgent|verify|watch): {class_s}"))?;
    let now = host_now();
    let due_at = match params["attention_ttl_ms"].as_u64() {
        Some(0) => 0,
        Some(t) => now.saturating_add(t),
        None => match class.default_ttl_ms() {
            0 => 0,
            d => now.saturating_add(d),
        },
    };
    let reason = params["attention_reason"].as_str().unwrap_or("");
    db.set_attention(&out.storage_key, class, due_at, reason)
        .map_err(mcp_actionable_error)?;
    Ok(())
}

fn remember_one(
    db: &mut Sgdb,
    params: &Value,
    host: Option<&dyn Embedder>,
    host_model_id: Option<&str>,
) -> Result<RememberOneResult, String> {
    let text = params["text"].as_str().unwrap_or("");
    // v1.2.0 (fork/merge): key EXPLÍCITA opt-in — o host nomeia a memória
    // (ex.: prefixo do sandbox run p/ promote_run). Default segue gerando.
    let key = params["key"].as_str().map(String::from).unwrap_or_else(|| {
        format!("mcp/{:06}", {
            let ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0);
            let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            ms * 1000 + seq as u128
        })
    });
    let entities: Vec<&str> = params["entities"]
        .as_array()
        .map(|a| a.iter().filter_map(|e| e.as_str()).collect())
        .unwrap_or_default();
    let scope_explicit = params["scope"].as_str();
    let scope_resolved = db.resolve_scope_param(scope_explicit);
    let opts = neural_sgdb::RememberOptions {
        scope: Some(scope_resolved.as_str()),
        entities: &entities,
        content_type: params["type"].as_str(),
        scope_dims: neural_sgdb::ScopeDims::from_args(
            params["scope_user"].as_str(),
            params["scope_agent"].as_str(),
            params["scope_app"].as_str(),
            params["scope_run"].as_str(),
        ),
        model_id: params["model_id"].as_str().or(host_model_id),
        // ISSUE 12 (v1.4.4): o opt-in chega ao wire. Antes era `false` fixo —
        // a feature existia na lib e era invisível para quem lê o schema.
        index_key: params["index_key"].as_bool().unwrap_or(false),
    };
    // v1.6.0 (issue #2): o parse do CAS sobe para ANTES do early-return do
    // caminho operacional (`author=system`). Antes ele era lido so depois do
    // return e a escrita operacional (traces/tasks) ignorava a condicao:
    // duplicata silenciosa.
    let expect_version = params["expect_version"].as_str();
    let create_only = params["create_only"].as_bool().unwrap_or(false);
    if create_only && expect_version.is_some() {
        return Err(
            "create_only e expect_version sao exclusivos: criar novo OU casar a versao corrente"
                .into(),
        );
    }
    // v1.4.4 — ISSUE 2 do relatório do consumidor: escrita OPERACIONAL.
    // Dado de SISTEMA próprio do host (`sys/`, `hw/`, config): indexa nos
    // derivados mas NÃO ticka o relógio nem promove o watermark — escrever
    // `hw/cpu/avx2` duas vezes no boot não cria DUAS autorias causais.
    // `layer` é obrigatória aqui e RECUSADA com `author=agent`: memória
    // cognitiva tem a camada decidida pelo tipo (ADR-0008), dado de sistema
    // não tem tipo inferido. Anunciado == servido.
    let author = params["author"].as_str().unwrap_or("agent");
    if !matches!(author, "agent" | "system") {
        return Err("author invalido (validos: agent, system)".into());
    }
    if author == "agent" && params["layer"].as_str().is_some() {
        return Err(
            "layer= so vale com author=system: memoria cognitiva tem camada decidida \
             pelo tipo (ADR-0008)"
                .into(),
        );
    }
    if author == "system" {
        let layer =
            match params["layer"].as_str() {
                None => return Err(
                    "author=system exige layer= (L0..L7): dado de sistema nao tem tipo inferido"
                        .into(),
                ),
                Some(l) => neural_sgdb::MemoryLayer::from_label(l)
                    .ok_or_else(|| format!("layer invalido (use L0..L7 ou L4Semantic): {l}"))?,
            };
        // v1.5.0: o caminho operacional tem UM dono (o core). Antes o handler
        // montava o doc, SOBRESCREVIA `payload` com os f32 (o texto de um
        // L4/L5 morria ali) e ignorava scope/entities/type/index_key — e o
        // outcome ainda ECOAVA o `type` pedido, como se tivesse sido gravado.
        // O core agora: grava o texto no companion `/L2/` do primário vetorial,
        // aplica os metadados pela `finish_remember` e devolve o que GRAVOU.
        let emb = caller_embedding(params)?;
        let semantic = matches!(
            layer,
            neural_sgdb::MemoryLayer::L4Semantic | neural_sgdb::MemoryLayer::L5Procedural
        );
        // CAS no caminho operacional: compara a versao da storage key EXATA
        // da camada (nao `resolve_known_key`: a mesma key crua pode existir
        // em outra camada). `Conflict` e resultado legitimo, nao erro.
        if expect_version.is_some() || create_only {
            let sk = format!("md/{}/{}", layer.as_str(), key);
            let current = db
                .meta(&sk)
                .map_err(mcp_actionable_error)?
                .map(|m| m.version_id);
            if create_only && current.is_some() {
                return Ok(RememberOneResult::Conflict {
                    current_version: current,
                });
            }
            if let Some(exp) = expect_version {
                if current.as_deref() != Some(exp) {
                    return Ok(RememberOneResult::Conflict {
                        current_version: current,
                    });
                }
            }
        }
        let out = db
            .remember_operational(layer, &key, text, emb.as_deref(), opts)
            .map_err(mcp_actionable_error)?;
        apply_attention_from_params(db, params, &out)?;
        return Ok(RememberOneResult::Written {
            out: Box::new(out),
            semantic,
        });
    }
    let semantic = has_caller_embedding(params) || host.is_some();
    // v1.5.9: escrita CONDICIONAL (CAS otimista). Recusa em voz alta fora do
    // caminho textual: no L4 a versao depende do embedding do host, entao
    // "casar a versao" ali exigiria versionar tambem o vetor.
    if expect_version.is_some() || create_only {
        if semantic {
            return Err(
                "escrita condicional (expect_version/create_only) so no caminho textual:                  remova o embedding (L4 dependera do vetor do host)"
                    .into(),
            );
        }
        return match db.remember_text_if_match(&key, text, expect_version, create_only, opts) {
            Ok(neural_sgdb::ConditionalWrite::Written(out)) => {
                apply_attention_from_params(db, params, &out)?;
                Ok(RememberOneResult::Written {
                    out,
                    semantic: false,
                })
            }
            Ok(neural_sgdb::ConditionalWrite::Conflict { current_version }) => {
                Ok(RememberOneResult::Conflict { current_version })
            }
            Err(e) => Err(mcp_actionable_error(e)),
        };
    }
    let written = if semantic {
        let emb = embed_for(host, text, params)?;
        db.remember_semantic_with(&key, text, &emb, opts)
    } else {
        db.remember_text_with(&key, text, opts)
    };
    let out = written.map_err(mcp_actionable_error)?;
    apply_attention_from_params(db, params, &out)?;
    Ok(RememberOneResult::Written {
        out: Box::new(out),
        semantic,
    })
}

/// #8 — parse do URI de resource `memory://{layer}/{key}` (ex: memory://L2/ts/0000).
fn parse_resource_uri(uri: &str) -> Option<(neural_sgdb::MemoryLayer, String)> {
    let rest = uri.strip_prefix("memory://")?;
    let (layer, key) = rest.split_once('/')?;
    let layer = match layer {
        "L0" => neural_sgdb::MemoryLayer::L0Sensory,
        "L1" => neural_sgdb::MemoryLayer::L1Working,
        "L2" => neural_sgdb::MemoryLayer::L2EpisodicShort,
        "L3" => neural_sgdb::MemoryLayer::L3EpisodicLong,
        "L4" => neural_sgdb::MemoryLayer::L4Semantic,
        "L5" => neural_sgdb::MemoryLayer::L5Procedural,
        "L6" => neural_sgdb::MemoryLayer::L6Reserved,
        "L7" => neural_sgdb::MemoryLayer::L7Identity,
        _ => return None,
    };
    Some((layer, String::from(key)))
}

/// #8 — paginação com cursor opaco (offset). Retorna (página, nextCursor).
/// `size` vem do JSON-RPC (entrada externa hostil): clampar impede DoS por
/// alocação gigante; `saturating_add` impede overflow de `off + size`.
fn paginate<T: Clone>(items: &[T], cursor: Option<&str>, size: usize) -> (Vec<T>, Option<String>) {
    const MAX_PAGE_SIZE: usize = 1000;
    let size = size.min(MAX_PAGE_SIZE);
    let off = cursor
        .and_then(|c| c.parse::<usize>().ok())
        .unwrap_or(0)
        .min(items.len());
    let end = off.saturating_add(size).min(items.len());
    let page = items[off..end].to_vec();
    let next = if end < items.len() {
        Some((end as u32).to_string())
    } else {
        None
    };
    (page, next)
}

thread_local! {
    /// AUD-W2-05: pares (campo, valor efetivo) do pedido CORRENTE. `send`
    /// injeta em `structuredContent` — o cliente vê que o pedido foi aparado.
    /// Um único ponto de injeção cobre todo handler (inclusive os que montam o
    /// resultado à mão) sem repetir a lógica 20 vezes.
    static CLAMP_NOTES: std::cell::RefCell<Vec<(&'static str, u64)>> =
        const { std::cell::RefCell::new(Vec::new()) };
    /// MCP 2026-07-28 (moderno): o pedido CORRENTE declarou a revisao moderna.
    /// `send` injeta `resultType: "complete"` (o discriminador do resultado
    /// nessa revisao). Um ponto de injeção cobre todos os handlers.
    static MODERN_REQ: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Peer do broker que fez o pedido CORRENTE (None = stdin do dono).
    /// `send` roteia a resposta de volta para o peer; nunca para o stdout do dono.
    static CURRENT_PEER: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// AUD-W2-05: clampa, NO PEDIDO, os campos que viram tamanho de trabalho.
///
/// Reescrever `params.arguments` antes do dispatch significa que TODO handler
/// (e o core) já vê o valor efetivo — não existe caminho que leia o valor cru.
/// Devolve quantos campos foram aparados.
fn clamp_request(msg: &mut Value) -> usize {
    CLAMP_NOTES.with(|c| c.borrow_mut().clear());
    let mut n = 0usize;
    fn clamp_obj(obj: &mut serde_json::Map<String, Value>, n: &mut usize) {
        for key in ["k", "limit", "pageSize", "max"] {
            let Some(v) = obj.get_mut(key) else { continue };
            let Some(x) = v.as_u64() else { continue };
            if x > MCP_MAX_K as u64 {
                *v = json!(MCP_MAX_K);
                CLAMP_NOTES.with(|c| c.borrow_mut().push((key, MCP_MAX_K as u64)));
                *n += 1;
            }
        }
    }
    if let Some(params) = msg.get_mut("params").and_then(|p| p.as_object_mut()) {
        if let Some(args) = params.get_mut("arguments").and_then(|a| a.as_object_mut()) {
            clamp_obj(args, &mut n);
        }
        // `resources/list` pagina por `params.pageSize` (sem `arguments`).
        clamp_obj(params, &mut n);
    }
    n
}

// Compartilhamento entre instancias no MESMO DB (broker local).
//
// O storage impoe UM writer por arquivo (`<db>.lock`). Numa IDE que abre um
// `mcp_server` por agente/sessao, a 2a instancia morria com `AlreadyLocked`.
// Agora o dono do lock sobe um endpoint TCP loopback (token aleatorio em
// `<db>.broker`) e as instancias seguintes viram PROXY do mesmo writer:
// mesmo banco, mesma memoria, um so processo escreve. O dono continua vivo
// enquanto houver clientes compartilhados (fechar a aba/agente que o
// iniciou nao derruba os outros).

/// Entrada unica do loop principal: stdin (esta instancia) ou linha vinda de
/// um peer do broker local.
enum Inbound {
    Stdin(LineIn),
    BrokerLine { peer: u64, line: LineIn },
    PeerClosed,
}

static BROKER_PEERS: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<u64, std::net::TcpStream>>,
> = std::sync::OnceLock::new();
static ACTIVE_BROKER_PEERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Teto de peers simultaneos do broker (uma thread por conexao).
/// Recusa acima do teto sem responder `OK` (fail-closed; o proxy
/// tenta de novo e o erro final aponta `--doctor`).
const MAX_BROKER_PEERS: usize = 32;

fn broker_peers() -> &'static std::sync::Mutex<std::collections::HashMap<u64, std::net::TcpStream>>
{
    BROKER_PEERS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// `<db>.broker` — side-file do dono do lock com porta/token do broker.
fn broker_path_for(db: &str) -> std::path::PathBuf {
    let p = std::path::Path::new(db);
    let name = p
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    p.with_file_name(format!("{name}.broker"))
}

fn broker_token() -> String {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id() as u128;
    let addr = &t as *const u128 as usize as u128;
    let mut x = t ^ (pid << 32) ^ (addr << 7) ^ 0x9e37_79b9_7f4a_7c15;
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    x = x.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    x ^= x >> 33;
    format!("{x:016x}{:016x}", t as u64)
}

/// Estado publicado no `<db>.broker`: o campo `peers` (conexoes ativas
/// deste broker) e' atualizado a cada admissao/saida de peer para o
/// `--doctor` mostrar quem esta compartilhando o writer. O token continua so
/// no arquivo (nunca e' impresso). Escrita atomica temp+rename protegida por
/// mutex.
struct BrokerState {
    path: std::path::PathBuf,
    info: Value,
    publish_lock: std::sync::Mutex<()>,
    peers: std::sync::atomic::AtomicUsize,
    active: std::sync::atomic::AtomicBool,
}

impl BrokerState {
    fn publish(&self) {
        let _guard = self.publish_lock.lock().ok();
        // Guard ja removeu o `.broker` (shutdown): peer atrasado nao ressuscita.
        if !self.active.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let mut info = self.info.clone();
        info["peers"] = json!(self.peers.load(std::sync::atomic::Ordering::SeqCst));
        let file_name = self
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let tmp = self
            .path
            .with_file_name(format!("{file_name}.tmp-{}-peers", std::process::id()));
        if std::fs::write(&tmp, info.to_string()).is_err() {
            return;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        let _ = std::fs::remove_file(&self.path);
        if std::fs::rename(&tmp, &self.path).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

/// Guarda do endpoint: remove `<db>.broker` no shutdown normal e desliga a
/// publicacao de `peers` (peer atrasado nao pode ressuscitar o arquivo).
struct BrokerGuard {
    state: std::sync::Arc<BrokerState>,
}
impl Drop for BrokerGuard {
    fn drop(&mut self) {
        let _guard = self.state.publish_lock.lock().ok();
        self.state
            .active
            .store(false, std::sync::atomic::Ordering::SeqCst);
        let _ = std::fs::remove_file(&self.state.path);
    }
}

fn start_broker(db_path: &str, tx: std::sync::mpsc::Sender<Inbound>) -> Option<BrokerGuard> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).ok()?;
    let port = listener.local_addr().ok()?.port();
    let token = broker_token();
    let path = broker_path_for(db_path);
    let info = json!({
        "pid": std::process::id(),
        "port": port,
        "token": token,
        "mcp_contract": MCP_CONTRACT_VERSION,
        "version": env!("CARGO_PKG_VERSION"),
        "peers": 0,
    });
    let file_name = std::path::Path::new(db_path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = std::path::Path::new(db_path)
        .with_file_name(format!("{file_name}.broker.tmp-{}", std::process::id()));
    std::fs::write(&tmp, info.to_string()).ok()?;
    // O `.broker` carrega o token: dono leitura restrita no Unix (no
    // Windows o arquivo herda o ACL do perfil do usuario).
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    // rename no Windows nao sobrescreve: remove um .broker stale antes.
    let _ = std::fs::remove_file(&path);
    if std::fs::rename(&tmp, &path).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return None;
    }
    let state = std::sync::Arc::new(BrokerState {
        path: path.clone(),
        info: info.clone(),
        publish_lock: std::sync::Mutex::new(()),
        peers: std::sync::atomic::AtomicUsize::new(0),
        active: std::sync::atomic::AtomicBool::new(true),
    });
    let thread_state = std::sync::Arc::clone(&state);
    let token_thread = token.clone();
    std::thread::spawn(move || {
        let next_peer = std::sync::atomic::AtomicU64::new(1);
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            let peer = next_peer.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let tx = tx.clone();
            let token = token_thread.clone();
            let state = std::sync::Arc::clone(&thread_state);
            std::thread::spawn(move || handle_broker_peer(stream, &token, peer, tx, state));
        }
    });
    eprintln!(
        "[neural-sgdb] broker local publicado em {} (porta {port})",
        path.display()
    );
    Some(BrokerGuard { state })
}

/// Admissao de peer: `active < MAX_BROKER_PEERS` (funcao pura testavel).
fn broker_peer_admitted(active: usize) -> bool {
    active < MAX_BROKER_PEERS
}

/// Vaga de peer reservada ANTES do handshake (o custo e' uma thread
/// por conexao); o Drop devolve a vaga (global e do broker) em qualquer saida
/// e republica `peers` no `<db>.broker` para o `--doctor`.
struct BrokerPeerSlot {
    state: std::sync::Arc<BrokerState>,
}
impl Drop for BrokerPeerSlot {
    fn drop(&mut self) {
        ACTIVE_BROKER_PEERS.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        self.state
            .peers
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        self.state.publish();
    }
}

fn try_admit_peer(state: &std::sync::Arc<BrokerState>) -> Option<BrokerPeerSlot> {
    let mut cur = ACTIVE_BROKER_PEERS.load(std::sync::atomic::Ordering::SeqCst);
    loop {
        if !broker_peer_admitted(cur) {
            return None;
        }
        match ACTIVE_BROKER_PEERS.compare_exchange_weak(
            cur,
            cur + 1,
            std::sync::atomic::Ordering::SeqCst,
            std::sync::atomic::Ordering::SeqCst,
        ) {
            Ok(_) => {
                state
                    .peers
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                state.publish();
                return Some(BrokerPeerSlot {
                    state: std::sync::Arc::clone(state),
                });
            }
            Err(x) => cur = x,
        }
    }
}

fn handle_broker_peer(
    stream: std::net::TcpStream,
    token: &str,
    peer: u64,
    tx: std::sync::mpsc::Sender<Inbound>,
    state: std::sync::Arc<BrokerState>,
) {
    let Some(slot) = try_admit_peer(&state) else {
        eprintln!(
            "[neural-sgdb] broker recusou peer {peer}: teto de {MAX_BROKER_PEERS} peers atingido"
        );
        return;
    };
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(30)));
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    // Handshake: primeira linha e' "AUTH <token>" (texto, fora do JSON-RPC).
    let mut auth = String::new();
    let ok = (&mut reader)
        .take(512)
        .read_line(&mut auth)
        .map(|_| auth.trim_end_matches(['\r', '\n']) == format!("AUTH {token}"))
        .unwrap_or(false);
    if !ok {
        return;
    }
    let _ = reader.get_ref().set_read_timeout(None);
    if writer
        .write_all(b"OK\n")
        .and_then(|()| writer.flush())
        .is_err()
    {
        return;
    }
    if let Ok(mut map) = broker_peers().lock() {
        map.insert(peer, writer);
    } else {
        return;
    }
    loop {
        match read_limited_line(&mut reader) {
            Ok(LineIn::Eof) => break,
            Ok(line) => {
                if tx.send(Inbound::BrokerLine { peer, line }).is_err() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    if let Ok(mut map) = broker_peers().lock() {
        map.remove(&peer);
    }
    // A vaga tem de cair ANTES do aviso: o dono so encerra quando ve
    // PeerClosed com ACTIVE_BROKER_PEERS == 0.
    drop(slot);
    let _ = tx.send(Inbound::PeerClosed);
}

fn db_path_from_env() -> String {
    std::env::var("NEURAL_SGDB_DB").unwrap_or_else(|_| "sgdb_memory.db".into())
}

/// `--doctor` / `--status`: diagnostico do compartilhamento local do DB
/// SEM abrir o DB (nao disputa o lock nem escreve). Le `<db>.broker`, testa o
/// endpoint (TCP + `AUTH`) e imprime o estado. O token NUNCA e' impresso.
/// Exit 0 = saudavel (broker ativo, ou nada publicado); 1 = `.broker`
/// invalido/stale (endpoint nao respondeu).
fn broker_doctor(db_path: &str) -> i32 {
    let path = broker_path_for(db_path);
    let db_exists = std::path::Path::new(db_path).exists();
    println!("neural-sgdb doctor");
    println!(
        "  binario: {} (MCP contract {}, {} tools)",
        env!("CARGO_PKG_VERSION"),
        MCP_CONTRACT_VERSION,
        LISTED_TOOLS.len()
    );
    println!(
        "  db: {db_path}{}",
        if db_exists {
            ""
        } else {
            " (ausente; o proximo MCP cria)"
        }
    );
    let raw = match std::fs::read_to_string(&path) {
        Ok(r) => r,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            println!(
                "  broker: nao publicado ({}) — o proximo MCP abre o DB direto",
                path.display()
            );
            return 0;
        }
        Err(e) => {
            println!("  broker: ERRO ao ler {}: {e}", path.display());
            return 1;
        }
    };
    let v: Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(e) => {
            println!("  broker: ERRO — {} invalido: {e}", path.display());
            return 1;
        }
    };
    let pid = v["pid"].as_u64();
    let port = v["port"].as_u64().and_then(|p| u16::try_from(p).ok());
    let token = v["token"].as_str();
    let contract = v["mcp_contract"].as_str().unwrap_or("?");
    let version = v["version"].as_str().unwrap_or("?");
    let peers = v["peers"].as_u64();
    println!(
        "  broker: {} (pid {}, porta {}, peers {}, versao {version}, contrato {contract})",
        path.display(),
        pid.map(|p| p.to_string()).unwrap_or_else(|| "?".into()),
        port.map(|p| p.to_string()).unwrap_or_else(|| "?".into()),
        peers.map(|p| p.to_string()).unwrap_or_else(|| "?".into()),
    );
    if contract != MCP_CONTRACT_VERSION {
        println!(
            "  aviso: contrato do broker ({contract}) difere do binario local ({MCP_CONTRACT_VERSION})"
        );
    }
    let (Some(port), Some(token)) = (port, token) else {
        println!("  estado: PROBLEMA — .broker sem port/token; reinicie o MCP/IDE");
        return 1;
    };
    match broker_probe(port, token) {
        Ok(()) => {
            println!(
                "  estado: OK — broker ativo (handshake autenticado); novas instancias compartilham o writer"
            );
            0
        }
        Err(e) => {
            println!(
                "  estado: PROBLEMA — .broker STALE (endpoint nao respondeu: {e}); reinicie o MCP/IDE"
            );
            1
        }
    }
}

fn broker_probe(port: u16, token: &str) -> std::io::Result<()> {
    use std::io::{BufRead as _, Write as _};
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let stream =
        std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(500))?;
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
    let mut writer = stream.try_clone()?;
    writeln!(writer, "AUTH {token}")?;
    writer.flush()?;
    let mut reader = std::io::BufReader::new(stream);
    let mut ack = String::new();
    let n = reader.read_line(&mut ack)?;
    if n == 0 || ack.trim_end_matches(['\r', '\n']) != "OK" {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "handshake recusado",
        ));
    }
    Ok(())
}

#[cfg(feature = "file-storage")]
fn open_or_share<T>(res: Result<T, neural_sgdb::SgdbError>, db_path: &str) -> T {
    match res {
        Ok(v) => v,
        Err(neural_sgdb::SgdbError::AlreadyLocked) => run_as_broker_proxy(db_path),
        Err(e) => {
            eprintln!("[neural-sgdb] erro ao abrir {db_path}: {e}");
            std::process::exit(1);
        }
    }
}

/// Le `<db>.broker`, valida o contrato local e faz TCP+AUTH no dono.
/// Devolve o socket autenticado (pronto para JSON-RPC) ou erro acionavel.
/// Usado no boot (20×100 ms) e na reconexao depois de queda do dono.
#[cfg(feature = "file-storage")]
fn connect_and_auth_owner(path: &std::path::Path) -> Result<std::net::TcpStream, String> {
    let raw = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let v: Value =
        serde_json::from_str(&raw).map_err(|e| format!("{} invalido: {e}", path.display()))?;
    let port = v["port"].as_u64().and_then(|p| u16::try_from(p).ok());
    let token = v["token"].as_str();
    let (Some(port), Some(token)) = (port, token) else {
        return Err(format!("{} sem port/token", path.display()));
    };
    let remote_contract = v["mcp_contract"].as_str();
    if remote_contract != Some(MCP_CONTRACT_VERSION) {
        return Err(format!(
            "contrato do broker ({}) difere do binario local ({MCP_CONTRACT_VERSION}); alinhe os binarios reiniciando o MCP/IDE",
            remote_contract.unwrap_or("<ausente>")
        ));
    }
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let stream = std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(500))
        .map_err(|e| format!("broker {addr}: {e}"))?;
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
    let mut writer = stream
        .try_clone()
        .map_err(|e| format!("broker {addr}: {e}"))?;
    writeln!(writer, "AUTH {token}")
        .and_then(|()| writer.flush())
        .map_err(|e| format!("broker {addr}: {e}"))?;
    let mut reader = BufReader::new(
        stream
            .try_clone()
            .map_err(|e| format!("broker {addr}: {e}"))?,
    );
    let mut ack = String::new();
    let n = reader
        .read_line(&mut ack)
        .map_err(|e| format!("broker {addr}: {e}"))?;
    if n == 0 || ack.trim_end_matches(['\r', '\n']) != "OK" {
        return Err(format!(
            "broker {addr}: handshake recusado (token/versao divergente?)"
        ));
    }
    let _ = stream.set_read_timeout(None);
    Ok(stream)
}

#[cfg(feature = "file-storage")]
enum ProxyInput {
    Bytes(Vec<u8>),
    Eof,
}

#[cfg(feature = "file-storage")]
enum SessionEnd {
    StdinClosed,
    OwnerLost(String),
}

/// Le stdin UMA vez e enfileira chunks: a fila sobrevive a reconexoes do
/// broker (o que o host enviar durante a queda nao se perde na leitura).
#[cfg(feature = "file-storage")]
fn spawn_proxy_stdin() -> std::sync::mpsc::Receiver<ProxyInput> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let stdin = io::stdin();
        let mut input = stdin.lock();
        let mut buf = [0u8; 8192];
        loop {
            match input.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if tx.send(ProxyInput::Bytes(buf[..n].to_vec())).is_err() {
                        return;
                    }
                }
                Err(_) => break,
            }
        }
        let _ = tx.send(ProxyInput::Eof);
    });
    rx
}

/// Uma sessao proxy sobre um socket ja autenticado: thread le respostas do
/// dono -> stdout; loop principal le o stdin enfileirado -> dono. Termina
/// quando o stdin fecha ou quando o dono cai (cai a conexao).
#[cfg(feature = "file-storage")]
fn proxy_session(
    stream: std::net::TcpStream,
    stdin_rx: &std::sync::mpsc::Receiver<ProxyInput>,
    stdin_eof: &mut bool,
) -> SessionEnd {
    let Ok(mut owner_writer) = stream.try_clone() else {
        return SessionEnd::OwnerLost("clone do socket falhou".into());
    };
    let Ok(reader_stream) = stream.try_clone() else {
        return SessionEnd::OwnerLost("clone do socket falhou".into());
    };
    let mut reader = BufReader::new(reader_stream);
    let (disc_tx, disc_rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        let mut out = io::stdout().lock();
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) => {
                    let _ = disc_tx.send("dono encerrou a conexao".into());
                    return;
                }
                Ok(_) => {
                    if out
                        .write_all(line.as_bytes())
                        .and_then(|()| out.flush())
                        .is_err()
                    {
                        let _ = disc_tx.send("stdout fechado".into());
                        return;
                    }
                }
                Err(e) => {
                    let _ = disc_tx.send(format!("leitura do broker: {e}"));
                    return;
                }
            }
        }
    });
    loop {
        if let Ok(reason) = disc_rx.try_recv() {
            return if *stdin_eof {
                SessionEnd::StdinClosed
            } else {
                SessionEnd::OwnerLost(reason)
            };
        }
        match stdin_rx.recv_timeout(std::time::Duration::from_millis(100)) {
            Ok(ProxyInput::Bytes(bytes)) => {
                if let Err(e) = owner_writer
                    .write_all(&bytes)
                    .and_then(|()| owner_writer.flush())
                {
                    return if *stdin_eof {
                        SessionEnd::StdinClosed
                    } else {
                        SessionEnd::OwnerLost(format!("escrita no broker: {e}"))
                    };
                }
            }
            Ok(ProxyInput::Eof) => {
                *stdin_eof = true;
                let _ = owner_writer.shutdown(std::net::Shutdown::Write);
                let _ = disc_rx.recv_timeout(std::time::Duration::from_secs(30));
                return SessionEnd::StdinClosed;
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                *stdin_eof = true;
                let _ = owner_writer.shutdown(std::net::Shutdown::Write);
                let _ = disc_rx.recv_timeout(std::time::Duration::from_secs(30));
                return SessionEnd::StdinClosed;
            }
        }
    }
}

/// Outra instancia ja e' dona do DB: vira proxy stdio <-> broker local.
/// Boot: ate 20×100 ms para achar/bater o handshake no dono. Se o dono cair
/// com a sessao aberta, tenta reconectar por ate ~30 s (60×500 ms) a um
/// broker publicado para o mesmo DB (o dono pode ter subido de novo); o que
/// ja estava na fila do stdin segue; requisicoes em voo na queda se perdem.
/// Sem dono vivo, sai com exit 1 e aponta `--doctor`.
#[cfg(feature = "file-storage")]
fn run_as_broker_proxy(db_path: &str) -> ! {
    const BOOT_ATTEMPTS: u32 = 20;
    const RECONNECT_ATTEMPTS: u32 = 60;
    const RECONNECT_MS: u64 = 500;
    let path = broker_path_for(db_path);
    let stdin_rx = spawn_proxy_stdin();
    let mut stdin_eof = false;
    let mut last = String::new();
    let mut boot_stream = None;
    for attempt in 0..BOOT_ATTEMPTS {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        match connect_and_auth_owner(&path) {
            Ok(stream) => {
                boot_stream = Some(stream);
                break;
            }
            Err(e) => last = e,
        }
    }
    let Some(mut stream) = boot_stream else {
        eprintln!(
            "[neural-sgdb] banco {db_path} esta em uso por outro processo e nao deu para \
             compartilhar ({last}). Reinicie o MCP/IDE para reconectar. \
             Diagnostico: mcp_server --doctor (NEURAL_SGDB_DB={db_path})."
        );
        std::process::exit(1);
    };
    eprintln!(
        "[neural-sgdb] DB em uso por outra instancia: compartilhando o writer via broker local"
    );
    loop {
        match proxy_session(stream, &stdin_rx, &mut stdin_eof) {
            SessionEnd::StdinClosed => std::process::exit(0),
            SessionEnd::OwnerLost(reason) => {
                if stdin_eof {
                    std::process::exit(0);
                }
                last = reason;
            }
        }
        eprintln!(
            "[neural-sgdb] broker caiu ({last}); tentando reconectar (ate {RECONNECT_ATTEMPTS}×{RECONNECT_MS} ms)..."
        );
        let mut reconnected = None;
        for attempt in 0..RECONNECT_ATTEMPTS {
            if attempt > 0 {
                std::thread::sleep(std::time::Duration::from_millis(RECONNECT_MS));
            }
            match connect_and_auth_owner(&path) {
                Ok(s) => {
                    reconnected = Some(s);
                    break;
                }
                Err(e) => last = e,
            }
        }
        let Some(s) = reconnected else {
            eprintln!(
                "[neural-sgdb] nao foi possivel reconectar ao broker de {db_path} ({last}). \
                 Reinicie o MCP/IDE. Diagnostico: mcp_server --doctor (NEURAL_SGDB_DB={db_path})."
            );
            std::process::exit(1);
        };
        eprintln!(
            "[neural-sgdb] broker reconectado apos queda; requisicoes em voo durante a queda foram perdidas"
        );
        stream = s;
    }
}

fn send(msg: &Value) {
    // AUD-W2-05: o eco do clamp entra no `structuredContent` do resultado.
    let echo = CLAMP_NOTES.with(|c| !c.borrow().is_empty());
    let modern = MODERN_REQ.with(|c| c.get());
    let has_structured = msg
        .get("result")
        .and_then(|r| r.get("structuredContent"))
        .map(|s| s.is_object())
        .unwrap_or(false);
    let needs_result_type = modern
        && msg
            .get("result")
            .and_then(|r| r.as_object())
            .is_some_and(|r| !r.contains_key("resultType"));
    let owned;
    let msg = if (echo && has_structured) || needs_result_type {
        owned = {
            let mut m = msg.clone();
            if let Some(res) = m.get_mut("result").and_then(|r| r.as_object_mut()) {
                // MCP 2026-07-28: discriminador do resultado.
                res.entry("resultType").or_insert(json!("complete"));
                if echo && res.get("structuredContent").is_some_and(|s| s.is_object()) {
                    let notes: Vec<(&'static str, u64)> = CLAMP_NOTES.with(|c| c.borrow().clone());
                    if let Some(sc) = res
                        .get_mut("structuredContent")
                        .and_then(|s| s.as_object_mut())
                    {
                        sc.insert("clamped".to_string(), json!(true));
                        for (k, v) in notes {
                            sc.insert(k.to_string(), json!(v));
                        }
                    }
                }
            }
            m
        };
        &owned
    } else {
        msg
    };
    let line = serde_json::to_string(msg).unwrap();
    if let Some(peer) = CURRENT_PEER.with(|c| c.get()) {
        // Resposta de uma linha vinda do broker: volta SO para o peer que a
        // pediu. Se o peer ja caiu, descarta — nunca cai no stdout do dono.
        if let Ok(mut map) = broker_peers().lock() {
            if let Some(stream) = map.get_mut(&peer) {
                let _ = writeln!(stream, "{line}");
                let _ = stream.flush();
            }
        }
        return;
    }
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

/// Projeção PROSA de um hit (v1.1.6) — o consumidor é outra inteligência
/// (máquina), então o sufixo é parseável e TIPADO, não só prosa, no formato
/// `- {key} | {text} (d=..) [state=.. imp=.. conf=.. src=.. path=.. type=..
/// terms=.. rel=.. valid=..]`.
/// Invariantes preservadas do formato anterior (hot test): prefixo `- {key} | `
/// (a paginação fatia `split(" | ").next()`) e sufixo que abre em ` [state=`
/// (assert `txt.contains("[state=")`).
/// Datum não-prosa (Embedding/Binary): `text` vazio no core — o consumidor
/// vê `type=Embedding(256)` e sabe que o datum é o payload binário do doc,
/// nunca prosa lossy.
fn fmt_hit(h: &neural_sgdb::Hit) -> String {
    let mut tags = Vec::new();
    if let Some(p) = h.provenance.as_ref() {
        tags.push(format!(
            "state={} imp={:.2} conf={:.2} src={}",
            state_label(p.state),
            p.importance,
            p.confidence,
            p.source
        ));
        if !p.scope.is_empty() {
            tags.push(format!("scope={}", p.scope));
        }
        if !p.entities.is_empty() {
            tags.push(format!(
                "ents={}",
                p.entities
                    .iter()
                    .take(6)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(",")
            ));
        }
    } else {
        tags.push("state=none".into());
    }
    tags.push(format!("path={}", path_label(h.path)));
    tags.push(format!("type={}", stable_label(h.content_type)));
    if h.payload_type != h.content_type {
        // datum real do primário (Embedding(dim) p/ L4/L5) vs projeção
        let dim_suf = match h.payload_type {
            ContentType::Embedding(d) => format!("({d})"),
            _ => String::new(),
        };
        tags.push(format!(
            "payload={}{}",
            stable_label(h.payload_type),
            dim_suf
        ));
    }
    if !h.matched_terms.is_empty() {
        tags.push(format!(
            "terms={}",
            h.matched_terms
                .iter()
                .take(8)
                .cloned()
                .collect::<Vec<_>>()
                .join(",")
        ));
    }
    if let Some(rel) = h.rel.as_ref() {
        tags.push(format!("rel={rel}"));
    }
    if let Some((f, u)) = h.validity {
        tags.push(format!("valid=[{f},{u})"));
    }
    format!(
        "- {} | {} (d={:.3}) [{}]",
        h.key,
        h.text,
        h.dist,
        tags.join(" ")
    )
}

/// Strings ESTÁVEIS (machine-parseable) para o `format=json` — o consumidor
/// casa por valor, não por `Debug` (que pode mudar entre versões).
fn content_type_json(ct: ContentType) -> Value {
    match ct {
        ContentType::Text => json!({"type": "text"}),
        ContentType::Json => json!({"type": "json"}),
        ContentType::Code => json!({"type": "code"}),
        ContentType::Embedding(d) => json!({"type": "embedding", "dim": d}),
        ContentType::Binary => json!({"type": "binary"}),
    }
}

/// Hit estruturado (v1.1.6+) — o retorno primário para consumo máquina→
/// máquina: o consumidor parseia JSON e vê o datum (`type`), o caminho
/// (`path`), o grounding (`matched_terms`) e a proveniência, sem depender
/// da projeção prosa.
/// v1.4.4 (Lote D): projecao CAUSAL de um page de hits - `path=causal` +
/// `ancestry` (a linha de versao que produziu o hit, via `Sgdb::lineage`).
///
/// Fica numa funcao de proposito: a REGRA (o que e uma trilha causal, quantos
/// elos, o shape do JSON) e identica no `recall` paginado e no `rag_context` -
/// e regra copiada em dois lugares diverge, com o segundo sendo o que esquece.
/// Foi exatamente o que aconteceu na primeira versao deste patch: o arm foi
/// so no `rag_context`, e o `recall` serviu `path=semantic` sem trilha.
fn causal_rows(db: &mut neural_sgdb::Sgdb, hits: &[neural_sgdb::Hit], depth: usize) -> Vec<Value> {
    hits.iter()
        .map(|h| {
            let mut o = hit_json(h);
            let anc: Vec<Value> = if depth == 0 {
                Vec::new()
            } else {
                db.lineage(&h.key)
                    .unwrap_or_default()
                    .into_iter()
                    .take(depth)
                    .map(|e| {
                        json!({
                            "version_id": e.version_id,
                            "created_tick": e.created_tick,
                            "source": e.source,
                            "storage_key": e.storage_key,
                        })
                    })
                    .collect()
            };
            if let Some(map) = o.as_object_mut() {
                map.insert("path".into(), json!("causal"));
                map.insert("ancestry".into(), json!(anc));
            }
            o
        })
        .collect()
}

/// Mesma regra em prosa: a trilha entra indentada sob o hit.
fn causal_prose(db: &mut neural_sgdb::Sgdb, hits: &[neural_sgdb::Hit], depth: usize) -> String {
    let mut out: Vec<String> = Vec::new();
    for h in hits {
        out.push(fmt_hit(h));
        if depth > 0 {
            for e in db
                .lineage(&h.key)
                .unwrap_or_default()
                .into_iter()
                .take(depth)
            {
                out.push(format!(
                    "    \u{21b3} v{} tick={} src={}",
                    e.version_id, e.created_tick, e.source
                ));
            }
        }
    }
    out.join("\n")
}

fn hit_json(h: &neural_sgdb::Hit) -> Value {
    // v1.1.28 (D2): `dist` só carrega informação onde a distância existe —
    // no lexical é constante 0.0 (a armadilha do "match perfeito"). O
    // consumidor usa `score` (BM25) e `path` como discriminante.
    let dist_val = match h.path {
        RecallPath::Semantic | RecallPath::Entities | RecallPath::Graph | RecallPath::Causal => {
            json!(h.dist)
        }
        RecallPath::Lexical => Value::Null,
    };
    let mut obj = json!({
        "key": h.key,
        "text": h.text,
        "dist": dist_val,
        "score": h.score,
        "path": path_label(h.path),
        "matched_terms": h.matched_terms,
        "validity": h.validity.map(|(f, u)| json!([f, u])),
        "rel": h.rel,
    });
    let ct = content_type_json(h.content_type);
    obj["type"] = ct["type"].clone();
    obj["dim"] = ct.get("dim").cloned().unwrap_or(Value::Null);
    // item 3 — datum real do primário (Embedding(dim)) vs projeção (type)
    let pct = content_type_json(h.payload_type);
    obj["payload_type"] = pct["type"].clone();
    obj["payload_dim"] = pct.get("dim").cloned().unwrap_or(Value::Null);
    obj["provenance"] = match h.provenance.as_ref() {
        Some(p) => json!({
            "memory_id": p.memory_id,
            "version_id": p.version_id,
            "layer": layer_label(p.layer),
            "state": state_label(p.state),
            "source": p.source,
            "confidence": p.confidence,
            "importance": p.importance,
            "created_tick": p.created_tick,
            "parent_ids": p.parent_ids,
            "last_reinforced": p.last_reinforced,
            "scope": p.scope,
            "entities": p.entities,
        }),
        None => Value::Null,
    };
    // v1.1.27 — scores de tipo SOBREPOSTOS (ADR-0016): derivados na leitura,
    // vocabulary estável (fields() é a tabela única — nunca Debug do Rust).
    obj["type_scores"] = match h.type_scores.as_ref() {
        Some(ts) => {
            let mut m = serde_json::Map::new();
            for (name, v) in ts.fields() {
                m.insert(name.into(), json!(v));
            }
            Value::Object(m)
        }
        None => Value::Null,
    };
    obj
}

/// Serializa hits como array JSON (param `format=json`).
fn hits_json(hits: &[neural_sgdb::Hit]) -> String {
    let arr: Vec<Value> = hits.iter().map(hit_json).collect();
    serde_json::to_string(&arr).unwrap_or_else(|_| "[]".into())
}

/// v1.5.8: como `hit_json`, anexando a proveniencia da fusao RRF quando o
/// chamador pediu `explain=true`. Campo ausente em todo o resto (default
/// byte-identico).
fn hit_json_explained(h: &neural_sgdb::Hit, rrf: Option<&neural_sgdb::RrfBreakdown>) -> Value {
    let mut obj = hit_json(h);
    if let Some(br) = rrf {
        let side = |c: Option<neural_sgdb::RrfContribution>| match c {
            Some(c) => json!({"rank": c.rank, "weight": c.weight}),
            None => Value::Null,
        };
        obj["rrf"] = json!({
            "semantic": side(br.semantic),
            "lexical": side(br.lexical),
            "k_rrf": br.k_rrf,
            "fused": br.fused,
        });
    }
    obj
}

/// v1.2.0 (b): preview de payload — corta o `text` de cada hit em N bytes
/// (char-boundary safe; o clamp do core está em sgdb.rs e é privado).
/// `None` = full (default, compat). O texto cortado carrega a marca `…`;
/// o tamanho TOTAL continua auditável via `payload_type`/`text` original
/// do recurso (`resources/read` na key).
fn preview_text(hits: &mut [neural_sgdb::Hit], max_bytes: usize) {
    for h in hits.iter_mut() {
        if h.text.len() > max_bytes {
            let mut cut = max_bytes;
            while cut > 0 && !h.text.is_char_boundary(cut) {
                cut -= 1;
            }
            h.text.truncate(cut);
            h.text.push('…');
        }
    }
}

fn error_response(id: &Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {
        "code": code,
        "message": message,
        "data": {"code": jrpc_error_label(code)}
    }})
}

/// Rótulo ESTÁVEL do erro JSON-RPC (v1.4.4, ISSUE 8 no wire). O consumidor IA
/// branqueia por código, não por string-match da prosa; o `code` numérico e a
/// `message` seguem intactos (invariantes do hot test).
fn jrpc_error_label(code: i64) -> &'static str {
    match code {
        -32700 => "parse_error",
        -32600 => "invalid_request",
        -32601 => "method_not_found",
        -32602 => "invalid_params",
        -32603 => "internal_error",
        _ => "unknown",
    }
}

/// Erro do CORE em JSON machine-readable (v1.4.4, ISSUE 8): o consumidor decide
/// retry/fail-closed/escalada HITL pelo CÓDIGO, não por string-match. A
/// `message` continua sendo a prosa acionável de `mcp_actionable_error` — o
/// código ADICIONA informação, não substitui a prosa (ADR-0017: um vocabulário).
fn mcp_error_data(e: &neural_sgdb::SgdbError) -> Value {
    let code = e.code();
    json!({"error": {
        "code": error_code_label(code),
        "retryable": matches!(code, neural_sgdb::ErrorCode::Storage),
        "message": mcp_actionable_error(e),
    }})
}

/// Erro de PARÂMETRO do host (ex.: `embedding` malformado): não é erro do core,
/// então o código é `invalid_params` e `retryable=false` —retry com o mesmo
/// payload falha igual. Não inventar um código de core que não aconteceu.
fn mcp_param_error_data(e: &str) -> Value {
    json!({"error": {"code": "invalid_params", "retryable": false, "message": e}})
}

/// `ErrorCode` é `#[non_exhaustive]`: o wildcard é obrigatório para o
/// consumidor externo e é o que mantém a adição de códigos não-quebrando.
fn error_code_label(c: neural_sgdb::ErrorCode) -> &'static str {
    use neural_sgdb::ErrorCode::*;
    match c {
        Storage => "storage",
        Corrupt => "corrupt",
        KeyRejected => "key_rejected",
        NotFound => "not_found",
        _ => "other",
    }
}

/// Número de tools em `tools/list` (aliases antigos ainda funcionam em tools/call).
const EXPECTED_MCP_TOOL_COUNT: usize = 5;
const MCP_CONTRACT_VERSION: &str = "1.8.6";
/// AUD-W2-05: teto de linha do stream JSON-RPC (8 MiB).
///
/// `lines()` aloca a linha INTEIRA antes de qualquer validação — uma linha de
/// 1 GB derruba o servidor. A leitura passa a ser `read_until` com teto DURANTE
/// a leitura; acima dele a linha é drenada ate o fim dela e descartada, com erro
/// estruturado (`data.code = invalid_params`) e o servidor vivo.
const MCP_MAX_LINE: usize = 8 * 1024 * 1024;
/// AUD-W2-05: teto de `k`/`limit`/`pageSize`/`max`.
///
/// Acima de 1.000 o pedido não fica mais preciso — só mais caro: o core varre
/// e aloca pelo valor que o cliente mandou (`k=1000000` num pool de 100 docs
/// ainda paga a alocação). O pedido aparado é reportado no `structuredContent`
/// (`clamped: true` + valor efetivo), nunca aplicado em silêncio.
const MCP_MAX_K: usize = 1_000;
const BUILD_GIT: &str = env!("NEURAL_SGDB_BUILD_GIT");

/// Lista pública: 5 tools. Os 40 nomes antigos continuam válidos em `tools/call`.
/// As 5 tools LISTADAS no contrato `tools/list` (v1.4.5).
const LISTED_TOOLS: &[&str] = &["remember", "recall", "health", "curate", "decide"];

/// Superfície de ALIAS (v1.1.21): nomes aceitos em `tools/call` que NAO
/// aparecem em `tools/list`.
///
/// Fonte unica do alias surface — antes isto era prosa ("os 23 nomes antigos",
/// a contagem do rework v1.1.8). A superficie cresceu com as ops cognitivas
/// (v1.1.10) e o harness (v1.1.19), e prosa nao trava contra drift: o teste
/// `alias_surface_is_consistent` pina a lista, e `did_you_mean` procura aqui
/// para sugerir o nome certo a quem errou.
///
/// P0.2: a superfície foi CLASSIFICADA (curada vs deprecada) para o consumidor
/// saber o que é estável. Nada foi removido (compat); o que muda é o CONTRATO
/// publicado (`contract.json`) e a janela de remoção (`VERSIONING.md`).
const CORE_ALIASES: &[&str] = &[
    "associate",
    "conflicts",
    "consolidate",
    "decay",
    "diary",
    "era_report",
    "expire_old",
    "explain",
    "feedback",
    "forget",
    "gc",
    "profile",
    "rag_context",
    "recall_entities",
    "recall_temporal",
    "reinforce",
    "related_to",
    "remember_episodic",
    "resolve_conflict",
    "supersede",
    "validate",
];

/// Aliases do long tail: continuam FUNCIONANDO, mas estão marcados para
/// remoção na janela de deprecação (2 releases). Migrar para a superfície
/// curada (`CORE_ALIASES` + as 5 tools listadas).
const DEPRECATED_ALIASES: &[&str] = &[
    "audit_checkpoint",
    "audit_verify",
    "close_event",
    "commit_run",
    "contradicts",
    "deprecate_run",
    "expire_ttl",
    "forget_absence",
    "merge_memories",
    "note_absence",
    "promote_run",
    "recall_absences",
    "recall_ann",
    "recall_candidates",
    "recall_ledger",
    "rollback_to",
    "set_event",
    "set_ttl",
    "timeline",
];

const ALIAS_SURFACE: &[&str] = &[
    "recall_candidates",
    "associate",
    "audit_checkpoint",
    "audit_verify",
    "close_event",
    "commit_run",
    "conflicts",
    "consolidate",
    "contradicts",
    "decay",
    "deprecate_run",
    "diary",
    "era_report",
    "expire_old",
    "expire_ttl",
    "explain",
    "feedback",
    "forget",
    "forget_absence",
    "gc",
    "merge_memories",
    "note_absence",
    "profile",
    "promote_run",
    "rag_context",
    "recall_absences",
    "recall_ann",
    "recall_entities",
    "recall_ledger",
    "recall_temporal",
    "reinforce",
    "related_to",
    "remember_episodic",
    "resolve_conflict",
    "rollback_to",
    "set_event",
    "set_ttl",
    "supersede",
    "timeline",
    "validate",
];

/// Fragmento Markdown GERADO da superficie MCP (tools/aliases/contrato) — a
/// contraparte em prosa do `contract.json`. `scripts/gen-mcp-surface.sh`
/// escreve isto em `docs/generated/mcp-surface.md` e no bloco marcado de
/// `docs/MCP.md`; `--print-surface` imprime para o script. As contagens sao
/// DERIVADAS das constantes, nao digitadas — a prosa derivou varias vezes
/// (38 vs 40 aliases em v1.1.21/v1.4.5); aqui ela nasce do codigo.
fn mcp_surface_fragment() -> String {
    let quoted = |xs: &[&str]| -> String {
        xs.iter()
            .map(|t| format!("`{t}`"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    format!(
        "**MCP contract `{}`** · **{}** tools em `tools/list` · **{}** aliases em `tools/call` ({} stable, {} deprecated)\n\n\
Tools (`tools/list`): {}\n\n\
Aliases `stable` ({}): {}\n\n\
Aliases `deprecated` ({}): {}",
        MCP_CONTRACT_VERSION,
        EXPECTED_MCP_TOOL_COUNT,
        ALIAS_SURFACE.len(),
        CORE_ALIASES.len(),
        DEPRECATED_ALIASES.len(),
        quoted(LISTED_TOOLS),
        CORE_ALIASES.len(),
        quoted(CORE_ALIASES),
        DEPRECATED_ALIASES.len(),
        quoted(DEPRECATED_ALIASES),
    )
}

/// Distancia de edicao (Levenshtein, duas linhas). Determinística e sem deps;
/// so roda no caminho de ERRO (nome desconhecido), nunca num recall.
fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for i in 1..=a.len() {
        cur[0] = i;
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        core::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// Sugestao determinística para um nome desconhecido (v1.1.21).
///
/// Ordem: prefixo/substring (typo de digitacao) e, se nada casar, os 3 nomes
/// mais proximos por distancia de edicao (desde que perto o bastante). O mesmo
/// nome devolve sempre a mesma sugestao — um retry do agente e previsivel.
fn did_you_mean(asked: &str) -> Vec<String> {
    let lower = asked.to_ascii_lowercase();
    let mut out: Vec<String> = Vec::new();
    fn push(t: &str, out: &mut Vec<String>) {
        if !out.iter().any(|x| x == t) {
            out.push(t.to_string());
        }
    }
    if !lower.is_empty() {
        for t in LISTED_TOOLS.iter().chain(ALIAS_SURFACE.iter()) {
            if t.starts_with(&lower) || t.contains(&lower) {
                push(t, &mut out);
            }
        }
    }
    if out.is_empty() {
        let mut best: Vec<(usize, &str)> = LISTED_TOOLS
            .iter()
            .chain(ALIAS_SURFACE.iter())
            .map(|t| (edit_distance(&lower, t), *t))
            .collect();
        best.sort();
        for (d, t) in best.iter().take(3) {
            if *d <= 3 {
                push(t, &mut out);
            }
        }
    }
    out.truncate(3);
    out
}

/// Erro de tool desconhecida, ENRIQUECIDO (v1.1.21).
///
/// Continua sendo um erro com o mesmo `-32602` de antes — so ganha `data` com
/// a sugestao e a superficie, para o consumidor maquina consertar o schema numa
/// chamada em vez de queimar um turno adivinhando.
fn unknown_tool_error(id: &Value, asked: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": -32602,
            "message": "Unknown tool",
            "data": {
                "code": "unknown_tool",
                "tool": asked,
                "did_you_mean": did_you_mean(asked),
                "listed_tools": LISTED_TOOLS,
                "alias_count": ALIAS_SURFACE.len(),
                "stable_aliases": CORE_ALIASES,
                "deprecated_aliases": DEPRECATED_ALIASES,
                "contract": "contract.json",
            }
        }
    })
}

fn expand_tool(name: &str, args: &Value) -> String {
    match name {
        "remember"
            if args["user"].as_str().is_some_and(|s| !s.is_empty())
                && args["response"].as_str().is_some_and(|s| !s.is_empty()) =>
        {
            "remember_episodic".into()
        }
        // v1.5.0: `path=` e resolvido DENTRO do arm do recall (ele recusa
        // `entities=` junto) — sem esta linha o dispatch cairia em
        // `recall_entities` e a recusa nunca rodaria (o bug de "a regra mora em
        // dois handlers e o segundo esquece", licao v1.1.25/v1.4.4).
        "recall" if args["path"].as_str().is_some_and(|p| !p.is_empty()) => "recall".into(),
        // v1.5.6: mesma licao do `path=` acima — `all_scopes` e resolvido no arm
        // do recall (que recusa entities=/path=/mode vetorial). Sem esta linha o
        // dispatch caia em `recall_entities`, que ignora o flag EM SILENCIO
        // (achado pelo hot test: 223 assercoes, 1 falha).
        "recall" if args["all_scopes"].as_bool().unwrap_or(false) => "recall".into(),
        "recall" if args["entities"].as_array().is_some_and(|a| !a.is_empty()) => {
            "recall_entities".into()
        }
        "recall" if args["at"].as_u64().unwrap_or(0) > 0 => "recall_temporal".into(),
        "recall" if args["rag"].as_bool().unwrap_or(false) => "rag_context".into(),
        "health" => match args["view"].as_str().unwrap_or("status") {
            "validate" => "validate".into(),
            "era" | "era_report" => "era_report".into(),
            _ => "health".into(),
        },
        "curate" => args["op"].as_str().unwrap_or("curate").to_string(),
        other => other.to_string(),
    }
}

/// Documento de contrato estável (P0.2) — JSON canônico pinado por teste em
/// `contract.json`. O consumidor difa entre versões sem ler prosa nem depender
/// do `Debug`. `stable` = superfície curada; `deprecated` = long tail na janela
/// de remoção (VERSIONING.md).
fn contract_document() -> String {
    let mut aliases: Vec<Value> = Vec::new();
    for t in CORE_ALIASES {
        aliases.push(json!({"name": t, "status": "stable"}));
    }
    for t in DEPRECATED_ALIASES {
        aliases.push(json!({"name": t, "status": "deprecated"}));
    }
    let doc = json!({
        "mcp_contract_version": MCP_CONTRACT_VERSION,
        "tools": LISTED_TOOLS,
        "aliases": aliases,
        "deprecation_window_releases": 2,
        "retrieval_default_without_vector": "lexical",
        "retrieval_default_with_real_embedder": "hybrid",
        "retrieval_default_with_caller_embedding": "semantic"
    });
    serde_json::to_string_pretty(&doc).unwrap_or_default()
}

fn mcp_listed_tools() -> Value {
    json!([
        {"name":"remember",
         "description":"Write. Sem embedding= grava L3 lexical (ADR-0008, nao abre era BQ). embedding= ou NEURAL_SGDB_EMBEDDER=demo → L4. user+response= episodico L2. scope/scope_user/agent/app/run nao vaza no recall global. Devolve storage key + recall_hint.",
         "inputSchema":{"type":"object","properties":{
           "text":{"type":"string"},
           "key":{"type":"string","description":"key CRUA opt-in (ex.: prefixo do sandbox run p/ promote_run) — SEM prefixo md/: o servidor compoe md/L3/<key> e key iniciada em md/ e RECUSADA (nada gravado). Para follow-ups (curate/explain/supersede) use a storage key completa devolvida aqui. Default: gerada"},
           "user":{"type":"string","description":"Com `response`: episodio L2 verbatim"},
           "response":{"type":"string"},
           "now":{"type":"integer"},
           "embedding":{"type":"array","items":{"type":"number"}},
           "scope":{"type":"string","description":"Legado (alias user)"},
           "scope_user":{"type":"string"},
           "scope_agent":{"type":"string"},
           "scope_app":{"type":"string"},
           "scope_run":{"type":"string"},
           "model_id":{"type":"string","description":"Era do vetor (MDM1 v7)"},
           "entities":{"type":"array","items":{"type":"string"}},
           "type":{"type":"string","enum":["text","json","code","embedding","binary"]},
           "memories":{"type":"array","items":{"type":"object"},"description":"Batch (v1.2.0): N memórias num round trip (teto 64). Cada item aceita text/entities/scope/type/embedding — override sobre os params do topo."},
           "if_exists":{"type":"string","enum":["add","reinforce","supersede","reject"],"description":"v1.2.0: quando o probe acha memória equivalente (mesma entity 1-hop ou tokens + texto igual). Default add = doutrina ADD-only intacta."},
           "author":{"type":"string","enum":["agent","system"],"default":"agent","description":"v1.4.4 (ISSUE 2): system = escrita OPERACIONAL - dado de sistema proprio (sys/, hw/, config): indexa mas NAO ticka o relogio (sem inflacao causal por overwrite de boot). Exige layer=. v1.5.0: em L4/L5 o texto vai para o companion /L2/ (nao se perde) e scope/entities/type/index_key sao APLICADOS; embedding= so vale em L4/L5."},
           "layer":{"type":"string","enum":["L0","L1","L2","L3","L4","L5","L6","L7"],"description":"v1.4.4: camada EXPLICITA, so com author=system (com author=agent e recusado - memoria cognitiva tem camada por tipo, ADR-0008). v1.5.0: L4/L5 exigem embedding= e gravam o texto no companion /L2/ (Hit.text/text_of)."},
           "expect_version":{"type":"string","description":"v1.5.9: escrita CONDICIONAL (CAS otimista) — grava so se a versao corrente da key for esta. Divergencia devolve written=false + conflict.current_version, sem escrever. Exclusivo com create_only; so no caminho textual (sem embedding)"},
           "create_only":{"type":"boolean","default":false,"description":"v1.5.9: grava so se a key NAO existe (nunca sobrescreve). Se existe, written=false + conflict.current_version. Exclusivo com expect_version; so no caminho textual (sem embedding)"},
           "index_key":{"type":"boolean","default":false,"description":"v1.4.4 (ISSUE 12): indexa os tokens da KEY no lexical — busca pelo NOME da key acha o que o payload não contém. Default false = só payload."},
           "attention":{"type":"string","enum":["critical","urgent","verify","watch"],"description":"v1.7.0 EXPERIMENTAL (pode mudar ou sair em minor): marca FOCO nesta memoria. A classe vem da consequencia para a PROXIMA acao, nao da importancia do tema: critical=bloqueia/risco (sem prazo), urgent=agir nesta sessao (TTL 24h), verify=premissa a conferir antes de reutilizar (72h), watch=acompanhar (7d). Quem fecha e o host (curate op=ack_attention). Nao afeta recall."},
           "attention_ttl_ms":{"type":"integer","minimum":0,"description":"v1.7.0 EXPERIMENTAL: prazo em ms a partir de agora (0 = sem prazo, so ack fecha). Exige attention=; default = TTL da classe."},
           "attention_reason":{"type":"string","description":"v1.7.0 EXPERIMENTAL: por que isso precisa de foco (<=512 bytes). Exige attention=."}
         }},
         "annotations":{"destructiveHint":true,"idempotentHint":true}},
        {"name":"recall",
         "description":"Read. Default mode=lexical (ADR-0008) se nao houver embedding=. semantic/hybrid exigem vetor (hybrid usa RRF). entities[]= 1-hop; at= temporal; rag=true; path= ativacao por caminho (trigger rules). Sem scope= so globais. format=json hits tipados. Session: resource nsgdb://session.",
         "inputSchema":{"type":"object","properties":{
           "query":{"type":"string"},
           "mode":{"type":"string","enum":["semantic","lexical","hybrid","causal"],"default":"lexical"},
           "explain":{"type":"boolean","default":false,"description":"v1.5.8 (mode=hybrid): inclui por hit `rrf` = contribuicao de cada stream (rank 1-based e peso 1/(k+rank)) e o `fused`. Implica payload estruturado; nos outros modos retorna erro em vez de ignorar o pedido"},
           "causal_depth":{"type":"integer","minimum":0,"default":4,"description":"v1.4.4 (mode=causal): quantos ancestrais da linha de versao accompany cada hit (0 = so o hit)"},
           "format":{"type":"string","enum":["json"]},
           "max_payload_bytes":{"type":"integer","description":"v1.2.0: preview opt-in — corta o text de cada hit em N bytes (marca …). Default = full."},
           "embedding":{"type":"array","items":{"type":"number"}},
           "k":{"type":"integer","minimum":1,"maximum":20,"default":5},
           "adaptive":{"type":"boolean","default":false,"description":"v1.7.0: recall ADAPTATIVO — escala o oversample (1->4->8->16) so quando a fronteira do top-k e ambigua. Exige embedding. Default off: o pool maior pode mudar a ORDEM dos hits. Echo em structuredContent.adaptive {oversample_used, escalations, boundary_decisive}."},
           "adaptive_max_oversample":{"type":"integer","minimum":1,"default":8,"description":"v1.7.0: teto do degrau adaptativo (1 = desliga o escalonamento)"},
           "scope":{"type":"string"},
           "scope_user":{"type":"string"},
           "scope_agent":{"type":"string"},
           "scope_app":{"type":"string"},
           "scope_run":{"type":"string"},
           "cursor":{"type":"string"},
           "pageSize":{"type":"integer","minimum":1,"maximum":20,"default":5},
           "entities":{"type":"array","items":{"type":"string"},"description":"Se nao-vazio: recall_entities (query opcional)"},
           "at":{"type":"integer","description":"Se setado: recall_temporal"},
           "w_sem":{"type":"number","default":1.0},
           "w_time":{"type":"number","default":10.0},
           "rag":{"type":"boolean","default":false},
           "rerank":{"type":"boolean","default":false},
           "historical":{"type":"boolean","default":false},
           "path":{"type":"string","description":"v1.5.0 (trigger rules): o caminho do arquivo em foco. O core resolve as regras GLOBAIS que casam (curate op=set_trigger) e recalla pelos namespaces delas - retrieval 1-hop por entity, a MESMA escala de dist de entities=. v1.5.6: honra scope= e scope_user/agent/app/run (antes o filtro era DESCARTADO e memoria escopada ficava invisivel). Exclusivo com entities=/embedding=/mode=semantic|hybrid|causal."},
           "all_scopes":{"type":"boolean","default":false,"description":"v1.5.6 (cold-start em 1 round trip): varre os escopos que o nsgdb://session publica (scopes_to_probe + scopes_to_probe_dims) com recall LEXICAL e devolve os hits com o scope de origem de cada um. Exige query. Exclusivo com path=/entities=/embedding=/mode vetorial."}
         }},
         "annotations":{"readOnlyHint":true}},
        {"name":"health",
         "description":"Observabilidade. view=status (default): onboarding+doutrina+dims. view=validate: integridade. view=era: era_report ADR-0007. view=tensions: conflitos/superseded/unseen. view=staleness: TTL/Decay/contradicts/aging (read-only). view=index: index_fingerprint (orcaulo do estado derivado, ADR-0011) + custo de open (ADR-0009 §4) — opt-in, O(n log n). Chame cedo. Resource nsgdb://session.",
         "inputSchema":{"type":"object","properties":{
           "view":{"type":"string","enum":["status","validate","era","tensions","staleness","index","attention"],"default":"status"},
           "now":{"type":"integer","description":"Relogio host p/ view=staleness (TTL/aging)"},
           "limit":{"type":"integer","description":"Max items em view=staleness"},
           "scope":{"type":"string","description":"Filtro de scope em view=staleness"}
         }},
         "annotations":{"readOnlyHint":true}},
        {"name":"curate",
         "description":"Mutacao pontual / grafo L6 + metadado cognitivo. op= explain|reinforce|feedback|forget|forget_purge|expire_old|decay|consolidate|diary|profile|associate|related_to|contradicts|supersede|conflicts|resolve_conflict|merge_memories|audit_checkpoint|audit_verify|audit_resolve|audit_trail|rollback_to|set_ttl|expire_ttl|set_event|close_event|timeline|gc|compact|recall_ann|commit_run|deprecate_run|promote_run|export_delta|set_authority|hygiene. ADR-0010: commit_run/deprecate_run usam scope_run (+ facts/anti_patterns). promote_run: merge do sandbox run no escopo base (keys do run com prefixo <run>/; estrategias fail|ours|theirs via merge_strategy; base_dims via base_user/base_agent/base_app). v1.4.4: explain(full=true) junta a proveniencia completa (authority/clock/audit_refs); forget_purge = forget COMPURGADO (tombstone→delete→elo FORGET, nesta ordem); audit_resolve deixa a decisao HITL na chain; audit_trail LE a trilha (key?/since?/limit?); export_delta = pull direcionado do anti-entropy (node/since/max); set_authority marca a memoria como HITL (0..=255, MDM1 v8). hygiene = relatorio READ-ONLY de conteudo (superseded sem sucessora, key com md/ duplicado, entity orfa, texto duplicado) — REPORTA, nao decide. v1.5.0: set_trigger pattern+namespaces|forget_trigger pattern|triggers [path] = ativacao condicional por caminho. v1.5.11: changes_since(since?, limit?) = feed incremental (o que mudou desde o cursor, cada memoria UMA vez, next_cursor para retomar). v1.5.12: delecoes vem com deleted=true (tombstone); v1.6.0: op=compact reescreve o storage (o gc remove docs mas nao encolhe o .db); v1.6.2: op=compact nomeia o backend e so diz compacted=true quando ha compactacao real (backend sem suporte responde compacted=false, supported=false) (o host diz em que arquivo esta, o core devolve/ativa os namespaces). v1.7.0 EXPERIMENTAL (pode mudar ou sair em minor): set_attention(key,class,ttl_ms|due_at,reason) marca foco; ack_attention(key,now) fecha (idempotente); attention(now,class?,include_acknowledged?,limit?) lista por urgencia com counts. Foco != relevancia: o recall NAO ordena por atencao. Use uma storage key completa md/L4/.... Nao hoarde: so depois de evidencia.",
         "inputSchema":{"type":"object","properties":{
           "op":{"type":"string","enum":["explain","reinforce","feedback","forget","forget_purge","expire_old","decay","consolidate","diary","profile","associate","related_to","contradicts","supersede","conflicts","resolve_conflict","merge_memories","audit_checkpoint","audit_verify","audit_resolve","audit_trail","rollback_to","set_ttl","expire_ttl","set_event","close_event","timeline","gc","compact","recall_ann","commit_run","deprecate_run","promote_run","export_delta","set_authority","hygiene","set_trigger","forget_trigger","triggers","changes_since","set_attention","ack_attention","attention"]},
           "key":{"type":"string"},
           "delta":{"type":"number"},
           "positive":{"type":"boolean"},
           "amount":{"type":"number"},
           "now":{"type":"integer"},
           "node_id":{"type":"integer"},
           "limit":{"type":"integer"},
           "open_only":{"type":"boolean","description":"v1.4.4 (op=conflicts): so conflitos ABERTOS (o host nao filtra mais em memoria)"},
           "include_resolution":{"type":"boolean","default":false,"description":"v1.7.0 (op=changes_since): inclui `resolutions[]` (cadeia append-only: quem venceu o overwrite) no MESMO stream por tick. Default false = resposta 1.6.x identica."},
           "class":{"type":"string","enum":["critical","urgent","verify","watch"],"description":"v1.7.0 EXPERIMENTAL: classe em op=set_attention / filtro em op=attention"},
           "ttl_ms":{"type":"integer","minimum":0,"description":"v1.7.0 EXPERIMENTAL (op=set_attention): prazo relativo a now (0 = sem prazo). Sem ttl_ms/due_at vale o TTL default da classe."},
           "due_at":{"type":"integer","description":"v1.7.0 EXPERIMENTAL (op=set_attention): prazo absoluto em ms (0 = sem prazo)"},
           "include_acknowledged":{"type":"boolean","default":false,"description":"v1.7.0 EXPERIMENTAL (op=attention): inclui fechadas (state=acknowledged)"},
           "full":{"type":"boolean","description":"v1.4.4 (op=explain):proveniencia COMPLETA numa chamada (authority, clock, audit_refs, meta) p/ o consumidor justificar a resposta"},
           "reason":{"type":"string","description":"v1.4.4: motivo do forget_purge / audit_resolve (o digest do elo FORGET/RESOLVE e o hash deste texto)"},
           "since":{"type":"integer","description":"v1.4.4 (op=audit_trail|export_delta): cursor — elo/memoria a partir daqui. v1.5.11 (op=changes_since): tick do `next_cursor` da pagina anterior (0 = desde o inicio)"},
           "node":{"type":"integer","description":"v1.4.4 (op=export_delta): no do CRDT cujo contador filtra o delta"},
           "max":{"type":"integer","description":"v1.4.4 (op=export_delta): teto do batch (0 = sem teto)"},
           "authority":{"type":"integer","description":"v1.4.4 (op=set_authority): 0 = learned na mesh, 255 = aprovado por HITL (MDM1 v8)"},
           "a":{"type":"string"},
           "b":{"type":"string"},
           "kind":{"type":"string"},
           "old":{"type":"string","description":"storage key COMPLETA da memoria a aposentar (ex.: md/L3/...). Precisa EXISTIR — o servidor valida antes de mutar (sem meia-mutacao)."},
           "new":{"type":"string","description":"storage key COMPLETA do SUCESSOR — a memoria nova precisa EXISTIR (grave-a antes com remember; texto nao e aceito). Os dois existem -> muta; senao, erro e nada muda."},
           "conflict_id":{"type":"string"},
           "winner_version_id":{"type":"string"},
           "target":{"type":"string"},
           "half_life_ms":{"type":"integer"},
           "floor":{"type":"number"},
           "decay_state_at":{"type":"number"},
           "decay_confidence":{"type":"boolean"},
           "min_repeats":{"type":"integer"},
           "min_len":{"type":"integer"},
           "max_new":{"type":"integer"},
           "seq":{"type":"integer"},
           "scope_user":{"type":"string"},
           "scope_agent":{"type":"string"},
           "scope_app":{"type":"string"},
           "scope_run":{"type":"string"},
           "facts":{"type":"array","items":{"type":"object"}},
           "anti_patterns":{"type":"array","items":{"type":"object"}},
           "supersede_pairs":{"type":"array","items":{"type":"object"}},
           "archive_remaining_episodic":{"type":"boolean"},
           "ttl_episodic_ms":{"type":"integer"},
           "close_event_key":{"type":"string"},
           "audit":{"type":"boolean"},
           "archive_episodic":{"type":"boolean"},
           "merge_strategy":{"type":"string","enum":["fail","ours","theirs"]},
           "base_user":{"type":"string"},
           "base_agent":{"type":"string"},
           "base_app":{"type":"string"},
           "pattern":{"type":"string","description":"v1.5.0 (op=set_trigger|forget_trigger|triggers): padrao glob do caminho - '*' nao atravessa '/', '**' atravessa, '?' um char"},
           "namespaces":{"type":"array","items":{"type":"string"},"description":"v1.5.0 (op=set_trigger): entities ativadas quando o padrao casa (as MESMAS strings usadas no remember/entities=)"}
         },"required":["op"]}},
        {"name":"decide",
         "description":"System-One control (ADR-0017): N perguntas com espacos de resposta FECHADOS -> respostas tipadas num round trip (Jev-Mem J(S,Q)). ask=evidence_sufficient (adaptive stop do ADR-0012 como resposta), temporal_relation (before/after/same_time por timestamp), valid_at (janela bi-temporal), candidate_relevance (sinais DECOMPOSTOS: sim_vec, lex_overlap, shared_entities, recency, rrf). Deterministico — o core responde, nunca gera texto. Shape minimo: {\"question\":\"...\"} (atalho) ou {\"questions\":[{\"ask\":\"evidence_sufficient\",\"query\":\"...\"}]}; o item de questions[] nao usa q/options.",
         "inputSchema":{"type":"object","properties":{
           "question":{"type":"string","description":"Atalho v1.8: equivale a questions:[{ask:\"evidence_sufficient\", query:<question>}] (scope= do topo se aplica). Use questions[] para os outros ask."},
           "scope":{"type":"string","description":"Escopo aplicado ao atalho question; em questions[] cada item pode trazer o seu proprio scope."},
           "questions":{"type":"array","description":"Cada item e UMA pergunta: {ask, ...campos do ask}. Ex.: {\"ask\":\"evidence_sufficient\",\"query\":\"...\"} (nao use q/options).","items":{"type":"object","properties":{
             "ask":{"type":"string","enum":["evidence_sufficient","temporal_relation","valid_at","candidate_relevance"],"description":"INTENCAO (o espaco de resposta), nao a pergunta: evidence_sufficient usa query= (+ required_keys[] opcional); temporal_relation usa a_key+b_key OU a_created+b_created; valid_at usa key+at; candidate_relevance usa query= (+ entities[], at) e devolve sinais decompostos."},
             "query":{"type":"string"},
             "scope":{"type":"string","description":"Escopo desta pergunta (vence o scope do topo no atalho)."},
             "key":{"type":"string"},
             "at":{"type":"integer"},
             "a_key":{"type":"string"},
             "b_key":{"type":"string"},
             "a_created":{"type":"integer"},
             "b_created":{"type":"integer"},
             "entities":{"type":"array","items":{"type":"string"}},
             "required_keys":{"type":"array","items":{"type":"string"},"description":"evidence_sufficient: keys que PRECISAM aparecer entre os hits (m_d); ausente = []"}
           },"required":["ask"]}}
         }},
         "annotations":{"readOnlyHint":true}}
    ])
}

fn binary_runtime_info() -> (String, Option<u64>) {
    std::env::current_exe()
        .ok()
        .map(|p| {
            let mtime = p
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| {
                    t.duration_since(std::time::UNIX_EPOCH)
                        .ok()
                        .map(|d| d.as_secs())
                });
            (p.display().to_string(), mtime)
        })
        .unwrap_or_else(|| ("unknown".into(), None))
}

/// Lista de keys em prosa, capada em 20 — higiene pode achar muita sujeira
/// e a prosa é para leitura humana (o payload completo vai no structuredContent).
fn fmt_key_list(keys: &[String]) -> String {
    let n = keys.len();
    if n > 20 {
        format!("{} … (+{} mais)", keys[..20].join(", "), n - 20)
    } else {
        keys.join(", ")
    }
}

fn mcp_tool_result(text: &str, structured: Value, is_error: bool) -> Value {
    json!({
        "content": [{"type": "text", "text": text}],
        "structuredContent": structured,
        "isError": is_error
    })
}

/// Campos de cache que o cliente MODERNO (MCP 2026-07-28) exige nos
/// resultados de LISTA: `ttlMs` (number) e `cacheScope` (public|private).
/// Sem eles a validação do resultado derruba a conexão ("Invalid result for
/// tools/list"). Só injeta em pedido moderno: o legado não conhece os campos.
fn modern_cache_fields(result: &mut Value) {
    if MODERN_REQ.with(|c| c.get()) {
        if let Some(obj) = result.as_object_mut() {
            obj.entry("ttlMs").or_insert(json!(3_600_000u64));
            obj.entry("cacheScope").or_insert(json!("public"));
        }
    }
}

/// A single error envelope for all tool-level failures. `isError` is supplied
/// by the typed call site and never inferred from the human-readable message.
fn mcp_error_result(message: &str, error: Value) -> Value {
    json!({
        "content": [{"type": "text", "text": message}],
        "structuredContent": error,
        "isError": true
    })
}

fn mcp_core_error_result(e: &neural_sgdb::SgdbError) -> Value {
    mcp_error_result(&mcp_actionable_error(e), mcp_error_data(e))
}

fn mcp_param_error_result(message: &str) -> Value {
    mcp_error_result(message, mcp_param_error_data(message))
}

fn recall_result_status(hit_count: usize) -> &'static str {
    if hit_count == 0 {
        "empty"
    } else {
        "ok"
    }
}

/// Echo dos filtros EFETIVOS: so os campos NAO-vazios viajam. O
/// `filter_applied` derivado do proprio objeto impede a divergencia entre "o
/// que foi aplicado" e "o que foi ecoado" (era um booleano calculado em
/// paralelo, que podia mentir depois de um refactor do roteamento).
fn scope_filter_echo(scope: &str, filter: &neural_sgdb::ScopeFilter) -> Value {
    let mut out = serde_json::Map::new();
    if !scope.is_empty() {
        out.insert("scope".into(), json!(scope));
    }
    for (name, val) in [
        ("user", &filter.user),
        ("agent", &filter.agent),
        ("app", &filter.app),
        ("run", &filter.run),
    ] {
        if let Some(v) = val {
            if !v.is_empty() {
                out.insert(name.into(), json!(v));
            }
        }
    }
    Value::Object(out)
}

fn recall_route(mode: &str, route: &str, hit_count: usize, filter: Value) -> Value {
    let filter_applied = filter.as_object().is_some_and(|fields| !fields.is_empty());
    json!({
        "status": recall_result_status(hit_count),
        "mode": mode,
        "route": route,
        "filter_applied": filter_applied,
        "filter": filter,
        "hit_count": hit_count
    })
}

fn embedder_label() -> String {
    std::env::var("NEURAL_SGDB_EMBEDDER").unwrap_or_else(|_| "none".into())
}

/// `model_id` da era (MDM1 v7) que o embedder de host ativo declara, para o
/// `remember` preencher sozinho quando o caller não passou `model_id=` explícito.
/// Espelho de `nsgdb_embed::model_id_for` (este exemplo não depende do crate
/// host; se o mapa divergir, a FONTE é `crates/nsgdb-embed`).
fn embedder_model_id_for(label: &str) -> Option<&'static str> {
    match label {
        "" | "none" => None,
        "demo" => Some("demo-256"),
        "candle" | "multilingual" | "onnx" | "local" => {
            Some("paraphrase-multilingual-MiniLM-L12-v2-384")
        }
        _ => None,
    }
}

/// `model_id` efetivo para o label carregado. O `http` não tem modelo fixo
/// (roda fora do crate): declara `NEURAL_SGDB_EMBEDDER_MODEL_ID` quando
/// definido e não-vazio; sem ele fica `None` (o caller ainda pode passar
/// `model_id=` no `remember`). Os demais labels seguem o mapa estático.
fn resolve_embedder_model_id(label: &str, env_model_id: Option<&str>) -> Option<String> {
    match label {
        "" | "none" => None,
        "http" => env_model_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        _ => embedder_model_id_for(label).map(str::to_string),
    }
}

/// `resolve_embedder_model_id` com o env do processo (`NEURAL_SGDB_EMBEDDER_MODEL_ID`).
fn configured_embedder_model_id(label: &str) -> Option<String> {
    let env_model_id = std::env::var("NEURAL_SGDB_EMBEDDER_MODEL_ID").ok();
    resolve_embedder_model_id(label, env_model_id.as_deref())
}

/// Contagem padronizada dos escopos com memoria para o structuredContent do
/// zero-hit: mesma forma em `recall`, `recall_entities` e `recall(path=)`.
/// Cada item: {"scope": <label>, "count": <docs>}. `legacy` e `dims_only` sao
/// deduplicados pelo label exato.
fn scope_memory_counts(db: &mut neural_sgdb::Sgdb) -> Vec<Value> {
    let Ok(probes) = db.scope_probes() else {
        return Vec::new();
    };
    let mut out: Vec<Value> = Vec::new();
    for (label, count) in probes.legacy.into_iter().chain(probes.dims_only) {
        if label.is_empty() || count == 0 {
            continue;
        }
        if !out
            .iter()
            .any(|v| v["scope"].as_str() == Some(label.as_str()))
        {
            out.push(json!({"scope": label, "count": count}));
        }
    }
    out
}

/// v1.6.0 (friccao #1): 0 hits sob null-scoping NAO e "nao existe": a
/// memoria pode estar em outro escopo. A resposta de 0 hits lista os
/// escopos que TEM memoria, para corrigir a chamada em 1 round trip.
fn zero_hit_scope_hint(db: &mut neural_sgdb::Sgdb) -> Option<String> {
    let probes = db.scope_probes().ok()?;
    let mut labels: Vec<String> = probes.legacy.iter().map(|(l, _)| l.clone()).collect();
    labels.extend(probes.dims_only.into_iter().map(|(l, _)| l));
    labels.sort();
    labels.dedup();
    if labels.is_empty() {
        return None;
    }
    let shown: Vec<String> = labels.iter().take(8).cloned().collect();
    Some(format!(
        "0 hits com o filtro atual (null-scoping): {} escopo(s) tem memoria; passe scope= (ou scope_user/agent/app/run) ou use recall(all_scopes=true). escopos: {}",
        labels.len(),
        shown.join(", ")
    ))
}

/// Erros acionáveis para o agente (S1/era guard, contrato de embedding).
fn mcp_actionable_error(e: impl std::fmt::Display) -> String {
    let msg = e.to_string();
    let lower = msg.to_ascii_lowercase();
    if lower.contains("indexed_embedding_dims")
        || lower.contains("era_report")
        || lower.contains("era do corpus")
        || (lower.contains("invalid") && lower.contains("dim"))
    {
        return format!(
            "{msg}\n\nacao: chame a tool `era_report` (read-only) para veredito \
             empty/ok/mixed_dims, dims indexadas e custo estimado de migracao."
        );
    }
    if lower.contains("embedding") || lower.contains("dimens") {
        return format!(
            "{msg}\n\ncontrato: use o MESMO modelo/dimensao em remember e recall, \
             ou forneca `embedding` explicito no payload de ambos."
        );
    }
    msg
}

fn mcp_scope_filter(args: &Value) -> ScopeFilter {
    // Only multi-dim keys (v1.1.14). Legacy `scope=` stays on the
    // recall_entities_scoped / resolve_scope_param path — do not promote it
    // into ScopeFilter.user or doctrine/hot-test scoped recalls break.
    ScopeFilter {
        user: args["scope_user"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(String::from),
        agent: args["scope_agent"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(String::from),
        app: args["scope_app"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(String::from),
        run: args["scope_run"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(String::from),
    }
}

struct McpOwnedFact {
    key: String,
    text: String,
    entities: Vec<String>,
    content_type: Option<String>,
    embedding: Option<Vec<f32>>,
}

fn parse_mcp_facts(arr: Option<&Vec<Value>>) -> Vec<McpOwnedFact> {
    let Some(items) = arr else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (i, v) in items.iter().enumerate() {
        let key = v["key"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| format!("commit/{i}"));
        let text = v["text"].as_str().unwrap_or("").to_string();
        if text.is_empty() {
            continue;
        }
        let entities = v["entities"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|e| e.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let content_type = v["type"].as_str().map(String::from);
        let embedding = v["embedding"].as_array().map(|a| {
            a.iter()
                .filter_map(|x| x.as_f64().map(|f| f as f32))
                .collect()
        });
        out.push(McpOwnedFact {
            key,
            text,
            entities,
            content_type,
            embedding,
        });
    }
    out
}

fn mcp_commit_run(db: &mut Sgdb, args: &Value) -> Result<(String, Value), String> {
    let filter = mcp_scope_filter(args);
    let owned_facts = parse_mcp_facts(args["facts"].as_array());
    let owned_antis = parse_mcp_facts(args["anti_patterns"].as_array());
    let pairs_raw = args["supersede_pairs"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let pair_owned: Vec<(String, String)> = pairs_raw
        .iter()
        .filter_map(|p| {
            Some((
                p["old"].as_str()?.to_string(),
                p["new"].as_str()?.to_string(),
            ))
        })
        .collect();

    // Lifetime dance: build CommitFact slices from owned buffers.
    let fact_ents: Vec<Vec<&str>> = owned_facts
        .iter()
        .map(|f| f.entities.iter().map(|s| s.as_str()).collect())
        .collect();
    let anti_ents: Vec<Vec<&str>> = owned_antis
        .iter()
        .map(|f| f.entities.iter().map(|s| s.as_str()).collect())
        .collect();
    let facts: Vec<CommitFact<'_>> = owned_facts
        .iter()
        .enumerate()
        .map(|(i, f)| CommitFact {
            key: f.key.as_str(),
            text: f.text.as_str(),
            entities: fact_ents[i].as_slice(),
            content_type: f.content_type.as_deref(),
            embedding: f.embedding.as_deref(),
        })
        .collect();
    let antis: Vec<CommitFact<'_>> = owned_antis
        .iter()
        .enumerate()
        .map(|(i, f)| CommitFact {
            key: f.key.as_str(),
            text: f.text.as_str(),
            entities: anti_ents[i].as_slice(),
            content_type: f.content_type.as_deref(),
            embedding: f.embedding.as_deref(),
        })
        .collect();
    let supers: Vec<CommitSupersede<'_>> = pair_owned
        .iter()
        .map(|(o, n)| CommitSupersede {
            old: o.as_str(),
            new: n.as_str(),
        })
        .collect();

    let write_dims = ScopeDims::from_args(
        args["scope_user"].as_str().or(args["scope"].as_str()),
        args["scope_agent"].as_str(),
        args["scope_app"].as_str(),
        args["scope_run"].as_str(),
    );
    let now = args["now"].as_u64().unwrap_or_else(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    });
    let plan = CommitRunPlan {
        facts: &facts,
        anti_patterns: &antis,
        supersede: &supers,
        archive_remaining_episodic: args["archive_remaining_episodic"]
            .as_bool()
            .unwrap_or(false),
        ttl_episodic_ms: args["ttl_episodic_ms"].as_u64(),
        close_event_key: args["close_event_key"].as_str(),
        now,
        audit: args["audit"].as_bool().unwrap_or(false),
        write_dims,
    };
    let r = db
        .commit_run(&filter, &plan)
        .map_err(mcp_actionable_error)?;
    let text = format!(
        "commit_run: written={} superseded={} archived={} ttl_set={} closed_event={} audit_seq={:?}",
        r.written.len(),
        r.superseded,
        r.archived,
        r.ttl_set,
        r.closed_event,
        r.audit_seq
    );
    let structured = json!({
        "written": r.written,
        "superseded": r.superseded,
        "archived": r.archived,
        "ttl_set": r.ttl_set,
        "closed_event": r.closed_event,
        "audit_seq": r.audit_seq
    });
    Ok((text, structured))
}

fn health_payload(db: &mut Sgdb, db_path: &str, embedder: &str) -> Value {
    let h = db.health();
    let (binary_path, binary_mtime) = binary_runtime_info();
    json!({
        "backend": h.backend,
        "node_id": h.node_id,
        "storage_ok": h.storage_ok,
        "doc_count": h.doc_count,
        // v1.4.4 (ISSUE 16b): POR QUE o recall pode estar degradado agora.
        // `null` = nada degradado. Sem isto, "semantico devolveu vazio" e
        // "nao sei" sao indistinguiveis para a IA.
        "recall_degraded": db.recall_degraded_reason(),
        "bq_len": h.bq_len,
        "ram_len": h.ram_len,
        "open_conflicts": h.open_conflicts,
        "global_memory_count": h.global_memory_count,
        "scoped_memory_count": h.scoped_memory_count,
        "scope_labels": h.scope_labels,
        // P0.3: escopos multi-dim ESTRUTURADOS (fim do label `///run` opaco).
        "scope_dim_labels": h
            .scope_dim_labels
            .iter()
            .map(|d| {
                json!({
                    "label": d.label,
                    "display": d.display,
                    "user": d.user,
                    "agent": d.agent,
                    "app": d.app,
                    "run": d.run,
                    "count": d.count
                })
            })
            .collect::<Vec<Value>>(),
        "db_path": db_path,
        "embedder": embedder,
        "default_scope": db.default_scope(),
        "mcp_contract_version": MCP_CONTRACT_VERSION,
        "mcp_tool_count": EXPECTED_MCP_TOOL_COUNT,
        "indexed_embedding_dims": h.indexed_embedding_dims,
        "demo_embed_dim": neural_sgdb::DEMO_EMBED_DIM,
        "demo_embed_note": neural_sgdb::DEMO_EMBED_NOTE,
        // P0.1: o consumidor precisa saber, sem adivinhar, se o semantico esta
        // LIGADO e qual o default de retrieval resultante.
        "semantic_ready": is_real_embedder(embedder),
        "retrieval_default": if is_real_embedder(embedder) { "hybrid" } else { "lexical" },
        "build_git": BUILD_GIT,
        "binary_path": binary_path,
        "binary_mtime_unix": binary_mtime,
        "contract": "ADR-0008: default recall is lexical WITHOUT a vector; semantic if you pass embedding=; hybrid if a REAL host embedder (not demo) is set. demo trigram is NOT semantic.",
        "http_embedder": "host embedder real: NEURAL_SGDB_EMBEDDER=http + NEURAL_SGDB_EMBEDDER_URL=http://host:port (POST /embed; NEURAL_SGDB_EMBEDDER_MODEL_ID opcional); cargo run --release --example embedder_http e demo — see docs/MCP.md",
        "doctrine_scope": neural_sgdb::DOCTRINE_SCOPE,
        "doctrine_key": format!("md/L4/{}", neural_sgdb::DOCTRINE_KEY),
        "doctrine_entities": neural_sgdb::DOCTRINE_ENTITIES,
        // v1.1.28 (D4): onboarding TIPADO — {step, text}; o ordinal estava
        // dentro da string (duplicando o índice do array, podia divergir).
        "onboarding": [
            {"step": 0, "text": "cold-start: resource nsgdb://session (campo cold_start) + nsgdb://doctrine; recall CADA scope em health.scope_labels / cold_start.scopes_to_probe — default_scope NAO ve outros scopes"},
            {"step": 1, "text": "recall(query=...) default: semantic se voce passou embedding=; hybrid se host embedder REAL (ex.: NEURAL_SGDB_EMBEDDER=http + NEURAL_SGDB_EMBEDDER_URL); lexical se sem vetor (mesmas palavras, ADR-0008). remember(text=) sem vetor = L3 lexical"},
            {"step": 2, "text": "multi-agente: scope por agente/tarefa (agent/<id>, project/<repo>); 1 processo mcp_server writer por ficheiro DB — partilhar ficheiro != telepatia CRDT"},
            {"step": 3, "text": "recall(format=json) for typed machine hits"},
            {"step": 4, "text": "remember(type=json|code|embedding|binary) to declare payload type (MDM1 v6)"},
            {"step": 5, "text": "health(view=era) after dim/era Invalid; health(view=tensions) for conflicts/unseen scopes; health(view=staleness) for TTL/Decay/contradicts"},
            {"step": 6, "text": "2+ nos/DBs separados: feature p2p (examples/p2p_telepathy) — conflito preservado, arbitragem na leitura"},
            {"step": 7, "text": "MOM entities on write: mom/constraint|decision|fact|pattern|anti-pattern|learning|pref — identical strings on recall_entities; fim de tarefa: curate(op=commit_run) (ADR-0010)"}
        ]
    })
}

fn tensions_payload(db: &mut Sgdb) -> Value {
    let default = db.default_scope().unwrap_or("").to_string();
    let probes = db.scope_probes().unwrap_or_default();
    // P0.3: só LEGACY aqui (o label de dims ia como `///run` opaco).
    let scope_labels: Vec<Value> = probes.legacy.iter().map(|(s, c)| json!([s, c])).collect();
    // P0.3: rótulos suspeitos (segmento vazio) — report-only, o host decide.
    let scope_issues: Vec<Value> = db
        .scope_issues()
        .unwrap_or_default()
        .into_iter()
        .map(|(label, reason)| json!({"label": label, "reason": reason}))
        .collect();
    // P0.3: `unseen_scopes` = SÓ LEGACY (não alcançado pelo `scope=` atual) —
    // a versão antiga usava `scope_distribution()` FUNDIDO e vazava `///x`.
    let unseen_scopes: Vec<Value> = probes
        .legacy
        .iter()
        .filter(|(s, _)| s != &default)
        .map(|(s, c)| json!({"label": s, "count": c}))
        .collect();
    // P0.3: dims não-`scope=` alcançáveis vão ESTRUTURADOS (com `display`
    // legível) — nunca o label canônico `///run`.
    let unseen_scope_dims: Vec<Value> = db
        .scope_dim_descriptors()
        .unwrap_or_default()
        .into_iter()
        .map(|d| {
            json!({
                "label": d.label,
                "display": d.display,
                "user": d.user,
                "agent": d.agent,
                "app": d.app,
                "run": d.run,
                "count": d.count,
            })
        })
        .collect();
    let conflicts: Vec<Value> = db
        .conflicts()
        .into_iter()
        .map(|c| {
            json!({
                "id": c.conflict_id,
                "subject": c.subject,
                "status": match c.status {
                    neural_sgdb::ConflictStatus::Open => "open",
                    neural_sgdb::ConflictStatus::Resolved => "resolved",
                },
                "candidates": c.candidates,
            })
        })
        .collect();
    // v1.4.4 (ISSUE 11): contagem no CORE (`conflicts_count_open`), não filtro em
    // memória no bridge — o host pagava O(conflitos) a CADA health call.
    let open_n = db.conflicts_count_open();
    let mut superseded = Vec::new();
    if let Ok(items) = db.scan_prefix("md/") {
        for (k, _) in items {
            if superseded.len() >= 20 {
                break;
            }
            if matches!(db.get_state(&k), Ok(MemoryState::Superseded)) {
                superseded.push(k);
            }
        }
    }
    let empty_hint = db.recall_empty_hint(&default, "lexical");
    // v1.2.0 (b) — stale candidates: pares de memórias ativas com MESMA
    // entidade e alto overlap lexical, onde só uma deveria estar viva
    // (a mesma ADR subida 2×). REPORT, não decisão: o ADD-only torna
    // "múltiplas memórias por entity" legítimo (IDEA_BANK etc.), então o
    // host decide se é desatualização ou conteúdo distinto. Alimentado do
    // ledger de negativos? Não — o ledger é "procurei e não achei"; aqui o
    // sinal é o INVERSO (achei demais), então o probe é direto:
    // entidade → memórias ativas → overlap de tokens.
    let mut stale_candidates: Vec<Value> = Vec::new();
    if let Ok(dist) = db.scope_distribution() {
        let _ = dist;
    }
    if let Ok(items) = db.scan_prefix("md/") {
        // coleta memórias ATIVAS com entidades (provenance)
        let mut by_entity: std::collections::BTreeMap<String, Vec<String>> = Default::default();
        for (k, _) in items.iter().take(400) {
            if stale_candidates.len() >= 20 {
                break;
            }
            if let Ok(Some(meta)) = db.meta(k) {
                if !matches!(db.get_state(k), Ok(MemoryState::Active)) {
                    continue;
                }
                for e in &meta.entities {
                    by_entity.entry(e.clone()).or_default().push(k.clone());
                }
            }
        }
        for (_, keys) in by_entity {
            if keys.len() < 2 || stale_candidates.len() >= 20 {
                continue;
            }
            // tokens de cada memória (via recall_lexical? não — via explain
            // seria N consultas; usamos o texto do scan de baixo custo)
            for i in 0..keys.len() {
                for j in (i + 1)..keys.len() {
                    if stale_candidates.len() >= 20 {
                        break;
                    }
                    let (a, b) = (&keys[i], &keys[j]);
                    let ta = db.text_of(a).unwrap_or_default();
                    let tb = db.text_of(b).unwrap_or_default();
                    if ta.is_empty() || tb.is_empty() {
                        continue;
                    }
                    let toks_a: std::collections::BTreeSet<String> =
                        neural_sgdb::tokenize_for_rerank(&ta).into_iter().collect();
                    let toks_b: std::collections::BTreeSet<String> =
                        neural_sgdb::tokenize_for_rerank(&tb).into_iter().collect();
                    if toks_a.is_empty() || toks_b.is_empty() {
                        continue;
                    }
                    let inter = toks_a.intersection(&toks_b).count();
                    let union = toks_a.union(&toks_b).count();
                    let jaccard = inter as f32 / union as f32;
                    if jaccard >= 0.7 {
                        stale_candidates.push(json!({
                            "a": a, "b": b, "jaccard": jaccard,
                            "entity_overlap": true,
                            "reason": "mesma entidade + alto overlap lexical — host decide: stale ou conteúdo distinto"
                        }));
                    }
                }
            }
        }
    }
    json!({
        "view": "tensions",
        "default_scope": default,
        "open_conflicts": open_n,
        "conflicts": conflicts,
        "superseded": superseded,
        "stale_candidates": stale_candidates,
        "scope_labels": scope_labels,
        "scope_issues": scope_issues,
        "unseen_scopes": unseen_scopes,
        "unseen_scope_dims": unseen_scope_dims,
        "empty_hint": empty_hint
    })
}

fn session_payload(db: &mut Sgdb, db_path: &str, embedder: &str) -> Value {
    let health = health_payload(db, db_path, embedder);
    let tensions = tensions_payload(db);
    let default_scope = db.default_scope().unwrap_or("").to_string();
    // v1.1.26: a lista de probes vem de `scope_probes()` (procedência do core),
    // NÃO de `health.scope_labels` — que é top-8 por EXIBIÇÃO e omitia escopos
    // reais. Dois bugs num só: o truncamento escondia o 9º escopo, e a versão
    // antiga do `scope_distribution` contava dims não-`user` como globais, então
    // nem apareciam lá.
    let probes = db.scope_probes().unwrap_or_default();
    let mut scopes_to_probe: Vec<String> = Vec::new();
    for (label, _) in &probes.legacy {
        if !label.is_empty() && !scopes_to_probe.iter().any(|s| s == label) {
            scopes_to_probe.push(label.clone());
        }
    }
    let default_scope_has_docs = scopes_to_probe.iter().any(|s| s == &default_scope);
    // v1.5.6: DEFAULT_SCOPE configurado e VAZIO nao entra na lista de probes.
    // Mandar sondar um escopo sem memoria custa um round trip por sessao (era o
    // caso do `.cursor/mcp.json` deste repo: 0 de 96 docs). A lista continua
    // sendo "onde HA memoria"; o descompasso vira next_action abaixo.
    // Always probe doctrine — seed exists even if scope_labels omitted it briefly.
    if !scopes_to_probe
        .iter()
        .any(|s| s == neural_sgdb::DOCTRINE_SCOPE)
    {
        scopes_to_probe.push(neural_sgdb::DOCTRINE_SCOPE.to_string());
    }
    // A rota que FALTAVA: `scope=` não nomeia estas. Cada entrada é um descritor
    // pronto para o `recall` — o consumidor não precisa parsear o rótulo (um
    // `scope` legado pode conter `/`, então por forma as duas listas seriam
    // indistinguíveis).
    // P0.3: campos REAIS via core (não reparse do label por '/', que um dim
    // pode conter). Globais já são omitidos pelo core.
    let scopes_to_probe_dims: Vec<Value> = db
        .scope_dim_descriptors()
        .unwrap_or_default()
        .into_iter()
        .map(|d| {
            json!({
                "label": d.label,
                "display": d.display,
                "user": d.user,
                "agent": d.agent,
                "app": d.app,
                "run": d.run,
                "count": d.count,
            })
        })
        .collect();
    // P1.2: `next_actions` da cold-start — o que fazer AGORA, dado o estado.
    let mut next_actions: Vec<Value> = Vec::new();
    // v1.7.0 (EXPERIMENTAL): foco/atencao aberto e' a acao mais barata — 1
    // chamada responde "o que olhar agora" em vez de N leituras ad-hoc.
    let attn_now = host_now();
    if let Ok(page) = db.list_attention(attn_now, None, false, 0) {
        let open =
            page.counts.critical + page.counts.urgent + page.counts.verify + page.counts.watch;
        if open > 0 {
            next_actions.push(json!({
                "action": "curate",
                "args": {"op": "attention", "now": attn_now},
                "why": format!("{open} aberto(s), {} vencido(s)", page.counts.overdue)
            }));
        }
    }
    if !scopes_to_probe.is_empty() {
        next_actions.push(json!({
            "action": "recall_scoped",
            "detail": format!("sondar {} scope(s) legado(s) por scope=", scopes_to_probe.len()),
            "scopes": scopes_to_probe.clone()
        }));
        next_actions.push(json!({
            "action": "recall_all_scopes",
            "detail": "1 round trip: recall(all_scopes=true, query=..., k=...) varre scopes_to_probe + scopes_to_probe_dims e devolve hits com o scope de origem"
        }));
    }
    if !default_scope.is_empty() && !default_scope_has_docs {
        next_actions.push(json!({
            "action": "default_scope_empty",
            "detail": format!("default_scope=\"{default_scope}\" nao tem memoria neste DB; aponte NEURAL_SGDB_DEFAULT_SCOPE para um escopo de scopes_to_probe ou escreva no escopo padrao"),
            "default_scope": default_scope.clone()
        }));
    }
    if !scopes_to_probe_dims.is_empty() {
        next_actions.push(json!({
            "action": "recall_dims",
            "detail": format!("{} escopo(s) so por scope_user/agent/app/run", scopes_to_probe_dims.len()),
            "descriptors": scopes_to_probe_dims.clone()
        }));
    }
    if !is_real_embedder(embedder) {
        next_actions.push(json!({
            "action": "enable_semantic",
            "detail": "sem vetor o recall e lexical; configure NEURAL_SGDB_EMBEDDER=http + NEURAL_SGDB_EMBEDDER_URL ou passe embedding= p/ semantico/hybrid (ADR-0008)"
        }));
    }
    next_actions.push(json!({
        "action": "gather_then_write",
        "detail": "recall antes de remember; MOM roles mom/*; nao hoardear; 1 writer por DB file"
    }));
    let cold_start = json!({
        "protocol": "gather-then-act",
        // v1.1.28 (D5): {step, text} tipado — o ordinal NÃO está mais dentro
        // da string; a ordem do array é a única fonte de sequência.
        // Fase 2 (onboarding funcional): pré-requisitos explícitos para
        // triggers/entities/scope + regra clara sobre recall(path=).
        "steps": [
            {"step": "1", "text": "Ler este resource (nsgdb://session) e nsgdb://doctrine. Entender: core não extrai entidades nem cria regras; regras vêm só de curate op=set_trigger."},
            {"step": "2", "text": "Pré-requisito SCOPE: recall(all_scopes=true, query=..., k=...) varre TODOS os escopos descobertos em 1 round trip (hits anotados com o scope de origem). Alternativa granular: para cada scope em scopes_to_probe usar recall(mode=lexical, scope=..., k=5) OU recall(entities=[...], scope=...). Para scopes_to_probe_dims usar scope_user/agent/app/run (não alcançáveis por scope=; hybrid/temporal recusam dims)."},
            {"step": "2b", "text": "Pré-requisito ENTITIES: use entidades consistentes entre remember(entities=[...]) e recall(entities=[...]). Formato recomendado: kind/name canônico (ex.: pref/idioma, mom/constraint, adr/index, doc/protocol, nsgdb/usage). 1-hop casa strings idênticas."},
            {"step": "2c", "text": "Pré-requisito TRIGGERS: registre regras com curate op=set_trigger{pattern,namespaces} (glob: * não atravessa '/', ** atravessa, ? 1 char). recall(path=...) resolve regras GLOBAIS por caminho e recalla pelos namespaces delas — NÃO cria regras nem extrai entidades. Sem regra que case → vazio (nunca pool global)."},
            {"step": "3", "text": "Preferencias IDE: entities pref/idioma, pref/memoria, nsgdb/usage, mom/pref no default_scope"},
            {"step": "4", "text": "Constraints de projeto: entities mom/constraint, adr/index, roadmap/non-goals, docs/telepathy no scope do repo (constraints primeiro)"},
            {"step": "5", "text": "health(view=staleness) — classifica aging/TTL/contradicts; curate manual (nao auto-forget)"},
            {"step": "6", "text": "So entao remember — MOM roles mom/*; fato identico → reinforce; nao hoarde; 1 writer por DB file"}
        ],
        "entity_format": {
            "rule": "kind/name canônico, strings idênticas na escrita e na busca (1-hop)",
            "recommended": [
                "pref/idioma",
                "pref/memoria",
                "nsgdb/usage",
                "mom/pref",
                "mom/constraint",
                "mom/role",
                "mom/anti-pattern",
                "adr/index",
                "roadmap/non-goals",
                "docs/telepathy",
                "doc/protocol"
            ],
            "note": "O core nunca extrai entidades de texto — quem fornece declara"
        },
        "triggers": {
            "rule": "regras só via curate op=set_trigger; recall(path=...) NÃO cria regras nem extrai entidades",
            "ops": ["set_trigger", "forget_trigger", "triggers"],
            "path_behavior": "resolve regras globais que casam com o caminho e recalla pelos namespaces delas (1-hop); sem regra que case → vazio (nunca pool global)"
        },
        "default_scope": default_scope,
        "next_actions": next_actions,
        "scopes_to_probe": scopes_to_probe,
        "scopes_to_probe_dims": scopes_to_probe_dims,
        "unseen_scopes": tensions.get("unseen_scopes").cloned().unwrap_or(json!([])),
        "unseen_scope_dims": tensions.get("unseen_scope_dims").cloned().unwrap_or(json!([])),
        "single_writer": "Um WRITER por ficheiro NEURAL_SGDB_DB: o storage cria <db>.lock com o lock de ARQUIVO do SO (LockFileEx/flock), o Drop liberta e o SO libera o lock quando o dono morre. Varias instancias mcp_server no MESMO DB compartilham o writer automaticamente: a primeira abre o DB e publica <db>.broker (TCP loopback 127.0.0.1 + token); as seguintes viram proxy do mesmo processo (memorias comuns, sem sync CRDT). Se o endpoint do dono nao responder, a instancia seguinte recusa com AlreadyLocked (fail-closed).",
        "telepathy_when": "Dois ou mais Sgdb com DBs/nos distintos → cargo run --release --example p2p_telepathy --features p2p",
        "embedder_host": "Semantic/hybrid: embedding= nas tools, NEURAL_SGDB_EMBEDDER=demo (trigram, NAO semantico), ou http (+ NEURAL_SGDB_EMBEDDER_URL=http://host:port, POST /embed; NEURAL_SGDB_EMBEDDER_MODEL_ID opcional) — ADR-0008, nunca no core"
    });
    json!({
        "resource": "nsgdb://session",
        "recall_default": if is_real_embedder(embedder) { "hybrid" } else { "lexical" },
        "cold_start": cold_start,
        "health": health,
        "tensions": tensions
    })
}

/// Dims anunciadas sem rota no core → RECUSA explícita, nunca silêncio.
/// (Devolver o pool global quando o chamador pediu `scope_run` seria vazar
/// escopo, que é o que o null-scoping existe para impedir.)
const ERR_DIMS_HYBRID: &str = "scope_user/agent/app/run nao suportados em mode=hybrid \
(o RRF funde dois pools e nao tem variante de dims): use mode=lexical ou mode=semantic, \
ou filtre por scope= (legado). Nada foi retornado para nao vazar escopo.";
const ERR_DIMS_TEMPORAL: &str = "scope_user/agent/app/run nao suportados em recall_temporal \
(o re-rank temporal obra sobre o pool semantico, sem variante de dims): use scope= (legado) \
ou um dos campos na resposta. Nada foi retornado para nao vazar escopo.";

/// Rota de recall do MCP.
///
/// v1.1.26 — o schema ANUNCIA `scope_user/agent/app/run` no `recall` desde o
/// v1.1.14, e este caminho as IGNORAVA: `recall(scope_run="x")` respondia igual
/// a `recall()` — 0 hits com `isError:false` e um hint em prosa. Mesma familia
/// do `view=index` do v1.1.23 (anunciado != servido), invertida. Pior: o
/// sub-modo `entities` JA honrava dims (roteado para `recall_entities`), entao
/// dois usos do MESMO tool se comportavam de forma diferente.
///
/// Dims presentes vencem o `scope` legado: o filtro multi-dim e estritamente
/// mais especifico.
fn recall_for_mcp(
    db: &mut Sgdb,
    mode: &str,
    scope: &str,
    filter: &neural_sgdb::ScopeFilter,
    emb: &[f32],
    query: &str,
    need: usize,
) -> Result<Vec<neural_sgdb::Hit>, neural_sgdb::SgdbError> {
    if !filter.is_global_only() {
        match mode {
            "lexical" => db.recall_lexical_dims(query, need, filter),
            "hybrid" => Err(neural_sgdb::SgdbError::Invalid(ERR_DIMS_HYBRID)),
            _ => db.recall_scoped_dims(emb, need, filter),
        }
    } else {
        match (mode, scope.is_empty()) {
            ("lexical", true) => db.recall_lexical(query, need),
            ("lexical", false) => db.recall_lexical_scoped(query, need, scope),
            ("hybrid", true) => db.recall_hybrid_rrf(emb, query, need),
            ("hybrid", false) => db.recall_hybrid_rrf_scoped(emb, query, need, scope),
            (_, true) => db.recall(emb, need),
            _ => db.recall_scoped(emb, need, scope),
        }
    }
}

fn rag_context_for_mcp(
    db: &mut Sgdb,
    mode: &str,
    emb: &[f32],
    query: &str,
    k: usize,
    rerank: bool,
) -> Result<(String, Vec<neural_sgdb::Hit>, &'static str), neural_sgdb::SgdbError> {
    let hits = match mode {
        "lexical" => db.recall_lexical(query, k)?,
        "hybrid" => db.recall_hybrid(emb, query, k)?,
        "causal" => db.recall(emb, k)?,
        _ => db.recall(emb, k)?,
    };
    let context = if hits.is_empty() {
        String::new()
    } else if mode == "semantic" && rerank {
        db.rag_context_reranked(emb, query, k)?
    } else if mode == "semantic" {
        db.rag_context(emb, k)?
    } else {
        hits.iter()
            .enumerate()
            .filter(|(_, hit)| !hit.text.is_empty())
            .map(|(i, hit)| format!("  #{}) d={:.4} {}", i + 1, hit.dist, hit.text))
            .collect::<Vec<_>>()
            .join("\\n")
    };
    let route = match (mode, rerank) {
        ("lexical", _) => "lexical_hits",
        ("hybrid", _) => "hybrid_hits",
        ("causal", _) => "causal_semantic",
        (_, true) => "semantic_reranked",
        _ => "semantic_context",
    };
    Ok((context, hits, route))
}

/// Resultado de uma leitura de linha com teto (audit-triade V-5).
#[derive(Debug, PartialEq, Eq)]
enum LineIn {
    /// EOF limpo: nada foi lido.
    Eof,
    /// Linha completa (com, ou sem, `\n` final — última linha do stream).
    Line(Vec<u8>),
    /// Linha acima de `MCP_MAX_LINE`: o excedente foi DRENADO (`skip_until`)
    /// e nada acima do teto ficou retido. O stream fica posicionado na
    /// linha seguinte.
    Oversized,
}

/// Lê UMA linha do stream com o teto NO read (audit-triade V-5).
///
/// `BufRead::read_until` lê a linha INTEIRA antes de devolver: o check
/// pós-leitura (`buf.len() > MAX`) rodava DEPOIS da alocação — o pico de
/// memória continuava sendo o tamanho da linha, exatamente o "1 GB derruba o
/// servidor" que o AUD-W2-05 prometia fechar. Aqui cada leitura passa por
/// `take(MCP_MAX_LINE + 1)`: o buffer nunca passa disso, e o excedente da
/// linha é drenado com `skip_until` (nada é retido).
fn read_limited_line<R: BufRead>(reader: &mut R) -> std::io::Result<LineIn> {
    read_limited_line_cap(reader, MCP_MAX_LINE)
}

/// AUDIT-A18: o teto é o SALDO da linha inteira, não uma cota por rodada.
///
/// A versão anterior criava um `take(teto + 1)` NOVO a cada rodada; como
/// `buf` acumula entre rodadas, o limite estrutural do buffer não era o teto
/// anunciado. A cota como saldo faz o limite valer por construção, imune a
/// rodadas curtas/parciais. O "pico de 2x" do achado não se reproduziu (a
/// 1a rodada ja cruza o teto e devolve `Oversized`, pico = teto+1); a mudanca
/// permanece como correcao defensiva e e o que `cap` (seam de teste) prova.
fn read_limited_line_cap<R: BufRead>(reader: &mut R, cap: usize) -> std::io::Result<LineIn> {
    let mut buf: Vec<u8> = Vec::with_capacity(8 * 1024);
    loop {
        let remaining = (cap + 1).saturating_sub(buf.len());
        if remaining == 0 {
            reader.skip_until(b'\n')?;
            return Ok(LineIn::Oversized);
        }
        let n = reader
            .by_ref()
            .take(remaining as u64)
            .read_until(b'\n', &mut buf)?;
        if n == 0 {
            return Ok(if buf.is_empty() {
                LineIn::Eof
            } else {
                LineIn::Line(buf)
            });
        }
        if buf.last() == Some(&b'\n') {
            return Ok(LineIn::Line(buf));
        }
        if buf.len() > cap {
            reader.skip_until(b'\n')?;
            return Ok(LineIn::Oversized);
        }
    }
}

#[cfg(test)]
mod bounded_read_tests {
    use super::*;
    use std::io::Cursor;

    fn feed(bytes: &[u8]) -> LineIn {
        let mut r = Cursor::new(bytes.to_vec());
        read_limited_line(&mut r).unwrap()
    }

    #[test]
    fn reads_line_within_cap() {
        assert_eq!(feed(b"hello\n"), LineIn::Line(b"hello\n".to_vec()));
    }

    #[test]
    fn last_line_without_newline_is_a_line() {
        assert_eq!(feed(b"hello"), LineIn::Line(b"hello".to_vec()));
    }

    #[test]
    fn empty_stream_is_eof() {
        assert_eq!(feed(b""), LineIn::Eof);
    }

    #[test]
    fn empty_line_is_a_line() {
        assert_eq!(feed(b"\n"), LineIn::Line(b"\n".to_vec()));
    }

    #[test]
    fn oversized_line_is_drained_and_stream_resyncs() {
        // Linha MUITO acima do teto: o take devolve no limite, o excedente é
        // drenado e a PRÓXIMA linha é lida corretamente — o cursor não perde
        // sincronia (é o que mantém o servidor atendendo após o lixo).
        let mut stream = vec![b'a'; MCP_MAX_LINE + 64];
        stream.push(b'\n');
        stream.extend_from_slice(b"proxima\n");
        let mut r = Cursor::new(stream);
        assert!(matches!(
            read_limited_line(&mut r).unwrap(),
            LineIn::Oversized
        ));
        assert_eq!(
            read_limited_line(&mut r).unwrap(),
            LineIn::Line(b"proxima\n".to_vec())
        );
        assert!(matches!(read_limited_line(&mut r).unwrap(), LineIn::Eof));
    }

    #[test]
    fn oversized_tail_without_newline_is_drained_then_eof() {
        let stream = vec![b'x'; MCP_MAX_LINE + 3]; // sem `\n` no fim
        let mut r = Cursor::new(stream);
        assert!(matches!(
            read_limited_line(&mut r).unwrap(),
            LineIn::Oversized
        ));
        assert!(matches!(read_limited_line(&mut r).unwrap(), LineIn::Eof));
    }

    #[test]
    fn reduced_cap_is_a_balance_and_resyncs() {
        // AUDIT-A18: teto reduzido por seam. O excedente e drenado e a proxima
        // linha volta integra; o buffer fica em `cap+1` por construcao.
        let cap = 16usize;
        let mut stream = vec![b'z'; 2 * 1024 * 1024];
        stream.push(b'\n');
        stream.extend_from_slice(b"depois\n");
        let mut r = Cursor::new(stream);
        assert!(matches!(
            read_limited_line_cap(&mut r, cap).unwrap(),
            LineIn::Oversized
        ));
        assert_eq!(
            read_limited_line_cap(&mut r, cap).unwrap(),
            LineIn::Line(b"depois\n".to_vec())
        );
    }

    #[test]
    fn line_at_cap_with_newline_is_line_rejected_by_caller() {
        // MAX bytes de conteúdo + `\n` = MAX+1 bytes: volta como Line, e é o
        // caller quem recusa (len > MCP_MAX_LINE) — mesmo contrato antigo.
        let mut stream = vec![b'a'; MCP_MAX_LINE];
        stream.push(b'\n');
        match feed(&stream) {
            LineIn::Line(buf) => assert_eq!(buf.len(), MCP_MAX_LINE + 1),
            other => panic!("{other:?}"),
        }
    }
}

fn main() {
    // --print-surface: fragmento GERADO da superficie MCP (tools/aliases/
    // contrato) para `scripts/gen-mcp-surface.sh` — porta unica da prosa dos
    // docs. Sai ANTES de abrir DB/rede: so imprime e retorna.
    if std::env::args().any(|a| a == "--print-surface") {
        println!("{}", mcp_surface_fragment());
        return;
    }
    // `--version`/`-V`: descobre QUAL binario esta instalado sem handshake
    // (o `.nsgdb/bin` de 30 dias era invisivel ate o initialize falhar).
    // Sai ANTES de abrir DB: nunca disputa o lock.
    if std::env::args().any(|a| a == "--version" || a == "-V") {
        println!(
            "neural-sgdb mcp_server {} (MCP contract {}, {} tools)",
            env!("CARGO_PKG_VERSION"),
            MCP_CONTRACT_VERSION,
            LISTED_TOOLS.len()
        );
        return;
    }
    // `--doctor`/`--status`: diagnostico do broker local SEM abrir o DB.
    if std::env::args().any(|a| a == "--doctor" || a == "--status") {
        std::process::exit(broker_doctor(&db_path_from_env()));
    }
    let db_path = db_path_from_env();

    // v1.2.1 (passo 1 do plano de otimizações): TickvFile BUFFERED opt-in —
    // `NEURAL_SGDB_TICKV_BUFFERED=1` + backend tickv. Handle de append
    // persistente (~23× no write medido no bench_tickv_buffered); flush no
    // checkpoint/sync_durable. Janela de crash maior (Durability::Buffered
    // reportado honestamente) — a decisão é do deployment, não do core.
    #[cfg(feature = "file-storage")]
    let tickv_buffered = std::env::var("NEURAL_SGDB_TICKV_BUFFERED")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);

    // Backend concreto por feature: `FileStorage` (persistente) ou `InMemory`
    // (demo volatil) - `Sgdb::open(impl Storage)` aceita ambos sem boxing.
    // O storage NAO e construido antes do match: abrir o DB toma o lock
    // exclusivo (AUD-W2-04), entao dois handles no mesmo processo recusariam a
    // si mesmos (achado do gate de release: snapshot=auto panicava com
    // `AlreadyLocked` porque o `storage` do caminho comum ja segurava o lock).
    #[cfg(feature = "file-storage")]
    let open_storage = || -> Box<dyn neural_sgdb::Storage> {
        if db_path.ends_with(".tk") || db_path.ends_with(".tickv") {
            if tickv_buffered {
                Box::new(open_or_share(TickvFile::open_buffered(&db_path), &db_path))
            } else {
                Box::new(open_or_share(TickvFile::open(&db_path), &db_path))
            }
        } else {
            Box::new(open_or_share(FileStorage::open(&db_path), &db_path))
        }
    };

    let snapshot_policy = load_index_snapshot_policy();
    #[cfg(feature = "file-storage")]
    let mut db = match snapshot_policy {
        // Fast-mount: monta do snapshot IDX1 se existir e validar; sem
        // snapshot, rebuild completo (mesma garantia, ADR-0009 §1).
        IndexSnapshotPolicy::Auto | IndexSnapshotPolicy::Always => {
            // v1.6.0-fix (auditoria): usa o backend JA aberto por extensao
            // (`open_storage`) — abrir `FileStorage::open` direto num db
            // `.tk`/`.tickv` lia o header TKLV como klen absurdo e TRUNCAVA o
            // volume para zero no boot (o lock evita o double-handle, nao a
            // abertura com formato errado).
            match Sgdb::open_with_snapshot(1, open_storage()) {
                Ok(d) => d,
                Err(e) => {
                    eprintln!("[neural-sgdb] erro ao iniciar Sgdb: {e}");
                    std::process::exit(1);
                }
            }
        }
        IndexSnapshotPolicy::Off => match Sgdb::open(open_storage()) {
            Ok(d) => d,
            Err(e) => {
                eprintln!("[neural-sgdb] erro ao iniciar Sgdb: {e}");
                std::process::exit(1);
            }
        },
    };
    #[cfg(not(feature = "file-storage"))]
    let mut db = match Sgdb::open(storage) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("[neural-sgdb] erro ao iniciar Sgdb: {e}");
            std::process::exit(1);
        }
    };
    // Escopo default: env explicita vence; senao opt-in pelo cwd (item 3).
    let default_scope_env = std::env::var("NEURAL_SGDB_DEFAULT_SCOPE").ok();
    let scope_from_cwd_env = std::env::var("NEURAL_SGDB_SCOPE_FROM_CWD").ok();
    let cwd_at_boot = std::env::current_dir().ok();
    if let Some(scope) = resolve_default_scope(
        default_scope_env.as_deref(),
        scope_from_cwd_env.as_deref(),
        cwd_at_boot.as_deref(),
    ) {
        db.set_default_scope(Some(scope));
    }
    // Margem de empate do state-first calibrável pelo host (D9): o valor
    // certo depende do corpus, então é configuração, não constante.
    if let Ok(text) = std::env::var("NEURAL_SGDB_TIE_MARGIN") {
        if let Some(margin) = parse_tie_margin(&text) {
            db.set_tie_margin(Some(margin));
        }
    }
    // TTL é promessa explícita do host ("expira às X"): no OPEN da sessão,
    // honra os deadlines (determinístico por relógio — o DB não decide,
    // apenas cumpre o expires_at). Resultado: a consulta já reflete a
    // expiração, sem o host precisar chamar expire_ttl manualmente.
    let open_now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    match db.expire_ttl(open_now) {
        Ok(n) if n > 0 => eprintln!("[neural-sgdb] open: {n} TTLs vencidos honrados (expire_ttl)"),
        Ok(_) => {}
        Err(e) => eprintln!("[neural-sgdb] open: expire_ttl falhou: {e}"),
    }
    let embedder = load_embedder();
    let embedder_name = embedder_label();
    // Label EFETIVO: reflete o que foi de fato CARREGADO (P0.1). Evita o
    // footgun de `NEURAL_SGDB_EMBEDDER=http` sem URL valida (host nao carrega)
    // — sem isto o default subiria para hybrid e `embed_for` falharia sem vetor.
    let embedder_effective = if embedder.is_some() {
        embedder_name.clone()
    } else {
        "none".to_string()
    };
    // `model_id` da era declarado pelo host embedder ativo (http usa
    // NEURAL_SGDB_EMBEDDER_MODEL_ID; demo usa demo-256; none = nenhum).
    let embedder_model_id = configured_embedder_model_id(&embedder_effective);
    // Doutrina: seed L4 com o embedder ATIVO (contrato P4: o mesmo modelo na
    // escrita e na busca). DemoEmbedder só quando não há embedder de host —
    // antes o seed fixo em 256 dims definia a era do BQ e recusava todo
    // embedding de um modelo real (ex.: 384) num DB novo.
    let doctrine_emb = match embedder.as_deref() {
        Some(e) => e.embed(DOCTRINE),
        None => DemoEmbedder.embed(DOCTRINE),
    };
    match doctrine_emb {
        Ok(emb) => match db.ensure_doctrine_with_model_id(&emb, embedder_model_id.as_deref()) {
            Ok(true) => eprintln!("[neural-sgdb] doctrine seeded (scope={DOCTRINE_SCOPE})"),
            Ok(false) => eprintln!("[neural-sgdb] doctrine already present"),
            Err(e) => eprintln!("[neural-sgdb] doctrine seed skipped: {e}"),
        },
        Err(e) => eprintln!("[neural-sgdb] doctrine embed failed: {e}"),
    }
    let (bin_path, bin_mtime) = binary_runtime_info();
    eprintln!(
        "[neural-sgdb] mcp={MCP_CONTRACT_VERSION} tools={EXPECTED_MCP_TOOL_COUNT} git={BUILD_GIT} \
         binary={bin_path} mtime={bin_mtime:?} db={db_path} backend={} default_scope={:?} idx_snapshot={snapshot_policy:?}",
        db.backend(),
        db.default_scope()
    );

    // Entrada unica: stdin (esta instancia) OU conexoes do broker local
    // (outras instancias MCP no mesmo DB). O loop principal continua
    // single-threaded: os leitores so enfileiram linhas; todo handler roda
    // aqui, na ordem FIFO, como se fossem linhas do stdin.
    let (inbound_tx, inbound_rx) = std::sync::mpsc::channel::<Inbound>();
    {
        let tx = inbound_tx.clone();
        std::thread::spawn(move || {
            let stdin = io::stdin();
            let mut reader = BufReader::new(stdin.lock());
            loop {
                let read = read_limited_line(&mut reader).unwrap_or(LineIn::Eof);
                let eof = matches!(read, LineIn::Eof);
                if tx.send(Inbound::Stdin(read)).is_err() || eof {
                    break;
                }
            }
        });
    }
    // Publica o broker local: a proxima instancia no mesmo DB vira proxy em
    // vez de falhar com AlreadyLocked (storage continua com UM writer).
    let broker = start_broker(&db_path, inbound_tx.clone());

    // v1.2.0 (d): contador de writes desde o último persist do snapshot —
    // o gatilho metrics-gated do ADR-0009 §5.
    let mut writes_since_idx_persist: u64 = 0;
    let open_ms_at_start = db.metrics().open_rebuild_ms_last;
    // AUD-W2-05 / audit-triade V-5: leitura com o teto NO read. O `read_until`
    // cru lia a linha INTEIRA antes de devolver — o check `> MCP_MAX_LINE`
    // rodava DEPOIS da alocação, então o pico de memória continuava sendo o
    // tamanho da linha (o "1 GB derrubava o servidor" que o AUD-W2-05
    // prometia fechar). `read_limited_line` limita cada leitura a
    // MCP_MAX_LINE + 1 e drena o excedente: nada acima do teto fica retido,
    // o cliente recebe erro estruturado e o servidor segue atendendo. O teto
    // de linha NÃO protege profundidade: quem protege é o limite de recursão
    // do `serde_json` (128), coberto pelo teste de depth-limit.
    let mut stdin_closed = false;
    let maintenance_ms =
        parse_maintenance_ms(std::env::var("NEURAL_SGDB_MAINTENANCE_MS").ok().as_deref());
    if maintenance_ms > 0 {
        eprintln!(
            "[neural-sgdb] manutencao automatica do dono: expire_old a cada {maintenance_ms} ms (so o dono; peers nao disparam)"
        );
    }
    let wall_now_ms = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    };
    let mut next_maintenance_ms = if maintenance_ms > 0 {
        wall_now_ms().saturating_add(maintenance_ms)
    } else {
        0
    };
    'linhas: loop {
        if maintenance_ms > 0 {
            let now = wall_now_ms();
            if now >= next_maintenance_ms {
                run_owner_maintenance(&mut db, now);
                next_maintenance_ms = now.saturating_add(maintenance_ms);
            }
        }
        let received = if maintenance_ms == 0 {
            inbound_rx
                .recv()
                .map_err(|_| std::sync::mpsc::RecvTimeoutError::Disconnected)
        } else {
            let wait = next_maintenance_ms.saturating_sub(wall_now_ms()).max(1);
            inbound_rx.recv_timeout(std::time::Duration::from_millis(wait))
        };
        let (peer, read) = match received {
            Ok(Inbound::Stdin(read)) => (None, read),
            Ok(Inbound::BrokerLine { peer, line }) => (Some(peer), line),
            Ok(Inbound::PeerClosed) => {
                if stdin_closed
                    && ACTIVE_BROKER_PEERS.load(std::sync::atomic::Ordering::SeqCst) == 0
                {
                    break 'linhas;
                }
                continue 'linhas;
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue 'linhas,
            Err(_) => break 'linhas,
        };
        if let LineIn::Eof = &read {
            if peer.is_none() {
                stdin_closed = true;
                let active = ACTIVE_BROKER_PEERS.load(std::sync::atomic::Ordering::SeqCst);
                if active == 0 {
                    break 'linhas;
                }
                eprintln!(
                    "[neural-sgdb] stdin fechado; mantendo o DB para {active} peer(s) compartilhado(s)"
                );
            }
            continue 'linhas;
        }
        CURRENT_PEER.with(|c| c.set(peer));
        // `None` = acima do teto: linha drenada (`Oversized`) OU acima do
        // teto por 1 byte com `\n` (`Line` de len MAX+1) — o MESMO erro
        // estruturado nos dois casos.
        let raw = match read {
            LineIn::Eof => break 'linhas,
            LineIn::Oversized => None,
            LineIn::Line(buf) => Some(buf).filter(|b| b.len() <= MCP_MAX_LINE),
        };
        let Some(raw) = raw else {
            send(&json!({"jsonrpc":"2.0","id":null,
                "error":{"code":-32602,
                    "message":format!("linha JSON-RPC acima de MCP_MAX_LINE ({MCP_MAX_LINE} bytes); linha descartada"),
                    "data":{"code":"invalid_params","max_line_bytes":MCP_MAX_LINE}}}));
            continue 'linhas;
        };
        let line = match std::str::from_utf8(&raw) {
            Ok(s) => s.trim_end_matches(['\r', '\n']),
            Err(_) => {
                send(&json!({"jsonrpc":"2.0","id":null,
                    "error":{"code":-32700,"message":"Parse error",
                        "data":{"code":"invalid_params"}}}));
                continue;
            }
        };
        if line.is_empty() {
            continue; // linhas vazias toleradas
        }
        let mut msg: Value = match serde_json::from_str(line) {
            Ok(m) => m,
            Err(_) => {
                send(&json!({"jsonrpc":"2.0","id":null,
                    "error":{"code":-32700,"message":"Parse error"}}));
                continue;
            }
        };
        // AUD-W2-05: clamp ANTES do dispatch — o handler e o core so veem o
        // valor efetivo; `send` ecoa `clamped` + valor no structuredContent.
        let _ = clamp_request(&mut msg);
        let id = msg.get("id").cloned().unwrap_or(Value::Null);
        let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("");
        // MCP 2026-07-28 (moderno): a revisao viaja em _meta por pedido, sem
        // initialize. Marca o pedido corrente para o `send` injetar
        // `resultType`. Versoes sao data-like (YYYY-MM-DD): compare lexical.
        let modern = msg["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"]
            .as_str()
            .is_some_and(|v| v >= "2026-07-28");
        MODERN_REQ.with(|c| c.set(modern));

        match method {
            // Dual-era (MCP 2026-07-28): o probe moderno pergunta as versoes.
            // Declarar as duas mantem o caminho legado (initialize) vivo para
            // clientes antigos e permite ao moderno seguir stateless.
            "server/discover" => {
                send(&json!({"jsonrpc":"2.0","id":id,"result":{
                    "resultType":"complete",
                    "supportedVersions":["2026-07-28","2025-11-25"],
                    "capabilities":{"tools":{},"resources":{}},
                    "instructions": DOCTRINE,
                    "ttlMs": 3600000,
                    "cacheScope": "public",
                    "_meta":{"io.modelcontextprotocol/serverInfo":{
                        "name":"neural-sgdb",
                        "version":MCP_CONTRACT_VERSION
                    }}
                }}));
            }
            "initialize" => {
                // Version negotiation LEGADA: respondemos o estavel 2025-11-25.
                // Clientes modernos (2026-07-28) usam server/discover acima.
                send(&json!({"jsonrpc":"2.0","id":id,"result":{
                    "protocolVersion":"2025-11-25",
                    "capabilities":{"tools":{},"resources":{}},
                    "instructions": DOCTRINE,
                    "serverInfo":{
                        "name":"neural-sgdb",
                        "version":MCP_CONTRACT_VERSION,
                        "title":"neural-sgdb cognitive memory MCP",
                        "mcp_contract_version":MCP_CONTRACT_VERSION,
                        "mcp_tool_count":EXPECTED_MCP_TOOL_COUNT
                    }
                }}));
            }
            "notifications/initialized" | "notifications/cancelled" | "notifications/progress" => {
                // fire-and-forget — sem resposta
            }
            "ping" => {
                send(&json!({"jsonrpc":"2.0","id":id,"result":{}}));
            }
            "tools/list" => {
                let mut result = json!({"tools": mcp_listed_tools()});
                modern_cache_fields(&mut result);
                send(&json!({"jsonrpc":"2.0","id":id,"result":result}));
            }
            "resources/list" => {
                // #8: expõe as memórias como resources `memory://{layer}/{key}`
                // com paginação por cursor opaco (offset).
                let cursor = msg["params"]["cursor"].as_str();
                let size = msg["params"]["pageSize"].as_u64().unwrap_or(20).max(1) as usize;
                let mut all: Vec<Value> = Vec::new();
                all.push(json!({
                    "uri": "nsgdb://doctrine",
                    "name": "agent-doctrine",
                    "mimeType": "text/plain",
                    "description": "How to use neural-sgdb (same as initialize.instructions)"
                }));
                all.push(json!({
                    "uri": "nsgdb://session",
                    "name": "cold-start",
                    "mimeType": "application/json",
                    "description": "health + tensions + doctrine pointers (ADR-0008 lexical default)"
                }));
                all.push(json!({
                    "uri": "nsgdb://contract",
                    "name": "mcp-contract",
                    "mimeType": "application/json",
                    "description": "P0.2: stable vs deprecated tools/aliases + retrieval defaults"
                }));
                for layer in ["L1", "L2", "L3", "L4", "L5", "L7"] {
                    if let Ok(items) = db.scan_prefix(&format!("md/{layer}/")) {
                        for (k, _) in items {
                            let key = k.trim_start_matches(&format!("md/{layer}/"));
                            all.push(json!({"uri": format!("memory://{layer}/{key}"),
                                            "name": key, "mimeType":"text/plain"}));
                        }
                    }
                }
                let (page, next) = paginate(&all, cursor, size);
                let mut result = json!({"resources": page});
                if let Some(n) = next {
                    result["nextCursor"] = json!(n);
                }
                modern_cache_fields(&mut result);
                send(&json!({"jsonrpc":"2.0","id":id,"result":result}));
            }
            "resources/read" => {
                let uri = msg["params"]["uri"].as_str().unwrap_or("");
                if uri == "nsgdb://doctrine" {
                    send(&json!({"jsonrpc":"2.0","id":id,"result":{
                        "contents":[{"uri":uri,"mimeType":"text/plain","text":DOCTRINE}]}}));
                    continue;
                }
                if uri == "nsgdb://session" {
                    let payload = session_payload(&mut db, &db_path, &embedder_effective);
                    let text = serde_json::to_string_pretty(&payload).unwrap_or_default();
                    send(&json!({"jsonrpc":"2.0","id":id,"result":{
                        "contents":[{"uri":uri,"mimeType":"application/json","text":text}]}}));
                    continue;
                }
                if uri == "nsgdb://contract" {
                    let text = contract_document();
                    send(&json!({"jsonrpc":"2.0","id":id,"result":{
                        "contents":[{"uri":uri,"mimeType":"application/json","text":text}]}}));
                    continue;
                }
                match parse_resource_uri(uri) {
                    Some((layer, key)) => match db.get(layer, &key) {
                        Ok(Some(doc)) => {
                            // L4/L5 carregam o vetor (binario); a prosa mora no
                            // companion /L2/. Para `text/plain` o recurso e o
                            // TEXTO, nao o payload do embedding.
                            let text = if matches!(
                                layer,
                                neural_sgdb::MemoryLayer::L4Semantic
                                    | neural_sgdb::MemoryLayer::L5Procedural
                            ) {
                                match db.get(neural_sgdb::MemoryLayer::L2EpisodicShort, &key) {
                                    Ok(Some(c)) if !c.payload.is_empty() => {
                                        String::from_utf8_lossy(&c.payload).into_owned()
                                    }
                                    _ => String::from_utf8_lossy(&doc.payload).into_owned(),
                                }
                            } else {
                                String::from_utf8_lossy(&doc.payload).into_owned()
                            };
                            send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "contents":[{"uri":uri,"mimeType":"text/plain","text":text}]}}));
                        }
                        Ok(None) => send(&error_response(&id, -32002, "recurso nao encontrado")),
                        Err(e) => send(&error_response(&id, -32603, &format!("erro interno: {e}"))),
                    },
                    None => send(&error_response(&id, -32602, "URI de recurso invalido")),
                }
            }
            "tools/call" => {
                let args = &msg["params"]["arguments"];
                let name = expand_tool(msg["params"]["name"].as_str().unwrap_or(""), args);
                match name.as_str() {
                    "remember" => {
                        // v1.2.0 (a): batch — `memories: [...]` escreve N
                        // memórias num round trip (o lote de 45 calls vira 1).
                        // Cada item herda scope/dims/entities/type do topo
                        // (override por item) e roda a MESMA lógica do single.
                        if let Some(items) = args["memories"].as_array() {
                            if items.is_empty() {
                                send(&error_response(&id, -32602,
                                    "memories[] vazio: para sondar existência use if_exists=reject com memories de 1 item"));
                                continue;
                            }
                            if items.len() > 64 {
                                send(&error_response(&id, -32602,
                                    "memories[] acima do teto (64): quebre em lotes — batch gigante trava o round trip"));
                                continue;
                            }
                            let if_exists = args["if_exists"].as_str().unwrap_or("add");
                            if !matches!(if_exists, "add" | "reinforce" | "supersede" | "reject") {
                                send(&error_response(&id, -32602,
                                    "if_exists inválido (validos: add, reinforce, supersede, reject)"));
                                continue;
                            }
                            let mut results: Vec<Value> = Vec::new();
                            let mut wrote = 0usize;
                            let mut skipped = 0usize;
                            let mut failed = 0usize;
                            for (mi, item) in items.iter().enumerate() {
                                let itext = item["text"].as_str().unwrap_or("");
                                if itext.is_empty() {
                                    results.push(json!({"index": mi, "error": "text obrigatório"}));
                                    failed += 1;
                                    continue;
                                }
                                // resolve single-remember com os parâmetros
                                // MERGED (topo < item) — helper local abaixo.
                                let merged = {
                                    let mut m = args.clone();
                                    if let Some(obj) = m.as_object_mut() {
                                        for (k, v) in
                                            item.as_object().unwrap_or(&serde_json::Map::new())
                                        {
                                            obj.insert(k.clone(), v.clone());
                                        }
                                        obj.remove("memories");
                                    }
                                    m
                                };
                                // probe de existência (v1.2.0 #2): a MESMA
                                // memória sob key diferente é achada por
                                // entidade (1-hop) ou token exato do texto.
                                let existing = if if_exists == "add" {
                                    None
                                } else {
                                    let ents: Vec<String> = merged["entities"]
                                        .as_array()
                                        .map(|a| {
                                            a.iter()
                                                .filter_map(|v| v.as_str().map(String::from))
                                                .collect()
                                        })
                                        .unwrap_or_default();
                                    // v1.6.0 (issue #1): o probe era GLOBAL. Com
                                    // null-scoping, memoria escopada nunca era
                                    // achada: `supersede`/`reinforce`/`reject`
                                    // nao disparavam para o caso normal (workspace).
                                    let probe_dims = mcp_scope_filter(&merged);
                                    let probe_scope =
                                        db.resolve_scope_param(merged["scope"].as_str());
                                    if ents.is_empty() {
                                        // sem entidades: probe lexical com os
                                        // 3 primeiros tokens do texto, ESCOPADO
                                        let probe: String = {
                                            let toks = neural_sgdb::tokenize_for_rerank(itext);
                                            toks.iter()
                                                .take(3)
                                                .cloned()
                                                .collect::<Vec<_>>()
                                                .join(" ")
                                        };
                                        if probe.is_empty() {
                                            None
                                        } else {
                                            let got = if !probe_dims.is_global_only() {
                                                db.recall_lexical_dims(&probe, 1, &probe_dims)
                                            } else {
                                                db.recall_lexical_scoped(&probe, 1, &probe_scope)
                                            };
                                            got.ok()
                                                .and_then(|h| h.into_iter().next())
                                                .filter(|h| h.text == itext)
                                                .map(|h| h.key)
                                        }
                                    } else {
                                        let refs: Vec<&str> =
                                            ents.iter().map(|s| s.as_str()).collect();
                                        let got = if !probe_dims.is_global_only() {
                                            db.recall_entities_dims(&refs, 1, &probe_dims)
                                        } else {
                                            db.recall_entities_scoped(&refs, 1, &probe_scope)
                                        };
                                        got.ok()
                                            .and_then(|h| h.into_iter().next())
                                            .filter(|h| h.text == itext)
                                            .map(|h| h.key)
                                    }
                                };
                                if let Some(ek) = existing.clone() {
                                    match if_exists {
                                        "reject" => {
                                            results.push(json!({"index": mi, "skipped": true, "existing_key": ek,
                                                "reason": "memória equivalente já existe (if_exists=reject)"}));
                                            skipped += 1;
                                            continue;
                                        }
                                        "reinforce" => match db.reinforce(&ek, 0.1) {
                                            Ok(_) => {
                                                results.push(json!({"index": mi, "reinforced": true, "existing_key": ek}));
                                                wrote += 1;
                                                continue;
                                            }
                                            Err(e) => {
                                                results.push(json!({"index": mi, "error": mcp_actionable_error(e)}));
                                                failed += 1;
                                                continue;
                                            }
                                        },
                                        _ => {} // supersede cai no write normal abaixo
                                    }
                                }
                                // dispatch recursivo: roda o handler single
                                // com os params merged (reuso da MESMA lógica).
                                match remember_one(
                                    &mut db,
                                    &merged,
                                    embedder.as_deref(),
                                    embedder_model_id.as_deref(),
                                ) {
                                    Ok(RememberOneResult::Written { out, semantic }) => {
                                        let indexed = if semantic { "semantic" } else { "lexical" };
                                        let sk = out.storage_key.clone();
                                        results.push(json!({"index": mi, "storage_key": sk, "indexed": indexed}));
                                        wrote += 1;
                                        // supersede explícito: se o probe achou
                                        // equivalente e o modo é supersede,
                                        // marca o velho Superseded apontando p/ o novo.
                                        if if_exists == "supersede" {
                                            if let Some(ek) = existing {
                                                let _ = db.supersede(&ek, &sk);
                                            }
                                        }
                                    }
                                    Ok(RememberOneResult::Conflict { current_version }) => {
                                        // escrita condicional recusou: nao e falha,
                                        // e "pulada com motivo" — o chamador ve
                                        // contra qual versao perdeu.
                                        results.push(json!({
                                            "index": mi,
                                            "written": false,
                                            "conflict": {"current_version": current_version},
                                        }));
                                        skipped += 1;
                                    }
                                    Err(e) => {
                                        results.push(
                                            json!({"index": mi, "error": mcp_actionable_error(e)}),
                                        );
                                        failed += 1;
                                    }
                                }
                            }
                            let structured = json!({"wrote": wrote, "skipped": skipped, "failed": failed, "results": results});
                            let prose = format!(
                                "batch remember: {} gravadas, {} puladas, {} falhas",
                                wrote, skipped, failed
                            );
                            send(&json!({"jsonrpc":"2.0","id":id,"result":
                                mcp_tool_result(&prose, structured, false)}));
                            continue;
                        }
                        let text = args["text"].as_str().unwrap_or("");
                        if text.is_empty() {
                            send(&error_response(&id, -32602, "parametro 'text' obrigatorio"));
                            continue;
                        }
                        // v1.2.0: single remember delega ao MESMO remember_one
                        // do batch (regra copiada diverge — lição v1.1.25).
                        match remember_one(
                            &mut db,
                            args,
                            embedder.as_deref(),
                            embedder_model_id.as_deref(),
                        ) {
                            Ok(RememberOneResult::Written { out, semantic }) => {
                                let indexed = if semantic { "semantic" } else { "lexical" };
                                let structured = json!({
                                    "storage_key": out.storage_key,
                                    "companion_key": out.companion_key,
                                    "scope": out.scope,
                                    "entities": out.entities,
                                    "content_type": out.content_type,
                                    "recall_hint": out.recall_hint,
                                    "indexed": indexed
                                });
                                let prose = format!(
                                    "memoria armazenada ({})\nindexed={indexed}\nscope={:?}\n{}",
                                    out.storage_key, out.scope, out.recall_hint
                                );
                                send(&json!({"jsonrpc":"2.0","id":id,"result":
                                    mcp_tool_result(&prose, structured, false)}));
                            }
                            Ok(RememberOneResult::Conflict { current_version }) => {
                                // v1.5.9: escrita condicional recusou. `isError`
                                // false de proposito — corrida perdida e resultado,
                                // nao falha; `written:false` torna isso explicito.
                                let structured = json!({
                                    "written": false,
                                    "conflict": {"current_version": current_version},
                                });
                                let prose = match &current_version {
                                    Some(v) => format!("nao gravado: a versao corrente e {v}"),
                                    None => "nao gravado: a memoria nao existe".to_string(),
                                };
                                send(&json!({"jsonrpc":"2.0","id":id,"result":
                                    mcp_tool_result(&prose, structured, false)}));
                            }
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":e}],"isError":true}})),
                        }
                    }
                    "remember_episodic" => {
                        let user = args["user"].as_str().unwrap_or("");
                        let response = args["response"].as_str().unwrap_or("");
                        if user.is_empty() || response.is_empty() {
                            send(&error_response(
                                &id,
                                -32602,
                                "parametros 'user' e 'response' obrigatorios",
                            ));
                            continue;
                        }
                        let now = args["now"].as_u64().unwrap_or_else(|| {
                            std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map(|d| d.as_millis() as u64)
                                .unwrap_or(0)
                        });
                        let dims = neural_sgdb::ScopeDims::from_args(
                            args["scope_user"].as_str().or(args["scope"].as_str()),
                            args["scope_agent"].as_str(),
                            args["scope_app"].as_str(),
                            args["scope_run"].as_str(),
                        );
                        let written = match &dims {
                            Some(d) => db.remember_episodic_scoped(user, response, now, d),
                            None => db.remember_episodic(user, response, now),
                        };
                        match written {
                            Ok((ku, ka)) => {
                                // v1.6.0 (friccao #2): as keys iam SO na prosa;
                                // o consumidor tinha de parsear texto para achar
                                // `md/L2/<ts>/u` e `/a`. `structuredContent` aditivo.
                                let prose = format!(
                                    "episodio verbatim armazenado:\nuser: {ku}\nasst: {ka}"
                                );
                                send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                    "content":[{"type":"text","text":prose}],
                                    "structuredContent":{"user_key":ku,"asst_key":ka},
                                    "isError":false}}))
                            }
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                        }
                    }
                    "recall" => {
                        // v1.5.6 — cold-start em UM round trip. O host nao sabe em
                        // que escopo a memoria mora; em vez de N chamadas (uma por
                        // probe do nsgdb://session) este modo varre os MESMOS probes
                        // e devolve os hits com o scope de origem. null-scoping
                        // intacto: o recall normal continua vendo so o seu escopo.
                        if args["all_scopes"].as_bool().unwrap_or(false) {
                            let query = args["query"].as_str().unwrap_or("");
                            if query.is_empty() {
                                send(
                                    &json!({"jsonrpc":"2.0","id":id,"result":mcp_param_error_result(
                                    "all_scopes=true exige query: e uma varredura LEXICAL pelos escopos descobertos")}),
                                );
                                continue;
                            }
                            if args["path"].as_str().is_some_and(|p| !p.is_empty())
                                || args["entities"].as_array().is_some_and(|a| !a.is_empty())
                            {
                                send(
                                    &json!({"jsonrpc":"2.0","id":id,"result":mcp_param_error_result(
                                    "all_scopes e exclusivo com path=/entities=: ele ja varre os escopos descobertos")}),
                                );
                                continue;
                            }
                            if matches!(
                                args["mode"].as_str(),
                                Some("semantic" | "hybrid" | "causal")
                            ) || has_caller_embedding(args)
                            {
                                send(
                                    &json!({"jsonrpc":"2.0","id":id,"result":mcp_param_error_result(
                                    "all_scopes so faz varredura LEXICAL por escopo; passe mode=lexical sem embedding=")}),
                                );
                                continue;
                            }
                            let k = args["k"].as_u64().unwrap_or(5).max(1) as usize;
                            let mut rows: Vec<(String, neural_sgdb::Hit)> = Vec::new();
                            let mut scanned: Vec<String> = Vec::new();
                            let mut errors: Vec<String> = Vec::new();
                            for (label, _) in db.scope_probes().unwrap_or_default().legacy {
                                if label.is_empty() {
                                    continue;
                                }
                                match db.recall_lexical_scoped(query, k, &label) {
                                    Ok(hs) => {
                                        scanned.push(label.clone());
                                        for h in hs {
                                            rows.push((label.clone(), h));
                                        }
                                    }
                                    Err(e) => errors.push(format!("{label}: {e:?}")),
                                }
                            }
                            for d in db.scope_dim_descriptors().unwrap_or_default() {
                                let filter = ScopeFilter {
                                    user: (!d.user.is_empty()).then(|| d.user.clone()),
                                    agent: (!d.agent.is_empty()).then(|| d.agent.clone()),
                                    app: (!d.app.is_empty()).then(|| d.app.clone()),
                                    run: (!d.run.is_empty()).then(|| d.run.clone()),
                                };
                                match db.recall_lexical_dims(query, k, &filter) {
                                    Ok(hs) => {
                                        scanned.push(d.display.clone());
                                        for h in hs {
                                            rows.push((d.display.clone(), h));
                                        }
                                    }
                                    Err(e) => errors.push(format!("{}: {e:?}", d.display)),
                                }
                            }
                            // dedup por key (legacy e dims podem trazer o mesmo doc)
                            // + ordem deterministica: dist asc, key asc, scope asc.
                            rows.sort_by(|a, b| {
                                a.1.dist
                                    .total_cmp(&b.1.dist)
                                    .then(a.1.key.cmp(&b.1.key))
                                    .then(a.0.cmp(&b.0))
                            });
                            let mut seen: Vec<String> = Vec::new();
                            rows.retain(|(_, h)| {
                                if seen.iter().any(|s| s == &h.key) {
                                    false
                                } else {
                                    seen.push(h.key.clone());
                                    true
                                }
                            });
                            let total = rows.len();
                            rows.truncate(k.saturating_mul(4).max(k));
                            let mut with_hits: Vec<(String, usize)> = Vec::new();
                            for (s, _) in &rows {
                                match with_hits.iter_mut().find(|(x, _)| x == s) {
                                    Some(e) => e.1 += 1,
                                    None => with_hits.push((s.clone(), 1)),
                                }
                            }
                            let text = if rows.is_empty() {
                                let mut m = format!(
                                    "0 hits em {} escopo(s) varrido(s) (mode=lexical)",
                                    scanned.len()
                                );
                                if !errors.is_empty() {
                                    m.push_str(&format!("; erros: {}", errors.join("; ")));
                                }
                                m.push_str("; use health(view=tensions) p/ ver onde ha memoria");
                                m
                            } else {
                                rows.iter()
                                    .map(|(_, h)| fmt_hit(h))
                                    .collect::<Vec<_>>()
                                    .join("\n")
                            };
                            let structured = json!({
                                "hit_count": rows.len(),
                                "total_before_cap": total,
                                "scopes_scanned": scanned,
                                "scopes_with_hits": with_hits.iter().map(|(s, n)| json!({"scope": s, "hits": n})).collect::<Vec<_>>(),
                                "truncated": total > rows.len(),
                                // all_scopes e SEMPRE lexical por desenho (varre
                                // escopos com BM25); declarar no retorno evita
                                // o consumidor interpretar como hybrid.
                                "mode": "lexical",
                                "all_scopes": true,
                                "note": "all_scopes e lexical-only: cada escopo e varrido com BM25 (sem embedding); hits trazem o scope de origem",
                                "errors": errors,
                                "hits": rows.iter().map(|(s, h)| {
                                    let mut v = hit_json(h);
                                    v["scope"] = json!(s);
                                    v
                                }).collect::<Vec<_>>()
                            });
                            send(&json!({"jsonrpc":"2.0","id":id,"result":
                                mcp_tool_result(&text, structured, false)}));
                            continue;
                        }
                        // v1.5.0 (trigger rules): `path=` e o caminho do arquivo
                        // em foco — o core resolve as regras globais que casam e
                        // recalla pelos namespaces delas. `query` NAO e exigido
                        // nesse modo (a ativacao e por ENTITY, nao por termo).
                        if let Some(path) = args["path"].as_str().filter(|p| !p.is_empty()) {
                            // v1.5.6: as recusas desta rota usam o MESMO envelope
                            // de tool (isError + structuredContent) do resto da
                            // Fase 1 — antes saiam como erro JSON-RPC e o
                            // consumidor via dois formatos na mesma tool.
                            if args["entities"].as_array().is_some_and(|a| !a.is_empty()) {
                                send(
                                    &json!({"jsonrpc":"2.0","id":id,"result":mcp_param_error_result(
                                    "use 'entities' OU 'path': os dois juntos nao tem semantica definida (o path resolve entities por conta propria)")}),
                                );
                                continue;
                            }
                            // o path= e o caminho de ENTIDADES: um vetor (ou um
                            // mode vetorial) junto dele seria ignorado em
                            // silencio — recusa em voz alta (a doutrina da casa).
                            let vec_mode = matches!(
                                args["mode"].as_str(),
                                Some("semantic" | "hybrid" | "causal")
                            );
                            if vec_mode || has_caller_embedding(args) {
                                send(
                                    &json!({"jsonrpc":"2.0","id":id,"result":mcp_param_error_result(
                                    "path= usa o retrieval por ENTIDADES (1-hop): nao aceita embedding=/mode=semantic|hybrid|causal — remova o vetor ou use entities= explicitamente")}),
                                );
                                continue;
                            }
                            let k = args["k"].as_u64().unwrap_or(5) as usize;
                            if k == 0 {
                                send(
                                    &json!({"jsonrpc":"2.0","id":id,"result":mcp_param_error_result(
                                    "k=0 e invalido: para sondar existencia use k=1 e leia hits[] (vazio = nao havia nada)")}),
                                );
                                continue;
                            }
                            let namespaces = match db.namespaces_for_path(path) {
                                Ok(ns) => ns,
                                Err(e) => {
                                    send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                        "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}}));
                                    continue;
                                }
                            };
                            // v1.5.6: o `scope=` e as dims do host VALEM aqui.
                            // Antes a rota chamava o recall global de caminho e
                            // descartava o filtro — a memoria escopada (o caso
                            // normal de workspace) era invisivel ao
                            // `recall(path=)`, mesmo com o escopo certo na mao.
                            let scope = db.resolve_scope_param(args["scope"].as_str());
                            let dims_filter = mcp_scope_filter(args);
                            let retrieved = if !dims_filter.is_global_only() {
                                db.recall_for_path_dims(path, k, &dims_filter)
                            } else if !scope.is_empty() {
                                db.recall_for_path_scoped(path, k, &scope)
                            } else {
                                db.recall_for_path(path, k)
                            };
                            let mut hits = match retrieved {
                                Ok(h) => h,
                                Err(e) => {
                                    send(
                                        &json!({"jsonrpc":"2.0","id":id,"result":mcp_core_error_result(&e)}),
                                    );
                                    continue;
                                }
                            };
                            if let Some(mb) = args["max_payload_bytes"].as_u64() {
                                preview_text(&mut hits, mb as usize);
                            }
                            let zero_hit_hint = if hits.is_empty() {
                                let base = if namespaces.is_empty() {
                                    Some(format!(
                                        "nenhuma trigger rule casa com '{path}' (registre: curate op=set_trigger)"
                                    ))
                                } else {
                                    zero_hit_scope_hint(&mut db)
                                };
                                base
                            } else {
                                None
                            };
                            let json_fmt = args["format"].as_str().unwrap_or("") == "json";
                            // sem regra que case != regra que casou sem hit: as
                            // duas vazio, mas a CAUSA e diferente e o consumidor
                            // precisa distinguir (nao inventamos evidencia).
                            let text = if json_fmt {
                                hits_json(&hits)
                            } else if namespaces.is_empty() {
                                format!("nenhuma regra de ativacao casa com '{path}' (registre com curate op=set_trigger)")
                            } else if hits.is_empty() {
                                // o filtro efetivo entra na CAUSA: "sem hit" com um
                                // scope na mao nao e o mesmo que sem regra.
                                let filter_note = if !scope.is_empty() {
                                    format!(" (filtro: scope=\"{scope}\")")
                                } else if !dims_filter.is_global_only() {
                                    " (filtro: scope_user/agent/app/run)".to_string()
                                } else {
                                    String::new()
                                };
                                format!("regras casaram com '{path}' ({}) mas nenhuma memoria carrega esses namespaces{filter_note}", namespaces.join(", "))
                            } else {
                                hits.iter().map(fmt_hit).collect::<Vec<_>>().join("\n")
                            };
                            // `hits` no structuredContent: mesma forma do
                            // recall (quem le o JSON nao depende da prosa).
                            let mut structured = json!({
                                "hits": hits.iter().map(hit_json).collect::<Vec<_>>(),
                                "hit_count": hits.len(),
                                "path": path,
                                "hint": zero_hit_hint,
                                "namespaces": namespaces,
                                "activated": !namespaces.is_empty(),
                                "mode": "entities",
                                "scope": scope,
                                "scope_dims": {
                                    "user": dims_filter.user,
                                    "agent": dims_filter.agent,
                                    "app": dims_filter.app,
                                    "run": dims_filter.run
                                },
                                "filter_applied": !scope.is_empty() || !dims_filter.is_global_only()
                            });
                            if hits.is_empty() {
                                structured["scopes_with_memory"] =
                                    json!(scope_memory_counts(&mut db));
                            }
                            send(
                                &json!({"jsonrpc":"2.0","id":id,"result":mcp_tool_result(&text, structured, false)}),
                            );
                            continue;
                        }
                        let query = args["query"].as_str().unwrap_or("");
                        let k = args["k"].as_u64().unwrap_or(5) as usize;
                        if query.is_empty() {
                            send(&error_response(
                                &id,
                                -32602,
                                "parametro 'query' obrigatorio",
                            ));
                            continue;
                        }
                        // v1.1.28 (D6): k=0 é erro tipado, não "sucesso vazio" —
                        // o consumidor precisa distinguir "não havia nada" de
                        // "pediu nada".
                        if k == 0 {
                            send(&error_response(&id, -32602,
                                "k=0 é inválido: para sondar existência use k=1 e leia hits[] (vazio = não havia nada)"));
                            continue;
                        }
                        let mode = match resolve_retrieval_mode(args, &embedder_effective) {
                            Ok(m) => m,
                            Err(e) => {
                                send(&json!({"jsonrpc":"2.0","id":id,"result":mcp_error_result(
                                    &e, mcp_param_error_data(&e))}));
                                continue;
                            }
                        };
                        let emb = if mode == "lexical" {
                            Vec::new()
                        } else {
                            match embed_for(embedder.as_deref(), query, args) {
                                Ok(e) => e,
                                Err(e) => {
                                    send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                        "content":[{"type":"text","text":mcp_actionable_error(&e)}],"isError":true,"structuredContent":mcp_param_error_data(&e)}}));
                                    continue;
                                }
                            }
                        };
                        // v1.1.3 S5 — paginação LAZY: computa só o que a página
                        // pede. Antes buscava top-100 fixo e paginava sobre ele
                        // (custo fixo + teto artificial de 100 hits). Top-k é
                        // determinístico (score, key) — top-(off+size) da busca
                        // completa = os mesmos itens de top-100, então a página
                        // fatia o prefixo correto sem custo extra.
                        let size = args["pageSize"].as_u64().unwrap_or(k as u64).max(1) as usize;
                        let off = args["cursor"]
                            .as_str()
                            .and_then(|c| c.parse::<usize>().ok())
                            .unwrap_or(0);
                        // +1 = hit "sentinela" além da página: sem ele, uma
                        // página exatamente preenchida pareceria a última
                        // (paginate usa items.len() como "conjunto inteiro").
                        let need = off.saturating_add(size).saturating_add(1);
                        // v1.1.4 item 7 — scope: explícito ou default (env/core).
                        let scope = db.resolve_scope_param(args["scope"].as_str());
                        // v1.1.26: as dims anunciadas no schema chegam aqui
                        // (o no-op silencioso era o bug).
                        let dims_filter = mcp_scope_filter(args);
                        // v1.5.8: `explain=true` devolve, por hit, de QUAL
                        // stream RRF veio cada voto. So a fusao tem streams
                        // para explicar — nos outros modos o pedido seria um
                        // no-op silencioso (a familia de bug do v1.1.23).
                        let explain = args["explain"].as_bool().unwrap_or(false);
                        if explain && mode != "hybrid" {
                            send(&error_response(
                                &id,
                                -32602,
                                "explain=true exige mode=hybrid (so o RRF tem streams para explicar)",
                            ));
                            continue;
                        }
                        let mut rrf_by_key: std::collections::HashMap<
                            String,
                            neural_sgdb::RrfBreakdown,
                        > = std::collections::HashMap::new();
                        let explained = if explain {
                            let pairs = if scope.is_empty() {
                                db.recall_hybrid_rrf_explained(&emb, query, need)
                            } else {
                                db.recall_hybrid_rrf_explained_scoped(&emb, query, need, &scope)
                            };
                            match pairs {
                                Ok(v) => {
                                    for (h, br) in v.iter() {
                                        rrf_by_key.insert(h.key.clone(), *br);
                                    }
                                    Some(v.into_iter().map(|(h, _)| h).collect::<Vec<_>>())
                                }
                                Err(e) => {
                                    send(&json!({"jsonrpc":"2.0","id":id,"result":
                                        mcp_core_error_result(&e)}));
                                    continue;
                                }
                            }
                        } else {
                            None
                        };
                        let all = if let Some(v) = explained {
                            v
                        } else {
                            match recall_for_mcp(
                                &mut db,
                                &mode,
                                &scope,
                                &dims_filter,
                                &emb,
                                query,
                                need,
                            ) {
                                Ok(h) => h,
                                // falha de storage/corrupcao NAO e "sem memoria": o
                                // erro sobe tipado (code/retryable) em vez de virar
                                // um top-k vazio silencioso.
                                Err(e) => {
                                    send(&json!({"jsonrpc":"2.0","id":id,"result":
                                    mcp_core_error_result(&e)}));
                                    continue;
                                }
                            }
                        };
                        let (mut page, next) = paginate(&all, args["cursor"].as_str(), size);
                        // explain implica payload estruturado: em prosa o
                        // breakdown nao teria onde caber.
                        let json_fmt = explain || args["format"].as_str().unwrap_or("") == "json";
                        let hits_value: Value = if explain {
                            json!(page
                                .iter()
                                .map(|h| hit_json_explained(h, rrf_by_key.get(&h.key)))
                                .collect::<Vec<_>>())
                        } else {
                            json!(page.iter().map(hit_json).collect::<Vec<_>>())
                        };
                        // v1.2.0 (b): preview opt-in — default = full (compat).
                        if let Some(mb) = args["max_payload_bytes"].as_u64() {
                            preview_text(&mut page, mb as usize);
                        }
                        // v1.4.4 (Lote D): `mode=causal` projeta o page com a
                        // trilha. Computado UMA vez (a lineage custa uma leitura
                        // de versao por hit) e reusado na prosa E no estruturado.
                        let causal_depth = args["causal_depth"].as_u64().unwrap_or(4) as usize;
                        let causal_rows_json = if mode == "causal" {
                            Some(causal_rows(&mut db, &page, causal_depth))
                        } else {
                            None
                        };
                        let empty_hint = if page.is_empty() {
                            db.recall_empty_hint(&scope, &mode)
                        } else {
                            None
                        };
                        let text = if json_fmt {
                            match &causal_rows_json {
                                Some(rows) => json!({ "hits": rows }).to_string(),
                                None => hits_value.to_string(),
                            }
                        } else if page.is_empty() {
                            empty_hint
                                .clone()
                                .unwrap_or_else(|| "nenhuma memoria similar encontrada".into())
                        } else if mode == "causal" {
                            causal_prose(&mut db, &page, causal_depth)
                        } else {
                            page.iter().map(fmt_hit).collect::<Vec<_>>().join("\n")
                        };
                        // O filtro efetivo e reportado: quem pediu `scope_run`
                        // tem de ver que o pedido foi atendido (e nao que o
                        // `scope` legado venceu por acaso).
                        let filter_echo = json!({
                            "user": dims_filter.user,
                            "agent": dims_filter.agent,
                            "app": dims_filter.app,
                            "run": dims_filter.run
                        });
                        // Triagem #2 ISSUE 3: `truncated` declara o corte em
                        // relação ao pool — hit_count sozinho nao distingue
                        // "20 de 20" de "20 de 65".
                        let route = if !dims_filter.is_global_only() {
                            if mode == "lexical" {
                                "lexical_dims"
                            } else {
                                "semantic_dims"
                            }
                        } else if !scope.is_empty() {
                            if mode == "lexical" {
                                "lexical_scope"
                            } else if mode == "hybrid" {
                                "hybrid_scope"
                            } else {
                                "semantic_scope"
                            }
                        } else if mode == "causal" {
                            "causal_semantic"
                        } else {
                            mode.as_str()
                        };
                        let status = recall_route(
                            &mode,
                            route,
                            page.len(),
                            scope_filter_echo(&scope, &dims_filter),
                        );
                        let mut structured = if json_fmt {
                            match &causal_rows_json {
                                Some(rows) => {
                                    json!({"hits": rows, "scope": scope, "mode": mode, "scope_dims": filter_echo, "truncated": next.is_some(), "recall": status})
                                }
                                None => {
                                    json!({"hits": hits_value, "scope": scope, "mode": mode, "scope_dims": filter_echo, "truncated": next.is_some(), "recall": status})
                                }
                            }
                        } else {
                            // `hits` SEMPRE no structuredContent (nao so com
                            // format=json): o consumidor maquina nao depende de
                            // lembrar o flag para achar o array. Projetado do
                            // page JA com preview/causal (o `hits_value` acima
                            // e anterior ao preview e sem ancestry).
                            let hits_after: Value = match &causal_rows_json {
                                Some(rows) => json!(rows),
                                None => json!(page.iter().map(hit_json).collect::<Vec<_>>()),
                            };
                            json!({"hits": hits_after, "hit_count": page.len(), "scope": scope, "mode": mode, "scope_dims": filter_echo, "truncated": next.is_some(), "recall": status})
                        };
                        // v1.8.4 (friccao DX): 0 hits tambem explica em JSON —
                        // o consumidor maquina nao deve depender da prosa para
                        // saber que ha memoria em outro escopo.
                        if page.is_empty() {
                            if let Some(h) = &empty_hint {
                                structured["hint"] = json!(h);
                            }
                            structured["scopes_with_memory"] = json!(scope_memory_counts(&mut db));
                        }
                        let mut result = mcp_tool_result(&text, structured, false);
                        if let Some(n) = next {
                            result["nextCursor"] = json!(n);
                        }
                        send(&json!({"jsonrpc":"2.0","id":id,"result":result}));
                    }
                    "rag_context" => {
                        let query = args["query"].as_str().unwrap_or("");
                        let k = args["k"].as_u64().unwrap_or(3) as usize;
                        if query.is_empty() {
                            send(&error_response(
                                &id,
                                -32602,
                                "parametro 'query' obrigatorio",
                            ));
                            continue;
                        }
                        let mode = match resolve_retrieval_mode(args, &embedder_effective) {
                            Ok(m) => m,
                            Err(e) => {
                                send(&json!({"jsonrpc":"2.0","id":id,"result":mcp_error_result(
                                    &e, mcp_param_error_data(&e))}));
                                continue;
                            }
                        };
                        let emb = if mode == "lexical" {
                            Vec::new()
                        } else {
                            match embed_for(embedder.as_deref(), query, args) {
                                Ok(e) => e,
                                Err(e) => {
                                    send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                        "content":[{"type":"text","text":mcp_actionable_error(&e)}],"isError":true,"structuredContent":mcp_param_error_data(&e)}}));
                                    continue;
                                }
                            }
                        };
                        let json_fmt = args["format"].as_str().unwrap_or("") == "json";
                        let rerank = args["rerank"].as_bool().unwrap_or(false);
                        let filter = mcp_scope_filter(args);
                        // v1.5.x (Fase 1 do docs/PLAN.md): TODA falha de recall
                        // sai como erro tipado com `structuredContent`. Antes,
                        // lexical/hybrid faziam `.unwrap_or_default()` (falha de
                        // storage virava "nenhum contexto recuperado" — o
                        // consumidor lia ausencia de evidencia onde houve falha
                        // de leitura) e o `isError` do caminho default era
                        // INFERIDO de substring do texto. Agora o envelope e um
                        // so e a rota vem declarada.
                        let out = match mode.as_str() {
                            "causal" => {
                                // o filtro de scope vem do `recall_for_mcp`
                                // (o `recall_causal` do core nao filtra -
                                // null-scoping e doutrina, nao opcao).
                                let depth = args["causal_depth"].as_u64().unwrap_or(4) as usize;
                                recall_for_mcp(&mut db, "semantic", "", &filter, &emb, query, k)
                                    .map(|hits| (String::new(), hits, "causal_semantic"))
                                    .map(|(_, hits, route)| {
                                        let text = if json_fmt {
                                            json!({"hits": causal_rows(&mut db, &hits, depth)})
                                                .to_string()
                                        } else if hits.is_empty() {
                                            "nenhum contexto recuperado".to_string()
                                        } else {
                                            causal_prose(&mut db, &hits, depth)
                                        };
                                        (text, hits, route)
                                    })
                            }
                            _ => rag_context_for_mcp(&mut db, &mode, &emb, query, k, rerank).map(
                                |(context, hits, route)| {
                                    let text = if json_fmt {
                                        hits_json(&hits)
                                    } else if hits.is_empty() {
                                        "nenhum contexto recuperado".to_string()
                                    } else if mode == "semantic" {
                                        context
                                    } else {
                                        hits.iter().map(fmt_hit).collect::<Vec<_>>().join("\n")
                                    };
                                    (text, hits, route)
                                },
                            ),
                        };
                        let (mut result_text, mut hits, route) = match out {
                            Ok(v) => v,
                            Err(e) => {
                                send(&json!({"jsonrpc":"2.0","id":id,"result":
                                    mcp_core_error_result(&e)}));
                                continue;
                            }
                        };
                        // v1.7.0: recall ADAPTATIVO exposto por flag (default
                        // off — escalar o pool muda a ORDEM; ver AdaptiveRecall).
                        let adaptive_echo: Option<Value> = if args["adaptive"]
                            .as_bool()
                            .unwrap_or(false)
                        {
                            let max_ov =
                                args["adaptive_max_oversample"].as_u64().unwrap_or(8).max(1)
                                    as usize;
                            let scoped = args["scope"]
                                .as_str()
                                .or(args["scope_user"].as_str())
                                .filter(|s| !s.is_empty());
                            let ar = match scoped {
                                Some(s) => db.recall_adaptive_scoped(&emb, k, max_ov, s),
                                None => db.recall_adaptive(&emb, k, max_ov),
                            };
                            match ar {
                                Ok(ar) => {
                                    result_text = if args["format"].as_str() == Some("json") {
                                        hits_json(&ar.hits)
                                    } else if ar.hits.is_empty() {
                                        "nenhum contexto recuperado".to_string()
                                    } else {
                                        ar.hits.iter().map(fmt_hit).collect::<Vec<_>>().join("\n")
                                    };
                                    hits = ar.hits;
                                    Some(json!({
                                        "oversample_used": ar.oversample_used,
                                        "escalations": ar.escalations,
                                        "boundary_decisive": ar.boundary_decisive,
                                    }))
                                }
                                Err(e) => {
                                    send(&json!({"jsonrpc":"2.0","id":id,"result":
                                        mcp_core_error_result(&e)}));
                                    continue;
                                }
                            }
                        } else {
                            None
                        };
                        let recall =
                            recall_route(&mode, route, hits.len(), scope_filter_echo("", &filter));
                        let structured = match &adaptive_echo {
                            Some(echo) => json!({
                                "context": result_text,
                                "recall": recall,
                                "adaptive": echo
                            }),
                            None => json!({"context": result_text, "recall": recall}),
                        };
                        send(&json!({"jsonrpc":"2.0","id":id,"result":
                            mcp_tool_result(&result_text, structured, false)}));
                    }
                    "recall_temporal" => {
                        let query = args["query"].as_str().unwrap_or("");
                        let at = args["at"].as_u64().unwrap_or(0);
                        let k = args["k"].as_u64().unwrap_or(5) as usize;
                        if query.is_empty() || at == 0 {
                            send(&error_response(
                                &id,
                                -32602,
                                "parametros 'query' e 'at' obrigatorios",
                            ));
                            continue;
                        }
                        let emb = match embed_for(embedder.as_deref(), query, args) {
                            Ok(e) => e,
                            Err(e) => {
                                send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                    "content":[{"type":"text","text":mcp_actionable_error(&e)}],"isError":true,"structuredContent":mcp_param_error_data(&e)}}));
                                continue;
                            }
                        };
                        let w_sem = args["w_sem"].as_f64().unwrap_or(1.0) as f32;
                        let w_time = args["w_time"].as_f64().unwrap_or(10.0) as f32;
                        let scope = args["scope"].as_str().unwrap_or("");
                        // v1.1.26: dims nao tem rota neste sub-modo — recusa
                        // explicita em vez de responder o pool global.
                        if !mcp_scope_filter(args).is_global_only() {
                            send(&json!({"jsonrpc":"2.0","id":id,"result":mcp_tool_result(
                                ERR_DIMS_TEMPORAL, json!({"error": ERR_DIMS_TEMPORAL}), true)}));
                            continue;
                        }
                        // Triagem #2 ISSUES 3/4/5: sentinela k+1 + paginação,
                        // structuredContent SEMPRE (inclusive vazio/erro) e
                        // format=json vale no vazio — "[]" nunca prosa.
                        let size = args["pageSize"].as_u64().unwrap_or(k as u64).max(1) as usize;
                        let off = args["cursor"]
                            .as_str()
                            .and_then(|c| c.parse::<usize>().ok())
                            .unwrap_or(0);
                        let need = off.saturating_add(size).saturating_add(1);
                        let hits = if scope.is_empty() {
                            db.recall_temporal(&emb, need, at, w_sem, w_time)
                        } else {
                            db.recall_temporal_scoped(&emb, need, at, w_sem, w_time, scope)
                        };
                        match hits {
                            Ok(hs) => {
                                let (page, next) = paginate(&hs, args["cursor"].as_str(), size);
                                let json_fmt = args["format"].as_str().unwrap_or("") == "json";
                                let text = if json_fmt {
                                    hits_json(&page)
                                } else if page.is_empty() {
                                    "nenhuma memoria valida em at".into()
                                } else {
                                    page.iter().map(fmt_hit).collect::<Vec<_>>().join("\n")
                                };
                                let structured = json!({
                                    "hits": page.iter().map(hit_json).collect::<Vec<_>>(),
                                    "scope": scope,
                                    "mode": "temporal",
                                    "at": at,
                                    "hit_count": page.len(),
                                    "truncated": next.is_some()
                                });
                                let mut result = mcp_tool_result(&text, structured, false);
                                if let Some(n) = next {
                                    result["nextCursor"] = json!(n);
                                }
                                send(&json!({"jsonrpc":"2.0","id":id,"result":result}))
                            }
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                        }
                    }
                    "recall_entities" => {
                        let entities: Vec<&str> = args["entities"]
                            .as_array()
                            .map(|a| a.iter().filter_map(|e| e.as_str()).collect())
                            .unwrap_or_default();
                        if entities.is_empty() {
                            send(&error_response(
                                &id,
                                -32602,
                                "parametro 'entities' obrigatorio (lista nao-vazia)",
                            ));
                            continue;
                        }
                        let k = args["k"].as_u64().unwrap_or(5) as usize;
                        let scope = args["scope"].as_str().unwrap_or("");
                        let historical = args["historical"].as_bool().unwrap_or(false);
                        let dims_filter = mcp_scope_filter(args);
                        // Triagem #2 ISSUES 3/4/5: sentinela k+1 + paginação
                        // (o corte era invisível: sem cursor/total/flag),
                        // structuredContent SEMPRE (o routing recall+entities
                        // respondia só content[0].text) e format=json vale no
                        // vazio — "[]", nunca prosa.
                        let size = args["pageSize"].as_u64().unwrap_or(k as u64).max(1) as usize;
                        let off = args["cursor"]
                            .as_str()
                            .and_then(|c| c.parse::<usize>().ok())
                            .unwrap_or(0);
                        let need = off.saturating_add(size).saturating_add(1);
                        let hits = if !dims_filter.is_global_only() {
                            // ADR-0010 / v1.1.14: scope_user|agent|app|run
                            db.recall_entities_dims(&entities, need, &dims_filter)
                        } else if scope.is_empty() {
                            if historical {
                                db.recall_entities_historical(&entities, need)
                            } else {
                                db.recall_entities(&entities, need)
                            }
                        } else if historical {
                            db.recall_entities_scoped_historical(&entities, need, scope)
                        } else {
                            db.recall_entities_scoped(&entities, need, scope)
                        };
                        match hits {
                            Ok(hs) => {
                                let (page, next) = paginate(&hs, args["cursor"].as_str(), size);
                                let json_fmt = args["format"].as_str().unwrap_or("") == "json";
                                let text = if json_fmt {
                                    hits_json(&page)
                                } else if page.is_empty() {
                                    "nenhuma memoria com essas entidades".into()
                                } else {
                                    page.iter().map(fmt_hit).collect::<Vec<_>>().join("\n")
                                };
                                let zero_hit_hint = if hs.is_empty() {
                                    let scope_hint = zero_hit_scope_hint(&mut db);
                                    // entities sem scope ve SO globais (null-scoping):
                                    // dizer isso evita ler o 0 como "nao existe".
                                    let scoped_note = if scope.is_empty()
                                        && dims_filter.is_global_only()
                                    {
                                        Some("busca sem scope ve SO memoria global (null-scoping): passe scope= ou scope_user/agent/app/run se a memoria for escopada")
                                    } else {
                                        None
                                    };
                                    match (scope_hint, scoped_note) {
                                        (Some(a), Some(b)) => Some(format!("{a}; {b}")),
                                        (a, b) => a.or(b.map(str::to_string)),
                                    }
                                } else {
                                    None
                                };
                                let mut structured = json!({
                                    "hits": page.iter().map(hit_json).collect::<Vec<_>>(),
                                    "entities": entities,
                                    "hint": zero_hit_hint,
                                    "scope": scope,
                                    "mode": "entities",
                                    "hit_count": page.len(),
                                    "truncated": next.is_some()
                                });
                                if hs.is_empty() {
                                    structured["scopes_with_memory"] =
                                        json!(scope_memory_counts(&mut db));
                                }
                                let mut result = mcp_tool_result(&text, structured, false);
                                if let Some(n) = next {
                                    result["nextCursor"] = json!(n);
                                }
                                send(&json!({"jsonrpc":"2.0","id":id,"result":result}))
                            }
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                        }
                    }
                    // ---- Ledger de negativos (v1.1.24 item 7, ADR-0014) ----
                    // Shape JSON PROPRIO: nao e a lista de hits do `format=json`
                    // (compat: quem parseia hits nao ve campo novo nenhum).
                    "recall_absences" => {
                        let limit = args["limit"].as_u64().unwrap_or(50) as usize;
                        let scope = args["scope_user"]
                            .as_str()
                            .or(args["scope"].as_str())
                            .unwrap_or("");
                        let scope_opt = if scope.is_empty() { None } else { Some(scope) };
                        match db.recall_absences(scope_opt, limit) {
                            Ok(list) if list.is_empty() => {
                                send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":if scope.is_empty() {
                                    String::from("nenhuma ausencia global registrada")
                                } else {
                                    format!("nenhuma ausencia registrada no scope {scope:?}")
                                }}],"isError":false}}))
                            }
                            Ok(list) => {
                                let text = if args["format"].as_str().unwrap_or("") == "json" {
                                    serde_json::to_string(&json!(list
                                        .iter()
                                        .map(|e| json!({"query":e.query,"scope":e.scope,"probes":e.probes,
                                            "first_tick":e.first_tick,"last_tick":e.last_tick}))
                                        .collect::<Vec<_>>()))
                                    .unwrap_or_else(|_| String::from("[]"))
                                } else {
                                    list.iter()
                                        .map(|e| {
                                            format!(
                                            "- {} | scope={} probes={} first={} last={} [ausencia]",
                                            e.query, e.scope, e.probes, e.first_tick, e.last_tick
                                        )
                                        })
                                        .collect::<Vec<_>>()
                                        .join("\n")
                                };
                                send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                    "content":[{"type":"text","text":text}],"isError":false}}))
                            }
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                        }
                    }
                    "note_absence" => {
                        let query = args["query"].as_str().unwrap_or("");
                        if query.trim().is_empty() {
                            send(&error_response(
                                &id,
                                -32602,
                                "parametro 'query' obrigatorio",
                            ));
                            continue;
                        }
                        let scope = args["scope_user"]
                            .as_str()
                            .or(args["scope"].as_str())
                            .unwrap_or("");
                        let now = args["now"].as_u64().unwrap_or_else(|| {
                            std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map(|d| d.as_millis() as u64)
                                .unwrap_or(0)
                        });
                        match db.note_absence(query, scope, now) {
                            Ok(probes) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":format!(
                                    "ausencia registrada (probes={probes}, scope={scope:?}) — proximo recall desta query avisa que ja foi procurada")}],
                                "isError":false}})),
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                        }
                    }
                    "forget_absence" => {
                        let query = args["query"].as_str().unwrap_or("");
                        if query.trim().is_empty() {
                            send(&error_response(
                                &id,
                                -32602,
                                "parametro 'query' obrigatorio",
                            ));
                            continue;
                        }
                        let scope = args["scope_user"]
                            .as_str()
                            .or(args["scope"].as_str())
                            .unwrap_or("");
                        match db.forget_absence(query, scope) {
                            Ok(true) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":String::from("ausencia removida")}],"isError":false}})),
                            Ok(false) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":String::from("nenhuma ausencia registrada para essa query (nada a remover)")}],"isError":false}})),
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                        }
                    }
                    "recall_ledger" => {
                        let query = args["query"].as_str().unwrap_or("");
                        if query.trim().is_empty() {
                            send(&error_response(
                                &id,
                                -32602,
                                "parametro 'query' obrigatorio",
                            ));
                            continue;
                        }
                        let k = args["k"].as_u64().unwrap_or(5) as usize;
                        let scope = args["scope_user"]
                            .as_str()
                            .or(args["scope"].as_str())
                            .unwrap_or("");
                        let scope_opt = if scope.is_empty() { None } else { Some(scope) };
                        let now = args["now"].as_u64().unwrap_or_else(|| {
                            std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map(|d| d.as_millis() as u64)
                                .unwrap_or(0)
                        });
                        match db.recall_with_ledger(query, k, scope_opt, now) {
                            Ok(r) => {
                                let absences: Vec<Value> = r
                                    .absences
                                    .iter()
                                    .map(|e| {
                                        json!({"query":e.query,"scope":e.scope,"probes":e.probes,
                                        "first_tick":e.first_tick,"last_tick":e.last_tick})
                                    })
                                    .collect();
                                let text = if args["format"].as_str().unwrap_or("") == "json" {
                                    let hits: Vec<Value> = r.hits.iter().map(hit_json).collect();
                                    serde_json::to_string(&json!({
                                        "hits": hits, "absences": absences, "recorded": r.recorded}))
                                    .unwrap_or_else(|_| String::from("{}"))
                                } else {
                                    let mut lines: Vec<String> =
                                        r.hits.iter().map(fmt_hit).collect();
                                    if lines.is_empty() {
                                        lines.push(String::from("(nenhum hit)"));
                                    }
                                    lines.push(format!(
                                        "[ledger] recorded={} ausencias={}",
                                        r.recorded,
                                        r.absences.len()
                                    ));
                                    for e in &r.absences {
                                        lines.push(format!(
                                            "  - {} probes={} first={} last={}",
                                            e.query, e.probes, e.first_tick, e.last_tick
                                        ));
                                    }
                                    lines.join("\n")
                                };
                                send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                    "content":[{"type":"text","text":text}],"isError":false}}))
                            }
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                        }
                    }
                    "explain" => {
                        let key = args["key"].as_str().unwrap_or("");
                        if key.is_empty() {
                            send(&error_response(&id, -32602, "parametro 'key' obrigatorio"));
                            continue;
                        }
                        // v1.4.4 (ISSUE 22): `full=true` junta a PROVENIENCIA
                        // COMPLETA numa chamada — o consumidor IA precisa
                        // justificar a resposta, e as pecas (linhagem, meta,
                        // clock, chain) ja existiam separadas. Nao e op novo:
                        // e o mesmo verbo com mais evidencia.
                        let full = args["full"].as_bool().unwrap_or(false);
                        match db.explain(key) {
                            Ok(ex) => {
                                let mut doc = json!({
                                    "key": ex.key, "layer": layer_label(ex.layer),
                                    "state": state_label(ex.state),
                                    "memory_id": ex.memory_id, "version_id": ex.version_id,
                                    "source": ex.source, "confidence": ex.confidence,
                                    "importance": ex.importance, "created_tick": ex.created_tick,
                                    "last_reinforced": ex.last_reinforced, "parents": ex.parents,
                                    "validity": ex.validity, "children": ex.children});
                                if full {
                                    let authority = db.authority_of(key).unwrap_or(0);
                                    let clock = db
                                        .export_record(key)
                                        .ok()
                                        .flatten()
                                        .map(|r| {
                                            json!(r
                                                .doc
                                                .clock
                                                .entries()
                                                .into_iter()
                                                .map(|(n, c)| json!({"node": n, "counter": c}))
                                                .collect::<Vec<_>>())
                                        })
                                        .unwrap_or(json!([]));
                                    let refs: Vec<Value> = db
                                        .audit_for_key(key)
                                        .unwrap_or_default()
                                        .iter()
                                        .map(|e| json!({"seq": e.seq, "op": e.op, "ts": e.ts}))
                                        .collect();
                                    let m = db.meta(key).ok().flatten();
                                    let meta_view = match &m {
                                        Some(mm) => json!({
                                            "scope": mm.scope,
                                            "entities": mm.entities,
                                            "content_type": mm.content_type,
                                            "model_id": mm.model_id,
                                            "scope_dims": mm.scope_dims.label(),
                                            "authority": mm.authority,
                                        }),
                                        None => json!(null),
                                    };
                                    let obj = doc.as_object_mut().expect("objeto json");
                                    obj.insert("authority".into(), json!(authority));
                                    obj.insert("clock".into(), clock);
                                    obj.insert("audit_refs".into(), json!(refs));
                                    obj.insert("meta".into(), meta_view);
                                    // v1.7.0 EXPERIMENTAL: full=true ecoa a marcacao de
                                    // foco (side-table ATN1) — "por que olhar isso agora".
                                    if let Ok(Some(att)) = db.attention_of(key) {
                                        let now = host_now();
                                        obj.insert(
                                            "attention".into(),
                                            json!({
                                                "experimental": true,
                                                "class": att.class.as_str(),
                                                "state": att.state_at(now).as_str(),
                                                "set_tick": att.set_tick,
                                                "due_at": att.due_at,
                                                "due_in_ms": att.due_in_ms(now),
                                                "ack_tick": att.ack_tick,
                                                "reason": att.reason,
                                            }),
                                        );
                                    }
                                }
                                send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                    "content":[{"type":"text","text":serde_json::to_string_pretty(&doc).unwrap_or_default()}],
                                    "isError":false,
                                    "structuredContent": doc}}))
                            }
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                        }
                    }
                    "reinforce" => {
                        let key = args["key"].as_str().unwrap_or("");
                        let delta = args["delta"].as_f64().unwrap_or(0.0) as f32;
                        if key.is_empty() {
                            send(&error_response(&id, -32602, "parametro 'key' obrigatorio"));
                            continue;
                        }
                        match db.reinforce(key, delta) {
                            Ok(()) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":format!("reforcada: {key} (+{delta})")}],"isError":false}})),
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                        }
                    }
                    "forget" => {
                        let key = args["key"].as_str().unwrap_or("");
                        if key.is_empty() {
                            send(&error_response(&id, -32602, "parametro 'key' obrigatorio"));
                            continue;
                        }
                        match db.forget(key) {
                            Ok(()) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":format!("arquivada: {key} (historia preservada)")}],"isError":false}})),
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                        }
                    }
                    // v1.4.4 (ISSUE 5): dialeto explícito do forget. `forget`
                    // ARQUIVA (história preservada); `forget_purge` faz a
                    // sequência ORDENADA tombstone → delete → elo FORGET numa
                    // chamada. A ordem importa: delete primeiro faz o
                    // tombstone falhar e o mesh RESSUSCITA a memória no sync.
                    "forget_purge" => {
                        let key = args["key"].as_str().unwrap_or("");
                        let reason = args["reason"]
                            .as_str()
                            .unwrap_or("forget_purge (motivo nao declarado)");
                        if key.is_empty() {
                            send(&error_response(&id, -32602, "parametro 'key' obrigatorio"));
                            continue;
                        }
                        match db.forget_purge(key, reason) {
                            Ok(out) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":format!(
                                    "purge {key}: existia={} tombstone={} delete={} elo={}",
                                    out.existed, out.tombstoned, out.deleted,
                                    out.audit_seq.map(|s| s.to_string()).unwrap_or_else(|| "-".into()))}],
                                "isError":false,
                                "structuredContent": json!({"key": key,
                                    "existed": out.existed, "tombstoned": out.tombstoned,
                                    "deleted": out.deleted, "audit_seq": out.audit_seq})}})),
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                        }
                    }
                    // v1.4.4 (ISSUE 7): a decisão HITL que ESCOLHEU o
                    // vencedor deixava rastro só no audit trail do OS — um
                    // auditor que só vê a storage do SGDB não sabia QUEM
                    // decidiu nem QUANDO. digest_kind expõe a semântica por-op
                    // (aqui: hash do `reason`, não do estado).
                    "audit_resolve" => {
                        let cid = args["conflict_id"].as_str().unwrap_or("");
                        let winner = args["winner_version_id"].as_str().unwrap_or("");
                        let now = args["now"].as_u64().unwrap_or(0);
                        let reason = args["reason"].as_str().unwrap_or("HITL resolve");
                        if cid.is_empty() || winner.is_empty() {
                            send(&error_response(
                                &id,
                                -32602,
                                "parametros 'conflict_id' e 'winner_version_id' obrigatorios",
                            ));
                            continue;
                        }
                        match db.audit_resolve(cid, winner, now, reason) {
                            Ok(seq) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":format!(
                                    "elo RESOLVE seq={seq}: conflito {cid} -> {winner} (digest=reason)")}],
                                "isError":false,
                                "structuredContent": json!({"seq": seq, "conflict_id": cid,
                                    "winner_version_id": winner, "digest_kind": "reason"})}})),
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                        }
                    }
                    // v1.4.4 (ISSUE 6c): LER a trilha. `audit_verify` só
                    // resumia contagens; quem quer a trilha de UMA memória
                    // tinha de decodificar a chain inteira.
                    // Triagem consumidor #2, ISSUE 7: higiene de conteúdo.
                    // READ-ONLY: REPORTA as 4 classes (superseded sem
                    // sucessora / keys malformadas / entities órfãs / texto
                    // duplicado) — quem decide é o consumidor, ADD-only intacto.
                    "hygiene" => match db.hygiene() {
                        Ok(r) => {
                            let mut lines: Vec<String> = Vec::new();
                            if !r.superseded_without_successor.is_empty() {
                                lines.push(format!(
                                    "- superseded sem sucessora: {}",
                                    fmt_key_list(&r.superseded_without_successor)
                                ));
                            }
                            if !r.malformed_keys.is_empty() {
                                lines.push(format!(
                                    "- key com namespace de camada duplicado: {}",
                                    fmt_key_list(&r.malformed_keys)
                                ));
                            }
                            if !r.orphan_entities.is_empty() {
                                let pairs: Vec<String> = r
                                    .orphan_entities
                                    .iter()
                                    .map(|(e, k)| format!("{e} -> {k}"))
                                    .collect();
                                lines.push(format!("- entity orfa: {}", fmt_key_list(&pairs)));
                            }
                            if !r.duplicate_texts.is_empty() {
                                let g: Vec<String> = r
                                    .duplicate_texts
                                    .iter()
                                    .map(|grp| grp.join(" = "))
                                    .collect();
                                lines.push(format!(
                                    "- {} grupo(s) de texto duplicado: {}",
                                    g.len(),
                                    fmt_key_list(&g)
                                ));
                            }
                            let c_sup = r.superseded_without_successor.len();
                            let c_mal = r.malformed_keys.len();
                            let c_orp = r.orphan_entities.len();
                            let c_dup = r.duplicate_texts.len();
                            let total = c_sup + c_mal + c_orp + c_dup;
                            let text = if lines.is_empty() {
                                "higiene limpa (0 problemas)".to_string()
                            } else {
                                format!("higiene ({total} problema(s)):\n{}", lines.join("\n"))
                            };
                            let structured = json!({
                                "superseded_without_successor": r.superseded_without_successor,
                                "malformed_keys": r.malformed_keys,
                                "orphan_entities": r.orphan_entities.iter()
                                    .map(|(e, k)| json!({"entity": e, "key": k}))
                                    .collect::<Vec<_>>(),
                                "duplicate_texts": r.duplicate_texts,
                                "counts": {
                                    "superseded_without_successor": c_sup,
                                    "malformed_keys": c_mal,
                                    "orphan_entities": c_orp,
                                    "duplicate_texts": c_dup,
                                },
                                "clean": total == 0,
                                "note": "read-only: REPORTA, nao decide (ADD-only intacto)"
                            });
                            send(&json!({"jsonrpc":"2.0","id":id,"result":mcp_tool_result(
                                    &text, structured, false)}));
                        }
                        Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                    },
                    "audit_trail" => {
                        let key = args["key"].as_str().unwrap_or("");
                        let mut since = args["since"].as_u64().unwrap_or(0);
                        // AUD-W2-05: `cursor` retoma do proximo seq; `limit=0`
                        // significava "TUDO" no core — agora e uma pagina com
                        // teto (`MCP_MAX_K`) e `nextCursor`.
                        if let Some(c) = args["cursor"].as_str() {
                            if let Ok(v) = c.parse::<u64>() {
                                since = v;
                            }
                        }
                        let limit = match args["limit"].as_u64().unwrap_or(0) as usize {
                            0 => MCP_MAX_K,
                            l => l.min(MCP_MAX_K),
                        };
                        let entries = if key.is_empty() {
                            db.audit_entries(since, limit)
                        } else {
                            // key CRUA: a memoria pode ja ter sido apagada (e
                            // e nesse caso que a trilha importa).
                            db.audit_for_key(key).map(|mut es| {
                                es.retain(|e| e.seq >= since);
                                es.truncate(limit);
                                es
                            })
                        };
                        match entries {
                            Ok(es) => {
                                let next = es.last().map(|e| (e.seq + 1).to_string());
                                let items: Vec<Value> = es.iter().map(|e| json!({
                                    "seq": e.seq, "op": e.op, "ts": e.ts,
                                    "prev_hash": e.prev_hash, "digest": e.digest,
                                    "digest_kind": match e.op {
                                        neural_sgdb::audit::AUDIT_OP_CHECKPOINT => "state",
                                        neural_sgdb::audit::AUDIT_OP_ROLLBACK => "state",
                                        _ => "reason",
                                    },
                                    "keys": e.snapshot.iter().map(|it| it.sk.clone()).collect::<Vec<_>>(),
                                    "states": e.snapshot.iter().map(|it| format!("{:?}", it.state)).collect::<Vec<_>>(),
                                })).collect();
                                let text = if es.is_empty() {
                                    "nenhum elo".to_string()
                                } else {
                                    es.iter()
                                        .map(|e| {
                                            format!(
                                                "seq={} op={} ts={} digest={:016x} keys={}",
                                                e.seq,
                                                e.op,
                                                e.ts,
                                                e.digest,
                                                e.snapshot.len()
                                            )
                                        })
                                        .collect::<Vec<_>>()
                                        .join(
                                            "
",
                                        )
                                };
                                let mut result = mcp_tool_result(
                                    &text,
                                    json!({
                                        "entries": items, "truncated": next.is_some(),
                                        "nextCursor": next,
                                    }),
                                    false,
                                );
                                if let Some(n) = next {
                                    result["nextCursor"] = json!(n);
                                }
                                send(&json!({"jsonrpc":"2.0","id":id,"result":result}));
                            }
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                        }
                    }
                    // v1.4.4 (ISSUE 23): pull DIRECIONADO do anti-entropy — o
                    // peer anuncia (node, last_seen) e recebe só o delta, em
                    // vez de full-scan. Cada record viaja com estado+validade
                    // (unidade de replicação) e é aplicado no destino por
                    // curate(op=merge_memories).
                    "export_delta" => {
                        let node = args["node"].as_u64().unwrap_or(1) as u8;
                        // AUD-W2-05: sem teto, `max=0` devolvia o DB INTEIRO
                        // numa resposta so. `max` (legado) vira TAMANHO DE
                        // PAGINA e o cursor opaco "<since>:<skip>" continua a
                        // varredura deterministica do clock_index (BTreeMap).
                        let mut since = args["since"].as_u64().unwrap_or(0);
                        let mut skip = 0usize;
                        if let Some(c) = args["cursor"].as_str() {
                            let mut it = c.splitn(2, ':');
                            if let (Some(s), Some(k)) = (it.next(), it.next()) {
                                if let (Ok(s), Ok(k)) = (s.parse::<u64>(), k.parse::<usize>()) {
                                    since = s;
                                    skip = k;
                                }
                            }
                        }
                        let page_size = match args["max"].as_u64().unwrap_or(0) as usize {
                            0 => MCP_MAX_K,
                            m => m.min(MCP_MAX_K),
                        };
                        let keys = db.keys_since_clock(node, since);
                        let total = keys.len();
                        let mut recs = Vec::new();
                        let mut failure: Option<neural_sgdb::SgdbError> = None;
                        for sk in keys.iter().skip(skip).take(page_size) {
                            match db.export_record(sk) {
                                Ok(Some(r)) => recs.push(r),
                                Ok(None) => {}
                                Err(e) => {
                                    failure = Some(e);
                                    break;
                                }
                            }
                        }
                        if let Some(e) = failure {
                            send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],
                                "isError":true,"structuredContent":mcp_error_data(&e)}}));
                            continue;
                        }
                        let next = if skip + page_size < total {
                            Some(format!("{since}:{}", skip + page_size))
                        } else {
                            None
                        };
                        let items: Vec<Value> = recs
                            .iter()
                            .map(|r| {
                                json!({
                                    "key": r.doc.key, "layer": r.doc.layer.as_str(),
                                    "state": format!("{:?}", r.state),
                                    "validity": r.validity,
                                    "payload_len": r.doc.payload.len(),
                                })
                            })
                            .collect();
                        let text = format!(
                            "delta(node={node},since={since},skip={skip},page={page_size}): {} record(s) de {total}",
                            recs.len()
                        );
                        let mut result = mcp_tool_result(
                            &text,
                            json!({
                                "node": node, "since": since, "records": items,
                                "page_size": page_size, "truncated": next.is_some(),
                                "nextCursor": next,
                            }),
                            false,
                        );
                        if let Some(n) = next {
                            result["nextCursor"] = json!(n);
                        }
                        send(&json!({"jsonrpc":"2.0","id":id,"result":result}));
                    }
                    // v1.5.11: feed incremental — "o que mudou desde o meu
                    // cursor". Estado, nao log: cada memoria aparece UMA vez,
                    // com o tick da ultima escrita; reescrever nao duplica.
                    // v1.5.12: delecoes vem como `deleted=true` (tombstone).
                    "changes_since" => {
                        let since = args["since"].as_u64().unwrap_or(0);
                        let limit = args["limit"].as_u64().unwrap_or(100) as usize;
                        let include_resolution =
                            args["include_resolution"].as_bool().unwrap_or(false);
                        match db.changes_since_with(since, limit, include_resolution) {
                            Ok(page) => {
                                let items: Vec<Value> = page
                                    .changes
                                    .iter()
                                    .map(|c| {
                                        json!({
                                            "key": c.key, "tick": c.tick,
                                            "memory_id": c.memory_id, "version_id": c.version_id,
                                            "deleted": c.deleted,
                                        })
                                    })
                                    .collect();
                                let text = format!(
                                    "changes_since(since={since}): {} mudanca(s), next_cursor={}",
                                    items.len(),
                                    page.next_cursor
                                );
                                // v1.7.0: `false` = mapa 1.6.x byte-identico (sem
                                // a chave `resolutions`); `true` junta a cadeia no
                                // MESMO stream por tick (o cursor cobre ambos).
                                let structured = if include_resolution {
                                    let resolutions: Vec<Value> = page.resolutions.iter().map(|r| json!({
                                        "key": r.key, "tick": r.tick, "latest_tick": r.latest_tick,
                                        "winner_version_id": r.winner_version_id,
                                        "lost_votes": r.lost_votes, "reason": r.reason,
                                    })).collect();
                                    json!({
                                        "changes": items,
                                        "resolutions": resolutions,
                                        "next_cursor": page.next_cursor,
                                        "more": page.more
                                    })
                                } else {
                                    json!({
                                        "changes": items,
                                        "next_cursor": page.next_cursor,
                                        "more": page.more
                                    })
                                };
                                send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                    "content":[{"type":"text","text":text}], "isError":false,
                                    "structuredContent": structured}}));
                            }
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                        }
                    }
                    // v1.4.4 (ISSUE 21): o HITL do host marca a memória como
                    // AUTORITATIVA sem escrever meta a mao (MDM1 v8). 0 =
                    // learned na mesh; 255 = aprovado por humano.
                    "set_authority" => {
                        let key = args["key"].as_str().unwrap_or("");
                        let authority = args["authority"].as_u64();
                        if key.is_empty() {
                            send(&error_response(&id, -32602, "parametro 'key' obrigatorio"));
                            continue;
                        }
                        let Some(authority) = authority.filter(|v| *v <= 255) else {
                            send(&error_response(
                                &id,
                                -32602,
                                "parametro 'authority' obrigatorio (0..=255)",
                            ));
                            continue;
                        };
                        match db.set_authority(key, authority as u8) {
                            Ok(()) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":format!(
                                    "authority({key}) = {authority}{}",
                                    if authority == 255 { " (HITL)" } else { "" })}],
                                "isError":false,
                                "structuredContent": json!({"key": key, "authority": authority})}})),
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                        }
                    }
                    "feedback" => {
                        let key = args["key"].as_str().unwrap_or("");
                        let positive = args["positive"].as_bool().unwrap_or(true);
                        let amount = args["amount"].as_f64().unwrap_or(0.1) as f32;
                        if key.is_empty() {
                            send(&error_response(&id, -32602, "parametro 'key' obrigatorio"));
                            continue;
                        }
                        match db.feedback(key, positive, amount) {
                            Ok(()) => {
                                let verb = if positive { "util (+)" } else { "errado (-)" };
                                send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                    "content":[{"type":"text","text":format!("feedback aplicado ({verb} {amount}): {key}")}],"isError":false}}))
                            }
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                        }
                    }
                    "associate" => {
                        let a = args["a"].as_str().unwrap_or("");
                        let b = args["b"].as_str().unwrap_or("");
                        let kind = match args["kind"].as_str().unwrap_or("") {
                            "related_to" => neural_sgdb::RelationKind::RelatedTo,
                            "causes" => neural_sgdb::RelationKind::Causes,
                            "supports" => neural_sgdb::RelationKind::Supports,
                            "contradicts" => neural_sgdb::RelationKind::Contradicts,
                            "derived_from" => neural_sgdb::RelationKind::DerivedFrom,
                            "supersedes" => neural_sgdb::RelationKind::Supersedes,
                            _ => {
                                send(&error_response(&id, -32602, "kind invalido"));
                                continue;
                            }
                        };
                        match db.associate(a, kind, b) {
                            Ok(()) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":format!("relacao: {a} --{kind:?}--> {b}")}],"isError":false}})),
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                        }
                    }
                    "related_to" => {
                        let key = args["key"].as_str().unwrap_or("");
                        if key.is_empty() {
                            send(&error_response(&id, -32602, "parametro 'key' obrigatorio"));
                            continue;
                        }
                        let rels = db.related_to(key);
                        let text = if rels.is_empty() {
                            "sem relacoes".into()
                        } else {
                            rels.iter()
                                .map(|(k, t)| format!("{k:?} -> {t}"))
                                .collect::<Vec<_>>()
                                .join("\n")
                        };
                        send(&json!({"jsonrpc":"2.0","id":id,"result":{
                            "content":[{"type":"text","text":text}],"isError":false}}));
                    }
                    "contradicts" => {
                        let key = args["key"].as_str().unwrap_or("");
                        if key.is_empty() {
                            send(&error_response(&id, -32602, "parametro 'key' obrigatorio"));
                            continue;
                        }
                        let cs = db.contradicts(key);
                        let text = if cs.is_empty() {
                            "sem contradicoes".into()
                        } else {
                            cs.join("\n")
                        };
                        send(&json!({"jsonrpc":"2.0","id":id,"result":{
                            "content":[{"type":"text","text":text}],"isError":false}}));
                    }
                    "supersede" => {
                        let old = args["old"].as_str().unwrap_or("");
                        let new = args["new"].as_str().unwrap_or("");
                        if old.is_empty() || new.is_empty() {
                            send(&error_response(
                                &id,
                                -32602,
                                "parametros 'old' e 'new' obrigatorios",
                            ));
                            continue;
                        }
                        // Triagem #2 ISSUE 1 (P0): o core valida que AMBAS as
                        // keys existem ANTES de mutar (a meia-mutação que
                        // reportava sucesso era perda de conteúdo). Sucesso
                        // devolve as KEYS no structuredContent — não o texto
                        // ecoado do parâmetro new.
                        match db.supersede(old, new) {
                            Ok(()) => {
                                send(&json!({"jsonrpc":"2.0","id":id,"result":mcp_tool_result(
                                &format!("{old} superseded por {new}"),
                                json!({"old": old, "new": new, "state": "superseded"}),
                                false)}))
                            }
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                        }
                    }
                    "conflicts" => {
                        // v1.4.4 (ISSUE 11): filtro/paginacao — o host filtrava
                        // em memoria (`filter(|c| c.open)`) e clonava TUDO.
                        // AUD-W2-05: `limit=0` devolvia TODOS; agora a pagina
                        // tem teto e `nextCursor` (offset opaco).
                        let open_only = args["open_only"].as_bool().unwrap_or(false);
                        let page_size = match args["limit"].as_u64().unwrap_or(0) as usize {
                            0 => MCP_MAX_K,
                            l => l.min(MCP_MAX_K),
                        };
                        let skip: usize = args["cursor"]
                            .as_str()
                            .and_then(|c| c.parse().ok())
                            .unwrap_or(0);
                        let cs_all = if open_only {
                            db.conflicts_open()
                        } else {
                            db.conflicts()
                        };
                        let total = cs_all.len();
                        let cs: Vec<_> = cs_all.into_iter().skip(skip).take(page_size).collect();
                        let next = if skip + cs.len() < total {
                            Some((skip + cs.len()).to_string())
                        } else {
                            None
                        };
                        let text = if cs.is_empty() {
                            "nenhum conflito persistido".into()
                        } else {
                            cs.iter()
                                .map(|c| {
                                    format!(
                                        "{} [{:?}] {} :: candidatos={} nodos={:?} records={}",
                                        c.conflict_id,
                                        c.status,
                                        c.subject,
                                        c.candidates.join(", "),
                                        c.nodes,
                                        c.records.len()
                                    )
                                })
                                .collect::<Vec<_>>()
                                .join(
                                    "
",
                                )
                        };
                        let items: Vec<Value> = cs
                            .iter()
                            .map(|c| {
                                json!({
                                    "conflict_id": c.conflict_id, "subject": c.subject,
                                    "status": format!("{:?}", c.status),
                                    "candidates": c.candidates.len(), "nodes": c.nodes,
                                })
                            })
                            .collect();
                        let mut result = mcp_tool_result(
                            &text,
                            json!({
                                "conflicts": items, "total": total,
                                "truncated": next.is_some(), "nextCursor": next,
                            }),
                            false,
                        );
                        if let Some(n) = next {
                            result["nextCursor"] = json!(n);
                        }
                        send(&json!({"jsonrpc":"2.0","id":id,"result":result}));
                    }
                    "resolve_conflict" => {
                        let cid = args["conflict_id"].as_str().unwrap_or("");
                        let winner = args["winner_version_id"].as_str().unwrap_or("");
                        if cid.is_empty() || winner.is_empty() {
                            send(&error_response(
                                &id,
                                -32602,
                                "parametros 'conflict_id' e 'winner_version_id' obrigatorios",
                            ));
                            continue;
                        }
                        match db.resolve_conflict(cid, winner) {
                            Ok(out) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":format!(
                                    "conflito {cid} resolvido -> {winner} (imported={} superseded={} já_resolvido={})",
                                    out.imported, out.superseded.len(), out.already_resolved)}],"isError":false}})),
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                        }
                    }
                    "merge_memories" => {
                        let a = args["a"].as_str().unwrap_or("");
                        let b = args["b"].as_str().unwrap_or("");
                        let target = args["target"].as_str().unwrap_or("");
                        if a.is_empty() || b.is_empty() {
                            send(&error_response(
                                &id,
                                -32602,
                                "parametros 'a' e 'b' obrigatorios",
                            ));
                            continue;
                        }
                        match db.merge_memories(a, b, target) {
                            Ok(sk) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":format!("fundidas em {sk}")}],"isError":false}})),
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                        }
                    }
                    "health" => {
                        let view = args["view"].as_str().unwrap_or("status");
                        if view == "tensions" {
                            let payload = tensions_payload(&mut db);
                            let text = serde_json::to_string_pretty(&payload).unwrap_or_default();
                            send(&json!({"jsonrpc":"2.0","id":id,"result":
                                mcp_tool_result(&text, payload, false)}));
                        } else if view == "index" {
                            // v1.1.21 (ADR-0011): oraculo de equivalencia de
                            // reconstrucao (`fp(open) == fp(rebuild_indices())`)
                            // + o contrato de medicao de custo de open
                            // (ADR-0009 §4). Opt-in de proposito: o fingerprint
                            // e O(n log n), entao o `health` default nao paga.
                            let h = db.health();
                            let payload = json!({
                                "view": "index",
                                "index_fingerprint": format!("{:016x}", db.index_fingerprint()),
                                "doc_count": h.doc_count,
                                "bq_len": h.bq_len,
                                "indexed_embedding_dims": h.indexed_embedding_dims,
                                "open_rebuild_ms_last": h.open_rebuild_ms_last,
                                "open_rebuild_ms_max": h.open_rebuild_ms_max,
                                "opens": h.opens,
                                // AUD-W2-08: recovery/compact observaveis —
                                // o operador decide `curate op=compact` por
                                // `compacted_bytes`, nao por achismo.
                                "storage_skipped_bytes": db.metrics().storage_skipped_bytes,
                                "storage_recovered_records": db.metrics().storage_recovered_records,
                                "compactions": db.metrics().compactions,
                                "compacted_bytes": db.metrics().compacted_bytes,
                                "bq_orphans_reclaimed": db.metrics().bq_orphans_reclaimed,
                                "feed_scanned": db.metrics().feed_scanned,
                            });
                            let text = serde_json::to_string_pretty(&payload).unwrap_or_default();
                            send(&json!({"jsonrpc":"2.0","id":id,"result":
                                mcp_tool_result(&text, payload, false)}));
                        } else if view == "staleness" {
                            let now = args["now"].as_u64().unwrap_or_else(|| {
                                std::time::SystemTime::now()
                                    .duration_since(std::time::UNIX_EPOCH)
                                    .map(|d| d.as_millis() as u64)
                                    .unwrap_or(0)
                            });
                            let limit = args["limit"].as_u64().unwrap_or(50) as usize;
                            let scope = args["scope"].as_str();
                            let cfg = neural_sgdb::StalenessConfig::default();
                            match db.staleness_report(now, limit, scope, &cfg) {
                                Ok(items) => {
                                    let payload = json!({
                                        "view": "staleness",
                                        "now": now,
                                        "limit": limit,
                                        "scope": scope,
                                        "count": items.len(),
                                        "items": items.iter().map(|h| json!({
                                            "key": h.key,
                                            "level": h.level.as_str(),
                                            "reasons": h.reasons.iter().map(|r| r.as_str()).collect::<Vec<_>>(),
                                            "age": h.age,
                                            "expires_at": h.expires_at,
                                            "recommendation": h.recommendation,
                                        })).collect::<Vec<_>>(),
                                        "note": "read-only — curate manual (expire_ttl/decay/forget/supersede); nao auto-forget"
                                    });
                                    let text =
                                        serde_json::to_string_pretty(&payload).unwrap_or_default();
                                    send(&json!({"jsonrpc":"2.0","id":id,"result":
                                        mcp_tool_result(&text, payload, false)}));
                                }
                                Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                    "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                            }
                        } else if view == "attention" {
                            // v1.7.0 EXPERIMENTAL: so contagens (barato, sem items).
                            let now = args["now"].as_u64().unwrap_or_else(host_now);
                            match db.list_attention(now, None, false, 200) {
                                Ok(page) => {
                                    let mut oldest_key: Option<String> = None;
                                    let mut oldest_ms: u64 = 0;
                                    for it in &page.items {
                                        if it.record.state_at(now)
                                            == neural_sgdb::AttentionState::Overdue
                                        {
                                            let over = now.saturating_sub(it.record.due_at);
                                            if oldest_key.is_none() || over > oldest_ms {
                                                oldest_ms = over;
                                                oldest_key = Some(it.key.clone());
                                            }
                                        }
                                    }
                                    let payload = json!({
                                        "experimental": true,
                                        "view": "attention",
                                        "now": now,
                                        "counts": {
                                            "critical": page.counts.critical,
                                            "urgent": page.counts.urgent,
                                            "verify": page.counts.verify,
                                            "watch": page.counts.watch,
                                            "overdue": page.counts.overdue,
                                        },
                                        "oldest_overdue_key": oldest_key,
                                        "oldest_overdue_ms": oldest_ms,
                                    });
                                    let text =
                                        serde_json::to_string_pretty(&payload).unwrap_or_default();
                                    send(&json!({"jsonrpc":"2.0","id":id,"result":
                                        mcp_tool_result(&text, payload, false)}));
                                }
                                Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                    "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                            }
                        } else {
                            let payload = health_payload(&mut db, &db_path, &embedder_effective);
                            let text = serde_json::to_string_pretty(&payload).unwrap_or_default();
                            send(&json!({"jsonrpc":"2.0","id":id,"result":
                                mcp_tool_result(&text, payload, false)}));
                        }
                    }
                    "diary" => {
                        let node = args["node_id"]
                            .as_u64()
                            .map(|n| n as u8)
                            .unwrap_or(db.node_id());
                        let limit = args["limit"].as_u64().unwrap_or(10) as usize;
                        match db.diary(node, limit) {
                            Ok(entries) => {
                                let text = if entries.is_empty() {
                                    format!("sem episodios L2 do agente {node}")
                                } else {
                                    entries
                                        .iter()
                                        .map(|(k, p)| format!("{} | {}", k, p))
                                        .collect::<Vec<_>>()
                                        .join("\n")
                                };
                                send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                    "content":[{"type":"text","text":text}],"isError":false}}));
                            }
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                        }
                    }
                    "profile" => {
                        let node = args["node_id"]
                            .as_u64()
                            .map(|n| n as u8)
                            .unwrap_or(db.node_id());
                        let limit = args["limit"].as_u64().unwrap_or(10) as usize;
                        match db.profile(node, limit) {
                            Ok(facts) => {
                                let text = if facts.is_empty() {
                                    format!("sem fatos estaveis do agente {node}")
                                } else {
                                    facts
                                        .iter()
                                        .map(|(k, imp, conf, p)| {
                                            format!(
                                                "{} [imp={:.2} conf={:.2}] | {}",
                                                k, imp, conf, p
                                            )
                                        })
                                        .collect::<Vec<_>>()
                                        .join("\n")
                                };
                                send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                    "content":[{"type":"text","text":text}],"isError":false}}));
                            }
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                        }
                    }
                    "expire_old" => {
                        let now = args["now"].as_u64().unwrap_or_else(|| {
                            std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map(|d| d.as_millis() as u64)
                                .unwrap_or(0)
                        });
                        match db.expire_old(now) {
                            Ok(n) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":format!("{n} memorias expiradas em now={now}")}],"isError":false}})),
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                        }
                    }
                    "decay" => {
                        let now = args["now"].as_u64().unwrap_or(0);
                        let cfg = neural_sgdb::DecayConfig {
                            half_life_ms: args["half_life_ms"]
                                .as_u64()
                                .unwrap_or(30 * 24 * 3600 * 1000),
                            floor: args["floor"].as_f64().unwrap_or(0.05) as f32,
                            decay_state_at: args["decay_state_at"].as_f64().unwrap_or(0.05) as f32,
                            decay_confidence: args["decay_confidence"].as_bool().unwrap_or(true),
                        };
                        match db.decay_importance(now, &cfg) {
                            Ok(n) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":format!("{n} memorias com importancia decaida (now={now}, half_life={}ms)", cfg.half_life_ms)}],"isError":false}})),
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                        }
                    }
                    "consolidate" => {
                        let cfg = neural_sgdb::ConsolidateConfig {
                            min_repeats: args["min_repeats"].as_u64().unwrap_or(3) as usize,
                            min_len: args["min_len"].as_u64().unwrap_or(24) as usize,
                            max_new: args["max_new"].as_u64().unwrap_or(64) as usize,
                        };
                        let filter = mcp_scope_filter(args);
                        let result = if filter.is_global_only() {
                            db.consolidate_recurrences(&cfg)
                        } else {
                            db.consolidate_recurrences_scoped(&cfg, &filter)
                        };
                        match result {
                            Ok(n) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":format!("{n} episodios L2 consolidados em fatos L3 (min_repeats={})", cfg.min_repeats)}],"isError":false}})),
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                        }
                    }
                    "audit_checkpoint" => {
                        let now = args["now"].as_u64().unwrap_or(0);
                        match db.audit_checkpoint(now) {
                            Ok(seq) => {
                                // ADR-0009 §3: checkpoint é o gancho natural de
                                // persistência do snapshot (política != off).
                                let snap_note = if snapshot_policy != IndexSnapshotPolicy::Off {
                                    match db.persist_index_snapshot(now) {
                                        Ok(()) => " + snapshot idx persistido",
                                        Err(e) => {
                                            eprintln!("[neural-sgdb] snapshot persist falhou: {e}");
                                            ""
                                        }
                                    }
                                } else {
                                    ""
                                };
                                send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                    "content":[{"type":"text","text":format!("checkpoint seq={seq} anexado ao ledger de auditoria{snap_note}")}],"isError":false}}))
                            }
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                        }
                    }
                    "audit_verify" => {
                        // AUD-W3-03: `expected_head` (opcional) = hash do ultimo
                        // elo publicado pelo HOST fora do DB. Sem ele, uma
                        // reescrita COMPLETA da chain e' indistinguivel de uma
                        // chain legitima; com ele, a divergencia e' reportada.
                        let expected_head = args["expected_head"].as_u64();
                        match db.audit_verify_anchored(expected_head) {
                            Ok(r) => {
                                let verdict = if !r.chain_intact {
                                    "CHAIN QUEBRADA (tamper ou corrupcao de elo)"
                                } else if r.tail_truncated {
                                    "chain TRUNCADA (elo do fim apagado: a marca de cauda aponta para um seq ausente)"
                                } else if r.anchor_ok == Some(false) {
                                    "chain encadeia, mas o HEAD diverge da ancora publicada (reescrita completa)"
                                } else if !r.digest_matches_last {
                                    "chain intacta; estado diverge do ultimo checkpoint (escritas pos-checkpoint)"
                                } else {
                                    "chain intacta; estado == ultimo checkpoint"
                                };
                                let text = format!(
                                    "auditoria: {} elo(s), last_seq={:?} — {verdict}",
                                    r.entries, r.last_seq
                                );
                                send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":text}],"isError":false,
                                "structuredContent": json!({
                                    "entries": r.entries, "chain_intact": r.chain_intact,
                                    "digest_matches_last": r.digest_matches_last, "last_seq": r.last_seq,
                                    "tail_truncated": r.tail_truncated, "anchor_ok": r.anchor_ok
                                })}}));
                            }
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                        }
                    }
                    "rollback_to" => {
                        let seq = match args["seq"].as_u64() {
                            Some(s) => s,
                            None => {
                                send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                    "content":[{"type":"text","text":"rollback_to exige seq=<checkpoint>"}],"isError":true}}));
                                return;
                            }
                        };
                        match db.rollback_to(seq) {
                            Ok(n) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":format!("rollback para seq={seq}: {n} metadados restaurados (payloads intocados — ADD-only)")}],"isError":false}})),
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                        }
                    }
                    // v1.7.0 EXPERIMENTAL: foco/atencao. Side-table ATN1; o
                    // core ARMAZENA e REPORTA, nao reordena recall (foco !=
                    // relevancia). Quem fecha e o host (ack).
                    "set_attention" => {
                        let key = args["key"].as_str().unwrap_or("");
                        let class_s = args["class"].as_str().unwrap_or("");
                        let Some(class) = neural_sgdb::AttentionClass::from_label(class_s) else {
                            let e =
                                format!("class invalida (critical|urgent|verify|watch): {class_s}");
                            send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":e}],"isError":true,
                                "structuredContent":{"error":{"code":"invalid_params","message":e}}}}));
                            continue;
                        };
                        let now = args["now"].as_u64().unwrap_or_else(host_now);
                        let due_at = match args["ttl_ms"].as_u64() {
                            Some(0) => 0,
                            Some(t) => now.saturating_add(t),
                            None => match args["due_at"].as_u64() {
                                Some(d) => d,
                                None => match class.default_ttl_ms() {
                                    0 => 0,
                                    d => now.saturating_add(d),
                                },
                            },
                        };
                        let reason = args["reason"].as_str().unwrap_or("");
                        match db.set_attention(key, class, due_at, reason) {
                            Ok(rec) => {
                                let payload = json!({
                                    "experimental": true,
                                    "key": key, "class": rec.class.as_str(),
                                    "due_at": rec.due_at, "set_tick": rec.set_tick,
                                    "reason": rec.reason,
                                });
                                let text = format!(
                                    "attention {key} -> {} (due_at={})",
                                    rec.class.as_str(),
                                    rec.due_at
                                );
                                send(&json!({"jsonrpc":"2.0","id":id,"result":
                                    mcp_tool_result(&text, payload, false)}));
                            }
                            Err(e) => {
                                let e = mcp_actionable_error(e);
                                send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":e}],"isError":true,
                                "structuredContent":{"error":{"code":"invalid_params","message":e}}}}));
                            }
                        }
                    }
                    "ack_attention" => {
                        let key = args["key"].as_str().unwrap_or("");
                        let now = args["now"].as_u64().unwrap_or_else(host_now);
                        match db.ack_attention(key, now) {
                            Ok(rec) => {
                                let payload = json!({
                                    "experimental": true,
                                    "key": key, "class": rec.class.as_str(),
                                    "ack_tick": rec.ack_tick, "state": "acknowledged",
                                });
                                let text =
                                    format!("attention {key} fechada (ack_tick={})", rec.ack_tick);
                                send(&json!({"jsonrpc":"2.0","id":id,"result":
                                    mcp_tool_result(&text, payload, false)}));
                            }
                            Err(e) => {
                                let e = mcp_actionable_error(e);
                                send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":e}],"isError":true,
                                "structuredContent":{"error":{"code":"invalid_params","message":e}}}}));
                            }
                        }
                    }
                    "attention" => {
                        let now = args["now"].as_u64().unwrap_or_else(host_now);
                        let class = args["class"]
                            .as_str()
                            .and_then(neural_sgdb::AttentionClass::from_label);
                        let include_acknowledged =
                            args["include_acknowledged"].as_bool().unwrap_or(false);
                        let limit = args["limit"].as_u64().unwrap_or(20) as usize;
                        match db.list_attention(now, class, include_acknowledged, limit) {
                            Ok(page) => {
                                let items: Vec<Value> = page
                                    .items
                                    .iter()
                                    .map(|it| {
                                        json!({
                                            "key": it.key,
                                            "class": it.record.class.as_str(),
                                            "state": it.record.state_at(now).as_str(),
                                            "set_tick": it.record.set_tick,
                                            "due_at": it.record.due_at,
                                            "due_in_ms": it.record.due_in_ms(now),
                                            "ack_tick": it.record.ack_tick,
                                            "reason": it.record.reason,
                                        })
                                    })
                                    .collect();
                                let payload = json!({
                                    "experimental": true,
                                    "now": now,
                                    "counts": {
                                        "critical": page.counts.critical,
                                        "urgent": page.counts.urgent,
                                        "verify": page.counts.verify,
                                        "watch": page.counts.watch,
                                        "overdue": page.counts.overdue,
                                    },
                                    "items": items,
                                });
                                let text = format!(
                                    "attention: {} aberto(s), {} vencido(s) — critical>urgent>verify>watch, depois due_at",
                                    page.counts.critical + page.counts.urgent + page.counts.verify + page.counts.watch,
                                    page.counts.overdue
                                );
                                send(&json!({"jsonrpc":"2.0","id":id,"result":
                                    mcp_tool_result(&text, payload, false)}));
                            }
                            Err(e) => {
                                let e = mcp_actionable_error(e);
                                send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":e}],"isError":true,
                                "structuredContent":{"error":{"code":"invalid_params","message":e}}}}));
                            }
                        }
                    }
                    "set_ttl" => {
                        let key = args["key"].as_str().unwrap_or("");
                        // expires_at absoluto (ms) — contrato: o HOST decide quando expira;
                        // fallback "now" = expirar imediatamente (legado). NUNCA "seq" (rollback).
                        let exp = args["expires_at"]
                            .as_u64()
                            .or(args["now"].as_u64())
                            .unwrap_or(0);
                        match db.set_ttl(key, exp) {
                            Ok(()) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":format!("ttl {key} -> {exp}")}],"isError":false}})),
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                        }
                    }
                    "expire_ttl" => {
                        let now = args["now"].as_u64().unwrap_or_else(|| {
                            std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map(|d| d.as_millis() as u64)
                                .unwrap_or(0)
                        });
                        match db.expire_ttl(now) {
                            Ok(n) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":format!("{n} TTLs expirados em now={now}")}],"isError":false}})),
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                        }
                    }
                    "set_event" => {
                        let key = args["key"].as_str().unwrap_or("");
                        let state = args["target"]
                            .as_str()
                            .unwrap_or(args["new"].as_str().unwrap_or(""));
                        let end = args["now"].as_u64().unwrap_or(0);
                        match db.set_event(key, state, end) {
                            Ok(()) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":format!("evento {key} -> {state} end={end}")}],"isError":false}})),
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                        }
                    }
                    "close_event" => {
                        let key = args["key"].as_str().unwrap_or("");
                        let now = args["now"].as_u64().unwrap_or(0);
                        match db.close_event(key, now) {
                            Ok(()) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":format!("evento {key} fechado em {now}")}],"isError":false}})),
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                        }
                    }
                    "timeline" => {
                        let state = args["target"]
                            .as_str()
                            .unwrap_or(args["key"].as_str().unwrap_or(""));
                        let limit = args["limit"].as_u64().unwrap_or(20) as usize;
                        match db.recall_timeline(state, limit) {
                            Ok(tl) => {
                                let text = tl
                                    .iter()
                                    .map(|(k, w)| format!("- {k} valid={w:?}"))
                                    .collect::<Vec<_>>()
                                    .join("\n");
                                send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                    "content":[{"type":"text","text":if text.is_empty() { "(vazio)".into() } else { text }}],"isError":false}}))
                            }
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                        }
                    }
                    "compact" => {
                        // v1.6.0 (friccao #10): `gc` remove docs mas NAO
                        // reescreve o append-log; o arquivo so encolhe com
                        // compact(). v1.6.2: o resultado nomeia o BACKEND e so
                        // afirma `compacted:true` quando ele compacta de fato —
                        // backend RAM/append-only puro responde
                        // `{compacted:false, supported:false}` (nada a reescrever,
                        // nao e falha).
                        let backend = db.backend();
                        if !db.supports_compact() {
                            send(&json!({"jsonrpc":"2.0","id":id,"result":
                                mcp_tool_result(
                                    &format!("storage `{backend}` sem compactacao (nada a reescrever)"),
                                    json!({"compacted": false, "supported": false, "backend": backend}),
                                    false)}))
                        } else {
                            match db.compact() {
                                Ok(()) => send(&json!({"jsonrpc":"2.0","id":id,"result":
                                    mcp_tool_result(
                                        &format!("storage `{backend}` compactado (live set reescrito; espaco morto liberado)"),
                                        json!({"compacted": true, "supported": true, "backend": backend}),
                                        false)})),
                                Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                    "content":[{"type":"text","text":mcp_actionable_error(e)}],
                                    "isError":true,"structuredContent":mcp_error_data(&e)}})),
                            }
                        }
                    }
                    "gc" => {
                        let now = args["now"].as_u64().unwrap_or_else(|| {
                            std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map(|d| d.as_millis() as u64)
                                .unwrap_or(0)
                        });
                        let cfg = neural_sgdb::GcConfig {
                            collect_decayed: args["decay_confidence"].as_bool().unwrap_or(false),
                            collect_archived: true,
                            min_age_ticks: args["seq"].as_u64().unwrap_or(0),
                            max_per_pass: args["limit"].as_u64().unwrap_or(64) as usize,
                        };
                        match db.collect_garbage(now, &cfg) {
                            Ok(r) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":format!("gc: invalidated={} ttl={} state={}", r.invalidated, r.ttl_collected, r.state_collected)}],"isError":false}})),
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                        }
                    }
                    "recall_ann" => {
                        let k = args["limit"].as_u64().unwrap_or(5) as usize;
                        let emb = match args["embedding"].as_array() {
                            Some(a) => a
                                .iter()
                                .filter_map(|v| v.as_f64().map(|x| x as f32))
                                .collect::<Vec<_>>(),
                            None => Vec::new(),
                        };
                        match db.recall_ann_ivf(&emb, k, 0, 1) {
                            Ok(hits) => {
                                let text = hits
                                    .iter()
                                    .map(|h| format!("- {} | {} (d={:.3})", h.key, h.text, h.dist))
                                    .collect::<Vec<_>>()
                                    .join("\n");
                                send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                    "content":[{"type":"text","text":if text.is_empty() { "(vazio)".into() } else { text }}],"isError":false}}))
                            }
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                        }
                    }
                    "commit_run" => match mcp_commit_run(&mut db, args) {
                        Ok((text, structured)) => send(&json!({"jsonrpc":"2.0","id":id,"result":
                                mcp_tool_result(&text, structured, false)})),
                        Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":e}],"isError":true}})),
                    },
                    "deprecate_run" => {
                        let filter = mcp_scope_filter(args);
                        let archive = args["archive_episodic"].as_bool().unwrap_or(true);
                        let now = args["now"].as_u64().unwrap_or(0);
                        let ttl = args["ttl_episodic_ms"]
                            .as_u64()
                            .map(|ms| now.saturating_add(ms));
                        match db.deprecate_run(&filter, archive, ttl) {
                            Ok(r) => {
                                let text = format!(
                                    "deprecate_run: archived={} ttl_set={}",
                                    r.archived, r.ttl_set
                                );
                                send(&json!({"jsonrpc":"2.0","id":id,"result":
                                    mcp_tool_result(&text, json!({
                                        "archived": r.archived,
                                        "ttl_set": r.ttl_set
                                    }), false)}));
                            }
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                        }
                    }
                    "promote_run" => {
                        // fork/merge de memória (seekdb-analysis item 1): o
                        // sandbox run é promovido ao escopo base. O core
                        // reporta; o host escolhe a estratégia de conflito.
                        let filter = mcp_scope_filter(args);
                        let base_dims = ScopeDims::from_args(
                            args["base_user"].as_str(),
                            args["base_agent"].as_str(),
                            args["base_app"].as_str(),
                            args["scope_run"].as_str(),
                        )
                        .unwrap_or_default();
                        let strategy = match args["merge_strategy"].as_str() {
                            Some("ours") => MergeStrategy::Ours,
                            Some("theirs") => MergeStrategy::Theirs,
                            _ => MergeStrategy::Fail,
                        };
                        match db.promote_run(&filter, &base_dims, strategy) {
                            Ok(r) => {
                                let text = format!(
                                    "promote_run: promoted={} deduped={} conflicts={} kept={} (strategy={})\n{}",
                                    r.promoted.len(),
                                    r.deduped,
                                    r.conflicts.len(),
                                    r.conflicts_kept.len(),
                                    args["merge_strategy"].as_str().unwrap_or("fail"),
                                    r.promoted.iter().map(|k| format!("- {k}")).collect::<Vec<_>>().join("\n")
                                );
                                send(&json!({"jsonrpc":"2.0","id":id,"result":
                                    mcp_tool_result(&text, json!({
                                        "promoted": r.promoted,
                                        "deduped": r.deduped,
                                        "conflicts": r.conflicts,
                                        "conflicts_kept": r.conflicts_kept
                                    }), false)}));
                            }
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                        }
                    }
                    "validate" => {
                        // v1.1.28 (D3): gêmeo TIPADO — códigos estáveis e campos
                        // nomeados; a prosa continua para o consumidor humano.
                        let issues = db.validate();
                        // v1.4.4 (seam de capacidade): o host precisa ver o
                        // espaço ANTES do write. `capacity: null` = o backend
                        // nao declara teto (ausencia DECLARADA, nao 0).
                        let structured = json!({
                            "healthy": issues.is_empty(),
                            "issue_count": issues.len(),
                            "issues": issues.iter().map(|i| json!({
                                "key": i.key,
                                "message": i.message,
                            })).collect::<Vec<_>>(),
                            "capacity_bytes": db.storage_capacity(),
                            "used_bytes": db.storage_used(),
                        });
                        let text = if issues.is_empty() {
                            "banco saudavel (nenhum issue de integridade)".into()
                        } else {
                            issues
                                .iter()
                                .map(|i| format!("[{}] {}", i.key, i.message))
                                .collect::<Vec<_>>()
                                .join("\n")
                        };
                        send(&json!({"jsonrpc":"2.0","id":id,"result":
                            mcp_tool_result(&text, structured, false)}));
                    }
                    // v1.1.28 (ADR-0017, Movimento 2): 𝒥(S,𝒬) — decisões de
                    // controle em LOTE com espaços de resposta FECHADOS, num
                    // round trip. Determinístico: o core responde com sinais
                    // e probabilidades, nunca gera texto.
                    "decide" => {
                        let now = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_millis() as u64)
                            .unwrap_or(0);
                        let mut answers: Vec<Value> = Vec::new();
                        // Açúcar v1.8: `question: "..."` equivale a
                        // questions:[{ask:"evidence_sufficient", query}].
                        // O contrato fechado (ask enum) continua valendo em
                        // questions[]; isto so poupa o consumidor de lembrar
                        // o shape mínimo.
                        let mut questions =
                            args["questions"].as_array().cloned().unwrap_or_default();
                        if questions.is_empty() {
                            if let Some(q) = args["question"].as_str().filter(|q| !q.is_empty()) {
                                let mut item = json!({"ask": "evidence_sufficient", "query": q});
                                if let Some(s) = args["scope"].as_str() {
                                    item["scope"] = json!(s);
                                }
                                questions.push(item);
                            }
                        }
                        if questions.is_empty() {
                            send(&error_response(
                                &id,
                                -32602,
                                "decide requer questions[] ou question: use {\"question\":\"...\"} (atalho evidence_sufficient) ou {\"questions\":[{\"ask\":\"evidence_sufficient\",\"query\":\"...\"}]}; validas: evidence_sufficient, temporal_relation, valid_at, candidate_relevance",
                            ));
                            continue;
                        }
                        'outer: for (qi, q) in questions.iter().enumerate() {
                            let ask = q["ask"].as_str().unwrap_or("");
                            let fail =
                                |m: &str| -> Value { json!({"index": qi, "ask": ask, "error": m}) };
                            let ans = match ask {
                                // Suficiência de evidência (Eq. 21 do paper): o
                                // probe do ADR-0012 vira resposta tipada, e o
                                // stop é ENRIQUECIDO com os dois sinais que o
                                // paper exige e o core já tem: c_d = contradição
                                // não-resolvida (conflicts open) e m_d = evidência
                                // obrigatória faltando (keys exigidas que não
                                // vieram nos hits).
                                "evidence_sufficient" => {
                                    let query = q["query"].as_str().unwrap_or("");
                                    if query.is_empty() {
                                        answers.push(fail("query obrigatoria"));
                                        continue 'outer;
                                    }
                                    // v1.5.6: o DEFAULT_SCOPE vale tambem aqui — e o
                                    // filtro tem de estar no RECALL, nao DEPOIS dele.
                                    // `recall_adaptive_lexical` e GLOBAL-ONLY (null-
                                    // scoping): filtrar o resultado por scope devolvia 0
                                    // para toda memoria escopada e o tool respondia
                                    // "insufficient" para sempre. Era o `recall` e o
                                    // `decide` discordando sobre o que existe.
                                    let q_scope = db.resolve_scope_param(q["scope"].as_str());
                                    let scan = if q_scope.is_empty() {
                                        db.recall_adaptive_lexical(query, 5).map(|ar| {
                                            (
                                                ar.hits
                                                    .iter()
                                                    .map(|h| h.key.clone())
                                                    .collect::<Vec<String>>(),
                                                ar.boundary_decisive,
                                                ar.escalations,
                                                ar.oversample_used,
                                            )
                                        })
                                    } else {
                                        // Nao existe variante adaptive LEXICAL escopada
                                        // (o ADR-0012 mede ambiguidade no BQ): aqui o
                                        // orcamento nao-saturado faz o papel do
                                        // boundary_decisive — mesmo criterio do
                                        // RecallProbe::saturated.
                                        db.recall_lexical_scoped(query, 5, &q_scope).map(|hs| {
                                            let decisive = hs.len() < 5;
                                            (
                                                hs.iter()
                                                    .map(|h| h.key.clone())
                                                    .collect::<Vec<String>>(),
                                                decisive,
                                                0u8,
                                                1usize,
                                            )
                                        })
                                    };
                                    match scan {
                                        Ok((
                                            kept_keys,
                                            boundary_decisive,
                                            escalations,
                                            oversample_used,
                                        )) => {
                                            let top_keys: Vec<String> =
                                                kept_keys.iter().take(3).cloned().collect();
                                            let scoped_hits = kept_keys.len();
                                            // c_d: contradição não-resolvida no corpus
                                            let unresolved: usize = db
                                                .conflicts()
                                                .iter()
                                                .filter(|c| {
                                                    matches!(
                                                        c.status,
                                                        neural_sgdb::ConflictStatus::Open
                                                    )
                                                })
                                                .count();
                                            // m_d: evidência OBRIGATÓRIA faltando — o
                                            // caller lista keys que PRECISAM estar no
                                            // resultado (ex.: a memory do turno anterior).
                                            let required: Vec<String> = q["required_keys"]
                                                .as_array()
                                                .map(|a| {
                                                    a.iter()
                                                        .filter_map(|v| {
                                                            v.as_str().map(String::from)
                                                        })
                                                        .collect()
                                                })
                                                .unwrap_or_default();
                                            let missing: Vec<String> = required
                                                .iter()
                                                .filter(|rk| {
                                                    let canon = db.resolve_known_key(rk);
                                                    !top_keys.contains(&canon)
                                                        && !kept_keys.contains(&canon)
                                                })
                                                .cloned()
                                                .collect();
                                            // Eq. 21: s_d ≥ θ ∧ m_d < θ_cont ∧ c_d < θ_cont.
                                            // s_d exige EVIDÊNCIA (fronteira vazia é vacuous —
                                            // "sufficient" com 0 hits seria decidir no vácuo).
                                            let sufficient = scoped_hits > 0
                                                && boundary_decisive
                                                && missing.is_empty()
                                                && unresolved == 0;
                                            json!({
                                                "index": qi, "ask": ask,
                                                "answer": {
                                                    "sufficient": sufficient,
                                                    "boundary_decisive": boundary_decisive,
                                                    "unresolved_contradictions": unresolved,
                                                    "missing_required": missing,
                                                    "hits": scoped_hits,
                                                    "scope": q_scope,
                                                    "escalations": escalations,
                                                    "oversample_used": oversample_used,
                                                    "top_keys": top_keys,
                                                }
                                            })
                                        }
                                        Err(e) => fail(&mcp_actionable_error(e)),
                                    }
                                }
                                // Relação temporal — vocabulário COMPLETO de 7
                                // valores do paper (v1.1.28.1): os timestamps de
                                // criação dão before/after/same_time; as janelas
                                // de validade bi-temporal dão during/contains/
                                // overlaps; sem informação → unknown.
                                "temporal_relation" => {
                                    let a_key = q["a_key"].as_str().unwrap_or("");
                                    let b_key = q["b_key"].as_str().unwrap_or("");
                                    let (a, b, wa, wb) = if !a_key.is_empty() && !b_key.is_empty() {
                                        // por KEY: resolve e lê janelas reais
                                        let wa = db.validity_window_of(a_key);
                                        let wb = db.validity_window_of(b_key);
                                        match (db.created_tick_of(a_key), db.created_tick_of(b_key))
                                        {
                                            (Some(x), Some(y)) => (x, y, wa, wb),
                                            _ => {
                                                answers.push(fail(
                                                    "key sem meta (created_tick desconhecido)",
                                                ));
                                                continue 'outer;
                                            }
                                        }
                                    } else {
                                        let a = q["a_created"].as_u64().unwrap_or(0);
                                        let b = q["b_created"].as_u64().unwrap_or(0);
                                        if a == 0 || b == 0 {
                                            answers.push(fail("a_created e b_created obrigatorios (ou a_key+b_key)"));
                                            continue 'outer;
                                        }
                                        (a, b, None, None)
                                    };
                                    // pontos: before/after/same_time (criação)
                                    let point_rel = if a == b {
                                        "same_time"
                                    } else if a < b {
                                        "before"
                                    } else {
                                        "after"
                                    };
                                    // intervalos: only com janelas de validade
                                    let rel = match (wa, wb) {
                                        (Some((fa, ua)), Some((fb, ub))) => {
                                            if fa >= fb && ua <= ub {
                                                "during"
                                            }
                                            // A dentro de B
                                            else if fa <= fb && ua >= ub {
                                                "contains"
                                            }
                                            // A contém B
                                            else if fa < ub && fb < ua {
                                                "overlaps"
                                            }
                                            // interseção sem contenção
                                            else {
                                                point_rel
                                            }
                                        }
                                        _ => point_rel,
                                    };
                                    json!({"index": qi, "ask": ask, "answer": {"relation": rel}})
                                }
                                // Vigência bi-temporal de um hit no instante `at`.
                                "valid_at" => {
                                    let key = q["key"].as_str().unwrap_or("");
                                    let at = q["at"].as_u64().unwrap_or(now);
                                    if key.is_empty() {
                                        answers.push(fail("key obrigatoria"));
                                        continue 'outer;
                                    }
                                    let valid = match db.validity_window_of(key) {
                                        Some((f, u)) => f <= at && at < u,
                                        None => true, // sem janela = sempre válido
                                    };
                                    json!({"index": qi, "ask": ask, "answer": {"valid": valid}})
                                }
                                // Relevância relativa: candidatos com sinais
                                // decompostos (Eq. 8/23) — o controlador pondera.
                                "candidate_relevance" => {
                                    let query = q["query"].as_str().unwrap_or("");
                                    if query.is_empty() {
                                        answers.push(fail("query obrigatoria"));
                                        continue 'outer;
                                    }
                                    let ents: Vec<String> = q["entities"]
                                        .as_array()
                                        .map(|a| {
                                            a.iter()
                                                .filter_map(|v| v.as_str().map(String::from))
                                                .collect()
                                        })
                                        .unwrap_or_default();
                                    let ent_refs: Vec<&str> =
                                        ents.iter().map(|s| s.as_str()).collect();
                                    let at = q["at"].as_u64().unwrap_or(now);
                                    match db.recall_candidates(&[], query, &ent_refs, 5, at) {
                                        Ok(cands) => json!({
                                            "index": qi, "ask": ask,
                                            "answer": {
                                                "candidates": cands.iter().map(|c| json!({
                                                    "key": c.key,
                                                    "sim_vec": c.sim_vec,
                                                    "lex_overlap": c.lex_overlap,
                                                    "shared_entities": c.shared_entities,
                                                    "recency": c.recency,
                                                    "rrf": c.rrf,
                                                })).collect::<Vec<_>>(),
                                            }
                                        }),
                                        Err(e) => fail(&mcp_actionable_error(e)),
                                    }
                                }
                                other => {
                                    let msg = if other.trim().is_empty() {
                                        String::from(
                                            "ask ausente no item: use {\"ask\":\"<uma das validas>\", ...} \
                                             (campos como \"q\"/\"options\" nao fazem parte do contrato). \
                                             validas: evidence_sufficient (query, required_keys?), \
                                             temporal_relation (a_key+b_key ou a_created+b_created), \
                                             valid_at (key, at), candidate_relevance (query, entities?, at?). \
                                             Atalho: {\"question\":\"...\"}.",
                                        )
                                    } else {
                                        format!(
                                            "ask desconhecida: {other} (validas: evidence_sufficient, temporal_relation, valid_at, candidate_relevance). shape: {{\"ask\":\"evidence_sufficient\",\"query\":\"...\"}} ou atalho {{\"question\":\"...\"}}."
                                        )
                                    };
                                    fail(&msg)
                                }
                            };
                            answers.push(ans);
                        }
                        // v1.2.0 (a): o text carrega as respostas TIPADAS em
                        // JSON — o consumidor que lê só content[0].text (o
                        // padrão) não perde mais as respostas para o
                        // structuredContent (lição do ADR-0017: o modelo lê o
                        // schema, mas o canal padrão é o text).
                        let text = format!(
                            "decide: {} respostas\n{}",
                            answers.len(),
                            serde_json::to_string(&json!({"answers": answers})).unwrap_or_default()
                        );
                        send(&json!({"jsonrpc":"2.0","id":id,"result":
                            mcp_tool_result(&text, json!({"answers": answers}), false)}));
                    }
                    // v1.1.28 (Movimento 3): prefetch de candidatos com sinais
                    // decompostos — o write path do paper, direto no MCP.
                    // ---- Trigger rules (v1.5.0): ativacao condicional ----
                    "set_trigger" => {
                        let pattern = args["pattern"].as_str().unwrap_or("");
                        if pattern.is_empty() {
                            send(&error_response(&id, -32602,
                                "parametro 'pattern' obrigatorio (glob: 'src/kernel/*.rs', 'src/kernel/**', 'tests/*')"));
                            continue;
                        }
                        let namespaces: Vec<&str> = args["namespaces"]
                            .as_array()
                            .map(|a| a.iter().filter_map(|n| n.as_str()).collect())
                            .unwrap_or_default();
                        if namespaces.is_empty() {
                            send(&error_response(
                                &id,
                                -32602,
                                "parametro 'namespaces' obrigatorio (lista nao-vazia de entities)",
                            ));
                            continue;
                        }
                        match db.set_trigger(pattern, &namespaces) {
                            Ok(()) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":format!("regra de ativacao gravada: {pattern} -> {}", namespaces.join(", "))}],
                                "structuredContent": json!({
                                    "pattern": pattern,
                                    "namespaces": namespaces,
                                    "trigger_key": neural_sgdb::trigger::trigger_key(pattern)
                                }),
                                "isError": false}})),
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                        }
                    }
                    "forget_trigger" => {
                        let pattern = args["pattern"].as_str().unwrap_or("");
                        if pattern.is_empty() {
                            send(&error_response(
                                &id,
                                -32602,
                                "parametro 'pattern' obrigatorio",
                            ));
                            continue;
                        }
                        match db.forget_trigger(pattern) {
                            Ok(removed) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":if removed {
                                    format!("regra de ativacao removida: {pattern}")
                                } else {
                                    format!("nenhuma regra para o padrao '{pattern}' (idempotente)")
                                }}],
                                "structuredContent": json!({"pattern": pattern, "removed": removed}),
                                "isError": false}})),
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                        }
                    }
                    "triggers" => {
                        // leitura das regras: todas, ou so as que casam com `path`
                        // (o "por que este arquivo ativou isso" do host).
                        let path = args["path"].as_str().filter(|p| !p.is_empty());
                        let listed = match path {
                            Some(p) => db.triggers_for_path(p),
                            None => db.trigger_rules(),
                        };
                        match listed {
                            Ok(rules) => {
                                let rows: Vec<Value> = rules
                                    .iter()
                                    .map(|r| {
                                        json!({
                                            "pattern": r.pattern,
                                            "namespaces": r.namespaces
                                        })
                                    })
                                    .collect();
                                let text = if rules.is_empty() {
                                    match path {
                                        Some(p) => format!("nenhuma regra de ativacao casa com '{p}'"),
                                        None => "nenhuma regra de ativacao registrada (curate op=set_trigger)".into(),
                                    }
                                } else {
                                    rules
                                        .iter()
                                        .map(|r| {
                                            format!(
                                                "- {} -> {}",
                                                r.pattern,
                                                r.namespaces.join(", ")
                                            )
                                        })
                                        .collect::<Vec<_>>()
                                        .join("\n")
                                };
                                send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                    "content":[{"type":"text","text":text}],
                                    "structuredContent": json!({
                                        "rules": rows,
                                        "count": rules.len(),
                                        "path": path.unwrap_or("")
                                    }),
                                    "isError": false}}))
                            }
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                        }
                    }
                    "recall_candidates" => {
                        let query = args["query"].as_str().unwrap_or("");
                        let ents: Vec<String> = args["entities"]
                            .as_array()
                            .map(|a| {
                                a.iter()
                                    .filter_map(|v| v.as_str().map(String::from))
                                    .collect()
                            })
                            .unwrap_or_default();
                        let ent_refs: Vec<&str> = ents.iter().map(|s| s.as_str()).collect();
                        let at = args["at"].as_u64().unwrap_or_else(|| {
                            std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map(|d| d.as_millis() as u64)
                                .unwrap_or(0)
                        });
                        match db.recall_candidates(&[], query, &ent_refs, 8, at) {
                            Ok(cands) => {
                                let structured = json!({ "candidates": cands.iter().map(|c| json!({
                                    "key": c.key, "text": c.text,
                                    "sim_vec": c.sim_vec, "lex_overlap": c.lex_overlap,
                                    "shared_entities": c.shared_entities,
                                    "validity": c.validity.map(|(f,u)| json!([f,u])),
                                    "recency": c.recency, "rrf": c.rrf,
                                })).collect::<Vec<_>>() });
                                let text = if cands.is_empty() {
                                    "nenhum candidato".into()
                                } else {
                                    cands
                                        .iter()
                                        .map(|c| {
                                            format!(
                                                "- {} | lex={:.2} ents={} rrf={:.4}",
                                                c.key,
                                                c.lex_overlap,
                                                c.shared_entities.join(","),
                                                c.rrf
                                            )
                                        })
                                        .collect::<Vec<_>>()
                                        .join("\n")
                                };
                                send(&json!({"jsonrpc":"2.0","id":id,"result":
                                    mcp_tool_result(&text, structured, false)}));
                            }
                            Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                        }
                    }
                    "era_report" => match db.era_report() {
                        // Objeto NOMEADO no structuredContent (mesma forma dos
                        // outros views do health): a prosa continua sendo a
                        // leitura humana.
                        Ok(r) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                        "content":[{"type":"text","text":neural_sgdb::era::era_report_lines(&r).join("\n")}],
                        "isError":false,
                        "structuredContent":{
                            "verdict": r.verdict,
                            "indexed_dims": r.indexed_dims,
                            "docs_per_dim": r.docs_per_dim.iter().map(|(d, c)| json!({"dim": d, "docs": c})).collect::<Vec<_>>(),
                            "model_ids": r.model_ids,
                            "docs_per_model": r.docs_per_model.iter().map(|(m, c)| json!({"model_id": m, "docs": c})).collect::<Vec<_>>(),
                            "bq_words_per_vec": r.bq_words_per_vec,
                            "companion_coverage": r.companion_coverage,
                            "text_bytes": r.text_bytes,
                            "plan": r.plan,
                            "estimate": {
                                "docs_to_reembed": r.estimate.docs_to_reembed,
                                "db_side_ns": r.estimate.db_side_ns,
                                "formula": r.estimate.formula
                            }
                        }}})),
                        Err(e) => send(&json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":mcp_actionable_error(e)}],"isError":true,"structuredContent":mcp_error_data(&e)}})),
                    },
                    _ => send(&unknown_tool_error(&id, &name)),
                }
                // v1.2.0 (d) — ADR-0009 §5: gatilho metrics-gated de
                // auto-persist do snapshot. Depois de QUALQUER tool que
                // escreveu (contagem via metrics), se o nº de writes desde o
                // último persist passou o limiar (função do custo medido de
                // open), persiste. Falha é log-only: o snapshot é derivado e
                // o rebuild de fallback é a garantia — nunca quebra o round
                // trip da tool que só queria escrever.
                if snapshot_policy != IndexSnapshotPolicy::Off {
                    let writes_now = db.metrics().memory_writes;
                    let stale = writes_now.saturating_sub(writes_since_idx_persist);
                    let threshold = idx_snapshot_stale_threshold(
                        db.metrics().open_rebuild_ms_last.max(open_ms_at_start),
                    );
                    if stale >= threshold {
                        let now = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_millis() as u64)
                            .unwrap_or(0);
                        match db.persist_index_snapshot(now) {
                            Ok(()) => {
                                writes_since_idx_persist = writes_now;
                                eprintln!("[neural-sgdb] idx snapshot auto-persist (writes={writes_now}, stale={stale}, threshold={threshold})");
                            }
                            Err(e) => {
                                eprintln!("[neural-sgdb] idx snapshot auto-persist falhou (log-only): {e}");
                            }
                        }
                    }
                }
            }
            "" => {
                // notificação sem method válido / malformada
                send(&error_response(&id, -32600, "Invalid request"));
            }
            _ => {
                // Metodo desconhecido. server/discover JA e servido (dual-era);
                // clientes legados que sondarem recebem DiscoverResult e seguem.
                send(&error_response(&id, -32601, "Method not found"));
            }
        }
    }
    CURRENT_PEER.with(|c| c.set(None));
    // Remove o endpoint compartilhado antes do persist final: quem chegar
    // depois abre o DB como dono (nao ha mais peers ativos).
    drop(broker);
    // EOF no stdin = shutdown LIMPO: com snapshot ligado, persiste o estado
    // final e marca `clean` (o mount só aceita clean; open grava dirty).
    if snapshot_policy != IndexSnapshotPolicy::Off {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        match db
            .persist_index_snapshot(now)
            .and_then(|()| db.mark_index_snapshot_clean())
        {
            Ok(()) => eprintln!("[neural-sgdb] snapshot final persistido (clean)"),
            Err(e) => eprintln!("[neural-sgdb] snapshot final falhou: {e}"),
        }
    }
    eprintln!("[neural-sgdb] stdin fechado - encerrando");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_resource_uri_ok_and_bad() {
        let (l, k) = parse_resource_uri("memory://L4/doc%2Fum").unwrap();
        assert_eq!(l, neural_sgdb::MemoryLayer::L4Semantic);
        assert_eq!(k, "doc%2Fum");
        assert!(parse_resource_uri("memory://").is_none());
        assert!(parse_resource_uri("http://L4/x").is_none());
        assert!(parse_resource_uri("memory://L9/x").is_none());
    }

    #[test]
    fn broker_publishes_and_accepts_authenticated_peer() {
        use std::io::{Read as _, Write as _};
        let db = std::env::temp_dir().join(format!("nsgdb_broker_unit_{}.db", std::process::id()));
        let db_s = db.to_string_lossy().to_string();
        let path = broker_path_for(&db_s);
        let _ = std::fs::remove_file(&path);
        let (tx, rx) = std::sync::mpsc::channel::<Inbound>();
        let guard = start_broker(&db_s, tx).expect("broker");
        let info: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let port = info["port"].as_u64().unwrap() as u16;
        let token = info["token"].as_str().unwrap().to_string();
        // token errado: fecha sem OK
        let mut bad = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let _ = bad.set_read_timeout(Some(std::time::Duration::from_secs(2)));
        writeln!(bad, "AUTH nope").unwrap();
        let mut buf = [0u8; 8];
        assert_eq!(
            bad.read(&mut buf).unwrap_or(0),
            0,
            "token errado nao recebe OK"
        );
        // token certo: OK + linha entra na fila como BrokerLine
        let mut ok = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let _ = ok.set_read_timeout(Some(std::time::Duration::from_secs(2)));
        writeln!(ok, "AUTH {token}").unwrap();
        ok.flush().unwrap();
        let mut ack = [0u8; 3];
        ok.read_exact(&mut ack).unwrap();
        assert_eq!(&ack, b"OK\n");
        writeln!(ok, "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}}").unwrap();
        ok.flush().unwrap();
        match rx
            .recv_timeout(std::time::Duration::from_secs(3))
            .expect("linha do peer")
        {
            Inbound::BrokerLine { peer, line } => {
                assert!(peer > 0);
                assert!(matches!(line, LineIn::Line(_)));
            }
            _ => panic!("esperava BrokerLine"),
        }
        drop(ok);
        drop(guard);
        assert!(!path.exists(), "guard remove o .broker");
        let _ = std::fs::remove_file(&db);
    }

    #[test]
    fn broker_doctor_reports_ok_stale_and_invalid() {
        let db = std::env::temp_dir().join(format!("nsgdb_doctor_unit_{}.db", std::process::id()));
        let db_s = db.to_string_lossy().to_string();
        let path = broker_path_for(&db_s);
        let _ = std::fs::remove_file(&path);
        // Sem .broker: saudavel (nada publicado).
        assert_eq!(broker_doctor(&db_s), 0);
        // Broker real: handshake autenticado OK.
        let (tx, _rx) = std::sync::mpsc::channel::<Inbound>();
        let guard = start_broker(&db_s, tx).expect("broker");
        assert_eq!(broker_doctor(&db_s), 0);
        drop(guard);
        // .broker stale: JSON valido, porta sem listener -> problema.
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let dead_port = listener.local_addr().unwrap().port();
        drop(listener);
        std::fs::write(
            &path,
            format!(
                "{{\"pid\":1,\"port\":{dead_port},\"token\":\"x\",\"mcp_contract\":\"{MCP_CONTRACT_VERSION}\",\"version\":\"x\"}}"
            ),
        )
        .unwrap();
        assert_eq!(broker_doctor(&db_s), 1);
        // .broker invalido -> problema.
        std::fs::write(&path, "{not json").unwrap();
        assert_eq!(broker_doctor(&db_s), 1);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&db);
    }

    #[test]
    fn broker_publishes_peers_and_proxy_rejects_contract() {
        use std::io::Write as _;
        let db =
            std::env::temp_dir().join(format!("nsgdb_broker_peers_unit_{}.db", std::process::id()));
        let db_s = db.to_string_lossy().to_string();
        let path = broker_path_for(&db_s);
        let _ = std::fs::remove_file(&path);
        let (tx, _rx) = std::sync::mpsc::channel::<Inbound>();
        let guard = start_broker(&db_s, tx).expect("broker");
        let info: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(info["peers"], json!(0), ".broker nasce com peers=0");
        // proxy conecta e autentica; o dono publica peers=1 no .broker
        let stream = connect_and_auth_owner(&path).expect("connect+auth");
        let mut seen_one = false;
        for _ in 0..100 {
            if let Ok(raw) = std::fs::read_to_string(&path) {
                if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                    if v["peers"] == json!(1) {
                        seen_one = true;
                        break;
                    }
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(seen_one, ".broker deve publicar peers=1 com peer conectado");
        drop(stream);
        let mut seen_zero = false;
        for _ in 0..100 {
            if let Ok(raw) = std::fs::read_to_string(&path) {
                if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                    if v["peers"] == json!(0) {
                        seen_zero = true;
                        break;
                    }
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(seen_zero, ".broker deve voltar a peers=0 quando o peer sai");
        // contrato divergente: connect_and_auth_owner recusa com mensagem acionavel
        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        v["mcp_contract"] = json!("0.0.0");
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(v.to_string().as_bytes()).unwrap();
        drop(f);
        let err = connect_and_auth_owner(&path).unwrap_err();
        assert!(err.contains("contrato do broker"), "{err}");
        drop(guard);
        let _ = std::fs::remove_file(&db);
    }

    #[test]
    fn broker_peer_admitted_respects_cap() {
        assert!(broker_peer_admitted(0));
        assert!(broker_peer_admitted(MAX_BROKER_PEERS - 1));
        assert!(!broker_peer_admitted(MAX_BROKER_PEERS));
        assert!(!broker_peer_admitted(MAX_BROKER_PEERS + 5));
    }

    #[test]
    fn tie_margin_from_env_text() {
        assert_eq!(parse_tie_margin("0"), Some(0));
        assert_eq!(parse_tie_margin(" 200 "), Some(200));
        assert_eq!(parse_tie_margin(""), None);
        assert_eq!(parse_tie_margin("abc"), None);
        assert_eq!(parse_tie_margin("-1"), None);
    }

    #[test]
    fn scope_from_cwd_derives_slug_and_precedence() {
        use std::path::Path;
        assert_eq!(
            project_scope_from_path(Path::new("/home/u/neural-sgdb")).as_deref(),
            Some("project/neural-sgdb")
        );
        assert_eq!(
            project_scope_from_path(Path::new("/home/u/My Project!")).as_deref(),
            Some("project/my-project")
        );
        assert_eq!(
            project_scope_from_path(Path::new("/tmp/Repo_2.x")).as_deref(),
            Some("project/repo_2-x")
        );
        assert_eq!(project_scope_from_path(Path::new("/")), None);
        assert_eq!(
            project_scope_from_path(Path::new("/tmp/--")).as_deref(),
            None
        );
        assert!(parse_scope_from_cwd("1"));
        assert!(parse_scope_from_cwd(" 1 "));
        assert!(!parse_scope_from_cwd("0"));
        assert!(!parse_scope_from_cwd("true"));
        assert!(!parse_scope_from_cwd(""));
        let cwd = Path::new("/home/u/neural-sgdb");
        // DEFAULT_SCOPE vence o cwd
        assert_eq!(
            resolve_default_scope(Some("project/outro"), Some("1"), Some(cwd)).as_deref(),
            Some("project/outro")
        );
        // sem DEFAULT_SCOPE e opt-in ligado: deriva do cwd
        assert_eq!(
            resolve_default_scope(None, Some("1"), Some(cwd)).as_deref(),
            Some("project/neural-sgdb")
        );
        // opt-in desligado / env vazia = sem default (global)
        assert_eq!(resolve_default_scope(None, Some("0"), Some(cwd)), None);
        assert_eq!(resolve_default_scope(Some(""), None, Some(cwd)), None);
    }

    #[test]
    fn maintenance_env_and_owner_only_expire_old() {
        assert_eq!(parse_maintenance_ms(None), 0);
        assert_eq!(parse_maintenance_ms(Some("")), 0);
        assert_eq!(parse_maintenance_ms(Some("0")), 0);
        assert_eq!(parse_maintenance_ms(Some("abc")), 0);
        assert_eq!(parse_maintenance_ms(Some("500")), 1_000, "minimo 1000 ms");
        assert_eq!(parse_maintenance_ms(Some(" 5000 ")), 5_000);
        // Manutencao do dono: expira janela vencida (marca Invalidated) sem apagar.
        let mut db = Sgdb::open(neural_sgdb::InMemory::new()).unwrap();
        db.remember_semantic("vence", "texto vencido", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        db.remember_semantic("fica", "texto vivo", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        db.set_validity("md/L4/vence", 0, 100).unwrap();
        run_owner_maintenance(&mut db, 1_000);
        assert_eq!(
            db.get_state("md/L4/vence").unwrap(),
            MemoryState::Invalidated
        );
        assert_eq!(db.get_state("md/L4/fica").unwrap(), MemoryState::Active);
        assert!(
            db.meta("md/L4/vence").unwrap().is_some(),
            "expire_old nao apaga"
        );
    }

    #[test]
    fn paginate_pages_and_cursor() {
        let items: Vec<u32> = (0..10).collect();
        let (p1, c1) = paginate(&items, None, 4);
        assert_eq!(p1, vec![0, 1, 2, 3]);
        assert_eq!(c1.as_deref(), Some("4"));
        let (p2, c2) = paginate(&items, c1.as_deref(), 4);
        assert_eq!(p2, vec![4, 5, 6, 7]);
        assert_eq!(c2.as_deref(), Some("8"));
        let (p3, c3) = paginate(&items, c2.as_deref(), 4);
        assert_eq!(p3, vec![8, 9]);
        assert_eq!(c3, None, "última página não tem nextCursor");
        // cursor inválido → volta ao início
        let (p, _) = paginate(&items, Some("xyz"), 2);
        assert_eq!(p, vec![0, 1]);
    }

    #[test]
    fn paginate_hostile_size_does_not_panic() {
        let items: Vec<u32> = (0..10).collect();
        // pageSize hostil (u64::MAX → usize::MAX) com cursor ≥ 1 não pode
        // estourar `off + size` nem alocar além dos itens (regressão P0-8).
        let (p, next) = paginate(&items, Some("1"), usize::MAX);
        assert_eq!(p.len(), items.len() - 1, "clamp: página limitada aos itens");
        assert_eq!(next, None, "cursor 1 + tudo → não há next");
        // cursor no fim + size hostil
        let (p, next) = paginate(&items, Some("9"), usize::MAX);
        assert_eq!(p, vec![9]);
        assert_eq!(next, None);
        // tamanho acima do clamp não muda semântica legítima (page 0)
        let (p, next) = paginate(&items, None, 2000);
        assert_eq!(p, items);
        assert_eq!(next, None);
    }

    #[test]
    fn lazy_recall_pages_match_full_topk() {
        // v1.1.3 S5: a paginação lazy busca `off+size` hits em vez de top-100
        // fixo. O contrato é que a página do prefixo lazy == a página do
        // top-k completo (recall é determinístico por (score, key) — top-(n+1)
        // é um prefixo de top-N). Pina o invariante contra regressão futura.
        let mut db = neural_sgdb::Sgdb::open(neural_sgdb::InMemory::new()).unwrap();
        let mut texts = Vec::new();
        for i in 0..12 {
            let t = format!("memoria de teste numero {:02} {}", i, "overlap comum");
            texts.push(t.clone());
            db.remember_semantic(&format!("k{:02}", i), &t, &[1.0, -1.0, 1.0, -1.0])
                .unwrap();
        }
        let q = [1.0, -1.0, 1.0, -1.0];
        // "top-k completo" = o teto antigo (100); lazy = off+size+1 por página
        // (a sentinela +1 só sonda a próxima página — não muda o conteúdo).
        let full = db.recall(&q, 100).unwrap();
        assert_eq!(full.len(), 12);
        let mut cursor: Option<String> = None;
        let mut collected = Vec::new();
        for _ in 0..5 {
            let off = cursor
                .as_deref()
                .and_then(|c| c.parse::<usize>().ok())
                .unwrap_or(0);
            let size = 3usize;
            let need = off.saturating_add(size).saturating_add(1);
            let all = db.recall(&q, need).unwrap();
            let (page, next) = paginate(&all, cursor.as_deref(), size);
            assert!(!page.is_empty(), "página vazia antes do fim do conjunto");
            // cada página lazy == fatia do top-k completo (determinismo)
            for (i, h) in page.iter().enumerate() {
                assert_eq!(h.key, full[off + i].key, "página lazy divergiu do top-k");
            }
            collected.extend(page.into_iter().map(|h| h.key));
            cursor = next;
            if cursor.is_none() {
                break;
            }
        }
        assert_eq!(cursor, None, "deve ter iterado o conjunto inteiro");
        assert_eq!(collected.len(), 12);
        // sem duplicatas entre páginas
        let uniq: std::collections::HashSet<_> = collected.iter().collect();
        assert_eq!(uniq.len(), 12, "paginação repetiu hits");
    }

    #[test]
    fn mcp_contract_tool_count() {
        assert_eq!(EXPECTED_MCP_TOOL_COUNT, 5);
        assert_eq!(mcp_listed_tools().as_array().map(|a| a.len()), Some(5));
        assert_eq!(
            expand_tool("era_report", &serde_json::json!({})),
            "era_report"
        );
        assert_eq!(
            expand_tool("health", &serde_json::json!({"view":"era"})),
            "era_report"
        );
        assert_eq!(
            expand_tool("health", &serde_json::json!({"view":"tensions"})),
            "health"
        );
        assert_eq!(
            expand_tool("curate", &serde_json::json!({"op":"reinforce"})),
            "reinforce"
        );
        assert_eq!(
            expand_tool("recall", &serde_json::json!({"entities":["doc/protocol"]})),
            "recall_entities"
        );
        // v1.5.0: as ops de trigger sao curate ops (nao tools novas)
        assert_eq!(
            expand_tool("curate", &serde_json::json!({"op":"set_trigger"})),
            "set_trigger"
        );
        assert_eq!(
            expand_tool("curate", &serde_json::json!({"op":"triggers"})),
            "triggers"
        );
    }

    /// v1.5.0 (licao v1.1.23/v1.4.4): o modelo le o SCHEMA, nao o codigo. Toda
    /// op/arg servido pelo handler tem de estar anunciado em `tools/list`.
    #[test]
    fn trigger_surface_is_announced() {
        let tools = mcp_listed_tools();
        let find = |name: &str| -> String {
            tools
                .as_array()
                .and_then(|ts| ts.iter().find(|t| t["name"] == name))
                .map(|t| t.to_string())
                .unwrap_or_default()
        };
        let curate = find("curate");
        for op in ["set_trigger", "forget_trigger", "triggers"] {
            assert!(
                curate.contains(&format!("\"{op}\"")),
                "op {op} nao anunciada"
            );
        }
        for arg in ["pattern", "namespaces"] {
            assert!(
                curate.contains(&format!("\"{arg}\"")),
                "arg {arg} nao anunciado"
            );
        }
        let recall = find("recall");
        assert!(
            recall.contains("\"path\""),
            "arg path nao anunciado no recall"
        );
    }

    /// A superficie de alias e uma TABELA, nao prosa. Antes isto era "os 23
    /// nomes antigos" num comentario — e a contagem ja estava velha (o
    /// rework v1.1.8 nao conhecia as ops cognitivas nem o harness).
    #[test]
    fn alias_surface_is_consistent() {
        // sem duplicatas
        let mut seen: Vec<&str> = ALIAS_SURFACE.to_vec();
        seen.sort_unstable();
        let before = seen.len();
        seen.dedup();
        assert_eq!(seen.len(), before, "alias duplicado em ALIAS_SURFACE");
        // as 5 tools LISTADAS nao podem aparecer como alias
        for t in LISTED_TOOLS {
            assert!(
                !ALIAS_SURFACE.contains(t),
                "'{t}' e listada — nao pode estar na superficie de alias"
            );
        }
        // nomes de tool sao snake_case minusculo
        for t in ALIAS_SURFACE {
            assert!(
                t.chars().all(|c| c.is_ascii_lowercase() || c == '_'),
                "'{t}' fora do padrao snake_case"
            );
        }
        // tripwire: a superficie derivada do dispatch tem 40 nomes. Se um arm
        // novo for adicionado sem entrar aqui, o `did_you_mean` fica cego.
        assert_eq!(
            ALIAS_SURFACE.len(),
            40,
            "superficie de alias mudou (P0.2: CORE_ALIASES + DEPRECATED_ALIASES)"
        );
        // P0.2: a partição curada/deprecada cobre EXATAMENTE a superficie
        // (sem sobreposição, sem buraco) — prosa não trava contra drift.
        let mut partition: Vec<&str> = CORE_ALIASES
            .iter()
            .chain(DEPRECATED_ALIASES.iter())
            .copied()
            .collect();
        partition.sort_unstable();
        let mut surface: Vec<&str> = ALIAS_SURFACE.to_vec();
        surface.sort_unstable();
        assert_eq!(
            partition, surface,
            "CORE+DEPRECATED diverge de ALIAS_SURFACE"
        );
        assert!(
            CORE_ALIASES.iter().all(|t| !DEPRECATED_ALIASES.contains(t)),
            "alias em ambas as listas"
        );
        assert_eq!(LISTED_TOOLS.len(), EXPECTED_MCP_TOOL_COUNT);
    }

    /// v1.4.5 (fragmento de superficie): a prosa dos docs nasce das constantes.
    #[test]
    fn surface_fragment_derives_from_constants() {
        let f = mcp_surface_fragment();
        assert!(
            f.contains(&format!("`{}`", MCP_CONTRACT_VERSION)),
            "versao do contrato no fragmento"
        );
        assert!(f.contains(&format!("**{}** tools", EXPECTED_MCP_TOOL_COUNT)));
        assert!(f.contains(&format!("**{}** aliases", ALIAS_SURFACE.len())));
        for t in LISTED_TOOLS {
            assert!(
                f.contains(&format!("`{t}`")),
                "tool {t} ausente do fragmento"
            );
        }
        for t in ALIAS_SURFACE {
            assert!(
                f.contains(&format!("`{t}`")),
                "alias {t} ausente do fragmento"
            );
        }
        // a particao curada/deprecada cobre EXATAMENTE a surface
        assert_eq!(
            CORE_ALIASES.len() + DEPRECATED_ALIASES.len(),
            ALIAS_SURFACE.len()
        );
    }

    /// P0.2: `contract.json` é o contrato publicado — pinado contra drift.
    /// v1.6.0 (issue #2): `author=system`/`layer=` retornava ANTES do branch
    /// condicional; `create_only`/`expect_version` eram ignorados e a
    /// escrita operacional duplicava em silencio.
    #[test]
    fn cas_applies_to_operational_layer_path() {
        let mut db = neural_sgdb::Sgdb::open(neural_sgdb::InMemory::new()).unwrap();
        let params = serde_json::json!({
            "text": "trace operacional",
            "key": "op/cas/1",
            "author": "system",
            "layer": "L3",
            "create_only": true,
        });
        let first = remember_one(&mut db, &params, None, None).expect("primeira escrita");
        assert!(matches!(first, RememberOneResult::Written { .. }));
        let second = remember_one(&mut db, &params, None, None).expect("segunda escrita");
        assert!(
            matches!(second, RememberOneResult::Conflict { .. }),
            "create_only ignorado no caminho author=system/layer="
        );
        let mut bump = params.clone();
        bump["create_only"] = serde_json::json!(false);
        bump["expect_version"] = serde_json::json!("versao-errada");
        let third = remember_one(&mut db, &bump, None, None).expect("terceira escrita");
        assert!(
            matches!(third, RememberOneResult::Conflict { .. }),
            "expect_version ignorado no caminho author=system/layer="
        );
    }

    #[test]
    fn contract_json_is_pinned() {
        let doc: Value =
            serde_json::from_str(&contract_document()).expect("contract_document é JSON");
        let disk = std::fs::read_to_string("contract.json")
            .unwrap_or_else(|_| panic!("contract.json ausente — é a superfície pública P0.2"));
        let disk: Value = serde_json::from_str(&disk).expect("contract.json é JSON");
        assert_eq!(doc, disk, "contract.json desatualizado vs o servidor");
    }

    #[test]
    fn did_you_mean_suggests_prefix_and_typos() {
        assert!(
            did_you_mean("recal").first().is_some_and(|s| s == "recall"),
            "prefixo deve sugerir a tool canonica"
        );
        assert!(
            did_you_mean("remembr").iter().any(|s| s == "remember"),
            "typo de 1 char deve ser corrigido"
        );
        assert!(
            did_you_mean("remember_episodic")
                .iter()
                .any(|s| s == "remember_episodic"),
            "nome legado real e sugerido"
        );
        assert!(
            did_you_mean("qqzzqqzz").is_empty(),
            "nome sem nada perto nao inventa sugestao"
        );
        // determinismo: o mesmo nome devolve sempre o mesmo (retry previsivel)
        assert_eq!(did_you_mean("recal"), did_you_mean("recal"));
        assert!(did_you_mean("recal").len() <= 3, "no maximo 3 sugestoes");
    }

    #[test]
    fn edit_distance_basics() {
        assert_eq!(edit_distance("", ""), 0);
        assert_eq!(edit_distance("abc", "abc"), 0);
        assert_eq!(edit_distance("abc", "abd"), 1);
        assert_eq!(edit_distance("abc", ""), 3);
        assert_eq!(edit_distance("recall", "recal"), 1);
    }

    /// O erro enriquecido CONTINUA sendo um erro (`-32602`), so ganha `data`:
    /// mudar para sucesso seria quebrar o contrato de quem detecta falha.
    #[test]
    fn unknown_tool_error_stays_an_error_and_carries_hints() {
        let v = unknown_tool_error(&serde_json::json!(1), "recal");
        assert_eq!(v["error"]["code"], -32602, "o codigo de erro nao muda");
        assert_eq!(v["error"]["message"], "Unknown tool");
        assert_eq!(v["error"]["data"]["tool"], "recal");
        assert_eq!(v["error"]["data"]["alias_count"], 40);
        assert_eq!(
            v["error"]["data"]["listed_tools"]
                .as_array()
                .map(|a| a.len()),
            Some(5)
        );
        let hints = v["error"]["data"]["did_you_mean"].as_array().unwrap();
        assert!(hints.iter().any(|h| h == "recall"), "{v}");
    }

    /// `health(view=index)` expoe o oraculo (ADR-0011) sem pagar o custo no
    /// `health` default — e o `expand_tool` nao o desvia para outra tool.
    #[test]
    fn health_view_index_is_reachable_and_not_remapped() {
        assert_eq!(
            expand_tool("health", &serde_json::json!({"view":"index"})),
            "health"
        );
        let mut db = neural_sgdb::Sgdb::open(neural_sgdb::InMemory::new()).unwrap();
        db.remember_text_with(
            "idx/a",
            "corpo do doc de indice",
            neural_sgdb::RememberOptions::default(),
        )
        .unwrap();
        let h = db.health();
        assert_eq!(h.open_rebuild_ms_max >= h.open_rebuild_ms_last, true);
        assert!(h.opens >= 1);
        assert_ne!(
            db.index_fingerprint(),
            0,
            "fingerprint de corpus nao-trivial"
        );
    }

    #[test]
    fn embedder_model_id_maps_host_labels_to_era() {
        // via B: rótulo multilíngue → model_id da era; demo/none não declaram
        // (a doutrina: demo não é semântico).
        assert_eq!(
            embedder_model_id_for("multilingual"),
            Some("paraphrase-multilingual-MiniLM-L12-v2-384")
        );
        assert_eq!(
            embedder_model_id_for("candle"),
            embedder_model_id_for("multilingual")
        );
        assert_eq!(
            embedder_model_id_for("onnx"),
            embedder_model_id_for("local")
        );
        assert_eq!(embedder_model_id_for("demo"), Some("demo-256"));
        assert_eq!(embedder_model_id_for("none"), None);
        assert_eq!(embedder_model_id_for(""), None);
    }

    #[test]
    fn embedder_model_id_resolution_http_uses_env_override() {
        // O modelo real atras de `http` roda fora do crate: o model_id vem de
        // NEURAL_SGDB_EMBEDDER_MODEL_ID (opcional). Ausente/vazio = None.
        assert_eq!(resolve_embedder_model_id("http", None), None);
        assert_eq!(resolve_embedder_model_id("http", Some("   ")), None);
        assert_eq!(
            resolve_embedder_model_id("http", Some(" qwen3-embedding-0.6b-1024 ")).as_deref(),
            Some("qwen3-embedding-0.6b-1024")
        );
        // none nunca declara model_id; demo ignora o override (demo-256).
        assert_eq!(resolve_embedder_model_id("none", Some("x")), None);
        assert_eq!(
            resolve_embedder_model_id("demo", Some("x")).as_deref(),
            Some("demo-256")
        );
        assert_eq!(
            resolve_embedder_model_id("multilingual", None).as_deref(),
            Some("paraphrase-multilingual-MiniLM-L12-v2-384")
        );
    }

    #[test]
    fn http_body_checked_distinguishes_failure_modes() {
        let ok =
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}";
        assert_eq!(http_body_checked(ok), Ok("{}"));
        assert!(http_response_complete(ok));
        // header case-insensitive (HTTP/1.0 e content-length minusculo)
        let lower = b"HTTP/1.0 200 OK\r\ncontent-length: 2\r\n\r\n{}";
        assert_eq!(http_body_checked(lower), Ok("{}"));
        // sem Content-Length nao e "resposta truncada"
        let no_len = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{}";
        assert!(http_body_checked(no_len)
            .unwrap_err()
            .contains("sem Content-Length"));
        assert!(!http_response_complete(no_len));
        // corpo anunciado mas incompleto (EOF/timeout antes do corpo)
        let truncated = b"HTTP/1.1 200 OK\r\nContent-Length: 20\r\n\r\n{}";
        assert!(http_body_checked(truncated)
            .unwrap_err()
            .contains("truncada"));
        assert!(!http_response_complete(truncated));
        assert!(http_response_complete(
            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}"
        ));
        // status != 200 explicito (em vez de "sem campo embedding")
        let http500 = b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 2\r\n\r\n{}";
        assert!(http_body_checked(http500).unwrap_err().contains("nao-200"));
        // cabecalho incompleto / invalido / Content-Length invalido
        assert!(http_body_checked(b"HTTP/1.1 200 OK\r\n")
            .unwrap_err()
            .contains("cabecalho"));
        assert!(http_body_checked(b"nao e http")
            .unwrap_err()
            .contains("cabecalho"));
        let bad_len = b"HTTP/1.1 200 OK\r\nContent-Length: abc\r\n\r\n{}";
        assert!(http_body_checked(bad_len)
            .unwrap_err()
            .contains("Content-Length invalido"));
        let bad_utf8 = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n\xff\xfe";
        assert!(http_body_checked(bad_utf8)
            .unwrap_err()
            .contains("nao-UTF8"));
        assert_eq!(HTTP_EMBED_MAX_RESPONSE_BYTES, 1024 * 1024);
        assert!(HTTP_EMBED_TIMEOUT >= std::time::Duration::from_secs(1));
    }

    /// Servidor stub local: le a requisicao ate o EOF (o HttpEmbedder faz
    /// shutdown(Write) depois de enviar) e responde bytes fixos.
    fn spawn_http_stub(
        response: &'static [u8],
        seen: &std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    ) -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind stub");
        let port = listener.local_addr().expect("addr").port();
        let seen = std::sync::Arc::clone(seen);
        std::thread::spawn(move || {
            for stream in listener.incoming().take(4).flatten() {
                let mut s = stream;
                let _ = s.set_read_timeout(Some(std::time::Duration::from_millis(500)));
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    match s.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            buf.extend_from_slice(&chunk[..n]);
                            if buf.len() > 16_384 {
                                break;
                            }
                        }
                    }
                }
                seen.lock().unwrap().extend_from_slice(&buf);
                let _ = s.write_all(response);
                let _ = s.flush();
            }
        });
        port
    }

    #[test]
    fn http_embedder_posts_contract_and_parses_embedding() {
        let payload = r#"{"embedding":[0.5,-0.5,1.0]}"#;
        let resp: &'static [u8] = Box::leak(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                payload.len(),
                payload
            )
            .into_bytes()
            .into_boxed_slice(),
        );
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let port = spawn_http_stub(resp, &seen);
        let e = HttpEmbedder {
            host: "127.0.0.1".into(),
            port,
            timeout: std::time::Duration::from_secs(2),
        };
        assert_eq!(e.embed("ola mundo").unwrap(), vec![0.5, -0.5, 1.0]);
        let req = String::from_utf8(seen.lock().unwrap().clone()).unwrap();
        assert!(req.starts_with("POST /embed HTTP/1.1\r\n"), "{req:?}");
        assert!(req.contains("\"text\":\"ola mundo\""), "{req:?}");
    }

    #[test]
    fn http_embedder_surfaces_http_error_and_read_timeout() {
        let payload = r#"{"error":"modelo fora do ar"}"#;
        let resp: &'static [u8] = Box::leak(
            format!(
                "HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                payload.len(),
                payload
            )
            .into_bytes()
            .into_boxed_slice(),
        );
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let port = spawn_http_stub(resp, &seen);
        let e = HttpEmbedder {
            host: "127.0.0.1".into(),
            port,
            timeout: std::time::Duration::from_secs(2),
        };
        let err = e.embed("x").unwrap_err().to_string();
        assert!(err.contains("nao-200"), "{err}");

        // endpoint que aceita a conexao mas nunca responde: o timeout curto
        // (nao os 10s default) encerra e vira erro acionavel.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind mudo");
        let port = listener.local_addr().expect("addr").port();
        std::thread::spawn(move || {
            for stream in listener.incoming().take(2).flatten() {
                std::thread::sleep(std::time::Duration::from_millis(800));
                drop(stream);
            }
        });
        let e = HttpEmbedder {
            host: "127.0.0.1".into(),
            port,
            timeout: std::time::Duration::from_millis(150),
        };
        let err = e.embed("x").unwrap_err().to_string();
        assert!(err.contains("timeout"), "{err}");
    }

    #[test]
    fn mcp_actionable_error_hints_era_report() {
        let msg = mcp_actionable_error("Invalid: query dims not in indexed_embedding_dims()");
        assert!(msg.contains("era_report"), "{msg}");
    }

    #[test]
    fn adr0008_recall_default_is_lexical() {
        // P0.1: sem vetor e sem embedder real -> lexical (ADR-0008).
        let lexical = resolve_retrieval_mode(&serde_json::json!({"query": "x"}), "none").unwrap();
        assert_eq!(lexical, "lexical");
        // demo NAO e semantico: default continua lexical.
        let demo = resolve_retrieval_mode(&serde_json::json!({"query": "x"}), "demo").unwrap();
        assert_eq!(demo, "lexical");
        // host embedder REAL eleva o default para hybrid (semantico+lexical).
        let real = resolve_retrieval_mode(&serde_json::json!({"query": "x"}), "http").unwrap();
        assert_eq!(real, "hybrid");
        // embedding do caller -> semantic.
        let with_vec = resolve_retrieval_mode(
            &serde_json::json!({"query": "x", "embedding": [1.0, -1.0]}),
            "none",
        )
        .unwrap();
        assert_eq!(with_vec, "semantic");
        // mode explicito sem vetor -> erro que cita as rotas.
        let denied = resolve_retrieval_mode(
            &serde_json::json!({"query": "x", "mode": "semantic"}),
            "none",
        );
        assert!(denied.unwrap_err().contains("ADR-0008"));
        // demo conta como fonte para mode explicito.
        let demo_host =
            resolve_retrieval_mode(&serde_json::json!({"query": "x", "mode": "hybrid"}), "demo")
                .unwrap();
        assert_eq!(demo_host, "hybrid");
    }

    /// v1.7.0 — anunciado == servido: o schema e o `expand_tool` concordam com
    /// o que o handler faz. Sem isto a feature existe na lib e e' invisivel
    /// (ou pior: anunciada e nao servida).
    #[test]
    fn v170_surface_announces_attention_resolution_and_adaptive() {
        let tools = mcp_listed_tools();
        let by_name = |n: &str| {
            tools
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["name"] == n)
                .unwrap_or_else(|| panic!("tool {n} ausente"))
        };
        let enum_of = |t: &serde_json::Value, path: &str| -> Vec<String> {
            let mut v = t.clone();
            for seg in path.split('.') {
                v = v[seg].clone();
            }
            v.as_array()
                .unwrap()
                .iter()
                .map(|x| x.as_str().unwrap().to_string())
                .collect()
        };
        let curate = by_name("curate");
        let ops = enum_of(&curate, "inputSchema.properties.op.enum");
        for op in ["set_attention", "ack_attention", "attention"] {
            assert!(
                ops.iter().any(|o| o == op),
                "curate nao anuncia {op}: {ops:?}"
            );
            // o dispatcher de `curate` casa pelo NOME da op (expand_tool ->
            // arm); anunciar no enum e remapear para outra tool seria o bug.
            assert_eq!(
                expand_tool("curate", &serde_json::json!({"op": op})),
                op,
                "{op} anunciada mas nao roteada"
            );
        }
        let props = &curate["inputSchema"]["properties"];
        assert!(
            props["include_resolution"].is_object(),
            "include_resolution ausente"
        );
        assert!(props["class"].is_object());
        assert!(props["include_acknowledged"].is_object());

        let health_views = enum_of(by_name("health"), "inputSchema.properties.view.enum");
        assert!(
            health_views.iter().any(|v| v == "attention"),
            "{health_views:?}"
        );

        let rem = &by_name("remember")["inputSchema"]["properties"];
        assert!(rem["attention"].is_object());
        assert!(rem["attention_ttl_ms"].is_object());
        assert!(rem["attention_reason"].is_object());

        let rcl = &by_name("recall")["inputSchema"]["properties"];
        assert!(rcl["adaptive"].is_object());
        assert!(rcl["adaptive_max_oversample"].is_object());

        // servido de ponta a ponta no core (mesma semantica do handler)
        use neural_sgdb::attention::AttentionClass;
        let mut db = neural_sgdb::Sgdb::open(neural_sgdb::InMemory::new()).unwrap();
        let out = db
            .remember_text_with(
                "att/a",
                "checar o patch",
                neural_sgdb::RememberOptions::default(),
            )
            .unwrap();
        db.set_attention(&out.storage_key, AttentionClass::Verify, 1_000, "teste")
            .unwrap();
        let page = db.list_attention(500, None, false, 10).unwrap();
        assert_eq!(page.counts.verify, 1);
        assert_eq!(page.items.len(), 1);
        let acked = db.ack_attention(&out.storage_key, 600).unwrap();
        assert_eq!(acked.ack_tick, 600);
        assert_eq!(
            db.list_attention(600, None, false, 10).unwrap().items.len(),
            0
        );
    }
}
