//! Voix Piper fr_FR « siwis » (medium, 22 050 Hz) par sherpa-onnx, choisie à
//! l'écoute (spike S-h) ; version réentraînée par Piper le 2026-11-09, prise
//! dans son dépôt (les archives de sherpa-onnx ont encore l'ancienne) et
//! convertie ici : métadonnées attendues par sherpa-onnx ajoutées au modèle,
//! liste de phonèmes fournie. Données SIWIS et Hi-Fi TTS sous CC-BY 4.0 ;
//! phonémiseur espeak-ng (GPL-3.0) lié statiquement par sherpa-onnx.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use sherpa_onnx::{
    GenerationConfig, OfflineTts, OfflineTtsConfig, OfflineTtsModelConfig,
    OfflineTtsVitsModelConfig,
};
use voxbridge_core::i18n::tr;
use voxbridge_fetch::{DownloadProgress, FetchLimits, PinnedArchive, PinnedFile};

use crate::{gate, spoken};

/// Étape d'extraction signalée par la progression du téléchargement.
pub use voxbridge_fetch::EXTRACTING;

const DIR: &str = "piper-fr_FR-siwis-medium-2026-11";
/// Ancienne version (archive de sherpa-onnx), supprimée avec la voix ou une
/// fois la nouvelle installée.
const OLD_DIR: &str = "vits-piper-fr_FR-siwis-medium";

/// Modèle d'origine, épinglé (révision, taille et SHA-256 de Hugging Face,
/// vérifiés au téléchargement le 2026-12-16).
const MODEL: PinnedFile = (
    "fr_FR-siwis-medium.onnx",
    63_221_984,
    "b1d946fd68d0347155fa59bce0a018924abbef3c1561181db45ca463d83963ef",
);
const MODEL_URL: &str = "https://huggingface.co/rhasspy/piper-voices/resolve/cf910fb59f1d79ab3b625a63993a108751c6c25d/fr/fr_FR/siwis/medium/fr_FR-siwis-medium.onnx";

/// Fréquence de la voix siwis (`sample_rate` des métadonnées).
pub const SAMPLE_RATE: u32 = 22_050;

/// Métadonnées lues par sherpa-onnx (les mêmes que dans ses propres exports).
const METADATA: [(&str, &str); 7] = [
    ("model_type", "vits"),
    ("comment", "piper"),
    ("language", "French"),
    ("voice", "fr"),
    ("has_espeak", "1"),
    ("n_speakers", "1"),
    ("sample_rate", "22050"),
];

/// `phoneme_id_map` de la configuration Piper, au format de sherpa-onnx. Sans
/// les cinq diphtongues (« aɪ »…) : sherpa-onnx lit un caractère par phonème.
const TOKENS_FILE: &str = "tokens.txt";
const TOKENS: &str = include_str!("siwis-tokens.txt");

/// Données d'espeak-ng (release `tts-models` de sherpa-onnx ; identiques à
/// celles de son archive siwis, comparées le 2026-12-16), puis le modèle.
const VOICE: PinnedArchive = PinnedArchive {
    file: (
        "espeak-ng-data.tar.bz2",
        7_252_012,
        "4135ccf82e1f40613491c0874d4945ae9e9c7840933d8e25a6f9e003d9ebf533",
    ),
    root: "espeak-ng-data",
    check: &[
        // Taille après l'ajout des métadonnées.
        (MODEL.0, 63_222_111, ""),
        (TOKENS_FILE, TOKENS.len() as u64, ""),
        ("phontab", 55_796, ""),
        ("phonindex", 39_074, ""),
        ("phondata", 550_424, ""),
        ("intonations", 2_040, ""),
        ("fr_dict", 63_727, ""),
    ],
    // Modèle et phonèmes compris (357 fichiers), mesuré le 2026-12-16.
    installed: 81_214_730,
};
const ESPEAK_URL: &str =
    "https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models/espeak-ng-data.tar.bz2";

/// Taille à télécharger, en octets.
pub const DOWNLOAD_SIZE: u64 = VOICE.file.1 + MODEL.1;
/// Place occupée une fois installée, en octets.
pub const DISK_SIZE: u64 = VOICE.installed;

fn models_dir() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME").ok_or("dossier personnel introuvable")?;
    Ok(PathBuf::from(home).join(".cache/voxbridge/models/sherpa"))
}

/// Dossier de la voix si elle est complète.
pub fn local_dir() -> Option<PathBuf> {
    let dir = models_dir().ok()?.join(DIR);
    voxbridge_fetch::is_complete(&dir, VOICE.check).then_some(dir)
}

/// Place libérée en supprimant la voix (ancienne version comprise).
pub fn removable_size() -> u64 {
    models_dir().map_or(0, |root| {
        [DIR, OLD_DIR]
            .iter()
            .map(|d| voxbridge_fetch::removable_size(&root.join(d)))
            .sum()
    })
}

/// Supprime la voix, ancienne version comprise (refusé pendant son
/// téléchargement) ; renvoie les octets libérés.
pub fn remove() -> Result<u64, String> {
    let root = models_dir()?;
    Ok(voxbridge_fetch::remove_install(&root.join(DIR))?
        + voxbridge_fetch::remove_install(&root.join(OLD_DIR))?)
}

