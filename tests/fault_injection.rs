//! Injeção de falha no write-path (AUD-W1-06).
//!
//! `put_inner` mutava antes de validar/gravar: apagava o tombstone de deleção
//! e subtraía o vetor antigo da média ANTES do `storage.put`. Um erro de
//! storage deixava deleção invisível no feed e a média semântica derivada.
//! Aqui um backend que falha no prefixo escolhido prova a ordem nova.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use neural_sgdb::{MemoryDoc, MemoryLayer, Sgdb, SgdbError, Storage};

type Map = Arc<Mutex<BTreeMap<Vec<u8>, Vec<u8>>>>;
type FailPrefix = Arc<Mutex<Option<Vec<u8>>>>;

#[derive(Clone, Default)]
struct FlakyStorage {
    map: Map,
    fail_prefix: FailPrefix,
    /// AUDIT-A07: falha injetada em `delete` (o purge é o alvo).
    fail_delete_prefix: FailPrefix,
}

impl Storage for FlakyStorage {
    fn name(&self) -> &'static str {
        "flaky"
    }

    fn put(&mut self, k: &[u8], v: &[u8]) -> Result<(), SgdbError> {
        if let Some(prefix) = self.fail_prefix.lock().unwrap().as_ref() {
            if k.starts_with(prefix) {
                return Err(SgdbError::Storage("injected put failure"));
            }
        }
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
        if let Some(prefix) = self.fail_delete_prefix.lock().unwrap().as_ref() {
            if k.starts_with(prefix) {
                return Err(SgdbError::Storage("injected delete failure"));
            }
        }
        self.map.lock().unwrap().remove(k);
        Ok(())
    }
}

fn flaky() -> (FlakyStorage, FailPrefix) {
    let s = FlakyStorage::default();
    let fail = s.fail_prefix.clone();
    (s, fail)
}

fn doc(layer: MemoryLayer, key: &str, payload: &[u8]) -> MemoryDoc {
    MemoryDoc::new(layer, key, payload.to_vec())
}

#[test]
fn failed_put_preserves_tombstone_and_corpus_mean() {
    let (storage, fail) = flaky();
    let mut db = Sgdb::open(storage).unwrap();

    assert!(db
        .put(doc(MemoryLayer::L3EpisodicLong, "fx/001", b"ab"))
        .is_ok());
    assert!(db.delete("md/L3/fx/001").is_ok());

    // Toda escrita de doc falha a partir daqui.
    *fail.lock().unwrap() = Some(b"md/L3/fx/001".to_vec());
    let err = db.put(doc(MemoryLayer::L3EpisodicLong, "fx/001", b"cd"));
    assert!(matches!(err, Err(SgdbError::Storage(_))));

    // O tombstone sobreviveu: o feed ainda reporta deleted=true para a key.
    let page = db.changes_since(0, 100).unwrap();
    let entry = page
        .changes
        .iter()
        .find(|c| c.key == "md/L3/fx/001")
        .expect("tombstone da delecao no feed");
    assert!(entry.deleted, "failed put nao pode ressuscitar a memoria");

    // Nada ficou sujo (indices/medias consistentes com o storage).
    assert!(db.validate().is_empty(), "{:?}", db.validate());
}

#[test]
fn failed_put_never_leaves_doc_unindexed() {
    let (storage, fail) = flaky();
    let mut db = Sgdb::open(storage).unwrap();

    assert!(db
        .put(doc(MemoryLayer::L4Semantic, "fx/002", b"ab"))
        .is_ok());

    // A resolucao (side-table) falha DEPOIS de doc/meta/indice.
    *fail.lock().unwrap() = Some(b"sys/resolution/".to_vec());
    let err = db.put(doc(MemoryLayer::L4Semantic, "fx/002", b"cd"));
    assert!(matches!(err, Err(SgdbError::Storage(_))));

    // O doc novo esta persistido E indexado: nenhum `missing_art_index_entry`.
    let got = db.get(MemoryLayer::L4Semantic, "fx/002").unwrap().unwrap();
    assert_eq!(got.payload, b"cd".to_vec());
    assert!(db.validate().is_empty(), "{:?}", db.validate());
}

