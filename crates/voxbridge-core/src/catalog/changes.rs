//! Choisir un moteur, et ce qui change avec lui : modèle retenu, étapes
//! liées, « tout sur cet ordinateur ».

use super::availability::{Availability, Context, Offer, check, offers};
use super::convert::d3_mini_pick;
use super::engine::{EngineId, GeminiFamily, Place};
use super::running::active;
use super::{Activity, Chain, Langs, Pick, Slot, Step, measured};
use crate::config::TriageConfig;
use crate::usages::Sink;

/// Ce qui a changé en plus de ce qui était demandé ([`choose`],
/// [`switch`]) : l'interface le dit, rien ne change en silence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// Étape mise en service ou en mémoire.
    Switched { slot: Slot, on: bool },
    /// Étape remplacée pour rester une association mesurée.
    Replaced { slot: Slot, from: Pick, to: Pick },
    /// Étape ajoutée avec le choix par défaut.
    Added { slot: Slot, pick: Pick },
}

/// Choix par défaut d'un emplacement : le premier moteur mesuré ici, sinon
/// le premier qui en a le rôle ; modèle Gemini retenu, sinon recommandé.
pub(super) fn default_pick(activity: Activity, slot: Slot, step: Option<&Step>) -> Option<Pick> {
    let builtins = EngineId::BUILTINS
        .into_iter()
        .filter(|e| *e != EngineId::Server);
    let engine = builtins
        .clone()
        .find(|e| measured(activity, slot, e))
        .or_else(|| {
            builtins
                .into_iter()
                .find(|e| e.roles().contains(&slot.role()))
        })?;
    Some(match engine {
        EngineId::Gemini(family) => {
            let model = step.and_then(|s| s.gemini_model(family));
            Pick::gemini(family, model.as_deref().unwrap_or(family.default_model()))
        }
        EngineId::D3Mini => d3_mini_pick(),
        other => Pick::engine(other),
    })
}

/// Moteur dont on retient le modèle quand on en change.
fn remembers(e: &EngineId) -> bool {
    matches!(e, EngineId::Gemini(_) | EngineId::Service(_))
}

/// Pose `pick` à `slot` et met l'étape en service ; le modèle quitté est
/// retenu, celui retenu pour le nouveau moteur repris, et les réglages de
/// décision absents gardés.
fn put(c: &mut Chain, slot: Slot, mut pick: Pick) {
    let Some(step) = c.step_mut(slot) else {
        c.steps.push(Step::new(slot, pick));
        return;
    };
    let old = step.pick.clone();
    if old.engine != pick.engine
        && remembers(&old.engine)
        && let Some(m) = &old.model
    {
        step.remembered.insert(old.engine.clone(), m.clone());
    }
    let kept = step.remembered.remove(&pick.engine);
    if pick.model.is_none() {
        pick.model = kept.or(if old.engine == pick.engine {
            old.model
        } else {
            None
        });
    }
    pick.address = pick.address.or(old.address);
    pick.protocol = pick.protocol.or(old.protocol);
    pick.threshold = pick.threshold.or(old.threshold);
    step.pick = pick;
    step.on = true;
}

/// Lecture : une voix en ligne en tête a au plus un relais en ligne (celle
/// qu'elle remplace d'abord), puis la voix locale, comme la page le montre ;
/// la voix locale en tête, les voix en ligne dorment derrière elle.
fn put_reading_voice(c: &mut Chain, pick: Pick) {
    let Some(step) = c.step_mut(Slot::Voice) else {
        c.steps.push(Step::new(Slot::Voice, pick));
        return;
    };
    let all: Vec<Pick> = std::iter::once(step.pick.clone())
        .chain(step.backups.iter().cloned())
        .collect();
    let local = |p: &Pick| p.engine.place() == Place::Local;
    let mut online: Vec<Pick> = all
        .iter()
        .filter(|p| !local(p) && p.model.is_some())
        .cloned()
        .collect();
    let old_local = all.iter().find(|p| local(p)).cloned();
    if local(&pick) {
        step.backups = online;
    } else {
        online.retain(|p| !p.same_choice(&pick));
        online.truncate(1);
        online.extend(old_local);
        step.backups = online;
    }
    step.pick = pick;
    step.on = true;
}

