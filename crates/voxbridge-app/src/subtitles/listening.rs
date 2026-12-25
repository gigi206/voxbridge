//! Écoute d'un son (une application ou un micro) : sa capture, l'horloge de
//! la séance, le moteur qui le reconnaît, et ses abonnés — la voie de la
//! Conversation qui écrit sa piste ([`Lane`]), la voix du casque qui reçoit
//! les phrases ([`Tap`]).
//!
//! - Un son qui se tarit (application en pause) est complété par du silence
//!   jusqu'à l'heure de la séance : les bornes des segments restent sur son
//!   horloge, même après des pauses, et Gemini ne ferme pas sa connexion
//!   (60 s sans audio).
//! - Quand Gemini échoue, Cohere ou Nemotron prend le relais (installé), avec
//!   des identifiants de segments décalés pour ne rien écraser.
//! - Les abonnés reçoivent ce que le moteur reconnaît, ramené à l'écoute
//!   (identifiants et bornes) ; chacun traduit pour lui.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use voxbridge_audio_pw::{AppCaptureStats, CaptureStats};
use voxbridge_core::config::{Lang, LocalAsr, SubtitleEngine};
use voxbridge_core::stt::{STT_RATE, SttEvent};
use voxbridge_core::sync::LockExt as _;
use voxbridge_gemini::stt::{GeminiStt, Mode, TranscribeConfig};
use voxbridge_gemini::turns::GeminiTurns;
use voxbridge_sherpa::asr::{self, AsrModel, CohereWorker, Nemotron, Vad};
use voxbridge_sherpa::stt::{self as local, LocalSubtitles, PhraseLimits, SubtitleModels};

use super::Source;
use super::lane::Lane;
use super::local_translation;
use super::translated::Translation;
use crate::flows::{SharedPw, lock};
use crate::i18n::{self, tr};
use crate::listen_setup::{gemini_languages, installed, language};

pub(super) const RATE: usize = STT_RATE as usize;
/// Bloc donné aux moteurs : 100 ms.
const BLOCK: usize = RATE / 10;
/// Ring de la capture : de quoi couvrir le chargement d'un moteur local.
const RING: usize = RATE * 16;
pub(crate) const TICK: Duration = Duration::from_millis(50);
/// Entrée muette depuis ce délai : complétée par du silence.
const GAP_GRACE: Duration = Duration::from_millis(300);
/// Retard toléré du flux sur l'horloge de la séance (latence de la capture).
const CLOCK_SLACK: f64 = 0.1;
/// Silence ajouté au plus en une fois (processus gelé : retard abandonné).
const MAX_FILL: usize = RATE * 2;
/// Son ajouté avant le début détecté d'un tour envoyé à Gemini (en plus du
/// délai de détection) : mots entiers.
const TURN_PRE_ROLL: f64 = 0.75;
/// Attente des derniers textes de Gemini à l'arrêt (le moteur en prend 3).
const ENGINE_FINISH: Duration = Duration::from_secs(4);
const NEMOTRON_THREADS: i32 = 4;

/// Appelé quand du nouveau arrive (l'interface se redessine).
pub(super) type Notify = Arc<dyn Fn() + Send + Sync>;

/// Durée → échantillons.
pub(super) fn seconds(s: f64) -> usize {
    (s * RATE as f64) as usize
}

/// Silence à ajouter pour que le flux (`have` échantillons) rattrape
/// l'horloge de la séance (`expected`), l'entrée étant muette depuis `quiet`.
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

/// Son que la capture a jeté faute de place depuis `seen` : il laisse un trou
/// de cette durée après ce qui a été gardé.
fn lost_since(seen: &mut u64, overflow: u64) -> usize {
    let lost = overflow.saturating_sub(*seen);
    *seen = overflow;
    lost as usize
}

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

    fn nemotron(&self) -> Result<Engine, String> {
        let lang = language(LocalAsr::Nemotron, &self.lang)?;
        let nemotron = Nemotron::load(&installed(AsrModel::Nemotron)?, NEMOTRON_THREADS)?;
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
    fn relay(&self) -> Result<Engine, String> {
        self.cohere().or_else(|cohere| {
            self.nemotron()
                .map_err(|nemotron| format!("{cohere}{}{nemotron}", i18n::then()))
        })
    }

    /// Le relais local ne traduit pas : précisé dans ses messages.
    fn untranslated(&self) -> &'static str {
        match &self.translate {
            Some(target) if local_translation::missing(target).is_some() => {
                tr!("subtitles_listening.without_translation")
            }
            Some(_) => tr!("subtitles_listening.translated_on_this_computer_hy_mt3"),
            None => "",
        }
    }

    /// Moteur choisi, sinon le relais local, et pourquoi.
    fn first_engine(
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
    fn next(&self, engine: Option<LocalAsr>) -> Option<Relay> {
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
enum Relay {
    /// Cohere s'il le peut, sinon Nemotron ([`Hearing::relay`]).
    Best,
    /// Cohere était déjà le relais.
    Nemotron,
}

/// Pourquoi un moteur doit être remplacé.
enum Trouble {
    Stopped(String),
    /// Google accepte les connexions et ne répond plus.
    Silent,
}

fn subtitle_vad() -> Result<Vad, String> {
    let silero = installed(AsrModel::Silero)?.join(asr::SILERO.0);
    Vad::load(&silero, local::SUBTITLE_SILENCE, local::LIVE_MAX_SPEECH)
}

/// Moteur d'une écoute.
enum Engine {
    /// Tours découpés par Silero.
    Turns(GeminiTurns, mpsc::Receiver<SttEvent>),
    /// Découpage par Gemini (Silero absent).
    Gemini(GeminiStt, mpsc::Receiver<SttEvent>),
    Local(Box<LocalSubtitles>, LocalAsr),
    /// Traduction en direct (texte de la traduction).
    Translate(Box<Translation>),
}

impl Engine {
    fn name(&self) -> &'static str {
        match self {
            Engine::Turns(..) | Engine::Gemini(..) => "Gemini",
            Engine::Translate(_) => tr!("subtitles_listening.gemini_translation"),
            Engine::Local(_, asr) => asr.name(),
        }
    }

    /// Modèle de cet ordinateur qui écoute, s'il y en a un.
    fn local_kind(&self) -> Option<LocalAsr> {
        match self {
            Engine::Local(_, asr) => Some(*asr),
            _ => None,
        }
    }

    /// Gemini accepte les connexions et ne répond plus.
    fn mute(&self) -> bool {
        match self {
            Engine::Turns(turns, _) => turns.mute(),
            Engine::Translate(translation) => translation.mute(),
            Engine::Gemini(..) | Engine::Local(..) => false,
        }
    }

    fn local(&mut self) -> Option<&mut LocalSubtitles> {
        match self {
            Engine::Local(pipeline, _) => Some(pipeline),
            _ => None,
        }
    }
}

/// Phrase reconnue, pour une voix abonnée.
#[derive(Debug, Clone)]
pub struct Recognized {
    pub event: SttEvent,
    /// Le flux écrit cette phrase dans la séance (sinon, la Conversation).
    pub write: bool,
}

/// Ce que reçoit une voix abonnée.
#[derive(Debug)]
pub enum TapEvent {
    /// Moteur prêt.
    Ready,
    /// Texte reconnu (non traduit), messages compris ; bornes sur l'horloge
    /// de la séance.
    Heard(Vec<Recognized>),
    /// L'écoute s'est arrêtée sur une erreur.
    Failed(String),
}

/// Voix du casque abonnée à une écoute.
pub struct Tap(mpsc::Sender<TapEvent>);

impl Tap {
    pub fn new(events: mpsc::Sender<TapEvent>) -> Self {
        Self(events)
    }

    fn send(&self, event: TapEvent) {
        let _ = self.0.send(event);
    }

    /// Texte de l'écoute (bornes comptées depuis `origin` sur l'horloge de la
    /// séance).
    fn heard(&self, heard: &[Recognized], origin: f64) {
        if !heard.is_empty() {
            let heard = heard.iter().map(|r| Recognized {
                event: shift(r.event.clone(), 0, origin),
                write: r.write,
            });
            self.send(TapEvent::Heard(heard.collect()));
        }
    }
}

/// Ce qui s'abonne à une écoute : ce qu'il veut entendre, et lui.
pub(crate) struct Subscriber {
    pub hearing: Hearing,
    pub kind: Kind,
}

pub(crate) enum Kind {
    /// Voie de la Conversation (une au plus par écoute : un son par voie).
    Lane(Box<Lane>),
    Tap(Tap),
}

/// Abonné d'une écoute.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Who {
    Lane,
    Tap(u64),
}

