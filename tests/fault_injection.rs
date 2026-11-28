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

    assert!(db.put(doc(MemoryLayer::L3EpisodicLong, "fx/001", b"ab")).is_ok());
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

    assert!(db.put(doc(MemoryLayer::L4Semantic, "fx/002", b"ab")).is_ok());

    // A resolucao (side-table) falha DEPOIS de doc/meta/indice.
    *fail.lock().unwrap() = Some(b"sys/resolution/".to_vec());
    let err = db.put(doc(MemoryLayer::L4Semantic, "fx/002", b"cd"));
    assert!(matches!(err, Err(SgdbError::Storage(_))));

    // O doc novo esta persistido E indexado: nenhum `missing_art_index_entry`.
    let got = db.get(MemoryLayer::L4Semantic, "fx/002").unwrap().unwrap();
    assert_eq!(got.payload, b"cd".to_vec());
    assert!(db.validate().is_empty(), "{:?}", db.validate());

}
