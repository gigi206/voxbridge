//! Capture du micro physique vers un ring, au format attendu par le moteur.
//!
//! Micro débranché puis rebranché : le flux reste en place (sans lien) et
//! WirePlumber ne le relie pas au retour du micro (`node.dont-reconnect`,
//! vérifié en J4 sur le graphe réel). Au retour d'un nœud du même nom, le flux
//! est déconnecté puis reconnecté, et WirePlumber le relie à sa cible.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use pipewire as pw;
use pw::properties::properties;
use pw::spa;

use voxbridge_core::config::OWN_APP_NAME;

use crate::streams::{self, Flow};
use crate::thread::AudioError;

/// Délai avant de retenter une reconnexion qui a échoué.
const RETRY_AFTER: Duration = Duration::from_secs(1);

/// Compteurs mis à jour par le callback temps réel.
#[derive(Debug, Default)]
pub struct CaptureStats {
    /// Échantillons reçus de PipeWire.
    pub frames: AtomicU64,
    /// Échantillons perdus faute de place dans le ring (moteur en retard).
    pub overflow: AtomicU64,
    /// Le micro a disparu du graphe (débranché).
    pub unplugged: AtomicBool,
    /// Reconnexions au retour du micro.
    pub replugs: AtomicU64,
}

impl CaptureStats {
    pub fn snapshot(&self) -> (u64, u64) {
        (
            self.frames.load(Ordering::Relaxed),
            self.overflow.load(Ordering::Relaxed),
        )
    }

    /// Le micro a disparu, ne serait-ce qu'un moment : une partie manque.
    pub fn went_away(&self) -> bool {
        self.unplugged.load(Ordering::Relaxed) || self.replugs.load(Ordering::Relaxed) > 0
    }
}

struct MicData {
    producer: rtrb::Producer<f32>,
    stats: Arc<CaptureStats>,
}

/// Flux de capture du micro et suivi de sa cible dans le graphe.
pub(crate) struct MicCapture {
    flow: Flow<MicData>,
    rate: u32,
    target: String,
    /// Identifiant du nœud cible tant qu'il existe.
    target_id: Option<u32>,
    /// Reconnexion au micro revenu à retenter à cet instant (échec précédent).
    retry_at: Option<Instant>,
    stats: Arc<CaptureStats>,
}

impl MicCapture {
    /// Un nœud vient d'apparaître : si c'est le micro qui revient, on se reconnecte.
    pub(crate) fn on_node_added(&mut self, id: u32, name: &str) {
        if name != self.target || self.target_id == Some(id) {
            return;
        }
        let was_lost = self.target_id.is_none();
        self.target_id = Some(id);
        if was_lost {
            self.reconnect();
        }
    }

    pub(crate) fn on_node_removed(&mut self, id: u32) {
        if self.target_id == Some(id) {
            self.target_id = None;
            self.retry_at = None;
            self.stats.unplugged.store(true, Ordering::Relaxed);
        }
    }

    /// Minuteur du thread PipeWire : retente une reconnexion qui a échoué.
    pub(crate) fn retry_reconnect(&mut self, now: Instant) {
        if self.retry_at.is_some_and(|at| now >= at) && self.target_id.is_some() {
            self.reconnect();
        }
    }

    /// Le micro est revenu : déconnexion puis reconnexion du flux. En cas
    /// d'échec, le flux reste sans lien (l'entrée muette est comblée par le
    /// moteur) et l'essai est refait après `RETRY_AFTER`.
    fn reconnect(&mut self) {
        // Un flux jamais reconnecté peut être déjà déconnecté : sans importance.
        let _ = self.flow.stream.disconnect();
        let input = spa::utils::Direction::Input;
        if streams::connect(&self.flow.stream, input, true, self.rate, 1).is_ok() {
            self.retry_at = None;
            self.stats.unplugged.store(false, Ordering::Relaxed);
            self.stats.replugs.fetch_add(1, Ordering::Relaxed);
        } else {
            self.retry_at = Some(Instant::now() + RETRY_AFTER);
        }
    }
}

/// `node_name` : nom de notre flux (un par emplacement) ; `target_id` : nœud
/// du micro au démarrage (pour suivre sa disparition).
pub(crate) fn start(
    core: &pw::core::CoreRc,
    node_name: &str,
    target: &str,
    target_id: u32,
    rate: u32,
    producer: rtrb::Producer<f32>,
) -> Result<(MicCapture, Arc<CaptureStats>), AudioError> {
    let stream = pw::stream::StreamRc::new(
        core.clone(),
        "voxbridge-micro",
        properties! {
            *pw::keys::MEDIA_TYPE => "Audio",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Communication",
            *pw::keys::NODE_NAME => node_name,
            *pw::keys::APP_NAME => OWN_APP_NAME,
            *pw::keys::TARGET_OBJECT => target,
            // Ne jamais suivre la source par défaut : elle pourrait devenir le
            // micro virtuel. Ni une fois relié, ni quand le micro manque : le
            // flux l'attend (sans `linger`, WirePlumber peut le supprimer).
            *pw::keys::NODE_DONT_RECONNECT => "true",
            "node.dont-move" => "true",
            "node.dont-fallback" => "true",
            "node.linger" => "true",
        },
    )?;
    let stats = Arc::new(CaptureStats::default());
    let listener = stream
        .add_local_listener_with_user_data(MicData {
            producer,
            stats: stats.clone(),
        })
        .process(|stream, data| {
            streams::capture(stream, |samples| {
                let (frames, lost) = streams::push_mono(&mut data.producer, samples, 1);
                data.stats.frames.fetch_add(frames, Ordering::Relaxed);
                data.stats.overflow.fetch_add(lost, Ordering::Relaxed);
            });
        })
        .register()?;
    streams::connect(&stream, spa::utils::Direction::Input, true, rate, 1)?;
    Ok((
        MicCapture {
            flow: Flow::new(stream, listener),
            rate,
            target: target.to_owned(),
            target_id: Some(target_id),
            retry_at: None,
            stats: stats.clone(),
        },
        stats,
    ))
}