// ─── AUD-W3-05: crash-consistency (queda no MEIO da operacao) ─────────────
//
// O `FlakyStorage` acima prova a ORDEM de um step (falha num prefixo e a
// chamada devolve Err com o estado de memoria coerente). Uma QUEDA nao
// devolve Err: o processo morre e o proximo boot le o que chegou ao disco.
// `CrashStorage` simula exatamente isso — a primeira escrita na key armada
// falha E o backend "morre" (toda escrita seguinte falha); as leituras
// continuam servindo, como num reboot sobre o mesmo arquivo. O oraculo e' o
// `validate()` depois de REABRIR: nenhuma operacao pode deixar o storage
// inconsistente, so' incompleta.

type CrashKey = Arc<Mutex<Option<Vec<u8>>>>;
type CrashFlag = Arc<Mutex<bool>>;

#[derive(Clone, Default)]
struct CrashStorage {
    map: Map,
    crash_key: CrashKey,
    crashed: CrashFlag,
}

impl CrashStorage {
    fn from_map(map: &Map) -> Self {
        Self {
            map: map.clone(),
            crash_key: Arc::new(Mutex::new(None)),
            crashed: Arc::new(Mutex::new(false)),
        }
    }
}

impl Storage for CrashStorage {
    fn name(&self) -> &'static str {
        "crash"
    }

    fn put(&mut self, k: &[u8], v: &[u8]) -> Result<(), SgdbError> {
        if *self.crashed.lock().unwrap() {
            return Err(SgdbError::Storage("power loss"));
        }
        if let Some(key) = self.crash_key.lock().unwrap().as_ref() {
            if k.starts_with(key) {
                *self.crashed.lock().unwrap() = true;
                return Err(SgdbError::Storage("power loss at armed key"));
            }
        }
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
        if *self.crashed.lock().unwrap() {
            return Err(SgdbError::Storage("power loss"));
        }
        self.map.lock().unwrap().remove(k);
        Ok(())
    }
}

/// Cria um Sgdb com o backend de queda e devolve tambem o mapa (compartilhado)
/// e o gancho da key armada. `map.clone()` e' o "disco" que o reboot reabre.
fn crash_db() -> (Sgdb, Map, CrashKey) {
    let s = CrashStorage::default();
    let map = s.map.clone();
    let key = s.crash_key.clone();
    (Sgdb::open(s).unwrap(), map, key)
}

fn reopen(map: &Map) -> Sgdb {
    Sgdb::open(CrashStorage::from_map(map)).unwrap()
}

#[test]
fn crash_at_doc_put_leaves_consistent_state() {
    let (mut db, map, key) = crash_db();
    db.put(doc(MemoryLayer::L3EpisodicLong, "fx/c1/001", b"antes"))
        .unwrap();
    *key.lock().unwrap() = Some(b"md/L3/fx/c1/002".to_vec());
    assert!(db
        .put(doc(MemoryLayer::L3EpisodicLong, "fx/c1/002", b"novo"))
        .is_err());
    drop(db);

    let mut db = reopen(&map);
    assert!(db
        .get(MemoryLayer::L3EpisodicLong, "fx/c1/001")
        .unwrap()
        .is_some());
    assert!(db
        .get(MemoryLayer::L3EpisodicLong, "fx/c1/002")
        .unwrap()
        .is_none());
    assert!(db.validate().is_empty(), "{:?}", db.validate());
}

#[test]
fn crash_at_meta_put_leaves_consistent_state() {
    let (mut db, map, key) = crash_db();
    *key.lock().unwrap() = Some(b"sys/meta/".to_vec());
    // A meta e' um step DEPOIS do doc: a queda deixa o doc sem meta — legal
    // (side-table ausente nao e' corrupcao; o inverso seria).
    assert!(db
        .remember_text_with("fx/c2/001", "texto sem meta", Default::default())
        .is_err());
    drop(db);

    let mut db = reopen(&map);
    assert!(db.validate().is_empty(), "{:?}", db.validate());
    let hits = db.recall_lexical("texto meta", 5).unwrap();
    assert!(
        !hits.is_empty(),
        "doc do write interrompido sobrevive: {hits:?}"
    );
}

