//! Client HTTP commun aux services de l'utilisateur (tri, découverte, écoute,
//! voix) :
//! - une redirection est refusée : une passerelle mal adressée renvoie sa page
//!   de connexion (vu le 2026-10-22) ;
//! - une réponse en erreur est lue (sa raison est gardée), et les refus liés
//!   à la clé ou au compte sont distingués des pannes ([`Failure`]) ;
//! - la clé n'apparaît jamais dans un message ;
//! - aucun en-tête ne nomme l'appli ;
//! - la requête entière (réponse comprise) est bornée : un service qui
//!   s'arrête au milieu d'une réponse ne bloque pas le relais.

use std::io::Read;
use std::time::Duration;

use serde_json::Value;
use voxbridge_core::config::TriageProtocol;
use voxbridge_gemini::assist::{ANTHROPIC_VERSION, needs_payment, refused_for_key};
use voxbridge_gemini::{MAX_ANSWER, direct_if_local, network_cause, read_cause};

use crate::i18n::tr;

/// Échec d'une demande à un service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// Le service refuse ce modèle avec cette clé : limite par minute à 0
    /// ([`refused_for_key`]), HTTP 402 (compte sans abonnement), 401 ou 403
    /// (OpenRouter : modèle que le fournisseur refuse à la clé ; Mistral :
    /// modèle « Labs » à activer). Réessayer ne sert à rien : relais.
    Refused(String),
    /// La demande elle-même n'est pas comprise (HTTP 400, 404, 405 ou 422 :
    /// filtre ou adresse que le service n'a pas).
    Rejected(String),
    Other(String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failure::Refused(why) | Failure::Rejected(why) | Failure::Other(why) => {
                f.write_str(why)
            }
        }
    }
}

impl From<String> for Failure {
    fn from(why: String) -> Self {
        Failure::Other(why)
    }
}

/// Client d'un service : son protocole (en-têtes de la clé), sa clé, et la
/// durée permise d'une requête entière.
pub struct Client {
    agent: ureq::Agent,
    protocol: TriageProtocol,
    key: Option<String>,
    timeout: Duration,
}

/// Réponse acceptée (2xx) : son type et son corps, lu d'un coup
/// ([`Answer::text`]) ou au fil de l'eau ([`Answer::read`]).
pub struct Answer {
    pub content_type: String,
    reader: ureq::BodyReader<'static>,
    /// Pour taire la clé et dire le délai dans une erreur de lecture.
    key: Option<String>,
    timeout: Duration,
}

