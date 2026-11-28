//! Feed incremental (AUD-W1-09).
//!
//! (a) `since + 1` estourava em `u64::MAX`; (b) o rebuild ignorava o
//! `clock_overflow` da meta, então docs com contador além do 8º nó sumiam de
//! `export_delta`/`keys_for_clock` após restart.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use neural_sgdb::{MemoryDoc, MemoryLayer, Sgdb, SgdbError, Storage};

/// AUD-W2-01 — backend que CONTA leituras: o feed tem de ser O(página), não
/// O(corpus). `get` e cada linha de `scan_prefix` contam.
#[derive(Clone, Default)]
struct CountingStorage {
    map: Map,
    reads: Arc<Mutex<usize>>,
}

impl CountingStorage {
    fn reads(&self) -> usize {
        *self.reads.lock().unwrap()
    }
}

impl Storage for CountingStorage {
    fn name(&self) -> &'static str {
        "counting"
    }

    fn put(&mut self, k: &[u8], v: &[u8]) -> Result<(), SgdbError> {
        self.map.lock().unwrap().insert(k.to_vec(), v.to_vec());
        Ok(())
    }

    fn get(&mut self, k: &[u8]) -> Result<Option<Vec<u8>>, SgdbError> {
        *self.reads.lock().unwrap() += 1;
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
        *self.reads.lock().unwrap() += rows.len();
        Ok(rows)
    }

    fn delete(&mut self, k: &[u8]) -> Result<(), SgdbError> {
        self.map.lock().unwrap().remove(k);
        Ok(())
    }
}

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

/// AUD-W2-01 — mutação que deve falhar: remover o corte em `limit+1` do
/// `clock_index` (o feed volta a ler a meta de TODOS os docs após `since`:
/// 1.000 leituras em vez de ~12).
#[test]
fn feed_page_does_not_materialize_corpus() {
    let backend = CountingStorage::default();
    let mut db = Sgdb::open_with_node_id(1, backend.clone()).unwrap();
    for i in 0..1_000u32 {
        let key = format!("feed/page/{i:04}");
        db.put(MemoryDoc::new(
            MemoryLayer::L3EpisodicLong,
            &key,
            b"texto".to_vec(),
        ))
        .unwrap();
    }
    let before = backend.reads();
    let page = db.changes_since(0, 10).unwrap();
    let reads = backend.reads() - before;

    assert_eq!(page.changes.len(), 10, "uma página de 10");
    assert!(page.more, "há mais páginas");
    assert!(
        reads <= 40,
        "feed paginado deve ler O(página), não O(corpus): {reads} leituras"
    );

    // O cursor avança e a página seguinte não repete o que já veio.
    let next = db.changes_since(page.next_cursor, 10).unwrap();
    let first: Vec<&str> = page.changes.iter().map(|c| c.key.as_str()).collect();
    assert!(next
        .changes
        .iter()
        .all(|c| !first.contains(&c.key.as_str())));
}

/// AUD-W2-01 — resoluções têm `since`/`limit` próprios (índice por tick), sem
/// varrer `sys/resolution/` inteiro, e o cursor não perde nem repete records.
#[test]
fn resolution_feed_paginates_with_since() {
    let backend = SharedStorage::default();
    let mut db = Sgdb::open_with_node_id(1, backend.clone()).unwrap();
    // L4: cada overwrite da MESMA key com versão nova gera um ResolutionRecord.
    for round in 0..6u8 {
        let mut doc = MemoryDoc::new(
            MemoryLayer::L4Semantic,
            "feed/res",
            alloc_vec(round as f32),
        );
        doc.clock.set_counter(1, 10 + round as u64);
        db.put(doc).unwrap();
    }
    let all = db.changes_since_with(0, 100, true).unwrap();
    // 6 puts = 1 criação + 5 overwrites (o 1o não tem versão anterior).
    assert_eq!(all.resolutions.len(), 5, "uma resolução por overwrite");
    assert_eq!(all.next_cursor, all.resolutions.last().unwrap().tick);

    // Página de 1 resolução: avança o cursor e cobre todas exatamente uma vez.
    let mut seen = Vec::new();
    let mut cursor = 0u64;
    loop {
        let page = db.changes_since_with(cursor, 1, true).unwrap();
        assert!(page.resolutions.len() <= 1, "limit=1 vale para resoluções");
        if page.resolutions.is_empty() && page.changes.is_empty() {
            break;
        }
        for r in &page.resolutions {
            seen.push(r.tick);
        }
        assert!(page.next_cursor > cursor, "cursor sempre avança");
        cursor = page.next_cursor;
        if !page.more {
            break;
        }
    }
    seen.sort_unstable();
    seen.dedup();
    assert_eq!(seen.len(), 5, "todas as resoluções passaram pelo feed: {seen:?}");

    // `since` no topo: nada depois.
    let tail = db.changes_since_with(cursor, 10, true).unwrap();
    assert!(tail.resolutions.is_empty());
}

fn alloc_vec(bias: f32) -> Vec<u8> {
    // Vetor 4-dim determinístico (o payload NMD1 é o vetor f32 LE).
    let mut v = Vec::new();
    for i in 0..4 {
        v.extend_from_slice(&(bias + i as f32).to_le_bytes());
    }
    v
}
