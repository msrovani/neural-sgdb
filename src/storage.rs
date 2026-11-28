//! Storage trait — o contrato central do neural-sgdb.
//! Implemente 4 métodos = integrado. Entregues: `InMemory` (RAM, testes) e
//! `FileStorage` (append-log com CRC32 por registro, crash-safe, `std`).

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

/// Storage/document error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SgdbError {
    /// Falha de backend (mensagem curta estática).
    Storage(&'static str),
    /// Registro corrompido (CRC/parse).
    Corrupt,
    /// Entrada fora de contrato (ex: importância não-finita; chave sem memória).
    Invalid(&'static str),
}

/// Código de erro ESTÁVEL para branqueamento máquina (triagem s413, ISSUE 8):
/// o consumidor IA decide retry/fail-closed/escalada pelo código, não por
/// string-match. Derivado da variante; as mensagens `&'static str` seguem
/// como `Display`. `#[non_exhaustive]`: códigos novos não quebram match
/// exaustivo do consumidor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ErrorCode {
    /// Backend de storage falhou (down/IO) — tipicamente retryable.
    Storage,
    /// Registro corrompido (CRC/parse) — não retryable, requer recovery.
    Corrupt,
    /// Entrada rejeitada por contrato (key/scope/entidade/valor inválido).
    KeyRejected,
    /// Recurso não encontrado na operação (key/conflito sem memória).
    NotFound,
}

impl SgdbError {
    /// Código estável do erro (ISSUE 8). Mapeamento:
    /// `Invalid` → `KeyRejected` quando a mensagem indica rejeição de
    /// escrita ("key", "scope", "entity", "importance", "content_type",
    /// "label", "prefix"), `NotFound` quando indica ausência ("no memory",
    /// "not found", "no doc"); os demais `Invalid` caem em `KeyRejected`
    /// (o Invalid sempre sinaliza entrada fora de contrato).
    pub fn code(&self) -> ErrorCode {
        match self {
            SgdbError::Storage(_) => ErrorCode::Storage,
            SgdbError::Corrupt => ErrorCode::Corrupt,
            SgdbError::Invalid(m) => {
                const NOT_FOUND: &[&str] = &["no memory", "not found", "no doc", "no ckpt"];
                if NOT_FOUND.iter().any(|p| m.contains(p)) {
                    ErrorCode::NotFound
                } else {
                    ErrorCode::KeyRejected
                }
            }
        }
    }
}

impl core::fmt::Display for SgdbError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            SgdbError::Storage(m) => write!(f, "storage: {m}"),
            SgdbError::Corrupt => write!(f, "corrupt record"),
            SgdbError::Invalid(m) => write!(f, "invalid: {m}"),
        }
    }
}

impl core::fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let s = match self {
            ErrorCode::Storage => "storage",
            ErrorCode::Corrupt => "corrupt",
            ErrorCode::KeyRejected => "key_rejected",
            ErrorCode::NotFound => "not_found",
        };
        f.write_str(s)
    }
}

#[cfg(feature = "std")]
impl std::error::Error for SgdbError {}

/// Nível de durabilidade garantido por um backend (maturation P4).
///
/// Durabilidade ≠ persistência: "write retornou Ok" não significa "sobreviveu
/// a power loss". Os níveis são cumulativos:
///
/// - `Buffered`: dados no buffer do OS — sobrevive a crash do processo, NÃO a
///   power loss.
/// - `Flushed`: write + flush — sobrevive a crash do processo; NÃO garante
///   sobrevivência a power loss em hardware real.
/// - `Durable`: write + flush + sync (fsync/fdatasync) — sobrevive a power
///   loss.
///
/// O default do crate é `Flushed` (performance). `sync_durable()` é a
/// operação explícita para quem precisa de `Durable` (ex: checkpoint) — o
/// caller decide o custo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Durability {
    Buffered,
    Flushed,
    Durable,
}

/// Backend plugável. Semântica: append-log power-loss safe — `put` idempotente,
/// `delete` grava tombstone; o crate garante CRC + recuperação de crash sobre
/// qualquer impl que siga essa semântica.
/// Resultado de `scan_prefix`: pares (key, val) em ordem lexicográfica.
/// Alias evita `type_complexity` no trait público (API estável).
pub type ScanResult = Vec<(Vec<u8>, Vec<u8>)>;
/// Visitante de varredura sem materializar (v1.7.0).
pub type VisitFn<'a> = dyn FnMut(&[u8], &[u8]) -> Result<(), SgdbError> + 'a;

/// v1.2.1: forward impl p/ `Box<dyn Storage>` — hosts que escolhem o backend
/// em runtime (ex.: MCP server com TickvFile buffered opt-in) passam o box
/// para `Sgdb::open(impl Storage)`; o trait object despacha os métodos.
impl Storage for Box<dyn Storage> {
    fn name(&self) -> &'static str {
        (**self).name()
    }
    fn put(&mut self, key: &[u8], val: &[u8]) -> Result<(), SgdbError> {
        (**self).put(key, val)
    }
    fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>, SgdbError> {
        (**self).get(key)
    }
    fn scan_prefix(&mut self, prefix: &[u8]) -> Result<ScanResult, SgdbError> {
        (**self).scan_prefix(prefix)
    }
    fn scan_prefix_visit(
        &mut self,
        prefix: &[u8],
        visit: &mut VisitFn<'_>,
    ) -> Result<(), SgdbError> {
        (**self).scan_prefix_visit(prefix, visit)
    }
    fn delete(&mut self, key: &[u8]) -> Result<(), SgdbError> {
        (**self).delete(key)
    }
    fn durability(&self) -> Durability {
        (**self).durability()
    }
    fn capacity_bytes(&self) -> Option<u64> {
        (**self).capacity_bytes()
    }
    fn used_bytes(&self) -> Option<u64> {
        (**self).used_bytes()
    }
    fn recovery_skipped_bytes(&self) -> u64 {
        (**self).recovery_skipped_bytes()
    }
    fn recovery_after_gap(&self) -> bool {
        (**self).recovery_after_gap()
    }
    fn sync_durable(&mut self) -> Result<(), SgdbError> {
        (**self).sync_durable()
    }
    /// Fix pós-1.6.0: o `Engine` guarda `Box<dyn Storage>` — sem este forward a
    /// resolução de método caía no default no-op do trait e `Sgdb::compact()`
    /// (aka `curate op=compact`) nunca reescrevia o backend.
    fn compact(&mut self) -> Result<(), SgdbError> {
        (**self).compact()
    }
    /// Fix 1.6.2: mesma armadilha do `compact` — sem o forward o MCP leria o
    /// default `false` e reportaria "sem compactação" num backend que compacta.
    fn supports_compact(&self) -> bool {
        (**self).supports_compact()
    }
    /// Idem para o batch opcional: o default faria um `put` por item e
    /// perderia o `write_all` único dos backends `Flushed`.
    fn put_many(&mut self, items: &[(&[u8], &[u8])]) -> Result<(), SgdbError> {
        (**self).put_many(items)
    }
}

pub trait Storage: Send {
    fn name(&self) -> &'static str;
    fn put(&mut self, key: &[u8], val: &[u8]) -> Result<(), SgdbError>;
    fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>, SgdbError>;
    fn scan_prefix(&mut self, prefix: &[u8]) -> Result<ScanResult, SgdbError>;

    /// Varredura SEM materializar: visita `(key, value)` EMPRESTADOS.
    ///
    /// v1.7.0 (open): o default conservador delega a `scan_prefix` (copia),
    /// backends que conseguem emprestar do proprio mapa sobrescrevem — o
    /// `rebuild_indices_from_storage` deixa de clonar TODOS os docs.
    fn scan_prefix_visit(
        &mut self,
        prefix: &[u8],
        visit: &mut VisitFn<'_>,
    ) -> Result<(), SgdbError> {
        for (k, v) in self.scan_prefix(prefix)? {
            visit(&k, &v)?;
        }
        Ok(())
    }
    fn delete(&mut self, key: &[u8]) -> Result<(), SgdbError>;