impl Client {
    pub fn new(protocol: TriageProtocol, key: Option<String>, timeout: Duration) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .http_status_as_error(false)
            .max_redirects(0)
            .build()
            .into();
        Self {
            agent,
            protocol,
            key: key.filter(|k| !k.trim().is_empty()),
            timeout,
        }
    }

    /// [`error_message`] avec la clé de ce client : pour une erreur que le
    /// service rend dans une réponse acceptée.
    pub fn error_message(&self, text: &str) -> String {
        error_message(text, self.key.as_deref())
    }

    pub fn get(&self, url: &str) -> Result<Answer, Failure> {
        let mut req = direct_if_local(self.agent.get(url), url);
        for (name, value) in self.auth() {
            req = req.header(name, value);
        }
        self.answer(req.call(), self.timeout)
    }

    pub fn post(&self, url: &str, content_type: &str, body: &[u8]) -> Result<Answer, Failure> {
        self.post_within(url, content_type, body, self.timeout)
    }

    /// Comme [`Self::post`], la requête entière dans `timeout` (un envoi
    /// plus gros que d'habitude), connexion toujours réutilisée.
    pub fn post_within(
        &self,
        url: &str,
        content_type: &str,
        body: &[u8],
        timeout: Duration,
    ) -> Result<Answer, Failure> {
        let mut req =
            direct_if_local(self.agent.post(url), url).header("content-type", content_type);
        for (name, value) in self.auth() {
            req = req.header(name, value);
        }
        let req = req.config().timeout_global(Some(timeout)).build();
        self.answer(req.send(body), timeout)
    }

    /// En-têtes de la clé, selon le protocole ; aucune clé (ou vide : un
    /// serveur déclaré sans) : pas d'en-tête de clé.
    fn auth(&self) -> Vec<(&'static str, String)> {
        let key = self.key.as_deref().map(str::trim).filter(|k| !k.is_empty());
        match self.protocol {
            TriageProtocol::Anthropic => key
                .map(|k| ("x-api-key", k.to_owned()))
                .into_iter()
                .chain([("anthropic-version", ANTHROPIC_VERSION.to_owned())])
                .collect(),
            TriageProtocol::SystemOne | TriageProtocol::Chat => key
                .map(|k| ("authorization", format!("Bearer {k}")))
                .into_iter()
                .collect(),
        }
    }

    fn answer(
        &self,
        sent: Result<ureq::http::Response<ureq::Body>, ureq::Error>,
        timeout: Duration,
    ) -> Result<Answer, Failure> {
        let response = sent.map_err(|e| self.network(e, timeout))?;
        let status = response.status().as_u16();
        let zero_limit = status == 429 && refused_for_key(response.headers());
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let answer = Answer {
            content_type,
            reader: response
                .into_body()
                .into_with_config()
                .limit(MAX_ANSWER)
                .reader(),
            key: self.key.clone(),
            timeout,
        };
        if (200..300).contains(&status) {
            return Ok(answer);
        }
        if (300..400).contains(&status) {
            return Err(Failure::Other(tr!(
                "services_http.http_redirect_refused_the_address_must"
            )));
        }
        if zero_limit {
            return Err(Failure::Refused(
                tr!("services_http.refused_for_this_key_0_requests").into(),
            ));
        }
        // Corps illisible : le code HTTP reste dit, et jugé.
        let why = answer
            .text()
            .map(|body| error_message(&body, self.key.as_deref()))
            .unwrap_or_default();
        Err(match status {
            402 => Failure::Refused(format!("{}{}{why}", needs_payment(), crate::i18n::colon())),
            401 | 403 => Failure::Refused(tr!("services_http.refused_for_this_key")),
            400 | 404 | 405 | 422 => {
                Failure::Rejected(format!("HTTP {status}{}{why}", crate::i18n::colon()))
            }
            _ => Failure::Other(format!("HTTP {status}{}{why}", crate::i18n::colon())),
        })
    }

    fn network(&self, e: ureq::Error, timeout: Duration) -> Failure {
        Failure::Other(match e {
            ureq::Error::Timeout(_) => no_answer_within(timeout),
            other => hide(network_cause(&other), self.key.as_deref()),
        })
    }
}

impl Answer {
    /// Tout le corps, en texte.
    pub fn text(mut self) -> Result<String, Failure> {
        let mut text = String::new();
        match self.reader.read_to_string(&mut text) {
            Ok(_) => Ok(text),
            Err(e) => Err(self.io(e)),
        }
    }

    /// Corps en JSON.
    pub fn json(self) -> Result<Value, Failure> {
        serde_json::from_str(&self.text()?).map_err(|_| unreadable())
    }

    /// La suite du corps dans `buf` (0 : fini).
    pub fn read(&mut self, buf: &mut [u8]) -> Result<usize, Failure> {
        match self.reader.read(buf) {
            Ok(n) => Ok(n),
            Err(e) => Err(self.io(e)),
        }
    }

    /// Erreur de lecture du corps : le délai de la requête entière y arrive
    /// en [`ureq::Error::Timeout`] enveloppé.
    fn io(&self, e: std::io::Error) -> Failure {
        let timed_out = e
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<ureq::Error>())
            .is_some_and(|inner| matches!(inner, ureq::Error::Timeout(_)));
        Failure::Other(if timed_out {
            no_answer_within(self.timeout)
        } else {
            hide(read_cause(&e), self.key.as_deref())
        })
    }
}

/// Les deux adresses mènent au même serveur (schéma, hôte et port) : la clé
/// enregistrée pour l'une peut partir vers l'autre. Lues comme [`Client`] les
/// lit ; une adresse illisible est un autre serveur.
pub fn same_server(a: &str, b: &str) -> bool {
    let origin = |url: &str| {
        let uri: ureq::http::Uri = url.trim().parse().ok()?;
        let scheme = uri.scheme_str()?.to_ascii_lowercase();
        let port = uri.port_u16().or(match scheme.as_str() {
            "http" => Some(80),
            "https" => Some(443),
            _ => None,
        })?;
        Some((scheme, uri.host()?.to_ascii_lowercase(), port))
    };
    a.trim() == b.trim() || origin(a).is_some_and(|a| origin(b) == Some(a))
}

