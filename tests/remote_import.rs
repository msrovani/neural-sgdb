//! Fronteira de confiança do import remoto (AUD-W1-03).
//!
//! Antes: `merge_remote(rec)` aplicava qualquer MDR1 vindo de qualquer lugar —
//! `authority = 255` (HITL) inclusive. Agora o default recusa; entrada só por
//! envelope verificado (`merge_remote_verified`) ou chamada explícita do host
//! (`merge_remote_trusted`), e ainda assim com sanitização.

use neural_sgdb::crdt::SignedEnvelope;
use neural_sgdb::trust::{DemoKeyedFnv, Signer};
use neural_sgdb::{
    InMemory, MemoryDoc, MemoryLayer, MemoryMeta, MemoryRecord, MemoryState, MergeVerdict,
    ScopeDims, Sgdb, SgdbError,
};

const MID: &str = "aabbccddeeff00112233445566778899";
const VID: &str = "00112233445566778899aabbccddeeff";

fn meta(authority: u8) -> MemoryMeta {
    MemoryMeta {
        memory_id: String::from(MID),
        version_id: String::from(VID),
        source: 2,
        confidence: 1.0,
        importance: 0.5,
        created_tick: 1,
        parent_ids: Vec::new(),
        clock_overflow: Vec::new(),
        last_reinforced: 0,
        scope: String::from("remote"),
        entities: Vec::new(),
        content_type: None,
        scope_dims: ScopeDims::new(),
        model_id: String::new(),
        authority,
    }
}

fn record(authority: u8) -> MemoryRecord {
    let mut doc = MemoryDoc::new(MemoryLayer::L4Semantic, "rim/001", vec![1, 2, 3]);
    doc.clock.tick(2);
    doc.meta = Some(meta(authority));
    MemoryRecord::new(doc, MemoryState::Active, None)
}

#[test]
fn rejects_unverified_remote_record() {
    let mut db = Sgdb::open(InMemory::new()).unwrap();
    let err = db.merge_remote(record(0)).unwrap_err();
    match err {
        SgdbError::Invalid(msg) => assert!(msg.contains("merge_remote_verified")),
        other => panic!("esperava Invalid acionável, veio {other:?}"),
    }
    assert!(db
        .get(MemoryLayer::L4Semantic, "rim/001")
        .unwrap()
        .is_none());
    assert!(db.validate().is_empty());
}

#[test]
fn rejects_authority_255_without_host_trust() {
    let mut db = Sgdb::open(InMemory::new()).unwrap();
    let rec = record(255);
    let signer = DemoKeyedFnv::new(0xfeed_beef);
    let payload = rec.encode();
    // AUDIT-A04: assina node_id‖seq‖payload (não o payload cru).
    let mut env = SignedEnvelope::with_seq(2, 1, payload.clone(), Vec::new());
    env.auth = signer.sign(&env.signing_bytes());

    // Peer verificado não promove a própria escrita a HITL.
    match db.merge_remote_verified(&env, &signer) {
        Err(SgdbError::Invalid(msg)) => assert!(msg.contains("authority")),
        other => panic!("esperava rejeição por authority, veio {other:?}"),
    }
    assert!(db
        .get(MemoryLayer::L4Semantic, "rim/001")
        .unwrap()
        .is_none());

    // O HOST (dono do banco) pode replicar o HITL legítimo.
    assert_eq!(db.merge_remote_trusted(rec).unwrap(), MergeVerdict::Applied);
    assert!(db
        .get(MemoryLayer::L4Semantic, "rim/001")
        .unwrap()
        .is_some());
}

#[test]
fn verified_envelope_is_admitted_and_tampering_rejected() {
    let mut db = Sgdb::open(InMemory::new()).unwrap();
    let rec = record(0);
    let signer = DemoKeyedFnv::new(7);
    let payload = rec.encode();
    // AUDIT-A04: assina node_id‖seq‖payload (não o payload cru).
    let mut env = SignedEnvelope::with_seq(2, 1, payload.clone(), Vec::new());
    env.auth = signer.sign(&env.signing_bytes());

    let mut tampered = env.clone();
    tampered.payload.push(0);
    assert!(db.merge_remote_verified(&tampered, &signer).is_err());
    assert!(db
        .get(MemoryLayer::L4Semantic, "rim/001")
        .unwrap()
        .is_none());

    assert_eq!(
        db.merge_remote_verified(&env, &signer).unwrap(),
        MergeVerdict::Applied
    );
    assert!(db
        .get(MemoryLayer::L4Semantic, "rim/001")
        .unwrap()
        .is_some());
}

/// AUD-W1-07 — mutação que deve falhar: remover a consulta a `sys/forgotten/`
/// no `merge_remote_admitted`/`import_record` (o peer ressuscita a memória).
#[test]
fn forgotten_memory_is_not_resurrected_by_remote() {
    let mut db = Sgdb::open(InMemory::new()).unwrap();
    let sk = record(0).doc.storage_key();
    assert_eq!(
        db.merge_remote_trusted(record(0)).unwrap(),
        MergeVerdict::Applied
    );
    assert!(db.forgotten(MID).unwrap().is_none());

    let out = db.forget_purge(&sk, "gdpr:req-42").unwrap();
    assert!(out.deleted, "delete físico aconteceu");
    let marker = db
        .forgotten(MID)
        .unwrap()
        .expect("marcador de esquecimento");
    assert_eq!(marker.storage_key, sk);
    assert_eq!(marker.audit_seq, out.audit_seq.unwrap());
    assert!(db
        .get(MemoryLayer::L4Semantic, "rim/001")
        .unwrap()
        .is_none());

    // O peer ainda tem a versão antiga e tenta reintroduzi-la.
    assert_eq!(
        db.merge_remote_trusted(record(0)).unwrap(),
        MergeVerdict::Rejected
    );
    assert!(db
        .get(MemoryLayer::L4Semantic, "rim/001")
        .unwrap()
        .is_none());
    assert!(db.validate().is_empty(), "{:?}", db.validate());
}
