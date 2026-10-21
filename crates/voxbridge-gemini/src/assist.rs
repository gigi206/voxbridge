//! Assistant en direct (D5) : demandes au modèle texte Gemini.
//!
//! - Fiches du mode auto : `generateContent`, réponse JSON imposée
//!   (`responseJsonSchema`, accepté par tous les modèles essayés en S-i).
//! - Réponse « à dire » du mode sollicité : `streamGenerateContent?alt=sse`,
//!   passée morceau par morceau (le flux réduit surtout le pire cas, S-i).
//!
//! Consignes et corps de requête de `spike_assistant` (mesures S-i),
//! réflexion minimale quand le modèle l'accepte, délai de 20 s, connexion
//! gardée ouverte (un seul `ureq::Agent`). Un modèle de secours, s'il est
//! choisi, prend le relais sur quota, erreur du serveur, délai dépassé ou
//! panne réseau (non mesuré : pendant les essais, tous les modèles texte
//! étaient saturés en même temps) ; une coupure avant la réponse est
//! d'abord réessayée une fois sur le même modèle. Chaque appel, échec compris, est compté
//! dans les appels du jour.

use std::io::{BufRead, BufReader};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use voxbridge_core::assistant::{DailyCalls, RawCard, quota_day};

use crate::session::redact;
use crate::text::{TextError, http_error, network_error, refuses_thinking, thinking_allowed};
use crate::tts::{Pacer, error_message};

const MODELS_BASE: &str = concat!(rest_base!(), "/models/");

/// Délai d'une demande (celui des mesures).
pub const TIMEOUT: Duration = Duration::from_secs(20);

/// Pas de l'attente imposée par le régulateur (annulation possible entre deux).
const PACE_STEP: Duration = Duration::from_millis(100);

/// Longueur maximale de la réponse « à dire » (jetons).
const ASK_MAX_TOKENS: u32 = 200;

/// Consigne du mode auto.
pub const CARDS_SYSTEM: &str = "Tu assistes discrètement « Moi » pendant une conversation orale en \
direct avec « Interlocuteur ». Tu reçois la transcription automatique de la conversation : elle peut \
contenir des erreurs de reconnaissance (mots mal entendus, chiffres écrits en lettres). Analyse \
seulement les nouvelles répliques indiquées, le reste sert de contexte. Produis une fiche seulement \
dans ces cas :\n\
- question : l'Interlocuteur pose une question de connaissance ou de calcul à laquelle Moi pourrait \
devoir répondre ; donne une réponse courte et exacte que Moi peut dire ;\n\
- verification : une affirmation factuelle, de l'un ou de l'autre, est fausse ou douteuse ; donne la \
correction avec le bon chiffre ou le bon fait ;\n\
- terme : un terme technique ou un sigle peu courant que Moi pourrait ne pas connaître ; définition \
en une phrase.\n\
Pas de fiche pour les politesses, les opinions, l'organisation, les questions personnelles, ni pour \
une affirmation exacte. Si rien ne mérite une fiche, renvoie une liste vide. Chaque fiche tient en \
deux phrases au plus, en français.";

/// Consigne du mode sollicité.
pub const ASK_SYSTEM: &str = "Tu aides « Moi » à répondre tout de suite à son interlocuteur pendant \
une conversation orale en direct. La transcription automatique peut contenir des erreurs de \
reconnaissance, et la dernière réplique peut être incomplète (transcription en cours). Donne \
directement ce que Moi peut dire à voix haute : une ou deux phrases courtes et exactes, en français, \
sans préambule ni mise en forme. Si la dernière réplique contient une erreur factuelle, corrige-la \
d'abord.";

fn cards_schema() -> Value {
    json!({
        "type": "object",
        "properties": {"fiches": {"type": "array", "items": {
            "type": "object",
            "properties": {
                "type": {"type": "string", "enum": ["question", "verification", "terme"]},
                "replique": {"type": "integer"},
                "texte": {"type": "string"}
            },
            "required": ["type", "replique", "texte"]
        }}},
        "required": ["fiches"]
    })
}

