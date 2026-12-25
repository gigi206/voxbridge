//! Politique de lecture du ring de sortie (tampon de gigue), sans E/S ni
//! allocation : appelée depuis le callback temps réel de PipeWire, elle dit
//! combien d'échantillons jeter, jouer et remplacer par du silence.
//!
//! - pré-remplissage avant de jouer (absorbe la gigue du moteur ou du réseau) ;
//! - au-delà d'un plafond, on jette le plus ancien jusqu'au niveau cible
//!   (la latence ne peut pas croître indéfiniment) ;
//! - au premier branchement d'un consommateur, ou après une période sans
//!   consommateur (flux suspendu), tout ce qui attend est périmé et vidé ;
//! - un manque d'échantillons repasse en pré-remplissage plutôt que de
//!   produire des craquements répétés.

/// Seuils en échantillons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayoutConfig {
    pub prefill: usize,
    pub target: usize,
    pub max: usize,
    /// Écart entre deux appels au-delà duquel le contenu en attente est périmé.
    pub idle_flush_ns: u64,
}

impl PlayoutConfig {
    pub fn from_ms(sample_rate: u32, prefill_ms: u32, target_ms: u32, max_ms: u32) -> Self {
        let samples = |ms: u32| (u64::from(sample_rate) * u64::from(ms) / 1000) as usize;
        assert!(
            prefill_ms <= max_ms && target_ms <= max_ms,
            "seuils incohérents"
        );
        Self {
            prefill: samples(prefill_ms),
            target: samples(target_ms),
            max: samples(max_ms),
            idle_flush_ns: 500_000_000,
        }
    }
}

/// Décision pour un cycle : jeter `discard` en tête, lire `play`, puis compléter
/// avec `silence` (`play + silence` = échantillons demandés).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Plan {
    pub discard: usize,
    pub play: usize,
    pub silence: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PlayoutStats {
    /// Passages de « lecture » à « manque » (trous dans la parole).
    pub underruns: u64,
    /// Échantillons jetés (plafond dépassé ou contenu périmé).
    pub discarded: u64,
    /// Échantillons de silence produits faute de données.
    pub silence: u64,
    /// Vidages après une période sans consommateur.
    pub flushes: u64,
    /// Plus long trou (échantillons) : du manque jusqu'à la reprise de la lecture.
    pub longest_gap: u64,
}

pub struct PlayoutBuffer {
    cfg: PlayoutConfig,
    playing: bool,
    last_call_ns: Option<u64>,
    /// Durée du trou en cours (échantillons), depuis le dernier manque.
    gap: Option<u64>,
    stats: PlayoutStats,
}

impl PlayoutBuffer {
    pub fn new(cfg: PlayoutConfig) -> Self {
        Self {
            cfg,
            playing: false,
            last_call_ns: None,
            gap: None,
            stats: PlayoutStats::default(),
        }
    }

    pub fn stats(&self) -> PlayoutStats {
        self.stats
    }

