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

use crate::resample::Resampler;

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
