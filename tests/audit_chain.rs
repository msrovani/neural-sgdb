//! AUD-W3-03: a audit chain contra um adversario com acesso ao arquivo.
//!
//! O que a chain de 64 bits (FNV-1a) GARANTE: corrupcao acidental e edicao de
//! um elo do meio sao detectadas (o `prev_hash` seguinte nao recomputa). O que
//! ela NAO garante, por desenho (ADR-0006): autenticidade — sem chave, quem
//! tem o arquivo recalcula a chain inteira. Estes testes pinam as duas metades,
//! sem vender uma como a outra.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use neural_sgdb::{MemoryDoc, MemoryLayer, Sgdb, SgdbError, Storage};

type Map = Arc<Mutex<BTreeMap<Vec<u8>, Vec<u8>>>>;

#[derive(Clone, Default)]
struct TapStorage {
    map: Map,
}

impl Storage for TapStorage {
    fn name(&self) -> &'static str {
        "tap"
    }
    fn put(&mut self, k: &[u8], v: &[u8]) -> Result<(), SgdbError> {
        self.map.lock().unwrap().insert(k.to_vec(), v.to_vec());
        Ok(())
    }
    fn get(&mut self, k: &[u8]) -> Result<Option<Vec<u8>>, SgdbError> {
        Ok(self.map.lock().unwrap().get(k).cloned())
    }
    fn scan_prefix(&mut self, p: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>, SgdbError> {
        Ok(self
            .map
            .lock()
            .unwrap()
            .range(p.to_vec()..)
            .take_while(|(k, _)| k.starts_with(p))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect())
    }
    fn delete(&mut self, k: &[u8]) -> Result<(), SgdbError> {
        self.map.lock().unwrap().remove(k);
        Ok(())
    }
}

fn db() -> (Sgdb, Map) {
    let s = TapStorage::default();
    let map = s.map.clone();
    (Sgdb::open(s).unwrap(), map)
}

fn reopen(map: &Map) -> Sgdb {
    Sgdb::open(TapStorage { map: map.clone() }).unwrap()
}

fn seed(db: &mut Sgdb) {
    let mut d = MemoryDoc::new(MemoryLayer::L3EpisodicLong, "aud/001", b"um".to_vec());
    d.clock.tick(1);
    db.put(d).unwrap();
}

/// O head publicado (16 bytes: seq + hash do ultimo elo).
fn head(map: &Map) -> Option<(u64, u64)> {
    let b = map
        .lock()
        .unwrap()
        .get(b"sys/audit/head".as_slice())
        .cloned()?;
    if b.len() != 16 {
        return None;
    }
    let mut s = [0u8; 8];
    let mut h = [0u8; 8];
    s.copy_from_slice(&b[0..8]);
    h.copy_from_slice(&b[8..16]);
    Some((u64::from_le_bytes(s), u64::from_le_bytes(h)))
}

fn elo_key(seq: u64) -> Vec<u8> {
    format!("sys/audit/{seq:016x}").into_bytes()
}

#[test]
fn verify_detects_tail_truncation() {
    let (mut db, map) = db();
    seed(&mut db);
    db.audit_checkpoint(1).unwrap();
    seed(&mut db);
    db.audit_checkpoint(2).unwrap();
    assert_eq!(head(&map).map(|(s, _)| s), Some(1));
    drop(db);

    // Adversario apaga o ULTIMO elo: a chain restante continua encadeando, mas
    // a marca de cauda aponta para um seq que nao existe mais.
    map.lock().unwrap().remove(&elo_key(1));
    let mut db = reopen(&map);
    let r = db.audit_verify().unwrap();
    assert!(r.tail_truncated, "{r:?}");
    assert_eq!(r.last_seq, Some(0), "{r:?}");
    assert_eq!(r.entries, 1);
}

#[test]
fn anchored_head_mismatch_fails() {
    let (mut db, map) = db();
    seed(&mut db);
    db.audit_checkpoint(1).unwrap();
    let (_, published) = head(&map).expect("marca de cauda");
    // A ancora CERTA passa.
    let r = db.audit_verify_anchored(Some(published)).unwrap();
    assert_eq!(r.anchor_ok, Some(true), "{r:?}");
    assert!(!r.tail_truncated, "{r:?}");
    // Qualquer outra ancora (chain reescrita) e' recusada.
    let r = db.audit_verify_anchored(Some(published ^ 1)).unwrap();
    assert_eq!(r.anchor_ok, Some(false), "{r:?}");
    // Sem ancora, o campo e' honestamente `None` (nao ha' o que comparar).
    let r = db.audit_verify().unwrap();
    assert_eq!(r.anchor_ok, None);
}

#[test]
fn chain_without_head_marker_still_verifies() {
    // Chain LEGADA (gravada antes da marca de cauda): `tail_truncated` nao e'
    // observavel, e o verify nao pode inventar corrupcao onde so' falta a marca.
    let (mut db, map) = db();
    seed(&mut db);
    db.audit_checkpoint(1).unwrap();
    drop(db);
    map.lock().unwrap().remove(b"sys/audit/head".as_slice());
    let mut db = reopen(&map);
    let r = db.audit_verify().unwrap();
    assert!(r.chain_intact, "{r:?}");
    assert!(
        !r.tail_truncated,
        "sem marca: nao observavel, nao 'falso positivo'"
    );
    assert_eq!(r.entries, 1);
}
