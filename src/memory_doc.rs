//! ADR-0063 F2 — MemoryDoc L0–L7: layout binário zero-copy-ish (NoProto-inspired).
//! Contrato de formato NMD1 — byte-idêntico ao `k_ai::sgdb::memory_doc` do OS mãe.

use alloc::string::String;
use alloc::vec::Vec;

/// Cognitive memory layers (ADR-0060 / 0063).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryLayer {
    L0Sensory = 0,
    L1Working = 1,
    L2EpisodicShort = 2,
    L3EpisodicLong = 3,
    L4Semantic = 4,
    L5Procedural = 5,
    L6Reserved = 6,
    L7Identity = 7,
}

impl MemoryLayer {
    /// Ponto ÚNICO de validação de layer a partir de bytes externos
    /// (maturation P5 — decode rejeita layer inválida; nenhum valor inválido
    /// entra no storage silenciosamente).
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::L0Sensory),
            1 => Some(Self::L1Working),
            2 => Some(Self::L2EpisodicShort),
            3 => Some(Self::L3EpisodicLong),
            4 => Some(Self::L4Semantic),
            5 => Some(Self::L5Procedural),
            6 => Some(Self::L6Reserved),
            7 => Some(Self::L7Identity),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::L0Sensory => "L0",
            Self::L1Working => "L1",
            Self::L2EpisodicShort => "L2",
            Self::L3EpisodicLong => "L3",
            Self::L4Semantic => "L4",
            Self::L5Procedural => "L5",
            Self::L6Reserved => "L6",
            Self::L7Identity => "L7",
        }
    }

    /// Parse reverso do `as_str` (triagem do consumidor s413, ISSUE 9):
    /// aceita o rótulo curto (`"L4"`) e o nome longo (`"L4Semantic"`).
    /// Nome `from_label` (e não `from_str`) para não colidir com o
    /// `FromStr::from_str` da trait — mesmo padrão do `RelationKind`.
    pub fn from_label(s: &str) -> Option<Self> {
        let short = s.len() == 2 && s.as_bytes()[0] == b'L';
        if short {
            return Self::from_u8(s.as_bytes()[1].wrapping_sub(b'0'));
        }
        ALL_LAYERS.iter().copied().find(|l| long_name(*l) == s)
    }
}

const ALL_LAYERS: [MemoryLayer; 8] = [
    MemoryLayer::L0Sensory,
    MemoryLayer::L1Working,
    MemoryLayer::L2EpisodicShort,
    MemoryLayer::L3EpisodicLong,
    MemoryLayer::L4Semantic,
    MemoryLayer::L5Procedural,
    MemoryLayer::L6Reserved,
    MemoryLayer::L7Identity,
];

fn long_name(l: MemoryLayer) -> &'static str {
    match l {
        MemoryLayer::L0Sensory => "L0Sensory",
        MemoryLayer::L1Working => "L1Working",
        MemoryLayer::L2EpisodicShort => "L2EpisodicShort",
        MemoryLayer::L3EpisodicLong => "L3EpisodicLong",
        MemoryLayer::L4Semantic => "L4Semantic",
        MemoryLayer::L5Procedural => "L5Procedural",
        MemoryLayer::L6Reserved => "L6Reserved",
        MemoryLayer::L7Identity => "L7Identity",
    }
}

/// Estado lógico de uma memória (maturation P5 — modelo mínimo explícito).
///
/// Distingue **deleção física** (remove do storage, via `Storage::delete` /
/// tombstone) de **estado lógico** (memória continua representável na
/// história, apenas marcada). `Active` é o default; `Superseded` preserva a
/// cadeia causal (ex: "mudou para Y" supersede "morava em X") sem apagar X.
///
/// **NÃO é serializado no NMD1** — o contrato byte-idêntico com o OS fica
/// intacto; o estado vive em memória e é persistido em namespace lateral
/// (`sys/state/`, via `Storage` cru — ver engine).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MemoryState {
    #[default]
    Active = 0,
    Superseded = 1,
    Archived = 2,
    Invalidated = 3,
    /// Importância caiu abaixo do limiar — candidata a GC (v0.6).
    /// O ESTADO existe; o motor de decay é fase posterior (sem `tick` ainda).
    Decayed = 4,
}

impl MemoryState {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Active),
            1 => Some(Self::Superseded),
            2 => Some(Self::Archived),
            3 => Some(Self::Invalidated),
            4 => Some(Self::Decayed),
            _ => None,
        }
    }
}

/// Relógio vetorial — **dinâmico** (v0.6): fast path de 8 nós em arrays
/// fixos + `overflow` para nós além do 8º. O NMD1 serializa SÓ os 72B fixos
/// (contrato byte-idêntico com o OS); o overflow persiste via side-table
/// `sys/meta/` (MemoryMeta::clock_overflow) e é re-fundido no `get`.
#[derive(Clone, Debug)]
pub struct VectorClock {
    /// Pares (node_id, counter) densos; slots não usados = 0xFF / 0.
    pub nodes: [u8; 8],
    pub counts: [u64; 8],
    /// Nós além do 8º — registro dinâmico (item 6: dynamic node identity).
    /// Invariante: um nó nunca aparece nos fixos E no overflow.
    pub overflow: Vec<(u8, u64)>,
}

impl Default for VectorClock {
    fn default() -> Self {
        Self::new()
    }
}

/// Limite do registro dinâmico (política bounded): o espaço de u8 tem 256
/// nós; o overflow comporta no máximo 248 (8 fixos). Acima disso o nó é
/// IGNORADO — política explícita e determinística (nunca cresce sem limite).
const MAX_OVERFLOW_NODES: usize = 248;

/// Igualdade SEMÂNTICA: dois relógios são iguais sse o mapeamento
/// (nó → contador) é idêntico — **independente da ordem de inserção nos
/// slots e do overflow**. O derive compararia slots por posição, o que faria
/// dois relógios com a mesma causalidade serem "desiguais".
impl PartialEq for VectorClock {
    fn eq(&self, other: &Self) -> bool {
        for (n, c) in self.iter_nodes() {
            if other.counter_of(n) != c {
                return false;
            }
        }
        for (n, c) in other.iter_nodes() {
            if self.counter_of(n) != c {
                return false;
            }
        }
        true
    }
}

impl Eq for VectorClock {}

impl VectorClock {
    pub fn new() -> Self {
        Self {
            nodes: [0xFF; 8],
            counts: [0; 8],
            overflow: Vec::new(),
        }
    }

    /// Default canônico = `new()` (slots livres = 0xFF). O derive geraria
    /// `nodes: [0u8; 8]` — um relógio com o nó 0 implícito via `counter_of`,
    /// NÃO-vazio semanticamente. Único "vazio" do tipo.
    /// (Triagem do consumidor s413, ISSUE 1.)
    ///
    /// ```
    /// use neural_sgdb::VectorClock;
    /// assert_eq!(VectorClock::default(), VectorClock::new());
    /// assert!(VectorClock::default().is_vacuous());
    /// ```
    pub fn is_vacuous(&self) -> bool {
        self.iter_nodes().all(|(_, c)| c == 0)
    }

    /// Contador do nó `node_id` é exatamente 0 (presente com zero OU
    /// ausente — mesmo predicado semântico do `counter_of`).
    pub fn is_zero_at(&self, node_id: u8) -> bool {
        self.counter_of(node_id) == 0
    }

    /// Todos os pares (nó, contador): fixos + overflow, sem duplicatas.
    fn iter_nodes(&self) -> impl Iterator<Item = (u8, u64)> + '_ {
        self.nodes
            .iter()
            .zip(self.counts.iter())
            .filter(|(n, _)| **n != 0xFF)
            .map(|(n, c)| (*n, *c))
            .chain(self.overflow.iter().copied())
    }

    /// Pares (nó, contador) — API pública (proveniência: quem escreveu esta
    /// memória e com que contador). Ordem: fixos (ordem de inserção) +
    /// overflow (ordem de inserção). Determinístico para o MESMO histórico.
    pub fn entries(&self) -> Vec<(u8, u64)> {
        self.iter_nodes().collect()
    }

    /// Registra/atualiza o contador de um nó — **registro dinâmico de nós**
    /// (item 6). Slots fixos têm prioridade; cheio → overflow (bounded em
    /// MAX_OVERFLOW_NODES). O caller garante monotonia (tick/merge usam add
    /// saturante / max).
    pub fn set_counter(&mut self, node_id: u8, count: u64) {
        for i in 0..8 {
            if self.nodes[i] == node_id {
                self.counts[i] = count;
                return;
            }
        }
        if let Some(free) = self.nodes.iter().position(|n| *n == 0xFF) {
            self.nodes[free] = node_id;
            self.counts[free] = count;
            return;
        }
        for (n, c) in self.overflow.iter_mut() {
            if *n == node_id {
                *c = count;
                return;
            }
        }
        if self.overflow.len() < MAX_OVERFLOW_NODES {
            self.overflow.push((node_id, count));
        }
    }

    /// Incrementa o contador de um nó (cria com 1 se ausente). Satura em
    /// u64::MAX — nunca decresce (determinístico).
    pub fn tick(&mut self, node_id: u8) {
        let c = self.counter_of(node_id);
        if c == u64::MAX {
            return; // saturado
        }
        self.set_counter(node_id, c.saturating_add(1));
    }

    /// Contador de um nó (0 se ausente) — semântica de relógio vetorial:
    /// nó ausente = contador 0 (nó ausente nunca domina).
    pub fn counter_of(&self, node_id: u8) -> u64 {
        for i in 0..8 {
            if self.nodes[i] == node_id {
                return self.counts[i];
            }
        }
        for &(n, c) in &self.overflow {
            if n == node_id {
                return c;
            }
        }
        0
    }

    /// Causal: `self` aconteceu-antes de `other` sse todo contador de `self`
    /// é ≤ o correspondente em `other` E pelo menos um é estritamente <.
    /// (Relógios vetoriais: `self ≺ other`.) Relógios iguais NÃO são
    /// happened-before. Considera fixos + overflow.
    pub fn happens_before(&self, other: &Self) -> bool {
        if self == other {
            return false;
        }
        let mut strictly_less = false;
        // cada nó de `self` deve ser ≤ em `other`
        for (n, c) in self.iter_nodes() {
            let oc = other.counter_of(n);
            if c > oc {
                return false;
            }
            if c < oc {
                strictly_less = true;
            }
        }
        // cada nó de `other` ausente em `self` (0 < oc) é estritamente maior
        for (n, c) in other.iter_nodes() {
            if self.counter_of(n) < c {
                strictly_less = true;
            }
        }
        strictly_less
    }

    /// Concorrente: nem `self ≺ other` nem `other ≺ self` **e não são
    /// iguais**. Relógios iguais = estado idêntico = SEM conflito; a
    /// concorrência é uma divergência real que deve ser preservada
    /// (CRDT multi-value, Doc 04) — nunca resolvida por LWW cego.
    pub fn concurrent(&self, other: &Self) -> bool {
        self != other && !self.happens_before(other) && !other.happens_before(self)
    }

    /// Merge element-wise (max por nó, união de nós) — considera fixos +
    /// overflow. Satura em u64::MAX (determinístico; nunca decresce).
    pub fn merge(&mut self, other: &Self) {
        for (n, c) in other.iter_nodes() {
            if self.counter_of(n) < c {
                self.set_counter(n, c);
            }
        }
    }

    /// Serializa SÓ os 72B fixos (NMD1) — o overflow NÃO entra no wire
    /// (contrato byte-idêntico com o OS); persiste via `MemoryMeta`.
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.nodes);
        for c in &self.counts {
            out.extend_from_slice(&c.to_le_bytes());
        }
    }

    pub fn decode(data: &[u8]) -> Option<(Self, usize)> {
        if data.len() < 8 + 8 * 8 {
            return None;
        }
        let mut vc = Self::new();
        vc.nodes.copy_from_slice(&data[0..8]);
        // `enumerate` em vez de `0..8` indexando `vc.counts[i]`: o lint
        // `needless_range_loop` (novo no clippy moderno) pede o iterador. O
        // offset e a ordem de leitura sao IDENTICOS — e o decode e o caminho
        // quente do NMD1, entao a equivalencia nao e negociavel.
        for (i, slot) in vc.counts.iter_mut().enumerate() {
            let o = 8 + i * 8;
            *slot = u64::from_le_bytes(data[o..o + 8].try_into().ok()?);
        }
        Some((vc, 8 + 64))
    }
}

/// Escopo multi-dimensional (v1.1.14 — mem0 4-dim): isolamento por
/// `user/agent/app/run`. Vazio = global naquela dimensão. Mantém `scope`
/// legado (v4) como alias de `user` na leitura para compat v1–v6.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScopeDims {
    pub user: String,
    pub agent: String,
    pub app: String,
    pub run: String,
}

