//! Écriture d'un enregistrement, mono à [`RECORD_RATE`]. Le fichier se vide
//! sur le disque chaque seconde : après un plantage il reste lisible, à la
//! dernière seconde près.

use std::fs::File;
use std::io::{self, BufWriter, Seek as _, SeekFrom, Write as _};

use flacenc::component::BitRepr as _;
use flacenc::error::Verify as _;
use flacenc::source::Fill as _;
use mp3lame_encoder as lame;

/// Fréquence des enregistrements : celle du son d'origine.
pub const RECORD_RATE: u32 = 48_000;

/// Format d'un enregistrement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// Le plus compact ; débit en kbit/s.
    Opus(u32),
    /// Lisible partout ; débit en kbit/s.
    Mp3(u32),
    /// Sans perte.
    Flac,
}

impl Format {
    pub const OPUS_KBPS: [u32; 5] = [16, 24, 32, 48, 64];
    pub const MP3_KBPS: [u32; 6] = [64, 96, 128, 192, 256, 320];
    /// Extensions des fichiers écrits.
    pub const EXTENSIONS: [&'static str; 3] = ["opus", "mp3", "flac"];

    pub fn extension(self) -> &'static str {
        match self {
            Self::Opus(_) => "opus",
            Self::Mp3(_) => "mp3",
            Self::Flac => "flac",
        }
    }
}

/// Une trame Opus : 20 ms.
const OPUS_FRAME: usize = RECORD_RATE as usize / 50;
/// Une trame FLAC.
const FLAC_BLOCK: usize = 4096;

/// Un enregistrement en cours. [`Writer::finish`] le termine proprement ;
/// sans lui, le fichier garde ce qui a déjà été vidé sur le disque.
pub struct Writer {
    codec: Codec,
    /// Échantillons pas encore encodés.
    pending: Vec<i16>,
    /// Échantillons encodés depuis le dernier vidage.
    unflushed: usize,
}

enum Codec {
    Opus {
        encoder: Box<opus::Encoder>,
        ogg: ogg::PacketWriter<'static, BufWriter<File>>,
        /// Avance de l'encodeur, coupée à la lecture.
        pre_skip: u64,
        /// Échantillons encodés, avance comprise.
        encoded: u64,
        /// Dont ceux de la page Ogg en cours.
        page: u64,
    },
    Mp3 {
        encoder: Box<lame::Encoder>,
        file: BufWriter<File>,
    },
    Flac {
        config: Box<flacenc::error::Verified<flacenc::config::Encoder>>,
        info: flacenc::component::StreamInfo,
        file: BufWriter<File>,
        frame: usize,
        /// Échantillons vraiment reçus (la dernière trame peut être complétée).
        samples: usize,
    },
}

/// Numéro du flux Ogg : un seul par fichier.
const OGG_SERIAL: u32 = 1;

fn failed(what: impl std::fmt::Display) -> io::Error {
    io::Error::other(what.to_string())
}

impl Writer {
    /// Commence un enregistrement dans `file` (vide).
    pub fn create(file: File, format: Format) -> io::Result<Self> {
        let codec = match format {
            Format::Opus(kbps) => opus_codec(BufWriter::new(file), kbps)?,
            Format::Mp3(kbps) => mp3_codec(BufWriter::new(file), kbps)?,
            Format::Flac => flac_codec(BufWriter::new(file))?,
        };
        let mut writer = Self {
            codec,
            pending: Vec::new(),
            unflushed: 0,
        };
        writer.flush()?;
        Ok(writer)
    }

    /// Ajoute du son mono à [`RECORD_RATE`], dans [-1, 1].
    pub fn write(&mut self, samples: &[f32]) -> io::Result<()> {
        self.pending.extend(
            samples
                .iter()
                .map(|s| (s.clamp(-1.0, 1.0) * 32767.0).round() as i16),
        );
        let block = match &self.codec {
            Codec::Opus { .. } => OPUS_FRAME,
            Codec::Flac { .. } => FLAC_BLOCK,
            Codec::Mp3 { .. } => 1,
        };
        let whole = self.pending.len() - self.pending.len() % block;
        if whole > 0 {
            let rest = self.pending.split_off(whole);
            let ready = std::mem::replace(&mut self.pending, rest);
            self.encode(&ready)?;
            self.unflushed += ready.len();
        }
        if self.unflushed >= RECORD_RATE as usize {
            self.flush()?;
        }
        Ok(())
    }

