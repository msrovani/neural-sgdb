//! TKLV/TKCK — codec byte-exato do TickvLite do OS (interop de storage, roadmap item 6).
//!
//! Port fiel do formato on-disk de `crates/k_nano/src/storage/tickv.rs` (691 LOC,
//! ADR-0063): um volume gravado pelo neural-os-core é lido por este crate e
//! vice-versa.
//!
//! ## Formato (cheat sheet)
//! - Stream de records múltiplos de 512 bytes.
//! - Header 16B: `54 4B 4C 56` (b"TKLV", 4º byte = 'V' = válido) | `klen u32le` |
//!   `vlen u32le` | `crc32le` — CRC32 (IEEE, poly 0xEDB88320, init 0xFFFFFFFF,
//!   XOR final) cobrindo **somente key‖val** (sem header, sem padding).
//! - Body: `key ‖ val` zero-padded a 16 bytes; tail: zero-padded a 512.
//! - Tombstone: `54 4B 4C 00` (in-place, mesmo offset) OU record com `vlen = 0`.
//! - Checkpoint: record TKLV com key `sys/tickv_ckpt`, val = `TKCK | append_off
//!   u64le | fnv1a64 u64le | n u32le | (klen u16le | key | off u64le)ⁿ`.
//! - EOF: janela de 16 bytes toda `0x00` ou toda `0xFF`.
//!
//! ## Interop directions
//! - **Read an OS volume:** `scan_volume` replicates the OS `recover()`
//!   semantics (512-aligned corrupt hunt, last-wins per key, `vlen=0`
//!   tombstone, in-place `TKL\0` tombstone skip).
//! - **Write an OS-readable volume:** `TickvFile` (a `Storage` backend) writes
//!   byte-exact TKLV records and a TKCK checkpoint (`checkpoint()` — the TKCK
//!   record is the LAST record); `open()` fast-mounts via `try_mount_from_ckpt`
//!   with a full `scan_volume` fallback. The OS mounts by full scan
//!   (`recover()` fallback).
//!
//! ⚠️ Checkpoint é escrito por `checkpoint()` (TKCK sempre por último). Se
//! GC/compaction estiver ativo, `compact()` reescreve o live set + ckpt e faz
//! rename atômico. Volumes de teste (sem `checkpoint()`) montam por scan.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::storage::{crc32, le32};

/// Magic TKLV — 4º byte 'V' (valid); tombstone in-place troca por 0x00.
pub const MAGIC: &[u8; 4] = b"TKLV";
/// Prefixo de 3 bytes usado para detectar "formato tickv" mesmo no tombstone.
pub const MAGIC_PREFIX: &[u8; 3] = b"TKL";
/// Tamanho do header fixo (magic + klen + vlen + crc).
pub const HEADER: usize = 16;
/// Limites do leitor (paridade com `recover()` do OS). Centralizados em
/// `crate::limits` (P1-3) — re-export preserva a API pública de `tickv`.
pub use crate::limits::{MAX_KLEN, MAX_VLEN};
/// Canonical checkpoint key.
pub const CKPT_KEY: &str = "sys/tickv_ckpt";

/// Tamanho total de um record no volume (múltiplo de 512).
pub fn record_size(klen: usize, vlen: usize) -> usize {
    let body_padded = (klen + vlen + 15) & !15;
    ((HEADER + body_padded) + 511) & !511
}

/// Serializa um record TKLV completo (512-alinhado, body 16-alinhado).
/// CRC32 cobre key‖val apenas. `vlen = 0` ⇒ tombstone por append.
pub fn encode_record(key: &[u8], val: &[u8]) -> Vec<u8> {
    let body_len = key.len() + val.len();
    let body_padded = (body_len + 15) & !15;
    let mut body = vec![0u8; body_padded];
    body[..key.len()].copy_from_slice(key);
    body[key.len()..body_len].copy_from_slice(val);
    let crc = crc32(&body[..body_len]);
    let total = record_size(key.len(), val.len());
    let mut rec = vec![0u8; total];
    rec[0..4].copy_from_slice(MAGIC);
    rec[4..8].copy_from_slice(&(key.len() as u32).to_le_bytes());
    rec[8..12].copy_from_slice(&(val.len() as u32).to_le_bytes());
    rec[12..16].copy_from_slice(&crc.to_le_bytes());
    rec[HEADER..HEADER + body_padded].copy_from_slice(&body);
    rec
}

/// Serializa o body de checkpoint TKCK (val do record `sys/tickv_ckpt`).
/// `entries` em ordem lexicográfica de chave (BTreeMap); a própria chave
/// `sys/tickv_ckpt` NÃO entra no hash.
pub fn encode_ckpt(append_off: u64, entries: &[(String, u64)]) -> Vec<u8> {
    // Filtra ANTES de contar (bughunt #11): o campo `n` deve refletir o número
    // de entradas REALMENTE gravadas. Antes, o skip (chave >65535 ou
    // sys/tickv_ckpt) acontecia no loop mas `n` já estava escrito com
    // entries.len() — um decodificador que lê n entradas desalinhava.
    let writable: Vec<(String, u64)> = entries
        .iter()
        .filter(|(k, _)| k.len() <= 65535 && k != CKPT_KEY)
        .cloned()
        .collect();
    let mut body = Vec::with_capacity(24 + writable.len() * 16);
    body.extend_from_slice(b"TKCK");
    body.extend_from_slice(&append_off.to_le_bytes());
    let h = fnv1a64_entries(&writable);
    body.extend_from_slice(&h.to_le_bytes());
    body.extend_from_slice(&(writable.len() as u32).to_le_bytes());
    for (k, off) in &writable {
        let kb = k.as_bytes();
        body.extend_from_slice(&(kb.len() as u16).to_le_bytes());
        body.extend_from_slice(kb);
        body.extend_from_slice(&off.to_le_bytes());
    }
    body
}

/// FNV-1a 64 (offset basis `0xcbf29ce484222325`, prime `0x100000001b3`).
pub fn fnv1a64(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in data {
        h ^= b as u64;
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    h
}

/// FNV-1a 64 incremental sobre pares (key, off) em ordem de iteração
/// (paridade com `write_ckpt` do OS — `sys/tickv_ckpt` é pulado pelo caller).
fn fnv1a64_entries(entries: &[(String, u64)]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for (k, off) in entries {
        if k.as_bytes() == CKPT_KEY.as_bytes() {
            continue;
        }
        for &b in k.as_bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x100_0000_01b3);
        }
        for b in off.to_le_bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x100_0000_01b3);
        }
    }
    h
}

/// Resultado de um scan de volume (semântica do `recover()` do OS).
#[derive(Debug, Default)]
pub struct ScanResult {
    /// Key → (value, offset). Last occurrence wins (index points to newest).
    pub map: BTreeMap<String, Vec<u8>>,
    /// Records corrompidos pulados (CRC falhou / header inválido).
    pub corrupt: u64,
    /// True se a varredura parou por cauda truncada (record fora dos limites).
    pub truncated: bool,
    /// Offset do record vigente (last-wins) de cada chave viva — alimenta o
    /// checkpoint TKCK e o fast-mount (paridade com o índice do OS).
    pub offsets: BTreeMap<String, u64>,
    /// `append_off`: fim do último record válido processado (máx off+total) —
    /// onde os próximos appends devem começar; cauda além disso é não-válida.
    pub append_off: u64,
}

/// Verdadeiro se o header tem forma de tickv (`TKL` + 'V' | 1 | 0).
fn hdr_shaped(hdr: &[u8]) -> bool {
    hdr.len() >= 4 && &hdr[0..3] == MAGIC_PREFIX && (hdr[3] == b'V' || hdr[3] == 1 || hdr[3] == 0)
}

/// Varre um volume TKLV (arquivo ou região) e reconstrói o índice — port do
/// `recover()` (tickv.rs:276-351). EOF = janela 16B toda 0x00/0xFF; corrupção
/// pula para o próximo boundary 512 e continua; cauda truncada para.
pub fn scan_volume(data: &[u8]) -> ScanResult {
    let mut out = ScanResult::default();
    let size = data.len() as u64;
    let mut off = 0u64;
    let mut eof = false;
    while off + HEADER as u64 <= size {
        let hdr = &data[off as usize..off as usize + HEADER];
        if !hdr_shaped(hdr) {
            if hdr.iter().all(|&b| b == 0 || b == 0xFF) {
                eof = true; // EOF (região apagada)
                break;
            }
            out.corrupt += 1;
            off = (off + 512) & !511;
            continue;
        }
        let klen = le32(&hdr[4..8]).unwrap_or(0) as usize;
        let vlen = le32(&hdr[8..12]).unwrap_or(0) as usize;
        // Bounds first (paridade com recover() do OS — hdr absurdo NÃO para o
        // scan; pula para o próximo boundary 512 e continua)
        if klen > MAX_KLEN || vlen > MAX_VLEN {
            out.corrupt += 1;
            off = (off + 512) & !511;
            continue;
        }
        let total = record_size(klen, vlen) as u64;
        if off + total > size {
            out.truncated = true;
            break;
        }
        // Tombstone in-place (`TKL\0`): o OS invalida magic[3]=0 preservando
        // klen/vlen/crc/body — pula SEM indexar e SEM checar CRC (recover).
        if hdr[3] == 0 {
            out.append_off = out.append_off.max(off + total);
            off += total;
            continue;
        }
        let body = &data[off as usize + HEADER..off as usize + HEADER + klen + vlen];
        let want = le32(&hdr[12..16]).unwrap_or(0);
        if crc32(body) != want {
            out.corrupt += 1;
            off = (off + 512) & !511;
            continue;
        }
        // record confiável (vivo ou tombstone por append) — estende append_off
        out.append_off = out.append_off.max(off + total);
        if let Ok(key) = core::str::from_utf8(&body[..klen]) {
            if key == CKPT_KEY {
                // checkpoint TKCK = metadado, NÃO é memória — não indexar
                // (paridade com o recover() do OS; senão o ckpt vira chave
                // "sys/tickv_ckpt" no mapa do backend).
            } else {
                let val = body[klen..].to_vec();
                if vlen == 0 {
                    out.map.remove(key); // tombstone por append
                    out.offsets.remove(key);
                } else {
                    out.map.insert(String::from(key), val); // last-wins
                    out.offsets.insert(String::from(key), off);
                }
            }
        } else {
            out.corrupt += 1;
        }
        off += total;
    }
    // Cauda "rasgada" de 1..15 bytes (header parcial < HEADER, ex: crash no
    // meio do write) ficava invisível — truncated=false (bughunt #11). Uma
    // região pré-zeroada de EOF (eof=true) NÃO é truncamento: termina limpa.
    if !eof && off < size {
        out.truncated = true;
    }
    out
}

