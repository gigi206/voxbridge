use std::collections::HashSet;

use super::availability::service_state;
use super::changes::default_pick;
use super::*;
use crate::config::{
    AppSelector, Capability, DecisionRef, DictationEngine, EngineKind, HibikiWeights, LocalAsr,
    LocalVoice, ReaderEngine, ServiceModel, SpeakerEngine, SubtitleEngine, TriageConfig,
};
use crate::offers::State;
use crate::usages::{self, LocalPart, Usage};
use crate::validate::{Issue, ValidationContext, validate};

/// Étapes qui servent d'après une configuration d'essai (ses chaînes
/// telles qu'elle les dit).
fn current(cfg: &AppConfig, activity: Activity) -> Vec<Step> {
    active(
        activity,
        &from_config(cfg, activity),
        &langs(cfg, activity),
        cfg.subtitles.app.is_some(),
    )
}

/// Machine et comptes d'un essai.
struct World {
    key: bool,
    installed: bool,
    gpu: bool,
    listing: Option<Vec<GeminiModel>>,
    services: Vec<ServiceConfig>,
}

impl World {
    fn ready() -> Self {
        Self {
            key: true,
            installed: true,
            gpu: true,
            listing: None,
            services: Vec::new(),
        }
    }

    fn with<R>(&self, f: impl FnOnce(&Context) -> R) -> R {
        let installed = |_: LocalPart| self.installed;
        let gpu_fits = |_: &EngineId| self.gpu;
        let service_key = |_: &str| self.key;
        f(&Context {
            gemini_key: self.key,
            gemini_models: self.listing.as_deref(),
            services: &self.services,
            service_key: &service_key,
            installed: &installed,
            gpu_fits: &gpu_fits,
            hibiki: HibikiWeights::default(),
        })
    }
}

pub(crate) fn service() -> ServiceConfig {
    let model = |id: &str, capability| ServiceModel {
        id: id.into(),
        capability,
        ..ServiceModel::default()
    };
    ServiceConfig {
        id: "s1".into(),
        name: "Mistral".into(),
        protocol: TriageProtocol::Chat,
        base_url: "https://api.mistral.ai/v1".into(),
        models: vec![
            model("mistral-small", Capability::Text),
            model("dec", Capability::Decision),
            model("untested", Capability::Unknown),
        ],
        keyless: false,
    }
}

/// Réglages de l'assistant à essayer, dont des choix en sommeil.
fn assistant_variant(cfg: &mut AppConfig, i: usize) {
    let a = &mut cfg.assistant;
    match i % 4 {
        0 => {}
        1 => {
            a.model = "mistral-small".into();
            a.service = Some("s1".into());
            a.backup_model = Some("gemini-3.5-flash".into());
            a.per_mode = true;
            a.ask_model = "gemini-x".into();
            a.recap_model = "mistral-small".into();
            a.recap_service = Some("s1".into());
            let t = &mut a.triage;
            t.enabled = true;
            t.service = Some("s1".into());
            t.model = "dec".into();
            t.threshold = 40;
            t.backup = Some(DecisionRef {
                service: None,
                base_url: "http://127.0.0.1:8899/v1".into(),
                model: "d3-mini".into(),
                threshold: 30,
            });
        }
        2 => {
            a.ask_model = "dormant-ask".into();
            a.ask_service = Some("s1".into());
            a.recap_service = Some("s1".into());
            a.backup_service = Some("s1".into());
            a.triage = TriageConfig {
                enabled: true,
                service: None,
                protocol: TriageProtocol::Chat,
                base_url: "https://gw.example/v1".into(),
                model: "gw-model".into(),
                threshold: 55,
                backup: None,
            };
        }
        _ => {
            a.backup_model = Some(a.model.clone());
            a.triage.enabled = true;
        }
    }
}

/// Grille de configurations : moteurs, relais, cases, langues, assistant.
pub(crate) fn configs() -> Vec<AppConfig> {
    let mut all = Vec::new();
    for flow in [EngineKind::Gemini, EngineKind::Hibiki, EngineKind::Local] {
        for (reader, voice, lang, tts) in [
            (ReaderEngine::Gemini, LocalVoice::Pocket, "fr", 2),
            (ReaderEngine::Gemini, LocalVoice::Siwis, "fr", 0),
            (ReaderEngine::Local, LocalVoice::Siwis, "en", 2),
            (ReaderEngine::Local, LocalVoice::Pocket, "pt-BR", 1),
        ] {
            for (dictation, fallback) in [
                (DictationEngine::Gemini, None),
                (DictationEngine::Gemini, Some(LocalAsr::Cohere)),
                (DictationEngine::Gemini, Some(LocalAsr::Nemotron)),
                (DictationEngine::Cohere, None),
                (DictationEngine::Nemotron, Some(LocalAsr::Cohere)),
            ] {
                for subtitles in [
                    SubtitleEngine::Gemini,
                    SubtitleEngine::Nemotron,
                    SubtitleEngine::Cohere,
                ] {
                    for (app, translate, speakers, relay) in [
                        (false, true, true, true),
                        (true, false, false, false),
                        (true, true, false, true),
                        (true, true, true, false),
                        (true, false, true, true),
                    ] {
                        for speaker in [SpeakerEngine::Light, SpeakerEngine::Precise] {
                            let mut cfg = AppConfig {
                                services: vec![service()],
                                ..AppConfig::default()
                            };
                            cfg.incoming.flow.engine = flow;
                            cfg.incoming.flow.target_lang = Lang::new("de");
                            cfg.incoming.local_voice = "juergen".into();
                            // Écoute et voix locales de l'appli, variées.
                            let n = all.len();
                            if n % 3 == 1 {
                                cfg.incoming.local_asr = LocalAsr::Cohere;
                            }
                            if n % 5 == 2 {
                                cfg.incoming.local_reader = LocalVoice::Siwis;
                            }
                            cfg.outgoing.flow.engine = flow;
                            cfg.gemini.outgoing_model = "gemini-out".into();
                            cfg.gemini.subtitles_model = "gemini-sub".into();
                            cfg.reader.engine = reader;
                            cfg.reader.local_voice = voice;
                            cfg.reader.language = Lang::new(lang);
                            cfg.reader.pocket_voice = "marius".into();
                            cfg.gemini.tts_models.truncate(tts);
                            cfg.dictation.engine = dictation;
                            cfg.dictation.fallback = fallback;
                            cfg.dictation.correction = fallback.is_some();
                            cfg.gemini.text_model = "gemini-correct".into();
                            let s = &mut cfg.subtitles;
                            s.engine = subtitles;
                            s.app = app.then(|| "Firefox".to_owned());
                            s.translate = translate;
                            s.speakers = speakers;
                            s.speaker_engine = speaker;
                            s.fallback = relay;
                            assistant_variant(&mut cfg, all.len());
                            all.push(cfg);
                        }
                    }
                }
            }
        }
    }
    assert_eq!(all.len(), 3 * 4 * 5 * 3 * 5 * 2);
    all
}

#[test]
fn identifiers_round_trip_and_unknown_ones_are_kept() {
    let mut all: Vec<EngineId> = EngineId::BUILTINS.to_vec();
    all.push(EngineId::Service("mistral-1".into()));
    let mut seen = HashSet::new();
    for e in all {
        let id = e.to_string();
        assert!(seen.insert(id.clone()), "identifiant en double : {id}");
        assert_eq!(EngineId::known(&id), Some(e.clone()));
        let json = serde_json::to_string(&e).unwrap();
        assert_eq!(json, format!("\"{id}\""));
        assert_eq!(serde_json::from_str::<EngineId>(&json).unwrap(), e);
    }
    for bad in [
        "",
        "gemini:",
        "gemini:video",
        "service:",
        "Nemotron",
        "local",
    ] {
        assert!(EngineId::known(bad).is_none(), "{bad} accepté");
        let kept = EngineId::from(bad.to_owned());
        assert_eq!(kept, EngineId::Unknown(bad.into()));
        assert_eq!(kept.to_string(), bad);
    }
}

#[test]
fn every_builtin_has_a_role_and_every_slot_a_default() {
    for e in EngineId::BUILTINS {
        assert!(!e.roles().is_empty(), "{e} sans rôle");
    }
    for f in GeminiFamily::ALL {
        assert!(EngineId::BUILTINS.contains(&EngineId::Gemini(f)));
    }
    for a in Activity::ALL {
        for &slot in a.slots() {
            let pick = default_pick(a, slot, None).unwrap();
            assert!(pick.engine.roles().contains(&slot.role()), "{a:?} {slot:?}");
        }
    }
}

fn engine_issue(i: &Issue) -> bool {
    matches!(
        i,
        Issue::UnsupportedPair { .. }
            | Issue::HibikiOnIncoming
            | Issue::HibikiWeightsMissing { .. }
            | Issue::GeminiKeyMissing { .. }
            | Issue::LocalOnOutgoing
            | Issue::LocalTargetUnsupported(_)
            | Issue::LocalVoiceFrenchOnly(_)
            | Issue::LocalListenNeedsLanguage(_)
            | Issue::LocalListenLanguage(..)
            | Issue::LocalMissing(_)
    )
}

