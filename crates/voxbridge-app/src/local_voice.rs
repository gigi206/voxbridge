//! Voix locales de la lecture (Pocket, siwis) : fichiers et synthèse, quel que
//! soit leur moteur.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use voxbridge_core::config::{Lang, LocalVoice};
use voxbridge_fetch::DownloadProgress;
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

/// Voix à utiliser pour un texte en `lang` : `preferred`, sinon l'autre si
/// elle seule est là (siwis : français seulement).
pub fn installed(
    preferred: LocalVoice,
    lang: &Lang,
    pocket_voice: &str,
) -> Option<(Speaker, PathBuf)> {
    first_installed(preferred, |v| {
        let speaker = Speaker::new(v, lang, pocket_voice)?;
        Some((speaker, speaker.dir()?))
    })
}

fn first_installed<T>(preferred: LocalVoice, found: impl Fn(LocalVoice) -> Option<T>) -> Option<T> {
    std::iter::once(preferred)
        .chain(LocalVoice::ALL)
        .find_map(found)
}

/// À télécharger, puis occupé sur le disque (octets).
pub fn sizes(voice: LocalVoice) -> (u64, u64) {
    match voice {
        LocalVoice::Pocket => (voxbridge_pocket::SIZE, voxbridge_pocket::SIZE),
        LocalVoice::Siwis => (piper::DOWNLOAD_SIZE, piper::DISK_SIZE),
    }
}

pub fn removable_size(voice: LocalVoice) -> u64 {
    match voice {
        LocalVoice::Pocket => voxbridge_pocket::removable_size(),
        LocalVoice::Siwis => piper::removable_size(),
    }
}

pub fn remove(voice: LocalVoice) -> Result<u64, String> {
    match voice {
        LocalVoice::Pocket => voxbridge_pocket::remove(),
        LocalVoice::Siwis => piper::remove(),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_other_voice_serves_when_the_chosen_one_is_absent() {
        let only = |here: LocalVoice| move |v: LocalVoice| (v == here).then_some(v);
        for preferred in LocalVoice::ALL {
            for here in LocalVoice::ALL {
                assert_eq!(first_installed(preferred, only(here)), Some(here));
            }
            assert_eq!(first_installed(preferred, |_| None::<LocalVoice>), None);
            assert_eq!(first_installed(preferred, Some), Some(preferred));
        }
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
