//! Fichiers audio de voxbridge : un enregistrement s'écrit au fil de l'eau
//! ([`Writer`]), un fichier importé se décode en mono à la fréquence voulue
//! ([`decode`]). Rien d'autre du projet n'est utilisé ici.

mod read;
mod resample;
mod write;

pub use read::{ReadError, decode};
pub use resample::Resampler;
pub use write::{Format, RECORD_RATE, Writer};
