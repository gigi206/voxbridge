//! Mesures de latence affichées dans l'interface.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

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

/// Décalage de fin (« End Offset », métrique du papier Hibiki) : délai entre
/// la fin de la parole source et la fin de la parole traduite correspondante.
#[derive(Debug, Clone)]
pub struct EndOffsetTracker {
    pending_source_end: Option<Instant>,
    stats: Percentiles,
}

impl EndOffsetTracker {
    pub fn new(window: usize) -> Self {
        Self {
            pending_source_end: None,
            stats: Percentiles::new(window),
        }
    }

    /// La parole source vient de s'arrêter (sortie du VAD d'entrée).
    pub fn on_source_speech_end(&mut self, at: Instant) {
        self.pending_source_end = Some(at);
    }

    /// La parole traduite vient de s'arrêter (sortie du VAD de sortie).
    /// Renvoie la mesure enregistrée, s'il y en a une.
    pub fn on_translation_speech_end(&mut self, at: Instant) -> Option<Duration> {
        let start = self.pending_source_end.take()?;
        let offset = at.saturating_duration_since(start);
        self.stats.record(offset);
        Some(offset)
    }

    pub fn stats(&self) -> &Percentiles {
        &self.stats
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

    #[test]
    fn end_offset_pairs_source_and_translation() {
        let t0 = Instant::now();
        let mut tr = EndOffsetTracker::new(10);
        // Fin de traduction sans fin de source en attente : ignorée.
        assert_eq!(tr.on_translation_speech_end(t0), None);

        tr.on_source_speech_end(t0);
        assert_eq!(tr.on_translation_speech_end(t0 + ms(2800)), Some(ms(2800)));
        // La fin de source est consommée.
        assert_eq!(tr.on_translation_speech_end(t0 + ms(4000)), None);
        assert_eq!(tr.stats().percentile(0.5), Some(ms(2800)));
    }
}
