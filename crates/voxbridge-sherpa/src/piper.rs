//! Voix Piper fr_FR « siwis » (medium, 22 050 Hz) par sherpa-onnx, choisie à
//! l'écoute (spike S-h) ; version réentraînée par Piper le 2026-11-09, prise
//! dans son dépôt (les archives de sherpa-onnx ont encore l'ancienne) et
//! convertie ici : métadonnées attendues par sherpa-onnx ajoutées au modèle,
//! liste de phonèmes fournie. Données SIWIS et Hi-Fi TTS sous CC-BY 4.0 ;
//! phonémiseur espeak-ng (GPL-3.0) lié statiquement, dans la version que
//! sherpa-onnx embarquait avant sa 2.0 (`vendor/sherpa-onnx-sys`).

use std::ffi::{CStr, CString};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use sherpa_onnx::{
    GenerationConfig, OfflineTts, OfflineTtsConfig, OfflineTtsModelConfig,
    OfflineTtsVitsModelConfig,
};
use sherpa_onnx_sys::phonemes::phonemes;
use voxbridge_core::i18n::tr;
use voxbridge_fetch::{DownloadProgress, FetchLimits, PinnedArchive, PinnedFile, Place, Previous};

use crate::gate::{self, Gated};
use crate::spoken;

const FOLDER: &str = "piper-fr_FR-siwis-medium-2026-11";
/// La version précédente venait d'une archive de sherpa-onnx, rangée autrement.
const PREVIOUS: &[Previous] = &[Previous::retired("vits-piper-fr_FR-siwis-medium")];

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
    // Les empreintes sont vérifiées au chargement : abîmé, un de ces petits
    // fichiers fait quitter ou planter le programme dans espeak-ng.
    check: &[
        // Taille après l'ajout des métadonnées.
        (MODEL.0, 63_222_111, ""),
        (
            TOKENS_FILE,
            TOKENS.len() as u64,
            "e8a50ae0c75612d18cfcf3f90800dca79f961e3ed97f9574f3535194469187fd",
        ),
        (
            "phontab",
            55_796,
            "886f3fa402cb0ba73d483aa8ad000af47a6b7cc06293c75a97913fba68a530f6",
        ),
        (
            "phonindex",
            39_074,
            "3ca7b8fa3b42624e4b0f152707e7a39245fce569aa99ea47c055d9e622fcf0c4",
        ),
        (
            "phondata",
            550_424,
            "4e0288957874029a8c3c9f41a8f517ad4bf18127046decbdd4b9d1d6807ce3a3",
        ),
        (
            "intonations",
            2_040,
            "3f8af65fd3eda9759a10f021d61361c120871f463515229c925995c7f90918cc",
        ),
        (
            "fr_dict",
            63_727,
            "e399ab924c4d10beef1fc310b30ea56e4ddfd8b4b64b8ed978e9c65394d49b2d",
        ),
        (
            "lang/roa/fr",
            79,
            "95f44834b48c075dad13eace54d2c98ff79b81aa0074dd67eebaf66c2909eef8",
        ),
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

/// Mois où ses auteurs l'ont réentraînée (« 2026-11 »), lu dans le nom de son
/// dossier : ils ne lui donnent pas d'autre version.
pub fn version() -> Option<&'static str> {
    FOLDER.split_once("-medium-").map(|(_, month)| month)
}

/// Dossiers de la voix.
pub fn place() -> Option<Place> {
    let dir = voxbridge_paths::models_dir("sherpa")?.join(FOLDER);
    Some(Place::among_others(dir, VOICE.check, PREVIOUS))
}

/// Dossier de la voix si elle est complète.
pub fn local_dir() -> Option<PathBuf> {
    place()?.installed()
}

/// Télécharge (fichiers vérifiés) et convertit la voix, puis supprime
/// l'ancienne version.
pub fn download(
    on_progress: impl FnMut(&DownloadProgress),
    cancel: &AtomicBool,
) -> Result<PathBuf, String> {
    let place = place().ok_or(tr!("common.home_folder_not_found"))?;
    install(place.dir(), on_progress, cancel)?;
    place.drop_old();
    Ok(place.dir().to_owned())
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
    tts: Gated<OfflineTts>,
    /// Données d'espeak-ng.
    data: CString,
}

