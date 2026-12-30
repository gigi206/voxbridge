//! Mains libres : quand la dictée s'arrête d'elle-même. Un second appui
//! l'arrête aussi (dans [`super`]).

use std::time::{Duration, Instant};

use voxbridge_core::stt::STT_RATE;
use voxbridge_sherpa::asr::{self, AsrModel, Vad};
use voxbridge_sherpa::stt::{SUBTITLE_SILENCE, subtitle_vad};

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
    /// Détecteur de parole, qui entend un mot dit seul ; sans lui, le silence
    /// n'arrête pas.
    detector: Option<Vad>,
    /// Dernière fois que de la parole a été entendue.
    spoke: Option<Instant>,
}

impl HandsFree {
    /// Avec le détecteur de parole s'il est installé ; et pourquoi il ne se
    /// charge pas, le cas échéant.
    pub(super) fn new() -> (Self, Option<String>) {
        let loaded = installed(AsrModel::Silero)
            .ok()
            .map(|dir| subtitle_vad(&dir.join(asr::SILERO.0)));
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
    use crate::local_voice::siwis_says;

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

    /// Un mot court dit seul repousse l'arrêt : sinon, la dictée se ferme avant
    /// la phrase d'après.
    #[test]
    #[ignore = "modèle Silero, voix siwis"]
    fn a_short_word_puts_the_stop_off() {
        AsrModel::Silero.local_dir().expect("modèle absent");
        let quiet = vec![0.0; STT_RATE as usize * 3 / 2];
        let [sentence] = siwis_says(["Il faut prévenir les autres."]);
        // Avec le détecteur ordinaire, presque aucun n'est entendu.
        let words = siwis_says(["Stop."; 12]);
        let (mut hands_free, error) = HandsFree::new();
        assert_eq!(error, None);
        hands_free.hear(&quiet);
        assert!(hands_free.spoke.is_none(), "le silence");
        hands_free.hear(&sentence);
        hands_free.hear(&quiet);
        let heard = words.iter().filter(|word| {
            hands_free.spoke = None;
            hands_free.hear(word);
            hands_free.hear(&quiet);
            hands_free.spoke.is_some()
        });
        let heard = heard.count();
        assert!(heard >= 10, "{heard} mots entendus sur {}", words.len());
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
