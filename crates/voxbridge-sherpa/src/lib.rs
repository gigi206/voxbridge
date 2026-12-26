//! Moteurs locaux (CPU, bibliothèques statiques). sherpa-onnx : voix Piper pour
//! la lecture à voix haute, reconnaissance vocale (Nemotron, Silero) pour la
//! dictée et les sous-titres, empreinte de voix (TitaNet) pour distinguer
//! plusieurs interlocuteurs. transcribe.cpp : Cohere, pour la dictée et le
//! texte définitif des sous-titres, et Nemotron 3 Diarization (seul à pouvoir
//! utiliser la carte graphique, fonctionnalité `cuda`).

pub mod asr;
pub mod diarize;
mod folder;
mod gate;
pub mod piper;
pub mod speakers;
mod spoken;
pub mod stt;

pub use gate::quiesce;
