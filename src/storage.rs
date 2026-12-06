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
    /// Entrada fora de contrato (ex: importância não-finita; key com `..`).
    Invalid(&'static str),
    /// Recurso ausente (memória/key/conflito) — AUDIT-1.8.3 A-14: o código
    /// estável vem da VARIANTE, não de `contains` na mensagem.
    NotFound(&'static str),
    /// AUD-W2-04: outro processo (ou handle) já tem o lock exclusivo do DB.
    /// Acionável: o caller fecha o writer existente ou usa outro path — nunca
    /// espera. O lock é liberado no `Drop` do storage dono.
    AlreadyLocked,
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
    /// Código estável do erro (ISSUE 8), derivado da **variante**.
    ///
    /// AUDIT-1.8.3 A-14: antes o `NotFound` era inferido por `contains` na
    /// mensagem livre — renomear uma mensagem mudava o código do consumidor
    /// **sem erro de compilação** (e um `NotFound` virava `KeyRejected`, com
    /// a decisão de retry/fail-closed errada). Agora só a variante decide.
    pub fn code(&self) -> ErrorCode {
        match self {
            SgdbError::Storage(_) => ErrorCode::Storage,
            // O lock é do DB, não do registro: sem retry no storage, o caller
            // decide se espera o outro writer (triage de host).
            SgdbError::AlreadyLocked => ErrorCode::Storage,
            SgdbError::Corrupt => ErrorCode::Corrupt,
            SgdbError::Invalid(_) => ErrorCode::KeyRejected,
            SgdbError::NotFound(_) => ErrorCode::NotFound,
        }
    }
}

impl core::fmt::Display for SgdbError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            SgdbError::Storage(m) => write!(f, "storage: {m}"),
            SgdbError::Corrupt => write!(f, "corrupt record"),
            SgdbError::Invalid(m) => write!(f, "invalid: {m}"),
            SgdbError::NotFound(m) => write!(f, "not found: {m}"),
            SgdbError::AlreadyLocked => {
                f.write_str("already locked: another process holds this database")
            }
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
/// qualquer impl que siga essa semântica. **Valor vazio == tombstone**
/// (`put(k, b"")` apaga) — o MESMO contrato nos três backends entregues
/// (`FileStorage`/`TickvFile`/`InMemory`/`SnapshotStorage`, bughunt #11).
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
    fn recovery_recovered_records(&self) -> u64 {
        (**self).recovery_recovered_records()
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

    /// AUD-W2-08: records válidos aceitos DEPOIS da lacuna de recovery.
    fn recovery_recovered_records(&self) -> u64 {
        0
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

    /// AUDIT-1.8.3 D-1: serializa o mapa (`u32le N + (klen u32le + key + vlen
    /// u32le + val)*`) para o host persistir onde quiser (OPFS/IndexedDB/
    /// localStorage). Antes vivia só no `SnapshotStorage` — a segunda cópia
    /// da semântica do mapa.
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

    /// AUDIT-1.8.3 D-1: importa o formato de `to_bytes`; truncamento/limites
    /// inválidos ⇒ `Corrupt` (nunca panic).
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, SgdbError> {
        let rd = |off: usize| -> Option<u32> {
            if off + 4 > bytes.len() {
                return None;
            }
            Some(u32::from_le_bytes([
                bytes[off],
                bytes[off + 1],
                bytes[off + 2],
                bytes[off + 3],
            ]))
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

/// Snapshot RAM com export/import determinístico (v1.1.15 §4 P1, WASM/OPFS).
///
/// AUDIT-1.8.3 D-1: é um `InMemory` com outro nome de backend. A semântica
/// "vazio == tombstone" morava em DOIS mapas e já divergiu uma vez
/// (audit-triade A-11); agora existe uma cópia só, e `to_bytes`/`from_bytes`
/// vivem no `InMemory`.
///
/// Formato do snapshot: `u32le N + (klen u32le + key + vlen u32le + val)*`.
/// `from_bytes` rejeita truncamento (nunca panic).
#[derive(Default)]
pub struct SnapshotStorage {
    inner: InMemory,
}

impl SnapshotStorage {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        self.inner.to_bytes()
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, SgdbError> {
        Ok(Self {
            inner: InMemory::from_bytes(bytes)?,
        })
    }
}

impl Storage for SnapshotStorage {
    fn name(&self) -> &'static str {
        "snapshot"
    }
    fn put(&mut self, key: &[u8], val: &[u8]) -> Result<(), SgdbError> {
        self.inner.put(key, val)
    }
    fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>, SgdbError> {
        self.inner.get(key)
    }
    fn scan_prefix(&mut self, prefix: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>, SgdbError> {
        self.inner.scan_prefix(prefix)
    }
    fn scan_prefix_visit(
        &mut self,
        prefix: &[u8],
        visit: &mut VisitFn<'_>,
    ) -> Result<(), SgdbError> {
        self.inner.scan_prefix_visit(prefix, visit)
    }
    fn delete(&mut self, key: &[u8]) -> Result<(), SgdbError> {
        self.inner.delete(key)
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
        Some(self.map.values().map(|v| v.len() as u64).sum::<u64>())
    }
    fn put(&mut self, key: &[u8], val: &[u8]) -> Result<(), SgdbError> {
        // Audit-triade A-11: valor vazio == tombstone (bughunt #11, mesmo
        // contrato de FileStorage/TickvFile) — antes `Some(b"")` em RAM vs
        // `None` em disco para o MESMO DB.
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

/// AUD-W2-04: lock exclusivo por DB, materializado num side-file
/// `<path>.lock` criado com `create_new` (atômico no mesmo FS, sem dep).
///
/// O conteúdo é o PID do dono. Se o lock existe mas o PID não está vivo
/// (crash sem `Drop`), ele é considerado obsoleto e reclamado UMA vez:
/// - Linux: `/proc/<pid>` ausente ⇒ morto;
/// - Windows: `OpenProcess(SYNCHRONIZE)` falha ⇒ morto;
/// - outros alvos: sem reclaim (conservador: nunca remove um lock vivo).
///
/// O lock pertence ao DB, não ao arquivo do log: `compact` troca o log por
/// rename e o `.lock` continua o mesmo; `Drop` do storage dono libera.
#[cfg(feature = "file-storage")]
#[derive(Debug)]
pub(crate) struct DbLock {
    path: std::path::PathBuf,
    /// Handle do `.lock` — e o lock de arquivo vivo (o SO o solta quando o
    /// processo morre). `None` so depois do `Drop` comecar.
    file: Option<std::fs::File>,
}

#[cfg(all(feature = "file-storage", target_os = "linux"))]
fn pid_alive(pid: u32) -> bool {
    std::path::Path::new("/proc").join(pid.to_string()).exists()
}

#[cfg(all(feature = "file-storage", windows))]
fn pid_alive(pid: u32) -> bool {
    // FFI mínima (sem dep): OpenProcess(SYNCHRONIZE) + WaitForSingleObject(0).
    //
    // Abrir o handle NAO prova vida: o objeto de processo de um servidor morto
    // (`kill` sem `wait` do outro lado) continua enderecavel pelo PID ate o
    // kernel reciclar o slot — o hot test via "already locked" para um dono
    // morto. A espera com timeout 0 responde a pergunta certa: o objeto
    // sinalizou (processo terminou)?
    extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut core::ffi::c_void;
        fn CloseHandle(handle: *mut core::ffi::c_void) -> i32;
        fn WaitForSingleObject(handle: *mut core::ffi::c_void, ms: u32) -> u32;
    }
    const SYNCHRONIZE: u32 = 0x0010_0000;
    const WAIT_TIMEOUT: u32 = 258;
    unsafe {
        let h = OpenProcess(SYNCHRONIZE, 0, pid);
        if h.is_null() {
            false
        } else {
            let alive = WaitForSingleObject(h, 0) == WAIT_TIMEOUT;
            let _ = CloseHandle(h);
            alive
        }
    }
}

#[cfg(all(feature = "file-storage", not(any(windows, target_os = "linux"))))]
fn pid_alive(_pid: u32) -> bool {
    true
}

/// AUD-W2-04: locks que ESTE processo mantem agora. So a heuristica de PID
/// (fallback) precisa disso: ela nao distingue "o dono e outro processo" de
/// "o dono sou eu, num `open` anterior" — dois `open` no mesmo processo tem de
/// RECUSAR. O caminho normal (`File::try_lock`) dispensa o registro, mas
/// mante-lo custa nada e o fallback depende dele.
#[cfg(feature = "file-storage")]
fn held_lock_paths() -> &'static std::sync::Mutex<alloc::vec::Vec<std::path::PathBuf>> {
    static HELD: std::sync::Mutex<alloc::vec::Vec<std::path::PathBuf>> =
        std::sync::Mutex::new(alloc::vec::Vec::new());
    &HELD
}

/// AUDIT-A10: regra única do fallback quando o FS não suporta
/// `File::try_lock` (ou o `.lock` está ilegível). `created` diz se o arquivo
/// acabou de ser criado por nós: só nesse caso a ausência de PID prova que
/// ninguém segura o lock. Em qualquer outro, recusa (fail-closed).
#[cfg_attr(not(feature = "file-storage"), allow(dead_code))]
fn lock_unknown_holder(created: bool) -> bool {
    !created
}

#[cfg(feature = "file-storage")]
fn lock_is_held_by_this_process(path: &std::path::Path) -> bool {
    match held_lock_paths().lock() {
        Ok(v) => v.iter().any(|p| p == path),
        // Lock envenenado nao pode virar permissao: trata como meu.
        Err(_) => true,
    }
}

#[cfg(feature = "file-storage")]
impl DbLock {
    fn path_for(db: &std::path::Path) -> std::path::PathBuf {
        let name = db
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        db.with_file_name(format!("{name}.lock"))
    }

    /// Lock exclusivo do DB. O primitivo e o lock de ARQUIVO do SO
    /// (`File::try_lock`, `LockFileEx`/`flock`), nao o PID: o SO libera o lock
    /// quando o dono morre, entao nao existe "lock orfao" nem o falso positivo
    /// de PID reciclado (o PID do servidor morto reaparece num processo vivo e
    /// o `.lock` parecia legitimo — achado do gate de release). O PID continua
    /// sendo escrito, mas apenas como diagnostico.
    ///
    /// Fallback (FS sem lock de arquivo, ex. alguns mounts de rede): heuristica
    /// de PID conservadora — na duvida, RECUSA.
    pub(crate) fn acquire(db: &std::path::Path) -> Result<Self, SgdbError> {
        let path = Self::path_for(db);
        let mut created = false;
        let mut f = match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
        {
            // Acabei de criar o arquivo: ninguem podia estar segurando.
            Ok(f) => {
                created = true;
                f
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
                .map_err(|_| SgdbError::Storage("lock open"))?,
            Err(_) => return Err(SgdbError::Storage("lock create")),
        };
        match f.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => return Err(SgdbError::AlreadyLocked),
            Err(std::fs::TryLockError::Error(_)) => {
                let holder = std::fs::read_to_string(&path)
                    .ok()
                    .and_then(|s| s.trim().parse::<u32>().ok());
                let refuse = match holder {
                    // Dono vivo e que NAO e este processo.
                    Some(pid) => {
                        (pid != std::process::id() && pid_alive(pid))
                            // Dono sou eu E o path esta no meu registro: e um
                            // segundo `open` legitimo no mesmo processo.
                            || (pid == std::process::id()
                                && lock_is_held_by_this_process(&path))
                    }
                    // AUDIT-A10: sem PID legível não há prova de que o lock
                    // está livre; o fallback RECUSA (fail-closed). Só abrimos
                    // exceção quando fomos NÓS que criamos o arquivo agora —
                    // nesse instante nenhum outro dono podia existir.
                    None => lock_unknown_holder(created),
                };
                if refuse {
                    return Err(SgdbError::AlreadyLocked);
                }
            }
        }
        if let Ok(mut held) = held_lock_paths().lock() {
            held.push(path.clone());
        }
        use std::io::Write as _;
        // O PID e' diagnostico, nao o primitivo do lock (o lock e' do SO). Mas o
        // fallback de FS sem lock LE o PID: se a escrita falhar em silencio, o
        // fallback perde o unico sinal e libera um segundo open. Logar com
        // contexto e' o minimo honesto (propagar aqui derrubaria o open por um
        // arquivo de diagnostico).
        if let Err(e) = writeln!(f, "{}", std::process::id()) {
            crate::sgdb_log!("db-lock: nao escrevi o PID em {} ({e})", path.display());
        }
        if let Err(e) = f.sync_all() {
            crate::sgdb_log!("db-lock: sync do PID falhou em {} ({e})", path.display());
        }
        Ok(Self {
            path,
            file: Some(f),
        })
    }
}

#[cfg(feature = "file-storage")]
impl Drop for DbLock {
    fn drop(&mut self) {
        // Audit-triade V-6: remove o lock file ENQUANTO o lock ainda está
        // vivo. A ordem antiga (soltar o flock e SÓ DEPOIS remover) tinha uma
        // janela TOCTOU: B faz `open`+`try_lock` no path entre o `take()` e o
        // `remove_file`; o `remove_file` deslinkava o inode de B, e um
        // terceiro processo fazia `create_new` (path livre) e lockava um
        // inode NOVO — dois donos do "lock exclusivo". Unlink com o lock
        // vivo: quem abriu antes continua no MESMO inode (e o lock dele é o
        // que ele mesmo criou); quem abrir depois cria um novo e entra na
        // fila normal. Funciona no Windows: o default de `share_mode` do std
        // inclui FILE_SHARE_DELETE (doc de `OpenOptionsExt`).
        let _ = std::fs::remove_file(&self.path);
        self.file.take();
        if let Ok(mut held) = held_lock_paths().lock() {
            held.retain(|p| p != &self.path);
        }
    }
}

/// Append-log em arquivo (feature `file-storage`): registros
/// `[klen u32][vlen u32][crc u32][key][val]`, tombstone = vlen `u32::MAX`.
/// AUD-W2-03: o valor NAO fica residente — `index: key -> offset` vem do
/// side-file `<path>.idx` (footer com tail_len + entradas + CRC) e `get` le o
/// record no offset. `open` de um DB de 10 MB le o indice (dezenas de bytes
/// por doc) + o tail escrito depois dele, nunca os payloads.
/// Recovery deterministico: records validos sao aplicados em ordem (last-wins
/// por key). Um record invalido NAO encerra a leitura (AUD-W1-11): o parser
/// procura o proximo record valido byte a byte e continua. So a cauda sem
/// nenhum record valido depois e truncada no open.
#[cfg(feature = "file-storage")]
pub struct FileStorage {
    path: std::path::PathBuf,
    /// AUD-W2-03: key → (offset do record no log, vlen). É o que substitui o
    /// `BTreeMap` de VALORES: `open` carrega só o side-file `.idx` (dezenas de
    /// bytes por doc), nunca os payloads — o RSS deixa de ≈ tamanho do DB.
    index: BTreeMap<Vec<u8>, IndexEntry>,
    /// AUD-W2-04: lock do DB (side-file `.lock`); liberado no `Drop`.
    /// Só existe pelo efeito do `Drop` (RAII): nenhum método o lê.
    #[allow(dead_code)]
    lock: DbLock,
    /// Handle de append persistente e LAZY (perf): evita abrir+fechar o
    /// arquivo em CADA put — medido ~422µs/op vs ~8µs InMemory antes. Abre no
    /// primeiro `append`; `None` antes do primeiro put e durante `compact()`
    /// (fechado antes do rename — não apontar para inode/objeto antigo).
    file: Option<std::fs::File>,
    /// Handle de LEITURA lazy, usado por `get`/`scan_prefix` (seek no offset).
    read: Option<std::fs::File>,
    /// O `.idx` está atrás do log (append novo / migração) — `Drop` e
    /// `compact` gravam.
    index_dirty: bool,
    /// AUD-W1-11: bytes de lixo pulados no recovery + se houve retomada.
    skipped_bytes: u64,
    recovered_after_gap: bool,
    /// AUD-W2-08: records válidos lidos depois da lacuna.
    recovered_records: u64,
    /// AUDIT-A11: offsets TENTADOS no último `recover_full` (teto de trabalho
    /// contra arquivo forjado com headers plausíveis em todo byte).
    #[cfg(test)]
    recover_candidate_attempts: u64,
    /// Seam de teste: força erro de flush DEPOIS do write, exercitando o
    /// rollback do `append` com bytes realmente gravados.
    #[cfg(test)]
    fail_next_flush: bool,
    /// AUDIT-A01: seam de teste para provar que erro de I/O não vira `None`.
    #[cfg(test)]
    fail_next_read: bool,
    /// AUD-W2-03: bytes lidos do log desde o último reset (teste de `open`:
    /// abrir um DB de 10 MB não pode ler 10 MB).
    #[cfg(test)]
    read_bytes: u64,
}

/// Entrada do índice de offsets: onde o record começa e o tamanho do valor.
#[cfg(feature = "file-storage")]
#[derive(Clone, Copy, Debug)]
struct IndexEntry {
    off: u64,
    vlen: u32,
}

/// Side-file de índice: `[MAGIC8][tail_len u64][count u64]` + `count ×
/// [klen u32][off u64][vlen u32][key]` + `[crc32 u32]`.
#[cfg(feature = "file-storage")]
const IDX_MAGIC: &[u8; 8] = b"NSGIDX01";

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
#[cfg(feature = "file-storage")]
use std::io::{Read as _, Seek as _, SeekFrom};

pub(crate) fn le32(b: &[u8]) -> Option<u32> {
    if b.len() < 4 {
        return None;
    }
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// AUDIT-A08: o tmp de compactação deriva do **filename completo**, não da
/// troca de extensão. `with_extension("compact.tmp")` fazia `a.db` e `a.tickv`
/// apontarem para o MESMO `a.compact.tmp`: o `open` de um apagava o órfão do
/// outro (no pior caso, durante o rename da compactação alheia).
#[cfg(feature = "file-storage")]
pub(crate) fn compact_tmp_path(path: &std::path::Path) -> std::path::PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(".compact.tmp");
    std::path::PathBuf::from(s)
}

#[cfg(feature = "file-storage")]
impl FileStorage {
    /// Abre (ou cria) o append-log lendo SÓ o índice de offsets.
    ///
    /// Caminho normal: `.idx` válido → replay do TAIL (records escritos depois
    /// do último índice/`Drop`, só headers + CRC). `.idx` ausente/velho →
    /// varredura completa UMA vez (migração de formato antigo), que grava o
    /// `.idx`; nenhum byte de record muda.
    pub fn open(path: impl AsRef<std::path::Path>) -> Result<Self, SgdbError> {
        let path = path.as_ref().to_path_buf();
        // HOT TEST v1.1 (2026-08-13): o handle de append é LAZY e o append
        // falhava com `storage: open append` quando o diretório pai não
        // existia (`.nsgdb/` no MCP). Criar o pai aqui torna `open` o único
        // ponto de falha — paridade com TickvFile.
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() && !parent.exists() {
                std::fs::create_dir_all(parent).map_err(|_| SgdbError::Storage("open mkdir"))?;
            }
        }
        // AUD-W2-04: o lock vem ANTES de tocar no log — o recovery do segundo
        // processo truncaria a cauda que o primeiro está escrevendo.
        let lock = DbLock::acquire(&path)?;
        // AUD-W1-10: tmp órfão de uma compactação interrompida (crash entre o
        // create e o rename) não sobrevive ao open — o original é a verdade.
        let _ = std::fs::remove_file(compact_tmp_path(&path));
        let mut st = FileStorage {
            path,
            index: BTreeMap::new(),
            lock,
            file: None,
            read: None,
            index_dirty: false,
            skipped_bytes: 0,
            recovered_after_gap: false,
            recovered_records: 0,
            #[cfg(test)]
            recover_candidate_attempts: 0,
            #[cfg(test)]
            fail_next_flush: false,
            #[cfg(test)]
            fail_next_read: false,
            #[cfg(test)]
            read_bytes: 0,
        };
        if !st.path.exists() {
            return Ok(st);
        }
        let len = std::fs::metadata(&st.path)
            .map_err(|_| SgdbError::Storage("open meta"))?
            .len();
        let mut indexed = false;
        if let Some(tail) = st.load_index(len) {
            if st.replay_tail(tail).is_ok() {
                indexed = true;
            }
        }
        if !indexed {
            st.index.clear();
            st.skipped_bytes = 0;
            st.recovered_after_gap = false;
            st.recovered_records = 0;
            st.recover_full()
                .map_err(|_| SgdbError::Storage("open recover"))?;
            st.index_dirty = true;
        }
        if st.index_dirty {
            // v1.7.6-fix: `dirty` so' limpa se o write realmente foi gravado. Antes,
            // um erro (disco cheio/permissao) deixava o flag limpo e o indice
            // velho no disco — silencioso ate' o proximo open pagar replay.
            if st.write_index().is_err() {
                crate::sgdb_log!(
                    "file-storage: write_index falhou no open ({}); indice marcado dirty para retry no drop",
                    st.path.display()
                );
            } else {
                st.index_dirty = false;
            }
        }
        Ok(st)
    }

    fn idx_path(&self) -> std::path::PathBuf {
        let name = self
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.path.with_file_name(format!("{name}.idx"))
    }

    /// Carrega o índice de offsets. `None` = ausente/corrompido/velho (cai na
    /// varredura completa). `Some(tail)` = offset do log coberto pelo índice.
    fn load_index(&mut self, file_len: u64) -> Option<u64> {
        let data = std::fs::read(self.idx_path()).ok()?;
        #[cfg(test)]
        {
            self.read_bytes += data.len() as u64;
        }
        if data.len() < 24 + 4 {
            return None;
        }
        if &data[..8] != IDX_MAGIC {
            return None;
        }
        let crc_stored = le32(data.get(data.len() - 4..)?)?;
        if crc32(&data[..data.len() - 4]) != crc_stored {
            return None;
        }
        let tail = u64::from_le_bytes(data.get(8..16)?.try_into().ok()?);
        let count = u64::from_le_bytes(data.get(16..24)?.try_into().ok()?);
        if tail > file_len {
            return None;
        }
        let end = data.len() - 4;
        let mut off = 24usize;
        let mut index: BTreeMap<Vec<u8>, IndexEntry> = BTreeMap::new();
        for _ in 0..count {
            let klen = le32(data.get(off..off + 4)?)? as usize;
            let rec_off = u64::from_le_bytes(data.get(off + 4..off + 12)?.try_into().ok()?);
            let vlen = le32(data.get(off + 12..off + 16)?)?;
            off += 16;
            let key = data.get(off..off + klen)?.to_vec();
            off += klen;
            // Audit-triade V-4: o `.idx` é entrada NÃO-confiada (o CRC dele é
            // `crc32` sem chave — quem escreve no diretório forja e recalcula).
            // Um `vlen`/`rec_off` mentiroso chegava a `read_value`, que aloca
            // `12 + key.len() + vlen` ANTES de revalidar o record — até 4 GiB
            // de alocação com um `.idx` forjado (e o valor REAL virava `None`:
            // dado vivo escondido). Mesmos checks do `replay_tail` (:930-941).
            if vlen as usize > MAX_VLEN {
                return None;
            }
            let body_end = rec_off
                .saturating_add(12)
                .saturating_add(klen as u64)
                .saturating_add(vlen as u64);
            if body_end > file_len {
                return None;
            }
            index.insert(key, IndexEntry { off: rec_off, vlen });
        }
        if off != end {
            return None;
        }
        self.index = index;
        Some(tail)
    }

    /// Grava o side-file de índice (tmp + rename: nunca um `.idx` parcial).
    fn write_index(&mut self) -> Result<(), SgdbError> {
        let mut out = Vec::new();
        out.extend_from_slice(IDX_MAGIC);
        let tail = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        out.extend_from_slice(&tail.to_le_bytes());
        out.extend_from_slice(&(self.index.len() as u64).to_le_bytes());
        for (k, e) in self.index.iter() {
            out.extend_from_slice(&(k.len() as u32).to_le_bytes());
            out.extend_from_slice(&e.off.to_le_bytes());
            out.extend_from_slice(&e.vlen.to_le_bytes());
            out.extend_from_slice(k);
        }
        let crc = crc32(&out);
        out.extend_from_slice(&crc.to_le_bytes());
        let idx = self.idx_path();
        let tmp = idx.with_extension("idx.tmp");
        std::fs::write(&tmp, &out).map_err(|_| SgdbError::Storage("index write"))?;
        std::fs::rename(&tmp, &idx).map_err(|_| SgdbError::Storage("index rename"))?;
        Ok(())
    }

    /// Records escritos DEPOIS do índice: só headers + key + CRC (o payload é
    /// lido porque o CRC cobre key‖val — ainda assim o custo é o TAIL, não o
    /// arquivo). Qualquer anomalia → `Err`, e o chamador cai no recovery
    /// completo (que decide truncar ou pular).
    fn replay_tail(&mut self, from: u64) -> Result<(), SgdbError> {
        let len = std::fs::metadata(&self.path)
            .map(|m| m.len())
            .map_err(|_| SgdbError::Storage("tail meta"))?;
        if from >= len {
            return Ok(());
        }
        let mut f = std::fs::File::open(&self.path).map_err(|_| SgdbError::Storage("tail open"))?;
        let mut off = from;
        #[cfg(test)]
        let mut read = 0u64;
        while off + 12 <= len {
            let mut hdr = [0u8; 12];
            f.seek(SeekFrom::Start(off))
                .map_err(|_| SgdbError::Storage("tail seek"))?;
            f.read_exact(&mut hdr)
                .map_err(|_| SgdbError::Storage("tail read"))?;
            #[cfg(test)]
            {
                read += 12;
            }
            let klen = le32(&hdr[0..4]).ok_or(SgdbError::Storage("tail header"))? as usize;
            let vlen = le32(&hdr[4..8]).ok_or(SgdbError::Storage("tail header"))?;
            let crc = le32(&hdr[8..12]).ok_or(SgdbError::Storage("tail header"))?;
            if klen > MAX_KLEN {
                return Err(SgdbError::Storage("tail klen"));
            }
            let tomb = vlen == TOMBSTONE;
            if !tomb && vlen as usize > MAX_VLEN {
                return Err(SgdbError::Storage("tail vlen"));
            }
            let body_len = klen + if tomb { 0 } else { vlen as usize };
            let total = 12u64 + body_len as u64;
            if off.saturating_add(total) > len {
                return Err(SgdbError::Storage("tail torn"));
            }
            let mut body = vec![0u8; body_len];
            f.read_exact(&mut body)
                .map_err(|_| SgdbError::Storage("tail body"))?;
            #[cfg(test)]
            {
                read += body_len as u64;
            }
            let (key, val) = body.split_at(klen);
            let crc_ok = if tomb {
                crc32(key) == crc
            } else {
                crc32_parts(key, val) == crc
            };
            if !crc_ok {
                return Err(SgdbError::Storage("tail crc"));
            }
            if tomb {
                self.index.remove(key);
            } else {
                self.index.insert(key.to_vec(), IndexEntry { off, vlen });
            }
            off += total;
        }
        if off != len {
            return Err(SgdbError::Storage("tail partial"));
        }
        #[cfg(test)]
        {
            self.read_bytes += read;
        }
        Ok(())
    }

    /// Varredura completa (arquivo sem `.idx` válido): o caminho de migração.
    fn recover_full(&mut self) -> std::io::Result<()> {
        let data = std::fs::read(&self.path)?;
        #[cfg(test)]
        {
            self.read_bytes += data.len() as u64;
        }
        let mut off = 0usize;
        let mut valid_end = 0usize;
        // AUD-W1-11: record inválido no MEIO não trunca mais — procura o
        // próximo record válido (header + CRC) byte a byte e continua.
        let mut gap_from: Option<usize> = None;
        let mut in_gap_recovery = false;
        // AUDIT-A11: teto de TRABALHO. Cada offset sem record válido pode
        // custar o CRC de até MAX_VLEN bytes; num arquivo forjado com headers
        // plausíveis em todo byte o open virava O(n × MAX_VLEN) (DoS local no
        // boot). Orçamento: 1 tentativa por 16 bytes de arquivo + 1024 de
        // folga para lacunas legítimas curtas (o append é contíguo, então
        // buracos reais são pequenos). Esgotado o teto, o resto é lixo: o gap
        // aberto contabiliza em `skipped_bytes` e a cauda é truncada.
        let attempt_budget = (data.len() / 16).saturating_add(1024);
        let mut attempts = 0usize;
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
                        if let Some(end) = off.checked_add(12).and_then(|e| e.checked_add(klen)) {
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
                Some((end, tomb_key, _val)) => {
                    if let Some(g) = gap_from.take() {
                        self.skipped_bytes += (off - g) as u64;
                        self.recovered_after_gap = true;
                        in_gap_recovery = true;
                    }
                    if in_gap_recovery {
                        self.recovered_records += 1;
                    }
                    match tomb_key {
                        Some(k) => {
                            self.index.remove(k);
                        }
                        None => {
                            let klen = le32(&data[off..off + 4]).unwrap_or(0) as usize;
                            let vlen = le32(&data[off + 4..off + 8]).unwrap_or(0);
                            let key = &data[off + 12..off + 12 + klen];
                            self.index.insert(
                                key.to_vec(),
                                IndexEntry {
                                    off: off as u64,
                                    vlen,
                                },
                            );
                        }
                    }
                    off = end;
                    valid_end = end;
                }
                None => {
                    if attempts >= attempt_budget {
                        break; // AUDIT-A11: orçamento de recovery esgotado
                    }
                    attempts += 1;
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
            self.skipped_bytes += data.len().saturating_sub(g) as u64;
        }
        #[cfg(test)]
        {
            self.recover_candidate_attempts = attempts as u64;
        }
        // Trunca cauda inválida (crash/corrupção) — determinístico
        if valid_end < data.len() {
            use std::io::{Seek, SeekFrom};
            let mut f = std::fs::OpenOptions::new().write(true).open(&self.path)?;
            f.seek(SeekFrom::Start(valid_end as u64))?;
            f.set_len(valid_end as u64)?;
        }
        Ok(())
    }

    /// AUDIT-A11: offsets tentados no último recovery (prova do teto).
    #[cfg(test)]
    pub(crate) fn recover_candidate_attempts(&self) -> u64 {
        self.recover_candidate_attempts
    }

    fn read_handle(&mut self) -> Result<&mut std::fs::File, SgdbError> {
        if self.read.is_none() {
            self.read =
                Some(std::fs::File::open(&self.path).map_err(|_| SgdbError::Storage("open read"))?);
        }
        Ok(self.read.as_mut().expect("read handle"))
    }

    /// Lê o valor de um record pelo offset do índice. Header/key/CRC são
    /// reconferidos: um `.idx` stale devolve `None` (nunca bytes errados).
    fn read_value(&mut self, key: &[u8], e: IndexEntry) -> Result<Option<Vec<u8>>, SgdbError> {
        let vlen = e.vlen as usize;
        let mut buf = vec![0u8; 12 + key.len() + vlen];
        #[cfg(test)]
        if self.fail_next_read {
            self.fail_next_read = false;
            return Err(SgdbError::Storage("injected read failure"));
        }
        {
            let f = self.read_handle()?;
            f.seek(SeekFrom::Start(e.off))
                .map_err(|_| SgdbError::Storage("get seek"))?;
            // AUDIT-A01: erro de I/O NÃO é "chave inexistente". `Ok(None)`
            // fazia o `compact` descartar a chave e reescrever o arquivo sem
            // ela (perda de dado vivo reportada como sucesso). Só header/CRC
            // divergente é "índice stale" (`None` abaixo); falha sobe.
            f.read_exact(&mut buf)
                .map_err(|_| SgdbError::Storage("get read"))?;
        }
        #[cfg(test)]
        {
            self.read_bytes += buf.len() as u64;
        }
        if le32(&buf[0..4]) != Some(key.len() as u32) || le32(&buf[4..8]) != Some(e.vlen) {
            return Ok(None);
        }
        let (k, v) = buf[12..].split_at(key.len());
        if k != key || crc32_parts(k, v) != le32(&buf[8..12]).unwrap_or(0) {
            return Ok(None);
        }
        Ok(Some(v.to_vec()))
    }

    /// MG4: batch append — escreve N records com um único `write_all` + `flush`.
    /// Mantém `Flushed` por lote, não por record. Usado por `remember_exchange`
    /// (L1+L2) e pelo host scheduler (`compact`+batch). Sem quebrar o trait.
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
            let vlen = if val.is_empty() {
                TOMBSTONE
            } else {
                val.len() as u32
            };
            buf.extend_from_slice(&(key.len() as u32).to_le_bytes());
            buf.extend_from_slice(&vlen.to_le_bytes());
            buf.extend_from_slice(&crc32_parts(key, val).to_le_bytes());
            buf.extend_from_slice(key);
            buf.extend_from_slice(val);
        }
        self.ensure_append_handle()?;
        // AUD-W1-11: lote é tudo-ou-nada por record — rollback do lote inteiro.
        let start = self
            .file
            .as_mut()
            .and_then(|f| f.metadata().ok())
            .map(|m| m.len())
            .unwrap_or(0);
        if self.file.as_mut().expect("append").write_all(&buf).is_err() {
            self.rollback_to(start);
            return Err(SgdbError::Storage("write"));
        }
        if self.file.as_mut().expect("append").flush().is_err() {
            self.rollback_to(start);
            return Err(SgdbError::Storage("flush"));
        }
        let mut off = start;
        for (key, val) in items {
            if val.is_empty() {
                self.index.remove(*key);
            } else {
                self.index.insert(
                    key.to_vec(),
                    IndexEntry {
                        off,
                        vlen: val.len() as u32,
                    },
                );
            }
            off += (12 + key.len() + val.len()) as u64;
        }
        self.index_dirty = true;
        Ok(())
    }

    fn ensure_append_handle(&mut self) -> Result<(), SgdbError> {
        if self.file.is_none() {
            self.file = Some(
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&self.path)
                    .map_err(|_| SgdbError::Storage("open append"))?,
            );
        }
        Ok(())
    }

    /// Anexa um record e devolve o offset em que ele começou.
    fn append(&mut self, key: &[u8], val: &[u8]) -> Result<u64, SgdbError> {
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
        self.ensure_append_handle()?;
        // AUD-W1-11: write parcial não pode deixar lixo no meio do stream —
        // guarda o comprimento e volta ao estado anterior em qualquer erro.
        let start = self
            .file
            .as_mut()
            .and_then(|f| f.metadata().ok())
            .map(|m| m.len())
            .unwrap_or(0);
        if self.file.as_mut().expect("append").write_all(&buf).is_err() {
            self.rollback_to(start);
            return Err(SgdbError::Storage("write"));
        }
        #[cfg(test)]
        let flush_res: std::io::Result<()> = if self.fail_next_flush {
            self.fail_next_flush = false;
            Err(std::io::Error::other("injected flush failure"))
        } else {
            self.file.as_mut().expect("append").flush()
        };
        #[cfg(not(test))]
        let flush_res = self.file.as_mut().expect("append").flush();
        if flush_res.is_err() {
            self.rollback_to(start);
            return Err(SgdbError::Storage("flush"));
        }
        Ok(start)
    }

    /// AUD-W1-11: volta o append-log ao comprimento `start` depois de um
    /// write/flush que falhou. No Windows o handle aberto com `append` não
    /// tem FILE_WRITE_DATA (SetEndOfFile → acesso negado), então cai num
    /// handle próprio de escrita; no Unix o `set_len` do próprio handle basta.
    fn rollback_to(&mut self, start: u64) {
        if let Some(f) = self.file.as_mut() {
            if f.set_len(start).is_ok() {
                self.read = None;
                return;
            }
        }
        if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&self.path) {
            let _ = f.set_len(start);
        }
        self.read = None;
    }

    /// Compactação (maturation P4): reescreve o **live set** (índice atual)
    /// como records frescos num arquivo temporário e troca atomicamente via
    /// rename.
    ///
    /// - Preserva keys vivas; remove tombstones e versões obsoletas (o índice
    ///   já é last-wins, e keys deletadas não estão nele).
    /// - Crash-safe: enquanto o temp não é renomeado, o arquivo original
    ///   permanece íntegro (recovery normal). Um temp órfão é sobrescrito na
    ///   próxima compactação.
    /// - Explícito/manual — sem threads nem async (decisão da sprint §7).
    pub fn compact(&mut self) -> Result<(), SgdbError> {
        use std::io::Write;
        let tmp = compact_tmp_path(&self.path);
        let mut f =
            std::fs::File::create(&tmp).map_err(|_| SgdbError::Storage("compact create"))?;
        let mut new_index: BTreeMap<Vec<u8>, IndexEntry> = BTreeMap::new();
        let mut off = 0u64;
        for (key, entry) in self.index.clone() {
            let Some(val) = self.read_value(&key, entry)? else {
                // AUDIT-A01: o índice aponta para um record que não decodifica
                // (`.idx` stale/corrompido). Reconstruir o log SEM esta chave a
                // apagaria de vez — compactar é opcional, então aborta e o log
                // original (fonte da verdade) fica intacto para o recovery.
                return Err(SgdbError::Corrupt);
            };
            let mut buf = Vec::with_capacity(12 + key.len() + val.len());
            buf.extend_from_slice(&(key.len() as u32).to_le_bytes());
            // LOW #4 (review P6): espelha o append — valor vazio = TOMBSTONE,
            // senão a mesma chave mudaria de significado pós-compactação
            // (append grava u32::MAX p/ delete; compact gravaria vlen=0 = put)
            let vlen = if val.is_empty() {
                TOMBSTONE
            } else {
                val.len() as u32
            };
            buf.extend_from_slice(&vlen.to_le_bytes());
            buf.extend_from_slice(&crc32_parts(&key, &val).to_le_bytes());
            buf.extend_from_slice(&key);
            buf.extend_from_slice(&val);
            f.write_all(&buf)
                .map_err(|_| SgdbError::Storage("compact write"))?;
            if !val.is_empty() {
                new_index.insert(
                    key,
                    IndexEntry {
                        off,
                        vlen: val.len() as u32,
                    },
                );
            }
            off += buf.len() as u64;
        }
        // AUD-W1-10: rename dá atomicidade de NAMESPACE, não durabilidade.
        // Sem `sync_all` no tmp, um crash pode deixar o original trocado por
        // conteúdo vazio/parcial (o tmp existia só no page cache).
        f.sync_all()
            .map_err(|_| SgdbError::Storage("compact sync"))?;
        #[cfg(all(test, feature = "file-storage"))]
        SYNC_CALLS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        drop(f);
        // Fecha os handles ANTES do rename: com um handle aberto, escrever no
        // inode/objeto antigo pós-rename seria perda de dados (Unix: inode
        // órfão; Windows: objeto trocado). Reabre LAZY no próximo uso.
        self.file = None;
        self.read = None;
        // troca atômica: rename sobre o original (Windows: MoveFileEx replace)
        std::fs::rename(&tmp, &self.path).map_err(|_| SgdbError::Storage("compact rename"))?;
        self.index = new_index;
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
        self.write_index()?;
        self.index_dirty = false;
        Ok(())
    }
}

/// Persiste o índice ao soltar o handle: o próximo `open` não paga replay de
/// um log inteiro (só do tail escrito depois deste ponto).
#[cfg(feature = "file-storage")]
impl Drop for FileStorage {
    fn drop(&mut self) {
        if self.index_dirty && self.write_index().is_err() {
            crate::sgdb_log!(
                "file-storage: write_index falhou no drop ({}); proximo open paga replay do log",
                self.path.display()
            );
        }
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
    fn recovery_recovered_records(&self) -> u64 {
        self.recovered_records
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
        f.sync_all().map_err(|_| SgdbError::Storage("sync_all"))?;
        // AUD-W2-03: o índice também é estado derivado durável — persiste aqui
        // para que um restart não pague replay.
        self.write_index()
    }
    fn put_many(&mut self, items: &[(&[u8], &[u8])]) -> Result<(), SgdbError> {
        self.put_batch(items)
    }

    fn put(&mut self, key: &[u8], val: &[u8]) -> Result<(), SgdbError> {
        let off = self.append(key, val)?;
        // Valor vazio == tombstone no log (vlen u32::MAX) — o índice deve
        // espelhar o mesmo (bughunt #11): senão put(k, &[]) devolveria
        // Some([]) em sessão mas None após reopen (last-wins inconsistente
        // entre os dois pontos de leitura).
        if val.is_empty() {
            self.index.remove(key);
        } else {
            self.index.insert(
                key.to_vec(),
                IndexEntry {
                    off,
                    vlen: val.len() as u32,
                },
            );
        }
        self.index_dirty = true;
        Ok(())
    }
    fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>, SgdbError> {
        let Some(entry) = self.index.get(key).copied() else {
            return Ok(None);
        };
        self.read_value(key, entry)
    }
    fn scan_prefix(&mut self, prefix: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>, SgdbError> {
        let keys: Vec<(Vec<u8>, IndexEntry)> = self
            .index
            .range(prefix.to_vec()..)
            .take_while(|(k, _)| k.starts_with(prefix))
            .map(|(k, e)| (k.clone(), *e))
            .collect();
        let mut out = Vec::with_capacity(keys.len());
        for (k, e) in keys {
            if let Some(v) = self.read_value(&k, e)? {
                out.push((k, v));
            }
        }
        Ok(out)
    }
    fn scan_prefix_visit(
        &mut self,
        prefix: &[u8],
        visit: &mut VisitFn<'_>,
    ) -> Result<(), SgdbError> {
        // Streaming: UM record fora do log por vez — o payload de doc não
        // pedido nunca é materializado junto com os demais.
        let keys: Vec<(Vec<u8>, IndexEntry)> = self
            .index
            .range(prefix.to_vec()..)
            .take_while(|(k, _)| k.starts_with(prefix))
            .map(|(k, e)| (k.clone(), *e))
            .collect();
        for (k, e) in keys {
            if let Some(v) = self.read_value(&k, e)? {
                visit(&k, &v)?;
            }
        }
        Ok(())
    }
    fn delete(&mut self, key: &[u8]) -> Result<(), SgdbError> {
        self.append(key, &[])?;
        self.index.remove(key);
        self.index_dirty = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec; // no_std test build: `vec!` não está no prelude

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
    fn box_forwards_every_storage_method() {
        // Fix pós-1.6.0: `AiosDatabaseEngine` guarda `Box<dyn Storage>` e chama
        // os métodos do trait. Sem forward explícito no
        // `impl Storage for Box<dyn Storage>`, a resolução do Rust acha o
        // DEFAULT do trait ANTES do deref para `dyn Storage` — `compact()`
        // virava no-op e `Sgdb::compact()` era placebo.
        //
        // Lição audit161/box-forwarding: o guard tem de COBRIR TODO o trait,
        // não só os métodos que quebraram uma vez. O Spy sobrescreve cada
        // método (default incluído) com um valor sentinela próprio; o teste
        // chama tudo ATRAVÉS do Box e compara com as sentinelas.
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
            fn get(&mut self, k: &[u8]) -> Result<Option<Vec<u8>>, SgdbError> {
                Ok(Some(k.to_vec()))
            }
            fn scan_prefix(&mut self, _p: &[u8]) -> Result<ScanResult, SgdbError> {
                Ok(vec![(b"p".to_vec(), b"v".to_vec())])
            }
            fn scan_prefix_visit(
                &mut self,
                _p: &[u8],
                visit: &mut VisitFn<'_>,
            ) -> Result<(), SgdbError> {
                visit(b"visit", b"v")
            }
            fn delete(&mut self, _k: &[u8]) -> Result<(), SgdbError> {
                Ok(())
            }
            fn durability(&self) -> Durability {
                Durability::Durable
            }
            fn sync_durable(&mut self) -> Result<(), SgdbError> {
                Ok(())
            }
            fn compact(&mut self) -> Result<(), SgdbError> {
                COMPACTS.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
            fn supports_compact(&self) -> bool {
                true
            }
            fn capacity_bytes(&self) -> Option<u64> {
                Some(111)
            }
            fn used_bytes(&self) -> Option<u64> {
                Some(22)
            }
            fn recovery_skipped_bytes(&self) -> u64 {
                33
            }
            fn recovery_after_gap(&self) -> bool {
                true
            }
            fn recovery_recovered_records(&self) -> u64 {
                44
            }
            fn put_many(&mut self, _items: &[(&[u8], &[u8])]) -> Result<(), SgdbError> {
                BATCHES.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        }
        let mut boxed: Box<dyn Storage> = Box::new(Spy);
        assert_eq!(boxed.name(), "spy");
        assert_eq!(boxed.get(b"k").unwrap(), Some(b"k".to_vec()));
        assert_eq!(boxed.scan_prefix(b"").unwrap().len(), 1);
        let mut visited = Vec::new();
        boxed
            .scan_prefix_visit(b"", &mut |k: &[u8], _v: &[u8]| {
                visited.push(k.to_vec());
                Ok(())
            })
            .unwrap();
        assert_eq!(
            visited,
            vec![b"visit".to_vec()],
            "Box engoliu scan_prefix_visit"
        );
        assert_eq!(
            boxed.durability(),
            Durability::Durable,
            "Box engoliu durability"
        );
        assert!(boxed.supports_compact(), "Box engoliu supports_compact");
        assert_eq!(
            boxed.capacity_bytes(),
            Some(111),
            "Box engoliu capacity_bytes"
        );
        assert_eq!(boxed.used_bytes(), Some(22), "Box engoliu used_bytes");
        assert_eq!(boxed.recovery_skipped_bytes(), 33);
        assert!(boxed.recovery_after_gap());
        assert_eq!(boxed.recovery_recovered_records(), 44);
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
            // AUD-W2-04: um handle por path — fecha antes de reabrir.
            drop(fs);
            let mut fs2 = FileStorage::open(&p).unwrap();
            assert_eq!(fs2.get(b"k").unwrap(), Some(b"v".to_vec()));
            drop(fs2);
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
        f.write_all(b"\x05\x00\x00\x00\xde\xad\xbe\xefgarbage")
            .unwrap();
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
        {
            let mut s = FileStorage::open(&path).unwrap();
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
            assert!(
                s.put(&long_key, b"v").is_err(),
                "oversized key deveria falhar"
            );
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

    /// Audit-triade A-11: `put(k, b"")` == delete em TODOS os backends
    /// entregues — o contrato do bughunt #11 era implementado só em
    /// `FileStorage`/`TickvFile`; `InMemory`/`SnapshotStorage` guardavam
    /// `Some(b"")` (o mesmo DB com semântica diferente por backend).
    #[test]
    fn put_empty_value_is_consistent_delete_on_all_backends() {
        let mut ram = InMemory::new();
        ram.put(b"k", b"v").unwrap();
        ram.put(b"k", b"").unwrap();
        assert!(
            ram.get(b"k").unwrap().is_none(),
            "InMemory: vazio == delete"
        );
        assert!(
            ram.scan_prefix(b"k").unwrap().is_empty(),
            "InMemory: o scan também não ressuscita"
        );

        let mut snap = SnapshotStorage::new();
        snap.put(b"k", b"v").unwrap();
        snap.put(b"k", b"").unwrap();
        assert!(
            snap.get(b"k").unwrap().is_none(),
            "Snapshot: vazio == delete"
        );
        assert!(
            snap.scan_prefix(b"k").unwrap().is_empty(),
            "Snapshot: o scan também não ressuscita"
        );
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
        // side-files também são estado: um `.idx` de outra execução mudaria o
        // caminho de recovery (e um `.lock` órfão testaria o reclaim errado).
        let _ = std::fs::remove_file(&p);
        let fname = name.to_string();
        let _ = std::fs::remove_file(dir.join(format!("{fname}.idx")));
        let _ = std::fs::remove_file(dir.join(format!("{fname}.lock")));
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
        assert!(s.index.is_empty());
        let _ = std::fs::remove_file(&p);
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn open_creates_missing_parent_dir() {
        // HOT TEST v1.1: append lazy falhava (`storage: open append`) quando o
        // diretório pai não existia (ex: `.nsgdb/` no MCP server). `open` deve
        // criar o pai — write/append precisam funcionar em subdir novo.
        let dir = std::env::temp_dir()
            .join("neural_sgdb_test")
            .join("nested_hot");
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
            assert_eq!(s.index.len(), n_complete, "cut={cut}");
            for (k, _) in recs.iter().take(n_complete) {
                assert!(s.index.contains_key(k), "cut={cut} key={k:?}");
            }
            // arquivo truncado fisicamente em valid_end
            let raw_len = std::fs::metadata(&p).unwrap().len() as usize;
            assert_eq!(raw_len, last_boundary, "cut={cut}");
            let n_index = s.index.len();
            let keys: Vec<Vec<u8>> = s.index.keys().cloned().collect();
            // determinismo: reopen reproduz o mesmo mapa (lock é 1 handle por
            // path, então fecha o primeiro antes de reabrir).
            drop(s);
            let s2 = FileStorage::open(&p).unwrap();
            assert_eq!(s2.index.len(), n_index, "cut={cut}");
            for k in &keys {
                assert!(s2.index.contains_key(k), "cut={cut} key={k:?}");
            }
            drop(s2);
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
        assert!(s.index.len() == 1);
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
        assert!(s.index.len() == 1);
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
        assert!(s.index.len() == 1);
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
        assert!(!compact_tmp_path(&p).exists());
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
        assert!(
            after_len < before_len,
            "compact não encolheu: {before_len}→{after_len}"
        );
        let s = FileStorage::open(&p).unwrap();
        assert_eq!(s.index.len(), 50);
        let _ = std::fs::remove_file(&p);
    }

    // ── Fix auditoria (v1.6.0): `Sgdb::compact`/`put_many` ATRAVESSAM o Box ──
    //
    // O Engine guarda `Box<dyn Storage>` (engine.rs) e o `impl Storage for
    // Box<dyn Storage>` não encaminhava `compact` nem `put_many` — a resolução
    // de métodos achava o DEFAULT do trait antes do deref, então
    // `Sgdb::compact()` era um no-op silencioso (o `curate op=compact`
    // respondia `compacted: true` sem reescrever nada) e o batch MG4 do
    // `checkpoint_l0l1` virava loop de `put`. Ambos os testes morrem sem o
    // forwarding no Box.

    static SPY_COMPACTS: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
    static SPY_PUT_MANYS: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

    /// Backend-espião: conta despachos de `compact`/`put_many` que chegam ao
    /// backend de verdade (não ao default do trait).
    struct DispatchSpy {
        inner: InMemory,
    }

    impl Storage for DispatchSpy {
        fn name(&self) -> &'static str {
            "spy"
        }
        fn put(&mut self, k: &[u8], v: &[u8]) -> Result<(), SgdbError> {
            self.inner.put(k, v)
        }
        fn get(&mut self, k: &[u8]) -> Result<Option<Vec<u8>>, SgdbError> {
            self.inner.get(k)
        }
        fn scan_prefix(&mut self, p: &[u8]) -> Result<ScanResult, SgdbError> {
            self.inner.scan_prefix(p)
        }
        fn delete(&mut self, k: &[u8]) -> Result<(), SgdbError> {
            self.inner.delete(k)
        }
        fn compact(&mut self) -> Result<(), SgdbError> {
            SPY_COMPACTS.fetch_add(1, core::sync::atomic::Ordering::SeqCst);
            self.inner.compact()
        }
        fn put_many(&mut self, items: &[(&[u8], &[u8])]) -> Result<(), SgdbError> {
            SPY_PUT_MANYS.fetch_add(1, core::sync::atomic::Ordering::SeqCst);
            self.inner.put_many(items)
        }
    }

    #[test]
    fn sgdb_compact_and_put_many_dispatch_through_box() {
        SPY_COMPACTS.store(0, core::sync::atomic::Ordering::SeqCst);
        SPY_PUT_MANYS.store(0, core::sync::atomic::Ordering::SeqCst);
        let boxed: Box<dyn Storage> = Box::new(DispatchSpy {
            inner: InMemory::new(),
        });
        let mut db = crate::Sgdb::open(boxed).unwrap();
        // L1 é tier RAM: o put grava a side-table EAGER (v1.4.4: side-table
        // persistente implica doc persistente) como UM put_many — fix V-1,
        // que também tornou doc+meta um lote único — e o checkpoint flusha o
        // doc da RAM como OUTRO put_many (MG4).
        db.put(crate::memory_doc::MemoryDoc::new(
            crate::memory_doc::MemoryLayer::L1Working,
            "last_user",
            b"oi".to_vec(),
        ))
        .unwrap();
        let meta_batches = SPY_PUT_MANYS.load(core::sync::atomic::Ordering::SeqCst);
        assert_eq!(
            meta_batches, 1,
            "o put eager da meta de L0/L1 é UM put_many (fix V-1)"
        );
        db.checkpoint().unwrap();
        assert_eq!(
            SPY_PUT_MANYS.load(core::sync::atomic::Ordering::SeqCst),
            meta_batches + 1,
            "checkpoint deve chegar ao backend como UM put_many (batch MG4)"
        );
        db.compact().unwrap();
        assert_eq!(
            SPY_COMPACTS.load(core::sync::atomic::Ordering::SeqCst),
            1,
            "Sgdb::compact deve alcançar o override do backend via Box"
        );
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn sgdb_compact_shrinks_file_through_box() {
        // Prova FÍSICA do `curate op=compact`: sucesso não é `Ok(())` — é o
        // arquivo encolher. Morre sem o forwarding (Ok falso, tamanho intacto).
        let p = tmp_path("fz_sgdb_shrink.db");
        let before_len;
        let after_len;
        {
            let mut db = crate::Sgdb::open(FileStorage::open(&p).unwrap()).unwrap();
            for i in 0..50 {
                db.put(crate::memory_doc::MemoryDoc::new(
                    crate::memory_doc::MemoryLayer::L3EpisodicLong,
                    &format!("k{i:03}"),
                    b"payload da memoria para inflar o log".to_vec(),
                ))
                .unwrap();
            }
            for i in (0..50).step_by(2) {
                db.delete(&format!("md/L3/k{i:03}")).unwrap();
            }
            before_len = std::fs::metadata(&p).unwrap().len();
            db.compact().unwrap();
            after_len = std::fs::metadata(&p).unwrap().len();
        }
        assert!(
            after_len < before_len,
            "Sgdb::compact não encolheu o arquivo (forwarding do Box quebrou?): {before_len}→{after_len}"
        );
        // live set intacto pós-compacta (25 vivos das 50)
        let mut db = crate::Sgdb::open(FileStorage::open(&p).unwrap()).unwrap();
        assert_eq!(db.scan_prefix("md/L3/").unwrap().len(), 25);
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
        assert_eq!(
            raw.len(),
            rec(b"a", b"1").len() * 3,
            "append pós-compact deve estar no novo arquivo"
        );
        assert!(!compact_tmp_path(&p).exists());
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
        let tmp = compact_tmp_path(&p);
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
        assert!(
            s.get(b"b").unwrap().is_none(),
            "record com CRC falho não entra"
        );
        assert_eq!(
            s.get(b"c").unwrap(),
            Some(b"3".to_vec()),
            "write posterior ao lixo foi descartado"
        );
        assert!(s.recovery_skipped_bytes() > 0);
        assert!(s.recovery_after_gap());
        let _ = std::fs::remove_file(&p);
    }

    /// Bench manual (AUD-W2-03): custo de `open` @ 100k docs.
    /// `cargo test --release --lib w203_bench_open -- --ignored --nocapture`
    #[cfg(feature = "file-storage")]
    #[test]
    #[ignore]
    fn w203_bench_open_100k() {
        let p = tmp_path("w203_bench.db");
        let payload = vec![9u8; 96];
        {
            let mut s = FileStorage::open(&p).unwrap();
            for i in 0..100_000u32 {
                s.put(format!("md/L3/{i:06}").as_bytes(), &payload).unwrap();
            }
            s.compact().unwrap();
        }
        let len = std::fs::metadata(&p).unwrap().len();
        let idx = p.with_extension("db.idx");
        let idx_len = std::fs::metadata(&idx).map(|m| m.len()).unwrap_or(0);
        let t = std::time::Instant::now();
        let s = FileStorage::open(&p).unwrap();
        let ms = t.elapsed().as_millis();
        eprintln!(
            "W2-03 bench: log={len} B idx={idx_len} B open_read={} B open={ms} ms",
            s.read_bytes
        );
        drop(s);
        let _ = std::fs::remove_file(&p);
        let _ = std::fs::remove_file(&idx);
    }

    /// AUD-W2-03 — abrir um DB de ~10 MB lê o ÍNDICE (side-file `.idx`), não
    /// o log: `READ_BYTES` fica abaixo de 1% do arquivo.
    /// Mutação que falha: voltar o `std::fs::read` integral no `open`.
    #[cfg(feature = "file-storage")]
    #[test]
    fn open_reads_only_footer() {
        let p = tmp_path("w203_open_footer.db");
        let payload = vec![7u8; 9_800];
        {
            let mut s = FileStorage::open(&p).unwrap();
            for i in 0..1_000u32 {
                let k = format!("md/L4/{i:04}");
                s.put(k.as_bytes(), &payload).unwrap();
            }
            s.compact().unwrap();
        }
        let len = std::fs::metadata(&p).unwrap().len();
        assert!(len > 9_000_000, "arquivo de ~10 MB: {len}");

        let mut s = FileStorage::open(&p).unwrap();
        assert!(
            s.read_bytes < len / 100,
            "open leu {} de {len} bytes (índice, não payloads)",
            s.read_bytes
        );
        // E o dado continua acessível pelo offset.
        let got = s.get(b"md/L4/0500").unwrap().expect("key viva");
        assert_eq!(got.len(), payload.len());
    }

    /// Audit-triade V-4: um `.idx` forjado (o CRC dele é `crc32` SEM chave —
    /// quem escreve no diretório recalcula) com `vlen` mentiroso não pode
    /// esconder o valor vivo nem pedir 4 GiB de alocação em `read_value`.
    /// Com o fix, `load_index` recusa o entry e o open cai no recovery
    /// completo, que reconstrói o índice do log. Mutação: voltar os checks
    /// de `vlen`/faixa faz `get` devolver `None` (dado vivo invisível).
    #[cfg(feature = "file-storage")]
    #[test]
    fn forged_idx_vlen_falls_back_to_full_recovery() {
        let p = tmp_path("fz_forged_idx.db");
        let dir = std::env::temp_dir().join("neural_sgdb_test");
        let idx = dir.join("fz_forged_idx.db.idx");
        {
            let mut s = FileStorage::open(&p).unwrap();
            s.put(b"k", b"v").unwrap();
        } // Drop grava o `.idx`
        assert!(idx.exists(), "o side-file de índice deveria existir");
        // Forja o entry único: mesmo layout, `vlen = u32::MAX`, CRC do
        // footer recalculado. Layout: [MAGIC8][tail u64][count u64] +
        // count×[klen u32][off u64][vlen u32][key] + [crc32 u32] → o vlen
        // começa em 24 + 4 + 8.
        let mut data = std::fs::read(&idx).unwrap();
        let vlen_at = 24 + 4 + 8;
        data[vlen_at..vlen_at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        let n = data.len();
        let crc = crc32(&data[..n - 4]).to_le_bytes();
        data[n - 4..n].copy_from_slice(&crc);
        std::fs::write(&idx, &data).unwrap();
        {
            let mut s = FileStorage::open(&p).unwrap();
            assert_eq!(
                s.get(b"k").unwrap(),
                Some(b"v".to_vec()),
                "o recovery completo tem de reconstruir o valor do log"
            );
        }
        let _ = std::fs::remove_file(&p);
    }

    /// AUD-W2-03 — paridade byte-a-byte depois do reopen, inclusive payload
    /// binário com zeros e prefixos compartilhados.
    #[cfg(feature = "file-storage")]
    #[test]
    fn get_after_reopen_returns_same_bytes() {
        let p = tmp_path("w203_parity.db");
        let vals: Vec<(Vec<u8>, Vec<u8>)> = (0..32usize)
            .map(|i| {
                let k = format!("k/{i:02}").into_bytes();
                let v: Vec<u8> = (0..=255u8).cycle().take(4_096 + i * 37).collect();
                (k, v)
            })
            .collect();
        {
            let mut s = FileStorage::open(&p).unwrap();
            for (k, v) in &vals {
                s.put(k, v).unwrap();
            }
        }
        let mut s = FileStorage::open(&p).unwrap();
        for (k, v) in &vals {
            assert_eq!(s.get(k).unwrap().as_ref(), Some(v), "key {k:?}");
        }
        // scan_prefix também vem do log, na ordem do índice.
        let all = s.scan_prefix(b"k/").unwrap();
        assert_eq!(all.len(), vals.len());
        assert_eq!(all[7].1, vals[7].1);
    }

    /// AUDIT-A08: `a.db` e `a.tickv` no mesmo diretório compartilhavam o tmp
    /// `a.compact.tmp`; o `open` de um apagava o órfão do outro. Mutação que
    /// falha: voltar `with_extension("compact.tmp")`.
    #[cfg(feature = "file-storage")]
    #[test]
    fn compact_tmp_derives_from_full_filename() {
        let p = tmp_path("a08_collide.db");
        let tk = p.with_file_name("a08_collide.tickv");
        let tmp_db = compact_tmp_path(&p);
        let tmp_tk = compact_tmp_path(&tk);
        assert_ne!(tmp_db, tmp_tk, "mesmo stem, tmp tem de ser distinto");
        assert_eq!(
            tmp_db.file_name().and_then(|n| n.to_str()),
            Some("a08_collide.db.compact.tmp")
        );
        // Órfã do OUTRO arquivo sobrevive ao `open` deste.
        std::fs::write(&tmp_tk, b"orfao do tickv").unwrap();
        let s = FileStorage::open(&p).unwrap();
        assert!(
            tmp_tk.exists(),
            "open(db) apagou o tmp de compactação do tickv"
        );
        drop(s);
        let _ = std::fs::remove_file(&tmp_db);
        let _ = std::fs::remove_file(&tmp_tk);
        let _ = std::fs::remove_file(&p);
        let _ = std::fs::remove_file(p.with_file_name("a08_collide.db.lock"));
        let _ = std::fs::remove_file(p.with_extension("db.idx"));
    }

    /// AUDIT-A01: falha de leitura durante `compact` NÃO pode reescrever o log
    /// sem a chave (perda silenciosa de dado vivo). Mutação que falha: voltar
    /// `read_value` a mapear erro de I/O em `Ok(None)`.
    #[cfg(feature = "file-storage")]
    #[test]
    fn compact_aborts_on_read_error_and_preserves_key() {
        let p = tmp_path("a01_compact_read_error.db");
        {
            let mut s = FileStorage::open(&p).unwrap();
            s.put(b"live", b"payload").unwrap();
            s.fail_next_read = true;
            let err = s.compact();
            assert!(
                matches!(err, Err(crate::storage::SgdbError::Storage(_))),
                "compact devolveu {err:?}"
            );
            // O log original continua legível: nada foi renomeado por cima.
            assert_eq!(s.get(b"live").unwrap(), Some(b"payload".to_vec()));
        }
        let mut s = FileStorage::open(&p).unwrap();
        assert_eq!(
            s.get(b"live").unwrap(),
            Some(b"payload".to_vec()),
            "chave viva não pode sumir numa compactação que falhou"
        );
        let _ = std::fs::remove_file(&p);
    }

    /// AUDIT-A14: `code()` deriva da VARIANTE, não do texto. Mutação que
    /// falha: voltar o `contains`/`const NOT_FOUND` em `code()`.
    #[test]
    fn error_code_ignores_message_text() {
        assert_eq!(
            SgdbError::Invalid("not found").code(),
            ErrorCode::KeyRejected
        );
        assert_eq!(
            SgdbError::Invalid("no memory").code(),
            ErrorCode::KeyRejected
        );
        assert_eq!(
            SgdbError::NotFound("qualquer texto").code(),
            ErrorCode::NotFound
        );
        // match exaustivo: variante nova quebra a compilação aqui
        let todas = [
            SgdbError::Storage("x"),
            SgdbError::Corrupt,
            SgdbError::Invalid("x"),
            SgdbError::NotFound("x"),
            SgdbError::AlreadyLocked,
        ];
        for e in todas {
            let _: ErrorCode = e.code();
        }
    }

    /// AUDIT-A10: `.lock` pré-existente sem PID legível não é prova de lock
    /// livre — o fallback recusa. Mutação que falha: `None => false`.
    #[cfg(feature = "file-storage")]
    #[test]
    fn lock_unknown_holder_refuses_unless_we_created_it() {
        assert!(lock_unknown_holder(false), "arquivo pré-existente sem PID");
        assert!(!lock_unknown_holder(true), "arquivo criado agora: sem dono");
    }
}

#[cfg(all(test, feature = "file-storage"))]
mod a11_recovery_budget {
    use super::*;

    fn path(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join("neural_sgdb_a11");
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join(name);
        let _ = std::fs::remove_file(&p);
        let _ = std::fs::remove_file(compact_tmp_path(&p));
        p
    }

    /// AUDIT-A11: 1 MiB de bytes em que TODO offset é um header implausível
    /// (klen = 0xAAAAAAAA). Sem o teto o recovery tenta ~1 MiB de offsets;
    /// com ele, no máximo `n/16 + 1024` — e o resto é contado em
    /// `skipped_bytes` com a cauda truncada.
    #[test]
    fn forged_header_stream_has_bounded_recovery_work() {
        let p = path("forged_1m.db");
        let data = vec![0xAAu8; 1024 * 1024];
        std::fs::write(&p, &data).unwrap();
        let t = std::time::Instant::now();
        let st = FileStorage::open(&p).unwrap();
        let elapsed = t.elapsed();
        let budget = (data.len() / 16 + 1024) as u64;
        assert!(
            st.recover_candidate_attempts() <= budget,
            "tentativas {} > teto {}",
            st.recover_candidate_attempts(),
            budget
        );
        assert!(st.recovery_skipped_bytes() > 0, "lixo nao contabilizado");
        assert!(
            elapsed < core::time::Duration::from_secs(1),
            "open: {elapsed:?}"
        );
        let _ = std::fs::remove_file(&p);
    }
}