impl ScopeDims {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn is_global(&self) -> bool {
        self.user.is_empty() && self.agent.is_empty() && self.app.is_empty() && self.run.is_empty()
    }
    /// Constrói `Some(dims)` se ao menos uma dimensão não vazia, senão `None`.
    /// Usado pelo MCP (`scope_user/agent/app/run`) sem alocar quando global.
    pub fn from_args(
        user: Option<&str>,
        agent: Option<&str>,
        app: Option<&str>,
        run: Option<&str>,
    ) -> Option<Self> {
        let u = user.unwrap_or("");
        let a = agent.unwrap_or("");
        let ap = app.unwrap_or("");
        let r = run.unwrap_or("");
        if u.is_empty() && a.is_empty() && ap.is_empty() && r.is_empty() {
            None
        } else {
            Some(Self {
                user: String::from(u),
                agent: String::from(a),
                app: String::from(ap),
                run: String::from(r),
            })
        }
    }
    /// Label canônico das dims — `user/agent/app/run`.
    ///
    /// É a forma que `Sgdb::scope_distribution_dims` publica e que o
    /// cold-start (`nsgdb://session`, campo `scopes_to_probe_dims`) usa para
    /// nomear um escopo que NÃO cabe no campo legado. Fonte única: a
    /// formatação já esteve duplicada, e uma regra copiada em N lugares é a
    /// que diverge no N-ésimo.
    pub fn label(&self) -> String {
        alloc::format!("{}/{}/{}/{}", self.user, self.agent, self.app, self.run)
    }

    /// Rótulo LEGÍVEL (P0.3): só as dims preenchidas, `chave=valor`, separadas
    /// por `+`. Ex.: `run=release-v1.1.24`, `user=nsgdb/release`,
    /// `user=nsgdb/release+run=adr-0017`. O `label()` canônico fica `///run`
    /// quando só `run` está setado — opaco para o consumidor; `display()` é a
    /// forma para PROSA/observabilidade (o `label()` continua a chave canônica
    /// de agrupamento, nunca muda).
    pub fn display(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if !self.user.is_empty() {
            parts.push(alloc::format!("user={}", self.user));
        }
        if !self.agent.is_empty() {
            parts.push(alloc::format!("agent={}", self.agent));
        }
        if !self.app.is_empty() {
            parts.push(alloc::format!("app={}", self.app));
        }
        if !self.run.is_empty() {
            parts.push(alloc::format!("run={}", self.run));
        }
        if parts.is_empty() {
            String::from("global")
        } else {
            parts.join("+")
        }
    }

    /// Filtro multi-dim: `None` = wildcard na dimensão, `Some("")` = exige
    /// global na dimensão, `Some(s)` = exige valor exato.
    pub fn matches(&self, filter: &ScopeFilter) -> bool {
        if let Some(ref u) = filter.user {
            if &self.user != u {
                return false;
            }
        }
        if let Some(ref a) = filter.agent {
            if &self.agent != a {
                return false;
            }
        }
        if let Some(ref ap) = filter.app {
            if &self.app != ap {
                return false;
            }
        }
        if let Some(ref r) = filter.run {
            if &self.run != r {
                return false;
            }
        }
        true
    }
}

/// Seletor de escopo para recalls `_dims` (v1.1.14). Filtro vazio
/// (tudo `None`) = só globais (null-scoping mem0 preservado).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScopeFilter {
    pub user: Option<String>,
    pub agent: Option<String>,
    pub app: Option<String>,
    pub run: Option<String>,
}

impl ScopeFilter {
    pub fn global() -> Self {
        Self::default()
    }
    pub fn single(scope: &str) -> Self {
        if scope.is_empty() {
            Self::default()
        } else {
            Self {
                user: Some(String::from(scope)),
                agent: None,
                app: None,
                run: None,
            }
        }
    }
    pub fn is_global_only(&self) -> bool {
        self.user.is_none() && self.agent.is_none() && self.app.is_none() && self.run.is_none()
    }
}

/// Proveniência/identidade de memória (v0.6 — Phase 1: memory identity +
/// provenance). SOMENTE em memória: **não é serializado no NMD1** (contrato
/// byte-idêntico com o OS) — persiste em side-table `sys/meta/` e viaja com
/// o doc na replicação (`Sgdb::put(doc)` preserva `doc.meta`).
///
/// Wire "MDM1" v2 (v0.7 — Phase 3): campos v1 + `version_id` (identidade
/// POR VERSÃO, distinta de `memory_id`, que identifica o SLOT (layer,key)).
/// `decode` aceita v1 (version_id = memory_id — migração explícita, nunca
/// reinterpreta bytes silenciosamente) e v2. Nunca panics em entrada
/// malformada/truncada — retorna Err.
///
/// Layout v1: `magic | ver u8 | id u16len+bytes | source u8 |
/// confidence f32le | importance f32le | created u64le | nparents u16le +
/// (len u16le + bytes)* | noverflow u16le + (node u8 + count u64le)*`.
/// Layout v2: idem + `vid u16len + bytes` no fim.
#[derive(Clone, Debug, PartialEq)]
pub struct MemoryMeta {
    /// Identidade estável do SLOT (32 hex chars). Gerada UMA vez na criação
    /// (`generate_memory_id`), independente de node_id e estável através de
    /// overwrites e replicação — NUNCA re-derivada. `memory_id` identifica a
    /// memória; `version_id` identifica a VERSÃO corrente do DAG causal.
    pub memory_id: String,
    /// Identidade POR VERSÃO (Phase 3, v0.7): cada escrita local que muda o
    /// conteúdo cria uma versão nova (`generate_memory_id` no tick da
    /// escrita) e registra a versão anterior em `parent_ids` (DAG causal).
    /// Igual a `memory_id` na primeira versão do slot. Persistido e
    /// replicado junto com a meta (wire MDM1 v2).
    pub version_id: String,
    /// Nó criador (origem — "quem criou").
    pub source: u8,
    /// Confiança [0..1] na informação.
    pub confidence: f32,
    /// Importância [0..1] para retenção/reforço (default por camada).
    pub importance: f32,
    /// Tick de criação (contador do relógio local do criador).
    pub created_tick: u64,
    /// Pais causais (VERSION ids) — lineage/supersessão/derivação (DAG
    /// causal, Phase 3).
    pub parent_ids: Vec<String>,
    /// Overflow do VectorClock (>8 nós) — o NMD1 guarda só 72B fixos.
    pub clock_overflow: Vec<(u8, u64)>,
    /// Último tick de reforço (v0.9 — `Sgdb::reinforce`): o contador do
    /// relógio próprio no momento do reforço. 0 = nunca reforçada. Exposta
    /// no `explain` e consultável pela política de decay (reforço recente
    /// contrabalança o decaimento).
    pub last_reinforced: u64,
    /// Escopo de isolamento (v1.1.4 item 7, mem0 multi-tenancy): namespace
    /// opcional (ex: "user/ana", "project/neural-os", "agent/planner") que
    /// particiona a memória. Vazio = escopo global (nunca bate um filtro de
    /// scope). Side-table MDM1 v4 — NMD1 intacto.
    pub scope: String,
    /// Entidades nomeadas (v1.1.4 item 10, Graphiti/cognee 1-hop): o
    /// conjunto de entidades que a memória cita (ex: "cafe", "Brasil",
    /// "neural-sgdb"). Fornecido pela camada superior (o core NUNCA extrai
    /// entidade — mesmo contrato do `Embedder`). Indexado num `EntityIndex`
    /// derivado; `recall_entities` recupera por overlap de entidades (grafo
    /// 1-hop, sem multi-hop). Side-table MDM1 v5 — NMD1 intacto. v1–v4
    /// decodificam com lista vazia.
    pub entities: Vec<String>,
    /// Tipo de conteúdo DECLARADO pelo writer (v1.1.6 item 2 — seam): rótulo
    /// estável (`text`/`json`/`code`/`embedding`/`binary`). Quem fornece
    /// declara (mesmo contrato de `entities`/`Embedder`); o consumidor para
    /// de depender do detector heurístico (`ContentType::stable_label`/
    /// `parse_stable_label`). `None` = não declarado (detector decide).
    /// Side-table MDM1 v6 — NMD1 intacto; v1–v5 decodificam com `None`
    /// (migração explícita, nunca reinterpreta bytes antigos).
    pub content_type: Option<String>,
    /// Escopo multi-dimensional (v1.1.14 MDM1 v7): `user/agent/app/run`.
    /// Vazio = global. Legado `scope` (v4) mantido; na leitura v1–v6 com
    /// `scope!=""` e dims vazias, `user` herda o legado.
    pub scope_dims: ScopeDims,
    /// Modelo de embedding que gerou o vetor (v1.1.14 MDM1 v7, ADR-0007):
    /// ex. `"all-MiniLM-L6-v2-384"`, `"demo-256"`. Vazio = desconhecido
    /// (registros pré-v7). Mesma dim + `model_id` diferente → era distinta.
    pub model_id: String,
    /// Autoridade da memória (triagem s413 ISSUE 21, MDM1 v8): 0 = learned
    /// (aprendida em mesh), 255 = HITL-approved (decisão humana via
    /// forget/resolve/curadoria). O merge desempata por authority ANTES do
    /// timestamp no empate causal — um peer barulhento não antecipa decisão
    /// humana. v1–v7 decodificam com 0 (migração explícita).
    pub authority: u8,
}

/// Um elo da linhagem causal (Phase 3, v0.7): a versão corrente e seus
/// parents (version_ids) resolvidos de volta à storage key. `Sgdb::lineage`
/// caminha a cadeia (parent mais recente) com guarda de ciclos.
#[derive(Clone, Debug, PartialEq)]
pub struct LineageEntry {
    pub version_id: String,
    pub memory_id: String,
    pub storage_key: String,
    pub source: u8,
    pub created_tick: u64,
    pub parent_ids: Vec<String>,
}

/// ResolutionRecord — NS-Mem style append-only evolution chain (Phase 4).
///
/// Each ResolutionRecord validates which version of knowledge is best/current
/// when concurrent/identical knowledge arrives. Modeled after Bitcoin's
/// blockchain: always append, never overwrite physically. When concurrent
/// knowledge for the same key arrives, generate a third registro validating
/// qual é o melhor/mais atual.
///
/// Storage: sys/resolution/<storage_key> — each entry is a ResolutionRecord
/// (tick + winner_id + winner_version + lost_votes + reason).
/// The latest (highest tick) entry is the current "truth" for
/// display, but the full chain is queryable for analysis.
///
/// Format: TMB2 + tick u64 LE + winner_memory_id (32 hex) + winner_version_id (32 hex)
/// + lost_votes u64 LE + reason_len u16 LE + reason bytes
///
/// Rationale (from conversation):
/// - "um sistema neural deveria ter como premissa append only, com conhecimentos
///   concomitantes e 'identicos' gerando um terceiro registro, que validaria qual
///   é o melhor/mais atual"
/// - ResolutionRecord captures the evolution chain without physical deletion
/// - Backward compatible: existing `sys/deltomb/<key>` tombstones still work
/// - changes_since can include resolution entries for full chain analysis
#[derive(Clone, Debug, PartialEq)]
pub struct ResolutionRecord {
    /// Tick quando este registro foi criado (monotônico, usado para ordering).
    pub tick: u64,
    /// ID da memória vencedora (o version_id que venceu esta resolução).
    pub winner_memory_id: String,
    /// ID da versão da memória vencedora.
    pub winner_version_id: String,
    /// Votos "perdidos" — quantas versões concorrentes foram derrotadas.
    pub lost_votes: u64,
    /// Motivo da resolução (por que esta versão venceu).
    pub reason: String,
}

impl ResolutionRecord {
    /// Cria um novo ResolutionRecord com o tick inicial.
    pub fn new(
        tick: u64,
        winner_memory_id: &str,
        winner_version_id: &str,
        lost_votes: u64,
        reason: &str,
    ) -> Self {
        ResolutionRecord {
            tick,
            winner_memory_id: String::from(winner_memory_id),
            winner_version_id: String::from(winner_version_id),
            lost_votes,
            reason: String::from(reason),
        }
    }

