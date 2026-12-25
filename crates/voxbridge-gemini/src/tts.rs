//! Lecture à voix haute par Gemini TTS : API Interactions en flux (événements
//! SSE), PCM 16 bits 24 kHz mono reçu par morceaux pendant la synthèse.
//!
//! Vérifié au spike S-h (2026-10-16) : `store: false` fait passer le premier
//! audio de ~2,1 s à ~0,7 s (et rien n'est conservé chez Google) ; fixer la
//! langue ne change rien. Niveau gratuit de `gemini-3.8-flash-lite-tts` :
//! 3 requêtes par minute, les requêtes refusées comptant aussi.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;
use serde_json::json;
use voxbridge_core::i18n::{colon, tr};
use voxbridge_core::pcm::i16_to_f32;
use voxbridge_core::text::sentence_ends;

use crate::http::{MAX_ANSWER, agent, body_error, error_message, network_cause, read_cause};
use crate::session::redact;
use crate::wording;

const INTERACTIONS_ENDPOINT: &str = concat!(rest_base!(), "/interactions");
const VOICES_ENDPOINT: &str = concat!(rest_base!(), "/voices");

/// Fréquence de l'audio produit (audio/l16 par défaut en flux).
pub const TTS_RATE: u32 = 24_000;

/// Texte envoyé en une requête au plus : ≈ 6 min de parole (16 caractères par
/// seconde mesurés au spike S-h), soit ≈ 9 400 jetons audio (25 par seconde)
/// pour une sortie limitée à 16 384 (≈ 11 min). Peu de requêtes pour un long
/// texte : le niveau gratuit n'en permet que 10 par jour et par modèle.
pub const MAX_CHUNK_CHARS: usize = 6_000;

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum TtsError {
    #[error("{}", tr!("gemini_tts.reading_cancelled"))]
    Cancelled,
    #[error("{}", quota_reached(.message))]
    RateLimited {
        /// Délai indiqué par le serveur (« Please retry in 28s »).
        retry_after: Option<Duration>,
        /// Limite annoncée (« limit: 3 requests per minute »).
        quota: Option<(usize, QuotaPeriod)>,
        message: String,
    },
    #[error("{}", wording::http_refusal(*.status, .message))]
    Http { status: u16, message: String },
    /// La cause, déjà en clair ([`crate::network_cause`]).
    #[error("{0}")]
    Network(String),
    #[error("{}", wording::unexpected(.0))]
    Protocol(String),
}

fn quota_reached(message: &str) -> String {
    tr!("gemini_tts.gemini_quota_reached")
}

/// Corps de la requête de synthèse (en flux, sans conservation).
pub fn request_body(model: &str, voice: &str, text: &str) -> String {
    json!({
        "model": model,
        "input": [{"type": "user_input", "content": [{"type": "text", "text": text}]}],
        "response_format": {"type": "audio"},
        "generation_config": {"speech_config": [{"voice": voice}]},
        "stream": true,
        "store": false,
    })
    .to_string()
}

/// Ce qu'apporte un événement SSE.
#[derive(Debug, Clone, PartialEq)]
pub enum SseEvent {
    /// Octets PCM16 little-endian.
    Audio(Vec<u8>),
    Completed,
    Error(String),
    Other,
}

/// Interprète la charge d'une ligne `data:`.
pub fn parse_event(data: &str) -> Result<SseEvent, TtsError> {
    #[derive(Deserialize)]
    struct Event {
        event_type: Option<String>,
        delta: Option<Delta>,
        error: Option<serde_json::Value>,
    }
    #[derive(Deserialize)]
    struct Delta {
        #[serde(rename = "type")]
        kind: Option<String>,
        data: Option<String>,
    }
    let event: Event =
        serde_json::from_str(data).map_err(|e| TtsError::Protocol(wording::event(&e)))?;
    match event.event_type.as_deref() {
        Some("step.delta") => match event.delta {
            Some(Delta {
                kind: Some(kind),
                data: Some(data),
            }) if kind == "audio" => STANDARD
                .decode(data)
                .map(SseEvent::Audio)
                .map_err(|e| TtsError::Protocol(format!("audio base64{}{e}", colon()))),
            _ => Ok(SseEvent::Other),
        },
        Some("interaction.completed") => Ok(SseEvent::Completed),
        Some("error") => Ok(SseEvent::Error(event.error.map_or_else(
            || tr!("gemini_tts.error_without_details").to_owned(),
            |e| error_message(&e),
        ))),
        _ => Ok(SseEvent::Other),
    }
}

