//! P2-4 — fuzz dirigido central de TODOS os wire types.
//!
//! Harness LCG determinístico (zero deps) que exercita num único lugar todos
//! os codecs de rede/armazenamento do crate, fechando a promessa "fuzz-tested"
//! de `docs/api.md`:
//!
//! - **never-panic**: qualquer byte aleatório (vários tamanhos) → `decode` é
//!   chamado e o resultado é descartado; o teste só exige que NÃO panique.
//! - **roundtrip**: `decode(encode(x)) == x` para samples LCG válidos.
//! - **truncamento seguro**: todo prefixo de um encode válido decodifica sem
//!   panickar (e prefixos que são prefixos triviais → `Err`, nunca panic).
//! - **magic/versão corrompidos**: mutação do magic/version → `Err`, nunca
//!   panic.
//!
//! Wire types cobertos (**11** — a contagem é pinada pelo que os testes
//! efetivamente chamam; a lista já esteve em 10 depois do `IDX1` e em 8 antes):
//! 1. NMD1 — `MemoryDoc` (doc)
//! 2. MDR1 — `MemoryRecord` (doc + estado + validade + meta)
//! 3. MDM1 — `MemoryMeta`
//! 4. CFL1 — `ConflictRecord`
//! 5. AUD1 — `AuditEntry` (hash-chain ledger)
//! 6. IDX1 — `IndexSnapshot` (fast-mount do índice derivado, v1.1.29)
//! 7. MDLT — `MemoryDelta` (p2p)
//! 8. MSNP — `MemorySnapshot` (p2p)
//! 9. `SignedEnvelope` (p2p)
//! 10. `CrdtState` (p2p)
//! 11. TMB2 — `ResolutionRecord` (v1.7.0; entrou no fuzz com o fix do bounds
//!     em 8..11 bytes — AUD-W1-01)
//!
//! no_std-safe: só `alloc`. p2p-gated apenas nos wire types p2p.

#![cfg(test)]

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::audit::{AuditEntry, AuditSnapshotItem, AUDIT_OP_CHECKPOINT, AUDIT_OP_ROLLBACK};
use crate::conflict::{ConflictRecord, ConflictStatus};
use crate::idx_snapshot::IndexSnapshot;
use crate::memory_doc::{
    MemoryDoc, MemoryLayer, MemoryMeta, MemoryRecord, MemoryState, ResolutionRecord,
};

#[cfg(feature = "p2p")]
use crate::crdt::{CrdtState, MemoryDelta, MemorySnapshot, MemoryVersion, SignedEnvelope};

/// LCG determinístico (mesmo gerador dos demais harnesses P1-4).
fn lcg(state: &mut u64) -> u64 {
    *state = state
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    *state >> 32
}

fn bytes(state: &mut u64, n: usize) -> Vec<u8> {
    (0..n).map(|_| lcg(state) as u8).collect()
}

// ── never-panic em bytes aleatórios ─────────────────────────────────────────

#[test]
fn all_wire_decoders_never_panic_on_lcg_bytes() {
    let mut s = 0xC0FF_EE00_DEAD_BEEFu64;
    for len in 0..128usize {
        for _ in 0..8 {
            let b = bytes(&mut s, len);
            let _ = MemoryDoc::decode(&b);
            let _ = MemoryRecord::decode(&b);
            let _ = MemoryMeta::decode(&b);
            let _ = ResolutionRecord::decode(&b);
            let _ = ConflictRecord::decode(&b);
            let _ = AuditEntry::decode(&b);
            let _ = IndexSnapshot::decode(&b);
            #[cfg(feature = "p2p")]
            {
                let _ = MemoryDelta::decode(&b);
                let _ = MemorySnapshot::decode(&b);
                let _ = SignedEnvelope::decode(&b);
                let _ = CrdtState::decode(&b);
            }
        }
    }
}

// ── roundtrip decode∘encode em samples LCG válidos ──────────────────────────

fn sample_doc(state: &mut u64) -> MemoryDoc {
    let layer = MemoryLayer::from_u8((lcg(state) % 8) as u8).unwrap();
    let plen = (lcg(state) % 64) as usize;
    let payload: Vec<u8> = bytes(state, plen);
    let mut d = MemoryDoc::new(layer, "k", payload);
    // node_id < 8 (slots fixos do VectorClock — overflow não viaja no NMD1)
    d.clock.tick((lcg(state) % 8) as u8);
    d.bitvec = Some(vec![lcg(state), lcg(state), 1]);
    d
}

