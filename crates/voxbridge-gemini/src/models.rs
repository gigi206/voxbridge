//! Modèles Gemini que la clé peut utiliser : liste lue chez Google
//! (`GET {API}/models`), rangée par usage, avec un cache local pour démarrer
//! hors ligne. Rien n'est choisi en dur : la configuration garde le choix de
//! l'utilisateur ; les défauts de `voxbridge_core::config` servent au premier
//! lancement.
//!
//! Relevé du 2026-10-16 (63 modèles) : `bidiGenerateContent` regroupe aussi
//! des assistants vocaux (`gemini-3.8-live`, `*-native-audio-*`, robotique)
//! qui ne traduisent ni ne transcrivent ; c'est le nom qui range un modèle.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use voxbridge_core::config::{
    DEFAULT_TEXT_MODEL, DEFAULT_TRANSCRIBE_MODEL, DEFAULT_TRANSLATE_MODEL, DEFAULT_TTS_MODELS,
};

use crate::session::redact;

pub(crate) const MODELS_ENDPOINT: &str = concat!(rest_base!(), "/models");

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelInfo {
    /// Identifiant sans le préfixe `models/` (`gemini-3.5-transcribe-live`).
    pub id: String,
    /// Nom affiché par Google (« Gemini 3.5 Flash Lite »).
    pub display_name: String,
    /// Méthodes acceptées (`generateContent`, `bidiGenerateContent`…).
    pub methods: Vec<String>,
}

/// Usage d'un modèle dans voxbridge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    /// Traduction vocale en direct.
    Translate,
    /// Transcription en direct.
    Transcribe,
    /// Lecture à voix haute.
    Speech,
    /// Texte (correction de la dictée).
    Text,
}

impl Family {
    /// Modèle essayé et retenu pour cet usage.
    pub fn default_model(self) -> &'static str {
        self.recommended()[0]
    }

    /// Modèles essayés et retenus (la voix en a deux : le second prend le
    /// relais quand le quota du jour du premier est épuisé).
    pub fn recommended(self) -> &'static [&'static str] {
        match self {
            Family::Translate => &[DEFAULT_TRANSLATE_MODEL],
            Family::Transcribe => &[DEFAULT_TRANSCRIBE_MODEL],
            Family::Speech => &DEFAULT_TTS_MODELS,
            Family::Text => &[DEFAULT_TEXT_MODEL],
        }
    }
}

/// Mots qui écartent un modèle de la famille Texte (images, voix, agents…).
const NOT_TEXT: &[&str] = &[
    "tts",
    "image",
    "embedding",
    "transcribe",
    "robotics",
    "computer",
    "lyria",
    "veo",
    "banana",
    "aqa",
    "native-audio",
];

impl ModelInfo {
    fn accepts(&self, method: &str) -> bool {
        self.methods.iter().any(|m| m == method)
    }

    /// Usage du modèle, s'il en a un dans voxbridge.
    pub fn family(&self) -> Option<Family> {
        let id = self.id.as_str();
        if self.accepts("bidiGenerateContent") {
            if id.contains("translate") {
                return Some(Family::Translate);
            }
            if id.contains("transcribe") {
                return Some(Family::Transcribe);
            }
        }
        if !self.accepts("generateContent") {
            return None;
        }
        if id.contains("-tts") {
            return Some(Family::Speech);
        }
        let text_like = id.starts_with("gemini-") || id.starts_with("gemma-");
        (text_like && !NOT_TEXT.iter().any(|w| id.contains(w))).then_some(Family::Text)
    }

    pub fn is_preview(&self) -> bool {
        self.id.contains("preview") || self.id.contains("-exp")
    }
}

/// Version « majeure.mineure » lue dans l'identifiant :
/// `gemini-3.8-flash` → (3, 8), `gemma-4-31b-it` → (4, 0).
pub fn version(id: &str) -> Option<(u32, u32)> {
    id.split('-').find_map(|part| {
        let (major, minor) = part.split_once('.').unwrap_or((part, "0"));
        Some((major.parse().ok()?, minor.parse().ok()?))
    })
}

/// Modèles d'un usage, du plus récent au plus ancien : Gemini avant Gemma,
/// version décroissante, versions définitives avant les préversions.
pub fn of_family(models: &[ModelInfo], family: Family) -> Vec<&ModelInfo> {
    let mut found: Vec<&ModelInfo> = models
        .iter()
        .filter(|m| m.family() == Some(family))
        .collect();
    found.sort_by_key(|m| {
        (
            !m.id.starts_with("gemini-"),
            std::cmp::Reverse(version(&m.id).unwrap_or((0, 0))),
            m.is_preview(),
            m.id.clone(),
        )
    });
    found
}

