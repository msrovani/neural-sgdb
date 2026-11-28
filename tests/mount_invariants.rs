//! Invariantes do fast-mount (AUD-W1-04).
//!
//! `try_mount_index_snapshot` limpava `clock_index`/`sk_clocks`/`sk_ids` e não
//! restaurava `own_clock_watermark`: o primeiro `put` depois do mount tickava
//! 1 e podia reproduzir um `version_id` histórico. O snapshot IDX v2 carrega
//! o watermark e os vínculos versão↔doc.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use neural_sgdb::{MemoryDoc, MemoryLayer, Sgdb, SgdbError, Storage};

type Map = Arc<Mutex<BTreeMap<Vec<u8>, Vec<u8>>>>;

/// Backend compartilhável: o mesmo mapa sobrevive ao `open_with_snapshot`.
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

fn doc(key: &str, payload: &[u8]) -> MemoryDoc {
    MemoryDoc::new(MemoryLayer::L4Semantic, key, payload.to_vec())
}

fn version_of(db: &mut Sgdb, key: &str) -> String {
    db.get(MemoryLayer::L4Semantic, key)
        .unwrap()
        .unwrap()
        .meta
        .unwrap()
        .version_id
}

/// Mutação que deve falhar: remover `self.own_clock_watermark =
/// snap.own_clock_watermark` do mount (o put seguinte reusa `v1`/`v2`).
#[test]
fn mount_then_write_never_reuses_version_id() {
    let backend = SharedStorage::default();
    let mut db = Sgdb::open_with_node_id(1, backend.clone()).unwrap();

    db.put(doc("mount/inv/1", b"a")).unwrap();
    let v1 = version_of(&mut db, "mount/inv/1");
    db.put(doc("mount/inv/1", b"b")).unwrap();
    let v2 = version_of(&mut db, "mount/inv/1");
    assert_ne!(v1, v2, "puts locais geram versões distintas");
    db.persist_index_snapshot(1234).unwrap();

    let mut db2 = Sgdb::open_with_snapshot(1, backend).unwrap();
    // O mount restaura o clock_index: o feed enxerga o corpus montado.
    let page = db2.changes_since(0, 10).unwrap();
    assert!(
        page.changes.iter().any(|c| c.key == "md/L4/mount/inv/1"),
        "changes_since(0) vazio depois do mount: {:?}",
        page.changes
    );

    db2.put(doc("mount/inv/1", b"c")).unwrap();
    let v3 = version_of(&mut db2, "mount/inv/1");
    assert_ne!(v3, v1, "version_id historico reusado");
    assert_ne!(v3, v2, "version_id historico reusado");
}

/// Snapshot v1 (sem watermark) não monta: decode recusa a versão antiga e o
/// `open_with_snapshot` cai no rebuild completo (nunca monta com 0).
#[test]
fn old_snapshot_version_falls_back_to_rebuild() {
    let backend = SharedStorage::default();
    let mut db = Sgdb::open_with_node_id(1, backend.clone()).unwrap();
    db.put(doc("mount/old/1", b"a")).unwrap();
    db.persist_index_snapshot(7).unwrap();

    // Rebaixa o magic de versão do blob IDX1 (chunk 0) para 1.
    {
        let mut map = backend.map.lock().unwrap();
        let key = b"sys/idx/snapshot/p/0000".to_vec();
        let mut blob = map.get(&key).cloned().expect("chunk 0 do snapshot");
        blob[4] = 1;
        map.insert(key, blob);
    }

    let mut db2 = Sgdb::open_with_snapshot(1, backend).unwrap();
    assert_eq!(db2.metrics().index_rebuilds, 1, "v1 deve cair no rebuild");
    assert!(db2
        .get(MemoryLayer::L4Semantic, "mount/old/1")
        .unwrap()
        .is_some());
}
