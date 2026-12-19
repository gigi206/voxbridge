//! Sous-titres d'une conversation (D4) : l'interlocuteur (son d'une
//! application, capturé sans toucher à son routage) et moi (micro), chacun
//! transcrit par son moteur dans un fil à lui. Tout va dans une
//! [`Transcript`] commune, rapportée à l'horloge de la session : de quoi
//! afficher, exporter, et servir à l'assistant (D5).
//!
//! - Un son qui se tarit (application en pause) est complété par du silence
//!   jusqu'à l'heure de la session : les bornes des segments restent sur
//!   l'horloge de la session, même après des pauses, et Gemini ne ferme pas
//!   sa connexion (60 s sans audio).
//! - Silero, s'il est installé, donne le début et la fin de chaque prise de
//!   parole, et découpe les tours envoyés à Gemini ([`GeminiTurns`]) : la
//!   détection de Gemini décroche sur une parole continue (rien, ou ≈ 10 s
//!   perdues ; essai du 2026-10-19) et ses fins d'énoncé arrivent ≈ 1,5 s trop
//!   tard (spike S-i). Sans Silero, Gemini découpe lui-même.
//! - Quand Gemini échoue, Cohere ou Nemotron prend le relais (installé), avec
//!   des identifiants de segments décalés pour ne rien écraser.
//! - Plusieurs interlocuteurs (option, voie Interlocuteur) : chaque phrase
//!   découpée par Silero reçoit une empreinte de voix (TitaNet), regroupée
//!   avec les voix de la séance ([`Clusters`]) ; Silero coupe alors aux
//!   pauses de 0,15 s, et les tours de Gemini aussi, pour qu'un tour ne
//!   mêle pas deux voix (spike S-j).
//!   Distinction « précise » (au choix) : Nemotron 3 Diarization suit les voix
//!   en continu, ≈ 1 s en retard ([`Diarizer`], [`Turns`]) ; avec un
//!   moteur local, le texte est en plus coupé là où la voix change. Ses voix,
//!   renumérotées à chaque démarrage, sont rattachées à celles de la séance
//!   par leur empreinte ([`Bridge`]) si TitaNet est installé.
//! - Les voix vivent dans la séance : après un arrêt, une relance retrouve
//!   leurs numéros et leurs noms.
//! - Sous-titres traduits (option, voie Interlocuteur) : la traduction en
//!   direct de Gemini remplace la transcription ([`translated`]) ; avec un
//!   moteur local, et pour le relais de Gemini, Hy-MT3 traduit sur cette
//!   machine ([`local_translation`]) s'il est installé.

pub mod cli;
pub mod local_translation;
mod originals;
pub mod overlay;
pub mod translated;

use std::collections::VecDeque;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use voxbridge_core::config::{AppConfig, Lang, LocalAsr, SpeakerEngine, SubtitleEngine};
use voxbridge_core::speakers::{Assignment, Bridge, Clusters, Settled, Turns};
use voxbridge_core::stt::{STT_RATE, SttEvent};
use voxbridge_core::transcript::{Transcript, Voice};
use voxbridge_gemini::stt::{GeminiStt, Mode, TranscribeConfig};
use voxbridge_gemini::turns::GeminiTurns;
use voxbridge_sherpa::asr::{self, AsrModel, CohereWorker, Nemotron, Vad, VadEvent};
use voxbridge_sherpa::diarize::{Diarizer, GPU_BUILD, Heard};
use voxbridge_sherpa::speakers::VoicePrint;
use voxbridge_sherpa::stt::{self as local, LocalSubtitles, SubtitleModels, Voices};

use voxbridge_audio_pw::AppCaptureStats;

use self::local_translation::LocalTranslator;
use self::translated::Translation;
use crate::dictation::{gemini_languages, local::language};
use crate::flows::{SharedPw, lock};
use crate::i18n::{self, tr};
use crate::overlay::SharedOverlay;
use crate::seance::{Access, SharedTranscript, Writer};