    /// `samples` : un nombre entier de trames.
    fn encode(&mut self, samples: &[i16]) -> io::Result<()> {
        match &mut self.codec {
            Codec::Opus {
                encoder,
                ogg,
                encoded,
                page,
                ..
            } => {
                let mut packet = [0u8; 4000];
                for frame in samples.chunks(OPUS_FRAME) {
                    let n = encoder.encode(frame, &mut packet).map_err(failed)?;
                    *encoded += frame.len() as u64;
                    *page += frame.len() as u64;
                    // Une page par seconde : un fichier interrompu se lit
                    // jusqu'à la dernière page complète.
                    let end = if *page >= u64::from(RECORD_RATE) {
                        *page = 0;
                        ogg::PacketWriteEndInfo::EndPage
                    } else {
                        ogg::PacketWriteEndInfo::NormalPacket
                    };
                    ogg.write_packet(packet[..n].to_vec(), OGG_SERIAL, end, *encoded)?;
                }
            }
            Codec::Mp3 { encoder, file } => {
                let mut out = Vec::with_capacity(lame::max_required_buffer_size(samples.len()));
                encoder
                    .encode_to_vec(lame::MonoPcm(samples), &mut out)
                    .map_err(|e| failed(format!("{e:?}")))?;
                file.write_all(&out)?;
            }
            Codec::Flac {
                config,
                info,
                file,
                frame,
                samples: total,
            } => {
                for block in samples.chunks(FLAC_BLOCK) {
                    *total += block.len();
                    flac_frame(config, info, file, *frame, block)?;
                    *frame += 1;
                }
            }
        }
        Ok(())
    }

    /// Met sur le disque ce qui est encodé.
    fn flush(&mut self) -> io::Result<()> {
        self.unflushed = 0;
        match &mut self.codec {
            Codec::Opus { ogg, .. } => ogg.inner_mut().flush(),
            Codec::Mp3 { file, .. } | Codec::Flac { file, .. } => file.flush(),
        }
    }

    /// Encode la fin et ferme le fichier, une fois le tout sur le disque.
    pub fn finish(mut self) -> io::Result<()> {
        let pending = std::mem::take(&mut self.pending);
        match &mut self.codec {
            Codec::Opus {
                encoder,
                ogg,
                pre_skip,
                encoded,
                ..
            } => {
                // La fin du son est encore dans l'encodeur : de quoi l'en
                // sortir, puis la position finale coupe le remplissage.
                let end = *encoded + pending.len() as u64 + *pre_skip;
                let mut rest = pending;
                rest.resize(rest.len() + *pre_skip as usize, 0);
                rest.resize(rest.len().div_ceil(OPUS_FRAME).max(1) * OPUS_FRAME, 0);
                let mut packet = [0u8; 4000];
                let frames = rest.len() / OPUS_FRAME;
                for (i, frame) in rest.chunks(OPUS_FRAME).enumerate() {
                    let n = encoder.encode(frame, &mut packet).map_err(failed)?;
                    *encoded += frame.len() as u64;
                    let last = i + 1 == frames;
                    ogg.write_packet(
                        packet[..n].to_vec(),
                        OGG_SERIAL,
                        if last {
                            ogg::PacketWriteEndInfo::EndStream
                        } else {
                            ogg::PacketWriteEndInfo::NormalPacket
                        },
                        if last { end.min(*encoded) } else { *encoded },
                    )?;
                }
                on_disk(ogg.inner_mut())
            }
            Codec::Mp3 { encoder, file } => {
                let mut out = Vec::with_capacity(lame::max_required_buffer_size(pending.len()));
                encoder
                    .encode_to_vec(lame::MonoPcm(&pending), &mut out)
                    .map_err(|e| failed(format!("{e:?}")))?;
                out.reserve(7200);
                encoder
                    .flush_to_vec::<lame::FlushNoGap>(&mut out)
                    .map_err(|e| failed(format!("{e:?}")))?;
                file.write_all(&out)?;
                on_disk(file)
            }
            Codec::Flac {
                config,
                info,
                file,
                frame,
                samples,
            } => {
                if !pending.is_empty() {
                    let mut last = pending;
                    *samples += last.len();
                    // Une trame a une taille minimale.
                    last.resize(last.len().max(flacenc::constant::MIN_BLOCK_SIZE), 0);
                    flac_frame(config, info, file, *frame, &last)?;
                }
                info.set_total_samples(*samples);
                // Blocs de taille fixe : la dernière trame, plus courte, ne
                // compte pas dans le minimum (sinon le fichier ne se lit pas).
                info.set_block_sizes(FLAC_BLOCK, FLAC_BLOCK)
                    .map_err(failed)?;
                file.flush()?;
                file.seek(SeekFrom::Start(0))?;
                file.write_all(&flac_header(info)?)?;
                on_disk(file)
            }
        }
    }
}

/// Attend le disque : un dossier du réseau plein ne refuse qu'à ce moment-là.
fn on_disk(file: &mut BufWriter<File>) -> io::Result<()> {
    file.flush()?;
    file.get_ref().sync_all()
}

