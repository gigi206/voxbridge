//! Validation d'une configuration avant démarrage (et pour griser la GUI).

use crate::config::{
    AppConfig, AppSelector, EngineKind, HIBIKI_CFG_RANGE, Lang, LocalVoice, OriginalMix, Side,
    VIRTUAL_MIC_NODE_NAME,
};

/// Informations d'exécution nécessaires à la validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationContext {
    pub gemini_key_present: bool,
    pub hibiki_weights_present: bool,
    /// Ce qui manque à la traduction locale (modèles, voix) ; rien : prête.
    pub local_missing: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    /// Empêche le démarrage.
    Error,
    /// Signalé à l'utilisateur, démarrage possible.
    Warning,
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum Issue {
    #[error("aucun flux activé")]
    NoFlowEnabled,
    #[error("flux {side} : code de langue invalide « {code} »")]
    InvalidLang { side: Side, code: String },
    // Pas de champ `source` : thiserror le prendrait pour la cause de l'erreur.
    #[error("flux {side} : {engine} ne traduit pas {from} → {target}")]
    UnsupportedPair {
        side: Side,
        engine: EngineKind,
        from: String,
        target: Lang,
    },
    #[error("flux entrant : Hibiki est réservé au flux sortant (une seule instance sur le GPU)")]
    HibikiOnIncoming,
    #[error("flux {side} : poids Hibiki absents, à télécharger")]
    HibikiWeightsMissing { side: Side },
    #[error("coefficient de ressemblance de voix (CFG) hors de [1, 10] : {0}")]
    HibikiCfgOutOfRange(f32),
    #[error("flux {side} : clé API Gemini absente")]
    GeminiKeyMissing { side: Side },
    #[error("flux entrant : aucune application sélectionnée")]
    NoAppSelected,
    #[error("flux entrant : voxbridge ne peut pas capturer son propre son")]
    CapturingOwnProcess,
    #[error("niveau de l'original hors de [0, 1] : {0}")]
    DuckingLevelOutOfRange(f32),
    #[error("flux sortant : le micro choisi est le micro virtuel de voxbridge (boucle)")]
    OutgoingMicIsVirtual,
    #[error("les deux flux utilisent Gemini : deux sessions facturées en parallèle")]
    BothFlowsOnGemini,
    #[error("flux sortant : la traduction locale est réservée au son d'une appli")]
    LocalOnOutgoing,
    #[error(
        "flux entrant : la traduction locale ne parle pas « {0} » (voix Pocket : anglais, \
         français, allemand, espagnol, italien, portugais, néerlandais)"
    )]
    LocalTargetUnsupported(Lang),
    #[error(
        "flux entrant : la voix siwis ne lit que le français, pas « {0} » (la voix \
         Pocket lit aussi anglais, allemand, espagnol, italien, portugais, néerlandais)"
    )]
    LocalVoiceFrenchOnly(Lang),
    #[error(
        "flux entrant : l'écoute {0} ne détecte pas la langue : choisir la langue entendue \
         (Nemotron, lui, la détecte)"
    )]
    LocalListenNeedsLanguage(&'static str),
    #[error("flux entrant : l'écoute {0} ne reconnaît pas « {1} »")]
    LocalListenLanguage(&'static str, Lang),
    #[error("flux entrant : {0}")]
    LocalMissing(String),
}

impl Issue {
    pub fn severity(&self) -> Severity {
        match self {
            Issue::BothFlowsOnGemini => Severity::Warning,
            _ => Severity::Error,
        }
    }
}

/// Renvoie tous les problèmes trouvés (vide = configuration valide).
pub fn validate(cfg: &AppConfig, ctx: &ValidationContext) -> Vec<Issue> {
    let mut issues = Vec::new();
    let enabled: Vec<Side> = [Side::Incoming, Side::Outgoing]
        .into_iter()
        .filter(|&s| cfg.flow(s).enabled)
        .collect();

    if enabled.is_empty() {
        issues.push(Issue::NoFlowEnabled);
    }

    for &side in &enabled {
        let flow = cfg.flow(side);
        let langs = flow.source_lang.iter().chain([&flow.target_lang]);
        let invalid: Vec<&Lang> = langs.filter(|l| !l.is_well_formed()).collect();
        for lang in &invalid {
            issues.push(Issue::InvalidLang {
                side,
                code: lang.to_string(),
            });
        }
        if side == Side::Incoming && flow.engine == EngineKind::Hibiki {
            issues.push(Issue::HibikiOnIncoming);
            continue;
        }
        if flow.engine == EngineKind::Local {
            if side == Side::Outgoing {
                issues.push(Issue::LocalOnOutgoing);
                continue;
            }
            let asr = cfg.incoming.local_asr;
            let heard = flow
                .source_lang
                .clone()
                .unwrap_or_else(|| Lang::new(Lang::AUTO));
            if invalid.is_empty() && asr.language(&heard).is_none() {
                issues.push(if heard.is_auto() {
                    Issue::LocalListenNeedsLanguage(asr.name())
                } else {
                    Issue::LocalListenLanguage(asr.name(), heard)
                });
            }
            let reader = cfg.incoming.local_reader;
            if invalid.is_empty() && !reader.speaks(&flow.target_lang) {
                let target = flow.target_lang.clone();
                issues.push(match reader {
                    LocalVoice::Siwis if LocalVoice::Pocket.speaks(&target) => {
                        Issue::LocalVoiceFrenchOnly(target)
                    }
                    _ => Issue::LocalTargetUnsupported(target),
                });
            }
            if let Some(why) = &ctx.local_missing {
                issues.push(Issue::LocalMissing(why.clone()));
            }
            continue;
        }
        if invalid.is_empty()
            && !flow
                .engine
                .caps()
                .supports(flow.source_lang.as_ref(), &flow.target_lang)
        {
            issues.push(Issue::UnsupportedPair {
                side,
                engine: flow.engine,
                from: flow.source_lang.as_ref().map_or_else(
                    || {
                        crate::i18n::tr!("détection automatique", "automatic detection", "自动检测")
                            .to_owned()
                    },
                    Lang::to_string,
                ),
                target: flow.target_lang.clone(),
            });
        }
        match flow.engine {
            EngineKind::Gemini if !ctx.gemini_key_present => {
                issues.push(Issue::GeminiKeyMissing { side })
            }
            EngineKind::Hibiki if !ctx.hibiki_weights_present => {
                issues.push(Issue::HibikiWeightsMissing { side })
            }
            _ => {}
        }
    }

    let on_engine = |kind| {
        enabled
            .iter()
            .filter(|&&s| cfg.flow(s).engine == kind)
            .count()
    };
    if on_engine(EngineKind::Hibiki) > 0 && !HIBIKI_CFG_RANGE.contains(&cfg.hibiki.cfg_alpha) {
        issues.push(Issue::HibikiCfgOutOfRange(cfg.hibiki.cfg_alpha));
    }
    if on_engine(EngineKind::Gemini) > 1 {
        issues.push(Issue::BothFlowsOnGemini);
    }

    if cfg.incoming.flow.enabled {
        if cfg.incoming.app.is_none() {
            issues.push(Issue::NoAppSelected);
        }
        if cfg.incoming.app.as_ref().is_some_and(AppSelector::is_self) {
            issues.push(Issue::CapturingOwnProcess);
        }
        if let OriginalMix::Ducked { level } = cfg.incoming.original_mix
            && !(0.0..=1.0).contains(&level)
        {
            issues.push(Issue::DuckingLevelOutOfRange(level));
        }
    }

    if cfg.outgoing.flow.enabled
        && cfg.mic_of(&cfg.outgoing.mic).as_deref() == Some(VIRTUAL_MIC_NODE_NAME)
    {
        issues.push(Issue::OutgoingMicIsVirtual);
    }

    issues
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::LocalAsr;

    fn ctx() -> ValidationContext {
        ValidationContext {
            gemini_key_present: true,
            hibiki_weights_present: true,
            local_missing: None,
        }
    }

    /// Config valide : entrant Gemini (auto → fr), sortant Hibiki (fr → en).
    fn valid_cfg() -> AppConfig {
        let mut cfg = AppConfig::default();
        cfg.incoming.app = Some(AppSelector::Name("Firefox".into()));
        cfg.outgoing.flow.engine = EngineKind::Hibiki;
        cfg.outgoing.flow.source_lang = Some(Lang::new("fr"));
        cfg
    }

    #[test]
    fn valid_configuration_has_no_issue() {
        assert_eq!(validate(&valid_cfg(), &ctx()), vec![]);
    }

    #[test]
    fn default_configuration_needs_an_app_and_warns_about_cost() {
        let issues = validate(&AppConfig::default(), &ctx());
        assert_eq!(issues, vec![Issue::BothFlowsOnGemini, Issue::NoAppSelected]);
        assert_eq!(issues[0].severity(), Severity::Warning);
        assert_eq!(issues[1].severity(), Severity::Error);
    }

    #[test]
    fn engine_flow_language_table() {
        let fr = || Some(Lang::new("fr"));
        let en = || Some(Lang::new("en"));
        // (moteur, flux, source, cible, accepté ?)
        let table = [
            (EngineKind::Hibiki, Side::Outgoing, fr(), "en", true),
            (EngineKind::Hibiki, Side::Outgoing, None, "en", false),
            (EngineKind::Hibiki, Side::Outgoing, en(), "fr", false),
            (EngineKind::Hibiki, Side::Incoming, None, "fr", false),
            (EngineKind::Hibiki, Side::Incoming, fr(), "en", false),
            (EngineKind::Gemini, Side::Incoming, None, "fr", true),
            (EngineKind::Gemini, Side::Outgoing, None, "en", true),
            (
                EngineKind::Gemini,
                Side::Outgoing,
                Some(Lang::new("ja")),
                "de",
                true,
            ),
        ];
        for (engine, side, source, target, ok) in table {
            let mut cfg = valid_cfg();
            cfg.outgoing.flow.engine = EngineKind::Gemini;
            let flow = match side {
                Side::Incoming => &mut cfg.incoming.flow,
                Side::Outgoing => &mut cfg.outgoing.flow,
            };
            flow.engine = engine;
            flow.source_lang = source;
            flow.target_lang = Lang::new(target);
            let issues = validate(&cfg, &ctx());
            let rejected = issues
                .iter()
                .any(|i| matches!(i, Issue::UnsupportedPair { .. } | Issue::HibikiOnIncoming));
            assert_eq!(!rejected, ok, "{engine} {side} → {target} : {issues:?}");
        }
    }

    #[test]
    fn hibiki_on_incoming_is_rejected_even_for_fr_to_en() {
        let mut cfg = valid_cfg();
        cfg.incoming.flow.engine = EngineKind::Hibiki;
        cfg.incoming.flow.source_lang = Some(Lang::new("fr"));
        cfg.incoming.flow.target_lang = Lang::new("en");
        assert_eq!(validate(&cfg, &ctx()), vec![Issue::HibikiOnIncoming]);
    }

    #[test]
    fn missing_resources() {
        let ctx = ValidationContext {
            gemini_key_present: false,
            hibiki_weights_present: false,
            local_missing: None,
        };
        assert_eq!(
            validate(&valid_cfg(), &ctx),
            vec![
                Issue::GeminiKeyMissing {
                    side: Side::Incoming
                },
                Issue::HibikiWeightsMissing {
                    side: Side::Outgoing
                },
            ]
        );
    }

    #[test]
    fn disabled_flow_is_not_checked() {
        let mut cfg = valid_cfg();
        cfg.incoming.flow.enabled = false;
        cfg.incoming.app = None;
        cfg.incoming.flow.target_lang = Lang::new("??");
        assert_eq!(validate(&cfg, &ctx()), vec![]);

        cfg.outgoing.flow.enabled = false;
        assert_eq!(validate(&cfg, &ctx()), vec![Issue::NoFlowEnabled]);
    }

    #[test]
    fn loops_and_ranges() {
        let mut cfg = valid_cfg();
        cfg.outgoing.mic = Some(VIRTUAL_MIC_NODE_NAME.into());
        cfg.incoming.original_mix = OriginalMix::Ducked { level: 1.5 };
        cfg.hibiki.cfg_alpha = 0.5;
        cfg.incoming.app = Some(AppSelector::Name("VoxBridge".into()));
        assert_eq!(
            validate(&cfg, &ctx()),
            vec![
                Issue::HibikiCfgOutOfRange(0.5),
                Issue::CapturingOwnProcess,
                Issue::DuckingLevelOutOfRange(1.5),
                Issue::OutgoingMicIsVirtual,
            ]
        );
    }

    #[test]
    fn invalid_language_code() {
        let mut cfg = valid_cfg();
        cfg.incoming.flow.target_lang = Lang::new("français");
        assert_eq!(
            validate(&cfg, &ctx()),
            vec![Issue::InvalidLang {
                side: Side::Incoming,
                code: "français".into()
            }]
        );
    }

    #[test]
    fn messages_are_readable() {
        let issue = Issue::UnsupportedPair {
            side: Side::Outgoing,
            engine: EngineKind::Hibiki,
            from: "détection automatique".into(),
            target: Lang::new("en"),
        };
        assert_eq!(
            issue.to_string(),
            "flux sortant : Hibiki ne traduit pas détection automatique → en"
        );
    }

    #[test]
    fn local_translation_is_incoming_only_towards_pocket_languages_and_installed() {
        let local = |side: Side, target: &str, missing: Option<&str>| {
            let mut cfg = valid_cfg();
            cfg.outgoing.flow.engine = EngineKind::Gemini;
            cfg.incoming.flow.engine = EngineKind::Gemini;
            let flow = match side {
                Side::Incoming => &mut cfg.incoming.flow,
                Side::Outgoing => &mut cfg.outgoing.flow,
            };
            flow.engine = EngineKind::Local;
            flow.target_lang = Lang::new(target);
            let ctx = ValidationContext {
                local_missing: missing.map(str::to_owned),
                ..ctx()
            };
            validate(&cfg, &ctx)
        };
        assert!(local(Side::Incoming, "fr", None).is_empty());
        assert!(local(Side::Incoming, "fr-CA", None).is_empty());
        assert!(local(Side::Incoming, "en", None).is_empty());
        assert!(local(Side::Incoming, "pt-BR", None).is_empty());
        assert!(matches!(
            local(Side::Incoming, "ja", None)[..],
            [Issue::LocalTargetUnsupported(_)]
        ));
        assert!(matches!(
            local(Side::Incoming, "fr", Some("voix Pocket absente"))[..],
            [Issue::LocalMissing(_)]
        ));
        assert!(matches!(
            local(Side::Outgoing, "fr", None)[..],
            [Issue::LocalOnOutgoing]
        ));
    }

    /// La voix siwis ne lit que le français : une autre cible est refusée.
    #[test]
    fn local_translation_follows_the_chosen_voice() {
        let local = |reader: LocalVoice, target: &str| {
            let mut cfg = valid_cfg();
            cfg.outgoing.flow.engine = EngineKind::Gemini;
            cfg.incoming.flow.engine = EngineKind::Local;
            cfg.incoming.flow.target_lang = Lang::new(target);
            cfg.incoming.local_reader = reader;
            validate(&cfg, &ctx())
        };
        assert!(local(LocalVoice::Siwis, "fr").is_empty());
        assert!(local(LocalVoice::Pocket, "en").is_empty());
        assert!(matches!(
            local(LocalVoice::Siwis, "en")[..],
            [Issue::LocalVoiceFrenchOnly(_)]
        ));
        // Langue d'aucune voix : le message des langues de Pocket.
        assert!(matches!(
            local(LocalVoice::Siwis, "ja")[..],
            [Issue::LocalTargetUnsupported(_)]
        ));
    }

    /// Cohere ne détecte pas la langue entendue ; aucune écoute n'entend
    /// une langue absente de sa fiche.
    #[test]
    fn local_translation_follows_the_chosen_listener() {
        let local = |asr: LocalAsr, source: Option<&str>| {
            let mut cfg = valid_cfg();
            cfg.outgoing.flow.engine = EngineKind::Gemini;
            cfg.incoming.flow.engine = EngineKind::Local;
            cfg.incoming.flow.source_lang = source.map(Lang::new);
            cfg.incoming.local_asr = asr;
            validate(&cfg, &ctx())
        };
        assert!(local(LocalAsr::Nemotron, None).is_empty());
        assert!(local(LocalAsr::Cohere, Some("en")).is_empty());
        assert!(matches!(
            local(LocalAsr::Cohere, None)[..],
            [Issue::LocalListenNeedsLanguage("Cohere")]
        ));
        assert!(matches!(
            local(LocalAsr::Cohere, Some("ru"))[..],
            [Issue::LocalListenLanguage("Cohere", _)]
        ));
        assert!(matches!(
            local(LocalAsr::Nemotron, Some("el"))[..],
            [Issue::LocalListenLanguage("Nemotron", _)]
        ));
    }
}