const RATE: usize = STT_RATE as usize;
/// Bloc donné aux moteurs : 100 ms.
const BLOCK: usize = RATE / 10;
/// Ring de la capture : de quoi couvrir le chargement d'un moteur local.
const RING: usize = RATE * 16;
const TICK: Duration = Duration::from_millis(50);
/// Entrée muette depuis ce délai : complétée par du silence.
const GAP_GRACE: Duration = Duration::from_millis(300);
/// Retard toléré du flux sur l'horloge de la session (latence de la capture).
const CLOCK_SLACK: f64 = 0.1;
/// Silence ajouté au plus en une fois (processus gelé : retard abandonné).
const MAX_FILL: usize = RATE * 2;
/// Détection locale de la parole : fin après 0,3 s de silence (calcul
/// d'avance de l'assistant, spike S-i), longues prises de parole permises.
const SPEECH_SILENCE: f32 = 0.3;
/// Tour le plus long envoyé à Gemini (son texte n'arrive qu'à la fin du tour).
const SPEECH_MAX: f32 = 15.0;
/// Son ajouté avant le début détecté d'un tour (en plus du délai de
/// détection) et après sa fin : mots entiers.
const TURN_PRE_ROLL: f64 = 0.75;
const TURN_POST_ROLL: f64 = 0.2;
/// Plusieurs interlocuteurs : pause qui termine une phrase (et un tour) ;
/// à 0,3 s, des répliques serrées étaient mêlées (spike S-j : 73-84 % de
/// parole bien attribuée, contre 97-98 % à 0,15 s).
const SPEAKER_SILENCE: f32 = 0.15;
/// Son gardé après la fin d'un tour quand on coupe à 0,15 s : moins que la
/// pause, sinon le tour mord sur la réplique suivante (dont le début serait
/// perdu, comme « Oui, » en D4a).
const SPEAKER_POST_ROLL: f64 = SPEAKER_SILENCE as f64 / 2.0;
/// Son récent gardé pour l'empreinte d'une phrase (plus que la plus longue).
const VOICE_HISTORY: f32 = SPEECH_MAX + 5.0;
/// Suivi des voix : retard signalé (≈ 1 s attendu).
const VOICES_TOO_LATE: f64 = 10.0;
/// Attente des dernières voix à l'arrêt.
const VOICES_FINISH: Duration = Duration::from_secs(3);
/// Arrêt : attente des traductions locales en cours (0,2 s chacune).
const TRANSLATION_FINISH: Duration = Duration::from_secs(5);
/// Délai de détection d'un début de parole par Silero (parole minimale).
const SPEECH_DETECT_LAG: f64 = 0.25;
const NEMOTRON_THREADS: i32 = 4;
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
    /// Nemotron prend le relais quand Gemini échoue.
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
                Source::Mic(s.mic.clone()),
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
    /// Information : relais, reconnexion de Gemini…
    Notice { voice: Voice, message: String },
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

/// Session en cours : captures et fils des voies.
pub struct Subtitles {
    pw: SharedPw,
    transcript: SharedTranscript,
    stop: Arc<AtomicBool>,
    workers: Vec<JoinHandle<()>>,
    /// Captures : numéro de celle d'une appli ; aucun : le micro.
    captures: Vec<Option<u32>>,
    app_stats: Option<Arc<AppCaptureStats>>,
    levels: Levels,
    /// Sous-titres en superposition : drapeau d'arrêt et fil.
    overlay: Option<(Arc<AtomicBool>, JoinHandle<()>)>,
    /// Superposition de la session (sous-titres et réponse de l'assistant).
    window: SharedOverlay,
    two_voices: bool,
    events: mpsc::Sender<SubtitleEvent>,
    /// Origine de l'horloge de la session (celle de la transcription).
    t0: Instant,
    /// Voie Interlocuteur traduite.
    translated: bool,
}

