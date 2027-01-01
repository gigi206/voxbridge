//! Sous-titres d'une conversation (D4) : l'interlocuteur (son d'une
//! application, capturé sans toucher à son routage) et moi (micro), chacun
//! transcrit par son moteur dans un fil à lui. Tout va dans une
//! [`Transcript`](voxbridge_core::transcript::Transcript) commune, rapportée à l'horloge de la session : de quoi
//! afficher, exporter, et servir à l'assistant (D5).
//!
//! - Un son qui se tarit (application en pause) est complété par du silence
//!   jusqu'à l'heure de la session : les bornes des segments restent sur
//!   l'horloge de la session, même après des pauses, et Gemini ne ferme pas
//!   sa connexion (60 s sans audio).
//! - Silero, s'il est installé, donne le début et la fin de chaque prise de
//!   parole, et découpe les tours envoyés à Gemini ([`GeminiTurns`](voxbridge_gemini::turns::GeminiTurns)) : la
//!   détection de Gemini décroche sur une parole continue (rien, ou ≈ 10 s
//!   perdues ; essai du 2026-10-19) et ses fins d'énoncé arrivent ≈ 1,5 s trop
//!   tard (spike S-i). Sans Silero, Gemini découpe lui-même.
//! - Quand Gemini échoue, Cohere ou Nemotron prend le relais (installé), avec
//!   des identifiants de segments décalés pour ne rien écraser.
//! - Plusieurs interlocuteurs (option, voie Interlocuteur) : chaque phrase
//!   découpée par Silero reçoit une empreinte de voix (TitaNet), regroupée
//!   avec les voix de la séance ([`Clusters`](voxbridge_core::speakers::Clusters)) ; Silero coupe alors aux
//!   pauses de 0,15 s, et les tours de Gemini aussi, pour qu'un tour ne
//!   mêle pas deux voix (spike S-j).
//!   Distinction « précise » (au choix) : Nemotron 3 Diarization suit les voix
//!   en continu, ≈ 1 s en retard ([`Diarizer`](voxbridge_sherpa::diarize::Diarizer), [`Turns`](voxbridge_core::speakers::Turns)) ; avec un
//!   moteur local, le texte est en plus coupé là où la voix change. Ses voix,
//!   renumérotées à chaque démarrage, sont rattachées à celles de la séance
//!   par leur empreinte ([`Bridge`](voxbridge_core::speakers::Bridge)) si TitaNet est installé.
//! - Les voix vivent dans la séance : après un arrêt, une relance retrouve
//!   leurs numéros et leurs noms.
//! - Sous-titres traduits (option, voie Interlocuteur) : la traduction en
//!   direct de Gemini remplace la transcription ([`translated`]) ; avec un
//!   moteur local, et pour le relais de Gemini, Hy-MT3 traduit sur cette
//!   machine ([`local_translation`]) s'il est installé.

pub mod cli;
pub mod colors;
pub(crate) mod lane;
pub mod listening;
pub mod local_translation;
mod originals;
pub mod translated;

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use voxbridge_core::config::{AppConfig, Lang, OnScreen, SpeakerEngine, SubtitleEngine};
use voxbridge_core::transcript::{Track, Voice, display_label, label_separator};
use voxbridge_sherpa::diarize::GPU_BUILD;
use voxbridge_sherpa::stt::SUBTITLE_LIMITS;

use self::lane::{Lane, LaneSetup};
use self::listening::{Hearing, Kind, Listening, Subscriber};
use crate::flows::SharedPw;
use crate::i18n::tr;
use crate::screen::{ScreenHold, ScreenSwitch, Shown};
use crate::seance::{Access, SharedTranscript};

/// Crête au-delà de laquelle une voie reçoit du son (≈ −50 dBFS), et durée
/// pendant laquelle on le considère présent après la dernière crête.
pub const SOUND_PEAK: f32 = 0.003;
pub const SOUND_HOLD: Duration = Duration::from_secs(8);

/// Source d'une voie.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// `application.name` de l'application.
    App(String),
    /// `node.name` du micro (aucun : source par défaut).
    Mic(Option<String>),
}

impl Source {
    /// Clé du son entendu : une appli à son nom (comme à la capture), un
    /// micro à son nœud, `default_mic` (celui par défaut) quand aucun n'est
    /// choisi ; rien s'il n'est pas connu. Deux pages entendent le même son
    /// quand leurs clés sont égales (écoutes partagées, écriture, écran).
    pub fn key(&self, default_mic: Option<&str>) -> Option<String> {
        match self {
            Source::App(app) => Some(format!("app:{app}")),
            Source::Mic(mic) => mic
                .as_deref()
                .or(default_mic)
                .map(|mic| format!("micro:{mic}")),
        }
    }

    /// Le micro par défaut, désigné par son nœud : une capture garde celui de
    /// son départ, même si le système en change.
    pub fn named(self, default_mic: Option<&str>) -> Self {
        match self {
            Source::Mic(None) => Source::Mic(default_mic.map(str::to_owned)),
            source => source,
        }
    }
}

