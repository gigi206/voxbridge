//! Écrire puis relire, dans chaque format, et après une interruption.

use std::f32::consts::TAU;
use std::fs::File;
use std::path::PathBuf;

use voxbridge_media::{Format, RECORD_RATE, Resampler, Writer, decode};

const FORMATS: [Format; 5] = [
    Format::Opus(16),
    Format::Opus(32),
    Format::Mp3(64),
    Format::Mp3(320),
    Format::Flac,
];

/// Un la (440 Hz) à moitié de l'amplitude.
fn tone(seconds: f32, rate: u32) -> Vec<f32> {
    let n = (seconds * rate as f32) as usize;
    (0..n)
        .map(|i| 0.5 * (TAU * 440.0 * i as f32 / rate as f32).sin())
        .collect()
}

/// Fichier d'essai, effacé à la fin.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str, format: Format) -> Self {
        let path = std::env::temp_dir().join(format!(
            "voxbridge-media-{}-{name}.{}",
            std::process::id(),
            format.extension()
        ));
        let _ = std::fs::remove_file(&path);
        Self(path)
    }

    fn writer(&self, format: Format) -> Writer {
        let file = File::create_new(&self.0).expect("créer");
        Writer::create(file, format).expect("ouvrir")
    }

    fn read(&self, rate: u32) -> (Vec<f32>, f64) {
        let mut samples = Vec::new();
        let read = decode(&self.0, rate, &mut |block, _| {
            samples.extend_from_slice(block);
            true
        })
        .unwrap_or_else(|e| panic!("relire {} : {e}", self.0.display()));
        assert!(read.whole, "{} passe pour abîmé", self.0.display());
        (samples, read.seconds)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if std::env::var_os("VOXBRIDGE_KEEP").is_none() {
            let _ = std::fs::remove_file(&self.0);
        }
    }
}

fn rms(samples: &[f32]) -> f32 {
    (samples.iter().map(|s| s * s).sum::<f32>() / samples.len().max(1) as f32).sqrt()
}

/// Fréquence estimée par les passages à zéro, sur le milieu du son.
fn pitch(samples: &[f32], rate: u32) -> f32 {
    let middle = &samples[samples.len() / 4..samples.len() * 3 / 4];
    let crossings = middle
        .windows(2)
        .filter(|w| w[0] < 0.0 && w[1] >= 0.0)
        .count();
    crossings as f32 * rate as f32 / middle.len() as f32
}

#[test]
fn each_format_gives_back_the_same_sound() {
    let sound = tone(3.3, RECORD_RATE);
    for format in FORMATS {
        let file = Scratch::new("aller-retour", format);
        let _ = std::fs::remove_file(&file.0);
        let mut writer = file.writer(format);
        // Des morceaux de tailles quelconques, comme une capture.
        for chunk in sound.chunks(1234) {
            writer.write(chunk).expect("écrire");
        }
        writer.finish().expect("finir");
        for rate in [16_000, RECORD_RATE] {
            let (back, seconds) = file.read(rate);
            // Le MP3 ajoute quelques dizaines de millisecondes de bord.
            assert!(
                (seconds - 3.3).abs() < 0.08,
                "{format:?} à {rate} : {seconds} s"
            );
            assert!((back.len() as f64 - seconds * f64::from(rate)).abs() < 1.0);
            assert!(
                (rms(&back) - 0.3535).abs() < 0.03,
                "{format:?} à {rate} : niveau {}",
                rms(&back)
            );
            let hz = pitch(&back, rate);
            assert!((hz - 440.0).abs() < 3.0, "{format:?} à {rate} : {hz} Hz");
        }
    }
}

#[test]
fn flac_is_lossless() {
    let sound = tone(1.0, RECORD_RATE);
    let file = Scratch::new("sans-perte", Format::Flac);
    let mut writer = file.writer(Format::Flac);
    writer.write(&sound).expect("écrire");
    writer.finish().expect("finir");
    let (back, _) = file.read(RECORD_RATE);
    assert_eq!(back.len(), sound.len());
    for (a, b) in sound.iter().zip(&back) {
        assert!((a - b).abs() <= 2.0 / 32768.0, "{a} {b}");
    }
}

