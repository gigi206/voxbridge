//! Ce que partagent les appels à l'API : la connexion, le message d'erreur,
//! le texte d'une réponse, la réflexion réduite au minimum.

use std::time::Duration;

use serde_json::{Value, json};
use voxbridge_core::i18n::{net_reason, tr};
use voxbridge_core::offers;

/// Délai de connexion et de réponse ; la réponse elle-même (un flux audio,
/// par exemple) peut durer plusieurs minutes.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(30);
const BODY_TIMEOUT: Duration = Duration::from_secs(600);

/// Une requête vers cette machine ne passe pas par le proxy de
/// l'environnement, qui ne l'atteindrait pas.
pub fn direct_if_local<B>(request: ureq::RequestBuilder<B>, url: &str) -> ureq::RequestBuilder<B> {
    if offers::is_local(url) {
        request.config().proxy(None).build()
    } else {
        request
    }
}

pub(crate) fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .timeout_recv_response(Some(RESPONSE_TIMEOUT))
        .timeout_recv_body(Some(BODY_TIMEOUT))
        // Les erreurs HTTP sont lues (message de quota) au lieu d'être levées.
        .http_status_as_error(false)
        .build()
        .into()
}

/// Pourquoi la requête n'a pas abouti, en clair (le texte du système pour
/// les causes rares).
pub fn network_cause(e: &ureq::Error) -> String {
    match e {
        ureq::Error::Io(e) => net_reason(e),
        ureq::Error::Timeout(_) => tr!("i18n.no_answer").into(),
        ureq::Error::HostNotFound => tr!("i18n.host_not_found").into(),
        ureq::Error::ConnectionFailed => tr!("i18n.connection_refused").into(),
        ureq::Error::BodyExceedsLimit(_) => tr!("i18n.answer_too_large").into(),
        e => tr!("i18n.network_error"),
    }
}

/// Réponse d'un service au plus (audio d'un long passage compris) : au-delà,
/// elle ne peut être que fausse, et la mémoire s'épuiserait.
pub const MAX_ANSWER: u64 = 64 * 1024 * 1024;

/// Comme [`network_cause`], pour une erreur de lecture du corps : celle de
/// la bibliothèque HTTP y arrive enveloppée.
pub fn read_cause(e: &std::io::Error) -> String {
    match e.get_ref().and_then(|i| i.downcast_ref::<ureq::Error>()) {
        Some(inner) => network_cause(inner),
        None => net_reason(e),
    }
}

/// Message d'un objet `error` de l'API, sinon l'objet entier.
pub(crate) fn error_message(error: &Value) -> String {
    error["message"]
        .as_str()
        .map_or_else(|| error.to_string(), str::to_owned)
}

/// Message d'erreur du corps d'une réponse refusée, sinon son début.
pub(crate) fn body_error(body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .map(|v| error_message(&v["error"]))
        .filter(|m| m != "null")
        .unwrap_or_else(|| body.chars().take(300).collect())
}

/// Texte d'une réponse ou d'un événement du flux, réflexion exclue ; `None`
/// sans aucune partie de réponse.
pub(crate) fn answer_text(v: &Value) -> Option<String> {
    let parts = v.pointer("/candidates/0/content/parts")?.as_array()?;
    Some(
        parts
            .iter()
            .filter(|p| p["thought"] != json!(true))
            .filter_map(|p| p["text"].as_str())
            .collect(),
    )
}

/// Réflexion au minimum dans `generation`, si demandé.
pub(crate) fn limit_thinking(generation: &mut Value, minimal: bool) {
    if minimal {
        generation["thinkingConfig"] = json!({ "thinkingLevel": "minimal" });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_message_is_extracted_or_the_body_kept() {
        let body =
            r#"{"error":{"code":400,"message":"API key not valid.","status":"INVALID_ARGUMENT"}}"#;
        assert_eq!(body_error(body), "API key not valid.");
        assert_eq!(body_error("pas du JSON"), "pas du JSON");
        assert_eq!(body_error("{}"), "{}");
    }

    #[test]
    fn thought_parts_are_left_out() {
        let v = json!({"candidates": [{"content": {"parts": [
            {"text": "réflexion", "thought": true},
            {"text": "réponse"},
        ]}}]});
        assert_eq!(answer_text(&v).as_deref(), Some("réponse"));
        assert_eq!(answer_text(&json!({})), None);
    }
}
