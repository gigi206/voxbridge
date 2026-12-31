//! « Tester et découvrir » un service : sa liste de modèles (`GET
//! <adresse>/models`), alias regroupés et modèles sans conversation écartés
//! quand le service les décrit, puis l'essai de chacun avec la phrase
//! d'essai (décision ou texte).

use std::time::Duration;

use serde_json::Value;
use voxbridge_core::config::{Capability, DecisionEndpoint, ServiceModel, TriageProtocol};
use voxbridge_core::usages::{Sink, sink_of};

use crate::assistant::triage::{DISCOVER_MAX_TOKENS, SAMPLE, TriageClient, Unreadable, Verdict};
use crate::i18n::tr;
use crate::services::http::{Answer, Client, Failure};

/// Modèles essayés d'office par une découverte : un appel chacun, payant sur
/// une passerelle. Un service qui en annonce davantage (OpenRouter : 385) est
/// seulement listé, à un près sans clé ([`Discovery::without_key`]) ;
/// l'utilisateur choisit ceux à essayer ([`try_model`]).
pub const DISCOVER_MAX: usize = 10;

/// Délai d'un essai de la découverte : un modèle de texte répond longuement à
/// la phrase d'essai (ministral : plus de 2 s, vu le 2026-10-22), le délai du
/// tri le ferait passer pour muet.
const DISCOVER_TIMEOUT: Duration = Duration::from_secs(15);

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
        keyless: false,
    };
    let client = TriageClient::with_limits(
        &ep,
        key.map(str::to_owned),
        DISCOVER_TIMEOUT,
        Some(DISCOVER_MAX_TOKENS),
    );
    match client.verdict(SAMPLE) {
        Ok(_) => Ok(Capability::Decision),
        // Une passerelle répond en texte libre : modèle de texte.
        Err(Verdict::Answer(Unreadable::Prose)) if protocol != TriageProtocol::SystemOne => {
            Ok(Capability::Text)
        }
        Err(Verdict::Service(e)) => Err(e),
        Err(e @ Verdict::Answer(_)) => Err(Failure::Other(e.to_string())),
    }
}

/// « Essayer » un modèle : un modèle d'écoute ou de voix est reconnu à la
/// liste du service (sans appel payant), les autres par un essai.
pub fn try_model(
    protocol: TriageProtocol,
    base_url: &str,
    key: Option<&str>,
    m: &ServiceModel,
) -> ServiceModel {
    let mut unread = None;
    let listed = match protocol {
        TriageProtocol::Chat => {
            let mut all = catalog(protocol, base_url, key, None).unwrap_or_default();
            let (audio, why) = audio_catalogs(base_url, key);
            all.extend(audio);
            unread = why;
            all.into_iter()
                .find(|l| l.audio.is_some() && (l.id == m.id || m.aliases.contains(&l.id)))
        }
        _ => None,
    };
    // Liste illisible : un modèle d'écoute ou de voix ne s'essaie pas comme un
    // modèle de texte (un appel pour rien, et sa capacité perdue).
    if listed.is_none()
        && let Some(why) = unread
        && audio_model(m)
    {
        return ServiceModel {
            error: why,
            ..m.clone()
        };
    }
    match listed {
        Some(l) => ServiceModel {
            capability: l.audio.unwrap_or_default(),
            voices: l.voices,
            refused: false,
            error: String::new(),
            ..m.clone()
        },
        None => trial(protocol, base_url, key, m).0,
    }
}

/// Essaie `m` (un appel) et note ce qu'il sait faire, ou pourquoi il n'a pas
/// répondu ; vrai : l'échec ne dit rien du modèle (limite par minute, panne,
/// délai).
fn trial(
    protocol: TriageProtocol,
    base_url: &str,
    key: Option<&str>,
    m: &ServiceModel,
) -> (ServiceModel, bool) {
    let mut passing = false;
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
        Err(Failure::Rejected(e)) => m.error = e,
        Err(Failure::Other(e)) => {
            m.error = e;
            passing = true;
        }
    }
    (m, passing)
}

