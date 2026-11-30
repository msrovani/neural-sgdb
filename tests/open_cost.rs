//! AUD-W2-02 — abrir um DB consistente é read-only.
//!
//! Mutação que deve falhar: restaurar a re-escrita de `sys/version/<vid>` para
//! cada meta em `rebuild_indices_from_storage` → `put > 0` e o log
//! append-only do `FileStorage` cresce a cada restart.

// O gate no_std roda `cargo test --no-default-features`: sem `file-storage`
// este binario de teste nao compila (mesma regra do resto do repo).
#![cfg(feature = "file-storage")]

use std::sync::{Arc, Mutex};

use neural_sgdb::{FileStorage, MemoryDoc, MemoryLayer, Sgdb, SgdbError, Storage};

type Map = Arc<Mutex<std::collections::BTreeMap<Vec<u8>, Vec<u8>>>>;

/// Backend em memória que conta `put`s.
#[derive(Clone, Default)]
struct CountingStorage {
    map: Map,
    puts: Arc<Mutex<usize>>,
    bytes: Arc<Mutex<usize>>,
}

impl CountingStorage {
    fn puts(&self) -> usize {
        *self.puts.lock().unwrap()
    }
    fn bytes(&self) -> usize {
        *self.bytes.lock().unwrap()
    }
}

impl Storage for CountingStorage {
    fn name(&self) -> &'static str {
        "counting"
    }

    fn put(&mut self, k: &[u8], v: &[u8]) -> Result<(), SgdbError> {
        *self.puts.lock().unwrap() += 1;
        *self.bytes.lock().unwrap() += k.len() + v.len();
        self.map.lock().unwrap().insert(k.to_vec(), v.to_vec());
        Ok(())
    }

    fn get(&mut self, k: &[u8]) -> Result<Option<Vec<u8>>, SgdbError> {
        Ok(self.map.lock().unwrap().get(k).cloned())
    }

    fn scan_prefix(&mut self, p: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>, SgdbError> {
        let rows: Vec<(Vec<u8>, Vec<u8>)> = self
            .map
            .lock()
            .unwrap()
            .range(p.to_vec()..)
            .take_while(|(k, _)| k.starts_with(p))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        Ok(rows)
    }

    fn delete(&mut self, k: &[u8]) -> Result<(), SgdbError> {
        self.map.lock().unwrap().remove(k);
        Ok(())
    }
}

/// Segundo `open` não escreve nada e não muda o que `lineage`/`explain` veem.
#[test]
fn reopen_writes_nothing() {
    let backend = CountingStorage::default();
    {
        let mut db = Sgdb::open_with_node_id(1, backend.clone()).unwrap();
        for round in 0..3u8 {
            let mut doc = MemoryDoc::new(MemoryLayer::L4Semantic, "open/cost/a", vec![round; 16]);
            doc.clock.set_counter(1, 10 + round as u64);
            db.put(doc).unwrap();
        }
        db.put(MemoryDoc::new(
            MemoryLayer::L3EpisodicLong,
            "open/cost/b",
            vec![7u8; 16],
        ))
        .unwrap();
    }

    let before_puts = backend.puts();
    let before_bytes = backend.bytes();
    let mut db = Sgdb::open_with_node_id(1, backend.clone()).unwrap();
    assert_eq!(
        backend.puts() - before_puts,
        0,
        "open de um DB consistente não pode gravar (nem reescrever sys/version/)"
    );
    assert_eq!(backend.bytes(), before_bytes);

    // Paridade: os derivados de `sys/version/` continuam iguais.
    let lineage = db.lineage("open/cost/a").unwrap();
    assert!(lineage.len() >= 3, "cadeia de overwrites preservada");
    let ex = db.explain("open/cost/a").unwrap();
    assert!(
        ex.key.contains("open/cost/a"),
        "explain resolve a key: {}",
        ex.key
    );
    assert!(db
        .get(MemoryLayer::L3EpisodicLong, "open/cost/b")
        .unwrap()
        .is_some());
}

/// O log append-only do `FileStorage` tem o MESMO tamanho depois do reopen
/// (nada de N records novos nem compact disparado).
#[test]
fn reopen_does_not_grow_file() {
    let mut path = std::env::temp_dir();
    path.push(format!(
        "nsgdb-open-cost-{}-{}.bin",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::remove_file(&path);

    {
        let mut db = Sgdb::open_with_node_id(1, FileStorage::open(&path).unwrap()).unwrap();
        for round in 0..3u8 {
            let mut doc = MemoryDoc::new(MemoryLayer::L4Semantic, "open/file/a", vec![round; 16]);
            doc.clock.set_counter(1, 10 + round as u64);
            db.put(doc).unwrap();
        }
        db.put(MemoryDoc::new(
            MemoryLayer::L3EpisodicLong,
            "open/file/b",
            vec![1u8; 16],
        ))
        .unwrap();
    }
    let size = std::fs::metadata(&path).unwrap().len();

    let mut db = Sgdb::open_with_node_id(1, FileStorage::open(&path).unwrap()).unwrap();
    assert!(db
        .get(MemoryLayer::L3EpisodicLong, "open/file/b")
        .unwrap()
        .is_some());
    drop(db);
    let after = std::fs::metadata(&path).unwrap().len();
    let _ = std::fs::remove_file(&path);
    assert_eq!(after, size, "reopen não pode anexar records ao log");
}