/// Le registre refuse exactement ce que `validate` refuse, pour les deux
/// sens de traduction.
#[test]
fn flows_agree_with_validate() {
    let sources = [
        None,
        Some("fr"),
        Some("en"),
        Some("de-DE"),
        Some("ja"),
        // Que Nemotron ne transcrit pas.
        Some("el"),
    ];
    let targets = ["fr", "en", "ja", "nl", "pt-BR", "zh-Hans"];
    let mut cases = 0;
    for side in [Side::Incoming, Side::Outgoing] {
        for engine in [EngineKind::Gemini, EngineKind::Hibiki, EngineKind::Local] {
            for source in sources {
                for target in targets {
                    for (key, present) in
                        [(true, true), (true, false), (false, true), (false, false)]
                    {
                        let mut cfg = AppConfig::default();
                        cfg.incoming.app = Some(AppSelector::Name("Firefox".into()));
                        cfg.incoming.flow.enabled = side == Side::Incoming;
                        cfg.outgoing.flow.enabled = side == Side::Outgoing;
                        let flow = match side {
                            Side::Incoming => &mut cfg.incoming.flow,
                            Side::Outgoing => &mut cfg.outgoing.flow,
                        };
                        flow.engine = engine;
                        flow.source_lang = source.map(Lang::new);
                        flow.target_lang = Lang::new(target);
                        let vctx = ValidationContext {
                            gemini_key_present: key,
                            hibiki_weights_present: present,
                            local_missing: (!present).then(|| "absent".into()),
                        };
                        let refused = validate(&cfg, &vctx).iter().any(engine_issue);
                        let world = World {
                            key,
                            installed: present,
                            ..World::ready()
                        };
                        let a = Activity::from(side);
                        let usable = world.with(|ctx| {
                            check_chain(a, &current(&cfg, a), &langs(&cfg, a), ctx)
                                .iter()
                                .all(Availability::usable)
                        });
                        assert_eq!(
                            !refused, usable,
                            "{side:?} {engine:?} {source:?} → {target}, clé {key}, \
                                 modèles {present}"
                        );
                        cases += 1;
                    }
                }
            }
        }
    }
    assert_eq!(cases, 2 * 3 * 6 * 6 * 4);
}

fn usage_parts(u: &Usage) -> HashSet<LocalPart> {
    std::iter::once(&u.choice)
        .chain(&u.backups)
        .flat_map(|e| e.parts.iter().copied())
        .collect()
}

fn step_parts(
    steps: &[Step],
    activity: Activity,
    langs: &Langs,
    cfg: &AppConfig,
) -> HashSet<LocalPart> {
    steps
        .iter()
        .flat_map(|s| std::iter::once(&s.pick).chain(&s.backups))
        .flat_map(|p| p.engine.parts(activity, langs, cfg.hibiki.weights))
        .map(|(p, _)| p)
        .collect()
}

fn catalog_parts(cfg: &AppConfig, activity: Activity) -> HashSet<LocalPart> {
    let mut steps = current(cfg, activity);
    if idle(cfg, activity, Slot::Translate) {
        steps.retain(|s| s.slot != Slot::Translate);
        // Le relais de Gemini n'aurait rien à traduire non plus.
        for step in steps.iter_mut().filter(|s| s.slot == Slot::LiveTranslate) {
            step.backups.clear();
        }
    }
    step_parts(&steps, activity, &langs(cfg, activity), cfg)
}

fn service_id(p: &Pick) -> Option<String> {
    match &p.engine {
        EngineId::Service(id) => Some(id.clone()),
        _ => None,
    }
}

/// Destination et service du choix puis des secours.
fn routes(step: &Step, cfg: &AppConfig) -> Vec<(Sink, Option<String>)> {
    std::iter::once(&step.pick)
        .chain(&step.backups)
        .map(|p| (p.sink(&cfg.services), service_id(p)))
        .collect()
}

fn usage_routes(u: &Usage) -> Vec<(Sink, Option<String>)> {
    std::iter::once(&u.choice)
        .chain(&u.backups)
        .map(|e| (e.sink.clone(), e.service.clone()))
        .collect()
}

/// Mêmes modèles locaux, mêmes destinations et mêmes services que
/// `usages`.
fn agrees_with_usages(cfg: &AppConfig) {
    let list = usages::usages(cfg, &Chains::from_config(cfg));
    let usage = |name: &str| list.iter().find(|u| u.name == name).unwrap();
    for (activity, u) in [
        (Activity::AppAudio, usage("Traduction entrante")),
        (Activity::MyVoice, usage("Traduction sortante")),
        (Activity::Reading, usage("Lecture à voix haute")),
    ] {
        assert_eq!(catalog_parts(cfg, activity), usage_parts(u), "{activity:?}");
        let first = &current(cfg, activity)[0].pick;
        assert_eq!(first.sink(&cfg.services), u.choice.sink, "{activity:?}");
    }
    // Chaque sens a son modèle Gemini : celui que l'exécution prendra.
    let mut two_models = cfg.clone();
    two_models.gemini.model = "modele-entrant".into();
    two_models.gemini.outgoing_model = "modele-sortant".into();
    let two = usages::usages(&two_models, &Chains::from_config(&two_models));
    for (side, name, engine) in [
        (
            Side::Incoming,
            "Traduction entrante",
            cfg.incoming.flow.engine,
        ),
        (
            Side::Outgoing,
            "Traduction sortante",
            cfg.outgoing.flow.engine,
        ),
    ] {
        let label = &two.iter().find(|u| u.name == name).unwrap().choice.label;
        if engine == EngineKind::Gemini {
            assert_eq!(
                label,
                &format!("Gemini · {}", two_models.translate_model(side))
            );
        }
    }
    let set = |v: Vec<LocalPart>| v.into_iter().collect::<HashSet<_>>();
    assert_eq!(
        catalog_parts(cfg, Activity::Dictation),
        set(usages::dictation_parts(cfg, &Chains::from_config(cfg)))
    );
    assert_eq!(
        catalog_parts(cfg, Activity::Conversation),
        set(usages::subtitles_parts(&cfg.subtitles))
    );
    let listen = &current(cfg, Activity::Conversation)[0].pick;
    assert_eq!(listen.sink(&cfg.services), usage("Sous-titres").choice.sink);

    // Assistant.
    let steps = assistant(&from_config(cfg, Activity::Conversation));
    let [cards, ask, recap, triage] = steps.as_slice() else {
        panic!("{steps:?}")
    };
    if cfg.assistant.per_mode {
        assert_eq!(
            routes(cards, cfg),
            usage_routes(usage(usages::ASSISTANT_CARDS))
        );
        assert_eq!(routes(ask, cfg), usage_routes(usage(usages::ASSISTANT_ASK)));
    } else {
        assert_eq!(
            routes(cards, cfg),
            usage_routes(usage(usages::ASSISTANT_TEXT))
        );
        assert_eq!(routes(ask, cfg), routes(cards, cfg));
    }
    assert_eq!(routes(recap, cfg), usage_routes(usage(usages::RECAP)));
    let tri = usage(usages::ASSISTANT_TRIAGE);
    assert_eq!(routes(triage, cfg), usage_routes(tri));
    let langs = langs(cfg, Activity::Conversation);
    assert_eq!(
        step_parts(
            std::slice::from_ref(triage),
            Activity::Conversation,
            &langs,
            cfg
        ),
        usage_parts(tri)
    );
}

#[test]
fn parts_and_routes_agree_with_usages() {
    for cfg in configs() {
        agrees_with_usages(&cfg);
    }
}

