//! Audio PipeWire de voxbridge : thread dédié qui possède la boucle PipeWire,
//! capture du micro physique et micro virtuel `translated_mic`.

mod format;
mod mic;
mod thread;
mod virtual_mic;

pub use mic::CaptureStats;
pub use thread::{AudioError, NodeInfo, PwThread};
pub use virtual_mic::PlayoutCounters;
