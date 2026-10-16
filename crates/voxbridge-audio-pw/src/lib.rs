//! Audio PipeWire de voxbridge : thread dédié qui possède la boucle PipeWire,
//! capture du micro physique, micro virtuel `translated_mic` et flux entrant
//! (capture d'une application, traduction et original dans le casque),
//! lecture à voix haute.

mod format;
mod incoming;
mod mic;
mod speech;
mod thread;
mod virtual_mic;

pub use incoming::{IncomingSetup, IncomingStats, REDIRECT_SINK, redirect_state_file};
pub use mic::CaptureStats;
pub use speech::{SPEECH_NODE_NAME, SpeechStats};
pub use thread::{AudioError, NodeInfo, PwThread};
pub use virtual_mic::PlayoutCounters;
