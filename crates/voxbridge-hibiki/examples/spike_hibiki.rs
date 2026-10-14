//! Spike S-b1/S-b2 : traduction fr → en d'un WAV par Hibiki, pas à pas,
//! avec mesure du temps par pas (budget temps réel : 80 ms).
//!
//! Exemple : `mise run spike-hibiki -- --input samples/fr2_24k.wav`
//! (CUDA : `mise run spike-hibiki-cuda -- --device cuda …`).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::{Parser, ValueEnum};
use moshi::candle::Device;
use voxbridge_core::latency::Percentiles;
use voxbridge_core::pcm::{self, Chunker};
use voxbridge_hibiki::model::{FRAME, HibikiFiles, SAMPLE_RATE, Translator, TranslatorOptions};

const DEFAULT_MODEL_DIR: &str =
    ".cache/voxbridge/models/kyutai/hibiki-1b-rs-q8/f1773534bf30050b3a372b14c3f62603d9f1fbfd";

#[derive(Debug, Clone, Copy, ValueEnum)]
enum DeviceArg {
    Cpu,
    Cuda,
}

#[derive(Debug, Parser)]
#[command(about = "Spike Hibiki : traduction fr → en pas à pas")]
struct Args {
    /// WAV mono 24 kHz en français.
    #[arg(long)]
    input: PathBuf,
    /// Dossier des poids (défaut : ~/.cache/voxbridge/…/hibiki-1b-rs-q8/<révision>).
    #[arg(long)]
    model_dir: Option<PathBuf>,
    #[arg(long, value_enum, default_value_t = DeviceArg::Cpu)]
    device: DeviceArg,
    /// Ressemblance de voix (1 = sans guidance, 3 = valeur testée par Kyutai).
    #[arg(long, default_value_t = 1.0)]
    cfg_alpha: f64,
    #[arg(long, default_value_t = 299_792_458)]
    seed: u64,
    /// Silence ajouté après l'entrée pour laisser finir la traduction (s).
    #[arg(long, default_value_t = 4.0)]
    tail_secs: f32,
    /// Teste une réinitialisation au milieu de l'entrée et mesure sa durée.
    #[arg(long)]
    reset_midway: bool,
    #[arg(long, default_value = "samples/out")]
    out_dir: PathBuf,
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    let args = Args::parse();
    let model_dir = match &args.model_dir {
        Some(dir) => dir.clone(),
        None => PathBuf::from(std::env::var("HOME")?).join(DEFAULT_MODEL_DIR),
    };
    let device = match args.device {
        DeviceArg::Cpu => Device::Cpu,
        DeviceArg::Cuda => Device::new_cuda(0).context("CUDA indisponible (feature `cuda` ?)")?,
    };

    let mut input = read_wav_24k(&args.input)?;
    let source_secs = input.len() as f32 / SAMPLE_RATE as f32;
    input.extend(std::iter::repeat_n(
        0.0,
        (args.tail_secs * SAMPLE_RATE as f32) as usize,
    ));

    let t = Instant::now();
    let files = HibikiFiles::from_dir(&model_dir)?;
    let opts = TranslatorOptions {
        cfg_alpha: args.cfg_alpha,
        seed: args.seed,
        ..TranslatorOptions::default()
    };
    let mut translator = Translator::load(&files, &device, opts)?;
    let load_time = t.elapsed();
    println!(
        "Modèle chargé en {:.1} s sur {:?} (cfg_alpha {}) ; entrée {:.1} s + {:.1} s de silence",
        load_time.as_secs_f32(),
        args.device,
        args.cfg_alpha,
        source_secs,
        args.tail_secs
    );