/// Chaque champ que les chaînes possèdent, changé : `apply` doit tous
/// les réécrire.
pub(crate) fn scrubbed(cfg: &AppConfig) -> AppConfig {
    let mut x = cfg.clone();
    let flip = |o: &Option<String>| match o {
        Some(_) => None,
        None => Some("?".to_owned()),
    };
    let rotate = |e: EngineKind| match e {
        EngineKind::Gemini => EngineKind::Hibiki,
        EngineKind::Hibiki => EngineKind::Local,
        EngineKind::Local => EngineKind::Gemini,
    };
    x.incoming.flow.engine = rotate(x.incoming.flow.engine);
    x.outgoing.flow.engine = rotate(x.outgoing.flow.engine);
    x.incoming.local_voice = "?".into();
    x.incoming.local_asr = match x.incoming.local_asr {
        LocalAsr::Nemotron => LocalAsr::Cohere,
        LocalAsr::Cohere => LocalAsr::Nemotron,
    };
    x.incoming.local_reader = match x.incoming.local_reader {
        LocalVoice::Pocket => LocalVoice::Siwis,
        LocalVoice::Siwis => LocalVoice::Pocket,
    };
    let g = &mut x.gemini;
    for m in [
        &mut g.model,
        &mut g.outgoing_model,
        &mut g.subtitles_model,
        &mut g.transcribe_model,
        &mut g.text_model,
    ] {
        *m = "?".into();
    }
    g.tts_models = vec!["?".into(), "??".into(), "???".into()];
    let r = &mut x.reader;
    r.engine = match r.engine {
        ReaderEngine::Gemini => ReaderEngine::Local,
        ReaderEngine::Local => ReaderEngine::Gemini,
    };
    r.local_voice = match r.local_voice {
        LocalVoice::Pocket => LocalVoice::Siwis,
        LocalVoice::Siwis => LocalVoice::Pocket,
    };
    r.gemini_voice = "?".into();
    r.pocket_voice = "?".into();
    let d = &mut x.dictation;
    d.engine = match d.engine {
        DictationEngine::Gemini => DictationEngine::Cohere,
        DictationEngine::Cohere => DictationEngine::Nemotron,
        DictationEngine::Nemotron => DictationEngine::Gemini,
    };
    d.fallback = match d.fallback {
        Some(_) => None,
        None => Some(LocalAsr::Cohere),
    };
    d.correction = !d.correction;
    let s = &mut x.subtitles;
    s.engine = match s.engine {
        SubtitleEngine::Gemini => SubtitleEngine::Nemotron,
        SubtitleEngine::Nemotron => SubtitleEngine::Cohere,
        SubtitleEngine::Cohere => SubtitleEngine::Gemini,
    };
    s.fallback = !s.fallback;
    s.speakers = !s.speakers;
    s.speaker_engine = match s.speaker_engine {
        SpeakerEngine::Light => SpeakerEngine::Precise,
        SpeakerEngine::Precise => SpeakerEngine::Light,
    };
    s.translate = !s.translate;
    let a = &mut x.assistant;
    a.model = "?".into();
    a.service = flip(&a.service);
    a.backup_model = flip(&a.backup_model);
    a.backup_service = flip(&a.backup_service);
    a.per_mode = !a.per_mode;
    a.ask_model = "?".into();
    a.ask_service = flip(&a.ask_service);
    a.recap_model = "?".into();
    a.recap_service = flip(&a.recap_service);
    let t = &mut a.triage;
    t.enabled = !t.enabled;
    t.service = flip(&t.service);
    t.protocol = match t.protocol {
        TriageProtocol::SystemOne => TriageProtocol::Chat,
        _ => TriageProtocol::SystemOne,
    };
    t.base_url = "?".into();
    t.model = "?".into();
    t.threshold = t.threshold.wrapping_add(7);
    t.backup = match t.backup {
        Some(_) => None,
        None => Some(DecisionRef::default()),
    };
    x
}

/// Les champs que seules les activités sur leur chaîne possédaient,
/// repris de `from` : plus rien ne les projette.
pub(crate) fn with_chain_run_fields(mut x: AppConfig, from: &AppConfig) -> AppConfig {
    x.dictation.engine = from.dictation.engine;
    x.dictation.fallback = from.dictation.fallback;
    x.dictation.correction = from.dictation.correction;
    x.reader.engine = from.reader.engine;
    x.reader.local_voice = from.reader.local_voice;
    x.reader.gemini_voice = from.reader.gemini_voice.clone();
    x.reader.pocket_voice = from.reader.pocket_voice.clone();
    x.gemini.tts_models = from.gemini.tts_models.clone();
    x.gemini.text_model = from.gemini.text_model.clone();
    x
}

/// Configuration → chaînes → fichier → chaînes → configuration : rien ne
/// se perd, réglages en sommeil compris (la dictée et la lecture restent
/// dans leur chaîne).
fn round_trips(cfg: &AppConfig) {
    let chains = Chains::from_config(cfg);
    let text = toml::to_string(&chains).unwrap();
    let back: Chains = toml::from_str(&text).unwrap();
    assert_eq!(back, chains, "{text}");
    let mut rebuilt = scrubbed(cfg);
    assert_eq!(back.project(&mut rebuilt), []);
    assert_eq!(&with_chain_run_fields(rebuilt, cfg), cfg, "{text}");
}

#[test]
fn config_round_trips_through_the_chains() {
    for cfg in configs() {
        round_trips(&cfg);
    }
    round_trips(&AppConfig::default());
    // Champs laissés vides.
    let mut empty = AppConfig::default();
    let g = &mut empty.gemini;
    for m in [
        &mut g.model,
        &mut g.outgoing_model,
        &mut g.subtitles_model,
        &mut g.transcribe_model,
        &mut g.text_model,
    ] {
        m.clear();
    }
    g.tts_models.clear();
    empty.assistant.model.clear();
    empty.assistant.triage.model.clear();
    empty.assistant.triage.base_url.clear();
    for engine in [ReaderEngine::Gemini, ReaderEngine::Local] {
        empty.reader.engine = engine;
        round_trips(&empty);
    }
}

/// Essai sur une configuration réelle (copie), si on la donne :
/// `VOXBRIDGE_CATALOG_CONFIG=<chemin absolu> cargo test -p voxbridge-core
/// catalog`.
#[test]
fn real_config_if_given() {
    let Some(path) = std::env::var_os("VOXBRIDGE_CATALOG_CONFIG") else {
        return;
    };
    let text = std::fs::read_to_string(&path).unwrap();
    let mut cfg: AppConfig = toml::from_str(&text).unwrap();
    cfg.split_languages();
    agrees_with_usages(&cfg);
    round_trips(&cfg);
    eprintln!("{}", toml::to_string(&Chains::from_config(&cfg)).unwrap());
}

#[test]
fn unknown_engines_and_steps_are_kept_as_written() {
    let text = r#"
[[app-audio.steps]]
slot = "listen"
engine = "whisper-9"

[[app-audio.steps]]
slot = "voice"
engine = "pocket"

[[app-audio.steps.backups]]
engine = "future-voice"

[[app-audio.steps]]
slot = "lip-sync"
engine = "x"
"#;
    let chains: Chains = toml::from_str(text).unwrap();
    let c = &chains.app_audio;
    assert_eq!(
        c.step(Slot::Listen).unwrap().pick.engine,
        EngineId::Unknown("whisper-9".into())
    );
    assert_eq!(
        c.step(Slot::Voice).unwrap().backups[0].engine,
        EngineId::Unknown("future-voice".into())
    );
    assert_eq!(c.unread.len(), 1);
    // Les activités absentes du fichier gardent leurs défauts.
    assert_eq!(chains.reading, Chains::default().reading);
    let again = toml::to_string(&chains).unwrap();
    for kept in ["whisper-9", "future-voice", "lip-sync"] {
        assert!(again.contains(kept), "{kept} perdu : {again}");
    }
    assert_eq!(toml::from_str::<Chains>(&again).unwrap(), chains);
    let cfg = AppConfig::default();
    let a = Activity::AppAudio;
    let listen = &c.step(Slot::Listen).unwrap().pick;
    let state = World::ready().with(|ctx| check(a, Slot::Listen, listen, &langs(&cfg, a), ctx));
    assert_eq!(state, Availability::Unknown);
    // Jamais projeté : l'activité garde sa configuration.
    let mut x = cfg.clone();
    assert_eq!(
        apply(&mut x, a, c),
        Err(Unrepresentable::Engine(
            Slot::Listen,
            EngineId::Unknown("whisper-9".into())
        ))
    );
    assert_eq!(x, cfg);
}

fn picks(offers: &[Offer]) -> Vec<(String, Option<&str>, &Availability)> {
    offers
        .iter()
        .map(|o| {
            (
                o.pick.engine.to_string(),
                o.pick.model.as_deref(),
                &o.availability,
            )
        })
        .collect()
}

fn offer<'a>(offers: &'a [Offer], engine: &str) -> &'a Offer {
    offers
        .iter()
        .find(|o| o.pick.engine.to_string() == engine)
        .unwrap_or_else(|| panic!("{engine} absent de {:?}", picks(offers)))
}

fn find<'a>(offers: &'a [Offer], engine: &str) -> &'a Availability {
    &offer(offers, engine).availability
}

/// « Tout sur cet ordinateur » depuis la configuration de départ, puis
/// l'assistant éteint.
fn all_local(world: &World) -> (AppConfig, Chains, Vec<(Activity, NotLocal)>) {
    all_local_from(AppConfig::default(), world)
}

fn all_local_from(
    mut cfg: AppConfig,
    world: &World,
) -> (AppConfig, Chains, Vec<(Activity, NotLocal)>) {
    let mut chains = Chains::default();
    let mut stuck = Vec::new();
    let app = cfg.subtitles.app.is_some();
    for a in [
        Activity::AppAudio,
        Activity::Conversation,
        Activity::Dictation,
        Activity::Reading,
    ] {
        let chain = chain_of(&cfg, &chains, a);
        let langs = langs(&cfg, a);
        match world.with(|cx| keep_local(a, &chain, &langs, app, cx)) {
            Ok(chain) => set_chain(&mut cfg, &mut chains, a, chain).unwrap(),
            Err(why) => stuck.push((a, why)),
        }
    }
    cfg.assistant.solicited = false;
    cfg.assistant.auto = false;
    (cfg, chains, stuck)
}

