//! Les services déclarés : ce que sait faire chaque modèle, sa clé, et
//! l'adresse où joindre celui qu'on a choisi.

use serde::{Deserialize, Serialize};

use super::TriageProtocol;

/// Ce que sait faire un modèle d'un service : décision et texte reconnus
/// par un essai (« Tester et découvrir »), écoute et voix annoncées par la
/// liste du service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Capability {
    /// Répond au format System One (une probabilité) : tri.
    Decision,
    /// Répond en texte libre : modèle de texte de l'assistant (fiches,
    /// « à dire »).
    Text,
    /// Parole → texte (`/audio/transcriptions`).
    Transcription,
    /// Texte → parole (`/audio/speech`).
    Speech,
    /// Pas essayé, réponse inattendue, ou genre qu'une version plus récente
    /// a écrit.
    #[default]
    #[serde(other)]
    Unknown,
}

impl Capability {
    /// Genre de modèle qui sert ce rôle chez un service.
    pub fn for_role(role: crate::catalog::Role) -> Option<Self> {
        use crate::catalog::Role;
        match role {
            Role::Triage => Some(Self::Decision),
            Role::Text | Role::Translate => Some(Self::Text),
            Role::Listen => Some(Self::Transcription),
            Role::Voice => Some(Self::Speech),
            Role::ListenTranslate | Role::Interpret | Role::Speakers => None,
        }
    }

    /// Un modèle de ce genre sert-il là où `wanted` est demandé ? `None` :
    /// on ne sait pas (pas essayé, ou décision et texte, que l'essai ne
    /// sépare pas toujours) ; non quand l'un des deux est l'écoute ou la voix,
    /// que la liste du service dit sûrement.
    pub fn serves(self, wanted: Self) -> Option<bool> {
        let audio = |c: Self| matches!(c, Self::Transcription | Self::Speech);
        if self == wanted {
            Some(true)
        } else if self != Self::Unknown && (audio(self) || audio(wanted)) {
            Some(false)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ServiceModel {
    pub id: String,
    pub capability: Capability,
    /// Autres noms du même modèle dans la liste du service (Mistral les
    /// donne).
    pub aliases: Vec<String>,
    /// Le service refuse ce modèle avec cette clé (limite annoncée : 0
    /// requête par minute). Champ à part, pas une variante de
    /// [`Capability`] : un binaire plus ancien relit la configuration.
    pub refused: bool,
    /// Pourquoi il n'a pas répondu au dernier essai ; vide : il a répondu,
    /// ou n'a pas été essayé.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error: String,
    /// Voix d'un modèle de voix, quand le service les liste (OpenRouter :
    /// `supported_voices`) ; vide : à donner à la main.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub voices: Vec<String>,
}

impl ServiceModel {
    /// Vrai si `name` le désigne : son identifiant ou l'un de ses autres noms.
    pub fn is_called(&self, name: &str) -> bool {
        self.id == name || self.aliases.iter().any(|a| a == name)
    }

    /// Essayé : il a répondu, ou dit pourquoi non.
    pub fn tried(&self) -> bool {
        self.refused || self.capability != Capability::Unknown || !self.error.is_empty()
    }

    /// [`Self::error`] sans le détail donné par le service : coupé au premier
    /// deux-points, écrit à la française, à l'anglaise ou à la chinoise (le
    /// message suit la langue de l'interface au moment de l'essai).
    pub fn short_error(&self) -> &str {
        let cut = [" : ", ": ", "："]
            .iter()
            .filter_map(|sep| self.error.find(sep))
            .min();
        cut.map_or(self.error.as_str(), |at| &self.error[..at])
    }
}

/// Service ajouté par l'utilisateur, en ligne ou sur cet ordinateur (Gemini
/// a sa propre section) : rien n'est pré-rempli. Sa clé est dans le
/// trousseau, sous son identifiant.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(from = "ServiceFile", into = "ServiceFile")]
pub struct ServiceConfig {
    /// Donné à la création, jamais tiré du nom (un renommage garde la clé).
    pub id: String,
    pub name: String,
    pub protocol: TriageProtocol,
    /// Adresse versionnée, sans le chemin final.
    pub base_url: String,
    /// Modèles trouvés au dernier essai.
    pub models: Vec<ServiceModel>,
    /// Déclaré sans clé (serveur qui n'en demande pas, sur cet ordinateur ou
    /// sur le réseau) : il sert sans, et aucune clé ne lui est cherchée.
    pub keyless: bool,
}

/// Service désigné par son identifiant ou par son nom : le nom exact d'abord,
/// sinon sans tenir compte de la casse.
pub fn find_service<'a>(services: &'a [ServiceConfig], wanted: &str) -> Option<&'a ServiceConfig> {
    let lower = wanted.to_lowercase();
    services
        .iter()
        .find(|s| s.id == wanted || s.name == wanted)
        .or_else(|| services.iter().find(|s| s.name.to_lowercase() == lower))
}

/// Nom d'un modèle d'un service, partout où il s'affiche : « modèle ·
/// service », comme le nom d'un modèle Gemini vient en premier.
fn model_label(model: &str, service: &str) -> String {
    format!("{} · {service}", shown_model(model))
}

/// Un modèle à l'écran : son identifiant, sauf un chemin de fichier (llama.cpp
/// nomme son modèle par le chemin donné à `-m`) réduit au nom du fichier.
/// L'identifiant entier reste celui qui est envoyé.
pub fn shown_model(id: &str) -> &str {
    if id.starts_with('/') {
        id.rsplit('/').next().unwrap_or(id)
    } else {
        id
    }
}

impl ServiceConfig {
    /// Son modèle désigné par `name` ([`ServiceModel::is_called`]).
    pub fn model(&self, name: &str) -> Option<&ServiceModel> {
        self.models.iter().find(|m| m.is_called(name))
    }

