//! Borda de escrita (AUD-W1-02): uma meta que nao cabe no wire MDM1 tem de ser
//! recusada ANTES de qualquer byte chegar ao storage.
//!
//! O bug original: `MemoryMeta::encode` gravava `len as u16` e o corpo
//! inteiro. Com `scope` > 65.535 o header mentia e todos os campos seguintes
//! deslocavam — a meta ficava ilegivel de forma permanente, e o doc ja tinha
//! sido escrito. Aqui o `put` inteiro falha e o banco continua limpo.

use neural_sgdb::{
    InMemory, MemoryDoc, MemoryLayer, MemoryMeta, ScopeDims, Sgdb, SgdbError,
};

fn meta_with_scope(scope: String) -> MemoryMeta {
    MemoryMeta {
        memory_id: String::from("aabbccddeeff00112233445566778899"),
        version_id: String::from("00112233445566778899aabbccddeeff"),
        source: 1,
        confidence: 1.0,
        importance: 0.5,
        created_tick: 1,
        parent_ids: Vec::new(),
        clock_overflow: Vec::new(),
        last_reinforced: 0,
        scope,
        entities: Vec::new(),
        content_type: None,
        scope_dims: ScopeDims::new(),
        model_id: String::new(),
        authority: 0,
    }
}

#[test]
fn put_rejects_oversized_scope_without_writing() {
    let mut db = Sgdb::open(InMemory::new()).unwrap();
    let mut doc = MemoryDoc::new(MemoryLayer::L4Semantic, "bound/001", vec![1, 2, 3]);
    doc.meta = Some(meta_with_scope("s".repeat(u16::MAX as usize + 1)));

    match db.put(doc) {
        Err(SgdbError::Invalid(msg)) => assert_eq!(msg, "scope too long"),
        other => panic!("esperava Invalid(\"scope too long\"), veio {other:?}"),
    }

    // Nada foi gravado: nem o doc, nem a meta, e o indice segue consistente.
    assert!(db
        .get(MemoryLayer::L4Semantic, "bound/001")
        .unwrap()
        .is_none());
    let issues = db.validate();
    assert!(issues.is_empty(), "validate deve ficar limpo: {issues:?}");

    // O limite exato continua aceito (u16::MAX bytes).
    let mut ok = MemoryDoc::new(MemoryLayer::L4Semantic, "bound/001", vec![1, 2, 3]);
    ok.meta = Some(meta_with_scope("s".repeat(u16::MAX as usize)));
    assert!(db.put(ok).is_ok(), "no limite u16 ainda cabe");
}