/// Met `slot` en service ou en mémoire ; s'il manque, l'ajoute avec le
/// choix par défaut.
fn ensure(c: &mut Chain, activity: Activity, slot: Slot, on: bool, changes: &mut Vec<Change>) {
    match c.step_mut(slot) {
        Some(step) if step.on != on => {
            step.on = on;
            changes.push(Change::Switched { slot, on });
        }
        Some(_) => {}
        None if on => {
            if let Some(pick) = default_pick(activity, slot, None) {
                c.steps.push(Step::new(slot, pick.clone()));
                changes.push(Change::Added { slot, pick });
            }
        }
        None => {}
    }
}

fn listen_online(c: &Chain) -> bool {
    c.step(Slot::Listen)
        .is_some_and(|s| s.pick.engine.place() != Place::Local)
}

/// Remplace l'écoute par un moteur en ligne (`online`) ou de cette machine,
/// pour suivre la traduction choisie.
fn pair_listen(c: &mut Chain, activity: Activity, online: bool, changes: &mut Vec<Change>) {
    if listen_online(c) == online {
        return;
    }
    let step = c.step(Slot::Listen);
    let to = if online {
        default_pick(activity, Slot::Listen, step).filter(|p| p.engine.place() != Place::Local)
    } else {
        default_pick(activity, Slot::Listen, None).filter(|p| p.engine.place() == Place::Local)
    };
    let to = to.or_else(|| {
        online.then(|| {
            let model = step.and_then(|s| s.gemini_model(GeminiFamily::Transcribe));
            Pick::gemini(
                GeminiFamily::Transcribe,
                model
                    .as_deref()
                    .unwrap_or(GeminiFamily::Transcribe.default_model()),
            )
        })
    });
    let Some(to) = to else { return };
    let from = c.step(Slot::Listen).map(|s| s.pick.clone());
    put(c, Slot::Listen, to.clone());
    match from {
        Some(from) => changes.push(Change::Replaced {
            slot: Slot::Listen,
            from,
            to,
        }),
        None => changes.push(Change::Added {
            slot: Slot::Listen,
            pick: to,
        }),
    }
}

fn finish(mut c: Chain, slot: Slot, mut changes: Vec<Change>) -> (Chain, Vec<Change>) {
    c.steps.sort_by_key(|s| s.slot);
    changes.retain(|ch| match ch {
        Change::Switched { slot: s, .. }
        | Change::Replaced { slot: s, .. }
        | Change::Added { slot: s, .. } => *s != slot,
    });
    (c, changes)
}

