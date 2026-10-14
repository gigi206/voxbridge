//! Flux sortant : micro physique → moteur → micro virtuel.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use voxbridge_audio_pw::{CaptureStats, PlayoutCounters, PwThread};
use voxbridge_core::config::{AppConfig, EngineKind, Lang, OriginalMix, Side};
use voxbridge_core::engine::{
    EngineEvent, EngineIo, EngineStatus, TranscriptKind, TranslationEngine,
};
use voxbridge_core::latency::Percentiles;
use voxbridge_core::mix;
use voxbridge_core::playout::PlayoutConfig;
use voxbridge_core::validate::{Severity, ValidationContext, validate};
use voxbridge_core::voice::OutputSink;
use voxbridge_gemini::engine::GeminiEngine;

use crate::secrets;
use crate::{EngineArg, OutgoingArgs};

/// Durée des rings entre PipeWire et le moteur.
const INPUT_RING_SECS: u32 = 2;
const OUTPUT_RING_SECS: u32 = 3;
const STATS_PERIOD: Duration = Duration::from_secs(5);
/// Chargement d'Hibiki : 1 à 13 s mesurées ; connexion Gemini : quelques secondes.
const READY_TIMEOUT: Duration = Duration::from_secs(60);

pub fn list_mics() -> Result<()> {
    let pw = PwThread::spawn()?;
    let default = pw.default_source()?;
    for node in pw
        .list_nodes()?
        .into_iter()
        .filter(|n| n.class.starts_with("Audio/Source"))
    {
        let mark = if default.as_deref() == Some(node.name.as_str()) {
            " (par défaut)"
        } else {
            ""
        };
        println!("{}  « {} »{mark}", node.name, node.description);
    }
    Ok(())
}

fn hibiki_weights_present() -> bool {
    #[cfg(feature = "hibiki")]
    {
        voxbridge_hibiki::weights::local_dir(Default::default()).is_some()
    }
    #[cfg(not(feature = "hibiki"))]
    false
}