/// Période d'un quota de requêtes. Niveau gratuit de
/// `gemini-3.8-flash-lite-tts` (relevé le 2026-10-16) : 3 par minute et
/// 10 par jour ; le quota quotidien revient à minuit, heure du Pacifique.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuotaPeriod {
    Minute,
    Day,
}

/// Limite annoncée dans un message de quota (« limit: 3 requests per minute »,
/// « limit: 10 requests per day »).
pub fn quota_limit(message: &str) -> Option<(usize, QuotaPeriod)> {
    let rest = &message[message.find("limit: ")? + "limit: ".len()..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let limit = digits.parse().ok().filter(|&n| n > 0)?;
    let period = &rest[digits.len()..];
    if period.starts_with(" requests per minute") {
        Some((limit, QuotaPeriod::Minute))
    } else if period.starts_with(" requests per day") {
        Some((limit, QuotaPeriod::Day))
    } else {
        None
    }
}

/// Rythme des requêtes TTS : au plus `limit` requêtes par minute glissante,
/// refusées comprises. Le délai annoncé par le serveur n'est pas fiable (au
/// spike : nouveau refus après l'attente de « retry in 28s ») ; la fenêtre
/// glissante de 60 s explique les refus observés. La limite, inconnue au
/// départ (elle dépend du niveau du compte), est lue dans le premier refus.
#[derive(Debug, Default)]
pub struct Pacer {
    limit: Option<usize>,
    sent: VecDeque<Instant>,
}

const PACER_WINDOW: Duration = Duration::from_secs(60);
const PACER_MARGIN: Duration = Duration::from_secs(1);

impl Pacer {
    /// Attente avant la prochaine requête (nulle tant que la limite est inconnue).
    pub fn delay(&self, now: Instant) -> Duration {
        let Some(limit) = self.limit else {
            return Duration::ZERO;
        };
        let recent: Vec<Instant> = self
            .sent
            .iter()
            .copied()
            .filter(|&t| now.saturating_duration_since(t) < PACER_WINDOW)
            .collect();
        if recent.len() < limit {
            return Duration::ZERO;
        }
        // La plus ancienne des `limit` dernières doit sortir de la fenêtre.
        let oldest = recent[recent.len() - limit];
        (oldest + PACER_WINDOW + PACER_MARGIN).saturating_duration_since(now)
    }

    pub fn record(&mut self, at: Instant) {
        self.sent.push_back(at);
        while self.sent.len() > 64 {
            self.sent.pop_front();
        }
    }

    /// Retient la limite d'un message de quota.
    pub fn learn(&mut self, message: &str) {
        if let Some((limit, QuotaPeriod::Minute)) = quota_limit(message) {
            self.limit = Some(limit);
        }
    }
}

/// Délai d'attente annoncé dans un message de quota (« retry in 28s »,
/// « retry in 1.5s », « retry in 10h39m49s »).
pub fn retry_after(message: &str) -> Option<Duration> {
    let mut rest = &message[message.find("retry in ")? + "retry in ".len()..];
    let mut seconds = 0.0;
    let mut parts = 0;
    loop {
        let number: String = rest
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect();
        let Ok(value) = number.parse::<f64>() else {
            break;
        };
        let unit = &rest[number.len()..];
        let (factor, len) = if unit.starts_with("ms") {
            (0.001, 2)
        } else if unit.starts_with('h') {
            (3600.0, 1)
        } else if unit.starts_with('m') {
            (60.0, 1)
        } else if unit.starts_with('s') {
            (1.0, 1)
        } else {
            break;
        };
        seconds += value * factor;
        parts += 1;
        rest = &unit[len..];
    }
    // Délai lu dans un message du serveur : une valeur démesurée ne passe pas.
    (parts > 0)
        .then(|| Duration::try_from_secs_f64(seconds).ok())
        .flatten()
}

/// Convertit des octets PCM16 LE en échantillons ; un octet impair est gardé
/// dans `carry` pour le morceau suivant.
fn pcm16_to_f32(carry: &mut Option<u8>, mut bytes: &[u8], out: &mut Vec<f32>) {
    out.clear();
    if let Some(low) = carry.take() {
        match bytes.split_first() {
            Some((&high, rest)) => {
                out.push(i16_to_f32(i16::from_le_bytes([low, high])));
                bytes = rest;
            }
            None => {
                *carry = Some(low);
                return;
            }
        }
    }
    let (pairs, rest) = bytes.as_chunks::<2>();
    out.extend(pairs.iter().map(|&p| i16_to_f32(i16::from_le_bytes(p))));
    *carry = rest.first().copied();
}

/// Flux muet au-delà : la lecture échoue (comme les voix des services), sans
/// attendre le délai total de la réponse.
const SPEAK_SILENCE: Duration = Duration::from_secs(60);
/// Un arrêt demandé est vu au plus tard après ce temps.
const CANCEL_CHECK: Duration = Duration::from_millis(100);

/// Une ligne de la réponse, ou pourquoi elle n'en donnera plus.
type Line = Result<String, TtsError>;

/// Synthétise `text` et passe l'audio (f32 à [`TTS_RATE`] Hz) à `on_audio` au
/// fil de la réception. `cancel` interrompt la lecture.
pub fn speak(
    api_key: &str,
    model: &str,
    voice: &str,
    text: &str,
    cancel: &AtomicBool,
    on_audio: impl FnMut(&[f32]),
) -> Result<(), TtsError> {
    // La requête a son fil : une connexion muette ne retient ni l'arrêt ni
    // l'échec.
    let (lines, received) = mpsc::channel();
    let key = api_key.to_owned();
    let body = request_body(model, voice, text);
    std::thread::Builder::new()
        .name("voix-gemini".into())
        .spawn(move || {
            if let Err(why) = receive(&key, body, &lines) {
                let _ = lines.send(Err(why));
            }
        })
        .map_err(|e| TtsError::Network(e.to_string()))?;
    play(&received, SPEAK_SILENCE, cancel, api_key, on_audio)
}

/// La requête, puis sa réponse ligne par ligne, tant que quelqu'un écoute.
fn receive(api_key: &str, body: String, lines: &mpsc::Sender<Line>) -> Result<(), TtsError> {
    let response = agent()
        .post(INTERACTIONS_ENDPOINT)
        .header("x-goog-api-key", api_key)
        .header("content-type", "application/json")
        .send(body)
        .map_err(|e| TtsError::Network(redact(&network_cause(&e), api_key)))?;
    let status = response.status().as_u16();
    if status != 200 {
        let body = response.into_body().read_to_string().unwrap_or_default();
        return Err(http_error(status, &redact(&body, api_key)));
    }
    let body = response.into_body().into_with_config().limit(MAX_ANSWER);
    for line in BufReader::new(body.reader()).lines() {
        let line = line.map_err(|e| TtsError::Network(read_cause(&e)))?;
        if lines.send(Ok(line)).is_err() {
            break;
        }
    }
    Ok(())
}

/// L'audio des lignes reçues, jusqu'à la fin annoncée.
fn play(
    lines: &mpsc::Receiver<Line>,
    silence: Duration,
    cancel: &AtomicBool,
    api_key: &str,
    mut on_audio: impl FnMut(&[f32]),
) -> Result<(), TtsError> {
    let mut carry = None;
    let mut samples = Vec::new();
    let mut heard = Instant::now();
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(TtsError::Cancelled);
        }
        let line = match lines.recv_timeout(CANCEL_CHECK) {
            Ok(line) => line?,
            Err(RecvTimeoutError::Timeout) if heard.elapsed() < silence => continue,
            Err(RecvTimeoutError::Timeout) => {
                return Err(TtsError::Network(tr!("i18n.no_answer").into()));
            }
            Err(RecvTimeoutError::Disconnected) => break,
        };
        if let Some(data) = line.strip_prefix("data:") {
            match parse_event(data.trim())? {
                SseEvent::Audio(bytes) => {
                    pcm16_to_f32(&mut carry, &bytes, &mut samples);
                    if !samples.is_empty() {
                        on_audio(&samples);
                    }
                }
                SseEvent::Completed => return Ok(()),
                SseEvent::Error(message) => {
                    return Err(TtsError::Protocol(redact(&message, api_key)));
                }
                SseEvent::Other => {}
            }
        }
        // Après le traitement : jouer un bloc n'est pas du silence.
        heard = Instant::now();
    }
    Err(TtsError::Network(
        tr!("gemini_tts.stream_cut_before_the_end").into(),
    ))
}