/// Corps de la demande de fiches.
pub fn cards_body(prompt: &str, minimal_thinking: bool) -> String {
    let mut generation = json!({
        "responseMimeType": "application/json",
        "responseJsonSchema": cards_schema(),
    });
    if minimal_thinking {
        generation["thinkingConfig"] = json!({"thinkingLevel": "minimal"});
    }
    json!({
        "contents": [{"role": "user", "parts": [{"text": prompt}]}],
        "generationConfig": generation,
        "systemInstruction": {"parts": [{"text": CARDS_SYSTEM}]},
    })
    .to_string()
}

/// Corps de la demande « à dire ».
pub fn ask_body(prompt: &str, minimal_thinking: bool) -> String {
    let mut generation = json!({"maxOutputTokens": ASK_MAX_TOKENS});
    if minimal_thinking {
        generation["thinkingConfig"] = json!({"thinkingLevel": "minimal"});
    }
    json!({
        "systemInstruction": {"parts": [{"text": ASK_SYSTEM}]},
        "contents": [{"role": "user", "parts": [{"text": prompt}]}],
        "generationConfig": generation,
    })
    .to_string()
}

/// Texte d'une réponse ou d'un événement du flux (réflexion exclue).
fn answer_text(v: &Value) -> String {
    v.pointer("/candidates/0/content/parts")
        .and_then(Value::as_array)
        .map(|parts| {
            parts
                .iter()
                .filter(|p| p["thought"] != json!(true))
                .filter_map(|p| p["text"].as_str())
                .collect()
        })
        .unwrap_or_default()
}

/// Fiches d'une réponse `generateContent`. Une fiche mal formée est écartée,
/// les autres gardées.
pub fn parse_cards(body: &str) -> Result<Vec<RawCard>, TextError> {
    let value: Value =
        serde_json::from_str(body).map_err(|e| TextError::Protocol(e.to_string()))?;
    let text = answer_text(&value);
    let cards = text
        .find('{')
        .zip(text.rfind('}'))
        .and_then(|(a, b)| serde_json::from_str::<Value>(&text[a..=b]).ok())
        .and_then(|v| v.get("fiches").and_then(Value::as_array).cloned())
        .ok_or_else(|| TextError::Protocol(format!("fiches illisibles : {}", short(&text))))?;
    Ok(cards
        .into_iter()
        .filter_map(|c| serde_json::from_value(c).ok())
        .collect())
}

/// Texte d'un événement `data:` du flux.
pub fn stream_text(data: &str) -> Result<String, TextError> {
    let value: Value =
        serde_json::from_str(data).map_err(|e| TextError::Protocol(format!("événement : {e}")))?;
    if value.get("error").is_some() {
        return Err(TextError::Protocol(error_message(&value["error"])));
    }
    Ok(answer_text(&value))
}

fn short(text: &str) -> String {
    text.chars().take(200).collect()
}

/// L'erreur justifie d'essayer le modèle de secours.
fn relay(e: &TextError) -> bool {
    match e {
        TextError::RateLimited { .. } | TextError::Timeout(_) | TextError::Network(_) => true,
        TextError::Http { status, .. } => *status >= 500,
        TextError::Cancelled | TextError::Protocol(_) => false,
    }
}

/// Modèle et son état : régulateur (le quota par minute est propre à chaque
/// modèle) et jour de quota où il a refusé pour la journée.
struct Slot {
    model: String,
    pacer: Mutex<Pacer>,
    exhausted: Mutex<Option<i64>>,
}

impl Slot {
    fn new(model: String) -> Self {
        Self {
            model,
            pacer: Mutex::default(),
            exhausted: Mutex::new(None),
        }
    }

    fn exhausted_today(&self) -> bool {
        *self.exhausted.lock().expect("quota du jour") == Some(quota_day(unix_now()))
    }

