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

    /// Écrit `original × gain + traduction` dans `out` (tranches de même longueur).
    pub fn mix(&mut self, original: &[f32], translation: &[f32], out: &mut [f32]) {
        assert!(original.len() == translation.len() && translation.len() == out.len());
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
        for ((o, t), y) in original.iter().zip(translation).zip(out.iter_mut()) {
            self.gain += (target - self.gain) * coef;
            *y = (o * self.gain + t).clamp(-1.0, 1.0);
        }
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

    /// Fait tourner le ducker `blocks` blocs et renvoie le gain après chaque échantillon.
    fn run(d: &mut Ducker, blocks: usize, translation_level: f32) -> Vec<f32> {
        let original = vec![0.5; BLOCK];
        let translation = vec![translation_level; BLOCK];
        let mut out = vec![0.0; BLOCK];
        let mut gains = Vec::new();
        for _ in 0..blocks {
            d.mix(&original, &translation, &mut out);
            gains.push(d.gain());
        }
        gains
    }

    #[test]
    fn no_translation_leaves_original_untouched() {
        let mut d = Ducker::new(SR, 0.2, DuckerTiming::default());
        let original: Vec<f32> = (0..BLOCK)
            .map(|i| (i as f32 / BLOCK as f32) - 0.5)
            .collect();
        let mut out = vec![0.0; BLOCK];
        d.mix(&original, &vec![0.0; BLOCK], &mut out);
        assert_eq!(out, original);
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
    fn gain_changes_without_clicks() {
        let mut d = Ducker::new(SR, 0.0, DuckerTiming::default());
        let original = vec![0.5; BLOCK];
        let mut out = vec![0.0; BLOCK];
        let mut prev = 1.0f32;
        let mut max_step = 0.0f32;
        for i in 0..100 {
            let level = if i < 50 { 0.3 } else { 0.0 };
            d.mix(&original, &vec![level; BLOCK], &mut out);
            // Traduction et original constants : la variation vient du seul gain.
            for &y in &out {
                let g = (y - level) / 0.5;
                max_step = max_step.max((g - prev).abs());
                prev = g;
            }
        }
        // Constante de 50 ms à 24 kHz → pas maximal ≈ 1/1200.
        assert!(max_step < 0.002, "saut de gain {max_step}");
    }

    #[test]
    fn output_is_clamped() {
        let mut d = Ducker::new(SR, 1.0, DuckerTiming::default());
        let mut out = vec![0.0; 2];
        d.mix(&[0.9, -0.9], &[0.9, -0.9], &mut out);
        assert_eq!(out, vec![1.0, -1.0]);
    }
}