fn sample_record(state: &mut u64) -> MemoryRecord {
    let doc = sample_doc(state);
    let st = MemoryState::from_u8((lcg(state) % 5) as u8).unwrap();
    let validity = if lcg(state).is_multiple_of(2) {
        Some((lcg(state), lcg(state)))
    } else {
        None
    };
    MemoryRecord::new(doc, st, validity)
}

fn sample_meta(state: &mut u64) -> MemoryMeta {
    let id: String = {
        let n = 1 + (lcg(state) % 16) as usize;
        (0..n).map(|_| format!("{:x}", lcg(state) % 16)).collect()
    };
    let nent = (lcg(state) % 4) as usize;
    let mut entities = Vec::with_capacity(nent);
    for _ in 0..nent {
        let elen = 1 + (lcg(state) % 8) as usize;
        entities.push(
            (0..elen)
                .map(|_| (b'a' + (lcg(state) % 26) as u8) as char)
                .collect(),
        );
    }
    MemoryMeta {
        memory_id: id.clone(),
        version_id: id,
        source: lcg(state) as u8,
        confidence: (lcg(state) % 10_001) as f32 / 10_000.0,
        importance: (lcg(state) % 10_001) as f32 / 10_000.0,
        created_tick: lcg(state),
        parent_ids: Vec::new(),
        clock_overflow: Vec::new(),
        last_reinforced: 0,
        scope: String::new(),
        entities,
        // v6: declaração determinística (só rótulos estáveis; 1/4 vazia)
        content_type: match lcg(state) % 4 {
            0 => None,
            1 => Some("text".into()),
            2 => Some("json".into()),
            _ => Some("embedding".into()),
        },
        scope_dims: crate::memory_doc::ScopeDims::new(),
        model_id: String::new(),
        authority: 0,
    }
}

fn sample_resolution(state: &mut u64) -> ResolutionRecord {
    ResolutionRecord::new(
        lcg(state),
        &lcg_str(state, 16),
        &lcg_str(state, 16),
        lcg(state) % 8,
        &lcg_str(state, 24),
    )
}

fn sample_audit(state: &mut u64) -> AuditEntry {
    let nsnap = (lcg(state) % 4) as usize;
    let mut snapshot: Vec<AuditSnapshotItem> = Vec::with_capacity(nsnap);
    for _ in 0..nsnap {
        let sklen = 1 + (lcg(state) % 12) as usize;
        let sk: String = (0..sklen)
            .map(|_| (b'a' + (lcg(state) % 26) as u8) as char)
            .collect();
        let validity = if lcg(state).is_multiple_of(2) {
            Some((lcg(state), lcg(state)))
        } else {
            None
        };
        let metalen = (lcg(state) % 16) as usize;
        snapshot.push(AuditSnapshotItem {
            sk,
            state: MemoryState::from_u8((lcg(state) % 5) as u8).unwrap(),
            validity,
            meta: bytes(state, metalen),
        });
    }
    AuditEntry {
        seq: lcg(state),
        prev_hash: lcg(state),
        ts: lcg(state),
        op: if lcg(state).is_multiple_of(2) {
            AUDIT_OP_CHECKPOINT
        } else {
            AUDIT_OP_ROLLBACK
        },
        digest: lcg(state),
        snapshot,
    }
}

/// Strings LCG minúsculas (o codec rejeita klen > MAX_KLEN — sample fica
/// dentro; os testes de bounds cobrem o resto).
fn lcg_str(state: &mut u64, max: usize) -> String {
    let n = 1 + (lcg(state) % max as u64) as usize;
    (0..n)
        .map(|_| (b'a' + (lcg(state) % 26) as u8) as char)
        .collect()
}