/// Pose un choix à `slot`, puis ramène les étapes qui en dépendent à une
/// association mesurée : en interprète, la chaîne étage par étage se met en
/// mémoire (et inversement) ; en conversation, la traduction suit l'écoute
/// (Live Translate derrière Gemini, Hy-MT3 derrière une écoute locale).
/// Rend la chaîne et ce qui a changé en plus.
pub fn choose(
    activity: Activity,
    chain: &Chain,
    slot: Slot,
    mut pick: Pick,
) -> (Chain, Vec<Change>) {
    let mut c = chain.clone();
    let mut changes = Vec::new();
    if !activity.slots().contains(&slot) {
        return (c, changes);
    }
    // Autre modèle de tri : son seuil est à régler, il part de celui de
    // départ (validé pour d3-mini), pas de celui du modèle quitté.
    if slot == Slot::Triage && c.step(slot).is_some_and(|s| !s.pick.same_choice(&pick)) {
        let start = TriageConfig::local();
        pick.threshold = pick.threshold.or(Some(start.threshold));
        pick.protocol = pick.protocol.or(Some(start.protocol));
    }
    // Un secours de l'assistant ou un relais de la dictée devenu le choix
    // lui-même n'en est plus un. Derrière un moteur de cet ordinateur, les
    // relais de la dictée dorment : ils restent pour le retour en ligne.
    let online = pick.engine.place() != Place::Local;
    if (slot.is_assistant() || activity == Activity::Dictation && online)
        && let Some(step) = c.step_mut(slot)
    {
        step.backups.retain(|b| !b.same_choice(&pick));
    }
    if activity == Activity::Reading && slot == Slot::Voice {
        put_reading_voice(&mut c, pick);
    } else {
        put(&mut c, slot, pick);
    }
    match (activity, slot) {
        (Activity::MyVoice | Activity::AppAudio, Slot::Interpret) => {
            for s in [Slot::Listen, Slot::Translate, Slot::Voice] {
                if c.on(s).is_some() {
                    ensure(&mut c, activity, s, false, &mut changes);
                }
            }
        }
        (Activity::MyVoice | Activity::AppAudio, Slot::Listen | Slot::Translate | Slot::Voice) => {
            ensure(&mut c, activity, Slot::Interpret, false, &mut changes);
            for s in [Slot::Listen, Slot::Translate, Slot::Voice] {
                ensure(&mut c, activity, s, true, &mut changes);
            }
        }
        (Activity::Conversation, Slot::Listen) => {
            let translating = [Slot::LiveTranslate, Slot::Translate]
                .iter()
                .any(|&s| c.on(s).is_some());
            if translating {
                let partner = if listen_online(&c) {
                    Slot::LiveTranslate
                } else {
                    Slot::Translate
                };
                ensure(&mut c, activity, partner, true, &mut changes);
            }
        }
        (Activity::Conversation, Slot::LiveTranslate) => {
            pair_listen(&mut c, activity, true, &mut changes);
            if c.step(Slot::Translate).is_some() {
                ensure(&mut c, activity, Slot::Translate, true, &mut changes);
            }
        }
        (Activity::Conversation, Slot::Translate) => {
            pair_listen(&mut c, activity, false, &mut changes);
            if c.step(Slot::LiveTranslate).is_some() {
                ensure(&mut c, activity, Slot::LiveTranslate, true, &mut changes);
            }
        }
        _ => {}
    }
    finish(c, slot, changes)
}

/// Met une étape en service ou en mémoire, et celles qui vont avec : mode
/// interprète ou étage par étage ; la traduction des sous-titres (les deux
/// emplacements ensemble).
///
/// Sans effet hors des emplacements de l'activité, et pour éteindre ce qui
/// doit servir ([`Activity::can_turn_off`]).
pub fn switch(activity: Activity, chain: &Chain, slot: Slot, on: bool) -> (Chain, Vec<Change>) {
    let mut c = chain.clone();
    let mut changes = Vec::new();
    if !activity.slots().contains(&slot) || !on && !activity.can_turn_off(slot) {
        return (c, changes);
    }
    match (activity, slot) {
        (Activity::MyVoice | Activity::AppAudio, Slot::Interpret) => {
            ensure(&mut c, activity, Slot::Interpret, on, &mut changes);
            for s in [Slot::Listen, Slot::Translate, Slot::Voice] {
                ensure(&mut c, activity, s, !on, &mut changes);
            }
        }
        (Activity::MyVoice | Activity::AppAudio, Slot::Listen | Slot::Translate | Slot::Voice) => {
            for s in [Slot::Listen, Slot::Translate, Slot::Voice] {
                ensure(&mut c, activity, s, on, &mut changes);
            }
            ensure(&mut c, activity, Slot::Interpret, !on, &mut changes);
        }
        (Activity::Conversation, Slot::LiveTranslate | Slot::Translate) => {
            let partner = if listen_online(&c) {
                Slot::LiveTranslate
            } else {
                Slot::Translate
            };
            ensure(&mut c, activity, partner, on, &mut changes);
            for s in [Slot::LiveTranslate, Slot::Translate] {
                if s != partner && c.step(s).is_some() {
                    ensure(&mut c, activity, s, on, &mut changes);
                }
            }
        }
        _ => ensure(&mut c, activity, slot, on, &mut changes),
    }
    finish(c, slot, changes)
}

