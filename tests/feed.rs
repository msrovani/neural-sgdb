//! Feed incremental (AUD-W1-09).
//!
//! (a) `since + 1` estourava em `u64::MAX`; (b) o rebuild ignorava o
//! `clock_overflow` da meta, então docs com contador além do 8º nó sumiam de
//! `export_delta`/`keys_for_clock` após restart.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use neural_sgdb::{MemoryDoc, MemoryLayer, Sgdb, SgdbError, Storage};

type Map = Arc<Mutex<BTreeMap<Vec<u8>, Vec<u8>>>>;

#[derive(Clone, Default)]
struct SharedStorage {
    map: Map,
}

impl Storage for SharedStorage {
    fn name(&self) -> &'static str {
        "shared"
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

/// Mutação que deve falhar: trocar `saturating_add` por `+` → panic em debug.
#[test]
fn changes_since_u64_max_is_empty() {
    let mut db = Sgdb::open_with_node_id(1, SharedStorage::default()).unwrap();
    db.put(MemoryDoc::new(
        MemoryLayer::L3EpisodicLong,
        "feed/1",
        b"texto".to_vec(),
    ))
    .unwrap();

    let page = db.changes_since(u64::MAX, 10).unwrap();
    assert!(page.changes.is_empty(), "nada existe depois de u64::MAX");
    assert!(page.resolutions.is_empty());
    assert_eq!(page.next_cursor, u64::MAX);
    assert!(!page.more);
}

/// Mutação que deve falhar: remover a inserção do overflow no `clock_index`
/// do rebuild → `keys_for_clock(9, _)` volta vazio após o reopen.
#[test]
fn clock_overflow_entries_are_visible_after_reopen() {
    let backend = SharedStorage::default();
    let mut db = Sgdb::open_with_node_id(1, backend.clone()).unwrap();

    let mut doc = MemoryDoc::new(MemoryLayer::L3EpisodicLong, "feed/2", b"texto".to_vec());
    // 10 nós (1..=9): o NMD1 só carrega 8 slots, o resto vai para overflow.
    for n in 1..=9u8 {
        doc.clock.set_counter(n, 100 + n as u64);
    }
    db.put(doc).unwrap();
    assert!(db
        .keys_for_clock(9, 109)
        .iter()
        .any(|k| k == "md/L3/feed/2"));

    // Reopen: rebuild a partir de storage (NMD1 perde o overflow).
    let db2 = Sgdb::open_with_node_id(1, backend).unwrap();
    let keys = db2.keys_for_clock(9, 109);
    assert!(
        keys.iter().any(|k| k == "md/L3/feed/2"),
        "overflow sumiu do clock_index no reopen: {keys:?}"
    );
}
