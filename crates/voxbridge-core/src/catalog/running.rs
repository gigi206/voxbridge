//! Ce qui sert vraiment : les étapes en service, les modèles de l'assistant,
//! les langues.

use super::engine::{EngineId, Place};
use super::{Activity, Chain, DICTATION_TARGET, Langs, Pick, Slot, Step};
use crate::config::{AppConfig, Lang, Side};

/// Le choix qui tourne vraiment : siwis ne lit que le français, Pocket lit
/// à sa place ailleurs.
fn effective(activity: Activity, step: &Step, langs: &Langs) -> Step {
    let swap = |p: &Pick| {
        let not_french = langs.target.as_ref().is_some_and(|l| l.primary() != "fr");
        if activity == Activity::Reading && p.engine == EngineId::Siwis && not_french {
            Pick::engine(EngineId::Pocket)
        } else {
            p.clone()
        }
    };
    Step {
        on: true,
        pick: swap(&step.pick),
        backups: step.relays().iter().map(swap).collect(),
        ..step.clone()
    }
}

/// Étapes du son qui servent, dans l'ordre, avec leurs relais effectifs
/// (l'assistant : [`assistant`]). `app` : la voie de l'application est
/// ouverte (conversation).
pub fn active(activity: Activity, chain: &Chain, langs: &Langs, app: bool) -> Vec<Step> {
    let slots: Vec<Slot> = match activity {
        Activity::Conversation => {
            let mut slots = vec![Slot::Listen];
            if app {
                let online = chain
                    .step(Slot::Listen)
                    .is_some_and(|s| s.pick.engine.place() != Place::Local);
                slots.push(if online {
                    Slot::LiveTranslate
                } else {
                    Slot::Translate
                });
                slots.push(Slot::Speakers);
            }
            slots
        }
        other => other
            .slots()
            .iter()
            .copied()
            .filter(|s| !s.is_assistant())
            .collect(),
    };
    slots
        .into_iter()
        .filter_map(|slot| chain.on(slot))
        .map(|step| effective(activity, step, langs))
        .collect()
}

/// Étape allumée qui n'a rien à faire : la traduction de ce qui est déjà dans
/// la langue demandée. Rien ne lui manque, et elle ne charge ni n'envoie rien.
/// ([`Slot::LiveTranslate`] passe toujours par Gemini.)
pub fn idle(cfg: &AppConfig, activity: Activity, slot: Slot) -> bool {
    slot == Slot::Translate
        && match activity {
            Activity::Conversation => cfg.subtitles.nothing_to_translate(),
            Activity::Dictation => {
                let target = Lang::new(DICTATION_TARGET);
                cfg.dictation.language.same_language(&target)
            }
            Activity::MyVoice | Activity::AppAudio | Activity::Reading => false,
        }
}

/// Modèles de l'assistant tels qu'ils servent : « à dire » éteint suit les
/// fiches, un résumé sans modèle suit « à dire » ; le secours des fiches
/// sert aux trois, sauf s'il est le modèle lui-même. Le tri garde son `on`.
pub fn assistant(chain: &Chain) -> Vec<Step> {
    let Some(cards) = chain.step(Slot::Cards) else {
        return Vec::new();
    };
    let with = |slot, pick: &Pick| Step {
        on: true,
        backups: cards
            .backups
            .iter()
            .filter(|b| b.model.is_some() && !b.same_choice(pick))
            .cloned()
            .collect(),
        ..Step::new(slot, pick.clone())
    };
    let ask = chain.on(Slot::Ask).map_or(&cards.pick, |s| &s.pick);
    let recap = chain
        .on(Slot::Recap)
        .filter(|s| {
            s.pick
                .model
                .as_deref()
                .is_some_and(|m| !m.trim().is_empty())
        })
        .map_or(ask, |s| &s.pick);
    let mut steps = vec![
        with(Slot::Cards, &cards.pick),
        with(Slot::Ask, ask),
        with(Slot::Recap, recap),
    ];
    steps.extend(chain.step(Slot::Triage).cloned());
    steps
}

/// Langues d'une activité d'après la configuration actuelle.
pub fn langs(cfg: &AppConfig, activity: Activity) -> Langs {
    let flow = |side| {
        let f = cfg.flow(side);
        Langs {
            spoken: vec![
                f.source_lang
                    .clone()
                    .unwrap_or_else(|| Lang::new(Lang::AUTO)),
            ],
            target: Some(f.target_lang.clone()),
        }
    };
    match activity {
        Activity::MyVoice => flow(Side::Outgoing),
        Activity::AppAudio => flow(Side::Incoming),
        Activity::Conversation => {
            let s = &cfg.subtitles;
            Langs {
                spoken: [
                    s.app.is_some().then(|| s.app_language.clone()),
                    s.mic_enabled.then(|| s.mic_language.clone()),
                ]
                .into_iter()
                .flatten()
                .collect(),
                target: (s.app.is_some() && s.translate).then(|| s.translate_language.clone()),
            }
        }
        Activity::Dictation => Langs {
            spoken: vec![cfg.dictation.language.clone()],
            target: Some(Lang::new(DICTATION_TARGET)),
        },
        Activity::Reading => Langs {
            spoken: Vec::new(),
            target: Some(cfg.reader.language.clone()),
        },
    }
}
