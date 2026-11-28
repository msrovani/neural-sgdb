//! Contador monotônico portátil (AUD-W2-09, 1.7.1).
//!
//! `core::sync::atomic::AtomicU64` **não existe** em alvos 32-bit sem
//! `target_has_atomic = "64"` — `thumbv7em-none-eabihf`, o alvo bare-metal que
//! o crate diz suportar, é o caso concreto. O único uso no crate é "dar um id
//! único e crescente para handles internos" (ART / BQ / contador de `open`),
//! então a semântica necessária é **unicidade + monotonicidade**, não um
//! contador de 64 bits lock-free:
//!
//! - alvo com 64-bit atômico: `AtomicU64` (uma instrução, como antes);
//! - alvo 32-bit: par `hi`/`lo` de `AtomicU32` protegido por um `AtomicBool`
//!   de exclusão mútua. Sem o lock, dois `next()` concorrentes leem o MESMO
//!   par e devolvem o mesmo id — unicidade é o contrato, então o par sozinho
//!   (`fetch_add` em `lo` + carry) não basta.
//!
//! `no_std` puro: só `core::sync::atomic`.

#[cfg(target_has_atomic = "64")]
mod imp {
    use core::sync::atomic::{AtomicU64, Ordering};

    /// Contador monotônico; `next()` devolve o valor ANTERIOR (semântica
    /// `fetch_add`, idêntica ao `AtomicU64::fetch_add(1)` que substituiu).
    pub(crate) struct Counter(AtomicU64);

    impl Counter {
        pub(crate) const fn new(start: u64) -> Self {
            Self(AtomicU64::new(start))
        }

        #[inline]
        pub(crate) fn next(&self) -> u64 {
            self.0.fetch_add(1, Ordering::Relaxed)
        }
    }
}

#[cfg(not(target_has_atomic = "64"))]
mod imp {
    use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    /// Contador monotônico para alvos 32-bit (AUD-W2-09).
    ///
    /// Os dois `u32` são atualizados sob `lock`; o valor devolvido é o par
    /// anterior à incrementação, igual ao caminho de 64 bits.
    pub(crate) struct Counter {
        hi: AtomicU32,
        lo: AtomicU32,
        lock: AtomicBool,
    }

    impl Counter {
        pub(crate) const fn new(start: u64) -> Self {
            Self {
                hi: AtomicU32::new((start >> 32) as u32),
                lo: AtomicU32::new(start as u32),
                lock: AtomicBool::new(false),
            }
        }

        #[inline]
        pub(crate) fn next(&self) -> u64 {
            while self
                .lock
                .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_err()
            {
                core::hint::spin_loop();
            }
            let hi = self.hi.load(Ordering::Relaxed);
            let lo = self.lo.load(Ordering::Relaxed);
            let (nlo, carry) = lo.overflowing_add(1);
            self.lo.store(nlo, Ordering::Relaxed);
            if carry {
                self.hi.store(hi.wrapping_add(1), Ordering::Relaxed);
            }
            self.lock.store(false, Ordering::Release);
            ((hi as u64) << 32) | lo as u64
        }
    }
}

pub(crate) use imp::Counter;

#[cfg(test)]
mod tests {
    use super::Counter;

    #[test]
    fn counter_next_returns_previous_value() {
        let c = Counter::new(7);
        assert_eq!(c.next(), 7);
        assert_eq!(c.next(), 8);
        assert_eq!(c.next(), 9);
    }

    /// O aceite da W2-09: unicidade sob concorrência — o caso que o par sem
    /// lock quebraria e que o `AtomicU64` de 64 bits já garantia.
    #[cfg(feature = "std")]
    #[test]
    fn next_id_is_monotonic_and_unique_under_contention() {
        use std::collections::HashSet;
        use std::sync::Arc;

        let c = Arc::new(Counter::new(1));
        let mut handles = Vec::new();
        for _ in 0..8 {
            let c = Arc::clone(&c);
            handles.push(std::thread::spawn(move || {
                let mut ids = Vec::with_capacity(1250);
                for _ in 0..1250 {
                    ids.push(c.next());
                }
                ids
            }));
        }
        let mut all = Vec::new();
        for h in handles {
            let ids = h.join().unwrap();
            // monotônico DENTRO de cada thread (o lock serializa o par).
            assert!(ids.windows(2).all(|w| w[0] < w[1]), "ids nao monotonicos");
            all.extend(ids);
        }
        assert_eq!(all.len(), 10_000);
        let uniq: HashSet<u64> = all.into_iter().collect();
        assert_eq!(uniq.len(), 10_000, "id repetido sob contencao");
        assert_eq!(uniq.iter().min(), Some(&1));
        assert_eq!(uniq.iter().max(), Some(&10_000));
    }
}