/// Moteur qui sert à `slot`.
fn serving_engine(cfg: &AppConfig, chains: &Chains, a: Activity, slot: Slot) -> EngineId {
    chain_of(cfg, chains, a)
        .on(slot)
        .unwrap()
        .pick
        .engine
        .clone()
}

/// Des sous-titres déjà traduits le restent, sans rien en ligne ; sans
/// carte graphique assez grande, la traduction s'éteint.
#[test]
fn going_local_keeps_the_subtitles_translated() {
    let mut cfg = AppConfig::default();
    cfg.subtitles.translate = true;
    let (kept, chains, stuck) = all_local_from(cfg.clone(), &World::ready());
    assert_eq!(stuck, vec![]);
    assert!(kept.subtitles.translate);
    let online = usages::online(&kept, &chains, &[usages::SUBTITLES_TRANSLATED], |_| true);
    assert_eq!(online, usages::Online::default());
    let small = World {
        gpu: false,
        ..World::ready()
    };
    assert!(!all_local_from(cfg, &small).0.subtitles.translate);
}

/// Rien de ce qui passe sur cet ordinateur ne partira en ligne, même
/// une fois une clé ajoutée.
#[test]
fn going_local_sends_nothing_online_even_with_a_key() {
    let (cfg, chains, stuck) = all_local(&World::ready());
    assert_eq!(stuck, vec![]);
    for names in [
        &[usages::INCOMING][..],
        &[
            usages::SUBTITLES,
            usages::SUBTITLES_TRANSLATED,
            usages::SPEAKERS,
        ],
        &[
            usages::DICTATION,
            usages::DICTATION_FIX,
            usages::DICTATION_TRANSLATE,
        ],
        &[usages::READING],
    ] {
        let online = usages::online(&cfg, &chains, names, |_| true);
        assert_eq!(online, usages::Online::default(), "{names:?}");
    }
    for u in usages::usages(&cfg, &chains) {
        if u.name.starts_with("Assistant") {
            assert!(!u.active, "{}", u.name);
        }
    }
    // Seule exception : le résumé, fait sur demande, garde son modèle
    // de texte en ligne (aucun ne tourne ici).
    let recap = usages::online(&cfg, &chains, &[usages::RECAP], |_| true);
    assert_eq!(recap.main, vec!["Google".to_owned()]);
    // Aucun relais vers lui-même : celui de la dictée ne sert que
    // derrière Gemini.
    let dictation = usages::usages(&cfg, &chains)
        .into_iter()
        .find(|u| u.name == usages::DICTATION)
        .unwrap();
    assert!(dictation.backups.is_empty(), "{:?}", dictation.backups);
    // Le premier moteur local de chaque étape (le plus léger).
    assert_eq!(cfg.incoming.flow.engine, EngineKind::Local);
    assert_eq!(cfg.subtitles.engine, SubtitleEngine::Nemotron);
    let (d, r) = (Activity::Dictation, Activity::Reading);
    assert_eq!(
        serving_engine(&cfg, &chains, d, Slot::Listen),
        EngineId::Nemotron
    );
    assert_eq!(
        serving_engine(&cfg, &chains, r, Slot::Voice).place(),
        Place::Local
    );
    // Rien n'est allumé au passage.
    let start = AppConfig::default();
    assert_eq!(cfg.dictation.enabled, start.dictation.enabled);
    assert_eq!(cfg.incoming.flow.enabled, start.incoming.flow.enabled);
    // Déjà sur cette machine : rien ne change.
    let app = cfg.subtitles.app.is_some();
    for a in [
        Activity::AppAudio,
        Activity::Conversation,
        Activity::Dictation,
        Activity::Reading,
    ] {
        let chain = chain_of(&cfg, &chains, a);
        let again = World::ready()
            .with(|cx| keep_local(a, &chain, &langs(&cfg, a), app, cx))
            .unwrap();
        assert_eq!(again, chain, "{a:?}");
    }
}

/// Sans carte graphique assez grande, le son d'une appli reste en ligne
/// (Hy-MT3 ne tournerait pas) ; le reste passe quand même ici.
#[test]
fn going_local_without_a_card_keeps_the_app_online() {
    let world = World {
        gpu: false,
        ..World::ready()
    };
    let (cfg, chains, stuck) = all_local(&world);
    assert_eq!(
        stuck,
        vec![(
            Activity::AppAudio,
            NotLocal {
                slot: Slot::Translate,
                engine: Some(EngineId::HyMt3),
                local: Some(Availability::Gpu),
            }
        )]
    );
    assert_ne!(cfg.incoming.flow.engine, EngineKind::Local);
    let voice = serving_engine(&cfg, &chains, Activity::Reading, Slot::Voice);
    assert_eq!(voice.place(), Place::Local);
}

fn offers_for(cfg: &AppConfig, a: Activity, slot: Slot, world: &World) -> Vec<Offer> {
    let chain = from_config(cfg, a);
    let app = cfg.subtitles.app.is_some();
    world.with(|ctx| offers(a, slot, &chain, &langs(cfg, a), app, ctx))
}

/// Un modèle de service : connu par son identifiant ou un alias, refusé,
/// absent de la liste, ou d'un service retiré depuis.
#[test]
fn a_service_model_says_why_it_cannot_serve() {
    let mut mistral = service();
    mistral.models[0].aliases = vec!["mistral-small-latest".into()];
    mistral.models[1].refused = true;
    let world = World {
        services: vec![mistral],
        ..World::ready()
    };
    let state = |id: &str, model: &str, wanted| {
        world.with(|ctx| service_state(&id.to_owned(), Some(model), wanted, ctx))
    };
    let text = Capability::Text;
    assert_eq!(state("s1", "mistral-small", text), State::Ready);
    assert_eq!(state("s1", "mistral-small-latest", text), State::Ready);
    assert_eq!(state("s1", "dec", Capability::Decision), State::Refused);
    assert_eq!(state("s1", "retiré-de-la-liste", text), State::NotListed);
    assert_eq!(state("s2", "mistral-small", text), State::ServiceGone);
}

/// Rien à traduire : la traduction, allumée, n'a rien à faire.
#[test]
fn a_translation_into_the_language_spoken_is_idle() {
    let mut cfg = AppConfig::default();
    let (c, d) = (Activity::Conversation, Activity::Dictation);
    cfg.subtitles.translate_language = Lang::new("fr");
    for (heard, idles) in [("fr-CA", true), ("en-US", false), ("auto", false)] {
        cfg.subtitles.app_language = Lang::new(heard);
        assert_eq!(idle(&cfg, c, Slot::Translate), idles, "{heard}");
        // Gemini passe toujours par son modèle.
        assert!(!idle(&cfg, c, Slot::LiveTranslate) && !idle(&cfg, c, Slot::Listen));
    }
    for (said, idles) in [("en-GB", true), ("fr-FR", false), ("auto", false)] {
        cfg.dictation.language = Lang::new(said);
        assert_eq!(idle(&cfg, d, Slot::Translate), idles, "{said}");
        assert!(!idle(&cfg, d, Slot::Correct));
    }
    // La traduction à voix haute, elle, passe tout par son moteur.
    assert!(!idle(&cfg, Activity::AppAudio, Slot::Translate));
}

#[test]
fn dictation_translates_into_english_only_when_asked() {
    let mut cfg = AppConfig::default();
    cfg.dictation.enabled = true;
    let d = Activity::Dictation;
    let mut chains = Chains::default();
    let chain = chain_of(&cfg, &chains, d);
    // Au départ : aucune étape, la carte n'est pas demandée.
    assert_eq!(chain.step(Slot::Translate), None);
    assert_eq!(langs(&cfg, d).target, Some(Lang::new("en")));
    assert!(!usages::dictation_parts(&cfg, &chains).contains(&LocalPart::HyMt3));

    let (on, changes) = switch(d, &chain, Slot::Translate, true);
    assert_eq!(changes, vec![]);
    assert_eq!(
        on.on(Slot::Translate).map(|s| s.pick.clone()),
        Some(Pick::engine(EngineId::HyMt3))
    );
    *chains.get_mut(d) = on.clone();
    assert!(usages::dictation_parts(&cfg, &chains).contains(&LocalPart::HyMt3));
    // Une dictée qui traduit ici n'envoie pas la traduction en ligne.
    let sent = usages::online(&cfg, &chains, &[usages::DICTATION_TRANSLATE], |_| true);
    assert_eq!(sent, usages::Online::default());

    // Éteinte, l'étape reste en mémoire et ne sert plus.
    let (off, _) = switch(d, &on, Slot::Translate, false);
    *chains.get_mut(d) = off;
    let chain = chain_of(&cfg, &chains, d);
    assert!(chain.step(Slot::Translate).is_some() && chain.on(Slot::Translate).is_none());
    assert!(!usages::dictation_parts(&cfg, &chains).contains(&LocalPart::HyMt3));

    // Seul Hy-MT3 a été essayé.
    let ready: Vec<EngineId> = offers_for(&cfg, d, Slot::Translate, &World::ready())
        .into_iter()
        .filter(|o| o.availability == Availability::Ready)
        .map(|o| o.pick.engine)
        .collect();
    assert_eq!(ready, [EngineId::HyMt3]);
}