impl Subtitles {
    /// Démarre les captures puis un fil par voie (le moteur s'y charge),
    /// qui écrit dans la séance. `notify` est appelé à chaque changement de
    /// la transcription.
    pub fn start(
        pw: SharedPw,
        settings: SubtitleSettings,
        seance: Access,
        key: Option<String>,
        events: mpsc::Sender<SubtitleEvent>,
        notify: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Self, String> {
        if settings.voices.is_empty() {
            return Err(tr(
                "aucune source : choisir une application ou le micro",
                "no source: pick an app or the microphone",
                "没有音源：请选择应用或麦克风",
            )
            .into());
        }
        let transcript = seance.transcript();
        let stop = Arc::new(AtomicBool::new(false));
        let t0 = seance.t0();
        let has_app = settings
            .voices
            .iter()
            .any(|(_, source, _)| matches!(source, Source::App(_)));
        let mut session = Self {
            pw: pw.clone(),
            transcript: transcript.clone(),
            stop: stop.clone(),
            workers: Vec::new(),
            captures: Vec::new(),
            app_stats: None,
            levels: Arc::default(),
            overlay: None,
            window: SharedOverlay::default(),
            two_voices: settings.voices.len() == 2,
            events: events.clone(),
            t0,
            translated: settings.translate.is_some() && has_app,
        };
        for (voice, source, lang) in &settings.voices {
            let (producer, consumer) = rtrb::RingBuffer::new(RING);
            match source {
                Source::App(app) => {
                    let capture = lock(&pw)
                        .start_app_capture(app, STT_RATE, producer)
                        .map_err(|e| format!("{} : {e}", voice.label()))?;
                    session.app_stats = Some(capture.stats);
                    session.captures.push(Some(capture.id));
                }
                Source::Mic(mic) => {
                    let target = match mic {
                        Some(mic) => mic.clone(),
                        None => lock(&pw)
                            .default_source()
                            .map_err(|e| e.to_string())?
                            .ok_or(i18n::no_mic())?,
                    };
                    lock(&pw)
                        .start_subtitle_mic(&target, STT_RATE, producer)
                        .map_err(|e| format!("{} : {e}", voice.label()))?;
                    session.captures.push(None);
                }
            }
            let translate = settings.translate.clone().filter(|_| *voice == Voice::Them);
            let worker = VoiceWorker {
                voice: *voice,
                lang: lang.clone(),
                consumer,
                writer: seance.writer(*voice, translate.is_some()),
                events: events.clone(),
                notify: notify.clone(),
                stop: stop.clone(),
                levels: session.levels.clone(),
                t0,
                speakers: (settings.speakers && *voice == Voice::Them)
                    .then_some(settings.speaker_engine),
                speakers_gpu: settings.speakers_gpu,
                engine: settings.engine,
                fallback: settings.fallback,
                model: settings.transcribe_model.clone(),
                translate,
                translate_model: settings.translate_model.clone(),
                key: key.clone(),
            };
            let join = std::thread::Builder::new()
                .name(format!("sous-titres-{}", voice.label()))
                .spawn(move || worker.run())
                .map_err(|e| e.to_string())?;
            session.workers.push(join);
        }
        session.set_overlay(settings.overlay)?;
        Ok(session)
    }

    /// Origine de l'horloge de la transcription (secondes depuis cet instant).
    pub fn started(&self) -> Instant {
        self.t0
    }

    /// Voie Interlocuteur traduite : son texte suit la parole de plusieurs secondes.
    pub fn them_translated(&self) -> bool {
        self.translated
    }

    pub fn transcript(&self) -> SharedTranscript {
        self.transcript.clone()
    }

    /// Sous-titres en superposition demandés (lancés, ou en échec signalé).
    pub fn overlay(&self) -> bool {
        self.overlay.is_some()
    }

    /// Superposition de la session, pour la réponse de l'assistant.
    pub fn overlay_window(&self) -> SharedOverlay {
        self.window.clone()
    }

    /// Affiche ou cache les sous-titres en superposition pendant la session.
    /// L'arrêt n'attend pas : le fil est rejoint à la fin de la session.
    pub fn set_overlay(&mut self, on: bool) -> Result<(), String> {
        if on == self.overlay.is_some() {
            return Ok(());
        }
        if let Some((stop, join)) = self.overlay.take() {
            stop.store(true, Ordering::Relaxed);
            self.workers.push(join);
            return Ok(());
        }
        // Superposition arrêtée plus tôt dans la session : relancée.
        self.window.retry();
        let stop = Arc::new(AtomicBool::new(false));
        let join = overlay::spawn_feed(
            self.transcript.clone(),
            self.window.clone(),
            stop.clone(),
            self.two_voices,
            self.events.clone(),
        )
        .map_err(|e| e.to_string())?;
        self.overlay = Some((stop, join));
        Ok(())
    }

    /// Crête du son reçu sur `voice` au dernier passage (0 à 1).
    pub fn level(&self, voice: Voice) -> f32 {
        f32::from_bits(self.levels[level_slot(voice)].load(Ordering::Relaxed))
    }

    /// Flux de l'application reliés en ce moment (voie Interlocuteur) : 0 si
    /// elle ne joue pas, ou si son nom ne correspond à aucune application.
    pub fn app_streams(&self) -> Option<u64> {
        self.app_stats
            .as_ref()
            .map(|s| s.app_streams.load(Ordering::Relaxed))
    }
}

impl Drop for Subtitles {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.set_overlay(false);
        for join in self.workers.drain(..) {
            let _ = join.join();
        }
        self.window.close();
        let pw = lock(&self.pw);
        for capture in &self.captures {
            let _ = match capture {
                Some(id) => pw.stop_app_capture(*id),
                None => pw.stop_subtitle_mic(),
            };
        }
    }
}

/// Moteur d'une voie.
enum Engine {
    /// Tours découpés par Silero.
    Turns(GeminiTurns, mpsc::Receiver<SttEvent>),
    /// Découpage par Gemini (Silero absent).
    Gemini(GeminiStt, mpsc::Receiver<SttEvent>),
    Local(Box<LocalSubtitles>, &'static str),
    /// Traduction en direct (texte de la traduction).
    Translate(Box<Translation>),
}

impl Engine {
    fn name(&self) -> &'static str {
        match self {
            Engine::Turns(..) | Engine::Gemini(..) => "Gemini",
            Engine::Translate(_) => tr(
                "Gemini (traduction)",
                "Gemini (translation)",
                "Gemini（翻译）",
            ),
            Engine::Local(_, name) => name,
        }
    }
}

/// Durée → échantillons.
fn seconds(s: f64) -> usize {
    (s * RATE as f64) as usize
}

/// Silence à ajouter pour que le flux (`have` échantillons) rattrape
/// l'horloge de la session (`expected`), l'entrée étant muette depuis `quiet`.
fn silence_due(expected: f64, have: usize, quiet: Duration) -> usize {
    if quiet < GAP_GRACE {
        return 0;
    }
    let target = expected - CLOCK_SLACK * RATE as f64;
    if target <= have as f64 {
        return 0;
    }
    ((target - have as f64) as usize).min(MAX_FILL)
}

struct VoiceWorker {
    voice: Voice,
    lang: Lang,
    consumer: rtrb::Consumer<f32>,
    /// Sa piste dans la séance.
    writer: Writer,
    events: mpsc::Sender<SubtitleEvent>,
    notify: Arc<dyn Fn() + Send + Sync>,
    stop: Arc<AtomicBool>,
    levels: Levels,
    t0: Instant,
    /// Distinguer plusieurs voix (voie Interlocuteur, option).
    speakers: Option<SpeakerEngine>,
    speakers_gpu: bool,
    engine: SubtitleEngine,
    fallback: bool,
    model: String,
    translate: Option<Lang>,
    translate_model: String,
    key: Option<String>,
}

fn installed(model: AsrModel) -> Result<std::path::PathBuf, String> {
    model
        .local_dir()
        .ok_or_else(|| i18n::to_download(i18n::asr_model(model)))
}

