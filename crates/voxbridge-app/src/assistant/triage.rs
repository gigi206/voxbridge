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
use voxbridge_core::config::{Capability, DecisionEndpoint, ServiceModel, TriageProtocol};

/// Délai d'un verdict, requête entière : au-delà, la réplique part comme sans
/// tri (mesuré : 0,14 s en local, 0,34 s par la passerelle). Provisoire.
pub const TRIAGE_TIMEOUT: Duration = Duration::from_secs(2);

/// Phrase d'essai (« Tester », découverte) : à garder. Jamais le texte d'une
/// conversation.
pub const SAMPLE: &str =
    "Nouvelle réplique, de Interlocuteur : « La tour Eiffel mesure cinq cents mètres. »";

/// Modèles essayés au plus par une découverte : un appel chacun, payant sur
/// une passerelle.
pub const DISCOVER_MAX: usize = 10;

/// Modèle de décision d'une session.
pub struct TriageClient {
    agent: ureq::Agent,
    url: String,
    protocol: TriageProtocol,
    model: String,
    key: Option<String>,
    threshold: f64,
    timeout: Duration,
}

impl TriageClient {
    pub fn new(cfg: &DecisionEndpoint, key: Option<String>) -> Self {
        Self::with_timeout(cfg, key, TRIAGE_TIMEOUT)
    }

    fn with_timeout(cfg: &DecisionEndpoint, key: Option<String>, timeout: Duration) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .http_status_as_error(false)
            .max_redirects(0)
            .build()
            .into();
        let base = cfg.base_url.trim().trim_end_matches('/');
        let url = match cfg.protocol {
            TriageProtocol::SystemOne => format!("{base}/systemone"),
            TriageProtocol::Chat => format!("{base}/chat/completions"),
        };
        Self {
            agent,
            url,
            protocol: cfg.protocol,
            model: cfg.model.trim().to_owned(),
            key: key.filter(|k| !k.trim().is_empty()),
            threshold: f64::from(cfg.threshold) / 100.0,
            timeout,
        }
    }

    /// La réplique de probabilité `p` est gardée.
    pub fn keeps(&self, p: f64) -> bool {
        p >= self.threshold
    }

    /// Probabilité que la réplique (`state`, texte de
    /// [`voxbridge_core::assistant::TriageItem`]) mérite une demande.
    pub fn judge(&self, state: &str) -> Result<f64, String> {
        let mut req = self
            .agent
            .post(&self.url)
            .header("content-type", "application/json");
        if let Some(key) = &self.key {
            req = req.header("authorization", format!("Bearer {}", key.trim()));
        }
        let body = request_body(self.protocol, &self.model, state).to_string();
        let response = req.send(body).map_err(|e| self.network(e))?;
        let status = response.status().as_u16();
        if (300..400).contains(&status) {
            return Err(format!(
                "HTTP {status} : redirection refusée (l'adresse doit répondre directement)"
            ));
        }
        let text = response
            .into_body()
            .read_to_string()
            .map_err(|e| self.network(e))?;
        if status != 200 {
            return Err(format!("HTTP {status} : {}", error_message(&text)));
        }
        parse(self.protocol, &text)
    }

    fn network(&self, e: ureq::Error) -> String {
        match e {
            ureq::Error::Timeout(_) => {
                format!("pas de réponse en {:.1} s", self.timeout.as_secs_f32())
            }
            other => {
                let message = other.to_string();
                match &self.key {
                    Some(key) => message.replace(key.trim(), "…"),
                    None => message,
                }
            }
        }
    }
}

