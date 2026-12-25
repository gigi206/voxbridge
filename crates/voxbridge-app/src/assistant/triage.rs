//! Tri du mode auto : client du modèle de décision (API System One, une
//! question oui/non par réplique). Deux protocoles, comme le garde opencode :
//! - System One direct (`llama-server`) : `POST <adresse>/systemone` ;
//! - passerelle compatible OpenAI (LiteLLM) : `POST <adresse>/chat/completions`,
//!   la requête {state, questions} en JSON dans le message, la réponse en
//!   JSON dans `choices[0].message.content`.
//!
//! Une redirection est refusée : une passerelle mal adressée renvoie sa page
//! de connexion (vu le 2026-10-22).

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::{Map, Value, json};
use voxbridge_core::assistant::{TRIAGE_INSTRUCTIONS, TRIAGE_QUESTION};
use voxbridge_core::calibration::{self, Calibration};
use voxbridge_core::config::{DecisionEndpoint, TriageProtocol};
use voxbridge_core::local_decision;
use voxbridge_gemini::assist::{MAX_COMPLETION_TOKENS, MAX_TOKENS, wants_completion_tokens};

use crate::i18n::tr;
use crate::llama;
use crate::secrets::{KeyId, KeyRead, key_for};
use crate::services::http::{Answer, Client, Failure};

/// Délai d'un verdict, requête entière : au-delà, la réplique part comme sans
/// tri (mesuré : 0,14 s en local, 0,34 s par la passerelle). Provisoire.
pub const TRIAGE_TIMEOUT: Duration = Duration::from_secs(2);

/// Phrase d'essai (« Tester », découverte) : à garder. Jamais le texte d'une
/// conversation.
pub const SAMPLE: &str =
    "Nouvelle réplique, de Interlocuteur : « La tour Eiffel mesure cinq cents mètres. »";

/// Longueur maximale de la réponse à la phrase d'essai : la réponse System
/// One tient en quelques dizaines de jetons ; un modèle de texte peut ne
/// plus s'arrêter (ministral-8b : plus de 15 s sans limite).
pub(crate) const DISCOVER_MAX_TOKENS: u32 = 256;

/// Modèle de décision d'une session.
pub struct TriageClient {
    http: Client,
    url: String,
    server: DecisionEndpoint,
    /// Longueur maximale de la réponse d'une passerelle (découverte).
    max_tokens: Option<u32>,
    /// Port du serveur du tri de cette machine : à qui il est, avant d'y
    /// envoyer des répliques.
    port: Option<u16>,
}

impl TriageClient {
    pub fn new(cfg: &DecisionEndpoint, key: Option<String>) -> Self {
        Self::with_limits(cfg, key, TRIAGE_TIMEOUT, None)
    }

    /// Délai de la requête entière et longueur de la réponse : la découverte
    /// attend plus longtemps une réponse plus courte.
    pub(crate) fn with_limits(
        cfg: &DecisionEndpoint,
        key: Option<String>,
        timeout: Duration,
        max_tokens: Option<u32>,
    ) -> Self {
        let base = cfg.base_url.trim().trim_end_matches('/');
        let url = match cfg.protocol {
            TriageProtocol::SystemOne => format!("{base}/systemone"),
            TriageProtocol::Chat => format!("{base}/chat/completions"),
            TriageProtocol::Anthropic => format!("{base}/messages"),
        };
        let port = local_decision::managed_port(cfg);
        // Un port géré n'est vérifié qu'en IPv4 : « localhost » pourrait
        // mener à un autre programme à l'écoute en `::1`.
        let url = match port {
            Some(port) => format!("http://127.0.0.1:{port}/v1/systemone"),
            None => url,
        };
        let key = key.or_else(|| port.and_then(llama::port::key_for));
        Self {
            http: Client::new(cfg.protocol, key, timeout),
            url,
            server: DecisionEndpoint {
                model: cfg.model.trim().to_owned(),
                ..cfg.clone()
            },
            max_tokens,
            port,
        }
    }

    /// La réplique de probabilité `p` est gardée.
    pub fn keeps(&self, p: f64) -> bool {
        self.server.keeps(p)
    }

    /// Probabilité que la réplique (`state`, texte de
    /// [`voxbridge_core::assistant::TriageItem`]) mérite une demande.
    pub fn judge(&self, state: &str) -> Result<f64, String> {
        self.verdict(state).map_err(|e| e.to_string())
    }

