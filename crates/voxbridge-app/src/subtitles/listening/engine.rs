//! Le moteur d'une écoute : son choix, son chargement, et qui prend sa suite.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use voxbridge_core::config::{Lang, LocalAsr, SubtitleEngine};
use voxbridge_core::stt::SttEvent;
use voxbridge_gemini::stt::{GeminiStt, Mode, TranscribeConfig};
use voxbridge_gemini::turns::GeminiTurns;
use voxbridge_sherpa::asr::{self, AsrModel, CohereWorker, Nemotron, Vad};
use voxbridge_sherpa::stt::{self as local, LocalSubtitles, PhraseLimits, SubtitleModels};

use super::Notify;
use crate::i18n::{self, tr};
use crate::listen_setup::{gemini_languages, installed, language};
use crate::subtitles::Source;
use crate::subtitles::local_translation;
use crate::subtitles::translated::Translation;

/// Attente des derniers textes de Gemini à l'arrêt (le moteur en prend 3).
pub(super) const ENGINE_FINISH: Duration = Duration::from_secs(4);

/// Ce qu'une écoute entend, et avec quoi.
#[derive(Clone)]
pub struct Hearing {
    pub source: Source,
    /// Langue entendue (« automatique » : Nemotron et Gemini seulement).
    pub lang: Lang,
    pub engine: SubtitleEngine,
    /// Coupe des phrases sans pause du moteur local.
    pub limits: PhraseLimits,
    /// Nemotron ou Cohere prend le relais quand Gemini échoue.
    pub fallback: bool,
    /// Modèle Gemini de transcription.
    pub model: String,
    /// Traduite en direct par Gemini dans cette langue (moteur Gemini).
    pub translate: Option<Lang>,
    pub translate_model: String,
    pub key: Option<String>,
}

impl Hearing {
    /// Écoute d'un moteur local, sans Gemini.
    pub fn local(source: Source, lang: Lang, asr: LocalAsr, limits: PhraseLimits) -> Self {
        Self {
            source,
            lang,
            engine: match asr {
                LocalAsr::Nemotron => SubtitleEngine::Nemotron,
                LocalAsr::Cohere => SubtitleEngine::Cohere,
            },
            limits,
            fallback: false,
            model: String::new(),
            translate: None,
            translate_model: String::new(),
            key: None,
        }
    }

    /// `notify` : appelé à chaque texte de Gemini.
    fn gemini(&self, notices: &mut Vec<String>, notify: Notify) -> Result<Engine, String> {
        let key = self.key.clone().ok_or(i18n::no_gemini_key())?;
        if let Some(target) = &self.translate {
            return Translation::start(key, &self.translate_model, target)
                .map(|t| Engine::Translate(Box::new(t)));
        }
        let config = TranscribeConfig {
            model: self.model.clone(),
            languages: gemini_languages(&self.lang),
            smart: false,
            vocabulary: Vec::new(),
        };
        let (tx, rx) = mpsc::channel();
        if installed(AsrModel::Silero).is_ok() {
            let turns = GeminiTurns::spawn(key, config, tx, notify).map_err(|e| e.to_string())?;
            return Ok(Engine::Turns(turns, rx));
        }
        notices.push(tr!("subtitles_listening.no_silero_detector").into());
        GeminiStt::spawn(key, config, Mode::Subtitles, tx, notify)
            .map(|stt| Engine::Gemini(stt, rx))
            .map_err(|e| e.to_string())
    }

    pub(super) fn nemotron(&self) -> Result<Engine, String> {
        let lang = language(LocalAsr::Nemotron, &self.lang)?;
        let nemotron = Nemotron::load(&installed(AsrModel::Nemotron)?)?;
        let models = SubtitleModels::Nemotron(nemotron);
        Ok(Engine::Local(
            Box::new(LocalSubtitles::new(models, subtitle_vad()?, &lang)),
            LocalAsr::Nemotron,
        ))
    }

    /// Cohere Nano en direct, réécrit par Cohere.
    fn cohere(&self) -> Result<Engine, String> {
        let lang = language(LocalAsr::Cohere, &self.lang)?;
        let nano = installed(AsrModel::CohereNano)?.join(asr::COHERE_NANO.0);
        let last = installed(AsrModel::Cohere)?.join(asr::COHERE.0);
        let vad = subtitle_vad()?;
        let models = SubtitleModels::Cohere {
            nano: CohereWorker::spawn(nano, asr::NANO_THREADS)?,
            last: CohereWorker::spawn(last, asr::cohere_threads())?,
        };
        Ok(Engine::Local(
            Box::new(LocalSubtitles::new(models, vad, &lang)),
            LocalAsr::Cohere,
        ))
    }

    /// Relais de Gemini : Cohere si ses modèles sont installés et la langue
    /// connue de lui (2 mots faux sur 428, contre 49 pour Nemotron), sinon
    /// Nemotron.
    pub(super) fn relay(&self) -> Result<Engine, String> {
        self.cohere().or_else(|cohere| {
            self.nemotron()
                .map_err(|nemotron| format!("{cohere}{}{nemotron}", i18n::then()))
        })
    }