/// Numéros des voix abonnées.
static TAPS: AtomicU64 = AtomicU64::new(0);

/// Départ demandé : `last`, plus personne après lui (l'écoute finit) ; la
/// réponse dit quand c'est fait.
struct Leave {
    who: Who,
    last: bool,
    left: mpsc::Sender<Left>,
}

/// Départ fait.
enum Left {
    /// La voie, à fermer hors de l'écoute (dernières voix, traductions en
    /// cours) avec ses dernières phrases ; début du flux de l'écoute sur
    /// l'horloge de la séance.
    Lane(Box<Lane>, Option<f64>, Vec<SttEvent>),
    Done,
}

/// Écoutes de la séance : celles que plusieurs pages peuvent partager, et
/// les sons dont la Conversation écrit le texte en ce moment.
#[derive(Clone, Default)]
pub struct Listenings(Arc<Mutex<Registry>>);

#[derive(Default)]
struct Registry {
    next: u64,
    open: Vec<Open>,
    /// Son → voies de la Conversation qui en écrivent le texte.
    conversation: HashMap<String, usize>,
}

/// Écoute partageable en cours.
struct Open {
    id: u64,
    running: Weak<Running>,
    /// Abonnés qui ne sont pas partis.
    subscribers: usize,
    /// Une voie de la Conversation l'écoute (une au plus : une voie, un son).
    lane: bool,
}

impl Listenings {
    fn lock(&self) -> MutexGuard<'_, Registry> {
        self.0.locked()
    }

    /// La Conversation écrit-elle le texte de `sound` ?
    fn conversation_hears(&self, sound: &str) -> bool {
        self.lock().conversation.contains_key(sound)
    }

    /// Une voie de la Conversation commence (`true`) ou cesse d'écrire le
    /// texte de `sound`.
    fn conversation_writes(&self, sound: &str, writes: bool) {
        let mut registry = self.lock();
        let count = registry.conversation.entry(sound.to_owned()).or_default();
        if writes {
            *count += 1;
        } else {
            *count = count.saturating_sub(1);
            if *count == 0 {
                registry.conversation.remove(sound);
            }
        }
    }

    /// Un abonné de l'écoute `id` part : vrai s'il était le dernier (elle
    /// est alors retirée, personne ne la rejoint plus).
    fn leave(&self, id: u64) -> bool {
        let mut registry = self.lock();
        let Some(at) = registry.open.iter().position(|o| o.id == id) else {
            return true;
        };
        let open = &mut registry.open[at];
        open.subscribers -= 1;
        let last = open.subscribers == 0;
        if last {
            registry.open.remove(at);
        }
        last
    }

    /// L'écoute `id` s'est arrêtée seule (erreur) : personne ne la rejoint.
    fn closed(&self, id: u64) {
        self.lock().open.retain(|o| o.id != id);
    }

    /// La voie de l'écoute `id` l'a quittée : une autre peut la rejoindre.
    fn lane_left(&self, id: u64) {
        if let Some(open) = self.lock().open.iter_mut().find(|o| o.id == id) {
            open.lane = false;
        }
    }
}

/// Écoute que d'autres pages peuvent rejoindre : le son d'une appli, avec
/// Nemotron (la langue et la coupe des phrases s'accordent en marche, essai
/// `spike_bascule`) ; Gemini, Cohere et le micro écoutent pour un seul.
fn shareable(hearing: &Hearing) -> bool {
    hearing.engine == SubtitleEngine::Nemotron && matches!(hearing.source, Source::App(_))
}

