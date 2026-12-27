//! État d'un choix de modèle, d'après la configuration et ce qui a été
//! détecté (clés, listes de modèles). Un choix indisponible est gardé ; on dit
//! ce qui se passe en attendant. Les offres elles-mêmes sont dressées par
//! `catalog`.

use crate::config::Capability;
use crate::usages::{Sink, sink_of};

/// Modèle de décision mesuré, proposé quand un serveur local le sert.
pub const LOCAL_DECISION_MODEL: &str = "d3-mini";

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
    /// Rien ne se vérifie de soi-même (serveur distant sans liste lue).
    Unchecked,
    /// Adresse ou modèle à renseigner.
    Incomplete,
    /// Le service choisi n'est plus déclaré.
    ServiceGone,
    /// Le modèle fait autre chose (un modèle de voix choisi pour écouter…).
    WrongKind,
}

impl State {
    /// Le choix ne peut pas servir en l'état.
    pub fn unavailable(&self) -> bool {
        matches!(
            self,
            State::NoKey
                | State::NotListed
                | State::Refused
                | State::Incomplete
                | State::ServiceGone
                | State::WrongKind
        )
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_local_addresses_are_local() {
        assert!(is_local("http://127.0.0.1:8899/v1") && is_local("http://[::1]:8899/v1"));
        // L'adresse d'écoute que montre un serveur lancé ici.
        assert!(is_local("http://0.0.0.0:8080/v1") && is_local("http://[::]:8080/v1"));
        assert!(!is_local("https://exemple.org/v1"));
        assert!(!is_local("http://192.168.1.5:8080/v1"));
    }

    #[test]
    fn a_model_of_another_kind_cannot_serve() {
        let text = Capability::Text;
        assert_eq!(kind_state(text, text), State::Ready);
        let wrong = kind_state(Capability::Speech, text);
        assert!(wrong == State::WrongKind && wrong.unavailable());
        assert!(State::NoKey.unavailable() && !State::ListUnknown.unavailable());
    }
}