    let mut step_times = Percentiles::new(100_000);
    let mut output = Vec::new();
    let mut text_tokens = 0usize;
    let mut first_audio_step = None;
    let mut reset_time = None;
    let total_steps = input.len() / FRAME;
    let mut chunker = Chunker::new(FRAME);
    let mut step = 0usize;
    let mut error = None;
    let started = Instant::now();
    chunker.push(&input, |frame| {
        if error.is_some() {
            return;
        }
        if args.reset_midway && step == total_steps / 2 {
            let t = Instant::now();
            translator.reset();
            reset_time = Some(t.elapsed());
        }
        let t = Instant::now();
        match translator.step(frame) {
            Ok(out) => {
                step_times.record(t.elapsed());
                text_tokens += out.text_tokens.len();
                if !out.audio.is_empty() && first_audio_step.is_none() {
                    first_audio_step = Some(step);
                }
                output.extend(out.audio);
            }
            Err(e) => error = Some(e),
        }
        step += 1;
        if step.is_multiple_of(25) {
            let p50 = step_times.percentile(0.5).unwrap_or_default();
            eprint!("\r{step}/{total_steps} pas, p50 {} ms   ", p50.as_millis());
        }
    });
    eprintln!();
    if let Some(e) = error {
        bail!("pas {step} : {e}");
    }
    let compute = started.elapsed();

    let ms = |d: Option<Duration>| {
        d.map_or("—".into(), |d| {
            format!("{:.1} ms", d.as_secs_f64() * 1000.0)
        })
    };
    let audio_secs = step as f64 * FRAME as f64 / SAMPLE_RATE as f64;
    println!(
        "\n=== Rapport Hibiki ({:?}, cfg_alpha {})",
        args.device, args.cfg_alpha
    );
    println!("pas traités             : {step}");
    println!(
        "temps par pas p50       : {}",
        ms(step_times.percentile(0.5))
    );
    println!(
        "temps par pas p99       : {}",
        ms(step_times.percentile(0.99))
    );
    println!(
        "temps par pas max       : {}",
        ms(step_times.percentile(1.0))
    );
    println!(
        "facteur temps réel      : {:.2} (calcul / durée audio ; < 1 = plus rapide que le temps réel)",
        compute.as_secs_f64() / audio_secs
    );
    println!(
        "1er audio produit       : pas {} ({})",
        first_audio_step.map_or("—".into(), |s| s.to_string()),
        first_audio_step.map_or("—".into(), |s| format!("{:.2} s", s as f32 * 0.08))
    );
    println!(
        "audio traduit           : {:.1} s",
        output.len() as f32 / SAMPLE_RATE as f32
    );
    println!("jetons texte            : {text_tokens}");
    if args.reset_midway {
        println!("réinitialisation        : {}", ms(reset_time));
    }
    println!("mémoire résidente max   : {}", peak_rss());

    std::fs::create_dir_all(&args.out_dir)?;
    let path = args.out_dir.join(format!(
        "{}_hibiki_{:?}_cfg{}.wav",
        args.input.file_stem().unwrap_or_default().to_string_lossy(),
        args.device,
        args.cfg_alpha
    ));
    write_wav_24k(&path, &output)?;
    println!("traduction écrite dans  : {}", path.display());
    Ok(())
}

fn peak_rss() -> String {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("VmHWM:"))
                .map(|l| l[6..].trim().to_owned())
        })
        .unwrap_or_else(|| "?".into())
}

fn read_wav_24k(path: &Path) -> Result<Vec<f32>> {
    let mut reader =
        hound::WavReader::open(path).with_context(|| format!("lecture de {}", path.display()))?;
    let spec = reader.spec();
    if spec.sample_rate != SAMPLE_RATE || spec.channels != 1 {
        bail!(
            "{} : {} Hz, {} canal(aux) ; attendu 24000 Hz mono",
            path.display(),
            spec.sample_rate,
            spec.channels
        );
    }
    Ok(match spec.sample_format {
        hound::SampleFormat::Int if spec.bits_per_sample == 16 => reader
            .samples::<i16>()
            .map(|s| s.map(pcm::i16_to_f32))
            .collect::<Result<Vec<_>, _>>()?,
        hound::SampleFormat::Float => reader.samples::<f32>().collect::<Result<Vec<_>, _>>()?,
        _ => bail!("format non pris en charge : {spec:?}"),
    })
}

fn write_wav_24k(path: &Path, samples: &[f32]) -> Result<()> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: SAMPLE_RATE,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(path, spec)?;
    for &s in samples {
        writer.write_sample(pcm::f32_to_i16(s))?;
    }
    writer.finalize()?;
    Ok(())
}