#[test]
fn app_audio_offers_only_what_was_measured() {
    let mut cfg = AppConfig::default();
    cfg.incoming.flow.engine = EngineKind::Local;
    // Cohere ne détecte pas la langue : donnée ici.
    cfg.incoming.flow.source_lang = Some(Lang::new("en"));
    let a = Activity::AppAudio;
    let w = World::ready();
    let listen = offers_for(&cfg, a, Slot::Listen, &w);
    assert_eq!(find(&listen, "nemotron"), &Availability::Ready);
    assert_eq!(find(&listen, "cohere"), &Availability::Untried);
    assert_eq!(find(&listen, "gemini:transcribe"), &Availability::Untried);
    let voice = offers_for(&cfg, a, Slot::Voice, &w);
    assert_eq!(find(&voice, "pocket"), &Availability::Ready);
    // siwis ne parle que français, et n'a jamais servi ici.
    assert_eq!(find(&voice, "siwis"), &Availability::Untried);
    let interpret = offers_for(&cfg, a, Slot::Interpret, &w);
    assert_eq!(find(&interpret, "hibiki"), &Availability::Reserved);
    let gemini = offer(&interpret, "gemini:translate");
    assert_eq!(gemini.availability, Availability::Model(State::ListUnknown));
    // Passer en interprète met la chaîne étage par étage en mémoire.
    assert_eq!(
        gemini.changes,
        [Slot::Listen, Slot::Translate, Slot::Voice]
            .map(|slot| Change::Switched { slot, on: false })
    );
}

#[test]
fn missing_models_card_and_languages() {
    let mut cfg = AppConfig::default();
    cfg.incoming.flow.engine = EngineKind::Local;
    cfg.incoming.flow.target_lang = Lang::new("nl");
    let a = Activity::AppAudio;
    let steps = current(&cfg, a);
    let states = |w: World| w.with(|ctx| check_chain(a, &steps, &langs(&cfg, a), ctx));
    assert_eq!(
        states(World {
            installed: false,
            ..World::ready()
        }),
        vec![
            Availability::Download(vec![LocalPart::Nemotron, LocalPart::Silero]),
            Availability::Download(vec![LocalPart::HyMt3]),
            Availability::Download(vec![LocalPart::PocketLanguage("nl")]),
        ]
    );
    assert_eq!(
        states(World {
            gpu: false,
            ..World::ready()
        })[1],
        Availability::Gpu
    );
    cfg.incoming.flow.target_lang = Lang::new("ja");
    let ja = World::ready().with(|ctx| check_chain(a, &steps, &langs(&cfg, a), ctx));
    // Hy-MT3 traduit vers le japonais, Pocket ne le parle pas.
    assert_eq!(ja[1], Availability::Ready);
    assert_eq!(ja[2], Availability::Language);
    // Cohere ne détecte pas la langue : il la lui faut.
    cfg.dictation.engine = DictationEngine::Cohere;
    cfg.dictation.language = Lang::new(Lang::AUTO);
    let d = Activity::Dictation;
    let dictation =
        World::ready().with(|ctx| check_chain(d, &current(&cfg, d), &langs(&cfg, d), ctx));
    assert_eq!(dictation[0], Availability::Language);
}

#[test]
fn subtitle_translation_follows_the_listening_engine() {
    let mut cfg = AppConfig::default();
    let s = &mut cfg.subtitles;
    s.app = Some("Firefox".into());
    s.translate = true;
    s.engine = SubtitleEngine::Nemotron;
    let a = Activity::Conversation;
    let w = World::ready();
    assert_eq!(current(&cfg, a)[1].slot, Slot::Translate);
    let translate = offers_for(&cfg, a, Slot::Translate, &w);
    assert_eq!(find(&translate, "hy-mt3"), &Availability::Ready);
    // Traduire le texte avec un modèle de texte : jamais essayé.
    assert_eq!(find(&translate, "gemini:text"), &Availability::Untried);
    // Live Translate demande l'écoute Gemini : elle la remplace, et le
    // dit ; le modèle retenu de la transcription revient.
    cfg.gemini.transcribe_model = "gemini-retenu".into();
    let live = offers_for(&cfg, a, Slot::LiveTranslate, &w);
    let o = offer(&live, "gemini:translate");
    assert!(o.availability.usable(), "{:?}", o.availability);
    assert_eq!(
        o.changes,
        vec![Change::Replaced {
            slot: Slot::Listen,
            from: Pick::engine(EngineId::Nemotron),
            to: Pick::gemini(GeminiFamily::Transcribe, "gemini-retenu"),
        }]
    );
    // Écoute Gemini : Hy-MT3 ramène une écoute locale.
    cfg.subtitles.engine = SubtitleEngine::Gemini;
    assert_eq!(current(&cfg, a)[1].slot, Slot::LiveTranslate);
    let translate = offers_for(&cfg, a, Slot::Translate, &w);
    let hy = offer(&translate, "hy-mt3");
    assert_eq!(hy.availability, Availability::Ready);
    assert!(matches!(
        hy.changes.as_slice(),
        [Change::Replaced { slot: Slot::Listen, to, .. }] if to.engine == EngineId::Nemotron
    ));
    let both = w.with(|ctx| check_chain(a, &current(&cfg, a), &langs(&cfg, a), ctx));
    assert!(both.iter().all(Availability::usable), "{both:?}");
}

#[test]
fn gemini_models_come_from_the_listing_and_the_choice_is_kept() {
    let mut cfg = AppConfig::default();
    cfg.gemini.transcribe_model = "gemini-old-transcribe".into();
    let listing = vec![
        GeminiModel {
            id: "gemini-9-transcribe-live".into(),
            family: GeminiFamily::Transcribe,
        },
        GeminiModel {
            id: "gemini-9-flash".into(),
            family: GeminiFamily::Text,
        },
    ];
    let world = World {
        listing: Some(listing),
        ..World::ready()
    };
    let a = Activity::Dictation;
    let list = offers_for(&cfg, a, Slot::Listen, &world);
    let gemini: Vec<_> = list
        .iter()
        .filter(|o| o.sink == Sink::Google)
        .map(|o| (o.pick.model.as_deref().unwrap(), &o.availability))
        .collect();
    assert_eq!(
        gemini,
        vec![
            (
                "gemini-old-transcribe",
                &Availability::Model(State::NotListed)
            ),
            ("gemini-9-transcribe-live", &Availability::Ready),
        ]
    );
    let no_key = World {
        key: false,
        ..World::ready()
    };
    let list = offers_for(&cfg, a, Slot::Listen, &no_key);
    assert_eq!(
        find(&list, "gemini:transcribe"),
        &Availability::Model(State::NoKey)
    );
}

#[test]
fn user_services_are_offered_where_their_capability_serves() {
    let world = World {
        services: vec![service()],
        ..World::ready()
    };
    let mut cfg = AppConfig {
        services: vec![service()],
        ..AppConfig::default()
    };
    cfg.dictation.correction = true;
    let correct = offers_for(&cfg, Activity::Dictation, Slot::Correct, &world);
    let mistral: Vec<_> = correct
        .iter()
        .filter(|o| o.pick.engine == EngineId::Service("s1".into()))
        .collect();
    assert_eq!(mistral.len(), 1, "seuls les modèles de texte reconnus");
    assert_eq!(mistral[0].pick.model.as_deref(), Some("mistral-small"));
    assert_eq!(mistral[0].sink, Sink::Remote("api.mistral.ai".into()));
    // La correction de la dictée par un service n'a jamais été essayée.
    assert_eq!(mistral[0].availability, Availability::Untried);
    let c = Activity::Conversation;
    let cards = offers_for(&cfg, c, Slot::Cards, &world);
    assert_eq!(find(&cards, "service:s1"), &Availability::Ready);
    let triage = offers_for(&cfg, c, Slot::Triage, &world);
    let dec = offer(&triage, "service:s1");
    assert_eq!(dec.pick.model.as_deref(), Some("dec"));
    assert_eq!(dec.availability, Availability::Ready);
    assert_eq!(find(&triage, "d3-mini"), &Availability::Ready);
    let no_card = World {
        gpu: false,
        ..World::ready()
    };
    let triage = offers_for(&cfg, c, Slot::Triage, &no_card);
    assert_eq!(find(&triage, "d3-mini"), &Availability::Gpu);
}

