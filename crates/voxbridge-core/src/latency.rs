//! Mesures de latence affichées dans l'interface.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::config::Side;
use crate::engine::EngineEvent;
use crate::vad::{Vad, VadConfig, rms_dbfs};

/// Fenêtre glissante de durées avec calcul de percentiles (rang le plus proche).
#[derive(Debug, Clone)]
pub struct Percentiles {
    window: VecDeque<Duration>,
    capacity: usize,
}

impl Percentiles {
    pub fn new(capacity: usize) -> Self {
        assert!(capacity > 0);
        Self {
            window: VecDeque::with_capacity(capacity),
            capacity,
        }
    }

    pub fn record(&mut self, d: Duration) {
        if self.window.len() == self.capacity {
            self.window.pop_front();
        }
        self.window.push_back(d);
    }

    pub fn len(&self) -> usize {
        self.window.len()
    }

    pub fn is_empty(&self) -> bool {
        self.window.is_empty()
    }

    /// Percentile `q` dans [0, 1] ; `None` si aucune mesure.
    pub fn percentile(&self, q: f64) -> Option<Duration> {
        if self.window.is_empty() {
            return None;
        }
        let mut sorted: Vec<Duration> = self.window.iter().copied().collect();
        sorted.sort_unstable();
        let rank = (q.clamp(0.0, 1.0) * sorted.len() as f64).ceil() as usize;
        Some(sorted[rank.saturating_sub(1)])
    }
}

/// Période minimale entre deux événements `Levels`.
const LEVELS_PERIOD: Duration = Duration::from_millis(100);

/// Silence d'entrée confirmant une fin de phrase (les pauses plus courtes
/// sont internes à la phrase).
const SOURCE_PHRASE_SILENCE: Duration = Duration::from_millis(1_500);
/// Silence de sortie confirmant la fin de la traduction d'une phrase.
const TRANSLATION_PHRASE_SILENCE: Duration = Duration::from_millis(1_000);
/// Au-delà, la fin de traduction ne correspond pas à cette phrase (sortie sans
/// silence pendant longtemps) : l'appariement est abandonné.
const MAX_PLAUSIBLE_OFFSET: Duration = Duration::from_secs(15);

/// Fin de parole confirmée seulement après un silence suffisamment long.
struct PhraseEnd {
    min_silence: Duration,
    candidate: Option<Instant>,
}

impl PhraseEnd {
    fn new(min_silence: Duration) -> Self {
        Self {
            min_silence,
            candidate: None,
        }
    }

    /// `ended` : instant de fin si la parole vient de s'arrêter.
    fn on_vad(&mut self, speech: bool, ended: Option<Instant>) {
        if speech {
            self.candidate = None;
        } else if ended.is_some() {
            self.candidate = ended;
        }
    }

    /// Renvoie la fin de phrase dès que le silence qui la suit est assez long.
    fn poll(&mut self, now: Instant) -> Option<Instant> {
        let c = self.candidate?;
        (now.duration_since(c) >= self.min_silence).then(|| {
            self.candidate = None;
            c
        })
    }
}

/// Observe l'audio entrant et sortant d'un moteur : niveaux et décalage de
/// fin de phrase (fin de la phrase source → fin de sa traduction). Les fins
/// de parole sont datées en retranchant la prolongation du VAD.
pub struct LatencyTap {
    side: Side,
    input_vad: Vad,
    output_vad: Vad,
    hangover: Duration,
    source_end: PhraseEnd,
    translation_end: PhraseEnd,
    confirmed_source: Option<Instant>,
    confirmed_translation: Option<Instant>,
    offsets: Percentiles,
    input_peak: f32,
    output_peak: f32,
    last_levels: Option<Instant>,
}

