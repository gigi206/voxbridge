//! Audio PipeWire de voxbridge : thread dédié qui possède la boucle PipeWire,
//! capture du micro physique, micro virtuel `translated_mic` et flux entrant
//! (capture d'une application, traduction et original dans le casque),
//! capture d'une application et d'un micro pour les sous-titres, lecture à
//! voix haute.

mod app_capture;
mod defaults;
mod format;
mod graph;
mod incoming;
mod mic;
mod speech;
mod state;
mod streams;
mod thread;
mod virtual_mic;

pub use app_capture::AppCaptureStats;
pub use graph::NodeInfo;
pub use incoming::{IncomingSetup, IncomingStats, REDIRECT_SINK, redirect_state_file};
pub use mic::CaptureStats;
pub use speech::SpeechStats;
pub use thread::{AudioError, Pending, PwThread, RecordMic};
pub use virtual_mic::PlayoutCounters;