/// Langue et coupe des phrases d'une écoute pour ses abonnés : leur langue
/// commune, sinon « automatique » (l'un la demande, ou ils n'entendent pas
/// la même) ; les phrases les plus courtes demandées (une voix les lit à
/// mesure). Rien sans abonné.
fn settings(wants: &[(Who, Lang, PhraseLimits)]) -> Option<(Lang, PhraseLimits)> {
    let (_, first, _) = wants.first()?;
    let common = wants
        .iter()
        .all(|(_, lang, _)| !lang.is_auto() && lang.primary() == first.primary());
    let lang = if common {
        first.clone()
    } else {
        Lang::new(Lang::AUTO)
    };
    let limits = wants.iter().map(|w| w.2).min_by_key(|l| l.long)?;
    Some((lang, limits))
}

/// Écoute en cours, tenue par ses abonnements : le dernier parti, son fil
/// finit et la capture est rendue.
struct Running {
    /// Numéro dans le registre (écoute partageable).
    id: Option<u64>,
    source: Source,
    engine: SubtitleEngine,
    pw: SharedPw,
    stop: Arc<AtomicBool>,
    joins: mpsc::Sender<(Who, Subscriber)>,
    leaves: mpsc::Sender<Leave>,
    join: Option<JoinHandle<()>>,
    /// Capture d'une appli : son numéro et ses compteurs ; aucune : le micro.
    capture: Option<(u32, Arc<AppCaptureStats>)>,
    /// Son entendu ([`Source::key`]).
    sound: String,
}

impl Running {
    /// Capture le son de `subscriber` et l'écoute dans un fil (le moteur s'y
    /// charge) ; `registry` : registre de la séance, où elle porte le numéro
    /// `id` si elle est partageable.
    fn start(
        pw: SharedPw,
        t0: Instant,
        (who, subscriber): (Who, Subscriber),
        registry: Option<Listenings>,
        id: Option<u64>,
    ) -> Result<Self, String> {
        let hearing = subscriber.hearing.clone();
        let (producer, input) = rtrb::RingBuffer::new(RING);
        let (capture, captured, sound) = match &hearing.source {
            Source::App(app) => {
                let capture = lock(&pw)
                    .start_app_capture(app, STT_RATE, producer)
                    .map_err(|e| e.to_string())?;
                let captured = capture.stats.capture.clone();
                let capture = Some((capture.id, capture.stats));
                (capture, captured, hearing.source.key(None))
            }
            Source::Mic(mic) => {
                let target = match mic {
                    Some(mic) => mic.clone(),
                    None => lock(&pw)
                        .default_source()
                        .map_err(|e| e.to_string())?
                        .ok_or(i18n::no_mic())?,
                };
                let captured = lock(&pw)
                    .start_subtitle_mic(&target, STT_RATE, producer)
                    .map_err(|e| e.to_string())?;
                (None, captured, hearing.source.key(Some(&target)))
            }
        };
        // Toujours connu ici : l'appli, ou le micro trouvé.
        let sound = sound.unwrap_or_default();
        let (joins, joining) = mpsc::channel();
        let (leaves, leaving) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        // Tenue dès maintenant : une erreur rend la capture.
        let mut running = Self {
            id,
            source: hearing.source.clone(),
            engine: hearing.engine,
            pw,
            stop: stop.clone(),
            joins,
            leaves,
            join: None,
            capture,
            sound: sound.clone(),
        };
        let name = match &subscriber.kind {
            Kind::Lane(lane) => format!("ecoute-{}", lane.voice().label()),
            Kind::Tap(_) => "ecoute-voix".to_owned(),
        };
        let mut core = Core {
            lang: hearing.lang.clone(),
            hearing,
            input,
            captured,
            t0,
            stop,
            joins: joining,
            leaves: leaving,
            registry,
            id,
            sound,
            lane: None,
            taps: Vec::new(),
            wants: Vec::new(),
            engine_from: 0,
            id_base: 0,
            next_id: 0,
            owners: Owners::default(),
            writing: false,
            conversation: false,
            relay_failed: false,
        };
        core.add(who, subscriber);
        running.join = Some(
            std::thread::Builder::new()
                .name(name)
                .spawn(move || core.run())
                .map_err(|e| e.to_string())?,
        );
        Ok(running)
    }

    /// Peut servir à `hearing` : le même son d'une appli, avec Nemotron.
    fn serves(&self, hearing: &Hearing) -> bool {
        shareable(hearing) && self.source == hearing.source && self.engine == hearing.engine
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
        let pw = lock(&self.pw);
        let _ = match &self.capture {
            Some((id, _)) => pw.stop_app_capture(*id),
            None => pw.stop_subtitle_mic(),
        };
    }
}

/// Abonnement à une écoute. Lâché, l'abonné part (une voie finit alors ses
/// voix et ses traductions) ; le dernier parti arrête l'écoute.
pub struct Listening {
    running: Arc<Running>,
    who: Who,
    registry: Option<Listenings>,
    t0: Instant,
    /// Départ demandé : réponse de l'écoute.
    left: Option<mpsc::Receiver<Left>>,
}

