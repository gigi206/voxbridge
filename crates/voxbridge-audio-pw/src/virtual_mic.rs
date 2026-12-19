//! Micro virtuel `translated_mic` : flux de sortie déclaré comme source
//! (`Audio/Source`), sans AUTOCONNECT (vérifié S-c : relié à aucune sortie).
//! Le callback applique la politique de tampon de `voxbridge_core::playout`.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use pipewire as pw;
use pw::properties::properties;
use pw::spa;
use pw::spa::pod::Pod;
use voxbridge_core::config::{OWN_APP_NAME, VIRTUAL_MIC_NODE_NAME, virtual_mic_description};
use voxbridge_core::playout::{PlayoutBuffer, PlayoutConfig, PlayoutStats};

use crate::format;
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

/// Lit `n` échantillons du ring : dans `out` si fourni, sinon les jette.
fn take(consumer: &mut rtrb::Consumer<f32>, n: usize, out: Option<&mut [u8]>) {
    if n == 0 {
        return;
    }
    let Ok(chunk) = consumer.read_chunk(n) else {
        return;
    };
    if let Some(out) = out {
        let (a, b) = chunk.as_slices();
        for (dst, s) in out.as_chunks_mut::<4>().0.iter_mut().zip(a.iter().chain(b)) {
            *dst = s.to_le_bytes();
        }
    }
    chunk.commit_all();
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
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            let requested = buffer.requested() as usize;
            let d = &mut buffer.datas_mut()[0];
            let Some(slice) = d.data() else {
                return;
            };
            let capacity = slice.len() / 4;
            let n = if requested > 0 {
                requested.min(capacity)
            } else {
                capacity.min(1024)
            };
            let now_ns = data.epoch.elapsed().as_nanos() as u64;
            let plan = data.playout.plan(data.consumer.slots(), n, now_ns);
            take(&mut data.consumer, plan.discard, None);
            take(
                &mut data.consumer,
                plan.play,
                Some(&mut slice[..plan.play * 4]),
            );
            slice[plan.play * 4..n * 4].fill(0);
            data.counters
                .delivered
                .fetch_add(n as u64, Ordering::Relaxed);
            data.counters
                .store(data.playout.stats(), data.consumer.slots());
            let chunk = d.chunk_mut();
            *chunk.offset_mut() = 0;
            *chunk.stride_mut() = 4;
            *chunk.size_mut() = (n * 4) as u32;
        })
        .register()?;
    let format = format::f32(rate, 1);
    let mut params = [Pod::from_bytes(&format).expect("pod de format valide")];
    stream.connect(
        spa::utils::Direction::Output,
        None,
        pw::stream::StreamFlags::MAP_BUFFERS | pw::stream::StreamFlags::RT_PROCESS,
        &mut params,
    )?;
    Ok((Box::new((stream, listener)), counters))
}
