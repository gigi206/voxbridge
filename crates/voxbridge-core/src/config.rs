//! Configuration de l'application, sérialisable (TOML côté appli).

use serde::{Deserialize, Serialize};

/// `application.name` de tous les nœuds créés par voxbridge : ils sont exclus
/// des applications capturables (sinon voxbridge pourrait se capturer).
pub const OWN_APP_NAME: &str = "voxbridge";
/// `node.name` du micro virtuel exposé par voxbridge.
pub const VIRTUAL_MIC_NODE_NAME: &str = "translated_mic";
/// Description affichée par les mixeurs pour le micro virtuel.
pub const VIRTUAL_MIC_DESCRIPTION: &str = "Micro traduit";

/// Code de langue BCP-47 (ex. `fr`, `en`, `pt-BR`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Lang(String);

impl Lang {
    pub fn new(code: impl Into<String>) -> Self {
        Self(code.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Sous-étiquette primaire en minuscules : `pt-BR` → `pt`.
    pub fn primary(&self) -> String {
        self.0
            .split(['-', '_'])
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase()
    }

    /// Contrôle syntaxique minimal : sous-étiquettes ASCII alphanumériques de
    /// 1 à 8 caractères séparées par `-`, la première étant alphabétique (2-3).
    pub fn is_well_formed(&self) -> bool {
        let mut parts = self.0.split('-');
        let Some(first) = parts.next() else {
            return false;
        };
        (2..=3).contains(&first.len())
            && first.chars().all(|c| c.is_ascii_alphabetic())
            && parts
                .all(|p| (1..=8).contains(&p.len()) && p.chars().all(|c| c.is_ascii_alphanumeric()))
    }
}

impl std::fmt::Display for Lang {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Sens de traduction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    /// Son d'une application → casque.
    Incoming,
    /// Micro physique → micro virtuel.
    Outgoing,
}

impl std::fmt::Display for Side {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Side::Incoming => "entrant",
            Side::Outgoing => "sortant",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineKind {
    Gemini,
    Hibiki,
}

impl std::fmt::Display for EngineKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            EngineKind::Gemini => "Gemini",
            EngineKind::Hibiki => "Hibiki",
        })
    }
}

/// Réglages communs à un flux de traduction.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlowConfig {
    pub enabled: bool,
    pub engine: EngineKind,
    /// Langue parlée en entrée ; `None` = détection automatique.
    pub source_lang: Option<Lang>,
    pub target_lang: Lang,
}

/// Application dont on capture la sortie audio.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppSelector {
    /// Propriété PipeWire `application.name` (ex. `Firefox`).
    Name(String),
}

/// Ce que l'utilisateur entend du son original de l'application capturée.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum OriginalMix {
    /// Original à plein volume, abaissé à `level` (0..=1) pendant la traduction.
    Ducked { level: f32 },
    /// Original laissé sur son chemin habituel, routage non modifié.
    Unchanged,
    /// Traduction seule.
    Muted,
}

impl AppSelector {
    /// Vrai si le sélecteur désigne voxbridge lui-même.
    pub fn is_self(&self) -> bool {
        let AppSelector::Name(v) = self;
        v.eq_ignore_ascii_case(OWN_APP_NAME)
    }
}