fn http_error(status: u16, body: &str) -> TtsError {
    let message = body_error(body);
    if status == 429 {
        TtsError::RateLimited {
            retry_after: retry_after(&message),
            quota: quota_limit(&message),
            message,
        }
    } else {
        TtsError::Http { status, message }
    }
}

/// Voix de la bibliothèque Gemini TTS.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Voice {
    pub id: String,
    #[serde(default)]
    pub language_code: String,
    #[serde(default)]
    pub gender: String,
    #[serde(default)]
    pub pitch: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Deserialize)]
struct VoicePage {
    #[serde(default)]
    voices: Vec<Voice>,
    /// `next_page_token` (vérifié le 2026-10-16) ; l'autre forme par prudence.
    #[serde(alias = "nextPageToken")]
    next_page_token: Option<String>,
}

/// Voix dont la langue est l'une de `languages` (par exemple `fr-FR`), triées
/// par identifiant ; toutes les pages de la bibliothèque sont lues.
pub fn list_voices(api_key: &str, languages: &[&str]) -> Result<Vec<Voice>, TtsError> {
    let agent = agent();
    let mut voices = Vec::new();
    let mut token: Option<String> = None;
    // Garde-fou : la bibliothèque compte ~2 100 voix, soit ~42 pages de 50.
    for _ in 0..200 {
        let mut request = agent
            .get(VOICES_ENDPOINT)
            .header("x-goog-api-key", api_key)
            .query("pageSize", "50");
        if let Some(token) = &token {
            request = request.query("pageToken", token);
        }
        let response = request
            .call()
            .map_err(|e| TtsError::Network(redact(&network_cause(&e), api_key)))?;
        let status = response.status().as_u16();
        let body = response
            .into_body()
            .read_to_string()
            .map_err(|e| TtsError::Network(network_cause(&e)))?;
        if status != 200 {
            return Err(http_error(status, &redact(&body, api_key)));
        }
        let page: VoicePage = serde_json::from_str(&body)
            .map_err(|e| TtsError::Protocol(tr!("gemini_tts.voice_list")))?;
        voices.extend(
            page.voices
                .into_iter()
                .filter(|v| languages.contains(&v.language_code.as_str())),
        );
        match page.next_page_token.filter(|t| !t.is_empty()) {
            Some(next) => token = Some(next),
            None => {
                voices.sort_by_key(|v| natural_key(&v.id));
                return Ok(voices);
            }
        }
    }
    Err(TtsError::Protocol(
        tr!("gemini_tts.endless_voice_list").into(),
    ))
}

