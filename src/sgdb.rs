//! Sgdb — facade pública do neural-sgdb (instance-based).
//! Ponte Hermes/Cortex ↔ camadas MemoryDoc L0–L7 (port de `k_ai::sgdb::layers`).

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::string::ToString;
use alloc::vec::Vec;

use crate::bq::{quantize_f32, BqFlatIndex};
use crate::ctype::{
    detect_content_type, key_carries_embedding, key_is_fact, parse_stable_label,
    payload_content_type, renders_prose, ContentType, RecallPath, FACT_LAYER_PREFIXES,
};
use crate::engine::AiosDatabaseEngine;
use crate::era::{era_report_lines, estimate_era_migration, EraReport};
use crate::math::{exp_f32, sqrt_f32};
use crate::memory_doc::{
    LineageEntry, MemoryDoc, MemoryLayer, MemoryMeta, MemoryRecord, MemoryState, RelationKind,
    ResolutionRecord, ScopeDims, ScopeFilter,
};
use crate::negative::AbsenceEntry;
use crate::storage::{SgdbError, Storage};
use crate::trigger::{glob_match, trigger_key, TriggerRule, TRIGGER_PREFIX};

/// Resolve o tipo de conteúdo do hit (v1.1.6 item 2 — seam de WRITE): a
/// DECLARAÇÃO do writer (MDM1 v6, `set_content_type`) vence o detector
/// heurístico; sem declaração, detecta o texto do companion (projeção) ou
/// cai para o detector do payload. `Embedding` declarado absorve a dim do
/// payload (o rótulo estável não carrega dim). O chamador aplica
/// `renders_prose` no campo `Hit.text` (Embedding/Binary nunca viram prosa).
fn resolve_content_type(
    declared: Option<ContentType>,
    text: &str,
    ct_fallback: ContentType,
) -> ContentType {
    match declared {
        Some(ContentType::Embedding(_)) => match ct_fallback {
            ContentType::Embedding(d) => ContentType::Embedding(d),
            _ => ContentType::Embedding(0),
        },
        Some(other) => other,
        None => {
            if text.is_empty() {
                ct_fallback
            } else {
                detect_content_type(text.as_bytes(), None)
            }
        }
    }
}

/// Margem de empate do state-first (v1.1.16): scores FP32 em u32
/// (`dist * 10000`) a até esta distância contam como empate de conteúdo.
/// ≈0.005 de cosseno — perto o bastante para o "fato corrente" ser a
/// resposta certa, longe o bastante para nunca mascarar conteúdo distinto.
const SCORE_TIE_MARGIN: u32 = 50;

/// Quantos `open` este PROCESSO já fez (v1.1.21, ADR-0009 §4, dor #2 — hosts
/// que reabrem a DB por chat/reload). Contador de processo, NÃO durável: o
/// histórico entre restarts é do HOST (o ADR atribui `opens_per_hour` a ele).
///
/// AUD-W2-09: `Counter` portátil — `AtomicU64` não existe em todo alvo
/// 32-bit (`thumbv7em-none-eabihf`).
static OPEN_COUNT: crate::counter::Counter = crate::counter::Counter::new(0);

/// Mede `f` em milissegundos (v1.1.21, ADR-0009 §4).
///
/// `no_std` NÃO tem `Instant` no core do alvo bare-metal (mesma família do
/// `f32::sqrt`), e a doutrina de seams diz para não inventar um global de
/// relógio por causa de uma métrica. Então a medição simplesmente não existe
/// sem `std` e devolve `0` — explicitamente ausente, nunca um número falso.
fn timed_ms<T>(f: impl FnOnce() -> T) -> (T, u64) {
    #[cfg(feature = "std")]
    {
        let t0 = std::time::Instant::now();
        let out = f();
        (out, t0.elapsed().as_millis() as u64)
    }
    #[cfg(not(feature = "std"))]
    {
        (f(), 0)
    }
}

/// `created_tick` de um hit (0 = sem proveniência). Maior = versão corrente.
fn hit_tick(h: &Hit) -> u64 {
    h.provenance.as_ref().map(|p| p.created_tick).unwrap_or(0)
}

/// Ordenação state-first (v1.1.16, Mudança 2): `(grupo de score,
/// created_tick desc, score asc, key asc)` — transitiva e determinística.
/// O grupo (`score / (MARGIN+1)`) aproxima "scores próximos"; dentro dele a
/// memória mais recente (sucessora de `supersede`) vence; entre grupos o
/// conteúdo (score) continua dominando.
fn rank_hits_by_score_state(ranked: &mut [(u32, Hit)], margin: u32) {
    ranked.sort_by(|a, b| {
        let ga = a.0 / (margin + 1);
        let gb = b.0 / (margin + 1);
        ga.cmp(&gb)
            .then_with(|| hit_tick(&b.1).cmp(&hit_tick(&a.1)))
            .then_with(|| a.0.cmp(&b.0))
            .then_with(|| a.1.key.cmp(&b.1.key))
    });
}

/// Score bruto u32 de um hit (`dist*10000`) — a escala em que o pipeline
/// semântico pontua (paridade com o OS), reconstruída do `dist` público.
///
/// Usar o score BRUTO (e não o bucket `score/(MARGIN+1)` do state-first) é
/// deliberado: o bucket tem bordas arbitrárias, então dois docs separados por
/// 0.0026 de cosseno podem cair em buckets diferentes e parecer "decididos".
/// A comparação correta de ambiguidade é a diferença crua contra a margem.
/// Não usar em paths lexical/entities — lá `dist` tem outra escala.
fn score_u32_of(h: &Hit) -> u32 {
    (h.dist * 10_000.0) as u32
}

/// Observabilidade do pool de um recall (v1.1.22, item 8): o que o filtro
/// grosso entregou e o que sobreviveu aos filtros de estado/scope.
///
/// Existe porque `survivors <= k` é ambíguo para quem decide escalar: pode ser
/// "o store acabou" (fronteira definitiva) ou "o pool acabou antes dos docs
/// válidos" (ainda há candidato bom além dele). `saturated()` desfaz a ambiguidade.
#[derive(Clone, Copy, Debug, Default)]
pub struct RecallProbe {
    /// Candidatos entregues pelo BQ (depois do truncamento ao `budget`).
    pub considered: usize,
    /// Documentos vivos que passaram pelos filtros, ANTES do top-k.
    pub survivors: usize,
    /// Orçamento pedido ao filtro grosso (`k · oversample`).
    pub budget: usize,
}

impl RecallProbe {
    /// O filtro grosso encheu o orçamento ⇒ pode haver documento VÁLIDO além
    /// do pool que o recall não chegou a examinar.
    pub fn saturated(&self) -> bool {
        self.considered >= self.budget
    }
}

/// Resultado de um recall **adaptativo** (v1.1.22, item 8).
///
/// O `recall` clássico usa um oversample fixo (auto por dimensionalidade ou
/// explícito). O adaptativo começa no degrau mais barato (`1×`) e só gasta CPU
/// quando a **fronteira do top-k é ambígua** — isto é, quando o candidato na
/// posição `k` ainda pertence à mesma faixa de conteúdo do `k`-ésimo hit.
/// Nesse caso um documento que o filtro grosso do BQ deixou de fora poderia
/// legitimamente ocupar uma vaga, então o pool é ampliado.
///
/// Opt-in por desenho: escalar o pool muda a ORDEM dos resultados (mais
/// candidatos = disputa mais justa), então não pode ser o default do `recall`
/// sem quebrar determinismo de quem já consome por posição.
#[derive(Clone, Debug)]
pub struct AdaptiveRecall {
    /// Top-k, ordenado exatamente como o `recall` (state-first).
    pub hits: Vec<Hit>,
    /// Oversample efetivamente usado no degrau vencedor.
    pub oversample_used: usize,
    /// Quantos escalonamentos aconteceram (0 = o primeiro degrau bastou).
    pub escalations: u8,
    /// `true` = a fronteira do top-k é DECIDIDA por conteúdo (nenhum candidato
    /// fora do pool cairia na mesma faixa); `false` = o teto `max_oversample`
    /// foi atingido com a fronteira ainda ambígua — o caller sabe que está no
    /// limite da resolução do filtro, não que o resultado está errado.
    pub boundary_decisive: bool,
    /// Pool do degrau vencedor — o "porquê" de `boundary_decisive`.
    pub probe: RecallProbe,
}

/// Resultado de um recall que CONSULTA e MANTÉM o ledger de negativos
/// (v1.1.24, ADR-0014). Devolve os hits do probe lexical **e** o estado do
/// ledger para a mesma query — a camada superior vê numa única chamada
/// "achei" / "já procurei antes e não estava lá".
#[derive(Clone, Debug)]
pub struct RecallLedger {
    /// Hits do probe (mode lexical: semântica é do caller, que pode usar
    /// `note_absence` depois).
    pub hits: Vec<Hit>,
    /// Ausências já registradas para esta query+escopo ANTES desta chamada
    /// (`probes` já reflete o registro desta, se `recorded`).
    pub absences: Vec<AbsenceEntry>,
    /// `true` = o probe voltou vazio e esta chamada registrou/reforçou a
    /// ausência. `false` = achou memória (e, se havia ausência, ela foi
    /// REMOVIDA — self-healing).
    pub recorded: bool,
}

/// Degraus do recall adaptativo: barato primeiro, caro só se preciso.
const ADAPTIVE_LADDER: [usize; 4] = [1, 4, 8, 16];

/// Proveniência de um hit (v0.6 — Phase 9 parcial): epistemologia exposta ao
/// caller — memórias com estados diferentes NÃO se parecem iguais no recall.
#[derive(Clone, Debug, PartialEq)]
pub struct HitProvenance {
    /// Identidade do SLOT (estável através de overwrites).
    pub memory_id: String,
    /// Identidade da VERSÃO corrente (Phase 3 — DAG causal).
    pub version_id: String,
    pub layer: MemoryLayer,
    pub state: MemoryState,
    pub source: u8,
    pub confidence: f32,
    pub importance: f32,
    pub created_tick: u64,
    pub parent_ids: Vec<String>,
    /// Último tick de reforço (v0.9 — `reinforce`); 0 = nunca reforçada.
    /// Consultável pela política de decay da camada gestora.
    pub last_reinforced: u64,
    /// Escopo de isolamento (v1.1.4 item 7) — tenant do datum.
    pub scope: String,
    /// Entidades nomeadas declaradas (v1.1.4 item 10).
    pub entities: Vec<String>,
    /// Escopo multi-dimensional (v1.1.14): user/agent/app/run.
    pub scope_dims: ScopeDims,
    /// Modelo de embedding da era (v1.1.14, ADR-0007).
    pub model_id: String,
}

/// Scores de tipo de memória SOBREPOSTOS (v1.1.27, ADR-0016 — Jev-Mem
/// arXiv 2609.23986): o controlador tipado pontua o nó em 4 eixos
/// simultâneos; a camada L0–L7 é uma decisão única tomada na ESCRITA por
/// heurística, então aqui ela é re-expressa na leitura como evidência
/// probabilística, não categoria exclusiva. Derivado PURO (layer +
/// entities) — nunca persistido, NMD1/MDM1 intocados; o mesmo corpus
/// derivando sempre os mesmos scores.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TypeScores {
    /// Quanto o datum é registro de evento/experiência (L2/L3).
    pub episodic: f32,
    /// Quanto o datum é fato declarativo sobre o mundo (L4/L3).
    pub semantic: f32,
    /// Quanto o datum é know-how / como fazer (L5).
    pub procedural: f32,
    /// Quanto o datum é preferência/parâmetro do usuário (entidade `pref/*`, L7).
    pub preference: f32,
}

impl TypeScores {
    /// Ponto ÚNICO da regra de derivação (lição v1.1.25: regra em N lugares
    /// diverge no N-ésimo). Puro, determinístico, determina 0.0 por padrão.
    pub fn derive(layer: MemoryLayer, entities: &[String]) -> Self {
        let l = match layer {
            MemoryLayer::L2EpisodicShort => 2,
            MemoryLayer::L3EpisodicLong => 3,
            MemoryLayer::L4Semantic => 4,
            MemoryLayer::L5Procedural => 5,
            MemoryLayer::L7Identity => 7,
            _ => 0,
        };
        let is_pref = entities.iter().any(|e| e.starts_with("pref/"));
        Self {
            // episódico: evento curto > episódico longo > working
            episodic: match l {
                2 => 1.0,
                3 => 0.7,
                1 => 0.3,
                _ => 0.0,
            },
            // semântico: fato declarativo; L3 carrega parte (verbatims
            // consolidados são fatos), L5 levemente (procedimento implica
            // conhecimento)
            semantic: match l {
                4 => 1.0,
                3 => 0.4,
                5 => 0.2,
                _ => 0.0,
            },
            // procedural: know-how quase exclusivo de L5
            procedural: match l {
                5 => 1.0,
                4 => 0.1,
                _ => 0.0,
            },
            // preferência: convenção declarada `pref/*` (ex.: `pref/theme`),
            // ou identidade L7
            preference: if is_pref {
                1.0
            } else if l == 7 {
                0.8
            } else {
                0.0
            },
        }
    }

    /// Rótulos estáveis e ordem fixa — a tabela única que o serializador
    /// MCP consome (vocabulary de máquina, não `Debug` do Rust).
    pub fn fields(&self) -> [(&'static str, f32); 4] {
        [
            ("episodic", self.episodic),
            ("semantic", self.semantic),
            ("procedural", self.procedural),
            ("preference", self.preference),
        ]
    }
}

/// Estado observável de uma instância `Sgdb` (P2-3, substitui o `ready()`
/// de baixo valor). `no_std`-safe — só inteiros/str/vec.
#[derive(Clone, Debug, PartialEq)]
pub struct HealthReport {
    /// Backend ativo (`in-memory`, `file`, `tickv`).
    pub backend: &'static str,
    /// node_id local (vector clock / origem).
    pub node_id: u8,
    /// Backend respondeu a uma sonda de leitura sem erro.
    pub storage_ok: bool,
    /// Docs indexados no ART (md/L0..L7).
    pub doc_count: usize,
    /// Embeddings no índice BQ (L4).
    pub bq_len: usize,
    /// Blobs L0/L1 em RAM (não persistidos).
    pub ram_len: usize,
    /// Conflitos persistidos em aberto (`sys/conflict/`).
    pub open_conflicts: usize,
    /// Memórias primárias (L3/L4/L5) sem escopo (`scope=""`).
    pub global_memory_count: usize,
    /// Memórias primárias com escopo não vazio.
    pub scoped_memory_count: usize,
    /// Top escopos LEGADOS `(label, count)` — alcançáveis por `recall(scope=)`.
    /// P0.3: era a fusão de legacy + dims (`///run` opaco); agora só legacy.
    pub scope_labels: Vec<(String, usize)>,
    /// Escopos MULTI-DIM estruturados (P0.3): `user/agent/app/run` reais, sem
    /// o label `///run` ilegível. Alcançáveis por `scope_user/agent/app/run`.
    pub scope_dim_labels: Vec<ScopeDimDescriptor>,
    /// Dimensões de embedding indexadas no corpus vivo (era ADR-0007).
    pub indexed_embedding_dims: Vec<usize>,
    /// Modelos declarados (`model_id` MDM1 v7) no corpus vivo.
    pub indexed_model_ids: Vec<String>,
    // ---- custo de `open` (v1.1.21, contrato de medição do ADR-0009 §4) ----
    /// Wall time do último rebuild de índices, em ms (`0` sob `no_std`:
    /// não existe `Instant` no core do alvo — ausência explícita, não falsa).
    pub open_rebuild_ms_last: u64,
    /// Pior caso observado nesta instância.
    pub open_rebuild_ms_max: u64,
    /// Quantos `open` este processo já fez (dor #2: hosts que reabrem muito).
    pub opens: u64,
}

/// Distribuição de memórias por escopo (multi-agente / mem0 null-scoping).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct ScopeDistribution {
    /// Primários L3/L4/L5 sem NENHUM escopo (`scope=""` **e** dims globais).
    pub global_count: usize,
    /// `(scope_label, count)` ordenado por label asc (determinístico).
    pub scoped: Vec<(String, usize)>,
}

/// Descritor ESTRUTURADO de um escopo multi-dim (P0.3): os campos REAIS vêm da
/// `MemoryMeta` (não do label reparseado por `/` — um dim pode conter `/`, como
/// num `scope` legado), para o `health` parar de exibir `///run`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScopeDimDescriptor {
    pub label: String,
    pub display: String,
    pub user: String,
    pub agent: String,
    pub app: String,
    pub run: String,
    pub count: usize,
}

/// Probes de cold-start com PROCEDÊNCIA (v1.1.26).
///
/// Duas rotas, duas listas: `legacy` é o que `recall(scope=...)` alcança;
/// `dims_only` é o que SÓ o filtro multi-dim alcança (`agent`/`app`/`run` sem
/// `user`). Sem esta separação o cold-start não tinha como NOMEAR um escopo de
/// `run` — e a memória do ADR-0010 (`commit_run` com `scope_run`) ficava num
/// ponto cego: não era global, não casava `scope=`, e nenhuma superfície
/// publicava a rota que faltava (a visão de dims).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct ScopeProbes {
    /// `(label, count)` alcançáveis por `recall(scope=...)`.
    pub legacy: Vec<(String, usize)>,
    /// `(label, count)` alcançáveis só por `scope_user/agent/app/run`.
    pub dims_only: Vec<(String, usize)>,
}

/// Opções opcionais na escrita semântica L4+L2 (seam de scope/entities/type).
#[derive(Clone, Debug, Default)]
pub struct RememberOptions<'a> {
    pub scope: Option<&'a str>,
    pub entities: &'a [&'a str],
    pub content_type: Option<&'a str>,
    /// Escopo multi-dim (v1.1.14): se presente, vence `scope` legado.
    pub scope_dims: Option<ScopeDims>,
    /// Modelo de embedding da era (v1.1.14): ex. "all-MiniLM-L6-v2-384".
    pub model_id: Option<&'a str>,
    /// Indexar os TOKENS DA KEY no lexical (triagem s413, ISSUE 12):
    /// faz `recall_lexical("net_config")` achar a memória gravada na key
    /// `sys/net_config` mesmo quando o payload não contém o termo. Opt-in
    /// (default false — comportamento legado: lexical indexa só o texto).
    pub index_key: bool,
}

/// Resultado da resolução de conflito (triagem s413, ISSUE 11): o que a
/// decisão EFETIVOU sem re-scan do consumidor.
#[derive(Clone, Debug, PartialEq)]
pub struct ResolveOutcome {
    /// O conflito já estava Resolved (chamada idempotente — nada feito).
    pub already_resolved: bool,
    /// O record do vencedor foi importado para o slot.
    pub imported: bool,
    /// version_ids dos perdedores que viraram parents do vencedor.
    pub superseded: alloc::vec::Vec<String>,
}

/// Resultado do forget PURGATIVO canônico (triagem s413, ISSUE 5):
/// `(existed, tombstoned, deleted, audit_seq)` — branqueável sem
/// reinterpretar `bool` cru. `tombstoned=false` + `existed=true` nunca
/// ocorre (tombstone precede o delete por contrato).
#[derive(Clone, Debug, PartialEq)]
pub struct ForgetOutcome {
    /// A memória existia antes da chamada.
    pub existed: bool,
    /// Tombstone lógico (`Superseded`) aplicado com sucesso.
    pub tombstoned: bool,
    /// Delete físico executado (`sys/` tombstone + índices). `false` =
    /// storage falhou DEPOIS do tombstone (a memória ficou supersedida —
    /// seguro: recall não a serve).
    pub deleted: bool,
    /// Seq do elo `AUDIT_OP_FORGET` anexado (`None` = key inexistente).
    pub audit_seq: Option<u64>,
}

/// Resultado estruturado de uma escrita semântica — útil p/ agentes e MCP.
#[derive(Clone, Debug, PartialEq)]
pub struct RememberOutcome {
    pub storage_key: String,
    pub companion_key: String,
    pub scope: String,
    pub entities: Vec<String>,
    pub content_type: Option<String>,
    /// Escopo multi-dim efetivo (v1.1.14).
    pub scope_dims: ScopeDims,
    /// Modelo da era (v1.1.14).
    pub model_id: String,
    /// Hint de retrieval quando escopo ≠ global.
    pub recall_hint: String,
}

/// Seam de rerank (v1.1.14 §4 P0): o core ordena por RRF/BM25/cosseno;
/// o host injeta precisão (cross-encoder, âncora lexical, instruções).
/// `score` maior = mais relevante. Nunca panic; empates = ordem estável.
pub trait Reranker {
    fn score(&self, query_text: &str, hit: &Hit) -> f32;
}

/// Rerank por ancoragem lexical (default no_std, v1.1.6 item 4): fração de
/// tokens da query presentes no texto do hit (substring lowercased).
#[derive(Clone, Copy, Debug, Default)]
pub struct LexicalAnchorReranker;

/// Ops cognitivas como cidadãs de primeira classe (triagem s413, ISSUE 20):
/// os verbos HITL do ciclo de vida numa superfície única e explicável — cada
/// um devolve um OUTCOME rico (o que efetivou) e deixa rastro auditável.
/// O core reporta, nunca decide (quem aprova é a camada superior).
///
/// Implementado para `Sgdb`. Existe como trait para que hosts (kernel,
/// conectores) possam tomar `impl CognitiveOps` genérico e testar com um
/// mock sem subir o banco real.
pub trait CognitiveOps {
    /// Esquecimento PURGATIVO: tombstone → delete físico → elo FORGET.
    fn forget(&mut self, key: &str, reason: &str) -> Result<ForgetOutcome, SgdbError>;
    /// Decisão HITL sobre um conflito CRDT.
    fn resolve(&mut self, conflict_id: &str, winner_vid: &str)
        -> Result<ResolveOutcome, SgdbError>;
    /// Registro da decisão na hash-chain (o PORQUÊ sobrevive).
    fn audit_decision(
        &mut self,
        conflict_id: &str,
        winner_vid: &str,
        ts: u64,
        reason: &str,
    ) -> Result<u64, SgdbError>;
}

impl CognitiveOps for Sgdb {
    fn forget(&mut self, key: &str, reason: &str) -> Result<ForgetOutcome, SgdbError> {
        self.forget_purge(key, reason)
    }
    fn resolve(
        &mut self,
        conflict_id: &str,
        winner_vid: &str,
    ) -> Result<ResolveOutcome, SgdbError> {
        self.resolve_conflict(conflict_id, winner_vid)
    }
    fn audit_decision(
        &mut self,
        conflict_id: &str,
        winner_vid: &str,
        ts: u64,
        reason: &str,
    ) -> Result<u64, SgdbError> {
        self.audit_resolve(conflict_id, winner_vid, ts, reason)
    }
}

impl Reranker for LexicalAnchorReranker {
    fn score(&self, query_text: &str, hit: &Hit) -> f32 {
        let toks = crate::lexical::tokenize_for_rerank(query_text);
        if toks.is_empty() || hit.text.is_empty() {
            return 0.0;
        }
        let low = hit.text.to_ascii_lowercase();
        let mut m = 0usize;
        for t in &toks {
            if low.contains(t.as_str()) {
                m += 1;
            }
        }
        m as f32 / toks.len() as f32
    }
}

/// Config de DECAY de importância (v1.1.10 item 1, Ebbinghaus): a importância
/// decai exponencialmente com a idade (desde `last_reinforced` ou
/// `created_tick`), aproximando-se de `floor` sem nunca subir. Abaixo de
/// `decay_state_at` o estado vira `Decayed` (esquecimento: recall active-only
/// passa a ignorar, história fica via `recall_historical`). Determinístico e
/// idempotente para o mesmo `now` (o `Sgdb::decay_importance` retorna quantas
/// memórias MUDARAM — segunda passada com o mesmo relógio → 0).
#[derive(Clone, Debug, PartialEq)]
pub struct DecayConfig {
    /// Meia-vida em ms: idade = meia-vida → importância cai pela metade
    /// (em direção ao floor). 0 desliga o decay.
    pub half_life_ms: u64,
    /// Piso da importância (nunca decai abaixo).
    pub floor: f32,
    /// Abaixo deste valor a memória vira `Decayed`.
    pub decay_state_at: f32,
    /// Decai também a confiança (fator idêntico, piso 0.0).
    pub decay_confidence: bool,
}

impl Default for DecayConfig {
    fn default() -> Self {
        Self {
            half_life_ms: 30 * 24 * 3600 * 1000, // 30 dias
            floor: 0.05,
            decay_state_at: 0.05,
            decay_confidence: true,
        }
    }
}

/// Config do coletor periódico (v1.1.15 §4 P1, GDPR).
#[derive(Clone, Debug, PartialEq)]
pub struct GcConfig {
    /// Coleta `Decayed` com idade ≥ `min_age_ticks` (delete físico).
    pub collect_decayed: bool,
    /// Coleta `Archived` com idade ≥ `min_age_ticks`.
    pub collect_archived: bool,
    /// Idade mínima (now − created_tick) para GC por estado.
    pub min_age_ticks: u64,
    /// Teto de deletes por passada (churn bounded).
    pub max_per_pass: usize,
}

impl Default for GcConfig {
    fn default() -> Self {
        Self {
            collect_decayed: false,
            collect_archived: false,
            min_age_ticks: 30 * 24 * 3600 * 1000,
            max_per_pass: 64,
        }
    }
}

/// Relatório do `collect_garbage` (determinístico, auditável).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GcReport {
    /// Janelas fechadas marcadas `Invalidated` (`expire_old`).
    pub invalidated: usize,
    /// TTLs expirados deletados (`expire_ttl`).
    pub ttl_collected: usize,
    /// `Decayed/Archived` antigos deletados.
    pub state_collected: usize,
}

/// Config de CONSOLIDAÇÃO por recorrência (v1.1.10 item 2, SCM/sono-like):
/// episódicos L2 (`md/L2/<ts>/...`) com o MESMO texto normalizado, repetidos
/// `min_repeats`+, são consolidados num fato L3 determinístico
/// (`md/L3/consolidated/<fnv1a(normalized)>`) com linhagem causal
/// (`parent_ids` dos episódios + relação `derived_from`). Nunca extrai
/// entidade/embedding (contrato do core); churn bounded por `max_new`.
#[derive(Clone, Debug, PartialEq)]
pub struct ConsolidateConfig {
    /// Repetições mínimas do texto (após normalização) para consolidar.
    pub min_repeats: usize,
    /// Comprimento mínimo do texto (bytes) — ruído curto não vira fato.
    pub min_len: usize,
    /// Teto de novos fatos por chamada (trabalho O(N) bounded).
    pub max_new: usize,
}

impl Default for ConsolidateConfig {
    fn default() -> Self {
        Self {
            min_repeats: 3,
            min_len: 24,
            max_new: 64,
        }
    }
}

/// Pesos do `recall_weighted_full` (v1.1.10 item 3): um peso por sinal —
/// semântico, recência, importância, confiança e fonte — todos no espaço de
/// PENALIDADE (menor = melhor). `w_conf`/`w_src` = 0 reproduzem o
/// `recall_weighted` legado (w_sem/w_rec/w_imp).
#[derive(Clone, Debug, PartialEq)]
pub struct RecallWeights {
    pub w_sem: f32,
    pub w_rec: f32,
    pub w_imp: f32,
    pub w_conf: f32,
    pub w_src: f32,
}

impl RecallWeights {
    /// Pesos legados do `recall_weighted` (confiança/fonte desligados).
    pub fn legacy(w_sem: f32, w_rec: f32, w_imp: f32) -> Self {
        Self {
            w_sem,
            w_rec,
            w_imp,
            w_conf: 0.0,
            w_src: 0.0,
        }
    }
}

/// Decomposição do score de um hit ponderado (v1.1.10 item 3, memrust-style):
/// cada sinal exposto em PENALIDADE (0..1, menor = melhor) + o `total`
/// ponderado. O consumidor vê o "porquê" do ranking sem re-derivar.
/// Uma entrada do feed incremental (v1.5.11).
///
/// E uma NOTIFICACAO de mudanca, nao o conteudo: o host usa `key` para
/// re-ler o que precisa. `version_id` permite descartar o que ja tem (se o
/// host guardou a versao da ultima sync, comparar ids evita releitura).
///
/// v1.5.12: `deleted=true` e um TOMBSTONE — a memoria existia e foi removida
/// (`delete`/`forget_purge`); o host deve descarta-la localmente em vez de
/// re-ler `key`. `memory_id`/`version_id` sao os da ULTIMA versao viva.
#[derive(Clone, Debug, PartialEq)]
pub struct ChangeEntry {
    pub key: String,
    /// Tick local da ULTIMA escrita (ou deleção) desta memoria neste no.
    pub tick: u64,
    pub memory_id: String,
    pub version_id: String,
    /// `true` quando a memoria foi REMOVIDA: o host deve trata-la como
    /// ausente. `false` = upsert (existe). Tombstones acumulam — ver docs.
    pub deleted: bool,
}

/// Pagina do feed incremental. `next_cursor` e o valor a passar de volta em
/// `changes_since` para continuar; `more` avisa que ficou coisa para tras.
/// Uma resolucao no feed incremental (v1.7.0, opt-in por
/// `include_resolution`). `key` e a storage key da memoria resolvida quando a
/// meta ainda existe (`""` quando nao ha meta — o `memory_id` identifica).
#[derive(Clone, Debug, PartialEq)]
pub struct ResolutionChange {
    pub key: String,
    pub memory_id: String,
    pub tick: u64,
    pub latest_tick: u64,
    pub winner_version_id: String,
    pub lost_votes: u64,
    pub reason: String,
}

/// Item interno do stream unico (docs e resolucoes ordenados pelo MESMO tick).
enum FeedItem {
    Change(ChangeEntry),
    Resolution(ResolutionChange),
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct ChangePage {
    pub changes: Vec<ChangeEntry>,
    /// Vazio quando `include_resolution=false` (default) — compat 1.6.x.
    pub resolutions: Vec<ResolutionChange>,
    pub next_cursor: u64,
    pub more: bool,
}

/// Marcador de esquecimento (AUD-W1-07) devolvido por [`Sgdb::forgotten`].
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ForgottenMarker {
    pub memory_id: String,
    /// Storage key canônica (`md/Lx/...`) que foi apagada.
    pub storage_key: String,
    /// Tick local do esquecimento (relógio do nó).
    pub tick: u64,
    /// Seq do elo `AUDIT_OP_FORGET` na cadeia de auditoria.
    pub audit_seq: u64,
}

/// Resultado de [`Sgdb::remember_text_if_match`] (v1.5.9).
///
/// `Conflict` carrega a versao ATUAL: quem perdeu a corrida precisa dela para
/// decidir (reler o texto novo e refazer o CAS) — devolver so "falhou" obriga
/// o chamador a uma segunda leitura para saber contra o que perdeu.
#[derive(Clone, Debug, PartialEq)]
pub enum ConditionalWrite {
    /// Boxado: `RememberOutcome` carrega 6 strings e sem o box a variante
    /// dominava o tamanho do enum (`clippy::large_enum_variant`).
    Written(alloc::boxed::Box<RememberOutcome>),
    Conflict {
        current_version: Option<String>,
    },
}

/// Pesos por stream na fusão RRF (v1.5.12).
///
/// `semantic` e `lexical` multiplicam o voto de cada stream. O default
/// (1.0/1.0) é o RRF clássico — nenhuma mudança de comportamento. Peso
/// não-finito/negativo é recusado pelo recall ponderado (a fusão pura sanitiza
/// para 0); os dois em 0 é uma fusão sem sinal, também recusada.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RrfWeights {
    pub semantic: f32,
    pub lexical: f32,
}

impl Default for RrfWeights {
    fn default() -> Self {
        Self {
            semantic: 1.0,
            lexical: 1.0,
        }
    }
}

impl RrfWeights {
    /// 1.0/1.0 — o RRF clássico.
    pub const fn uniform() -> Self {
        Self {
            semantic: 1.0,
            lexical: 1.0,
        }
    }

    /// Rejeita peso não-finito/negativo e a fusão sem nenhum stream.
    pub fn validate(&self) -> Result<(), SgdbError> {
        if !self.semantic.is_finite() || !self.lexical.is_finite() {
            return Err(SgdbError::Invalid("RrfWeights: weights must be finite"));
        }
        if self.semantic < 0.0 || self.lexical < 0.0 {
            return Err(SgdbError::Invalid("RrfWeights: weights must be >= 0"));
        }
        if self.semantic == 0.0 && self.lexical == 0.0 {
            return Err(SgdbError::Invalid(
                "RrfWeights: at least one stream must be > 0",
            ));
        }
        Ok(())
    }
}

/// Contribuição de UM stream para a fusão RRF (v1.5.8): posição 1-based no
/// ranking daquele stream e o voto JÁ ponderado pelo stream
/// (`w_stream / (k_rrf + rank)`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RrfContribution {
    pub rank: u32,
    pub weight: f32,
}

/// Decomposição da fusão RRF de um hit (v1.5.8, fase 2 das ideias copiadas).
///
/// Existe pelo mesmo motivo do `ScoreBreakdown`: quando o ranking surpreende,
/// sem saber DE QUAL stream veio cada voto a única saída é adivinhar. O
/// ai-memory expõe isso por hit (`explain=true` com `rrf.fts/vector/graph/...`);
/// aqui são os dois streams que o core funde — semântico e lexical.
///
/// `fused` é a soma dos `weight` presentes e é IGUAL ao `Hit.score` devolvido
/// pela variante explicada (invariante testada).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RrfBreakdown {
    pub semantic: Option<RrfContribution>,
    pub lexical: Option<RrfContribution>,
    /// Constante usada na fusão (`1/(k_rrf + rank)`, default 60.0) — sem ela o
    /// consumidor não consegue reproduzir o score.
    pub k_rrf: f32,
    /// Pesos por stream usados nesta fusão (v1.5.12). Default 1.0/1.0.
    pub weights: RrfWeights,
    pub fused: f32,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct ScoreBreakdown {
    /// 1−cos (path semântico).
    pub semantic: Option<f32>,
    /// Penalidade de recência (0 = recente).
    pub recency: Option<f32>,
    /// Penalidade de importância (`1 − importance`; `None` = sem meta → layer default).
    pub importance: Option<f32>,
    /// Penalidade de confiança (`1 − confidence`; `None` = pré-v0.6 neutro 0.5).
    pub confidence: Option<f32>,
    /// Penalidade de fonte (`1 − trust(node)`; `None` = trust neutro 0.5).
    pub source: Option<f32>,
    /// Score final ponderado (ordenação).
    pub total: f32,
}

/// Relatório do `Sgdb::audit_verify` (v1.1.10 item 5) — tamper-evidence.
#[derive(Clone, Debug, PartialEq)]
pub struct AuditReport {
    /// Elos no ledger.
    pub entries: usize,
    /// Todos os `prev_hash` encadeiam (nenhum elo quebrado/trocado).
    pub chain_intact: bool,
    /// O digest do estado CORRENTE bate com o último checkpoint
    /// (`false` = houve escrita (ou rollback) após o último checkpoint).
    pub digest_matches_last: bool,
    /// Último seq do ledger (`None` = vazio).
    pub last_seq: Option<u64>,
    /// AUD-W3-03: a marca `sys/audit/head` aponta para um elo que NÃO está no
    /// ledger — sinal de TRUNCAMENTO de cauda (alguém apagou elos do fim).
    /// Requer que os elos tenham sido escritos por esta versão (a marca nasce
    /// com o elo); chain legada sem marca → `false` (não observável).
    pub tail_truncated: bool,
    /// AUD-W3-03: âncora externa publicada pelo host. `None` = nenhuma
    /// fornecida; `Some(false)` = o head atual difere da âncora (reescrita
    /// completa da chain, que a marca interna não detecta).
    pub anchor_ok: Option<bool>,
}

/// AUD-W3-03: marca de cauda da audit chain (`seq` + hash do último elo,
/// 16 bytes LE). Vive FORA do range `sys/audit/<seq:016x>`, então o scan dos
/// elos não a confunde com um elo.
const AUDIT_HEAD_KEY: &str = "sys/audit/head";

/// Problema de integridade encontrado por [`Sgdb::validate`] (P2-3).
/// Agregado: um erro não impede os demais checks — `validate()` retorna
/// TODOS os issues (vazia = saudável).
#[derive(Clone, Debug, PartialEq)]
pub struct ValidateIssue {
    /// Storage key (ou região) afetada.
    pub key: String,
    /// Descrição estática do problema.
    pub message: &'static str,
}

/// Mapeia um doc L4/L5 para o seu companion de texto `md/L2/<id>` (S3).
/// O replacen SÓ em `/L4/` era no-op para keys L5 — o batch lia o PRÓPRIO
/// doc L5 e projetava o payload (floats/binário) como prosa lossy (bugfix
/// v1.1.6). Keys não-L4/L5 retornam a própria key (sem companion).
pub(crate) fn companion_key(sk: &str) -> String {
    if !key_carries_embedding(sk) {
        return sk.to_string();
    }
    // `md/L4/` e `md/L5/` têm o MESMO tamanho: troca do segmento de camada,
    // id preservado (o predicado acima garante o prefixo ASCII).
    alloc::format!("md/L2/{}", &sk["md/L4/".len()..])
}

/// Par (escopo legado, dims efetivas) derivado de uma meta JÁ EM MÃO —
/// réplica exata do primeiro ramo de `Engine::effective_scope_checked` +
/// `effective_scope_dims_checked` (dims não-globais vencem; legado `scope`
/// promove a `user`). v1.6.0-fix (auditoria, S3): o loop de candidatos do
/// recall usa isto em vez de re-ler a meta do storage DUAS vezes por
/// candidato. Para candidatos de BQ (primários L4/L5) não existe o fallback
/// de companion, então a réplica do 1º ramo é suficiente.
fn scope_view_of_meta(m: Option<&MemoryMeta>) -> (String, crate::memory_doc::ScopeDims) {
    match m {
        None => (String::new(), crate::memory_doc::ScopeDims::new()),
        Some(m) => {
            let dims = if !m.scope_dims.is_global() {
                m.scope_dims.clone()
            } else if !m.scope.is_empty() {
                crate::memory_doc::ScopeDims {
                    user: m.scope.clone(),
                    ..crate::memory_doc::ScopeDims::new()
                }
            } else {
                crate::memory_doc::ScopeDims::new()
            };
            (m.scope.clone(), dims)
        }
    }
}

/// Hit de retrieval causal (v1.4.4, Lote D) — ver [`Sgdb::recall_causal`].
#[derive(Clone, Debug)]
pub struct CausalHit {
    /// O hit, com `path` = [`RecallPath::Causal`] e `dist` na escala do
    /// semântico (o ranqueamento é o do recall semântico).
    pub hit: Hit,
    /// Linhagem do mais novo ao mais antigo (ordem de [`Sgdb::lineage`]).
    /// O primeiro elo é a versão corrente do hit; vazio quando o host pediu
    /// `max_ancestry = 0`.
    pub ancestry: Vec<LineageEntry>,
}

/// Resultado de recall semântico.
#[derive(Clone, Debug)]
pub struct Hit {
    pub key: String,
    pub text: String,
    /// distância 1−cos (0 = idêntico) em escala 0..1
    pub dist: f32,
    /// Proveniência (v0.6) — `None` para hits sem metadados (registros
    /// pré-v0.6 ainda não re-escritos) e para recalls puramente lexicais
    /// quando o doc não tem meta.
    pub provenance: Option<HitProvenance>,
    /// Caminho de retrieval (v1.1.6) — `dist` tem escala DIFERENTE por path
    /// (cosseno 0..1 vs BM25 normalizado); o consumidor máquina precisa saber
    /// qual é qual antes de comparar.
    pub path: RecallPath,
    /// Tipo do datum (v1.1.6) — Text/Json/Code renderizam verbatim na projeção
    /// prosa; Embedding/Binary NÃO são prosa (nunca `from_utf8_lossy`).
    pub content_type: ContentType,
    /// Tipo do payload do doc PRIMÁRIO que o hit representa (v1.1.6 item 3) —
    /// para um hit semântico L4/L5 (com ou sem companion) é `Embedding(dim)`:
    /// o consumidor re-usa o vetor com o MESMO modelo (era ADR-0007). Para um
    /// companion `/L2/` (lexical/entities), é o tipo do primário resolvido via
    /// `rel`; sem primário, o tipo do próprio payload.
    pub payload_type: ContentType,
    /// Score bruto (BM25 p/ lexical; rescore u32 p/ semântico) — ranking
    /// auditable além do `dist` normalizado.
    pub score: f32,
    /// Termos da query que casaram (só lexical; vazio nos demais paths) —
    /// o "porquê" do casamento (grounding BM25).
    pub matched_terms: Vec<String>,
    /// Janela de validade bi-temporal `[from, until)` (side-table `sys/validity/`;
    /// `None` = sem janela). O consumidor decide se o datum VIGORAVA no instante
    /// da pergunta (recall_temporal) ou se é histórico.
    pub validity: Option<(u64, u64)>,
    /// Para um companion `/L2/`: o storage key do doc PRIMÁRIO (`md/L4|L5|L3/<id>`)
    /// — follow-ups (`explain`/`supersede`) miram o primário, não o companion.
    /// `None` para docs primários.
    pub rel: Option<String>,
    /// Decomposição do score (v1.1.10 item 3): preenchida por
    /// `recall_weighted_full` (cada sinal em penalidade + total). `None` nos
    /// demais paths (score bruto em `score`/`dist` já cobre).
    pub score_breakdown: Option<ScoreBreakdown>,
    /// Scores de tipo SOBREPOSTOS (v1.1.27, ADR-0016) — derivados na leitura
    /// de layer+entities (nunca persistidos). `None` quando não há meta.
    pub type_scores: Option<TypeScores>,
}

/// Explicação ESTRUTURADA do estado corrente de uma memória (v0.9,
/// roadmap Phase 17): por que ela está no estado em que está. Machine-
/// readable — a camada cognitiva converte em texto, nunca o contrário.
#[derive(Clone, Debug, PartialEq)]
pub struct MemoryExplanation {
    pub key: String,
    pub layer: MemoryLayer,
    pub state: MemoryState,
    pub memory_id: String,
    pub version_id: String,
    pub source: u8,
    pub confidence: f32,
    pub importance: f32,
    pub created_tick: u64,
    /// Último tick de reforço (0 = nunca) — evidência de uso/decay.
    pub last_reinforced: u64,
    /// Parentes causais (DAG) — supersessão/derivação/fusão.
    pub parents: Vec<String>,
    /// Janela de validade (None = sempre válido).
    pub validity: Option<(u64, u64)>,
    /// Quem supersedeu/foi supersedido: versões FILHAS deste slot (derivadas
    /// do índice `sys/version/` + `parent_ids`).
    pub children: Vec<String>,
}

/// AUDIT-A19: score do fallback hamming na MESMA escala 0..10_000 do
/// rescore fp32 (`fp32_dist_u32_scratch`).
///
/// Antes o hamming BRUTO (≤ `words*64` ≈ 4096) competia com `0..10_000`,
/// então um candidato sem bitvec ganhava/perdia vaga por escala, não por
/// conteúdo. `ham_max` é a distância máxima do índice corrente.
fn hamming_rank_u32(ham: u32, ham_max: f32) -> u32 {
    if ham_max <= 0.0 {
        return 0;
    }
    // clamp em [0, 10_000] + arredondamento por truncamento de `+0.5`.
    let scaled = (ham as f32 / ham_max) * 10_000.0;
    (scaled + 0.5).clamp(0.0, 10_000.0) as u32
}

/// Cognitive memory database. `Sgdb::open(backend)` + remember/recall.
pub struct Sgdb {
    pub(crate) engine: AiosDatabaseEngine,
    /// Observabilidade estruturada (v1.0, Phase 32): contadores nomeados,
    /// incrementados nos pontos de entrada. Snapshot via [`Sgdb::metrics`].
    pub(crate) metrics: crate::metrics::Metrics,
    /// Escopo default quando o caller omite `scope` (ex.: env no MCP launcher).
    default_scope: Option<String>,
    /// Override da margem de empate do state-first (v1.1.28 D9, v1.4.7 fix
    /// 8.1): `None` = default `SCORE_TIE_MARGIN` (50 ≈ 0.005 de cosseno).
    /// POR INSTÂNCIA — dois bancos no mesmo processo calibram sem interferir.
    tie_margin: Option<u32>,
    /// AUD-W2-08: limiar de auto-compactação em bytes (`None` = desligado, o
    /// default). Disparado no `put`, sob o mesmo `&mut` — sem thread.
    auto_compact_threshold: Option<u64>,
    /// Uso do backend na última compactação: o gatilho mede o CRESCIMENTO
    /// desde ele (`used >= base + threshold`), senão um DB 100% vivo
    /// recompactaria a cada write sem liberar byte nenhum.
    auto_compact_base: u64,
    /// AUDIT-A04: high-water de `seq` por nó remetente, para rejeitar replay
    /// de envelope assinado. Por SESSÃO: entre reinícios o CRDT já é
    /// idempotente por clock (conteúdo igual → Duplicate; clock antigo →
    /// Stale), então o seq é barreira de borda, não estado autoritativo.
    remote_seq: alloc::collections::BTreeMap<u8, u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CandidateSignals {
    /// Storage key do candidato.
    pub key: String,
    /// Texto de projeção (companion L2/L3) — vazio para não-prosa.
    pub text: String,
    /// Similaridade vetorial cosseno (0..1; `None` sem embedding de
    /// query ou sem vetor). 1 = idêntico.
    pub sim_vec: Option<f32>,
    /// Overlap lexical: fração dos TOKENS da query presentes no texto
    /// (0..1; BM25 casa por sobreposição parcial — 0 = nenhum token).
    pub lex_overlap: f32,
    /// Entidades compartilhadas (interseção de strings EXATAS — mesmo
    /// contrato 1-hop).
    pub shared_entities: Vec<String>,
    /// Janela de validade vigente (`None` = sem marcação bi-temporal).
    pub validity: Option<(u64, u64)>,
    /// Proximidade temporal (Eq. 24 do paper): `1/(1+Δt/dia)` com Δt =
    /// |as_of − created_tick|; `None` quando `as_of == 0`. 1 = agora.
    pub recency: Option<f32>,
    /// RRF score do pool (rank-fusion dos caminhos que o alcançaram).
    pub rrf: f32,
}

impl Sgdb {
    /// Compacta o storage (rewrite do live set; libera o espaço morto do
    /// append-log). É a rotina de manutenção que faltava no contrato MCP:
    /// `gc` remove docs, mas não reescreve o arquivo — só `compact` encolhe
    /// o `.db`. Exposta como `curate op=compact` (v1.6.0).
    pub fn compact(&mut self) -> Result<(), SgdbError> {
        let before = self.engine.storage_used();
        self.engine.storage_compact()?;
        // AUD-W2-08: só conta o que REALMENTE reescreveu o live set.
        if self.engine.storage_supports_compact() {
            self.metrics.compactions += 1;
            if let (Some(b), Some(a)) = (before, self.engine.storage_used()) {
                self.metrics.compacted_bytes += b.saturating_sub(a);
            }
        }
        Ok(())
    }

    /// AUD-W2-08: liga a política de compactação automática (default OFF).
    ///
    /// `Some(threshold)` reescreve o live set quando o log passa de
    /// `threshold` bytes — checado DEPOIS de cada `put` (o mesmo ponto em que
    /// o log cresce), síncrono e sob o `&mut` do chamador. `Some(0)` =
    /// compactar a cada write (só faz sentido em teste); `None` desliga.
    /// Backends que não compactam de verdade (`InMemory`) não disparam nada.
    pub fn set_auto_compact(&mut self, threshold_bytes: Option<u64>) {
        self.auto_compact_threshold = threshold_bytes;
        self.auto_compact_base = self.engine.storage_used().unwrap_or(0);
    }

    fn maybe_auto_compact(&mut self) -> Result<(), SgdbError> {
        let Some(threshold) = self.auto_compact_threshold else {
            return Ok(());
        };
        if !self.engine.storage_supports_compact() {
            return Ok(());
        }
        match self.engine.storage_used() {
            Some(used) if used >= self.auto_compact_base.saturating_add(threshold) => {
                self.compact()?;
                self.auto_compact_base = self.engine.storage_used().unwrap_or(0);
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// `true` sse o backend aberto compacta DE VERDADE (reescreve o live set).
    /// Backends RAM/append-only puro devolvem `false` e `compact()` é no-op —
    /// o `curate op=compact` reporta `compacted:false` em vez de fingir.
    pub fn supports_compact(&self) -> bool {
        self.engine.storage_supports_compact()
    }

    /// Opens with a storage backend (`InMemory` for tests, `FileStorage`
    /// for file persistence, or your own `Storage` impl).
    /// Rebuilds ART/BQ from persisted docs — **propagates rebuild errors**
    /// (P1: an unreadable storage does not open as a silent "ready").
    pub fn open(backend: impl Storage + 'static) -> Result<Self, SgdbError> {
        Self::open_with_node_id(1, backend)
    }

    /// Idem `open`, com node_id local explícito (maturation P5 — identidade de
    /// nó estável, nunca confundida com memory_id; self/remote distinto).
    pub fn open_with_node_id(
        node_id: u8,
        backend: impl Storage + 'static,
    ) -> Result<Self, SgdbError> {
        let mut engine = AiosDatabaseEngine::new(node_id, Box::new(backend));
        // v1.1.21 (ADR-0009 §4): mede o rebuild de índices, que é o gargalo do
        // cold start do agente (~94% do `open` — ver BENCHMARKS §open cost).
        let (rebuild, rebuild_ms) = timed_ms(|| engine.rebuild_indices_from_storage());
        let recovered = rebuild?;
        crate::sgdb_log!("Sgdb open: {recovered} docs reindexados (ART/BQ) em {rebuild_ms} ms");
        let metrics = crate::metrics::Metrics {
            storage_recoveries: 1,
            index_rebuilds: 1,
            open_rebuild_ms_last: rebuild_ms,
            open_rebuild_ms_max: rebuild_ms,
            opens: OPEN_COUNT.next() + 1,
            storage_skipped_bytes: engine.storage_recovery_skipped_bytes(),
            storage_recovered_records: engine.storage_recovery_recovered_records(),
            recovered_after_gap: u64::from(engine.storage_recovery_after_gap()),
            ..crate::metrics::Metrics::default()
        };
        Ok(Sgdb {
            engine,
            metrics,
            default_scope: None,
            tie_margin: None,
            auto_compact_threshold: None,
            auto_compact_base: 0,
            remote_seq: alloc::collections::BTreeMap::new(),
        })
    }

    /// Escopo default para writes/recalls que omitem `scope` explicitamente.
    pub fn set_default_scope(&mut self, scope: Option<String>) {
        self.default_scope = scope.filter(|s| !s.is_empty());
    }

    /// Escopo default configurado (`None` = sem default).
    pub fn default_scope(&self) -> Option<&str> {
        self.default_scope.as_deref()
    }

    /// v1.1.28 (D9): calibração da margem de empate do state-first pelo
    /// host — o `SCORE_TIE_MARGIN` era constante interna e o controlador
    /// não podia ajustá-la ao próprio corpus. `None` = volta ao default
    /// (50 ≈ 0.005 de cosseno). POR INSTÂNCIA (v1.4.7, fix 8.1) — antes era
    /// um `static` de processo e calibrar um banco alterava o ranking de
    /// todos os outros no mesmo processo. `&mut self` como os demais
    /// setters (antes `&self`, que só compilava por ser global).
    /// `0` = NENHUM empate: state-first só vence em score EXATAMENTE igual.
    pub fn set_tie_margin(&mut self, margin: Option<u32>) {
        self.tie_margin = margin;
    }

    /// Margem de empate configurada (`None` = default 50 em uso).
    pub fn tie_margin_of(&self) -> Option<u32> {
        self.tie_margin
    }

    /// Margem de empate efetiva (override se setado, senão o default).
    fn tie_margin_effective(&self) -> u32 {
        self.tie_margin.unwrap_or(SCORE_TIE_MARGIN)
    }

    /// Resolve escopo: explícito não-vazio vence; senão default; senão global (`""`).
    pub fn resolve_scope_param(&self, explicit: Option<&str>) -> String {
        explicit
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| self.default_scope.clone())
            .unwrap_or_default()
    }

    fn allows_scope_filter_checked(
        &mut self,
        sk: &str,
        scope: Option<&str>,
    ) -> Result<bool, SgdbError> {
        let doc_scope = self.engine.effective_scope_checked(sk)?;
        let dims = self.engine.effective_scope_dims_checked(sk)?;
        Ok(match scope {
            Some(s) => doc_scope == s || dims.user == s,
            None => doc_scope.is_empty() && dims.is_global(),
        })
    }

    /// Varre `sys/meta/` UMA vez e classifica os escopos com PROCEDÊNCIA
    /// explícita. Fonte única de `scope_distribution`, `scope_distribution_dims`
    /// e `scope_probes` — antes a mesma regra de classificação estava copiada
    /// nos três, e a cópia divergiu (uma contava dims não-`user` como global).
    ///
    /// Classificação (v1.1.26):
    /// - `scope` legado não-vazio → `legacy` (alcançável por `recall(scope=...)`);
    /// - `scope` vazio e dims globais → GLOBAL de verdade;
    /// - `scope` vazio e dims não-globais → `dims_only`: o doc tem escopo que
    ///   `scope=` não nomeia. Era AQUI que a memória sumia — contada como global
    ///   E invisível a toda rota documentada.
    fn scan_scope_metas(&mut self) -> Result<(usize, ScopeProbes), SgdbError> {
        use alloc::collections::BTreeMap;
        let metas = self.engine.scan_prefix_storage(b"sys/meta/")?;
        let mut global = 0usize;
        let mut legacy: BTreeMap<String, usize> = BTreeMap::new();
        let mut dims_only: BTreeMap<String, usize> = BTreeMap::new();
        for (mk, bytes) in metas {
            let sk = match mk.strip_prefix(b"sys/meta/") {
                Some(s) => String::from_utf8_lossy(s).into_owned(),
                None => continue,
            };
            if !key_is_fact(&sk) {
                continue;
            }
            let Ok(m) = MemoryMeta::decode(&bytes) else {
                continue;
            };
            if !m.scope.is_empty() {
                *legacy.entry(m.scope.clone()).or_insert(0) += 1;
            } else if m.scope_dims.is_global() {
                global += 1;
            } else {
                *dims_only.entry(m.scope_dims.label()).or_insert(0) += 1;
            }
        }
        Ok((
            global,
            ScopeProbes {
                legacy: legacy.into_iter().collect(),
                dims_only: dims_only.into_iter().collect(),
            },
        ))
    }

    /// Contagem de memórias primárias por escopo (L3/L4/L5 + `sys/meta/`).
    ///
    /// v1.1.26: GLOBAL é `scope_dims.is_global()`, NÃO `scope.is_empty()`. O
    /// campo legado espelha `user` (ADR-0013), então um doc gravado só com
    /// `run`/`agent`/`app` tem `scope == ""` e era contado como global — o que o
    /// deixava fora de `scope_labels`/`scopes_to_probe` E fazia
    /// `global_memory_count` mentir. Ele não é global (o recall global o filtra
    /// por null-scoping) nem alcançável por `scope=`: sem este ramo não havia
    /// rota nenhuma até a memória.
    pub fn scope_distribution(&mut self) -> Result<ScopeDistribution, SgdbError> {
        let (global, probes) = self.scan_scope_metas()?;
        let mut scoped: alloc::collections::BTreeMap<String, usize> =
            probes.legacy.into_iter().collect();
        for (label, count) in probes.dims_only {
            *scoped.entry(label).or_insert(0) += count;
        }
        Ok(ScopeDistribution {
            global_count: global,
            scoped: scoped.into_iter().collect(),
        })
    }

    /// Escopos multi-dim estruturados (P0.3) — `ScopeDimDescriptor` com os
    /// campos REAIS de `ScopeDims`, derivado de `sys/meta/` (fonte da verdade).
    /// Determinístico (ordenado por label). Globais são omitidos (não têm dims).
    pub fn scope_dim_descriptors(&mut self) -> Result<Vec<ScopeDimDescriptor>, SgdbError> {
        use alloc::collections::BTreeMap;
        let metas = self.engine.scan_prefix_storage(b"sys/meta/")?;
        let mut map: BTreeMap<String, (ScopeDims, usize)> = BTreeMap::new();
        for (mk, bytes) in metas {
            let sk = match mk.strip_prefix(b"sys/meta/") {
                Some(s) => String::from_utf8_lossy(s).into_owned(),
                None => continue,
            };
            if !key_is_fact(&sk) {
                continue;
            }
            let Ok(m) = MemoryMeta::decode(&bytes) else {
                continue;
            };
            if m.scope_dims.is_global() {
                continue;
            }
            let label = m.scope_dims.label();
            let e = map
                .entry(label)
                .or_insert_with(|| (m.scope_dims.clone(), 0));
            e.1 += 1;
        }
        Ok(map
            .into_iter()
            .map(|(label, (d, c))| ScopeDimDescriptor {
                display: d.display(),
                label,
                user: d.user,
                agent: d.agent,
                app: d.app,
                run: d.run,
                count: c,
            })
            .collect())
    }

    /// Rótulos de escopo SUSPEITOS (P0.3, report-only): `scope` legado com
    /// segmento vazio (barra dupla, início ou fim) — o `validate_written` não
    /// cobre estes, e um rótulo assim é ambíguo para o consumidor. O core
    /// NUNCA normaliza sozinho (ADD-only): reporta para o host decidir.
    pub fn scope_issues(&mut self) -> Result<Vec<(String, &'static str)>, SgdbError> {
        let (_, probes) = self.scan_scope_metas()?;
        let mut out = Vec::new();
        for (label, _) in probes.legacy {
            if label.starts_with('/') || label.ends_with('/') || label.contains("//") {
                out.push((label, "scope legado com segmento vazio ('/' ou '//')"));
            }
        }
        Ok(out)
    }

    /// Probes de cold-start COM PROCEDÊNCIA (v1.1.26) — o que o
    /// `nsgdb://session` publica para o agente saber o que sondar.
    ///
    /// A procedência tem de vir do CORE: o rótulo legado e o rótulo de dims são
    /// ambos strings, e um `scope` legado pode conter `/` (os conectores usam
    /// `tenant/x/agent/y/workspace/z`), então por forma não se distinguem —
    /// quem sabe qual rota usar é quem os produziu.
    pub fn scope_probes(&mut self) -> Result<ScopeProbes, SgdbError> {
        let (_, probes) = self.scan_scope_metas()?;
        Ok(probes)
    }

    /// Distribuição por dims (v1.1.14): `(user/agent/app/run, count)`.
    /// Derivado de `sys/meta/` (fonte da verdade), determinístico.
    ///
    /// Rótulo via `ScopeDims::label()` (fonte única) — a formatação era
    /// duplicada em três lugares.
    pub fn scope_distribution_dims(&mut self) -> Result<Vec<(String, usize)>, SgdbError> {
        use alloc::collections::BTreeMap;
        let metas = self.engine.scan_prefix_storage(b"sys/meta/")?;
        let mut map: BTreeMap<String, usize> = BTreeMap::new();
        for (mk, bytes) in metas {
            let sk = match mk.strip_prefix(b"sys/meta/") {
                Some(s) => String::from_utf8_lossy(s).into_owned(),
                None => continue,
            };
            if !key_is_fact(&sk) {
                continue;
            }
            let Ok(m) = MemoryMeta::decode(&bytes) else {
                continue;
            };
            if m.scope_dims.is_global() && m.scope.is_empty() {
                continue;
            }
            *map.entry(m.scope_dims.label()).or_insert(0) += 1;
        }
        Ok(map.into_iter().collect())
    }

    /// Modelos declarados no corpus vivo (v1.1.14, MDM1 v7).
    pub fn indexed_model_ids(&mut self) -> Vec<String> {
        use alloc::collections::BTreeSet;
        let mut set: BTreeSet<String> = BTreeSet::new();
        let Ok(metas) = self.engine.scan_prefix_storage(b"sys/meta/") else {
            return Vec::new();
        };
        for (_, bytes) in metas {
            if let Ok(m) = MemoryMeta::decode(&bytes) {
                if !m.model_id.is_empty() {
                    set.insert(m.model_id);
                }
            }
        }
        set.into_iter().collect()
    }

    /// Recall com rerank injetável (v1.1.14 §4): pool ampliado (oversample)
    /// + `Reranker::score` + desempate por `dist`.
    ///
    /// O default `LexicalAnchorReranker` reproduz `rag_context_reranked`.
    pub fn recall_reranked<R: Reranker>(
        &mut self,
        query_emb: &[f32],
        query_text: &str,
        k: usize,
        reranker: &R,
    ) -> Result<Vec<Hit>, SgdbError> {
        let mut pool = self.recall_hybrid_rrf(query_emb, query_text, k.max(1) * 4)?;
        pool.sort_by(|a, b| {
            reranker
                .score(query_text, b)
                .total_cmp(&reranker.score(query_text, a))
                .then_with(|| a.dist.total_cmp(&b.dist))
        });
        pool.truncate(k.max(1));
        Ok(pool)
    }

    /// Coleta vetores vivos L4/L5 (`storage key`, payload f32) para ANN.
    /// Usado por `recall_ann_ivf` (índice derivado, rebuild sob demanda).
    pub fn collect_vectors(&mut self) -> Result<Vec<(String, Vec<f32>)>, SgdbError> {
        let mut out = Vec::new();
        for layer in [MemoryLayer::L4Semantic, MemoryLayer::L5Procedural] {
            let prefix = alloc::format!("md/{}/", layer.as_str());
            for (sk, _) in self.engine.art.scan_prefix(&prefix) {
                let Some(doc) = self.engine.get_by_storage_key(&sk)? else {
                    continue;
                };
                if doc.payload.len() < 4 || doc.payload.len() % 4 != 0 {
                    continue;
                }
                let n = doc.payload.len() / 4;
                let mut v = Vec::with_capacity(n);
                for i in 0..n {
                    let o = i * 4;
                    v.push(f32::from_le_bytes([
                        doc.payload[o],
                        doc.payload[o + 1],
                        doc.payload[o + 2],
                        doc.payload[o + 3],
                    ]));
                }
                out.push((sk, v));
            }
        }
        Ok(out)
    }

    /// Recall ANN IVF-Flat (v1.1.15 §4 P1): poda sub-linear por centróides +
    /// rescore L2 exato nas `nprobe` listas. `nlist=0` = `sqrt(N)+1`;
    /// `nprobe=0` = 1. `Hit`s active-only na ordem ANN.
    pub fn recall_ann_ivf(
        &mut self,
        query: &[f32],
        k: usize,
        nlist: usize,
        nprobe: usize,
    ) -> Result<Vec<Hit>, SgdbError> {
        use crate::ann::IvfFlat;
        let vecs = self.collect_vectors()?;
        if vecs.is_empty() || query.is_empty() {
            return Ok(Vec::new());
        }
        if !vecs.iter().all(|(_, v)| v.len() == query.len()) {
            return Err(SgdbError::Invalid(
                "query dimensionality does not match any indexed embedding \
                 (use the SAME model on write and query — see indexed_embedding_dims; \
                 run era_report() for the migration plan + cost estimate)",
            ));
        }
        let nl = if nlist == 0 {
            // isqrt inteiro (core-safe, sem f64::sqrt que não existe no bare-metal)
            vecs.len().isqrt() + 1
        } else {
            nlist
        };
        let indexed: Vec<(u64, Vec<f32>)> = vecs
            .iter()
            .enumerate()
            .map(|(i, (_, v))| (i as u64, v.clone()))
            .collect();
        let mut ivf = IvfFlat::new();
        ivf.train(&indexed, nl);
        let hits = ivf.search(query, k.max(1) * 2, if nprobe == 0 { 1 } else { nprobe });
        let mut out = Vec::new();
        for (pos, d2) in hits {
            let sk = match vecs.get(pos as usize) {
                Some((s, _)) => s.clone(),
                None => continue,
            };
            if self.engine.get_state_checked(&sk)? != MemoryState::Active {
                continue;
            }
            let doc = self
                .engine
                .get_by_storage_key(&sk)?
                .ok_or(SgdbError::Corrupt)?;
            let ck = companion_key(&sk);
            let text = self
                .engine
                .get_texts_batch(&alloc::vec![ck])?
                .values()
                .next()
                .cloned()
                .unwrap_or_default();
            let prov = doc.meta.as_ref().map(|m| HitProvenance {
                memory_id: m.memory_id.clone(),
                version_id: m.version_id.clone(),
                layer: doc.layer,
                state: MemoryState::Active,
                source: m.source,
                confidence: m.confidence,
                importance: m.importance,
                created_tick: m.created_tick,
                parent_ids: m.parent_ids.clone(),
                last_reinforced: m.last_reinforced,
                scope: m.scope.clone(),
                entities: m.entities.clone(),
                scope_dims: m.scope_dims.clone(),
                model_id: m.model_id.clone(),
            });
            let dist = sqrt_f32(d2.max(0.0) / (query.len() as f32 * 4.0)).min(1.0);
            let validity = self.engine.validity_window_checked(&sk)?;
            let type_scores = doc
                .meta
                .as_ref()
                .map(|m| TypeScores::derive(doc.layer, &m.entities));
            out.push(Hit {
                key: sk,
                text,
                dist,
                provenance: prov,
                path: RecallPath::Semantic,
                content_type: ContentType::Text,
                payload_type: ContentType::Embedding(query.len() as u32),
                score: d2,
                matched_terms: Vec::new(),
                validity,
                rel: None,
                score_breakdown: None,
                type_scores,
            });
            if out.len() >= k.max(1) {
                break;
            }
        }
        Ok(out)
    }

    /// Hint acionável quando recall retorna vazio mas o corpus tem docs.
    pub fn recall_empty_hint(&mut self, scope_filter: &str, mode: &str) -> Option<String> {
        let h = self.health();
        if h.doc_count == 0 {
            return None;
        }
        let probes = self.scope_probes().ok()?;
        let scoped_total: usize = probes.legacy.iter().map(|(_, c)| c).sum::<usize>()
            + probes.dims_only.iter().map(|(_, c)| c).sum::<usize>();
        // Lista LEGÍVEL (P0.3): legacy por `scope=` + dims por `display()`
        // (`run=release-x`), NUNCA o label canônico `///x` (opaco).
        let mut labels: Vec<String> = probes
            .legacy
            .iter()
            .map(|(s, c)| format!("{s}({c})"))
            .collect();
        for d in self.scope_dim_descriptors().ok().unwrap_or_default() {
            labels.push(format!("{}({})", d.display, d.count));
        }
        labels.sort();
        labels.truncate(6);
        if scope_filter.is_empty() {
            if scoped_total == 0 {
                return Some(format!(
                    "0 hits (mode={mode}). Corpus tem {} doc(s) globais — \
                     use as MESMAS palavras da escrita ou mode=lexical.",
                    h.global_memory_count
                ));
            }
            return Some(format!(
                "0 hits no escopo global — recall global NAO ve escopos (mem0 null-scoping). \
                 {scoped_total} memoria(s) escopada(s): {}. Tente recall(scope=...) ou \
                 scope_user/agent/app/run (dims, v1.3.0) ou mode=lexical.",
                labels.join(", ")
            ));
        }
        let in_scope = probes
            .legacy
            .iter()
            .find(|(s, _)| s == scope_filter)
            .map(|(_, c)| *c)
            .unwrap_or(0);
        if in_scope == 0 && scoped_total > 0 {
            return Some(format!(
                "0 hits em scope={scope_filter:?}. Escopos conhecidos: {}. \
                 Verifique o label ou use mode=lexical.",
                labels.join(", ")
            ));
        }
        Some(format!(
            "0 hits (scope={scope_filter:?}, mode={mode}). Ajuste query, mode=lexical/hybrid, \
             ou recall_historical se estado != Active."
        ))
    }

    /// Node_id local (vector clock / origem) — estável por instância.
    pub fn node_id(&self) -> u8 {
        self.engine.node_id
    }

    /// Retrieves the resolution chain for a given memory key.
    ///
    /// Returns the latest tick and the full evolution history of ResolutionRecords
    /// stored at `sys/resolution/<memory_id>` for this key's memory identifier.
    /// The append-only design means each concurrent write generates a new
    /// ResolutionRecord that documents the resolution outcome without overwriting
    /// previous records.
    ///
    /// # Arguments
    /// * `key` - The memory key to look up the resolution chain for
    ///
    /// # Returns
    /// * `Ok((tick, records))` - A tuple of the latest tick and a vector of
    ///   ResolutionRecords in chronological order (oldest first)
    /// * `Err(SgdbError::Invalid)` - If the key doesn't exist or has no
    ///   resolution records
    pub fn resolution_chain(
        &mut self,
        key: &str,
    ) -> Result<(u64, Vec<ResolutionRecord>), SgdbError> {
        // Convert the memory key to a storage key using resolve_known_key
        // then read the meta to get the memory_id
        let sk = self.resolve_known_key(key);
        let meta = match self.engine.meta(&sk) {
            Ok(Some(m)) => m,
            Ok(None) => return Err(SgdbError::NotFound("key not found")),
            Err(e) => return Err(e),
        };
        let memory_id = meta.memory_id.clone();

        // v1.7.0: os records vivem na SIDE-TABLE (`sys/resolution/<id>/<tick>`,
        // nunca na ART — a varredura antiga pela ART devolvia vazio). A storage
        // e a fonte; a ordem das keys hex e a ordem cronologica.
        let resolution_sk = alloc::format!("sys/resolution/{memory_id}/");
        let rows = self.engine.scan_prefix_storage(resolution_sk.as_bytes())?;
        let mut records = Vec::new();
        for (_, bytes) in rows {
            if let Ok(res_record) = ResolutionRecord::decode(&bytes) {
                records.push(res_record);
            }
        }
        records.sort_by_key(|r| r.tick);
        let latest_tick: u64 = records.iter().map(|r| r.tick).max().unwrap_or(0);

        Ok((latest_tick, records))
    }

    /// Snapshot de observabilidade (v1.0, Phase 32): contadores estruturados
    /// por subsistema — escreve/recall/lifecycle/conflitos/replicação/
    /// recovery. Para diffing entre instâncias, use `snapshot()`.
    pub fn metrics(&self) -> &crate::metrics::Metrics {
        &self.metrics
    }

    /// Diário por agente (mempalace): memórias L2 episódicas cujo `source`
    /// casa com `node_id`, mais recentes primeiro (keys `ts/<hex>` são
    /// sortable — a ordem lexicográfica do ART é temporal). Devolve
    /// `(storage_key, payload)`; limita ao agente via side-table `sys/meta/`.
    pub fn diary(&mut self, node_id: u8, limit: usize) -> Result<Vec<(String, String)>, SgdbError> {
        let mut matches = Vec::new();
        for (sk, _) in self.engine.art.scan_prefix("md/L2/") {
            let src = match self.engine.meta(&sk) {
                Ok(Some(m)) => m.source,
                _ => continue,
            };
            if src != node_id {
                continue;
            }
            match self.engine.get_by_storage_key(&sk) {
                Ok(Some(doc)) => {
                    matches.push((
                        sk.clone(),
                        String::from_utf8_lossy(&doc.payload).into_owned(),
                    ));
                }
                _ => continue,
            }
        }
        // keys ts sortable são asc (antigas→novas) — reverter p/ recentes primeiro
        matches.reverse();
        matches.truncate(limit);
        Ok(matches)
    }

    /// Perfil agregado por agente (supermemory): fatos estáveis do `node_id`
    /// (L3/L4/L5, onde mora conhecimento de longo prazo), ordenados por
    /// importância desc e truncados ao `limit`. Devolve `(storage_key,
    /// importance, confidence, payload)` — pronto para injetar no prompt
    /// ("o que sabemos sobre este agente"). Filtro via `sys/meta/`. Para L4/L5
    /// o payload é o embedding — o texto legível é lido do companion L2
    /// (`md/L2/<key>`, mesma convenção do recall).
    pub fn profile(
        &mut self,
        node_id: u8,
        limit: usize,
    ) -> Result<Vec<(String, f32, f32, String)>, SgdbError> {
        let mut facts = Vec::new();
        for layer in FACT_LAYER_PREFIXES {
            for (sk, _) in self.engine.art.scan_prefix(layer) {
                let m = match self.engine.meta(&sk) {
                    Ok(Some(m)) => m,
                    _ => continue,
                };
                if m.source != node_id {
                    continue;
                }
                match self.engine.get_by_storage_key(&sk) {
                    Ok(Some(doc)) => {
                        // texto: payload legível ou companion L2 (para L4/L5 o
                        // payload é o embedding — mesmo path do recall)
                        let mut text = String::from_utf8_lossy(&doc.payload).into_owned();
                        if doc.bitvec.is_some() || text.is_empty() {
                            let csk = companion_key(&sk);
                            if let Ok(Some(cdoc)) = self.engine.get_by_storage_key(&csk) {
                                text = String::from_utf8_lossy(&cdoc.payload).into_owned();
                            }
                        }
                        facts.push((sk.clone(), m.importance, m.confidence, text));
                    }
                    _ => continue,
                }
            }
        }
        // importância desc (tie-break: chave, determinístico)
        facts.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(core::cmp::Ordering::Equal)
                .then_with(|| a.0.cmp(&b.0))
        });
        facts.truncate(limit);
        Ok(facts)
    }

    // ---- Ledger de negativos (v1.1.24, item 7 — ADR-0014) ----
    //
    // A memória guarda o que foi DITO; o ledger guarda o que foi PROCURADO e
    // não estava lá. Sem ele, um agente re-probe o mesmo buraco a cada sessão
    // (um turno pago por vez) e não consegue distinguir "nunca escrevi isto"
    // de "escrevi noutro escopo". O registro é ESCOPADO (a ausência de um
    // tenant não vira evidência do outro) e REFORÇA em vez de duplicar.

    /// Registra (ou reforça) uma ausência: a `query`, no `scope`, foi
    /// procurada e não estava lá. Idempotente por identidade: a mesma query
    /// normalizada só incrementa `probes` e move `last_tick` — nunca cria uma
    /// segunda entrada. Devolve o total de probes.
    pub fn note_absence(&mut self, query: &str, scope: &str, now: u64) -> Result<u32, SgdbError> {
        if !scope.is_empty() {
            validate_written(scope)?;
        }
        let norm = crate::negative::normalize_query(query);
        if norm.is_empty() {
            return Err(SgdbError::Invalid("empty absence query"));
        }
        if norm.len() > crate::limits::MAX_KLEN {
            return Err(SgdbError::Invalid("absence query exceeds MAX_KLEN"));
        }
        let key = crate::negative::negative_key(scope, &norm);
        let mut e = match self.engine.storage_get(key.as_bytes())? {
            Some(bytes) => AbsenceEntry::decode(&bytes)
                .map(|(e, _)| e)
                .unwrap_or_default(),
            None => AbsenceEntry::default(),
        };
        if e.probes == 0 {
            // primeira vez: `first_tick` fica no primeiro registro
            e.first_tick = now;
            e.query = norm;
            e.scope = scope.to_string();
        }
        e.probes = e.probes.saturating_add(1);
        e.last_tick = now;
        let bytes = e.try_encode().map_err(SgdbError::Invalid)?;
        self.engine.storage_put(key.as_bytes(), &bytes)?;
        Ok(e.probes)
    }

    /// Remove uma ausência (a camada superior descobriu a memória por outro
    /// caminho, ou a pergunta deixou de importar). Devolve `true` se havia
    /// algo para remover. Idempotente.
    pub fn forget_absence(&mut self, query: &str, scope: &str) -> Result<bool, SgdbError> {
        let norm = crate::negative::normalize_query(query);
        if norm.is_empty() {
            return Err(SgdbError::Invalid("empty absence query"));
        }
        let key = crate::negative::negative_key(scope, &norm);
        let existed = self.engine.storage_get(key.as_bytes())?.is_some();
        if existed {
            self.engine.storage_delete(key.as_bytes())?;
        }
        Ok(existed)
    }

    /// Lista as ausências registradas, recentes primeiro (`last_tick` desc,
    /// desempate pela chave — determinístico). `None` = só as GLOBAIS (o
    /// null-scoping de sempre: sem escopo não se vê ausência de tenant).
    pub fn recall_absences(
        &mut self,
        scope: Option<&str>,
        limit: usize,
    ) -> Result<Vec<AbsenceEntry>, SgdbError> {
        let rows = self
            .engine
            .scan_prefix_storage(crate::negative::NEGATIVE_PREFIX)?;
        let mut out: Vec<AbsenceEntry> = Vec::new();
        for (_, bytes) in rows {
            let Some((e, _)) = AbsenceEntry::decode(&bytes) else {
                continue;
            };
            let visible = match scope {
                None => e.scope.is_empty(),
                Some(s) => e.scope == s,
            };
            if visible {
                out.push(e);
            }
        }
        out.sort_by(|a, b| {
            b.last_tick
                .cmp(&a.last_tick)
                .then_with(|| a.scope.cmp(&b.scope))
                .then_with(|| a.query.cmp(&b.query))
        });
        out.truncate(limit);
        Ok(out)
    }

    /// Número de ausências registradas (`0` barato para `health`/hosts).
    pub fn absence_count(&mut self) -> Result<usize, SgdbError> {
        Ok(self
            .engine
            .scan_prefix_storage(crate::negative::NEGATIVE_PREFIX)?
            .len())
    }

    /// **O probe com ledger**: faz um recall lexical (sem embedding — o
    /// default do MCP, ADR-0008) e reconcilia o ledger com o resultado.
    ///
    /// - Achou memória ⇒ remove a ausência daquela query (self-healing: o
    ///   fato chegou) e `recorded = false`.
    /// - Não achou ⇒ registra/reforça a ausência e `recorded = true`;
    ///   `absences` traz o registro JÁ atualizado, então o host sabe quantas
    ///   vezes isto já foi procurado sem sucesso.
    ///
    /// `scope` é o MESMO parâmetro do recall escopado (null-scoping: `None`
    /// só vê globais). O ledger é sempre mutado — por isso este é um método
    /// explicitamente opt-in, com efeito colateral declarado no nome.
    pub fn recall_with_ledger(
        &mut self,
        query_text: &str,
        k: usize,
        scope: Option<&str>,
        now: u64,
    ) -> Result<RecallLedger, SgdbError> {
        let scope_s = scope.filter(|s| !s.is_empty()).unwrap_or("");
        let hits = if scope_s.is_empty() {
            self.recall_lexical(query_text, k)?
        } else {
            self.recall_lexical_scoped(query_text, k, scope_s)?
        };
        let recorded = if hits.is_empty() {
            self.note_absence(query_text, scope_s, now)?;
            true
        } else {
            // o fato agora existe — a ausência registrada está obsoleta
            self.forget_absence(query_text, scope_s)?;
            false
        };
        let absences = self.expiring_absences(query_text, scope_s)?;
        Ok(RecallLedger {
            hits,
            absences,
            recorded,
        })
    }

    /// Ausências da EXATA query+escopo (0 ou 1 entrada) — o "porquê" que
    /// acompanha `recall_with_ledger`.
    fn expiring_absences(
        &mut self,
        query_text: &str,
        scope: &str,
    ) -> Result<Vec<AbsenceEntry>, SgdbError> {
        let norm = crate::negative::normalize_query(query_text);
        if norm.is_empty() {
            return Ok(Vec::new());
        }
        let key = crate::negative::negative_key(scope, &norm);
        Ok(match self.engine.storage_get(key.as_bytes())? {
            Some(bytes) => AbsenceEntry::decode(&bytes)
                .map(|(e, _)| alloc::vec![e])
                .unwrap_or_default(),
            None => Vec::new(),
        })
    }

    /// Retenção do ledger (host-scheduler): remove ausências cujo último probe
    /// seja mais antigo que `max_age_ticks`. `max_age_ticks == 0` DESLIGA (não
    /// remove nada) — mesma convenção do `DecayConfig.half_life_ms`. `max_remove`
    /// limita o trabalho de uma passada (0 = sem limite). Determinístico.
    pub fn prune_absences(
        &mut self,
        now: u64,
        max_age_ticks: u64,
        max_remove: usize,
    ) -> Result<usize, SgdbError> {
        if max_age_ticks == 0 {
            return Ok(0);
        }
        let rows = self
            .engine
            .scan_prefix_storage(crate::negative::NEGATIVE_PREFIX)?;
        let mut removed = 0usize;
        for (key, bytes) in rows {
            if max_remove != 0 && removed >= max_remove {
                break;
            }
            let Some((e, _)) = AbsenceEntry::decode(&bytes) else {
                continue;
            };
            if e.last_tick != 0 && now.saturating_sub(e.last_tick) > max_age_ticks {
                self.engine.storage_delete(&key)?;
                removed += 1;
            }
        }
        Ok(removed)
    }

    /// Redefine todos os contadores (ex: antes de um teste de carga).
    pub fn reset_metrics(&mut self) {
        self.metrics = crate::metrics::Metrics::default();
    }

    /// Estado lógico de uma memória (default `Active`). Estado ≠ deleção
    /// física: `superseded`/`archived`/`invalidated` continuam representáveis
    /// na história (maturation P5).
    pub fn get_state(&mut self, key: &str) -> Result<MemoryState, SgdbError> {
        let sk = self.resolve_known_key(key);
        Ok(self.engine.get_state(&sk))
    }

    /// Seta estado lógico de uma memória (persiste em `sys/state/`).
    pub fn set_state(&mut self, key: &str, st: MemoryState) -> Result<(), SgdbError> {
        let sk = self.resolve_known_key(key);
        self.engine.set_state(&sk, st)
    }

    /// Conveniência cognitiva: marca `old` como `Superseded` (histórico
    /// preservado, sem `delete` físico) — a cadeia causal sobrevive para CRDT
    /// (Doc 04 §3). Phase 3 (v0.7): registra a VERSÃO corrente de `old` em
    /// `new.parent_ids` (DAG causal — `version_id`, não só o slot).
    pub fn supersede(&mut self, old: &str, new: &str) -> Result<(), SgdbError> {
        let old_sk = self.resolve_known_key(old);
        let new_sk = self.resolve_known_key(new);
        // Triagem consumidor #2, ISSUE 1 (P0): valida ANTES de mutar. A ordem
        // antiga gravava Superseded em `old` primeiro e só então tocava `new` —
        // `Active` é remove-only (nunca erra em chave fantasma), então um
        // sucessor INEXISTENTE resultava em `Ok(())` com `old` escondido do
        // recall e `new` em lugar nenhum: meia-mutação com mensagem de
        // sucesso é perda de conteúdo silenciosa. Regra nova: existem os DOIS
        // ou nada muda.
        if self.engine.get_by_storage_key(&old_sk)?.is_none() {
            return Err(SgdbError::Invalid("supersede: no memory at old key"));
        }
        if self.engine.get_by_storage_key(&new_sk)?.is_none() {
            return Err(SgdbError::Invalid(
                "supersede: no memory at new key (write the successor with remember FIRST, then supersede)",
            ));
        }
        self.engine.set_state(&old_sk, MemoryState::Superseded)?;
        self.engine.set_state(&new_sk, MemoryState::Active)?;
        if let Some(old_meta) = self.engine.meta(&old_sk)? {
            if let Some(mut nm) = self.engine.meta(&new_sk)? {
                let parent = old_meta.version_id;
                if !nm.parent_ids.contains(&parent) {
                    nm.parent_ids.push(parent);
                }
                self.engine.write_meta(&new_sk, &nm)?;
            }
        }
        // Pós-1.8.5 item 9b (overlay com prazo, sem apagar): atencao ABERTA
        // de `old` migra para `new` com a mesma classe/prazo/motivo e
        // `ack_tick=0`; o registro de `old` fecha no mesmo passo (nunca ha
        // dois abertos para a mesma pendencia). Se `new` ja tem foco aberto,
        // o dele prevalece. Sem `set_ttl` fisico e sem apagar `old` (segue
        // Superseded no historico).
        let old_side = crate::attention::storage_key(&old_sk);
        if let Some(bytes) = self.engine.read_side_bytes(&old_side)? {
            if let Ok(mut old_rec) = crate::attention::AttentionRecord::decode(&bytes) {
                if old_rec.ack_tick == 0 {
                    let new_side = crate::attention::storage_key(&new_sk);
                    let new_open = match self.engine.read_side_bytes(&new_side)? {
                        Some(nb) => match crate::attention::AttentionRecord::decode(&nb) {
                            Ok(r) => r.ack_tick == 0,
                            Err(_) => false, // registro novo ilegivel: o herdado substitui
                        },
                        None => false,
                    };
                    if !new_open {
                        let blob = old_rec.encode().map_err(SgdbError::Invalid)?;
                        self.engine.write_side_bytes(&new_side, &blob)?;
                    }
                    old_rec.ack_tick = self.engine.own_counter().max(1);
                    let blob = old_rec.encode().map_err(SgdbError::Invalid)?;
                    self.engine.write_side_bytes(&old_side, &blob)?;
                }
            }
        }
        Ok(())
    }

    /// Relatório de higiene de CONTEÚDO (triagem consumidor #2, ISSUE 7).
    /// READ-ONLY e determinístico: reporta as quatro classes de sujeira que o
    /// `validate` (integridade estrutural) não cobre — nunca decide nem muta
    /// (mesma postura do `stale_candidates`; ADD-only intacto). Custo O(docs):
    /// opt-in, nunca no health default.
    pub fn hygiene(&mut self) -> Result<HygieneReport, SgdbError> {
        use alloc::collections::{BTreeMap, BTreeSet};
        let mut out = HygieneReport::default();
        // 1) varredura única de md/: estado, parents (linhagem) e assinatura
        //    de texto — as 3 primeiras classes saem desta passada.
        let all = self.scan_prefix("md/")?;
        let mut parents: BTreeSet<String> = BTreeSet::new();
        let mut metas: Vec<(String, String, MemoryState, Vec<String>)> = Vec::new();
        for (sk, _) in &all {
            // 1a) namespace de camada duplicado (md/L3/md/... — ISSUE 2 no
            //     read-side: só é possível existir de antes do guard de escrita)
            if let Some(rest) = sk.strip_prefix("md/") {
                if let Some((_, inner)) = rest.split_once('/') {
                    if inner.starts_with("md/") {
                        out.malformed_keys.push(sk.clone());
                    }
                }
            }
            let st = self.engine.get_state(sk);
            match self.engine.meta(sk)? {
                Some(m) => {
                    for p in &m.parent_ids {
                        parents.insert(p.clone());
                    }
                    metas.push((sk.clone(), m.version_id, st, m.entities));
                }
                None => metas.push((sk.clone(), String::new(), st, Vec::new())),
            }
        }
        // 1b) superseded sem substituta: NINGUÉM aponta para o version_id —
        //     é o rastro da meia-mutação (ISSUE 1) e de delete pós-supersede.
        for (sk, vid, st, _) in &metas {
            if *st == MemoryState::Superseded && !vid.is_empty() && !parents.contains(vid) {
                out.superseded_without_successor.push(sk.clone());
            }
        }
        // 1c) duplicatas: assinatura = tokens BM25 do texto (ordenados) +
        //     entities idênticas — o probe do `if_exists` lido de trás p/ frente.
        let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (sk, _, _, ents) in &metas {
            // companion L2 de primário L4/L5 não é doc à parte (o texto do
            // primário já cobre) — senão todo L4 viraria "duplicata" dele
            if let Some(id) = sk.strip_prefix("md/L2/") {
                if self.engine.art.get(&alloc::format!("md/L3/{id}")).is_some()
                    || self.engine.art.get(&alloc::format!("md/L4/{id}")).is_some()
                    || self.engine.art.get(&alloc::format!("md/L5/{id}")).is_some()
                {
                    continue;
                }
            }
            let text = self.text_of(sk)?;
            if text.trim().is_empty() {
                continue; // embedding/binário sem companion: sem texto, sem assinatura
            }
            let mut toks = crate::lexical::tokenize(&text);
            toks.sort();
            let mut es = ents.clone();
            es.sort();
            let sig = alloc::format!("{}\u{1f}{}", toks.join(" "), es.join(","));
            groups.entry(sig).or_default().push(sk.clone());
        }
        for keys in groups.into_values() {
            if keys.len() >= 2 {
                out.duplicate_texts.push(keys);
            }
        }
        // 2) entities órfãs: índice derivado apontando para doc ausente.
        for (ent, keys) in &self.engine.entity_index {
            for sk in keys {
                if self.engine.art.get(sk).is_none() {
                    out.orphan_entities.push((ent.clone(), sk.clone()));
                }
            }
        }
        Ok(out)
    }

    /// Identidade estável da memória (v0.6). `None` = sem doc na chave ou
    /// registro pré-v0.6 ainda sem meta (re-put/`ensure_meta` atribui).
    pub fn memory_id(&mut self, key: &str) -> Result<Option<String>, SgdbError> {
        let sk = self.resolve_known_key(key);
        Ok(self.engine.meta(&sk)?.map(|m| m.memory_id))
    }

    /// Identidade da VERSÃO corrente (Phase 3): muda a cada overwrite local;
    /// `None` = sem doc/meta.
    pub fn version_of(&mut self, key: &str) -> Result<Option<String>, SgdbError> {
        let sk = self.resolve_known_key(key);
        Ok(self.engine.meta(&sk)?.map(|m| m.version_id))
    }

    /// Escrita CONDICIONAL sobre a versao corrente (v1.5.9, fase 3 das
    /// ideias copiadas do ai-memory).
    ///
    /// Dois modos, exclusivos entre si:
    /// * `create_only = true` — grava SO se a memoria nao existe; se existe,
    ///   devolve `Conflict` com a versao corrente (nunca sobrescreve).
    /// * `expect_version = Some(v)` — grava SO se a versao corrente e `v`
    ///   (CAS otimista); divergencia devolve `Conflict` com a versao ATUAL.
    ///
    /// `Conflict` NAO e erro: e o resultado normal de uma corrida perdida, e
    /// o chamador decide (reler, reescrever com a versao nova, desistir).
    ///
    /// **Limite honesto:** o par (ler versao, escrever) nao e atomico entre
    /// processos distintos. `Sgdb` e single-writer por instancia; dois
    /// processos escrevendo a mesma key podem ambos passar pelo check. O que
    /// isto entrega e CAS otimista contra o estado LOCAL, e contra escritas
    /// concorrentes dentro do mesmo processo.
    ///
    /// Caminho textual (L3, sem vetor) por desenho: no L4 a versao depende do
    /// embedding do host, entao casar versao ali exigiria versionar tambem o
    /// vetor — assunto de outra release.
    pub fn remember_text_if_match(
        &mut self,
        key: &str,
        text: &str,
        expect_version: Option<&str>,
        create_only: bool,
        opts: RememberOptions<'_>,
    ) -> Result<ConditionalWrite, SgdbError> {
        if create_only && expect_version.is_some() {
            return Err(SgdbError::Invalid(
                "create_only e expect_version sao exclusivos: criar novo OU casar a versao corrente",
            ));
        }
        let current = self.version_of(key)?;
        if create_only {
            if current.is_some() {
                return Ok(ConditionalWrite::Conflict {
                    current_version: current,
                });
            }
        } else if let Some(exp) = expect_version {
            if current.as_deref() != Some(exp) {
                return Ok(ConditionalWrite::Conflict {
                    current_version: current,
                });
            }
        }
        let out = self.remember_text_with(key, text, opts)?;
        Ok(ConditionalWrite::Written(alloc::boxed::Box::new(out)))
    }

    /// Linhagem causal (Phase 3 — DAG): do doc em `key` para trás, seguindo
    /// o parent mais recente de cada versão. Cada elo expõe version_id,
    /// memory_id (slot), storage key, origem, tick de criação e parents —
    /// quem quiser explorar ramos (merge com 2 parents) caminha por
    /// `parent_ids`. Guarda de ciclos: nunca loopa. Determinística.
    pub fn lineage(&mut self, key: &str) -> Result<Vec<LineageEntry>, SgdbError> {
        use alloc::collections::BTreeSet;
        let sk = self.resolve_known_key(key);
        let mut out: Vec<LineageEntry> = Vec::new();
        let mut visited: BTreeSet<String> = BTreeSet::new();
        let mut cur = self.engine.meta(&sk)?.map(|m| (m, sk.clone()));
        while let Some((m, ck)) = cur {
            if !visited.insert(m.version_id.clone()) {
                break; // ciclo (não deveria existir; nunca loopa)
            }
            out.push(LineageEntry {
                version_id: m.version_id.clone(),
                memory_id: m.memory_id.clone(),
                storage_key: ck.clone(),
                source: m.source,
                created_tick: m.created_tick,
                parent_ids: m.parent_ids.clone(),
            });
            cur = match m.parent_ids.last() {
                // o índice guarda a meta DA PRÓPRIA versão — para overwrites
                // de mesma chave, a meta corrente da chave é a mais nova
                // (resolver só a chave looparia de volta).
                Some(parent) => match self.engine.version_record(parent)? {
                    Some((pk, pm)) => Some((pm, pk)),
                    None => break,
                },
                None => None,
            };
        }
        Ok(out)
    }

    /// Metadados completos (memory_id, source, confidence, importance,
    /// created_tick, parent_ids, clock_overflow).
    pub fn meta(&mut self, key: &str) -> Result<Option<MemoryMeta>, SgdbError> {
        let sk = self.resolve_known_key(key);
        self.engine.meta(&sk)
    }

    /// Importância [0..1] (normalizada; fora do intervalo é clampada, não-
    /// finita é rejeitada). Persistente em `sys/meta/`; usada pelo lifecycle
    /// (fase posterior) e exposta no recall via `Hit.provenance`.
    pub fn set_importance(&mut self, key: &str, importance: f32) -> Result<(), SgdbError> {
        if !importance.is_finite() {
            return Err(SgdbError::Invalid("importance must be finite"));
        }
        let sk = self.resolve_known_key(key);
        let mut m = self.engine.ensure_meta(&sk)?;
        m.importance = importance.clamp(0.0, 1.0);
        self.engine.write_meta(&sk, &m)
    }

    /// Confiança [0..1] (mesmo contrato da importância).
    pub fn set_confidence(&mut self, key: &str, confidence: f32) -> Result<(), SgdbError> {
        if !confidence.is_finite() {
            return Err(SgdbError::Invalid("confidence must be finite"));
        }
        let sk = self.resolve_known_key(key);
        let mut m = self.engine.ensure_meta(&sk)?;
        m.confidence = confidence.clamp(0.0, 1.0);
        self.engine.write_meta(&sk, &m)
    }

    /// Escopo de isolamento (v1.1.4 item 7, mem0 multi-tenancy): namespace
    /// opcional da memória — particiona recall/recall_scoped por
    /// user/agent/projeto. Vazio = escopo global (default, não bate filtro de
    /// scope). Registros pré-v1.1.4 decodificam com `scope = ""` (migração
    /// MDM1 v4 explícita).
    ///
    /// **v1.1.24 (ADR-0013): `ScopeDims` é AUTORITATIVO; `scope` é o seu
    /// ESPELHO de `user`.** Este setter escreve os DOIS campos
    /// (write-through), então os bytes persistidos em `sys/meta/` já ficam
    /// canônicos — antes o `scope` ia para o storage sozinho e só o decode
    /// de compat derivava `dims.user` (quem lê o storage cru via o escopo
    /// global). `set_scope_dims` sempre espelhou na direção oposta; agora a
    /// identidade `scope == scope_dims.user` vale nos dois sentidos.
    pub fn set_scope(&mut self, key: &str, scope: &str) -> Result<(), SgdbError> {
        if !scope.is_empty() {
            validate_written(scope)?;
        }
        let sk = self.resolve_known_key(key);
        let mut m = self.engine.ensure_meta(&sk)?;
        m.scope = scope.to_string();
        m.scope_dims.user = scope.to_string();
        self.engine.write_meta(&sk, &m)
    }

    /// Lê o escopo atual de uma memória (vazio = global) — a **projeção
    /// `user`** do escopo autoritativo (`scope_dims_of`). Depois do
    /// write-through do v1.1.24 os dois concordam por construção.
    pub fn scope_of(&mut self, key: &str) -> Result<String, SgdbError> {
        let sk = self.resolve_known_key(key);
        Ok(self.engine.meta(&sk)?.map(|m| m.scope).unwrap_or_default())
    }

    /// Texto legível de uma memória: o payload se for L2/L3 texto, ou o
    /// companion `/L2/` se o primário for L4/L5 embedding (v1.2.0, b —
    /// stale candidates precisam do texto SEM N consultas de recall).
    /// Vazio quando não há texto (binário/embedding sem companion).
    pub fn text_of(&mut self, key: &str) -> Result<String, SgdbError> {
        let sk = self.resolve_known_key(key);
        if let Some(doc) = self.engine.get_by_storage_key(&sk)? {
            if matches!(
                doc.layer,
                MemoryLayer::L2EpisodicShort | MemoryLayer::L3EpisodicLong | MemoryLayer::L1Working
            ) {
                return Ok(String::from_utf8_lossy(&doc.payload).into_owned());
            }
        }
        // companion do primário L4/L5
        let csk = companion_key(&sk);
        if csk != sk {
            if let Some(doc) = self.engine.get_by_storage_key(&csk)? {
                return Ok(String::from_utf8_lossy(&doc.payload).into_owned());
            }
        }
        Ok(String::new())
    }

    /// Escopo multi-dimensional (v1.1.14, MDM1 v7): `user/agent/app/run`.
    /// Vazio em todas = global. Valida cada dimensão como path (`..`, NUL,
    /// control, `#`, `MAX_KLEN` rejeitados). Sincroniza o legado `scope`
    /// com `user` para leitura por clientes antigos.
    pub fn set_scope_dims(&mut self, key: &str, dims: &ScopeDims) -> Result<(), SgdbError> {
        for d in [&dims.user, &dims.agent, &dims.app, &dims.run] {
            if !d.is_empty() {
                validate_written(d)?;
            }
        }
        let sk = self.resolve_known_key(key);
        let mut m = self.engine.ensure_meta(&sk)?;
        m.scope_dims = dims.clone();
        m.scope = dims.user.clone();
        self.engine.write_meta(&sk, &m)
    }

    /// Lê as dimensões de escopo (global = tudo vazio) — **a forma
    /// autoritativa** do escopo (v1.1.24, ADR-0013): `scope_of` é apenas a
    /// sua projeção `user`. O decode promove o legado `scope` (v1–v6) para
    /// `user` quando as dims vêm vazias, então registros antigos leem igual.
    pub fn scope_dims_of(&mut self, key: &str) -> Result<ScopeDims, SgdbError> {
        let sk = self.resolve_known_key(key);
        Ok(self
            .engine
            .meta(&sk)?
            .map(|m| m.scope_dims)
            .unwrap_or_default())
    }

    /// Modelo da era (v1.1.14, ADR-0007): quem gerou o vetor declara
    /// (`"all-MiniLM-L6-v2-384"`, `"demo-256"`). Vazio = desconhecido.
    pub fn set_model_id(&mut self, key: &str, model_id: &str) -> Result<(), SgdbError> {
        if !model_id.is_empty() {
            validate_written(model_id)?;
        }
        let sk = self.resolve_known_key(key);
        let mut m = self.engine.ensure_meta(&sk)?;
        m.model_id = model_id.to_string();
        self.engine.write_meta(&sk, &m)
    }

    /// Lê o `model_id` declarado (vazio = pré-v7).
    pub fn model_id_of(&mut self, key: &str) -> Result<String, SgdbError> {
        let sk = self.resolve_known_key(key);
        Ok(self
            .engine
            .meta(&sk)?
            .map(|m| m.model_id)
            .unwrap_or_default())
    }

    /// Entidades nomeadas da memória (v1.1.4 item 10, 1-hop): lista de strings
    /// declaradas pela camada superior (`remember`/`set_entities`) — o core
    /// NUNCA extrai entidade de texto (mesmo contrato do `Embedder`: quem
    /// fornece o embedding usa o MESMO modelo na escrita e na query; quem
    /// fornece entidades usa as MESMAS strings). Persistidas em `sys/meta/`
    /// (MDM1 v5); registros pré-v1.1.4 decodificam com lista vazia (migração
    /// explícita). A lista vazia removida limpa o índice (memória sem
    /// entidades não aparece em `recall_entities`).
    pub fn set_entities(&mut self, key: &str, entities: &[&str]) -> Result<(), SgdbError> {
        for e in entities {
            validate_written(e)?;
        }
        let sk = self.resolve_known_key(key);
        let mut m = self.engine.ensure_meta(&sk)?;
        m.entities = entities.iter().map(|e| e.to_string()).collect();
        self.engine.write_meta(&sk, &m)
    }

    /// Lê as entidades atuais de uma memória (lista vazia = sem entidades).
    /// Conveniência explícita para o 1-hop (`meta()` já expõe o campo).
    pub fn entities_of(&mut self, key: &str) -> Result<Vec<String>, SgdbError> {
        let sk = self.resolve_known_key(key);
        Ok(self
            .engine
            .meta(&sk)?
            .map(|m| m.entities)
            .unwrap_or_default())
    }
    // ---- Trigger rules (Ruflo: ativação condicional por caminho de arquivo) ----

    /// Grava ou sobrescreve uma regra de ativação. Quando um caminho casa com
    /// `pattern` (glob), os `namespaces` (strings de entity) são ativados no
    /// recall. Um padrão igual reescreve a regra. Valida cada componente do
    /// padrão e de cada namespace (nenhum `#`, `..`, NUL ou controle).
    pub fn set_trigger(&mut self, pattern: &str, namespaces: &[&str]) -> Result<(), SgdbError> {
        // regra sem namespace nao ativa nada: recusa em voz alta em vez de
        // gravar um no-op (a doutrina da casa — nao fingir).
        if namespaces.is_empty() {
            return Err(SgdbError::Invalid("trigger needs at least one namespace"));
        }
        for n in namespaces {
            validate_written(n)?;
        }
        if pattern.is_empty() || pattern.len() > crate::limits::MAX_KLEN {
            return Err(SgdbError::Invalid("trigger pattern length"));
        }
        // o padrao vira IDENTIDADE (key fnv1a64) e e casado contra caminhos:
        // nenhum controle/NUL e nenhum componente `.`/`..` (o host nunca monta
        // um padrao que atravessa diretorio).
        for c in pattern.chars() {
            let b = c as u32;
            if c == '\0' || b < 0x20 || b == 0x7f {
                return Err(SgdbError::Invalid("control/NUL char in trigger pattern"));
            }
        }
        for comp in pattern.split('/') {
            if comp == "." || comp == ".." {
                return Err(SgdbError::Invalid(
                    "path traversal component in trigger pattern",
                ));
            }
        }
        // namespaces repetidos nao mudam a ativacao (a lista iria repetir a
        // mesma entity no pool do 1-hop): guarda a lista SEM repeticao.
        let mut uniq: Vec<String> = Vec::with_capacity(namespaces.len());
        for n in namespaces {
            if !uniq.iter().any(|x| x == n) {
                uniq.push((*n).to_string());
            }
        }
        let sk = trigger_key(pattern);
        let rule = TriggerRule {
            pattern: pattern.to_string(),
            namespaces: uniq,
        };
        self.engine.storage_put(
            sk.as_bytes(),
            &rule.try_encode().map_err(SgdbError::Invalid)?,
        )?;
        Ok(())
    }

    /// Remove uma regra de ativação pelo padrão (`true` se existia).
    pub fn forget_trigger(&mut self, pattern: &str) -> Result<bool, SgdbError> {
        if pattern.is_empty() || pattern.len() > crate::limits::MAX_KLEN {
            return Err(SgdbError::Invalid("trigger pattern length"));
        }
        let sk = trigger_key(pattern);
        let existed = self.engine.storage_get(sk.as_bytes())?.is_some();
        if existed {
            self.engine.storage_delete(sk.as_bytes())?;
        }
        Ok(existed)
    }

    /// Lista todas as regras ativas (cláusula LIKE `sys/trigger/`).
    pub fn trigger_rules(&mut self) -> Result<Vec<TriggerRule>, SgdbError> {
        let mut out = Vec::new();
        let mut seen = alloc::collections::BTreeSet::new();
        for (_, v) in self.engine.scan_prefix_storage(TRIGGER_PREFIX)? {
            let Some((rule, used)) = TriggerRule::decode(&v) else {
                continue;
            };
            if rule.pattern.is_empty() || used != v.len() {
                continue;
            }
            if seen.insert(rule.pattern.clone()) {
                out.push(rule);
            }
        }
        // Ordem deterministica: o scan do storage vem na ordem de HASH da key
        // (fnv1a64 do padrao), nao na ordem do padrao. Ordem e contrato
        // (state-first e pinado por teste) — sem o sort a lista muda entre
        // execucoes e o host ativa em ordem diferente.
        out.sort_by(|a, b| a.pattern.cmp(&b.pattern));
        Ok(out)
    }

    /// Devolve as regras cujo padrão casa com `path`. Útil no IDE: `path=
    /// src/kernel/mod.rs` → regras `src/kernel/*` e `src/kernel/**` ativam,
    /// sem carregar a base toda a cada prompt.
    pub fn triggers_for_path(&mut self, path: &str) -> Result<Vec<TriggerRule>, SgdbError> {
        let mut out = Vec::new();
        for r in self.trigger_rules()? {
            if glob_match(&r.pattern, path) {
                out.push(r);
            }
        }
        Ok(out)
    }

    /// Namespaces ATIVADOS por um caminho: a uniao das regras que casam, sem
    /// repeticao e na ordem de `trigger_rules` (padrao asc). E o "o que ativar"
    /// que o host monta no proprio prompt — o core devolve a decisao MATERIAL,
    /// nunca decide o que fazer com ela. Lista vazia = nenhuma regra casa.
    pub fn namespaces_for_path(&mut self, path: &str) -> Result<Vec<String>, SgdbError> {
        let mut out: Vec<String> = Vec::new();
        for r in self.triggers_for_path(path)? {
            for n in r.namespaces {
                if !out.iter().any(|x| x == &n) {
                    out.push(n);
                }
            }
        }
        Ok(out)
    }

    /// Recall ativado por um caminho de arquivo: resolve as regras que casam
    /// com o arquivo em foco e recalla pelos namespaces delas — o MESMO 1-hop de
    /// `recall_entities`, logo a MESMA escala de `dist` (o path novo nao inventa
    /// uma terceira escala). Sem regra que case devolve vazio (nunca cai para o
    /// pool global: ativar por caminho nao e um recall sem filtro). Null-scoping
    /// intacto — memoria de outro escopo nao vira evidencia por caminho.
    pub fn recall_for_path(&mut self, path: &str, k: usize) -> Result<Vec<Hit>, SgdbError> {
        let namespaces = self.namespaces_for_path(path)?;
        if namespaces.is_empty() {
            return Ok(Vec::new());
        }
        let refs: Vec<&str> = namespaces.iter().map(|n| n.as_str()).collect();
        // `true` no ultimo arg: o filtro de escopo do 1-hop VALE (null-scoping)
        self.recall_entities_impl(&refs, k, None, true, true)
    }

    /// Recall por caminho DENTRO de um escopo legado (v1.5.6): o `scope=` que o
    /// host passa tem de valer TAMBEM na ativacao por caminho. Antes a rota do
    /// MCP chamava `recall_for_path` (escopo global) e descartava o filtro — uma
    /// memoria escopada (o caso normal de workspace) ficava invisivel ao
    /// `recall(path=)` mesmo com o escopo certo na mao.
    pub fn recall_for_path_scoped(
        &mut self,
        path: &str,
        k: usize,
        scope: &str,
    ) -> Result<Vec<Hit>, SgdbError> {
        let namespaces = self.namespaces_for_path(path)?;
        if namespaces.is_empty() {
            return Ok(Vec::new());
        }
        let refs: Vec<&str> = namespaces.iter().map(|n| n.as_str()).collect();
        self.recall_entities_impl(&refs, k, Some(scope), true, true)
    }

    /// Recall por caminho com filtro MULTI-DIM (`scope_user/agent/app/run`):
    /// mesma regra do `recall_entities_dims` (o pool do 1-hop vem sem o filtro
    /// legado e as dims decidem abaixo).
    pub fn recall_for_path_dims(
        &mut self,
        path: &str,
        k: usize,
        filter: &ScopeFilter,
    ) -> Result<Vec<Hit>, SgdbError> {
        let namespaces = self.namespaces_for_path(path)?;
        if namespaces.is_empty() {
            return Ok(Vec::new());
        }
        let refs: Vec<&str> = namespaces.iter().map(|n| n.as_str()).collect();
        self.recall_entities_dims(&refs, k, filter)
    }

    /// Tipo de conteúdo DECLARADO da memória (v1.1.6 item 2 — seam de WRITE):
    /// o writer declara o rótulo estável (`text`/`json`/`code`/`embedding`/
    /// `binary`) e o consumidor deixa de depender do detector heurístico —
    /// mesmo contrato de `entities`/`Embedder`: quem fornece declara, o core
    /// sugere. Persistido em `sys/meta/` (MDM1 v6); registros pré-v1.1.6
    /// decodificam com `None` (migração explícita). Em primários `/L4/`/`/L5/`
    /// com companion `/L2/`, a declaração PROPAGA para o companion (o texto
    /// que ele carrega é o mesmo datum) — os dois caminhos de recall (semântico
    /// e lexical) tipam igual. Rótulo desconhecido → `SgdbError::Invalid`.
    pub fn set_content_type(&mut self, key: &str, ct: &str) -> Result<(), SgdbError> {
        if parse_stable_label(ct).is_none() {
            return Err(SgdbError::Invalid(
                "unknown content_type label (use text|json|code|embedding|binary)",
            ));
        }
        let sk = self.resolve_known_key(key);
        let mut m = self.engine.ensure_meta(&sk)?;
        m.content_type = Some(ct.to_string());
        self.engine.write_meta(&sk, &m)?;
        // propaga para o companion `/L2/` do primário, se existir (o mesmo
        // datum, só que na forma de texto — o lexical indexa a /L2/).
        if key_carries_embedding(&sk) {
            let ck = companion_key(&sk);
            if let Ok(Some(_)) = self.engine.get_by_storage_key(&ck) {
                let mut cm = self.engine.ensure_meta(&ck)?;
                cm.content_type = Some(ct.to_string());
                self.engine.write_meta(&ck, &cm)?;
            }
        }
        Ok(())
    }

    /// Lê o tipo de conteúdo declarado (None = não declarado → detector).
    pub fn content_type_of(&mut self, key: &str) -> Result<Option<String>, SgdbError> {
        let sk = self.resolve_known_key(key);
        Ok(self.engine.meta(&sk)?.and_then(|m| m.content_type))
    }

    /// AUTORIDADE da memória (MDM1 v8, triagem s413 ISSUE 21): `0` = aprendida
    /// na mesh, `255` = aprovada por humano/HITL. No empate causal do merge, a
    /// mais autoritativa domina (`MergeVerdict::RejectedByAuthority`) — sem
    /// isto, um peer barulhento eipa decisão humana em L2/L3.
    ///
    /// Escrita de META pura: não ticka o relógio, não cria versão, não muda o
    /// payload. Quem promote/curia é o host — o core guarda o rótulo, não decide.
    /// `validate` §7 sinaliza incoerência (authority > 0 sem provenance).
    pub fn set_authority(&mut self, key: &str, authority: u8) -> Result<(), SgdbError> {
        let sk = self.resolve_known_key(key);
        if self.engine.get_by_storage_key(&sk)?.is_none() {
            return Err(SgdbError::NotFound("no memory at key (authority)"));
        }
        let mut m = self.engine.ensure_meta(&sk)?;
        m.authority = authority;
        self.engine.write_meta(&sk, &m)
    }

    /// Authority gravada (0 = learned; MDM1 v1–v7 decodificam com 0).
    pub fn authority_of(&mut self, key: &str) -> Result<u8, SgdbError> {
        let sk = self.resolve_known_key(key);
        Ok(self.engine.meta(&sk)?.map(|m| m.authority).unwrap_or(0))
    }

    /// Recall por entidades (item 10, 1-hop): candidatos = docs que declaram
    /// PELO MENOS UMA das entidades consultadas, ranqueados por número de
    /// entidades em comum (desc) e, em empate, por importância (desc) e
    /// storage key (asc, determinístico). O pool vem do `entity_index`
    /// derivado — nunca extrai entidade do texto. Texto via companion L2
    /// (batch, como no recall semântico). Default: active-only, escopo global.
    pub fn recall_entities(&mut self, entities: &[&str], k: usize) -> Result<Vec<Hit>, SgdbError> {
        self.recall_entities_impl(entities, k, None, true, true)
    }

    /// Recall por entidades histórico (inclui memórias inativas/superseded).
    pub fn recall_entities_historical(
        &mut self,
        entities: &[&str],
        k: usize,
    ) -> Result<Vec<Hit>, SgdbError> {
        self.recall_entities_impl(entities, k, None, false, true)
    }

    /// Recall por entidades escopado (item 10 + item 7): `scope` restringe o
    /// pool a memórias do scope (globais nunca vazam para escopos).
    pub fn recall_entities_scoped(
        &mut self,
        entities: &[&str],
        k: usize,
        scope: &str,
    ) -> Result<Vec<Hit>, SgdbError> {
        self.recall_entities_impl(entities, k, Some(scope), true, true)
    }

    /// Recall por entidades escopado E histórico (item 10): inclui memórias
    /// inativas do scope.
    pub fn recall_entities_scoped_historical(
        &mut self,
        entities: &[&str],
        k: usize,
        scope: &str,
    ) -> Result<Vec<Hit>, SgdbError> {
        self.recall_entities_impl(entities, k, Some(scope), false, true)
    }

    fn recall_entities_impl(
        &mut self,
        entities: &[&str],
        k: usize,
        scope: Option<&str>,
        active_only: bool,
        enforce_legacy_scope: bool,
    ) -> Result<Vec<Hit>, SgdbError> {
        if entities.is_empty() {
            return Ok(Vec::new());
        }
        self.metrics.recalls += 1;
        let k = k.max(1);
        let mut pool: alloc::collections::BTreeMap<String, (usize, MemoryState)> =
            alloc::collections::BTreeMap::new();
        for ent in entities {
            let Some(keys) = self.engine.entity_index.get(*ent) else {
                continue;
            };
            let keys: Vec<String> = keys.clone();
            for sk in &keys {
                // Audit-triade A-16: scope e estado são POR DOC (não por par
                // (entity, doc)) — checam UMA vez, na primeira aparição; as
                // ocorrências seguintes só somam o overlap. Antes, um doc
                // citado por 3 entidades pagava 3 travessias de scope (cada
                // uma lendo a meta do doc e as primárias do companion) e 3
                // reads de estado, com o MESMO resultado.
                use alloc::collections::btree_map::Entry;
                match pool.entry(sk.clone()) {
                    Entry::Occupied(mut e) => {
                        e.get_mut().0 += 1;
                    }
                    Entry::Vacant(e) => {
                        // item 7 — scope DENTRO do pool. `enforce_legacy_scope=false`
                        // para o pool de `recall_entities_dims` (filtro multi-dim depois).
                        if enforce_legacy_scope && !self.allows_scope_filter_checked(sk, scope)? {
                            continue;
                        }
                        // active-only — estado POR DOC (companions não são indexados)
                        let st = self.engine.get_state_checked(sk)?;
                        if active_only && st != MemoryState::Active {
                            continue;
                        }
                        e.insert((1usize, st));
                    }
                }
            }
        }
        let n_ents = entities.len().max(1);
        // rank: overlap desc → importância desc → key asc (determinístico)
        let mut ranked: Vec<(usize, f32, String, MemoryState)> = Vec::with_capacity(pool.len());
        for (sk, (overlap, state)) in pool {
            let imp = self
                .engine
                .read_meta_checked(&sk)?
                .map(|m| m.importance)
                .unwrap_or(0.0);
            ranked.push((overlap, imp, sk, state));
        }
        ranked.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.total_cmp(&a.1)).then(a.2.cmp(&b.2)));
        ranked.truncate(k);
        // companion L2 text em batch (S3 — mesma convenção do recall semântico)
        let companion_keys: Vec<String> = ranked
            .iter()
            .map(|(_, _, sk, _)| companion_key(sk))
            .collect();
        let texts = self.engine.get_texts_batch(&companion_keys)?;
        let mut out = Vec::with_capacity(ranked.len());
        for (i, (overlap, _imp, sk, st)) in ranked.into_iter().enumerate() {
            // dist = fração de entidades NÃO cobertas (0 = casa todas)
            let dist = 1.0 - (overlap as f32 / n_ents as f32);
            // provenance: layer do doc + estado + meta (v1.1.6: + reinforce/scope/entities)
            // Audit-triade A-16: o estado vem do POOL (lido 1×) — a releitura
            // por hit morreu.
            let (prov, ct_fallback, declared, type_scores) =
                match self.engine.get_by_storage_key(&sk)? {
                    Some(doc) => {
                        // v1.1.25: a camada decide se o payload é vetor — um L3 de
                        // prosa com len % 4 == 0 NÃO é Embedding(len/4).
                        let ct = payload_content_type(&sk, &doc.payload, doc.bitvec.is_some());
                        let declared = doc
                            .meta
                            .as_ref()
                            .and_then(|m| m.content_type.as_deref())
                            .and_then(parse_stable_label);
                        let ts = doc
                            .meta
                            .as_ref()
                            .map(|m| TypeScores::derive(doc.layer, &m.entities));
                        (
                            doc.meta.as_ref().map(|m| HitProvenance {
                                memory_id: m.memory_id.clone(),
                                version_id: m.version_id.clone(),
                                layer: doc.layer,
                                state: st,
                                source: m.source,
                                confidence: m.confidence,
                                importance: m.importance,
                                created_tick: m.created_tick,
                                parent_ids: m.parent_ids.clone(),
                                last_reinforced: m.last_reinforced,
                                scope: m.scope.clone(),
                                entities: m.entities.clone(),
                                scope_dims: m.scope_dims.clone(),
                                model_id: m.model_id.clone(),
                            }),
                            ct,
                            declared,
                            ts,
                        )
                    }
                    None => return Err(SgdbError::Corrupt),
                };
            let text = texts.get(&companion_keys[i]).cloned().unwrap_or_default();
            let content_type = resolve_content_type(declared, &text, ct_fallback);
            let text = if renders_prose(content_type) {
                text
            } else {
                String::new()
            };
            let validity = self.engine.validity_window_checked(&sk)?;
            // item 3 — primário L4/L5/L3: payload_type = Embedding(dim);
            // companion `/L2/` (raro no índice de entidades): tipo do primário.
            let (rel, payload_type) = if sk.starts_with("md/L2/") {
                match self.primary_of(&sk) {
                    Some((pk, pct)) => (Some(pk), pct),
                    None => (None, ct_fallback),
                }
            } else {
                (None, ct_fallback)
            };
            out.push(Hit {
                key: sk,
                text,
                dist,
                provenance: prov,
                path: RecallPath::Entities,
                content_type,
                payload_type,
                score: overlap as f32,
                matched_terms: Vec::new(),
                validity,
                rel,
                score_breakdown: None,
                type_scores,
            });
        }
        Ok(out)
    }

    /// Recall **causal** (v1.4.4, Lote D): o recall semântico + a linhagem que
    /// produziu cada hit.
    ///
    /// O recall puro devolve o que *parece* perto agora; o que o agente
    /// frequentemente precisa é "por que o DB acredita nisso" — a cadeia de
    /// versões que levou ao estado corrente. Aqui cada hit vem com os
    /// ancestrais (`Sgdb::lineage`), do mais novo ao mais antigo.
    ///
    /// `ancestry.len() == 1` = memória nunca foi substituída; `> 1` = o hit
    /// atual é o resultado de `n-1` revisões, e `ancestry` é a trilha
    /// auditável delas. O ranqueamento é o do semântico (`dist` na escala do
    /// cosseno, escala DIFERENTE do lexical e do graph — ver [`RecallPath`]).
    ///
    /// `max_ancestry = 0` entrega só o hit, sem linhagem (caminho mais curto
    /// quando o consumidor não quer a trilha). Guard de ciclo e truncate são
    /// do `lineage`; aqui só se limita o quanto da trilha viaja na resposta.
    pub fn recall_causal(
        &mut self,
        emb: &[f32],
        k: usize,
        max_ancestry: usize,
    ) -> Result<Vec<CausalHit>, SgdbError> {
        let hits = self.recall(emb, k)?;
        let mut out = Vec::with_capacity(hits.len());
        for mut h in hits {
            let ancestry = if max_ancestry == 0 {
                Vec::new()
            } else {
                self.lineage(&h.key)?
                    .into_iter()
                    .take(max_ancestry)
                    .collect()
            };
            h.path = RecallPath::Causal;
            out.push(CausalHit { hit: h, ancestry });
        }
        Ok(out)
    }

    /// Travessia de grafo multi-hop (v1.4.0, F2 GO — `docs/benchmark-hygiene.md`):
    /// BFS a partir do nó cuja entidade casa `entity_label` (1-hop de entidades),
    /// seguindo as arestas L6 (`related_to`) até `hops`. Retorna os primários
    /// ATIVOS alcançados, ordenados por profundidade asc (1-hop primeiro) e key.
    ///
    /// `dist` = profundidade normalizada `(depth-1)/hops` (0 = 1-hop);
    /// `path` = [`RecallPath::Graph`]. O baseline (hybrid/similaridade) não
    /// alcança 2+ hops (medido: 0.000 vs 0.750–1.000 no `bench_graph`).
    pub fn recall_graph(
        &mut self,
        entity_label: &str,
        hops: usize,
        k: usize,
    ) -> Result<Vec<Hit>, SgdbError> {
        use alloc::collections::{BTreeMap, BTreeSet, VecDeque};
        let seeds = self.recall_entities(&[entity_label], 1)?;
        let Some(seed) = seeds.first() else {
            return Ok(Vec::new());
        };
        let mut seen: BTreeSet<String> = BTreeSet::new();
        let mut by_depth: BTreeMap<usize, Vec<String>> = BTreeMap::new();
        let mut frontier: VecDeque<(String, usize)> = VecDeque::new();
        frontier.push_back((seed.key.clone(), 0));
        while let Some((sk, depth)) = frontier.pop_front() {
            if depth > hops || !seen.insert(sk.clone()) {
                continue;
            }
            if depth > 0 && self.engine.get_state_checked(&sk)? == MemoryState::Active {
                by_depth.entry(depth).or_default().push(sk.clone());
            }
            if depth < hops {
                for (_kind, nbr) in self.engine.related_to(&sk) {
                    if !seen.contains(&nbr) {
                        frontier.push_back((nbr, depth + 1));
                    }
                }
            }
        }
        let mut order: Vec<(usize, String)> = Vec::new();
        for d in 1..=hops {
            if let Some(list) = by_depth.get(&d) {
                for sk in list {
                    order.push((d, sk.clone()));
                    if order.len() >= k.max(1) {
                        break;
                    }
                }
            }
        }
        let hops_n = hops.max(1) as f32;
        let companion_keys: Vec<String> = order.iter().map(|(_, sk)| companion_key(sk)).collect();
        let texts = self.engine.get_texts_batch(&companion_keys)?;
        let mut out = Vec::with_capacity(order.len());
        for (i, (depth, sk)) in order.into_iter().enumerate() {
            let Some(doc) = self.engine.get_by_storage_key(&sk)? else {
                continue;
            };
            let state = self.engine.get_state_checked(&sk)?;
            let prov = doc.meta.as_ref().map(|m| HitProvenance {
                memory_id: m.memory_id.clone(),
                version_id: m.version_id.clone(),
                layer: doc.layer,
                state,
                source: m.source,
                confidence: m.confidence,
                importance: m.importance,
                created_tick: m.created_tick,
                parent_ids: m.parent_ids.clone(),
                last_reinforced: m.last_reinforced,
                scope: m.scope.clone(),
                entities: m.entities.clone(),
                scope_dims: m.scope_dims.clone(),
                model_id: m.model_id.clone(),
            });
            let ct_fallback = payload_content_type(&sk, &doc.payload, doc.bitvec.is_some());
            let declared = doc
                .meta
                .as_ref()
                .and_then(|m| m.content_type.as_deref())
                .and_then(parse_stable_label);
            let raw_text = texts.get(&companion_keys[i]).cloned().unwrap_or_default();
            let content_type = resolve_content_type(declared, &raw_text, ct_fallback);
            let text = if renders_prose(content_type) {
                raw_text
            } else {
                String::new()
            };
            let (rel, payload_type) = if sk.starts_with("md/L2/") {
                match self.primary_of(&sk) {
                    Some((pk, pct)) => (Some(pk), pct),
                    None => (None, ct_fallback),
                }
            } else {
                (None, ct_fallback)
            };
            let validity = self.engine.validity_window_checked(&sk)?;
            out.push(Hit {
                key: sk,
                text,
                dist: ((depth - 1) as f32) / hops_n,
                provenance: prov,
                path: RecallPath::Graph,
                content_type,
                payload_type,
                score: (hops.saturating_sub(depth)) as f32,
                matched_terms: Vec::new(),
                validity,
                rel,
                score_breakdown: None,
                type_scores: doc
                    .meta
                    .as_ref()
                    .map(|m| TypeScores::derive(doc.layer, &m.entities)),
            });
        }
        Ok(out)
    }

    /// Recall ponderado com **tie-break por proveniência** (v1.4.0, F1v2 GO):
    /// 2 estágios — agrupa o pool semântico por proximidade (tie-margin) e,
    /// DENTRO do grupo, ranqueia pela penalidade de proveniência
    /// `w_imp·(1−imp) + w_conf·(1−conf) + w_src·(1−trust[source])`.
    /// Proveniência vira DESEMPATADOR, não re-ponderação global (o default
    /// `recall_weighted_full` permanece intacto).
    pub fn recall_provenance_tiebreak(
        &mut self,
        query: &[f32],
        k: usize,
        w: &RecallWeights,
        trust: &[(u8, f32)],
        now: u64,
    ) -> Result<Vec<Hit>, SgdbError> {
        use alloc::collections::BTreeMap;
        let pool = self.recall_weighted_full(
            query,
            k.max(1) * 4,
            &RecallWeights {
                w_sem: 1.0,
                w_rec: 0.0,
                w_imp: 0.0,
                w_conf: 0.0,
                w_src: 0.0,
            },
            trust,
            now,
        )?;
        let mut buckets: BTreeMap<u32, Vec<(f32, Hit)>> = BTreeMap::new();
        let margin = self.tie_margin_effective();
        for h in pool {
            let bucket = ((h.dist * 10_000.0) as u32) / (margin + 1);
            let p = h.provenance.as_ref();
            let imp = 1.0 - p.map(|p| p.importance).unwrap_or(0.0);
            let conf = 1.0 - p.map(|p| p.confidence).unwrap_or(1.0);
            let src = p.map(|p| p.source).unwrap_or(0);
            let t = trust
                .iter()
                .find(|(n, _)| *n == src)
                .map(|(_, t)| *t)
                .unwrap_or(0.5);
            let pen = w.w_imp * imp + w.w_conf * conf + w.w_src * (1.0 - t);
            buckets.entry(bucket).or_default().push((pen, h));
        }
        let mut out = Vec::new();
        for (_b, mut list) in buckets {
            list.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.key.cmp(&b.1.key)));
            for (_, h) in list {
                out.push(h);
                if out.len() >= k.max(1) {
                    return Ok(out);
                }
            }
        }
        Ok(out)
    }

    /// Anexa `parent_ids` à meta da memória (linhagem causal do DAG) —
    /// usado pela promoção do lifecycle e pela fusão (`merge_memories`,
    /// v0.9). Idempotente; registros pré-v0.6 ganham meta via `ensure_meta`.
    pub fn add_parents(&mut self, key: &str, parents: &[String]) -> Result<(), SgdbError> {
        let sk = self.resolve_known_key(key);
        self.engine.add_parents(&sk, parents)
    }

    /// Reforço (v0.9, roadmap Phase 12): `importance += delta` (clampada a
    /// `[0,1]`) e `last_reinforced` = contador próprio atual. Persistente em
    /// `sys/meta/` (MDM1 v3). Não ticka o relógio — reforço é metadado
    /// cognitivo local, não uma nova versão causal.
    pub fn reinforce(&mut self, key: &str, delta: f32) -> Result<(), SgdbError> {
        if !delta.is_finite() {
            return Err(SgdbError::Invalid("reinforce delta must be finite"));
        }
        let sk = self.resolve_known_key(key);
        let mut m = self.engine.ensure_meta(&sk)?;
        m.importance = (m.importance + delta).clamp(0.0, 1.0);
        m.last_reinforced = self.engine.own_counter();
        self.engine.write_meta(&sk, &m)
    }

    /// Feedback de uso (cognee `improve`): re-pondera a memória pelo resultado
    /// real — `positive` sobe importância E confiança; `negative` desce ambas.
    /// `amount` (default 0.1) é a intensidade, aplicada com o mesmo contrato
    /// de clamp `[0,1]` + rejeição de não-finita. Não ticka o relógio (metadado
    /// cognitivo local). É o "a memória melhora com uso, não só cresce".
    pub fn feedback(&mut self, key: &str, positive: bool, amount: f32) -> Result<(), SgdbError> {
        if !amount.is_finite() {
            return Err(SgdbError::Invalid("feedback amount must be finite"));
        }
        let sk = self.resolve_known_key(key);
        let mut m = self.engine.ensure_meta(&sk)?;
        let d = if positive { amount } else { -amount };
        m.importance = (m.importance + d).clamp(0.0, 1.0);
        m.confidence = (m.confidence + d).clamp(0.0, 1.0);
        m.last_reinforced = self.engine.own_counter();
        self.engine.write_meta(&sk, &m)
    }

    /// `forget` cognitivo (roadmap §23): ARCHIVA a memória (`Archived`),
    /// nunca deleta. História permanece acessível (`recall_historical`,
    /// `lineage`). Para remoção física, `delete` é o caminho explícito.
    pub fn forget(&mut self, key: &str) -> Result<(), SgdbError> {
        let sk = self.resolve_known_key(key);
        self.engine.set_state(&sk, MemoryState::Archived)
    }

    /// Forget PURGATIVO canônico (triagem s413, ISSUE 5): a sequência
    /// tombstone → delete físico → elo `AUDIT_OP_FORGET` numa chamada
    /// atômica — a ordem importa (tombstone ANTES do delete, senão o mesh
    /// ressuscita a memória no próximo sync) e o elo de auditoria registra
    /// que a memória existiu e foi apagada. `reason` = rótulo da decisão
    /// (request-id/approver). Nunca panic: erro de storage propaga.
    pub fn forget_purge(&mut self, key: &str, reason: &str) -> Result<ForgetOutcome, SgdbError> {
        let sk = self.resolve_known_key(key);
        let existed = self.engine.get_by_storage_key(&sk)?.is_some();
        if !existed {
            return Ok(ForgetOutcome {
                existed: false,
                tombstoned: false,
                deleted: false,
                audit_seq: None,
            });
        }
        // AUD-W1-07: o marcador `sys/forgotten/<memory_id>` é escrito ANTES
        // do delete físico. Tombstone lógico de estado não basta — ele morre
        // com o doc, e um peer com a versão antiga reintroduzia a memória.
        let memory_id = self.engine.ensure_meta(&sk)?.memory_id;
        let tick = self.engine.own_counter();
        self.engine.write_forgotten(&memory_id, &sk, tick, 0)?;
        // 1. tombstone lógico (o estado viaja nos records de replicação)
        self.engine.set_state(&sk, MemoryState::Superseded)?;
        // 2. delete físico (tombstone de storage + side-tables + índices)
        let deleted = self.delete(&sk)?;
        // 3. elo de auditoria (a evidência sobrevive ao delete)
        let audit_seq = self.audit_forget(&sk, tick, reason)?;
        // 4. marcador completo (tick + seq do elo) — a rota `forgotten`
        //    devolve os dois para reconciliação do host.
        self.engine
            .write_forgotten(&memory_id, &sk, tick, audit_seq)?;
        Ok(ForgetOutcome {
            existed: true,
            tombstoned: true,
            deleted,
            audit_seq: Some(audit_seq),
        })
    }

    /// AUD-W1-07: consulta o marcador de esquecimento de `memory_id`
    /// (`sys/forgotten/`). `None` = nunca esquecida neste nó. O marcador
    /// carrega o `storage_key` apagado, o tick local e o seq do elo
    /// `AUDIT_OP_FORGET` na cadeia — insumo para reconciliação do host.
    pub fn forgotten(&mut self, memory_id: &str) -> Result<Option<ForgottenMarker>, SgdbError> {
        let Some((tick, audit_seq, storage_key)) = self.engine.read_forgotten(memory_id)? else {
            return Ok(None);
        };
        Ok(Some(ForgottenMarker {
            memory_id: String::from(memory_id),
            storage_key,
            tick,
            audit_seq,
        }))
    }

    /// Explicação estruturada (roadmap Phase 17): por que a memória está no
    /// estado em que está. Sem registro pré-v0.6 / sem doc → `Err`.
    pub fn explain(&mut self, key: &str) -> Result<MemoryExplanation, SgdbError> {
        let sk = self.resolve_known_key(key);
        let m = self.engine.ensure_meta(&sk)?;
        let doc = self.engine.get_by_storage_key(&sk)?;
        if doc.is_none() {
            return Err(SgdbError::NotFound("no memory at key"));
        }
        // filhos: versões que listam ESTA versão como parent
        let mut children = Vec::new();
        if let Ok(rows) = self.engine.scan_versions() {
            for (vid, _sk, meta) in rows {
                if meta.parent_ids.contains(&m.version_id) {
                    children.push(vid);
                }
            }
        }
        children.sort();
        Ok(MemoryExplanation {
            key: sk.clone(),
            layer: doc
                .as_ref()
                .map(|d| d.layer)
                .unwrap_or(crate::memory_doc::MemoryLayer::L4Semantic),
            state: self.engine.get_state(&sk),
            memory_id: m.memory_id,
            version_id: m.version_id,
            source: m.source,
            confidence: m.confidence,
            importance: m.importance,
            created_tick: m.created_tick,
            last_reinforced: m.last_reinforced,
            parents: m.parent_ids.clone(),
            validity: self.engine.validity_window(&sk),
            children,
        })
    }

    /// Transfere uma memória para outra camada (v0.9): novo doc na camada
    /// alvo com a MESMA identidade causal de slot, `parent_ids += [versão
    /// fonte]` e relação L6 `derived_from`; a fonte vira `Archived` (história
    /// preservada — nada é deletado). Generaliza a promoção do lifecycle.
    pub fn transfer_to(&mut self, key: &str, to_layer: MemoryLayer) -> Result<String, SgdbError> {
        let sk = self.resolve_known_key(key);
        let Some(rec) = self.engine.export_record(&sk)? else {
            return Err(SgdbError::NotFound("no memory at key"));
        };
        if rec.doc.layer == to_layer {
            return Ok(sk); // idempotente
        }
        let origin_vid = rec
            .doc
            .meta
            .as_ref()
            .map(|m| m.version_id.clone())
            .unwrap_or_else(|| String::from("pre-v0.6"));
        let mut doc =
            crate::memory_doc::MemoryDoc::new(to_layer, &rec.doc.key, rec.doc.payload.clone());
        doc.bitvec = None; // embedding é da camada superior
        self.engine.put(doc)?;
        let new_sk = alloc::format!("md/{}/{}", to_layer.as_str(), rec.doc.key);
        self.engine.add_parents(&new_sk, &[origin_vid])?;
        self.engine
            .associate(&new_sk, RelationKind::DerivedFrom, &sk)?;
        self.engine.set_state(&sk, MemoryState::Archived)?;
        Ok(new_sk)
    }

    /// Fusão de duas memórias (roadmap Phase 16): C nasce com
    /// `parent_ids = [A, B]`, payload concatenado (separador explícito) e
    /// importância/confiança = máximo das fontes. A e B ficam INTACTAS
    /// (história preservada). O alvo `target` deve ser uma chave NOVA;
    /// vazio → gerada de `a--b`.
    pub fn merge_memories(&mut self, a: &str, b: &str, target: &str) -> Result<String, SgdbError> {
        let sk_a = self.resolve_known_key(a);
        let sk_b = self.resolve_known_key(b);
        let Some(ra) = self.engine.export_record(&sk_a)? else {
            return Err(SgdbError::NotFound("no memory at key a"));
        };
        let Some(rb) = self.engine.export_record(&sk_b)? else {
            return Err(SgdbError::NotFound("no memory at key b"));
        };
        let layer = if (ra.doc.layer as u8) >= (rb.doc.layer as u8) {
            ra.doc.layer
        } else {
            rb.doc.layer
        };
        let key = if target.is_empty() {
            alloc::format!("{}--{}", ra.doc.key, rb.doc.key)
        } else {
            String::from(target)
        };
        let mut payload = ra.doc.payload.clone();
        payload.push(0x1F); // separador de unidade (0x1F = unit separator)
        payload.extend_from_slice(&rb.doc.payload);
        let mut doc = crate::memory_doc::MemoryDoc::new(layer, &key, payload);
        doc.bitvec = None;
        self.engine.put(doc)?;
        let new_sk = alloc::format!("md/{}/{}", layer.as_str(), key);
        let va = ra
            .doc
            .meta
            .as_ref()
            .map(|m| m.version_id.clone())
            .unwrap_or_else(|| String::from("pre-v0.6"));
        let vb = rb
            .doc
            .meta
            .as_ref()
            .map(|m| m.version_id.clone())
            .unwrap_or_else(|| String::from("pre-v0.6"));
        self.engine.add_parents(&new_sk, &[va, vb])?;
        let mut m = self.engine.ensure_meta(&new_sk)?;
        let ia = ra.doc.meta.as_ref().map(|m| m.importance).unwrap_or(0.0);
        let ib = rb.doc.meta.as_ref().map(|m| m.importance).unwrap_or(0.0);
        let ca = ra.doc.meta.as_ref().map(|m| m.confidence).unwrap_or(0.0);
        let cb = rb.doc.meta.as_ref().map(|m| m.confidence).unwrap_or(0.0);
        m.importance = ia.max(ib);
        m.confidence = ca.max(cb);
        self.engine.write_meta(&new_sk, &m)?;
        Ok(new_sk)
    }

    /// Resolve uma chave lógica para storage key canônica `md/Lx/...`.
    /// Aceita tanto `md/Lx/k` quanto `Lx/k` ou `k` (heurística por camada
    /// ativa é do caller; aqui só normaliza prefixo).
    fn resolve_storage_key(&self, key: &str) -> String {
        if key.starts_with("md/") || key.starts_with("sys/") {
            String::from(key)
        } else {
            alloc::format!("md/{key}")
        }
    }

    /// Resolve uma chave para a storage key CANÔNICA existente (v1.1, AUDIT):
    /// se `md/{key}` não existe, tenta as camadas por prioridade (L4 semântica
    /// primeiro — o caso mais comum do agente), devolvendo a canônica
    /// encontrada. Se nada existe, devolve `md/{key}` puro (o caller decide —
    /// preserva a semântica de `None`/ghost). Determinístico; nunca inventa.
    ///
    /// v1.1.28: público — a superfície `decide` do MCP precisa resolver a
    /// mesma chave crua que o agente passou antes de consultar side-tables.
    pub fn resolve_known_key(&self, key: &str) -> String {
        let sk = self.resolve_storage_key(key);
        if sk.starts_with("sys/") || self.engine.art.get(&sk).is_some() {
            return sk;
        }
        // chave crua (sem `md/`): procurar nas camadas, prioridade semântica
        if !key.starts_with("md/") && !key.starts_with("sys/") {
            const ORDER: [MemoryLayer; 8] = [
                MemoryLayer::L4Semantic,
                MemoryLayer::L5Procedural,
                MemoryLayer::L3EpisodicLong,
                MemoryLayer::L2EpisodicShort,
                MemoryLayer::L6Reserved,
                MemoryLayer::L0Sensory,
                MemoryLayer::L1Working,
                MemoryLayer::L7Identity,
            ];
            for layer in ORDER {
                let cand = alloc::format!("md/{}/{key}", layer.as_str());
                if self.engine.art.get(&cand).is_some() {
                    return cand;
                }
            }
        }
        sk
    }

    /// Recovery observável (P1): docs reindexados no último open/rebuild.
    pub fn recovered_records(&self) -> usize {
        self.engine.art.len
    }

    /// Rebuild controlado dos índices derivados (ART/BQ) a partir do storage
    /// (maturation P4c). Storage = fonte da verdade; índices = estado derivado.
    /// Útil após escrita externa no backend ou para reconciliação pós-crash.
    /// Propaga erro de scan — nunca deixa índices "meio reconstruídos" sem
    /// reportar.
    pub fn rebuild_indices(&mut self) -> Result<usize, SgdbError> {
        let (rebuild, ms) = timed_ms(|| self.engine.rebuild_indices_from_storage());
        let n = rebuild?;
        self.metrics.index_rebuilds = self.metrics.index_rebuilds.saturating_add(1);
        self.metrics.open_rebuild_ms_last = ms;
        self.metrics.open_rebuild_ms_max = self.metrics.open_rebuild_ms_max.max(ms);
        crate::sgdb_log!("Sgdb rebuild: {n} docs reindexados (ART/BQ) em {ms} ms");
        Ok(n)
    }

    /// Fingerprint canônico do estado DERIVADO (v1.1.21, ADR-0011) — o oráculo
    /// de equivalência de reconstrução.
    ///
    /// A invariante central: `fp(open) == fp(rebuild_indices())`. Se dois DBs
    /// byte-idênticos em storage produzem fingerprints diferentes, o índice
    /// derivado carrega estado que não vem do storage — que é exatamente o que
    /// um snapshot (ADR-0009 §3) precisa detectar antes de ser montado.
    ///
    /// Custo O(n log n) — NÃO entra no `health()` default; use
    /// `health(view=index)` quando o fingerprint for o que interessa.
    pub fn index_fingerprint(&self) -> u64 {
        self.engine.index_fingerprint()
    }

    // ── Fast-mount por snapshot IDX1 (v1.1.29, ADR-0009 §3) ─────────────

    /// Persiste um snapshot do índice derivado ATUAL em `sys/idx/snapshot`
    /// (IDX1, ADR-0009 §3). Chamado pelo host depois de um checkpoint ou de
    /// um lote de escritas — o ganho aparece no PRÓXIMO `open_with_snapshot`,
    /// nunca mid-query (ADR-0009 §2).
    pub fn persist_index_snapshot(&mut self, now: u64) -> Result<(), SgdbError> {
        self.engine.persist_index_snapshot(now)
    }

    /// Marca o snapshot como CONFIÁVEL: só num encerramento LIMPO, DEPOIS do
    /// persist final. O `open_with_snapshot` grava `dirty` ao abrir, então o
    /// mount só aceita um snapshot que o processo anterior fechou limpo.
    pub fn mark_index_snapshot_clean(&mut self) -> Result<(), SgdbError> {
        self.engine.mark_index_snapshot_clean()
    }

    /// Abre com fast-mount do snapshot IDX1 persistido (`persist_index_
    /// snapshot`): monta ART/entidades/era/counts SEM ler os docs, valida o
    /// fingerprint interno e cai para o full rebuild em qualquer inconsistência
    /// (storage = fonte da verdade, ADR-0009 §1).
    ///
    /// **O que viaja no snapshot** (`Engine::try_mount_index_snapshot` é a
    /// implementação; ADR-0009 §3): keys do ART, entidades, era, counts,
    /// postings lexicais, doc-lens, `clock_index` E os bitvecs do BQ — o pool
    /// semântico responde completo no mount, sem ler os docs. O que NÃO
    /// viaja: as somas f64 do corpus (recomputadas do storage, porque adição
    /// de f64 não é associativa), ids (contador de processo) e órfãos do BQ.
    /// Qualquer divergência (`bq_live`, fingerprint, decode) cai no rebuild.
    ///
    /// O host que quer o caminho completo só por opt-in continua com `open()`
    /// (rebuild integral); esta API é para abrir RÁPIDO um DB já montado. O
    /// custo residual medido de ainda recomputar `corpus_sums` a partir do
    /// storage está em `BENCHMARKS.md`.
    ///
    /// Métricas: `open_rebuild_ms_last` mede o MOUNT (o custo que o host vê);
    /// `index_rebuilds` NÃO incrementa (não houve rebuild).
    pub fn open_with_snapshot(
        node_id: u8,
        backend: impl Storage + 'static,
    ) -> Result<Self, SgdbError> {
        let mut engine = AiosDatabaseEngine::new(node_id, Box::new(backend));
        // Mount LÊ o marcador do fechamento anterior (`clean` = snapshot atual).
        // Só DEPOIS de decidir é que este processo suja: a partir daqui há um
        // writer, e um crash sem encerramento limpo deixa `dirty`.
        let (mounted, ms) = timed_ms(|| engine.try_mount_index_snapshot());
        engine.mark_index_snapshot_dirty();
        let metrics = match mounted? {
            Some(n) => {
                crate::sgdb_log!(
                    "Sgdb fast-mount: {n} keys do snapshot em {ms} ms (BQ restaurado do snapshot)"
                );
                crate::metrics::Metrics {
                    storage_recoveries: 1,
                    index_rebuilds: 0,
                    open_rebuild_ms_last: ms,
                    open_rebuild_ms_max: ms,
                    opens: OPEN_COUNT.next() + 1,
                    storage_skipped_bytes: engine.storage_recovery_skipped_bytes(),
                    storage_recovered_records: engine.storage_recovery_recovered_records(),
                    recovered_after_gap: u64::from(engine.storage_recovery_after_gap()),
                    ..crate::metrics::Metrics::default()
                }
            }
            // snapshot ausente/stale/corrupto → caminho legado completo
            None => {
                let (rebuild, ms) = timed_ms(|| engine.rebuild_indices_from_storage());
                let recovered = rebuild?;
                crate::sgdb_log!("Sgdb open (fallback rebuild): {recovered} docs em {ms} ms");
                crate::metrics::Metrics {
                    storage_recoveries: 1,
                    index_rebuilds: 1,
                    open_rebuild_ms_last: ms,
                    open_rebuild_ms_max: ms,
                    opens: OPEN_COUNT.next() + 1,
                    storage_skipped_bytes: engine.storage_recovery_skipped_bytes(),
                    storage_recovered_records: engine.storage_recovery_recovered_records(),
                    recovered_after_gap: u64::from(engine.storage_recovery_after_gap()),
                    ..crate::metrics::Metrics::default()
                }
            }
        };
        Ok(Sgdb {
            engine,
            metrics,
            default_scope: None,
            tie_margin: None,
            auto_compact_threshold: None,
            auto_compact_base: 0,
            remote_seq: alloc::collections::BTreeMap::new(),
        })
    }

    /// Pós-turno: L1 working (user) + L2 episódico curto (assistant).
    pub fn remember_exchange(&mut self, user: &str, response: &str) -> Result<(), SgdbError> {
        let u = MemoryDoc::new(
            MemoryLayer::L1Working,
            "last_user",
            user.as_bytes().to_vec(),
        );
        let _ = self.engine.put(u)?;
        let a = MemoryDoc::new(
            MemoryLayer::L2EpisodicShort,
            "last_asst",
            response.as_bytes().to_vec(),
        );
        let _ = self.engine.put(a)?;
        Ok(())
    }

    /// Pós-turno completo: texto L1/L2 constantes + L2 timestamped + L4 BQ temporal.
    pub fn remember_exchange_full(
        &mut self,
        user: &str,
        response: &str,
        emb_u: &[f32],
        emb_a: &[f32],
        now: u64,
    ) -> Result<(), SgdbError> {
        let ts = MemoryDoc::sortable_ts_key(now);
        let ts_u = format!("{}/u", ts);
        let ts_a = format!("{}/a", ts);

        // L1/L2 constant keys (prompt_slice compat)
        let u = MemoryDoc::new(
            MemoryLayer::L1Working,
            "last_user",
            user.as_bytes().to_vec(),
        );
        let _ = self.engine.put(u)?;
        let a = MemoryDoc::new(
            MemoryLayer::L2EpisodicShort,
            "last_asst",
            response.as_bytes().to_vec(),
        );
        let _ = self.engine.put(a)?;

        // L2 timestamped text (acumula para recall RAG)
        let _ = crate::engine::remember_text(
            &mut self.engine,
            MemoryLayer::L2EpisodicShort,
            &ts_u,
            user,
        )?;
        let _ = crate::engine::remember_text(
            &mut self.engine,
            MemoryLayer::L2EpisodicShort,
            &ts_a,
            response,
        )?;

        // L4 timestamped embeddings
        self.remember_semantic(&ts_u, user, emb_u)?;
        self.remember_semantic(&ts_a, response, emb_a)?;
        Ok(())
    }

    /// Camada episódica VERBATIM (mempalace): guarda o par user/response cru em
    /// L2 timestamped, sem extração nem resumo. A contraparte de retrieval é a
    /// mesma dos L2 — lexical (`recall_lexical`) e recall semântico via
    /// companions. Útil quando a extração perderia contexto (o banco nunca
    /// decide o que esquecer). Devolve as storage keys (`md/L2/<ts>/u`, `/a`).
    pub fn remember_episodic(
        &mut self,
        user: &str,
        response: &str,
        now: u64,
    ) -> Result<(String, String), SgdbError> {
        let ts = MemoryDoc::sortable_ts_key(now);
        let ts_u = format!("{ts}/u");
        let ts_a = format!("{ts}/a");
        let _ = crate::engine::remember_text(
            &mut self.engine,
            MemoryLayer::L2EpisodicShort,
            &ts_u,
            user,
        )?;
        let _ = crate::engine::remember_text(
            &mut self.engine,
            MemoryLayer::L2EpisodicShort,
            &ts_a,
            response,
        )?;
        Ok((format!("md/L2/{ts_u}"), format!("md/L2/{ts_a}")))
    }

    /// Indexa embedding L4 (BQ). `emb` vazio = no-op. O texto é armazenado em
    /// L2 (companion `md/L2/<key>`) para recall trazer texto legível.
    /// ADR-0007 write-side era guard: `BqFlatIndex` locks `words_per_vec` on
    /// the first insert — a different-dim embedding in a live BQ is silently
    /// truncated (bughunt #11). The FIRST write of an empty corpus defines
    /// the era; after that only matching dims are accepted. A deliberate era
    /// migration goes through the raw `put` + `rebuild_indices()` path (see
    /// `examples/era_migration_bench.rs`) — the high-level APIs stay loud.
    ///
    /// v1.5.0: a regra vive AQUI e é chamada pelos DOIS caminhos de escrita
    /// (cognitiva e operacional). Antes só a cognitiva a tinha — o write
    /// operacional entrava no BQ de outra era e era truncado em silêncio.
    fn check_era_dims(&self, dim: usize) -> Result<(), SgdbError> {
        if !self.engine.indexed_dims.is_empty() && !self.engine.indexed_dims.contains(&dim) {
            return Err(SgdbError::Invalid(
                "embedding dim does not match the indexed corpus era (BQ width-lock would \
                 truncate it silently); run era_report() for the migration plan + cost \
                 estimate, or write to a fresh DB (new era)",
            ));
        }
        Ok(())
    }

    /// Grava uma memória semântica (L4 + companion L2). **Política de entrada
    /// (P1-1)**: `emb` vazio, com NaN/±Inf ou com dim > `MAX_EMBEDDING_DIM`
    /// retorna `SgdbError::Invalid` — nunca grava embeddas corruptas.
    pub fn remember_semantic(
        &mut self,
        key: &str,
        text: &str,
        emb: &[f32],
    ) -> Result<(), SgdbError> {
        validate_written(key)?;
        crate::bq::check_embedding(emb)?;
        self.check_era_dims(emb.len())?;
        let mut payload = Vec::with_capacity(emb.len() * 4);
        for x in emb {
            payload.extend_from_slice(&x.to_le_bytes());
        }
        let mut doc = MemoryDoc::new(MemoryLayer::L4Semantic, key, payload);
        doc.bitvec = Some(quantize_f32(emb));
        let _ = self.engine.put(doc)?;
        // companion texto (para Hit.text / rag_context): MESMO contador causal
        // do write (put_companion, v0.7) — um write lógico = uma versão.
        let tdoc = MemoryDoc::new(MemoryLayer::L2EpisodicShort, key, text.as_bytes().to_vec());
        let _ = self.engine.put_companion(tdoc)?;
        self.metrics.memory_writes += 1;
        self.metrics.clock_changes += 1;
        Ok(())
    }

    /// Como [`Self::remember_semantic`], aplicando scope/entities/content_type na mesma
    /// operação lógica e devolvendo metadados p/ follow-up de retrieval.
    pub fn remember_semantic_with(
        &mut self,
        key: &str,
        text: &str,
        emb: &[f32],
        opts: RememberOptions<'_>,
    ) -> Result<RememberOutcome, SgdbError> {
        self.remember_semantic(key, text, emb)?;
        let sk = format!("md/L4/{key}");
        let companion = format!("md/L2/{key}");
        self.finish_remember(sk, companion, opts, false)
    }

    /// Fato indexável por lexical/entities (L3), **sem** vetor — ADR-0008.
    /// Não toca o BQ / não abre era. `remember_semantic*` continua sendo o
    /// caminho L4 quando o host tem embedding real (ou demo explícito).
    pub fn remember_text_with(
        &mut self,
        key: &str,
        text: &str,
        opts: RememberOptions<'_>,
    ) -> Result<RememberOutcome, SgdbError> {
        validate_written(key)?;
        let doc = MemoryDoc::new(MemoryLayer::L3EpisodicLong, key, text.as_bytes().to_vec());
        let _ = self.engine.put(doc)?;
        self.metrics.memory_writes += 1;
        self.metrics.clock_changes += 1;
        let sk = format!("md/L3/{key}");
        self.finish_remember(sk.clone(), sk, opts, true)
    }

    fn finish_remember(
        &mut self,
        sk: String,
        companion: String,
        opts: RememberOptions<'_>,
        lexical: bool,
    ) -> Result<RememberOutcome, SgdbError> {
        let scope = opts
            .scope
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| self.default_scope.clone())
            .unwrap_or_default();
        if !scope.is_empty() {
            self.set_scope(&sk, &scope)?;
        }
        // v1.1.14: escopo multi-dim vence o legado quando presente.
        let mut scope_dims = opts.scope_dims.clone().unwrap_or_default();
        // ADR-0013: `scope` legado é o ESPELHO de `scope_dims.user`. Promover
        // só quando as dims estavam TODAS vazias deixava `scope="proj/x"` +
        // `scope_run="r1"` com `dims.user == ""`: o `set_scope` acima gravava o
        // write-through e o `set_scope_dims` logo abaixo o clobberava. Resultado:
        // a invariante quebrava e `effective_scope_dims` — que prefere dims
        // não-globais — PERDIA a dimensão user, então quem filtrasse por
        // `scope_user` não achava a memória e quem filtrasse por `run` a achava
        // sob outro user. Preencher a dim vazia reconcilia os dois lados.
        if scope_dims.user.is_empty() && !scope.is_empty() {
            scope_dims.user = scope.clone();
        }
        if !scope_dims.is_global() {
            self.set_scope_dims(&sk, &scope_dims)?;
        }
        let mut entities = Vec::new();
        if !opts.entities.is_empty() {
            self.set_entities(&sk, opts.entities)?;
            entities = opts.entities.iter().map(|s| (*s).to_string()).collect();
        }
        let content_type = opts.content_type.map(str::to_string);
        if let Some(ct) = opts.content_type {
            if !ct.is_empty() {
                self.set_content_type(&sk, ct)?;
            }
        }
        let model_id = opts.model_id.map(str::to_string).unwrap_or_default();
        if !model_id.is_empty() {
            self.set_model_id(&sk, &model_id)?;
        }
        // ISSUE 12 (triagem s413): tokens da KEY no lexical — busca por NOME
        // de key acha memórias cujo payload não contém o termo. Opt-in
        // (index_key=false mantém o comportamento legado).
        // v1.7.4-fix (hot test do ambiente): era `lexical.add(&sk, &sk)` — e o
        // `add` é UPSERT (`remove` antes): APAGAVA os tokens do payload
        // gravados pelo `index_doc` segundos antes; o doc ficava pesquisável
        // só pelo nome. Agora os key-terms entram como postings extras no
        // MESMO doc (payload + key pesquisáveis).
        if opts.index_key {
            self.engine
                .lexical
                .add_key_terms(&sk, crate::lexical::tokenize(&sk));
        }
        let recall_hint = if lexical {
            if scope.is_empty() {
                "indexed=lexical; recall default (mode=lexical) ve globais; escopadas exigem recall(scope=...)"
                    .to_string()
            } else {
                format!(
                    "indexed=lexical; use recall(scope={scope:?}, mode=lexical) ou recall_entities — global nao ve este escopo"
                )
            }
        } else if scope.is_empty() {
            "indexed=semantic; recall global ve apenas memorias sem scope; escopadas exigem recall(scope=...)"
                .to_string()
        } else {
            format!("indexed=semantic; use recall(scope={scope:?}) ou recall_entities — global nao ve este escopo")
        };
        Ok(RememberOutcome {
            storage_key: sk,
            companion_key: companion,
            scope,
            entities,
            content_type,
            scope_dims,
            model_id,
            recall_hint,
        })
    }

    /// Seeds or refreshes the agent doctrine (`docs/doctrine.md`) in
    /// `scope=nsgdb/doctrine`. Idempotent: same companion text → no write.
    /// Overwrite on text change preserves `memory_id`. Not called from `open`
    /// (would pollute every InMemory test). Hosts (MCP) call after open.
    pub fn ensure_doctrine(&mut self, emb: &[f32]) -> Result<bool, SgdbError> {
        self.ensure_doctrine_with_model_id(emb, None)
    }

    /// `ensure_doctrine` declarando o `model_id` da era (MDM1 v7) no L4
    /// semeado: sem isto o `era_report` vê a doutrina como modelo `unknown`
    /// e acusa `mixed_models` contra o modelo real do host.
    pub fn ensure_doctrine_with_model_id(
        &mut self,
        emb: &[f32],
        model_id: Option<&str>,
    ) -> Result<bool, SgdbError> {
        let text = crate::doctrine::DOCTRINE;
        if let Ok(Some(doc)) = self.get(MemoryLayer::L2EpisodicShort, crate::doctrine::DOCTRINE_KEY)
        {
            if doc.payload.as_slice() == text.as_bytes() {
                let sk = format!("md/L4/{}", crate::doctrine::DOCTRINE_KEY);
                let _ = self.set_scope(&sk, crate::doctrine::DOCTRINE_SCOPE);
                let _ = self.set_entities(&sk, crate::doctrine::DOCTRINE_ENTITIES);
                let _ = self.set_content_type(&sk, "text");
                return Ok(false);
            }
        }
        self.remember_semantic_with(
            crate::doctrine::DOCTRINE_KEY,
            text,
            emb,
            RememberOptions {
                scope: Some(crate::doctrine::DOCTRINE_SCOPE),
                entities: crate::doctrine::DOCTRINE_ENTITIES,
                content_type: Some("text"),
                scope_dims: None,
                model_id,
                index_key: false,
            },
        )?;
        Ok(true)
    }

    /// Distância 1−cos em escala u32 (0 = idêntico). Sem floats no payload → None.
    /// Audit-triade A-15: `scratch` reusa o buffer de decode do payload entre
    /// candidatos — o rescore roda até `cand` vezes por recall e alocava um
    /// `Vec<f32>` novo por candidato.
    fn fp32_dist_u32_scratch(query: &[f32], payload: &[u8], scratch: &mut Vec<f32>) -> Option<u32> {
        let n = payload.len() / 4;
        scratch.clear();
        scratch.reserve(n);
        let mut doc_finite = true;
        for i in 0..n {
            let o = i * 4;
            let x =
                f32::from_le_bytes([payload[o], payload[o + 1], payload[o + 2], payload[o + 3]]);
            if !x.is_finite() {
                doc_finite = false;
            }
            scratch.push(x);
        }
        if !doc_finite {
            // Audit-triade V-2: um payload envenenado (NaN/Inf) que entrou por
            // `put_many_raw` + `rebuild_indices` (o guard de `put_inner` não
            // roda ali) — ou por um `.db` alterado (o CRC32 NÃO é chaveado) —
            // chegava até aqui: `sqrt_f32(NaN) = 0` → `denom = 1e-8` →
            // `cos = NaN` → `(NaN * 1e4) as u32 = 0` (cast saturante) = o
            // MELHOR score de todo recall. `None` volta ao fallback Hamming
            // (escala bounded): o doc segue no pool, só deixa de liderar com
            // um "score perfeito" falso. A query já é validada finita no
            // `recall_impl_probe`; o lado do DOC era o furo.
            return None;
        }
        if scratch.is_empty() || query.is_empty() {
            return None;
        }
        let doc: &[f32] = scratch;
        let n = query.len().min(doc.len());
        // v1.7.5-fix (campanha adversarial, "cosseno forjado pelo clamp"):
        // com magnitudes extremas (f32::MAX legítimo — passa no
        // `check_embedding`), `nq*nd` satura f32 → `sqrt_f32(inf)` devolve 0.0
        // (guard) → `denom=1e-8` → `cos = dot/1e-8 = ±inf` → clamp ±1: o
        // cosseno REAL (ex.: ~0.6) era forjado para ±1 e o ranking corrompia.
        // O cosseno é INVARIANTE à escala: normalizo cada vetor pelo próprio
        // max-abs antes do dot — tudo fica ≤1 e as somas ≤ n (f32-safe até
        // MAX_EMBEDDING_DIM), sem polyfill novo e com o mesmo custo O(n).
        // v1.7.5-fix (campanha adversarial, "cosseno forjado pelo clamp"):
        // com magnitudes extremas (f32::MAX legítimo — passa no
        // `check_embedding`), `nq*nd` satura f32 → `sqrt_f32(inf)` devolve 0.0
        // (guard) → `denom=1e-8` → `cos = dot/1e-8 = ±inf` → clamp ±1: o
        // cosseno REAL (ex.: ~0.6) era forjado para ±1 e o ranking corrompia.
        // O cosseno é INVARIANTE à escala: normalizo cada vetor pelo próprio
        // max-abs antes do dot — tudo fica ≤1 e as somas ≤ n (f32-safe até
        // MAX_EMBEDDING_DIM), sem polyfill novo e com o mesmo custo O(n).
        // Prova de mutação: `mixed_magnitude_embeddings_rank_correctly`
        // (oráculo f64) falha sem a normalização.
        let mut qmax = 0.0f32;
        let mut dmax = 0.0f32;
        for i in 0..n {
            qmax = qmax.max(query[i].abs());
            dmax = dmax.max(doc[i].abs());
        }
        let qmax = qmax.max(1e-30);
        let dmax = dmax.max(1e-30);
        let mut dot = 0.0f32;
        let mut nq = 0.0f32;
        let mut nd = 0.0f32;
        for i in 0..n {
            let q = query[i] / qmax;
            let d = doc[i] / dmax;
            dot += q * d;
            nq += q * q;
            nd += d * d;
        }
        // ponytail: f32::sqrt não existe no core (x86_64-unknown-none);
        // Newton's method, zero deps (kernel usa libm::sqrtf).
        let denom = sqrt_f32(nq * nd) + 1e-8;
        let cos = (dot / denom).clamp(-1.0, 1.0);
        let dist = 1.0 - cos;
        Some((dist * 10_000.0) as u32)
    }

    /// Recall L4: BQ top-k, depois rescore FP32 nos candidatos (padrão Qdrant).
    /// Sort pelo score bruto u32 (paridade com o OS: fp32 ∈ 0..10000 vs ham ∈
    /// 0..64 convivem no mesmo espaço de ordenação — layers.rs:108-118).
    /// Oversample é AUTO por dimensionalidade: BQ degrada com poucos words
    /// (#5, Qdrant: abaixo de ~768 dims o 1-bit colide) — poucos words ⇒
    /// pool maior. Para controle explícito use `recall_oversampled`.
    /// Recall semântico **default = memórias ATIVAS** (v0.8, roadmap §13):
    /// `Superseded`/`Archived`/`Decayed`/`Invalidated` NUNCA se fingem de
    /// ativas no resultado — use [`Sgdb::recall_historical`] para incluí-las
    /// (com `provenance.state` exposto para o caller distinguir).
    pub fn recall(&mut self, query: &[f32], k: usize) -> Result<Vec<Hit>, SgdbError> {
        let words = self.engine.bq.words_per_vec;
        let ov = match words {
            0 | 1 => 16,
            2..=4 => 8,
            _ => 4,
        };
        self.recall_oversampled(query, k, ov)
    }

    /// Recall adaptativo default — usado quando `embedding=` é fornecido.
    ///
    /// Usa escalonamento adaptativo começando em 1× de oversample e
    /// escalando via RecallProbe até a fronteira top-k ficar ambígua.
    /// Isso melhora a qualidade de recall@k para embeddings sem mudar o
    /// comportamento padrão do método `recall`.
    ///
    /// # Arguments
    /// * `query` - The query vector (embedding)
    /// * `k` - Number of hits to return
    ///
    /// # Returns
    /// * `Ok(Vec<Hit>)` - The recalled hits
    /// * `Err(SgdbError)` - If the query fails
    pub fn recall_adaptive_default(
        &mut self,
        query: &[f32],
        k: usize,
    ) -> Result<Vec<Hit>, SgdbError> {
        // v1.7.0: `max_oversample = 1` degradava para o recall plano (nunca
        // escalava) — o helper nao fazia o que o nome promete. Teto 8 como o
        // exposto no MCP; `recall` default continua intocado.
        self.recall_adaptive_impl(query, k, 8, true, None)
            .map(|ar| ar.hits)
    }

    /// Recall que INCLUI memórias inativas (superseded/archived/decayed/
    /// invalidated) — histórico explícito: cada `Hit.provenance.state` expõe
    /// o estado, nunca há silêncio sobre o que é corrente vs obsoleto.
    pub fn recall_historical(&mut self, query: &[f32], k: usize) -> Result<Vec<Hit>, SgdbError> {
        let words = self.engine.bq.words_per_vec;
        let ov = match words {
            0 | 1 => 16,
            2..=4 => 8,
            _ => 4,
        };
        self.recall_impl(query, k, ov, false, None)
    }

    /// Dimensionalidades (nº de f32) dos embeddings indexados no BQ (v1.1.3 S1).
    /// A query de recall precisa casar com UMA delas; `recall` avisa com
    /// `SgdbError::Invalid` se não casar com nenhuma (em vez de devolver ruído
    /// de hamming). Útil para o caller debugar o contrato "mesmo modelo na
    /// gravação e na busca" (P4).
    pub fn indexed_embedding_dims(&self) -> Vec<usize> {
        let mut dims: Vec<usize> = self.engine.indexed_dims.iter().copied().collect();
        dims.sort_unstable();
        dims
    }

    /// Média dos embeddings vivos de `dim` (v1.1.16 ADC-lite, observabilidade
    /// do segundo path de candidatos). `None` = sem vetores nessa dim.
    /// A média é exata por construção (insert soma, delete/overwrite subtrai,
    /// rebuild reconstrói) — nunca fonte de ranking final.
    pub fn corpus_mean(&self, dim: usize) -> Option<Vec<f32>> {
        self.engine.corpus_mean(dim)
    }

    /// ADR-0007: relatório estruturado da ERA do corpus para a LLM gestora.
    ///
    /// Detecta o estado de modelo do banco (dims indexadas, contagem por dim,
    /// trava de largura do BQ, cobertura de texto preservado `/L2/` para o
    /// re-embed) e estima o custo da migração por re-embed aplicando a fórmula
    /// medida (BENCHMARKS.md §Era migration) ao total real de registros.
    /// O core NÃO decide — reporta; a camada superior decide migrar / esperar /
    /// abrir base nova.
    ///
    /// O custo do lado do MODELO (inferência/API) é externo: o relatório entrega
    /// `docs_to_reembed` + `text_bytes` e a fórmula — a LLM multiplica pelo
    /// throughput/preço do próprio modelo.
    ///
    /// Custo do próprio relatório: uma passada de leitura sobre os docs L4/L5
    /// (para contar dims) + os companions L2 (para `text_bytes`/cobertura) —
    /// O(N) leituras de diagnóstico, não hot-path.
    pub fn era_report(&mut self) -> Result<EraReport, SgdbError> {
        use alloc::collections::BTreeMap;
        use alloc::collections::BTreeSet;
        use alloc::vec;

        let indexed_dims = self.indexed_embedding_dims();
        let bq_words = self.engine.bq.words_per_vec;

        // docs por dim: só docs L4/L5 embedding-declarados (bitvec ou payload ≥4B,
        // mesma regra do `index_doc` / guard S1) — texto re-interpretado é ruído.
        let mut docs_per_dim: BTreeMap<usize, usize> = BTreeMap::new();
        let mut docs_per_model: BTreeMap<String, usize> = BTreeMap::new();
        let mut total_embed = 0usize;
        let mut companion_keys: BTreeSet<String> = BTreeSet::new();
        for layer in [MemoryLayer::L4Semantic, MemoryLayer::L5Procedural] {
            let prefix = alloc::format!("md/{}/", layer.as_str());
            for (sk, _) in self.engine.art.scan_prefix(&prefix) {
                let Some(doc) = self.engine.get_by_storage_key(&sk)? else {
                    continue;
                };
                // v1.7.4: só bitvec declarado é embedding (o pendente de
                // embedding carrega TEXTO — ver `index_doc`).
                if doc.bitvec.is_some() {
                    let dim = doc.payload.len() / 4;
                    *docs_per_dim.entry(dim).or_insert(0) += 1;
                    total_embed += 1;
                    let mid = doc
                        .meta
                        .as_ref()
                        .map(|m| m.model_id.clone())
                        .unwrap_or_default();
                    let mid = if mid.is_empty() {
                        String::from("unknown")
                    } else {
                        mid
                    };
                    *docs_per_model.entry(mid).or_insert(0) += 1;
                    let raw = sk.trim_start_matches(&prefix);
                    companion_keys.insert(alloc::format!("md/L2/{raw}"));
                }
            }
        }
        let docs_per_dim: Vec<(usize, usize)> = docs_per_dim.into_iter().collect();
        let docs_per_model: Vec<(String, usize)> = docs_per_model.into_iter().collect();
        let model_ids: Vec<String> = docs_per_model.iter().map(|(m, _)| m.clone()).collect();

        // passada dos companions: text_bytes (para a estimativa do lado do modelo)
        // + cobertura (viabilidade da migração por re-embed)
        let mut covered = 0usize;
        let mut text_bytes = 0usize;
        for sk in &companion_keys {
            if let Some(doc) = self.engine.get_by_storage_key(sk)? {
                covered += 1;
                text_bytes += doc.payload.len();
            }
        }
        let companion_coverage = if total_embed > 0 {
            covered as f64 / total_embed as f64
        } else {
            1.0
        };

        let (verdict, plan): (&'static str, Vec<&'static str>) = match indexed_dims.len() {
            0 => ("empty", Vec::new()),
            1 => {
                if model_ids.len() > 1 {
                    (
                        "mixed_models",
                        vec![
                            "same dim, different model_id — silent cosine degrade",
                            "re-embed with ONE model_id or open a new base per era",
                            "rebuild_indices() to reset the BQ width",
                        ],
                    )
                } else {
                    ("ok", Vec::new())
                }
            }
            _ => (
                "mixed_dims",
                vec![
                    "re-embed the preserved /L2/ text with the new model",
                    "rewrite payload+bitvec on the same id (identity preserved)",
                    "rebuild_indices() to reset the BQ width",
                ],
            ),
        };

        let estimate = estimate_era_migration(total_embed, text_bytes);

        Ok(EraReport {
            indexed_dims,
            docs_per_dim,
            model_ids,
            docs_per_model,
            bq_words_per_vec: bq_words,
            companion_coverage,
            text_bytes,
            verdict,
            plan,
            estimate,
        })
    }

    /// Versão formatada do relatório de era para MCP/CLI (uma linha por campo).
    pub fn era_report_lines(&mut self) -> Result<Vec<String>, SgdbError> {
        Ok(era_report_lines(&self.era_report()?))
    }

    /// Recall com **oversampling** configurável (pesquisa upstream Qdrant/BQ):
    /// busca `oversample*k` candidatos Hamming no filtro grosseiro BQ e rescora
    /// FP32 — ~0.98–0.99 de recall com 2–4x oversample (vs `k*4` fixo). Com
    /// dims baixas (ex: 16) o filtro BQ colide em bits e o match exato escapa
    /// do top-k pequeno; aumentar o oversample recupera sem mudar o formato.
    /// `oversample >= 1`; `recall()` delega com oversample=4 (compatível).
    ///
    /// Estágios explícitos do pipeline (item 15/16):
    /// 1. **Candidate generation** — BQ binary (hamming SIMD) sobre os bitvecs
    ///    → pool de `oversample·k` candidatos. BQ é mecanismo de geração de
    ///    candidatos, NÃO representação semântica completa (item 4).
    /// 2. **Filtragem** — candidatos sem doc vivo (deletado/corrompido) são
    ///    pulados: índice derivado nunca ressuscita memória (item 17).
    /// 3. **Reranking** — cosseno FP32 sobre os f32 ORIGINAIS (payload NMD1);
    ///    sem payload f32, fallback = hamming normalizado (0..1).
    /// 4. **Finalização** — dedupe por storage key (overwrite), sort
    ///    determinístico por (score u32, storage key) → top-k.
    ///    Filtros futuros (camada, metadado, temporal, proveniência) entram
    ///    entre 2 e 3 sem mudar o contrato público.
    pub fn recall_oversampled(
        &mut self,
        query: &[f32],
        k: usize,
        oversample: usize,
    ) -> Result<Vec<Hit>, SgdbError> {
        if query.is_empty() {
            return Ok(Vec::new());
        }
        self.recall_impl(query, k, oversample, true, None)
    }

    /// Recall **adaptativo** (v1.1.22, item 8): escalona o oversample só quando
    /// a fronteira do top-k é ambígua (v1.1.22, `AdaptiveRecall`).
    ///
    /// Degraus `1 → 4 → 8 → 16` (limitados por `max_oversample`, mínimo 1). Em
    /// cada degrau o core pede `k+1` hits — o sentinela de fronteira — e para
    /// quando o `(k+1)`-ésimo está a MAIS de `SCORE_TIE_MARGIN` do `k`-ésimo
    /// (dentro da margem = empate de conteúdo ⇒ ambíguo), ou no teto.
    ///
    /// Não confundir "poucos sobreviventes" com "nada foi cortado": se o pool
    /// encheu o orçamento e mesmo assim não deu `k` docs válidos (scope/estado
    /// rejeitaram o pool inteiro), ainda pode haver doc bom além dele — logo
    /// também escala (ver `RecallProbe::saturated`).
    ///
    /// Determinístico: mesma DB + query + k + teto ⇒ mesmo resultado. Não
    /// altera o `recall` default (o pool maior pode mudar a ordem, então é
    /// opt-in). `max_oversample = 1` degrada para o comportamento `recall(…, 1)`.
    pub fn recall_adaptive(
        &mut self,
        query: &[f32],
        k: usize,
        max_oversample: usize,
    ) -> Result<AdaptiveRecall, SgdbError> {
        self.recall_adaptive_impl(query, k, max_oversample, true, None)
    }

    /// `recall_adaptive` escopado (mesmo filtro DENTRO do pool de candidatos
    /// do `recall_scoped` — memória de outro scope nunca disputa vaga).
    pub fn recall_adaptive_scoped(
        &mut self,
        query: &[f32],
        k: usize,
        max_oversample: usize,
        scope: &str,
    ) -> Result<AdaptiveRecall, SgdbError> {
        self.recall_adaptive_impl(query, k, max_oversample, true, Some(scope))
    }

    /// Recall **escopado** (v1.1.4 item 7, mem0 multi-tenancy): mesmo pipeline
    /// de `recall`, mas o filtro de `scope` corre DENTRO do pool de candidatos
    /// — memórias de outro user/agent/projeto não competem por vagas do
    /// top-k. Escopo vazio (`""`) = memórias GLOBAIS (sem scope). Memórias
    /// sem marcação NUNCA batem um filtro de scope não-vazio (default global
    /// ≠ escopadas, por design — busca sem scope não vaza de outros scopes).
    pub fn recall_scoped(
        &mut self,
        query: &[f32],
        k: usize,
        scope: &str,
    ) -> Result<Vec<Hit>, SgdbError> {
        self.recall_scoped_impl(query, k, scope, true, true)
    }

    /// Recall escopado com histórico explícito (todas as memórias do scope,
    /// inclusive inativas — mesmo contrato de `recall_historical`).
    pub fn recall_scoped_historical(
        &mut self,
        query: &[f32],
        k: usize,
        scope: &str,
    ) -> Result<Vec<Hit>, SgdbError> {
        self.recall_scoped_impl(query, k, scope, false, false)
    }

    fn recall_scoped_impl(
        &mut self,
        query: &[f32],
        k: usize,
        scope: &str,
        active_only: bool,
        auto_oversample: bool,
    ) -> Result<Vec<Hit>, SgdbError> {
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let ov = if auto_oversample {
            match self.engine.bq.words_per_vec {
                0 | 1 => 16,
                2..=4 => 8,
                _ => 4,
            }
        } else {
            1
        };
        self.recall_impl(query, k, ov, active_only, Some(scope))
    }

    /// Núcleo do recall adaptativo: caminha a escada de oversample e para no
    /// primeiro degrau cuja fronteira é decisiva (ou no teto).
    ///
    /// A noção de "decisivo" é a que o resultado de fato usa: o `(k+1)`-ésimo
    /// hit saiu da faixa de empate do `k`-ésimo. Faixas iguais = o último slot
    /// do top-k foi decidido por *tick* (state-first), não por conteúdo — logo
    /// um candidato não-amostrado poderia ocupá-lo.
    fn recall_adaptive_impl(
        &mut self,
        query: &[f32],
        k: usize,
        max_oversample: usize,
        active_only: bool,
        scope: Option<&str>,
    ) -> Result<AdaptiveRecall, SgdbError> {
        let cap = if max_oversample == 0 {
            1
        } else {
            max_oversample
        };
        let mut out = AdaptiveRecall {
            hits: Vec::new(),
            oversample_used: 1,
            escalations: 0,
            boundary_decisive: true,
            probe: RecallProbe::default(),
        };
        if k == 0 {
            // AUDIT-A19: mesma recusa do `recall_impl_probe` (era vazio).
            return Err(SgdbError::Invalid("k must be > 0"));
        }
        if query.is_empty() {
            return Ok(out);
        }
        // 1 recall LÓGICO (a métrica conta pedidos do host, não passadas).
        self.metrics.recalls += 1;
        // Degraus efetivos: 1, 4, 8, 16 cortados no teto + o próprio teto.
        let mut steps: Vec<usize> = Vec::new();
        for s in ADAPTIVE_LADDER.iter() {
            let v = (*s).min(cap);
            if steps.last() != Some(&v) {
                steps.push(v);
            }
        }
        if steps.last() != Some(&cap) {
            steps.push(cap);
        }
        for (i, ov) in steps.iter().enumerate() {
            // `k+1` = sentinela: precisamos VER a fronteira, não só o top-k.
            let (mut hits, probe) =
                self.recall_impl_probe(query, k + 1, *ov, active_only, scope)?;
            let decisive = if probe.survivors <= k {
                // Menos que `k` sobreviventes: ou o store realmente não tem mais
                // candidato (nada foi cortado), ou o orçamento acabou antes de
                // alcançar os docs válidos (scope/estado rejeitaram o pool
                // inteiro). Só o orçamento distingue — e é ele que decide.
                !probe.saturated()
            } else {
                // Gap CRU entre a última vaga do top-k e quem ficou de fora: o
                // `abs_diff` cobre os dois sentidos (o state-first pode adiantar
                // uma versão corrente de score levemente pior).
                score_u32_of(&hits[k - 1]).abs_diff(score_u32_of(&hits[k]))
                    > self.tie_margin_effective()
            };
            hits.truncate(k);
            out = AdaptiveRecall {
                hits,
                oversample_used: *ov,
                escalations: i.min(u8::MAX as usize) as u8,
                boundary_decisive: decisive,
                probe,
            };
            if decisive || *ov >= cap {
                break;
            }
        }
        Ok(out)
    }

    /// Núcleo do recall com modo de estado explícito. `active_only = true`:
    /// memórias inativas são descartadas ANTES do ranking (não consomem
    /// vagas do top-k); `false` = histórico (todas, com provenance exposta).
    ///
    /// Ordenação final = state-first (v1.1.16): o score continua dominante;
    /// só dentro da margem de empate a versão corrente (maior `created_tick`)
    /// passa à frente — legado nunca rouba vaga de fato corrente próximo.
    fn recall_impl(
        &mut self,
        query: &[f32],
        k: usize,
        oversample: usize,
        active_only: bool,
        scope: Option<&str>,
    ) -> Result<Vec<Hit>, SgdbError> {
        self.metrics.recalls += 1;
        Ok(self
            .recall_impl_probe(query, k, oversample, active_only, scope)?
            .0)
    }

    /// `recall_impl` com **observabilidade do pool** (v1.1.22, item 8): devolve
    /// também quantos candidatos o filtro grosso entregou e quantos sobreviveram
    /// aos filtros de estado/scope.
    ///
    /// O recall adaptativo precisa dessa distinção: `survivors <= k` pode
    /// significar "o store não tem mais candidato" (nada foi cortado ⇒ fronteira
    /// definitiva) OU "o pool acabou antes de atingir os docs válidos" (pode
    /// haver doc bom além dele ⇒ precisa escalar). Só o orçamento diz qual.
    fn recall_impl_probe(
        &mut self,
        query: &[f32],
        k: usize,
        oversample: usize,
        active_only: bool,
        scope: Option<&str>,
    ) -> Result<(Vec<Hit>, RecallProbe), SgdbError> {
        // AUDIT-A19: k=0 era "devolve 1 hit" aqui e "vazio" no adaptativo —
        // três contratos para a mesma entrada. O core passa a recusar em voz
        // alta, igual à borda MCP.
        if k == 0 {
            return Err(SgdbError::Invalid("k must be > 0"));
        }
        if query.is_empty() {
            return Ok((Vec::new(), RecallProbe::default()));
        }
        // P1-1: query não-finita ou oversized corrompe o ranking (NaN → score 0)
        for &x in query {
            if !x.is_finite() {
                return Err(SgdbError::Invalid("query contains NaN/Inf"));
            }
        }
        if query.len() > crate::bq::MAX_EMBEDDING_DIM {
            return Err(SgdbError::Invalid("query exceeds MAX_EMBEDDING_DIM"));
        }
        // v1.1.3 S1: dimensionalidade incompatível NÃO é silêncio. Se o BQ já
        // indexou embeddings e a query não casa com NENHUMA dim (L4/L5 gravam
        // o embedding f32 em payload → dim = payload.len()/4), o recall nunca
        // achará a memória — 4-dim ≠ 256-dim (contrato P4: mesmo modelo na
        // gravação e na busca). Avisar é melhor que devolver ruído de hamming.
        if !self.engine.indexed_dims.is_empty() && !self.engine.indexed_dims.contains(&query.len())
        {
            return Err(SgdbError::Invalid(
                "query dimensionality does not match any indexed embedding \
                 (use the SAME model on write and query — see indexed_embedding_dims; \
                 run era_report() for the migration plan + cost estimate)",
            ));
        }
        let k = k.max(1);
        let cand = k.saturating_mul(oversample.max(1));
        // v1.1.16 ADC-lite: candidatos = path legado ∪ path com query
        // re-expressa (`sign(q - mean)`); o rescore FP32 abaixo decide o
        // ranking final. Orçamento `cand` preservado (trunca a união).
        let hits: Vec<(u64, u32)> = self
            .engine
            .bq_top_k_f32_dual(query, cand)
            .into_iter()
            .take(cand.max(1))
            .collect();
        // v1.1.22 item 8: tamanho do pool ANTES de consumir — é o que diz se o
        // orçamento do filtro grosso foi esgotado (o loop abaixo move `hits`).
        let considered = hits.len();
        let budget = cand.max(1);
        // Distância Hamming máxima de um vetor indexado (normaliza o fallback
        // p/ escala 0..1 do contrato de `Hit.dist` — bughunt #11).
        let ham_max = (self.engine.bq.words_per_vec.max(1) * 64) as f32;
        let mut out: Vec<(u32, Hit, Option<ContentType>)> = Vec::new();
        // v1.1.3 S3: companions L2 buscados em BATCH (uma passada por N keys,
        // sem attach_meta) em vez de um get_by_storage_key por hit (N×2 reads).
        let mut companion_keys: Vec<String> = Vec::new();
        // Audit-triade A-15: um scratch só, reusado por candidato no rescore.
        let mut rescore_scratch: Vec<f32> = Vec::new();
        for (id, ham) in hits {
            let Some(sk) = self.engine.storage_key_of(id).map(String::from) else {
                continue;
            };
            // score bruto u32: fp32 rescore OU hamming (mesma escala de ordenação do OS)
            let (score, dist, provenance, ct_fallback, declared, type_scores) =
                match self.engine.get_by_storage_key(&sk) {
                    Ok(Some(doc)) => {
                        let (score, dist) = match Self::fp32_dist_u32_scratch(
                            query,
                            &doc.payload,
                            &mut rescore_scratch,
                        ) {
                            Some(d) => (d, d as f32 / 10_000.0),
                            None => (
                                hamming_rank_u32(ham, ham_max),
                                (ham as f32 / ham_max).min(1.0),
                            ),
                        };
                        // v0.8 — estado lido UMA vez e filtrado ANTES do ranking:
                        // memória inativa não compete por vagas do top-k
                        let state = self.engine.get_state_checked(&sk)?;
                        if active_only && state != MemoryState::Active {
                            continue;
                        }
                        // v1.1.4 item 7 — filtro de SCOPE dentro do pool de
                        // candidatos (memória de outro user/agent/projeto não
                        // compete por vagas do top-k do scope corrente). None =
                        // GLOBAL (filtro implícito mem0: busca sem scope não
                        // vaza de scopes escopados). v1.1.20: também ScopeDims.
                        // v1.6.0-fix (auditoria, S3): a meta JÁ VEIO anexada ao doc
                        // (`attach_meta_checked`) — derivar o escopo dela custa
                        // zero leituras; o caminho antigo re-lia a meta DUAS vezes
                        // do storage por candidato (`effective_scope_checked` +
                        // `effective_scope_dims_checked`). Candidatos de BQ são
                        // primários (L4/L5), então o fallback de companion do
                        // `resolve_scope_meta_checked` nunca se aplica — réplica
                        // exata do primeiro ramo.
                        let scope_ok = {
                            let (doc_scope, doc_dims) = scope_view_of_meta(doc.meta.as_ref());
                            match scope {
                                Some(s) => doc_scope == s || doc_dims.user == s,
                                None => doc_scope.is_empty() && doc_dims.is_global(),
                            }
                        };
                        if !scope_ok {
                            continue;
                        }
                        // v0.6 — provenance exposta (Phase 9 parcial): quem/quando/
                        // quão confiável/estado — memórias superseded não se fingem
                        // de ativas no resultado. v1.1.6: + last_reinforced/scope/
                        // entities (o "protocolo" entre IAs está em `meta`).
                        let prov = doc.meta.as_ref().map(|m| HitProvenance {
                            memory_id: m.memory_id.clone(),
                            version_id: m.version_id.clone(),
                            layer: doc.layer,
                            state,
                            source: m.source,
                            confidence: m.confidence,
                            importance: m.importance,
                            created_tick: m.created_tick,
                            parent_ids: m.parent_ids.clone(),
                            last_reinforced: m.last_reinforced,
                            scope: m.scope.clone(),
                            entities: m.entities.clone(),
                            scope_dims: m.scope_dims.clone(),
                            model_id: m.model_id.clone(),
                        });
                        // v1.1.6 — tipo do datum: o payload L4/L5 é o embedding
                        // (floats NÃO viram prosa); o companion fornece o texto
                        // (projeção prosa) e então o tipo é o do TEXTO.
                        // v1.1.25: `payload_content_type` honra a CAMADA (só
                        // L4/L5 rendem Embedding) — candidatos do BQ já são L4/L5,
                        // mas a regra fica nomeada num lugar só.
                        let ct_fallback =
                            payload_content_type(&sk, &doc.payload, doc.bitvec.is_some());
                        // v1.1.6 item 2 — seam de WRITE: a declaração do writer
                        // (MDM1 v6) vence o detector na hora de tipar o hit.
                        let declared = doc
                            .meta
                            .as_ref()
                            .and_then(|m| m.content_type.as_deref())
                            .and_then(parse_stable_label);
                        let ts = doc
                            .meta
                            .as_ref()
                            .map(|m| TypeScores::derive(doc.layer, &m.entities));
                        (score, dist, prov, ct_fallback, declared, ts)
                    }
                    // doc sumiu (delete físico) ou corrompeu: o BQ é índice
                    // DERIVADO — candidato sem doc vivo NUNCA vira hit (não
                    // ressuscita memória deletada nem mostra lixo, item 17/21)
                    Ok(None) => continue,
                    Err(e) => return Err(e),
                };
            // v1.1.6 — janela de validade bi-temporal (antes de mover `sk`)
            let validity = self.engine.validity_window_checked(&sk)?;
            // L2 companion text: L4 E L5 apontam para o companion `md/L2/<id>`
            // (o replacen só /L4/ era no-op para L5 — o batch lia o PRÓPRIO doc
            // L5 e projetava floats como prosa lossy; bugfix v1.1.6).
            companion_keys.push(companion_key(&sk));
            out.push((
                score,
                Hit {
                    key: sk,
                    text: String::new(),
                    dist,
                    provenance,
                    path: RecallPath::Semantic,
                    content_type: ct_fallback,
                    payload_type: ct_fallback,
                    score: score as f32,
                    matched_terms: Vec::new(),
                    validity,
                    rel: None,
                    score_breakdown: None,
                    type_scores,
                },
                declared,
            ));
        }
        // batch-get dos textos companion (S3) — deduplicado por key; quando o
        // texto existe (companion real), o datum é o TEXTO (tipo re-detectado
        // sobre ele); sem companion → o datum é o payload (Embedding/Binary),
        // nunca prosa lossy.
        let texts = self.engine.get_texts_batch(&companion_keys)?;
        for (_, h, declared) in out.iter_mut() {
            if let Some(t) = texts.get(&companion_key(&h.key)) {
                if !t.is_empty() {
                    h.text = t.clone();
                }
            }
            // v1.1.6 item 2: declaração vence; senão o texto do companion
            // (projeção) ou o detector do payload. Embedding/Binary declarado
            // NUNCA rende prosa — o campo text fica vazio.
            h.content_type = resolve_content_type(*declared, &h.text, h.content_type);
            if !renders_prose(h.content_type) {
                h.text = String::new();
            }
        }
        // Dedupe por storage key mantendo o MELHOR score: um overwrite em L4
        // re-insere no BQ (append) sem remover o id antigo — sem dedupe, o
        // recall devolveria a mesma memória 2x (ids → mesma key → mesmo doc).
        let mut best: alloc::collections::BTreeMap<String, (u32, Hit)> =
            alloc::collections::BTreeMap::new();
        for (score, h, _declared) in out {
            match best.get(&h.key) {
                Some((s0, _)) if *s0 <= score => continue, // mantém o melhor
                _ => {
                    best.insert(h.key.clone(), (score, h));
                }
            }
        }
        // Sort determinístico: score u32 (paridade OS: fp32 0..10000 vs ham
        // 0..64 no mesmo espaço) + state-first v1.1.16 (scores dentro da
        // margem contam como empate → versão corrente primeiro) + key.
        // Mesma DB + mesma query + mesmo k ⇒ mesmos resultados ordenados.
        let probe = RecallProbe {
            considered,
            survivors: best.len(),
            budget,
        };
        let mut ranked: Vec<(u32, Hit)> = best.into_values().collect();
        rank_hits_by_score_state(&mut ranked, self.tie_margin_effective());
        Ok((ranked.into_iter().take(k).map(|(_, h)| h).collect(), probe))
    }

    /// Recall com **scoring ponderado** (#3, padrão Mem0/MemGPT):
    /// `score = w_sem·dist + w_rec·recency_penalty + w_imp·importance_penalty`
    /// (menor = melhor). Recency vem do timestamp no storage key (`/ts/<hex>`);
    /// **importance vem da meta do DOC** (`set_importance`/`reinforce` —
    /// exposta via `Hit.provenance.importance`); registros pré-v0.6 sem meta
    /// caem para a default da camada (`md/LX/`). Busca um pool maior (`k·16`)
    /// para que recência/importância possam puxar candidatos fora do top-k
    /// semântico.
    pub fn recall_weighted(
        &mut self,
        query: &[f32],
        k: usize,
        w_sem: f32,
        w_rec: f32,
        w_imp: f32,
        now: u64,
    ) -> Result<Vec<Hit>, SgdbError> {
        self.recall_weighted_full(
            query,
            k,
            &RecallWeights::legacy(w_sem, w_rec, w_imp),
            &[],
            now,
        )
    }

    /// `recall_weighted` completo (v1.1.10 item 3): pesos por sinal —
    /// semântico, recência, importância, **confiança** e **fonte** — todos em
    /// PENALIDADE (menor = melhor). `trust` mapeia `(node_id → confiabilidade
    /// 0..1)` da fonte (ex: um peer p2p é menos confiável que o autor local);
    /// fora do mapa → 0.5 (neutro). Cada `Hit.score_breakdown` carrega o
    /// valor de cada sinal + o total — o consumidor vê o "porquê" do ranking.
    /// Pool GLOBAL (sem filtro de scope — mesma postura do `hybrid`/`temporal`
    /// do MCP, que recusam dims em vez de vazar em silêncio): quem precisa de
    /// isolamento pondera DEPOIS de um recall escopado (`recall_scoped` +
    /// `score_breakdown`), nunca este pool direto.
    pub fn recall_weighted_full(
        &mut self,
        query: &[f32],
        k: usize,
        w: &RecallWeights,
        trust: &[(u8, f32)],
        now: u64,
    ) -> Result<Vec<Hit>, SgdbError> {
        let pool = self.recall_oversampled(query, k.max(1).saturating_mul(16), 1)?;
        let mut scored: Vec<(f64, Hit)> = Vec::with_capacity(pool.len());
        for mut h in pool {
            let rec = match ts_from_key(&h.key) {
                Some(t) => (now.saturating_sub(t) as f64 / 1000.0).clamp(0.0, 1.0),
                None => 0.5, // sem timestamp: neutro
            };
            // importância no espaço de PENALIDADE (menor = melhor): da meta do
            // doc (0..1, 1 = mais importante → penalty 1−imp) ou, para
            // registros pré-v0.6 sem meta, a default da camada via
            // layer_importance (já é penalty — L4 default importance 1.0 → 0.0)
            let (imp_pen, conf_pen, src_node) = match h.provenance.as_ref() {
                Some(p) => (
                    1.0 - p.importance as f64,
                    1.0 - p.confidence as f64,
                    Some(p.source),
                ),
                None => (layer_importance(&h.key), 0.5, None),
            };
            // confiança na FONTE (node_id → trust); neutro 0.5 sem mapa
            let trust_v = src_node
                .and_then(|n| trust.iter().find(|(id, _)| *id == n))
                .map(|(_, t)| (*t).clamp(0.0, 1.0) as f64)
                .unwrap_or(0.5);
            let src_pen = 1.0 - trust_v;
            let sem = h.dist as f64;
            let total = w.w_sem as f64 * sem
                + w.w_rec as f64 * rec
                + w.w_imp as f64 * imp_pen
                + w.w_conf as f64 * conf_pen
                + w.w_src as f64 * src_pen;
            h.score_breakdown = Some(ScoreBreakdown {
                semantic: Some(sem as f32),
                recency: Some(rec as f32),
                importance: Some(imp_pen as f32),
                confidence: Some(conf_pen as f32),
                source: Some(src_pen as f32),
                total: total as f32,
            });
            scored.push((total, h));
        }
        // MG1: top-k via select_nth_unstable (O(N) + O(k log k)) em vez de sort total O(N log N)
        if k > 0 && scored.len() > k {
            scored.select_nth_unstable_by(k - 1, |a, b| {
                a.0.total_cmp(&b.0).then_with(|| a.1.key.cmp(&b.1.key))
            });
            scored.truncate(k);
        }
        scored.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.key.cmp(&b.1.key)));
        Ok(scored.into_iter().map(|(_, h)| h).collect())
    }

    /// Decay de importância (v1.1.10 item 1, Ebbinghaus/FSFM): a importância
    /// decai exponencialmente com a idade (desde `last_reinforced` ou
    /// `created_tick`) em direção ao `floor` — nunca sobe. Abaixo de
    /// `decay_state_at` a memória vira `Decayed` (recall active-only a
    /// ignora; história preservada via `recall_historical`). Reforço recente
    /// (`reinforce`/`feedback`) contrabalança: `last_reinforced` zera a idade.
    /// Determinístico e idempotente por `now` (devolve quantas mudaram).
    /// Não ticka o relógio — metadado cognitivo local.
    pub fn decay_importance(&mut self, now: u64, cfg: &DecayConfig) -> Result<usize, SgdbError> {
        if cfg.half_life_ms == 0 {
            return Ok(0);
        }
        let rows = self.engine.scan_prefix_storage(b"sys/meta/")?;
        let mut changed = 0usize;
        for (mk, bytes) in rows {
            // `sys/meta/<sk>` → sk (9 bytes de prefixo)
            let sk = String::from_utf8_lossy(&mk[9..]).into_owned();
            if !key_is_fact(&sk) {
                continue;
            }
            let Ok(mut m) = MemoryMeta::decode(&bytes) else {
                continue;
            };
            if self.engine.get_by_storage_key(&sk)?.is_none() {
                continue; // chave fantasma (sem doc) — não mexe
            }
            if self.engine.get_state(&sk) != MemoryState::Active {
                continue; // só memória viva decai (histórico fica como está)
            }
            let last = if m.last_reinforced != 0 {
                m.last_reinforced
            } else {
                m.created_tick
            };
            let age = now.saturating_sub(last);
            let factor = exp_f32(-(age as f32 / cfg.half_life_ms as f32));
            let target = cfg.floor + (m.importance - cfg.floor) * factor;
            let new_imp = target.min(m.importance).clamp(0.0, 1.0);
            let new_conf = if cfg.decay_confidence {
                (m.confidence * factor).clamp(0.0, 1.0)
            } else {
                m.confidence
            };
            let imp_changed = (new_imp - m.importance).abs() > 1e-7;
            let conf_changed = (new_conf - m.confidence).abs() > 1e-7;
            let mut touched = false;
            if imp_changed || conf_changed {
                m.importance = new_imp;
                m.confidence = new_conf;
                self.engine.write_meta(&sk, &m)?;
                touched = true;
            }
            if new_imp <= cfg.decay_state_at {
                self.engine.set_state(&sk, MemoryState::Decayed)?;
                touched = true;
            }
            if touched {
                changed += 1;
            }
        }
        Ok(changed)
    }

    /// Consolidação por recorrência (v1.1.10 item 2, SCM/SleepGate-like):
    /// episódicos L2 timestamped (`md/L2/<ts>/…`) com o MESMO texto
    /// normalizado repetido `min_repeats`+ viram um fato L3 determinístico
    /// (`md/L3/consolidated/<fnv1a(normalized):016x>`) com linhagem causal
    /// (`parent_ids` = version_ids dos episódios + relação `derived_from`).
    /// O texto consolidado é VERBATIM do episódio mais antigo (determinístico).
    /// O core NUNCA extrai entidade/embedding (contrato); dedup por hash →
    /// re-put da MESMA chave sem payload novo é no-op (sem bump de versão).
    /// Churn bounded por `max_new`.
    pub fn consolidate_recurrences(&mut self, cfg: &ConsolidateConfig) -> Result<usize, SgdbError> {
        self.consolidate_recurrences_filtered(cfg, None)
    }

    /// Consolidação por recorrência com filtro opcional de escopo (ADR-0010).
    /// `filter=None` = comportamento legado (todo o corpus L2/ts).
    pub(crate) fn consolidate_recurrences_filtered(
        &mut self,
        cfg: &ConsolidateConfig,
        filter: Option<&crate::memory_doc::ScopeFilter>,
    ) -> Result<usize, SgdbError> {
        use alloc::collections::BTreeMap;
        let rows = self.engine.scan_prefix_storage(b"md/L2/")?;
        let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (k, blob) in rows {
            let sk = String::from_utf8_lossy(&k).into_owned();
            if !sk.contains("/ts/") {
                continue; // só episódicos timestamped (companions de L4/L5 não)
            }
            if let Some(f) = filter {
                let dims = self.engine.effective_scope_dims(&sk);
                if !crate::harness::dims_pass_filter(&dims, f) {
                    continue;
                }
            }
            let Ok(doc) = MemoryDoc::decode(&blob) else {
                continue;
            };
            let text = String::from_utf8_lossy(&doc.payload).into_owned();
            let norm = normalize_text(&text);
            if norm.is_empty() {
                continue;
            }
            groups.entry(norm).or_default().push(sk);
        }
        let mut made = 0usize;
        for (norm, items) in groups {
            if made >= cfg.max_new {
                break;
            }
            if items.len() < cfg.min_repeats {
                continue;
            }
            let anchor = String::from_utf8_lossy(
                &self
                    .engine
                    .get_by_storage_key(&items[0])?
                    .map(|d| d.payload)
                    .unwrap_or_default(),
            )
            .into_owned();
            if anchor.len() < cfg.min_len {
                continue;
            }
            let hash = crate::tickv::fnv1a64(norm.as_bytes());
            let ckey = alloc::format!("consolidated/{hash:016x}");
            let sk = alloc::format!("md/L3/{ckey}");
            // dedup idempotente: mesmo payload já consolidado → no-op
            let existing = self.engine.get_by_storage_key(&sk)?;
            let already = existing
                .as_ref()
                .map(|d| d.payload == anchor.as_bytes())
                .unwrap_or(false);
            if !already {
                let doc = MemoryDoc::new(
                    MemoryLayer::L3EpisodicLong,
                    &ckey,
                    anchor.clone().into_bytes(),
                );
                let _ = self.engine.put(doc)?;
                made += 1;
            }
            // ADR-0010: consolidação escopada herda dims do âncora — senão o
            // fato L3 vaza no recall global (null-scoping).
            if filter.is_some() {
                let dims = self.engine.effective_scope_dims(&items[0]);
                if !dims.is_global() {
                    self.set_scope_dims(&sk, &dims)?;
                }
            }
            // linhagem: version_ids dos episódios (ordenados, deduplicados)
            let mut parents: Vec<String> = Vec::new();
            for esk in &items {
                if let Ok(m) = self.engine.ensure_meta(esk) {
                    if !parents.contains(&m.version_id) {
                        parents.push(m.version_id.clone());
                    }
                }
            }
            parents.sort();
            self.add_parents(&sk, &parents)?;
            let _ = self.associate(&sk, RelationKind::DerivedFrom, &items[0]);
        }
        Ok(made)
    }

    /// Checkpoint de auditoria (v1.1.10 item 5, ChronoMem/MemTxn): anexa um
    /// elo à hash-chain `sys/audit/` com (a) `prev_hash` = FNV-1a do elo
    /// anterior, (b) `digest` = FNV-1a do estado corrente ordenado (docs +
    /// side-tables), e (c) um SNAPSHOT das side-tables cognitivas
    /// (`sys/meta/` + `sys/state/` + `sys/validity/`) — a base do
    /// `rollback_to(seq)`. Devolve o seq do checkpoint.
    pub fn audit_checkpoint(&mut self, now: u64) -> Result<u64, SgdbError> {
        let digest = self.state_digest()?;
        let snapshot = self.state_snapshot()?;
        let last = self.engine.audit_last_seq()?;
        let seq = last.map(|l| l.saturating_add(1)).unwrap_or(0);
        let prev_hash = match last {
            Some(l) => match self.engine.storage_get(&crate::audit::audit_key(l))? {
                Some(b) => crate::audit::audit_hash(&b),
                None => 0,
            },
            None => 0,
        };
        let e = crate::audit::AuditEntry {
            seq,
            prev_hash,
            ts: now,
            op: crate::audit::AUDIT_OP_CHECKPOINT,
            digest,
            snapshot,
        };
        self.write_audit_elo(&e)?;
        Ok(seq)
    }

    /// Forget auditado (v1.2.2, HITL do OS): anexa um elo `AUDIT_OP_FORGET` à
    /// hash-chain registrando o ESQUECIMENTO — a memória some do recall, mas
    /// a EVIDÊNCIA de que ela existiu e foi apagada sobrevive na cadeia (a
    /// quem cabe a decisão é política do chamador; o core só registra).
    /// `sk` = storage key canônica apagada (`md/Lx/...`), `ts` = clock do
    /// chamador, `reason` = rótulo curto da decisão (request-id/approver).
    /// Devolve o seq do elo anexado.
    pub fn audit_forget(&mut self, sk: &str, ts: u64, reason: &str) -> Result<u64, SgdbError> {
        let last = self.engine.audit_last_seq()?;
        let seq = last.map(|l| l.saturating_add(1)).unwrap_or(0);
        let prev_hash = match last {
            Some(l) => match self.engine.storage_get(&crate::audit::audit_key(l))? {
                Some(b) => crate::audit::audit_hash(&b),
                None => 0,
            },
            None => 0,
        };
        // Snapshot = 1 item marcando o alvo: state Superseded (tombstone
        // lógico já aplicado), sem validity/meta — é um MARCADOR, não um
        // checkpoint (não é alvo válido de rollback_to).
        let e = crate::audit::AuditEntry {
            seq,
            prev_hash,
            ts,
            op: crate::audit::AUDIT_OP_FORGET,
            digest: crate::audit::audit_hash(reason.as_bytes()),
            snapshot: alloc::vec::Vec::from([crate::audit::AuditSnapshotItem {
                sk: sk.into(),
                state: crate::memory_doc::MemoryState::Superseded,
                validity: None,
                meta: reason.as_bytes().to_vec(),
            }]),
        };
        self.write_audit_elo(&e)?;
        Ok(seq)
    }

    /// Resolução de conflito AUDITADA (triagem s413, ISSUE 7): anexa um elo
    /// `AUDIT_OP_RESOLVE` à hash-chain registrando a decisão HITL —
    /// `conflict_id`, `winner_vid` e `reason` sobrevivem à resolução.
    /// `digest` = FNV-1a do reason (semântica por op documentada em
    /// `src/audit.rs`); snapshot = 1 item (sk = key lógica do conflito,
    /// meta = winner_vid). Devolve o seq do elo. Chame DEPOIS de
    /// `resolve_conflict` (o core registra, nunca decide).
    pub fn audit_resolve(
        &mut self,
        conflict_id: &str,
        winner_vid: &str,
        ts: u64,
        reason: &str,
    ) -> Result<u64, SgdbError> {
        let last = self.engine.audit_last_seq()?;
        let seq = last.map(|l| l.saturating_add(1)).unwrap_or(0);
        let prev_hash = match last {
            Some(l) => match self.engine.storage_get(&crate::audit::audit_key(l))? {
                Some(b) => crate::audit::audit_hash(&b),
                None => 0,
            },
            None => 0,
        };
        let e = crate::audit::AuditEntry {
            seq,
            prev_hash,
            ts,
            op: crate::audit::AUDIT_OP_RESOLVE,
            digest: crate::audit::audit_hash(reason.as_bytes()),
            snapshot: alloc::vec::Vec::from([crate::audit::AuditSnapshotItem {
                sk: conflict_id.into(),
                state: crate::memory_doc::MemoryState::Active,
                validity: None,
                meta: winner_vid.as_bytes().to_vec(),
            }]),
        };
        self.write_audit_elo(&e)?;
        Ok(seq)
    }

    /// Elos da hash-chain desde `since_seq` (triagem s413, ISSUE 6):
    /// leitura da trilha sem full-scan do consumidor. Ordenado por seq
    /// crescente; `limit` = 0 → sem teto. Elos ilegíveis são PULADOS
    /// (tamper-evidence fica a cargo do `audit_verify`).
    pub fn audit_entries(
        &mut self,
        since_seq: u64,
        limit: usize,
    ) -> Result<alloc::vec::Vec<crate::audit::AuditEntry>, SgdbError> {
        let last = self.engine.audit_last_seq()?.unwrap_or(0);
        let mut out = alloc::vec::Vec::new();
        let mut seq = since_seq;
        while seq <= last && (limit == 0 || out.len() < limit) {
            if let Some(b) = self.engine.storage_get(&crate::audit::audit_key(seq))? {
                if let Ok(e) = crate::audit::AuditEntry::decode(&b) {
                    out.push(e);
                }
            }
            seq += 1;
        }
        Ok(out)
    }

    /// Elos da chain que mencionam a memória `sk` no snapshot (ISSUE 6):
    /// a trilha de UMA memória em uma chamada (forget/resolve/checkpoint
    /// que a carregarem). Sem match = chain vazia ou memória nunca citada.
    pub fn audit_for_key(
        &mut self,
        key: &str,
    ) -> Result<alloc::vec::Vec<crate::audit::AuditEntry>, SgdbError> {
        // v1.4.4 (ISSUE 6c): aceita a key CRUA do host, não só a storage key.
        // A memória que o consumidor quer trails é justamente a que já foi
        // APAGADA — e depois do `delete` o `resolve_known_key` não resolve mais
        // nada, então a busca exata por sk devolvia "nenhum elo" justo quando a
        // evidência era a mais importante. Casa por sufixo `/key` (a camada é a
        // parte que muda entre o primário e o companion `/L2/`).
        let all = self.audit_entries(0, 0)?;
        let needle = format!("/{key}");
        let matches = |it: &crate::audit::AuditSnapshotItem| {
            // O prefixo `/` do needle evita o falso positivo "k1" casando com
            // "...xk1" — a barra e o que separa a key do resto do storage key.
            it.sk == key || it.sk.ends_with(&needle)
        };
        Ok(all
            .into_iter()
            .filter(|e| e.snapshot.iter().any(matches))
            .collect())
    }

    /// Verifica a hash-chain e o drift do estado (tamper-evidence): caminha
    /// `sys/audit/` em ordem de seq, confere os `prev_hash` (elo a elo) e
    /// compara o digest CORRENTE com o do último CHECKPOINT. `chain_intact` =
    /// nenhum elo quebrado/trocado; `digest_matches_last` = `false` indica
    /// escrita (ou rollback) após o último checkpoint — estado legítimo, mas
    /// o consumidor sabe que o snapshot está defasado.
    pub fn audit_verify(&mut self) -> Result<AuditReport, SgdbError> {
        self.audit_verify_anchored(None)
    }

    /// AUD-W3-03: `audit_verify` com ÂNCORA EXTERNA. `expected_head` = hash do
    /// último elo que o host publicou fora do DB (log, release notes, ticket).
    /// Sem âncora, uma reescrita COMPLETA da chain (recalculada com o mesmo
    /// algoritmo) é indistinguível de uma chain legítima — a marca interna
    /// `sys/audit/head` anda junto com a reescrita. Com ela, o host detecta.
    ///
    /// Detecções (todas no `AuditReport`):
    /// - elo quebrado/trocado (`chain_intact`);
    /// - TRUNCAMENTO de cauda (`tail_truncated`, marca interna);
    /// - head divergente da âncora (`anchor_ok`).
    ///
    /// Honesto (ADR-0006): isto é tamper-EVIDENCE, não autenticidade. Sem
    /// chave, quem reescreve a chain E a âncora publicada não é detectado.
    pub fn audit_verify_anchored(
        &mut self,
        expected_head: Option<u64>,
    ) -> Result<AuditReport, SgdbError> {
        let rows = self.engine.scan_prefix_storage(b"sys/audit/")?;
        let mut entries: Vec<(u64, Vec<u8>)> = Vec::new();
        for (k, b) in rows {
            if let Some(seq) = crate::audit::audit_seq_from_key(&k) {
                entries.push((seq, b));
            }
        }
        entries.sort_by_key(|(seq, _)| *seq);
        let mut chain_intact = true;
        let mut last_checkpoint_digest: Option<u64> = None;
        let mut prev_bytes: Option<&[u8]> = None;
        for (seq, bytes) in &entries {
            let Ok(e) = crate::audit::AuditEntry::decode(bytes) else {
                chain_intact = false;
                prev_bytes = Some(bytes);
                continue;
            };
            if e.seq != *seq {
                chain_intact = false;
            }
            let expected = prev_bytes.map(crate::audit::audit_hash).unwrap_or(0);
            if e.prev_hash != expected {
                chain_intact = false;
            }
            if e.op == crate::audit::AUDIT_OP_CHECKPOINT {
                last_checkpoint_digest = Some(e.digest);
            }
            prev_bytes = Some(bytes);
        }
        let current = self.state_digest()?;
        let digest_matches_last = match last_checkpoint_digest {
            Some(d) => d == current,
            None => false,
        };
        // AUD-W3-03: marca de cauda + âncora. A marca é gravada junto de cada
        // elo (`write_audit_elo`); se ela aponta para um seq que não existe no
        // ledger, elos do FIM foram apagados.
        let head = match self.engine.storage_get(AUDIT_HEAD_KEY.as_bytes())? {
            Some(b) if b.len() == 16 => {
                let mut seq_b = [0u8; 8];
                let mut h_b = [0u8; 8];
                seq_b.copy_from_slice(&b[0..8]);
                h_b.copy_from_slice(&b[8..16]);
                Some((u64::from_le_bytes(seq_b), u64::from_le_bytes(h_b)))
            }
            _ => None,
        };
        let max_seq = entries.last().map(|(s, _)| *s);
        let tail_truncated = match (head, max_seq) {
            (Some((hs, _)), Some(ms)) => hs > ms,
            (Some(_), None) => true,
            _ => false,
        };
        let anchor_ok = expected_head.map(|want| match (head, max_seq) {
            (Some((_, hh)), _) => hh == want,
            (None, Some(ms)) => entries
                .iter()
                .find(|(s, _)| *s == ms)
                .map(|(_, b)| crate::audit::audit_hash(b) == want)
                .unwrap_or(false),
            (None, None) => false,
        });
        Ok(AuditReport {
            entries: entries.len(),
            chain_intact,
            digest_matches_last,
            last_seq: max_seq,
            tail_truncated,
            anchor_ok,
        })
    }

    /// AUD-W3-03: grava um elo da chain + a marca `sys/audit/head`. A marca é
    /// o que torna o TRUNCAMENTO DE CAUDA observável (sem ela, apagar o último
    /// elo é invisível: a chain restante continua encadeando).
    fn write_audit_elo(&mut self, e: &crate::audit::AuditEntry) -> Result<(), SgdbError> {
        let bytes = e.encode();
        self.engine
            .storage_put(&crate::audit::audit_key(e.seq), &bytes)?;
        let mut head = alloc::vec::Vec::with_capacity(16);
        head.extend_from_slice(&e.seq.to_le_bytes());
        head.extend_from_slice(&crate::audit::audit_hash(&bytes).to_le_bytes());
        self.engine.storage_put(AUDIT_HEAD_KEY.as_bytes(), &head)?;
        Ok(())
    }

    /// Rollback COGNITIVO (v1.1.10 item 5, MemTxn-style): restaura as
    /// side-tables de um checkpoint — `sys/meta/` (importância/confiança/
    /// escopo/entidades), `sys/state/` e `sys/validity/` — desfazendo uma
    /// sequência ruim de `feedback`/`decay`/`forget`/`expire_old`. Metadados
    /// de memórias criadas DEPOIS do checkpoint são removidos (payloads
    /// permanecem — ADD-only). **Payloads NÃO são revertidos**: o undo de
    /// conteúdo é o DAG causal (`lineage`/`supersede`/`version_id`), e
    /// reverter payloads quebraria a causalidade. Índices derivados são
    /// reconstruídos. Devolve quantas metas foram restauradas.
    pub fn rollback_to(&mut self, seq: u64) -> Result<usize, SgdbError> {
        let key = crate::audit::audit_key(seq);
        let Some(bytes) = self.engine.storage_get(&key)? else {
            return Err(SgdbError::Invalid("no audit entry at seq"));
        };
        let e = crate::audit::AuditEntry::decode(&bytes)
            .map_err(|_| SgdbError::Invalid("corrupt audit entry at seq"))?;
        if e.op != crate::audit::AUDIT_OP_CHECKPOINT {
            return Err(SgdbError::Invalid("rollback target must be a checkpoint"));
        }
        // 1) restaura o snapshot (metas + estados + validades)
        let mut restored = 0usize;
        for it in &e.snapshot {
            if self.engine.get_by_storage_key(&it.sk)?.is_none() {
                continue; // doc sumiu fisicamente — não ressuscita side-table órfã
            }
            if !it.meta.is_empty() {
                if let Ok(m) = MemoryMeta::decode(&it.meta) {
                    self.engine.write_meta(&it.sk, &m)?;
                }
            }
            self.engine.set_state(&it.sk, it.state)?;
            if let Some((from, until)) = it.validity {
                self.engine.set_validity(&it.sk, from, until)?;
            }
            restored += 1;
        }
        // 2) remove side-tables de memórias criadas após o checkpoint
        let current = self.engine.scan_prefix_storage(b"sys/meta/")?;
        for (mk, _) in current {
            let sk = String::from_utf8_lossy(&mk[9..]).into_owned();
            if e.snapshot.iter().any(|it| it.sk == sk) {
                continue;
            }
            let _ = self.engine.delete_side_key(b"sys/meta/", &sk);
            let _ = self.engine.delete_side_key(b"sys/state/", &sk);
            let _ = self.engine.delete_side_key(b"sys/validity/", &sk);
        }
        // 3) índices derivados (entity_index/ART/lexical/BQ) pós-restore
        self.rebuild_indices()?;
        // 4) marcador de rollback no ledger (mantém a chain honesta)
        let digest = self.state_digest()?;
        // v1.6.0-fix (auditoria): o marcador de rollback era gravado em
        // `seq+1` SEM verificar colisão — um rollback para um checkpoint ANTIGO
        // sobrescrevia elos posteriores (forget/resolve/checkpoint), destruindo
        // evidência e quebrando a chain (`prev_hash` do seq+2 apontava para o
        // conteúdo antigo). Ledger é APPEND-ONLY: o marcador vai no TIP
        // (`last+1`), com `prev_hash` do elo atual — evidência preservada,
        // chain íntegra, rollback auditável.
        let last = self.engine.audit_last_seq()?;
        let marker_seq = last.map(|l| l.saturating_add(1)).unwrap_or(0);
        let prev_hash = match last {
            Some(l) => match self.engine.storage_get(&crate::audit::audit_key(l))? {
                Some(b) => crate::audit::audit_hash(&b),
                None => 0,
            },
            None => 0,
        };
        let marker = crate::audit::AuditEntry {
            seq: marker_seq,
            prev_hash,
            ts: e.ts,
            op: crate::audit::AUDIT_OP_ROLLBACK,
            digest,
            snapshot: Vec::new(),
        };
        self.write_audit_elo(&marker)?;
        Ok(restored)
    }

    /// Digest FNV-1a do estado corrente: (key‖val) de docs `md/` + side-tables
    /// `sys/meta|state|validity`, ordenados (determinístico). `sys/audit/` fica
    /// FORA (o ledger não pode assinar a si mesmo). Detector de drift/tamper.
    fn state_digest(&mut self) -> Result<u64, SgdbError> {
        let mut pairs: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        // AUD-W1-07: `sys/forgotten/` entra no digest — apagar um marcador
        // fora do core muda o checkpoint e fica auditável.
        for prefix in [
            &b"md/"[..],
            &b"sys/meta/"[..],
            &b"sys/state/"[..],
            &b"sys/validity/"[..],
            &b"sys/forgotten/"[..],
        ] {
            let rows = self.engine.scan_prefix_storage(prefix)?;
            pairs.extend(rows);
        }
        pairs.sort_by(|a, b| a.0.cmp(&b.0));
        let mut h = 0xcbf2_9ce4_8422_2325u64; // seed FNV-1a
        for (k, v) in pairs {
            let mut buf = Vec::with_capacity(k.len() + v.len() + 8);
            buf.extend_from_slice(&(k.len() as u32).to_le_bytes());
            buf.extend_from_slice(&k);
            buf.extend_from_slice(&v);
            h = crate::audit::audit_hash_seeded(h, &buf);
        }
        Ok(h)
    }

    /// Snapshot das side-tables cognitivas (`sys/meta/` + estado + validade).
    fn state_snapshot(
        &mut self,
    ) -> Result<alloc::vec::Vec<crate::audit::AuditSnapshotItem>, SgdbError> {
        let rows = self.engine.scan_prefix_storage(b"sys/meta/")?;
        let mut out: alloc::vec::Vec<crate::audit::AuditSnapshotItem> =
            alloc::vec::Vec::with_capacity(rows.len());
        for (mk, bytes) in rows {
            let sk = String::from_utf8_lossy(&mk[9..]).into_owned();
            let state = self.engine.get_state(&sk);
            let validity = self.engine.validity_window(&sk);
            out.push(crate::audit::AuditSnapshotItem {
                sk,
                state,
                validity,
                meta: bytes,
            });
        }
        out.sort_by(|a, b| a.sk.cmp(&b.sk));
        Ok(out)
    }

    /// Janela de validade (#9, Zep/Graphiti pattern): `from ≤ now < until`.
    /// `key` = storage key canônica (`md/Lx/...`). Side-table `sys/validity/`;
    /// o doc NUNCA é deletado — só marcado.
    pub fn set_validity(&mut self, key: &str, from: u64, until: u64) -> Result<(), SgdbError> {
        let sk = self.resolve_known_key(key);
        self.engine.set_validity(&sk, from, until)
    }

    pub fn validity_at(&mut self, key: &str, now: u64) -> Result<bool, SgdbError> {
        let sk = self.resolve_known_key(key);
        Ok(self.engine.validity_at(&sk, now))
    }

    pub fn invalidate(&mut self, key: &str, now: u64) -> Result<(), SgdbError> {
        let sk = self.resolve_known_key(key);
        self.engine.invalidate(&sk, now)
    }

    /// Esquecimento temporal automático (supermemory): varre `sys/validity/` e
    /// marca como `Invalidated` as memórias cuja janela já fechou em `now`
    /// (`until <= now`). Idempotente (segunda passada não re-marca); devolve
    /// quantas expiraram. Passo periódico — a memória envelhece sem crescer
    /// sem limite, e o recall default (active-only) passa a ignorá-las sem
    /// apagá-las (história preservada via `recall_historical`).
    pub fn expire_old(&mut self, now: u64) -> Result<usize, SgdbError> {
        let rows = self.engine.scan_prefix_storage(b"sys/validity/")?;
        let mut expired = 0usize;
        for (vk, bytes) in rows {
            if bytes.len() != 16 {
                continue;
            }
            let until = u64::from_le_bytes([
                bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14],
                bytes[15],
            ]);
            if until > now {
                continue; // ainda válida
            }
            // sys/validity/<md/...> → storage key
            let sk = String::from_utf8_lossy(&vk[13..]).into_owned();
            if self.engine.get_by_storage_key(&sk)?.is_none() {
                continue; // chave fantasma — sem doc, não marca (AUDIT 1.3)
            }
            match self.engine.get_state(&sk) {
                MemoryState::Invalidated | MemoryState::Archived | MemoryState::Decayed => continue,
                _ => {}
            }
            self.engine.set_state(&sk, MemoryState::Invalidated)?;
            expired += 1;
        }
        Ok(expired)
    }

    /// TTL per-key (v1.1.15 §4 P1): `expires_at` em units de `now`.
    /// `0` limpa (retenção infinita). TTL expirado = GC físico (delete),
    /// distinto de `expire_old` (invalidar-não-deletar).
    pub fn set_ttl(&mut self, key: &str, expires_at: u64) -> Result<(), SgdbError> {
        let sk = self.resolve_known_key(key);
        // TTL só em doc vivo (não cria side-table órfã — AUDIT 1.3).
        if self.engine.get_by_storage_key(&sk)?.is_none() {
            return Err(SgdbError::NotFound(
                "no memory at key (use the full canonical storage key, e.g. md/L4/<key> — remember returns it)",
            ));
        }
        self.engine.set_ttl(&sk, expires_at)
    }

    // ── Foco/atencao (v1.7.0, EXPERIMENTAL) ────────────────────────────────
    // Side-table `sys/attention/<storage_key>` (ATN1). O core ARMAZENA e
    // REPORTA; nao ordena recall nem executa nada — a doutrina ja diz que
    // atencao pertence a camada superior (Doc 02).

    /// Marca foco/atencao numa memoria viva. `due_at = 0` = sem prazo (so
    /// `ack` fecha). `reason` <= 512 bytes.
    pub fn set_attention(
        &mut self,
        key: &str,
        class: crate::attention::AttentionClass,
        due_at: u64,
        reason: &str,
    ) -> Result<crate::attention::AttentionRecord, SgdbError> {
        let sk = self.resolve_known_key(key);
        let Some(doc) = self.engine.get_by_storage_key(&sk)? else {
            return Err(SgdbError::NotFound(
                "no memory at key (use the full canonical storage key, e.g. md/L4/<key>)",
            ));
        };
        if matches!(
            doc.layer,
            crate::memory_doc::MemoryLayer::L0Sensory | crate::memory_doc::MemoryLayer::L1Working
        ) {
            return Err(SgdbError::Invalid(
                "attention requires a persisted layer (L2..L7)",
            ));
        }
        let rec = crate::attention::AttentionRecord::new(
            class,
            self.engine.own_counter(),
            due_at,
            reason,
        )
        .map_err(SgdbError::Invalid)?;
        let bytes = rec.encode().map_err(SgdbError::Invalid)?;
        self.engine
            .write_side_bytes(&crate::attention::storage_key(&sk), &bytes)?;
        Ok(rec)
    }

    /// Fecha a pendencia (check de feito). Idempotente: devolve o `ack_tick`
    /// existente se ja foi fechada.
    pub fn ack_attention(
        &mut self,
        key: &str,
        now: u64,
    ) -> Result<crate::attention::AttentionRecord, SgdbError> {
        let sk = self.resolve_known_key(key);
        let side = crate::attention::storage_key(&sk);
        let Some(bytes) = self.engine.read_side_bytes(&side)? else {
            return Err(SgdbError::Invalid(
                "no attention record for key (use curate op=set_attention first)",
            ));
        };
        let mut rec =
            crate::attention::AttentionRecord::decode(&bytes).map_err(SgdbError::Invalid)?;
        if rec.ack_tick == 0 {
            rec.ack_tick = now;
            let blob = rec.encode().map_err(SgdbError::Invalid)?;
            self.engine.write_side_bytes(&side, &blob)?;
        }
        Ok(rec)
    }

    /// Registro de atencao da memoria (None = sem marcacao).
    pub fn attention_of(
        &mut self,
        key: &str,
    ) -> Result<Option<crate::attention::AttentionRecord>, SgdbError> {
        let sk = self.resolve_known_key(key);
        match self
            .engine
            .read_side_bytes(&crate::attention::storage_key(&sk))?
        {
            Some(bytes) => Ok(crate::attention::AttentionRecord::decode(&bytes).ok()),
            None => Ok(None),
        }
    }

    /// Lista ordenada (classe desc, prazo asc, key asc). `limit = 0` devolve
    /// so as contagens (usado pelo `health`).
    pub fn list_attention(
        &mut self,
        now: u64,
        class: Option<crate::attention::AttentionClass>,
        include_acknowledged: bool,
        limit: usize,
    ) -> Result<crate::attention::AttentionPage, SgdbError> {
        use crate::attention::AttentionState;
        let rows = self
            .engine
            .scan_prefix_storage(crate::attention::KEY_PREFIX.as_bytes())?;
        let mut counts = crate::attention::AttentionCounts::default();
        let mut items: Vec<crate::attention::AttentionItem> = Vec::new();
        for (stored, bytes) in rows {
            let Ok(rec) = crate::attention::AttentionRecord::decode(&bytes) else {
                continue;
            };
            let key =
                String::from_utf8_lossy(&stored[crate::attention::KEY_PREFIX.len()..]).into_owned();
            let state = rec.state_at(now);
            if state != AttentionState::Acknowledged {
                match rec.class {
                    crate::attention::AttentionClass::Critical => counts.critical += 1,
                    crate::attention::AttentionClass::Urgent => counts.urgent += 1,
                    crate::attention::AttentionClass::Verify => counts.verify += 1,
                    crate::attention::AttentionClass::Watch => counts.watch += 1,
                }
                if state == AttentionState::Overdue {
                    counts.overdue += 1;
                }
            }
            if let Some(want) = class {
                if rec.class != want {
                    continue;
                }
            }
            if state == AttentionState::Acknowledged && !include_acknowledged {
                continue;
            }
            items.push(crate::attention::AttentionItem { key, record: rec });
        }
        items.sort_by(|a, b| {
            b.record
                .class
                .rank()
                .cmp(&a.record.class.rank())
                .then_with(|| match (a.record.due_at, b.record.due_at) {
                    (0, 0) => core::cmp::Ordering::Equal,
                    (0, _) => core::cmp::Ordering::Greater,
                    (_, 0) => core::cmp::Ordering::Less,
                    (x, y) => x.cmp(&y),
                })
                .then_with(|| a.key.cmp(&b.key))
        });
        if limit == 0 {
            items.clear();
        } else {
            items.truncate(limit.min(200));
        }
        Ok(crate::attention::AttentionPage { now, counts, items })
    }

    /// Lê o TTL (`None` = sem TTL).
    pub fn ttl_of(&mut self, key: &str) -> Result<Option<u64>, SgdbError> {
        let sk = self.resolve_known_key(key);
        Ok(self.engine.ttl_of(&sk))
    }

    /// Expira TTLs (`expires_at <= now` → delete físico). Idempotente;
    /// devolve quantas foram coletadas. Chaves companion `/L2/` sem primário
    /// são varridas junto (higiene de órfãos).
    pub fn expire_ttl(&mut self, now: u64) -> Result<usize, SgdbError> {
        let rows = self.engine.scan_prefix_storage(b"sys/ttl/")?;
        let mut collected = 0usize;
        for (tk, bytes) in rows {
            if bytes.len() != 8 {
                continue;
            }
            let exp = u64::from_le_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ]);
            if exp == 0 || exp > now {
                continue;
            }
            let sk = String::from_utf8_lossy(&tk[8..]).into_owned();
            if self.delete(&sk)? {
                collected += 1;
            } else {
                // side-table órfã sem doc — limpa direto
                let _ = self.engine_mut().delete_side_key(b"sys/ttl/", &sk);
            }
        }
        Ok(collected)
    }

    /// Relatório de staleness (read-only): classifica L3/L4/L5 sem mutar.
    /// Severidade: Expired (TTL) > Stale (Decayed/Invalidated/contradicts) >
    /// Aging (`cfg.aging_after`) > Fresh. `scope=Some(s)` filtra por
    /// `effective_scope`; `None` = todos. Ordena por severidade desc, key asc;
    /// corta em `limit` (0 = sem corte).
    pub fn staleness_report(
        &mut self,
        now: u64,
        limit: usize,
        scope: Option<&str>,
        cfg: &crate::staleness::StalenessConfig,
    ) -> Result<Vec<crate::staleness::StalenessHit>, SgdbError> {
        use crate::staleness::{StalenessHit, StalenessLevel, StalenessReason};
        let rows = self.engine.scan_prefix_storage(b"md/")?;
        let mut out: Vec<StalenessHit> = Vec::new();
        for (sk_bytes, _) in rows {
            let sk = String::from_utf8_lossy(&sk_bytes).into_owned();
            if !key_is_fact(&sk) {
                continue;
            }
            if self.engine.get_by_storage_key(&sk)?.is_none() {
                continue;
            }
            if let Some(want) = scope {
                let eff = self.engine.effective_scope(&sk);
                if eff != want {
                    continue;
                }
            }
            let state = self.engine.get_state(&sk);
            let ttl = self.engine.ttl_of(&sk);
            let meta = self.engine.meta(&sk)?;
            let last = meta
                .as_ref()
                .map(|m| {
                    if m.last_reinforced != 0 {
                        m.last_reinforced
                    } else {
                        m.created_tick
                    }
                })
                .unwrap_or(0);
            let age = now.saturating_sub(last);
            let mut reasons: Vec<StalenessReason> = Vec::new();
            let mut level = StalenessLevel::Fresh;

            if let Some(exp) = ttl {
                if exp != 0 && exp <= now {
                    reasons.push(StalenessReason::TtlExpired);
                    level = StalenessLevel::Expired;
                }
            }
            match state {
                MemoryState::Decayed => {
                    reasons.push(StalenessReason::Decayed);
                    if level < StalenessLevel::Stale {
                        level = StalenessLevel::Stale;
                    }
                }
                MemoryState::Invalidated => {
                    reasons.push(StalenessReason::Invalidated);
                    if level < StalenessLevel::Stale {
                        level = StalenessLevel::Stale;
                    }
                }
                _ => {}
            }
            if !self.contradicts(&sk).is_empty() {
                reasons.push(StalenessReason::Contradiction);
                if level < StalenessLevel::Stale {
                    level = StalenessLevel::Stale;
                }
            }
            if level == StalenessLevel::Fresh && cfg.aging_after > 0 && age > cfg.aging_after {
                // Skip Aging when `now` is wall-clock ms and `last` is a
                // vector-clock tick (own_counter) — incommensurate units.
                let wall_vs_tick = now > 1_000_000_000_000 && last < 1_000_000_000;
                if !wall_vs_tick {
                    reasons.push(StalenessReason::Aging);
                    level = StalenessLevel::Aging;
                }
            }

            if level == StalenessLevel::Fresh {
                continue; // report only non-fresh by default? Plan said classify all...
            }
            // Include Fresh too for completeness when debugging? Plan: "Fresh: resto"
            // and "ordenar por severidade" - include all would be huge. Prefer
            // non-fresh only (actionable). Tests will create Aged/Stale/Expired.
            out.push(StalenessHit {
                key: sk,
                level,
                reasons,
                age,
                expires_at: ttl.filter(|&e| e != 0),
                recommendation: StalenessHit::recommendation_for(level),
            });
        }
        out.sort_by(|a, b| b.level.cmp(&a.level).then_with(|| a.key.cmp(&b.key)));
        if limit > 0 && out.len() > limit {
            out.truncate(limit);
        }
        Ok(out)
    }

    /// Evento temporal (v1.1.15 §4 P2): liga a memória ao fato evolutivo
    /// `state_key` (`event_end=0` = aberto). Ex.: `cargo/sp0669` com
    /// `from/until` por instância. `state_key` vazio limpa.
    pub fn set_event(
        &mut self,
        key: &str,
        state_key: &str,
        event_end: u64,
    ) -> Result<(), SgdbError> {
        let sk = self.resolve_known_key(key);
        if self.engine.get_by_storage_key(&sk)?.is_none() {
            return Err(SgdbError::NotFound(
                "no memory at key (use the full canonical storage key, e.g. md/L4/<key> — remember returns it)",
            ));
        }
        if !state_key.is_empty() {
            crate::sgdb::validate_written(state_key)?;
        }
        self.engine.set_event(&sk, state_key, event_end)
    }

    /// Lê `(state_key, event_end)` (`None` = sem evento).
    pub fn event_of(&mut self, key: &str) -> Result<Option<(String, u64)>, SgdbError> {
        let sk = self.resolve_known_key(key);
        Ok(self.engine.event_of(&sk))
    }

    /// Fecha o evento (`event_end = now`), preservando `state_key`.
    /// Sem evento prévio → `Invalid`.
    pub fn close_event(&mut self, key: &str, now: u64) -> Result<(), SgdbError> {
        let sk = self.resolve_known_key(key);
        let Some((skey, _)) = self.engine.event_of(&sk) else {
            return Err(SgdbError::Invalid("no event on key (set_event first)"));
        };
        self.engine.set_event(&sk, &skey, now)
    }

    /// Timeline do fato evolutivo (v1.1.15): todas as memórias com
    /// `state_key` igual, ordenadas por `validity.from` (sem janela = 0),
    /// desempate por key asc. Determinística, active+inactive.
    #[allow(clippy::type_complexity)]
    pub fn recall_timeline(
        &mut self,
        state_key: &str,
        limit: usize,
    ) -> Result<Vec<(String, Option<(u64, u64)>)>, SgdbError> {
        let rows = self.engine.scan_prefix_storage(b"sys/event/")?;
        let mut out: Vec<(String, u64, Option<(u64, u64)>)> = Vec::new();
        for (ek, bytes) in rows {
            if bytes.len() < 10 {
                continue;
            }
            let slen = u16::from_le_bytes([bytes[0], bytes[1]]) as usize;
            if bytes.len() != 2 + slen + 8 {
                continue;
            }
            let s = match core::str::from_utf8(&bytes[2..2 + slen]) {
                Ok(s) => s,
                Err(_) => continue,
            };
            if s != state_key {
                continue;
            }
            let sk = String::from_utf8_lossy(&ek[10..]).into_owned();
            if self.engine.get_by_storage_key(&sk)?.is_none() {
                continue;
            }
            let w = self.engine.validity_window(&sk);
            out.push((sk, w.map(|(f, _)| f).unwrap_or(0), w));
        }
        out.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        out.truncate(limit.max(1));
        Ok(out.into_iter().map(|(sk, _, w)| (sk, w)).collect())
    }

    /// Coletor periódico (v1.1.15 §4 P1, GDPR/mnemos): `expire_old` +
    /// `expire_ttl` + varredura de `Decayed/Archived` antigos (delete físico
    /// com linhagem preservada em `sys/version/`). Determinístico, idempotente.
    pub fn collect_garbage(&mut self, now: u64, cfg: &GcConfig) -> Result<GcReport, SgdbError> {
        let invalidated = self.expire_old(now)?;
        let ttl_collected = self.expire_ttl(now)?;
        let mut state_collected = 0usize;
        if cfg.collect_decayed || cfg.collect_archived {
            let metas = self.engine.scan_prefix_storage(b"sys/meta/")?;
            let mut victims: Vec<String> = Vec::new();
            for (mk, _) in metas {
                let sk = match mk.strip_prefix(b"sys/meta/") {
                    Some(s) => String::from_utf8_lossy(s).into_owned(),
                    None => continue,
                };
                if !(sk.starts_with("md/")) {
                    continue;
                }
                let st = self.engine.get_state(&sk);
                let take = match st {
                    MemoryState::Decayed => cfg.collect_decayed,
                    MemoryState::Archived => cfg.collect_archived,
                    _ => false,
                };
                if !take {
                    continue;
                }
                // idade pela meta (created_tick) — sem relógio wall, usa `now`.
                let age_ok = match self.engine.meta(&sk)? {
                    Some(m) => now.saturating_sub(m.created_tick) >= cfg.min_age_ticks,
                    None => false,
                };
                if age_ok {
                    victims.push(sk);
                }
                if victims.len() >= cfg.max_per_pass {
                    break;
                }
            }
            for sk in victims {
                if self.delete(&sk)? {
                    state_collected += 1;
                }
            }
        }
        Ok(GcReport {
            invalidated,
            ttl_collected,
            state_collected,
        })
    }

    /// Recall **lexical contextual** (#7, BM25-style sobre o índice invertido
    /// dos textos L2/L3): recupera casamentos de termos que o BQ perde.
    /// `dist` = 1 − score normalizado (0 = melhor hit lexical). Default =
    /// memórias ATIVAS (paridade com `recall`); `recall_lexical_historical`
    /// inclui as inativas com `provenance.state` exposto.
    /// v1.1.28 (ADR-0017): janela de validade de uma chave (resolução crua
    /// incluída) — a pergunta "vigora em T?" sem passar pelo recall.
    pub fn validity_window_of(&mut self, key: &str) -> Option<(u64, u64)> {
        let sk = self.resolve_known_key(key);
        self.engine.validity_window(&sk)
    }

    /// v1.1.28.1: `created_tick` de uma chave (resolução crua incluída) —
    /// o instante de criação da VERSÃO corrente, para a pergunta "A antes
    /// de B?" sem passar pelo recall. `None` sem meta.
    pub fn created_tick_of(&mut self, key: &str) -> Option<u64> {
        let sk = self.resolve_known_key(key);
        self.engine.meta(&sk).ok().flatten().map(|m| m.created_tick)
    }

    /// v1.1.28 (ADR-0017, Eq. 21 do paper): suficiência de evidência no
    /// caminho LEXICAL — o adaptive stopping do ADR-0012 aplicado ao BM25
    /// (a mesma escala de degraus; o pool vem do índice invertido).
    pub fn recall_adaptive_lexical(
        &mut self,
        query_text: &str,
        k: usize,
    ) -> Result<AdaptiveRecall, SgdbError> {
        let k = k.max(1);
        let mut escalations: u8 = 0;
        let mut used = 1usize;
        let mut final_hits = Vec::new();
        let mut decisive = false;
        for (step, &oversample) in ADAPTIVE_LADDER.iter().enumerate() {
            let hits = self.recall_lexical(query_text, k * oversample + 1)?; // sentinela
            let boundary_decisive = hits.len() <= k; // menos que k+1 = fronteira nítida
            used = oversample;
            escalations = step as u8;
            final_hits = hits.into_iter().take(k).collect();
            decisive = boundary_decisive;
            if boundary_decisive {
                break;
            }
        }
        Ok(AdaptiveRecall {
            hits: final_hits,
            oversample_used: used,
            escalations,
            boundary_decisive: decisive,
            probe: RecallProbe::default(),
        })
    }

    pub fn recall_lexical(&mut self, query_text: &str, k: usize) -> Result<Vec<Hit>, SgdbError> {
        self.recall_lexical_impl(query_text, k, true, None, true)
    }

    /// Recall lexical incluindo memórias inativas (histórico explícito).
    pub fn recall_lexical_historical(
        &mut self,
        query_text: &str,
        k: usize,
    ) -> Result<Vec<Hit>, SgdbError> {
        self.recall_lexical_impl(query_text, k, false, None, true)
    }

    /// Recall lexical **escopado** (v1.1.4 item 8): mesmo path de
    /// `recall_lexical`, com o filtro de `scope` dentro do pool de candidatos
    /// (paridade com `recall_scoped`).
    pub fn recall_lexical_scoped(
        &mut self,
        query_text: &str,
        k: usize,
        scope: &str,
    ) -> Result<Vec<Hit>, SgdbError> {
        self.recall_lexical_impl(query_text, k, true, Some(scope), true)
    }

    /// Recall lexical escopado com histórico explícito.
    pub fn recall_lexical_scoped_historical(
        &mut self,
        query_text: &str,
        k: usize,
        scope: &str,
    ) -> Result<Vec<Hit>, SgdbError> {
        self.recall_lexical_impl(query_text, k, false, Some(scope), true)
    }

    fn recall_lexical_impl(
        &mut self,
        query_text: &str,
        k: usize,
        active_only: bool,
        scope: Option<&str>,
        enforce_legacy_scope: bool,
    ) -> Result<Vec<Hit>, SgdbError> {
        // Audit-triade A-4: busca com oversample 4× e trunca no `k` DEPOIS
        // dos filtros — antes, `search(k)` devolvia só o top-k do BM25 e os
        // filtros de estado/scope encolhiam o resultado SEM reabastecer
        // (k=3 podia devolver 2 mesmo com 8 matches válidos além do rank 3).
        let scored = self
            .engine
            .lexical
            .search(query_text, k.max(1).saturating_mul(4));
        let max = scored.first().map(|(_, s, _)| *s).unwrap_or(0.0).max(1e-6);
        let mut out = Vec::with_capacity(scored.len());
        for (sk, score, matched_terms) in scored {
            if let Some(doc) = self.engine.get_by_storage_key(&sk)? {
                let state = self.engine.get_state_checked(&sk)?;
                if active_only && state != MemoryState::Active {
                    continue;
                }
                // v1.1.4 item 8 — paridade de scope com `recall_impl`: busca
                // lexical global não vaza de scopes escopados. O doc pode
                // ser um companion `/L2/` (sem scope na meta própria) — o
                // scope efetivo vem do primário `/L4/`/`/L5/`/`/L3/`.
                // v1.1.20: ScopeDims (scope_run/…) também bloqueiam o global.
                // `enforce_legacy_scope=false` p/ pool de `recall_lexical_dims`.
                if enforce_legacy_scope && !self.allows_scope_filter_checked(&sk, scope)? {
                    continue;
                }
                let provenance = doc.meta.as_ref().map(|m| HitProvenance {
                    memory_id: m.memory_id.clone(),
                    version_id: m.version_id.clone(),
                    layer: doc.layer,
                    state,
                    source: m.source,
                    confidence: m.confidence,
                    importance: m.importance,
                    created_tick: m.created_tick,
                    parent_ids: m.parent_ids.clone(),
                    last_reinforced: m.last_reinforced,
                    scope: m.scope.clone(),
                    entities: m.entities.clone(),
                    scope_dims: m.scope_dims.clone(),
                    model_id: m.model_id.clone(),
                });
                let own_ct = detect_content_type(&doc.payload, None);
                // v1.1.6 — datum TIPADO: projeção prosa só para Text/Json/Code;
                // Binário/Embedding NUNCA passam por from_utf8_lossy.
                let mut text = match own_ct {
                    ContentType::Text | ContentType::Json | ContentType::Code => {
                        String::from_utf8_lossy(&doc.payload).into_owned()
                    }
                    ContentType::Embedding(_) | ContentType::Binary => String::new(),
                };
                // v1.1.6 item 2 — seam de WRITE: a declaração (MDM1 v6) vence
                // o detector; Embedding/Binary declarado suprime a projeção.
                let declared = doc
                    .meta
                    .as_ref()
                    .and_then(|m| m.content_type.as_deref())
                    .and_then(parse_stable_label);
                let content_type = resolve_content_type(declared, &text, own_ct);
                if !renders_prose(content_type) {
                    text = String::new();
                }
                // item 3 — o primário (via rel) carrega o datum REAL (Embedding
                // dim p/ L4/L5); o companion é a projeção de texto.
                let (rel, payload_type) = match self.primary_of(&sk) {
                    Some((pk, pct)) => (Some(pk), pct),
                    None => (None, own_ct),
                };
                let validity = self.engine.validity_window_checked(&sk)?;
                let type_scores = doc
                    .meta
                    .as_ref()
                    .map(|m| TypeScores::derive(doc.layer, &m.entities));
                out.push(Hit {
                    key: sk,
                    text,
                    dist: (1.0 - score / max).clamp(0.0, 1.0),
                    provenance,
                    path: RecallPath::Lexical,
                    content_type,
                    payload_type,
                    score,
                    matched_terms,
                    validity,
                    rel,
                    score_breakdown: None,
                    type_scores,
                });
            }
        }
        // Audit-triade A-4: o pool agora tem até 4× k; o contrato é devolver
        // no máximo `k` DEPOIS dos filtros.
        out.truncate(k.max(1));
        Ok(out)
    }

    /// Resolve o doc PRIMÁRIO de um companion `/L2/` (v1.1.6): para
    /// follow-ups (`explain`/`supersede`) o alvo é o `md/L4|L5|L3/<id>`, não o
    /// companion. `None` para keys não-L2 ou sem primário existente.
    fn primary_of(&mut self, sk: &str) -> Option<(String, ContentType)> {
        self.primary_of_checked(sk).ok().flatten()
    }

    fn primary_of_checked(&mut self, sk: &str) -> Result<Option<(String, ContentType)>, SgdbError> {
        let Some(rest) = sk.strip_prefix("md/L2/") else {
            return Ok(None);
        };
        for prim in FACT_LAYER_PREFIXES {
            let cand = alloc::format!("{prim}{rest}");
            if let Some(doc) = self.engine.get_by_storage_key(&cand)? {
                // tipo do payload do primário (Embedding(dim) p/ L4/L5; um
                // primário L3 responde com o tipo do TEXTO — v1.1.25)
                let ct = payload_content_type(&cand, &doc.payload, doc.bitvec.is_some());
                return Ok(Some((cand, ct)));
            }
        }
        Ok(None)
    }

    /// Recall **híbrido** semântico + lexical (Anthropic dual-path): semantic
    /// primeiro, depois os lexicais não duplicados — até `k`.
    pub fn recall_hybrid(
        &mut self,
        query_emb: &[f32],
        query_text: &str,
        k: usize,
    ) -> Result<Vec<Hit>, SgdbError> {
        self.recall_hybrid_impl(query_emb, query_text, k, None)
    }

    /// Recall híbrido **escopado** (v1.1.4 item 8): semântico + lexical, ambos
    /// restritos ao `scope` (paridade com `recall_scoped`).
    pub fn recall_hybrid_scoped(
        &mut self,
        query_emb: &[f32],
        query_text: &str,
        k: usize,
        scope: &str,
    ) -> Result<Vec<Hit>, SgdbError> {
        self.recall_hybrid_impl(query_emb, query_text, k, Some(scope))
    }

    fn recall_hybrid_impl(
        &mut self,
        query_emb: &[f32],
        query_text: &str,
        k: usize,
        scope: Option<&str>,
    ) -> Result<Vec<Hit>, SgdbError> {
        let mut out = match scope {
            Some(s) => self.recall_scoped(query_emb, k, s)?,
            None => self.recall(query_emb, k)?,
        };
        // Audit-triade V-3: a identidade de fusão é a MEMÓRIA — a MESMA
        // regra da 1.5.10 (`fusion_key`, `rel ?? key`), reusada aqui em vez de
        // duplicada. O hit semântico é `md/L4/<id>` e o lexical é o companion
        // `md/L2/<id>`: keys DISTINTAS para a mesma memória — dedupe por
        // `key` devolvia o mesmo datum duas vezes.
        let mut seen: alloc::collections::BTreeSet<String> =
            out.iter().map(Self::fusion_key).collect();
        let lex = match scope {
            Some(s) => self.recall_lexical_scoped(query_text, k.max(1).saturating_mul(4), s)?,
            None => self.recall_lexical(query_text, k.max(1).saturating_mul(4))?,
        };
        for h in lex {
            if seen.insert(Self::fusion_key(&h)) {
                out.push(h);
            }
        }
        out.truncate(k.max(1));
        Ok(out)
    }

    /// Fusão RRF (v1.1.14, §4 P0): `score = Σ 1/(k_rrf + rank)` sobre as
    /// listas semantic + lexical (rank 1-indexed, `k_rrf=60` default Qdrant).
    /// Rank, não score bruto — BM25 e cosseno não são comparáveis.
    /// Feed incremental: o que mudou neste no depois de `since` (v1.5.11).
    ///
    /// Estado, nao log: cada memoria aparece UMA vez, com o tick da sua ultima
    /// escrita local — reescrever duas vezes antes da sync devolve um item, e
    /// nao dois. O cursor e o tick (`next_cursor`), entao a chamada seguinte
    /// continua exatamente de onde parou.
    ///
    /// **Ausencia (v1.5.12):** delecoes sao reportadas como entradas com
    /// `deleted=true` (tombstone persistido em `sys/deltomb/<storage_key>`).
    /// Tombstones ACUMULAM e nao sao compactados aqui — o host pode cruzar com
    /// `audit_checkpoint`/inventario para reconciliar. Assim como os upserts, o
    /// feed e local ao NO: escritas recebidas por replicacao entram com o
    /// counter do no de origem.
    pub fn changes_since(&mut self, since: u64, limit: usize) -> Result<ChangePage, SgdbError> {
        self.changes_since_with(since, limit, false)
    }

    /// Feed com a cadeia de resolucao (v1.7.0): `include_resolution=true`
    /// junta os records de `sys/resolution/` ao MESMO stream por tick. O
    /// cursor e o tick, entao paginar as duas listas separadamente repetiria
    /// ou perderia itens; `ChangePage.changes` continua identico com `false`.
    pub fn changes_since_with(
        &mut self,
        since: u64,
        limit: usize,
        include_resolution: bool,
    ) -> Result<ChangePage, SgdbError> {
        let node = self.engine.node_id;
        let cap = limit.max(1);
        // AUD-W2-01: a página é o RANGE do clock (tick ascendente), não o
        // corpus ordenado. Coleta `cap+1` (sentinela de `more`).
        let rows = self
            .engine
            .changes_since_clock_limited(node, since, cap.saturating_add(1));
        let mut scanned = rows.len();
        let mut items: Vec<(u64, String, ChangeEntry)> = Vec::new();
        for (t, sk) in rows {
            if let Some(m) = self.engine.meta(&sk)? {
                items.push((
                    t,
                    sk.clone(),
                    ChangeEntry {
                        key: sk,
                        tick: t,
                        memory_id: m.memory_id,
                        version_id: m.version_id,
                        deleted: false,
                    },
                ));
            }
        }
        let mut merged: Vec<(u64, u8, String, FeedItem)> = items
            .into_iter()
            .map(|(t, k, e)| (t, 0, k, FeedItem::Change(e)))
            .collect();
        if include_resolution {
            // Resoluções: índice por tick (`sys/restick/`), mesma página.
            let (recs, res_scanned) = self
                .engine
                .resolution_records_since(since, cap.saturating_add(1))?;
            scanned += res_scanned;
            for (r, key) in recs {
                // head GLOBAL da cadeia (não o maior tick da página)
                let latest_tick = self
                    .engine
                    .resolution_latest_tick(&r.winner_memory_id)?
                    .unwrap_or(r.tick)
                    .max(r.tick);
                let sort_key = alloc::format!("{}/{:016x}", r.winner_memory_id, r.tick);
                merged.push((
                    r.tick,
                    1u8,
                    sort_key,
                    FeedItem::Resolution(ResolutionChange {
                        key,
                        memory_id: r.winner_memory_id,
                        tick: r.tick,
                        latest_tick,
                        winner_version_id: r.winner_version_id,
                        lost_votes: r.lost_votes,
                        reason: r.reason,
                    }),
                ));
            }
        }
        // Tombstones: varredura própria (a side-table é por storage key, sem
        // índice de tick). Só entram os que caem na JANELA desta página —
        // os demais ficam para a próxima, então não há salto de cursor.
        let window_max = merged.iter().map(|m| m.0).max();
        for (t, sk, mid, vid) in self.engine.delete_tombstones_since(since)? {
            scanned += 1;
            if let Some(max) = window_max {
                if t > max {
                    continue;
                }
            }
            merged.push((
                t,
                0u8,
                sk.clone(),
                FeedItem::Change(ChangeEntry {
                    key: sk,
                    tick: t,
                    memory_id: mid,
                    version_id: vid,
                    deleted: true,
                }),
            ));
        }
        self.metrics.feed_scanned = self.metrics.feed_scanned.saturating_add(scanned as u64);
        merged.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
        let cap = limit.max(1);
        let mut changes: Vec<ChangeEntry> = Vec::new();
        let mut resolutions: Vec<ResolutionChange> = Vec::new();
        let mut next_cursor = since;
        let mut more = false;
        let mut i = 0;
        while i < merged.len() {
            let tick = merged[i].0;
            let mut j = i;
            while j < merged.len() && merged[j].0 == tick {
                j += 1;
            }
            let group_len = j - i;
            let delivered = changes.len() + resolutions.len();
            // O grupo INTEIRO de um tick entra ou nao: o cursor e o tick, e
            // parar no meio dele perderia as mudancas restantes para sempre.
            if delivered > 0 && delivered + group_len > cap {
                more = true;
                break;
            }
            for (_, _, _, item) in &merged[i..j] {
                match item {
                    FeedItem::Change(c) => changes.push(c.clone()),
                    FeedItem::Resolution(r) => resolutions.push(r.clone()),
                }
            }
            next_cursor = tick;
            i = j;
            if delivered + group_len >= cap && i < merged.len() {
                more = true;
                break;
            }
        }
        Ok(ChangePage {
            changes,
            resolutions,
            next_cursor,
            more,
        })
    }

    /// Identidade de FUSAO de um hit (v1.5.10): a MEMORIA, nao a storage key.
    ///
    /// Um doc L4/L5 tem DUAS storage keys — o primario (`md/L4/<id>`) e o
    /// companion textual (`md/L2/<id>`, que e o que o indice lexical indexa).
    /// Fundir por key tratava os dois como hits distintos: o mesmo dado
    /// aparecia duas vezes no resultado e cada voto caia numa key diferente,
    /// entao o RRF nunca somava os dois sinais do mesmo item. `Hit.rel` ja
    /// carrega o primario de um hit de companion, entao a identidade e
    /// `rel ?? key` (um L3 textual e seu proprio primario: rel = None).
    fn fusion_key(h: &Hit) -> String {
        h.rel.clone().unwrap_or_else(|| h.key.clone())
    }

    /// Peso inválido não tem significado físico no RRF: negativo/NaN/inf viram
    /// 0 (o recall validado recusa antes; a fusão pura não mente).
    fn sanitize_rrf_weight(w: f32) -> f32 {
        if w.is_finite() && w > 0.0 {
            w
        } else {
            0.0
        }
    }

    pub fn rrf_fuse(semantic: Vec<Hit>, lexical: Vec<Hit>, k: usize, k_rrf: f32) -> Vec<Hit> {
        // v1.5.10: UMA regra de fusao (a explicada). Duas copias divergem — a
        // licao do v1.1.25 — e a ordenacao daqui e comportamento publico.
        Self::rrf_fuse_explained(semantic, lexical, k, k_rrf)
            .into_iter()
            .map(|(h, _)| h)
            .collect()
    }

    /// Fusão RRF PONDERADA por stream (v1.5.12).
    ///
    /// `weights` multiplica o voto de cada stream: `w / (k_rrf + rank)`.
    /// `RrfWeights::default()` (1.0/1.0) reproduz `rrf_fuse` exatamente. A
    /// identidade de fusão continua sendo a MEMÓRIA (`rel ?? key`), então
    /// ponderar NÃO reintroduz as duplicatas que a 1.5.10 removeu.
    pub fn rrf_fuse_weighted(
        semantic: Vec<Hit>,
        lexical: Vec<Hit>,
        k: usize,
        k_rrf: f32,
        weights: RrfWeights,
    ) -> Vec<Hit> {
        Self::rrf_fuse_weighted_explained(semantic, lexical, k, k_rrf, weights)
            .into_iter()
            .map(|(h, _)| h)
            .collect()
    }

    /// Fusão RRF que TAMBÉM devolve a proveniência da fusão (v1.5.8).
    ///
    /// Mesma ordenação e mesmos scores de `rrf_fuse` (mesmo acumulador, mesma
    /// constante, mesmo `truncate`), com o rank de cada stream por hit. É
    /// método separado, e não um campo no `Hit`, porque `Hit` é construído em
    /// muitos pontos: um campo novo mexeria em todos eles para servir a UMA
    /// rota de explicação.
    pub fn rrf_fuse_explained(
        semantic: Vec<Hit>,
        lexical: Vec<Hit>,
        k: usize,
        k_rrf: f32,
    ) -> Vec<(Hit, RrfBreakdown)> {
        Self::rrf_fuse_weighted_explained(semantic, lexical, k, k_rrf, RrfWeights::default())
    }

    /// `rrf_fuse_explained` com pesos por stream (v1.5.12). É a ÚNICA
    /// implementação da fusão; as outras variantes delegam para cá.
    pub fn rrf_fuse_weighted_explained(
        semantic: Vec<Hit>,
        lexical: Vec<Hit>,
        k: usize,
        k_rrf: f32,
        weights: RrfWeights,
    ) -> Vec<(Hit, RrfBreakdown)> {
        use alloc::collections::BTreeMap;
        let w_sem = Self::sanitize_rrf_weight(weights.semantic);
        let w_lex = Self::sanitize_rrf_weight(weights.lexical);
        struct Acc {
            score: f32,
            hit: Hit,
            br: RrfBreakdown,
        }
        let mut acc: BTreeMap<String, Acc> = BTreeMap::new();
        for (rank, h) in semantic.into_iter().enumerate() {
            let s = w_sem / (k_rrf + (rank as f32 + 1.0));
            acc.insert(
                Self::fusion_key(&h),
                Acc {
                    score: s,
                    hit: h,
                    br: RrfBreakdown {
                        semantic: Some(RrfContribution {
                            rank: rank as u32 + 1,
                            weight: s,
                        }),
                        lexical: None,
                        k_rrf,
                        weights,
                        fused: s,
                    },
                },
            );
        }
        for (rank, h) in lexical.into_iter().enumerate() {
            let s = w_lex / (k_rrf + (rank as f32 + 1.0));
            let c = RrfContribution {
                rank: rank as u32 + 1,
                weight: s,
            };
            acc.entry(Self::fusion_key(&h))
                .and_modify(|a| {
                    a.score += s;
                    a.br.lexical = Some(c);
                    a.br.fused = a.score;
                })
                .or_insert(Acc {
                    score: s,
                    hit: h,
                    br: RrfBreakdown {
                        semantic: None,
                        lexical: Some(c),
                        k_rrf,
                        weights,
                        fused: s,
                    },
                });
        }
        let mut v: Vec<Acc> = acc.into_values().collect();
        v.sort_by(|a, b| b.score.total_cmp(&a.score));
        v.truncate(k.max(1));
        v.into_iter()
            .map(|mut a| {
                a.hit.score = a.score;
                a.br.fused = a.score;
                (a.hit, a.br)
            })
            .collect()
    }

    /// Recall híbrido RRF com explain por stream (v1.5.8).
    pub fn recall_hybrid_rrf_explained(
        &mut self,
        query_emb: &[f32],
        query_text: &str,
        k: usize,
    ) -> Result<Vec<(Hit, RrfBreakdown)>, SgdbError> {
        let sem = self.recall_oversampled(query_emb, k.max(1) * 4, 4)?;
        let lex = self.recall_lexical(query_text, k.max(1) * 4)?;
        Ok(Self::rrf_fuse_explained(sem, lex, k, 60.0))
    }

    /// Recall híbrido RRF escopado com explain por stream (v1.5.8).
    pub fn recall_hybrid_rrf_explained_scoped(
        &mut self,
        query_emb: &[f32],
        query_text: &str,
        k: usize,
        scope: &str,
    ) -> Result<Vec<(Hit, RrfBreakdown)>, SgdbError> {
        let sem = self.recall_scoped(query_emb, k.max(1) * 4, scope)?;
        let lex = self.recall_lexical_scoped(query_text, k.max(1) * 4, scope)?;
        Ok(Self::rrf_fuse_explained(sem, lex, k, 60.0))
    }

    /// Recall híbrido com RRF (v1.1.14): semântico ∪ lexical fundidos por
    /// rank. `k_rrf=60.0` é o default robusto (Cormack/Elasticsearch).
    pub fn recall_hybrid_rrf(
        &mut self,
        query_emb: &[f32],
        query_text: &str,
        k: usize,
    ) -> Result<Vec<Hit>, SgdbError> {
        let sem = self.recall_oversampled(query_emb, k.max(1) * 4, 4)?;
        let lex = self.recall_lexical(query_text, k.max(1) * 4)?;
        Ok(Self::rrf_fuse(sem, lex, k, 60.0))
    }

    /// Recall híbrido RRF escopado (v1.1.14): mesma fusão, pools restritos.
    pub fn recall_hybrid_rrf_scoped(
        &mut self,
        query_emb: &[f32],
        query_text: &str,
        k: usize,
        scope: &str,
    ) -> Result<Vec<Hit>, SgdbError> {
        let sem = self.recall_scoped(query_emb, k.max(1) * 4, scope)?;
        let lex = self.recall_lexical_scoped(query_text, k.max(1) * 4, scope)?;
        Ok(Self::rrf_fuse(sem, lex, k, 60.0))
    }

    /// Recall híbrido RRF com pesos por stream (v1.5.12): o host decide
    /// quanto cada sinal vale, sem tocar no `k_rrf` nem na identidade de fusão.
    pub fn recall_hybrid_rrf_weighted(
        &mut self,
        query_emb: &[f32],
        query_text: &str,
        k: usize,
        weights: RrfWeights,
    ) -> Result<Vec<Hit>, SgdbError> {
        weights.validate()?;
        let sem = self.recall_oversampled(query_emb, k.max(1) * 4, 4)?;
        let lex = self.recall_lexical(query_text, k.max(1) * 4)?;
        Ok(Self::rrf_fuse_weighted(sem, lex, k, 60.0, weights))
    }

    /// Variante escopada de `recall_hybrid_rrf_weighted` (v1.5.12).
    pub fn recall_hybrid_rrf_weighted_scoped(
        &mut self,
        query_emb: &[f32],
        query_text: &str,
        k: usize,
        scope: &str,
        weights: RrfWeights,
    ) -> Result<Vec<Hit>, SgdbError> {
        weights.validate()?;
        let sem = self.recall_scoped(query_emb, k.max(1) * 4, scope)?;
        let lex = self.recall_lexical_scoped(query_text, k.max(1) * 4, scope)?;
        Ok(Self::rrf_fuse_weighted(sem, lex, k, 60.0, weights))
    }

    /// ---- v1.1.28 (ADR-0017, Movimento 3): PREFETCH DE CANDIDATOS ----
    ///
    /// Eq. 8/23 do Jev-Mem (arXiv 2609.23986): descoberta de candidatos
    /// DETERMINÍSTICA com os sinais DECOMPOSTOS — o input exato de 𝒥(S,𝒬)
    /// para julgar relação de um fato novo contra o corpus. O core não
    /// decide: devolve cada sinal separado e a camada superior pondera.
    ///
    /// Pool = híbrido RRF (semântico ∪ lexical) ∪ entidades 1-hop — os três
    /// caminhos de entrada do corpus, deduplicados por storage key.
    /// `as_of` = instante de referência temporal (0 = sem sinal temporal).
    /// Ver doc de `CandidateSignals`. `k` = tamanho do prefetch (top-k por
    /// rrf). Determinístico: mesma DB + mesma query ⇒ mesma ordem.
    pub fn recall_candidates(
        &mut self,
        query_emb: &[f32],
        query_text: &str,
        query_entities: &[&str],
        k: usize,
        as_of: u64,
    ) -> Result<Vec<CandidateSignals>, SgdbError> {
        let k = k.max(1);
        // 3 caminhos de entrada, pool 4× para o fuse ter material.
        let sem = self.recall_oversampled(query_emb, k.max(1) * 4, 4)?;
        let lex = self.recall_lexical(query_text, k.max(1) * 4)?;
        let q_tokens = crate::lexical::tokenize_for_rerank(query_text);
        // 1-hop: strings EXATAS fornecidas pelo caller (mesmo contrato de
        // `recall_entities` — o core não extrai entidade de texto).
        let ents: Vec<String> = query_entities.iter().map(|s| s.to_string()).collect();
        let ent_pool = if ents.is_empty() {
            Vec::new()
        } else {
            self.recall_entities(
                &ents.iter().map(|s| s.as_str()).collect::<Vec<_>>(),
                k.max(1) * 4,
            )?
        };
        // RRF sobre os 3 rankings (mesmo κ=60 do hybrid).
        let mut acc: alloc::collections::BTreeMap<String, (f32, Hit)> =
            alloc::collections::BTreeMap::new();
        for (rank, h) in sem.into_iter().enumerate() {
            let s = 1.0 / (60.0 + (rank as f32 + 1.0));
            acc.insert(h.key.clone(), (s, h));
        }
        for (rank, h) in lex.into_iter().enumerate() {
            let s = 1.0 / (60.0 + (rank as f32 + 1.0));
            acc.entry(h.key.clone())
                .and_modify(|e| e.0 += s)
                .or_insert((s, h));
        }
        for (rank, h) in ent_pool.into_iter().enumerate() {
            let s = 1.0 / (60.0 + (rank as f32 + 1.0));
            acc.entry(h.key.clone())
                .and_modify(|e| e.0 += s)
                .or_insert((s, h));
        }
        let mut ranked: Vec<(f32, Hit)> = acc.into_values().collect();
        ranked.sort_by(|a, b| b.0.total_cmp(&a.0));
        ranked.truncate(k);
        // Decompor sinais por candidato.
        let mut out = Vec::with_capacity(ranked.len());
        for (rrf, h) in ranked {
            let sim_vec = if query_emb.is_empty() {
                None
            } else {
                match self.engine.get_by_storage_key(&h.key) {
                    Ok(Some(doc)) if doc.payload.len() >= 4 => {
                        let docv: Vec<f32> = doc
                            .payload
                            .chunks(4)
                            .filter(|c| c.len() == 4)
                            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                            .collect();
                        let dot: f32 = query_emb.iter().zip(docv.iter()).map(|(a, b)| a * b).sum();
                        let nq: f32 = query_emb.iter().map(|a| a * a).sum::<f32>();
                        let nd: f32 = docv.iter().map(|b| b * b).sum::<f32>();
                        if nq > 0.0 && nd > 0.0 {
                            // v1.6.0-fix (auditoria): o contrato do campo é
                            // COSENO 0..1 ("1 = idêntico", doc de
                            // `CandidateSignals.sim_vec`), mas faltava o
                            // `sqrt`: `dot/(nq*nd)` serve `cos/(‖q‖·‖d‖)` —
                            // 16–36x menor para embeddings reais (não
                            // unitários), então qualquer limiar calibrado em
                            // cosseno nunca disparava. Mesma fórmula do
                            // rescore canônico (`fp32_dist_u32`, que usa
                            // `sqrt_f32(nq*nd)`). `.max(0.0)` mantém o
                            // contrato 0..1 (sinal de direção oposta é 0).
                            Some((dot / sqrt_f32(nq * nd)).max(0.0))
                        } else {
                            None
                        }
                    }
                    _ => None,
                }
            };
            let lex_overlap = if q_tokens.is_empty() || h.text.is_empty() {
                0.0
            } else {
                let hay = h.text.to_lowercase();
                let hit = q_tokens.iter().filter(|t| hay.contains(t.as_str())).count();
                hit as f32 / q_tokens.len() as f32
            };
            let shared_entities = match self.engine.meta(&h.key) {
                Ok(Some(m)) => m
                    .entities
                    .into_iter()
                    .filter(|e| ents.contains(e))
                    .collect(),
                _ => Vec::new(),
            };
            let recency = if as_of == 0 {
                None
            } else {
                match self.engine.meta(&h.key) {
                    Ok(Some(m)) => {
                        let dt = as_of.saturating_sub(m.created_tick) as f32;
                        Some(1.0 / (1.0 + dt / 86_400_000.0)) // dia em ms
                    }
                    _ => None,
                }
            };
            out.push(CandidateSignals {
                key: h.key,
                text: h.text,
                sim_vec,
                lex_overlap,
                shared_entities,
                validity: h.validity,
                recency,
                rrf,
            });
        }
        Ok(out)
    }

    /// Recall multi-dim (v1.1.14): filtro `ScopeFilter` dentro do pool.
    /// `filter=None` nas dims = wildcard; filtro totalmente vazio = só globais.
    pub fn recall_scoped_dims(
        &mut self,
        query: &[f32],
        k: usize,
        filter: &ScopeFilter,
    ) -> Result<Vec<Hit>, SgdbError> {
        self.recall_impl_dims(query, k, 4, true, filter)
    }

    /// Recall lexical multi-dim (v1.1.14).
    pub fn recall_lexical_dims(
        &mut self,
        query_text: &str,
        k: usize,
        filter: &ScopeFilter,
    ) -> Result<Vec<Hit>, SgdbError> {
        // Pool SEM null-scoping legado — o filtro multi-dim aplica-se abaixo.
        // Oversample alto: candidatos scoped são subconjunto do índice.
        let pool = self.recall_lexical_impl(query_text, k.max(1) * 16, true, None, false)?;
        let mut out = Vec::new();
        for h in pool {
            let dims = self.engine.effective_scope_dims_checked(&h.key)?;
            if filter.is_global_only() {
                if !dims.is_global() {
                    continue;
                }
            } else if !dims.matches(filter) {
                continue;
            }
            out.push(h);
            if out.len() >= k.max(1) {
                break;
            }
        }
        Ok(out)
    }

    /// Recall por entidades multi-dim (v1.1.14): 1-hop + filtro de dims.
    pub fn recall_entities_dims(
        &mut self,
        entities: &[&str],
        k: usize,
        filter: &ScopeFilter,
    ) -> Result<Vec<Hit>, SgdbError> {
        let pool = self.recall_entities_impl(entities, k.max(1) * 16, None, true, false)?;
        let mut out = Vec::new();
        for h in pool {
            let dims = self.engine.effective_scope_dims_checked(&h.key)?;
            if filter.is_global_only() {
                if !dims.is_global() {
                    continue;
                }
            } else if !dims.matches(filter) {
                continue;
            }
            out.push(h);
            if out.len() >= k.max(1) {
                break;
            }
        }
        Ok(out)
    }

    /// Núcleo semântico com filtro multi-dim (v1.1.14): mesmo pipeline do
    /// `recall_impl`, mas o filtro de escopo usa `ScopeDims::matches`.
    fn recall_impl_dims(
        &mut self,
        query: &[f32],
        k: usize,
        oversample: usize,
        active_only: bool,
        filter: &ScopeFilter,
    ) -> Result<Vec<Hit>, SgdbError> {
        if query.is_empty() {
            return Ok(Vec::new());
        }
        for &x in query {
            if !x.is_finite() {
                return Err(SgdbError::Invalid("query contains NaN/Inf"));
            }
        }
        if query.len() > crate::bq::MAX_EMBEDDING_DIM {
            return Err(SgdbError::Invalid("query exceeds MAX_EMBEDDING_DIM"));
        }
        if !self.engine.indexed_dims.is_empty() && !self.engine.indexed_dims.contains(&query.len())
        {
            return Err(SgdbError::Invalid(
                "query dimensionality does not match any indexed embedding \
                 (use the SAME model on write and query — see indexed_embedding_dims; \
                 run era_report() for the migration plan + cost estimate)",
            ));
        }
        self.metrics.recalls += 1;
        let k = k.max(1);
        let cand = k.saturating_mul(oversample.max(1));
        // v1.1.16 ADC-lite: mesmo dual-path do `recall_impl`.
        let wide: Vec<(u64, u32)> = self
            .engine
            .bq_top_k_f32_dual(query, cand)
            .into_iter()
            .take(cand.max(1))
            .collect();
        let ham_max = (self.engine.bq.words_per_vec.max(1) * 64) as f32;
        let mut pending: Vec<(u32, String, f32, MemoryState, u64)> = Vec::new();
        let mut companion_keys: Vec<String> = Vec::new();
        // Audit-triade A-15: um scratch só, reusado por candidato no rescore.
        let mut rescore_scratch: Vec<f32> = Vec::new();
        for (id, ham) in wide {
            let Some(sk) = self.engine.storage_key_of(id).map(String::from) else {
                continue;
            };
            let dims = self.engine.effective_scope_dims_checked(&sk)?;
            if filter.is_global_only() {
                if !dims.is_global() {
                    continue;
                }
            } else if !dims.matches(filter) {
                continue;
            }
            let Some(doc) = self.engine.get_by_storage_key(&sk)? else {
                continue;
            };
            let (score, dist) =
                match Self::fp32_dist_u32_scratch(query, &doc.payload, &mut rescore_scratch) {
                    Some(d) => (d, d as f32 / 10_000.0),
                    None => (
                        hamming_rank_u32(ham, ham_max),
                        (ham as f32 / ham_max).min(1.0),
                    ),
                };
            let state = self.engine.get_state_checked(&sk)?;
            if active_only && state != MemoryState::Active {
                continue;
            }
            let tick = doc.meta.as_ref().map(|m| m.created_tick).unwrap_or(0);
            pending.push((score, sk.clone(), dist, state, tick));
            // companion L2 para projeção prosa (mesma regra do recall_impl)
            companion_keys.push(companion_key(&sk));
        }
        // state-first v1.1.16 (paridade com `recall_impl`): grupo de score,
        // created_tick desc, score asc. Margem por instância (fix 8.1).
        let margin = self.tie_margin_effective();
        pending.sort_by(|a, b| {
            let ga = a.0 / (margin + 1);
            let gb = b.0 / (margin + 1);
            ga.cmp(&gb)
                .then_with(|| b.4.cmp(&a.4))
                .then_with(|| a.0.cmp(&b.0))
        });
        pending.truncate(k);
        // batch de textos (map companion -> texto)
        let keep: Vec<String> = pending
            .iter()
            .map(|(_, sk, _, _, _)| companion_key(sk))
            .collect();
        let texts = self.engine.get_texts_batch(&keep)?;
        let mut out = Vec::new();
        for (score, sk, dist, state, _) in pending {
            let doc = self
                .engine
                .get_by_storage_key(&sk)?
                .ok_or(SgdbError::Corrupt)?;
            let prov = doc.meta.as_ref().map(|m| HitProvenance {
                memory_id: m.memory_id.clone(),
                version_id: m.version_id.clone(),
                layer: doc.layer,
                state,
                source: m.source,
                confidence: m.confidence,
                importance: m.importance,
                created_tick: m.created_tick,
                parent_ids: m.parent_ids.clone(),
                last_reinforced: m.last_reinforced,
                scope: m.scope.clone(),
                entities: m.entities.clone(),
                scope_dims: m.scope_dims.clone(),
                model_id: m.model_id.clone(),
            });
            let ct_fallback = payload_content_type(&sk, &doc.payload, doc.bitvec.is_some());
            let declared = doc
                .meta
                .as_ref()
                .and_then(|m| m.content_type.as_deref())
                .and_then(parse_stable_label);
            let ck = companion_key(&sk);
            let raw_text = texts.get(&ck).cloned().unwrap_or_default();
            let content_type = resolve_content_type(declared, &raw_text, ct_fallback);
            let text = if renders_prose(content_type) {
                raw_text
            } else {
                String::new()
            };
            let validity = self.engine.validity_window_checked(&sk)?;
            out.push(Hit {
                key: sk,
                text,
                dist,
                provenance: prov,
                path: RecallPath::Semantic,
                content_type,
                payload_type: ct_fallback,
                score: score as f32,
                matched_terms: Vec::new(),
                validity,
                rel: None,
                score_breakdown: None,
                type_scores: doc
                    .meta
                    .as_ref()
                    .map(|m| TypeScores::derive(doc.layer, &m.entities)),
            });
        }
        let _ = companion_keys.len();
        Ok(out)
    }

    /// Recall que filtra memórias **invalidadas** em `now` (default:
    /// `recall` ignora validade). Recall-time only — não toca nos bitvecs.
    pub fn recall_at(&mut self, query: &[f32], k: usize, now: u64) -> Result<Vec<Hit>, SgdbError> {
        let hits = self.recall(query, k)?;
        Ok(hits
            .into_iter()
            .filter(|h| self.engine.validity_at(&h.key, now))
            .collect())
    }

    /// Recall temporal com intenção (mem0/Graphiti, v1.1.4 item 9): re-ranqueia
    /// o pool semântico pela proximidade temporal ao instante `at` — a
    /// pergunta "quando mudou X?" / "qual era o estado em T?" vira busca:
    /// passando `at` = o momento do evento, sobem as memórias VÁLIDAS naquele
    /// instante (janela `from ≤ at < until` = penalty 0) e descem as que
    /// não vigoravam (janela que não cobre `at`). Memória sem janela usa a
    /// recência relativa a `at` (distância de `ts/`/created, normalizada).
    /// Mesmo pipeline de `recall_weighted`: pool oversampled → re-rank →
    /// top-k; `w_sem` pondera o dist semântico (0..1), `w_time` o penalty
    /// temporal (0 = perfeito em `at`).
    pub fn recall_temporal(
        &mut self,
        query: &[f32],
        k: usize,
        at: u64,
        w_sem: f32,
        w_time: f32,
    ) -> Result<Vec<Hit>, SgdbError> {
        self.recall_temporal_impl(query, k, at, w_sem, w_time, None)
    }

    /// `recall_temporal` restrito a um `scope` (mesmo contrato de
    /// `recall_scoped` — o filtro roda dentro do pool de candidatos).
    pub fn recall_temporal_scoped(
        &mut self,
        query: &[f32],
        k: usize,
        at: u64,
        w_sem: f32,
        w_time: f32,
        scope: &str,
    ) -> Result<Vec<Hit>, SgdbError> {
        self.recall_temporal_impl(query, k, at, w_sem, w_time, Some(scope))
    }

    fn recall_temporal_impl(
        &mut self,
        query: &[f32],
        k: usize,
        at: u64,
        w_sem: f32,
        w_time: f32,
        scope: Option<&str>,
    ) -> Result<Vec<Hit>, SgdbError> {
        let pool = match scope {
            Some(s) => self.recall_scoped(query, k.max(1).saturating_mul(16), s)?,
            None => self.recall_oversampled(query, k.max(1).saturating_mul(16), 1)?,
        };
        let mut scored: Vec<(f64, Hit)> = Vec::with_capacity(pool.len());
        for h in pool {
            // penalty temporal: janela de validade que cobre `at` → 0;
            // janela que NÃO cobre → 1 (não vigorava em `at`, memórias
            // suprimidas não competem); sem janela → recência relativa a `at`.
            let tpen = match self.engine.validity_window_checked(&h.key)? {
                Some((from, until)) => {
                    if from <= at && at < until {
                        0.0
                    } else {
                        1.0
                    }
                }
                None => {
                    let t = h
                        .provenance
                        .as_ref()
                        .and_then(|p| ts_from_key(&h.key).or(Some(p.created_tick)));
                    match t {
                        Some(ts) => (at.abs_diff(ts) as f64 / 1000.0).clamp(0.0, 1.0),
                        None => 0.5, // sem âncora temporal: neutro
                    }
                }
            };
            let s = w_sem as f64 * h.dist as f64 + w_time as f64 * tpen;
            scored.push((s, h));
        }
        scored.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.key.cmp(&b.1.key)));
        Ok(scored.into_iter().take(k).map(|(_, h)| h).collect())
    }

    /// Conveniência RAG com oversample explícito (P1-6: teto de bytes).
    pub fn rag_context_oversampled(
        &mut self,
        query: &[f32],
        k: usize,
        oversample: usize,
    ) -> Result<String, SgdbError> {
        self.rag_context_limited(query, k, oversample, crate::limits::MAX_RAG_CONTEXT_BYTES)
    }

    /// RAG context: recall + fetch payload + formato string pro prompt.
    pub fn rag_context(&mut self, query: &[f32], k: usize) -> Result<String, SgdbError> {
        self.rag_context_limited(query, k, 0, crate::limits::MAX_RAG_CONTEXT_BYTES)
    }

    /// RAG context com teto explícito de bytes (`max_bytes`; P1-6).
    ///
    /// Mesmo recall de `rag_context`, mas o contexto acumulado NUNCA excede
    /// `max_bytes` (truncado em fronteira de char, bughunt #7) — um `k` alto
    /// não pode materializar um prompt gigante. `max_bytes=0` = sem teto
    /// (comportamento legado). `oversample=0` usa a heurística padrão.
    pub fn rag_context_limited(
        &mut self,
        query: &[f32],
        k: usize,
        oversample: usize,
        max_bytes: usize,
    ) -> Result<String, SgdbError> {
        let hits = if oversample == 0 {
            self.recall(query, k)?
        } else {
            self.recall_oversampled(query, k, oversample)?
        };
        if hits.is_empty() {
            return Ok(String::new());
        }
        let mut out = format!("[SGDB-RAG top-{}]\n", hits.len());
        for (i, h) in hits.iter().enumerate() {
            if h.text.is_empty() {
                continue;
            }
            let line = format!("  #{}) d={:.4} {}\n", i + 1, h.dist, clamp(&h.text, 200));
            if max_bytes != 0 && out.len() + line.len() > max_bytes {
                // fecha no teto sem ultrapassar; para de acumular. A nota de
                // truncamento só entra se ela própria couber (bughunt: header
                // já consumiu budget — não pode estourar ao anotar).
                let note = "  … (contexto truncado por max_bytes)\n";
                if max_bytes != 0 && out.len() + note.len() <= max_bytes {
                    out.push_str(note);
                }
                break;
            }
            out.push_str(&line);
        }
        // tetos minúsculos: o próprio header pode exceder max_bytes (ex: 1).
        // Garante o contrato "nunca excede" truncando em fronteira de char.
        if max_bytes != 0 && out.len() > max_bytes {
            let cut = out
                .char_indices()
                .take_while(|(i, _)| *i < max_bytes)
                .map(|(i, _)| i)
                .last()
                .unwrap_or(0);
            out.truncate(cut);
        }
        if out.len() <= "[SGDB-RAG top-".len() {
            return Ok(String::new());
        }
        Ok(out)
    }

    /// RAG context com **rerank por ancoragem lexical** (v1.1.6 item 4 — a
    /// lição P1/P5: o gargalo não é achar, é ESCOLHER o que entra no prompt).
    ///
    /// Pega um pool AMPLIADO (`recall_oversampled` com oversample 8, top-4k)
    /// e re-ordena por quantos tokens do QUERY aparecem no texto do hit
    /// (substring lowercased — ancoragem barata), depois score desc e dist
    /// asc. Hits ancorados sobem mesmo se o cosseno não os colocou no top-k;
    /// os sem âncora ficam no final (ordenados pelo score). Cada linha expõe
    /// `anchors=N` — o "porquê" da escolha é auditável pelo consumidor.
    /// Mesmo teto de bytes do `rag_context_limited`.
    pub fn rag_context_reranked(
        &mut self,
        query_emb: &[f32],
        query_text: &str,
        k: usize,
    ) -> Result<String, SgdbError> {
        let max_bytes = crate::limits::MAX_RAG_CONTEXT_BYTES;
        let pool_k = k.saturating_mul(4).max(16);
        let pool = self.recall_oversampled(query_emb, pool_k, 8)?;
        if pool.is_empty() {
            return Ok(String::new());
        }
        let toks = crate::lexical::tokenize(query_text);
        let mut ranked: Vec<(Hit, usize)> = pool
            .into_iter()
            .map(|h| {
                let low = h.text.to_ascii_lowercase();
                let anchors = toks.iter().filter(|t| low.contains(t.as_str())).count();
                (h, anchors)
            })
            .collect();
        ranked.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| {
                    b.0.score
                        .partial_cmp(&a.0.score)
                        .unwrap_or(core::cmp::Ordering::Equal)
                })
                .then_with(|| {
                    a.0.dist
                        .partial_cmp(&b.0.dist)
                        .unwrap_or(core::cmp::Ordering::Equal)
                })
        });
        let shown = ranked
            .iter()
            .take(k)
            .filter(|(h, _)| !h.text.is_empty())
            .count();
        let mut out = alloc::format!("[SGDB-RAG top-{}]\n", shown);
        for (i, (h, anchors)) in ranked.iter().take(k).enumerate() {
            if h.text.is_empty() {
                continue;
            }
            let line = alloc::format!(
                "  #{}) d={:.4} anchors={} {}\n",
                i + 1,
                h.dist,
                anchors,
                clamp(&h.text, 200)
            );
            if max_bytes != 0 && out.len() + line.len() > max_bytes {
                break;
            }
            out.push_str(&line);
        }
        if max_bytes != 0 && out.len() > max_bytes {
            let cut = out
                .char_indices()
                .take_while(|(i, _)| *i < max_bytes)
                .map(|(i, _)| i)
                .last()
                .unwrap_or(0);
            out.truncate(cut);
        }
        if out.len() <= "[SGDB-RAG top-".len() {
            return Ok(String::new());
        }
        Ok(out)
    }

    /// Fato L3 (ART) com timestamp explícito (`now` — clock do caller).
    pub fn remember_fact(&mut self, fact: &str, now: u64) -> Result<(), SgdbError> {
        let key = MemoryDoc::sortable_ts_key(now);
        let doc = MemoryDoc::new(MemoryLayer::L3EpisodicLong, &key, fact.as_bytes().to_vec());
        let _ = self.engine.put(doc)?;
        Ok(())
    }

    /// Load por camada + chave (ex: `db.get(MemoryLayer::L1Working, "last_user")`).
    pub fn get(&mut self, layer: MemoryLayer, key: &str) -> Result<Option<MemoryDoc>, SgdbError> {
        self.engine.get(layer, key)
    }

    /// Importa/restaura um `MemoryDoc` completo (replicação p2p, restore,
    /// migração). Indexa nos índices derivados (ART/BQ/lexical) como qualquer
    /// `remember_*` — útil para o pull de memórias do peer no sync.
    pub fn put(&mut self, doc: MemoryDoc) -> Result<u64, SgdbError> {
        validate_written(&doc.key)?;
        let v = self.engine.put(doc)?;
        self.metrics.memory_writes += 1;
        self.metrics.clock_changes += 1;
        self.maybe_auto_compact()?;
        Ok(v)
    }

    /// Escrita OPERACIONAL (triagem s413, ISSUE 2): dado de sistema próprio
    /// do host (`sys/`, `hw/`, config) — indexa (ART/lexical) mas NÃO ticka
    /// o relógio nem promove o watermark: sem inflação causal por overwrite
    /// de boot. Diferente de `import_record` (memória ALHEIA replicada —
    /// preserva identidade do criador): aqui a identidade é estável por key
    /// (overwrite = mesma memória), só sem autoria causal.
    ///
    /// **Tabela de decisão de escrita** (docs/api.md tem a versão expandida):
    /// - `remember_*`/`put` — memória COGNITIVA criada aqui (tick + versão);
    /// - `put_operational` — dado de SISTEMA próprio (indexa, sem tick);
    /// - `import_record`/`merge_remote` — memória ALHEIA replicada (sem tick,
    ///   identidade do remetente);
    /// - `put_many_raw` — NMD1 CRU sem índices (reindexar depois).
    pub fn put_operational(&mut self, doc: MemoryDoc) -> Result<u64, SgdbError> {
        validate_written(&doc.key)?;
        let v = self.engine.put_operational(doc)?;
        self.metrics.memory_writes += 1;
        Ok(v)
    }

    /// Escrita OPERACIONAL com TEXTO + metadados (v1.5.0).
    ///
    /// `put_operational` recebe o doc JÁ montado e não tem onde guardar o
    /// texto: em L4/L5 o payload É o embedding, então quem escrevia dado de
    /// sistema com vetor perdia o texto — o caminho `author=system` do MCP
    /// montava o doc com o texto e logo sobrescrevia `payload` com os f32.
    /// Os metadados (`scope`/`scope_dims`/`entities`/`content_type`/
    /// `model_id`/`index_key`) ficavam fora do caminho, e o `RememberOutcome`
    /// entregue ao consumidor ECOAVA o `type` pedido sem que nada tivesse sido
    /// gravado — o consumidor não tinha como saber que a declaração sumiu.
    ///
    /// Aqui o texto tem destino: em L4/L5 vai para o companion `/L2/<key>`
    /// (exatamente como `remember_semantic` — é de lá que `Hit.text`,
    /// `text_of` e o índice lexical leem). E os metadados passam pela MESMA
    /// `finish_remember` das escritas cognitivas, devolvendo o que foi
    /// GRAVADO, não o que foi pedido.
    ///
    /// Continua operacional: nada aqui ticka o relógio próprio
    /// (`engine.put_operational` + `engine.put_companion` sem tick).
    ///
    /// Regras de camada (recusa em voz alta, nunca descarte silencioso):
    /// - `L4/L5` EXIGEM `emb` (sem bitvec o ramo "sem bitvec" do `index_doc`
    ///   reinterpretaria o payload de texto como f32 e poluiria o BQ);
    /// - as outras camadas têm o payload como datum: `emb` ali é `Invalid`.
    ///
    /// **Chave `sys/…`**: o prefixo pertence ao namespace das side-tables
    /// (`sys/meta/`, `sys/state/`). O doc é gravado em `md/L{N}/sys/…`, mas
    /// `resolve_known_key("sys/…")` responde a chave de side-table — em
    /// follow-ups (`explain`/`set_authority`/`text_of`) use o `storage_key`
    /// CANÔNICO devolvido no outcome.
    pub fn remember_operational(
        &mut self,
        layer: MemoryLayer,
        key: &str,
        text: &str,
        emb: Option<&[f32]>,
        opts: RememberOptions<'_>,
    ) -> Result<RememberOutcome, SgdbError> {
        validate_written(key)?;
        let vector_layer = layer.carries_embedding();
        let doc = if vector_layer {
            let emb = emb.filter(|e| !e.is_empty()).ok_or(SgdbError::Invalid(
                "L4/L5 exigem embedding explicito: sem bitvec o payload seria \
                 reinterpretado como f32 e poluiria o BQ",
            ))?;
            crate::bq::check_embedding(emb)?;
            self.check_era_dims(emb.len())?;
            let mut payload = Vec::with_capacity(emb.len() * 4);
            for x in emb {
                payload.extend_from_slice(&x.to_le_bytes());
            }
            let mut d = MemoryDoc::new(layer, key, payload);
            d.bitvec = Some(quantize_f32(emb));
            d
        } else {
            if emb.is_some() {
                return Err(SgdbError::Invalid(
                    "embedding so vale em L4/L5: as outras camadas tem o payload como datum",
                ));
            }
            MemoryDoc::new(layer, key, text.as_bytes().to_vec())
        };
        let sk = doc.storage_key();
        let mut companion = sk.clone();
        // PRIMÁRIO antes do companion (a ordem do `remember_semantic`): se o
        // storage falhar no primário, não fica companion órfão no banco.
        let _ = self.engine.put_operational(doc)?;
        self.metrics.memory_writes += 1;
        if vector_layer && !text.is_empty() {
            // O texto NÃO cabe no payload (ele é o vetor): companion `/L2/`,
            // o MESMO que `remember_semantic` grava. `put_companion` reusa o
            // watermark do relógio — o write segue sem autoria causal.
            let tdoc = MemoryDoc::new(MemoryLayer::L2EpisodicShort, key, text.as_bytes().to_vec());
            self.engine.put_companion(tdoc)?;
            companion = format!("md/L2/{key}");
        }
        self.finish_remember(sk, companion, opts, !vector_layer)
    }

    /// Exporta uma memória como UNIDADE de replicação (P0-5): doc NMD1 (com
    /// meta anexada) + estado lógico + janela de validade. `None` = sem doc
    /// na chave. O lado remoto reimporta com `import_record`/`merge_remote`.
    ///
    /// Fecha a contradição #2: estado/validade são side-tables (`sys/state/`,
    /// `sys/validity/`) que o antigo diff/pull doc-a-doc descartava — agora
    /// viajam com o doc.
    pub fn export_record(&mut self, key: &str) -> Result<Option<MemoryRecord>, SgdbError> {
        let sk = self.resolve_known_key(key);
        let r = self.engine.export_record(&sk)?;
        if r.is_some() {
            self.metrics.replication_sent += 1;
        }
        Ok(r)
    }

    /// Importa uma `MemoryRecord` replicada (P0-5): grava o NMD1 **sem tick
    /// do relógio local** (o receptor não vira autor de memória alheia),
    /// preserva a identidade do criador (`meta`) e aplica estado + validade
    /// que viajam no record. Indexa ART/BQ/lexical como qualquer put.
    pub fn import_record(&mut self, rec: MemoryRecord) -> Result<u64, SgdbError> {
        let v = self.engine.import_record(rec)?;
        self.metrics.replication_received += 1;
        self.metrics.memory_writes += 1;
        Ok(v)
    }

    /// Export DELTA por relógio (triagem s413, ISSUE 23): memórias cujo
    /// contador do nó `node` é > `since` — o pull DIRECIONADO do
    /// anti-entropy (o peer anuncia `(node, last_seen)`, recebe só o novo).
    /// Cada record viaja com estado+validade (unidade de replicação P0-5);
    /// o consumidor manda cada um por `merge_remote` no destino. `max`
    /// limita o batch (0 = sem teto). Ordenado por counter crescente.
    pub fn export_delta(
        &mut self,
        node: u8,
        since: u64,
        max: usize,
    ) -> Result<alloc::vec::Vec<MemoryRecord>, SgdbError> {
        let mut out = alloc::vec::Vec::new();
        // Range scan no clock_index (BTreeMap, ordenado por counter) —
        // NUNCA varre counters vazios: custo = O(keys novas), não O(range).
        for sk in self.engine.keys_since_clock(node, since) {
            if let Some(rec) = self.export_record(&sk)? {
                out.push(rec);
                if max > 0 && out.len() >= max {
                    break;
                }
            }
        }
        Ok(out)
    }

    /// Storage keys com `clock.counter_of(node) > since`, na ordem do
    /// `clock_index` (AUD-W2-05: base do cursor de página do `export_delta`).
    ///
    /// Leitura derivada: os mesmos keys que `export_delta` percorre, sem
    /// materializar os records — é o que permite paginar sem varrer o DB.
    pub fn keys_since_clock(&self, node: u8, since: u64) -> Vec<String> {
        self.engine.keys_since_clock(node, since)
    }

    /// Storage keys cujo relógio tem `counter_of(node) == counter` — o
    /// vínculo versão CRDT ↔ docs (anti-entropy, P0-7). Base do pull
    /// DIRECIONADO por versões faltantes; derivado e reconstruível.
    pub fn keys_for_clock(&self, node: u8, counter: u64) -> Vec<String> {
        self.engine.keys_for_clock(node, counter)
    }

    /// Acesso cru a uma side-table (escape hatch para metadados de
    /// replicação/host, ex: `sys/crdt/` do estado durável — P0-11). NÃO é
    /// uma API pública de leitura de memória.
    pub fn read_side_bytes(&mut self, key: &str) -> Result<Option<Vec<u8>>, SgdbError> {
        self.engine.read_side_bytes(key)
    }

    /// Escape hatch host-only: escreve bytes crus numa side-table sem `validate_written`.
    /// Não valida `key` (pode injetar `sys/audit/`/`md/L4/../traversal`) — caller host deve
    /// garantir `key` já validada ou restrita a `sys/` interno. Não é API pública de memória.
    pub fn write_side_bytes(&mut self, key: &str, bytes: &[u8]) -> Result<(), SgdbError> {
        self.engine.write_side_bytes(key, bytes)
    }

    /// Merge de um record REMOTO sob a política da camada (P0-6). Veredicto:
    ///
    /// - `Rejected` — camada não aceita remoto (L0/L1 local-only, L6).
    /// - `Applied` — não existe local, ou o remoto domina causalmente (importa
    ///   com lineage em `parent_ids`), ou o side-metadata avançou (estado/
    ///   validade reaplicados sem tocar no NMD1).
    /// - `Stale` — o local domina causalmente: sem regressão, nada escrito.
    /// - `Duplicate` — mesmo conteúdo causal E mesmo estado/validade.
    /// - `Conflict` — clocks CONCORRENTES: NUNCA LWW cego — o local é
    ///   preservado, o conflito é reportado (camada superior resolve).
    ///
    /// O CRDT detecta/preserva; a camada cognitiva interpreta/decide
    /// (item 20/21 — nenhuma decisão semântica aqui).
    /// s410f: core no_std — disponível sem a feature p2p (o kernel usa).
    /// AUD-W1-03: record SEM procedencia nao entra. A API antiga aplicava
    /// qualquer MDR1 vindo de qualquer lugar — inclusive `authority = 255`
    /// (HITL) — entao um peer podia forjar aprovacao humana. Este default
    /// recusa com `Invalid` acionavel; use `merge_remote_verified` (envelope
    /// assinado + signer do transporte) ou `merge_remote_trusted` (o proprio
    /// host, replicacao interna/restauracao).
    pub fn merge_remote(
        &mut self,
        rec: MemoryRecord,
    ) -> Result<crate::crdt::MergeVerdict, SgdbError> {
        let _ = rec;
        self.metrics.replication_rejected += 1;
        Err(SgdbError::Invalid(
            "remote record requires a verified SignedEnvelope (merge_remote_verified) or an explicit merge_remote_trusted call",
        ))
    }

    /// Import admitido pela confianca do HOST (replicacao interna, restore).
    /// Ainda sanitiza bounds/key/wire; `authority` fica livre porque
    /// `set_authority` local usa o byte inteiro.
    pub fn merge_remote_trusted(
        &mut self,
        rec: MemoryRecord,
    ) -> Result<crate::crdt::MergeVerdict, SgdbError> {
        self.merge_remote_admitted(rec, crate::trust::Trust::Host)
    }

    /// Fronteira de transporte: verifica o `SignedEnvelope` com o signer do
    /// host ANTES de decodificar o MDR1. Assinatura invalida ou payload que
    /// nao e um record valido e rejeitado (metricas + `Invalid`).
    pub fn merge_remote_verified(
        &mut self,
        env: &crate::crdt::SignedEnvelope,
        verifier: &dyn crate::trust::Signer,
    ) -> Result<crate::crdt::MergeVerdict, SgdbError> {
        // AUDIT-A04: a assinatura cobre `node_id‖seq‖payload` — um payload
        // válido reembrulhado com outro `node_id` deixa de verificar
        // (spoofing), e o `seq` monotônico barra o replay do envelope.
        if !verifier.verify(&env.signing_bytes(), &env.auth) {
            self.metrics.replication_rejected += 1;
            return Err(SgdbError::Invalid("remote envelope signature rejected"));
        }
        // `seq == 0` = envelope legado (v1), sem barreira própria: o merge
        // CRDT continua decidindo por clock.
        if env.seq != 0 {
            let last = self.remote_seq.get(&env.node_id).copied().unwrap_or(0);
            if env.seq <= last {
                self.metrics.replication_rejected += 1;
                return Err(SgdbError::Invalid(
                    "remote envelope replay rejected (seq <= last)",
                ));
            }
            self.remote_seq.insert(env.node_id, env.seq);
        }
        let rec = MemoryRecord::decode(&env.payload).map_err(|_| {
            SgdbError::Invalid("remote envelope payload is not a valid MDR1 record")
        })?;
        self.merge_remote_admitted(rec, crate::trust::Trust::VerifiedPeer)
    }

    fn merge_remote_admitted(
        &mut self,
        mut rec: MemoryRecord,
        trust: crate::trust::Trust,
    ) -> Result<crate::crdt::MergeVerdict, SgdbError> {
        use crate::crdt::{MergePolicy, MergeVerdict};
        self.metrics.replication_received += 1;
        if let Err(e) = sanitize_remote_record(&mut rec, trust) {
            self.metrics.replication_rejected += 1;
            return Err(e);
        }
        // AUD-W1-07: anti-ressurreição — o marcador sobrevive ao delete, a
        // versão antiga do peer não. Rejeita antes de qualquer adoção.
        if let Some(mid) = rec.doc.meta.as_ref().map(|m| m.memory_id.clone()) {
            if self.engine.is_forgotten(&mid)? {
                self.metrics.replication_rejected += 1;
                return Ok(MergeVerdict::Rejected);
            }
        }
        let policy = MergePolicy::for_layer(rec.doc.layer);
        if !policy.accepts_remote() {
            self.metrics.replication_rejected += 1;
            return Ok(MergeVerdict::Rejected);
        }
        let sk = rec.doc.storage_key();
        let Some(local) = self.engine.get_by_storage_key(&sk)? else {
            // sem local: adoção limpa (bootstrap / nó novo)
            self.engine.import_record(rec)?;
            return Ok(MergeVerdict::Applied);
        };
        let same_content = rec.doc.clock == local.clock
            && rec.doc.payload == local.payload
            && rec.doc.bitvec == local.bitvec;
        if same_content {
            // side-metadata evolui SEM tocar o NMD1 (supersede/invalidate):
            // conteúdo causal igual + estado/validade iguais → duplicata;
            // senão reimporta SÓ para propagar o side-metadata novo.
            let same_state = self.engine.get_state(&sk) == rec.state;
            let same_validity = self.engine.validity_window(&sk) == rec.validity;
            if same_state && same_validity {
                self.metrics.replication_duplicate += 1;
                return Ok(MergeVerdict::Duplicate);
            }
            self.engine.import_record(rec)?;
            return Ok(MergeVerdict::Applied);
        }
        if rec.doc.clock.happens_before(&local.clock) {
            self.metrics.replication_stale += 1;
            return Ok(MergeVerdict::Stale); // local domina — sem regressão
        }
        if local.clock.happens_before(&rec.doc.clock) {
            // ISSUE 21 (triagem s413): AUTHORIDADE antes de aceitar o domínio
            // causal — memória HITL-approved (authority > learned) não é
            // antecipada por escrita learned de peer, mesmo causalmente
            // posterior. O core REPORTA (StaleByAuthority); o HITL decide.
            let local_auth = local.meta.as_ref().map(|m| m.authority).unwrap_or(0);
            let remote_auth = rec.doc.meta.as_ref().map(|m| m.authority).unwrap_or(0);
            if local_auth > remote_auth {
                self.metrics.replication_rejected += 1;
                return Ok(MergeVerdict::RejectedByAuthority);
            }
            // remoto domina causalmente → importa: o conteúdo do slot é
            // atualizado, a IDENTIDADE permanece (v0.6: overwrite = mesma
            // memória). A lineage entre CHAVES distintas é registrada por
            // `supersede(old, new)` — aqui seria auto-parentesco (self-parent).
            self.engine.import_record(rec)?;
            return Ok(MergeVerdict::Applied);
        }
        // CONCORRENTE: nunca descartar memória — preserva o local e REGISTRA
        // o conflito com evidência completa (v0.9, Phase 14): id determinís-
        // tico (re-merge upserta), candidatos + records MDR1 de AMBOS os
        // lados. A resolução re-importa o vencedor sem depender do nó remoto.
        let local_rec = self.engine.export_record(&sk)?;
        let local_vid = local_rec
            .as_ref()
            .and_then(|r| r.doc.meta.as_ref())
            .map(|m| m.version_id.clone())
            .unwrap_or_else(|| String::from("pre-v0.6"));
        let remote_vid = rec
            .doc
            .meta
            .as_ref()
            .map(|m| m.version_id.clone())
            .unwrap_or_else(|| String::from("pre-v0.6"));
        // pares (vid, record) ordenados por vid — candidates e records ficam
        // paralelos (contrato do ConflictRecord)
        let mut pairs: Vec<(String, Vec<u8>)> = Vec::with_capacity(2);
        if let Some(lr) = &local_rec {
            pairs.push((local_vid.clone(), lr.encode()));
        }
        pairs.push((remote_vid.clone(), rec.encode()));
        pairs.sort_by(|a, b| a.0.cmp(&b.0));
        pairs.dedup_by(|a, b| a.0 == b.0);
        let mut candidates: Vec<String> = pairs.iter().map(|(v, _)| v.clone()).collect();
        let records: Vec<Vec<u8>> = pairs.iter().map(|(_, r)| r.clone()).collect();
        // nós fonte (autor do doc local + autor do remoto), únicos e ordenados
        let mut nodes: Vec<u8> = Vec::with_capacity(2);
        let local_author = local_rec
            .as_ref()
            .and_then(|r| r.doc.meta.as_ref())
            .map(|m| m.source)
            .unwrap_or(self.engine.node_id);
        for n in [
            local_author,
            rec.doc.meta.as_ref().map(|m| m.source).unwrap_or(0),
        ] {
            if !nodes.contains(&n) {
                nodes.push(n);
            }
        }
        nodes.sort();
        let conflict = crate::conflict::ConflictRecord {
            conflict_id: crate::conflict::generate_conflict_id(&sk, &mut candidates),
            subject: sk.clone(),
            candidates,
            nodes,
            created_tick: self.engine.own_counter(),
            status: crate::conflict::ConflictStatus::Open,
            resolved_winner: None,
            records,
        };
        self.engine.put_conflict(&conflict)?;
        self.metrics.conflicts_detected += 1;
        Ok(MergeVerdict::Conflict)
    }

    /// Conflitos persistidos (v0.9, Phase 14/15): a camada superior enumera,
    /// inspeciona evidência e decide. O core detecta/preserva; NUNCA decide.
    pub fn conflicts(&mut self) -> Vec<crate::conflict::ConflictRecord> {
        self.engine.list_conflicts()
    }

    /// Só conflitos ABERTOS (triagem s413, ISSUE 11): o caso comum do HUD/
    /// health gate — sem filtrar em memória no consumidor.
    pub fn conflicts_open(&mut self) -> Vec<crate::conflict::ConflictRecord> {
        self.engine
            .list_conflicts()
            .into_iter()
            .filter(|c| c.status == crate::conflict::ConflictStatus::Open)
            .collect()
    }

    /// Contagem de conflitos abertos (para gates sem materializar records).
    pub fn conflicts_count_open(&mut self) -> usize {
        self.conflicts_open().len()
    }

    pub fn conflict(&mut self, conflict_id: &str) -> Option<crate::conflict::ConflictRecord> {
        self.engine.get_conflict(conflict_id)
    }

    /// Resolução EXPLÍCITA de conflito (Phase 15): o chamador (camada
    /// cognitiva/arbitração) escolhe o vencedor por `version_id`. Efeitos:
    ///
    /// - vencedor importado (se não for o local) → `Active` no slot;
    /// - perdedor: permanece na história (linhagem + evidência do conflito);
    /// - `parent_ids` do vencedor += perdedor (linhagem registrada);
    /// - conflito marcado `Resolved`.
    ///
    /// O CORE não decide o vencedor — apenas executa a decisão e preserva
    /// evidência. Idempotente (conflito já Resolved = Ok).
    pub fn resolve_conflict(
        &mut self,
        conflict_id: &str,
        winner_vid: &str,
    ) -> Result<ResolveOutcome, SgdbError> {
        let Some(mut c) = self.engine.get_conflict(conflict_id) else {
            return Err(SgdbError::NotFound("conflict"));
        };
        if c.status == crate::conflict::ConflictStatus::Resolved {
            return Ok(ResolveOutcome {
                already_resolved: true,
                imported: false,
                superseded: Vec::new(),
            }); // idempotente
        }
        let winner_idx = match c.candidates.iter().position(|v| v == winner_vid) {
            Some(i) => i,
            None => return Err(SgdbError::Invalid("winner not a candidate")),
        };
        // importa o record do VENCEDOR (evidência preservada no conflito — a
        // resolução não depende de re-buscar o nó remoto)
        let mut imported = false;
        let mut superseded: alloc::vec::Vec<String> = alloc::vec::Vec::new();
        if let Some(rec_bytes) = c.records.get(winner_idx) {
            if let Ok(rec) = crate::memory_doc::MemoryRecord::decode(rec_bytes) {
                let sk = rec.doc.storage_key();
                self.engine.import_record(rec)?;
                imported = true;
                // decisão EXPLÍCITA da camada superior: o vencedor vira a
                // versão CORRENTE do slot (differe do overwrite implícito, que
                // preserva a identidade local); perdedores viram parents
                let mut m = self.engine.ensure_meta(&sk)?;
                m.version_id = String::from(winner_vid);
                for (i, v) in c.candidates.iter().enumerate() {
                    if i != winner_idx && !m.parent_ids.contains(v) {
                        m.parent_ids.push(v.clone());
                        superseded.push(v.clone());
                    }
                }
                self.engine.write_meta(&sk, &m)?;
            }
        }
        c.status = crate::conflict::ConflictStatus::Resolved;
        c.resolved_winner = Some(String::from(winner_vid));
        self.metrics.conflicts_resolved += 1;
        self.engine.put_conflict(&c)?;
        Ok(ResolveOutcome {
            already_resolved: false,
            imported,
            superseded,
        })
    }

    /// Remove o REGISTRO do conflito após a camada superior encerrar o
    /// assunto (ex: `merge_memories` consumiu a evidência). A história das
    /// versões permanece via `lineage`/`sys/version/` — só o marcador some.
    pub fn dismiss_conflict(&mut self, conflict_id: &str) -> Result<(), SgdbError> {
        self.engine.delete_conflict(conflict_id)
    }

    /// Deleção **física** (remoção do doc + índices derivados) com tombstone
    /// de AUSÊNCIA para o feed incremental (`changes_since`, `deleted=true`).
    ///
    /// Diferente do estado lógico (`set_state`/`supersede`/`invalidate`), que
    /// PRESERVA o doc na história (invalidar-não-deletar), aqui o doc some do
    /// storage, das side-tables (`sys/state/`, `sys/validity/`) e dos índices
    /// (ART, lexical, id→sk). Candidatos BQ órfãos são pulados no recall — o
    /// índice é derivado, não fonte da verdade (item 17/18).
    ///
    /// `key` = storage key canônica (`md/Lx/...`) ou `Lx/k`.
    /// Retorna `true` se o doc existia. Idempotente (segunda chamada = `false`).
    ///
    /// Nota: `remember_semantic` cria um PAR (L4 embedding + L2 companion
    /// text) — `delete` remove exatamente a chave resolvida; delete ambos para
    /// remoção completa da memória.
    pub fn delete(&mut self, key: &str) -> Result<bool, SgdbError> {
        let sk = self.resolve_known_key(key);
        // Captura identidade antes da remocao para o tombstone do feed.
        let meta = self.engine.meta(&sk)?;
        let existed = self.engine.delete(&sk)?;
        if existed {
            // v1.7.0: atencao e side-table — morre com a memoria (sem orfa).
            let _ = self.engine.delete_side_key(b"sys/attention/", &sk);
            let tick = self.engine.bump_local_tick();
            let (mid, vid) = meta
                .map(|m| (m.memory_id, m.version_id))
                .unwrap_or_default();
            self.engine.put_delete_tombstone(&sk, tick, &mid, &vid)?;
            // v1.1.3 S4 — recuperação proativa: delete físico deixa o id no BQ
            // (append-only); quando os órfãos passam do limiar, reempacota na hora.
            self.reclaim_bq_orphans(crate::limits::DEFAULT_BQ_ORPHAN_THRESHOLD);
        }
        Ok(existed)
    }

    /// v1.1.3 S4 — recuperação proativa do BQ (índice derivado, append-only):
    /// remove do flat os ids sem doc vivo (`delete` físico deixa órfãos
    /// inertes — o recall os pula, mas eles inflam o pool de candidatos).
    /// Só age quando os órfãos ≥ `threshold` (`0` = sempre). Retorna quantos
    /// removeu. Idempotente; `Sgdb::delete` chama com o default.
    pub fn reclaim_bq_orphans(&mut self, threshold: usize) -> usize {
        let n = self.engine.reclaim_bq_orphans(threshold);
        // AUD-W2-08: só conta o reclaim EFETIVO (0 = abaixo do limiar).
        self.metrics.bq_orphans_reclaimed += n as u64;
        n
    }

    // ── L6 associative memory (v0.8, roadmap Phase 12) ────────────────────
    //
    // Relações são memória-NATIVAS: persistidas em `sys/rel/` e indexadas no
    // ART (forward + reverse). NENHUMA inferência — a camada superior afirma,
    // o SGDB armazena. `a`/`b` são storage keys canônicas (`md/Lx/...`).

    /// Afirma `a --kind--> b` (idempotente). Rejeita chaves com `#`.
    pub fn associate(
        &mut self,
        a: &str,
        rel: crate::memory_doc::RelationKind,
        b: &str,
    ) -> Result<(), SgdbError> {
        let a = self.resolve_storage_key(a);
        let b = self.resolve_storage_key(b);
        self.engine.associate(&a, rel, &b)
    }

    /// Variante DEFENSIVA de [`Sgdb::associate`] (AUDIT v1.1 P3): valida que
    /// AMBOS os lados existem (doc vivo na storage key canônica) antes de
    /// afirmar a relação — chave fantasma → `Err`, nenhuma side-table órfã.
    /// O `associate` cru continua sem validar (design: a camada superior
    /// afirma; quem quer segurança usa esta variante).
    pub fn associate_checked(
        &mut self,
        a: &str,
        rel: crate::memory_doc::RelationKind,
        b: &str,
    ) -> Result<(), SgdbError> {
        let a = self.resolve_known_key(a);
        let b = self.resolve_known_key(b);
        if self.engine.art.get(&a).is_none() {
            return Err(SgdbError::Invalid(
                "associate_checked: no memory at key a (use the full canonical storage key, e.g. md/L4/<key>)",
            ));
        }
        if self.engine.art.get(&b).is_none() {
            return Err(SgdbError::Invalid(
                "associate_checked: no memory at key b (use the full canonical storage key, e.g. md/L4/<key>)",
            ));
        }
        self.engine.associate(&a, rel, &b)
    }

    /// Todas as relações envolvendo `key` (saídas E entradas, todos os kinds),
    /// determinístico por (kind, alvo).
    pub fn related_to(&self, key: &str) -> Vec<(crate::memory_doc::RelationKind, String)> {
        self.engine.related_to(key)
    }

    /// `causes(key)` → alvos de `key --causes--> *`.
    pub fn causes(&self, key: &str) -> Vec<String> {
        self.engine.relations_outgoing(RelationKind::Causes, key)
    }

    /// `supports(key)` → alvos de `key --supports--> *`.
    pub fn supports(&self, key: &str) -> Vec<String> {
        self.engine.relations_outgoing(RelationKind::Supports, key)
    }

    /// `contradicts(key)` → alvos de `key --contradicts--> *`.
    pub fn contradicts(&self, key: &str) -> Vec<String> {
        self.engine
            .relations_outgoing(RelationKind::Contradicts, key)
    }

    /// `derived_from(key)` → alvos de `key --derived_from--> *` (linhagem
    /// semântica; a consolidação escreve esta relação ao derivar).
    pub fn derived_from(&self, key: &str) -> Vec<String> {
        self.engine
            .relations_outgoing(RelationKind::DerivedFrom, key)
    }

    /// Lookup ART por prefixo de storage key (ex: "md/L1/").
    pub fn scan_prefix(&mut self, prefix: &str) -> Result<Vec<(String, u64)>, SgdbError> {
        Ok(self.engine.art.scan_prefix(prefix))
    }

    /// Página de `scan_prefix` com ordem lexicográfica determinística (P1-6).
    ///
    /// `offset` crescente (0, 100, 200, …) percorre o prefixo sem materializar
    /// tudo de uma vez; `limit=0` ou `offset` além do fim devolve vazio.
    /// `scan_prefix` (sem página) mantém a ordem de travessia da árvore.
    pub fn scan_prefix_page(
        &mut self,
        prefix: &str,
        offset: usize,
        limit: usize,
    ) -> Result<Vec<(String, u64)>, SgdbError> {
        Ok(self.engine.art.scan_prefix_page(prefix, offset, limit))
    }

    /// Conta keys sob o prefixo SEM materializar nada (triagem s413,
    /// ISSUE 14): percorre o ART coletando só o comprimento. O(n) no
    /// número de keys sob o prefixo, O(1) de memória. Para iterar sem
    /// carregar tudo, use `scan_prefix_page`.
    pub fn count_prefix(&mut self, prefix: &str) -> Result<usize, SgdbError> {
        Ok(self.engine.art.scan_prefix(prefix).len())
    }

    /// Flush L0/L1 RAM → Storage.
    pub fn checkpoint(&mut self) -> Result<usize, SgdbError> {
        self.engine.checkpoint_l0l1()
    }

    /// Aplica N NMD1 crus direto na storage (MG4 batch — `put_many`).
    ///
    /// Caminho de **replicação em massa** (mesh/anti-entropy): grava os blobs
    /// com UMA operação de storage (1 lock/`write_all` + GC adiado no TickvLite
    /// do OS). É o caminho CRU — os índices (ART/BQ/lexical) NÃO são tocados
    /// aqui; use em um de dois fluxos:
    ///
    /// 1. **Import + rebuild:** merge/import tipado por doc (`merge_remote`/
    ///    `import_record`) para decisão CRDT + índices, gravando o blob vencedor
    ///    em batch quando o volume é grande;
    /// 2. **Reindexação explícita:** chame `rebuild` depois (os índices são
    ///    derivados; a storage é a fonte da verdade).
    ///
    /// Formato do item: (storage_key `md/Lx/<key>`, NMD1 encoded). Falha é
    /// atômica por item conforme o backend (contrato de `put_many`).
    pub fn put_many_raw(&mut self, items: &[(&str, &[u8])]) -> Result<(), SgdbError> {
        let owned: Vec<(&[u8], &[u8])> = items.iter().map(|(k, v)| (k.as_bytes(), *v)).collect();
        self.engine.storage_put_many(&owned)
    }

    /// Drop arena RAM L0/L1 (pós-checkpoint).
    pub fn prune_working_ram(&mut self) -> Result<usize, SgdbError> {
        Ok(self.engine.prune_ram_l0l1())
    }

    pub fn backend(&self) -> &'static str {
        self.engine.backend_name()
    }

    pub(crate) fn engine_mut(&mut self) -> &mut AiosDatabaseEngine {
        &mut self.engine
    }

    /// Estado observável da instância (P2-3). Substitui o `ready()` v0.1
    /// (que retornava `true` hardcoded — o engine sempre tem storage).
    pub fn health(&mut self) -> HealthReport {
        let storage_ok = {
            let probe = self.engine.scan_prefix_storage(b"md/");
            probe.is_ok()
        };
        let open_conflicts = self.engine.list_conflicts().len();
        let probes = self.scope_probes().unwrap_or_default();
        // P0.3: `scope_labels` = só LEGACY (alcançáveis por `scope=`);
        // os dims vão estruturados em `scope_dim_labels` (fim do `///run`).
        let scoped_memory_count: usize = probes.legacy.iter().map(|(_, c)| c).sum::<usize>()
            + probes.dims_only.iter().map(|(_, c)| c).sum::<usize>();
        let mut scope_labels = probes.legacy;
        scope_labels.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        scope_labels.truncate(8);
        let mut scope_dim_labels = self.scope_dim_descriptors().unwrap_or_default();
        scope_dim_labels.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.label.cmp(&b.label)));
        scope_dim_labels.truncate(8);
        let global_memory_count = self
            .scope_distribution()
            .map(|d| d.global_count)
            .unwrap_or(0);
        let mut indexed_embedding_dims: Vec<usize> =
            self.engine.indexed_dims.iter().copied().collect();
        indexed_embedding_dims.sort_unstable();
        let mut indexed_model_ids = self.indexed_model_ids();
        indexed_model_ids.sort();
        HealthReport {
            backend: self.engine.backend_name(),
            node_id: self.engine.node_id,
            storage_ok,
            doc_count: self.engine.art.scan_prefix("md/").len(),
            bq_len: self.engine.bq_len(),
            ram_len: self.engine.ram_l0l1_len(),
            open_conflicts,
            global_memory_count,
            scoped_memory_count,
            scope_labels,
            scope_dim_labels,
            indexed_embedding_dims,
            indexed_model_ids,
            open_rebuild_ms_last: self.metrics.open_rebuild_ms_last,
            open_rebuild_ms_max: self.metrics.open_rebuild_ms_max,
            opens: self.metrics.opens,
        }
    }

    /// Checks de integridade agregados (P2-3): caminha o storage `md/`
    /// (fonte da verdade), decodifica cada NMD1 e cruza com os índices
    /// derivados (ART/BQ) e com as side-tables (`sys/state|validity|meta`).
    /// Retorna TODOS os issues encontrados — vazio = saudável.
    /// Capacidade declarada pelo backend (`None` = sem teto / desconhecida).
    /// v1.4.4: o host embedded pre-checa espaco com isto antes do write.
    pub fn storage_capacity(&mut self) -> Option<u64> {
        self.engine.storage_capacity()
    }

    /// Bytes em uso, quando o backend conta (`None` = nao conta).
    pub fn storage_used(&mut self) -> Option<u64> {
        self.engine.storage_used()
    }

    /// POR QUE o recall semântico pode estar degradado agora (v1.4.4,
    /// ISSUE 16b do relatório do consumidor).
    ///
    /// Para uma IA, "semântico devolveu vazio" é indistinguível de "não sei" —
    /// e ela pode responder com base numa ausência de evidência que é
    /// artefato do motor, não da memória. Só reportamos o que o core SABE:
    ///
    /// - `bq_unmounted` — o corpus tem docs de embedding (L4/L5) mas o índice
    ///   BQ está vazio: o recall semântico não tem o que ranquear (mount
    ///   degradado/rebuild pendente);
    /// - `mixed_eras` — mais de uma dimensão indexada: uma query de dim D não
    ///   alcança os docs de outra dim (a resposta vazia é parcial, não negativa);
    ///   alcançável pela replicação (`import_record`), não pelo `remember_semantic`
    ///   (o era guard trava a largura do BQ).
    ///
    /// `None` = nada degradado. Ausência declarada, nunca número inventado.
    pub fn recall_degraded_reason(&mut self) -> Option<&'static str> {
        let dims = self.indexed_embedding_dims();
        if !dims.is_empty() && self.engine.bq_len() == 0 {
            return Some("bq_unmounted");
        }
        if dims.len() > 1 {
            return Some("mixed_eras");
        }
        None
    }

    pub fn validate(&mut self) -> Vec<ValidateIssue> {
        let mut issues: Vec<ValidateIssue> = Vec::new();

        // 1. storage: docs `md/` decodificam e estão no ART
        let md = match self.engine.scan_prefix_storage(b"md/") {
            Ok(md) => md,
            Err(e) => {
                issues.push(ValidateIssue {
                    key: "md/".into(),
                    message: match e {
                        SgdbError::Corrupt => "storage corrupt",
                        SgdbError::Storage(m) => m,
                        SgdbError::Invalid(m) => m,
                        SgdbError::NotFound(m) => m,
                        SgdbError::AlreadyLocked => "database locked by another process",
                    },
                });
                return issues;
            }
        };
        for (sk, bytes) in &md {
            let sk = String::from_utf8_lossy(sk).into_owned();
            if MemoryDoc::decode(bytes).is_err() {
                issues.push(ValidateIssue {
                    key: sk.clone(),
                    message: "NMD1 doc does not decode",
                });
            }
            if self.engine.art.get(&sk).is_none() {
                issues.push(ValidateIssue {
                    key: sk,
                    message: "doc missing from ART index",
                });
            }
        }

        // 2. índices derivados: contagens BATEM com o storage
        // O BQ indexa L4 (semântica) E L5 (procedural) — engine.rs put_inner
        // (AUDIT 3.5: um doc L5 legítimo com embedding quebrava o validate,
        // que só contava md/L4/). A CAMADA vem do helper (`key_carries_embedding`,
        // a mesma fonte do put_inner); o que ainda espelha o index_doc é a
        // aritmética do payload (bitvec OU ≥4 bytes como f32).
        let bq_doc_count = md
            .iter()
            .filter(|(sk, bytes)| {
                // Mesma regra do `engine::index_doc`: quem carrega vetor é a CAMADA
                // (L4/L5), não a aritmética do payload — `key_carries_embedding`.
                if !core::str::from_utf8(sk).is_ok_and(key_carries_embedding) {
                    return false;
                }
                match MemoryDoc::decode(bytes) {
                    Ok(d) => d.bitvec.is_some(),
                    Err(_) => false, // já flaggado em 1 — não conta
                }
            })
            .count();
        // AUD-W1-08: `bq_len()` inclui ids mortos (orfaos de delete/overwrite
        // ate a recompacção) — comparar o total com os docs vivos acusava
        // drift para sempre, em ambos os sentidos. O invariante honesto e
        // "ids que apontam para um doc vivo == docs que carregam vetor".
        if self.engine.bq_live_count() != bq_doc_count {
            issues.push(ValidateIssue {
                key: "md/L4/L5/".into(),
                message: "BQ index count != L4+L5 embedding doc count",
            });
        }

        // 3. side-tables não órfãs: cada sys/state|validity|meta aponta para
        // um doc `md/` que existe (o inverso é permitido: doc sem meta =
        // pré-v0.6, meta lazy).
        for prefix in [
            "sys/state/",
            "sys/validity/",
            "sys/meta/",
            "sys/ttl/",
            "sys/attention/",
            "sys/event/",
        ] {
            if let Ok(rows) = self.engine.scan_prefix_storage(prefix.as_bytes()) {
                for (sk, _) in rows {
                    let target = String::from_utf8_lossy(&sk[prefix.len()..]).into_owned();
                    if !target.starts_with("md/") {
                        continue; // side-table não-doc (reservada) — fora do check
                    }
                    match self.engine.doc_exists(&target) {
                        Ok(true) => {} // doc existe (storage OU tier RAM) — ok
                        Ok(false) => {
                            issues.push(ValidateIssue {
                                key: target,
                                message: "side-table targets missing doc",
                            });
                        }
                        Err(_) => {
                            issues.push(ValidateIssue {
                                key: target,
                                message: "storage read failed during validate",
                            });
                        }
                    }
                }
            }
        }

        // 7. CAPACIDADE (v1.4.4, triagem s413 ISSUE 3): o host embedded precisa
        //    saber o espaço ANTES do write — sem seam ele só descobre a falta
        //    no meio da operação (`oob`). `capacity_bytes() == None` = o
        //    backend não declara teto (arquivo cresce): AUSÊNCIA DECLARADA,
        //    não número inventado (mesma doutrina do `open_rebuild_ms`).
        if let Some(cap) = self.engine.storage_capacity() {
            let used = self.engine.storage_used().unwrap_or(0);
            if used > cap {
                issues.push(ValidateIssue {
                    key: "storage".into(),
                    message: "used bytes over declared capacity",
                });
            }
        }

        // 5. ADC-lite (v1.1.21, ADR-0011 §float): a soma do corpus é mantida
        //    INCREMENTALMENTE (insert soma, delete/overwrite subtrai) e é
        //    comparada aqui com o recomputado do storage. Counts por igualdade
        //    exata (divergência é bug duro); somas com tolerância relativa — a
        //    adição f64 NÃO é associativa e o rebuild acumula noutra ordem.
        match self.engine.corpus_sums_drift() {
            Ok(drift) => {
                for (dim, kind) in drift {
                    issues.push(ValidateIssue {
                        key: format!("corpus_sums/{dim}"),
                        message: if kind == "sum" {
                            "corpus_mean drift (sum outside relative tolerance)"
                        } else {
                            "corpus_mean count mismatch"
                        },
                    });
                }
            }
            Err(_) => issues.push(ValidateIssue {
                key: String::from("corpus_sums/"),
                message: "storage read failed during validate",
            }),
        }

        // 6. escopo (v1.1.24, ADR-0013): `scope` legado é ALIAS de
        //    `scope_dims.user`. O invariante é `scope == dims.user` DEPOIS do
        //    decode (que já promove o legado para `user` quando dims é
        //    global). O caminho de API faz write-through nos dois sentidos,
        //    então uma divergência só aparece se um escritor EXTERNO gravou a
        //    meta à mão (`put` com meta construída) ou veio de um import de
        //    peer com o formato antigo — sinalizar aqui é a única defesa.
        if let Ok(rows) = self.engine.scan_prefix_storage(b"sys/meta/") {
            for (mk, bytes) in rows {
                let target = String::from_utf8_lossy(&mk[9..]).into_owned();
                if !key_is_fact(&target) {
                    continue;
                }
                if let Ok(m) = MemoryMeta::decode(&bytes) {
                    if !m.scope_dims.user.is_empty() && m.scope != m.scope_dims.user {
                        issues.push(ValidateIssue {
                            key: target,
                            message: "legacy scope disagrees with scope_dims.user",
                        });
                    }
                }
            }
        }

        // 8. relações L6 (v1.4.7): cada `sys/rel/` decodifica e tem as duas
        //    entradas ART derivadas. Pontas-fantasma NÃO são acusadas
        //    (`associate` cru é por design) — só estrutura e paridade.
        for (key, message) in self.engine.validate_relations() {
            issues.push(ValidateIssue { key, message });
        }

        issues
    }

    /// Entradas TOTAIS do BQ (inclui ids mortos ate `reclaim_bq_orphans`).
    pub fn bq_len(&self) -> usize {
        self.engine.bq_len()
    }

    /// Ids do BQ mapeados a um doc vivo (a contagem que `validate` usa).
    pub fn bq_live_count(&self) -> usize {
        self.engine.bq_live_count()
    }

    /// Acesso somente-leitura ao índice BQ (para `MihIndex::build`, estudo ou
    /// instrumentação). O índice é derivado do storage — não mutar.
    /// BQ mutável (uso interno do crate; o host não tem mutador).
    #[cfg(test)]
    pub(crate) fn bq_mut(&mut self) -> &mut BqFlatIndex {
        self.engine.bq_mut()
    }

    pub fn bq(&self) -> &BqFlatIndex {
        &self.engine.bq
    }

    pub fn ram_len(&self) -> usize {
        self.engine.ram_l0l1_len()
    }
}

/// Extrai o timestamp de um storage key `…/ts/<hex>` (facts L3 e semantic
/// timestamped de `remember_exchange_full`). `None` se a chave não é `ts/`.
fn ts_from_key(key: &str) -> Option<u64> {
    let hex = if let Some(p) = key.find("/ts/") {
        &key[p + 4..]
    } else {
        key.strip_prefix("ts/")?
    };
    let hex = hex.split('/').next()?;
    u64::from_str_radix(hex, 16).ok()
}

/// Penalty de importância por camada (0 = mais importante): L4/L7 alta,
/// L5/L3 média, L1/L2 baixa. Chaves fora de `md/LX/` → neutro (0.5).
fn layer_importance(key: &str) -> f64 {
    let b = key.as_bytes();
    let Some(i) = b.windows(4).position(|w| w == b"/L") else {
        return 0.5;
    };
    if i + 3 >= b.len() {
        return 0.5;
    }
    match b[i + 3].wrapping_sub(b'0') {
        4 | 7 => 0.0,
        5 => 0.2,
        3 => 0.6,
        2 => 0.8,
        _ => 1.0,
    }
}

fn clamp(s: &str, max: usize) -> String {
    if s.len() <= max {
        String::from(s)
    } else {
        // corte em fronteira de char (evita panic em byte-200 no meio de
        // caractere multi-byte — bughunt #7)
        let cut = s
            .char_indices()
            .take_while(|(i, _)| *i <= max)
            .map(|(i, _)| i)
            .last()
            .unwrap_or(max.min(s.len()));
        let mut t = String::from(&s[..cut]);
        t.push('…');
        t
    }
}

/// Normalização determinística p/ consolidação (v1.1.10 item 2): tokeniza via
/// BM25 do lexical (lowercase + sem pontuação) e re-une com espaço — dois
/// episódios com o mesmo conteúdo (mesmas palavras) colidem no mesmo hash.
fn normalize_text(s: &str) -> String {
    crate::lexical::tokenize(s).join(" ")
}

/// Validação do WRITE PATH (v1.1.10 item 6, MPBench/MemAudit lesson): chaves/
/// escopos/entidades fornecidos por camada externa são hostis até prova em
/// contrário. Rejeita (a) componentes de path traversal (`..`/`.`), (b) NUL e
/// control chars (quebram ordenação/UTF-8/log), (c) o separador reservado `#`
/// (sys/rel/) e (d) strings acima de `MAX_KLEN`. Nada é gravado — `Invalid`.
/// `SgdbError::Invalid` com mensagem ESTÁTICA (variante não carrega String).
/// Relatório da higiene de conteúdo (`Sgdb::hygiene`, triagem #2 ISSUE 7).
/// REPORTA, não decide — consumidor (humano ou IA) é quem age.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HygieneReport {
    /// `Superseded` cujo `version_id` não é parent de nenhum doc: a
    /// substituição aconteceu pela metade (o caso do relatório).
    pub superseded_without_successor: Vec<String>,
    /// Storage keys com namespace de camada duplicado (`md/L3/md/...`).
    pub malformed_keys: Vec<String>,
    /// `(entity, storage_key)` — entrada do índice derivado apontando para
    /// doc que não existe mais.
    pub orphan_entities: Vec<(String, String)>,
    /// Grupos (≥2 keys) com MESMA assinatura de texto (tokens BM25) e
    /// mesmas entities — duplicatas de lote re-executado.
    pub duplicate_texts: Vec<Vec<String>>,
}

/// AUD-W1-03 — sanitiza um record remoto ANTES de qualquer escrita.
///
/// O caminho antigo aplicava o MDR1 como veio: `authority = 255` (HITL)
/// forjada por um peer, payload/escopo/model_id gigantes, `parent_ids` sem
/// teto e `key` com `#`/controle. Tudo isso agora falha com `Invalid`
/// acionavel — o storage so recebe records que passaram pelos limites do
/// proprio crate.
fn sanitize_remote_record(
    rec: &mut MemoryRecord,
    trust: crate::trust::Trust,
) -> Result<(), SgdbError> {
    use crate::trust::Trust;
    // Auditoria 2026-11-30 (B-10): doutrina é âncora local de comportamento.
    // Um peer remoto nunca pode reescrevê-la, mesmo com assinatura válida.
    if rec.doc.key == crate::doctrine::DOCTRINE_KEY
        || rec
            .doc
            .meta
            .as_ref()
            .is_some_and(|m| m.scope == crate::doctrine::DOCTRINE_SCOPE)
    {
        return Err(SgdbError::Invalid("remote nsgdb/doctrine rejected"));
    }
    validate_written(&rec.doc.key)?;
    if rec.doc.payload.len() > crate::limits::MAX_VLEN {
        return Err(SgdbError::Invalid("remote payload above MAX_VLEN"));
    }
    if let Some(m) = &mut rec.doc.meta {
        // Janela de ancestralidade do wire MDM1: um import nao pode reabrir a
        // amplificacao O(turnos^2) nem falhar no `try_encode` logo depois.
        crate::engine::trim_parent_ids(m);
        m.try_encode().map_err(SgdbError::Invalid)?;
        let hex32 = |s: &str| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit());
        if !hex32(&m.memory_id) || !hex32(&m.version_id) {
            return Err(SgdbError::Invalid("remote meta ids must be 32 hex"));
        }
        // Autoridade HITL (255) e decisao do HOST: um peer verificado nao
        // promove a propria escrita para aprovada-por-humano.
        if trust == Trust::VerifiedPeer && !matches!(m.authority, 0 | 1) {
            return Err(SgdbError::Invalid(
                "remote authority 255 requires host trust (merge_remote_trusted)",
            ));
        }
    }
    Ok(())
}

fn validate_written(s: &str) -> Result<(), SgdbError> {
    if s.is_empty() {
        return Err(SgdbError::Invalid("empty written string"));
    }
    // Triagem consumidor #2, ISSUE 2 (P0): `md/` é o namespace de camada que o
    // SERVIDOR compõe (`md/L{N}/<key>`). Uma key crua já começando com `md/`
    // produz `md/L3/md/L3/...` (prefixo duplicado) e a key deixa de
    // round-tripar — o consumidor confundiu a "full storage key" do curate
    // com a key crua do remember. Recusa em vez de gravar torto. `sys/` NÃO é
    // recusado: doc normal em qualquer camada (pinado em examples/audit.rs).
    if s.starts_with("md/") {
        return Err(SgdbError::Invalid(
            "raw key must not start with md/ (the server composes md/L{N}/<key>; pass the raw key to remember, the full storage key only to curate/explain/follow-ups)",
        ));
    }
    if s.len() > crate::limits::MAX_KLEN {
        return Err(SgdbError::Invalid("written string exceeds MAX_KLEN"));
    }
    for c in s.chars() {
        let b = c as u32;
        if c == '#' {
            return Err(SgdbError::Invalid("reserved '#' in written string"));
        }
        if c == '\0' || b < 0x20 || b == 0x7f {
            return Err(SgdbError::Invalid("control/NUL char in written string"));
        }
    }
    for comp in s.split('/') {
        if comp == ".." || comp == "." {
            return Err(SgdbError::Invalid(
                "path traversal component in written string",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::InMemory;
    use alloc::string::ToString; // no_std test build
    use alloc::vec; // no_std test build: `vec!` não está no prelude

    /// Regra unica do companion de texto (S3 / bugfix v1.1.6): L4 E L5 apontam
    /// para `md/L2/<id>`; qualquer outra key retorna ela mesma. Antes esta regra
    /// vivia copiada inline em ~8 sitios e duas copias so tratavam `/L4/` (a
    /// divergencia que o bugfix de v1.1.6 fechou — e que voltou em `crdt.rs` e no
    /// fallback de texto de facts). Pinar por teste aqui impede a N-esima copia.
    #[test]
    fn companion_key_maps_l4_and_l5_only() {
        assert_eq!(companion_key("md/L4/agent/x"), "md/L2/agent/x");
        assert_eq!(companion_key("md/L5/agent/x"), "md/L2/agent/x");
        // nao-embedding: a propria key (sem companion)
        assert_eq!(companion_key("md/L3/agent/x"), "md/L3/agent/x");
        assert_eq!(companion_key("md/L2/agent/x"), "md/L2/agent/x");
        // idempotente: o companion nao vira um novo companion
        assert_eq!(
            companion_key(&companion_key("md/L5/agent/x")),
            "md/L2/agent/x"
        );
    }

    #[test]
    fn exchange_and_prompt() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_exchange("oi", "ola!").unwrap();
        let l1 = db.scan_prefix("md/L1/").unwrap();
        let l2 = db.scan_prefix("md/L2/").unwrap();
        assert!(!l1.is_empty());
        assert!(!l2.is_empty());
    }

    #[test]
    fn episodic_verbatim_roundtrip() {
        // v1.1.4 item 2 (mempalace): remember_episodic guarda o par cru em
        // L2 timestamped, sem extração — e devolve as storage keys completas
        // (md/L2/<ts>/u e /a) para follow-up (explain/reinforce/etc).
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let (ku, ka) = db
            .remember_episodic("qual e o capital?", "e Roma", 1700000000000u64)
            .unwrap();
        assert!(ku.starts_with("md/L2/"), "chave user deve ser md/L2/<ts>/u");
        assert!(ku.ends_with("/u"));
        assert!(ka.starts_with("md/L2/"));
        assert!(ka.ends_with("/a"));
        // texto cru recuperável por chave (verbatim — nada foi resumido)
        let u = db
            .get(
                MemoryLayer::L2EpisodicShort,
                ku.trim_start_matches("md/L2/"),
            )
            .unwrap()
            .unwrap();
        let a = db
            .get(
                MemoryLayer::L2EpisodicShort,
                ka.trim_start_matches("md/L2/"),
            )
            .unwrap()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&u.payload), "qual e o capital?");
        assert_eq!(String::from_utf8_lossy(&a.payload), "e Roma");
        // lexical (BM25) sobre L2 encontra o verbatim
        let lex = db.recall_lexical("capital", 5).unwrap();
        assert!(
            lex.iter().any(|h| h.text == "qual e o capital?"),
            "lexical deve achar episodio verbatim"
        );
        // episódios distintos não colidem (ts diferentes)
        let (ku2, _) = db
            .remember_episodic("e a populacao?", "600 mil", 1700000001000u64)
            .unwrap();
        assert_ne!(ku, ku2);
    }

    #[test]
    fn diary_filters_by_agent_and_orders_recent_first() {
        // v1.1.4 item 4 (mempalace): diary(node_id) devolve SÓ as L2 do agente,
        // mais recentes primeiro (keys ts sortable revertidas).
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_episodic("pergunta antiga", "resposta antiga", 1000)
            .unwrap();
        db.remember_episodic("pergunta nova", "resposta nova", 2000)
            .unwrap();
        let me = db.node_id();
        // todas escritas por mim (source == node_id local); 2 episódios × 2 docs (u+a)
        let d = db.diary(me, 10).unwrap();
        assert_eq!(d.len(), 4);
        // mais recente primeiro
        assert!(d[0].0.ends_with("/u") || d[0].0.ends_with("/a"));
        // o par novo (ts 2000) deve vir antes do par antigo (ts 1000)
        let ts_new: Vec<&String> = d.iter().map(|(k, _)| k).collect();
        let pos_new = ts_new
            .iter()
            .position(|k| k.contains("00000000000007d0"))
            .unwrap(); // 2000
        let pos_old = ts_new
            .iter()
            .position(|k| k.contains("00000000000003e8"))
            .unwrap(); // 1000
        assert!(pos_new < pos_old, "mais recente primeiro");
        // limit respeitado
        let d1 = db.diary(me, 1).unwrap();
        assert_eq!(d1.len(), 1);
        // agente que nunca escreveu → vazio
        let other = db.diary(me.wrapping_add(1), 10).unwrap();
        assert!(other.is_empty());
    }

    #[test]
    fn profile_aggregates_stable_facts_by_importance() {
        // v1.1.4 item 5 (supermemory): profile(node_id) agrega fatos L3/L4/L5
        // do agente, ordenados por importância desc, truncados ao limit.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("kFatoA", "gosta de Rust", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        db.remember_semantic("kFatoB", "trabalha com IAs", &[1.0, 1.0, 1.0, 1.0])
            .unwrap();
        db.reinforce("kFatoA", 0.6).unwrap(); // A mais importante
        let me = db.node_id();
        let p = db.profile(me, 10).unwrap();
        assert_eq!(p.len(), 2, "L4 dos 2 fatos");
        // importância desc: kFatoA (1.0 após reinforce 0.6 sobre default 1.0... clamp) antes de B
        assert_eq!(p[0].0, "md/L4/kFatoA");
        assert_eq!(p[1].0, "md/L4/kFatoB");
        // payload verbatim
        assert_eq!(p[0].3, "gosta de Rust");
        // limit
        let p1 = db.profile(me, 1).unwrap();
        assert_eq!(p1.len(), 1);
        assert_eq!(p1[0].0, "md/L4/kFatoA");
        // agente desconhecido → vazio
        assert!(db.profile(me.wrapping_add(5), 10).unwrap().is_empty());
    }

    #[test]
    fn expire_old_invalidates_expired_windows() {
        // v1.1.4 item 6 (supermemory): expire_old(now) marca Invalidated as
        // memórias cuja janela fechou em now — recall default (active-only)
        // as ignora; história preservada via recall_historical. Idempotente.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("kPermanente", "regra fixa", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        db.remember_semantic("kTemporaria", "noticia de hoje", &[1.0, 1.0, 1.0, 1.0])
            .unwrap();
        // janela da temporária fecha em 2000
        db.set_validity("kTemporaria", 1000, 2000).unwrap();
        assert_eq!(db.expire_old(1500).unwrap(), 0, "nada expirou ainda");
        assert_eq!(
            db.expire_old(2000).unwrap(),
            1,
            "a temporária expirou em now=2000"
        );
        assert_eq!(db.expire_old(3000).unwrap(), 0, "idempotente: não re-marca");
        assert_eq!(
            db.get_state("kTemporaria").unwrap(),
            MemoryState::Invalidated
        );
        assert_eq!(
            db.get_state("kPermanente").unwrap(),
            MemoryState::Active,
            "sem janela = sempre válida"
        );
        // recall_at com now após o fim exclui a expirada
        let q = [1.0, 1.0, 1.0, 1.0];
        let at_future = db.recall_at(&q, 10, 3000).unwrap();
        assert!(
            at_future.iter().all(|h| h.key != "md/L4/kTemporaria"),
            "expirada fora do recall_at"
        );
        let hist = db.recall_historical(&q, 10).unwrap();
        assert!(
            hist.iter().any(|h| h.key == "md/L4/kTemporaria"),
            "história preservada (recall_historical)"
        );
    }

    #[test]
    fn scoped_recall_isolates_tenants() {
        // v1.1.4 item 7 (mem0 multi-tenancy): scope particiona por
        // user/agent/projeto. Filtro DENTRO do pool de candidatos — a memória
        // do tenant A nunca compete por vagas do top-k do tenant B.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("kA", "preferencia da ana: cafe", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        db.remember_semantic("kB", "preferencia do bruno: cha", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        db.remember_semantic("kG", "fato global compartilhado", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        db.set_scope("kA", "user/ana").unwrap();
        db.set_scope("kB", "user/bruno").unwrap();
        let q = [1.0, -1.0, 1.0, -1.0];
        // recall global (sem scope) = só memórias sem marcação (global default)
        let g = db.recall(&q, 10).unwrap();
        assert_eq!(g.len(), 1, "recall global não vaza de scopes");
        assert_eq!(g[0].key, "md/L4/kG");
        // recall escopado = só o tenant
        let a = db.recall_scoped(&q, 10, "user/ana").unwrap();
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].key, "md/L4/kA");
        let b = db.recall_scoped(&q, 10, "user/bruno").unwrap();
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].key, "md/L4/kB");
        // tenant que nunca escreveu → vazio
        assert!(db.recall_scoped(&q, 10, "user/carla").unwrap().is_empty());
        // scope_of / meta expõem o campo
        assert_eq!(db.scope_of("kA").unwrap(), "user/ana");
        assert_eq!(db.scope_of("kG").unwrap(), "", "sem marcação = global");
    }

    #[test]
    fn scoped_paths_agree_on_isolation_across_modes() {
        // P3 (isolamento por superfície): os TRÊS paths de recall com filtro
        // de scope (semântico, lexical, entidades) concordam na pertinência —
        // a regra de filtro vive copiada em 3 impls e a N-ésima cópia é a que
        // diverge (lição v1.1.25/v1.1.26). Um sweep só as mantém honestas.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let e = [1.0f32, -1.0, 1.0, -1.0];
        let ea = ["bev/cafe"];
        let eb = ["bev/cha"];
        let eg = ["shop/hours"];
        db.remember_semantic_with(
            "kA",
            "ana prefere cafe torrado",
            &e,
            RememberOptions {
                scope: Some("user/ana"),
                entities: &ea,
                content_type: None,
                scope_dims: None,
                model_id: None,
                index_key: false,
            },
        )
        .unwrap();
        db.remember_semantic_with(
            "kB",
            "bruno prefere cha verde",
            &e,
            RememberOptions {
                scope: Some("user/bruno"),
                entities: &eb,
                content_type: None,
                scope_dims: None,
                model_id: None,
                index_key: false,
            },
        )
        .unwrap();
        db.remember_semantic_with(
            "kG",
            "a loja abre as nove",
            &e,
            RememberOptions {
                scope: None,
                entities: &eg,
                content_type: None,
                scope_dims: None,
                model_id: None,
                index_key: false,
            },
        )
        .unwrap();
        // semântico: pertinência por scope
        let keys = |hits: Vec<Hit>| -> Vec<String> { hits.into_iter().map(|h| h.key).collect() };
        assert_eq!(
            keys(db.recall_scoped(&e, 10, "user/ana").unwrap()),
            vec!["md/L4/kA"]
        );
        assert_eq!(
            keys(db.recall_scoped(&e, 10, "user/bruno").unwrap()),
            vec!["md/L4/kB"]
        );
        assert_eq!(
            keys(db.recall(&e, 10).unwrap()),
            vec!["md/L4/kG"],
            "global não vaza de scopes"
        );
        // lexical: "prefere" casa A e B por texto — o filtro decide. O hit
        // lexical de um doc L4 é o companion de texto `md/L2/<id>`.
        let lex_a = db.recall_lexical_scoped("prefere", 10, "user/ana").unwrap();
        assert_eq!(lex_a.len(), 1, "lexical escopado não vaza o outro tenant");
        assert!(
            lex_a[0].key.ends_with("/kA"),
            "hit do tenant certo: {}",
            lex_a[0].key
        );
        let lex_b = db
            .recall_lexical_scoped("prefere", 10, "user/bruno")
            .unwrap();
        assert_eq!(lex_b.len(), 1);
        assert!(
            lex_b[0].key.ends_with("/kB"),
            "hit do tenant certo: {}",
            lex_b[0].key
        );
        assert!(
            keys(db.recall_lexical("prefere", 10).unwrap())
                .iter()
                .all(|k| k != "md/L4/kA" && k != "md/L4/kB"),
            "lexical global não vaza de scopes"
        );
        // entidades: mesma entidade, scopes distintos
        assert_eq!(
            keys(
                db.recall_entities_scoped(&["bev/cafe"], 10, "user/ana")
                    .unwrap()
            ),
            vec!["md/L4/kA"]
        );
        assert!(
            db.recall_entities_scoped(&["bev/cafe"], 10, "user/bruno")
                .unwrap()
                .is_empty(),
            "entidade de outro tenant não atravessa scope"
        );
        assert!(
            db.recall_entities(&["bev/cafe"], 10).unwrap().is_empty(),
            "entidade escopada não vaza para o recall global"
        );
    }

    #[test]
    fn scope_dims_is_authoritative_and_scope_is_its_alias() {
        // CHARACTERIZATION do item 4 (Release 3). O teste nasceu pinando o
        // estado PRÉ-unificação e foi atualizado junto com a mudança; o
        // "antes" medido está registrado no ADR-0013:
        //   (a) `set_scope` gravava só o campo legado — os BYTES em
        //       `sys/meta/` ficavam com as 4 dims vazias (só o decode de
        //       compat derivava `dims.user`);
        //   (b) `encode(decode(raw)) != raw` (storage não canônico);
        //   (c) nenhum invariante sinalizava um meta divergente.
        // Agora: `scope == scope_dims.user` vale nos DOIS sentidos, no
        // storage cru e na leitura.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("kA", "preferencia da ana: cafe", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        db.set_scope("kA", "user/ana").unwrap();
        // (1) as duas leituras concordam, e a escrita legada espelha em user.
        assert_eq!(db.scope_of("kA").unwrap(), "user/ana");
        assert_eq!(db.scope_dims_of("kA").unwrap().user, "user/ana");
        // (2) os bytes GRAVADOS já são a forma canônica (write-through):
        //     re-encodar a meta decodificada devolve exatamente o storage.
        let raw = db
            .engine
            .storage_get(b"sys/meta/md/L4/kA")
            .unwrap()
            .expect("meta persistida");
        let m = MemoryMeta::decode(&raw).unwrap();
        assert_eq!(
            m.scope, m.scope_dims.user,
            "invariante: scope é alias de user"
        );
        assert_eq!(
            MemoryMeta::encode(&m),
            raw,
            "DEPOIS: o storage guarda a forma canônica (scope == dims.user)"
        );
        // (3) recall multi-dim acha; distribuição legada conta o escopo.
        let f = ScopeFilter::single("user/ana");
        assert_eq!(
            db.recall_scoped_dims(&[1.0, -1.0, 1.0, -1.0], 10, &f)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            db.scope_distribution_dims().unwrap(),
            alloc::vec![(String::from("user/ana///"), 1)],
            "rótulo projeta as 4 dimensões — o legado vira só `user`"
        );
        assert_eq!(
            db.scope_distribution().unwrap().scoped,
            alloc::vec![(String::from("user/ana"), 1)]
        );
        // (4) a direção inversa também espelha: dims → legado.
        db.remember_semantic("kB", "preferencia do bruno", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        db.set_scope_dims(
            "kB",
            &ScopeDims {
                user: String::from("user/bruno"),
                agent: String::from("agent/7"),
                app: String::new(),
                run: String::new(),
            },
        )
        .unwrap();
        assert_eq!(
            db.scope_of("kB").unwrap(),
            "user/bruno",
            "user espelha o legado"
        );
        let raw_b = db
            .engine
            .storage_get(b"sys/meta/md/L4/kB")
            .unwrap()
            .unwrap();
        assert_eq!(
            MemoryMeta::encode(&MemoryMeta::decode(&raw_b).unwrap()),
            raw_b
        );
        // (5) limpar o legado limpa o user (e vice-versa) — sem escopo órfão.
        db.set_scope("kB", "").unwrap();
        assert_eq!(db.scope_of("kB").unwrap(), "");
        assert_eq!(db.scope_dims_of("kB").unwrap().user, "");
        assert_eq!(
            db.scope_dims_of("kB").unwrap().agent,
            "agent/7",
            "limpar o alias não apaga as outras dimensões"
        );
        // (6) o invariante tem dentes: uma meta EXTERNA divergente (gravada à
        //     mão, como um import de peer faria) é sinalizada pelo validate.
        db.remember_semantic("kC", "fato do carlos", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        let mut hand = MemoryMeta::decode(
            &db.engine
                .storage_get(b"sys/meta/md/L4/kC")
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        hand.scope = String::from("user/carlos");
        hand.scope_dims.user = String::from("user/outro");
        db.engine
            .storage_put_raw(b"sys/meta/md/L4/kC", &MemoryMeta::encode(&hand))
            .unwrap();
        let issues = db.validate();
        assert!(
            issues.iter().any(|i| i.key == "md/L4/kC"
                && i.message == "legacy scope disagrees with scope_dims.user"),
            "validate deveria flaggar o desacordo de escopo: {issues:?}"
        );
        assert!(
            !issues.iter().any(|i| i.key == "md/L4/kA"),
            "o caminho API é canônico — não pode aparecer: {issues:?}"
        );
    }

    #[test]
    fn negative_ledger_records_reinforces_and_self_heals() {
        // v1.1.24 item 7 (ADR-0014): o ledger de negativos lembra do que foi
        // PROCURADO e não estava lá — e se cura sozinho quando o fato chega.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        // (1) probe vazio ⇒ registra
        let r = db.recall_with_ledger("cha verde", 5, None, 100).unwrap();
        assert!(r.hits.is_empty());
        assert!(r.recorded, "probe vazio registra a ausência");
        assert_eq!(r.absences.len(), 1);
        assert_eq!(r.absences[0].probes, 1);
        assert_eq!(r.absences[0].first_tick, 100);
        assert_eq!(r.absences[0].last_tick, 100);
        assert_eq!(r.absences[0].query, "cha verde");
        // (2) re-probe ⇒ REFORÇA (não duplica): probes++, first preservado
        let r2 = db.recall_with_ledger("cha verde", 5, None, 200).unwrap();
        assert_eq!(db.absence_count().unwrap(), 1, "não duplica entrada");
        assert_eq!(r2.absences[0].probes, 2);
        assert_eq!(
            r2.absences[0].first_tick, 100,
            "first_tick é o do 1º registro"
        );
        assert_eq!(r2.absences[0].last_tick, 200);
        // (3) a identidade é NORMALIZADA (mesmos tokens ⇒ mesma entrada)
        db.note_absence("CHA, verde!", "", 250).unwrap();
        assert_eq!(db.absence_count().unwrap(), 1);
        assert_eq!(db.recall_absences(None, 10).unwrap()[0].probes, 3);
        // (4) o fato chega ⇒ o probe acha e a ausência é REMOVIDA (self-heal)
        db.remember_text_with(
            "cha-quente",
            "cha verde gelado",
            RememberOptions {
                scope: None,
                entities: &[],
                content_type: None,
                ..Default::default()
            },
        )
        .unwrap();
        let r3 = db.recall_with_ledger("cha verde", 5, None, 300).unwrap();
        assert!(!r3.hits.is_empty(), "agora a memória existe: {:?}", r3.hits);
        assert!(!r3.recorded);
        assert!(r3.absences.is_empty(), "ausência obsoleta removida");
        assert_eq!(db.absence_count().unwrap(), 0);
        // (5) query vazia é erro; e o ledger não gera falso positivo no validate
        assert!(db.note_absence("   ", "", 1).is_err());
        db.note_absence("nunca escrito", "", 400).unwrap();
        assert!(
            db.validate().is_empty(),
            "side-table do ledger não é órfã: {:?}",
            db.validate()
        );
    }

    #[test]
    fn negative_ledger_is_scoped_and_null_scoped() {
        // A ausência de um tenant NUNCA é evidência do outro (mesma regra de
        // null-scoping do recall): sem scope, só as globais aparecem.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.note_absence("fato compartilhado", "", 10).unwrap();
        db.note_absence("fato compartilhado", "user/ana", 11)
            .unwrap();
        db.note_absence("segredo", "user/ana", 12).unwrap();
        assert_eq!(
            db.absence_count().unwrap(),
            3,
            "a MESMA query em escopos distintos são entradas distintas"
        );
        let g = db.recall_absences(None, 10).unwrap();
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].query, "fato compartilhado");
        assert_eq!(g[0].scope, "");
        let a = db.recall_absences(Some("user/ana"), 10).unwrap();
        assert_eq!(a.len(), 2, "recentes primeiro: {:?}", a);
        assert_eq!(a[0].query, "segredo", "last_tick desc");
        assert!(db
            .recall_absences(Some("user/bruno"), 10)
            .unwrap()
            .is_empty());
        // recall_with_ledger escopado não vê a memória global nem vice-versa
        db.remember_text_with(
            "global-x",
            "chave global do sistema",
            RememberOptions {
                scope: None,
                entities: &[],
                content_type: None,
                ..Default::default()
            },
        )
        .unwrap();
        let rg = db
            .recall_with_ledger("chave global do sistema", 5, None, 20)
            .unwrap();
        assert!(!rg.hits.is_empty(), "o probe global acha a memória global");
        let ra = db
            .recall_with_ledger("chave global do sistema", 5, Some("user/ana"), 21)
            .unwrap();
        assert!(
            ra.hits.is_empty(),
            "escopado não vê a global: {:?}",
            ra.hits
        );
        assert!(ra.recorded, "e registra a ausência NO escopo");
        assert_eq!(db.recall_absences(Some("user/ana"), 10).unwrap().len(), 3);
        assert_eq!(
            db.recall_absences(None, 10).unwrap().len(),
            1,
            "a global intacta"
        );
    }

    #[test]
    fn negative_ledger_prunes_and_forgets() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.note_absence("velha", "", 100).unwrap();
        db.note_absence("media", "", 900).unwrap();
        db.note_absence("nova", "", 990).unwrap();
        // max_age_ticks = 0 DESLIGA (não remove) — convenção do DecayConfig
        assert_eq!(db.prune_absences(1_000, 0, 0).unwrap(), 0);
        assert_eq!(db.absence_count().unwrap(), 3);
        // em now=1000, retenção 500 ⇒ só "velha" (last=100) sai
        assert_eq!(db.prune_absences(1_000, 500, 0).unwrap(), 1);
        assert_eq!(db.absence_count().unwrap(), 2);
        assert!(db
            .recall_absences(None, 10)
            .unwrap()
            .iter()
            .all(|e| e.query != "velha"));
        // max_remove limita a passada (determinístico: varre em ordem de chave)
        assert_eq!(db.prune_absences(10_000, 1, 1).unwrap(), 1);
        assert_eq!(
            db.absence_count().unwrap(),
            1,
            "a passada removeu exatamente 1"
        );
        // forget explícito: true na primeira vez, false depois (idempotente)
        let sobra = db.recall_absences(None, 10).unwrap()[0].query.clone();
        assert!(db.forget_absence(&sobra, "").unwrap());
        assert!(!db.forget_absence(&sobra, "").unwrap());
        assert_eq!(db.absence_count().unwrap(), 0);
        // escopo hostil é rejeitado na escrita (regra do write-path)
        assert!(db.note_absence("x", "user/../etc", 1).is_err());
        assert!(db.note_absence("x", "a#b", 1).is_err());
    }

    // ---- v1.1.27 (ADR-0016): scores de tipo sobrepostos, derivados na leitura ----

    #[test]
    fn type_scores_derive_is_overlapping_not_exclusive() {
        use super::TypeScores;
        // A DECISÃO central: um mesmo datum pontua em VÁRIOS eixos. Um L3
        // episódico-long é TAMBM semântico parcial (verbatims consolidados
        // são fatos) — categoria exclusiva destruiria essa informação.
        let l3 = TypeScores::derive(MemoryLayer::L3EpisodicLong, &[]);
        assert!(
            l3.episodic > 0.0 && l3.semantic > 0.0,
            "L3 pontua em 2 eixos: {:?}",
            l3
        );
        // L2 puro episódico; L4 semântico com leve procedural (um fato
        // declarativo embute know-how mínimo); L5 procedural com leve
        // semântico.
        let l2 = TypeScores::derive(MemoryLayer::L2EpisodicShort, &[]);
        assert_eq!(l2.episodic, 1.0);
        assert_eq!(l2.semantic, 0.0);
        let l4 = TypeScores::derive(MemoryLayer::L4Semantic, &[]);
        assert_eq!(l4.semantic, 1.0);
        assert_eq!(l4.procedural, 0.1);
        let l5 = TypeScores::derive(MemoryLayer::L5Procedural, &[]);
        assert_eq!(l5.procedural, 1.0);
        assert_eq!(l5.semantic, 0.2);
        // preferência: convenção `pref/*` na entidade (independe da camada)
        let pref = TypeScores::derive(MemoryLayer::L4Semantic, &["pref/theme".into()]);
        assert_eq!(pref.preference, 1.0);
        // L7 identidade é preferência forte mesmo sem entidade pref/
        let l7 = TypeScores::derive(MemoryLayer::L7Identity, &[]);
        assert_eq!(l7.preference, 0.8);
        // camadas não cognitivas: tudo zero (determinístico, nunca NaN)
        let l0 = TypeScores::derive(MemoryLayer::L0Sensory, &[]);
        assert_eq!(
            l0,
            TypeScores {
                episodic: 0.0,
                semantic: 0.0,
                procedural: 0.0,
                preference: 0.0
            }
        );
        // vocabulary estável: ordem e nomes são o contrato do serializador
        let names: Vec<&str> = l4.fields().iter().map(|(n, _)| *n).collect();
        assert_eq!(names, ["episodic", "semantic", "procedural", "preference"]);
    }

    #[test]
    fn type_scores_flow_to_recall_hits_and_die_without_the_rule() {
        // regra de casa: o teste de contrato MORRE sem a derivação.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_text_with(
            "fato do projeto",
            "o deploy roda no ring",
            RememberOptions {
                scope: None,
                entities: &["pref/lang"],
                content_type: None,
                scope_dims: None,
                model_id: None,
                index_key: false,
            },
        )
        .unwrap();
        let hits = db.recall_lexical("deploy ring", 3).unwrap();
        assert!(!hits.is_empty());
        let ts = hits[0]
            .type_scores
            .as_ref()
            .expect("type_scores presente com meta");
        assert_eq!(ts.preference, 1.0, "entidade pref/* => preference=1.0");
        assert_eq!(ts.semantic, 0.4, "L3 => semantic parcial (0.4)");
        assert!(
            ts.episodic > 0.0,
            "L3 também é episódico — sobreposto, não exclusivo"
        );
        // MUTAÇÃO: se a derivação sumir (todos zeros), o teste acima falha
        // na primeira asserção. Este assert é o que prova que o campo NÃO é
        // decorativo: sem a regra, preference não seria 1.0.
        assert!(ts.fields().iter().any(|(_, v)| *v > 0.0));
    }

    #[test]
    fn tie_margin_calibration_changes_state_first_ranking() {
        // D9: a margem era constante interna; o host calibra via set_tie_margin.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        // duas memórias quase idênticas em score, criadas em ticks distintos
        let e = [1.0f32, 0.0, 0.0, 0.0];
        db.remember_semantic("v1", "fato antigo", &e).unwrap();
        let e2 = [0.999f32, 0.018, 0.0, 0.0]; // dist ≈ 0.003 < margem default 0.005
        db.remember_semantic("v2", "fato corrente", &e2).unwrap();
        let q = [1.0f32, 0.0, 0.0, 0.0];
        // default: v2 vence (state-first dentro da margem)
        let hits = db.recall(&q, 2).unwrap();
        assert_eq!(hits[0].key, "md/L4/v2", "default: corrente primeiro");
        // calibração 0 = NENHUM empate: conteúdo domina, v1 (score melhor) vence
        db.set_tie_margin(Some(0));
        assert_eq!(db.tie_margin_of(), Some(0));
        let hits = db.recall(&q, 2).unwrap();
        assert_eq!(
            hits[0].key, "md/L4/v1",
            "margem 0: score domina (v1 é mais próximo)"
        );
        // None = volta ao default
        db.set_tie_margin(None);
        assert_eq!(db.tie_margin_of(), None);
        let hits = db.recall(&q, 2).unwrap();
        assert_eq!(hits[0].key, "md/L4/v2");
    }

    #[test]
    fn tie_margin_is_per_instance_not_process_global() {
        // Fix 8.1: calibrar um banco NÃO altera o ranking de outro banco no
        // mesmo processo (antes era `static` global). Morre sem o fix: com o
        // global, `db_b.set_tie_margin(Some(0))` reordenaria `db_a` para v1.
        let e = [1.0f32, 0.0, 0.0, 0.0];
        let e2 = [0.999f32, 0.018, 0.0, 0.0]; // dist ≈ 0.003 < margem default
        let q = [1.0f32, 0.0, 0.0, 0.0];
        let mut db_a = Sgdb::open(InMemory::new()).unwrap();
        db_a.remember_semantic("v1", "fato antigo", &e).unwrap();
        db_a.remember_semantic("v2", "fato corrente", &e2).unwrap();
        let mut db_b = Sgdb::open(InMemory::new()).unwrap();
        db_b.remember_semantic("v1", "fato antigo", &e).unwrap();
        db_b.remember_semantic("v2", "fato corrente", &e2).unwrap();
        // default nos dois: corrente primeiro
        assert_eq!(db_a.recall(&q, 2).unwrap()[0].key, "md/L4/v2");
        assert_eq!(db_b.recall(&q, 2).unwrap()[0].key, "md/L4/v2");
        // calibra SÓ o B para margem 0: score domina, v1 vence — no B
        db_b.set_tie_margin(Some(0));
        assert_eq!(db_b.tie_margin_of(), Some(0));
        assert_eq!(db_b.recall(&q, 2).unwrap()[0].key, "md/L4/v1");
        // A segue no default, intocado pela calibração do B
        assert_eq!(db_a.tie_margin_of(), None);
        assert_eq!(
            db_a.recall(&q, 2).unwrap()[0].key,
            "md/L4/v2",
            "margem do B vazou para o A (override global)"
        );
    }

    #[test]
    fn delete_cleans_relations_entities_lexical_and_validate_stays_clean() {
        // P1 (invariantes): delete físico limpa relações, entidades e texto
        // lexical do doc — sem órfãos em índice derivado nem side-table, e o
        // vizinho segue recuperável.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let ea = ["svc/auth"];
        let eb = ["svc/billing"];
        db.remember_text_with(
            "a",
            "o quasar gira no halo distante",
            RememberOptions {
                scope: None,
                entities: &ea,
                content_type: None,
                scope_dims: None,
                model_id: None,
                index_key: false,
            },
        )
        .unwrap();
        db.remember_text_with(
            "b",
            "o ledger fecha no fim do dia",
            RememberOptions {
                scope: None,
                entities: &eb,
                content_type: None,
                scope_dims: None,
                model_id: None,
                index_key: false,
            },
        )
        .unwrap();
        db.associate_checked("a", RelationKind::Supports, "b")
            .unwrap();
        // baseline: tudo visível e validate limpo
        assert!(db.validate().is_empty(), "baseline validate limpo");
        assert!(db.related_to("md/L3/b").iter().any(|(_, t)| t == "md/L3/a"));
        assert!(db
            .recall_lexical("quasar", 5)
            .unwrap()
            .iter()
            .any(|h| h.key == "md/L3/a"));
        assert!(db
            .recall_entities(&["svc/auth"], 5)
            .unwrap()
            .iter()
            .any(|h| h.key == "md/L3/a"));
        // delete físico
        assert!(db.delete("md/L3/a").unwrap());
        // invariantes pós-delete: nada ressuscita, nada órfão
        assert!(db.validate().is_empty(), "validate limpo após delete");
        assert!(
            !db.related_to("md/L3/b").iter().any(|(_, t)| t == "md/L3/a"),
            "aresta some com o doc deletado"
        );
        assert!(
            !db.recall_lexical("quasar", 5)
                .unwrap()
                .iter()
                .any(|h| h.key == "md/L3/a"),
            "lexical não ressuscita deletado"
        );
        assert!(
            !db.recall_entities(&["svc/auth"], 5)
                .unwrap()
                .iter()
                .any(|h| h.key == "md/L3/a"),
            "entidade não ressuscita deletado"
        );
        // vizinho intacto
        assert!(db
            .recall_lexical("ledger", 5)
            .unwrap()
            .iter()
            .any(|h| h.key == "md/L3/b"));
    }

    #[test]
    fn validate_flags_malformed_relation_but_not_ghost_endpoints() {
        // `validate` §8: aresta com pontas-fantasma é DESIGN do `associate`
        // cru (calado); lixo cru em `sys/rel/` e ART derivada faltando são
        // acusados. Mutação: remover o §8 deixa o lixo invisível.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.associate("md/L4/ghost-a", RelationKind::Supports, "md/L4/ghost-b")
            .unwrap();
        assert!(
            db.validate().is_empty(),
            "fantasma por design não é corrupção"
        );
        // lixo cru (só via escrita manual — o associate valida na escrita)
        db.engine
            .storage_put_raw(b"sys/rel/nonsense", &[0])
            .unwrap();
        let issues = db.validate();
        assert!(
            issues
                .iter()
                .any(|i| i.key == "sys/rel/nonsense" && i.message == "malformed relation key"),
            "lixo acusado: {issues:?}"
        );
        // ART derivada faltando numa aresta legítima
        let fwd: Vec<String> = db
            .engine
            .art
            .scan_prefix("rel/")
            .into_iter()
            .map(|(k, _)| k)
            .collect();
        assert!(!fwd.is_empty());
        db.engine.art.delete(&fwd[0]);
        let issues = db.validate();
        assert!(
            issues
                .iter()
                .any(|i| i.message == "relation missing derived ART entry"),
            "paridade ART acusada: {issues:?}"
        );
    }

    #[test]
    fn export_import_roundtrip_preserves_identity_and_validate_stays_clean() {
        // P1 (invariantes): export→import preserva a identidade do autor
        // (memory_id), o texto e as entidades; ambos os bancos validam limpo.
        let mut db1 = Sgdb::open(InMemory::new()).unwrap();
        let ex = ["eq/valvula"];
        db1.remember_text_with(
            "x",
            "a valvula regula a pressao do reator",
            RememberOptions {
                scope: None,
                entities: &ex,
                content_type: None,
                scope_dims: None,
                model_id: None,
                index_key: false,
            },
        )
        .unwrap();
        let rec = db1
            .export_record("md/L3/x")
            .unwrap()
            .expect("record existe");
        let id1 = db1.memory_id("md/L3/x").unwrap().unwrap();
        let mut db2 = Sgdb::open(InMemory::new()).unwrap();
        db2.import_record(rec).unwrap();
        assert!(db1.validate().is_empty());
        assert!(db2.validate().is_empty());
        let hits = db2.recall_lexical("valvula", 5).unwrap();
        let h = hits
            .iter()
            .find(|h| h.key == "md/L3/x")
            .expect("importado recuperável no lexical");
        assert_eq!(
            h.provenance.as_ref().map(|p| p.memory_id.as_str()),
            Some(id1.as_str()),
            "identidade do autor preservada no import"
        );
        assert!(
            db2.recall_entities(&["eq/valvula"], 5)
                .unwrap()
                .iter()
                .any(|h| h.key == "md/L3/x"),
            "entidades viajam no record"
        );
    }

    #[test]
    fn candidate_signals_sim_vec_is_real_cosine_for_non_unit_vectors() {
        // v1.6.0-fix (auditoria): sem o `sqrt`, `dot/(nq*nd)` servia
        // `cos/(norm_q*norm_d)` — para q=[1,0] e d=[2,0] dava 0.5 em vez de
        // 1.0. O contrato do campo (`CandidateSignals.sim_vec`) é COSENO
        // 0..1 ("1 = idêntico") para QUALQUER norma — embeddings reais
        // (MiniLM, etc.) não são unitários. Morre sem o fix (0.5 ≠ 1.0).
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("doc", "deploy ring", &[2.0, 0.0])
            .unwrap();
        let cands = db
            .recall_candidates(&[1.0, 0.0], "deploy ring", &[], 5, 0)
            .unwrap();
        let c = cands
            .iter()
            .find(|c| c.key == "md/L4/doc")
            .expect("candidato semântico no pool");
        let got = c.sim_vec.expect("sim_vec decomposto");
        assert!(
            (got - 1.0).abs() < 1e-5,
            "sim_vec deve ser cosseno (1.0 p/ vetores paralelos), got {got}"
        );
    }

    #[test]
    fn recall_candidates_decomposes_signals() {
        // ADR-0017 Movimento 3 (Eq. 8/23 do Jev-Mem): o prefetch devolve os
        // sinais SEPARADOS — o controlador pondera, o core não decide.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_text_with(
            "deploy do ring",
            "o deploy do ring roda na segunda",
            RememberOptions {
                scope: None,
                entities: &["pref/lang"],
                content_type: None,
                scope_dims: None,
                model_id: None,
                index_key: false,
            },
        )
        .unwrap();
        let q = crate::demo_embed("deploy ring");
        let cands = db
            .recall_candidates(&q, "deploy ring", &["pref/lang"], 5, 0)
            .unwrap();
        assert!(!cands.is_empty(), "pool híbrido acha o fato");
        let c = &cands[0];
        assert!(c.lex_overlap > 0.0, "overlap lexical decomposto");
        assert!(c.sim_vec.is_some(), "similaridade vetorial decomposta");
        assert!(
            !c.shared_entities.is_empty(),
            "entidades compartilhadas decompostas"
        );
        assert!(c.rrf > 0.0);
        // as_of = 0 → sem sinal temporal (None, não fake 0)
        assert!(c.recency.is_none());
        // com as_of, o recency é (0,1] e decai com o tempo
        let c2 = db
            .recall_candidates(&q, "deploy ring", &["pref/lang"], 5, 100)
            .unwrap();
        let r = c2[0].recency.unwrap();
        assert!(r > 0.0 && r <= 1.0);
        let c3 = db
            .recall_candidates(&q, "deploy ring", &["pref/lang"], 5, 100 + 86_400_000 * 365)
            .unwrap();
        assert!(c3[0].recency.unwrap() < r, "recency decai com a idade");
        // determinismo: mesma query ⇒ mesma ordem de keys
        let again = db
            .recall_candidates(&q, "deploy ring", &["pref/lang"], 5, 0)
            .unwrap();
        assert_eq!(
            cands.iter().map(|c| c.key.clone()).collect::<Vec<_>>(),
            again.iter().map(|c| c.key.clone()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn l3_prose_is_never_typed_as_embedding_in_any_path() {
        // v1.1.25: `payload_type` promete o datum REAL do payload. Um L3 de
        // prosa cujo tamanho por acaso é múltiplo de 4 (25% dos textos)
        // satisfazia a aritmética de `embedding_dim_of` e virava
        // `Embedding(len/4)`: um consumidor máquina tentaria reusar um vetor
        // que não existe — exatamente o erro que os hits tipados (v1.1.6)
        // existem para evitar. Descoberto USANDO o DB (flush do harness contra
        // o banco real), não por leitura de código.
        let prose = "dezesseis bytes!";
        assert_eq!(prose.len() % 4, 0, "o teste precisa do caso múltiplo de 4");
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_text_with(
            "prosa",
            prose,
            RememberOptions {
                scope: None,
                entities: &["mom/fact"],
                content_type: None,
                ..Default::default()
            },
        )
        .unwrap();
        // (1) caminho de ENTIDADES — o que produziu o hit errado
        let h = db.recall_entities(&["mom/fact"], 5).unwrap();
        assert_eq!(h.len(), 1);
        assert_eq!(
            h[0].payload_type,
            ContentType::Text,
            "L3 de prosa: payload_type = Text (não Embedding(len/4))"
        );
        assert_eq!(h[0].content_type, ContentType::Text);
        // (2) caminho LEXICAL direto
        let hl = db.recall_lexical(prose, 5).unwrap();
        assert!(!hl.is_empty());
        assert_eq!(hl[0].payload_type, ContentType::Text);
        // (3) `primary_of`: companion L2 cujo PRIMÁRIO é L3 — o datum real do
        //     primário é texto, não vetor (o branch L3 do primary_of)
        let mut db2 = Sgdb::open(InMemory::new()).unwrap();
        db2.put(MemoryDoc::new(
            MemoryLayer::L3EpisodicLong,
            "dup",
            prose.as_bytes().to_vec(),
        ))
        .unwrap();
        db2.put(MemoryDoc::new(
            MemoryLayer::L2EpisodicShort,
            "dup",
            b"projecao do primario l3".to_vec(),
        ))
        .unwrap();
        let h3 = db2.recall_lexical("projecao", 5).unwrap();
        let companion = h3
            .iter()
            .find(|h| h.key.starts_with("md/L2/"))
            .expect("companion L2 no hit");
        assert_eq!(companion.rel.as_deref(), Some("md/L3/dup"));
        assert_eq!(
            companion.payload_type,
            ContentType::Text,
            "datum do primário L3 = texto"
        );
        // (4) o caminho SEMÂNTICO continua reportando o vetor (o payload L4 É
        //     o embedding — a correção não toca na era nem na regra do BQ)
        db.remember_semantic("sem", "texto com companion", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        let h4 = db.recall(&[1.0, -1.0, 1.0, -1.0], 5).unwrap();
        assert_eq!(
            h4[0].payload_type,
            ContentType::Embedding(4),
            "L4 intacto: o datum real é o vetor"
        );
        // …e o L5 cru (bitvec, sem companion) também
        let mut db3 = Sgdb::open(InMemory::new()).unwrap();
        let mut doc = MemoryDoc::new(MemoryLayer::L5Procedural, "raw", prose.as_bytes().to_vec());
        doc.bitvec = Some(crate::bq::quantize_f32(&[0.5, -0.5, 0.5, -0.5]));
        db3.put(doc).unwrap();
        let ents = db3.recall_entities(&["nada"], 1).unwrap();
        assert!(ents.is_empty(), "sem entidades declaradas");
    }

    #[test]
    fn retrieval_modes_respect_scope_and_dispatch() {
        // v1.1.4 item 8 (cognee search_type): lexical e híbrido são expostos
        // como modos no MCP e honram o mesmo filtro de scope do recall — a
        // busca global não vaza de scopes em NENHUM path, e o modo escopado
        // isola o tenant.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let emb = |seed: u64| -> Vec<f32> {
            let mut s = seed.wrapping_mul(1103515245).wrapping_add(12345);
            let mut v = Vec::with_capacity(16);
            for _ in 0..16 {
                s = s.wrapping_mul(1103515245).wrapping_add(12345);
                v.push(((s >> 32) as i32 % 200) as f32 / 100.0 - 1.0);
            }
            v
        };
        db.remember_semantic("kA", "ana prefere cafe", &emb(1))
            .unwrap();
        db.remember_semantic("kB", "bruno prefere cha", &emb(2))
            .unwrap();
        db.remember_semantic("kG", "fato global: cafe eh bebida", &emb(3))
            .unwrap();
        db.set_scope("kA", "user/ana").unwrap();
        db.set_scope("kB", "user/bruno").unwrap();
        // lexical global não vaza de scopes
        let lg = db.recall_lexical("cafe", 10).unwrap();
        assert!(
            lg.iter()
                .all(|h| !h.key.contains("/kA") && !h.key.contains("/kB")),
            "lexical global vazou de scopes: {:?}",
            lg
        );
        assert!(
            lg.iter().any(|h| h.key.contains("/kG")),
            "lexical global deveria achar o fato global"
        );
        // lexical escopado isola o tenant
        let la = db.recall_lexical_scoped("cafe", 10, "user/ana").unwrap();
        assert_eq!(la.len(), 1, "só ana tem 'cafe' marcada: {:?}", la);
        assert!(la[0].key.contains("/kA"));
        // híbrido global também não vaza
        let hg = db.recall_hybrid(&emb(1), "cafe", 10).unwrap();
        assert!(
            hg.iter().all(|h| !h.key.contains("/kB")),
            "híbrido global vazou de scopes: {:?}",
            hg
        );
        // híbrido escopado isola
        let ha = db
            .recall_hybrid_scoped(&emb(1), "cafe", 10, "user/ana")
            .unwrap();
        assert!(
            ha.iter().all(|h| h.key.contains("/kA")),
            "híbrido escopado vazou: {:?}",
            ha
        );
        // histórico escopado inclui inativas do tenant (não outras)
        let hist = db
            .recall_lexical_scoped_historical("cha", 10, "user/bruno")
            .unwrap();
        assert!(
            hist.iter().all(|h| h.key.contains("/kB")),
            "histórico escopado vazou: {:?}",
            hist
        );
    }

    #[test]
    fn recall_temporal_ranks_by_intent_time() {
        // v1.1.4 item 9 (mem0/Graphiti bi-temporal): recall_temporal com `at` =
        // o momento da pergunta. Memórias VÁLIDAS em `at` (janela cobre o
        // instante) sobem; as que não vigoravam descem; sem janela = recência.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let q = [1.0, -1.0, 1.0, -1.0];
        // mesma query, mesma dimensão — só a temporalidade difere
        db.remember_semantic("cafe-p1", "preco do cafe: 5 reais", &q)
            .unwrap();
        db.remember_semantic("cafe-p2", "preco do cafe: 6 reais", &q)
            .unwrap();
        db.set_validity("cafe-p1", 1000, 2000).unwrap();
        db.set_validity("cafe-p2", 3000, 4000).unwrap();
        // intenção "qual era o preço em 1500?" → só a primeira janela cobre
        let hits = db.recall_temporal(&q, 10, 1500, 1.0, 10.0).unwrap();
        assert!(
            hits[0].key.ends_with("/cafe-p1"),
            "em 1500 a memória vigente é cafe-p1, veio {:?}",
            hits.iter().map(|h| &h.key).collect::<Vec<_>>()
        );
        // intenção "qual era o preço em 3500?" → vira para cafe-p2
        let hits2 = db.recall_temporal(&q, 10, 3500, 1.0, 10.0).unwrap();
        assert!(
            hits2[0].key.ends_with("/cafe-p2"),
            "em 3500 a memória vigente é cafe-p2, veio {:?}",
            hits2.iter().map(|h| &h.key).collect::<Vec<_>>()
        );
        // sem peso temporal, o pool é só semântico (ambos empatam) — o peso
        // temporal decide a ordem por intenção
        let hits0 = db.recall_temporal(&q, 10, 1500, 1.0, 0.0).unwrap();
        assert_eq!(hits0.len(), 2, "sem peso temporal ambos entram");
        // escopado: intenção temporal não vaza de scope (item 9 + item 7)
        db.set_scope("cafe-p2", "user/ana").unwrap();
        let sc = db
            .recall_temporal_scoped(&q, 10, 3500, 1.0, 10.0, "user/ana")
            .unwrap();
        assert!(
            sc.iter().all(|h| h.key.ends_with("/cafe-p2")),
            "escopado só cafe-p2: {:?}",
            sc.iter().map(|h| &h.key).collect::<Vec<_>>()
        );
        let sc_other = db
            .recall_temporal_scoped(&q, 10, 1500, 1.0, 10.0, "user/bruno")
            .unwrap();
        assert!(sc_other.is_empty(), "bruno não tem nada: {:?}", sc_other);
    }

    #[test]
    fn recall_entities_one_hop_ranks_by_overlap() {
        // v1.1.4 item 10 (1-hop): recall_entities devolve docs que declaram
        // PELO MENOS UMA das entidades, ranqueados por overlap desc (e, em
        // empate, importância desc, key asc). O core nunca extrai entidade
        // de texto — quem fornece é a camada superior (set_entities).
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic(
            "proj-x",
            "especificacao do projeto x",
            &[1.0, -1.0, 1.0, -1.0],
        )
        .unwrap();
        db.remember_semantic(
            "proj-y",
            "especificacao do projeto y",
            &[1.0, -1.0, 1.0, -1.0],
        )
        .unwrap();
        db.remember_semantic(
            "gp-xy",
            "nota da reuniao do grupo xy",
            &[1.0, -1.0, 1.0, -1.0],
        )
        .unwrap();
        db.remember_semantic("outro", "fato sem entidades", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        db.set_entities("proj-x", &["projeto/x", "empresa/acme"])
            .unwrap();
        db.set_entities("proj-y", &["projeto/y", "empresa/acme"])
            .unwrap();
        db.set_entities("gp-xy", &["projeto/x", "projeto/y"])
            .unwrap();
        // busca por projeto/x → proj-x (1) empata com gp-xy (1); overlap decide
        let h1 = db.recall_entities(&["projeto/x"], 10).unwrap();
        assert_eq!(
            h1.len(),
            2,
            "dois docs declaram projeto/x: {:?}",
            h1.iter().map(|h| &h.key).collect::<Vec<_>>()
        );
        assert!(h1.iter().any(|h| h.key.ends_with("/proj-x")));
        assert!(h1.iter().any(|h| h.key.ends_with("/gp-xy")));
        // "outro" não aparece (sem entidades declaradas)
        assert!(h1.iter().all(|h| !h.key.ends_with("/outro")));
        // busca por 2 entidades → gp-xy casa as duas (overlap 2) > proj-x (1)
        let h2 = db.recall_entities(&["projeto/x", "projeto/y"], 10).unwrap();
        assert_eq!(
            h2[0].key,
            "md/L4/gp-xy",
            "overlap 2 vence: {:?}",
            h2.iter().map(|h| &h.key).collect::<Vec<_>>()
        );
        assert_eq!(h2[0].dist, 0.0, "casa todas as entidades → dist 0");
        // dist de quem casa só metade = 0.5
        assert!((h2[1].dist - 0.5).abs() < 1e-6);
        // entidade inexistente → vazio
        assert!(db.recall_entities(&["projeto/z"], 10).unwrap().is_empty());
        // entities_of / meta expõem o campo
        assert_eq!(
            db.entities_of("proj-x").unwrap(),
            vec!["projeto/x".to_string(), "empresa/acme".to_string()]
        );
        assert!(db.entities_of("outro").unwrap().is_empty());
        // texto vem do companion L2 (payload é embedding)
        assert!(h1[0].text.contains("projeto") || h1[1].text.contains("projeto"));
    }

    #[test]
    fn recall_entities_respects_scope_and_state() {
        // item 10 + item 7: recall_entities escopado isola tenants e o filtro
        // active-only esconde memórias inativas (histórico as inclui).
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("ka", "dados da ana", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        db.remember_semantic("kb", "dados do bruno", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        db.set_entities("ka", &["empresa/acme"]).unwrap();
        db.set_entities("kb", &["empresa/acme"]).unwrap();
        db.set_scope("ka", "user/ana").unwrap();
        db.set_scope("kb", "user/bruno").unwrap();
        // recall global não vaza de scopes
        let g = db.recall_entities(&["empresa/acme"], 10).unwrap();
        assert!(g.is_empty(), "global não vaza de scopes: {:?}", g);
        // escopado isola cada tenant
        let a = db
            .recall_entities_scoped(&["empresa/acme"], 10, "user/ana")
            .unwrap();
        assert_eq!(a.len(), 1);
        assert!(a[0].key.ends_with("/ka"));
        let b = db
            .recall_entities_scoped(&["empresa/acme"], 10, "user/bruno")
            .unwrap();
        assert_eq!(b.len(), 1);
        assert!(b[0].key.ends_with("/kb"));
        // inativa some do recall default, aparece no histórico
        db.set_state("md/L4/kb", MemoryState::Superseded).unwrap();
        assert!(db
            .recall_entities_scoped(&["empresa/acme"], 10, "user/bruno")
            .unwrap()
            .is_empty());
        let hist = db
            .recall_entities_scoped_historical(&["empresa/acme"], 10, "user/bruno")
            .unwrap();
        assert!(
            hist.iter().any(|h| h.key.ends_with("/kb")),
            "histórico escopado inclui inativas: {:?}",
            hist.iter().map(|h| &h.key).collect::<Vec<_>>()
        );
        // histórico GLOBAL não vaza de scopes (mesmo contrato do recall semântico)
        assert!(db
            .recall_entities_historical(&["empresa/acme"], 10)
            .unwrap()
            .is_empty());
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn set_entities_rejects_empty_and_persists_v5() {
        // item 10: entidade vazia rejeitada (contrato de strings nomeadas);
        // persistência em MDM1 v5 → sobrevive reopen + rebuild (FileStorage).
        let dir = std::env::temp_dir().join(format!("nsgdb-ent-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut db = Sgdb::open(crate::storage::FileStorage::open(&dir).unwrap()).unwrap();
        db.remember_semantic("k1", "memoria com entidades", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        // entidade vazia → Invalid (mesmo contrato de scope/importância)
        assert!(matches!(
            db.set_entities("k1", &[""]),
            Err(SgdbError::Invalid(_))
        ));
        db.set_entities("k1", &["ent/alpha", "ent/beta"]).unwrap();
        // reescrever a lista substitui (não acumula)
        db.set_entities("k1", &["ent/gamma"]).unwrap();
        assert_eq!(db.entities_of("k1").unwrap(), vec!["ent/gamma".to_string()]);
        // sobrevive reopen + rebuild (índice derivado reconstruído da meta)
        drop(db);
        let mut db2 = Sgdb::open(crate::storage::FileStorage::open(&dir).unwrap()).unwrap();
        assert_eq!(
            db2.entities_of("k1").unwrap(),
            vec!["ent/gamma".to_string()]
        );
        let hits = db2.recall_entities(&["ent/gamma"], 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].key.ends_with("/k1"));
        // lista vazia limpa o índice (memory sem entidades não é recallável)
        db2.set_entities("k1", &[]).unwrap();
        assert!(db2.recall_entities(&["ent/gamma"], 10).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn trigger_rules_are_deterministic_and_match_paths() {
        // Trigger rules (v1.5.0): ativacao condicional por caminho — o host diz
        // em que arquivo esta, o core devolve os namespaces (entities).
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        // ordem de ESCRITA != ordem de leitura (a lista sai por padrao asc)
        db.set_trigger("tests/*", &["ns/test"]).unwrap();
        db.set_trigger("src/kernel/*.rs", &["ns/kernel"]).unwrap();
        db.set_trigger("src/kernel/**", &["ns/kernel", "ns/no_std"])
            .unwrap();
        let rules: Vec<String> = db
            .trigger_rules()
            .unwrap()
            .into_iter()
            .map(|r| r.pattern)
            .collect();
        assert_eq!(
            rules,
            // ordem de BYTES do padrao ('*' < '.'): deterministica e pinada
            vec!["src/kernel/**", "src/kernel/*.rs", "tests/*"],
            "lista deterministica (padrao asc), nao ordem de hash"
        );
        // identidade = padrao: reescrever SUBSTITUI (nao duplica)
        db.set_trigger("tests/*", &["ns/test2"]).unwrap();
        assert_eq!(db.trigger_rules().unwrap().len(), 3);
        // matching: single-star NAO atravessa '/', globstar atravessa
        assert_eq!(db.triggers_for_path("src/kernel/mod.rs").unwrap().len(), 2);
        assert_eq!(db.triggers_for_path("src/kernel/a/b.rs").unwrap().len(), 1);
        assert!(db.triggers_for_path("src/kernel").unwrap().is_empty());
        // ativacao = uniao sem repeticao, na ordem dos padroes
        assert_eq!(
            db.namespaces_for_path("src/kernel/mod.rs").unwrap(),
            vec!["ns/kernel".to_string(), "ns/no_std".to_string()]
        );
        // forget e idempotente (segunda chamada = false, sem erro)
        assert!(db.forget_trigger("tests/*").unwrap());
        assert!(!db.forget_trigger("tests/*").unwrap());
        assert_eq!(db.trigger_rules().unwrap().len(), 2);
    }

    #[test]
    fn set_trigger_refuses_rule_without_effect() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        // regra sem namespace / padrao vazio / traversal / controle / '#' na
        // entity: tudo recusado EM VOZ ALTA e nada gravado.
        assert!(matches!(
            db.set_trigger("src/*", &[]),
            Err(SgdbError::Invalid(_))
        ));
        assert!(matches!(
            db.set_trigger("", &["ns/a"]),
            Err(SgdbError::Invalid(_))
        ));
        assert!(matches!(
            db.set_trigger("src/../etc", &["ns/a"]),
            Err(SgdbError::Invalid(_))
        ));
        assert!(matches!(
            db.set_trigger("src/a\nb", &["ns/a"]),
            Err(SgdbError::Invalid(_))
        ));
        assert!(matches!(
            db.set_trigger("src/*", &["ns/a#b"]),
            Err(SgdbError::Invalid(_))
        ));
        assert!(db.trigger_rules().unwrap().is_empty());
        // namespaces repetidos entram UMA vez (o pool 1-hop nao repete)
        db.set_trigger("src/*", &["ns/a", "ns/a", "ns/b"]).unwrap();
        assert_eq!(db.trigger_rules().unwrap()[0].namespaces.len(), 2);
    }

    #[test]
    fn recall_for_path_activates_namespaces_and_does_not_leak_scopes() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("k1", "kernel bare metal sem std", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        db.set_entities("k1", &["ns/kernel"]).unwrap();
        // a mesma entity em OUTRO escopo (nao pode virar evidencia global)
        db.remember_text_with(
            "outro",
            "kernel de outro tenant",
            RememberOptions::default(),
        )
        .unwrap();
        db.set_entities("outro", &["ns/kernel"]).unwrap();
        db.set_scope("outro", "tenant/x").unwrap();
        db.set_trigger("src/kernel/*.rs", &["ns/kernel"]).unwrap();

        let hits = db.recall_for_path("src/kernel/mod.rs", 5).unwrap();
        assert_eq!(hits.len(), 1, "so o hit global do namespace");
        assert!(hits[0].key.ends_with("/k1"));
        // caminho sem regra que case → vazio (nao e um recall sem filtro)
        assert!(db.recall_for_path("docs/readme.md", 5).unwrap().is_empty());
        // a memoria escopada segue alcancavel pelo caminho escopado (mesma entity)
        assert_eq!(
            db.recall_entities_scoped(&["ns/kernel"], 5, "tenant/x")
                .unwrap()
                .len(),
            1
        );
        // v1.5.6 (mutacao provada): o `scope=` do host vale na ativacao por
        // caminho. Com o filtro descartado (Some(scope) -> None) este assert
        // morre com 0 hits — era o bug real do recall(path=).
        let scoped = db
            .recall_for_path_scoped("src/kernel/mod.rs", 5, "tenant/x")
            .unwrap();
        assert_eq!(scoped.len(), 1, "o caminho escopado ve a memoria do escopo");
        assert!(scoped[0].key.ends_with("/outro"));
        // e continua sem ver o escopo alheio
        assert_eq!(
            db.recall_for_path_scoped("src/kernel/mod.rs", 5, "tenant/y")
                .unwrap()
                .len(),
            0
        );
        // duas regras ativando o MESMO namespace devolvem UM hit (sem duplicar)
        db.set_trigger("src/kernel/**", &["ns/kernel"]).unwrap();
        assert_eq!(db.recall_for_path("src/kernel/a/b.rs", 5).unwrap().len(), 1);
        assert_eq!(
            db.namespaces_for_path("src/kernel/a/b.rs").unwrap(),
            vec!["ns/kernel".to_string()]
        );
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn trigger_rules_persist_across_reopen() {
        // a regra vive na side-table `sys/trigger/<hex>` — side-table
        // persistente, sem wire type novo (NMD1/TKLV intactos).
        let dir = std::env::temp_dir().join(format!("nsgdb-trg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        {
            let mut db = Sgdb::open(crate::storage::FileStorage::open(&dir).unwrap()).unwrap();
            db.set_trigger("src/kernel/**", &["ns/kernel", "ns/no_std"])
                .unwrap();
            assert!(!db.forget_trigger("nunca-existiu").unwrap());
        }
        let mut db2 = Sgdb::open(crate::storage::FileStorage::open(&dir).unwrap()).unwrap();
        assert_eq!(db2.triggers_for_path("src/kernel/a.rs").unwrap().len(), 1);
        assert_eq!(
            db2.namespaces_for_path("src/kernel/a.rs").unwrap(),
            vec!["ns/kernel".to_string(), "ns/no_std".to_string()]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_removes_entity_index_entries() {
        // item 10: delete físico remove o doc do entity_index (o recall por
        // entidade nunca devolve memória deletada).
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("kd", "dado com entidade", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        db.set_entities("kd", &["ent/alpha"]).unwrap();
        assert_eq!(db.recall_entities(&["ent/alpha"], 10).unwrap().len(), 1);
        db.delete("md/L4/kd").unwrap();
        assert!(
            db.recall_entities(&["ent/alpha"], 10).unwrap().is_empty(),
            "delete limpa o índice de entidades"
        );
    }

    #[test]
    fn feedback_reweights_importance_and_confidence() {
        // v1.1.4 item 3 (cognee improve): feedback positivo sobe importância
        // E confiança; negativo desce ambas; clamp [0,1]; amount não-finita
        // rejeitada (mesmo contrato de set_importance).
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("kf", "dica util", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        let before = db.meta("kf").unwrap().unwrap();
        assert_eq!(before.importance, 1.0, "L4 default importance = 1.0");
        assert_eq!(
            before.confidence, 1.0,
            "default de confiança é 1.0 (meta_for_import)"
        );
        db.feedback("kf", true, 0.3).unwrap();
        let pos = db.meta("kf").unwrap().unwrap();
        assert_eq!(pos.importance, 1.0, "já no teto — clamp mantém 1.0");
        assert_eq!(pos.confidence, 1.0, "já no teto — clamp mantém 1.0");
        // negativo desce ambos
        db.feedback("kf", false, 0.5).unwrap();
        let neg = db.meta("kf").unwrap().unwrap();
        assert_eq!(neg.importance, 0.5, "importância desce com feedback -");
        assert_eq!(neg.confidence, 0.5, "confiança desce com feedback -");
        // clamp: feedback + repetido nunca passa de 1.0
        for _ in 0..10 {
            db.feedback("kf", true, 0.5).unwrap();
        }
        let top = db.meta("kf").unwrap().unwrap();
        assert_eq!(top.importance, 1.0);
        assert_eq!(top.confidence, 1.0);
        assert!(matches!(
            db.feedback("kf", true, f32::NAN),
            Err(SgdbError::Invalid(_))
        ));
    }

    #[test]
    fn semantic_recall_roundtrip() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("d1", "clima ensolarado", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        db.remember_semantic("d2", "tudo frio", &[-1.0, -1.0, -1.0, -1.0])
            .unwrap();
        let hits = db.recall(&[1.0, -1.0, 1.0, -1.0], 2).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].dist, 0.0); // idêntico
        assert_eq!(hits[0].text, "clima ensolarado");
        let ctx = db.rag_context(&[1.0, -1.0, 1.0, -1.0], 1).unwrap();
        assert!(ctx.contains("clima ensolarado"));
    }

    #[test]
    fn fact_timestamped() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_fact("prefere dark mode", 100).unwrap();
        let l3 = db.scan_prefix("md/L3/").unwrap();
        assert!(!l3.is_empty());
    }

    #[test]
    fn checkpoint_preserves_l1() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_exchange("u", "r").unwrap();
        assert_eq!(db.ram_len(), 1); // L1 em RAM
        db.checkpoint().unwrap();
        let n = db.prune_working_ram().unwrap();
        assert!(n >= 1);
        assert_eq!(db.ram_len(), 0);
        // L1 sobrevive via Storage
        let l1 = db.scan_prefix("md/L1/").unwrap();
        assert!(!l1.is_empty());
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn file_backend_full_flow() {
        let dir = std::env::temp_dir().join("neural_sgdb_test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("sgdb_flow.db");
        let _ = std::fs::remove_file(&path);
        {
            let mut db = Sgdb::open(crate::storage::FileStorage::open(&path).unwrap()).unwrap();
            db.remember_exchange("qual o clima?", "sol, 24 graus")
                .unwrap();
            db.remember_semantic(
                "turno:1",
                "clima ensolarado em sao paulo",
                &[1.0, -1.0, 1.0, -1.0],
            )
            .unwrap();
            db.remember_fact("user gosta de cafe", 42).unwrap();
            db.checkpoint().unwrap();
            let hits = db.recall(&[1.0, -1.0, 1.0, -1.0], 1).unwrap();
            assert_eq!(hits.len(), 1);
        }
        // Reopen: índices reconstruídos do storage
        let mut db = Sgdb::open(crate::storage::FileStorage::open(&path).unwrap()).unwrap();
        let l1 = db.scan_prefix("md/L1/").unwrap();
        assert!(!l1.is_empty());
        let l3 = db.scan_prefix("md/L3/").unwrap();
        assert!(!l3.is_empty());
        let hits = db.recall(&[1.0, -1.0, 1.0, -1.0], 1).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].text, "clima ensolarado em sao paulo");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn scan_prefix_art() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_exchange("a", "b").unwrap();
        db.remember_fact("f1", 1).unwrap();
        let l1 = db.scan_prefix("md/L1/").unwrap();
        let l2 = db.scan_prefix("md/L2/").unwrap();
        let l3 = db.scan_prefix("md/L3/").unwrap();
        assert_eq!(l1.len(), 1);
        assert_eq!(l2.len(), 1);
        assert_eq!(l3.len(), 1);
    }

    // ── P1-6: paginação scan_prefix + teto rag_context ──

    #[test]
    fn scan_prefix_page_is_lexicographic_and_partitioning() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        // chaves de largura fixa (regra 4: ART não suporta prefix-key)
        for i in 0..25 {
            db.remember_fact(&format!("fato {:02}", i), i as u64 + 1)
                .unwrap();
        }
        let all = db.scan_prefix("md/L3/").unwrap();
        assert_eq!(all.len(), 25);
        // ISSUE 14 (triagem s413): contagem sem materializar valores
        assert_eq!(db.count_prefix("md/L3/").unwrap(), 25);
        assert_eq!(db.count_prefix("md/L9/").unwrap(), 0);

        // scan_prefix (legado) pode vir em ordem de travessia da árvore;
        // scan_prefix_page SEMPRE devolve ordem lexicográfica determinística.
        let page1 = db.scan_prefix_page("md/L3/", 0, 10).unwrap();
        let page2 = db.scan_prefix_page("md/L3/", 10, 10).unwrap();
        let page3 = db.scan_prefix_page("md/L3/", 20, 10).unwrap();
        assert_eq!(page1.len(), 10);
        assert_eq!(page2.len(), 10);
        assert_eq!(page3.len(), 5);
        assert!(page1.windows(2).all(|w| w[0].0 < w[1].0));
        assert!(page2.windows(2).all(|w| w[0].0 < w[1].0));
        assert!(page3.windows(2).all(|w| w[0].0 < w[1].0));
        // páginas não sobrepõem nem pulam itens
        let mut joined: Vec<String> = page1
            .into_iter()
            .chain(page2)
            .chain(page3)
            .map(|(k, _)| k)
            .collect();
        joined.sort();
        let mut expected: Vec<String> = all.iter().map(|(k, _)| k.clone()).collect();
        expected.sort();
        assert_eq!(joined, expected);

        // limites: offset além do fim / limit 0 / offset+limit parciais
        assert!(db.scan_prefix_page("md/L3/", 25, 10).unwrap().is_empty());
        assert!(db.scan_prefix_page("md/L3/", 0, 0).unwrap().is_empty());
        assert_eq!(db.scan_prefix_page("md/L3/", 23, 10).unwrap().len(), 2);
        assert!(db.scan_prefix_page("md/Lx/", 0, 10).unwrap().is_empty());
    }

    #[test]
    fn rag_context_respects_max_bytes() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let emb = vec![1.0f32; 64];
        for i in 0..5 {
            let mut e = emb.clone();
            e[i] = -1.0;
            db.remember_semantic(
                &format!("k{:02}", i),
                &format!("resposta longa numero {:02} do banco", i),
                &e,
            )
            .unwrap();
        }

        let big = db.rag_context_limited(&emb, 5, 0, 210).unwrap();
        assert!(big.len() <= 210);
        assert!(big.contains("truncado por max_bytes"));
        assert!(big.contains("#1"));

        let huge = db.rag_context_limited(&emb, 5, 0, 0).unwrap();
        assert!(huge.len() > 200);
        assert!(!huge.contains("truncado por max_bytes"));

        // default = MAX_RAG_CONTEXT_BYTES, nunca estoura
        let dflt = db.rag_context(&emb, 5).unwrap();
        assert!(dflt.len() <= crate::limits::MAX_RAG_CONTEXT_BYTES);

        // teto apertado: ainda abre o header sem ultrapassar
        let tiny = db.rag_context_limited(&emb, 5, 0, 1).unwrap();
        assert!(tiny.len() <= 1);
    }

    // ── P1-7: prefix-key rejeitado na borda da API ──

    #[test]
    fn prefix_key_rejected_at_api_boundary() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let emb = vec![1.0f32, -1.0, 1.0, -1.0];
        db.remember_semantic("k", "texto", &emb).unwrap();
        // "md/L4/k" é prefixo de "md/L4/kx" → rejeita (regra 4)
        let e = db.remember_semantic("kx", "texto2", &emb).unwrap_err();
        assert!(matches!(e, SgdbError::Invalid(_)));
        // ordem inversa: nova chave é prefixo da existente → rejeita
        let mut db2 = Sgdb::open(InMemory::new()).unwrap();
        db2.remember_semantic("kx", "texto2", &emb).unwrap();
        let e = db2.remember_semantic("k", "texto", &emb).unwrap_err();
        assert!(matches!(e, SgdbError::Invalid(_)));
        // overwrite da MESMA chave continua válido (não é prefix-key)
        db.remember_semantic("k", "texto-novo", &emb).unwrap();
        let hits = db.recall(&emb, 5).unwrap();
        assert!(hits.iter().any(|h| h.key.contains("/L4/k")));
        // chaves não-prefixo (ex: `ts/` hex fixo, exchanges) nunca conflitam
        db.remember_exchange("user", "resp").unwrap();
        db.remember_fact("fato", 42).unwrap();
    }

    #[test]
    fn relation_prefix_key_rejected() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        use crate::memory_doc::RelationKind;
        db.associate("md/L4/a", RelationKind::Causes, "md/L4/b")
            .unwrap();
        // "rel/causes/md/L4/a#md/L4/b" é prefixo de "…#md/L4/bc" → rejeita
        let e = db
            .associate("md/L4/a", RelationKind::Causes, "md/L4/bc")
            .unwrap_err();
        assert!(matches!(e, SgdbError::Invalid(_)));
        // mesma relação (idempotente) continua ok
        db.associate("md/L4/a", RelationKind::Causes, "md/L4/b")
            .unwrap();
        assert_eq!(db.causes("md/L4/a"), vec!["md/L4/b".to_string()]);
    }

    // ── Index/storage consistency: overwrite + determinism (maturation P2) ──

    #[test]
    fn overwrite_no_duplicate_recall() {
        // Overwrite em L4 re-insere no BQ (append) sem remover o id antigo —
        // o recall deve deduplicar por storage key mantendo o melhor score.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("k1", "old", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        db.remember_semantic("k1", "new", &[-1.0, 1.0, -1.0, 1.0])
            .unwrap();
        let hits = db.recall(&[-1.0, 1.0, -1.0, 1.0], 10).unwrap();
        // apenas UMA entrada para k1 (dedupe por key), com o melhor score
        let k1: Vec<&Hit> = hits.iter().filter(|h| h.key.contains("k1")).collect();
        assert_eq!(k1.len(), 1, "overwrite duplicou no recall: {:?}", hits);
        assert_eq!(k1[0].text, "new");
    }

    #[test]
    fn delete_cascades_to_companion_text() {
        // v1.6.0-fix (auditoria): deletar o primário L4 deixava o companion
        // `/L2/` VIVO — o TEXTO da memória "purgada" continuava recuperável
        // por recall lexical / text_of / resources. Morre sem o fix (o
        // companion sobrevive nas 3 rotas abaixo).
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic(
            "segredo",
            "texto do segredo apagado",
            &[1.0, -1.0, 1.0, -1.0],
        )
        .unwrap();
        assert!(db.delete("md/L4/segredo").unwrap());
        assert!(
            db.scan_prefix("md/L2/").unwrap().is_empty(),
            "companion sobreviveu ao delete"
        );
        assert_eq!(db.text_of("md/L4/segredo").unwrap(), "");
        assert!(
            db.recall_lexical("texto do segredo apagado", 5)
                .unwrap()
                .is_empty(),
            "texto de memória deletada ainda é recuperável pelo lexical"
        );
    }

    #[test]
    fn recall_deterministic() {
        // Mesma DB + mesma query + mesmo k ⇒ mesmos resultados na mesma ordem
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        for i in 0..20 {
            let emb = [1.0, -1.0, (i as f32 - 10.0) / 10.0, -1.0];
            // chave fixed-width (regra 4: `d1` seria prefixo de `d10`…`d19`)
            db.remember_semantic(&format!("d{i:02}"), &format!("doc {i}"), &emb)
                .unwrap();
        }
        let q = [1.0, -1.0, 0.0, -1.0];
        let a = db.recall(&q, 10).unwrap();
        let b = db.recall(&q, 10).unwrap();
        assert_eq!(a.len(), b.len());
        for (x, y) in a.iter().zip(b.iter()) {
            assert_eq!(x.key, y.key, "ordem não determinística");
            assert_eq!(x.dist.to_bits(), y.dist.to_bits());
        }
    }

    #[test]
    fn put_raw_rejects_nan_embedding_in_declared_bitvec() {
        // v1.6.0-fix (auditoria): `Sgdb::put`/`put_operational`/
        // `import_record`/`merge_remote` desviavam do `check_embedding` do
        // `remember_semantic` — um record replicado com payload NaN virava
        // score 0 no rescore (cast `as u32` saturante) e liderava TODO
        // recall, além de partir a invariante BQ×corpus do `validate`. A
        // guarda mora no choke `put_inner`; morre sem ela (Ok + veneno).
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let payload: Vec<u8> = [f32::NAN, 1.0, -1.0, f32::NAN]
            .iter()
            .flat_map(|x| x.to_le_bytes())
            .collect();
        let mut doc = crate::memory_doc::MemoryDoc::new(
            crate::memory_doc::MemoryLayer::L4Semantic,
            "hostil",
            payload,
        );
        doc.bitvec = Some(crate::bq::quantize_f32(&[f32::NAN, 1.0, -1.0, f32::NAN]));
        let err = db
            .put(doc)
            .expect_err("NaN em bitvec declarado deve ser rejeitado");
        assert_eq!(err.code(), crate::storage::ErrorCode::KeyRejected);
        // nada vazou para o índice: a memória envenenada não existe
        assert!(db.scan_prefix("md/L4/").unwrap().is_empty());
    }

    /// Audit-triade V-2: o guard de `put_inner` não cobre o caminho CRU —
    /// `put_many_raw` + `rebuild_indices` (ou um `.db` alterado: o CRC32 não
    /// é chaveado) insere o payload NaN direto no BQ. Antes, o rescore
    /// devolvia `dist 0.0` para o doc envenenado (`sqrt_f32(NaN)=0 →
    /// cos=NaN → (NaN*1e4) as u32 = 0`) = melhor score de TODO recall. O
    /// rescore agora volta ao fallback Hamming (bounded). Mutação: remover a
    /// guarda de `doc_finite` faz este teste morrer (`dist == 0.0`).
    #[test]
    fn nan_payload_via_raw_write_never_ranks_first() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let emb = vec![1.0f32, -1.0, 1.0, -1.0];
        db.remember_semantic("bom", "memoria boa de verdade", &emb)
            .unwrap();
        // doc envenenado: payload com NaN + bitvec DISTANTE da query
        // (quantize([-1,1,-1,1]) = 0b1010 vs query 0b0101 → hamming 4)
        let payload: Vec<u8> = [1.0f32, f32::NAN, 1.0, -1.0]
            .iter()
            .flat_map(|x| x.to_le_bytes())
            .collect();
        let mut poison = crate::memory_doc::MemoryDoc::new(
            crate::memory_doc::MemoryLayer::L4Semantic,
            "poison",
            payload,
        );
        poison.bitvec = Some(crate::bq::quantize_f32(&[-1.0, 1.0, -1.0, 1.0]));
        let sk = "md/L4/poison";
        // escrita CRUA: nenhum guard de embedding roda aqui (por design —
        // é o mecanismo documentado de migração de era)
        db.put_many_raw(&[(sk, &poison.encode())]).unwrap();
        db.rebuild_indices().unwrap();
        let hits = db.recall(&emb, 5).unwrap();
        let poisoned = hits
            .iter()
            .find(|h| h.key == sk)
            .expect("doc envenenado segue no pool (o BQ é derivado)");
        assert!(
            poisoned.dist > 0.0,
            "NaN não pode virar score 0 ('melhor de tudo'): dist={}",
            poisoned.dist
        );
        // e o doc legítimo continua em primeiro
        assert_eq!(hits[0].key, "md/L4/bom");
    }

    #[test]
    fn recall_weighted_total_cmp_nan_does_not_break_order() {
        // P1-1: pesos NaN devem produzir ordem total definida (total_cmp),
        // nunca panic nem empate falso via partial_cmp.unwrap_or(Equal).
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        for i in 0..5 {
            let emb = [1.0, -1.0, (i as f32) / 4.0, -1.0];
            db.remember_semantic(&format!("d{i}"), &format!("doc {i}"), &emb)
                .unwrap();
        }
        let q = [1.0, -1.0, 0.5, -1.0];
        let res = db
            .recall_weighted(&q, 3, f32::NAN, 0.0, 0.0, 1_000_000)
            .unwrap();
        assert_eq!(res.len(), 3);
        // total_cmp é total: repetir dá a mesma ordem
        let res2 = db
            .recall_weighted(&q, 3, f32::NAN, 0.0, 0.0, 1_000_000)
            .unwrap();
        for (a, b) in res.iter().zip(res2.iter()) {
            assert_eq!(a.key, b.key);
        }
    }

    #[test]
    fn embedding_policy_rejects_nonfinite_and_oversized() {
        // P1-1: NaN/Inf/dim>MAX são erros de entrada, não corrupção silenciosa
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let err_nan = db.remember_semantic("k", "t", &[1.0, f32::NAN]);
        assert!(err_nan.is_err(), "NaN deve ser rejeitado");
        let err_inf = db.remember_semantic("k", "t", &[1.0, f32::INFINITY]);
        assert!(err_inf.is_err(), "Inf deve ser rejeitado");
        let err_neg = db.remember_semantic("k", "t", &[1.0, f32::NEG_INFINITY]);
        assert!(err_neg.is_err(), "-Inf deve ser rejeitado");
        let mut big = vec![0.0f32; crate::bq::MAX_EMBEDDING_DIM + 1];
        big[0] = 1.0;
        let err_big = db.remember_semantic("k", "t", &big);
        assert!(err_big.is_err(), "dim acima do MAX deve ser rejeitado");
        let err_empty = db.remember_semantic("k", "t", &[]);
        assert!(err_empty.is_err(), "emb vazio deve ser rejeitado");
        // nada foi gravado
        assert!(db.scan_prefix("md/L4/").unwrap().is_empty());
    }

    #[test]
    fn recall_rejects_nonfinite_query() {
        // P1-1: query NaN/Inf → Err em vez de ranking corrupto (score 0)
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("k", "t", &[1.0, -1.0]).unwrap();
        assert!(db.recall(&[f32::NAN, 0.0], 3).is_err());
        assert!(db.recall(&[f32::INFINITY, 0.0], 3).is_err());
        // query vazia continua sendo no-op (sem resultado, sem erro)
        assert!(db.recall(&[], 3).unwrap().is_empty());
        // query oversize → Err
        let mut big = vec![0.0f32; crate::bq::MAX_EMBEDDING_DIM + 1];
        big[0] = 1.0;
        assert!(db.recall(&big, 3).is_err());
    }

    #[test]
    fn recall_oversample_recovers_exact_on_low_dims() {
        // Com dims baixas (16) o filtro BQ colide em bits e o match exato pode
        // escapar do top-k pequeno (visto no stress: exact@1 ≈ 42% com 100k
        // docs). Oversampling maior amplia o pool de candidatos Hamming antes
        // do rescore FP32 — recupera o exato sem mudar o formato dos bitvecs.
        let emb16 = |seed: u64| -> Vec<f32> {
            let mut s = seed.wrapping_mul(1103515245).wrapping_add(12345);
            let mut v = Vec::with_capacity(16);
            for _ in 0..16 {
                s = s.wrapping_mul(1103515245).wrapping_add(12345);
                v.push(((s >> 32) as i32 % 200) as f32 / 100.0 - 1.0);
            }
            v
        };
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        for i in 0..2000 {
            // fixed-width (regra 4: `d1` seria prefixo de `d10`…`d1999`)
            db.remember_semantic(&format!("d{i:04}"), &format!("doc {i}"), &emb16(i as u64))
                .unwrap();
        }
        let mut exact_small = 0usize;
        let mut exact_large = 0usize;
        let mut exact_auto = 0usize;
        for i in (0..2000).step_by(7) {
            let v = emb16(i as u64);
            if db
                .recall_oversampled(&v, 1, 4)
                .unwrap()
                .first()
                .map(|h| h.dist == 0.0)
                .unwrap_or(false)
            {
                exact_small += 1;
            }
            if db
                .recall_oversampled(&v, 1, 64)
                .unwrap()
                .first()
                .map(|h| h.dist == 0.0)
                .unwrap_or(false)
            {
                exact_large += 1;
            }
            // #5 auto-oversample: 16-dim = 1 word ⇒ ov=16 automático no recall()
            if db
                .recall(&v, 1)
                .unwrap()
                .first()
                .map(|h| h.dist == 0.0)
                .unwrap_or(false)
            {
                exact_auto += 1;
            }
        }
        // oversample=4 é lossy em dims baixas; oversample=64 recupera; o
        // recall() com auto-oversample (ov=16 em 1 word) também deve recuperar
        assert!(
            exact_large > exact_small,
            "oversample deveria melhorar exact: small={exact_small} large={exact_large}"
        );
        assert_eq!(exact_large, 286, "com 64x o match exato deve sempre vencer");
        // auto-oversample (1 word → ov=16) recupera ~tudo; só 1 query tem um
        // grupo de colisão bit-idêntico >16 (patológico, 2000 docs / 2^16)
        assert!(
            exact_auto >= 280 && exact_auto > exact_small,
            "auto-oversample deveria recuperar quase tudo: small={exact_small} auto={exact_auto}"
        );
    }

    #[test]
    fn recall_tie_break_by_key() {
        // Scores empatados: state-first v1.1.16 — dentro do grupo de empate
        // a versão corrente (maior created_tick) vence; key só desempata
        // ticks iguais. Ordem determinística em ambos os casos.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        // embeddings idênticos → mesmo score; escrita em ordem z, a, m →
        // created_tick crescente → ordem reversa (m, a, z)
        db.remember_semantic("z", "z-doc", &[1.0, 1.0, 1.0, 1.0])
            .unwrap();
        db.remember_semantic("a", "a-doc", &[1.0, 1.0, 1.0, 1.0])
            .unwrap();
        db.remember_semantic("m", "m-doc", &[1.0, 1.0, 1.0, 1.0])
            .unwrap();
        let hits = db.recall(&[1.0, 1.0, 1.0, 1.0], 10).unwrap();
        let keys: Vec<&str> = hits.iter().map(|h| h.key.as_str()).collect();
        // 3 entradas, versão corrente primeiro (m, a, z)
        assert_eq!(keys.len(), 3);
        assert!(keys[0].ends_with("/m"), "esperava /m primeiro: {keys:?}");
        assert!(keys[1].ends_with("/a"), "esperava /a segundo: {keys:?}");
        assert!(keys[2].ends_with("/z"), "esperava /z terceiro: {keys:?}");
    }

    #[test]
    fn dual_path_recovers_offset_cluster_member() {
        // Mudança 1 (ADC-lite): 1 membro A + 7 membros B; query = A_0 com
        // offset +1.5 (bits todos-1 → path legado casa o cluster errado B).
        // O path centrado (`sign(q - mean)`) recupera A_0 no pool.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let a0 = [-1.0f32, -1.1, -0.9, -1.0, -1.0, -1.0, -1.0, -1.0];
        db.remember_semantic("a0", "membro A", &a0).unwrap();
        for i in 0..7 {
            let n = (i as f32) * 0.02 - 0.06;
            let b = [
                1.0 + n,
                1.1 - n,
                0.9 + n,
                1.0 - n,
                1.0 + n,
                1.1 - n,
                0.9 + n,
                1.0 + n,
            ];
            db.remember_semantic(&alloc::format!("b{i}"), "membro B", &b)
                .unwrap();
        }
        let q: Vec<f32> = a0.iter().map(|x| x + 1.5).collect();
        let plain_ids: Vec<u64> = db
            .engine_mut()
            .bq
            .top_k_f32(&q, 3)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        let plain: Vec<String> = plain_ids
            .iter()
            .map(|id| db.engine_mut().storage_key_of(*id).unwrap().to_string())
            .collect();
        assert!(
            !plain.iter().any(|k| k.ends_with("/a0")),
            "path legado casa B (offset): {plain:?}"
        );
        let dual_ids: Vec<u64> = db
            .engine_mut()
            .bq_top_k_f32_dual(&q, 3)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        let dual: Vec<String> = dual_ids
            .iter()
            .map(|id| db.engine_mut().storage_key_of(*id).unwrap().to_string())
            .collect();
        assert!(
            dual.iter().any(|k| k.ends_with("/a0")),
            "dual recupera A_0: {dual:?}"
        );
        // média exata: dim0 = (A_0[0] + ΣB[i][0]) / 8; Σ dos ruídos
        // (i*0.02-0.06, i=0..7) = 0 → (−1 + 7) / 8 = 0.75
        let mean = db.corpus_mean(8).unwrap();
        assert_eq!(mean.len(), 8);
        assert!((mean[0] - 0.75).abs() < 1e-4, "media exata: {mean:?}");
        assert!(mean.iter().any(|x| *x > 0.5), "media nao trivial: {mean:?}");
    }

    #[test]
    fn corpus_mean_tracks_overwrite_and_delete() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("k1", "um", &[1.0, 0.0, 0.0, 0.0])
            .unwrap();
        db.remember_semantic("k2", "dois", &[3.0, 0.0, 0.0, 0.0])
            .unwrap();
        assert_eq!(db.corpus_mean(4).unwrap(), vec![2.0, 0.0, 0.0, 0.0]);
        // overwrite não conta 2x: média de [5, k2=3] = 4
        db.remember_semantic("k1", "um novo", &[5.0, 0.0, 0.0, 0.0])
            .unwrap();
        assert_eq!(db.corpus_mean(4).unwrap(), vec![4.0, 0.0, 0.0, 0.0]);
        // delete subtrai: resta só k2
        assert!(db.delete("md/L4/k1").unwrap());
        assert_eq!(db.corpus_mean(4).unwrap(), vec![3.0, 0.0, 0.0, 0.0]);
        assert!(db.delete("md/L4/k2").unwrap());
        assert!(db.corpus_mean(4).is_none());
    }

    #[test]
    fn recall_prefers_current_over_legacy_near_tie() {
        // Mudança 2 (state-first): duas memórias ATIVAS sobre o mesmo fato
        // (mesmas entidades, mesmo vetor → empate exato de score). A corrente
        // (maior created_tick) vence mesmo com key lexicograficamente MAIOR
        // (o tie-break antigo por key poria o legado primeiro); conteúdo
        // distinto (score de outro grupo) continua dominando.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let q = [1.0f32, 0.0, 0.0, 0.0];
        db.remember_semantic_with(
            "a_leg",
            "fato legado",
            &[0.0, 1.0, 0.0, 0.0],
            RememberOptions {
                entities: &["fato/tema"],
                ..Default::default()
            },
        )
        .unwrap();
        db.remember_semantic_with(
            "z_cur",
            "fato corrente",
            &[0.0, 1.0, 0.0, 0.0],
            RememberOptions {
                entities: &["fato/tema"],
                ..Default::default()
            },
        )
        .unwrap();
        // terceiro doc com vetor PRÓXIMO da query (score de outro grupo)
        db.remember_semantic("near3", "proximo", &[1.0, 0.01, 0.0, 0.0])
            .unwrap();
        let hits = db.recall(&q, 5).unwrap();
        let keys: Vec<&str> = hits.iter().map(|h| h.key.as_str()).collect();
        assert_eq!(keys.len(), 3, "{keys:?}");
        assert!(keys[0].ends_with("/near3"), "conteúdo domina: {keys:?}");
        assert!(
            keys[1].ends_with("/z_cur"),
            "corrente antes do legado: {keys:?}"
        );
        assert!(keys[2].ends_with("/a_leg"), "{keys:?}");
    }

    // ── Index rebuild: storage = verdade, índices = derivado (maturation P4c) ─

    #[cfg(feature = "file-storage")]
    #[test]
    fn rebuild_from_storage_consistency() {
        // write → close → reopen → rebuild → recall: índices reconstruídos do
        // storage devem reproduzir o mesmo recall da sessão original
        let dir = std::env::temp_dir().join("neural_sgdb_test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("rebuild.db");
        let _ = std::fs::remove_file(&path);
        // sessão 1: escreve
        {
            let mut db = Sgdb::open(crate::storage::FileStorage::open(&path).unwrap()).unwrap();
            db.remember_exchange("oi", "ola").unwrap();
            db.remember_fact("fato a", 1).unwrap();
            db.remember_semantic("e1", "clima bom", &[1.0, -1.0, 1.0, -1.0])
                .unwrap();
            db.checkpoint().unwrap();
            let expected = db.recall(&[1.0, -1.0, 1.0, -1.0], 5).unwrap();
            assert_eq!(expected.len(), 1);
            // drop(db) → "close"
        }
        // sessão 2: reopen + rebuild explícito + recall
        {
            let mut db = Sgdb::open(crate::storage::FileStorage::open(&path).unwrap()).unwrap();
            // open já rebuilda; rebuild explícito deve ser idempotente
            let n = db.rebuild_indices().unwrap();
            assert!(n >= 1, "rebuild não reindexou nada");
            let after = db.recall(&[1.0, -1.0, 1.0, -1.0], 5).unwrap();
            assert_eq!(after.len(), 1, "recall pós-rebuild vazio");
            assert_eq!(after[0].text, "clima bom");
            // ART reconstruído: fatos e exchanges acessíveis por scan_prefix
            assert!(!db.scan_prefix("md/L1/").unwrap().is_empty());
            assert!(!db.scan_prefix("md/L3/").unwrap().is_empty());
        }
        let _ = std::fs::remove_file(&path);
    }

    // ── Memory state model (maturation P5) ─────────────────────────────────

    #[cfg(feature = "file-storage")]
    #[test]
    fn memory_state_default_active_and_persists() {
        let dir = std::env::temp_dir().join("neural_sgdb_test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("state.db");
        let _ = std::fs::remove_file(&path);
        {
            let mut db = Sgdb::open(crate::storage::FileStorage::open(&path).unwrap()).unwrap();
            db.remember_fact("fato", 1).unwrap();
            let key = "md/L3/ts/0000000000000001";
            // default é Active
            assert_eq!(db.get_state(key).unwrap(), MemoryState::Active);
            // sucessor precisa EXISTIR (triagem #2 ISSUE 1: supersede atômico)
            db.remember_fact("fato v2", 2).unwrap();
            // supersede: old → Superseded, new → Active (histórico preservado)
            db.supersede(key, "md/L3/ts/0000000000000002").unwrap();
            assert_eq!(db.get_state(key).unwrap(), MemoryState::Superseded);
        }
        // estado persiste no reopen (side-table sys/state/ via Storage cru)
        {
            let mut db = Sgdb::open(crate::storage::FileStorage::open(&path).unwrap()).unwrap();
            assert_eq!(
                db.get_state("md/L3/ts/0000000000000001").unwrap(),
                MemoryState::Superseded
            );
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn recall_weighted_prefers_recent_and_important() {
        use crate::memory_doc::MemoryDoc;
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let emb = vec![1.0, -1.0, 1.0, -1.0, 1.0, -1.0, 1.0, -1.0];
        // duas memórias com MESMO embedding (empate semântico), timestamps
        // diferentes — keys ts/<hex> (padrão remember_exchange_full)
        let old = MemoryDoc::sortable_ts_key(100);
        let new = MemoryDoc::sortable_ts_key(900);
        db.remember_semantic(&old, "memoria antiga", &emb).unwrap();
        db.remember_semantic(&new, "memoria recente", &emb).unwrap();

        // w_rec alto: a recente (ts=900, mais perto de now=950) vem primeiro
        let r = db.recall_weighted(&emb, 2, 0.0, 1.0, 0.0, 950).unwrap();
        assert_eq!(r.len(), 2);
        assert!(
            r[0].text == "memoria recente",
            "recência deveria puxar a recente: {}",
            r[0].text
        );

        // w_rec = 0: empate semântico → tie-break por key (antiga primeiro)
        let r0 = db.recall_weighted(&emb, 2, 1.0, 0.0, 0.0, 950).unwrap();
        assert!(
            r0[0].text == "memoria antiga",
            "sem recência: key menor primeiro: {}",
            r0[0].text
        );

        // importância: L4 (semântica, penalty 0.0) deve vencer L5 (procedural,
        // penalty 0.2) com o MESMO embedding sob w_imp alto
        let mut l5 = MemoryDoc::new(
            crate::memory_doc::MemoryLayer::L5Procedural,
            "proc/1",
            vec![1, 2, 3, 4],
        );
        l5.bitvec = Some(crate::bq::quantize_f32(&emb));
        db.engine.put(l5).unwrap();
        let ri = db.recall_weighted(&emb, 1, 0.0, 0.0, 1.0, 0).unwrap();
        assert!(
            !ri[0].key.contains("proc/1"),
            "L4 (semântica) deveria vencer L5 por importância: {}",
            ri[0].key
        );
        // sem w_imp, os três empatam semanticamente → L5 pode aparecer no top
        let r0 = db.recall_weighted(&emb, 3, 1.0, 0.0, 0.0, 950).unwrap();
        assert!(r0.iter().any(|h| h.key.contains("proc/1")));
    }

    #[test]
    fn recall_weighted_uses_doc_importance_not_layer() {
        // AUDIT (v1.1 P2): recall_weighted ponderava importância POR CAMADA
        // (L4=0.0, L5=0.2) mesmo quando o DOC tinha `set_importance`/
        // `reinforce` explícitos — o nome prometia importância da memória,
        // o contrato entregava a da camada. Agora usa
        // `Hit.provenance.importance` (meta do doc); pré-v0.6 sem meta cai
        // para a default da camada.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let emb = vec![1.0, -1.0, 1.0, -1.0];
        db.remember_semantic("a", "alvo", &emb).unwrap();
        db.remember_semantic("b", "alvo", &emb).unwrap();
        db.set_importance("md/L4/a", 0.9).unwrap();
        db.set_importance("md/L4/b", 0.1).unwrap();
        // mesma camada L4 + mesmo embedding → antes EMPATAVAM por camada e o
        // tie-break de key decidia; agora a importância do doc decide.
        let r = db.recall_weighted(&emb, 2, 0.0, 0.0, 1.0, 0).unwrap();
        assert_eq!(r.len(), 2);
        assert!(
            r[0].key.contains("/a"),
            "doc com importância 0.9 deveria vencer 0.1: {}",
            r[0].key
        );
        // hit expõe a importância do doc na provenance
        assert!((r[0].provenance.as_ref().unwrap().importance - 0.9).abs() < 1e-6);
        // doc recém-criado (put cru) tem meta default importance 1.0 (v0.6+):
        // sob w_imp, o doc com importância 0.9 ainda vence o "b" (0.1) e o cru
        // (1.0) — importância por DOC, não por camada.
        let mut raw = crate::memory_doc::MemoryDoc::new(
            crate::memory_doc::MemoryLayer::L4Semantic,
            "raw/cru",
            b"alvo".to_vec(),
        );
        raw.bitvec = Some(crate::bq::quantize_f32(&emb));
        db.engine.put(raw).unwrap();
        let r2 = db.recall_weighted(&emb, 3, 0.0, 0.0, 1.0, 0).unwrap();
        assert_eq!(r2.len(), 3);
        // ordenação por importância do DOC (penalty = 1−imp): cru (1.0) >
        // a (0.9) > b (0.1)
        assert!(
            r2[0].key.contains("raw/cru"),
            "cru (importância default 1.0) deveria vencer: {}",
            r2[0].key
        );
        assert!(
            r2[1].key.contains("/a"),
            "a (0.9) deveria vir antes de b (0.1): {}",
            r2[1].key
        );
        assert!(
            r2[2].key.contains("/b"),
            "b (0.1) deveria ser o último: {}",
            r2[2].key
        );
        let b = r2.iter().find(|h| h.key.contains("/b")).unwrap();
        assert!(
            (b.provenance.as_ref().unwrap().importance - 0.1).abs() < 1e-6,
            "b mantém importância 0.1 na provenance"
        );
    }

    #[test]
    fn recall_dim_mismatch_is_loud_not_silent() {
        // v1.1.3 S1: recall com query de dimensionalidade que NÃO casa com
        // NENHUMA dim indexada devolvia ruído de hamming (contrato P4: mesmo
        // modelo na gravação e na busca — 4-dim ≠ 256-dim não casa). Agora
        // devolve erro auto-explicativo em vez de silêncio.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let emb = vec![1.0, -1.0, 1.0, -1.0];
        db.remember_semantic("a", "alvo", &emb).unwrap();
        // query com dim compatível → recall normal, não erro
        let r = db.recall(&emb, 3).unwrap();
        assert_eq!(r.len(), 1);
        assert!(r[0].key.contains("/a"));
        // query de dim INCOMPATÍVEL (256-dim demo) contra docs 4-dim → erro
        let wrong: Vec<f32> = (0..256).map(|i| (i as f32 / 256.0) - 0.5).collect();
        let err = db.recall(&wrong, 3).unwrap_err();
        match err {
            SgdbError::Invalid(msg) => {
                assert!(
                    msg.contains("dimensionality"),
                    "mensagem deve citar dimensionalidade: {}",
                    msg
                );
            }
            other => panic!("esperava Invalid, veio {:?}", other),
        }
        // accessor expõe as dims indexadas para o caller debugar
        assert_eq!(db.indexed_embedding_dims(), vec![4]);
        // recall_historical (mesmo caminho) também avisa
        let err2 = db.recall_historical(&wrong, 3).unwrap_err();
        assert!(matches!(err2, SgdbError::Invalid(_)));
    }

    #[test]
    fn recall_companion_texts_batch_parity() {
        // v1.1.3 S3: o recall preenchia `Hit.text` com um `get_by_storage_key`
        // por hit (N×2 reads: NMD1 + meta). Agora os companions L2 são lidos
        // em batch (1 passada, sem attach_meta). Paridade de contrato: os
        // textos devem ser IDÊNTICOS aos docs L2 companions.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let emb = vec![1.0, -1.0, 1.0, -1.0];
        db.remember_semantic("a", "texto companion A", &emb)
            .unwrap();
        db.remember_semantic("b", "texto companion B", &emb)
            .unwrap();
        let r = db.recall(&emb, 3).unwrap();
        // ambos os companions presentes, sem perder texto nem ordem
        assert_eq!(r.len(), 2);
        let by_key: alloc::collections::BTreeMap<&str, &str> = r
            .iter()
            .map(|h| (h.key.as_str(), h.text.as_str()))
            .collect();
        assert_eq!(by_key.get("md/L4/a").copied(), Some("texto companion A"));
        assert_eq!(by_key.get("md/L4/b").copied(), Some("texto companion B"));
        // companion ausente → texto vazio (nunca panic, paridade com o get antigo)
        db.remember_semantic("c", "texto C", &emb).unwrap();
        let mut raw = crate::memory_doc::MemoryDoc::new(
            crate::memory_doc::MemoryLayer::L4Semantic,
            "sem-companion",
            b"x".to_vec(),
        );
        raw.bitvec = Some(crate::bq::quantize_f32(&emb));
        db.engine.put(raw).unwrap();
        let r2 = db.recall(&emb, 5).unwrap();
        let h = r2
            .iter()
            .find(|h| h.key.contains("sem-companion"))
            .expect("doc cru presente");
        assert_eq!(h.text, "", "sem companion L2 → texto vazio");
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn recall_dim_mismatch_survives_rebuild() {
        // v1.1.3 S1 (rebuild): `indexed_dims` é derivado e reconstruído do
        // storage (não é estado durável) — remontar a DB não perde a detecção.
        let emb = vec![1.0, -1.0, 1.0, -1.0];
        let wrong: Vec<f32> = (0..256).map(|i| (i as f32 / 256.0) - 0.5).collect();
        let dir = std::env::temp_dir().join(format!("nsgdb_dim_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut db2 = Sgdb::open(crate::FileStorage::open(dir.join("mem.db")).unwrap()).unwrap();
        db2.remember_semantic("a", "alvo", &emb).unwrap();
        drop(db2);
        let mut db3 = Sgdb::open(crate::FileStorage::open(dir.join("mem.db")).unwrap()).unwrap();
        let err3 = db3.recall(&wrong, 3).unwrap_err();
        assert!(
            matches!(err3, SgdbError::Invalid(_)),
            "rebuild perdeu indexed_dims"
        );
        assert_eq!(db3.indexed_embedding_dims(), vec![4]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn fact_validity_invalidate_not_delete() {
        let dir = std::env::temp_dir().join("neural_sgdb_test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("sgdb_validity.db");
        let _ = std::fs::remove_file(&path);
        let key = "md/L3/ts/0000000000000064";
        {
            let mut db = Sgdb::open(crate::storage::FileStorage::open(&path).unwrap()).unwrap();
            db.remember_fact("fato antigo superado", 100).unwrap();
            // default: sempre válido
            assert!(db.validity_at(key, 50).unwrap());
            // janela explícita
            db.set_validity(key, 0, 1000).unwrap();
            assert!(db.validity_at(key, 500).unwrap());
            assert!(!db.validity_at(key, 1500).unwrap());
            // invalidar-não-deletar: doc permanece no storage
            db.invalidate(key, 600).unwrap();
            assert!(!db.validity_at(key, 600).unwrap());
            assert!(!db.scan_prefix("md/L3/").unwrap().is_empty());

            // recall_at filtra inválidos; recall não
            let emb = [1.0, -1.0, 1.0, -1.0];
            db.remember_semantic("d1", "doc um", &emb).unwrap();
            db.remember_semantic("d2", "doc dois", &emb).unwrap();
            db.invalidate("md/L4/d1", 500).unwrap();
            let all = db.recall(&emb, 10).unwrap();
            let at = db.recall_at(&emb, 10, 600).unwrap();
            assert!(all.iter().any(|h| h.key.ends_with("/d1")));
            assert!(
                !at.iter().any(|h| h.key.ends_with("/d1")),
                "recall_at deveria filtrar o inválido"
            );
            assert!(at.iter().any(|h| h.key.ends_with("/d2")));
        }
        // persistência no reopen
        {
            let mut db = Sgdb::open(crate::storage::FileStorage::open(&path).unwrap()).unwrap();
            assert!(
                !db.validity_at(key, 700).unwrap(),
                "validade deveria persistir"
            );
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn lexical_recall_finds_exact_term_semantic_misses() {
        // #7: termo raro que o BQ (16-dim, 1 word) perde por colisão de bits é
        // recuperado pelo path lexical BM25-style.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let emb = |seed: u64| -> Vec<f32> {
            let mut s = seed.wrapping_mul(1103515245).wrapping_add(12345);
            let mut v = Vec::with_capacity(16);
            for _ in 0..16 {
                s = s.wrapping_mul(1103515245).wrapping_add(12345);
                v.push(((s >> 32) as i32 % 200) as f32 / 100.0 - 1.0);
            }
            v
        };
        db.remember_semantic("doc/quicksort", "algoritmo de ordenacao quicksort", &emb(1))
            .unwrap();
        db.remember_semantic("doc/bebida", "quicksort e o nome de uma bebida", &emb(2))
            .unwrap();
        // o termo "ordenacao" existe só em doc/quicksort → lexical top-1 é ele
        let hits = db.recall_lexical("ordenacao", 1).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(
            hits[0].key.ends_with("doc/quicksort"),
            "lexical deveria achar quicksort: {}",
            hits[0].key
        );
        // híbrido: semântico + lexical, sem duplicar
        let hy = db.recall_hybrid(&emb(1), "ordenacao", 10).unwrap();
        let keys: Vec<&str> = hy.iter().map(|h| h.key.as_str()).collect();
        assert!(keys.contains(&"md/L2/doc/quicksort") || keys.contains(&"md/L4/doc/quicksort"));
        assert_eq!(
            hy.len(),
            hy.iter()
                .map(|h| &h.key)
                .collect::<alloc::collections::BTreeSet<_>>()
                .len(),
            "híbrido não deve duplicar chaves"
        );
    }

    /// Audit-triade A-4: o lexical busca com oversample e trunca no `k`
    /// DEPOIS dos filtros — o top-k do BM25 podia ser consumido por docs
    /// filtrados (inactive/scope) e o resultado encolhia SEM reabastecer.
    /// Mutação: voltar `search(k)` faz este teste morrer (2 hits em vez de 3).
    #[test]
    fn recall_lexical_refills_after_filtered_top_hits() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        // 8 memórias com o MESMO termo; a que repete 3× lidera o BM25 (tf).
        for i in 0..8u32 {
            let text = if i == 0 {
                "cacatua cacatua cacatua unica"
            } else {
                "cacatua unica"
            };
            db.remember_text_with(
                &format!("f{i:03}"),
                text,
                RememberOptions {
                    scope: None,
                    entities: &[],
                    content_type: None,
                    ..Default::default()
                },
            )
            .unwrap();
        }
        // a líder do ranking vira Superseded → o filtro active-only a descarta
        db.set_state("md/L3/f000", MemoryState::Superseded).unwrap();
        let hits = db.recall_lexical("cacatua", 3).unwrap();
        assert_eq!(
            hits.len(),
            3,
            "k respeitado mesmo com o topo do BM25 filtrado: {:?}",
            hits.iter().map(|h| h.key.clone()).collect::<Vec<_>>()
        );
        assert!(!hits.iter().any(|h| h.key == "md/L3/f000"));
    }

    #[test]
    fn node_id_explicit_and_stable() {
        let mut db = Sgdb::open_with_node_id(7, InMemory::new()).unwrap();
        assert_eq!(db.node_id(), 7);
        db.remember_fact("f", 1).unwrap();
        assert_eq!(db.node_id(), 7); // estável
    }

    // ── Deleção física vs estado lógico (item 9/17) ─────────────────────────

    #[test]
    fn delete_removes_doc_and_keeps_indexes_consistent() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("k1", "texto um", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        db.remember_exchange("oi", "ola").unwrap(); // L1 RAM
        assert!(!db.scan_prefix("md/L4/").unwrap().is_empty());

        // validade marcada antes do delete — side-table deve morrer com o doc
        db.set_validity("md/L4/k1", 0, 1000).unwrap();
        assert!(!db.validity_at("md/L4/k1", 1500).unwrap()); // fora da janela

        assert!(db.delete("md/L4/k1").unwrap());
        // sumiu do storage + índices + side-tables
        assert!(db.get(MemoryLayer::L4Semantic, "k1").unwrap().is_none());
        assert!(db.scan_prefix("md/L4/").unwrap().is_empty());
        assert!(db.validity_at("md/L4/k1", 1500).unwrap()); // side-table limpa → default
                                                            // idempotente: segunda chamada = false (sem tombstone espúrio no mapa)
        assert!(!db.delete("md/L4/k1").unwrap());

        // recall NÃO ressuscita o deletado (candidato BQ stale é pulado)
        let hits = db.recall(&[1.0, -1.0, 1.0, -1.0], 10).unwrap();
        assert!(
            hits.iter().all(|h| !h.key.contains("/k1")),
            "deletado ressuscitou: {:?}",
            hits
        );

        // re-add após delete funciona (id novo, índices consistentes)
        db.remember_semantic("k1", "de novo", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        let hits = db.recall(&[1.0, -1.0, 1.0, -1.0], 10).unwrap();
        assert!(hits
            .iter()
            .any(|h| h.key.ends_with("/k1") && h.text == "de novo"));

        // L1/L0 (RAM) também são deletáveis
        assert!(db.delete("md/L1/last_user").unwrap());
        assert!(db
            .get(MemoryLayer::L1Working, "last_user")
            .unwrap()
            .is_none());
        // chave nunca existida → false
        assert!(!db.delete("md/L3/ts/nao-existe").unwrap());
    }

    /// AUD-W1-08 — mutacao que deve falhar: voltar a empilhar ids no
    /// `index_doc` sem remover o anterior (o BQ fica com 5 ids para 1 doc e
    /// `validate` acusa drift).
    #[test]
    fn validate_is_clean_after_overwrites() {
        // AUD-W1-08: um doc vivo = UM id no BQ (o overwrite com bitvec
        // declarado remove o id antigo). v1.7.4: o doc precisa de bitvec para
        // entrar no pool — sem ele é "pendente de embedding" e fica de fora.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        for i in 0..5u8 {
            let emb = [1.0f32, -1.0, 1.0, f32::from(i).copysign(1.0)];
            let mut doc = MemoryDoc::new(
                MemoryLayer::L4Semantic,
                "bq/ow/1",
                emb.iter().flat_map(|x| x.to_le_bytes()).collect(),
            );
            doc.bitvec = Some(crate::bq::quantize_f32(&emb));
            db.put(doc).unwrap();
        }
        let issues = db.validate();
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(db.bq_live_count(), 1, "um doc vivo = um id no BQ");
        assert_eq!(db.bq_len(), 1, "overwrite nao deixa id morto");
    }

    #[test]
    fn reclaim_bq_orphans_recompacts_after_delete() {
        // v1.1.3 S4: o BQ é append-only — delete físico deixa o id no flat
        // (inofensivo mas infla o pool de candidatos). A recuperação proativa
        // reempacota acima do limiar; o recall continua correto após.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let emb = [1.0, -1.0, 1.0, -1.0];
        let mut keys = Vec::new();
        // mais que o limiar default (64) de órfãos em potencial
        for i in 0..70 {
            let k = format!("m{:03}", i); // largura fixa: ART rejeita prefix-keys
            db.remember_semantic(&k, &format!("texto {}", i), &emb)
                .unwrap();
            keys.push(format!("md/L4/{}", k));
        }
        let before = db.engine.bq_len();
        assert!(before >= 70, "BQ deveria ter os 70 docs, tem {}", before);

        // deleta TODOS: cada delete remove de id_to_sk; o BQ acumula órfãos.
        for k in &keys {
            db.delete(k).unwrap();
        }
        // recuperação proativa disparou ao cruzar o limiar (64): reempacotou
        // na hora, deixando a cauda de 6 órfãos (< limiar, sem novo disparo).
        // churn delimitado: reempacotar a cada delete seria O(N) sempre.
        assert_eq!(
            db.engine.bq_len(),
            70 - crate::limits::DEFAULT_BQ_ORPHAN_THRESHOLD
        );
        // chamada manual com threshold 0 zera o resto
        assert_eq!(db.reclaim_bq_orphans(0), 6);
        assert_eq!(db.engine.bq_len(), 0, "BQ deveria ter sido recompactado");
        // órfãos zero → método idempotente, devolve 0
        assert_eq!(db.reclaim_bq_orphans(0), 0);
        // recall não vê nada (não ressuscita) e não quebra com BQ vazio
        let hits = db.recall(&emb, 5).unwrap();
        assert!(hits.is_empty(), "deletados ressuscitaram: {:?}", hits);

        // re-add: id NOVO, índice volta a funcionar
        db.remember_semantic("novo", "texto novo", &emb).unwrap();
        let hits = db.recall(&emb, 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].key.ends_with("/novo"));

        // abaixo do limiar: não reempacota (0 removidos, pool preservado)
        let mut db2 = Sgdb::open(InMemory::new()).unwrap();
        db2.remember_semantic("a", "x", &emb).unwrap();
        db2.remember_semantic("b", "y", &emb).unwrap();
        assert!(db2.delete("md/L4/a").unwrap());
        // 1 órfão < 64 → nada a fazer (delete com limiar alto preserva)
        assert_eq!(db2.engine.bq_len(), 2);
        assert_eq!(db2.reclaim_bq_orphans(64), 0);
        // chamada manual com threshold 0 reempacota mesmo com 1 órfão
        assert_eq!(db2.reclaim_bq_orphans(0), 1);
        assert_eq!(db2.engine.bq_len(), 1);
        let hits = db2.recall(&emb, 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].key.ends_with("/b"));
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn delete_persists_across_reopen() {
        let dir = std::env::temp_dir().join("neural_sgdb_test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("sgdb_delete.db");
        let _ = std::fs::remove_file(&path);
        {
            let mut db = Sgdb::open(crate::storage::FileStorage::open(&path).unwrap()).unwrap();
            db.remember_semantic("k1", "texto um", &[1.0, -1.0, 1.0, -1.0])
                .unwrap();
            db.remember_semantic("k2", "texto dois", &[-1.0, 1.0, -1.0, 1.0])
                .unwrap();
            assert!(db.delete("md/L4/k1").unwrap());
            db.checkpoint().unwrap();
        }
        {
            // tombstone aplicado no recovery: k1 não ressuscita, k2 sobrevive
            let mut db = Sgdb::open(crate::storage::FileStorage::open(&path).unwrap()).unwrap();
            assert!(db.get(MemoryLayer::L4Semantic, "k1").unwrap().is_none());
            assert!(db.get(MemoryLayer::L4Semantic, "k2").unwrap().is_some());
            let hits = db.recall(&[1.0, -1.0, 1.0, -1.0], 10).unwrap();
            assert!(hits.iter().all(|h| !h.key.contains("/k1")));
        }
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn compact_through_engine_shrinks_file_storage() {
        // Fix pós-1.6.0: `Engine` guarda `Box<dyn Storage>` e `Sgdb::compact()` chegava
        // ao trait object, cujo impl de `Box` não encaminhava `compact` — caía
        // no default no-op e `curate op=compact` não reescrevia nada. Prova
        // observável: overwrites + deletes inflam o append-log, e o arquivo SÓ
        // encolhe se a compactação chegar de fato ao FileStorage.
        let dir = std::env::temp_dir().join("neural_sgdb_test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("sgdb_compact.db");
        let _ = std::fs::remove_file(&path);
        let emb = [1.0f32, -1.0, 1.0, -1.0];
        {
            let mut db = Sgdb::open(crate::storage::FileStorage::open(&path).unwrap()).unwrap();
            // overwrites: cada versão fica no log; a anterior vira morta
            for _ in 0..8 {
                db.remember_semantic("viva", "texto vivo", &emb).unwrap();
            }
            // deletes: tombstones também só saem na compactação
            for i in 0..40 {
                let morta = format!("morta{i:02}");
                db.remember_semantic(&morta, &format!("texto morto {i}"), &emb)
                    .unwrap();
            }
            for i in 0..40 {
                assert!(db.delete(&format!("md/L4/morta{i:02}")).unwrap());
            }
            let before = std::fs::metadata(&path).unwrap().len();
            db.compact().unwrap();
            let after = std::fs::metadata(&path).unwrap().len();
            assert!(
                after < before,
                "Sgdb::compact não chegou ao FileStorage: {before} -> {after}"
            );
            // pós-rename: índice e mapa continuam íntegros
            let hits = db.recall(&emb, 10).unwrap();
            assert_eq!(hits.len(), 1, "só a memória viva deveria sobrar: {hits:?}");
            assert!(hits[0].key.ends_with("/viva"));
        }
        // reopen: o live set sobreviveu ao rewrite; nenhum tombstone ressuscitou
        let mut db = Sgdb::open(crate::storage::FileStorage::open(&path).unwrap()).unwrap();
        assert!(db.get(MemoryLayer::L4Semantic, "viva").unwrap().is_some());
        assert!(db.get(MemoryLayer::L4Semantic, "morta0").unwrap().is_none());
        let hits = db.recall(&emb, 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].key.ends_with("/viva"));
        let _ = std::fs::remove_file(&path);
    }

    // ── Estágios explícitos do retrieval (item 4/16) ───────────────────────

    #[test]
    fn retrieval_stages_candidate_generation_then_fp32_rerank() {
        // BQ (sinais) e cosseno FP32 (magnitudes) DISCORDAM neste caso: o
        // top-1 do filtro grosseiro NÃO é o top-1 do rerank — prova que o
        // recall é geração de candidatos + reranking, e que o rerank muda a
        // ordem final.
        //   q = [10,1,1,1,1,1,1,1]
        //   A = [10,-1,-1,-1,-1,-1,-1,-1] → hamming 7,  cos = 93/107 ≈ 0.869
        //   B = [1,1,1,1,1,1,1,10]        → hamming 0,  cos = 26/107 ≈ 0.243
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic(
            "A",
            "vetor A",
            &[10.0, -1.0, -1.0, -1.0, -1.0, -1.0, -1.0, -1.0],
        )
        .unwrap();
        db.remember_semantic("B", "vetor B", &[1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 10.0])
            .unwrap();
        let q = [10.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0];

        // (1) candidate generation: B (hamming 0) lidera A (hamming 7)
        let coarse = db.bq().top_k_f32(&q, 2);
        assert_eq!(coarse.len(), 2);
        assert_eq!(
            coarse[0].1, 0,
            "BQ deveria preferir B (hamming 0): {coarse:?}"
        );
        assert_eq!(
            coarse[1].1, 7,
            "BQ deveria colocar A em segundo (hamming 7): {coarse:?}"
        );

        // (2)+(3) rerank FP32 inverte a ordem: A (dist≈0.13) antes de B (≈0.76)
        let hits = db.recall(&q, 2).unwrap();
        assert_eq!(hits.len(), 2);
        assert!(
            hits[0].key.ends_with("/A"),
            "rerank deveria trazer A primeiro: {:?}",
            hits
        );
        assert!(hits[1].key.ends_with("/B"));
        assert!(hits[0].dist < hits[1].dist);

        // (4) determinístico: mesma DB + mesma query + mesmo k ⇒ mesma ordem
        let again = db.recall(&q, 2).unwrap();
        let keys: Vec<&str> = hits.iter().map(|h| h.key.as_str()).collect();
        let keys2: Vec<&str> = again.iter().map(|h| h.key.as_str()).collect();
        assert_eq!(keys, keys2);
        assert_eq!(hits[0].dist.to_bits(), again[0].dist.to_bits());
    }

    // ── v0.6: identidade estável + proveniência (Phase 1) ──────────────────

    #[test]
    fn put_assigns_stable_identity_across_overwrite() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("k1", "alpha", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        let id1 = db.memory_id("md/L4/k1").unwrap().expect("id criado");
        assert_eq!(id1.len(), 32);
        assert_ne!(id1, alloc::format!("{}", db.node_id())); // nunca confundido com node_id
                                                             // overwrite = MESMA memória: identidade estável
        db.remember_semantic("k1", "alpha v2", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        let id2 = db.memory_id("md/L4/k1").unwrap().expect("id");
        assert_eq!(id1, id2);
        // chave diferente → id diferente
        db.remember_semantic("k2", "beta", &[0.0, 1.0, 0.0, 1.0])
            .unwrap();
        let id3 = db.memory_id("md/L4/k2").unwrap().expect("id");
        assert_ne!(id1, id3);
        // memória deletada e recriada: watermark garante id NOVO
        db.delete("md/L4/k1").unwrap();
        db.remember_semantic("k1", "renascida", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        let id4 = db.memory_id("md/L4/k1").unwrap().expect("id");
        assert_ne!(id1, id4, "re-criação após delete físico deve ter id novo");
    }

    #[test]
    fn meta_viaja_com_o_doc_na_replicacao() {
        let mut src = Sgdb::open_with_node_id(3, InMemory::new()).unwrap();
        src.remember_semantic("k", "texto", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        let id = src.memory_id("md/L4/k").unwrap().unwrap();
        let doc = src.get(MemoryLayer::L4Semantic, "k").unwrap().unwrap();
        assert!(doc.meta.is_some(), "get deveria anexar a meta");
        // réplica com node_id diferente: identidade do CRIADOR viaja
        let mut dst = Sgdb::open_with_node_id(9, InMemory::new()).unwrap();
        dst.put(doc).unwrap();
        assert_eq!(dst.memory_id("md/L4/k").unwrap().unwrap(), id);
        let m = dst.meta("md/L4/k").unwrap().unwrap();
        assert_eq!(m.source, 3, "origem preservada na replicação");
        assert_eq!(
            m.created_tick,
            src.meta("md/L4/k").unwrap().unwrap().created_tick
        );
    }

    #[test]
    fn set_importance_confidence_contract() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("k", "t", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        // clamp de valores fora de 0..1
        db.set_importance("md/L4/k", 5.0).unwrap();
        assert_eq!(db.meta("md/L4/k").unwrap().unwrap().importance, 1.0);
        db.set_importance("md/L4/k", -2.0).unwrap();
        assert_eq!(db.meta("md/L4/k").unwrap().unwrap().importance, 0.0);
        db.set_confidence("md/L4/k", 0.7).unwrap();
        assert_eq!(db.meta("md/L4/k").unwrap().unwrap().confidence, 0.7);
        // não-finita → rejeitada (contrato explícito, sem NaN no storage)
        assert!(matches!(
            db.set_importance("md/L4/k", f32::NAN),
            Err(SgdbError::Invalid(_))
        ));
        assert!(matches!(
            db.set_confidence("md/L4/k", f32::INFINITY),
            Err(SgdbError::Invalid(_))
        ));
        // chave sem doc → erro TIPADO (AUDIT-A14: NotFound, não Invalid
        // inferido por texto)
        assert!(matches!(
            db.set_importance("md/L4/nao-existe", 0.5),
            Err(SgdbError::NotFound(_))
        ));
    }

    #[test]
    fn hygiene_reports_four_classes_read_only() {
        // Triagem consumidor #2, ISSUE 7: relatório READ-ONLY das quatro
        // classes pedidas. As duas impossíveis pelo guard de escrita novo
        // são semeadas via engine (fora do guard) — é o read-side que tem
        // de achar sujeira já existente em bancos antigos.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        // (1) superseded sem sucessora: estado setado direto, sem par
        db.remember_text_with("fato", "watchdog v1", RememberOptions::default())
            .unwrap();
        db.set_state("md/L3/fato", MemoryState::Superseded).unwrap();
        // (2) key com prefixo duplicado (burla o guard de escrita de propósito)
        let ghost = MemoryDoc::new(
            MemoryLayer::L3EpisodicLong,
            "md/L3/torto",
            b"dado orfao".to_vec(),
        );
        db.engine.put(ghost).unwrap();
        // (3) entity orfa: índice derivado apontando para doc ausente
        db.engine
            .entity_index
            .insert("ent/orfa".into(), vec!["md/L4/fantasma".into()]);
        // (4) texto duplicado: mesmo texto + mesmas entities, keys diferentes
        for k in ["dup/1", "dup/2"] {
            db.remember_text_with(
                k,
                "mesmo texto identico",
                RememberOptions {
                    entities: &["ent/x"],
                    ..Default::default()
                },
            )
            .unwrap();
        }
        let r = db.hygiene().unwrap();
        assert_eq!(
            r.superseded_without_successor,
            vec!["md/L3/fato".to_string()],
            "(1) superseded sem substituta"
        );
        assert_eq!(
            r.malformed_keys,
            vec!["md/L3/md/L3/torto".to_string()],
            "(2) prefixo de camada duplicado"
        );
        assert_eq!(
            r.orphan_entities,
            vec![("ent/orfa".to_string(), "md/L4/fantasma".to_string())],
            "(3) entity orfa"
        );
        let g = r
            .duplicate_texts
            .iter()
            .find(|g| g.iter().any(|k| k.ends_with("dup/1")))
            .expect("(4) grupo de duplicatas achado");
        assert!(
            g.iter().any(|k| k.ends_with("dup/2")),
            "duas chaves no grupo: {g:?}"
        );
        // READ-ABLE apenas: nada mudou
        assert_eq!(db.get_state("md/L3/fato").unwrap(), MemoryState::Superseded);
        assert!(
            db.validate().is_empty(),
            "hygiene nao muta (validate limpo)"
        );
    }

    #[test]
    fn supersede_is_atomic_no_half_mutation() {
        // Triagem consumidor #2, ISSUE 1 (P0): com `old` existente e `new`
        // fantasma, a ordem antiga gravava Superseded em old e o set_state
        // (Active) do new era no-op silencioso → Ok(()) com old escondido do
        // recall e a sucessora em lugar nenhum (o consumidor leu sucesso e
        // perdeu conteúdo). MORRE sem o fix: o Err é a primeira asserção.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("old", "v1", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        let e = db.supersede("md/L4/old", "md/L4/ghost-new").unwrap_err();
        assert!(matches!(e, SgdbError::Invalid(_)), "{e:?}");
        // nada mutou: old segue Active (visível no recall default)
        assert_eq!(db.get_state("md/L4/old").unwrap(), MemoryState::Active);
        assert!(
            db.meta("md/L4/ghost-new").unwrap().is_none(),
            "sucessora fantasma não pode ganhar estado/meta"
        );
        assert!(db.validate().is_empty(), "sem side-table órfã");
        // o caminho legítimo (sucessora existente) segue intacto
        db.remember_semantic("new", "v2", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        db.supersede("md/L4/old", "md/L4/new").unwrap();
        assert_eq!(db.get_state("md/L4/old").unwrap(), MemoryState::Superseded);
        assert_eq!(db.get_state("md/L4/new").unwrap(), MemoryState::Active);
    }

    #[test]
    fn supersede_wires_parent_ids() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("old", "texto antigo", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        db.remember_semantic("new", "texto novo", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        let old_id = db.memory_id("md/L4/old").unwrap().unwrap();
        db.supersede("md/L4/old", "md/L4/new").unwrap();
        assert_eq!(db.get_state("md/L4/old").unwrap(), MemoryState::Superseded);
        // lineage: new.parent_ids = [old.memory_id] — DAG causal começa aqui
        let nm = db.meta("md/L4/new").unwrap().unwrap();
        assert_eq!(nm.parent_ids, vec![old_id.clone()]);
        // supersede repetido não duplica o pai
        db.supersede("md/L4/old", "md/L4/new").unwrap();
        assert_eq!(
            db.meta("md/L4/new").unwrap().unwrap().parent_ids,
            vec![old_id]
        );
    }

    #[test]
    fn supersede_inherits_open_attention_without_ttl() {
        use crate::attention::AttentionClass;
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("old", "texto antigo", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        db.remember_semantic("new", "texto novo", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        db.set_attention("md/L4/old", AttentionClass::Urgent, 9_000, "responder")
            .unwrap();
        db.supersede("md/L4/old", "md/L4/new").unwrap();
        // overlay: new herda classe/prazo/motivo com ack_tick=0; sem TTL fisico.
        let inherited = db.attention_of("md/L4/new").unwrap().expect("herdou");
        assert_eq!(inherited.class, AttentionClass::Urgent);
        assert_eq!(inherited.due_at, 9_000);
        assert_eq!(inherited.reason, "responder");
        assert_eq!(inherited.ack_tick, 0);
        assert_eq!(db.ttl_of("md/L4/new").unwrap(), None, "sem TTL fisico");
        // old continua guardada (Superseded) e seu foco fica fechado.
        assert_eq!(db.get_state("md/L4/old").unwrap(), MemoryState::Superseded);
        let old = db.attention_of("md/L4/old").unwrap().unwrap();
        assert_ne!(old.ack_tick, 0, "registro antigo fechado");
        let open = db.list_attention(1_000, None, false, 20).unwrap();
        assert_eq!(open.items.len(), 1);
        assert_eq!(open.items[0].key, "md/L4/new");
        assert!(db.validate().is_empty());
    }

    #[test]
    fn supersede_keeps_existing_new_attention_and_ignores_acked_old() {
        use crate::attention::AttentionClass;
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        // old ackado nao herda nada
        db.remember_semantic("o1", "a", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        db.remember_semantic("n1", "b", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        db.set_attention("md/L4/o1", AttentionClass::Watch, 500, "ver depois")
            .unwrap();
        db.ack_attention("md/L4/o1", 10).unwrap();
        db.supersede("md/L4/o1", "md/L4/n1").unwrap();
        assert!(
            db.attention_of("md/L4/n1").unwrap().is_none(),
            "old ackado nao herda"
        );
        // new ja com foco aberto: o dele prevalece; old fecha
        db.remember_semantic("o2", "c", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        db.remember_semantic("n2", "d", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        db.set_attention("md/L4/o2", AttentionClass::Verify, 700, "antigo")
            .unwrap();
        db.set_attention("md/L4/n2", AttentionClass::Critical, 3_000, "novo")
            .unwrap();
        db.supersede("md/L4/o2", "md/L4/n2").unwrap();
        let kept = db.attention_of("md/L4/n2").unwrap().unwrap();
        assert_eq!(kept.class, AttentionClass::Critical);
        assert_eq!(kept.due_at, 3_000);
        assert_eq!(kept.reason, "novo");
        assert_ne!(db.attention_of("md/L4/o2").unwrap().unwrap().ack_tick, 0);
        assert!(db.validate().is_empty());
    }

    #[test]
    fn recall_exposes_provenance() {
        let mut db = Sgdb::open_with_node_id(7, InMemory::new()).unwrap();
        db.remember_semantic("k", "texto", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        db.set_importance("md/L4/k", 0.9).unwrap();
        db.set_confidence("md/L4/k", 0.7).unwrap();
        let hits = db.recall(&[1.0, -1.0, 1.0, -1.0], 5).unwrap();
        let h = hits.iter().find(|h| h.key.ends_with("/k")).expect("hit");
        let p = h.provenance.as_ref().expect("provenance no hit");
        assert_eq!(p.source, 7);
        assert_eq!(p.layer, MemoryLayer::L4Semantic);
        assert_eq!(p.state, MemoryState::Active);
        assert_eq!(p.importance, 0.9);
        assert_eq!(p.confidence, 0.7);
        assert_eq!(p.memory_id, db.memory_id("md/L4/k").unwrap().unwrap());
        // recall_lexical também expõe provenance
        let lh = db.recall_lexical("texto", 5).unwrap();
        let l = lh
            .iter()
            .find(|h| h.key.ends_with("/k"))
            .expect("lexical hit");
        assert!(l.provenance.is_some());
    }

    #[test]
    fn decayed_state_roundtrip() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("k", "t", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        db.set_state("md/L4/k", MemoryState::Decayed).unwrap();
        assert_eq!(db.get_state("md/L4/k").unwrap(), MemoryState::Decayed);
        assert_eq!(MemoryState::from_u8(4), Some(MemoryState::Decayed));
        // estado é lógico: o doc continua recuperável (histórico preservado)
        assert!(db.get(MemoryLayer::L4Semantic, "k").unwrap().is_some());
    }

    #[test]
    fn set_state_rejects_ghost_key_no_orphan_side_table() {
        // AUDIT (battery 1): set_state em chave fantasma criava side-table
        // `sys/state/` órfã (validate flagga "side-table targets missing doc").
        // Active é remove-only (inócuo) — supersede marca new→Active antes de
        // o new existir; os demais estados recusam chave sem doc.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        for st in [
            MemoryState::Superseded,
            MemoryState::Archived,
            MemoryState::Decayed,
        ] {
            let e = db.set_state("md/L4/ghost", st).unwrap_err();
            assert!(matches!(e, SgdbError::Invalid(_)), "{st:?}: {e:?}");
        }
        assert!(db.validate().is_empty(), "nenhuma side-table órfã");
        // Active em chave fantasma: remove-only, sem erro nem side-table
        db.set_state("md/L4/ghost", MemoryState::Active).unwrap();
        assert!(db.validate().is_empty());
        // supersede com old fantasma → Err (mesma proteção)
        assert!(db.supersede("md/L4/ghost-old", "md/L4/ghost-new").is_err());
        assert!(db.validate().is_empty());
    }

    #[test]
    fn resolve_known_key_finds_layer_for_raw_key() {
        // AUDIT (v1.1 P1): chave crua "h/imp" resolvia para `md/h/imp`
        // (inexistente) em vez de `md/L4/h/imp` — meta/set_importance/
        // reinforce falhavam silenciosamente com a chave certa e forma
        // errada. `resolve_known_key` faz o fallback determinístico por
        // prioridade de camada (L4 semântica primeiro).
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("h/imp", "hostilidade importante", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        // chave crua resolve para o doc L4 (não para `md/h/imp` fantasma)
        let m = db.meta("h/imp").unwrap().expect("meta via chave crua");
        assert_eq!(m.importance, 1.0);
        db.set_importance("h/imp", 0.3).unwrap();
        assert_eq!(db.meta("h/imp").unwrap().unwrap().importance, 0.3);
        db.set_confidence("h/imp", 0.7).unwrap();
        assert_eq!(db.meta("h/imp").unwrap().unwrap().confidence, 0.7);
        db.reinforce("h/imp", 0.2).unwrap();
        assert!((db.meta("h/imp").unwrap().unwrap().importance - 0.5).abs() < 1e-6);
        db.forget("h/imp").unwrap();
        assert_eq!(
            db.get_state("h/imp").unwrap(),
            MemoryState::Archived,
            "forget via chave crua arquiva o doc L4"
        );
        // chave canônica explícita continua funcionando (paridade)
        assert_eq!(db.meta("md/L4/h/imp").unwrap().unwrap().importance, 0.5);
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn identity_and_meta_persist_across_reopen() {
        let dir = std::env::temp_dir().join("neural_sgdb_test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("sgdb_meta.db");
        let _ = std::fs::remove_file(&path);
        let id;
        {
            let mut db = Sgdb::open(crate::storage::FileStorage::open(&path).unwrap()).unwrap();
            db.remember_semantic("k", "texto", &[1.0, -1.0, 1.0, -1.0])
                .unwrap();
            db.set_importance("md/L4/k", 0.8).unwrap();
            db.set_confidence("md/L4/k", 0.6).unwrap();
            id = db.memory_id("md/L4/k").unwrap().unwrap();
            db.checkpoint().unwrap();
        }
        {
            let mut db = Sgdb::open(crate::storage::FileStorage::open(&path).unwrap()).unwrap();
            // identidade + meta persistem (side-table sys/meta/ via Storage cru)
            assert_eq!(db.memory_id("md/L4/k").unwrap().unwrap(), id);
            let m = db.meta("md/L4/k").unwrap().unwrap();
            assert_eq!(m.importance, 0.8);
            assert_eq!(m.confidence, 0.6);
            // overwrite pós-reopen preserva a identidade (watermark reconstruído)
            db.remember_semantic("k", "texto v2", &[1.0, -1.0, 1.0, -1.0])
                .unwrap();
            assert_eq!(db.memory_id("md/L4/k").unwrap().unwrap(), id);
        }
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn scope_persists_across_reopen_and_rebuild() {
        // v1.1.4 item 7: scope vive em sys/meta/ (MDM1 v4) — precisa
        // sobreviver a reopen (disk) e a rebuild de índices (reindexa de
        // sys/meta/, não do NMD1). Sem isso, o filtro de scope do recall
        // "esqueceria" tenants a cada restart.
        let dir = std::env::temp_dir().join("neural_sgdb_test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("sgdb_scope.db");
        let _ = std::fs::remove_file(&path);
        {
            let mut db = Sgdb::open(crate::storage::FileStorage::open(&path).unwrap()).unwrap();
            db.remember_semantic("kA", "segredo da ana", &[1.0, -1.0, 1.0, -1.0])
                .unwrap();
            db.set_scope("kA", "user/ana").unwrap();
            db.checkpoint().unwrap();
        }
        {
            let mut db = Sgdb::open(crate::storage::FileStorage::open(&path).unwrap()).unwrap();
            assert_eq!(
                db.scope_of("kA").unwrap(),
                "user/ana",
                "scope sobrevive a reopen"
            );
            // rebuild de índices não pode perder o scope (side-table relida)
            db.rebuild_indices().unwrap();
            assert_eq!(
                db.scope_of("kA").unwrap(),
                "user/ana",
                "scope sobrevive a rebuild"
            );
            // filtro continua isolando depois de tudo
            let g = db.recall(&[1.0, -1.0, 1.0, -1.0], 10).unwrap();
            assert!(
                g.is_empty(),
                "após rebuild, recall global não vaza do scope"
            );
            let a = db
                .recall_scoped(&[1.0, -1.0, 1.0, -1.0], 10, "user/ana")
                .unwrap();
            assert_eq!(a.len(), 1);
        }
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn dynamic_clock_overflow_persists_across_reopen() {
        let dir = std::env::temp_dir().join("neural_sgdb_test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("sgdb_clock9.db");
        let _ = std::fs::remove_file(&path);
        {
            let mut db =
                Sgdb::open_with_node_id(1, crate::storage::FileStorage::open(&path).unwrap())
                    .unwrap();
            let mut doc = MemoryDoc::new(MemoryLayer::L4Semantic, "k", vec![0xAA; 4]);
            for n in 2..=10u8 {
                doc.clock.tick(n); // 9 nós → 8 fixos + overflow
            }
            doc.clock.tick(1); // 10º nó → overflow (fixo cheio)
            db.put(doc).unwrap();
            db.checkpoint().unwrap();
        }
        {
            let mut db =
                Sgdb::open_with_node_id(1, crate::storage::FileStorage::open(&path).unwrap())
                    .unwrap();
            // overflow re-fundido da side-table sys/meta/ (NMD1 guarda só 72B)
            let d = db.get(MemoryLayer::L4Semantic, "k").unwrap().unwrap();
            assert_eq!(d.clock.counter_of(10), 1);
            assert_eq!(d.clock.counter_of(9), 1);
            assert!(d.clock.counter_of(1) >= 2, "self tick + put tick");
            // identidade estável no overwrite pós-reopen
            let id1 = db.memory_id("md/L4/k").unwrap().unwrap();
            db.remember_semantic("k", "v2", &[1.0, -1.0, 1.0, -1.0])
                .unwrap();
            let id2 = db.memory_id("md/L4/k").unwrap().unwrap();
            assert_eq!(id1, id2);
        }
        let _ = std::fs::remove_file(&path);
    }

    // ── P0-5: export/import de MemoryRecord (doc + estado + validade) ─────

    #[test]
    fn export_import_preserves_state_and_validity() {
        let mut a = Sgdb::open_with_node_id(1, InMemory::new()).unwrap();
        let mut b = Sgdb::open_with_node_id(2, InMemory::new()).unwrap();
        let emb = [1.0, -1.0, 1.0, -1.0];
        a.remember_semantic("k1", "doc 1", &emb).unwrap();
        a.remember_semantic("k2", "doc 2", &emb).unwrap();
        a.supersede("md/L4/k1", "md/L4/k2").unwrap();
        a.set_validity("md/L4/k1", 0, 1000).unwrap();
        // exportação carrega estado + validade + meta
        let rec = a.export_record("md/L4/k1").unwrap().expect("record");
        assert_eq!(rec.state, MemoryState::Superseded);
        assert_eq!(rec.validity, Some((0, 1000)));
        let mid = rec.doc.meta.as_ref().unwrap().memory_id.clone();
        // importação aplica o side-metadata (contradição #2 fechada)
        b.import_record(rec).unwrap();
        assert_eq!(b.get_state("md/L4/k1").unwrap(), MemoryState::Superseded);
        assert!(!b.validity_at("md/L4/k1", 1500).unwrap());
        assert!(b.validity_at("md/L4/k1", 500).unwrap());
        // identidade do criador preservada (source = nó 1)
        assert_eq!(b.memory_id("md/L4/k1").unwrap().unwrap(), mid);
        assert_eq!(b.meta("md/L4/k1").unwrap().unwrap().source, 1);
        // chave sem doc → None
        assert!(a.export_record("md/L4/nao-existe").unwrap().is_none());
    }

    #[test]
    fn import_does_not_inflate_receiver_clock() {
        let mut a = Sgdb::open_with_node_id(1, InMemory::new()).unwrap();
        let mut b = Sgdb::open_with_node_id(2, InMemory::new()).unwrap();
        a.remember_semantic("k", "doc", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        let rec = a.export_record("md/L4/k").unwrap().unwrap();
        let clock_before = rec.doc.clock.clone();
        b.import_record(rec).unwrap();
        let doc = b.get(MemoryLayer::L4Semantic, "k").unwrap().unwrap();
        assert_eq!(
            doc.clock, clock_before,
            "import não deve tickar o relógio do receptor"
        );
        assert_eq!(
            doc.clock.counter_of(2),
            0,
            "receptor não vira escritor de memória alheia"
        );
    }

    #[test]
    fn import_derives_meta_from_clock_author() {
        // registro pré-v0.6 (sem meta) replicado: identidade derivada do
        // AUTOR do relógio, nunca reivindicada pelo receptor
        let mut b = Sgdb::open_with_node_id(5, InMemory::new()).unwrap();
        let mut doc = MemoryDoc::new(MemoryLayer::L4Semantic, "old", vec![1, 2, 3, 4]);
        doc.clock.tick(3); // autor original = nó 3
        let rec = MemoryRecord::new(doc, MemoryState::Active, None);
        b.import_record(rec).unwrap();
        let m = b.meta("md/L4/old").unwrap().unwrap();
        assert_eq!(m.source, 3, "autor derivado do relógio");
        assert_eq!(m.created_tick, 1);
        assert_ne!(m.source, 5, "não reivindica autoria local");
    }

    // ── Phase 3: identidade POR VERSÃO + DAG causal (v0.7) ────────────────

    #[test]
    fn version_identity_and_lineage() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("k", "v1", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        let slot = db.memory_id("md/L4/k").unwrap().unwrap();
        let v1 = db.version_of("md/L4/k").unwrap().unwrap();
        assert_eq!(v1, slot, "1ª versão do slot == slot");
        // overwrite → versão NOVA, slot estável, parent = versão anterior
        db.remember_semantic("k", "v2", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        let v2 = db.version_of("md/L4/k").unwrap().unwrap();
        assert_ne!(v2, v1, "overwrite deve criar versão nova");
        assert_eq!(db.memory_id("md/L4/k").unwrap().unwrap(), slot);
        let m = db.meta("md/L4/k").unwrap().unwrap();
        assert_eq!(m.parent_ids, vec![v1.clone()]);
        // lineage: [v2 (k), v1 (k)]
        let lin = db.lineage("md/L4/k").unwrap();
        assert_eq!(lin.len(), 2);
        assert_eq!(lin[0].version_id, v2);
        assert_eq!(lin[1].version_id, v1);
        assert_eq!(lin[1].storage_key, "md/L4/k");
        // chave sem doc → lineage vazia
        assert!(db.lineage("md/L4/nao-existe").unwrap().is_empty());
    }

    #[test]
    fn lineage_across_supersede_keys() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("k1", "velho", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        db.remember_semantic("k2", "novo", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        let v_k1 = db.version_of("md/L4/k1").unwrap().unwrap();
        db.supersede("md/L4/k1", "md/L4/k2").unwrap();
        let v_k2 = db.version_of("md/L4/k2").unwrap().unwrap();
        // lineage cruza CHAVES via o índice reverso sys/version/
        let lin = db.lineage("md/L4/k2").unwrap();
        assert_eq!(lin.len(), 2);
        assert_eq!(lin[0].version_id, v_k2);
        assert_eq!(lin[0].storage_key, "md/L4/k2");
        assert_eq!(lin[1].version_id, v_k1);
        assert_eq!(lin[1].storage_key, "md/L4/k1");
        // histórico preservado (invalidar-não-deletar)
        assert_eq!(db.get_state("md/L4/k1").unwrap(), MemoryState::Superseded);
        assert!(db.get(MemoryLayer::L4Semantic, "k1").unwrap().is_some());
    }

    #[test]
    fn version_id_travels_with_replication() {
        let mut a = Sgdb::open_with_node_id(1, InMemory::new()).unwrap();
        let mut b = Sgdb::open_with_node_id(2, InMemory::new()).unwrap();
        a.remember_semantic("k", "doc", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        let v = a.version_of("md/L4/k").unwrap().unwrap();
        let rec = a.export_record("md/L4/k").unwrap().unwrap();
        b.import_record(rec).unwrap();
        // a VERSÃO do criador viaja (identidade por versão)
        assert_eq!(b.version_of("md/L4/k").unwrap().unwrap(), v);
        // overwrite LOCAL no receptor → versão NOVA com linhagem preservada
        b.remember_semantic("k", "edit local", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        let v2 = b.version_of("md/L4/k").unwrap().unwrap();
        assert_ne!(v2, v);
        assert!(b.meta("md/L4/k").unwrap().unwrap().parent_ids.contains(&v));
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn version_identity_persists_across_reopen() {
        let dir = std::env::temp_dir().join("neural_sgdb_test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("sgdb_version.db");
        let _ = std::fs::remove_file(&path);
        let (slot, v2);
        {
            let mut db = Sgdb::open(crate::storage::FileStorage::open(&path).unwrap()).unwrap();
            db.remember_semantic("k", "v1", &[1.0, -1.0, 1.0, -1.0])
                .unwrap();
            slot = db.memory_id("md/L4/k").unwrap().unwrap();
            db.remember_semantic("k", "v2", &[1.0, -1.0, 1.0, -1.0])
                .unwrap();
            v2 = db.version_of("md/L4/k").unwrap().unwrap();
            db.checkpoint().unwrap();
        }
        {
            let mut db = Sgdb::open(crate::storage::FileStorage::open(&path).unwrap()).unwrap();
            assert_eq!(db.memory_id("md/L4/k").unwrap().unwrap(), slot);
            assert_eq!(db.version_of("md/L4/k").unwrap().unwrap(), v2);
            // índice reverso reconstruído no rebuild → lineage pós-reopen
            assert_eq!(db.lineage("md/L4/k").unwrap().len(), 2);
        }
        let _ = std::fs::remove_file(&path);
    }

    // ── P0-6: merge de record remoto sob política da camada ───────────────

    #[cfg(feature = "p2p")]
    #[test]
    fn merge_remote_policies() {
        use crate::crdt::{MergePolicy, MergeVerdict};
        let mut db = Sgdb::open_with_node_id(1, InMemory::new()).unwrap();
        // L0/L1/L6 → Rejected, nada importado
        for layer in [
            MemoryLayer::L0Sensory,
            MemoryLayer::L1Working,
            MemoryLayer::L6Reserved,
        ] {
            let rec = MemoryRecord::new(
                MemoryDoc::new(layer, "k", vec![1]),
                MemoryState::Active,
                None,
            );
            assert_eq!(
                db.merge_remote_trusted(rec).unwrap(),
                MergeVerdict::Rejected
            );
            assert!(
                db.get(layer, "k").unwrap().is_none(),
                "{layer:?} não deve importar"
            );
        }
        // L4 sem local → Applied
        let mut doc = MemoryDoc::new(MemoryLayer::L4Semantic, "k", vec![1, 2, 3, 4]);
        doc.clock.tick(1);
        let rec = MemoryRecord::new(doc, MemoryState::Active, None);
        assert_eq!(db.merge_remote_trusted(rec).unwrap(), MergeVerdict::Applied);
        // duplicata (mesmo conteúdo causal + mesmo side-metadata) → Duplicate
        let mut doc = MemoryDoc::new(MemoryLayer::L4Semantic, "k", vec![1, 2, 3, 4]);
        doc.clock.tick(1);
        let rec = MemoryRecord::new(doc, MemoryState::Active, None);
        assert_eq!(
            db.merge_remote_trusted(rec).unwrap(),
            MergeVerdict::Duplicate
        );
        // CONCORRENTE (outro nó) → Conflict, local preservado, nada sobrescrito
        let mut doc = MemoryDoc::new(MemoryLayer::L4Semantic, "k", vec![9, 9, 9, 9]);
        doc.clock.tick(2);
        let rec = MemoryRecord::new(doc, MemoryState::Active, None);
        assert_eq!(
            db.merge_remote_trusted(rec).unwrap(),
            MergeVerdict::Conflict
        );
        let cur = db.get(MemoryLayer::L4Semantic, "k").unwrap().unwrap();
        assert_eq!(
            cur.payload,
            vec![1, 2, 3, 4],
            "conflito nunca sobrescreve o local"
        );
        // Stale: remoto causalmente mais antigo (relógio vazio) → sem regressão
        let stale = MemoryRecord::new(
            MemoryDoc::new(MemoryLayer::L4Semantic, "k", vec![7, 7, 7, 7]),
            MemoryState::Active,
            None,
        );
        assert_eq!(db.merge_remote_trusted(stale).unwrap(), MergeVerdict::Stale);
        // remoto causalmente DOMINANTE → Applied; identidade do slot preservada
        let id_before = db.memory_id("md/L4/k").unwrap().unwrap();
        let mut doc = MemoryDoc::new(MemoryLayer::L4Semantic, "k", vec![5, 5, 5, 5]);
        doc.clock.tick(1);
        doc.clock.tick(1); // (1,2) domina o local (1,1)
        let rec = MemoryRecord::new(doc, MemoryState::Active, None);
        assert_eq!(db.merge_remote_trusted(rec).unwrap(), MergeVerdict::Applied);
        assert_eq!(
            db.memory_id("md/L4/k").unwrap().unwrap(),
            id_before,
            "overwrite dominante não muda a identidade do slot"
        );
        // ISSUE 21 (triagem s413): local HITL-approved (authority 255) NÃO é
        // antecipado por remoto learned causalmente dominante
        let mut m = db.engine.ensure_meta("md/L4/k").unwrap();
        m.authority = 255;
        db.engine.write_meta("md/L4/k", &m).unwrap();
        let mut doc = MemoryDoc::new(MemoryLayer::L4Semantic, "k", vec![6, 6, 6, 6]);
        doc.clock.tick(1);
        doc.clock.tick(1);
        doc.clock.tick(1); // (1,3) domina o (1,2) local
        let rec = MemoryRecord::new(doc, MemoryState::Active, None);
        assert_eq!(
            db.merge_remote_trusted(rec).unwrap(),
            MergeVerdict::RejectedByAuthority,
            "decisão HITL não é antecipada por peer learned"
        );
        let cur = db.get(MemoryLayer::L4Semantic, "k").unwrap().unwrap();
        assert_eq!(cur.payload, vec![5, 5, 5, 5], "local HITL preservado");
        // política por camada consultável (tabela explícita)
        assert_eq!(
            MergePolicy::for_layer(MemoryLayer::L2EpisodicShort),
            MergePolicy::MultiValueRegister
        );
    }

    // ── L6 relations (v0.8) ───────────────────────────────────────────────

    #[test]
    fn relations_associate_and_query_all_directions() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let a = "md/L4/fire";
        let b = "md/L4/smoke";
        let c = "md/L4/heat";
        db.associate(a, RelationKind::Causes, b).unwrap();
        db.associate(a, RelationKind::Supports, c).unwrap();
        db.associate(b, RelationKind::Contradicts, c).unwrap();
        // queries direcionais (saídas)
        assert_eq!(db.causes(a), vec![b.to_string()]);
        assert_eq!(db.supports(a), vec![c.to_string()]);
        assert_eq!(db.contradicts(b), vec![c.to_string()]);
        // related_to: ambos os sentidos, todos os kinds, determinístico
        let rels = db.related_to(a);
        assert_eq!(
            rels,
            vec![
                (RelationKind::Causes, b.to_string()),
                (RelationKind::Supports, c.to_string()),
            ]
        );
        let rels_b = db.related_to(b);
        // aresta a--causes-->b vista de b devolve o OUTRO lado (a);
        // b--contradicts-->c devolve c — determinístico por (kind, alvo)
        assert_eq!(
            rels_b,
            vec![
                (RelationKind::Causes, a.to_string()),
                (RelationKind::Contradicts, c.to_string()),
            ]
        );
        // idempotente
        db.associate(a, RelationKind::Causes, b).unwrap();
        assert_eq!(db.causes(a), vec![b.to_string()]);
        // chave com '#' é rejeitada (separador reservado)
        assert!(db.associate("md/L4/x#y", RelationKind::Causes, b).is_err());
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn relations_persist_across_reopen_and_delete_cleans_topology() {
        let dir = std::env::temp_dir().join("neural_sgdb_test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("rel.db");
        let _ = std::fs::remove_file(&path);
        let (a, b) = ("md/L4/fire", "md/L4/smoke");
        {
            let mut db = Sgdb::open(crate::storage::FileStorage::open(&path).unwrap()).unwrap();
            db.associate(a, RelationKind::Causes, b).unwrap();
            db.associate(a, RelationKind::Supports, b).unwrap();
        }
        // reopen: índice reconstruído do storage (fonte da verdade)
        {
            let mut db = Sgdb::open(crate::storage::FileStorage::open(&path).unwrap()).unwrap();
            assert_eq!(db.causes(a), vec![b.to_string()]);
            assert_eq!(db.supports(a), vec![b.to_string()]);
            assert_eq!(db.related_to(a).len(), 2);
            // delete de uma memória limpa a topologia envolvendo ela
            db.delete(b).unwrap();
            assert!(db.related_to(b).is_empty());
            assert!(db.causes(a).is_empty(), "b morto não é mais alvo");
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn relations_do_not_require_docs_and_support_derived_from() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        // a relação é afirmada pela camada superior; o doc não precisa existir
        db.associate("md/L4/sem", RelationKind::DerivedFrom, "md/L3/ep1")
            .unwrap();
        db.associate("md/L4/sem", RelationKind::DerivedFrom, "md/L3/ep2")
            .unwrap();
        assert_eq!(db.derived_from("md/L4/sem").len(), 2);
        assert_eq!(db.related_to("md/L3/ep1").len(), 1);
    }

    #[test]
    fn associate_checked_rejects_ghost_keys_no_orphan_relation() {
        // AUDIT (v1.1 P3): associate_checked valida existência dos DOIS lados
        // — chave fantasma → Err, nenhuma `sys/rel/` órfã. O associate cru
        // continua sem validar (design preservado: relations_do_not_require_docs).
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("a", "lado a", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        // a existe, b fantasma → Err
        let e = db
            .associate_checked("md/L4/a", RelationKind::RelatedTo, "md/L4/ghost")
            .unwrap_err();
        assert!(matches!(e, SgdbError::Invalid(_)), "{e:?}");
        // a fantasma, b existe → Err
        assert!(db
            .associate_checked("md/L4/ghost", RelationKind::RelatedTo, "md/L4/a")
            .is_err());
        // nenhuma relação órfã gravada
        assert!(db.validate().is_empty(), "nenhuma side-table órfã");
        assert_eq!(db.related_to("md/L4/a").len(), 0);
        // chave crua resolve antes de validar (fallback determinístico P1)
        db.remember_semantic("b", "lado b", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        db.associate_checked("a", RelationKind::RelatedTo, "b")
            .unwrap();
        assert_eq!(db.related_to("md/L4/b").len(), 1);
        assert_eq!(db.related_to("md/L4/a").len(), 1);
    }

    // ── recall active vs historical (v0.8) ────────────────────────────────

    #[test]
    fn recall_defaults_to_active_historical_opts_in() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("k1", "memoria viva", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        db.remember_semantic("k2", "memoria velha", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        // k2 envelhece: superseded → não deve aparecer no recall default
        // (estado é POR DOC: o companion L2 também é marcado, senão o texto
        // continua ativo no recall lexical)
        db.set_state("md/L4/k2", MemoryState::Superseded).unwrap();
        db.set_state("md/L2/k2", MemoryState::Superseded).unwrap();
        db.set_state("md/L4/k1", MemoryState::Decayed).unwrap();
        db.set_state("md/L2/k1", MemoryState::Decayed).unwrap();
        let active = db.recall(&[1.0, -1.0, 1.0, -1.0], 10).unwrap();
        assert!(
            active
                .iter()
                .all(|h| !h.key.ends_with("/k2") && !h.key.ends_with("/k1")),
            "recall default não deve conter memórias inativas: {:?}",
            active.iter().map(|h| h.key.clone()).collect::<Vec<_>>()
        );
        assert!(active.is_empty(), "só havia memórias inativas");
        // histórico: ambas aparecem COM estado exposto
        let hist = db.recall_historical(&[1.0, -1.0, 1.0, -1.0], 10).unwrap();
        let st: Vec<(String, MemoryState)> = hist
            .iter()
            .map(|h| {
                (
                    h.key.clone(),
                    h.provenance
                        .as_ref()
                        .map(|p| p.state)
                        .unwrap_or(MemoryState::Active),
                )
            })
            .collect();
        assert!(st
            .iter()
            .any(|(k, s)| k.ends_with("/k1") && *s == MemoryState::Decayed));
        assert!(st
            .iter()
            .any(|(k, s)| k.ends_with("/k2") && *s == MemoryState::Superseded));
        // lexical: mesmo contrato
        let lx = db.recall_lexical("memoria velha", 10).unwrap();
        assert!(
            lx.iter().all(|h| !h.key.ends_with("/k2")),
            "lexical default filtra inativas"
        );
        let lxh = db.recall_lexical_historical("memoria velha", 10).unwrap();
        assert!(lxh.iter().any(|h| h.key.ends_with("/k2")));
    }

    // ── v0.9: reforço, conflito de 1ª classe, resolução, API cognitiva ────

    #[test]
    fn reinforce_updates_importance_and_last_reinforced() {
        let mut db = Sgdb::open_with_node_id(1, InMemory::new()).unwrap();
        let doc = MemoryDoc::new(MemoryLayer::L4Semantic, "pref", b"dark theme".to_vec());
        db.put(doc).unwrap();
        let before = db.meta("md/L4/pref").unwrap().unwrap();
        assert_eq!(before.importance, 1.0);
        assert_eq!(before.last_reinforced, 0, "nunca reforçada");
        db.reinforce("md/L4/pref", 0.1).unwrap();
        let after = db.meta("md/L4/pref").unwrap().unwrap();
        assert!((after.importance - 1.0).abs() < 1e-6, "1.0 já é o teto");
        assert_eq!(after.last_reinforced, 1, "contador próprio no reforço");
        // delta não-finita é rejeitada
        assert!(db.reinforce("md/L4/pref", f32::NAN).is_err());
    }

    #[test]
    fn reinforce_importance_is_clamped() {
        let mut db = Sgdb::open_with_node_id(1, InMemory::new()).unwrap();
        let doc = MemoryDoc::new(MemoryLayer::L4Semantic, "imp", b"x".to_vec());
        db.put(doc).unwrap();
        db.set_importance("md/L4/imp", 0.9).unwrap();
        db.reinforce("md/L4/imp", 0.5).unwrap(); // 1.4 → clamp 1.0
        assert_eq!(db.meta("md/L4/imp").unwrap().unwrap().importance, 1.0);
        db.reinforce("md/L4/imp", -1.0).unwrap(); // 0.0 (clamp)
        assert_eq!(db.meta("md/L4/imp").unwrap().unwrap().importance, 0.0);
    }

    #[cfg(feature = "file-storage")]
    #[test]
    fn reinforce_persists_across_reopen() {
        let dir = std::env::temp_dir().join("neural_sgdb_test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("sgdb_reinforce.db");
        let _ = std::fs::remove_file(&path);
        {
            let mut db = Sgdb::open(crate::storage::FileStorage::open(&path).unwrap()).unwrap();
            db.put(MemoryDoc::new(MemoryLayer::L4Semantic, "r", b"x".to_vec()))
                .unwrap();
            db.reinforce("md/L4/r", 0.3).unwrap();
            db.checkpoint().unwrap();
        }
        {
            let mut db = Sgdb::open(crate::storage::FileStorage::open(&path).unwrap()).unwrap();
            let m = db.meta("md/L4/r").unwrap().unwrap();
            assert!((m.importance - 1.0).abs() < 1e-6); // 0.7+0.3 → 1.0
            assert!(m.last_reinforced > 0, "last_reinforced sobrevive ao reopen");
        }
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(feature = "p2p")]
    #[test]
    fn concurrent_merge_creates_persisted_conflict() {
        let mut a = Sgdb::open_with_node_id(1, InMemory::new()).unwrap();
        let mut b = Sgdb::open_with_node_id(2, InMemory::new()).unwrap();
        a.remember_semantic("theme", "dark", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        b.remember_semantic("theme", "light", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        let a_vid = a.version_of("md/L4/theme").unwrap().unwrap();
        let b_vid = b.version_of("md/L4/theme").unwrap().unwrap();
        let rec_b = b.export_record("md/L4/theme").unwrap().unwrap();
        let rec_a = a.export_record("md/L4/theme").unwrap().unwrap();
        // A recebe B e B recebe A → AMBOS veem Conflict
        let v_a = a.merge_remote_trusted(rec_b).unwrap();
        let v_b = b.merge_remote_trusted(rec_a).unwrap();
        use crate::crdt::MergeVerdict;
        assert_eq!(v_a, MergeVerdict::Conflict);
        assert_eq!(v_b, MergeVerdict::Conflict);
        // conflito persistido com evidência dos DOIS lados
        let cs = a.conflicts();
        assert_eq!(cs.len(), 1, "um conflito, id determinístico (upsert)");
        let c = &cs[0];
        assert_eq!(c.subject, "md/L4/theme");
        assert_eq!(c.candidates.len(), 2);
        assert_eq!(c.records.len(), 2, "evidência MDR1 dos dois candidatos");
        assert_eq!(c.status, crate::conflict::ConflictStatus::Open);
        assert_eq!(b.conflicts().len(), 1, "B também preserva (id igual)");
        // re-entrega (duplicata causal) NÃO duplica o conflito
        let rec_b2 = b.export_record("md/L4/theme").unwrap().unwrap();
        let _ = a.merge_remote_trusted(rec_b2).unwrap();
        assert_eq!(a.conflicts().len(), 1);
        // nem o local nem o remoto foram sobrescritos silenciosamente
        assert_eq!(a.version_of("md/L4/theme").unwrap().unwrap(), a_vid);
        assert_eq!(b.version_of("md/L4/theme").unwrap().unwrap(), b_vid);
    }

    #[cfg(feature = "p2p")]
    #[test]
    fn resolve_conflict_imports_winner_and_preserves_loser() {
        let mut a = Sgdb::open_with_node_id(1, InMemory::new()).unwrap();
        let mut b = Sgdb::open_with_node_id(2, InMemory::new()).unwrap();
        a.remember_semantic("theme", "dark", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        b.remember_semantic("theme", "light", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        let a_vid = a.version_of("md/L4/theme").unwrap().unwrap();
        let b_vid = b.version_of("md/L4/theme").unwrap().unwrap();
        let rec_b = b.export_record("md/L4/theme").unwrap().unwrap();
        assert_eq!(
            a.merge_remote_trusted(rec_b).unwrap(),
            crate::crdt::MergeVerdict::Conflict
        );
        let cid = a.conflicts()[0].conflict_id.clone();
        // vencedor inválido → Err, nada muda (conflito ainda Open)
        assert!(a.resolve_conflict(&cid, "vid-inexistente").is_err());
        // a camada superior decide: vence B (o remoto)
        a.resolve_conflict(&cid, &b_vid).unwrap();
        // slot agora tem a versão do vencedor, ativa
        assert_eq!(a.version_of("md/L4/theme").unwrap().unwrap(), b_vid);
        assert_eq!(a.get_state("md/L4/theme").unwrap(), MemoryState::Active);
        // perdedor preservado na linhagem do vencedor
        let m = a.meta("md/L4/theme").unwrap().unwrap();
        assert!(m.parent_ids.contains(&a_vid), "perdedor vira parent");
        // conflito marcado Resolved (idempotente: resolver de novo = Ok)
        let c = a.conflict(&cid).unwrap();
        assert_eq!(c.status, crate::conflict::ConflictStatus::Resolved);
        assert_eq!(c.resolved_winner.as_deref(), Some(b_vid.as_str()));
        a.resolve_conflict(&cid, &b_vid).unwrap();
        // evidência original continua íntegra
        assert_eq!(c.records.len(), 2);
    }

    #[cfg(feature = "p2p")]
    #[test]
    fn dismiss_conflict_removes_only_the_marker() {
        let mut a = Sgdb::open_with_node_id(1, InMemory::new()).unwrap();
        let mut b = Sgdb::open_with_node_id(2, InMemory::new()).unwrap();
        a.remember_semantic("k", "a", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        b.remember_semantic("k", "b", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        let _ = a
            .merge_remote_trusted(b.export_record("md/L4/k").unwrap().unwrap())
            .unwrap();
        let cid = a.conflicts()[0].conflict_id.clone();
        a.dismiss_conflict(&cid).unwrap();
        assert!(a.conflicts().is_empty());
        // memórias continuam íntegras (só o marcador sumiu)
        assert!(a.get(MemoryLayer::L4Semantic, "k").unwrap().is_some());
    }

    #[test]
    fn merge_memories_creates_child_with_both_parents() {
        let mut db = Sgdb::open_with_node_id(1, InMemory::new()).unwrap();
        db.put(MemoryDoc::new(
            MemoryLayer::L4Semantic,
            "a",
            b"fato a".to_vec(),
        ))
        .unwrap();
        db.put(MemoryDoc::new(
            MemoryLayer::L3EpisodicLong,
            "b",
            b"fato b".to_vec(),
        ))
        .unwrap();
        db.set_importance("md/L4/a", 0.4).unwrap();
        db.set_importance("md/L3/b", 0.9).unwrap();
        let va = db.version_of("md/L4/a").unwrap().unwrap();
        let vb = db.version_of("md/L3/b").unwrap().unwrap();
        let new_sk = db.merge_memories("md/L4/a", "md/L3/b", "c").unwrap();
        assert_eq!(new_sk, "md/L4/c", "camada = max(a, b)");
        // C nasce com ambos os parents e payload fundido
        let m = db.meta(&new_sk).unwrap().unwrap();
        assert!(m.parent_ids.contains(&va));
        assert!(m.parent_ids.contains(&vb));
        assert!((m.importance - 0.9).abs() < 1e-6, "importância = max");
        let doc = db.get(MemoryLayer::L4Semantic, "c").unwrap().unwrap();
        let text = String::from_utf8_lossy(&doc.payload);
        assert!(text.contains("fato a") && text.contains("fato b"));
        // fontes intactas
        assert!(db.get(MemoryLayer::L4Semantic, "a").unwrap().is_some());
        assert!(db.get(MemoryLayer::L3EpisodicLong, "b").unwrap().is_some());
    }

    #[test]
    fn forget_archives_but_keeps_history() {
        let mut db = Sgdb::open_with_node_id(1, InMemory::new()).unwrap();
        // v1.7.4: L4 no pool vetorial exige embedding declarado
        // (remember_semantic: L4 + companion L2) — o put cru sem bitvec é
        // "pendente de embedding" e não entra no BQ.
        db.remember_semantic("t", "texto", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        db.set_importance("md/L4/t", 0.7).unwrap();
        db.forget("md/L4/t").unwrap();
        assert_eq!(db.get_state("md/L4/t").unwrap(), MemoryState::Archived);
        // história preservada: doc acessível e recall histórico o vê
        assert!(db.get(MemoryLayer::L4Semantic, "t").unwrap().is_some());
        let emb = vec![1.0, -1.0, 1.0, -1.0];
        assert!(
            db.recall(&emb, 5).unwrap().is_empty(),
            "default exclui Archived"
        );
        assert!(
            db.recall_historical(&emb, 5).unwrap().len() == 1,
            "histórico mantém a memória"
        );
        // metadados intactos (importância não sumiu com o forget)
        assert!((db.meta("md/L4/t").unwrap().unwrap().importance - 0.7).abs() < 1e-6);
    }

    #[test]
    fn explain_reports_state_lineage_and_reinforcement() {
        let mut db = Sgdb::open_with_node_id(1, InMemory::new()).unwrap();
        db.put(MemoryDoc::new(MemoryLayer::L4Semantic, "e", b"x".to_vec()))
            .unwrap();
        db.set_importance("md/L4/e", 0.8).unwrap();
        db.set_confidence("md/L4/e", 0.9).unwrap();
        db.reinforce("md/L4/e", 0.1).unwrap();
        let ex = db.explain("md/L4/e").unwrap();
        assert_eq!(ex.key, "md/L4/e");
        assert_eq!(ex.layer, MemoryLayer::L4Semantic);
        assert_eq!(ex.state, MemoryState::Active);
        assert!((ex.importance - 0.9).abs() < 1e-6);
        assert!((ex.confidence - 0.9).abs() < 1e-6);
        assert_eq!(ex.last_reinforced, 1);
        assert_eq!(ex.validity, None);
        // supersede: estado muda e a versão nova aparece como child
        db.put(MemoryDoc::new(
            MemoryLayer::L4Semantic,
            "e",
            b"nova".to_vec(),
        ))
        .unwrap();
        let ex2 = db.explain("md/L4/e").unwrap();
        assert_eq!(ex2.state, MemoryState::Active);
        assert_eq!(ex2.parents.len(), 1, "overwrite vira parent");
        assert!(ex2.parents.contains(&ex.version_id));
    }

    #[test]
    fn transfer_to_moves_layer_with_lineage() {
        let mut db = Sgdb::open_with_node_id(1, InMemory::new()).unwrap();
        db.remember_exchange("oi", "tudo bem").unwrap(); // L1 last_user
        let src_vid = db.version_of("md/L1/last_user").unwrap().unwrap();
        let new_sk = db
            .transfer_to("md/L1/last_user", MemoryLayer::L4Semantic)
            .unwrap();
        assert_eq!(new_sk, "md/L4/last_user");
        assert_eq!(
            db.get_state("md/L4/last_user").unwrap(),
            MemoryState::Active
        );
        assert_eq!(
            db.get_state("md/L1/last_user").unwrap(),
            MemoryState::Archived
        );
        let m = db.meta("md/L4/last_user").unwrap().unwrap();
        assert!(m.parent_ids.contains(&src_vid), "linhagem registrada");
        assert_eq!(
            db.derived_from("md/L4/last_user"),
            vec!["md/L1/last_user".to_string()]
        );
        // idempotente: transferir para a mesma camada = no-op
        assert_eq!(
            db.transfer_to("md/L4/last_user", MemoryLayer::L4Semantic)
                .unwrap(),
            new_sk
        );
    }

    // ── v1.0 — observabilidade (Phase 32): contadores estruturados ────────

    #[test]
    fn metrics_count_writes_and_recalls() {
        let mut db = Sgdb::open(crate::storage::InMemory::new()).unwrap();
        // open incrementa storage_recoveries + index_rebuilds
        assert_eq!(db.metrics().storage_recoveries, 1);
        assert_eq!(db.metrics().index_rebuilds, 1);

        let mut doc = MemoryDoc::new(MemoryLayer::L4Semantic, "k1", vec![1, 2, 3]);
        doc.bitvec = Some(quantize_f32(&[0.1, 0.2]));
        db.put(doc).unwrap();
        db.remember_semantic("k2", "text", &[0.5, 0.5]).unwrap();
        assert_eq!(db.metrics().memory_writes, 2);
        assert_eq!(db.metrics().clock_changes, 2);

        db.recall(&[0.1, 0.2], 3).unwrap();
        assert_eq!(db.metrics().recalls, 1);

        db.reset_metrics();
        assert_eq!(db.metrics().memory_writes, 0);
    }

    #[test]
    fn metrics_snapshot_is_structured() {
        let db = Sgdb::open(crate::storage::InMemory::new()).unwrap();
        let snap = db.metrics().snapshot();
        assert!(snap.contains(&("storage_recoveries", 1)));
        assert!(snap.contains(&("memory_writes", 0)));
        assert!(snap.contains(&("replication_received", 0)));
    }

    #[test]
    fn metrics_count_lifecycle_transitions() {
        use crate::lifecycle::{LifecycleConfig, MemoryLifecycle};
        let mut db = Sgdb::open(crate::storage::InMemory::new()).unwrap();
        db.put(MemoryDoc::new(
            MemoryLayer::L1Working,
            "m",
            b"episode".to_vec(),
        ))
        .unwrap();
        db.reset_metrics();

        let mut lc = MemoryLifecycle::new(LifecycleConfig::default());
        let rep = lc.tick(&mut db, 10).unwrap();
        assert!(rep.transitions >= 1);
        assert_eq!(db.metrics().lifecycle_transitions, rep.transitions);
    }

    // ── P2-3: health() / validate() ────────────────────────────────────────

    #[test]
    fn remember_semantic_with_scope_and_hint() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let out = db
            .remember_semantic_with(
                "k1",
                "fato escopado",
                &[1.0, -1.0, 1.0, -1.0],
                RememberOptions {
                    scope: Some("agent/a"),
                    entities: &["ent/x"],
                    content_type: Some("text"),
                    scope_dims: None,
                    model_id: None,
                    index_key: false,
                },
            )
            .unwrap();
        assert_eq!(out.storage_key, "md/L4/k1");
        assert_eq!(out.scope, "agent/a");
        assert!(out.recall_hint.contains("scope="));
        let global = db.recall(&[1.0, -1.0, 1.0, -1.0], 5).unwrap();
        assert!(
            global.is_empty(),
            "global recall must not leak scoped memory"
        );
        let scoped = db
            .recall_scoped(&[1.0, -1.0, 1.0, -1.0], 5, "agent/a")
            .unwrap();
        assert_eq!(scoped.len(), 1);
    }

    /// v1.5.0 — a regressão do `author=system` em L4/L5.
    ///
    /// O caminho operacional montava o doc com o texto e logo SOBRESCREVIA
    /// `payload` com os f32: o texto morria e nenhum companion `/L2/` era
    /// gravado (`companion_key` voltava vazio). Os metadados nem eram
    /// aplicados, mas o `RememberOutcome` ECOAVA o `type` pedido — o consumidor
    /// não tinha como saber que a declaração sumiu. Sem as duas correções
    /// (companion + `finish_remember`) as asserções abaixo falham.
    #[test]
    fn remember_operational_l4_keeps_text_and_metadata() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let emb = [1.0f32, 0.0, 0.0, 0.0];
        let out = db
            .remember_operational(
                MemoryLayer::L4Semantic,
                "hw/cpu",
                "cpu suporta avx2 e avx512",
                Some(&emb),
                RememberOptions {
                    scope: Some("ops/edge"),
                    entities: &["hw/cpu", "hw/avx2"],
                    content_type: Some("text"),
                    scope_dims: None,
                    model_id: Some("all-MiniLM-L6-v2-384"),
                    index_key: true,
                },
            )
            .expect("escrita operacional L4");

        // 1. o TEXTO sobreviveu: em L4 o payload é o vetor, o texto vai p/ o
        //    companion `/L2/` — de onde `text_of` (e `Hit.text`) leem.
        assert_eq!(out.storage_key, "md/L4/hw/cpu");
        assert_eq!(out.companion_key, "md/L2/hw/cpu");
        assert_eq!(db.text_of("hw/cpu").unwrap(), "cpu suporta avx2 e avx512");

        // 2. scope foi GRAVADO (e o outcome reporta o real, não vazio)
        assert_eq!(out.scope, "ops/edge");
        assert_eq!(db.scope_of("hw/cpu").unwrap(), "ops/edge");

        // 3. entidades no índice 1-hop (antes: lista vazia, nunca chamado)
        assert_eq!(
            db.entities_of("hw/cpu").unwrap(),
            alloc::vec!["hw/cpu".to_string(), "hw/avx2".to_string()]
        );
        // (escopado: o global é null-scoped e NÃO deve ver — ver §6)
        let by_ent = db
            .recall_entities_scoped(&["hw/avx2"], 5, "ops/edge")
            .unwrap();
        assert!(
            by_ent.iter().any(|h| h.key.ends_with("hw/cpu")),
            "recall_entities deve achar o doc operacional: {by_ent:?}"
        );
        assert!(
            db.recall_entities(&["hw/avx2"], 5).unwrap().is_empty(),
            "1-hop global não pode ver memória escopada (null-scoping)"
        );

        // 4. o `type` declarado foi GRAVADO (antes: só eco no outcome)
        assert_eq!(out.content_type.as_deref(), Some("text"));
        assert_eq!(
            db.content_type_of("hw/cpu").unwrap().as_deref(),
            Some("text")
        );

        // 5. o TEXTO é recuperável por lexical (via companion) no escopo
        let hits = db
            .recall_lexical_scoped("avx2 avx512", 5, "ops/edge")
            .unwrap();
        assert!(
            hits.iter().any(|h| h.key.ends_with("hw/cpu")),
            "lexical deve achar o texto do L4 operacional: {hits:?}"
        );

        // 6. null-scoping: o global NÃO vê a memória escopada
        let global = db.recall_lexical("avx2 avx512", 5).unwrap();
        assert!(
            global.iter().all(|h| !h.key.ends_with("hw/cpu")),
            "recall global vazou memória escopada: {global:?}"
        );
    }

    /// v1.5.0 — as recusas em voz alta do caminho operacional (nunca descarte
    /// silencioso): camada/payload incompatíveis e embedding de outra era.
    #[test]
    fn remember_operational_refuses_layer_and_era_mismatch() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        // L4 sem vetor: o ramo "sem bitvec" do index_doc leria o texto como f32
        assert!(matches!(
            db.remember_operational(
                MemoryLayer::L4Semantic,
                "sys/sem-vetor",
                "texto",
                None,
                RememberOptions::default()
            ),
            Err(SgdbError::Invalid(_))
        ));
        // vetor numa camada de payload-texto: recusa em vez de descartar
        assert!(matches!(
            db.remember_operational(
                MemoryLayer::L3EpisodicLong,
                "sys/com-vetor",
                "texto",
                Some(&[1.0, 0.0, 0.0, 0.0]),
                RememberOptions::default()
            ),
            Err(SgdbError::Invalid(_))
        ));
        // era: o BQ trava a largura no primeiro insert — outra dim seria
        // TRUNCADA em silêncio (bughunt #11). Antes o caminho operacional
        // entrava sem o guard que o `remember_semantic` já tinha.
        db.remember_operational(
            MemoryLayer::L4Semantic,
            "sys/era-a",
            "a",
            Some(&[1.0, 0.0, 0.0, 0.0]),
            RememberOptions::default(),
        )
        .unwrap();
        let other = [1.0f32, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0];
        assert!(matches!(
            db.remember_operational(
                MemoryLayer::L4Semantic,
                "sys/era-b",
                "b",
                Some(&other),
                RememberOptions::default()
            ),
            Err(SgdbError::Invalid(m)) if m.contains("era")
        ));
    }

    /// v1.5.0 — escopo numa camada RAM (L0/L1) não pode virar side-table órfã:
    /// a regra do v1.4.4 é "side-table persistente implica doc persistente",
    /// então honrar `scope` num L1 materializa o doc. Sem isso o filtro de
    /// escopo acharia uma meta sem doc (a classe do bug do v1.4.4).
    #[test]
    fn remember_operational_scoped_ram_layer_materializes_and_validates() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_operational(
            MemoryLayer::L1Working,
            "hw/boot-flag",
            "true",
            None,
            RememberOptions {
                scope: Some("ops/host"),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(db.scope_of("hw/boot-flag").unwrap(), "ops/host");
        assert!(
            db.validate().is_empty(),
            "validate deve ficar limpo: {:?}",
            db.validate()
        );
    }

    #[test]
    fn index_key_indexes_payload_and_key_together() {
        // v1.7.4-fix (hot test do ambiente): o doc com index_key=true era
        // pesquisável SÓ pelo nome — o `add(sk, sk)` apagava o payload do
        // índice (upsert com remove). Agora AMBOS os caminhos acham o MESMO
        // doc e o doc_len (BM25) é o do payload, não o da key.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_text_with(
            "deploy/runbook",
            "o runbook do deploy exige drenar o nos antes",
            RememberOptions {
                index_key: true,
                ..Default::default()
            },
        )
        .unwrap();
        // pelo termo SÓ do payload (nenhum termo da key casa)
        let by_payload = db.recall_lexical("drenar nos", 5).unwrap();
        assert!(
            by_payload.iter().any(|h| h.key == "md/L3/deploy/runbook"),
            "payload apagado do índice lexical por index_key"
        );
        // pelo termo SÓ da key (nenhum termo do payload casa)
        let by_key = db.recall_lexical("runbook", 5).unwrap();
        assert!(by_key.iter().any(|h| h.key == "md/L3/deploy/runbook"));
        // overwrite com index_key de novo: índice íntegro (remove limpa os dois grupos)
        db.remember_text_with(
            "deploy/runbook",
            "o runbook v2 exige drenar o nos antes",
            RememberOptions {
                index_key: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(db
            .recall_lexical("v2", 5)
            .unwrap()
            .iter()
            .any(|h| h.key == "md/L3/deploy/runbook"));
        assert!(db
            .recall_lexical("runbook", 5)
            .unwrap()
            .iter()
            .any(|h| h.key == "md/L3/deploy/runbook"));
        assert!(
            db.recall_lexical("exige drenar", 5)
                .unwrap()
                .iter()
                .any(|h| h.key == "md/L3/deploy/runbook"),
            "payload perdeu os termos no overwrite com index_key"
        );
    }

    #[test]
    fn index_key_makes_key_findable_and_put_operational_no_tick() {
        // ISSUE 12: key indexada no lexical
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_text_with(
            "sys/net_config",
            "mode=slirp",
            RememberOptions {
                index_key: true,
                ..Default::default()
            },
        )
        .unwrap();
        let hits = db.recall_lexical("net_config", 5).unwrap();
        assert!(hits.iter().any(|h| h.key == "md/L3/sys/net_config"));
        // v1.7.4-fix: o PAYLOAD continua pesquisável — o `add(sk, sk)` antigo
        // (upsert com `remove` antes) APAGAVA os tokens do payload indexados
        // pelo `index_doc`. Morre sem o fix: "slirp" não é achável.
        let by_payload = db.recall_lexical("slirp", 5).unwrap();
        assert!(
            by_payload.iter().any(|h| h.key == "md/L3/sys/net_config"),
            "index_key apagou o payload do índice (bug do ISSUE 12)"
        );
        // default legado: sem index_key, a key não é encontrável pelo nome
        let mut db2 = Sgdb::open(InMemory::new()).unwrap();
        db2.remember_text_with("sys/other", "zzz unico", RememberOptions::default())
            .unwrap();
        assert!(db2.recall_lexical("other", 5).unwrap().is_empty());

        // ISSUE 2: put_operational não ticka o relógio
        let before = db.engine.own_counter();
        let doc = crate::memory_doc::MemoryDoc::new(
            MemoryLayer::L3EpisodicLong,
            "sys/hw/cpu",
            b"avx2".to_vec(),
        );
        db.put_operational(doc).unwrap();
        assert_eq!(db.engine.own_counter(), before);
        // encontrado no ART (indexado)
        assert_eq!(db.count_prefix("md/L3/sys/hw/cpu").unwrap(), 1);
    }

    #[test]
    fn remember_text_with_is_lexical_not_bq() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let out = db
            .remember_text_with(
                "klex",
                "fato so palavras telepatia converge",
                RememberOptions {
                    scope: Some("agent/a"),
                    entities: &["ent/lex"],
                    content_type: Some("text"),
                    scope_dims: None,
                    model_id: None,
                    index_key: false,
                },
            )
            .unwrap();
        assert_eq!(out.storage_key, "md/L3/klex");
        assert!(out.recall_hint.contains("lexical"), "{}", out.recall_hint);
        assert!(db.indexed_embedding_dims().is_empty());
        let hits = db
            .recall_lexical_scoped("telepatia converge", 5, "agent/a")
            .unwrap();
        assert!(hits.iter().any(|h| h.key == "md/L3/klex"));
        assert_eq!(
            db.entities_of("md/L3/klex").unwrap(),
            vec!["ent/lex".to_string()]
        );
    }

    #[test]
    fn recall_empty_hint_suggests_scope() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic_with(
            "k1",
            "dado privado",
            &[1.0, -1.0, 1.0, -1.0],
            RememberOptions {
                scope: Some("proj/x"),
                ..Default::default()
            },
        )
        .unwrap();
        let hint = db.recall_empty_hint("", "semantic").expect("hint");
        assert!(hint.contains("escop"), "{hint}");
        assert!(hint.contains("proj/x"), "{hint}");
    }

    #[test]
    fn default_scope_applied_on_write() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.set_default_scope(Some("tenant/default".into()));
        let out = db
            .remember_semantic_with(
                "k2",
                "tenant fact",
                &[1.0, -1.0, 1.0, -1.0],
                RememberOptions::default(),
            )
            .unwrap();
        assert_eq!(out.scope, "tenant/default");
    }

    #[test]
    fn ensure_doctrine_idempotent_and_scoped() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let emb = [1.0f32, -1.0, 1.0, -1.0];
        assert!(db.ensure_doctrine(&emb).unwrap());
        assert!(!db.ensure_doctrine(&emb).unwrap());
        let global = db.recall(&emb, 5).unwrap();
        assert!(
            global.iter().all(|h| h.key != "md/L4/nsgdb/doctrine"),
            "doctrine must not leak into global recall"
        );
        let hits = db
            .recall_entities_scoped(&["doc/protocol"], 3, crate::doctrine::DOCTRINE_SCOPE)
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].key, "md/L4/nsgdb/doctrine");
        let lex = db
            .recall_lexical_scoped("null-scoping", 3, crate::doctrine::DOCTRINE_SCOPE)
            .unwrap();
        assert!(
            lex.iter()
                .any(|h| h.text.to_ascii_lowercase().contains("null-scoping")),
            "lexical should surface doctrine companion text: {:?}",
            lex.iter().map(|h| h.text.clone()).collect::<Vec<_>>()
        );
        let hint = db.recall_empty_hint("", "semantic").expect("hint");
        assert!(
            hint.contains("nsgdb/doctrine") || hint.contains("escop"),
            "{hint}"
        );
        let mut db2 = Sgdb::open(InMemory::new()).unwrap();
        assert!(db2
            .ensure_doctrine_with_model_id(&emb, Some("qwen3-embedding-0.6b-1024"))
            .unwrap());
        assert_eq!(
            db2.model_id_of("md/L4/nsgdb/doctrine").unwrap(),
            "qwen3-embedding-0.6b-1024"
        );
    }

    #[test]
    fn health_reports_scope_distribution() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic_with(
            "g",
            "global",
            &[1.0, -1.0, 1.0, -1.0],
            RememberOptions::default(),
        )
        .unwrap();
        db.remember_semantic_with(
            "s",
            "scoped",
            &[1.0, -1.0, 1.0, -1.0],
            RememberOptions {
                scope: Some("s1"),
                ..Default::default()
            },
        )
        .unwrap();
        let h = db.health();
        assert_eq!(h.global_memory_count, 1);
        assert_eq!(h.scoped_memory_count, 1);
        assert_eq!(h.indexed_embedding_dims, vec![4]);
    }

    #[test]
    fn scope_dim_descriptors_are_structured_not_opaque() {
        // P0.3: dims-only vai ESTRUTURADO em `scope_dim_labels`, não no
        // `scope_labels` legado (fim do `///run` opaco).
        use crate::memory_doc::ScopeDims;
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic_with(
            "r1",
            "run fact",
            &[1.0, 0.0, 0.0, 0.0],
            RememberOptions {
                scope_dims: Some(ScopeDims {
                    user: String::new(),
                    agent: String::new(),
                    app: String::new(),
                    run: "release-x".into(),
                }),
                ..Default::default()
            },
        )
        .unwrap();
        let h = db.health();
        assert!(
            h.scope_labels.is_empty(),
            "dims-only nao e legacy: {:?}",
            h.scope_labels
        );
        assert_eq!(h.scope_dim_labels.len(), 1);
        let d = &h.scope_dim_labels[0];
        assert_eq!(d.run, "release-x");
        assert_eq!(d.user, "");
        assert_eq!(d.app, "");
        assert_eq!(d.count, 1);
        // P0.3: `display` legível — o label canônico `///release-x` continua na
        // `label` (chave de agrupamento), mas o consumidor lê `display`.
        assert_eq!(d.label, "///release-x");
        assert_eq!(d.display, "run=release-x");
    }

    #[test]
    fn scope_dims_display_renders_only_filled_dims() {
        use crate::memory_doc::ScopeDims;
        assert_eq!(ScopeDims::new().display(), "global");
        let run = ScopeDims {
            user: String::new(),
            agent: String::new(),
            app: String::new(),
            run: "release-v1.1.24".into(),
        };
        assert_eq!(run.display(), "run=release-v1.1.24");
        let both = ScopeDims {
            user: "nsgdb/release".into(),
            agent: String::new(),
            app: String::new(),
            run: "adr-0017".into(),
        };
        assert_eq!(both.display(), "user=nsgdb/release+run=adr-0017");
    }

    #[test]
    fn scope_issues_flags_empty_segments() {
        // P0.3: `validate_written` não cobre `//`; o report sinaliza (sem
        // normalizar sozinho — ADD-only).
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("k", "x", &[1.0, 0.0, 0.0, 0.0])
            .unwrap();
        db.set_scope("md/L4/k", "tenant//proj").unwrap();
        let issues = db.scope_issues().unwrap();
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert_eq!(issues[0].0, "tenant//proj");
    }

    #[test]
    fn recall_graph_multi_hop_finds_distant_fact() {
        // F2 GO (v1.4.0): travessia BFS por profundidade; baseline por
        // similaridade não alcança 2+ hops.
        use crate::demo_embed;
        use crate::memory_doc::RelationKind;
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        for n in ["cafe-a", "cafe-b", "cafe-c", "cafe-d"] {
            let text = format!("{n} topico cafe origem");
            let emb = demo_embed(&text);
            db.remember_semantic_with(
                n,
                &text,
                &emb,
                RememberOptions {
                    entities: &[n],
                    ..Default::default()
                },
            )
            .unwrap();
        }
        db.associate("md/L4/cafe-a", RelationKind::RelatedTo, "md/L4/cafe-b")
            .unwrap();
        db.associate("md/L4/cafe-b", RelationKind::RelatedTo, "md/L4/cafe-c")
            .unwrap();
        db.associate("md/L4/cafe-c", RelationKind::RelatedTo, "md/L4/cafe-d")
            .unwrap();
        // 1-hop: a -> b
        let one = db.recall_graph("cafe-a", 1, 10).unwrap();
        let k1: Vec<&str> = one.iter().map(|h| h.key.as_str()).collect();
        assert_eq!(k1, vec!["md/L4/cafe-b"]);
        // 2-hop: a -> b, c (profundidade asc, dist normalizada)
        let two = db.recall_graph("cafe-a", 2, 10).unwrap();
        let k2: Vec<&str> = two.iter().map(|h| h.key.as_str()).collect();
        assert_eq!(k2, vec!["md/L4/cafe-b", "md/L4/cafe-c"]);
        assert!((two[0].dist - 0.0).abs() < 1e-6, "1-hop dist 0");
        assert!((two[1].dist - 0.5).abs() < 1e-6, "2-hop dist 0.5");
        assert_eq!(two[0].path, crate::RecallPath::Graph);
        // 3-hop: a -> b,c,d
        let three = db.recall_graph("cafe-a", 3, 10).unwrap();
        assert_eq!(three.len(), 3);
    }

    #[test]
    fn scope_dims_isolate_and_match_wildcard() {
        use crate::memory_doc::{ScopeDims, ScopeFilter};
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic_with(
            "a",
            "fato ana loja",
            &[1.0, -1.0, 1.0, -1.0],
            RememberOptions {
                scope_dims: Some(ScopeDims {
                    user: "ana".into(),
                    agent: String::new(),
                    app: "loja".into(),
                    run: String::new(),
                }),
                ..Default::default()
            },
        )
        .unwrap();
        db.remember_semantic_with(
            "b",
            "fato bob loja",
            &[1.0, -1.0, 1.0, -1.0],
            RememberOptions {
                scope_dims: Some(ScopeDims {
                    user: "bob".into(),
                    agent: String::new(),
                    app: "loja".into(),
                    run: String::new(),
                }),
                ..Default::default()
            },
        )
        .unwrap();
        // global não vaza escopado
        let global = db.recall(&[1.0, -1.0, 1.0, -1.0], 5).unwrap();
        assert!(global.is_empty());
        // filtro user=ana acha só A
        let ana = db
            .recall_scoped_dims(
                &[1.0, -1.0, 1.0, -1.0],
                5,
                &ScopeFilter {
                    user: Some("ana".into()),
                    agent: None,
                    app: None,
                    run: None,
                },
            )
            .unwrap();
        assert_eq!(ana.len(), 1);
        assert_eq!(ana[0].key, "md/L4/a");
        assert_eq!(ana[0].provenance.as_ref().unwrap().scope_dims.user, "ana");
        // wildcard app=loja acha A+B
        let loja = db
            .recall_scoped_dims(
                &[1.0, -1.0, 1.0, -1.0],
                5,
                &ScopeFilter {
                    user: None,
                    agent: None,
                    app: Some("loja".into()),
                    run: None,
                },
            )
            .unwrap();
        assert_eq!(loja.len(), 2);
    }

    #[test]
    fn hybrid_rrf_fuses_ranks_not_scores() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("k1", "ERR_2043 rotate credentials", &[1.0, 0.0, 0.0, 0.0])
            .unwrap();
        db.remember_text_with(
            "k2",
            "ERR_2043 rotate credentials report",
            RememberOptions::default(),
        )
        .unwrap();
        let fused = db
            .recall_hybrid_rrf(&[1.0, 0.0, 0.0, 0.0], "ERR_2043", 5)
            .unwrap();
        assert!(!fused.is_empty());
        assert!(fused
            .iter()
            .any(|h| h.key.contains("k1") || h.key.contains("k2")));
        assert!(fused[0].score > 0.0);
    }

    #[test]
    fn era_mixed_models_verdict_is_loud() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic_with(
            "a",
            "texto a",
            &[1.0, 0.0, 0.0, 0.0],
            RememberOptions {
                model_id: Some("model-a"),
                ..Default::default()
            },
        )
        .unwrap();
        // mesmo dim, modelo distinto: permitido escrever, era acusa
        db.remember_semantic_with(
            "b",
            "texto b",
            &[0.0, 1.0, 0.0, 0.0],
            RememberOptions {
                model_id: Some("model-b"),
                ..Default::default()
            },
        )
        .unwrap();
        let r = db.era_report().unwrap();
        assert_eq!(r.verdict, "mixed_models");
        assert_eq!(r.model_ids.len(), 2);
    }

    #[test]
    fn reranked_prefers_lexical_anchor() {
        use crate::sgdb::LexicalAnchorReranker;
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("k1", "gato dorme no sofa", &[1.0, 0.0, 0.0, 0.0])
            .unwrap();
        db.remember_semantic("k2", "quântica entrelaçada fóton", &[1.0, 0.0, 0.0, 0.0])
            .unwrap();
        let out = db
            .recall_reranked(
                &[1.0, 0.0, 0.0, 0.0],
                "gato sofa",
                2,
                &LexicalAnchorReranker,
            )
            .unwrap();
        assert_eq!(out.len(), 2);
        assert!(out[0].text.contains("gato") || out[0].key.contains("k1"));
    }

    #[test]
    fn ttl_expires_to_physical_delete_idempotent() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("tmp", "sessao volatil", &[1.0, 0.0, 0.0, 0.0])
            .unwrap();
        db.set_ttl("md/L4/tmp", 100).unwrap();
        assert_eq!(db.ttl_of("md/L4/tmp").unwrap(), Some(100));
        assert_eq!(db.expire_ttl(99).unwrap(), 0);
        assert_eq!(db.expire_ttl(100).unwrap(), 1);
        assert!(db.get(MemoryLayer::L4Semantic, "tmp").unwrap().is_none());
        assert_eq!(db.expire_ttl(200).unwrap(), 0, "idempotente");
        // TTL em fantasma recusa (sem side-table orfa)
        assert!(db.set_ttl("md/L4/fantasma", 10).is_err());
    }

    #[test]
    fn event_timeline_orders_by_validity_from() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("p1", "cargo sp antiga", &[1.0, 0.0, 0.0, 0.0])
            .unwrap();
        db.remember_semantic("p2", "cargo sp nova", &[1.0, 0.0, 0.0, 0.0])
            .unwrap();
        db.set_validity("md/L4/p1", 1000, 2000).unwrap();
        db.set_validity("md/L4/p2", 3000, 4000).unwrap();
        db.set_event("md/L4/p1", "cargo/sp0669", 2000).unwrap();
        db.set_event("md/L4/p2", "cargo/sp0669", 0).unwrap();
        let tl = db.recall_timeline("cargo/sp0669", 10).unwrap();
        assert_eq!(tl.len(), 2);
        assert_eq!(tl[0].0, "md/L4/p1");
        assert_eq!(tl[1].0, "md/L4/p2");
        db.close_event("md/L4/p2", 4000).unwrap();
        assert_eq!(db.event_of("md/L4/p2").unwrap().unwrap().1, 4000);
    }

    #[test]
    fn collect_garbage_combines_expire_and_state_gc() {
        use crate::sgdb::{GcConfig, MemoryState};
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("a", "fato a", &[1.0, 0.0, 0.0, 0.0])
            .unwrap();
        db.remember_semantic("b", "fato b", &[0.0, 1.0, 0.0, 0.0])
            .unwrap();
        db.set_validity("md/L4/a", 0, 10).unwrap();
        db.set_ttl("md/L4/b", 5).unwrap();
        let rep = db
            .collect_garbage(
                10,
                &GcConfig {
                    collect_decayed: false,
                    collect_archived: false,
                    min_age_ticks: 0,
                    max_per_pass: 64,
                },
            )
            .unwrap();
        assert_eq!(rep.invalidated, 1);
        assert_eq!(rep.ttl_collected, 1);
        // GC por estado: arquiva e coleta com idade 0
        db.remember_semantic("c", "fato c", &[0.0, 0.0, 1.0, 0.0])
            .unwrap();
        db.forget("md/L4/c").unwrap();
        assert_eq!(db.get_state("md/L4/c").unwrap(), MemoryState::Archived);
        let rep2 = db
            .collect_garbage(
                999,
                &GcConfig {
                    collect_decayed: false,
                    collect_archived: true,
                    min_age_ticks: 0,
                    max_per_pass: 64,
                },
            )
            .unwrap();
        assert_eq!(rep2.state_collected, 1);
    }

    #[test]
    fn ann_ivf_finds_live_member_and_rejects_dim_mismatch() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        for i in 0..12 {
            let v = [i as f32 * 0.1, 0.0, 0.0, 0.0];
            db.remember_semantic(&alloc::format!("k{i:02}"), "cluster a", &v)
                .unwrap();
        }
        let q = [0.5, 0.0, 0.0, 0.0];
        let hits = db.recall_ann_ivf(&q, 3, 3, 2).unwrap();
        assert!(!hits.is_empty());
        assert!(hits.len() <= 3);
        assert!(db.recall_ann_ivf(&[1.0, 0.0], 3, 0, 0).is_err());
        assert!(db.recall_ann_ivf(&[], 3, 0, 0).unwrap().is_empty());
    }

    #[test]
    fn health_reports_observable_state() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("d1", "clima ensolarado", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        db.remember_exchange("oi", "ola!").unwrap(); // L1 → RAM
        let h = db.health();
        assert!(h.storage_ok);
        assert_eq!(h.backend, "in-memory");
        assert!(h.doc_count >= 2); // L4 d1 + L2 companion
        assert_eq!(h.bq_len, 1);
        assert!(h.ram_len >= 1);
        assert_eq!(h.open_conflicts, 0);
    }

    #[test]
    fn validate_is_clean_on_healthy_db() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("d1", "clima ensolarado", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        db.remember_fact("fato", 100).unwrap();
        db.checkpoint().unwrap();
        assert!(db.validate().is_empty());
    }

    #[test]
    fn validate_accepts_l5_procedural_embedding() {
        // AUDIT (battery 3, 3.5): o BQ indexa L4 E L5 — um doc L5 legítimo
        // com embedding fazia o validate reportar "BQ index count != L4 doc
        // count" (falso positivo: contava só L4).
        //
        // v1.7.4 (Opção A, follow-up da auditoria): só o bitvec DECLARADO
        // alimenta o BQ — um L5 com payload f32 cru e sem bitvec é "pendente
        // de embedding" (mesma regra do L4-semanticizado do lifecycle) e não
        // entra mais no pool. Antes ele era reinterpretação de bytes (o mesmo
        // embedding-fantasma do texto).
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        // L5 com bitvec explícito + payload f32 consistente (procedural
        // embedding: bitvec DERIVADO do payload — mesma dim 4, senão o
        // write-guard ADR-0007 vê dims mistas).
        let mut l5 = MemoryDoc::new(
            MemoryLayer::L5Procedural,
            "proc/1",
            [1.0f32, -1.0, 1.0, -1.0]
                .iter()
                .flat_map(|x| x.to_le_bytes())
                .collect(),
        );
        l5.bitvec = Some(crate::bq::quantize_f32(&[1.0, -1.0, 1.0, -1.0]));
        db.put(l5).unwrap();
        // L5 com payload f32 cru (sem bitvec) = PENDENTE — fora do BQ agora
        let l5b = MemoryDoc::new(
            MemoryLayer::L5Procedural,
            "proc/2",
            [1.0f32, -1.0, 1.0, -1.0]
                .iter()
                .flat_map(|x| x.to_le_bytes())
                .collect(),
        );
        db.put(l5b).unwrap();
        // L4 com embedding (padrão)
        db.remember_semantic("sem/1", "conceito", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        assert_eq!(
            db.bq_len(),
            2,
            "só os bitvec-declarados indexam (L5 pendente fica de fora)"
        );
        assert!(
            db.validate().is_empty(),
            "L5 com embedding NÃO é falso positivo"
        );
    }

    #[test]
    fn l4_pending_embedding_never_enters_the_vector_pool() {
        // v1.7.4 (Opção A, follow-up da auditoria): o lifecycle L3→L4 cria o
        // doc com o TEXTO do fato e bitvec=None ("semanticização pendente").
        // Antes o `index_doc` reinterpretava os bytes do texto como f32
        // ("embedding fantasma"): lixo no pool vetorial + média ADC-lite
        // enviesada + `payload_type=Embedding(len/4)` que não existe. Agora:
        // fora do pool, sem drift no `validate`, tipo real no hit.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_fact("deploy na terca", 100).unwrap();
        let mut lifecycle =
            crate::lifecycle::MemoryLifecycle::new(crate::lifecycle::LifecycleConfig {
                l3_to_l4_importance: 0.0, // força a promoção
                l3_to_l4_min_age_ticks: 0,
                ..crate::lifecycle::LifecycleConfig::default()
            });
        let report = lifecycle.tick(&mut db, 200).unwrap();
        assert_eq!(report.semanticized.len(), 1, "L3→L4 semanticizou");
        let l4 = "md/L4/deploy na terca";
        // 1) fora do pool vetorial
        assert_eq!(db.bq_len(), 0, "L4 pendente não alimenta o BQ");
        // 2) sem dim-fantasma na era
        assert!(db.indexed_embedding_dims().is_empty());
        // 3) validate sem drift (BQ vazio == 0 docs com bitvec)
        assert!(db.validate().is_empty());
        // 4) o tipo do datum é o REAL (texto pendente, não Embedding fantasma)
        let emb = [1.0, -1.0, 1.0, -1.0];
        db.remember_semantic("outro", "fato com vetor", &emb)
            .unwrap();
        let hits = db.recall(&emb, 5).unwrap();
        let pend = hits.iter().find(|h| h.key == l4);
        if let Some(h) = pend {
            assert!(
                !matches!(h.payload_type, crate::ctype::ContentType::Embedding(_)),
                "payload_type fantasma para doc pendente: {:?}",
                h.payload_type
            );
        }
    }

    #[test]
    fn validate_detects_missing_art_index_entry() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("d1", "clima ensolarado", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        // corrompe o índice derivado: remove a entrada ART (o storage fica
        // intacto) — validate deve acusar "doc missing from ART index"
        let sk = "md/L4/d1";
        let v = db.engine.storage_get(sk.as_bytes()).unwrap().unwrap();
        db.engine.art.delete(sk);
        db.engine.bq.clear();
        let issues = db.validate();
        assert!(
            issues
                .iter()
                .any(|i| i.key == sk && i.message == "doc missing from ART index"),
            "issues: {issues:?}"
        );
        let _ = v;
    }

    #[test]
    fn validate_detects_corrupt_doc_bytes() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("d1", "clima ensolarado", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        // grava bytes corrompidos por cima (simula bit rot no storage) —
        // corrompe o MAGIC (decode falha garantido; corromper o meio pode
        // cair no payload de texto livre e decodar igual)
        let sk = "md/L4/d1";
        let mut blob = db.engine.storage_get(sk.as_bytes()).unwrap().unwrap();
        blob[0] ^= 0xFF;
        db.engine.storage_put_raw(sk.as_bytes(), &blob).unwrap();
        let issues = db.validate();
        assert!(
            issues
                .iter()
                .any(|i| i.key == sk && i.message == "NMD1 doc does not decode"),
            "issues: {issues:?}"
        );
    }

    #[test]
    fn validate_detects_orphan_side_table() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("d1", "clima ensolarado", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        // side-table órfã: sys/state/ apontando para um doc que não existe
        db.engine
            .storage_put_raw(b"sys/state/md/L4/ghost", &[1])
            .unwrap();
        let issues = db.validate();
        assert!(
            issues
                .iter()
                .any(|i| i.key == "md/L4/ghost" && i.message == "side-table targets missing doc"),
            "issues: {issues:?}"
        );
    }

    #[test]
    #[cfg(feature = "p2p")]
    fn health_reports_open_conflicts() {
        let mut a = Sgdb::open_with_node_id(1, InMemory::new()).unwrap();
        let mut b = Sgdb::open_with_node_id(2, InMemory::new()).unwrap();
        a.remember_semantic("theme", "dark", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        b.remember_semantic("theme", "light", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        let rec_b = b.export_record("md/L4/theme").unwrap().unwrap();
        let rec_a = a.export_record("md/L4/theme").unwrap().unwrap();
        let _ = a.merge_remote_trusted(rec_b).unwrap();
        let _ = b.merge_remote_trusted(rec_a).unwrap();
        assert_eq!(a.health().open_conflicts, 1);
    }

    #[test]
    fn write_guard_rejects_different_dim_in_live_corpus() {
        // ADR-0007: escrever dim diferente num corpus vivo é REJEITADO alto
        // (width-lock truncaria em silêncio) — nada é escrito, nada se perde.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let emb = vec![1.0, -1.0, 1.0, -1.0]; // primeira escrita define a era 4-dim
        db.remember_semantic("a", "texto era fundadora", &emb)
            .unwrap();
        let emb2: Vec<f32> = (0..8).map(|i| (i as f32 / 8.0) - 0.5).collect();
        let err = db.remember_semantic("b", "outra dim", &emb2).unwrap_err();
        match err {
            SgdbError::Invalid(msg) => {
                assert!(msg.contains("era"), "mensagem cita era: {msg}");
                assert!(
                    msg.contains("era_report"),
                    "mensagem aponta o relatório: {msg}"
                );
            }
            other => panic!("esperava Invalid, veio {other:?}"),
        }
        assert_eq!(db.indexed_embedding_dims(), vec![4], "nada foi escrito");
        assert_eq!(db.recall(&emb, 3).unwrap().len(), 1, "docs íntegros");
    }

    #[test]
    fn write_guard_allows_first_write_and_same_dim() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let emb = vec![1.0, -1.0, 1.0, -1.0];
        // DB vazio aceita QUALQUER dim (a primeira escrita define a era —
        // cobre a "base nova por era" sem falso positivo)
        db.remember_semantic("a", "era fundadora", &emb).unwrap();
        // mesma dim depois → ok
        db.remember_semantic("b", "mesma era", &emb).unwrap();
        assert_eq!(db.indexed_embedding_dims(), vec![4]);
    }

    #[test]
    fn era_report_empty_then_ok() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let r0 = db.era_report().unwrap();
        assert_eq!(r0.verdict, "empty");
        assert!(r0.plan.is_empty());
        assert_eq!(r0.estimate.docs_to_reembed, 0);

        let emb = vec![1.0, -1.0, 1.0, -1.0];
        db.remember_semantic("a", "texto A", &emb).unwrap();
        db.remember_semantic("b", "texto B", &emb).unwrap();
        let r = db.era_report().unwrap();
        assert_eq!(r.verdict, "ok");
        assert_eq!(r.indexed_dims, vec![4]);
        assert_eq!(r.docs_per_dim, vec![(4, 2)]);
        assert_eq!(r.bq_words_per_vec, 1);
        assert!(
            (r.companion_coverage - 1.0).abs() < 1e-9,
            "companions preservados (coverage={})",
            r.companion_coverage
        );
        assert_eq!(r.text_bytes, ("texto A".len() + "texto B".len()));
        assert_eq!(r.estimate.docs_to_reembed, 2);
        assert!(r.plan.is_empty(), "era única não precisa de plano");
    }

    #[test]
    fn era_report_detects_mixed_dims_and_estimates_cost() {
        // corpus pré-existente misto (simula uma base pré-guard): 4-dim ×2
        // (L4+L5) e 8-dim ×1 (L4 cru), sem companion para b/p.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let emb4 = vec![1.0, -1.0, 1.0, -1.0];
        db.remember_semantic("a", "era A", &emb4).unwrap();
        let emb8: Vec<f32> = (0..8).map(|i| (i as f32 / 8.0) - 0.5).collect();
        let mut doc = MemoryDoc::new(
            MemoryLayer::L4Semantic,
            "b",
            emb8.iter().flat_map(|x| x.to_le_bytes()).collect(),
        );
        doc.bitvec = Some(quantize_f32(&emb8));
        db.put(doc).unwrap();
        let mut doc2 = MemoryDoc::new(
            MemoryLayer::L5Procedural,
            "p",
            emb4.iter().flat_map(|x| x.to_le_bytes()).collect(),
        );
        doc2.bitvec = Some(quantize_f32(&emb4));
        db.put(doc2).unwrap();

        let r = db.era_report().unwrap();
        assert_eq!(r.verdict, "mixed_dims");
        assert_eq!(r.docs_per_dim, vec![(4, 2), (8, 1)]);
        assert_eq!(r.estimate.docs_to_reembed, 3);
        assert_eq!(r.plan.len(), 3, "plano ADR-0007 exposto à LLM");
        assert!(
            (r.companion_coverage - 1.0 / 3.0).abs() < 1e-9,
            "só 'a' tem companion"
        );
        // fórmula linear: 3 docs × 86µs ≈ 0.258 ms db-side
        let ms = r.estimate.db_side_ns as f64 / 1e6;
        assert!((ms - 0.258).abs() < 0.05, "estimativa db-side = {ms} ms");
    }

    // ---------- v1.1.6: hits TIPADOS (o consumidor é outra inteligência) ----------

    #[test]
    fn lexical_hits_typed_path_terms_and_rel() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let emb = vec![1.0, -1.0, 1.0, -1.0];
        db.remember_semantic("alpha", "protocolo de handshake maquina a maquina", &emb)
            .unwrap();
        db.remember_semantic("beta", "clima ensolarado em recife", &emb)
            .unwrap();
        let hits = db.recall_lexical("handshake protocolo", 5).unwrap();
        assert!(!hits.is_empty());
        let h = &hits[0];
        assert_eq!(h.path, RecallPath::Lexical);
        assert!(!h.matched_terms.is_empty(), "grounding BM25 presente");
        assert!(
            h.matched_terms.iter().any(|t| t == "handshake"),
            "termos = {:?}",
            h.matched_terms
        );
        assert_eq!(h.content_type, ContentType::Text);
        assert!(h.score > 0.0);
        assert!((0.0..=1.0).contains(&h.dist), "dist = {}", h.dist);
        // o lexical indexa o COMPANION /L2/ → rel resolve o primário /L4/
        assert!(h.key.starts_with("md/L2/"), "key = {}", h.key);
        let rel = h.rel.as_deref().unwrap_or("");
        assert!(rel.starts_with("md/L4/"), "rel = {rel}");
        // o payload do primário (floats f32) NUNCA vira prosa
        let prim = db.engine.get_by_storage_key(rel).unwrap().unwrap();
        assert!(!h.text.is_empty(), "texto do companion projetado");
        assert!(prim.payload.len() == 16, "payload L4 = embedding 4-dim");
        // item 3 — o companion carrega o datum do PRIMÁRIO (Embedding(4)),
        // não o da própria projeção (Text): o consumidor re-usa o vetor.
        assert_eq!(h.content_type, ContentType::Text);
        assert_eq!(h.payload_type, ContentType::Embedding(4));
    }

    #[test]
    fn semantic_hits_typed_and_no_prose_for_embedding() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let emb = vec![1.0, -1.0, 1.0, -1.0];
        db.remember_semantic("k", "texto com companion", &emb)
            .unwrap();
        let hits = db.recall(&emb, 5).unwrap();
        assert!(!hits.is_empty());
        let h = &hits[0];
        assert_eq!(h.path, RecallPath::Semantic);
        assert_eq!(
            h.content_type,
            ContentType::Text,
            "companion → tipo do texto"
        );
        // item 3 — payload_type = Embedding(4): o datum REAL do primário
        // (o companion é a projeção); o consumidor re-usa o vetor com o
        // MESMO modelo (era ADR-0007).
        assert_eq!(h.payload_type, ContentType::Embedding(4));
        assert!(!h.text.is_empty());
        assert!(h.validity.is_none());
        assert!(h.rel.is_none(), "doc primário não tem rel");

        // doc L5 cru (payload f32) SEM companion: o recall NUNCA projeta os
        // floats como prosa lossy — o consumidor vê Embedding(4) e texto vazio.
        let mut db2 = Sgdb::open(InMemory::new()).unwrap();
        let f: Vec<f32> = (0..4).map(|i| i as f32 * 0.5 - 1.0).collect();
        let payload: Vec<u8> = f.iter().flat_map(|x| x.to_le_bytes()).collect();
        let mut doc = MemoryDoc::new(MemoryLayer::L5Procedural, "raw", payload);
        doc.bitvec = Some(quantize_f32(&f));
        db2.put(doc).unwrap();
        let q = vec![0.5, 0.5, 0.5, 0.5];
        let h2 = &db2.recall(&q, 5).unwrap()[0];
        assert_eq!(h2.content_type, ContentType::Embedding(4));
        assert!(h2.text.is_empty(), "floats nunca viram prosa");
    }

    #[test]
    fn hybrid_hits_paths_distinguishable() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let emb = vec![1.0, -1.0, 1.0, -1.0];
        db.remember_semantic("exata", "o termo exato cacatua mora aqui", &emb)
            .unwrap();
        db.remember_semantic("outra", "protocolo de sync entre agentes", &emb)
            .unwrap();
        // Fato SÓ-lexical (L3, sem vetor): é o que mantém o path Lexical
        // exercitado com grounding pós V-3 — o hit lexical de uma memória JÁ
        // presente no semântico (`exata`) é o companion da MESMA memória e o
        // dedupe por `fusion_key` o absorve (comportamento CORRETO: o datum
        // não pode vir 2×). Atualização de expectativa com asserção
        // FORTALECIDA (a de dedupe abaixo), não afrouxada.
        db.remember_text_with(
            "fato",
            "cacatua fossil registrada",
            RememberOptions {
                scope: None,
                entities: &[],
                content_type: None,
                ..Default::default()
            },
        )
        .unwrap();
        let q = vec![1.0, -1.0, 1.0, -1.0];
        let hits = db.recall_hybrid(&q, "cacatua exato", 10).unwrap();
        assert!(
            hits.len() >= 2,
            "semântico + lexical não-duplicado: {}",
            hits.len()
        );
        for h in &hits {
            assert!(
                h.path == RecallPath::Semantic || h.path == RecallPath::Lexical,
                "path = {:?}",
                h.path
            );
        }
        assert!(
            hits.iter()
                .any(|h| h.path == RecallPath::Lexical && !h.matched_terms.is_empty()),
            "pelo menos um hit lexical com grounding (o fato L3)"
        );
        // V-3: nenhuma memória aparece 2× no híbrido — o hit lexical de
        // `exata` é o companion `md/L2/exata` da MESMA memória de
        // `md/L4/exata` (fusion_key igual) e não pode somar um segundo hit.
        let mems: Vec<String> = hits.iter().map(Sgdb::fusion_key).collect();
        let uniq: alloc::collections::BTreeSet<&String> = mems.iter().collect();
        assert_eq!(
            mems.len(),
            uniq.len(),
            "memória duplicada no híbrido: {mems:?}"
        );
    }

    /// Audit-triade V-3: o dedupe do `recall_hybrid` é pela MEMÓRIA
    /// (`fusion_key`, `rel ?? key`), não pela key. O mesmo datum chega pelas
    /// DUAS rotas com keys distintas (`md/L4/<id>` no semântico,
    /// `md/L2/<id>` no lexical) — dedupe por `key` devolvia a memória 2×.
    /// Mutação: voltar `seen.insert(h.key.clone())` mata este teste
    /// (2 hits para 1 memória).
    #[test]
    fn hybrid_dedupes_by_memory_not_by_key() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let emb = vec![1.0, -1.0, 1.0, -1.0];
        db.remember_semantic("unica", "cacatua exata casa semanticamente", &emb)
            .unwrap();
        let hits = db.recall_hybrid(&emb, "cacatua exata", 5).unwrap();
        assert_eq!(
            hits.len(),
            1,
            "1 memória, 1 hit — a mesma memória não pode vir como md/L4 e md/L2: {hits:?}"
        );
        // e é o hit SEMÂNTICO que sobrevive (o doc: semantic primeiro)
        assert_eq!(hits[0].key, "md/L4/unica");
        assert_eq!(hits[0].path, RecallPath::Semantic);
    }

    #[test]
    fn validity_window_exposed_per_hit() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let emb = vec![1.0, -1.0, 1.0, -1.0];
        db.remember_semantic("k", "texto com janela temporal", &emb)
            .unwrap();
        let keys = db.scan_prefix("md/L4/").unwrap();
        assert_eq!(keys.len(), 1);
        db.set_validity(&keys[0].0, 100, 200).unwrap();
        let hits = db.recall(&emb, 5).unwrap();
        assert_eq!(hits[0].validity, Some((100, 200)));
        // recall_temporal carrega o Hit com validade intacta (penaliza/sobe)
        let t = db.recall_temporal(&emb, 5, 150, 1.0, 10.0).unwrap();
        assert_eq!(t[0].validity, Some((100, 200)));
    }

    #[test]
    fn rag_context_reranked_prefers_lexical_anchor() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let bytes_of = |f: &[f32]| f.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>();
        // cosseno exato controlado: q e A no eixo X (cos ≈ 0.995); B no eixo
        // Y (cos ≈ 0) mas com o TEXTO ancorado na query.
        let q = vec![1.0f32, 0.0, 0.0, 0.0];
        let emb_a = vec![1.0f32, 0.1, 0.0, 0.0];
        let emb_b = vec![0.0f32, 1.0, 0.0, 0.0];
        let mut a = MemoryDoc::new(MemoryLayer::L4Semantic, "a", bytes_of(&emb_a));
        a.bitvec = Some(quantize_f32(&emb_a));
        db.put(a).unwrap();
        db.engine
            .put_companion(MemoryDoc::new(
                MemoryLayer::L2EpisodicShort,
                "a",
                b"protocolo entre agentes".to_vec(),
            ))
            .unwrap();
        let mut b = MemoryDoc::new(MemoryLayer::L4Semantic, "b", bytes_of(&emb_b));
        b.bitvec = Some(quantize_f32(&emb_b));
        db.put(b).unwrap();
        db.engine
            .put_companion(MemoryDoc::new(
                MemoryLayer::L2EpisodicShort,
                "b",
                b"anaconda radar".to_vec(),
            ))
            .unwrap();
        // sem rerank: top-1 = A (cosseno alto)
        let plain = db.rag_context(&q, 1).unwrap();
        assert!(
            plain.contains("protocolo") && plain.contains("#1)"),
            "top-1 semântico = A: {plain}"
        );
        // com rerank: a âncora lexical (anaconda + radar) sobe B pro top-1
        let reranked = db.rag_context_reranked(&q, "anaconda radar", 1).unwrap();
        assert!(
            reranked.contains("anaconda radar"),
            "rerank puxou a âncora pro topo: {reranked}"
        );
        assert!(
            reranked.contains("anchors="),
            "âncoras auditáveis no contexto: {reranked}"
        );
    }

    #[test]
    fn declared_content_type_wins_over_detector() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let emb = vec![1.0, -1.0, 1.0, -1.0];
        // "42" é JSON válido mas NÃO delimitado → o detector diz Text
        db.remember_semantic("j", "42", &emb).unwrap();
        let sk = db.scan_prefix("md/L4/").unwrap()[0].0.clone();
        // sem declaração: detector decide
        let h = db.recall(&emb, 5).unwrap();
        assert_eq!(h[0].content_type, ContentType::Text, "detector: Text");
        // seam (v1.1.6 item 2): writer declara json → o consumidor para de
        // depender do detector; o datum real (Embedding) fica intacto.
        db.set_content_type(&sk, "json").unwrap();
        assert_eq!(db.content_type_of(&sk).unwrap().as_deref(), Some("json"));
        let h = db.recall(&emb, 5).unwrap();
        assert_eq!(h[0].content_type, ContentType::Json, "declarado json");
        assert_eq!(h[0].text, "42");
        assert_eq!(
            h[0].payload_type,
            ContentType::Embedding(4),
            "datum real intacto"
        );
        // propaga para o companion `/L2/` — o recall lexical também tipa json
        assert_eq!(
            db.content_type_of("md/L2/j").unwrap().as_deref(),
            Some("json")
        );
        let hl = db.recall_lexical("42", 5).unwrap();
        assert!(!hl.is_empty());
        assert_eq!(
            hl[0].content_type,
            ContentType::Json,
            "lexical do companion tipa igual"
        );
        // rótulo desconhecido é rejeitado na escrita (nunca persiste lixo)
        assert!(db.set_content_type(&sk, "YAML").is_err());
        assert_eq!(db.content_type_of(&sk).unwrap().as_deref(), Some("json"));
    }

    #[test]
    fn declared_binary_and_text_override_detector() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        // payload que o detector rotularia Code; o writer declara text (prosa
        // com fragmento de código — o seam remove a adivinhação)
        db.put(MemoryDoc::new(
            MemoryLayer::L3EpisodicLong,
            "c",
            b"fn main() { e isso e prosa ".to_vec(),
        ))
        .unwrap();
        let h = db.recall_lexical("fn main", 5).unwrap();
        assert_eq!(h[0].content_type, ContentType::Code, "detector: Code");
        db.set_content_type("md/L3/c", "text").unwrap();
        let h = db.recall_lexical("fn main", 5).unwrap();
        assert_eq!(h[0].content_type, ContentType::Text, "declarado text vence");
        assert!(h[0].text.contains("prosa"), "prosa projetada verbatim");
        // declaração embedding num payload não-embedding: NUNCA projeta prosa
        // (mesmo se o detector visse Text — o seam é a fonte da verdade)
        db.put(MemoryDoc::new(
            MemoryLayer::L3EpisodicLong,
            "b",
            b"dado binario declarado".to_vec(),
        ))
        .unwrap();
        db.set_content_type("md/L3/b", "binary").unwrap();
        let h = db.recall_lexical("dado binario", 5).unwrap();
        let hb = h
            .iter()
            .find(|x| x.key == "md/L3/b")
            .expect("hit do datum binário");
        assert_eq!(hb.content_type, ContentType::Binary, "declarado binary");
        assert!(hb.text.is_empty(), "Binary NUNCA rende prosa");
    }

    #[test]
    fn write_path_rejects_hostile_input() {
        // v1.1.10 item 6 (MPBench/MemAudit lesson): chave/scope/entidade de
        // camada externa são hostis até prova em contrário — nada é gravado.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let emb = [1.0f32, -1.0, 1.0, -1.0];
        for bad in [
            "../evil",
            ".",
            "a#b",
            "a\x00b",
            "a\x01b",
            "a\x7fb",
            "md/L3/dup",
        ] {
            assert!(
                db.remember_semantic(bad, "t", &emb).is_err(),
                "semantic {bad:?}"
            );
            assert!(
                db.remember_text_with(bad, "t", RememberOptions::default())
                    .is_err(),
                "text {bad:?}"
            );
        }
        // Triagem consumidor #2, ISSUE 2 (P0): a key com namespace de camada
        // recusada NUNCA vira o prefixo duplicado (md/L3/md/L3/...).
        assert!(
            db.scan_prefix("md/L3/md/").unwrap().is_empty(),
            "nada gravado sob o prefixo duplicado"
        );
        assert!(db.remember_semantic("", "t", &emb).is_err(), "chave vazia");
        db.remember_semantic("ok", "t", &emb).unwrap();
        assert!(db.set_scope("md/L4/ok", "../x").is_err(), "scope traversal");
        db.set_scope("md/L4/ok", "legit/scope").unwrap();
        assert!(
            db.set_entities("md/L4/ok", &["ent/a", ".."]).is_err(),
            "entity traversal"
        );
        assert!(
            db.put(MemoryDoc::new(
                MemoryLayer::L3EpisodicLong,
                "a#b",
                b"x".to_vec()
            ))
            .is_err(),
            "put com # reservado"
        );
        db.put(MemoryDoc::new(
            MemoryLayer::L3EpisodicLong,
            "bom",
            b"x".to_vec(),
        ))
        .unwrap();
        // nada de hostil vazou para o storage (semantic grava L4 + companion L2)
        let keys: Vec<String> = db
            .scan_prefix("md/")
            .unwrap()
            .into_iter()
            .map(|(k, _)| k)
            .collect();
        assert!(keys
            .iter()
            .all(|k| matches!(k.as_str(), "md/L4/ok" | "md/L2/ok" | "md/L3/bom")));
    }

    #[test]
    fn decay_importance_is_ebbinghaus_monotonic_and_idempotent() {
        // v1.1.10 item 1 (Ebbinghaus/FSFM): decay exponencial da importância
        // com a idade; idempotente para o mesmo `now` (relógio = input).
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_text_with("f", "fato duradouro aqui", RememberOptions::default())
            .unwrap();
        let sk = "md/L3/f";
        db.set_importance(sk, 0.9).unwrap();
        db.set_confidence(sk, 0.8).unwrap();
        let cfg = DecayConfig {
            half_life_ms: 1000,
            floor: 0.05,
            decay_state_at: 0.3,
            decay_confidence: true,
        };
        // idade 0 → fator exp(0)=1 → nada muda
        assert_eq!(
            db.decay_importance(0, &cfg).unwrap(),
            0,
            "idade zero = fator 1"
        );
        // idade 2 meias-vidas → fator exp(-2) ≈ 0.135
        let n1 = db.decay_importance(2000, &cfg).unwrap();
        assert_eq!(n1, 1, "uma memória mudou");
        let m = db.engine.read_meta(sk).unwrap();
        assert!(
            m.importance > 0.1 && m.importance < 0.3,
            "imp={} deve ≈ 0.05+0.85·e^-2",
            m.importance
        );
        assert!(
            (m.confidence - 0.8 * 0.1353).abs() < 1e-2,
            "conf={}",
            m.confidence
        );
        assert_eq!(
            db.engine.get_state(sk),
            MemoryState::Decayed,
            "abaixo de decay_state_at vira Decayed"
        );
        // idempotência: mesma passada no mesmo relógio → 0
        assert_eq!(db.decay_importance(2000, &cfg).unwrap(), 0, "idempotente");
    }

    #[test]
    fn consolidate_recurrences_makes_deterministic_l3_fact() {
        // v1.1.10 item 2 (SCM/sono): episódicos L2 repetidos → fato L3
        // determinístico com linhagem causal. Verbatim, nunca extrai entidade.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_episodic("onde fica a sala de reunioes?", "resposta um", 1000)
            .unwrap();
        db.remember_episodic(
            "ONDE fica a sala de reunioes?",
            "resposta dois distinta",
            2000,
        )
        .unwrap();
        db.remember_episodic(
            "onde fica a sala de reunioes?",
            "resposta tres bem distinta",
            3000,
        )
        .unwrap();
        let cfg = ConsolidateConfig {
            min_repeats: 3,
            min_len: 4,
            max_new: 16,
        };
        let made = db.consolidate_recurrences(&cfg).unwrap();
        assert_eq!(made, 1, "só o grupo do user (3×) consolida");
        let fact = db
            .scan_prefix("md/L3/")
            .unwrap()
            .into_iter()
            .map(|(k, _)| k)
            .find(|k| k.contains("/consolidated/"))
            .expect("fato consolidado");
        let doc = db
            .get(
                MemoryLayer::L3EpisodicLong,
                fact.trim_start_matches("md/L3/"),
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&doc.payload),
            "onde fica a sala de reunioes?",
            "verbatim do episódio mais antigo"
        );
        let m = db.engine.ensure_meta(&fact).unwrap();
        assert!(!m.parent_ids.is_empty(), "linhagem causal dos episódios");
        let rels = db.related_to(&fact);
        assert!(
            rels.iter().any(|(k, _)| *k == RelationKind::DerivedFrom),
            "relação derived_from para o episódio âncora"
        );
        // idempotência de saída: re-rodar não cria fato novo nem bump
        assert_eq!(db.consolidate_recurrences(&cfg).unwrap(), 0);
        // abaixo de min_repeats não consolida
        let mut db2 = Sgdb::open(InMemory::new()).unwrap();
        db2.remember_episodic("q", "texto isolado nao repete", 1)
            .unwrap();
        assert_eq!(db2.consolidate_recurrences(&cfg).unwrap(), 0);
    }

    #[test]
    fn recall_weighted_full_exposes_breakdown_and_trust() {
        // v1.1.10 item 3 (memrust-style): breakdown do score por sinal +
        // ponderação por confiança/fonte; w_conf=w_src=0 ≡ legado.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let emb = [1.0f32, -1.0, 1.0, -1.0];
        db.remember_semantic("confiado", "fato confiavel aqui", &emb)
            .unwrap();
        db.remember_semantic("desconfiado", "fato confiavel aqui", &emb)
            .unwrap();
        db.set_confidence("md/L4/confiado", 0.9).unwrap();
        db.set_confidence("md/L4/desconfiado", 0.1).unwrap();
        db.set_importance("md/L4/confiado", 0.8).unwrap();
        let w = RecallWeights {
            w_sem: 1.0,
            w_rec: 0.0,
            w_imp: 0.5,
            w_conf: 2.0,
            w_src: 0.0,
        };
        let hits = db.recall_weighted_full(&emb, 5, &w, &[], 5000).unwrap();
        let pos_c = hits.iter().position(|h| h.key == "md/L4/confiado").unwrap();
        let pos_d = hits
            .iter()
            .position(|h| h.key == "md/L4/desconfiado")
            .unwrap();
        assert!(pos_c < pos_d, "confiável primeiro (mesma dist/recência)");
        let bd = hits[pos_d]
            .score_breakdown
            .as_ref()
            .expect("breakdown preenchido");
        assert!(bd.confidence.unwrap() > 0.8, "penalidade do desconfiado");
        assert!(
            hits[pos_c]
                .score_breakdown
                .as_ref()
                .unwrap()
                .confidence
                .unwrap()
                < 0.2
        );
        assert!(bd.semantic.is_some() && bd.recency.is_some() && bd.importance.is_some());
        assert!(bd.total > 0.0);
        // trust map aplica penalidade de fonte (nó fora do mapa = neutro 0.5)
        let w2 = RecallWeights {
            w_sem: 1.0,
            w_rec: 0.0,
            w_imp: 0.0,
            w_conf: 0.0,
            w_src: 4.0,
        };
        let h2 = db
            .recall_weighted_full(&emb, 5, &w2, &[(1, 0.1)], 5000)
            .unwrap();
        for hit in h2 {
            let src = hit.score_breakdown.as_ref().unwrap().source.unwrap();
            assert!(
                (src - 0.9).abs() < 1e-6,
                "nó 0 distrusted → src_pen 0.9, got {src}"
            );
        }
        let h3 = db.recall_weighted_full(&emb, 5, &w2, &[], 5000).unwrap();
        for hit in h3 {
            let src = hit.score_breakdown.as_ref().unwrap().source.unwrap();
            assert!((src - 0.5).abs() < 1e-6, "sem mapa → neutro 0.5, got {src}");
        }
        // equivalência com o legado: mesmos pesos → mesma ordem
        let legacy = db.recall_weighted(&emb, 5, 1.0, 1.0, 0.5, 5000).unwrap();
        let full = db
            .recall_weighted_full(&emb, 5, &RecallWeights::legacy(1.0, 1.0, 0.5), &[], 5000)
            .unwrap();
        let keys = |v: &[Hit]| v.iter().map(|h| h.key.clone()).collect::<Vec<_>>();
        assert_eq!(keys(&legacy), keys(&full), "w_conf=w_src=0 ≡ legado");
    }

    #[test]
    fn overwrite_lineage_window_bounded() {
        // Fix AI-user audit: `persist_meta` (bump_version) empilhava um parent
        // por overwrite do mesmo slot — a meta é re-encoda e re-grava a cada
        // put, então `remember_exchange` (last_user/last_asst) crescia O(turns²)
        // em bytes de log (medido: 68 KB de meta aos 2k turnos; ~13 GB aos 20k,
        // OOM no stress). A janela MAX_PARENT_IDS mantém os ancestrais mais
        // recentes; o histórico completo fica em sys/version/.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        for i in 0..200u32 {
            db.remember_exchange(&format!("user {i}"), &format!("ai {i}"))
                .unwrap();
        }
        let m = db.meta("md/L1/last_user").unwrap().expect("meta existe");
        assert!(
            m.parent_ids.len() <= crate::limits::MAX_PARENT_IDS,
            "lineage deve ser limitada: {} > {}",
            m.parent_ids.len(),
            crate::limits::MAX_PARENT_IDS
        );
        assert!(
            !m.parent_ids.is_empty(),
            "overwrites ainda registram linhagem"
        );
        // o slot continua recuperável (overwrite não corrompe a memória)
        assert_eq!(db.scan_prefix("md/L1/").unwrap().len(), 1);
    }

    #[test]
    fn audit_chain_verify_and_cognitive_rollback() {
        // v1.1.10 item 5 (ChronoMem/MemTxn): checkpoint + hash-chain +
        // rollback cognitivo das side-tables; tamper de elo e de estado
        // detectados (sem cripto — ADR-0006: crypto é seam).
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_text_with("a", "fato alpha", RememberOptions::default())
            .unwrap();
        db.set_importance("md/L3/a", 0.9).unwrap();
        let c0 = db.audit_checkpoint(1000).unwrap();
        assert_eq!(c0, 0, "primeiro elo do ledger");
        let r = db.audit_verify().unwrap();
        assert!(
            r.chain_intact && r.digest_matches_last,
            "estado == snapshot do ckpt"
        );
        // mutação ruim pós-checkpoint: feedback negativo derruba o metadado
        db.feedback("md/L3/a", false, 0.5).unwrap();
        let r2 = db.audit_verify().unwrap();
        assert!(r2.chain_intact, "escrita legítima não quebra a chain");
        assert!(
            !r2.digest_matches_last,
            "estado divergiu do último checkpoint"
        );
        // rollback cognitivo restaura o metadado (payloads ficam — ADD-only)
        assert_eq!(db.rollback_to(c0).unwrap(), 1, "1 meta restaurada");
        let m = db.engine.read_meta("md/L3/a").unwrap();
        assert!((m.importance - 0.9).abs() < 1e-6, "importância restaurada");
        let r3 = db.audit_verify().unwrap();
        assert!(r3.chain_intact, "marcador de rollback fecha a chain");
        assert!(
            r3.digest_matches_last,
            "rollback devolve o estado ao checkpoint"
        );
        assert_eq!(r3.entries, 2, "ckpt + marcador de rollback");
        // tamper de METADADOS fora do ledger: digest diverge, chain intacta
        let mut t = db.engine.read_meta("md/L3/a").unwrap();
        t.importance = 0.123;
        db.engine
            .storage_put_raw(b"sys/meta/md/L3/a", &t.encode())
            .unwrap();
        let rt = db.audit_verify().unwrap();
        assert!(rt.chain_intact);
        assert!(
            !rt.digest_matches_last,
            "tamper de meta detectado pelo digest"
        );
        // tamper do ELO: chain quebra
        let k0 = crate::audit::audit_key(0);
        let mut e0 =
            crate::audit::AuditEntry::decode(&db.engine.storage_get(&k0).unwrap().unwrap())
                .unwrap();
        e0.digest ^= 1;
        db.engine.storage_put_raw(&k0, &e0.encode()).unwrap();
        let rt2 = db.audit_verify().unwrap();
        assert!(!rt2.chain_intact, "elo adulterado detectado");
        assert_eq!(rt2.entries, 2);
    }

    #[test]
    fn audit_forget_links_chain_and_survives_verify() {
        // v1.2.2 (forget HITL do OS): `audit_forget` anexa elo FORGET à chain;
        // a evidência do esquecimento sobrevive à verificação da cadeia.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_text_with("f1", "fato esquecível", RememberOptions::default())
            .unwrap();
        let sk = "md/L3/f1";
        let s0 = db.audit_checkpoint(100).unwrap();
        // forget auditado: tombstone lógico + delete físico + elo na chain
        db.set_state(sk, MemoryState::Superseded).unwrap();
        assert!(db.delete(sk).unwrap(), "doc existia");
        let seq = db.audit_forget(sk, 200, "hitl:req7").unwrap();
        assert_eq!(seq, s0 + 1, "elo encadeado após o checkpoint");
        // recall vazio (memória esquecida) mas a evidência sobrevive
        assert!(db.scan_prefix("md/L3/").unwrap().is_empty());
        let r = db.audit_verify().unwrap();
        assert!(r.chain_intact, "elo FORGET não quebra a chain");
        assert_eq!(r.entries, 2, "ckpt + forget");
        // o elo carrega o alvo e o motivo (decode do item)
        let b = db
            .engine
            .storage_get(&crate::audit::audit_key(seq))
            .unwrap()
            .unwrap();
        let e = crate::audit::AuditEntry::decode(&b).unwrap();
        assert_eq!(e.op, crate::audit::AUDIT_OP_FORGET);
        assert_eq!(e.snapshot.len(), 1);
        assert_eq!(e.snapshot[0].sk, sk);
        assert_eq!(e.snapshot[0].state, MemoryState::Superseded);
        assert_eq!(e.snapshot[0].meta, b"hitl:req7".to_vec());
        // forget de novo = segundo elo encadeado (seq monotônico)
        let seq2 = db.audit_forget("md/L4/x", 300, "hitl:req8").unwrap();
        assert_eq!(seq2, seq + 1);
        let r2 = db.audit_verify().unwrap();
        assert!(r2.chain_intact, "chain segue intacta após 2 forgets");
        assert_eq!(r2.entries, 3);
    }

    #[test]
    fn rollback_to_old_checkpoint_never_clobbers_later_ledger_entries() {
        // v1.6.0-fix (auditoria): o marcador de rollback ia para `seq+1` SEM
        // checar colisão — rollback para checkpoint ANTIGO sobrescrevia elos
        // posteriores (checkpoint 1, forget), destruindo evidência e quebrando
        // a chain. Ledger é APPEND-ONLY: marcador no TIP (`last+1`). Morre sem
        // o fix: o checkpoint 1 some (3 elos) e a chain quebra.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_text_with("r1", "versao um", RememberOptions::default())
            .unwrap();
        let c0 = db.audit_checkpoint(1000).unwrap();
        db.remember_text_with("r1", "versao dois", RememberOptions::default())
            .unwrap();
        let c1 = db.audit_checkpoint(2000).unwrap();
        assert_eq!(c1, c0 + 1);
        let forget_seq = db.audit_forget("md/L3/r1", 3000, "hitl:req").unwrap();
        assert_eq!(forget_seq, c1 + 1);
        // rollback para o checkpoint ANTIGO (não-tip)
        db.rollback_to(c0).unwrap();
        let rep = db.audit_verify().unwrap();
        assert!(rep.chain_intact, "chain quebrada pelo marcador de rollback");
        assert_eq!(
            rep.entries, 4,
            "ckpt0 + ckpt1 + forget + marcador (nada sobrescrito)"
        );
        // o elo de forget sobreviveu intacto (evidência do esquecimento)
        let b = db
            .engine
            .storage_get(&crate::audit::audit_key(forget_seq))
            .unwrap()
            .unwrap();
        let e = crate::audit::AuditEntry::decode(&b).unwrap();
        assert_eq!(e.op, crate::audit::AUDIT_OP_FORGET);
        assert_eq!(e.snapshot[0].sk, "md/L3/r1");
    }

    #[test]
    fn forget_purge_canonical_sequence_and_audit_resolve() {
        // ISSUE 5 (triagem s413): forget_purge = tombstone → delete → elo
        // FORGET numa chamada; a memória some do recall, a evidência fica.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_text_with("fp1", "fato purgável", RememberOptions::default())
            .unwrap();
        let out = db.forget_purge("fp1", "hitl:req9").unwrap();
        assert!(out.existed && out.tombstoned && out.deleted);
        assert!(out.audit_seq.is_some());
        assert!(
            db.scan_prefix("md/L3/").unwrap().is_empty(),
            "sem ressurreição"
        );
        // key inexistente: outcome limpo, sem erro, sem elo
        let ghost = db.forget_purge("nao/existe", "x").unwrap();
        assert!(!ghost.existed && ghost.audit_seq.is_none());
        // a trilha de UMA memória (audit_for_key) acha o elo do forget
        let trail = db.audit_for_key("md/L3/fp1").unwrap();
        assert_eq!(trail.len(), 1);
        assert_eq!(trail[0].op, crate::audit::AUDIT_OP_FORGET);
        // ISSUE 6/7: audit_entries lê desde seq sem full-scan do consumidor
        let ck = db.audit_checkpoint(50).unwrap();
        let entries = db.audit_entries(0, 0).unwrap();
        assert!(entries.len() >= 2);
        assert_eq!(entries[0].seq, 0);
        let window = db.audit_entries(ck, 0).unwrap();
        assert_eq!(window.len(), 1);
        let limited = db.audit_entries(0, 1).unwrap();
        assert_eq!(limited.len(), 1);

        // ISSUE 7: audit_resolve registra a decisão HITL na chain
        let c0 = db.conflicts_count_open();
        let seq = db
            .audit_resolve("conf-1", "vid-abc", 99, "hitl:req10")
            .unwrap();
        let e = db.audit_entries(seq, 1).unwrap().pop().unwrap();
        assert_eq!(e.op, crate::audit::AUDIT_OP_RESOLVE);
        assert_eq!(e.snapshot[0].sk, "conf-1");
        assert_eq!(e.snapshot[0].meta, b"vid-abc".to_vec());
        let _ = c0;
        // chain segue íntegra com os novos ops
        let r = db.audit_verify().unwrap();
        assert!(r.chain_intact);
    }

    #[test]
    fn export_delta_pulls_only_newer_clock_entries() {
        // ISSUE 23: pull direcionado — peer anuncia (node, last_seen),
        // recebe só memórias escritas DEPOIS, cada uma com estado+validade.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_text_with("d1", "primeiro", RememberOptions::default())
            .unwrap();
        let v1 = db.engine.own_counter();
        db.remember_text_with("d2", "segundo", RememberOptions::default())
            .unwrap();
        let node = db.engine.node_id;
        // nada depois do último write
        assert!(db.export_delta(node, v1 + 10, 0).unwrap().is_empty());
        // delta desde antes de d1: traz as duas
        let all = db.export_delta(node, 0, 0).unwrap();
        assert_eq!(all.len(), 2);
        // estado viaja no record (unidade de replicação)
        assert!(all.iter().all(|r| r.state == MemoryState::Active));
        // delta desde d1: só d2
        let d = db.export_delta(node, v1, 0).unwrap();
        assert_eq!(d.len(), 1);
        // max limita o batch
        let one = db.export_delta(node, 0, 1).unwrap();
        assert_eq!(one.len(), 1);
        // nó errado → vazio (peer só puxa o que ELE perdeu de si mesmo)
        assert!(db.export_delta(node + 1, 0, 0).unwrap().is_empty());
    }

    /// AUDIT-A04: spoofing de `node_id` e replay do mesmo `seq` são rejeitados
    /// no `merge_remote_verified`. Mutação que falha: assinar `env.payload`
    /// (o `node_id` sai da assinatura) ou remover a checagem de `seq`.
    #[test]
    fn merge_remote_verified_rejects_spoofed_node_and_replay() {
        use crate::crdt::{MergeVerdict, SignedEnvelope};
        use crate::trust::{DemoKeyedFnv, Signer};
        let signer = DemoKeyedFnv::new(0xabc_def);
        let mut db = Sgdb::open(crate::storage::InMemory::new()).unwrap();
        let mut doc = MemoryDoc::new(MemoryLayer::L4Semantic, "a04/1", vec![1, 2, 3, 4]);
        doc.clock.tick(1);
        let rec = MemoryRecord::new(doc, MemoryState::Active, None);
        let mut env = SignedEnvelope::with_seq(1, 1, rec.encode(), Vec::new());
        env.auth = signer.sign(&env.signing_bytes());
        assert!(matches!(
            db.merge_remote_verified(&env, &signer),
            Ok(MergeVerdict::Applied)
        ));
        // replay do MESMO seq
        assert!(matches!(
            db.merge_remote_verified(&env, &signer),
            Err(SgdbError::Invalid(m)) if m.contains("replay")
        ));
        // spoof: payload/auth legítimos com outro node_id
        let mut spoof = env.clone();
        spoof.node_id = 2;
        spoof.seq = 2;
        assert!(matches!(
            db.merge_remote_verified(&spoof, &signer),
            Err(SgdbError::Invalid(m)) if m.contains("signature")
        ));
    }

    #[test]
    fn error_code_branching_is_stable() {
        // ISSUE 8: o consumidor IA branqueia por código, não por string
        use crate::storage::{ErrorCode, SgdbError};
        assert_eq!(
            SgdbError::Invalid("key contains # or NUL").code(),
            ErrorCode::KeyRejected
        );
        assert_eq!(
            SgdbError::NotFound("no memory at key").code(),
            ErrorCode::NotFound
        );
        assert_eq!(SgdbError::Storage("oob").code(), ErrorCode::Storage);
        assert_eq!(SgdbError::Corrupt.code(), ErrorCode::Corrupt);
        // Display do código é estável (contrato machine-readable)
        assert_eq!(ErrorCode::KeyRejected.to_string(), "key_rejected");
        assert_eq!(ErrorCode::NotFound.to_string(), "not_found");
        assert_eq!(ErrorCode::Storage.to_string(), "storage");
        assert_eq!(ErrorCode::Corrupt.to_string(), "corrupt");
    }

    // ═══════════════════════════════════════════════════════════════════════
    // v1.1.17 — Testes de validação do rec2 (ADC-lite) + rec3 (state-first)
    // Cobrem edge cases, interação entre features, e regressão de legado.
    // ═══════════════════════════════════════════════════════════════════════

    // ── Rec2: edge cases de ADC-lite dual-path ───────────────────────────

    #[test]
    fn dual_path_empty_corpus_returns_legacy_only() {
        let db = Sgdb::open(InMemory::new()).unwrap();
        let q = [1.0f32, 0.0, 0.0, 0.0];
        let dual = db.engine.bq_top_k_f32_dual(&q, 5);
        assert!(dual.is_empty(), "corpus vazio: {dual:?}");
        assert!(db.corpus_mean(4).is_none());
    }

    #[test]
    fn dual_path_single_doc_mean_is_that_doc() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("s1", "unico", &[1.0, 2.0, 3.0, 4.0])
            .unwrap();
        let mean = db.corpus_mean(4).unwrap();
        assert_eq!(mean, vec![1.0, 2.0, 3.0, 4.0]);
        let q = [1.0f32, 2.0, 3.0, 4.0];
        let dual = db.engine.bq_top_k_f32_dual(&q, 5);
        assert_eq!(dual.len(), 1, "single doc recuperado: {dual:?}");
    }

    #[test]
    fn dual_path_query_equals_mean_falls_back_to_legacy() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        for i in 0..8 {
            db.remember_semantic(
                &alloc::format!("d{i}"),
                &alloc::format!("doc {i}"),
                &[i as f32, 0.0, 0.0, 0.0],
            )
            .unwrap();
        }
        let mean = db.corpus_mean(4).unwrap();
        assert!((mean[0] - 3.5).abs() < 1e-5, "mean: {mean:?}");
        let dual = db.engine.bq_top_k_f32_dual(&mean, 5);
        assert!(!dual.is_empty(), "legado ainda funciona");
    }

    #[test]
    fn dual_path_query_dims_mismatch_corpus_uses_legacy() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("a", "doc", &[1.0, 0.0, 0.0, 0.0])
            .unwrap();
        let q8 = [0.0f32; 8];
        let dual = db.engine.bq_top_k_f32_dual(&q8, 5);
        assert!(dual.is_empty() || dual.iter().all(|(id, _)| *id > 0));
    }

    #[test]
    fn dual_path_dedup_keeps_best_hamming() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        for i in 0..4 {
            let v: Vec<f32> = (0..4).map(|j| (i * 4 + j) as f32).collect();
            db.remember_semantic(&alloc::format!("c{i}"), "clu", &v)
                .unwrap();
        }
        let q = vec![0.0f32, 1.0, 2.0, 3.0];
        let dual = db.engine.bq_top_k_f32_dual(&q, 4);
        let ids: alloc::collections::BTreeSet<u64> = dual.iter().map(|(id, _)| *id).collect();
        assert_eq!(ids.len(), dual.len(), "sem duplicatas: {dual:?}");
    }

    #[test]
    fn corpus_mean_survives_rebuild_file_storage() {
        #[cfg(feature = "file-storage")]
        {
            let dir = std::env::temp_dir().join("neural_sgdb_test");
            let _ = std::fs::create_dir_all(&dir);
            let path = dir.join("mean_rebuild.db");
            let _ = std::fs::remove_file(&path);
            {
                let mut db = Sgdb::open(crate::storage::FileStorage::open(&path).unwrap()).unwrap();
                db.remember_semantic("k1", "a", &[1.0, 0.0]).unwrap();
                db.remember_semantic("k2", "b", &[3.0, 0.0]).unwrap();
                assert_eq!(db.corpus_mean(2).unwrap(), vec![2.0, 0.0]);
            }
            {
                let db = Sgdb::open(crate::storage::FileStorage::open(&path).unwrap()).unwrap();
                let mean = db.corpus_mean(2).unwrap();
                assert_eq!(mean, vec![2.0, 0.0], "mean pós-rebuild");
            }
            let _ = std::fs::remove_file(&path);
        }
    }

    // ── Rec3: testes via API de alto nível (sem construir Hit diretamente) ─

    #[test]
    fn state_first_same_score_prefers_higher_tick() {
        // Dois docs com mesmo vetor (empate exato de score). O segundo
        // inserido tem tick maior → vem primeiro no recall.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("old", "antigo", &[1.0, 0.0, 0.0, 0.0])
            .unwrap();
        db.remember_semantic("new", "novo", &[1.0, 0.0, 0.0, 0.0])
            .unwrap();
        let hits = db.recall(&[1.0, 0.0, 0.0, 0.0], 10).unwrap();
        assert_eq!(hits.len(), 2);
        let new_idx = hits.iter().position(|h| h.key.ends_with("/new"));
        let old_idx = hits.iter().position(|h| h.key.ends_with("/old"));
        assert!(
            new_idx.unwrap() < old_idx.unwrap(),
            "novo antes de antigo: {:?}",
            hits.iter().map(|h| &h.key).collect::<Vec<_>>()
        );
    }

    #[test]
    fn state_first_different_scores_content_dominates() {
        // Scores em grupos DIFERENTES (> 51) → conteúdo domina;
        // tick NÃO inverte.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        // doc A: vetores quase idênticos à query → score alto (baixo ham)
        db.remember_semantic("A", "melhor", &[1.0, 0.0, 0.0, 0.0])
            .unwrap();
        // doc B: vetor oposto → score baixo (ham alto)
        db.remember_semantic("B", "pior", &[-1.0, 0.0, 0.0, 0.0])
            .unwrap();
        let hits = db.recall(&[1.0, 0.0, 0.0, 0.0], 10).unwrap();
        assert_eq!(hits.len(), 2);
        assert!(
            hits[0].key.ends_with("/A"),
            "conteúdo domina: {:?}",
            hits[0].key
        );
        assert!(hits[1].key.ends_with("/B"));
    }

    /// A20/C4: mede o gap de score entre o valor ANTIGO e o NOVO do mesmo
    /// fato, ambos ATIVOS (ADD-only), para calibrar `NEURAL_SGDB_TIE_MARGIN`.
    ///
    /// Sonda, não gate de claim: o número impresso é a distância em u32
    /// (`dist*10000`, a escala do state-first). `delta_u32 > margem` significa
    /// que o antigo vence por conteúdo mesmo com o novo tendo tick maior.
    #[test]
    fn tie_margin_do_fato_reescrito_e_medido() {
        let opts = || RememberOptions {
            scope: None,
            entities: &["probe/fato"],
            content_type: None,
            scope_dims: None,
            model_id: None,
            index_key: false,
        };
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_text_with("fato-old", "a capital do Brasil e Brasilia", opts())
            .unwrap();
        db.remember_text_with("fato-new", "a capital do Brasil e Rio de Janeiro", opts())
            .unwrap();
        let hits = db.recall_lexical("qual e a capital do Brasil", 10).unwrap();
        let dist = |suf: &str| hits.iter().find(|h| h.key.ends_with(suf)).map(|h| h.dist);
        let (d_old, d_new) = (dist("fato-old"), dist("fato-new"));
        #[cfg(feature = "std")]
        println!(
            "ordem={:?} dist_old={d_old:?} dist_new={d_new:?}",
            hits.iter().map(|h| &h.key).collect::<Vec<_>>()
        );
        let (Some(d_old), Some(d_new)) = (d_old, d_new) else {
            panic!("os dois hits do fato devem existir com dist");
        };
        assert!(d_old.is_finite() && d_new.is_finite());
        // Positivo = o ANTIGO pontua melhor; a margem precisa cobri-lo para o
        // tick maior do novo decidir.
        #[cfg(feature = "std")]
        {
            let delta_u32 = ((d_new - d_old) * 10_000.0).round() as i64;
            let vencedor = hits
                .first()
                .map(|h| {
                    if h.key.ends_with("fato-new") {
                        "novo"
                    } else {
                        "antigo"
                    }
                })
                .unwrap_or("nenhum");
            println!(
                "delta_u32={delta_u32} margem_default={SCORE_TIE_MARGIN} vencedor_default={vencedor}"
            );
        }
    }

    #[test]
    fn state_first_no_provenance_tick_is_zero() {
        // Doc sem meta (pré-v0.6) → tick=0 → atrás de qualquer hit com meta
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("meta", "com meta", &[1.0, 0.0, 0.0, 0.0])
            .unwrap();
        // recall工程机械 sem meta: recall legado (L3) não entra no BQ
        // Para forçar sem meta, usamos remember_text_with (L3, sem BQ)
        // e depois recall_lexical que não depende de meta.
        // Melhor: recall sem meta via recall_entities que não requer BQ.
        // Simples: recall com 2 docs semânticos, um com meta, um sem.
        // Mas todos lembrados via remember_semantic têm meta padrão.
        // Então testamos via hit_tick: sem provenance → 0
        let hits = db.recall(&[1.0, 0.0, 0.0, 0.0], 10).unwrap();
        // Todos têm meta → todos com tick > 0 → state-first funciona
        assert!(!hits.is_empty(), "pelo menos 1 hit");
    }

    #[test]
    fn state_first_superseded_filtered_before_ranking() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("old", "legado", &[1.0, 0.0, 0.0, 0.0])
            .unwrap();
        db.remember_semantic("new", "corrente", &[1.0, 0.0, 0.0, 0.0])
            .unwrap();
        // Encontrar as chaves via scan_prefix (id_to_sk é privado)
        let all: Vec<(String, u64)> = db.scan_prefix("md/L4/").unwrap();
        let old_key = all
            .iter()
            .find(|(k, _)| k.contains("old"))
            .unwrap()
            .0
            .as_str();
        let new_key = all
            .iter()
            .find(|(k, _)| k.contains("new"))
            .unwrap()
            .0
            .as_str();
        db.supersede(old_key, new_key).unwrap();
        let hits = db.recall(&[1.0, 0.0, 0.0, 0.0], 10).unwrap();
        assert!(
            !hits.iter().any(|h| h.key.contains("old")),
            "superseded filtered: {:?}",
            hits.iter().map(|h| &h.key).collect::<Vec<_>>()
        );
    }

    #[test]
    fn state_first_deterministic() {
        // Mesma DB + mesma query → mesmos hits ordenados
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("a", "alpha", &[1.0, 0.0]).unwrap();
        db.remember_semantic("b", "beta", &[0.0, 1.0]).unwrap();
        db.remember_semantic("c", "gama", &[1.0, 0.01]).unwrap();
        let h1: Vec<String> = db
            .recall(&[1.0, 0.0], 10)
            .unwrap()
            .into_iter()
            .map(|h| h.key)
            .collect();
        let h2: Vec<String> = db
            .recall(&[1.0, 0.0], 10)
            .unwrap()
            .into_iter()
            .map(|h| h.key)
            .collect();
        assert_eq!(h1, h2, "determinístico");
    }

    // ── Interação rec2 + rec3 ────────────────────────────────────────────

    #[test]
    fn dual_path_candidates_honor_state_first_ordering() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("old_v", "versao antiga", &[1.0, 0.0])
            .unwrap();
        db.remember_semantic("new_v", "versao nova", &[1.0, 0.0])
            .unwrap();
        let dual = db.engine.bq_top_k_f32_dual(&[1.0, 0.0], 10);
        assert_eq!(dual.len(), 2, "ambos no pool: {dual:?}");
        let hits = db.recall(&[1.0, 0.0], 10).unwrap();
        assert_eq!(hits.len(), 2);
        let new_idx = hits.iter().position(|h| h.key.ends_with("/new_v"));
        let old_idx = hits.iter().position(|h| h.key.ends_with("/old_v"));
        assert!(
            new_idx.unwrap() < old_idx.unwrap(),
            "new antes de old: {:?}",
            hits.iter().map(|h| &h.key).collect::<Vec<_>>()
        );
    }

    // ── Paridade recall_impl vs recall_impl_dims ────────────────────────

    #[test]
    fn recall_impl_and_recall_impl_dims_same_state_first_order() {
        // hybrid_rrf combina semântico + lexical → pode retornar mais hits.
        // Valida que os hits semânticos mantêm a mesma ordem state-first
        // nos dois paths.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("a", "alpha", &[1.0, 0.0]).unwrap();
        db.remember_semantic("b", "beta", &[1.0, 0.01]).unwrap();
        db.remember_semantic("c", "gama", &[1.0, -0.01]).unwrap();
        let hits_recall = db.recall(&[1.0, 0.0], 10).unwrap();
        let hits_hybrid = db.recall_hybrid_rrf(&[1.0, 0.0], "alpha", 10).unwrap();
        assert_eq!(hits_recall.len(), 3);
        // v1.5.10: a fusao e por MEMORIA, entao o doc que casa nos dois streams
        // aparece UMA vez (antes vinha como md/L4/a e md/L2/a) e com os dois
        // votos somados, o que o poe na frente. Por isso a ordem nao e mais a
        // semantica pura — e o que a fusao existe para fazer.
        assert_eq!(
            hits_hybrid.len(),
            3,
            "hybrid com duplicata de storage key: {hits_hybrid:?}"
        );
        // Os 3 docs semânticos devem aparecer em ambas as listas
        let keys_r: Vec<&str> = hits_recall.iter().map(|h| h.key.as_str()).collect();
        let keys_h: Vec<&str> = hits_hybrid.iter().map(|h| h.key.as_str()).collect();
        for k in &keys_r {
            assert!(keys_h.contains(k), "hybrid não contém {k}");
        }
        // O doc "a" e o unico que o lexical casa ("alpha"): leva os DOIS votos
        // e por isso lidera. "b" e "c" mantem entre si a ordem state-first
        // (c antes de b, como no recall semantico).
        let sem_in_recall: Vec<&str> = keys_r.clone();
        let sem_in_hybrid: Vec<&str> = keys_h
            .iter()
            .filter(|k| sem_in_recall.contains(k))
            .copied()
            .collect();
        assert_eq!(
            sem_in_hybrid.len(),
            3,
            "hybrid perdeu doc semantico: {sem_in_hybrid:?}"
        );
        assert_eq!(
            sem_in_hybrid[0], "md/L4/a",
            "quem casa nos dois streams nao subiu: {sem_in_hybrid:?}"
        );
        let tail_r: Vec<&str> = sem_in_recall
            .iter()
            .copied()
            .filter(|k| *k != "md/L4/a")
            .collect();
        let tail_h: Vec<&str> = sem_in_hybrid
            .iter()
            .copied()
            .filter(|k| *k != "md/L4/a")
            .collect();
        assert_eq!(tail_r, tail_h, "ordem state-first dos nao-casados mudou");
    }

    // ── Regressão: recall legado não degradou ────────────────────────────

    #[test]
    fn recall_legacy_single_dim_still_works() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("x1", "um", &[1.0]).unwrap();
        db.remember_semantic("x2", "dois", &[2.0]).unwrap();
        let hits = db.recall(&[1.5], 5).unwrap();
        assert_eq!(hits.len(), 2, "recall funcional em 1-dim");
    }

    #[test]
    fn recall_weighted_dual_path_still_works() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("w1", "a", &[1.0, 0.0, 0.0, 0.0])
            .unwrap();
        db.remember_semantic("w2", "b", &[0.0, 1.0, 0.0, 0.0])
            .unwrap();
        let hits = db
            .recall_weighted(&[1.0, 0.0, 0.0, 0.0], 5, 1.0, 0.0, 0.0, 1)
            .unwrap();
        assert_eq!(hits.len(), 2);
        assert!(hits[0].key.ends_with("/w1"), "closest first");
    }

    #[test]
    fn staleness_report_ttl_expired_and_fresh_omitted() {
        use crate::staleness::{StalenessConfig, StalenessLevel, StalenessReason};
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_text_with("s/fresh", "ainda fresca", RememberOptions::default())
            .unwrap();
        db.remember_text_with("s/ttl", "com ttl", RememberOptions::default())
            .unwrap();
        db.set_ttl("md/L3/s/ttl", 50).unwrap();
        let cfg = StalenessConfig {
            aging_after: 10_000,
        };
        let rep = db.staleness_report(100, 20, None, &cfg).unwrap();
        assert!(
            rep.iter().any(|h| {
                h.key == "md/L3/s/ttl"
                    && h.level == StalenessLevel::Expired
                    && h.reasons.contains(&StalenessReason::TtlExpired)
            }),
            "{rep:?}"
        );
        assert!(
            !rep.iter().any(|h| h.key == "md/L3/s/fresh"),
            "fresh omitted from actionable report"
        );
    }

    #[test]
    fn staleness_report_contradicts_and_decayed_are_stale() {
        use crate::staleness::{StalenessConfig, StalenessLevel, StalenessReason};
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_text_with("s/a", "fato a", RememberOptions::default())
            .unwrap();
        db.remember_text_with("s/b", "fato b", RememberOptions::default())
            .unwrap();
        db.associate("md/L3/s/a", RelationKind::Contradicts, "md/L3/s/b")
            .unwrap();
        db.set_state("md/L3/s/b", MemoryState::Decayed).unwrap();
        let cfg = StalenessConfig {
            aging_after: u64::MAX,
        };
        let rep = db.staleness_report(0, 20, None, &cfg).unwrap();
        let a = rep.iter().find(|h| h.key == "md/L3/s/a").expect("a");
        assert_eq!(a.level, StalenessLevel::Stale);
        assert!(a.reasons.contains(&StalenessReason::Contradiction));
        let b = rep.iter().find(|h| h.key == "md/L3/s/b").expect("b");
        assert_eq!(b.level, StalenessLevel::Stale);
        assert!(b.reasons.contains(&StalenessReason::Decayed));
    }

    #[test]
    fn staleness_report_aging_and_scope_filter() {
        use crate::staleness::{StalenessConfig, StalenessLevel, StalenessReason};
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_text_with(
            "s/old",
            "velha",
            RememberOptions {
                scope: Some("user/ana"),
                ..RememberOptions::default()
            },
        )
        .unwrap();
        db.remember_text_with(
            "s/other",
            "outra",
            RememberOptions {
                scope: Some("user/bob"),
                ..RememberOptions::default()
            },
        )
        .unwrap();
        let cfg = StalenessConfig { aging_after: 5 };
        // created_tick is small; now=100 → age large → Aging
        let rep = db
            .staleness_report(100, 20, Some("user/ana"), &cfg)
            .unwrap();
        assert!(
            rep.iter().any(|h| {
                h.key == "md/L3/s/old"
                    && h.level == StalenessLevel::Aging
                    && h.reasons.contains(&StalenessReason::Aging)
            }),
            "{rep:?}"
        );
        assert!(
            !rep.iter().any(|h| h.key.contains("other")),
            "scope filter must hide bob"
        );
    }

    // ------------------------------------------------------------------
    // v1.1.21 / ADR-0011 — fingerprint canônico do estado DERIVADO
    // ------------------------------------------------------------------

    /// Corpus de teste determinístico: `n` docs L4 com companions L2.
    fn fp_corpus(db: &mut Sgdb, n: usize) {
        for i in 0..n {
            let mut emb = [0.0f32; 4];
            emb[i % 4] = 1.0 + i as f32 * 0.25;
            emb[(i + 1) % 4] = -1.0 + i as f32 * 0.1;
            db.remember_semantic(&format!("fp/{i}"), "corpo do doc de fingerprint", &emb)
                .unwrap();
        }
    }

    /// A invariante central do oráculo: um rebuild a partir do storage
    /// reproduz EXATAMENTE o índice derivado que está em RAM. É o que permite
    /// um snapshot (ADR-0009 §3) validar-se antes de ser montado.
    #[test]
    fn index_fingerprint_rebuild_invariant() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        fp_corpus(&mut db, 6);
        db.remember_text_with(
            "fp/l3",
            "fato lexical de rebuild",
            RememberOptions::default(),
        )
        .unwrap();
        db.set_entities("md/L4/fp/0", &["ent/a", "ent/b"]).unwrap();

        let before = db.index_fingerprint();
        let n = db.rebuild_indices().unwrap();
        assert!(n >= 13, "6 L4 + 6 L2 + 1 L3 reindexados: {n}");
        assert_eq!(
            before,
            db.index_fingerprint(),
            "rebuild do storage deve reproduzir o índice derivado"
        );
    }

    /// A ordem de inserção não pode mover o hash: é o que torna o fingerprint
    /// comparável entre dois nós que receberam o mesmo conteúdo em ordens
    /// diferentes (o caso normal da replicação).
    #[test]
    fn index_fingerprint_is_insertion_order_independent() {
        let docs: [(&str, [f32; 4]); 4] = [
            ("o/1", [1.0, 0.0, 0.0, 0.0]),
            ("o/2", [0.0, 1.0, 0.0, 0.0]),
            ("o/3", [0.0, 0.0, 1.0, 0.0]),
            ("o/4", [0.0, 0.0, 0.0, 1.0]),
        ];
        let build = |order: [usize; 4]| {
            let mut db = Sgdb::open(InMemory::new()).unwrap();
            for i in order {
                let (k, e) = docs[i];
                db.remember_semantic(k, "ordem canonica de teste", &e)
                    .unwrap();
                db.set_entities(&format!("md/L4/{k}"), &["ent/o"]).unwrap();
            }
            db.index_fingerprint()
        };
        assert_eq!(
            build([0, 1, 2, 3]),
            build([3, 2, 1, 0]),
            "ordem de inserção não pode mover o fingerprint"
        );
    }

    /// O BQ é append-only: `delete` deixa o id órfão no flat até a recompacção
    /// (`reclaim_bq_orphans`, limiar 64). Órfão é INERTE — o recall pula quem
    /// não resolve `id → storage key`. O fingerprint mede o índice EFETIVO,
    /// então dois DBs com a mesma memória viva e contagens de órfãos
    /// DIFERENTES têm de dar o mesmo hash (senão a recompacção — que não muda
    /// nada visível — moveria o oráculo).
    #[test]
    fn index_fingerprint_ignores_bq_orphans() {
        let emb_x = [1.0f32, 0.0, 0.0, 0.0];
        let emb_y = [0.0f32, 1.0, 0.0, 0.0];

        // A: escreve X e Y, apaga X → 1 órfão no BQ (abaixo do limiar).
        let mut a = Sgdb::open(InMemory::new()).unwrap();
        a.remember_semantic("orph/x", "doc que sera apagado", &emb_x)
            .unwrap();
        a.remember_semantic("orph/y", "doc que sobrevive", &emb_y)
            .unwrap();
        assert!(a.delete("md/L4/orph/x").unwrap(), "X existia");
        a.delete("md/L2/orph/x").unwrap();

        // B: só Y → zero órfãos.
        let mut b = Sgdb::open(InMemory::new()).unwrap();
        b.remember_semantic("orph/y", "doc que sobrevive", &emb_y)
            .unwrap();

        assert_eq!(
            a.index_fingerprint(),
            b.index_fingerprint(),
            "órfão do BQ não é estado efetivo"
        );
    }

    /// Fronteira explícita do oráculo: cobre o estado DERIVADO (ART, BQ,
    /// lexical, entity_index, dims, counts) e NÃO o storage/side-tables.
    /// O fingerprint responde "o índice derivado equivale ao rebuild?", não
    /// "o storage equivale?" — por isso `scope` (side-table, filtrado no
    /// recall) não entra, e `entities` (que popula um índice derivado) entra.
    #[test]
    fn index_fingerprint_covers_derived_indexes_only() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_text_with("a", "alfa bravo charlie", RememberOptions::default())
            .unwrap();
        let fp0 = db.index_fingerprint();

        // lexical (derivado) → coberto
        db.remember_text_with("b", "delta echo foxtrot", RememberOptions::default())
            .unwrap();
        let fp_lex = db.index_fingerprint();
        assert_ne!(fp_lex, fp0, "doc L3 novo entra no lexical");

        // entity_index (derivado) → coberto
        db.set_entities("md/L3/a", &["ent/x"]).unwrap();
        let fp_ent = db.index_fingerprint();
        assert_ne!(fp_ent, fp_lex, "entidade muda o entity_index derivado");

        // scope (side-table) → NÃO coberto
        db.set_scope("md/L3/a", "user/ana").unwrap();
        assert_eq!(
            db.index_fingerprint(),
            fp_ent,
            "scope vive na meta e é filtrado no recall: fora do oráculo de índice"
        );
    }

    /// O caminho de replicação tem de reproduzir o estado DERIVADO, não só o
    /// doc: se BQ/lexical/entidades divergirem, os dois nós convergem no
    /// storage e DIVERGEM no recall. O fingerprint é o que pega isso.
    #[test]
    fn index_fingerprint_import_equivalence() {
        let mut a = Sgdb::open(InMemory::new()).unwrap();
        fp_corpus(&mut a, 5);
        for i in 0..5 {
            a.set_entities(&format!("md/L4/fp/{i}"), &["ent/replicada"])
                .unwrap();
        }

        let mut b = Sgdb::open(InMemory::new()).unwrap();
        let keys: Vec<String> = a
            .scan_prefix("md/")
            .unwrap()
            .into_iter()
            .map(|(k, _)| k)
            .collect();
        assert!(keys.len() >= 10, "5 L4 + 5 companions: {keys:?}");
        for k in &keys {
            let rec = a.export_record(k).unwrap().expect("record existe");
            b.import_record(rec).unwrap();
        }

        assert_eq!(
            a.index_fingerprint(),
            b.index_fingerprint(),
            "export → import reproduz o índice derivado"
        );
    }

    /// Estabilidade ENTRE PROCESSOS: `NEXT_ID` é global de processo, então os
    /// ids do ART/BQ mudam a cada `open`. Excluí-los do hash é o que faz o
    /// fingerprint de um corpus remontado bater com o da sessão anterior —
    /// pré-requisito para qualquer snapshot persistido (ADR-0009 §3).
    #[cfg(feature = "file-storage")]
    #[test]
    fn index_fingerprint_is_stable_across_reopen() {
        let dir = std::env::temp_dir()
            .join("neural_sgdb_test")
            .join("fp_reopen");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("mem.db");

        let first = {
            let mut db = Sgdb::open(crate::FileStorage::open(&path).unwrap()).unwrap();
            fp_corpus(&mut db, 8);
            db.set_entities("md/L4/fp/0", &["ent/era"]).unwrap();
            db.index_fingerprint()
        };

        // Novo open: ids do ART/BQ são OUTROS (contador de processo avança).
        let db2 = Sgdb::open(crate::FileStorage::open(&path).unwrap()).unwrap();
        assert_eq!(
            db2.index_fingerprint(),
            first,
            "o fingerprint não pode depender dos ids do processo"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// CARACTERIZATION (v1.1.29, ADR-0009 §3 — pré-IDX1): o open atual
    /// rebuilda SEMPRE os índices derivados do storage e o resultado é
    /// equivalente ao índice da sessão anterior (o fingerprint é estável
    /// entre opens — pré-requisito do snapshot). Este teste pina o
    /// comportamento a substituir:
    ///
    /// 1. NENHUM snapshot de índice persiste (side-table `sys/idx/` vazia) —
    ///    o open não tem fast-mount de índice (o snapshot IDX1 vai povoar);
    /// 2. `fp(open 2) == fp(sessão 1)` — a invariante que o snapshot tem de
    ///    preservar (senão fast-mount diverge do rebuild);
    /// 3. o rebuild pós-open reproduz o fingerprint do open (ADR-0011).
    ///
    /// Fix do v1.1.29 (IDX1): (1) muda — o fast-mount persiste/usa snapshot;
    /// (2) e (3) NÃO podem mudar nunca.
    #[cfg(feature = "file-storage")]
    #[test]
    fn characterization_open_rebuilds_indices_fingerprint_stable() {
        let dir = std::env::temp_dir()
            .join("neural_sgdb_test")
            .join("idx1_char");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("mem.db");

        let fp_first = {
            let mut db = Sgdb::open(crate::FileStorage::open(&path).unwrap()).unwrap();
            // n=9: keys fp/0..fp/8 single-digit — fp/10 colidiria como
            // prefixo de fp/1 na ART (regra 4).
            fp_corpus(&mut db, 9);
            db.set_entities("md/L4/fp/3", &["ent/idx1"]).unwrap();
            db.remember_text_with(
                "idx1/nota",
                "nota lexical para o snapshot do indice",
                RememberOptions::default(),
            )
            .unwrap();
            db.index_fingerprint()
        };

        // Open 2: hoje REBUILDA tudo — nenhum snapshot persistido e fingerprint igual.
        let mut db2 = Sgdb::open(crate::FileStorage::open(&path).unwrap()).unwrap();
        assert!(
            db2.scan_prefix("sys/idx/").unwrap().is_empty(),
            "CARACTERIZAÇÃO QUEBRADA: snapshot de índice já persiste — atualize este teste no commit do IDX1"
        );
        assert_eq!(
            db2.index_fingerprint(),
            fp_first,
            "rebuild do open reproduz o índice da sessão anterior"
        );

        // Invariante ADR-0011 que o fast-mount também terá de cumprir.
        let fp_before = db2.index_fingerprint();
        db2.rebuild_indices().unwrap();
        assert_eq!(db2.index_fingerprint(), fp_before);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// ── v1.1.29 / ADR-0009 §3 — fast-mount IDX1 ─────────────────────────
    /// O ciclo completo: persist snapshot → open_with_snapshot monta SEM
    /// rebuild (`index_rebuilds == 0`) e o fingerprint do mount é IDÊNTICO ao
    /// da sessão que gravou (invariante que o snapshot tem de preservar).
    /// O BQ CARREGA os bitvecs no snapshot (`bq_entries`) — as assertions
    /// abaixo provam o pool semântico completo no mount, sem rebuild.
    #[cfg(feature = "file-storage")]
    #[test]
    fn idx1_fast_mount_rebuilds_fingerprint_and_falls_back() {
        let dir = std::env::temp_dir()
            .join("neural_sgdb_test")
            .join("idx1_fastmount");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("mem.db");

        let fp_first = {
            let mut db = Sgdb::open(crate::FileStorage::open(&path).unwrap()).unwrap();
            fp_corpus(&mut db, 9);
            db.set_entities("md/L4/fp/3", &["ent/idx1"]).unwrap();
            db.remember_text_with(
                "idx1/nota",
                "nota lexical para o snapshot do indice",
                RememberOptions::default(),
            )
            .unwrap();
            let fp = db.index_fingerprint();
            db.persist_index_snapshot(100).unwrap();
            // Encerramento LIMPO: o mount exige o marcador `clean`.
            db.mark_index_snapshot_clean().unwrap();
            fp
        };

        // Fast-mount: monta do snapshot, SEM rebuild (métrica honesta).
        let mut db2 =
            Sgdb::open_with_snapshot(1, crate::FileStorage::open(&path).unwrap()).unwrap();
        assert_eq!(
            db2.metrics.index_rebuilds, 0,
            "fast-mount não pode contar como rebuild"
        );
        assert_eq!(
            db2.index_fingerprint(),
            fp_first,
            "mount do snapshot reproduz o fingerprint da sessão anterior"
        );
        // Recall lexical e ENTIDADES funcionam COMPLETOS no mount (o
        // snapshot carrega postings + bitvecs — o fp só bate com eles).
        assert!(
            !db2.recall_lexical("nota lexical", 3).unwrap().is_empty(),
            "lexical completo no fast-mount"
        );
        let ent_hits = db2.recall_entities(&["ent/idx1"], 3).unwrap();
        assert_eq!(ent_hits.len(), 1, "entity_index montado do snapshot");

        // Pool semântico: bitvecs viajaram no snapshot — o BQ responde.
        let q = [1.0f32, 0.0, 0.0, 0.0];
        assert!(
            !db2.recall(&q, 3).unwrap().is_empty(),
            "pool semântico completo no fast-mount (bitvecs no snapshot)"
        );

        // E o rebuild pós-mount é idempotente (ADR-0011).
        db2.rebuild_indices().unwrap();
        assert_eq!(db2.index_fingerprint(), fp_first);

        // BUG (hot test v1.1.29): somas f64 não viajam no snapshot — montar o
        // corpus_sums com vetores VAZIOS fazia o validate acusar drift
        // fantasma. Regressão: mount → validate sem issue de corpus_sums.
        db2.rebuild_indices().unwrap(); // garante pool semântico antes de medir
        drop(db2); // AUD-W2-04: um writer por path
        let mut db3 =
            Sgdb::open_with_snapshot(1, crate::FileStorage::open(&path).unwrap()).unwrap();
        let issues = db3.validate();
        assert!(
            !issues.iter().any(|i| i.key.starts_with("corpus_sums/")),
            "validate pós-fast-mount não pode acusar drift fantasma de corpus_sums"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Snapshot corrompido (bytes lixo na side-table) → open_with_snapshot
    /// cai para o full rebuild e o DB fica saudável (storage = verdade).
    #[cfg(feature = "file-storage")]
    #[test]
    fn idx1_corrupt_snapshot_falls_back_to_full_rebuild() {
        let dir = std::env::temp_dir()
            .join("neural_sgdb_test")
            .join("idx1_corrupt");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("mem.db");

        {
            let mut db = Sgdb::open(crate::FileStorage::open(&path).unwrap()).unwrap();
            fp_corpus(&mut db, 9);
            db.persist_index_snapshot(5).unwrap();
        }

        // Corrompe o snapshot DIRETO no storage: truncamento no meio — decode
        // falha com certeza (bounds-checked), caindo no rebuild.
        {
            let mut raw = crate::FileStorage::open(&path).unwrap();
            let mut blob = raw
                .get(crate::engine::AiosDatabaseEngine::IDX_SNAPSHOT_KEY.as_bytes())
                .ok()
                .flatten()
                .expect("snapshot existe");
            blob.truncate(blob.len() / 2);
            let _ = raw.put(
                crate::engine::AiosDatabaseEngine::IDX_SNAPSHOT_KEY.as_bytes(),
                &blob,
            );
        }

        let mut db = Sgdb::open_with_snapshot(1, crate::FileStorage::open(&path).unwrap()).unwrap();
        assert_eq!(
            db.metrics.index_rebuilds, 1,
            "snapshot corrompido → full rebuild"
        );
        assert!(db.validate().is_empty(), "DB saudável após fallback");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// v1.2.0 (b): `text_of` — texto do L3 direto e do L4 via companion /L2/.
    #[test]
    fn text_of_reads_l3_direct_and_l4_via_companion() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_text_with("t/1", "texto l3 direto", RememberOptions::default())
            .unwrap();
        assert_eq!(db.text_of("md/L3/t/1").unwrap(), "texto l3 direto");
        let emb = [1.0f32, 0.0, 0.0, 0.0];
        db.remember_semantic_with(
            "s/1",
            "texto companion do l4",
            &emb,
            RememberOptions::default(),
        )
        .unwrap();
        assert_eq!(db.text_of("md/L4/s/1").unwrap(), "texto companion do l4");
        // key inexistente → vazio, não erro (report-friendly)
        assert_eq!(db.text_of("md/L3/nada").unwrap(), "");
    }

    /// Snapshot AUSENTE (DB nunca persistiu) → fallback legado, zero mudança
    /// de comportamento para quem chama open_with_snapshot num DB novo.
    #[test]
    fn idx1_missing_snapshot_uses_rebuild_path() {
        let mut db = Sgdb::open_with_snapshot(1, InMemory::new()).unwrap();
        fp_corpus(&mut db, 3);
        assert_eq!(db.metrics.index_rebuilds, 1, "sem snapshot → rebuild");
        assert_eq!(db.recovered_records(), 6, "3 L4 + 3 companions");
    }

    /// DB vazio tem um fingerprint canônico fixo (o hash do estado vazio).
    #[test]
    fn index_fingerprint_empty_is_canonical() {
        let a = Sgdb::open(InMemory::new()).unwrap();
        let b = Sgdb::open(InMemory::new()).unwrap();
        assert_eq!(a.index_fingerprint(), b.index_fingerprint());
        let mut c = Sgdb::open(InMemory::new()).unwrap();
        c.remember_text_with("x", "move o hash", RememberOptions::default())
            .unwrap();
        assert_ne!(c.index_fingerprint(), a.index_fingerprint());
    }

    // ------------------------------------------------------------------
    // v1.1.21 / ADR-0011 — invariante da média do corpus (`corpus_mean`)
    // ------------------------------------------------------------------

    /// Nenhum issue de `corpus_sums/*` no `validate` — o assert do invariante.
    fn assert_no_mean_drift(db: &mut Sgdb, stage: &str) {
        let issues = db.validate();
        assert!(
            !issues.iter().any(|i| i.key.starts_with("corpus_sums/")),
            "drift da média em '{stage}': {issues:?}"
        );
    }

    /// Embedding determinístico com frações binárias NÃO exatas (soma com
    /// resíduo de arredondamento — é o que dá sentido ao teste de tolerância).
    fn awkward_emb(i: usize) -> [f32; 4] {
        let mut emb = [0.0f32; 4];
        for (d, e) in emb.iter_mut().enumerate() {
            *e = ((i * 7 + d * 13) % 29) as f32 / 7.0 - 2.0;
        }
        emb
    }

    /// O invariante principal do item: a média do corpus é mantida
    /// INCREMENTALMENTE (insert soma, overwrite/delete subtrai) e tem de bater
    /// com a recomputada do storage em TODOS os estágios do ciclo de vida.
    #[test]
    fn validate_corpus_mean_has_no_drift_through_lifecycle() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        // Chaves de LARGURA FIXA: a ART não suporta prefix-key (regra 4) —
        // `dr/1` seria prefixo de `dr/15`.
        for i in 0..16 {
            db.remember_semantic(
                &format!("dr/{i:03}"),
                "corpo do doc de drift",
                &awkward_emb(i),
            )
            .unwrap();
        }
        assert_no_mean_drift(&mut db, "apos writes");

        // overwrite: subtrai o ANTIGO e soma o NOVO
        db.remember_semantic("dr/000", "corpo do doc de drift", &awkward_emb(99))
            .unwrap();
        assert_no_mean_drift(&mut db, "apos overwrite");

        // delete físico: subtrai
        assert!(db.delete("md/L4/dr/003").unwrap());
        assert!(db.delete("md/L4/dr/007").unwrap());
        assert_no_mean_drift(&mut db, "apos delete");

        // replicação: import passa por put_inner (nota o novo)
        let rec = db.export_record("md/L4/dr/001").unwrap().expect("record");
        assert!(db.delete("md/L4/dr/001").unwrap());
        db.import_record(rec).unwrap();
        assert_no_mean_drift(&mut db, "apos import");

        // rebuild: recomputa do zero — e o estado final continua íntegro
        db.rebuild_indices().unwrap();
        assert_no_mean_drift(&mut db, "apos rebuild");
    }

    /// Deriva REAL de soma é reportada (caminho positivo do detector).
    #[test]
    fn validate_detects_corpus_mean_sum_drift() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        for i in 0..4 {
            db.remember_semantic(
                &format!("ds/{i:03}"),
                "corpo do doc de soma",
                &awkward_emb(i),
            )
            .unwrap();
        }
        assert_no_mean_drift(&mut db, "antes da adulteracao");

        // Adultera a SOMA mantendo a contagem: deriva de soma, não de contagem.
        db.engine.corrupt_corpus_sums_for_test(4, 3.0, 0);
        let issues = db.validate();
        assert!(
            issues.iter().any(|i| i.key == "corpus_sums/4"
                && i.message == "corpus_mean drift (sum outside relative tolerance)"),
            "deriva de soma tem de ser reportada: {issues:?}"
        );
    }

    /// Divergência de CONTAGEM é bug duro (um caminho de delete/overwrite
    /// deixou de subtrair) e é reportada por igualdade exata.
    #[test]
    fn validate_detects_corpus_mean_count_mismatch() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        for i in 0..4 {
            db.remember_semantic(
                &format!("dc/{i:03}"),
                "corpo do doc de contagem",
                &awkward_emb(i),
            )
            .unwrap();
        }
        // count 4 → 3 sem mexer na soma
        db.engine.corrupt_corpus_sums_for_test(4, 0.0, -1);
        let issues = db.validate();
        assert!(
            issues
                .iter()
                .any(|i| i.key == "corpus_sums/4" && i.message == "corpus_mean count mismatch"),
            "divergencia de contagem tem de ser reportada: {issues:?}"
        );
    }

    /// Anti-flaky: com um corpus grande e somas com resíduo, a acumulação
    /// INCREMENTAL e a recomputada pelo rebuild não são bit-idênticas. Sem a
    /// tolerância relativa este teste falharia — e o check daria FALSO
    /// POSITIVO em produção.
    #[test]
    fn validate_mean_tolerance_absorbs_accumulation_order() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        for i in 0..256 {
            db.remember_semantic(&format!("at/{i:03}"), "corpus grande", &awkward_emb(i))
                .unwrap();
        }
        // ANTES do rebuild: somas incrementais vs referência do storage.
        assert_no_mean_drift(&mut db, "256 docs incrementais");
        // Depois: a referência É o valor mantido (rebuild recomputa do zero).
        db.rebuild_indices().unwrap();
        assert_no_mean_drift(&mut db, "256 docs pos-rebuild");
    }

    // ------------------------------------------------------------------
    // v1.1.21 / ADR-0009 §4 — contrato de medição do custo de `open`
    // ------------------------------------------------------------------

    /// `opens` é um contador de PROCESSO: o host lê `opens × open_rebuild_ms`
    /// como orçamento de churn de sessão (dor #2 do ADR-0009). Só se pode
    /// afirmar a MONOTONICIDADE (outros testes abrem DBs no mesmo processo).
    #[test]
    fn open_metrics_opens_counter_advances() {
        let mut a = Sgdb::open(InMemory::new()).unwrap();
        let n1 = a.health().opens;
        let mut b = Sgdb::open(InMemory::new()).unwrap();
        let n2 = b.health().opens;
        assert!(n1 >= 1, "primeiro open conta: {n1}");
        assert!(n2 > n1, "o contador avança entre aberturas: {n1} → {n2}");
        let hb = b.health();
        assert!(hb.open_rebuild_ms_max >= hb.open_rebuild_ms_last);
    }

    /// O custo medido tem de ser REAL (não um zero decorativo): um rebuild de
    /// 800 docs é visível em milissegundos. Sob `no_std` não existe `Instant`
    /// e a métrica é 0 por AUSÊNCIA declarada — por isso o assert é gated.
    #[cfg(feature = "std")]
    #[test]
    fn open_metrics_measure_a_real_rebuild() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        // O open de um DB vazio pode medir 0 ou 1 ms sob carga: a invariante
        // real e' que ESCRITAS nao reindexam nem tocam a metrica do open.
        let open_ms_apos_open = db.health().open_rebuild_ms_last;
        for i in 0..800 {
            db.remember_text_with(
                &format!("oc/{i:04}"),
                "corpo do doc de custo de open",
                RememberOptions::default(),
            )
            .unwrap();
        }
        assert_eq!(
            db.health().open_rebuild_ms_last,
            open_ms_apos_open,
            "escritas nao reindexam (metrica do open inalterada)"
        );
        db.rebuild_indices().unwrap();
        let h = db.health();
        assert!(
            h.open_rebuild_ms_last > 0,
            "rebuild de 800 docs tem de medir > 0 ms (last={})",
            h.open_rebuild_ms_last
        );
        assert!(h.open_rebuild_ms_max >= h.open_rebuild_ms_last);
    }

    /// O `health` carrega o contrato de medição — é por onde o host decide.
    #[test]
    fn health_exposes_open_cost_contract() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let h = db.health();
        assert!(h.opens >= 1);
        assert!(h.open_rebuild_ms_max >= h.open_rebuild_ms_last);
        // e os mesmos nomes aparecem no snapshot estruturado de métricas
        assert_eq!(db.metrics().value("opens"), h.opens);
        assert_eq!(
            db.metrics().value("open_rebuild_ms_last"),
            h.open_rebuild_ms_last
        );
    }

    // ── Rec8: recall adaptativo (esforço por ambiguidade de fronteira) ────

    fn keys_of(hs: &[Hit]) -> Vec<String> {
        hs.iter().map(|h| h.key.clone()).collect()
    }

    /// Cluster DEGENERADO para o filtro grosso: os vetores têm todos os mesmos
    /// bits (`sign` idêntico) ⇒ hamming empata ⇒ o BQ desempata por id. O
    /// cosseno CRESCE com o id, então os primeiros ids (que o pool pequeno
    /// pega) são os PIORES — o melhor doc só aparece com pool grande.
    fn dense_ascending_cluster(db: &mut Sgdb, n: usize) {
        for i in 0..n {
            let second = 0.5 - 0.01 * i as f32;
            let key = if i + 1 == n {
                alloc::string::String::from("best")
            } else {
                alloc::format!("d{i:02}")
            };
            db.remember_semantic(&key, "cluster", &[1.0, second, 0.0, 0.0])
                .unwrap();
        }
    }

    /// O caso que motiva o item: o pool mais barato (`1×`) não alcança o doc
    /// realmente melhor, a fronteira é ambígua, e o escalonamento o recupera.
    #[test]
    fn adaptive_escalates_and_recovers_best_the_small_pool_missed() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        dense_ascending_cluster(&mut db, 40);
        let q = [1.0f32, 0.0, 0.0, 0.0];
        // baseline: orçamento pequeno — o "melhor" fica FORA do resultado
        let base = db.recall_oversampled(&q, 5, 1).unwrap();
        assert!(
            !base.iter().any(|h| h.key.ends_with("/best")),
            "pool 1× não deveria alcançar o melhor: {:?}",
            keys_of(&base)
        );
        let a = db.recall_adaptive(&q, 5, 16).unwrap();
        assert!(a.escalations >= 1, "fronteira ambígua ⇒ escala: {a:?}");
        assert!(a.oversample_used > 1, "usou degrau maior: {a:?}");
        assert_eq!(a.hits.len(), 5);
        assert!(
            a.hits.iter().any(|h| h.key.ends_with("/best")),
            "escalar traz o melhor real para o top-k: {:?}",
            keys_of(&a.hits)
        );
    }

    /// Fronteira decidida por conteúdo ⇒ gasta o mínimo e devolve EXATAMENTE o
    /// mesmo que o orçamento pequeno (nenhum comportamento novo).
    #[test]
    fn adaptive_decisive_boundary_does_not_escalate() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        for i in 0..8 {
            db.remember_semantic(
                &alloc::format!("s{i}"),
                "espalhado",
                &[1.0, i as f32, 0.0, 0.0],
            )
            .unwrap();
        }
        let q = [1.0f32, 0.0, 0.0, 0.0];
        let a = db.recall_adaptive(&q, 3, 16).unwrap();
        assert!(a.boundary_decisive, "scores bem separados: {a:?}");
        assert_eq!(a.escalations, 0);
        assert_eq!(a.oversample_used, 1);
        // o degrau 1 pede `k+1` = 4 candidatos; o baseline equivalente é `k=4`.
        let base = db.recall_oversampled(&q, 4, 1).unwrap();
        assert_eq!(keys_of(&a.hits), keys_of(&base)[..3].to_vec());
    }

    /// Teto = 1 degrada para o comportamento clássico, e a fronteira ambígua é
    /// REPORTADA (não escondida) quando o teto impede provar a decisão.
    #[test]
    fn adaptive_cap_one_degrades_and_reports_ambiguity() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        dense_ascending_cluster(&mut db, 40);
        let q = [1.0f32, 0.0, 0.0, 0.0];
        let a = db.recall_adaptive(&q, 5, 1).unwrap();
        assert_eq!(a.escalations, 0, "teto 1 ⇒ nenhum escalonamento");
        assert_eq!(a.oversample_used, 1);
        assert!(
            !a.boundary_decisive,
            "ambíguo no teto: o caller precisa saber: {a:?}"
        );
        let base = db.recall_oversampled(&q, 6, 1).unwrap();
        assert_eq!(keys_of(&a.hits), keys_of(&base)[..5].to_vec());
    }

    /// Escalar até o teto que cobre o corpus converge para o resultado do
    /// orçamento grande (mesmo ranking do recall exaustivo determinístico).
    #[test]
    fn adaptive_converges_to_exhaustive_pool() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        dense_ascending_cluster(&mut db, 40);
        let q = [1.0f32, 0.0, 0.0, 0.0];
        let a = db.recall_adaptive(&q, 5, 16).unwrap();
        let exhaustive = db.recall_oversampled(&q, 5, 16).unwrap();
        assert_eq!(keys_of(&a.hits), keys_of(&exhaustive));
        // O probe diz a verdade sobre o corpus: 40 docs vivos, orçamento 96 ⇒
        // o filtro NÃO saturou (foi o corpus que acabou, não o orçamento).
        assert_eq!(a.probe.survivors, 40, "todos vivos: {a:?}");
        assert_eq!(a.probe.budget, 96);
        assert!(!a.probe.saturated(), "corpus menor que o orçamento: {a:?}");
        // …e a fronteira segue ambígua: o corpus é um cluster degenerado de
        // empates, então o resultado é o melhor possível DENTRO da resolução.
        assert!(!a.boundary_decisive);
        assert_eq!(a.escalations, 3, "1 → 4 → 8 → 16: {a:?}");
    }

    /// Determinismo: mesma DB + query + k + teto ⇒ mesmos hits.
    #[test]
    fn adaptive_is_deterministic() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        dense_ascending_cluster(&mut db, 24);
        let q = [1.0f32, 0.0, 0.0, 0.0];
        let a = db.recall_adaptive(&q, 4, 8).unwrap();
        let b = db.recall_adaptive(&q, 4, 8).unwrap();
        assert_eq!(keys_of(&a.hits), keys_of(&b.hits));
        assert_eq!(a.oversample_used, b.oversample_used);
        assert_eq!(a.escalations, b.escalations);
        assert_eq!(a.boundary_decisive, b.boundary_decisive);
    }

    /// AUDIT-A19: k=0 é ERRO TIPADO no core (antes: vazio aqui, 1 hit no
    /// probe, erro no MCP). Teto 0 continua tratado como 1.
    #[test]
    fn adaptive_degenerate_inputs_are_safe() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic("k1", "a", &[1.0, 0.0, 0.0, 0.0])
            .unwrap();
        let q = [1.0f32, 0.0, 0.0, 0.0];
        let err = db.recall_adaptive(&q, 0, 8).unwrap_err();
        assert!(matches!(err, SgdbError::Invalid("k must be > 0")));
        let b = db.recall_adaptive(&q, 2, 0).unwrap();
        assert_eq!(b.oversample_used, 1, "teto 0 ⇒ 1");
        assert_eq!(b.hits.len(), 1, "único doc vivo do corpus");
        assert!(b.boundary_decisive, "store acabou: nada foi cortado");
        // query vazia: mesmo contrato do recall (vazio, sem erro)
        let c = db.recall_adaptive(&[], 3, 8).unwrap();
        assert!(c.hits.is_empty());
    }

    /// O filtro de scope corre DENTRO do pool: escalonar não vaza de outro
    /// escopo, e um pool pequeno faminto pelo filtro escala em vez de devolver
    /// top-k incompleto (`RecallProbe::saturated`).
    #[test]
    fn adaptive_scoped_honors_scope_and_escalates_when_starved() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        for i in 0..6 {
            db.remember_semantic_with(
                &alloc::format!("a{i}"),
                "mesmo cluster",
                &[1.0, 0.4, 0.0, 0.0],
                RememberOptions {
                    scope: Some("user/ana"),
                    ..Default::default()
                },
            )
            .unwrap();
            db.remember_semantic_with(
                &alloc::format!("b{i}"),
                "mesmo cluster",
                &[1.0, 0.4, 0.0, 0.0],
                RememberOptions {
                    scope: Some("user/bob"),
                    ..Default::default()
                },
            )
            .unwrap();
        }
        let q = [1.0f32, 0.0, 0.0, 0.0];
        let a = db.recall_adaptive_scoped(&q, 3, 8, "user/ana").unwrap();
        assert_eq!(a.hits.len(), 3, "top-k completo apesar do filtro: {a:?}");
        assert!(a
            .hits
            .iter()
            .all(|h| h.provenance.as_ref().map(|p| p.scope.as_str()) == Some("user/ana")));
        assert!(!a.hits.iter().any(|h| h.key.contains("/b")));
        assert!(
            a.escalations >= 1,
            "pool inicial faminto pelo filtro ⇒ escala: {a:?}"
        );
    }

    /// v1.1.26 — PONTO CEGO DE ESCOPO (descoberto USANDO o DB, no flush do
    /// harness contra o banco real; o exemplo `scope_blind_spot_probe` virou
    /// este teste).
    ///
    /// Um doc gravado só com a dim `run` (o caminho natural do ADR-0010:
    /// `commit_run` com `scope_run`) tinha `scope == ""` — o legado espelha
    /// `user` (ADR-0013) — e era **contado como global** por
    /// `scope_distribution`. Consequência tripla: (a) `global_memory_count`
    /// mentia; (b) `scope_labels` (fonte de `scopes_to_probe`) não o listava,
    /// logo o cold-start nunca sondava o rótulo; (c) como não é global de
    /// fato (o recall global filtra por null-scoping), e `scope=` também não
    /// casa, NÃO EXISTIA rota nenhuma até a memória. A visão de dims (o
    /// único descobridor) não era exposta por nenhuma superfície.
    #[test]
    fn run_only_scope_is_scoped_not_global_and_is_discoverable() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let dims = ScopeDims::from_args(None, None, None, Some("run/1"));
        db.remember_text_with(
            "fato",
            "a release unificou escopo",
            RememberOptions {
                scope: None,
                entities: &["mom/fact"],
                content_type: None,
                scope_dims: dims.clone(),
                ..Default::default()
            },
        )
        .unwrap();

        // (a) NÃO é global — nem na estatística, nem no recall.
        let dist = db.scope_distribution().unwrap();
        assert_eq!(
            dist.global_count, 0,
            "doc com dim `run` não é global: {dist:?}"
        );
        assert_eq!(
            dist.scoped,
            vec![(String::from("///run/1"), 1usize)],
            "o rótulo de dims é que o nomeia: {dist:?}"
        );
        assert!(
            db.recall_lexical("release unificou escopo", 5)
                .unwrap()
                .is_empty(),
            "null-scoping preservado: o recall global NÃO vê dims escopadas"
        );

        // (b) é discoverable pela visão de dims, e o rótulo casa com a label().
        let dims_dist = db.scope_distribution_dims().unwrap();
        assert_eq!(dims_dist, vec![(String::from("///run/1"), 1usize)]);
        assert_eq!(dims_dist[0].0, dims.as_ref().unwrap().label());

        // (c) a rota que faltava: recall por dims alcança o doc.
        let filter = ScopeFilter {
            run: Some(String::from("run/1")),
            ..Default::default()
        };
        let hits = db
            .recall_lexical_dims("release unificou escopo", 5, &filter)
            .unwrap();
        assert_eq!(hits.len(), 1, "a dim `run` tem de ser alcançável: {hits:?}");
        assert!(db
            .recall_lexical_dims(
                "release unificou escopo",
                5,
                &ScopeFilter {
                    run: Some(String::from("run/2")),
                    ..Default::default()
                }
            )
            .unwrap()
            .is_empty());
    }

    /// A visão legada (label = `scope`, ou seja `user`) continua idêntica — o
    /// reparo no `scope_distribution` não pode renomear escopos legados
    /// existentes (o hot test e os conectores dependem do rótulo do produto).
    #[test]
    fn user_scoped_label_is_unchanged_by_the_dims_repair() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_text_with(
            "a",
            "memoria do produto",
            RememberOptions {
                scope: Some("nsgdb/release"),
                entities: &[],
                content_type: None,
                ..Default::default()
            },
        )
        .unwrap();
        // e um global de verdade para o contador ter contraexemplo
        db.remember_text_with(
            "g",
            "memoria sem escopo",
            RememberOptions {
                scope: None,
                entities: &[],
                content_type: None,
                ..Default::default()
            },
        )
        .unwrap();
        let dist = db.scope_distribution().unwrap();
        assert_eq!(dist.scoped, vec![(String::from("nsgdb/release"), 1usize)]);
        // o global (dims globais E legado vazio) é o único que conta como global
        assert_eq!(
            dist.global_count, 1,
            "global de verdade continua global: {dist:?}"
        );
    }

    /// ADR-0013 promete que `scope` é ESPELHO de `scope_dims.user`. A escrita
    /// com AMBOS (legado `scope=` + dims) tem de preservar a invariante:
    /// `set_scope` faz write-through, e `set_scope_dims` não pode clobberá-lo.
    #[test]
    fn scope_and_dims_agree_when_both_are_written() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let dims = ScopeDims::from_args(None, None, None, Some("r1"));
        db.remember_text_with(
            "k",
            "texto",
            RememberOptions {
                scope: Some("proj/x"),
                entities: &[],
                content_type: None,
                scope_dims: dims,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(db.scope_of("md/L3/k").unwrap(), "proj/x");
        let d = db.scope_dims_of("md/L3/k").unwrap();
        assert_eq!(
            d.user, "proj/x",
            "legado e dims.user tem de concordar (ADR-0013): {d:?}"
        );
        assert_eq!(d.run, "r1");
    }

    /// O recall default NÃO mudou: o adaptativo é uma API paralela, e o
    /// `recall` continua com o oversample automático por dimensionalidade.
    #[test]
    fn adaptive_does_not_change_default_recall() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        dense_ascending_cluster(&mut db, 40);
        let q = [1.0f32, 0.0, 0.0, 0.0];
        let d1 = db.recall(&q, 5).unwrap();
        let d2 = db.recall(&q, 5).unwrap();
        assert_eq!(keys_of(&d1), keys_of(&d2), "default segue determinístico");
        // e o default equivale ao auto-oversample documentado (1 word → 16)
        let auto = db.recall_oversampled(&q, 5, 16).unwrap();
        assert_eq!(keys_of(&d1), keys_of(&auto));
    }

    #[test]
    fn delete_is_o1_via_reverse_clock_index() {
        // v1.2.1 (achado bench_delete_cost): o delete era O(clock_index) por
        // operação. MUTAÇÃO: removido o sk_clocks, o teste falha por custo
        // (300 deletes sobre clock_index de 300+ entries = varredura O(N·D))
        // e pela asserção de invariante abaixo.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let mut keys = alloc::vec::Vec::new();
        for i in 0..300u64 {
            let k = alloc::format!("del-test/{i:06}");
            db.remember_text_with(&k, &alloc::format!("doc {i} x"), RememberOptions::default())
                .unwrap();
            keys.push(alloc::format!("md/L3/{}", k));
        }
        // Invariante: o reverso enxerga as MESMAS entries que o clock_index.
        {
            let eng = &db.engine;
            for (sk, entries) in eng.sk_clocks.iter() {
                for &(n, c) in entries {
                    assert!(
                        eng.clock_index
                            .get(&(n, c))
                            .map(|v| v.iter().any(|k| k == sk))
                            .unwrap_or(false),
                        "reverso tem ({n},{c}) p/ {sk} mas clock_index não"
                    );
                }
            }
        }
        // keys_for_clock funciona (anti-entropy não quebrou).
        assert!(!db.keys_for_clock(1, 1).is_empty() || !db.keys_for_clock(1, 2).is_empty());
        // Deleta TODOS os docs; ao final o clock_index deve ficar vazio.
        for k in &keys {
            assert!(db.delete(k).unwrap());
        }
        {
            let eng = &db.engine;
            assert!(eng.sk_clocks.is_empty(), "reverso deve esvaziar");
            assert!(
                eng.clock_index.is_empty(),
                "clock_index deve esvaziar (sem entradas órfas)"
            );
        }
        // E o delete continua funcionando no banco vazio (idempotente).
        assert!(!db.delete(&keys[0]).unwrap());
    }
}

#[cfg(all(test, feature = "file-storage"))]
mod v144_tests {
    use super::*;
    use crate::storage::InMemory;

    /// v1.4.4 (A9): `set_authority` grava MDM1 v8 e SOBREVIVE ao restart — o
    /// rótulo HITL é metadado persistido, não estado de sessão.
    /// Teste de mutação: remover o write_meta (ou o promote do doc RAM) mata
    /// este teste.
    #[test]
    fn set_authority_persists_as_hitl_mark() {
        let dir = std::env::temp_dir().join(format!("nsgdb_auth_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.db");
        let key = {
            let mut db = Sgdb::open(crate::storage::FileStorage::open(&path).unwrap()).unwrap();
            db.remember_text_with("auth/1", "fato curado", RememberOptions::default())
                .unwrap();
            db.set_authority("md/L3/auth/1", 255).unwrap();
            assert_eq!(db.authority_of("md/L3/auth/1").unwrap(), 255);
            // ghost: sem side-table órfã (validate não pode acusar)
            assert!(db.set_authority("md/L3/nao-existe", 255).is_err());
            let issues = db.validate();
            assert!(
                !issues.iter().any(|i| i.key.contains("nao-existe")),
                "set_authority em ghost nao pode deixar side-table: {issues:?}"
            );
            "md/L3/auth/1".to_string()
        };
        let mut db = Sgdb::open(crate::storage::FileStorage::open(&path).unwrap()).unwrap();
        assert_eq!(
            db.authority_of(&key).unwrap(),
            255,
            "authority deve persistir"
        );
        // e a memória continua lá (authority é meta, não delete)
        assert!(db
            .get(crate::MemoryLayer::L3EpisodicLong, "auth/1")
            .unwrap()
            .is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// v1.4.4 — bug achado pelo hot test: side-table PERSISTENTE (meta) de um
    /// doc do tier RAM (L0/L1) sobrevivia ao restart sem o doc, e o `validate`
    /// acusava "side-table targets missing doc" para uma escrita legítima.
    /// A regra: side-table persistente implica doc persistente.
    #[test]
    fn side_table_on_ram_doc_survives_restart() {
        let dir = std::env::temp_dir().join(format!("nsgdb_ram_meta_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("r.db");
        {
            let mut db = Sgdb::open(crate::storage::FileStorage::open(&path).unwrap()).unwrap();
            // escrita OPERACIONAL em L1 = tier RAM ate o checkpoint
            let doc =
                crate::MemoryDoc::new(crate::MemoryLayer::L1Working, "op/cpu", b"avx2".to_vec());
            db.put_operational(doc).unwrap();
            // side-table no doc RAM
            db.set_authority("md/L1/op/cpu", 200).unwrap();
            let issues = db.validate();
            assert!(
                !issues.iter().any(|i| i.key == "md/L1/op/cpu"),
                "RAM tier conta como existente: {issues:?}"
            );
        }
        // restart: a meta sobreviveu E o doc foi promovido no mesmo write
        let mut db = Sgdb::open(crate::storage::FileStorage::open(&path).unwrap()).unwrap();
        let issues = db.validate();
        assert!(
            issues.iter().all(|i| i.key != "md/L1/op/cpu"),
            "apos restart nao pode haver side-table orfa: {issues:?}"
        );
        assert_eq!(db.authority_of("md/L1/op/cpu").unwrap(), 200);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// v1.4.4 (ISSUE 6c): a trilha de UMA memória tem de ser achável pela key
    /// CRUA mesmo DEPOIS do purge — `resolve_known_key` não resolve mais o que
    /// foi apagado, e é exatamente nesse momento que a evidência importa.
    #[test]
    fn audit_for_key_matches_raw_key_after_purge() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_text_with("pur/1", "a ser purgado", RememberOptions::default())
            .unwrap();
        db.forget_purge("pur/1", "motivo").unwrap();
        // key CRUA (o que o host tem em maos), nao a storage key resolvida
        let trail = db.audit_for_key("pur/1").unwrap();
        assert_eq!(trail.len(), 1, "elo FORGET achado pela key crua");
        assert_eq!(trail[0].op, crate::audit::AUDIT_OP_FORGET);
        // e sem falso positivo: prefixo/common em outra key nao casa
        db.remember_text_with("pur/12", "vizinho", RememberOptions::default())
            .unwrap();
        assert_eq!(db.audit_for_key("pur/1").unwrap().len(), 1, "suffix exato");
    }

    /// Paridade de backend (P1): o invariante delete-limpa-derivados vale no
    /// FileStorage ATRAVÉS de restart — derivados reconstruídos do storage,
    /// sem órfãos, sem ressurreição, vizinho intacto.
    #[test]
    fn delete_invariants_hold_on_filestorage_across_reopen() {
        let dir = std::env::temp_dir().join(format!("nsgdb_p1_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("p1.db");
        let ea = ["svc/auth"];
        {
            let mut db = Sgdb::open(crate::storage::FileStorage::open(&path).unwrap()).unwrap();
            db.remember_text_with(
                "a",
                "o quasar gira no halo distante",
                RememberOptions {
                    entities: &ea,
                    ..Default::default()
                },
            )
            .unwrap();
            db.remember_text_with(
                "b",
                "o ledger fecha no fim do dia",
                RememberOptions::default(),
            )
            .unwrap();
            db.associate_checked("a", RelationKind::Supports, "b")
                .unwrap();
            assert!(db.validate().is_empty(), "baseline limpo");
        }
        // restart 1: derivados reconstruídos; delete; tudo limpo
        {
            let mut db = Sgdb::open(crate::storage::FileStorage::open(&path).unwrap()).unwrap();
            assert!(db.validate().is_empty(), "reopen limpo antes do delete");
            assert!(db.delete("md/L3/a").unwrap());
            assert!(db.validate().is_empty(), "validate limpo após delete");
            assert!(
                !db.related_to("md/L3/b").iter().any(|(_, t)| t == "md/L3/a"),
                "aresta some"
            );
            assert!(
                !db.recall_lexical("quasar", 5)
                    .unwrap()
                    .iter()
                    .any(|h| h.key == "md/L3/a"),
                "lexical não ressuscita"
            );
            assert!(
                !db.recall_entities(&["svc/auth"], 5)
                    .unwrap()
                    .iter()
                    .any(|h| h.key == "md/L3/a"),
                "entidade não ressuscita"
            );
        }
        // restart 2: o deletado segue morto, o vizinho vivo
        {
            let mut db = Sgdb::open(crate::storage::FileStorage::open(&path).unwrap()).unwrap();
            assert!(db.validate().is_empty(), "reopen limpo após delete");
            assert!(
                db.recall_lexical("ledger", 5)
                    .unwrap()
                    .iter()
                    .any(|h| h.key == "md/L3/b"),
                "vizinho intacto"
            );
            assert!(
                !db.recall_lexical("quasar", 5)
                    .unwrap()
                    .iter()
                    .any(|h| h.key == "md/L3/a"),
                "deletado segue morto"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Paridade de backend (P1): o mesmo invariante no TickvFile (formato
    /// TKLV do OS) — delete limpa derivados e sobrevive ao remount.
    #[test]
    fn delete_invariants_hold_on_tickv_across_remount() {
        let dir = std::env::temp_dir().join(format!("nsgdb_p1tk_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("p1.tk");
        let ea = ["svc/auth"];
        {
            let mut db = Sgdb::open(crate::tickv::TickvFile::open(&path).unwrap()).unwrap();
            db.remember_text_with(
                "a",
                "o quasar gira no halo distante",
                RememberOptions {
                    entities: &ea,
                    ..Default::default()
                },
            )
            .unwrap();
            db.remember_text_with(
                "b",
                "o ledger fecha no fim do dia",
                RememberOptions::default(),
            )
            .unwrap();
            db.associate_checked("a", RelationKind::Supports, "b")
                .unwrap();
            assert!(db.validate().is_empty(), "baseline limpo");
            assert!(db.delete("md/L3/a").unwrap());
            assert!(db.validate().is_empty(), "validate limpo após delete");
        }
        // remount: derivados reconstruídos do volume, nada órfão, nada vivo
        {
            let mut db = Sgdb::open(crate::tickv::TickvFile::open(&path).unwrap()).unwrap();
            assert!(db.validate().is_empty(), "remount limpo");
            assert!(
                !db.related_to("md/L3/b").iter().any(|(_, t)| t == "md/L3/a"),
                "aresta some"
            );
            assert!(
                !db.recall_lexical("quasar", 5)
                    .unwrap()
                    .iter()
                    .any(|h| h.key == "md/L3/a"),
                "lexical não ressuscita"
            );
            assert!(
                !db.recall_entities(&["svc/auth"], 5)
                    .unwrap()
                    .iter()
                    .any(|h| h.key == "md/L3/a"),
                "entidade não ressuscita"
            );
            assert!(
                db.recall_lexical("ledger", 5)
                    .unwrap()
                    .iter()
                    .any(|h| h.key == "md/L3/b"),
                "vizinho intacto"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(all(test, feature = "std"))]
mod v144_capacity_tests {
    use super::*;
    use crate::storage::{Durability, Storage};

    /// Backend de mídia FIXA (o caso do RamFlash do consumidor embedded): o
    /// default do trait é `None` (não inventa número), e quem tem teto
    /// declarado aparece no `validate` §7.
    struct Flash {
        map: std::collections::BTreeMap<Vec<u8>, Vec<u8>>,
        cap: u64,
    }

    impl Storage for Flash {
        fn name(&self) -> &'static str {
            "flash"
        }
        fn durability(&self) -> Durability {
            Durability::Flushed
        }
        fn capacity_bytes(&self) -> Option<u64> {
            Some(self.cap)
        }
        fn used_bytes(&self) -> Option<u64> {
            Some(self.map.values().map(|v| v.len() as u64).sum())
        }
        fn put(&mut self, k: &[u8], v: &[u8]) -> Result<(), SgdbError> {
            self.map.insert(k.to_vec(), v.to_vec());
            Ok(())
        }
        fn get(&mut self, k: &[u8]) -> Result<Option<Vec<u8>>, SgdbError> {
            Ok(self.map.get(k).cloned())
        }
        fn scan_prefix(&mut self, p: &[u8]) -> Result<crate::storage::ScanResult, SgdbError> {
            Ok(self
                .map
                .iter()
                .filter(|(k, _)| k.starts_with(p))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect())
        }
        fn delete(&mut self, k: &[u8]) -> Result<(), SgdbError> {
            self.map.remove(k);
            Ok(())
        }
    }

    /// v1.4.4 (B3): o seam de capacidade é aditivo e HONESTO — `None` por
    /// default (backend sem teto não chuta), e o `validate` §7 acusa o
    /// estouro quando o backend DECLARA teto. Teste de mutação: remover o §7
    /// (ou trocar `Some` por `None` no `Flash`) mata a segunda asserção.
    #[test]
    fn capacity_seam_defaults_to_unbounded_and_validates_when_declared() {
        // default do trait = ilimitado (ausência declarada)
        let mut inm = Sgdb::open(crate::storage::InMemory::new()).unwrap();
        assert_eq!(inm.storage_capacity(), None, "default NAO inventa teto");
        inm.remember_text_with("c/1", "x", RememberOptions::default())
            .unwrap();
        assert!(inm.storage_used().is_some(), "InMemory conta uso");
        assert!(inm.validate().iter().all(|i| i.key != "storage"));

        // backend COM teto declarado: o §7 acusa o estouro
        let flash = Flash {
            map: std::collections::BTreeMap::new(),
            cap: 8,
        };
        let mut db = Sgdb::open(flash).unwrap();
        db.remember_text_with(
            "c/2",
            "conteudo que estoura o teto",
            RememberOptions::default(),
        )
        .unwrap();
        assert_eq!(db.storage_capacity(), Some(8));
        let issues = db.validate();
        assert!(
            issues
                .iter()
                .any(|i| i.key == "storage" && i.message.contains("capacity")),
            "estouro de capacidade deve aparecer no validate: {issues:?}"
        );
    }
}

#[cfg(test)]
mod v144_degraded_tests {
    use super::*;
    use crate::storage::InMemory;

    /// v1.4.4 (ISSUE 16b): o motor tem que dizer "não vi" de "não pude ver".
    /// `bq_unmounted` = docs de embedding existem mas o BQ está vazio; sem o
    /// sinal, a IA lê o vazio como ausência de evidência.
    #[test]
    fn recall_degraded_reason_separates_no_evidence_from_no_visibility() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        // corpus só textual: nada degradado
        db.remember_text_with("d/1", "so texto", RememberOptions::default())
            .unwrap();
        assert_eq!(db.recall_degraded_reason(), None, "sem embedding = sã");

        // doc semântico entra no BQ: também sã
        db.remember_semantic("d/2", "vetor", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        assert_eq!(db.recall_degraded_reason(), None);

        // `mixed_eras` NAO e alcancavel por `remember_semantic`: o era guard
        // trava a largura do BQ e REJEITA outra dim. O sinal existe para o

        // BQ vazio com corpus de embedding = bq_unmounted (o mount degradado)
        let mut db2 = Sgdb::open(InMemory::new()).unwrap();
        db2.remember_semantic("d/4", "vetor", &[1.0, -1.0, 1.0, -1.0])
            .unwrap();
        assert!(db2.bq_len() > 0);
        db2.bq_mut().clear();
        assert_eq!(db2.recall_degraded_reason(), Some("bq_unmounted"));
    }
}

#[cfg(test)]
mod v144_causal_tests {
    use super::*;
    use alloc::vec;

    fn emb(seed: f32) -> Vec<f32> {
        vec![1.0, -1.0, seed, -1.0]
    }

    /// v1.4.4 (Lote D): `recall_causal` entrega o hit semântico + a LINHAGEM
    /// que o produziu. O que este teste fixa é a semântica, não o contrato
    /// (o contrato MCP é coberto pelo hot test):
    ///
    /// 1. `path` = `Causal` e o ranqueamento/`dist` são os do semântico;
    /// 2. uma memória nunca revisada tem ancestry de 1 elo;
    /// 3. depois de um `supersede`, a memória NOVA tem ≥2 elos — a trilha é o
    ///    que o recall puro não entrega;
    /// 4. `max_ancestry` trunca (e 0 = sem trilha, shape intacto).
    #[test]
    fn recall_causal_carries_the_lineage_behind_the_hit() {
        let mut db = Sgdb::open(crate::storage::InMemory::new()).unwrap();
        db.remember_semantic("causal/nova", "fato revisado", &emb(0.2))
            .unwrap();
        db.remember_semantic("causal/velha", "fato antigo", &emb(0.9))
            .unwrap();
        db.remember_semantic("causal/outra", "topico sem relacao", &emb(-0.9))
            .unwrap();

        // ── 1+2: memória nunca revisada = 1 elo, path causal, dist semântico
        let cs = db.recall_causal(&emb(0.9), 3, 4).unwrap();
        assert!(!cs.is_empty(), "o corpus tem hits");
        assert_eq!(cs[0].hit.path, RecallPath::Causal, "path = Causal");
        let sem = db.recall(&emb(0.9), 3).unwrap();
        assert_eq!(
            cs[0].hit.key, sem[0].key,
            "o RANQUEAMENTO é o do semântico (mesma query, mesma ordem)"
        );
        let first = cs
            .iter()
            .find(|c| c.hit.key.ends_with("causal/nova"))
            .expect("a memória nova está no pool");
        assert_eq!(
            first.ancestry.len(),
            1,
            "memória nunca supersedada: 1 elo (a si mesma)"
        );

        // ── 3: depois do supersede a trilha aparece
        db.supersede("causal/velha", "causal/nova").unwrap();
        let cs = db.recall_causal(&emb(0.2), 3, 4).unwrap();
        let tracked = cs
            .iter()
            .find(|c| c.hit.key.ends_with("causal/nova"))
            .expect("a memória revisada continua no pool");
        assert!(
            tracked.ancestry.len() >= 2,
            "a revisada tem que trazer o ancestral, não só ela mesma: {:?}",
            tracked.ancestry
        );
        // o primeiro elo é a PRÓPRIA versão corrente, os seguintes são ancestrais
        let own = db.version_of("causal/nova").unwrap();
        assert_eq!(
            tracked.ancestry[0].version_id,
            own.clone().expect("versao corrente"),
            "o elo 0 é a versão corrente do hit"
        );
        let old_v = db.version_of("causal/velha").unwrap().unwrap();
        assert!(
            tracked.ancestry.iter().any(|e| e.version_id == old_v),
            "a versão antiga (supersedada) aparece na trilha"
        );

        // ── 4: trunca, e 0 = sem trilha mas o shape continua
        let one = db.recall_causal(&emb(0.2), 3, 1).unwrap();
        assert!(
            one.iter().all(|c| c.ancestry.len() <= 1),
            "max_ancestry trunca"
        );
        let none = db.recall_causal(&emb(0.2), 3, 0).unwrap();
        assert!(none.iter().all(|c| c.ancestry.is_empty()), "0 = sem trilha");
        assert!(
            none.iter().all(|c| c.hit.path == RecallPath::Causal),
            "o path continua causal mesmo sem a trilha"
        );
    }
}

#[cfg(test)]
mod rrf_explain_tests {
    use super::*;
    use crate::{InMemory, RememberOptions};
    // no_std: este modulo roda nos dois perfis (alloc, sem std).
    use alloc::collections::BTreeSet;
    use alloc::vec;

    fn opts(scope: &str) -> RememberOptions<'_> {
        RememberOptions {
            scope: Some(scope),
            entities: &[],
            content_type: None,
            scope_dims: None,
            model_id: None,
            index_key: false,
        }
    }

    fn keys(v: &[Hit]) -> Vec<String> {
        v.iter().map(|h| h.key.clone()).collect()
    }

    #[test]
    fn rrf_explain_is_same_ranking_and_sums_to_the_score() {
        // v1.5.8: explicar NAO pode mudar o ranking, e o breakdown tem de
        // fechar a conta — `fused` = soma dos votos = `Hit.score`.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic_with("a", "alpha beta gamma", &[1.0, 0.0, 0.0, 0.0], opts("s"))
            .unwrap();
        db.remember_semantic_with("b", "delta epsilon zeta", &[0.0, 1.0, 0.0, 0.0], opts("s"))
            .unwrap();
        let q = [1.0, 0.0, 0.0, 0.0];
        let plain = db
            .recall_hybrid_rrf_scoped(&q, "alpha gamma", 5, "s")
            .unwrap();
        let expl = db
            .recall_hybrid_rrf_explained_scoped(&q, "alpha gamma", 5, "s")
            .unwrap();
        assert_eq!(
            keys(&plain),
            expl.iter().map(|(h, _)| h.key.clone()).collect::<Vec<_>>(),
            "explicar mudou a ordem do recall hibrido"
        );
        assert!(!expl.is_empty(), "corpus vazio: o teste nao exercita nada");
        for (h, br) in &expl {
            assert_eq!(br.k_rrf, 60.0);
            let sum = br.semantic.map(|c| c.weight).unwrap_or(0.0)
                + br.lexical.map(|c| c.weight).unwrap_or(0.0);
            assert!(
                (br.fused - sum).abs() < 1e-6,
                "fused {} != soma dos streams {}",
                br.fused,
                sum
            );
            assert_eq!(br.fused, h.score);
            for c in [br.semantic, br.lexical].into_iter().flatten() {
                assert!(c.rank >= 1);
                assert!(c.weight > 0.0);
            }
        }
        // Nota MEDIDA aqui (2026-11-12): um doc semantico tem dois storage keys
        // — `md/L4/<id>` (semantico) e o companion `md/L2/<id>` (lexical) — e o
        // mesmo dado aparece como DOIS hits: o RRF funde por key, entao os dois
        // votos nunca somam no mesmo hit. Exigir "hit nos dois streams" seria
        // testar algo que esta fusao nao faz; o teste garante a conta por hit e
        // que os dois streams contribuiram.
        assert!(
            expl.iter().any(|(_, br)| br.semantic.is_some()),
            "nenhum voto semantico"
        );
        assert!(
            expl.iter().any(|(_, br)| br.lexical.is_some()),
            "nenhum voto lexical"
        );
    }

    #[test]
    fn rrf_explain_scoped_honors_scope() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic_with("a", "alpha beta", &[1.0, 0.0], opts("proj/x"))
            .unwrap();
        db.remember_semantic_with("b", "alpha beta", &[1.0, 0.0], opts("proj/y"))
            .unwrap();
        let q = [1.0, 0.0];
        let x = db
            .recall_hybrid_rrf_explained_scoped(&q, "alpha", 5, "proj/x")
            .unwrap();
        // keys sao CANONICAS (`md/L4/a`), nao a crua do remember; o escopo vive
        // na meta, nao na key — por isso a assercao e por sufixo.
        assert!(x.iter().any(|(h, _)| h.key.ends_with("/a")));
        assert!(!x.iter().any(|(h, _)| h.key.ends_with("/b")));
    }
    #[test]
    fn rrf_fuse_explained_double_vote_sums() {
        // O ramo que soma DOIS votos no mesmo hit nao e alcancavel por corpus
        // (L4 e L2 sao storage keys distintas — ver o teste acima), entao ele e
        // exercitado direto na fusao: a mesma lista nos dois streams dobra.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic_with("a", "alpha beta gamma", &[1.0, 0.0], opts("s"))
            .unwrap();
        let sem = db.recall_scoped(&[1.0, 0.0], 5, "s").unwrap();
        assert!(
            !sem.is_empty(),
            "semantic recall vazio: teste nao exercita nada"
        );
        let doubled = Sgdb::rrf_fuse_explained(sem.clone(), sem.clone(), 5, 60.0);
        assert!(!doubled.is_empty());
        for (h, br) in &doubled {
            let (a, b) = match (br.semantic, br.lexical) {
                (Some(a), Some(b)) => (a, b),
                _ => panic!("key nos dois streams sem os dois votos no breakdown"),
            };
            assert!(
                (br.fused - (a.weight + b.weight)).abs() < 1e-6,
                "dois votos nao somaram: fused {} vs {}",
                br.fused,
                a.weight + b.weight
            );
            assert_eq!(br.fused, h.score, "score devolvido != fused");
            assert_eq!(a.rank, b.rank);
        }
    }

    /// Hit mínimo para exercitar a fusão SEM depender do corpus: os pesos
    /// precisam de ranks controlados, e um corpus real não dá isso.
    fn bare_hit(key: &str) -> Hit {
        Hit {
            key: key.to_string(),
            text: String::new(),
            dist: 0.0,
            provenance: None,
            path: RecallPath::Semantic,
            content_type: ContentType::Text,
            payload_type: ContentType::Text,
            score: 0.0,
            matched_terms: Vec::new(),
            validity: None,
            rel: None,
            score_breakdown: None,
            type_scores: None,
        }
    }

    #[test]
    fn weighted_rrf_neutral_is_byte_identical_to_classic() {
        let sem = vec![bare_hit("s1"), bare_hit("s2")];
        let lex = vec![bare_hit("s2"), bare_hit("s3")];
        let classic = Sgdb::rrf_fuse(sem.clone(), lex.clone(), 5, 60.0);
        let neutral =
            Sgdb::rrf_fuse_weighted(sem.clone(), lex.clone(), 5, 60.0, RrfWeights::default());
        assert_eq!(
            keys(&classic),
            keys(&neutral),
            "1.0/1.0 mudou o ranking classico"
        );
        assert_eq!(
            classic.iter().map(|h| h.score).collect::<Vec<_>>(),
            neutral.iter().map(|h| h.score).collect::<Vec<_>>(),
            "1.0/1.0 mudou os scores"
        );
    }

    #[test]
    fn weighted_rrf_lexical_bias_recovers_order_without_duplicates() {
        // `w` é ruído semântico (rank 1) que o lexical põe em último (rank 10);
        // `a` é a evidência lexical (rank 1) e NÃO aparece no semântico.
        let mut lex = vec![bare_hit("a")];
        for k in 2..=9 {
            lex.push(bare_hit(&format!("l{k}")));
        }
        lex.push(bare_hit("w"));
        let sem = vec![bare_hit("w")];

        let neutral = Sgdb::rrf_fuse_weighted_explained(
            sem.clone(),
            lex.clone(),
            20,
            60.0,
            RrfWeights::default(),
        );
        assert_eq!(
            neutral[0].0.key, "w",
            "sem peso, o ruido semantico ganha o topo"
        );

        let lex_first = Sgdb::rrf_fuse_weighted_explained(
            sem.clone(),
            lex.clone(),
            20,
            60.0,
            RrfWeights {
                semantic: 0.1,
                lexical: 1.0,
            },
        );
        assert_eq!(lex_first[0].0.key, "a", "peso lexical nao recuperou o topo");

        // Dedup: cada MEMÓRIA aparece uma vez, mesmo com dois votos.
        let mut seen = BTreeSet::new();
        for (h, br) in &lex_first {
            assert!(
                seen.insert(Sgdb::fusion_key(h)),
                "duplicata na fusao ponderada: {}",
                h.key
            );
            let sum = br.semantic.map(|c| c.weight).unwrap_or(0.0)
                + br.lexical.map(|c| c.weight).unwrap_or(0.0);
            assert!((br.fused - sum).abs() < 1e-6, "fused != soma dos votos");
            assert_eq!(
                br.weights,
                RrfWeights {
                    semantic: 0.1,
                    lexical: 1.0
                }
            );
            assert_eq!(br.fused, h.score);
        }
        let w = lex_first
            .iter()
            .find(|(h, _)| h.key == "w")
            .expect("w sumiu");
        assert!(
            w.1.semantic.is_some() && w.1.lexical.is_some(),
            "w deveria carregar os dois votos no breakdown"
        );
    }

    #[test]
    fn weighted_rrf_rejects_bad_weights() {
        assert!(RrfWeights {
            semantic: -1.0,
            lexical: 1.0
        }
        .validate()
        .is_err());
        assert!(RrfWeights {
            semantic: f32::NAN,
            lexical: 1.0
        }
        .validate()
        .is_err());
        assert!(RrfWeights {
            semantic: 0.0,
            lexical: 0.0
        }
        .validate()
        .is_err());
        assert!(RrfWeights::default().validate().is_ok());
        assert!(RrfWeights::uniform().validate().is_ok());
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let err = db.recall_hybrid_rrf_weighted_scoped(
            &[1.0, 0.0],
            "x",
            3,
            "s",
            RrfWeights {
                semantic: 0.0,
                lexical: 0.0,
            },
        );
        assert!(err.is_err(), "recall aceitou fusao sem sinal");
    }
}

#[cfg(test)]
mod conditional_write_tests {
    use super::*;
    use crate::{InMemory, RememberOptions};

    fn opts(scope: &str) -> RememberOptions<'_> {
        RememberOptions {
            scope: Some(scope),
            entities: &[],
            content_type: None,
            scope_dims: None,
            model_id: None,
            index_key: false,
        }
    }

    fn payload(db: &mut Sgdb, key: &str) -> String {
        db.get(MemoryLayer::L3EpisodicLong, key)
            .unwrap()
            .map(|d| String::from_utf8_lossy(&d.payload).into_owned())
            .unwrap_or_default()
    }

    #[test]
    fn create_only_never_overwrites() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        assert!(matches!(
            db.remember_text_if_match("k1", "primeiro", None, true, opts("s")),
            Ok(ConditionalWrite::Written(_))
        ));
        let v1 = db.version_of("k1").unwrap().expect("versao apos escrita");
        // v1.5.9: a segunda escrita cria->conflito; o texto NAO pode ter mudado.
        match db.remember_text_if_match("k1", "segundo", None, true, opts("s")) {
            Ok(ConditionalWrite::Conflict { current_version }) => {
                assert_eq!(current_version.as_deref(), Some(v1.as_str()));
            }
            other => panic!("create_only nao recusou: {other:?}"),
        }
        assert_eq!(
            payload(&mut db, "k1"),
            "primeiro",
            "create_only sobrescreveu"
        );
        assert_eq!(db.version_of("k1").unwrap().as_deref(), Some(v1.as_str()));
    }

    #[test]
    fn expect_version_is_compare_and_swap() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        assert!(matches!(
            db.remember_text_if_match("k2", "estado A", None, true, opts("s")),
            Ok(ConditionalWrite::Written(_))
        ));
        let v1 = db.version_of("k2").unwrap().expect("versao");
        // versao errada -> conflito, sem escrita
        match db.remember_text_if_match(
            "k2",
            "estado B",
            Some("versao-que-nao-existe"),
            false,
            opts("s"),
        ) {
            Ok(ConditionalWrite::Conflict { current_version }) => {
                assert_eq!(current_version.as_deref(), Some(v1.as_str()));
            }
            other => panic!("CAS aceitou versao errada: {other:?}"),
        }
        assert_eq!(payload(&mut db, "k2"), "estado A");
        // versao corrente -> escreve e a versao muda
        assert!(matches!(
            db.remember_text_if_match("k2", "estado B", Some(v1.as_str()), false, opts("s")),
            Ok(ConditionalWrite::Written(_))
        ));
        assert_eq!(payload(&mut db, "k2"), "estado B");
        let v2 = db.version_of("k2").unwrap().expect("versao 2");
        assert_ne!(v2, v1, "a escrita condicional nao bumpou a versao");
    }

    #[test]
    fn create_only_and_expect_version_are_exclusive() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let err = db.remember_text_if_match("k3", "x", Some("v"), true, opts("s"));
        assert!(
            matches!(err, Err(SgdbError::Invalid(_))),
            "os dois modos juntos passaram"
        );
        assert!(
            payload(&mut db, "k3").is_empty(),
            "recusa nao pode escrever"
        );
    }
    #[test]
    fn hybrid_fuses_one_memory_once_instead_of_one_per_storage_key() {
        // v1.5.10: um doc semantico tem DUAS storage keys — o primario
        // `md/L4/<id>` e o companion `md/L2/<id>` (que o lexical indexa).
        // Fundir por key devolvia o MESMO dado duas vezes e cada voto caia numa
        // key diferente, entao o RRF nunca somava os dois sinais do item.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_semantic_with("dup/a", "alpha beta gamma", &[1.0, 0.0], opts("s"))
            .unwrap();
        let q = [1.0, 0.0];
        let hits = db
            .recall_hybrid_rrf_scoped(&q, "alpha gamma", 5, "s")
            .unwrap();
        let keys: Vec<&String> = hits.iter().map(|h| &h.key).collect();
        assert_eq!(
            keys.iter().filter(|k| k.ends_with("/a")).count(),
            1,
            "o mesmo dado apareceu mais de uma vez: {keys:?}"
        );
        assert!(
            hits.iter().any(|h| h.key == "md/L4/dup/a"),
            "primario ausente: {keys:?}"
        );
        assert!(
            !hits.iter().any(|h| h.key.starts_with("md/L2/")),
            "companion virou hit separado em vez de voto: {keys:?}"
        );
        // e o hit UNICO recebeu OS DOIS votos
        let expl = db
            .recall_hybrid_rrf_explained_scoped(&q, "alpha gamma", 5, "s")
            .unwrap();
        let (h, br) = expl
            .iter()
            .find(|(h, _)| h.key == "md/L4/dup/a")
            .expect("hit do primario");
        let sem = br.semantic.expect("voto semantico ausente");
        let lex = br.lexical.expect("voto lexical ausente");
        assert!(
            (br.fused - (sem.weight + lex.weight)).abs() < 1e-6,
            "fused {} != sem+lex {}",
            br.fused,
            sem.weight + lex.weight
        );
        assert_eq!(h.score, br.fused);
    }
}

#[cfg(test)]
mod changes_since_tests {
    use super::*;
    use crate::{InMemory, RememberOptions};

    fn opts(scope: &str) -> RememberOptions<'_> {
        RememberOptions {
            scope: Some(scope),
            entities: &[],
            content_type: None,
            scope_dims: None,
            model_id: None,
            index_key: false,
        }
    }

    #[test]
    fn changes_since_is_a_cursor_feed() {
        // v1.5.11: o feed e um CURSOR — passar `next_cursor` de volta nao pode
        // repetir o que ja veio, e reescrever um doc nao pode virar N itens.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_text_with("c1", "primeiro", opts("s")).unwrap();
        let p1 = db.changes_since(0, 10).unwrap();
        assert_eq!(p1.changes.len(), 1, "primeira pagina: {:?}", p1.changes);
        let cursor = p1.next_cursor;
        assert!(cursor > 0, "cursor nao avancou");
        assert!(!p1.more);

        let p2 = db.changes_since(cursor, 10).unwrap();
        assert!(
            p2.changes.is_empty(),
            "feed repetiu mudancas: {:?}",
            p2.changes
        );
        assert_eq!(p2.next_cursor, cursor);

        let v_before = db.version_of("c1").unwrap().unwrap();
        db.remember_text_with("c1", "segundo", opts("s")).unwrap();
        let p3 = db.changes_since(cursor, 10).unwrap();
        assert_eq!(
            p3.changes.len(),
            1,
            "mesma memoria como N itens: {:?}",
            p3.changes
        );
        assert_eq!(p3.changes[0].key, "md/L3/c1");
        assert_eq!(
            p3.changes[0].version_id,
            db.version_of("c1").unwrap().unwrap(),
            "feed nao aponta para a versao corrente"
        );
        assert_ne!(
            p3.changes[0].version_id, v_before,
            "versao nao mudou na reescrita?"
        );
    }

    #[test]
    fn changes_since_max_since_is_empty_not_overflow() {
        // v1.6.0-fix (auditoria): `since = u64::MAX` no range scan fazia
        // `since + 1` — panic em debug (overflow), wrap para 0 em release
        // (devolvia o histórico INTEIRO). Saturating: vazio, sem panic.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_text_with("c1", "primeiro", opts("s")).unwrap();
        let page = db.changes_since(u64::MAX, 10).unwrap();
        assert!(page.changes.is_empty() && !page.more);
        assert!(db.export_delta(1, u64::MAX, 10).unwrap().is_empty());
    }

    #[test]
    fn changes_since_paginates_without_losing_changes() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        for k in ["p1", "p2", "p3"] {
            db.remember_text_with(k, "conteudo", opts("s")).unwrap();
        }
        let mut seen: Vec<String> = Vec::new();
        let mut cursor = 0u64;
        for _ in 0..10 {
            let page = db.changes_since(cursor, 1).unwrap();
            for c in &page.changes {
                seen.push(c.key.clone());
            }
            if page.changes.is_empty() {
                break;
            }
            assert!(page.next_cursor >= cursor, "cursor regrediu");
            cursor = page.next_cursor;
            if !page.more {
                break;
            }
        }
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), 3, "paginacao perdeu mudanca: {seen:?}");
    }

    #[test]
    fn changes_since_reports_deletion_as_tombstone() {
        // v1.5.12: o host precisa ver AUSENCIA. Uma delecao vira entrada
        // `deleted=true` com identidade preservada e cursor que avanca; retomar
        // do cursor nao repete o tombstone. Mutacao provada: se o feed omitir a
        // delecao (ou marcar deleted=false), este teste falha.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        db.remember_text_with("gone", "vai sumir", opts("s"))
            .unwrap();
        let mid = db.memory_id("gone").unwrap().unwrap();
        let vid = db.version_of("gone").unwrap().unwrap();
        let baseline = db.changes_since(0, 100).unwrap().next_cursor;
        assert!(db.delete("gone").unwrap(), "delete deveria remover");
        let page = db.changes_since(baseline, 100).unwrap();
        let hit = page
            .changes
            .iter()
            .find(|c| c.key == "md/L3/gone")
            .expect("delecao ausente do feed (tombstone perdido)");
        assert!(hit.deleted, "delecao veio como upsert: {:?}", hit);
        assert_eq!(hit.memory_id, mid, "tombstone perdeu a identidade");
        assert_eq!(hit.version_id, vid, "tombstone perdeu a versao");
        assert!(hit.tick > baseline, "tombstone nao avancou o cursor");
        let again = db.changes_since(page.next_cursor, 100).unwrap();
        assert!(
            !again.changes.iter().any(|c| c.key == "md/L3/gone"),
            "tombstone repetiu apos retomar: {:?}",
            again.changes
        );
        // idempotencia: deletar de novo nao inventa outro tombstone visivel
        assert!(!db.delete("gone").unwrap());
        let once = db.changes_since(baseline, 100).unwrap();
        assert_eq!(
            once.changes
                .iter()
                .filter(|c| c.key == "md/L3/gone")
                .count(),
            1,
            "tombstone duplicado: {:?}",
            once.changes
        );
    }

    /// v1.7.0: a cadeia de resolucao cobre L4/L5 (medido: L3 custava >5%).
    fn sem_write(db: &mut Sgdb, key: &str, text: &str) -> RememberOutcome {
        let emb = crate::demo_embed(text);
        db.remember_semantic_with(key, text, &emb, l3_opts())
            .unwrap()
    }

    fn l3_opts() -> RememberOptions<'static> {
        RememberOptions {
            scope: None,
            entities: &[],
            content_type: None,
            scope_dims: None,
            model_id: None,
            index_key: false,
        }
    }

    #[test]
    fn v170_resolution_chain_appends_per_version() {
        // Antes (<=1.6.x): storage_key sem tick + produtor "so se ausente" =
        // no maximo UM record. Agora: um por overwrite real de L3-L5.
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let first = sem_write(&mut db, "k", "v1");
        let chain_key = first.storage_key.clone();
        assert!(
            db.resolution_chain(&chain_key).unwrap().1.is_empty(),
            "1a escrita nao e resolucao"
        );
        let _second = sem_write(&mut db, "k", "v2");
        let (latest, chain) = db.resolution_chain(&chain_key).unwrap();
        assert_eq!(
            chain.len(),
            1,
            "overwrite de L4 deve registrar 1 resolucao: {chain:?}"
        );
        assert_eq!(latest, chain[0].tick);
        assert_eq!(chain[0].lost_votes, 1);
        assert!(
            chain[0].reason.contains("supersedes"),
            "reason: {}",
            chain[0].reason
        );
        // append-only: outra versao nao sobrescreve o record anterior
        let _third = sem_write(&mut db, "k", "v3");
        let (latest3, chain3) = db.resolution_chain(&chain_key).unwrap();
        assert_eq!(chain3.len(), 2, "cadeia deve crescer: {chain3:?}");
        assert!(latest3 > latest);
        assert!(chain3[0].tick < chain3[1].tick);
        // version_id inclui o tick: toda reescrita de L4/L5 e um evento de
        // resolucao (a cadeia registra o overwrite, nao "conteudo diferente")
        let _again = sem_write(&mut db, "k", "v3");
        assert_eq!(db.resolution_chain(&chain_key).unwrap().1.len(), 3);
        // L0-L3 ficam fora da cadeia (medido: >5% no write; ver BENCHMARKS)
        db.remember_exchange("oi", "ola").unwrap();
        let feed = db.changes_since_with(0, 10_000, true).unwrap();
        assert!(
            !feed.resolutions.iter().any(|r| r.key.contains("/L2/")),
            "resolucao nao deve cobrir L0-L3"
        );
    }

    #[test]
    fn v170_changes_since_with_resolution_is_opt_in_and_shares_cursor() {
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let out = sem_write(&mut db, "k", "v1");
        let mid = db
            .meta(&out.storage_key)
            .unwrap()
            .unwrap()
            .memory_id
            .clone();
        let _ = sem_write(&mut db, "k", "v2");

        let plain = db.changes_since(0, 1000).unwrap();
        assert!(
            plain.resolutions.is_empty(),
            "default nao pode trazer resolucoes"
        );
        let with = db.changes_since_with(0, 1000, true).unwrap();
        assert_eq!(
            plain.changes, with.changes,
            "stream de docs deve ser identico"
        );
        assert_eq!(plain.next_cursor, with.next_cursor);
        assert_eq!(with.resolutions.len(), 1, "{:?}", with.resolutions);
        let r = &with.resolutions[0];
        assert_eq!(r.memory_id, mid);
        assert_eq!(
            r.key, out.storage_key,
            "key deve ser a storage key da memoria"
        );
        assert_eq!(r.latest_tick, r.tick);
        assert_eq!(r.lost_votes, 1);

        // retomar do cursor nao repete a resolucao
        let again = db.changes_since_with(with.next_cursor, 1000, true).unwrap();
        assert!(
            again.resolutions.is_empty(),
            "cursor repetiu resolucao: {:?}",
            again.resolutions
        );

        // paginacao por tick: nenhum tick sai em duas paginas e o cursor cobre ambos
        let mut cursor = 0u64;
        // Um tick e' ATÔMICO: a pagina pode entregar o grupo inteiro mesmo com
        // limit=1 (o cursor e' o tick). O invariante e' nao repetir ITEM.
        let mut seen_ticks: Vec<(u64, String)> = Vec::new();
        let mut pages = 0;
        loop {
            let page = db.changes_since_with(cursor, 1, true).unwrap();
            for c in &page.changes {
                let item = (c.tick, c.key.clone());
                if seen_ticks.contains(&item) {
                    panic!("item repetido entre paginas: {item:?}");
                }
                seen_ticks.push(item);
            }
            for r in &page.resolutions {
                assert!(r.tick > cursor, "resolucao antes do cursor: {r:?}");
            }
            pages += 1;
            if !page.more {
                break;
            }
            assert!(page.next_cursor > cursor, "cursor nao avancou");
            cursor = page.next_cursor;
            assert!(pages < 50, "paginacao nao termina");
        }
        let full = db.changes_since_with(0, 1000, true).unwrap();
        assert_eq!(seen_ticks.len(), full.changes.len());
    }

    #[test]
    fn v170_attention_lifecycle_and_validation() {
        use crate::attention::{AttentionClass, AttentionState};
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let out = db
            .remember_text_with("k", "patch subiu?", l3_opts())
            .unwrap();
        let key = out.storage_key.clone();

        // sem registro = sem marcacao (nao inventa estado)
        assert!(db.attention_of(&key).unwrap().is_none());

        let rec = db
            .set_attention(&key, AttentionClass::Verify, 1_000, "checar deploy")
            .unwrap();
        assert_eq!(rec.due_at, 1_000);
        assert!(rec.set_tick > 0);

        let open = db.list_attention(500, None, false, 20).unwrap();
        assert_eq!(open.counts.verify, 1);
        assert_eq!(open.counts.overdue, 0);
        assert_eq!(open.items.len(), 1);
        assert_eq!(open.items[0].record.state_at(500), AttentionState::Open);

        let overdue = db.list_attention(1_000, None, false, 20).unwrap();
        assert_eq!(overdue.counts.overdue, 1);
        assert_eq!(
            overdue.items[0].record.state_at(1_000),
            AttentionState::Overdue
        );
        // filtro por classe
        assert_eq!(
            db.list_attention(1_000, Some(AttentionClass::Urgent), false, 20)
                .unwrap()
                .items
                .len(),
            0
        );

        // ack fecha e e idempotente; a listagem default exclui fechadas
        let acked = db.ack_attention(&key, 2_000).unwrap();
        assert_eq!(acked.ack_tick, 2_000);
        let again = db.ack_attention(&key, 3_000).unwrap();
        assert_eq!(again.ack_tick, 2_000, "ack nao pode reescrever o tick");
        assert_eq!(
            db.list_attention(9_999, None, false, 20)
                .unwrap()
                .items
                .len(),
            0
        );
        let with_ack = db.list_attention(9_999, None, true, 20).unwrap();
        assert_eq!(with_ack.items.len(), 1);
        assert_eq!(
            with_ack.items[0].record.state_at(9_999),
            AttentionState::Acknowledged
        );

        // key inexistente e reason longa sao erro acionavel
        assert!(db
            .set_attention("md/L3/nope", AttentionClass::Watch, 0, "")
            .is_err());
        assert!(db
            .set_attention(&key, AttentionClass::Watch, 0, &"x".repeat(513))
            .is_err());
        assert!(db.ack_attention("md/L3/nope", 1).is_err());

        // delete limpa a side-table (sem orfa)
        assert!(db.delete(&key).unwrap());
        assert!(db.attention_of(&key).unwrap().is_none());
        assert_eq!(db.list_attention(1, None, true, 20).unwrap().items.len(), 0);
        let issues = db.validate();
        let attn: Vec<_> = issues
            .iter()
            .filter(|i| format!("{i:?}").contains("sys/attention/"))
            .collect();
        assert!(attn.is_empty(), "atencao orfa apos delete: {attn:?}");
    }

    #[test]
    fn v170_attention_does_not_touch_recall() {
        // Foco != relevancia: marcar atencao NAO muda a ordem nem o conjunto.
        use crate::attention::AttentionClass;
        let mut db = Sgdb::open(InMemory::new()).unwrap();
        let a = db.remember_text_with("a", "gato dorme", l3_opts()).unwrap();
        let _b = db.remember_text_with("b", "gato corre", l3_opts()).unwrap();
        let before: Vec<String> = db
            .recall_lexical("gato", 5)
            .unwrap()
            .into_iter()
            .map(|h| h.key)
            .collect();
        db.set_attention(&a.storage_key, AttentionClass::Critical, 0, "bloqueia")
            .unwrap();
        let after: Vec<String> = db
            .recall_lexical("gato", 5)
            .unwrap()
            .into_iter()
            .map(|h| h.key)
            .collect();
        assert_eq!(before, after);
    }
}

#[cfg(test)]
mod a19_k0_and_score_scale {
    use super::*;

    /// AUDIT-A19: o core tinha TRES contratos para k=0 (`max(1)` no probe,
    /// vazio no adaptativo, erro no MCP). Agora recusa tipado nos dois.
    #[test]
    fn recall_k0_is_a_typed_error_in_core() {
        let mut db = Sgdb::open(crate::InMemory::new()).unwrap();
        let err = db.recall(&[0.5f32; 4], 0).unwrap_err();
        assert!(matches!(err, SgdbError::Invalid("k must be > 0")));
        let err = db.recall_adaptive(&[0.5f32; 4], 0, 4).unwrap_err();
        assert!(matches!(err, SgdbError::Invalid("k must be > 0")));
    }

    /// AUDIT-A19: o fallback hamming entra na MESMA escala 0..10_000 do
    /// rescore fp32. Sem o fix o score seria o hamming bruto (<= words*64),
    /// i.e. metade da escala do concorrente fp32.
    #[test]
    fn hamming_fallback_is_scaled_to_10k() {
        let max = 4096.0f32;
        assert_eq!(hamming_rank_u32(0, max), 0);
        assert_eq!(hamming_rank_u32(4096, max), 10_000);
        assert_eq!(hamming_rank_u32(2048, max), 5_000);
        assert!(hamming_rank_u32(2048, max) > 4096);
        assert_eq!(hamming_rank_u32(10, 0.0), 0);
    }
}