impl Default for OriginalMix {
    fn default() -> Self {
        OriginalMix::Ducked { level: 0.2 }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct IncomingConfig {
    pub flow: FlowConfig,
    pub app: Option<AppSelector>,
    pub original_mix: OriginalMix,
    /// `node.name` de la sortie (casque) ; `None` = sortie par défaut.
    pub output: Option<String>,
}

impl Default for IncomingConfig {
    fn default() -> Self {
        Self {
            flow: FlowConfig {
                enabled: true,
                engine: EngineKind::Gemini,
                source_lang: None,
                target_lang: Lang::new("fr"),
            },
            app: None,
            original_mix: OriginalMix::default(),
            output: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OutgoingConfig {
    pub flow: FlowConfig,
    /// `node.name` du micro physique ; `None` = source par défaut au démarrage.
    pub mic: Option<String>,
}

impl Default for OutgoingConfig {
    fn default() -> Self {
        Self {
            flow: FlowConfig {
                enabled: true,
                engine: EngineKind::Gemini,
                source_lang: None,
                target_lang: Lang::new("en"),
            },
            mic: None,
        }
    }
}

/// Poids Hibiki publiés par Kyutai pour le backend Rust (candle).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HibikiWeights {
    /// GGUF Q8_0, LM ≈ 1,91 Go.
    #[default]
    Q8,
    /// GGUF Q6K, LM ≈ 1,48 Go.
    Q6k,
}

impl HibikiWeights {
    pub const ALL: [HibikiWeights; 2] = [HibikiWeights::Q8, HibikiWeights::Q6k];

    pub fn hf_repo(self) -> &'static str {
        match self {
            HibikiWeights::Q8 => "kyutai/hibiki-1b-rs-q8",
            HibikiWeights::Q6k => "kyutai/hibiki-1b-rs-q6k",
        }
    }

    /// Nom affiché.
    pub fn label(self) -> &'static str {
        match self {
            HibikiWeights::Q8 => "Hibiki 1B q8",
            HibikiWeights::Q6k => "Hibiki 1B q6k (plus léger)",
        }
    }
}

/// Bornes du coefficient de classifier-free guidance (valeurs testées par Kyutai : 1, 3, 10).
pub const HIBIKI_CFG_RANGE: std::ops::RangeInclusive<f32> = 1.0..=10.0;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HibikiConfig {
    pub weights: HibikiWeights,
    /// Ressemblance de la voix : plus haut = voix plus fidèle mais traduction
    /// dégradée. 1 = pas de guidance. Défaut 3 (valeur testée par Kyutai) :
    /// le spike S-b2 mesure 24 ms par pas sur RTX 3050 Ti (budget 80 ms).
    pub cfg_alpha: f32,
}

impl Default for HibikiConfig {
    fn default() -> Self {
        Self {
            weights: HibikiWeights::default(),
            cfg_alpha: 3.0,
        }
    }
}

/// Modèles Gemini par défaut, essayés et retenus (spikes S-a et S-h) ;
/// l'utilisateur en choisit d'autres parmi ceux que sa clé voit.
pub const DEFAULT_TRANSLATE_MODEL: &str = "gemini-3.5-live-translate-preview";
/// Voix : quotas gratuits séparés par modèle, essayés dans l'ordre.
pub const DEFAULT_TTS_MODELS: [&str; 2] = ["gemini-3.8-flash-lite-tts", "gemini-3.8-flash-tts"];
/// Transcription en direct (seul modèle de transcription directe le 2026-10-16).
pub const DEFAULT_TRANSCRIBE_MODEL: &str = "gemini-3.5-transcribe-live";
/// Texte (correction de la dictée) : 500 requêtes par jour au niveau gratuit.
pub const DEFAULT_TEXT_MODEL: &str = "gemini-3.5-flash-lite";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GeminiConfig {
    /// Traduction vocale en direct (nom historique du champ).
    pub model: String,
    /// Lecture à voix haute : le suivant prend le relais quand le quota du
    /// jour du précédent est épuisé.
    pub tts_models: Vec<String>,
    /// Dictée (transcription en direct).
    pub transcribe_model: String,
    /// Correction de la dictée.
    pub text_model: String,
}

impl Default for GeminiConfig {
    fn default() -> Self {
        Self {
            model: DEFAULT_TRANSLATE_MODEL.to_owned(),
            tts_models: DEFAULT_TTS_MODELS.map(str::to_owned).to_vec(),
            transcribe_model: DEFAULT_TRANSCRIBE_MODEL.to_owned(),
            text_model: DEFAULT_TEXT_MODEL.to_owned(),
        }
    }
}

/// Voix Gemini TTS par défaut (choisie à l'écoute, spike S-h).
pub const DEFAULT_GEMINI_VOICE: &str = "fr-fr-advisor-1";

/// Moteur de la lecture à voix haute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReaderEngine {
    /// Gemini TTS ; la voix locale prend le relais si les quotas du jour sont
    /// épuisés ou si Google est injoignable.
    #[default]
    Gemini,
    /// Voix locale (Piper siwis), sans limite ni connexion.
    Local,
}

/// Lecture à voix haute.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReaderConfig {
    pub engine: ReaderEngine,
    /// Voix de la bibliothèque Gemini TTS (`voxbridge voices`).
    pub gemini_voice: String,
}

impl Default for ReaderConfig {
    fn default() -> Self {
        Self {
            engine: ReaderEngine::Gemini,
            gemini_voice: DEFAULT_GEMINI_VOICE.to_owned(),
        }
    }
}

/// Moteur de reconnaissance de la dictée.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DictationEngine {
    /// Gemini en direct (le plus juste, 1,3 % d'erreurs ; connexion requise).
    #[default]
    Gemini,
    /// Cohere Transcribe en local (3,3 %, 3,7 Go de mémoire).
    Cohere,
    /// Nemotron en local (8,3 %, le plus rapide et le plus léger).
    Nemotron,
}