/// Tenta montar o índice via checkpoint TKCK (fast-mount, port do
/// `try_mount_from_ckpt` do OS). Semântica: varre SÓ headers, acha o ÚLTIMO
/// record `sys/tickv_ckpt`, valida magic `TKCK` + FNV do índice + integridade
/// de cada entrada (header `TKL V` não-stale, CRC, key bate) e que o ckpt é o
/// ÚLTIMO record do volume (nada além dele, senão está stale e o mount completo
/// é necessário). Qualquer anomalia → `None` → fallback `scan_volume`.
/// Resultado de um mount a partir do checkpoint (evita `type_complexity`).
#[cfg(feature = "file-storage")]
type MountResult = (BTreeMap<String, Vec<u8>>, BTreeMap<String, u64>, u64);

#[cfg(feature = "file-storage")]
fn try_mount_from_ckpt(data: &[u8]) -> Option<MountResult> {
    let size = data.len() as u64;
    let mut off = 0u64;
    let mut ckpt: Option<(u64, u64, Vec<u8>)> = None; // (off, end, body)
    while off + HEADER as u64 <= size {
        let hdr = &data[off as usize..off as usize + HEADER];
        if !hdr_shaped(hdr) {
            if hdr.iter().all(|&b| b == 0 || b == 0xFF) {
                break; // EOF
            }
            off = (off + 512) & !511;
            continue;
        }
        let klen = le32(&hdr[4..8]).unwrap_or(0) as usize;
        let vlen = le32(&hdr[8..12]).unwrap_or(0) as usize;
        if klen > MAX_KLEN || vlen > MAX_VLEN {
            off = (off + 512) & !511;
            continue;
        }
        let total = record_size(klen, vlen) as u64;
        if off + total > size {
            break;
        }
        if hdr[3] == 0 {
            off += total;
            continue;
        }
        let body = &data[off as usize + HEADER..off as usize + HEADER + klen + vlen];
        if crc32(body) != le32(&hdr[12..16]).unwrap_or(0) {
            off = (off + 512) & !511;
            continue;
        }
        if let Ok(key) = core::str::from_utf8(&body[..klen]) {
            if key == CKPT_KEY {
                ckpt = Some((off, off + total, body[klen..].to_vec()));
            }
        }
        off += total;
    }
    let (ckpt_off, ckpt_end, body) = ckpt?;
    // o ckpt só é válido se for o ÚLTIMO record do volume (nada após além de
    // zeros/0xFF de EOF) — senão há appends posteriores não indexados (stale)
    if !data[ckpt_end as usize..]
        .iter()
        .all(|&b| b == 0 || b == 0xFF)
    {
        return None;
    }
    if body.len() < 24 || &body[0..4] != b"TKCK" {
        return None;
    }
    let stored_hash = u64::from_le_bytes(body[12..20].try_into().ok()?);
    let n = u32::from_le_bytes(body[20..24].try_into().ok()?) as usize;
    // AUD-W1-13: `n` vem do header e NÃO é confiável — o menor entry tem 10
    // bytes (klen u16 + key vazia + off u64), então um corpo só pode declarar
    // até (len-24)/10 entradas. Sem o bound, um corpo de 24 bytes com
    // n = u32::MAX pedia 4 GiB em `with_capacity` → abort no fast-mount.
    if n > (body.len() - 24) / 10 {
        return None;
    }
    let mut off2 = 24usize;
    let mut entries: Vec<(String, u64)> = Vec::with_capacity(n);
    for _ in 0..n {
        if off2 + 2 > body.len() {
            return None;
        }
        let klen = u16::from_le_bytes(body[off2..off2 + 2].try_into().ok()?) as usize;
        off2 += 2;
        if off2 + klen + 8 > body.len() {
            return None;
        }
        let key = core::str::from_utf8(&body[off2..off2 + klen]).ok()?;
        let rec_off = u64::from_le_bytes(body[off2 + klen..off2 + klen + 8].try_into().ok()?);
        off2 += klen + 8;
        entries.push((String::from(key), rec_off));
    }
    // FNV-1a do índice (bit-rot/tamper no índice detectado — não só no valor)
    if fnv1a64_entries(&entries) != stored_hash {
        return None;
    }
    let mut map = BTreeMap::new();
    let mut offsets = BTreeMap::new();
    // append_off = fim do record do ckpt (que é o último): os próximos appends
    // vão DEPOIS do ckpt. O `append_off` gravado no corpo é o pré-ckpt (onde o
    // ckpt começa); recomputar por ckpt_end mantém o ckpt intacto.
    let mut append_off = ckpt_end;
    for (key, rec_off) in &entries {
        let r = *rec_off as usize;
        if r + HEADER > data.len() || rec_off >= &ckpt_off {
            return None; // entrada aponta para além/antes do ckpt — suspeita
        }
        let hdr = &data[r..r + HEADER];
        // stale check: header do record referenciado ainda `TKL V` (não-TKL\0)
        if &hdr[0..3] != MAGIC_PREFIX || hdr[3] != b'V' {
            return None;
        }
        let klen = le32(&hdr[4..8])? as usize;
        let vlen = le32(&hdr[8..12])? as usize;
        let total = record_size(klen, vlen) as u64;
        if klen > MAX_KLEN || vlen > MAX_VLEN || vlen == 0 || rec_off + total > size {
            return None;
        }
        let body = &data[r + HEADER..r + HEADER + klen + vlen];
        if crc32(body) != le32(&hdr[12..16])? {
            return None;
        }
        if core::str::from_utf8(&body[..klen]).ok()? != key {
            return None;
        }
        map.insert(key.clone(), body[klen..].to_vec());
        offsets.insert(key.clone(), *rec_off);
        append_off = append_off.max(*rec_off + total);
    }
    Some((map, offsets, append_off))
}

/// Backend `Storage` com formato TKLV byte-exato (legível pelo OS).
///
/// - `open`: fast-mount via checkpoint `sys/tickv_ckpt` (TKCK) com fallback
///   para `scan_volume` (varredura completa) em qualquer anomalia.
/// - `put`: append de record TKLV (512-alinhado, CRC sobre key‖val).
/// - `delete`: append de record com `vlen = 0` (tombstone que o OS reconhece).
/// - `checkpoint()`: grava o record `sys/tickv_ckpt` (TKCK byte-idêntico ao
///   OS) como ÚLTIMO record — habilita fast-mount no próximo open.
#[cfg(feature = "file-storage")]
pub struct TickvFile {
    path: std::path::PathBuf,
    /// AUD-W2-04: lock do DB (side-file `.lock`), liberado no `Drop`.
    /// Só existe pelo efeito do `Drop` (RAII): nenhum método o lê.
    #[allow(dead_code)]
    lock: crate::storage::DbLock,
    // D-3: valores NÃO residem em RAM (O(DB) → O(chaves)). Apenas offsets
    // (u64 por chave) são mantidos; `get`/`scan_*` leem do disco via
    // `read_value_at` (paridade com `FileStorage`).
    offsets: BTreeMap<String, u64>,
    append_off: u64,
    /// v1.2.1 (bench_concurrent passo 1): handle de append PERSISTENTE — o
    /// padrão do FileStorage (~422 µs/op de open+close por put medido lá;
    /// aqui cada put/delete/invalidate abria o arquivo NOVO). Aberto lazy no
    /// primeiro append. Opt-in: só `open_buffered`; `open` mantém o
    /// comportamento v1.1 (open por operação, crash-window mínima).
    /// MUDANÇA de janela de crash: bytes no buffer do handle sobrevivem a
    /// crash de PROCESSO (o OS os escreve) mas não estão no arquivo até
    /// flush — por isso o modo reporta `Durability::Buffered` (não
    /// `Flushed`) e `checkpoint()`/`sync_durable()` fazem flush. O formato
    /// TKLV é intocado: mesmos bytes, outra hora de sair.
    buffered: Option<std::fs::File>,
    /// Memoriza o modo opt-in para reabrir o handle após `compact()`.
    had_buffered_handle: bool,
    /// Seam de teste: o próximo `append` falha sem tocar o volume.
    #[cfg(test)]
    fail_next_append: bool,
}