/// Nom lisible d'un identifiant, pour les messages :
/// `gemini-3.8-flash-lite-tts` → « Gemini 3.8 Flash Lite TTS ».
pub fn label(id: &str) -> String {
    id.split('-')
        .map(|word| match word {
            "tts" => "TTS".to_owned(),
            "it" => "IT".to_owned(),
            word => {
                let mut chars = word.chars();
                match chars.next() {
                    Some(first) if first.is_alphabetic() => {
                        first.to_uppercase().chain(chars).collect()
                    }
                    _ => word.to_owned(),
                }
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawModel {
    name: String,
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    supported_generation_methods: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    #[serde(default)]
    models: Vec<RawModel>,
    next_page_token: Option<String>,
}

/// Une page de la liste : modèles et jeton de la page suivante.
fn parse_page(body: &str) -> Result<(Vec<ModelInfo>, Option<String>), String> {
    let page: Page =
        serde_json::from_str(body).map_err(|e| format!("liste des modèles illisible : {e}"))?;
    let models = page
        .models
        .into_iter()
        .map(|m| ModelInfo {
            id: m.name.strip_prefix("models/").unwrap_or(&m.name).to_owned(),
            display_name: m.display_name,
            methods: m.supported_generation_methods,
        })
        .collect();
    Ok((models, page.next_page_token.filter(|t| !t.is_empty())))
}

/// Message d'erreur de Google (`error.message`), sinon le début du corps.
fn error_message(body: &str) -> String {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v["error"]["message"].as_str().map(str::to_owned))
        .unwrap_or_else(|| body.chars().take(300).collect())
}

/// Tous les modèles que `api_key` peut utiliser (toutes les pages).
pub fn list_models(api_key: &str) -> Result<Vec<ModelInfo>, String> {
    let agent = crate::tts::agent();
    let mut models = Vec::new();
    let mut token: Option<String> = None;
    // Garde-fou : 63 modèles tiennent en une page de 1 000.
    for _ in 0..20 {
        let mut request = agent
            .get(MODELS_ENDPOINT)
            .header("x-goog-api-key", api_key)
            .query("pageSize", "1000");
        if let Some(token) = &token {
            request = request.query("pageToken", token);
        }
        let response = request
            .call()
            .map_err(|e| format!("réseau : {}", redact(&e.to_string(), api_key)))?;
        let status = response.status().as_u16();
        let body = response
            .into_body()
            .read_to_string()
            .map_err(|e| format!("réseau : {e}"))?;
        if status != 200 {
            let message = error_message(&redact(&body, api_key));
            return Err(format!("refus HTTP {status} : {message}"));
        }
        let (page, next) = parse_page(&body)?;
        models.extend(page);
        match next {
            Some(next) => token = Some(next),
            None => return Ok(models),
        }
    }
    Err("liste des modèles sans fin".into())
}

/// Dernière liste lue, pour démarrer sans réseau.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelCache {
    /// Date de la lecture (secondes Unix).
    pub fetched_at: u64,
    pub models: Vec<ModelInfo>,
}

/// `~/.local/state/voxbridge/gemini-models.json` (aucune donnée secrète).
pub fn cache_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(base.join("voxbridge/gemini-models.json"))
}

pub fn load_cache_from(path: &Path) -> Option<ModelCache> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// Écriture atomique (fichier temporaire puis renommage).
pub fn save_cache_to(path: &Path, cache: &ModelCache) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(cache)?)?;
    std::fs::rename(tmp, path)
}

pub fn load_cache() -> Option<ModelCache> {
    load_cache_from(&cache_path()?)
}

