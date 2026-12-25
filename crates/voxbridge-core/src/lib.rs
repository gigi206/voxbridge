//! Cœur de voxbridge : configuration, validation, interfaces des moteurs de
//! traduction et traitements audio sans dépendance système (testables partout).

pub mod assistant;
pub mod calibration;
pub mod card;
pub mod catalog;
pub mod config;
pub mod engine;
pub mod gapfill;
/// Langue des messages (crate `voxbridge-i18n`).
pub use voxbridge_i18n as i18n;
pub mod latency;
mod llama;
pub mod local_decision;
pub mod local_translation;
pub mod minutes;
pub mod mix;
pub mod offers;
pub mod pcm;
pub mod playout;
pub mod quota;
pub mod recap;
pub mod settings;
pub mod speakers;
pub mod stt;
pub mod sync;
pub mod text;
pub mod transcript;
pub mod usages;
pub mod vad;
pub mod validate;
pub mod voice;
pub mod words;
pub mod workflow;
