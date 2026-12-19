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
use voxbridge_gemini::assist::{ANTHROPIC_VERSION, needs_payment, refused_for_key};

use crate::i18n::tr;

/// Délai d'un verdict, requête entière : au-delà, la réplique part comme sans
/// tri (mesuré : 0,14 s en local, 0,34 s par la passerelle). Provisoire.
pub const TRIAGE_TIMEOUT: Duration = Duration::from_secs(2);

/// Phrase d'essai (« Tester », découverte) : à garder. Jamais le texte d'une
/// conversation.
pub const SAMPLE: &str =
    "Nouvelle réplique, de Interlocuteur : « La tour Eiffel mesure cinq cents mètres. »";

/// Modèles essayés d'office par une découverte : un appel chacun, payant sur
/// une passerelle. Un service qui en annonce davantage (OpenRouter : 385) est
/// seulement listé ; l'utilisateur choisit ceux à essayer ([`try_model`]).
pub const DISCOVER_MAX: usize = 10;

/// Délai d'un essai de la découverte : un modèle de texte répond longuement à
/// la phrase d'essai (ministral : plus de 2 s, vu le 2026-10-22), le délai du
/// tri le ferait passer pour muet.
const DISCOVER_TIMEOUT: Duration = Duration::from_secs(15);

/// Longueur maximale de la réponse à la phrase d'essai : la réponse System
/// One tient en quelques dizaines de jetons ; un modèle de texte peut ne
/// plus s'arrêter (ministral-8b : plus de 15 s sans limite).
const DISCOVER_MAX_TOKENS: u32 = 256;

/// Échec d'une demande de verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// Le service refuse ce modèle avec cette clé : limite par minute à 0
    /// ([`refused_for_key`]), HTTP 402 (compte sans abonnement), ou HTTP 403 (Mistral : modèle « Labs » à activer dans l'organisation) ;
    /// la raison est dans le texte.
    Refused(String),
    Other(String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failure::Refused(why) | Failure::Other(why) => f.write_str(why),
        }
    }
}

impl From<String> for Failure {
    fn from(why: String) -> Self {
        Failure::Other(why)
    }
}

