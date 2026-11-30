//! Observabilidade estruturada (v1.0, roadmap Phase 32) — contadores
//! nomeados para cada subsistema, SEM depender de logs human-readable.
//!
//! O `Sgdb` mantém um [`Metrics`] e o incrementa nos pontos de entrada
//! (writes, recalls, lifecycle, conflitos, replicação, recovery). O caller
//! lê um snapshot `(&str, u64)` — fácil de expor em MCP/HTTP/monitoramento.
//! `no_std`-safe (u64 puro, sem atomics — único dono `&mut self`).

use alloc::vec;
use alloc::vec::Vec;

/// Contadores de runtime do Sgdb.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Metrics {
    // memória
    pub memory_writes: u64,
    pub recalls: u64,
    pub lifecycle_transitions: u64,
    // conflitos
    pub conflicts_detected: u64,
    pub conflicts_resolved: u64,
    // replicação (p2p)
    pub replication_sent: u64,
    pub replication_received: u64,
    pub replication_rejected: u64,
    pub replication_stale: u64,
    pub replication_duplicate: u64,
    // relógio / recovery
    pub clock_changes: u64,
    pub storage_recoveries: u64,
    pub index_rebuilds: u64,
    // custo de `open` (v1.1.21 — contrato de medição do ADR-0009 §4)
    /// Wall time do ULTIMO rebuild de índices, em ms. No `open` este é o custo
    /// de cold start do agente (o gargalo medido: ~94% do `open` é build de
    /// índice, não leitura). `0` sob `no_std`: não existe `Instant` no core do
    /// alvo bare-metal — a medição é explicitamente ausente, não falsa.
    pub open_rebuild_ms_last: u64,
    /// Pior caso observado na instância (dimensiona o orçamento de cold start).
    pub open_rebuild_ms_max: u64,
    /// Quantos `open` este PROCESSO já fez. Dor #2 do ADR-0009 ("muitos
    /// reopens"): `opens × open_rebuild_ms` é o custo de churn de sessão.
    /// Contador de processo, não durável — o histórico entre restarts é do
    /// HOST (`opens_per_hour` no ADR-0009 §4).
    pub opens: u64,
    // recovery do append-log (AUD-W1-11; nomes do contrato na AUD-W2-08)
    /// Bytes de lixo pulados na varredura de recovery (records inválidos no
    /// meio do stream). `0` = stream íntegro.
    pub storage_skipped_bytes: u64,
    /// AUD-W2-08: quantos records VÁLIDOS foram lidos DEPOIS da lacuna — prova
    /// que o recovery não truncou writes que retornaram `Ok`.
    pub storage_recovered_records: u64,
    /// `1` = o recovery pulou uma lacuna e ACHOU records válidos depois (não
    /// truncou writes que retornaram `Ok`). `0` = sem lacuna.
    pub recovered_after_gap: u64,
    /// AUD-W2-01: linhas varridas pelo feed incremental no total. Uma página
    /// de `limit` itens custa O(limit) aqui, não O(corpus) — é o contador que
    /// prova a paginação.
    pub feed_scanned: u64,
    // compactação (AUD-W2-08)
    /// Quantas compactações reais já rodaram (manual via `curate op=compact`
    /// ou automática por `set_auto_compact`).
    pub compactions: u64,
    /// Bytes liberados somados das compactações (`used_bytes` antes − depois,
    /// quando o backend conta).
    pub compacted_bytes: u64,
    /// Órfãos do BQ reempacotados por `reclaim_bq_orphans` (ids mortos que
    /// ocupavam vetor até o próximo reclaim).
    pub bq_orphans_reclaimed: u64,
}

impl Metrics {
    /// Snapshot estruturado (nome, valor) — ordem estável para diffing.
    pub fn snapshot(&self) -> Vec<(&'static str, u64)> {
        vec![
            ("memory_writes", self.memory_writes),
            ("recalls", self.recalls),
            ("lifecycle_transitions", self.lifecycle_transitions),
            ("conflicts_detected", self.conflicts_detected),
            ("conflicts_resolved", self.conflicts_resolved),
            ("replication_sent", self.replication_sent),
            ("replication_received", self.replication_received),
            ("replication_rejected", self.replication_rejected),
            ("replication_stale", self.replication_stale),
            ("replication_duplicate", self.replication_duplicate),
            ("clock_changes", self.clock_changes),
            ("storage_recoveries", self.storage_recoveries),
            ("index_rebuilds", self.index_rebuilds),
            ("open_rebuild_ms_last", self.open_rebuild_ms_last),
            ("open_rebuild_ms_max", self.open_rebuild_ms_max),
            ("opens", self.opens),
            ("storage_skipped_bytes", self.storage_skipped_bytes),
            ("recovered_after_gap", self.recovered_after_gap),
            ("storage_recovered_records", self.storage_recovered_records),
            ("feed_scanned", self.feed_scanned),
            ("compactions", self.compactions),
            ("compacted_bytes", self.compacted_bytes),
            ("bq_orphans_reclaimed", self.bq_orphans_reclaimed),
        ]
    }

