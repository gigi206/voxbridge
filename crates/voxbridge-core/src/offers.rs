//! Offres d'un usage et leur état, d'après la configuration et ce qui a été
//! détecté (clés, listes de modèles, sondes) : prête, clé absente, modèle
//! plus proposé, serveur injoignable… Un choix indisponible est gardé ; on
//! dit ce qui se passe en attendant. Les sondes ne transmettent jamais le
//! texte d'une conversation (liste des modèles du service).

use crate::config::{
    Capability, DecisionEndpoint, EndpointError, ServiceConfig, TriageConfig, TriageProtocol,
    text_endpoint,
};
use crate::i18n::tr;
use crate::usages::{Sink, sink_of};

/// Modèle de décision mesuré, proposé quand un serveur local le sert.
pub const LOCAL_DECISION_MODEL: &str = "d3-mini";

/// Résultat d'une sonde (`GET <adresse>/models`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Probe {
    Pending,
    /// Modèles que le service annonce.
    Answered(Vec<String>),
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    Ready,
    NoKey,
    /// Liste des modèles du service pas encore lue.
    ListUnknown,
    /// Le service n'annonce pas ce modèle.
    NotListed,
    /// Le service refuse ce modèle avec cette clé (limite annoncée : 0
    /// requête par minute, ou modèle à activer).
    Refused,
    Unreachable(String),
    Checking,
    /// Rien ne se vérifie de soi-même (serveur distant sans liste lue).
    Unchecked,
    /// Adresse ou modèle à renseigner.
    Incomplete,
    /// Le service choisi a été retiré des Options.
    ServiceGone,
    /// Le modèle fait autre chose (un modèle de voix choisi pour écouter…).
    WrongKind,
    /// Rien ne répond, mais voxbridge lance le serveur avec l'assistant
    /// (`crate::local_decision`).
    OnDemand,
}

