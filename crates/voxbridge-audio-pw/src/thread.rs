//! Thread dédié qui possède la boucle PipeWire (ses objets ne sont pas
//! `Send`) ; le reste de l'appli le pilote par des commandes.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use pipewire as pw;
use pw::types::ObjectType;
use voxbridge_core::config::VIRTUAL_MIC_NODE_NAME;
use voxbridge_core::playout::PlayoutConfig;

use crate::mic::{self, CaptureStats};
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
    StopStreams(mpsc::Sender<()>),
    Quit,
}

pub struct PwThread {
    tx: pw::channel::Sender<Command>,
    join: Option<JoinHandle<()>>,
}

impl PwThread {
    pub fn spawn() -> Result<Self, AudioError> {
        let (tx, rx) = pw::channel::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let join = std::thread::Builder::new()
            .name("pipewire".into())
            .spawn(move || run(rx, ready_tx))
            .map_err(|e| AudioError::Pipewire(e.to_string()))?;
        ready_rx
            .recv_timeout(REPLY_TIMEOUT)
            .map_err(|_| AudioError::ThreadGone)??;
        Ok(Self {
            tx,
            join: Some(join),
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
type Keepalive = Box<dyn std::any::Any>;

#[derive(Default)]
struct Graph {
    nodes: BTreeMap<u32, NodeInfo>,
    default_source: Option<String>,
}

fn run(rx: pw::channel::Receiver<Command>, ready: mpsc::Sender<Result<(), AudioError>>) {
    pw::init();
    let setup = || -> Result<_, AudioError> {
        let mainloop = pw::main_loop::MainLoopRc::new(None)?;
        let context = pw::context::ContextRc::new(&mainloop, None)?;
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
    let metadata: Rc<RefCell<Option<(pw::metadata::Metadata, pw::metadata::MetadataListener)>>> =
        Rc::default();
    let (g, m, reg) = (graph.clone(), metadata.clone(), registry.clone());
    let _registry_listener = registry
        .add_listener_local()
        .global(move |global| {
            let Some(props) = global.props else {
                return;
            };
            match global.type_ {
                ObjectType::Node => {
                    let get = |k: &str| props.get(k).unwrap_or_default().to_owned();
                    g.borrow_mut().nodes.insert(
                        global.id,
                        NodeInfo {
                            id: global.id,
                            class: get("media.class"),
                            name: get("node.name"),
                            description: get("node.description"),
                            app: get("application.name"),
                            serial: get("object.serial"),
                        },
                    );
                }
                ObjectType::Metadata if props.get("metadata.name") == Some("default") => {
                    let Ok(meta) = reg.bind::<pw::metadata::Metadata, _>(global) else {
                        return;
                    };
                    let g = g.clone();
                    let listener = meta
                        .add_listener_local()
                        .property(move |_subject, key, _type, value| {
                            if key == Some("default.audio.source") {
                                g.borrow_mut().default_source = value.and_then(json_name);
                            }
                            0
                        })
                        .register();
                    *m.borrow_mut() = Some((meta, listener));
                }
                _ => {}
            }
        })
        .global_remove({
            let g = graph.clone();
            move |id| {
                g.borrow_mut().nodes.remove(&id);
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

    let streams: Rc<RefCell<Vec<Keepalive>>> = Rc::default();
    let (ml, core_c, g, s) = (
        mainloop.clone(),
        core.clone(),
        graph.clone(),
        streams.clone(),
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
                let (keepalive, stats) = mic::start(&core_c, &target, rate, producer)?;
                s.borrow_mut().push(keepalive);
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
        Command::StopStreams(reply) => {
            s.borrow_mut().clear();
            let _ = reply.send(());
        }
        Command::Quit => {
            s.borrow_mut().clear();
            ml.quit();
        }
    });
    let _ = ready.send(Ok(()));
    mainloop.run();
    streams.borrow_mut().clear();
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
}
