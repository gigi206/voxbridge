//! Voix locales de la lecture (Pocket, siwis) : fichiers et synthèse, quel que
//! soit leur moteur.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use voxbridge_core::config::LocalVoice;
use voxbridge_fetch::DownloadProgress;
use voxbridge_pocket::PocketVoice;
use voxbridge_sherpa::piper::{self, PiperVoice};

/// Dossier de la voix si elle est téléchargée.
pub fn dir(voice: LocalVoice) -> Option<PathBuf> {
    match voice {
        LocalVoice::Pocket => voxbridge_pocket::local_dir(),
        LocalVoice::Siwis => piper::local_dir(),
    }
}

/// Voix à utiliser : `preferred`, sinon l'autre si elle seule est là.
pub fn installed(preferred: LocalVoice) -> Option<(LocalVoice, PathBuf)> {
    first_installed(preferred, dir)
}

fn first_installed(
    preferred: LocalVoice,
    dir: impl Fn(LocalVoice) -> Option<PathBuf>,
) -> Option<(LocalVoice, PathBuf)> {
    std::iter::once(preferred)
        .chain(LocalVoice::ALL)
        .find_map(|v| Some((v, dir(v)?)))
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
    pub fn load(voice: LocalVoice, dir: &Path) -> Result<Self, String> {
        Ok(match voice {
            LocalVoice::Pocket => Self::Pocket(Box::new(PocketVoice::load(dir)?)),
            LocalVoice::Siwis => Self::Siwis(PiperVoice::load(dir)?),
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
        let only =
            |here: LocalVoice| move |v: LocalVoice| (v == here).then(|| PathBuf::from(v.label()));
        for preferred in LocalVoice::ALL {
            for here in LocalVoice::ALL {
                let found = first_installed(preferred, only(here)).map(|(v, _)| v);
                assert_eq!(found, Some(here));
            }
            assert_eq!(first_installed(preferred, |_| None), None);
            let both = first_installed(preferred, |_| Some(PathBuf::new()));
            assert_eq!(both.map(|(v, _)| v), Some(preferred));
        }
    }
}