impl Discovery {
    /// Reprend les essais déjà faits (`known`) des modèles que cette liste n'a
    /// pas réessayés, et ce que savait faire un modèle dont l'essai vient
    /// d'échouer en passant. `same_key` faux : la clé a changé, seuls les
    /// essais réussis sont repris.
    pub fn keep_trials(&mut self, known: &[ServiceModel], same_key: bool) {
        for m in &mut self.models {
            if keep_declared(m, known) {
                continue;
            }
            // Déclaré au départ de la découverte, plus maintenant.
            if m.declared {
                *m = ServiceModel {
                    id: std::mem::take(&mut m.id),
                    aliases: std::mem::take(&mut m.aliases),
                    ..ServiceModel::default()
                };
            }
            let Some(old) = known.iter().find(|k| k.tried() && k.id == m.id) else {
                continue;
            };
            if !m.tried() && (same_key || old.error.is_empty() && !old.refused) {
                m.capability = old.capability;
                m.refused = old.refused;
                m.error.clone_from(&old.error);
            } else if same_key && self.passing.contains(&m.id) {
                m.capability = old.capability;
            }
        }
    }
}

/// Résultat d'une découverte.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Discovery {
    pub models: Vec<ServiceModel>,
    /// Modèle → pourquoi il n'a pas répondu.
    pub errors: Vec<(String, String)>,
    /// Parmi eux, ceux dont l'échec ne dit rien du modèle.
    pub passing: Vec<String>,
    /// Modèles à essayer d'une liste trop longue pour l'être d'office (plus de
    /// [`DISCOVER_MAX`]).
    pub untested: usize,
    /// Modèles que le service dit sans conversation, ni d'écoute ni de voix
    /// (plongements, OCR…), pas essayés ni gardés.
    pub without_chat: usize,
    /// Pourquoi une liste d'écoute ou de voix n'a pas été lue : des modèles
    /// peuvent manquer ([`keep_audio`]).
    pub audio_unread: Option<String>,
    /// Faite sans clé, pour un service qui sera déclaré sans.
    pub without_key: bool,
}

impl Discovery {
    /// Sans clé, le service donne sa liste (elle est souvent publique) mais
    /// refuse ses modèles.
    pub fn needs_key(&self) -> bool {
        let answered =
            |m: &ServiceModel| matches!(m.capability, Capability::Text | Capability::Decision);
        self.without_key
            && self.models.iter().any(|m| m.refused)
            && !self.models.iter().any(answered)
    }

    /// Note que la découverte est faite sans clé. D'une liste trop longue, un
    /// modèle est essayé quand même : elle ne dit pas si le service s'en passe.
    /// Pas sur cet ordinateur, où l'essai le chargerait en mémoire.
    pub fn without_key(&mut self, protocol: TriageProtocol, base_url: &str) {
        self.without_key = true;
        if self.leaves_doubt(base_url) {
            self.try_one(protocol, base_url);
        }
    }

    fn leaves_doubt(&self, base_url: &str) -> bool {
        self.untested > 0 && sink_of(base_url) != Sink::Local
    }

    fn try_one(&mut self, protocol: TriageProtocol, base_url: &str) {
        if let Some(m) = self.models.iter_mut().find(|m| !m.tried())
            && let (tried, false) = trial(protocol, base_url, None, m)
        {
            *m = tried;
        }
    }
}

