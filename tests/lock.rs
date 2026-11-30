//! AUD-W2-04 — `single_writer` deixa de ser promessa de doc e vira invariante:
//! um lock exclusivo por DB, com `AlreadyLocked` acionável e liberação no Drop.

#![cfg(feature = "file-storage")]

use neural_sgdb::storage::{ErrorCode, FileStorage, SgdbError};
use neural_sgdb::Sgdb;

fn tmp(name: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!("nsgdb-lock-{}-{name}", std::process::id()));
    cleanup(&p);
    p
}

fn lock_path(db: &std::path::Path) -> std::path::PathBuf {
    let name = db.file_name().unwrap().to_string_lossy().into_owned();
    db.with_file_name(format!("{name}.lock"))
}

fn cleanup(db: &std::path::Path) {
    let _ = std::fs::remove_file(db);
    let name = db.file_name().unwrap().to_string_lossy().into_owned();
    let _ = std::fs::remove_file(db.with_file_name(format!("{name}.idx")));
    let _ = std::fs::remove_file(lock_path(db));
}

/// Dois writers no mesmo path: o segundo `open` falha antes de tocar no log e
/// o primeiro continua dono do DB (inclusive depois de `compact`).
#[test]
fn second_open_fails_with_already_locked() {
    let path = tmp("second.db");
    let mut first = Sgdb::open(FileStorage::open(&path).unwrap()).unwrap();
    first.remember_episodic("u", "primeiro writer", 1).unwrap();
    assert!(lock_path(&path).exists(), "open cria o .lock");

    let err = match FileStorage::open(&path) {
        Ok(_) => panic!("segundo open no mesmo path deveria falhar"),
        Err(e) => e,
    };
    assert_eq!(err, SgdbError::AlreadyLocked);
    assert_eq!(err.code(), ErrorCode::Storage);
    assert!(err.to_string().contains("already locked"), "{err}");

    // O primeiro NÃO perde o DB: segue escrevendo e o compact mantém o lock.
    first
        .remember_episodic("u", "segundo doc do dono", 2)
        .unwrap();
    first.compact().unwrap();
    assert!(!first.scan_prefix("md/").unwrap().is_empty());
    assert_eq!(
        FileStorage::open(&path).err(),
        Some(SgdbError::AlreadyLocked),
        "compact não solta o lock (o lock é do DB, não do arquivo)"
    );
    drop(first);
    cleanup(&path);
}

/// `Drop` libera: outro processo/handle abre o mesmo DB depois e vê os dados.
#[test]
fn lock_is_released_on_drop() {
    let path = tmp("drop.db");
    {
        let mut db = Sgdb::open(FileStorage::open(&path).unwrap()).unwrap();
        db.remember_episodic("u", "sobrevive ao reopen", 1).unwrap();
        assert!(lock_path(&path).exists());
    }
    assert!(!lock_path(&path).exists(), "Drop remove o .lock");

    let mut db2 = Sgdb::open(FileStorage::open(&path).unwrap()).unwrap();
    assert!(!db2.scan_prefix("md/").unwrap().is_empty());
    drop(db2);
    cleanup(&path);
}

/// Lock de um PID morto (crash sem `Drop`) é reclamado uma vez — sem isso um
/// kill -9 deixaria o DB inutilizável para sempre.
#[test]
fn stale_lock_from_dead_pid_is_reclaimed() {
    let path = tmp("stale.db");
    // PID que não existe em nenhum alvo realista (u32::MAX - 1).
    std::fs::write(lock_path(&path), format!("{}\n", u32::MAX - 1)).unwrap();
    let db = match FileStorage::open(&path) {
        Ok(db) => db,
        Err(e) => panic!("lock obsoleto deveria ser reclamado, veio {e:?}"),
    };
    drop(db);
    assert!(!lock_path(&path).exists());
    cleanup(&path);
}
