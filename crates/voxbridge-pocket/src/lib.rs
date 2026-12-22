//! Voix Pocket TTS (Kyutai, petits modèles de 2026, 24 kHz) sur le
//! processeur, avec le moteur Rust `ptts` de Gradium. Configuration, état de
//! la voix et boucle de génération repris du programme officiel
//! (`kyutai-labs/pocket-tts` v4.0.1, MIT) : même son à l'échantillon près,
//! vérifié le 2026-12-16 en français. Sept langues, un modèle chacune, et 27
//! voix par langue ; la lecture à voix haute utilise le français, voix
//! « Estelle » (choisie à l'écoute contre siwis).
//!
//! Modèles CC-BY 4.0. Seul l'anglais sait lire les chiffres : voir [`text`].

mod letters;
mod model;
mod numbers;
mod pins;
mod text;

#[cfg(test)]
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

pub use model::PocketVoice;
pub use pins::VOICES;
use voxbridge_fetch::{DownloadProgress, FetchLimits, PinnedFile};
use voxbridge_i18n::tr;

const WEIGHTS: &str = "model.safetensors";
const TOKENIZER: &str = "tokenizer.json";
/// Voix par défaut, celle de la lecture à voix haute.
pub const DEFAULT_VOICE: &str = "estelle";

/// Langues publiées par Kyutai.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Language {
    English,
    French,
    German,
    Spanish,
    Italian,
    Portuguese,
    Dutch,
}

impl Language {
    pub const ALL: [Language; 7] = [
        Language::English,
        Language::French,
        Language::German,
        Language::Spanish,
        Language::Italian,
        Language::Portuguese,
        Language::Dutch,
    ];

    /// Code ISO 639-1.
    pub fn code(self) -> &'static str {
        match self {
            Language::English => "en",
            Language::French => "fr",
            Language::German => "de",
            Language::Spanish => "es",
            Language::Italian => "it",
            Language::Portuguese => "pt",
            Language::Dutch => "nl",
        }
    }

    /// Langue d'un code (sous-étiquette primaire : « pt-BR » → portugais).
    pub fn from_code(code: &str) -> Option<Self> {
        let primary = code.split(['-', '_']).next()?.to_ascii_lowercase();
        Self::ALL.into_iter().find(|l| l.code() == primary)
    }

    /// Nom en français, pour l'interface.
    pub fn label(self) -> &'static str {
        match self {
            Language::English => "anglais",
            Language::French => "français",
            Language::German => "allemand",
            Language::Spanish => "espagnol",
            Language::Italian => "italien",
            Language::Portuguese => "portugais",
            Language::Dutch => "néerlandais",
        }
    }

    /// Dossier du dépôt Kyutai.
    fn folder(self) -> &'static str {
        match self {
            Language::English => "english",
            Language::French => "french",
            Language::German => "german",
            Language::Spanish => "spanish",
            Language::Italian => "italian",
            Language::Portuguese => "portuguese",
            Language::Dutch => "dutch",
        }
    }

    fn files(self) -> &'static pins::LanguageFiles {
        &pins::FILES[Self::ALL
            .iter()
            .position(|&l| l == self)
            .expect("langue connue")]
    }

    /// Dossier local : modèle, vocabulaire et voix de la langue. Le français
    /// garde le nom de sa première installation (rien à retélécharger).
    fn dir_name(self) -> String {
        match self {
            Language::French => "pocket-tts-french-estelle".into(),
            other => format!("pocket-tts-{}", other.folder()),
        }
    }
}

/// Langue du locuteur d'origine de chaque voix (enregistrements cités par le
/// programme officiel v4.0.1, `_ORIGINS_OF_PREDEFINED_VOICES`) : toutes
/// parlent les sept langues, avec l'accent de leur locuteur.
pub fn origin(voice: &str) -> Language {
    match voice {
        "estelle" => Language::French,
        "daan" => Language::Dutch,
        "juergen" => Language::German,
        "lola" => Language::Spanish,
        "giovanni" => Language::Italian,
        "rafael" => Language::Portuguese,
        _ => Language::English,
    }
}

/// Voix par défaut de la langue dans le programme officiel
/// (`DEFAULT_VOICE_FOR_LANGUAGE`, Alba sinon) : son locuteur la parle
/// d'origine.
pub fn native_voice(language: Language) -> &'static str {
    match language {
        Language::English => "alba",
        Language::French => "estelle",
        Language::German => "juergen",
        Language::Spanish => "lola",
        Language::Italian => "giovanni",
        Language::Portuguese => "rafael",
        Language::Dutch => "daan",
    }
}

