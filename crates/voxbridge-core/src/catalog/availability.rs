//! Ce que la machine et les comptes permettent : l'état de chaque choix et
//! les choix proposés.

use super::changes::{Change, choose};
use super::convert::d3_mini_pick;
use super::engine::{EngineId, GeminiFamily, Need, Place};
use super::running::{active, assistant};
use super::{Activity, Chain, Langs, Pick, Role, Slot, Step, measured};
use crate::config::{Capability, HibikiWeights, ServiceConfig, TriageProtocol};
use crate::offers::{self, State};
use crate::usages::{LocalPart, Sink};

/// Modèle Gemini lu chez Google, rangé dans sa famille.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeminiModel {
    pub id: String,
    pub family: GeminiFamily,
}

/// Ce que la machine et les comptes permettent, fourni par l'appli.
pub struct Context<'a> {
    pub gemini_key: bool,
    /// Modèles Gemini lus chez Google ; aucun : liste pas encore lue.
    pub gemini_models: Option<&'a [GeminiModel]>,
    pub services: &'a [ServiceConfig],
    /// Clé de ce service trouvée dans le trousseau (son identifiant).
    pub service_key: &'a dyn Fn(&str) -> bool,
    /// Modèle local présent sur cette machine.
    pub installed: &'a dyn Fn(LocalPart) -> bool,
    /// La carte graphique peut faire tourner ce moteur.
    pub gpu_fits: &'a dyn Fn(&EngineId) -> bool,
    pub hibiki: HibikiWeights,
}

/// État d'un choix, du plus bloquant au plus simple à lever.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Availability {
    Ready,
    /// Moteur que cette version ne connaît pas.
    Unknown,
    /// Gardé pour une autre activité.
    Reserved,
    /// Ne gère pas ces langues.
    Language,
    /// Jamais mesuré à cet emplacement : un essai d'abord.
    Untried,
    /// Carte graphique absente ou trop petite.
    Gpu,
    /// Modèle Gemini, d'un service ou serveur de décision : clé, liste,
    /// refus, adresse… (jamais `Ready`).
    Model(State),
    /// Modèles à télécharger d'abord.
    Download(Vec<LocalPart>),
}

impl Availability {
    /// Peut servir tel quel (liste pas encore lue, serveur pas vérifié
    /// compris).
    pub fn usable(&self) -> bool {
        match self {
            Self::Ready => true,
            Self::Model(state) => !state.unavailable(),
            _ => false,
        }
    }
}

fn gemini_state(family: GeminiFamily, model: Option<&str>, ctx: &Context) -> State {
    if !ctx.gemini_key {
        return State::NoKey;
    }
    let Some(model) = model.filter(|m| !m.trim().is_empty()) else {
        return State::Incomplete;
    };
    match ctx.gemini_models {
        None => State::ListUnknown,
        Some(list) if list.iter().any(|m| m.family == family && m.id == model) => State::Ready,
        Some(_) => State::NotListed,
    }
}

/// Modèle d'un service qui doit être de ce genre, d'après son dernier
/// « Tester et découvrir » ; un serveur System One ne fait que décider, et
/// n'a pas de liste (sa sonde est faite à part par l'appli).
pub(super) fn service_state(
    id: &String,
    model: Option<&str>,
    wanted: Capability,
    ctx: &Context,
) -> State {
    let Some(s) = ctx.services.iter().find(|s| &s.id == id) else {
        return State::ServiceGone;
    };
    let system_one = s.protocol == TriageProtocol::SystemOne;
    if system_one && wanted != Capability::Decision {
        return State::WrongKind;
    }
    if s.needs_key() && !(ctx.service_key)(id) {
        return State::NoKey;
    }
    let Some(model) = model.map(str::trim).filter(|m| !m.is_empty()) else {
        return State::Incomplete;
    };
    if system_one {
        return State::Unchecked;
    }
    match s.model(model) {
        None => State::NotListed,
        Some(m) if m.refused => State::Refused,
        Some(m) => offers::kind_state(m.capability, wanted),
    }
}

/// État d'un choix à cet emplacement de cette activité, seul (les
/// associations entre étapes : [`check_chain`]).
pub fn check(
    activity: Activity,
    slot: Slot,
    pick: &Pick,
    langs: &Langs,
    ctx: &Context,
) -> Availability {
    let e = &pick.engine;
    if matches!(e, EngineId::Unknown(_)) {
        return Availability::Unknown;
    }
    if e.reserved_for().is_some_and(|a| a != activity) {
        return Availability::Reserved;
    }
    if !e.supports(slot.role(), langs) {
        return Availability::Language;
    }
    if !measured(activity, slot, e) {
        return Availability::Untried;
    }
    readiness(
        slot.role(),
        pick,
        &e.parts(activity, langs, ctx.hibiki),
        ctx,
    )
}