/// Réglages d'une session de sous-titres.
#[derive(Debug, Clone)]
pub struct SubtitleSettings {
    pub voices: Vec<(Voice, Source, Lang)>,
    /// Distinguer plusieurs interlocuteurs dans le son de l'application.
    pub speakers: bool,
    pub speaker_engine: SpeakerEngine,
    /// Distinction précise sur la carte graphique.
    pub speakers_gpu: bool,
    pub engine: SubtitleEngine,
    /// Un modèle de cet ordinateur prend le relais quand Gemini échoue.
    pub fallback: bool,
    /// Modèle Gemini de transcription (liste « transcription »).
    pub transcribe_model: String,
    /// Voie Interlocuteur traduite dans cette langue : par Gemini avec lui,
    /// par Hy-MT3 sur cette machine avec un moteur local.
    pub translate: Option<Lang>,
    /// Modèle Gemini de traduction (liste « traduction », commun à la
    /// traduction entrante et sortante).
    pub translate_model: String,
    /// Sous-titres en superposition (bas de l'écran).
    pub overlay: bool,
}

impl SubtitleSettings {
    pub fn from_config(cfg: &AppConfig) -> Self {
        let s = &cfg.subtitles;
        let mut voices = Vec::new();
        if let Some(app) = &s.app {
            voices.push((
                Voice::Them,
                Source::App(app.clone()),
                s.app_language.clone(),
            ));
        }
        if s.mic_enabled {
            voices.push((
                Voice::Me,
                Source::Mic(cfg.mic_of(&s.mic)),
                s.mic_language.clone(),
            ));
        }
        Self {
            voices,
            speakers: s.speakers,
            speaker_engine: s.speaker_engine,
            speakers_gpu: s.speakers_gpu && GPU_BUILD,
            engine: s.engine,
            fallback: s.fallback,
            transcribe_model: cfg.gemini.transcribe_model.clone(),
            translate: s.translate.then(|| s.translate_language.clone()),
            translate_model: cfg.gemini.subtitles_model.clone(),
            overlay: s.overlay,
        }
    }
}

