//! Moteurs locaux sherpa-onnx (CPU, bibliothèque statique) : voix Piper pour
//! la lecture à voix haute, reconnaissance vocale (Nemotron, Cohere, Silero)
//! pour la dictée et les sous-titres, empreinte de voix (TitaNet) pour
//! distinguer plusieurs interlocuteurs.

pub mod asr;
pub mod piper;
pub mod speakers;
pub mod stt;