/// Clé de tri « naturelle » : `fr-fr-advisor-2` avant `fr-fr-advisor-10`.
fn natural_key(id: &str) -> (String, u32) {
    let digits = id.len() - id.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    let (stem, number) = id.split_at(id.len() - digits);
    (stem.to_owned(), number.parse().unwrap_or(0))
}

/// Découpe `text` en morceaux d'au plus `max_chars` caractères, de préférence
/// entre paragraphes, sinon entre phrases, sinon entre mots.
pub fn split_text(text: &str, max_chars: usize) -> Vec<String> {
    // Un morceau d'aucun caractère ne ferait jamais avancer la découpe.
    let max_chars = max_chars.max(1);
    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut current_len = 0;
    for piece in pieces(text.trim(), max_chars) {
        let len = piece.chars().count();
        if current_len > 0 && current_len + len > max_chars {
            chunks.push(std::mem::take(&mut current).trim().to_owned());
            current_len = 0;
        }
        current.push_str(piece);
        current_len += len;
    }
    if !current.trim().is_empty() {
        chunks.push(current.trim().to_owned());
    }
    chunks
}

/// Morceaux insécables d'au plus `max_chars` caractères, séparateurs compris
/// (leur concaténation redonne le texte).
fn pieces(text: &str, max_chars: usize) -> Vec<&str> {
    let mut out = Vec::new();
    for paragraph in split_after(text, |s, i| s[i..].starts_with("\n\n")) {
        if paragraph.chars().count() <= max_chars {
            out.push(paragraph);
            continue;
        }
        // Une phrase finie, ou une ligne : une liste n'a pas de ponctuation.
        let ends = sentence_ends(paragraph);
        for sentence in split_after(paragraph, |s, i| {
            ends.binary_search(&i).is_ok() || s[..i].ends_with('\n')
        }) {
            if sentence.chars().count() <= max_chars {
                out.push(sentence);
                continue;
            }
            for word in split_after(sentence, |s, i| {
                s[i..].starts_with(char::is_whitespace) && !s[..i].ends_with(char::is_whitespace)
            }) {
                if word.chars().count() <= max_chars {
                    out.push(word);
                } else {
                    // Mot plus long que la limite : coupé brutalement.
                    let mut rest = word;
                    while !rest.is_empty() {
                        let end = rest
                            .char_indices()
                            .nth(max_chars)
                            .map_or(rest.len(), |(i, _)| i);
                        out.push(&rest[..end]);
                        rest = &rest[end..];
                    }
                }
            }
        }
    }
    out
}