impl State {
    /// Le choix ne peut pas servir en l'état.
    pub fn unavailable(&self) -> bool {
        matches!(
            self,
            State::NoKey
                | State::NotListed
                | State::Refused
                | State::Unreachable(_)
                | State::Incomplete
                | State::ServiceGone
                | State::WrongKind
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub service: String,
    pub model: String,
    pub sink: Sink,
    pub state: State,
}

/// Modèle de texte Gemini ; `listed` : modèles de texte lus chez Google.
pub fn gemini_text(model: &str, key: bool, listed: Option<&[String]>) -> Offer {
    let state = if !key {
        State::NoKey
    } else {
        match listed {
            None => State::ListUnknown,
            Some(ids) if ids.iter().any(|m| m == model) => State::Ready,
            Some(_) => State::NotListed,
        }
    };
    Offer {
        service: "Gemini".into(),
        model: model.to_owned(),
        sink: Sink::Google,
        state,
    }
}

/// Modèle de texte de l'assistant : Gemini (`service` aucun ; `listed` :
/// modèles de texte lus chez Google), ou modèle d'un service des Options,
/// d'après le dernier « Tester et découvrir » (nom ou alias). `key` : clé
/// trouvée, celle de Gemini ou celle du service.
pub fn text(
    model: &str,
    service: Option<&String>,
    services: &[ServiceConfig],
    key: bool,
    listed: Option<&[String]>,
) -> Offer {
    let ep = match text_endpoint(model, service, services) {
        Ok(ep) => ep,
        Err(e) => {
            return Offer {
                service: String::new(),
                model: model.trim().into(),
                sink: Sink::Nowhere,
                state: match e {
                    EndpointError::ServiceGone(_) => State::ServiceGone,
                    EndpointError::Incomplete | EndpointError::NotText(_) => State::Incomplete,
                },
            };
        }
    };
    let Some(s) = ep.service else {
        return gemini_text(&ep.model, key, listed);
    };
    let found = services.iter().find(|c| c.id == s.id).and_then(|c| {
        c.models
            .iter()
            .find(|m| m.id == ep.model || m.aliases.contains(&ep.model))
    });
    let state = match found {
        _ if !key => State::NoKey,
        None => State::NotListed,
        Some(m) if m.refused => State::Refused,
        Some(m) => kind_state(m.capability, Capability::Text),
    };
    Offer {
        service: s.name,
        model: ep.model,
        sink: sink_of(&s.base_url),
        state,
    }
}

/// État d'un modèle de service d'après son genre : pas reconnu de ce genre,
/// rien ne le garantit.
pub fn kind_state(have: Capability, wanted: Capability) -> State {
    match have.serves(wanted) {
        Some(true) => State::Ready,
        Some(false) => State::WrongKind,
        None => State::Unchecked,
    }
}

/// Serveur local (localhost, 127.0.0.1, ::1).
pub fn is_local(base_url: &str) -> bool {
    sink_of(base_url) == Sink::Local
}

/// À sonder : serveur local, ou passerelle compatible OpenAI (qui liste ses
/// modèles) ; un serveur System One distant ne se sonde pas.
pub fn probed(ep: &DecisionEndpoint) -> bool {
    ep.protocol != TriageProtocol::SystemOne || is_local(&ep.base_url)
}

/// Nom affiché du service d'un serveur de décision.
pub fn service_name(ep: &DecisionEndpoint, services: &[ServiceConfig]) -> String {
    match ep
        .service
        .as_ref()
        .and_then(|id| services.iter().find(|s| &s.id == id))
    {
        Some(s) => s.name.clone(),
        None if is_local(&ep.base_url) => tr!("common.this_computer").into(),
        None => ep.base_url.clone(),
    }
}

/// Serveur de décision ; `key` : clé trouvée (passerelle).
pub fn decision(ep: &DecisionEndpoint, service: &str, key: bool, probe: Option<&Probe>) -> Offer {
    let state = if ep.protocol != TriageProtocol::SystemOne && !key {
        State::NoKey
    } else if !probed(ep) {
        State::Unchecked
    } else {
        match probe {
            None | Some(Probe::Pending) => State::Checking,
            Some(Probe::Failed(why)) => State::Unreachable(why.clone()),
            Some(Probe::Answered(ids)) if ids.contains(&ep.model) => State::Ready,
            Some(Probe::Answered(_)) => State::NotListed,
        }
    };
    Offer {
        service: service.to_owned(),
        model: ep.model.clone(),
        sink: sink_of(&ep.base_url),
        state,
    }
}

/// Secours du tri, s'il y en a un.
pub fn triage_backup(
    t: &TriageConfig,
    services: &[ServiceConfig],
    key: bool,
    probe: Option<&Probe>,
) -> Option<Offer> {
    let b = t.backup.as_ref()?;
    Some(match t.backup_endpoint(services)? {
        Ok(ep) => decision(&ep, &service_name(&ep, services), key, probe),
        Err(e) => Offer {
            service: String::new(),
            model: b.model.trim().into(),
            sink: Sink::Nowhere,
            state: match e {
                EndpointError::Incomplete | EndpointError::NotText(_) => State::Incomplete,
                EndpointError::ServiceGone(_) => State::ServiceGone,
            },
        },
    })
}

/// Serveur choisi pour le tri, d'après les services.
pub fn triage(
    t: &TriageConfig,
    services: &[ServiceConfig],
    key: bool,
    probe: Option<&Probe>,
) -> Offer {
    match t.endpoint(services) {
        Ok(ep) => decision(&ep, &service_name(&ep, services), key, probe),
        Err(e) => Offer {
            service: String::new(),
            model: t.model.trim().into(),
            sink: Sink::Nowhere,
            state: match e {
                EndpointError::Incomplete | EndpointError::NotText(_) => State::Incomplete,
                EndpointError::ServiceGone(_) => State::ServiceGone,
            },
        },
    }
}

/// Serveur local injoignable que voxbridge lance avec l'assistant
/// (`startable` : modèle et llama.cpp trouvés sur cette machine).
pub fn on_demand(mut offer: Offer, ep: &DecisionEndpoint, startable: bool) -> Offer {
    if startable
        && matches!(offer.state, State::Unreachable(_))
        && crate::local_decision::managed_port(ep).is_some()
    {
        offer.state = State::OnDemand;
    }
    offer
}

/// Un serveur local sert d3-mini (sonde de l'adresse locale par défaut).
pub fn local_decision_found(probe: Option<&Probe>) -> bool {
    matches!(probe, Some(Probe::Answered(ids)) if ids.iter().any(|m| m == LOCAL_DECISION_MODEL))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gateway(url: &str, model: &str) -> TriageConfig {
        TriageConfig {
            enabled: true,
            service: None,
            protocol: TriageProtocol::Chat,
            base_url: url.into(),
            model: model.into(),
            threshold: 30,
            backup: None,
        }
    }

    #[test]
    fn gemini_text_states() {
        let listed = vec!["gemini-3.5-flash-lite".to_owned()];
        let ok = gemini_text("gemini-3.5-flash-lite", true, Some(&listed));
        assert_eq!(
            (ok.state.clone(), ok.sink.clone()),
            (State::Ready, Sink::Google)
        );
        let gone = gemini_text("gemini-1.0-pro", true, Some(&listed));
        assert_eq!(gone.state, State::NotListed);
        assert_eq!(gemini_text("x", true, None).state, State::ListUnknown);
        let nokey = gemini_text("gemini-3.5-flash-lite", false, Some(&listed));
        assert_eq!(nokey.state, State::NoKey);
        assert!(!State::ListUnknown.unavailable() && State::NoKey.unavailable());
    }

    fn mistral() -> Vec<ServiceConfig> {
        use crate::config::ServiceModel;
        let model = |id: &str, capability, refused| ServiceModel {
            id: id.into(),
            capability,
            aliases: vec![format!("{}-latest", id.trim_end_matches("-2512"))],
            refused,
            ..ServiceModel::default()
        };
        vec![ServiceConfig {
            id: "s1".into(),
            name: "Mistral".into(),
            protocol: TriageProtocol::Chat,
            base_url: "https://api.mistral.ai/v1".into(),
            models: vec![
                model("ministral-14b-2512", Capability::Text, false),
                model("mistral-small-2512", Capability::Text, true),
                model("codestral-2512", Capability::Unknown, false),
            ],
            keyless: false,
        }]
    }

    #[test]
    fn service_text_states() {
        let services = mistral();
        let s1 = Some("s1".to_owned());
        let offer = |model: &str, key: bool| text(model, s1.as_ref(), &services, key, None);
        let ok = offer("ministral-14b-2512", true);
        assert_eq!(
            (ok.service.as_str(), &ok.state, &ok.sink),
            (
                "Mistral",
                &State::Ready,
                &Sink::Remote("api.mistral.ai".into())
            )
        );
        // Un alias est le même modèle.
        assert_eq!(offer("ministral-14b-latest", true).state, State::Ready);
        assert_eq!(offer("ministral-14b-2512", false).state, State::NoKey);
        assert_eq!(offer("mistral-small-2512", true).state, State::Refused);
        assert_eq!(offer("codestral-2512", true).state, State::Unchecked);
        assert_eq!(offer("ministral-3b-2512", true).state, State::NotListed);
        assert_eq!(
            text(
                "ministral-14b-2512",
                Some(&"s9".into()),
                &services,
                true,
                None
            )
            .state,
            State::ServiceGone
        );
        assert_eq!(offer(" ", true).state, State::Incomplete);
        let system_one = vec![ServiceConfig {
            protocol: TriageProtocol::SystemOne,
            ..services[0].clone()
        }];
        assert_eq!(
            text("ministral-14b-2512", s1.as_ref(), &system_one, true, None).state,
            State::Incomplete
        );
        // Sans service : Gemini.
        let listed = vec!["gemini-3.5-flash-lite".to_owned()];
        let google = text(
            "gemini-3.5-flash-lite",
            None,
            &services,
            true,
            Some(&listed),
        );
        assert_eq!((google.state, google.sink), (State::Ready, Sink::Google));
    }

    #[test]
    fn a_text_model_that_cannot_serve_says_why() {
        let services = mistral();
        let s1 = Some("s1".to_owned());
        let listed = vec!["gemini-3.5-flash-lite".to_owned()];
        let google = |key: bool| text("gemini-3.5-flash-lite", None, &services, key, Some(&listed));
        let mistral = |model: &str, key: bool| text(model, s1.as_ref(), &services, key, None);
        assert_eq!(mistral("ministral-14b-2512", true).state, State::Ready);
        assert_eq!(mistral("ministral-14b-2512", false).state, State::NoKey);
        assert_eq!(mistral("mistral-small-2512", true).state, State::Refused);
        assert_eq!(mistral("ministral-3b-2512", true).state, State::NotListed);
        let gone = text(
            "ministral-14b-2512",
            Some(&"s9".into()),
            &services,
            true,
            None,
        );
        assert_eq!(gone.state, State::ServiceGone);
        assert_eq!(google(false).state, State::NoKey);
        assert_eq!(google(true).state, State::Ready);
    }

    #[test]
    fn triage_states() {
        let local = TriageConfig {
            enabled: true,
            ..TriageConfig::local()
        };
        let served = Probe::Answered(vec!["d3-mini".into()]);
        let ready = triage(&local, &[], false, Some(&served));
        assert_eq!((ready.state, ready.sink), (State::Ready, Sink::Local));
        assert_eq!(ready.service, tr!("common.this_computer"));
        assert_eq!(triage(&local, &[], false, None).state, State::Checking);
        let down = triage(
            &local,
            &[],
            false,
            Some(&Probe::Failed("connexion refusée".into())),
        );
        assert_eq!(down.state, State::Unreachable("connexion refusée".into()));
        let other = Probe::Answered(vec!["autre".into()]);
        assert_eq!(
            triage(&local, &[], false, Some(&other)).state,
            State::NotListed
        );

        let g = gateway("https://passerelle.exemple/v1", "decision");
        assert_eq!(triage(&g, &[], false, Some(&served)).state, State::NoKey);
        assert_eq!(triage(&g, &[], false, None).state, State::NoKey);
        let listed = Probe::Answered(vec!["decision".into()]);
        let ok = triage(&g, &[], true, Some(&listed));
        assert_eq!(ok.state, State::Ready);
        assert_eq!(ok.sink, Sink::Remote("passerelle.exemple".into()));

        // System One distant : pas de liste à lire, rien n'est vérifié de soi-même.
        let remote = TriageConfig {
            base_url: "https://api.exemple/v1".into(),
            ..local.clone()
        };
        assert!(!probed(&remote.endpoint(&[]).unwrap()));
        assert_eq!(triage(&remote, &[], false, None).state, State::Unchecked);
        // Incomplet : l'avertissement des réglages suffit.
        let empty = TriageConfig::gateway();
        assert_eq!(triage(&empty, &[], true, None).state, State::Incomplete);
    }

    #[test]
    fn a_service_names_the_offer_and_a_removed_one_is_kept_with_its_reason() {
        let services = vec![ServiceConfig {
            id: "s1".into(),
            name: "Passerelle".into(),
            protocol: TriageProtocol::Chat,
            base_url: "https://passerelle.exemple/v1".into(),
            models: Vec::new(),
            keyless: false,
        }];
        let t = TriageConfig {
            enabled: true,
            service: Some("s1".into()),
            model: "decision".into(),
            ..TriageConfig::local()
        };
        let listed = Probe::Answered(vec!["decision".into()]);
        let ok = triage(&t, &services, true, Some(&listed));
        assert_eq!(
            (ok.service.as_str(), ok.state),
            ("Passerelle", State::Ready)
        );
        let gone = triage(&t, &[], true, None);
        assert_eq!(gone.state, State::ServiceGone);
        // Secours local prêt : il prend le relais.
        let with_backup = TriageConfig {
            backup: Some(crate::config::DecisionRef {
                service: None,
                base_url: "http://127.0.0.1:8899/v1".into(),
                model: "d3-mini".into(),
                threshold: 30,
            }),
            ..t.clone()
        };
        let served = Probe::Answered(vec!["d3-mini".into()]);
        let b = triage_backup(&with_backup, &[], false, Some(&served)).unwrap();
        assert_eq!(
            (b.state.clone(), b.sink.clone()),
            (State::Ready, Sink::Local)
        );
        assert_eq!(triage_backup(&t, &[], false, None), None);
    }

    #[test]
    fn a_local_decision_server_is_found_only_when_it_serves_d3_mini() {
        assert!(local_decision_found(Some(&Probe::Answered(vec![
            "d3-mini".into()
        ]))));
        assert!(!local_decision_found(Some(&Probe::Answered(vec![
            "autre".into()
        ]))));
        assert!(!local_decision_found(Some(&Probe::Failed("refus".into()))));
        assert!(!local_decision_found(None));
        assert!(is_local("http://[::1]:8899/v1") && !is_local("https://exemple.org/v1"));
    }

    #[test]
    fn a_silent_local_d3_mini_is_started_with_the_assistant_when_it_can_be() {
        let ep = TriageConfig::local().endpoint(&[]).unwrap();
        let refused = Probe::Failed("connexion refusée".into());
        let silent = decision(&ep, "cette machine", true, Some(&refused));
        assert_eq!(on_demand(silent.clone(), &ep, true).state, State::OnDemand);
        assert!(!State::OnDemand.unavailable());
        // Fichiers absents : injoignable, comme avant.
        assert_eq!(on_demand(silent.clone(), &ep, false), silent);
        // Il répond : prêt, rien à lancer.
        let answered = Probe::Answered(vec!["d3-mini".into()]);
        let ready = decision(&ep, "cette machine", true, Some(&answered));
        assert_eq!(on_demand(ready, &ep, true).state, State::Ready);
        // Une passerelle muette n'est jamais lancée par voxbridge.
        let far = gateway("http://127.0.0.1:9000/v1", "nox-4b")
            .endpoint(&[])
            .unwrap();
        let far_offer = decision(&far, "x", true, Some(&refused));
        assert_eq!(on_demand(far_offer.clone(), &far, true), far_offer);
    }
}