    /// Le relais local ne traduit pas : précisé dans ses messages.
    pub(super) fn untranslated(&self) -> &'static str {
        match &self.translate {
            Some(target) if local_translation::missing(target).is_some() => {
                tr!("subtitles_listening.without_translation")
            }
            Some(_) => tr!("subtitles_listening.translated_on_this_computer_hy_mt3"),
            None => "",
        }
    }

    /// Moteur choisi, sinon le relais local, et pourquoi.
    pub(super) fn first_engine(
        &self,
        notices: &mut Vec<String>,
        notify: Notify,
    ) -> Result<(Engine, Option<String>), String> {
        let primary = match self.engine {
            SubtitleEngine::Gemini => self.gemini(notices, notify),
            SubtitleEngine::Nemotron => self.nemotron(),
            SubtitleEngine::Cohere => self.cohere(),
        };
        match primary {
            Err(e) if self.engine == SubtitleEngine::Gemini && self.fallback => {
                let engine = self.relay().map_err(|relay_error| {
                    let error = &e;
                    tr!("subtitles_listening.backup")
                })?;
                let (name, rest) = (engine.name(), self.untranslated());
                let why = tr!("subtitles_listening.gemini_unavailable_takes_over");
                Ok((engine, Some(why)))
            }
            other => other.map(|engine| (engine, None)),
        }
    }

    /// Qui prend la suite de `engine` (le modèle de cet ordinateur, ou
    /// Gemini) quand il s'arrête ou ne répond plus.
    pub(super) fn next(&self, engine: Option<LocalAsr>) -> Option<Relay> {
        match engine {
            None => self.fallback.then_some(Relay::Best),
            Some(LocalAsr::Cohere) if self.engine == SubtitleEngine::Gemini => {
                Some(Relay::Nemotron)
            }
            Some(_) => None,
        }
    }
}

/// Relais d'un moteur.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Relay {
    /// Cohere s'il le peut, sinon Nemotron ([`Hearing::relay`]).
    Best,
    /// Cohere était déjà le relais.
    Nemotron,
}

/// Pourquoi un moteur doit être remplacé.
pub(super) enum Trouble {
    Stopped(String),
    /// Google accepte les connexions et ne répond plus.
    Silent,
}

fn subtitle_vad() -> Result<Vad, String> {
    let silero = installed(AsrModel::Silero)?.join(asr::SILERO.0);
    Vad::load(&silero, local::SUBTITLE_SILENCE, local::LIVE_MAX_SPEECH)
}

/// Moteur d'une écoute.
pub(super) enum Engine {
    /// Tours découpés par Silero.
    Turns(GeminiTurns, mpsc::Receiver<SttEvent>),
    /// Découpage par Gemini (Silero absent).
    Gemini(GeminiStt, mpsc::Receiver<SttEvent>),
    Local(Box<LocalSubtitles>, LocalAsr),
    /// Traduction en direct (texte de la traduction).
    Translate(Box<Translation>),
}

impl Engine {
    pub(super) fn name(&self) -> &'static str {
        match self {
            Engine::Turns(..) | Engine::Gemini(..) => "Gemini",
            Engine::Translate(_) => tr!("subtitles_listening.gemini_translation"),
            Engine::Local(_, asr) => asr.name(),
        }
    }

    /// Modèle de cet ordinateur qui écoute, s'il y en a un.
    pub(super) fn local_kind(&self) -> Option<LocalAsr> {
        match self {
            Engine::Local(_, asr) => Some(*asr),
            _ => None,
        }
    }

    /// Gemini accepte les connexions et ne répond plus.
    pub(super) fn mute(&self) -> bool {
        match self {
            Engine::Turns(turns, _) => turns.mute(),
            Engine::Translate(translation) => translation.mute(),
            Engine::Gemini(..) | Engine::Local(..) => false,
        }
    }

    pub(super) fn local(&mut self) -> Option<&mut LocalSubtitles> {
        match self {
            Engine::Local(pipeline, _) => Some(pipeline),
            _ => None,
        }
    }
}

/// Derniers événements d'un moteur prié de finir : jusqu'à la fermeture de
/// son canal, au plus `limit`.
pub(super) fn last_events(rx: &mpsc::Receiver<SttEvent>, limit: Duration) -> Vec<SttEvent> {
    let deadline = Instant::now() + limit;
    std::iter::from_fn(|| {
        rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .ok()
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gemini est relayé si l'utilisateur le permet ; Cohere, son relais, par
    /// Nemotron ; un moteur local choisi, par personne.
    #[test]
    fn only_gemini_and_its_relay_are_replaced() {
        use voxbridge_sherpa::stt::SUBTITLE_LIMITS;
        let hearing = |engine, fallback| Hearing {
            engine,
            fallback,
            ..Hearing::local(
                Source::Mic(None),
                Lang::new("fr"),
                LocalAsr::Cohere,
                SUBTITLE_LIMITS,
            )
        };
        let gemini = hearing(SubtitleEngine::Gemini, true);
        assert_eq!(gemini.next(None), Some(Relay::Best));
        assert_eq!(gemini.next(Some(LocalAsr::Cohere)), Some(Relay::Nemotron));
        assert_eq!(gemini.next(Some(LocalAsr::Nemotron)), None);
        assert_eq!(hearing(SubtitleEngine::Gemini, false).next(None), None);
        let cohere = hearing(SubtitleEngine::Cohere, true);
        assert_eq!(cohere.next(Some(LocalAsr::Cohere)), None);
    }
}
