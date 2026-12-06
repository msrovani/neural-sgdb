//! bench_hotpaths (v1.7.0) — mede os caminhos quentes e as trocas da release.
//!
//! Rode em RELEASE: `cargo run --release --example bench_hotpaths`.
//! `BENCH_N=1000,10000,50000` (default: 1000,10000) controla as escalas.
//!
//! O que sai daqui vai para `docs/BENCHMARKS.md`. Regra da casa: numero medido
//! ou resultado negativo registrado — nunca "otimizado" sem medicao. As linhas
//! `P1`/`P4` comparam o caminho NOVO com o ANTIGO na MESMA maquina/processo
//! (mesmo dado), entao nao dependem de baseline historico.

use neural_sgdb::bq::{quantize_f32, BqFlatIndex};
use neural_sgdb::storage::{InMemory as MemStorage, Storage};
use neural_sgdb::{demo_embed, RememberOptions, Sgdb};
use std::time::Instant;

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

fn ms(d: std::time::Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn per_op(d: std::time::Duration, n: usize) -> f64 {
    if n == 0 {
        0.0
    } else {
        ms(d) / n as f64
    }
}

fn scales() -> Vec<usize> {
    std::env::var("BENCH_N")
        .ok()
        .map(|s| {
            s.split(',')
                .filter_map(|x| x.trim().parse::<usize>().ok())
                .filter(|n| *n > 0)
                .collect()
        })
        .filter(|v: &Vec<usize>| !v.is_empty())
        .unwrap_or_else(|| vec![1_000, 10_000])
}

fn bench_writes(n: usize) {
    let mut db = Sgdb::open(MemStorage::new()).unwrap();
    let t = Instant::now();
    for i in 0..n {
        db.remember_text_with(
            &format!("w/{i:06}"),
            &format!("doc {i} rust memory database agent recall token{}", i % 97),
            opts(),
        )
        .unwrap();
    }
    let fresh = t.elapsed();

    // Overwrite de L3: NAO registra resolucao (regra de 5% — L0-L3 fora).
    let t = Instant::now();
    for i in 0..n {
        db.remember_text_with(
            &format!("w/{i:06}"),
            &format!(
                "doc {i} v2 rust memory database agent recall token{}",
                i % 97
            ),
            opts(),
        )
        .unwrap();
    }
    let overwrite = t.elapsed();
    // `scan_prefix` do Sgdb varre `md/` (ART): a side-table so aparece pelo
    // feed. Conta pelo MESMO caminho que o consumidor usa.
    let chain = db
        .changes_since_with(0, n * 4 + 16, true)
        .unwrap()
        .resolutions
        .len();
    println!(
        "write L3 n={n}: novo {:.3} ms/op ({:.1} ms total) | overwrite {:.3} ms/op | resolution records={chain}",
        per_op(fresh, n),
        ms(fresh),
        per_op(overwrite, n)
    );

    let t = Instant::now();
    let hits = db.recall_lexical("rust memory recall", 10).unwrap();
    println!(
        "recall lexical n={n}: {:.3} ms ({} hit(s))",
        ms(t.elapsed()),
        hits.len()
    );

    let t = Instant::now();
    let page = db.changes_since_with(0, n * 4 + 16, true).unwrap();
    println!(
        "changes_since(+res) n={n}: {:.3} ms ({} change(s), {} resolution(s), more={})",
        ms(t.elapsed()),
        page.changes.len(),
        page.resolutions.len(),
        page.more
    );

    // delete com vocabulario grande: o remove lexical e O(termos do doc) desde
    // P3 (antes: O(vocabulario)). Mede o custo total de apagar tudo.
    let t = Instant::now();
    for i in 0..n {
        db.delete(&format!("w/{i:06}")).unwrap();
    }
    println!("delete n={n}: {:.3} ms/op", per_op(t.elapsed(), n));
    // A cadeia e' HISTORICO (auditoria): delete nao apaga resolucao. A
    // atencao, sim, morre com a memoria (side-table).
    let left = db
        .changes_since_with(0, usize::MAX / 2, true)
        .unwrap()
        .resolutions
        .len();
    println!("resolution records apos delete de {n}: {left} (historico preservado)");
}

fn bench_semantic(n: usize) {
    let mut db = Sgdb::open(MemStorage::new()).unwrap();
    for i in 0..n {
        let text = format!("semantic doc {i} topic {} memory agent", i % 113);
        let emb = demo_embed(&text);
        db.remember_semantic_with(&format!("s/{i:06}"), &text, &emb, opts())
            .unwrap();
    }
    let q = demo_embed("memory agent topic 7");
    let t = Instant::now();
    let hits = db.recall(&q, 10).unwrap();
    println!(
        "recall semantic n={n}: {:.3} ms ({} hit(s))",
        ms(t.elapsed()),
        hits.len()
    );
}

fn bench_p1(n: usize) {
    // P1: scan_prefix materializa (clona cada valor) vs scan_prefix_visit.
    let mut s = MemStorage::new();
    for i in 0..n {
        s.put(
            format!("md/L4/{i:06}").as_bytes(),
            format!("payload {i}").repeat(8).as_bytes(),
        )
        .unwrap();
    }
    let t = Instant::now();
    let rows = s.scan_prefix(b"md/").unwrap();
    let old = t.elapsed();
    let bytes: usize = rows.iter().map(|(k, v)| k.len() + v.len()).sum();
    let t = Instant::now();
    let mut seen = 0usize;
    s.scan_prefix_visit(b"md/", &mut |_k, _v| {
        seen += 1;
        Ok(())
    })
    .unwrap();
    let new = t.elapsed();
    assert_eq!(seen, n.min(rows.len()).max(rows.len()));
    assert_eq!(seen, n);
    println!(
        "P1 scan n={n}: clone {:.3} ms vs visit {:.3} ms ({:.2}x) — {bytes} bytes movidos no caminho antigo",
        ms(old),
        ms(new),
        ms(old) / ms(new).max(0.000_001)
    );
}

fn bench_p4(n: usize) {
    // P4: duas varreduras vs uma passada dupla.
    let dims = 64usize;
    let mut ids = Vec::with_capacity(n);
    let mut flat = Vec::new();
    for i in 0..n {
        let v: Vec<f32> = (0..dims)
            .map(|d| (((i * 31 + d * 17) % 251) as f32) - 125.0)
            .collect();
        ids.push(i as u64);
        flat.extend(quantize_f32(&v));
    }
    let idx = BqFlatIndex::from_parts(ids, flat, quantize_f32(&vec![0f32; dims]).len())
        .expect("indice flat consistente");
    let a = quantize_f32(&vec![3.0f32; dims]);
    let b = quantize_f32(&(0..dims).map(|d| (d % 7) as f32).collect::<Vec<_>>());
    let t = Instant::now();
    let old_a = idx.top_k(&a, 32);
    let old_b = idx.top_k(&b, 32);
    let old = t.elapsed();
    let t = Instant::now();
    let (new_a, new_b) = idx.top_k_pair(&a, &b, 32);
    let new = t.elapsed();
    assert_eq!(old_a, new_a);
    assert_eq!(old_b, new_b);
    println!(
        "P4 dual n={n}: 2x scan {:.3} ms vs 1 passada {:.3} ms ({:.2}x)",
        ms(old),
        ms(new),
        ms(old) / ms(new).max(0.000_001)
    );
}

fn bench_open(n: usize) -> Result<(), Box<dyn std::error::Error>> {
    use neural_sgdb::FileStorage;
    let path = std::env::temp_dir().join(format!("nsgdb-bench-{}-{n}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    {
        let mut db = Sgdb::open(FileStorage::open(&path)?).unwrap();
        for i in 0..n {
            db.remember_text_with(
                &format!("o/{i:06}"),
                &format!("open bench {i} rust memory"),
                opts(),
            )
            .unwrap();
        }
    }
    let t = Instant::now();
    let mut db = Sgdb::open(FileStorage::open(&path)?).unwrap();
    let open = t.elapsed();
    let count = db.scan_prefix("md/").unwrap().len();
    let t = Instant::now();
    db.compact().unwrap();
    let compact = t.elapsed();
    println!(
        "P1/P2 open n={n}: {:.1} ms ({count} docs) | compact {:.1} ms",
        ms(open),
        ms(compact)
    );
    drop(db);
    let _ = std::fs::remove_file(&path);
    Ok(())
}

fn main() {
    for n in scales() {
        println!("── n={n} ─────────────────────────────────────────");
        bench_writes(n);
        bench_semantic(n);
        bench_p1(n);
        bench_p4(n);
        if let Err(e) = bench_open(n) {
            println!("open n={n}: falhou ({e})");
        }
    }
}
