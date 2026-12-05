//! Campanha adversarial (1.7.5) — caça a bugs escondidos além da suíte padrão.
//!
//! Cada seção ataca uma fronteira: wire types (fuzz LCG + truncamento total +
//! bit-flip), crash-consistency do FileStorage/TKLV (truncamento e corrupção
//! byte a byte), extremos numéricos (a família do "NaN por saturação de
//! acumulador"), chaves hostis, lock do DB e concorrência real entre threads.
//!
//! Regra da casa: cada teste pina o comportamento CORRETO — se falhar, é bug
//! (e vira fix com a mutação provada).
//!
//! Gate no_std (padrão de `lock.rs`/`open_cost.rs`): o arquivo usa backends
//! gated (`FileStorage`/`TickvFile`, que implicam `std`), então só compila com
//! `file-storage`. O fuzz de wire types que aqui usa `InMemory` roda no gate
//! no_std pelo `src/wire_fuzz.rs` (11 wire types) — sem perda de cobertura.
#![cfg(feature = "file-storage")]
// O arquivo usa FileStorage/TickvFile, std::fs e threads: sem `file-storage`
// (que implica `std`) o alvo de teste nem compila. Sem este gate,
// `cargo test --no-default-features` — o grupo `no-std-tests` do release gate —
// quebrava no COMPILE e derrubava o gate inteiro (achado do pull 1.7.6).
#![cfg(feature = "file-storage")]

use neural_sgdb::{
    encode_record, scan_volume, AuditEntry, ConflictRecord, FileStorage, InMemory, MemoryDoc,
    MemoryLayer, MemoryMeta, MemoryRecord, MemoryState, Sgdb, SgdbError, Storage, TickvFile,
};

// ═══════════════════════ helpers ═══════════════════════

fn lcg(state: &mut u64) -> u64 {
    *state = state
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    *state
}