/// Réponse qu'on ne sait pas lire.
pub fn unreadable() -> Failure {
    Failure::Other(tr!("services_http.unreadable_answer_from_the_service").into())
}

/// « Pas de réponse en 60 s ».
pub fn no_answer_within(timeout: Duration) -> String {
    let after = crate::i18n::seconds(timeout.as_secs_f64(), 1);
    tr!("common.no_answer_within")
}

fn hide(message: String, key: Option<&str>) -> String {
    match key.map(str::trim).filter(|k| !k.is_empty()) {
        Some(k) => message.replace(k, "…"),
        None => message,
    }
}

/// Message court d'une erreur (`{error: {message}}` d'OpenAI et LiteLLM,
/// `{message}` de Mistral, ou texte), sans la clé même recopiée par le service.
pub fn error_message(text: &str, key: Option<&str>) -> String {
    let message = serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|v| match &v["error"] {
            Value::String(s) => Some(s.clone()),
            e => e["message"]
                .as_str()
                .or_else(|| v["message"].as_str())
                .map(str::to_owned),
        })
        .unwrap_or_else(|| text.to_owned());
    // Avant de couper : un bout de clé resterait.
    let short: String = hide(message, key)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    short.chars().take(160).collect()
}

/// Faux service des essais : une réponse par connexion, dans l'ordre ; rend
/// l'adresse (`…/v1`) et les requêtes reçues (en-têtes, puis corps).
#[cfg(test)]
pub mod testing {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::time::Duration;

    /// Requête reçue.
    pub struct Received {
        /// Ligne de requête et en-têtes (noms tels qu'envoyés).
        pub head: String,
        pub body: Vec<u8>,
    }

    impl Received {
        pub fn body_text(&self) -> String {
            String::from_utf8_lossy(&self.body).into_owned()
        }
    }

    pub fn serve(responses: Vec<Vec<u8>>) -> (String, mpsc::Receiver<Received>) {
        serve_after(responses, Duration::ZERO)
    }

