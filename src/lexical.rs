//! Path lexical contextual (#7, Anthropic "Contextual Retrieval"): índice
//! invertido BM25-style que complementa o recall semântico BQ — recupera
//! casamentos exatos de string / termos raros que o sign-BQ perde (dims baixas,
//! ruído, sinônimos ausentes). Apenas `alloc` (no_std-safe), zero deps.

use crate::fingerprint::{fp_mix_str, fp_mix_u64};
// `ln` do BM25: polyfill no_std consolidado em `crate::math` (v1.1.22).
use crate::math::ln_f32;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

/// Stop-words mínimas pt/en: não discriminam relevância e inflam o BM25 com
/// IDF~0 — "previsão do tempo amanhã" casava fatos de capital só por causa
/// de "a"/"do" (achado do ciclo JARBAS F3, gate de abstenção calibrada).
const STOP_WORDS: &[&str] = &[
    "a", "o", "as", "os", "de", "do", "da", "dos", "das", "em", "no", "na", "nos", "nas", "um",
    "uma", "uns", "umas", "que", "para", "por", "com", "se", "ao", "aos", "à", "às", "ou", "sua",
    "seu", "suas", "seus", "ser", "foi", "the", "of", "to", "in", "is", "it", "and", "or", "at",
    "by",
];