/// Coupe `text` aux positions (frontières de caractère) où `at` est vrai ;
/// la coupure se fait juste avant la position.
fn split_after(text: &str, at: impl Fn(&str, usize) -> bool) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    for (i, _) in text.char_indices().skip(1) {
        if at(text, i) {
            out.push(&text[start..i]);
            start = i;
        }
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoints_are_unchanged_by_the_api_version_constant() {
        // Adresses écrites en entier avant la constante `api_version!` ; celle
        // de la WebSocket est vérifiée par l'essai réel de la clé.
        assert_eq!(
            INTERACTIONS_ENDPOINT,
            "https://generativelanguage.googleapis.com/v1beta/interactions"
        );
        assert_eq!(
            VOICES_ENDPOINT,
            "https://generativelanguage.googleapis.com/v1beta/voices"
        );
        assert_eq!(
            crate::protocol::WS_ENDPOINT,
            "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent"
        );
        assert_eq!(
            crate::models::MODELS_ENDPOINT,
            "https://generativelanguage.googleapis.com/v1beta/models"
        );
    }

    #[test]
    fn request_streams_without_storage() {
        let body: serde_json::Value =
            serde_json::from_str(&request_body("m", "fr-fr-advisor-1", "Salut « toi »")).unwrap();
        assert_eq!(body["stream"], true);
        assert_eq!(body["store"], false);
        assert_eq!(body["model"], "m");
        assert_eq!(
            body["generation_config"]["speech_config"][0]["voice"],
            "fr-fr-advisor-1"
        );
        assert_eq!(body["input"][0]["content"][0]["text"], "Salut « toi »");
        assert_eq!(body["response_format"]["type"], "audio");
    }

    #[test]
    fn events_from_a_real_stream() {
        // Formes relevées au spike S-h (données raccourcies).
        let audio = r#"{"event_type":"step.delta","index":0,"delta":{"type":"audio","data":"AAD/fw==","mime_type":"audio/l16"}}"#;
        assert_eq!(
            parse_event(audio).unwrap(),
            SseEvent::Audio(vec![0, 0, 0xff, 0x7f])
        );
        let done = r#"{"interaction":{"id":"v1_x","status":"completed"},"event_type":"interaction.completed"}"#;
        assert_eq!(parse_event(done).unwrap(), SseEvent::Completed);
        let start = r#"{"index":0,"step":{"type":"model_output"},"event_type":"step.start"}"#;
        assert_eq!(parse_event(start).unwrap(), SseEvent::Other);
        let error =
            r#"{"event_type":"error","error":{"message":"Internal error","code":"internal"}}"#;
        assert_eq!(
            parse_event(error).unwrap(),
            SseEvent::Error("Internal error".into())
        );
        assert!(matches!(
            parse_event("pas du json"),
            Err(TtsError::Protocol(_))
        ));
    }

    #[test]
    fn quota_message_gives_the_delay() {
        // Message réel (2026-10-16).
        let body = r#"{"error":{"message":"Rate limit exceeded for model gemini-3.8-flash-lite-tts (limit: 3 requests per minute on Free Tier). Please retry in 28s or upgrade your tier at https://ai.dev/rate-limit.","code":"too_many_requests"}}"#;
        match http_error(429, body) {
            TtsError::RateLimited {
                retry_after,
                quota,
                message,
            } => {
                assert_eq!(retry_after, Some(Duration::from_secs(28)));
                assert_eq!(quota, Some((3, QuotaPeriod::Minute)));
                assert!(message.starts_with("Rate limit exceeded"));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            retry_after("Please retry in 1.5s"),
            Some(Duration::from_millis(1500))
        );
        assert_eq!(
            retry_after("retry in 250ms"),
            Some(Duration::from_millis(250))
        );
        assert_eq!(retry_after("no delay"), None);
        // Trop grand pour une durée : ignoré, sans panique.
        assert_eq!(retry_after(&format!("retry in {}s", "9".repeat(40))), None);
        // Quota quotidien (message réel, 2026-10-16).
        let daily = "Rate limit exceeded for model gemini-3.8-flash-lite-tts (limit: 10 requests per day on Free Tier). Please retry in 10h39m49s or upgrade your tier at https://ai.dev/rate-limit.";
        assert_eq!(
            retry_after(daily),
            Some(Duration::from_secs(10 * 3600 + 39 * 60 + 49))
        );
        assert_eq!(quota_limit(daily), Some((10, QuotaPeriod::Day)));
        assert_eq!(retry_after("retry in 1m5s"), Some(Duration::from_secs(65)));
        assert_eq!(
            http_error(400, "pas du json"),
            TtsError::Http {
                status: 400,
                message: "pas du json".into()
            }
        );
    }

    #[test]
    fn odd_byte_counts_carry_over() {
        let mut carry = None;
        let mut out = Vec::new();
        pcm16_to_f32(&mut carry, &[0x00, 0x40, 0x00], &mut out);
        assert_eq!(out, vec![0.5]);
        assert_eq!(carry, Some(0x00));
        pcm16_to_f32(&mut carry, &[0xc0], &mut out);
        assert_eq!(out, vec![-0.5]);
        assert_eq!(carry, None);
        pcm16_to_f32(&mut carry, &[0x01], &mut out);
        assert!(out.is_empty());
        pcm16_to_f32(&mut carry, &[], &mut out);
        assert_eq!(carry, Some(0x01));
    }

    #[test]
    fn short_text_is_one_chunk() {
        assert_eq!(split_text("  Bonjour.  ", 100), vec!["Bonjour."]);
        assert!(split_text("   ", 100).is_empty());
    }

    /// Ce qui finit une phrase est la règle commune : ni « M. », ni entre deux
    /// mots quand la langue a sa propre ponctuation ; une liste, à la ligne.
    #[test]
    fn long_text_is_cut_where_a_sentence_or_a_line_ends() {
        assert_eq!(
            split_text("Il vient. Appelez M. Martin ce soir.", 28),
            ["Il vient.", "Appelez M. Martin ce soir."]
        );
        assert_eq!(
            split_text("यह पहला है। यह दूसरा है।", 14),
            ["यह पहला है।", "यह दूसरा है।"]
        );
        assert_eq!(
            split_text("- du pain\n- du lait frais", 20),
            ["- du pain", "- du lait frais"]
        );
    }

    #[test]
    fn long_text_splits_at_paragraphs_then_sentences_then_words() {
        // Aucune limite valable : un caractère à la fois, pas de boucle.
        assert_eq!(split_text("ab", 0), ["a", "b"]);
        let text = "Un deux. Trois quatre.\n\nCinq six sept huit neuf.";
        assert_eq!(
            split_text(text, 30),
            vec!["Un deux. Trois quatre.", "Cinq six sept huit neuf."]
        );
        assert_eq!(
            split_text(text, 12),
            vec![
                "Un deux.",
                "Trois",
                "quatre.",
                "Cinq six",
                "sept huit",
                "neuf."
            ]
        );
        assert_eq!(split_text("abcdefgh", 3), vec!["abc", "def", "gh"]);
        assert_eq!(
            split_text("你好。今天好吗？很好。", 6),
            vec!["你好。", "今天好吗？", "很好。"]
        );
        // Rien n'est perdu ni dépassé.
        let long = "Phrase numéro un, assez longue. ".repeat(300);
        let chunks = split_text(&long, MAX_CHUNK_CHARS);
        assert!(chunks.iter().all(|c| c.chars().count() <= MAX_CHUNK_CHARS));
        let words = |s: &str| s.split_whitespace().map(str::to_owned).collect::<Vec<_>>();
        assert_eq!(words(&chunks.join(" ")), words(&long));
    }

    #[test]
    fn quota_limit_is_read_from_the_refusal() {
        let message = "Rate limit exceeded for model gemini-3.8-flash-lite-tts (limit: 3 requests per minute on Free Tier). Please retry in 28s";
        assert_eq!(quota_limit(message), Some((3, QuotaPeriod::Minute)));
        assert_eq!(quota_limit("limit: 10 requests per hour"), None);
        assert_eq!(quota_limit("rien"), None);
        // Un quota quotidien ne règle pas le rythme par minute.
        let mut pacer = Pacer::default();
        pacer.learn("limit: 10 requests per day");
        pacer.record(Instant::now());
        assert_eq!(pacer.delay(Instant::now()), Duration::ZERO);
    }

    #[test]
    fn pacer_spaces_requests_once_the_limit_is_known() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let mut pacer = Pacer::default();
        for i in 0..4 {
            pacer.record(t0 + s(i));
        }
        // Limite inconnue : aucune attente.
        assert_eq!(pacer.delay(t0 + s(4)), Duration::ZERO);
        pacer.learn("(limit: 3 requests per minute on Free Tier)");
        // Requêtes à 0, 1, 2, 3 s : la 2e des 3 dernières (1 s) sort à 61 s.
        assert_eq!(pacer.delay(t0 + s(4)), s(61 + 1 - 4));
        assert_eq!(pacer.delay(t0 + s(62)), Duration::ZERO);
        assert_eq!(pacer.delay(t0 + s(70)), Duration::ZERO);
    }

    #[test]
    fn voice_page_has_a_snake_case_token() {
        // Forme réelle (2026-10-16), raccourcie.
        let page: VoicePage = serde_json::from_str(
            r#"{"voices":[{"id":"fr-fr-advisor-1","type":"prebuilt","display_name":"Advisor 1","language_code":"fr-FR","gender":"female","pitch":"medium","description":"Voice is natural and clear."}],"next_page_token":"ERh6R"}"#,
        )
        .unwrap();
        assert_eq!(page.next_page_token.as_deref(), Some("ERh6R"));
        assert_eq!(page.voices[0].language_code, "fr-FR");
        assert_eq!(page.voices[0].gender, "female");
    }

    #[test]
    fn voices_sort_naturally() {
        let mut ids = ["fr-fr-advisor-10", "fr-fr-advisor-2", "fr-fr-advisor-1"];
        ids.sort_by_key(|id| natural_key(id));
        assert_eq!(
            ids,
            ["fr-fr-advisor-1", "fr-fr-advisor-2", "fr-fr-advisor-10"]
        );
    }

    /// Flux qui se tait sans se fermer : échec après le silence, et un arrêt
    /// demandé n'attend pas.
    #[test]
    fn a_stalled_stream_fails_and_stop_does_not_wait() {
        let (lines, received) = mpsc::channel::<Line>();
        lines.send(Ok(": rien".into())).unwrap();
        let cancel = AtomicBool::new(false);
        let quiet = Duration::from_millis(200);
        let t = Instant::now();
        let failed = play(&received, quiet, &cancel, "cle", |_| {});
        assert!(matches!(failed, Err(TtsError::Network(_))), "{failed:?}");
        assert!(t.elapsed() >= quiet);
        cancel.store(true, Ordering::Relaxed);
        let t = Instant::now();
        let stopped = play(&received, Duration::from_secs(60), &cancel, "cle", |_| {});
        assert!(matches!(stopped, Err(TtsError::Cancelled)), "{stopped:?}");
        assert!(t.elapsed() < Duration::from_secs(1));
        // Flux fermé sans sa fin annoncée : coupé.
        cancel.store(false, Ordering::Relaxed);
        drop(lines);
        let cut = play(&received, quiet, &cancel, "cle", |_| {});
        assert!(matches!(cut, Err(TtsError::Network(_))), "{cut:?}");
    }
}
