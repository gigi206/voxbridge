//! Un modèle abîmé est refusé sans arrêter le programme : sans la garde C++
//! de `vendor/sherpa-onnx-sys`, l'exception de sherpa-onnx tuerait ce
//! processus d'essai.

use std::path::PathBuf;

use voxbridge_sherpa::asr::{Nemotron, Vad};
use voxbridge_sherpa::piper::PiperVoice;
use voxbridge_sherpa::speakers::VoicePrint;

/// Dossier où chaque fichier attendu contient du texte au lieu d'un modèle.
fn garbage(name: &str, files: &[&str]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("voxbridge-abime-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for file in files {
        std::fs::write(dir.join(file), "ceci n'est pas un modèle\n".repeat(100)).unwrap();
    }
    dir
}

#[test]
fn a_damaged_speech_detector_is_refused() {
    let dir = garbage("vad", &["silero_vad.onnx"]);
    assert!(Vad::load(&dir.join("silero_vad.onnx"), 0.5, 20.0).is_err());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_damaged_voice_print_model_is_refused() {
    let dir = garbage("titanet", &["nemo_en_titanet_small.onnx"]);
    assert!(VoicePrint::load(&dir).is_err());
    let _ = std::fs::remove_dir_all(dir);
}

/// Un Nemotron et une voix aux listes de symboles abîmées : refusés avant que
/// sherpa-onnx, qui quitterait le programme, ne les lise. Que chaque petit
/// fichier ait son empreinte, les essais de `piper.rs` et d'`asr.rs` le voient.
#[test]
fn damaged_text_files_are_refused() {
    let dir = garbage(
        "textes",
        &[
            "encoder.int8.onnx",
            "decoder.int8.onnx",
            "joiner.int8.onnx",
            "tokens.txt",
            "fr_FR-siwis-medium.onnx",
        ],
    );
    assert!(Nemotron::load(&dir).is_err());
    assert!(PiperVoice::load(&dir).is_err());
    let _ = std::fs::remove_dir_all(dir);
}
