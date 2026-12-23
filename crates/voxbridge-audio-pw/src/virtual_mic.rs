//! Micro virtuel `translated_mic` : flux de sortie déclaré comme source
//! (`Audio/Source`), sans AUTOCONNECT (vérifié S-c : relié à aucune sortie).
//! Le callback applique la politique de tampon de `voxbridge_core::playout`.
//!
//! Une fois créé, il reste jusqu'à la fermeture : retiré, PipeWire
//! rebrancherait l'appli d'appel sur le vrai micro sans rien demander. Sans
//! rien pour l'alimenter (arrêt, erreur du moteur, relance), il est muet.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, TryLockError};
use std::time::Instant;

use pipewire as pw;
use pw::properties::properties;
use pw::spa;
use voxbridge_core::config::{OWN_APP_NAME, VIRTUAL_MIC_NODE_NAME, virtual_mic_description};
use voxbridge_core::playout::{PlayoutBuffer, PlayoutConfig, PlayoutStats};
use voxbridge_core::sync::LockExt as _;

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

/// Ce qui alimente le micro : la traduction d'un moteur.
struct Source {
    consumer: rtrb::Consumer<f32>,
    playout: PlayoutBuffer,
    counters: Arc<PlayoutCounters>,
}

impl Source {
    /// Remplit un cycle.
    fn play(&mut self, out: &mut [[u8; 4]], now_ns: u64) {
        let n = out.len();
        let plan = self.playout.plan(self.consumer.slots(), n, now_ns);
        streams::read_into(&mut self.consumer, plan.discard, None::<&mut [f32]>, |s| s);
        let played = Some(&mut out[..plan.play]);
        streams::read_into(&mut self.consumer, plan.play, played, f32::to_le_bytes);
        out[plan.play..].fill(0f32.to_le_bytes());
        self.counters
            .delivered
            .fetch_add(n as u64, Ordering::Relaxed);
        self.counters
            .store(self.playout.stats(), self.consumer.slots());
    }
}

/// La source du moment, partagée avec le fil audio ; aucune : silence.
type Feed = Arc<Mutex<Option<Source>>>;

struct MicData {
    feed: Feed,
    epoch: Instant,
}

pub(crate) struct VirtualMic {
    // Dans cet ordre : le flux est libéré avant son écouteur.
    _stream: pw::stream::StreamRc,
    _listener: pw::stream::StreamListener<MicData>,
    feed: Feed,
    rate: u32,
}

impl VirtualMic {
    /// Crée le micro, encore muet.
    pub(crate) fn new(core: &pw::core::CoreRc, rate: u32) -> Result<Self, AudioError> {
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
        let feed: Feed = Arc::default();
        let listener = stream
            .add_local_listener_with_user_data(MicData {
                feed: feed.clone(),
                epoch: Instant::now(),
            })
            .process(|stream, data| {
                // Jamais d'attente dans le fil audio : pendant qu'on change de
                // source, un cycle de silence.
                let mut source = match data.feed.try_lock() {
                    Ok(source) => Some(source),
                    Err(TryLockError::Poisoned(source)) => Some(source.into_inner()),
                    Err(TryLockError::WouldBlock) => None,
                };
                let now_ns = data.epoch.elapsed().as_nanos() as u64;
                streams::play(stream, 1, usize::MAX, |out| {
                    match source.as_mut().and_then(|s| s.as_mut()) {
                        Some(source) => source.play(out, now_ns),
                        None => out.fill(0f32.to_le_bytes()),
                    }
                });
            })
            .register()?;
        let output = spa::utils::Direction::Output;
        streams::connect(&stream, output, false, rate, 1)?;
        Ok(Self {
            _stream: stream,
            _listener: listener,
            feed,
            rate,
        })
    }

    pub(crate) fn rate(&self) -> u32 {
        self.rate
    }

    pub(crate) fn is_fed(&self) -> bool {
        self.feed.locked().is_some()
    }

    /// Fait jouer `consumer` au micro ; rend ses compteurs, neufs.
    pub(crate) fn feed(
        &self,
        consumer: rtrb::Consumer<f32>,
        playout: PlayoutConfig,
    ) -> Arc<PlayoutCounters> {
        let counters = Arc::new(PlayoutCounters::default());
        let source = Source {
            consumer,
            playout: PlayoutBuffer::new(playout),
            counters: counters.clone(),
        };
        // L'ancienne est libérée hors du verrou.
        let old = self.feed.locked().replace(source);
        drop(old);
        counters
    }

    /// Le micro reste, muet.
    pub(crate) fn mute(&self) {
        let old = self.feed.locked().take();
        drop(old);
    }
}