/// Un serveur déclaré sans clé sert sans ; déclaré avec une clé, il
/// attend la sienne. Sur cet ordinateur, rien ne lui part en ligne.
#[test]
fn a_keyless_server_serves_without_a_key() {
    let model = |id: &str, capability| ServiceModel {
        id: id.into(),
        capability,
        ..ServiceModel::default()
    };
    let at_home = |keyless| ServiceConfig {
        id: "l1".into(),
        name: "Serveur maison".into(),
        protocol: TriageProtocol::Chat,
        base_url: "http://127.0.0.1:8931/v1".into(),
        models: vec![
            model("texte", Capability::Text),
            model("ecoute", Capability::Transcription),
            ServiceModel {
                voices: vec!["alba".into()],
                ..model("voix", Capability::Speech)
            },
        ],
        keyless,
    };
    for keyless in [true, false] {
        let world = World {
            key: false,
            services: vec![at_home(keyless)],
            ..World::ready()
        };
        let cfg = AppConfig {
            services: vec![at_home(keyless)],
            ..AppConfig::default()
        };
        let expected = if keyless {
            Availability::Ready
        } else {
            Availability::Model(State::NoKey)
        };
        for (a, slot, m) in [
            (Activity::Dictation, Slot::Listen, "ecoute"),
            (Activity::Reading, Slot::Voice, "voix"),
            (Activity::Conversation, Slot::Cards, "texte"),
        ] {
            let offers = offers_for(&cfg, a, slot, &world);
            let o = offers
                .iter()
                .find(|o| o.pick.model.as_deref() == Some(m))
                .expect("offert");
            assert_eq!(o.availability, expected, "{m}, sans clé : {keyless}");
            assert_eq!(o.sink, Sink::Local, "{m}");
        }
    }
    // Un serveur System One n'a jamais besoin de clé.
    let decider = ServiceConfig {
        protocol: TriageProtocol::SystemOne,
        ..at_home(false)
    };
    assert!(!decider.needs_key() && !at_home(true).needs_key() && at_home(false).needs_key());
}

#[test]
fn services_listen_and_speak_where_measured() {
    let model = |id: &str, capability| ServiceModel {
        id: id.into(),
        capability,
        ..ServiceModel::default()
    };
    let gateway = ServiceConfig {
        id: "s2".into(),
        name: "Passerelle".into(),
        protocol: TriageProtocol::Chat,
        base_url: "https://passerelle.exemple/v1".into(),
        models: vec![
            model("texte", Capability::Text),
            model("ecoute", Capability::Transcription),
            ServiceModel {
                voices: vec!["ff_siwis".into()],
                ..model("voix", Capability::Speech)
            },
        ],
        keyless: false,
    };
    let decider = ServiceConfig {
        id: "s3".into(),
        name: "Décision".into(),
        protocol: TriageProtocol::SystemOne,
        base_url: "http://127.0.0.1:8899/v1".into(),
        models: Vec::new(),
        keyless: false,
    };
    let services = vec![gateway, decider];
    let world = World {
        services: services.clone(),
        ..World::ready()
    };
    let cfg = AppConfig {
        services,
        ..AppConfig::default()
    };
    let of = |offers: &[Offer]| -> Vec<(Option<String>, Availability)> {
        offers
            .iter()
            .filter(|o| o.pick.engine == EngineId::Service("s2".into()))
            .map(|o| (o.pick.model.clone(), o.availability.clone()))
            .collect()
    };
    let listen = offers_for(&cfg, Activity::Dictation, Slot::Listen, &world);
    assert_eq!(of(&listen), [(Some("ecoute".into()), Availability::Ready)]);
    let voice = offers_for(&cfg, Activity::Reading, Slot::Voice, &world);
    assert_eq!(of(&voice), [(Some("voix".into()), Availability::Ready)]);
    // Les sous-titres n'écoutent pas encore par un service.
    let captions = offers_for(&cfg, Activity::Conversation, Slot::Listen, &world);
    assert_eq!(
        of(&captions),
        [(Some("ecoute".into()), Availability::Untried)]
    );
    // Un modèle qui fait autre chose, un serveur System One hors du tri.
    let state = |a, slot, pick: Pick| world.with(|ctx| check(a, slot, &pick, &langs(&cfg, a), ctx));
    let wrong = Availability::Model(State::WrongKind);
    let s2 = |m: &str| Pick::new(EngineId::Service("s2".into()), Some(m.into()));
    assert_eq!(state(Activity::Dictation, Slot::Listen, s2("voix")), wrong);
    assert_eq!(state(Activity::Reading, Slot::Voice, s2("texte")), wrong);
    assert_eq!(
        state(Activity::Conversation, Slot::Cards, s2("ecoute")),
        wrong
    );
    let s3 = Pick::new(EngineId::Service("s3".into()), Some("d3-mini".into()));
    assert_eq!(
        state(Activity::Conversation, Slot::Cards, s3.clone()),
        wrong
    );
    assert_eq!(
        state(Activity::Conversation, Slot::Triage, s3),
        Availability::Model(State::Unchecked)
    );
}

#[test]
fn capabilities_tell_what_they_serve() {
    use Capability as C;
    assert_eq!(C::Speech.serves(C::Speech), Some(true));
    assert_eq!(C::Text.serves(C::Transcription), Some(false));
    assert_eq!(C::Transcription.serves(C::Text), Some(false));
    // Décision et texte : l'essai ne les sépare pas toujours.
    assert_eq!(C::Decision.serves(C::Text), None);
    assert_eq!(C::Unknown.serves(C::Speech), None);
}

#[test]
fn hibiki_serves_my_voice_only() {
    let mut cfg = AppConfig::default();
    cfg.outgoing.flow.engine = EngineKind::Hibiki;
    cfg.outgoing.flow.source_lang = Some(Lang::new("fr"));
    cfg.incoming.flow.engine = EngineKind::Hibiki;
    let state =
        |a| World::ready().with(|ctx| check_chain(a, &current(&cfg, a), &langs(&cfg, a), ctx));
    assert_eq!(state(Activity::MyVoice), vec![Availability::Ready]);
    assert_eq!(state(Activity::AppAudio), vec![Availability::Reserved]);
}

#[test]
fn switching_modes_keeps_both_sides_in_memory() {
    let cfg = AppConfig::default();
    let a = Activity::AppAudio;
    let chain = from_config(&cfg, a);
    // Étage par étage : la chaîne locale gardée revient, l'interprète
    // Gemini se met en mémoire avec son modèle.
    let (local, changes) = switch(a, &chain, Slot::Interpret, false);
    assert_eq!(
        changes,
        [Slot::Listen, Slot::Translate, Slot::Voice]
            .map(|slot| Change::Switched { slot, on: true })
    );
    let mut x = cfg.clone();
    apply(&mut x, a, &local).unwrap();
    assert_eq!(x.incoming.flow.engine, EngineKind::Local);
    assert_eq!(x.gemini.model, cfg.gemini.model);
    let (back, _) = switch(a, &local, Slot::Interpret, true);
    assert_eq!(back, chain);
    // Ma voix n'a pas de chaîne locale gardée : ajoutée par défaut, et dite.
    let m = Activity::MyVoice;
    let (steps, changes) = switch(m, &from_config(&cfg, m), Slot::Listen, true);
    assert!(changes.contains(&Change::Added {
        slot: Slot::Translate,
        pick: Pick::engine(EngineId::HyMt3)
    }));
    assert!(changes.contains(&Change::Switched {
        slot: Slot::Interpret,
        on: false
    }));
    let state = World::ready().with(|ctx| {
        check_chain(
            m,
            &active(m, &steps, &langs(&cfg, m), false),
            &langs(&cfg, m),
            ctx,
        )
    });
    assert!(state.contains(&Availability::Untried), "{state:?}");
}

#[test]
fn a_model_left_behind_comes_back() {
    let mut cfg = AppConfig::default();
    cfg.gemini.outgoing_model = "gemini-mine".into();
    let m = Activity::MyVoice;
    let chain = from_config(&cfg, m);
    let (hibiki, _) = choose(m, &chain, Slot::Interpret, Pick::engine(EngineId::Hibiki));
    let step = hibiki.step(Slot::Interpret).unwrap();
    assert_eq!(
        step.remembered
            .get(&EngineId::Gemini(GeminiFamily::Translate))
            .map(String::as_str),
        Some("gemini-mine")
    );
    let (gemini, _) = choose(
        m,
        &hibiki,
        Slot::Interpret,
        Pick::engine(EngineId::Gemini(GeminiFamily::Translate)),
    );
    assert_eq!(gemini, chain);
}