/// Voix d'espeak-ng dont siwis lit les phonèmes.
const ESPEAK_VOICE: &CStr = c"fr";

impl PiperVoice {
    /// Charge la voix (≈ 0,5 s).
    pub fn load(dir: &Path) -> Result<Self, String> {
        let path = |name: &str| Some(dir.join(name).to_string_lossy().into_owned());
        let model = OfflineTtsModelConfig {
            vits: OfflineTtsVitsModelConfig {
                model: path(MODEL.0),
                tokens: path(TOKENS_FILE),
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
        voxbridge_fetch::is_intact(dir, VOICE.check)
            .then(|| {
                let data = CString::new(dir.to_string_lossy().into_owned()).ok()?;
                // Ouvre espeak-ng dès maintenant : la première phrase ne l'attend pas.
                phonemes(&data, ESPEAK_VOICE, "")?;
                let tts = Gated::new(OfflineTts::create(&config)?);
                Some(Self { tts, data })
            })
            .flatten()
            .ok_or_else(|| {
                let dir = dir.display();
                tr!("sherpa_piper.voice_unreadable")
            })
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
        let failed = || tr!("sherpa_piper.local_speech_synthesis_failed").to_owned();
        let _busy = gate::enter();
        let mut sentences = phonemes(&self.data, ESPEAK_VOICE, &text).ok_or_else(failed)?;
        // « … » seul ne se prononce pas ; sherpa-onnx refuserait tout le texte.
        sentences.retain(|sentence| !sentence.is_empty());
        if sentences.is_empty() {
            return Ok(());
        }
        let config = GenerationConfig {
            phoneme_codepoints: Some(sentences),
            ..Default::default()
        };
        let on_audio = move |samples: &[f32], _progress: f32| on_audio(samples);
        self.tts
            .generate_with_config("", &config, Some(on_audio))
            .map(|_| ())
            .ok_or_else(failed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Une autre version prend un autre dossier : l'ancien va dans
    /// [`PREVIOUS`].
    #[test]
    fn each_version_has_its_own_folder() {
        assert_eq!(
            (FOLDER, &MODEL.2[..8], &VOICE.file.2[..8]),
            ("piper-fr_FR-siwis-medium-2026-11", "b1d946fd", "4135ccf8")
        );
        assert_eq!(version(), Some("2026-11"));
    }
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
    fn the_token_list_is_the_pinned_one() {
        let dir = std::env::temp_dir().join(format!("voxbridge-tokens-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(TOKENS_FILE), TOKENS).unwrap();
        assert!(voxbridge_fetch::is_intact(&dir, &VOICE.check[1..2]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Une empreinte oubliée laisserait lire à espeak-ng un fichier abîmé.
    #[test]
    fn every_small_file_of_the_voice_is_checked() {
        let dir = std::env::temp_dir().join(format!("voxbridge-petits-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("lang/roa")).unwrap();
        for file in &VOICE.check[1..] {
            std::fs::write(dir.join(file.0), "abîmé").unwrap();
            let intact = voxbridge_fetch::is_intact(&dir, std::slice::from_ref(file));
            assert!(!intact, "{}", file.0);
        }
        let _ = std::fs::remove_dir_all(&dir);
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
        let dir = root.join(FOLDER);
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
        let blocks = |text: &str, go_on: bool| {
            let blocks: Arc<Mutex<Vec<usize>>> = Arc::default();
            let b = blocks.clone();
            let keep = move |s: &[f32]| {
                b.lock().unwrap().push(s.len());
                go_on
            };
            voice.speak(text, keep).unwrap();
            blocks.lock().unwrap().clone()
        };
        let two = "Bonjour.\0 Voici une deuxième phrase.";
        let heard = blocks(two, true);
        assert_eq!(heard.len(), 2, "{heard:?}");
        assert!(heard.iter().all(|&n| n > 5_000), "{heard:?}");
        assert_eq!(blocks(two, false).len(), 1, "arrêtée à la première");
        // Rien à prononcer : ni son, ni refus de ce qui l'entoure.
        assert!(blocks("…", true).is_empty());
        assert!(blocks("", true).is_empty());
        assert_eq!(blocks("Bonjour. ?! Au revoir.", true).len(), 2);
    }
}