    /// Nível de durabilidade garantido pelo `put` deste backend.
    /// Default `Buffered` — backends que fazem flush por write reportam
    /// `Flushed`; quem faz sync reporta `Durable`.
    fn durability(&self) -> Durability {
        Durability::Buffered
    }

    /// Persistência durável explícita (fsync/fdatasync quando suportado).
    /// No-op por default; o backend reporta o nível real via `durability()`.
    /// Não é chamado automaticamente pelo crate — o caller decide (ex:
    /// checkpoint = Durable, turno = Flushed).
    fn sync_durable(&mut self) -> Result<(), SgdbError> {
        Ok(())
    }

    /// Compacta o backend: reescreve o live set e remove o lixo do
    /// append-log (overwrites antigos, tombstones, órfãos). Default no-op —
    /// backends RAM/append-only não têm o que reescrever. Exposto por
    /// `Sgdb::compact()` e por `curate op=compact` (v1.6.0).
    fn compact(&mut self) -> Result<(), SgdbError> {
        Ok(())
    }

    /// O backend tem compactação REAL? Default `false`: `compact()` acima é um
    /// no-op (RAM / append-only puro não tem live set a reescrever) e o chamador
    /// deve reportar isso em vez de afirmar que compactou. `FileStorage` e
    /// `TickvFile` sobrescrevem com `true` (v1.6.2).
    fn supports_compact(&self) -> bool {
        false
    }

    /// Capacidade total do backend em BYTES (`None` = ilimitado / desconhecido).
    ///
    /// Triagem s413 ISSUE 3 (o `oob` do consumidor embedded): sem este seam o
    /// host não tem como pré-checar espaço e só descobre a falta NO meio do
    /// write. `None` é o default HONESTO — um backend que não sabe não inventa
    /// número (mesma doutrina do `open_rebuild_ms` no `no_std`).
    fn capacity_bytes(&self) -> Option<u64> {
        None
    }

    /// Bytes em uso (payloads + side-tables). `None` = o backend não conta.
    /// Usado por `validate` §7 quando `capacity_bytes()` é `Some`.
    fn used_bytes(&self) -> Option<u64> {
        None
    }

    /// AUD-W1-11: bytes de lixo pulados pelo recovery (0 = nada pulado).
    fn recovery_skipped_bytes(&self) -> u64 {
        0
    }

    /// AUD-W1-11: o recovery pulou uma lacuna e ACHOU records válidos depois
    /// (em vez de truncar e perder writes que retornaram `Ok`).
    fn recovery_after_gap(&self) -> bool {
        false
    }

    /// Batch put — default: loop de `put`; backends `Flushed` podem sobrescrever
    /// para um único `write_all` + `flush` (MG4). Mantém contrato CRUD.
    fn put_many(&mut self, items: &[(&[u8], &[u8])]) -> Result<(), SgdbError> {
        for (k, v) in items {
            self.put(k, v)?;
        }
        Ok(())
    }
}

/// RAM-only (testes/prototipagem). Volátil — não persiste.
#[derive(Default)]
pub struct InMemory {
    map: BTreeMap<Vec<u8>, Vec<u8>>,
}

impl InMemory {
    pub fn new() -> Self {
        Self::default()
    }
}

/// Snapshot RAM com export/import determinístico (v1.1.15 §4 P1, WASM/OPFS).
/// Mesmo contrato `Storage` do `InMemory`, mas serializa o mapa em bytes
/// (`to_bytes`/`from_bytes`: `u32le N + (klen u32le + key + vlen u32le + val)*`)
/// para o host persistir onde quiser (OPFS/IndexedDB/localStorage) sem DEP do
/// lib. `from_bytes` rejeita truncamento (nunca panic).
#[derive(Default)]
pub struct SnapshotStorage {
    map: BTreeMap<Vec<u8>, Vec<u8>>,
}

impl SnapshotStorage {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&(self.map.len() as u32).to_le_bytes());
        for (k, v) in self.map.iter() {
            out.extend_from_slice(&(k.len() as u32).to_le_bytes());
            out.extend_from_slice(k);
            out.extend_from_slice(&(v.len() as u32).to_le_bytes());
            out.extend_from_slice(v);
        }
        out
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, SgdbError> {
        let rd = |off: usize| -> Option<u32> {
            if off + 4 > bytes.len() {
                return None;
            }
            Some(u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]))
        };
        let n = rd(0).ok_or(SgdbError::Corrupt)? as usize;
        if n > 1_000_000 {
            return Err(SgdbError::Corrupt);
        }
        let mut off = 4usize;
        let mut map = BTreeMap::new();
        for _ in 0..n {
            let kl = rd(off).ok_or(SgdbError::Corrupt)? as usize;
            off += 4;
            if kl > crate::limits::MAX_KLEN || off + kl > bytes.len() {
                return Err(SgdbError::Corrupt);
            }
            let k = bytes[off..off + kl].to_vec();
            off += kl;
            let vl = rd(off).ok_or(SgdbError::Corrupt)? as usize;
            off += 4;
            if vl > crate::limits::MAX_VLEN || off + vl > bytes.len() {
                return Err(SgdbError::Corrupt);
            }
            let v = bytes[off..off + vl].to_vec();
            off += vl;
            map.insert(k, v);
        }
        if off != bytes.len() {
            return Err(SgdbError::Corrupt);
        }
        Ok(Self { map })
    }
}

impl Storage for SnapshotStorage {
    fn name(&self) -> &'static str {
        "snapshot"
    }
    fn put(&mut self, key: &[u8], val: &[u8]) -> Result<(), SgdbError> {
        self.map.insert(key.to_vec(), val.to_vec());
        Ok(())
    }
    fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>, SgdbError> {
        Ok(self.map.get(key).cloned())
    }
    fn scan_prefix(&mut self, prefix: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>, SgdbError> {
        let mut out = Vec::new();
        for (k, v) in self.map.iter() {
            if k.starts_with(prefix) {
                out.push((k.clone(), v.clone()));
            }
        }
        Ok(out)
    }
    fn scan_prefix_visit(
        &mut self,
        prefix: &[u8],
        visit: &mut VisitFn<'_>,
    ) -> Result<(), SgdbError> {
        for (k, v) in self.map.iter() {
            if k.starts_with(prefix) {
                visit(k, v)?;
            }
        }
        Ok(())
    }
    fn delete(&mut self, key: &[u8]) -> Result<(), SgdbError> {
        self.map.remove(key);
        Ok(())
    }
}

impl Storage for InMemory {
    fn name(&self) -> &'static str {
        "in-memory"
    }
    fn durability(&self) -> Durability {
        // RAM pura — não sobrevive a crash nem power loss
        Durability::Buffered
    }
    fn used_bytes(&self) -> Option<u64> {
        // RAM: o "uso" é a soma dos valores (sem overhead de log) — é uma
        // MÉTRICA de conteúdo, não de mídia, e por isso fica em `used_bytes`.
        Some(
            self.map
                .values()
                .map(|v| v.len() as u64)
                .sum::<u64>(),
        )
    }
    fn put(&mut self, key: &[u8], val: &[u8]) -> Result<(), SgdbError> {
        self.map.insert(key.to_vec(), val.to_vec());
        Ok(())
    }
    fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>, SgdbError> {
        Ok(self.map.get(key).cloned())
    }
    fn scan_prefix(&mut self, prefix: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>, SgdbError> {
        let mut out = Vec::new();
        for (k, v) in self.map.iter() {
            if k.starts_with(prefix) {
                out.push((k.clone(), v.clone()));
            }
        }
        Ok(out)
    }
    fn scan_prefix_visit(
        &mut self,
        prefix: &[u8],
        visit: &mut VisitFn<'_>,
    ) -> Result<(), SgdbError> {
        for (k, v) in self.map.iter() {
            if k.starts_with(prefix) {
                visit(k, v)?;
            }
        }
        Ok(())
    }
    fn delete(&mut self, key: &[u8]) -> Result<(), SgdbError> {
        self.map.remove(key);
        Ok(())
    }
}

