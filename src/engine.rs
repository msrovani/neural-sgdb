//! ADR-0063 F3/D2 — AiosDatabaseEngine: MemoryDoc ↔ Storage + ART + BQ.
//! L0/L1: RAM-only por default (checkpoint explícito). ART guarda id lógico;
//! key = `md/Lx/...`. Instance-based (sem global ENGINE) — port do OS mãe.

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::art::ArtIndex;
use crate::bq::BqFlatIndex;
use crate::lexical::LexicalIndex;
use crate::memory_doc::{
    generate_memory_id, MemoryDoc, MemoryDocView, MemoryLayer, MemoryMeta, MemoryRecord,
    MemoryState, RelationKind, ResolutionRecord, VectorClock,
};
use crate::storage::{ScanResult, SgdbError, Storage};

/// Contador monotônico de handles internos (ART / BQ ids).
///
/// AUD-W2-09: `Counter` é portátil (AtomicU64 onde existe; par hi/lo + lock
/// em alvos 32-bit sem `target_has_atomic = "64"`).
static NEXT_ID: crate::counter::Counter = crate::counter::Counter::new(1);

/// Namespace lateral de estado lógico (`sys/state/<storage_key>` → u8).
/// Persistido via Storage CRU (não NMD1) — o contrato byte-idêntico com o OS
/// fica intacto (maturation P5).
fn state_key(sk: &str) -> Vec<u8> {
    let mut k = Vec::with_capacity(10 + sk.len());
    k.extend_from_slice(b"sys/state/");
    k.extend_from_slice(sk.as_bytes());
    k
}

/// AUD-W2-01 — índice do feed de resoluções por tick.
///
/// `sys/restick/<bucket:016x>/<tick:016x>/<memory_id>` → `[sk_len u16][sk][record]`.
/// O bucket (`tick >> 12`) deixa o feed pular direto para o bucket do cursor em
/// vez de varrer `sys/resolution/` inteiro; a largura HEX fixa preserva a ordem
/// numérica dentro do bucket. `sys/restick_head` = maior tick indexado: a
/// ausência da head significa DB anterior à 1.7.1 e cai na varredura legada.
const RESTICK_PREFIX: &[u8] = b"sys/restick/";
const RESTICK_PREFIX_STR: &str = "sys/restick/";
const RESTICK_HEAD_KEY: &[u8] = b"sys/restick_head";
const RESTICK_BUCKET_SHIFT: u32 = 12;

fn restick_key(tick: u64, memory_id: &str) -> Vec<u8> {
    let bucket = tick >> RESTICK_BUCKET_SHIFT;
    let mut k = Vec::with_capacity(RESTICK_PREFIX.len() + 16 + 1 + 16 + 1 + memory_id.len());
    k.extend_from_slice(RESTICK_PREFIX);
    k.extend_from_slice(format!("{bucket:016x}/{tick:016x}/").as_bytes());
    k.extend_from_slice(memory_id.as_bytes());
    k
}

/// `[sk_len u16 LE][sk][record]` — a key do feed de resoluções não pode
/// carregar a storage key (tem `/`), então ela viaja no valor: 1 write por
/// resolução e 1 read por item de página.
fn encode_restick_entry(rec: &ResolutionRecord, sk: &str) -> Result<Vec<u8>, SgdbError> {
    let rec_bytes = rec.try_encode().map_err(SgdbError::Invalid)?;
    let sk_len = u16::try_from(sk.len()).map_err(|_| SgdbError::Invalid("sk too long"))?;
    let mut v = Vec::with_capacity(2 + sk.len() + rec_bytes.len());
    v.extend_from_slice(&sk_len.to_le_bytes());
    v.extend_from_slice(sk.as_bytes());
    v.extend_from_slice(&rec_bytes);
    Ok(v)
}

fn decode_restick_entry(bytes: &[u8]) -> Option<(ResolutionRecord, String)> {
    if bytes.len() < 2 {
        return None;
    }
    let n = u16::from_le_bytes([bytes[0], bytes[1]]) as usize;
    if bytes.len() < 2 + n {
        return None;
    }
    let sk = core::str::from_utf8(&bytes[2..2 + n]).ok()?.to_string();
    let rec = ResolutionRecord::decode(&bytes[2 + n..]).ok()?;
    Some((rec, sk))
}

/// AUD-W1-07 — marcador PERSISTENTE de esquecimento (`sys/forgotten/<memory_id>`
/// → `tick:audit_seq:storage_key`). Sobrevive ao delete físico: o mesh não
/// ressuscita a memória no próximo sync (`merge_remote` consulta antes de
/// adotar) e o host audita o esquecimento. Formato texto para inspeção; não é
/// contrato de bytes com o OS (side-table local, como `sys/state/`).
pub(crate) const FORGOTTEN_PREFIX: &str = "sys/forgotten/";

fn forgotten_key(memory_id: &str) -> Vec<u8> {
    let mut k = Vec::with_capacity(FORGOTTEN_PREFIX.len() + memory_id.len());
    k.extend_from_slice(FORGOTTEN_PREFIX.as_bytes());
    k.extend_from_slice(memory_id.as_bytes());
    k
}

/// Namespace lateral de validade temporal (`sys/validity/<storage_key>` →
/// 16B: `from u64le | until u64le`). #9 (padrão Zep/Graphiti): **invalidar-não-
/// deletar** — o doc permanece (histórico/NMD1 intacto), só marca a janela.
fn validity_key(sk: &str) -> Vec<u8> {
    let mut k = Vec::with_capacity(13 + sk.len());
    k.extend_from_slice(b"sys/validity/");
    k.extend_from_slice(sk.as_bytes());
    k
}

/// TTL per-key (v1.1.15 §4 P1): `sys/ttl/<sk>` → 8B `expires_at u64le`.
/// Expirado = candidato a GC físico (delete), distinto de invalidar-não-deletar.
fn ttl_key(sk: &str) -> Vec<u8> {
    let mut k = Vec::with_capacity(8 + sk.len());
    k.extend_from_slice(b"sys/ttl/");
    k.extend_from_slice(sk.as_bytes());
    k
}

fn deltomb_key(sk: &str) -> Vec<u8> {
    let mut k = Vec::with_capacity(12 + sk.len());
    k.extend_from_slice(b"sys/deltomb/");
    k.extend_from_slice(sk.as_bytes());
    k
}

fn decode_deltomb(b: &[u8]) -> Option<(u64, String, String)> {
    if b.len() < 4 + 8 + 2 + 2 || &b[0..4] != b"TMB1" {
        return None;
    }
    let mut off = 4;
    let mut t = [0u8; 8];
    t.copy_from_slice(&b[off..off + 8]);
    let tick = u64::from_le_bytes(t);
    off += 8;
    let ml = u16::from_le_bytes([b[off], b[off + 1]]) as usize;
    off += 2;
    if off + ml + 2 > b.len() {
        return None;
    }
    let mid = core::str::from_utf8(&b[off..off + ml]).ok()?.to_string();
    off += ml;
    let vl = u16::from_le_bytes([b[off], b[off + 1]]) as usize;
    off += 2;
    if off + vl > b.len() {
        return None;
    }
    let vid = core::str::from_utf8(&b[off..off + vl]).ok()?.to_string();
    Some((tick, mid, vid))
}

/// Evento temporal (v1.1.15 §4 P2, mem0 jul/26): `sys/event/<sk>` →
/// `state_key u16len+bytes | event_end u64le`. Liga memórias do MESMO fato
/// evolutivo (timeline limpa, `recall_timeline`); `event_end=0` = aberto.
fn event_key(sk: &str) -> Vec<u8> {
    let mut k = Vec::with_capacity(10 + sk.len());
    k.extend_from_slice(b"sys/event/");
    k.extend_from_slice(sk.as_bytes());
    k
}

/// Namespace lateral de metadados de memória (`sys/meta/<storage_key>` →
/// MemoryMeta codec "MDM1", v0.6). Identidade + proveniência FORA do NMD1
/// (contrato byte-idêntico com o OS). Anexado no `get`; viaja com o doc na
/// replicação (`Sgdb::put` preserva `doc.meta`).
fn meta_key(sk: &str) -> Vec<u8> {
    let mut k = Vec::with_capacity(9 + sk.len());
    k.extend_from_slice(b"sys/meta/");
    k.extend_from_slice(sk.as_bytes());
    k
}

/// Índice reverso do DAG causal (`sys/version/<version_id>` → `[sklen u16 +
/// storage key | MemoryMeta da PRÓPRIA versão]`, v0.7 Phase 3). Permite
/// resolver um parent causal (version_id) de volta à meta DAQUELE VERSÃO
/// (não à meta corrente da chave — essencial para lineage em overwrites de
/// mesma chave) — base de `Sgdb::lineage` e do `explain`. Deriva da meta
/// (escrito em `persist_meta`/`ensure_meta`, reconstruído no rebuild) —
/// nunca fonte de verdade, sempre derivado.
fn version_key(vid: &str) -> Vec<u8> {
    let mut k = Vec::with_capacity(12 + vid.len());
    k.extend_from_slice(b"sys/version/");
    k.extend_from_slice(vid.as_bytes());
    k
}

/// Chave de side-table de um conflito (`sys/conflict/<id>` — v0.9).
fn conflict_key(id: &str) -> Vec<u8> {
    let mut k = Vec::with_capacity(14 + id.len());
    k.extend_from_slice(b"sys/conflict/");
    k.extend_from_slice(id.as_bytes());
    k
}

fn encode_version_entry(sk: &str, m: &MemoryMeta) -> Result<Vec<u8>, SgdbError> {
    // AUD-W1-02: valida a meta ANTES de gravar. O `encode` antigo truncava
    // cada comprimento em u16 e gravava os bytes inteiros — acima de 65.535 o
    // header mentia e todos os campos seguintes deslocavam.
    let meta = m.try_encode().map_err(SgdbError::Invalid)?;
    let mut out = Vec::with_capacity(4 + sk.len() + meta.len());
    out.extend_from_slice(&(sk.len() as u16).to_le_bytes());
    out.extend_from_slice(sk.as_bytes());
    out.extend_from_slice(&meta);
    Ok(out)
}

fn decode_version_entry(data: &[u8]) -> Option<(String, MemoryMeta)> {
    let sklen = u16::from_le_bytes(data.get(0..2)?.try_into().ok()?) as usize;
    let sk: String = core::str::from_utf8(data.get(2..2usize.checked_add(sklen)?)?)
        .ok()?
        .into();
    let m = MemoryMeta::decode(data.get(2usize.checked_add(sklen)?..)?).ok()?;
    Some((sk, m))
}

/// Mantem apenas os ancestrais MAIS RECENTES (janela `MAX_PARENT_IDS`).
///
/// AUD-W1-05: a regra mora em UM lugar. Antes o teto existia so no ramo
/// `bump_version` de `persist_meta`; import/merge e `write_meta` empilhavam
/// sem limite e reabriam a amplificacao O(turnos^2) do AI-user audit.
pub(crate) fn trim_parent_ids(m: &mut MemoryMeta) {
    let max = crate::limits::MAX_PARENT_IDS;
    if m.parent_ids.len() > max {
        let excess = m.parent_ids.len() - max;
        m.parent_ids.drain(0..excess);
    }
}

fn is_ram_layer(layer: MemoryLayer) -> bool {
    matches!(layer, MemoryLayer::L0Sensory | MemoryLayer::L1Working)
}

// ── L6 relations (v0.8): side-table persistente + índice ART derivado ──
//
// storage (fonte da verdade):  sys/rel/<kind>/<a>#<b>        → [fmt u8]
// ART forward (derivado):      rel/<kind>/<a>#<b>            → 0
// ART reverse (derivado):      rev/<kind>/<b>#<a>            → 0
//
// '#' é separador reservado — `associate` REJEITA chaves com '#', então o
// decode do rebuild nunca divide no lugar errado (e jamais panics).

fn rel_storage_key(kind: RelationKind, a: &str, b: &str) -> Vec<u8> {
    let mut k = Vec::with_capacity(16 + a.len() + b.len());
    k.extend_from_slice(b"sys/rel/");
    k.extend_from_slice(kind.as_str().as_bytes());
    k.push(b'/');
    k.extend_from_slice(a.as_bytes());
    k.push(b'#');
    k.extend_from_slice(b.as_bytes());
    k
}

fn rel_art_key(rev: bool, kind: RelationKind, x: &str, y: &str) -> String {
    let mut s = String::with_capacity(12 + x.len() + y.len());
    s.push_str(if rev { "rev/" } else { "rel/" });
    s.push_str(kind.as_str());
    s.push('/');
    s.push_str(x);
    s.push('#');
    s.push_str(y);
    s
}

fn parse_rel_storage_key(s: &str) -> Option<(RelationKind, String, String)> {
    let rest = s.strip_prefix("sys/rel/")?;
    let (kind_str, pair) = rest.split_once('/')?;
    let kind = RelationKind::from_str(kind_str)?;
    let (a, b) = pair.split_once('#')?;
    Some((kind, a.to_string(), b.to_string()))
}

/// Resultado de `persist_meta` (audit-triade V-1): meta ANTERIOR (produtor de
/// resolução), meta NOVA, entidades da meta antiga a remover do índice
/// derivado, e os writes (`sys/version/` + `sys/meta/`) prontos para o MESMO
/// lote do doc. Alias evita `type_complexity` na assinatura.
type PersistedMeta = (
    Option<MemoryMeta>,
    MemoryMeta,
    Vec<String>,
    Vec<(Vec<u8>, Vec<u8>)>,
);

pub struct AiosDatabaseEngine {
    pub art: ArtIndex,
    pub bq: BqFlatIndex,
    /// Índice lexical contextual (#7): textos L2/L3 → termos BM25-style.
    pub lexical: LexicalIndex,
    /// Índice de entidades nomeadas (v1.1.4 item 10, 1-hop): entidade →
    /// storage keys dos docs que a declaram (via `MemoryMeta.entities`).
    /// Derivado (`persist_meta`/`write_meta`/rebuild) — storage `sys/meta/`
    /// é a fonte da verdade. NUNCA extrai entidade do texto: quem fornece é
    /// a camada superior (mesmo contrato do `Embedder`).
    pub entity_index: BTreeMap<String, Vec<String>>,
    /// node_id local para vector clock
    pub node_id: u8,
    pub puts: u64,
    pub gets: u64,
    /// Dimensionalidades (número de f32) dos embeddings indexados no BQ
    /// (v1.1.3 S1): derivado de `payload.len()/4` dos docs L4/L5 — a fonte da
    /// verdade da dim. O recall avisa (em vez de silenciar) quando a query não
    /// casa com NENHUMA dim indexada: 4-dim ≠ 256-dim nunca casa por acidente.
    pub indexed_dims: BTreeSet<usize>,
    /// Soma acumulada dos embeddings por dim + contagem (v1.1.16 ADC-lite):
    /// `corpus_mean(dim)` = média dos vetores L4/L5 vivos, mantida por sessão
    /// (insert soma, delete/overwrite subtrai, rebuild reconstrói). A média
    /// re-expressa a QUERY (`sign(q - mean)`); os bitvecs ficam intactos.
    /// Aproximada por construção (nunca fonte de ranking final — o rescore
    /// FP32 decide); `f64` acumula sem deriva em `no_std`.
    corpus_sums: BTreeMap<usize, (Vec<f64>, u64)>,
    /// Blobs L0/L1 encoded (storage_key → NMD1); não toca Storage até checkpoint.
    ram_l0l1: BTreeMap<String, Vec<u8>>,
    /// Puts L0/L1 que bypassaram Storage (métrica honesty).
    pub ram_puts: u64,
    /// id lógico → storage_key (recall BQ → doc).
    id_to_sk: BTreeMap<u64, String>,
    /// v1.2.1: reverso sk → ids (mesma família do sk_clocks). O delete
    /// precisava varrer o id_to_sk INTEIRO para achar os ids da sk morta —
    /// O(N) por delete. Com o reverso: O(ids do doc) (1 no caso comum;
    /// overwrites reusam a sk com id novo, então pode haver mais de um).
    sk_ids: BTreeMap<String, Vec<u64>>,
    /// (nó, contador do relógio) → storage keys: o vínculo versão CRDT ↔ doc
    /// (a versão N de um nó corresponde aos docs com counter_of(nó) == N).
    /// Base do pull DIRECIONADO por versões faltantes (anti-entropy, P0-7).
    /// Derivado (index_doc/rebuild) — storage = fonte da verdade.
    pub(crate) clock_index: BTreeMap<(u8, u64), Vec<String>>,
    /// v1.2.1 (achado do bench_delete_cost): índice REVERSO sk → clock
    /// entries. O `delete` precisava varrer o `clock_index` INTEIRO para
    /// achar os pares (nó, contador) da sk morta — O(N) por delete, medido
    /// 0,31→1,86 ms/delete com N=5k→20k (linear), ~240× o custo do write.
    /// Com o reverso, o delete consulta O(entries do próprio doc) e remove
    /// do clock_index diretamente. Derivado (index_doc/rebuild/delete) —
    /// invariante: mesmas chaves que o clock_index, direção trocada.
    pub(crate) sk_clocks: BTreeMap<String, Vec<(u8, u64)>>,
    /// Watermark do contador próprio (node_id): máximo contador deste nó em
    /// docs + overflow de metas. Garante `created_tick`/memory_id monotônicos
    /// através de restarts (o NMD1 72B perde o overflow >8 nós).
    own_clock_watermark: u64,
    storage: Box<dyn Storage>,
}

impl AiosDatabaseEngine {
    pub fn new(node_id: u8, storage: Box<dyn Storage>) -> Self {
        AiosDatabaseEngine {
            art: ArtIndex::new(),
            bq: BqFlatIndex::new(),
            lexical: LexicalIndex::new(),
            entity_index: BTreeMap::new(),
            node_id,
            puts: 0,
            gets: 0,
            ram_l0l1: BTreeMap::new(),
            ram_puts: 0,
            id_to_sk: BTreeMap::new(),
            sk_ids: BTreeMap::new(),
            clock_index: BTreeMap::new(),
            sk_clocks: BTreeMap::new(),
            own_clock_watermark: 0,
            indexed_dims: BTreeSet::new(),
            corpus_sums: BTreeMap::new(),
            storage,
        }
    }