#[test]
fn reading_voices_form_a_list() {
    let cfg = AppConfig::default();
    let r = Activity::Reading;
    let chain = from_config(&cfg, r);
    let tts: Vec<Pick> = cfg
        .gemini
        .tts_models
        .iter()
        .map(|m| Pick::gemini(GeminiFamily::Speech, m))
        .collect();
    let pocket = Pick::engine(EngineId::Pocket);
    let voice = |c: &Chain| {
        let s = c.step(Slot::Voice).unwrap();
        (s.pick.clone(), s.backups.clone())
    };
    // La voix locale en tête : les modèles Gemini dorment derrière.
    let (local, _) = choose(r, &chain, Slot::Voice, pocket.clone());
    assert_eq!(voice(&local), (pocket.clone(), tts.clone()));
    // Un modèle Gemini : les autres puis la voix locale le relaient.
    let (second, _) = choose(r, &local, Slot::Voice, tts[1].clone());
    assert_eq!(
        voice(&second),
        (tts[1].clone(), vec![tts[0].clone(), pocket.clone()])
    );
    // Un service : la voix qu'il remplace le relaie (une seule, comme la
    // page le montre), puis la voix locale, en dernier.
    let service = Pick::new(EngineId::Service("s1".into()), Some("voix".into()));
    let (third, _) = choose(r, &second, Slot::Voice, service.clone());
    assert_eq!(
        voice(&third),
        (service.clone(), vec![tts[1].clone(), pocket.clone()])
    );
    // Revenir à Gemini : le service devient le relais.
    let (fourth, _) = choose(r, &third, Slot::Voice, tts[0].clone());
    assert_eq!(voice(&fourth), (tts[0].clone(), vec![service, pocket]));
}

#[test]
fn voices_belong_to_an_engine_or_to_a_service_model() {
    let mut step = Step::new(Slot::Voice, Pick::engine(EngineId::Pocket));
    let gemini = |m: &str| Pick::gemini(GeminiFamily::Speech, m);
    let service = |m: &str| Pick::new(EngineId::Service("s1".into()), Some(m.into()));
    step.set_voice(&gemini("flash"), "Kore");
    step.set_voice(&service("kokoro"), "ff_siwis");
    step.set_voice(&service("hexgrad/kokoro-82m"), "af_bella");
    // Une voix Gemini vaut pour tous ses modèles, pas celle d'un service.
    assert_eq!(step.voice(&gemini("pro")), Some("Kore"));
    assert_eq!(step.voice(&service("kokoro")), Some("ff_siwis"));
    assert_eq!(step.voice(&service("eleven")), None);
    // Relue telle quelle, « / » d'un modèle compris.
    let text = toml::to_string(&step).unwrap();
    assert!(
        text.contains("\"service:s1/hexgrad/kokoro-82m\" = \"af_bella\""),
        "{text}"
    );
    assert_eq!(toml::from_str::<Step>(&text).unwrap(), step);
}

/// La voix d'un modèle de service : la choisie s'il la liste ou ne liste
/// rien, sinon sa première ; Gemini et Pocket ont celle de départ.
#[test]
fn a_service_voice_is_one_the_model_lists() {
    let listing = |voices: &[&str]| ServiceConfig {
        id: "s1".into(),
        models: vec![ServiceModel {
            id: "tts".into(),
            aliases: vec!["tts-latest".into()],
            capability: Capability::Speech,
            voices: voices.iter().map(|v| (*v).to_owned()).collect(),
            ..ServiceModel::default()
        }],
        ..ServiceConfig::default()
    };
    let tts = Pick::new(EngineId::Service("s1".into()), Some("tts".into()));
    let mut step = Step::new(Slot::Voice, tts.clone());
    let voice = |step: &Step, services: &[ServiceConfig]| step.voice_or_default(&tts, services);
    assert_eq!(
        voice(&step, &[listing(&["alloy", "nova"])]).as_deref(),
        Some("alloy")
    );
    assert_eq!(voice(&step, &[listing(&[])]), None);
    assert!(step.needs_voice(&tts, &[listing(&[])]));
    assert!(!step.needs_voice(&tts, &[listing(&["alloy"])]));
    assert!(!step.needs_voice(&Pick::engine(EngineId::Pocket), &[]));
    step.set_voice(&tts, "nova");
    assert!(!step.needs_voice(&tts, &[listing(&[])]));
    assert_eq!(
        voice(&step, &[listing(&["alloy", "nova"])]).as_deref(),
        Some("nova")
    );
    assert_eq!(voice(&step, &[listing(&[])]).as_deref(), Some("nova"));
    step.set_voice(&tts, " ");
    assert_eq!(voice(&step, &[listing(&[])]), None);
    step.set_voice(&tts, "nova");
    // Plus dans la liste : la première.
    assert_eq!(voice(&step, &[listing(&["echo"])]).as_deref(), Some("echo"));
    // Modèle désigné par un autre nom.
    let alias = Pick::new(EngineId::Service("s1".into()), Some("tts-latest".into()));
    assert!(service_model(&alias, &[listing(&[])]).is_some());
    assert_eq!(
        step.voice_or_default(&Pick::engine(EngineId::Pocket), &[])
            .as_deref(),
        Some(POCKET_DEFAULT_VOICE)
    );
}

/// Tout choix mesuré (ni « non essayé », ni langue, ni réservé) se
/// projette dans la configuration actuelle, que l'exécution lit encore.
#[test]
fn every_measured_choice_projects_into_the_current_config() {
    let world = World {
        services: vec![service()],
        ..World::ready()
    };
    let mut checked = 0;
    for cfg in configs().into_iter().step_by(37) {
        for a in Activity::ALL.into_iter().filter(|a| !a.runs_on_chain()) {
            let chain = from_config(&cfg, a);
            for &slot in a.slots() {
                for o in offers_for(&cfg, a, slot, &world) {
                    if matches!(
                        o.availability,
                        Availability::Untried
                            | Availability::Language
                            | Availability::Reserved
                            | Availability::Unknown
                    ) {
                        continue;
                    }
                    let (after, _) = choose(a, &chain, slot, o.pick.clone());
                    let mut x = cfg.clone();
                    assert_eq!(
                        apply(&mut x, a, &after),
                        Ok(()),
                        "{a:?} {slot:?} {} {:?}",
                        o.pick.engine,
                        o.pick.model
                    );
                    checked += 1;
                }
            }
        }
    }
    assert!(checked > 500, "{checked}");
}

#[test]
fn dictation_and_subtitles_each_keep_their_transcription_model() {
    let mut cfg = AppConfig::default();
    cfg.dictation.engine = DictationEngine::Gemini;
    cfg.subtitles.engine = SubtitleEngine::Gemini;
    let d = Activity::Dictation;
    let mut chains = Chains::from_config(&cfg);
    let pick = Pick::gemini(GeminiFamily::Transcribe, "gemini-autre");
    *chains.get_mut(d) = choose(d, chains.get(d), Slot::Listen, pick.clone()).0;
    // La projection n'écrit que celui des sous-titres.
    let mut x = cfg.clone();
    assert_eq!(chains.project(&mut x), []);
    assert_eq!(x, cfg);
    // Un autre modèle pour les sous-titres : la dictée garde le sien.
    let mut now = x.clone();
    now.gemini.transcribe_model = "gemini-sous-titres".into();
    let next = chains.refresh(&x, &now);
    assert_eq!(next.get(d).step(Slot::Listen).unwrap().pick, pick);
    assert_eq!(chain_of(&now, &next, d), *next.get(d));
    let c = Activity::Conversation;
    let listen = chain_of(&now, &next, c)
        .step(Slot::Listen)
        .unwrap()
        .pick
        .clone();
    assert_eq!(
        listen,
        Pick::gemini(GeminiFamily::Transcribe, "gemini-sous-titres")
    );
    // Derrière un moteur local, celui retenu en sommeil s'écrit.
    cfg.subtitles.engine = SubtitleEngine::Nemotron;
    let mut x = scrubbed(&cfg);
    assert_eq!(apply(&mut x, c, &from_config(&cfg, c)), Ok(()));
    assert_eq!(x.gemini.transcribe_model, cfg.gemini.transcribe_model);
}

/// Une étape qui sert : emplacement, choix, relais effectifs et voix.
type Serving = (Slot, Pick, Vec<Pick>, BTreeMap<VoiceKey, String>);

/// Ce qui sert d'une chaîne (les modèles retenus en sommeil ne comptent
/// pas).
fn what_serves(a: Activity, c: &Chain, cfg: &AppConfig) -> Vec<Serving> {
    let mut steps = active(a, c, &langs(cfg, a), cfg.subtitles.app.is_some());
    if a == Activity::Conversation {
        steps.extend(assistant(c).into_iter().filter(|s| s.on));
    }
    steps
        .into_iter()
        .map(|s| (s.slot, s.pick, s.backups, s.voices))
        .collect()
}