/// Tokeniza em termos alfanuméricos lowercased, sem stop-words e sem tokens
/// de 1 char (deps zero).
/// `pub(crate)` — o rerank por ancoragem lexical (v1.1.6 item 4) reusa.
pub(crate) fn tokenize(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for c in text.chars() {
        if c.is_alphanumeric() {
            cur.push(c.to_ascii_lowercase());
        } else if !cur.is_empty() {
            out.push(core::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out.retain(|tok| tok.chars().count() > 1 && !STOP_WORDS.contains(&tok.as_str()));
    out
}

/// Wrapper `no_std` do tokenizer para o seam `Reranker` (v1.1.14).
pub fn tokenize_for_rerank(text: &str) -> Vec<String> {
    tokenize(text)
}

/// AUD-W3-01: parametros do Okapi BM25. `k1` controla a saturacao do TF (quanto
/// a repeticao do termo ainda ajuda) e `b` a forca da penalidade de comprimento
/// (`b=0` ignora o tamanho do doc, `b=1` normaliza por completo). 1.2/0.75 sao
/// os defaults classicos e o piso usado pela literatura.
pub const BM25_K1: f32 = 1.2;
/// AUD-W3-01: ver [`BM25_K1`].
pub const BM25_B: f32 = 0.75;

/// AUD-W3-01: IDF do BM25 no formato do Lucene — `ln(1 + (N - df + 0.5)/(df +
/// 0.5))`. A variante classica `ln((N - df + 0.5)/(df + 0.5))` fica NEGATIVA
/// quando o termo aparece em mais da metade dos docs; o `1 +` mantem o peso
/// positivo e ainda leva a ~0 quando `df == N` (termo sem poder discriminante,
/// `ln(1 + 0.5/(N+0.5))`). Termo em TODOS os docs continua casando (`matched_
/// terms` e' contrato do `Hit`), so pesa ~nada.
#[inline]
pub fn bm25_idf(n_docs: f32, df: f32) -> f32 {
    ln_f32(1.0 + (n_docs - df + 0.5) / (df + 0.5))
}

/// Índice invertido: termo → (doc_id → freq), mais comprimentos.
///
/// Doc keys são INTERNADAS em `u32` (2026-12-05): o laço quente de cada query
/// percorre entradas de posting e comparava/clonava `String` em cada uma.
/// `key_to_id`/`keys` fazem a tradução e `free_ids` RECICLA ids, para o
/// overwrite quente (um turno de agente reescreve o mesmo doc) não crescer
/// memória sem limite.
#[derive(Default)]
pub struct LexicalIndex {
    postings: BTreeMap<u32, BTreeMap<u32, u32>>,
    doc_len: Vec<u32>,
    keys: Vec<String>,
    key_to_id: BTreeMap<String, u32>,
    /// v1.7.0 (P3): doc -> termos UNICOS que ele publicou. O `remove` deixa
    /// de varrer o vocabulario inteiro (O(termos do doc) em vez de O(V)).
    /// Nao entra no fingerprint: e' derivavel das postings.
    terms_of: Vec<Vec<u32>>,
    free_ids: Vec<u32>,
    term_to_id: BTreeMap<String, u32>,
    term_name: Vec<String>,
    free_term_ids: Vec<u32>,
    n_docs: u32,
    /// AUD-W3-01: soma dos `doc_len` (comprimento medio do corpus, `avgdl`).
    /// Derivavel de `doc_len`, mas recomputar a cada query seria O(docs) por
    /// busca; mantido no add/remove e reconstruido no restore do snapshot.
    total_len: u64,
}

impl LexicalIndex {
    pub fn new() -> Self {
        Self::default()
    }

    /// Indexa o texto de um doc (payload L2/L3 — o "companion" da memória).
    /// Upsert: se a chave já foi indexada (overwrite em sessão), remove antes
    /// para não duplicar a contagem.
    pub fn add(&mut self, key: &str, text: &str) {
        if self.key_to_id.contains_key(key) {
            self.remove(key);
        }
        let toks = tokenize(text);
        if toks.is_empty() {
            return;
        }
        self.n_docs = self.n_docs.saturating_add(1);
        self.total_len = self.total_len.saturating_add(toks.len() as u64);
        let id = self.alloc_id();
        self.keys[id as usize] = String::from(key);
        self.doc_len[id as usize] = toks.len() as u32;
        self.key_to_id.insert(String::from(key), id);
        let mut tf: BTreeMap<String, u32> = BTreeMap::new();
        for t in &toks {
            *tf.entry(t.clone()).or_insert(0) += 1;
        }
        // D-5: interna termos -> ids; postings indexado por term_id.
        let mut term_ids: Vec<u32> = Vec::with_capacity(tf.len());
        for t in tf.keys() {
            term_ids.push(self.intern_term(t));
        }
        self.terms_of[id as usize] = term_ids;
        for (t, f) in tf {
            let tid = self.intern_term(&t);
            self.postings.entry(tid).or_default().insert(id, f);
        }
    }

    /// Id livre: recicla o de um doc removido ou cresce as tabelas paralelas.
    fn alloc_id(&mut self) -> u32 {
        if let Some(id) = self.free_ids.pop() {
            return id;
        }
        let id = self.keys.len() as u32;
        self.keys.push(String::new());
        self.doc_len.push(0);
        self.terms_of.push(Vec::new());
        id
    }

    /// D-5: interna termo (retorna id estável). Recicla ids de termos cuja
    /// posting esvaziou, para vocabulário churn não crescer sem limite.
    fn intern_term(&mut self, term: &str) -> u32 {
        if let Some(&id) = self.term_to_id.get(term) {
            return id;
        }
        if let Some(id) = self.free_term_ids.pop() {
            self.term_name[id as usize] = String::from(term);
            self.term_to_id.insert(String::from(term), id);
            return id;
        }
        let id = self.term_name.len() as u32;
        self.term_name.push(String::from(term));
        self.term_to_id.insert(String::from(term), id);
        id
    }

    /// Traduz a key para id (criando o slot, sem doc_len) — usado no restore.
    fn intern(&mut self, key: &str) -> u32 {
        if let Some(&id) = self.key_to_id.get(key) {
            return id;
        }
        let id = self.alloc_id();
        self.keys[id as usize] = String::from(key);
        self.key_to_id.insert(String::from(key), id);
        id
    }

    /// Remove um doc (delete/rebuild). Decrementa n_docs; postings esvaziadas
    /// de termos são removidas.
    pub fn remove(&mut self, key: &str) {
        let Some(id) = self.key_to_id.remove(key) else {
            return;
        };
        let n = self.doc_len[id as usize];
        // recontagem simples: subtrai o doc removido (n_docs >= 1 garantido)
        self.n_docs = self.n_docs.saturating_sub(1);
        self.total_len = self.total_len.saturating_sub(n as u64);
        let terms = core::mem::take(&mut self.terms_of[id as usize]);
        if terms.is_empty() {
            // indice restaurado de snapshot (IDX1): sem o reverso, varre.
            let mut found = Vec::new();
            for (tid, plist) in self.postings.iter_mut() {
                if plist.remove(&id).is_some() {
                    found.push(*tid);
                }
            }
            for tid in found {
                if self
                    .postings
                    .get(&tid)
                    .map(|p| p.is_empty())
                    .unwrap_or(false)
                {
                    self.postings.remove(&tid);
                    // D-5: recicla term_id quando posting esvazia.
                    if let Some(name) = self.term_name.get(tid as usize).cloned() {
                        self.term_to_id.remove(&name);
                        self.free_term_ids.push(tid);
                    }
                }
            }
        } else {
            // caminho normal (add/rebuild): so os termos DESTE doc
            for tid in terms {
                if let Some(plist) = self.postings.get_mut(&tid) {
                    plist.remove(&id);
                    if plist.is_empty() {
                        self.postings.remove(&tid);
                        if let Some(name) = self.term_name.get(tid as usize).cloned() {
                            self.term_to_id.remove(&name);
                            self.free_term_ids.push(tid);
                        }
                    }
                }
            }
        }
        self.doc_len[id as usize] = 0;
        self.keys[id as usize].clear();
        self.free_ids.push(id);
    }

    pub fn len(&self) -> usize {
        self.n_docs as usize
    }

    /// Snapshot das postings em ordem canônica (fast-mount IDX1, v1.1.29).
    pub(crate) fn snapshot_postings(&self) -> Vec<(String, Vec<(String, u32)>)> {
        // D-5: itera por NOME canônico (term_to_id é BTreeMap<String,u32>),
        // preservando ordem lexicográfica do termo — idêntico ao pre-D-5.
        let mut out = Vec::with_capacity(self.postings.len());
        for (term, tid) in &self.term_to_id {
            if let Some(docs) = self.postings.get(tid) {
                let mut dv: Vec<(String, u32)> = docs
                    .iter()
                    .map(|(id, f)| (self.keys[*id as usize].clone(), *f))
                    .collect();
                dv.sort_by(|a, b| a.0.cmp(&b.0));
                out.push((term.clone(), dv));
            }
        }
        out
    }

    /// Snapshot do doc_len em ordem canônica (por key; tombstones fora).
    pub(crate) fn snapshot_doc_len(&self) -> Vec<(String, u32)> {
        self.key_to_id
            .iter()
            .map(|(k, id)| (k.clone(), self.doc_len[*id as usize]))
            .collect()
    }

    /// Mistura o estado canônico do índice num hash FNV-1a (v1.1.21, ADR-0011).
    ///
    /// Ordem canônica por construção: `postings` é `BTreeMap<term, BTreeMap<doc,
    /// tf>>` — termo asc, doc asc. A ordem de INSERÇÃO não afeta o resultado
    /// (o `BTreeMap` já ordena), que é exatamente o invariante que o fingerprint
    /// precisa provar. Custo O(total de postings), sem alloc.
    pub(crate) fn fp_mix_into(&self, mut h: u64) -> u64 {
        h = fp_mix_u64(h, self.n_docs as u64);
        h = fp_mix_u64(h, self.postings.len() as u64);
        // D-5: ordem canônica por NOME do termo (term_to_id é BTreeMap<String,u32>,
        // já ordenado). Iterar term_to_id preserva a ordem anterior (term asc).
        let mut docs: Vec<(u32, u32)> = Vec::new();
        for (term, tid) in &self.term_to_id {
            let Some(plist) = self.postings.get(tid) else {
                continue;
            };
            h = fp_mix_str(h, term);
            h = fp_mix_u64(h, plist.len() as u64);
            docs.clear();
            docs.extend(plist.iter().map(|(id, tf)| (*id, *tf)));
            docs.sort_by(|a, b| self.keys[a.0 as usize].cmp(&self.keys[b.0 as usize]));
            for (id, tf) in &docs {
                h = fp_mix_str(h, &self.keys[*id as usize]);
                h = fp_mix_u64(h, *tf as u64);
            }
        }
        h
    }

    pub fn is_empty(&self) -> bool {
        self.n_docs == 0
    }

    // ── restore (fast-mount IDX1, v1.1.29) — só para o caminho do snapshot ──

    /// Restaura UMA posting list (termo → doc→tf) do snapshot. Coletor grava
    /// em ordem canônica; caller deve usar somente no mount pré-rebuild.
    /// O reverso (`terms_of`) fica vazio aqui — o `remove` tem fallback de
    /// varredura que o reconstrói a partir do que o doc publicou (v1.7.0).
    pub(crate) fn restore_postings(&mut self, term: String, docs: BTreeMap<String, u32>) {
        if docs.is_empty() {
            return;
        }
        let tid = self.intern_term(&term);
        let mut plist: BTreeMap<u32, u32> = BTreeMap::new();
        for (key, tf) in docs {
            let id = self.intern(&key);
            plist.insert(id, tf);
        }
        self.postings.insert(tid, plist);
    }

    /// Restaura UMA entrada de doc_len do snapshot.
    pub(crate) fn restore_doc_len(&mut self, doc: String, len: u32) {
        let id = self.intern(&doc);
        let old = self.doc_len[id as usize];
        self.total_len = self.total_len.saturating_sub(old as u64);
        self.total_len = self.total_len.saturating_add(len as u64);
        self.doc_len[id as usize] = len;
    }

    /// Restaura o n_docs do snapshot (contrato do idf do BM25).
    pub(crate) fn restore_n_docs(&mut self, n: u32) {
        self.n_docs = n;
    }

    /// v1.7.4-fix (hot test do ambiente): os tokens da KEY eram indexados com
    /// `add(sk, sk)` — e o `add` é UPSERT (`remove` antes): ele APAGAVA os
    /// tokens do payload gravados pelo `index_doc` segundos antes, deixando o
    /// doc pesquisável só pelo NOME (o "BM25 reconta o doc inteiro" do ISSUE
    /// 12 era falso desde a 1.4.4). Aqui os key-terms entram como postings
    /// EXTRAS no MESMO doc: `or_insert` preserva o tf do payload quando o
    /// termo já existe; `terms_of` acumula os dois grupos e o `remove` limpa
    /// tudo de uma vez.
    pub fn add_key_terms(&mut self, key: &str, key_terms: Vec<String>) {
        if !self.key_to_id.contains_key(key) {
            // Doc sem entrada lexical (ex.: L4/L5 vetorial cujo payload é embedding
            // e não entra no índice de texto; ou qualquer doc sem payload textual
            // indexado). Semeia entrada lexical só com os key-terms para que
            // index_key=true torne a KEY pesquisável.
            let toks: Vec<String> = key_terms.into_iter().filter(|t| !t.is_empty()).collect();
            if toks.is_empty() {
                return;
            }
            let id = self.alloc_id();
            self.keys[id as usize] = String::from(key);
            self.key_to_id.insert(String::from(key), id);
            self.n_docs = self.n_docs.saturating_add(1);
            self.total_len = self.total_len.saturating_add(toks.len() as u64);
            self.doc_len[id as usize] = toks.len() as u32;
            let mut tf: BTreeMap<String, u32> = BTreeMap::new();
            for t in &toks {
                *tf.entry(t.clone()).or_insert(0) += 1;
            }
            let terms: Vec<u32> = tf.keys().map(|t| self.intern_term(t)).collect();
            self.terms_of[id as usize] = terms;
            for (t, f) in tf {
                let tid = self.intern_term(&t);
                self.postings.entry(tid).or_default().insert(id, f);
            }
            return;
        }
        let id = self.key_to_id[key];
        for t in key_terms {
            if t.is_empty() {
                continue;
            }
            let tid = self.intern_term(&t);
            self.postings.entry(tid).or_default().entry(id).or_insert(1);
            let terms = &mut self.terms_of[id as usize];
            if !terms.contains(&tid) {
                terms.push(tid);
            }
        }
    }

    /// Termos unicos da query, deduplicados e capados (DoS bound 1024: uma
    /// query de 1 MiB tokenizada alocaria O(tokens) sem cap).
    fn query_terms(query: &str) -> BTreeMap<String, ()> {
        let mut uniq: BTreeMap<String, ()> = BTreeMap::new();
        for t in tokenize(query) {
            if uniq.len() >= 1024 {
                break;
            }
            uniq.insert(t, ());
        }
        uniq
    }

    /// AUD-W3-01: acumula o score Okapi BM25 de cada doc para os termos da
    /// query. Uma implementacao so — `search` e `search_fast` eram duas copias
    /// do mesmo laco (e a regra duplicada diverge; licao v1.1.25/26).
    ///
    /// `score = sum_t idf(t) · tf·(k1+1) / (tf + k1·(1 − b + b·dl/avgdl))`
    ///
    /// Os termos casados NAO sao coletados aqui: so' os k hits devolvidos
    /// precisam do grounding, e o caminho antigo alocava um `Vec<String>` por
    /// doc do pool inteiro (25 ms/query @10k docs, medido no bench_hotpaths).
    fn accumulate(&self, uniq: &BTreeMap<String, ()>) -> Vec<(u32, f32)> {
        // Acumulador DENSO por id (2026-12-05): o laco abaixo roda uma vez por
        // ENTRADA de posting; um BTreeMap por entrada era O(log docs) ali.
        // `touched` preserva o custo O(docs casados), nao O(docs do corpus).
        let mut scores: Vec<f32> = Vec::new();
        scores.resize(self.keys.len(), 0.0);
        let mut touched: Vec<u32> = Vec::new();
        let n = self.n_docs.max(1) as f32;
        // avgdl: comprimento medio do corpus. Corpus vazio/1 doc cai em 1.0
        // (sem avgdl o denominador viraria 0 e o score, NaN).
        let avgdl = if self.n_docs == 0 || self.total_len == 0 {
            1.0
        } else {
            self.total_len as f32 / self.n_docs as f32
        };
        for t in uniq.keys() {
            let Some(&tid) = self.term_to_id.get(t.as_str()) else {
                continue;
            };
            let Some(plist) = self.postings.get(&tid) else {
                continue;
            };
            let idf = bm25_idf(n, plist.len() as f32);
            for (id, f) in plist {
                let tf = *f as f32;
                let dl = self
                    .doc_len
                    .get(*id as usize)
                    .copied()
                    .filter(|l| *l > 0)
                    .unwrap_or(1) as f32;
                let norm = 1.0 - BM25_B + BM25_B * (dl / avgdl);
                let s = idf * (tf * (BM25_K1 + 1.0)) / (tf + BM25_K1 * norm);
                let slot = &mut scores[*id as usize];
                if *slot == 0.0 {
                    touched.push(*id);
                }
                *slot += s;
            }
        }
        touched
            .into_iter()
            .map(|id| (id, scores[id as usize]))
            .collect()
    }

    /// Termos da query que casaram com o doc `id`, na ordem da query (a mesma
    /// ordem que o acumulador antigo produzia: `BTreeMap` = ordem ordenada).
    fn matched_terms_of(&self, uniq: &BTreeMap<String, ()>, id: u32) -> Vec<String> {
        let mut terms = Vec::new();
        for t in uniq.keys() {
            let Some(&tid) = self.term_to_id.get(t.as_str()) else {
                continue;
            };
            if self.postings.get(&tid).is_some_and(|p| p.contains_key(&id)) {
                terms.push(t.clone());
            }
        }
        terms
    }

    /// Top-k por selecao: `select_nth_unstable_by` deixa os k menores na
    /// frente em O(n) e so' os k escolhidos sao ordenados (O(k log k)). O
    /// resultado e' byte-identico ao `sort` completo + `truncate`, porque o
    /// comparador e' uma ORDEM TOTAL (score desc, key asc) e as keys sao unicas.
    fn top_k(&self, mut scored: Vec<(u32, f32)>, k: usize) -> Vec<(u32, f32)> {
        // Desempate pela KEY (não pelo id): a ordem é a mesma de antes do
        // interning, independente da ordem de inserção.
        let ord = |a: &(u32, f32), b: &(u32, f32)| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(core::cmp::Ordering::Equal)
                .then_with(|| self.keys[a.0 as usize].cmp(&self.keys[b.0 as usize]))
        };
        if k == 0 || scored.is_empty() {
            return Vec::new();
        }
        let k = k.min(scored.len());
        if k < scored.len() {
            scored.select_nth_unstable_by(k, ord);
            scored.truncate(k);
        }
        scored.sort_by(ord);
        scored
    }

    /// BM25: score por termo da query, saturado no TF e normalizado pelo
    /// comprimento do doc (AUD-W3-01). Retorna (key, score, termos da query
    /// que casaram) desc (deterministico por key no empate).
    /// Os termos casados sao o grounding do hit (v1.1.6) — o consumidor ve o
    /// "porque" do casamento sem re-tokenizar.
    #[inline]
    pub fn search(&self, query: &str, k: usize) -> Vec<(String, f32, Vec<String>)> {
        let uniq = Self::query_terms(query);
        let scored = self.top_k(self.accumulate(&uniq).into_iter().collect(), k);
        scored
            .into_iter()
            .map(|(id, s)| {
                let terms = self.matched_terms_of(&uniq, id);
                (self.keys[id as usize].clone(), s, terms)
            })
            .collect()
    }

    /// Fast path sem `matched_terms` — para rerank interno e oversample onde o
    /// grounding nao e necessario. Evita alloc de `Vec<String>` por hit (MG2).
    #[inline]
    pub fn search_fast(&self, query: &str, k: usize) -> Vec<(String, f32)> {
        let uniq = Self::query_terms(query);
        self.top_k(self.accumulate(&uniq).into_iter().collect(), k)
            .into_iter()
            .map(|(id, s)| (self.keys[id as usize].clone(), s))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::format; // no_std test build: `format!` não está no prelude

    #[test]
    fn overwrite_keeps_index_consistent_via_reverse_index() {
        // v1.6.0-fix (S2): paridade do reverso doc→termos — overwrite quente
        // (o turno do agente) não infla n_docs nem deixa posting órfã.
        let mut idx = LexicalIndex::new();
        for i in 0..50 {
            idx.add(&format!("md/L2/d{i:02}"), &format!("texto original {i}"));
        }
        // mesmo doc reescrito 30x (o caminho quente `last_asst`)
        for j in 0..30 {
            idx.add("md/L2/d00", &format!("texto reescrito versao {j}"));
        }
        assert_eq!(idx.len(), 50, "overwrite não pode inflar n_docs");
        let hits = idx.search("reescrito", 10);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].0, "md/L2/d00");
        // a versão antiga não sobrevive em nenhuma posting
        let old_hits = idx.search("original", 50);
        assert!(
            old_hits.iter().all(|(k, _, _)| k != "md/L2/d00"),
            "texto antigo sobreviveu no índice"
        );
        // remove limpa TUDO do doc (reverso consistente)
        idx.remove("md/L2/d00");
        assert!(idx.search("reescrito", 10).is_empty());
        assert_eq!(idx.len(), 49);
    }

    /// Guard de REGRESSÃO da consolidação de math (v1.1.22): o `ln_f32` foi
    /// MOVIDO para `crate::math` sem tocar no algoritmo — e `ln_f32` alimenta o
    /// IDF/TF do BM25, logo mexer nele move scores, que movem o ranking, que
    /// move o texto do hot test. O que prova "sem tocar" não é o diff: é este
    /// ranking congelado. Se ele mudar, a precisão do polyfill mudou.
    #[test]
    fn bm25_ranking_is_frozen_across_math_move() {
        use alloc::vec;
        let mut idx = LexicalIndex::new();
        idx.add("md/L2/a", "rust memory database agent recall");
        idx.add("md/L2/b", "python web framework routing");
        idx.add("md/L2/c", "rust agent memory recall recall");
        idx.add("md/L2/d", "unrelated filler text here");
        let got = idx.search("rust memory recall", 4);
        let keys: Vec<&str> = got.iter().map(|(k, _, _)| k.as_str()).collect();
        assert_eq!(
            keys,
            vec!["md/L2/c", "md/L2/a"],
            "ranking BM25 mudou — a precisao do polyfill mudou: {got:?}"
        );
        // c vence a: mais termos raros + repeticao (TF saturado) — e `ln_f32`
        // entra tanto no IDF quanto na normalizacao de comprimento, entao a
        // ordem E os scores pinam o polyfill.
        //
        // AUD-W3-01: os valores foram ATUALIZADOS de proposito (o score virou
        // Okapi BM25 com k1/b/avgdl; antes era log-tf x idf sem saturacao nem
        // penalidade de comprimento, 5.614191/4.5604935). A ORDEM nao mudou —
        // este teste continua sendo o guard da precisao do `ln_f32`.
        let want = [2.250_216_7_f32, 1.989_030_8_f32];
        for ((_, score, _), w) in got.iter().zip(want.iter()) {
            let rel = ((score - w) / w).abs();
            assert!(rel < 1e-6, "score BM25 mudou: got={score} want={w}");
        }
        // b e d nao casam termo nenhum: BM25 exige match, nao cortesia.
        assert_eq!(got.len(), 2, "{got:?}");
    }

    /// AUD-W3-01: o mesmo termo em doc curto e em doc longo NAO empata — `b`
    /// normaliza pelo comprimento e o doc curto vence. Mutacao: fixar `b=0`
    /// (constante) faz este teste falhar (as duas pontuacoes igualam).
    #[test]
    fn bm25_penalizes_long_documents() {
        use alloc::vec;
        let mut idx = LexicalIndex::new();
        idx.add("md/L2/short", "alpha beta gamma delta epsilon");
        // 1.000 tokens, mesmo termo uma vez, o resto preenchimento.
        let mut long = String::from("alpha");
        for i in 0..999 {
            long.push(' ');
            long.push_str(if i % 2 == 0 { "filler" } else { "noise" });
        }
        idx.add("md/L2/long", &long);
        for i in 0..8 {
            idx.add(&alloc::format!("md/L2/bg{i}"), "unrelated other text here");
        }
        let got = idx.search("alpha", 2);
        assert_eq!(
            got.iter().map(|(k, _, _)| k.as_str()).collect::<Vec<_>>(),
            vec!["md/L2/short", "md/L2/long"],
            "BM25 tem de penalizar o doc longo: {got:?}"
        );
        let (s_short, s_long) = (got[0].1, got[1].1);
        assert!(
            s_short > s_long * 1.5,
            "penalidade fraca: short={s_short} long={s_long}"
        );
    }

    /// AUD-W3-01: termo presente em TODOS os docs carrega (quase) nenhuma
    /// informacao — o IDF de Lucene tende a 0 conforme `df -> N`. O nome do
    /// teste do plano diz "zero"; a formula `ln(1 + .5/(N+.5))` nunca e'
    /// exatamente 0, entao o assert e' o limite medido, nao uma ficcao.
    #[test]
    fn bm25_idf_zero_for_term_in_every_doc() {
        let common = bm25_idf(2000.0, 2000.0);
        let rare = bm25_idf(2000.0, 1.0);
        assert!(
            common < 1e-3,
            "idf de termo universal devia tender a 0: {common}"
        );
        assert!(rare > 5.0, "idf de termo raro devia ser alto: {rare}");
        assert!(rare / common > 1000.0, "razao raro/comum: {rare}/{common}");
        // E no indice: um termo em todos os docs casa (matched_terms e' do
        // contrato) mas nao decide o ranking.
        use alloc::vec;
        let mut idx = LexicalIndex::new();
        idx.add("md/L2/a", "common alpha");
        idx.add("md/L2/b", "common beta");
        let got = idx.search("common", 2);
        assert_eq!(got.len(), 2, "termo universal ainda casa: {got:?}");
        let want = vec!["md/L2/a", "md/L2/b"];
        assert_eq!(
            got.iter().map(|(k, _, _)| k.as_str()).collect::<Vec<_>>(),
            want,
            "peso ~0 => desempate por key: {got:?}"
        );
    }

    /// AUD-W3-01: `search` e `search_fast` compartilham o MESMO acumulador —
    /// os scores tem de ser identicos (o fast path so omite `matched_terms`).
    /// Mutacao: mudar um dos dois call-sites (ex. remover a normalizacao de
    /// comprimento de um deles) quebra esta paridade.
    #[test]
    fn search_and_search_fast_share_the_scorer() {
        use alloc::vec;
        let mut idx = LexicalIndex::new();
        idx.add("md/L2/a", "rust memory database agent recall");
        idx.add("md/L2/b", "python web framework routing");
        idx.add("md/L2/c", "rust agent memory recall recall");
        idx.add("md/L2/d", "unrelated filler text here");
        let slow = idx.search("rust memory recall", 4);
        let fast = idx.search_fast("rust memory recall", 4);
        assert_eq!(slow.len(), fast.len(), "{slow:?} vs {fast:?}");
        for (a, b) in slow.iter().zip(fast.iter()) {
            assert_eq!(a.0, b.0, "ordem divergiu: {slow:?} vs {fast:?}");
            assert_eq!(a.1, b.1, "score divergiu em {}: {} vs {}", a.0, a.1, b.1);
        }
        let _ = vec![0u8];
    }

    /// C2.2: a selecao top-k tem de ser indistinguivel do `sort` completo +
    /// `truncate`, inclusive nos empates (score identico → key asc).
    #[test]
    fn top_k_selection_matches_full_sort_with_ties() {
        let mut idx = LexicalIndex::new();
        // 60 docs com o MESMO texto (mesmo tf/dl → mesmo score) + 40 com texto
        // unico de mesmo tamanho: o ranking inteiro empata e cai na key asc.
        for i in 0..60 {
            idx.add(&format!("md/L3/tie/{i:03}"), "alfa beta");
        }
        for i in 0..40 {
            idx.add(&format!("md/L3/uniq/{i:03}"), &format!("alfa gama{i}"));
        }
        let all = idx.search("alfa", 200);
        assert_eq!(all.len(), 100, "esperava todos os docs no pool");
        for k in [1usize, 5, 59, 60, 61, 100, 500] {
            let got = idx.search("alfa", k);
            let want: Vec<_> = all.iter().take(k).cloned().collect();
            assert_eq!(got, want, "top-k diverge do sort completo (k={k})");
        }
        let tie_keys: Vec<&str> = all.iter().take(3).map(|h| h.0.as_str()).collect();
        assert_eq!(
            tie_keys,
            ["md/L3/tie/000", "md/L3/tie/001", "md/L3/tie/002"],
            "empate tem de sair em key asc: {all:?}"
        );
        assert_eq!(idx.search("alfa", 0), Vec::new(), "k=0 e' vazio");
        assert_eq!(idx.search("", 5), Vec::new(), "query sem termo e' vazia");
        // grounding dos k devolvidos continua correto (array, nao `vec!`: o
        // alvo no_std nao tem o macro no prelude)
        assert_eq!(all[0].2, [String::from("alfa")]);
    }

    /// AUD-W3-01: `avgdl`/`total_len` sobrevivem ao update (overwrite) e ao
    /// remove — sem isso a normalizacao de comprimento envelhece e o ranking
    /// deriva conforme a sessao escreve.
    #[test]
    fn avgdl_tracks_overwrite_and_remove() {
        let mut idx = LexicalIndex::new();
        idx.add("md/L2/a", "alpha beta gamma");
        idx.add("md/L2/b", "delta");
        // overwrite do a: 3 -> 1 token
        idx.add("md/L2/a", "alpha");
        idx.remove("md/L2/b");
        let mut fresh = LexicalIndex::new();
        fresh.add("md/L2/a", "alpha");
        let got = idx.search("alpha", 1);
        let want = fresh.search("alpha", 1);
        assert_eq!(got.len(), 1);
        assert!(
            (got[0].1 - want[0].1).abs() < 1e-6,
            "estado derivado envelheceu: {} vs {}",
            got[0].1,
            want[0].1
        );
    }

    /// v1.7.0 (P3): o reverso doc->termos nao pode mudar o estado observavel.
    /// D-5: term interning recicla ids quando postings esvaziam (churn de
    /// vocabulario) — sem stale term_to_id / term_name e com oráculo idêntico.
    #[test]
    fn term_interning_recycles_ids_on_vocab_churn() {
        use alloc::vec;
        let mut idx = LexicalIndex::new();
        idx.add("md/L2/a", "alpha beta gamma");
        idx.add("md/L2/b", "beta delta");
        // remove tudo: postings esvaziam => term ids reciclados
        idx.remove("md/L2/a");
        idx.remove("md/L2/b");
        assert!(idx.is_empty());
        assert_eq!(idx.snapshot_postings(), Vec::new());
        // reusa os ids reciclados com vocabulario diferente
        idx.add("md/L2/c", "gamma epsilon zeta");
        idx.add("md/L2/d", "epsilon omega");
        let mut fresh = LexicalIndex::new();
        fresh.add("md/L2/c", "gamma epsilon zeta");
        fresh.add("md/L2/d", "epsilon omega");
        assert_eq!(idx.snapshot_postings(), fresh.snapshot_postings());
        assert_eq!(idx.fp_mix_into(0), fresh.fp_mix_into(0));
        let got = idx.search("epsilon gamma", 10);
        let want = fresh.search("epsilon gamma", 10);
        assert_eq!(got, want);
        let _ = vec![0u8];
    }

    #[test]
    fn reverse_index_remove_matches_full_rebuild() {
        use alloc::vec;
        let docs = [
            ("md/L2/a", "rust memory database agent recall"),
            ("md/L2/b", "python web framework routing"),
            ("md/L2/c", "rust agent memory recall recall"),
        ];
        let mut idx = LexicalIndex::new();
        for (k, t) in docs {
            idx.add(k, t);
        }
        idx.remove("md/L2/c");
        let mut rebuilt = LexicalIndex::new();
        rebuilt.add("md/L2/a", docs[0].1);
        rebuilt.add("md/L2/b", docs[1].1);
        assert_eq!(idx.len(), rebuilt.len());
        assert_eq!(idx.snapshot_postings(), rebuilt.snapshot_postings());
        assert_eq!(idx.snapshot_doc_len(), rebuilt.snapshot_doc_len());
        assert_eq!(idx.fp_mix_into(0), rebuilt.fp_mix_into(0));
        // upsert continua sem duplicar tf
        idx.add("md/L2/a", "rust memory database agent recall");
        assert_eq!(idx.len(), 2);
        let got = idx.search("recall", 2);
        assert!(got.iter().all(|(k, _, _)| k != "md/L2/c"), "{got:?}");
        let _ = vec![0u8];
    }
}