    /// Nom de l'un de ses modèles ([`model_label`]).
    pub fn label(&self, model: &str) -> String {
        model_label(model, &self.name)
    }

    /// Sans sa clé, il ne sert pas : déclaré avec une clé, et pas serveur
    /// System One (dont la clé est facultative).
    pub fn needs_key(&self) -> bool {
        !self.keyless && self.protocol != TriageProtocol::SystemOne
    }
}

/// Clé à envoyer au service `id`, lue par `lookup` (le trousseau) : vide
/// pour un service déclaré sans clé (rien n'est lu, la demande part sans) ;
/// `None` : sa clé manque.
pub fn service_credential(
    id: &str,
    keyless: bool,
    lookup: impl FnOnce(&str) -> Option<String>,
) -> Option<String> {
    if keyless {
        Some(String::new())
    } else {
        lookup(id)
    }
}

/// [`ServiceConfig`] dans le fichier : un service compatible Anthropic y est
/// `protocol = "chat"` et `anthropic = true`, champ qu'un binaire plus ancien
/// ignore.
#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct ServiceFile {
    id: String,
    name: String,
    protocol: TriageProtocol,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    anthropic: bool,
    base_url: String,
    models: Vec<ServiceModel>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    keyless: bool,
}

impl From<ServiceFile> for ServiceConfig {
    fn from(f: ServiceFile) -> Self {
        Self {
            id: f.id,
            name: f.name,
            protocol: if f.anthropic {
                TriageProtocol::Anthropic
            } else {
                f.protocol
            },
            base_url: f.base_url,
            models: f.models,
            keyless: f.keyless,
        }
    }
}

impl From<ServiceConfig> for ServiceFile {
    fn from(s: ServiceConfig) -> Self {
        let anthropic = s.protocol == TriageProtocol::Anthropic;
        Self {
            id: s.id,
            name: s.name,
            protocol: if anthropic {
                TriageProtocol::Chat
            } else {
                s.protocol
            },
            anthropic,
            base_url: s.base_url,
            models: s.models,
            keyless: s.keyless,
        }
    }
}

