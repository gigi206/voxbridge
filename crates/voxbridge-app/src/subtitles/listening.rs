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

mod engine;
mod owners;
mod registry;
mod run;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use voxbridge_audio_pw::AppCaptureStats;
use voxbridge_core::config::SubtitleEngine;
use voxbridge_core::stt::{STT_RATE, SttEvent};

use super::Source;
use super::lane::Lane;
use crate::flows::{SharedPw, lock};
use crate::i18n;

pub use self::engine::Hearing;
use self::owners::shift;
pub use self::registry::Listenings;
use self::registry::{Open, shareable};
use self::run::{Core, Links};

pub(super) const RATE: usize = STT_RATE as usize;
/// Ring de la capture : de quoi couvrir le chargement d'un moteur local.
const RING: usize = RATE * 16;
pub(crate) const TICK: Duration = Duration::from_millis(50);
/// Appelé quand du nouveau arrive (l'interface se redessine).
pub(super) type Notify = Arc<dyn Fn() + Send + Sync>;

/// Durée → échantillons.
pub(super) fn seconds(s: f64) -> usize {
    (s * RATE as f64) as usize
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
        let links = Links {
            input,
            captured,
            t0,
            stop,
            joins: joining,
            leaves: leaving,
            registry,
            id,
            sound,
        };
        let core = Core::new(hearing, links, (who, subscriber));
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

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use voxbridge_audio_pw::PwThread;
    use voxbridge_core::config::{Lang, LocalAsr};
    use voxbridge_sherpa::asr::AsrModel;
    use voxbridge_sherpa::stt::SUBTITLE_LIMITS;

    use super::*;
    use crate::seance::Seance;

    /// Deux pages qui entendent la même appli partagent une écoute, rendue
    /// quand la dernière part ; une autre peut alors commencer. Demande une
    /// appli `essai-appli` qui joue.
    #[test]
    #[ignore = "serveur PipeWire, modèles Nemotron et Silero"]
    fn pages_that_hear_the_same_app_share_one_listening() {
        for model in [AsrModel::Nemotron, AsrModel::Silero] {
            model.local_dir().expect("modèle absent");
        }
        let pw: SharedPw = Arc::new(Mutex::new(PwThread::spawn().unwrap()));
        let seance = Seance::default().access();
        let listenings = seance.listenings();
        let open = || {
            let app = Source::App("essai-appli".into());
            let hearing = Hearing::local(app, Lang::new("fr"), LocalAsr::Nemotron, SUBTITLE_LIMITS);
            let (tap, heard) = mpsc::channel();
            let subscriber = Subscriber {
                hearing,
                kind: Kind::Tap(Tap::new(tap)),
            };
            let opened = Listening::open(Some(&listenings), pw.clone(), seance.t0(), subscriber);
            (opened.unwrap(), heard)
        };
        let ready = |heard: &mpsc::Receiver<TapEvent>| {
            let first = heard.recv_timeout(Duration::from_secs(60)).unwrap();
            assert!(matches!(first, TapEvent::Ready), "{first:?}");
        };
        let subscribers = || -> Vec<usize> {
            let registry = listenings.lock();
            registry.open.iter().map(|o| o.subscribers).collect()
        };
        for _ in 0..2 {
            let (first, heard) = open();
            let (second, also) = open();
            assert!(Arc::ptr_eq(&first.running, &second.running));
            assert_eq!(subscribers(), [2]);
            ready(&heard);
            ready(&also);
            assert_eq!(second.sound(), "app:essai-appli");
            let limit = Instant::now() + Duration::from_secs(20);
            while second.app_streams() != Some(1) {
                assert!(Instant::now() < limit, "appli jamais reliée");
                std::thread::sleep(TICK);
            }
            drop(first);
            assert_eq!(subscribers(), [1]);
            drop(second);
            assert!(subscribers().is_empty());
        }
    }
}
