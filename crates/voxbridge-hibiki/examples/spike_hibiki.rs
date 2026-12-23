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
use voxbridge_core::pcm;
use voxbridge_hibiki::model::{FRAME, HibikiFiles, SAMPLE_RATE, Translator, TranslatorOptions};
use voxbridge_hibiki::scheduler::{ResetPolicy, ResetReason, ResetScheduler};

/// 60 s / 80 ms.
const STEPS_PER_MINUTE: usize = 750;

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
    /// Rejoue l'entrée (séparée par `gap_secs` de silence) jusqu'à cette durée (s).
    #[arg(long, default_value_t = 0.0)]
    loop_secs: f32,
    #[arg(long, default_value_t = 5.0)]
    gap_secs: f32,
    /// Cadence les pas en temps réel (un toutes les 80 ms), comme en direct.
    #[arg(long)]
    realtime: bool,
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

    let source = read_wav_24k(&args.input)?;
    let source_secs = source.len() as f32 / SAMPLE_RATE as f32;
    let samples = |secs: f32| (secs * SAMPLE_RATE as f32) as usize;
    let mut input = source.clone();
    while (input.len() as f32 / SAMPLE_RATE as f32) < args.loop_secs {
        input.extend(std::iter::repeat_n(0.0, samples(args.gap_secs)));
        input.extend_from_slice(&source);
    }
    input.extend(std::iter::repeat_n(0.0, samples(args.tail_secs)));

    let t = Instant::now();
    let files = HibikiFiles::from_dir(&model_dir)?;
    let opts = TranslatorOptions {
        cfg_alpha: args.cfg_alpha,
        seed: args.seed,
        ..TranslatorOptions::default()
    };
    let mut translator = Translator::load(&files, &device, opts)?;
    println!(
        "Modèle chargé et chauffé en {:.1} s sur {:?} (cfg_alpha {}) ; entrée {:.1} s (source {:.1} s){}",
        t.elapsed().as_secs_f32(),
        args.device,
        args.cfg_alpha,
        input.len() as f32 / SAMPLE_RATE as f32,
        source_secs,
        if args.realtime {
            ", cadencée en temps réel"
        } else {
            ""
        }
    );

    let mut step_times = Percentiles::new(100_000);
    let mut per_minute: Vec<Percentiles> = Vec::new();
    let mut scheduler = ResetScheduler::new(ResetPolicy::default());
    let mut resets: Vec<(usize, ResetReason, Duration)> = Vec::new();
    let mut output = Vec::new();
    let mut text_tokens = 0usize;
    let mut first_audio_step = None;
    let mut reset_time = None;
    let mut busy = Duration::ZERO;
    let total_steps = input.len() / FRAME;
    let started = Instant::now();
    for (step, frame) in input.as_chunks::<FRAME>().0.iter().enumerate() {
        if args.realtime {
            let due = started + Duration::from_millis(80 * step as u64);
            if let Some(wait) = due.checked_duration_since(Instant::now()) {
                std::thread::sleep(wait);
            }
        }
        if args.reset_midway && step == total_steps / 2 {
            let t = Instant::now();
            translator.reset();
            reset_time = Some(t.elapsed());
        }
        let t = Instant::now();
        let out = translator
            .step(frame)
            .with_context(|| format!("pas {step}"))?;
        let dt = t.elapsed();
        busy += dt;
        step_times.record(dt);
        let minute = step / STEPS_PER_MINUTE;
        if per_minute.len() <= minute {
            per_minute.push(Percentiles::new(STEPS_PER_MINUTE));
        }
        per_minute[minute].record(dt);
        text_tokens += out.text_tokens.len();
        if !out.audio.is_empty() && first_audio_step.is_none() {
            first_audio_step = Some(step);
        }
        if let Some(reason) = scheduler.after_step(frame, &out.audio, translator.steps_left()) {
            let t = Instant::now();
            translator.reset();
            resets.push((step, reason, t.elapsed()));
        }
        // Comme l'appli : du silence à la place des pas sans audio (les deux
        // qui suivent une réinitialisation), la sortie reste au rythme de
        // l'entrée.
        if out.audio.is_empty() {
            output.extend([0.0; FRAME]);
        } else {
            output.extend(out.audio);
        }
        if (step + 1).is_multiple_of(25) {
            let p50 = step_times.percentile(0.5).unwrap_or_default();
            eprint!(
                "\r{}/{total_steps} pas, p50 {} ms   ",
                step + 1,
                p50.as_millis()
            );
        }
    }
    eprintln!();
    let step = total_steps;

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
        busy.as_secs_f64() / audio_secs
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
    println!("réinitialisations auto  : {}", resets.len());
    for (step, reason, d) in &resets {
        println!(
            "  à {:>6.1} s : {reason:?} en {}",
            *step as f32 * 0.08,
            ms(Some(*d))
        );
    }
    if per_minute.len() > 1 {
        println!("minute  p50       p99       max");
        for (i, p) in per_minute.iter().enumerate() {
            println!(
                "{:>6}  {:<9} {:<9} {}",
                i + 1,
                ms(p.percentile(0.5)),
                ms(p.percentile(0.99)),
                ms(p.percentile(1.0))
            );
        }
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
