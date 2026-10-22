//! Tri du mode auto : client du modèle de décision (API System One, une
//! question oui/non par réplique). Deux protocoles, comme le garde opencode :
//! - System One direct (`llama-server`) : `POST <adresse>/systemone` ;
//! - passerelle compatible OpenAI (LiteLLM) : `POST <adresse>/chat/completions`,
//!   la requête {state, questions} en JSON dans le message, la réponse en
//!   JSON dans `choices[0].message.content`.
//!
//! Une redirection est refusée : une passerelle mal adressée renvoie sa page
//! de connexion (vu le 2026-10-22).

use std::time::Duration;

use serde_json::{Map, Value, json};
use voxbridge_core::assistant::{TRIAGE_INSTRUCTIONS, TRIAGE_QUESTION};
use voxbridge_core::config::{TriageConfig, TriageProtocol};

/// Délai d'un verdict, requête entière : au-delà, la réplique part comme sans
/// tri (mesuré : 0,14 s en local, 0,34 s par la passerelle). Provisoire.
pub const TRIAGE_TIMEOUT: Duration = Duration::from_secs(2);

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
    pub fn new(cfg: &TriageConfig, key: Option<String>) -> Self {
        Self::with_timeout(cfg, key, TRIAGE_TIMEOUT)
    }

    fn with_timeout(cfg: &TriageConfig, key: Option<String>, timeout: Duration) -> Self {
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

    fn local(url: &str) -> TriageConfig {
        TriageConfig {
            base_url: url.into(),
            ..TriageConfig::local()
        }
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
        let cfg = TriageConfig {
            base_url: url,
            model: "modele".into(),
            ..TriageConfig::gateway()
        };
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