#[test]
fn crash_at_audit_checkpoint_leaves_verifiable_chain() {
    let (mut db, map, key) = crash_db();
    db.put(doc(MemoryLayer::L3EpisodicLong, "fx/c3/001", b"um"))
        .unwrap();
    let first = db.audit_checkpoint(1).unwrap();
    *key.lock().unwrap() = Some(b"sys/audit/".to_vec());
    assert!(db.audit_checkpoint(2).is_err());
    drop(db);

    let mut db = reopen(&map);
    let report = db.audit_verify().unwrap();
    assert!(report.chain_intact, "{report:?}");
    // A chain para no elo que chegou ao disco, nao num elo meio-gravado.
    assert_eq!(report.last_seq, Some(first), "{report:?}");
    assert!(db.validate().is_empty(), "{:?}", db.validate());
}

#[test]
fn crash_at_snapshot_persist_falls_back_to_storage_truth() {
    let (mut db, map, key) = crash_db();
    for i in 0..3u8 {
        let k = format!("fx/c4/{i:03}");
        let payload = format!("texto indexado numero {i}");
        db.put(doc(MemoryLayer::L3EpisodicLong, &k, payload.as_bytes()))
            .unwrap();
    }
    db.persist_index_snapshot(1).unwrap();
    db.put(doc(
        MemoryLayer::L3EpisodicLong,
        "fx/c4/003",
        b"texto pos snapshot",
    ))
    .unwrap();
    // Header do snapshot novo chega ao disco, chunk nao: o reboot tem de
    // detectar (join/fp) e reconstruir do storage, nao montar meio indice.
    *key.lock().unwrap() = Some(b"sys/idx/snapshot/p/".to_vec());
    assert!(db.persist_index_snapshot(2).is_err());
    drop(db);

    let mut db = Sgdb::open_with_snapshot(1, CrashStorage::from_map(&map)).unwrap();
    assert!(db.validate().is_empty(), "{:?}", db.validate());
    assert!(db
        .get(MemoryLayer::L3EpisodicLong, "fx/c4/003")
        .unwrap()
        .is_some());
    let hits = db.recall_lexical("pos snapshot", 5).unwrap();
    assert!(!hits.is_empty(), "{hits:?}");
}

/// AUDIT-A07: o delete apagava o DOC antes das side-tables. Uma falha
/// posterior devolvia Err com o registro fora do log e ART/lexical ainda
/// apontando para ele (`get` → Corrupt). Aqui a falha é na primeira
/// side-table: o doc tem de continuar recuperável E indexado.
/// Mutação que falha: voltar `storage.delete(sk)` para o topo de `purge_slot`.
#[test]
fn purge_failure_keeps_doc_alive_and_indexed() {
    let storage = FlakyStorage::default();
    let fail_del = storage.fail_delete_prefix.clone();
    let mut db = Sgdb::open(storage).unwrap();
    db.put(doc(MemoryLayer::L3EpisodicLong, "fx/a07/001", b"vivo"))
        .unwrap();

    *fail_del.lock().unwrap() = Some(b"sys/state/".to_vec());
    let err = db.delete("md/L3/fx/a07/001");
    assert!(matches!(err, Err(SgdbError::Storage(_))), "{err:?}");

    assert!(
        db.get(MemoryLayer::L3EpisodicLong, "fx/a07/001")
            .unwrap()
            .is_some(),
        "doc não pode sumir num delete que falhou"
    );
    assert!(db.validate().is_empty(), "{:?}", db.validate());

    // Sem a falha, o mesmo delete completa e nada sobra.
    *fail_del.lock().unwrap() = None;
    assert!(db.delete("md/L3/fx/a07/001").unwrap());
    assert!(db.validate().is_empty(), "{:?}", db.validate());
}