/// CRC32 (IEEE 802.3, polinômio 0xEDB88320).
///
/// Tabela de 256 (const fn, zero-dep, no_std-safe): 1 op/byte em vez de 8
/// shifts+braço por byte — medido ~384 MiB/s → ~3 GiB/s. Mesmo resultado da
/// versão bitwise (golden `crc32_known_vector` e TKLV pinam o layout).
const fn crc32_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u32;
        let mut j = 0;
        while j < 8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
            j += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

static CRC32_TABLE: [u32; 256] = crc32_table();

fn crc32_update(crc: u32, data: &[u8]) -> u32 {
    let mut crc = crc;
    for &b in data {
        crc = (crc >> 8) ^ CRC32_TABLE[((crc ^ b as u32) & 0xFF) as usize];
    }
    crc
}

#[inline(always)]
pub fn crc32(data: &[u8]) -> u32 {
    !crc32_update(0xFFFF_FFFF, data)
}

/// CRC32 sobre key‖val SEM concatenar (CRC é streaming): evita a alocação de
/// um Vec temporário por record em todo append + recovery de FileStorage.
/// Gate `file-storage`: sem a feature é dead-code (deny(warnings) no no_std).
#[cfg(feature = "file-storage")]
pub(crate) fn crc32_parts(a: &[u8], b: &[u8]) -> u32 {
    !crc32_update(crc32_update(0xFFFF_FFFF, a), b)
}

/// Append-log em arquivo (feature `file-storage`): registros
/// `[klen u32][vlen u32][crc u32][key][val]`, tombstone = vlen `u32::MAX`.
/// Recovery determinístico: records válidos são aplicados em ordem (last-wins
/// por key). Um record inválido (CRC falho, klen/vlen fora dos limites,
/// header malformado, cauda cortada) NÃO encerra a leitura (AUD-W1-11): o
/// parser procura o próximo record válido byte a byte e continua — writes que
/// retornaram `Ok` depois de um write parcial continuam legíveis. Só a cauda
/// sem nenhum record válido depois é truncada no open.
#[cfg(feature = "file-storage")]
pub struct FileStorage {
    path: std::path::PathBuf,
    map: BTreeMap<Vec<u8>, Vec<u8>>,
    /// Handle de append persistente e LAZY (perf): evita abrir+fechar o
    /// arquivo em CADA put — medido ~422µs/op vs ~8µs InMemory antes. Abre no
    /// primeiro `append`; `None` antes do primeiro put e durante `compact()`
    /// (fechado antes do rename — não apontar para inode/objeto antigo).
    file: Option<std::fs::File>,
    /// AUD-W1-11: bytes de lixo pulados no recovery + se houve retomada.
    skipped_bytes: u64,
    recovered_after_gap: bool,
    /// Seam de teste: força erro de flush DEPOIS do write, exercitando o
    /// rollback do `append` com bytes realmente gravados.
    #[cfg(test)]
    fail_next_flush: bool,
}

/// AUD-W1-10: chamadas de `sync_all` feitas pelo `compact` (tmp + diretório).
#[cfg(all(test, feature = "file-storage"))]
static SYNC_CALLS: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

#[cfg(feature = "file-storage")]
const TOMBSTONE: u32 = u32::MAX;

/// Record aceito no recovery: (fim no buffer, chave se tombstone, valor).
#[cfg(feature = "file-storage")]
type RecoveredRecord<'a> = (usize, Option<&'a [u8]>, &'a [u8]);

/// Limites de sanidade do parser (paridade com TKLV). Centralizados em
/// `crate::limits` (P1-3).
#[cfg(feature = "file-storage")]
use crate::limits::{MAX_KLEN, MAX_VLEN};