impl Listening {
    /// Abonne `subscriber` à l'écoute de la séance (`listenings`) qui entend
    /// déjà ce son, sinon à une nouvelle ; `t0` : origine de l'horloge de la
    /// séance.
    pub(crate) fn open(
        listenings: Option<&Listenings>,
        pw: SharedPw,
        t0: Instant,
        subscriber: Subscriber,
    ) -> Result<Self, String> {
        let who = match subscriber.kind {
            Kind::Lane(_) => Who::Lane,
            Kind::Tap(_) => Who::Tap(TAPS.fetch_add(1, Ordering::Relaxed)),
        };
        let lane = who == Who::Lane;
        let handle = |running| Self {
            running,
            who,
            registry: listenings.cloned(),
            t0,
            left: None,
        };
        let Some(listenings) = listenings else {
            return Running::start(pw, t0, (who, subscriber), None, None)
                .map(|r| handle(Arc::new(r)));
        };
        let mut registry = listenings.lock();
        let mut subscriber = subscriber;
        if shareable(&subscriber.hearing) {
            let serving = registry.open.iter_mut().find_map(|open| {
                let running = open.running.upgrade()?;
                (running.serves(&subscriber.hearing) && !(lane && open.lane))
                    .then_some((open, running))
            });
            // Rejointe sous le verrou du registre : elle ne peut pas finir
            // avant d'avoir reçu l'abonné.
            if let Some((open, running)) = serving {
                match running.joins.send((who, subscriber)) {
                    Ok(()) => {
                        open.subscribers += 1;
                        open.lane |= lane;
                        return Ok(handle(running));
                    }
                    // Fil arrêté sans se retirer : une nouvelle écoute.
                    Err(mpsc::SendError((_, back))) => subscriber = back,
                }
            }
        }
        let id = shareable(&subscriber.hearing).then(|| {
            registry.next += 1;
            registry.next
        });
        let running = Arc::new(Running::start(
            pw,
            t0,
            (who, subscriber),
            Some(listenings.clone()),
            id,
        )?);
        if let Some(id) = id {
            registry.open.retain(|o| o.running.strong_count() > 0);
            registry.open.push(Open {
                id,
                running: Arc::downgrade(&running),
                subscribers: 1,
                lane,
            });
        }
        Ok(handle(running))
    }

    /// Part sans attendre (plusieurs abonnements partent ensemble) ; la fin
    /// est attendue quand l'abonnement est lâché.
    pub fn leave(&mut self) {
        if self.left.is_some() {
            return;
        }
        let last = match (&self.registry, self.running.id) {
            (Some(registry), Some(id)) => registry.leave(id),
            _ => true,
        };
        let (left, wait) = mpsc::channel();
        let _ = self.running.leaves.send(Leave {
            who: self.who,
            last,
            left,
        });
        self.left = Some(wait);
    }

    /// Son entendu ([`Source::key`]).
    pub fn sound(&self) -> &str {
        &self.running.sound
    }

    /// Flux de l'application reliés en ce moment : 0 si elle ne joue pas, ou
    /// si son nom ne correspond à aucune application ; rien pour un micro.
    pub fn app_streams(&self) -> Option<u64> {
        self.running
            .capture
            .as_ref()
            .map(|(_, stats)| stats.app_streams.load(Ordering::Relaxed))
    }
}

impl Drop for Listening {
    fn drop(&mut self) {
        self.leave();
        if let Some(Ok(Left::Lane(lane, origin, last))) = self.left.take().map(|wait| wait.recv()) {
            lane.close(origin, last, self.t0.elapsed().as_secs_f64());
        }
    }
}

/// Fil d'une écoute.
struct Core {
    hearing: Hearing,
    input: rtrb::Consumer<f32>,
    /// Compteurs de sa capture.
    captured: Arc<CaptureStats>,
    t0: Instant,
    stop: Arc<AtomicBool>,
    joins: mpsc::Receiver<(Who, Subscriber)>,
    leaves: mpsc::Receiver<Leave>,
    /// Registre de la séance, et numéro de l'écoute s'il la partage.
    registry: Option<Listenings>,
    id: Option<u64>,
    /// Son entendu (`app:…`, `micro:…`).
    sound: String,
    lane: Option<Box<Lane>>,
    taps: Vec<(Who, Tap)>,
    /// Langue et coupe demandées par chaque abonné.
    wants: Vec<(Who, Lang, PhraseLimits)>,
    /// Langue donnée au moteur.
    lang: Lang,
    /// Moteur actuel : échantillon de l'écoute où il a commencé, premier
    /// numéro de ses segments ; numéro suivant de l'écoute.
    engine_from: usize,
    id_base: u64,
    next_id: u64,
    owners: Owners,
    /// La voie écrit dans la séance (comptée dans le registre).
    writing: bool,
    /// La Conversation écrivait ce son au passage précédent.
    conversation: bool,
    /// Personne n'a pu relayer Gemini muet : pas d'autre essai.
    relay_failed: bool,
}

impl Core {
    fn add(&mut self, who: Who, subscriber: Subscriber) {
        let Hearing { lang, limits, .. } = subscriber.hearing;
        self.wants.push((who, lang, limits));
        match subscriber.kind {
            Kind::Lane(lane) => {
                debug_assert!(self.lane.is_none(), "deux voies dans une écoute");
                self.lane = Some(lane);
            }
            Kind::Tap(tap) => self.taps.push((who, tap)),
        }
    }

    /// Le moteur s'est arrêté, ou ne répond plus : un modèle de cet
    /// ordinateur prend la suite à l'échantillon `fed`, ses segments numérotés
    /// après les précédents. Erreur : personne ne la prend. Gemini muet que
    /// personne ne relaie est réessayé.
    fn replace(&mut self, engine: &mut Engine, trouble: Trouble, fed: usize) -> Result<(), String> {
        let before = engine.local_kind();
        let relay = self.hearing.next(before).map(|relay| match relay {
            Relay::Best => self.hearing.relay(),
            Relay::Nemotron => self.hearing.nemotron(),
        });
        let next = match (relay, &trouble) {
            (Some(Ok(next)), _) => next,
            (Some(Err(relay_error)), Trouble::Stopped(error)) => {
                return Err(tr!("subtitles_listening.backup"));
            }
            (None, Trouble::Stopped(error)) => return Err(error.clone()),
            (Some(Err(relay_error)), Trouble::Silent) => {
                self.relay_failed = true;
                let error = tr!("subtitles_listening.gemini_silent");
                self.notice(tr!("subtitles_listening.backup"));
                return Ok(());
            }
            (None, Trouble::Silent) => {
                self.relay_failed = true;
                return Ok(());
            }
        };
        let (name, rest) = (next.name(), self.hearing.untranslated());
        let said = match &trouble {
            Trouble::Silent => tr!("subtitles_listening.gemini_silent_takes_over"),
            Trouble::Stopped(error) if before.is_some() => {
                tr!("subtitles_listening.local_stopped_takes_over")
            }
            Trouble::Stopped(error) => tr!("subtitles_listening.gemini_stopped_takes_over"),
        };
        *engine = next;
        self.engine_from = fed;
        self.id_base = self.next_id;
        self.relayed(said);
        self.ready(engine);
        self.engine_started(engine, &mut Vec::new());
        Ok(())
    }