    pub fn backend_name(&self) -> &'static str {
        self.storage.name()
    }

    /// MG4: batch cru direto na storage (`put_many`) — usado pelo caminho de
    /// replicação em massa do kernel (mesh RX em batch). Índices NÃO são
    /// tocados (derivados; rebuild cobre depois).
    pub fn storage_put_many(&mut self, items: &[(&[u8], &[u8])]) -> Result<(), SgdbError> {
        self.storage.put_many(items)
    }

    /// Compacta o backend de storage (rewrite do live set). Delega ao trait
    /// `Storage` — backends sem compactação usam o default no-op.
    pub fn storage_compact(&mut self) -> Result<(), SgdbError> {
        self.storage.compact()
    }

    /// O backend aberto tem compactação real? (`Storage::supports_compact`).
    /// O MCP consulta antes de afirmar `compacted:true` (v1.6.2).
    /// AUD-W1-11: estatísticas do recovery do backend (0/false quando o
    /// backend não varre log).
    pub fn storage_recovery_skipped_bytes(&self) -> u64 {
        self.storage.recovery_skipped_bytes()
    }

    pub fn storage_recovery_after_gap(&self) -> bool {
        self.storage.recovery_after_gap()
    }

    /// AUD-W2-08: records válidos lidos depois da lacuna do recovery.
    pub fn storage_recovery_recovered_records(&self) -> u64 {
        self.storage.recovery_recovered_records()
    }

    pub fn storage_supports_compact(&self) -> bool {
        self.storage.supports_compact()
    }

    /// Scan CRU do storage por prefixo (P2-3, `Sgdb::health`/`validate`):
    /// a fonte da verdade é o storage — os índices (ART/BQ/lexical) são
    /// derivados. `no_std`-safe.
    pub fn scan_prefix_storage(&mut self, prefix: &[u8]) -> Result<ScanResult, SgdbError> {
        self.storage.scan_prefix(prefix)
    }

    /// Get CRU do storage por key (P2-3, `Sgdb::validate`): não passa pelo
    /// índice ART nem pelo decode NMD1 — integridade da side-table.
    /// Capacidade do backend (seam v1.4.4): delega ao `Storage` para o
    /// `validate` §7 e para o host que precisa pré-checar espaço antes do write.
    /// `None` = sem teto declarado (arquivo cresce) — ausência DECLARADA.
    pub fn storage_capacity(&mut self) -> Option<u64> {
        self.storage.capacity_bytes()
    }

    /// Bytes em uso (ou `None` = o backend não conta).
    pub fn storage_used(&mut self) -> Option<u64> {
        self.storage.used_bytes()
    }

    pub fn storage_get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>, SgdbError> {
        self.storage.get(key)
    }

    /// Put CRU do storage (P2-3, testes de integridade): bypassa índices —
    /// apenas para simular corrupção/injeção na fonte da verdade.
    #[cfg(test)]
    pub fn storage_put_raw(&mut self, key: &[u8], val: &[u8]) -> Result<(), SgdbError> {
        self.storage.put(key, val)
    }

    /// Put CRU do storage para o ledger de auditoria (v1.1.10 item 5):
    /// `sys/audit/<seq>` não passa por índices derivados (é fonte da verdade,
    /// não doc de memória).
    pub(crate) fn storage_put(&mut self, key: &[u8], val: &[u8]) -> Result<(), SgdbError> {
        self.storage.put(key, val)
    }

    /// Delete CRU do storage (v1.1.24): simétrico a `storage_put`, para
    /// side-tables que NÃO passam por índices derivados (`sys/negative/` do
    /// ledger — remover uma ausência não toca doc, ART, BQ nem lexical).
    pub(crate) fn storage_delete(&mut self, key: &[u8]) -> Result<(), SgdbError> {
        self.storage.delete(key)
    }

    /// Persiste doc: L0/L1 → RAM; demais → Storage (`md/Lx/key`) + indexa.
    /// v0.6: além do NMD1, escreve a side-table `sys/meta/` (identidade +
    /// proveniência) — identidade é ESTÁVEL: um doc já existente na chave
    /// mantém memory_id/source/created (overwrite = mesma memória); um doc
    /// que CHEGA com `meta` (replicação) preserva a identidade do criador.
    /// Put de AUTORIA local (tick do relógio próprio + watermark).
    pub fn put(&mut self, doc: MemoryDoc) -> Result<u64, SgdbError> {
        self.put_inner(doc, true)
    }

    /// Put OPERACIONAL (triagem s413, ISSUE 2): dado de sistema próprio
    /// (`sys/`, `hw/`, config) — indexa como qualquer doc mas NÃO ticka o
    /// relógio próprio nem promove o watermark. O doc não vira "autoria
    /// causal" no CRDT: escrever a mesma key duas vezes no boot não cria
    /// duas versões concorrentes. Semântica de meta: identidade estável
    /// por key (como `put`), mas sem tick — a versão causal do doc é
    /// preservada como veio (ou vazia).
    pub fn put_operational(&mut self, doc: MemoryDoc) -> Result<u64, SgdbError> {
        self.put_inner(doc, false)
    }

    /// Escreve um doc COMPANION do mesmo write lógico SEM tickar o relógio:
    /// reutiliza o contador próprio atual (watermark). Um `remember_semantic`
    /// grava L4+L2 sob a MESMA versão causal — um write lógico = uma versão
    /// (anti-entropy v0.7: `keys_for_clock(node, v)` retorna todos os docs da
    /// memória; sem isso o contador por-put e a versão do CRDT divergem e o
    /// pull direcionado perde docs).
    pub fn put_companion(&mut self, mut doc: MemoryDoc) -> Result<u64, SgdbError> {
        doc.clock
            .set_counter(self.node_id, self.own_clock_watermark);
        self.put_inner(doc, false)
    }

    /// Importação de REPLICAÇÃO (P0-5): `tick_local = false` NÃO incrementa o
    /// relógio próprio nem promove o watermark — o receptor nunca vira
    /// "escritor" de uma memória que não criou (sem inflação causal).
    fn put_inner(&mut self, mut doc: MemoryDoc, tick_local: bool) -> Result<u64, SgdbError> {
        // 11→1: central choke (inverso custo) — valida toda escrita antes de storage/índice,
        // fecha `merge_memories target`/`import`/`remember_episodic` bypass da facade.
        if doc.key.is_empty() || doc.key.len() > crate::limits::MAX_KLEN {
            return Err(SgdbError::Invalid("key length"));
        }
        if doc.payload.len() > crate::limits::MAX_VLEN {
            return Err(SgdbError::Invalid("payload above MAX_VLEN"));
        }
        if doc.layer.carries_embedding() {
            let dim = match &doc.bitvec {
                Some(bv) => bv.len().saturating_mul(64),
                None => doc.payload.len() / 4,
            };
            if dim > crate::limits::MAX_EMBEDDING_DIM {
                return Err(SgdbError::Invalid("embedding above MAX_EMBEDDING_DIM"));
            }
            // Audit-triade A-10: bitvec e payload em dims divergentes são o
            // mecanismo DOCUMENTADO de migração de era (ADR-0007: put cru com
            // bitvec de outra largura + rebuild_indices) — mas o `put` cru é
            // aceito em QUALQUER momento, então um `words_per_vec` travado
            // com payload de outra dim entraria sem sinal nenhum (candidato
            // selecionado por N bits, rescore sobre M floats). O core não
            // recusa (a migração é legítima); AVISA.
            if let Some(bv) = &doc.bitvec {
                let payload_dim = doc.payload.len() / 4;
                // A dim EXATA do bitvec nao e persistida: 1 word cobre 1..=64
                // dims (o BQ preenche). Divergencia de era = bucket diferente.
                if doc.payload.len() >= 4 && era_bucket_diverges(bv.len(), payload_dim) {
                    sgdb_log!(
                        "put: era divergente em {} — bitvec de {} bits vs payload de {} f32 \
                         (migração de era? rode rebuild_indices/era_report)",
                        doc.storage_key(),
                        bv.len().saturating_mul(64),
                        payload_dim
                    );
                }
            }
        }
        if doc.key.contains('#') || doc.key.contains('\0') {
            return Err(SgdbError::Invalid("key contains # or NUL"));
        }
        if doc.key.split('/').any(|p| p == "." || p == "..") {
            return Err(SgdbError::Invalid("key contains . or .."));
        }
        if doc.key.bytes().any(|b| b < 0x20 || b == 0x7F) {
            return Err(SgdbError::Invalid("key contains control"));
        }
        // v1.6.0-fix (auditoria): embedding DECLARADO (bitvec) com payload
        // não-finito envenena o recall — o rescore FP32 vira NaN e o cast
        // `as u32` satura para 0 (score "perfeito" para todo query), e
        // `corpus_add` rejeita o vetor (divergência BQ×corpus permanente no
        // `validate`). A guarda existia só no `remember_semantic`
        // (`check_embedding`); os caminhos crus (`put`/`put_operational`/
        // `import_record`/`merge_remote`) desviavam dela — um peer hostil
        // injetava memória que liderava todo recall. NOTA: de propósito NÃO
        // valida a LARGURA do bitvec aqui — put cru com bitvec de outra
        // largura + `rebuild_indices()` é o mecanismo DOCUMENTADO de
        // migração de era (ADR-0007).
        if doc.bitvec.is_some() && doc.layer.carries_embedding() {
            if let Some(v) = Self::payload_floats(&doc.payload) {
                if v.iter().any(|x| !x.is_finite()) {
                    return Err(SgdbError::Invalid("embedding contains NaN/Inf"));
                }
            }
        }
        if tick_local {
            doc.clock.tick(self.node_id);
            // Monotonia do contador próprio através de overwrites e restarts:
            // clocks frescos (ou com overflow perdido no NMD1) são promovidos
            // acima do watermark — `created_tick`/memory_id nunca regridem.
            let own = doc.clock.counter_of(self.node_id);
            if own <= self.own_clock_watermark {
                doc.clock
                    .set_counter(self.node_id, self.own_clock_watermark.saturating_add(1));
            }
            self.own_clock_watermark = doc.clock.counter_of(self.node_id);
        }

        let id = NEXT_ID.next();
        let sk = doc.storage_key();
        // Regra 4: ART não suporta prefix-key (chave nova que é prefixo de uma
        // existente, ou vice-versa). Guarda na borda: rejeita ANTES de gravar
        // storage/índice — caso contrário o insert_rec grava silenciosamente
        // errado e a chave mais curta fica inacessível.
        if self.art.has_prefix_conflict(&sk) {
            return Err(SgdbError::Invalid(
                "storage key is a prefix of an existing key (ART requires non-prefix keys)",
            ));
        }
        // AUD-W1-02: valida a meta ANTES de gravar qualquer byte. Sem isto um
        // `scope`/`reason` > u16::MAX era truncado no header e a meta ficava
        // ilegivel para sempre (e o doc ja estava no storage).
        if let Some(m) = &doc.meta {
            m.try_encode().map_err(SgdbError::Invalid)?;
        }
        let blob = doc.encode();

        // ADC-lite (AUD-W1-06): le o vetor ANTIGO mas so o subtrai da media
        // DEPOIS do write confirmado. Antes, um `put` que falhava por limite
        // ja tinha tirado o vetor de `corpus_sums` — a media derivava e o
        // estado nao voltava atras.
        let mut old_vec: Option<Vec<f32>> = None;
        if doc.layer.carries_embedding() {
            if let Ok(Some(old)) = self.storage.get(sk.as_bytes()) {
                if let Ok(old_doc) = MemoryDoc::decode(&old) {
                    old_vec = Self::payload_floats(&old_doc.payload);
                }
            }
        }

        // Audit-triade V-1: `persist_meta` valida a meta COMPOSTA e devolve os
        // writes prontos — nada é gravado ali. O doc + `sys/version/` +
        // `sys/meta/` vão num ÚNICO `put_many`, então uma falha de encode ou
        // de storage no meio do lote não deixa doc no storage sem meta (o
        // append-log rola back o lote inteiro, AUD-W1-11).
        let (prior_meta, new_meta, old_entities, meta_writes) =
            self.persist_meta(&sk, &doc, tick_local)?;

        // Audit-triade V-1: doc + `sys/version/` + `sys/meta/` num UNICO
        // `put_many` (RAM: só as metas, o doc fica no tier L0/L1 até o
        // checkpoint). Construção por iterador — zero push pós-criação.
        let ram = is_ram_layer(doc.layer);
        let writes: Vec<(&[u8], &[u8])> = if ram {
            meta_writes
                .iter()
                .map(|(k, v)| (k.as_slice(), v.as_slice()))
                .collect()
        } else {
            core::iter::once((sk.as_bytes(), blob.as_slice()))
                .chain(
                    meta_writes
                        .iter()
                        .map(|(k, v)| (k.as_slice(), v.as_slice())),
                )
                .collect()
        };
        self.storage.put_many(&writes)?;
        if ram {
            self.ram_l0l1.insert(sk.clone(), blob);
            self.ram_puts = self.ram_puts.saturating_add(1);
        }
        if let Some(v) = old_vec {
            self.unnote_vec(&v);
        }
        // Índice derivado de entidades SÓ depois do write confirmado: uma
        // falha de storage não pode deixar entity_index apontando para um doc
        // que não entrou. A lista antiga já veio de `persist_meta`
        // (`old_entities`, capturado antes do match) — zero gets extras, a
        // regra v1.6.0-fix (S1) preservada, só movida para depois do commit.
        self.reindex_entities(&sk, &old_entities, &new_meta);

        // Indice ANTES das side-tables de resolucao: se a resolucao falhar, o
        // doc continua visivel para `recall`/`validate` (sem
        // missing_art_index_entry).
        self.index_doc(id, &doc, &sk);
        // v1.7.0 (chain-of-truth): overwrite de CONHECIMENTO registra a
        // resolucao numa cadeia append-only.
        //
        // MEDIDO (bench_hotpaths, release): incluir L3 custava +27..46% no
        // write L3 (0.013 -> 0.019 ms/op em 10k) — acima do teto de 5% da
        // release. Pela regra do plano ("se >5%, restringir"), a cadeia fica
        // em L4/L5 (conhecimento vetorial, overwrite raro e significativo);
        // L0-L3 saem do caminho quente. Ver docs/BENCHMARKS.md.
        if matches!(
            doc.layer,
            MemoryLayer::L4Semantic | MemoryLayer::L5Procedural
        ) {
            if let Some(prior) = prior_meta {
                if prior.version_id != new_meta.version_id {
                    let tick = doc.clock.counter_of(self.node_id);
                    let reason = alloc::format!(
                        "overwrite of {sk}: version {} supersedes {}",
                        new_meta.version_id,
                        prior.version_id
                    );
                    let rec = crate::memory_doc::ResolutionRecord::new(
                        tick,
                        &new_meta.memory_id,
                        &new_meta.version_id,
                        1,
                        &reason,
                    );
                    let rk = rec.storage_key(&new_meta.memory_id);
                    let rec_bytes = rec.try_encode().map_err(SgdbError::Invalid)?;
                    self.storage.put(rk.as_bytes(), &rec_bytes)?;
                    // AUD-W2-01: mesmo write, dois índices — a cadeia por
                    // memória e o feed por tick.
                    self.put_resolution_index(&rec, &sk)?;
                }
            }
        }
        // Recriacao da mesma key: um tombstone de delecao antigo nao pode
        // mascarar o retorno da memoria no feed incremental. So depois de
        // doc/meta/indice/resolucao confirmados — e com erro propagado.
        self.clear_delete_tombstone(&sk)?;
        self.puts += 1;
        Ok(id)
    }

    /// Escreve/lê `sys/meta/<sk>`. Regra de identidade:
    /// - `(None, None)` — criação: gera memory_id determinístico (slot).
    /// - `(None, Some(d))` — replicado: identidade do remetente viaja.
    /// - `(Some(e), _)` — overwrite: identidade LOCAL vence (memory_id é
    ///   estável por chave); confidence/importance/parents vêm do doc se
    ///   presentes, senão do existente.
    /// - `bump_version` (put local, Phase 3): cada escrita local que muda o
    ///   slot avança `version_id` e registra a versão anterior em
    ///   `parent_ids` — o DAG causal. Import/replicação NÃO bumpa (a versão
    ///   é do criador e viaja na meta).
    fn persist_meta(
        &mut self,
        sk: &str,
        doc: &MemoryDoc,
        bump_version: bool,
    ) -> Result<PersistedMeta, SgdbError> {
        let existing = match self.storage.get(&meta_key(sk)) {
            Ok(Some(b)) => MemoryMeta::decode(&b).ok(),
            _ => None,
        };
        // v1.6.0-fix (auditoria, S1): entidades da meta ANTIGA capturadas
        // antes do match mover `existing` — é a lista exata a remover do
        // entity_index no fim (sem varredura O(E), sem get extra).
        let old_entities: Vec<String> = existing
            .as_ref()
            .map(|e| e.entities.clone())
            .unwrap_or_default();
        // v1.7.0: a meta anterior viaja para o produtor de resolucao — uma
        // leitura so, no mesmo lugar que ja lia.
        let prior_meta = existing.clone();
        let tick = doc.clock.counter_of(self.node_id);
        let mut m = match (existing, doc.meta.clone()) {
            (Some(e), d) if bump_version => {
                let mut mm = e;
                let new_vid = generate_memory_id(self.node_id, tick, doc.layer, &doc.key);
                if new_vid != mm.version_id {
                    // a versão anterior vira parent (linhagem causal)
                    if !mm.parent_ids.contains(&mm.version_id) {
                        mm.parent_ids.push(mm.version_id.clone());
                        // Janela de ancestralidade (fix AI-user audit): a meta é
                        // re-encoda e re-grava A CADA put — sem teto, o custo
                        // cresce O(turns²) no caminho overwrite (last_user/
                        // last_asst). `trim_parent_ids` aplica a janela nos tres
                        // ramos (AUD-W1-05); o historico completo permanece em
                        // sys/version/.
                    }
                    mm.version_id = new_vid;
                }
                if let Some(dd) = d {
                    mm.confidence = dd.confidence;
                    mm.importance = dd.importance;
                    for p in dd.parent_ids {
                        if !mm.parent_ids.contains(&p) {
                            mm.parent_ids.push(p);
                        }
                    }
                }
                mm
            }
            (Some(e), Some(d)) => {
                let mut mm = e;
                mm.confidence = d.confidence;
                mm.importance = d.importance;
                for p in d.parent_ids {
                    if !mm.parent_ids.contains(&p) {
                        mm.parent_ids.push(p);
                    }
                }
                mm
            }
            (Some(e), None) => e,
            (None, Some(d)) => d,
            (None, None) => {
                let mid = generate_memory_id(self.node_id, tick, doc.layer, &doc.key);
                MemoryMeta {
                    memory_id: mid.clone(),
                    version_id: mid, // 1ª versão do slot: versão == slot
                    source: self.node_id,
                    confidence: 1.0,
                    importance: doc.layer.default_importance(),
                    created_tick: tick,
                    parent_ids: Vec::new(),
                    clock_overflow: Vec::new(),
                    last_reinforced: 0,
                    scope: String::new(),
                    entities: Vec::new(),
                    content_type: None,
                    scope_dims: crate::memory_doc::ScopeDims::new(),
                    model_id: String::new(),
                    authority: 0,
                }
            }
        };
        // AUD-W1-05: TODOS os ramos, nao so o bump_version.
        trim_parent_ids(&mut m);
        // overflow do relógio dinâmico persiste com a meta (o NMD1 não guarda)
        m.clock_overflow = doc.clock.overflow.clone();
        // índice reverso: version_id → (chave + meta da PRÓPRIA versão)
        let vid = m.version_id.clone();
        // Serializa (e valida) ANTES de qualquer write: um meta inválido não
        // pode deixar half-state no storage (AUD-W1-02).
        let meta_bytes = m.try_encode().map_err(SgdbError::Invalid)?;
        // Audit-triade V-1: NADA é gravado aqui. Os writes (`sys/version/` +
        // `sys/meta/`) voltam como lote para o caller, que os envia JUNTOS com
        // o doc num único `put_many` — uma falha de encode ou de storage no
        // meio do lote não pode deixar doc no storage sem meta (FileStorage
        // rola back o lote inteiro, AUD-W1-11). O `reindex_entities` também
        // sai daqui: índice derivado só depois do write confirmado.
        let writes: Vec<(Vec<u8>, Vec<u8>)> = alloc::vec![
            (version_key(&vid), encode_version_entry(sk, &m)?),
            (meta_key(sk), meta_bytes),
        ];
        Ok((prior_meta, m, old_entities, writes))
    }

    /// Re-indexa as entidades de `sk` no `entity_index` (derivado da meta —
    /// storage `sys/meta/` é a fonte da verdade). Remove SÓ as entidades da
    /// meta ANTIGA (`old_entities`) e adiciona as da nova — v1.6.0-fix
    /// (auditoria, S1): o caminho antigo varria TODAS as entradas do índice
    /// por put/write_meta (O(E)); a v1.2.1 já tinha matado o mesmo O(N) no
    /// DELETE (`remove_entities_exact`) e a regra única agora chegou ao write
    /// path. Entradas órfãs de migração (fora da meta antiga) são cobertas
    /// pelo rebuild (índice derivado).
    pub fn reindex_entities(&mut self, sk: &str, old_entities: &[String], m: &MemoryMeta) {
        self.remove_entities_exact(sk, old_entities);
        for e in &m.entities {
            if e.is_empty() {
                continue;
            }
            let entry = self.entity_index.entry(e.clone()).or_default();
            if !entry.iter().any(|k| k == sk) {
                entry.push(String::from(sk));
            }
        }
    }

    /// v1.2.1 (delete O(1)): remove `sk` SÓ das entradas declaradas em
    /// `entities` (a meta da própria memória — fonte exata). O caminho antigo
    /// varria TODAS as entidades do índice por delete; com a lista exata o
    /// custo é O(entities da sk). Entidades vindo de reindex/migração que
    /// não estão na lista são cobertas pelo rebuild (índice derivado).
    pub(crate) fn remove_entities_exact(&mut self, sk: &str, entities: &[String]) {
        for e in entities {
            if let Some(keys) = self.entity_index.get_mut(e) {
                keys.retain(|k| k != sk);
                if keys.is_empty() {
                    self.entity_index.remove(e);
                }
            }
        }
    }

    /// Lê `sys/meta/<sk>` (None = sem metadados: registro pré-v0.6).
    pub fn read_meta(&mut self, sk: &str) -> Option<MemoryMeta> {
        self.read_meta_checked(sk).ok().flatten()
    }

    /// Variante fallible para rotas de leitura que não podem confundir falha
    /// de storage/corrupção com ausência de metadados.
    pub(crate) fn read_meta_checked(&mut self, sk: &str) -> Result<Option<MemoryMeta>, SgdbError> {
        match self.storage.get(&meta_key(sk))? {
            Some(bytes) => MemoryMeta::decode(&bytes)
                .map(Some)
                .map_err(|_| SgdbError::Corrupt),
            None => Ok(None),
        }
    }

    pub fn write_meta(&mut self, sk: &str, m: &MemoryMeta) -> Result<(), SgdbError> {
        self.materialize_ram_doc(sk)?;
        // AUD-W1-05: `add_parents`/`set_scope`/... chegam por aqui; sem a
        // janela, `try_encode` recusaria (ou o blob cresceria sem teto).
        let mut bounded = m.clone();
        trim_parent_ids(&mut bounded);
        // v1.6.0-fix (auditoria, S1): a meta ANTIGA é lida ANTES do put —
        // depois dele o disco já tem a meta nova e a lista de entidades a
        // remover sumia (pegue pela suíte: `set_entities` deixava órfã no
        // índice). O get barato substitui a varredura O(E) do caminho antigo.
        let old = self.read_meta_checked(sk)?;
        let meta_bytes = bounded.try_encode().map_err(SgdbError::Invalid)?;
        self.storage.put(&meta_key(sk), &meta_bytes)?;
        let old_entities: Vec<String> = old.map(|e| e.entities).unwrap_or_default();
        self.reindex_entities(sk, &old_entities, m);
        Ok(())
    }

    /// Cria um ResolutionRecord se houver conhecimento concomitante para a mesma key.
    ///\n
    /// Phase 4: Quando um novo doc é gravado em uma key que já existe, um
    /// ResolutionRecord é automaticamente gerado em `sys/resolution/<memory_id>`
    /// documentando a resolução. O doc original permanece (append-only), e o
    /// novo registro valida qual versão é a melhor/mais corrente.
    ///\n
    /// Lógica: se a key já tem um registro de memória existente, geramos um
    /// ResolutionRecord com o tick atual como winner, a memory_id/version_id da
    /// versão anterior como o 'perdedor', lost_votes=1 e um reason descrevendo
    /// a resolução. Se já existir um ResolutionRecord para esta key, este método
    /// não sobrescreve — ele apenas registra o novo tick como parte da chain.
    ///\n
    /// Backward compatible: se o host não suportar ResolutionRecord, ele pode
    /// ignorar sys/resolution/; os tombstones sys/deltomb/ continuam funcionando.
    #[allow(dead_code)]
    fn create_resolution_record_if_concurrent(
        &mut self,
        doc: &MemoryDoc,
        _tick_local: bool,
    ) -> Result<(), SgdbError> {
        let sk = doc.storage_key();
        // Verifica se já existe um doc nesta key (ignorando tombstones de deleção)
        match self.storage.get(sk.as_bytes()) {
            Ok(Some(_)) => {
                // Já existe um doc nesta key — criar ResolutionRecord
                let existing_meta = self.read_meta(&sk);
                let our_tick = doc.clock.counter_of(self.node_id);
                let existing_meta_clone = existing_meta.clone();
                let our_memory_id = existing_meta
                    .map(|m| m.memory_id.clone())
                    .unwrap_or_default();
                let our_version_id = existing_meta_clone
                    .map(|m| m.version_id.clone())
                    .unwrap_or_default();

                // Se ainda não há um ResolutionRecord para esta key, criar um
                let resolution_sk = format!("sys/resolution/{}", our_memory_id);
                let existing_resolution: Option<ResolutionRecord> =
                    match self.storage.get(resolution_sk.as_bytes()) {
                        Ok(Some(b)) => ResolutionRecord::decode(&b).ok(),
                        _ => None,
                    };

                // Se ainda não há um ResolutionRecord, crie um
                if existing_resolution.is_none() {
                    let mut reason = String::new();
                    reason.push_str("Concurrent knowledge for key ");
                    reason.push_str(&sk);
                    reason.push_str(": new tick ");
                    reason.push_str(&our_tick.to_string());
                    reason.push_str(" wins over previous ");
                    reason.push_str(&our_version_id);

                    let resolution = ResolutionRecord::new(
                        our_tick,
                        &our_memory_id,
                        &our_version_id,
                        1, // lost_votes: 1 version lost
                        &reason,
                    );
                    let blob = resolution.try_encode().map_err(SgdbError::Invalid)?;
                    self.storage.put(resolution_sk.as_bytes(), &blob)?
                }
            }
            Ok(None) => {
                // Não existe doc antigo; nada a resolver
            }
            Err(e) => return Err(e),
        }
        Ok(())
    }

    /// Side-table PERSISTENTE implica doc PERSISTENTE (v1.4.4).
    ///
    /// `sys/*` vai para o storage na hora; o doc de L0/L1 vive no tier RAM ate
    /// o `checkpoint_l0l1`. Sem promover o doc, a side-table sobrevivia ao
    /// restart e o doc nao — `validate` acusava "side-table targets missing
    /// doc" para uma escrita legitima. Custa 1 write no momento da side-table
    /// e mata a classe inteira do bug (achado pelo hot test com
    /// `remember(author=system, layer=L1)` + `set_authority`).
    fn materialize_ram_doc(&mut self, sk: &str) -> Result<(), SgdbError> {
        if let Some(blob) = self.ram_l0l1.remove(sk) {
            self.storage.put(sk.as_bytes(), &blob)?;
        }
        Ok(())
    }

    /// Meta da memória em `sk` (None = sem doc OU registro pré-v0.6).
    pub fn meta(&mut self, sk: &str) -> Result<Option<MemoryMeta>, SgdbError> {
        Ok(self.read_meta(sk))
    }

    /// Deleta uma side-table cognitiva de `sk` do storage cru
    /// (`sys/meta/` | `sys/state/` | `sys/validity/`). Usado pelo rollback de
    /// auditoria (v1.1.10 item 5) para remover metadados de memórias criadas
    /// DEPOIS do checkpoint — payloads permanecem (ADD-only).
    pub(crate) fn delete_side_key(&mut self, kind: &[u8], sk: &str) -> Result<(), SgdbError> {
        let mut k = Vec::with_capacity(kind.len() + sk.len());
        k.extend_from_slice(kind);
        k.extend_from_slice(sk.as_bytes());
        self.storage.delete(&k)
    }

    /// Métricas de auditoria: último seq do ledger (`None` = ledger vazio).
    pub(crate) fn audit_last_seq(&mut self) -> Result<Option<u64>, SgdbError> {
        let rows = self.storage.scan_prefix(b"sys/audit/")?;
        let mut last = None;
        for (k, _) in rows {
            if let Some(s) = crate::audit::audit_seq_from_key(&k) {
                last = Some(last.map(|l: u64| l.max(s)).unwrap_or(s));
            }
        }
        Ok(last)
    }

    /// Escopo EFETIVO de uma storage key (v1.1.4 item 8): lê a meta própria;
    /// se vazia e a key é um companion `/L2/`, resolve o scope do primário
    /// `/L4/`/`/L5/`/`/L3/` do mesmo id (a meta do companion não carrega
    /// scope — quem o carrega é o doc dono do conteúdo). `""` = global.
    ///
    /// As DUAS variantes (legado e `ScopeDims`) derivam do mesmo traversal —
    /// ver [`Self::resolve_scope_meta`].
    pub fn effective_scope(&mut self, sk: &str) -> String {
        self.effective_scope_checked(sk).unwrap_or_default()
    }

    pub(crate) fn effective_scope_checked(&mut self, sk: &str) -> Result<String, SgdbError> {
        Ok(self
            .resolve_scope_meta_checked(sk, |m| (!m.scope.is_empty()).then(|| m.scope.clone()))?
            .unwrap_or_default())
    }

    /// Escopo multi-dim EFETIVO (v1.1.14): mesma regra do companion que
    /// `effective_scope`, mas sobre `ScopeDims`. Legado `scope!=""` com dims
    /// vazias já foi mapeado para `user` no decode — aqui basta herdar.
    pub fn effective_scope_dims(&mut self, sk: &str) -> crate::memory_doc::ScopeDims {
        self.effective_scope_dims_checked(sk).unwrap_or_default()
    }

    pub(crate) fn effective_scope_dims_checked(
        &mut self,
        sk: &str,
    ) -> Result<crate::memory_doc::ScopeDims, SgdbError> {
        Ok(self
            .resolve_scope_meta_checked(sk, |m| {
                if !m.scope_dims.is_global() {
                    Some(m.scope_dims.clone())
                } else if !m.scope.is_empty() {
                    Some(crate::memory_doc::ScopeDims {
                        user: m.scope.clone(),
                        agent: String::new(),
                        app: String::new(),
                        run: String::new(),
                    })
                } else {
                    None
                }
            })?
            .unwrap_or_default())
    }

    /// Traversal ÚNICO por trás de `effective_scope` e `effective_scope_dims`:
    /// a meta do próprio `sk` primeiro; se ela não produz valor e a key é um
    /// companion `/L2/<id>`, os primários de fato do mesmo id na ordem de
    /// `FACT_LAYER_PREFIXES` (L4→L5→L3). `extract` devolve `Some` quando a
    /// meta carrega o escopo que o caller busca (scope legado vs `ScopeDims`)
    /// e `None` quando ela não responde — aí tenta a próxima candidata.
    ///
    /// Antes a ordem de primários e o "companion herda do dono" estavam
    /// DIGITADOS DUAS VEZES (uma por variante); a divergência entre elas é
    /// exatamente o bug que este helper fecha (lição v1.1.25/v1.1.26).
    fn resolve_scope_meta_checked<T>(
        &mut self,
        sk: &str,
        extract: impl Fn(&MemoryMeta) -> Option<T>,
    ) -> Result<Option<T>, SgdbError> {
        if let Some(m) = self.read_meta_checked(sk)? {
            if let Some(v) = extract(&m) {
                return Ok(Some(v));
            }
        }
        if let Some(rest) = sk.strip_prefix("md/L2/") {
            for prim in crate::ctype::FACT_LAYER_PREFIXES {
                if let Some(m) = self.read_meta_checked(&format!("{prim}{rest}"))? {
                    if let Some(v) = extract(&m) {
                        return Ok(Some(v));
                    }
                }
            }
        }
        Ok(None)
    }

    /// Resolve um `version_id` à (storage key, meta DAQUELA VERSÃO) — DAG
    /// causal, base de `Sgdb::lineage`. Derivado de `sys/version/` (escrito
    /// no persist_meta, reconstruído no rebuild). `None` = versão não
    /// indexada (ex: antepassado cujo índice não sobreviveu a rebuild).
    pub fn version_record(&mut self, vid: &str) -> Result<Option<(String, MemoryMeta)>, SgdbError> {
        match self.storage.get(&version_key(vid))? {
            Some(b) => Ok(decode_version_entry(&b)),
            None => Ok(None),
        }
    }

    /// Varre TODAS as versões indexadas `sys/version/` (v0.9 — filhos no
    /// `explain`). Derivado; determinístico (ordenado por vid).
    pub fn scan_versions(&mut self) -> Result<Vec<(String, String, MemoryMeta)>, SgdbError> {
        let mut out = Vec::new();
        let rows = self.storage.scan_prefix(b"sys/version/")?;
        for (k, bytes) in rows {
            let vid = String::from_utf8_lossy(&k[12..]).into_owned(); // strip sys/version/
            if let Some((sk, m)) = decode_version_entry(&bytes) {
                out.push((vid, sk, m));
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(out)
    }

    /// Anexa `parent_ids` à meta de `sk` (linhagem causal, idempotente).
    /// Garante meta se o registro for pré-v0.6.
    pub fn add_parents(&mut self, sk: &str, parents: &[String]) -> Result<(), SgdbError> {
        let mut m = self.ensure_meta(sk)?;
        for p in parents {
            if !m.parent_ids.contains(p) {
                m.parent_ids.push(p.clone());
            }
        }
        self.write_meta(sk, &m)
    }

    /// Garante meta para `sk` (migração de registros pré-v0.6: cria
    /// identidade determinística a partir do doc). Err se o doc não existe.
    ///
    /// REGRA ÚNICA de "o doc existe?" (v1.4.4): o tier RAM (`ram_l0l1`, L0/L1
    /// até o `checkpoint_l0l1`) É storage para efeitos de existência. Antes
    /// esta regra vivia duplicada: `ensure_meta` olhava o RAM e o `validate`
    /// olhava só `storage` — então uma side-table legítima em memória (meta de
    /// um L1 escrito no boot) era reportada como órfã. Regra copiada em N
    /// lugares diverge; a N-ésima foi o `validate`.
    pub fn doc_exists(&mut self, sk: &str) -> Result<bool, SgdbError> {
        Ok(self.ram_l0l1.contains_key(sk) || self.storage.get(sk.as_bytes())?.is_some())
    }
    pub fn ensure_meta(&mut self, sk: &str) -> Result<MemoryMeta, SgdbError> {
        if let Some(m) = self.read_meta(sk) {
            return Ok(m);
        }
        let exists = self.doc_exists(sk)?;
        if !exists {
            return Err(SgdbError::NotFound(
                "no memory at key (use the full canonical storage key, e.g. md/L4/<key> — remember returns it)",
            ));
        }
        let doc = self
            .get_by_storage_key(sk)?
            .ok_or(SgdbError::NotFound(
                "no memory at key (use the full canonical storage key, e.g. md/L4/<key> — remember returns it)",
            ))?;
        let tick = doc.clock.counter_of(self.node_id);
        let mid = generate_memory_id(self.node_id, tick, doc.layer, &doc.key);
        let m = MemoryMeta {
            memory_id: mid.clone(),
            version_id: mid, // migração: 1ª versão = slot
            source: self.node_id,
            confidence: 1.0,
            importance: doc.layer.default_importance(),
            created_tick: tick,
            parent_ids: Vec::new(),
            clock_overflow: doc.clock.overflow.clone(),
            last_reinforced: 0,
            scope: String::new(),
            entities: Vec::new(),
            content_type: None,
            scope_dims: crate::memory_doc::ScopeDims::new(),
            model_id: String::new(),
            authority: 0,
        };
        // índice reverso também é derivado na migração (DAG consultável)
        self.storage
            .put(&version_key(&m.version_id), &encode_version_entry(sk, &m)?)?;
        self.write_meta(sk, &m)?;
        Ok(m)
    }

    /// Flush L0/L1 RAM → Storage. Honesty: sem isto, reboot perde L0/L1.
    /// MG4: via `put_many` — backends batched (TickvLite do OS, FileStorage)
    /// gravam N records com 1 lock/`write_all` + GC adiado; o default do trait
    /// degrada para N× `put` em backends sem override (mesma semântica).
    pub fn checkpoint_l0l1(&mut self) -> Result<usize, SgdbError> {
        let items: Vec<(&[u8], &[u8])> = self
            .ram_l0l1
            .iter()
            .map(|(sk, blob)| (sk.as_bytes(), blob.as_slice()))
            .collect();
        self.storage.put_many(&items)?;
        Ok(items.len())
    }

    /// Pós-checkpoint: drop arena RAM (docs já no Storage sob `md/L0|L1/…`).
    pub fn prune_ram_l0l1(&mut self) -> usize {
        let n = self.ram_l0l1.len();
        self.ram_l0l1.clear();
        n
    }

    fn index_doc(&mut self, id: u64, doc: &MemoryDoc, sk: &str) {
        // AUD-W1-08: um doc vivo = UM id no BQ. O overwrite (mesma key)
        // insere um id novo; sem remover o antigo, o pool de recall crescia
        // com o churn e `validate` acusava drift permanentemente.
        if let Some(old_ids) = self.sk_ids.remove(sk) {
            for old in &old_ids {
                self.id_to_sk.remove(old);
            }
            if !old_ids.is_empty() {
                self.bq.retain(|cand| !old_ids.contains(&cand));
            }
        }
        self.id_to_sk.insert(id, String::from(sk));
        self.sk_ids.insert(String::from(sk), alloc::vec![id]);
        // vínculo versão CRDT ↔ doc: para cada (nó, contador) do relógio.
        // O REVERSO (sk → entries) é preenchido junto — delete O(1).
        let entries = doc.clock.entries();
        // v1.7.0 (open): uma alocacao, nao duas — `entries` vai direto para o
        // reverso depois de alimentar o `clock_index`.
        for &(n, c) in &entries {
            let e = self.clock_index.entry((n, c)).or_default();
            if !e.iter().any(|k| k == sk) {
                e.push(String::from(sk));
            }
        }
        self.sk_clocks.insert(String::from(sk), entries);
        // path lexical (#7): textos L2/L3 alimentam o índice BM25-style
        match doc.layer {
            MemoryLayer::L2EpisodicShort | MemoryLayer::L3EpisodicLong => {
                if let Ok(text) = core::str::from_utf8(&doc.payload) {
                    self.lexical.add(sk, text);
                }
            }
            _ => {}
        }
        match doc.layer {
            MemoryLayer::L0Sensory
            | MemoryLayer::L1Working
            | MemoryLayer::L2EpisodicShort
            | MemoryLayer::L3EpisodicLong => {
                self.art.insert(sk, id);
            }
            MemoryLayer::L4Semantic | MemoryLayer::L5Procedural => {
                if let Some(ref bv) = doc.bitvec {
                    self.bq.insert(id, bv.clone());
                    // S1: só embeddings DECLARADOS (bitvec) alimentam a detecção
                    // de dim. payload.len()/4 = dim f32 (remember_semantic grava
                    // o embedding no payload). Docs com payload de TEXTO (sem
                    // bitvec) NÃO contam — texto re-interpretado como f32 é
                    // ruído, não dimensionalidade.
                    if doc.payload.len() >= 4 {
                        self.indexed_dims.insert(doc.payload.len() / 4);
                        // ADC-lite: a média do corpus alimenta o segundo path
                        // de candidatos (`sign(q - mean)`); bitvecs intactos.
                        if let Some(v) = Self::payload_floats(&doc.payload) {
                            self.note_vec(&v);
                        }
                    }
                }
                // v1.7.4 (Opção A, follow-up da auditoria): L4/L5 SEM bitvec =
                // "semanticização pendente" (o lifecycle L3→L4 cria o doc com
                // o TEXTO do fato e bitvec=None) — NÃO entra no BQ, NÃO polui
                // o corpus_sums. O ramo anterior reinterpretava os bytes do
                // texto como f32 ("embedding fantasma": lixo no pool vetorial
                // + média ADC-lite enviesada + `payload_type=Embedding` que
                // não existe). O texto pendente volta ao pool pelo
                // `backfill_helper` (re-embed → put com bitvec). O core nunca
                // gera representação semântica.
                self.art.insert(sk, id);
            }
            MemoryLayer::L6Reserved | MemoryLayer::L7Identity => {
                self.art.insert(sk, id);
            }
        }
    }

    /// Reconstrói ART/BQ a partir de keys Storage `md/*` (pós-remount).
    /// Retorna o número de docs reindexados; propaga erro de scan (P1 —
    /// recovery observável: storage ilegível NÃO abre "ready" silencioso).
    pub fn rebuild_indices_from_storage(&mut self) -> Result<usize, SgdbError> {
        self.art.clear();
        self.bq.clear();
        self.lexical = LexicalIndex::new();
        self.entity_index.clear();
        self.id_to_sk.clear();
        self.clock_index.clear();
        self.sk_clocks.clear();
        self.sk_ids.clear();
        self.indexed_dims.clear();
        self.corpus_sums.clear();
        // watermark reconstruído do storage (docs = fonte da verdade)
        self.own_clock_watermark = 0;
        // v1.7.5-fix (campanha adversarial): os docs vivos (RAM + storage)
        // alimentam a checagem de órfãs no fim do rebuild.
        let mut md_keys: alloc::collections::BTreeSet<String> =
            self.ram_l0l1.keys().cloned().collect();
        // Reindex RAM L0/L1 first (logical ids fresh)
        let mut n = 0usize;
        let ram_keys: Vec<(String, Vec<u8>)> = self
            .ram_l0l1
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for (sk, bytes) in ram_keys {
            if let Ok(doc) = MemoryDoc::decode(&bytes) {
                let id = NEXT_ID.next();
                self.index_doc(id, &doc, &sk);
                n += 1;
                let own = doc.clock.counter_of(self.node_id);
                if own > self.own_clock_watermark {
                    self.own_clock_watermark = own;
                }
            }
        }
        // v1.7.0 (open P1): varredura por VISITA — o backend empresta `(k, v)`
        // do proprio mapa e o decode acontece sem clonar todos os docs. O
        // storage sai por `mem::replace` so durante a varredura porque o
        // closure precisa de `&mut self` para indexar; InMemory e placeholder.
        let mut storage =
            core::mem::replace(&mut self.storage, Box::new(crate::storage::InMemory::new()));
        let scan = storage.scan_prefix_visit(b"md/", &mut |sk_bytes, bytes| {
            let sk = String::from_utf8_lossy(sk_bytes).into_owned();
            if self.ram_l0l1.contains_key(&sk) {
                return Ok(());
            }
            if let Ok(doc) = MemoryDoc::decode(bytes) {
                let id = NEXT_ID.next();
                self.index_doc(id, &doc, &sk);
                md_keys.insert(sk.clone());
                n += 1;
                // watermark: contador proprio nos docs (72B fixos)
                let own = doc.clock.counter_of(self.node_id);
                if own > self.own_clock_watermark {
                    self.own_clock_watermark = own;
                }
            }
            Ok(())
        });
        self.storage = storage;
        scan?;
        // watermark também cobre o overflow (metas `sys/meta/`): um contador
        // próprio além do 8º nó não sobrevive no NMD1, mas persiste na meta
        let meta_keys = self.storage.scan_prefix(b"sys/meta/")?;
        // v1.7.5-fix (campanha adversarial, bit-flip @11265): o recovery
        // gap-aware (AUD-W1-11/12) PULA o record corrompido e CONTINUA (sem
        // truncar) — o DOC pode cair fora do mapa enquanto a `sys/meta/` dele
        // (record separado, gravado depois) sobrevive → side-table órfã no
        // open ("side-table targets missing doc"). O open sanitiza: a
        // side-table morre com o doc (mesma regra do `purge_slot`). L0/L1
        // volátil: doc não-flushed no restart = memória morta → a meta deles
        // também é órfã (removida; o gap fica registrado em
        // `recovery_skipped_bytes`/`recovery_after_gap` — observabilidade
        // honesta, decisão do host).
        let mut orphans_removed = 0usize;
        let mut orphans_failed = 0usize;
        for (mk, bytes) in meta_keys {
            let sk_meta = String::from_utf8_lossy(&mk[9..]).into_owned();
            if !md_keys.contains(&sk_meta) {
                // v1.7.6-fix: `let _ =` em cada delete contava a órfã como
                // "sanitizada" mesmo quando o storage recusava — log que mente
                // sobre o estado (a órfã volta no próximo open). Agora o
                // contador separa removida de falha.
                let mut failed = false;
                for key in [
                    meta_key(&sk_meta),
                    state_key(&sk_meta),
                    validity_key(&sk_meta),
                    ttl_key(&sk_meta),
                    event_key(&sk_meta),
                ] {
                    if self.storage.delete(&key).is_err() {
                        failed = true;
                    }
                }
                if failed {
                    orphans_failed += 1;
                } else {
                    orphans_removed += 1;
                }
                continue; // não alimenta índices derivados
            }
            if let Ok(m) = MemoryMeta::decode(&bytes) {
                for &(n, c) in &m.clock_overflow {
                    if n == self.node_id && c > self.own_clock_watermark {
                        self.own_clock_watermark = c;
                    }
                }
                // AUD-W1-09: o overflow da meta também entra no índice
                // versão↔doc; sem isto, após restart, docs com contador
                // além do 8º nó sumiam de `export_delta`/`keys_for_clock`.
                let overflow = m.clock_overflow.clone();
                self.index_clock_entries(&sk_meta, &overflow);
                // AUD-W2-02: NADA de reescrever `sys/version/` aqui. A
                // entrada nasce no put/import (`persist_meta`/`ensure_meta`);
                // reabrir um DB consistente tem de ser read-only — senão cada
                // restart anexa N records ao log append-only.
                // índice de entidades (derivado, reconstruível; índice
                // recém-limpo → nada a remover, old = [])
                self.reindex_entities(&sk_meta, &[], &m);
            }
        }
        if orphans_removed > 0 {
            crate::sgdb_log!(
                "rebuild: {orphans_removed} side-table(s) órfã(s) sanitizada(s) (recovery gap-aware perdeu o doc; meta sobreviveu)"
            );
        }
        if orphans_failed > 0 {
            crate::sgdb_log!(
                "rebuild: {orphans_failed} side-table(s) órfã(s) NAO removida(s) (delete recusado; voltam no proximo open)"
            );
        }
        // relações L6 (v0.8): side-table → índice ART forward+reverse
        let rel_keys = self.storage.scan_prefix(b"sys/rel/")?;
        for (rk, _) in rel_keys {
            let s = String::from_utf8_lossy(&rk).into_owned();
            if let Some((kind, a, b)) = parse_rel_storage_key(&s) {
                self.art.insert(&rel_art_key(false, kind, &a, &b), 0);
                self.art.insert(&rel_art_key(true, kind, &b, &a), 0);
            }
        }
        Ok(n)
    }

    // ── Fast-mount por snapshot IDX1 (v1.1.29, ADR-0009 §3) ─────────────

    /// Chave canônica do snapshot de índice (side-table derivada).
    pub const IDX_SNAPSHOT_KEY: &'static str = "sys/idx/snapshot";

    /// Marcador de FECHAMENTO LIMPO do snapshot (2026-12-05).
    ///
    /// O mount do snapshot NÃO valida que ele está atual em relação ao
    /// storage (é o preço do fast-mount). Sem marcador, um restart após
    /// crash/writes não persistidos montava um índice mais velho e o
    /// `validate` acusava "doc missing from ART index" (hot test).
    ///
    /// Contrato: qualquer `open` grava `dirty`; só um encerramento LIMPO
    /// (depois do persist final) grava `clean`. Mount exige `clean`
    /// (ausente = dirty, conservador).
    pub const IDX_SNAPSHOT_STATE_KEY: &'static str = "sys/idx/snapshot/state";
    pub const IDX_SNAPSHOT_DIRTY: &'static [u8] = b"dirty";
    pub const IDX_SNAPSHOT_CLEAN: &'static [u8] = b"clean";

    /// Marca o snapshot como NÃO confiável (chamado no open). Falha é
    /// log-only: se o storage não aceita escrita, nenhum doc novo entra e o
    /// snapshot antigo continua válido.
    pub fn mark_index_snapshot_dirty(&mut self) {
        if self
            .storage
            .put(
                Self::IDX_SNAPSHOT_STATE_KEY.as_bytes(),
                Self::IDX_SNAPSHOT_DIRTY,
            )
            .is_err()
        {
            crate::sgdb_log!("idx snapshot: falha ao marcar dirty (storage read-only?)");
        }
    }

    /// Marca o snapshot como CONFIÁVEL (só depois do persist final, num
    /// encerramento limpo). Erro sobe: mentir "clean" habilitaria um mount
    /// velho.
    pub fn mark_index_snapshot_clean(&mut self) -> Result<(), SgdbError> {
        self.storage.put(
            Self::IDX_SNAPSHOT_STATE_KEY.as_bytes(),
            Self::IDX_SNAPSHOT_CLEAN,
        )
    }

    /// Coleta o estado derivado ATUAL como `IndexSnapshot` (sem tocar storage).
    /// O fingerprint vai dentro — é o oráculo do mount (ADR-0011).
    pub fn collect_index_snapshot(&self) -> crate::idx_snapshot::IndexSnapshot {
        use crate::idx_snapshot::IndexSnapshot;
        IndexSnapshot {
            art_keys: self
                .art
                .scan_prefix("")
                .into_iter()
                .map(|(k, _)| k)
                .collect(),
            entity_index: self
                .entity_index
                .iter()
                .map(|(e, ks)| {
                    let mut sorted: Vec<String> = ks.clone();
                    sorted.sort();
                    (e.clone(), sorted)
                })
                .collect(),
            indexed_dims: self.indexed_dims.iter().copied().collect(),
            corpus_counts: self
                .corpus_sums
                .iter()
                .map(|(&d, &(_, c))| (d, c))
                .collect(),
            bq_words_per_vec: self.bq.words_per_vec as u32,
            bq_live: self
                .bq
                .ids
                .iter()
                .filter(|id| self.id_to_sk.contains_key(id))
                .count() as u64,
            fingerprint: self.index_fingerprint(),
            written_at: 0, // caller preenche com o clock do host
            lexical_postings: self.lexical.snapshot_postings(),
            lexical_doc_len: self.lexical.snapshot_doc_len(),
            lexical_n_docs: self.lexical.len() as u32,
            // v2 (AUD-W1-04): relógio próprio + vínculos versão↔doc viajam
            // no snapshot; sem eles o mount abria com watermark 0.
            own_clock_watermark: self.own_clock_watermark,
            clock_index: self
                .clock_index
                .iter()
                .map(|(&(n, c), sks)| (n, c, sks.clone()))
                .collect(),
            bq_entries: {
                let w = self.bq.words_per_vec;
                self.bq
                    .ids
                    .iter()
                    .enumerate()
                    .filter_map(|(i, id)| {
                        let sk = self.id_to_sk.get(id)?;
                        let off = (i * w).min(self.bq.flat.len());
                        let end = (off + w).min(self.bq.flat.len());
                        Some((sk.clone(), self.bq.flat[off..end].to_vec()))
                    })
                    .collect()
            },
        }
    }

    /// Persiste o snapshot ATUAL em `sys/idx/snapshot`. Chamado depois
    /// de um rebuild/put/checkout que deixou o índice canônico. `now` entra no
    /// blob para o host medir staleness (não é usado para validação — o
    /// fingerprint é).
    pub fn persist_index_snapshot(&mut self, now: u64) -> Result<(), SgdbError> {
        let mut snap = self.collect_index_snapshot();
        snap.written_at = now;
        let blob = snap.encode();
        // v1.2.0 (c): blob único estourava o MAX_VLEN (1 MiB) em ~7k writes.
        // IDX2: header em `sys/idx/snapshot` + chunks em `sys/idx/snapshot/p/
        // <NNNN>` (largura fixa, regra ART prefix-key). O blob IDX1 (v1) é o
        // mesmo — só a camada de persistência paginou.
        let (header, parts) =
            crate::idx_snapshot::idx2_split(&blob, now, crate::idx_snapshot::IDX2_CHUNK_LEN);
        self.storage
            .put(Self::IDX_SNAPSHOT_KEY.as_bytes(), &header.encode())?;
        for (i, p) in parts.iter().enumerate() {
            let key = crate::idx_snapshot::idx2_part_key(i);
            self.storage.put(key.as_bytes(), p)?;
        }
        Ok(())
    }

    /// Tenta montar os índices a partir do snapshot persistido. Retorna
    /// `Ok(Some(n))` = montado (n docs no ART), `Ok(None)` = snapshot
    /// ausente/stale/corrupto → caller faz o full rebuild (storage = verdade).
    ///
    /// Validação (ADR-0009 §1): o snapshot NUNCA é autoridade. Após montar,
    /// o fingerprint do índice montado tem de ser igual ao fingerprint
    /// gravado no snapshot (consistência interna) — e o CALLER compara contra
    /// o fingerprint do rebuild de referência quando houver dúvida (o caminho
    /// do `open` faz exatamente isso: monta, valida contra o rebuild barato
    /// de ART keys via storage scan quando as contagens divergem).
    /// AUDIT-A09: zera TODAS as estruturas derivadas num lugar só. Os ramos de
    /// falha do mount listavam manualmente o que limpar e a lista divergiu
    /// (o `bq_live` deixava `clock_index`/`sk_clocks`/`own_clock_watermark`; o
    /// `fingerprint` deixava BQ/lexical/`sk_ids`). Regra copiada em N lugares
    /// diverge no N-ésimo (lição v1.1.25).
    fn clear_derived(&mut self) {
        self.art.clear();
        self.bq.clear();
        self.lexical = LexicalIndex::new();
        self.entity_index.clear();
        self.id_to_sk.clear();
        self.sk_ids.clear();
        self.indexed_dims.clear();
        self.corpus_sums.clear();
        self.clock_index.clear();
        self.sk_clocks.clear();
        self.own_clock_watermark = 0;
    }

    pub fn try_mount_index_snapshot(&mut self) -> Result<Option<usize>, SgdbError> {
        use crate::idx_snapshot::IndexSnapshot;
        // Marcador de fechamento limpo: ausente/dirty = o snapshot pode estar
        // atrás do storage (crash, writes não persistidos) → rebuild.
        match self.storage.get(Self::IDX_SNAPSHOT_STATE_KEY.as_bytes())? {
            Some(b) if b == Self::IDX_SNAPSHOT_CLEAN => {}
            _ => return Ok(None),
        }
        let raw = match self.storage.get(Self::IDX_SNAPSHOT_KEY.as_bytes())? {
            Some(b) => b,
            None => return Ok(None),
        };
        // v1.2.0 (c): a key primária pode ser um blob IDX1 (v1.1.29, legado)
        // ou um header IDX2 paginado. Detecta pelo magic e junta os chunks.
        let raw: Vec<u8> = if raw.len() >= 4 && &raw[0..4] == crate::idx_snapshot::IDX2_MAGIC {
            let header = match crate::idx_snapshot::Idx2Header::decode(&raw) {
                Ok(h) => h,
                Err(_) => return Ok(None),
            };
            let mut parts: Vec<Option<Vec<u8>>> = Vec::with_capacity(header.n_parts as usize);
            for i in 0..header.n_parts as usize {
                let key = crate::idx_snapshot::idx2_part_key(i);
                parts.push(self.storage.get(key.as_bytes()).ok().flatten());
            }
            match crate::idx_snapshot::idx2_join(&header, &parts) {
                Ok(b) => b,
                Err(_) => return Ok(None), // chunk faltando/truncado → rebuild
            }
        } else {
            raw
        };
        let snap = match IndexSnapshot::decode(&raw) {
            Ok(s) => s,
            Err(_) => return Ok(None), // corrupto → rebuild
        };
        // Coerência básica: dims declaradas vs counts já validadas no decode.
        // Monta o estado derivado SEM ler os docs (o ganho do fast-mount):
        self.art.clear();
        self.bq.clear();
        self.entity_index.clear();
        self.id_to_sk.clear();
        self.clock_index.clear();
        self.sk_clocks.clear();
        self.sk_ids.clear();
        self.indexed_dims.clear();
        self.corpus_sums.clear();
        self.lexical = LexicalIndex::new();

        // ART + id map: ids são NOVOS (contador de processo) — o snapshot não
        // carrega ids por design (ADR-0011).
        let mut n = 0usize;
        for sk in &snap.art_keys {
            let id = NEXT_ID.next();
            self.art.insert(sk, id);
            self.id_to_sk.insert(id, sk.clone());
            n += 1;
        }
        // Entidades (listas já ordenadas no collect).
        for (ent, skeys) in &snap.entity_index {
            self.entity_index.insert(ent.clone(), skeys.clone());
        }
        // Era + corpus.
        for d in &snap.indexed_dims {
            self.indexed_dims.insert(*d);
        }
        for (d, c) in &snap.corpus_counts {
            self.corpus_sums.insert(*d, (Vec::new(), *c));
        }
        // BUG (hot test v1.1.29): somas f64 NÃO viajam no snapshot (não são
        // associativas — ADR-0011), mas deixar o vetor VAZIO com o count do
        // snapshot faz o `validate` acusar `corpus_sums/<dim>` drift fantasma
        // logo após o mount. Recompute das somas a partir dos docs: scan
        // barato (decode + floats, SEM indexar ART/BQ/lexical) — o fp não
        // muda (só counts entram, ADR-0011 §exclusões).
        if !snap.corpus_counts.is_empty() {
            if let Ok(rec) = self.recompute_corpus_sums() {
                self.corpus_sums = rec;
            }
        }
        // BQ: o snapshot CARREGA os bitvecs (`bq_entries` = pares storage_key +
        // words), então o pool semântico responde COMPLETO no mount, sem ler
        // documento nenhum. A geometria (words_per_vec) vem do header; a
        // contagem viva é conferida logo abaixo (ADR-0009 §3, v1.2.0(d): o
        // "mount V1 com BQ vazio" é histórico). O que ainda exige rebuild é a
        // soma f64 do corpus — recomputada acima, porque não é associativa.
        self.bq.words_per_vec = snap.bq_words_per_vec as usize;
        // Bitvecs: pares (sk, words) do snapshot → BQ com ids NOVOS. O fp
        // resolve id→sk, então a pareamento preserva o fingerprint — e o
        // pool semântico funciona COMPLETO no mount (sem leitura de docs).
        for (sk, words) in &snap.bq_entries {
            let id = NEXT_ID.next();
            self.bq.insert(id, words.clone());
            self.id_to_sk.entry(id).or_insert_with(|| sk.clone());
        }
        // AUD-W3-07: `bq_live` era lido e DESCARTADO. Agora e' checagem de
        // consistencia: o snapshot diz quantos vetores vivos (id -> storage
        // key) o BQ tinha; todo entry remontado vira vivo, entao a contagem
        // tem de bater. Diferenca = snapshot mentiroso/truncado -> rebuild
        // (o fp nao pega: ele conta vivos, nao entries).
        if snap.bq_live != self.bq_live_count() as u64 {
            self.clear_derived();
            return Ok(None);
        }
        // Lexical: postings/doc_len/n_docs vem do snapshot — o fp cobre o
        // lexical (ADR-0011), então sem isto o mount nunca validaria.
        for (term, docs) in &snap.lexical_postings {
            let mut plist: BTreeMap<String, u32> = BTreeMap::new();
            for (doc, tf) in docs {
                plist.insert(doc.clone(), *tf);
            }
            self.lexical.restore_postings(term.clone(), plist);
        }
        for (doc, l) in &snap.lexical_doc_len {
            self.lexical.restore_doc_len(doc.clone(), *l);
        }
        self.lexical.restore_n_docs(snap.lexical_n_docs);
        // AUD-W1-04: watermark e vínculos de relógio vêm do snapshot v2. Sem
        // isto o primeiro `put` local tickava 1 e reproduzia um `version_id`
        // histórico, e `changes_since(0)` não enxergava o corpus montado.
        self.own_clock_watermark = snap.own_clock_watermark;
        for (node, counter, sks) in &snap.clock_index {
            self.clock_index.insert((*node, *counter), sks.clone());
            for sk in sks {
                self.sk_clocks
                    .entry(sk.clone())
                    .or_default()
                    .push((*node, *counter));
            }
        }
        // `sk_ids` era limpo no mount e ficava vazio → `delete` não desligava
        // o id do BQ (id vivo para doc morto). Reverso em memória do
        // pareamento já montado, sem I/O.
        for (id, sk) in &self.id_to_sk {
            self.sk_ids.entry(sk.clone()).or_default().push(*id);
        }
        // Fingerprint interno: o índice montado tem de bater com o snapshot
        // (o fp não cobre bitvecs dos docs, só keys/geometry/counts — ver
        // ADR-0011), então um mount consistente reproduz o fp gravado.
        if self.index_fingerprint() != snap.fingerprint {
            // inconsistente → limpa (TUDO) e manda rebuild
            self.clear_derived();
            return Ok(None);
        }
        Ok(Some(n))
    }

    pub fn get(&mut self, layer: MemoryLayer, key: &str) -> Result<Option<MemoryDoc>, SgdbError> {
        let sk = alloc::format!("md/{}/{}", layer.as_str(), key);
        self.get_by_storage_key(&sk)
    }

    /// Load por storage key canônica `md/Lx/...` (RAM L0/L1 ou Storage).
    /// v0.6: anexa a meta (`sys/meta/`) e re-funde o overflow do relógio
    /// dinâmico que o NMD1 72B não carrega.
    pub fn get_by_storage_key(&mut self, sk: &str) -> Result<Option<MemoryDoc>, SgdbError> {
        self.gets += 1;
        if let Some(bytes) = self.ram_l0l1.get(sk) {
            let mut doc = MemoryDoc::decode(bytes).map_err(|_| SgdbError::Corrupt)?;
            self.attach_meta_checked(sk, &mut doc)?;
            return Ok(Some(doc));
        }
        match self.storage.get(sk.as_bytes()) {
            Ok(Some(bytes)) => {
                let mut doc = MemoryDoc::decode(&bytes).map_err(|_| SgdbError::Corrupt)?;
                self.attach_meta_checked(sk, &mut doc)?;
                Ok(Some(doc))
            }
            Ok(None) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Batch-get de payloads de TEXTOS (v1.1.3 S3): uma passada por N keys,
    /// decodifica só o NMD1 e devolve o payload UTF-8 lossy. SEM `attach_meta`
    /// (cada meta é um `storage.get` extra — texto não precisa de meta) e sem
    /// RAM L0/L1 (companions L2/L3 vivem no storage). O `recall` usava um
    /// `get_by_storage_key` por hit para buscar o texto companion — com N hits
    /// isso era N×(doc + meta) reads. Aqui: N reads, deduplicados.
    pub fn get_texts_batch(
        &mut self,
        keys: &[String],
    ) -> Result<BTreeMap<String, String>, SgdbError> {
        let mut out = BTreeMap::new();
        for sk in keys {
            if out.contains_key(sk) {
                continue;
            }
            self.gets += 1;
            let text = match self.storage.get(sk.as_bytes())? {
                Some(bytes) => {
                    let doc = MemoryDoc::decode(&bytes).map_err(|_| SgdbError::Corrupt)?;
                    String::from_utf8_lossy(&doc.payload).into_owned()
                }
                None => String::new(),
            };
            out.insert(sk.clone(), text);
        }
        Ok(out)
    }

    /// Anexa meta + overflow do relógio ao doc recém-decodificado.
    fn attach_meta_checked(&mut self, sk: &str, doc: &mut MemoryDoc) -> Result<(), SgdbError> {
        if let Some(m) = self.read_meta_checked(sk)? {
            let mut oc = VectorClock::new();
            for &(n, c) in &m.clock_overflow {
                oc.set_counter(n, c);
            }
            doc.clock.merge(&oc);
            doc.meta = Some(m);
        }
        Ok(())
    }

    /// Load por storage key canônica `md/Lx/...` (RAM L0/L1 ou Storage).
    #[allow(dead_code)] // port-parity: usado internamente e em v0.2 (dumps)
    pub fn get_view_bytes(
        &mut self,
        layer: MemoryLayer,
        key: &str,
    ) -> Result<Option<Vec<u8>>, SgdbError> {
        self.gets += 1;
        let sk = alloc::format!("md/{}/{}", layer.as_str(), key);
        if let Some(bytes) = self.ram_l0l1.get(&sk) {
            let _ = MemoryDocView::parse(bytes).map_err(|_| SgdbError::Corrupt)?;
            return Ok(Some(bytes.clone()));
        }
        match self.storage.get(sk.as_bytes()) {
            Ok(Some(bytes)) => {
                let _ = MemoryDocView::parse(&bytes).map_err(|_| SgdbError::Corrupt)?;
                Ok(Some(bytes))
            }
            Ok(None) => Ok(None),
            Err(e) => Err(e),
        }
    }

    #[allow(dead_code)] // port-parity: API de lookup direto (v0.2 benchmarks)
    pub fn art_lookup(&self, storage_key: &str) -> Option<u64> {
        self.art.get(storage_key)
    }

    pub fn bq_top_k_f32(&self, query: &[f32], k: usize) -> Vec<(u64, u32)> {
        self.bq.top_k_f32(query, k)
    }

    /// Soma um vetor à média do corpus (insert L4/L5 com payload f32).
    /// Vetores com qualquer não-finito são ignorados por inteiro (texto
    /// reinterpretado como f32 gera NaN/Inf — não contamina a média);
    /// dims além de `MAX_EMBEDDING_DIM` nunca chegam aqui (guard P1-1).
    fn note_vec(&mut self, v: &[f32]) {
        corpus_add(&mut self.corpus_sums, v, 1);
    }

    /// Subtrai um vetor da média do corpus (delete/overwrite L4/L5).
    /// Mesma regra de `note_vec`: não-finitos ignorados por inteiro.
    /// Contador satura em 0; entrada zerada é removida (mapa limpo).
    fn unnote_vec(&mut self, v: &[f32]) {
        // AUDIT-1.8.3 D-6: a subtração é o MESMO `corpus_add` com `-1` —
        // antes eram dois loops gêmeos que podiam divergir (o `+` ignorava
        // não-finitos por inteiro, o `-` repetia a regra à mão).
        corpus_add(&mut self.corpus_sums, v, -1);
    }

    /// Recomputa as somas do corpus DO ZERO a partir dos docs vivos no storage
    /// (v1.1.21, ADR-0011 §float) — a referência contra a qual o estado mantido
    /// incrementalmente é comparado no `validate`.
    ///
    /// Espelha os DOIS ramos de `index_doc` que chamam `note_vec` (bitvec +
    /// payload, e payload reinterpretado sem bitvec) e reusa as mesmas funções
    /// de leitura: se o critério de acumulação fosse reescrito aqui, a
    /// comparação divergiria por construção e o check seria inútil.
    pub fn recompute_corpus_sums(&mut self) -> Result<BTreeMap<usize, (Vec<f64>, u64)>, SgdbError> {
        let mut acc: BTreeMap<usize, (Vec<f64>, u64)> = BTreeMap::new();
        let rows = self.storage.scan_prefix(b"md/")?;
        for (_k, bytes) in rows {
            let doc = match MemoryDoc::decode(&bytes) {
                Ok(d) => d,
                Err(_) => continue,
            };
            if !doc.layer.carries_embedding() {
                continue;
            }
            if doc.bitvec.is_some() && doc.payload.len() >= 4 {
                if let Some(v) = Self::payload_floats(&doc.payload) {
                    corpus_add(&mut acc, &v, 1);
                }
                // v1.7.4: sem bitvec não alimenta mais o corpus (paridade com
                // `index_doc` — o pendente de embedding não é vetor).
            }
        }
        Ok(acc)
    }

    /// Divergências entre o `corpus_sums` MANTIDO (incremental) e o recomputado
    /// do storage (referência) — v1.1.21, ADR-0011 §float.
    ///
    /// `counts` comparam-se por **igualdade exata**: divergência de contagem é
    /// bug duro (um caminho de delete/overwrite deixou de subtrair). As `somas`
    /// são `f64` e a adição **não é associativa** — o rebuild acumula numa ordem
    /// e a escrita incremental noutra, então os últimos bits divergem
    /// LEGITIMAMENTE. A tolerância relativa aceita isso e rejeita deriva real;
    /// sem ela o check daria falso positivo em produção.
    ///
    /// Devolve `(dim, kind)` com `kind` em {`"count"`, `"sum"`}.
    pub fn corpus_sums_drift(&mut self) -> Result<Vec<(usize, &'static str)>, SgdbError> {
        let reference = self.recompute_corpus_sums()?;
        let mut out: Vec<(usize, &'static str)> = Vec::new();
        for (dim, (sum, count)) in &reference {
            match self.corpus_sums.get(dim) {
                None => out.push((*dim, "count")),
                Some((msum, mcount)) => {
                    if mcount != count {
                        out.push((*dim, "count"));
                    } else if !sums_within_tolerance(sum, msum) {
                        out.push((*dim, "sum"));
                    }
                }
            }
        }
        // dim presente no mantido e AUSENTE na referência: sobrou entrada órfã
        // (o storage é a fonte da verdade, então isto é a única direção que
        // pode acusar dado fantasmal).
        for dim in self.corpus_sums.keys() {
            if !reference.contains_key(dim) {
                out.push((*dim, "count"));
            }
        }
        out.sort();
        out.dedup();
        Ok(out)
    }

    /// Test-only: adultera o `corpus_sums` MANTIDO para exercitar o caminho
    /// POSITIVO do detector de drift do `validate` (v1.1.21, ADR-0011).
    ///
    /// Existe só em build de teste: não se cria API pública que "mente" apenas
    /// para ser testável.
    #[cfg(test)]
    pub(crate) fn corrupt_corpus_sums_for_test(
        &mut self,
        dim: usize,
        sum_delta: f64,
        count_delta: i64,
    ) {
        if let Some((sum, count)) = self.corpus_sums.get_mut(&dim) {
            if let Some(first) = sum.first_mut() {
                *first += sum_delta;
            }
            *count = ((*count as i64) + count_delta).max(0) as u64;
        }
    }

    // v1.7.4: `payload_floats_truncated` REMOVIDA — reinterpretação de bytes
    // crus como f32 era a fonte do "embedding fantasma" (texto do lifecycle
    // L3→L4 entrando no BQ como lixo). A leitura de embedding agora é só do
    // payload declarado (bitvec), via `payload_floats`.

    /// Decodifica o payload como vetor f32 (`None` se não for embedding:
    /// vazio, `len % 4 != 0`). Mesma leitura do rescore FP32 — sem alloc
    /// além do vetor de saída.
    fn payload_floats(payload: &[u8]) -> Option<Vec<f32>> {
        if payload.len() < 4 || !payload.len().is_multiple_of(4) {
            return None;
        }
        let n = payload.len() / 4;
        if n > crate::limits::MAX_EMBEDDING_DIM {
            return None;
        }
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let o = i * 4;
            out.push(f32::from_le_bytes([
                payload[o],
                payload[o + 1],
                payload[o + 2],
                payload[o + 3],
            ]));
        }
        Some(out)
    }

    /// Média dos embeddings vivos de `dim` (`None` = sem vetores nessa dim).
    /// Observabilidade do path ADC-lite (`Sgdb::corpus_mean`); o recall usa
    /// direto (sem cópia extra além desta).
    pub fn corpus_mean(&self, dim: usize) -> Option<Vec<f32>> {
        let (sum, count) = self.corpus_sums.get(&dim)?;
        if *count == 0 {
            return None;
        }
        Some(sum.iter().map(|s| (*s / *count as f64) as f32).collect())
    }

    /// Fingerprint canônico do estado DERIVADO (v1.1.21, ADR-0011) — o oráculo
    /// de equivalência de reconstrução (`fp(open) == fp(rebuild_indices())`).
    ///
    /// Regras em [`crate::fingerprint`]: ordem canônica; ids do ART, órfãos do
    /// BQ e floats FICAM FORA. Custo O(n log n) (as chaves do ART não iteram em
    /// ordem lexicográfica, então são ordenadas) — NÃO é chamado pelo
    /// `health()` default; use `health(view=index)` ou `Sgdb::index_fingerprint`.
    pub fn index_fingerprint(&self) -> u64 {
        use crate::fingerprint::{fp_mix_str, fp_mix_u64, FP_SEED};
        let mut h = FP_SEED;

        // 1. Chaves do ART ordenadas. O ID fica FORA: `NEXT_ID` é um contador
        //    global de processo, logo o mesmo corpus em dois opens produz ids
        //    diferentes — hash de id não é estável entre processos.
        let mut keys: Vec<String> = self
            .art
            .scan_prefix("")
            .into_iter()
            .map(|(k, _)| k)
            .collect();
        keys.sort();
        h = fp_mix_u64(h, keys.len() as u64);
        for k in &keys {
            h = fp_mix_str(h, k);
        }

        // 2. BQ: geometria + vetores EFETIVOS (resolvidos id → storage key).
        //    Órfãos do BQ ficam FORA: são inertes por design e a recompacção
        //    (`reclaim_bq_orphans`) não pode mover o fingerprint.
        //    `bq.len()` NÃO entra: ele conta os órfãos, que ficam fora por
        //    design (ver abaixo). O que entra é a contagem de vetores VIVOS.
        h = fp_mix_u64(h, self.bq.words_per_vec as u64);
        let w = self.bq.words_per_vec;
        let mut live: Vec<(&str, &[u64])> = Vec::new();
        for (i, id) in self.bq.ids.iter().enumerate() {
            if let Some(sk) = self.id_to_sk.get(id) {
                let off = (i * w).min(self.bq.flat.len());
                let end = (off + w).min(self.bq.flat.len());
                live.push((sk.as_str(), &self.bq.flat[off..end]));
            }
        }
        live.sort_by(|a, b| a.0.cmp(b.0));
        h = fp_mix_u64(h, live.len() as u64);
        for (sk, words) in live {
            h = fp_mix_str(h, sk);
            for wa in words {
                h = fp_mix_u64(h, *wa);
            }
        }

        // 3. Dimensões indexadas (`BTreeSet`: ordem natural).
        h = fp_mix_u64(h, self.indexed_dims.len() as u64);
        for d in &self.indexed_dims {
            h = fp_mix_u64(h, *d as u64);
        }

        // 4. Lexical (postings em ordem canônica por construção).
        h = self.lexical.fp_mix_into(h);

        // 5. Entidades — as listas de keys são ordenadas (ordem de inserção
        //    do `set_entities` não pode mover o hash).
        h = fp_mix_u64(h, self.entity_index.len() as u64);
        for (ent, skeys) in &self.entity_index {
            h = fp_mix_str(h, ent);
            let mut sorted: Vec<&String> = skeys.iter().collect();
            sorted.sort();
            h = fp_mix_u64(h, sorted.len() as u64);
            for sk in sorted {
                h = fp_mix_str(h, sk);
            }
        }

        // 6. `corpus_sums`: SÓ os counts. As somas f64 NÃO são associativas —
        //    o rebuild acumula numa ordem e a escrita incremental noutra, então
        //    os últimos bits podem divergir LEGITIMAMENTE. A média é verificada
        //    à parte, com tolerância relativa (`Sgdb::validate`).
        h = fp_mix_u64(h, self.corpus_sums.len() as u64);
        for (dim, (_sum, count)) in &self.corpus_sums {
            h = fp_mix_u64(h, *dim as u64);
            h = fp_mix_u64(h, *count);
        }

        h
    }

    /// Dual-path grosseiro (v1.1.16 ADC-lite): `top_k` legado ∪ `top_k`
    /// com query re-expressa (`sign(q - mean)`), fundidos por id (menor
    /// hamming vence) e ordenados por `(dist, id)`. Retorna até `2*k`;
    /// o chamador trunca ao orçamento `cand` (rescore FP32 decide o ranking
    /// final). Sem média para a dim → só o path legado (zero regressão).
    pub fn bq_top_k_f32_dual(&self, query: &[f32], k: usize) -> Vec<(u64, u32)> {
        let Some(mean) = self.corpus_mean(query.len()) else {
            return self.bq_top_k_f32(query, k);
        };
        // v1.7.0 (P4): UMA varredura do flat para as duas consultas (antes:
        // duas). Empate e ordem final intocados — teste diferencial em bq.rs.
        let (plain, centered) = self.bq.top_k_pair(
            &crate::bq::quantize_f32(query),
            &crate::bq::quantize_f32_minus_mean(query, &mean),
            k,
        );
        if centered.is_empty() {
            return plain;
        }
        let mut by_id: BTreeMap<u64, u32> = BTreeMap::new();
        for (id, d) in plain.into_iter().chain(centered) {
            by_id
                .entry(id)
                .and_modify(|e| {
                    if d < *e {
                        *e = d;
                    }
                })
                .or_insert(d);
        }
        let mut out: Vec<(u64, u32)> = by_id.into_iter().collect();
        out.sort_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0)));
        out.truncate(k.saturating_mul(2).max(1));
        out
    }

    pub fn storage_key_of(&self, id: u64) -> Option<&str> {
        self.id_to_sk.get(&id).map(|s| s.as_str())
    }

    /// v1.1.3 S4 — recuperação PROATIVA do BQ: o flat é append-only, então o
    /// `delete` físico deixa os ids no índice (inofensivos, o recall os pula
    /// — `storage_key_of` → None — mas medem o pool de candidatos). Quando a
    /// quantidade de órfãos passa de `threshold`, reempacota o índice
    /// (`BqFlatIndex::retain`) e devolve quantos removeu. `threshold = 0` =
    /// sempre reempacota. Idempotente por construção.
    pub fn reclaim_bq_orphans(&mut self, threshold: usize) -> usize {
        let orphans = self
            .bq
            .ids
            .iter()
            .filter(|id| self.id_to_sk.contains_key(id))
            .count();
        let orphans = self.bq.len().saturating_sub(orphans);
        if orphans == 0 {
            return 0;
        }
        if threshold > 0 && orphans < threshold {
            return 0;
        }
        self.bq.retain(|id| self.id_to_sk.contains_key(&id))
    }

    /// Storage keys cujo relógio tem `counter_of(node) == counter` — o
    /// vínculo versão CRDT ↔ docs (anti-entropy, P0-7): quando um peer pede
    /// a versão `counter` do nó `node`, estas são as memórias daquele write.
    /// Derivado do índice `clock_index` (reconstruível).
    /// AUD-W1-09: registra pares `(nó, contador) → sk` no `clock_index` e no
    /// reverso `sk_clocks`, com dedupe. Usado pelo rebuild e pelo import para
    /// os contadores que vivem no `clock_overflow` da meta (o NMD1 só carrega
    /// 8 nós; sem isto `export_delta`/`keys_for_clock` os perdiam no restart).
    pub(crate) fn index_clock_entries(&mut self, sk: &str, entries: &[(u8, u64)]) {
        for &(n, c) in entries {
            let e = self.clock_index.entry((n, c)).or_default();
            if !e.iter().any(|k| k == sk) {
                e.push(String::from(sk));
            }
            let rev = self.sk_clocks.entry(String::from(sk)).or_default();
            if !rev.contains(&(n, c)) {
                rev.push((n, c));
            }
        }
    }

    pub fn keys_for_clock(&self, node: u8, counter: u64) -> Vec<String> {
        self.clock_index
            .get(&(node, counter))
            .cloned()
            .unwrap_or_default()
    }

    /// Storage keys cujo relógio tem `counter_of(node) > since` (triagem
    /// s413, ISSUE 23): o pull DIRECIONADO do anti-entropy — o peer anuncia
    /// seu clock `(node, last_seen)` e recebe só as memórias escritas
    /// DEPOIS. Varre as entradas do `clock_index` para o nó (bounded pelo
    /// contador do nó, não pelo corpus todo).
    ///
    /// AUD-W3-07: implementação ÚNICA de `changes_since_clock_limited` e
    /// `keys_since_clock` (eram dois laços copiados sobre o mesmo range, com a
    /// regra "nunca cortar no meio de um tick" só em um deles).
    ///
    /// Página do feed: para em `max`, mas nunca no MEIO de um tick (o cursor é
    /// o tick; cortar o grupo perderia keys para sempre). `max == usize::MAX`
    /// devolve o range inteiro.
    pub(crate) fn collect_clock_range(
        &self,
        node: u8,
        since: u64,
        max: usize,
    ) -> Vec<(u64, String)> {
        if since == u64::MAX || max == 0 {
            return Vec::new();
        }
        let mut out: Vec<(u64, String)> = Vec::with_capacity(max.min(64));
        let mut last_tick: Option<u64> = None;
        'outer: for ((n, c), keys) in self
            .clock_index
            .range((node, since.saturating_add(1))..=(node, u64::MAX))
        {
            if *n != node {
                continue;
            }
            for k in keys {
                if out.len() >= max {
                    match last_tick {
                        Some(t) if *c == t => {}
                        _ => break 'outer,
                    }
                }
                out.push((*c, k.clone()));
                last_tick = Some(*c);
            }
        }
        out
    }

    pub fn changes_since_clock_limited(
        &self,
        node: u8,
        since: u64,
        max: usize,
    ) -> Vec<(u64, String)> {
        self.collect_clock_range(node, since, max)
    }

    pub fn keys_since_clock(&self, node: u8, since: u64) -> Vec<String> {
        self.collect_clock_range(node, since, usize::MAX)
            .into_iter()
            .map(|(_, k)| k)
            .collect()
    }

    /// Acesso cru a uma side-table (escape hatch para metadados de
    /// replicação/host, ex: `sys/crdt/` do CRDT durável — P0-11). NÃO é
    /// uma API pública de leitura de memória.
    pub fn read_side_bytes(&mut self, key: &str) -> Result<Option<Vec<u8>>, SgdbError> {
        self.storage.get(key.as_bytes())
    }

    pub fn write_side_bytes(&mut self, key: &str, bytes: &[u8]) -> Result<(), SgdbError> {
        self.storage.put(key.as_bytes(), bytes)
    }

    // ── Conflicts (v0.9, roadmap Phase 14/15) ─────────────────────────────
    //
    // Persistido em `sys/conflict/<id>` — a evidência (records MDR1 dos
    // candidatos) sobrevive a restart e a resolução não depende do nó remoto.

    /// Upsert de um `ConflictRecord` (id determinístico → re-merge upserta).
    pub fn put_conflict(&mut self, c: &crate::conflict::ConflictRecord) -> Result<(), SgdbError> {
        let enc = c.try_encode().map_err(SgdbError::Invalid)?;
        self.storage.put(&conflict_key(&c.conflict_id), &enc)
    }

    pub fn get_conflict(&mut self, id: &str) -> Option<crate::conflict::ConflictRecord> {
        match self.storage.get(&conflict_key(id)) {
            Ok(Some(b)) => crate::conflict::ConflictRecord::decode(&b).ok(),
            _ => None,
        }
    }

    pub fn delete_conflict(&mut self, id: &str) -> Result<(), SgdbError> {
        self.storage.delete(&conflict_key(id))
    }

    /// Todos os conflitos persistidos, ordenados por id (determinístico).
    pub fn list_conflicts(&mut self) -> Vec<crate::conflict::ConflictRecord> {
        let mut out = Vec::new();
        if let Ok(rows) = self.storage.scan_prefix(b"sys/conflict/") {
            for (_, bytes) in rows {
                if let Ok(c) = crate::conflict::ConflictRecord::decode(&bytes) {
                    out.push(c);
                }
            }
        }
        out.sort_by(|a, b| a.conflict_id.cmp(&b.conflict_id));
        out
    }

    /// Contador próprio atual (watermark) — usado por `reinforce` (v0.9)
    /// para registrar `last_reinforced` sem tickar o relógio.
    pub fn own_counter(&self) -> u64 {
        self.own_clock_watermark
    }

    /// Avança o relógio local em 1 tick e devolve o novo contador (v1.5.12).
    /// Usado por mutações que não passam por `put_doc` (ex.: tombstone de
    /// deleção) mas precisam aparecer no feed `changes_since` DEPOIS das
    /// escritas anteriores.
    pub fn bump_local_tick(&mut self) -> u64 {
        self.own_clock_watermark = self.own_clock_watermark.saturating_add(1);
        self.own_clock_watermark
    }

    // ── Tombstones de deleção (v1.5.12, feed changes_since) ───────────────
    //
    // `sys/deltomb/<sk>` = "TMB1"(4) + tick(u64 LE) + mid_len(u16 LE) + mid
    //   + vid_len(u16 LE) + vid.
    //
    // O doc some no `delete`, então o `clock_index` reverso e a meta não
    // permitem mais dizer "esta key deixou de existir". O tombstone preserva
    // identidade + tick da remoção para o host ver AUSÊNCIA no feed.
    // Acumulam até remoção explícita (recriação da key limpa o tombstone).

    /// Persiste/atualiza o tombstone de deleção de `sk`.
    pub fn put_delete_tombstone(
        &mut self,
        sk: &str,
        tick: u64,
        memory_id: &str,
        version_id: &str,
    ) -> Result<(), SgdbError> {
        let mut v = Vec::with_capacity(12 + memory_id.len() + version_id.len());
        v.extend_from_slice(b"TMB1");
        v.extend_from_slice(&tick.to_le_bytes());
        // Audit-triade A-7: acima de u16::MAX o encode antigo truncava
        // SILICIOSAMENTE (`[..65535]`) — campo length-prefixed com header
        // mentindo, a classe exata do AUD-W1-02 que virou `try_encode` em
        // todo o resto. Hoje inatingível (ids são 32-hex), mas a API é
        // pública: recusa em vez de gravar torto.
        let ml = u16::try_from(memory_id.len())
            .map_err(|_| SgdbError::Invalid("memory_id too long for deltomb"))?;
        v.extend_from_slice(&ml.to_le_bytes());
        v.extend_from_slice(memory_id.as_bytes());
        let vl = u16::try_from(version_id.len())
            .map_err(|_| SgdbError::Invalid("version_id too long for deltomb"))?;
        v.extend_from_slice(&vl.to_le_bytes());
        v.extend_from_slice(version_id.as_bytes());
        self.storage.put(&deltomb_key(sk), &v)
    }

    /// Remove o tombstone de deleção de `sk` (ex.: a memória foi recriada).
    pub fn clear_delete_tombstone(&mut self, sk: &str) -> Result<(), SgdbError> {
        self.storage.delete(&deltomb_key(sk))
    }

    /// Tombstones de deleção com `tick > since`, em ordem `(tick, sk)`.
    pub fn delete_tombstones_since(
        &mut self,
        since: u64,
    ) -> Result<Vec<(u64, String, String, String)>, SgdbError> {
        let rows = self.storage.scan_prefix(b"sys/deltomb/")?;
        let mut out = Vec::new();
        for (k, v) in rows {
            let Some((tick, mid, vid)) = decode_deltomb(&v) else {
                continue;
            };
            if tick <= since {
                continue;
            }
            let sk = core::str::from_utf8(&k)
                .ok()
                .and_then(|s| s.strip_prefix("sys/deltomb/"))
                .unwrap_or("")
                .to_string();
            if sk.is_empty() {
                continue;
            }
            out.push((tick, sk, mid, vid));
        }
        out.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        Ok(out)
    }

    // ── Feed de resoluções por tick (AUD-W2-01) ───────────────────────────

    /// Indexa um record de resolução no feed por tick (`sys/restick/`).
    /// Side-table local ao nó, como `sys/resolution/` — não é wire type.
    pub fn put_resolution_index(
        &mut self,
        rec: &ResolutionRecord,
        sk: &str,
    ) -> Result<(), SgdbError> {
        let v = encode_restick_entry(rec, sk)?;
        self.storage
            .put(&restick_key(rec.tick, &rec.winner_memory_id), &v)?;
        if self.resolution_head_tick()?.is_none_or(|h| rec.tick > h) {
            self.storage
                .put(RESTICK_HEAD_KEY, &rec.tick.to_le_bytes())?;
        }
        // Topo da cadeia POR MEMÓRIA: `latest_tick` do feed é o head real,
        // não o maior tick desta página.
        let mut lk = Vec::with_capacity(16 + rec.winner_memory_id.len());
        lk.extend_from_slice(b"sys/restick_last/");
        lk.extend_from_slice(rec.winner_memory_id.as_bytes());
        self.storage.put(&lk, &rec.tick.to_le_bytes())?;
        Ok(())
    }

    /// Topo da cadeia de resolução de uma memória (`None` = DB pré-1.7.1 ou
    /// memória sem resolução); o feed usa para popular `latest_tick`.
    pub fn resolution_latest_tick(&mut self, memory_id: &str) -> Result<Option<u64>, SgdbError> {
        let mut k = Vec::with_capacity(16 + memory_id.len());
        k.extend_from_slice(b"sys/restick_last/");
        k.extend_from_slice(memory_id.as_bytes());
        match self.storage.get(&k)? {
            Some(b) if b.len() == 8 => Ok(Some(u64::from_le_bytes([
                b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
            ]))),
            _ => Ok(None),
        }
    }

    /// Maior tick já indexado (`None` = DB anterior à 1.7.1, sem índice).
    pub fn resolution_head_tick(&mut self) -> Result<Option<u64>, SgdbError> {
        match self.storage.get(RESTICK_HEAD_KEY)? {
            Some(b) if b.len() == 8 => Ok(Some(u64::from_le_bytes([
                b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
            ]))),
            _ => Ok(None),
        }
    }

    /// Página de resoluções com `tick > since`, em ordem de tick, com a
    /// storage key que cada record resolve. Devolve `(itens, linhas_varridas)`
    /// — o contador é o que `Metrics.feed_scanned` publica.
    ///
    /// Custo: O(buckets entre `since` e `head` + itens da página), nunca
    /// O(total de resoluções). Sem `sys/restick_head` (DB antigo), varre o
    /// prefixo legado UMA vez — migração, não caminho normal.
    pub fn resolution_records_since(
        &mut self,
        since: u64,
        max: usize,
    ) -> Result<(Vec<(ResolutionRecord, String)>, usize), SgdbError> {
        if max == 0 || since == u64::MAX {
            return Ok((Vec::new(), 0));
        }
        let Some(head) = self.resolution_head_tick()? else {
            return self.resolution_records_legacy(since, max);
        };
        if since >= head {
            return Ok((Vec::new(), 0));
        }
        let mut out: Vec<(ResolutionRecord, String)> = Vec::new();
        let mut scanned = 0usize;
        let first = since.saturating_add(1) >> RESTICK_BUCKET_SHIFT;
        let last = head >> RESTICK_BUCKET_SHIFT;
        for bucket in first..=last {
            if out.len() >= max {
                break;
            }
            let prefix = format!("{RESTICK_PREFIX_STR}{bucket:016x}/");
            for (_, v) in self.storage.scan_prefix(prefix.as_bytes())? {
                scanned += 1;
                if let Some((rec, sk)) = decode_restick_entry(&v) {
                    if rec.tick > since {
                        out.push((rec, sk));
                    }
                }
            }
        }
        out.sort_by_key(|a| a.0.tick);
        out.truncate(max);
        Ok((out, scanned))
    }

    fn resolution_records_legacy(
        &mut self,
        since: u64,
        max: usize,
    ) -> Result<(Vec<(ResolutionRecord, String)>, usize), SgdbError> {
        let rows = self.storage.scan_prefix(b"sys/resolution/")?;
        let mut scanned = rows.len();
        let mut recs: Vec<ResolutionRecord> = Vec::new();
        for (_, v) in rows {
            if let Ok(r) = ResolutionRecord::decode(&v) {
                if r.tick > since {
                    recs.push(r);
                }
            }
        }
        recs.sort_by_key(|r| r.tick);
        recs.truncate(max);
        // Um scan de metas, só para os mids da PÁGINA (migração, custo único
        // na primeira sync após o upgrade).
        let want: BTreeSet<String> = recs.iter().map(|r| r.winner_memory_id.clone()).collect();
        let metas = self.storage.scan_prefix(b"sys/meta/")?;
        scanned += metas.len();
        let mut keys: BTreeMap<String, String> = BTreeMap::new();
        for (mk, bytes) in metas {
            if let Ok(m) = MemoryMeta::decode(&bytes) {
                if want.contains(&m.memory_id) {
                    keys.insert(m.memory_id, String::from_utf8_lossy(&mk[9..]).into_owned());
                }
            }
        }
        Ok((
            recs.into_iter()
                .map(|r| {
                    let sk = keys.get(&r.winner_memory_id).cloned().unwrap_or_default();
                    (r, sk)
                })
                .collect(),
            scanned,
        ))
    }

    // ── L6 relations (v0.8, roadmap Phase 12) ─────────────────────────────
    //
    // Sem inferência: a camada superior afirma a relação, o SGDB armazena.
    // Persistência em `sys/rel/` (storage = fonte da verdade) + índice ART
    // forward/reverse (derivado, reconstruído no rebuild, removido no delete).

    /// Persiste `a --kind--> b` (idempotente: re-associate sobrescreve).
    /// Rejeita chaves com `#` (separador reservado do wire) e kinds inválidos.
    pub fn associate(&mut self, a: &str, rel: RelationKind, b: &str) -> Result<(), SgdbError> {
        // 11→1: valida `a`/`b` como escrita (mesma regra de `validate_written`)
        for k in [a, b] {
            if k.is_empty() || k.len() > 4096 {
                return Err(SgdbError::Invalid("relation key length"));
            }
            if k.contains('#') || k.contains('\0') {
                return Err(SgdbError::Invalid(
                    "relation key contains reserved '#' or NUL",
                ));
            }
            if k.split('/').any(|p| p == "." || p == "..") {
                return Err(SgdbError::Invalid("relation key contains . or .."));
            }
            if k.bytes().any(|b| b < 0x20 || b == 0x7F) {
                return Err(SgdbError::Invalid("relation key contains control"));
            }
        }
        let sk = rel_storage_key(rel, a, b);
        // Regra 4: as chaves ART `rel/…`/`rev/…` também não podem ser prefixo
        // uma da outra (ex: `a="x"` e depois `a="x/y"`). Rejeita antes de
        // gravar storage.
        let fwd = rel_art_key(false, rel, a, b);
        let rev = rel_art_key(true, rel, b, a);
        if self.art.has_prefix_conflict(&fwd) || self.art.has_prefix_conflict(&rev) {
            return Err(SgdbError::Invalid(
                "relation key is a prefix of an existing key (ART requires non-prefix keys)",
            ));
        }
        // [fmt u8] = 0 — metadados futuros (created/node/confidence) entram
        // como versões posteriores sem quebrar o decode
        self.storage.put(&sk, &[0])?;
        self.art.insert(&fwd, 0);
        self.art.insert(&rev, 0);
        Ok(())
    }

    /// Alvos de `key --kind--> *` (relações de SAÍDA), via prefix scan ART.
    pub fn relations_outgoing(&self, kind: RelationKind, key: &str) -> Vec<String> {
        let prefix = alloc::format!("rel/{}/{}#", kind.as_str(), key);
        let mut out: Vec<String> = self
            .art
            .scan_prefix(&prefix)
            .into_iter()
            .filter_map(|(k, _)| k.strip_prefix(&prefix).map(|r| r.to_string()))
            .collect();
        out.sort();
        out
    }

    /// Todas as relações envolvendo `key` (saídas E entradas, todos os kinds),
    /// determinístico por (kind, alvo).
    pub fn related_to(&self, key: &str) -> Vec<(RelationKind, String)> {
        let mut out: Vec<(RelationKind, String)> = Vec::new();
        for kind in RelationKind::ALL {
            let fwd = alloc::format!("rel/{}/{}#", kind.as_str(), key);
            for (k, _) in self.art.scan_prefix(&fwd) {
                if let Some(rest) = k.strip_prefix(&fwd) {
                    out.push((kind, rest.to_string()));
                }
            }
            let rev = alloc::format!("rev/{}/{}#", kind.as_str(), key);
            for (k, _) in self.art.scan_prefix(&rev) {
                if let Some(rest) = k.strip_prefix(&rev) {
                    out.push((kind, rest.to_string()));
                }
            }
        }
        out.sort_by_key(|(k, t)| (*k as u8, t.clone()));
        out
    }

    /// Remove TODAS as relações que envolvem `key` (storage + ART forward +
    /// reverse) — chamado pelo delete: memória morta não mantém topologia.
    pub fn remove_relations_for(&mut self, key: &str) -> Result<(), SgdbError> {
        for kind in RelationKind::ALL {
            // saídas: rel/<kind>/<key>#<b>
            let fwd = alloc::format!("rel/{}/{}#", kind.as_str(), key);
            let out: Vec<String> = self
                .art
                .scan_prefix(&fwd)
                .into_iter()
                .map(|(k, _)| k)
                .collect();
            for k in out {
                if let Some(b) = k.strip_prefix(&fwd) {
                    self.storage.delete(&rel_storage_key(kind, key, b))?;
                }
                self.art.delete(&k);
                if let Some(b) = k.strip_prefix(&fwd) {
                    self.art.delete(&rel_art_key(true, kind, b, key));
                }
            }
            // entradas: rev/<kind>/<key>#<a>
            let rev = alloc::format!("rev/{}/{}#", kind.as_str(), key);
            let inc: Vec<String> = self
                .art
                .scan_prefix(&rev)
                .into_iter()
                .map(|(k, _)| k)
                .collect();
            for k in inc {
                if let Some(a) = k.strip_prefix(&rev) {
                    self.storage.delete(&rel_storage_key(kind, a, key))?;
                }
                self.art.delete(&k);
                if let Some(a) = k.strip_prefix(&rev) {
                    self.art.delete(&rel_art_key(false, kind, a, key));
                }
            }
        }
        Ok(())
    }

    pub fn ram_l0l1_len(&self) -> usize {
        self.ram_l0l1.len()
    }

    /// Validação estrutural das relações L6 (`validate` §8): cada
    /// `sys/rel/<kind>/<a>#<b>` decodifica (kind conhecido, lados não-vazios)
    /// com encoding `[fmt u8]` conhecido, e tem as DUAS entradas derivadas na
    /// ART (`rel/…` + `rev/…`). Pontas-fantasma NÃO são acusadas: o
    /// `associate` cru afirma sem validar existência por design — só o delete
    /// limpa, e fantasma ≠ corrupção.
    pub(crate) fn validate_relations(&mut self) -> Vec<(String, &'static str)> {
        let mut out = Vec::new();
        let Ok(rows) = self.storage.scan_prefix(b"sys/rel/") else {
            return out;
        };
        for (kb, vb) in rows {
            let sk = String::from_utf8_lossy(&kb).into_owned();
            let Some((kind, a, b)) = parse_rel_storage_key(&sk) else {
                out.push((sk, "malformed relation key"));
                continue;
            };
            if a.is_empty() || b.is_empty() {
                out.push((sk, "malformed relation key"));
                continue;
            }
            if vb.first() != Some(&0) {
                out.push((sk, "unknown relation encoding"));
                continue;
            }
            let fwd = rel_art_key(false, kind, &a, &b);
            let rev = rel_art_key(true, kind, &b, &a);
            if self.art.get(&fwd).is_none() || self.art.get(&rev).is_none() {
                out.push((sk, "relation missing derived ART entry"));
            }
        }
        out
    }

    /// BQ mutável — só para teste interno (simula mount degradado).
    #[cfg(test)]
    pub(crate) fn bq_mut(&mut self) -> &mut BqFlatIndex {
        &mut self.bq
    }

    /// Entradas TOTAIS do BQ — inclui ids mortos (orfaos de delete ate o
    /// `reclaim_bq_orphans`). Para a contagem que `validate` compara com os
    /// docs vivos use `bq_live_count` (AUD-W1-08).
    pub fn bq_len(&self) -> usize {
        self.bq.len()
    }

    /// Ids do BQ que ainda apontam para um doc vivo (`id_to_sk`).
    pub fn bq_live_count(&self) -> usize {
        self.bq
            .ids
            .iter()
            .filter(|id| self.id_to_sk.contains_key(id))
            .count()
    }

    /// Estado lógico de um doc por storage key (default `Active`).
    /// Lê o side-table `sys/state/` (Storage cru) — não afeta o NMD1.
    pub fn get_state(&mut self, sk: &str) -> MemoryState {
        self.get_state_checked(sk).unwrap_or(MemoryState::Active)
    }

    pub(crate) fn get_state_checked(&mut self, sk: &str) -> Result<MemoryState, SgdbError> {
        match self.storage.get(&state_key(sk))? {
            Some(bytes) if bytes.len() == 1 => {
                MemoryState::from_u8(bytes[0]).ok_or(SgdbError::Corrupt)
            }
            Some(_) => Err(SgdbError::Corrupt),
            None => Ok(MemoryState::Active),
        }
    }

    /// Seta estado lógico (persiste em `sys/state/`). Estado é metadado de
    /// memória — a deleção FÍSICA continua sendo via `Storage::delete`.
    /// AUD-W1-07: grava/atualiza o marcador de esquecimento de `memory_id`.
    /// `audit_seq = 0` antes do elo existir; o `forget_purge` reescreve com o
    /// seq real. Idempotente — reescrever o mesmo marcador é no-op lógico.
    pub(crate) fn write_forgotten(
        &mut self,
        memory_id: &str,
        sk: &str,
        tick: u64,
        audit_seq: u64,
    ) -> Result<(), SgdbError> {
        let val = alloc::format!("{tick}:{audit_seq}:{sk}");
        self.storage.put(&forgotten_key(memory_id), val.as_bytes())
    }

    /// Lê o marcador: `(tick, audit_seq, storage_key)`.
    pub(crate) fn read_forgotten(
        &mut self,
        memory_id: &str,
    ) -> Result<Option<(u64, u64, String)>, SgdbError> {
        let Some(bytes) = self.storage.get(&forgotten_key(memory_id))? else {
            return Ok(None);
        };
        let text = core::str::from_utf8(&bytes)
            .map_err(|_| SgdbError::Invalid("corrupt forgotten marker"))?;
        let mut parts = text.splitn(3, ':');
        let parse = |v: Option<&str>| -> Result<u64, SgdbError> {
            v.and_then(|s| s.parse::<u64>().ok())
                .ok_or(SgdbError::Invalid("corrupt forgotten marker"))
        };
        let tick = parse(parts.next())?;
        let seq = parse(parts.next())?;
        let sk = parts
            .next()
            .ok_or(SgdbError::Invalid("corrupt forgotten marker"))?;
        Ok(Some((tick, seq, String::from(sk))))
    }

    /// O `memory_id` foi esquecido neste nó (marcador em `sys/forgotten/`)?
    pub(crate) fn is_forgotten(&mut self, memory_id: &str) -> Result<bool, SgdbError> {
        Ok(self.read_forgotten(memory_id)?.is_some())
    }

    pub fn set_state(&mut self, sk: &str, st: MemoryState) -> Result<(), SgdbError> {
        // AUDIT (1.3): estado ≠ Active cria side-table `sys/state/` — recusa
        // chave fantasma ANTES de gravar, senão `validate()` flagga órfã
        // (mesma família do bughunt do hot-test via MCP). `Active` é
        // remove-only e inócuo (supersede marca new→Active antes do new
        // existir); `import_record` grava o doc antes de setar estado.
        if st != MemoryState::Active && self.get_by_storage_key(sk)?.is_none() {
            return Err(SgdbError::Invalid("set_state: no memory at key"));
        }
        // side-table persistente => doc persistente (v1.4.4, ver write_meta)
        self.materialize_ram_doc(sk)?;
        let k = state_key(sk);
        if st == MemoryState::Active {
            // Active = default: remove o registro lateral SOMENTE se existir
            // (LOW #5, review P6 — delete incondicional cresceria o log com
            // tombstone para chave nunca setada, ex: todo supersede novo→Active)
            if self.storage.get(&k)?.is_some() {
                self.storage.delete(&k)?;
            }
        } else {
            self.storage.put(&k, &[st as u8])?;
        }
        Ok(())
    }

    /// Janela de validade de um doc (#9): `from ≤ now < until`. `until <= from`
    /// remove a marcação (validade infinita = default). Side-table
    /// `sys/validity/` via Storage cru — NMD1 intacto.
    pub fn set_validity(&mut self, sk: &str, from: u64, until: u64) -> Result<(), SgdbError> {
        // side-table persistente => doc persistente (v1.4.4, ver write_meta)
        self.materialize_ram_doc(sk)?;
        let k = validity_key(sk);
        if until <= from {
            self.storage.delete(&k)?;
        } else {
            let mut v = Vec::with_capacity(16);
            v.extend_from_slice(&from.to_le_bytes());
            v.extend_from_slice(&until.to_le_bytes());
            self.storage.put(&k, &v)?;
        }
        Ok(())
    }

    /// Janela de validade BRUTA de `sk` (`sys/validity/`) — `None` = sem
    /// marcação (sempre válido). Usada na exportação de `MemoryRecord`
    /// (P0-5): a janela viaja com o doc na replicação.
    pub fn validity_window(&mut self, sk: &str) -> Option<(u64, u64)> {
        self.validity_window_checked(sk).ok().flatten()
    }

    pub(crate) fn validity_window_checked(
        &mut self,
        sk: &str,
    ) -> Result<Option<(u64, u64)>, SgdbError> {
        match self.storage.get(&validity_key(sk))? {
            Some(bytes) if bytes.len() == 16 => Ok(Some((
                u64::from_le_bytes([
                    bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
                ]),
                u64::from_le_bytes([
                    bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14],
                    bytes[15],
                ]),
            ))),
            Some(_) => Err(SgdbError::Corrupt),
            None => Ok(None),
        }
    }

    /// `true` se o doc está válido em `now`. Sem marcação = sempre válido.
    pub fn validity_at(&mut self, sk: &str, now: u64) -> bool {
        match self.storage.get(&validity_key(sk)) {
            Ok(Some(b)) if b.len() == 16 => {
                let from = u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
                let until =
                    u64::from_le_bytes([b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]]);
                from <= now && now < until
            }
            _ => true,
        }
    }

    /// Invalida em `now` (preserva o `from` original, seta `until = now`).
    pub fn invalidate(&mut self, sk: &str, now: u64) -> Result<(), SgdbError> {
        let from = match self.storage.get(&validity_key(sk)) {
            Ok(Some(b)) if b.len() == 16 => {
                u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
            }
            _ => 0,
        };
        self.set_validity(sk, from, now)
    }

    /// TTL per-key (v1.1.15): `expires_at` em `now`-units. `expires_at=0`
    /// limpa (sem TTL = retenção infinita, default).
    pub fn set_ttl(&mut self, sk: &str, expires_at: u64) -> Result<(), SgdbError> {
        let k = ttl_key(sk);
        if expires_at == 0 {
            self.storage.delete(&k)?;
        } else {
            self.storage.put(&k, &expires_at.to_le_bytes())?;
        }
        Ok(())
    }

    /// Lê o TTL bruto (`None` = sem TTL).
    pub fn ttl_of(&mut self, sk: &str) -> Option<u64> {
        match self.storage.get(&ttl_key(sk)) {
            Ok(Some(b)) if b.len() == 8 => Some(u64::from_le_bytes([
                b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
            ])),
            _ => None,
        }
    }

    /// Expirado em `now` (`expires_at <= now`, `0` nunca expira).
    #[allow(dead_code)]
    pub fn ttl_expired(&mut self, sk: &str, now: u64) -> bool {
        matches!(self.ttl_of(sk), Some(e) if e != 0 && e <= now)
    }

    /// Evento temporal (v1.1.15): liga `sk` ao fato evolutivo `state_key`
    /// (`event_end=0` = aberto). `state_key` vazio limpa a marcação.
    pub fn set_event(
        &mut self,
        sk: &str,
        state_key: &str,
        event_end: u64,
    ) -> Result<(), SgdbError> {
        let k = event_key(sk);
        if state_key.is_empty() {
            self.storage.delete(&k)?;
            return Ok(());
        }
        if state_key.len() > crate::limits::MAX_KLEN {
            return Err(SgdbError::Invalid("state_key exceeds MAX_KLEN"));
        }
        let mut v = Vec::with_capacity(2 + state_key.len() + 8);
        v.extend_from_slice(&(state_key.len() as u16).to_le_bytes());
        v.extend_from_slice(state_key.as_bytes());
        v.extend_from_slice(&event_end.to_le_bytes());
        self.storage.put(&k, &v)?;
        Ok(())
    }

    /// Lê `(state_key, event_end)` (`None` = sem evento).
    pub fn event_of(&mut self, sk: &str) -> Option<(String, u64)> {
        let b = self.storage.get(&event_key(sk)).ok()??;
        if b.len() < 10 {
            return None;
        }
        let slen = u16::from_le_bytes([b[0], b[1]]) as usize;
        if b.len() != 2 + slen + 8 {
            return None;
        }
        let s = core::str::from_utf8(&b[2..2 + slen]).ok()?;
        let mut end = [0u8; 8];
        end.copy_from_slice(&b[2 + slen..]);
        Some((String::from(s), u64::from_le_bytes(end)))
    }

    /// Deleção FÍSICA por storage key canônica (`md/Lx/...`): remove do
    /// Storage (tombstone) + side-tables (`sys/state/`, `sys/validity/`) +
    /// índices derivados (ART, lexical, id→sk).
    ///
    /// Distinta de `set_state`/`supersede`/`invalidate` (invalidar-NÃO-
    /// deletar): aqui o doc SOME da história. O BQ é um índice flat
    /// append-only SEM remoção O(1) — as entradas ficam inertes (o recall
    /// resolve id→storage key e pula as que não resolvem; o rebuild/
    /// compactação eventualmente as reclama).
    ///
    /// Retorna `true` se o doc existia (RAM L0/L1 ou Storage) antes da
    /// remoção.
    pub fn delete(&mut self, sk: &str) -> Result<bool, SgdbError> {
        let old_bytes = self.storage.get(sk.as_bytes())?;
        let existed = self.ram_l0l1.contains_key(sk) || old_bytes.is_some();
        // ADC-lite: o vetor morto sai da média (média exata sem scan).
        if let Some(b) = old_bytes {
            if crate::ctype::key_carries_embedding(sk) {
                if let Ok(d) = MemoryDoc::decode(&b) {
                    if let Some(v) = Self::payload_floats(&d.payload) {
                        self.unnote_vec(&v);
                    }
                }
            }
        }
        self.purge_slot(sk)?;
        // v1.6.0-fix (auditoria): o companion `/L2/` é o MESMO datum em forma
        // de texto — deixá-lo vivo mantinha o TEXTO da memória deletada
        // recuperável por 4 rotas (recall lexical, `text_of`,
        // `resources/read`, `changes_since`), contradizendo o contrato do
        // `forget_purge` ("a memória some do recall; a evidência que sobrevive
        // é o elo de auditoria"). Companion não é memória independente: morre
        // com o primário. Idempotente — sem companion, purge é no-op.
        if crate::ctype::key_carries_embedding(sk) {
            self.purge_slot(&crate::sgdb::companion_key(sk))?;
        }
        Ok(existed)
    }

    /// Remove o slot INTEIRO de uma storage key (doc + side-tables + entradas
    /// em TODOS os índices derivados). Corpo extraído do `delete` (v1.6.0-fix)
    /// para a cascata do companion reusar o MESMO código — regra única, N sites
    /// (a cópia divergiria no N-ésimo, lição v1.1.25).
    fn purge_slot(&mut self, sk: &str) -> Result<(), SgdbError> {
        // AUDIT-A07: o DOC era o PRIMEIRO delete; uma falha depois deixava o
        // registro fora do log com ART/lexical ainda apontando para ele
        // (`get` → Corrupt até rebuild). Agora o doc é a ÚLTIMA operação de
        // storage: todo passo que pode falhar roda antes, e as mutações de
        // índice só começam depois que o delete do doc sucedeu. Um Err deixa
        // o doc vivo E indexado (no máximo side-tables se foram — lazy).
        //
        // A meta é lida antes de sumir: dela saem version_id e entidades.
        let got_meta = self.storage.get(&meta_key(sk))?;
        let mut dead_entities: Vec<String> = Vec::new();
        let mut dead_version: Option<String> = None;
        if let Some(b) = got_meta {
            if let Ok(m) = MemoryMeta::decode(&b) {
                dead_version = Some(m.version_id);
                dead_entities = m.entities;
            }
        }
        // side-tables da memória morrem com ela (estado + validade + meta)
        self.storage.delete(&state_key(sk))?;
        self.storage.delete(&validity_key(sk))?;
        self.storage.delete(&ttl_key(sk))?;
        self.storage.delete(&event_key(sk))?;
        // índice reverso da versão morre com a memória (DAG causal)
        if let Some(vid) = &dead_version {
            self.storage.delete(&version_key(vid))?;
        }
        self.storage.delete(&meta_key(sk))?;
        // relações L6 envolvendo a memória morta somem com ela (topologia)
        self.remove_relations_for(sk)?;
        // Última operação fallible: o doc. Daqui para baixo, só RAM.
        self.storage.delete(sk.as_bytes())?;
        self.ram_l0l1.remove(sk);
        // v1.2.1: remove SÓ as entidades declaradas por esta sk (a meta foi
        // lida acima) — o remove_entities() antigo varria o entity_index
        // INTEIRO por delete (segundo achado O(N) do bench_delete_cost).
        self.remove_entities_exact(sk, &dead_entities);
        self.art.delete(sk);
        self.lexical.remove(sk);
        // desliga o mapeamento id → sk: candidatos BQ desses ids são pulados.
        // v1.2.1: via reverso sk_ids — O(ids do doc), não O(id_to_sk).
        let dead: Vec<u64> = self.sk_ids.remove(sk).unwrap_or_default();
        for id in dead {
            self.id_to_sk.remove(&id);
        }
        // e o vínculo (nó, contador) → sk morre com o doc (anti-entropy).
        // v1.2.1: via índice REVERSO (sk → entries) — O(entries do doc), não
        // O(clock_index inteiro). Sem o reverso: 0,31→1,86 ms/delete com
        // N=5k→20k (linear, ~240× o write); com ele, consulta direta.
        if let Some(entries) = self.sk_clocks.remove(sk) {
            for key in entries {
                if let Some(v) = self.clock_index.get_mut(&key) {
                    v.retain(|k| k != sk);
                    if v.is_empty() {
                        self.clock_index.remove(&key);
                    }
                }
            }
        }
        Ok(())
    }

    /// Exporta uma memória como UNIDADE de replicação (P0-5): doc NMD1 com
    /// meta anexada + estado lógico + janela de validade. `None` = sem doc
    /// na chave. O lado remoto reimporta com `import_record` — estado e
    /// validade NÃO são mais perdidos no diff/pull (contradição #2).
    pub fn export_record(&mut self, sk: &str) -> Result<Option<MemoryRecord>, SgdbError> {
        let Some(doc) = self.get_by_storage_key(sk)? else {
            return Ok(None);
        };
        let state = self.get_state(sk);
        let validity = self.validity_window(sk);
        Ok(Some(MemoryRecord::new(doc, state, validity)))
    }

    /// Importa uma `MemoryRecord` replicada: grava o NMD1 SEM tick local (o
    /// receptor não vira escritor), preserva a meta do criador (ou deriva
    /// identidade determinística do relógio para registros pré-v0.6) e aplica
    /// estado + validade que viajam no record. Indexa ART/BQ/lexical como
    /// qualquer put.
    pub fn import_record(&mut self, mut rec: MemoryRecord) -> Result<u64, SgdbError> {
        if rec.doc.meta.is_none() {
            rec.doc.meta = Some(meta_for_import(&rec.doc));
        }
        let sk = rec.doc.storage_key();
        // AUD-W1-07: marcador de esquecimento e barreira DURA — nem import
        // local nem sync de peer reintroduzem a memória apagada.
        if let Some(mid) = rec.doc.meta.as_ref().map(|m| m.memory_id.clone()) {
            if self.is_forgotten(&mid)? {
                return Err(SgdbError::Invalid(
                    "memory was forgotten (sys/forgotten marker blocks re-import)",
                ));
            }
        }
        let id = self.put_inner(rec.doc, false)?;
        // AUD-W1-09: contadores no overflow da meta viajam com o record mas
        // não no NMD1 — entram no clock_index explicitamente.
        if let Some(m) = self.meta(&sk)? {
            self.index_clock_entries(&sk, &m.clock_overflow);
        }
        // side-metadata viaja com o doc (P0-5)
        self.set_state(&sk, rec.state)?;
        match rec.validity {
            Some((from, until)) => self.set_validity(&sk, from, until)?,
            None => self.set_validity(&sk, 0, 0)?, // sem marcação → limpa a local
        }
        Ok(id)
    }
}