    pub(crate) fn verdict(&self, state: &str) -> Result<f64, Verdict> {
        if let Some(port) = self.port
            && !llama::port::may_receive(port, || self.ask(&probe()).is_ok())
        {
            let why = tr!("assistant_triage.something_else_listens_on_port");
            return Err(Verdict::Service(Failure::Other(why)));
        }
        self.ask(state)
    }

    fn ask(&self, state: &str) -> Result<f64, Verdict> {
        let mut body = request_body(self.server.protocol, &self.server.model, state);
        let limit = self
            .max_tokens
            .filter(|_| self.server.protocol == TriageProtocol::Chat);
        if let Some(n) = limit {
            body[MAX_TOKENS] = json!(n);
        }
        let mut answer = self.send(&body);
        if let (Err(Failure::Rejected(why)), Some(n)) = (&answer, limit)
            && wants_completion_tokens(why)
        {
            body.as_object_mut().map(|b| b.remove(MAX_TOKENS));
            body[MAX_COMPLETION_TOKENS] = json!(n);
            answer = self.send(&body);
        }
        let text = answer.map_err(Verdict::Service)?;
        parse(self.server.protocol, &text).map_err(|why| {
            Verdict::Answer(match why {
                Unreadable::Refused(said) => Unreadable::Refused(self.http.error_message(&said)),
                other => other,
            })
        })
    }

    fn send(&self, body: &Value) -> Result<String, Failure> {
        self.http
            .post(&self.url, "application/json", body.to_string().as_bytes())
            .and_then(Answer::text)
    }
}

/// Clé à envoyer à un serveur du tri (`Ok(None)` : aucune), lue par `keys` ;
/// `Err` : pourquoi rien ne doit lui être envoyé. Celle de son service ; une
/// passerelle donnée à la main (commande) prend celle du trousseau, sinon de la
/// variable. Sans clé, une passerelle refuserait, et le texte des répliques ne
/// lui est pas envoyé pour rien. La clé d'un serveur System One est facultative
/// : il s'en passe si elle n'existe pas, pas si le trousseau ne se lit pas.
pub fn server_key(server: &DecisionEndpoint, keys: impl Fn(&KeyId) -> KeyRead) -> KeyRead {
    let system_one = server.protocol == TriageProtocol::SystemOne;
    let id = match &server.service {
        _ if server.keyless => return Ok(None),
        Some(id) => KeyId::Service(id.clone()),
        None if system_one => return Ok(None),
        None => KeyId::Triage,
    };
    match keys(&id) {
        Ok(None) if system_one => Ok(None),
        read => key_for(&server.model, false, || read).map(Some),
    }
}

/// Question sans rien de personnel, pour reconnaître un serveur du tri.
fn probe() -> String {
    voxbridge_core::assistant::triage_text(&[], "A", "Hello.")
}

/// Pas de verdict : le service n'a pas répondu, ou sa réponse n'en est pas un.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Verdict {
    Service(Failure),
    Answer(Unreadable),
}

impl std::fmt::Display for Verdict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Verdict::Service(e) => e.fmt(f),
            Verdict::Answer(e) => e.fmt(f),
        }
    }
}

/// Réponse qui ne donne pas de probabilité.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Unreadable {
    /// Pas du JSON, ou pas la forme du protocole.
    Malformed,
    /// Le modèle répond en texte libre : un modèle de texte, pas de décision.
    Prose,
    /// Le serveur refuse la question (raison).
    Refused(String),
}

impl std::fmt::Display for Unreadable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unreadable::Malformed => f.write_str(tr!("assistant_triage.unreadable_answer")),
            Unreadable::Prose => f.write_str(tr!(
                "assistant_triage.answer_without_a_probability_text_model"
            )),
            Unreadable::Refused(why) => write!(
                f,
                "{}{}{why}",
                tr!("assistant_triage.question_refused"),
                crate::i18n::colon()
            ),
        }
    }
}

