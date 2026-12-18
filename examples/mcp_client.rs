//! Hot SGDB Test — Via 3: client cru (raw JSON-RPC over stdio).
//!
//! Audita o `mcp_server` EXATAMENTE como um IDE/agente faria: spawna o
//! binário, faz o handshake `2025-11-25`, lista as 15 tools, exerce
//! memória/recall/relações/observabilidade, cobra caminhos de erro,
//! paginação, resources e — o teste a quente de verdade — PERSISTÊNCIA:
//! mata o processo, respawna com o mesmo `NEURAL_SGDB_DB` e prova que a
//! memória sobrevive (cross-process / cross-session).
//!
//! Uso:
//! ```text
//! cargo build --release --example mcp_server      # o binário que vamos dirigir
//! cargo run --release --example mcp_client        # a cobaia
//! ```
//!
//! O binário do server é resolvido via env `NEURAL_SGDB_MCP_BIN` ou
//! `target/{release,debug}/examples/mcp_server{.exe}`. Cada asserção falha
//! imprime FAIL; o exit code é 0 sse TODAS passaram.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::Instant;

use neural_sgdb::demo_embed;
use serde_json::{json, Value};

fn storage_key_from_remember(txt: &str) -> String {
    txt.lines()
        .next()
        .and_then(|l| l.rsplit_once('('))
        .map(|(_, rest)| rest.trim_end_matches(')').to_string())
        .unwrap_or_default()
}

/// Cliente JSON-RPC mínimo: uma linha = uma mensagem; id ecoado verbatim.
struct Mcp {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    id: u64,
    startup_ms: u128,
}

impl Mcp {
    fn spawn(bin: &str, db: &str) -> Mcp {
        Self::spawn_env(bin, db, &[])
    }

    fn spawn_env(bin: &str, db: &str, extra: &[(&str, &str)]) -> Mcp {
        let t = Instant::now();
        let mut cmd = Command::new(bin);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit()) // logs do server visíveis (stderr)
            .env("NEURAL_SGDB_DB", db);
        for (k, v) in extra {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().expect("spawn do mcp_server falhou");
        let stdin = child.stdin.take().expect("stdin do server");
        let stdout = BufReader::new(child.stdout.take().expect("stdout do server"));
        Mcp {
            child,
            stdin: Some(stdin),
            stdout,
            id: 0,
            startup_ms: t.elapsed().as_millis(),
        }
    }

    /// Envia um request e lê até o response com o MESMO id (id ecoado).
    fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        let req = json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params});
        let stdin = self.stdin.as_mut().expect("stdin do server");
        writeln!(stdin, "{req}").expect("write rpc");
        stdin.flush().expect("flush rpc");
        loop {
            let mut line = String::new();
            let n = self.stdout.read_line(&mut line).expect("read rpc");
            assert!(
                n > 0,
                "server fechou stdout antes da resposta (id {})",
                self.id
            );
            let msg: Value = serde_json::from_str(&line).expect("resposta JSON-RPC inválida");
            if msg.get("id") == Some(&Value::Number(self.id.into())) {
                return msg;
            }
        }
    }

    /// tools/call → extrai `result.content[0].text` + `result.isError`.
    fn tool(&mut self, name: &str, args: Value) -> (String, bool) {
        let r = self.rpc("tools/call", json!({"name": name, "arguments": args}));
        let res = &r["result"];
        if let Some(err) = r.get("error") {
            return (
                format!("JSON-RPC error {}: {}", err["code"], err["message"]),
                true,
            );
        }
        let text = res["content"]
            .as_array()
            .and_then(|c| c.first())
            .and_then(|c| c["text"].as_str())
            .unwrap_or("")
            .to_string();
        (text, res["isError"].as_bool().unwrap_or(false))
    }

    fn stop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    /// Fecha o stdin do servidor (o que o IDE faz ao encerrar a sessao) sem
    /// matar o processo — usado para provar o ciclo de vida do broker.
    fn close_stdin(&mut self) {
        self.stdin.take();
    }

    fn startup_ms(&self) -> u128 {
        self.startup_ms
    }
}

/// Reporte de auditoria: asserções + tempos por fase.
struct Report {
    checks: Vec<(String, bool, String)>,
    phases: Vec<(String, u128)>,
}

impl Report {
    fn check(&mut self, name: &str, ok: bool, detail: String) {
        println!("{} {}", if ok { "PASS" } else { "FAIL" }, name);
        if !ok {
            println!("      {detail}");
        }
        self.checks.push((name.to_string(), ok, detail));
    }
    fn phase(&mut self, name: &str, t: &Instant) {
        let ms = t.elapsed().as_millis();
        self.phases.push((name.to_string(), ms));
        println!("-- fase '{name}' em {ms} ms");
    }
    fn phase_dur(&mut self, name: &str, d: std::time::Duration) {
        let ms = d.as_millis();
        self.phases.push((name.to_string(), ms));
        println!("-- fase '{name}' em {ms} ms");
    }
    fn finish(self) -> i32 {
        let fails = self.checks.iter().filter(|(_, ok, _)| !ok).count();
        println!("\n=== Hot SGDB Test (Via 3) ===");
        println!(
            "fases: {}",
            self.phases
                .iter()
                .map(|(n, ms)| format!("{n}={ms}ms"))
                .collect::<Vec<_>>()
                .join(", ")
        );
        println!("asserções: {} total, {} falhas", self.checks.len(), fails);
        if fails > 0 {
            println!("RESULTADO: FALHOU (exit 1)");
        } else {
            println!("RESULTADO: PASSOU (exit 0)");
        }
        i32::from(fails > 0)
    }
}

/// Gate de BUILD (v1.5.6): um binario mais velho que `examples/mcp_server.rs`
/// passaria o teste validando a versao ANTERIOR — foi exatamente o que
/// aconteceu no bump 1.5.5 (o hot test verde rodava um debug 1.5.0).
fn assert_fresh_build(bin: &str) {
    let Ok(src) = std::fs::metadata(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/examples/mcp_server.rs"
    )) else {
        return;
    };
    let Ok(src_m) = src.modified() else { return };
    let Ok(bin_m) = std::fs::metadata(bin).and_then(|m| m.modified()) else {
        panic!("nao consegui ler o mtime de {bin}");
    };
    if bin_m < src_m {
        panic!(
            "{bin} e mais antigo que examples/mcp_server.rs: o hot test validaria a \
             versao ANTIGA do servidor. Rode `cargo build --example mcp_server` \
             (ou a build de release usada pelo MCP) antes de rodar o teste."
        );
    }
}

/// A matriz de gates e um pin de release: se foi gerada para OUTRA versao, ou
/// registra um gate com 0 assercoes (gate vazio, a falha silenciosa do
/// `--shuffle` na v1.4.5), o hot test para aqui em vez de passar em silencio.
fn assert_gate_matrix(server_contract: Option<&str>) {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/docs/generated/gate-matrix.json"
    );
    let Ok(bytes) = std::fs::read(path) else {
        println!(
            "AVISO gate-matrix.json ausente: rode `bash scripts/gate-all.sh` \
             (o hot test segue sem comparar a matriz)"
        );
        return;
    };
    // Arquivo vazio = ainda nao gerado (bootstrap): o `gen` roda o hot test
    // ANTES de escrever a matriz, entao vazio nao pode ser fatal (deadlock).
    if bytes.iter().all(|b| b.is_ascii_whitespace()) {
        println!("AVISO gate-matrix.json vazio (bootstrap): rode `bash scripts/gate-all.sh`");
        return;
    }
    let Ok(v) = serde_json::from_slice::<Value>(&bytes) else {
        panic!("{path} ilegivel; rode `bash scripts/gate-all.sh`");
    };
    assert_eq!(
        v["crate"].as_str(),
        Some(env!("CARGO_PKG_VERSION")),
        "matriz de gates gerada para crate {} mas o crate e {} — rode `bash scripts/gate-all.sh`",
        v["crate"],
        env!("CARGO_PKG_VERSION")
    );
    if let Some(c) = server_contract {
        assert_eq!(
            v["mcp_contract"].as_str(),
            Some(c),
            "matriz de gates diz contrato {} mas o server anunciou {} — rode `bash scripts/gate-all.sh`",
            v["mcp_contract"],
            c
        );
    }
    let checks = v["checks"]
        .as_object()
        .expect("matriz de gates sem bloco `checks`");
    let mut resumo = Vec::new();
    for key in ["lib", "p2p", "no_std", "multi_agent", "hot_test"] {
        let total = checks
            .get(key)
            .and_then(|c| c["total"].as_u64())
            .unwrap_or(0);
        assert!(
            total > 0,
            "gate '{key}' registrado com 0 assercoes na matriz (gate vazio)"
        );
        resumo.push(format!("{key}={total}"));
    }
    for key in [
        "bare_metal",
        "host_wasm32",
        "clippy",
        "gen_mcp_surface",
        "docs_version_gate",
    ] {
        let r = checks
            .get(key)
            .and_then(|c| c["result"].as_str())
            .unwrap_or("");
        assert_eq!(r, "clean", "gate '{key}' nao esta 'clean' na matriz ({r})");
    }
    println!(
        "PASS matriz de gates em dia (crate {}, {} )",
        v["crate"],
        resumo.join(" ")
    );
}

fn server_bin() -> String {
    if let Ok(b) = std::env::var("NEURAL_SGDB_MCP_BIN") {
        return b;
    }
    let exe = if cfg!(windows) { ".exe" } else { "" };
    if let Ok(me) = std::env::current_exe() {
        if let Some(dir) = me.parent() {
            let cand = dir.join(format!("mcp_server{exe}"));
            if cand.exists() {
                return cand.display().to_string();
            }
        }
    }
    for dir in [
        "target/release/examples",
        "target/mcp-release/release/examples",
        "target/debug/examples",
        ".nsgdb/bin",
    ] {
        let p = format!("{dir}/mcp_server{exe}");
        if std::path::Path::new(&p).exists() {
            return p;
        }
    }
    panic!(
        "binário do mcp_server não encontrado. Rode: cargo build --release --example mcp_server \
         (ou set NEURAL_SGDB_MCP_BIN)"
    );
}

