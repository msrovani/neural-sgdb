//! Foco/atenção EXPERIMENTAL (v1.7.0) — saliência de AÇÃO, não de conteúdo.
//!
//! A doutrina já diz que "atenção" pertence à camada superior (Doc 02): o core
//! **armazena e reporta**, nunca decide, ordena recall ou executa nada. Uma
//! memória pode ser importante (`importance`) e não exigir foco agora; uma
//! pendência pode ser trivial e bloquear a próxima ação. `attention` responde
//! "o que olhar em seguida", com TTL até o host dar `ack` (check de feito).
//!
//! Wire: side-table `sys/attention/<storage_key>` (não é wire type de memória;
//! side-table é o mecanismo de extensão, ADR-0004). Formato `ATN1`:
//!
//! ```text
//! [0..4]   "ATN1"
//! [4]      ver u8 = 1
//! [5]      class u8 (0=watch, 1=verify, 2=urgent, 3=critical)
//! [6..14]  set_tick u64le  (watermark local na marcação; 0 = desconhecido)
//! [14..22] due_at u64le    (0 = sem prazo, vale até ack)
//! [22..30] ack_tick u64le  (0 = aberto)
//! [30..32] reason_len u16le (<= 512)
//! [32..]   reason UTF-8
//! ```
//!
//! Estado (`open`/`overdue`/`acknowledged`) é DERIVADO de `now` na leitura —
//! não existe job de expiração, logo não há escrita nem idempotência a perder.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// Magic do registro de atenção.
pub const MAGIC: &[u8; 4] = b"ATN1";
/// Versão do codec.
pub const VERSION: u8 = 1;
/// Header fixo (magic + ver + class + 3×u64 + len).
pub const HEADER: usize = 32;
/// Teto do motivo em bytes (UTF-8).
pub const MAX_REASON: usize = 512;
/// Prefixo da side-table.
pub const KEY_PREFIX: &str = "sys/attention/";

/// Classe de atenção. Ordem = urgência crescente (rank).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum AttentionClass {
    /// Acompanhar sem ação; reavaliar quando reaparecer.
    Watch = 0,
    /// Afirmação/premissa a conferir antes de reutilizar.
    Verify = 1,
    /// Ação esperada nesta sessão; adiar gera retrabalho.
    Urgent = 2,
    /// Bloqueia a tarefa ou há risco de perda/segurança.
    Critical = 3,
}

impl AttentionClass {
    pub fn as_u8(self) -> u8 {
        self as u8
    }
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Watch),
            1 => Some(Self::Verify),
            2 => Some(Self::Urgent),
            3 => Some(Self::Critical),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Watch => "watch",
            Self::Verify => "verify",
            Self::Urgent => "urgent",
            Self::Critical => "critical",
        }
    }
    pub fn from_label(s: &str) -> Option<Self> {
        match s {
            "watch" => Some(Self::Watch),
            "verify" => Some(Self::Verify),
            "urgent" => Some(Self::Urgent),
            "critical" => Some(Self::Critical),
            _ => None,
        }
    }
    /// Prioridade de LEITURA (maior primeiro).
    pub fn rank(self) -> u8 {
        self.as_u8()
    }
    /// TTL default em ms; `0` = sem prazo (só `ack` fecha).
    pub fn default_ttl_ms(self) -> u64 {
        match self {
            Self::Critical => 0,
            Self::Urgent => 24 * 60 * 60 * 1000,
            Self::Verify => 72 * 60 * 60 * 1000,
            Self::Watch => 7 * 24 * 60 * 60 * 1000,
        }
    }
}

/// Estado derivado na leitura (nunca persistido).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttentionState {
    Open,
    Overdue,
    Acknowledged,
}

impl AttentionState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Overdue => "overdue",
            Self::Acknowledged => "acknowledged",
        }
    }
}

/// Registro persistido em `sys/attention/<storage_key>`.
#[derive(Clone, Debug, PartialEq)]
pub struct AttentionRecord {
    pub class: AttentionClass,
    pub set_tick: u64,
    pub due_at: u64,
    pub ack_tick: u64,
    pub reason: String,
}

impl AttentionRecord {
    /// Novo registro aberto. `due_at = 0` = sem prazo (até `ack`).
    pub fn new(
        class: AttentionClass,
        set_tick: u64,
        due_at: u64,
        reason: &str,
    ) -> Result<Self, &'static str> {
        if reason.len() > MAX_REASON {
            return Err("attention reason exceeds 512 bytes");
        }
        Ok(Self {
            class,
            set_tick,
            due_at,
            ack_tick: 0,
            reason: String::from(reason),
        })
    }

    pub fn state_at(&self, now: u64) -> AttentionState {
        if self.ack_tick != 0 {
            AttentionState::Acknowledged
        } else if self.due_at != 0 && now >= self.due_at {
            AttentionState::Overdue
        } else {
            AttentionState::Open
        }
    }

    /// Quanto falta (ms) para o prazo; negativo = vencido; `None` = sem prazo.
    pub fn due_in_ms(&self, now: u64) -> Option<i64> {
        if self.due_at == 0 {
            return None;
        }
        let d = self.due_at as i128 - now as i128;
        Some(d.clamp(i64::MIN as i128, i64::MAX as i128) as i64)
    }

    pub fn encode(&self) -> Result<Vec<u8>, &'static str> {
        if self.reason.len() > MAX_REASON {
            return Err("attention reason exceeds 512 bytes");
        }
        let mut out = Vec::with_capacity(HEADER + self.reason.len());
        out.extend_from_slice(MAGIC);
        out.push(VERSION);
        out.push(self.class.as_u8());
        out.extend_from_slice(&self.set_tick.to_le_bytes());
        out.extend_from_slice(&self.due_at.to_le_bytes());
        out.extend_from_slice(&self.ack_tick.to_le_bytes());
        out.extend_from_slice(&(self.reason.len() as u16).to_le_bytes());
        out.extend_from_slice(self.reason.as_bytes());
        Ok(out)
    }

    pub fn decode(data: &[u8]) -> Result<Self, &'static str> {
        if data.len() < HEADER {
            return Err("truncated attention header");
        }
        if &data[0..4] != MAGIC {
            return Err("bad attention magic");
        }
        if data[4] != VERSION {
            return Err("unsupported attention version");
        }
        let class = AttentionClass::from_u8(data[5]).ok_or("bad attention class")?;
        let set_tick = u64::from_le_bytes(data[6..14].try_into().map_err(|_| "set_tick")?);
        let due_at = u64::from_le_bytes(data[14..22].try_into().map_err(|_| "due_at")?);
        let ack_tick = u64::from_le_bytes(data[22..30].try_into().map_err(|_| "ack_tick")?);
        let len = u16::from_le_bytes(data[30..32].try_into().map_err(|_| "len")?) as usize;
        if len > MAX_REASON || data.len() != HEADER + len {
            return Err("bad attention reason length");
        }
        let reason =
            core::str::from_utf8(&data[HEADER..]).map_err(|_| "attention reason is not utf-8")?;
        Ok(Self {
            class,
            set_tick,
            due_at,
            ack_tick,
            reason: String::from(reason),
        })
    }
}