pub fn save_cache(cache: &ModelCache) -> std::io::Result<()> {
    let path =
        cache_path().ok_or_else(|| std::io::Error::other("dossier personnel introuvable"))?;
    save_cache_to(&path, cache)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(id: &str, methods: &[&str]) -> ModelInfo {
        ModelInfo {
            id: id.to_owned(),
            display_name: String::new(),
            methods: methods.iter().map(|m| (*m).to_owned()).collect(),
        }
    }

    const GEN: &[&str] = &["generateContent", "countTokens"];
    const BIDI: &[&str] = &["bidiGenerateContent"];

    /// Extrait de la liste réelle du 2026-10-16.
    fn listing() -> Vec<ModelInfo> {
        vec![
            model("gemini-3.5-live-translate-preview", BIDI),
            model("gemini-3.5-transcribe-live", BIDI),
            model("gemini-3.5-transcribe", GEN),
            model("gemini-3.8-live", BIDI),
            model("gemini-2.5-flash-native-audio-latest", BIDI),
            model("gemini-robotics-er-2-streaming-preview", BIDI),
            model("gemini-3.8-flash-lite-tts", GEN),
            model("gemini-3.8-flash-tts", GEN),
            model("gemini-2.5-pro-preview-tts", GEN),
            model("gemini-3.5-flash-lite", GEN),
            model("gemini-3.1-flash-lite-preview", GEN),
            model("gemini-3.1-flash-lite", GEN),
            model("gemini-3.8-flash", GEN),
            model("gemma-4-31b-it", GEN),
            model("gemini-flash-latest", GEN),
            model("gemini-2.5-flash-image", GEN),
            model("gemini-embedding-001", &["embedContent"]),
            model("deep-research-preview-04-2026", GEN),
            model("antigravity-preview-latest", GEN),
        ]
    }

    fn ids(models: Vec<&ModelInfo>) -> Vec<&str> {
        models.into_iter().map(|m| m.id.as_str()).collect()
    }

    #[test]
    fn families_follow_the_name_not_only_the_method() {
        let all = listing();
        assert_eq!(
            ids(of_family(&all, Family::Translate)),
            ["gemini-3.5-live-translate-preview"]
        );
        // Les assistants vocaux en direct ne transcrivent pas ; la
        // transcription « fichier » n'a pas de direct.
        assert_eq!(
            ids(of_family(&all, Family::Transcribe)),
            ["gemini-3.5-transcribe-live"]
        );
        assert_eq!(
            ids(of_family(&all, Family::Speech)),
            [
                "gemini-3.8-flash-lite-tts",
                "gemini-3.8-flash-tts",
                "gemini-2.5-pro-preview-tts"
            ]
        );
    }

    #[test]
    fn text_models_newest_first_gemini_before_gemma() {
        assert_eq!(
            ids(of_family(&listing(), Family::Text)),
            [
                "gemini-3.8-flash",
                "gemini-3.5-flash-lite",
                "gemini-3.1-flash-lite",
                "gemini-3.1-flash-lite-preview",
                "gemini-flash-latest",
                "gemma-4-31b-it",
            ]
        );
    }

    #[test]
    fn recommended_models_belong_to_their_family() {
        let all = listing();
        for family in [
            Family::Translate,
            Family::Transcribe,
            Family::Speech,
            Family::Text,
        ] {
            assert_eq!(family.default_model(), family.recommended()[0]);
            for id in family.recommended() {
                let found = all.iter().find(|m| m.id == *id).unwrap();
                assert_eq!(found.family(), Some(family), "{id}");
            }
        }
    }

    #[test]
    fn versions_and_labels() {
        assert_eq!(version("gemini-3.8-flash-lite-tts"), Some((3, 8)));
        assert_eq!(version("gemma-4-26b-a4b-it"), Some((4, 0)));
        assert_eq!(version("gemini-2.5-flash-preview-09-2025"), Some((2, 5)));
        assert_eq!(version("gemini-flash-latest"), None);
        assert_eq!(
            label("gemini-3.8-flash-lite-tts"),
            "Gemini 3.8 Flash Lite TTS"
        );
        assert_eq!(label("gemma-4-31b-it"), "Gemma 4 31b IT");
    }

    #[test]
    fn page_parsing_strips_prefix_and_reads_next_token() {
        let body = r#"{"models":[{"name":"models/gemini-3.5-transcribe-live",
            "displayName":"Gemini 3.5 Transcribe Live","inputTokenLimit":131072,
            "supportedGenerationMethods":["bidiGenerateContent"]}],
            "nextPageToken":"abc"}"#;
        let (models, next) = parse_page(body).unwrap();
        assert_eq!(
            models,
            [ModelInfo {
                id: "gemini-3.5-transcribe-live".into(),
                display_name: "Gemini 3.5 Transcribe Live".into(),
                methods: vec!["bidiGenerateContent".into()],
            }]
        );
        assert_eq!(next.as_deref(), Some("abc"));
        let (_, last) = parse_page(r#"{"models":[],"nextPageToken":""}"#).unwrap();
        assert_eq!(last, None);
        assert!(parse_page("<html>").is_err());
    }

    #[test]
    fn google_error_message_is_extracted() {
        let body =
            r#"{"error":{"code":400,"message":"API key not valid.","status":"INVALID_ARGUMENT"}}"#;
        assert_eq!(error_message(body), "API key not valid.");
        assert_eq!(error_message("pas du JSON"), "pas du JSON");
    }

    #[test]
    fn cache_roundtrip() {
        let dir = std::env::temp_dir().join(format!("voxbridge-modeles-{}", std::process::id()));
        let path = dir.join("etat/gemini-models.json");
        let cache = ModelCache {
            fetched_at: 1_792_000_000,
            models: listing(),
        };
        assert_eq!(load_cache_from(&path), None);
        save_cache_to(&path, &cache).unwrap();
        assert_eq!(load_cache_from(&path), Some(cache));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Liste réelle (clé dans `GEMINI_API_KEY`) :
    /// `cargo test -p voxbridge-gemini -- --ignored real_listing`
    #[test]
    #[ignore = "réseau et clé Gemini requis"]
    fn real_listing_has_every_default() {
        let key = std::env::var("GEMINI_API_KEY").expect("GEMINI_API_KEY");
        let all = list_models(&key).unwrap();
        for family in [
            Family::Translate,
            Family::Transcribe,
            Family::Speech,
            Family::Text,
        ] {
            let found = of_family(&all, family);
            for id in family.recommended() {
                assert!(
                    found.iter().any(|m| m.id == *id),
                    "{family:?} {id} : {:?}",
                    ids(found.clone())
                );
            }
        }
    }
}
