//! D'une configuration aux chaînes, et retour : ce que `config.toml` sait
//! dire d'une chaîne.

use super::engine::{EngineId, GeminiFamily};
use super::{Activity, Chain, Chains, Pick, Slot, Step, Unrepresentable};
use crate::config::{
    AppConfig, DecisionEndpoint, DecisionRef, DictationEngine, EngineKind, LocalAsr, LocalVoice,
    ReaderEngine, Side, SpeakerEngine, SubtitleEngine, TriageConfig, TriageProtocol,
};
use crate::local_decision::managed_port;

fn text_engine(service: Option<&String>) -> EngineId {
    service.map_or(EngineId::Gemini(GeminiFamily::Text), |s| {
        EngineId::Service(s.clone())
    })
}

fn text_pick(service: Option<&String>, model: &str) -> Pick {
    Pick::new(text_engine(service), Some(model.to_owned()))
}

/// Modèle de décision : un service, d3-mini lancé par voxbridge, ou un
/// serveur à une adresse (`protocol` : aucun pour un secours, toujours
/// System One).
fn decision_pick(
    service: Option<&String>,
    protocol: Option<TriageProtocol>,
    base_url: &str,
    model: &str,
    threshold: u8,
) -> Pick {
    let managed = || {
        managed_port(&DecisionEndpoint {
            protocol: protocol.unwrap_or_default(),
            base_url: base_url.to_owned(),
            model: model.to_owned(),
            threshold,
            service: None,
            keyless: false,
        })
        .is_some()
    };
    let engine = match service {
        Some(id) => EngineId::Service(id.clone()),
        None if managed() => EngineId::D3Mini,
        None => EngineId::Server,
    };
    Pick {
        engine,
        model: Some(model.to_owned()),
        address: Some(base_url.to_owned()),
        protocol,
        threshold: Some(threshold),
    }
}

pub(super) fn d3_mini_pick() -> Pick {
    let t = TriageConfig::local();
    decision_pick(None, Some(t.protocol), &t.base_url, &t.model, t.threshold)
}

fn flow_chain(cfg: &AppConfig, side: Side) -> Chain {
    let f = cfg.flow(side);
    let model = cfg.translate_model(side);
    let mut chain = Chain::default();
    let interpret = if f.engine == EngineKind::Hibiki {
        let mut step = Step::new(Slot::Interpret, Pick::engine(EngineId::Hibiki));
        step.remembered
            .insert(EngineId::Gemini(GeminiFamily::Translate), model.to_owned());
        step
    } else {
        Step::new(
            Slot::Interpret,
            Pick::gemini(GeminiFamily::Translate, model),
        )
    };
    let local = f.engine == EngineKind::Local;
    chain.steps.push(Step {
        on: !local,
        ..interpret
    });
    // La chaîne locale d'une appli existe déjà (gardée même en interprète) ;
    // celle de ma voix, seulement si elle est choisie.
    if local || side == Side::Incoming {
        // Ma voix en local n'a jamais été essayée : la chaîne de l'appli.
        let incoming = &cfg.incoming;
        let (listen, voice) = match side {
            Side::Incoming => (
                EngineId::from(incoming.local_asr),
                EngineId::from(incoming.local_reader),
            ),
            Side::Outgoing => (EngineId::Nemotron, EngineId::Pocket),
        };
        let parts = [
            (Slot::Listen, listen),
            (Slot::Translate, EngineId::HyMt3),
            (Slot::Voice, voice),
        ];
        for (slot, engine) in parts {
            let mut step = Step::new(slot, Pick::engine(engine));
            step.on = local;
            if slot == Slot::Voice && side == Side::Incoming {
                step.set_voice(&Pick::engine(EngineId::Pocket), &cfg.incoming.local_voice);
            }
            chain.steps.push(step);
        }
    }
    chain
}

/// Écoute de la dictée ou des sous-titres : le modèle Gemini reste retenu
/// derrière un moteur local.
fn listen_step(pick: Pick, transcribe_model: &str) -> Step {
    let mut step = Step::new(Slot::Listen, pick);
    let gemini = EngineId::Gemini(GeminiFamily::Transcribe);
    if step.pick.engine != gemini {
        step.remembered.insert(gemini, transcribe_model.to_owned());
    }
    step
}