/// Le choix peut-il servir dans ce rôle : carte graphique, clé, liste des
/// modèles, puis modèles `parts` à télécharger.
#[deny(clippy::wildcard_enum_match_arm)]
pub(crate) fn readiness(
    role: Role,
    pick: &Pick,
    parts: &[(LocalPart, Need)],
    ctx: &Context,
) -> Availability {
    let e = &pick.engine;
    if e.needs_gpu() && !(ctx.gpu_fits)(e) {
        return Availability::Gpu;
    }
    let model = pick.model.as_deref();
    let state = match e {
        EngineId::Gemini(family) => gemini_state(*family, model, ctx),
        EngineId::Service(id) => match Capability::for_role(role) {
            Some(wanted) => service_state(id, model, wanted, ctx),
            None => State::WrongKind,
        },
        EngineId::Server => {
            let blank = |v: &Option<String>| v.as_deref().is_none_or(|v| v.trim().is_empty());
            if blank(&pick.address) || blank(&pick.model) {
                State::Incomplete
            } else {
                State::Unchecked
            }
        }
        EngineId::Unknown(_)
        | EngineId::Hibiki
        | EngineId::Nemotron
        | EngineId::Cohere
        | EngineId::HyMt3
        | EngineId::Pocket
        | EngineId::Siwis
        | EngineId::TitaNet
        | EngineId::Diarizer
        | EngineId::D3Mini => State::Ready,
    };
    if state != State::Ready {
        return Availability::Model(state);
    }
    let missing: Vec<LocalPart> = parts
        .iter()
        .filter(|&&(p, need)| need == Need::Required && !(ctx.installed)(p))
        .map(|&(p, _)| p)
        .collect();
    if missing.is_empty() {
        Availability::Ready
    } else {
        Availability::Download(missing)
    }
}

/// État de chaque étape, associations mesurées comprises : en sous-titres
/// traduits, Hy-MT3 suit une écoute locale, et Live Translate une écoute
/// Gemini (une seule écoute pour les deux voies).
pub fn check_chain(
    activity: Activity,
    steps: &[Step],
    langs: &Langs,
    ctx: &Context,
) -> Vec<Availability> {
    let listen_local = steps
        .iter()
        .find(|s| s.slot == Slot::Listen)
        .map(|s| s.pick.engine.place() == Place::Local);
    steps
        .iter()
        .map(|step| {
            let state = check(activity, step.slot, &step.pick, langs, ctx);
            let unpaired = activity == Activity::Conversation
                && matches!(
                    (step.slot, listen_local),
                    (Slot::Translate, Some(false)) | (Slot::LiveTranslate, Some(true))
                );
            let blocking = matches!(
                state,
                Availability::Unknown | Availability::Reserved | Availability::Language
            );
            if unpaired && !blocking {
                Availability::Untried
            } else {
                state
            }
        })
        .collect()
}

/// Un choix possible pour un emplacement, et ce qu'il changerait en plus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub pick: Pick,
    pub sink: Sink,
    pub availability: Availability,
    pub changes: Vec<Change>,
}

/// Choix d'un rôle : les moteurs intégrés (un par modèle Gemini lu chez
/// Google), puis les modèles des services de l'utilisateur qui ont la
/// capacité voulue.
pub(crate) fn role_choices(role: Role, ctx: &Context) -> Vec<Pick> {
    let mut picks: Vec<Pick> = Vec::new();
    for engine in EngineId::BUILTINS {
        if !engine.roles().contains(&role) || engine == EngineId::Server {
            continue;
        }
        match engine {
            EngineId::Gemini(family) => {
                let listed: Vec<&str> = match ctx.gemini_models {
                    Some(list) => list
                        .iter()
                        .filter(|m| m.family == family)
                        .map(|m| m.id.as_str())
                        .collect(),
                    None => family.recommended().to_vec(),
                };
                picks.extend(listed.into_iter().map(|m| Pick::gemini(family, m)));
            }
            EngineId::D3Mini => picks.push(d3_mini_pick()),
            other => picks.push(Pick::engine(other)),
        }
    }
    if let Some(capability) = Capability::for_role(role) {
        for s in ctx.services {
            for m in s.models.iter().filter(|m| m.capability == capability) {
                picks.push(Pick::new(
                    EngineId::Service(s.id.clone()),
                    Some(m.id.clone()),
                ));
            }
        }
    }
    picks
}

/// Choix possibles à cet emplacement : les moteurs intégrés (un par modèle
/// Gemini lu chez Google), puis les modèles des services de l'utilisateur
/// qui ont la capacité voulue. Le choix actuel est toujours proposé, même
/// indisponible : il est gardé, son état dit pourquoi. Chaque offre est
/// jugée dans la chaîne telle qu'elle serait après [`choose`].
pub fn offers(
    activity: Activity,
    slot: Slot,
    chain: &Chain,
    langs: &Langs,
    app: bool,
    ctx: &Context,
) -> Vec<Offer> {
    let mut picks = role_choices(slot.role(), ctx);
    if let Some(chosen) = chain.step(slot).map(|s| &s.pick) {
        match picks.iter_mut().find(|p| p.same_choice(chosen)) {
            Some(p) => *p = chosen.clone(),
            None => picks.insert(0, chosen.clone()),
        }
    }
    picks
        .into_iter()
        .map(|pick| {
            let (after, changes) = choose(activity, chain, slot, pick.clone());
            let steps = if slot.is_assistant() {
                assistant(&after)
            } else {
                active(activity, &after, langs, app)
            };
            let availability = match steps.iter().position(|s| s.slot == slot) {
                // Remplacé à l'usage (siwis hors du français) : son état à lui.
                Some(i) if steps[i].pick == pick => {
                    check_chain(activity, &steps, langs, ctx).swap_remove(i)
                }
                _ => check(activity, slot, &pick, langs, ctx),
            };
            Offer {
                sink: pick.sink(ctx.services),
                pick,
                availability,
                changes,
            }
        })
        .collect()
}
