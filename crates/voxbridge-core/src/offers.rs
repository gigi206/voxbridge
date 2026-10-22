//! Offres d'un usage et leur état, d'après la configuration et ce qui a été
//! détecté (clés, listes de modèles, sondes) : prête, clé absente, modèle
//! plus proposé, serveur injoignable… Un choix indisponible est gardé ; on
//! dit ce qui se passe en attendant. Les sondes ne transmettent jamais le
//! texte d'une conversation (liste des modèles du service).

use crate::config::{DecisionEndpoint, EndpointError, ServiceConfig, TriageConfig, TriageProtocol};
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
    Unreachable(String),
    Checking,
    /// Rien ne se vérifie de soi-même (serveur distant sans liste lue).
    Unchecked,
    /// Adresse ou modèle à renseigner.
    Incomplete,
    /// Le service choisi a été retiré des Options.
    ServiceGone,
    /// Rien ne répond, mais voxbridge lance le serveur avec l'assistant
    /// (`crate::local_decision`).
    OnDemand,
}

impl State {
    /// Libellé court, à côté du choix.
    pub fn label(&self) -> String {
        match self {
            State::Ready => "prêt".into(),
            State::NoKey => "clé absente".into(),
            State::ListUnknown => "liste des modèles pas encore lue".into(),
            State::NotListed => "modèle plus proposé par le service".into(),
            State::Unreachable(why) => format!("injoignable : {why}"),
            State::Checking => "vérification…".into(),
            State::Unchecked => "non vérifié".into(),
            State::Incomplete => "adresse ou modèle manquant".into(),
            State::ServiceGone => "service retiré des Options".into(),
            State::OnDemand => "lancé avec l'assistant".into(),
        }
    }