/// Nom d'une voix pour l'interface (« bill_boerst » → « Bill Boerst »).
pub fn voice_label(voice: &str) -> String {
    voice
        .split('_')
        .map(|w| {
            let mut c = w.chars();
            c.next()
                .map_or_else(String::new, |f| f.to_uppercase().chain(c).collect())
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn voice_file(voice: &str) -> Option<&'static str> {
    let i = VOICES.iter().position(|&v| v == voice)?;
    Some(pins::VOICE_FILES[i])
}

/// Fichiers d'une langue avec une voix : modèle, vocabulaire, voix. `None` :
/// voix inconnue.
fn pinned(language: Language, voice: &str) -> Option<[PinnedFile; 3]> {
    let files = language.files();
    let i = VOICES.iter().position(|&v| v == voice)?;
    Some([
        (WEIGHTS, files.model.0, files.model.1),
        (TOKENIZER, files.tokenizer.0, files.tokenizer.1),
        (pins::VOICE_FILES[i], files.voices[i].0, files.voices[i].1),
    ])
}

fn models_dir() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME").ok_or(tr!("common.home_folder_not_found"))?;
    Ok(PathBuf::from(home).join(".cache/voxbridge/models/pocket"))
}

fn language_dir(language: Language) -> Result<PathBuf, String> {
    Ok(models_dir()?.join(language.dir_name()))
}

fn url(language: Language) -> impl Fn(&str) -> String {
    let base = format!(
        "https://huggingface.co/kyutai/pocket-tts-without-voice-cloning/resolve/{}/languages/{}",
        pins::REVISION,
        language.folder()
    );
    move |name: &str| match name {
        WEIGHTS | TOKENIZER => format!("{base}/{name}"),
        voice => format!("{base}/embeddings/{voice}"),
    }
}

/// Dossier de la langue si son modèle et cette voix sont complets.
pub fn installed(language: Language, voice: &str) -> Option<PathBuf> {
    let dir = language_dir(language).ok()?;
    let files = pinned(language, voice)?;
    voxbridge_fetch::is_complete(&dir, &files).then_some(dir)
}

/// Modèle de la langue complet (avec au moins une voix ou non).
pub fn language_installed(language: Language) -> bool {
    let (Ok(dir), Some(files)) = (language_dir(language), pinned(language, DEFAULT_VOICE)) else {
        return false;
    };
    voxbridge_fetch::is_complete(&dir, &files[..2])
}

/// Taille de la langue avec une voix (modèle compris), puis de la voix seule.
pub fn sizes(language: Language, voice: &str) -> (u64, u64) {
    pinned(language, voice).map_or((0, 0), |f| (f.iter().map(|x| x.1).sum(), f[2].1))
}

/// Télécharge ce qui manque du modèle de la langue et de la voix (fichiers
/// vérifiés, reprise d'un téléchargement coupé). Jamais d'autre langue en
/// réserve : les fichiers de même nom ont la même taille partout.
pub fn download_voice(
    language: Language,
    voice: &str,
    on_progress: impl FnMut(&DownloadProgress),
    cancel: &AtomicBool,
) -> Result<PathBuf, String> {
    let dir = language_dir(language)?;
    let files = pinned(language, voice).ok_or_else(|| tr!("pocket_model.unknown_voice"))?;
    // Modèle déjà là : la voix seule, sans rendre la langue indisponible
    // pendant le téléchargement ni après une annulation.
    if voxbridge_fetch::is_complete(&dir, &files[..2]) {
        voxbridge_fetch::add_file(
            &dir,
            &files[..2],
            files[2],
            &url(language)(files[2].0),
            on_progress,
            cancel,
            FetchLimits::DEFAULT,
        )?;
        return Ok(dir);
    }
    voxbridge_fetch::install(
        &dir,
        &files,
        url(language),
        Vec::new,
        on_progress,
        cancel,
        FetchLimits::DEFAULT,
    )?;
    Ok(dir)
}

/// Place libérée en supprimant la langue (toutes ses voix).
pub fn language_removable_size(language: Language) -> u64 {
    language_dir(language).map_or(0, |d| voxbridge_fetch::removable_size(&d))
}

/// Supprime la langue et ses voix (refusé pendant son téléchargement).
pub fn remove_language(language: Language) -> Result<u64, String> {
    voxbridge_fetch::remove_install(&language_dir(language)?)
}

/// Supprime une voix de la langue, le modèle restant (refusé pendant un
/// téléchargement de la langue) ; renvoie les octets libérés.
pub fn remove_voice(language: Language, voice: &str) -> Result<u64, String> {
    let name = voice_file(voice).ok_or_else(|| tr!("pocket_model.unknown_voice"))?;
    voxbridge_fetch::remove_file(&language_dir(language)?, name)
}

/// Lecture à voix haute : le français, voix Estelle.
const READER: (Language, &str) = (Language::French, DEFAULT_VOICE);

/// Taille à télécharger et place occupée par la voix de la lecture, en octets.
pub const SIZE: u64 = {
    let f = &pins::FILES[1];
    f.model.0 + f.tokenizer.0 + f.voices[ESTELLE].0
};
/// Rang d'Estelle dans [`VOICES`] (vérifié par un test).
const ESTELLE: usize = 9;

/// Dossier de la voix de la lecture si elle est complète.
pub fn local_dir() -> Option<PathBuf> {
    installed(READER.0, READER.1)
}

/// Place libérée en supprimant la voix de la lecture (le français entier).
pub fn removable_size() -> u64 {
    language_removable_size(READER.0)
}

/// Supprime la voix de la lecture (le français entier).
pub fn remove() -> Result<u64, String> {
    remove_language(READER.0)
}

/// Télécharge la voix de la lecture.
pub fn download(
    on_progress: impl FnMut(&DownloadProgress),
    cancel: &AtomicBool,
) -> Result<PathBuf, String> {
    download_voice(READER.0, READER.1, on_progress, cancel)
}

#[cfg(test)]
fn install(
    dir: &Path,
    on_progress: impl FnMut(&DownloadProgress),
    cancel: &AtomicBool,
) -> Result<(), String> {
    let files = pinned(READER.0, READER.1).expect("voix connue");
    voxbridge_fetch::install(
        dir,
        &files,
        url(READER.0),
        Vec::new,
        on_progress,
        cancel,
        FetchLimits::DEFAULT,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn french_reader_keeps_its_files() {
        assert_eq!(VOICES[ESTELLE], DEFAULT_VOICE);
        // Mêmes fichiers que la première installation : rien à retélécharger.
        assert_eq!(Language::French.dir_name(), "pocket-tts-french-estelle");
        assert_eq!(SIZE, 219_029_196 + 246_403 + 7_571_256);
        let files = pinned(Language::French, DEFAULT_VOICE).unwrap();
        assert!(files[0].2.starts_with("56366cfe"));
        assert!(files[1].2.starts_with("6211acff"));
        assert_eq!(files[2].0, "estelle.safetensors");
        assert!(files[2].2.starts_with("d9efd556"));
    }

    #[test]
    fn each_voice_has_one_origin() {
        let count = |l: Language| VOICES.iter().filter(|&&v| origin(v) == l).count();
        assert_eq!(count(Language::English), 21);
        for l in Language::ALL {
            let native = native_voice(l);
            assert!(VOICES.contains(&native), "{native}");
            assert_eq!(origin(native), l, "{native}");
            if l != Language::English {
                assert_eq!(count(l), 1, "{l:?}");
            }
        }
    }

    #[test]
    fn languages_and_voices() {
        assert_eq!(Language::from_code("pt-BR"), Some(Language::Portuguese));
        assert_eq!(Language::from_code("NL"), Some(Language::Dutch));
        assert_eq!(Language::from_code("ja"), None);
        for l in Language::ALL {
            assert_eq!(Language::from_code(l.code()), Some(l));
            assert_eq!(l.files().voices.len(), VOICES.len());
        }
        assert_eq!(voice_label("bill_boerst"), "Bill Boerst");
        assert!(pinned(Language::German, "personne").is_none());
        // Fichiers propres à chaque langue.
        let de = pinned(Language::German, DEFAULT_VOICE).unwrap();
        let fr = pinned(Language::French, DEFAULT_VOICE).unwrap();
        assert_ne!(de[0].2, fr[0].2);
        assert_ne!(de[2].2, fr[2].2);
    }

    /// Télécharge 227 Mo dans un dossier temporaire, puis lit un texte avec
    /// des nombres et arrête une seconde lecture dès le premier son.
    /// `cargo test -p voxbridge-pocket --release -- --ignored --nocapture`
    #[test]
    #[ignore = "télécharge 227 Mo"]
    fn installs_speaks_and_stops() {
        // `POCKET_DIR` : dossier d'une voix déjà là, à ne pas retélécharger.
        let given = std::env::var_os("POCKET_DIR").map(PathBuf::from);
        let temp = std::env::temp_dir().join(format!("voxbridge-pocket-{}", std::process::id()));
        let dir = given
            .clone()
            .unwrap_or_else(|| temp.join(READER.0.dir_name()));
        install(&dir, |_| {}, &AtomicBool::new(false)).unwrap();

        let start = std::time::Instant::now();
        let mut voice = PocketVoice::load(&dir).unwrap();
        println!("chargée en {:?}", start.elapsed());
        let rate = voice.sample_rate();
        assert_eq!(rate, 24_000);
        let start = std::time::Instant::now();
        let mut first = None;
        let mut pcm: Vec<f32> = Vec::new();
        let text = "Il est 14 h 35. Le billet coûte 21,50 €, soit 15 % de moins !";
        voice
            .speak(text, |samples| {
                first.get_or_insert_with(|| start.elapsed());
                pcm.extend_from_slice(samples);
                true
            })
            .unwrap();
        let seconds = pcm.len() as f32 / rate as f32;
        println!(
            "{seconds:.1} s de son en {:?}, premier son {first:?}",
            start.elapsed()
        );
        assert!((4.0..15.0).contains(&seconds), "{seconds} s");
        assert!(pcm.iter().any(|s| s.abs() > 0.1));

        let start = std::time::Instant::now();
        let mut blocks = 0;
        let long = "Une phrase assez longue pour durer plusieurs secondes. ".repeat(20);
        voice
            .speak(&long, |_| {
                blocks += 1;
                false
            })
            .unwrap();
        println!("arrêtée en {:?}", start.elapsed());
        assert_eq!(blocks, 1);
        // Rien de lisible : rien n'est dit, sans erreur.
        voice.speak("🎉 ***", |_| panic!("rien à dire")).unwrap();
        if given.is_none() {
            std::fs::remove_dir_all(temp).unwrap();
        }
    }
}