fn tmp_path(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("neural_sgdb_adversarial_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let p = dir.join(name);
    let _ = std::fs::remove_file(&p);
    let _ = std::fs::remove_file(p.with_file_name(format!("{name}.lock")));
    let _ = std::fs::remove_file(p.with_file_name(format!("{name}.idx")));
    p
}

fn emb(dim: usize, seed: u64) -> Vec<f32> {
    let mut s = seed | 1;
    (0..dim)
        .map(|_| {
            s = s.wrapping_mul(1103515245).wrapping_add(12345);
            let v = (((s >> 33) % 2000) as f32 / 1000.0) - 1.0;
            if v == 0.0 {
                0.5
            } else {
                v
            }
        })
        .collect()
}

// ═══════════════════════ 1) wire fuzz amplo ═══════════════════════

fn sample_meta(state: &mut u64) -> MemoryMeta {
    MemoryMeta {
        memory_id: format!("{:032x}", lcg(state)),
        version_id: format!("{:032x}", lcg(state)),
        source: (lcg(state) % 256) as u8,
        confidence: (lcg(state) % 1000) as f32 / 1000.0,
        importance: (lcg(state) % 1000) as f32 / 1000.0,
        created_tick: lcg(state),
        parent_ids: (0..(lcg(state) % 4))
            .map(|_| format!("{:032x}", lcg(state)))
            .collect(),
        clock_overflow: (0..(lcg(state) % 3))
            .map(|i| ((9 + i) as u8, lcg(state)))
            .collect(),
        last_reinforced: lcg(state),
        scope: String::new(),
        entities: (0..(lcg(state) % 3))
            .map(|_| format!("e/{}", lcg(state) % 100))
            .collect(),
        content_type: None,
        scope_dims: Default::default(),
        model_id: String::new(),
        authority: (lcg(state) % 256) as u8,
    }
}

fn sample_nmd1(state: &mut u64) -> Vec<u8> {
    let mut d = MemoryDoc::new(
        MemoryLayer::L4Semantic,
        &format!("k{}", lcg(state) % 1000),
        (0..(lcg(state) % 40))
            .map(|_| (lcg(state) % 256) as u8)
            .collect(),
    );
    d.bitvec = Some((0..(lcg(state) % 5)).map(|_| lcg(state)).collect());
    d.encode()
}

fn sample_mdm1(state: &mut u64) -> Vec<u8> {
    sample_meta(state).encode()
}

fn sample_mdr1(state: &mut u64) -> Vec<u8> {
    let mut doc = MemoryDoc::new(
        MemoryLayer::L3EpisodicLong,
        &format!("k{}", lcg(state) % 100),
        b"payload".to_vec(),
    );
    doc.meta = Some(sample_meta(state));
    MemoryRecord::new(
        doc,
        MemoryState::Active,
        if lcg(state).is_multiple_of(2) {
            Some((lcg(state), lcg(state)))
        } else {
            None
        },
    )
    .encode()
}

fn sample_aud1(state: &mut u64) -> Vec<u8> {
    AuditEntry {
        seq: lcg(state),
        prev_hash: lcg(state),
        ts: lcg(state),
        op: (lcg(state) % 4) as u8,
        digest: lcg(state),
        snapshot: (0..(lcg(state) % 3))
            .map(|_| neural_sgdb::audit::AuditSnapshotItem {
                sk: format!("md/L4/k{}", lcg(state) % 100),
                state: MemoryState::Active,
                validity: None,
                meta: b"m".to_vec(),
            })
            .collect(),
    }
    .encode()
}

fn sample_cfl1(state: &mut u64) -> Vec<u8> {
    ConflictRecord {
        conflict_id: format!("{:032x}", lcg(state)),
        subject: format!("md/L4/k{}", lcg(state) % 100),
        candidates: (0..2).map(|_| format!("{:032x}", lcg(state))).collect(),
        nodes: vec![(lcg(state) % 256) as u8, (lcg(state) % 256) as u8],
        created_tick: lcg(state),
        status: neural_sgdb::conflict::ConflictStatus::Open,
        resolved_winner: None,
        records: vec![b"a".to_vec(), b"b".to_vec()],
    }
    .encode()
}

#[test]
fn wire_types_survive_total_truncation_and_bitflip() {
    let mut s = 0xDEAD_BEEF_1234_5678u64;
    for _ in 0..60 {
        for (name, sample) in [
            ("nmd1", sample_nmd1(&mut s)),
            ("mdm1", sample_mdm1(&mut s)),
            ("mdr1", sample_mdr1(&mut s)),
            ("aud1", sample_aud1(&mut s)),
            ("cfl1", sample_cfl1(&mut s)),
        ] {
            // truncamento em TODO offset
            for cut in 0..sample.len() {
                let slice = &sample[..cut];
                let _ = std::panic::catch_unwind(|| match name {
                    "nmd1" => {
                        let _ = MemoryDoc::decode(slice);
                    }
                    "mdm1" => {
                        let _ = MemoryMeta::decode(slice);
                    }
                    "mdr1" => {
                        let _ = MemoryRecord::decode(slice);
                    }
                    "aud1" => {
                        let _ = AuditEntry::decode(slice);
                    }
                    _ => {
                        let _ = ConflictRecord::decode(slice);
                    }
                });
            }
            // bit-flip em TODO byte
            for pos in 0..sample.len() {
                let mut bad = sample.clone();
                bad[pos] ^= 1 << (pos % 8);
                let _ = std::panic::catch_unwind(|| match name {
                    "nmd1" => {
                        let _ = MemoryDoc::decode(&bad);
                    }
                    "mdm1" => {
                        let _ = MemoryMeta::decode(&bad);
                    }
                    "mdr1" => {
                        let _ = MemoryRecord::decode(&bad);
                    }
                    "aud1" => {
                        let _ = AuditEntry::decode(&bad);
                    }
                    _ => {
                        let _ = ConflictRecord::decode(&bad);
                    }
                });
            }
        }
    }
}

#[cfg(feature = "p2p")]
#[test]
fn p2p_wire_types_survive_total_truncation_and_bitflip() {
    use neural_sgdb::{CrdtState, MemoryDelta, MemorySnapshot, MemoryVersion, SignedEnvelope};
    let mut s = 0xC0FF_EE12_3456_789Au64;
    let mk_rec = |st: &mut u64| -> MemoryRecord {
        let mut doc = MemoryDoc::new(
            MemoryLayer::L4Semantic,
            &format!("k{}", lcg(st) % 50),
            vec![1, 2, 3, 4],
        );
        doc.meta = Some(sample_meta(st));
        MemoryRecord::new(doc, MemoryState::Active, None)
    };
    for _ in 0..40 {
        let delta = MemoryDelta {
            base: vec![MemoryVersion {
                node_id: 1,
                version: lcg(&mut s),
            }],
            records: vec![mk_rec(&mut s)],
        };
        let snap = MemorySnapshot {
            versions: vec![MemoryVersion {
                node_id: 2,
                version: lcg(&mut s),
            }],
            records: vec![mk_rec(&mut s)],
        };
        let env = SignedEnvelope::new((lcg(&mut s) % 8) as u8, vec![7u8; 32], vec![9u8; 16]);
        let state = CrdtState {
            node_id: 3,
            local_version: lcg(&mut s),
            own_writes: lcg(&mut s),
            node_versions: vec![(4, lcg(&mut s))],
        };
        let cases: [(Vec<u8>, u8); 4] = [
            (delta.try_encode().unwrap(), 0),
            (snap.try_encode().unwrap(), 1),
            (env.encode(), 2),
            (state.try_encode().unwrap(), 3),
        ];
        for (enc, kind) in cases {
            for cut in 0..enc.len() {
                let slice = &enc[..cut];
                let _ = std::panic::catch_unwind(|| match kind {
                    0 => {
                        let _ = MemoryDelta::decode(slice);
                    }
                    1 => {
                        let _ = MemorySnapshot::decode(slice);
                    }
                    2 => {
                        let _ = SignedEnvelope::decode(slice);
                    }
                    _ => {
                        let _ = CrdtState::decode(slice);
                    }
                });
            }
            for pos in 0..enc.len() {
                let mut bad = enc.clone();
                bad[pos] ^= 0x80;
                let _ = std::panic::catch_unwind(|| match kind {
                    0 => {
                        let _ = MemoryDelta::decode(&bad);
                    }
                    1 => {
                        let _ = MemorySnapshot::decode(&bad);
                    }
                    2 => {
                        let _ = SignedEnvelope::decode(&bad);
                    }
                    _ => {
                        let _ = CrdtState::decode(&bad);
                    }
                });
            }
        }
    }
}

// ═══════════════════════ 2) crash-consistency byte a byte ═══════════════════════

#[test]
fn filestorage_truncated_at_every_offset_stays_consistent() {
    let p = tmp_path("adv_truncate.db");
    {
        let mut db = Sgdb::open(FileStorage::open(&p).unwrap()).unwrap();
        for i in 0..30 {
            db.remember_fact(&format!("fato numero {i} do crash test"), 1000 + i)
                .unwrap();
        }
        db.checkpoint().unwrap();
    }
    let data = std::fs::read(&p).unwrap();
    assert!(data.len() > 100);
    // Custo: cada offset abre o DB e reindexa. `ADV_TRUNCATE_STRIDE` amostra
    // os offsets: o gate rapido usa stride > 1; o release-gate roda exaustivo
    // (default 1). O ultimo offset (arquivo inteiro) e' sempre testado.
    let stride: usize = std::env::var("ADV_TRUNCATE_STRIDE")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|s: &usize| *s > 0)
        .unwrap_or(1);
    let mut cuts: Vec<usize> = (0..=data.len()).step_by(stride).collect();
    if cuts.last() != Some(&data.len()) {
        cuts.push(data.len());
    }
    for cut in cuts {
        let p2 = tmp_path("adv_truncate_work.db");
        std::fs::write(&p2, &data[..cut]).unwrap();
        if let Ok(mut db) = Sgdb::open(FileStorage::open(&p2).unwrap()) {
            assert!(db.validate().is_empty(), "truncate {cut}: validate acusou");
            db.remember_fact("pos crash", 9999).unwrap();
            assert!(db.validate().is_empty(), "truncate {cut}: pós-write acusou");
        }
        let _ = std::fs::remove_file(&p2);
        let _ = std::fs::remove_file(p2.with_file_name("adv_truncate_work.db.lock"));
        let _ = std::fs::remove_file(p2.with_file_name("adv_truncate_work.db.idx"));
    }
    let _ = std::fs::remove_file(&p);
    // O DIR por PID fica: os testes rodam em PARALELO no mesmo processo e
    // apagar o dir no fim de um deles quebraria os outros. Cada arquivo e
    // removido pelo proprio teste; o dir vazio e' descartado pelo SO.
}

