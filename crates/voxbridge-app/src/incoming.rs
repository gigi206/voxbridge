//! Flux entrant en ligne de commande : son d'une application → Gemini (ou
//! traduction locale) → casque.

use std::collections::BTreeMap;

use anyhow::{Result, bail};
use voxbridge_audio_pw::PwThread;
use voxbridge_core::config::{
    AppConfig, AppSelector, EngineKind, Lang, LocalAsr, LocalVoice, OriginalMix, Side,
};
use voxbridge_core::validate::ValidationContext;

use crate::{
    AsrArg, IncomingArgs, IncomingEngineArg, ModeArg, TtsArg, incoming_local, monitor, secrets,
};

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

/// Options du moteur local, sans lui : elles ne serviraient à rien, et le son
/// partirait en ligne sans que la commande le dise.
pub fn only_local_options(args: &IncomingArgs) -> Result<()> {
    if matches!(args.engine, IncomingEngineArg::Local) {
        return Ok(());
    }
    for (option, given, what) in [
        ("--asr", args.asr.is_some(), "écoute"),
        ("--tts", args.tts.is_some(), "voix"),
        ("--voice", args.voice.is_some(), "voix"),
        ("--source", args.source.is_some(), "langue entendue"),
    ] {
        if given {
            bail!("{option} : {what} du moteur local ; ajouter --engine local");
        }
    }
    Ok(())
}

pub fn run(args: IncomingArgs) -> Result<()> {
    only_local_options(&args)?;
    let mode = match args.mode {
        ModeArg::Ducked => OriginalMix::Ducked { level: args.level },
        ModeArg::Unchanged => OriginalMix::Unchanged,
        ModeArg::Muted => OriginalMix::Muted,
    };
    let mut cfg = AppConfig::default();
    cfg.outgoing.flow.enabled = false;
    let engine = match args.engine {
        IncomingEngineArg::Gemini => EngineKind::Gemini,
        IncomingEngineArg::Local => EngineKind::Local,
    };
    cfg.incoming.flow.engine = engine;
    cfg.incoming.flow.source_lang = args.source.as_deref().map(Lang::new);
    cfg.incoming.flow.target_lang = Lang::new(&args.target);
    cfg.incoming.app = Some(AppSelector::Name(args.app.clone()));
    cfg.incoming.original_mix = mode;
    cfg.incoming.output = args.output.clone();
    cfg.incoming.on_screen = args.screen.into();
    cfg.incoming.local_voice = args.voice.clone().unwrap_or_else(|| {
        voxbridge_pocket::Language::from_code(&args.target)
            .map_or(
                voxbridge_core::config::POCKET_DEFAULT_VOICE,
                voxbridge_pocket::native_voice,
            )
            .to_owned()
    });

    cfg.incoming.local_asr = match args.asr {
        None | Some(AsrArg::Nemotron) => LocalAsr::Nemotron,
        Some(AsrArg::Cohere) => LocalAsr::Cohere,
    };
    cfg.incoming.local_reader = match args.tts {
        None | Some(TtsArg::Pocket) => LocalVoice::Pocket,
        Some(TtsArg::Siwis) => LocalVoice::Siwis,
    };

    let api_key = secrets::gemini_key_or_say(engine == EngineKind::Gemini);
    monitor::check_config(
        &cfg,
        &ValidationContext {
            gemini_key_present: api_key.is_some(),
            hibiki_weights_present: false,
            local_missing: (engine == EngineKind::Local)
                .then(|| incoming_local::missing(&cfg.incoming))
                .flatten(),
        },
    )?;
    println!(
        "« {} » → {} ({}) → casque, original : {}. Ctrl+C pour arrêter.",
        args.app,
        match engine {
            EngineKind::Local => "traduction locale, phrase par phrase",
            EngineKind::Gemini => "Gemini",
            EngineKind::Hibiki => "Hibiki",
        },
        args.target,
        match mode {
            OriginalMix::Ducked { level } => {
                format!("baissé à {:.0} % pendant la traduction", level * 100.0)
            }
            OriginalMix::Unchanged => "inchangé".into(),
            OriginalMix::Muted => "coupé".into(),
        }
    );
    if let Some(n) = args.cycles {
        return monitor::run_cycles(Side::Incoming, cfg, api_key, n, args.duration.unwrap_or(3));
    }
    monitor::run_cli(Side::Incoming, cfg, api_key, args.duration)
}
