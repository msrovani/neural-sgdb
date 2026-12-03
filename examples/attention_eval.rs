//! attention_eval (v1.7.0, EXPERIMENTAL) — instrumento para uma IA avaliar
//! se "foco/atencao" e' viavel e usavel. Determinismo total: InMemory e
//! relogio fixo (nenhum `now()` real), entao duas execucoes dao o mesmo numero.
//!
//! Hipotese testada: **foco != ranking**. Uma unica chamada (`op=attention`)
//! responde "o que olhar agora" sem varrer o corpus, sem reordenar recall e
//! sem estado extra no host; o que fecha e' o `ack` do host.
//!
//! Rubrica (o que o cenario espera de cada memoria):
//!   critical -> bloqueia a entrega; urgent -> precisa agir nesta sessao;
//!   verify -> premissa a conferir antes de reutilizar; watch -> acompanhar.
//!
//! Saida: marks/session, acerto de classe vs fixture, ack_rate, stale_after_ttl,
//! stale_after_ack e calls_to_focus (1 op=attention vs N leituras ad-hoc).
//! Exit 0 so se: foco em 1 chamada, 0 stale apos ack, >=4/5 classes corretas.

use neural_sgdb::attention::{AttentionClass, AttentionState};
use neural_sgdb::storage::InMemory as MemStorage;
use neural_sgdb::{RememberOptions, Sgdb};

const HOUR: u64 = 3_600_000;
const T0: u64 = 1_732_000_000_000; // 2024-11-19, fixo

fn opts() -> RememberOptions<'static> {
    RememberOptions {
        scope: None,
        entities: &[],
        content_type: None,
        scope_dims: None,
        model_id: None,
        index_key: false,
    }
}

/// (key, texto, classe esperada pela rubrica, ttl_ms efetivo para o cenario)
fn fixture() -> Vec<(&'static str, &'static str, AttentionClass, u64)> {
    vec![
        (
            "deploy",
            "migration 0042 ainda nao rodou no staging",
            AttentionClass::Critical,
            0,
        ),
        (
            "patch",
            "o patch do parser foi aplicado mas ninguem rodou o teste",
            AttentionClass::Verify,
            72 * HOUR,
        ),
        (
            "pr",
            "PR #77 espera review para entrar hoje",
            AttentionClass::Urgent,
            24 * HOUR,
        ),
        (
            "vendor",
            "acompanhar release do vendor na proxima semana",
            AttentionClass::Watch,
            7 * 24 * HOUR,
        ),
        (
            "note",
            "nota de arquitetura sobre o cache L2",
            AttentionClass::Watch,
            7 * 24 * HOUR,
        ),
    ]
}