    /// Le choix ne peut pas servir en l'état.
    pub fn unavailable(&self) -> bool {
        matches!(
            self,
            State::NoKey
                | State::NotListed
                | State::Unreachable(_)
                | State::Incomplete
                | State::ServiceGone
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

/// Serveur local (localhost, 127.0.0.1, ::1).
pub fn is_local(base_url: &str) -> bool {
    sink_of(base_url) == Sink::Local
}

/// À sonder : serveur local, ou passerelle compatible OpenAI (qui liste ses
/// modèles) ; un serveur System One distant ne se sonde pas.
pub fn probed(ep: &DecisionEndpoint) -> bool {
    ep.protocol == TriageProtocol::Chat || is_local(&ep.base_url)
}

/// Nom affiché du service d'un serveur de décision.
pub fn service_name(ep: &DecisionEndpoint, services: &[ServiceConfig]) -> String {
    match ep
        .service
        .as_ref()
        .and_then(|id| services.iter().find(|s| &s.id == id))
    {
        Some(s) => s.name.clone(),
        None if is_local(&ep.base_url) => "cette machine".into(),
        None => ep.base_url.clone(),
    }
}

/// Serveur de décision ; `key` : clé trouvée (passerelle).
pub fn decision(ep: &DecisionEndpoint, service: &str, key: bool, probe: Option<&Probe>) -> Offer {
    let state = if ep.protocol == TriageProtocol::Chat && !key {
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

/// Ce qui se passe quand le modèle de texte choisi ne peut pas servir.
/// Le secours ne prend le relais que sur quota, délai, réseau ou erreur du
/// serveur (`voxbridge_gemini::assist`), pas sur un modèle retiré.
pub fn text_consequence(choice: &Offer, backup: Option<&Offer>) -> Option<String> {
    match &choice.state {
        State::NoKey => Some(
            "Clé Gemini absente : l'assistant ne démarre pas. Elle s'ajoute dans Options.".into(),
        ),
        State::NotListed => Some(format!(
            "Ton choix est gardé, mais Google ne propose plus « {} » : les demandes \
             échoueront{}. Choisis-en un autre.",
            choice.model,
            if backup.is_some() {
                " (le secours ne prend le relais que sur quota ou panne)"
            } else {
                ""
            }
        )),
        _ => None,
    }
}

/// Ce qui se passe quand le serveur du tri ne peut pas servir : le secours
/// prend le relais s'il le peut, sinon les répliques partent sans tri.
pub fn triage_consequence(choice: &Offer, backup: Option<&Offer>) -> Option<String> {
    let why = match &choice.state {
        State::Incomplete => return None,
        State::NoKey => "Aucune clé pour cette passerelle".to_owned(),
        State::ServiceGone => "Son service a été retiré des Options".to_owned(),
        State::NotListed => format!("Le serveur ne sert pas « {} »", choice.model),
        State::Unreachable(why) => format!("{} ne répond pas ({why})", choice.model),
        _ => return None,
    };
    Some(match backup.filter(|b| !b.state.unavailable()) {
        Some(b) => format!(
            "Ton choix est gardé. {why} : le secours « {} » prend le relais.",
            b.model
        ),
        None => {
            format!("Ton choix est gardé. {why} : les répliques partent sans tri en attendant.")
        }
    })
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
        assert_eq!(text_consequence(&ok, None), None);
        let gone = gemini_text("gemini-1.0-pro", true, Some(&listed));
        assert_eq!(gone.state, State::NotListed);
        let note = text_consequence(&gone, Some(&ok)).unwrap();
        assert!(
            note.contains("ne propose plus « gemini-1.0-pro »"),
            "{note}"
        );
        assert!(note.contains("que sur quota ou panne"));
        assert_eq!(gemini_text("x", true, None).state, State::ListUnknown);
        let nokey = gemini_text("gemini-3.5-flash-lite", false, Some(&listed));
        assert_eq!(nokey.state, State::NoKey);
        assert!(
            text_consequence(&nokey, None)
                .unwrap()
                .contains("ne démarre pas")
        );
        assert!(!State::ListUnknown.unavailable() && State::NoKey.unavailable());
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
        assert_eq!(ready.service, "cette machine");
        assert_eq!(triage(&local, &[], false, None).state, State::Checking);
        let down = triage(
            &local,
            &[],
            false,
            Some(&Probe::Failed("connexion refusée".into())),
        );
        assert_eq!(down.state, State::Unreachable("connexion refusée".into()));
        assert_eq!(
            triage_consequence(&down, None).unwrap(),
            "Ton choix est gardé. d3-mini ne répond pas (connexion refusée) : les répliques \
             partent sans tri en attendant."
        );
        let other = Probe::Answered(vec!["autre".into()]);
        assert_eq!(
            triage(&local, &[], false, Some(&other)).state,
            State::NotListed
        );

        let g = gateway("https://passerelle.exemple/v1", "decision");
        assert_eq!(triage(&g, &[], false, Some(&served)).state, State::NoKey);
        assert_eq!(
            triage_consequence(&triage(&g, &[], false, None), None).unwrap(),
            "Ton choix est gardé. Aucune clé pour cette passerelle : les répliques partent sans \
             tri en attendant."
        );
        let listed = Probe::Answered(vec!["decision".into()]);
        let ok = triage(&g, &[], true, Some(&listed));
        assert_eq!(ok.state, State::Ready);
        assert_eq!(ok.sink, Sink::Remote("passerelle.exemple".into()));
        assert_eq!(triage_consequence(&ok, None), None);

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
        assert_eq!(
            triage_consequence(&triage(&empty, &[], true, None), None),
            None
        );
    }

    #[test]
    fn a_service_names_the_offer_and_a_removed_one_is_kept_with_its_reason() {
        let services = vec![ServiceConfig {
            id: "s1".into(),
            name: "Passerelle".into(),
            protocol: TriageProtocol::Chat,
            base_url: "https://passerelle.exemple/v1".into(),
            models: Vec::new(),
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
        assert_eq!(
            triage_consequence(&gone, Some(&b)).unwrap(),
            "Ton choix est gardé. Son service a été retiré des Options : le secours « d3-mini » \
             prend le relais."
        );
        assert_eq!(triage_backup(&t, &[], false, None), None);
        assert_eq!(
            triage_consequence(&gone, None).unwrap(),
            "Ton choix est gardé. Son service a été retiré des Options : les répliques partent \
             sans tri en attendant."
        );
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