    /// Serializa para bytes (formato TMB2).
    ///
    /// Infalivel de proposito: goldens, fuzz e testes. **Persistencia usa
    /// `try_encode`** (AUD-W1-02) — aqui os comprimentos u16 truncariam.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        // Magic "TMB2" — 4 bytes identificador
        out.extend_from_slice(b"TMB2");
        // Tick u64 LE
        out.extend_from_slice(&self.tick.to_le_bytes());
        // winner_memory_id: 32 hex chars = 16 bytes, padded/encoded as string len + bytes
        let mw_len = self.winner_memory_id.len();
        out.extend_from_slice(&(mw_len as u16).to_le_bytes());
        out.extend_from_slice(self.winner_memory_id.as_bytes());
        // winner_version_id: 32 hex chars = 16 bytes
        let vv_len = self.winner_version_id.len();
        out.extend_from_slice(&(vv_len as u16).to_le_bytes());
        out.extend_from_slice(self.winner_version_id.as_bytes());
        // lost_votes u64 LE
        out.extend_from_slice(&self.lost_votes.to_le_bytes());
        // reason_len u16 LE + reason bytes
        let r_len = self.reason.len();
        out.extend_from_slice(&(r_len as u16).to_le_bytes());
        out.extend_from_slice(self.reason.as_bytes());
        out
    }

    /// Variante fallivel do `encode` para a fronteira de persistencia
    /// (AUD-W1-02): todo comprimento do TMB2 e u16, entao um `reason` (ou um
    /// id) acima de 65.535 bytes era truncado no header e o record ficava
    /// ilegivel no decode. `encode` continua infalivel para goldens/testes.
    pub fn try_encode(&self) -> Result<Vec<u8>, &'static str> {
        if self.winner_memory_id.len() > u16::MAX as usize {
            return Err("winner_memory_id too long");
        }
        if self.winner_version_id.len() > u16::MAX as usize {
            return Err("winner_version_id too long");
        }
        if self.reason.len() > u16::MAX as usize {
            return Err("reason too long");
        }
        Ok(self.encode())
    }

    /// Decode a ResolutionRecord from bytes (formato TMB2).
    /// Retorna Err se os dados estiverem truncados ou form Invalid.
    pub fn decode(data: &[u8]) -> Result<Self, &'static str> {
        if data.len() < 4 || &data[0..4] != b"TMB2" {
            return Err("bad resolution magic");
        }
        // AUD-W1-01: o tick ocupa 4..12 — a guarda tem de cobrir 12 bytes,
        // nao 8. Com `< 8`, os tamanhos 8..11 passavam e o slice `data[4..12]`
        // entrava em panico (violacao do contrato `Result` do decode).
        if data.len() < 12 {
            return Err("truncated tick");
        }
        let tick = u64::from_le_bytes(data[4..12].try_into().map_err(|_| "tick decode")?);

        let mut off: usize = 12;
        // winner_memory_id
        if off
            .checked_add(2usize)
            .ok_or("truncated winner_memory_id len")?
            > data.len()
        {
            return Err("truncated winner_memory_id len");
        }
        let mw_len = u16::from_le_bytes(data[off..off + 2].try_into().map_err(|_| "mw len decode")?)
            as usize;
        off += 2;
        if off
            .checked_add(mw_len)
            .ok_or("truncated winner_memory_id")?
            > data.len()
        {
            return Err("truncated winner_memory_id");
        }
        let winner_memory_id = String::from(
            core::str::from_utf8(&data[off..off + mw_len]).map_err(|_| "utf8 winner_memory_id")?,
        );
        off += mw_len;

        // winner_version_id
        if off
            .checked_add(2usize)
            .ok_or("truncated winner_version_id len")?
            > data.len()
        {
            return Err("truncated winner_version_id len");
        }
        let vv_len = u16::from_le_bytes(data[off..off + 2].try_into().map_err(|_| "vv len decode")?)
            as usize;
        off += 2;
        if off
            .checked_add(vv_len)
            .ok_or("truncated winner_version_id")?
            > data.len()
        {
            return Err("truncated winner_version_id");
        }
        let winner_version_id = String::from(
            core::str::from_utf8(&data[off..off + vv_len]).map_err(|_| "utf8 winner_version_id")?,
        );
        off += vv_len;

        // lost_votes
        if off.checked_add(8usize).ok_or("truncated lost_votes")? > data.len() {
            return Err("truncated lost_votes");
        }
        let lost_votes = u64::from_le_bytes(
            data[off..off + 8]
                .try_into()
                .map_err(|_| "lost_votes decode")?,
        );
        off += 8;

        // reason
        if off.checked_add(2usize).ok_or("truncated reason len")? > data.len() {
            return Err("truncated reason len");
        }
        let r_len =
            u16::from_le_bytes(data[off..off + 2].try_into().map_err(|_| "r len decode")?) as usize;
        off += 2;
        if off.checked_add(r_len).ok_or("truncated reason")? > data.len() {
            return Err("truncated reason");
        }
        let reason =
            String::from(core::str::from_utf8(&data[off..off + r_len]).map_err(|_| "utf8 reason")?);

        Ok(ResolutionRecord {
            tick,
            winner_memory_id,
            winner_version_id,
            lost_votes,
            reason,
        })
    }

    /// Storage key do record: `sys/resolution/<memory_id>/<tick:016x>`.
    ///
    /// v1.7.0: a versao anterior (`sys/resolution/<memory_id>`, sem tick) so
    /// cabia UM record por memoria — a "chain" append-only nunca existiu. O
    /// tick em hex de largura fixa ordena a cadeia e respeita a regra de
    /// non-prefix keys da ART.
    pub fn storage_key(&self, memory_id: &str) -> String {
        alloc::format!("sys/resolution/{}/{:016x}", memory_id, self.tick)
    }

    /// Returns the latest tick from a chain of resolution records.
    /// Given a list of encoded ResolutionRecord bytes, returns the highest tick.
    #[allow(clippy::explicit_auto_deref)]
    pub fn latest_tick(records: &[&[u8]]) -> Option<u64> {
        let mut latest: Option<u64> = None;
        for record_data in records {
            match Self::decode(*record_data) {
                Ok(r) => {
                    latest = match latest {
                        Some(l) => Some(if r.tick > l { r.tick } else { l }),
                        None => Some(r.tick),
                    };
                }
                Err(_) => continue,
            }
        }
        latest
    }
}

/// alias for backwards compat / shorthand
pub type ResolutionEntry = ResolutionRecord;

/// Conveniência: decode múltiplos registros de uma vez.
/// Retorna (latest_tick, all_records) — útil para changes_since.
pub fn decode_resolution_chain(data: &[u8]) -> (Option<u64>, Vec<ResolutionRecord>) {
    let mut records = Vec::new();
    let mut off = 0;
    let mut latest: Option<u64> = None;

    while off < data.len() {
        // Try to decode one record starting at off
        match ResolutionRecord::decode(&data[off..]) {
            Ok(r) => {
                records.push(r.clone());
                latest = match latest {
                    Some(l) => Some(if r.tick > l { r.tick } else { l }),
                    None => Some(r.tick),
                };
                // Advance past this record
                let encoded_len = r.encode().len();
                off += encoded_len;
            }
            Err(_) => {
                // Can't decode from here; try next offset
                off += 1;
            }
        }
    }

    (latest, records)
}

const META_MAGIC: &[u8; 4] = b"MDM1";
/// v1 (v0.6): memória + proveniência · v2 (v0.7): version_id · v3 (v0.9):
/// last_reinforced · v4 (v1.1.4): scope · v5 (v1.1.4): entities · v6
/// (v1.1.6): content_type declarado · v7 (v1.1.14): scope_dims + model_id ·
/// v8 (triagem s413): authority (u8, 0=learned, 255=HITL).
/// `decode` aceita as oito — migração explícita, nunca reinterpreta bytes antigos.
const META_VERSION: u8 = 8;

