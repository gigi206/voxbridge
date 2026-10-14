//! Mixage du son original et de la traduction côté entrant.

use crate::config::{OriginalMix, Side};

/// Façon de capturer le son de l'application.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureMethod {
    /// L'appli est redirigée vers un null sink privé dont on capture le
    /// moniteur ; c'est voxbridge qui rejoue l'original.
    NullSinkRedirect,
    /// Liens directs vers les ports de l'appli, routage non modifié.
    DirectLinks,
}

impl OriginalMix {
    pub fn capture_method(&self) -> CaptureMethod {
        match self {
            OriginalMix::Ducked { .. } | OriginalMix::Muted => CaptureMethod::NullSinkRedirect,
            OriginalMix::Unchanged => CaptureMethod::DirectLinks,
        }
    }

    /// Vrai si voxbridge doit rejouer l'original dans le casque.
    pub fn replays_original(&self) -> bool {
        matches!(self, OriginalMix::Ducked { .. })
    }
}

/// Valeur de `echoTargetLanguage` pour Gemini : faut-il répéter la parole
/// déjà dans la langue cible ?
/// - sortant : oui, sinon le micro virtuel serait muet quand on parle déjà la langue cible ;
/// - entrant : seulement si l'original est coupé, sinon on l'entend déjà.
pub fn echo_target_language(side: Side, mix: &OriginalMix) -> bool {
    match side {
        Side::Outgoing => true,
        Side::Incoming => matches!(mix, OriginalMix::Muted),
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DuckerTiming {
    /// Constante de temps de la descente du gain.
    pub attack_ms: f32,
    /// Constante de temps de la remontée du gain.
    pub release_ms: f32,
    /// Maintien de l'atténuation après la fin de la traduction (évite le pompage entre les mots).
    pub hold_ms: f32,
    /// Crête au-dessus de laquelle un bloc de traduction est considéré actif.
    pub activity_threshold: f32,
}

impl Default for DuckerTiming {
    fn default() -> Self {
        Self {
            attack_ms: 50.0,
            release_ms: 300.0,
            hold_ms: 200.0,
            activity_threshold: 0.01,
        }
    }
}

/// Abaisse l'original pendant que la traduction joue, avec un gain lissé
/// échantillon par échantillon pour éviter les clics.
pub struct Ducker {
    floor: f32,
    attack_coef: f32,
    release_coef: f32,
    hold_samples: usize,
    hold_left: usize,
    activity_threshold: f32,
    gain: f32,
}

fn smoothing_coef(time_ms: f32, sample_rate: u32) -> f32 {
    1.0 - (-1000.0 / (time_ms.max(0.001) * sample_rate as f32)).exp()
}

impl Ducker {
    pub fn new(sample_rate: u32, floor: f32, timing: DuckerTiming) -> Self {
        Self {
            floor: floor.clamp(0.0, 1.0),
            attack_coef: smoothing_coef(timing.attack_ms, sample_rate),
            release_coef: smoothing_coef(timing.release_ms, sample_rate),
            hold_samples: (timing.hold_ms * sample_rate as f32 / 1000.0) as usize,
            hold_left: 0,
            activity_threshold: timing.activity_threshold,
            gain: 1.0,
        }
    }

    pub fn set_floor(&mut self, floor: f32) {
        self.floor = floor.clamp(0.0, 1.0);
    }

    pub fn gain(&self) -> f32 {
        self.gain
    }

    /// Fait avancer l'enveloppe sur un bloc de traduction et renvoie le gain
    /// à appliquer à l'original à la fin de ce bloc. Appelée par le callback
    /// temps réel de la traduction ; le flux de l'original lit ce gain.
    pub fn advance(&mut self, translation: &[f32]) -> f32 {
        let peak = translation.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        if peak > self.activity_threshold {
            self.hold_left = self.hold_samples;
        } else {
            self.hold_left = self.hold_left.saturating_sub(translation.len());
        }
        let target = if self.hold_left > 0 { self.floor } else { 1.0 };
        let coef = if target < self.gain {
            self.attack_coef
        } else {
            self.release_coef
        };
        // Lissage exponentiel par échantillon, sous forme fermée sur le bloc.
        self.gain = target + (self.gain - target) * (1.0 - coef).powi(translation.len() as i32);
        self.gain
    }
}

/// Applique un gain passant linéairement de `from` à `to` sur des trames
/// entrelacées de `channels` canaux : pas de saut audible entre deux blocs.
pub fn apply_gain_ramp(samples: &mut [f32], channels: usize, from: f32, to: f32) {
    let channels = channels.max(1);
    let frames = samples.len() / channels;
    if frames == 0 {
        return;
    }
    let step = (to - from) / frames as f32;
    for (i, frame) in samples.chunks_mut(channels).enumerate() {
        let g = from + step * (i + 1) as f32;
        frame.iter_mut().for_each(|s| *s *= g);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: u32 = 24_000;
    const BLOCK: usize = 480; // 20 ms

    #[test]
    fn mode_mapping() {
        let ducked = OriginalMix::Ducked { level: 0.2 };
        assert_eq!(ducked.capture_method(), CaptureMethod::NullSinkRedirect);
        assert_eq!(
            OriginalMix::Muted.capture_method(),
            CaptureMethod::NullSinkRedirect
        );
        assert_eq!(
            OriginalMix::Unchanged.capture_method(),
            CaptureMethod::DirectLinks
        );

        assert!(ducked.replays_original());
        assert!(!OriginalMix::Muted.replays_original());
        assert!(!OriginalMix::Unchanged.replays_original());

        for mix in [ducked, OriginalMix::Unchanged, OriginalMix::Muted] {
            assert!(echo_target_language(Side::Outgoing, &mix));
        }
        assert!(!echo_target_language(Side::Incoming, &ducked));
        assert!(!echo_target_language(
            Side::Incoming,
            &OriginalMix::Unchanged
        ));
        assert!(echo_target_language(Side::Incoming, &OriginalMix::Muted));
    }

    /// Fait tourner le ducker `blocks` blocs et renvoie le gain après chaque bloc.
    fn run(d: &mut Ducker, blocks: usize, translation_level: f32) -> Vec<f32> {
        let translation = vec![translation_level; BLOCK];
        (0..blocks).map(|_| d.advance(&translation)).collect()
    }

    #[test]
    fn no_translation_keeps_full_gain() {
        let mut d = Ducker::new(SR, 0.2, DuckerTiming::default());
        assert!(run(&mut d, 50, 0.0).iter().all(|&g| g == 1.0));
    }

    #[test]
    fn ducks_to_floor_then_holds_then_releases() {
        let mut d = Ducker::new(SR, 0.2, DuckerTiming::default());
        // 500 ms de traduction : ≥ 5 constantes de temps d'attaque.
        let g = run(&mut d, 25, 0.3);
        assert!((g[24] - 0.2).abs() < 0.01, "gain {}", g[24]);

        // Silence de la traduction : maintien 200 ms (10 blocs) puis remontée.
        let g = run(&mut d, 100, 0.0);
        assert!((g[8] - 0.2).abs() < 0.01, "maintien rompu : {}", g[8]);
        assert!(g[99] > 0.98, "remontée incomplète : {}", g[99]);
    }

    #[test]
    fn block_size_does_not_change_the_envelope() {
        // Même durée de traduction, découpée en blocs de tailles différentes.
        let (mut a, mut b) = (
            Ducker::new(SR, 0.2, DuckerTiming::default()),
            Ducker::new(SR, 0.2, DuckerTiming::default()),
        );
        let ga = (0..10).map(|_| a.advance(&[0.3; 240])).last().unwrap();
        let gb = b.advance(&[0.3; 2_400]);
        assert!((ga - gb).abs() < 1e-4, "{ga} vs {gb}");
    }

    #[test]
    fn gain_ramp_has_no_jumps() {
        // Stéréo, 1024 trames, gain de 1 vers 0,2 : pas maximal = 0,8 / 1024.
        let mut samples = vec![1.0f32; 2_048];
        apply_gain_ramp(&mut samples, 2, 1.0, 0.2);
        let max_step = samples
            .chunks(2)
            .map(|f| f[0])
            .collect::<Vec<_>>()
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0f32, f32::max);
        assert!(max_step <= 0.8 / 1024.0 + 1e-6, "{max_step}");
        assert!((samples[2_046] - 0.2).abs() < 1e-6);
        assert_eq!(samples[0], samples[1], "même gain sur les deux canaux");
    }
}
