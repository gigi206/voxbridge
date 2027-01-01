//! Ce que font tous les flux : se brancher en f32 et, dans le fil audio, lire
//! ce qui arrive ou remplir ce qui part, par le ring. Rien n'alloue une fois
//! le flux branché.

use pipewire as pw;
use pw::spa;
use pw::spa::pod::Pod;
use voxbridge_core::pcm::mono;

use crate::format;

/// Flux et son écouteur. L'écouteur part le premier : il se retire en
/// écrivant dans le flux.
pub(crate) struct Flow<D> {
    listener: Option<pw::stream::StreamListener<D>>,
    pub(crate) stream: pw::stream::StreamRc,
}

impl<D> Flow<D> {
    pub(crate) fn new(
        stream: pw::stream::StreamRc,
        listener: pw::stream::StreamListener<D>,
    ) -> Self {
        Self {
            listener: Some(listener),
            stream,
        }
    }
}

impl<D> Drop for Flow<D> {
    fn drop(&mut self) {
        // Débranché, le fil audio n'appelle plus l'écouteur.
        let _ = self.stream.disconnect();
        self.listener = None;
    }
}

/// Branche `stream` en f32 à `rate` Hz sur `channels` voies. `autoconnect` :
/// le serveur le relie à sa cible ; sinon seuls nos liens l'alimentent.
pub(crate) fn connect(
    stream: &pw::stream::Stream,
    direction: spa::utils::Direction,
    autoconnect: bool,
    rate: u32,
    channels: usize,
) -> Result<(), pw::Error> {
    use pw::stream::StreamFlags;
    let mut flags = StreamFlags::MAP_BUFFERS | StreamFlags::RT_PROCESS;
    if autoconnect {
        flags |= StreamFlags::AUTOCONNECT;
    }
    let format = format::f32(rate, channels);
    let mut params = [Pod::from_bytes(&format).expect("pod de format valide")];
    stream.connect(direction, None, flags, &mut params)
}

/// Passe à `take` les échantillons reçus (f32 entrelacés, en octets).
pub(crate) fn capture(stream: &pw::stream::Stream, take: impl FnOnce(&[[u8; 4]])) {
    let Some(mut buffer) = stream.dequeue_buffer() else {
        return;
    };
    let d = &mut buffer.datas_mut()[0];
    let (offset, size) = (d.chunk().offset() as usize, d.chunk().size() as usize);
    let Some(bytes) = d.data() else {
        return;
    };
    let bytes = &bytes[offset.min(bytes.len())..(offset + size).min(bytes.len())];
    take(bytes.as_chunks::<4>().0);
}

/// Fait remplir par `fill` le tampon de lecture suivant (au plus `max` trames
/// de `channels` voies f32), puis le rend au serveur.
pub(crate) fn play(
    stream: &pw::stream::Stream,
    channels: usize,
    max: usize,
    fill: impl FnOnce(&mut [[u8; 4]]),
) {
    let Some(mut buffer) = stream.dequeue_buffer() else {
        return;
    };
    let requested = buffer.requested() as usize;
    let d = &mut buffer.datas_mut()[0];
    let Some(slice) = d.data() else {
        return;
    };
    let n = frames_to_fill(requested, slice.len() / (4 * channels)).min(max);
    fill(&mut slice.as_chunks_mut::<4>().0[..n * channels]);
    let chunk = d.chunk_mut();
    *chunk.offset_mut() = 0;
    *chunk.stride_mut() = (4 * channels) as i32;
    *chunk.size_mut() = (n * 4 * channels) as u32;
}

/// Trames à produire : celles demandées, sinon une valeur raisonnable.
fn frames_to_fill(requested: usize, capacity: usize) -> usize {
    if requested > 0 {
        requested.min(capacity)
    } else {
        capacity.min(1024)
    }
}

/// Lit `n` échantillons du ring dans `out`, convertis, ou les jette si `out`
/// est `None`.
pub(crate) fn read_into<T>(
    consumer: &mut rtrb::Consumer<f32>,
    n: usize,
    out: Option<&mut [T]>,
    convert: impl Fn(f32) -> T,
) {
    if n == 0 {
        return;
    }
    let Ok(chunk) = consumer.read_chunk(n) else {
        return;
    };
    if let Some(out) = out {
        let (a, b) = chunk.as_slices();
        for (dst, &s) in out.iter_mut().zip(a.iter().chain(b)) {
            *dst = convert(s);
        }
    }
    chunk.commit_all();
}

/// Mélange en mono les trames reçues et les pousse dans le ring ; rend les
/// trames reçues et celles perdues faute de place.
pub(crate) fn push_mono(
    producer: &mut rtrb::Producer<f32>,
    samples: &[[u8; 4]],
    channels: usize,
) -> (u64, u64) {
    let frames = samples.len() / channels;
    let n = frames.min(producer.slots());
    if n > 0
        && let Ok(chunk) = producer.write_chunk_uninit(n)
    {
        let frames = samples.chunks_exact(channels).take(n);
        chunk.fill_from_iter(frames.map(|f| mono(f.iter().map(|&b| f32::from_le_bytes(b)))));
    }
    (frames as u64, (frames - n) as u64)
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
        for s in [1.0, 2.0, 3.0] {
            p.push(s).unwrap();
        }
        read_into(&mut c, 2, None::<&mut [f32]>, |s| s);
        for s in [4.0, 5.0, 6.0] {
            p.push(s).unwrap();
        }
        let mut out = [0.0; 4];
        read_into(&mut c, 4, Some(&mut out), |s| s);
        assert_eq!(out, [3.0, 4.0, 5.0, 6.0]);
        assert_eq!(c.slots(), 0);
    }

    #[test]
    fn stereo_frames_are_averaged_and_what_does_not_fit_is_counted() {
        let samples: Vec<[u8; 4]> = [0.2f32, 0.4, -1.0, 0.0, 0.5, 0.5]
            .iter()
            .map(|s| s.to_le_bytes())
            .collect();
        let (mut p, mut c) = rtrb::RingBuffer::new(2);
        assert_eq!(push_mono(&mut p, &samples, 2), (3, 1));
        let mut out = [0.0; 2];
        read_into(&mut c, 2, Some(&mut out), |s| s);
        assert!((out[0] - 0.3).abs() < 1e-6 && out[1] == -0.5, "{out:?}");
    }
}