/// Chaîne d'une activité : celle enregistrée si elle tourne sur la sienne,
/// sinon celle que dit la configuration.
pub fn chain_of(cfg: &AppConfig, chains: &Chains, activity: Activity) -> Chain {
    if !activity.runs_on_chain() {
        return from_config(cfg, activity);
    }
    let mut chain = chains.get(activity).clone();
    // Écrite éteinte à la main, une étape qui sert toujours (l'écoute de la
    // dictée, la voix de la lecture) sert quand même.
    for step in &mut chain.steps {
        step.on |= !activity.can_turn_off(step.slot);
    }
    chain
}

/// Donne sa chaîne à une activité : gardée telle quelle si elle tourne sur
/// la sienne, sinon projetée dans `cfg` (rien n'est écrit si l'ancienne
/// configuration ne sait pas la dire).
pub fn set_chain(
    cfg: &mut AppConfig,
    chains: &mut Chains,
    activity: Activity,
    chain: Chain,
) -> Result<(), Unrepresentable> {
    if activity.runs_on_chain() {
        *chains.get_mut(activity) = chain;
        Ok(())
    } else {
        apply(cfg, activity, &chain)
    }
}

/// Chaîne d'une activité d'après la configuration, réglages en sommeil
/// compris (modèle Gemini derrière un moteur local, relais d'un moteur
/// local, moteur d'une case décochée…). Pour une activité qui tourne sur sa
/// chaîne, seulement la reprise d'un `config.toml` et les réglages par
/// défaut.
pub fn from_config(cfg: &AppConfig, activity: Activity) -> Chain {
    let g = &cfg.gemini;
    match activity {
        Activity::MyVoice => flow_chain(cfg, Side::Outgoing),
        Activity::AppAudio => flow_chain(cfg, Side::Incoming),
        Activity::Conversation => {
            let s = &cfg.subtitles;
            let a = &cfg.assistant;
            let t = &a.triage;
            let listen = match s.engine {
                SubtitleEngine::Gemini => {
                    Pick::gemini(GeminiFamily::Transcribe, &g.transcribe_model)
                }
                SubtitleEngine::Nemotron => Pick::engine(EngineId::Nemotron),
                SubtitleEngine::Cohere => Pick::engine(EngineId::Cohere),
            };
            // Cohere s'il connaît la langue (bien moins d'erreurs), sinon
            // Nemotron.
            let relays = if s.fallback {
                vec![
                    Pick::engine(EngineId::Cohere),
                    Pick::engine(EngineId::Nemotron),
                ]
            } else {
                Vec::new()
            };
            let live = Step::new(
                Slot::LiveTranslate,
                Pick::gemini(GeminiFamily::Translate, &g.subtitles_model),
            )
            .with_backups(if s.fallback {
                vec![Pick::engine(EngineId::HyMt3)]
            } else {
                Vec::new()
            });
            let speakers = Pick::engine(match s.speaker_engine {
                SpeakerEngine::Light => EngineId::TitaNet,
                SpeakerEngine::Precise => EngineId::Diarizer,
            });
            let backup = (a.backup_model.is_some() || a.backup_service.is_some()).then(|| {
                Pick::new(
                    text_engine(a.backup_service.as_ref()),
                    a.backup_model.clone(),
                )
            });
            let mut steps = vec![
                listen_step(listen, &g.transcribe_model).with_backups(relays),
                Step {
                    on: s.translate,
                    ..live
                },
                Step {
                    on: s.translate,
                    ..Step::new(Slot::Translate, Pick::engine(EngineId::HyMt3))
                },
                Step {
                    on: s.speakers,
                    ..Step::new(Slot::Speakers, speakers)
                },
                Step::new(Slot::Cards, text_pick(a.service.as_ref(), &a.model))
                    .with_backups(backup.into_iter().collect()),
                Step {
                    on: a.per_mode,
                    ..Step::new(Slot::Ask, text_pick(a.ask_service.as_ref(), &a.ask_model))
                },
            ];
            if !a.recap_model.is_empty() || a.recap_service.is_some() {
                steps.push(Step::new(
                    Slot::Recap,
                    text_pick(a.recap_service.as_ref(), &a.recap_model),
                ));
            }
            let backups = t
                .backup
                .iter()
                .map(|b| {
                    decision_pick(b.service.as_ref(), None, &b.base_url, &b.model, b.threshold)
                })
                .collect();
            steps.push(Step {
                on: t.enabled,
                ..Step::new(
                    Slot::Triage,
                    decision_pick(
                        t.service.as_ref(),
                        Some(t.protocol),
                        &t.base_url,
                        &t.model,
                        t.threshold,
                    ),
                )
                .with_backups(backups)
            });
            Chain {
                steps,
                unread: Vec::new(),
            }
        }
        Activity::Dictation => {
            let d = &cfg.dictation;
            let listen = match d.engine {
                DictationEngine::Gemini => {
                    Pick::gemini(GeminiFamily::Transcribe, &g.transcribe_model)
                }
                DictationEngine::Cohere => Pick::engine(EngineId::Cohere),
                DictationEngine::Nemotron => Pick::engine(EngineId::Nemotron),
            };
            let relays = d
                .fallback
                .map(|a| Pick::engine(a.into()))
                .into_iter()
                .collect();
            Chain {
                steps: vec![
                    listen_step(listen, &g.transcribe_model).with_backups(relays),
                    Step {
                        on: d.correction,
                        ..Step::new(
                            Slot::Correct,
                            Pick::gemini(GeminiFamily::Text, &g.text_model),
                        )
                    },
                ],
                unread: Vec::new(),
            }
        }
        Activity::Reading => {
            let r = &cfg.reader;
            // Le choix tel quel : siwis hors du français est remplacé à
            // l'usage ([`active`]), pas ici.
            let local = Pick::engine(r.local_voice.into());
            let tts: Vec<Pick> = g
                .tts_models
                .iter()
                .map(|m| Pick::gemini(GeminiFamily::Speech, m))
                .collect();
            let mut step = match r.engine {
                ReaderEngine::Gemini => {
                    let mut models = tts.into_iter();
                    let pick = models
                        .next()
                        .unwrap_or_else(|| Pick::engine(EngineId::Gemini(GeminiFamily::Speech)));
                    let mut backups: Vec<Pick> = models.collect();
                    backups.push(local);
                    Step::new(Slot::Voice, pick).with_backups(backups)
                }
                // Les modèles Gemini dorment derrière la voix locale.
                ReaderEngine::Local => Step::new(Slot::Voice, local).with_backups(tts),
            };
            step.set_voice(&Pick::engine(EngineId::Pocket), &r.pocket_voice);
            step.set_voice(
                &Pick::engine(EngineId::Gemini(GeminiFamily::Speech)),
                &r.gemini_voice,
            );
            Chain {
                steps: vec![step],
                unread: Vec::new(),
            }
        }
    }
}

