//! Moteurs locaux de la dictée : Nemotron (flux, texte dès le relâchement) et
//! Cohere (morceaux transcrits pendant l'appui, découpés par Silero).

use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use voxbridge_core::config::{Lang, LocalAsr};
use voxbridge_core::stt::STT_RATE;
use voxbridge_sherpa::asr::{self, AsrModel, CohereWorker, Nemotron, NemotronStream, Vad};
use voxbridge_sherpa::stt::{self as local, CohereDictation};

use crate::i18n::{self, tr};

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
                    .map_err(|_| local::cohere_stopped())??;
                LocalEngine::Cohere { worker, silero }
            }
        };
        Ok((engine, t.elapsed()))
    }

    /// Enregistrement : lots de phrases voisines lues ensemble (indices dans
    /// `phrases`). Nemotron les lit d'un seul flux, Cohere une à une.
    pub(crate) fn groups(&self, phrases: &[Range<usize>]) -> Vec<Range<usize>> {
        match self {
            LocalEngine::Nemotron(_) => local::groups(phrases),
            LocalEngine::Cohere { .. } => (0..phrases.len()).map(|i| i..i + 1).collect(),
        }
    }

    /// Texte de chaque phrase de `phrases[group]` dans le son entier.
    pub(crate) fn recording(
        &self,
        samples: &[f32],
        phrases: &[Range<usize>],
        group: Range<usize>,
        lang: &Lang,
    ) -> Result<Vec<(Range<usize>, String)>, String> {
        match self {
            LocalEngine::Nemotron(model) => {
                let lang = language(self.kind(), lang)?;
                Ok(local::nemotron_phrases(
                    model,
                    &lang,
                    samples,
                    &phrases[group],
                ))
            }
            // Cohere reçoit la phrase élargie, sans second découpage.
            LocalEngine::Cohere { worker, .. } => {
                let lang = language(self.kind(), lang)?;
                group
                    .map(|i| {
                        let range = phrases[i].clone();
                        let heard = surroundings(phrases, i, samples.len());
                        let text = worker
                            .submit(samples[heard].to_vec(), &lang, true)
                            .recv()
                            .map_err(|_| local::cohere_stopped())??;
                        Ok((range, text))
                    })
                    .collect()
            }
        }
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

/// Audio à lire pour la phrase `i` d'un enregistrement (voir
/// [`local::widened`]).
pub(crate) fn surroundings(phrases: &[Range<usize>], i: usize, len: usize) -> Range<usize> {
    let previous = i.checked_sub(1).map(|p| phrases[p].end);
    let next = phrases.get(i + 1).map(|p| p.start);
    local::widened(&phrases[i], previous, next, len)
}

/// Code de `lang` pour ce moteur, ou pourquoi il ne peut pas la transcrire.
pub(crate) fn language(kind: LocalAsr, lang: &Lang) -> Result<String, String> {
    kind.language(lang).ok_or_else(|| {
        let name = kind.name();
        if lang.is_auto() {
            tr!(
                format!("{name} ne détecte pas la langue : en choisir une"),
                format!("{name} doesn't detect the language: pick one"),
                format!("{name} 无法检测语言：请选择一种"),
            )
        } else {
            tr!(
                format!("{name} ne connaît pas la langue choisie ({lang})"),
                format!("{name} doesn't know the chosen language ({lang})"),
                format!("{name} 不支持所选语言（{lang}）"),
            )
        }
    })
}

fn installed(model: AsrModel) -> Result<PathBuf, String> {
    model
        .local_dir()
        .ok_or_else(|| i18n::to_download(i18n::asr_model(model)))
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
