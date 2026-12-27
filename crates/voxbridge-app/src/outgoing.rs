//! Flux sortant en ligne de commande : micro physique → moteur → micro virtuel.

use anyhow::Result;
use voxbridge_audio_pw::PwThread;
use voxbridge_core::config::{AppConfig, EngineKind, Lang, Side};
use voxbridge_core::validate::ValidationContext;

use crate::{EngineArg, OutgoingArgs, flows, monitor, secrets};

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
    cfg.hibiki.weights = args.weights.into();

    let api_key = secrets::gemini_key_or_say(kind == EngineKind::Gemini);
    monitor::check_config(
        &cfg,
        &ValidationContext {
            gemini_key_present: api_key.is_some(),
            hibiki_weights_present: flows::hibiki_weights_present(cfg.hibiki.weights),
            local_missing: None,
        },
    )?;
    if let Some(n) = args.cycles {
        return monitor::run_cycles(Side::Outgoing, cfg, api_key, n, args.duration.unwrap_or(3));
    }
    monitor::run_cli(Side::Outgoing, cfg, api_key, args.duration)
}