/// « Tester et découvrir » : liste des modèles (passerelle), alias regroupés,
/// écoute et voix reconnues à la liste, autres modèles sans conversation
/// écartés quand le service les décrit, puis les modèles restants essayés
/// avec la phrase d'essai s'il y en a au plus [`DISCOVER_MAX`] ; un serveur
/// System One n'a pas de liste, le modèle est celui que l'utilisateur a
/// donné (`typed`). Un modèle de `known` déclaré à la main ne s'essaie pas.
pub fn discover(
    protocol: TriageProtocol,
    base_url: &str,
    key: Option<&str>,
    typed: Option<&str>,
    known: &[ServiceModel],
) -> Result<Discovery, String> {
    let typed = typed.map(str::trim).filter(|m| !m.is_empty());
    let listing = || catalog(protocol, base_url, key, None).map_err(|e| e.to_string());
    let mut audio_unread = None;
    let (mut models, without_chat) = match protocol {
        TriageProtocol::Chat => {
            let mut listed = listing()?;
            let (audio, unread) = audio_catalogs(base_url, key);
            listed.extend(audio);
            audio_unread = unread;
            group(listed)
        }
        TriageProtocol::Anthropic => group(listing()?),
        TriageProtocol::SystemOne => (Vec::new(), 0),
    };
    if let Some(m) = typed.filter(|m| !models.iter().any(|s| s.is_called(m))) {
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
            TriageProtocol::SystemOne => tr!("services_discovery.model_name_needed").into(),
            _ if without_chat > 0 => tr!("services_discovery.no_chat_model_listed").into(),
            _ => tr!("services_discovery.no_model_listed").into(),
        });
    }
    for m in &mut models {
        keep_declared(m, known);
    }
    let mut found = Discovery {
        models: Vec::new(),
        errors: Vec::new(),
        passing: Vec::new(),
        untested: 0,
        without_chat,
        audio_unread,
        without_key: false,
    };
    // L'écoute et la voix sont reconnues à la liste : seuls les autres
    // modèles s'essaient (un appel chacun).
    let to_try = models.iter().filter(|m| !m.tried()).count();
    if to_try > DISCOVER_MAX {
        found.untested = to_try;
        found.models = models;
        return Ok(found);
    }
    for m in models {
        let (m, passing) = if m.tried() {
            (m, false)
        } else {
            trial(protocol, base_url, key, &m)
        };
        if passing {
            found.passing.push(m.id.clone());
        }
        if !m.error.is_empty() {
            found.errors.push((m.id.clone(), m.error.clone()));
        }
        found.models.push(m);
    }
    Ok(found)
}

/// Modèle annoncé par `GET <adresse>/models` ; `aliases`, `chat` et `audio`
/// seulement quand le service les décrit (Mistral : `aliases`,
/// `capabilities` ; OpenRouter : [`talks`], [`audio`]).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Listed {
    id: String,
    aliases: Vec<String>,
    chat: Option<bool>,
    audio: Option<Capability>,
    /// Voix d'un modèle de voix (OpenRouter : `supported_voices`).
    voices: Vec<String>,
}

/// Écoute ou voix, d'après ce que le service annonce : `capabilities` de
/// Mistral (`audio_transcription`, `audio_speech` ; pas le temps réel, qui
/// passe par une autre route), chemins servis (`endpoints`) et
/// `architecture.output_modalities` d'OpenRouter.
fn audio(m: &Value) -> Option<Capability> {
    let flag = |name: &str| m["capabilities"][name].as_bool() == Some(true);
    let listed = |list: &Value, ok: &dyn Fn(&str) -> bool| {
        list.as_array()
            .is_some_and(|l| l.iter().filter_map(Value::as_str).any(ok))
    };
    let says = |path: &str, modality: &str| {
        listed(&m["endpoints"], &|e| e.ends_with(path))
            || listed(&m["architecture"]["output_modalities"], &|o| o == modality)
    };
    if flag("audio_transcription") || says("/audio/transcriptions", "transcription") {
        Some(Capability::Transcription)
    } else if flag("audio_speech") || says("/audio/speech", "speech") {
        Some(Capability::Speech)
    } else {
        None
    }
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
        TriageProtocol::Chat | TriageProtocol::SystemOne => "/chat/completions",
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
        audio: Option<Capability>,
        voices: Vec<String>,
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
                g.audio = g.audio.or(m.audio);
                for v in m.voices {
                    if !g.voices.contains(&v) {
                        g.voices.push(v);
                    }
                }
            }
            None => groups.push(Group {
                ids: vec![m.id],
                names,
                chat: m.chat,
                audio: m.audio,
                voices: m.voices,
            }),
        }
    }
    let skipped = |g: &Group| g.chat == Some(false) && g.audio.is_none();
    let without_chat = groups.iter().filter(|g| skipped(g)).count();
    let models = groups
        .into_iter()
        .filter(|g| !skipped(g))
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
                capability: g.audio.unwrap_or_default(),
                voices: g.voices,
                ..ServiceModel::default()
            }
        })
        .collect();
    (models, without_chat)
}

