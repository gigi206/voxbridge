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

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::Instant;

use pipewire as pw;
use pw::properties::properties;
use pw::spa;
use voxbridge_core::config::{OWN_APP_NAME, OriginalMix};
use voxbridge_core::mix::{self, CaptureMethod, Ducker, DuckerTiming};
use voxbridge_core::playout::{PlayoutBuffer, PlayoutConfig};

use crate::app_capture::{DirectLinks, app_streams, capture_node};
use crate::graph::{NodeInfo, PortInfo};
use crate::mic::CaptureStats;
use crate::streams::{self, Flow};
use crate::thread::{AudioError, Keepalive};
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

/// Session active, réagit aux changements du graphe (flux de l'appli qui
/// apparaissent, ports, null sink).
pub(crate) struct IncomingSession {
    setup: IncomingSetup,
    method: CaptureMethod,
    stats: Arc<IncomingStats>,
    // M1
    sink: Option<pw::node::Node>,
    sink_serial: Option<String>,
    /// Flux redirigés, et la sortie que chacun avait choisie.
    redirected: BTreeMap<u32, Option<Target>>,
    // M2
    links: DirectLinks,
    keepalive: Vec<Keepalive>,
}

impl IncomingSession {
    /// `engine_producer` : son de l'appli pour le moteur ; aucun : le moteur
    /// l'écoute lui-même.
    pub(crate) fn start(
        core: &pw::core::CoreRc,
        setup: IncomingSetup,
        engine_producer: Option<rtrb::Producer<f32>>,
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

        if let Some(producer) = engine_producer {
            keepalive.push(start_engine_capture(
                core,
                &setup,
                method,
                producer,
                stats.clone(),
            )?);
        }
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
                redirected: BTreeMap::new(),
                links: DirectLinks::new(capture_node(CAPTURE_NODE)),
                keepalive,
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
        targets: &BTreeMap<u32, Target>,
        metadata: Option<&pw::metadata::Metadata>,
    ) {
        let apps = app_streams(&self.setup.app, nodes);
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
                self.redirected.retain(|id, _| apps.contains(id));
                for id in apps {
                    if let Entry::Vacant(slot) = self.redirected.entry(id) {
                        // Notre sortie n'est jamais « la cible d'avant » : un
                        // WirePlumber redémarré peut l'avoir reposée lui-même.
                        let before = targets
                            .get(&id)
                            .filter(|t| &t.value != serial && t.value != REDIRECT_SINK);
                        slot.insert(before.cloned());
                        // État écrit avant la redirection : un plantage reste réparable.
                        save_redirect_state(serial, &self.redirected);
                        redirect(metadata, id, serial);
                    }
                }
            }
            CaptureMethod::DirectLinks => self.links.sync(core, &apps, nodes, ports),
        }
    }

    /// Repose les redirections dans une nouvelle métadonnée `default` ; les
    /// cibles d'avant sont gardées.
    pub(crate) fn redirect_again(&self, metadata: &pw::metadata::Metadata) {
        if let Some(serial) = &self.sink_serial {
            for &id in self.redirected.keys() {
                redirect(metadata, id, serial);
            }
        }
    }

    /// Un nœud ou un port a disparu.
    pub(crate) fn on_removed(&mut self, id: u32) {
        self.redirected.remove(&id);
        self.links.on_removed(id);
    }

    /// Remet chaque flux redirigé sur son routage d'origine, sauf ceux que
    /// l'utilisateur a déplacés entre-temps. `targets` : cibles en place.
    pub(crate) fn restore(
        &mut self,
        metadata: Option<&pw::metadata::Metadata>,
        targets: &BTreeMap<u32, Target>,
    ) {
        if let Some(metadata) = metadata {
            let serial = self.sink_serial.as_deref();
            for (id, before) in std::mem::take(&mut self.redirected) {
                if !moved_by_someone_else(targets.get(&id), before.as_ref(), serial) {
                    set_target(metadata, id, before.as_ref());
                }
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

/// Envoie le flux `id` vers le nœud de numéro de série `serial`.
fn redirect(metadata: &pw::metadata::Metadata, id: u32, serial: &str) {
    metadata.set_property(id, "target.object", Some("Spa:Id"), Some(serial));
}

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
    let mut props = group_props(&capture_node(CAPTURE_NODE), "Capture");
    let (channels, autoconnect) = match method {
        CaptureMethod::NullSinkRedirect => {
            props.insert(*pw::keys::TARGET_OBJECT, REDIRECT_SINK);
            props.insert(*pw::keys::STREAM_CAPTURE_SINK, "true");
            props.insert(*pw::keys::NODE_DONT_RECONNECT, "true");
            (1, true)
        }
        CaptureMethod::DirectLinks => (2, false),
    };
    let stream = pw::stream::StreamRc::new(core.clone(), "voxbridge-capture-appli", props)?;
    let listener = stream
        .add_local_listener_with_user_data(EngineCaptureData {
            producer,
            channels,
            stats,
        })
        .process(|stream, data| {
            streams::capture(stream, |samples| {
                let (frames, lost) = streams::push_mono(&mut data.producer, samples, data.channels);
                let s = &data.stats.capture;
                s.frames.fetch_add(frames, Ordering::Relaxed);
                s.overflow.fetch_add(lost, Ordering::Relaxed);
            });
        })
        .register()?;
    let input = spa::utils::Direction::Input;
    streams::connect(&stream, input, autoconnect, setup.engine_rate, channels)?;
    Ok(Box::new(Flow::new(stream, listener)))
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
            streams::play(stream, 1, SCRATCH, |out| {
                let n = out.len();
                let plan = data.playout.plan(
                    data.consumer.slots(),
                    n,
                    data.epoch.elapsed().as_nanos() as u64,
                );
                streams::read_into(&mut data.consumer, plan.discard, None::<&mut [f32]>, |s| s);
                let mixed = &mut data.scratch[..n];
                let played = Some(&mut mixed[..plan.play]);
                streams::read_into(&mut data.consumer, plan.play, played, |s| s);
                mixed[plan.play..].fill(0.0);
                if let Some(ducker) = &mut data.ducker {
                    ducker.set_floor(f32::from_bits(
                        data.stats.duck_floor.load(Ordering::Relaxed),
                    ));
                    let gain = ducker.advance(mixed);
                    data.stats
                        .duck_gain
                        .store(gain.to_bits(), Ordering::Relaxed);
                }
                for (dst, s) in out.iter_mut().zip(mixed.iter()) {
                    *dst = s.to_le_bytes();
                }
                let counters = &data.stats.translation;
                counters.delivered.fetch_add(n as u64, Ordering::Relaxed);
                counters.store(data.playout.stats(), data.consumer.slots());
            });
        })
        .register()?;
    let output = spa::utils::Direction::Output;
    streams::connect(&stream, output, true, setup.translation_rate, 1)?;
    Ok(Box::new(Flow::new(stream, listener)))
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
            streams::capture(stream, |samples| {
                // Trames entières seulement, pour ne jamais décaler les canaux.
                let n = (samples.len().min(data.producer.slots()) / ORIGINAL_CHANNELS)
                    * ORIGINAL_CHANNELS;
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
            });
        })
        .register()?;
    let input = spa::utils::Direction::Input;
    streams::connect(&capture, input, true, ORIGINAL_RATE, ORIGINAL_CHANNELS)?;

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
            let max = SCRATCH / ORIGINAL_CHANNELS;
            streams::play(stream, ORIGINAL_CHANNELS, max, |out| {
                let n = out.len() / ORIGINAL_CHANNELS;
                let plan = data.playout.plan(
                    data.consumer.slots() / ORIGINAL_CHANNELS,
                    n,
                    data.epoch.elapsed().as_nanos() as u64,
                );
                let discarded = plan.discard * ORIGINAL_CHANNELS;
                streams::read_into(&mut data.consumer, discarded, None::<&mut [f32]>, |s| s);
                let mixed = &mut data.scratch[..n * ORIGINAL_CHANNELS];
                let played = plan.play * ORIGINAL_CHANNELS;
                let into = Some(&mut mixed[..played]);
                streams::read_into(&mut data.consumer, played, into, |s| s);
                mixed[played..].fill(0.0);
                let target = data.stats.duck_gain();
                mix::apply_gain_ramp(mixed, ORIGINAL_CHANNELS, data.gain, target);
                data.gain = target;
                for (dst, s) in out.iter_mut().zip(mixed.iter()) {
                    *dst = s.to_le_bytes();
                }
                let counters = &data.stats.original;
                counters.delivered.fetch_add(n as u64, Ordering::Relaxed);
                counters.store(
                    data.playout.stats(),
                    data.consumer.slots() / ORIGINAL_CHANNELS,
                );
            });
        })
        .register()?;
    let output = spa::utils::Direction::Output;
    streams::connect(&playback, output, true, ORIGINAL_RATE, ORIGINAL_CHANNELS)?;
    Ok(Box::new((
        Flow::new(capture, capture_listener),
        Flow::new(playback, playback_listener),
    )))
}