#[test]
fn an_interrupted_recording_stays_readable() {
    let sound = tone(3.5, RECORD_RATE);
    for format in FORMATS {
        let file = Scratch::new("interrompu", format);
        let mut writer = file.writer(format);
        for chunk in sound.chunks(960) {
            writer.write(chunk).expect("écrire");
        }
        // Comme un plantage : jamais terminé, rien vidé en plus.
        std::mem::forget(writer);
        let (back, seconds) = file.read(16_000);
        assert!(
            (2.8..=3.6).contains(&seconds),
            "{format:?} : {seconds} s relues sur 3,5"
        );
        assert!((pitch(&back, 16_000) - 440.0).abs() < 3.0, "{format:?}");
    }
}

#[test]
fn resampling_keeps_the_duration() {
    for (from, to) in [
        (48_000, 16_000),
        (44_100, 16_000),
        (16_000, 48_000),
        (8_000, 16_000),
    ] {
        let sound = tone(2.0, from);
        let mut resampler = Resampler::new(from, to).expect("convertisseur");
        let mut out = Vec::new();
        for chunk in sound.chunks(777) {
            resampler.push(chunk, &mut out).expect("convertir");
        }
        resampler.finish(&mut out).expect("finir");
        assert_eq!(out.len(), 2 * to as usize, "{from} -> {to}");
        assert!((pitch(&out, to) - 440.0).abs() < 3.0, "{from} -> {to}");
    }
}

#[test]
fn a_file_that_is_not_audio_is_refused() {
    let path = std::env::temp_dir().join(format!("voxbridge-media-{}.txt", std::process::id()));
    std::fs::write(&path, "pas un son").expect("écrire");
    let read = decode(&path, 16_000, &mut |_, _| true);
    let _ = std::fs::remove_file(&path);
    assert!(read.is_err());
}

/// Essai à la main d'un fichier importé :
/// `VOXBRIDGE_DECODE=fichier cargo test -p voxbridge-media -- --ignored --nocapture`.
#[test]
#[ignore]
fn decode_the_file_given_by_the_environment() {
    let path = std::env::var("VOXBRIDGE_DECODE").expect("VOXBRIDGE_DECODE");
    let mut samples = Vec::new();
    let read = decode(path.as_ref(), 16_000, &mut |block, _| {
        samples.extend_from_slice(block);
        true
    })
    .expect("décoder");
    println!("{path} : {read:?}, niveau {:.4}", rms(&samples));
}

/// Mesure à la main : chaque WAV de `VOXBRIDGE_REENCODE` (dossier) passe par
/// l'enregistrement (`VOXBRIDGE_FORMAT` : opus24, mp3_64, flac) puis ressort
/// en WAV 16 kHz dans `VOXBRIDGE_OUT`, à transcrire.
#[test]
#[ignore]
fn reencode_a_folder_for_measurement() {
    let dir = |name: &str| PathBuf::from(std::env::var(name).expect(name));
    let (from, to) = (dir("VOXBRIDGE_REENCODE"), dir("VOXBRIDGE_OUT"));
    let format = match std::env::var("VOXBRIDGE_FORMAT")
        .expect("VOXBRIDGE_FORMAT")
        .as_str()
    {
        "opus24" => Format::Opus(24),
        "opus32" => Format::Opus(32),
        "mp3_64" => Format::Mp3(64),
        "flac" => Format::Flac,
        other => panic!("format {other}"),
    };
    std::fs::create_dir_all(&to).expect("dossier");
    for entry in std::fs::read_dir(from).expect("lire") {
        let path = entry.expect("entrée").path();
        if path.extension().is_none_or(|e| e != "wav") {
            continue;
        }
        let mut sound = Vec::new();
        decode(&path, RECORD_RATE, &mut |b, _| {
            sound.extend_from_slice(b);
            true
        })
        .expect("source");
        let file = Scratch::new("mesure", format);
        let mut writer = file.writer(format);
        writer.write(&sound).expect("écrire");
        writer.finish().expect("finir");
        let (back, _) = file.read(16_000);
        let data = 2 * back.len() as u32;
        let mut wav = b"RIFF".to_vec();
        wav.extend((36 + data).to_le_bytes());
        wav.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
        wav.extend(16_000u32.to_le_bytes());
        wav.extend(32_000u32.to_le_bytes());
        wav.extend(b"\x02\0\x10\0data");
        wav.extend(data.to_le_bytes());
        for s in back {
            wav.extend(((s.clamp(-1.0, 1.0) * 32767.0).round() as i16).to_le_bytes());
        }
        std::fs::write(to.join(path.file_name().expect("nom")), wav).expect("sortie");
    }
}