impl MemoryMeta {
    /// Infalivel de proposito: goldens, fuzz e testes. **Persistencia usa
    /// `try_encode`** (AUD-W1-02) — aqui os comprimentos u16 truncariam.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(48 + self.memory_id.len() + self.parent_ids.len() * 4);
        out.extend_from_slice(META_MAGIC);
        out.push(META_VERSION);
        out.extend_from_slice(&(self.memory_id.len() as u16).to_le_bytes());
        out.extend_from_slice(self.memory_id.as_bytes());
        out.push(self.source);
        out.extend_from_slice(&self.confidence.to_le_bytes());
        out.extend_from_slice(&self.importance.to_le_bytes());
        out.extend_from_slice(&self.created_tick.to_le_bytes());
        out.extend_from_slice(&(self.parent_ids.len() as u16).to_le_bytes());
        for p in &self.parent_ids {
            out.extend_from_slice(&(p.len() as u16).to_le_bytes());
            out.extend_from_slice(p.as_bytes());
        }
        out.extend_from_slice(&(self.clock_overflow.len() as u16).to_le_bytes());
        for &(n, c) in &self.clock_overflow {
            out.push(n);
            out.extend_from_slice(&c.to_le_bytes());
        }
        out.extend_from_slice(&(self.version_id.len() as u16).to_le_bytes());
        out.extend_from_slice(self.version_id.as_bytes());
        // v3: último tick de reforço
        out.extend_from_slice(&self.last_reinforced.to_le_bytes());
        // v4: escopo de isolamento (string vazia = global)
        out.extend_from_slice(&(self.scope.len() as u16).to_le_bytes());
        out.extend_from_slice(self.scope.as_bytes());
        // v5: entidades nomeadas (lista vazia = sem entidades)
        out.extend_from_slice(&(self.entities.len() as u16).to_le_bytes());
        for e in &self.entities {
            out.extend_from_slice(&(e.len() as u16).to_le_bytes());
            out.extend_from_slice(e.as_bytes());
        }
        // v6: tipo de conteúdo declarado (len 0 = não declarado → detector)
        match &self.content_type {
            Some(s) => {
                out.extend_from_slice(&(s.len() as u16).to_le_bytes());
                out.extend_from_slice(s.as_bytes());
            }
            None => out.extend_from_slice(&0u16.to_le_bytes()),
        }
        // v7: escopo multi-dim (4× u16+bytes) + model_id (u16+bytes)
        out.extend_from_slice(&(self.scope_dims.user.len() as u16).to_le_bytes());
        out.extend_from_slice(self.scope_dims.user.as_bytes());
        out.extend_from_slice(&(self.scope_dims.agent.len() as u16).to_le_bytes());
        out.extend_from_slice(self.scope_dims.agent.as_bytes());
        out.extend_from_slice(&(self.scope_dims.app.len() as u16).to_le_bytes());
        out.extend_from_slice(self.scope_dims.app.as_bytes());
        out.extend_from_slice(&(self.scope_dims.run.len() as u16).to_le_bytes());
        out.extend_from_slice(self.scope_dims.run.as_bytes());
        out.extend_from_slice(&(self.model_id.len() as u16).to_le_bytes());
        out.extend_from_slice(self.model_id.as_bytes());
        // v8: authority (1 byte; 0 = learned)
        out.push(self.authority);
        out
    }

    /// Valida os limites do wire MDM1 antes de serializar (AUD-W1-02).
    ///
    /// Todo campo variavel do MDM1 usa u16 de comprimento. O `encode` antigo
    /// fazia `len as u16` e gravava os bytes inteiros: acima de 65.535 o
    /// header dizia N e o corpo tinha M > N, deslocando todos os campos
    /// seguintes — meta ilegivel de forma permanente.
    ///
    /// `authority` **nao** e validado aqui: o host usa o byte livre (200, por
    /// exemplo) e a politica de confianca e da importacao remota (AUD-W1-03),
    /// nao do codec.
    pub fn try_encode(&self) -> Result<Vec<u8>, &'static str> {
        fn fits(s: &str) -> bool {
            s.len() <= u16::MAX as usize
        }
        if !fits(&self.memory_id) {
            return Err("memory_id too long");
        }
        if !fits(&self.version_id) {
            return Err("version_id too long");
        }
        if !fits(&self.scope) {
            return Err("scope too long");
        }
        if !fits(&self.model_id) {
            return Err("model_id too long");
        }
        if self.parent_ids.len() > u16::MAX as usize {
            return Err("too many parent ids");
        }
        // A janela e invariante de persistencia (AI-user audit): sem o teto
        // aqui, o encode de um meta importado reabre a amplificacao O(n^2).
        if self.parent_ids.len() > crate::limits::MAX_PARENT_IDS {
            return Err("parent ids above window");
        }
        for p in &self.parent_ids {
            if !fits(p) {
                return Err("parent id too long");
            }
        }
        // Audit-triade V-1 (A-1b): o overflow do relogio e bounded por
        // `MAX_OVERFLOW_NODES` (256 nos u8 - 8 fixos = 248), e
        // `VectorClock::set_counter` REGISTRA nos 9..=255 no overflow. O
        // comentario antigo ("impossivel >8 pela construcao") era FALSO — e
        // `persist_meta` copia `doc.clock.overflow` inteiro para a meta, entao
        // recusar >8 quebrava a persistencia da meta de qualquer doc com
        // relogio de 9+ nos (o NMD1 perde o overflow por design; a meta e
        // exatamente onde ele sobrevive). O wire MDM1 comporta: `noverflow`
        // e u16 desde sempre e o decode nunca teve cap.
        if self.clock_overflow.len() > MAX_OVERFLOW_NODES {
            return Err("clock overflow too large");
        }
        if !fits(&self.scope_dims.user)
            || !fits(&self.scope_dims.agent)
            || !fits(&self.scope_dims.app)
            || !fits(&self.scope_dims.run)
        {
            return Err("scope dim too long");
        }
        if self.entities.len() > u16::MAX as usize {
            return Err("too many entities");
        }
        for e in &self.entities {
            if !fits(e) {
                return Err("entity too long");
            }
        }
        if let Some(ct) = &self.content_type {
            if !fits(ct) {
                return Err("content_type too long");
            }
        }
        Ok(self.encode())
    }

    pub fn decode(data: &[u8]) -> Result<Self, &'static str> {
        if data.len() < 5 || &data[0..4] != META_MAGIC {
            return Err("bad meta magic");
        }
        let ver = data[4];
        if !(1..=8).contains(&ver) {
            return Err("bad meta version");
        }
        let mut off = 5;
        let id_len = rd_u16(data, off).ok_or("trunc idlen")? as usize;
        off += 2;
        if off.checked_add(id_len).ok_or("trunc id")? > data.len() {
            return Err("trunc id");
        }
        let memory_id: String = core::str::from_utf8(&data[off..off + id_len])
            .map_err(|_| "utf8 id")?
            .into();
        off += id_len;
        let source = *data.get(off).ok_or("trunc source")?;
        off += 1;
        let confidence = rd_f32(data, off).ok_or("trunc confidence")?;
        off += 4;
        let importance = rd_f32(data, off).ok_or("trunc importance")?;
        off += 4;
        let created_tick = rd_u64(data, off).ok_or("trunc created")?;
        off += 8;
        let nparents = rd_u16(data, off).ok_or("trunc nparents")? as usize;
        off += 2;
        let mut parent_ids = Vec::with_capacity(nparents.min(64));
        for _ in 0..nparents {
            let plen = rd_u16(data, off).ok_or("trunc plen")? as usize;
            off += 2;
            if off.checked_add(plen).ok_or("trunc parent")? > data.len() {
                return Err("trunc parent");
            }
            parent_ids.push(
                core::str::from_utf8(&data[off..off + plen])
                    .map_err(|_| "utf8 p")?
                    .into(),
            );
            off += plen;
        }
        let nover = rd_u16(data, off).ok_or("trunc nover")? as usize;
        off += 2;
        let mut clock_overflow = Vec::with_capacity(nover.min(256));
        for _ in 0..nover {
            let n = *data.get(off).ok_or("trunc over node")?;
            off += 1;
            let c = rd_u64(data, off).ok_or("trunc over count")?;
            off += 8;
            clock_overflow.push((n, c));
        }
        // v2: identidade por versão; v1: migração explícita (versão = slot)
        let version_id = if ver >= 2 {
            let vid_len = rd_u16(data, off).ok_or("trunc vidlen")? as usize;
            off += 2;
            if off.checked_add(vid_len).ok_or("trunc vid")? > data.len() {
                return Err("trunc vid");
            }
            let vid = core::str::from_utf8(&data[off..off + vid_len]).map_err(|_| "utf8 vid")?;
            off += vid_len;
            String::from(vid)
        } else {
            memory_id.clone()
        };
        // v3: último tick de reforço (v1/v2 = nunca reforçada)
        let last_reinforced = if ver >= 3 {
            let lr = rd_u64(data, off).ok_or("trunc last_reinforced")?;
            off += 8;
            lr
        } else {
            0
        };
        // v4: escopo de isolamento (v1/v2/v3 = escopo global)
        let scope = if ver >= 4 {
            let slen = rd_u16(data, off).ok_or("trunc scopelen")? as usize;
            off += 2;
            if off.checked_add(slen).ok_or("trunc scope")? > data.len() {
                return Err("trunc scope");
            }
            let s = core::str::from_utf8(&data[off..off + slen]).map_err(|_| "utf8 scope")?;
            off += slen;
            String::from(s)
        } else {
            String::new()
        };
        // v5: entidades nomeadas (v1–v4 = nenhuma)
        let entities = if ver >= 5 {
            let nent = rd_u16(data, off).ok_or("trunc nentities")? as usize;
            off += 2;
            let mut ents = Vec::with_capacity(nent.min(128));
            for _ in 0..nent {
                let elen = rd_u16(data, off).ok_or("trunc entlen")? as usize;
                off += 2;
                if off.checked_add(elen).ok_or("trunc entity")? > data.len() {
                    return Err("trunc entity");
                }
                ents.push(
                    core::str::from_utf8(&data[off..off + elen])
                        .map_err(|_| "utf8 ent")?
                        .into(),
                );
                off += elen;
            }
            ents
        } else {
            Vec::new()
        };
        // v6: tipo de conteúdo declarado (v1–v5 = não declarado)
        // Disciplina "todo campo avança off": o ramo None (len 0) também
        // avançou +2 acima (ctlen lido), nunca reinterpreta bytes antigos.
        let content_type = if ver >= 6 {
            let clen = rd_u16(data, off).ok_or("trunc ctlen")? as usize;
            off += 2;
            if clen == 0 {
                None
            } else {
                if off.checked_add(clen).ok_or("trunc content_type")? > data.len() {
                    return Err("trunc content_type");
                }
                let s = core::str::from_utf8(&data[off..off + clen]).map_err(|_| "utf8 ct")?;
                off += clen;
                Some(String::from(s))
            }
        } else {
            None
        };
        // v7: scope_dims (4× u16+bytes) + model_id (u16+bytes).
        // v1–v6 = dims vazias + model vazio; legado `scope!=""` mapeia user.
        let (scope_dims, model_id) = if ver >= 7 {
            let mut dims = [String::new(), String::new(), String::new(), String::new()];
            for d in dims.iter_mut() {
                let llen = rd_u16(data, off).ok_or("trunc scopedimlen")? as usize;
                off += 2;
                if off.checked_add(llen).ok_or("trunc scopedim")? > data.len() {
                    return Err("trunc scopedim");
                }
                *d = String::from(
                    core::str::from_utf8(&data[off..off + llen]).map_err(|_| "utf8 scopedim")?,
                );
                off += llen;
            }
            let mlen = rd_u16(data, off).ok_or("trunc modelidlen")? as usize;
            off += 2;
            if off.checked_add(mlen).ok_or("trunc modelid")? > data.len() {
                return Err("trunc modelid");
            }
            let mid = String::from(
                core::str::from_utf8(&data[off..off + mlen]).map_err(|_| "utf8 modelid")?,
            );
            off += mlen;
            let _ = off;
            (
                ScopeDims {
                    user: dims[0].clone(),
                    agent: dims[1].clone(),
                    app: dims[2].clone(),
                    run: dims[3].clone(),
                },
                mid,
            )
        } else {
            (ScopeDims::new(), String::new())
        };
        // v8: authority (v1–v7 = 0 learned; um byte). Último campo — o `off`
        // final não é lido (v7 bloco acima já consumiu o `let _ = off`).
        let authority = if ver >= 8 {
            let a = *data.get(off).ok_or("trunc authority")?;
            #[allow(unused_assignments)]
            {
                off += 1;
            }
            a
        } else {
            0
        };
        // Compat: v1–v6 com scope legado alimenta user quando dims vazias.
        let scope_dims = if scope_dims.is_global() && !scope.is_empty() {
            ScopeDims {
                user: scope.clone(),
                agent: String::new(),
                app: String::new(),
                run: String::new(),
            }
        } else {
            scope_dims
        };
        // v1.6.0-fix (auditoria): os setters clampan e recusam não-finito, mas
        // os BYTES no storage (`sys/meta/`) ou num record replicado podem ter
        // NaN/Inf — e `reinforce`/`feedback` fazem `(meta + d).clamp(0,1)`,
        // que PRESERVA NaN e o grava de volta (NaN se perpetua). O recall
        // ponderado e o arbitration leem estes campos direto. Saneia no
        // decode (choque único de leitura): não-finito → neutro 0.5; fora de
        // [0,1] → clamp. Metas legítimas são bit-idênticas.
        let confidence = sanitize_unit(confidence);
        let importance = sanitize_unit(importance);
        Ok(MemoryMeta {
            memory_id,
            version_id,
            source,
            confidence,
            importance,
            created_tick,
            parent_ids,
            clock_overflow,
            last_reinforced,
            scope,
            entities,
            content_type,
            scope_dims,
            model_id,
            authority,
        })
    }
}

/// ID determinístico de memória (v0.6): FNV-1a 128 bits sobre
/// (node_id, created_tick, layer, key) → 32 hex chars. Determinístico por
/// evento de criação; **persistido** em `sys/meta/` e estável através de
/// overwrites e replicação (nunca re-derivado após a criação). Não é node_id
/// e não é um storage key. Colisão: 2^-128; mesmo (node, tick, layer, key)
/// ⇒ mesmo id (testado).
pub fn generate_memory_id(node_id: u8, created_tick: u64, layer: MemoryLayer, key: &str) -> String {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut h0 = FNV_OFFSET;
    let mut h1 = FNV_OFFSET ^ 0x9e37_79b9_7f4a_7c15;
    let mut mix = |b: u8| {
        h0 ^= b as u64;
        h0 = h0.wrapping_mul(FNV_PRIME);
        h1 ^= b as u64;
        h1 = h1.wrapping_mul(FNV_PRIME);
    };
    mix(node_id);
    for b in created_tick.to_le_bytes() {
        mix(b);
    }
    mix(layer as u8);
    for b in key.as_bytes() {
        mix(*b);
    }
    let mut s = String::with_capacity(32);
    for w in [h0, h1] {
        for b in w.to_le_bytes() {
            s.push(HEX[(b >> 4) as usize] as char);
            s.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    s
}

/// Tipo de relação associativa (L6, v0.8 — roadmap Phase 12). Memória-NATIVA:
/// persistida em side-table `sys/rel/<kind>/<a>#<b>` (storage = fonte da
/// verdade) e indexada no ART (forward `rel/…` + reverse `rev/…` — índices
/// derivados, reconstruídos no rebuild). Nenhuma inferência aqui: a camada
/// superior (agente/LLM) afirma a relação, o SGDB armazena.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RelationKind {
    /// afim/semântica fraca — simétrica no recall
    RelatedTo = 0,
    /// A --causes--> B (causalidade)
    Causes = 1,
    /// A --supports--> B (evidência)
    Supports = 2,
    /// A --contradicts--> B (contradição explícita)
    Contradicts = 3,
    /// A --derived_from--> B (linhagem semântica; usado pela consolidação)
    DerivedFrom = 4,
    /// A --supersedes--> B (B obsoletado por A; a inversa do supersede de docs)
    Supersedes = 5,
}

impl RelationKind {
    pub const ALL: [RelationKind; 6] = [
        RelationKind::RelatedTo,
        RelationKind::Causes,
        RelationKind::Supports,
        RelationKind::Contradicts,
        RelationKind::DerivedFrom,
        RelationKind::Supersedes,
    ];

    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::RelatedTo),
            1 => Some(Self::Causes),
            2 => Some(Self::Supports),
            3 => Some(Self::Contradicts),
            4 => Some(Self::DerivedFrom),
            5 => Some(Self::Supersedes),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::RelatedTo => "related_to",
            Self::Causes => "causes",
            Self::Supports => "supports",
            Self::Contradicts => "contradicts",
            Self::DerivedFrom => "derived_from",
            Self::Supersedes => "supersedes",
        }
    }

    /// Parse inverso do `as_str`. Nome `from_str` colide com o da trait
    /// `std::str::FromStr` (que retorna `Result`); esta é uma helper com
    /// retorno `Option` — `#[allow]` documentado em vez de renomear (API
    /// pública estável).
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|k| k.as_str() == s)
    }
}

impl MemoryLayer {
    /// Importância default [0..1] por camada (v0.6) — espelha o peso de
    /// `recall_weighted` (L4/L7 alta, L5 média-alta, L3 média, L2 baixa,
    /// L0/L1 mínima). Aplicada na criação; `set_importance` sobrescreve.
    pub fn default_importance(&self) -> f32 {
        match self {
            MemoryLayer::L4Semantic | MemoryLayer::L7Identity => 1.0,
            MemoryLayer::L5Procedural => 0.8,
            MemoryLayer::L3EpisodicLong => 0.4,
            MemoryLayer::L2EpisodicShort => 0.2,
            MemoryLayer::L0Sensory | MemoryLayer::L1Working => 0.0,
            MemoryLayer::L6Reserved => 0.5,
        }
    }

    /// Esta camada carrega um vetor indexável pelo BQ (L4 semântica ou L5
    /// procedural)? Forma ENUM do predicado — mesma regra de
    /// `ctype::key_carries_embedding` (que testa a storage key) e do
    /// `matches!(layer, L4Semantic | L5Procedural)` que estava digitado em
    /// 4 lugares (`engine::put_inner`, `engine::recompute_corpus_sums`,
    /// `Sgdb::remember_semantic`/`remember_operational`, `text_of`). L3 é
    /// fato LEXICAL (texto), não vetor — não entra aqui.
    pub fn carries_embedding(&self) -> bool {
        matches!(self, MemoryLayer::L4Semantic | MemoryLayer::L5Procedural)
    }
}

/// Documento de memória — encode length-prefixed (magic "NMD1").
#[derive(Clone, Debug, PartialEq)]
pub struct MemoryDoc {
    pub layer: MemoryLayer,
    pub key: String,
    pub clock: VectorClock,
    pub payload: Vec<u8>,
    /// Opcional: embedding binário (para L4/L5 BQ) — bits empacotados.
    pub bitvec: Option<Vec<u64>>,
    /// Tipo de conteúdo DECLARADO pelo writer (v1.1.6 item 2 — seam): rótulo
    /// estável (`text`/`json`/`code`/`embedding`/`binary`). Quem fornece
    /// declara (mesmo contrato de `entities`/`Embedder`); o consumidor para
    /// de depender do detector heurístico (`ContentType::stable_label`/
    /// `parse_stable_label`). `None` = não declarado (detector decide).
    /// Side-table MDM1 v6 — NMD1 intacto; v1–v5 decodificam com `None`
    /// (migração explícita, nunca reinterpreta bytes antigos).
    pub content_type: Option<String>,
    /// Proveniência/identidade (v0.6) — **SOMENTE em memória**; NÃO entra no
    /// NMD1 (contrato byte-idêntico com o OS). Persiste em `sys/meta/` e é
    /// anexada pelo engine no `get`; viaja com o doc na replicação.
    pub meta: Option<MemoryMeta>,
}

const MAGIC: &[u8; 4] = b"NMD1";