    pub fn value(&self, name: &str) -> u64 {
        for (n, v) in self.snapshot() {
            if n == name {
                return v;
            }
        }
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metrics_snapshot_roundtrip() {
        let m = Metrics {
            memory_writes: 3,
            recalls: 5,
            ..Metrics::default()
        };
        assert_eq!(m.value("memory_writes"), 3);
        assert_eq!(m.value("recalls"), 5);
        assert_eq!(m.value("nope"), 0);
        let snap = m.snapshot();
        assert!(snap.len() >= 13);
        assert!(snap.contains(&("memory_writes", 3)));
        assert!(snap.contains(&("recalls", 5)));
    }

    /// O contrato de medição do ADR-0009 §4 tem de estar exposto no snapshot
    /// (é o que o host lê para decidir o snapshot de índice).
    #[test]
    fn metrics_snapshot_exposes_open_cost() {
        let m = Metrics {
            open_rebuild_ms_last: 42,
            open_rebuild_ms_max: 99,
            opens: 7,
            ..Metrics::default()
        };
        assert_eq!(m.value("open_rebuild_ms_last"), 42);
        assert_eq!(m.value("open_rebuild_ms_max"), 99);
        assert_eq!(m.value("opens"), 7);
    }
}

#[cfg(all(test, feature = "file-storage"))]
mod storage_tests {
    use super::*;
    use crate::memory_doc::{MemoryDoc, MemoryLayer};
    use crate::storage::{FileStorage, Storage};
    use crate::Sgdb;

    fn temp_path(tag: &str) -> std::path::PathBuf {
        let mut p = std::env::temp_dir();
        p.push(format!(
            "nsgdb-metrics-{tag}-{}-{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_file(&p);
        p
    }

    /// AUD-W2-08 — recovery com lacuna + compact: os contadores contam o que
    /// aconteceu (bytes pulados, records recuperados, bytes liberados).
    /// Mutação que falha: não somar `skipped_bytes`/`recovered_records`.
    #[test]
    fn metrics_after_recovery_and_compact() {
        let path = temp_path("rec");
        {
            let mut st = FileStorage::open(&path).unwrap();
            st.put(b"a", b"1").unwrap();
            st.put(b"b", b"2").unwrap();
            st.put(b"c", b"3").unwrap();
        }
        // 8 bytes de lixo no MEIO: record = 12 header + key + val (1+1 aqui),
        // então o 2o record começa em 14. Records b e c continuam válidos.
        let mut data = std::fs::read(&path).unwrap();
        data.splice(14..14, b"GARBAGE!".iter().copied());
        std::fs::write(&path, &data).unwrap();

        let mut db = Sgdb::open(FileStorage::open(&path).unwrap()).unwrap();
        assert_eq!(
            db.metrics().storage_skipped_bytes,
            8,
            "8 bytes de lixo no meio do stream"
        );
        assert_eq!(
            db.metrics().storage_recovered_records,
            2,
            "b e c foram lidos DEPOIS da lacuna"
        );
        assert_eq!(db.metrics().recovered_after_gap, 1);

        let used_before = db.storage_used().unwrap();
        db.compact().unwrap();
        assert_eq!(db.metrics().compactions, 1);
        assert!(
            db.metrics().compacted_bytes >= 8,
            "compact libera os 8 bytes de lixo: {}",
            db.metrics().compacted_bytes
        );
        assert!(db.storage_used().unwrap() < used_before);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// AUD-W2-08 — política de compactação automática: dispara UMA vez acima
    /// do limiar (crescimento desde a última), preserva os dados e para
    /// quando desligada.
    #[test]
    fn auto_compact_triggers_above_threshold() {
        let path = temp_path("auto");
        let mut db = Sgdb::open(FileStorage::open(&path).unwrap()).unwrap();
        db.set_auto_compact(Some(1_024));

        let mut writes = 0;
        while db.metrics().compactions == 0 && writes < 50 {
            let mut doc = MemoryDoc::new(
                MemoryLayer::L3EpisodicLong,
                "metrics/auto",
                vec![writes as u8; 256],
            );
            doc.clock.set_counter(1, 100 + writes as u64);
            db.put(doc).unwrap();
            writes += 1;
        }
        assert_eq!(
            db.metrics().compactions,
            1,
            "compactou uma vez ({writes} writes)"
        );
        assert!(
            db.metrics().compacted_bytes > 0,
            "o compact reclamou bytes mortos"
        );

        db.set_auto_compact(None);
        for i in 0..5u32 {
            let mut doc = MemoryDoc::new(
                MemoryLayer::L3EpisodicLong,
                "metrics/auto",
                vec![i as u8; 256],
            );
            doc.clock.set_counter(1, 500 + i as u64);
            db.put(doc).unwrap();
        }
        assert_eq!(
            db.metrics().compactions,
            1,
            "desligada (None) não compacta mais"
        );
        let (layer, key) = (MemoryLayer::L3EpisodicLong, "metrics/auto");
        let got = db
            .get(layer, key)
            .unwrap()
            .expect("dado intacto após compact");
        assert_eq!(got.payload.len(), 256);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }
}