fn wrong(slot: Slot, pick: &Pick) -> Unrepresentable {
    Unrepresentable::Engine(slot, pick.engine.clone())
}

/// Moteur d'une étape de la chaîne locale, en service ou en mémoire :
/// `pick` le traduit, `None` s'il ne sait pas le dire ; étape absente :
/// rien.
fn local_engine<T>(
    c: &Chain,
    slot: Slot,
    pick: impl Fn(&EngineId) -> Option<T>,
) -> Result<Option<T>, Unrepresentable> {
    match c.step(slot) {
        None => Ok(None),
        Some(s) => pick(&s.pick.engine)
            .map(Some)
            .ok_or_else(|| wrong(slot, &s.pick)),
    }
}

fn apply_flow(cfg: &mut AppConfig, side: Side, c: &Chain) -> Result<(), Unrepresentable> {
    let interpret = c.step(Slot::Interpret);
    let local = [Slot::Listen, Slot::Translate, Slot::Voice].map(|s| c.on(s));
    // Ma voix en local : la chaîne mesurée seulement (jamais essayée).
    let incoming = side == Side::Incoming;
    let listen = local_engine(c, Slot::Listen, |e| match e {
        EngineId::Nemotron => Some(LocalAsr::Nemotron),
        EngineId::Cohere if incoming => Some(LocalAsr::Cohere),
        _ => None,
    })?;
    local_engine(c, Slot::Translate, |e| {
        (*e == EngineId::HyMt3).then_some(())
    })?;
    let voice = local_engine(c, Slot::Voice, |e| match e {
        EngineId::Pocket => Some(LocalVoice::Pocket),
        EngineId::Siwis if incoming => Some(LocalVoice::Siwis),
        _ => None,
    })?;
    let engine = match interpret {
        Some(i) if i.on => {
            if let Some(s) = local.iter().flatten().next() {
                return Err(Unrepresentable::WithInterpreter(s.slot));
            }
            match i.pick.engine {
                EngineId::Gemini(GeminiFamily::Translate) => EngineKind::Gemini,
                EngineId::Hibiki => EngineKind::Hibiki,
                _ => return Err(wrong(Slot::Interpret, &i.pick)),
            }
        }
        _ => {
            for (step, slot) in local
                .iter()
                .zip([Slot::Listen, Slot::Translate, Slot::Voice])
            {
                let step = step.ok_or(Unrepresentable::Missing(slot))?;
                if !step.backups.is_empty() {
                    return Err(Unrepresentable::Relays(slot));
                }
            }
            EngineKind::Local
        }
    };
    let model = interpret.and_then(|i| i.gemini_model(GeminiFamily::Translate));
    let pocket = incoming
        .then(|| c.step(Slot::Voice))
        .flatten()
        .and_then(|s| s.voice(&Pick::engine(EngineId::Pocket)));
    match side {
        Side::Incoming => {
            let i = &mut cfg.incoming;
            i.flow.engine = engine;
            if let Some(m) = model {
                cfg.gemini.model = m;
            }
            if let Some(v) = pocket {
                i.local_voice = v.to_owned();
            }
            if let Some(a) = listen {
                i.local_asr = a;
            }
            if let Some(v) = voice {
                i.local_reader = v;
            }
        }
        Side::Outgoing => {
            cfg.outgoing.flow.engine = engine;
            if let Some(m) = model {
                cfg.gemini.outgoing_model = m;
            }
        }
    }
    Ok(())
}