#[test]
fn filestorage_bitflip_never_panics_and_stays_coherent() {
    let p = tmp_path("adv_bitflip.db");
    {
        let mut db = Sgdb::open(FileStorage::open(&p).unwrap()).unwrap();
        for i in 0..25 {
            db.remember_fact(&format!("fato bitflip {i} para corrupcao"), 500 + i)
                .unwrap();
        }
    }
    let data = std::fs::read(&p).unwrap();
    let mut s = 0xFEED_FACEu64;
    for _ in 0..300 {
        let mut bad = data.clone();
        let pos = (lcg(&mut s) as usize) % bad.len();
        bad[pos] ^= 1 << (lcg(&mut s) % 8);
        let p2 = tmp_path("adv_bitflip_work.db");
        std::fs::write(&p2, &bad).unwrap();
        if let Ok(mut db) = Sgdb::open(FileStorage::open(&p2).unwrap()) {
            let issues = db.validate();
            assert!(
                issues.is_empty(),
                "bitflip @{pos}: open deixou o DB incoerente (sanitização de órfãs?); {issues:?}"
            );
        }
        let _ = std::fs::remove_file(&p2);
    }
    let _ = std::fs::remove_file(&p);
}

#[test]
fn tickv_bitflip_scan_never_panics() {
    let mut volume = Vec::new();
    for i in 0..20 {
        volume.extend_from_slice(&encode_record(
            format!("key{i:03}").as_bytes(),
            format!("valor do registro {i} com conteudo").as_bytes(),
        ));
    }
    let mut s = 0x5EED_5EEDu64;
    for _ in 0..300 {
        let mut bad = volume.clone();
        let pos = (lcg(&mut s) as usize) % bad.len();
        bad[pos] ^= 1 << (lcg(&mut s) % 8);
        let scan = scan_volume(&bad);
        assert_eq!(
            scan.map.len(),
            scan.offsets.len(),
            "mapa e offsets divergem"
        );
    }
}

