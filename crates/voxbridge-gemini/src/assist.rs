//! Assistant en direct (D5) : demandes au modèle texte, Gemini ou d'un
//! service compatible OpenAI ou Anthropic.
//!
//! - Fiches du mode auto : `generateContent`, réponse JSON imposée
//!   (`responseJsonSchema`, accepté par tous les modèles essayés en S-i) ;
//!   chez un service compatible OpenAI, `chat/completions` avec
//!   `response_format` en `json_schema` strict (essai E9) ; compatible
//!   Anthropic, `messages` avec `output_config` en `json_schema`.
//! - Réponse « à dire » du mode sollicité : `streamGenerateContent?alt=sse`,
//!   passée morceau par morceau (le flux réduit surtout le pire cas, S-i) ;
//!   chez un service, `chat/completions` (E9) ou `messages`, en flux
//!   (`stream`).
//!
//! Consignes et corps de requête de `spike_assistant` (mesures S-i),
//! réflexion minimale quand le modèle l'accepte, délai de 20 s (un résumé ou
//! une consigne : tant que la réponse avance, [`Patience`]), connexion gardée
//! ouverte (un seul `ureq::Agent`). Un modèle de secours, s'il est
//! choisi, prend le relais sur quota, erreur du serveur, délai dépassé ou
//! panne réseau (non mesuré : pendant les essais, tous les modèles texte
//! étaient saturés en même temps) ; une coupure avant la réponse est
//! d'abord réessayée une fois sur le même modèle. Chaque appel, échec compris, est compté
//! dans les appels du jour.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use voxbridge_core::assistant::RawCard;
use voxbridge_core::i18n::{self, tr};
use voxbridge_core::quota::{DailyCalls, quota_day};
use voxbridge_core::sync::LockExt as _;

use crate::http::{
    answer_text, body_error, direct_if_local, limit_thinking, network_cause, reason, short,
};
use crate::lines::{self, Next};
use crate::quota::{Pacer, QuotaPeriod};
use crate::session::redact;
use crate::text::{TextError, http_error, refuses_thinking, thinking_allowed};
use crate::wording;

const MODELS_BASE: &str = concat!(rest_base!(), "/models/");

/// Délai d'une demande (celui des mesures).
pub const TIMEOUT: Duration = Duration::from_secs(20);

/// Pas de l'attente imposée par le régulateur (annulation possible entre deux).
const PACE_STEP: Duration = Duration::from_millis(100);

/// Longueur maximale de la réponse « à dire » (jetons).
const ASK_MAX_TOKENS: u32 = 200;

/// Longueur maximale d'un résumé ou d'une réponse sur la conversation
/// (jetons, réflexion comprise chez les modèles qui la comptent ici) : 300 à
/// 550 dans l'essai.
const RECAP_MAX_TOKENS: u32 = 8192;

/// Silence au plus pendant un résumé ou une consigne : la première réponse est
/// venue en 8 s dans l'essai avec Gemini 3.5 Flash Lite, tout le résumé en
/// 70 s avec 3.8 Flash ; un modèle de l'ordinateur lit d'abord tout le texte.
const RECAP_SILENCE: Duration = Duration::from_secs(120);

/// Silences attendus d'un serveur qui n'envoie que de l'entretien
/// ([`content`]) : un modèle de l'ordinateur en envoie pendant qu'il lit un
/// long texte (dix minutes pour un résumé), un serveur bloqué aussi.
const KEPT_ALIVE: u32 = 5;

/// Réponse la plus longue : [`RECAP_MAX_TOKENS`] à deux ou trois jetons par
/// seconde.
const LONGEST: Duration = Duration::from_secs(3600);

/// Ce qu'une demande peut attendre.
#[derive(Debug, Clone, Copy)]
enum Patience {
    /// En tout, lecture de la réponse comprise.
    Total(Duration),
    /// Sans rien recevoir : une longue réponse qui avance n'est pas coupée.
    Silence(Duration),
}

impl Patience {
    fn limit(self) -> Duration {
        let (Self::Total(limit) | Self::Silence(limit)) = self;
        limit
    }

    fn set<B>(self, request: ureq::RequestBuilder<B>) -> ureq::RequestBuilder<B> {
        let config = request.config();
        match self {
            Self::Total(limit) => config.timeout_global(Some(limit)).build(),
            // Le silence dans la réponse est mesuré ligne à ligne
            // ([`lines::next`]) ; [`LONGEST`] libère le fil qui lit.
            Self::Silence(limit) => config
                .timeout_resolve(Some(limit))
                .timeout_connect(Some(limit))
                .timeout_send_body(Some(limit))
                .timeout_recv_response(Some(limit))
                .timeout_recv_body(Some(LONGEST))
                .build(),
        }
    }
}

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

/// [`CARDS_SYSTEM`] dans la langue de l'interface.
fn cards_system() -> String {
    i18n::in_answer_language(CARDS_SYSTEM)
}

/// [`ASK_SYSTEM`] dans la langue de l'interface.
pub fn ask_system() -> String {
    i18n::in_answer_language(ASK_SYSTEM)
}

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
    limit_thinking(&mut generation, minimal_thinking);
    json!({
        "contents": [{"role": "user", "parts": [{"text": prompt}]}],
        "generationConfig": generation,
        "systemInstruction": {"parts": [{"text": cards_system()}]},
    })
    .to_string()
}

/// Schéma des fiches en mode strict : propriétés en plus refusées à chaque
/// niveau (essai E9 avec Mistral).
fn strict_cards_schema() -> Value {
    let mut schema = cards_schema();
    schema["additionalProperties"] = json!(false);
    schema["properties"]["fiches"]["items"]["additionalProperties"] = json!(false);
    schema
}

/// Corps de la demande de fiches à un service compatible OpenAI (E9).
pub fn chat_cards_body(model: &str, prompt: &str) -> String {
    json!({
        "model": model,
        "messages": [
            {"role": "system", "content": cards_system()},
            {"role": "user", "content": prompt},
        ],
        "response_format": {"type": "json_schema", "json_schema": {
            "name": "fiches",
            "schema": strict_cards_schema(),
            "strict": true,
        }},
    })
    .to_string()
}

/// Longueur maximale d'une réponse chez un service compatible OpenAI, sous le
/// nom que tous connaissent, puis sous celui qu'OpenAI exige de ses modèles
/// qui réfléchissent (ils refusent le premier).
pub const MAX_TOKENS: &str = "max_tokens";
pub const MAX_COMPLETION_TOKENS: &str = "max_completion_tokens";

/// Le refus (HTTP 400, son message) demande [`MAX_COMPLETION_TOKENS`].
pub fn wants_completion_tokens(message: &str) -> bool {
    message.contains(MAX_COMPLETION_TOKENS)
}

/// `limit` : le nom de la longueur maximale, et sa valeur.
fn chat_text_body(model: &str, system: &str, limit: (&str, u32), prompt: &str) -> String {
    let mut body = json!({
        "model": model,
        "stream": true,
        "messages": [
            {"role": "system", "content": system},
            {"role": "user", "content": prompt},
        ],
    });
    body[limit.0] = json!(limit.1);
    body.to_string()
}

/// Version de l'API Anthropic demandée : la plus répandue chez les services
/// compatibles, toujours acceptée par Anthropic.
pub const ANTHROPIC_VERSION: &str = "2023-06-01";

/// Place laissée à la réflexion d'un modèle qui la compte dans la longueur
/// maximale (jetons) : sans elle, 200 jetons peuvent y passer en entier.
const THINKING_ROOM: u32 = 4096;

/// Corps de la demande de fiches à un service compatible Anthropic.
pub fn anthropic_cards_body(model: &str, prompt: &str) -> String {
    json!({
        "model": model,
        "max_tokens": RECAP_MAX_TOKENS,
        "system": cards_system(),
        "messages": [{"role": "user", "content": prompt}],
        "output_config": {"format": {
            "type": "json_schema",
            "schema": strict_cards_schema(),
        }},
    })
    .to_string()
}

fn anthropic_text_body(model: &str, system: &str, max_tokens: u32, prompt: &str) -> String {
    json!({
        "model": model,
        "stream": true,
        "max_tokens": max_tokens,
        "system": system,
        "messages": [{"role": "user", "content": prompt}],
    })
    .to_string()
}

fn text_body(system: &str, max_tokens: u32, prompt: &str, minimal_thinking: bool) -> String {
    let mut generation = json!({"maxOutputTokens": max_tokens});
    limit_thinking(&mut generation, minimal_thinking);
    json!({
        "systemInstruction": {"parts": [{"text": system}]},
        "contents": [{"role": "user", "parts": [{"text": prompt}]}],
        "generationConfig": generation,
    })
    .to_string()
}

/// Réponse entière d'un service. La panne ou le refus qu'elle dit à la place
/// (acceptés en HTTP 200) sont les siens, comme dans un flux.
fn whole_answer(body: &str) -> Result<Value, TextError> {
    let value = serde_json::from_str(body).map_err(|e| TextError::Protocol(e.to_string()))?;
    match said_error(&value) {
        Some(error) => Err(stream_error(error, body)),
        // Des fiches commencées seraient illisibles, et redemandées.
        None if declined(&value) => Err(TextError::Declined),
        None => Ok(value),
    }
}

/// L'erreur que dit `v`, ou qu'il est (`"object": "error"`) ; une réponse juste
/// peut en porter une vide (`"error": null`).
fn said_error(v: &Value) -> Option<&Value> {
    let empty = [json!(null), json!(false), json!(""), json!({})];
    let inside = v.get("error").filter(|e| !empty.contains(e));
    inside.or_else(|| (v["object"] == "error").then_some(v))
}

/// Fiches d'une réponse `generateContent`. Une fiche mal formée est écartée,
/// les autres gardées.
pub fn parse_cards(body: &str) -> Result<Vec<RawCard>, TextError> {
    let value = whole_answer(body)?;
    cards_from_text(&answer_text(&value).unwrap_or_default())
}

/// Fiches d'une réponse `chat/completions` (service compatible OpenAI).
pub fn parse_chat_cards(body: &str) -> Result<Vec<RawCard>, TextError> {
    let value = whole_answer(body)?;
    cards_from_text(&chat_content(&value["choices"][0]["message"]["content"]))
}

/// Fiches d'une réponse `messages` (service compatible Anthropic).
pub fn parse_anthropic_cards(body: &str) -> Result<Vec<RawCard>, TextError> {
    let value = whole_answer(body)?;
    cards_from_text(&chat_content(&value["content"]))
}

/// Le modèle a refusé la demande pour ce qu'elle dit, ou le service l'a
/// bloquée : une réponse, ou un événement de son flux.
fn declined(v: &Value) -> bool {
    /// Fins de Gemini qui tiennent au contenu ; les autres (`OTHER`…) peuvent
    /// passer au nouvel essai.
    const BLOCKED: [&str; 6] = [
        "SAFETY",
        "RECITATION",
        "LANGUAGE",
        "BLOCKLIST",
        "PROHIBITED_CONTENT",
        "SPII",
    ];
    let choice = &v["choices"][0];
    v["promptFeedback"]["blockReason"].is_string()
        || v["candidates"][0]["finishReason"]
            .as_str()
            .is_some_and(|why| BLOCKED.contains(&why))
        || v["stop_reason"] == "refusal"
        || v["delta"]["stop_reason"] == "refusal"
        || choice["finish_reason"] == "content_filter"
        || ["message", "delta"]
            .iter()
            .filter_map(|part| choice[part]["refusal"].as_str())
            .any(|why| !why.is_empty())
}

