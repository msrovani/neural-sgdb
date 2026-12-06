//! Fuzz determinístico dos parsers de storage (AUDIT-1.8.3 A-15c).
//!
//! `src/wire_fuzz.rs` cobre os 11 tipos de wire; o parser do append-log
//! (`FileStorage`) e o do volume TKLV (`TickvFile`) nunca tinham um alvo
//! próprio. Aqui: bytes válidos → N corrupções/truncamentos determinísticos
//! (LCG) → `open` pode devolver `Ok` ou `Err`, mas **nunca** pode panicar; se
//! abrir, `get`/`scan_prefix` também respondem sem panic.
//!
//! Mutação que falha: trocar um `checked_add`/bounds-check do parser por
//! aritmética crua (o teste passa a panicar).

#![cfg(feature = "file-storage")]

use neural_sgdb::{FileStorage, Storage, TickvFile};

fn lcg(state: &mut u64) -> u8 {
    *state = state
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(1_442_695_040_888_963_407);
    (*state >> 33) as u8
}

fn tmp(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join("neural_sgdb_test");
    let _ = std::fs::create_dir_all(&dir);
    let p = dir.join(name);
    let _ = std::fs::remove_file(&p);
    p
}

/// Corrompe e trunca `good` de forma determinística e roda `probe` sobre o
/// arquivo resultante, exigindo que nada panique.
fn sweep(good: &[u8], path: &std::path::Path, mut probe: impl FnMut(&std::path::Path)) {
    let mut st = 0x1234_5678_9abc_def0u64;
    for round in 0..48u32 {
        let mut data = good.to_vec();
        let n = (lcg(&mut st) % 8 + 1) as usize;
        for _ in 0..n {
            if data.is_empty() {
                break;
            }
            let at = (lcg(&mut st) as usize * 251 + lcg(&mut st) as usize) % data.len();
            data[at] ^= lcg(&mut st) | 1;
        }
        if round % 3 == 0 {
            // truncamento: o parser não pode ler além do arquivo
            let cut = data.len().saturating_sub(lcg(&mut st) as usize);
            data.truncate(cut);
        }
        std::fs::write(path, &data).unwrap();
        probe(path);
    }
}

#[test]
fn filestorage_parser_never_panics_on_corrupt_bytes() {
    let p = tmp("fuzz_a15_fs.db");
    {
        let mut s = FileStorage::open(&p).unwrap();
        for i in 0..32u8 {
            s.put(format!("k/{i:02}").as_bytes(), &[i; 24]).unwrap();
        }
    }
    let good = std::fs::read(&p).unwrap();
    sweep(&good, &p, |path| {
        if let Ok(mut s) = FileStorage::open(path) {
            // Se o recovery aceitou o arquivo, as leituras respondem sem panic.
            let _ = s.get(b"k/00");
            let _ = s.scan_prefix(b"k/");
        }
    });
    let _ = std::fs::remove_file(&p);
    let _ = std::fs::remove_file(p.with_extension("db.idx"));
    let _ = std::fs::remove_file(p.with_file_name("fuzz_a15_fs.db.lock"));
}

#[test]
fn tickv_parser_never_panics_on_corrupt_bytes() {
    let p = tmp("fuzz_a15_tk.tk");
    {
        let mut s = TickvFile::open(&p).unwrap();
        for i in 0..32u8 {
            s.put(format!("k/{i:02}").as_bytes(), &[i; 24]).unwrap();
        }
        s.sync_durable().unwrap();
    }
    let good = std::fs::read(&p).unwrap();
    sweep(&good, &p, |path| {
        if let Ok(mut s) = TickvFile::open(path) {
            let _ = s.get(b"k/00");
            let _ = s.scan_prefix(b"k/");
            let _ = s.checkpoint();
        }
    });
    let _ = std::fs::remove_file(&p);
}
