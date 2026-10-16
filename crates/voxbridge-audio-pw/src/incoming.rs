//! Flux entrant : capture d'une application, lecture de la traduction dans
//! le casque et, en mode « Baissé », relecture de l'original atténué.
//!
//! - M2 (« Inchangé ») : liens directs vers les ports de l'appli, routage intact ;
//! - M1 (« Baissé », « Coupé ») : l'appli est redirigée vers un null sink privé
//!   dont on capture le moniteur ; un fichier d'état permet d'effacer la
//!   redirection après un plantage (voir [`clean_stale_redirects`]).
//!
//! Tous les flux portent le même `node.group` : comme `module-loopback`, ils sont
//! cadencés par la même horloge, ce qui évite la dérive entre la capture de
//! l'original et sa relecture.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::Instant;

use pipewire as pw;
use pw::properties::properties;
use pw::spa;
use pw::spa::pod::Pod;
use voxbridge_core::config::{OWN_APP_NAME, OriginalMix};
use voxbridge_core::mix::{self, CaptureMethod, Ducker, DuckerTiming};
use voxbridge_core::playout::{PlayoutBuffer, PlayoutConfig};

use crate::format;
use crate::mic::CaptureStats;
use crate::thread::{AudioError, Keepalive, NodeInfo};
use crate::virtual_mic::PlayoutCounters;

/// Null sink privé de la méthode M1 (nom ASCII : `pactl -f json` refuse le reste).
pub const REDIRECT_SINK: &str = "voxbridge_in";
const NODE_GROUP: &str = "voxbridge-incoming";
const CAPTURE_NODE: &str = "voxbridge_app_capture";
/// Relecture de l'original : qualité d'origine (48 kHz stéréo).
const ORIGINAL_RATE: u32 = 48_000;
const ORIGINAL_CHANNELS: usize = 2;
/// Tampons de travail préalloués des callbacks (en échantillons).
const SCRATCH: usize = 16_384;

/// Réglages du flux entrant.
#[derive(Debug, Clone)]
pub struct IncomingSetup {
    /// `application.name` de l'application à traduire.
    pub app: String,
    pub mode: OriginalMix,
    /// Fréquence attendue par le moteur (Gemini : 16 kHz).
    pub engine_rate: u32,
    /// Fréquence de la traduction produite (Gemini : 24 kHz).
    pub translation_rate: u32,
    pub playout: PlayoutConfig,
    /// `node.name` de la sortie (casque) ; `None` = sortie par défaut.
    pub output: Option<String>,
}

/// Compteurs du flux entrant, lisibles depuis n'importe quel thread.
#[derive(Debug, Default)]
pub struct IncomingStats {
    pub capture: CaptureStats,
    pub translation: PlayoutCounters,
    pub original: PlayoutCounters,
    /// Échantillons de l'original perdus à la capture (ring plein).
    pub original_capture_overflow: AtomicU64,
    /// Gain appliqué à l'original (bits d'un f32).
    pub duck_gain: AtomicU32,
    /// Niveau de l'original pendant la traduction (mode Baissé, bits d'un f32) :
    /// réglable en marche, lu à chaque cycle par la lecture de la traduction.
    pub duck_floor: AtomicU32,
    /// Flux de l'application capturés (liés ou redirigés).
    pub app_streams: AtomicU64,
}