/// `text`, lu dans `v` ; vide, il peut être un refus ([`declined`]).
fn said(v: &Value, text: String) -> Result<String, TextError> {
    if text.is_empty() && declined(v) {
        return Err(TextError::Declined);
    }
    Ok(text)
}

fn cards_from_text(text: &str) -> Result<Vec<RawCard>, TextError> {
    let read = |text: &str| {
        // `get` : sans « { » avant le « } » (« :-} voici { »), rien à lire.
        let json = text.get(text.find('{')?..=text.rfind('}')?)?;
        let value: Value = serde_json::from_str(json).ok()?;
        value.get("fiches")?.as_array().cloned()
    };
    // Une accolade de la réflexion n'ouvre pas les fiches ([`Thoughts`]).
    let said = || read(text.rsplit_once(THOUGHT_END)?.1);
    let cards = read(text).or_else(said).ok_or_else(|| {
        let text = short(text);
        TextError::Protocol(tr!("gemini_assist.unreadable_cards"))
    })?;
    Ok(cards
        .into_iter()
        .filter_map(|c| serde_json::from_value(c).ok())
        .collect())
}

/// Erreur envoyée à la place de la réponse, ou dans le flux de sa suite
/// (`data`). Avec son numéro (Gemini, passerelles) : le refus HTTP qu'elle
/// aurait été.
fn stream_error(error: &Value, data: &str) -> TextError {
    match error["code"].as_u64().and_then(|c| u16::try_from(c).ok()) {
        Some(402) => unpaid(data),
        Some(status @ 400..600) => http_error(status, data),
        // La demande elle-même est refusée : elle le resterait ailleurs.
        _ if error["type"] == "invalid_request_error" => TextError::Protocol(body_error(data)),
        _ => TextError::Server(body_error(data)),
    }
}

/// Le service demande un paiement (HTTP 402) : modèle refusé, retenu comme tel.
fn unpaid(body: &str) -> TextError {
    let (pay, why) = (needs_payment(), reason(&body_error(body)));
    TextError::Refused(tr!("gemini_assist.refused"))
}

/// Texte d'un événement `data:` du flux.
pub fn stream_text(data: &str) -> Result<String, TextError> {
    let value: Value =
        serde_json::from_str(data).map_err(|e| TextError::Protocol(wording::event(&e)))?;
    if let Some(error) = said_error(&value) {
        return Err(stream_error(error, data));
    }
    said(&value, answer_text(&value).unwrap_or_default())
}

/// Texte d'un morceau du flux `chat/completions` ; un morceau sans choix
/// (fin, usage) n'en a pas.
pub fn chat_stream_text(data: &str) -> Result<String, TextError> {
    let value: Value =
        serde_json::from_str(data).map_err(|e| TextError::Protocol(wording::event(&e)))?;
    if let Some(error) = said_error(&value) {
        return Err(stream_error(error, data));
    }
    said(
        &value,
        chat_content(&value["choices"][0]["delta"]["content"]),
    )
}

/// Texte d'un événement du flux `messages` (Anthropic) ; la réflexion et les
/// événements de service n'en ont pas.
pub fn anthropic_stream_text(data: &str) -> Result<String, TextError> {
    let value: Value =
        serde_json::from_str(data).map_err(|e| TextError::Protocol(wording::event(&e)))?;
    let delta = &value["delta"];
    match value["type"].as_str() {
        Some("error") => Err(stream_error(&value["error"], data)),
        Some("message_delta") if declined(&value) => Err(TextError::Declined),
        Some("content_block_delta") if delta["type"] == "text_delta" => {
            Ok(delta["text"].as_str().unwrap_or_default().to_owned())
        }
        _ => Ok(String::new()),
    }
}

/// Ce que porte une ligne du flux ; rien pour l'entretien : commentaires, noms
/// d'événements, « ping » d'Anthropic.
fn content(line: &str) -> Option<&str> {
    let data = line.strip_prefix("data:")?.trim();
    let ping = data.contains(r#""ping""#)
        && serde_json::from_str::<Value>(data).is_ok_and(|v| v["type"] == "ping");
    (!ping).then_some(data)
}

/// Ce qui arrête une réponse avant sa fin.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Cut {
    /// Limite de jetons demandée.
    Length,
    /// Contexte du modèle plein (Mistral, Anthropic).
    Full,
    /// Le service, sans dire pourquoi.
    Stopped,
    /// Le modèle ou le service, pour ce qu'elle dit ([`declined`]).
    Declined,
}

impl Cut {
    /// Pour qui ne garde pas le début d'une réponse.
    pub(crate) fn error(self) -> TextError {
        match self {
            Self::Declined => TextError::Declined,
            _ => TextError::Protocol(tr!("overlay.incomplete_answer_cut_off").into()),
        }
    }
}

/// La réponse, ou l'événement de son flux, dit s'arrêter avant la fin ; du
/// texte peut l'accompagner.
pub(crate) fn cut_short(v: &Value) -> Option<Cut> {
    if declined(v) {
        return Some(Cut::Declined);
    }
    let gemini = &v["candidates"][0]["finishReason"];
    let (chat, anthropic) = (
        &v["choices"][0]["finish_reason"],
        &v["delta"]["stop_reason"],
    );
    let why = [gemini, chat, anthropic]
        .into_iter()
        .find_map(Value::as_str)?;
    match why {
        "MAX_TOKENS" | "length" | "max_tokens" => Some(Cut::Length),
        "model_length" | "model_context_window_exceeded" => Some(Cut::Full),
        "error" => Some(Cut::Stopped),
        why if gemini.is_string() && why != "STOP" => Some(Cut::Stopped),
        _ => None,
    }
}

/// Réflexion écrite en tête du texte, entre `<think>` et `</think>` : des
/// serveurs compatibles OpenAI l'y laissent (vLLM sans `--reasoning-parser`).
/// Elle n'est pas la réponse ; les balises peuvent arriver en morceaux.
#[derive(Default)]
struct Thoughts {
    /// Reçu et pas encore rendu : peut-être une balise.
    held: String,
    inside: bool,
    /// La réponse a commencé.
    over: bool,
}

impl Thoughts {
    /// Ce qui, avec `piece`, est de la réponse.
    fn skip(&mut self, piece: String) -> String {
        const OPEN: &str = "<think>";
        if self.over {
            return piece;
        }
        self.held.push_str(&piece);
        loop {
            if self.inside {
                let Some((_, after)) = self.held.split_once(THOUGHT_END) else {
                    let tag = self.held.rfind('<').unwrap_or(self.held.len());
                    self.held.drain(..tag);
                    return String::new();
                };
                self.held = after.to_owned();
                self.inside = false;
            }
            let start = self.held.trim_start();
            if let Some(thought) = start.strip_prefix(OPEN) {
                self.held = thought.to_owned();
                self.inside = true;
            } else if OPEN.starts_with(start) {
                return String::new();
            } else {
                self.over = true;
                return std::mem::take(&mut self.held);
            }
        }
    }

    /// Flux fini : ce qui était retenu sans être une balise.
    fn rest(self) -> String {
        if self.inside {
            String::new()
        } else {
            self.held
        }
    }
}

const THOUGHT_END: &str = "</think>";

/// Contenu d'un message : texte, ou parts `{type: "text", text}` (la
/// réflexion d'un modèle qui raisonne est écartée).
fn chat_content(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter(|p| p["type"] == "text")
            .filter_map(|p| p["text"].as_str())
            .collect(),
        _ => String::new(),
    }
}

/// L'erreur justifie d'essayer le modèle de secours.
fn relay(e: &TextError) -> bool {
    match e {
        TextError::RateLimited { .. }
        | TextError::Timeout(_)
        | TextError::Network(_)
        | TextError::Server(_)
        | TextError::Refused(_)
        | TextError::Unsupported(_)
        | TextError::Key(_) => true,
        // Panne, clé refusée, modèle retiré : l'autre modèle peut répondre.
        // Une demande mal formée (400) le resterait.
        TextError::Http { status, .. } => *status >= 500 || matches!(status, 401 | 403 | 404),
        TextError::Cancelled | TextError::Protocol(_) | TextError::Declined => false,
        TextError::Named { error, .. } => relay(error),
    }
}

/// Texte d'un événement `data:` du flux, selon le service.
type StreamParser = fn(&str) -> Result<String, TextError>;

/// Limite par minute annoncée par Mistral pour un modèle et une clé ; à 0
/// avec un refus HTTP 429 : modèle refusé pour la clé (vu le 2026-10-22 sur
/// mistral-small et mistral-medium ; un modèle permis annonce 188).
pub const RATE_LIMIT_HEADER: &str = "x-ratelimit-limit-req-minute";

/// Refus HTTP 402 : compte du service sans abonnement ni crédit.
pub fn needs_payment() -> &'static str {
    tr!("gemini_assist.subscription_or_credit_required")
}

/// Refus HTTP 429 qui annonce une limite de 0 requête par minute.
pub fn refused_for_key(headers: &ureq::http::HeaderMap) -> bool {
    headers
        .get(RATE_LIMIT_HEADER)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim() == "0")
}

/// Service qui répond à un modèle de texte.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Backend {
    /// API Gemini (`generateContent`, clé dans `x-goog-api-key`).
    Gemini { key: String },
    /// Service compatible OpenAI (`<adresse>/chat/completions`, clé en
    /// `Bearer`), comme Mistral. Clé vide : demande sans clé (serveur déclaré
    /// sans).
    OpenAi { base_url: String, key: String },
    /// Service compatible Anthropic (`<adresse>/messages`, clé dans
    /// `x-api-key` ; vide : sans clé).
    Anthropic { base_url: String, key: String },
}

/// Modèle de texte et le service qui le sert.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub model: String,
    pub backend: Backend,
    /// Son nom à l'écran, l'identifiant du modèle à défaut : ses échecs le
    /// disent ([`TextError::Named`]), leur texte ne le répète pas.
    pub name: String,
}

impl Target {
    pub fn gemini(model: impl Into<String>, key: impl Into<String>) -> Self {
        let model = model.into();
        Self {
            name: model.clone(),
            model,
            backend: Backend::Gemini { key: key.into() },
        }
    }

    pub fn named(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }

    fn key(&self) -> &str {
        match &self.backend {
            Backend::Gemini { key }
            | Backend::OpenAi { key, .. }
            | Backend::Anthropic { key, .. } => key,
        }
    }

    /// Même modèle chez le même service, avec la même clé : le quota, le
    /// rythme et les refus sont propres à une clé.
    fn same_model(&self, other: &Target) -> bool {
        self.model == other.model
            && self.key() == other.key()
            && match (&self.backend, &other.backend) {
                (Backend::Gemini { .. }, Backend::Gemini { .. }) => true,
                (Backend::OpenAi { base_url: a, .. }, Backend::OpenAi { base_url: b, .. })
                | (
                    Backend::Anthropic { base_url: a, .. },
                    Backend::Anthropic { base_url: b, .. },
                ) => a == b,
                _ => false,
            }
    }
}

/// Modèle et son état : régulateur (le quota par minute est propre à chaque
/// modèle), jour de quota où il a refusé pour la journée, refus pour la clé
/// et refus du format des fiches (pour la session).
struct Slot {
    target: Target,
    pacer: Mutex<Pacer>,
    exhausted: Mutex<Option<i64>>,
    refused: AtomicBool,
    no_schema: AtomicBool,
    /// Sa réflexion a pris la longueur permise ([`THINKING_ROOM`]).
    thinks: AtomicBool,
    /// Il lui faut [`MAX_COMPLETION_TOKENS`].
    completion_tokens: AtomicBool,
}

