//! Thread dédié qui possède la boucle PipeWire (ses objets ne sont pas
//! `Send`) ; le reste de l'appli le pilote par des commandes.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use pipewire as pw;
use pw::properties::properties;
use pw::types::ObjectType;
use voxbridge_core::config::{OWN_APP_NAME, VIRTUAL_MIC_NODE_NAME};
use voxbridge_core::i18n::tr;
use voxbridge_core::playout::PlayoutConfig;

use crate::app_capture::{AppCaptureStats, SubtitleCapture};
use crate::incoming::{self, IncomingSession, IncomingSetup, IncomingStats, PortInfo};
use crate::mic::{self, CaptureStats, MicCapture};
use crate::speech::{self, SpeechStats};
use crate::virtual_mic::{PlayoutCounters, VirtualMic};

const REPLY_TIMEOUT: Duration = Duration::from_secs(5);
/// Attente des dernières requêtes à la fermeture : un serveur bloqué ne la
/// retient pas.
const LAST_REQUESTS: Duration = Duration::from_secs(1);
/// Attente maximale du retour des applis redirigées avant de retirer la sortie
/// virtuelle (voir [`Closing`]).
const CLOSING_MAX: Duration = Duration::from_secs(2);
/// Délai entre le départ de la dernière appli et le retrait de la sortie
/// virtuelle : WirePlumber (`linking/mpris-pause.lua`, 0.5.13) met en pause,
/// via MPRIS, les lecteurs encore branchés sur une sortie qui disparaît, et ne
/// prend acte d'un lien retiré qu'après un aller-retour avec le serveur.
const CLOSING_GRACE: Duration = Duration::from_millis(500);
/// Vérification de secours de cette attente.
const CLOSING_TICK: Duration = Duration::from_millis(100);
/// Erreur du core quand la connexion au serveur est coupée (`EPIPE`).
const CONNECTION_LOST: i32 = -32;

#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    #[error("PipeWire{}{}", voxbridge_core::i18n::colon(), .0)]
    Pipewire(String),
    #[error(
        "{}",
        tr!("audio-pw_thread.the_pipewire_thread_no_longer_answers")
    )]
    ThreadGone,
    #[error(
        "{}",
        tr!("audio-pw_thread.no_connection_to_pipewire")
    )]
    Lost,
    #[error("{0}")]
    Refused(String),
}

impl From<pw::Error> for AudioError {
    fn from(e: pw::Error) -> Self {
        AudioError::Pipewire(e.to_string())
    }
}

/// Nœud du graphe tel que vu dans le registre (sous-ensemble des propriétés).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NodeInfo {
    pub id: u32,
    pub class: String,
    pub name: String,
    pub description: String,
    pub app: String,
    pub serial: String,
}

impl NodeInfo {
    /// Flux audio d'une application tierce (voxbridge exclu).
    pub fn is_foreign_app_stream(&self) -> bool {
        self.class == "Stream/Output/Audio" && self.app != OWN_APP_NAME
    }
}

enum Command {
    ListNodes(mpsc::Sender<Vec<NodeInfo>>),
    DefaultSource(mpsc::Sender<Option<String>>),
    StartMic {
        slot: MicSlot,
        target: String,
        rate: u32,
        producer: rtrb::Producer<f32>,
        reply: mpsc::Sender<Result<Arc<CaptureStats>, AudioError>>,
    },
    StartVirtualMic {
        consumer: rtrb::Consumer<f32>,
        rate: u32,
        playout: PlayoutConfig,
        reply: mpsc::Sender<Result<Arc<PlayoutCounters>, AudioError>>,
    },
    StartIncoming {
        setup: IncomingSetup,
        engine_producer: Option<rtrb::Producer<f32>>,
        translation_consumer: rtrb::Consumer<f32>,
        reply: mpsc::Sender<Result<Arc<IncomingStats>, AudioError>>,
    },
    StartSpeech {
        consumer: rtrb::Consumer<f32>,
        rate: u32,
        output: Option<String>,
        input_done: Arc<AtomicBool>,
        reply: mpsc::Sender<Result<Arc<SpeechStats>, AudioError>>,
    },
    StartAppCapture {
        app: String,
        rate: u32,
        producer: rtrb::Producer<f32>,
        reply: mpsc::Sender<Result<AppCapture, AudioError>>,
    },
    StopAppCapture(u32, mpsc::Sender<()>),
    StopSpeech(mpsc::Sender<()>),
    StopDictationMic(mpsc::Sender<()>),
    StopSubtitleMic(mpsc::Sender<()>),
    StartRecordMic {
        target: String,
        rate: u32,
        producer: rtrb::Producer<f32>,
        reply: mpsc::Sender<Result<u32, AudioError>>,
    },
    StopRecordMic(u32, mpsc::Sender<()>),
    StopOutgoing(mpsc::Sender<()>),
    StopIncoming(mpsc::Sender<()>),
    Quit,
}

/// Capture d'une application en cours : son numéro (pour l'arrêter) et ses
/// compteurs.
#[derive(Clone)]
pub struct AppCapture {
    pub id: u32,
    pub stats: Arc<AppCaptureStats>,
}

pub struct PwThread {
    tx: pw::channel::Sender<Command>,
    join: Option<JoinHandle<()>>,
    /// Connexion au serveur perdue : le thread s'est arrêté.
    lost: Arc<AtomicBool>,
    /// Le micro virtuel est dans le graphe.
    virtual_mic: Arc<AtomicBool>,
    /// Redirections laissées par un plantage précédent et effacées au démarrage.
    pub stale_redirects_cleaned: usize,
}

impl PwThread {
    pub fn spawn() -> Result<Self, AudioError> {
        let (tx, rx) = pw::channel::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let lost = Arc::new(AtomicBool::new(false));
        let l = lost.clone();
        let virtual_mic = Arc::new(AtomicBool::new(false));
        let v = virtual_mic.clone();
        let join = std::thread::Builder::new()
            .name("pipewire".into())
            .spawn(move || run(rx, ready_tx, l, v))
            .map_err(|e| AudioError::Pipewire(e.to_string()))?;
        let stale_redirects_cleaned = ready_rx
            .recv_timeout(REPLY_TIMEOUT)
            .map_err(|_| AudioError::ThreadGone)??;
        Ok(Self {
            tx,
            join: Some(join),
            lost,
            virtual_mic,
            stale_redirects_cleaned,
        })
    }

