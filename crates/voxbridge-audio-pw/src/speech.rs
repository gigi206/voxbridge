//! Lecture à voix haute : flux de sortie F32 mono vers la sortie par défaut
//! (ou `output`), alimenté par un ring. Pré-remplissage avant de jouer, puis
//! tout ce qui arrive est joué : rien n'est jamais jeté (contrairement au
//! tampon de gigue des traductions, qui borne la latence).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use pipewire as pw;
use pw::properties::properties;
use pw::spa;
use pw::spa::pod::Pod;
use voxbridge_core::config::OWN_APP_NAME;
use voxbridge_core::i18n::tr;

use crate::format;
use crate::thread::{AudioError, Keepalive};

/// `node.name` du flux de lecture.
pub const SPEECH_NODE_NAME: &str = "voxbridge_speech";

/// Échantillons préparés à chaque cycle au plus (tampon de travail préalloué).
const SCRATCH: usize = 8192;

/// Compteurs mis à jour par le callback temps réel.
#[derive(Debug, Default)]
pub struct SpeechStats {
    /// Échantillons de voix joués.
    pub played: AtomicU64,
    /// Passages de « lecture » à « manque » avant la fin du texte.
    pub underruns: AtomicU64,
    /// Échantillons en attente dans le ring.
    pub queued: AtomicUsize,
}

/// Décision d'un cycle : nombre d'échantillons à lire (le reste est du silence).
/// `playing` passe à vrai une fois `prefill` atteint (ou tout reçu), et revient
/// à faux sur un manque avant la fin : on attend alors de nouveau `prefill`.
fn plan(
    available: usize,
    requested: usize,
    prefill: usize,
    input_done: bool,
    playing: &mut bool,
) -> (usize, bool) {
    if !*playing {
        if available >= prefill || (input_done && available > 0) {
            *playing = true;
        } else {
            return (0, false);
        }
    }
    let play = available.min(requested);
    let underrun = play < requested && !input_done;
    if underrun {
        *playing = false;
    }
    (play, underrun)
}

struct SpeechData {
    consumer: rtrb::Consumer<f32>,
    input_done: Arc<AtomicBool>,
    stats: Arc<SpeechStats>,
    prefill: usize,
    playing: bool,
}

/// Démarre la lecture du ring `consumer` (F32 mono à `rate` Hz). `input_done`
/// dit que tout l'audio a été écrit : la fin est jouée sans attendre le
/// pré-remplissage.
pub(crate) fn start(
    core: &pw::core::CoreRc,
    consumer: rtrb::Consumer<f32>,
    rate: u32,
    output: Option<&str>,
    input_done: Arc<AtomicBool>,
) -> Result<(Keepalive, Arc<SpeechStats>), AudioError> {
    let mut props = properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Playback",
        *pw::keys::MEDIA_ROLE => "Accessibility",
        *pw::keys::NODE_NAME => SPEECH_NODE_NAME,
        *pw::keys::NODE_DESCRIPTION => tr!("Lecture à voix haute", "Read aloud", "朗读"),
        *pw::keys::APP_NAME => OWN_APP_NAME,
    };
    // Sortie imposée (essais) : jamais déplacée vers une autre sortie si elle
    // disparaît (les haut-parleurs).
    if let Some(output) = output {
        props.insert(*pw::keys::TARGET_OBJECT, output);
        props.insert("node.dont-move", "true");
        props.insert("node.dont-reconnect", "true");
    }
    let stats = Arc::new(SpeechStats::default());
    let stream = pw::stream::StreamRc::new(core.clone(), "voxbridge-lecture", props)?;
    let listener = stream
        .add_local_listener_with_user_data(SpeechData {
            consumer,
            input_done,
            stats: stats.clone(),
            // 200 ms : absorbe la gigue du réseau au démarrage.
            prefill: rate as usize / 5,
            playing: false,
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
            }
            .min(SCRATCH);
            let (play, underrun) = plan(
                data.consumer.slots(),
                n,
                data.prefill,
                data.input_done.load(Ordering::Acquire),
                &mut data.playing,
            );
            let out = slice.as_chunks_mut::<4>().0;
            if let Ok(chunk) = data.consumer.read_chunk(play) {
                let (a, b) = chunk.as_slices();
                for (dst, s) in out.iter_mut().zip(a.iter().chain(b)) {
                    *dst = s.to_le_bytes();
                }
                chunk.commit_all();
            }
            for dst in &mut out[play..n] {
                *dst = 0f32.to_le_bytes();
            }
            data.stats.played.fetch_add(play as u64, Ordering::Relaxed);
            if underrun {
                data.stats.underruns.fetch_add(1, Ordering::Relaxed);
            }
            data.stats
                .queued
                .store(data.consumer.slots(), Ordering::Relaxed);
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
        pw::stream::StreamFlags::AUTOCONNECT
            | pw::stream::StreamFlags::MAP_BUFFERS
            | pw::stream::StreamFlags::RT_PROCESS,
        &mut params,
    )?;
    Ok((Box::new((stream, listener)), stats))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_for_prefill_then_plays_everything() {
        let mut playing = false;
        assert_eq!(plan(100, 256, 4800, false, &mut playing), (0, false));
        assert!(!playing);
        assert_eq!(plan(5000, 256, 4800, false, &mut playing), (256, false));
        assert!(playing);
        // Moins que le seuil, mais déjà en lecture : on continue.
        assert_eq!(plan(300, 256, 4800, false, &mut playing), (256, false));
    }

    #[test]
    fn shortage_before_the_end_is_an_underrun() {
        let mut playing = true;
        assert_eq!(plan(100, 256, 4800, false, &mut playing), (100, true));
        assert!(!playing);
        assert_eq!(plan(200, 256, 4800, false, &mut playing), (0, false));
    }

    #[test]
    fn the_end_plays_without_prefill_and_is_not_an_underrun() {
        let mut playing = false;
        assert_eq!(plan(100, 256, 4800, true, &mut playing), (100, false));
        assert!(playing);
        assert_eq!(plan(0, 256, 4800, true, &mut playing), (0, false));
    }
}