    /// Un modèle de cet ordinateur a pris la suite : pourquoi.
    fn relayed(&self, message: String) {
        if let Some(lane) = &self.lane {
            lane.send(super::SubtitleEvent::Relay {
                voice: lane.voice(),
                message: message.clone(),
            });
        }
        self.tell_taps(message);
    }

    /// Moteur qui écoute maintenant.
    fn ready(&self, engine: &Engine) {
        if let Some(lane) = &self.lane {
            lane.send(super::SubtitleEvent::Ready {
                voice: lane.voice(),
                engine: engine.name(),
            });
        }
    }

    fn notice(&self, message: String) {
        if let Some(lane) = &self.lane {
            lane.notice(message.clone());
        }
        self.tell_taps(message);
    }

    fn tell_taps(&self, message: String) {
        let notice = Recognized {
            event: SttEvent::Notice(message),
            write: false,
        };
        for (_, tap) in &self.taps {
            tap.send(TapEvent::Heard(vec![notice.clone()]));
        }
    }

    /// Arrêt sur une erreur : les abonnés, et ceux qui arrivaient, la
    /// reçoivent ; plus personne ne rejoint l'écoute.
    fn fail(&mut self, message: String) {
        if let (Some(registry), Some(id)) = (&self.registry, self.id) {
            registry.closed(id);
        }
        for (who, subscriber) in self.joins.try_iter().collect::<Vec<_>>() {
            self.add(who, subscriber);
        }
        if let Some(lane) = &self.lane {
            lane.send(super::SubtitleEvent::Failed {
                voice: lane.voice(),
                message: message.clone(),
            });
        }
        for (_, tap) in &self.taps {
            tap.send(TapEvent::Failed(message.clone()));
        }
        for leave in self.leaves.try_iter() {
            let _ = leave.left.send(Left::Done);
        }
        // Les phrases que la voie faisait traduire : écrites avant de partir.
        if let Some(lane) = self.lane.take() {
            lane.write_last(Vec::new(), self.t0.elapsed().as_secs_f64());
        }
        self.writes(false);
    }

    /// La voie commence ou cesse d'écrire le texte de ce son.
    fn writes(&mut self, on: bool) {
        if self.writing == on || on && self.lane.is_none() {
            return;
        }
        self.writing = on;
        if let Some(registry) = &self.registry {
            registry.conversation_writes(&self.sound, on);
        }
    }

    /// La Conversation écrit-elle ce son, ici ou dans une autre écoute ?
    fn conversation_now(&self) -> bool {
        match &self.registry {
            Some(registry) => registry.conversation_hears(&self.sound),
            None => self.writing,
        }
    }

    /// Le moteur (premier ou relais) tourne pour les abonnés : traduction de
    /// la voie, langue, coupe des phrases et par voix (ce qui attendait les
    /// voix est rendu dans `out`).
    fn engine_started(&mut self, engine: &mut Engine, out: &mut Vec<SttEvent>) {
        let local = engine.local().is_some();
        if let Some(lane) = &mut self.lane {
            lane.engine_started(local);
        }
        self.writes(true);
        let by_voice = self.lane.as_deref().is_some_and(Lane::by_voice);
        let (lang, limits) =
            settings(&self.wants).unwrap_or((self.hearing.lang.clone(), self.hearing.limits));
        let Some(pipeline) = engine.local() else {
            return;
        };
        pipeline.set_limits(limits);
        // Seule une écoute partagée (Nemotron) change de langue en marche.
        if lang != self.lang
            && self.hearing.engine == SubtitleEngine::Nemotron
            && let Ok(code) = language(LocalAsr::Nemotron, &lang)
        {
            pipeline.set_lang(&code);
            self.lang = lang;
        }
        out.extend(pipeline.set_by_voice(by_voice));
    }

    /// Un abonné arrive, le moteur tournant ; `fed` : son déjà écouté.
    #[allow(clippy::too_many_arguments)]
    fn join(
        &mut self,
        (who, subscriber): (Who, Subscriber),
        engine: &mut Engine,
        fed: usize,
        origin: Option<f64>,
        out: &mut Vec<SttEvent>,
    ) {
        let lane = matches!(subscriber.kind, Kind::Lane(_));
        self.add(who, subscriber);
        if let Some(lane) = self.lane.as_mut().filter(|_| lane) {
            lane.joined(fed);
            if let Some(origin) = origin {
                lane.set_origin(origin);
            }
            self.ready(engine);
        } else if let Some((_, tap)) = self.taps.last() {
            tap.send(TapEvent::Ready);
        }
        self.engine_started(engine, out);
    }

    /// Un abonné part, d'autres restent : ses phrases inachevées passent à
    /// l'autre page, la coupe suit ceux qui restent.
    fn leave(
        &mut self,
        who: Who,
        engine: &mut Engine,
        origin: Option<f64>,
        out: &mut Vec<SttEvent>,
    ) -> Left {
        self.wants.retain(|(w, ..)| *w != who);
        match who {
            Who::Lane => {
                let lane = self.lane.take();
                // Ce qui attendait les voix est écrit sans elles, par la voie
                // qui part ; ses phrases encore en cours passent au flux.
                let mut waiting = Vec::new();
                self.engine_started(engine, &mut waiting);
                let (waiting, _) = self.shifted(waiting);
                let (last, heard) = self.route(waiting, lane.is_some());
                if let Some(origin) = origin {
                    for (_, tap) in &self.taps {
                        tap.heard(&heard, origin);
                    }
                }
                self.owners.left(Writer::Conversation);
                self.writes(false);
                if let (Some(registry), Some(id)) = (&self.registry, self.id) {
                    registry.lane_left(id);
                }
                lane.map_or(Left::Done, |lane| Left::Lane(lane, origin, last))
            }
            Who::Tap(_) => {
                self.taps.retain(|(w, _)| *w != who);
                self.owners.left(Writer::Flow);
                self.engine_started(engine, out);
                Left::Done
            }
        }
    }