fn opus_codec(file: BufWriter<File>, kbps: u32) -> io::Result<Codec> {
    let mut encoder =
        opus::Encoder::new(RECORD_RATE, opus::Channels::Mono, opus::Application::Voip)
            .map_err(failed)?;
    let bits = i32::try_from(kbps.saturating_mul(1000)).map_err(failed)?;
    encoder
        .set_bitrate(opus::Bitrate::Bits(bits))
        .map_err(failed)?;
    let pre_skip = u64::try_from(encoder.get_lookahead().map_err(failed)?).map_err(failed)?;
    let mut ogg = ogg::PacketWriter::new(file);
    // En-têtes d'Ogg Opus (RFC 7845), chacun sur sa page.
    let mut head = b"OpusHead\x01\x01".to_vec();
    head.extend_from_slice(&u16::try_from(pre_skip).map_err(failed)?.to_le_bytes());
    head.extend_from_slice(&RECORD_RATE.to_le_bytes());
    head.extend_from_slice(&[0, 0, 0]);
    ogg.write_packet(head, OGG_SERIAL, ogg::PacketWriteEndInfo::EndPage, 0)?;
    let vendor = b"voxbridge";
    let mut tags = b"OpusTags".to_vec();
    tags.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    tags.extend_from_slice(vendor);
    tags.extend_from_slice(&0u32.to_le_bytes());
    ogg.write_packet(tags, OGG_SERIAL, ogg::PacketWriteEndInfo::EndPage, 0)?;
    Ok(Codec::Opus {
        encoder: Box::new(encoder),
        ogg,
        pre_skip,
        encoded: 0,
        page: 0,
    })
}

fn mp3_codec(file: BufWriter<File>, kbps: u32) -> io::Result<Codec> {
    use lame::Bitrate as B;
    let bitrate = match kbps {
        64 => B::Kbps64,
        96 => B::Kbps96,
        128 => B::Kbps128,
        192 => B::Kbps192,
        256 => B::Kbps256,
        320 => B::Kbps320,
        _ => return Err(failed(format!("MP3 : {kbps} kbit/s"))),
    };
    let build = |e: lame::BuildError| failed(format!("{e:?}"));
    let mut builder = lame::Builder::new().ok_or_else(|| failed("LAME"))?;
    builder.set_num_channels(1).map_err(build)?;
    builder.set_sample_rate(RECORD_RATE).map_err(build)?;
    builder.set_brate(bitrate).map_err(build)?;
    builder.set_mode(lame::Mode::Mono).map_err(build)?;
    builder.set_quality(lame::Quality::Good).map_err(build)?;
    Ok(Codec::Mp3 {
        encoder: Box::new(builder.build().map_err(build)?),
        file,
    })
}

fn flac_header(info: &flacenc::component::StreamInfo) -> io::Result<Vec<u8>> {
    let mut sink = flacenc::bitsink::ByteSink::new();
    flacenc::component::Stream::with_stream_info(info.clone())
        .write(&mut sink)
        .map_err(|e| failed(format!("{e:?}")))?;
    Ok(sink.as_slice().to_vec())
}

fn flac_codec(mut file: BufWriter<File>) -> io::Result<Codec> {
    let config = flacenc::config::Encoder::default()
        .into_verified()
        .map_err(|(_, e)| failed(e))?;
    let mut info =
        flacenc::component::StreamInfo::new(RECORD_RATE as usize, 1, 16).map_err(failed)?;
    // Tailles « inconnues » dans l'en-tête provisoire : il reste valide si
    // l'enregistrement s'interrompt.
    info.set_block_sizes(FLAC_BLOCK, FLAC_BLOCK)
        .map_err(failed)?;
    info.set_frame_sizes(0, 0).map_err(failed)?;
    file.write_all(&flac_header(&info)?)?;
    Ok(Codec::Flac {
        config: Box::new(config),
        info,
        file,
        frame: 0,
        samples: 0,
    })
}

fn flac_frame(
    config: &flacenc::error::Verified<flacenc::config::Encoder>,
    info: &mut flacenc::component::StreamInfo,
    file: &mut BufWriter<File>,
    number: usize,
    block: &[i16],
) -> io::Result<()> {
    let mut buffer = flacenc::source::FrameBuf::with_size(1, block.len()).map_err(failed)?;
    let samples: Vec<i32> = block.iter().map(|&s| i32::from(s)).collect();
    buffer
        .fill_interleaved(&samples)
        .map_err(|e| failed(format!("{e:?}")))?;
    let frame = flacenc::encode_fixed_size_frame(config, &buffer, number, info)
        .map_err(|e| failed(format!("{e:?}")))?;
    info.update_frame_info(&frame);
    let mut sink = flacenc::bitsink::ByteSink::new();
    frame
        .write(&mut sink)
        .map_err(|e| failed(format!("{e:?}")))?;
    file.write_all(sink.as_slice())
}