impl IncomingStats {
    /// Change le niveau de l'original pendant la traduction (mode Baissé).
    pub fn set_duck_floor(&self, level: f32) {
        self.duck_floor
            .store(level.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    pub fn duck_gain(&self) -> f32 {
        f32::from_bits(self.duck_gain.load(Ordering::Relaxed))
    }
}

#[derive(Debug, Clone)]
pub(crate) struct PortInfo {
    pub node: u32,
    pub output: bool,
    pub monitor: bool,
    pub channel: String,
}

/// Session active, réagit aux changements du graphe (flux de l'appli qui
/// apparaissent, ports, null sink).
pub(crate) struct IncomingSession {
    setup: IncomingSetup,
    method: CaptureMethod,
    stats: Arc<IncomingStats>,
    // M1
    sink: Option<pw::node::Node>,
    sink_serial: Option<String>,
    redirected: BTreeSet<u32>,
    // M2
    capture_node: Option<u32>,
    /// Liens créés, par (port de l'appli, port de capture) ; retirés quand
    /// un des ports disparaît (sinon un proxy mort s'ajoute à chaque retour).
    links: BTreeMap<(u32, u32), pw::link::Link>,
    keepalive: Vec<Keepalive>,
}

impl IncomingSession {
    pub(crate) fn start(
        core: &pw::core::CoreRc,
        setup: IncomingSetup,
        engine_producer: rtrb::Producer<f32>,
        translation_consumer: rtrb::Consumer<f32>,
    ) -> Result<(Self, Arc<IncomingStats>), AudioError> {
        let method = setup.mode.capture_method();
        let stats = Arc::new(IncomingStats::default());
        stats.duck_gain.store(1.0f32.to_bits(), Ordering::Relaxed);
        if let OriginalMix::Ducked { level } = setup.mode {
            stats.set_duck_floor(level);
        }
        let mut keepalive: Vec<Keepalive> = Vec::new();

        let sink = match method {
            CaptureMethod::NullSinkRedirect => Some(core.create_object::<pw::node::Node>(
                "adapter",
                &properties! {
                    "factory.name" => "support.null-audio-sink",
                    *pw::keys::NODE_NAME => REDIRECT_SINK,
                    *pw::keys::NODE_DESCRIPTION => "voxbridge (capture)",
                    *pw::keys::MEDIA_CLASS => "Audio/Sink",
                    *pw::keys::APP_NAME => OWN_APP_NAME,
                    "audio.position" => "FL,FR",
                    "node.group" => NODE_GROUP,
                    "object.linger" => "false",
                },
            )?),
            CaptureMethod::DirectLinks => None,
        };

        keepalive.push(start_engine_capture(
            core,
            &setup,
            method,
            engine_producer,
            stats.clone(),
        )?);
        let ducking = matches!(setup.mode, OriginalMix::Ducked { .. });
        keepalive.push(start_translation_playback(
            core,
            &setup,
            translation_consumer,
            ducking,
            stats.clone(),
        )?);
        if setup.mode.replays_original() {
            keepalive.push(start_original_replay(core, &setup, stats.clone())?);
        }
        Ok((
            Self {
                setup,
                method,
                stats: stats.clone(),
                sink,
                sink_serial: None,
                redirected: BTreeSet::new(),
                capture_node: None,
                links: BTreeMap::new(),
                keepalive,
            },
            stats,
        ))
    }

    fn is_target_app(&self, node: &NodeInfo) -> bool {
        node.class == "Stream/Output/Audio"
            && node.app == self.setup.app
            && node.app != OWN_APP_NAME
    }

    /// Applique la capture à l'état courant du graphe ; appelée à chaque changement.
    pub(crate) fn sync(
        &mut self,
        core: &pw::core::CoreRc,
        nodes: &BTreeMap<u32, NodeInfo>,
        ports: &BTreeMap<u32, PortInfo>,
        metadata: Option<&pw::metadata::Metadata>,
    ) {
        let apps: BTreeSet<u32> = nodes
            .values()
            .filter(|n| self.is_target_app(n))
            .map(|n| n.id)
            .collect();
        self.stats
            .app_streams
            .store(apps.len() as u64, Ordering::Relaxed);
        match self.method {
            CaptureMethod::NullSinkRedirect => {
                if self.sink_serial.is_none() {
                    self.sink_serial = nodes
                        .values()
                        .find(|n| n.name == REDIRECT_SINK)
                        .map(|n| n.serial.clone());
                }
                let (Some(metadata), Some(serial)) = (metadata, &self.sink_serial) else {
                    return;
                };
                self.redirected.retain(|id| apps.contains(id));
                for id in apps {
                    if self.redirected.insert(id) {
                        // État écrit avant la redirection : un plantage reste réparable.
                        save_redirect_state(serial, &self.redirected);
                        metadata.set_property(id, "target.object", Some("Spa:Id"), Some(serial));
                    }
                }
            }
            CaptureMethod::DirectLinks => {
                if self.capture_node.is_none() {
                    self.capture_node = nodes
                        .values()
                        .find(|n| n.name == CAPTURE_NODE)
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
        }
    }

    /// Un nœud ou un port a disparu.
    pub(crate) fn on_removed(&mut self, id: u32) {
        self.redirected.remove(&id);
        self.links
            .retain(|(out, input), _| *out != id && *input != id);
    }

    /// Remet chaque flux redirigé sur son routage d'origine.
    pub(crate) fn restore(&mut self, metadata: Option<&pw::metadata::Metadata>) {
        if let Some(metadata) = metadata {
            for id in std::mem::take(&mut self.redirected) {
                metadata.set_property(id, "target.object", None, None);
            }
        }
        if self.method == CaptureMethod::NullSinkRedirect {
            remove_redirect_state();
        }
    }

    /// M1 : des applis ont pu être redirigées vers la sortie virtuelle ; à
    /// l'arrêt, elle doit leur survivre le temps que WirePlumber les ramène
    /// (une appli qui voit disparaître sa sortie, un navigateur par exemple,
    /// met sa lecture en pause).
    pub(crate) fn redirects(&self) -> bool {
        self.method == CaptureMethod::NullSinkRedirect && self.sink.is_some()
    }

    /// Arrête les flux (après [`Self::restore`]).
    pub(crate) fn stop(mut self) {
        self.links.clear();
        self.keepalive.clear();
        self.sink = None;
    }
}

// ---------------------------------------------------------------- flux

fn group_props(name: &str, media_category: &str) -> pw::properties::PropertiesBox {
    properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => media_category,
        *pw::keys::MEDIA_ROLE => "Communication",
        *pw::keys::NODE_NAME => name,
        *pw::keys::APP_NAME => OWN_APP_NAME,
        "node.group" => NODE_GROUP,
    }
}

struct EngineCaptureData {
    producer: rtrb::Producer<f32>,
    channels: usize,
    stats: Arc<IncomingStats>,
}

/// Capture vers le moteur. M2 : stéréo (FL/FR reliés canal par canal) moyennée
/// en mono ici ; M1 : moniteur du null sink, mono converti par PipeWire.
fn start_engine_capture(
    core: &pw::core::CoreRc,
    setup: &IncomingSetup,
    method: CaptureMethod,
    producer: rtrb::Producer<f32>,
    stats: Arc<IncomingStats>,
) -> Result<Keepalive, AudioError> {
    let mut props = group_props(CAPTURE_NODE, "Capture");
    let (channels, flags) = match method {
        CaptureMethod::NullSinkRedirect => {
            props.insert(*pw::keys::TARGET_OBJECT, REDIRECT_SINK);
            props.insert(*pw::keys::STREAM_CAPTURE_SINK, "true");
            props.insert(*pw::keys::NODE_DONT_RECONNECT, "true");
            (1, pw::stream::StreamFlags::AUTOCONNECT)
        }
        CaptureMethod::DirectLinks => (2, pw::stream::StreamFlags::empty()),
    };
    let stream = pw::stream::StreamRc::new(core.clone(), "voxbridge-capture-appli", props)?;
    let listener = stream
        .add_local_listener_with_user_data(EngineCaptureData {
            producer,
            channels,
            stats,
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
            let frames = samples.len() / data.channels;
            let n = frames.min(data.producer.slots());
            if n > 0
                && let Ok(chunk) = data.producer.write_chunk_uninit(n)
            {
                let channels = data.channels;
                chunk.fill_from_iter((0..n).map(|i| {
                    let frame = &samples[i * channels..(i + 1) * channels];
                    frame.iter().map(|&b| f32::from_le_bytes(b)).sum::<f32>() / channels as f32
                }));
            }
            let s = &data.stats.capture;
            s.frames.fetch_add(frames as u64, Ordering::Relaxed);
            s.overflow.fetch_add((frames - n) as u64, Ordering::Relaxed);
        })
        .register()?;
    let format = format::f32(setup.engine_rate, channels);
    let mut params = [Pod::from_bytes(&format).expect("pod de format valide")];
    stream.connect(
        spa::utils::Direction::Input,
        None,
        flags | pw::stream::StreamFlags::MAP_BUFFERS | pw::stream::StreamFlags::RT_PROCESS,
        &mut params,
    )?;
    Ok(Box::new((stream, listener)))
}

struct TranslationData {
    consumer: rtrb::Consumer<f32>,
    playout: PlayoutBuffer,
    ducker: Option<Ducker>,
    stats: Arc<IncomingStats>,
    scratch: Vec<f32>,
    epoch: Instant,
}

fn output_props(name: &str, output: Option<&str>) -> pw::properties::PropertiesBox {
    let mut props = group_props(name, "Playback");
    if let Some(output) = output {
        props.insert(*pw::keys::TARGET_OBJECT, output);
    }
    props
}

/// Traduction → casque ; en mode « Baissé », calcule le gain de l'original.
fn start_translation_playback(
    core: &pw::core::CoreRc,
    setup: &IncomingSetup,
    consumer: rtrb::Consumer<f32>,
    ducking: bool,
    stats: Arc<IncomingStats>,
) -> Result<Keepalive, AudioError> {
    let floor = match setup.mode {
        OriginalMix::Ducked { level } => level,
        _ => 1.0,
    };
    let stream = pw::stream::StreamRc::new(
        core.clone(),
        "voxbridge-traduction",
        output_props("voxbridge_translation", setup.output.as_deref()),
    )?;
    let listener = stream
        .add_local_listener_with_user_data(TranslationData {
            consumer,
            playout: PlayoutBuffer::new(setup.playout),
            ducker: ducking
                .then(|| Ducker::new(setup.translation_rate, floor, DuckerTiming::default())),
            stats,
            scratch: vec![0.0; SCRATCH],
            epoch: Instant::now(),
        })
        .process(|stream, data| {
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            let requested = buffer.requested() as usize;
            let d = &mut buffer.datas_mut()[0];
            let Some(slice) = d.data() else {
                return;
            };
            let n = frames_to_fill(requested, slice.len() / 4).min(SCRATCH);
            let plan = data.playout.plan(
                data.consumer.slots(),
                n,
                data.epoch.elapsed().as_nanos() as u64,
            );
            read_into(&mut data.consumer, plan.discard, None);
            let out = &mut data.scratch[..n];
            read_into(&mut data.consumer, plan.play, Some(&mut out[..plan.play]));
            out[plan.play..].fill(0.0);
            if let Some(ducker) = &mut data.ducker {
                ducker.set_floor(f32::from_bits(
                    data.stats.duck_floor.load(Ordering::Relaxed),
                ));
                let gain = ducker.advance(out);
                data.stats
                    .duck_gain
                    .store(gain.to_bits(), Ordering::Relaxed);
            }
            for (dst, s) in slice.as_chunks_mut::<4>().0.iter_mut().zip(out.iter()) {
                *dst = s.to_le_bytes();
            }
            let counters = &data.stats.translation;
            counters.delivered.fetch_add(n as u64, Ordering::Relaxed);
            counters.store(data.playout.stats(), data.consumer.slots());
            let chunk = d.chunk_mut();
            *chunk.offset_mut() = 0;
            *chunk.stride_mut() = 4;
            *chunk.size_mut() = (n * 4) as u32;
        })
        .register()?;
    let format = format::f32(setup.translation_rate, 1);
    let mut params = [Pod::from_bytes(&format).expect("pod de format valide")];
    stream.connect(
        spa::utils::Direction::Output,
        None,
        pw::stream::StreamFlags::AUTOCONNECT
            | pw::stream::StreamFlags::MAP_BUFFERS
            | pw::stream::StreamFlags::RT_PROCESS,
        &mut params,
    )?;
    Ok(Box::new((stream, listener)))
}

struct OriginalCaptureData {
    producer: rtrb::Producer<f32>,
    stats: Arc<IncomingStats>,
}

struct OriginalPlaybackData {
    consumer: rtrb::Consumer<f32>,
    playout: PlayoutBuffer,
    gain: f32,
    stats: Arc<IncomingStats>,
    scratch: Vec<f32>,
    epoch: Instant,
}

/// Original (moniteur du null sink, 48 kHz stéréo) → casque, avec le gain du ducker.
fn start_original_replay(
    core: &pw::core::CoreRc,
    setup: &IncomingSetup,
    stats: Arc<IncomingStats>,
) -> Result<Keepalive, AudioError> {
    let (producer, consumer) = rtrb::RingBuffer::new(ORIGINAL_RATE as usize * ORIGINAL_CHANNELS);

    let mut props = group_props("voxbridge_original_capture", "Capture");
    props.insert(*pw::keys::TARGET_OBJECT, REDIRECT_SINK);
    props.insert(*pw::keys::STREAM_CAPTURE_SINK, "true");
    props.insert(*pw::keys::NODE_DONT_RECONNECT, "true");
    let capture = pw::stream::StreamRc::new(core.clone(), "voxbridge-original-capture", props)?;
    let capture_listener = capture
        .add_local_listener_with_user_data(OriginalCaptureData {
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
            // Trames entières seulement, pour ne jamais décaler les canaux.
            let n =
                (samples.len().min(data.producer.slots()) / ORIGINAL_CHANNELS) * ORIGINAL_CHANNELS;
            if n > 0
                && let Ok(chunk) = data.producer.write_chunk_uninit(n)
            {
                chunk.fill_from_iter(samples[..n].iter().map(|&b| f32::from_le_bytes(b)));
            }
            if n < samples.len() {
                data.stats
                    .original_capture_overflow
                    .fetch_add((samples.len() - n) as u64, Ordering::Relaxed);
            }
        })
        .register()?;
    let format = format::f32(ORIGINAL_RATE, ORIGINAL_CHANNELS);
    let mut params = [Pod::from_bytes(&format).expect("pod de format valide")];
    capture.connect(
        spa::utils::Direction::Input,
        None,
        pw::stream::StreamFlags::AUTOCONNECT
            | pw::stream::StreamFlags::MAP_BUFFERS
            | pw::stream::StreamFlags::RT_PROCESS,
        &mut params,
    )?;

    // Deux quanta d'avance (~43 ms) : absorbe l'ordre d'exécution des deux flux
    // et, si les horloges différaient malgré node.group, une dérive lente.
    let playout = PlayoutConfig::from_ms(ORIGINAL_RATE, 45, 45, 150);
    let playback = pw::stream::StreamRc::new(
        core.clone(),
        "voxbridge-original",
        output_props("voxbridge_original", setup.output.as_deref()),
    )?;
    let playback_listener = playback
        .add_local_listener_with_user_data(OriginalPlaybackData {
            consumer,
            playout: PlayoutBuffer::new(playout),
            gain: 1.0,
            stats,
            scratch: vec![0.0; SCRATCH],
            epoch: Instant::now(),
        })
        .process(|stream, data| {
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            let requested = buffer.requested() as usize;
            let d = &mut buffer.datas_mut()[0];
            let Some(slice) = d.data() else {
                return;
            };
            let capacity = slice.len() / (4 * ORIGINAL_CHANNELS);
            let n = frames_to_fill(requested, capacity).min(SCRATCH / ORIGINAL_CHANNELS);
            let plan = data.playout.plan(
                data.consumer.slots() / ORIGINAL_CHANNELS,
                n,
                data.epoch.elapsed().as_nanos() as u64,
            );
            let out = &mut data.scratch[..n * ORIGINAL_CHANNELS];
            read_into(&mut data.consumer, plan.discard * ORIGINAL_CHANNELS, None);
            let played = plan.play * ORIGINAL_CHANNELS;
            read_into(&mut data.consumer, played, Some(&mut out[..played]));
            out[played..].fill(0.0);
            let target = data.stats.duck_gain();
            mix::apply_gain_ramp(out, ORIGINAL_CHANNELS, data.gain, target);
            data.gain = target;
            for (dst, s) in slice.as_chunks_mut::<4>().0.iter_mut().zip(out.iter()) {
                *dst = s.to_le_bytes();
            }
            let counters = &data.stats.original;
            counters.delivered.fetch_add(n as u64, Ordering::Relaxed);
            counters.store(
                data.playout.stats(),
                data.consumer.slots() / ORIGINAL_CHANNELS,
            );
            let chunk = d.chunk_mut();
            *chunk.offset_mut() = 0;
            *chunk.stride_mut() = (4 * ORIGINAL_CHANNELS) as i32;
            *chunk.size_mut() = (n * 4 * ORIGINAL_CHANNELS) as u32;
        })
        .register()?;
    let mut params = [Pod::from_bytes(&format).expect("pod de format valide")];
    playback.connect(
        spa::utils::Direction::Output,
        None,
        pw::stream::StreamFlags::AUTOCONNECT
            | pw::stream::StreamFlags::MAP_BUFFERS
            | pw::stream::StreamFlags::RT_PROCESS,
        &mut params,
    )?;
    Ok(Box::new((
        capture,
        capture_listener,
        playback,
        playback_listener,
    )))
}

/// Trames à produire : celles demandées, sinon une valeur raisonnable.
fn frames_to_fill(requested: usize, capacity: usize) -> usize {
    if requested > 0 {
        requested.min(capacity)
    } else {
        capacity.min(1024)
    }
}

/// Lit `n` échantillons du ring dans `out`, ou les jette si `out` est `None`.
fn read_into(consumer: &mut rtrb::Consumer<f32>, n: usize, out: Option<&mut [f32]>) {
    if n == 0 {
        return;
    }
    let Ok(chunk) = consumer.read_chunk(n) else {
        return;
    };
    if let Some(out) = out {
        let (a, b) = chunk.as_slices();
        out[..a.len()].copy_from_slice(a);
        out[a.len()..a.len() + b.len()].copy_from_slice(b);
    }
    chunk.commit_all();
}

// ------------------------------------------------- état de redirection (M1)

/// Fichier d'état de la redirection en cours (M1) ; absent hors redirection.
pub fn redirect_state_file() -> Option<PathBuf> {
    state_file()
}

fn state_file() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(base.join("voxbridge/redirect.state"))
}

/// Format texte : `sink_serial=<serial>` puis une ligne `stream=<id>` par flux.
fn save_redirect_state(sink_serial: &str, streams: &BTreeSet<u32>) {
    let Some(path) = state_file() else {
        return;
    };
    let mut text = format!("sink_serial={sink_serial}\n");
    for id in streams {
        text += &format!("stream={id}\n");
    }
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = write_atomic(&path, &text);
}

/// Fichier temporaire puis renommage : un plantage pendant l'écriture laisse
/// l'ancienne version, jamais un fichier tronqué (relu au démarrage suivant).
fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    let tmp = path.with_extension("state.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

fn remove_redirect_state() {
    if let Some(path) = state_file() {
        let _ = std::fs::remove_file(path);
    }
}

/// `sink_serial` d'une redirection laissée par un voxbridge qui s'est arrêté
/// sans la défaire (plantage, `kill -9`).
pub(crate) fn stale_redirect_serial() -> Option<String> {
    parse_state(&std::fs::read_to_string(state_file()?).ok()?)
}

fn parse_state(text: &str) -> Option<String> {
    text.lines()
        .find_map(|l| l.strip_prefix("sink_serial="))
        .map(str::to_owned)
}

/// Efface les `target.object` qui pointent vers l'ancien null sink.
pub(crate) fn clean_stale_redirects(
    metadata: &pw::metadata::Metadata,
    targets: &BTreeMap<u32, String>,
    stale_serial: &str,
) -> usize {
    let mut cleaned = 0;
    for (subject, value) in targets {
        if value == stale_serial {
            metadata.set_property(*subject, "target.object", None, None);
            cleaned += 1;
        }
    }
    remove_redirect_state();
    cleaned
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_to_fill_prefers_requested() {
        assert_eq!(frames_to_fill(480, 8_192), 480);
        assert_eq!(frames_to_fill(10_000, 8_192), 8_192);
        assert_eq!(frames_to_fill(0, 8_192), 1_024);
    }

    #[test]
    fn read_into_handles_wraparound_and_discard() {
        let (mut p, mut c) = rtrb::RingBuffer::new(4);
        for v in [1.0, 2.0, 3.0] {
            p.push(v).unwrap();
        }
        read_into(&mut c, 2, None);
        for v in [4.0, 5.0, 6.0] {
            p.push(v).unwrap();
        }
        let mut out = [0.0; 4];
        read_into(&mut c, 4, Some(&mut out));
        assert_eq!(out, [3.0, 4.0, 5.0, 6.0]);
    }

    #[test]
    fn state_format_roundtrip() {
        assert_eq!(
            parse_state("sink_serial=4515\nstream=95\nstream=97\n").as_deref(),
            Some("4515")
        );
        assert_eq!(parse_state("stream=95\n"), None);
    }

    #[test]
    fn state_is_replaced_atomically() {
        let dir = std::env::temp_dir().join(format!("voxbridge-etat-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("redirect.state");
        write_atomic(&path, "sink_serial=1\n").unwrap();
        write_atomic(&path, "sink_serial=2\n").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "sink_serial=2\n");
        let names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["redirect.state"]);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
