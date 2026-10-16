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
use pw::spa::pod::Pod;

use voxbridge_core::config::OWN_APP_NAME;

use crate::format;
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
}

struct MicData {
    producer: rtrb::Producer<f32>,
    stats: Arc<CaptureStats>,
}

/// Flux de capture du micro et suivi de sa cible dans le graphe.
pub(crate) struct MicCapture {
    stream: pw::stream::StreamRc,
    _listener: pw::stream::StreamListener<MicData>,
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
        let _ = self.stream.disconnect();
        if connect(&self.stream, self.rate).is_ok() {
            self.retry_at = None;
            self.stats.unplugged.store(false, Ordering::Relaxed);
            self.stats.replugs.fetch_add(1, Ordering::Relaxed);
        } else {
            self.retry_at = Some(Instant::now() + RETRY_AFTER);
        }
    }
}

fn connect(stream: &pw::stream::StreamRc, rate: u32) -> Result<(), AudioError> {
    let format = format::f32(rate, 1);
    let mut params = [Pod::from_bytes(&format).expect("pod de format valide")];
    stream.connect(
        spa::utils::Direction::Input,
        None,
        pw::stream::StreamFlags::AUTOCONNECT
            | pw::stream::StreamFlags::MAP_BUFFERS
            | pw::stream::StreamFlags::RT_PROCESS,
        &mut params,
    )?;
    Ok(())
}

/// `node_name` : nom de notre flux (un par emplacement) ; `target_id` : nœud
/// du micro au démarrage (pour suivre sa disparition).
pub(crate) fn start(
    core: &pw::core::CoreRc,
    node_name: &str,
    target: &str,
    target_id: Option<u32>,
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
            // Ne jamais suivre la source par défaut : elle pourrait devenir le micro virtuel.
            *pw::keys::NODE_DONT_RECONNECT => "true",
            "node.dont-move" => "true",
        },
    )?;
    let stats = Arc::new(CaptureStats::default());
    let listener = stream
        .add_local_listener_with_user_data(MicData {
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
            let n = samples.len().min(data.producer.slots());
            if n > 0
                && let Ok(chunk) = data.producer.write_chunk_uninit(n)
            {
                chunk.fill_from_iter(samples[..n].iter().map(|&b| f32::from_le_bytes(b)));
            }
            data.stats
                .frames
                .fetch_add(samples.len() as u64, Ordering::Relaxed);
            data.stats
                .overflow
                .fetch_add((samples.len() - n) as u64, Ordering::Relaxed);
        })
        .register()?;
    connect(&stream, rate)?;
    Ok((
        MicCapture {
            stream,
            _listener: listener,
            rate,
            target: target.to_owned(),
            target_id,
            retry_at: None,
            stats: stats.clone(),
        },
        stats,
    ))
}