/// Parse seguro de u32 LE: retorna `None` se o slice é curto — nunca panics
/// em dados externos (maturation P2: parsing safety). `pub(crate)` para o
/// codec TKLV (tickv.rs) reutilizar; puro e no_std-safe, sem gate.
pub(crate) fn le32(b: &[u8]) -> Option<u32> {
    if b.len() < 4 {
        return None;
    }
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

#[cfg(feature = "file-storage")]
impl FileStorage {
    pub fn open(path: impl AsRef<std::path::Path>) -> std::io::Result<Self> {
        let path = path.as_ref().to_path_buf();
        // HOT TEST v1.1 (2026-08-13): o handle de append é LAZY e o append
        // falhava com `storage: open append` quando o diretório pai não
        // existia (`.nsgdb/` no MCP). Criar o pai aqui torna `open` o único
        // ponto de falha — paridade com TickvFile.
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() && !parent.exists() {
                std::fs::create_dir_all(parent)?;
            }
        }
        // AUD-W1-10: tmp órfão de uma compactação interrompida (crash entre o
        // create e o rename) não sobrevive ao open — o original é a verdade.
        let _ = std::fs::remove_file(path.with_extension("compact.tmp"));
        let mut map = BTreeMap::new();
        let mut skipped_bytes = 0u64;
        let mut recovered_after_gap = false;
        if path.exists() {
            let data = std::fs::read(&path)?;
            let mut off = 0usize;
            let mut valid_end = 0usize;
            // AUD-W1-11: record inválido no MEIO não trunca mais — procura o
            // próximo record válido (header + CRC) byte a byte e continua.
            let mut gap_from: Option<usize> = None;
            while off + 12 <= data.len() {
                // Um record só é aceito com header plausível, bounds
                // checked e CRC válido; qualquer falha = candidato a lixo.
                let mut record: Option<RecoveredRecord<'_>> = None;
                if let (Some(klen), Some(vlen), Some(crc)) = (
                    le32(&data[off..off + 4]),
                    le32(&data[off + 4..off + 8]),
                    le32(&data[off + 8..off + 12]),
                ) {
                    let klen = klen as usize;
                    if klen <= MAX_KLEN {
                        // TOMBSTONE PRIMEIRO: vlen = u32::MAX é delete válido.
                        if vlen == TOMBSTONE {
                            if let Some(end) = off
                                .checked_add(12)
                                .and_then(|e| e.checked_add(klen))
                            {
                                if end <= data.len() {
                                    let key = &data[off + 12..end];
                                    // MED #3: tombstone também confere CRC.
                                    if crc32(key) == crc {
                                        record = Some((end, Some(key), &data[0..0]));
                                    }
                                }
                            }
                        } else if (vlen as usize) <= MAX_VLEN {
                            if let Some(end) = off
                                .checked_add(12)
                                .and_then(|e| e.checked_add(klen))
                                .and_then(|e| e.checked_add(vlen as usize))
                            {
                                if end <= data.len() {
                                    let key = &data[off + 12..off + 12 + klen];
                                    let val = &data[off + 12 + klen..end];
                                    // CRC cobre key‖val, streaming sem concat.
                                    if crc32_parts(key, val) == crc {
                                        record = Some((end, None, val));
                                    }
                                }
                            }
                        }
                    }
                }
                match record {
                    Some((end, tomb_key, val)) => {
                        if let Some(g) = gap_from.take() {
                            skipped_bytes += (off - g) as u64;
                            recovered_after_gap = true;
                        }
                        match tomb_key {
                            Some(k) => {
                                map.remove(k);
                            }
                            None => {
                                let klen = le32(&data[off..off + 4]).unwrap_or(0) as usize;
                                let key = &data[off + 12..off + 12 + klen];
                                map.insert(key.to_vec(), val.to_vec());
                            }
                        }
                        off = end;
                        valid_end = end;
                    }
                    None => {
                        // Não é record válido aqui: avança UM byte e tenta de
                        // novo. Avançar por 512 perderia writes reais (o
                        // append é contíguo e não alinhado).
                        if gap_from.is_none() {
                            gap_from = Some(off);
                        }
                        off += 1;
                    }
                }
            }
            if let Some(g) = gap_from {
                skipped_bytes += data.len().saturating_sub(g) as u64;
            }
            // Trunca cauda inválida (crash/corrupção) — determinístico
            if valid_end < data.len() {
                use std::io::{Seek, SeekFrom};
                let mut f = std::fs::OpenOptions::new()
                    .write(true)
                    .open(&path)?;
                f.seek(SeekFrom::Start(valid_end as u64))?;
                f.set_len(valid_end as u64)?;
            }
        }
        // Handle de append é LAZY (abre no primeiro append): manter o open()
        // sem custo extra de syscall — open/close estressado não paga um
        // CreateFile que não usará (medido 404µs→585µs com open eager).
        Ok(FileStorage {
            path,
            map,
            file: None,
            skipped_bytes,
            recovered_after_gap,
            #[cfg(test)]
            fail_next_flush: false,
        })
    }

    /// MG4: batch append — escreve N records com um único `write_all` + `flush`.
    /// Mantém `Flushed` por lote, não por record. Usado por `remember_exchange`
    /// (L1+L2) e pelo host scheduler (`compact`+batch). Sem quebrar o trait.
    #[allow(dead_code)]
    pub fn put_batch(&mut self, items: &[(&[u8], &[u8])]) -> Result<(), SgdbError> {
        use std::io::Write;
        if items.is_empty() {
            return Ok(());
        }
        for (k, v) in items {
            if k.len() > MAX_KLEN || v.len() > MAX_VLEN {
                return Err(SgdbError::Storage("limits"));
            }
        }
        // monta buffer contíguo para um único syscall
        let total: usize = items.iter().map(|(k, v)| 12 + k.len() + v.len()).sum();
        let mut buf = Vec::with_capacity(total);
        for (key, val) in items {
            let vlen = if val.is_empty() { TOMBSTONE } else { val.len() as u32 };
            buf.extend_from_slice(&(key.len() as u32).to_le_bytes());
            buf.extend_from_slice(&vlen.to_le_bytes());
            buf.extend_from_slice(&crc32_parts(key, val).to_le_bytes());
            buf.extend_from_slice(key);
            buf.extend_from_slice(val);
        }
        if self.file.is_none() {
            self.file = Some(
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&self.path)
                    .map_err(|_| SgdbError::Storage("open append"))?,
            );
        }
        // AUD-W1-11: lote é tudo-ou-nada por record — rollback do lote inteiro.
        let start = self
            .file
            .as_mut()
            .unwrap()
            .metadata()
            .map(|m| m.len())
            .unwrap_or(0);
        if self.file.as_mut().unwrap().write_all(&buf).is_err() {
            self.rollback_to(start);
            return Err(SgdbError::Storage("write"));
        }
        if self.file.as_mut().unwrap().flush().is_err() {
            self.rollback_to(start);
            return Err(SgdbError::Storage("flush"));
        }
        for (key, val) in items {
            if val.is_empty() {
                self.map.remove(*key);
            } else {
                self.map.insert(key.to_vec(), val.to_vec());
            }
        }
        Ok(())
    }

    fn append(&mut self, key: &[u8], val: &[u8]) -> Result<(), SgdbError> {
        use std::io::Write;
        // Bounds check ANTES do append (bughunt #11): um valor/chave acima dos
        // limites (MAX_KLEN/MAX_VLEN) era aceito aqui mas REJEITADO no recovery
        // (open), que para e TRUNCA o arquivo — apagando silenciosamente todos
        // os registros posteriores. Rejeitar na escrita = paridade com TickvFile.
        if key.len() > MAX_KLEN || val.len() > MAX_VLEN {
            return Err(SgdbError::Storage("limits"));
        }
        let vlen = if val.is_empty() {
            TOMBSTONE // delete: marker vlen
        } else {
            val.len() as u32
        };
        let mut buf = Vec::with_capacity(12 + key.len() + val.len());
        buf.extend_from_slice(&(key.len() as u32).to_le_bytes());
        buf.extend_from_slice(&vlen.to_le_bytes());
        // CRC cobre key‖val — streaming sem concatenar (menos 1 alocação/put)
        buf.extend_from_slice(&crc32_parts(key, val).to_le_bytes());
        buf.extend_from_slice(key);
        buf.extend_from_slice(val);
        // append(true) => cada write_all vai ao fim do arquivo (O_APPEND /
        // FILE_APPEND_DATA); flush em File é no-op (dados já no OS).
        if self.file.is_none() {
            self.file = Some(
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&self.path)
                    .map_err(|_| SgdbError::Storage("open append"))?,
            );
        }
        // AUD-W1-11: write parcial não pode deixar lixo no meio do stream —
        // guarda o comprimento e volta ao estado anterior em qualquer erro.
        let start = self
            .file
            .as_mut()
            .unwrap()
            .metadata()
            .map(|m| m.len())
            .unwrap_or(0);
        if self.file.as_mut().unwrap().write_all(&buf).is_err() {
            self.rollback_to(start);
            return Err(SgdbError::Storage("write"));
        }
        #[cfg(test)]
        let flush_res: std::io::Result<()> = if self.fail_next_flush {
            self.fail_next_flush = false;
            Err(std::io::Error::other("injected flush failure"))
        } else {
            self.file.as_mut().unwrap().flush()
        };
        #[cfg(not(test))]
        let flush_res = self.file.as_mut().unwrap().flush();
        if flush_res.is_err() {
            self.rollback_to(start);
            return Err(SgdbError::Storage("flush"));
        }
        Ok(())
    }

    /// AUD-W1-11: volta o append-log ao comprimento `start` depois de um
    /// write/flush que falhou. No Windows o handle aberto com `append` não
    /// tem FILE_WRITE_DATA (SetEndOfFile → acesso negado), então cai num
    /// handle próprio de escrita; no Unix o `set_len` do próprio handle basta.
    fn rollback_to(&mut self, start: u64) {
        if let Some(f) = self.file.as_mut() {
            if f.set_len(start).is_ok() {
                return;
            }
        }
        if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&self.path) {
            let _ = f.set_len(start);
        }
    }

    /// Compactação (maturation P4): reescreve o **live set** (map atual) como
    /// records frescos num arquivo temporário e troca atomicamente via rename.
    ///
    /// - Preserva keys vivas; remove tombstones e versões obsoletas (map já é
    ///   last-wins, e keys deletadas não estão no map).
    /// - Crash-safe: enquanto o temp não é renomeado, o arquivo original
    ///   permanece íntegro (recovery normal). Um temp órfão é sobrescrito na
    ///   próxima compactação.
    /// - Explícito/manual — sem threads nem async (decisão da sprint §7).
    pub fn compact(&mut self) -> Result<(), SgdbError> {
        use std::io::Write;
        let tmp = self.path.with_extension("compact.tmp");
        let mut f = std::fs::File::create(&tmp)
            .map_err(|_| SgdbError::Storage("compact create"))?;
        for (key, val) in self.map.iter() {
            let mut buf = Vec::with_capacity(12 + key.len() + val.len());
            buf.extend_from_slice(&(key.len() as u32).to_le_bytes());
            // LOW #4 (review P6): espelha o append — valor vazio = TOMBSTONE,
            // senão a mesma chave mudaria de significado pós-compactação
            // (append grava u32::MAX p/ delete; compact gravaria vlen=0 = put)
            let vlen = if val.is_empty() { TOMBSTONE } else { val.len() as u32 };
            buf.extend_from_slice(&vlen.to_le_bytes());
            buf.extend_from_slice(&crc32_parts(key, val).to_le_bytes());
            buf.extend_from_slice(key);
            buf.extend_from_slice(val);
            f.write_all(&buf)
                .map_err(|_| SgdbError::Storage("compact write"))?;
        }
        // AUD-W1-10: rename dá atomicidade de NAMESPACE, não durabilidade.
        // Sem `sync_all` no tmp, um crash pode deixar o original trocado por
        // conteúdo vazio/parcial (o tmp existia só no page cache).
        f.sync_all()
            .map_err(|_| SgdbError::Storage("compact sync"))?;
        #[cfg(all(test, feature = "file-storage"))]
        SYNC_CALLS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        drop(f);
        // Fecha o handle persistente ANTES do rename: com um handle aberto,
        // escrever no inode/objeto antigo pós-rename seria perda de dados
        // (Unix: inode órfão; Windows: objeto trocado). Reabre LAZY no próximo
        // append (agora no novo arquivo).
        self.file = None;
        // troca atômica: rename sobre o original (Windows: MoveFileEx replace)
        std::fs::rename(&tmp, &self.path)
            .map_err(|_| SgdbError::Storage("compact rename"))?;
        // Durabilidade do rename: fsync do DIRETÓRIO (Unix). Windows não
        // expõe fsync de diretório via std — o `sync_all` do tmp acima é o
        // limite honesto lá (documentado no README/MCP).
        #[cfg(unix)]
        {
            let dir = self
                .path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| std::path::Path::new("."));
            if let Ok(d) = std::fs::File::open(dir) {
                d.sync_all()
                    .map_err(|_| SgdbError::Storage("compact dir sync"))?;
                #[cfg(test)]
                SYNC_CALLS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            }
        }
        Ok(())
    }
}

