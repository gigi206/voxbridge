//! Thread dédié qui possède la boucle PipeWire (ses objets ne sont pas
//! `Send`) ; le reste de l'appli le pilote par des commandes.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use pipewire as pw;
use pw::context::ContextRc;
use pw::core::{CoreRc, Listener};
use pw::main_loop::MainLoopRc;
use pw::properties::properties;
use pw::registry::RegistryRc;
use voxbridge_core::config::OWN_APP_NAME;
use voxbridge_core::i18n::tr;
use voxbridge_core::playout::PlayoutConfig;

use crate::app_capture::AppCaptureStats;
use crate::defaults::Defaults;
use crate::graph::NodeInfo;
use crate::incoming::{IncomingSetup, IncomingStats};
use crate::mic::CaptureStats;
use crate::speech::SpeechStats;
use crate::state::{Loop, MicSlot};
use crate::virtual_mic::PlayoutCounters;

const REPLY_TIMEOUT: Duration = Duration::from_secs(5);
/// Attente des dernières requêtes à la fermeture : un serveur bloqué ne la
/// retient pas.
const LAST_REQUESTS: Duration = Duration::from_secs(1);
/// Vérifications régulières ([`Loop::on_tick`]).
const TICK: Duration = Duration::from_millis(100);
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

pub(crate) enum Command {
    ListNodes(mpsc::Sender<Vec<NodeInfo>>),
    DefaultSource(mpsc::Sender<Option<String>>),
    DefaultSourceNow(mpsc::Sender<Option<String>>),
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
    StopMic(MicSlot, mpsc::Sender<()>),
    StartRecordMic {
        target: String,
        rate: u32,
        producer: rtrb::Producer<f32>,
        reply: mpsc::Sender<Result<RecordMic, AudioError>>,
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

/// Micro pris pour l'enregistrement : son numéro (pour le rendre) et ses
/// compteurs.
#[derive(Clone)]
pub struct RecordMic {
    pub id: u32,
    pub stats: Arc<CaptureStats>,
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
    /// jamais notre micro virtuel. Tel qu'annoncé, pour l'afficher : un
    /// changement a pu se perdre (voir [`Self::default_source_now`]).
    pub fn default_source(&self) -> Result<Option<String>, AudioError> {
        self.request(Command::DefaultSource)
    }

    /// Le micro par défaut relu auprès du serveur, avant de l'écouter.
    pub fn default_source_now(&self) -> Result<Option<String>, AudioError> {
        self.request(Command::DefaultSourceNow)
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
        self.request(|reply| Command::StopMic(MicSlot::Dictation, reply))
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
        self.request(|reply| Command::StopMic(MicSlot::Subtitles, reply))
    }

    /// Capture un micro pour l'enregistrement, à côté de ceux qui l'écoutent
    /// déjà ; autant qu'il en faut, chacun rendu par son numéro.
    pub fn start_record_mic(
        &self,
        target: &str,
        rate: u32,
        producer: rtrb::Producer<f32>,
    ) -> Result<RecordMic, AudioError> {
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

fn run(
    rx: pw::channel::Receiver<Command>,
    ready: mpsc::Sender<Result<usize, AudioError>>,
    lost: Arc<AtomicBool>,
    virtual_mic_there: Arc<AtomicBool>,
) {
    pw::init();
    let pipewire = match PipeWire::connect() {
        Ok(connected) => connected,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let (mainloop, cores, registry) = (&pipewire.mainloop, &pipewire.cores, &pipewire.registry);
    let watch = &cores.watch;
    let _lost_listeners =
        [watch, &cores.streams].map(|core| watch_connection(core, mainloop, &lost));
    let defaults = Defaults::new(watch.clone(), registry.clone());
    let state = Loop::new(cores.clone(), defaults, virtual_mic_there);
    let state = Rc::new(RefCell::new(state));
    let _registry_listener = registry
        .add_listener_local()
        .global({
            let state = state.clone();
            move |global| state.borrow_mut().on_global(global)
        })
        .global_remove({
            let state = state.clone();
            move |id| state.borrow_mut().on_removed(id)
        })
        .register();
    let _done_listener = watch
        .add_listener_local()
        .done({
            let state = state.clone();
            move |id, seq| {
                if id == pw::core::PW_ID_CORE {
                    state.borrow_mut().on_done(seq);
                }
            }
        })
        .register();
    // Deux allers-retours : objets globaux, puis propriétés des métadonnées liées.
    for _ in 0..2 {
        if let Err(e) = roundtrip(mainloop, watch, &lost, REPLY_TIMEOUT) {
            let _ = ready.send(Err(e));
            return;
        }
    }
    let cleaned = state.borrow().clean_stale();
    let _attached = rx.attach(mainloop.loop_(), {
        let (state, mainloop) = (state.clone(), mainloop.clone());
        move |command| {
            if state.borrow_mut().on_command(command).is_break() {
                mainloop.quit();
            }
        }
    });
    let timer = mainloop.loop_().add_timer({
        let state = state.clone();
        move |_| state.borrow_mut().on_tick()
    });
    let _ = timer.update_timer(Some(TICK), Some(TICK));
    // Refusé : [`PwThread::spawn`] n'a pas attendu, personne n'arrêterait ce fil.
    if ready.send(Ok(cleaned)).is_ok() {
        mainloop.run();
        state.borrow_mut().give_back();
    }
    // Laisse partir ce qui s'écrit dans la métadonnée avant de retirer notre
    // sortie et de fermer : les deux connexions n'ont pas d'ordre entre elles.
    let _ = roundtrip(mainloop, watch, &lost, LAST_REQUESTS);
    state.borrow_mut().shut_down();
}

/// Nos deux connexions au serveur, sur la même boucle.
#[derive(Clone)]
pub(crate) struct Connections {
    /// Porte nos flux.
    pub streams: CoreRc,
    /// Regarde le registre et la métadonnée `default`, et demande les liens
    /// vers les applis ; aucun de nos nœuds.
    ///
    /// Un lien cite deux ports par leur numéro, et le serveur refuse ceux que
    /// la connexion n'a pas vus naître (« unknown output port ») : il faut celle
    /// du registre.
    ///
    /// Se brancher sur la métadonnée suspend toute la connexion jusqu'à la
    /// réponse de WirePlumber (`global_bind` de `module-metadata/metadata.c`),
    /// lui-même suspendu quand il règle un nœud jusqu'à la réponse de celui-ci
    /// (`node_set_param` d'`impl-node.c`). Sur la connexion d'un de nos flux,
    /// chacun attendrait l'autre, et tout le son de l'ordinateur avec eux.
    pub watch: CoreRc,
}

struct PipeWire {
    mainloop: MainLoopRc,
    cores: Connections,
    registry: RegistryRc,
    /// À garder tant qu'elles servent.
    _context: ContextRc,
}

impl PipeWire {
    fn connect() -> Result<Self, AudioError> {
        let mainloop = MainLoopRc::new(None)?;
        let properties = properties! { *pw::keys::APP_NAME => OWN_APP_NAME };
        let context = ContextRc::new(&mainloop, Some(properties))?;
        let watch = context.connect_rc(None)?;
        let registry = watch.get_registry_rc()?;
        let streams = context.connect_rc(None)?;
        Ok(Self {
            mainloop,
            cores: Connections { streams, watch },
            registry,
            _context: context,
        })
    }
}

/// Serveur redémarré ou planté : la connexion ne revient pas. `lost` le dit et
/// la boucle s'arrête (les autres erreurs du core ne sont pas fatales).
fn watch_connection(core: &CoreRc, mainloop: &MainLoopRc, lost: &Arc<AtomicBool>) -> Listener {
    let (lost, mainloop) = (lost.clone(), mainloop.clone());
    core.add_listener_local()
        .error(move |id, _seq, res, message| {
            if id == pw::core::PW_ID_CORE && res == CONNECTION_LOST {
                if !lost.swap(true, Ordering::Relaxed) {
                    eprintln!("PipeWire : connexion perdue ({message})");
                }
                mainloop.quit();
            }
        })
        .register()
}

/// Attend que le serveur ait traité les requêtes envoyées, `max` au plus ;
/// échoue aussi si la connexion est perdue (il ne répondra plus). La boucle
/// tourne : aucun emprunt de l'état ne doit être tenu ici.
fn roundtrip(
    mainloop: &MainLoopRc,
    core: &CoreRc,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::incoming::REDIRECT_SINK;
    use voxbridge_core::config::{OriginalMix, VIRTUAL_MIC_NODE_NAME};

    fn output_of(program: &str, args: &[&str]) -> String {
        let out = std::process::Command::new(program)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{program} {args:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    fn pactl(args: &[&str]) -> String {
        output_of("pactl", args)
    }

    /// Numéro de chaque flux de l'appli `name`, et nom de la sortie où il joue.
    fn streams_of(name: &str) -> Vec<(String, String)> {
        let list = output_of("env", &["LC_ALL=C", "pactl", "list", "sink-inputs"]);
        let app = format!("application.name = \"{name}\"");
        let sinks = pactl(&["list", "short", "sinks"]);
        let placed = |stream: &str| {
            let id = stream.lines().next()?.rsplit('#').next()?;
            let sink = stream
                .lines()
                .find_map(|l| l.trim().strip_prefix("Sink: "))?;
            let named = sinks.lines().find_map(|l| {
                let mut fields = l.split('\t');
                (fields.next()? == sink).then(|| fields.next().unwrap().to_owned())
            });
            Some((id.to_owned(), named.unwrap_or_default()))
        };
        let streams = list.split("\n\n").filter(|s| s.contains(&app));
        streams.filter_map(placed).collect()
    }

    /// Le premier flux de l'appli `name`.
    fn stream_of(name: &str) -> Option<(String, String)> {
        streams_of(name).into_iter().next()
    }

    /// Attend que l'appli `name` joue sur `sink`, par tous ses flux.
    fn wait_on(name: &str, sink: &str) {
        for _ in 0..50 {
            let streams = streams_of(name);
            if !streams.is_empty() && streams.iter().all(|(_, on)| on == sink) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("{:?}, et non « {sink} »", streams_of(name));
    }

    /// Envoie l'appli `name` sur `sink`, comme un mélangeur. Redemandé tant que
    /// rien ne bouge : pendant que d'autres programmes se branchent, `pactl`
    /// réussit parfois sans effet.
    fn move_to(name: &str, sink: &str) {
        for _ in 0..5 {
            let (id, _) = stream_of(name).unwrap();
            pactl(&["move-sink-input", &id, sink]);
            for _ in 0..10 {
                if stream_of(name).is_some_and(|(_, on)| on == sink) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        panic!("{:?}, pas déplacée sur « {sink} »", streams_of(name));
    }

    /// Un son de l'appli `essai-video`, jusqu'à ce qu'on le lâche.
    struct Video(std::process::Child);

    const VIDEO: &str = "essai-video";

    impl Video {
        /// Ouvert, et vu du serveur ; muet.
        fn play() -> Self {
            Self::of("/dev/zero")
        }

        /// Du bruit, pour savoir s'il est entendu.
        fn noise() -> Self {
            Self::of("/dev/urandom")
        }

        fn of(samples: &str) -> Self {
            let before = streams_of(VIDEO).len();
            let video = Self::spawn(samples);
            while streams_of(VIDEO).len() == before {
                std::thread::sleep(Duration::from_millis(100));
            }
            video
        }

        /// Sans attendre que le serveur le voie.
        fn spawn(samples: &str) -> Self {
            let props = format!("{{ application.name={VIDEO} }}");
            let mut play = std::process::Command::new("pw-play");
            Self(play.args(["-P", &props, "--raw", samples]).spawn().unwrap())
        }

        /// Ouvert, puis envoyé par l'utilisateur sur `autre_sortie`.
        fn placed() -> Self {
            let video = Self::play();
            move_to(VIDEO, "autre_sortie");
            video
        }
    }

    impl Drop for Video {
        fn drop(&mut self) {
            let before = streams_of(VIDEO).len();
            let _ = self.0.kill();
            let _ = self.0.wait();
            while streams_of(VIDEO).len() == before {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }

    /// La prochaine vidéo joue sur `autre_sortie`, et y reste, sans qu'on l'y
    /// replace.
    fn next_video_keeps_its_output() {
        let _next = Video::play();
        wait_on(VIDEO, "autre_sortie");
        std::thread::sleep(Duration::from_millis(1_500));
        wait_on(VIDEO, "autre_sortie");
    }

    /// Pendant `during`, des programmes se branchent sans cesse sur la
    /// métadonnée : le serveur n'annonce alors plus tout à voxbridge.
    fn among_newcomers(during: impl FnOnce()) {
        struct Leave<'a>(&'a AtomicBool);
        impl Drop for Leave<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Relaxed);
            }
        }
        let done = AtomicBool::new(false);
        std::thread::scope(|s| {
            for _ in 0..2 {
                s.spawn(|| {
                    while !done.load(Ordering::Relaxed) {
                        output_of("pw-metadata", &["0"]);
                    }
                });
            }
            let _leave = Leave(&done);
            during();
        });
    }

    const DUCKED: OriginalMix = OriginalMix::Ducked { level: 0.2 };

    /// Traduit l'appli `app`.
    fn translate(pw: &PwThread, app: &str, mode: OriginalMix) {
        let ring = || rtrb::RingBuffer::<f32>::new(48_000);
        translate_for(pw, app, mode, ring().0);
    }

    /// Le son de l'appli part vers `engine`.
    fn translate_for(pw: &PwThread, app: &str, mode: OriginalMix, engine: rtrb::Producer<f32>) {
        let setup = IncomingSetup {
            app: app.into(),
            output: None,
            mode,
            engine_rate: 16_000,
            translation_rate: 24_000,
            playout: PlayoutConfig::from_ms(24_000, 100, 100, 300),
        };
        let translation = rtrb::RingBuffer::new(48_000).1;
        pw.start_incoming(setup, Some(engine), translation).unwrap();
    }

    /// Du son arrive, dans les trois secondes.
    fn hears(sound: &mut rtrb::Consumer<f32>) -> bool {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(3) {
            while let Ok(sample) = sound.pop() {
                if sample != 0.0 {
                    return true;
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    /// Une appli ouverte après le départ est entendue, et chaque vidéo suivante
    /// aussi : par une écoute, et par la traduction dans chaque mode.
    #[test]
    #[ignore = "serveur PipeWire et WirePlumber à part"]
    fn an_app_opened_after_the_start_is_heard() {
        let ring = || rtrb::RingBuffer::<f32>::new(16_000 * 10);
        let pw = PwThread::spawn().unwrap();
        let (producer, mut listening) = ring();
        let capture = pw.start_app_capture(VIDEO, 16_000, producer).unwrap();
        let modes = [DUCKED, OriginalMix::Muted, OriginalMix::Unchanged];
        let mut deaf = Vec::new();
        for mode in modes {
            let (producer, mut engine) = ring();
            translate_for(&pw, VIDEO, mode, producer);
            for video in 0..3 {
                let open = Video::noise();
                for (who, sound) in [("écoute", &mut listening), ("moteur", &mut engine)] {
                    if !hears(sound) {
                        deaf.push(format!("{who}, {mode:?}, vidéo {video}"));
                    }
                }
                assert_eq!(capture.stats.app_streams.load(Ordering::Relaxed), 1);
                drop(open);
                // Ce qui était en route arrive, puis plus rien.
                std::thread::sleep(Duration::from_millis(500));
                for sound in [&mut listening, &mut engine] {
                    while sound.pop().is_ok() {}
                }
            }
            pw.stop_incoming().unwrap().wait().unwrap();
        }
        assert_eq!(deaf, Vec::<String>::new());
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

    /// Un micro qui part et revient sans cesse (casque sans fil en limite de
    /// portée) n'est jamais remplacé par celui par défaut, et s'entend à son
    /// retour. Demande `faux_micro`, micro par défaut.
    #[test]
    #[ignore = "serveur PipeWire"]
    fn a_microphone_that_comes_and_goes_is_never_replaced() {
        let ms = Duration::from_millis;
        let plug = || {
            let sink = ["media.class=Audio/Source/Virtual", "sink_name=mic_essai"];
            pactl(&[&["load-module", "module-null-sink"], &sink[..]].concat())
        };
        let unplug = |module: &str| pactl(&["unload-module", module.trim()]);
        let module = plug();
        std::thread::sleep(ms(500));
        let pw = PwThread::spawn().unwrap();
        assert_eq!(pw.default_source().unwrap().as_deref(), Some("faux_micro"));
        let (producer, _input) = rtrb::RingBuffer::<f32>::new(16_000);
        let stats = pw.start_mic("mic_essai", 16_000, producer).unwrap();
        let done = AtomicBool::new(false);
        // Ce qui entre dans notre capture (`pw-link -l` : sous chaque port, ses
        // liens).
        let watch = || {
            let mut replaced = false;
            while !done.load(Ordering::Relaxed) {
                let ports = output_of("pw-link", &["-l"]);
                let mut port = "";
                for line in ports.lines() {
                    if !line.starts_with(' ') {
                        port = line;
                    } else if port.starts_with("voxbridge_mic_capture:") {
                        replaced |= line.contains("faux_micro");
                    }
                }
                std::thread::sleep(ms(4));
            }
            replaced
        };
        let replaced = std::thread::scope(|s| {
            let watch = s.spawn(watch);
            unplug(&module);
            for i in 0..40 {
                std::thread::sleep(ms(30 + 10 * (i % 7)));
                let module = plug();
                std::thread::sleep(ms(3 * (i % 25)));
                unplug(&module);
            }
            done.store(true, Ordering::Relaxed);
            watch.join().unwrap()
        });
        assert!(!replaced, "le micro par défaut a été écouté");
        let module = plug();
        std::thread::sleep(ms(1000));
        let before = stats.frames.load(Ordering::Relaxed);
        std::thread::sleep(ms(500));
        assert!(stats.frames.load(Ordering::Relaxed) > before, "micro muet");
        unplug(&module);
    }

    /// À l'arrêt, l'appli traduite retrouve sa sortie ; envoyée ailleurs
    /// entre-temps par un mélangeur (`pactl`, comme pavucontrol), elle y reste.
    /// Demande une appli `essai-appli` qui joue.
    #[test]
    #[ignore = "serveur PipeWire"]
    fn an_app_moved_during_the_translation_stays_there() {
        const APP: &str = "essai-appli";
        let app = || stream_of(APP).expect("appli muette");
        let wait = |sink: &str| wait_on(APP, sink);
        let pw = PwThread::spawn().unwrap();
        let start = || translate(&pw, APP, DUCKED);
        let module = pactl(&["load-module", "module-null-sink", "sink_name=autre_sortie"]);
        let before = app().1;
        // Arrêtée aussitôt lancée, ou une fois redirigée : elle revient.
        start();
        pw.stop_incoming().unwrap().wait().unwrap();
        std::thread::sleep(Duration::from_secs(1));
        wait(&before);
        start();
        wait(REDIRECT_SINK);
        pw.stop_incoming().unwrap().wait().unwrap();
        wait(&before);
        // Déplacée pendant la traduction, d'une sortie déjà choisie : elle reste
        // où elle est.
        pactl(&["move-sink-input", &app().0, &before]);
        start();
        wait(REDIRECT_SINK);
        move_to(APP, "autre_sortie");
        // Le temps d'aller cliquer sur Arrêter : un déplacement qui n'a pas été
        // annoncé se voit un peu après, aux branchements.
        std::thread::sleep(Duration::from_millis(500));
        pw.stop_incoming().unwrap().wait().unwrap();
        std::thread::sleep(Duration::from_secs(1));
        let after = app().1;
        pactl(&["move-sink-input", &app().0, &before]);
        pactl(&["unload-module", module.trim()]);
        assert_eq!(after, "autre_sortie");
    }

    /// Une appli envoyée sur une sortie à elle la retrouve après la traduction,
    /// que sa vidéo dure, soit rouverte pendant, ne commence qu'après le départ
    /// ou finisse avant l'arrêt ; et elle est toujours redirigée entre-temps.
    #[test]
    #[ignore = "serveur PipeWire"]
    fn an_app_finds_its_own_output_again_whenever_its_streams_come_and_go() {
        let module = pactl(&["load-module", "module-null-sink", "sink_name=autre_sortie"]);
        let pw = PwThread::spawn().unwrap();
        let stop = || pw.stop_incoming().unwrap().wait().unwrap();
        for (before, after) in [(true, true), (true, false), (false, true)] {
            for reopened in [false, true] {
                println!(
                    "vidéo avant le départ : {before}, à l'arrêt : {after}, rouverte : {reopened}"
                );
                let mut video = Video::placed();
                if !before {
                    drop(video);
                    translate(&pw, VIDEO, DUCKED);
                    video = Video::play();
                } else {
                    translate(&pw, VIDEO, DUCKED);
                }
                wait_on(VIDEO, REDIRECT_SINK);
                if reopened {
                    drop(video);
                    video = Video::play();
                    wait_on(VIDEO, REDIRECT_SINK);
                }
                if after {
                    stop();
                    wait_on(VIDEO, "autre_sortie");
                    drop(video);
                } else {
                    drop(video);
                    stop();
                }
                next_video_keeps_its_output();
            }
        }
        pactl(&["unload-module", module.trim()]);
    }

    /// De même quand le serveur n'annonce pas tout : la vidéo est traduite,
    /// retrouve sa sortie après, et reste où l'utilisateur l'envoie pendant.
    #[test]
    #[ignore = "serveur PipeWire et WirePlumber à part"]
    fn an_app_is_followed_even_when_changes_are_not_announced() {
        let sink = |name: &str| {
            let name = format!("sink_name={name}");
            pactl(&["load-module", "module-null-sink", &name])
        };
        let modules = [sink("autre_sortie"), sink("troisieme_sortie")];
        let pw = PwThread::spawn().unwrap();
        let stop = || pw.stop_incoming().unwrap().wait().unwrap();
        among_newcomers(|| {
            for round in 0..20 {
                let (reopened, moved) = (round % 2 == 0, round % 4 > 1);
                println!("tour {round}, vidéo rouverte : {reopened}, déplacée : {moved}");
                let mut video = Video::placed();
                if reopened {
                    drop(video);
                    translate(&pw, VIDEO, DUCKED);
                    video = Video::play();
                } else {
                    translate(&pw, VIDEO, DUCKED);
                }
                wait_on(VIDEO, REDIRECT_SINK);
                if !moved {
                    stop();
                    wait_on(VIDEO, "autre_sortie");
                } else {
                    // Plus tard : une sortie posée à l'arrivée de la vidéo est
                    // celle que WirePlumber avait retenue.
                    std::thread::sleep(Duration::from_secs(1));
                    move_to(VIDEO, "troisieme_sortie");
                    std::thread::sleep(Duration::from_millis(500));
                    stop();
                    wait_on(VIDEO, "troisieme_sortie");
                }
                drop(video);
            }
        });
        for module in modules {
            pactl(&["unload-module", module.trim()]);
        }
    }

    /// Le micro par défaut relu avant de l'écouter est le bon, même si son
    /// changement n'a pas été annoncé. Demande `faux_micro`.
    #[test]
    #[ignore = "serveur PipeWire et WirePlumber à part"]
    fn the_default_microphone_is_known_even_when_not_announced() {
        let source = ["media.class=Audio/Source/Virtual", "sink_name=mic_essai"];
        let module = pactl(&[&["load-module", "module-null-sink"], &source[..]].concat());
        let pw = PwThread::spawn().unwrap();
        among_newcomers(|| {
            for round in 0..40 {
                let chosen = ["mic_essai", "faux_micro"][round % 2];
                default_source_becomes(chosen);
                std::thread::sleep(Duration::from_millis(200));
                let known = pw.default_source_now().unwrap();
                assert_eq!(known.as_deref(), Some(chosen), "tour {round}");
            }
        });
        pactl(&["unload-module", module.trim()]);
    }

    fn default_source_becomes(name: &str) {
        pactl(&["set-default-source", name]);
        while pactl(&["get-default-source"]).trim() != name {
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// WirePlumber de l'essai, que `scripts/essais_isoles.sh` relance quand il
    /// s'arrête.
    fn signal_wireplumber(signal: &str) {
        let file = std::env::var("VOXBRIDGE_WP_PID_FILE").expect("VOXBRIDGE_WP_PID_FILE");
        let pid = std::fs::read_to_string(file).unwrap();
        let mut kill = std::process::Command::new("kill");
        assert!(kill.args([signal, pid.trim()]).status().unwrap().success());
    }

    /// WirePlumber redémarré pendant une traduction : l'appli reste traduite,
    /// retrouve sa sortie après, et le micro par défaut reste connu.
    #[test]
    #[ignore = "serveur PipeWire et WirePlumber à part, VOXBRIDGE_WP_PID_FILE"]
    fn a_translation_outlives_wireplumber() {
        let module = pactl(&["load-module", "module-null-sink", "sink_name=autre_sortie"]);
        let pw = PwThread::spawn().unwrap();
        for round in 0..3 {
            println!("tour {round}");
            let video = Video::placed();
            translate(&pw, VIDEO, DUCKED);
            wait_on(VIDEO, REDIRECT_SINK);
            signal_wireplumber("-TERM");
            let stopped = Instant::now();
            while stopped.elapsed() < Duration::from_secs(3) {
                let known = pw.default_source().unwrap();
                assert_eq!(known.as_deref(), Some("faux_micro"));
                std::thread::sleep(Duration::from_millis(2));
            }
            wait_on(VIDEO, REDIRECT_SINK);
            pw.stop_incoming().unwrap().wait().unwrap();
            wait_on(VIDEO, "autre_sortie");
            drop(video);
        }
        pactl(&["unload-module", module.trim()]);
    }

    /// Une appli que l'utilisateur a envoyée ailleurs pendant la traduction n'y
    /// est pas ramenée quand WirePlumber redémarre, ni à l'arrêt : WirePlumber
    /// repose lui-même ce choix par-dessus notre redirection.
    #[test]
    #[ignore = "serveur PipeWire et WirePlumber à part, VOXBRIDGE_WP_PID_FILE"]
    fn an_app_moved_during_the_translation_outlives_wireplumber() {
        let modules = ["autre_sortie", "troisieme_sortie"].map(|name| {
            pactl(&[
                "load-module",
                "module-null-sink",
                &format!("sink_name={name}"),
            ])
        });
        let pw = PwThread::spawn().unwrap();
        let _video = Video::placed();
        translate(&pw, VIDEO, DUCKED);
        wait_on(VIDEO, REDIRECT_SINK);
        // Passé ce délai, c'est un choix de l'utilisateur.
        std::thread::sleep(Duration::from_millis(1_500));
        move_to(VIDEO, "troisieme_sortie");
        // WirePlumber n'écrit ce choix qu'au bout d'une seconde.
        std::thread::sleep(Duration::from_millis(1_500));
        signal_wireplumber("-TERM");
        std::thread::sleep(Duration::from_secs(4));
        let restarted = stream_of(VIDEO).unwrap().1;
        pw.stop_incoming().unwrap().wait().unwrap();
        std::thread::sleep(Duration::from_secs(1));
        let stopped = stream_of(VIDEO).unwrap().1;
        for module in modules {
            pactl(&["unload-module", module.trim()]);
        }
        let there = "troisieme_sortie".to_owned();
        assert_eq!((restarted, stopped), (there.clone(), there));
    }

    /// WirePlumber qui ne répond plus ne fige pas celui qui demande le micro.
    #[test]
    #[ignore = "serveur PipeWire et WirePlumber à part, VOXBRIDGE_WP_PID_FILE"]
    fn a_frozen_wireplumber_does_not_hold_the_microphone() {
        let pw = PwThread::spawn().unwrap();
        signal_wireplumber("-STOP");
        let asked = Instant::now();
        let known = [(); 2].map(|()| pw.default_source_now());
        let took = asked.elapsed();
        signal_wireplumber("-CONT");
        for known in known {
            assert_eq!(known.unwrap().as_deref(), Some("faux_micro"));
        }
        assert!(took < Duration::from_secs(1), "{took:?}");
        // Il répond de nouveau : un autre micro par défaut est vu.
        let source = ["media.class=Audio/Source/Virtual", "sink_name=mic_essai"];
        let module = pactl(&[&["load-module", "module-null-sink"], &source[..]].concat());
        default_source_becomes("mic_essai");
        let known = pw.default_source_now().unwrap();
        default_source_becomes("faux_micro");
        pactl(&["unload-module", module.trim()]);
        assert_eq!(known.as_deref(), Some("mic_essai"));
    }

    /// WirePlumber qui ne répond plus retarde le lien vers une appli qui
    /// s'ouvre, sans le perdre.
    #[test]
    #[ignore = "serveur PipeWire et WirePlumber à part, VOXBRIDGE_WP_PID_FILE"]
    fn an_app_opened_while_wireplumber_is_frozen_is_heard_after() {
        let pw = PwThread::spawn().unwrap();
        let (producer, mut sound) = rtrb::RingBuffer::new(16_000 * 10);
        pw.start_app_capture(VIDEO, 16_000, producer).unwrap();
        signal_wireplumber("-STOP");
        let asked = Instant::now();
        let known = pw.default_source_now();
        let _app = Video::spawn("/dev/urandom");
        std::thread::sleep(Duration::from_secs(1));
        let still_answers = pw.default_source();
        let took = asked.elapsed();
        signal_wireplumber("-CONT");
        for known in [known, still_answers] {
            assert_eq!(known.unwrap().as_deref(), Some("faux_micro"));
        }
        assert!(took < Duration::from_secs(2), "{took:?}");
        assert!(hears(&mut sound));
    }

    /// Relancée avant que l'ancienne sortie virtuelle ne soit partie, la
    /// traduction envoie l'appli dans la nouvelle.
    #[test]
    #[ignore = "serveur PipeWire et WirePlumber à part"]
    fn a_translation_restarted_at_once_gets_the_app_again() {
        let module = pactl(&["load-module", "module-null-sink", "sink_name=autre_sortie"]);
        let pw = PwThread::spawn().unwrap();
        let video = Video::placed();
        translate(&pw, VIDEO, DUCKED);
        for round in 0..10 {
            println!("tour {round}");
            wait_on(VIDEO, REDIRECT_SINK);
            let _stopping = pw.stop_incoming().unwrap();
            translate(&pw, VIDEO, DUCKED);
            std::thread::sleep(Duration::from_millis(500));
        }
        wait_on(VIDEO, REDIRECT_SINK);
        pw.stop_incoming().unwrap().wait().unwrap();
        wait_on(VIDEO, "autre_sortie");
        drop(video);
        pactl(&["unload-module", module.trim()]);
    }

    /// Une appli retrouve aussi sa sortie avec deux vidéos à la fois, et quand
    /// elle reste à rendre pendant une autre traduction : la même appli sans la
    /// déplacer, ou une autre appli (`essai-appli`, qui joue). Sans sortie
    /// choisie, la vidéo n'est pas traduite avec l'autre appli.
    #[test]
    #[ignore = "serveur PipeWire et WirePlumber à part"]
    fn an_app_finds_its_own_output_again_next_to_another_translation() {
        let module = pactl(&["load-module", "module-null-sink", "sink_name=autre_sortie"]);
        let pw = PwThread::spawn().unwrap();
        let stop = || pw.stop_incoming().unwrap().wait().unwrap();
        for first_left in [false, true] {
            println!("deux vidéos, la première finie avant l'arrêt : {first_left}");
            let mut first = Some(Video::placed());
            translate(&pw, VIDEO, DUCKED);
            wait_on(VIDEO, REDIRECT_SINK);
            let second = Video::play();
            wait_on(VIDEO, REDIRECT_SINK);
            if first_left {
                first = None;
            }
            stop();
            wait_on(VIDEO, "autre_sortie");
            drop((first, second));
            next_video_keeps_its_output();
        }
        for (app, mode) in [(VIDEO, OriginalMix::Unchanged), ("essai-appli", DUCKED)] {
            println!("sortie à rendre pendant la traduction de {app}");
            let video = Video::placed();
            translate(&pw, VIDEO, DUCKED);
            wait_on(VIDEO, REDIRECT_SINK);
            drop(video);
            stop();
            translate(&pw, app, mode);
            next_video_keeps_its_output();
            stop();
            next_video_keeps_its_output();
        }
        pactl(&["unload-module", module.trim()]);

        println!("aucune sortie choisie, voxbridge relancé entre les deux traductions");
        drop(pw);
        let pw = PwThread::spawn().unwrap();
        let (_, usual) = stream_of("essai-appli").unwrap();
        let video = Video::play();
        wait_on(VIDEO, &usual);
        translate(&pw, VIDEO, DUCKED);
        wait_on(VIDEO, REDIRECT_SINK);
        drop(video);
        pw.stop_incoming().unwrap().wait().unwrap();
        drop(pw);
        let pw = PwThread::spawn().unwrap();
        translate(&pw, "essai-appli", DUCKED);
        wait_on("essai-appli", REDIRECT_SINK);
        let _next = Video::play();
        std::thread::sleep(Duration::from_millis(1_500));
        wait_on(VIDEO, &usual);
        wait_on("essai-appli", REDIRECT_SINK);
    }

    /// Chaque flux s'ouvre, entend, puis se ferme, plusieurs fois. Demande une
    /// source `faux_micro` et une appli `essai-appli` qui joue.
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
            let record = pw
                .start_record_mic("faux_micro", 48_000, ring().0)
                .unwrap()
                .id;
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
            let incoming = pw
                .start_incoming(setup.clone(), Some(ring().0), ring().1)
                .unwrap();
            for _ in 0..5 {
                pause();
            }
            assert!(mic.frames.load(Ordering::Relaxed) > 0, "micro muet");
            assert!(
                app.stats.capture.frames.load(Ordering::Relaxed) > 0,
                "appli muette"
            );
            assert_eq!(incoming.app_streams.load(Ordering::Relaxed), 1);
            let redirected = || {
                let nodes = pw.list_nodes().unwrap();
                nodes.iter().any(|n| n.name == REDIRECT_SINK)
            };
            assert_eq!(redirected(), round % 2 == 0, "sortie virtuelle");
            pw.stop_incoming().unwrap().wait().unwrap();
            // Moteur qui écoute l'appli lui-même : ses flux se comptent aussi.
            let incoming = pw.start_incoming(setup, None, ring().1).unwrap();
            pause();
            assert_eq!(incoming.app_streams.load(Ordering::Relaxed), 1);
            pw.stop_incoming().unwrap().wait().unwrap();
            pause();
            assert!(!redirected(), "sortie virtuelle restée");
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
}