/// Télécharge (fichiers vérifiés) et convertit la voix, puis supprime
/// l'ancienne version.
pub fn download(
    on_progress: impl FnMut(&DownloadProgress),
    cancel: &AtomicBool,
) -> Result<PathBuf, String> {
    let root = models_dir()?;
    let dir = root.join(DIR);
    install(&dir, on_progress, cancel)?;
    // Sans effet sur la nouvelle voix : un échec laisse seulement un dossier.
    if root.join(OLD_DIR).exists() {
        let _ = voxbridge_fetch::remove_install(&root.join(OLD_DIR));
    }
    Ok(dir)
}

fn install(
    dir: &Path,
    mut on_progress: impl FnMut(&DownloadProgress),
    cancel: &AtomicBool,
) -> Result<(), String> {
    let limits = FetchLimits::DEFAULT;
    voxbridge_fetch::install_archive_with(
        dir,
        &VOICE,
        ESPEAK_URL,
        // Une seule progression pour les deux fichiers.
        |p| {
            on_progress(&DownloadProgress {
                total: DOWNLOAD_SIZE,
                ..p.clone()
            })
        },
        cancel,
        limits,
        |partial, on_progress| {
            let model = partial.join(MODEL.0);
            voxbridge_fetch::fetch(MODEL_URL, &model, MODEL.1, MODEL.2, cancel, limits, |n| {
                on_progress(&DownloadProgress {
                    file: MODEL.0.to_owned(),
                    done: VOICE.file.1 + n,
                    total: DOWNLOAD_SIZE,
                })
            })?;
            convert(&model, &partial.join(TOKENS_FILE)).map_err(|e| e.to_string())
        },
    )
}

/// Rend le modèle Piper lisible par sherpa-onnx.
fn convert(model: &Path, tokens: &Path) -> std::io::Result<()> {
    let mut file = std::fs::OpenOptions::new().append(true).open(model)?;
    file.write_all(&metadata_bytes())?;
    file.sync_all()?;
    std::fs::write(tokens, TOKENS)
}

/// Entrées `metadata_props` (champ 14 de `ModelProto`, répété) : en protobuf,
/// les ajouter à la fin du fichier suffit.
fn metadata_bytes() -> Vec<u8> {
    // Longueur sur un octet : vrai sous 128 octets (vérifié par un test).
    let field = |tag: u8, data: &[u8]| [&[tag, data.len() as u8], data].concat();
    METADATA
        .iter()
        .flat_map(|(key, value)| {
            let entry = [field(0x0a, key.as_bytes()), field(0x12, value.as_bytes())].concat();
            field(0x72, &entry)
        })
        .collect()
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
                model: path(MODEL.0),
                tokens: path(TOKENS_FILE),
                data_dir: Some(dir.to_string_lossy().into_owned()),
                // Réglages de la configuration Piper de cette version.
                noise_scale: 0.5,
                noise_scale_w: 0.333,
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
        let text = spoken::french(&text.replace('\0', " "));
        let _busy = gate::enter();
        self.tts
            .generate_with_config(
                &text,
                &GenerationConfig::default(),
                Some(move |samples: &[f32], _progress: f32| on_audio(samples)),
            )
            .map(|_| ())
            .ok_or_else(|| {
                tr!(
                    "échec de la synthèse locale",
                    "local speech synthesis failed",
                    "本机语音合成失败",
                )
                .to_owned()
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn sample_rate_matches_the_metadata() {
        let written = METADATA
            .iter()
            .find(|(k, _)| *k == "sample_rate")
            .unwrap()
            .1;
        assert_eq!(written, SAMPLE_RATE.to_string());
    }

    #[test]
    fn archive_pin_is_consistent() {
        assert_eq!(VOICE.file.2.len(), 64);
        assert_eq!(MODEL.2.len(), 64);
        assert!(ESPEAK_URL.ends_with(VOICE.file.0));
        assert!(MODEL_URL.ends_with(MODEL.0));
    }

    #[test]
    fn conversion_matches_the_expected_size() {
        assert!(METADATA.iter().all(|(k, v)| k.len() + v.len() + 4 < 128));
        let added = metadata_bytes();
        assert_eq!(&added[..16], b"\x72\x12\x0a\x0amodel_type\x12\x04");
        assert_eq!(VOICE.check[0].1, MODEL.1 + added.len() as u64);
        // Un caractère, une espace, un numéro : numéros continus depuis 0.
        for (i, line) in TOKENS.lines().enumerate() {
            let (symbol, id) = line.rsplit_once(' ').unwrap();
            assert_eq!(symbol.chars().count(), 1, "{line}");
            assert_eq!(id.parse::<usize>().unwrap(), i);
        }
    }

    /// Téléchargement réel (70 Mo) dans un dossier temporaire, puis synthèse.
    /// `cargo test -p voxbridge-sherpa -- --ignored installs`
    #[test]
    #[ignore = "télécharge 70 Mo"]
    fn installs_and_speaks() {
        let root = std::env::temp_dir().join(format!("voxbridge-siwis-{}", std::process::id()));
        let dir = root.join(DIR);
        let mut last = 0;
        install(
            &dir,
            |p| {
                assert!(p.done >= last && p.total == DOWNLOAD_SIZE, "{p:?}");
                last = p.done;
            },
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(last, DOWNLOAD_SIZE);
        assert_eq!(voxbridge_fetch::removable_size(&dir), DISK_SIZE);
        let heard = Arc::new(Mutex::new(0));
        let h = heard.clone();
        PiperVoice::load(&dir)
            .unwrap()
            .speak("Il est 14 h 35.", move |s| {
                *h.lock().unwrap() += s.len();
                true
            })
            .unwrap();
        assert!(*heard.lock().unwrap() > 20_000);
        std::fs::remove_dir_all(root).unwrap();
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