impl LatencyTap {
    pub fn new(side: Side, input_rate: u32, output_rate: u32) -> Self {
        let (input_cfg, output_cfg) = (VadConfig::new(input_rate), VadConfig::new(output_rate));
        Self {
            side,
            hangover: Duration::from_millis(u64::from(input_cfg.hangover_ms)),
            input_vad: Vad::new(input_cfg),
            output_vad: Vad::new(output_cfg),
            source_end: PhraseEnd::new(SOURCE_PHRASE_SILENCE),
            translation_end: PhraseEnd::new(TRANSLATION_PHRASE_SILENCE),
            confirmed_source: None,
            confirmed_translation: None,
            offsets: Percentiles::new(1_000),
            input_peak: -200.0,
            output_peak: -200.0,
            last_levels: None,
        }
    }

    /// Audio source passé au moteur. Renvoie vrai s'il contient de la parole.
    pub fn input(&mut self, pcm: &[f32], now: Instant) -> bool {
        let was = self.input_vad.is_speech();
        let speech = self.input_vad.process(pcm);
        self.source_end
            .on_vad(speech, (was && !speech).then(|| now - self.hangover));
        self.input_peak = self.input_peak.max(rms_dbfs(pcm));
        speech
    }

    /// Audio traduit produit par le moteur ; renvoie un `EndOffset` quand une
    /// phrase et sa traduction sont toutes deux terminées.
    pub fn output(&mut self, pcm: &[f32], now: Instant) -> Option<EngineEvent> {
        let was = self.output_vad.is_speech();
        let speech = self.output_vad.process(pcm);
        self.translation_end
            .on_vad(speech, (was && !speech).then(|| now - self.hangover));
        self.output_peak = self.output_peak.max(rms_dbfs(pcm));

        if let Some(end) = self.source_end.poll(now) {
            self.confirmed_source = Some(end);
        }
        if let Some(end) = self.translation_end.poll(now) {
            self.confirmed_translation = Some(end);
        }
        let (source, translation) = (self.confirmed_source?, self.confirmed_translation?);
        self.confirmed_translation = None;
        if translation < source {
            // Fin d'une traduction antérieure : on attend la suivante.
            return None;
        }
        self.confirmed_source = None;
        let duration = translation - source;
        if duration > MAX_PLAUSIBLE_OFFSET {
            return None;
        }
        self.offsets.record(duration);
        Some(EngineEvent::EndOffset {
            side: self.side,
            duration,
        })
    }

    /// Niveaux depuis le dernier appel, au plus toutes les 100 ms.
    pub fn levels(&mut self, now: Instant) -> Option<EngineEvent> {
        if self
            .last_levels
            .is_some_and(|t| now.duration_since(t) < LEVELS_PERIOD)
        {
            return None;
        }
        self.last_levels = Some(now);
        let event = EngineEvent::Levels {
            side: self.side,
            input_dbfs: self.input_peak,
            output_dbfs: self.output_peak,
        };
        self.input_peak = -200.0;
        self.output_peak = -200.0;
        Some(event)
    }