/// Modèles d'écoute et de voix que le service ne met pas dans sa liste
/// ordinaire (OpenRouter : `?output_modalities=transcription|speech`). Un
/// service qui ignore le filtre renvoie sa liste : seuls les modèles qui se
/// disent d'écoute ou de voix sont gardés. Avec eux, pourquoi une liste n'a
/// pas pu être lue (un filtre que le service rejette n'est pas un échec).
fn audio_catalogs(base_url: &str, key: Option<&str>) -> (Vec<Listed>, Option<String>) {
    let mut found = Vec::new();
    let mut unread = None;
    for modality in ["transcription", "speech"] {
        let filter = Some(("output_modalities", modality));
        match catalog(TriageProtocol::Chat, base_url, key, filter) {
            Ok(listed) => found.extend(listed.into_iter().filter(|l| l.audio.is_some())),
            Err(Failure::Rejected(_)) => {}
            Err(e) => unread = Some(e.to_string()),
        }
    }
    (found, unread)
}

/// Rend à `m` ce que l'utilisateur en a dit (`known`), sauf si le service dit
/// maintenant lui-même que c'est un modèle d'écoute ou de voix.
fn keep_declared(m: &mut ServiceModel, known: &[ServiceModel]) -> bool {
    let said = known.iter().find(|k| k.declared && k.id == m.id);
    let Some(said) = said.filter(|_| !audio_model(m)) else {
        return false;
    };
    let aliases = std::mem::take(&mut m.aliases);
    *m = ServiceModel {
        aliases,
        ..said.clone()
    };
    true
}

fn audio_model(m: &ServiceModel) -> bool {
    matches!(m.capability, Capability::Transcription | Capability::Speech)
}

/// Remet dans `found` les modèles d'écoute et de voix de `known` qu'une liste
/// illisible n'a pas rendus.
pub fn keep_audio(found: &mut Vec<ServiceModel>, known: &[ServiceModel]) {
    let lost: Vec<ServiceModel> = known
        .iter()
        .filter(|k| audio_model(k))
        .filter(|k| {
            !found
                .iter()
                .any(|f| f.id == k.id || f.aliases.contains(&k.id) || k.aliases.contains(&f.id))
        })
        .cloned()
        .collect();
    found.extend(lost);
}