/// Le sens inverse : toute chaîne obtenue par un choix ou une bascule,
/// une fois projetée, se relit et fait exactement ce qu'elle disait.
/// Les bascules permises se projettent toujours.
#[test]
fn projected_chains_do_what_they_say() {
    let world = World {
        services: vec![service()],
        ..World::ready()
    };
    let mut grid: Vec<AppConfig> = configs().into_iter().step_by(23).collect();
    grid.push(AppConfig::default());
    let (mut compared, mut refused) = (0, 0);
    for cfg in &grid {
        for a in Activity::ALL.into_iter().filter(|a| !a.runs_on_chain()) {
            let chain = from_config(cfg, a);
            for &slot in a.slots() {
                let mut results: Vec<(Chain, bool)> = offers_for(cfg, a, slot, &world)
                    .into_iter()
                    .map(|o| (choose(a, &chain, slot, o.pick).0, false))
                    .collect();
                for on in [true, false] {
                    let must = on || a.can_turn_off(slot);
                    results.push((switch(a, &chain, slot, on).0, must));
                }
                for (after, must) in results {
                    let mut x = cfg.clone();
                    match apply(&mut x, a, &after) {
                        Ok(()) => {
                            assert_eq!(
                                what_serves(a, &after, &x),
                                what_serves(a, &from_config(&x, a), &x),
                                "{a:?} {slot:?}"
                            );
                            compared += 1;
                        }
                        Err(e) => {
                            assert!(!must, "{a:?} {slot:?} : {e:?}");
                            assert_eq!(&x, cfg);
                            refused += 1;
                        }
                    }
                }
            }
        }
    }
    assert!(compared > 2000 && refused > 100, "{compared} {refused}");
}

#[test]
fn steps_that_must_serve_cannot_be_turned_off() {
    let cfg = AppConfig::default();
    for (a, slot) in [
        (Activity::Conversation, Slot::Listen),
        (Activity::Conversation, Slot::Cards),
        (Activity::Dictation, Slot::Listen),
        (Activity::Reading, Slot::Voice),
    ] {
        let chain = from_config(&cfg, a);
        assert_eq!(switch(a, &chain, slot, false), (chain.clone(), Vec::new()));
        // Écrite éteinte à la main : jamais projetée, ou elle sert quand
        // même (activité sur sa chaîne).
        let mut off = chain.clone();
        off.step_mut(slot).unwrap().on = false;
        if a.runs_on_chain() {
            let mut chains = Chains::default();
            *chains.get_mut(a) = off;
            assert_eq!(chain_of(&cfg, &chains, a), chain);
            continue;
        }
        let mut x = cfg.clone();
        assert_eq!(apply(&mut x, a, &off), Err(Unrepresentable::Missing(slot)));
        assert_eq!(x, cfg);
    }
    // Interprète et chaîne étage par étage en même temps.
    let a = Activity::AppAudio;
    let mut both = from_config(&cfg, a);
    both.step_mut(Slot::Translate).unwrap().on = true;
    assert_eq!(
        apply(&mut cfg.clone(), a, &both),
        Err(Unrepresentable::WithInterpreter(Slot::Translate))
    );
    // Un tri absent du fichier ne sert pas.
    let c = Activity::Conversation;
    let mut x = cfg.clone();
    x.assistant.triage.enabled = true;
    let mut chain = from_config(&x, c);
    chain.steps.retain(|s| s.slot != Slot::Triage);
    assert_eq!(apply(&mut x, c, &chain), Ok(()));
    assert!(!x.assistant.triage.enabled);
    // Un résumé éteint suit « à dire » : projeté sans modèle à lui.
    let mut x = cfg.clone();
    x.assistant.recap_model = "gemini-recap".into();
    let (chain, _) = switch(c, &from_config(&x, c), Slot::Recap, false);
    assert_eq!(apply(&mut x, c, &chain), Ok(()));
    assert_eq!(
        (x.assistant.recap_model.as_str(), &x.assistant.recap_service),
        ("", &None)
    );
}

/// Les réglages de l'assistant de la page Conversation survivent à la
/// relecture : « Comme les fiches », le résumé « comme À dire », les deux
/// seuils ; un autre modèle de tri repart du seuil de départ, et son
/// secours, s'il devient le choix, n'en est plus un.
#[test]
fn assistant_settings_are_written_and_read_back() {
    let c = Activity::Conversation;
    let mut cfg = AppConfig {
        services: vec![service()],
        ..AppConfig::default()
    };
    let reread = |cfg: &mut AppConfig| {
        let chain = from_config(cfg, c);
        apply(cfg, c, &chain).unwrap();
    };
    let start = TriageConfig::local().threshold;
    // « Comme les fiches » : à dire suit les fiches.
    cfg.assistant.per_mode = true;
    cfg.assistant.ask_model = "gemini-x".into();
    let chain = from_config(&cfg, c);
    let (next, _) = choose(
        c,
        &chain,
        Slot::Ask,
        Pick::new(EngineId::Service("s1".into()), Some("mistral-small".into())),
    );
    apply(&mut cfg, c, &next).unwrap();
    assert!(
        cfg.assistant.per_mode,
        "un modèle choisi pour « À dire » le sépare"
    );
    cfg.assistant.per_mode = false;
    reread(&mut cfg);
    assert!(!cfg.assistant.per_mode);
    // Résumé « comme À dire » : vidé, il le reste.
    cfg.assistant.recap_model = "mistral-small".into();
    cfg.assistant.recap_service = Some("s1".into());
    reread(&mut cfg);
    assert_eq!(cfg.assistant.recap_service.as_deref(), Some("s1"));
    cfg.assistant.recap_model.clear();
    cfg.assistant.recap_service = None;
    reread(&mut cfg);
    assert_eq!(
        (
            cfg.assistant.recap_model.as_str(),
            &cfg.assistant.recap_service
        ),
        ("", &None)
    );
    // Tri sur d3-mini, secours sur le service : chacun son seuil.
    cfg.assistant.auto = true;
    cfg.assistant.triage = TriageConfig::local();
    cfg.assistant.triage.enabled = true;
    let mut chain = from_config(&cfg, c);
    chain.step_mut(Slot::Triage).unwrap().backups = vec![Pick::new(
        EngineId::Service("s1".into()),
        Some("dec".into()),
    )];
    apply(&mut cfg, c, &chain).unwrap();
    let backup = cfg.assistant.triage.backup.clone().unwrap();
    assert_eq!((backup.model.as_str(), backup.threshold), ("dec", start));
    cfg.assistant.triage.threshold = 47;
    cfg.assistant.triage.backup.as_mut().unwrap().threshold = 21;
    for _ in 0..2 {
        reread(&mut cfg);
        let t = &cfg.assistant.triage;
        assert_eq!(
            (t.threshold, t.backup.as_ref().map(|b| b.threshold)),
            (47, Some(21))
        );
    }
    // Le secours pris comme choix : seuil de départ, plus de secours.
    let chain = from_config(&cfg, c);
    let (next, _) = choose(
        c,
        &chain,
        Slot::Triage,
        Pick::new(EngineId::Service("s1".into()), Some("dec".into())),
    );
    apply(&mut cfg, c, &next).unwrap();
    let t = &cfg.assistant.triage;
    assert_eq!(
        (t.service.as_deref(), t.model.as_str(), t.threshold),
        (Some("s1"), "dec", start)
    );
    assert_eq!(t.backup, None);
    // Le même choix redonné garde son seuil réglé.
    cfg.assistant.triage.threshold = 33;
    let chain = from_config(&cfg, c);
    let same = chain.step(Slot::Triage).unwrap().pick.clone();
    let (next, _) = choose(c, &chain, Slot::Triage, same);
    apply(&mut cfg, c, &next).unwrap();
    assert_eq!(cfg.assistant.triage.threshold, 33);
}

/// Le relais de la dictée pris pour écouter n'est plus son propre relais ; celui
/// qui dort derrière un moteur local reste pour le retour en ligne.
#[test]
fn a_dictation_relay_that_becomes_the_choice_is_no_longer_a_relay() {
    let (d, slot) = (Activity::Dictation, Slot::Listen);
    let gemini = Pick::gemini(GeminiFamily::Transcribe, "gemini-9-flash");
    let service = Pick::new(EngineId::Service("s1".into()), Some("ecoute".into()));
    let cohere = Pick::engine(EngineId::Cohere);
    let relays = |chain: &Chain| chain.step(slot).unwrap().backups.clone();
    let with = |relay: &Pick| {
        let mut chain = choose(
            d,
            &from_config(&AppConfig::default(), d),
            slot,
            gemini.clone(),
        )
        .0;
        chain.step_mut(slot).unwrap().backups = vec![relay.clone()];
        chain
    };
    assert_eq!(relays(&choose(d, &with(&service), slot, service).0), []);
    let local = choose(d, &with(&cohere), slot, cohere.clone()).0;
    assert_eq!(relays(&choose(d, &local, slot, gemini.clone()).0), [cohere]);
}

#[test]
fn hibiki_needs_the_graphics_card() {
    // Hibiki n'entend que le français.
    let mut cfg = AppConfig::default();
    cfg.outgoing.flow.source_lang = Some(Lang::new("fr"));
    let a = Activity::MyVoice;
    let small = World {
        gpu: false,
        ..World::ready()
    };
    let check_on = |world: &World| {
        world.with(|ctx| {
            check(
                a,
                Slot::Interpret,
                &Pick::engine(EngineId::Hibiki),
                &langs(&cfg, a),
                ctx,
            )
        })
    };
    assert_eq!(check_on(&World::ready()), Availability::Ready);
    assert_eq!(check_on(&small), Availability::Gpu);
}
