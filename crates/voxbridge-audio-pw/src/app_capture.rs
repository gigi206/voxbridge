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
use pw::spa::pod::Pod;
use voxbridge_core::config::OWN_APP_NAME;

use crate::format;
use crate::incoming::PortInfo;
use crate::mic::CaptureStats;
use crate::thread::{AudioError, Keepalive, NodeInfo};

/// Début du nom des nœuds de capture des écoutes (suivi de leur numéro).
pub const SUBTITLE_CAPTURE_NODE: &str = "voxbridge_subtitle_capture";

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
        for (out_id, port) in ports
            .iter()
            .filter(|(_, p)| p.output && !p.monitor && apps.contains(&p.node))
        {
            let same_channel: Vec<u32> = inputs
                .iter()
                .filter(|(_, c)| *c == port.channel)
                .map(|(id, _)| *id)
                .collect();
            // Mono ou canal inconnu : vers les deux canaux.
            let targets = if same_channel.is_empty() {
                inputs.iter().map(|(id, _)| *id).collect()
            } else {
                same_channel
            };
            for input in targets {
                if self.links.contains_key(&(*out_id, input)) {
                    continue;
                }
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
                    self.links.insert((*out_id, input), link);
                }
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
    pub capture: CaptureStats,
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
        let node = format!("{SUBTITLE_CAPTURE_NODE}_{number}");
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
                let Some(mut buffer) = stream.dequeue_buffer() else {
                    return;
                };
                let d = &mut buffer.datas_mut()[0];
                let (offset, size) = (d.chunk().offset() as usize, d.chunk().size() as usize);
                let Some(bytes) = d.data() else {
                    return;
                };
                let bytes = &bytes[offset.min(bytes.len())..(offset + size).min(bytes.len())];
                let samples = bytes.as_chunks::<4>().0;
                let frames = samples.len() / CHANNELS;
                let n = frames.min(data.producer.slots());
                if n > 0
                    && let Ok(chunk) = data.producer.write_chunk_uninit(n)
                {
                    chunk.fill_from_iter((0..n).map(|i| {
                        let frame = &samples[i * CHANNELS..(i + 1) * CHANNELS];
                        frame.iter().map(|&b| f32::from_le_bytes(b)).sum::<f32>() / CHANNELS as f32
                    }));
                }
                let s = &data.stats.capture;
                s.frames.fetch_add(frames as u64, Ordering::Relaxed);
                s.overflow.fetch_add((frames - n) as u64, Ordering::Relaxed);
            })
            .register()?;
        let format = format::f32(rate, CHANNELS);
        let mut params = [Pod::from_bytes(&format).expect("pod de format valide")];
        // Sans AUTOCONNECT : seuls nos liens vers l'application l'alimentent.
        stream.connect(
            spa::utils::Direction::Input,
            None,
            pw::stream::StreamFlags::MAP_BUFFERS | pw::stream::StreamFlags::RT_PROCESS,
            &mut params,
        )?;
        Ok((
            Self {
                app,
                links: DirectLinks::new(node),
                stats: stats.clone(),
                _stream: Box::new((stream, listener)),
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
