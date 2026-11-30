//! Published benchmarks (roadmap item 4) — zero-dep, host (`std`).
//!
//! Run with: `cargo run --release --example bench`
//!
//! Numbers, methodology and the measured environment live in `BENCHMARKS.md`
//! (the honest source of truth) — this binary only prints raw numbers.
//!
//! Measures:
//! - ART: insert/get/scan_prefix latency (P50/P99)
//! - BQ: recall top-k latency (P50/P99)
//! - Recall BQ vs pure FP32: recall@k (fraction of the true FP32 top-k
//!   found by BQ) — the binary quantization trade-off, measured.

use std::time::{Duration, Instant};

use neural_sgdb::art::ArtIndex;
use neural_sgdb::bq::BqFlatIndex;
use neural_sgdb::hamming_dispatch::{path_name, select_best_hamming_kernel};
use neural_sgdb::storage::crc32;
use neural_sgdb::Storage as _;
use neural_sgdb::{FileStorage, InMemory, Sgdb, TickvFile};

/// P50/P99 de um conjunto de amostras (já preenchido, ordenado na cópia).
fn percentiles(mut samples: Vec<Duration>) -> (Duration, Duration) {
    samples.sort();
    let p = |q: f64| {
        let idx = ((samples.len() as f64) * q) as usize;
        let idx = idx.min(samples.len().saturating_sub(1));
        samples[idx]
    };
    (p(0.50), p(0.99))
}

