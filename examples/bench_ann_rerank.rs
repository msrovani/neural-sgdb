//! Bench AUD-W3-02: RaBitQ + re-ranking (ANN de verdade) contra ADC-lite.
//!
//! Fixture determinística da auditoria: **10k × 256, LCG**, 50 queries, alvo
//! `recall@10 ≥ 0,80` com latência `≤ 3×` o ADC-lite. O ponto do exercício é
//! o re-ranking: o estimador RaBitQ propõe candidatos e a distância FP32
//! decide a ordem final — sem isso o recall@5 medido (0–6%) é o do estimador,
//! não do índice.
//!
//! Rodar: `cargo run --release --example bench_ann_rerank`

use std::time::Instant;

use neural_sgdb::bq::BqFlatIndex;
use neural_sgdb::rabitq;

const N: usize = 10_000;
const DIM: usize = 256;
const K: usize = 10;
const QUERIES: usize = 50;

fn lcg(st: &mut u64) -> f32 {
    *st = st
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    ((*st >> 33) as i32 % 2000) as f32 / 1000.0 - 1.0
}

fn cosine(a: &[f32], b: &[f32]) -> f64 {
    let mut dot = 0.0f64;
    let mut na = 0.0f64;
    let mut nb = 0.0f64;
    for d in 0..a.len() {
        dot += a[d] as f64 * b[d] as f64;
        na += a[d] as f64 * a[d] as f64;
        nb += b[d] as f64 * b[d] as f64;
    }
    1.0 - dot / (na * nb).sqrt().max(1e-12)
}