    pub fn end_offsets(&self) -> &Percentiles {
        &self.offsets
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(v: u64) -> Duration {
        Duration::from_millis(v)
    }

    #[test]
    fn percentiles_nearest_rank() {
        let mut p = Percentiles::new(100);
        assert_eq!(p.percentile(0.5), None);
        for v in 1..=100 {
            p.record(ms(v));
        }
        assert_eq!(p.percentile(0.5), Some(ms(50)));
        assert_eq!(p.percentile(0.95), Some(ms(95)));
        assert_eq!(p.percentile(0.99), Some(ms(99)));
        assert_eq!(p.percentile(1.0), Some(ms(100)));
        assert_eq!(p.percentile(0.0), Some(ms(1)));
    }

    #[test]
    fn window_drops_oldest() {
        let mut p = Percentiles::new(3);
        for v in [1000, 1, 2, 3] {
            p.record(ms(v));
        }
        assert_eq!(p.len(), 3);
        assert_eq!(p.percentile(1.0), Some(ms(3)));
    }

    fn tone(n: usize) -> Vec<f32> {
        (0..n).map(|i| 0.3 * (i as f32 * 0.1).sin()).collect()
    }

    #[test]
    fn tap_measures_end_offset_between_input_and_output_speech() {
        let t0 = Instant::now();
        let mut tap = LatencyTap::new(Side::Outgoing, 16_000, 24_000);
        let at = |t: u64| t0 + ms(t);
        // Entrée : 1 s de parole puis silence, par blocs de 100 ms.
        for i in 0..10 {
            assert!(tap.input(&tone(1_600), at(i * 100)));
        }
        for i in 10..20 {
            tap.input(&[0.0; 1_600], at(i * 100));
        }
        // Sortie : parole de 0,5 s à 3,8 s, puis silence, par blocs de 100 ms.
        let mut offsets = Vec::new();
        for i in 5..60 {
            let pcm = if i < 38 {
                tone(2_400)
            } else {
                vec![0.0; 2_400]
            };
            offsets.extend(tap.output(&pcm, at(i * 100)));
        }
        let [EngineEvent::EndOffset { duration, .. }] = offsets.as_slice() else {
            panic!("{offsets:?}");
        };
        // Fin source ≈ 1,0 s, fin traduite ≈ 3,8 s.
        assert!(
            (2_600..=3_000).contains(&duration.as_millis()),
            "{duration:?}"
        );
    }

    #[test]
    fn implausible_offsets_are_dropped() {
        let t0 = Instant::now();
        let mut tap = LatencyTap::new(Side::Outgoing, 16_000, 24_000);
        let at = |t: u64| t0 + ms(t);
        // Source : 1 s de parole ; sortie : parole jusqu'à 21 s → 20 s d'écart.
        // La sortie a des micro-pauses de 100 ms, comme de la vraie parole (un
        // son constant finirait absorbé par le plancher de bruit du VAD).
        let mut events = Vec::new();
        for i in 0..240 {
            let input = if i < 10 {
                tone(1_600)
            } else {
                vec![0.0; 1_600]
            };
            tap.input(&input, at(i * 100));
            let output = if i < 210 && i % 3 != 2 {
                tone(2_400)
            } else {
                vec![0.0; 2_400]
            };
            events.extend(tap.output(&output, at(i * 100)));
        }
        assert!(events.is_empty(), "{events:?}");
    }

    #[test]
    fn short_pauses_are_not_phrase_ends() {
        let t0 = Instant::now();
        let mut tap = LatencyTap::new(Side::Outgoing, 16_000, 24_000);
        let at = |t: u64| t0 + ms(t);
        let mut events = Vec::new();
        // Entrée : parole, pause de 0,8 s, parole ; sortie : parole avec une pause de 0,5 s.
        for i in 0..40 {
            let input = if (10..18).contains(&i) {
                vec![0.0; 1_600]
            } else {
                tone(1_600)
            };
            tap.input(&input, at(i * 100));
            let output = if (20..25).contains(&i) {
                vec![0.0; 2_400]
            } else {
                tone(2_400)
            };
            events.extend(tap.output(&output, at(i * 100)));
        }
        assert!(events.is_empty(), "{events:?}");
    }

    #[test]
    fn levels_are_rate_limited_and_reset() {
        let t0 = Instant::now();
        let mut tap = LatencyTap::new(Side::Incoming, 16_000, 24_000);
        tap.input(&tone(160), t0);
        let Some(EngineEvent::Levels {
            input_dbfs,
            output_dbfs,
            ..
        }) = tap.levels(t0)
        else {
            panic!("niveaux attendus");
        };
        assert!(input_dbfs > -20.0 && output_dbfs <= -199.0);
        assert!(tap.levels(t0 + ms(50)).is_none());
        let Some(EngineEvent::Levels { input_dbfs, .. }) = tap.levels(t0 + ms(100)) else {
            panic!("niveaux attendus");
        };
        assert!(input_dbfs <= -199.0, "remis à zéro");
    }
}