pub fn run(args: OutgoingArgs) -> Result<()> {
    let kind = match args.engine {
        EngineArg::Hibiki => EngineKind::Hibiki,
        EngineArg::Gemini => EngineKind::Gemini,
    };
    let source = args
        .source
        .clone()
        .or_else(|| (kind == EngineKind::Hibiki).then(|| "fr".to_owned()));

    let mut cfg = AppConfig::default();
    cfg.incoming.flow.enabled = false;
    cfg.outgoing.flow.engine = kind;
    cfg.outgoing.flow.source_lang = source.map(Lang::new);
    cfg.outgoing.flow.target_lang = Lang::new(&args.target);
    cfg.outgoing.mic = args.mic.clone();
    cfg.hibiki.cfg_alpha = args.cfg;

    let api_key = secrets::gemini_api_key();
    let issues = validate(
        &cfg,
        &ValidationContext {
            gemini_key_present: api_key.is_some(),
            hibiki_weights_present: hibiki_weights_present(),
            own_pid: std::process::id(),
            captured_app_pid: None,
        },
    );
    for issue in &issues {
        let label = match issue.severity() {
            Severity::Error => "erreur",
            Severity::Warning => "attention",
        };
        eprintln!("{label} : {issue}");
    }
    if issues.iter().any(|i| i.severity() == Severity::Error) {
        bail!("configuration invalide");
    }

    let caps = kind.caps();
    let pw = PwThread::spawn().context("connexion à PipeWire")?;
    let mic = match &args.mic {
        Some(mic) => mic.clone(),
        None => pw
            .default_source()?
            .context("aucune source par défaut : préciser --mic (voir `voxbridge mics`)")?,
    };

    let (in_producer, in_consumer) =
        rtrb::RingBuffer::new((caps.input_rate * INPUT_RING_SECS) as usize);
    let (out_producer, out_consumer) =
        rtrb::RingBuffer::new((caps.output_rate * OUTPUT_RING_SECS) as usize);
    let (prefill, target, max) = caps.playout_ms;
    let playout = pw.start_virtual_mic(
        out_consumer,
        caps.output_rate,
        PlayoutConfig::from_ms(caps.output_rate, prefill, target, max),
    )?;
    println!("micro « {mic} » → {kind} → « Micro traduit » (translated_mic). Ctrl+C pour arrêter.");

    let engine: Box<dyn TranslationEngine> = match kind {
        EngineKind::Gemini => Box::new(GeminiEngine {
            api_key: api_key.context("GEMINI_API_KEY absente")?,
            model: cfg.gemini.model.clone(),
            target_language: cfg.outgoing.flow.target_lang.to_string(),
            echo_target_language: mix::echo_target_language(
                Side::Outgoing,
                &OriginalMix::default(),
            ),
            reconnect: Default::default(),
        }),
        EngineKind::Hibiki => hibiki_engine(&cfg)?,
    };
    let (events_tx, events) = mpsc::channel();
    let session = engine.start(
        EngineIo {
            side: Side::Outgoing,
            input: in_consumer,
            output: OutputSink::new(out_producer, caps.output_rate),
        },
        events_tx,
    )?;

    // Le micro n'est capté qu'une fois le moteur prêt : sinon l'audio du
    // chargement déborde du ring et fausse le compteur de pertes.
    let mut monitor = Monitor::new(caps.output_rate);
    let ready_deadline = Instant::now() + READY_TIMEOUT;
    loop {
        let timeout = ready_deadline.saturating_duration_since(Instant::now());
        match events.recv_timeout(timeout) {
            Ok(EngineEvent::Status {
                status: EngineStatus::Ready,
                ..
            }) => {
                monitor.on_event(EngineEvent::Status {
                    side: Side::Outgoing,
                    status: EngineStatus::Ready,
                });
                break;
            }
            Ok(EngineEvent::Status {
                status: EngineStatus::Stopped,
                ..
            }) => {
                while let Ok(event) = events.try_recv() {
                    monitor.on_event(event);
                }
                session.stop();
                bail!("le moteur s'est arrêté avant d'être prêt");
            }
            Ok(event) => monitor.on_event(event),
            Err(_) => {
                session.stop();
                bail!("moteur pas prêt après {} s", READY_TIMEOUT.as_secs());
            }
        }
    }
    let capture = pw.start_mic(&mic, caps.input_rate, in_producer)?;

    let stop = Arc::new(AtomicBool::new(false));
    let s = stop.clone();
    ctrlc::set_handler(move || s.store(true, Ordering::Relaxed))?;
    let deadline = args
        .duration
        .map(|d| Instant::now() + Duration::from_secs(d));
    while !stop.load(Ordering::Relaxed) && deadline.is_none_or(|d| Instant::now() < d) {
        match events.recv_timeout(Duration::from_millis(200)) {
            Ok(event) => monitor.on_event(event),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        monitor.maybe_report(&capture, &playout);
    }
    println!("arrêt…");
    session.stop();
    while let Ok(event) = events.try_recv() {
        monitor.on_event(event);
    }
    pw.stop_streams()?;
    monitor.report(&capture, &playout);
    Ok(())
}

#[cfg(feature = "hibiki")]
fn hibiki_engine(cfg: &AppConfig) -> Result<Box<dyn TranslationEngine>> {
    use voxbridge_hibiki::model::{HibikiFiles, TranslatorOptions};
    use voxbridge_hibiki::worker::{DeviceChoice, HibikiEngine, check_realtime_device};

    let device = DeviceChoice::Cuda(0);
    check_realtime_device(device).map_err(anyhow::Error::msg)?;
    let dir =
        voxbridge_hibiki::weights::local_dir(cfg.hibiki.weights).context("poids Hibiki absents")?;
    Ok(Box::new(HibikiEngine {
        files: HibikiFiles::from_dir(&dir)?,
        device,
        options: TranslatorOptions {
            cfg_alpha: f64::from(cfg.hibiki.cfg_alpha),
            ..TranslatorOptions::default()
        },
    }))
}

#[cfg(not(feature = "hibiki"))]
fn hibiki_engine(_: &AppConfig) -> Result<Box<dyn TranslationEngine>> {
    bail!("voxbridge a été compilé sans Hibiki (feature `hibiki`)")
}

/// Agrège les événements et affiche un état périodique.
struct Monitor {
    output_rate: u32,
    step_times: Percentiles,
    end_offsets: Percentiles,
    prompt_tokens: u64,
    response_tokens: u64,
    levels: (f32, f32),
    last_report: Instant,
}

impl Monitor {
    fn new(output_rate: u32) -> Self {
        Self {
            output_rate,
            step_times: Percentiles::new(10_000),
            end_offsets: Percentiles::new(1_000),
            prompt_tokens: 0,
            response_tokens: 0,
            levels: (-200.0, -200.0),
            last_report: Instant::now(),
        }
    }

    fn on_event(&mut self, event: EngineEvent) {
        match event {
            EngineEvent::Status { status, .. } => println!("état : {status:?}"),
            EngineEvent::Transcript {
                kind, text, lang, ..
            } => {
                let label = match kind {
                    TranscriptKind::Source => "entendu",
                    TranscriptKind::Translation => "traduit",
                };
                let lang = lang.map_or_else(|| "?".to_owned(), |l| l.to_string());
                println!("[{label} {lang}] {text}");
            }
            EngineEvent::StepTime { duration, .. } => self.step_times.record(duration),
            EngineEvent::Usage {
                prompt_tokens,
                response_tokens,
                ..
            } => {
                self.prompt_tokens += prompt_tokens;
                self.response_tokens += response_tokens;
            }
            EngineEvent::Levels {
                input_dbfs,
                output_dbfs,
                ..
            } => self.levels = (input_dbfs, output_dbfs),
            EngineEvent::EndOffset { duration, .. } => {
                self.end_offsets.record(duration);
                println!("latence de fin de phrase : {:.1} s", duration.as_secs_f32());
            }
            EngineEvent::Error { message, fatal, .. } => {
                let label = if fatal { "ERREUR" } else { "incident" };
                eprintln!("{label} : {message}");
            }
        }
    }

    fn maybe_report(&mut self, capture: &CaptureStats, playout: &PlayoutCounters) {
        if self.last_report.elapsed() >= STATS_PERIOD {
            self.report(capture, playout);
        }
    }

    fn report(&mut self, capture: &CaptureStats, playout: &PlayoutCounters) {
        self.last_report = Instant::now();
        let (frames, overflow) = capture.snapshot();
        let load = |a: &std::sync::atomic::AtomicU64| a.load(Ordering::Relaxed);
        let ms = |d: Option<Duration>| {
            d.map_or("—".into(), |d| {
                format!("{:.0} ms", d.as_secs_f64() * 1000.0)
            })
        };
        let mut line = format!(
            "micro {:.0} dB / sortie {:.0} dB | capté {frames} (perdu {overflow}) | tampon {} ms, trous {}, jetés {}, vidages {}",
            self.levels.0,
            self.levels.1,
            load(&playout.fill) * 1000 / u64::from(self.output_rate),
            load(&playout.underruns),
            load(&playout.discarded),
            load(&playout.flushes),
        );
        if !self.step_times.is_empty() {
            line += &format!(
                " | pas p50 {} p99 {}",
                ms(self.step_times.percentile(0.5)),
                ms(self.step_times.percentile(0.99))
            );
        }
        if !self.end_offsets.is_empty() {
            line += &format!(" | latence p50 {}", ms(self.end_offsets.percentile(0.5)));
        }
        if self.prompt_tokens > 0 {
            line += &format!(" | jetons {}/{}", self.prompt_tokens, self.response_tokens);
        }
        println!("{line}");
    }
}
