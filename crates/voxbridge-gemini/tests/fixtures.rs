//! Désérialise les messages réels du serveur capturés pendant le spike S-a
//! (2026-10-14, extrait LibriVox du domaine public ; données audio tronquées,
//! handle de reprise remplacé par une valeur factice).

use std::path::{Path, PathBuf};

use voxbridge_core::pcm;
use voxbridge_gemini::protocol::ServerMessage;

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn load(name: &str) -> ServerMessage {
    let text = std::fs::read_to_string(fixtures_dir().join(name)).unwrap();
    ServerMessage::parse(&text).unwrap_or_else(|e| panic!("{name} : {e}"))
}

#[test]
fn every_fixture_parses() {
    let mut count = 0;
    for entry in std::fs::read_dir(fixtures_dir()).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "json") {
            load(path.file_name().unwrap().to_str().unwrap());
            count += 1;
        }
    }
    assert!(count >= 7, "{count} fixtures seulement");
}

#[test]
fn setup_complete() {
    assert!(load("setupComplete.json").setup_complete.is_some());
}

#[test]
fn model_turn_carries_pcm16_24k() {
    let msg = load("serverContent_modelTurn.json");
    let chunks: Vec<_> = msg.audio_chunks().collect();
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].mime_type.as_deref(), Some("audio/pcm;rate=24000"));
    // 4096 caractères base64 = 3072 octets = 1536 échantillons.
    assert_eq!(
        pcm::decode_pcm16le_base64(&chunks[0].data).unwrap().len(),
        1536
    );
}

#[test]
fn transcriptions_carry_language_codes() {
    let input = load("serverContent_inputTranscription.json")
        .server_content
        .unwrap();
    let t = input.input_transcription.unwrap();
    assert_eq!(t.language_code.as_deref(), Some("en"));
    assert!(!t.text.is_empty());

    let output = load("serverContent_outputTranscription.json")
        .server_content
        .unwrap();
    assert_eq!(
        output
            .output_transcription
            .unwrap()
            .language_code
            .as_deref(),
        Some("fr")
    );
}

#[test]
fn usage_arrives_in_slices() {
    let msg = load("serverContent_usageMetadata.json");
    let usage = msg.usage_metadata.unwrap();
    assert_eq!(usage.prompt_token_count, Some(50));
    assert_eq!(usage.response_token_count, Some(50));
    assert_eq!(usage.total_token_count, Some(100));
    assert_eq!(msg.server_content, Some(Default::default()));
}

#[test]
fn session_resumption_update() {
    let update = load("sessionResumptionUpdate.json")
        .session_resumption_update
        .unwrap();
    assert!(update.resumable);
    assert!(update.new_handle.is_some());
}