/// Serveur de décision prêt à interroger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionEndpoint {
    pub protocol: TriageProtocol,
    pub base_url: String,
    pub model: String,
    pub threshold: u8,
    /// Service dont la clé sert (aucun : adresse donnée directement).
    pub service: Option<String>,
    /// Son service est déclaré sans clé ([`ServiceConfig::keyless`]).
    pub keyless: bool,
}

impl DecisionEndpoint {
    /// Une réplique jugée `probability` est gardée.
    pub fn keeps(&self, probability: f64) -> bool {
        probability >= f64::from(self.threshold) / 100.0
    }

    /// Même modèle au même endroit, quel que soit le seuil.
    pub fn same_server(&self, other: &Self) -> bool {
        let of = |ep: &Self| Self {
            threshold: 0,
            ..ep.clone()
        };
        of(self) == of(other)
    }
}

/// Pourquoi le serveur choisi (décision ou texte) ne peut pas servir.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EndpointError {
    /// Adresse ou modèle manquant.
    Incomplete,
    /// Le service choisi n'est plus déclaré (son identifiant).
    ServiceGone(String),
    /// Modèle de texte d'un service System One (son nom) : il ne répond
    /// qu'au format de décision.
    NotText(String),
}

impl std::fmt::Display for EndpointError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EndpointError::Incomplete => {
                f.write_str(crate::i18n::tr!("core_config.address_or_model_missing"))
            }
            EndpointError::ServiceGone(_) => {
                f.write_str(crate::i18n::tr!("common.service_removed"))
            }
            EndpointError::NotText(name) => {
                f.write_str(&crate::i18n::tr!("core_config.is_a_system_one_server_with"))
            }
        }
    }
}

/// Service compatible OpenAI ou Anthropic qui sert un modèle de texte.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextService {
    pub id: String,
    pub name: String,
    /// `Chat` ou `Anthropic`.
    pub protocol: TriageProtocol,
    /// Adresse versionnée, sans le chemin final.
    pub base_url: String,
    /// Déclaré sans clé ([`ServiceConfig::keyless`]).
    pub keyless: bool,
}

impl TextService {
    /// Nom de l'un de ses modèles ([`model_label`]).
    pub fn label(&self, model: &str) -> String {
        model_label(model, &self.name)
    }
}

/// Modèle de texte de l'assistant prêt à interroger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextEndpoint {
    pub model: String,
    /// Aucun : Gemini.
    pub service: Option<TextService>,
}

impl TextEndpoint {
    /// Nom affiché : le modèle, et son service s'il n'est pas Gemini.
    pub fn label(&self) -> String {
        match &self.service {
            Some(s) => s.label(&self.model),
            None => self.model.clone(),
        }
    }
}

/// Modèle de texte `model` de `service` (aucun : Gemini).
pub fn text_endpoint(
    model: &str,
    service: Option<&String>,
    services: &[ServiceConfig],
) -> Result<TextEndpoint, EndpointError> {
    let model = model.trim();
    if model.is_empty() {
        return Err(EndpointError::Incomplete);
    }
    let service = match service {
        None => None,
        Some(id) => {
            let s = services
                .iter()
                .find(|s| &s.id == id)
                .ok_or_else(|| EndpointError::ServiceGone(id.clone()))?;
            if s.protocol == TriageProtocol::SystemOne {
                return Err(EndpointError::NotText(s.name.clone()));
            }
            Some(TextService {
                id: s.id.clone(),
                name: s.name.clone(),
                protocol: s.protocol,
                base_url: s.base_url.trim().to_owned(),
                keyless: s.keyless,
            })
        }
    };
    Ok(TextEndpoint {
        model: model.to_owned(),
        service,
    })
}

