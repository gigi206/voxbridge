//! Décodage d'un fichier importé (audio, ou la piste son d'une vidéo) en mono
//! à la fréquence voulue, bloc par bloc : un long fichier ne tient jamais
//! entier en mémoire.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::ops::RangeInclusive;
use std::os::unix::fs::FileExt as _;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::codecs::registry::CodecRegistry;
use symphonia::core::errors::Error;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::well_known::{FORMAT_ID_MKV, FORMAT_ID_WAVE};
use symphonia::core::formats::{FormatOptions, Track, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;

use voxbridge_core::pcm;

use crate::SAMPLE_RATES;
use crate::resample::Resampler;

/// Durée de son au plus dans un fichier : l'analyse le garde entier en mémoire.
const MAX_HOURS: u64 = 12;
/// Trou comblé à partir de cette durée ; en dessous, l'écart entre deux
/// horloges suffit à le faire croire.
const GAP: f64 = 0.5;
/// Octets de son annoncés par un WAV écrit dans un tube (`0x7FFF_F000` chez
/// SoX, 2 Gio chez d'autres) : l'outil ne peut pas revenir écrire sa vraie
/// taille.
const PIPED_WAV: RangeInclusive<u64> = 0x7FFF_0000..=0x8000_0000;

/// Son décodé.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Decoded {
    /// Sa durée, en secondes.
    pub seconds: f64,
    /// Lu jusqu'au bout ; sinon le fichier est interrompu, ou abîmé plus loin.
    pub whole: bool,
    /// Pistes son du fichier : une seule est lue, celle par défaut.
    pub tracks: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    #[error(transparent)]
    Open(#[from] std::io::Error),
    /// Format que rien ne sait lire.
    #[error("format non reconnu : {0}")]
    Unsupported(String),
    /// Fichier bien lu, mais son d'un format que rien ne décode ici (AC-3,
    /// AAC à plus de deux voies…).
    #[error("son d'un format inconnu : {0}")]
    Codec(String),
    /// Aucune piste son reconnue, mais une piste inconnue, qui en est peut-être.
    #[error("aucune piste son reconnue")]
    Unknown,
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

/// Un MP4 coupé : une boîte de son ou d'index y finirait après le fichier.
fn is_cut_mp4(file: &File) -> std::io::Result<bool> {
    let len = file.metadata()?.len();
    let mut at = 0;
    while at + 8 <= len {
        let mut head = [0; 8];
        file.read_exact_at(&mut head, at)?;
        let [a, b, c, d, name @ ..] = head;
        if at == 0 && !matches!(&name, b"ftyp" | b"moov" | b"mdat" | b"wide" | b"free") {
            return Ok(false);
        }
        let size = match u32::from_be_bytes([a, b, c, d]) {
            // Jusqu'à la fin du fichier.
            0 => return Ok(false),
            1 if at + 16 <= len => {
                let mut long = [0; 8];
                file.read_exact_at(&mut long, at + 8)?;
                u64::from_be_bytes(long)
            }
            size => u64::from(size),
        };
        if size < 8 {
            return Ok(false);
        }
        if size > len - at {
            return Ok(matches!(&name, b"moov" | b"moof" | b"mdat"));
        }
        at += size;
    }
    Ok(false)
}

/// Un AIFF coupé : il annonce plus d'octets que le fichier n'en a.
fn is_cut_aiff(file: &File) -> std::io::Result<bool> {
    let len = file.metadata()?.len();
    let mut head = [0; 12];
    if len < head.len() as u64 {
        return Ok(false);
    }
    file.read_exact_at(&mut head, 0)?;
    let [
        b'F',
        b'O',
        b'R',
        b'M',
        a,
        b,
        c,
        d,
        b'A',
        b'I',
        b'F',
        b'F' | b'C',
    ] = head
    else {
        return Ok(false);
    };
    Ok(u64::from(u32::from_be_bytes([a, b, c, d])) + 8 > len)
}

/// Fichier dont la fin n'est pas dite. Un MP4 coupé annonce plus de son qu'il
/// n'en reste : Symphonia, qui connaît sa taille, écarte alors tout son (celui
/// du dernier fragment, s'il est écrit par fragments).
struct OpenEnded {
    file: File,
    /// Faux pour un AIFF : Symphonia le refuserait en allant voir ce qui suit
    /// son son.
    seekable: bool,
}

impl Read for OpenEnded {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.file.read(buf)
    }
}

impl Seek for OpenEnded {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        match pos {
            SeekFrom::End(_) => Ok(i64::MAX as u64),
            pos => self.file.seek(pos),
        }
    }
}

