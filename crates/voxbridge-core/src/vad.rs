//! Détection d'activité vocale par énergie, avec plancher de bruit adaptatif
//! et prolongation (hangover). Les seuils sont provisoires : à calibrer
//! pendant les spikes S-a et S-b2.

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VadConfig {
    pub sample_rate: u32,
    /// Écart au-dessus du plancher de bruit pour déclarer de la parole (dB).
    pub threshold_db: f32,
    /// Niveau absolu minimal pour déclarer de la parole (dBFS).
    pub min_speech_dbfs: f32,
    /// Durée pendant laquelle la parole reste déclarée après la dernière trame active.
    pub hangover_ms: u32,
    /// Vitesse de remontée du plancher quand le niveau est au-dessus (dB/s).
    pub floor_rise_db_per_s: f32,
    /// Plancher initial (dBFS).
    pub initial_floor_dbfs: f32,
}

impl VadConfig {
    pub fn new(sample_rate: u32) -> Self {
        Self {
            sample_rate,
            threshold_db: 9.0,
            min_speech_dbfs: -50.0,
            hangover_ms: 300,
            floor_rise_db_per_s: 3.0,
            initial_floor_dbfs: -60.0,
        }
    }
}

/// Niveau RMS d'une trame en dBFS (−200 pour une trame vide ou nulle).
pub fn rms_dbfs(frame: &[f32]) -> f32 {
    if frame.is_empty() {
        return -200.0;
    }
    let mean_sq = frame.iter().map(|s| s * s).sum::<f32>() / frame.len() as f32;
    10.0 * mean_sq.max(1e-20).log10()
}

pub struct Vad {
    cfg: VadConfig,
    floor_dbfs: f32,
    speech: bool,
    hangover_left: usize,
    silence_samples: u64,
}

impl Vad {
    pub fn new(cfg: VadConfig) -> Self {
        Self {
            floor_dbfs: cfg.initial_floor_dbfs,
            cfg,
            speech: false,
            hangover_left: 0,
            silence_samples: 0,
        }
    }

    /// Traite une trame (idéalement 10 à 30 ms) et renvoie l'état de parole.
    pub fn process(&mut self, frame: &[f32]) -> bool {
        let level = rms_dbfs(frame);
        let frame_s = frame.len() as f32 / self.cfg.sample_rate as f32;

        // Le plancher descend immédiatement et remonte lentement : un bruit
        // de fond stable finit par ne plus être pris pour de la parole.
        // Borné en bas là où il ne change plus la décision (seul le minimum
        // absolu compte) : une trame de zéros (comblement d'entrée, micro
        // coupé) le ferait sinon tomber à −200 dB, et le bruit de fond
        // passerait pour de la parole le temps qu'il remonte (~50 s).
        if level < self.floor_dbfs {
            self.floor_dbfs = level.max(self.cfg.min_speech_dbfs - self.cfg.threshold_db);
        } else {
            self.floor_dbfs = (self.floor_dbfs + self.cfg.floor_rise_db_per_s * frame_s).min(level);
        }

        let active =
            level >= self.cfg.min_speech_dbfs && level >= self.floor_dbfs + self.cfg.threshold_db;
        if active {
            self.speech = true;
            self.hangover_left =
                self.cfg.hangover_ms as usize * self.cfg.sample_rate as usize / 1000;
            self.silence_samples = 0;
        } else if self.hangover_left > frame.len() {
            self.hangover_left -= frame.len();
        } else {
            self.hangover_left = 0;
            self.speech = false;
            self.silence_samples += frame.len() as u64;
        }
        self.speech
    }

    pub fn is_speech(&self) -> bool {
        self.speech
    }

    /// Durée du silence en cours (après la prolongation), en millisecondes.
    pub fn silence_ms(&self) -> u64 {
        self.silence_samples * 1000 / u64::from(self.cfg.sample_rate)
    }

    pub fn noise_floor_dbfs(&self) -> f32 {
        self.floor_dbfs
    }

    pub fn reset(&mut self) {
        *self = Self::new(self.cfg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: u32 = 16_000;
    const FRAME: usize = 320; // 20 ms

    fn sine(amplitude: f32, n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| amplitude * (i as f32 * 2.0 * std::f32::consts::PI * 440.0 / SR as f32).sin())
            .collect()
    }

    fn run(vad: &mut Vad, signal: &[f32]) -> Vec<bool> {
        signal.chunks(FRAME).map(|f| vad.process(f)).collect()
    }

    #[test]
    fn rms_levels() {
        assert_eq!(rms_dbfs(&[]), -200.0);
        assert!(rms_dbfs(&[0.0; 10]) < -190.0);
        // Sinus d'amplitude 1 : RMS = 1/√2 ≈ −3 dBFS.
        assert!((rms_dbfs(&sine(1.0, SR as usize)) + 3.01).abs() < 0.05);
    }

    #[test]
    fn silence_is_not_speech_and_counts_up() {
        let mut vad = Vad::new(VadConfig::new(SR));
        assert!(run(&mut vad, &vec![0.0; SR as usize]).iter().all(|&s| !s));
        assert_eq!(vad.silence_ms(), 1000);
    }

    #[test]
    fn speech_onset_then_hangover_then_silence() {
        let mut vad = Vad::new(VadConfig::new(SR));
        run(&mut vad, &vec![0.0; 8 * FRAME]);
        assert!(run(&mut vad, &sine(0.3, 25 * FRAME)).iter().all(|&s| s));
        assert_eq!(vad.silence_ms(), 0);

        // 300 ms de prolongation = 15 trames de 20 ms encore « parole ».
        let after = run(&mut vad, &vec![0.0; 30 * FRAME]);
        assert!(after[..14].iter().all(|&s| s), "{after:?}");
        assert!(after[16..].iter().all(|&s| !s), "{after:?}");
        assert!(
            (260..=320).contains(&vad.silence_ms()),
            "{}",
            vad.silence_ms()
        );
    }

    #[test]
    fn steady_noise_is_absorbed_by_floor() {
        let mut vad = Vad::new(VadConfig::new(SR));
        // Bruit stable à environ −33 dBFS : détecté au début, puis absorbé.
        let noise = sine(0.03, 20 * SR as usize);
        let states = run(&mut vad, &noise);
        assert!(states[states.len() - 50..].iter().all(|&s| !s));
        // Une voix nettement plus forte reste détectée.
        assert!(run(&mut vad, &sine(0.5, 10 * FRAME)).iter().all(|&s| s));
    }

    #[test]
    fn digital_silence_does_not_turn_background_noise_into_speech() {
        let mut vad = Vad::new(VadConfig::new(SR));
        run(&mut vad, &vec![0.0; 50 * FRAME]);
        // Bruit stable à environ −45 dBFS, au-dessus du minimum absolu.
        let states = run(&mut vad, &sine(0.008, 10 * SR as usize));
        let last_speech = states.iter().rposition(|&s| s).unwrap_or(0);
        assert!(
            last_speech * 20 < 3_000,
            "parole jusqu'à {} ms",
            last_speech * 20
        );
    }

    #[test]
    fn quiet_signal_below_absolute_minimum() {
        let mut vad = Vad::new(VadConfig::new(SR));
        // Amplitude 0,002 ≈ −57 dBFS < −50 dBFS.
        assert!(run(&mut vad, &sine(0.002, SR as usize)).iter().all(|&s| !s));
    }
}