/// Tolerância RELATIVA entre duas somas do corpus (v1.1.21, ADR-0011 §float).
///
/// f64 tem ~1e-16 de precisão relativa; a adição de N parcelas `f32` (exatas em
/// f64) em ordens diferentes acumula erro relativo da ordem de `N·eps` (~1e-11
/// para N=1e5). `1e-9` fica acima disso e ordens de magnitude abaixo de qualquer
/// deriva real (uma parcela faltante desloca a soma muito mais que isso).
const CORPUS_SUM_REL_TOL: f64 = 1e-9;

/// Acumula `v` no mapa de somas por dim, ignorando vetores com qualquer
/// componente não-finito POR INTEIRO (texto reinterpretado como f32 gera
/// NaN/Inf — não pode contaminar a média).
///
/// Compartilhado por `note_vec` (incremental) e `recompute_corpus_sums`
/// (referência do `validate`): a MESMA acumulação nos dois lados é o que torna
/// a comparação significativa.
fn corpus_add(map: &mut BTreeMap<usize, (Vec<f64>, u64)>, v: &[f32], sign: i64) {
    if v.is_empty() || v.iter().any(|x| !x.is_finite()) {
        return;
    }
    let dim = v.len();
    if sign < 0 && !map.contains_key(&dim) {
        return; // nada a subtrair: não cria entrada zerada
    }
    let delta = sign as f64;
    let remove = {
        let (sum, count) = map
            .entry(dim)
            .or_insert_with(|| (alloc::vec![0.0f64; dim], 0));
        for (i, s) in sum.iter_mut().enumerate() {
            let x = v[i];
            if x.is_finite() {
                *s += delta * x as f64;
            }
        }
        if sign >= 0 {
            *count = count.saturating_add(sign as u64);
            false
        } else {
            *count = count.saturating_sub(sign.unsigned_abs());
            *count == 0
        }
    };
    if remove {
        map.remove(&dim);
    }
}

