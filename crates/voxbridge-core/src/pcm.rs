//! Conversions PCM et découpage en blocs de taille fixe.

use base64::{Engine as _, engine::general_purpose::STANDARD};

#[derive(Debug, thiserror::Error)]
pub enum PcmError {
    #[error("base64 invalide : {0}")]
    Base64(#[from] base64::DecodeError),
    #[error("PCM16 : nombre d'octets impair ({0})")]
    OddLength(usize),
}

/// f32 [-1, 1] → i16, avec saturation (NaN → 0).
pub fn f32_to_i16(x: f32) -> i16 {
    // Le cast `as` sature et convertit NaN en 0.
    (x * 32768.0).round().clamp(-32768.0, 32767.0) as i16
}

/// i16 → f32 [-1, 1).
pub fn i16_to_f32(x: i16) -> f32 {
    f32::from(x) / 32768.0
}

/// Échantillons f32 → PCM16 little-endian encodé en base64.
pub fn encode_pcm16le_base64(samples: &[f32]) -> String {
    let bytes: Vec<u8> = samples
        .iter()
        .flat_map(|&s| f32_to_i16(s).to_le_bytes())
        .collect();
    STANDARD.encode(bytes)
}

/// PCM16 little-endian encodé en base64 → échantillons f32.
pub fn decode_pcm16le_base64(data: &str) -> Result<Vec<f32>, PcmError> {
    let bytes = STANDARD.decode(data)?;
    let (pairs, rest) = bytes.as_chunks::<2>();
    if !rest.is_empty() {
        return Err(PcmError::OddLength(bytes.len()));
    }
    Ok(pairs
        .iter()
        .map(|&b| i16_to_f32(i16::from_le_bytes(b)))
        .collect())
}

/// Regroupe un flux d'échantillons en blocs de `size` échantillons ; le reste
/// est conservé pour l'appel suivant.
pub struct Chunker {
    size: usize,
    buf: Vec<f32>,
}

impl Chunker {
    pub fn new(size: usize) -> Self {
        assert!(size > 0, "taille de bloc nulle");
        Self {
            size,
            buf: Vec::with_capacity(size),
        }
    }

    pub fn size(&self) -> usize {
        self.size
    }

    /// Ajoute `samples` et appelle `on_chunk` pour chaque bloc complet.
    pub fn push(&mut self, mut samples: &[f32], mut on_chunk: impl FnMut(&[f32])) {
        if !self.buf.is_empty() {
            let take = (self.size - self.buf.len()).min(samples.len());
            self.buf.extend_from_slice(&samples[..take]);
            samples = &samples[take..];
            if self.buf.len() < self.size {
                return;
            }
            on_chunk(&self.buf);
            self.buf.clear();
        }
        let mut chunks = samples.chunks_exact(self.size);
        for chunk in &mut chunks {
            on_chunk(chunk);
        }
        self.buf.extend_from_slice(chunks.remainder());
    }

    /// Nombre d'échantillons en attente d'un bloc complet.
    pub fn pending(&self) -> usize {
        self.buf.len()
    }

    pub fn reset(&mut self) {
        self.buf.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn i16_roundtrip_is_exact() {
        for v in [i16::MIN, -12345, -1, 0, 1, 12345, i16::MAX] {
            assert_eq!(f32_to_i16(i16_to_f32(v)), v);
        }
    }

    #[test]
    fn f32_to_i16_saturates() {
        assert_eq!(f32_to_i16(2.0), i16::MAX);
        assert_eq!(f32_to_i16(-2.0), i16::MIN);
        assert_eq!(f32_to_i16(1.0), i16::MAX);
        assert_eq!(f32_to_i16(-1.0), i16::MIN);
        assert_eq!(f32_to_i16(f32::NAN), 0);
        assert_eq!(f32_to_i16(0.5), 16384);
    }

    #[test]
    fn base64_roundtrip() {
        let samples = [0.0, 0.25, -0.25, 0.999, -1.0];
        let encoded = encode_pcm16le_base64(&samples);
        let decoded = decode_pcm16le_base64(&encoded).unwrap();
        assert_eq!(decoded.len(), samples.len());
        for (a, b) in samples.iter().zip(&decoded) {
            assert!((a - b).abs() <= 1.0 / 32768.0, "{a} vs {b}");
        }
    }

    #[test]
    fn base64_little_endian_layout() {
        // 0.5 → 16384 = 0x4000 → octets LE [0x00, 0x40] → "AEA="
        assert_eq!(encode_pcm16le_base64(&[0.5]), "AEA=");
    }

    #[test]
    fn decode_rejects_odd_length_and_bad_base64() {
        assert!(matches!(
            decode_pcm16le_base64("AA=="),
            Err(PcmError::OddLength(1))
        ));
        assert!(matches!(
            decode_pcm16le_base64("@@@"),
            Err(PcmError::Base64(_))
        ));
    }

    fn collect(chunker: &mut Chunker, input: &[f32]) -> Vec<Vec<f32>> {
        let mut out = Vec::new();
        chunker.push(input, |c| out.push(c.to_vec()));
        out
    }

    #[test]
    fn chunker_keeps_remainder_across_pushes() {
        let mut c = Chunker::new(4);
        let input: Vec<f32> = (0..10).map(|i| i as f32).collect();
        assert_eq!(collect(&mut c, &input[..3]), Vec::<Vec<f32>>::new());
        assert_eq!(c.pending(), 3);
        let out = collect(&mut c, &input[3..]);
        assert_eq!(out, vec![vec![0., 1., 2., 3.], vec![4., 5., 6., 7.]]);
        assert_eq!(c.pending(), 2);
    }

    #[test]
    fn chunker_gemini_and_hibiki_sizes() {
        // 100 ms à 16 kHz (Gemini) et 80 ms à 24 kHz (Hibiki).
        for (size, total) in [(1600, 16_000 + 123), (1920, 24_000 + 7)] {
            let mut c = Chunker::new(size);
            let input = vec![0.1; total];
            let mut n = 0;
            for piece in input.chunks(333) {
                c.push(piece, |chunk| {
                    assert_eq!(chunk.len(), size);
                    n += 1;
                });
            }
            assert_eq!(n, total / size);
            assert_eq!(c.pending(), total % size);
        }
    }
}