impl DictationEngine {
    /// Moteur local correspondant (aucun pour Gemini).
    pub fn local(self) -> Option<LocalAsr> {
        match self {
            DictationEngine::Gemini => None,
            DictationEngine::Cohere => Some(LocalAsr::Cohere),
            DictationEngine::Nemotron => Some(LocalAsr::Nemotron),
        }
    }
}

/// Moteur de reconnaissance local.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LocalAsr {
    Cohere,
    Nemotron,
}

/// Dictée : maintenir le raccourci, parler, relâcher ; le texte est tapé
/// dans la fenêtre active.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DictationConfig {
    /// Raccourci actif.
    pub enabled: bool,
    pub engine: DictationEngine,
    /// Moteur local qui prend le relais quand Gemini échoue (réseau, refus),
    /// s'il est installé.
    pub fallback: Option<LocalAsr>,
    /// Langue parlée (BCP-47).
    pub language: Lang,
    /// Gemini : mise en forme (SMART) au lieu du mot à mot (VERBATIM).
    pub smart: bool,
    /// Correction du texte par un modèle texte Gemini (`gemini.text_model`).
    pub correction: bool,
    /// Attente maximale de la correction, puis texte brut.
    pub correction_timeout_ms: u32,
    /// `node.name` du micro (défaut : source par défaut).
    pub mic: Option<String>,
}

impl Default for DictationConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            engine: DictationEngine::Gemini,
            fallback: Some(LocalAsr::Nemotron),
            language: Lang::new("fr-FR"),
            smart: false,
            correction: false,
            correction_timeout_ms: 3_000,
            mic: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub incoming: IncomingConfig,
    pub outgoing: OutgoingConfig,
    pub hibiki: HibikiConfig,
    pub gemini: GeminiConfig,
    pub reader: ReaderConfig,
    pub dictation: DictationConfig,
    pub subtitles: SubtitlesConfig,
    pub assistant: AssistantConfig,
}

/// Assistant en direct (lit la transcription des sous-titres).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AssistantConfig {
    /// Fiches après chaque réplique (questions, affirmations fausses, termes).
    /// Coche à part : ≈ 50 min par jour au niveau gratuit.
    pub auto: bool,
    /// Fiches du mode auto aussi à l'écran (superposition), pas seulement
    /// dans l'onglet.
    pub cards_on_screen: bool,
    /// Réponse « à dire » sur appui, calculée d'avance.
    pub solicited: bool,
    /// Modèle texte (liste « texte » ; même quota que la correction de la
    /// dictée s'il est le même).
    pub model: String,
    /// Modèle de secours (quota, serveur saturé, délai dépassé).
    pub backup_model: Option<String>,
    /// Appui avant que la réponse d'avance soit prête : réponse immédiate sur
    /// le texte du moment, au lieu de l'attendre (choix de l'utilisateur : attendre).
    pub immediate_press: bool,
    /// Contexte en texte libre envoyé avec chaque demande.
    pub context: String,
}

impl Default for AssistantConfig {
    fn default() -> Self {
        Self {
            auto: false,
            cards_on_screen: true,
            solicited: true,
            model: DEFAULT_TEXT_MODEL.to_owned(),
            backup_model: None,
            immediate_press: false,
            context: String::new(),
        }
    }
}

/// Moteur de reconnaissance des sous-titres.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SubtitleEngine {
    /// Gemini en direct (le plus juste ; connexion requise).
    #[default]
    Gemini,
    /// Nemotron en local (texte en direct, le plus rapide).
    Nemotron,
    /// Nemotron en direct, réécrit par Cohere à la fin de chaque phrase.
    Hybrid,
}

/// Sous-titres d'une conversation : l'interlocuteur (son d'une application)
/// et moi (micro), chacun transcrit à part.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SubtitlesConfig {
    /// Voie « Interlocuteur » : `application.name` (aucune : voie coupée).
    pub app: Option<String>,
    /// Plusieurs interlocuteurs dans le son de l'application (visio à
    /// plusieurs) : voix distinguées par leur empreinte (« Interlocuteur 2 »).
    pub speakers: bool,
    /// Voie « Moi » active.
    pub mic_enabled: bool,
    /// `node.name` du micro (défaut : source par défaut).
    pub mic: Option<String>,
    pub engine: SubtitleEngine,
    /// Nemotron prend le relais quand Gemini échoue, s'il est installé.
    pub fallback: bool,
    /// Langue parlée par l'interlocuteur (BCP-47, ou « auto »).
    pub app_language: Lang,
    /// Ma langue (BCP-47, ou « auto »).
    pub mic_language: Lang,
    /// Dernières phrases en bas de l'écran, par-dessus les fenêtres.
    pub overlay: bool,
    /// Voie « Interlocuteur » traduite (moteur Gemini).
    pub translate: bool,
    /// Langue de la traduction (BCP-47).
    pub translate_language: Lang,
}