/// Modèle de décision d'une session.
pub struct TriageClient {
    agent: ureq::Agent,
    url: String,
    protocol: TriageProtocol,
    model: String,
    key: Option<String>,
    threshold: f64,
    timeout: Duration,
    /// Longueur maximale de la réponse d'une passerelle (découverte).
    max_tokens: Option<u32>,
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
            TriageProtocol::Anthropic => format!("{base}/messages"),
        };
        Self {
            agent,
            url,
            protocol: cfg.protocol,
            model: cfg.model.trim().to_owned(),
            key: key.filter(|k| !k.trim().is_empty()),
            threshold: f64::from(cfg.threshold) / 100.0,
            timeout,
            max_tokens: None,
        }
    }

    /// La réplique de probabilité `p` est gardée.
    pub fn keeps(&self, p: f64) -> bool {
        p >= self.threshold
    }

    /// Probabilité que la réplique (`state`, texte de
    /// [`voxbridge_core::assistant::TriageItem`]) mérite une demande.
    pub fn judge(&self, state: &str) -> Result<f64, String> {
        self.verdict(state).map_err(|e| e.to_string())
    }

    fn verdict(&self, state: &str) -> Result<f64, Failure> {
        let mut req = self
            .agent
            .post(&self.url)
            .header("content-type", "application/json");
        for (name, value) in auth(self.protocol, self.key.as_deref()) {
            req = req.header(name, value);
        }
        let mut body = request_body(self.protocol, &self.model, state);
        if let Some(n) = self
            .max_tokens
            .filter(|_| self.protocol != TriageProtocol::SystemOne)
        {
            body["max_tokens"] = json!(n);
        }
        let body = body.to_string();
        let response = req.send(body).map_err(|e| self.network(e))?;
        let status = response.status().as_u16();
        if (300..400).contains(&status) {
            return Err(tr(
                format!(
                    "HTTP {status} : redirection refusée (l'adresse doit répondre directement)"
                ),
                format!("HTTP {status}: redirect refused (the address must answer directly)"),
                format!("HTTP {status}：拒绝重定向（该地址必须直接响应）"),
            )
            .into());
        }
        if status == 429 && refused_for_key(response.headers()) {
            return Err(Failure::Refused(
                tr(
                    "refusé pour cette clé (0 requête par minute permise)",
                    "refused for this key (0 requests per minute allowed)",
                    "此密钥被拒绝（每分钟允许 0 次请求）",
                )
                .into(),
            ));
        }
        let text = response
            .into_body()
            .read_to_string()
            .map_err(|e| self.network(e))?;
        if status == 403 {
            let why = error_message(&text);
            return Err(Failure::Refused(tr(
                format!("refusé pour cette clé : {why}"),
                format!("refused for this key: {why}"),
                format!("此密钥被拒绝：{why}"),
            )));
        }
        if status == 402 {
            return Err(Failure::Refused(format!(
                "{}{}{}",
                needs_payment(),
                crate::i18n::colon(),
                error_message(&text)
            )));
        }
        if status != 200 {
            return Err(format!(
                "HTTP {status}{}{}",
                crate::i18n::colon(),
                error_message(&text)
            )
            .into());
        }
        Ok(parse(self.protocol, &text)?)
    }

    fn network(&self, e: ureq::Error) -> String {
        match e {
            ureq::Error::Timeout(_) => {
                let after = crate::i18n::seconds(f64::from(self.timeout.as_secs_f32()), 1);
                tr(
                    format!("pas de réponse en {after}"),
                    format!("no answer within {after}"),
                    format!("{after}内没有响应"),
                )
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
/// passerelle répond autre chose ([`DISCOVER_TIMEOUT`]) ; `Err` : pas de
/// réponse exploitable, ou modèle refusé pour la clé.
pub fn recognize(
    protocol: TriageProtocol,
    base_url: &str,
    model: &str,
    key: Option<&str>,
) -> Result<Capability, Failure> {
    let ep = DecisionEndpoint {
        protocol,
        base_url: base_url.trim().to_owned(),
        model: model.trim().to_owned(),
        threshold: 30,
        service: None,
    };
    let client = TriageClient {
        max_tokens: Some(DISCOVER_MAX_TOKENS),
        ..TriageClient::with_timeout(&ep, key.map(str::to_owned), DISCOVER_TIMEOUT)
    };
    match client.verdict(SAMPLE) {
        Ok(_) => Ok(Capability::Decision),
        Err(Failure::Other(e))
            if protocol != TriageProtocol::SystemOne
                && (e.starts_with("contenu de la réponse illisible")
                    || e == "réponse sans probabilité") =>
        {
            Ok(Capability::Text)
        }
        Err(e) => Err(e),
    }
}

/// Essaie `m` (un appel) et note ce qu'il sait faire, ou pourquoi il n'a pas
/// répondu.
pub fn try_model(
    protocol: TriageProtocol,
    base_url: &str,
    key: Option<&str>,
    m: &ServiceModel,
) -> ServiceModel {
    let mut m = ServiceModel {
        capability: Capability::Unknown,
        refused: false,
        error: String::new(),
        ..m.clone()
    };
    match recognize(protocol, base_url, &m.id, key) {
        Ok(c) => m.capability = c,
        Err(Failure::Refused(why)) => {
            m.refused = true;
            m.error = why;
        }
        Err(Failure::Other(e)) => m.error = e,
    }
    m
}

/// Reprend dans `found` les essais déjà faits (`known`) des modèles qu'une
/// nouvelle liste n'a pas réessayés. `same_key` faux : la clé a changé, seuls
/// les essais réussis sont repris.
pub fn keep_trials(found: &mut [ServiceModel], known: &[ServiceModel], same_key: bool) {
    for m in found.iter_mut().filter(|m| !m.tried()) {
        if let Some(old) = known
            .iter()
            .find(|k| k.tried() && k.id == m.id && (same_key || k.error.is_empty() && !k.refused))
        {
            m.capability = old.capability;
            m.refused = old.refused;
            m.error = old.error.clone();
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
            return Err(tr("réglage interrompu", "tuning interrupted", "调整已中断").into());
        }
        let p = client.judge(&sample.state).map_err(|e| {
            let n = i + 1;
            tr(
                format!("phrase d'essai {n} : {e}"),
                format!("test sentence {n}: {e}"),
                format!("测试句 {n}：{e}"),
            )
        })?;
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
    /// Modèles listés mais pas essayés (plus de [`DISCOVER_MAX`]).
    pub untested: usize,
    /// Modèles que le service dit sans conversation (plongements, OCR,
    /// transcription…), pas essayés ni gardés.
    pub without_chat: usize,
}

/// « Tester et découvrir » : liste des modèles (passerelle), alias regroupés
/// et modèles sans conversation écartés quand le service les décrit, puis
/// chacun essayé avec la phrase d'essai s'il y en a au plus
/// [`DISCOVER_MAX`] ; un serveur System One n'a pas de
/// liste, le modèle est celui que l'utilisateur a donné (`typed`).
pub fn discover(
    protocol: TriageProtocol,
    base_url: &str,
    key: Option<&str>,
    typed: Option<&str>,
) -> Result<Discovery, String> {
    let typed = typed.map(str::trim).filter(|m| !m.is_empty());
    let (mut models, without_chat) = match protocol {
        TriageProtocol::Chat | TriageProtocol::Anthropic => {
            group(catalog(protocol, base_url, key, DISCOVER_TIMEOUT)?)
        }
        TriageProtocol::SystemOne => (Vec::new(), 0),
    };
    if let Some(m) = typed.filter(|m| {
        !models
            .iter()
            .any(|s| s.id == *m || s.aliases.iter().any(|a| a == m))
    }) {
        models.insert(
            0,
            ServiceModel {
                id: m.to_owned(),
                ..ServiceModel::default()
            },
        );
    }
    if models.is_empty() {
        return Err(match protocol {
            TriageProtocol::SystemOne => tr(
                "nom du modèle à indiquer",
                "model name needed",
                "需要填写模型名称",
            )
            .into(),
            _ if without_chat > 0 => tr(
                "aucun modèle de conversation annoncé",
                "no chat model listed",
                "未列出对话模型",
            )
            .into(),
            _ => tr("aucun modèle annoncé", "no model listed", "未列出模型").into(),
        });
    }
    let mut found = Discovery {
        models: Vec::new(),
        errors: Vec::new(),
        untested: 0,
        without_chat,
    };
    if models.len() > DISCOVER_MAX {
        found.untested = models.len();
        found.models = models;
        return Ok(found);
    }
    for m in models {
        let m = try_model(protocol, base_url, key, &m);
        if !m.error.is_empty() {
            found.errors.push((m.id.clone(), m.error.clone()));
        }
        found.models.push(m);
    }
    Ok(found)
}

/// Modèle annoncé par `GET <adresse>/models` ; `aliases` et `chat` seulement
/// quand le service les décrit (Mistral : `aliases`,
/// `capabilities.completion_chat` ; OpenRouter : [`talks`]).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Listed {
    id: String,
    aliases: Vec<String>,
    chat: Option<bool>,
}

/// Le modèle converse-t-il en direct, d'après `endpoints` (chemins servis :
/// les `:batch` d'OpenRouter n'ont que `/api/v1/batches`) et
/// `architecture.output_modalities` ; `None` : pas dit.
fn talks(protocol: TriageProtocol, m: &Value) -> Option<bool> {
    if let Some(chat) = m["capabilities"]["completion_chat"].as_bool() {
        return Some(chat);
    }
    let path = match protocol {
        TriageProtocol::Anthropic => "/messages",
        _ => "/chat/completions",
    };
    let has = |list: &Value, ok: &dyn Fn(&str) -> bool| {
        list.as_array()
            .filter(|l| !l.is_empty())
            .map(|l| l.iter().filter_map(Value::as_str).any(ok))
    };
    let served = has(&m["endpoints"], &|e| e.ends_with(path));
    let text = has(&m["architecture"]["output_modalities"], &|o| o == "text");
    (served == Some(false) || text == Some(false)).then_some(false)
}

/// En-têtes de la clé, selon le service.
fn auth(protocol: TriageProtocol, key: Option<&str>) -> Vec<(&'static str, String)> {
    let key = key.map(str::trim).filter(|k| !k.is_empty());
    match protocol {
        TriageProtocol::Anthropic => key
            .map(|k| ("x-api-key", k.to_owned()))
            .into_iter()
            .chain([("anthropic-version", ANTHROPIC_VERSION.to_owned())])
            .collect(),
        _ => key
            .map(|k| ("authorization", format!("Bearer {k}")))
            .into_iter()
            .collect(),
    }
}

/// Un nom daté (`ministral-14b-2512`) : il désigne toujours la même version,
/// contrairement à `-latest`.
fn dated(id: &str) -> bool {
    id.rsplit('-')
        .next()
        .is_some_and(|tail| tail.len() == 4 && tail.bytes().all(|b| b.is_ascii_digit()))
}

/// Liste regroupée par alias (un groupe = un modèle), nom daté gardé s'il y
/// en a un ; renvoie aussi le nombre de groupes sans conversation, écartés.
/// Sans alias ni capacités annoncés, chaque nom reste un modèle à essayer.
fn group(listed: Vec<Listed>) -> (Vec<ServiceModel>, usize) {
    struct Group {
        /// Noms listés, dans l'ordre de la liste.
        ids: Vec<String>,
        /// Tous les noms (listés et alias), dans l'ordre d'arrivée.
        names: Vec<String>,
        chat: Option<bool>,
    }
    let mut groups: Vec<Group> = Vec::new();
    for m in listed {
        let names: Vec<String> = std::iter::once(m.id.clone()).chain(m.aliases).collect();
        match groups
            .iter_mut()
            .find(|g| g.names.iter().any(|n| names.contains(n)))
        {
            Some(g) => {
                if !g.ids.contains(&m.id) {
                    g.ids.push(m.id);
                }
                for n in names {
                    if !g.names.contains(&n) {
                        g.names.push(n);
                    }
                }
                g.chat = match (g.chat, m.chat) {
                    (Some(true), _) | (_, Some(true)) => Some(true),
                    (Some(false), Some(false)) => Some(false),
                    _ => None,
                };
            }
            None => groups.push(Group {
                ids: vec![m.id],
                names,
                chat: m.chat,
            }),
        }
    }
    let without_chat = groups.iter().filter(|g| g.chat == Some(false)).count();
    let models = groups
        .into_iter()
        .filter(|g| g.chat != Some(false))
        .map(|g| {
            let id = g
                .ids
                .iter()
                .find(|id| dated(id))
                .unwrap_or(&g.ids[0])
                .clone();
            ServiceModel {
                aliases: g.names.into_iter().filter(|n| *n != id).collect(),
                id,
                ..ServiceModel::default()
            }
        })
        .collect();
    (models, without_chat)
}

/// Modèles annoncés par le service (`GET <adresse>/models`) : sonde sans
/// texte de conversation, redirection refusée, réponse en 2 s au plus.
/// Plus appelée par l'interface (le registre juge les serveurs) : garde le
/// test de la liste, qui refuse les redirections.
#[cfg(test)]
fn list_models(base_url: &str, key: Option<&str>) -> Result<Vec<String>, String> {
    let listed = catalog(TriageProtocol::Chat, base_url, key, TRIAGE_TIMEOUT)?;
    Ok(listed.into_iter().map(|m| m.id).collect())
}

fn catalog(
    protocol: TriageProtocol,
    base_url: &str,
    key: Option<&str>,
    timeout: Duration,
) -> Result<Vec<Listed>, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .max_redirects(0)
        .build()
        .into();
    let mut url = format!("{}/models", base_url.trim().trim_end_matches('/'));
    if protocol == TriageProtocol::Anthropic {
        // Liste par pages de 20 sinon.
        url.push_str("?limit=1000");
    }
    let mut req = agent.get(&url);
    for (name, value) in auth(protocol, key) {
        req = req.header(name, value);
    }
    let hide = |message: String| match key {
        Some(k) if !k.trim().is_empty() => message.replace(k.trim(), "…"),
        _ => message,
    };
    let response = req.call().map_err(|e| match e {
        ureq::Error::Timeout(_) => format!("pas de réponse en {} s", timeout.as_secs()),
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
        .filter_map(|m| {
            Some(Listed {
                id: m["id"].as_str()?.to_owned(),
                aliases: m["aliases"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|n| n.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default(),
                chat: talks(protocol, m),
            })
        })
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
        // Modèles de texte seulement : la phrase d'essai, sans question.
        TriageProtocol::Anthropic => json!({
            "model": model,
            "max_tokens": DISCOVER_MAX_TOKENS,
            "messages": [{"role": "user", "content": state}],
        }),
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
                // Modèle qui a tout dépensé en réflexion : il a répondu.
                Value::Null if body["choices"][0]["message"].is_object() => String::new(),
                _ => return Err("réponse sans choices[0].message.content".into()),
            };
            serde_json::from_str(&content)
                .map_err(|_| "contenu de la réponse illisible (pas du JSON)".to_owned())?
        }
        TriageProtocol::Anthropic if body["content"].is_array() => {
            return Err("contenu de la réponse illisible (modèle de texte)".into());
        }
        TriageProtocol::Anthropic => return Err("réponse sans contenu".into()),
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

/// Message court d'une erreur (`{error: {message}}` d'OpenAI et LiteLLM,
/// `{message}` de Mistral, ou texte).
fn error_message(text: &str) -> String {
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
                    capability: Capability::Decision,
                    ..ServiceModel::default()
                },
                ServiceModel {
                    id: "bavard".into(),
                    capability: Capability::Text,
                    ..ServiceModel::default()
                },
            ]
        );
        assert_eq!(
            (found.errors.len(), found.untested, found.without_chat),
            (0, 0, 0)
        );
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

    #[test]
    fn a_long_catalog_is_listed_without_any_call() {
        let direct = json!(["/api/v1/chat/completions", "/api/v1/messages"]);
        let mut data: Vec<Value> = (0..12)
            .map(|i| json!({"id": format!("m{i}"), "endpoints": direct}))
            .collect();
        data.push(json!({"id": "m0:batch", "endpoints": ["/api/v1/batches"]}));
        data.push(json!({"id": "image", "architecture": {"output_modalities": ["image"]}}));
        let list = json!({"data": data}).to_string();
        // Une seule réponse : un essai échouerait.
        let url = serve_seq(vec![http("200 OK", "connection: close\r\n", &list)]);
        let mut found = discover(TriageProtocol::Chat, &url, None, None).unwrap();
        assert_eq!((found.models.len(), found.untested), (12, 12));
        assert_eq!(found.without_chat, 2);
        assert!(found.errors.is_empty() && found.models.iter().all(|m| !m.tried()));
        // Essais déjà faits : repris ; un refus ne l'est pas avec une autre clé.
        let known = [
            ServiceModel {
                id: "m1".into(),
                capability: Capability::Text,
                ..ServiceModel::default()
            },
            ServiceModel {
                id: "m2".into(),
                refused: true,
                error: "refusé".into(),
                ..ServiceModel::default()
            },
        ];
        keep_trials(&mut found.models, &known, false);
        assert_eq!(found.models[1], known[0]);
        assert!(!found.models[2].refused);
        keep_trials(&mut found.models, &known, true);
        assert_eq!(found.models[2], known[1]);
    }

    #[test]
    fn an_anthropic_service_is_tried_in_its_own_format() {
        let (url, rx) = serve(
            http(
                "200 OK",
                "",
                r#"{"data":[{"id":"claude","type":"model"}],"has_more":false}"#,
            ),
            Duration::ZERO,
        );
        let listed = catalog(
            TriageProtocol::Anthropic,
            &url,
            Some("sk-essai"),
            TRIAGE_TIMEOUT,
        );
        assert_eq!(listed.unwrap()[0].id, "claude");
        let request = rx.recv().unwrap().to_lowercase();
        assert!(
            request.starts_with("get /v1/models?limit=1000 "),
            "{request}"
        );
        assert!(request.contains("x-api-key: sk-essai") && !request.contains("authorization"));
        // Réponse faite de réflexion seule : c'est bien un modèle de texte.
        let (url, rx) = serve(
            http(
                "200 OK",
                "",
                r#"{"type":"message","content":[],"stop_reason":"max_tokens"}"#,
            ),
            Duration::ZERO,
        );
        let m = ServiceModel {
            id: "claude".into(),
            ..ServiceModel::default()
        };
        let tried = try_model(TriageProtocol::Anthropic, &url, Some("sk-essai"), &m);
        assert_eq!(
            (tried.capability, tried.error.as_str()),
            (Capability::Text, "")
        );
        let request = rx.recv().unwrap();
        assert!(request.starts_with("POST /v1/messages "), "{request}");
        assert!(request.contains("anthropic-version: 2023-06-01"));
        assert!(request.contains("\"max_tokens\":256"));
        let (url, _rx) = serve(
            http(
                "401 Unauthorized",
                "",
                r#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#,
            ),
            Duration::ZERO,
        );
        let tried = try_model(TriageProtocol::Anthropic, &url, Some("sk-essai"), &m);
        assert_eq!(tried.capability, Capability::Unknown);
        assert!(tried.error.contains("invalid x-api-key"), "{}", tried.error);
    }

    #[test]
    fn aliases_are_grouped_and_models_without_chat_skipped() {
        // Extrait de la liste de Mistral (2026-10-22), dans son ordre.
        let list = json!({"data": [
            {"id": "codestral-2508", "aliases": ["codestral-latest", "mistral-code-latest"],
             "capabilities": {"completion_chat": true}},
            {"id": "codestral-latest", "aliases": ["codestral-2508", "mistral-code-latest"],
             "capabilities": {"completion_chat": true}},
            {"id": "mistral-code-latest", "aliases": ["codestral-2508", "codestral-latest"],
             "capabilities": {"completion_chat": true}},
            {"id": "mistral-medium-latest", "aliases": ["mistral-medium", "mistral-medium-2604"],
             "capabilities": {"completion_chat": true}},
            {"id": "mistral-medium", "aliases": ["mistral-medium-latest", "mistral-medium-2604"],
             "capabilities": {"completion_chat": true}},
            {"id": "mistral-medium-2604", "aliases": ["mistral-medium-latest", "mistral-medium"],
             "capabilities": {"completion_chat": true}},
            {"id": "mistral-embed-2312", "aliases": ["mistral-embed"],
             "capabilities": {"completion_chat": false}},
            {"id": "mistral-embed", "aliases": ["mistral-embed-2312"],
             "capabilities": {"completion_chat": false}},
            {"id": "mistral-moderation-2603", "aliases": [],
             "capabilities": {"completion_chat": false}},
        ]})
        .to_string();
        let refused = http(
            "429 Too Many Requests",
            "connection: close\r\nx-ratelimit-limit-req-minute: 0\r\n",
            r#"{"object":"error","message":"Rate limit exceeded","type":"rate_limited"}"#,
        );
        let url = serve_seq(vec![
            http("200 OK", "connection: close\r\n", &list),
            chat("Je ne suis pas un modèle de décision."),
            refused,
        ]);
        let found = discover(TriageProtocol::Chat, &url, Some("sk-essai"), None).unwrap();
        // Deux modèles essayés (deux appels) : le nom daté est gardé.
        assert_eq!(
            found.models,
            [
                ServiceModel {
                    id: "codestral-2508".into(),
                    capability: Capability::Text,
                    aliases: vec!["codestral-latest".into(), "mistral-code-latest".into()],
                    refused: false,
                    error: String::new(),
                },
                ServiceModel {
                    id: "mistral-medium-2604".into(),
                    capability: Capability::Unknown,
                    aliases: vec!["mistral-medium-latest".into(), "mistral-medium".into()],
                    refused: true,
                    error: "refusé pour cette clé (0 requête par minute permise)".into(),
                },
            ]
        );
        assert_eq!((found.untested, found.without_chat), (0, 2));
        assert_eq!(
            found.errors,
            [(
                "mistral-medium-2604".to_owned(),
                "refusé pour cette clé (0 requête par minute permise)".to_owned()
            )]
        );
        // HTTP 403 (modèle « Labs » non activé) : refusé aussi, raison gardée.
        let url = serve_seq(vec![
            http(
                "200 OK",
                "connection: close\r\n",
                r#"{"data":[{"id":"labs-1"}]}"#,
            ),
            http(
                "403 Forbidden",
                "connection: close\r\n",
                r#"{"message":"Model labs-1 is a Labs model.","type":"invalid_request"}"#,
            ),
        ]);
        let labs = discover(TriageProtocol::Chat, &url, None, None).unwrap();
        assert!(labs.models[0].refused);
        assert_eq!(
            labs.errors[0].1,
            "refusé pour cette clé : Model labs-1 is a Labs model."
        );
        // HTTP 402 (compte Mistral sans abonnement, 2026-12-17).
        let url = serve_seq(vec![
            http(
                "200 OK",
                "connection: close\r\n",
                r#"{"data":[{"id":"ministral-14b-2512"}]}"#,
            ),
            http(
                "402 Payment Required",
                "connection: close\r\n",
                r#"{"message":"You need a subscription to access this API."}"#,
            ),
        ]);
        let unpaid = discover(TriageProtocol::Chat, &url, None, None).unwrap();
        assert!(unpaid.models[0].refused);
        assert_eq!(unpaid.models[0].short_error(), needs_payment());
        assert!(unpaid.models[0].error.ends_with("access this API."));
        // Un 429 passager (sans limite à 0) n'est pas un refus.
        let url = serve_seq(vec![
            http(
                "200 OK",
                "connection: close\r\n",
                r#"{"data":[{"id":"sature"}]}"#,
            ),
            http(
                "429 Too Many Requests",
                "connection: close\r\nx-ratelimit-limit-req-minute: 188\r\n",
                r#"{"message":"Rate limit exceeded"}"#,
            ),
        ]);
        let busy = discover(TriageProtocol::Chat, &url, None, None).unwrap();
        assert!(!busy.models[0].refused);
        assert_eq!(busy.errors[0].1, "HTTP 429 : Rate limit exceeded");
        // Rien que des modèles sans conversation.
        let url = serve_seq(vec![http(
            "200 OK",
            "connection: close\r\n",
            r#"{"data":[{"id":"e","capabilities":{"completion_chat":false}}]}"#,
        )]);
        assert_eq!(
            discover(TriageProtocol::Chat, &url, None, None),
            Err("aucun modèle de conversation annoncé".to_owned())
        );
    }

    #[test]
    fn the_sample_answer_is_capped_only_during_discovery() {
        let answer = || chat("Bonjour ! Une longue réponse…");
        let (url, rx) = serve(answer(), Duration::ZERO);
        assert_eq!(
            recognize(TriageProtocol::Chat, &url, "bavard", None),
            Ok(Capability::Text)
        );
        let sent = rx.recv().unwrap();
        let body: Value = serde_json::from_str(sent.split_once("\n\n").unwrap().1).unwrap();
        assert_eq!(body["max_tokens"], 256);
        // Le tri lui-même n'en met pas (mesures faites ainsi).
        let ep = DecisionEndpoint {
            protocol: TriageProtocol::Chat,
            ..local(&url)
        };
        let (url, rx) = serve(answer(), Duration::ZERO);
        let client = TriageClient::new(
            &DecisionEndpoint {
                base_url: url,
                ..ep
            },
            None,
        );
        assert!(client.judge("x").is_err());
        let sent = rx.recv().unwrap();
        let body: Value = serde_json::from_str(sent.split_once("\n\n").unwrap().1).unwrap();
        assert!(body.get("max_tokens").is_none());
    }

    #[test]
    fn dated_names_are_recognized() {
        assert!(dated("ministral-14b-2512") && dated("mistral-medium-2604"));
        assert!(!dated("ministral-14b-latest") && !dated("labs-leanstral-1-5-1"));
        assert!(!dated("mistral-medium-3.5") && !dated("gpt-4o"));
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
            println!(
                "{} : {:?}{} ; alias {:?}",
                m.id,
                m.capability,
                if m.refused { ", refusé" } else { "" },
                m.aliases
            );
        }
        for (id, e) in &found.errors {
            println!("{id} : {e}");
        }
        println!(
            "{} pas essayés, {} sans conversation",
            found.untested, found.without_chat
        );
        // Service sans modèle de décision (Mistral) : VOXBRIDGE_TEST_TEXT_ONLY=1.
        if std::env::var_os("VOXBRIDGE_TEST_TEXT_ONLY").is_none() {
            assert!(
                found
                    .models
                    .iter()
                    .any(|m| m.capability == Capability::Decision)
            );
        }
        assert!(!found.models.is_empty());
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
        assert!(e.starts_with("pas de réponse en 0,2 s"), "{e}");
        assert!(started.elapsed() < Duration::from_secs(1));
        // Rien n'écoute : échec immédiat.
        let gone = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", gone.local_addr().unwrap());
        drop(gone);
        assert!(TriageClient::new(&local(&url), None).judge("x").is_err());
    }
}