#[cfg(feature = "file-storage")]
impl Storage for FileStorage {
    fn name(&self) -> &'static str {
        "file"
    }
    /// Rewrite atômico do append-log (temp + rename) — o único caminho que
    /// devolve o espaço de versões mortas ao sistema de arquivos.
    fn compact(&mut self) -> Result<(), SgdbError> {
        FileStorage::compact(self)
    }
    fn supports_compact(&self) -> bool {
        true
    }
    fn used_bytes(&self) -> Option<u64> {
        // Arquivo CRESCENTE: `capacity_bytes` é `None` (não tem teto) mas o
        // consumo é honesto — é o número que o operador precisa antes de
        // encher o disco.
        std::fs::metadata(&self.path).ok().map(|m| m.len())
    }
    fn durability(&self) -> Durability {
        // write + flush por append → sobrevive a crash de processo; NÃO
        // garante power loss (fsync é explícito via sync_durable)
        Durability::Flushed
    }
    fn recovery_skipped_bytes(&self) -> u64 {
        self.skipped_bytes
    }
    fn recovery_after_gap(&self) -> bool {
        self.recovered_after_gap
    }
    fn sync_durable(&mut self) -> Result<(), SgdbError> {
        // fsync/fdatasync real: força dados do page cache para o dispositivo.
        // Handle read+write: no Windows, FlushFileBuffers (sync_all) exige
        // acesso de escrita — handle read-only falha.
        let f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&self.path)
            .map_err(|_| SgdbError::Storage("open sync"))?;
        f.sync_all().map_err(|_| SgdbError::Storage("sync_all"))
    }
    fn put_many(&mut self, items: &[(&[u8], &[u8])]) -> Result<(), SgdbError> {
        self.put_batch(items)
    }

    fn put(&mut self, key: &[u8], val: &[u8]) -> Result<(), SgdbError> {
        self.append(key, val)?;
        // Valor vazio == tombstone no log (vlen u32::MAX) — o mapa deve
        // espelhar o mesmo (bughunt #11): senão put(k, &[]) devolveria
        // Some([]) em sessão mas None após reopen (last-wins inconsistente
        // entre os dois pontos de leitura).
        if val.is_empty() {
            self.map.remove(key);
        } else {
            self.map.insert(key.to_vec(), val.to_vec());
        }
        Ok(())
    }
    fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>, SgdbError> {
        Ok(self.map.get(key).cloned())
    }
    fn scan_prefix(&mut self, prefix: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>, SgdbError> {
        let mut out = Vec::new();
        for (k, v) in self.map.iter() {
            if k.starts_with(prefix) {
                out.push((k.clone(), v.clone()));
            }
        }
        Ok(out)
    }
    fn scan_prefix_visit(
        &mut self,
        prefix: &[u8],
        visit: &mut VisitFn<'_>,
    ) -> Result<(), SgdbError> {
        for (k, v) in self.map.iter() {
            if k.starts_with(prefix) {
                visit(k, v)?;
            }
        }
        Ok(())
    }
    fn delete(&mut self, key: &[u8]) -> Result<(), SgdbError> {
        self.append(key, &[])?;
        self.map.remove(key);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_known_vector() {
        // CRC32("123456789") = 0xCBF43926 (vetor de referência)
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn in_memory_basics() {
        let mut s = InMemory::new();
        s.put(b"a", b"1").unwrap();
        s.put(b"ab", b"2").unwrap();
        s.put(b"b", b"3").unwrap();
        assert_eq!(s.get(b"a").unwrap(), Some(b"1".to_vec()));
        assert_eq!(s.scan_prefix(b"a").unwrap().len(), 2);
        s.delete(b"a").unwrap();
        assert!(s.get(b"a").unwrap().is_none());
        assert_eq!(s.scan_prefix(b"a").unwrap().len(), 1);
    }

    #[test]
    fn box_forwards_optional_storage_methods() {
        // Fix pós-1.6.0: `AiosDatabaseEngine` guarda `Box<dyn Storage>` e chama os
        // métodos OPCIONAIS do trait. Sem forward explícito no
        // `impl Storage for Box<dyn Storage>`, a resolução cai no default do
        // trait — `compact()` virava no-op e `Sgdb::compact()` era placebo.
        // Backend espião registra o que atravessa o Box.
        use core::sync::atomic::{AtomicUsize, Ordering};
        static COMPACTS: AtomicUsize = AtomicUsize::new(0);
        static BATCHES: AtomicUsize = AtomicUsize::new(0);
        struct Spy;
        impl Storage for Spy {
            fn name(&self) -> &'static str {
                "spy"
            }
            fn put(&mut self, _k: &[u8], _v: &[u8]) -> Result<(), SgdbError> {
                Ok(())
            }
            fn get(&mut self, _k: &[u8]) -> Result<Option<Vec<u8>>, SgdbError> {
                Ok(None)
            }
            fn scan_prefix(&mut self, _p: &[u8]) -> Result<ScanResult, SgdbError> {
                Ok(Vec::new())
            }
            fn delete(&mut self, _k: &[u8]) -> Result<(), SgdbError> {
                Ok(())
            }
            fn compact(&mut self) -> Result<(), SgdbError> {
                COMPACTS.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
            fn supports_compact(&self) -> bool {
                true
            }
            fn put_many(&mut self, _items: &[(&[u8], &[u8])]) -> Result<(), SgdbError> {
                BATCHES.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        }
        let mut boxed: Box<dyn Storage> = Box::new(Spy);
        assert!(boxed.supports_compact(), "Box engoliu supports_compact");
        boxed.compact().unwrap();
        boxed.put_many(&[(b"k" as &[u8], b"v" as &[u8])]).unwrap();
        assert_eq!(COMPACTS.load(Ordering::SeqCst), 1, "Box engoliu compact");
        assert_eq!(BATCHES.load(Ordering::SeqCst), 1, "Box engoliu put_many");
    }

    #[test]
    fn durability_levels_reported() {
        // Durability honesta (maturation P4): InMemory = Buffered (RAM pura)
        let im = InMemory::new();
        assert_eq!(im.durability(), Durability::Buffered);
        #[cfg(feature = "file-storage")]
        {
            // FileStorage = Flushed (write+flush, sem fsync automático)
            let dir = std::env::temp_dir().join("neural_sgdb_test");
            let _ = std::fs::create_dir_all(&dir);
            let p = dir.join("dur.db");
            let _ = std::fs::remove_file(&p);
            let mut fs = FileStorage::open(&p).unwrap();
            assert_eq!(fs.durability(), Durability::Flushed);
            fs.put(b"k", b"v").unwrap();
            // sync_durable explícito funciona (fsync real em arquivo)
            assert!(fs.sync_durable().is_ok());
            let mut fs2 = FileStorage::open(&p).unwrap();
            assert_eq!(fs2.get(b"k").unwrap(), Some(b"v".to_vec()));
            let _ = std::fs::remove_file(&p);
        }
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn file_roundtrip() {
        let dir = std::env::temp_dir().join("neural_sgdb_test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("roundtrip.db");
        let _ = std::fs::remove_file(&path);
        {
            let mut s = FileStorage::open(&path).unwrap();
            s.put(b"k1", b"v1").unwrap();
            s.put(b"k2", b"v2").unwrap();
        }
        {
            let mut s = FileStorage::open(&path).unwrap();
            assert_eq!(s.get(b"k1").unwrap(), Some(b"v1".to_vec()));
            assert_eq!(s.get(b"k2").unwrap(), Some(b"v2".to_vec()));
        }
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn file_crash_tail() {
        use std::io::Write;
        let dir = std::env::temp_dir().join("neural_sgdb_test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("crash.db");
        let _ = std::fs::remove_file(&path);
        {
            let mut s = FileStorage::open(&path).unwrap();
            s.put(b"a", b"1").unwrap();
            s.put(b"b", b"2").unwrap();
        }
        // Simula crash: cauda parcial/truncada
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        f.write_all(b"\x05\x00\x00\x00\xde\xad\xbe\xefgarbage").unwrap();
        drop(f);
        {
            let mut s = FileStorage::open(&path).unwrap();
            assert_eq!(s.get(b"a").unwrap(), Some(b"1".to_vec()));
            assert_eq!(s.get(b"b").unwrap(), Some(b"2".to_vec()));
        }
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn file_delete_tombstone() {
        let dir = std::env::temp_dir().join("neural_sgdb_test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("del.db");
        let _ = std::fs::remove_file(&path);
        {            let mut s = FileStorage::open(&path).unwrap();
            s.put(b"x", b"1").unwrap();
            s.delete(b"x").unwrap();
        }
        {
            let mut s = FileStorage::open(&path).unwrap();
            assert!(s.get(b"x").unwrap().is_none());
        }
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn put_oversized_rejected_before_append() {
        // bughunt #11: um valor acima de MAX_VLEN era ACEITO no put mas
        // REJEITADO no recovery (open), que para e TRUNCA o arquivo — todos os
        // registros posteriores eram silenciosamente apagados. A escrita deve
        // falhar na origem (paridade com TickvFile), preservando o log.
        let p = tmp_path("fz_oversize.db");
        {
            let mut s = FileStorage::open(&p).unwrap();
            s.put(b"a", b"1").unwrap();
            let big = vec![0u8; MAX_VLEN + 1];
            assert!(s.put(b"big", &big).is_err(), "oversized put deveria falhar");
            let long_key = vec![b'k'; MAX_KLEN + 1];
            assert!(s.put(&long_key, b"v").is_err(), "oversized key deveria falhar");
            s.put(b"b", b"2").unwrap(); // log intacto após a rejeição
        }
        {
            let mut s = FileStorage::open(&p).unwrap();
            assert_eq!(s.get(b"a").unwrap(), Some(b"1".to_vec()));
            assert_eq!(s.get(b"b").unwrap(), Some(b"2".to_vec()));
            assert!(s.get(b"big").unwrap().is_none());
        }
        let _ = std::fs::remove_file(&p);
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn put_empty_value_is_consistent_delete() {
        // bughunt #11: put(k, &[]) grava tombstone (vlen = u32::MAX) no log,
        // mas antes mantinha `k -> []` no mapa em memória → get() devolvia
        // Some([]) em sessão e None após reopen (last-wins inconsistente).
        // put com valor vazio == delete, nos DOIS pontos de leitura.
        let p = tmp_path("fz_emptyval.db");
        {
            let mut s = FileStorage::open(&p).unwrap();
            s.put(b"k", b"v").unwrap();
            s.put(b"k", b"").unwrap();
            assert!(s.get(b"k").unwrap().is_none(), "em sessão deveria sumir");
            s.put(b"k2", b"").unwrap(); // chave nunca existente também some
            assert!(s.get(b"k2").unwrap().is_none());
        }
        {
            let mut s = FileStorage::open(&p).unwrap();
            assert!(s.get(b"k").unwrap().is_none(), "após reopen deveria sumir");
            assert!(s.get(b"k2").unwrap().is_none());
        }
        let _ = std::fs::remove_file(&p);
    }

    // ── Fault-injection: recovery determinístico (maturation P2) ─────────────
    // Helper: escreve bytes crus no arquivo (simula crash/corrupção)
    #[cfg(feature = "file-storage")]
    fn write_raw(path: &std::path::Path, bytes: &[u8]) {
        std::fs::write(path, bytes).unwrap();
    }

    #[cfg(feature = "file-storage")]
    fn tmp_path(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join("neural_sgdb_test");
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join(name);
        let _ = std::fs::remove_file(&p);
        p
    }

    #[cfg(feature = "file-storage")]
    fn rec(key: &[u8], val: &[u8]) -> Vec<u8> {
        // réplica do formato append do FileStorage (header + key‖val + CRC)
        let mut kv = Vec::new();
        kv.extend_from_slice(key);
        kv.extend_from_slice(val);
        let mut buf = Vec::with_capacity(12 + key.len() + val.len());
        buf.extend_from_slice(&(key.len() as u32).to_le_bytes());
        buf.extend_from_slice(&(val.len() as u32).to_le_bytes());
        buf.extend_from_slice(&crc32(&kv).to_le_bytes());
        buf.extend_from_slice(key);
        buf.extend_from_slice(val);
        buf
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn recovery_empty_file() {
        let p = tmp_path("fz_empty.db");
        write_raw(&p, b"");
        let s = FileStorage::open(&p).unwrap();
        assert!(s.map.is_empty());
        let _ = std::fs::remove_file(&p);
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn open_creates_missing_parent_dir() {
        // HOT TEST v1.1: append lazy falhava (`storage: open append`) quando o
        // diretório pai não existia (ex: `.nsgdb/` no MCP server). `open` deve
        // criar o pai — write/append precisam funcionar em subdir novo.
        let dir = std::env::temp_dir().join("neural_sgdb_test").join("nested_hot");
        let p = dir.join("sub").join("mem.db");
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = FileStorage::open(&p).unwrap();
        s.put(b"k", b"v").unwrap();
        assert_eq!(s.get(b"k").unwrap(), Some(b"v".to_vec()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn recovery_truncated_tail() {
        let p = tmp_path("fz_trunc.db");
        let mut data = rec(b"a", b"1");
        data.extend_from_slice(&rec(b"b", b"2"));
        data.truncate(data.len() - 5); // cauda cortada no meio do 2º record
        write_raw(&p, &data);
        let mut s = FileStorage::open(&p).unwrap();
        // 1º record íntegro sobrevive; cauda truncada descartada (e truncada no open)
        assert_eq!(s.get(b"a").unwrap(), Some(b"1".to_vec()));
        assert!(s.get(b"b").unwrap().is_none());
        // open truncou o arquivo (cauda removida)
        let raw = std::fs::read(&p).unwrap();
        assert_eq!(raw.len(), rec(b"a", b"1").len());
        let _ = std::fs::remove_file(&p);
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn recovery_truncation_sweeps_all_offsets_deterministically() {
        // P0-7: a truncação por-offset é determinística para TODO ponto de
        // corte. Para cada offset c, o open recupera exatamente os records
        // íntegros cujo fim <= c, trunca o arquivo fisicamente em valid_end
        // (última fronteira completa) e nunca panics.
        let recs = [
            (b"a".to_vec(), b"1".to_vec()),
            (b"be".to_vec(), b"2222".to_vec()),
            (b"c".to_vec(), b"333333".to_vec()),
            (b"d".to_vec(), b"4".to_vec()),
        ];
        let mut data = Vec::new();
        let mut boundaries = Vec::new();
        for (k, v) in &recs {
            data.extend_from_slice(&rec(k, v));
            boundaries.push(data.len());
        }
        for cut in 1..data.len() {
            let p = tmp_path("fz_sweep.db");
            write_raw(&p, &data[..cut]);
            let s = FileStorage::open(&p).unwrap(); // nunca panics
            let last_boundary = boundaries
                .iter()
                .copied()
                .filter(|&b| b <= cut)
                .max()
                .unwrap_or(0);
            let n_complete = boundaries.iter().filter(|&&b| b <= cut).count();
            // mapa = exatamente os records completos
            assert_eq!(s.map.len(), n_complete, "cut={cut}");
            for (k, _) in recs.iter().take(n_complete) {
                assert!(s.map.contains_key(k), "cut={cut} key={k:?}");
            }
            // arquivo truncado fisicamente em valid_end
            let raw_len = std::fs::metadata(&p).unwrap().len() as usize;
            assert_eq!(raw_len, last_boundary, "cut={cut}");
            // determinismo: reopen reproduz o mesmo mapa
            let s2 = FileStorage::open(&p).unwrap();
            assert_eq!(s2.map, s.map, "cut={cut}");
            let _ = std::fs::remove_file(&p);
        }
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn recovery_corrupt_mid_stream() {
        let p = tmp_path("fz_corrupt.db");
        let mut data = rec(b"a", b"1");
        data.extend_from_slice(&rec(b"b", b"2")); // corrompe o CRC do 2º
        let blen = data.len();
        data[rec(b"a", b"1").len() + 8] ^= 0xFF; // vira CRC do record b
        write_raw(&p, &data);
        let mut s = FileStorage::open(&p).unwrap();
        assert_eq!(s.get(b"a").unwrap(), Some(b"1".to_vec()));
        assert!(s.get(b"b").unwrap().is_none()); // CRC falho → para aí
        assert!(std::fs::metadata(&p).unwrap().len() < blen as u64); // truncado
        let _ = std::fs::remove_file(&p);
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn recovery_truncated_tombstone_never_panics() {
        // HIGH #1 (review P6): tombstone com klen prometido mas key cortada no
        // crash — o open NUNCA deve panicar (slice fora de bounds); encerra a
        // leitura como cauda corrompida e preserva os records anteriores.
        let p = tmp_path("fz_tomb_trunc.db");
        let mut data = rec(b"a", b"1");
        // header de tombstone (klen=100, vlen=u32::MAX) mas SEM os 100 bytes
        // de key — cauda cortada exatamente no header
        data.extend_from_slice(&100u32.to_le_bytes()); // klen
        data.extend_from_slice(&TOMBSTONE.to_le_bytes()); // vlen
        data.extend_from_slice(&0u32.to_le_bytes()); // crc (irrelevante)
        write_raw(&p, &data);
        let mut s = FileStorage::open(&p).unwrap(); // não panics
        assert_eq!(s.get(b"a").unwrap(), Some(b"1".to_vec()));
        assert!(s.map.len() == 1);
        let _ = std::fs::remove_file(&p);
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn recovery_invalid_lengths() {
        let p = tmp_path("fz_badlen.db");
        // klen absurdo (0xFFFFFFFF) → fora dos limites → para/trunca
        let mut data = rec(b"a", b"1");
        data.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0, 0, 0, 0, 0, 0]);
        write_raw(&p, &data);
        let mut s = FileStorage::open(&p).unwrap();
        assert_eq!(s.get(b"a").unwrap(), Some(b"1".to_vec()));
        assert!(s.map.len() == 1);
        let _ = std::fs::remove_file(&p);
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn recovery_malformed_header() {
        let p = tmp_path("fz_malformed.db");
        let mut data = rec(b"a", b"1");
        data.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF, 0xDE, 0xAD, 0xBE, 0xEF]);
        write_raw(&p, &data);
        let mut s = FileStorage::open(&p).unwrap();
        assert_eq!(s.get(b"a").unwrap(), Some(b"1".to_vec()));
        assert!(s.map.len() == 1);
        let _ = std::fs::remove_file(&p);
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn recovery_duplicate_keys_last_wins() {
        let p = tmp_path("fz_dup.db");
        let mut data = rec(b"k", b"v1");
        data.extend_from_slice(&rec(b"k", b"v2")); // overwrite → last-wins
        write_raw(&p, &data);
        let mut s = FileStorage::open(&p).unwrap();
        assert_eq!(s.get(b"k").unwrap(), Some(b"v2".to_vec()));
        let _ = std::fs::remove_file(&p);
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn recovery_tombstone_removes() {
        let p = tmp_path("fz_tomb.db");
        let mut data = rec(b"x", b"1");
        // tombstone: vlen = u32::MAX, val vazio
        let mut kv = Vec::new();
        kv.extend_from_slice(b"x");
        let mut t = Vec::new();
        t.extend_from_slice(&1u32.to_le_bytes()); // klen
        t.extend_from_slice(&TOMBSTONE.to_le_bytes()); // vlen = tombstone
        t.extend_from_slice(&crc32(&kv).to_le_bytes());
        t.extend_from_slice(b"x");
        data.extend_from_slice(&t);
        write_raw(&p, &data);
        let mut s = FileStorage::open(&p).unwrap();
        assert!(s.get(b"x").unwrap().is_none()); // removido pelo tombstone
        let _ = std::fs::remove_file(&p);
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn recovery_partial_final_record() {
        let p = tmp_path("fz_partial.db");
        let mut data = rec(b"a", b"1");
        // header diz vlen=100 mas só há 3 bytes → cauda parcial
        let mut kv = Vec::new();
        kv.extend_from_slice(b"p");
        let mut part = Vec::new();
        part.extend_from_slice(&1u32.to_le_bytes());
        part.extend_from_slice(&100u32.to_le_bytes());
        part.extend_from_slice(&crc32(&kv).to_le_bytes());
        part.extend_from_slice(b"p");
        part.extend_from_slice(b"xy"); // menos que os 100 prometidos
        data.extend_from_slice(&part);
        write_raw(&p, &data);
        let mut s = FileStorage::open(&p).unwrap();
        assert_eq!(s.get(b"a").unwrap(), Some(b"1".to_vec()));
        assert!(s.get(b"p").unwrap().is_none()); // record parcial descartado
        let _ = std::fs::remove_file(&p);
    }

    // ── Compaction: pre/post state, tombstones, atomicidade (maturation P4) ─

    #[cfg(feature = "file-storage")]
    #[test]
    fn compact_preserves_live_removes_dead() {
        let p = tmp_path("fz_compact.db");
        {
            let mut s = FileStorage::open(&p).unwrap();
            s.put(b"a", b"1").unwrap();
            s.put(b"b", b"2").unwrap();
            s.put(b"a", b"1v2").unwrap(); // overwrite → versão obsoleta no log
            s.put(b"c", b"3").unwrap();
            s.delete(b"c").unwrap(); // tombstone
            // pré-compactação: log contém a, b, a(v2), c, tombstone(c)
            assert_eq!(s.get(b"a").unwrap(), Some(b"1v2".to_vec()));
            assert_eq!(s.get(b"b").unwrap(), Some(b"2".to_vec()));
            assert!(s.get(b"c").unwrap().is_none());
            s.compact().unwrap();
            // pós: mapa in-memory intacto
            assert_eq!(s.get(b"a").unwrap(), Some(b"1v2".to_vec()));
            assert_eq!(s.get(b"b").unwrap(), Some(b"2".to_vec()));
        }
        // reopen do arquivo compactado: só o live set sobreviveu
        let mut s = FileStorage::open(&p).unwrap();
        assert_eq!(s.get(b"a").unwrap(), Some(b"1v2".to_vec()));
        assert_eq!(s.get(b"b").unwrap(), Some(b"2".to_vec()));
        assert!(s.get(b"c").unwrap().is_none()); // tombstone não ressuscitou
        // atomicidade: sem arquivo temp órfão
        assert!(!p.with_extension("compact.tmp").exists());
        let _ = std::fs::remove_file(&p);
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn compact_shrinks_file() {
        let p = tmp_path("fz_shrink.db");
        let before_len;
        let after_len;
        {
            let mut s = FileStorage::open(&p).unwrap();
            for i in 0..100 {
                s.put(format!("k{i:03}").as_bytes(), b"value").unwrap();
            }
            for i in (0..100).step_by(2) {
                s.delete(format!("k{i:03}").as_bytes()).unwrap(); // 50 tombstones
            }
            before_len = std::fs::metadata(&p).unwrap().len();
            s.compact().unwrap();
            after_len = std::fs::metadata(&p).unwrap().len();
        }
        // 50 keys vivas, 50 tombstoned — compactação remove os tombstones
        assert!(after_len < before_len, "compact não encolheu: {before_len}→{after_len}");
        let s = FileStorage::open(&p).unwrap();
        assert_eq!(s.map.len(), 50);
        let _ = std::fs::remove_file(&p);
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn compact_then_append_persists() {
        // Invariante de durabilidade do handle persistente (perf): após o
        // rename do compact, o put deve escrever no NOVO arquivo — nunca no
        // inode/objeto antigo (Unix: inode órfão; Windows: objeto trocado),
        // senão o registro pós-compactação se perde silenciosamente.
        let p = tmp_path("fz_compact_append.db");
        {
            let mut s = FileStorage::open(&p).unwrap();
            s.put(b"a", b"1").unwrap();
            s.put(b"b", b"2").unwrap();
            s.compact().unwrap();
            s.put(b"c", b"3").unwrap(); // escrita crítica pós-rename
            assert_eq!(s.get(b"c").unwrap(), Some(b"3".to_vec()));
        }
        {
            let mut s = FileStorage::open(&p).unwrap();
            assert_eq!(s.get(b"a").unwrap(), Some(b"1".to_vec()));
            assert_eq!(s.get(b"b").unwrap(), Some(b"2".to_vec()));
            assert_eq!(s.get(b"c").unwrap(), Some(b"3".to_vec()));
        }
        // arquivo == exatamente 3 records (sem cauda duplicada/stale)
        let raw = std::fs::read(&p).unwrap();
        assert_eq!(raw.len(), rec(b"a", b"1").len() * 3, "append pós-compact deve estar no novo arquivo");
        assert!(!p.with_extension("compact.tmp").exists());
        let _ = std::fs::remove_file(&p);
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn lazy_handle_opens_on_first_put() {
        // Handle de append é LAZY: open() sem criar/abrir o arquivo (sem
        // syscall extra no open/close stress); o primeiro put materializa e
        // escreve. Durability "Flushed" preservada (write_all + flush por put).
        let p = tmp_path("fz_lazy.db");
        {
            // open sem usar o handle: só verifica que o arquivo NÃO é criado
            let _s = FileStorage::open(&p).unwrap();
            assert!(!p.exists(), "open lazy não deve criar o arquivo");
        }
        {
            let mut s = FileStorage::open(&p).unwrap();
            s.put(b"k", b"v").unwrap();
            assert!(p.exists(), "primeiro put deve criar o arquivo");
            assert_eq!(s.get(b"k").unwrap(), Some(b"v".to_vec()));
        }
        {
            let mut s = FileStorage::open(&p).unwrap();
            assert_eq!(s.get(b"k").unwrap(), Some(b"v".to_vec()));
        }
        let _ = std::fs::remove_file(&p);
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn compact_recovery_after_crash_temp() {
        // Temp órfão (crash antes do rename) é sobrescrito na próxima compact
        let p = tmp_path("fz_crashcompact.db");
        let tmp = p.with_extension("compact.tmp");
        std::fs::write(&tmp, b"orphan-garbage").unwrap(); // crash simulado
        {
            let mut s = FileStorage::open(&p).unwrap();
            s.put(b"a", b"1").unwrap();
            s.compact().unwrap(); // sobrescreve o órfão
        }
        let mut s = FileStorage::open(&p).unwrap();
        assert_eq!(s.get(b"a").unwrap(), Some(b"1".to_vec()));
        assert!(!tmp.exists()); // órfão substituído
        let _ = std::fs::remove_file(&p);
    }

    /// AUD-W1-10 — mutação que deve falhar: remover o `sync_all` do tmp
    /// (o contador não chega a 2 no Unix).
    #[cfg(feature = "file-storage")]
    #[test]
    fn compact_syncs_tmp_and_directory() {
        use core::sync::atomic::Ordering;
        SYNC_CALLS.store(0, Ordering::Relaxed);
        let p = tmp_path("fz_compact_sync.db");
        {
            let mut s = FileStorage::open(&p).unwrap();
            s.put(b"a", b"1").unwrap();
            s.compact().unwrap();
        }
        let calls = SYNC_CALLS.load(Ordering::Relaxed);
        // Unix: sync_all(tmp) + fsync(dir). Windows não expõe fsync de
        // diretório via std — o limite honesto é o sync_all do tmp.
        let min = if cfg!(unix) { 2 } else { 1 };
        assert!(calls >= min, "syncs no compact: {calls} < {min}");
        let mut s = FileStorage::open(&p).unwrap();
        assert_eq!(s.get(b"a").unwrap(), Some(b"1".to_vec()));
        let _ = std::fs::remove_file(&p);
    }

    /// AUD-W1-11 — mutação que deve falhar: remover o `set_len(start)` do
    /// rollback (o record parcial fica no arquivo e o reopen perde v1).
    #[cfg(feature = "file-storage")]
    #[test]
    fn append_error_leaves_file_len_unchanged() {
        let p = tmp_path("fz_append_rollback.db");
        let mut s = FileStorage::open(&p).unwrap();
        s.put(b"k", b"v1").unwrap();
        let len_before = std::fs::metadata(&p).unwrap().len();
        s.fail_next_flush = true;
        assert!(s.put(b"k", b"v2").is_err());
        assert_eq!(
            std::fs::metadata(&p).unwrap().len(),
            len_before,
            "write que falhou não pode deixar lixo no append-log"
        );
        assert_eq!(s.get(b"k").unwrap(), Some(b"v1".to_vec()));
        drop(s);
        let mut s = FileStorage::open(&p).unwrap();
        assert_eq!(s.get(b"k").unwrap(), Some(b"v1".to_vec()));
        let _ = std::fs::remove_file(&p);
    }

    /// AUD-W1-11 — mutação que deve falhar: voltar a truncar no primeiro
    /// record inválido (a key posterior some).
    #[cfg(feature = "file-storage")]
    #[test]
    fn recovery_skips_corrupt_record_and_keeps_later_writes() {
        let p = tmp_path("fz_gap_recovery.db");
        let mut data = rec(b"a", b"1");
        let mut bad = rec(b"b", b"2");
        bad[8] ^= 0xFF; // CRC do record b corrompido
        data.extend_from_slice(&bad);
        data.extend_from_slice(&rec(b"c", b"3"));
        write_raw(&p, &data);
        let mut s = FileStorage::open(&p).unwrap();
        assert_eq!(s.get(b"a").unwrap(), Some(b"1".to_vec()));
        assert!(s.get(b"b").unwrap().is_none(), "record com CRC falho não entra");
        assert_eq!(
            s.get(b"c").unwrap(),
            Some(b"3".to_vec()),
            "write posterior ao lixo foi descartado"
        );
        assert!(s.recovery_skipped_bytes() > 0);
        assert!(s.recovery_after_gap());
        let _ = std::fs::remove_file(&p);
    }
}
