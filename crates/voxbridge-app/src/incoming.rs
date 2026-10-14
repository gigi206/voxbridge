//! Flux entrant : son d'une application → Gemini → casque.

use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::sync::mpsc;

use anyhow::{Context, Result};
use voxbridge_audio_pw::{IncomingSetup, PwThread};
use voxbridge_core::config::{AppConfig, AppSelector, EngineKind, Lang, OriginalMix, Side};
use voxbridge_core::engine::{EngineIo, TranslationEngine};
use voxbridge_core::mix;
use voxbridge_core::playout::PlayoutConfig;
use voxbridge_core::validate::ValidationContext;
use voxbridge_core::voice::OutputSink;
use voxbridge_gemini::engine::GeminiEngine;

use crate::monitor::{self, Monitor};
use crate::secrets;
use crate::{IncomingArgs, ModeArg};

const ENGINE_RING_SECS: u32 = 2;
const TRANSLATION_RING_SECS: u32 = 3;

/// Applications qui produisent du son en ce moment (voxbridge exclu).
pub fn list_apps() -> Result<()> {
    let pw = PwThread::spawn()?;
    let mut apps: BTreeMap<String, usize> = BTreeMap::new();
    for node in pw.list_nodes()? {
        if node.is_foreign_app_stream() {
            *apps.entry(node.app).or_default() += 1;
        }
    }
    if apps.is_empty() {
        println!("aucune application ne joue de son");
    }
    for (app, streams) in apps {
        println!("{app}  ({streams} flux)");
    }
    Ok(())
}

pub fn run(args: IncomingArgs) -> Result<()> {
    let mode = match args.mode {
        ModeArg::Ducked => OriginalMix::Ducked { level: args.level },
        ModeArg::Unchanged => OriginalMix::Unchanged,
        ModeArg::Muted => OriginalMix::Muted,
    };
    let mut cfg = AppConfig::default();
    cfg.outgoing.flow.enabled = false;
    cfg.incoming.flow.engine = EngineKind::Gemini;
    cfg.incoming.flow.target_lang = Lang::new(&args.target);
    cfg.incoming.app = Some(AppSelector::Name(args.app.clone()));
    cfg.incoming.original_mix = mode;

    let api_key = secrets::gemini_api_key();
    monitor::check_config(
        &cfg,
        &ValidationContext {
            gemini_key_present: api_key.is_some(),
            hibiki_weights_present: false,
        },
    )?;

    let caps = EngineKind::Gemini.caps();
    let pw = PwThread::spawn().context("connexion à PipeWire")?;
    if pw.stale_redirects_cleaned > 0 {
        println!(
            "{} redirection(s) laissée(s) par un arrêt brutal précédent : effacée(s)",
            pw.stale_redirects_cleaned
        );
    }
    let present = pw
        .list_nodes()?
        .iter()
        .filter(|n| n.is_foreign_app_stream() && n.app == args.app)
        .count();
    if present == 0 {
        println!(
            "« {} » ne joue pas de son pour l'instant : ses flux seront pris dès qu'ils apparaîtront (voir `voxbridge apps`)",
            args.app
        );
    }

    let (engine_producer, engine_consumer) =
        rtrb::RingBuffer::new((caps.input_rate * ENGINE_RING_SECS) as usize);
    let (translation_producer, translation_consumer) =
        rtrb::RingBuffer::new((caps.output_rate * TRANSLATION_RING_SECS) as usize);

    let engine = Box::new(GeminiEngine {
        api_key: api_key.context("GEMINI_API_KEY absente")?,
        model: cfg.gemini.model.clone(),
        target_language: cfg.incoming.flow.target_lang.to_string(),
        echo_target_language: mix::echo_target_language(Side::Incoming, &mode),
        reconnect: Default::default(),
    });
    let (events_tx, events) = mpsc::channel();
    let session = engine.start(
        EngineIo {
            side: Side::Incoming,
            input: engine_consumer,
            output: OutputSink::new(translation_producer, caps.output_rate),
        },
        events_tx,
    )?;
    let mut monitor = Monitor::new();
    if let Err(e) = monitor.wait_ready(&events) {
        session.stop();
        return Err(e);
    }

    let (prefill, target, max) = caps.playout_ms;
    let stats = pw.start_incoming(
        IncomingSetup {
            app: args.app.clone(),
            mode,
            engine_rate: caps.input_rate,
            translation_rate: caps.output_rate,
            playout: PlayoutConfig::from_ms(caps.output_rate, prefill, target, max),
            output: args.output.clone(),
        },
        engine_producer,
        translation_consumer,
    )?;
    println!(
        "« {} » → Gemini ({}) → casque, original : {}. Ctrl+C pour arrêter.",
        args.app,
        args.target,
        match mode {
            OriginalMix::Ducked { level } =>
                format!("baissé à {:.0} % pendant la traduction", level * 100.0),
            OriginalMix::Unchanged => "inchangé".into(),
            OriginalMix::Muted => "coupé".into(),
        }
    );

    let report = || {
        let (frames, overflow) = stats.capture.snapshot();
        let mut line = format!(
            "flux appli {} | capté {frames} (perdu {overflow}) | {}",
            stats.app_streams.load(Ordering::Relaxed),
            monitor::playout_line("traduction", &stats.translation, caps.output_rate),
        );
        if mode.replays_original() {
            line += &format!(
                " | {} (perdu à la capture {}) | gain {:.2}",
                monitor::playout_line("original", &stats.original, 48_000),
                stats.original_capture_overflow.load(Ordering::Relaxed),
                stats.duck_gain()
            );
        }
        line
    };
    let result = monitor.run(&events, args.duration, report);
    println!("arrêt…");
    session.stop();
    monitor.drain(&events);
    // Remet l'application sur son routage d'origine.
    pw.stop_streams()?;
    monitor.report(&report());
    result
}
