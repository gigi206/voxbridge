//! Empreinte de voix d'une phrase (NeMo TitaNet small via sherpa-onnx), pour
//! distinguer plusieurs interlocuteurs dans un même son. Spike S-j : 15 ms
//! de calcul par phrase, voix bien séparées (même voix ≈ 0,77, voix
//! différentes ≈ 0,14 au cosinus), y compris après Opus.

use std::path::Path;

use sherpa_onnx::{SpeakerEmbeddingExtractor, SpeakerEmbeddingExtractorConfig};
use voxbridge_core::i18n::tr;
use voxbridge_core::stt::STT_RATE;

use crate::asr::TITANET;
use crate::gate;

const THREADS: i32 = 2;

pub struct VoicePrint {
    extractor: SpeakerEmbeddingExtractor,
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
            tr!(
                format!("modèle d'empreinte de voix illisible : {model}"),
                format!("unreadable voice print model: {model}"),
                format!("无法读取声纹模型：{model}"),
            )
        })?;
        Ok(Self { extractor })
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