/// Pourquoi une activité ne peut pas tourner tout entière sur cette
/// machine : l'étape en cause et l'état du meilleur moteur local pour elle
/// (aucun : pas de moteur local à cet emplacement).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotLocal {
    pub slot: Slot,
    /// Le moteur local refusé, et pourquoi.
    pub engine: Option<EngineId>,
    pub local: Option<Availability>,
}

/// Premier lancement, « tout sur cet ordinateur » : chaque étape du son en
/// service passe au premier moteur local qui peut servir (prêt ou à
/// télécharger), l'interprète laisse la place à l'étage par étage, une étape
/// facultative sans moteur local s'éteint, et les relais en ligne s'en vont.
/// L'assistant n'est pas touché (aucun modèle de texte ne tourne ici) : il
/// s'éteint à part. Rend la chaîne, ou l'étape qui ne peut pas rester ici.
pub fn keep_local(
    activity: Activity,
    chain: &Chain,
    langs: &Langs,
    app: bool,
    cx: &Context,
) -> Result<Chain, NotLocal> {
    let can_serve = |a: &Availability| matches!(a, Availability::Ready | Availability::Download(_));
    let here = |slot: Slot, pick: &Pick| {
        pick.sink(cx.services) == Sink::Local && can_serve(&check(activity, slot, pick, langs, cx))
    };
    // Une étape facultative s'éteint ; celles de l'étage par étage non (les
    // éteindre ramènerait l'interprète en ligne).
    let optional = |slot: Slot| {
        slot == Slot::Interpret
            || matches!(activity, Activity::Conversation | Activity::Dictation)
                && activity.can_turn_off(slot)
    };
    let mut c = chain.clone();
    for &slot in activity.slots() {
        if slot.is_assistant() {
            continue;
        }
        let Some(step) = c.on(slot) else {
            continue;
        };
        // Traduction qui ne sert qu'à une écoute en ligne : celle d'ici suit.
        if activity == Activity::Conversation && slot == Slot::LiveTranslate && !listen_online(&c) {
            continue;
        }
        if here(slot, &step.pick) {
            continue;
        }
        let local: Vec<Offer> = offers(activity, slot, &c, langs, app, cx)
            .into_iter()
            .filter(|o| o.sink == Sink::Local)
            .collect();
        c = match local.iter().find(|o| can_serve(&o.availability)) {
            Some(o) => choose(activity, &c, slot, o.pick.clone()).0,
            None if optional(slot) => switch(activity, &c, slot, false).0,
            None => {
                return Err(NotLocal {
                    slot,
                    engine: local.first().map(|o| o.pick.engine.clone()),
                    local: local.first().map(|o| o.availability.clone()),
                });
            }
        };
    }
    // Relais en ligne retirés (ceux d'ici restent en mémoire, comme les
    // pages les gardent : un relais ne sert que derrière un choix en ligne).
    for step in &mut c.steps {
        if !step.slot.is_assistant() {
            step.backups.retain(|b| b.sink(cx.services) == Sink::Local);
        }
    }
    // Ce qui sert, relais compris, tourne ici.
    for step in active(activity, &c, langs, app) {
        let local = step
            .backups
            .iter()
            .all(|b| b.sink(cx.services) == Sink::Local);
        if !step.slot.is_assistant() && !(here(step.slot, &step.pick) && local) {
            return Err(NotLocal {
                slot: step.slot,
                engine: None,
                local: None,
            });
        }
    }
    Ok(c)
}