impl Default for SubtitlesConfig {
    fn default() -> Self {
        Self {
            app: None,
            speakers: false,
            mic_enabled: true,
            mic: None,
            engine: SubtitleEngine::Gemini,
            fallback: true,
            app_language: Lang::new("fr-FR"),
            mic_language: Lang::new("fr-FR"),
            overlay: true,
            translate: false,
            translate_language: Lang::new("fr"),
        }
    }
}

impl AppConfig {
    pub fn flow(&self, side: Side) -> &FlowConfig {
        match side {
            Side::Incoming => &self.incoming.flow,
            Side::Outgoing => &self.outgoing.flow,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_validated_choices() {
        let cfg = AppConfig::default();
        assert_eq!(cfg.incoming.flow.target_lang, Lang::new("fr"));
        assert_eq!(cfg.outgoing.flow.target_lang, Lang::new("en"));
        assert_eq!(
            cfg.incoming.original_mix,
            OriginalMix::Ducked { level: 0.2 }
        );
        assert_eq!(cfg.hibiki.weights.hf_repo(), "kyutai/hibiki-1b-rs-q8");
        assert_eq!(cfg.reader.gemini_voice, "fr-fr-advisor-1");
        assert_eq!(cfg.reader.engine, ReaderEngine::Gemini);
        assert_eq!(cfg.gemini.model, "gemini-3.5-live-translate-preview");
        assert_eq!(
            cfg.gemini.tts_models,
            ["gemini-3.8-flash-lite-tts", "gemini-3.8-flash-tts"]
        );
        assert_eq!(cfg.gemini.transcribe_model, "gemini-3.5-transcribe-live");
        assert_eq!(cfg.gemini.text_model, "gemini-3.5-flash-lite");
        assert_eq!(cfg.dictation.engine, DictationEngine::Gemini);
        assert_eq!(cfg.dictation.language, Lang::new("fr-FR"));
        assert!(!cfg.dictation.smart && !cfg.dictation.correction && !cfg.dictation.enabled);
        // Assistant (décisions du 2026-10-20) : sollicité seul, l'appui attend la réponse d'avance.
        assert!(cfg.assistant.solicited && !cfg.assistant.auto);
        assert!(!cfg.assistant.immediate_press);
        assert!(cfg.assistant.cards_on_screen);
        assert_eq!(cfg.assistant.model, "gemini-3.5-flash-lite");
    }

    #[test]
    fn older_gemini_section_keeps_its_model_and_gets_tts_defaults() {
        // Configuration d'avant le choix des modèles : seul `model` existait.
        let old = r#"{"gemini":{"model":"gemini-9.9-live-translate"}}"#;
        let cfg: AppConfig = serde_json::from_str(old).unwrap();
        assert_eq!(cfg.gemini.model, "gemini-9.9-live-translate");
        assert_eq!(cfg.gemini.tts_models, GeminiConfig::default().tts_models);
    }

    #[test]
    fn lang_primary_and_syntax() {
        assert_eq!(Lang::new("pt-BR").primary(), "pt");
        assert_eq!(Lang::new("FR").primary(), "fr");
        assert!(Lang::new("fr").is_well_formed());
        assert!(Lang::new("pt-BR").is_well_formed());
        assert!(Lang::new("zh-Hant-TW").is_well_formed());
        assert!(!Lang::new("").is_well_formed());
        assert!(!Lang::new("f").is_well_formed());
        assert!(!Lang::new("fr_FR").is_well_formed());
        assert!(!Lang::new("fr-").is_well_formed());
    }

    #[test]
    fn json_roundtrip_with_partial_input() {
        // Un fichier partiel doit compléter les champs manquants par les défauts.
        let partial = r#"{"incoming":{"original_mix":{"mode":"muted"},"app":{"name":"Firefox"}}}"#;
        let cfg: AppConfig = serde_json::from_str(partial).unwrap();
        assert_eq!(cfg.incoming.original_mix, OriginalMix::Muted);
        assert_eq!(cfg.incoming.app, Some(AppSelector::Name("Firefox".into())));
        assert_eq!(cfg.outgoing, OutgoingConfig::default());

        let back: AppConfig = serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
        assert_eq!(back, cfg);
    }

    #[test]
    fn binary_app_selector_is_no_longer_accepted() {
        // Jamais apparié (seul `application.name` est relevé) : refusé à la
        // lecture plutôt que de capturer en silence.
        let old = r#"{"incoming":{"app":{"binary":"firefox"}}}"#;
        assert!(serde_json::from_str::<AppConfig>(old).is_err());
    }
}