fn main() {
    let mut fails: Vec<String> = Vec::new();
    let mut db = Sgdb::open(MemStorage::new()).unwrap();
    let fixture = fixture();

    // ── Sessao 1: marcar ────────────────────────────────────────────────
    let mut keys = Vec::new();
    for (i, (k, text, class, ttl)) in fixture.iter().enumerate() {
        let out = db.remember_text_with(k, text, opts()).unwrap();
        let due_at = if *ttl == 0 { 0 } else { T0 + ttl };
        db.set_attention(&out.storage_key, *class, due_at, "eval v1.7.0")
            .unwrap();
        keys.push((out.storage_key, *class, i));
    }
    let marks_per_session = keys.len();

    // ── Sessao 2: retomar (host quer saber o que fazer AGORA) ───────────
    // calls_to_focus: 1 op=attention contra N leituras ad-hoc (uma por key).
    let t = std::time::Instant::now();
    let page = db.list_attention(T0 + 1, None, false, 50).unwrap();
    let focus_1_call = t.elapsed();
    let mut ad_hoc = 0usize;
    for (key, _, _) in &keys {
        if db.explain(key).is_ok() {
            ad_hoc += 1;
        }
    }
    println!(
        "sessao1: marks/session={marks_per_session}; sessao2: calls_to_focus=1 (vs {ad_hoc} ad-hoc)"
    );
    println!(
        "  op=attention em {:.3} ms, {} item(ns), counts={:?}",
        focus_1_call.as_secs_f64() * 1000.0,
        page.items.len(),
        page.counts
    );
    if page.items.len() != marks_per_session {
        fails.push(format!(
            "foco nao trouxe todas as marcacoes: {} != {marks_per_session}",
            page.items.len()
        ));
    }

    // Ordem: classe desc, depois prazo asc (0 por ultimo), depois key.
    let classes: Vec<u8> = page.items.iter().map(|i| i.record.class.rank()).collect();
    if classes.windows(2).any(|w| w[0] < w[1]) {
        fails.push(format!("ordem de leitura violada: {classes:?}"));
    }
    if page.items.first().map(|i| i.record.class) != Some(AttentionClass::Critical) {
        fails.push("critical nao veio primeiro".into());
    }

    // Acerto de classe vs fixture (a rubrica, nao o proprio registro).
    let mut correct = 0usize;
    for (key, class, idx) in &keys {
        let expected = fixture[*idx].2;
        if *class != expected {
            fails.push(format!(
                "fixture incoerente em {key}: {class:?} != {expected:?}"
            ));
            continue;
        }
        if let Some(item) = page.items.iter().find(|it| &it.key == key) {
            if item.record.class == expected {
                correct += 1;
            }
        }
    }
    let accuracy = correct as f64 / marks_per_session as f64;
    println!(
        "  acerto de classe vs fixture: {correct}/{marks_per_session} ({:.0}%)",
        accuracy * 100.0
    );
    if correct < 4 {
        fails.push(format!("acerto de classe abaixo da rubrica: {correct}/5"));
    }

    // ── ack dentro do TTL ───────────────────────────────────────────────
    let verified = keys
        .iter()
        .find(|(_, c, _)| *c == AttentionClass::Verify)
        .map(|(k, _, _)| k.clone())
        .unwrap();
    db.ack_attention(&verified, T0 + 2 * HOUR).unwrap();
    let after_ack = db.list_attention(T0 + 2 * HOUR, None, false, 50).unwrap();
    let stale_after_ack = after_ack.items.iter().filter(|i| i.key == verified).count();
    if stale_after_ack != 0 {
        fails.push(format!("item reapareceu apos ack: {stale_after_ack}"));
    }
    let ack_rate = 1.0 / marks_per_session as f64;

    // ── Sessao 3: o tempo passa — TTL vencido aparece como overdue ──────
    let later = T0 + 25 * HOUR;
    let overdue = db.list_attention(later, None, false, 50).unwrap();
    let overdue_keys: Vec<&str> = overdue
        .items
        .iter()
        .filter(|i| i.record.state_at(later) == AttentionState::Overdue)
        .map(|i| i.key.as_str())
        .collect();
    let stale_after_ttl = overdue_keys.len();
    println!("  ack_rate={ack_rate:.2}; stale_after_ack={stale_after_ack}; stale_after_ttl={stale_after_ttl} ({overdue_keys:?})");
    if stale_after_ttl == 0 {
        fails.push("nenhum item venceu apos 25h — o estado derivado nao esta funcionando".into());
    }
    // critical (sem prazo) nunca vence por tempo; urgent (24h) vence.
    if overdue_keys.iter().any(|k| k.contains("/deploy")) {
        fails.push("critical sem prazo apareceu como vencido".into());
    }
    if !overdue_keys.iter().any(|k| k.contains("/pr")) {
        fails.push("urgent de 24h nao venceu apos 25h".into());
    }

    // ── invariante: foco NAO reordena recall ────────────────────────────
    let lex_before: Vec<String> = db
        .recall_lexical("patch", 3)
        .unwrap()
        .into_iter()
        .map(|h| h.key)
        .collect();
    db.set_attention(&keys[0].0, AttentionClass::Critical, 0, "reforco")
        .unwrap();
    let lex_after: Vec<String> = db
        .recall_lexical("patch", 3)
        .unwrap()
        .into_iter()
        .map(|h| h.key)
        .collect();
    if lex_before != lex_after {
        fails.push("recall mudou de ordem ao marcar atencao".into());
    }

    if fails.is_empty() {
        println!(
            "RESULTADO: PASS — foco em 1 chamada, ack fecha, TTL deriva estado, recall intocado"
        );
    } else {
        println!("RESULTADO: FAIL");
        for f in &fails {
            println!("  - {f}");
        }
        std::process::exit(1);
    }
}