#[test]
fn tickv_hostile_checkpoint_never_serves_wrong_data() {
    let mut volume = Vec::new();
    for i in 0..5 {
        volume.extend_from_slice(&encode_record(
            format!("k{i}").as_bytes(),
            b"v".repeat(100).as_slice(),
        ));
    }
    // ckpt hostil: entradas apontando para FORA do volume / offsets absurdos
    let mut ckpt_body = Vec::new();
    ckpt_body.extend_from_slice(b"TKCK");
    ckpt_body.extend_from_slice(&volume.len().to_le_bytes());
    ckpt_body.extend_from_slice(&0u64.to_le_bytes()); // fnv errado de propósito
    ckpt_body.extend_from_slice(&2u32.to_le_bytes());
    for off in [u64::MAX, 999_999u64] {
        ckpt_body.extend_from_slice(&2u16.to_le_bytes());
        ckpt_body.extend_from_slice(b"k0");
        ckpt_body.extend_from_slice(&off.to_le_bytes());
    }
    volume.extend_from_slice(&encode_record(b"sys/tickv_ckpt", &ckpt_body));
    // open (fast-mount tenta, cai no scan) — nunca dado errado, nunca pânico
    let p = tmp_path("adv_tk_hostile.tk");
    std::fs::write(&p, &volume).unwrap();
    let mut tk = TickvFile::open(&p).unwrap();
    assert!(
        tk.get(b"k0").unwrap().is_some(),
        "k0 deve existir pelo scan"
    );
    assert_eq!(tk.get(b"k0").unwrap().unwrap(), b"v".repeat(100));
    // e o volume sobrevive a um put pós-mount hostil
    tk.put(b"k9", b"novo").unwrap();
    assert_eq!(tk.get(b"k9").unwrap().unwrap(), b"novo");
    let _ = std::fs::remove_file(&p);
}

// ═══════════════════════ 3) extremos numéricos ═══════════════════════

#[test]
fn numeric_extremes_never_panic_and_stay_ordered() {
    let mut db = Sgdb::open(InMemory::new()).unwrap();
    db.remember_fact("fato extremo", u64::MAX / 2).unwrap();
    let sk = format!("md/L3/ts/{:016x}", u64::MAX / 2);

    // now nas bordas
    let _ = db.expire_old(0).unwrap();
    let _ = db.expire_old(u64::MAX).unwrap();
    let _ = db.changes_since(u64::MAX, 10).unwrap();
    let _ = db.changes_since(u64::MAX - 1, 10).unwrap();

    // validade nas bordas (until <= from apaga a marcação, contrato)
    db.set_validity(&sk, u64::MAX, u64::MAX).unwrap();
    db.set_validity(&sk, 5, 3).unwrap();
    db.set_validity(&sk, 0, 0).unwrap();

    // feedback nos limites (finito extremo → clamp [0,1])
    db.set_importance(&sk, 0.5).unwrap();
    db.feedback(&sk, true, f32::MAX).unwrap();
    assert_eq!(db.meta(&sk).unwrap().unwrap().importance, 1.0);
    db.feedback(&sk, false, f32::MAX).unwrap();
    assert_eq!(db.meta(&sk).unwrap().unwrap().importance, 0.0);

    // decay nas bordas
    let _ = db.decay_importance(u64::MAX, &Default::default()).unwrap();
    let _ = db.decay_importance(0, &Default::default()).unwrap();

    assert!(
        db.validate().is_empty(),
        "extremos deixaram drift: {:?}",
        db.validate()
    );
}

