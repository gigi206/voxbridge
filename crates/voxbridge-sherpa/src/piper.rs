//! Voix Piper fr_FR « siwis » (medium, 22 050 Hz) par sherpa-onnx, choisie à
//! l'écoute (spike S-h). Archive de la release `tts-models` de sherpa-onnx,
//! épinglée (taille et SHA-256 de la release GitHub, relevés le 2026-10-16).
//! Données SIWIS sous CC-BY 4.0 ; phonémiseur espeak-ng (GPL-3.0) lié
//! statiquement par sherpa-onnx.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use sherpa_onnx::{
    GenerationConfig, OfflineTts, OfflineTtsConfig, OfflineTtsModelConfig,
    OfflineTtsVitsModelConfig,
};
use voxbridge_fetch::{DownloadProgress, FetchLimits, PinnedArchive};

use crate::gate;

/// Étape d'extraction signalée par la progression du téléchargement.
pub use voxbridge_fetch::EXTRACTING;

const MODEL: &str = "fr_FR-siwis-medium.onnx";

pub const SIWIS: PinnedArchive = PinnedArchive {
    file: (
        "vits-piper-fr_FR-siwis-medium.tar.bz2",
        67_207_459,
        "375909aa30842b3a4efa10b1beb1d761af792960ae6873b4d53889f96c66195b",
    ),
    root: "vits-piper-fr_FR-siwis-medium",
    check: &[
        (MODEL, 63_149_190, ""),
        ("tokens.txt", 921, ""),
        ("MODEL_CARD", 284, ""),
        ("espeak-ng-data/phontab", 55_796, ""),
        ("espeak-ng-data/phonindex", 39_074, ""),
        ("espeak-ng-data/phondata", 550_424, ""),
        ("espeak-ng-data/intonations", 2_040, ""),
        ("espeak-ng-data/fr_dict", 63_727, ""),
    ],
    // Mesuré après extraction (359 fichiers), le 2026-10-16.
    installed: 81_146_921,
};

const URL: &str = "https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models/vits-piper-fr_FR-siwis-medium.tar.bz2";

/// Taille à télécharger, en octets.
pub const DOWNLOAD_SIZE: u64 = SIWIS.file.1;
/// Place occupée une fois installée, en octets.
pub const DISK_SIZE: u64 = SIWIS.installed;

fn target_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(
        PathBuf::from(home)
            .join(".cache/voxbridge/models/sherpa")
            .join(SIWIS.root),
    )
}

/// Dossier de la voix si elle est complète.
pub fn local_dir() -> Option<PathBuf> {
    let dir = target_dir()?;
    voxbridge_fetch::is_complete(&dir, SIWIS.check).then_some(dir)
}

/// Place libérée en supprimant la voix.
pub fn removable_size() -> u64 {
    target_dir().map_or(0, |dir| voxbridge_fetch::removable_size(&dir))
}

/// Supprime la voix (refusé pendant son téléchargement) ; renvoie les octets
/// libérés.
pub fn remove() -> Result<u64, String> {
    voxbridge_fetch::remove_install(&target_dir().ok_or("dossier personnel introuvable")?)
}

/// Télécharge (archive vérifiée) et extrait la voix.
pub fn download(
    on_progress: impl FnMut(&DownloadProgress),
    cancel: &AtomicBool,
) -> Result<PathBuf, String> {
    let dir = target_dir().ok_or("dossier personnel introuvable")?;
    voxbridge_fetch::install_archive(&dir, &SIWIS, URL, on_progress, cancel, FetchLimits::DEFAULT)?;
    Ok(dir)
}

/// Voix chargée. Le moteur de sherpa-onnx n'est pas `Send` : à créer et
/// utiliser dans le même thread.
pub struct PiperVoice {
    tts: OfflineTts,
}

impl PiperVoice {
    /// Charge la voix (≈ 0,5 s).
    pub fn load(dir: &Path) -> Result<Self, String> {
        let path = |name: &str| Some(dir.join(name).to_string_lossy().into_owned());
        let model = OfflineTtsModelConfig {
            vits: OfflineTtsVitsModelConfig {
                model: path(MODEL),
                tokens: path("tokens.txt"),
                data_dir: path("espeak-ng-data"),
                ..Default::default()
            },
            num_threads: 4,
            ..Default::default()
        };
        // Une phrase par appel du rappel : la lecture commence dès la première.
        let config = OfflineTtsConfig {
            model,
            max_num_sentences: 1,
            ..Default::default()
        };
        let _busy = gate::enter();
        OfflineTts::create(&config)
            .map(|tts| Self { tts })
            .ok_or_else(|| format!("voix locale illisible dans {}", dir.display()))
    }

    pub fn sample_rate(&self) -> u32 {
        self.tts.sample_rate().max(0) as u32
    }

    /// Synthétise `text` ; `on_audio` reçoit chaque phrase dès qu'elle est
    /// prête (blocs successifs, vérifié au spike) et renvoie `false` pour
    /// arrêter.
    pub fn speak(
        &self,
        text: &str,
        on_audio: impl FnMut(&[f32]) -> bool + 'static,
    ) -> Result<(), String> {
        let mut on_audio = on_audio;
        // Un caractère nul ferait échouer la conversion en chaîne C.
        let text = text.replace('\0', " ");
        let _busy = gate::enter();
        self.tts
            .generate_with_config(
                &text,
                &GenerationConfig::default(),
                Some(move |samples: &[f32], _progress: f32| on_audio(samples)),
            )
            .map(|_| ())
            .ok_or_else(|| "échec de la synthèse locale".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn archive_pin_is_consistent() {
        assert_eq!(SIWIS.file.2.len(), 64);
        assert!(URL.ends_with(SIWIS.file.0));
        assert!(SIWIS.check.iter().any(|(name, _, _)| *name == MODEL));
    }

    /// Synthèse réelle avec la voix téléchargée.
    /// `cargo test -p voxbridge-sherpa -- --ignored speaks`
    #[test]
    #[ignore = "voix siwis téléchargée requise"]
    fn speaks_sentence_by_sentence() {
        let voice = PiperVoice::load(&local_dir().expect("voix absente")).unwrap();
        assert_eq!(voice.sample_rate(), 22_050);
        let blocks: Arc<Mutex<Vec<usize>>> = Arc::default();
        let b = blocks.clone();
        voice
            .speak("Bonjour.\0 Voici une deuxième phrase.", move |s| {
                b.lock().unwrap().push(s.len());
                true
            })
            .unwrap();
        let blocks = blocks.lock().unwrap();
        assert_eq!(blocks.len(), 2, "{blocks:?}");
        assert!(blocks.iter().all(|&n| n > 5_000), "{blocks:?}");
    }
}