/// Réglage automatique du seuil (`voxbridge_core::calibration`) : le jeu
/// d'essai jugé par le modèle, un appel par réplique ; `progress(faites,
/// total)` après chacune. Le premier échec arrête tout.
pub fn calibrate(
    ep: &DecisionEndpoint,
    key: Option<String>,
    progress: &mut dyn FnMut(usize, usize),
    cancel: &AtomicBool,
) -> Result<Calibration, String> {
    let samples = calibration::samples();
    let client = TriageClient::new(ep, key);
    let mut scores = Vec::with_capacity(samples.len());
    for (i, sample) in samples.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Err(tr!("assistant_triage.tuning_interrupted").into());
        }
        let p = client.judge(&sample.state).map_err(|e| {
            let n = i + 1;
            tr!("assistant_triage.test_sentence")
        })?;
        scores.push(p);
        progress(i + 1, samples.len());
    }
    Ok(calibration::calibrate(&samples, &scores))
}

fn request_body(protocol: TriageProtocol, model: &str, state: &str) -> Value {
    let mut questions = Map::new();
    questions.insert(
        TRIAGE_QUESTION.into(),
        json!({"type": "noul", "instructions": TRIAGE_INSTRUCTIONS}),
    );
    match protocol {
        TriageProtocol::SystemOne => {
            json!({"model": model, "state": state, "questions": questions})
        }
        TriageProtocol::Chat => {
            let payload = json!({"state": state, "questions": questions});
            json!({"model": model, "messages": [{"role": "user", "content": payload.to_string()}]})
        }
        // Modèles de texte seulement : la phrase d'essai, sans question.
        TriageProtocol::Anthropic => json!({
            "model": model,
            "max_tokens": DISCOVER_MAX_TOKENS,
            "messages": [{"role": "user", "content": state}],
        }),
    }
}

