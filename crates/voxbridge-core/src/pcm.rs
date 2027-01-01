//! Conversions PCM.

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

/// Au-delà, ce n'est plus du son, même pas celui d'un fichier écrit sans
/// ramener ses entiers à ±1 (±2³¹).
const LOUDEST: f32 = 1e12;

/// Moyenne des voies d'une trame. Une valeur qui n'est pas un nombre, ou
/// démesurée, devient du silence : un moteur d'écoute s'arrêterait dessus, et
/// tout le programme avec lui.
pub fn mono(frame: impl ExactSizeIterator<Item = f32>) -> f32 {
    let channels = frame.len() as f32;
    let mean = frame.sum::<f32>() / channels;
    if mean.abs() <= LOUDEST { mean } else { 0.0 }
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
    fn what_is_not_sound_is_silence() {
        let mono = |frame: &[f32]| mono(frame.iter().copied());
        assert_eq!(mono(&[0.2, 0.4]), 0.3);
        assert_eq!(mono(&[-2.0]), -2.0);
        for odd in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::MAX] {
            assert_eq!(mono(&[odd, 0.5]), 0.0, "{odd}");
        }
        assert_eq!(mono(&[f32::MAX, f32::MAX]), 0.0);
        assert_eq!(mono(&[f32::INFINITY, f32::NEG_INFINITY]), 0.0);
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
}
