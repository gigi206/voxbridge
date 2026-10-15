//! Thread dédié qui possède la boucle PipeWire (ses objets ne sont pas
//! `Send`) ; le reste de l'appli le pilote par des commandes.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use pipewire as pw;
use pw::properties::properties;
use pw::types::ObjectType;
use voxbridge_core::config::{OWN_APP_NAME, VIRTUAL_MIC_NODE_NAME};
use voxbridge_core::playout::PlayoutConfig;

use crate::incoming::{self, IncomingSession, IncomingSetup, IncomingStats, PortInfo};
use crate::mic::{self, CaptureStats, MicCapture};
use crate::virtual_mic::{self, PlayoutCounters};

const REPLY_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    #[error("PipeWire : {0}")]
    Pipewire(String),
    #[error("le thread PipeWire ne répond plus")]
    ThreadGone,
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
        engine_producer: rtrb::Producer<f32>,
        translation_consumer: rtrb::Consumer<f32>,
        reply: mpsc::Sender<Result<Arc<IncomingStats>, AudioError>>,
    },
    StopOutgoing(mpsc::Sender<()>),
    StopIncoming(mpsc::Sender<()>),
    StopStreams(mpsc::Sender<()>),
    Quit,
}

pub struct PwThread {
    tx: pw::channel::Sender<Command>,
    join: Option<JoinHandle<()>>,
    /// Redirections laissées par un plantage précédent et effacées au démarrage.
    pub stale_redirects_cleaned: usize,
}

impl PwThread {
    pub fn spawn() -> Result<Self, AudioError> {
        let (tx, rx) = pw::channel::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let join = std::thread::Builder::new()
            .name("pipewire".into())
            .spawn(move || run(rx, ready_tx))
            .map_err(|e| AudioError::Pipewire(e.to_string()))?;
        let stale_redirects_cleaned = ready_rx
            .recv_timeout(REPLY_TIMEOUT)
            .map_err(|_| AudioError::ThreadGone)??;
        Ok(Self {
            tx,
            join: Some(join),
            stale_redirects_cleaned,
        })
    }

    fn request<T>(&self, make: impl FnOnce(mpsc::Sender<T>) -> Command) -> Result<T, AudioError> {
        let (reply, response) = mpsc::channel();
        self.tx
            .send(make(reply))
            .map_err(|_| AudioError::ThreadGone)?;
        response
            .recv_timeout(REPLY_TIMEOUT)
            .map_err(|_| AudioError::ThreadGone)
    }

    pub fn list_nodes(&self) -> Result<Vec<NodeInfo>, AudioError> {
        self.request(Command::ListNodes)
    }

    /// `node.name` de la source par défaut (métadonnée `default.audio.source`).
    pub fn default_source(&self) -> Result<Option<String>, AudioError> {
        self.request(Command::DefaultSource)
    }

    /// Capture le micro `target` (`node.name`) en F32 mono à `rate` Hz.
    pub fn start_mic(
        &self,
        target: &str,
        rate: u32,
        producer: rtrb::Producer<f32>,
    ) -> Result<Arc<CaptureStats>, AudioError> {
        let target = target.to_owned();
        self.request(|reply| Command::StartMic {
            target,
            rate,
            producer,
            reply,
        })?
    }