/// Distinction des interlocuteurs ; les voix sont celles de la séance.
enum VoiceSplit {
    /// Une empreinte par phrase de Silero.
    Prints(VoicePrint),
    /// Voix suivies en continu, rattachées à celles de la séance par leur
    /// empreinte (`prints`, si TitaNet est là) ; retard signalé une seule
    /// fois.
    Tracked {
        diarizer: Diarizer,
        turns: Turns,
        bridge: Bridge,
        prints: Option<VoicePrint>,
        late: bool,
    },
}

impl VoiceSplit {
    /// Voix connues du moteur local, qui a commencé à l'échantillon `from` de
    /// la voie ; rien avec une empreinte par phrase.
    fn voices<T>(&self, from: usize, then: impl FnOnce(&Voices) -> T) -> Option<T> {
        let VoiceSplit::Tracked { turns, .. } = self else {
            return None;
        };
        Some(then(&Voices {
            heard: turns.heard().saturating_sub(from),
            cut: &|range| {
                turns
                    .cut(range.start + from..range.end + from)
                    .into_iter()
                    .map(|r| r.start - from..r.end - from)
                    .collect()
            },
        }))
    }
}

/// Parole attribuée (échantillons de la voie).
type Attributed = Vec<(Range<usize>, Assignment)>;

/// Son récent de la voie (`history`, dont le premier échantillon est
/// `start`) sur `range` ; ce qui n'y est plus manque.
fn recent(history: &VecDeque<f32>, start: usize, range: Range<usize>) -> Vec<f32> {
    let from = range.start.max(start) - start;
    let to = range.end.min(start + history.len()).saturating_sub(start);
    if to <= from {
        return Vec::new();
    }
    history.range(from..to).copied().collect()
}

/// Empreinte d'un son, si TitaNet est là.
fn print_of(prints: &Option<VoicePrint>, samples: &[f32]) -> Option<Vec<f32>> {
    prints.as_ref().and_then(|p| p.embed(samples))
}

/// Nouvelles du suivi des voix : parole attribuée, message, et panne.
fn heard(news: Vec<Heard>, turns: &mut Turns) -> (Attributed, Vec<String>, bool) {
    let (mut voices, mut notices, mut failed) = (Vec::new(), Vec::new(), false);
    for news in news {
        match news {
            Heard::Voices { spans, upto } => voices.extend(turns.update(&spans, upto)),
            Heard::Notice(message) => notices.push(message),
            Heard::Failed(e) => {
                notices.push(tr(
                    format!("suivi des voix arrêté ({e}) : interlocuteurs non distingués"),
                    format!("speaker tracking stopped ({e}): speakers not told apart"),
                    format!("说话人跟踪已停止（{e}）：不再区分说话人"),
                ));
                failed = true;
            }
        }
    }
    (voices, notices, failed)
}

fn subtitle_vad() -> Result<Vad, String> {
    let silero = installed(AsrModel::Silero)?.join(asr::SILERO.0);
    Vad::load(&silero, local::SUBTITLE_SILENCE, local::LIVE_MAX_SPEECH)
}

impl VoiceWorker {
    fn send(&self, event: SubtitleEvent) {
        let _ = self.events.send(event);
        (self.notify)();
    }

    fn gemini(&self) -> Result<Engine, String> {
        let key = self.key.clone().ok_or(i18n::no_gemini_key())?;
        if let Some(target) = &self.translate {
            return Translation::start(key, &self.translate_model, target)
                .map(|t| Engine::Translate(Box::new(t)));
        }
        let config = TranscribeConfig {
            model: self.model.clone(),
            languages: gemini_languages(&self.lang),
            smart: false,
        };
        let (tx, rx) = mpsc::channel();
        if installed(AsrModel::Silero).is_ok() {
            let turns = GeminiTurns::spawn(key, config, tx, self.notify.clone())
                .map_err(|e| e.to_string())?;
            return Ok(Engine::Turns(turns, rx));
        }
        self.send(SubtitleEvent::Notice {
            voice: self.voice,
            message: "détecteur Silero absent : Gemini découpe lui-même la parole \
                      (moins fiable quand on parle sans pause)"
                .into(),
        });
        let stt = GeminiStt::spawn(key, config, Mode::Subtitles, tx, self.notify.clone())
            .map_err(|e| e.to_string())?;
        Ok(Engine::Gemini(stt, rx))
    }

    fn nemotron(&self) -> Result<Engine, String> {
        let lang = language(LocalAsr::Nemotron, &self.lang)?;
        let nemotron = Nemotron::load(&installed(AsrModel::Nemotron)?, NEMOTRON_THREADS)?;
        let models = SubtitleModels::Nemotron(nemotron);
        Ok(Engine::Local(
            Box::new(LocalSubtitles::new(models, subtitle_vad()?, &lang)),
            "Nemotron",
        ))
    }

    /// Cohere Nano en direct, réécrit par Cohere.
    fn cohere(&self) -> Result<Engine, String> {
        let lang = language(LocalAsr::Cohere, &self.lang)?;
        let nano = installed(AsrModel::CohereNano)?.join(asr::COHERE_NANO.0);
        let last = installed(AsrModel::Cohere)?.join(asr::COHERE.0);
        let vad = subtitle_vad()?;
        let spawn = |file, threads| CohereWorker::spawn(file, threads).map_err(|e| e.to_string());
        let models = SubtitleModels::Cohere {
            nano: spawn(nano, asr::NANO_THREADS)?,
            last: spawn(last, asr::cohere_threads())?,
        };
        Ok(Engine::Local(
            Box::new(LocalSubtitles::new(models, vad, &lang)),
            "Cohere",
        ))
    }