    fn delay(&self) -> Duration {
        self.pacer.lock().expect("régulateur").delay(Instant::now())
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Client de l'assistant, partagé entre les demandes (`Arc`).
pub struct Client {
    agent: ureq::Agent,
    base: String,
    key: String,
    /// Modèle choisi, puis modèle de secours éventuel.
    models: Vec<Slot>,
    calls: Arc<Mutex<DailyCalls>>,
    timeout: Duration,
}

impl Client {
    pub fn new(
        key: String,
        model: String,
        backup: Option<String>,
        calls: Arc<Mutex<DailyCalls>>,
    ) -> Self {
        Self {
            agent: ureq::Agent::config_builder()
                .http_status_as_error(false)
                .build()
                .into(),
            base: MODELS_BASE.to_owned(),
            key,
            models: std::iter::once(model)
                .chain(backup)
                .map(Slot::new)
                .collect(),
            calls,
            timeout: TIMEOUT,
        }
    }

    /// Fiches pour `prompt` (texte de `voxbridge_core::assistant`).
    pub fn cards(&self, prompt: &str) -> Result<Vec<RawCard>, TextError> {
        self.run(None, |model, minimal| {
            let mut body = self.post(model, "generateContent", cards_body(prompt, minimal))?;
            parse_cards(&body.read_to_string().map_err(|e| self.network(e))?)
        })
    }

    /// Réponse « à dire » pour `prompt`, passée à `on_text` morceau par
    /// morceau ; `cancel` arrête l'attente et la lecture du flux. Renvoie le
    /// texte entier. Une réponse commencée n'est jamais complétée par le
    /// modèle de secours (deux réponses se suivraient à l'écran).
    pub fn ask(
        &self,
        prompt: &str,
        cancel: &AtomicBool,
        on_text: &mut dyn FnMut(&str),
    ) -> Result<String, TextError> {
        self.run(Some(cancel), |model, minimal| {
            let body = self.post(
                model,
                "streamGenerateContent?alt=sse",
                ask_body(prompt, minimal),
            )?;
            let (text, error) = self.read_stream(body, cancel, on_text);
            match error {
                Some(TextError::Cancelled) => Err(TextError::Cancelled),
                Some(e) if !text.is_empty() => Err(TextError::Protocol(format!(
                    "flux interrompu après le début de la réponse ({e})"
                ))),
                Some(e) => Err(e),
                None if text.trim().is_empty() => Err(TextError::Protocol("réponse vide".into())),
                None => Ok(text.trim().to_owned()),
            }
        })
    }

    /// Lit le flux : texte passé à `on_text`, et l'erreur qui l'a arrêté.
    fn read_stream(
        &self,
        body: ureq::Body,
        cancel: &AtomicBool,
        on_text: &mut dyn FnMut(&str),
    ) -> (String, Option<TextError>) {
        let mut text = String::new();
        for line in BufReader::new(body.into_reader()).lines() {
            if cancel.load(Ordering::Relaxed) {
                return (text, Some(TextError::Cancelled));
            }
            let line = match line {
                Ok(line) => line,
                Err(e) => {
                    return (
                        text,
                        Some(TextError::Network(redact(&e.to_string(), &self.key))),
                    );
                }
            };
            let Some(data) = line.strip_prefix("data:") else {
                continue;
            };
            match stream_text(data.trim()) {
                Ok(piece) if !piece.is_empty() => {
                    on_text(&piece);
                    text.push_str(&piece);
                }
                Ok(_) => {}
                Err(e) => return (text, Some(e)),
            }
        }
        (text, None)
    }

    /// Essaie le modèle choisi puis, si l'erreur le justifie, le modèle de
    /// secours ; celui-ci passe d'abord quand le modèle choisi a atteint son
    /// quota du jour, ou doit attendre pour son quota par minute. Sans
    /// réglage de réflexion pour un modèle qui le refuse.
    fn run<T>(
        &self,
        cancel: Option<&AtomicBool>,
        mut call: impl FnMut(&str, bool) -> Result<T, TextError>,
    ) -> Result<T, TextError> {
        let mut result = Err(TextError::Protocol("aucun modèle".into()));
        for (i, slot) in self.models.iter().enumerate() {
            let model = slot.model.as_str();
            let backup_left = i + 1 < self.models.len();
            if slot.exhausted_today() {
                result = Err(TextError::RateLimited {
                    retry_after: None,
                    daily: true,
                    message: format!("quota du jour de {model} déjà atteint"),
                });
                if backup_left {
                    continue;
                }
                return result;
            }
            if backup_left && !slot.delay().is_zero() {
                tracing::info!(
                    "assistant : {model} au bout de son quota par minute, secours d'abord"
                );
                continue;
            }
            let mut minimal = thinking_allowed(model);
            self.wait_turn(slot, cancel)?;
            result = call(model, minimal);
            if let Err(e) = &result
                && minimal
                && refuses_thinking(model, e)
            {
                minimal = false;
                self.wait_turn(slot, cancel)?;
                result = call(model, minimal);
            }
            // Coupure avant la réponse (2 sur 51 appels en E1, serveur sain) :
            // un nouvel essai sur le même modèle (choix de l'utilisateur). Pas
            // après un délai dépassé : le serveur est lent, pas la connexion.
            if matches!(result, Err(TextError::Network(_))) {
                tracing::info!("assistant : coupure réseau avec {model}, nouvel essai");
                self.wait_turn(slot, cancel)?;
                result = call(model, minimal);
            }
            match &result {
                Ok(_) => return result,
                Err(TextError::RateLimited { message, daily, .. }) => {
                    slot.pacer.lock().expect("régulateur").learn(message);
                    if *daily {
                        *slot.exhausted.lock().expect("quota du jour") =
                            Some(quota_day(unix_now()));
                    }
                }
                Err(_) => {}
            }
            match &result {
                Err(e) if relay(e) && backup_left => {
                    tracing::warn!(
                        "assistant : {model} en échec ({e}), relais par le modèle de secours"
                    );
                }
                _ => return result,
            }
        }
        result
    }

    /// Attend que le régulateur du modèle permette un appel (`cancel` l'interrompt).
    fn wait_turn(&self, slot: &Slot, cancel: Option<&AtomicBool>) -> Result<(), TextError> {
        let until = Instant::now() + slot.delay();
        while Instant::now() < until {
            if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                return Err(TextError::Cancelled);
            }
            std::thread::sleep(
                until
                    .saturating_duration_since(Instant::now())
                    .min(PACE_STEP),
            );
        }
        slot.pacer
            .lock()
            .expect("régulateur")
            .record(Instant::now());
        Ok(())
    }

    fn post(&self, model: &str, method: &str, body: String) -> Result<ureq::Body, TextError> {
        self.calls
            .lock()
            .expect("appels du jour")
            .record(model, unix_now());
        let response = self
            .agent
            .post(format!("{}{model}:{method}", self.base))
            .config()
            .timeout_global(Some(self.timeout))
            .build()
            .header("x-goog-api-key", &self.key)
            .header("content-type", "application/json")
            .send(body)
            .map_err(|e| self.network(e))?;
        let status = response.status().as_u16();
        let mut body = response.into_body();
        if status != 200 {
            let text = body.read_to_string().unwrap_or_default();
            return Err(http_error(status, &redact(&text, &self.key)));
        }
        Ok(body)
    }

    fn network(&self, e: ureq::Error) -> TextError {
        network_error(e, self.timeout, &self.key)
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};

    use super::*;

    #[test]
    fn bodies_match_the_measured_settings() {
        let cards: Value =
            serde_json::from_str(&cards_body("[1] Interlocuteur : x", true)).unwrap();
        assert_eq!(
            cards["generationConfig"]["responseMimeType"],
            "application/json"
        );
        assert_eq!(
            cards["generationConfig"]["responseJsonSchema"]["properties"]["fiches"]["items"]["properties"]
                ["type"]["enum"],
            json!(["question", "verification", "terme"])
        );
        assert_eq!(
            cards["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "minimal"
        );
        assert_eq!(cards["systemInstruction"]["parts"][0]["text"], CARDS_SYSTEM);
        assert_eq!(
            cards["contents"][0]["parts"][0]["text"],
            "[1] Interlocuteur : x"
        );
        let ask: Value = serde_json::from_str(&ask_body("y", false)).unwrap();
        assert_eq!(ask["generationConfig"], json!({"maxOutputTokens": 200}));
        assert_eq!(ask["systemInstruction"]["parts"][0]["text"], ASK_SYSTEM);
        assert!(CARDS_SYSTEM.contains("Analyse seulement les nouvelles répliques indiquées"));
        assert!(ASK_SYSTEM.ends_with("corrige-la d'abord."));
    }

    #[test]
    fn cards_are_read_and_malformed_ones_dropped() {
        let text = r#"{"fiches": [{"type": "verification", "replique": 5, "texte": "Elle mesure 330 m."}, {"type": "terme"}]}"#;
        let body = json!({"candidates": [{"content": {"parts": [
            {"text": "réflexion", "thought": true},
            {"text": text}
        ]}}]})
        .to_string();
        let cards = parse_cards(&body).unwrap();
        assert_eq!(cards.len(), 1);
        assert_eq!(
            (cards[0].kind.as_str(), cards[0].reply),
            ("verification", 5)
        );
        let empty = json!({"candidates": [{"content": {"parts": [{"text": "{\"fiches\": []}"}]}}]});
        assert!(parse_cards(&empty.to_string()).unwrap().is_empty());
        let prose = json!({"candidates": [{"content": {"parts": [{"text": "Rien à signaler."}]}}]});
        assert!(matches!(
            parse_cards(&prose.to_string()),
            Err(TextError::Protocol(_))
        ));
    }

    /// Réponse du faux serveur à une connexion.
    enum Reply {
        Http(u16, &'static str, String),
        /// Ne répond jamais (délai dépassé côté client).
        Hang,
        /// Connexion fermée sans réponse.
        Close,
        /// Flux annoncé plus long qu'envoyé, puis connexion fermée.
        Cut(String),
    }

    /// Faux serveur HTTP : une connexion par réponse, dans l'ordre ; garde la
    /// ligne de requête, la clé reçue et le corps de chaque demande.
    struct Fake {
        base: String,
        seen: Arc<Mutex<Vec<(String, String, Value)>>>,
    }

    fn fake(replies: Vec<Reply>) -> Fake {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/v1beta/models/", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            let mut hung = Vec::new();
            for reply in replies {
                let (mut stream, _) = listener.accept().unwrap();
                let (line, key, body) = read_request(&mut stream);
                log.lock().unwrap().push((line, key, body));
                match reply {
                    Reply::Http(status, kind, body) => {
                        let head = format!(
                            "HTTP/1.1 {status} X\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                            body.len()
                        );
                        stream.write_all(head.as_bytes()).unwrap();
                        stream.write_all(body.as_bytes()).unwrap();
                    }
                    Reply::Hang => hung.push(stream),
                    Reply::Close => drop(stream),
                    Reply::Cut(body) => {
                        let head = format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\n\r\n",
                            body.len() + 100
                        );
                        stream.write_all(head.as_bytes()).unwrap();
                        stream.write_all(body.as_bytes()).unwrap();
                    }
                }
            }
            std::thread::sleep(Duration::from_secs(5));
            drop(hung);
        });
        Fake { base, seen }
    }

