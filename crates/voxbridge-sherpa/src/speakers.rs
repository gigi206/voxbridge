//! Empreinte de voix d'une phrase (NeMo TitaNet small via sherpa-onnx), pour
//! distinguer plusieurs interlocuteurs dans un même son. Spike S-j : 15 ms
//! de calcul par phrase, voix bien séparées (même voix ≈ 0,77, voix
//! différentes ≈ 0,14 au cosinus), y compris après Opus.

use std::path::Path;

use sherpa_onnx::{SpeakerEmbeddingExtractor, SpeakerEmbeddingExtractorConfig};
use voxbridge_core::i18n::tr;
use voxbridge_core::stt::STT_RATE;

use crate::asr::TITANET;
use crate::gate::{self, Gated};

const THREADS: i32 = 2;

pub struct VoicePrint {
    extractor: Gated<SpeakerEmbeddingExtractor>,
}

impl VoicePrint {
    /// `dir` : dossier installé de [`crate::asr::AsrModel::Speakers`].
    pub fn load(dir: &Path) -> Result<Self, String> {
        let model = dir.join(TITANET.0);
        let _busy = gate::enter();
        let extractor = SpeakerEmbeddingExtractor::create(&SpeakerEmbeddingExtractorConfig {
            model: Some(model.to_string_lossy().into_owned()),
            num_threads: THREADS,
            ..Default::default()
        })
        .ok_or_else(|| {
            let model = model.display();
            tr!("sherpa_speakers.unreadable_voice_print_model")
        })?;
        Ok(Self {
            extractor: Gated::new(extractor),
        })
    }

    /// Empreinte normalisée (norme 1) d'une phrase 16 kHz ; `None` si elle
    /// est trop courte.
    pub fn embed(&self, samples: &[f32]) -> Option<Vec<f32>> {
        let _busy = gate::enter();
        let stream = self.extractor.create_stream()?;
        stream.accept_waveform(STT_RATE as i32, samples);
        stream.input_finished();
        if !self.extractor.is_ready(&stream) {
            return None;
        }
        let mut e = self.extractor.compute(&stream)?;
        let norm = e.iter().map(|x| x * x).sum::<f32>().sqrt();
        if norm <= f32::EPSILON {
            return None;
        }
        e.iter_mut().for_each(|x| *x /= norm);
        Some(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Modèle abîmé : une erreur, pas l'arrêt du programme (le texte se passe
    /// alors des interlocuteurs).
    #[test]
    fn a_broken_model_is_an_error() {
        let dir = std::env::temp_dir().join(format!("voxbridge-empreintes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dossier");
        for broken in [&b""[..], b"pas un modele"] {
            std::fs::write(dir.join(TITANET.0), broken).expect("fichier");
            assert!(VoicePrint::load(&dir).is_err());
        }
        std::fs::remove_dir_all(dir).expect("retrait");
    }
}