impl Slot {
    fn new(target: Target) -> Self {
        Self {
            target,
            pacer: Mutex::default(),
            exhausted: Mutex::new(None),
            refused: AtomicBool::new(false),
            no_schema: AtomicBool::new(false),
            thinks: AtomicBool::new(false),
            completion_tokens: AtomicBool::new(false),
        }
    }

    fn model(&self) -> &str {
        &self.target.model
    }

    fn exhausted_today(&self) -> bool {
        *self.exhausted.locked() == Some(quota_day(unix_now()))
    }

    fn delay(&self) -> Duration {
        self.pacer.locked().delay(Instant::now())
    }

    /// Pourquoi le modèle ne servira pas à cette demande (`cards` : au
    /// format des fiches), sans l'appeler.
    fn unusable(&self, cards: bool) -> Option<TextError> {
        if self.refused.load(Ordering::Relaxed) {
            Some(TextError::Refused(
                tr!("gemini_assist.refused_for_this_key").into(),
            ))
        } else if cards && self.no_schema.load(Ordering::Relaxed) {
            Some(TextError::Unsupported(
                tr!("gemini_assist.refuses_the_cards_format").into(),
            ))
        } else if self.exhausted_today() {
            Some(TextError::RateLimited {
                quota: Some((0, QuotaPeriod::Day)),
                message: tr!("gemini_assist.s_daily_quota_already_reached").into(),
            })
        } else {
            None
        }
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
    /// Adresse des modèles Gemini.
    base: String,
    /// Modèles des deux modes, chacun une fois : un secours commun garde un
    /// seul régulateur et un seul état de quota.
    models: Vec<Slot>,
    /// Fiches, puis « à dire » : indices dans `models`, choix puis secours.
    cards_chain: Vec<usize>,
    ask_chain: Vec<usize>,
    calls: Arc<Mutex<DailyCalls>>,
    patience: Patience,
}

impl Client {
    /// `cards`, `ask` : pour chaque mode, le modèle choisi puis son secours.
    pub fn with_chains(
        cards: Vec<Target>,
        ask: Vec<Target>,
        calls: Arc<Mutex<DailyCalls>>,
    ) -> Self {
        let mut models = Vec::new();
        let cards_chain = cards.into_iter().map(|t| slot_of(&mut models, t)).collect();
        let ask_chain = ask.into_iter().map(|t| slot_of(&mut models, t)).collect();
        Self {
            agent: ureq::Agent::config_builder()
                .http_status_as_error(false)
                .max_redirects(0)
                .build()
                .into(),
            base: MODELS_BASE.to_owned(),
            models,
            cards_chain,
            ask_chain,
            calls,
            patience: Patience::Total(TIMEOUT),
        }
    }

    /// Pour les résumés, les questions et les consignes seulement : les
    /// modèles `chain`, et de longues réponses, qui durent tant qu'elles
    /// avancent.
    pub fn for_recap(chain: Vec<Target>, calls: Arc<Mutex<DailyCalls>>) -> Self {
        Self {
            patience: Patience::Silence(RECAP_SILENCE),
            ..Self::with_chains(Vec::new(), chain, calls)
        }
    }

    /// Fiches pour `prompt` (texte de `voxbridge_core::assistant`) ; `cancel`
    /// arrête l'attente du tour du modèle et l'envoi.
    pub fn cards(&self, prompt: &str, cancel: &AtomicBool) -> Result<Vec<RawCard>, TextError> {
        self.run(
            &self.cards_chain,
            true,
            cancel,
            |slot, minimal| match &slot.target.backend {
                Backend::Gemini { .. } => {
                    let body = cards_body(prompt, minimal);
                    let body = self.post_gemini(slot, "generateContent", body, cancel)?;
                    self.read_cards(body, parse_cards)
                }
                Backend::OpenAi { .. } => self
                    .post_service(slot, chat_cards_body(slot.model(), prompt), cancel)
                    .and_then(|body| self.read_cards(body, parse_chat_cards))
                    .map_err(schema_refusal),
                Backend::Anthropic { .. } => self
                    .post_service(slot, anthropic_cards_body(slot.model(), prompt), cancel)
                    .and_then(|body| self.read_cards(body, parse_anthropic_cards))
                    .map_err(schema_refusal),
            },
        )
    }

    fn read_cards(
        &self,
        mut body: ureq::Body,
        parse: fn(&str) -> Result<Vec<RawCard>, TextError>,
    ) -> Result<Vec<RawCard>, TextError> {
        let text = body.read_to_string().map_err(|e| self.network(e))?;
        // Le message d'erreur relu sans les clés, qu'il peut recopier.
        parse(&text).map_err(|e| parse(&self.redact(&text)).err().unwrap_or(e))
    }

    /// Réponse « à dire » pour `prompt`, passée à `on_text` morceau par
    /// morceau ; `cancel` arrête l'attente et la lecture du flux. Renvoie le
    /// texte entier, « … » à la fin d'une réponse coupée faute de place (à dire
    /// telle quelle, elle passerait pour complète). Arrêtée par le service,
    /// c'est un échec : l'écran marque ce qu'il en a reçu, et un nouvel appui
    /// la redemande. Une réponse commencée n'est jamais complétée par le modèle
    /// de secours (deux réponses se suivraient à l'écran).
    pub fn ask(
        &self,
        prompt: &str,
        cancel: &AtomicBool,
        on_text: &mut dyn FnMut(&str),
    ) -> Result<String, TextError> {
        let system = ask_system();
        let (text, cut) = self.stream(&system, ASK_MAX_TOKENS, prompt, cancel, on_text)?;
        match cut {
            None => Ok(text),
            Some(Cut::Length | Cut::Full) => Ok(text + "…"),
            Some(cut) => Err(cut.error()),
        }
    }

    /// Résumé ou réponse sur une conversation (`voxbridge_core::recap`), en
    /// flux comme [`Self::ask`]. En second : la réponse est coupée, le modèle
    /// s'est arrêté avant la fin.
    pub fn recap(
        &self,
        system: &str,
        prompt: &str,
        cancel: &AtomicBool,
        on_text: &mut dyn FnMut(&str),
    ) -> Result<(String, bool), TextError> {
        self.stream(system, RECAP_MAX_TOKENS, prompt, cancel, on_text)
            .map(|(text, cut)| (text, cut.is_some()))
    }

    fn stream(
        &self,
        system: &str,
        max_tokens: u32,
        prompt: &str,
        cancel: &AtomicBool,
        on_text: &mut dyn FnMut(&str),
    ) -> Result<(String, Option<Cut>), TextError> {
        self.run(&self.ask_chain, false, cancel, |slot, minimal| {
            // Anthropic compte toujours la réflexion dans la longueur.
            let roomy = matches!(slot.target.backend, Backend::Anthropic { .. })
                || slot.thinks.load(Ordering::Relaxed);
            let more = max_tokens + THINKING_ROOM;
            let room = if roomy { more } else { max_tokens };
            let first = self.stream_once(slot, minimal, system, room, prompt, cancel, on_text);
            // Coupée bien avant la longueur demandée : la réflexion a pris le
            // reste (Gemini sans réglage possible, service compatible OpenAI).
            // Les demandes suivantes ont plus de place, et celle-ci repart
            // s'il n'y a encore rien à l'écran.
            let Ok((text, Some(Cut::Length))) = &first else {
                return first.and_then(not_empty);
            };
            if roomy || text.len() >= shortest(max_tokens) {
                return first.and_then(not_empty);
            }
            slot.thinks.store(true, Ordering::Relaxed);
            if !text.is_empty() {
                return first;
            }
            self.wait_turn(slot, cancel)?;
            self.stream_once(slot, minimal, system, more, prompt, cancel, on_text)
                .and_then(not_empty)
        })
    }

    /// Une demande en flux ; le texte peut être vide.
    #[allow(clippy::too_many_arguments)]
    fn stream_once(
        &self,
        slot: &Slot,
        minimal: bool,
        system: &str,
        max_tokens: u32,
        prompt: &str,
        cancel: &AtomicBool,
        on_text: &mut dyn FnMut(&str),
    ) -> Result<(String, Option<Cut>), TextError> {
        let (body, parse): (_, StreamParser) = match &slot.target.backend {
            Backend::Gemini { .. } => (
                self.post_gemini(
                    slot,
                    "streamGenerateContent?alt=sse",
                    text_body(system, max_tokens, prompt, minimal),
                    cancel,
                )?,
                stream_text,
            ),
            Backend::OpenAi { .. } => (
                self.post_chat(slot, system, max_tokens, prompt, cancel)?,
                chat_stream_text,
            ),
            Backend::Anthropic { .. } => (
                self.post_service(
                    slot,
                    anthropic_text_body(slot.model(), system, max_tokens, prompt),
                    cancel,
                )?,
                anthropic_stream_text,
            ),
        };
        let mut cut = None;
        let (text, error) = self.read_stream(body, cancel, parse, &mut cut, on_text);
        match error {
            Some(TextError::Cancelled) => Err(TextError::Cancelled),
            Some(e) if !text.is_empty() => Err(TextError::Protocol(tr!(
                "gemini_assist.stream_cut_after_the_answer_began"
            ))),
            Some(e) => Err(e),
            None => Ok((text.trim().to_owned(), cut)),
        }
    }

    /// Demande en flux à un service compatible OpenAI. La longueur maximale y
    /// porte deux noms : le plus répandu d'abord, l'autre si le modèle
    /// l'exige, retenu pour la suite.
    fn post_chat(
        &self,
        slot: &Slot,
        system: &str,
        max_tokens: u32,
        prompt: &str,
        cancel: &AtomicBool,
    ) -> Result<ureq::Body, TextError> {
        let post = |name| {
            let body = chat_text_body(slot.model(), system, (name, max_tokens), prompt);
            self.post_service(slot, body, cancel)
        };
        if slot.completion_tokens.load(Ordering::Relaxed) {
            return post(MAX_COMPLETION_TOKENS);
        }
        match post(MAX_TOKENS) {
            Err(TextError::Http {
                status: 400,
                message,
            }) if wants_completion_tokens(&message) => {
                slot.completion_tokens.store(true, Ordering::Relaxed);
                self.wait_turn(slot, cancel)?;
                post(MAX_COMPLETION_TOKENS)
            }
            other => other,
        }
    }