    /// Expose le micro virtuel, alimenté par `consumer` (F32 mono à `rate` Hz).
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
        engine_producer: rtrb::Producer<f32>,
        translation_consumer: rtrb::Consumer<f32>,
    ) -> Result<Arc<IncomingStats>, AudioError> {
        self.request(|reply| Command::StartIncoming {
            setup,
            engine_producer,
            translation_consumer,
            reply,
        })?
    }

    /// Arrête le flux sortant (micro physique et micro virtuel).
    pub fn stop_outgoing(&self) -> Result<(), AudioError> {
        self.request(Command::StopOutgoing)
    }

    /// Arrête le flux entrant ; les applications redirigées retrouvent leur routage.
    pub fn stop_incoming(&self) -> Result<(), AudioError> {
        self.request(Command::StopIncoming)
    }

    /// Arrête tous les flux ; les applications redirigées retrouvent leur routage.
    pub fn stop_streams(&self) -> Result<(), AudioError> {
        self.request(Command::StopStreams)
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

/// Objets à garder en vie tant que le flux existe (flux + listener).
pub(crate) type Keepalive = Box<dyn std::any::Any>;

#[derive(Default)]
struct Graph {
    nodes: BTreeMap<u32, NodeInfo>,
    ports: BTreeMap<u32, PortInfo>,
    default_source: Option<String>,
    /// Valeurs `target.object` des métadonnées `default`, par sujet.
    targets: BTreeMap<u32, String>,
}

type SharedMetadata = Rc<RefCell<Option<(pw::metadata::Metadata, pw::metadata::MetadataListener)>>>;
type SharedSession = Rc<RefCell<Option<IncomingSession>>>;
type SharedMic = Rc<RefCell<Option<MicCapture>>>;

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
            meta.as_ref().map(|(m, _)| m),
        );
    }
}

/// Défait les redirections et arrête la session entrante, s'il y en a une.
fn stop_session(metadata: &SharedMetadata, session: &SharedSession) {
    if let Some(mut s) = session.borrow_mut().take() {
        let meta = metadata.borrow();
        s.restore(meta.as_ref().map(|(m, _)| m));
        s.stop();
    }
}