    /// Sans serveur PipeWire : aucun fil, chaque demande rend
    /// [`AudioError::Lost`].
    pub fn lost() -> Self {
        Self {
            tx: pw::channel::channel().0,
            join: None,
            lost: Arc::new(AtomicBool::new(true)),
            virtual_mic: Arc::default(),
            stale_redirects_cleaned: 0,
        }
    }

    /// Vrai si la connexion au serveur PipeWire est perdue (redémarrage ou
    /// plantage du serveur) : plus rien ne fonctionne avant un relancement.
    pub fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Relaxed)
    }

    /// Drapeau partagé de [`Self::is_lost`], consultable sans ce `PwThread`.
    pub fn lost_flag(&self) -> Arc<AtomicBool> {
        self.lost.clone()
    }

    /// Drapeau : le micro virtuel est là, qu'un moteur l'alimente ou non.
    pub fn virtual_mic_flag(&self) -> Arc<AtomicBool> {
        self.virtual_mic.clone()
    }

    fn request<T>(&self, make: impl FnOnce(mpsc::Sender<T>) -> Command) -> Result<T, AudioError> {
        self.send(make)?.wait()
    }

    fn send<T>(
        &self,
        make: impl FnOnce(mpsc::Sender<T>) -> Command,
    ) -> Result<Pending<T>, AudioError> {
        if self.is_lost() {
            return Err(AudioError::Lost);
        }
        let (reply, response) = mpsc::channel();
        self.tx
            .send(make(reply))
            .map_err(|_| AudioError::ThreadGone)?;
        Ok(Pending {
            response,
            lost: self.lost.clone(),
        })
    }

    pub fn list_nodes(&self) -> Result<Vec<NodeInfo>, AudioError> {
        self.request(Command::ListNodes)
    }

    /// `node.name` de la source par défaut (métadonnée `default.audio.source`),
    /// jamais notre micro virtuel ([`note_default_source`]).
    pub fn default_source(&self) -> Result<Option<String>, AudioError> {
        self.request(Command::DefaultSource)
    }

    /// Capture le micro `target` dans l'emplacement `slot`.
    fn mic(
        &self,
        slot: MicSlot,
        target: &str,
        rate: u32,
        producer: rtrb::Producer<f32>,
    ) -> Result<Arc<CaptureStats>, AudioError> {
        let target = target.to_owned();
        self.request(|reply| Command::StartMic {
            slot,
            target,
            rate,
            producer,
            reply,
        })?
    }

    /// Capture le micro `target` (`node.name`) en F32 mono à `rate` Hz.
    pub fn start_mic(
        &self,
        target: &str,
        rate: u32,
        producer: rtrb::Producer<f32>,
    ) -> Result<Arc<CaptureStats>, AudioError> {
        self.mic(MicSlot::Outgoing, target, rate, producer)
    }

    /// Capture le micro `target` pour la dictée, à côté de celui du sens
    /// sortant (on peut dicter pendant une traduction).
    pub fn start_dictation_mic(
        &self,
        target: &str,
        rate: u32,
        producer: rtrb::Producer<f32>,
    ) -> Result<Arc<CaptureStats>, AudioError> {
        self.mic(MicSlot::Dictation, target, rate, producer)
    }

    pub fn stop_dictation_mic(&self) -> Result<(), AudioError> {
        self.request(Command::StopDictationMic)
    }

    /// Capture le micro `target` pour les sous-titres (voie « Moi »), à côté
    /// de ceux de la traduction et de la dictée.
    pub fn start_subtitle_mic(
        &self,
        target: &str,
        rate: u32,
        producer: rtrb::Producer<f32>,
    ) -> Result<Arc<CaptureStats>, AudioError> {
        self.mic(MicSlot::Subtitles, target, rate, producer)
    }

    pub fn stop_subtitle_mic(&self) -> Result<(), AudioError> {
        self.request(Command::StopSubtitleMic)
    }

    /// Capture un micro pour l'enregistrement, à côté de ceux qui l'écoutent
    /// déjà ; autant qu'il en faut, chacun rendu par son numéro.
    pub fn start_record_mic(
        &self,
        target: &str,
        rate: u32,
        producer: rtrb::Producer<f32>,
    ) -> Result<u32, AudioError> {
        let target = target.to_owned();
        self.request(|reply| Command::StartRecordMic {
            target,
            rate,
            producer,
            reply,
        })?
    }

    pub fn stop_record_mic(&self, id: u32) -> Result<(), AudioError> {
        self.request(|reply| Command::StopRecordMic(id, reply))
    }

    /// Capture le son de l'application `app` (`application.name`) pour une
    /// écoute, en F32 mono à `rate` Hz, sans toucher à son routage ; ses flux
    /// sont reliés à mesure qu'ils apparaissent. Plusieurs captures peuvent
    /// tourner ensemble.
    pub fn start_app_capture(
        &self,
        app: &str,
        rate: u32,
        producer: rtrb::Producer<f32>,
    ) -> Result<AppCapture, AudioError> {
        let app = app.to_owned();
        self.request(|reply| Command::StartAppCapture {
            app,
            rate,
            producer,
            reply,
        })?
    }

    pub fn stop_app_capture(&self, id: u32) -> Result<(), AudioError> {
        self.request(|reply| Command::StopAppCapture(id, reply))
    }

    /// Expose le micro virtuel, alimenté par `consumer` (F32 mono à `rate` Hz).
    /// Créé au premier appel, il reste ensuite : seule sa source change.
    pub fn start_virtual_mic(
        &self,
        consumer: rtrb::Consumer<f32>,
        rate: u32,
        playout: PlayoutConfig,
    ) -> Result<Arc<PlayoutCounters>, AudioError> {
        self.request(|reply| Command::StartVirtualMic {
            consumer,
            rate,
            playout,
            reply,
        })?
    }

    /// Démarre le flux entrant : capture de l'appli vers `engine_producer`,
    /// traduction lue depuis `translation_consumer` vers le casque.
    pub fn start_incoming(
        &self,
        setup: IncomingSetup,
        engine_producer: Option<rtrb::Producer<f32>>,
        translation_consumer: rtrb::Consumer<f32>,
    ) -> Result<Arc<IncomingStats>, AudioError> {
        self.request(|reply| Command::StartIncoming {
            setup,
            engine_producer,
            translation_consumer,
            reply,
        })?
    }

    /// Lit le ring `consumer` (F32 mono à `rate` Hz) sur la sortie par défaut
    /// ou `output` ; remplace une lecture en cours. `input_done` : tout l'audio
    /// est écrit (la fin est jouée sans attendre le pré-remplissage).
    pub fn start_speech(
        &self,
        consumer: rtrb::Consumer<f32>,
        rate: u32,
        output: Option<&str>,
        input_done: Arc<AtomicBool>,
    ) -> Result<Arc<SpeechStats>, AudioError> {
        let output = output.map(str::to_owned);
        self.request(|reply| Command::StartSpeech {
            consumer,
            rate,
            output,
            input_done,
            reply,
        })?
    }

    /// Arrête la lecture à voix haute.
    pub fn stop_speech(&self) -> Result<(), AudioError> {
        self.request(Command::StopSpeech)
    }

    /// Arrête le flux sortant : le micro physique est rendu, le micro virtuel
    /// reste, muet (l'appli d'appel ne repasse pas sur un autre micro).
    pub fn stop_outgoing(&self) -> Result<(), AudioError> {
        self.request(Command::StopOutgoing)
    }

    /// Arrête le flux entrant ; les applications redirigées retrouvent leur routage.
    /// La réponse n'arrive qu'une fois l'application remise sur sa sortie
    /// (jusqu'à 2 s) : à attendre sans retenir ce `PwThread`, dont la
    /// fenêtre a besoin.
    pub fn stop_incoming(&self) -> Result<Pending<()>, AudioError> {
        self.send(Command::StopIncoming)
    }
}