fn sample_idx(state: &mut u64) -> IndexSnapshot {
    let nkeys = (lcg(state) % 6) as usize;
    let mut art_keys = Vec::with_capacity(nkeys);
    for _ in 0..nkeys {
        art_keys.push(lcg_str(state, 12));
    }
    let nents = (lcg(state) % 4) as usize;
    let mut entity_index = Vec::with_capacity(nents);
    for _ in 0..nents {
        let nsk = (lcg(state) % 3) as usize;
        let mut skeys = Vec::with_capacity(nsk);
        for _ in 0..nsk {
            skeys.push(lcg_str(state, 12));
        }
        entity_index.push((lcg_str(state, 8), skeys));
    }
    let ndims = (lcg(state) % 3) as usize;
    let mut indexed_dims = Vec::with_capacity(ndims);
    let mut corpus_counts = Vec::with_capacity(ndims);
    for _ in 0..ndims {
        let d = (1 + (lcg(state) % 64)) as usize;
        indexed_dims.push(d);
        corpus_counts.push((d, lcg(state) % 100));
    }
    let nt = (lcg(state) % 3) as usize;
    let mut lexical_postings = Vec::with_capacity(nt);
    for _ in 0..nt {
        let nd = (lcg(state) % 3) as usize;
        let mut docs = Vec::with_capacity(nd);
        for _ in 0..nd {
            docs.push((lcg_str(state, 12), (1 + lcg(state) % 8) as u32));
        }
        lexical_postings.push((lcg_str(state, 8), docs));
    }
    let ndl = (lcg(state) % 3) as usize;
    let mut lexical_doc_len = Vec::with_capacity(ndl);
    for _ in 0..ndl {
        lexical_doc_len.push((lcg_str(state, 12), (1 + lcg(state) % 20) as u32));
    }
    let nbq = (lcg(state) % 3) as usize;
    let mut bq_entries = Vec::with_capacity(nbq);
    for _ in 0..nbq {
        let nw = (1 + lcg(state) % 4) as usize;
        let mut words = Vec::with_capacity(nw);
        for _ in 0..nw {
            words.push(lcg(state));
        }
        bq_entries.push((lcg_str(state, 12), words));
    }
    let nc = (lcg(state) % 3) as usize;
    let mut clock_index = Vec::with_capacity(nc);
    for _ in 0..nc {
        let nsk = (lcg(state) % 3) as usize;
        let mut sks = Vec::with_capacity(nsk);
        for _ in 0..nsk {
            sks.push(lcg_str(state, 12));
        }
        clock_index.push(((lcg(state) % 8) as u8, lcg(state) % 1000, sks));
    }
    IndexSnapshot {
        art_keys,
        entity_index,
        indexed_dims,
        corpus_counts,
        bq_words_per_vec: (lcg(state) % 64) as u32,
        bq_live: lcg(state) % 1000,
        fingerprint: lcg(state),
        written_at: lcg(state),
        lexical_postings,
        lexical_doc_len,
        lexical_n_docs: (lcg(state) % 10) as u32,
        bq_entries,
        own_clock_watermark: lcg(state) % 1000,
        clock_index,
    }
}

fn sample_conflict(state: &mut u64) -> ConflictRecord {
    let ncand = (lcg(state) % 4) as usize;
    let mut candidates: Vec<String> = Vec::with_capacity(ncand);
    for i in 0..ncand {
        candidates.push(alloc::format!("vid-{i}-{:x}", lcg(state)));
    }
    let mut records: Vec<Vec<u8>> = Vec::with_capacity(ncand);
    for _ in 0..ncand {
        let n = (lcg(state) % 12) as usize;
        records.push(bytes(state, n));
    }
    let resolved = if lcg(state).is_multiple_of(2) {
        Some(candidates.first().cloned().unwrap_or_default())
    } else {
        None
    };
    ConflictRecord {
        conflict_id: alloc::format!("c-{:x}", lcg(state)),
        subject: alloc::format!("md/L4/theme-{:x}", lcg(state)),
        candidates,
        nodes: vec![1u8, 2u8],
        created_tick: lcg(state),
        status: if resolved.is_some() {
            ConflictStatus::Resolved
        } else {
            ConflictStatus::Open
        },
        resolved_winner: resolved,
        records,
    }
}

#[cfg(feature = "p2p")]
fn sample_delta(state: &mut u64) -> MemoryDelta {
    let mut base: Vec<MemoryVersion> = Vec::new();
    let nb = (lcg(state) % 4) as usize;
    for _ in 0..nb {
        base.push(MemoryVersion {
            node_id: (lcg(state) % 8) as u8,
            version: lcg(state),
        });
    }
    let mut records: Vec<MemoryRecord> = Vec::new();
    let nr = (lcg(state) % 4) as usize;
    for _ in 0..nr {
        records.push(sample_record(state));
    }
    MemoryDelta { base, records }
}

#[cfg(feature = "p2p")]
fn sample_snapshot(state: &mut u64) -> MemorySnapshot {
    let mut versions: Vec<MemoryVersion> = Vec::new();
    let nv = (lcg(state) % 4) as usize;
    for _ in 0..nv {
        versions.push(MemoryVersion {
            node_id: (lcg(state) % 8) as u8,
            version: lcg(state),
        });
    }
    let mut records: Vec<MemoryRecord> = Vec::new();
    let nr = (lcg(state) % 4) as usize;
    for _ in 0..nr {
        records.push(sample_record(state));
    }
    MemorySnapshot { versions, records }
}

