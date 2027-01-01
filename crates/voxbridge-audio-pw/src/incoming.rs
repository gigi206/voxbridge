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

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use pipewire as pw;
use pw::properties::properties;
use pw::spa;
use voxbridge_core::config::{OWN_APP_NAME, OriginalMix};
use voxbridge_core::mix::{self, CaptureMethod, Ducker, DuckerTiming};
use voxbridge_core::playout::{PlayoutBuffer, PlayoutConfig};

use crate::app_capture::{DirectLinks, app_streams, capture_node};
use crate::defaults::{Defaults, Targets};
use crate::graph::{Graph, NodeInfo};
use crate::mic::CaptureStats;
use crate::streams::{self, Flow};
use crate::thread::{AudioError, Connections, Keepalive};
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
    redirects: Redirects,
    others: Others,
    doubts: Doubts,
    // M2 ; rien à relier quand le moteur écoute l'appli lui-même.
    links: Option<DirectLinks>,
    keepalive: Vec<Keepalive>,
}

impl IncomingSession {
    /// `engine_producer` : son de l'appli pour le moteur ; aucun : le moteur
    /// l'écoute lui-même. `owed` : la sortie de l'appli, pas encore rendue
    /// depuis la session d'avant.
    pub(crate) fn start(
        cores: &Connections,
        setup: IncomingSetup,
        owed: Option<Target>,
        engine_producer: Option<rtrb::Producer<f32>>,
        translation_consumer: rtrb::Consumer<f32>,
    ) -> Result<(Self, Arc<IncomingStats>), AudioError> {
        let core = &cores.streams;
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

        let listens_here = engine_producer.is_some();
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
                redirects: Redirects {
                    left: owed,
                    ..Redirects::default()
                },
                others: Others::default(),
                doubts: Doubts::default(),
                links: listens_here.then(|| DirectLinks::new(cores, capture_node(CAPTURE_NODE))),
                keepalive,
            },
            stats,
        ))
    }

    /// Applique la capture à l'état courant du graphe ; appelée à chaque changement.
    pub(crate) fn sync(&mut self, graph: &Graph, defaults: &Defaults) {
        let nodes = &graph.nodes;
        let apps = app_streams(&self.setup.app, nodes);
        let count = |streams| self.stats.app_streams.store(streams, Ordering::Relaxed);
        match self.method {
            CaptureMethod::NullSinkRedirect => {
                count(apps.len() as u64);
                if self.sink_serial.is_none() {
                    self.sink_serial = nodes
                        .values()
                        .find(|n| n.name == REDIRECT_SINK)
                        .map(|n| n.serial.clone());
                }
                let (Some(serial), true) = (&self.sink_serial, defaults.bound()) else {
                    return;
                };
                // Rendue avant d'envoyer : l'envoi y écrit.
                let (to_redirect, sent_here) = {
                    let (table, now) = (defaults.table(), Instant::now());
                    let (targets, app) = (&table.targets, &self.setup.app);
                    (
                        self.redirects.follow(&apps, targets, serial, now),
                        self.others.sent_here(app, nodes, targets, serial, now),
                    )
                };
                if !to_redirect.is_empty() {
                    // État écrit avant la redirection : un plantage reste réparable.
                    save_redirect_state(serial, &self.redirects.before());
                }
                for id in to_redirect {
                    defaults.send(id, Some(&Target::node(serial)));
                }
                for id in sent_here {
                    defaults.send(id, None);
                }
            }
            CaptureMethod::DirectLinks => count(match &mut self.links {
                Some(links) => links.sync(&apps, nodes, &graph.ports),
                None => apps.len() as u64,
            }),
        }
    }

    /// Faut-il relire la table des cibles ? Un lien la dément : une annonce
    /// s'est perdue (voir [`crate::defaults`]).
    pub(crate) fn doubts(&mut self, graph: &Graph, targets: &Targets) -> bool {
        let Some(serial) = &self.sink_serial else {
            return false;
        };
        let against = graph.links_against(targets, serial);
        self.doubts.raised(against, Instant::now())
    }

    /// Repose les redirections dans une nouvelle métadonnée `default` ; les
    /// cibles d'avant sont gardées.
    pub(crate) fn redirect_again(&self, defaults: &Defaults) {
        if let Some(serial) = &self.sink_serial {
            for &id in self.redirects.streams.keys() {
                defaults.send(id, Some(&Target::node(serial)));
            }
        }
    }

    /// Un nœud ou un port a disparu.
    pub(crate) fn on_removed(&mut self, id: u32) {
        self.redirects.gone(id);
        if let Some(links) = &mut self.links {
            links.on_removed(id);
        }
    }

    /// Remet chaque flux redirigé sur son routage d'origine, sauf ceux que
    /// l'utilisateur a déplacés entre-temps.
    pub(crate) fn restore(&mut self, defaults: &Defaults) {
        let serial = self.sink_serial.as_deref();
        for (id, before) in self.redirects.before() {
            let current = defaults.table().targets.get(&id).cloned();
            if !moved_by_someone_else(current.as_ref(), before, serial) {
                defaults.send(id, before);
            }
        }
        if self.method == CaptureMethod::NullSinkRedirect {
            remove_redirect_state();
        }
    }

    /// L'appli et la sortie choisie pour elle, quand aucun flux n'est là pour
    /// la retrouver à l'arrêt.
    pub(crate) fn owed(&self) -> Option<Owed> {
        let nobody = self.redirects.streams.is_empty();
        let target = self.redirects.left.clone().filter(|_| nobody)?;
        Some(Owed {
            app: self.setup.app.clone(),
            target,
            sink_serial: self.sink_serial.clone()?,
            settling: None,
        })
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
        self.links = None;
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

/// Un flux nouveau : WirePlumber y repose la sortie retenue pour l'appli un
/// peu après son arrivée, par-dessus notre redirection.
const SETTLING: Duration = Duration::from_secs(1);

/// Flux redirigés, et la sortie que chacun retrouvera.
#[derive(Default)]
struct Redirects {
    streams: BTreeMap<u32, Redirected>,
    /// Sortie choisie pour l'appli, d'un flux redirigé qui s'en est allé :
    /// WirePlumber n'a retenu que la nôtre, le flux suivant en hérite.
    left: Option<Target>,
}

struct Redirected {
    before: Option<Target>,
    /// Arrivé sans sortie à lui : jusqu'à quand celle qui apparaît est celle
    /// que WirePlumber repose, et non un choix fait pendant la traduction.
    settling: Option<Instant>,
}

impl Redirects {
    /// Suit les flux `apps` de l'appli ; rend ceux à rediriger maintenant vers
    /// notre sortie, de numéro de série `ours`.
    fn follow(
        &mut self,
        apps: &BTreeSet<u32>,
        targets: &BTreeMap<u32, Target>,
        ours: &str,
        now: Instant,
    ) -> Vec<u32> {
        let gone: Vec<u32> = self.streams.keys().copied().collect();
        for id in gone.into_iter().filter(|id| !apps.contains(id)) {
            self.gone(id);
        }
        // Pour un flux de plus : WirePlumber n'a retenu que notre sortie.
        let known = self.left.clone();
        let known = known.or_else(|| self.streams.values().find_map(|s| s.before.clone()));
        let mut to_redirect = Vec::new();
        for &id in apps {
            let chosen = targets.get(&id).filter(|t| !t.is_ours(ours)).cloned();
            match self.streams.entry(id) {
                Entry::Vacant(slot) => {
                    slot.insert(Redirected {
                        settling: chosen.is_none().then(|| now + SETTLING),
                        before: chosen.or_else(|| known.clone()),
                    });
                }
                Entry::Occupied(mut slot) => {
                    let stream = slot.get_mut();
                    if chosen.is_none() || stream.settling.is_none_or(|end| now >= end) {
                        continue;
                    }
                    stream.before = chosen;
                }
            }
            to_redirect.push(id);
        }
        to_redirect
    }

    fn gone(&mut self, id: u32) {
        let before = self.streams.remove(&id).and_then(|s| s.before);
        self.left = before.or(self.left.take());
    }

    fn before(&self) -> BTreeMap<u32, Option<&Target>> {
        let streams = self.streams.iter();
        streams.map(|(&id, s)| (id, s.before.as_ref())).collect()
    }
}

/// Flux des autres applis, et leur arrivée. WirePlumber retient notre sortie,
/// par son nom, pour une appli traduite dont plus rien ne jouait à l'arrêt : il
/// y envoie son flux suivant, qui serait traduit avec l'appli d'aujourd'hui.
#[derive(Default)]
struct Others(BTreeMap<u32, Instant>);

impl Others {
    /// Ceux que WirePlumber vient d'envoyer sur notre sortie, de numéro de
    /// série `ours` ; plus tard, c'est l'utilisateur.
    fn sent_here(
        &mut self,
        translated: &str,
        nodes: &BTreeMap<u32, NodeInfo>,
        targets: &BTreeMap<u32, Target>,
        ours: &str,
        now: Instant,
    ) -> Vec<u32> {
        let other = |n: &NodeInfo| {
            n.class == "Stream/Output/Audio" && n.app != translated && n.app != OWN_APP_NAME
        };
        self.0.retain(|id, _| nodes.get(id).is_some_and(other));
        for node in nodes.values().filter(|n| other(n)) {
            self.0.entry(node.id).or_insert(now);
        }
        let new = self.0.iter().filter(|(_, came)| now < **came + SETTLING);
        new.map(|(&id, _)| id)
            .filter(|id| targets.get(id).is_some_and(|t| t.is_ours(ours)))
            .collect()
    }
}

/// Un lien dément la table des cibles depuis ce temps : WirePlumber a eu celui
/// de suivre notre redirection, la table a sans doute tort.
const DOUBT: Duration = Duration::from_millis(200);

/// Liens qui démentent la table des cibles.
#[derive(Default)]
struct Doubts(BTreeMap<u32, Doubt>);

struct Doubt {
    since: Instant,
    /// Âge auquel relire la table pour ce lien.
    next: Duration,
}

impl Doubts {
    /// Vrai quand un lien de `against`, ceux du moment, y est depuis [`DOUBT`],
    /// puis de plus en plus rarement : WirePlumber a pu tarder et son annonce se
    /// perdre après la relecture, ou la table avoir raison (un branchement fait
    /// à la main).
    fn raised(&mut self, against: BTreeSet<u32>, now: Instant) -> bool {
        self.0.retain(|link, _| against.contains(link));
        let mut raised = false;
        for link in against {
            let doubt = self.0.entry(link).or_insert(Doubt {
                since: now,
                next: DOUBT,
            });
            if now >= doubt.since + doubt.next {
                doubt.next *= 2;
                raised = true;
            }
        }
        raised
    }
}

/// La sortie choisie pour une appli dont aucun flux ne restait à l'arrêt de la
/// traduction : à rendre au premier qui revient, tant que voxbridge est ouvert.
pub(crate) struct Owed {
    pub(crate) app: String,
    pub(crate) target: Target,
    sink_serial: String,
    /// Un flux est revenu : jusqu'à quand WirePlumber peut encore y reposer la
    /// nôtre, si une autre appli est traduite.
    settling: Option<Instant>,
}

impl Owed {
    /// Rend leur sortie aux flux revenus, sauf à ceux qui en ont une autre ;
    /// vrai : c'est fini.
    pub(crate) fn pay(
        &mut self,
        defaults: &Defaults,
        nodes: &BTreeMap<u32, NodeInfo>,
        now: Instant,
    ) -> bool {
        let unpaid = self.unpaid(nodes, &defaults.table().targets);
        for id in unpaid {
            defaults.send(id, Some(&self.target));
        }
        if self.settling.is_none() && !app_streams(&self.app, nodes).is_empty() {
            self.settling = Some(now + SETTLING);
        }
        self.settling.is_some_and(|end| now >= end)
    }

    /// Les flux de l'appli sans sortie à eux : aucune, ou la nôtre, celle de
    /// la traduction finie comme celle d'une autre appli, de même nom.
    fn unpaid(&self, nodes: &BTreeMap<u32, NodeInfo>, targets: &BTreeMap<u32, Target>) -> Vec<u32> {
        let sink = nodes.values().find(|n| n.name == REDIRECT_SINK);
        let ours = |t: &Target| {
            t.is_ours(&self.sink_serial) || sink.is_some_and(|sink| t.is_ours(&sink.serial))
        };
        app_streams(&self.app, nodes)
            .into_iter()
            .filter(|id| targets.get(id).is_none_or(ours))
            .collect()
    }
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

impl Target {
    /// Le nœud de numéro de série `serial`.
    pub(crate) fn node(serial: &str) -> Self {
        Self {
            kind: Some("Spa:Id".into()),
            value: serial.into(),
        }
    }

    /// Notre sortie, de numéro de série `serial` : jamais la sortie choisie
    /// pour une appli, même reposée par WirePlumber.
    pub(crate) fn is_ours(&self, serial: &str) -> bool {
        self.value == serial || self.value == REDIRECT_SINK
    }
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
fn state_text(sink_serial: &str, streams: &BTreeMap<u32, Option<&Target>>) -> String {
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

fn save_redirect_state(sink_serial: &str, streams: &BTreeMap<u32, Option<&Target>>) {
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
/// Pas si sa cible est celle d'avant, ou aucune : personne ne lui en a choisi
/// une.
fn moved_by_someone_else(
    current: Option<&Target>,
    before: Option<&Target>,
    serial: Option<&str>,
) -> bool {
    current.is_some_and(|t| !t.is_ours(serial.unwrap_or(REDIRECT_SINK)) && Some(t) != before)
}

/// Rend leur cible d'avant aux flux qui pointent encore vers l'ancien null sink.
pub(crate) fn clean_stale_redirects(defaults: &Defaults, stale: &Stale) -> usize {
    let mut left = defaults.table().targets.clone();
    left.retain(|_, target| target.value == stale.sink_serial);
    for &stream in left.keys() {
        defaults.send(stream, stale.before.get(&stream));
    }
    remove_redirect_state();
    left.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// À l'arrêt, une appli que l'utilisateur vient d'envoyer ailleurs y reste.
    #[test]
    fn only_an_app_moved_by_the_user_stays_where_it_is() {
        let target = Target::node;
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

    /// Un flux qui revient, ou qui arrive pendant la traduction, garde la sortie
    /// choisie pour l'appli : celle du flux d'avant, ou celle que WirePlumber
    /// repose juste après notre redirection.
    #[test]
    fn a_new_stream_keeps_the_output_chosen_for_the_app() {
        let target = Target::node;
        let (ours, headset, speakers) = (target("90"), target("77"), target("81"));
        let now = Instant::now();
        let soon = now + Duration::from_millis(100);
        let later = now + SETTLING;
        let at = |id: u32, t: &Target| BTreeMap::from([(id, t.clone())]);
        let mut r = Redirects::default();
        let follow = |r: &mut Redirects, id: u32, targets, now| {
            r.follow(&BTreeSet::from([id]), &targets, "90", now)
        };
        // Son choix est déjà connu ; notre redirection revient en écho.
        assert_eq!(follow(&mut r, 5, at(5, &headset), now), [5]);
        assert!(follow(&mut r, 5, at(5, &ours), soon).is_empty());
        // Vidéo suivante : WirePlumber repose la nôtre, le choix est hérité.
        assert_eq!(follow(&mut r, 6, at(6, &ours), soon), [6]);
        assert_eq!(r.before(), BTreeMap::from([(6, Some(&headset))]));
        r.gone(6);
        assert_eq!(r.left, Some(headset.clone()));

        // Deux flux à la fois : le second en hérite aussi, l'autre encore là ;
        // présents tous deux au départ, chacun garde la sienne.
        let both = BTreeSet::from([5, 6]);
        let mut r = Redirects::default();
        follow(&mut r, 5, at(5, &headset), now);
        let targets = BTreeMap::from([(5, ours.clone()), (6, ours.clone())]);
        assert_eq!(r.follow(&both, &targets, "90", soon), [6]);
        let chosen = Some(&headset);
        assert_eq!(r.before(), BTreeMap::from([(5, chosen), (6, chosen)]));
        let mut r = Redirects::default();
        r.follow(&both, &at(5, &headset), "90", now);
        assert_eq!(r.before(), BTreeMap::from([(5, chosen), (6, None)]));

        // Le choix retenu arrive après nous : repris, et redirigé de nouveau.
        let mut r = Redirects::default();
        assert_eq!(follow(&mut r, 7, BTreeMap::new(), now), [7]);
        assert_eq!(follow(&mut r, 7, at(7, &headset), soon), [7]);
        assert!(follow(&mut r, 7, at(7, &ours), soon).is_empty());
        // Plus tard, c'est l'utilisateur qui l'envoie ailleurs.
        assert!(follow(&mut r, 7, at(7, &speakers), later).is_empty());
        assert_eq!(r.before(), BTreeMap::from([(7, Some(&headset))]));
    }

    /// Un flux d'une autre appli, envoyé sur notre sortie à son arrivée, en
    /// repart ; l'appli traduite, et ce que l'utilisateur y met plus tard, non.
    #[test]
    fn another_app_sent_to_our_output_leaves_it() {
        let ours = Target {
            kind: Some("Spa:Id".into()),
            value: "90".into(),
        };
        let stream = |id: u32, app: &str| {
            let node = NodeInfo {
                id,
                class: "Stream/Output/Audio".into(),
                app: app.into(),
                ..Default::default()
            };
            (id, node)
        };
        let nodes = BTreeMap::from([
            stream(1, "Discord"),
            stream(2, "Firefox"),
            stream(3, "Firefox"),
            stream(4, OWN_APP_NAME),
        ]);
        let on_ours = |ids: &[u32]| ids.iter().map(|&id| (id, ours.clone())).collect();
        let targets: BTreeMap<_, _> = on_ours(&[1, 2, 4]);
        let mut others = Others::default();
        let now = Instant::now();
        let mut sent = |targets: &_, now| others.sent_here("Discord", &nodes, targets, "90", now);
        assert_eq!(sent(&targets, now), [2]);
        let later = now + SETTLING;
        assert!(sent(&on_ours(&[1, 2, 3, 4]), later).is_empty());
    }

    /// La table n'est relue que pour un lien qui la dément un moment, le temps
    /// que WirePlumber suive, puis de plus en plus rarement.
    #[test]
    fn a_link_that_lasts_raises_fewer_and_fewer_doubts() {
        let mut doubts = Doubts::default();
        let start = Instant::now();
        let mut raised = |links: &[u32], ms| {
            let now = start + Duration::from_millis(ms);
            doubts.raised(links.iter().copied().collect(), now)
        };
        assert!(!raised(&[7], 0));
        assert!(!raised(&[], 100));
        // Parti entre-temps : il repart de zéro.
        assert!(!raised(&[7], 200));
        assert!(!raised(&[7, 8], 399));
        assert!(raised(&[7, 8], 400));
        assert!(!raised(&[7, 8], 598));
        assert!(raised(&[7, 8], 600));
        assert!(!raised(&[7], 999));
        assert!(raised(&[7], 1_000));
        assert!(!raised(&[7], 1_799));
    }

    /// La sortie due va aux flux qui n'en ont pas, ou qui ont celle d'une
    /// traduction : la leur, finie, ou celle d'une autre appli.
    #[test]
    fn an_owed_output_goes_to_the_streams_without_one() {
        let target = Target::node;
        let owed = Owed {
            app: "Firefox".into(),
            target: target("77"),
            sink_serial: "90".into(),
            settling: None,
        };
        let node = |id: u32, class: &str, name: &str, app: &str, serial: &str| {
            let node = NodeInfo {
                id,
                class: class.into(),
                name: name.into(),
                app: app.into(),
                serial: serial.into(),
                ..Default::default()
            };
            (id, node)
        };
        let video = |id| node(id, "Stream/Output/Audio", "video", "Firefox", "1");
        let mut nodes = BTreeMap::from([video(1), video(2), video(3), video(4)]);
        let targets = BTreeMap::from([(2, target("90")), (3, target("95")), (4, target("81"))]);
        assert_eq!(owed.unpaid(&nodes, &targets), [1, 2]);
        nodes.extend([node(9, "Audio/Sink", REDIRECT_SINK, "", "95")]);
        assert_eq!(owed.unpaid(&nodes, &targets), [1, 2, 3]);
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
        let streams = BTreeMap::from([(95, Some(&chosen)), (96, None), (97, Some(&named))]);
        let stale = parse_state(&state_text("4515", &streams)).unwrap();
        assert_eq!(stale.sink_serial, "4515");
        assert_eq!(stale.before, BTreeMap::from([(95, chosen), (97, named)]));
        // Écrit par une version d'avant : sans cible.
        let old = parse_state("sink_serial=4515\nstream=95\n").unwrap();
        assert!(old.before.is_empty());
        assert_eq!(parse_state("stream=95\n"), None);
    }
}
