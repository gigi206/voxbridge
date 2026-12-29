//! Voix locales (Pocket, siwis) : fichiers et synthèse, quel que soit leur
//! moteur.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use voxbridge_core::config::{Lang, LocalVoice};
use voxbridge_fetch::{DownloadProgress, Place};
use voxbridge_pocket::{Language, PocketVoice};
use voxbridge_sherpa::piper::{self, PiperVoice};

/// Dossier de la voix si elle est téléchargée.
pub fn dir(voice: LocalVoice) -> Option<PathBuf> {
    match voice {
        LocalVoice::Pocket => voxbridge_pocket::local_dir(),
        LocalVoice::Siwis => piper::local_dir(),
    }
}

/// Voix locale de la lecture, dans sa langue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Speaker {
    /// Langue et voix (nom de `voxbridge_pocket::VOICES`).
    Pocket(Language, &'static str),
    /// Français seulement.
    Siwis,
}

impl Speaker {
    /// Voix `voice` pour un texte en `lang` ; aucune : siwis hors du
    /// français, langue sans voix Pocket ou voix inconnue.
    pub fn new(voice: LocalVoice, lang: &Lang, pocket_voice: &str) -> Option<Self> {
        match voice {
            LocalVoice::Siwis => (lang.primary() == "fr").then_some(Self::Siwis),
            LocalVoice::Pocket => {
                let language = Language::from_code(lang.as_str())?;
                let name = voxbridge_pocket::VOICES
                    .iter()
                    .find(|&&v| v == pocket_voice)?;
                Some(Self::Pocket(language, name))
            }
        }
    }

    /// « Pocket Estelle », « siwis ».
    pub fn label(self) -> String {
        match self {
            Self::Pocket(_, voice) => format!("Pocket {}", voxbridge_pocket::voice_label(voice)),
            Self::Siwis => LocalVoice::Siwis.label().to_owned(),
        }
    }

    fn dir(self) -> Option<PathBuf> {
        match self {
            Self::Pocket(language, voice) => voxbridge_pocket::installed(language, voice),
            Self::Siwis => piper::local_dir(),
        }
    }
}

/// Voix choisie pour un texte en `lang` (siwis hors du français : Pocket,
/// annoncé à l'écran) ; jamais une autre à sa place.
pub fn chosen(choice: LocalVoice, lang: &Lang, pocket_voice: &str) -> Option<Speaker> {
    Speaker::new(choice.for_language(lang), lang, pocket_voice)
}

/// La voix choisie et son dossier, si elle est téléchargée.
pub fn installed(
    choice: LocalVoice,
    lang: &Lang,
    pocket_voice: &str,
) -> Option<(Speaker, PathBuf)> {
    let speaker = chosen(choice, lang, pocket_voice)?;
    Some((speaker, speaker.dir()?))
}

/// À télécharger, puis occupé sur le disque (octets).
pub fn sizes(voice: LocalVoice) -> (u64, u64) {
    match voice {
        LocalVoice::Pocket => (voxbridge_pocket::SIZE, voxbridge_pocket::SIZE),
        LocalVoice::Siwis => (piper::DOWNLOAD_SIZE, piper::DISK_SIZE),
    }
}

/// Dossiers de la voix ; pour Pocket, le français entier.
pub fn place(voice: LocalVoice) -> Option<Place> {
    match voice {
        LocalVoice::Pocket => voxbridge_pocket::place(Language::French),
        LocalVoice::Siwis => piper::place(),
    }
}

pub fn download(
    voice: LocalVoice,
    on_progress: impl FnMut(&DownloadProgress),
    cancel: &AtomicBool,
) -> Result<PathBuf, String> {
    match voice {
        LocalVoice::Pocket => voxbridge_pocket::download(on_progress, cancel),
        LocalVoice::Siwis => piper::download(on_progress, cancel),
    }
}

/// Voix chargée, à créer et utiliser dans le même thread.
pub enum Voice {
    Pocket(Box<PocketVoice>),
    Siwis(PiperVoice),
}

impl Voice {
    pub fn load(speaker: Speaker, dir: &Path) -> Result<Self, String> {
        Ok(match speaker {
            Speaker::Pocket(language, voice) => {
                Self::Pocket(Box::new(PocketVoice::load_voice(dir, language, voice)?))
            }
            Speaker::Siwis => Self::Siwis(PiperVoice::load(dir)?),
        })
    }

    pub fn sample_rate(&self) -> u32 {
        match self {
            Self::Pocket(v) => v.sample_rate(),
            Self::Siwis(v) => v.sample_rate(),
        }
    }

    /// Lit `text` ; `on_audio` reçoit le son au fur et à mesure et renvoie
    /// `false` pour arrêter.
    pub fn speak(
        &mut self,
        text: &str,
        on_audio: impl FnMut(&[f32]) -> bool + Send + 'static,
    ) -> Result<(), String> {
        match self {
            Self::Pocket(v) => v.speak(text, on_audio),
            Self::Siwis(v) => v.speak(text, on_audio),
        }
    }
}

/// Essais : `texts` dits par siwis, à la fréquence de la reconnaissance.
#[cfg(test)]
pub fn siwis_says<const N: usize>(texts: [&str; N]) -> [Vec<f32>; N] {
    use voxbridge_core::stt::STT_RATE;
    use voxbridge_media::Resampler;

    let voice = PiperVoice::load(&piper::local_dir().expect("voix absente")).unwrap();
    texts.map(|text| {
        let (say, said) = std::sync::mpsc::channel();
        let keep = move |samples: &[f32]| say.send(samples.to_vec()).is_ok();
        voice.speak(text, keep).unwrap();
        let mut resampler = Resampler::new(piper::SAMPLE_RATE, STT_RATE).unwrap();
        let mut spoken = Vec::new();
        for samples in said.try_iter() {
            resampler.push(&samples, &mut spoken).unwrap();
        }
        resampler.finish(&mut spoken).unwrap();
        spoken
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_chosen_voice_is_never_replaced() {
        let fr = Lang::new("fr");
        assert_eq!(
            chosen(LocalVoice::Pocket, &fr, "alba"),
            Some(Speaker::Pocket(Language::French, "alba"))
        );
        assert_eq!(chosen(LocalVoice::Siwis, &fr, "alba"), Some(Speaker::Siwis));
        // siwis ne lit que le français : Pocket, annoncé à l'écran.
        assert_eq!(
            chosen(LocalVoice::Siwis, &Lang::new("de"), "juergen"),
            Some(Speaker::Pocket(Language::German, "juergen"))
        );
        // Voix Pocket absente : rien, pas siwis à sa place.
        assert!(installed(LocalVoice::Pocket, &fr, "personne").is_none());
    }

    #[test]
    fn siwis_reads_french_only() {
        let fr = Lang::new("fr");
        let de = Lang::new("de");
        assert_eq!(
            Speaker::new(LocalVoice::Siwis, &fr, "alba"),
            Some(Speaker::Siwis)
        );
        assert_eq!(Speaker::new(LocalVoice::Siwis, &de, "alba"), None);
        assert_eq!(
            Speaker::new(LocalVoice::Pocket, &Lang::new("pt-PT"), "alba"),
            Some(Speaker::Pocket(Language::Portuguese, "alba"))
        );
        assert_eq!(
            Speaker::new(LocalVoice::Pocket, &Lang::new("ja"), "alba"),
            None
        );
        assert_eq!(Speaker::new(LocalVoice::Pocket, &de, "personne"), None);
    }
}
