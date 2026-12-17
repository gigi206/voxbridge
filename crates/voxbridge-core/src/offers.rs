//! Offres d'un usage et leur état, d'après la configuration et ce qui a été
//! détecté (clés, listes de modèles, sondes) : prête, clé absente, modèle
//! plus proposé, serveur injoignable… Un choix indisponible est gardé ; on
//! dit ce qui se passe en attendant. Les sondes ne transmettent jamais le
//! texte d'une conversation (liste des modèles du service).

use crate::config::{
    Capability, DecisionEndpoint, EndpointError, ServiceConfig, TriageConfig, TriageProtocol,
    text_endpoint,
};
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
            State::Refused => "refusé pour cette clé".into(),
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
                | State::Refused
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
        Some(m) if m.capability == Capability::Text => State::Ready,
        // Pas reconnu comme modèle de texte : rien ne le garantit.
        Some(_) => State::Unchecked,
    };
    Offer {
        service: s.name,
        model: ep.model,
        sink: sink_of(&s.base_url),
        state,
    }
}

/// « Google », ou le nom du service.
fn provider(offer: &Offer) -> &str {
    if offer.sink == Sink::Google {
        "Google"
    } else {
        &offer.service
    }
}

/// « modèle » (Google) ou « modèle » (Mistral), pour nommer un secours.
fn named(offer: &Offer) -> String {
    format!("« {} » ({})", offer.model, provider(offer))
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
        None if is_local(&ep.base_url) => "cette machine".into(),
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

/// Ce qui se passe quand le modèle de texte choisi ne peut pas servir,
/// comme au lancement (`crate::assistant` côté appli) : un modèle sans clé
/// ou dont le service a été retiré est écarté, et le secours le remplace ;
/// sans secours utilisable, l'assistant ne démarre pas. Un modèle refusé
/// pour la clé est essayé : son refus passe la main au secours pour la
/// session. Sur un modèle retiré, le secours ne prend pas le relais
/// (`voxbridge_gemini::assist` : quota, délai, réseau ou erreur du serveur).
pub fn text_consequence(choice: &Offer, backup: Option<&Offer>) -> Option<String> {
    // Gardé au lancement : clé trouvée et service présent.
    let kept = backup.filter(|b| {
        !matches!(
            b.state,
            State::NoKey | State::ServiceGone | State::Incomplete
        )
    });
    // Écarté au lancement : le secours le remplace, s'il est gardé.
    let dropped = |why: String| match kept {
        Some(b) if !b.state.unavailable() => format!(
            "Ton choix est gardé. {why} : le secours {} prend le relais.",
            named(b)
        ),
        Some(b) => format!(
            "Ton choix est gardé. {why}, et le secours {} ne peut pas servir non plus ({}) : \
             les demandes échoueront.",
            named(b),
            b.state.label()
        ),
        None => format!(
            "Ton choix est gardé. {why} et aucun secours ne peut servir : l'assistant ne \
             démarre pas."
        ),
    };
    match &choice.state {
        State::NoKey if choice.sink == Sink::Google && kept.is_none() => Some(
            "Clé Gemini absente : l'assistant ne démarre pas. Elle s'ajoute dans Options.".into(),
        ),
        State::NoKey if choice.sink == Sink::Google => Some(dropped("Clé Gemini absente".into())),
        State::NoKey => Some(dropped(format!(
            "La clé de {} n'est plus dans le trousseau",
            choice.service
        ))),
        State::ServiceGone => Some(dropped("Son service a été retiré des Options".into())),
        // Essayé : son refus passe la main au secours pour la session.
        State::Refused => Some(match kept.filter(|b| !b.state.unavailable()) {
            Some(b) => format!(
                "Ton choix est gardé. {} refuse ce modèle pour ta clé : le secours {} prend \
                 le relais.",
                choice.service,
                named(b)
            ),
            None => format!(
                "Ton choix est gardé. {} refuse ce modèle pour ta clé, et aucun secours ne peut \
                 servir : les demandes échoueront. Choisis-en un autre.",
                choice.service
            ),
        }),
        State::NotListed => Some(format!(
            "Ton choix est gardé, mais {} ne propose plus « {} » : les demandes \
             échoueront{}. Choisis-en un autre.",
            provider(choice),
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

/// Secours qui ne pourra pas servir, quand le modèle choisi, lui, sert.
pub fn text_backup_note(choice: &Offer, backup: &Offer) -> Option<String> {
    if choice.state.unavailable() {
        // Déjà dit par [`text_consequence`].
        return None;
    }
    match &backup.state {
        State::NoKey => Some(format!(
            "L'assistant marche avec {} seul ; ce secours ne servira qu'une fois la clé {} \
             ajoutée.",
            provider(choice),
            if backup.sink == Sink::Google {
                "Gemini".to_owned()
            } else {
                format!("de {}", backup.service)
            }
        )),
        State::ServiceGone => {
            Some("Le service de ce secours a été retiré des Options : il ne servira pas.".into())
        }
        State::Refused => Some(format!(
            "{} refuse ce secours pour ta clé : il ne servira pas.",
            backup.service
        )),
        State::NotListed => Some(format!(
            "{} ne propose plus ce secours : il ne servira pas.",
            provider(backup)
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

    fn mistral() -> Vec<ServiceConfig> {
        use crate::config::ServiceModel;
        let model = |id: &str, capability, refused| ServiceModel {
            id: id.into(),
            capability,
            aliases: vec![format!("{}-latest", id.trim_end_matches("-2512"))],
            refused,
            error: String::new(),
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
    fn a_text_model_that_cannot_serve_says_who_takes_over() {
        let services = mistral();
        let s1 = Some("s1".to_owned());
        let listed = vec!["gemini-3.5-flash-lite".to_owned()];
        let google = |key: bool| text("gemini-3.5-flash-lite", None, &services, key, Some(&listed));
        let mistral = |model: &str, key: bool| text(model, s1.as_ref(), &services, key, None);
        let ok = mistral("ministral-14b-2512", true);
        assert_eq!(text_consequence(&ok, Some(&google(true))), None);

        let nokey = mistral("ministral-14b-2512", false);
        assert_eq!(
            text_consequence(&nokey, Some(&google(true))).unwrap(),
            "Ton choix est gardé. La clé de Mistral n'est plus dans le trousseau : le secours \
             « gemini-3.5-flash-lite » (Google) prend le relais."
        );
        // Un secours sans clé n'en est pas un.
        assert_eq!(
            text_consequence(&nokey, Some(&google(false))).unwrap(),
            "Ton choix est gardé. La clé de Mistral n'est plus dans le trousseau et aucun \
             secours ne peut servir : l'assistant ne démarre pas."
        );
        // Secours gardé au lancement (clé trouvée) mais refusé : il démarre, et échoue.
        let refused = mistral("mistral-small-2512", true);
        assert_eq!(
            text_consequence(&nokey, Some(&refused)).unwrap(),
            "Ton choix est gardé. La clé de Mistral n'est plus dans le trousseau, et le secours \
             « mistral-small-2512 » (Mistral) ne peut pas servir non plus (refusé pour cette \
             clé) : les demandes échoueront."
        );
        let gone = text(
            "ministral-14b-2512",
            Some(&"s9".into()),
            &services,
            true,
            None,
        );
        assert!(
            text_consequence(&gone, None)
                .unwrap()
                .ends_with("aucun secours ne peut servir : l'assistant ne démarre pas.")
        );
        assert_eq!(
            text_consequence(&refused, Some(&ok)).unwrap(),
            "Ton choix est gardé. Mistral refuse ce modèle pour ta clé : le secours \
             « ministral-14b-2512 » (Mistral) prend le relais."
        );
        assert!(
            text_consequence(&refused, None)
                .unwrap()
                .contains("les demandes échoueront")
        );
        let unlisted = mistral("ministral-3b-2512", true);
        assert!(
            text_consequence(&unlisted, None)
                .unwrap()
                .contains("mais Mistral ne propose plus « ministral-3b-2512 »")
        );
        // Gemini sans clé, secours chez Mistral : il prend le relais.
        assert_eq!(
            text_consequence(&google(false), Some(&ok)).unwrap(),
            "Ton choix est gardé. Clé Gemini absente : le secours « ministral-14b-2512 » \
             (Mistral) prend le relais."
        );

        // Le secours seul ne sert pas, le choix si.
        assert_eq!(
            text_backup_note(&ok, &google(false)).unwrap(),
            "L'assistant marche avec Mistral seul ; ce secours ne servira qu'une fois la clé \
             Gemini ajoutée."
        );
        assert_eq!(
            text_backup_note(&google(true), &nokey).unwrap(),
            "L'assistant marche avec Google seul ; ce secours ne servira qu'une fois la clé de \
             Mistral ajoutée."
        );
        assert!(
            text_backup_note(&ok, &refused)
                .unwrap()
                .starts_with("Mistral refuse ce secours")
        );
        assert_eq!(text_backup_note(&ok, &google(true)), None);
        assert_eq!(text_backup_note(&nokey, &google(false)), None);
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
