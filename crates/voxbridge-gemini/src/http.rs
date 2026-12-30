//! Ce que partagent les appels à l'API : la connexion, le message d'erreur,
//! le texte d'une réponse, la réflexion réduite au minimum.

use std::time::Duration;

use serde_json::{Value, json};
use voxbridge_core::i18n::tr;
use voxbridge_core::offers;
pub use voxbridge_fetch::{network_cause, read_cause};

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
        // La clé suivrait une redirection.
        .max_redirects(0)
        .build()
        .into()
}

/// Réponse d'un service au plus (audio d'un long passage compris) : au-delà,
/// elle ne peut être que fausse, et la mémoire s'épuiserait.
pub const MAX_ANSWER: u64 = 64 * 1024 * 1024;

/// Message d'un objet `error` de l'API, sinon l'objet entier.
pub(crate) fn error_message(error: &Value) -> String {
    error["message"]
        .as_str()
        .map_or_else(|| error.to_string(), str::to_owned)
}

/// Message d'une réponse refusée, entier : `{error: {message}}` (Gemini,
/// OpenAI, LiteLLM), `{error}` ou `{message}` (Mistral).
pub fn refusal_message(body: &str) -> Option<String> {
    let v = serde_json::from_str::<Value>(body).ok()?;
    let e = &v["error"];
    [e, &e["message"], &v["message"]]
        .into_iter()
        .find_map(Value::as_str)
        .map(str::to_owned)
}

/// Message du corps d'une réponse refusée, sinon son début.
pub(crate) fn body_error(body: &str) -> String {
    refusal_message(body).unwrap_or_else(|| body.chars().take(300).collect())
}

/// Longueur montrée d'un message de service.
const SHORT: usize = 160;

/// `message` tel que l'écran le montre : sur une ligne, et coupé.
pub fn short(message: &str) -> String {
    let line = message.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= SHORT {
        return line;
    }
    line.chars().take(SHORT - 1).chain(['…']).collect()
}

/// [`short`] d'un refus, dont le service peut ne rien dire (corps vide).
pub fn reason(message: &str) -> String {
    let said = short(message);
    if said.is_empty() {
        return tr!("gemini_tts.error_without_details").to_owned();
    }
    said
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

/// Ce refus HTTP 400 vise la clé (fausse, effacée ou expirée), pas la demande.
/// Google donne la raison `API_KEY_INVALID` (`google/api/error_reason.proto`) ;
/// sans elle, le message commence par la clé.
pub(crate) fn key_refused(body: &str) -> bool {
    let detailed = serde_json::from_str::<Value>(body).is_ok_and(|v| {
        v["error"]["details"]
            .as_array()
            .is_some_and(|details| details.iter().any(|d| d["reason"] == "API_KEY_INVALID"))
    });
    detailed
        || body_error(body)
            .to_ascii_lowercase()
            .starts_with("api key ")
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::net::TcpListener;

    use super::*;

    /// Un serveur qui redirige sa première demande vers un second, dont
    /// l'écoute est rendue : son adresse, et cette écoute.
    pub(crate) fn redirecting() -> (String, TcpListener) {
        let first = TcpListener::bind("127.0.0.1:0").unwrap();
        let second = TcpListener::bind("127.0.0.1:0").unwrap();
        second.set_nonblocking(true).unwrap();
        let url = format!("http://{}/m", first.local_addr().unwrap());
        let to = second.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut stream, _) = first.accept().unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            while lines.next().is_some_and(|l| l.is_ok_and(|l| !l.is_empty())) {}
            write!(
                stream,
                "HTTP/1.1 302 Found\r\nLocation: http://{to}/m\r\nContent-Length: 0\r\n\r\n"
            )
            .unwrap();
            // Raccrocher sur un corps pas encore lu ferait perdre la réponse.
            while lines.next().is_some_and(|l| l.is_ok()) {}
        });
        (url, second)
    }

    /// La clé est dans un en-tête qu'une redirection emporterait.
    #[test]
    fn a_redirection_is_not_followed() {
        let (url, second) = redirecting();
        let answer = agent().get(&url).header("x-goog-api-key", "clé").call();
        assert_eq!(answer.unwrap().status(), 302);
        assert!(second.accept().is_err(), "rien n'est parti ailleurs");
    }

    #[test]
    fn error_message_is_extracted_or_the_body_kept() {
        let body =
            r#"{"error":{"code":400,"message":"API key not valid.","status":"INVALID_ARGUMENT"}}"#;
        assert_eq!(body_error(body), "API key not valid.");
        assert_eq!(body_error("pas du JSON"), "pas du JSON");
        assert_eq!(body_error("{}"), "{}");
        assert_eq!(body_error(r#"{"error":"non"}"#), "non");
        assert_eq!(body_error(r#"{"message":"Unauthorized"}"#), "Unauthorized");
        assert!(key_refused(body));
        assert!(key_refused(
            r#"{"error":{"message":"non","details":[{"@type":"type.googleapis.com/google.rpc.ErrorInfo","reason":"API_KEY_INVALID","domain":"googleapis.com"}]}}"#
        ));
        assert!(!key_refused(r#"{"error":{"message":"bad request"}}"#));
    }

    /// Un service bavard ne remplit pas l'écran ; son message entier sert
    /// encore à reconnaître un refus.
    #[test]
    fn a_long_message_is_cut_only_where_it_is_shown() {
        let long = format!("{}\n response_format", "mot ".repeat(1_000));
        let e = crate::text::TextError::Http {
            status: 400,
            message: long.clone(),
        };
        let shown = e.to_string();
        assert!(
            !shown.contains('\n') && shown.chars().count() < 200,
            "{shown}"
        );
        assert!(shown.ends_with('…'));
        assert!(matches!(&e, crate::text::TextError::Http { message, .. } if *message == long));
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