    /// `available` : échantillons dans le ring ; `requested` : demandés par
    /// PipeWire ; `now_ns` : horloge monotone.
    pub fn plan(&mut self, available: usize, requested: usize, now_ns: u64) -> Plan {
        let mut plan = Plan::default();
        let mut available = available;

        // Premier appel (un consommateur vient de se brancher) ou retour après
        // une période sans consommateur : tout ce qui attend est périmé.
        if self
            .last_call_ns
            .is_none_or(|last| now_ns.saturating_sub(last) > self.cfg.idle_flush_ns)
        {
            plan.discard = available;
            available = 0;
            self.playing = false;
            self.gap = None;
            self.stats.flushes += 1;
        }
        self.last_call_ns = Some(now_ns);

        if !self.playing {
            if available < self.cfg.prefill.max(1) {
                plan.silence = requested;
                self.stats.silence += requested as u64;
                self.stats.discarded += plan.discard as u64;
                if let Some(gap) = &mut self.gap {
                    *gap += requested as u64;
                }
                return plan;
            }
            self.playing = true;
            if let Some(gap) = self.gap.take() {
                self.stats.longest_gap = self.stats.longest_gap.max(gap);
            }
        }

        if available > self.cfg.max {
            let excess = available - self.cfg.target;
            plan.discard += excess;
            available -= excess;
        }
        plan.play = available.min(requested);
        plan.silence = requested - plan.play;
        if plan.silence > 0 {
            self.stats.underruns += 1;
            self.stats.silence += plan.silence as u64;
            self.playing = false;
            self.gap = Some(plan.silence as u64);
        }
        self.stats.discarded += plan.discard as u64;
        plan
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;

    /// 24 kHz : préremplissage 100 ms, cible 100 ms, plafond 300 ms.
    fn buffer() -> PlayoutBuffer {
        PlayoutBuffer::new(PlayoutConfig::from_ms(24_000, 100, 100, 300))
    }

    /// Tampon dont le consommateur est déjà branché (premier appel, à vide).
    fn connected() -> PlayoutBuffer {
        let mut b = buffer();
        b.plan(0, 480, 0);
        b
    }

    #[test]
    fn thresholds_in_samples() {
        let cfg = PlayoutConfig::from_ms(24_000, 100, 100, 300);
        assert_eq!((cfg.prefill, cfg.target, cfg.max), (2_400, 2_400, 7_200));
    }

    /// Un manque juste avant la fin d'une phrase : le silence écrit après elle
    /// (autant que le préremplissage) fait sortir ses derniers mots.
    #[test]
    fn the_silence_after_a_sentence_lets_its_end_out() {
        let mut b = connected();
        b.plan(2_400, 2_880, 10 * MS);
        assert_eq!(b.plan(1_000, 480, 20 * MS).play, 0);
        assert_eq!(b.plan(1_000 + 2_400, 480, 30 * MS).play, 480);
    }

    #[test]
    fn waits_for_prefill_then_plays() {
        let mut b = connected();
        assert_eq!(
            b.plan(1_000, 480, 0),
            Plan {
                discard: 0,
                play: 0,
                silence: 480
            }
        );
        assert_eq!(
            b.plan(2_399, 480, 10 * MS),
            Plan {
                discard: 0,
                play: 0,
                silence: 480
            }
        );
        assert_eq!(
            b.plan(2_400, 480, 20 * MS),
            Plan {
                discard: 0,
                play: 480,
                silence: 0
            }
        );
        // En lecture, on continue même sous le seuil de préremplissage.
        assert_eq!(
            b.plan(500, 480, 30 * MS),
            Plan {
                discard: 0,
                play: 480,
                silence: 0
            }
        );
        // 480 du branchement + 2 × 480 en préremplissage.
        assert_eq!(b.stats().silence, 1_440);
    }

    #[test]
    fn underrun_returns_to_prefill() {
        let mut b = connected();
        b.plan(2_400, 480, 0);
        assert_eq!(
            b.plan(100, 480, 10 * MS),
            Plan {
                discard: 0,
                play: 100,
                silence: 380
            }
        );
        assert_eq!(b.stats().underruns, 1);
        // Plus de lecture tant que le préremplissage n'est pas atteint.
        assert_eq!(
            b.plan(1_000, 480, 20 * MS),
            Plan {
                discard: 0,
                play: 0,
                silence: 480
            }
        );
        // Reprise : le trou a duré 380 + 480 échantillons.
        assert_eq!(b.stats().longest_gap, 0);
        b.plan(2_400, 480, 30 * MS);
        assert_eq!(b.stats().longest_gap, 860);
    }

    #[test]
    fn excess_is_trimmed_to_target() {
        let mut b = connected();
        b.plan(2_400, 480, 0);
        // 10 000 > plafond 7 200 : on jette jusqu'à la cible 2 400.
        assert_eq!(
            b.plan(10_000, 480, 10 * MS),
            Plan {
                discard: 7_600,
                play: 480,
                silence: 0
            }
        );
        assert_eq!(b.stats().discarded, 7_600);
        // Sous le plafond : rien n'est jeté.
        assert_eq!(
            b.plan(7_200, 480, 20 * MS),
            Plan {
                discard: 0,
                play: 480,
                silence: 0
            }
        );
    }

    #[test]
    fn stale_content_is_flushed_after_idle_period() {
        let mut b = connected();
        b.plan(2_400, 480, 0);
        // 2 s sans appel (personne n'écoutait) : 5 000 échantillons périmés jetés.
        assert_eq!(
            b.plan(5_000, 480, 2_000 * MS),
            Plan {
                discard: 5_000,
                play: 0,
                silence: 480
            }
        );
        let s = b.stats();
        // Le branchement compte déjà un vidage (à vide).
        assert_eq!((s.flushes, s.discarded), (2, 5_000));
        // Puis préremplissage normal avec le contenu frais.
        assert_eq!(
            b.plan(2_400, 480, 2_010 * MS),
            Plan {
                discard: 0,
                play: 480,
                silence: 0
            }
        );
    }

    #[test]
    fn first_call_flushes_content_accumulated_before_any_consumer() {
        let mut b = buffer();
        assert_eq!(
            b.plan(3_000, 480, 5_000 * MS),
            Plan {
                discard: 3_000,
                play: 0,
                silence: 480
            }
        );
        assert_eq!(b.stats().flushes, 1);
    }
}
