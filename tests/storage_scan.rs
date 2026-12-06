//! AUDIT-1.8.3 D-4 — o rebuild do índice no `open` faz STREAMING.
//!
//! `scan_prefix` devolve `Vec<(Vec<u8>, Vec<u8>)>` (uma alocação de key+valor
//! por doc); `scan_prefix_visit` entrega `(&key, &val)` doc a doc. O `open`
//! de um DB grande tinha o clone como custo escondido. O teste conta as duas
//! chamadas: o prefixo `md/` tem de passar pelo `visit`, e nunca pelo clone.
#![cfg(feature = "file-storage")]

use std::sync::{Arc, Mutex};

use neural_sgdb::storage::VisitFn;
use neural_sgdb::{FileStorage, Sgdb, SgdbError, Storage};

#[derive(Default)]
struct Counts {
    visits: Vec<Vec<u8>>,
    clones: Vec<Vec<u8>>,
}

struct Counting {
    inner: FileStorage,
    counts: Arc<Mutex<Counts>>,
}

impl Storage for Counting {
    fn name(&self) -> &'static str {
        "counting"
    }
    fn used_bytes(&self) -> Option<u64> {
        self.inner.used_bytes()
    }
    fn put(&mut self, key: &[u8], val: &[u8]) -> Result<(), SgdbError> {
        self.inner.put(key, val)
    }
    fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>, SgdbError> {
        self.inner.get(key)
    }
    fn scan_prefix(&mut self, prefix: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>, SgdbError> {
        self.counts.lock().unwrap().clones.push(prefix.to_vec());
        self.inner.scan_prefix(prefix)
    }
    fn scan_prefix_visit(
        &mut self,
        prefix: &[u8],
        visit: &mut VisitFn<'_>,
    ) -> Result<(), SgdbError> {
        self.counts.lock().unwrap().visits.push(prefix.to_vec());
        self.inner.scan_prefix_visit(prefix, visit)
    }
    fn delete(&mut self, key: &[u8]) -> Result<(), SgdbError> {
        self.inner.delete(key)
    }
}

fn tmp_db(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join("neural_sgdb_scan");
    let _ = std::fs::create_dir_all(&dir);
    let p = dir.join(name);
    let _ = std::fs::remove_file(&p);
    let _ = std::fs::remove_file(p.with_extension("idx"));
    let _ = std::fs::remove_file(p.with_extension("lock"));
    p
}

#[test]
fn open_rebuild_streams_md_prefix_instead_of_cloning() {
    let path = tmp_db("stream.db");
    {
        let mut db = Sgdb::open(FileStorage::open(&path).unwrap()).unwrap();
        for i in 0..16 {
            db.remember_text_with(
                &format!("d/{i:02}"),
                "memoria de teste para o rebuild",
                neural_sgdb::RememberOptions::default(),
            )
            .unwrap();
        }
    } // drop: fecha handles e grava o índice

    let counts = Arc::new(Mutex::new(Counts::default()));
    let storage = Counting {
        inner: FileStorage::open(&path).unwrap(),
        counts: Arc::clone(&counts),
    };
    let _db = Sgdb::open(storage).unwrap();
    let c = counts.lock().unwrap();

    assert!(
        c.visits.iter().any(|p| p == b"md/"),
        "o rebuild tem de fazer streaming de md/ via scan_prefix_visit (visits={:?})",
        c.visits
    );
    assert!(
        !c.clones.iter().any(|p| p == b"md/"),
        "rebuild de md/ NAO pode clonar key+valor por doc (clones={:?})",
        c.clones
    );
    let _ = std::fs::remove_file(&path);
}