fn parse(protocol: TriageProtocol, text: &str) -> Result<f64, Unreadable> {
    let body: Value = serde_json::from_str(text).map_err(|_| Unreadable::Malformed)?;
    let answers = match protocol {
        TriageProtocol::SystemOne => body,
        TriageProtocol::Chat => {
            // Contenu en texte, ou en parts [{type: "text", text}] selon la passerelle.
            let content = match &body["choices"][0]["message"]["content"] {
                Value::String(s) => s.clone(),
                Value::Array(parts) => parts
                    .iter()
                    .filter(|p| p["type"] == "text")
                    .filter_map(|p| p["text"].as_str())
                    .collect(),
                // Modèle qui a tout dépensé en réflexion : il a répondu.
                Value::Null if body["choices"][0]["message"].is_object() => String::new(),
                _ => return Err(Unreadable::Malformed),
            };
            serde_json::from_str(&content).map_err(|_| Unreadable::Prose)?
        }
        TriageProtocol::Anthropic if body["content"].is_array() => {
            return Err(Unreadable::Prose);
        }
        TriageProtocol::Anthropic => return Err(Unreadable::Malformed),
    };
    let answer = &answers["answers"][TRIAGE_QUESTION];
    if let Some(e) = answer.get("error").filter(|e| !e.is_null()) {
        return Err(Unreadable::Refused(e.to_string()));
    }
    answer["noul"]
        .as_f64()
        .filter(|p| (0.0..=1.0).contains(p))
        .ok_or(Unreadable::Prose)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::http::testing::{self, http};
    use std::sync::mpsc;
    use std::time::Duration;

    fn local(url: &str) -> DecisionEndpoint {
        llama::port::trust(url);
        voxbridge_core::config::TriageConfig {
            base_url: url.into(),
            ..voxbridge_core::config::TriageConfig::local()
        }
        .endpoint(&[])
        .unwrap()
    }

    /// Faux service de plusieurs réponses, une par connexion, dans l'ordre.
    fn serve_seq(responses: Vec<Vec<u8>>) -> String {
        testing::serve(responses).0
    }

    /// Faux service d'une réponse ; rend les requêtes reçues (en-têtes, ligne
    /// vide, corps).
    fn serve(response: Vec<u8>, delay: Duration) -> (String, mpsc::Receiver<String>) {
        let (url, received) = testing::serve_after(vec![response], delay);
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for r in received {
                let _ = tx.send(format!("{}\n{}", r.head, r.body_text()));
            }
        });
        (url, rx)
    }

    #[test]
    fn calibration_asks_every_sample_and_stops_at_the_first_failure() {
        let n = calibration::samples().len();
        let answer = http(
            "200 OK",
            "connection: close\r\n",
            r#"{"answers":{"monde_en":{"noul":0.5}}}"#,
        );
        let url = serve_seq(vec![answer.clone(); n]);
        let ep = local(&url);
        let mut seen = 0;
        let c = calibrate(
            &ep,
            None,
            &mut |done, _| seen = done,
            &AtomicBool::new(false),
        )
        .unwrap();
        // Tout à 0,5 : seuil 0,35, aucune courante écartée.
        assert_eq!((seen, c.threshold, c.ordinary_skipped), (n, 35, 0));
        assert!(c.weak());
        let url = serve_seq(vec![answer, http("500 Internal Server Error", "", "panne")]);
        let e = calibrate(&local(&url), None, &mut |_, _| {}, &AtomicBool::new(false)).unwrap_err();
        assert!(e.starts_with("phrase d'essai 2\u{a0}: HTTP 500"), "{e}");
        assert_eq!(
            calibrate(&ep, None, &mut |_, _| {}, &AtomicBool::new(true)),
            Err("réglage interrompu".to_owned())
        );
    }

    /// Serveur réel (`VOXBRIDGE_TEST_DECISION_URL`, `VOXBRIDGE_TEST_DECISION_MODEL`,
    /// `VOXBRIDGE_TEST_DECISION_CHAT=1` pour une passerelle, clé
    /// `VOXBRIDGE_TRIAGE_API_KEY`) : `cargo test -- --ignored calibration_on_a_real_server`.
    #[test]
    #[ignore]
    fn calibration_on_a_real_server() {
        let ep = DecisionEndpoint {
            protocol: if std::env::var("VOXBRIDGE_TEST_DECISION_CHAT").is_ok() {
                TriageProtocol::Chat
            } else {
                TriageProtocol::SystemOne
            },
            base_url: std::env::var("VOXBRIDGE_TEST_DECISION_URL").expect("adresse"),
            model: std::env::var("VOXBRIDGE_TEST_DECISION_MODEL").expect("modèle"),
            threshold: 30,
            service: None,
            keyless: false,
        };
        let key = std::env::var("VOXBRIDGE_TRIAGE_API_KEY").ok();
        let c = calibrate(&ep, key, &mut |_, _| {}, &AtomicBool::new(false)).unwrap();
        println!(
            "{} : seuil {} ; courantes écartées {}/{} ; perdues {}",
            ep.model, c.threshold, c.ordinary_skipped, c.ordinary, c.lost
        );
    }

    #[test]
    fn requests_follow_both_protocols() {
        let q = json!({"monde_en": {"type": "noul", "instructions": TRIAGE_INSTRUCTIONS}});
        assert_eq!(
            request_body(TriageProtocol::SystemOne, "d3-mini", "Réplique « x »"),
            json!({"model": "d3-mini", "state": "Réplique « x »", "questions": q})
        );
        let chat = request_body(TriageProtocol::Chat, "nox-4b", "Réplique « x »");
        assert_eq!(chat["model"], "nox-4b");
        assert_eq!(chat["messages"][0]["role"], "user");
        let content = chat["messages"][0]["content"].as_str().unwrap();
        // Texte non échappé, comme les essais.
        assert!(content.contains("Réplique « x »"));
        assert_eq!(
            serde_json::from_str::<Value>(content).unwrap(),
            json!({"state": "Réplique « x »", "questions": q})
        );
    }

    #[test]
    fn answers_are_read_from_both_protocols() {
        let one =
            r#"{"model":"d3-mini","answers":{"monde_en":{"type":"noul","noul":0.78}},"usage":{}}"#;
        assert_eq!(parse(TriageProtocol::SystemOne, one), Ok(0.78));
        let inner = r#"{"model": "Decision-2.0-Nox-4B", "answers": {"monde_en": {"type": "noul", "noul": 0.56}}}"#;
        let chat = json!({"choices": [{"message": {"content": inner}}]}).to_string();
        assert_eq!(parse(TriageProtocol::Chat, &chat), Ok(0.56));
        let parts = json!({"choices": [{"message": {"content": [
            {"type": "reasoning", "text": "ignoré"}, {"type": "text", "text": inner}]}}]});
        assert_eq!(parse(TriageProtocol::Chat, &parts.to_string()), Ok(0.56));
        let refused = r#"{"answers":{"monde_en":{"error":"max_length_exceeded"}}}"#;
        assert_eq!(
            parse(TriageProtocol::SystemOne, refused),
            Err(Unreadable::Refused("\"max_length_exceeded\"".into()))
        );
        assert_eq!(
            parse(TriageProtocol::SystemOne, r#"{"answers":{}}"#),
            Err(Unreadable::Prose)
        );
        assert_eq!(
            parse(TriageProtocol::Chat, r#"{"choices":[]}"#),
            Err(Unreadable::Malformed)
        );
        assert_eq!(
            parse(TriageProtocol::SystemOne, "<html>"),
            Err(Unreadable::Malformed)
        );
    }

    #[test]
    fn a_local_server_is_asked_on_its_systemone_route() {
        let (url, rx) = serve(
            http(
                "200 OK",
                "content-type: application/json\r\n",
                r#"{"answers":{"monde_en":{"noul":0.3,"x":true}}}"#,
            ),
            Duration::ZERO,
        );
        let client = TriageClient::new(&local(&format!("{url}/")), None);
        assert_eq!(client.judge("Nouvelle réplique"), Ok(0.3));
        // Seuil de d3-mini : 0,30 gardé.
        assert!(client.keeps(0.3) && !client.keeps(0.29));
        let request = rx.recv().unwrap();
        assert!(
            request.starts_with("POST /v1/systemone HTTP/1.1"),
            "{request}"
        );
        assert!(!request.to_lowercase().contains("authorization"));
    }

    #[test]
    fn the_gateway_gets_the_key_and_redirects_are_refused() {
        let (url, rx) = serve(
            http(
                "307 Temporary Redirect",
                "location: https://exemple.invalid/connexion\r\n",
                "",
            ),
            Duration::ZERO,
        );
        let cfg = voxbridge_core::config::TriageConfig {
            base_url: url,
            model: "modele".into(),
            ..voxbridge_core::config::TriageConfig::gateway()
        }
        .endpoint(&[])
        .unwrap();
        let e = TriageClient::new(&cfg, Some("sk-essai".into()))
            .judge("x")
            .unwrap_err();
        assert!(
            e.contains("307") && e.contains("redirection refusée"),
            "{e}"
        );
        let request = rx.recv().unwrap();
        assert!(request.starts_with("POST /v1/chat/completions HTTP/1.1"));
        assert!(
            request
                .to_lowercase()
                .contains("authorization: bearer sk-essai")
        );
    }

    #[test]
    fn an_error_inside_an_accepted_answer_is_masked_and_short() {
        let body = format!(
            r#"{{"answers":{{"{TRIAGE_QUESTION}":{{"error":"clé sk-essai refusée {}"}}}}}}"#,
            "x".repeat(400)
        );
        let (url, _rx) = serve(
            http("200 OK", "content-type: application/json\r\n", body),
            Duration::ZERO,
        );
        let e = TriageClient::new(&local(&url), Some("sk-essai".into()))
            .judge("x")
            .unwrap_err();
        assert!(!e.contains("sk-essai") && e.len() < 300, "{e}");
    }

    /// « localhost » peut désigner `::1`, que la vérification du port ne
    /// regarde pas : un port géré est joint à 127.0.0.1.
    #[test]
    fn a_managed_port_is_reached_over_ipv4() {
        let client = TriageClient::new(&local("http://localhost:8899/v1"), None);
        assert_eq!(client.url, "http://127.0.0.1:8899/v1/systemone");
    }

    #[test]
    fn errors_and_slow_answers_fail_quickly() {
        let (url, _rx) = serve(
            http(
                "500 Internal Server Error",
                "",
                r#"{"error":{"code":500,"message":"input (546 tokens)  is too large to process"}}"#,
            ),
            Duration::ZERO,
        );
        let e = TriageClient::new(&local(&url), None)
            .judge("x")
            .unwrap_err();
        assert_eq!(e, "HTTP 500 : input (546 tokens) is too large to process");
        let (url, _rx) = serve(http("200 OK", "", "{}"), Duration::from_secs(2));
        let started = std::time::Instant::now();
        let client =
            TriageClient::with_limits(&local(&url), None, Duration::from_millis(200), None);
        let e = client.judge("x").unwrap_err();
        assert!(e.starts_with("pas de réponse en 0,2 s"), "{e}");
        assert!(started.elapsed() < Duration::from_secs(1));
        // Rien n'écoute : échec immédiat.
        let url = testing::nobody();
        assert!(TriageClient::new(&local(&url), None).judge("x").is_err());
    }
}
