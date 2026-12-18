//! Essai : original et traduction des sous-titres traduits par Gemini.
//!
//! Envoie un WAV (mono 16 kHz) en temps réel au même moteur que les
//! sous-titres traduits (`GeminiEngine`, echo, compression, audio précoce
//! gardé) et note chaque fragment de transcription, source (ce qui a été
//! entendu) et traduction, avec son heure d'arrivée sur l'horloge du flux.
//!
//! Sortie : une ligne JSON par fragment `{"t":…, "kind":"src"|"tr", "text":…}`.
//!
//! Exemple : `GEMINI_API_KEY=… cargo run --release -p voxbridge-gemini
//! --example spike_pairs -- --input samples/assistant/audio/autre.wav
//! --target en --model gemini-4-live-translate --out essai.jsonl`

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::Parser;
use voxbridge_core::config::{EngineKind, Side};
use voxbridge_core::engine::{EngineEvent, EngineIo, TranscriptKind, TranslationEngine};
use voxbridge_core::voice::OutputSink;
use voxbridge_gemini::engine::GeminiEngine;
use voxbridge_gemini::protocol::Compression;
use voxbridge_gemini::reconnect::ReconnectConfig;

const RATE: u32 = 16_000;
const CHUNK: usize = 1_600;

#[derive(Parser)]
struct Args {
    #[arg(long)]
    input: PathBuf,
    #[arg(long, default_value = "en")]
    target: String,
    #[arg(long)]
    model: String,
    #[arg(long)]
    out: PathBuf,
    /// Silence envoyé après l'entrée (s).
    #[arg(long, default_value_t = 10)]
    tail: u64,
}

fn read_wav(path: &PathBuf) -> Result<Vec<f32>> {
    let mut r = hound::WavReader::open(path).with_context(|| path.display().to_string())?;
    let spec = r.spec();
    if spec.sample_rate != RATE || spec.channels != 1 {
        bail!("attendu mono 16 kHz");
    }
    Ok(r.samples::<i16>()
        .map(|s| s.map(|v| f32::from(v) / 32768.0))
        .collect::<Result<_, _>>()?)
}

fn main() -> Result<()> {
    let args = Args::parse();
    let key = std::env::var("GEMINI_API_KEY").context("GEMINI_API_KEY absente")?;
    let mut audio = read_wav(&args.input)?;
    audio.extend(std::iter::repeat_n(0.0, args.tail as usize * RATE as usize));

    let engine = Box::new(GeminiEngine {
        api_key: key,
        model: args.model.clone(),
        target_language: args.target.clone(),
        echo_target_language: true,
        context_window_compression: Some(Compression::default()),
        reconnect: ReconnectConfig::default(),
        fault: None,
        keep_early_audio: true,
    });
    let (mut input, engine_input) = rtrb::RingBuffer::new(RATE as usize * 4);
    let (engine_output, mut output) = rtrb::RingBuffer::new(24_000 * 8);
    let (tx, events) = mpsc::channel();
    let io = EngineIo {
        side: Side::Incoming,
        input: engine_input,
        output: OutputSink::new(engine_output, EngineKind::Gemini.caps().output_rate),
    };
    let session = engine.start(io, tx).map_err(|e| anyhow::anyhow!("{e}"))?;
    let mut out = std::fs::File::create(&args.out)?;

    let start = Instant::now();
    for (n, chunk) in audio.chunks(CHUNK).enumerate() {
        for &s in chunk {
            let _ = input.push(s);
        }
        let due = start + Duration::from_millis(100 * (n as u64 + 1));
        loop {
            if let Ok(c) = output.read_chunk(output.slots()) {
                c.commit_all();
            }
            for event in events.try_iter() {
                // Heure du flux : position de l'audio envoyé.
                let t = start.elapsed().as_secs_f64();
                match event {
                    EngineEvent::Transcript { kind, text, .. } => {
                        let kind = match kind {
                            TranscriptKind::Source => "src",
                            TranscriptKind::Translation => "tr",
                        };
                        writeln!(
                            out,
                            "{}",
                            serde_json::json!({"t": (t * 1000.0).round() / 1000.0, "kind": kind, "text": text})
                        )?;
                        eprintln!("{t:7.2} {kind:3} {text}");
                    }
                    EngineEvent::Error { message, fatal, .. } => {
                        eprintln!(
                            "{t:7.2} ERREUR{} {message}",
                            if fatal { " fatale" } else { "" }
                        );
                        if fatal {
                            bail!(message);
                        }
                    }
                    EngineEvent::Status { status, .. } => eprintln!("{t:7.2} état {status:?}"),
                    _ => {}
                }
            }
            let now = Instant::now();
            if now >= due {
                break;
            }
            std::thread::sleep((due - now).min(Duration::from_millis(20)));
        }
    }
    session.stop();
    Ok(())
}
