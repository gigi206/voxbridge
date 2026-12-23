//! Décodage d'un fichier importé (audio, ou la piste son d'une vidéo) en mono
//! à la fréquence voulue, bloc par bloc : un long fichier ne tient jamais
//! entier en mémoire.

use std::fs::File;
use std::path::Path;

use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::codecs::registry::CodecRegistry;
use symphonia::core::errors::Error;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;

use crate::SAMPLE_RATES;
use crate::resample::Resampler;

/// Durée de son au plus dans un fichier : l'analyse le garde entier en mémoire.
const MAX_HOURS: u64 = 12;

#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    #[error(transparent)]
    Open(#[from] std::io::Error),
    /// Format que rien ne sait lire.
    #[error("format non reconnu : {0}")]
    Unsupported(String),
    /// Aucune piste son.
    #[error("aucune piste son")]
    NoAudio,
    #[error("{0}")]
    Decode(String),
    /// La fréquence d'échantillonnage change en cours de piste.
    #[error("la fréquence change en route")]
    RateChanged,
    /// Fréquence hors de [`SAMPLE_RATES`].
    #[error("fréquence d'échantillonnage impossible : {0} Hz")]
    BadRate(u32),
    /// Plus d'heures de son que voxbridge n'en lit.
    #[error("plus de {0} heures de son")]
    TooLong(u64),
}

/// Codecs de Symphonia, plus Opus par libopus.
fn codecs() -> CodecRegistry {
    let mut registry = CodecRegistry::new();
    symphonia::default::register_enabled_codecs(&mut registry);
    registry.register_audio_decoder::<symphonia_adapter_libopus::OpusDecoder>();
    registry
}

/// Décode `path` en mono à `rate`. `block` reçoit le son au fur et à mesure,
/// avec la part du fichier déjà lue (0 à 1) quand la durée est connue ; il
/// renvoie `false` pour arrêter. Rend la durée décodée, en secondes.
pub fn decode(
    path: &Path,
    rate: u32,
    block: &mut dyn FnMut(&[f32], Option<f32>) -> bool,
) -> Result<f64, ReadError> {
    decode_within(path, rate, MAX_HOURS * 3600, block)
}

/// [`decode`] pour au plus `max_seconds` secondes de son.
fn decode_within(
    path: &Path,
    rate: u32,
    max_seconds: u64,
    block: &mut dyn FnMut(&[f32], Option<f32>) -> bool,
) -> Result<f64, ReadError> {
    let file = File::open(path)?;
    let stream = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let mut format = symphonia::default::get_probe()
        .probe(
            &hint,
            stream,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|e| ReadError::Unsupported(e.to_string()))?;
    let track = format
        .default_track(TrackType::Audio)
        .ok_or(ReadError::NoAudio)?;
    let params = track
        .codec_params
        .as_ref()
        .and_then(|p| p.audio())
        .ok_or(ReadError::NoAudio)?;
    let mut decoder = codecs()
        .make_audio_decoder(params, &AudioDecoderOptions::default())
        .map_err(|e| ReadError::Unsupported(e.to_string()))?;
    let id = track.id;
    let total = track.num_frames;
    let source_rate = params.sample_rate;

    let mut resampler: Option<(u32, Resampler)> = None;
    let mut interleaved: Vec<f32> = Vec::new();
    let mut mono = Vec::new();
    let mut out = Vec::new();
    let mut read = 0u64;
    let mut made = 0u64;
    loop {
        let packet = match format.next_packet() {
            Ok(Some(packet)) => packet,
            Ok(None) => break,
            // Un fichier interrompu s'arrête au dernier paquet entier.
            Err(Error::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(ReadError::Decode(e.to_string())),
        };
        if packet.track_id != id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(decoded) => decoded,
            // Un paquet abîmé se saute.
            Err(Error::IoError(_) | Error::DecodeError(_)) => continue,
            Err(e) => return Err(ReadError::Decode(e.to_string())),
        };
        let spec_rate = decoded.spec().rate();
        let channels = decoded.spec().channels().count().max(1);
        interleaved.clear();
        decoded.copy_to_vec_interleaved(&mut interleaved);
        mono.clear();
        mono.extend(
            interleaved
                .chunks_exact(channels)
                .map(|frame| frame.iter().sum::<f32>() / channels as f32),
        );
        read += mono.len() as u64;
        if resampler.is_none() {
            if !SAMPLE_RATES.contains(&spec_rate) {
                return Err(ReadError::BadRate(spec_rate));
            }
            let r = Resampler::new(spec_rate, rate).map_err(ReadError::Decode)?;
            resampler = Some((spec_rate, r));
        }
        let Some((from, r)) = resampler.as_mut() else {
            continue;
        };
        if *from != spec_rate {
            return Err(ReadError::RateChanged);
        }
        out.clear();
        r.push(&mono, &mut out).map_err(ReadError::Decode)?;
        made += out.len() as u64;
        if made > u64::from(rate) * max_seconds {
            return Err(ReadError::TooLong(max_seconds / 3600));
        }
        let progress = total
            .filter(|&t| t > 0 && source_rate.is_some())
            .map(|t| (read as f64 / t as f64).min(1.0) as f32);
        if !out.is_empty() && !block(&out, progress) {
            return Ok(made as f64 / f64::from(rate));
        }
    }
    let Some((_, r)) = resampler else {
        return Err(ReadError::NoAudio);
    };
    out.clear();
    r.finish(&mut out).map_err(ReadError::Decode)?;
    made += out.len() as u64;
    if !out.is_empty() {
        block(&out, Some(1.0));
    }
    Ok(made as f64 / f64::from(rate))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WAV mono 16 bits qui annonce `rate` Hz, avec `samples` échantillons.
    fn wav(name: &str, rate: u32, samples: u32) -> std::path::PathBuf {
        let data = samples * 2;
        let mut bytes = b"RIFF".to_vec();
        bytes.extend((36 + data).to_le_bytes());
        bytes.extend(b"WAVEfmt ");
        bytes.extend(16u32.to_le_bytes());
        bytes.extend(1u16.to_le_bytes());
        bytes.extend(1u16.to_le_bytes());
        bytes.extend(rate.to_le_bytes());
        bytes.extend(rate.wrapping_mul(2).to_le_bytes());
        bytes.extend(2u16.to_le_bytes());
        bytes.extend(16u16.to_le_bytes());
        bytes.extend(b"data");
        bytes.extend(data.to_le_bytes());
        bytes.resize(bytes.len() + data as usize, 0);
        let path =
            std::env::temp_dir().join(format!("voxbridge-{name}-{}.wav", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn an_absurd_rate_is_refused_before_any_memory_is_reserved() {
        for rate in [1, 3_999, 768_001, 4_294_967_291] {
            let path = wav("rate", rate, 4);
            let got = decode(&path, 16_000, &mut |_, _| true);
            assert!(
                matches!(got, Err(ReadError::BadRate(r)) if r == rate),
                "{got:?}"
            );
            std::fs::remove_file(path).unwrap();
        }
        let path = wav("rate", 8_000, 800);
        assert!(decode(&path, 16_000, &mut |_, _| true).is_ok());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn too_long_a_sound_is_an_error_not_a_cut() {
        let path = wav("long", 8_000, 8_000 * 3);
        let got = decode_within(&path, 8_000, 2, &mut |_, _| true);
        assert!(matches!(got, Err(ReadError::TooLong(0))), "{got:?}");
        assert!(decode_within(&path, 8_000, 3, &mut |_, _| true).is_ok());
        std::fs::remove_file(path).unwrap();
    }
}