impl MediaSource for OpenEnded {
    fn is_seekable(&self) -> bool {
        self.seekable
    }

    fn byte_len(&self) -> Option<u64> {
        None
    }
}

/// Codecs de Symphonia, plus Opus par libopus.
fn codecs() -> CodecRegistry {
    let mut registry = CodecRegistry::new();
    symphonia::default::register_enabled_codecs(&mut registry);
    registry.register_audio_decoder::<symphonia_adapter_libopus::OpusDecoder>();
    registry
}

/// Un appel à Symphonia, qui panique sur certains fichiers abîmés au lieu de
/// rendre une erreur (une position au-delà de 2⁶³, dans un MP4).
fn guarded<T>(call: impl FnOnce() -> Result<T, Error>) -> Result<T, Error> {
    catch_unwind(AssertUnwindSafe(call)).unwrap_or(Err(Error::DecodeError("fichier abîmé")))
}

/// Décode `path` en mono à `rate`. `block` reçoit le son au fur et à mesure,
/// avec la part du fichier déjà lue (0 à 1) quand la durée est connue ; il
/// renvoie `false` pour arrêter.
pub fn decode(
    path: &Path,
    rate: u32,
    block: &mut dyn FnMut(&[f32], Option<f32>) -> bool,
) -> Result<Decoded, ReadError> {
    decode_within(path, rate, MAX_HOURS * 3600, block)
}

/// [`decode`] pour au plus `max_seconds` secondes de son.
fn decode_within(
    path: &Path,
    rate: u32,
    max_seconds: u64,
    block: &mut dyn FnMut(&[f32], Option<f32>) -> bool,
) -> Result<Decoded, ReadError> {
    decode_input(Input::open(path)?, rate, max_seconds, block)
}

/// Un fichier ouvert.
struct Input {
    source: Box<dyn MediaSource>,
    hint: Hint,
    size: u64,
    /// Il finit avant ce que son en-tête annonce.
    cut: bool,
}

impl Input {
    fn open(path: &Path) -> std::io::Result<Self> {
        let file = File::open(path)?;
        let size = file.metadata()?.len();
        let seekable = is_cut_mp4(&file)?;
        let cut = seekable || is_cut_aiff(&file)?;
        let mut hint = Hint::new();
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            hint.with_extension(ext);
        }
        Ok(Self {
            source: if cut {
                Box::new(OpenEnded { file, seekable })
            } else {
                Box::new(file)
            },
            hint,
            size,
            cut,
        })
    }
}

