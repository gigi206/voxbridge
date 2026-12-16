//! Essai S-i (assistant en direct) : dialogue de test à deux voix, synthétisé
//! en local avec la voix siwis (aucun quota Gemini). La voix de
//! l'interlocuteur est rendue plus grave (lecture plus lente que l'original).
//!
//! Entrée : fichier `qui|texte` par ligne (`moi` ou `autre`). Sortie dans
//! `--out` : `lignes/NN.wav` (16 kHz mono), `melange.wav` (dialogue complet,
//! pauses comprises), `moi.wav` et `autre.wav` (chaque côté seul, même durée),
//! `chronologie.tsv` (n, qui, début, fin en secondes).
//!
//! Exemple : `mise exec -- cargo run --release -p voxbridge-app --example
//! spike_dialogue -- dialogue.txt --out sortie/`

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};
use clap::Parser;
use voxbridge_sherpa::piper::PiperVoice;

const RATE: u32 = 16_000;

#[derive(Parser)]
struct Args {
    dialogue: PathBuf,
    #[arg(long)]
    out: PathBuf,
    /// Dossier de la voix siwis.
    #[arg(long)]
    voice: Option<PathBuf>,
    /// Pause entre deux répliques (s).
    #[arg(long, default_value_t = 0.6)]
    gap: f32,
    /// Silence avant la première réplique (s).
    #[arg(long, default_value_t = 0.5)]
    lead: f32,
    /// Facteur de fréquence de la voix de l'interlocuteur (< 1 : plus grave).
    #[arg(long, default_value_t = 0.84)]
    pitch: f64,
}

/// Rééchantillonnage linéaire (suffisant pour un essai).
fn resample(input: &[f32], from: f64, to: f64) -> Vec<f32> {
    let n = (input.len() as f64 * to / from).floor() as usize;
    (0..n)
        .map(|i| {
            let x = i as f64 * from / to;
            let j = x.floor() as usize;
            let frac = (x - j as f64) as f32;
            let a = input.get(j).copied().unwrap_or(0.0);
            let b = input.get(j + 1).copied().unwrap_or(a);
            a + (b - a) * frac
        })
        .collect()
}

fn write_wav(path: &std::path::Path, samples: &[f32]) -> Result<()> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: RATE,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w = hound::WavWriter::create(path, spec)?;
    for &s in samples {
        w.write_sample((s.clamp(-1.0, 1.0) * 32767.0) as i16)?;
    }
    w.finalize()?;
    Ok(())
}

fn main() -> Result<()> {
    let args = Args::parse();
    let voice_dir = match args.voice {
        Some(dir) => dir,
        None => PathBuf::from(std::env::var("HOME")?)
            .join(".cache/voxbridge/models/sherpa/piper-fr_FR-siwis-medium-2026-11"),
    };
    let voice = PiperVoice::load(&voice_dir).map_err(anyhow::Error::msg)?;
    let native = f64::from(voice.sample_rate());
    let text = std::fs::read_to_string(&args.dialogue)?;
    let lines: Vec<(String, String)> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let (who, said) = l.split_once('|').context("ligne sans « | »")?;
            match who {
                "moi" | "autre" => Ok((who.to_owned(), said.trim().to_owned())),
                _ => bail!("locuteur inconnu : {who}"),
            }
        })
        .collect::<Result<_>>()?;
    std::fs::create_dir_all(args.out.join("lignes"))?;
    let gap = vec![0.0; (args.gap * RATE as f32) as usize];
    let mut mix = vec![0.0; (args.lead * RATE as f32) as usize];
    let mut sides = [mix.clone(), mix.clone()];
    let mut timeline = String::from("n\tqui\tdebut\tfin\n");
    for (i, (who, said)) in lines.iter().enumerate() {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let sink = buf.clone();
        voice
            .speak(said, move |s| {
                sink.lock().expect("verrou").extend_from_slice(s);
                true
            })
            .map_err(anyhow::Error::msg)?;
        let raw = std::mem::take(&mut *buf.lock().expect("verrou"));
        // Lue plus lentement que sa fréquence réelle : voix plus grave.
        let from = if who == "autre" {
            native * args.pitch
        } else {
            native
        };
        let audio = resample(&raw, from, f64::from(RATE));
        write_wav(&args.out.join(format!("lignes/{:02}.wav", i + 1)), &audio)?;
        let start = mix.len() as f64 / f64::from(RATE);
        let side = usize::from(who == "autre");
        for (k, track) in sides.iter_mut().enumerate() {
            if k == side {
                track.extend_from_slice(&audio);
            } else {
                track.extend(std::iter::repeat_n(0.0, audio.len()));
            }
            track.extend_from_slice(&gap);
        }
        mix.extend_from_slice(&audio);
        let end = mix.len() as f64 / f64::from(RATE);
        mix.extend_from_slice(&gap);
        timeline.push_str(&format!("{}\t{who}\t{start:.3}\t{end:.3}\n", i + 1));
        println!("{:02} {who:5} {start:6.2}–{end:6.2} s", i + 1);
    }
    write_wav(&args.out.join("melange.wav"), &mix)?;
    write_wav(&args.out.join("moi.wav"), &sides[0])?;
    write_wav(&args.out.join("autre.wav"), &sides[1])?;
    std::fs::write(args.out.join("chronologie.tsv"), timeline)?;
    println!("durée totale : {:.1} s", mix.len() as f64 / f64::from(RATE));
    Ok(())
}
