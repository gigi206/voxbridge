//! Voix Pocket TTS (Kyutai, petit modèle français de 2026, voix « Estelle »,
//! 24 kHz) sur le processeur, avec le moteur Rust `ptts` de Gradium. Choisie
//! à l'écoute contre siwis. Configuration, état de la voix et boucle de
//! génération repris du programme officiel (`kyutai-labs/pocket-tts` v4.0.1,
//! MIT) : même son à l'échantillon près, vérifié le 2026-12-16.
//!
//! Modèle CC-BY 4.0. Il ne sait pas lire les chiffres : voir [`text`].

mod letters;
mod model;
mod text;

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

pub use model::PocketVoice;
use voxbridge_fetch::{DownloadProgress, FetchLimits, PinnedFile};

const DIR: &str = "pocket-tts-french-estelle";
const WEIGHTS: &str = "model.safetensors";
const TOKENIZER: &str = "tokenizer.json";
const VOICE: &str = "estelle.safetensors";

/// Fichiers épinglés (révision ci-dessous, tailles et SHA-256 vérifiés au
/// téléchargement le 2026-12-16). Dépôt sans le clonage de voix : accessible
/// sans compte.
const FILES: &[PinnedFile] = &[
    (
        WEIGHTS,
        219_029_196,
        "56366cfed6c25bfcd3bf4c61e66e06efaf52e78a5d06e1dcade1c588495bc699",
    ),
    (
        TOKENIZER,
        246_403,
        "6211acffe9cb95172f71f0051f18e26ea305b2b32ea00b331ee976551c70887f",
    ),
    (
        VOICE,
        7_571_256,
        "d9efd55657f74ba9483caec23f9fd1d155e121b058feef86af3760d54ea8aa15",
    ),
];
const BASE_URL: &str = "https://huggingface.co/kyutai/pocket-tts-without-voice-cloning/resolve/0fc18535ef60b43603130f82832a2b6dbbe6b04b/languages/french";

/// Taille à télécharger et place occupée, en octets.
pub const SIZE: u64 = FILES[0].1 + FILES[1].1 + FILES[2].1;

fn dir() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME").ok_or("dossier personnel introuvable")?;
    Ok(PathBuf::from(home)
        .join(".cache/voxbridge/models/pocket")
        .join(DIR))
}

fn url(name: &str) -> String {
    match name {
        VOICE => format!("{BASE_URL}/embeddings/{name}"),
        _ => format!("{BASE_URL}/{name}"),
    }
}

/// Dossier de la voix si elle est complète.
pub fn local_dir() -> Option<PathBuf> {
    let dir = dir().ok()?;
    voxbridge_fetch::is_complete(&dir, FILES).then_some(dir)
}

/// Place libérée en supprimant la voix.
pub fn removable_size() -> u64 {
    dir().map_or(0, |d| voxbridge_fetch::removable_size(&d))
}

/// Supprime la voix (refusé pendant son téléchargement) ; renvoie les octets
/// libérés.
pub fn remove() -> Result<u64, String> {
    voxbridge_fetch::remove_install(&dir()?)
}

/// Télécharge la voix (fichiers vérifiés, reprise d'un téléchargement coupé).
pub fn download(
    on_progress: impl FnMut(&DownloadProgress),
    cancel: &AtomicBool,
) -> Result<PathBuf, String> {
    let dir = dir()?;
    install(&dir, on_progress, cancel)?;
    Ok(dir)
}

fn install(
    dir: &Path,
    on_progress: impl FnMut(&DownloadProgress),
    cancel: &AtomicBool,
) -> Result<(), String> {
    voxbridge_fetch::install(
        dir,
        FILES,
        url,
        Vec::new,
        on_progress,
        cancel,
        FetchLimits::DEFAULT,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Télécharge 227 Mo dans un dossier temporaire, puis lit un texte avec
    /// des nombres et arrête une seconde lecture dès le premier son.
    /// `cargo test -p voxbridge-pocket --release -- --ignored --nocapture`
    #[test]
    #[ignore = "télécharge 227 Mo"]
    fn installs_speaks_and_stops() {
        // `POCKET_DIR` : dossier d'une voix déjà là, à ne pas retélécharger.
        let given = std::env::var_os("POCKET_DIR").map(PathBuf::from);
        let temp = std::env::temp_dir().join(format!("voxbridge-pocket-{}", std::process::id()));
        let dir = given.clone().unwrap_or_else(|| temp.join(DIR));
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