    /// Lit le flux : texte passé à `on_text`, et l'erreur qui l'a arrêté ;
    /// `cut` : arrêtée avant sa fin, le texte n'en est que le début.
    fn read_stream(
        &self,
        body: ureq::Body,
        cancel: &AtomicBool,
        parse: StreamParser,
        cut: &mut Option<Cut>,
        on_text: &mut dyn FnMut(&str),
    ) -> (String, Option<TextError>) {
        let mut text = String::new();
        let mut thoughts = Thoughts::default();
        let lines = match lines::of(body) {
            Ok(lines) => lines,
            Err(e) => return (text, Some(TextError::Network(e.to_string()))),
        };
        let mut heard = Instant::now();
        let kept_alive = self.patience.limit() * KEPT_ALIVE;
        loop {
            let line = match lines::next(&lines, self.patience.limit(), cancel) {
                Next::Line(Ok(line)) => line,
                // Un délai dépassé reste un délai dépassé : pris pour une
                // coupure, le même modèle serait rappelé.
                Next::Line(Err(e)) => return (text, Some(self.network(ureq::Error::from(e)))),
                Next::Silent => return (text, Some(self.timed_out())),
                Next::Cancelled => return (text, Some(TextError::Cancelled)),
                Next::End => break,
            };
            let Some(data) = content(&line) else {
                if heard.elapsed() >= kept_alive {
                    return (text, Some(TextError::Timeout(kept_alive.as_secs_f32())));
                }
                continue;
            };
            heard = Instant::now();
            // Fin du flux d'un service compatible OpenAI.
            if data == "[DONE]" {
                break;
            }
            let stop = serde_json::from_str(data).ok().and_then(|v| cut_short(&v));
            *cut = stop.or(*cut);
            let piece = match parse(data) {
                Ok(piece) => thoughts.skip(piece),
                // Refusée en route : ce qui précède en est le début.
                Err(TextError::Declined) if !text.is_empty() => break,
                // Le message d'erreur relu sans les clés, qu'il peut recopier.
                Err(e) => return (text, Some(parse(&self.redact(data)).err().unwrap_or(e))),
            };
            if !piece.is_empty() {
                on_text(&piece);
                text.push_str(&piece);
            }
        }
        let rest = thoughts.rest();
        if !rest.is_empty() {
            on_text(&rest);
            text.push_str(&rest);
        }
        (text, None)
    }

    /// Essaie le modèle choisi puis, si l'erreur le justifie, le modèle de
    /// secours ; celui-ci passe d'abord quand le modèle choisi a atteint son
    /// quota du jour, est refusé pour la clé, refuse le format des fiches
    /// (`cards`), ou doit attendre pour son quota par minute. Sans réglage de
    /// réflexion pour un modèle Gemini qui le refuse.
    fn run<T>(
        &self,
        chain: &[usize],
        cards: bool,
        cancel: &AtomicBool,
        call: impl FnMut(&Slot, bool) -> Result<T, TextError>,
    ) -> Result<T, TextError> {
        // L'échec rendu est celui du dernier modèle essayé.
        let mut last = None;
        self.try_chain(chain, cards, cancel, call, &mut last)
            .map_err(
                |e| match last.map(|at: usize| self.models[at].target.name.clone()) {
                    Some(who) if e != TextError::Cancelled => TextError::Named {
                        who,
                        error: Box::new(e),
                    },
                    _ => e,
                },
            )
    }

    fn try_chain<T>(
        &self,
        chain: &[usize],
        cards: bool,
        cancel: &AtomicBool,
        mut call: impl FnMut(&Slot, bool) -> Result<T, TextError>,
        last: &mut Option<usize>,
    ) -> Result<T, TextError> {
        let mut result = Err(TextError::Protocol(tr!("gemini_assist.no_model").into()));
        let mut chain = chain.to_vec();
        // Le modèle choisi attend son quota par minute plus longtemps que le
        // secours : celui-ci passe d'abord, et s'il ne sert pas, le choisi est
        // appelé après son attente.
        let waits = match chain[..] {
            [first, second] => {
                let (first, second) = (&self.models[first], &self.models[second]);
                first.unusable(cards).is_none()
                    && second.unusable(cards).is_none()
                    && second.delay() < first.delay()
            }
            _ => false,
        };
        if waits {
            eprintln!(
                "voxbridge : assistant : {} au bout de son quota par minute, secours d'abord",
                self.models[chain[0]].model()
            );
            chain.swap(0, 1);
        }
        for (i, &at) in chain.iter().enumerate() {
            *last = Some(at);
            let slot = &self.models[at];
            let model = slot.model();
            let backup_left = i + 1 < chain.len();
            if let Some(e) = slot.unusable(cards) {
                result = Err(e);
                if backup_left {
                    continue;
                }
                return result;
            }
            let gemini = matches!(slot.target.backend, Backend::Gemini { .. });
            let mut minimal = gemini && thinking_allowed(model);
            self.wait_turn(slot, cancel)?;
            result = call(slot, minimal);
            if let Err(e) = &result
                && minimal
                && refuses_thinking(model, e)
            {
                minimal = false;
                self.wait_turn(slot, cancel)?;
                result = call(slot, minimal);
            }
            // Coupure avant la réponse (2 sur 51 appels en E1, serveur sain) :
            // un nouvel essai sur le même modèle (choix de l'utilisateur). Pas
            // après un délai dépassé : le serveur est lent, pas la connexion.
            if matches!(result, Err(TextError::Network(_))) {
                eprintln!("voxbridge : assistant : coupure réseau avec {model}, nouvel essai");
                self.wait_turn(slot, cancel)?;
                result = call(slot, minimal);
            }
            match &result {
                Ok(_) => return result,
                Err(e @ TextError::RateLimited { quota, .. }) => {
                    slot.pacer.locked().learn(*quota);
                    if e.daily_quota() {
                        *slot.exhausted.locked() = Some(quota_day(unix_now()));
                    }
                }
                Err(TextError::Refused(_)) => slot.refused.store(true, Ordering::Relaxed),
                Err(TextError::Unsupported(_)) if cards => {
                    slot.no_schema.store(true, Ordering::Relaxed);
                }
                Err(_) => {}
            }
            match &result {
                // Passé devant le modèle choisi, le secours lui rend la main
                // sur tout refus du serveur ; jamais après une réponse
                // commencée.
                Err(e)
                    if backup_left
                        && (relay(e) || waits && matches!(e, TextError::Http { .. })) =>
                {
                    eprintln!("voxbridge : assistant : {model} en échec ({e}), au modèle suivant");
                }
                _ => return result,
            }
        }
        result
    }

    /// Attend que le régulateur du modèle permette un appel. Demande annulée,
    /// même sans attente : rien ne part, ce serait un appel de plus compté
    /// pour une réponse jetée.
    fn wait_turn(&self, slot: &Slot, cancel: &AtomicBool) -> Result<(), TextError> {
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(TextError::Cancelled);
            }
            let wait = slot.pacer.locked().take(Instant::now());
            if wait.is_zero() {
                return Ok(());
            }
            std::thread::sleep(wait.min(PACE_STEP));
        }
    }

    fn record(&self, model: &str) {
        self.calls.locked().record(model, unix_now());
    }

    fn post_gemini(
        &self,
        slot: &Slot,
        method: &str,
        body: String,
        cancel: &AtomicBool,
    ) -> Result<ureq::Body, TextError> {
        self.record(slot.model());
        let url = format!("{}{}:{method}", self.base, slot.model());
        let request = direct_if_local(self.agent.post(&url), &url)
            .header("x-goog-api-key", slot.target.key());
        let response = self.send(request, body, cancel)?;
        self.accepted(response, cancel)
    }

    /// Demande à un service compatible OpenAI (`<adresse>/chat/completions`)
    /// ou Anthropic (`<adresse>/messages`).
    fn post_service(
        &self,
        slot: &Slot,
        body: String,
        cancel: &AtomicBool,
    ) -> Result<ureq::Body, TextError> {
        let (base_url, path) = match &slot.target.backend {
            Backend::OpenAi { base_url, .. } => (base_url, "chat/completions"),
            Backend::Anthropic { base_url, .. } => (base_url, "messages"),
            Backend::Gemini { .. } => {
                return Err(TextError::Protocol(
                    tr!("gemini_assist.gemini_model_sent_to_a_service").into(),
                ));
            }
        };
        let key = slot.target.key().trim();
        self.record(slot.model());
        let url = format!("{}/{path}", base_url.trim().trim_end_matches('/'));
        let request = direct_if_local(self.agent.post(&url), &url);
        let request = match &slot.target.backend {
            Backend::Anthropic { .. } => request.header("anthropic-version", ANTHROPIC_VERSION),
            _ => request,
        };
        let request = match &slot.target.backend {
            _ if key.is_empty() => request,
            Backend::Anthropic { .. } => request.header("x-api-key", key),
            _ => request.header("authorization", format!("Bearer {key}")),
        };
        let response = self.send(request, body, cancel)?;
        let status = response.status().as_u16();
        if status == 429 && refused_for_key(response.headers()) {
            return Err(TextError::Refused(
                tr!("gemini_assist.refused_for_this_key_0_requests").into(),
            ));
        }
        if status == 402 {
            return Err(unpaid(&self.refusal(response.into_body(), cancel)?));
        }
        self.accepted(response, cancel)
    }

    /// Envoie la demande dans son propre fil et attend le début de la réponse :
    /// une connexion muette ne retient pas l'arrêt. Les délais sont ceux de la
    /// demande ([`Patience::set`]).
    fn send(
        &self,
        request: ureq::RequestBuilder<ureq::typestate::WithBody>,
        body: String,
        cancel: &AtomicBool,
    ) -> Result<ureq::http::Response<ureq::Body>, TextError> {
        let request = self
            .patience
            .set(request)
            .header("content-type", "application/json");
        let (answer, received) = mpsc::channel();
        std::thread::Builder::new()
            .name("demande".into())
            .spawn(move || {
                let _ = answer.send(request.send(body));
            })
            .map_err(|e| TextError::Network(e.to_string()))?;
        match lines::next(&received, LONGEST, cancel) {
            Next::Line(answer) => answer.map_err(|e| self.network(e)),
            Next::Cancelled => Err(TextError::Cancelled),
            Next::Silent => Err(self.timed_out()),
            Next::End => Err(TextError::Network(tr!("job.stopped_unexpectedly").into())),
        }
    }

    /// Le corps d'une réponse acceptée, sinon le refus qu'elle dit.
    fn accepted(
        &self,
        response: ureq::http::Response<ureq::Body>,
        cancel: &AtomicBool,
    ) -> Result<ureq::Body, TextError> {
        let status = response.status().as_u16();
        let body = response.into_body();
        if status != 200 {
            return Err(http_error(status, &self.refusal(body, cancel)?));
        }
        Ok(body)
    }

    fn network(&self, e: ureq::Error) -> TextError {
        match e {
            ureq::Error::Timeout(_) => self.timed_out(),
            other => TextError::Network(self.redact(&network_cause(&other))),
        }
    }

    fn timed_out(&self) -> TextError {
        TextError::Timeout(self.patience.limit().as_secs_f32())
    }

    /// Ce que dit un refus, sans les clés, lu avec la même patience.
    fn refusal(&self, body: ureq::Body, cancel: &AtomicBool) -> Result<String, TextError> {
        let mut text = String::new();
        if let Ok(lines) = lines::of(body) {
            loop {
                match lines::next(&lines, self.patience.limit(), cancel) {
                    Next::Line(Ok(line)) => {
                        text.push_str(&line);
                        text.push('\n');
                    }
                    Next::Cancelled => return Err(TextError::Cancelled),
                    Next::Line(Err(_)) | Next::Silent | Next::End => break,
                }
            }
        }
        Ok(self.redact(&text))
    }

    /// `text` sans aucune des clés du client.
    fn redact(&self, text: &str) -> String {
        self.models
            .iter()
            .fold(text.to_owned(), |t, s| redact(&t, s.target.key().trim()))
    }
}

/// En dessous (octets), une réponse coupée n'a pas pu prendre `max_tokens`
/// jetons à elle seule : même en japonais, un jeton fait plus de deux octets.
fn shortest(max_tokens: u32) -> usize {
    max_tokens as usize * 3 / 2
}

fn not_empty((text, cut): (String, Option<Cut>)) -> Result<(String, Option<Cut>), TextError> {
    if text.is_empty() {
        return Err(TextError::Protocol(
            tr!("gemini_assist.empty_answer").into(),
        ));
    }
    Ok((text, cut))
}