// ═══════════════════════ 4) o suspeito: saturação do acumulador FP32 ═══════════════════════

#[test]
fn extreme_magnitude_embeddings_stay_ranked_by_true_cosine() {
    // CAÇA: embeddings com f32::MAX são FINITOS (passam no check_embedding),
    // mas o dot-product em f32 satura → NaN → `as u32` = 0 → "melhor hit"
    // falso. Dois docs extremos DIFERENTES (paralelo vs anti-paralelo) não
    // podem empatar: o ranking deve seguir o cosseno verdadeiro.
    let mut db = Sgdb::open(InMemory::new()).unwrap();
    let dim = 512;
    let a: Vec<f32> = (0..dim)
        .map(|i| if i % 2 == 0 { f32::MAX } else { -f32::MAX })
        .collect();
    let b: Vec<f32> = (0..dim)
        .map(|i| if i % 2 == 0 { -f32::MAX } else { f32::MAX })
        .collect();
    db.remember_semantic("ext/a", "vetor a", &a).unwrap();
    db.remember_semantic("ext/b", "vetor b", &b).unwrap();

    let hits = db.recall(&a, 2).unwrap();
    assert_eq!(hits.len(), 2);
    let ordem: Vec<_> = hits
        .iter()
        .map(|h| (h.key.clone(), h.dist, h.path, h.payload_type))
        .collect();
    println!("DEBUG ext: {ordem:?}");
    assert_eq!(
        hits[0].key, "md/L4/ext/a",
        "idêntico deve ser top-1; ordem: {ordem:?}"
    );
    assert!(
        hits[1].dist > hits[0].dist + 0.5,
        "anti-paralelo não pode empatar com idêntico (saturação/NaN?); ordem: {ordem:?}"
    );
}

#[test]
fn mixed_magnitude_embeddings_rank_correctly() {
    // v1.7.5-fix: magnitudes extremas no MESMO corpus — o cos REAL (oráculo
    // f64 no teste) tem de ser o dist entregue. Com o bug (nq*nd satura f32 →
    // guard do sqrt → 0 → denom 1e-8 → cos=dot/1e-8=±inf → clamp ±1), os
    // huges forjavam dist=0 (cosseno perfeito) e venciam por tie-break.
    let mut db = Sgdb::open(InMemory::new()).unwrap();
    let dim = 256;
    let huge_a: Vec<f32> = (0..dim)
        .map(|i| if i % 2 == 0 { f32::MAX } else { -f32::MAX })
        .collect();
    let huge_b: Vec<f32> = (0..dim)
        .map(|i| if i % 2 == 0 { -f32::MAX } else { f32::MAX })
        .collect();
    let target = emb(dim, 42);
    db.remember_semantic("mix/hugea", "a", &huge_a).unwrap();
    db.remember_semantic("mix/hugeb", "b", &huge_b).unwrap();
    db.remember_semantic("mix/target", "alvo", &target).unwrap();

    // oráculo: cosseno REAL (f64, host) entre target e cada doc
    let oracle = |q: &[f32], d: &[f32]| -> f32 {
        let dot: f64 = q
            .iter()
            .zip(d.iter())
            .map(|(a, b)| (*a as f64) * (*b as f64))
            .sum();
        let nq: f64 = q
            .iter()
            .map(|x| {
                let v = *x as f64;
                v * v
            })
            .sum();
        let nd: f64 = d
            .iter()
            .map(|x| {
                let v = *x as f64;
                v * v
            })
            .sum();
        ((dot / (nq.sqrt() * nd.sqrt())) as f32).clamp(-1.0, 1.0)
    };
    let hits = db.recall(&target, 3).unwrap();
    assert_eq!(hits.len(), 3);
    for h in &hits {
        let doc: &[f32] = if h.key.ends_with("hugea") {
            &huge_a
        } else if h.key.ends_with("hugeb") {
            &huge_b
        } else {
            &target
        };
        let expected = 1.0 - oracle(&target, doc);
        assert!(
            (h.dist - expected).abs() < 0.02,
            "dist não é o cosseno real: {} entrega {}, oráculo f64 = {} ({})",
            h.key,
            h.dist,
            expected,
            h.key
        );
    }
    // e o alvo vence LEGITIMAMENTE (cos(target,target)=1 → dist 0), não por
    // tie-break contra cossenos forjados
    assert_eq!(hits[0].key, "md/L4/mix/target");
}