/// Storage key da side-table para um `md/...`.
pub fn storage_key(sk: &str) -> String {
    format!("{KEY_PREFIX}{sk}")
}

/// Uma entrada da listagem.
#[derive(Clone, Debug, PartialEq)]
pub struct AttentionItem {
    pub key: String,
    pub record: AttentionRecord,
}

/// Contagem por classe (só abertas/vencidas) + vencidas no total.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AttentionCounts {
    pub critical: usize,
    pub urgent: usize,
    pub verify: usize,
    pub watch: usize,
    pub overdue: usize,
}

/// Página de leitura (`limit = 0` devolve só as contagens).
#[derive(Clone, Debug, PartialEq)]
pub struct AttentionPage {
    pub now: u64,
    pub counts: AttentionCounts,
    pub items: Vec<AttentionItem>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atn1_golden_bytes_and_roundtrip() {
        let rec = AttentionRecord::new(AttentionClass::Verify, 7, 1_000, "checar").unwrap();
        let b = rec.encode().unwrap();
        assert_eq!(&b[0..4], b"ATN1");
        assert_eq!(b[4], 1);
        assert_eq!(b[5], 1); // verify
        assert_eq!(u64::from_le_bytes(b[6..14].try_into().unwrap()), 7);
        assert_eq!(u64::from_le_bytes(b[14..22].try_into().unwrap()), 1_000);
        assert_eq!(u64::from_le_bytes(b[22..30].try_into().unwrap()), 0);
        assert_eq!(u16::from_le_bytes(b[30..32].try_into().unwrap()), 6);
        assert_eq!(&b[32..], "checar".as_bytes());
        assert_eq!(AttentionRecord::decode(&b).unwrap(), rec);
    }

    #[test]
    fn decode_rejects_corruption() {
        let rec = AttentionRecord::new(AttentionClass::Watch, 1, 0, "x").unwrap();
        let good = rec.encode().unwrap();
        for bad in [
            &b"XTN1"[..],
            &b"ATN2"[..],
            &good[..HEADER - 1],
            &good[..HEADER],
        ] {
            assert!(AttentionRecord::decode(bad).is_err());
        }
        let mut wrong_len = good.clone();
        wrong_len[30] = 9; // reason_len diz 9, corpo tem 1
        assert!(AttentionRecord::decode(&wrong_len).is_err());
        let mut wrong_class = good.clone();
        wrong_class[5] = 9;
        assert!(AttentionRecord::decode(&wrong_class).is_err());
        let mut extra = good;
        extra.push(0);
        assert!(AttentionRecord::decode(&extra).is_err());
        let mut bad_utf8 = AttentionRecord::new(AttentionClass::Watch, 1, 0, "x")
            .unwrap()
            .encode()
            .unwrap();
        bad_utf8[HEADER] = 0xff;
        assert!(AttentionRecord::decode(&bad_utf8).is_err());
    }

    #[test]
    fn state_is_derived_from_now_and_ack() {
        let mut rec = AttentionRecord::new(AttentionClass::Urgent, 0, 100, "x").unwrap();
        assert_eq!(rec.state_at(99), AttentionState::Open);
        assert_eq!(rec.state_at(100), AttentionState::Overdue);
        assert_eq!(rec.due_in_ms(40), Some(60));
        assert_eq!(rec.due_in_ms(140), Some(-40));
        rec.ack_tick = 120;
        assert_eq!(rec.state_at(10_000), AttentionState::Acknowledged);
        let sticky = AttentionRecord::new(AttentionClass::Critical, 0, 0, "").unwrap();
        assert_eq!(sticky.due_in_ms(1), None);
        assert_eq!(sticky.state_at(u64::MAX), AttentionState::Open);
        assert_eq!(AttentionClass::Critical.default_ttl_ms(), 0);
        assert_eq!(AttentionClass::Urgent.default_ttl_ms(), 86_400_000);
    }

    #[test]
    fn reason_is_bounded() {
        let long = "x".repeat(MAX_REASON + 1);
        assert!(AttentionRecord::new(AttentionClass::Watch, 0, 0, &long).is_err());
        assert!(AttentionRecord::new(AttentionClass::Watch, 0, 0, &"x".repeat(MAX_REASON)).is_ok());
        assert_eq!(storage_key("md/L4/k"), "sys/attention/md/L4/k");
    }
}
