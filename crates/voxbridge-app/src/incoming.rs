//! Flux entrant en ligne de commande : son d'une application → Gemini → casque.

use std::collections::BTreeMap;

use anyhow::Result;
use voxbridge_audio_pw::PwThread;
use voxbridge_core::config::{AppConfig, AppSelector, EngineKind, Lang, OriginalMix, Side};
use voxbridge_core::validate::ValidationContext;

use crate::{IncomingArgs, ModeArg, monitor, secrets};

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
    cfg.incoming.output = args.output.clone();

    let api_key = secrets::gemini_api_key().map(|(key, _)| key);
    monitor::check_config(
        &cfg,
        &ValidationContext {
            gemini_key_present: api_key.is_some(),
            hibiki_weights_present: false,
        },
    )?;
    println!(
        "« {} » → Gemini ({}) → casque, original : {}. Ctrl+C pour arrêter.",
        args.app,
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
