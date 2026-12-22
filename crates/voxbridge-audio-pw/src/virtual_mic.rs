//! Micro virtuel `translated_mic` : flux de sortie déclaré comme source
//! (`Audio/Source`), sans AUTOCONNECT (vérifié S-c : relié à aucune sortie).
//! Le callback applique la politique de tampon de `voxbridge_core::playout`.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use pipewire as pw;
use pw::properties::properties;
use pw::spa;
use voxbridge_core::config::{OWN_APP_NAME, VIRTUAL_MIC_NODE_NAME, virtual_mic_description};
use voxbridge_core::playout::{PlayoutBuffer, PlayoutConfig, PlayoutStats};

use crate::streams;
use crate::thread::AudioError;

/// Compteurs du tampon de sortie, lisibles depuis n'importe quel thread.
#[derive(Debug, Default)]
pub struct PlayoutCounters {
    pub delivered: AtomicU64,
    pub underruns: AtomicU64,
    pub discarded: AtomicU64,
    pub silence: AtomicU64,
    pub flushes: AtomicU64,
    /// Plus long trou, en échantillons.
    pub longest_gap: AtomicU64,
    /// Échantillons en attente au dernier cycle.
    pub fill: AtomicU64,
}

impl PlayoutCounters {
    pub(crate) fn store(&self, stats: PlayoutStats, fill: usize) {
        self.underruns.store(stats.underruns, Ordering::Relaxed);
        self.discarded.store(stats.discarded, Ordering::Relaxed);
        self.silence.store(stats.silence, Ordering::Relaxed);
        self.flushes.store(stats.flushes, Ordering::Relaxed);
        self.longest_gap.store(stats.longest_gap, Ordering::Relaxed);
        self.fill.store(fill as u64, Ordering::Relaxed);
    }
}

struct MicData {
    consumer: rtrb::Consumer<f32>,
    playout: PlayoutBuffer,
    counters: Arc<PlayoutCounters>,
    epoch: Instant,
}

pub(crate) fn start(
    core: &pw::core::CoreRc,
    consumer: rtrb::Consumer<f32>,
    rate: u32,
    playout: PlayoutConfig,
) -> Result<(Box<dyn std::any::Any>, Arc<PlayoutCounters>), AudioError> {
    let stream = pw::stream::StreamRc::new(
        core.clone(),
        "voxbridge-micro-traduit",
        properties! {
            *pw::keys::MEDIA_TYPE => "Audio",
            *pw::keys::MEDIA_ROLE => "Communication",
            *pw::keys::MEDIA_CLASS => "Audio/Source",
            *pw::keys::NODE_NAME => VIRTUAL_MIC_NODE_NAME,
            *pw::keys::APP_NAME => OWN_APP_NAME,
            *pw::keys::NODE_DESCRIPTION => virtual_mic_description(),
        },
    )?;
    let counters = Arc::new(PlayoutCounters::default());
    let listener = stream
        .add_local_listener_with_user_data(MicData {
            consumer,
            playout: PlayoutBuffer::new(playout),
            counters: counters.clone(),
            epoch: Instant::now(),
        })
        .process(|stream, data| {
            streams::play(stream, 1, usize::MAX, |out| {
                let n = out.len();
                let now_ns = data.epoch.elapsed().as_nanos() as u64;
                let plan = data.playout.plan(data.consumer.slots(), n, now_ns);
                streams::read_into(&mut data.consumer, plan.discard, None::<&mut [f32]>, |s| s);
                let played = Some(&mut out[..plan.play]);
                streams::read_into(&mut data.consumer, plan.play, played, f32::to_le_bytes);
                out[plan.play..].fill(0f32.to_le_bytes());
                data.counters
                    .delivered
                    .fetch_add(n as u64, Ordering::Relaxed);
                data.counters
                    .store(data.playout.stats(), data.consumer.slots());
            });
        })
        .register()?;
    let output = spa::utils::Direction::Output;
    streams::connect(&stream, output, false, rate, 1)?;
    Ok((Box::new((stream, listener)), counters))
}