#[cfg(feature = "p2p")]
fn sample_envelope(state: &mut u64) -> SignedEnvelope {
    let plen = (lcg(state) % 32) as usize;
    let payload = bytes(state, plen);
    let alen = (lcg(state) % 16) as usize;
    let auth = bytes(state, alen);
    SignedEnvelope::new((lcg(state) % 8) as u8, payload, auth)
}

#[cfg(feature = "p2p")]
fn sample_crdt_state(state: &mut u64) -> CrdtState {
    let mut node_versions: Vec<(u8, u64)> = Vec::new();
    let nv = (lcg(state) % 4) as usize;
    for _ in 0..nv {
        node_versions.push(((lcg(state) % 8) as u8, lcg(state)));
    }
    CrdtState {
        node_id: (lcg(state) % 8) as u8,
        local_version: lcg(state),
        own_writes: lcg(state),
        node_versions,
    }
}

#[test]
fn all_wire_types_roundtrip_lcg() {
    let mut s = 0xC0FF_EE00_5EED_0024u64;
    for _ in 0..500 {
        let d = sample_doc(&mut s);
        assert_eq!(MemoryDoc::decode(&d.encode()).unwrap(), d);
        let r = sample_record(&mut s);
        assert_eq!(MemoryRecord::decode(&r.encode()).unwrap(), r);
        let m = sample_meta(&mut s);
        assert_eq!(MemoryMeta::decode(&m.encode()).unwrap(), m);
        let rr = sample_resolution(&mut s);
        assert_eq!(ResolutionRecord::decode(&rr.encode()).unwrap(), rr);
        let c = sample_conflict(&mut s);
        assert_eq!(ConflictRecord::decode(&c.encode()).unwrap(), c);
        let a = sample_audit(&mut s);
        assert_eq!(AuditEntry::decode(&a.encode()).unwrap(), a);
        let ix = sample_idx(&mut s);
        assert_eq!(IndexSnapshot::decode(&ix.encode()).unwrap(), ix);
    }
}

#[cfg(feature = "p2p")]
#[test]
fn p2p_wire_types_roundtrip_lcg() {
    let mut s = 0xC0FF_EE00_5EED_0025u64;
    for _ in 0..500 {
        let d = sample_delta(&mut s);
        assert_eq!(MemoryDelta::decode(&d.encode()).unwrap(), d);
        let sn = sample_snapshot(&mut s);
        assert_eq!(MemorySnapshot::decode(&sn.encode()).unwrap(), sn);
        let e = sample_envelope(&mut s);
        let elen = e.encode().len();
        assert_eq!(SignedEnvelope::decode(&e.encode()).unwrap(), (e, elen));
        let st = sample_crdt_state(&mut s);
        assert_eq!(CrdtState::decode(&st.encode()).unwrap(), st);
    }
}

// ── truncamento seguro: todo prefixo de um encode válido decodifica ─────────

#[test]
fn all_wire_decoders_safe_on_truncated_prefixes() {
    let mut s = 0xC0FF_EE00_5EED_0026u64;
    let encs: Vec<Vec<u8>> = vec![
        sample_doc(&mut s).encode(),
        sample_record(&mut s).encode(),
        sample_meta(&mut s).encode(),
        sample_resolution(&mut s).encode(),
        sample_conflict(&mut s).encode(),
        sample_audit(&mut s).encode(),
        sample_idx(&mut s).encode(),
    ];
    #[cfg(feature = "p2p")]
    let mut encs_p2p: Vec<Vec<u8>> = vec![
        sample_delta(&mut s).encode(),
        sample_snapshot(&mut s).encode(),
        sample_envelope(&mut s).encode(),
        sample_crdt_state(&mut s).encode(),
    ];

    for enc in &encs {
        for cut in 0..enc.len() {
            let _ = MemoryDoc::decode(&enc[..cut]);
            let _ = MemoryRecord::decode(&enc[..cut]);
            let _ = MemoryMeta::decode(&enc[..cut]);
            let _ = ResolutionRecord::decode(&enc[..cut]);
            let _ = ConflictRecord::decode(&enc[..cut]);
            let _ = AuditEntry::decode(&enc[..cut]);
            let _ = IndexSnapshot::decode(&enc[..cut]);
        }
    }
    #[cfg(feature = "p2p")]
    {
        for enc in &mut encs_p2p {
            for cut in 0..enc.len() {
                let _ = MemoryDelta::decode(&enc[..cut]);
                let _ = MemorySnapshot::decode(&enc[..cut]);
                let _ = SignedEnvelope::decode(&enc[..cut]);
                let _ = CrdtState::decode(&enc[..cut]);
            }
        }
    }
}

