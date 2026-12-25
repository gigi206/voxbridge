//! Textes communs des erreurs et des avis de Gemini, dans la langue de
//! l'interface (le français pour la ligne de commande et les essais).

use std::fmt::Display;
use std::time::Duration;

use tokio_tungstenite::tungstenite;
use voxbridge_core::i18n::{colon, net_reason, number, seconds, tr};

use crate::http::{reason, short};

/// « refus HTTP 403 : … ».
pub(crate) fn http_refusal(status: u16, message: &str) -> String {
    let message = reason(message);
    tr!("gemini_wording.http_refusal")
}

/// « erreur du service : … ».
pub(crate) fn service_error(message: &str) -> String {
    let message = reason(message);
    tr!("gemini_wording.service_error")
}

pub(crate) fn unexpected(e: &dyn Display) -> String {
    let e = short(&e.to_string());
    tr!("gemini_wording.unexpected_answer")
}

/// Événement du flux illisible.
pub(crate) fn event(e: &dyn Display) -> String {
    tr!("gemini_wording.event")
}

/// « pas de réponse en 2 s » (décimales seulement si la durée en a).
pub(crate) fn no_answer_in(limit: Duration) -> String {
    let after = after(limit);
    tr!("common.no_answer_within")
}

/// Pas de réponse à une étape de l'ouverture (connexion, setup).
pub(crate) fn no_answer_when(connecting: bool, limit: Duration) -> String {
    let after = after(limit);
    match connecting {
        true => tr!("gemini_wording.no_answer_when_connecting_within"),
        false => tr!("gemini_wording.no_answer_to_the_setup_within"),
    }
}

fn after(limit: Duration) -> String {
    let secs = limit.as_secs_f64();
    seconds(secs, usize::from(secs.fract() != 0.0))
}

pub(crate) fn sending_setup(e: &dyn Display) -> String {
    tr!("gemini_wording.sending_the_setup")
}

/// « connexion fermée » (phrase entière).
pub(crate) fn connection_closed() -> String {
    tr!("gemini_wording.connection_closed").to_owned()
}

/// Ce qui est arrivé à la connexion, à mettre après « connexion » (voir
/// [`connection_lost`]) : « fermée ».
pub(crate) fn closed() -> String {
    tr!("gemini_wording.closed").to_owned()
}

/// « fermée par Google (1008 …) ».
pub(crate) fn closed_by_google(detail: Option<String>) -> String {
    match detail {
        None => tr!("gemini_wording.closed_by_google").to_owned(),
        Some(d) => tr!("gemini_wording.closed_by_google_2"),
    }
}

/// Connexion ouverte qui s'arrête sur une erreur, à mettre après
/// « connexion » : « perdue », et pourquoi quand cela dit autre chose.
pub(crate) fn lost_by(e: &tungstenite::Error) -> String {
    use std::io::ErrorKind as Kind;
    match e {
        tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed => closed(),
        tungstenite::Error::Io(e)
            if !matches!(
                e.kind(),
                Kind::ConnectionReset
                    | Kind::ConnectionAborted
                    | Kind::BrokenPipe
                    | Kind::UnexpectedEof
            ) =>
        {
            let cause = net_reason(e);
            tr!("gemini_wording.lost_because")
        }
        _ => tr!("gemini_wording.lost").to_owned(),
    }
}

/// « perdue pendant l'envoi ».
pub(crate) fn lost_while_sending() -> String {
    tr!("gemini_wording.lost_while_sending").to_owned()
}

/// « Gemini : … ».
pub(crate) fn gemini(e: &dyn Display) -> String {
    format!("Gemini{}{e}", colon())
}

/// La liste de mots n'est pas acceptée : la dictée continue sans elle.
pub(crate) fn words_refused() -> String {
    tr!("gemini_wording.words_refused").to_owned()
}

/// « Gemini : connexion fermée par Google ».
pub(crate) fn connection_lost(reason: &str) -> String {
    tr!("gemini_wording.gemini_connection")
}

/// « Gemini : connexion fermée par Google ; reconnexion ».
pub(crate) fn connection_lost_reconnecting(reason: &str) -> String {
    tr!("gemini_wording.gemini_connection_reconnecting")
}

/// « Gemini : … ; nouvel essai dans 4 s ».
pub(crate) fn retry_in(e: &dyn Display, wait: Duration) -> String {
    let after = after(wait);
    tr!("gemini_wording.gemini_retrying_in")
}

/// Secondes de parole perdues, arrondies (« 5 s »).
pub(crate) fn speech_lost(secs: f64) -> String {
    let n = number(secs, 0);
    tr!("gemini_wording.gemini_s_of_speech_lost_outage")
}

/// Un tour resté sans texte.
pub(crate) fn no_text(secs: f64) -> String {
    let n = number(secs, 0);
    tr!("gemini_wording.gemini_no_text_for_s_of_speech")
}

/// Aucune réponse depuis le début du tour ; puis reconnexion (`wait` : `None`)
/// ou nouvel essai plus tard.
pub(crate) fn stalled_turn(stall: Duration, wait: Option<Duration>) -> String {
    let stall = after(stall);
    match wait.map(after) {
        None => tr!("gemini_wording.gemini_no_answer_after_the_turn"),
        Some(w) => tr!("gemini_wording.gemini_no_answer_after_the_turn_2"),
    }
}

/// L'entrée revient après un silence comblé.
pub(crate) fn input_back() -> String {
    tr!("common.input_back").to_owned()
}
