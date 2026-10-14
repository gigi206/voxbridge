//! Capture du micro physique vers un ring, au format attendu par le moteur.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use pipewire as pw;
use pw::properties::properties;
use pw::spa;
use pw::spa::pod::Pod;

use voxbridge_core::config::OWN_APP_NAME;

use crate::format;
use crate::thread::AudioError;

/// Compteurs mis à jour par le callback temps réel.
#[derive(Debug, Default)]
pub struct CaptureStats {
    /// Échantillons reçus de PipeWire.
    pub frames: AtomicU64,
    /// Échantillons perdus faute de place dans le ring (moteur en retard).
    pub overflow: AtomicU64,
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

pub(crate) fn start(
    core: &pw::core::CoreRc,
    target: &str,
    rate: u32,
    producer: rtrb::Producer<f32>,
) -> Result<(Box<dyn std::any::Any>, Arc<CaptureStats>), AudioError> {
    let stream = pw::stream::StreamRc::new(
        core.clone(),
        "voxbridge-micro",
        properties! {
            *pw::keys::MEDIA_TYPE => "Audio",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Communication",
            *pw::keys::NODE_NAME => "voxbridge_mic_capture",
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
    Ok((Box::new((stream, listener)), stats))
}
