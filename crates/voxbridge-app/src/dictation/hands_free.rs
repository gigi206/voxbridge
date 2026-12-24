//! Mains libres : quand la dictée s'arrête d'elle-même. Un second appui
//! l'arrête aussi (dans [`super`]).

use std::time::{Duration, Instant};

use voxbridge_core::stt::STT_RATE;
use voxbridge_sherpa::asr::{self, AsrModel, Vad};
use voxbridge_sherpa::stt::{LIVE_MAX_SPEECH, SUBTITLE_SILENCE};

use crate::listen_setup::installed;

/// Silence ajouté à celui qui clôt un passage pour le détecteur
/// ([`SUBTITLE_SILENCE`]) : trois secondes en tout.
const PAUSE: Duration = Duration::from_millis(2500);
/// Sans un mot, la dictée abandonne.
const NOTHING_SAID: Duration = Duration::from_secs(10);
/// Dictée la plus longue : ce que la dictée garde de son.
const LONGEST: Duration = Duration::from_secs((super::KEEP_MAX / STT_RATE as usize) as u64);

/// Silence qui arrête une dictée, en secondes entières (pour les textes).
pub(crate) fn silence_seconds() -> u64 {
    (PAUSE.as_secs_f32() + SUBTITLE_SILENCE).round() as u64
}

/// Dictée la plus longue, en minutes (pour les textes).
pub(crate) fn longest_minutes() -> u64 {
    LONGEST.as_secs() / 60
}

/// Surveillance d'une dictée mains libres.
pub(super) struct HandsFree {
    /// Détecteur de parole ; sans lui, le silence n'arrête pas.
    detector: Option<Vad>,
    /// Dernière fois que de la parole a été entendue.
    spoke: Option<Instant>,
}

impl HandsFree {
    /// Avec le détecteur de parole s'il est installé ; `Err` : il ne se charge
    /// pas.
    pub(super) fn new() -> (Self, Option<String>) {
        let loaded = installed(AsrModel::Silero)
            .ok()
            .map(|dir| Vad::load(&dir.join(asr::SILERO.0), SUBTITLE_SILENCE, LIVE_MAX_SPEECH));
        let (detector, error) = match loaded {
            Some(Ok(vad)) => (Some(vad), None),
            Some(Err(e)) => (None, Some(e)),
            None => (None, None),
        };
        (
            Self {
                detector,
                spoke: None,
            },
            error,
        )
    }

    pub(super) fn hear(&mut self, samples: &[f32]) {
        if let Some(vad) = &mut self.detector {
            vad.accept(samples, |_, _| {});
            if vad.speaking() {
                self.spoke = Some(Instant::now());
            }
        }
    }

    /// La dictée ouverte à `opened` doit-elle s'arrêter à `now` ?
    pub(super) fn over(&self, opened: Instant, now: Instant) -> bool {
        over(self.detector.is_some(), self.spoke, opened, now)
    }
}

fn over(detector: bool, spoke: Option<Instant>, opened: Instant, now: Instant) -> bool {
    if now.duration_since(opened) >= LONGEST {
        return true;
    }
    detector
        && match spoke {
            Some(last) => now.duration_since(last) >= PAUSE,
            None => now.duration_since(opened) >= NOTHING_SAID,
        }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stops_after_a_pause_or_silence_from_the_start() {
        let opened = Instant::now();
        let at = |s: f64| opened + Duration::from_secs_f64(s);
        // Rien dit : au bout de dix secondes.
        assert!(!over(true, None, opened, at(9.9)));
        assert!(over(true, None, opened, at(10.0)));
        // Après de la parole : seule la pause compte, même passé ce délai.
        assert!(!over(true, Some(at(12.0)), opened, at(14.4)));
        assert!(over(true, Some(at(12.0)), opened, at(14.5)));
    }

    /// Sans détecteur, seule la durée maximale arrête.
    #[test]
    fn without_a_detector_only_the_longest_length_stops() {
        let opened = Instant::now();
        assert_eq!(LONGEST, Duration::from_secs(300));
        let just_before = opened + LONGEST - Duration::from_millis(1);
        assert!(!over(false, None, opened, just_before));
        assert!(over(false, None, opened, opened + LONGEST));
        assert!(over(true, Some(just_before), opened, opened + LONGEST));
    }
}
