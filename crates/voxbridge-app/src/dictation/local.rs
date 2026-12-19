//! Moteurs locaux de la dictée : Nemotron (flux, texte dès le relâchement) et
//! Cohere (morceaux transcrits pendant l'appui, découpés par Silero).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use voxbridge_core::config::{Lang, LocalAsr};
use voxbridge_core::stt::STT_RATE;
use voxbridge_sherpa::asr::{self, AsrModel, CohereWorker, Nemotron, NemotronStream, Vad};
use voxbridge_sherpa::stt::{self as local, CohereDictation};

/// Threads de Nemotron (comme aux essais de D2b).
const NEMOTRON_THREADS: i32 = 4;

/// Moteur local chargé.
pub(crate) enum LocalEngine {
    Nemotron(Arc<Nemotron>),
    Cohere {
        worker: CohereWorker,
        silero: PathBuf,
    },
}

impl LocalEngine {
    /// Charge le modèle installé ; Cohere est prêt au retour (fichier lu :
    /// 0,2 s, ≈ 1 s à froid).
    pub(crate) fn load(kind: LocalAsr) -> Result<(Self, Duration), String> {
        let t = Instant::now();
        let engine = match kind {
            LocalAsr::Nemotron => {
                let dir = installed(AsrModel::Nemotron)?;
                LocalEngine::Nemotron(Nemotron::load(&dir, NEMOTRON_THREADS)?)
            }
            LocalAsr::Cohere => {
                let silero = installed(AsrModel::Silero)?.join(asr::SILERO.0);
                let worker = CohereWorker::spawn(
                    installed(AsrModel::Cohere)?.join(asr::COHERE.0),
                    asr::cohere_threads(),
                )
                .map_err(|e| e.to_string())?;
                // Le modèle se charge au premier travail : une seconde de silence.
                worker
                    .submit(vec![0.0; STT_RATE as usize], "fr", true)
                    .recv()
                    .map_err(|_| "Cohere arrêté".to_owned())??;
                LocalEngine::Cohere { worker, silero }
            }
        };
        Ok((engine, t.elapsed()))
    }

    pub(crate) fn name(&self) -> &'static str {
        self.kind().name()
    }

    fn kind(&self) -> LocalAsr {
        match self {
            LocalEngine::Nemotron(_) => LocalAsr::Nemotron,
            LocalEngine::Cohere { .. } => LocalAsr::Cohere,
        }
    }

    /// Nouvel énoncé.
    pub(crate) fn start(&self, lang: &Lang) -> Result<LocalUtterance, String> {
        let lang = &language(self.kind(), lang)?;
        Ok(match self {
            LocalEngine::Nemotron(model) => {
                LocalUtterance::Nemotron(NemotronStream::new(model.clone(), lang))
            }
            LocalEngine::Cohere { worker, silero } => {
                let vad = Vad::load(
                    silero,
                    local::DICTATION_SILENCE,
                    local::DICTATION_MAX_SPEECH,
                )?;
                LocalUtterance::Cohere(CohereDictation::new(worker.clone(), vad, lang))
            }
        })
    }

    /// Transcrit un énoncé déjà capturé (relais de Gemini).
    pub(crate) fn transcribe(&self, samples: &[f32], lang: &Lang) -> Result<String, String> {
        let mut utterance = self.start(lang)?;
        for chunk in samples.chunks(STT_RATE as usize / 10) {
            utterance.push(chunk);
        }
        utterance.finish()
    }
}

impl Drop for LocalEngine {
    fn drop(&mut self) {
        if let LocalEngine::Cohere { worker, .. } = self {
            worker.stop();
        }
    }
}

/// Code de `lang` pour ce moteur, ou pourquoi il ne peut pas la transcrire.
pub(crate) fn language(kind: LocalAsr, lang: &Lang) -> Result<String, String> {
    kind.language(lang).ok_or_else(|| {
        let name = kind.name();
        if lang.is_auto() {
            format!("{name} ne détecte pas la langue : en choisir une")
        } else {
            format!("{name} ne connaît pas la langue choisie ({lang})")
        }
    })
}

fn installed(model: AsrModel) -> Result<PathBuf, String> {
    model.local_dir().ok_or_else(|| {
        let name = match model {
            AsrModel::Nemotron => "Nemotron",
            AsrModel::Cohere => "Cohere",
            AsrModel::CohereNano => "Cohere Nano",
            AsrModel::Silero => "le détecteur de parole Silero",
            AsrModel::Speakers => "le modèle d'empreinte de voix TitaNet",
            AsrModel::Diarizer => "le modèle de suivi des voix Nemotron 3 Diarization",
        };
        format!("{name} n'est pas installé : téléchargez-le dans « Modèles et services »")
    })
}

/// Énoncé en cours d'un moteur local.
pub(crate) enum LocalUtterance {
    Nemotron(NemotronStream),
    Cohere(CohereDictation),
}

impl LocalUtterance {
    pub(crate) fn push(&mut self, samples: &[f32]) {
        match self {
            LocalUtterance::Nemotron(stream) => {
                stream.accept(samples);
            }
            LocalUtterance::Cohere(dictation) => dictation.push(samples),
        }
    }

    /// Relâchement : texte complet.
    pub(crate) fn finish(self) -> Result<String, String> {
        match self {
            LocalUtterance::Nemotron(stream) => Ok(stream.finish()),
            LocalUtterance::Cohere(dictation) => dictation.finish(),
        }
    }
}