    fn read_request(stream: &mut TcpStream) -> (String, String, Value) {
        let mut raw = Vec::new();
        let mut byte = [0u8; 1];
        while !raw.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).unwrap();
            raw.push(byte[0]);
        }
        let head = String::from_utf8(raw).unwrap();
        let header = |name: &str| {
            head.lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case(name).then(|| v.trim().to_owned())
                })
                .unwrap_or_default()
        };
        let mut body = vec![0u8; header("content-length").parse().unwrap()];
        stream.read_exact(&mut body).unwrap();
        let line = head.lines().next().unwrap().to_owned();
        (
            line,
            header("x-goog-api-key"),
            serde_json::from_slice(&body).unwrap(),
        )
    }

    fn client(fake: &Fake, backup: Option<&str>) -> (Client, Arc<Mutex<DailyCalls>>) {
        let calls = Arc::new(Mutex::new(DailyCalls::default()));
        let mut c = Client::new(
            "clé-secrète".into(),
            "principal".into(),
            backup.map(str::to_owned),
            calls.clone(),
        );
        c.base = fake.base.clone();
        c.timeout = Duration::from_millis(400);
        (c, calls)
    }

    fn today(calls: &Mutex<DailyCalls>, model: &str) -> u32 {
        let unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        calls.lock().unwrap().count(model, unix)
    }

    fn answer(text: &str) -> String {
        json!({"candidates": [{"content": {"parts": [{"text": text}]}}]}).to_string()
    }

    fn sse(pieces: &[&str]) -> String {
        pieces
            .iter()
            .map(|p| format!("data: {}\r\n\r\n", answer(p)))
            .collect()
    }

    #[test]
    fn cards_go_to_generate_content_with_the_key_in_a_header() {
        let text =
            r#"{"fiches":[{"type":"question","replique":3,"texte":"Environ 52 minutes par an."}]}"#;
        let fake = fake(vec![Reply::Http(200, "application/json", answer(text))]);
        let (c, calls) = client(&fake, None);
        let cards = c.cards("[3] Interlocuteur : 99,99 % ?").unwrap();
        assert_eq!(cards[0].text, "Environ 52 minutes par an.");
        let seen = fake.seen.lock().unwrap();
        assert_eq!(
            seen[0].0,
            "POST /v1beta/models/principal:generateContent HTTP/1.1"
        );
        assert_eq!(seen[0].1, "clé-secrète");
        assert_eq!(
            seen[0].2["contents"][0]["parts"][0]["text"],
            "[3] Interlocuteur : 99,99 % ?"
        );
        assert_eq!(today(&calls, "principal"), 1);
    }

    #[test]
    fn the_answer_is_streamed_piece_by_piece() {
        let fake = fake(vec![Reply::Http(
            200,
            "text/event-stream",
            sse(&["Non, il l'a reçu", " pour l'effet photoélectrique."]),
        )]);
        let (c, _) = client(&fake, None);
        let mut pieces = Vec::new();
        let text = c
            .ask("prompt", &AtomicBool::new(false), &mut |p| {
                pieces.push(p.to_owned())
            })
            .unwrap();
        assert_eq!(
            pieces,
            ["Non, il l'a reçu", " pour l'effet photoélectrique."]
        );
        assert_eq!(text, "Non, il l'a reçu pour l'effet photoélectrique.");
        let seen = fake.seen.lock().unwrap();
        assert_eq!(
            seen[0].0,
            "POST /v1beta/models/principal:streamGenerateContent?alt=sse HTTP/1.1"
        );
        assert_eq!(seen[0].2["generationConfig"]["maxOutputTokens"], 200);
    }

    #[test]
    fn a_cancelled_answer_stops_reading() {
        let fake = fake(vec![Reply::Http(
            200,
            "text/event-stream",
            sse(&["a", "b"]),
        )]);
        let (c, _) = client(&fake, None);
        let cancel = AtomicBool::new(false);
        let result = c.ask("prompt", &cancel, &mut |_| {
            cancel.store(true, Ordering::Relaxed)
        });
        assert_eq!(result, Err(TextError::Cancelled));
    }

    #[test]
    fn the_backup_model_takes_over_on_overload_and_timeout() {
        let fake = fake(vec![
            Reply::Http(
                503,
                "application/json",
                r#"{"error":{"message":"high demand"}}"#.into(),
            ),
            Reply::Http(200, "text/event-stream", sse(&["Réponse de secours."])),
            Reply::Hang,
            Reply::Http(200, "text/event-stream", sse(&["Encore le secours."])),
        ]);
        let (c, calls) = client(&fake, Some("secours"));
        let cancel = AtomicBool::new(false);
        assert_eq!(
            c.ask("p", &cancel, &mut |_| {}).unwrap(),
            "Réponse de secours."
        );
        assert_eq!(
            c.ask("p", &cancel, &mut |_| {}).unwrap(),
            "Encore le secours."
        );
        let models: Vec<String> = fake
            .seen
            .lock()
            .unwrap()
            .iter()
            .map(|s| s.0.clone())
            .collect();
        assert!(models[0].contains("/principal:") && models[1].contains("/secours:"));
        assert!(models[2].contains("/principal:") && models[3].contains("/secours:"));
        // Échecs compris.
        assert_eq!(
            (today(&calls, "principal"), today(&calls, "secours")),
            (2, 2)
        );
    }

    #[test]
    fn a_started_answer_is_never_completed_by_the_backup() {
        let fake = fake(vec![Reply::Cut(sse(&["Le RGPD est entré"]))]);
        let (c, calls) = client(&fake, Some("secours"));
        let mut pieces = Vec::new();
        let result = c.ask("p", &AtomicBool::new(false), &mut |p| {
            pieces.push(p.to_owned())
        });
        assert!(matches!(result, Err(TextError::Protocol(m)) if m.starts_with("flux interrompu")));
        assert_eq!(pieces, ["Le RGPD est entré"]);
        assert_eq!(fake.seen.lock().unwrap().len(), 1);
        assert_eq!(today(&calls, "secours"), 0);
    }

    #[test]
    fn a_connection_cut_before_the_answer_is_tried_again_once() {
        let fake = fake(vec![
            Reply::Close,
            Reply::Http(200, "text/event-stream", sse(&["Environ 52 minutes."])),
            Reply::Close,
            Reply::Close,
        ]);
        let (c, calls) = client(&fake, None);
        let cancel = AtomicBool::new(false);
        assert_eq!(
            c.ask("p", &cancel, &mut |_| {}).unwrap(),
            "Environ 52 minutes."
        );
        assert_eq!(today(&calls, "principal"), 2);
        // Deux coupures de suite : l'erreur, sans 3ᵉ essai.
        assert!(matches!(
            c.ask("p", &cancel, &mut |_| {}),
            Err(TextError::Network(_))
        ));
        assert_eq!(today(&calls, "principal"), 4);
    }

    #[test]
    fn a_model_out_of_daily_quota_is_skipped_until_the_next_day() {
        let daily = "Quota exceeded, limit: 500 requests per day. Please retry in 10h39m49s.";
        let fake = fake(vec![
            Reply::Http(
                429,
                "application/json",
                json!({"error": {"message": daily}}).to_string(),
            ),
            Reply::Http(200, "application/json", answer(r#"{"fiches":[]}"#)),
            Reply::Http(200, "application/json", answer(r#"{"fiches":[]}"#)),
        ]);
        let (c, calls) = client(&fake, Some("secours"));
        assert!(c.cards("p").unwrap().is_empty());
        assert!(c.cards("p").unwrap().is_empty());
        let seen: Vec<String> = fake
            .seen
            .lock()
            .unwrap()
            .iter()
            .map(|s| s.0.clone())
            .collect();
        assert!(seen[0].contains("/principal:"));
        assert!(seen[1].contains("/secours:") && seen[2].contains("/secours:"));
        assert_eq!(
            (today(&calls, "principal"), today(&calls, "secours")),
            (1, 2)
        );
        // Sans secours : refus immédiat, sans appel compté.
        let (alone, calls) = client(&fake, None);
        *alone.models[0].exhausted.lock().unwrap() = Some(quota_day(unix_now()));
        assert!(matches!(
            alone.cards("p"),
            Err(TextError::RateLimited { daily: true, .. })
        ));
        assert_eq!(today(&calls, "principal"), 0);
    }

    #[test]
    fn a_paced_model_lets_the_backup_go_first() {
        let fake = fake(vec![Reply::Http(
            200,
            "application/json",
            answer(r#"{"fiches":[]}"#),
        )]);
        let (c, _) = client(&fake, Some("secours"));
        {
            let mut pacer = c.models[0].pacer.lock().unwrap();
            pacer.learn("limit: 1 requests per minute");
            pacer.record(Instant::now());
        }
        assert!(c.cards("p").unwrap().is_empty());
        assert!(fake.seen.lock().unwrap()[0].0.contains("/secours:"));
        // Sans secours, l'attente s'annule.
        let (alone, _) = client(&fake, None);
        {
            let mut pacer = alone.models[0].pacer.lock().unwrap();
            pacer.learn("limit: 1 requests per minute");
            pacer.record(Instant::now());
        }
        let cancel = AtomicBool::new(true);
        assert_eq!(
            alone.ask("p", &cancel, &mut |_| {}),
            Err(TextError::Cancelled)
        );
    }

    #[test]
    fn errors_without_a_backup_or_not_worth_a_relay_are_returned() {
        let fake = fake(vec![
            Reply::Http(
                503,
                "application/json",
                r#"{"error":{"message":"high demand"}}"#.into(),
            ),
            Reply::Http(
                400,
                "application/json",
                r#"{"error":{"message":"bad request"}}"#.into(),
            ),
        ]);
        let (alone, _) = client(&fake, None);
        assert!(matches!(
            alone.cards("p"),
            Err(TextError::Http { status: 503, .. })
        ));
        let (with_backup, calls) = client(&fake, Some("secours"));
        assert!(matches!(
            with_backup.cards("p"),
            Err(TextError::Http { status: 400, .. })
        ));
        assert_eq!(today(&calls, "secours"), 0);
    }

    #[test]
    fn a_model_refusing_thinking_is_asked_again_without_it() {
        let fake = fake(vec![
            Reply::Http(
                400,
                "application/json",
                r#"{"error":{"message":"Thinking level is not supported for this model."}}"#.into(),
            ),
            Reply::Http(200, "application/json", answer(r#"{"fiches":[]}"#)),
        ]);
        let calls = Arc::new(Mutex::new(DailyCalls::default()));
        let mut c = Client::new(
            "clé-de-test".into(),
            "gemma-essai-assistant".into(),
            None,
            calls,
        );
        c.base = fake.base.clone();
        assert!(c.cards("p").unwrap().is_empty());
        let seen = fake.seen.lock().unwrap();
        assert!(
            seen[0].2["generationConfig"]
                .get("thinkingConfig")
                .is_some()
        );
        assert!(
            seen[1].2["generationConfig"]
                .get("thinkingConfig")
                .is_none()
        );
        assert!(!thinking_allowed("gemma-essai-assistant"));
    }

    #[test]
    fn quota_errors_teach_the_pacer_and_keep_the_key_secret() {
        let message = "Quota exceeded for metric: generate_content_free_tier_requests, limit: 15 requests per minute. Please retry in 30s. Key clé-secrète";
        let fake = fake(vec![Reply::Http(
            429,
            "application/json",
            json!({"error": {"message": message}}).to_string(),
        )]);
        let (c, _) = client(&fake, None);
        match c.cards("p") {
            Err(TextError::RateLimited { daily, message, .. }) => {
                assert!(!daily);
                assert!(!message.contains("clé-secrète"));
            }
            other => panic!("{other:?}"),
        }
        // Limite apprise : 15 appels de plus dans la minute imposent une attente.
        let pacer = &c.models[0].pacer;
        let now = Instant::now();
        for _ in 0..15 {
            pacer.lock().unwrap().record(now);
        }
        assert!(!pacer.lock().unwrap().delay(now).is_zero());
    }

    #[test]
    fn stream_errors_are_reported() {
        assert_eq!(
            stream_text(r#"{"error":{"message":"interrompu"}}"#),
            Err(TextError::Protocol("interrompu".into()))
        );
        assert_eq!(stream_text(&answer("ok")).unwrap(), "ok");
        let fake = fake(vec![Reply::Http(
            200,
            "text/event-stream",
            "data: {\"candidates\":[{\"finishReason\":\"SAFETY\"}]}\r\n\r\n".into(),
        )]);
        let (c, _) = client(&fake, None);
        assert_eq!(
            c.ask("p", &AtomicBool::new(false), &mut |_| {}),
            Err(TextError::Protocol("réponse vide".into()))
        );
    }
}