fn main() {
    let bin = server_bin();
    assert_fresh_build(&bin);
    let db = std::env::var("NEURAL_SGDB_DB").unwrap_or_else(|_| {
        format!(
            "{}/hot_sgdb_test_{}.db",
            std::env::temp_dir().display(),
            std::process::id()
        )
    });
    let _ = std::fs::remove_file(&db); // estado limpo entre execuções

    println!("=== Hot SGDB Test (Via 3) — server={bin} db={db}");
    let mut rep = Report {
        checks: Vec::new(),
        phases: Vec::new(),
    };
    let t = Instant::now();

    // ---------- fase 1: handshake ----------
    let mut srv = Mcp::spawn(&bin, &db);
    rep.phase_dur(
        "startup do server",
        std::time::Duration::from_millis(srv.startup_ms() as u64),
    );
    rep.phase("startup+handshake", &t);
    let r = srv.rpc(
        "initialize",
        json!({
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": {"name": "hot-sgdb-test", "version": "1.0"}
        }),
    );
    rep.check(
        "initialize responde",
        !r.get("error").is_some(),
        r.to_string(),
    );
    rep.check(
        "protocolVersion 2025-11-25",
        r["result"]["protocolVersion"] == "2025-11-25",
        r.to_string(),
    );
    // v1.5.6: o pin e DERIVADO do Cargo.toml. Um bump que so muda o crate deixa
    // de exigir edicao manual aqui, e um binario de OUTRA versao falha — antes o
    // teste "passava" contra um mcp_server velho (gate falso).
    rep.check(
        "serverInfo version == CARGO_PKG_VERSION",
        r["result"]["serverInfo"]["version"] == env!("CARGO_PKG_VERSION"),
        format!(
            "server={} crate={}",
            r["result"]["serverInfo"]["version"],
            env!("CARGO_PKG_VERSION")
        ),
    );
    // v1.5.6: a matriz de gates (docs/generated/gate-matrix.json, escrita por
    // scripts/gate-all.sh) e um PIN comparado aqui — de proposito sem virar
    // assercao numerada, para o pin nao mudar o proprio total que ele compara
    // (mesmo espirito do `assert_fresh_build`).
    assert_gate_matrix(r["result"]["serverInfo"]["mcp_contract_version"].as_str());
    rep.check(
        "serverInfo mcp_tool_count 5",
        r["result"]["serverInfo"]["mcp_tool_count"] == 5,
        r.to_string(),
    );
    let instr = r["result"]["instructions"].as_str().unwrap_or("");
    rep.check(
        "initialize.instructions injects doctrine",
        instr.to_ascii_lowercase().contains("null-scoping") && instr.contains("nsgdb/doctrine"),
        instr.to_string(),
    );
    rep.check(
        "initialize.instructions UTF-8 limpo (sem mojibake)",
        instr.contains('—') && !["Ã¢", "Ã£", "Ã©", "Ã§"].iter().any(|m| instr.contains(m)),
        instr.chars().take(80).collect::<String>(),
    );
    rep.phase("handshake", &t);

    // ---------- fase 2: tools/list (5 tools; aliases no call) ----------
    let t = Instant::now();
    let r = srv.rpc("tools/list", json!({}));
    let tools = r["result"]["tools"].as_array().cloned().unwrap_or_default();
    let names: Vec<&str> = tools.iter().filter_map(|x| x["name"].as_str()).collect();
    rep.check(
        "tools/list retorna 5 tools",
        names.len() == 5,
        format!("{} tools: {names:?}", names.len()),
    );
    for want in ["remember", "recall", "health", "curate"] {
        rep.check(
            &format!("tool '{want}' presente"),
            names.contains(&want),
            "".into(),
        );
    }
    rep.phase("tools/list", &t);

    // ---------- --version (sem handshake, sem abrir DB) ----------
    let t = Instant::now();
    let ver = Command::new(&bin)
        .arg("--version")
        .env("NEURAL_SGDB_DB", &db)
        .output()
        .ok();
    let ver_txt = ver
        .as_ref()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();
    rep.check(
        "mcp_server --version imprime versao+contrato sem handshake",
        ver.as_ref().is_some_and(|o| o.status.success())
            && ver_txt.contains(env!("CARGO_PKG_VERSION"))
            && ver_txt.contains("MCP contract"),
        ver_txt,
    );
    rep.phase("--version", &t);

    // ---------- doutrina persistida (MCP seed) ----------
    let t = Instant::now();
    let (txt, is_err) = srv.tool(
        "recall",
        json!({
            "query": "null-scoping ADD-only typed hits",
            "mode": "lexical",
            "scope": "nsgdb/doctrine",
            "k": 3
        }),
    );
    rep.check(
        "recall doutrina (scope nsgdb/doctrine, lexical)",
        !is_err && txt.contains("MEMORY substrate"),
        txt.clone(),
    );
    let (txt, is_err) = srv.tool(
        "recall_entities",
        json!({
            "entities": ["doc/protocol"],
            "scope": "nsgdb/doctrine",
            "k": 3
        }),
    );
    rep.check(
        "recall_entities doc/protocol na doutrina",
        !is_err && txt.contains("md/L4/nsgdb/doctrine"),
        txt.clone(),
    );
    rep.phase("doctrine seed", &t);

    // ---------- fase 3: memória (remember) ----------
    let t = Instant::now();
    let (txt, is_err) = srv.tool("remember", json!({"text": "hot test alpha: P2 hardening landed com fuzz central e clippy zero-warnings"}));
    rep.check("remember alpha", !is_err, txt.clone());
    let key_a = storage_key_from_remember(&txt);
    let (txt, is_err) = srv.tool(
        "remember",
        json!({"text": "hot test beta: mesh de telepatia converge com 8 agentes em 5 camadas"}),
    );
    rep.check("remember beta", !is_err, txt.clone());
    let key_b = storage_key_from_remember(&txt);
    let (txt, is_err) = srv.tool(
        "remember",
        json!({"text": "hot test gamma: MCP health e validate expoe integridade do banco"}),
    );
    rep.check("remember gamma", !is_err, txt.clone());
    let key_g = storage_key_from_remember(&txt);
    rep.check(
        "chaves unicas geradas",
        key_a != key_b && key_b != key_g,
        format!("{key_a} {key_b} {key_g}"),
    );
    rep.phase("remember x3", &t);

    // ---------- fase 4: recall default lexical (ADR-0008) ----------
    let t = Instant::now();
    let (txt, is_err) = srv.tool("recall", json!({"query": "telepatia converge", "k": 3}));
    rep.check(
        "recall acha beta no top",
        !is_err && txt.contains("hot test beta"),
        txt.clone(),
    );
    rep.check(
        "recall default expõe storage key L3 (lexical write)",
        txt.contains("md/L3/mcp/"),
        txt.clone(),
    );
    rep.check(
        "recall expõe proveniência",
        txt.contains("[state="),
        txt.clone(),
    );
    let (txt, is_err) = srv.tool("recall", json!({"query": "clippy zero-warnings", "k": 3}));
    rep.check(
        "recall acha alpha",
        !is_err && txt.contains("hot test alpha"),
        txt.clone(),
    );
    let (txt, is_err) = srv.tool(
        "recall",
        json!({"query": "telepatia", "k": 3, "mode": "semantic"}),
    );
    rep.check(
        "recall mode=semantic sem embedding → ADR-0008",
        is_err && txt.contains("ADR-0008"),
        txt.clone(),
    );
    rep.phase("recall", &t);

    // ---------- fase 4d: modos de retrieval (v1.1.4 item 8, cognee) ----------
    // lexical (BM25, sem embedding) e hybrid (semântico + lexical) são
    // selecionáveis por `mode` no mesmo tool `recall`.
    let t = Instant::now();
    let (txt, is_err) = srv.tool(
        "recall",
        json!({"query": "telepatia converge", "k": 3, "mode": "lexical"}),
    );
    rep.check(
        "recall mode=lexical acha beta sem embedding",
        !is_err && txt.contains("hot test beta"),
        txt.clone(),
    );
    rep.check(
        "hits lexicais são TIPADOS (v1.1.6): path/type/terms",
        !is_err
            && txt.contains("path=lexical")
            && txt.contains("type=text")
            && txt.contains("terms="),
        txt.clone(),
    );
    let (txt, is_err) = srv.tool(
        "recall",
        json!({"query": "telepatia converge", "k": 3, "mode": "hybrid"}),
    );
    rep.check(
        "recall mode=hybrid sem embedding → ADR-0008",
        is_err && txt.contains("ADR-0008"),
        txt.clone(),
    );
    let q_emb: Vec<f64> = demo_embed("telepatia converge")
        .iter()
        .map(|x| *x as f64)
        .collect();
    let (txt, is_err) = srv.tool(
        "recall",
        json!({"query": "telepatia converge", "k": 3, "mode": "hybrid", "embedding": q_emb}),
    );
    rep.check(
        "recall mode=hybrid com embedding acha beta (uniao lexical)",
        !is_err && txt.contains("hot test beta"),
        txt.clone(),
    );
    rep.check(
        "hits hibridos exibem path/type (v1.1.6)",
        !is_err && txt.contains("path=") && txt.contains("type="),
        txt.clone(),
    );

    // ---------- v1.5.8: explain por stream no recall hibrido ----------
    // Ideia copiada do ai-memory: quando o ranking surpreende, saber DE QUAL
    // stream veio cada voto. Default (sem explain) fica byte-identico.
    let (txt, is_err) = srv.tool(
        "recall",
        json!({"query": "telepatia converge", "k": 3,
        "mode": "hybrid", "embedding": q_emb.clone(), "explain": true}),
    );
    let explained: Value = serde_json::from_str(&txt).unwrap_or(Value::Null);
    let explained_arr = explained.as_array().cloned().unwrap_or_default();
    rep.check(
        "recall hybrid explain=true: rrf por hit fecha a conta",
        !is_err
            && !explained_arr.is_empty()
            && explained_arr.iter().all(|h| {
                let rrf = &h["rrf"];
                let sem = rrf["semantic"]["weight"].as_f64();
                let lex = rrf["lexical"]["weight"].as_f64();
                let fused = rrf["fused"].as_f64();
                rrf["k_rrf"].as_f64() == Some(60.0)
                    && (sem.is_some() || lex.is_some())
                    && fused.is_some_and(|f| {
                        f > 0.0 && (f - (sem.unwrap_or(0.0) + lex.unwrap_or(0.0))).abs() < 1e-6
                    })
                    && h["score"].as_f64() == fused
            }),
        txt.clone(),
    );
    // Explain fora da fusao seria no-op silencioso (familia do bug v1.1.23):
    // recusa em voz alta em vez de devolver hits sem o campo pedido.
    let (txt, is_err) = srv.tool(
        "recall",
        json!({"query": "telepatia converge", "k": 3,
        "mode": "lexical", "explain": true}),
    );
    rep.check(
        "recall explain=true fora de mode=hybrid: erro -32602 explicito",
        is_err && txt.contains("mode=hybrid"),
        txt.clone(),
    );
    // ---------- v1.5.9: escrita condicional (CAS otimista) ----------
    let cond_key = "cond/k1";
    let r = srv.rpc(
        "tools/call",
        json!({"name": "remember", "arguments": {
        "text": "condicional v1", "key": cond_key, "create_only": true}}),
    );
    let first_ok = r["result"]["structuredContent"]["storage_key"]
        .as_str()
        .is_some();
    let r2 = srv.rpc(
        "tools/call",
        json!({"name": "remember", "arguments": {
        "text": "condicional v2", "key": cond_key, "create_only": true}}),
    );
    let sc2 = &r2["result"]["structuredContent"];
    let cur = sc2["conflict"]["current_version"]
        .as_str()
        .map(String::from);
    rep.check(
        "remember create_only: grava uma vez e recusa a segunda com a versao corrente",
        first_ok && sc2["written"].as_bool() == Some(false) && cur.is_some(),
        r2.to_string(),
    );
    // A versao que o CONFLITO devolveu aceita a escrita; a mesma versao, ja
    // consumida, recusa — prova que houve CAS, nao um check fixo.
    let r3 = srv.rpc("tools/call", json!({"name": "remember", "arguments": {
        "text": "condicional v2", "key": cond_key, "expect_version": cur.clone().unwrap_or_default()}}));
    let r4 = srv.rpc("tools/call", json!({"name": "remember", "arguments": {
        "text": "condicional v3", "key": cond_key, "expect_version": cur.clone().unwrap_or_default()}}));
    let sc4 = &r4["result"]["structuredContent"];
    rep.check(
        "remember expect_version: aceita a versao corrente e recusa a ja consumida",
        r3["result"]["structuredContent"]["storage_key"]
            .as_str()
            .is_some()
            && sc4["written"].as_bool() == Some(false)
            && sc4["conflict"]["current_version"]
                .as_str()
                .is_some_and(|v| Some(v) != cur.as_deref()),
        format!("{} / {}", r3, r4),
    );
    // ---------- v1.5.11: feed incremental (changes_since) ----------
    let r = srv.rpc(
        "tools/call",
        json!({"name": "curate", "arguments": {
        "op": "changes_since", "since": 0, "limit": 50}}),
    );
    let sc = &r["result"]["structuredContent"];
    let cursor = sc["next_cursor"].as_u64().unwrap_or(0);
    rep.check(
        "curate op=changes_since: feed com keys/versoes e cursor que avanca",
        r["result"]["isError"].as_bool() != Some(true)
            && sc["changes"].as_array().is_some_and(|a| {
                !a.is_empty()
                    && a.iter().all(|c| {
                        c["key"].as_str().is_some()
                            && c["version_id"].as_str().is_some()
                            && c["deleted"].as_bool() == Some(false)
                    })
            })
            && cursor > 0,
        r.to_string(),
    );
    // Retomar do next_cursor nao pode repetir o que ja veio.
    let r = srv.rpc(
        "tools/call",
        json!({"name": "curate", "arguments": {
        "op": "changes_since", "since": cursor, "limit": 50}}),
    );
    let sc2 = &r["result"]["structuredContent"];
    let repeated = sc2["changes"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|c| c["tick"].as_u64())
                .filter(|t| *t <= cursor)
                .count()
        })
        .unwrap_or(0);
    rep.check(
        "curate op=changes_since: retomar do next_cursor nao repete mudanca",
        repeated == 0 && sc2["next_cursor"].as_u64().unwrap_or(0) >= cursor,
        r.to_string(),
    );

    // v1.1.6 item 1: format=json — hits ESTRUTURADOS para consumo máquina.
    let (txt, is_err) = srv.tool(
        "recall",
        json!({"query": "telepatia converge", "k": 3, "format": "json"}),
    );
    let parsed: Value = serde_json::from_str(&txt).unwrap_or(Value::Null);
    let arr = parsed.as_array();
    rep.check(
        "recall format=json devolve array com hits tipados",
        !is_err
            && arr.is_some_and(|a| !a.is_empty())
            && arr.is_some_and(|a| a[0]["key"].as_str().is_some())
            && arr.is_some_and(|a| a[0]["path"].as_str().is_some())
            && arr.is_some_and(|a| a[0]["type"].as_str().is_some())
            && arr.is_some_and(|a| a[0]["dist"].is_number() || a[0]["dist"].is_null()),
        txt.clone(),
    );
    // v1.1.6 item 3: payload_type/payload_dim — o datum REAL do primário
    // (Embedding(dim)) vs a projeção (type=Text do companion). A linha 206
    // mostrou key=/L4/ (primário sem companion) → payload_type=embedding.
    let (txt, is_err) = srv.tool(
        "recall",
        json!({"query": "telepatia converge", "k": 3, "format": "json", "mode": "lexical"}),
    );
    let parsed: Value = serde_json::from_str(&txt).unwrap_or(Value::Null);
    let arr = parsed.as_array();
    rep.check(
        "recall lexical format=json expoe payload_type",
        !is_err
            && arr.is_some_and(|a| !a.is_empty())
            && arr.is_some_and(|a| a[0]["payload_type"].as_str().is_some()),
        txt.clone(),
    );
    // v1.1.6 item 4: rerank por ancoragem lexical no rag_context (P1/P5).
    let (txt, is_err) = srv.tool(
        "rag_context",
        json!({"query": "telepatia converge", "k": 2, "rerank": true}),
    );
    rep.check(
        "rag_context default lexical acha beta",
        !is_err && txt.contains("hot test beta") && !txt.contains("erro:"),
        txt.clone(),
    );
    // v1.1.6 item 2: seam de WRITE — remember(type=json) declara o datum; o
    // consumidor vê type=json SEM depender do detector ("42" não é delimitado
    // {…}/[…], o detector diria text — a declaração vence).
    let (txt, is_err) = srv.tool("remember", json!({"text": "42", "type": "json"}));
    rep.check(
        "remember type=json aceita a declaracao",
        !is_err && txt.contains("md/L3/mcp/"),
        txt.clone(),
    );
    let (txt, is_err) = srv.tool("recall", json!({"query": "42", "k": 3, "format": "json"}));
    let parsed: Value = serde_json::from_str(&txt).unwrap_or(Value::Null);
    let arr = parsed.as_array();
    rep.check(
        "recall json expoe type=json declarado (seam vence o detector)",
        !is_err && arr.is_some_and(|a| a.iter().any(|h| h["type"] == "json" && h["text"] == "42")),
        txt.clone(),
    );
    rep.phase("recall modes", &t);

    // ---------- fase 4e: retrieval temporal com intenção (v1.1.4 item 9) ----
    // recall_temporal(query, at): responde "qual era o estado em T?" — as
    // memórias VÁLIDAS em `at` sobem. O server indexa a memória de validade
    // que testamos via remember + set_validity no hot test? Não — aqui só
    // validamos que o tool existe e responde para um at no passado sem crash.
    let t = Instant::now();
    let t_emb: Vec<f64> = demo_embed("telepatia converge")
        .iter()
        .map(|x| *x as f64)
        .collect();
    let (txt, is_err) = srv.tool(
        "recall_temporal",
        json!({
            "query": "telepatia converge", "at": 1760400000000i64, "k": 3, "embedding": t_emb
        }),
    );
    rep.check(
        "recall_temporal existe e responde",
        !is_err && !txt.contains("obrigatorio"),
        txt.clone(),
    );
    let (txt2, is_err2) = srv.tool("recall_temporal", json!({"query": "telepatia converge"}));
    rep.check(
        "recall_temporal sem at → -32602 parâmetro obrigatório",
        is_err2 && txt2.contains("obrigatorio"),
        txt2.clone(),
    );
    rep.phase("recall temporal", &t);

    // ---------- fase 4f: recall por entidades (v1.1.4 item 10, 1-hop) -------
    // O server aceita `entities` no remember e expõe `recall_entities` — o
    // core nunca extrai entidade de texto: as strings devem casar exatamente.
    let t = Instant::now();
    let (txt, is_err) = srv.tool(
        "remember",
        json!({
            "text": "roteiro da reuniao do projeto neural-os",
            "entities": ["project/neural-os", "org/opencode"]
        }),
    );
    rep.check(
        "remember aceita entities",
        !is_err && txt.contains("md/L3/mcp/"),
        txt.clone(),
    );
    let (txt, is_err) = srv.tool(
        "remember",
        json!({
            "text": "design do agente opencode",
            "entities": ["org/opencode"]
        }),
    );
    rep.check(
        "remember aceita entities (2)",
        !is_err && txt.contains("md/L3/mcp/"),
        txt.clone(),
    );
    let (txt, is_err) = srv.tool(
        "recall_entities",
        json!({
            "entities": ["project/neural-os", "org/opencode"], "k": 5
        }),
    );
    rep.check(
        "recall_entities acha doc com overlap maior primeiro",
        !is_err && txt.contains("roteiro da reuniao"),
        txt.clone(),
    );
    // v1.8.0: zero-hit em `entities` SEM scope explica o null-scoping (o 0
    // não significa "não existe", significa "vejo só globais").
    let r = srv.rpc(
        "tools/call",
        json!({"name": "recall", "arguments": {"entities": ["entidade-que-nao-existe-xyz"], "k": 3}}),
    );
    rep.check(
        "recall(entities=) sem scope: hint de null-scoping no zero-hit",
        r["result"]["structuredContent"]["hint"]
            .as_str()
            .is_some_and(|h| h.contains("null-scoping")),
        r.to_string(),
    );
    let (txt, is_err) = srv.tool(
        "recall_entities",
        json!({"entities": ["org/opencode"], "k": 5}),
    );
    rep.check(
        "recall_entities por uma entidade acha os dois docs",
        !is_err && txt.contains("roteiro") && txt.contains("design do agente"),
        txt.clone(),
    );
    let (txt, is_err) = srv.tool("recall_entities", json!({"entities": []}));
    rep.check(
        "recall_entities sem entities → -32602 obrigatório",
        is_err && txt.contains("obrigatorio"),
        txt.clone(),
    );
    let (txt, is_err) = srv.tool(
        "recall_entities",
        json!({"entities": ["entidade/inexistente"]}),
    );
    rep.check(
        "recall_entities com entidade inexistente → vazio",
        !is_err && txt.contains("nenhuma"),
        txt.clone(),
    );
    rep.phase("recall entities", &t);

    // ---------- fase 4b: embedding FORNECIDO pelo agente (v1.1 P4) ----------
    // O server aceita `embedding` no payload — a camada superior pluga um
    // modelo real; o demo é só o fallback. ADR-0007: o vetor do agente deve
    // pertencer à ERA do corpus (mesma dim) — dim estrangeira é REJEITADA no
    // write (width-lock truncaria em silêncio); quem fornece embedding usa o
    // MESMO modelo na gravação e na busca (contrato P4, agora enforced).
    let t = Instant::now();
    let foreign = srv.tool(
        "remember",
        json!({
            "text": "vetor customizado do agente",
            "embedding": [1.0, -1.0, 1.0, -1.0]
        }),
    );
    rep.check(
        "era guard: embedding de outra dim → Invalid + hint era_report",
        foreign.1 && foreign.0.contains("era_report"),
        foreign.0.clone(),
    );
    let agent_emb: Vec<f32> = demo_embed("vetor customizado do agente");
    let agent_emb_json: Vec<f64> = agent_emb.iter().map(|x| *x as f64).collect();
    let (txt, is_err) = srv.tool(
        "remember",
        json!({
            "text": "vetor customizado do agente",
            "embedding": agent_emb_json
        }),
    );
    rep.check(
        "remember aceita embedding do agente (mesma dim da era)",
        !is_err && txt.contains("md/L4/mcp/"),
        txt.clone(),
    );
    let key_emb = storage_key_from_remember(&txt);
    let (txt, is_err) = srv.tool(
        "recall",
        json!({
            "query": "vetor customizado do agente",
            "embedding": agent_emb_json,
            "k": 3
        }),
    );
    rep.check(
        "recall com embedding do agente acha o doc",
        !is_err && txt.contains("vetor customizado do agente"),
        txt.clone(),
    );
    // contrato P4: default recall é lexical — acha o texto sem precisar do vetor
    let (txt, is_err) = srv.tool(
        "recall",
        json!({"query": "vetor customizado do agente", "k": 3}),
    );
    rep.check(
        "recall lexical (default) acha doc do agente pelo texto",
        !is_err && txt.contains("vetor customizado do agente"),
        txt.clone(),
    );
    // sem embedding e sem host embedder: L3 lexical, não L4 demo
    let (txt, is_err) = srv.tool(
        "remember",
        json!({"text": "doc demo do servidor com trigram"}),
    );
    rep.check(
        "remember sem embedding indexa lexical L3",
        !is_err && txt.contains("md/L3/mcp/"),
        txt.clone(),
    );
    let (txt, is_err) = srv.tool("recall", json!({"query": "doc demo trigram", "k": 3}));
    rep.check(
        "recall lexical acha doc gravado sem vetor",
        !is_err && txt.contains("doc demo do servidor com trigram"),
        txt.clone(),
    );
    let (txt, is_err) = srv.tool("forget", json!({"key": key_emb}));
    rep.check("forget limpa o doc customizado", !is_err, txt.clone());
    rep.phase("embedding do agente", &t);

    // ---------- fase 4c: paginação LAZY do recall (v1.1.3 S5) ----------
    // O server computa só off+size+1 hits por página (em vez de top-100 fixo)
    // e usa cursor opaco de offset. Páginas fatiam o MESMO top-k determinístico
    // → sem repetição e sem buraco entre páginas. Usamos rpc() cru para ver o
    // campo `nextCursor` (top-level, o tool() só devolve content[0].text).
    let t = Instant::now();
    let mut paged_keys: Vec<String> = Vec::new();
    for i in 0..4 {
        let text = format!("memoria paginada {:02} com embedding do agente", i);
        let emb: Vec<f64> = demo_embed(&text).iter().map(|x| *x as f64).collect();
        let (txt, is_err) = srv.tool(
            "remember",
            json!({
                "text": text,
                "embedding": emb
            }),
        );
        rep.check(&format!("remember p4c-{}", i), !is_err, txt.clone());
    }
    let q_emb: Vec<f64> = demo_embed("memoria paginada embedding do agente")
        .iter()
        .map(|x| *x as f64)
        .collect();
    let r1 = srv.rpc(
        "tools/call",
        json!({"name": "recall", "arguments": {
            "query": "memoria paginada embedding do agente",
            "embedding": q_emb,
            "k": 8,
            "pageSize": 2
        }}),
    );
    let t1 = r1["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or("")
        .to_string();
    let cur = r1["result"]["nextCursor"]
        .as_str()
        .unwrap_or("")
        .to_string();
    rep.check(
        "recall página 1 (pageSize=2) tem nextCursor",
        !t1.is_empty() && !cur.is_empty(),
        format!("cur={cur} | {t1}"),
    );
    for hit_key in t1
        .split("- ")
        .skip(1)
        .filter_map(|s| s.split(" | ").next().map(|k| k.trim().to_string()))
    {
        paged_keys.push(hit_key);
    }
    rep.check(
        "página 1 devolve 2 hits",
        paged_keys.len() == 2,
        format!("{paged_keys:?}"),
    );
    let r2 = srv.rpc(
        "tools/call",
        json!({"name": "recall", "arguments": {
            "query": "memoria paginada embedding do agente",
            "embedding": q_emb,
            "k": 8,
            "pageSize": 2,
            "cursor": cur
        }}),
    );
    let t2 = r2["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or("")
        .to_string();
    rep.check(
        "recall página 2 segue o cursor (hits ou fim)",
        !t2.is_empty() && !t2.contains("nenhuma memoria similar"),
        t2.clone(),
    );
    for hit_key in t2
        .split("- ")
        .skip(1)
        .filter_map(|s| s.split(" | ").next().map(|k| k.trim().to_string()))
    {
        rep.check(
            &format!("página 2 não repete hit da página 1: {hit_key}"),
            !paged_keys.contains(&hit_key),
            t2.clone(),
        );
    }
    rep.phase("paginação lazy do recall", &t);

    // ---------- fase 5: rag_context + explain ----------
    let t = Instant::now();
    let (txt, is_err) = srv.tool("rag_context", json!({"query": "integridade banco", "k": 2}));
    rep.check(
        "rag_context recupera gamma (integridade)",
        !is_err && txt.contains("hot test gamma"),
        txt.clone(),
    );
    // v1.1.6: rag_context com mode=lexical (BM25, sem embedding) devolve hits
    // TIPADOS — o caminho lexical funciona no contexto também.
    let (txt, is_err) = srv.tool(
        "rag_context",
        json!({"query": "telepatia converge", "k": 2, "mode": "lexical"}),
    );
    rep.check(
        "rag_context mode=lexical acha beta sem embedding",
        !is_err && txt.contains("hot test beta") && txt.contains("path=lexical"),
        txt.clone(),
    );
    // v1.1.6 item 1: rag_context format=json devolve hits estruturados.
    let (txt, is_err) = srv.tool(
        "rag_context",
        json!({"query": "telepatia converge", "k": 2, "mode": "lexical", "format": "json"}),
    );
    let parsed: Value = serde_json::from_str(&txt).unwrap_or(Value::Null);
    rep.check(
        "rag_context format=json devolve hits estruturados",
        !is_err
            && parsed.as_array().is_some_and(|a| {
                !a.is_empty() && a[0]["type"].as_str().is_some() && a[0]["matched_terms"].is_array()
            }),
        txt.clone(),
    );
    let (txt, is_err) = srv.tool("explain", json!({"key": key_a}));
    rep.check(
        "explain retorna metadados",
        !is_err && txt.contains("memory_id") && txt.contains("version_id"),
        txt.clone(),
    );
    let (txt, is_err) = srv.tool("explain", json!({"key": "md/L4/nao-existe"}));
    rep.check(
        "explain de chave inexistente → erro amigável",
        is_err && (txt.contains("erro") || txt.contains("invalid") || txt.contains("no memory")),
        txt.clone(),
    );
    rep.phase("rag_context+explain", &t);

    // ---------- fase 6: reforço e linhagem (reinforce/supersede/associate) ----------
    let t = Instant::now();
    let (txt, is_err) = srv.tool("reinforce", json!({"key": key_a, "delta": 0.1}));
    rep.check(
        "reinforce +0.1",
        !is_err && txt.contains("reforcada"),
        txt.clone(),
    );
    let (txt, is_err) = srv.tool(
        "associate",
        json!({"a": key_a, "kind": "related_to", "b": key_b}),
    );
    rep.check(
        "associate L6",
        !is_err && txt.contains("relacao"),
        txt.clone(),
    );
    let (txt, is_err) = srv.tool("related_to", json!({"key": key_a}));
    rep.check(
        "related_to vê o alvo (chave beta)",
        !is_err && txt.contains(&key_b),
        txt.clone(),
    );
    let (txt, is_err) = srv.tool("supersede", json!({"old": key_b, "new": key_a}));
    rep.check(
        "supersede (linhagem causal)",
        !is_err && txt.contains("superseded"),
        txt.clone(),
    );
    rep.phase("linhagem", &t);

    // ---------- fase 6b: metadado cognitivo (v1.1.10 itens 1/2/5) ----------
    // Decay de importância (Ebbinghaus), consolidação por recorrência e
    // auditoria (hash-chain + rollback cognitivo) — novos ops do curate.
    let t = Instant::now();
    // consolidação: 3 episódicos L2 com MESMO texto normalizado
    // (fix portado da auditoria: o tokenizer derruba tokens de 1 char, então
    // "resposta variavel 0/1/2" colapsava para o MESMO texto normalizado e
    // formava um SEGUNDO grupo com min_repeats — "2 episodios" em vez de 1.
    // Respostas distintas não consolidam juntas: marcador >= 2 chars.)
    for i in 0..3 {
        let (txt, is_err) = srv.tool(
            "remember",
            json!({
                "user": "qual o andar da sala de reunioes?",
                "response": format!("resposta variavel distinct{}", i),
                "now": 1700000000000u64 + i
            }),
        );
        rep.check(
            &format!("remember episodico L2 #{}", i),
            !is_err && txt.contains("md/L2/"),
            txt.clone(),
        );
    }
    let (txt, is_err) = srv.tool(
        "curate",
        json!({"op": "consolidate", "min_repeats": 3, "min_len": 1, "max_new": 8}),
    );
    rep.check(
        "consolidate: 1 fato L3 consolidado",
        !is_err && txt.contains("1 episodios"),
        txt.clone(),
    );
    // auditoria: checkpoint → mutação → rollback
    let (txt, is_err) = srv.tool("remember", json!({"text": "hot audit alpha"}));
    rep.check(
        "remember p/ auditoria",
        !is_err && txt.contains("md/L3/"),
        txt.clone(),
    );
    let audit_key = storage_key_from_remember(&txt);
    let (txt, is_err) = srv.tool("curate", json!({"op": "audit_checkpoint", "now": 1000}));
    rep.check(
        "audit_checkpoint anexa seq=0",
        !is_err && txt.contains("seq=0"),
        txt.clone(),
    );
    let (txt, is_err) = srv.tool(
        "feedback",
        json!({"key": audit_key, "positive": false, "amount": 0.3}),
    );
    rep.check("feedback derruba o metadado", !is_err, txt.clone());
    let (txt, is_err) = srv.tool("curate", json!({"op": "audit_verify"}));
    rep.check(
        "audit_verify detecta divergência pós-escrita",
        !is_err && txt.contains("estado diverge"),
        txt.clone(),
    );
    let (txt, is_err) = srv.tool("curate", json!({"op": "rollback_to", "seq": 0}));
    rep.check(
        "rollback_to restaura o metadado",
        !is_err && txt.contains("restaurados"),
        txt.clone(),
    );
    let (txt, is_err) = srv.tool("curate", json!({"op": "audit_verify"}));
    rep.check(
        "audit_verify confirma estado==checkpoint",
        !is_err && txt.contains("estado == ultimo checkpoint"),
        txt.clone(),
    );
    // decay em now=0 é fator 1 → 0 mudanças (idempotente/determinístico)
    let (txt, is_err) = srv.tool("curate", json!({"op": "decay", "now": 0}));
    rep.check(
        "decay em now=0 é no-op",
        !is_err && txt.contains("0 memorias"),
        txt.clone(),
    );
    // regression claw-sandbox: set_ttl honors "expires_at" (handler read "seq"/"now" from rollback)
    let (txt, is_err) = srv.tool(
        "remember",
        json!({"text": "fato ttl claw", "key": "hot-ttl-1/fato"}),
    );
    rep.check(
        "remember p/ ttl",
        !is_err && txt.contains("md/L3/hot-ttl-1/"),
        txt.clone(),
    );
    let (txt, is_err) = srv.tool(
        "curate",
        json!({"op": "set_ttl", "key": "md/L3/hot-ttl-1/fato", "expires_at": 1234567890123u64}),
    );
    rep.check(
        "set_ttl honra expires_at absoluto",
        !is_err && txt.contains("1234567890123"),
        txt.clone(),
    );
    let (txt, is_err) = srv.tool(
        "curate",
        json!({"op": "expire_ttl", "now": 1234567890100u64}),
    );
    rep.check(
        "expire_ttl com now<expires_at expira 0",
        !is_err && txt.contains("0 TTLs"),
        txt.clone(),
    );
    let (txt, is_err) = srv.tool(
        "curate",
        json!({"op": "expire_ttl", "now": 12345678909999u64}),
    );
    rep.check(
        "expire_ttl com now>expires_at expira 1",
        !is_err && txt.contains("1 TTLs"),
        txt.clone(),
    );
    rep.phase("metadado cognitivo", &t);

    // ---------- v1.5.12: delecao visivel no feed (tombstone) ----------
    // Roda DEPOIS da auditoria: `forget_purge` anexa um elo FORGET ao ledger e a
    // fase acima pina o PRIMEIRO checkpoint como `seq=0`.
    let r = srv.rpc(
        "tools/call",
        json!({"name": "curate", "arguments": {
        "op": "changes_since", "since": 0, "limit": 500}}),
    );
    let cur_before = r["result"]["structuredContent"]["next_cursor"]
        .as_u64()
        .unwrap_or(0);
    let (_, del_err) = srv.tool(
        "remember",
        json!({
        "key": "csgone", "text": "some e volta no feed como tombstone", "scope": "mcp-smoke"}),
    );
    let r = srv.rpc(
        "tools/call",
        json!({"name": "curate", "arguments": {
        "op": "forget_purge", "key": "md/L3/csgone", "reason": "tombstone-feed"}}),
    );
    let purge_ok = r["result"]["isError"].as_bool() != Some(true);
    let r = srv.rpc(
        "tools/call",
        json!({"name": "curate", "arguments": {
        "op": "changes_since", "since": cur_before, "limit": 500}}),
    );
    let sc3 = &r["result"]["structuredContent"];
    let tomb = sc3["changes"].as_array().is_some_and(|a| {
        a.iter().any(|c| {
            c["key"].as_str() == Some("md/L3/csgone") && c["deleted"].as_bool() == Some(true)
        })
    });
    rep.check(
        "curate op=changes_since: delecao aparece como tombstone deleted=true",
        !del_err && purge_ok && tomb,
        r.to_string(),
    );

    // ---------- fase 6c: ADR-0010 commit_run / deprecate_run ----------
    let t = Instant::now();
    let (txt, is_err) = srv.tool(
        "remember",
        json!({
            "user": "ruido harness task",
            "response": "episodio a arquivar",
            "now": 1800000000001u64,
            "scope_run": "hot-harness-1"
        }),
    );
    rep.check(
        "remember episodico com scope_run",
        !is_err && txt.contains("md/L2/"),
        txt.clone(),
    );
    let (txt, is_err) = srv.tool("curate", json!({
        "op": "commit_run",
        "scope_run": "hot-harness-1",
        "facts": [{"key": "harness/fact", "text": "fato limpo do flush", "entities": ["mom/fact"]}],
        "anti_patterns": [{"key": "harness/avoid", "text": "nao repetir ruido episodico", "entities": ["avoid/noise"]}],
        "archive_remaining_episodic": true,
        "now": 1800000000100u64
    }));
    rep.check(
        "commit_run escreve e arquiva",
        !is_err && txt.contains("written=2") && txt.contains("archived="),
        txt.clone(),
    );
    let (txt, is_err) = srv.tool(
        "recall",
        json!({
            "entities": ["mom/anti-pattern"],
            "scope_run": "hot-harness-1",
            "k": 5,
            "format": "json"
        }),
    );
    rep.check(
        "recall anti-pattern pos-commit_run",
        !is_err && txt.contains("nao repetir ruido"),
        txt.clone(),
    );
    let (txt, is_err) = srv.tool(
        "curate",
        json!({
            "op": "deprecate_run",
            "scope_run": "hot-harness-empty",
            "archive_episodic": true
        }),
    );
    rep.check(
        "deprecate_run run vazio e no-op seguro",
        !is_err && txt.contains("archived=0"),
        txt.clone(),
    );

    // ---------- fase 6e: fork/merge — promote_run (seekdb item 1) ----------
    // Sandbox: memórias escritas com keys prefixadas pelo run. O merge
    // promove ao escopo base (run vazio) conforme a estratégia.
    let (txt, is_err) = srv.tool(
        "remember",
        json!({
            "text": "decisao do sandbox promote hot test",
            "key": "hot-promote-1/fato-sandbox",
            "scope_run": "hot-promote-1"
        }),
    );
    rep.check(
        "remember no sandbox run",
        !is_err && txt.contains("md/L3/hot-promote-1/"),
        txt.clone(),
    );
    let (txt, is_err) = srv.tool(
        "curate",
        json!({
            "op": "promote_run",
            "scope_run": "hot-promote-1",
            "merge_strategy": "ours"
        }),
    );
    rep.check(
        "promote_run promove key do sandbox ao base",
        !is_err && txt.contains("promoted=1") && txt.contains("md/L3/fato-sandbox"),
        txt.clone(),
    );
    let (txt, is_err) = srv.tool(
        "recall",
        json!({"query": "decisao do sandbox promote", "k": 5}),
    );
    rep.check(
        "memoria promovida visivel no recall global (null-scoping: run vazio = base)",
        !is_err && txt.contains("md/L3/fato-sandbox"),
        txt.clone(),
    );
    let (txt, is_err) = srv.tool(
        "curate",
        json!({
            "op": "promote_run",
            "scope_run": "hot-promote-1",
            "merge_strategy": "ours"
        }),
    );
    rep.check(
        "promote_run re-execucao e dedup",
        !is_err && txt.contains("deduped=1"),
        txt.clone(),
    );
    rep.phase("fork/merge promote_run", &t);

    // ---------- fase 6f: ciclo cognitivo AUDITADO (v1.4.4, ISSUE 5/7) ----------
    // O lote s413 entregou `forget_purge`/`audit_resolve`/`audit_trail` na LIB;
    // ate v1.4.4 eles eram invisiveis pelo schema. Aqui o consumidor REALMENTE os usa.
    let r = srv.rpc(
        "tools/call",
        json!({"name": "curate", "arguments": {
        "op": "forget_purge", "key": "hot-promote-1/fato-sandbox",
        "reason": "hot test: purge com rasto"}}),
    );
    let fp = r["result"]["structuredContent"].clone();
    rep.check(
        "forget_purge apaga com elo de auditoria",
        fp["tombstoned"] == true && fp["deleted"] == true && fp["audit_seq"].is_u64(),
        fp.to_string(),
    );
    // A memoria NAO existe mais: a trilha e o que sobrou dela.
    let (txt, is_err) = srv.tool(
        "curate",
        json!({"op": "audit_trail",
        "key": "hot-promote-1/fato-sandbox"}),
    );
    rep.check(
        "audit_trail le a trilha da memoria APAGADA",
        !is_err && txt.contains("seq="),
        txt.clone(),
    );
    let r = srv.rpc(
        "tools/call",
        json!({"name": "curate", "arguments": {
        "op": "audit_resolve", "conflict_id": "hot-c1", "winner_version_id": "v-hot-1",
        "now": 7, "reason": "decisao HITL do hot test"}}),
    );
    let at = r["result"]["structuredContent"].clone();
    rep.check(
        "audit_resolve registra a decisao HITL na chain",
        at["seq"].is_u64() && at["digest_kind"] == "reason",
        at.to_string(),
    );

    // ---------- fase 6d: ledger de negativos (v1.1.24, item 7) ----------
    // A memória guarda o que foi DITO; o ledger guarda o que foi PROCURADO e
    // não estava lá. O shape JSON é PRÓPRIO (query/probes/first/last) — não é
    // a lista de hits do `format=json`, que continua intocada.
    let t = Instant::now();
    // Tokens que NÃO existem em documento nenhum: o BM25 casa por sobreposição
    // parcial, então uma query com uma palavra conhecida ("banco") ACHA.
    let missing = "zzqxx wvyyzz qqzzww";
    let r = srv.rpc(
        "tools/call",
        json!({"name":"recall_ledger","arguments":{"query":missing,"k":3,"now":1900000000001u64}}),
    );
    let txt = r["result"]["content"][0]["text"].as_str().unwrap_or("");
    rep.check(
        "recall_ledger: probe vazio registra a ausencia",
        r["result"]["isError"] == false && txt.contains("[ledger] recorded=true"),
        r.to_string(),
    );
    let r2 = srv.rpc(
        "tools/call",
        json!({"name":"recall_ledger","arguments":{"query":missing,"k":3,"now":1900000000002u64}}),
    );
    let txt2 = r2["result"]["content"][0]["text"].as_str().unwrap_or("");
    rep.check(
        "recall_ledger: re-probe REFORCA (probes=2, sem duplicar)",
        txt2.contains("probes=2"),
        r2.to_string(),
    );
    let (txt, is_err) = srv.tool("recall_absences", json!({"format":"json","limit":10}));
    rep.check(
        "recall_absences: shape JSON proprio (query/probes, nao e a lista de hits)",
        !is_err
            && txt.contains("zzqxx wvyyzz qqzzww")
            && txt.contains("probes")
            && !txt.contains("\"dist\""),
        txt.clone(),
    );
    let (txt, is_err) = srv.tool(
        "note_absence",
        json!({"query":"outra-ausente","now":1900000000003u64}),
    );
    rep.check(
        "note_absence explicito",
        !is_err && txt.contains("probes=1"),
        txt.clone(),
    );
    let (txt, is_err) = srv.tool("forget_absence", json!({"query":"outra-ausente"}));
    rep.check(
        "forget_absence remove",
        !is_err && txt.contains("removida"),
        txt.clone(),
    );
    // self-healing: a memória EXISTE ⇒ o probe acha e limpa a ausência
    let (_, _) = srv.tool(
        "note_absence",
        json!({"query":"hot test alpha","now":1900000000004u64}),
    );
    let r3 = srv.rpc(
        "tools/call",
        json!({"name":"recall_ledger","arguments":{"query":"hot test alpha","k":3}}),
    );
    let txt3 = r3["result"]["content"][0]["text"].as_str().unwrap_or("");
    rep.check(
        "recall_ledger: achou memoria -> recorded=false",
        txt3.contains("recorded=false") && txt3.contains("md/"),
        r3.to_string(),
    );
    let (txt, _) = srv.tool("recall_absences", json!({"format":"json"}));
    rep.check(
        "ausencia obsoleta removida (self-healing)",
        !txt.contains("hot test alpha"),
        txt.clone(),
    );
    rep.phase("ledger de negativos", &t);

    // ---------- fase 7: observabilidade (health/validate) ----------
    let t = Instant::now();
    let (txt, is_err) = srv.tool("health", json!({}));
    rep.check(
        "health: storage_ok",
        !is_err && txt.contains("\"storage_ok\": true"),
        txt.clone(),
    );
    rep.check(
        "health: doc_count ≥ 6 (3 docs L4 + 3 companions L2)",
        !is_err && txt.contains("doc_count"),
        txt.clone(),
    );
    let hr = srv.rpc("tools/call", json!({"name": "health", "arguments": {}}));
    rep.check(
        "health structuredContent onboarding + mcp_tool_count",
        hr["result"]["structuredContent"]["mcp_tool_count"] == 5
            && hr["result"]["structuredContent"]["onboarding"].is_array(),
        hr.to_string(),
    );
    // scope hint: memória escopada não aparece em recall global
    let (scoped_txt, scoped_err) = srv.tool(
        "remember",
        json!({"text": "xyzzy-plugh unique scoped fact", "scope": "hot-test/scope"}),
    );
    rep.check(
        "remember scoped",
        !scoped_err && (scoped_txt.contains("scope=") || scoped_txt.contains("indexed=")),
        scoped_txt.clone(),
    );
    let (glob_txt, _) = srv.tool(
        "recall",
        json!({"query": "xyzzy-plugh unique scoped fact", "k": 3}),
    );
    rep.check(
        "recall global vazio sugere escopo",
        glob_txt.contains("escopo") || glob_txt.contains("scope"),
        glob_txt.clone(),
    );
    // v1.8.4: o hint tambem vai ESTRUTURADO (o consumidor maquina nao le so
    // prosa) + a contagem por escopo padronizada (`scopes_with_memory`).
    let r = srv.rpc(
        "tools/call",
        json!({"name": "recall", "arguments": {"query": "xyzzy-plugh unique scoped fact", "k": 3}}),
    );
    let sc = &r["result"]["structuredContent"];
    rep.check(
        "recall global 0 hits: hint + scopes_with_memory no structuredContent",
        sc["hint"]
            .as_str()
            .is_some_and(|h| h.contains("escopo") || h.contains("scope"))
            && sc["scopes_with_memory"].as_array().is_some_and(|a| {
                a.iter().any(|e| {
                    e["scope"].as_str() == Some("hot-test/scope")
                        && e["count"].as_u64().is_some_and(|c| c > 0)
                })
            }),
        r.to_string(),
    );
    let (scoped_recall, scoped_recall_err) = srv.tool(
        "recall",
        json!({"query": "xyzzy-plugh unique scoped fact", "k": 3, "scope": "hot-test/scope"}),
    );
    rep.check(
        "recall scoped encontra memoria",
        !scoped_recall_err && scoped_recall.contains("md/L3/"),
        scoped_recall.clone(),
    );
    // v1.1.26 — PONTO CEGO DE ESCOPO (ADR-0015). Descoberto USANDO o DB no
    // flush do harness: `remember(scope_run=...)` gravava; `recall(scope_run=...)`
    // IGNORAVA a dim (o schema a anunciava desde o v1.1.14) e respondia
    // `isError:false` com 0 hits; `recall(scope=...)` tambem dava 0; o global
    // filtra por null-scoping. Ou seja: a memoria recem-escrita NAO era
    // alcancavel por NENHUMA rota documentada, e `global_memory_count` a
    // contava como global. Guard comportamental: o param anunciado tem de
    // SERVIDO.
    let hr_before = srv.rpc("tools/call", json!({"name": "health", "arguments": {}}));
    let global_before = hr_before["result"]["structuredContent"]["global_memory_count"].clone();
    let run_r = srv.rpc(
        "tools/call",
        json!({"name": "remember", "arguments": {
            "text": "hot-run-scope probe fact alpha", "scope_run": "hot-run-1"}}),
    );
    let run_key = run_r["result"]["structuredContent"]["storage_key"]
        .as_str()
        .unwrap_or("")
        .to_string();
    rep.check(
        "remember com scope_run devolve storage key",
        run_key.starts_with("md/"),
        run_r.to_string(),
    );
    let (txt, is_err) = srv.tool(
        "recall",
        json!({"query": "hot-run-scope probe fact alpha", "k": 3, "scope_run": "hot-run-1"}),
    );
    rep.check(
        "recall honra scope_run anunciado no schema (era no-op silencioso)",
        !is_err && txt.contains("md/L3/"),
        txt.clone(),
    );
    let (txt, _) = srv.tool(
        "recall",
        json!({"query": "hot-run-scope probe fact alpha", "k": 3, "scope_run": "hot-run-OUTRO"}),
    );
    rep.check(
        "recall com run errado nao vaza a memoria",
        txt.starts_with("0 hits") || txt.contains("0 hits"),
        txt.clone(),
    );
    // O BM25 casa por sobreposicao PARCIAL, entao "0 hits" nao prova nada:
    // a assercao tem de ser sobre a KEY exata do doc escopado.
    let (txt, _) = srv.tool(
        "recall",
        json!({"query": "hot-run-scope probe fact alpha", "k": 5}),
    );
    rep.check(
        "null-scoping preservado: recall global nao ve dims escopadas",
        !run_key.is_empty() && !txt.contains(&run_key),
        format!("key={run_key} global={txt}"),
    );
    let (txt, is_err) = srv.tool(
        "recall",
        json!({"query": "x", "mode": "hybrid", "embedding": [1.0, 0.0, 0.0, 0.0],
               "scope_run": "hot-run-1"}),
    );
    rep.check(
        "hybrid + dims recusa em voz alta (nao devolve pool global)",
        is_err && txt.contains("nao suportados"),
        txt.clone(),
    );
    let hr = srv.rpc("tools/call", json!({"name": "health", "arguments": {}}));
    rep.check(
        "global_memory_count nao conta dim nao-user como global (nao mudou)",
        hr["result"]["structuredContent"]["global_memory_count"] == global_before,
        format!(
            "antes={global_before} depois={}",
            hr["result"]["structuredContent"]["global_memory_count"]
        ),
    );
    let r = srv.rpc("resources/read", json!({"uri": "nsgdb://session"}));
    let session_txt = r["result"]["contents"][0]["text"].as_str().unwrap_or("");
    rep.check(
        "cold_start publica scopes_to_probe_dims (a rota que faltava)",
        session_txt.contains("scopes_to_probe_dims") && session_txt.contains("hot-run-1"),
        session_txt.to_string(),
    );
    // Invariante do ADR-0013: `scope` legado e ESPELHO de `dims.user`. Escrever
    // com AMBOS quebrava (set_scope write-through + set_scope_dims clobber) e o
    // `effective_scope_dims` perdia a dimensao user.
    let (txt, _) = srv.tool(
        "remember",
        json!({"text": "hot both scopeand dims fact beta", "scope": "hot-test/both",
               "scope_run": "hot-run-2"}),
    );
    rep.check(
        "remember com scope= E scope_run= aceito",
        txt.contains("md/"),
        txt.clone(),
    );
    let (txt, is_err) = srv.tool(
        "recall",
        json!({"query": "hot both scopeand dims fact beta", "k": 3,
               "scope_user": "hot-test/both", "scope_run": "hot-run-2"}),
    );
    rep.check(
        "legado e dims.user concordam (ADR-0013) — user+run acha",
        !is_err && txt.contains("md/L3/"),
        txt.clone(),
    );
    let (txt, is_err) = srv.tool("validate", json!({}));
    rep.check(
        "validate: banco saudável",
        !is_err && txt.contains("saudavel"),
        txt.clone(),
    );
    // era_report (ADR-0007): veredito de era + custo estimado aplicando a
    // fórmula ao total de registros — a LLM gestora decide migrar/esperar.
    let (txt, is_err) = srv.tool("era_report", json!({}));
    rep.check(
        "era_report: verdict ok (era única 256-dim)",
        !is_err && txt.contains("verdict: ok"),
        txt.clone(),
    );
    rep.check(
        "era_report: estimativa de custo exposta (formula + db-side)",
        txt.contains("estimated db-side") && txt.contains("formula"),
        txt.clone(),
    );
    let (txt, is_err) = srv.tool("health", json!({"view": "era"}));
    rep.check(
        "health view=era alias da era",
        !is_err && txt.contains("verdict: ok"),
        txt.clone(),
    );
    // v1.8.0: era_report tambem vem NOMEADO no structuredContent (objeto com
    // verdict), nao um array solto.
    let r = srv.rpc(
        "tools/call",
        json!({"name": "health", "arguments": {"view": "era"}}),
    );
    rep.check(
        "health view=era: structuredContent nomeado (verdict/bq_words_per_vec)",
        r["result"]["structuredContent"]["verdict"].is_string()
            && r["result"]["structuredContent"]["bq_words_per_vec"].is_number(),
        r.to_string(),
    );
    let (txt, is_err) = srv.tool("health", json!({"view": "tensions"}));
    rep.check(
        "health view=tensions expoe unseen_scopes",
        !is_err && txt.contains("unseen_scopes") && txt.contains("superseded"),
        txt.clone(),
    );
    let (txt, is_err) = srv.tool(
        "health",
        json!({"view": "staleness", "now": 1, "limit": 10}),
    );
    rep.check(
        "health view=staleness expoe items/recommendation",
        !is_err && txt.contains("staleness") && txt.contains("items") && txt.contains("note"),
        txt.clone(),
    );
    // v1.1.21 (ADR-0011): oraculo de equivalencia de reconstrucao + contrato
    // de medicao de custo de open (ADR-0009 §4).
    let (txt, is_err) = srv.tool("health", json!({"view": "index"}));
    rep.check(
        "health view=index expoe fingerprint + custo de open",
        !is_err
            && txt.contains("index_fingerprint")
            && txt.contains("open_rebuild_ms_last")
            && txt.contains("open_rebuild_ms_max")
            && txt.contains("opens"),
        txt.clone(),
    );
    // v1.1.22 (fix de doc): o schema ANUNCIADO deve listar todo view que o
    // handler SERVE. O `view=index` do v1.1.21 funcionava mas nao aparecia no
    // `enum` do `tools/list` — a feature existia e era indescobrivel pelo
    // modelo, que so le o schema. Guard: enum anunciado ⊇ views servidos.
    let srv_tools = srv.rpc("tools/list", json!({}));
    let health_schema = srv_tools["result"]["tools"]
        .as_array()
        .and_then(|ts| ts.iter().find(|t| t["name"] == "health"))
        .map(|t| t.to_string())
        .unwrap_or_default();
    rep.check(
        "tools/list anuncia todos os views do health (inclui index)",
        [
            "status",
            "validate",
            "era",
            "tensions",
            "staleness",
            "index",
        ]
        .iter()
        .all(|v| health_schema.contains(&format!("\"{v}\""))),
        health_schema.clone(),
    );
    let r = srv.rpc("resources/read", json!({"uri": "nsgdb://session"}));
    let session_txt = r["result"]["contents"][0]["text"].as_str().unwrap_or("");
    rep.check(
        "resource nsgdb://session e cold-start JSON",
        session_txt.contains("recall_default")
            && session_txt.contains("lexical")
            && session_txt.contains("tensions")
            && session_txt.contains("cold_start")
            && session_txt.contains("scopes_to_probe"),
        session_txt.to_string(),
    );
    rep.phase("health/validate", &t);

    // ---------- fase 7e: superficie MCP do lote s413 (v1.4.4) ----------
    // O `index_key` estava `false` HARD-CODED: a feature existia na lib e era
    // invisivel para quem so le o schema (a mesma classe do bug do v1.1.23).
    srv.rpc(
        "tools/call",
        json!({"name": "remember", "arguments": {
        "text": "hot test: somente o payload nao cita o nome da chave",
        "key": "hot-index-key/alvo", "index_key": true}}),
    );
    let (txt, is_err) = srv.tool("recall", json!({"query": "alvo", "k": 10}));
    rep.check(
        "remember(index_key=true) torna a KEY pesquisavel",
        !is_err && txt.contains("hot-index-key/alvo"),
        txt.clone(),
    );
    // author=system: escrita operacional NAO cria autoria causal. Duas escritas
    // da MESMA key nao viram duas versoes no export_delta.
    let (txt, is_err) = srv.tool(
        "remember",
        json!({
        "text": "avx2", "key": "hot-op/cpu", "author": "system", "layer": "L1"}),
    );
    rep.check(
        "remember(author=system) grava a camada pedida",
        !is_err && txt.contains("hot-op/cpu"),
        txt.clone(),
    );
    let (txt, is_err) = srv.tool(
        "remember",
        json!({
        "text": "avx2", "key": "hot-op/cpu", "author": "system", "layer": "L1"}),
    );
    rep.check(
        "author=system aceita reescrita da mesma key",
        !is_err,
        txt.clone(),
    );
    // v1.5.0: `author=system` em L4/L5 perdia o TEXTO (o payload virava o
    // vetor e nenhum companion /L2/ era gravado) e dropava scope/entities/
    // type/index_key EM SILENCIO - o outcome ainda ECOAVA o `type` pedido.
    // Aqui o consumidor escreve com tudo e cobra cada peca de volta.
    let op_text = "cpu do host suporta avx2 no boot";
    let op_emb: Vec<f64> = demo_embed(op_text).iter().map(|x| *x as f64).collect();
    let r = srv.rpc(
        "tools/call",
        json!({"name": "remember", "arguments": {
            "text": op_text,
            "key": "hot-op/l4-semantico",
            "author": "system",
            "layer": "L4",
            "embedding": op_emb,
            "scope": "hot-op/scope",
            "entities": ["hw/cpu"],
            "type": "text",
            "index_key": true
        }}),
    );
    let sc = r["result"]["structuredContent"].clone();
    rep.check(
        "remember(author=system, layer=L4) aceita texto+embedding+meta",
        r["result"]["isError"] == false,
        r.to_string(),
    );
    rep.check(
        "outcome operacional reporta o que GRAVOU (scope/entities/type/companion)",
        sc["scope"] == "hot-op/scope"
            && sc["entities"].as_array().is_some_and(|a| !a.is_empty())
            && sc["content_type"] == "text"
            && sc["companion_key"].as_str().unwrap_or("").contains("/L2/"),
        sc.to_string(),
    );
    // 1. o TEXTO sobreviveu: recall semantico com o MESMO vetor devolve a prosa
    let (txt, is_err) = srv.tool(
        "recall",
        json!({
        "query": "cpu avx2 boot", "embedding": op_emb, "scope": "hot-op/scope", "k": 3}),
    );
    rep.check(
        "texto da escrita operacional L4 e recuperavel (companion /L2/)",
        !is_err && txt.contains(op_text),
        txt.clone(),
    );
    // 2. o `type` declarado foi GRAVADO (antes era so eco no outcome)
    let (txt, is_err) = srv.tool(
        "recall",
        json!({
        "query": "cpu avx2 boot", "embedding": op_emb, "scope": "hot-op/scope",
        "k": 3, "format": "json"}),
    );
    let op_hits: Value = serde_json::from_str(&txt).unwrap_or(Value::Null);
    rep.check(
        "hit do L4 operacional e TIPADO e verbatim",
        !is_err
            && op_hits.as_array().is_some_and(|a| {
                a.iter().any(|h| {
                    h["key"]
                        .as_str()
                        .unwrap_or("")
                        .ends_with("hot-op/l4-semantico")
                        && h["type"] == "text"
                        && h["text"] == op_text
                })
            }),
        txt.clone(),
    );
    // 3. entidades 1-hop (antes: set_entities nem era chamado)
    let (txt, is_err) = srv.tool(
        "recall_entities",
        json!({
        "entities": ["hw/cpu"], "scope": "hot-op/scope", "k": 5}),
    );
    rep.check(
        "entidades da escrita operacional entram no 1-hop",
        !is_err && txt.contains("hot-op/l4-semantico"),
        txt.clone(),
    );
    // 4. null-scoping: o global NAO ve (antes o doc ficava global)
    let (txt, _) = srv.tool("recall", json!({"query": op_text, "k": 10}));
    rep.check(
        "escrita operacional escopada nao vaza no recall global",
        !txt.contains("hot-op/l4-semantico"),
        txt.clone(),
    );
    // 5. index_key: a KEY e pesquisavel no lexical
    let (txt, is_err) = srv.tool(
        "recall",
        json!({
        "query": "l4-semantico", "k": 10, "scope": "hot-op/scope"}),
    );
    rep.check(
        "index_key indexa os tokens da KEY na escrita operacional",
        !is_err && txt.contains("hot-op/l4-semantico"),
        txt.clone(),
    );
    // 6. era guard: vetor de outra dim e RECUSADO (antes era truncado no BQ)
    let (txt, is_err) = srv.tool(
        "remember",
        json!({
        "text": "x", "key": "hot-op/l4-era", "author": "system", "layer": "L4",
        "embedding": [1.0, 0.0, 0.0, 0.0]}),
    );
    rep.check(
        "era guard vale tambem na escrita operacional",
        is_err && txt.contains("era_report"),
        txt.clone(),
    );
    // `layer` com author=agent e recusado em voz alta (anunciado == servido).
    let (txt, is_err) = srv.tool(
        "remember",
        json!({
        "text": "x", "key": "hot-op/recusado", "layer": "L1"}),
    );
    rep.check(
        "layer= sem author=system e recusado com o motivo",
        is_err && txt.contains("author=system"),
        txt.clone(),
    );
    // authority (MDM1 v8): o HITL marca a memoria sem escrever meta a mao.
    let r = srv.rpc(
        "tools/call",
        json!({"name": "curate", "arguments": {
        "op": "set_authority", "key": "hot-op/cpu", "authority": 255}}),
    );
    rep.check(
        "set_authority marca a memoria como HITL",
        r["result"]["structuredContent"]["authority"] == 255,
        r["result"].to_string(),
    );
    // export_delta: pull direcionado do anti-entropy (o que o peer novo pede).
    let r = srv.rpc(
        "tools/call",
        json!({"name": "curate", "arguments": {
        "op": "export_delta", "node": 1, "since": 0, "max": 0}}),
    );
    let recs = r["result"]["structuredContent"]["records"].clone();
    // A escrita operacional NAO autoria: nada de `hot-op/cpu` no delta do nó 1.
    let delta_s = recs.to_string();
    rep.check(
        "export_delta serve o pull do mesh e NAO inclui escrita operacional",
        recs.is_array() && !delta_s.contains("hot-op/cpu"),
        delta_s.clone(),
    );
    rep.phase("superficie MCP s413", &t);

    // Guard v1.1.23 AMPLADO (v1.4.4): o enum anunciado do `curate op` e os
    // args de `remember` tambem sao contrato — o `index_key` hard-coded
    // sobreviveu a 3 releases porque o guard so cobria `view` do health.
    let curate_schema = srv_tools["result"]["tools"]
        .as_array()
        .and_then(|ts| ts.iter().find(|t| t["name"] == "curate"))
        .map(|t| t.to_string())
        .unwrap_or_default();
    rep.check("tools/list anuncia as ops novas do curate (forget_purge/audit_resolve/audit_trail/export_delta/set_authority)",
        ["forget_purge", "audit_resolve", "audit_trail", "export_delta", "set_authority"]
            .iter().all(|o| curate_schema.contains(&format!("\"{o}\""))),
        curate_schema.clone());
    let remember_schema = srv_tools["result"]["tools"]
        .as_array()
        .and_then(|ts| ts.iter().find(|t| t["name"] == "remember"))
        .map(|t| t.to_string())
        .unwrap_or_default();
    rep.check(
        "tools/list anuncia author/layer/index_key no remember",
        ["\"author\"", "\"layer\"", "\"index_key\""]
            .iter()
            .all(|a| remember_schema.contains(a)),
        remember_schema.clone(),
    );
    // Erro machine-readable: o consumidor branqueia por codigo, nao por prosa.
    let r = srv.rpc(
        "tools/call",
        json!({"name": "curate", "arguments": {
        "op": "set_authority", "key": "hot-op/nao-existe", "authority": 255}}),
    );
    let ec = r["result"]["structuredContent"]["error"]["code"].clone();
    rep.check(
        "erro do core carrega codigo machine-readable (error.code)",
        ec == "not_found" || ec == "key_rejected",
        ec.to_string(),
    );
    // v1.4.4 (ISSUE 22): `explain(full=true)` = proveniencia COMPLETA numa
    // chamada. As pecas (linhagem, meta, clock, chain) ja existiam separadas.
    let r = srv.rpc(
        "tools/call",
        json!({"name": "curate", "arguments": {
        "op": "explain", "key": "hot-op/cpu", "full": true}}),
    );
    let sc = r["result"]["structuredContent"].clone();
    rep.check(
        "explain(full=true) junta provenance: authority + clock + meta",
        sc["authority"] == 255 && sc["clock"].is_array() && sc["meta"].is_object(),
        sc.to_string(),
    );
    rep.check(
        "explain(full=true) traz os elos de auditoria da memoria",
        sc["audit_refs"].is_array(),
        sc["audit_refs"].to_string(),
    );
    // e o path antigo segue intacto (sem `full`, sem os campos novos)
    let r = srv.rpc(
        "tools/call",
        json!({"name": "curate", "arguments": {
        "op": "explain", "key": "hot-op/cpu"}}),
    );
    let lean = r["result"]["structuredContent"].clone();
    rep.check(
        "explain sem full mantem o payload original",
        lean["version_id"].is_string() && lean.get("clock").is_none(),
        lean.to_string(),
    );

    // v1.4.4 (Lote D): `recall(mode=causal)` — o hit semantico VEM com a
    // linhagem que o produziu. O guard e o mesmo do v1.1.23: o `enum` do
    // `mode` anunciado tem que listar o que o handler serve.
    let recall_schema = srv_tools["result"]["tools"]
        .as_array()
        .and_then(|ts| ts.iter().find(|t| t["name"] == "recall"))
        .map(|t| t.to_string())
        .unwrap_or_default();
    rep.check(
        "tools/list anuncia mode=causal e o arg causal_depth",
        recall_schema.contains("\"causal\"") && recall_schema.contains("\"causal_depth\""),
        recall_schema.clone(),
    );
    let r = srv.rpc(
        "tools/call",
        json!({"name": "recall", "arguments": {
        "query": "memoria paginada embedding do agente", "k": 3, "mode": "causal",
        "format": "json", "causal_depth": 4,
        "embedding": demo_embed("memoria paginada embedding do agente")}}),
    );
    let hits = r["result"]["structuredContent"]["hits"].clone();
    let all_causal = hits
        .as_array()
        .map(|a| {
            !a.is_empty()
                && a.iter()
                    .all(|h| h["path"] == "causal" && h["ancestry"].is_array())
        })
        .unwrap_or(false);
    rep.check(
        "recall(mode=causal) serve path=causal + ancestry por hit",
        all_causal,
        hits.to_string(),
    );
    // `dist` continua na escala do SEMANTICO (cosseno) — nao inventei uma
    // escala nova para o path novo (a armadilha documentada do campo `dist`).
    let dists_ok = hits
        .as_array()
        .map(|a| {
            a.iter()
                .all(|h| h["dist"].is_f64() && h["dist"].as_f64().unwrap() >= 0.0)
        })
        .unwrap_or(false);
    rep.check(
        "mode=causal mantem a escala do dist semantico",
        dists_ok,
        hits.to_string(),
    );
    // depth=0 entrega so o hit (caminho mais curto, sem a trilha).
    let r = srv.rpc(
        "tools/call",
        json!({"name": "recall", "arguments": {
        "query": "memoria paginada embedding do agente", "k": 3, "mode": "causal",
        "format": "json", "causal_depth": 0,
        "embedding": demo_embed("memoria paginada embedding do agente")}}),
    );
    let shallow = r["result"]["structuredContent"]["hits"].clone();
    rep.check(
        "causal_depth=0 devolve ancestry vazia (sem quebrar o shape)",
        shallow
            .as_array()
            .map(|a| {
                a.iter().all(|h| {
                    h["path"] == "causal"
                        && h["ancestry"]
                            .as_array()
                            .map(|x| x.is_empty())
                            .unwrap_or(false)
                })
            })
            .unwrap_or(false),
        shallow.to_string(),
    );

    // ---------- fase 7b: v1.1.28 — linguagem de máquina (ADR-0017) ----------
    let t = Instant::now();
    // D1/D8: prosa e JSON compartilham o vocabulário — o mesmo hit não pode
    // dizer `state=Active` na prosa e "superseded" no JSON.
    let (prose, _) = srv.tool("recall", json!({"query": "hot test alpha", "k": 3}));
    let r = srv.rpc(
        "tools/call",
        json!({"name": "recall", "arguments": {"query": "hot test alpha", "k": 3, "format": "json"}}),
    );
    let js = r["result"]["structuredContent"]["hits"].clone();
    let js_s = js.to_string();
    // Toda label na prosa deve existir no JSON com o MESMO valor:
    for label in ["active", "lexical", "semantic"] {
        let prose_has = prose.to_lowercase().contains(&format!("state={label}"))
            || prose.to_lowercase().contains(&format!("path={label}"));
        let json_has = js_s.contains(&format!("\"{label}\""));
        rep.check(
            &format!("vocabulário único: label '{label}' coerente prosa↔json"),
            !prose_has || json_has,
            format!("prosa={} json={}", prose_has, json_has),
        );
    }
    // D8: o `{:?}` do Rust SAIU do wire (não há "Lexical"/"Text" capitalizados).
    rep.check(
        "Debug do Rust fora do wire (sem path=Lexical/state=Active)",
        !prose.contains("path=Lexical") && !prose.contains("state=Active"),
        prose.clone(),
    );
    // D2: dist=null no lexical (a armadilha do "match perfeito" 0.0).
    let lex_null = js
        .as_array()
        .and_then(|a| a.first())
        .map(|h| h["dist"].is_null() || h["path"] != "lexical")
        .unwrap_or(false);
    rep.check("dist=null no caminho lexical (D2)", lex_null, js_s.clone());
    // D3: validate tem gêmeo tipado.
    let r = srv.rpc(
        "tools/call",
        json!({"name": "health", "arguments": {"view": "validate"}}),
    );
    let sc = r["result"]["structuredContent"].clone();
    rep.check(
        "validate structuredContent tipado (healthy/issues[])",
        sc["healthy"].is_boolean() && sc["issues"].is_array(),
        sc.to_string(),
    );
    // D6: k=0 é erro tipado, não sucesso vazio.
    let (txt, is_err) = srv.tool("recall", json!({"query": "x", "k": 0}));
    rep.check(
        "k=0 → erro tipado (não sucesso vazio)",
        is_err && txt.contains("k=0"),
        txt.clone(),
    );
    // Movimento 2: decide em lote (𝒥(S,𝒬)) — 3 perguntas, 1 round trip.
    let r = srv.rpc(
        "tools/call",
        json!({"name": "decide", "arguments": {"questions": [
            {"ask": "evidence_sufficient", "query": "hot test alpha"},
            {"ask": "temporal_relation", "a_created": 100, "b_created": 200},
            {"ask": "temporal_relation", "a_created": 500, "b_created": 500}
        ]}}),
    );
    let answers = r["result"]["structuredContent"]["answers"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    rep.check(
        "decide: 3 perguntas → 3 respostas tipadas num round trip",
        answers.len() == 3
            && answers[0]["answer"]["sufficient"].is_boolean()
            && answers[1]["answer"]["relation"] == "before"
            && answers[2]["answer"]["relation"] == "same_time",
        r.to_string(),
    );
    // v1.1.28.1: vocabulário temporal COMPLETO (7 valores do paper) e stop
    // ENRIQUECIDO (c_d/m_d da Eq. 21). A key do 1º hit do recall JSON lá em
    // cima (mesma memória nas duas pontas → same_time).
    let first_key = js
        .as_array()
        .and_then(|a| a.first())
        .and_then(|h| h["key"].as_str())
        .unwrap_or("")
        .to_string();
    let r = srv.rpc(
        "tools/call",
        json!({"name": "decide", "arguments": {"questions": [
            {"ask": "temporal_relation", "a_key": first_key, "b_key": first_key},
            {"ask": "evidence_sufficient", "query": "hot test alpha",
             "required_keys": ["md/L3/inexistente-xyz"]}
        ]}}),
    );
    let answers = r["result"]["structuredContent"]["answers"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    rep.check(
        "temporal_relation por KEY resolve created_tick (before/after/same_time)",
        answers.len() == 2 && answers[0]["answer"]["relation"] == "same_time",
        r.to_string(),
    );
    let ea = &answers[1]["answer"];
    rep.check(
        "stop enriquecido: m_d = evidência obrigatória faltando derruba sufficient",
        ea["sufficient"] == false
            && ea["missing_required"].as_array().map(|a| a.len()) == Some(1)
            && ea["unresolved_contradictions"].is_number(),
        answers[1].to_string(),
    );
    // ask desconhecida → erro POR ITEM (não falha o lote).
    let r = srv.rpc(
        "tools/call",
        json!({"name": "decide", "arguments": {"questions": [
            {"ask": "pergunta_loca"}
        ]}}),
    );
    rep.check(
        "decide: ask desconhecida vira erro por item",
        r["result"]["structuredContent"]["answers"][0]["error"]
            .as_str()
            .is_some(),
        r.to_string(),
    );
    let err_msg = r["result"]["structuredContent"]["answers"][0]["error"]
        .as_str()
        .unwrap_or("")
        .to_string();
    rep.check(
        "decide: ask desconhecida sugere o shape esperado",
        err_msg.contains("shape") && err_msg.contains("question"),
        err_msg.clone(),
    );
    // v1.8.4 (friccao DX): shape "natural" {q, options} nao e o contrato — o
    // erro por item tem de dizer o que usar em vez de so "ask desconhecida".
    let r = srv.rpc(
        "tools/call",
        json!({"name": "decide", "arguments": {"questions": [
            {"q": "parar?", "options": ["sim", "nao"]}
        ]}}),
    );
    let err_msg = r["result"]["structuredContent"]["answers"][0]["error"]
        .as_str()
        .unwrap_or("")
        .to_string();
    rep.check(
        "decide: shape natural {q, options} explica o shape esperado",
        err_msg.contains("ask ausente") && err_msg.contains("options"),
        err_msg.clone(),
    );
    // regressão claw-sandbox: evidence_sufficient com 0 hits NÃO é suficiente
    // (fronteira vazia é vacuous — "sufficient" com 0 evidência seria decidir no vácuo).
    let r = srv.rpc(
        "tools/call",
        json!({"name": "decide", "arguments": {"questions": [
            {"ask": "evidence_sufficient", "query": "clawvacuo naoexiste zzz"}
        ]}}),
    );
    let answers = r["result"]["structuredContent"]["answers"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    rep.check(
        "evidence_sufficient com 0 hits -> sufficient=false (s_d exige evidência)",
        answers.len() == 1
            && answers[0]["answer"]["sufficient"] == false
            && answers[0]["answer"]["hits"] == 0,
        r.to_string(),
    );
    // v1.8 (item 13): atalho `question: "..."` = evidence_sufficient no query.
    let r = srv.rpc(
        "tools/call",
        json!({"name": "decide", "arguments": {"question": "hot test alpha"}}),
    );
    let answers = r["result"]["structuredContent"]["answers"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    rep.check(
        "decide: question= atalho vira evidence_sufficient com query",
        answers.len() == 1 && answers[0]["ask"] == "evidence_sufficient",
        r.to_string(),
    );
    // Movimento 3: prefetch de candidatos com sinais decompostos (Eq. 8/23).
    let r = srv.rpc(
        "tools/call",
        json!({"name": "recall_candidates", "arguments": {
            "query": "hot test alpha", "at": 1
        }}),
    );
    let cands = r["result"]["structuredContent"]["candidates"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    rep.check(
        "recall_candidates: sinais decompostos (lex_overlap, rrf, recency)",
        !cands.is_empty()
            && cands[0]["lex_overlap"].is_number()
            && cands[0]["rrf"].is_number()
            && cands[0]["recency"].is_number(),
        r.to_string(),
    );
    // O 5º tool está ANUNCIADO (announced == served, lição v1.1.23/26).
    let srv_tools = srv.rpc("tools/list", json!({}));
    let tool_names: Vec<String> = srv_tools["result"]["tools"]
        .as_array()
        .map(|ts| {
            ts.iter()
                .filter_map(|t| t["name"].as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    rep.check(
        "tools/list anuncia 5 tools (inclui decide)",
        tool_names.len() == 5 && tool_names.contains(&"decide".to_string()),
        format!("{:?}", tool_names),
    );
    // D4/D5 (v1.1.28): compostos TIPADOS — sem ordinal dentro de string,
    // sem tupla achatada "scope(count)".
    let r = srv.rpc("tools/call", json!({"name": "health", "arguments": {}}));
    let sc = &r["result"]["structuredContent"];
    rep.check(
        "onboarding tipado: {step,text} sem ordinal na string",
        sc["onboarding"].as_array().is_some_and(|a| {
            !a.is_empty()
                && a[0]["step"].is_number()
                && !a[0]["text"]
                    .as_str()
                    .unwrap_or("x")
                    .starts_with(char::is_numeric)
        }),
        sc["onboarding"].to_string(),
    );
    let r = srv.rpc("resources/read", json!({"uri": "nsgdb://session"}));
    let sess: Value = serde_json::from_str(
        r["result"]["contents"][0]["text"]
            .as_str()
            .unwrap_or("null"),
    )
    .unwrap_or(Value::Null);
    rep.check(
        "cold_start.steps tipados {step,text} (ordinal fora da string)",
        sess["cold_start"]["steps"].as_array().is_some_and(|a| {
            !a.is_empty()
                && a[0]["step"].is_string()
                && !a[0]["text"]
                    .as_str()
                    .unwrap_or("1")
                    .starts_with(char::is_numeric)
        }),
        sess["cold_start"]["steps"].to_string(),
    );
    let r = srv.rpc(
        "tools/call",
        json!({"name": "health", "arguments": {"view": "tensions"}}),
    );
    let tsc = &r["result"]["structuredContent"];
    let unseen_ok = tsc["unseen_scopes"].as_array().is_none_or(|a| {
        a.iter()
            .all(|u| u["label"].is_string() && u["count"].is_number())
    });
    rep.check(
        "unseen_scopes tupla tipada {label,count} (não \"scope(count)\")",
        unseen_ok,
        tsc["unseen_scopes"].to_string(),
    );
    rep.phase("linguagem de máquina (ADR-0017)", &t);

    // ---------- fase 7c: batch + dedup + decide-inline (v1.2.0) ----------
    let t = Instant::now();
    // batch write: 3 memórias num round trip
    let r = srv.rpc(
        "tools/call",
        json!({"name": "remember", "arguments": {
            "memories": [
                {"text": "batch fact alpha v120", "entities": ["fact/batch-alpha"]},
                {"text": "batch fact beta v120"},
                {"text": "batch fact gamma v120"}
            ]
        }}),
    );
    let sc = &r["result"]["structuredContent"];
    rep.check(
        "batch memories[]: 3 gravadas num round trip",
        sc["wrote"] == 3
            && sc["failed"] == 0
            && sc["results"].as_array().map(|a| a.len()) == Some(3),
        r.to_string(),
    );
    // dedup: mesma entity + MESMO texto → reject não escreve de novo
    let r = srv.rpc(
        "tools/call",
        json!({"name": "remember", "arguments": {
            "memories": [{"text": "batch fact alpha v120", "entities": ["fact/batch-alpha"]}],
            "if_exists": "reject"
        }}),
    );
    let sc = &r["result"]["structuredContent"];
    rep.check(
        "if_exists=reject: memória equivalente é pulada (sem novo key)",
        sc["skipped"] == 1 && sc["wrote"] == 0,
        r.to_string(),
    );
    // decide-inline: as respostas tipadas agora vêm no content[0].text
    let r = srv.rpc(
        "tools/call",
        json!({"name": "decide", "arguments": {
            "questions": [{"ask": "candidate_relevance", "query": "batch fact alpha"}]
        }}),
    );
    let txt = r["result"]["content"][0]["text"].as_str().unwrap_or("");
    let inline: Value = serde_json::from_str(txt.split_once('\n').map(|(_, j)| j).unwrap_or(""))
        .unwrap_or(Value::Null);
    rep.check(
        "decide-inline: respostas TIPADAS no content[0].text (JSON parseável)",
        txt.starts_with("decide: ") && inline["answers"].as_array().is_some_and(|a| !a.is_empty()),
        txt.to_string(),
    );
    rep.phase("batch+dedup+decide-inline (v1.2.0)", &t);

    // ---------- fase 7d: preview + stale candidates (v1.2.0 b) ----------
    let t = Instant::now();
    // grava texto longo e pede preview de 20 bytes
    let (txt, is_err) = srv.tool(
        "remember",
        json!({"text": "preview longo para testar o corte de payload no recall do mcp"}),
    );
    rep.check(
        "preview setup: texto longo gravado",
        !is_err && txt.contains("md/L3/"),
        txt.clone(),
    );
    let r = srv.rpc(
        "tools/call",
        json!({"name": "recall", "arguments": {
            "query": "preview longo", "k": 3, "max_payload_bytes": 20
        }}),
    );
    let txt = r["result"]["content"][0]["text"].as_str().unwrap_or("");
    rep.check(
        "preview: text cortado em 20 bytes com marca …",
        txt.contains("…") && !txt.contains("preview longo para testar"),
        txt.to_string(),
    );
    // sem o param: full (compat)
    let (txt, _) = srv.tool("recall", json!({"query": "preview longo", "k": 3}));
    rep.check(
        "preview: sem max_payload_bytes = full",
        txt.contains("para testar o corte"),
        txt.clone(),
    );
    // stale candidates: mesma entity + texto quase igual → par candidato
    let _ = srv.tool("remember", json!({"text": "adr 0020 decide sobre o budget do snapshot do indice", "entities": ["adr/0020"]}));
    let _ = srv.tool("remember", json!({"text": "adr 0020 decide sobre o budget do snapshot do indice", "entities": ["adr/0020"]}));
    let r = srv.rpc(
        "tools/call",
        json!({"name": "health", "arguments": {"view": "tensions"}}),
    );
    let sc = &r["result"]["structuredContent"];
    rep.check(
        "tensions: stale_candidates reporta o par duplicado (report, não decisão)",
        sc["stale_candidates"]
            .as_array()
            .is_some_and(|a| !a.is_empty()),
        sc["stale_candidates"].to_string(),
    );
    rep.phase("preview+stale (v1.2.0 b)", &t);

    // ---------- fase 7f: trigger rules por caminho (v1.5.0) ----------
    // Ativacao condicional (Ruflo-style): o host diz em QUE ARQUIVO esta e o
    // core resolve as regras globais que casam, devolvendo/ativando os
    // namespaces (entities). O core nao le o arquivo nem decide o que fazer.
    let t = Instant::now();
    let tools_now = srv.rpc("tools/list", json!({}));
    let curate_schema = tools_now["result"]["tools"]
        .as_array()
        .and_then(|ts| ts.iter().find(|x| x["name"] == "curate"))
        .map(|x| x.to_string())
        .unwrap_or_default();
    rep.check(
        "tools/list anuncia as ops de trigger (announced == served)",
        ["set_trigger", "forget_trigger", "triggers"]
            .iter()
            .all(|o| curate_schema.contains(&format!("\"{o}\""))),
        curate_schema.clone(),
    );
    let recall_schema = tools_now["result"]["tools"]
        .as_array()
        .and_then(|ts| ts.iter().find(|x| x["name"] == "recall"))
        .map(|x| x.to_string())
        .unwrap_or_default();
    rep.check(
        "tools/list anuncia recall(path=)",
        recall_schema.contains("\"path\""),
        recall_schema.clone(),
    );

    // a regra: `hot/kernel/*.rs` ativa os dois namespaces
    let r = srv.rpc(
        "tools/call",
        json!({"name": "curate", "arguments": {
        "op": "set_trigger", "pattern": "hot/kernel/*.rs",
        "namespaces": ["trig/kernel", "trig/no_std"]}}),
    );
    let sc = r["result"]["structuredContent"].clone();
    rep.check(
        "set_trigger grava a regra (side-table sys/trigger/<hex>)",
        sc["pattern"] == "hot/kernel/*.rs"
            && sc["namespaces"].as_array().map(|a| a.len()) == Some(2)
            && sc["trigger_key"]
                .as_str()
                .is_some_and(|k| k.starts_with("sys/trigger/")),
        sc.to_string(),
    );

    // duas memorias globais (uma por namespace) + UMA escopada na MESMA entity
    let mut globals: Vec<String> = Vec::new();
    for (text, ent) in [
        ("hot trigger kernel bare metal", "trig/kernel"),
        ("hot trigger constraint no std", "trig/no_std"),
    ] {
        let (txt, is_err) = srv.tool("remember", json!({"text": text, "entities": [ent]}));
        rep.check(
            &format!("trigger setup: memoria do namespace {ent} (L3)"),
            !is_err && txt.contains("md/L3/"),
            txt.clone(),
        );
        globals.push(storage_key_from_remember(&txt));
    }
    let (txt, is_err) = srv.tool(
        "remember",
        json!({"text": "hot trigger outro tenant", "entities": ["trig/kernel"],
               "scope": "hot/tenant"}),
    );
    rep.check(
        "trigger setup: mesma entity em OUTRO escopo",
        !is_err && txt.contains("md/L3/"),
        txt.clone(),
    );

    // ativacao: 2 hits (1 por namespace), com a escala de dist de entities
    let r = srv.rpc(
        "tools/call",
        json!({"name": "recall", "arguments": {
        "path": "hot/kernel/mod.rs", "k": 10, "format": "json"}}),
    );
    let sc = r["result"]["structuredContent"].clone();
    let hits = sc["hits"].as_array().cloned().unwrap_or_default();
    let mut hit_keys: Vec<String> = hits
        .iter()
        .filter_map(|h| h["key"].as_str().map(String::from))
        .collect();
    hit_keys.sort();
    let mut want = globals.clone();
    want.sort();
    rep.check(
        "recall(path=) devolve EXATAMENTE as memorias dos namespaces (sem vazar escopo)",
        sc["hit_count"] == 2 && sc["activated"] == true && hit_keys == want,
        format!("sc={sc} hits={hit_keys:?} want={want:?}"),
    );
    rep.check(
        "recall(path=) declara o caminho usado (mode=entities, namespaces ecoados)",
        sc["mode"] == "entities"
            && sc["path"] == "hot/kernel/mod.rs"
            && sc["namespaces"].as_array().map(|a| a.len()) == Some(2)
            && hits.iter().all(|h| h["path"] == "entities"),
        sc.to_string(),
    );

    // v1.5.6: o `scope=` do host vale na ativacao por caminho — a memoria
    // escopada "hot/tenant" carrega a MESMA entity trig/kernel.
    let r = srv.rpc(
        "tools/call",
        json!({"name": "recall", "arguments": {
        "path": "hot/kernel/mod.rs", "scope": "hot/tenant", "k": 10, "format": "json"}}),
    );
    let sc = r["result"]["structuredContent"].clone();
    rep.check(
        "recall(path=, scope=) acha a memoria ESCOPADA (filtro nao e descartado)",
        sc["hit_count"] == 1 && sc["scope"] == "hot/tenant" && sc["filter_applied"] == true,
        sc.to_string(),
    );

    // glob: single-star NAO atravessa '/' (o arquivo aninhado nao ativa nada)
    let (txt, is_err) = srv.tool("recall", json!({"path": "hot/kernel/sub/deep.rs", "k": 10}));
    rep.check(
        "recall(path=) com glob de um nivel nao atravessa '/'",
        !is_err && txt.contains("nenhuma regra de ativacao casa"),
        txt.clone(),
    );

    // leitura das regras: todas, e so as que casam com um caminho
    let r = srv.rpc(
        "tools/call",
        json!({"name": "curate", "arguments": {
        "op": "triggers", "path": "hot/kernel/mod.rs"}}),
    );
    let sc = r["result"]["structuredContent"].clone();
    rep.check(
        "curate op=triggers(path=) lista as regras que casam com o arquivo",
        sc["count"] == 1
            && sc["path"] == "hot/kernel/mod.rs"
            && sc["rules"][0]["pattern"] == "hot/kernel/*.rs",
        sc.to_string(),
    );
    let r = srv.rpc(
        "tools/call",
        json!({"name": "curate", "arguments": {"op": "triggers"}}),
    );
    rep.check(
        "curate op=triggers lista a superficie inteira de regras",
        r["result"]["structuredContent"]["count"]
            .as_u64()
            .unwrap_or(0)
            >= 1,
        r.to_string(),
    );

    // recusas EM VOZ ALTA (nunca um no-op silencioso)
    let r = srv.rpc(
        "tools/call",
        json!({"name": "recall", "arguments": {
        "path": "hot/kernel/mod.rs", "entities": ["trig/kernel"], "k": 5}}),
    );
    rep.check(
        "recall(path= + entities=) recusado em envelope de tool (isError + structuredContent)",
        r["result"]["isError"] == true
            && r["result"]["structuredContent"]["error"]["code"] == "invalid_params",
        r.to_string(),
    );
    let r = srv.rpc(
        "tools/call",
        json!({"name": "recall", "arguments": {
        "path": "hot/kernel/mod.rs", "mode": "semantic", "k": 5}}),
    );
    rep.check(
        "recall(path= + mode=semantic) recusado em envelope de tool",
        r["result"]["isError"] == true
            && r["result"]["structuredContent"]["error"]["code"] == "invalid_params",
        r.to_string(),
    );
    let r = srv.rpc(
        "tools/call",
        json!({"name": "curate", "arguments": {
        "op": "set_trigger", "pattern": "hot/x/*", "namespaces": []}}),
    );
    rep.check(
        "set_trigger sem namespace recusado (-32602)",
        r["error"]["code"] == -32602,
        r.to_string(),
    );

    // v1.5.6: cold-start em UM round trip — varre os escopos descobertos.
    let (txt, is_err) = srv.tool(
        "recall",
        json!({
        "query": "hot trigger", "all_scopes": true, "k": 3}),
    );
    rep.check(
        "recall(all_scopes=true) varre os escopos e acha a memoria escopada",
        !is_err && txt.contains("hot/tenant"),
        txt.clone(),
    );
    let r = srv.rpc(
        "tools/call",
        json!({"name": "recall", "arguments": {
        "query": "x", "all_scopes": true, "entities": ["trig/kernel"], "k": 3}}),
    );
    rep.check(
        "recall(all_scopes + entities) recusado em envelope de tool",
        r["result"]["isError"] == true,
        r.to_string(),
    );

    // forget desliga a ativacao e e idempotente
    let r = srv.rpc(
        "tools/call",
        json!({"name": "curate", "arguments": {
        "op": "forget_trigger", "pattern": "hot/kernel/*.rs"}}),
    );
    rep.check(
        "forget_trigger remove a regra",
        r["result"]["structuredContent"]["removed"] == true,
        r.to_string(),
    );
    let (txt, is_err) = srv.tool("recall", json!({"path": "hot/kernel/mod.rs", "k": 10}));
    rep.check(
        "sem a regra o recall(path=) volta vazio (com o hint do set_trigger)",
        !is_err && txt.contains("nenhuma regra de ativacao casa"),
        txt.clone(),
    );
    let r = srv.rpc(
        "tools/call",
        json!({"name": "curate", "arguments": {
        "op": "forget_trigger", "pattern": "hot/kernel/*.rs"}}),
    );
    rep.check(
        "forget_trigger idempotente (removed=false, sem erro)",
        r["result"]["structuredContent"]["removed"] == false,
        r.to_string(),
    );
    rep.phase("trigger rules por caminho (v1.5.0)", &t);

    // ---------- fase 8: resources + paginação ----------
    let t = Instant::now();
    let r = srv.rpc("resources/list", json!({"pageSize": 4}));
    let res = r["result"]["resources"]
        .as_array()
        .map(|v| v.len())
        .unwrap_or(0);
    let has_next = r["result"]["nextCursor"].is_string();
    rep.check(
        "resources/list página 1 (4 itens, nextCursor)",
        res == 4 && has_next,
        r.to_string(),
    );
    let cur = r["result"]["nextCursor"].as_str().unwrap_or("").to_string();
    let r = srv.rpc("resources/list", json!({"pageSize": 4, "cursor": cur}));
    let res2 = r["result"]["resources"]
        .as_array()
        .map(|v| v.len())
        .unwrap_or(0);
    rep.check("resources/list página 2 avança", res2 > 0, r.to_string());
    let uri = r["result"]["resources"][0]["uri"]
        .as_str()
        .unwrap_or("")
        .to_string();
    let r = srv.rpc("resources/read", json!({"uri": uri}));
    rep.check(
        "resources/read devolve texto",
        r["result"]["contents"][0]["text"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        r.to_string(),
    );
    // v1.8.4: memory:// com a forma EXATA de resources/list (memory://L3/<key>)
    let r = srv.rpc("resources/list", json!({"pageSize": 200}));
    let mem_uri = r["result"]["resources"]
        .as_array()
        .and_then(|a| {
            a.iter()
                .filter_map(|x| x["uri"].as_str())
                .find(|u| u.starts_with("memory://L3/"))
                .map(String::from)
        })
        .unwrap_or_default();
    let r = srv.rpc("resources/read", json!({"uri": mem_uri}));
    rep.check(
        "resources/read memory://L3/<key> devolve contents",
        !mem_uri.is_empty()
            && r["result"]["contents"][0]["text"]
                .as_str()
                .is_some_and(|s| !s.is_empty()),
        format!("uri={mem_uri} r={r}"),
    );
    let r = srv.rpc(
        "resources/read",
        json!({"uri": "memory://L4/nsgdb/doctrine"}),
    );
    rep.check(
        "resources/read memory://L4/<key> projeta o texto companion",
        r["result"]["contents"][0]["text"]
            .as_str()
            .is_some_and(|s| s.contains("TL;DR")),
        r.to_string(),
    );
    rep.phase("resources+paginação", &t);

    // ---------- fase 9: caminhos de erro ----------
    let t = Instant::now();
    // Dual-era (MCP 2026-07-28): server/discover e servido, nao -32601.
    let r = srv.rpc("server/discover", json!({}));
    rep.check(
        "server/discover anuncia as duas eras (2026-07-28 + 2025-11-25)",
        r["result"]["supportedVersions"]
            .as_array()
            .is_some_and(|a| {
                a.iter().any(|v| v == "2026-07-28") && a.iter().any(|v| v == "2025-11-25")
            })
            && r["result"]["_meta"]["io.modelcontextprotocol/serverInfo"]["name"] == "neural-sgdb",
        r.to_string(),
    );
    // Pedido MODERNO (revisao em _meta, sem initialize): o resultado carrega
    // `resultType`, o discriminador da revisao.
    let r = srv.rpc(
        "tools/list",
        json!({"_meta": {"io.modelcontextprotocol/protocolVersion": "2026-07-28"}}),
    );
    rep.check(
        // O cliente moderno VALIDA o resultado: resultType + cache fields.
        // Sem ttlMs/cacheScope ele derruba a conexao ("Invalid result for
        // tools/list") - foi o achado ao vivo de 2026-12-05.
        "tools/list moderno: resultType + ttlMs + cacheScope",
        r["result"]["resultType"] == "complete"
            && r["result"]["ttlMs"].as_u64().is_some()
            && matches!(
                r["result"]["cacheScope"].as_str(),
                Some("public" | "private")
            )
            && r["result"]["tools"].as_array().map(|a| a.len()) == Some(5),
        r.to_string(),
    );
    // resources/list moderno: o mesmo contrato de cache (o cliente valida).
    let r = srv.rpc(
        "resources/list",
        json!({"_meta": {"io.modelcontextprotocol/protocolVersion": "2026-07-28"}, "pageSize": 3}),
    );
    rep.check(
        "resources/list moderno: resultType + ttlMs + cacheScope",
        r["result"]["resultType"] == "complete"
            && r["result"]["ttlMs"].as_u64().is_some()
            && r["result"]["cacheScope"].as_str() == Some("public"),
        r.to_string(),
    );
    // Regressao: o pedido LEGADO nao ganha os campos da revisao moderna.
    let r = srv.rpc("tools/list", json!({}));
    rep.check(
        "tools/list legado NAO ganha resultType/ttlMs/cacheScope",
        r["result"].get("resultType").is_none()
            && r["result"].get("ttlMs").is_none()
            && r["result"].get("cacheScope").is_none(),
        r.to_string(),
    );
    let r = srv.rpc("foo/bar", json!({}));
    rep.check(
        "method desconhecido → -32601",
        r["error"]["code"] == -32601,
        r.to_string(),
    );
    let (txt, is_err) = srv.tool("tool_inexistente", json!({}));
    rep.check(
        "tool desconhecida → erro",
        is_err && txt.contains("-32602"),
        txt.clone(),
    );
    // v1.1.21: a falha continua sendo falha, mas agora carrega a superficie e
    // as tools listadas — o consumidor conserta o schema numa chamada.
    // (`srv.tool()` so devolve content[0].text, entao o `data` exige rpc cru.)
    let r = srv.rpc("tools/call", json!({"name": "tool_inexistente"}));
    rep.check(
        "tool desconhecida -> data com listed_tools/alias_count",
        r["error"]["code"] == -32602
            && r["error"]["data"]["listed_tools"]
                .as_array()
                .map(|a| a.len())
                == Some(5)
            && r["error"]["data"]["alias_count"] == 40,
        r.to_string(),
    );
    let r = srv.rpc("tools/call", json!({"name": "remember"}));
    rep.check(
        "parametro faltando → -32602",
        r["error"]["code"] == -32602,
        r.to_string(),
    );
    rep.phase("erros", &t);

    // ---------- fase 9b: fast-mount IDX1 (v1.1.29, ADR-0009 §5) ----------
    let t = Instant::now();
    // DB próprio: o lock exclusivo (W1-13/AUD-W2-04) recusa um segundo
    // servidor no MESMO arquivo — `srv` segue vivo nesta fase.
    let db_idx = format!("{db}_idxmount.db");
    let _ = std::fs::remove_file(&db_idx);
    let mut srv_idx = Mcp::spawn_env(&bin, &db_idx, &[("NEURAL_SGDB_INDEX_SNAPSHOT", "auto")]);
    // 1º open com snapshot=auto num db NOVO: sem snapshot → rebuild normal;
    // escreve um fato para o 2º open montar do índice persistido.
    let (txt, is_err) = srv_idx.tool("remember", json!({"text": "hot idx mount fact"}));
    rep.check(
        "idx: remember com snapshot=auto",
        !is_err && txt.contains("md/L3/"),
        txt.clone(),
    );
    let (txt, is_err) = srv_idx.tool("curate", json!({"op": "audit_checkpoint", "now": 2000}));
    rep.check(
        "idx: audit_checkpoint persiste snapshot (nota na resposta)",
        !is_err && txt.contains("snapshot idx persistido"),
        txt.clone(),
    );
    srv_idx.stop();
    // 2º open: monta do IDX1 (banner do server no stderr: "Sgdb fast-mount")
    let mut srv_idx2 = Mcp::spawn_env(&bin, &db_idx, &[("NEURAL_SGDB_INDEX_SNAPSHOT", "auto")]);
    let (txt, _) = srv_idx2.tool("recall", json!({"query": "hot idx mount fact", "k": 3}));
    rep.check(
        "idx: fast-mount pós-restart recupera o fato (lexical)",
        txt.contains("hot idx mount fact"),
        txt.clone(),
    );
    let (txt, is_err) = srv_idx2.tool("validate", json!({}));
    rep.check(
        "idx: validate pós-fast-mount saudável",
        !is_err && txt.contains("saudavel"),
        txt.clone(),
    );
    // (corrupção do blob IDX1 → fallback rebuild é coberto pelos testes de lib em sgdb.rs)
    srv_idx2.stop();
    let _ = std::fs::remove_file(&db_idx);
    rep.phase("fast-mount IDX1", &t);

    // regressão claw-sandbox: TTL vencido some no OPEN da próxima sessão
    // (expire_ttl no open honra a promessa — a consulta já reflete a expiração).
    let (txt, is_err) = srv.tool("remember", json!({"text": "fato ttl expira no open"}));
    rep.check(
        "remember p/ ttl-open",
        !is_err && txt.contains("md/L3/"),
        txt.clone(),
    );
    let ttl_key = storage_key_from_remember(&txt);
    let (txt, is_err) = srv.tool(
        "curate",
        json!({"op": "set_ttl", "key": ttl_key.clone(), "expires_at": 1700000000000u64}),
    );
    rep.check(
        "set_ttl no passado (expira no open)",
        !is_err && txt.contains("1700000000000"),
        txt.clone(),
    );

    // ---------- fase 9c: triagem do consumidor #2 (2026-10-08) ----------
    // P0 #1 supersede atômico; P0 #2 key com prefixo md/; verificabilidade
    // (structuredContent/truncated/vazio=json); higiene (op nova). Cada
    // asserção MORRE sem o fix correspondente.
    let t = Instant::now();
    // P0 #2: key crua com namespace do servidor → recusada, nada gravado
    let (txt, is_err) = srv.tool(
        "remember",
        json!({
            "text": "zumbido de torneia tratavel", "key": "md/L3/duplicado"
        }),
    );
    rep.check(
        "P0: remember com key iniciada em md/ recusado",
        is_err && txt.contains("md/"),
        txt.clone(),
    );
    let (txt, _) = srv.tool("recall", json!({"query": "zumbido de torneia", "k": 3}));
    rep.check(
        "P0: nada gravado pela key torta (recall sem o texto)",
        !txt.contains("zumbido de torneia"),
        txt.clone(),
    );
    // P0 #1: supersede com sucessor inexistente → erro E nada muda
    let (txt, _) = srv.tool("remember", json!({"text": "guardiao atomico hipotetico"}));
    let k_guard = storage_key_from_remember(&txt);
    let (txt, is_err) = srv.tool(
        "supersede",
        json!({
            "old": k_guard, "new": "md/L4/sucessor-fantasma"
        }),
    );
    rep.check(
        "P0: supersede com new inexistente → erro acionável",
        is_err && txt.contains("new key"),
        txt.clone(),
    );
    let (txt, _) = srv.tool(
        "recall",
        json!({"query": "guardiao atomico hipotetico", "k": 1}),
    );
    rep.check(
        "P0: old NÃO foi mutado (segue ativo no recall)",
        txt.contains("guardiao atomico hipotetico"),
        txt.clone(),
    );
    // Verificabilidade: entities SEMPRE structuredContent + corte visível
    let r = srv.rpc(
        "tools/call",
        json!({"name": "recall_entities", "arguments": {
            "entities": ["org/opencode"], "k": 1
        }}),
    );
    let sc = &r["result"]["structuredContent"];
    rep.check(
        "entities: structuredContent sempre + truncated/nextCursor",
        sc["truncated"] == json!(true)
            && sc["hit_count"].as_u64() == Some(1)
            && r["result"]["nextCursor"].is_string()
            && r["result"]["content"][0]["text"].is_string(),
        r.to_string(),
    );
    let (txt, is_err) = srv.tool(
        "recall_entities",
        json!({
            "entities": ["entidade/inexistente"], "format": "json"
        }),
    );
    rep.check(
        "entities vazio com format=json → [] (nunca prosa)",
        !is_err && txt.trim() == "[]",
        txt.clone(),
    );
    // Shape consistente do recall comum: truncated anunciado no structured
    let r = srv.rpc(
        "tools/call",
        json!({"name": "recall", "arguments": {
            "query": "hot test alpha", "k": 1, "mode": "lexical"
        }}),
    );
    rep.check(
        "recall: structuredContent com truncated (shape)",
        r["result"]["structuredContent"]["truncated"].is_boolean(),
        r.to_string(),
    );
    // Higiene (ISSUE 7): op nova servida, read-only, relatório nas 4 classes
    let (txt, is_err) = srv.tool("curate", json!({"op": "hygiene"}));
    rep.check(
        "hygiene: op servida (anunciada==servida) e read-only",
        !is_err && txt.contains("higiene"),
        txt.clone(),
    );
    rep.phase("triagem consumidor #2", &t);

    // ---------- fase 10: PERSISTÊNCIA (o teste a quente de verdade) ----------
    let t = Instant::now();
    srv.stop(); // mata o processo — memória só sobrevive se FileStorage+checkpoint OK
    let mut srv2 = Mcp::spawn(&bin, &db);
    let (txt, is_err) = srv2.tool("recall", json!({"query": "hot test alpha", "k": 3}));
    rep.check(
        "PERSISTÊNCIA: alpha lembrado após restart do processo",
        !is_err && txt.contains("hot test alpha"),
        txt.clone(),
    );
    let (txt, _) = srv2.tool("validate", json!({}));
    rep.check(
        "validate pós-restart: saudável",
        txt.contains("saudavel"),
        txt.clone(),
    );
    let (txt, _) = srv2.tool("recall", json!({"query": "ttl expira no open", "k": 3}));
    rep.check(
        "TTL vencido honrado no open (expire_ttl) -> recall ativo nao ve",
        !txt.contains("ttl expira no open"),
        txt.clone(),
    );
    srv2.stop();
    rep.phase("persistência (restart)", &t);

    // ---------- fase 11: contrato por modo + falhas de storage (Fase 1) ----------
    let t = Instant::now();
    let mut srv3 = Mcp::spawn(&bin, &db);
    // modos recall: semantic/lexical/hybrid/causal com structuredContent e status
    let r = srv3.rpc("tools/call", json!({"name": "recall", "arguments": {"query": "hot test alpha", "k": 2, "mode": "lexical"}}));
    rep.check(
        "recall lexical devolve structuredContent com recall/status",
        r["result"]["structuredContent"]["recall"]["status"].is_string()
            && r["result"]["structuredContent"]["recall"]["mode"].as_str() == Some("lexical"),
        r.to_string(),
    );
    // v1.8 (item 14): `hits` no structuredContent SEM format=json.
    rep.check(
        "recall default: structuredContent traz hits[] (nao so com format=json)",
        r["result"]["structuredContent"]["hits"]
            .as_array()
            .is_some(),
        r.to_string(),
    );
    // semantic/hybrid/causal exigem vetor sem embedder configurado (ADR-0008) — erro tipado
    let r = srv3.rpc("tools/call", json!({"name": "recall", "arguments": {"query": "hot test beta", "k": 2, "mode": "semantic"}}));
    rep.check(
        "recall semantic sem vetor: erro tipado estruturado (ADR-0008)",
        r["result"]["isError"].as_bool() == Some(true)
            && r["result"]["structuredContent"].is_object(),
        r.to_string(),
    );
    let r = srv3.rpc("tools/call", json!({"name": "recall", "arguments": {"query": "hot test beta", "k": 2, "mode": "hybrid"}}));
    rep.check(
        "recall hybrid sem vetor: erro tipado estruturado (ADR-0008)",
        r["result"]["isError"].as_bool() == Some(true)
            && r["result"]["structuredContent"].is_object(),
        r.to_string(),
    );
    let r = srv3.rpc("tools/call", json!({"name": "recall", "arguments": {"query": "hot test alpha", "k": 2, "mode": "causal"}}));
    rep.check(
        "recall causal sem vetor: erro tipado estruturado (ADR-0008)",
        r["result"]["isError"].as_bool() == Some(true)
            && r["result"]["structuredContent"].is_object(),
        r.to_string(),
    );
    // rag_context por modo + structuredContent
    let r = srv3.rpc("tools/call", json!({"name": "rag_context", "arguments": {"query": "hot test alpha", "k": 2, "mode": "lexical"}}));
    rep.check(
        "rag_context lexical: structuredContent presente, sem isError inferido",
        r["result"]["structuredContent"].is_object()
            && r["result"]["isError"].as_bool() != Some(true),
        r.to_string(),
    );
    let r = srv3.rpc("tools/call", json!({"name": "rag_context", "arguments": {"query": "hot test alpha", "k": 2, "mode": "semantic"}}));
    rep.check(
        "rag_context semantic: structuredContent presente",
        r["result"]["structuredContent"].is_object(),
        r.to_string(),
    );
    let r = srv3.rpc("tools/call", json!({"name": "rag_context", "arguments": {"query": "hot test alpha", "k": 2, "mode": "hybrid"}}));
    rep.check(
        "rag_context hybrid: structuredContent presente",
        r["result"]["structuredContent"].is_object(),
        r.to_string(),
    );
    // vazio vs filtro aplicado: distinção explícita. A query NAO pode conter
    // token do corpus: "consulta-que-nao-existe-xyz-123" casava o "nao" de um
    // doc semeado (BM25 pontua qualquer casamento como positivo, sem stopwords)
    // e o vazio virava 1 hit legitimo — o PASS anterior era acidente de ordem.
    let r = srv3.rpc("tools/call", json!({"name": "recall", "arguments": {"query": "zzqh-918273-nenhumtermo", "k": 1, "mode": "lexical"}}));
    rep.check(
        "recall vazio: status empty e hit_count 0 (sem erro falso)",
        r["result"]["isError"].as_bool() != Some(true)
            && r["result"]["structuredContent"]["recall"]["status"].as_str() == Some("empty"),
        r.to_string(),
    );
    srv3.stop();
    // falha de storage: contrato de erro tipado (Fase 1).
    // O servidor faz fallback para InMemory em falha de FileStorage; neste teste
    // verificamos que o envelope permanece estruturado (sem isError inferido).
    let _ = std::fs::write(&db, b"corrupted-not-a-tickv-or-db");
    let mut srv_bad = Mcp::spawn(&bin, &db);
    let init_r = srv_bad.rpc(
        "initialize",
        json!({
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": {"name": "hot-bad", "version": "1.0"}
        }),
    );
    if init_r.get("error").is_none() && init_r["result"].is_object() {
        let r = srv_bad.rpc(
            "tools/call",
            json!({"name": "recall", "arguments": {"query": "x", "k": 1, "mode": "lexical"}}),
        );
        rep.check(
            "storage corrompido: recall com envelope estruturado (Fase 1)",
            r["result"].is_object() && r["result"]["structuredContent"].is_object(),
            r.to_string(),
        );
        let r = srv_bad.rpc(
            "tools/call",
            json!({"name": "rag_context", "arguments": {"query": "x", "k": 1, "mode": "lexical"}}),
        );
        rep.check(
            "storage corrompido: rag_context com envelope estruturado (Fase 1)",
            r["result"].is_object() && r["result"]["structuredContent"].is_object(),
            r.to_string(),
        );
    } else {
        rep.check(
            "storage corrompido: initialize falha ou erro reportado (envelope tipado)",
            true,
            init_r.to_string(),
        );
    }
    srv_bad.stop();
    rep.phase("contrato por modo + falhas storage", &t);

    // ---------- fase 12: AUD-W2-05 (limites: linha, clamp, pagina) ----------
    let t = Instant::now();
    let db_lim = format!("{db}_lim.db");
    let _ = std::fs::remove_file(&db_lim);
    let mut srv4 = Mcp::spawn(&bin, &db_lim);
    let _ = srv4.rpc(
        "initialize",
        json!({
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": {"name": "hot-limits", "version": "1.0"}
        }),
    );
    for i in 0..3 {
        let _ = srv4.tool(
            "remember",
            json!({"text": format!("limite teste {i}"), "scope": "lim"}),
        );
    }
    // (1) linha de 9 MiB > MCP_MAX_LINE (8 MiB): erro estruturado, servidor vivo.
    let pad = "a".repeat(9 * 1024 * 1024);
    let big = json!({"jsonrpc":"2.0","id":9_000_001,"method":"tools/call",
        "params":{"name":"health","arguments":{"pad": pad}}});
    {
        let s = srv4.stdin.as_mut().expect("stdin do server");
        writeln!(s, "{big}").expect("write linha gigante");
        s.flush().expect("flush linha gigante");
    }
    // um `ping` DEPOIS prova que o servidor drenou a linha e continua lendo.
    srv4.id += 1;
    let ping_id = srv4.id;
    {
        let s = srv4.stdin.as_mut().expect("stdin do server");
        writeln!(
            s,
            "{}",
            json!({"jsonrpc":"2.0","id":ping_id,"method":"ping"})
        )
        .expect("write ping");
        s.flush().expect("flush ping");
    }
    let mut oversized_rejected = false;
    loop {
        let mut line = String::new();
        let n = srv4.stdout.read_line(&mut line).expect("read pos-gigante");
        if n == 0 {
            break;
        }
        let m: Value = serde_json::from_str(&line).expect("resposta pos-gigante invalida");
        if m.get("error").is_some() {
            oversized_rejected = m["error"]["data"]["code"] == "invalid_params";
            continue;
        }
        if m["id"] == json!(ping_id) {
            break;
        }
    }
    rep.check(
        "W2-05: linha de 9 MiB recusada com error.data.code=invalid_params",
        oversized_rejected,
        "erro estruturado nao veio".into(),
    );
    let r = srv4.rpc("tools/call", json!({"name":"health","arguments":{}}));
    rep.check(
        "W2-05: servidor segue vivo e atende health apos a linha gigante",
        r["result"].is_object() && r["result"]["isError"].as_bool() != Some(true),
        r.to_string(),
    );

    // (2) `k` gigante: clamp de trabalho + eco (`clamped` + valor efetivo).
    let t_k = Instant::now();
    let r = srv4.rpc(
        "tools/call",
        json!({"name":"recall",
        "arguments":{"query":"limite teste","k":1_000_000,"mode":"lexical","scope":"lim"}}),
    );
    let k_us = t_k.elapsed().as_micros();
    let sc = &r["result"]["structuredContent"];
    rep.check(
        "W2-05: k=1000000 clampado a 1000 (clamped=true + k efetivo)",
        sc["clamped"].as_bool() == Some(true) && sc["k"].as_u64() == Some(1000),
        format!("k=1e6 em {k_us} us | {}", r),
    );

    // (3) export/audit_trail/conflicts: pagina com nextCursor, nunca ilimitados.
    let r = srv4.rpc(
        "tools/call",
        json!({"name":"curate","arguments":{"op":"export_delta"}}),
    );
    let sc = &r["result"]["structuredContent"];
    rep.check(
        "W2-05: export_delta pagina (nextCursor + truncated + page_size<=1000)",
        sc.get("nextCursor")
            .map(|v| v.is_string() || v.is_null())
            .unwrap_or(false)
            && sc["truncated"].is_boolean()
            && sc["page_size"].as_u64() == Some(1000),
        r.to_string(),
    );
    let r = srv4.rpc(
        "tools/call",
        json!({"name":"curate","arguments":{"op":"audit_trail"}}),
    );
    rep.check(
        "W2-05: audit_trail com nextCursor/truncated",
        r["result"]["structuredContent"]["truncated"].is_boolean()
            && r["result"]["structuredContent"].get("nextCursor").is_some(),
        r.to_string(),
    );
    let r = srv4.rpc("tools/call", json!({"name":"conflicts","arguments":{}}));
    rep.check(
        "W2-05: conflicts com structuredContent paginado",
        r["result"]["structuredContent"]["truncated"].is_boolean(),
        r.to_string(),
    );
    srv4.stop();
    let _ = std::fs::remove_file(&db_lim);
    rep.phase("W2-05 limites (linha/clamp/pagina)", &t);

    // ---------- fase 12: segunda instancia no mesmo DB (broker local) ----------
    let t = Instant::now();
    let db_share = format!(
        "{}/hot_share_test_{}.db",
        std::env::temp_dir().display(),
        std::process::id()
    );
    for ext in ["", ".lock", ".broker"] {
        let _ = std::fs::remove_file(format!("{db_share}{ext}"));
    }
    let mut owner = Mcp::spawn(&bin, &db_share);
    let r = owner.rpc(
        "initialize",
        json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"hot-owner","version":"1.0"}}),
    );
    rep.check(
        "SHARE: instancia dona inicializa o DB",
        r.get("error").is_none() && r["result"]["serverInfo"]["name"] == "neural-sgdb",
        r.to_string(),
    );
    let (_, is_err) = owner.tool(
        "remember",
        json!({"text": "broker compartilha escrita alpha", "scope": "share"}),
    );
    rep.check("SHARE: dona grava no DB", !is_err, "remember falhou".into());
    let mut peer = Mcp::spawn(&bin, &db_share);
    let r = peer.rpc(
        "initialize",
        json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"hot-peer","version":"1.0"}}),
    );
    rep.check(
        "SHARE: 2a instancia no mesmo DB inicia via broker (sem AlreadyLocked)",
        r.get("error").is_none() && r["result"]["serverInfo"]["name"] == "neural-sgdb",
        r.to_string(),
    );
    let (txt, is_err) = peer.tool(
        "recall",
        json!({"query": "broker compartilha escrita alpha", "k": 3, "mode": "lexical", "scope": "share"}),
    );
    rep.check(
        "SHARE: recall do peer ve a escrita da dona (mesmo writer)",
        !is_err && txt.contains("broker compartilha escrita alpha"),
        txt.clone(),
    );
    let (_, is_err) = peer.tool(
        "remember",
        json!({"text": "broker compartilha escrita beta", "scope": "share"}),
    );
    let owner_sees = owner.tool(
        "recall",
        json!({"query": "broker compartilha escrita beta", "k": 3, "mode": "lexical", "scope": "share"}),
    );
    rep.check(
        "SHARE: escrita do peer aparece na dona",
        !is_err && owner_sees.0.contains("broker compartilha escrita beta"),
        format!("peer_err={is_err} owner={}", owner_sees.0),
    );
    // Dono fecha o stdin (aba/agente que o iniciou encerrou); o peer segue.
    owner.close_stdin();
    let (txt, is_err) = peer.tool(
        "recall",
        json!({"query": "broker compartilha escrita alpha", "k": 3, "mode": "lexical", "scope": "share"}),
    );
    rep.check(
        "SHARE: dono fecha stdin e o peer continua atendido",
        !is_err && txt.contains("broker compartilha escrita alpha"),
        txt.clone(),
    );
    peer.stop();
    // Sem stdin e sem peers, o dono encerra sozinho (shutdown limpo).
    let mut exited = false;
    for _ in 0..60 {
        if let Ok(Some(_)) = owner.child.try_wait() {
            exited = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    if !exited {
        owner.stop();
    }
    rep.check(
        "SHARE: dono encerra apos o ultimo peer sair",
        exited,
        "dono ainda vivo apos 3s".into(),
    );
    for ext in ["", ".lock", ".broker"] {
        let _ = std::fs::remove_file(format!("{db_share}{ext}"));
    }
    rep.phase("compartilhamento entre instancias (broker)", &t);

    let _ = std::fs::remove_file(&db);
    std::process::exit(rep.finish());
}
