//! Flux sortant : micro physique → moteur → micro virtuel.

use std::sync::mpsc;

use anyhow::{Context, Result};
use voxbridge_audio_pw::PwThread;
use voxbridge_core::config::{AppConfig, EngineKind, Lang, OriginalMix, Side};
use voxbridge_core::engine::{EngineIo, TranslationEngine};
use voxbridge_core::mix;
use voxbridge_core::playout::PlayoutConfig;
use voxbridge_core::validate::ValidationContext;
use voxbridge_core::voice::OutputSink;
use voxbridge_gemini::engine::GeminiEngine;

use crate::monitor::{self, Monitor};
use crate::secrets;
use crate::{EngineArg, OutgoingArgs};

/// Durée des rings entre PipeWire et le moteur.
const INPUT_RING_SECS: u32 = 2;
const OUTPUT_RING_SECS: u32 = 3;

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
    monitor::check_config(
        &cfg,
        &ValidationContext {
            gemini_key_present: api_key.is_some(),
            hibiki_weights_present: hibiki_weights_present(),
        },
    )?;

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
    let mut monitor = Monitor::new();
    if let Err(e) = monitor.wait_ready(&events) {
        session.stop();
        return Err(e);
    }
    let capture = pw.start_mic(&mic, caps.input_rate, in_producer)?;

    let report = || {
        let (frames, overflow) = capture.snapshot();
        format!(
            "capté {frames} (perdu {overflow}) | {}",
            monitor::playout_line("micro traduit", &playout, caps.output_rate)
        )
    };
    let result = monitor.run(&events, args.duration, report);
    println!("arrêt…");
    session.stop();
    monitor.drain(&events);
    pw.stop_streams()?;
    monitor.report(&report());
    result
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
    anyhow::bail!("voxbridge a été compilé sans Hibiki (feature `hibiki`)")
}