/// `GET <adresse>/models`, avec un filtre éventuel.
fn catalog(
    protocol: TriageProtocol,
    base_url: &str,
    key: Option<&str>,
    filter: Option<(&str, &str)>,
) -> Result<Vec<Listed>, Failure> {
    let mut url = format!("{}/models", base_url.trim().trim_end_matches('/'));
    if protocol == TriageProtocol::Anthropic {
        // Liste par pages de 20 sinon.
        url.push_str("?limit=1000");
    } else if let Some((name, value)) = filter {
        url.push_str(&format!("?{name}={value}"));
    }
    let body = Client::new(protocol, key.map(str::to_owned), DISCOVER_TIMEOUT)
        .get(&url)
        .and_then(Answer::json)?;
    let models = body["data"]
        .as_array()
        .ok_or_else(|| Failure::Other(tr!("services_discovery.no_model_list").to_owned()))?;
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
                audio: audio(m),
                voices: m["supported_voices"]
                    .as_array()
                    .map(|v| {
                        v.iter()
                            .filter_map(|n| n.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default(),
            })
        })
        .collect())
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::http::testing::{self, http};
    use serde_json::json;
    use std::sync::mpsc;
    use std::time::Duration;
    use voxbridge_gemini::assist::needs_payment;

    fn local(url: &str) -> DecisionEndpoint {
        voxbridge_core::config::TriageConfig {
            base_url: url.into(),
            ..voxbridge_core::config::TriageConfig::local()
        }
        .endpoint(&[])
        .unwrap()
    }

    /// Faux service de plusieurs réponses, une par connexion, dans l'ordre ;
    /// sans modèle d'écoute ni de voix (listes filtrées : 404).
    fn serve_seq(responses: Vec<Vec<u8>>) -> String {
        testing::serve_routes(responses, vec![("output_modalities", not_found())]).0
    }

    /// Liste filtrée en panne : signalé, et les modèles d'écoute et de voix
    /// connus restent ; un filtre que le service rejette n'est pas une panne.
    #[test]
    fn an_unread_audio_list_keeps_the_known_models() {
        let listing = || {
            http(
                "200 OK",
                "",
                r#"{"data":[{"id":"ecoute","architecture":{"output_modalities":["transcription"]}}]}"#,
            )
        };
        let list_only = |filtered: Vec<u8>| {
            let url =
                testing::serve_routes(vec![listing()], vec![("output_modalities", filtered)]).0;
            discover(TriageProtocol::Chat, &url, None, None, &[]).unwrap()
        };
        assert_eq!(list_only(not_found()).audio_unread, None);
        let busy = list_only(http("429 Too Many Requests", "", r#"{"error":"occupé"}"#));
        assert!(busy.audio_unread.is_some_and(|why| why.contains("429")));
        let known = |id: &str, capability| ServiceModel {
            id: id.into(),
            capability,
            ..ServiceModel::default()
        };
        let mut found = busy.models;
        keep_audio(
            &mut found,
            &[
                known("ecoute", Capability::Transcription),
                known("voix", Capability::Speech),
                known("retiré", Capability::Text),
            ],
        );
        let ids: Vec<_> = found.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["ecoute", "voix"]);
    }

    fn not_found() -> Vec<u8> {
        http("404 Not Found", "", r#"{"error":"not found"}"#)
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

    fn chat(content: &str) -> Vec<u8> {
        let body = json!({"choices": [{"message": {"content": content}}]}).to_string();
        http("200 OK", "", body)
    }

    #[test]
    fn listening_and_voice_models_are_known_from_the_lists_alone() {
        // Mistral : capacités dans la liste ordinaire (le temps réel, non).
        let mistral = json!({"data": [
            {"id": "voxtral-mini-transcribe-3-0",
             "capabilities": {"completion_chat": false, "audio_transcription": true}},
            {"id": "voxtral-mini-transcribe-realtime-3",
             "capabilities": {"completion_chat": false, "audio_transcription_realtime": true}},
            {"id": "voxtral-mini-tts-3-0",
             "capabilities": {"completion_chat": false, "audio_speech": true}},
        ]})
        .to_string();
        let url = serve_seq(vec![http("200 OK", "", &mistral)]);
        let found = discover(TriageProtocol::Chat, &url, None, None, &[]).unwrap();
        let kinds: Vec<(&str, Capability)> = found
            .models
            .iter()
            .map(|m| (m.id.as_str(), m.capability))
            .collect();
        assert_eq!(
            kinds,
            [
                ("voxtral-mini-transcribe-3-0", Capability::Transcription),
                ("voxtral-mini-tts-3-0", Capability::Speech),
            ]
        );
        assert_eq!((found.without_chat, found.untested), (1, 0));
        // OpenRouter : listes filtrées à part, voix comprises ; un service qui
        // ignore le filtre (liste ordinaire renvoyée) n'ajoute rien.
        let listed = json!({"data": [{"id": "texte", "endpoints": ["/api/v1/chat/completions"]}]});
        let stt = json!({"data": [{"id": "cohere/transcribe-2",
            "endpoints": ["/api/v1/audio/transcriptions"],
            "architecture": {"output_modalities": ["transcription"]}}]});
        let tts = json!({"data": [{"id": "hexgrad/kokoro-82m",
            "architecture": {"output_modalities": ["speech"]},
            "supported_voices": ["ff_siwis", "af_bella"]}]});
        let (url, rx) = testing::serve_routes(
            vec![http("200 OK", "", listed.to_string()), chat("Bonjour !")],
            vec![
                (
                    "output_modalities=transcription",
                    http("200 OK", "", stt.to_string()),
                ),
                (
                    "output_modalities=speech",
                    http("200 OK", "", tts.to_string()),
                ),
            ],
        );
        let found = discover(TriageProtocol::Chat, &url, Some("sk-essai"), None, &[]).unwrap();
        let summary: Vec<(&str, Capability, usize)> = found
            .models
            .iter()
            .map(|m| (m.id.as_str(), m.capability, m.voices.len()))
            .collect();
        assert_eq!(
            summary,
            [
                ("texte", Capability::Text, 0),
                ("cohere/transcribe-2", Capability::Transcription, 0),
                ("hexgrad/kokoro-82m", Capability::Speech, 2),
            ]
        );
        // Deux requêtes de la suite : la liste, puis l'essai du seul modèle
        // de texte (l'écoute et la voix ne s'essaient pas).
        assert!(rx.recv().unwrap().head.starts_with("GET /v1/models "));
        assert!(
            rx.recv()
                .unwrap()
                .head
                .starts_with("POST /v1/chat/completions ")
        );
        let (url, _rx) = testing::serve_routes(
            vec![http("200 OK", "", listed.to_string()), chat("Bonjour !")],
            vec![("output_modalities", http("200 OK", "", listed.to_string()))],
        );
        let found = discover(TriageProtocol::Chat, &url, None, None, &[]).unwrap();
        assert_eq!(found.models.len(), 1);
    }

    #[test]
    fn discovery_tells_decision_models_from_chat_models() {
        let list = r#"{"data":[{"id":"decision"},{"id":"bavard"}]}"#;
        let url = serve_seq(vec![
            http("200 OK", "connection: close\r\n", list),
            chat(r#"{"answers":{"monde_en":{"noul":0.9}}}"#),
            chat("Bonjour ! La tour Eiffel mesure en réalité 330 mètres."),
        ]);
        let found = discover(TriageProtocol::Chat, &url, Some("sk-essai"), None, &[]).unwrap();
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
            discover(TriageProtocol::SystemOne, &url, None, Some("  "), &[]),
            Err("nom du modèle à indiquer".to_owned())
        );
        let url = serve_seq(vec![http(
            "200 OK",
            "connection: close\r\n",
            r#"{"answers":{"monde_en":{"noul":0.4}}}"#,
        )]);
        crate::llama::port::trust(&url);
        let one = discover(TriageProtocol::SystemOne, &url, None, Some("d3-mini"), &[]).unwrap();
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
        let mut found = discover(TriageProtocol::Chat, &url, None, None, &[]).unwrap();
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
        found.keep_trials(&known, false);
        assert_eq!(found.models[1], known[0]);
        assert!(!found.models[2].refused);
        found.keep_trials(&known, true);
        assert_eq!(found.models[2], known[1]);
    }

    /// Une liste publique ne dit pas que le service se passe de clé ; un
    /// modèle qui répond, si.
    #[test]
    fn a_public_list_does_not_mean_a_service_without_key() {
        let models: Vec<ServiceModel> = (0..12)
            .map(|i| ServiceModel {
                id: format!("m{i}"),
                ..ServiceModel::default()
            })
            .collect();
        let listed = Discovery {
            untested: models.len(),
            models,
            ..Discovery::default()
        };
        let needs_key = |status: &str, body: &str| {
            let (url, _asked) = testing::serve(vec![http(status, "", body)]);
            let mut d = Discovery {
                without_key: true,
                ..listed.clone()
            };
            d.try_one(TriageProtocol::Chat, &url);
            d.needs_key()
        };
        assert!(needs_key("401 Unauthorized", "{}"));
        let said = json!({"choices": [{"message": {"content": "Bonjour."}}]}).to_string();
        assert!(!needs_key("200 OK", &said));
        // Une panne ne dit rien de la clé.
        assert!(!needs_key("503 Service Unavailable", "{}"));
        assert!(listed.leaves_doubt("https://h.example/v1"));
        assert!(!Discovery::default().leaves_doubt("https://h.example/v1"));
        // Sur cet ordinateur, rien ne se charge sans être demandé.
        let (url, asked) = testing::serve(vec![http("401 Unauthorized", "", "{}")]);
        let mut here = listed.clone();
        here.without_key(TriageProtocol::Chat, &url);
        assert_eq!(here.models, listed.models);
        assert!(asked.try_recv().is_err());
    }

    /// Un modèle qui marchait garde son emploi quand la relecture tombe sur
    /// une limite passagère, pas quand le service ne le connaît plus.
    #[test]
    fn a_passing_failure_keeps_what_a_model_could_do() {
        let list = r#"{"data":[{"id":"m"}]}"#;
        let known = [ServiceModel {
            id: "m".into(),
            capability: Capability::Text,
            ..ServiceModel::default()
        }];
        let reread = |status: &str| {
            let close = "connection: close\r\n";
            let url = serve_seq(vec![
                http("200 OK", close, list),
                http(status, close, r#"{"error":{"message":"non"}}"#),
            ]);
            let mut found = discover(TriageProtocol::Chat, &url, None, None, &[]).unwrap();
            found.keep_trials(&known, true);
            found.models.remove(0)
        };
        let busy = reread("429 Too Many Requests");
        assert_eq!(busy.capability, Capability::Text);
        assert!(!busy.error.is_empty(), "l'échec reste dit");
        assert_eq!(
            reread("503 Service Unavailable").capability,
            Capability::Text
        );
        assert_eq!(reread("404 Not Found").capability, Capability::Unknown);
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
        let listed = catalog(TriageProtocol::Anthropic, &url, Some("sk-essai"), None);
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
        let found = discover(TriageProtocol::Chat, &url, Some("sk-essai"), None, &[]).unwrap();
        // Deux modèles essayés (deux appels) : le nom daté est gardé.
        assert_eq!(
            found.models,
            [
                ServiceModel {
                    id: "codestral-2508".into(),
                    capability: Capability::Text,
                    aliases: vec!["codestral-latest".into(), "mistral-code-latest".into()],
                    ..ServiceModel::default()
                },
                ServiceModel {
                    id: "mistral-medium-2604".into(),
                    capability: Capability::Unknown,
                    aliases: vec!["mistral-medium-latest".into(), "mistral-medium".into()],
                    refused: true,
                    error: "refusé pour cette clé (0 requête par minute permise)".into(),
                    ..ServiceModel::default()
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
        let labs = discover(TriageProtocol::Chat, &url, None, None, &[]).unwrap();
        assert!(labs.models[0].refused);
        assert_eq!(
            labs.errors[0].1,
            "refusé pour cette clé\u{a0}: Model labs-1 is a Labs model."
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
        let unpaid = discover(TriageProtocol::Chat, &url, None, None, &[]).unwrap();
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
        let busy = discover(TriageProtocol::Chat, &url, None, None, &[]).unwrap();
        assert!(!busy.models[0].refused);
        assert_eq!(busy.errors[0].1, "HTTP 429 : Rate limit exceeded");
        // Rien que des modèles sans conversation.
        let url = serve_seq(vec![http(
            "200 OK",
            "connection: close\r\n",
            r#"{"data":[{"id":"e","capabilities":{"completion_chat":false}}]}"#,
        )]);
        assert_eq!(
            discover(TriageProtocol::Chat, &url, None, None, &[]),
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
        // OpenAI : ses modèles qui réfléchissent veulent un autre nom.
        let no = r#"{"error":{"message":"Use 'max_completion_tokens' instead of 'max_tokens'."}}"#;
        let (url, asked) = testing::serve(vec![http("400 Bad Request", "", no), answer()]);
        assert_eq!(
            recognize(TriageProtocol::Chat, &url, "penseur", None),
            Ok(Capability::Text)
        );
        asked.recv().unwrap();
        let second: Value = serde_json::from_str(&asked.recv().unwrap().body_text()).unwrap();
        assert_eq!(second["max_completion_tokens"], 256);
        assert!(second.get("max_tokens").is_none());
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
        let found = discover(TriageProtocol::Chat, &url, key.as_deref(), None, &[]).unwrap();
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
    fn models_are_listed_without_following_redirects() {
        let (url, rx) = serve(
            http(
                "200 OK",
                "",
                r#"{"object":"list","data":[{"id":"d3-mini","object":"model"}]}"#,
            ),
            Duration::ZERO,
        );
        let listed = catalog(TriageProtocol::Chat, &url, Some("sk-essai"), None).unwrap();
        let ids: Vec<&str> = listed.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["d3-mini"]);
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
        let refused = catalog(TriageProtocol::Chat, &url, None, None).map(|_| ());
        let why = refused.unwrap_err().to_string();
        assert!(why.contains("redirection refusée"), "{why}");
    }

    /// Un serveur qui ne donne que des noms : ce que l'utilisateur a dit d'un
    /// modèle reste, et ce modèle n'est pas essayé comme un modèle de texte.
    #[test]
    fn a_model_declared_by_hand_is_neither_tried_nor_forgotten() {
        let listing = http("200 OK", "", r#"{"data":[{"id":"whisper"}]}"#);
        let routes = vec![("output_modalities", not_found())];
        let (url, received) = testing::serve_routes(vec![listing.clone(), listing], routes);
        let whisper = ServiceModel {
            id: "whisper".into(),
            capability: Capability::Transcription,
            declared: true,
            ..ServiceModel::default()
        };
        let known = [whisper.clone()];
        let mut found = discover(TriageProtocol::Chat, &url, None, None, &known).unwrap();
        assert_eq!(found.models, known);
        assert!(received.try_iter().all(|r| r.head.starts_with("GET ")));
        // Déclaré pendant une découverte qui l'essayait.
        found.models[0] = ServiceModel {
            declared: false,
            capability: Capability::Unknown,
            error: "HTTP 404".into(),
            ..whisper
        };
        found.keep_trials(&known, true);
        assert_eq!(found.models, known);
        // Retiré pendant qu'elle courait.
        let mut late = discover(TriageProtocol::Chat, &url, None, None, &known).unwrap();
        let forgotten = ServiceModel {
            id: "whisper".into(),
            ..ServiceModel::default()
        };
        late.keep_trials(std::slice::from_ref(&forgotten), true);
        assert_eq!(late.models, [forgotten]);
        // Annoncé depuis par le service : c'est lui qui le sait.
        found.models[0].capability = Capability::Speech;
        found.models[0].declared = false;
        found.keep_trials(&known, true);
        assert_eq!(found.models[0].capability, Capability::Speech);
    }
}