    /// Partage les phrases entre les pages : celles de la Conversation à sa
    /// voie (messages compris), toutes à la voix, chacune marquée.
    /// `lane` : une voie les reçoit.
    fn route(&mut self, events: Vec<SttEvent>, lane: bool) -> (Vec<SttEvent>, Vec<Recognized>) {
        let mut text = Vec::new();
        let mut heard = Vec::with_capacity(events.len());
        for event in events {
            let writer = self.owners.writer(&event, self.conversation);
            if writer != Some(Writer::Flow) && lane {
                text.push(event.clone());
            }
            heard.push(Recognized {
                event,
                write: writer == Some(Writer::Flow),
            });
        }
        (text, heard)
    }

    /// Identifiants et bornes du moteur ramenés à ceux de l'écoute ; son
    /// erreur, s'il s'est arrêté.
    fn shifted(&mut self, events: Vec<SttEvent>) -> (Vec<SttEvent>, Option<String>) {
        let offset = self.engine_from as f64 / RATE as f64;
        let mut failed = None;
        let events = events
            .into_iter()
            .filter_map(|event| match shift(event, self.id_base, offset) {
                SttEvent::Failed(e) => {
                    failed = Some(e);
                    None
                }
                event => {
                    if let Some(id) = event.id() {
                        self.next_id = self.next_id.max(id + 1);
                    }
                    Some(event)
                }
            })
            .collect();
        (events, failed)
    }

    fn run(mut self) {
        let mut notices = Vec::new();
        let notify = self
            .lane
            .as_deref()
            .map_or_else(|| Arc::new(|| {}) as Notify, Lane::notify);
        let first = self.hearing.first_engine(&mut notices, notify);
        for message in notices {
            self.notice(message);
        }
        let (mut engine, relay) = match first {
            Ok(first) => first,
            Err(message) => return self.fail(message),
        };
        if let Some(why) = relay {
            self.relayed(why);
        }
        self.ready(&engine);
        for (_, tap) in &self.taps {
            tap.send(TapEvent::Ready);
        }
        self.engine_started(&mut engine, &mut Vec::new());
        let mut last_input = Instant::now();
        let mut pending: Vec<f32> = Vec::with_capacity(RATE);
        let mut origin: Option<f64> = None;
        // Échantillons donnés à l'écoute.
        let mut fed = 0usize;
        // Perdus par la capture, déjà remplacés par du silence.
        let mut lost = 0u64;
        // Fin du dernier tour envoyé à Gemini (le suivant ne commence pas avant).
        let mut turn_end = 0usize;
        // Dernier abonné parti : réponse après la fin.
        let mut last = None;
        while !self.stop.load(Ordering::Relaxed) {
            std::thread::sleep(TICK);
            let mut out = Vec::new();
            for joining in self.joins.try_iter().collect::<Vec<_>>() {
                self.join(joining, &mut engine, fed, origin, &mut out);
            }
            for leave in self.leaves.try_iter().collect::<Vec<_>>() {
                if leave.last {
                    // Plus rien n'est entendu ici après cet instant : une
                    // autre écoute de ce son écrit dès maintenant ce qui
                    // commence, sans attendre la fin du moteur (Cohere finit
                    // sa dernière phrase en quelques secondes).
                    self.writes(false);
                    last = Some(leave.left);
                    break;
                }
                let left = self.leave(leave.who, &mut engine, origin, &mut out);
                let _ = leave.left.send(left);
            }
            if last.is_some() {
                break;
            }
            let now = Instant::now();
            let available = self.input.slots();
            let mut peak = 0.0f32;
            if available > 0 {
                if let Ok(chunk) = self.input.read_chunk(available) {
                    let from = pending.len();
                    pending.extend(chunk);
                    peak = pending[from..].iter().fold(0.0, |m, s| m.max(s.abs()));
                }
                last_input = now;
            }
            let hole = lost_since(&mut lost, self.captured.overflow.load(Ordering::Relaxed));
            if hole > 0 {
                // Dit la première fois seulement.
                if hole as u64 == lost {
                    self.notice(tr!("subtitles_listening.sound_lost_too_slow").into());
                }
                pending.extend(std::iter::repeat_n(0.0, hole));
            }
            if let Some(lane) = &self.lane {
                lane.level(peak);
            }
            let session = self.t0.elapsed().as_secs_f64();
            let at_origin = match origin {
                Some(origin) => {
                    let expected = (session - origin) * RATE as f64;
                    let due = silence_due(expected, fed + pending.len(), now - last_input);
                    pending.extend(std::iter::repeat_n(0.0, due));
                    origin
                }
                // Début du flux : premier son reçu (ou entrée muette au départ).
                None if !pending.is_empty() || now - last_input >= GAP_GRACE => {
                    let at = (session - pending.len() as f64 / RATE as f64).max(0.0);
                    if let Some(lane) = &self.lane {
                        lane.set_origin(at);
                    }
                    origin = Some(at);
                    at
                }
                None => continue,
            };
            let blocks = pending.len() / BLOCK;
            for block in pending.chunks(BLOCK).take(blocks) {
                let first = self.lane.as_deref().map_or(0, |l| l.marks().len());
                if let Some(lane) = &mut self.lane {
                    lane.hear(block);
                }
                let marks = self
                    .lane
                    .as_deref()
                    .map_or(&[][..], |l| &l.marks()[first..]);
                match &mut engine {
                    Engine::Turns(turns, _) => {
                        turns.audio(block);
                        let post_roll = self.lane.as_deref().map_or(0.0, Lane::post_roll);
                        for &(started, at) in marks {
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
                        for &(started, at) in marks {
                            translation.speech(started, at as f64 / RATE as f64);
                        }
                    }
                }
                fed += BLOCK;
            }
            pending.drain(..blocks * BLOCK);
            if let Some(lane) = &mut self.lane {
                lane.listen(engine.local(), self.engine_from, &mut out);
            }
            match &mut engine {
                Engine::Turns(_, rx) | Engine::Gemini(_, rx) => out.extend(rx.try_iter()),
                Engine::Translate(translation) => {
                    out.extend(translation.poll(fed as f64 / RATE as f64));
                }
                Engine::Local(..) => {}
            }
            let (out, failed) = self.shifted(out);
            // La Conversation partie (ici ou ailleurs) : ses phrases
            // inachevées passent au flux.
            let conversation = self.conversation_now();
            if self.conversation && !conversation {
                self.owners.left(Writer::Conversation);
            }
            self.conversation = conversation;
            let lane = self.lane.is_some();
            let (lane_text, heard) = self.route(out, lane);
            for (_, tap) in &self.taps {
                tap.heard(&heard, at_origin);
            }
            if let Some(lane) = &mut self.lane {
                lane.write(lane_text, at_origin, self.t0.elapsed().as_secs_f64());
            }
            let trouble = match failed {
                Some(error) => Some(Trouble::Stopped(error)),
                None => (engine.mute() && !self.relay_failed).then_some(Trouble::Silent),
            };
            if let Some(trouble) = trouble
                && let Err(message) = self.replace(&mut engine, trouble, fed)
            {
                return self.fail(message);
            }
        }
        self.finish(engine, origin, fed as f64 / RATE as f64);
        if let Some(left) = last {
            let _ = left.send(Left::Done);
        }
    }

    /// Arrêt : dernières voix de la voie, puis derniers segments du moteur
    /// (coupés par voix), phrase traduite en cours.
    fn finish(&mut self, mut engine: Engine, origin: Option<f64>, position: f64) {
        // Gemini : la phrase en cours est demandée d'abord, les deux attentes
        // se recouvrent.
        match &engine {
            Engine::Turns(turns, _) => turns.finish(),
            Engine::Gemini(stt, _) => stt.finish(),
            Engine::Local(..) | Engine::Translate(_) => {}
        }
        if let Some(lane) = &mut self.lane {
            lane.close_voices(origin);
        }
        let last = match &mut engine {
            Engine::Local(pipeline, _) => match &self.lane {
                Some(lane) => lane.voices(self.engine_from, |v| pipeline.finish(v)),
                None => pipeline.finish(None),
            },
            Engine::Translate(translation) => translation.finish(position, ENGINE_FINISH),
            Engine::Turns(_, rx) | Engine::Gemini(_, rx) => last_events(rx, ENGINE_FINISH),
        };
        let (last, _) = self.shifted(last);
        let lane = self.lane.is_some();
        let (lane_text, heard) = self.route(last, lane);
        if let Some(origin) = origin {
            for (_, tap) in &self.taps {
                tap.heard(&heard, origin);
            }
        }
        if let Some(lane) = self.lane.take() {
            lane.write_last(lane_text, self.t0.elapsed().as_secs_f64());
        }
        self.writes(false);
    }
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

/// Page qui écrit une phrase de l'écoute dans la séance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Writer {
    /// La Conversation (sa voie, ici ou dans une autre écoute du même son).
    Conversation,
    /// Le flux qui lit la phrase (sa voix).
    Flow,
}

/// Qui écrit chaque phrase : la Conversation si elle écoute ce son quand la
/// phrase commence (à son premier événement), sinon le flux. Une phrase garde son écrivain jusqu'à sa
/// fin ; celles encore en cours d'une page qui s'en va passent à l'autre
/// (une phrase finie, provisoire en attendant ses voix, reste écrite par
/// celle qui l'a écrite). Une phrase, un texte.
#[derive(Debug, Default)]
struct Owners {
    /// Phrases inachevées : leur écrivain, et si elles sont finies
    /// (provisoires).
    open: BTreeMap<u64, (Writer, bool)>,
}

/// Phrases inachevées suivies au plus (un partiel abandonné ne finit pas).
const OWNERS_KEPT: usize = 64;

impl Owners {
    /// Écrivain de la phrase de `event` ; `conversation` : la Conversation
    /// écoute ce son en ce moment. Rien pour un message (pour tous).
    fn writer(&mut self, event: &SttEvent, conversation: bool) -> Option<Writer> {
        let (id, ended, definitive) = match event {
            SttEvent::Partial { id, .. } => (*id, false, false),
            SttEvent::Final {
                id, provisional, ..
            } => (*id, true, !provisional),
            _ => return None,
        };
        let new = if conversation {
            Writer::Conversation
        } else {
            Writer::Flow
        };
        let open = self.open.entry(id).or_insert((new, false));
        open.1 |= ended;
        let writer = open.0;
        if definitive {
            self.open.remove(&id);
        }
        while self.open.len() > OWNERS_KEPT {
            self.open.pop_first();
        }
        Some(writer)
    }