    /// Comme [`serve`], mais une requête dont la ligne contient la clé d'une
    /// entrée de `by_path` reçoit sa réponse sans entamer la suite (et
    /// toujours, même la suite épuisée). Les requêtes reçues ne sont rendues
    /// que pour la suite.
    pub fn serve_routes(
        responses: Vec<Vec<u8>>,
        by_path: Vec<(&'static str, Vec<u8>)>,
    ) -> (String, mpsc::Receiver<Received>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut next = responses.into_iter();
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                let mut reader = BufReader::new(stream);
                let received = read_request(&mut reader);
                let first = received.head.lines().next().unwrap_or_default().to_owned();
                let response = match by_path.iter().find(|(k, _)| first.contains(k)) {
                    Some((_, r)) => r.clone(),
                    None => {
                        let _ = tx.send(received);
                        next.next()
                            .unwrap_or_else(|| http("500 Unexpected", "", ""))
                    }
                };
                let _ = reader.get_mut().write_all(&response);
            }
        });
        (url, rx)
    }

    fn read_request(reader: &mut BufReader<std::net::TcpStream>) -> Received {
        let (mut head, mut length) = (String::new(), 0);
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                break;
            }
            if let Some(v) = line.to_lowercase().strip_prefix("content-length:") {
                length = v.trim().parse().unwrap();
            }
            if line == "\r\n" {
                break;
            }
            head.push_str(&line);
        }
        let mut body = vec![0; length];
        let _ = reader.read_exact(&mut body);
        Received { head, body }
    }

    /// Comme [`serve`], chaque réponse partant après `delay`.
    pub fn serve_after(
        responses: Vec<Vec<u8>>,
        delay: Duration,
    ) -> (String, mpsc::Receiver<Received>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for response in responses {
                let Ok((stream, _)) = listener.accept() else {
                    return;
                };
                let mut reader = BufReader::new(stream);
                let _ = tx.send(read_request(&mut reader));
                std::thread::sleep(delay);
                let _ = reader.get_mut().write_all(&response);
            }
        });
        (url, rx)
    }

    /// Réponse HTTP complète.
    pub fn http(status: &str, headers: &str, body: impl AsRef<[u8]>) -> Vec<u8> {
        let body = body.as_ref();
        let mut out = format!(
            "HTTP/1.1 {status}\r\n{headers}content-length: {}\r\nconnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        out.extend_from_slice(body);
        out
    }

    /// Adresse où rien n'écoute.
    pub fn nobody() -> String {
        let gone = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", gone.local_addr().unwrap());
        drop(gone);
        url
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{http, nobody, serve, serve_after};
    use super::*;

    fn client(key: Option<&str>) -> Client {
        Client::new(
            TriageProtocol::Chat,
            key.map(str::to_owned),
            Duration::from_secs(5),
        )
    }

    /// Un service qui envoie sans fin, ou recopie la clé dans son erreur.
    #[test]
    fn an_endless_answer_or_an_echoed_key_is_stopped() {
        let body = vec![b'x'; MAX_ANSWER as usize + 1];
        let (url, _r) = serve(vec![
            http("200 OK", "content-type: application/json\r\n", body),
            http(
                "500 Oups",
                "content-type: application/json\r\n",
                r#"{"error":{"message":"clé sk-secret123 refusée"}}"#,
            ),
        ]);
        let client = Client::new(
            TriageProtocol::Chat,
            Some("sk-secret123".into()),
            Duration::from_secs(30),
        );
        let e = client.get(&url).unwrap().text().unwrap_err();
        assert_eq!(e.to_string(), "réponse trop grosse du service");
        let Err(e) = client.get(&url) else {
            panic!("erreur attendue")
        };
        assert_eq!(e.to_string(), "HTTP 500 : clé … refusée");
    }

    #[test]
    fn the_key_goes_in_its_header_and_never_in_a_message() {
        let (url, rx) = serve(vec![http("200 OK", "", "{}")]);
        client(Some("sk-1")).get(&format!("{url}/models")).unwrap();
        let r = rx.recv().unwrap();
        assert!(r.head.starts_with("GET /v1/models "), "{}", r.head);
        assert!(r.head.to_lowercase().contains("authorization: bearer sk-1"));
        assert!(!r.head.to_lowercase().contains("voxbridge"));
        let anthropic = Client::new(
            TriageProtocol::Anthropic,
            Some("sk-2".into()),
            Duration::from_secs(5),
        );
        let (url, rx) = serve(vec![http("200 OK", "", "{}")]);
        anthropic.post(&url, "application/json", b"{}").unwrap();
        let head = rx.recv().unwrap().head.to_lowercase();
        assert!(head.contains("x-api-key: sk-2"));
        assert!(head.contains("anthropic-version:"));
        assert!(!head.contains("authorization"));
        let e = client(Some("sk-3"))
            .get(&format!("{}/models", nobody()))
            .err()
            .unwrap();
        assert!(matches!(e, Failure::Other(_)));
        assert!(!e.to_string().contains("sk-3"));
    }

    #[test]
    fn a_keyless_server_gets_no_key_header() {
        for key in [None, Some(""), Some("  ")] {
            let (url, rx) = serve(vec![http("200 OK", "", "{}")]);
            client(key).get(&format!("{url}/models")).unwrap();
            let head = rx.recv().unwrap().head.to_lowercase();
            assert!(!head.contains("authorization"), "{key:?} : {head}");
        }
    }

    #[test]
    fn refusals_are_told_apart_from_failures() {
        let body = r#"{"error":{"message":"HTTP 401: Invalid API Key"}}"#;
        let cases = [
            ("401 Unauthorized", "", true),
            ("402 Payment Required", "", true),
            ("403 Forbidden", "", true),
            (
                "429 Too Many Requests",
                "x-ratelimit-limit-req-minute: 0\r\n",
                true,
            ),
            ("429 Too Many Requests", "", false),
            ("500 Internal Server Error", "", false),
        ];
        for (status, headers, refused) in cases {
            let (url, _rx) = serve(vec![http(status, headers, body)]);
            let e = client(None).get(&url).err().unwrap();
            assert_eq!(matches!(e, Failure::Refused(_)), refused, "{status} : {e}");
        }
        let (url, _rx) = serve(vec![http("500 Internal Server Error", "", body)]);
        assert_eq!(
            client(None).get(&url).err().unwrap().to_string(),
            "HTTP 500 : HTTP 401: Invalid API Key"
        );
    }

    #[test]
    fn a_saved_key_only_goes_back_to_its_server() {
        let saved = "https://api.exemple.test/v1";
        for same in [
            "https://api.exemple.test/v2/",
            "HTTPS://API.Exemple.test:443/v1",
            " https://api.exemple.test ",
        ] {
            assert!(same_server(saved, same), "{same}");
        }
        for other in [
            "http://api.exemple.test/v1",
            "https://api.exemple.test:8443/v1",
            "https://exemple.test/v1",
            "https://api.exemple.test.autre.test/v1",
            "https://api.exemple.test@autre.test/v1",
            "api.exemple.test/v1",
            "https://",
            "",
        ] {
            assert!(!same_server(saved, other), "{other}");
        }
        assert!(!same_server(
            "http://127.0.0.1:8080/v1",
            "http://127.0.0.1:8081/v1"
        ));
    }

    #[test]
    fn redirects_are_refused() {
        let (url, _rx) = serve(vec![http(
            "307 Temporary Redirect",
            "location: https://exemple.invalid/connexion\r\n",
            "",
        )]);
        let e = client(None).get(&url).err().unwrap().to_string();
        assert!(
            e.contains("307") && e.contains("redirection refusée"),
            "{e}"
        );
    }

    #[test]
    fn a_slow_answer_fails_within_the_whole_request_time() {
        let (url, _rx) = serve_after(vec![http("200 OK", "", "{}")], Duration::from_secs(2));
        let started = std::time::Instant::now();
        let e = Client::new(TriageProtocol::Chat, None, Duration::from_millis(200))
            .get(&url)
            .err()
            .unwrap();
        assert!(e.to_string().starts_with("pas de réponse en 0,2 s"), "{e}");
        assert!(started.elapsed() < Duration::from_secs(1));
        // Le corps qui traîne compte dans le même délai.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            use std::io::Write;
            let (mut stream, _) = listener.accept().unwrap();
            let mut head = [0u8; 1024];
            let _ = stream.read(&mut head);
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 10\r\n\r\n{");
            std::thread::sleep(Duration::from_secs(2));
        });
        let started = std::time::Instant::now();
        let e = Client::new(TriageProtocol::Chat, None, Duration::from_millis(300))
            .get(&url)
            .and_then(Answer::text)
            .err()
            .unwrap();
        assert!(e.to_string().starts_with("pas de réponse en 0,3 s"), "{e}");
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    /// Le délai d'une requête l'emporte sur celui du client, plus long ou
    /// plus court, et c'est lui que dit le message.
    #[test]
    fn a_request_can_have_its_own_time() {
        let client = Client::new(TriageProtocol::Chat, None, Duration::from_millis(200));
        let (url, _rx) = serve_after(vec![http("200 OK", "", "{}")], Duration::from_millis(600));
        let answer = client.post_within(&url, "application/json", b"{}", Duration::from_secs(3));
        assert_eq!(answer.and_then(Answer::text).unwrap(), "{}");
        let client = Client::new(TriageProtocol::Chat, None, Duration::from_secs(10));
        let (url, _rx) = serve_after(vec![http("200 OK", "", "{}")], Duration::from_secs(2));
        let started = std::time::Instant::now();
        let e = client
            .post_within(&url, "application/json", b"{}", Duration::from_millis(300))
            .err()
            .unwrap();
        assert!(e.to_string().starts_with("pas de réponse en 0,3 s"), "{e}");
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn error_messages_are_short_and_on_one_line() {
        assert_eq!(error_message(r#"{"error":"non"}"#, None), "non");
        assert_eq!(error_message(r#"{"message":"a\n  b"}"#, None), "a b");
        assert_eq!(error_message("x".repeat(300).as_str(), None).len(), 160);
        // La clé coupée à la limite ne laisse pas de morceau.
        let echoed = format!("{} sk-secret123", "x".repeat(152));
        let shown = error_message(&echoed, Some("sk-secret123"));
        assert!(!shown.contains("sk-s") && shown.ends_with('…'), "{shown}");
    }
}