/// Indice de `target` dans `models`, ajouté s'il n'y est pas encore.
fn slot_of(models: &mut Vec<Slot>, target: Target) -> usize {
    match models.iter().position(|s| s.target.same_model(&target)) {
        Some(i) => i,
        None => {
            models.push(Slot::new(target));
            models.len() - 1
        }
    }
}

/// Refus du format JSON imposé (fiches) : ses fiches iront au secours.
fn schema_refusal(e: TextError) -> TextError {
    match e {
        TextError::Http {
            status: 400 | 422,
            message,
        } if {
            let m = message.to_ascii_lowercase();
            [
                "response_format",
                "json_schema",
                "output_config",
                "output_format",
            ]
            .iter()
            .any(|word| m.contains(word))
        } =>
        {
            TextError::Unsupported(tr!("gemini_assist.refuses_the_required_json_format_for"))
        }
        other => other,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};

    use super::*;

    /// Un « } » avant le premier « { » (un émoticône) faisait paniquer le
    /// thread des fiches.
    #[test]
    fn a_brace_before_the_object_is_unreadable_not_fatal() {
        assert!(cards_from_text(":-} voici {").is_err());
        assert!(cards_from_text("} texte {").is_err());
    }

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
        let ask: Value =
            serde_json::from_str(&text_body(&ask_system(), ASK_MAX_TOKENS, "y", false)).unwrap();
        assert_eq!(ask["generationConfig"], json!({"maxOutputTokens": 200}));
        assert_eq!(ask["systemInstruction"]["parts"][0]["text"], ASK_SYSTEM);
        assert!(CARDS_SYSTEM.contains("Analyse seulement les nouvelles répliques indiquées"));
        assert!(ASK_SYSTEM.ends_with("corrige-la d'abord."));
        // La langue demandée se remplace : une seule mention par consigne.
        assert_eq!(CARDS_SYSTEM.matches("en français").count(), 1);
        assert_eq!(ASK_SYSTEM.matches("en français").count(), 1);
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
    pub(crate) enum Reply {
        Http(u16, &'static str, String),
        /// Réponse JSON avec des en-têtes en plus (`nom: valeur\r\n`).
        With(u16, &'static str, String),
        /// Ne répond jamais (délai dépassé côté client).
        Hang,
        /// Connexion fermée sans réponse.
        Close,
        /// Flux annoncé plus long qu'envoyé, puis connexion fermée.
        Cut(String),
        /// En-têtes avec ce statut, puis silence, connexion ouverte.
        Stall(u16),
        /// Flux dont chaque morceau vient après une pause.
        Drip(Duration, Vec<String>),
    }

    /// Faux serveur HTTP : une connexion par réponse, dans l'ordre ; garde la
    /// ligne de requête, la clé reçue et le corps de chaque demande.
    pub(crate) struct Fake {
        pub(crate) base: String,
        pub(crate) seen: Arc<Mutex<Vec<(String, String, Value)>>>,
    }

    pub(crate) fn fake(replies: Vec<Reply>) -> Fake {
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
                    Reply::With(status, headers, body) => {
                        let head = format!(
                            "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\n{headers}content-length: {}\r\nconnection: close\r\n\r\n",
                            body.len()
                        );
                        stream.write_all(head.as_bytes()).unwrap();
                        stream.write_all(body.as_bytes()).unwrap();
                    }
                    Reply::Hang => hung.push(stream),
                    Reply::Close => drop(stream),
                    Reply::Stall(status) => {
                        let head = format!(
                            "HTTP/1.1 {status} X\r\ncontent-type: text/event-stream\r\ncontent-length: 100\r\n\r\n"
                        );
                        stream.write_all(head.as_bytes()).unwrap();
                        hung.push(stream);
                    }
                    Reply::Drip(pause, pieces) => {
                        let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
                        stream.write_all(head.as_bytes()).unwrap();
                        for piece in pieces {
                            std::thread::sleep(pause);
                            // Le client peut avoir raccroché avant la fin.
                            if stream.write_all(piece.as_bytes()).is_err() {
                                break;
                            }
                        }
                    }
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
        // Clé Gemini, sinon celle d'un service (`Bearer`).
        let key = ["x-goog-api-key", "x-api-key", "authorization"]
            .map(&header)
            .into_iter()
            .find(|k| !k.is_empty())
            .unwrap_or_default();
        (line, key, serde_json::from_slice(&body).unwrap())
    }

    impl Client {
        /// Gemini seul, le même modèle (et le même secours) pour les deux modes.
        fn new(
            key: String,
            model: String,
            backup: Option<String>,
            calls: Arc<Mutex<DailyCalls>>,
        ) -> Self {
            let chain: Vec<Target> = std::iter::once(model)
                .chain(backup)
                .map(|m| Target::gemini(m, key.clone()))
                .collect();
            Self::with_chains(chain.clone(), chain, calls)
        }
    }

    /// L'échec sans le nom du modèle, que chaque cible porte.
    fn cause<T>(result: Result<T, TextError>) -> Result<T, TextError> {
        result.map_err(|e| e.cause().clone())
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
        c.patience = Patience::Total(Duration::from_millis(400));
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
        let cards = c
            .cards("[3] Interlocuteur : 99,99 % ?", &AtomicBool::new(false))
            .unwrap();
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
        let result = cause(c.ask("p", &AtomicBool::new(false), &mut |p| {
            pieces.push(p.to_owned())
        }));
        assert!(matches!(result, Err(TextError::Protocol(m)) if m.starts_with("flux interrompu")));
        assert_eq!(pieces, ["Le RGPD est entré"]);
        assert_eq!(fake.seen.lock().unwrap().len(), 1);
        assert_eq!(today(&calls, "secours"), 0);
    }

    /// Flux qui se tait : un délai dépassé, pas une coupure, donc un seul
    /// appel (payant) au modèle.
    #[test]
    fn a_stream_that_falls_silent_is_not_asked_again() {
        let fake = fake(vec![
            Reply::Stall(200),
            Reply::Http(200, "text/event-stream", sse(&["Oui."])),
        ]);
        let (c, _) = client(&fake, None);
        let result = cause(c.ask("p", &AtomicBool::new(false), &mut |_| {}));
        assert!(matches!(result, Err(TextError::Timeout(_))), "{result:?}");
        assert_eq!(fake.seen.lock().unwrap().len(), 1);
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
            cause(c.ask("p", &cancel, &mut |_| {})),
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
        assert!(c.cards("p", &AtomicBool::new(false)).unwrap().is_empty());
        assert!(c.cards("p", &AtomicBool::new(false)).unwrap().is_empty());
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
            cause(alone.cards("p", &AtomicBool::new(false))),
            Err(e) if e.daily_quota()
        ));
        assert_eq!(today(&calls, "principal"), 0);
    }

    /// Le modèle `at` ne permet qu'une demande par minute, faite il y a `ago`.
    fn paced(c: &Client, at: usize, ago: Duration) {
        let then = Instant::now().checked_sub(ago);
        let mut pacer = c.models[at].pacer.lock().unwrap();
        pacer.learn(Some((1, QuotaPeriod::Minute)));
        let _ = pacer.take(then.expect("machine démarrée depuis une minute"));
    }

    /// Modèle retiré, ou clé révoquée : le secours répond.
    #[test]
    fn a_model_that_is_gone_leaves_the_backup_to_answer() {
        for (status, refusal) in [
            (404, r#"{"error":{"message":"not found"}}"#),
            (
                400,
                r#"{"error":{"code":400,"message":"API key not valid.","status":"INVALID_ARGUMENT"}}"#,
            ),
        ] {
            let fake = fake(vec![
                Reply::Http(status, "application/json", refusal.into()),
                Reply::Http(200, "application/json", answer(r#"{"fiches":[]}"#)),
            ]);
            let (c, calls) = client(&fake, Some("secours"));
            assert!(c.cards("p", &AtomicBool::new(false)).unwrap().is_empty());
            assert_eq!(today(&calls, "secours"), 1, "{status}");
        }
    }

    /// Les deux au bout de leur quota par minute : le premier prêt sert.
    #[test]
    fn a_backup_that_waits_longer_does_not_go_first() {
        let fake = fake(vec![Reply::Http(
            200,
            "application/json",
            answer(r#"{"fiches":[]}"#),
        )]);
        let (c, _) = client(&fake, Some("secours"));
        paced(&c, 0, Duration::from_secs(60));
        paced(&c, 1, Duration::ZERO);
        assert!(c.cards("p", &AtomicBool::new(false)).unwrap().is_empty());
        assert!(fake.seen.lock().unwrap()[0].0.contains("/principal:"));
    }

    /// Demande annulée pendant un appel qui échoue : rien n'est relancé.
    #[test]
    fn a_cancelled_request_is_not_sent_again() {
        let fake = fake(vec![Reply::Http(
            503,
            "application/json",
            r#"{"error":{"message":"high demand"}}"#.into(),
        )]);
        let (c, calls) = client(&fake, Some("secours"));
        let cancel = AtomicBool::new(false);
        let mut last = None;
        let asked = c.try_chain(
            &[0, 1],
            false,
            &cancel,
            |slot, _| {
                cancel.store(true, Ordering::Relaxed);
                c.record(slot.model());
                Err::<(), _>(TextError::Network("coupée".into()))
            },
            &mut last,
        );
        assert_eq!(asked, Err(TextError::Cancelled));
        assert_eq!(
            (today(&calls, "principal"), today(&calls, "secours")),
            (1, 0)
        );
    }

    #[test]
    fn a_paced_model_lets_the_backup_go_first() {
        let fake = fake(vec![Reply::Http(
            200,
            "application/json",
            answer(r#"{"fiches":[]}"#),
        )]);
        let (c, _) = client(&fake, Some("secours"));
        paced(&c, 0, Duration::ZERO);
        assert!(c.cards("p", &AtomicBool::new(false)).unwrap().is_empty());
        assert!(fake.seen.lock().unwrap()[0].0.contains("/secours:"));
        // Le secours refusé : le modèle choisi sert, après son attente.
        let refused = super::tests::fake(vec![
            Reply::Http(
                403,
                "application/json",
                r#"{"error":{"message":"no"}}"#.into(),
            ),
            Reply::Http(200, "application/json", answer(r#"{"fiches":[]}"#)),
        ]);
        let (c, _) = client(&refused, Some("secours"));
        paced(&c, 0, Duration::from_secs(59));
        assert!(c.cards("p", &AtomicBool::new(false)).unwrap().is_empty());
        let seen: Vec<String> = refused
            .seen
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.0.clone())
            .collect();
        assert!(
            seen[0].contains("/secours:") && !seen[1].contains("/secours:"),
            "{seen:?}"
        );
        // Sans secours, l'attente s'annule.
        let (alone, _) = client(&fake, None);
        paced(&alone, 0, Duration::ZERO);
        let cancel = AtomicBool::new(true);
        assert_eq!(
            alone.ask("p", &cancel, &mut |_| {}),
            Err(TextError::Cancelled)
        );
        assert_eq!(alone.cards("p", &cancel), Err(TextError::Cancelled));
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
            cause(alone.cards("p", &AtomicBool::new(false))),
            Err(TextError::Http { status: 503, .. })
        ));
        let (with_backup, calls) = client(&fake, Some("secours"));
        assert!(matches!(
            cause(with_backup.cards("p", &AtomicBool::new(false))),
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
        assert!(c.cards("p", &AtomicBool::new(false)).unwrap().is_empty());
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
        match cause(c.cards("p", &AtomicBool::new(false))) {
            Err(TextError::RateLimited { quota, message, .. }) => {
                assert_eq!(quota, Some((15, QuotaPeriod::Minute)));
                assert!(!message.contains("clé-secrète"));
            }
            other => panic!("{other:?}"),
        }
        // Limite apprise : 15 appels de plus dans la minute imposent une attente.
        let mut pacer = c.models[0].pacer.lock().unwrap();
        let now = Instant::now();
        for _ in 0..15 {
            let _ = pacer.take(now);
        }
        assert!(!pacer.delay(now).is_zero());
    }

    /// Modèle d'un service compatible OpenAI servi par le faux serveur ; clé
    /// en ASCII comme les vraies (ureq n'envoie pas un `Bearer` accentué).
    fn chat_target(fake: &Fake, model: &str) -> Target {
        Target {
            name: model.into(),
            model: model.into(),
            backend: Backend::OpenAi {
                base_url: fake.base.replace("/v1beta/models/", "/v1/"),
                key: "cle-mistral".into(),
            },
        }
    }

    fn mixed(
        fake: &Fake,
        cards: Vec<Target>,
        ask: Vec<Target>,
    ) -> (Client, Arc<Mutex<DailyCalls>>) {
        let calls = Arc::new(Mutex::new(DailyCalls::default()));
        let mut c = Client::with_chains(cards, ask, calls.clone());
        c.base = fake.base.clone();
        c.patience = Patience::Total(Duration::from_millis(400));
        (c, calls)
    }

    fn chat_answer(content: Value) -> String {
        json!({"choices": [{"message": {"role": "assistant", "content": content}}]}).to_string()
    }

    fn chat_sse(chunks: &[Value]) -> String {
        chunks
            .iter()
            .map(|c| format!("data: {c}\r\n\r\n"))
            .chain(["data: [DONE]\r\n\r\n".to_owned()])
            .collect()
    }

    fn paths(fake: &Fake) -> Vec<String> {
        fake.seen
            .lock()
            .unwrap()
            .iter()
            .map(|s| s.0.clone())
            .collect()
    }

    #[test]
    fn a_service_gets_the_measured_requests() {
        let cards = r#"{"fiches":[{"type":"terme","replique":2,"texte":"Self Heal : Argo CD remet l'état voulu."}]}"#;
        let fake = fake(vec![
            Reply::Http(200, "application/json", chat_answer(json!(cards))),
            Reply::Http(
                200,
                "text/event-stream",
                chat_sse(&[
                    json!({"choices": [{"delta": {"role": "assistant", "content": ""}}]}),
                    json!({"choices": [{"delta": {"content": "Self Heal "}}]}),
                    json!({"choices": [], "usage": {"total_tokens": 9}}),
                    json!({"choices": [{"delta": {"content": [
                        {"type": "thinking", "thinking": "ignoré"},
                        {"type": "text", "text": "remet l'état voulu."}]}}]}),
                ]),
            ),
        ]);
        let mistral = chat_target(&fake, "ministral-14b-2512");
        let (c, calls) = mixed(&fake, vec![mistral.clone()], vec![mistral]);
        let got = c
            .cards(
                "[2] Interlocuteur : le Self Heal ?",
                &AtomicBool::new(false),
            )
            .unwrap();
        assert_eq!(got[0].text, "Self Heal : Argo CD remet l'état voulu.");
        let mut pieces = Vec::new();
        let text = c
            .ask("p", &AtomicBool::new(false), &mut |p| {
                pieces.push(p.to_owned())
            })
            .unwrap();
        assert_eq!(pieces, ["Self Heal ", "remet l'état voulu."]);
        assert_eq!(text, "Self Heal remet l'état voulu.");
        let seen = fake.seen.lock().unwrap();
        assert_eq!(seen[0].0, "POST /v1/chat/completions HTTP/1.1");
        assert_eq!(seen[0].1, "Bearer cle-mistral");
        let body = &seen[0].2;
        assert_eq!(body["model"], "ministral-14b-2512");
        assert_eq!(body["messages"][0]["content"], CARDS_SYSTEM);
        assert_eq!(
            body["messages"][1]["content"],
            "[2] Interlocuteur : le Self Heal ?"
        );
        let format = &body["response_format"]["json_schema"];
        assert_eq!(format["strict"], true);
        assert_eq!(format["schema"]["additionalProperties"], false);
        assert_eq!(
            format["schema"]["properties"]["fiches"]["items"]["additionalProperties"],
            false
        );
        assert_eq!(seen[1].2["stream"], true);
        assert_eq!(seen[1].2["max_tokens"], 200);
        assert_eq!(seen[1].2["messages"][0]["content"], ASK_SYSTEM);
        assert_eq!(today(&calls, "ministral-14b-2512"), 2);
    }

    fn anthropic_sse(events: &[Value]) -> String {
        events
            .iter()
            .map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap()))
            .collect()
    }

    #[test]
    fn an_anthropic_service_gets_its_own_format() {
        let cards = r#"{"fiches":[{"type":"terme","replique":2,"texte":"Définition."}]}"#;
        let fake = fake(vec![
            Reply::Http(
                200,
                "application/json",
                json!({"type": "message", "stop_reason": "end_turn", "content": [
                    {"type": "thinking", "thinking": ""},
                    {"type": "text", "text": cards}]})
                .to_string(),
            ),
            Reply::Http(
                200,
                "text/event-stream",
                anthropic_sse(&[
                    json!({"type": "message_start", "message": {"content": []}}),
                    json!({"type": "ping"}),
                    json!({"type": "content_block_delta", "index": 0,
                           "delta": {"type": "thinking_delta", "thinking": "ignoré"}}),
                    json!({"type": "content_block_delta", "index": 1,
                           "delta": {"type": "text_delta", "text": "Elle mesure "}}),
                    json!({"type": "content_block_delta", "index": 1,
                           "delta": {"type": "text_delta", "text": "330 m."}}),
                    json!({"type": "message_delta", "delta": {"stop_reason": "max_tokens"}}),
                    json!({"type": "message_stop"}),
                ]),
            ),
            Reply::Http(
                200,
                "text/event-stream",
                anthropic_sse(&[
                    json!({"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}}),
                ]),
            ),
            Reply::Http(
                200,
                "text/event-stream",
                anthropic_sse(&[
                    json!({"type": "message_delta", "delta": {"stop_reason": "refusal"}}),
                ]),
            ),
        ]);
        let target = Target {
            name: "claude".into(),
            model: "claude".into(),
            backend: Backend::Anthropic {
                base_url: fake.base.replace("/v1beta/models/", "/v1/"),
                key: "cle-anthropic".into(),
            },
        };
        let (c, _) = mixed(&fake, vec![target.clone()], vec![target]);
        assert_eq!(
            c.cards("p", &AtomicBool::new(false)).unwrap()[0].text,
            "Définition."
        );
        let go = AtomicBool::new(false);
        assert_eq!(
            c.recap("consigne", "p", &go, &mut |_| {}),
            Ok(("Elle mesure 330 m.".into(), true))
        );
        let failed = |r: Result<String, TextError>| r.unwrap_err().to_string();
        assert!(failed(c.ask("p", &go, &mut |_| {})).contains("Overloaded"));
        assert!(failed(c.ask("p", &go, &mut |_| {})).contains("refusé de répondre"));
        let seen = fake.seen.lock().unwrap();
        assert_eq!(seen[0].0, "POST /v1/messages HTTP/1.1");
        assert_eq!(seen[0].1, "cle-anthropic");
        assert_eq!(seen[0].2["system"], CARDS_SYSTEM);
        let format = &seen[0].2["output_config"]["format"];
        assert_eq!(format["type"], "json_schema");
        assert_eq!(format["schema"]["additionalProperties"], false);
        assert_eq!(seen[1].2["system"], "consigne");
        assert_eq!(
            seen[1].2["messages"],
            json!([{"role": "user", "content": "p"}])
        );
        assert_eq!(seen[2].2["max_tokens"], ASK_MAX_TOKENS + THINKING_ROOM);
    }

    #[test]
    fn a_model_that_only_thinks_gets_more_room() {
        let only_thinks = chat_sse(&[
            json!({"choices": [{"delta": {"reasoning": "…"}}]}),
            json!({"choices": [{"delta": {}, "finish_reason": "length"}]}),
        ]);
        let answers = chat_sse(&[json!({"choices": [{"delta": {"content": "Oui."}}]})]);
        let fake = fake(vec![
            Reply::Http(200, "text/event-stream", only_thinks),
            Reply::Http(200, "text/event-stream", answers.clone()),
            Reply::Http(200, "text/event-stream", answers),
        ]);
        let (c, _) = mixed(&fake, vec![], vec![chat_target(&fake, "penseur")]);
        let go = AtomicBool::new(false);
        assert_eq!(c.ask("p", &go, &mut |_| {}), Ok("Oui.".into()));
        assert_eq!(c.ask("p", &go, &mut |_| {}), Ok("Oui.".into()));
        let seen = fake.seen.lock().unwrap();
        let caps: Vec<_> = seen.iter().map(|s| s.2["max_tokens"].clone()).collect();
        assert_eq!(caps, [200, 4296, 4296]);
    }

    fn chat_piece(text: &str, end: Option<&str>) -> Value {
        json!({"choices": [{"delta": {"content": text}, "finish_reason": end}]})
    }

    /// La réflexion a pris presque toute la place : la réponse dite coupée ne
    /// passe pas pour complète, et la suivante a plus de place.
    #[test]
    fn an_answer_cut_by_thinking_says_so_and_the_next_has_more_room() {
        let cut = chat_sse(&[chat_piece("Elle mesure", Some("length"))]);
        let full = chat_sse(&[chat_piece("Elle mesure 330 m.", Some("stop"))]);
        // Longue et coupée : la place a servi à la réponse.
        let long = "mot ".repeat(150);
        let wordy = chat_sse(&[chat_piece(&long, Some("length"))]);
        let sse = |body| Reply::Http(200, "text/event-stream", body);
        let fake = fake(vec![
            sse(cut),
            sse(full.clone()),
            sse(wordy),
            sse(full.clone()),
        ]);
        let go = AtomicBool::new(false);
        let caps = |from: usize| -> Vec<Value> {
            let seen = fake.seen.lock().unwrap();
            seen[from..]
                .iter()
                .map(|s| s.2["max_tokens"].clone())
                .collect()
        };
        let (c, _) = mixed(&fake, vec![], vec![chat_target(&fake, "penseur")]);
        assert_eq!(c.ask("p", &go, &mut |_| {}), Ok("Elle mesure…".into()));
        let whole = Ok("Elle mesure 330 m.".to_owned());
        assert_eq!(c.ask("p", &go, &mut |_| {}), whole);
        assert_eq!(caps(0), [200, 4296]);
        let (c, _) = mixed(&fake, vec![], vec![chat_target(&fake, "bavard")]);
        let said = c.ask("p", &go, &mut |_| {}).unwrap();
        assert!(said.ends_with("mot…"), "{said}");
        assert_eq!(c.ask("p", &go, &mut |_| {}), whole);
        assert_eq!(caps(2), [200, 200]);
    }

    /// OpenAI : ses modèles qui réfléchissent refusent `max_tokens`.
    #[test]
    fn a_model_that_wants_another_limit_name_gets_it() {
        let no = r#"{"error":{"message":"'max_tokens' is not supported with this model. Use 'max_completion_tokens' instead.","type":"invalid_request_error"}}"#;
        let yes = chat_sse(&[chat_piece("Oui.", Some("stop"))]);
        let fake = fake(vec![
            Reply::Http(400, "application/json", no.into()),
            Reply::Http(200, "text/event-stream", yes.clone()),
            Reply::Http(200, "text/event-stream", yes),
        ]);
        let (c, _) = mixed(&fake, vec![], vec![chat_target(&fake, "penseur")]);
        let go = AtomicBool::new(false);
        for _ in 0..2 {
            assert_eq!(c.ask("p", &go, &mut |_| {}), Ok("Oui.".into()));
        }
        let seen = fake.seen.lock().unwrap();
        assert_eq!(seen[0].2["max_tokens"], 200);
        for later in &seen[1..] {
            assert_eq!(later.2["max_completion_tokens"], 200);
            assert!(later.2.get("max_tokens").is_none());
        }
    }

    /// Le service accepte la demande, puis dit sa panne dans le flux : comme
    /// un refus HTTP 5xx, au modèle suivant.
    #[test]
    fn an_error_before_any_text_goes_to_the_backup() {
        let failing = |error: Value| Reply::Http(200, "text/event-stream", chat_sse(&[error]));
        let fake = fake(vec![
            failing(json!({"error": {"type": "overloaded_error", "message": "Overloaded"}})),
            Reply::Http(200, "text/event-stream", sse(&["Le secours."])),
            failing(json!({"error": {"code": 502, "message": "Bad gateway"}})),
            Reply::Http(200, "text/event-stream", sse(&["Le secours."])),
            failing(json!({"error": {"type": "invalid_request_error", "message": "Trop long"}})),
        ]);
        let backup = Target::gemini("secours", "clé");
        let (c, _) = mixed(&fake, vec![], vec![chat_target(&fake, "choisi"), backup]);
        let go = AtomicBool::new(false);
        for _ in 0..2 {
            let mut heard = String::new();
            let said = c.ask("p", &go, &mut |piece| heard.push_str(piece));
            assert_eq!(
                (said, heard.as_str()),
                (Ok("Le secours.".into()), "Le secours.")
            );
        }
        // La demande elle-même est refusée : elle le serait aussi ailleurs.
        let why = c.ask("p", &go, &mut |_| {}).unwrap_err();
        assert!(why.to_string().contains("Trop long"), "{why}");
        assert_eq!(fake.seen.lock().unwrap().len(), 5);
    }

    /// De même pour les fiches, dont la réponse vient d'un bloc.
    #[test]
    fn a_failure_said_instead_of_the_cards_goes_to_the_backup() {
        let json = |body: Value| Reply::Http(200, "application/json", body.to_string());
        let failure = json!({"error": {"code": 502, "message": "Panne pour cle-mistral"}});
        let read = r#"{"fiches":[{"type":"terme","replique":2,"texte":"Lu."}]}"#;
        let answer = |message: Value| json!({"error": "", "choices": [{"message": message}]});
        let unsupported = json!({"error": {"code": 400, "message": "response_format: no"}});
        let bare = json!({"object": "error", "message": "Surchargé", "code": 503});
        let unpaid = json!({"error": {"code": 402, "message": "Insufficient credits"}});
        let mut replies = Vec::new();
        for failed in [&failure, &bare, &unpaid] {
            replies.push(json(failed.clone()));
            replies.push(json(answer(json!({"content": read}))));
        }
        replies.extend([json(failure), json(unsupported)]);
        let fake = fake(replies);
        let go = AtomicBool::new(false);
        for tried in [2, 4, 6] {
            let chain = vec![chat_target(&fake, "choisi"), chat_target(&fake, "secours")];
            let (c, _) = mixed(&fake, chain, vec![]);
            assert_eq!(c.cards("p", &go).unwrap()[0].text, "Lu.");
            assert_eq!(fake.seen.lock().unwrap().len(), tried);
        }
        // Sans secours : la raison du service, sans la clé qu'elle recopie.
        let (c, _) = mixed(&fake, vec![chat_target(&fake, "choisi")], vec![]);
        let why = c.cards("p", &go).unwrap_err().to_string();
        assert!(
            why.contains("Panne pour") && !why.contains("cle-mistral"),
            "{why}"
        );
        let refused = cause(c.cards("p", &go).map(|_| ()));
        assert!(
            matches!(refused, Err(TextError::Unsupported(_))),
            "{refused:?}"
        );
    }

    /// Le même service déclaré deux fois, chacun avec sa clé : le second sert
    /// de secours au premier.
    #[test]
    fn two_keys_of_one_service_are_two_models() {
        let spent = json!({"error": {"message": "limit: 10 requests per day"}}).to_string();
        let yes = chat_sse(&[chat_piece("Oui.", Some("stop"))]);
        let fake = fake(vec![
            Reply::Http(429, "application/json", spent),
            Reply::Http(200, "text/event-stream", yes),
        ]);
        let mut other = chat_target(&fake, "modèle");
        other.backend = Backend::OpenAi {
            base_url: fake.base.replace("/v1beta/models/", "/v1/"),
            key: "seconde".into(),
        };
        let chain = vec![chat_target(&fake, "modèle"), other];
        let (c, _) = mixed(&fake, vec![], chain);
        let go = AtomicBool::new(false);
        assert_eq!(c.ask("p", &go, &mut |_| {}), Ok("Oui.".into()));
        let seen = fake.seen.lock().unwrap();
        let keys: Vec<_> = seen.iter().map(|s| s.1.as_str()).collect();
        assert_eq!(keys, ["Bearer cle-mistral", "Bearer seconde"]);
    }

    /// Un résumé qui avance dure ce qu'il faut ; muet, il échoue, et l'arrêt
    /// demandé pendant ce silence est vu aussitôt.
    #[test]
    fn a_long_answer_is_cut_by_silence_only() {
        let words = ["Un ", "long ", "résumé ", "qui ", "avance."];
        let pieces = words.map(|w| format!("data: {}\r\n\r\n", answer(w)));
        let pause = Duration::from_millis(150);
        let fake = fake(vec![
            Reply::Drip(pause, pieces.into()),
            Reply::Stall(200),
            // Muet dans la réponse, avant elle, ou dans un refus.
            Reply::Stall(200),
            Reply::Hang,
            Reply::Stall(500),
        ]);
        let calls = Arc::new(Mutex::new(DailyCalls::default()));
        let mut c = Client::for_recap(vec![Target::gemini("m", "clé")], calls);
        c.base = fake.base.clone();
        assert!(matches!(c.patience, Patience::Silence(RECAP_SILENCE)));
        c.patience = Patience::Silence(Duration::from_millis(400));
        let go = AtomicBool::new(false);
        let whole = c.recap("s", "p", &go, &mut |_| {});
        assert_eq!(whole, Ok(("Un long résumé qui avance.".into(), false)));
        assert_eq!(
            cause(c.recap("s", "p", &go, &mut |_| {})),
            Err(TextError::Timeout(0.4))
        );
        c.patience = Patience::Silence(Duration::from_secs(60));
        for silent in ["réponse", "connexion", "refus"] {
            let stop = AtomicBool::new(false);
            let t = Instant::now();
            std::thread::scope(|s| {
                s.spawn(|| {
                    std::thread::sleep(Duration::from_millis(200));
                    stop.store(true, Ordering::Relaxed);
                });
                let stopped = c.recap("s", "p", &stop, &mut |_| {});
                assert_eq!(stopped, Err(TextError::Cancelled), "{silent}");
            });
            assert!(t.elapsed() < Duration::from_secs(2), "{silent}");
        }
    }

    /// Un serveur bloqué qui n'envoie que de l'entretien finit par lasser,
    /// quelle que soit la forme de cet entretien.
    #[test]
    fn upkeep_alone_does_not_wait_forever() {
        let upkeep = [
            ": keep-alive\n\n",
            "event: ping\ndata: {\"type\": \"ping\"}\n\n",
        ];
        let pause = Duration::from_millis(100);
        let fake = fake(
            upkeep
                .map(|line| Reply::Drip(pause, vec![line.to_owned(); 40]))
                .into(),
        );
        let calls = Arc::new(Mutex::new(DailyCalls::default()));
        let mut c = Client::for_recap(vec![Target::gemini("m", "clé")], calls);
        c.base = fake.base.clone();
        c.patience = Patience::Silence(Duration::from_millis(300));
        for line in upkeep {
            assert_eq!(
                cause(c.recap("s", "p", &AtomicBool::new(false), &mut |_| {})),
                Err(TextError::Timeout(1.5)),
                "{line}"
            );
        }
    }

    /// Serveur déclaré sans clé (clé vide) : la demande part sans en-tête de
    /// clé, au format OpenAI comme Anthropic.
    #[test]
    fn a_keyless_server_gets_no_key_header() {
        let answers = chat_sse(&[json!({"choices": [{"delta": {"content": "Oui."}}]})]);
        let fake = fake(vec![Reply::Http(200, "text/event-stream", answers)]);
        let local = Target {
            name: "local".into(),
            model: "local".into(),
            backend: Backend::OpenAi {
                base_url: fake.base.replace("/v1beta/models/", "/v1/"),
                key: String::new(),
            },
        };
        let (c, _) = mixed(&fake, vec![], vec![local]);
        assert_eq!(
            c.ask("p", &AtomicBool::new(false), &mut |_| {}),
            Ok("Oui.".into())
        );
        let seen = fake.seen.lock().unwrap();
        assert_eq!(seen[0].0, "POST /v1/chat/completions HTTP/1.1");
        assert_eq!(seen[0].1, "", "aucune clé envoyée");
    }

    #[test]
    fn a_model_refused_for_the_key_hands_over_for_the_session() {
        let fake = fake(vec![
            Reply::With(
                429,
                "x-ratelimit-limit-req-minute: 0\r\n",
                r#"{"object":"error","message":"Rate limit exceeded","type":"rate_limited"}"#
                    .into(),
            ),
            Reply::Http(200, "application/json", answer(r#"{"fiches":[]}"#)),
            Reply::Http(200, "application/json", answer(r#"{"fiches":[]}"#)),
        ]);
        let chain = vec![
            chat_target(&fake, "mistral-small-2603"),
            Target::gemini("secours", "clé-secrète"),
        ];
        let (c, calls) = mixed(&fake, chain.clone(), chain);
        assert!(c.cards("p", &AtomicBool::new(false)).unwrap().is_empty());
        assert!(c.cards("p", &AtomicBool::new(false)).unwrap().is_empty());
        let seen = paths(&fake);
        assert_eq!(seen[0], "POST /v1/chat/completions HTTP/1.1");
        assert!(seen[1].contains("/secours:") && seen[2].contains("/secours:"));
        assert_eq!(today(&calls, "mistral-small-2603"), 1);
        // Seul : l'erreur le dit, sans nouvel appel.
        let alone = vec![chat_target(&fake, "mistral-small-2603")];
        let (c, _) = mixed(&fake, alone.clone(), alone);
        c.models[0].refused.store(true, Ordering::Relaxed);
        // Le modèle n'y est nommé qu'une fois.
        assert_eq!(
            c.cards("p", &AtomicBool::new(false))
                .unwrap_err()
                .to_string(),
            "mistral-small-2603 : refusé pour cette clé"
        );
    }

    #[test]
    fn a_refused_response_format_sends_only_the_cards_to_the_backup() {
        let fake = fake(vec![
            Reply::Http(
                400,
                "application/json",
                r#"{"error":{"message":"response_format json_schema is not supported"}}"#.into(),
            ),
            Reply::Http(200, "application/json", answer(r#"{"fiches":[]}"#)),
            Reply::Http(200, "application/json", answer(r#"{"fiches":[]}"#)),
            Reply::Http(
                200,
                "text/event-stream",
                chat_sse(&[json!({"choices": [{"delta": {"content": "Oui."}}]})]),
            ),
        ]);
        let chain = vec![
            chat_target(&fake, "petit"),
            Target::gemini("secours", "clé-secrète"),
        ];
        let (c, _) = mixed(&fake, chain.clone(), chain);
        assert!(c.cards("p", &AtomicBool::new(false)).unwrap().is_empty());
        assert!(c.cards("p", &AtomicBool::new(false)).unwrap().is_empty());
        assert_eq!(
            c.ask("p", &AtomicBool::new(false), &mut |_| {}).unwrap(),
            "Oui."
        );
        let seen = paths(&fake);
        assert!(seen[0].contains("/v1/chat/completions"));
        assert!(seen[1].contains("/secours:") && seen[2].contains("/secours:"));
        // « À dire » reste au modèle choisi.
        assert!(seen[3].contains("/v1/chat/completions"));
    }

    #[test]
    fn both_modes_share_their_backup_and_every_key_stays_secret() {
        let fake = fake(vec![Reply::Http(
            500,
            "application/json",
            r#"{"message":"panne avec cle-mistral et clé-secrète"}"#.into(),
        )]);
        let backup = Target::gemini("secours", "clé-secrète");
        let (c, _) = mixed(
            &fake,
            vec![chat_target(&fake, "fiches"), backup.clone()],
            vec![chat_target(&fake, "a-dire"), backup],
        );
        assert_eq!(c.models.len(), 3);
        assert_eq!(
            (c.cards_chain.as_slice(), c.ask_chain.as_slice()),
            (&[0, 1][..], &[2, 1][..])
        );
        let alone = [
            chat_target(&fake, "fiches"),
            Target::gemini("autre", "clé-secrète"),
        ];
        let (c, _) = mixed(&fake, alone[..1].to_vec(), alone[1..].to_vec());
        match cause(c.cards("p", &AtomicBool::new(false))) {
            Err(TextError::Http {
                status: 500,
                message,
            }) => {
                assert_eq!(message, "panne avec *** et ***");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn stream_errors_are_reported() {
        assert_eq!(
            stream_text(r#"{"error":{"message":"interrompu"}}"#),
            Err(TextError::Server("interrompu".into()))
        );
        let spent = r#"{"error":{"code":429,"message":"limit: 10 requests per day"}}"#;
        assert!(stream_text(spent).unwrap_err().daily_quota());
        assert_eq!(stream_text(&answer("ok")).unwrap(), "ok");
        // Refusée d'emblée, ou en route : ce qui est arrivé n'est pas la réponse.
        let blocked = "data: {\"candidates\":[{\"finishReason\":\"SAFETY\"}]}\r\n\r\n";
        let begun = format!("data: {}\r\n\r\n{blocked}", answer("Elle mesure"));
        for (stream, heard) in [(blocked.to_owned(), ""), (begun, "Elle mesure")] {
            let fake = fake(vec![Reply::Http(200, "text/event-stream", stream)]);
            let (c, _) = client(&fake, None);
            let mut text = String::new();
            let said = c.ask("p", &AtomicBool::new(false), &mut |more| {
                text.push_str(more)
            });
            assert_eq!(cause(said), Err(TextError::Declined));
            assert_eq!(text, heard);
        }
        // Bloqué ou refusé, selon le service ; une fin ordinaire n'en est pas un.
        for refused in [
            stream_text(r#"{"promptFeedback":{"blockReason":"PROHIBITED_CONTENT"}}"#),
            chat_stream_text(r#"{"choices":[{"delta":{},"finish_reason":"content_filter"}]}"#),
            chat_stream_text(r#"{"choices":[{"delta":{"refusal":"Désolé."}}]}"#),
        ] {
            assert_eq!(refused, Err(TextError::Declined));
        }
        for ended in [
            stream_text(r#"{"candidates":[{"finishReason":"STOP"}]}"#),
            stream_text(r#"{"candidates":[{"finishReason":"OTHER"}]}"#),
            chat_stream_text(r#"{"choices":[{"delta":{"refusal":null},"finish_reason":"stop"}]}"#),
            chat_stream_text(r#"{"choices":[{"delta":{"refusal":""}}]}"#),
        ] {
            assert_eq!(ended.as_deref(), Ok(""));
        }
        // Des fiches commencées puis refusées ne sont pas « illisibles ».
        let begun = json!({"candidates": [{
            "content": {"parts": [{"text": "{\"fiches\": [{"}]}, "finishReason": "SAFETY",
        }]});
        for cards in [
            parse_cards(r#"{"candidates":[{"finishReason":"SAFETY"}]}"#),
            parse_cards(&begun.to_string()),
            parse_chat_cards(
                r#"{"choices":[{"message":{"content":"{"},"finish_reason":"content_filter"}]}"#,
            ),
        ] {
            assert_eq!(cards, Err(TextError::Declined));
        }
    }

    #[test]
    fn a_recap_has_its_own_instruction_and_says_when_it_is_cut() {
        let cut = json!({"candidates": [{
            "content": {"parts": [{"text": " fin"}]}, "finishReason": "MAX_TOKENS",
        }]});
        let fake = fake(vec![
            Reply::Http(
                200,
                "text/event-stream",
                format!("{}data: {cut}\r\n\r\n", sse(&["Début"])),
            ),
            Reply::Http(200, "text/event-stream", sse(&["Tout"])),
        ]);
        let (c, calls) = client(&fake, None);
        let go = || c.recap("Résume.", "texte", &AtomicBool::new(false), &mut |_| {});
        assert_eq!(go(), Ok(("Début fin".into(), true)));
        assert_eq!(go(), Ok(("Tout".into(), false)));
        assert_eq!(today(&calls, "principal"), 2);
        let seen = fake.seen.lock().unwrap();
        let body = &seen[0].2;
        assert_eq!(body["systemInstruction"]["parts"][0]["text"], "Résume.");
        assert_eq!(
            body["generationConfig"]["maxOutputTokens"],
            RECAP_MAX_TOKENS
        );
    }

    /// Le dernier morceau porte à la fois du texte et la raison de l'arrêt :
    /// le début d'une réponse ne passe pas pour elle.
    #[test]
    fn an_answer_stopped_with_its_last_words_is_not_whole() {
        let ends = |why: &str| {
            json!({"candidates": [{
                "content": {"parts": [{"text": " 330"}]}, "finishReason": why,
            }]})
        };
        for (why, cut) in [("RECITATION", Cut::Declined), ("OTHER", Cut::Stopped)] {
            let stream = format!("{}data: {}\r\n\r\n", sse(&["Elle mesure"]), ends(why));
            let reply = || Reply::Http(200, "text/event-stream", stream.clone());
            let fake = fake(vec![reply(), reply()]);
            let (c, _) = client(&fake, None);
            let go = AtomicBool::new(false);
            let mut text = String::new();
            let said = c.ask("p", &go, &mut |more| text.push_str(more));
            assert_eq!(said, Err(cut.error()), "{why}");
            assert_eq!(text, "Elle mesure 330");
            // Un résumé garde son début, et le dit.
            let recap = c.recap("s", "p", &go, &mut |_| {});
            assert_eq!(recap, Ok((text, true)), "{why}");
            // Aucune réflexion n'a pris la place : rien à agrandir ensuite.
            assert!(!c.models[0].thinks.load(Ordering::Relaxed));
        }
        let chat = |why: Option<&str>| cut_short(&chat_piece("mot", why));
        for (why, cut) in [
            ("content_filter", Cut::Declined),
            ("error", Cut::Stopped),
            ("length", Cut::Length),
            ("model_length", Cut::Full),
        ] {
            assert_eq!(chat(Some(why)), Some(cut), "{why}");
        }
        for (why, cut) in [
            ("refusal", Some(Cut::Declined)),
            ("max_tokens", Some(Cut::Length)),
            ("model_context_window_exceeded", Some(Cut::Full)),
            ("end_turn", None),
        ] {
            let ended = json!({"type": "message_delta", "delta": {"stop_reason": why}});
            assert_eq!(cut_short(&ended), cut, "{why}");
        }
        // Une fin que voxbridge ne connaît pas reste une fin.
        for whole in [None, Some("stop"), Some("eos_token")] {
            assert_eq!(chat(whole), None);
        }
        assert_eq!(cut_short(&ends("STOP")), None);
    }

    #[test]
    fn thoughts_written_in_the_answer_are_left_out() {
        let read = |pieces: &[&str]| {
            let mut thoughts = Thoughts::default();
            let mut said: String = pieces.iter().map(|p| thoughts.skip((*p).into())).collect();
            said.push_str(&thoughts.rest());
            said.trim().to_owned()
        };
        let split = ["\n<th", "ink>plan {a} < b</thi", "nk>\n", "\nBon", "jour"];
        assert_eq!(read(&split), "Bonjour");
        assert_eq!(read(&["<think></think>", "Oui."]), "Oui.");
        // Arrêtée en pleine réflexion : rien n'est dit.
        assert_eq!(read(&["<think>je cherche", " encore"]), "");
        // Une réponse qui commence autrement reste entière.
        for whole in [&["<t", "able>"][..], &["<"], &["Le mot ", "<think>"]] {
            assert_eq!(read(whole), whole.concat());
        }
        let cards = r#"<think>{ une idée }</think>{"fiches": []}"#;
        assert_eq!(cards_from_text(cards), Ok(Vec::new()));
        // La balise citée dans une fiche n'en est pas une.
        let quoted = r#"{"fiches": [{"type": "terme", "texte": "</think> : fin"}]}"#;
        assert!(cards_from_text(quoted).is_ok());
        // Et par le flux d'un service.
        let pieces = ["<think>je cherche", "</think>", "Oui."].map(|text| chat_piece(text, None));
        let body = chat_sse(&pieces);
        let fake = fake(vec![Reply::Http(200, "text/event-stream", body)]);
        let (c, _) = mixed(&fake, vec![], vec![chat_target(&fake, "penseur")]);
        let mut shown = String::new();
        let said = c.ask("p", &AtomicBool::new(false), &mut |more| {
            shown.push_str(more)
        });
        assert_eq!((said, shown.as_str()), (Ok("Oui.".into()), "Oui."));
    }

    /// Modèle Gemini qui n'a rendu que sa réflexion : une seconde demande avec
    /// plus de place, et les suivantes l'ont d'office.
    #[test]
    fn a_gemini_model_that_only_thinks_gets_more_room() {
        let only_thinks = format!(
            "data: {}\r\n\r\n",
            json!({"candidates": [{
                "content": {"parts": [{"text": "…", "thought": true}]},
                "finishReason": "MAX_TOKENS",
            }]})
        );
        let fake = fake(vec![
            Reply::Http(200, "text/event-stream", only_thinks),
            Reply::Http(200, "text/event-stream", sse(&["Oui."])),
            Reply::Http(200, "text/event-stream", sse(&["Oui."])),
        ]);
        let (c, _) = client(&fake, None);
        let go = AtomicBool::new(false);
        assert_eq!(c.ask("p", &go, &mut |_| {}), Ok("Oui.".into()));
        assert_eq!(c.ask("p", &go, &mut |_| {}), Ok("Oui.".into()));
        let seen = fake.seen.lock().unwrap();
        let caps: Vec<_> = seen
            .iter()
            .map(|s| s.2["generationConfig"]["maxOutputTokens"].clone())
            .collect();
        assert_eq!(caps, [200, 4296, 4296]);
    }
}