/// Divergencia de era entre a largura do bitvec (words de 64 bits) e a dim do
/// payload f32. 1 word cobre 1..=64 dims (o BQ preenche os bits restantes),
/// entao a comparacao e por BUCKET: `ceil(dim/64) != words`. Comparar
/// `words*64 != dim` acusava todo embedding de dim < 64 (falso positivo).
fn era_bucket_diverges(bitvec_words: usize, payload_dim: usize) -> bool {
    payload_dim.div_ceil(64) != bitvec_words
}

/// Mesma magnitude relativa dentro de `CORPUS_SUM_REL_TOL` (com piso absoluto
/// de `1.0` para o caso de cancelamento total — soma ~0).
fn sums_within_tolerance(a: &[f64], b: &[f64]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    for (x, y) in a.iter().zip(b.iter()) {
        let scale = x.abs().max(y.abs()).max(1.0);
        if (x - y).abs() > CORPUS_SUM_REL_TOL * scale {
            return false;
        }
    }
    true
}

/// Meta determinística para um doc REPLICADO sem meta (pré-v0.6): autor =
/// nó com o maior contador no relógio (tie-break: menor node_id) — nunca
/// reivindica autoria local de uma memória vinda de outro nó.
fn meta_for_import(doc: &MemoryDoc) -> MemoryMeta {
    let mut author = 0u8;
    let mut maxc = 0u64;
    for (n, c) in doc.clock.entries() {
        if c > maxc || (c == maxc && n < author) {
            maxc = c;
            author = n;
        }
    }
    let mid = generate_memory_id(author, maxc, doc.layer, &doc.key);
    MemoryMeta {
        memory_id: mid.clone(),
        version_id: mid, // import sem meta: a versão do autor == slot
        source: author,
        confidence: 1.0,
        importance: doc.layer.default_importance(),
        created_tick: maxc,
        parent_ids: Vec::new(),
        clock_overflow: doc.clock.overflow.clone(),
        last_reinforced: 0,
        scope: doc
            .meta
            .as_ref()
            .map(|m| m.scope.clone())
            .unwrap_or_default(),
        entities: doc
            .meta
            .as_ref()
            .map(|m| m.entities.clone())
            .unwrap_or_default(),
        content_type: doc.meta.as_ref().and_then(|m| m.content_type.clone()),
        scope_dims: doc
            .meta
            .as_ref()
            .map(|m| m.scope_dims.clone())
            .unwrap_or_default(),
        model_id: doc
            .meta
            .as_ref()
            .map(|m| m.model_id.clone())
            .unwrap_or_default(),
        authority: doc.meta.as_ref().map(|m| m.authority).unwrap_or(0),
    }
}

