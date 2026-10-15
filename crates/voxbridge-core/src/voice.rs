//! Sortie audio d'un moteur et point d'extension pour un futur étage de
//! conversion de voix (clonage), appliqué avant l'écriture dans le ring.

use std::time::{Duration, Instant};

/// Étage de traitement appliqué à l'audio traduit (ex. conversion de voix).
/// Appelé hors du thread temps réel : allocations autorisées.
pub trait VoiceStage: Send {
    fn process(&mut self, pcm: &mut [f32], sample_rate: u32);

    /// Latence ajoutée par l'étage, pour l'affichage.
    fn latency_ms(&self) -> u32 {
        0
    }
}

/// Destination de l'audio produit par un moteur : étages de voix puis ring
/// buffer lu par le thread PipeWire. Sans étage, l'audio passe tel quel.
pub struct OutputSink {
    producer: rtrb::Producer<f32>,
    stages: Vec<Box<dyn VoiceStage>>,
    sample_rate: u32,
    dropped: u64,
    written: u64,
}

impl OutputSink {
    pub fn new(producer: rtrb::Producer<f32>, sample_rate: u32) -> Self {
        Self {
            producer,
            stages: Vec::new(),
            sample_rate,
            dropped: 0,
            written: 0,
        }
    }

    pub fn with_stage(mut self, stage: Box<dyn VoiceStage>) -> Self {
        self.stages.push(stage);
        self
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Applique les étages puis écrit dans le ring. Ce qui ne tient pas est
    /// jeté (le lecteur est en retard) et compté. Renvoie le nombre écrit.
    pub fn write(&mut self, pcm: &mut [f32]) -> usize {
        for stage in &mut self.stages {
            stage.process(pcm, self.sample_rate);
        }
        let n = pcm.len().min(self.producer.slots());
        if n > 0 {
            let chunk = self
                .producer
                .write_chunk_uninit(n)
                .expect("n <= slots() garanti ci-dessus");
            chunk.fill_from_iter(pcm[..n].iter().copied());
        }
        self.dropped += (pcm.len() - n) as u64;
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

    /// Échantillons jetés faute de place depuis la création.
    pub fn dropped_samples(&self) -> u64 {
        self.dropped
    }

    /// Latence cumulée des étages de voix.
    pub fn stages_latency_ms(&self) -> u32 {
        self.stages.iter().map(|s| s.latency_ms()).sum()
    }

    /// Vrai si le lecteur (thread PipeWire) a disparu.
    pub fn is_abandoned(&self) -> bool {
        self.producer.is_abandoned()
    }
}

/// Détecte que personne ne lit la sortie (ex. aucune appli n'utilise « Micro
/// traduit ») : de l'audio attend dans le ring et rien n'en sort depuis
/// `timeout`. Un ring vide ne prouve rien : il relance l'attente.
pub struct ConsumerWatch {
    timeout: Duration,
    last_consumed: u64,
    last_progress: Instant,
    absent: bool,
}

impl ConsumerWatch {
    pub fn new(timeout: Duration, now: Instant) -> Self {
        Self {
            timeout,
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
        let absent = now.duration_since(self.last_progress) >= self.timeout;
        (absent != self.absent).then(|| {
            self.absent = absent;
            absent
        })
    }

    pub fn is_absent(&self) -> bool {
        self.absent
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Gain(f32);
    impl VoiceStage for Gain {
        fn process(&mut self, pcm: &mut [f32], _sample_rate: u32) {
            pcm.iter_mut().for_each(|s| *s *= self.0);
        }
        fn latency_ms(&self) -> u32 {
            5
        }
    }

    struct Offset(f32);
    impl VoiceStage for Offset {
        fn process(&mut self, pcm: &mut [f32], _sample_rate: u32) {
            pcm.iter_mut().for_each(|s| *s += self.0);
        }
    }

    fn drain(consumer: &mut rtrb::Consumer<f32>) -> Vec<f32> {
        std::iter::from_fn(|| consumer.pop().ok()).collect()
    }

    #[test]
    fn passthrough_without_stage() {
        let (p, mut c) = rtrb::RingBuffer::new(8);
        let mut sink = OutputSink::new(p, 24_000);
        assert_eq!(sink.write(&mut [0.1, 0.2, 0.3]), 3);
        assert_eq!(sink.buffered(), 3);
        assert_eq!(drain(&mut c), vec![0.1, 0.2, 0.3]);
        assert_eq!(sink.buffered(), 0);
    }

    #[test]
    fn stages_are_applied_in_order() {
        let (p, mut c) = rtrb::RingBuffer::new(8);
        let mut sink = OutputSink::new(p, 24_000)
            .with_stage(Box::new(Gain(2.0)))
            .with_stage(Box::new(Offset(0.25)));
        sink.write(&mut [0.5]);
        // 0,5 × 2 + 0,25 (l'ordre inverse donnerait 1,5).
        assert_eq!(drain(&mut c), vec![1.25]);
        assert_eq!(sink.stages_latency_ms(), 5);
    }

    #[test]
    fn overflow_is_dropped_and_counted() {
        let (p, mut c) = rtrb::RingBuffer::new(4);
        let mut sink = OutputSink::new(p, 24_000);
        assert_eq!(sink.write(&mut [1.0; 6]), 4);
        assert_eq!(sink.dropped_samples(), 2);
        assert_eq!(drain(&mut c).len(), 4);
        drop(c);
        assert!(sink.is_abandoned());
    }

    #[test]
    fn consumed_counts_what_left_the_ring() {
        let (p, mut c) = rtrb::RingBuffer::new(8);
        let mut sink = OutputSink::new(p, 24_000);
        sink.write(&mut [0.0; 5]);
        assert_eq!(sink.consumed(), 0);
        c.pop().unwrap();
        c.pop().unwrap();
        assert_eq!((sink.consumed(), sink.buffered()), (2, 3));
    }

    #[test]
    fn consumer_watch_detects_unread_output_then_its_return() {
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let mut w = ConsumerWatch::new(Duration::from_secs(1), t0);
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
        let mut w = ConsumerWatch::new(Duration::from_secs(1), t0);
        // Lecture par cycles de 500 ms (grand quantum) : jamais absent.
        for i in 1..20u64 {
            let now = t0 + Duration::from_millis(100 * i);
            let consumed = 12_000 * (i / 5);
            assert_eq!(w.update(consumed, 6_000, now), None, "à {} ms", 100 * i);
        }
    }
}