fn decode_input(
    input: Input,
    rate: u32,
    max_seconds: u64,
    block: &mut dyn FnMut(&[f32], Option<f32>) -> bool,
) -> Result<Decoded, ReadError> {
    let Input {
        source,
        hint,
        size,
        cut,
    } = input;
    let stream = MediaSourceStream::new(source, Default::default());
    let probe = symphonia::default::get_probe();
    let (options, tags) = (FormatOptions::default(), MetadataOptions::default());
    let mut format = guarded(|| probe.probe(&hint, stream, options, tags))
        .map_err(|e| ReadError::Unsupported(e.to_string()))?;
    let sound = |t: &&Track| t.codec_params.as_ref().is_some_and(|p| p.audio().is_some());
    let tracks = format.tracks().iter().filter(sound).count();
    let none = || match tracks {
        0 if format.tracks().iter().any(|t| t.codec_params.is_none()) => ReadError::Unknown,
        0 => ReadError::NoAudio,
        _ => ReadError::Codec("codec inconnu".to_owned()),
    };
    let track = format.default_track(TrackType::Audio).ok_or_else(none)?;
    let params = track
        .codec_params
        .as_ref()
        .and_then(|p| p.audio())
        .ok_or_else(none)?;
    let mut decoder = codecs()
        .make_audio_decoder(params, &AudioDecoderOptions::default())
        .map_err(|e| ReadError::Codec(e.to_string()))?;
    let id = track.id;
    let kind = format.format_info().format;
    // Sans taille dite : des flottants de 32 bits.
    let frame = params.bits_per_sample.unwrap_or(32) / 8
        * params.channels.as_ref().map_or(0, |c| c.count()) as u32;
    let total = track.num_frames.filter(|frames| {
        let bytes = frames * u64::from(frame);
        kind != FORMAT_ID_WAVE || !PIPED_WAV.contains(&bytes) || bytes < size
    });
    let source_rate = params.sample_rate;
    // Heure de chaque paquet : en Matroska et WebM (visio, navigateur), un
    // micro coupé laisse un trou que rien d'autre ne dit.
    let clock = track.time_base.filter(|_| kind == FORMAT_ID_MKV);
    let most = u64::from(rate) * max_seconds;

    let mut resampler: Option<(u32, Resampler)> = None;
    let mut interleaved: Vec<f32> = Vec::new();
    let mut mono = Vec::new();
    let mut out = Vec::new();
    let mut read = 0u64;
    let mut made = 0u64;
    let mut whole = !cut;
    let decoded = |made: u64, whole: bool| Decoded {
        seconds: made as f64 / f64::from(rate),
        whole,
        tracks,
    };
    loop {
        let packet = match guarded(|| format.next_packet()) {
            Ok(Some(packet)) => packet,
            Ok(None) => break,
            // Un fichier interrompu s'arrête au dernier paquet entier. Écrit
            // en direct (navigateur), il n'annonce pas sa durée et finit
            // toujours ainsi : rien ne dit alors qu'il en manque.
            Err(Error::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                whole = !cut && total.is_none_or(|t| read >= t);
                break;
            }
            // Abîmé plus loin, ou un disque qui flanche : ce qui est déjà lu
            // vaut mieux que rien.
            Err(Error::IoError(_) | Error::DecodeError(_)) if made > 0 => {
                whole = false;
                break;
            }
            Err(e) => return Err(ReadError::Decode(e.to_string())),
        };
        if packet.track_id != id {
            continue;
        }
        let at = clock
            .and_then(|c| c.calc_time(packet.pts))
            .map(|t| t.as_secs_f64());
        interleaved.clear();
        let spec = guarded(|| {
            let audio = decoder.decode(&packet)?;
            audio.copy_to_vec_interleaved(&mut interleaved);
            let spec = audio.spec();
            Ok((spec.rate(), spec.channels().count().max(1)))
        });
        let (spec_rate, channels) = match spec {
            Ok(spec) => spec,
            // Un paquet abîmé se saute.
            Err(Error::IoError(_) | Error::DecodeError(_)) => continue,
            Err(e) => return Err(ReadError::Decode(e.to_string())),
        };
        mono.clear();
        let frames = interleaved.chunks_exact(channels);
        mono.extend(frames.map(|frame| pcm::mono(frame.iter().copied())));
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
        // Une heure absurde (au-delà de ce qui se lit) ne compte pas : `silence`
        // peut alors être le plus grand des nombres.
        let missing = at.map_or(0.0, |at| at - made as f64 / f64::from(rate));
        let silence = (missing * f64::from(rate)) as u64;
        if missing >= GAP && silence <= most.saturating_sub(made) {
            made += silence;
            let mut left = silence as usize;
            while left > 0 {
                let part = left.min(rate as usize);
                left -= part;
                if !block(&vec![0.0; part], None) {
                    return Ok(decoded(made, true));
                }
            }
        }
        r.push(&mono, &mut out).map_err(ReadError::Decode)?;
        made += out.len() as u64;
        if made > most {
            return Err(ReadError::TooLong(max_seconds / 3600));
        }
        let progress = total
            .filter(|&t| t > 0 && source_rate.is_some())
            .map(|t| (read as f64 / t as f64).min(1.0) as f32);
        if !out.is_empty() && !block(&out, progress) {
            return Ok(decoded(made, true));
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
    Ok(decoded(made, whole))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WAV mono 16 bits qui annonce `rate` Hz, avec `samples` échantillons.
    fn wav(name: &str, rate: u32, samples: u32) -> std::path::PathBuf {
        wav_of(name, rate, 1, &vec![[0; 2]; samples as usize])
    }

    /// [`wav`] dont les échantillons sont donnés, d'entiers (`format` 1) ou de
    /// flottants (3).
    fn wav_of<const N: usize>(
        name: &str,
        rate: u32,
        format: u16,
        samples: &[[u8; N]],
    ) -> std::path::PathBuf {
        let (width, data) = (N as u16, (samples.len() * N) as u32);
        let mut bytes = b"RIFF".to_vec();
        bytes.extend((36 + data).to_le_bytes());
        bytes.extend(b"WAVEfmt ");
        bytes.extend(16u32.to_le_bytes());
        bytes.extend(format.to_le_bytes());
        bytes.extend(1u16.to_le_bytes());
        bytes.extend(rate.to_le_bytes());
        bytes.extend(rate.wrapping_mul(width.into()).to_le_bytes());
        bytes.extend(width.to_le_bytes());
        bytes.extend((width * 8).to_le_bytes());
        bytes.extend(b"data");
        bytes.extend(data.to_le_bytes());
        bytes.extend(samples.as_flattened());
        let path =
            std::env::temp_dir().join(format!("voxbridge-{name}-{}.wav", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn what_is_not_sound_in_a_file_is_silence() {
        let mut samples = vec![0.5f32; 16_000];
        samples[4_000] = f32::NAN;
        samples[8_000] = f32::INFINITY;
        let samples: Vec<_> = samples.iter().map(|s| s.to_le_bytes()).collect();
        for rate in [16_000, 48_000] {
            let path = wav_of("nan", rate, 3, &samples);
            let mut heard = Vec::new();
            let read = decode(&path, 16_000, &mut |block, _| {
                heard.extend_from_slice(block);
                true
            });
            std::fs::remove_file(&path).unwrap();
            assert!(read.unwrap().whole);
            assert!(heard.iter().all(|s| s.abs() < 1.0), "{rate} Hz");
            assert!((heard[heard.len() / 4 * 3] - 0.5).abs() < 0.01, "{rate} Hz");
        }
    }

    /// WebM au son brut (8 kHz, mono) : un groupe d'une seconde à chacune des
    /// `at` (secondes).
    fn matroska(at: &[u64]) -> Vec<u8> {
        matroska_of(&[1], at)
    }

    /// [`matroska`] aux pistes son de ces numéros ; seule la première sonne.
    fn matroska_of(tracks: &[u8], at: &[u64]) -> Vec<u8> {
        /// Élément EBML : son numéro, sa taille sur 4 octets, son contenu.
        fn element(id: &[u8], content: &[u8]) -> Vec<u8> {
            let size = (content.len() as u32 | 0x1000_0000).to_be_bytes();
            [id, &size, content].concat()
        }
        let audio = [
            element(&[0xB5], &8000f64.to_be_bytes()),
            element(&[0x9F], &[1]),
            element(&[0x62, 0x64], &[16]),
        ]
        .concat();
        let track = |&number: &u8| {
            let fields = [
                element(&[0xD7], &[number]),
                element(&[0x73, 0xC5], &[number]),
                element(&[0x83], &[2]),
                element(&[0x86], b"A_PCM/INT/LIT"),
                element(&[0xE1], &audio),
            ];
            element(&[0xAE], &fields.concat())
        };
        let tracks: Vec<u8> = tracks.iter().flat_map(track).collect();
        let info = [
            element(&[0x2A, 0xD7, 0xB1], &[0x0F, 0x42, 0x40]),
            element(&[0x4D, 0x80], b"essai"),
            element(&[0x57, 0x41], b"essai"),
        ]
        .concat();
        let mut segment = [
            element(&[0x15, 0x49, 0xA9, 0x66], &info),
            element(&[0x16, 0x54, 0xAE, 0x6B], &tracks),
        ]
        .concat();
        for &at in at {
            let mut cluster = element(&[0xE7], &(at * 1000).to_be_bytes());
            for tenth in 0..10u16 {
                let mut block = vec![0x81];
                block.extend((tenth * 100).to_be_bytes());
                block.push(0x80);
                block.extend([0x00, 0x20].repeat(800));
                cluster.extend(element(&[0xA3], &block));
            }
            segment.extend(element(&[0x1F, 0x43, 0xB6, 0x75], &cluster));
        }
        let head = element(
            &[0x1A, 0x45, 0xDF, 0xA3],
            &element(&[0x42, 0x82], b"matroska"),
        );
        // Taille inconnue, comme l'écrit un navigateur.
        let open = [
            0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        ];
        [&head[..], &open, &segment].concat()
    }

    /// Un disque qui flanche au milieu : ce qui précède est gardé.
    #[test]
    fn what_was_read_before_a_disk_error_is_kept() {
        /// Le disque ne lit plus cette partie ; la fin, où se cherchent des
        /// étiquettes, si.
        struct Failing(std::io::Cursor<Vec<u8>>, std::ops::Range<u64>);
        impl Read for Failing {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.1.contains(&self.0.position()) {
                    return Err(std::io::Error::from_raw_os_error(5));
                }
                self.0.read(buf)
            }
        }
        impl Seek for Failing {
            fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
                self.0.seek(to)
            }
        }
        impl MediaSource for Failing {
            fn is_seekable(&self) -> bool {
                true
            }
            fn byte_len(&self) -> Option<u64> {
                Some(self.0.get_ref().len() as u64)
            }
        }
        let path = wav("disque", 8_000, 40 * 8_000);
        let bytes = std::fs::read(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        let size = bytes.len() as u64;
        let read = |fails_in| {
            let input = Input {
                source: Box::new(Failing(std::io::Cursor::new(bytes.clone()), fails_in)),
                hint: Hint::new(),
                size,
                cut: false,
            };
            decode_input(input, 8_000, 60, &mut |_, _| true)
        };
        let got = read(size / 2..size / 4 * 3).unwrap();
        assert!(!got.whole && (10.0..30.0).contains(&got.seconds), "{got:?}");
        // Rien de lu : c'est l'erreur qui se dit.
        assert!(read(0..size).is_err());
    }

    /// Un son que rien ne décode ici n'est ni un fichier inconnu, ni un fichier
    /// sans son.
    #[test]
    fn a_sound_format_that_is_not_read_is_told() {
        let read = |codec, more: &[u8]| {
            let name = format!("voxbridge-codec-{}.mp4", std::process::id());
            let path = std::env::temp_dir().join(name);
            std::fs::write(&path, mp4_of(codec, more, 4)).unwrap();
            let got = decode(&path, 8_000, &mut |_, _| true);
            std::fs::remove_file(&path).unwrap();
            got.unwrap_err()
        };
        // AC-3 d'un film, avec ou sans la boîte qui le décrit.
        let dac3: &[u8] = &[0, 0, 0, 11, b'd', b'a', b'c', b'3', 0x10, 0x08, 0];
        for more in [dac3, &[]] {
            let got = read(b"ac-3", more);
            assert!(matches!(got, ReadError::Codec(_)), "{got:?}");
        }
        // AMR d'un téléphone, code temporel d'une caméra : rien ne dit si la
        // piste est du son.
        for unknown in [b"samr", b"tmcd"] {
            let got = read(unknown, &[]);
            assert!(matches!(got, ReadError::Unknown), "{got:?}");
        }
    }

    /// MP4 au son brut (8 kHz, mono), son index en tête : `tenths` paquets
    /// d'un dixième de seconde, en deux moitiés.
    fn mp4(tenths: u32) -> Vec<u8> {
        mp4_of(b"sowt", &[], tenths)
    }

    /// Le même, son son dit en `codec`, que décrivent les boîtes `more`.
    fn mp4_of(codec: &[u8; 4], more: &[u8], tenths: u32) -> Vec<u8> {
        /// Boîte : sa taille, son nom, ses contenus.
        fn atom(name: &[u8; 4], content: &[&[u8]]) -> Vec<u8> {
            let content = content.concat();
            [
                &(content.len() as u32 + 8).to_be_bytes()[..],
                name,
                &content,
            ]
            .concat()
        }
        /// Champs de 32 bits.
        fn words(values: &[u32]) -> Vec<u8> {
            values.iter().flat_map(|v| v.to_be_bytes()).collect()
        }
        let (rate, frames) = (8_000, 800);
        let long = tenths * frames;
        let matrix = [1 << 16, 0, 0, 0, 1 << 16, 0, 0, 0, 1 << 30];
        let sound = [words(&[0, 1, 0, 0, 0x0001_0010, 0]), words(&[rate << 16])].concat();
        let index = |data_at: u32| {
            let stbl = atom(
                b"stbl",
                &[
                    &atom(b"stsd", &[&words(&[0, 1]), &atom(codec, &[&sound, more])]),
                    &atom(b"stts", &[&words(&[0, 1, tenths, frames])]),
                    &atom(b"stsc", &[&words(&[0, 1, 1, tenths / 2, 1])]),
                    &atom(b"stsz", &[&words(&[0, frames * 2, tenths])]),
                    &atom(b"co64", &[&words(&[0, 2, 0, data_at, 0, data_at + long])]),
                ],
            );
            let handler = [&words(&[0, 0])[..], b"soun", &[0; 13]].concat();
            let mdia = atom(
                b"mdia",
                &[
                    &atom(b"mdhd", &[&words(&[0, 0, 0, rate, long, 0x55C4_0000])]),
                    &atom(b"hdlr", &[&handler]),
                    &atom(b"minf", &[&atom(b"smhd", &[&words(&[0, 0])]), &stbl]),
                ],
            );
            let tkhd = [
                words(&[7, 0, 0, 1, 0, long, 0, 0, 0, 0x0100_0000]),
                words(&matrix),
                words(&[0, 0]),
            ]
            .concat();
            let mvhd = [
                words(&[0, 0, 0, rate, long, 1 << 16, 0x0100_0000, 0, 0]),
                words(&matrix),
                words(&[0, 0, 0, 0, 0, 0, 2]),
            ]
            .concat();
            let trak = atom(b"trak", &[&atom(b"tkhd", &[&tkhd]), &mdia]);
            atom(b"moov", &[&atom(b"mvhd", &[&mvhd]), &trak])
        };
        let kind = atom(b"ftyp", &[b"isom", &words(&[512]), b"isom"]);
        let data_at = (kind.len() + index(0).len() + 8) as u32;
        let data = [0x00, 0x20].repeat(long as usize);
        [kind, index(data_at), atom(b"mdat", &[&data])].concat()
    }

    fn decoded(name: &str, bytes: &[u8]) -> (Decoded, Vec<f32>) {
        let path =
            std::env::temp_dir().join(format!("voxbridge-{name}-{}.mka", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        let mut sound = Vec::new();
        let got = decode(&path, 8_000, &mut |block, _| {
            sound.extend_from_slice(block);
            true
        });
        std::fs::remove_file(path).unwrap();
        (got.unwrap(), sound)
    }

    /// Micro coupé pendant une visio : la suite garde son heure.
    #[test]
    fn a_hole_in_the_sound_is_silence() {
        let (got, sound) = decoded("trou", &matroska(&[0, 1, 5]));
        assert!(got.whole && (got.seconds - 6.0).abs() < 0.05, "{got:?}");
        let loud = |at: f64| sound[(at * 8_000.0) as usize].abs() > 0.1;
        assert!(loud(0.5) && loud(1.5) && !loud(3.0) && loud(5.5));
    }

    /// Micro et appli sur deux pistes : une seule est lue, et ça se sait.
    #[test]
    fn the_other_sound_tracks_are_counted() {
        let (one, alone) = decoded("piste", &matroska(&[0]));
        let (two, first) = decoded("pistes", &matroska_of(&[1, 2], &[0]));
        assert_eq!((one.tracks, two.tracks), (1, 2));
        assert_eq!(alone, first);
    }

    /// Heure abîmée, au-delà de tout ce qui se lit : ignorée.
    #[test]
    fn an_absurd_time_is_not_silence() {
        for at in [1 << 32, i64::MAX as u64 / 1000] {
            let path = std::env::temp_dir().join(format!("voxbridge-heure-{}", std::process::id()));
            std::fs::write(&path, matroska(&[0, at, at + 1])).unwrap();
            let mut heard = 0;
            let got = decode(&path, 8_000, &mut |block, _| {
                heard += block.len();
                heard < 80_000
            });
            std::fs::remove_file(path).unwrap();
            assert!(heard < 80_000, "silence sans fin");
            // Tout ce que symphonia en rend : au plus ces trois secondes.
            assert!((1.0..3.05).contains(&got.unwrap().seconds));
        }
    }

    /// Abîmé au milieu, ou interrompu : ce qui précède est gardé, et dit.
    #[test]
    fn a_damaged_file_keeps_what_was_read() {
        let mut bytes = matroska(&[0, 1, 2, 3]);
        assert!(decoded("entier", &bytes).0.whole);
        let from = bytes.len() / 2 + 200;
        bytes[from..].fill(0);
        let (got, _) = decoded("abîmé", &bytes);
        assert!(!got.whole && got.seconds > 1.0, "{got:?}");
        // MP4 coupé, son index en tête.
        let bytes = mp4(40);
        let (got, _) = decoded("mp4", &bytes);
        assert!(got.whole && (got.seconds - 4.0).abs() < 0.1, "{got:?}");
        let (got, _) = decoded("mp4-coupé", &bytes[..bytes.len() / 2]);
        assert!(!got.whole && got.seconds > 1.5, "{got:?}");
        // WAV qui annonce plus qu'il n'a.
        let path = wav("coupé", 8_000, 16_000);
        let bytes = std::fs::read(&path).unwrap();
        std::fs::write(&path, &bytes[..bytes.len() / 2]).unwrap();
        let got = decode(&path, 8_000, &mut |_, _| true);
        std::fs::remove_file(path).unwrap();
        assert!(!got.unwrap().whole);
    }

    /// AIFF, le son sans perte des Mac ; coupé, il se lit jusque-là.
    #[test]
    fn an_aiff_is_read() {
        let chunk = |name: &[u8], content: Vec<u8>| {
            [name, &(content.len() as u32).to_be_bytes(), &content].concat()
        };
        // Mono, 8 000 échantillons de 16 bits, 8 000 Hz (flottant de 80 bits).
        let rate = [0x40, 0x0B, 0xFA, 0, 0, 0, 0, 0, 0, 0];
        let common = [&[0, 1, 0, 0, 0x1F, 0x40, 0, 16][..], &rate].concat();
        let sound = [vec![0; 8], [0x20, 0].repeat(8_000)].concat();
        let content = [
            b"AIFF".to_vec(),
            chunk(b"COMM", common),
            chunk(b"SSND", sound),
        ]
        .concat();
        let whole = chunk(b"FORM", content);
        let (got, samples) = decoded("aiff", &whole);
        assert!(got.whole && (got.seconds - 1.0).abs() < 0.01, "{got:?}");
        assert!(samples.iter().all(|s| (s - 0.25).abs() < 0.01));
        let (got, _) = decoded("aiff-coupé", &whole[..whole.len() / 2]);
        assert!(!got.whole && got.seconds > 0.3, "{got:?}");
    }

    /// Une position absurde arrête net la bibliothèque : ce qui précède est
    /// gardé, et le fichier est dit abîmé.
    #[test]
    fn a_library_that_gives_up_is_a_damaged_file() {
        let whole = mp4(40);
        let index = whole.windows(4).position(|w| w == b"co64").unwrap() + 12;
        let astray = |half: usize| {
            let mut bytes = whole.clone();
            bytes[index + half * 8] = 0xFF;
            bytes
        };
        let (got, _) = decoded("seconde-moitié", &astray(1));
        assert!(!got.whole && (got.seconds - 2.0).abs() < 0.1, "{got:?}");
        let path = std::env::temp_dir().join(format!("voxbridge-egare-{}", std::process::id()));
        std::fs::write(&path, astray(0)).unwrap();
        let got = decode(&path, 8_000, &mut |_, _| true);
        std::fs::remove_file(path).unwrap();
        assert!(matches!(got, Err(ReadError::Decode(_))), "{got:?}");
    }

    /// Un MP4 se dit coupé d'après ses boîtes, fragments compris ; ce qui suit
    /// la dernière n'en est pas une.
    #[test]
    fn a_cut_mp4_is_known_by_its_boxes() {
        let atom = |name: &[u8; 4], len: u32| {
            let head = [(len + 8).to_be_bytes(), *name].concat();
            [head, vec![0xFF; len as usize]].concat()
        };
        let parts = [(b"ftyp", 16), (b"moov", 40), (b"moof", 24), (b"mdat", 90)];
        let bytes = parts.map(|(name, len)| atom(name, len)).concat();
        let path = std::env::temp_dir().join(format!("voxbridge-boîtes-{}", std::process::id()));
        let cut = |bytes: &[u8]| {
            std::fs::write(&path, bytes).unwrap();
            is_cut_mp4(&File::open(&path).unwrap()).unwrap()
        };
        assert!(!cut(&bytes));
        assert!(cut(&bytes[..bytes.len() - 50]));
        assert!(!cut(&[&bytes[..], &[0xFF; 30]].concat()));
        assert!(!cut(b"RIFF\xFF\xFF\xFF\x7FWAVEfmt "));
        assert!(!cut(b""));
        std::fs::remove_file(&path).unwrap();
    }

    /// WAV sorti d'un tube : sa taille n'annonce rien, il ne manque rien. Plus
    /// gros que ce que les outils y écrivent, il est coupé.
    #[test]
    fn a_wav_written_to_a_pipe_is_whole() {
        let path = wav("tube", 8_000, 16_000);
        let mut bytes = std::fs::read(&path).unwrap();
        for (size, whole) in [(0x7FFF_F000_u32, true), (0x9000_0000, false)] {
            bytes[4..8].copy_from_slice(&(size + 36).to_le_bytes());
            bytes[40..44].copy_from_slice(&size.to_le_bytes());
            std::fs::write(&path, &bytes).unwrap();
            let got = decode(&path, 8_000, &mut |_, _| true).unwrap();
            assert_eq!(got.whole, whole, "{size:x}");
            assert!((got.seconds - 2.0).abs() < 0.1, "{got:?}");
        }
        std::fs::remove_file(path).unwrap();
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