// ------------------------------------------------- état de redirection (M1)

/// Fichier d'état de la redirection en cours (M1) ; absent hors redirection.
pub fn redirect_state_file() -> Option<PathBuf> {
    state_file()
}

fn state_file() -> Option<PathBuf> {
    voxbridge_paths::state_file("redirect.state")
}

/// Cible `target.object` d'un flux : son type dans les métadonnées et sa
/// valeur (numéro de série ou nom du nœud).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Target {
    pub kind: Option<String>,
    pub value: String,
}

/// Rend à `stream` la cible `target` (aucune : la sortie par défaut).
fn set_target(metadata: &pw::metadata::Metadata, stream: u32, target: Option<&Target>) {
    metadata.set_property(
        stream,
        "target.object",
        target.and_then(|t| t.kind.as_deref()),
        target.map(|t| t.value.as_str()),
    );
}

/// Ce qu'une redirection laisse derrière un voxbridge arrêté sans la défaire
/// (plantage, `kill -9`).
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Stale {
    pub sink_serial: String,
    /// Cible d'avant des flux qui en avaient une.
    before: BTreeMap<u32, Target>,
}

/// Format texte : `sink_serial=<serial>` puis une ligne par flux,
/// `stream=<id>`, suivie de sa cible d'avant : ` <type ou -> <valeur>`.
fn state_text(sink_serial: &str, streams: &BTreeMap<u32, Option<Target>>) -> String {
    let mut text = format!("sink_serial={sink_serial}\n");
    for (id, before) in streams {
        text += &format!("stream={id}");
        if let Some(t) = before {
            text += &format!(" {} {}", t.kind.as_deref().unwrap_or("-"), t.value);
        }
        text.push('\n');
    }
    text
}

