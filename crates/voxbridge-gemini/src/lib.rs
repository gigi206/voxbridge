//! Client Gemini : traduction vocale en direct (`gemini-3.5-live-translate-preview`),
//! transcription en direct (dictée, sous-titres), correction d'une dictée,
//! lecture à voix haute (Gemini TTS) et assistant en direct (modèle texte).

/// Version de l'API Gemini, la même pour la WebSocket et les requêtes HTTP.
/// `v1` ne propose ni le direct, ni la voix, ni la transcription (vérifié le
/// 2026-10-16 : 24 modèles, WebSocket en 404).
macro_rules! api_version {
    () => {
        "v1beta"
    };
}

/// Racine des requêtes HTTP de l'API.
macro_rules! rest_base {
    () => {
        concat!("https://generativelanguage.googleapis.com/", api_version!())
    };
}

pub mod assist;
pub mod engine;
#[cfg(test)]
mod fake_server;
mod http;
mod lines;
mod live;
pub mod models;
pub mod protocol;
pub mod quota;
pub mod reconnect;
pub mod session;
pub mod stt;
pub mod text;
pub mod tts;
pub mod turns;
mod wording;

pub use http::{MAX_ANSWER, direct_if_local, network_cause, read_cause, reason, refusal_message};
