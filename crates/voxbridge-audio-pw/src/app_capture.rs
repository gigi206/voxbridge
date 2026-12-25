//! Capture d'une application par liens directs vers ses ports de sortie : le
//! routage de l'application n'est jamais modifié (elle continue de jouer là où
//! elle jouait). Sert à la traduction entrante en mode « Inchangé » et aux
//! écoutes ; chaque capture a son nœud, et plusieurs peuvent tourner ensemble,
//! sur la même application ou non (un port de sortie accepte plusieurs liens).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use pipewire as pw;
use pw::properties::properties;
use pw::spa;
use voxbridge_core::config::OWN_APP_NAME;

use crate::incoming::PortInfo;
use crate::mic::CaptureStats;
use crate::streams::{self, Flow};
use crate::thread::{AudioError, Keepalive, NodeInfo};

/// Début du nom des nœuds de capture des écoutes (suivi de leur numéro).
const SUBTITLE_CAPTURE_NODE: &str = "voxbridge_subtitle_capture";

/// Nom du nœud de capture `base` de ce processus : les ports sont reliés au
/// nœud retrouvé par son nom, que deux voxbridge à la fois ne doivent donc
/// pas partager.
pub(crate) fn capture_node(base: &str) -> String {
    format!("{base}_{}", std::process::id())
}

/// Liens de chaque port de sortie de l'application vers les entrées du nœud
/// de capture `node_name` (canal par canal ; mono ou canal inconnu : vers tous).
pub(crate) struct DirectLinks {
    node_name: String,
    capture_node: Option<u32>,
    /// Liens créés, par (port de l'appli, port de capture) ; retirés quand
    /// un des ports disparaît (sinon un proxy mort s'ajoute à chaque retour).
    links: BTreeMap<(u32, u32), pw::link::Link>,
}

impl DirectLinks {
    pub(crate) fn new(node_name: impl Into<String>) -> Self {
        Self {
            node_name: node_name.into(),
            capture_node: None,
            links: BTreeMap::new(),
        }
    }

    /// Relie les ports des flux `apps` qui ne le sont pas encore.
    pub(crate) fn sync(
        &mut self,
        core: &pw::core::CoreRc,
        apps: &BTreeSet<u32>,
        nodes: &BTreeMap<u32, NodeInfo>,
        ports: &BTreeMap<u32, PortInfo>,
    ) {
        if self.capture_node.is_none() {
            self.capture_node = nodes
                .values()
                .find(|n| n.name == self.node_name)
                .map(|n| n.id);
        }
        let Some(our) = self.capture_node else {
            return;
        };
        let inputs: Vec<(u32, &str)> = ports
            .iter()
            .filter(|(_, p)| p.node == our && !p.output)
            .map(|(id, p)| (*id, p.channel.as_str()))
            .collect();
        let outputs: Vec<(u32, &str)> = ports
            .iter()
            .filter(|(_, p)| p.output && !p.monitor && apps.contains(&p.node))
            .map(|(id, p)| (*id, p.channel.as_str()))
            .collect();
        for (out_id, input) in pairs(&inputs, &outputs) {
            if self.links.contains_key(&(out_id, input)) {
                continue;
            }
            let Some(port) = ports.get(&out_id) else {
                continue;
            };
            if let Ok(link) = core.create_object::<pw::link::Link>(
                "link-factory",
                &properties! {
                    "link.output.node" => port.node.to_string(),
                    "link.output.port" => out_id.to_string(),
                    "link.input.node" => our.to_string(),
                    "link.input.port" => input.to_string(),
                    "object.linger" => "false",
                },
            ) {
                self.links.insert((out_id, input), link);
            }
        }
    }

    /// Un nœud ou un port a disparu.
    pub(crate) fn on_removed(&mut self, id: u32) {
        if self.capture_node == Some(id) {
            self.capture_node = None;
        }
        self.links
            .retain(|(out, input), _| *out != id && *input != id);
    }

    pub(crate) fn clear(&mut self) {
        self.links.clear();
    }
}

/// Liens voulus, (sortie, entrée), entre les ports `(id, canal)`.
fn pairs(inputs: &[(u32, &str)], outputs: &[(u32, &str)]) -> Vec<(u32, u32)> {
    let mut pairs = Vec::new();
    // Nos entrées arrivent une à une : relier avant de les avoir toutes
    // enverrait un canal sur l'autre.
    if inputs.len() < CHANNELS {
        return pairs;
    }
    for (out, channel) in outputs {
        let same_channel: Vec<u32> = inputs
            .iter()
            .filter(|(_, c)| c == channel)
            .map(|(id, _)| *id)
            .collect();
        // Mono ou canal inconnu : vers les deux canaux.
        let targets = if same_channel.is_empty() {
            inputs.iter().map(|(id, _)| *id).collect()
        } else {
            same_channel
        };
        pairs.extend(targets.into_iter().map(|input| (*out, input)));
    }
    pairs
}