fn main() {
    select_best_hamming_kernel();
    println!("neural-sgdb bench — SIMD kernel: {}", path_name());
    // F5 (docs/benchmark-hygiene.md): o recall@5 abaixo usa vetores SINTÉTICOS
    // correlacionados — mede QUANTIZAÇÃO/retrieval, não semântica de um modelo
    // real. NUNCA inferir qualidade de embedder real a partir dele.
    println!("neural-sgdb bench — embedding-model: none (synthetic vectors; pin model_id/dim p/ comparar com modelo real)");

    // ── ART: 100k inserts + gets ────────────────────────────────────────────
    const N: usize = 100_000;
    let mut art = ArtIndex::new();
    let mut t_insert = Vec::with_capacity(N);
    for i in 0..N {
        let key = format!("md/L2/{:016x}", i);
        let t0 = Instant::now();
        art.insert(&key, i as u64);
        t_insert.push(t0.elapsed());
    }
    let (p50, p99) = percentiles(t_insert);
    println!(
        "ART insert  {N} keys : P50={:?} P99={:?} len={}",
        p50, p99, art.len
    );

    let mut t_get = Vec::with_capacity(N);
    let mut hits = 0usize;
    for i in 0..N {
        let key = format!("md/L2/{:016x}", i);
        let t0 = Instant::now();
        if art.get(&key).is_some() {
            hits += 1;
        }
        t_get.push(t0.elapsed());
    }
    let (p50, p99) = percentiles(t_get);
    println!(
        "ART get     {N} keys : P50={:?} P99={:?} hits={hits}/100000",
        p50, p99
    );

    // ── BQ: 10k vetores × 1024 dims, recall top-5 ───────────────────────────
    const VECS: usize = 10_000;
    const DIM: usize = 1024;
    let mut bq = BqFlatIndex::new();
    for i in 0..VECS {
        let mut v = vec![0f32; DIM];
        // vetores pseudo-aleatórios determinísticos (LCG — paridade host)
        let mut state = (i as u64).wrapping_mul(1103515245).wrapping_add(12345);
        for x in v.iter_mut() {
            state = state.wrapping_mul(1103515245).wrapping_add(12345);
            *x = ((state >> 32) as i32 % 200) as f32 / 100.0 - 1.0;
        }
        bq.insert_f32(i as u64, &v);
    }
    let query: Vec<f32> = {
        let mut q = vec![0f32; DIM];
        let mut state = 0xDEADBEEFu64;
        for x in q.iter_mut() {
            state = state.wrapping_mul(1103515245).wrapping_add(12345);
            *x = ((state >> 32) as i32 % 200) as f32 / 100.0 - 1.0;
        }
        q
    };
    let t0 = Instant::now();
    for _ in 0..100 {
        let r = bq.top_k_f32(&query, 5);
        assert!(!r.is_empty());
    }
    let avg = t0.elapsed() / 100;
    println!(
        "BQ top-5    {VECS} vec x {DIM} dims : {avg:?} avg/query (kernel={})",
        path_name()
    );

    // ── Before/after: bounded heap (k=5) vs full sort (k=N) ──────────────
    // Maturation P3: top_k usa bounded max-heap (O(N·D/64 + N log k)) em vez
    // de full sort (O(N·D/64 + N log N)). Mede os dois caminhos no mesmo index.
    let t_heap = Instant::now();
    for _ in 0..100 {
        let r = bq.top_k_f32(&query, 5);
        assert!(!r.is_empty());
    }
    let heap_avg = t_heap.elapsed() / 100;
    let t_full = Instant::now();
    for _ in 0..100 {
        let r = bq.top_k_f32(&query, VECS); // k >= len → full sort path
        assert_eq!(r.len(), VECS);
    }
    let full_avg = t_full.elapsed() / 100;
    println!("BQ top-k    heap(k=5)={heap_avg:?} vs full-sort(k=N)={full_avg:?} — bounded heap evita o O(N log N) do ranking");

    // ── Recall BQ vs FP32 honesto: dados CORRELACIONADOS + oversample ───────
    // O baseline antigo usava ruído puro (→ recall@5 = 0%): sign-BQ não separa
    // ruído uniforme, então aquilo media nada. Aqui usamos vetores com ESTRUTURA
    // (cluster center + ruído pequeno), como embeddings reais, e medimos quanto
    // do top-5 exato (cosseno FP32 sobre os f32 originais) sobrevive ao filtro
    // grosseiro BQ em função do OVERSAMPLE (candidatos = 5 × oversample).
    use std::collections::BTreeSet;
    const CLUSTERS: usize = 8;
    const PER_CLUSTER: usize = VECS / CLUSTERS;
    let mut cvectors: Vec<Vec<f32>> = Vec::with_capacity(VECS);
    let mut centers: Vec<Vec<f32>> = Vec::with_capacity(CLUSTERS);
    for c in 0..CLUSTERS {
        let mut st = (c as u64)
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            .wrapping_add(1);
        let mut center = vec![0f32; DIM];
        for x in center.iter_mut() {
            st = st.wrapping_mul(1103515245).wrapping_add(12345);
            *x = ((st >> 32) as i32 % 400) as f32 / 100.0 - 2.0;
        }
        centers.push(center);
    }
    for (c, center) in centers.iter().enumerate() {
        for i in 0..PER_CLUSTER {
            let mut v = center.clone();
            let mut st = (c * 100_003 + i) as u64;
            for x in v.iter_mut() {
                st = st.wrapping_mul(1103515245).wrapping_add(12345);
                // ruído ±0.3: membros do cluster ficam separáveis em hamming
                // (ruído minúsculo criaria bitvecs idênticos e o tie-break por
                // id excluiria o query — colisão patológica, não representativa)
                *x += ((st >> 32) as i32 % 600) as f32 / 1000.0 - 0.3;
            }
            cvectors.push(v);
        }
    }
    let mut bqc = BqFlatIndex::new();
    for (i, v) in cvectors.iter().enumerate() {
        bqc.insert_f32(i as u64, v);
    }
    let cosine = |a: &[f32], b: &[f32]| -> f64 {
        let mut dot = 0.0f64;
        let mut na = 0.0f64;
        let mut nb = 0.0f64;
        for d in 0..DIM {
            dot += a[d] as f64 * b[d] as f64;
            na += a[d] as f64 * a[d] as f64;
            nb += b[d] as f64 * b[d] as f64;
        }
        1.0 - dot / (na * nb).sqrt().max(1e-12)
    };
    let queries: Vec<usize> = (0..VECS).step_by(VECS / 40).collect();
    // top-5 exato por cosseno FP32 para cada query
    let exact: Vec<Vec<u64>> = queries
        .iter()
        .map(|&q| {
            let mut scored: Vec<(u64, f64)> = cvectors
                .iter()
                .enumerate()
                .map(|(i, v)| (i as u64, cosine(&cvectors[q], v)))
                .collect();
            scored.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap());
            scored.iter().take(5).map(|(id, _)| *id).collect()
        })
        .collect();
    for ov in [1usize, 2, 4, 8, 16] {
        let mut hit = 0usize;
        for (i, &q) in queries.iter().enumerate() {
            let cand: BTreeSet<u64> = bqc
                .top_k_f32(&cvectors[q], 5 * ov)
                .into_iter()
                .map(|(id, _)| id)
                .collect();
            hit += exact[i].iter().filter(|id| cand.contains(id)).count();
        }
        let total = queries.len() * 5;
        println!(
            "recall@5    BQ coarse (correlated 1024-dim): oversample={ov:<2} {:.0}% ({hit}/{total}; rescore FP32 re-ordena os candidatos)",
            hit as f64 * 100.0 / total as f64
        );
    }
    // ── ADC-lite v1.1.16: dual-path (legado ∪ query − média do corpus) ──────
    // Mesma harness, mesmos queries: a união dos dois top-(5×ov) deve conter
    // ≥ membros do top-5 exato que o path legado sozinho (nunca menos —
    // a união é um superconjunto; o rescore FP32 decide o ranking final).
    let mut cmean = vec![0f64; DIM];
    for v in cvectors.iter() {
        for (d, x) in v.iter().enumerate() {
            cmean[d] += *x as f64;
        }
    }
    let cmean: Vec<f32> = cmean.iter().map(|s| (s / VECS as f64) as f32).collect();
    for ov in [1usize, 2, 4, 8, 16] {
        let mut hit = 0usize;
        for (i, &q) in queries.iter().enumerate() {
            let mut cand: BTreeSet<u64> = bqc
                .top_k_f32(&cvectors[q], 5 * ov)
                .into_iter()
                .map(|(id, _)| id)
                .collect();
            cand.extend(
                bqc.top_k_f32_minus_mean(&cvectors[q], &cmean, 5 * ov)
                    .into_iter()
                    .map(|(id, _)| id),
            );
            hit += exact[i].iter().filter(|id| cand.contains(id)).count();
        }
        let total = queries.len() * 5;
        println!(
            "recall@5    BQ dual ADC-lite (correlated 1024-dim): oversample={ov:<2} {:.0}% ({hit}/{total}; uniao legado ∪ sign(q-mean))",
            hit as f64 * 100.0 / total as f64
        );
    }

    // ── Recall ADAPTATIVO (v1.1.22, item 8): esforço por ambiguidade ────────
    // Mesma política do core, simulada no mesmo harness (mesmos queries, mesmos
    // dados): degraus 1→4→8→16; em cada degrau pede `k+1` = 6 candidatos e para
    // quando o 6º está a MAIS de `SCORE_TIE_MARGIN` do 5º (50 u32 = 0.005 de
    // cosseno) — ou quando o corpus acaba (`pool < orçamento`). O que interessa
    // medir: o recall@5 do orçamento grande a um custo próximo do pequeno.
    //
    // Política do core simulada em DOIS regimes, porque o custo médio depende
    // inteiramente de sair cedo: (a) corpus CORRELACIONADO (clusters densos ⇒ a
    // fronteira é quase sempre ambígua ⇒ a escada vai até o teto) e (b) corpus
    // ESPALHADO (fronteira decidida já no 1×). Reporta recall@5, histograma de
    // degraus e candidatos/query — o número que paga a conta.
    #[allow(clippy::too_many_arguments)]
    fn adaptive_probe(
        vecs: &[Vec<f32>],
        queries: &[usize],
        k: usize,
        steps: &[usize],
        margin: f64,
    ) -> (usize, Vec<usize>, f64) {
        let dim = vecs[0].len();
        let dist = |a: &[f32], b: &[f32]| -> f64 {
            let (mut dot, mut na, mut nb) = (0.0f64, 0.0f64, 0.0f64);
            for d in 0..dim {
                dot += a[d] as f64 * b[d] as f64;
                na += a[d] as f64 * a[d] as f64;
                nb += b[d] as f64 * b[d] as f64;
            }
            1.0 - dot / (na * nb).sqrt().max(1e-12)
        };
        let mut bq = BqFlatIndex::new();
        for (i, v) in vecs.iter().enumerate() {
            bq.insert_f32(i as u64, v);
        }
        let mut sum = vec![0f64; dim];
        for v in vecs.iter() {
            for (d, x) in v.iter().enumerate() {
                sum[d] += *x as f64;
            }
        }
        let mean: Vec<f32> = sum.iter().map(|s| (s / vecs.len() as f64) as f32).collect();
        let sentinel = k + 1;
        let mut hits = 0usize;
        let mut used = vec![0usize; steps.len()];
        let mut cand_total = 0usize;
        for &q in queries.iter() {
            let mut exact: Vec<(f64, u64)> = vecs
                .iter()
                .enumerate()
                .map(|(i, v)| (dist(&vecs[q], v), i as u64))
                .collect();
            exact.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap().then(a.1.cmp(&b.1)));
            let golden: BTreeSet<u64> = exact.iter().take(k).map(|(_, id)| *id).collect();
            let mut chosen: BTreeSet<u64> = BTreeSet::new();
            for (si, ov) in steps.iter().enumerate() {
                let mut pool: BTreeSet<u64> = bq
                    .top_k_f32(&vecs[q], sentinel * ov)
                    .into_iter()
                    .map(|(id, _)| id)
                    .collect();
                pool.extend(
                    bq.top_k_f32_minus_mean(&vecs[q], &mean, sentinel * ov)
                        .into_iter()
                        .map(|(id, _)| id),
                );
                cand_total += pool.len();
                let mut ranked: Vec<(f64, u64)> = pool
                    .iter()
                    .map(|id| (dist(&vecs[q], &vecs[*id as usize]), *id))
                    .collect();
                ranked.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap().then(a.1.cmp(&b.1)));
                let decisive = match (ranked.get(k - 1), ranked.get(k)) {
                    (Some(a), Some(b)) => (a.0 - b.0).abs() > margin,
                    // não encheu o sentinela: decisivo só se o corpus acabou
                    _ => pool.len() < sentinel * ov,
                };
                chosen = ranked.iter().take(k).map(|(_, id)| *id).collect();
                used[si] += 1;
                if decisive || si + 1 == steps.len() {
                    break;
                }
            }
            hits += golden.iter().filter(|id| chosen.contains(id)).count();
        }
        (hits, used, cand_total as f64 / queries.len() as f64)
    }
    {
        const STEPS: [usize; 4] = [1, 4, 8, 16];
        const MARGIN: f64 = 0.005; // SCORE_TIE_MARGIN (50 u32) na escala 0..1
        let total = queries.len() * 5;
        let (hit, used, cost) = adaptive_probe(&cvectors, &queries, 5, &STEPS, MARGIN);
        println!(
            "recall@5    BQ ADAPTATIVO (item 8) clusters densos: {:.0}% ({hit}/{total}); degraus (1/4/8/16) = {used:?}; candidatos/query = {cost:.1} (single 16× ≈ 160)",
            hit as f64 * 100.0 / total as f64
        );
        // Corpus ESPALHADO (ruído uniforme): a fronteira do top-5 já é decidida
        // pelo CONTEÚDO no degrau mais barato. Aqui a medida que importa é o
        // CUSTO da política (a qualidade do BQ nesse dado é outra história).
        let mut svectors: Vec<Vec<f32>> = Vec::with_capacity(VECS);
        let mut st = 0x1234_5678_9abc_def0u64;
        for _ in 0..VECS {
            let mut v = vec![0f32; DIM];
            for x in v.iter_mut() {
                st = st.wrapping_mul(1103515245).wrapping_add(12345);
                *x = ((st >> 32) as i32 % 400) as f32 / 100.0 - 2.0;
            }
            svectors.push(v);
        }
        let (sh, sused, scost) = adaptive_probe(&svectors, &queries, 5, &STEPS, MARGIN);
        println!(
            "recall@5    BQ ADAPTATIVO (item 8) corpus espalhado: {:.0}% ({sh}/{total}); degraus (1/4/8/16) = {sused:?}; candidatos/query = {scost:.1} (single 1× ≈ 12)",
            sh as f64 * 100.0 / total as f64
        );
    }

    // ── CRC32: throughput (custo de todo put + recovery de storage) ─────────
    let buf: Vec<u8> = (0..1024 * 1024).map(|i| (i % 251) as u8).collect();
    let t_crc = Instant::now();
    let mut acc = 0u32;
    for _ in 0..100 {
        acc ^= crc32(&buf);
    }
    let per = t_crc.elapsed() / 100;
    println!(
        "crc32   1MiB x100       : {per:?} avg  {:.0} MiB/s (acc={acc:08x})",
        1.0 / per.as_secs_f64()
    );

    // ── TickvFile: open fast-mount (ckpt TKCK) vs full-scan — sob CHURN ────
    // Cenário onde o ckpt compensa: 20k puts + 15k deletes (tombstones) →
    // volume com 35k records, live set de 5k. O ckpt indexa só os vivos; o
    // fast-mount não re-processa os 15k tombstones (o full-scan faz).
    const TV_N: usize = 20_000;
    let tv_path = std::env::temp_dir().join("neural_sgdb_bench_tickv.db");
    let _ = std::fs::remove_file(&tv_path);
    {
        let mut tv = TickvFile::open(&tv_path).unwrap();
        for i in 0..TV_N {
            tv.put(format!("md/L2/{i:06}").as_bytes(), b"payload")
                .unwrap();
            if i % 4 != 0 {
                tv.delete(format!("md/L2/{i:06}").as_bytes()).unwrap(); // 15k tombstones
            }
        }
        tv.checkpoint().unwrap(); // ckpt indexa apenas os 5k vivos
    }
    let _ = TickvFile::open(&tv_path).unwrap(); // warm
    let t0 = Instant::now();
    drop(TickvFile::open(&tv_path).unwrap());
    let fast_mount = t0.elapsed();
    // torna o ckpt stale (append pós-ckpt) → open cai em scan completo
    {
        let mut tv = TickvFile::open(&tv_path).unwrap();
        tv.put(b"stale/marker", b"1").unwrap();
    }
    let t0 = Instant::now();
    drop(TickvFile::open(&tv_path).unwrap());
    let full_scan = t0.elapsed();
    let _ = std::fs::remove_file(&tv_path);
    println!(
        "tickv open (churn: 35k recs, 5k live) : fast-mount(ckpt)={fast_mount:?}  full-scan(stale)={full_scan:?}  ({:.1}x)",
        full_scan.as_secs_f64() / fast_mount.as_secs_f64().max(1e-9)
    );

    // ── End-to-end Sgdb (demo do uso real) ─────────────────────────────────
    let mut db = Sgdb::open(InMemory::new()).unwrap();
    let t0 = Instant::now();
    for i in 0..1000 {
        db.remember_exchange(&format!("user msg {i}"), &format!("ai resp {i}"))
            .unwrap();
    }
    let e2e = t0.elapsed();
    println!("Sgdb 1k exchanges: {e2e:?} total");

    // ── Custo de `open` em disco (v1.1.21, contrato ADR-0009 §4) ────────────
    //
    // O gargalo do cold start do agente. `open_rebuild_ms_last` vem do PRÓPRIO
    // core (métrica nova), não de um cronômetro externo replicando a fase: é
    // exatamente o número que o host lê para decidir se vale persistir um
    // snapshot de índice (ADR-0009 §3, hoje gated nestes dados).
    println!("\n  Custo de open (cold start, FileStorage) — total vs rebuild de indices");
    for n in [100usize, 400, 1600, 6400] {
        let dir = std::env::temp_dir().join("neural_sgdb_bench_open");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("mem.db");
        {
            let mut db = Sgdb::open(FileStorage::open(&path).unwrap()).unwrap();
            // `remember_semantic` e o caso do agente: grava L4 (entra no BQ)
            // + companion L2 (entra no lexical) — 2 docs por write. Chave de
            // largura FIXA (a ART nao suporta prefix-key) e embedding
            // deterministico (mesma dim: a era e definida no primeiro write).
            for i in 0..n {
                let emb = [
                    ((i % 7) as f32) / 7.0 - 0.5,
                    ((i % 11) as f32) / 11.0 - 0.5,
                    ((i % 13) as f32) / 13.0 - 0.5,
                    ((i % 17) as f32) / 17.0 - 0.5,
                ];
                db.remember_semantic(&format!("oc/{i:05}"), "corpo do doc de custo", &emb)
                    .unwrap();
            }
            db.checkpoint().unwrap();
        }
        let t0 = Instant::now();
        let mut db = Sgdb::open(FileStorage::open(&path).unwrap()).unwrap();
        let total = t0.elapsed();
        let rebuild_ms = db.metrics().value("open_rebuild_ms_last");
        let docs = db.health().doc_count;
        let total_ms = total.as_secs_f64() * 1000.0;
        println!(
            "open N={n:<5} docs={docs:<5} total={total_ms:>8.2}ms rebuild={rebuild_ms:>5}ms ({}% do total; {:.1} us/doc)",
            if total_ms > 0.0 {
                (100.0 * rebuild_ms as f64 / total_ms).round() as u64
            } else {
                0
            },
            total.as_micros() as f64 / n.max(1) as f64
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    println!("\nBench completo. Kernel SIMD: {}", path_name());
    println!("Metodologia, ambiente e números reproduzidos: BENCHMARKS.md (os valores aqui dependem do hardware local).");
}