/// Put conveniência com texto.
pub fn remember_text(
    engine: &mut AiosDatabaseEngine,
    layer: MemoryLayer,
    key: &str,
    text: &str,
) -> Result<u64, SgdbError> {
    let doc = MemoryDoc::new(layer, key, text.as_bytes().to_vec());
    engine.put(doc)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// AUD-W3-07: `changes_since_clock_limited` e `keys_since_clock` sao a
    /// MESMA varredura do `clock_index` — a versao de keys e o range inteiro
    /// sem o `max`, e a pagina nunca corta um tick no meio. Mutacao: mudar um
    /// dos dois caminhos (ex. `keys_since_clock` voltar a varrer sem o range
    /// limite) quebra a paridade.
    #[test]
    fn clock_range_shared_matches_both_paths() {
        let mut e = AiosDatabaseEngine::new(1, Box::new(crate::storage::InMemory::new()));
        for i in 0..4u8 {
            let key = alloc::format!("md/L3/clockshared/{i:03}");
            let mut doc = MemoryDoc::new(MemoryLayer::L3EpisodicLong, &key, alloc::vec![i]);
            doc.clock.tick(1);
            e.put(doc).unwrap();
        }
        let full = e.collect_clock_range(1, 0, usize::MAX);
        assert_eq!(full.len(), 4, "uma entrada por write local: {full:?}");
        let keys: alloc::vec::Vec<String> = full.iter().map(|(_, k)| k.clone()).collect();
        assert_eq!(e.keys_since_clock(1, 0), keys, "keys == range inteiro");
        // `since` corta: cada write tickou um contador distinto.
        let after_first = e.keys_since_clock(1, full[0].0);
        assert_eq!(after_first.len(), 3, "{after_first:?}");
        // Pagina de 1: para no tick, nunca no meio dele. Como cada tick tem
        // uma key so, a pagina e' exatamente 1 — e o cursor (o tick devolvido)
        // e' o indice da proxima chamada.
        let page = e.changes_since_clock_limited(1, 0, 1);
        assert_eq!(page.len(), 1, "{page:?}");
        assert_eq!(page[0].0, full[0].0);
        let rest = e.changes_since_clock_limited(1, page[0].0, usize::MAX);
        assert_eq!(rest.len(), 3, "{rest:?}");
        // max = 0 e since = u64::MAX: nada (sem overflow de `since + 1`).
        assert!(e.changes_since_clock_limited(1, 0, 0).is_empty());
        assert!(e.keys_since_clock(1, u64::MAX).is_empty());
    }

    /// AUD-W3-07: `bq_live` no snapshot deixou de ser lido-e-descartado; um
    /// snapshot que MENTE a contagem de vetores vivos cai no rebuild (o fp
    /// sozinho nao pega: ele conta vivos, nao entries).
    #[test]
    fn mount_rejects_lying_bq_live() {
        use crate::idx_snapshot::{
            idx2_join, idx2_part_key, idx2_split, Idx2Header, IndexSnapshot,
        };
        let mut e = AiosDatabaseEngine::new(1, Box::new(crate::storage::InMemory::new()));
        let key = "md/L4/live/001";
        let v = [1.0f32, 0.0, 0.0, 0.0];
        let mut payload = alloc::vec::Vec::new();
        for f in v {
            payload.extend_from_slice(&f.to_le_bytes());
        }
        let mut doc = MemoryDoc::new(MemoryLayer::L4Semantic, key, payload);
        // So embedding DECLARADO (bitvec) entra no BQ (S1) — sem bitvec o
        // doc e' texto e o snapshot nao tem vetor vivo nenhum.
        doc.bitvec = Some(crate::bq::quantize_f32(&v));
        doc.clock.tick(1);
        e.put(doc).unwrap();
        e.persist_index_snapshot(10).unwrap();

        // Le o blob IDX2 (header + chunks), junta e decodifica o snapshot.
        let skey = AiosDatabaseEngine::IDX_SNAPSHOT_KEY;
        let header_raw = e.storage.get(skey.as_bytes()).unwrap().expect("snapshot");
        let header = Idx2Header::decode(&header_raw).expect("header IDX2");
        let mut parts: alloc::vec::Vec<Option<alloc::vec::Vec<u8>>> =
            alloc::vec::Vec::with_capacity(header.n_parts as usize);
        for i in 0..header.n_parts as usize {
            parts.push(e.storage.get(idx2_part_key(i).as_bytes()).unwrap());
        }
        let blob = idx2_join(&header, &parts).unwrap();
        let mut snap = IndexSnapshot::decode(&blob).unwrap();
        assert_eq!(snap.bq_live, 1, "um vetor vivo no BQ");
        // Sem marcador de fechamento limpo NAO monta (conservador: ausente =
        // dirty). E um snapshot "dirty" explicito tambem nao.
        assert_eq!(
            e.try_mount_index_snapshot().unwrap(),
            None,
            "snapshot sem marcador clean nao pode montar"
        );
        e.storage
            .put(
                AiosDatabaseEngine::IDX_SNAPSHOT_STATE_KEY.as_bytes(),
                AiosDatabaseEngine::IDX_SNAPSHOT_DIRTY,
            )
            .unwrap();
        assert_eq!(
            e.try_mount_index_snapshot().unwrap(),
            None,
            "snapshot dirty nao pode montar"
        );
        e.mark_index_snapshot_clean().unwrap();
        // Snapshot HONESTO + clean monta.
        assert_eq!(e.try_mount_index_snapshot().unwrap(), Some(1));

        // Reescreve o snapshot com a contagem MENTINDO por um.
        snap.bq_live += 1;
        let forged = snap.encode();
        let (h2, p2) = idx2_split(&forged, header.written_at, header.chunk_len as usize);
        e.storage.put(skey.as_bytes(), &h2.encode()).unwrap();
        for (i, part) in p2.iter().enumerate() {
            e.storage.put(idx2_part_key(i).as_bytes(), part).unwrap();
        }
        assert_eq!(
            e.try_mount_index_snapshot().unwrap(),
            None,
            "bq_live inconsistente tem de cair no rebuild"
        );
        // AUDIT-A09: o ramo de falha limpa TAMBÉM BQ/lexical/clock — sem
        // rebuild, `try_mount_index_snapshot` (público) não pode devolver um
        // engine meio-populado.
        assert_eq!(e.bq_live_count(), 0, "BQ não pode sobrar meio-populado");
        assert_eq!(e.lexical.len(), 0);
        assert_eq!(e.own_clock_watermark, 0);
        assert!(e.sk_clocks.is_empty());
        assert!(e.clock_index.is_empty());

        // Agora o ramo do FINGERPRINT: bq_live correto, fp divergente.
        snap.bq_live -= 1;
        snap.fingerprint ^= 1;
        let forged_fp = snap.encode();
        let (h3, p3) = idx2_split(&forged_fp, header.written_at, header.chunk_len as usize);
        e.storage.put(skey.as_bytes(), &h3.encode()).unwrap();
        for (i, part) in p3.iter().enumerate() {
            e.storage.put(idx2_part_key(i).as_bytes(), part).unwrap();
        }
        e.mark_index_snapshot_clean().unwrap();
        assert_eq!(
            e.try_mount_index_snapshot().unwrap(),
            None,
            "fingerprint divergente tem de cair no rebuild"
        );
        assert_eq!(e.bq_live_count(), 0);
        assert_eq!(e.lexical.len(), 0);
        assert_eq!(e.own_clock_watermark, 0);
        assert!(e.sk_clocks.is_empty());
    }

    fn meta_with_parents(prefix: &str, n: usize) -> MemoryMeta {
        MemoryMeta {
            memory_id: String::from("aabbccddeeff00112233445566778899"),
            version_id: String::from("00112233445566778899aabbccddeeff"),
            source: 1,
            confidence: 1.0,
            importance: 0.5,
            created_tick: 1,
            parent_ids: (0..n).map(|i| alloc::format!("{prefix}{i}")).collect(),
            clock_overflow: Vec::new(),
            last_reinforced: 0,
            scope: String::new(),
            entities: Vec::new(),
            content_type: None,
            scope_dims: crate::memory_doc::ScopeDims::new(),
            model_id: String::new(),
            authority: 0,
        }
    }

    /// AUD-W1-05 — mutacao que deve falhar: remover o `trim_parent_ids` do
    /// pos-match de `persist_meta` (o blob passa de MAX_PARENT_IDS).
    #[test]
    fn parent_ids_window_applies_to_all_persist_branches() {
        let mut e = AiosDatabaseEngine::new(1, Box::new(crate::storage::InMemory::new()));
        let mut doc = MemoryDoc::new(MemoryLayer::L5Procedural, "md/L3/win/001", alloc::vec![1]);
        doc.clock.tick(1);
        doc.meta = Some(meta_with_parents("a", 100));
        // ramo (None, Some(d)): primeira meta do slot
        let (_prior, first, _, _) = e.persist_meta("md/L3/win/001", &doc, false).unwrap();
        assert_eq!(first.parent_ids.len(), crate::limits::MAX_PARENT_IDS);
        assert_eq!(first.parent_ids.last().map(String::as_str), Some("a99"));
        // ramo (Some(e), Some(d)): merge com a meta existente
        let (_prior, second, _, _) = e.persist_meta("md/L3/win/001", &doc, false).unwrap();
        assert_eq!(second.parent_ids.len(), crate::limits::MAX_PARENT_IDS);

        // `write_meta` (add_parents) aplica a mesma janela.
        let mut d2 = MemoryDoc::new(MemoryLayer::L5Procedural, "md/L3/win/002", alloc::vec![2]);
        d2.clock.tick(1);
        let sk2 = d2.storage_key();
        e.put(d2).unwrap();
        let parents: Vec<String> = (0..100).map(|i| alloc::format!("b{i}")).collect();
        e.add_parents(&sk2, &parents).unwrap();
        let m = e.read_meta(&sk2).unwrap();
        assert_eq!(m.parent_ids.len(), crate::limits::MAX_PARENT_IDS);
        assert_eq!(m.parent_ids.last().map(String::as_str), Some("b99"));
    }

    /// Audit-triade V-1 (A-1b): o overflow do relogio vai ate
    /// `MAX_OVERFLOW_NODES` (248), mas `MemoryMeta::try_encode` recusava >8
    /// com o comentario "impossivel pela construcao" — FALSO
    /// (`set_counter` registra nos 9..=255 no overflow, e `persist_meta`
    /// copia `doc.clock.overflow` inteiro). Um doc com 12 nos no overflow
    /// fazia o `put` devolver `Err` DEPOIS do doc ja gravado. Mutacao: voltar
    /// o bound para 8 mata este teste (o `.unwrap()` do put morre).
    #[test]
    fn overflow_clock_beyond_eight_persists_meta() {
        let mut db = crate::Sgdb::open(crate::storage::InMemory::new()).unwrap();
        let mut doc = MemoryDoc::new(MemoryLayer::L4Semantic, "ov12", alloc::vec![1, 2, 3, 4]);
        // 1..=8 preenchem os SLOTS FIXOS; 9..=20 (12 nós) caem no OVERFLOW —
        // `set_counter` usa os fixos primeiro, então o overflow só cresce
        // depois do 8º nó distinto (lição do primeiro run: 5 ≠ 12).
        for n in 1..=20u8 {
            doc.clock.set_counter(n, 1);
        }
        // (sem tick aqui: o próprio `put_inner` ticka o nó local)
        db.put(doc).unwrap();
        let m = db.meta("md/L4/ov12").unwrap().expect("meta persistiu");
        assert_eq!(
            m.clock_overflow.len(),
            12,
            "o overflow inteiro persiste na meta (o NMD1 so guarda os 72B)"
        );
        // e o overflow re-funde no get via `attach_meta_checked`
        let d = db.get(MemoryLayer::L4Semantic, "ov12").unwrap().unwrap();
        assert_eq!(d.clock.counter_of(20), 1, "no 20 sobrevive pela meta");
        assert_eq!(
            d.clock.counter_of(1),
            2,
            "no local: 1 do set_counter + 1 tick do put_inner"
        );
    }

    /// Audit-triade V-1: doc + `sys/version/` + `sys/meta/` vao num UNICO
    /// `put_many`. Um backend que falha o lote INTEIRO nao pode deixar o doc
    /// gravado com a meta velha. Mutacao: voltar o `storage.put(sk, &blob)`
    /// separado (doc antes de `persist_meta`) mata este teste — o doc v2
    /// entra no storage enquanto o lote "falha" (no espy o put nunca falha,
    /// entao o put v2 inteiro sucede e o payload vaza).
    #[test]
    fn failing_meta_batch_leaves_doc_and_meta_consistent() {
        struct BatchFailSpy {
            inner: crate::storage::InMemory,
            batches: u32,
        }
        impl crate::storage::Storage for BatchFailSpy {
            fn name(&self) -> &'static str {
                "batch-fail-spy"
            }
            fn put(&mut self, k: &[u8], v: &[u8]) -> Result<(), SgdbError> {
                self.inner.put(k, v)
            }
            fn get(&mut self, k: &[u8]) -> Result<Option<Vec<u8>>, SgdbError> {
                self.inner.get(k)
            }
            fn scan_prefix(&mut self, p: &[u8]) -> Result<crate::storage::ScanResult, SgdbError> {
                self.inner.scan_prefix(p)
            }
            fn delete(&mut self, k: &[u8]) -> Result<(), SgdbError> {
                self.inner.delete(k)
            }
            // O espy falha o SEGUNDO lote ANTES de escrever qualquer item —
            // é o rollback que o FileStorage dá por construção (AUD-W1-11).
            fn put_many(&mut self, items: &[(&[u8], &[u8])]) -> Result<(), SgdbError> {
                self.batches = self.batches.saturating_add(1);
                if self.batches == 2 {
                    return Err(SgdbError::Storage("injected batch failure"));
                }
                for (k, v) in items {
                    self.inner.put(k, v)?;
                }
                Ok(())
            }
        }
        let mut db = crate::Sgdb::open(BatchFailSpy {
            inner: crate::storage::InMemory::new(),
            batches: 0,
        })
        .unwrap();
        let mut d1 = MemoryDoc::new(MemoryLayer::L4Semantic, "k", alloc::vec![1, 1, 1, 1]);
        d1.clock.tick(1);
        db.put(d1).unwrap(); // lote 1: doc + meta gravados
        let v1_version = db.version_of("md/L4/k").unwrap().expect("meta da v1");
        let mut d2 = MemoryDoc::new(MemoryLayer::L4Semantic, "k", alloc::vec![2, 2, 2, 2]);
        d2.clock.tick(1);
        d2.clock.tick(1);
        // Lote 2 falha INTEIRO: nada da v2 pode vazar (doc, version, meta).
        assert!(db.put(d2).is_err(), "o 2o lote foi injetado para falhar");
        let got = db.get(MemoryLayer::L4Semantic, "k").unwrap().unwrap();
        assert_eq!(
            got.payload,
            alloc::vec![1, 1, 1, 1],
            "doc v2 nao vazou (lote atomico, rollback do backend)"
        );
        assert_eq!(
            db.version_of("md/L4/k").unwrap().as_deref(),
            Some(v1_version.as_str()),
            "meta continua a v1 (nenhum write parcial)"
        );
    }

    /// O caso que MOTIVA a tolerância: somas f64 corretas mas acumuladas em
    /// ordens diferentes não são bit-idênticas (adição não é associativa).
    #[test]
    fn tolerance_accepts_accumulation_order_difference() {
        let a = [0.1 + 0.2 + 0.3];
        let b = [0.3 + 0.2 + 0.1];
        assert!(sums_within_tolerance(&a, &b), "mesma soma, ordem diferente");
        assert!(sums_within_tolerance(&[0.0], &[0.0]));
    }

    /// Deriva REAL (uma parcela faltante) tem de ser rejeitada — senão o check
    /// seria decorativo.
    #[test]
    fn tolerance_rejects_real_drift() {
        assert!(!sums_within_tolerance(&[10.0, 0.0], &[13.0, 0.0]));
        assert!(!sums_within_tolerance(&[0.0], &[0.5]));
        assert!(!sums_within_tolerance(&[1.0], &[-1.0]));
    }

    /// Dimensões diferentes nunca são "quase iguais".
    #[test]
    fn tolerance_rejects_length_mismatch() {
        assert!(!sums_within_tolerance(&[1.0, 2.0], &[1.0]));
    }

    /// Era: 1 word cobre 1..=64 dims. Dim < 64 com 1 word NÃO é divergência
    /// (o BQ preenche); bucket diferente É.
    #[test]
    fn era_bucket_only_flags_real_width_mismatch() {
        assert!(!era_bucket_diverges(1, 4), "4 f32 cabem em 1 word");
        assert!(!era_bucket_diverges(1, 64));
        assert!(!era_bucket_diverges(16, 1024));
        assert!(era_bucket_diverges(16, 4), "bitvec 1024 vs payload 4 = era");
        assert!(era_bucket_diverges(1, 128), "payload maior que o bitvec");
    }
}

#[cfg(test)]
mod d6_corpus_sign {
    use super::*;

    /// AUDIT-1.8.3 D-6: `+1` e `-1` são a MESMA regra (não dois loops). Soma
    /// e contagem voltam ao estado inicial; dim zerada sai do mapa.
    #[test]
    fn corpus_add_is_reversible() {
        let mut map: BTreeMap<usize, (Vec<f64>, u64)> = BTreeMap::new();
        let v = [0.5f32, -1.25, 3.0];
        corpus_add(&mut map, &v, 1);
        corpus_add(&mut map, &v, 1);
        assert_eq!(map[&3].1, 2);
        assert!((map[&3].0[0] - 1.0).abs() < 1e-12);
        corpus_add(&mut map, &v, -1);
        assert_eq!(map[&3].1, 1);
        corpus_add(&mut map, &v, -1);
        assert!(map.is_empty(), "dim zerada tem de sair do mapa");
        // vetor com não-finito é ignorado por INTEIRO nos dois sentidos
        corpus_add(&mut map, &[f32::NAN, 1.0], 1);
        assert!(map.is_empty());
    }
}