/// Ce que sait faire `model` du service, d'après sa réponse à la phrase
/// d'essai : décision si elle donne une probabilité System One, texte si une
/// passerelle répond autre chose ; `Err` : pas de réponse exploitable.
pub fn recognize(
    protocol: TriageProtocol,
    base_url: &str,
    model: &str,
    key: Option<&str>,
) -> Result<Capability, String> {
    let ep = DecisionEndpoint {
        protocol,
        base_url: base_url.trim().to_owned(),
        model: model.trim().to_owned(),
        threshold: 30,
        service: None,
    };
    match TriageClient::new(&ep, key.map(str::to_owned)).judge(SAMPLE) {
        Ok(_) => Ok(Capability::Decision),
        Err(e)
            if protocol == TriageProtocol::Chat
                && (e.starts_with("contenu de la réponse illisible")
                    || e == "réponse sans probabilité") =>
        {
            Ok(Capability::Text)
        }
        Err(e) => Err(e),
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
            return Err("réglage interrompu".into());
        }
        let p = client
            .judge(&sample.state)
            .map_err(|e| format!("phrase d'essai {} : {e}", i + 1))?;
        scores.push(p);
        progress(i + 1, samples.len());
    }
    Ok(calibration::calibrate(&samples, &scores))
}

/// Résultat d'une découverte.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Discovery {
    pub models: Vec<ServiceModel>,
    /// Modèle → pourquoi il n'a pas répondu.
    pub errors: Vec<(String, String)>,
    /// Modèles listés au-delà de [`DISCOVER_MAX`], pas essayés.
    pub untested: usize,
}

/// « Tester et découvrir » : liste des modèles (passerelle), puis chacun
/// essayé avec la phrase d'essai ; un serveur System One n'a pas de liste,
/// le modèle est celui que l'utilisateur a donné (`typed`).
pub fn discover(
    protocol: TriageProtocol,
    base_url: &str,
    key: Option<&str>,
    typed: Option<&str>,
) -> Result<Discovery, String> {
    let typed = typed.map(str::trim).filter(|m| !m.is_empty());
    let mut ids = match protocol {
        TriageProtocol::Chat => list_models(base_url, key)?,
        TriageProtocol::SystemOne => Vec::new(),
    };
    if let Some(m) = typed.filter(|m| !ids.iter().any(|i| i == m)) {
        ids.insert(0, m.to_owned());
    }
    if ids.is_empty() {
        return Err(match protocol {
            TriageProtocol::SystemOne => "nom du modèle à indiquer".into(),
            TriageProtocol::Chat => "aucun modèle annoncé".into(),
        });
    }
    let mut found = Discovery {
        models: Vec::new(),
        errors: Vec::new(),
        untested: ids.len().saturating_sub(DISCOVER_MAX),
    };
    for (i, id) in ids.into_iter().enumerate() {
        let capability = if i < DISCOVER_MAX {
            match recognize(protocol, base_url, &id, key) {
                Ok(c) => c,
                Err(e) => {
                    found.errors.push((id.clone(), e));
                    Capability::Unknown
                }
            }
        } else {
            Capability::Unknown
        };
        found.models.push(ServiceModel { id, capability });
    }
    Ok(found)
}

/// Modèles annoncés par le service (`GET <adresse>/models`) : sonde sans
/// texte de conversation, redirection refusée, réponse en 2 s au plus.
pub fn list_models(base_url: &str, key: Option<&str>) -> Result<Vec<String>, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(TRIAGE_TIMEOUT))
        .http_status_as_error(false)
        .max_redirects(0)
        .build()
        .into();
    let url = format!("{}/models", base_url.trim().trim_end_matches('/'));
    let mut req = agent.get(&url);
    if let Some(key) = key.filter(|k| !k.trim().is_empty()) {
        req = req.header("authorization", format!("Bearer {}", key.trim()));
    }
    let hide = |message: String| match key {
        Some(k) if !k.trim().is_empty() => message.replace(k.trim(), "…"),
        _ => message,
    };
    let response = req.call().map_err(|e| match e {
        ureq::Error::Timeout(_) => format!("pas de réponse en {} s", TRIAGE_TIMEOUT.as_secs()),
        other => hide(other.to_string()),
    })?;
    let status = response.status().as_u16();
    if (300..400).contains(&status) {
        return Err(format!("HTTP {status} : redirection refusée"));
    }
    let text = response
        .into_body()
        .read_to_string()
        .map_err(|e| hide(e.to_string()))?;
    if status != 200 {
        return Err(format!("HTTP {status} : {}", error_message(&text)));
    }
    let body: Value = serde_json::from_str(&text).map_err(|_| "réponse illisible".to_owned())?;
    let models = body["data"]
        .as_array()
        .ok_or_else(|| "réponse sans liste de modèles".to_owned())?;
    Ok(models
        .iter()
        .filter_map(|m| m["id"].as_str().map(str::to_owned))
        .collect())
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
    }
}