impl MemoryDoc {
    pub fn new(layer: MemoryLayer, key: &str, payload: Vec<u8>) -> Self {
        MemoryDoc {
            layer,
            key: String::from(key),
            clock: VectorClock::new(),
            payload,
            bitvec: None,
            content_type: None,
            meta: None,
        }
    }

    pub fn storage_key(&self) -> String {
        alloc::format!("md/{}/{}", self.layer.as_str(), self.key)
    }

    /// NoProto-pattern: troca payload (+ clock tick) sem mudar layer/key.
    pub fn patch_payload(&mut self, new_payload: Vec<u8>, node_id: u8) {
        self.payload = new_payload;
        self.clock.tick(node_id);
    }

    /// Key temporal byte-wise sortable (u64 BE hex) — scan_prefix `ts/`.
    pub fn sortable_ts_key(tick: u64) -> String {
        alloc::format!("ts/{:016x}", tick)
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(MAGIC);
        out.push(self.layer as u8);
        let kb = self.key.as_bytes();
        out.extend_from_slice(&(kb.len() as u32).to_le_bytes());
        out.extend_from_slice(kb);
        self.clock.encode(&mut out);
        out.extend_from_slice(&(self.payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&self.payload);
        match &self.bitvec {
            Some(bv) => {
                out.push(1);
                out.extend_from_slice(&(bv.len() as u32).to_le_bytes());
                for w in bv {
                    out.extend_from_slice(&w.to_le_bytes());
                }
            }
            None => out.push(0),
        }
        out
    }

    /// Try-encode com limites (DoS bound 9): rejeita `key>MAX_KLEN` e `payload>MAX_VLEN` antes de alocar.
    pub fn try_encode(&self) -> Result<Vec<u8>, &'static str> {
        if self.key.len() > crate::limits::MAX_KLEN {
            return Err("key exceeds MAX_KLEN");
        }
        if self.payload.len() > crate::limits::MAX_VLEN {
            return Err("payload exceeds MAX_VLEN");
        }
        // Phase 4: embedding dimension validation
        // When content_type declares embedding, validate that payload length
        // is a multiple of 4 (f32 vector elements). This prevents silent
        // corruption from mismatched embeddings.
        if let Some(ref ct) = self.content_type {
            if (ct == "embedding" || ct.starts_with("embedding"))
                && !self.payload.len().is_multiple_of(4)
            {
                return Err("embedding payload length must be multiple of 4 (f32 elements)");
            }
        }
        Ok(self.encode())
    }

    pub fn decode(data: &[u8]) -> Result<Self, &'static str> {
        if data.len() < 5 || &data[0..4] != MAGIC {
            return Err("bad magic");
        }
        let layer = MemoryLayer::from_u8(data[4]).ok_or("bad layer")?;
        let mut off = 5;
        // Parsing safety (maturation P2): leitura checada, sem unwrap em dados
        // externos — helpers `rd_u32`/`rd_u64` retornam Option (bounds-checked)
        let klen = rd_u32(data, off).ok_or("trunc keylen")? as usize;
        off += 4;
        // AUD-W1-13: avanços derivados de comprimento em checked_add — em
        // wasm32 `off + klen` dava wrap e o slice passava do buffer.
        if off.checked_add(klen).ok_or("trunc key")? > data.len() {
            return Err("trunc key");
        }
        let key = core::str::from_utf8(&data[off..off + klen])
            .map_err(|_| "utf8")?
            .into();
        off += klen;
        let (clock, n) = VectorClock::decode(&data[off..]).ok_or("trunc clock")?;
        off += n;
        let plen = rd_u32(data, off).ok_or("trunc plen")? as usize;
        off += 4;
        if off.checked_add(plen).ok_or("trunc payload")? > data.len() {
            return Err("trunc payload");
        }
        let payload = data[off..off + plen].to_vec();
        off += plen;
        if off >= data.len() {
            return Err("trunc bitflag");
        }
        let has_bv = data[off];
        off += 1;
        let bitvec = if has_bv == 1 {
            let n = rd_u32(data, off).ok_or("trunc bvlen")? as usize;
            off += 4;
            // AUD-W1-13: n*8 estava em aritmética crua — em usize de 32 bits
            // dava wrap e o bound passava; `with_capacity(n)` alocava GiB.
            let need = n.checked_mul(8).ok_or("trunc bv")?;
            if off.checked_add(need).ok_or("trunc bv")? > data.len() {
                return Err("trunc bv");
            }
            let mut bv = Vec::with_capacity(n);
            for _ in 0..n {
                bv.push(rd_u64(data, off).ok_or("trunc bv")?);
                off += 8;
            }
            Some(bv)
        } else {
            None
        };
        Ok(MemoryDoc {
            layer,
            key,
            clock,
            payload,
            bitvec,
            content_type: None,
            meta: None, // meta NÃO é serializado no NMD1 — engine anexa via sys/meta/
        })
    }
}

/// Memória completa como uma UNIDADE de replicação (v0.6 — P0-5): doc NMD1 +
/// estado lógico + janela de validade, serializados juntos.
///
/// Resolve a contradição #2 (docs/implementation-status §6): o diff/pull
/// doc-a-doc silenciosamente descartava `sys/state/`/`sys/validity/` na
/// replicação — aqui estado e validade VIAJAM com o doc. `meta` não é
/// serializado aqui (não está no NMD1): viaja dentro de `doc.meta` em
/// memória, e o importador a preserva (identidade do criador).
///
/// Wire "MDR1" v1: `magic | state u8 | vflag u8 [from u64le until u64le] |
/// metaflag u8 [mlen u32le + meta "MDM1"] | nmd1 bytes`. A meta (identidade
/// e proveniência) viaja NO record para que um delta serializado não perca o
/// criador. `decode` nunca panics em entrada malformada/truncada (parsing
/// safety) — retorna Err.
#[derive(Clone, Debug, PartialEq)]
pub struct MemoryRecord {
    pub doc: MemoryDoc,
    pub state: MemoryState,
    /// Janela `from ≤ now < until` (None = sempre válido).
    pub validity: Option<(u64, u64)>,
}

const REC_MAGIC: &[u8; 4] = b"MDR1";

impl MemoryRecord {
    pub fn new(doc: MemoryDoc, state: MemoryState, validity: Option<(u64, u64)>) -> Self {
        MemoryRecord {
            doc,
            state,
            validity,
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(24 + self.doc.encode().len());
        out.extend_from_slice(REC_MAGIC);
        out.push(self.state as u8);
        match self.validity {
            Some((from, until)) => {
                out.push(1);
                out.extend_from_slice(&from.to_le_bytes());
                out.extend_from_slice(&until.to_le_bytes());
            }
            None => out.push(0),
        }
        match &self.doc.meta {
            Some(m) => {
                out.push(1);
                let m = m.encode();
                out.extend_from_slice(&(m.len() as u32).to_le_bytes());
                out.extend_from_slice(&m);
            }
            None => out.push(0),
        }
        out.extend_from_slice(&self.doc.encode());
        out
    }

    /// Bounds-checked: Err em magic errado, estado inválido, validade/meta
    /// truncadas ou NMD1 truncado — nunca panics (fuzz-tested).
    pub fn decode(data: &[u8]) -> Result<Self, &'static str> {
        if data.len() < 6 || &data[0..4] != REC_MAGIC {
            return Err("bad record magic");
        }
        let state = MemoryState::from_u8(data[4]).ok_or("bad record state")?;
        let vflag = data[5];
        let mut off: usize = 6;
        let validity = match vflag {
            0 => None,
            1 => {
                if off.checked_add(16).ok_or("trunc validity")? > data.len() {
                    return Err("trunc validity");
                }
                let from = u64::from_le_bytes(data[off..off + 8].try_into().map_err(|_| "v")?);
                let until =
                    u64::from_le_bytes(data[off + 8..off + 16].try_into().map_err(|_| "v")?);
                off += 16;
                Some((from, until))
            }
            _ => return Err("bad validity flag"),
        };
        let meta = match data.get(off).copied().ok_or("trunc metaflag")? {
            0 => {
                off += 1;
                None
            }
            1 => {
                off += 1;
                let mlen = rd_u32(data, off).ok_or("trunc metalen")? as usize;
                off += 4;
                if off.checked_add(mlen).ok_or("trunc meta")? > data.len() {
                    return Err("trunc meta");
                }
                let m = MemoryMeta::decode(&data[off..off + mlen]).map_err(|_| "bad meta")?;
                off += mlen;
                Some(m)
            }
            _ => return Err("bad meta flag"),
        };
        let mut doc = MemoryDoc::decode(&data[off..]).map_err(|_| "trunc nmd1")?;
        doc.meta = meta;
        Ok(MemoryRecord {
            doc,
            state,
            validity,
        })
    }
}

