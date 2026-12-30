//! Sortie audio d'un moteur, et détection d'une sortie que personne ne lit.

use std::time::{Duration, Instant};

use crate::config::Side;
use crate::i18n::tr;

/// Destination de l'audio produit par un moteur : le ring buffer lu par le
/// thread PipeWire.
pub struct OutputSink {
    producer: rtrb::Producer<f32>,
    written: u64,
}

impl OutputSink {
    pub fn new(producer: rtrb::Producer<f32>) -> Self {
        Self {
            producer,
            written: 0,
        }
    }

    /// Écrit dans le ring. Ce qui ne tient pas est jeté (le lecteur est en
    /// retard). Renvoie le nombre écrit.
    pub fn write(&mut self, pcm: &[f32]) -> usize {
        let n = pcm.len().min(self.producer.slots());
        if n > 0 {
            let chunk = self
                .producer
                .write_chunk_uninit(n)
                .expect("n <= slots() garanti ci-dessus");
            chunk.fill_from_iter(pcm[..n].iter().copied());
        }
        self.written += n as u64;
        n
    }

    /// Échantillons écrits et pas encore lus par le thread PipeWire.
    pub fn buffered(&self) -> usize {
        self.producer.buffer().capacity() - self.producer.slots()
    }

    /// Échantillons sortis du ring depuis la création (lus ou vidés par le
    /// thread PipeWire).
    pub fn consumed(&self) -> u64 {
        self.written.saturating_sub(self.buffered() as u64)
    }

    /// Vrai si le lecteur (thread PipeWire) a disparu.
    pub fn is_abandoned(&self) -> bool {
        self.producer.is_abandoned()
    }
}

/// Rien ne sort du ring depuis ce délai : personne n'écoute la sortie.
const NO_CONSUMER: Duration = Duration::from_secs(1);

/// Détecte que personne ne lit la sortie (ex. aucune appli n'utilise « Micro
/// traduit ») : de l'audio attend dans le ring et rien n'en sort depuis
/// [`NO_CONSUMER`]. Un ring vide ne prouve rien : il relance l'attente.
pub struct ConsumerWatch {
    last_consumed: u64,
    last_progress: Instant,
    absent: bool,
}

impl ConsumerWatch {
    pub fn new(now: Instant) -> Self {
        Self {
            last_consumed: 0,
            last_progress: now,
            absent: false,
        }
    }

    /// `consumed` et `buffered` : relevés de l'[`OutputSink`]. Renvoie le
    /// nouvel état (vrai = personne ne lit) quand il change.
    pub fn update(&mut self, consumed: u64, buffered: usize, now: Instant) -> Option<bool> {
        if consumed != self.last_consumed || buffered == 0 {
            self.last_consumed = consumed;
            self.last_progress = now;
        }
        let absent = now.duration_since(self.last_progress) >= NO_CONSUMER;
        (absent != self.absent).then(|| {
            self.absent = absent;
            absent
        })
    }

    pub fn is_absent(&self) -> bool {
        self.absent
    }

    /// Ce que [`Self::update`] vient de rendre, à dire de la sortie de `side`.
    pub fn notice(side: Side, absent: bool) -> String {
        if !absent {
            return tr!("core_voice.output_played_again").into();
        }
        let hint = match side {
            Side::Outgoing => tr!("core_voice.no_app_is_using_the_translated"),
            Side::Incoming => tr!("core_voice.audio_output_unavailable"),
        };
        tr!("core_voice.output_not_played_the_translation_isnt")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn drain(consumer: &mut rtrb::Consumer<f32>) -> Vec<f32> {
        std::iter::from_fn(|| consumer.pop().ok()).collect()
    }

    #[test]
    fn what_is_written_is_read_as_is() {
        let (p, mut c) = rtrb::RingBuffer::new(8);
        let mut sink = OutputSink::new(p);
        assert_eq!(sink.write(&[0.1, 0.2, 0.3]), 3);
        assert_eq!(sink.buffered(), 3);
        assert_eq!(drain(&mut c), vec![0.1, 0.2, 0.3]);
        assert_eq!(sink.buffered(), 0);
    }

    #[test]
    fn what_does_not_fit_is_dropped() {
        let (p, mut c) = rtrb::RingBuffer::new(4);
        let mut sink = OutputSink::new(p);
        assert_eq!(sink.write(&[1.0; 6]), 4);
        assert_eq!(drain(&mut c).len(), 4);
        drop(c);
        assert!(sink.is_abandoned());
    }

    #[test]
    fn consumed_counts_what_left_the_ring() {
        let (p, mut c) = rtrb::RingBuffer::new(8);
        let mut sink = OutputSink::new(p);
        sink.write(&[0.0; 5]);
        assert_eq!(sink.consumed(), 0);
        c.pop().unwrap();
        c.pop().unwrap();
        assert_eq!((sink.consumed(), sink.buffered()), (2, 3));
    }

    #[test]
    fn consumer_watch_detects_unread_output_then_its_return() {
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let mut w = ConsumerWatch::new(t0);
        // Ring vide : rien ne prouve l'absence, même longtemps.
        assert_eq!(w.update(0, 0, ms(5_000)), None);
        // De l'audio attend et rien ne sort : absent après 1 s.
        assert_eq!(w.update(0, 2_400, ms(5_100)), None);
        assert_eq!(w.update(0, 4_800, ms(6_000)), Some(true));
        assert!(w.is_absent());
        assert_eq!(w.update(0, 4_800, ms(9_000)), None);
        // Le lecteur revient (le ring est vidé ou lu) : présent aussitôt.
        assert_eq!(w.update(4_800, 0, ms(9_100)), Some(false));
        assert!(!w.is_absent());
    }

    #[test]
    fn consumer_watch_tolerates_slow_cycles() {
        let t0 = Instant::now();
        let mut w = ConsumerWatch::new(t0);
        // Lecture par cycles de 500 ms (grand quantum) : jamais absent.
        for i in 1..20u64 {
            let now = t0 + Duration::from_millis(100 * i);
            let consumed = 12_000 * (i / 5);
            assert_eq!(w.update(consumed, 6_000, now), None, "à {} ms", 100 * i);
        }
    }
}