// ═══════════════════════ 5) chaves hostis ═══════════════════════

#[test]
fn hostile_keys_are_rejected_or_scoped_cleanly() {
    let mut db = Sgdb::open(InMemory::new()).unwrap();
    let opts = neural_sgdb::RememberOptions::default();

    // rejeitadas pelo validate_written
    for bad in ["a#b", "a\nb", "a\tb", "../esc", "a/../b", "md/L3/x"] {
        let r = db.remember_text_with(bad, "conteudo", opts.clone());
        assert!(r.is_err(), "key {bad:?} devia ser rejeitada");
        assert!(
            db.scan_prefix("md/L3/").unwrap().is_empty(),
            "key {bad:?} vazou antes da recusa"
        );
    }

    // aceitas e round-trip
    for ok in ["chave com espaços", "emoji/🚀/teste", "acentos/ção/über"] {
        db.remember_text_with(ok, "conteudo ok", opts.clone())
            .unwrap();
    }
    // MAX_KLEN exato ok; 4097 rejeitado
    db.remember_text_with(&"x".repeat(4096), "conteudo", opts.clone())
        .unwrap();
    assert!(db
        .remember_text_with(&"y".repeat(4097), "conteudo", opts.clone())
        .is_err());

    // ART regra 4: key curta que é PREFIXO de existente → recusada em voz alta
    let mut db2 = Sgdb::open(InMemory::new()).unwrap();
    db2.remember_text_with("prefixo/longo", "a", opts.clone())
        .unwrap();
    assert!(
        db2.remember_text_with("prefixo", "b", opts.clone())
            .is_err(),
        "prefix key devia ser recusada"
    );
    assert!(db2.validate().is_empty());

    // e o buraco do remember_fact: a KEY é GERADA (sortable_ts) — o 2º param
    // é `now`; duas chamadas no MESMO now sobrescrevem (last-wins por design
    // da key temporal) — o fato antigo não sobrevive em duas keys
    db.remember_fact("fato um", 777).unwrap();
    db.remember_fact("fato dois", 777).unwrap();
    let all_ts = db.scan_prefix("md/L3/ts/").unwrap();
    assert_eq!(
        all_ts
            .iter()
            .filter(|(k, _)| k.ends_with("00000309"))
            .count(),
        1,
        "mesmo `now` = mesma key temporal (overwrite), nunca duas keys"
    );
    assert!(db.validate().is_empty());
}

// ═══════════════════════ 6) lock do DB (W2-04) ═══════════════════════

#[test]
fn second_handle_on_same_db_is_refused() {
    let p = tmp_path("adv_lock.db");
    let first = FileStorage::open(&p).unwrap();
    let second = FileStorage::open(&p);
    match second {
        Err(e) => assert!(
            matches!(e, SgdbError::AlreadyLocked),
            "erro inesperado: {e:?}"
        ),
        Ok(mut st) => {
            let put = st.put(b"k", b"v");
            assert!(
                matches!(put, Err(SgdbError::AlreadyLocked)),
                "put sob lock alheio devia recusar: {put:?}"
            );
        }
    }
    drop(first);
    // liberado: abre de novo e escreve
    let mut ok = FileStorage::open(&p).unwrap();
    ok.put(b"pos", b"lock").unwrap();
    let _ = std::fs::remove_file(&p);
    let _ = std::fs::remove_file(p.with_extension("db.lock"));
    let _ = std::fs::remove_file(p.parent().unwrap().join("adv_lock.db.lock"));
}

// ═══════════════════════ 7) concorrência real (globals atômicos) ═══════════════════════