    /// Relais de Gemini : Cohere si ses modèles sont installés et la langue
    /// connue de lui (2 mots faux sur 428, contre 49 pour Nemotron), sinon
    /// Nemotron.
    fn relay(&self) -> Result<Engine, String> {
        self.cohere().or_else(|cohere| {
            self.nemotron()
                .map_err(|nemotron| format!("{cohere}{}{nemotron}", i18n::then()))
        })
    }

    /// Distinction des interlocuteurs ; pour les empreintes, Silero découpe
    /// les phrases.
    fn voice_split(&self, engine: SpeakerEngine) -> Result<VoiceSplit, String> {
        match engine {
            SpeakerEngine::Light => {
                installed(AsrModel::Silero)?;
                let prints = VoicePrint::load(&installed(AsrModel::Speakers)?)?;
                Ok(VoiceSplit::Prints(prints))
            }
            SpeakerEngine::Precise => {
                let file = installed(AsrModel::Diarizer)?.join(asr::DIARIZER.0);
                let diarizer =
                    Diarizer::spawn(file, self.speakers_gpu).map_err(|e| e.to_string())?;
                // Sans TitaNet, les voix d'une relance sont nouvelles.
                let prints = installed(AsrModel::Speakers).ok().and_then(|dir| {
                    VoicePrint::load(&dir)
                        .map_err(|e| {
                            self.notice(tr(
                                format!("{e} : voix pas reconnues d'un démarrage à l'autre"),
                                format!("{e}: voices not recognized from one start to the next"),
                                format!("{e}：重新开始后无法认出之前的声音"),
                            ))
                        })
                        .ok()
                });
                Ok(VoiceSplit::Tracked {
                    diarizer,
                    turns: Turns::default(),
                    bridge: Bridge::new(prints.is_some()),
                    prints,
                    late: false,
                })
            }
        }
    }

    fn notice(&self, message: String) {
        self.send(SubtitleEvent::Notice {
            voice: self.voice,
            message,
        });
    }

    /// Traduction sur cette machine (moteur local) ; rien si la voie parle
    /// déjà la langue d'arrivée, ou si elle est impossible (dit).
    fn local_translator(&self, target: &Lang) -> Option<LocalTranslator> {
        if !self.lang.is_auto() && self.lang.primary() == target.primary() {
            return None;
        }
        let started =
            local_translation::missing(target).map_or_else(|| LocalTranslator::start(target), Err);
        match started {
            Ok(translator) => {
                self.notice("traduction locale : chargement de Hy-MT3…".into());
                Some(translator)
            }
            Err(why) => {
                self.notice(tr(
                    format!("{why} : sous-titres sans traduction"),
                    format!("{why}: subtitles without translation"),
                    format!("{why}：字幕不翻译"),
                ));
                None
            }
        }
    }