/// Service d'un modèle de texte (aucun : Gemini).
fn text_service(slot: Slot, pick: &Pick) -> Result<Option<String>, Unrepresentable> {
    match &pick.engine {
        EngineId::Gemini(GeminiFamily::Text) => Ok(None),
        EngineId::Service(id) => Ok(Some(id.clone())),
        _ => Err(wrong(slot, pick)),
    }
}

fn no_relays(step: &Step) -> Result<(), Unrepresentable> {
    if step.backups.is_empty() {
        Ok(())
    } else {
        Err(Unrepresentable::Relays(step.slot))
    }
}

fn decision_ref(pick: &Pick) -> Result<DecisionRef, Unrepresentable> {
    let service = match &pick.engine {
        EngineId::Service(id) => Some(id.clone()),
        EngineId::D3Mini | EngineId::Server => None,
        _ => return Err(wrong(Slot::Triage, pick)),
    };
    Ok(DecisionRef {
        service,
        base_url: pick.address.clone().unwrap_or_default(),
        model: pick.model.clone().unwrap_or_default(),
        threshold: pick.threshold.unwrap_or(TriageConfig::local().threshold),
    })
}

/// L'étape, en service : l'ancienne configuration ne sait pas l'éteindre.
fn serving(c: &Chain, slot: Slot) -> Result<&Step, Unrepresentable> {
    c.on(slot).ok_or(Unrepresentable::Missing(slot))
}