    /// `gone` s'en va : ses phrases encore en cours passent à l'autre page.
    fn left(&mut self, gone: Writer) {
        let other = match gone {
            Writer::Conversation => Writer::Flow,
            Writer::Flow => Writer::Conversation,
        };
        for (writer, ended) in self.open.values_mut() {
            if *writer == gone && !*ended {
                *writer = other;
            }
        }
    }
}

/// Identifiants et bornes d'un moteur ramenés à ceux de l'écoute.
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
        SttEvent::OriginalPartial { id, text } => SttEvent::OriginalPartial {
            id: id.map(|id| id + id_base),
            text,
        },
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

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

    fn partial(id: u64) -> SttEvent {
        SttEvent::Partial {
            id,
            text: "…".into(),
        }
    }

    fn fin(id: u64, provisional: bool) -> SttEvent {
        SttEvent::Final {
            id,
            text: ".".into(),
            start: Some(0.0),
            end: Some(1.0),
            provisional,
        }
    }

    #[test]
    fn a_shared_listening_hears_every_language_asked_and_cuts_for_the_voice() {
        use voxbridge_sherpa::stt::{SUBTITLE_LIMITS, VOICE_LIMITS};
        let lane = |lang: &str| (Who::Lane, Lang::new(lang), SUBTITLE_LIMITS);
        let tap = |lang: &str| (Who::Tap(0), Lang::new(lang), VOICE_LIMITS);
        assert!(settings(&[]).is_none());
        let (lang, limits) = settings(&[lane("fr-FR")]).unwrap();
        assert_eq!(
            (lang.as_str(), limits.long),
            ("fr-FR", SUBTITLE_LIMITS.long)
        );
        // Même langue : gardée ; une voix écoute : ses phrases courtes.
        let (lang, limits) = settings(&[lane("fr-FR"), tap("fr")]).unwrap();
        assert_eq!((lang.as_str(), limits.long), ("fr-FR", VOICE_LIMITS.long));
        // Langues différentes, ou l'une automatique : détection.
        assert!(settings(&[lane("fr-FR"), tap("en")]).unwrap().0.is_auto());
        assert!(settings(&[lane("auto"), tap("fr")]).unwrap().0.is_auto());
    }