fn run(rx: pw::channel::Receiver<Command>, ready: mpsc::Sender<Result<usize, AudioError>>) {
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

    let graph: Rc<RefCell<Graph>> = Rc::default();
    let metadata: SharedMetadata = Rc::default();
    let session: SharedSession = Rc::default();
    let mic: SharedMic = Rc::default();
    let (g, m, reg, core_r, sess, mic_r) = (
        graph.clone(),
        metadata.clone(),
        registry.clone(),
        core.clone(),
        session.clone(),
        mic.clone(),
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
                    if let Some(capture) = mic_r.borrow_mut().as_mut() {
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
                    let g = g.clone();
                    let listener = meta
                        .add_listener_local()
                        .property(move |subject, key, _type, value| {
                            let mut graph = g.borrow_mut();
                            match key {
                                Some("default.audio.source") => {
                                    graph.default_source = value.and_then(json_name);
                                }
                                Some("target.object") => match value {
                                    Some(v) => {
                                        graph.targets.insert(subject, v.to_owned());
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
                    *m.borrow_mut() = Some((meta, listener));
                }
                _ => return,
            }
            sync_session(&core_r, &g.borrow(), &m, &sess);
        })
        .global_remove({
            let (g, sess, mic, m, core_r) = (
                graph.clone(),
                session.clone(),
                mic.clone(),
                metadata.clone(),
                core.clone(),
            );
            move |id| {
                {
                    let mut graph = g.borrow_mut();
                    graph.nodes.remove(&id);
                    graph.ports.remove(&id);
                }
                if let Some(s) = sess.borrow_mut().as_mut() {
                    s.on_removed(id);
                }
                // Recompte les flux de l'appli (affichage) après un départ.
                sync_session(&core_r, &g.borrow(), &m, &sess);
                if let Some(capture) = mic.borrow_mut().as_mut() {
                    capture.on_node_removed(id);
                }
            }
        })
        .register();
    // Deux allers-retours : objets globaux, puis propriétés des métadonnées liées.
    for _ in 0..2 {
        if let Err(e) = roundtrip(&mainloop, &core) {
            let _ = ready.send(Err(e));
            return;
        }
    }

    // Redirections laissées par un voxbridge arrêté brutalement.
    let mut cleaned = 0;
    if let Some(stale) = incoming::stale_redirect_serial() {
        let still_there = graph.borrow().nodes.values().any(|n| n.serial == stale);
        if let (false, Some((meta, _))) = (still_there, metadata.borrow().as_ref()) {
            cleaned = incoming::clean_stale_redirects(meta, &graph.borrow().targets, &stale);
        }
    }

    // Flux du sens sortant (le sens entrant vit dans `session`).
    let streams: Rc<RefCell<Vec<Keepalive>>> = Rc::default();
    let (ml, core_c, g, s, m, sess, mic_c) = (
        mainloop.clone(),
        core.clone(),
        graph.clone(),
        streams.clone(),
        metadata.clone(),
        session.clone(),
        mic.clone(),
    );
    let _attached = rx.attach(mainloop.loop_(), move |cmd| match cmd {
        Command::ListNodes(reply) => {
            let _ = reply.send(g.borrow().nodes.values().cloned().collect());
        }
        Command::DefaultSource(reply) => {
            let _ = reply.send(g.borrow().default_source.clone());
        }
        Command::StartMic {
            target,
            rate,
            producer,
            reply,
        } => {
            let result = check_mic_target(&g.borrow(), &target).and_then(|()| {
                if mic_c.borrow().is_some() {
                    return Err(AudioError::Refused("un micro est déjà capturé".into()));
                }
                let target_id = g
                    .borrow()
                    .nodes
                    .values()
                    .find(|n| n.name == target)
                    .map(|n| n.id);
                let (capture, stats) = mic::start(&core_c, &target, target_id, rate, producer)?;
                *mic_c.borrow_mut() = Some(capture);
                Ok(stats)
            });
            let _ = reply.send(result);
        }
        Command::StartVirtualMic {
            consumer,
            rate,
            playout,
            reply,
        } => {
            let result = virtual_mic::start(&core_c, consumer, rate, playout).map(
                |(keepalive, counters)| {
                    s.borrow_mut().push(keepalive);
                    counters
                },
            );
            let _ = reply.send(result);
        }
        Command::StartIncoming {
            setup,
            engine_producer,
            translation_consumer,
            reply,
        } => {
            let result = if sess.borrow().is_some() {
                Err(AudioError::Refused("un flux entrant est déjà actif".into()))
            } else {
                IncomingSession::start(&core_c, setup, engine_producer, translation_consumer).map(
                    |(new_session, stats)| {
                        *sess.borrow_mut() = Some(new_session);
                        sync_session(&core_c, &g.borrow(), &m, &sess);
                        stats
                    },
                )
            };
            let _ = reply.send(result);
        }
        Command::StopOutgoing(reply) => {
            *mic_c.borrow_mut() = None;
            s.borrow_mut().clear();
            let _ = reply.send(());
        }
        Command::StopIncoming(reply) => {
            stop_session(&m, &sess);
            let _ = reply.send(());
        }
        Command::StopStreams(reply) => {
            stop_session(&m, &sess);
            *mic_c.borrow_mut() = None;
            s.borrow_mut().clear();
            let _ = reply.send(());
        }
        Command::Quit => {
            stop_session(&m, &sess);
            *mic_c.borrow_mut() = None;
            s.borrow_mut().clear();
            ml.quit();
        }
    });
    let _ = ready.send(Ok(cleaned));
    mainloop.run();
    // Sortie de boucle sans Quit (ne devrait pas arriver) : défaire quand même.
    stop_session(&metadata, &session);
    *mic.borrow_mut() = None;
    streams.borrow_mut().clear();
    // Laisse partir les requêtes d'effacement des métadonnées avant de fermer.
    let _ = roundtrip(&mainloop, &core);
}

/// Le micro capturé doit exister, être une source et ne pas être notre micro virtuel.
fn check_mic_target(graph: &Graph, target: &str) -> Result<(), AudioError> {
    if target == VIRTUAL_MIC_NODE_NAME {
        return Err(AudioError::Refused(format!(
            "« {target} » est le micro virtuel de voxbridge : le capturer créerait une boucle"
        )));
    }
    match graph.nodes.values().find(|n| n.name == target) {
        Some(n) if n.class.starts_with("Audio/Source") => Ok(()),
        Some(n) => Err(AudioError::Refused(format!(
            "« {target} » n'est pas une source audio ({})",
            n.class
        ))),
        None => Err(AudioError::Refused(format!(
            "micro « {target} » introuvable"
        ))),
    }
}

fn roundtrip(
    mainloop: &pw::main_loop::MainLoopRc,
    core: &pw::core::CoreRc,
) -> Result<(), AudioError> {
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
    while !done.get() {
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