/// Modèle de transcription Gemini, s'il sert (en sommeil, il ne s'écrit
/// pas : la dictée et les sous-titres le partagent, [`Chains::apply`]).
fn apply_conversation(cfg: &mut AppConfig, c: &Chain) -> Result<(), Unrepresentable> {
    let listen = serving(c, Slot::Listen)?;
    let engine = match listen.pick.engine {
        EngineId::Gemini(GeminiFamily::Transcribe) => SubtitleEngine::Gemini,
        EngineId::Nemotron => SubtitleEngine::Nemotron,
        EngineId::Cohere => SubtitleEngine::Cohere,
        _ => return Err(wrong(Slot::Listen, &listen.pick)),
    };
    let relay = [
        Pick::engine(EngineId::Cohere),
        Pick::engine(EngineId::Nemotron),
    ];
    let fallback = match listen.backups.as_slice() {
        [] => false,
        b if b == relay => true,
        _ => return Err(Unrepresentable::Relays(Slot::Listen)),
    };
    let live = c.step(Slot::LiveTranslate);
    if let Some(l) = live {
        if l.pick.engine != EngineId::Gemini(GeminiFamily::Translate) {
            return Err(wrong(Slot::LiveTranslate, &l.pick));
        }
        let want: &[Pick] = if fallback {
            &[Pick::engine(EngineId::HyMt3)]
        } else {
            &[]
        };
        if l.backups != want {
            return Err(Unrepresentable::Relays(Slot::LiveTranslate));
        }
    }
    let text = c.step(Slot::Translate);
    if let Some(t) = text {
        if t.pick.engine != EngineId::HyMt3 {
            return Err(wrong(Slot::Translate, &t.pick));
        }
        no_relays(t)?;
    }
    let translate = if engine == SubtitleEngine::Gemini {
        live
    } else {
        text
    };
    let speakers = match c.step(Slot::Speakers) {
        Some(s) => {
            no_relays(s)?;
            Some((
                s.on,
                match s.pick.engine {
                    EngineId::TitaNet => SpeakerEngine::Light,
                    EngineId::Diarizer => SpeakerEngine::Precise,
                    _ => return Err(wrong(Slot::Speakers, &s.pick)),
                },
            ))
        }
        None => None,
    };
    // Assistant : le secours des fiches sert aux trois modèles de texte.
    let cards = serving(c, Slot::Cards)?;
    let cards_service = text_service(Slot::Cards, &cards.pick)?;
    let backup = match cards.backups.as_slice() {
        [] => None,
        [b] => Some((b.model.clone(), text_service(Slot::Cards, b)?)),
        _ => return Err(Unrepresentable::Relays(Slot::Cards)),
    };
    let ask = match c.step(Slot::Ask) {
        Some(s) => {
            no_relays(s)?;
            Some((
                s.on,
                s.pick.model.clone().unwrap_or_default(),
                text_service(Slot::Ask, &s.pick)?,
            ))
        }
        None => None,
    };
    // Éteint ou absent : il suit « à dire ».
    let recap = match c.on(Slot::Recap) {
        Some(s) => {
            no_relays(s)?;
            (
                s.pick.model.clone().unwrap_or_default(),
                text_service(Slot::Recap, &s.pick)?,
            )
        }
        None => (String::new(), None),
    };
    let triage = match c.step(Slot::Triage) {
        Some(s) => {
            let main = decision_ref(&s.pick)?;
            let backup = match s.backups.as_slice() {
                [] => None,
                [b] => Some(decision_ref(b)?),
                _ => return Err(Unrepresentable::Relays(Slot::Triage)),
            };
            Some((s.on, s.pick.protocol, main, backup))
        }
        None => None,
    };

    let sub = &mut cfg.subtitles;
    sub.engine = engine;
    sub.fallback = fallback;
    sub.translate = translate.is_some_and(|s| s.on);
    if let Some((on, kind)) = speakers {
        sub.speakers = on;
        sub.speaker_engine = kind;
    } else {
        sub.speakers = false;
    }
    // Choisi, sinon retenu derrière un moteur local.
    if let Some(m) = listen.gemini_model(GeminiFamily::Transcribe) {
        cfg.gemini.transcribe_model = m;
    }
    if let Some(m) = live.and_then(|l| l.pick.model.clone()) {
        cfg.gemini.subtitles_model = m;
    }
    let a = &mut cfg.assistant;
    a.model = cards.pick.model.clone().unwrap_or_default();
    a.service = cards_service;
    (a.backup_model, a.backup_service) = backup.unwrap_or((None, None));
    match ask {
        Some((on, model, service)) => {
            a.per_mode = on;
            a.ask_model = model;
            a.ask_service = service;
        }
        None => a.per_mode = false,
    }
    (a.recap_model, a.recap_service) = recap;
    let t = &mut a.triage;
    match triage {
        Some((on, protocol, main, backup)) => {
            t.enabled = on;
            if let Some(p) = protocol {
                t.protocol = p;
            }
            t.service = main.service;
            t.base_url = main.base_url;
            t.model = main.model;
            t.threshold = main.threshold;
            t.backup = backup;
        }
        None => t.enabled = false,
    }
    Ok(())
}

/// Projette la chaîne d'une activité dans `cfg` : n'écrit que ce qu'elle
/// dit, et rien du tout si l'ancienne configuration ne sait pas le dire.
/// Une activité qui tourne sur sa chaîne n'a rien à projeter.
pub fn apply(
    cfg: &mut AppConfig,
    activity: Activity,
    chain: &Chain,
) -> Result<(), Unrepresentable> {
    let mut next = cfg.clone();
    match activity {
        Activity::MyVoice => apply_flow(&mut next, Side::Outgoing, chain)?,
        Activity::AppAudio => apply_flow(&mut next, Side::Incoming, chain)?,
        Activity::Conversation => apply_conversation(&mut next, chain)?,
        Activity::Dictation | Activity::Reading => {}
    }
    *cfg = next;
    Ok(())
}