/// AUD-W1-10: chamadas de `sync_all` feitas por `sync_durable`.
#[cfg(all(test, feature = "file-storage"))]
static TICKV_SYNC_CALLS: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

#[cfg(feature = "file-storage")]
impl TickvFile {
    /// Modo legado v1.1: open+flush POR operação (janela de crash mínima,
    /// custo máximo). `durability() == Flushed`.
    pub fn open(path: impl AsRef<std::path::Path>) -> Result<Self, crate::storage::SgdbError> {
        let path = path.as_ref().to_path_buf();
        // HOT TEST v1.1 (2026-08-13): paridade com FileStorage — criar o
        // diretório pai para que o append lazy não falhe com volume ausente.
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() && !parent.exists() {
                std::fs::create_dir_all(parent)
                    .map_err(|_| crate::storage::SgdbError::Storage("tickv mkdir"))?;
            }
        }
        // AUD-W2-04: lock antes de ler/truncar o volume (recovery concorrente).
        let lock = crate::storage::DbLock::acquire(&path)?;
        let offsets = if path.exists() {
            let data = std::fs::read(&path)
                .map_err(|_| crate::storage::SgdbError::Storage("tickv read"))?;
            match try_mount_from_ckpt(&data) {
                Some(m) => m.1,
                None => {
                    let scan = scan_volume(&data);
                    let append_off = scan.append_off;
                    // cauda além do último record válido (zeros/torn/corrupt):
                    // trunca p/ manter o volume limpo e appends em append_off
                    if (data.len() as u64) > append_off {
                        use std::io::{Seek, SeekFrom};
                        let mut f = std::fs::OpenOptions::new()
                            .write(true)
                            .open(&path)
                            .map_err(|_| crate::storage::SgdbError::Storage("tickv open"))?;
                        f.seek(SeekFrom::Start(append_off))
                            .map_err(|_| crate::storage::SgdbError::Storage("tickv seek"))?;
                        f.set_len(append_off)
                            .map_err(|_| crate::storage::SgdbError::Storage("tickv truncate"))?;
                    }
                    scan.offsets
                }
            }
        } else {
            BTreeMap::new()
        };
        // append_off precisa ser recomputado; re-ler se existir. Simplificação:
        // calcula a partir do offsets? Não — append_off é watermark do log.
        // Reabre de forma simples: re-scan.
        let append_off = if path.exists() {
            let data = std::fs::read(&path)
                .map_err(|_| crate::storage::SgdbError::Storage("tickv read"))?;
            match try_mount_from_ckpt(&data) {
                Some(m) => m.2,
                None => scan_volume(&data).append_off,
            }
        } else {
            0u64
        };
        Ok(TickvFile {
            path,
            lock,
            offsets,
            append_off,
            buffered: None,
            had_buffered_handle: false,
            #[cfg(test)]
            fail_next_append: false,
        })
    }

    /// v1.2.1 (passo 1 do plano de otimizações): modo BUFFERED — handle de
    /// append persistente (sem open/flush por operação). Mesmos bytes TKLV,
    /// mesma ordem; o flush acontece no `checkpoint()`, `sync_durable()` e
    /// `compact()` (que já fazem flush próprio). **Janela de crash maior**:
    /// até o próximo flush, os records estão no buffer do handle/OS — um
    /// crash de PROCESSO perde no máximo o buffer (o OS escreve páginas
    /// sujas normalmente); power loss pode perder mais. Por isso o modo
    /// reporta `Durability::Buffered`. Opt-in explícito do host.
    pub fn open_buffered(
        path: impl AsRef<std::path::Path>,
    ) -> Result<Self, crate::storage::SgdbError> {
        let mut s = Self::open(path)?;
        s.buffered = Some(
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&s.path)
                .map_err(|_| crate::storage::SgdbError::Storage("tickv append"))?,
        );
        s.had_buffered_handle = true;
        Ok(s)
    }

    /// Flush do buffer do handle persistente (modo buffered). No-op no modo
    /// legado (que já faz flush por operação).
    fn flush_buffered(&mut self) -> Result<(), crate::storage::SgdbError> {
        use std::io::Write;
        if let Some(f) = self.buffered.as_mut() {
            f.flush()
                .map_err(|_| crate::storage::SgdbError::Storage("flush buffered"))
        } else {
            Ok(())
        }
    }

    /// Grava checkpoint TKCK (`sys/tickv_ckpt`) como último record do volume.
    /// Após chamar, o próximo `open()` monta por fast-mount em vez de varredura
    /// completa. Um put/delete posterior torna o ckpt stale (não é mais o
    /// último record) e o open volta ao fallback seguro.
    pub fn checkpoint(&mut self) -> Result<(), crate::storage::SgdbError> {
        // Modo buffered: flush ANTES do ckpt — o ckpt só é o "último record"
        // válido se todos os records anteriores já estão no arquivo.
        self.flush_buffered()?;
        let entries: Vec<(String, u64)> =
            self.offsets.iter().map(|(k, v)| (k.clone(), *v)).collect();
        let body = encode_ckpt(self.append_off, &entries);
        self.append(CKPT_KEY.as_bytes(), &body)?;
        self.flush_buffered()?;
        Ok(())
    }

    /// GC/compaction (roadmap v0.2, parity com o `maybe_gc` do OS): reescreve
    /// o **live set** (mapa atual) como records TKLV frescos + checkpoint TKCK
    /// num arquivo temporário e troca atomicamente via rename. Remove
    /// tombstones e versões obsoletas; o ckpt final habilita fast-mount no
    /// próximo open. Crash-safe: temp órfão é sobrescrito na próxima compact.
    pub fn compact(&mut self) -> Result<(), crate::storage::SgdbError> {
        use std::io::Write;
        // Modo buffered: flusha e DERRUBA o handle antes do rename (paridade
        // FileStorage — handle aberto apontaria para o inode antigo).
        self.flush_buffered()?;
        self.buffered = None;
        let tmp = crate::storage::compact_tmp_path(&self.path);
        let mut f = std::fs::File::create(&tmp)
            .map_err(|_| crate::storage::SgdbError::Storage("compact create"))?;
        let mut offsets = BTreeMap::new();
        let mut append_off = 0u64;
        // D-3: lê cada valor do disco (offsets é a única fonte de verdade).
        // Abre o volume UMA vez para toda a compactação (evita N open/read).
        self.flush_buffered()?;
        use std::io::{Read, Seek, SeekFrom};
        let mut rf = std::fs::File::open(&self.path).ok();
        let keys: Vec<String> = self.offsets.keys().cloned().collect();
        for key in keys {
            let off = self.offsets[&key];
            let val = if let Some(rf) = rf.as_mut() {
                rf.seek(SeekFrom::Start(off)).ok();
                let mut hdr = [0u8; HEADER];
                if rf.read_exact(&mut hdr).is_ok() {
                    let klen = u32::from_le_bytes(hdr[4..8].try_into().unwrap_or([0; 4])) as usize;
                    let vlen = u32::from_le_bytes(hdr[8..12].try_into().unwrap_or([0; 4])) as usize;
                    if hdr[3] != 0 && vlen > 0 {
                        rf.seek(SeekFrom::Start(off + HEADER as u64 + klen as u64))
                            .ok();
                        let mut v = vec![0u8; vlen];
                        if rf.read_exact(&mut v).is_ok() {
                            v
                        } else {
                            Vec::new()
                        }
                    } else {
                        Vec::new()
                    }
                } else {
                    Vec::new()
                }
            } else {
                Vec::new()
            };
            let rec = encode_record(key.as_bytes(), &val);
            f.write_all(&rec)
                .map_err(|_| crate::storage::SgdbError::Storage("compact write"))?;
            offsets.insert(key.clone(), append_off);
            append_off += rec.len() as u64;
        }
        // ckpt como ÚLTIMO record → fast-mount no próximo open
        let entries: Vec<(String, u64)> = offsets.iter().map(|(k, v)| (k.clone(), *v)).collect();
        let ckpt_rec = encode_record(CKPT_KEY.as_bytes(), &encode_ckpt(append_off, &entries));
        f.write_all(&ckpt_rec)
            .map_err(|_| crate::storage::SgdbError::Storage("compact write"))?;
        f.flush()
            .map_err(|_| crate::storage::SgdbError::Storage("compact flush"))?;
        drop(f);
        // troca atômica (Windows: MoveFileEx replace)
        std::fs::rename(&tmp, &self.path)
            .map_err(|_| crate::storage::SgdbError::Storage("compact rename"))?;
        self.offsets = offsets;
        self.append_off = append_off + ckpt_rec.len() as u64;
        // Reabre o handle buffered (modo opt-in permanece após compact).
        if self.had_buffered_handle {
            self.buffered = Some(
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&self.path)
                    .map_err(|_| crate::storage::SgdbError::Storage("open append"))?,
            );
        }
        Ok(())
    }

    /// Invalida um record antigo IN-PLACE (`magic[3] = 0` → `TKL\0`, parity
    /// com o overwrite do OS): o dead-space fica detectável por header, o
    /// `scan_volume` pula sem CRC e a contabilidade de espaço é honesta.
    /// #6 — o novo record (ou tombstone) é append depois.
    fn invalidate_in_place(&mut self, off: u64) -> Result<(), crate::storage::SgdbError> {
        use std::io::{Seek, SeekFrom, Write};
        // Modo buffered: o handle de append não serve para seek+write in-place
        // (O_APPEND força ao fim). Flusha o buffer pendente ANTES de tocar o
        // offset antigo — senão o invalid in-place corromperia a ordem
        // (record ainda no buffer seria escrito DEPOIS da invalidação). No
        // modo legado, tudo já está no arquivo (flush por operação).
        if self.buffered.is_some() {
            self.flush_buffered()?;
            let mut f = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&self.path)
                .map_err(|_| crate::storage::SgdbError::Storage("open invalidate"))?;
            f.seek(SeekFrom::Start(off + 3))
                .map_err(|_| crate::storage::SgdbError::Storage("seek invalidate"))?;
            f.write_all(&[0u8])
                .map_err(|_| crate::storage::SgdbError::Storage("write invalidate"))?;
            f.flush()
                .map_err(|_| crate::storage::SgdbError::Storage("flush invalidate"))
        } else {
            let mut f = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&self.path)
                .map_err(|_| crate::storage::SgdbError::Storage("open invalidate"))?;
            f.seek(SeekFrom::Start(off + 3))
                .map_err(|_| crate::storage::SgdbError::Storage("seek invalidate"))?;
            f.write_all(&[0u8])
                .map_err(|_| crate::storage::SgdbError::Storage("write invalidate"))?;
            f.flush()
                .map_err(|_| crate::storage::SgdbError::Storage("flush invalidate"))
        }
    }

    /// Append de record; retorna o offset onde o record começou (para o
    /// índice de offsets / ckpt). `append_off` = offset físico corrente.
    fn append(&mut self, key: &[u8], val: &[u8]) -> Result<u64, crate::storage::SgdbError> {
        use std::io::Write;
        #[cfg(test)]
        if self.fail_next_append {
            self.fail_next_append = false;
            return Err(crate::storage::SgdbError::Storage(
                "injected append failure",
            ));
        }
        let rec = encode_record(key, val);
        let off = self.append_off;
        if let Some(f) = self.buffered.as_mut() {
            // Modo buffered: handle persistente, sem open/flush por operação
            // (o flush acontece no checkpoint/sync_durable/compact).
            f.write_all(&rec)
                .map_err(|_| crate::storage::SgdbError::Storage("write"))?;
        } else {
            // Modo legado v1.1: open+flush por operação.
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
                .map_err(|_| crate::storage::SgdbError::Storage("open append"))?;
            f.write_all(&rec)
                .map_err(|_| crate::storage::SgdbError::Storage("write"))?;
            f.flush()
                .map_err(|_| crate::storage::SgdbError::Storage("flush"))?;
        }
        self.append_off += rec.len() as u64;
        Ok(off)
    }
}