fn save_redirect_state(sink_serial: &str, streams: &BTreeMap<u32, Option<Target>>) {
    let Some(path) = state_file() else {
        return;
    };
    let text = state_text(sink_serial, streams);
    let _ = voxbridge_paths::write_atomic(&path, text.as_bytes());
}

fn remove_redirect_state() {
    if let Some(path) = state_file() {
        let _ = std::fs::remove_file(path);
    }
}

/// Redirection laissée par un voxbridge précédent.
pub(crate) fn stale_redirect() -> Option<Stale> {
    parse_state(&std::fs::read_to_string(state_file()?).ok()?)
}

fn parse_state(text: &str) -> Option<Stale> {
    let sink_serial = text
        .lines()
        .find_map(|l| l.strip_prefix("sink_serial="))?
        .to_owned();
    let before = text
        .lines()
        .filter_map(|l| {
            let (id, target) = l.strip_prefix("stream=")?.split_once(' ')?;
            let (kind, value) = target.split_once(' ')?;
            let target = Target {
                kind: (kind != "-").then(|| kind.to_owned()),
                value: value.to_owned(),
            };
            Some((id.parse().ok()?, target))
        })
        .collect();
    Some(Stale {
        sink_serial,
        before,
    })
}

/// Un flux redirigé vers `serial` a-t-il été déplacé par un autre que nous ?
/// Pas si sa cible est celle d'avant, ou aucune : arrêté juste après le départ,
/// l'écho de notre redirection n'est pas encore revenu.
fn moved_by_someone_else(
    current: Option<&Target>,
    before: Option<&Target>,
    serial: Option<&str>,
) -> bool {
    current.is_some_and(|t| {
        Some(t.value.as_str()) != serial && t.value != REDIRECT_SINK && Some(t) != before
    })
}

/// Rend leur cible d'avant aux flux qui pointent encore vers l'ancien null sink.
pub(crate) fn clean_stale_redirects(
    metadata: &pw::metadata::Metadata,
    targets: &BTreeMap<u32, Target>,
    stale: &Stale,
) -> usize {
    let mut cleaned = 0;
    for (subject, target) in targets {
        if target.value == stale.sink_serial {
            set_target(metadata, *subject, stale.before.get(subject));
            cleaned += 1;
        }
    }
    remove_redirect_state();
    cleaned
}

#[cfg(test)]
mod tests {
    use super::*;

    /// À l'arrêt, une appli que l'utilisateur vient d'envoyer ailleurs y reste.
    #[test]
    fn only_an_app_moved_by_the_user_stays_where_it_is() {
        let target = |value: &str| Target {
            kind: Some("Spa:Id".into()),
            value: value.into(),
        };
        let (ours, before, chosen) = (target("90"), target("77"), target("81"));
        let by_name = target(REDIRECT_SINK);
        let moved =
            |current, before| moved_by_someone_else(current, before, Some(ours.value.as_str()));
        assert!(moved(Some(&chosen), Some(&before)));
        assert!(moved(Some(&chosen), None));
        assert!(!moved(Some(&ours), Some(&before)));
        assert!(!moved(Some(&by_name), None));
        assert!(!moved(Some(&before), Some(&before)));
        assert!(!moved(None, Some(&before)));
    }

    #[test]
    fn state_format_roundtrip() {
        let chosen = Target {
            kind: Some("Spa:Id".into()),
            value: "77".into(),
        };
        let named = Target {
            kind: None,
            value: "sortie avec espaces".into(),
        };
        let streams = BTreeMap::from([
            (95, Some(chosen.clone())),
            (96, None),
            (97, Some(named.clone())),
        ]);
        let stale = parse_state(&state_text("4515", &streams)).unwrap();
        assert_eq!(stale.sink_serial, "4515");
        assert_eq!(stale.before, BTreeMap::from([(95, chosen), (97, named)]));
        // Écrit par une version d'avant : sans cible.
        let old = parse_state("sink_serial=4515\nstream=95\n").unwrap();
        assert!(old.before.is_empty());
        assert_eq!(parse_state("stream=95\n"), None);
    }
}