/// Événement d'une voie.
#[derive(Debug, Clone, PartialEq)]
pub enum SubtitleEvent {
    /// Moteur prêt.
    Ready { voice: Voice, engine: &'static str },
    /// Un modèle de cet ordinateur a pris la suite : pourquoi (gardé, les
    /// informations suivantes ne le remplacent pas).
    Relay { voice: Voice, message: String },
    /// Information : reconnexion de Gemini, chargement…
    Notice { voice: Voice, message: String },
    /// Dit par le moteur pendant l'arrêt : la dernière phrase peut manquer. À
    /// garder à l'écran, la voie n'y est déjà plus.
    Late { voice: Voice, message: String },
    /// La voie s'est arrêtée sur une erreur.
    Failed { voice: Voice, message: String },
    /// Superposition impossible ou arrêtée (les sous-titres continuent).
    Overlay(String),
}

/// Crête du son reçu au dernier passage, par voie (bits d'un f32, 0 à 1) ;
/// le silence ajouté pour tenir l'horloge n'y compte pas.
type Levels = Arc<[AtomicU32; 2]>;

fn level_slot(voice: Voice) -> usize {
    match voice {
        Voice::Them => 0,
        Voice::Me => 1,
    }
}

/// Session en cours : une écoute par voie, et sa place à l'écran.
pub struct Subtitles {
    seance: Access,
    /// Abonnement de chaque voie à son écoute (partagée avec une page qui
    /// entend le même son).
    listenings: Vec<Listening>,
    levels: Levels,
    /// Sous-titres à l'écran : réglage (changé en marche), et inscription à
    /// la superposition de la séance.
    overlay: ScreenSwitch,
    shown: Option<ScreenHold>,
}

impl Subtitles {
    /// Démarre une écoute par voie (le moteur s'y charge), qui écrit dans la
    /// séance. `notify` est appelé à chaque changement de la transcription.
    pub fn start(
        pw: SharedPw,
        settings: SubtitleSettings,
        seance: Access,
        key: Option<String>,
        events: mpsc::Sender<SubtitleEvent>,
        notify: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Self, String> {
        if settings.voices.is_empty() {
            return Err(tr!("subtitles.no_source_pick_an_app_or").into());
        }
        let t0 = seance.t0();
        let listenings = seance.listenings();
        let mut session = Self {
            seance: seance.clone(),
            listenings: Vec::new(),
            levels: Arc::default(),
            overlay: ScreenSwitch::new(OnScreen::Off),
            shown: None,
        };
        for (voice, source, lang) in &settings.voices {
            let translate = settings.translate.clone().filter(|_| *voice == Voice::Them);
            let lane = Lane::new(LaneSetup {
                voice: *voice,
                lang: lang.clone(),
                writer: seance.writer(*voice, translate.is_some()),
                events: events.clone(),
                notify: notify.clone(),
                levels: session.levels.clone(),
                speakers: (settings.speakers && *voice == Voice::Them)
                    .then_some(settings.speaker_engine),
                speakers_gpu: settings.speakers_gpu,
                translate: translate.clone(),
            });
            let hearing = Hearing {
                source: source.clone(),
                lang: lang.clone(),
                engine: settings.engine,
                limits: SUBTITLE_LIMITS,
                fallback: settings.fallback,
                model: settings.transcribe_model.clone(),
                translate,
                translate_model: settings.translate_model.clone(),
                key: key.clone(),
            };
            let subscriber = Subscriber {
                hearing,
                kind: Kind::Lane(Box::new(lane)),
            };
            let listening = Listening::open(Some(&listenings), pw.clone(), t0, subscriber)
                .map_err(|e| {
                    let who = display_label(voice.label(), true);
                    format!("{who}{}{e}", label_separator())
                })?;
            session.listenings.push(listening);
        }
        // Chaque voie avec son son : celui qu'un flux montre déjà ne se
        // montre plus par elle.
        let tracks = settings
            .voices
            .iter()
            .zip(&session.listenings)
            .map(|((voice, _, _), listening)| {
                (Track::from(*voice), Some(listening.sound().to_owned()))
            })
            .collect();
        session.set_overlay(settings.overlay);
        session.shown = Some(seance.screen().show(Shown {
            text: seance.transcript(),
            own: false,
            tracks,
            switch: session.overlay.clone(),
            since: seance.now(),
            t0: seance.t0(),
            report: Box::new(move |why| {
                let _ = events.send(SubtitleEvent::Overlay(tr!("subtitles.subtitle_overlay")));
            }),
        }));
        Ok(session)
    }

    /// Origine de l'horloge de la transcription (secondes depuis cet instant).
    pub fn started(&self) -> Instant {
        self.seance.t0()
    }

    pub fn transcript(&self) -> SharedTranscript {
        self.seance.transcript()
    }

    /// La séance où la session écrit.
    pub fn seance(&self) -> &Access {
        &self.seance
    }

    /// Sous-titres à l'écran demandés.
    pub fn overlay(&self) -> bool {
        self.overlay.get() != OnScreen::Off
    }

    /// Montre ou cache les sous-titres à l'écran pendant la session (un échec
    /// passé est réessayé quand on les redemande).
    pub fn set_overlay(&mut self, on: bool) {
        self.overlay.set(if on {
            OnScreen::Translation
        } else {
            OnScreen::Off
        });
    }

    /// Crête du son reçu sur `voice` au dernier passage (0 à 1).
    pub fn level(&self, voice: Voice) -> f32 {
        f32::from_bits(self.levels[level_slot(voice)].load(Ordering::Relaxed))
    }

    /// Flux de l'application reliés en ce moment (voie Interlocuteur) : 0 si
    /// elle ne joue pas, ou si son nom ne correspond à aucune application.
    pub fn app_streams(&self) -> Option<u64> {
        self.listenings.iter().find_map(Listening::app_streams)
    }
}

impl Drop for Subtitles {
    fn drop(&mut self) {
        // Les voies partent ensemble (chacune finit sa phrase, ses voix et
        // ses traductions) ; une écoute que personne d'autre n'entend s'arrête.
        for listening in &mut self.listenings {
            listening.leave();
        }
        self.listenings.clear();
        // Puis la session ne se montre plus.
        self.shown = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sans micro à elle, la voie « Moi » écoute le micro des Réglages.
    #[test]
    fn my_voice_follows_the_common_microphone() {
        let mut cfg = AppConfig::default();
        cfg.audio.mic = Some("commun".into());
        let heard = |cfg: &AppConfig| SubtitleSettings::from_config(cfg).voices[0].1.clone();
        assert_eq!(heard(&cfg), Source::Mic(Some("commun".into())));
        cfg.subtitles.mic = Some("casque".into());
        assert_eq!(heard(&cfg), Source::Mic(Some("casque".into())));
    }

    #[test]
    fn settings_follow_the_configuration() {
        let mut cfg = AppConfig::default();
        assert_eq!(SubtitleSettings::from_config(&cfg).voices.len(), 1);
        cfg.subtitles.app = Some("Firefox".into());
        cfg.subtitles.app_language = Lang::new("en-US");
        let s = SubtitleSettings::from_config(&cfg);
        assert_eq!(
            s.voices,
            vec![
                (
                    Voice::Them,
                    Source::App("Firefox".into()),
                    Lang::new("en-US")
                ),
                (Voice::Me, Source::Mic(None), Lang::new("fr-FR")),
            ]
        );
        assert_eq!(s.transcribe_model, cfg.gemini.transcribe_model);
        assert_eq!(s.translate, None);
        cfg.subtitles.translate = true;
        let s = SubtitleSettings::from_config(&cfg);
        assert_eq!(s.translate, Some(Lang::new("fr")));
        assert_eq!(s.translate_model, cfg.gemini.subtitles_model);
        cfg.subtitles.engine = SubtitleEngine::Nemotron;
        assert_eq!(
            SubtitleSettings::from_config(&cfg).translate,
            Some(Lang::new("fr")),
            "moteur local : traduit sur cette machine"
        );
    }
}