    /// Le relais local ne traduit pas : précisé dans ses messages.
    fn untranslated(&self) -> &'static str {
        match &self.translate {
            Some(target) if local_translation::missing(target).is_some() => {
                tr(", sans traduction", ", without translation", "，不翻译")
            }
            Some(_) => tr(
                ", traduit sur cette machine (Hy-MT3)",
                ", translated on this computer (Hy-MT3)",
                "，在本机翻译（Hy-MT3）",
            ),
            None => "",
        }
    }

    /// Moteur choisi, sinon le relais local.
    fn first_engine(&self) -> Result<Engine, String> {
        let primary = match self.engine {
            SubtitleEngine::Gemini => self.gemini(),
            SubtitleEngine::Nemotron => self.nemotron(),
            SubtitleEngine::Cohere => self.cohere(),
        };
        match primary {
            Err(e) if self.engine == SubtitleEngine::Gemini && self.fallback => {
                let engine = self.relay().map_err(|l| format!("{e} ; relais : {l}"))?;
                self.send(SubtitleEvent::Notice {
                    voice: self.voice,
                    message: {
                        let (name, rest) = (engine.name(), self.untranslated());
                        tr(
                            format!("Gemini indisponible ({e}) : {name} prend le relais{rest}"),
                            format!("Gemini unavailable ({e}): {name} takes over{rest}"),
                            format!("Gemini 不可用（{e}）：由 {name} 接替{rest}"),
                        )
                    },
                });
                Ok(engine)
            }
            other => other,
        }
    }

    fn run(mut self) {
        let mut engine = match self.first_engine() {
            Ok(engine) => engine,
            Err(message) => {
                self.send(SubtitleEvent::Failed {
                    voice: self.voice,
                    message,
                });
                return;
            }
        };
        self.send(SubtitleEvent::Ready {
            voice: self.voice,
            engine: engine.name(),
        });
        let mut translator = match (&engine, &self.translate) {
            (Engine::Local(..), Some(target)) => self.local_translator(target),
            _ => None,
        };
        let mut split = self.speakers.and_then(|kind| {
            self.voice_split(kind)
                .map_err(|e| {
                    self.notice(tr(
                        format!("{e} : interlocuteurs non distingués"),
                        format!("{e}: speakers not told apart"),
                        format!("{e}：不再区分说话人"),
                    ))
                })
                .ok()
        });
        if let Engine::Local(pipeline, _) = &mut engine {
            pipeline.set_by_voice(matches!(split, Some(VoiceSplit::Tracked { .. })));
        }
        let (silence, post_roll) = if split.is_some() {
            (SPEAKER_SILENCE, SPEAKER_POST_ROLL)
        } else {
            (SPEECH_SILENCE, TURN_POST_ROLL)
        };
        let mut speech = installed(AsrModel::Silero)
            .and_then(|dir| Vad::load(&dir.join(asr::SILERO.0), silence, SPEECH_MAX))
            .ok();
        // Son récent de la voie (empreintes) et numéro de son début.
        let mut history: VecDeque<f32> = VecDeque::new();
        let mut history_start = 0usize;
        let mut last_input = Instant::now();
        let mut pending: Vec<f32> = Vec::with_capacity(RATE);
        let mut origin: Option<f64> = None;
        // Échantillons donnés à la voie, et au moteur actuel depuis son début.
        let mut fed = 0usize;
        let mut engine_from = 0usize;
        let mut id_base = 0u64;
        let mut next_id = 0u64;
        // Fin du dernier tour envoyé à Gemini (le suivant ne commence pas avant).
        let mut turn_end = 0usize;
        while !self.stop.load(Ordering::Relaxed) {
            std::thread::sleep(TICK);
            let now = Instant::now();
            let available = self.consumer.slots();
            let mut peak = 0.0f32;
            if available > 0 {
                if let Ok(chunk) = self.consumer.read_chunk(available) {
                    let from = pending.len();
                    pending.extend(chunk);
                    peak = pending[from..].iter().fold(0.0, |m, s| m.max(s.abs()));
                }
                last_input = now;
            }
            self.levels[level_slot(self.voice)].store(peak.to_bits(), Ordering::Relaxed);
            let session = self.t0.elapsed().as_secs_f64();
            let origin = match origin {
                Some(origin) => {
                    let expected = (session - origin) * RATE as f64;
                    let due = silence_due(expected, fed + pending.len(), now - last_input);
                    pending.extend(std::iter::repeat_n(0.0, due));
                    origin
                }
                // Début du flux : premier son reçu (ou entrée muette au départ).
                None if !pending.is_empty() || now - last_input >= GAP_GRACE => {
                    let at = (session - pending.len() as f64 / RATE as f64).max(0.0);
                    self.writer.lock().set_origin(self.voice, at);
                    origin = Some(at);
                    at
                }
                None => continue,
            };
            let mut out = Vec::new();
            // Prises de parole : (début ?, échantillon du flux de la voie).
            let mut marks: Vec<(bool, usize)> = Vec::new();
            // Phrases terminées, pour leur empreinte de voix.
            let mut phrases: Vec<Range<usize>> = Vec::new();
            let blocks = pending.len() / BLOCK;
            for block in pending.chunks(BLOCK).take(blocks) {
                let first = marks.len();
                if let Some(split) = &split {
                    history.extend(block);
                    if let VoiceSplit::Tracked { diarizer, .. } = split {
                        diarizer.audio(block);
                    }
                }
                if let Some(vad) = speech.as_mut() {
                    vad.accept(block, |_, events| {
                        for event in events {
                            marks.push(match event {
                                VadEvent::Started(at) => {
                                    (true, at.saturating_sub(seconds(SPEECH_DETECT_LAG)))
                                }
                                VadEvent::Segment(r) => {
                                    phrases.push(r.clone());
                                    (false, r.end)
                                }
                            });
                        }
                    });
                }
                match &mut engine {
                    Engine::Turns(turns, _) => {
                        turns.audio(block);
                        for &(started, at) in &marks[first..] {
                            if started {
                                let from = at.saturating_sub(seconds(TURN_PRE_ROLL)).max(turn_end);
                                turns.start(from);
                            } else {
                                turn_end = at + seconds(post_roll);
                                turns.end(turn_end);
                            }
                        }
                    }
                    Engine::Gemini(stt, _) => stt.audio(block),
                    Engine::Local(pipeline, _) => out.extend(pipeline.push(block)),
                    Engine::Translate(translation) => {
                        translation.audio(block);
                        for &(started, at) in &marks[first..] {
                            translation.speech(started, at as f64 / RATE as f64);
                        }
                    }
                }
                fed += BLOCK;
            }
            pending.drain(..blocks * BLOCK);
            // Empreintes, calculées hors de la séance (≈ 15 ms par phrase) :
            // celles des phrases terminées, ou celles du suivi des voix.
            let mut printed: Vec<(Range<usize>, Vec<f32>)> = Vec::new();
            let mut lost = false;
            if let Some(VoiceSplit::Tracked {
                diarizer,
                turns,
                bridge,
                prints,
                late,
            }) = &mut split
            {
                let (new, notices, failed) = heard(diarizer.poll(), turns);
                bridge.listen(
                    &new,
                    turns.heard(),
                    |r| recent(&history, history_start, r),
                    |s| print_of(prints, s),
                );
                for message in notices {
                    self.notice(message);
                }
                lost = failed;
                if !*late && fed >= turns.heard() + seconds(VOICES_TOO_LATE) {
                    *late = true;
                    self.notice(
                        "suivi des voix en retard sur la parole : cet ordinateur n'y suffit \
                         pas, choisir la distinction légère ou la carte graphique"
                            .into(),
                    );
                }
            }
            // Suivi des voix arrêté : ce qu'il a entendu est rattaché, puis
            // appris, avant qu'il s'en aille.
            let mut retired = None;
            if lost {
                if let Some(VoiceSplit::Tracked {
                    mut bridge, prints, ..
                }) = split.take()
                {
                    bridge.end(
                        |r| recent(&history, history_start, r),
                        |s| print_of(&prints, s),
                    );
                    retired = Some(bridge);
                }
                if let Engine::Local(pipeline, _) = &mut engine {
                    out.extend(pipeline.set_by_voice(false));
                }
            }
            if let (Some(split), Engine::Local(pipeline, _)) = (&split, &mut engine) {
                out.extend(
                    split
                        .voices(engine_from, |v| pipeline.cut(v))
                        .unwrap_or_default(),
                );
            }
            if let Some(VoiceSplit::Prints(prints)) = &split {
                for r in phrases {
                    let samples = recent(&history, history_start, r.clone());
                    if let Some(e) = prints.embed(&samples) {
                        printed.push((r, e));
                    }
                }
            }
            let keep = seconds(f64::from(VOICE_HISTORY));
            if history.len() > keep {
                let extra = history.len() - keep;
                history.drain(..extra);
                history_start += extra;
            }
            match &mut engine {
                Engine::Turns(_, rx) | Engine::Gemini(_, rx) => out.extend(rx.try_iter()),
                Engine::Translate(translation) => {
                    out.extend(translation.poll(fed as f64 / RATE as f64));
                }
                Engine::Local(..) => {}
            }
            if let Some(translator) = &translator {
                translator.feed(std::mem::take(&mut out));
                out = translator.poll();
            }
            let marks: Vec<(bool, f64)> = marks
                .into_iter()
                .map(|(started, at)| (started, origin + at as f64 / RATE as f64))
                .collect();
            let mut changed = !marks.is_empty();
            let mut failed = None;
            {
                let mut transcript = self.writer.lock();
                for (started, at) in marks {
                    transcript.speech(self.voice, started, at);
                }
                let known = transcript.voices_mut(self.voice);
                let mut voices = match &mut split {
                    Some(VoiceSplit::Tracked { bridge, .. }) => bridge.settle(known),
                    Some(VoiceSplit::Prints(_)) => assign(known, printed),
                    None => Settled::default(),
                };
                if let Some(mut bridge) = retired {
                    voices.extend(bridge.settle(known));
                    bridge.learn(known);
                }
                changed |= !voices.spans.is_empty() || !voices.same.is_empty();
                attribute(&mut transcript, self.voice, voices, origin);
                let at = self.t0.elapsed().as_secs_f64();
                for event in out {
                    match shift(event, id_base, (engine_from as f64) / RATE as f64) {
                        SttEvent::Failed(e) => failed = Some(e),
                        SttEvent::Notice(message) => {
                            let _ = self.events.send(SubtitleEvent::Notice {
                                voice: self.voice,
                                message,
                            });
                        }
                        event => {
                            if let SttEvent::Partial { id, .. } | SttEvent::Final { id, .. } =
                                &event
                            {
                                next_id = next_id.max(id + 1);
                            }
                            transcript.apply(self.voice, &event, at);
                            changed = true;
                        }
                    }
                }
            }
            if changed {
                (self.notify)();
            }
            if let Some(error) = failed {
                // Gemini arrêté : relais local, segments numérotés à la suite.
                let relay = (matches!(
                    engine,
                    Engine::Turns(..) | Engine::Gemini(..) | Engine::Translate(_)
                ) && self.fallback)
                    .then(|| self.relay());
                match relay {
                    Some(Ok(local)) => {
                        engine = local;
                        if let Engine::Local(pipeline, _) = &mut engine {
                            pipeline
                                .set_by_voice(matches!(split, Some(VoiceSplit::Tracked { .. })));
                        }
                        engine_from = fed;
                        id_base = next_id;
                        self.send(SubtitleEvent::Notice {
                            voice: self.voice,
                            message: {
                                let (name, rest) = (engine.name(), self.untranslated());
                                tr(
                                    format!(
                                        "Gemini arrêté ({error}) : {name} prend le relais{rest}"
                                    ),
                                    format!("Gemini stopped ({error}): {name} takes over{rest}"),
                                    format!("Gemini 已停止（{error}）：由 {name} 接替{rest}"),
                                )
                            },
                        });
                        if translator.is_none()
                            && let Some(target) = self.translate.clone()
                        {
                            translator = self.local_translator(&target);
                        }
                    }
                    Some(Err(relay_error)) => {
                        self.send(SubtitleEvent::Failed {
                            voice: self.voice,
                            message: tr(
                                format!("{error} ; relais : {relay_error}"),
                                format!("{error}; backup: {relay_error}"),
                                format!("{error}；备用：{relay_error}"),
                            ),
                        });
                        return;
                    }
                    None => {
                        self.send(SubtitleEvent::Failed {
                            voice: self.voice,
                            message: error,
                        });
                        return;
                    }
                }
            }
        }
        // Arrêt : dernières voix entendues, rattachées puis apprises par la
        // séance ; derniers segments du moteur local, phrase traduite en cours.
        let mut bridge = None;
        if let Some(VoiceSplit::Tracked {
            diarizer,
            turns,
            bridge: tracked,
            prints,
            ..
        }) = &mut split
        {
            let new = heard(diarizer.finish(VOICES_FINISH), turns).0;
            let audio = |r| recent(&history, history_start, r);
            tracked.listen(&new, turns.heard(), audio, |s| print_of(prints, s));
            tracked.end(audio, |s| print_of(prints, s));
            bridge = Some(std::mem::take(tracked));
        }
        if let (Some(origin), Some(mut bridge)) = (origin, bridge) {
            let mut transcript = self.writer.lock();
            let voices = bridge.settle(transcript.voices_mut(self.voice));
            attribute(&mut transcript, self.voice, voices, origin);
            bridge.learn(transcript.voices_mut(self.voice));
        }
        let last = match &mut engine {
            Engine::Local(pipeline, _) => {
                match split
                    .as_ref()
                    .filter(|s| matches!(s, VoiceSplit::Tracked { .. }))
                {
                    Some(split) => split
                        .voices(engine_from, |v| pipeline.finish(Some(v)))
                        .unwrap_or_default(),
                    None => pipeline.finish(None),
                }
            }
            Engine::Translate(translation) => translation.finish(),
            Engine::Turns(..) | Engine::Gemini(..) => Vec::new(),
        };
        let last = match translator.take() {
            Some(translator) => {
                translator.feed(last);
                translator
                    .finish(TRANSLATION_FINISH)
                    .into_iter()
                    .filter(|e| {
                        matches!(
                            e,
                            SttEvent::Partial { .. }
                                | SttEvent::Final { .. }
                                | SttEvent::Original { .. }
                        )
                    })
                    .collect()
            }
            None => last,
        };
        if !last.is_empty() {
            let at = self.t0.elapsed().as_secs_f64();
            let mut transcript = self.writer.lock();
            for event in last {
                let event = shift(event, id_base, (engine_from as f64) / RATE as f64);
                transcript.apply(self.voice, &event, at);
            }
        }
    }
}