/// Flux de sortie audio de l'application `app` (jamais voxbridge lui-même).
pub(crate) fn app_streams(app: &str, nodes: &BTreeMap<u32, NodeInfo>) -> BTreeSet<u32> {
    nodes
        .values()
        .filter(|n| n.class == "Stream/Output/Audio" && n.app == app && n.app != OWN_APP_NAME)
        .map(|n| n.id)
        .collect()
}

/// Compteurs de la capture des sous-titres.
#[derive(Debug, Default)]
pub struct AppCaptureStats {
    pub capture: Arc<CaptureStats>,
    /// Flux de l'application reliés en ce moment.
    pub app_streams: AtomicU64,
}

/// Capture d'une écoute : son de l'application en F32 mono.
pub(crate) struct SubtitleCapture {
    app: String,
    links: DirectLinks,
    stats: Arc<AppCaptureStats>,
    _stream: Keepalive,
}

struct CaptureData {
    producer: rtrb::Producer<f32>,
    stats: Arc<AppCaptureStats>,
}

/// Canaux capturés : stéréo moyennée en mono dans le callback (une somme
/// faite par PipeWire doublerait le niveau, vu au spike S-c).
const CHANNELS: usize = 2;

impl SubtitleCapture {
    /// Capture numéro `number` (son nœud porte ce numéro).
    pub(crate) fn start(
        core: &pw::core::CoreRc,
        number: u32,
        app: String,
        rate: u32,
        producer: rtrb::Producer<f32>,
    ) -> Result<(Self, Arc<AppCaptureStats>), AudioError> {
        let stats = Arc::new(AppCaptureStats::default());
        let node = format!("{}_{number}", capture_node(SUBTITLE_CAPTURE_NODE));
        let props = properties! {
            *pw::keys::MEDIA_TYPE => "Audio",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Communication",
            *pw::keys::NODE_NAME => node.as_str(),
            *pw::keys::APP_NAME => OWN_APP_NAME,
        };
        let stream = pw::stream::StreamRc::new(core.clone(), "voxbridge-sous-titres-appli", props)?;
        let listener = stream
            .add_local_listener_with_user_data(CaptureData {
                producer,
                stats: stats.clone(),
            })
            .process(|stream, data| {
                streams::capture(stream, |samples| {
                    let (frames, lost) = streams::push_mono(&mut data.producer, samples, CHANNELS);
                    let s = &data.stats.capture;
                    s.frames.fetch_add(frames, Ordering::Relaxed);
                    s.overflow.fetch_add(lost, Ordering::Relaxed);
                });
            })
            .register()?;
        // Sans branchement d'office : seuls nos liens vers l'application
        // l'alimentent.
        let input = spa::utils::Direction::Input;
        streams::connect(&stream, input, false, rate, CHANNELS)?;
        Ok((
            Self {
                app,
                links: DirectLinks::new(node),
                stats: stats.clone(),
                _stream: Box::new(Flow::new(stream, listener)),
            },
            stats,
        ))
    }

    /// Applique la capture à l'état courant du graphe ; appelée à chaque changement.
    pub(crate) fn sync(
        &mut self,
        core: &pw::core::CoreRc,
        nodes: &BTreeMap<u32, NodeInfo>,
        ports: &BTreeMap<u32, PortInfo>,
    ) {
        let apps = app_streams(&self.app, nodes);
        self.stats
            .app_streams
            .store(apps.len() as u64, Ordering::Relaxed);
        self.links.sync(core, &apps, nodes, ports);
    }

    pub(crate) fn on_removed(&mut self, id: u32) {
        self.links.on_removed(id);
    }
}

impl Drop for SubtitleCapture {
    fn drop(&mut self) {
        // Liens retirés avant le flux.
        self.links.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Nos deux ports d'entrée arrivent un par un : avec un seul, le canal
    /// droit de l'application irait aussi à gauche, et y resterait.
    #[test]
    fn nothing_is_linked_until_both_inputs_are_there() {
        let app = [(10, "FL"), (11, "FR")];
        assert_eq!(pairs(&[(1, "FL")], &app), []);
        assert_eq!(pairs(&[(1, "FL"), (2, "FR")], &app), [(10, 1), (11, 2)]);
        // Mono : vers les deux canaux.
        assert_eq!(
            pairs(&[(1, "FL"), (2, "FR")], &[(10, "MONO")]),
            [(10, 1), (10, 2)]
        );
    }
}
