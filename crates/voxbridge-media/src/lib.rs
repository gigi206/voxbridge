//! Fichiers audio de voxbridge : un enregistrement s'écrit au fil de l'eau
//! ([`Writer`]), un fichier importé se décode en mono à la fréquence voulue
//! ([`decode`]). Rien d'autre du projet n'est utilisé ici.

mod read;
mod resample;
mod write;

pub use read::{Decoded, ReadError, decode};

/// Fréquences d'échantillonnage qu'un fichier ou un service peut annoncer : au-delà,
/// la donnée est fausse, et la suivre ferait réserver des gigaoctets.
pub const SAMPLE_RATES: std::ops::RangeInclusive<u32> = 4_000..=768_000;
pub use resample::Resampler;
pub use write::{Format, RECORD_RATE, Writer};