/// Voix de la parole (échantillons de la voie, dont le flux commence à
/// `origin`).
/// Voix de la séance (`known`) de chaque phrase et son empreinte.
fn assign(known: &mut Clusters, printed: Vec<(Range<usize>, Vec<f32>)>) -> Settled {
    let spans = printed
        .into_iter()
        .map(|(r, e)| {
            let at = known.assign(&e, r.len() as f64 / RATE as f64);
            (r, at)
        })
        .collect();
    Settled {
        spans,
        same: Vec::new(),
    }
}

fn attribute(transcript: &mut Transcript, voice: Voice, voices: Settled, origin: f64) {
    let clock = |at: usize| origin + at as f64 / RATE as f64;
    for (r, at) in voices.spans {
        transcript.speaker_span(voice, clock(r.start), clock(r.end), at.cluster);
        if at.confirmed_now {
            transcript.confirm_speaker(voice, at.cluster);
        }
    }
    for (from, into) in voices.same {
        transcript.same_speaker(voice, from, into);
    }
}

/// Identifiants et bornes d'un moteur ramenés à ceux de la voie.
fn shift(event: SttEvent, id_base: u64, offset: f64) -> SttEvent {
    match event {
        SttEvent::Partial { id, text } => SttEvent::Partial {
            id: id + id_base,
            text,
        },
        SttEvent::Final {
            id,
            text,
            start,
            end,
            provisional,
        } => SttEvent::Final {
            id: id + id_base,
            text,
            start: start.map(|s| s + offset),
            end: end.map(|e| e + offset),
            provisional,
        },
        SttEvent::Original { id, text } => SttEvent::Original {
            id: id + id_base,
            text,
        },
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_segments_follow_the_previous_engine() {
        let event = SttEvent::Final {
            id: 0,
            text: "relais".into(),
            start: Some(1.0),
            end: Some(2.0),
            provisional: true,
        };
        assert_eq!(
            shift(event, 7, 30.0),
            SttEvent::Final {
                id: 7,
                text: "relais".into(),
                start: Some(31.0),
                end: Some(32.0),
                provisional: true,
            }
        );
        assert_eq!(
            shift(
                SttEvent::Partial {
                    id: 1,
                    text: "x".into()
                },
                7,
                30.0
            ),
            SttEvent::Partial {
                id: 8,
                text: "x".into()
            }
        );
    }

    #[test]
    fn a_quiet_input_is_padded_up_to_the_session_clock() {
        let quiet = Duration::from_millis(500);
        // Flux à l'heure (latence de capture comprise) : rien.
        assert_eq!(silence_due(16_000.0, 15_000, quiet), 0);
        // Application en pause depuis 2 s : le flux rattrape l'horloge.
        assert_eq!(silence_due(48_000.0, 16_000, quiet), 30_400);
        // Entrée qui vient de se taire : on attend encore.
        assert_eq!(silence_due(48_000.0, 16_000, Duration::from_millis(100)), 0);
        // Gel de plusieurs secondes : 2 s au plus d'un coup.
        assert_eq!(silence_due(16_000.0 * 60.0, 0, quiet), MAX_FILL);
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