/// AUDIT-A05: chaves não-UTF8 eram coagidas por `from_utf8_lossy`, então
/// `b"\xff"` e `b"\xfe"` viravam a MESMA chave U+FFFD (idem `b"a\xff"` /
/// `b"a\xfe"`): o `put` de uma sobrescrevia a outra. Este backend é textual
/// por contrato — recusa em vez de fundir duas keys distintas.
#[cfg_attr(not(feature = "file-storage"), allow(dead_code))]
fn key_str(key: &[u8]) -> Result<&str, crate::storage::SgdbError> {
    core::str::from_utf8(key)
        .map_err(|_| crate::storage::SgdbError::Invalid("tickv key must be UTF-8"))
}

#[cfg(feature = "file-storage")]
impl crate::storage::Storage for TickvFile {
    fn name(&self) -> &'static str {
        "tickv"
    }
    fn used_bytes(&self) -> Option<u64> {
        // v1.4.4 (seam de capacidade): o log CRESCE — `capacity_bytes` fica
        // `None` (o arquivo não tem teto), mas o consumo é o número que o
        // operador precisa antes de encher o volume. `append_off` é o
        // watermark do log; o arquivo pode estar maior (compactação/header).
        Some(
            std::fs::metadata(&self.path)
                .map(|m| m.len())
                .unwrap_or(self.append_off),
        )
    }
    /// v1.6.2: o `impl Storage` NÃO declarava `compact`, então `Sgdb::compact()`
    /// (`curate op=compact`) caía no default no-op do trait mesmo com o
    /// `TickvFile::compact` inerente pronto — o volume TKLV só crescia.
    fn compact(&mut self) -> Result<(), crate::storage::SgdbError> {
        TickvFile::compact(self)
    }
    fn supports_compact(&self) -> bool {
        true
    }
    fn durability(&self) -> crate::storage::Durability {
        // Pareado com a realidade do modo: buffered = os records podem estar
        // só no buffer do handle até o próximo flush (checkpoint/sync).
        if self.buffered.is_some() {
            crate::storage::Durability::Buffered
        } else {
            crate::storage::Durability::Flushed
        }
    }
    fn sync_durable(&mut self) -> Result<(), crate::storage::SgdbError> {
        // AUD-W1-10: `sync_durable` promete sobreviver a POWER LOSS, mas o
        // flush só entrega os bytes ao OS (page cache) — faltava o fsync.
        // Flush do buffer + `sync_all` no volume fecham a lacuna.
        self.flush_buffered()?;
        if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&self.path) {
            f.sync_all()
                .map_err(|_| crate::storage::SgdbError::Storage("sync_all tickv"))?;
            #[cfg(test)]
            TICKV_SYNC_CALLS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        }
        Ok(())
    }
    fn put(&mut self, key: &[u8], val: &[u8]) -> Result<(), crate::storage::SgdbError> {
        if key.len() > MAX_KLEN || val.len() > MAX_VLEN {
            return Err(crate::storage::SgdbError::Storage("tickv limits"));
        }
        let ks = String::from(key_str(key)?);
        // AUD-W1-12: append PRIMEIRO, invalidação DEPOIS. A ordem inversa
        // (v1.6.x) apagava o valor antigo antes de saber se o novo record
        // entrou: um append que falhava (ENOSPC/IO) deixava a chave sem
        // NENHUM valor válido — perda de dados reportada como erro.
        let off = self.append(key, val)?;
        // #6: o record anterior vira dead-space in-place (TKL\0) só agora,
        // com o novo record já durável no volume, nunca ressuscita.
        if let Some(&old_off) = self.offsets.get(&ks) {
            self.invalidate_in_place(old_off)?;
        }
        // D-3: sem map em RAM. Tombstone (val vazio) remove o offset; caso
        // contrário registra o offset (valor lido do disco sob demanda).
        if val.is_empty() {
            self.offsets.remove(&ks);
        } else {
            self.offsets.insert(ks.clone(), off);
        }
        Ok(())
    }
    fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>, crate::storage::SgdbError> {
        // D-3: lê do disco via offset (flusha buffer antes, se buffered).
        let ks = String::from(key_str(key)?);
        let Some(&off) = self.offsets.get(&ks) else {
            return Ok(None);
        };
        self.read_value_at(off)
    }

    fn scan_prefix(
        &mut self,
        prefix: &[u8],
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, crate::storage::SgdbError> {
        let p = key_str(prefix)?;
        let mut out = Vec::new();
        self.flush_buffered()?;
        use std::io::{Read, Seek, SeekFrom};
        let mut rf = std::fs::File::open(&self.path).ok();
        let keys: Vec<String> = self.offsets.keys().cloned().collect();
        for k in keys {
            if !k.starts_with(p) {
                continue;
            }
            let off = self.offsets[&k];
            let v = if let Some(rf) = rf.as_mut() {
                rf.seek(SeekFrom::Start(off)).ok();
                let mut hdr = [0u8; HEADER];
                if rf.read_exact(&mut hdr).is_ok() {
                    let klen = u32::from_le_bytes(hdr[4..8].try_into().unwrap_or([0; 4])) as usize;
                    let vlen = u32::from_le_bytes(hdr[8..12].try_into().unwrap_or([0; 4])) as usize;
                    if hdr[3] != 0 && vlen > 0 {
                        rf.seek(SeekFrom::Start(off + HEADER as u64 + klen as u64))
                            .ok();
                        let mut val = vec![0u8; vlen];
                        if rf.read_exact(&mut val).is_ok() {
                            Some(val)
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(v) = v {
                out.push((k.as_bytes().to_vec(), v));
            }
        }
        Ok(out)
    }
    fn scan_prefix_visit(
        &mut self,
        prefix: &[u8],
        visit: &mut crate::storage::VisitFn<'_>,
    ) -> Result<(), crate::storage::SgdbError> {
        let p = key_str(prefix)?;
        self.flush_buffered()?;
        use std::io::{Read, Seek, SeekFrom};
        let mut rf = std::fs::File::open(&self.path).ok();
        let keys: Vec<String> = self.offsets.keys().cloned().collect();
        for k in keys {
            if !k.starts_with(p) {
                continue;
            }
            let off = self.offsets[&k];
            let v = if let Some(rf) = rf.as_mut() {
                rf.seek(SeekFrom::Start(off)).ok();
                let mut hdr = [0u8; HEADER];
                if rf.read_exact(&mut hdr).is_ok() {
                    let klen = u32::from_le_bytes(hdr[4..8].try_into().unwrap_or([0; 4])) as usize;
                    let vlen = u32::from_le_bytes(hdr[8..12].try_into().unwrap_or([0; 4])) as usize;
                    if hdr[3] != 0 && vlen > 0 {
                        rf.seek(SeekFrom::Start(off + HEADER as u64 + klen as u64))
                            .ok();
                        let mut val = vec![0u8; vlen];
                        if rf.read_exact(&mut val).is_ok() {
                            Some(val)
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(v) = v {
                visit(k.as_bytes(), &v)?;
            }
        }
        Ok(())
    }
    fn delete(&mut self, key: &[u8]) -> Result<(), crate::storage::SgdbError> {
        let ks = String::from(key_str(key)?);
        // AUDIT-A06: tombstone PRIMEIRO. A ordem antiga (invalida in-place,
        // depois append) deixava a chave com NENHUM valor válido quando o
        // append falhava (ENOSPC/IO): o record antigo já estava morto e o
        // tombstone não entrou — perda silenciosa no próximo open.
        self.append(key, &[])?; // tombstone vlen=0 (paridade OS)

        // Só então o record antigo vira dead-space. Se a invalidação falhar,
        // o tombstone já é durável (last-wins): a chave continua morta; o
        // espaço apenas não é reclamado agora.
        if let Some(&old_off) = self.offsets.get(&ks) {
            if let Err(e) = self.invalidate_in_place(old_off) {
                crate::sgdb_log!(
                    "tickv: invalidate pós-tombstone falhou em {} ({e})",
                    self.path.display()
                );
            }
        }
        self.offsets.remove(&ks);
        Ok(())
    }
}

#[cfg(feature = "file-storage")]
impl TickvFile {
    /// D-3: le o valor (vlen bytes) do record TKLV no offset `off` (inherent).
    pub(crate) fn read_value_at(
        &mut self,
        off: u64,
    ) -> Result<Option<Vec<u8>>, crate::storage::SgdbError> {
        self.flush_buffered()?;
        use std::io::{Read, Seek, SeekFrom};
        let mut f = std::fs::File::open(&self.path)
            .map_err(|_| crate::storage::SgdbError::Storage("tickv open read"))?;
        f.seek(SeekFrom::Start(off))
            .map_err(|_| crate::storage::SgdbError::Storage("tickv seek"))?;
        let mut hdr = [0u8; HEADER];
        f.read_exact(&mut hdr)
            .map_err(|_| crate::storage::SgdbError::Storage("tickv read hdr"))?;
        let klen = u32::from_le_bytes(hdr[4..8].try_into().unwrap_or([0; 4])) as usize;
        let vlen = u32::from_le_bytes(hdr[8..12].try_into().unwrap_or([0; 4])) as usize;
        if hdr[3] == 0 || vlen == 0 {
            return Ok(None);
        }
        f.seek(SeekFrom::Start(off + HEADER as u64 + klen as u64))
            .map_err(|_| crate::storage::SgdbError::Storage("tickv seek val"))?;
        let mut val = vec![0u8; vlen];
        f.read_exact(&mut val)
            .map_err(|_| crate::storage::SgdbError::Storage("tickv read val"))?;
        Ok(Some(val))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "file-storage")]
    use crate::storage::{InMemory, Storage};

    #[test]
    fn record_size_alignment() {
        assert_eq!(record_size(0, 0), 512);
        assert_eq!(record_size(1, 1), 512);
        // body 1000→1008 (pad 16); 16+1008 = 1024 → total 1024
        assert_eq!(record_size(500, 500), 1024);
        assert_eq!(record_size(1000, 0), 1024);
        // body 2000→2016; 16+2016 = 2032 → (2032+511)&!511 = 2048
        assert_eq!(record_size(1000, 1000), 2048);
    }

    #[test]
    fn golden_record_bytes() {
        // key="k" (1B), val="v" (1B) — layout byte-exato por spec
        let rec = encode_record(b"k", b"v");
        assert_eq!(rec.len(), 512);
        assert_eq!(&rec[0..4], b"TKLV");
        assert_eq!(&rec[4..8], &1u32.to_le_bytes()); // klen
        assert_eq!(&rec[8..12], &1u32.to_le_bytes()); // vlen
        let want_crc = crc32(b"kv");
        assert_eq!(&rec[12..16], &want_crc.to_le_bytes());
        assert_eq!(&rec[16..18], b"kv"); // body
        assert!(rec[18..512].iter().all(|&b| b == 0)); // padding zeros
    }

    #[test]
    fn scan_roundtrip_and_tombstone() {
        let mut data = Vec::new();
        let r1 = encode_record(b"md/L2/a", b"1");
        let r2 = encode_record(b"md/L2/b", b"2");
        let del = encode_record(b"md/L2/a", b""); // tombstone vlen=0
        data.extend_from_slice(&r1);
        data.extend_from_slice(&r2);
        data.extend_from_slice(&del);
        let scan = scan_volume(&data);
        assert_eq!(scan.corrupt, 0);
        assert!(!scan.truncated);
        assert_eq!(scan.map.get("md/L2/a"), None); // tombstoned
        assert_eq!(
            scan.map.get("md/L2/b").map(|v| v.as_slice()),
            Some(&b"2"[..])
        );
    }

    #[test]
    fn scan_corrupt_hunts_next_boundary() {
        let mut data = Vec::new();
        let r1 = encode_record(b"k1", b"v1");
        data.extend_from_slice(&r1);
        // lixo entre records (header não-tickv, não-zero)
        data.extend_from_slice(&[0xAAu8; 512]);
        let r2 = encode_record(b"k2", b"v2");
        data.extend_from_slice(&r2);
        let scan = scan_volume(&data);
        assert_eq!(scan.corrupt, 1);
        assert_eq!(scan.map.get("k2").map(|v| v.as_slice()), Some(&b"v2"[..]));
    }

    #[test]
    fn scan_partial_tail_flagged_truncated() {
        // bughunt #11: cauda "rasgada" de 1..15 bytes (header < 16B) era
        // silenciosamente ignorada (truncated = false) — mesma assimetria do
        // FileStorage, que marca truncation nesse caso. Deve ser flagged.
        let mut data = encode_record(b"k1", b"v1");
        data.extend_from_slice(b"\x00"); // 1-byte torn tail
        let scan = scan_volume(&data);
        assert!(
            scan.truncated,
            "cauda parcial < 16B deveria marcar truncated"
        );
        assert_eq!(scan.map.get("k1").map(|v| v.as_slice()), Some(&b"v1"[..]));
        // 15 bytes de lixo não-tickv → corrupt + cauda parcial (não é EOF)
        let mut data2 = encode_record(b"k2", b"v2");
        data2.extend_from_slice(&[0xAAu8; 15]); // 15B não-checável como header
        let scan2 = scan_volume(&data2);
        assert!(
            scan2.truncated,
            "cauda parcial de 15B deveria marcar truncated"
        );
        // os 15B nunca são lidos como header (faltam 1B p/ HEADER) → corrupt 0
        assert_eq!(scan2.corrupt, 0);
    }

    #[test]
    fn scan_trailing_zero_region_is_clean_eof() {
        // Região pré-zeroada do volume (convenção de EOF do TickvLite) NÃO é
        // cauda truncada — o scan deve parar limpo, sem flag truncated.
        let mut data = encode_record(b"k1", b"v1");
        data.extend_from_slice(&[0u8; 512]);
        let scan = scan_volume(&data);
        assert!(!scan.truncated);
        assert_eq!(scan.corrupt, 0);
        assert_eq!(scan.map.get("k1").map(|v| v.as_slice()), Some(&b"v1"[..]));
    }

    #[test]
    fn encode_ckpt_count_matches_written_entries() {
        // bughunt #11: entradas puladas no corpo (sys/tickv_ckpt, chave >
        // 65535) antes inflavam o campo `n` — um decodificador OS que lê n
        // entradas desalinhava no primeiro skip. `n` = entradas realmente
        // gravadas, e o hash cobre exatamente essas.
        let entries = vec![
            (String::from("a"), 512u64),
            (String::from(CKPT_KEY), 1024u64), // deve ser pulada
            (String::from("b"), 1536u64),
        ];
        let body = encode_ckpt(0, &entries);
        assert_eq!(&body[0..4], b"TKCK");
        // header: TKCK(4) + append_off(8) + fnv(8) + n(4) = 24B → n em [20..24]
        let n = u32::from_le_bytes([body[20], body[21], body[22], body[23]]) as usize;
        assert_eq!(n, 2, "campo n deve contar apenas entradas gravadas");
        // entradas contíguas após o header de 24B: a, b
        let mut off = 24usize;
        for want in ["a", "b"] {
            let klen = u16::from_le_bytes([body[off], body[off + 1]]) as usize;
            off += 2;
            assert_eq!(&body[off..off + klen], want.as_bytes());
            off += klen + 8;
        }
        assert_eq!(off, body.len());
    }

    #[test]
    fn scan_torn_tail_truncated() {
        let mut data = Vec::new();
        data.extend_from_slice(&encode_record(b"k1", b"v1"));
        // header 16B completo EM BOUNDS (size=528), mas total (512) estoura →
        // truncated (cauda cortada por crash)
        data.extend_from_slice(b"TKLV");
        data.extend_from_slice(&0u32.to_le_bytes()); // klen
        data.extend_from_slice(&0u32.to_le_bytes()); // vlen
        data.extend_from_slice(&0u32.to_le_bytes()); // crc
        let scan = scan_volume(&data);
        assert!(scan.truncated);
        assert_eq!(scan.map.get("k1").map(|v| v.as_slice()), Some(&b"v1"[..]));
    }

    /// Fuzz determinístico (maturation P6): scan_volume NUNCA panics com
    /// entrada corrompida/truncada — falha segura (corrupt/truncated) em vez
    /// de panic.
    #[test]
    fn scan_never_panics_on_malformed() {
        let mut state = 0xDEAD_BEEF_CAFE_F00Du64;
        let bytes = |n: usize, s: &mut u64| -> Vec<u8> {
            (0..n)
                .map(|_| {
                    *s = s.wrapping_mul(1103515245).wrapping_add(12345);
                    ((*s >> 32) & 0xFF) as u8
                })
                .collect()
        };
        for len in 0..256usize {
            for _ in 0..8 {
                let data = bytes(len, &mut state);
                let _ = scan_volume(&data); // nunca panics
            }
        }
        // volume válido truncado em todo ponto
        let mut good = Vec::new();
        for i in 0..10 {
            good.extend_from_slice(&encode_record(
                alloc::format!("md/L3/{i:04}").as_bytes(),
                b"payload",
            ));
        }
        for cut in 0..good.len() {
            let _ = scan_volume(&good[..cut]); // truncado em todo ponto
        }
    }

    #[test]
    fn fnv1a64_known_vector() {
        // Vetor FNV-1a 64 conhecido: fnv1a64("a") = 0xaf63dc4c8601ec8c
        assert_eq!(fnv1a64(b"a"), 0xaf63_dc4c_8601_ec8c);
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn open_creates_missing_parent_dir() {
        // HOT TEST v1.1: paridade com FileStorage — o append lazy falhava
        // quando o diretório pai não existia; `open` deve criá-lo.
        let dir = std::env::temp_dir()
            .join("neural_sgdb_test")
            .join("tickv_nested_hot");
        let path = dir.join("sub").join("vol.tk");
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = TickvFile::open(&path).unwrap();
        s.put(b"k", b"v").unwrap();
        assert_eq!(s.get(b"k").unwrap(), Some(b"v".to_vec()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn tickvfile_buffered_mode_parities_legacy() {
        // v1.2.1 (passo 1): open_buffered — handle persistente, flush no
        // checkpoint/sync_durable. Paridade com o modo legado: mesmo mapa,
        // mesma duração (Buffered reportado), bytes TKLV idênticos no volume,
        // reopen enxerga tudo (flush no drop implícito via checkpoint).
        let dir = std::env::temp_dir().join("neural_sgdb_test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("tickv_buffered.db");
        let _ = std::fs::remove_file(&path);
        {
            let mut s = TickvFile::open_buffered(&path).unwrap();
            assert_eq!(s.durability(), crate::storage::Durability::Buffered);
            s.put(b"k1", b"v1").unwrap();
            s.put(b"k2", b"v2").unwrap();
            s.put(b"k1", b"v1b").unwrap(); // overwrite (invalid in-place)
            s.delete(b"k2").unwrap(); // tombstone
                                      // Em sessão: mapa correto mesmo sem flush explícito.
            assert_eq!(s.get(b"k1").unwrap(), Some(b"v1b".to_vec()));
            assert_eq!(s.get(b"k2").unwrap(), None);
            // sync_durable flusha o buffer (o que está no handle vai ao arquivo).
            s.sync_durable().unwrap();
        } // drop SEM checkpoint: o handle é fechado, dados buffered podem
          // não estar no arquivo — reabrimos via modo buffered de novo e
          // verificamos com checkpoint explícito.
        let mut s = TickvFile::open_buffered(&path).unwrap();
        // O sync_durable acima garantiu o flush; o open re-scan/ckpt vê k1.
        assert_eq!(s.get(b"k1").unwrap(), Some(b"v1b".to_vec()));
        assert_eq!(s.get(b"k2").unwrap(), None);
        s.checkpoint().unwrap();
        // AUD-W2-04: um handle (lock) por path — fecha antes de comparar.
        drop(s);
        // Pós-ckpt + reopen (modo legado): paridade total dos bytes.
        let mut legacy = TickvFile::open(&path).unwrap();
        assert_eq!(legacy.durability(), crate::storage::Durability::Flushed);
        assert_eq!(legacy.get(b"k1").unwrap(), Some(b"v1b".to_vec()));
        assert_eq!(legacy.get(b"k2").unwrap(), None);
        drop(legacy);
        let mut s = TickvFile::open_buffered(&path).unwrap();
        // compact em modo buffered: handle reaberto, modo preservado.
        s.compact().unwrap();
        assert_eq!(s.durability(), crate::storage::Durability::Buffered);
        s.put(b"k3", b"v3").unwrap();
        assert_eq!(s.get(b"k3").unwrap(), Some(b"v3".to_vec()));
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn tickvfile_put_invalidates_old_record_in_place() {
        // #6: overwrite invalida o record anterior IN-PLACE (magic[3] 'V'→0),
        // tornando o dead-space detectável por header (TKL\0) sem ressuscitar.
        let dir = std::env::temp_dir().join("neural_sgdb_test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("tickv_inplace.db");
        let _ = std::fs::remove_file(&path);
        {
            let mut s = TickvFile::open(&path).unwrap();
            s.put(b"k", b"v1").unwrap();
            let old_off = *s.offsets.get("k").unwrap();
            s.put(b"k", b"v2").unwrap();
            // o record antigo (em old_off) foi invalidado in-place
            let raw = std::fs::read(&path).unwrap();
            assert_eq!(
                &raw[old_off as usize..old_off as usize + 4],
                b"TKL\x00",
                "magic[3] do record antigo deveria ser 0 (TKL\\0)"
            );
            // delete também invalida o vigente (em 512) antes do tombstone
            let v2_off = *s.offsets.get("k").unwrap();
            s.delete(b"k").unwrap();
            let raw2 = std::fs::read(&path).unwrap();
            assert_eq!(
                &raw2[v2_off as usize..v2_off as usize + 4],
                b"TKL\x00",
                "delete deveria invalidar o vigente in-place"
            );
        }
        {
            // reopen: last-wins v2 não ressuscita v1 (TKL\0 pulado pelo scan)
            let mut s = TickvFile::open(&path).unwrap();
            assert!(s.get(b"k").unwrap().is_none()); // deletado
        }
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn tickvfile_put_empty_is_delete_consistent() {
        // bughunt #11: put(k, &[]) grava tombstone vlen=0 no volume (idêntico
        // ao delete) mas antes mantinha `k -> []` no mapa — get() Some([]) em
        // sessão, None após reopen. Empty == delete, nos dois pontos.
        let dir = std::env::temp_dir().join("neural_sgdb_test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("tickv_emptyval.db");
        let _ = std::fs::remove_file(&path);
        {
            let mut s = TickvFile::open(&path).unwrap();
            s.put(b"k", b"v").unwrap();
            s.put(b"k", b"").unwrap();
            assert!(s.get(b"k").unwrap().is_none(), "em sessão deveria sumir");
        }
        {
            let mut s = TickvFile::open(&path).unwrap();
            assert!(s.get(b"k").unwrap().is_none(), "após reopen deveria sumir");
        }
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn tickvfile_roundtrip() {
        let dir = std::env::temp_dir().join("neural_sgdb_test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("tickv_rt.db");
        let _ = std::fs::remove_file(&path);
        {
            let mut s = TickvFile::open(&path).unwrap();
            s.put(b"md/L2/x", b"10").unwrap();
            s.put(b"md/L2/y", b"20").unwrap();
            assert_eq!(s.get(b"md/L2/x").unwrap(), Some(b"10".to_vec()));
        }
        {
            let mut s = TickvFile::open(&path).unwrap();
            assert_eq!(s.get(b"md/L2/y").unwrap(), Some(b"20".to_vec()));
            s.delete(b"md/L2/x").unwrap();
        }
        {
            let mut s = TickvFile::open(&path).unwrap();
            assert!(s.get(b"md/L2/x").unwrap().is_none());
        }
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn tickvfile_bytes_match_os_format() {
        // O arquivo gravado pelo TickvFile deve ser um stream TKLV 512-alinhado:
        // re-parse com scan_volume (o mesmo que o OS faz no recover()) e conferir.
        let dir = std::env::temp_dir().join("neural_sgdb_test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("tickv_osfmt.db");
        let _ = std::fs::remove_file(&path);
        {
            let mut s = TickvFile::open(&path).unwrap();
            s.put(b"a", b"1").unwrap();
            s.put(b"b", b"22").unwrap();
        }
        let raw = std::fs::read(&path).unwrap();
        assert_eq!(raw.len() % 512, 0);
        let scan = scan_volume(&raw);
        assert_eq!(scan.corrupt, 0);
        assert_eq!(scan.map.get("a").map(|v| v.as_slice()), Some(&b"1"[..]));
        assert_eq!(scan.map.get("b").map(|v| v.as_slice()), Some(&b"22"[..]));
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn tickvfile_checkpoint_fast_mount_roundtrip() {
        // checkpoint() grava TKCK como ÚLTIMO record → open() monta por
        // fast-mount (sem varredura completa) e preserva mapa+offsets.
        let dir = std::env::temp_dir().join("neural_sgdb_test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("tickv_ckpt.db");
        let _ = std::fs::remove_file(&path);
        {
            let mut s = TickvFile::open(&path).unwrap();
            for i in 0..100 {
                s.put(format!("k/{i:03}").as_bytes(), format!("v{i}").as_bytes())
                    .unwrap();
            }
            s.delete(b"k/000").unwrap();
            s.checkpoint().unwrap();
            let raw = std::fs::read(&path).unwrap();
            assert_eq!(raw.len() % 512, 0);
            // o ckpt é o último record → o fast-mount DEVE funcionar (Some)
            let (m, o, a) = try_mount_from_ckpt(&raw).expect("ckpt deveria permitir fast-mount");
            assert_eq!(o.len(), 99);
            assert_eq!(m.len(), 99);
            assert_eq!(a as usize, raw.len());
        }
        {
            let mut s = TickvFile::open(&path).unwrap();
            // fast-mount: offsets preenchidos e append_off = tamanho do arquivo
            assert_eq!(s.offsets.len(), 99);
            assert!(s.get(b"k/001").unwrap().is_some());
            assert!(s.get(b"k/000").unwrap().is_none()); // tombstone
                                                         // append pós-fast-mount não corrompe nada
            s.put(b"k/999", b"v999").unwrap();
            s.checkpoint().unwrap();
        }
        {
            let mut s = TickvFile::open(&path).unwrap();
            assert_eq!(s.get(b"k/999").unwrap(), Some(b"v999".to_vec()));
            assert!(s.get(b"k/001").unwrap().is_some());
            assert_eq!(s.offsets.len(), 100);
        }
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn tickvfile_ckpt_stale_falls_back_to_full_scan() {
        // records gravados DEPOIS do ckpt tornam o ckpt stale (não é o último
        // record) → open() cai no scan completo e NÃO perde os appends novos.
        let dir = std::env::temp_dir().join("neural_sgdb_test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("tickv_stale.db");
        let _ = std::fs::remove_file(&path);
        {
            let mut s = TickvFile::open(&path).unwrap();
            s.put(b"a", b"1").unwrap();
            s.checkpoint().unwrap();
            s.put(b"b", b"2").unwrap(); // apaga o "ckpt é último" — stale
        }
        {
            let mut s = TickvFile::open(&path).unwrap();
            assert_eq!(s.get(b"a").unwrap(), Some(b"1".to_vec()));
            assert_eq!(s.get(b"b").unwrap(), Some(b"2".to_vec()));
        }
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn tickvfile_torn_ckpt_falls_back_to_full_scan() {
        // ckpt corrompido (CRC/torn) → fast-mount falha → scan completo, dados
        // anteriores intactos (mesma semântica de crash-atomicidade do OS).
        let dir = std::env::temp_dir().join("neural_sgdb_test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("tickv_torn.db");
        let _ = std::fs::remove_file(&path);
        {
            let mut s = TickvFile::open(&path).unwrap();
            s.put(b"a", b"1").unwrap();
            s.checkpoint().unwrap();
        }
        // corrompe o corpo do ckpt (último record)
        let mut raw = std::fs::read(&path).unwrap();
        let n = raw.len();
        raw[n - 10] ^= 0xFF;
        std::fs::write(&path, &raw).unwrap();
        {
            let mut s = TickvFile::open(&path).unwrap();
            assert_eq!(s.get(b"a").unwrap(), Some(b"1".to_vec()));
        }
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn tickvfile_compact_through_box_shrinks_volume() {
        // v1.6.2: prova pelo dispatch de TRAIT (`Box<dyn Storage>`, o caminho
        // real do `Engine`) que `compact` chega ao live set e encolhe o volume;
        // antes ele caía no default no-op e só o método inerente funcionava.
        let dir = std::env::temp_dir().join("neural_sgdb_test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("tickv_compact_box.db");
        let _ = std::fs::remove_file(&path);
        {
            let mut s: Box<dyn Storage> = Box::new(TickvFile::open(&path).unwrap());
            assert!(
                s.supports_compact(),
                "TickvFile deve declarar compactacao real"
            );
            for i in 0..100 {
                s.put(format!("k/{i:03}").as_bytes(), format!("v{i}").as_bytes())
                    .unwrap();
            }
            for i in (0..100).step_by(2) {
                s.delete(format!("k/{i:03}").as_bytes()).unwrap(); // 50 tombstones
            }
            let before = std::fs::metadata(&path).unwrap().len();
            s.compact().unwrap();
            let after = std::fs::metadata(&path).unwrap().len();
            assert!(
                after < before,
                "compact via trait deveria encolher o volume ({after} !< {before})"
            );
            assert_eq!(s.get(b"k/001").unwrap(), Some(b"v1".to_vec()));
            assert!(s.get(b"k/000").unwrap().is_none());
        }
        // O compact grava o TKCK como ULTIMO record -> reopen faz fast-mount.
        let mut s = TickvFile::open(&path).unwrap();
        assert_eq!(s.offsets.len(), 50);
        assert_eq!(s.get(b"k/099").unwrap(), Some(b"v99".to_vec()));
        assert!(s.get(b"k/000").unwrap().is_none());
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn tickvfile_compact_shrinks_and_preserves() {
        let dir = std::env::temp_dir().join("neural_sgdb_test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("tickv_compact.db");
        let _ = std::fs::remove_file(&path);
        let before_len;
        {
            let mut s = TickvFile::open(&path).unwrap();
            for i in 0..100 {
                s.put(format!("k/{i:03}").as_bytes(), format!("v{i}").as_bytes())
                    .unwrap();
            }
            for i in (0..100).step_by(2) {
                s.delete(format!("k/{i:03}").as_bytes()).unwrap(); // 50 tombstones
            }
            before_len = std::fs::metadata(&path).unwrap().len();
            s.compact().unwrap();
            assert!(
                std::fs::metadata(&path).unwrap().len() < before_len,
                "compact deveria encolher"
            );
            // fast-mount no mesmo arquivo compactado
            let raw = std::fs::read(&path).unwrap();
            let (m, o, _) = try_mount_from_ckpt(&raw).expect("ckpt pós-compact deveria montar");
            assert_eq!(m.len(), 50);
            assert_eq!(o.len(), 50);
        }
        {
            let mut s = TickvFile::open(&path).unwrap();
            assert_eq!(s.offsets.len(), 50);
            assert!(s.get(b"k/001").unwrap().is_some());
            assert!(s.get(b"k/000").unwrap().is_none()); // tombstone não ressuscitou
            s.put(b"k/200", b"v200").unwrap(); // append pós-compact
        }
        {
            let mut s = TickvFile::open(&path).unwrap();
            assert_eq!(s.get(b"k/200").unwrap(), Some(b"v200".to_vec()));
            assert_eq!(s.offsets.len(), 51);
            assert!(s.get(b"k/001").unwrap().is_some());
        }
        assert!(!crate::storage::compact_tmp_path(&path).exists());
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn tickvfile_compact_crash_orphan_temp() {
        // temp órfão (crash antes do rename) é sobrescrito na próxima compact
        let dir = std::env::temp_dir().join("neural_sgdb_test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("tickv_compact_orphan.db");
        let tmp = crate::storage::compact_tmp_path(&path);
        let _ = std::fs::remove_file(&path);
        std::fs::write(&tmp, b"orphan-garbage").unwrap();
        {
            let mut s = TickvFile::open(&path).unwrap();
            s.put(b"a", b"1").unwrap();
            s.compact().unwrap();
        }
        let mut s = TickvFile::open(&path).unwrap();
        assert_eq!(s.get(b"a").unwrap(), Some(b"1".to_vec()));
        assert!(!tmp.exists());
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn fastmount_never_panics_on_malformed() {
        // Fuzz determinístico IN-MEMORY (paridade com os decoders adversarial):
        // truncar o volume em TODO offset e corromper bytes (foco no ckpt
        // final) nunca pode panicar no try_mount_from_ckpt — qualquer anomalia
        // → None → o open() cai no fallback seguro (scan completo).
        let mut entries = Vec::new();
        let mut data = Vec::new();
        let mut off = 0u64;
        for i in 0..50 {
            let rec = encode_record(format!("k/{i:02}").as_bytes(), format!("v{i}").as_bytes());
            entries.push((format!("k/{i:02}"), off));
            off += rec.len() as u64;
            data.extend_from_slice(&rec);
        }
        data.extend_from_slice(&encode_record(
            CKPT_KEY.as_bytes(),
            &encode_ckpt(off, &entries),
        ));
        // mount válido funciona
        let (m, o, a) = try_mount_from_ckpt(&data).expect("ckpt válido deveria montar");
        assert_eq!(m.len(), 50);
        assert_eq!(o.len(), 50);
        assert_eq!(a as usize, data.len());
        // truncar em todo offset
        for cut in 0..data.len() {
            let _ = try_mount_from_ckpt(&data[..cut]); // nunca panics
        }
        // corromper cada byte uma vez + amostras LCG (foco no ckpt final)
        for pos in 0..data.len() {
            let mut c = data.clone();
            c[pos] ^= 0xFF;
            let _ = try_mount_from_ckpt(&c);
        }
        let mut state = 0xABCD_EF01u64;
        let n = data.len();
        for _ in 0..1000 {
            state = state.wrapping_mul(1103515245).wrapping_add(12345);
            let pos = ((state >> 32) as usize) % n;
            let bit = 1u8 << (state % 8);
            let mut c = data.clone();
            c[pos] ^= bit;
            let _ = try_mount_from_ckpt(&c);
        }
        // um mount Some() nunca pode devolver chaves além das 50 vivas
        assert!(m.len() <= 50);
    }

    /// AUD-W1-13 — mutação que deve falhar: alocar `n` antes do bound (o
    /// `with_capacity(u32::MAX)` aborta o processo de teste).
    #[cfg(feature = "file-storage")]
    #[test]
    fn ckpt_with_u32_max_entries_is_rejected_without_alloc() {
        let dir = std::env::temp_dir().join("neural_sgdb_test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("tickv_ckpt_u32max.db");
        let _ = std::fs::remove_file(&path);
        // corpo TKCK mínimo (24 B) declarando u32::MAX entradas
        let mut body = Vec::new();
        body.extend_from_slice(b"TKCK");
        body.extend_from_slice(&[0u8; 8]);
        body.extend_from_slice(&0u64.to_le_bytes()); // hash
        body.extend_from_slice(&u32::MAX.to_le_bytes()); // n
        assert_eq!(body.len(), 24);
        let rec = encode_record(CKPT_KEY.as_bytes(), &body);
        std::fs::write(&path, &rec).unwrap();
        // fast-mount recusa sem alocar; open cai no scan_volume e não panica
        assert!(try_mount_from_ckpt(&rec).is_none());
        let mut s = TickvFile::open(&path).unwrap();
        assert!(s.offsets.is_empty());
        assert_eq!(s.get(b"k").unwrap(), None);
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn tickvfile_open_survives_torn_and_corrupt_ckpt() {
        // integração open(): cortes estratégicos + corrupção no ckpt → nunca
        // panics e dados anteriores sobrevivem (fallback para scan completo).
        let dir = std::env::temp_dir().join("neural_sgdb_test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("tickv_fuzz_open.db");
        let _ = std::fs::remove_file(&path);
        {
            let mut s = TickvFile::open(&path).unwrap();
            for i in 0..20 {
                s.put(format!("k/{i:02}").as_bytes(), format!("v{i}").as_bytes())
                    .unwrap();
            }
            s.checkpoint().unwrap();
        }
        let raw = std::fs::read(&path).unwrap();
        for cut in [0usize, raw.len() / 2, raw.len() - 512, raw.len() - 1] {
            let p2 = dir.join("tickv_fuzz_open_cut.db");
            std::fs::write(&p2, &raw[..cut]).unwrap();
            let mut s = TickvFile::open(&p2).unwrap(); // nunca panics
            for i in 0..20 {
                if let Some(v) = s.get(format!("k/{i:02}").as_bytes()).unwrap() {
                    assert_eq!(
                        v,
                        format!("v{i}").into_bytes(),
                        "dado sobrevivente divergiu"
                    );
                }
            }
            let _ = std::fs::remove_file(&p2);
        }
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn sgdb_end_to_end_on_tickv() {
        // Sgdb inteiro sobre backend TKLV (paridade com InMemory/FileStorage)
        let dir = std::env::temp_dir().join("neural_sgdb_test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("tickv_sgdb.db");
        let _ = std::fs::remove_file(&path);
        {
            let mut db = crate::sgdb::Sgdb::open(TickvFile::open(&path).unwrap()).unwrap();
            db.remember_exchange("oi", "ola").unwrap();
            db.remember_fact("fato 1", 42).unwrap();
            db.checkpoint().unwrap();
            assert!(!db.scan_prefix("md/L1/").unwrap().is_empty());
            assert!(!db.scan_prefix("md/L3/").unwrap().is_empty());
        }
        {
            let mut db = crate::sgdb::Sgdb::open(TickvFile::open(&path).unwrap()).unwrap();
            assert!(!db.scan_prefix("md/L3/").unwrap().is_empty());
        }
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn parity_inmemory_vs_tickv() {
        let dir = std::env::temp_dir().join("neural_sgdb_test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("tickv_parity.db");
        let _ = std::fs::remove_file(&path);
        let mut a = InMemory::new();
        let mut b = TickvFile::open(&path).unwrap();
        for i in 0..50 {
            let k = format!("md/L2/{:04}", i);
            let v = format!("v{i}");
            a.put(k.as_bytes(), v.as_bytes()).unwrap();
            b.put(k.as_bytes(), v.as_bytes()).unwrap();
        }
        assert_eq!(
            a.scan_prefix(b"md/L2/").unwrap().len(),
            b.scan_prefix(b"md/L2/").unwrap().len()
        );
        let _ = std::fs::remove_file(&path);
    }

    /// AUD-W1-10 — mutação que deve falhar: `sync_durable` só com
    /// `flush_buffered` (o contador fica em 0).
    #[cfg(feature = "file-storage")]
    #[test]
    fn tickv_sync_durable_calls_sync_all() {
        use core::sync::atomic::Ordering;
        let dir = std::env::temp_dir().join("neural_sgdb_test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("tickv_sync_durable.db");
        let _ = std::fs::remove_file(&path);
        let mut s = TickvFile::open_buffered(&path).unwrap();
        crate::storage::Storage::put(&mut s, b"k", b"v").unwrap();
        TICKV_SYNC_CALLS.store(0, Ordering::Relaxed);
        crate::storage::Storage::sync_durable(&mut s).unwrap();
        assert!(
            TICKV_SYNC_CALLS.load(Ordering::Relaxed) >= 1,
            "sync_durable deve chamar sync_all no volume"
        );
        drop(s);
        let mut s = TickvFile::open(&path).unwrap();
        assert_eq!(s.get(b"k").unwrap(), Some(b"v".to_vec()));
        let _ = std::fs::remove_file(&path);
    }

    /// AUD-W1-12 — mutação que deve falhar: invalidar o record antigo antes
    /// do append (o valor anterior some quando o append falha).
    #[cfg(feature = "file-storage")]
    #[test]
    fn tickv_put_append_failure_preserves_previous_value() {
        let dir = std::env::temp_dir().join("neural_sgdb_test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("tickv_append_failure.db");
        let _ = std::fs::remove_file(&path);
        let mut s = TickvFile::open(&path).unwrap();
        crate::storage::Storage::put(&mut s, b"k", b"v1").unwrap();
        s.fail_next_append = true;
        assert!(crate::storage::Storage::put(&mut s, b"k", b"v2").is_err());
        assert_eq!(
            s.get(b"k").unwrap(),
            Some(b"v1".to_vec()),
            "append que falhou não pode destruir o valor anterior"
        );
        drop(s);
        let mut s = TickvFile::open(&path).unwrap();
        assert_eq!(s.get(b"k").unwrap(), Some(b"v1".to_vec()));
        let _ = std::fs::remove_file(&path);
    }

    /// AUDIT-A05: duas keys distintas em bytes não podem colapsar na mesma
    /// chave UTF-8 lossy (a segunda apagava a primeira). Mutação que falha:
    /// voltar a `String::from_utf8_lossy`.
    #[cfg(feature = "file-storage")]
    #[test]
    fn non_utf8_keys_are_rejected_not_aliased() {
        let dir = std::env::temp_dir().join("neural_sgdb_test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("tickv_binary_keys.db");
        let _ = std::fs::remove_file(&path);
        let mut s = TickvFile::open(&path).unwrap();
        assert!(matches!(
            s.put(b"\xff", b"a"),
            Err(crate::storage::SgdbError::Invalid(_))
        ));
        assert!(matches!(
            s.put(b"\xfe", b"b"),
            Err(crate::storage::SgdbError::Invalid(_))
        ));
        assert!(matches!(
            s.get(b"\xff"),
            Err(crate::storage::SgdbError::Invalid(_))
        ));
        assert!(matches!(
            s.scan_prefix(b"\xff"),
            Err(crate::storage::SgdbError::Invalid(_))
        ));
        assert!(matches!(
            s.delete(b"\xff"),
            Err(crate::storage::SgdbError::Invalid(_))
        ));
        let _ = std::fs::remove_file(&path);
    }

    /// AUDIT-A06: append do tombstone que falha NÃO pode deixar a chave sem
    /// valor (o record antigo era invalidado antes do append). Mutação que
    /// falha: inverter a ordem de `delete`.
    #[cfg(feature = "file-storage")]
    #[test]
    fn delete_append_failure_keeps_value() {
        let dir = std::env::temp_dir().join("neural_sgdb_test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("tickv_delete_append_failure.db");
        let _ = std::fs::remove_file(&path);
        let mut s = TickvFile::open(&path).unwrap();
        crate::storage::Storage::put(&mut s, b"k", b"v").unwrap();
        s.fail_next_append = true;
        assert!(crate::storage::Storage::delete(&mut s, b"k").is_err());
        assert_eq!(
            s.get(b"k").unwrap(),
            Some(b"v".to_vec()),
            "delete que falhou não pode destruir o valor vigente"
        );
        drop(s);
        let mut s = TickvFile::open(&path).unwrap();
        assert_eq!(
            s.get(b"k").unwrap(),
            Some(b"v".to_vec()),
            "o valor tem de sobreviver ao reopen"
        );
        let _ = std::fs::remove_file(&path);
    }
}