// ── magic/versão corrompidos → Err, nunca panic ─────────────────────────────

#[test]
fn all_wire_decoders_reject_corrupt_magic_and_version() {
    let mut s = 0xC0FF_EE00_5EED_0027u64;
    let enc = sample_doc(&mut s).encode();
    let rec = sample_record(&mut s).encode();
    let meta = sample_meta(&mut s).encode();
    let cfl = sample_conflict(&mut s).encode();
    let aud = sample_audit(&mut s).encode();
    let idx = sample_idx(&mut s).encode();
    let res = sample_resolution(&mut s).encode();

    // primeiro byte corrompido
    let mut bad = enc.clone();
    bad[0] ^= 0xFF;
    assert!(MemoryDoc::decode(&bad).is_err());
    let mut bad = rec.clone();
    bad[0] ^= 0xFF;
    assert!(MemoryRecord::decode(&bad).is_err());
    let mut bad = meta.clone();
    bad[0] ^= 0xFF;
    assert!(MemoryMeta::decode(&bad).is_err());
    let mut bad = cfl.clone();
    bad[0] ^= 0xFF;
    assert!(ConflictRecord::decode(&bad).is_err());
    let mut bad = aud.clone();
    bad[0] ^= 0xFF;
    assert!(AuditEntry::decode(&bad).is_err());
    let mut bad = res.clone();
    bad[0] ^= 0xFF;
    assert!(ResolutionRecord::decode(&bad).is_err());
    let mut bad = idx.clone();
    bad[0] ^= 0xFF;
    assert!(IndexSnapshot::decode(&bad).is_err());

    // versão desconhecida (byte 4)
    let mut bad = enc;
    bad[4] = 0xFE;
    assert!(MemoryDoc::decode(&bad).is_err());
    let mut bad = rec;
    bad[4] = 0xFE;
    assert!(MemoryRecord::decode(&bad).is_err());
    let mut bad = meta;
    bad[4] = 0xFE;
    assert!(MemoryMeta::decode(&bad).is_err());
    let mut bad = cfl;
    bad[4] = 0xFE;
    assert!(ConflictRecord::decode(&bad).is_err());
    let mut bad = aud;
    bad[4] = 0xFE;
    assert!(AuditEntry::decode(&bad).is_err());
    let mut bad = idx;
    bad[4] = 0xFE;
    assert!(IndexSnapshot::decode(&bad).is_err());

    #[cfg(feature = "p2p")]
    {
        let d = sample_delta(&mut s).encode();
        let mut bad = d.clone();
        bad[0] ^= 0xFF;
        assert!(MemoryDelta::decode(&bad).is_err());
        let mut bad = d;
        bad[4] = 0xFE;
        assert!(MemoryDelta::decode(&bad).is_err());

        let sn = sample_snapshot(&mut s).encode();
        let mut bad = sn.clone();
        bad[0] ^= 0xFF;
        assert!(MemorySnapshot::decode(&bad).is_err());
        let mut bad = sn;
        bad[4] = 0xFE;
        assert!(MemorySnapshot::decode(&bad).is_err());

        let e = sample_envelope(&mut s).encode();
        // SignedEnvelope não tem magic (byte 0 = node_id válido): corromper é
        // truncar os campos de tamanho (payload len além do buffer → None)
        let mut bad = e.clone();
        bad[1] = 0xFF; // plen u32 estourado
        bad[2] = 0xFF;
        bad[3] = 0xFF;
        bad[4] = 0xFF;
        assert!(SignedEnvelope::decode(&bad).is_none());
        // truncado antes do corpo
        assert!(SignedEnvelope::decode(&e[..5]).is_none());

        let st = sample_crdt_state(&mut s).encode();
        let mut bad = st.clone();
        bad[0] ^= 0xFF;
        assert!(CrdtState::decode(&bad).is_err());
        let mut bad = st;
        bad[4] = 0xFE;
        assert!(CrdtState::decode(&bad).is_err());
    }
}
