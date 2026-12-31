//! Le moteur d'une écoute : son choix, son chargement, et qui prend sa suite.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use voxbridge_core::config::{Lang, LocalAsr, SubtitleEngine};
use voxbridge_core::stt::SttEvent;
use voxbridge_gemini::stt::{GeminiStt, Mode, TranscribeConfig};
use voxbridge_gemini::turns::GeminiTurns;
use voxbridge_sherpa::asr::{self, AsrModel, CohereWorker, Nemotron, Vad};
use voxbridge_sherpa::stt::{self as local, LocalSubtitles, PhraseLimits, SubtitleModels, Voices};

use super::{Notify, RATE, seconds};
use crate::i18n::{self, tr};
use crate::listen_setup::{gemini_languages, installed, language};
use crate::subtitles::Source;
use crate::subtitles::local_translation;
use crate::subtitles::translated::Translation;

/// Son ajouté avant le début détecté d'un tour envoyé à Gemini (en plus du
/// délai de détection) : mots entiers.
const TURN_PRE_ROLL: f64 = 0.75;
/// Attente des derniers textes de Gemini à l'arrêt (le moteur en prend 3).
const ENGINE_FINISH: Duration = Duration::from_secs(4);
/// Attente de ce qu'un moteur remplacé avait à l'écran : il le rend sans rien
/// demander à Google.
const GIVE_BACK: Duration = Duration::from_secs(1);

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

    /// `notify` : appelé à chaque texte de Gemini ; `marks` : les prises de
    /// parole sont marquées, sinon Gemini découpe lui-même.
    fn gemini(
        &self,
        notices: &mut Vec<String>,
        notify: Notify,
        marks: bool,
    ) -> Result<Engine, String> {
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
        if marks {
            let turns = GeminiTurns::spawn(key, config, tx, notify).map_err(|e| e.to_string())?;
            return Ok(Engine::Turns { turns, rx, sent: 0 });
        }
        // Illisible, la voie l'a déjà dit.
        if installed(AsrModel::Silero).is_err() {
            notices.push(tr!("subtitles_listening.no_silero_detector").into());
        }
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

    /// Cohere Nano en direct, réécrit par le Cohere de toutes les voix.
    fn cohere(&self) -> Result<Engine, String> {
        let lang = language(LocalAsr::Cohere, &self.lang)?;
        let nano = installed(AsrModel::CohereNano)?.join(asr::COHERE_NANO.0);
        let last = installed(AsrModel::Cohere)?.join(asr::COHERE.0);
        let vad = subtitle_vad()?;
        let models = SubtitleModels::Cohere {
            nano: CohereWorker::spawn(nano, asr::nano_threads())?,
            last: CohereWorker::for_subtitles(last)?,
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

    /// Ce que devient la traduction de Gemini avec le relais local, précisé
    /// dans ses messages.
    pub(super) fn untranslated(&self) -> &'static str {
        match &self.translate {
            Some(target) if self.lang.same_language(target) => "",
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
        marks: bool,
    ) -> Result<(Engine, Option<String>), String> {
        let primary = match self.engine {
            SubtitleEngine::Gemini => self.gemini(notices, notify, marks),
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
    local::subtitle_vad(&silero)
}

/// Moteur d'une écoute.
pub(super) enum Engine {
    /// Tours découpés par Silero ; `sent` : fin du dernier envoyé (le
    /// suivant ne commence pas avant).
    Turns {
        turns: GeminiTurns,
        rx: mpsc::Receiver<SttEvent>,
        sent: usize,
    },
    /// Découpage par Gemini (Silero absent).
    Gemini(GeminiStt, mpsc::Receiver<SttEvent>),
    Local(Box<LocalSubtitles>, LocalAsr),
    /// Traduction en direct (texte de la traduction).
    Translate(Box<Translation>),
}

impl Engine {
    pub(super) fn name(&self) -> &'static str {
        match self {
            Engine::Turns { .. } | Engine::Gemini(..) => "Gemini",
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
            Engine::Turns { turns, .. } => turns.mute(),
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

    /// Écoute un bloc ; `marks` : débuts et fins de parole qu'il a révélés
    /// (positions dans l'écoute) ; `post_roll` : son gardé après une fin.
    /// Rend ce qu'un moteur local en tire aussitôt.
    pub(super) fn hear(
        &mut self,
        block: &[f32],
        marks: &[(bool, usize)],
        post_roll: f64,
    ) -> Vec<SttEvent> {
        match self {
            Engine::Turns { turns, sent, .. } => {
                turns.audio(block);
                for &(started, at) in marks {
                    if started {
                        turns.start(turn_start(at, *sent));
                    } else {
                        *sent = at + seconds(post_roll);
                        turns.end(*sent);
                    }
                }
            }
            Engine::Gemini(stt, _) => stt.audio(block),
            Engine::Local(pipeline, _) => return pipeline.push(block),
            Engine::Translate(translation) => {
                translation.audio(block);
                for &(started, at) in marks {
                    translation.speech(started, at as f64 / RATE as f64);
                }
            }
        }
        Vec::new()
    }

    /// Ce que Gemini a rendu depuis, `position` secondes étant écoutées.
    pub(super) fn poll(&mut self, position: f64) -> Vec<SttEvent> {
        match self {
            Engine::Turns { rx, .. } | Engine::Gemini(_, rx) => rx.try_iter().collect(),
            Engine::Translate(translation) => translation.poll(position),
            Engine::Local(..) => Vec::new(),
        }
    }

    /// Demande la phrase en cours à Gemini, sans l'attendre.
    pub(super) fn ask_the_end(&self) {
        match self {
            Engine::Turns { turns, .. } => turns.finish(),
            Engine::Gemini(stt, _) => stt.finish(),
            Engine::Local(..) | Engine::Translate(_) => {}
        }
    }

    /// Les derniers textes, attendus ; `voices` : les coupes par voix.
    pub(super) fn finish(&mut self, voices: Option<&Voices>, position: f64) -> Vec<SttEvent> {
        match self {
            Engine::Local(pipeline, _) => pipeline.finish(voices),
            Engine::Translate(translation) => translation.finish(position, ENGINE_FINISH),
            Engine::Turns { rx, .. } | Engine::Gemini(_, rx) => last_events(rx, ENGINE_FINISH),
        }
    }

    /// Moteur remplacé : la phrase commencée, que personne ne finira (la
    /// traduction en direct l'a déjà rendue avant de se dire muette).
    pub(super) fn give_back(self) -> Vec<SttEvent> {
        match self {
            Engine::Turns { turns, rx, .. } => {
                drop(turns);
                last_events(&rx, GIVE_BACK)
            }
            Engine::Gemini(..) | Engine::Local(..) | Engine::Translate(_) => Vec::new(),
        }
    }
}

/// Début d'un tour dont la parole commence à `at` : un peu avant, mais pas
/// dans le tour déjà envoyé jusqu'à `sent`.
fn turn_start(at: usize, sent: usize) -> usize {
    at.saturating_sub(seconds(TURN_PRE_ROLL)).max(sent)
}

/// Derniers événements d'un moteur prié de finir : jusqu'à la fermeture de
/// son canal, au plus `limit`.
fn last_events(rx: &mpsc::Receiver<SttEvent>, limit: Duration) -> Vec<SttEvent> {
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

    /// Le relais ne promet pas de traduire ce qui est déjà dans la langue
    /// demandée.
    #[test]
    fn a_relay_says_nothing_of_a_translation_not_needed() {
        use voxbridge_sherpa::stt::SUBTITLE_LIMITS;
        let said = |heard: &str, target: &str| {
            let (source, heard) = (Source::Mic(None), Lang::new(heard));
            Hearing {
                translate: Some(Lang::new(target)),
                ..Hearing::local(source, heard, LocalAsr::Cohere, SUBTITLE_LIMITS)
            }
            .untranslated()
        };
        assert_eq!(said("fr-FR", "fr"), "");
        assert_ne!(said("en", "fr"), "");
        assert_ne!(said("auto", "fr"), "");
    }

    /// Un tour part un peu avant la parole, sans reprendre le précédent.
    #[test]
    fn a_turn_starts_before_its_speech_but_after_the_previous_turn() {
        let second = RATE;
        assert_eq!(
            turn_start(10 * second, 0),
            10 * second - seconds(TURN_PRE_ROLL)
        );
        assert_eq!(
            turn_start(10 * second, 10 * second - 100),
            10 * second - 100
        );
        // Parole dès le début de l'écoute.
        assert_eq!(turn_start(100, 0), 0);
    }
}