/// Réponse d'une commande déjà envoyée.
#[must_use]
pub struct Pending<T> {
    response: mpsc::Receiver<T>,
    lost: Arc<AtomicBool>,
}

impl<T> Pending<T> {
    pub fn wait(self) -> Result<T, AudioError> {
        // Par tranches : une perte de connexion pendant l'attente répond tout
        // de suite (la commande resterait sinon sans réponse jusqu'au délai).
        let deadline = Instant::now() + REPLY_TIMEOUT;
        loop {
            match self.response.recv_timeout(Duration::from_millis(100)) {
                Ok(value) => return Ok(value),
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(AudioError::ThreadGone),
                Err(mpsc::RecvTimeoutError::Timeout) if self.lost.load(Ordering::Relaxed) => {
                    return Err(AudioError::Lost);
                }
                Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() >= deadline => {
                    return Err(AudioError::ThreadGone);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
    }
}

impl Drop for PwThread {
    fn drop(&mut self) {
        let _ = self.tx.send(Command::Quit);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

/// Flux à garder en vie tant qu'il sert ([`crate::streams::Flow`]).
pub(crate) type Keepalive = Box<dyn std::any::Any>;

#[derive(Default)]
struct Graph {
    nodes: BTreeMap<u32, NodeInfo>,
    ports: BTreeMap<u32, PortInfo>,
    default_source: Option<String>,
    /// Valeurs `target.object` des métadonnées `default`, par sujet.
    targets: BTreeMap<u32, incoming::Target>,
    /// Liens : nœud d'entrée de chaque lien.
    links: BTreeMap<u32, u32>,
}

/// Arrêt en cours d'une session M1 : la redirection est effacée, mais la
/// sortie virtuelle et nos flux restent en marche jusqu'à ce que WirePlumber
/// ait ramené les applis sur leur sortie (plus aucun lien n'y entre), puis
/// `CLOSING_GRACE` ; `CLOSING_MAX` au plus. Sinon WirePlumber croit l'appli
/// encore branchée sur la sortie qui disparaît et la met en pause (Firefox et
/// YouTube à chaque arrêt ou changement de mode, vu le 2026-10-15). Nos flux
/// restent aussi : ils donnent son horloge au groupe de la sortie virtuelle.
struct Closing {
    session: IncomingSession,
    since: Instant,
    /// Depuis quand plus aucun lien n'entre dans la sortie virtuelle.
    unused_since: Option<Instant>,
    reply: mpsc::Sender<()>,
}

type SharedClosing = Rc<RefCell<Option<Closing>>>;

/// Un lien entre-t-il encore dans la sortie virtuelle ?
fn redirect_sink_in_use(graph: &Graph) -> bool {
    graph
        .nodes
        .values()
        .filter(|n| n.name == incoming::REDIRECT_SINK)
        .any(|n| graph.links.values().any(|&input| input == n.id))
}

/// Termine l'arrêt en cours s'il peut l'être (ou de force).
fn finish_closing(graph: &RefCell<Graph>, closing: &SharedClosing, force: bool) {
    let in_use = redirect_sink_in_use(&graph.borrow());
    let done = match closing.borrow_mut().as_mut() {
        Some(c) => {
            if in_use {
                c.unused_since = None;
            } else {
                c.unused_since.get_or_insert_with(Instant::now);
            }
            force
                || c.since.elapsed() >= CLOSING_MAX
                || c.unused_since.is_some_and(|t| t.elapsed() >= CLOSING_GRACE)
        }
        None => false,
    };
    if done && let Some(c) = closing.borrow_mut().take() {
        c.session.stop();
        let _ = c.reply.send(());
    }
}

/// Arrêt du flux entrant : immédiat, sauf en M1 (voir [`Closing`]).
fn begin_stop_incoming(
    metadata: &SharedMetadata,
    session: &SharedSession,
    graph: &RefCell<Graph>,
    closing: &SharedClosing,
    reply: mpsc::Sender<()>,
) {
    finish_closing(graph, closing, true);
    let Some(mut s) = session.borrow_mut().take() else {
        let _ = reply.send(());
        return;
    };
    s.restore(metadata.borrow().as_ref().map(|(_, m)| m));
    if s.redirects() {
        *closing.borrow_mut() = Some(Closing {
            session: s,
            since: Instant::now(),
            unused_since: None,
            reply,
        });
        // Vérifiée de nouveau à chaque retrait d'objet et par le minuteur.
        finish_closing(graph, closing, false);
    } else {
        s.stop();
        let _ = reply.send(());
    }
}

/// L'écouteur d'abord : il se retire en écrivant dans la métadonnée.
type SharedMetadata = Rc<RefCell<Option<(pw::metadata::MetadataListener, pw::metadata::Metadata)>>>;
type SharedSession = Rc<RefCell<Option<IncomingSession>>>;
/// Captures d'applications des écoutes, par numéro ; un numéro ne sert
/// qu'une fois (le nœud d'une capture arrêtée peut traîner un instant).
#[derive(Default)]
struct AppCaptures {
    next: u32,
    running: BTreeMap<u32, SubtitleCapture>,
}

type SharedSubtitles = Rc<RefCell<AppCaptures>>;

/// Relie les flux des applications capturées.
fn sync_subtitles(core: &pw::core::CoreRc, graph: &Graph, subtitles: &SharedSubtitles) {
    for c in subtitles.borrow_mut().running.values_mut() {
        c.sync(core, &graph.nodes, &graph.ports);
    }
}
type SharedMic = Rc<RefCell<Mics>>;

/// Emplacement d'un micro capturé.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MicSlot {
    /// Voix à traduire (sens sortant).
    Outgoing,
    /// Dictée, ouverte le temps d'un appui.
    Dictation,
    /// Sous-titres, voie « Moi ».
    Subtitles,
}

impl MicSlot {
    fn node_name(self) -> &'static str {
        match self {
            MicSlot::Outgoing => "voxbridge_mic_capture",
            MicSlot::Dictation => "voxbridge_dictation_capture",
            MicSlot::Subtitles => "voxbridge_subtitle_mic",
        }
    }
}

/// Micros capturés, indépendants l'un de l'autre.
#[derive(Default)]
struct Mics {
    outgoing: Option<MicCapture>,
    dictation: Option<MicCapture>,
    subtitles: Option<MicCapture>,
    /// Captures de l'enregistrement, par numéro.
    recording: BTreeMap<u32, MicCapture>,
    /// Numéro de la prochaine.
    next_recording: u32,
}

impl Mics {
    fn slot(&mut self, slot: MicSlot) -> &mut Option<MicCapture> {
        match slot {
            MicSlot::Outgoing => &mut self.outgoing,
            MicSlot::Dictation => &mut self.dictation,
            MicSlot::Subtitles => &mut self.subtitles,
        }
    }

    fn each(&mut self) -> impl Iterator<Item = &mut MicCapture> {
        self.outgoing
            .iter_mut()
            .chain(self.dictation.iter_mut())
            .chain(self.subtitles.iter_mut())
            .chain(self.recording.values_mut())
    }
}

/// Applique la session entrante à l'état courant du graphe.
fn sync_session(
    core: &pw::core::CoreRc,
    graph: &Graph,
    metadata: &SharedMetadata,
    session: &SharedSession,
) {
    if let Some(s) = session.borrow_mut().as_mut() {
        let meta = metadata.borrow();
        s.sync(
            core,
            &graph.nodes,
            &graph.ports,
            &graph.targets,
            meta.as_ref().map(|(_, m)| m),
        );
    }
}

/// Répond. Personne n'attend plus (délai de [`REPLY_TIMEOUT`] dépassé) : ce
/// qui vient d'être ouvert est rendu à l'appelant, pour le refermer.
fn answer<T>(
    reply: &mpsc::Sender<Result<T, AudioError>>,
    result: Result<T, AudioError>,
) -> Option<T> {
    match reply.send(result) {
        Err(mpsc::SendError(Ok(unclaimed))) => Some(unclaimed),
        _ => None,
    }
}

/// Défait les redirections et arrête la session entrante, s'il y en a une.
fn stop_session(metadata: &SharedMetadata, session: &SharedSession) {
    if let Some(mut s) = session.borrow_mut().take() {
        let meta = metadata.borrow();
        s.restore(meta.as_ref().map(|(_, m)| m));
        s.stop();
    }
}

/// Vrai si le graphe contient notre micro virtuel.
fn has_virtual_mic(graph: &Graph) -> bool {
    graph
        .nodes
        .values()
        .any(|n| n.name == VIRTUAL_MIC_NODE_NAME)
}

/// Le micro par défaut annoncé. Le nôtre, gardé après l'arrêt, peut l'être :
/// ce n'est jamais lui qu'on capture, le dernier vrai micro reste.
fn note_default_source(graph: &mut Graph, name: Option<String>) {
    if name.as_deref() != Some(VIRTUAL_MIC_NODE_NAME) {
        graph.default_source = name;
    }
}

fn run(
    rx: pw::channel::Receiver<Command>,
    ready: mpsc::Sender<Result<usize, AudioError>>,
    lost: Arc<AtomicBool>,
    virtual_mic_there: Arc<AtomicBool>,
) {
    pw::init();
    let setup = || -> Result<_, AudioError> {
        let mainloop = pw::main_loop::MainLoopRc::new(None)?;
        let context = pw::context::ContextRc::new(
            &mainloop,
            Some(properties! { *pw::keys::APP_NAME => OWN_APP_NAME }),
        )?;
        let core = context.connect_rc(None)?;
        let registry = core.get_registry_rc()?;
        Ok((mainloop, context, core, registry))
    };
    let (mainloop, _context, core, registry) = match setup() {
        Ok(v) => v,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    // Serveur redémarré ou planté : la connexion ne revient pas. On le signale
    // et la boucle s'arrête (les autres erreurs du core ne sont pas fatales).
    let _core_listener = core
        .add_listener_local()
        .error({
            let (lost, ml) = (lost.clone(), mainloop.clone());
            move |id, _seq, res, message| {
                if id == pw::core::PW_ID_CORE && res == CONNECTION_LOST {
                    eprintln!("PipeWire : connexion perdue ({message})");
                    lost.store(true, Ordering::Relaxed);
                    ml.quit();
                }
            }
        })
        .register();

    let graph: Rc<RefCell<Graph>> = Rc::default();
    let metadata: SharedMetadata = Rc::default();
    let session: SharedSession = Rc::default();
    let subtitles: SharedSubtitles = Rc::default();
    let closing: SharedClosing = Rc::default();
    let mic: SharedMic = Rc::default();
    let there = virtual_mic_there.clone();
    let (g, m, reg, core_r, sess, mic_r, subs) = (
        graph.clone(),
        metadata.clone(),
        registry.clone(),
        core.clone(),
        session.clone(),
        mic.clone(),
        subtitles.clone(),
    );
    let _registry_listener = registry
        .add_listener_local()
        .global(move |global| {
            let Some(props) = global.props else {
                return;
            };
            let get = |k: &str| props.get(k).unwrap_or_default().to_owned();
            match global.type_ {
                ObjectType::Node => {
                    let name = get("node.name");
                    for capture in mic_r.borrow_mut().each() {
                        capture.on_node_added(global.id, &name);
                    }
                    g.borrow_mut().nodes.insert(
                        global.id,
                        NodeInfo {
                            id: global.id,
                            class: get("media.class"),
                            name,
                            description: get("node.description"),
                            app: get("application.name"),
                            serial: get("object.serial"),
                        },
                    );
                    there.store(has_virtual_mic(&g.borrow()), Ordering::Relaxed);
                }
                ObjectType::Port => {
                    if let Ok(node) = get("node.id").parse() {
                        g.borrow_mut().ports.insert(
                            global.id,
                            PortInfo {
                                node,
                                output: get("port.direction") == "out",
                                monitor: get("port.monitor") == "true",
                                channel: get("audio.channel"),
                            },
                        );
                    }
                }
                ObjectType::Metadata if props.get("metadata.name") == Some("default") => {
                    let Ok(meta) = reg.bind::<pw::metadata::Metadata, _>(global) else {
                        return;
                    };
                    // Ses cibles arrivent par les événements qui suivent ; celles
                    // d'une précédente n'existent plus.
                    g.borrow_mut().targets.clear();
                    let g = g.clone();
                    let listener = meta
                        .add_listener_local()
                        .property(move |subject, key, kind, value| {
                            let mut graph = g.borrow_mut();
                            match key {
                                Some("default.audio.source") => {
                                    note_default_source(&mut graph, value.and_then(json_name));
                                }
                                Some("target.object") => match value {
                                    Some(v) => {
                                        let target = incoming::Target {
                                            kind: kind.map(str::to_owned),
                                            value: v.to_owned(),
                                        };
                                        graph.targets.insert(subject, target);
                                    }
                                    None => {
                                        graph.targets.remove(&subject);
                                    }
                                },
                                // Effacement de toutes les propriétés d'un sujet.
                                None => {
                                    graph.targets.remove(&subject);
                                }
                                _ => {}
                            }
                            0
                        })
                        .register();
                    // Nouvelle métadonnée (WirePlumber redémarré) : nos cibles
                    // posées dans la précédente sont perdues.
                    if let Some(s) = sess.borrow().as_ref() {
                        s.redirect_again(&meta);
                    }
                    *m.borrow_mut() = Some((listener, meta));
                }
                ObjectType::Link => {
                    if let Ok(input) = get("link.input.node").parse() {
                        g.borrow_mut().links.insert(global.id, input);
                    }
                    return;
                }
                _ => return,
            }
            sync_session(&core_r, &g.borrow(), &m, &sess);
            sync_subtitles(&core_r, &g.borrow(), &subs);
        })
        .global_remove({
            let there = virtual_mic_there.clone();
            let (g, sess, mic, m, core_r, closing, subs) = (
                graph.clone(),
                session.clone(),
                mic.clone(),
                metadata.clone(),
                core.clone(),
                closing.clone(),
                subtitles.clone(),
            );
            move |id| {
                {
                    let mut graph = g.borrow_mut();
                    graph.nodes.remove(&id);
                    graph.ports.remove(&id);
                    graph.links.remove(&id);
                    there.store(has_virtual_mic(&graph), Ordering::Relaxed);
                }
                // Une appli redirigée vient peut-être de quitter la sortie virtuelle.
                finish_closing(&g, &closing, false);
                if let Some(s) = sess.borrow_mut().as_mut() {
                    s.on_removed(id);
                }
                for c in subs.borrow_mut().running.values_mut() {
                    c.on_removed(id);
                }
                // Recompte les flux de l'appli (affichage) après un départ.
                sync_session(&core_r, &g.borrow(), &m, &sess);
                sync_subtitles(&core_r, &g.borrow(), &subs);
                for capture in mic.borrow_mut().each() {
                    capture.on_node_removed(id);
                }
            }
        })
        .register();
    // Deux allers-retours : objets globaux, puis propriétés des métadonnées liées.
    for _ in 0..2 {
        if let Err(e) = roundtrip(&mainloop, &core, &lost, REPLY_TIMEOUT) {
            let _ = ready.send(Err(e));
            return;
        }
    }

    // Redirections laissées par un voxbridge arrêté brutalement.
    let mut cleaned = 0;
    if let Some(stale) = incoming::stale_redirect() {
        let still_there = graph
            .borrow()
            .nodes
            .values()
            .any(|n| n.serial == stale.sink_serial);
        if let (false, Some((_, meta))) = (still_there, metadata.borrow().as_ref()) {
            cleaned = incoming::clean_stale_redirects(meta, &graph.borrow().targets, &stale);
        }
    }

    // Micro virtuel du sens sortant : créé au premier départ, gardé jusqu'à la
    // fermeture (le sens entrant vit dans `session`).
    let translated: Rc<RefCell<Option<VirtualMic>>> = Rc::default();
    // Lecture à voix haute, indépendante des deux sens de traduction.
    let speech: Rc<RefCell<Option<Keepalive>>> = Rc::default();
    let speech_c = speech.clone();
    let (ml, core_c, g, s, m, sess, mic_c, closing_c, subs_c) = (
        mainloop.clone(),
        core.clone(),
        graph.clone(),
        translated.clone(),
        metadata.clone(),
        session.clone(),
        mic.clone(),
        closing.clone(),
        subtitles.clone(),
    );
    let _attached = rx.attach(mainloop.loop_(), move |cmd| match cmd {
        Command::ListNodes(reply) => {
            let _ = reply.send(g.borrow().nodes.values().cloned().collect());
        }
        Command::DefaultSource(reply) => {
            let _ = reply.send(g.borrow().default_source.clone());
        }
        Command::StartMic {
            slot,
            target,
            rate,
            producer,
            reply,
        } => {
            let result = check_mic_target(&g.borrow(), &target).and_then(|()| {
                if mic_c.borrow_mut().slot(slot).is_some() {
                    return Err(AudioError::Refused(
                        tr!("audio-pw_thread.a_microphone_is_already_captured").into(),
                    ));
                }
                let target_id = g
                    .borrow()
                    .nodes
                    .values()
                    .find(|n| n.name == target)
                    .map(|n| n.id);
                let (capture, stats) = mic::start(
                    &core_c,
                    slot.node_name(),
                    &target,
                    target_id,
                    rate,
                    producer,
                )?;
                *mic_c.borrow_mut().slot(slot) = Some(capture);
                Ok(stats)
            });
            if answer(&reply, result).is_some() {
                *mic_c.borrow_mut().slot(slot) = None;
            }
        }
        Command::StartVirtualMic {
            consumer,
            rate,
            playout,
            reply,
        } => {
            let mut mic = s.borrow_mut();
            // Une seule source à la fois : le flux en cours la garde.
            let result = if mic.as_ref().is_some_and(VirtualMic::is_fed) {
                Err(AudioError::Refused(
                    tr!("audio-pw_thread.the_virtual_microphone_is_already_active").into(),
                ))
            } else {
                // Une autre fréquence demande un autre flux.
                let kept = mic.take().filter(|m| m.rate() == rate);
                kept.map_or_else(|| VirtualMic::new(&core_c, rate), Ok)
                    .map(|m| {
                        let counters = m.feed(consumer, playout);
                        *mic = Some(m);
                        counters
                    })
            };
            if answer(&reply, result).is_some()
                && let Some(mic) = mic.as_ref()
            {
                mic.mute();
            }
        }
        Command::StartIncoming {
            setup,
            engine_producer,
            translation_consumer,
            reply,
        } => {
            // Un arrêt inachevé : sa sortie virtuelle doit partir avant la nouvelle.
            finish_closing(&g, &closing_c, true);
            let result = if sess.borrow().is_some() {
                Err(AudioError::Refused(
                    tr!("audio-pw_thread.an_incoming_stream_is_already_active").into(),
                ))
            } else {
                IncomingSession::start(&core_c, setup, engine_producer, translation_consumer).map(
                    |(new_session, stats)| {
                        *sess.borrow_mut() = Some(new_session);
                        sync_session(&core_c, &g.borrow(), &m, &sess);
                        stats
                    },
                )
            };
            if answer(&reply, result).is_some() {
                begin_stop_incoming(&m, &sess, &g, &closing_c, mpsc::channel().0);
            }
        }
        Command::StartSpeech {
            consumer,
            rate,
            output,
            input_done,
            reply,
        } => {
            // L'ancienne lecture s'arrête avant que la nouvelle ne prenne son nom.
            *speech_c.borrow_mut() = None;
            let result = speech::start(&core_c, consumer, rate, output.as_deref(), input_done).map(
                |(keepalive, stats)| {
                    *speech_c.borrow_mut() = Some(keepalive);
                    stats
                },
            );
            if answer(&reply, result).is_some() {
                *speech_c.borrow_mut() = None;
            }
        }
        Command::StartAppCapture {
            app,
            rate,
            producer,
            reply,
        } => {
            let result = if app == OWN_APP_NAME {
                Err(AudioError::Refused(
                    tr!("audio-pw_thread.voxbridge_doesnt_capture_itself").into(),
                ))
            } else {
                let id = subs_c.borrow().next;
                subs_c.borrow_mut().next += 1;
                SubtitleCapture::start(&core_c, id, app, rate, producer).map(|(capture, stats)| {
                    subs_c.borrow_mut().running.insert(id, capture);
                    sync_subtitles(&core_c, &g.borrow(), &subs_c);
                    AppCapture { id, stats }
                })
            };
            if let Some(capture) = answer(&reply, result) {
                subs_c.borrow_mut().running.remove(&capture.id);
            }
        }
        Command::StopAppCapture(id, reply) => {
            subs_c.borrow_mut().running.remove(&id);
            let _ = reply.send(());
        }
        Command::StopSubtitleMic(reply) => {
            mic_c.borrow_mut().subtitles = None;
            let _ = reply.send(());
        }
        Command::StartRecordMic {
            target,
            rate,
            producer,
            reply,
        } => {
            let result = check_mic_target(&g.borrow(), &target).and_then(|()| {
                let target_id = g
                    .borrow()
                    .nodes
                    .values()
                    .find(|n| n.name == target)
                    .map(|n| n.id);
                let id = mic_c.borrow().next_recording;
                let (capture, _) = mic::start(
                    &core_c,
                    &format!("voxbridge_record_mic_{id}"),
                    &target,
                    target_id,
                    rate,
                    producer,
                )?;
                let mut mics = mic_c.borrow_mut();
                mics.next_recording += 1;
                mics.recording.insert(id, capture);
                Ok(id)
            });
            if let Some(id) = answer(&reply, result) {
                mic_c.borrow_mut().recording.remove(&id);
            }
        }
        Command::StopRecordMic(id, reply) => {
            mic_c.borrow_mut().recording.remove(&id);
            let _ = reply.send(());
        }
        Command::StopSpeech(reply) => {
            *speech_c.borrow_mut() = None;
            let _ = reply.send(());
        }
        Command::StopDictationMic(reply) => {
            mic_c.borrow_mut().dictation = None;
            let _ = reply.send(());
        }
        Command::StopOutgoing(reply) => {
            mic_c.borrow_mut().outgoing = None;
            if let Some(mic) = s.borrow().as_ref() {
                mic.mute();
            }
            let _ = reply.send(());
        }
        Command::StopIncoming(reply) => begin_stop_incoming(&m, &sess, &g, &closing_c, reply),
        Command::Quit => ml.quit(),
    });
    // Vérification de secours de l'arrêt différé (délai maximal).
    // Sert aussi à retenter la reconnexion du micro revenu.
    let closing_timer = mainloop.loop_().add_timer({
        let (g, c, m) = (graph.clone(), closing.clone(), mic.clone());
        move |_| {
            finish_closing(&g, &c, false);
            for capture in m.borrow_mut().each() {
                capture.retry_reconnect(Instant::now());
            }
        }
    });
    let _ = closing_timer.update_timer(Some(CLOSING_TICK), Some(CLOSING_TICK));
    if ready.send(Ok(cleaned)).is_err() {
        // [`PwThread::spawn`] n'a pas attendu : personne n'arrêterait ce fil.
        return;
    }
    mainloop.run();
    // Après `Quit` ou une perte de connexion : défaire ce qui resterait.
    finish_closing(&graph, &closing, true);
    stop_session(&metadata, &session);
    *mic.borrow_mut() = Mics::default();
    subtitles.borrow_mut().running.clear();
    *translated.borrow_mut() = None;
    // Serveur perdu : aucun retrait n'est annoncé, le micro n'est plus là.
    virtual_mic_there.store(false, Ordering::Relaxed);
    *speech.borrow_mut() = None;
    // Laisse partir les requêtes d'effacement des métadonnées avant de fermer.
    let _ = roundtrip(&mainloop, &core, &lost, LAST_REQUESTS);
}

/// Le micro capturé doit exister, être une source et ne pas être notre micro virtuel.
fn check_mic_target(graph: &Graph, target: &str) -> Result<(), AudioError> {
    if target == VIRTUAL_MIC_NODE_NAME {
        return Err(AudioError::Refused(tr!(
            "audio-pw_thread.is_voxbridges_virtual_microphone_capturing_it"
        )));
    }
    match graph.nodes.values().find(|n| n.name == target) {
        Some(n) if n.class.starts_with("Audio/Source") => Ok(()),
        Some(n) => {
            let class = &n.class;
            Err(AudioError::Refused(tr!(
                "audio-pw_thread.isnt_an_audio_source"
            )))
        }
        None => Err(AudioError::Refused(tr!(
            "audio-pw_thread.microphone_not_found"
        ))),
    }
}

/// Attend que le serveur ait traité les requêtes envoyées, `max` au plus ;
/// échoue aussi si la connexion est perdue (il ne répondra plus).
fn roundtrip(
    mainloop: &pw::main_loop::MainLoopRc,
    core: &pw::core::CoreRc,
    lost: &AtomicBool,
    max: Duration,
) -> Result<(), AudioError> {
    if lost.load(Ordering::Relaxed) {
        return Err(AudioError::Lost);
    }
    let done = Rc::new(std::cell::Cell::new(false));
    let pending = core.sync(0)?;
    let (d, ml) = (done.clone(), mainloop.clone());
    let _listener = core
        .add_listener_local()
        .done(move |id, seq| {
            if id == pw::core::PW_ID_CORE && seq == pending {
                d.set(true);
                ml.quit();
            }
        })
        .register();
    let late = Rc::new(std::cell::Cell::new(false));
    let timer = mainloop.loop_().add_timer({
        let (late, ml) = (late.clone(), mainloop.clone());
        move |_| {
            late.set(true);
            ml.quit();
        }
    });
    let _ = timer.update_timer(Some(max), None);
    while !done.get() {
        if lost.load(Ordering::Relaxed) {
            return Err(AudioError::Lost);
        }
        if late.get() {
            return Err(AudioError::ThreadGone);
        }
        mainloop.run();
    }
    Ok(())
}

/// Extrait `name` d'une valeur de métadonnée `{ "name": "…" }`.
fn json_name(value: &str) -> Option<String> {
    let rest = &value[value.find("\"name\"")? + 6..];
    let rest = &rest[rest.find('"')? + 1..];
    Some(rest[..rest.find('"')?].to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use voxbridge_core::config::OriginalMix;

    /// Une réponse que plus personne n'attend est rendue pour être défaite.
    #[test]
    fn an_answer_nobody_waits_for_comes_back() {
        let (reply, response) = mpsc::channel();
        assert_eq!(answer(&reply, Ok(1)), None);
        drop(response);
        assert_eq!(answer(&reply, Ok(2)), Some(2));
        assert_eq!(answer::<u8>(&reply, Err(AudioError::Lost)), None);
    }

    #[test]
    fn json_name_extracts_node_name() {
        assert_eq!(
            json_name(r#"{ "name": "alsa_input.pci-0000_00_1f.3.analog-stereo" }"#).as_deref(),
            Some("alsa_input.pci-0000_00_1f.3.analog-stereo")
        );
        assert_eq!(json_name(r#"{"name":"x"}"#).as_deref(), Some("x"));
        assert_eq!(json_name("{}"), None);
    }

    #[test]
    fn mic_target_checks() {
        let mut graph = Graph::default();
        for (id, class, name) in [
            (1, "Audio/Source", "alsa_input"),
            (2, "Audio/Sink", "alsa_output"),
            (3, "Audio/Source", VIRTUAL_MIC_NODE_NAME),
        ] {
            graph.nodes.insert(
                id,
                NodeInfo {
                    id,
                    class: class.into(),
                    name: name.into(),
                    ..Default::default()
                },
            );
        }
        assert!(check_mic_target(&graph, "alsa_input").is_ok());
        assert!(check_mic_target(&graph, "alsa_output").is_err());
        assert!(check_mic_target(&graph, VIRTUAL_MIC_NODE_NAME).is_err());
        assert!(check_mic_target(&graph, "absent").is_err());
    }

    /// Contre un serveur PipeWire (de préférence privé, `PIPEWIRE_RUNTIME_DIR`,
    /// avec `XDG_STATE_HOME` temporaire) :
    /// `cargo test -p voxbridge-audio-pw -- --ignored second_virtual_mic`
    #[test]
    #[ignore = "serveur PipeWire"]
    fn second_virtual_mic_is_refused() {
        let pw = PwThread::spawn().unwrap();
        let cfg = PlayoutConfig::from_ms(24_000, 100, 100, 300);
        let consumer = || rtrb::RingBuffer::<f32>::new(1_024).1;
        pw.start_virtual_mic(consumer(), 24_000, cfg).unwrap();
        assert!(matches!(
            pw.start_virtual_mic(consumer(), 24_000, cfg),
            Err(AudioError::Refused(_))
        ));
        pw.stop_outgoing().unwrap();
        // De nouveau possible après l'arrêt.
        pw.start_virtual_mic(consumer(), 24_000, cfg).unwrap();
        pw.stop_outgoing().unwrap();
    }

    #[test]
    fn our_mic_is_never_the_default_one() {
        let mut graph = Graph::default();
        note_default_source(&mut graph, Some("alsa_input".into()));
        note_default_source(&mut graph, Some(VIRTUAL_MIC_NODE_NAME.into()));
        assert_eq!(graph.default_source.as_deref(), Some("alsa_input"));
        note_default_source(&mut graph, None);
        assert_eq!(graph.default_source, None);
    }

    /// Arrêt puis relance : le même nœud, que l'appli d'appel ne quitte pas.
    /// Mêmes conditions que `second_virtual_mic_is_refused`.
    #[test]
    #[ignore = "serveur PipeWire"]
    fn virtual_mic_stays_after_stop() {
        let pw = PwThread::spawn().unwrap();
        let cfg = PlayoutConfig::from_ms(24_000, 100, 100, 300);
        let consumer = || rtrb::RingBuffer::<f32>::new(1_024).1;
        let node = || {
            std::thread::sleep(Duration::from_millis(300));
            let nodes = pw.list_nodes().unwrap();
            nodes
                .iter()
                .find(|n| n.name == VIRTUAL_MIC_NODE_NAME)
                .map(|n| n.id)
        };
        let there = pw.virtual_mic_flag();
        assert_eq!(node(), None);
        assert!(!there.load(Ordering::Relaxed));
        pw.start_virtual_mic(consumer(), 24_000, cfg).unwrap();
        let first = node();
        assert!(first.is_some() && there.load(Ordering::Relaxed));
        pw.stop_outgoing().unwrap();
        assert_eq!(node(), first, "retiré à l'arrêt");
        assert!(there.load(Ordering::Relaxed));
        pw.start_virtual_mic(consumer(), 24_000, cfg).unwrap();
        assert_eq!(node(), first, "recréé à la relance");
    }

    /// Réponse que plus personne n'attend (délai dépassé) : le micro est
    /// rendu muet, et le fil PipeWire tient toujours.
    #[test]
    #[ignore = "serveur PipeWire"]
    fn virtual_mic_nobody_waits_for_is_muted() {
        let pw = PwThread::spawn().unwrap();
        let cfg = PlayoutConfig::from_ms(24_000, 100, 100, 300);
        let consumer = || rtrb::RingBuffer::<f32>::new(1_024).1;
        let (reply, response) = mpsc::channel();
        drop(response);
        let command = Command::StartVirtualMic {
            consumer: consumer(),
            rate: 24_000,
            playout: cfg,
            reply,
        };
        assert!(pw.tx.send(command).is_ok());
        // Muet : un autre flux peut le prendre.
        pw.start_virtual_mic(consumer(), 24_000, cfg).unwrap();
        pw.stop_outgoing().unwrap();
    }

    /// Chaque flux ouvert puis fermé, plusieurs fois : rien n'écrit dans la
    /// mémoire d'un flux parti (`MALLOC_PERTURB_` le ferait planter). Demande
    /// une source `faux_micro` et une appli `essai-appli` qui joue.
    #[test]
    #[ignore = "serveur PipeWire"]
    fn every_stream_opens_and_closes_again_and_again() {
        let pw = PwThread::spawn().unwrap();
        let cfg = PlayoutConfig::from_ms(24_000, 100, 100, 300);
        let ring = || rtrb::RingBuffer::<f32>::new(48_000);
        let pause = || std::thread::sleep(Duration::from_millis(60));
        for round in 0..8 {
            let mic = pw.start_mic("faux_micro", 16_000, ring().0).unwrap();
            pw.start_dictation_mic("faux_micro", 16_000, ring().0)
                .unwrap();
            pw.start_subtitle_mic("faux_micro", 16_000, ring().0)
                .unwrap();
            let record = pw.start_record_mic("faux_micro", 48_000, ring().0).unwrap();
            let app = pw
                .start_app_capture("essai-appli", 16_000, ring().0)
                .unwrap();
            let done = Arc::new(AtomicBool::new(false));
            pw.start_speech(ring().1, 24_000, None, done).unwrap();
            // Une autre fréquence demande un autre micro virtuel.
            pw.start_virtual_mic(ring().1, 24_000 + 1_000 * (round % 2), cfg)
                .unwrap();
            let mode =
                [OriginalMix::Ducked { level: 0.2 }, OriginalMix::Unchanged][round as usize % 2];
            let setup = IncomingSetup {
                app: "essai-appli".into(),
                output: None,
                mode,
                engine_rate: 16_000,
                translation_rate: 24_000,
                playout: cfg,
            };
            pw.start_incoming(setup, Some(ring().0), ring().1).unwrap();
            for _ in 0..5 {
                pause();
            }
            assert!(mic.frames.load(Ordering::Relaxed) > 0, "micro muet");
            assert!(
                app.stats.capture.frames.load(Ordering::Relaxed) > 0,
                "appli muette"
            );
            pw.stop_incoming().unwrap().wait().unwrap();
            pw.stop_outgoing().unwrap();
            pw.stop_dictation_mic().unwrap();
            pw.stop_subtitle_mic().unwrap();
            pw.stop_record_mic(record).unwrap();
            pw.stop_app_capture(app.id).unwrap();
            pw.stop_speech().unwrap();
        }
    }

    /// Un serveur qui ne répond plus ne retient pas la fermeture.
    #[test]
    #[ignore = "serveur PipeWire à part, son numéro dans VOXBRIDGE_PW_PID"]
    fn a_frozen_server_does_not_hold_the_exit() {
        let server = std::env::var("VOXBRIDGE_PW_PID").expect("VOXBRIDGE_PW_PID");
        let signal = |name: &str| {
            let sent = std::process::Command::new("kill")
                .args([name, &server])
                .status();
            assert!(sent.unwrap().success());
        };
        let pw = PwThread::spawn().unwrap();
        signal("-STOP");
        let closing = Instant::now();
        drop(pw);
        let took = closing.elapsed();
        signal("-CONT");
        assert!(took < Duration::from_secs(2), "{took:?}");
    }

    #[test]
    fn own_streams_are_not_foreign_apps() {
        let stream = |app: &str| NodeInfo {
            class: "Stream/Output/Audio".into(),
            app: app.into(),
            ..Default::default()
        };
        assert!(stream("Firefox").is_foreign_app_stream());
        assert!(!stream(OWN_APP_NAME).is_foreign_app_stream());
    }
}