    #[test]
    fn a_phrase_keeps_its_writer_until_it_ends() {
        let mut owners = Owners::default();
        // Commencée sans la Conversation : le flux l'écrit jusqu'au bout,
        // même si elle arrive entre-temps.
        assert_eq!(owners.writer(&partial(0), false), Some(Writer::Flow));
        assert_eq!(owners.writer(&partial(0), true), Some(Writer::Flow));
        assert_eq!(owners.writer(&fin(0, true), true), Some(Writer::Flow));
        assert_eq!(owners.writer(&fin(0, false), true), Some(Writer::Flow));
        // La suivante commence avec elle : la Conversation l'écrit.
        assert_eq!(owners.writer(&partial(1), true), Some(Writer::Conversation));
        assert_eq!(
            owners.writer(&fin(1, false), true),
            Some(Writer::Conversation)
        );
        // Une phrase finie est oubliée ; un message est pour tous.
        assert!(owners.open.is_empty());
        assert_eq!(owners.writer(&SttEvent::Notice("x".into()), true), None);
    }

    #[test]
    fn the_unfinished_phrases_of_a_page_that_leaves_go_to_the_other() {
        let mut owners = Owners::default();
        assert_eq!(owners.writer(&partial(4), true), Some(Writer::Conversation));
        owners.left(Writer::Conversation);
        assert_eq!(owners.writer(&fin(4, false), false), Some(Writer::Flow));
        assert_eq!(owners.writer(&partial(5), false), Some(Writer::Flow));
        owners.left(Writer::Flow);
        assert_eq!(
            owners.writer(&fin(5, false), true),
            Some(Writer::Conversation)
        );
        // Finie provisoire : son texte est écrit, elle reste à sa page.
        assert_eq!(owners.writer(&fin(6, true), false), Some(Writer::Flow));
        owners.left(Writer::Flow);
        assert_eq!(owners.writer(&fin(6, false), true), Some(Writer::Flow));
    }

    /// Les quatre ordres de départ et d'arrêt des deux pages, sur des
    /// phrases qui finissent provisoires puis définitives (avec un morceau
    /// coupé par voix, nouveau numéro) : chaque phrase est écrite dans une
    /// seule piste, par une page présente quand elle l'écrit.
    #[test]
    fn each_phrase_is_written_once_whatever_the_order_of_the_pages() {
        // Présence (Conversation, flux) à chaque pas : la phrase n commence
        // au pas n, finit provisoire au pas n + 1, définitive au pas n + 2.
        let (c, f, both) = ((true, false), (false, true), (true, true));
        let orders = [
            (
                "Conversation, flux, Conversation arrêtée",
                [c, both, f, f, f, f],
            ),
            ("Conversation, flux, flux arrêté", [c, both, c, c, c, c]),
            ("flux, Conversation, flux arrêté", [f, f, both, c, c, c]),
            (
                "flux, Conversation, Conversation arrêtée",
                [f, f, both, f, f, f],
            ),
        ];
        for (name, steps) in orders {
            let mut owners = Owners::default();
            // Pistes : phrases écrites (texte provisoire ou définitif).
            let mut tracks: [BTreeSet<u64>; 2] = Default::default();
            let mut write = |owners: &mut Owners, event: SttEvent, (conversation, flow)| {
                let writer = owners.writer(&event, conversation);
                let (track, present) = match writer {
                    Some(Writer::Conversation) => (0, conversation),
                    Some(Writer::Flow) => (1, flow),
                    None => return,
                };
                if present && let SttEvent::Final { id, .. } = event {
                    tracks[track].insert(id);
                }
            };
            let mut provisional = BTreeSet::new();
            let mut done = BTreeSet::new();
            let mut before = steps[0];
            let last = steps.len() as u64;
            let end = steps[steps.len() - 1];
            for (step, &now) in steps.iter().chain([&end, &end]).enumerate() {
                let step = step as u64;
                if before.0 && !now.0 {
                    // La voie qui part écrit d'abord ce qui attendait les voix.
                    for id in std::mem::take(&mut provisional) {
                        write(&mut owners, fin(id, false), before);
                        done.insert(id);
                    }
                    owners.left(Writer::Conversation);
                }
                if before.1 && !now.1 {
                    owners.left(Writer::Flow);
                }
                before = now;
                if step < last {
                    write(&mut owners, partial(step), now);
                }
                if (1..=last).contains(&step) {
                    write(&mut owners, fin(step - 1, true), now);
                    provisional.insert(step - 1);
                }
                if step >= 2 && !done.contains(&(step - 2)) {
                    provisional.remove(&(step - 2));
                    write(&mut owners, fin(step - 2, false), now);
                    write(&mut owners, fin(100 + step - 2, false), now);
                }
            }
            let ids = (0..last).chain(100..100 + last);
            for id in ids.filter(|id| *id < 100 || !done.contains(&(id - 100))) {
                let n = tracks.iter().filter(|t| t.contains(&id)).count();
                assert_eq!(n, 1, "{name} : phrase {id} dans {n} pistes {tracks:?}");
            }
        }
    }

    /// Le moteur en retard : le trou garde sa durée, une seule fois.
    #[test]
    fn a_lost_sound_leaves_a_hole_of_its_length() {
        let mut seen = 0;
        assert_eq!(lost_since(&mut seen, 0), 0);
        assert_eq!(lost_since(&mut seen, 16_000), 16_000);
        assert_eq!(lost_since(&mut seen, 16_000), 0);
        assert_eq!(lost_since(&mut seen, 20_000), 4_000);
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
}