fn main() {
    println!("=== AUD-W3-02: RaBitQ + rerank vs ADC-lite ({N} × {DIM}, k={K}) ===\n");
    // 20 clusters de 500 — dados correlacionados, como num corpus real.
    let mut st = 0x5eed_1234_u64;
    let mut centers: Vec<Vec<f32>> = Vec::new();
    for _ in 0..20 {
        centers.push((0..DIM).map(|_| lcg(&mut st) * 2.0).collect());
    }
    let mut vectors: Vec<Vec<f32>> = Vec::with_capacity(N);
    for i in 0..N {
        let c = &centers[i % centers.len()];
        vectors.push(c.iter().map(|x| x + 0.35 * lcg(&mut st)).collect());
    }
    let queries: Vec<Vec<f32>> = (0..QUERIES)
        .map(|_| {
            let c = &centers[(lcg(&mut st).abs() * 1e6) as usize % centers.len()];
            c.iter().map(|x| x + 0.5 * lcg(&mut st)).collect()
        })
        .collect();

    // Ground truth exato.
    let t = Instant::now();
    let exact: Vec<Vec<usize>> = queries
        .iter()
        .map(|q| {
            let mut s: Vec<(usize, f64)> = vectors
                .iter()
                .enumerate()
                .map(|(i, v)| (i, cosine(q, v)))
                .collect();
            s.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap());
            s.iter().take(K).map(|(i, _)| *i).collect()
        })
        .collect();
    println!(
        "ground truth exato: {} ms ({QUERIES} queries × {N} vetores)",
        t.elapsed().as_millis()
    );

    // Média do corpus + ADC-lite baseline.
    let mut cmean = vec![0f64; DIM];
    for v in &vectors {
        for (d, x) in v.iter().enumerate() {
            cmean[d] += *x as f64;
        }
    }
    let cmean: Vec<f32> = cmean.iter().map(|s| (s / N as f64) as f32).collect();
    let mut bq = BqFlatIndex::new();
    for (i, v) in vectors.iter().enumerate() {
        bq.insert_f32(i as u64, v);
    }

    let t = Instant::now();
    let rq: Vec<rabitq::RaBitQVec> = vectors.iter().map(|v| rabitq::encode(v, &cmean)).collect();
    let enc_us = t.elapsed().as_nanos() as f64 / N as f64 / 1000.0;
    println!("encode RaBitQ: {enc_us:.3} µs/vetor\n");

    let total = QUERIES * K;

    // ── ADC-lite: candidatos coarse + rescore FP32 (o baseline real) ──────
    for ov in [4usize, 16, 64, 200] {
        let mut hit = 0usize;
        let t = Instant::now();
        for (qi, q) in queries.iter().enumerate() {
            let mut cand: Vec<u64> = bq
                .top_k_f32(q, K * ov)
                .into_iter()
                .map(|(id, _)| id)
                .collect();
            cand.extend(
                bq.top_k_f32_minus_mean(q, &cmean, K * ov)
                    .into_iter()
                    .map(|(id, _)| id),
            );
            cand.sort_unstable();
            cand.dedup();
            let mut scored: Vec<(u64, f64)> = cand
                .iter()
                .map(|id| (*id, cosine(q, &vectors[*id as usize])))
                .collect();
            scored.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap());
            let top: Vec<u64> = scored.iter().take(K).map(|(i, _)| *i).collect();
            hit += exact[qi]
                .iter()
                .filter(|i| top.contains(&(**i as u64)))
                .count();
        }
        let us = t.elapsed().as_nanos() as f64 / QUERIES as f64 / 1000.0;
        println!(
            "ADC-lite ov={ov:<2}  recall@{K}={:>3.0}%  {us:>8.1} µs/query",
            hit as f64 * 100.0 / total as f64
        );
    }

    // ── RaBitQ + rerank FP32 dos candidatos ───────────────────────────────
    // Diagnóstico de sinal (o achado do W3-02): o estimador do protótipo está
    // ANTI-correlacionado com o cosseno centrado — ordenar ASCENDENTE recupera
    // a verdade, DESCENDENTE (o ranking pretendido) dá 0%. Sem a rotação
    // aleatória do paper (Householder por era, não implementada), o `±1/√d`
    // não preserva a direção: o negativo pinado em `src/rabitq.rs` é este.
    for rk in [50usize, 200] {
        let mut hit = 0usize;
        for (qi, q) in queries.iter().enumerate() {
            let rqq = rabitq::prepare_query(q, &cmean);
            let mut est: Vec<(usize, f32)> = rq
                .iter()
                .enumerate()
                .map(|(j, e)| (j, rabitq::estimate_cosine(&rqq, e, DIM)))
                .collect();
            est.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap());
            est.truncate(rk);
            let mut scored: Vec<(usize, f64)> = est
                .iter()
                .map(|(j, _)| (*j, cosine(q, &vectors[*j])))
                .collect();
            scored.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap());
            let top: Vec<usize> = scored.iter().take(K).map(|(j, _)| *j).collect();
            hit += exact[qi].iter().filter(|i| top.contains(i)).count();
        }
        println!(
            "RaBitQ+rerank ASC   k_rr={rk:<3} recall@{K}={:>3.0}%",
            hit as f64 * 100.0 / total as f64
        );
    }

    for (corr, rk) in [(false, 50usize), (true, 50), (true, 100), (true, 200)] {
        rabitq::set_proj_correction(corr);
        let mut hit = 0usize;
        let t = Instant::now();
        for (qi, q) in queries.iter().enumerate() {
            let rqq = rabitq::prepare_query(q, &cmean);
            let mut est: Vec<(usize, f32)> = rq
                .iter()
                .enumerate()
                .map(|(j, e)| (j, rabitq::estimate_cosine(&rqq, e, DIM)))
                .collect();
            est.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap());
            est.truncate(rk);
            let mut scored: Vec<(usize, f64)> = est
                .iter()
                .map(|(j, _)| (*j, cosine(q, &vectors[*j])))
                .collect();
            scored.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap());
            let top: Vec<usize> = scored.iter().take(K).map(|(j, _)| *j).collect();
            hit += exact[qi].iter().filter(|i| top.contains(i)).count();
        }
        let us = t.elapsed().as_nanos() as f64 / QUERIES as f64 / 1000.0;
        let variant = if corr { "corr" } else { "plain" };
        println!(
            "RaBitQ+rerank {variant:<5} k_rr={rk:<3} recall@{K}={:>3.0}%  {us:>8.1} µs/query",
            hit as f64 * 100.0 / total as f64
        );
    }
    rabitq::set_proj_correction(false);

    // ── IVF-Flat (o ANN que o core JÁ expõe: `recall_ann_ivf`) ────────────
    // O custo do IVF é o de recrutar o pool; o rescore L2 nas listas é exato.
    // Aqui a pergunta é: com quantas listas (nprobe) o pool alcança 0,80?
    use neural_sgdb::{InMemory, MemoryDoc, MemoryLayer, Sgdb};
    let mut db = Sgdb::open(InMemory::new()).unwrap();
    for (i, v) in vectors.iter().enumerate() {
        let key = format!("v/{i:05}");
        let mut d = MemoryDoc::new(MemoryLayer::L4Semantic, &key, {
            let mut b = Vec::with_capacity(v.len() * 4);
            for x in v {
                b.extend_from_slice(&x.to_le_bytes());
            }
            b
        });
        // v1.7.4: L4 sem bitvec = "semanticizacao pendente" e NÃO entra no BQ
        // (o bench nasceu antes disso e passou a medir 0% em silêncio).
        d.bitvec = Some(neural_sgdb::bq::quantize_f32(v));
        d.clock.tick(1);
        db.put(d).unwrap();
    }
    // Verdade por L2 (a métrica do IVF), top-10.
    let l2 = |a: &[f32], b: &[f32]| -> f64 {
        let mut s = 0.0f64;
        for i in 0..a.len() {
            let d = a[i] as f64 - b[i] as f64;
            s += d * d;
        }
        s
    };
    let truth: Vec<Vec<String>> = queries
        .iter()
        .map(|q| {
            let mut s: Vec<(usize, f64)> = vectors
                .iter()
                .enumerate()
                .map(|(i, v)| (i, l2(q, v)))
                .collect();
            s.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap());
            s.iter()
                .take(K)
                .map(|(i, _)| format!("md/L4/v/{i:05}"))
                .collect()
        })
        .collect();
    let total = QUERIES * K;
    for nprobe in [1usize, 2, 4, 8] {
        let mut hit = 0usize;
        let t = Instant::now();
        for (qi, q) in queries.iter().enumerate() {
            let hits = db.recall_ann_ivf(q, K, 0, nprobe).unwrap();
            let got: Vec<String> = hits.iter().map(|h| h.key.clone()).collect();
            hit += truth[qi].iter().filter(|k| got.contains(k)).count();
        }
        let us = t.elapsed().as_nanos() as f64 / QUERIES as f64 / 1000.0;
        println!(
            "IVF-Flat nprobe={nprobe:<2} recall@{K}={:>3.0}%  {us:>8.1} µs/query (retreino+scan)",
            hit as f64 * 100.0 / total as f64
        );
    }

    // ── A API do core que já faz exatamente isto: `recall_oversampled` ────
    // ADC-lite dual-path (pool) + rescore FP32. A qualidade é a do POOL; o
    // custo é o do pool. O `oversample` é o único botão que importa.
    let truth_keys: Vec<Vec<String>> = exact
        .iter()
        .map(|ids| ids.iter().map(|i| format!("md/L4/v/{i:05}")).collect())
        .collect();
    // Diagnóstico de um caso: core vs verdade, com as distâncias de cada um.
    {
        let q = &queries[0];
        let hits = db.recall_oversampled(q, K, 128).unwrap();
        println!("query0 exato:  {:?}", truth_keys[0]);
        println!(
            "query0 core:   {:?}",
            hits.iter()
                .map(|h| (h.key.clone(), h.dist))
                .collect::<Vec<_>>()
        );
        for k in &truth_keys[0] {
            println!(
                "  exato {k}: cos={:.6}",
                cosine(
                    q,
                    &vectors[k.rsplit('/').next().unwrap().parse::<usize>().unwrap()]
                )
            );
        }
        println!(
            "  core hits: {:?}",
            hits.iter().map(|h| (h.score, h.path)).collect::<Vec<_>>()
        );
    }
    for ov in [1usize, 4, 16, 32, 64, 128] {
        let mut hit = 0usize;
        let t = Instant::now();
        for (qi, q) in queries.iter().enumerate() {
            let hits = db.recall_oversampled(q, K, ov).unwrap();
            let got: Vec<String> = hits.iter().map(|h| h.key.clone()).collect();
            hit += truth_keys[qi].iter().filter(|k| got.contains(k)).count();
        }
        let us = t.elapsed().as_nanos() as f64 / QUERIES as f64 / 1000.0;
        println!(
            "recall_oversampled ov={ov:<2} recall@{K}={:>3.0}%  {us:>8.1} µs/query",
            hit as f64 * 100.0 / total as f64
        );
    }

    // ── Diagnóstico dos 40% (pós-1.8.5): pool vs ranking ─────────────────
    // Hipótese: a saturação em 40% não é do pool. `rank_hits_by_score_state`
    // agrupa o score em faixas de `margin+1` (default 50 ≈ 0,005 de cosseno) e
    // dentro da faixa ordena por `created_tick` desc — no cluster os top-10
    // quase empatam. Medimos separado:
    //   (a) cobertura do pool: o top-10 exato está entre os `K*ov` candidatos?
    //       (k=K*ov, oversample=1 → mesmo `cand=K*ov` do recall com ov).
    //   (b) ranking: recall@K com a margem default e com margem 0.
    // `set_tie_margin` é API pública existente; nenhum contrato muda.
    let default_margin = db.tie_margin_of();
    for ov in [4usize, 16, 64, 128] {
        let mut pool_hit = 0usize;
        let mut ranked_default = 0usize;
        let mut ranked_zero = 0usize;
        for (qi, q) in queries.iter().enumerate() {
            let pool = db.recall_oversampled(q, K * ov, 1).unwrap();
            let in_pool: Vec<&str> = pool.iter().map(|h| h.key.as_str()).collect();
            pool_hit += truth_keys[qi]
                .iter()
                .filter(|k| in_pool.contains(&k.as_str()))
                .count();

            db.set_tie_margin(default_margin);
            let hits = db.recall_oversampled(q, K, ov).unwrap();
            let got: Vec<&str> = hits.iter().map(|h| h.key.as_str()).collect();
            ranked_default += truth_keys[qi]
                .iter()
                .filter(|k| got.contains(&k.as_str()))
                .count();

            db.set_tie_margin(Some(0));
            let hits = db.recall_oversampled(q, K, ov).unwrap();
            let got: Vec<&str> = hits.iter().map(|h| h.key.as_str()).collect();
            ranked_zero += truth_keys[qi]
                .iter()
                .filter(|k| got.contains(&k.as_str()))
                .count();
        }
        db.set_tie_margin(default_margin);
        let pct = |h: usize| h as f64 * 100.0 / total as f64;
        println!(
            "diag 40% ov={ov:<3} pool={:>3.0}%  ranking(margin={default_margin:?})={:>3.0}%  ranking(margin=0)={:>3.0}%",
            pct(pool_hit),
            pct(ranked_default),
            pct(ranked_zero)
        );
    }
}