fn parse(protocol: TriageProtocol, text: &str) -> Result<f64, String> {
    let body: Value =
        serde_json::from_str(text).map_err(|_| "réponse illisible (pas du JSON)".to_owned())?;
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
                _ => return Err("réponse sans choices[0].message.content".into()),
            };
            serde_json::from_str(&content)
                .map_err(|_| "contenu de la réponse illisible (pas du JSON)".to_owned())?
        }
    };
    let answer = &answers["answers"][TRIAGE_QUESTION];
    if let Some(e) = answer.get("error").filter(|e| !e.is_null()) {
        return Err(format!("question refusée : {e}"));
    }
    answer["noul"]
        .as_f64()
        .filter(|p| (0.0..=1.0).contains(p))
        .ok_or_else(|| "réponse sans probabilité".into())
}

/// Message court d'une erreur (`{error: {message}}` d'OpenAI et LiteLLM, ou texte).
fn error_message(text: &str) -> String {
    let message = serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|v| match &v["error"] {
            Value::String(s) => Some(s.clone()),
            e => e["message"].as_str().map(str::to_owned),
        })
        .unwrap_or_else(|| text.to_owned());
    let short: String = message.split_whitespace().collect::<Vec<_>>().join(" ");
    short.chars().take(160).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;

    fn local(url: &str) -> DecisionEndpoint {
        voxbridge_core::config::TriageConfig {
            base_url: url.into(),
            ..voxbridge_core::config::TriageConfig::local()
        }
        .endpoint(&[])
        .unwrap()
    }

    /// Serveur de plusieurs réponses, une par connexion, dans l'ordre.
    fn serve_seq(responses: Vec<String>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for response in responses {
                let (stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream);
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if let Some(v) = line.to_lowercase().strip_prefix("content-length:") {
                        length = v.trim().parse().unwrap();
                    }
                    if line == "\r\n" {
                        break;
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let _ = reader.get_mut().write_all(response.as_bytes());
            }
        });
        url
    }

    fn chat(content: &str) -> String {
        let body = json!({"choices": [{"message": {"content": content}}]}).to_string();
        http("200 OK", "connection: close\r\n", &body)
    }

    #[test]
    fn discovery_tells_decision_models_from_chat_models() {
        let list = r#"{"data":[{"id":"decision"},{"id":"bavard"}]}"#;
        let url = serve_seq(vec![
            http("200 OK", "connection: close\r\n", list),
            chat(r#"{"answers":{"monde_en":{"noul":0.9}}}"#),
            chat("Bonjour ! La tour Eiffel mesure en réalité 330 mètres."),
        ]);
        let found = discover(TriageProtocol::Chat, &url, Some("sk-essai"), None).unwrap();
        assert_eq!(
            found.models,
            [
                ServiceModel {
                    id: "decision".into(),
                    capability: Capability::Decision
                },
                ServiceModel {
                    id: "bavard".into(),
                    capability: Capability::Text
                },
            ]
        );
        assert_eq!((found.errors.len(), found.untested), (0, 0));
        // System One : pas de liste, le modèle est celui qu'on donne.
        assert_eq!(
            discover(TriageProtocol::SystemOne, &url, None, Some("  ")),
            Err("nom du modèle à indiquer".to_owned())
        );
        let url = serve_seq(vec![http(
            "200 OK",
            "connection: close\r\n",
            r#"{"answers":{"monde_en":{"noul":0.4}}}"#,
        )]);
        let one = discover(TriageProtocol::SystemOne, &url, None, Some("d3-mini")).unwrap();
        assert_eq!(one.models[0].capability, Capability::Decision);
    }

    /// Passerelle réelle (`VOXBRIDGE_TEST_GATEWAY`, clé `VOXBRIDGE_TRIAGE_API_KEY`) :
    /// `cargo test -- --ignored discovery_on_a_real_gateway`. Un appel par modèle.
    #[test]
    #[ignore]
    fn discovery_on_a_real_gateway() {
        let url = std::env::var("VOXBRIDGE_TEST_GATEWAY").expect("VOXBRIDGE_TEST_GATEWAY");
        let key = std::env::var("VOXBRIDGE_TRIAGE_API_KEY").ok();
        let found = discover(TriageProtocol::Chat, &url, key.as_deref(), None).unwrap();
        for m in &found.models {
            println!("{} : {:?}", m.id, m.capability);
        }
        for (id, e) in &found.errors {
            println!("{id} : {e}");
        }
        assert!(
            found
                .models
                .iter()
                .any(|m| m.capability == Capability::Decision)
        );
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
        assert!(e.starts_with("phrase d'essai 2 : HTTP 500"), "{e}");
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
        };
        let key = std::env::var("VOXBRIDGE_TRIAGE_API_KEY").ok();
        let c = calibrate(&ep, key, &mut |_, _| {}, &AtomicBool::new(false)).unwrap();
        println!(
            "{} : seuil sûr {:.2} → {} ; courantes écartées {}/{} ; perdues {} ; plus basse « {} »",
            ep.model, c.safe, c.threshold, c.ordinary_skipped, c.ordinary, c.lost, c.lowest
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
        assert!(
            parse(TriageProtocol::SystemOne, refused)
                .unwrap_err()
                .contains("max_length_exceeded")
        );
        assert!(parse(TriageProtocol::SystemOne, r#"{"answers":{}}"#).is_err());
        assert!(parse(TriageProtocol::Chat, r#"{"choices":[]}"#).is_err());
        assert!(parse(TriageProtocol::SystemOne, "<html>").is_err());
    }

    /// Serveur d'une seule réponse ; rend la requête reçue (ligne, en-têtes, corps).
    fn serve(response: String, delay: Duration) -> (String, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let (mut head, mut length) = (String::new(), 0);
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if let Some(v) = line.to_lowercase().strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap();
                }
                if line == "\r\n" {
                    break;
                }
                head.push_str(&line);
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let _ = tx.send(format!("{head}\n{}", String::from_utf8(body).unwrap()));
            std::thread::sleep(delay);
            let _ = reader.get_mut().write_all(response.as_bytes());
        });
        (url, rx)
    }

    fn http(status: &str, headers: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\n{headers}content-length: {}\r\n\r\n{body}",
            body.len()
        )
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
    fn models_are_listed_without_following_redirects() {
        let (url, rx) = serve(
            http(
                "200 OK",
                "",
                r#"{"object":"list","data":[{"id":"d3-mini","object":"model"}]}"#,
            ),
            Duration::ZERO,
        );
        assert_eq!(
            list_models(&url, Some("sk-essai")),
            Ok(vec!["d3-mini".to_owned()])
        );
        let request = rx.recv().unwrap();
        assert!(request.starts_with("GET /v1/models HTTP/1.1"), "{request}");
        assert!(
            request
                .to_lowercase()
                .contains("authorization: bearer sk-essai")
        );
        let (url, _rx) = serve(
            http(
                "307 Temporary Redirect",
                "location: https://exemple.invalid/\r\n",
                "",
            ),
            Duration::ZERO,
        );
        assert!(
            list_models(&url, None)
                .unwrap_err()
                .contains("redirection refusée")
        );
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
        let client = TriageClient::with_timeout(&local(&url), None, Duration::from_millis(200));
        let e = client.judge("x").unwrap_err();
        assert!(e.starts_with("pas de réponse en 0.2 s"), "{e}");
        assert!(started.elapsed() < Duration::from_secs(1));
        // Rien n'écoute : échec immédiat.
        let gone = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", gone.local_addr().unwrap());
        drop(gone);
        assert!(TriageClient::new(&local(&url), None).judge("x").is_err());
    }
}