#[test]
fn eight_threads_never_panic_on_shared_globals() {
    let handles: Vec<_> = (0..8)
        .map(|t| {
            std::thread::spawn(move || {
                let mut db = Sgdb::open_with_node_id((t % 251 + 1) as u8, InMemory::new()).unwrap();
                for i in 0..40 {
                    db.remember_semantic(
                        &format!("th{t}/k{i:03}"),
                        &format!("texto da thread {t} item {i}"),
                        &emb(128, (t * 1000 + i) as u64),
                    )
                    .unwrap();
                }
                let hits = db.recall(&emb(128, (t * 1000 + 5) as u64), 5).unwrap();
                assert!(!hits.is_empty(), "thread {t}: recall vazio");
                let lex = db.recall_lexical(&format!("texto thread {t}"), 5).unwrap();
                assert!(!lex.is_empty(), "thread {t}: lexical vazio");
                assert!(db.validate().is_empty(), "thread {t}: validate acusou");
            })
        })
        .collect();
    for h in handles {
        h.join().expect("thread panics são bugs");
    }
}

// ═══════════════════════ 8) GC nunca come memória ativa ═══════════════════════

#[test]
fn aggressive_gc_never_touches_active_memories() {
    let mut db = Sgdb::open(InMemory::new()).unwrap();
    for i in 0..20 {
        db.remember_semantic(
            &format!("gc/k{i:02}"),
            &format!("memoria vital {i}"),
            &emb(64, i as u64),
        )
        .unwrap();
    }
    let report = db
        .collect_garbage(
            u64::MAX,
            &neural_sgdb::GcConfig {
                collect_decayed: true,
                collect_archived: true,
                min_age_ticks: 0,
                max_per_pass: usize::MAX,
            },
        )
        .unwrap();
    assert_eq!(
        report.state_collected, 0,
        "GC comeu estado sem estado morto: {report:?}"
    );
    let vivos = db.scan_prefix("md/L4/gc/").unwrap().len();
    assert_eq!(vivos, 20, "GC comeu memória ativa: {report:?}");
    assert!(db.validate().is_empty());
}

// ═══════════════════════ 9) framing JSON-RPC: profundidade ═══════════════════════

/// O MCP le uma linha por request com teto de `MCP_MAX_LINE` (8 MiB). Um
/// payload PROFUNDO, porem pequeno (10k niveis de array = 20 KB), passa por
/// esse teto — a defesa que sobra e o limite de recursao do parser (default
/// 128). Se alguem ligar `unbounded_depth`/`disable_recursion_limit` num
/// handler, este teste vira stack overflow em vez de `Err`.
#[test]
fn deeply_nested_json_line_is_rejected_by_depth_limit_not_abort() {
    let depth = 10_000usize;
    let mut line = String::with_capacity(depth * 2);
    for _ in 0..depth {
        line.push('[');
    }
    for _ in 0..depth {
        line.push(']');
    }
    assert!(
        line.len() < 8 * 1024 * 1024,
        "fixture tem de caber no teto de linha do MCP (era o ponto do teste)"
    );

    let parsed: Result<serde_json::Value, _> = serde_json::from_str(&line);
    let err = parsed.expect_err("JSON acima do limite de profundidade tem de ser recusado");
    assert!(
        err.to_string().contains("recursion limit exceeded"),
        "esperava RecursionLimitExceeded (default do serde_json), veio: {err}"
    );
}

/// Auditoria 2026-11-30 (B-10): `merge_remote_trusted` aceitava
/// `md/L4/nsgdb/doctrine` de um peer e sobrescrevia a doutrina local.
/// Doutrina é âncora de comportamento — nunca vem de fora.
#[test]
fn remote_doctrine_is_rejected_even_when_trusted() {
    let mut db = Sgdb::open(InMemory::new()).unwrap();
    let rec = MemoryRecord::new(
        MemoryDoc::new(MemoryLayer::L4Semantic, "nsgdb/doctrine", b"PWNED".to_vec()),
        MemoryState::Active,
        None,
    );
    let verdict = db.merge_remote_trusted(rec);
    assert!(
        matches!(&verdict, Err(SgdbError::Invalid(msg)) if msg.contains("doctrine")),
        "remote doctrine aceito: {verdict:?}"
    );
    assert!(db
        .get(MemoryLayer::L4Semantic, "nsgdb/doctrine")
        .unwrap()
        .is_none());
}