/// Serveur d'un modèle de décision : celui de son service, sinon `base_url`.
pub(super) fn resolve(
    service: Option<&String>,
    protocol: TriageProtocol,
    base_url: &str,
    model: &str,
    threshold: u8,
    services: &[ServiceConfig],
) -> Result<DecisionEndpoint, EndpointError> {
    let model = model.trim();
    let (protocol, base_url, keyless) = match service {
        Some(id) => {
            let s = services
                .iter()
                .find(|s| &s.id == id)
                .ok_or_else(|| EndpointError::ServiceGone(id.clone()))?;
            (s.protocol, s.base_url.trim(), s.keyless)
        }
        None => (protocol, base_url.trim(), false),
    };
    if model.is_empty() || base_url.is_empty() {
        return Err(EndpointError::Incomplete);
    }
    Ok(DecisionEndpoint {
        protocol,
        base_url: base_url.to_owned(),
        model: model.to_owned(),
        threshold,
        service: service.cloned(),
        keyless,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_service_is_found_by_id_or_by_name_whatever_its_case() {
        let service = |id: &str, name: &str| ServiceConfig {
            id: id.into(),
            name: name.into(),
            ..ServiceConfig::default()
        };
        let services = [
            service("a1", "mistral"),
            service("b2", "Mistral"),
            service("c3", "Étoile"),
        ];
        let found = |wanted| find_service(&services, wanted).map(|s| s.id.as_str());
        // Le nom exact d'abord.
        assert_eq!(found("Mistral"), Some("b2"));
        assert_eq!(found("MISTRAL"), Some("a1"));
        assert_eq!(found("c3"), Some("c3"));
        assert_eq!(found("étoile"), Some("c3"));
        assert_eq!(found("absent"), None);
    }

    #[test]
    fn a_model_named_by_its_file_shows_the_file_name() {
        let path = "/home/u/.cache/models/Hy-MT3-1.8B-Q4_K_M.gguf";
        assert_eq!(shown_model(path), "Hy-MT3-1.8B-Q4_K_M.gguf");
        assert_eq!(
            shown_model("mistralai/mistral-small"),
            "mistralai/mistral-small"
        );
        assert_eq!(
            model_label(path, "Llama maison"),
            "Hy-MT3-1.8B-Q4_K_M.gguf · Llama maison"
        );
    }

    #[test]
    fn an_anthropic_service_stays_readable_by_older_versions() {
        let s = ServiceConfig {
            id: "a1".into(),
            name: "Claude".into(),
            protocol: TriageProtocol::Anthropic,
            base_url: "https://exemple.test/v1".into(),
            models: Vec::new(),
            keyless: false,
        };
        let text = toml::to_string(&s).unwrap();
        assert!(text.contains("protocol = \"chat\"") && text.contains("anthropic = true"));
        assert_eq!(toml::from_str::<ServiceConfig>(&text).unwrap(), s);
        let ep = text_endpoint("m", Some(&s.id), std::slice::from_ref(&s)).unwrap();
        assert_eq!(ep.service.unwrap().protocol, TriageProtocol::Anthropic);
        let chat = ServiceConfig {
            protocol: TriageProtocol::Chat,
            ..s
        };
        assert!(!toml::to_string(&chat).unwrap().contains("anthropic"));
    }

    #[test]
    fn a_short_error_stops_at_the_first_colon_in_each_language() {
        let short = |error: &str| {
            ServiceModel {
                error: error.into(),
                ..Default::default()
            }
            .short_error()
            .to_owned()
        };
        assert_eq!(
            short("refusé pour cette clé : quota"),
            "refusé pour cette clé"
        );
        assert_eq!(short("refused for this key: quota"), "refused for this key");
        assert_eq!(short("此密钥被拒绝：quota"), "此密钥被拒绝");
        assert_eq!(short("HTTP 500 : input too large"), "HTTP 500");
        assert_eq!(short("pas de réponse en 0,2 s"), "pas de réponse en 0,2 s");
        assert_eq!(short(""), "");
    }
}