/// Lê u32 LE em `off` sem unwrap — `None` se fora dos limites
/// (parsing safety, maturation P2).
fn rd_u32(data: &[u8], off: usize) -> Option<u32> {
    let b = data.get(off..off.checked_add(4)?)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// Lê u16 LE em `off` sem unwrap.
fn rd_u16(data: &[u8], off: usize) -> Option<u16> {
    let b = data.get(off..off.checked_add(2)?)?;
    Some(u16::from_le_bytes([b[0], b[1]]))
}

/// Lê f32 LE em `off` sem unwrap.
fn rd_f32(data: &[u8], off: usize) -> Option<f32> {
    let b = data.get(off..off.checked_add(4)?)?;
    Some(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// Saneia campo de unidade [0,1] lido de bytes externos (decode MDM1):
/// não-finito (NaN/±Inf) → neutro 0.5; fora da faixa → clamp. Os setters
/// (`set_importance`/`set_confidence`) já recusam não-finito na escrita —
/// isto cobre o caminho que eles não controlam: bytes hostis no storage ou
/// num record replicado (ver comentário no `MemoryMeta::decode`).
fn sanitize_unit(v: f32) -> f32 {
    if !v.is_finite() {
        return 0.5;
    }
    v.clamp(0.0, 1.0)
}

/// Lê u64 LE em `off` sem unwrap — `None` se fora dos limites.
fn rd_u64(data: &[u8], off: usize) -> Option<u64> {
    let b = data.get(off..off.checked_add(8)?)?;
    Some(u64::from_le_bytes([
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
    ]))
}

/// Overlay zero-copy sobre buffer NMD1 (sem clonar payload).
pub struct MemoryDocView<'a> {
    data: &'a [u8],
    layer: MemoryLayer,
    key: &'a str,
    payload: &'a [u8],
    clock_off: usize,
}

impl<'a> MemoryDocView<'a> {
    pub fn parse(data: &'a [u8]) -> Result<Self, &'static str> {
        if data.len() < 5 || &data[0..4] != MAGIC {
            return Err("bad magic");
        }
        let layer = MemoryLayer::from_u8(data[4]).ok_or("bad layer")?;
        let mut off = 5;
        if off + 4 > data.len() {
            return Err("trunc keylen");
        }
        let klen = u32::from_le_bytes(data[off..off + 4].try_into().unwrap()) as usize;
        off += 4;
        if off.checked_add(klen).ok_or("trunc key")? > data.len() {
            return Err("trunc key");
        }
        let key = core::str::from_utf8(&data[off..off + klen]).map_err(|_| "utf8")?;
        off += klen;
        let clock_off = off;
        if off.checked_add(72).ok_or("trunc clock")? > data.len() {
            return Err("trunc clock");
        }
        off += 72; // VectorClock fixed size
        let plen = rd_u32(data, off).ok_or("trunc plen")? as usize;
        off += 4;
        if off.checked_add(plen).ok_or("trunc payload")? > data.len() {
            return Err("trunc payload");
        }
        let payload = &data[off..off + plen];
        Ok(MemoryDocView {
            data,
            layer,
            key,
            payload,
            clock_off,
        })
    }

    pub fn layer(&self) -> MemoryLayer {
        self.layer
    }
    pub fn key(&self) -> &str {
        self.key
    }
    pub fn payload(&self) -> &[u8] {
        self.payload
    }
    pub fn clock_bytes(&self) -> &[u8] {
        &self.data[self.clock_off..self.clock_off + 72]
    }
    pub fn to_owned_doc(&self) -> Result<MemoryDoc, &'static str> {
        MemoryDoc::decode(self.data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec; // no_std test builds: `vec!` não está no prelude

    #[test]
    fn vector_clock_default_is_canonical_empty() {
        // ISSUE 1 (triagem s413): único "vazio" — Default == new(), ambos
        // sem nó nenhum (slots 0xFF não são nós; o derive antigo criaria
        // nodes [0u8;8] = nó 0 implícito via counter_of).
        assert_eq!(VectorClock::default(), VectorClock::new());
        assert!(VectorClock::default().is_vacuous());
        assert!(VectorClock::default().is_zero_at(0));
        assert!(VectorClock::default().is_zero_at(7));
        assert!(VectorClock::new().entries().is_empty());
        // nó com contador 0 explícito segue vacuous (semântica, não forma)
        let mut c = VectorClock::new();
        c.set_counter(3, 0);
        assert!(c.is_vacuous());
        assert!(c.is_zero_at(3)); // contador explícito 0
        c.set_counter(3, 5);
        assert!(!c.is_vacuous());
        assert!(!c.is_zero_at(3));
        // golden de mutação: sem o Default manual, este teste morre
        // (default() teria nodes[0]=0 → counter_of(0)=0 ≠ 0xFF-free... o
        // eq semântico ainda casaria, mas entries() não seria vazio).
        assert!(VectorClock::default().entries().is_empty());
    }

    #[test]
    fn memory_layer_label_roundtrip() {
        // ISSUE 9 (triagem s413): "L4" e "L4Semantic" → L4Semantic, e volta.
        for l in ALL_LAYERS {
            assert_eq!(MemoryLayer::from_label(l.as_str()), Some(l));
            assert_eq!(MemoryLayer::from_label(long_name(l)), Some(l));
            assert_eq!(
                MemoryLayer::from_label(l.as_str()).unwrap().as_str(),
                l.as_str()
            );
        }
        assert_eq!(MemoryLayer::from_label("L9"), None);
        assert_eq!(MemoryLayer::from_label("nope"), None);
        assert_eq!(MemoryLayer::from_label("L"), None);
        assert_eq!(MemoryLayer::from_label(""), None);
    }

    #[test]
    fn roundtrip_doc() {
        let mut doc = MemoryDoc::new(MemoryLayer::L1Working, "hello", b"world".to_vec());
        doc.clock.tick(1);
        let enc = doc.encode();
        assert_eq!(&enc[0..4], b"NMD1");
        let view = MemoryDocView::parse(&enc).unwrap();
        assert_eq!(view.key(), "hello");
        assert_eq!(view.payload(), b"world");
        assert_eq!(view.clock_bytes().len(), 72);
        let dec = MemoryDoc::decode(&enc).unwrap();
        assert_eq!(dec.key, "hello");
        assert_eq!(dec.payload, b"world");
        assert_eq!(dec.layer, MemoryLayer::L1Working);
    }

    #[test]
    fn roundtrip_with_bitvec() {
        let mut doc = MemoryDoc::new(MemoryLayer::L4Semantic, "emb1", vec![0u8; 16]);
        doc.bitvec = Some(vec![0xDEAD_BEEF_CAFE_F00Du64, 0x1234]);
        let enc = doc.encode();
        let dec = MemoryDoc::decode(&enc).unwrap();
        assert_eq!(dec.bitvec, Some(vec![0xDEAD_BEEF_CAFE_F00Du64, 0x1234]));
    }

    #[test]
    fn bad_magic_rejected() {
        assert!(MemoryDoc::decode(b"XXXXgarbage").is_err());
        assert!(MemoryDocView::parse(b"XXXX").is_err());
    }

    /// AUD-W1-13 — mutação que deve falhar: `off + n*8` sem checked_mul
    /// (wrap em usize de 32 bits) e `with_capacity(n)` com n = u32::MAX.
    #[test]
    fn decode_rejects_bitvec_len_u32_max() {
        let doc = MemoryDoc::new(MemoryLayer::L4Semantic, "k", vec![]);
        let mut enc = doc.encode();
        let last = enc.len() - 1;
        assert_eq!(enc[last], 0, "sem bitvec = flag 0 no fim");
        enc[last] = 1;
        enc.extend_from_slice(&u32::MAX.to_le_bytes());
        assert!(MemoryDoc::decode(&enc).is_err());
    }

    /// Fuzz determinístico (maturation P6): decoders NUNCA panics com entrada
    /// corrompida/truncada — falha segura (Err) em vez de panic.
    #[test]
    fn decode_never_panics_on_malformed() {
        // sementes determinísticas de LCG — entrada adversarial variada
        let mut state = 0x1234_5678_9ABC_DEF0u64;
        let bytes = |n: usize, s: &mut u64| -> Vec<u8> {
            (0..n)
                .map(|_| {
                    *s = s.wrapping_mul(1103515245).wrapping_add(12345);
                    ((*s >> 32) & 0xFF) as u8
                })
                .collect()
        };
        for len in 0..64usize {
            for _ in 0..32 {
                let data = bytes(len, &mut state);
                // decode e view nunca panics
                let _ = MemoryDoc::decode(&data);
                let _ = MemoryDocView::parse(&data);
            }
        }
        // casos específicos: magic ok mas campos truncados
        let mut good = MemoryDoc::new(MemoryLayer::L4Semantic, "k", vec![0xAA]);
        good.bitvec = Some(vec![1, 2, 3]);
        let enc = good.encode();
        for cut in 0..enc.len() {
            let _ = MemoryDoc::decode(&enc[..cut]); // truncado em todo ponto
        }
    }

    #[test]
    fn golden_nmd1_bytes() {
        // Byte-exact golden (P2 — format versioning): fixed NMD1 layout by
        // contract with the OS. doc L1 "k" payload [0xAA], no clock tick, no
        // bitvec:
        //   magic NMD1 | layer 0x01 | klen 0x01 u32le | 'k' |
        //   VectorClock 72B (8×0xFF nodes + 8×0 u64) | plen 0x01 u32le | 0xAA |
        //   bitflag 0x00
        let doc = MemoryDoc::new(MemoryLayer::L1Working, "k", vec![0xAA]);
        let enc = doc.encode();
        let mut want: Vec<u8> = Vec::new();
        want.extend_from_slice(b"NMD1");
        want.push(0x01); // L1
        want.extend_from_slice(&1u32.to_le_bytes());
        want.push(b'k');
        want.extend_from_slice(&[0xFFu8; 8]); // nodes
        want.extend_from_slice(&[0u8; 64]); // counts
        want.extend_from_slice(&1u32.to_le_bytes());
        want.push(0xAA);
        want.push(0x00); // bitflag: sem bitvec
        assert_eq!(enc, want);
    }

    // ── VectorClock: causal ordering, concurrency, merge (P2) ──────────────

    fn vc(pairs: &[(u8, u64)]) -> VectorClock {
        let mut c = VectorClock::new();
        for &(n, cnt) in pairs {
            for _ in 0..cnt {
                c.tick(n);
            }
        }
        c
    }

    #[test]
    fn vc_equal() {
        let a = vc(&[(1, 3), (2, 1)]);
        let b = vc(&[(2, 1), (1, 3)]); // mesma contagem, ordem de insert diferente
        assert_eq!(a, b);
        assert!(!a.happens_before(&b));
        assert!(!b.happens_before(&a));
        assert!(!a.concurrent(&b)); // iguais não são concorrentes
        assert!(!b.concurrent(&a));
    }

    #[test]
    fn vc_happens_before_less() {
        let a = vc(&[(1, 2)]);
        let b = vc(&[(1, 3)]);
        assert!(a.happens_before(&b)); // a ≺ b (contador menor)
        assert!(!b.happens_before(&a));
        assert!(!a.concurrent(&b));

        // nó presente em b e ausente em a → a ≺ b (0 < oc)
        let c = vc(&[]);
        let d = vc(&[(5, 1)]);
        assert!(c.happens_before(&d));
        assert!(!d.happens_before(&c));
    }

    #[test]
    fn vc_happens_before_greater() {
        let a = vc(&[(1, 5)]);
        let b = vc(&[(1, 2)]);
        assert!(b.happens_before(&a));
        assert!(!a.happens_before(&b));
    }

    #[test]
    fn vc_concurrent_detection() {
        // a incrementou nó 1; b incrementou nó 2 — incomparáveis → concorrentes
        let a = vc(&[(1, 1)]);
        let b = vc(&[(2, 1)]);
        assert!(!a.happens_before(&b));
        assert!(!b.happens_before(&a));
        assert!(a.concurrent(&b));
        assert!(b.concurrent(&a));

        // mesmo nó, contadores iguais, mas com divergência em outro nó
        let c = vc(&[(1, 2), (3, 1)]);
        let d = vc(&[(1, 2), (4, 1)]);
        assert!(c.concurrent(&d));
    }

    #[test]
    fn vc_merge_union_and_max() {
        let mut a = vc(&[(1, 2)]);
        let b = vc(&[(2, 3)]);
        a.merge(&b);
        assert_eq!(a.counter_of(1), 2);
        assert_eq!(a.counter_of(2), 3);

        // max por nó (não soma)
        let mut c = vc(&[(1, 2)]);
        let d = vc(&[(1, 5)]);
        c.merge(&d);
        assert_eq!(c.counter_of(1), 5);
    }

    #[test]
    fn vc_merge_commutative() {
        let a = vc(&[(1, 2), (2, 1)]);
        let b = vc(&[(1, 1), (2, 3)]);
        let mut ab = a.clone();
        ab.merge(&b);
        let mut ba = b.clone();
        ba.merge(&a);
        assert_eq!(ab, ba); // merge é comutativo e idempotente
        assert_eq!(ab.counter_of(1), 2);
        assert_eq!(ab.counter_of(2), 3);
    }

    #[test]
    fn vc_overflow_saturates() {
        let mut c = VectorClock::new();
        c.nodes[0] = 1;
        c.counts[0] = u64::MAX;
        c.tick(1); // satura, não wrappa
        assert_eq!(c.counts[0], u64::MAX);
    }

    #[test]
    fn vc_encode_decode_roundtrip() {
        let c = vc(&[(1, 3), (2, 1), (7, 9)]);
        let mut enc = Vec::new();
        c.encode(&mut enc);
        let (dec, n) = VectorClock::decode(&enc).unwrap();
        assert_eq!(n, 72);
        assert_eq!(dec, c);
        // decode rejeita truncado
        assert!(VectorClock::decode(&enc[..70]).is_none());
    }

    // ── VectorClock dinâmico (>8 nós, v0.6) ────────────────────────────────

    #[test]
    fn vc_dynamic_nodes_beyond_eight() {
        let mut c = VectorClock::new();
        for n in 1..=9u8 {
            c.tick(n);
        }
        assert_eq!(c.counter_of(9), 1);
        assert_eq!(c.counter_of(1), 1);
        // fast path: ≤8 nós não toca o overflow
        let mut d = VectorClock::new();
        for n in 1..=8u8 {
            d.tick(n);
        }
        assert!(d.overflow.is_empty());
        // NMD1 = 72B fixos; o overflow NÃO entra no wire (por design)
        let mut enc = Vec::new();
        c.encode(&mut enc);
        assert_eq!(enc.len(), 72);
        let (dec, _) = VectorClock::decode(&enc).unwrap();
        assert_eq!(dec.counter_of(9), 0); // overflow perdido no NMD1
        assert_eq!(dec.counter_of(1), 1); // fixo sobrevive
                                          // igualdade semântica inclui o overflow
        let mut c2 = VectorClock::new();
        for n in 1..=9u8 {
            c2.tick(n);
        }
        assert_eq!(c, c2);
    }

    #[test]
    fn vc_dynamic_happens_before_and_concurrent() {
        // 10 nós: b (1..=9) ≺ a (1..=10)
        let mut a = VectorClock::new();
        for n in 1..=10u8 {
            a.tick(n);
        }
        let mut b = VectorClock::new();
        for n in 1..=9u8 {
            b.tick(n);
        }
        assert!(b.happens_before(&a));
        assert!(!a.happens_before(&b));
        assert!(!a.concurrent(&b));
        // concorrência via overflow (nós 11 e 12)
        let mut c = VectorClock::new();
        c.tick(11);
        let mut d = VectorClock::new();
        d.tick(12);
        assert!(c.concurrent(&d));
        assert!(d.concurrent(&c));
    }

    #[test]
    fn vc_dynamic_merge_union_max_and_properties() {
        let mut a = VectorClock::new();
        a.tick(1);
        for n in 2..=10u8 {
            a.tick(n); // 2..=9 fixos, 10 overflow
        }
        let mut b = VectorClock::new();
        b.tick(9);
        b.tick(10);
        b.tick(10); // contador 2
        b.tick(2);
        b.tick(2); // contador 2
        a.merge(&b);
        assert_eq!(a.counter_of(1), 1);
        assert_eq!(a.counter_of(2), 2); // max (1 vs 2)
        assert_eq!(a.counter_of(9), 1); // max (1 vs 1)
        assert_eq!(a.counter_of(10), 2); // max no overflow (1 vs 2)
                                         // merge nunca decresce: re-merge é no-op
        let snapshot = a.clone();
        a.merge(&b);
        assert_eq!(a, snapshot);
        // comutativo + idempotente (propriedade CRDT, item 30)
        let mut ba = b.clone();
        ba.merge(&a);
        assert_eq!(ba, a);
        let mut aa = a.clone();
        aa.merge(&a);
        assert_eq!(aa, a);
    }

    #[test]
    fn vc_bounded_node_policy() {
        // registro dinâmico limitado (nunca cresce sem limite)
        let mut c = VectorClock::new();
        for n in 0..=255u8 {
            c.set_counter(n, 1);
        }
        let total = 8 + c.overflow.len();
        assert!(total <= 256);
        // nós no limite ainda respondem
        assert_eq!(c.counter_of(255), 1);
        assert_eq!(c.counter_of(9), 1);
    }

    #[test]
    fn vc_tick_saturates_dynamic() {
        let mut c = VectorClock::new();
        c.set_counter(200, u64::MAX);
        c.tick(200); // satura, não wrappa
        assert_eq!(c.counter_of(200), u64::MAX);
    }

    // ── MemoryMeta: roundtrip + parsing safety (v0.6) ──────────────────────

    fn sample_meta() -> MemoryMeta {
        MemoryMeta {
            memory_id: String::from("aabbccddeeff00112233445566778899"),
            version_id: String::from("00112233445566778899aabbccddeeff"),
            source: 7,
            confidence: 0.9,
            importance: 0.6,
            created_tick: 42,
            parent_ids: vec![String::from("p1"), String::from("p2")],
            clock_overflow: vec![(9, 3), (12, 1)],
            last_reinforced: 99,
            scope: String::from("project/demo"),
            entities: vec![
                String::from("cafe"),
                String::from("Brasil"),
                String::from("neural-sgdb"),
            ],
            content_type: Some(String::from("json")),
            scope_dims: ScopeDims {
                user: String::from("ana"),
                agent: String::from("planner"),
                app: String::from("loja"),
                run: String::from("s1"),
            },
            model_id: String::from("all-MiniLM-L6-v2-384"),
            authority: 0,
        }
    }

    #[test]
    fn meta_decode_sanitizes_non_finite_and_out_of_range() {
        // v1.6.0-fix (auditoria): bytes hostis no storage / num record
        // replicado podiam carregar NaN/Inf em `confidence`/`importance` —
        // e `(meta + d).clamp(0,1)` em `reinforce`/`feedback` PRESERVA NaN,
        // gravando-o de volta. O decode saneia (não-finito → 0.5; fora de
        // [0,1] → clamp). Morre sem o fix: decode devolvia NaN cru.
        let mut m = sample_meta();
        m.confidence = f32::NAN;
        m.importance = 7.5; // fora de [0,1] — bit-existente no wire
        let dec = MemoryMeta::decode(&m.encode()).unwrap();
        assert_eq!(dec.confidence, 0.5, "NaN → neutro, nunca NaN persistido");
        assert_eq!(dec.importance, 1.0, "fora de [0,1] → clamp");
        // metas legítimas são bit-idênticas (nenhuma mudança de comportamento)
        let ok = sample_meta();
        assert_eq!(MemoryMeta::decode(&ok.encode()).unwrap(), ok);
    }

    #[test]
    fn meta_roundtrip() {
        let m = sample_meta();
        let dec = MemoryMeta::decode(&m.encode()).unwrap();
        assert_eq!(dec, m);
        // meta vazia (sem parents/overflow)
        let m2 = MemoryMeta {
            memory_id: String::from("00"),
            parent_ids: Vec::new(),
            clock_overflow: Vec::new(),
            ..sample_meta()
        };
        let dec2 = MemoryMeta::decode(&m2.encode()).unwrap();
        assert_eq!(dec2, m2);
    }

    #[test]
    fn meta_v2_roundtrip_preserves_version_id() {
        let m = sample_meta();
        assert_ne!(m.version_id, m.memory_id);
        let dec = MemoryMeta::decode(&m.encode()).unwrap();
        assert_eq!(dec, m);
        assert_eq!(dec.version_id, m.version_id);
    }

    #[test]
    fn meta_v8_authority_roundtrip_and_v7_migration() {
        // ISSUE 21 (triagem s413): authority viaja no MDM1 v8; v1–v7
        // decodificam com 0 (learned) — migração explícita.
        let mut m = sample_meta();
        m.authority = 255;
        let dec = MemoryMeta::decode(&m.encode()).unwrap();
        assert_eq!(dec.authority, 255);
        // v7 (corte do byte de authority) decodifica com 0
        let enc_full = m.encode();
        let mut enc7 = enc_full.clone();
        enc7.truncate(enc7.len() - 1); // authority = 1 byte no fim
        enc7[4] = 7;
        let dec7 = MemoryMeta::decode(&enc7).unwrap();
        assert_eq!(dec7.authority, 0, "v7 = learned (migração explícita)");
        // sanity: decode do blob completo ok; truncado no meio → pode Err
        assert!(MemoryMeta::decode(&enc_full).is_ok());
    }

    #[test]
    fn meta_v1_decodes_with_slot_version_migration() {
        // v1 (pré-Phase 3): sem version_id — migração EXPLÍCITA p/ version_id
        // = memory_id (a 1ª versão de um slot é o próprio slot). O v1 não
        // é reinterpretado silenciosamente: o decode conhece os dois layouts.
        let enc_full = sample_meta().encode();
        // campos por versão (sufixos que cada corte remove)
        let scope = sample_meta().scope;
        let ents: usize = sample_meta().entities.iter().map(|e| 2 + e.len()).sum();
        let ct: usize = 2 + sample_meta().content_type.as_ref().unwrap().len();
        // v7: 4 dims + model_id no fim
        let v7tail: usize = [
            sample_meta().scope_dims.user.len(),
            sample_meta().scope_dims.agent.len(),
            sample_meta().scope_dims.app.len(),
            sample_meta().scope_dims.run.len(),
            sample_meta().model_id.len(),
        ]
        .iter()
        .sum::<usize>()
            + 5 * 2;
        // v1: remove v7 + v6 (ct) + v5 (entities) + v4 (scope) + v3 (lr) + v2 (vid)
        let cut = enc_full.len()
            - v7tail
            - ct
            - ents
            - 2
            - scope.len()
            - 8
            - 2
            - sample_meta().version_id.len();
        let mut enc = enc_full.clone();
        enc.truncate(cut);
        enc[4] = 1;
        let dec = MemoryMeta::decode(&enc).unwrap();
        assert_eq!(dec.version_id, dec.memory_id);
        assert_eq!(dec.version_id, "aabbccddeeff00112233445566778899");
        assert_eq!(dec.last_reinforced, 0, "v1 nunca reforçada");
        assert_eq!(dec.scope, "", "v1 = escopo global");
        assert!(dec.entities.is_empty(), "v1 = sem entidades");
        assert!(dec.content_type.is_none(), "v1 = tipo não declarado");
        // v2 (sem lr/scope/entities/ct) também decodifica
        let mut enc2 = enc_full.clone();
        let cut2 = enc2.len() - v7tail - ct - ents - 2 - scope.len() - 8;
        enc2.truncate(cut2);
        enc2[4] = 2;
        let dec2 = MemoryMeta::decode(&enc2).unwrap();
        assert_eq!(dec2.last_reinforced, 0);
        assert_eq!(dec2.scope, "");
        assert!(dec2.entities.is_empty());
        assert!(dec2.content_type.is_none());
        assert_eq!(dec2.version_id, sample_meta().version_id);
        // v3 (sem scope/entities/ct) decodifica com scope=""
        let mut enc3 = enc_full.clone();
        let cut3 = enc3.len() - v7tail - ct - ents - 2 - scope.len();
        enc3.truncate(cut3);
        enc3[4] = 3;
        let dec3 = MemoryMeta::decode(&enc3).unwrap();
        assert_eq!(dec3.last_reinforced, sample_meta().last_reinforced);
        assert_eq!(dec3.scope, "", "v3 = escopo global (migração v4 explícita)");
        assert!(dec3.entities.is_empty(), "v3 = sem entidades");
        assert!(dec3.content_type.is_none());
        // v4 (sem entities/ct) decodifica com lista vazia
        let mut enc4 = enc_full.clone();
        let cut4 = enc4.len() - v7tail - ct - ents;
        enc4.truncate(cut4);
        enc4[4] = 4;
        let dec4 = MemoryMeta::decode(&enc4).unwrap();
        assert_eq!(dec4.scope, sample_meta().scope, "v4 preserva o scope");
        assert!(
            dec4.entities.is_empty(),
            "v4 = sem entidades (migração v5 explícita)"
        );
        assert!(dec4.content_type.is_none());
        // v5 (sem ct) decodifica com tipo não declarado — migração v6 explícita
        let mut enc5 = enc_full.clone();
        let cut5 = enc5.len() - v7tail - ct;
        enc5.truncate(cut5);
        enc5[4] = 5;
        let dec5 = MemoryMeta::decode(&enc5).unwrap();
        assert_eq!(
            dec5.entities,
            sample_meta().entities,
            "v5 preserva entidades"
        );
        assert!(dec5.content_type.is_none(), "v5 = tipo não declarado");
        // v6 (sem dims/model) decodifica com dims do legado + model vazio
        let mut enc6 = enc_full.clone();
        let cut6 = enc6.len() - v7tail;
        enc6.truncate(cut6);
        enc6[4] = 6;
        let dec6 = MemoryMeta::decode(&enc6).unwrap();
        assert_eq!(
            dec6.scope_dims.user,
            sample_meta().scope,
            "v6 legado mapeia user"
        );
        assert!(dec6.model_id.is_empty(), "v6 = model desconhecido");
        // versão desconhecida → Err (v8 agora é válida — authority)
        let mut bad = enc_full.clone();
        bad[4] = 9;
        assert!(MemoryMeta::decode(&bad).is_err());
        // truncado no vid → Err, nunca panic
        let full = enc_full;
        for cut in 0..full.len() {
            let _ = MemoryMeta::decode(&full[..cut]);
        }
    }

    #[test]
    fn meta_never_panics_on_malformed() {
        let mut state = 0xDEAD_BEEF_CAFE_F00Du64;
        let bytes = |n: usize, s: &mut u64| -> Vec<u8> {
            (0..n)
                .map(|_| {
                    *s = s.wrapping_mul(1103515245).wrapping_add(12345);
                    ((*s >> 32) & 0xFF) as u8
                })
                .collect()
        };
        for len in 0..96usize {
            for _ in 0..16 {
                let _ = MemoryMeta::decode(&bytes(len, &mut state));
            }
        }
        // magic ok mas campos truncados — corte em todo ponto
        let enc = sample_meta().encode();
        for cut in 0..enc.len() {
            let _ = MemoryMeta::decode(&enc[..cut]);
        }
        // magic errado / versão desconhecida
        assert!(MemoryMeta::decode(b"XXXX").is_err());
        let mut bad = sample_meta().encode();
        bad[4] = 99;
        assert!(MemoryMeta::decode(&bad).is_err());
    }

    #[test]
    fn memory_id_deterministic_and_distinct() {
        let id1 = generate_memory_id(3, 7, MemoryLayer::L4Semantic, "k");
        let id2 = generate_memory_id(3, 7, MemoryLayer::L4Semantic, "k");
        assert_eq!(id1, id2); // determinístico
        assert_eq!(id1.len(), 32); // 128 bits hex
        assert!(id1.chars().all(|c| c.is_ascii_hexdigit()));
        // distinto por nó / tick / layer / key
        assert_ne!(id1, generate_memory_id(4, 7, MemoryLayer::L4Semantic, "k"));
        assert_ne!(id1, generate_memory_id(3, 8, MemoryLayer::L4Semantic, "k"));
        assert_ne!(
            id1,
            generate_memory_id(3, 7, MemoryLayer::L3EpisodicLong, "k")
        );
        assert_ne!(id1, generate_memory_id(3, 7, MemoryLayer::L4Semantic, "k2"));
    }

    #[test]
    fn doc_with_meta_encodes_byte_identical() {
        // o NMD1 NUNCA vê a meta — contrato byte-idêntico preservado
        let mut a = MemoryDoc::new(MemoryLayer::L4Semantic, "k", vec![1, 2, 3, 4]);
        let b = a.clone();
        a.meta = Some(sample_meta());
        assert_eq!(a.encode(), b.encode());
        // e decode deixa meta = None (o engine anexa via sys/meta/)
        let dec = MemoryDoc::decode(&a.encode()).unwrap();
        assert!(dec.meta.is_none());
    }

    #[test]
    fn layer_default_importance_sane() {
        assert_eq!(MemoryLayer::L4Semantic.default_importance(), 1.0);
        assert_eq!(MemoryLayer::L1Working.default_importance(), 0.0);
        assert!(MemoryLayer::L3EpisodicLong.default_importance() < 0.5);
        assert!(MemoryLayer::L5Procedural.default_importance() > 0.5);
    }

    // ── Merge associativo (propriedade CRDT — item 30) ─────────────────────

    #[test]
    fn vc_merge_associative() {
        // merge(merge(a,b),c) == merge(a, merge(b,c)) — a ordem de entrega
        // nunca muda o ponto-fixo.
        let a = vc(&[(1, 2), (2, 3)]);
        let b = vc(&[(2, 1), (3, 5)]);
        let c = vc(&[(1, 5), (4, 2)]);
        let mut ab_c = a.clone();
        ab_c.merge(&b);
        ab_c.merge(&c);
        let mut bc = b.clone();
        bc.merge(&c);
        let mut a_bc = a.clone();
        a_bc.merge(&bc);
        assert_eq!(ab_c, a_bc);
        // ponto-fixo: re-merge de `c` não muda nada
        let snapshot = ab_c.clone();
        ab_c.merge(&c);
        assert_eq!(ab_c, snapshot);
    }

    #[test]
    fn vc_entries_accessor() {
        let mut c = VectorClock::new();
        c.tick(3);
        c.tick(3);
        c.tick(9); // overflow (>8 nós)
        let mut e = c.entries();
        e.sort();
        assert_eq!(e, vec![(3, 2), (9, 1)]);
    }

    // ── MemoryRecord: unidade de replicação doc + estado + validade (P0-5) ─

    #[test]
    fn memory_record_roundtrip() {
        let mut doc = MemoryDoc::new(MemoryLayer::L4Semantic, "k", vec![1, 2, 3, 4]);
        doc.clock.tick(1);
        doc.meta = Some(sample_meta());
        let rec = MemoryRecord::new(doc.clone(), MemoryState::Superseded, Some((10, 200)));
        let dec = MemoryRecord::decode(&rec.encode()).unwrap();
        assert_eq!(dec, rec);
        // sem validade
        let rec2 = MemoryRecord::new(doc, MemoryState::Active, None);
        let dec2 = MemoryRecord::decode(&rec2.encode()).unwrap();
        assert_eq!(dec2, rec2);
    }

    #[test]
    fn memory_record_never_panics_on_malformed() {
        // fuzz determinístico LCG — nunca panics
        let mut state = 0xFEED_FACE_CAFE_BEEFu64;
        let bytes = |n: usize, s: &mut u64| -> Vec<u8> {
            (0..n)
                .map(|_| {
                    *s = s.wrapping_mul(1103515245).wrapping_add(12345);
                    ((*s >> 32) & 0xFF) as u8
                })
                .collect()
        };
        for len in 0..64usize {
            for _ in 0..16 {
                let _ = MemoryRecord::decode(&bytes(len, &mut state));
            }
        }
        // magic ok, truncado em todo ponto
        let rec = MemoryRecord::new(
            MemoryDoc::new(MemoryLayer::L4Semantic, "k", vec![1, 2, 3, 4]),
            MemoryState::Archived,
            Some((1, 2)),
        );
        let enc = rec.encode();
        for cut in 0..enc.len() {
            let _ = MemoryRecord::decode(&enc[..cut]);
        }
        // estado inválido / flag de validade inválida → Err, nunca panic
        let mut bad = rec.encode();
        bad[4] = 99;
        assert!(MemoryRecord::decode(&bad).is_err());
        let mut bad2 = rec.encode();
        bad2[5] = 2;
        assert!(MemoryRecord::decode(&bad2).is_err());
        assert!(MemoryRecord::decode(b"XXXX").is_err());
    }
}

// ── P1-4: property tests decode∘encode (NMD1) + merge associativo ──
// Harness LCG determinístico (zero deps; decisão P1-4). Estratégias respeitam
// as invariantes do wire:
// - VectorClock: overflow NÃO entra no NMD1 (só os 72B fixos) → geração usa
//   só os 8 slots fixos (node_id < 8), senão roundtrip não é igual.
// - Meta: encode usa `as u16` (sem try_encode) → strings curtas; confidence/
//   importance nunca NaN (PartialEq quebra em NaN).
#[cfg(test)]
mod prop_tests {
    use super::*;
    use alloc::format;
    use alloc::vec;
    use alloc::vec::Vec;

    fn rng(state: &mut u64) -> u64 {
        *state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        *state >> 32
    }

    fn doc(state: &mut u64) -> MemoryDoc {
        let layer = MemoryLayer::from_u8((rng(state) % 8) as u8).unwrap();
        let payload_len = (rng(state) % 64) as usize;
        let payload: Vec<u8> = (0..payload_len).map(|_| rng(state) as u8).collect();
        let mut d = MemoryDoc::new(layer, "k", payload);
        // node_id < 8 (slots fixos) — overflow não viaja no NMD1
        d.clock.tick((rng(state) % 8) as u8);
        d.bitvec = Some(vec![rng(state), rng(state), 1]);
        d
    }

    #[test]
    fn prop_doc_roundtrip_lcg() {
        let mut state = 0xC0FF_EE00_5EED_0001u64;
        for _ in 0..2000 {
            let d = doc(&mut state);
            let dec = MemoryDoc::decode(&d.encode()).unwrap();
            assert_eq!(dec, d);
        }
    }

    #[test]
    fn prop_record_roundtrip_lcg() {
        let mut state = 0xC0FF_EE00_5EED_0002u64;
        for _ in 0..2000 {
            let d = doc(&mut state);
            let state_u8 = (rng(&mut state) % 5) as u8;
            let has_val = rng(&mut state).is_multiple_of(2);
            let validity = if has_val {
                Some((rng(&mut state), rng(&mut state)))
            } else {
                None
            };
            let rec = MemoryRecord::new(d, MemoryState::from_u8(state_u8).unwrap(), validity);
            let dec = MemoryRecord::decode(&rec.encode()).unwrap();
            assert_eq!(dec, rec);
        }
    }

    #[test]
    fn prop_meta_roundtrip_lcg() {
        let mut state = 0xC0FF_EE00_5EED_0003u64;
        for _ in 0..2000 {
            let id_len = 1 + (rng(&mut state) % 16) as usize;
            let id: String = (0..id_len)
                .map(|_| format!("{:x}", rng(&mut state) % 16))
                .collect();
            let m = MemoryMeta {
                memory_id: id.clone(),
                version_id: id,
                source: rng(&mut state) as u8,
                confidence: (rng(&mut state) % 10_001) as f32 / 10_000.0,
                importance: (rng(&mut state) % 10_001) as f32 / 10_000.0,
                created_tick: rng(&mut state),
                parent_ids: Vec::new(),
                clock_overflow: Vec::new(),
                last_reinforced: 0,
                scope: String::new(),
                entities: Vec::new(),
                content_type: None,
                scope_dims: ScopeDims::new(),
                model_id: String::new(),
                authority: 0,
            };
            let dec = MemoryMeta::decode(&m.encode()).unwrap();
            assert_eq!(dec, m);
        }
    }

    fn build_clock(state: &mut u64) -> VectorClock {
        let mut c = VectorClock::new();
        let n = rng(state) % 8;
        for _ in 0..n {
            c.set_counter((rng(state) % 8) as u8, rng(state));
        }
        c
    }

    // LWW join (max element-wise) — associativo, comutativo, idempotente,
    // monotônico. Propriedades algébricas de semilattice — chave para a
    // convergência do CRDT.
    #[test]
    fn prop_clock_merge_is_lww_semilattice() {
        let mut state = 0xC0FF_EE00_5EED_0004u64;
        for _ in 0..2000 {
            let a = build_clock(&mut state);
            let b = build_clock(&mut state);
            let c = build_clock(&mut state);
            // associativo: merge(a, merge(b, c)) == merge(merge(a, b), c)
            let mut left = a.clone();
            let mut bc = b.clone();
            bc.merge(&c);
            left.merge(&bc);
            let mut right = a.clone();
            right.merge(&b);
            right.merge(&c);
            assert_eq!(left, right, "associatividade");
            // comutativo
            let mut ab = a.clone();
            ab.merge(&b);
            let mut ba = b.clone();
            ba.merge(&a);
            assert_eq!(ab, ba, "comutatividade");
            // idempotente
            let mut aa = a.clone();
            aa.merge(&a);
            assert_eq!(aa, a, "idempotência");
            // monotônico: merge nunca decresce
            let mut ab2 = a.clone();
            ab2.merge(&b);
            assert!(a.happens_before(&ab2) || a == ab2, "monotonicidade");
        }
    }
}

#[cfg(test)]
mod v144_golden_tests {
    use super::*;

    fn meta_v8() -> MemoryMeta {
        MemoryMeta {
            memory_id: String::from("aabbccddeeff00112233445566778899"),
            version_id: String::from("00112233445566778899aabbccddeeff"),
            source: 7,
            confidence: 0.9,
            importance: 0.6,
            created_tick: 42,
            parent_ids: alloc::vec![String::from("p1")],
            clock_overflow: alloc::vec![(9, 3)],
            last_reinforced: 99,
            scope: String::new(),
            entities: alloc::vec![],
            content_type: None,
            scope_dims: ScopeDims::new(),
            model_id: String::new(),
            authority: 255,
        }
    }

    /// v1.4.4 (Lote E, ISSUE 18): golden byte-exato da **MDM1 v8** — o campo
    /// `authority` (triagem s413 ISSUE 21) entrou no wire da side-table. Sem
    /// golden, um off errado no encode passaria despercebido até o peer do OS
    /// ler um meta diferente do esperado.
    ///
    /// Pina: magic MDM1, versao 8 no byte 4 e `authority` como ULTIMO byte
    /// (disciplina "todo campo avança off" — a lição do bug de decode do
    /// `scope` no v1.1.4).
    #[test]
    fn golden_mdm1_v8_layout_pins_authority_as_last_field() {
        let m = meta_v8();
        let enc = m.encode();
        assert_eq!(&enc[0..4], b"MDM1", "magic byte-exato");
        assert_eq!(enc[4], 8, "versao da meta = 8 (authority)");
        assert_eq!(
            *enc.last().unwrap(),
            255,
            "authority viaja como ultimo campo da MDM1"
        );
        // roundtrip byte-exato do campo novo
        let back = MemoryMeta::decode(&enc).expect("decode da MDM1 v8");
        assert_eq!(back.authority, 255);
        // e o byte e mesmo o ULTIMO: mudar so o authority muda so o ultimo byte
        let mut m0 = m.clone();
        m0.authority = 0;
        let enc0 = m0.encode();
        assert_eq!(
            enc0.len(),
            enc.len(),
            "authority = 1 byte, sem tamanho variavel"
        );
        let mut diffs = 0;
        for (a, b) in enc0.iter().zip(enc.iter()) {
            if a != b {
                diffs += 1;
            }
        }
        assert_eq!(diffs, 1, "so o byte do authority muda entre 0 e 255");
        let vc = VectorClock::default();
        assert!(vc.is_vacuous());
    }

    #[test]
    fn resolution_record_new_and_encode_decode() {
        let rr = ResolutionRecord::new(
            100,
            "mem_00000000000000000000000000000000",
            "version_00000000000000000000000000000000",
            3,
            "Better version arrived",
        );
        let encoded = rr.encode();
        let decoded = ResolutionRecord::decode(&encoded).unwrap();
        assert_eq!(rr, decoded);
    }

    #[test]
    fn tmb2_decode_rejects_lengths_8_to_11() {
        // AUD-W1-01: mutacao que deve falhar = voltar a guarda para `< 8`
        // (o slice 4..12 entra em panico e este loop morre).
        for len in 8..=11usize {
            let mut buf = alloc::vec![0u8; len];
            buf[0..4].copy_from_slice(b"TMB2");
            assert!(
                ResolutionRecord::decode(&buf).is_err(),
                "len {len} deveria ser rejeitado sem panic"
            );
        }
    }

    #[test]
    fn resolution_try_encode_rejects_long_reason() {
        let long = "x".repeat(u16::MAX as usize + 1);
        let rec = ResolutionRecord::new(1, "mid", "vid", 0, &long);
        assert_eq!(rec.try_encode(), Err("reason too long"));
        let at_limit = "x".repeat(u16::MAX as usize);
        let ok = ResolutionRecord::new(1, "mid", "vid", 0, &at_limit);
        assert!(ok.try_encode().is_ok());
    }

    #[test]
    fn meta_try_encode_rejects_oversized_fields() {
        let mut m = meta_v8();
        m.scope = "s".repeat(u16::MAX as usize + 1);
        assert_eq!(m.try_encode(), Err("scope too long"));
        m.scope.clear();
        assert!(m.try_encode().is_ok());
        m.parent_ids = alloc::vec![String::from("p"); crate::limits::MAX_PARENT_IDS + 1];
        assert_eq!(m.try_encode(), Err("parent ids above window"));
    }

    #[test]
    fn resolution_record_latest_tick() {
        let rr1 = ResolutionRecord::new(50, "m1", "v1", 1, "first");
        let rr2 = ResolutionRecord::new(200, "m2", "v2", 3, "second wins");
        let rr3 = ResolutionRecord::new(150, "m3", "v3", 2, "third");

        let encoded1 = rr1.encode();
        let encoded2 = rr2.encode();
        let encoded3 = rr3.encode();

        let chain: Vec<u8> = encoded1
            .into_iter()
            .chain(encoded2)
            .chain(encoded3)
            .collect();
        let (latest, all) = decode_resolution_chain(&chain);
        assert_eq!(latest, Some(200));
        assert_eq!(all.len(), 3);
    }

    #[test]
    fn resolution_record_storage_key() {
        let rr = ResolutionRecord::new(100, "mem_abc", "ver_xyz", 0, "test");
        let key = rr.storage_key("my_memory_id");
        assert_eq!(key, "sys/resolution/my_memory_id/0000000000000064"); // tick 100, hex fixo
    }

    #[test]
    fn resolution_record_chain_append_only() {
        // Simulate: new knowledge arrives for same key → append new record,
        // never overwrite existing.
        let rr1 = ResolutionRecord::new(1, "m1", "v1", 0, "initial");
        let rr2 = ResolutionRecord::new(2, "m2", "v2", 1, "updated");
        let rr3 = ResolutionRecord::new(3, "m3", "v3", 2, "latest");

        let encoded1 = rr1.encode();
        let encoded2 = rr2.encode();
        let encoded3 = rr3.encode();

        // Chain: all three exist, latest tick = 3
        // Concatenate all records into a single byte slice
        let chain: Vec<u8> = encoded1
            .into_iter()
            .chain(encoded2)
            .chain(encoded3)
            .collect();
        let (latest, all) = decode_resolution_chain(&chain);
        assert_eq!(latest, Some(3));
        assert_eq!(all.len(), 3);
        // All three records are preserved (append-only)
    }
}
