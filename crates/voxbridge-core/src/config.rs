//! Configuration de l'application, sérialisable (TOML côté appli).

use serde::{Deserialize, Deserializer, Serialize};

use crate::i18n::Ui;

/// `application.name` de tous les nœuds créés par voxbridge : ils sont exclus
/// des applications capturables (sinon voxbridge pourrait se capturer).
pub const OWN_APP_NAME: &str = "voxbridge";
/// `node.name` du micro virtuel exposé par voxbridge.
pub const VIRTUAL_MIC_NODE_NAME: &str = "translated_mic";
/// Description affichée par les mixeurs et les applis d'appel pour le micro
/// virtuel, dans la langue de l'interface au moment où il est créé. Ce
/// n'est qu'un libellé : PulseAudio désigne la source par son `node.name`
/// ([`VIRTUAL_MIC_NODE_NAME`]), qui ne change pas.
pub fn virtual_mic_description() -> &'static str {
    crate::i18n::tr!("core_config.translated_mic")
}

/// Code de langue BCP-47 (ex. `fr`, `en`, `pt-BR`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Lang(String);

impl Lang {
    pub fn new(code: impl Into<String>) -> Self {
        Self(code.into())
    }

    /// Langue parlée à détecter (dictée, sous-titres).
    pub const AUTO: &str = "auto";

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_auto(&self) -> bool {
        self.0 == Self::AUTO
    }

    /// Sous-étiquette primaire en minuscules : `pt-BR` → `pt`.
    pub fn primary(&self) -> String {
        self.0
            .split(['-', '_'])
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase()
    }

    /// [`Self::primary`] tel que l'écrivent les fiches des modèles locaux : le
    /// mandarin, `cmn` chez Google, y est `zh`.
    pub fn model_primary(&self) -> String {
        match self.primary() {
            code if code == "cmn" => "zh".to_owned(),
            code => code,
        }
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
    /// Flux entrant sur cette machine : Nemotron écoute, Hy-MT3 traduit
    /// chaque phrase, la voix Pocket la lit.
    Local,
}

impl std::fmt::Display for EngineKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            EngineKind::Gemini => "Gemini",
            EngineKind::Hibiki => "Hibiki",
            EngineKind::Local => {
                crate::i18n::tr!("core_config.local_translation")
            }
        })
    }
}

/// Un flux écrit en partie (fichier retouché à la main) : le reste vient du
/// flux par défaut de son sens, sans rendre tous les réglages illisibles.
#[derive(Deserialize)]
struct FlowFields {
    enabled: Option<bool>,
    engine: Option<EngineKind>,
    source_lang: Option<Lang>,
    target_lang: Option<Lang>,
}

impl FlowFields {
    fn over(self, base: FlowConfig) -> FlowConfig {
        FlowConfig {
            enabled: self.enabled.unwrap_or(base.enabled),
            engine: self.engine.unwrap_or(base.engine),
            source_lang: self.source_lang.or(base.source_lang),
            target_lang: self.target_lang.unwrap_or(base.target_lang),
        }
    }
}

fn incoming_flow<'de, D: Deserializer<'de>>(d: D) -> Result<FlowConfig, D::Error> {
    Ok(FlowFields::deserialize(d)?.over(IncomingConfig::default().flow))
}

fn outgoing_flow<'de, D: Deserializer<'de>>(d: D) -> Result<FlowConfig, D::Error> {
    Ok(FlowFields::deserialize(d)?.over(OutgoingConfig::default().flow))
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

impl OriginalMix {
    /// Niveau de l'original abaissé, avant tout réglage.
    pub const LOWERED: f32 = 0.2;
}

impl Default for OriginalMix {
    fn default() -> Self {
        OriginalMix::Ducked {
            level: Self::LOWERED,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct IncomingConfig {
    #[serde(deserialize_with = "incoming_flow")]
    pub flow: FlowConfig,
    pub app: Option<AppSelector>,
    pub original_mix: OriginalMix,
    /// `node.name` de la sortie (casque) ; `None` = sortie par défaut.
    pub output: Option<String>,
    /// Voix Pocket de la traduction locale (nom Kyutai, « estelle »).
    pub local_voice: String,
    /// Écoute de la traduction locale.
    pub local_asr: LocalAsr,
    /// Voix de la traduction locale (Pocket : `local_voice` en est le nom).
    pub local_reader: LocalVoice,
    /// Sous-titres de la traduction à l'écran, par-dessus les fenêtres
    /// (réglables en marche).
    pub on_screen: OnScreen,
}

/// Ce que la superposition montre d'un flux traduit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnScreen {
    #[default]
    Off,
    /// La traduction seule.
    Translation,
    /// Le texte entendu au-dessus de sa traduction.
    WithOriginal,
}

impl OnScreen {
    pub const ALL: [OnScreen; 3] = [OnScreen::Off, OnScreen::Translation, OnScreen::WithOriginal];
}

/// Langues de la voix Pocket, donc cibles possibles de la traduction locale
/// (mêmes que `voxbridge_pocket::Language::ALL`, vérifié par un test).
pub const POCKET_LANGUAGES: [&str; 7] = ["en", "fr", "de", "es", "it", "pt", "nl"];
/// Voix Pocket par défaut (celle de la lecture à voix haute).
pub const POCKET_DEFAULT_VOICE: &str = "estelle";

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
            local_voice: POCKET_DEFAULT_VOICE.to_owned(),
            local_asr: LocalAsr::Nemotron,
            local_reader: LocalVoice::Pocket,
            on_screen: OnScreen::Off,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OutgoingConfig {
    #[serde(deserialize_with = "outgoing_flow")]
    pub flow: FlowConfig,
    /// `node.name` du micro physique ; `None` = source par défaut au démarrage.
    pub mic: Option<String>,
    /// Sous-titres de ma voix traduite à l'écran, par-dessus les fenêtres
    /// (réglables en marche).
    pub on_screen: OnScreen,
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
            on_screen: OnScreen::Off,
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

    /// Mémoire graphique qu'une carte doit avoir en tout (Mio). Mesuré au
    /// travail : 3 116 Mio en q8, 2 764 en q6k (essai S-d).
    pub fn vram_needed_mib(self) -> u64 {
        match self {
            HibikiWeights::Q8 => 3_500,
            HibikiWeights::Q6k => 3_000,
        }
    }

    /// Nom affiché.
    pub fn label(self) -> &'static str {
        match self {
            HibikiWeights::Q8 => "Hibiki 1B q8",
            HibikiWeights::Q6k => crate::i18n::tr!("core_config.hibiki_1b_q6k_lighter"),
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
#[serde(from = "GeminiFile")]
pub struct GeminiConfig {
    /// Traduction entrante (nom historique du champ).
    pub model: String,
    /// Traduction sortante.
    pub outgoing_model: String,
    /// Traduction des sous-titres.
    pub subtitles_model: String,
    /// Lecture à voix haute : le suivant prend le relais quand le quota du
    /// jour du précédent est épuisé. Reprise seulement : la chaîne de la
    /// lecture fait foi ([`crate::catalog::chain_of`]).
    pub(crate) tts_models: Vec<String>,
    /// Transcription en direct : sous-titres et conversation (la dictée :
    /// reprise seulement, sa chaîne fait foi).
    pub transcribe_model: String,
    /// Correction de la dictée. Reprise seulement : la chaîne fait foi.
    pub(crate) text_model: String,
}

impl Default for GeminiConfig {
    fn default() -> Self {
        Self {
            model: DEFAULT_TRANSLATE_MODEL.to_owned(),
            outgoing_model: DEFAULT_TRANSLATE_MODEL.to_owned(),
            subtitles_model: DEFAULT_TRANSLATE_MODEL.to_owned(),
            tts_models: DEFAULT_TTS_MODELS.map(str::to_owned).to_vec(),
            transcribe_model: DEFAULT_TRANSCRIBE_MODEL.to_owned(),
            text_model: DEFAULT_TEXT_MODEL.to_owned(),
        }
    }
}

/// [`GeminiConfig`] telle qu'enregistrée : champs absents complétés, et
/// `model`, d'abord commun à toutes les traductions, repris pour chacune.
#[derive(Deserialize)]
struct GeminiFile {
    model: Option<String>,
    outgoing_model: Option<String>,
    subtitles_model: Option<String>,
    tts_models: Option<Vec<String>>,
    transcribe_model: Option<String>,
    text_model: Option<String>,
}

impl From<GeminiFile> for GeminiConfig {
    fn from(file: GeminiFile) -> Self {
        let default = Self::default();
        let model = file.model.unwrap_or(default.model);
        Self {
            outgoing_model: file.outgoing_model.unwrap_or_else(|| model.clone()),
            subtitles_model: file.subtitles_model.unwrap_or_else(|| model.clone()),
            model,
            tts_models: file.tts_models.unwrap_or(default.tts_models),
            transcribe_model: file.transcribe_model.unwrap_or(default.transcribe_model),
            text_model: file.text_model.unwrap_or(default.text_model),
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
    /// Voix locale ([`LocalVoice`]), sans limite ni connexion.
    Local,
}

/// Voix locale de la lecture, qui prend aussi le relais de Gemini.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LocalVoice {
    /// Pocket TTS, voix Estelle : bien plus naturelle (choisie à l'écoute).
    #[default]
    Pocket,
    /// Piper siwis : plus légère et plus rapide.
    Siwis,
}

impl LocalVoice {
    /// La voix qui lit vraiment `lang` : siwis ne lit que le français, Pocket
    /// la remplace ailleurs.
    pub fn for_language(self, lang: &Lang) -> Self {
        match self {
            Self::Siwis if lang.primary() != "fr" => Self::Pocket,
            voice => voice,
        }
    }
}

impl LocalVoice {
    pub const ALL: [Self; 2] = [Self::Pocket, Self::Siwis];

    pub fn label(self) -> &'static str {
        match self {
            Self::Pocket => "Pocket",
            Self::Siwis => "siwis",
        }
    }

    /// Parle cette langue (siwis : le français seulement).
    pub fn speaks(self, lang: &Lang) -> bool {
        match self {
            Self::Pocket => POCKET_LANGUAGES.contains(&lang.primary().as_str()),
            Self::Siwis => lang.primary() == "fr",
        }
    }
}

/// Lecture à voix haute. Moteur et voix : reprise seulement, la chaîne de la
/// lecture fait foi ([`crate::catalog::chain_of`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReaderConfig {
    pub(crate) engine: ReaderEngine,
    /// Voix locale choisie, jamais remplacée par une autre quand elle manque ;
    /// siwis ne lit que le français, Pocket lit à sa place ailleurs.
    pub(crate) local_voice: LocalVoice,
    /// Voix de la bibliothèque Gemini TTS (`voxbridge voices`).
    pub(crate) gemini_voice: String,
    /// Langue du texte lu : une de [`POCKET_LANGUAGES`], variante régionale
    /// possible (« pt-PT ») pour les voix Gemini.
    pub language: Lang,
    /// Voix Pocket (nom Kyutai, « estelle »).
    pub(crate) pocket_voice: String,
    /// `node.name` de la sortie (défaut : sortie par défaut).
    pub output: Option<String>,
}

impl Default for ReaderConfig {
    fn default() -> Self {
        Self {
            engine: ReaderEngine::Gemini,
            local_voice: LocalVoice::default(),
            gemini_voice: DEFAULT_GEMINI_VOICE.to_owned(),
            language: Lang::new("fr"),
            pocket_voice: POCKET_DEFAULT_VOICE.to_owned(),
            output: None,
        }
    }
}

/// Comment un appui ouvre et ferme le micro de la dictée.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DictationTrigger {
    /// Le micro est ouvert le temps de l'appui.
    #[default]
    Hold,
    /// Mains libres : un appui l'ouvre, un autre le ferme, un silence aussi.
    HandsFree,
}

/// Ce que le raccourci fait du texte dicté.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DictationOutput {
    /// Tapé dans la fenêtre active.
    #[default]
    Type,
    /// Mis dans le presse-papiers : à coller soi-même, sans frappe à autoriser.
    Copy,
}

/// Moteur de reconnaissance de la dictée.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DictationEngine {
    /// Gemini en direct (le plus juste, 1,3 % d'erreurs ; connexion requise).
    #[default]
    Gemini,
    /// Cohere Transcribe 2.0 en local (plus juste que Nemotron, 1,5 Go de mémoire).
    Cohere,
    /// Nemotron en local (8,3 %, le plus rapide et le plus léger).
    Nemotron,
}

/// Moteur de reconnaissance local.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LocalAsr {
    Cohere,
    Nemotron,
}

impl LocalAsr {
    pub fn name(self) -> &'static str {
        match self {
            LocalAsr::Cohere => "Cohere Transcribe",
            LocalAsr::Nemotron => "Nemotron",
        }
    }

    /// Code que ce moteur attend pour `lang` ; `None` s'il ne la transcrit
    /// pas (Cohere rendrait un texte vide, Nemotron une autre langue) ou,
    /// pour Cohere, s'il faudrait la détecter.
    pub fn language(self, lang: &Lang) -> Option<String> {
        // Fiches des modèles ; Nemotron : langues transcrites sans réglage
        // supplémentaire (le grec, par exemple, en demanderait un).
        const COHERE: &[&str] = &[
            "ar", "de", "el", "en", "es", "fr", "it", "ja", "ko", "nl", "pl", "pt", "vi", "zh",
        ];
        const NEMOTRON: &[&str] = &[
            "ar", "bg", "cs", "da", "de", "en", "es", "et", "fi", "fr", "hi", "hr", "hu", "it",
            "ja", "ko", "nb", "nl", "pl", "pt", "ro", "ru", "sk", "sv", "tr", "uk", "vi", "zh",
        ];
        if lang.is_auto() {
            return (self == LocalAsr::Nemotron).then(|| Lang::AUTO.to_owned());
        }
        let code = lang.model_primary();
        let known = match self {
            LocalAsr::Cohere => COHERE,
            LocalAsr::Nemotron => NEMOTRON,
        };
        if !known.contains(&code.as_str()) {
            return None;
        }
        // Variantes que Nemotron distingue : le code court vaudrait en-US,
        // es-US et pt-PT (dictionnaire du modèle).
        if self == LocalAsr::Nemotron && ["en-GB", "es-ES", "pt-BR"].contains(&lang.as_str()) {
            return Some(lang.to_string());
        }
        Some(code)
    }
}

/// Dictée : maintenir le raccourci, parler, relâcher ; le texte est tapé
/// dans la fenêtre active. Moteur, relais et correction : reprise
/// seulement, la chaîne de la dictée fait foi
/// ([`crate::catalog::chain_of`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DictationConfig {
    /// Raccourci actif.
    pub enabled: bool,
    pub(crate) engine: DictationEngine,
    /// Moteur local qui prend le relais quand Gemini échoue (réseau, refus),
    /// s'il est installé.
    pub(crate) fallback: Option<LocalAsr>,
    /// Langue parlée (BCP-47, ou « auto »).
    pub language: Lang,
    /// Gemini : mise en forme (SMART) au lieu du mot à mot (VERBATIM).
    pub smart: bool,
    /// Correction du texte par un modèle texte Gemini (`gemini.text_model`).
    pub(crate) correction: bool,
    /// Attente maximale de la correction, puis texte brut.
    pub correction_timeout_ms: u32,
    /// `node.name` du micro (défaut : source par défaut).
    pub mic: Option<String>,
    /// Ce que le raccourci fait du texte.
    pub output: DictationOutput,
    pub trigger: DictationTrigger,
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
            output: DictationOutput::Type,
            trigger: DictationTrigger::Hold,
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
    /// Services en ligne ajoutés par l'utilisateur (aucun par défaut).
    pub services: Vec<ServiceConfig>,
    /// Langue et apparence de l'interface.
    pub interface: InterfaceConfig,
    /// Enregistrement du son d'une séance.
    pub recording: RecordingConfig,
    /// Analyse de fichiers.
    pub analysis: AnalysisConfig,
    /// Micro et sortie communs.
    pub audio: AudioConfig,
    /// Mots de l'utilisateur, pour la dictée et la lecture.
    pub words: crate::words::WordsConfig,
}

/// Analyse d'un fichier : moteur, langue, interlocuteurs et traduction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnalysisConfig {
    pub engine: AnalysisEngine,
    /// Langue parlée.
    pub language: Lang,
    /// Distinguer les interlocuteurs.
    pub speakers: bool,
    pub speaker_engine: SpeakerEngine,
    pub translate: bool,
    pub translate_language: Lang,
}

impl Default for AnalysisConfig {
    fn default() -> Self {
        Self {
            engine: AnalysisEngine::Cohere,
            language: Lang::new("fr-FR"),
            speakers: true,
            speaker_engine: SpeakerEngine::Precise,
            translate: false,
            translate_language: Lang::new("en-US"),
        }
    }
}

/// Qui transcrit les phrases d'un fichier.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AnalysisEngine {
    /// Cohere sur cet ordinateur : le plus juste.
    #[default]
    Cohere,
    /// Nemotron sur cet ordinateur : le plus rapide.
    Nemotron,
    /// Un modèle de transcription d'un service déclaré.
    Service { id: String, model: String },
}

/// Micro et sortie communs : ce que suit une activité qui n'a pas choisi les
/// siens.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioConfig {
    /// `node.name` du micro ; `None` = source par défaut du système.
    pub mic: Option<String>,
    /// `node.name` de la sortie ; `None` = sortie par défaut du système.
    pub output: Option<String>,
}

/// Enregistrement du son : format et dossier. L'interrupteur n'est pas gardé,
/// l'enregistrement ne se lance jamais seul.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RecordingConfig {
    pub format: RecordFormat,
    /// Débit Opus, en kbit/s.
    pub opus_kbps: u32,
    /// Débit MP3, en kbit/s.
    pub mp3_kbps: u32,
    /// Aucun : le dossier Documents (à défaut, personnel).
    pub folder: Option<String>,
}

impl Default for RecordingConfig {
    fn default() -> Self {
        Self {
            format: RecordFormat::Opus,
            opus_kbps: 32,
            mp3_kbps: 128,
            folder: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RecordFormat {
    /// Le plus compact.
    #[default]
    Opus,
    /// Lisible partout.
    Mp3,
    /// Sans perte.
    Flac,
}

impl RecordFormat {
    pub const ALL: [Self; 3] = [Self::Opus, Self::Mp3, Self::Flac];
}

/// Langue et apparence de l'interface.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct InterfaceConfig {
    pub language: InterfaceLanguage,
    pub theme: ThemeChoice,
    pub sidebar: SidebarChoice,
    pub overlay: OverlayLook,
    /// Accueil du premier lancement passé : un choix fait (en ligne ou sur
    /// cet ordinateur) ou « Passer ». Il ne revient plus.
    pub welcomed: bool,
}

/// Superposition (sous-titres et réponses par-dessus les fenêtres) : taille
/// du texte et bord de l'écran.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct OverlayLook {
    pub size: OverlaySize,
    pub position: OverlayPosition,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OverlaySize {
    Small,
    #[default]
    Medium,
    Large,
}

impl OverlaySize {
    /// Facteur appliqué au texte et aux marges.
    pub fn scale(self) -> f32 {
        match self {
            Self::Small => 0.8,
            Self::Medium => 1.0,
            Self::Large => 1.3,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OverlayPosition {
    #[default]
    Bottom,
    Top,
}

/// Thème : celui du système (portail du bureau), ou forcé.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeChoice {
    #[default]
    Auto,
    Light,
    Dark,
}

/// Barre latérale : réduite à ses icônes selon la largeur de la fenêtre, ou
/// comme on l'a mise (bouton, Ctrl+B).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SidebarChoice {
    #[default]
    Auto,
    Full,
    Rail,
}

/// Langue de l'interface : celle du système, ou forcée. Enregistrée par son
/// étiquette (« auto », « fr »…) ; une étiquette inconnue de cette version
/// vaut « auto ».
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum InterfaceLanguage {
    #[default]
    Auto,
    Forced(Ui),
}

impl InterfaceLanguage {
    /// Les choix, dans l'ordre de la liste des Réglages.
    pub fn choices() -> impl Iterator<Item = Self> {
        std::iter::once(Self::Auto).chain(Ui::ALL.map(Self::Forced))
    }
}

impl Serialize for InterfaceLanguage {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(match self {
            Self::Auto => "auto",
            Self::Forced(lang) => lang.tag(),
        })
    }
}

impl<'de> Deserialize<'de> for InterfaceLanguage {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let tag = String::deserialize(deserializer)?;
        Ok(Ui::from_tag(&tag).map_or(Self::Auto, Self::Forced))
    }
}

/// Assistant en direct (lit la transcription des sous-titres).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AssistantConfig {
    /// Fiches après chaque réplique (questions, affirmations fausses, termes).
    /// Coche à part : ≈ 50 min par jour au niveau gratuit.
    pub auto: bool,
    /// Fiches du mode auto aussi à l'écran (superposition), pas seulement
    /// sur la page Conversation.
    pub cards_on_screen: bool,
    /// Réponse « à dire » sur appui, calculée d'avance.
    pub solicited: bool,
    /// Modèle texte (liste « texte » ; même quota que la correction de la
    /// dictée s'il est le même).
    pub model: String,
    /// Service déclaré qui sert `model` ; aucun : Gemini.
    pub service: Option<String>,
    /// Modèle de secours (quota, serveur saturé, délai dépassé).
    pub backup_model: Option<String>,
    /// Service du secours ; aucun : Gemini.
    pub backup_service: Option<String>,
    /// Un modèle à part pour « à dire » (`ask_model`) ; sinon `model` sert
    /// aux deux modes.
    pub per_mode: bool,
    pub ask_model: String,
    pub ask_service: Option<String>,
    /// Modèle des résumés et des questions (page Conversation) ; vide :
    /// celui de « à dire ».
    pub recap_model: String,
    pub recap_service: Option<String>,
    /// Appui avant que la réponse d'avance soit prête : réponse immédiate sur
    /// le texte du moment, au lieu de l'attendre (choix de l'utilisateur : attendre).
    pub immediate_press: bool,
    /// Contexte en texte libre envoyé avec chaque demande.
    pub context: String,
    /// Mode auto : tri des répliques par un modèle de décision.
    pub triage: TriageConfig,
}

impl Default for AssistantConfig {
    fn default() -> Self {
        Self {
            auto: false,
            cards_on_screen: true,
            solicited: true,
            model: DEFAULT_TEXT_MODEL.to_owned(),
            service: None,
            backup_model: None,
            backup_service: None,
            per_mode: false,
            ask_model: String::new(),
            ask_service: None,
            recap_model: String::new(),
            recap_service: None,
            immediate_press: false,
            context: String::new(),
            triage: TriageConfig::default(),
        }
    }
}

/// Protocole du modèle de décision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TriageProtocol {
    /// API System One directe (`llama-server` : `POST <adresse>/systemone`).
    #[default]
    SystemOne,
    /// Passerelle compatible OpenAI (`POST <adresse>/chat/completions`, la
    /// requête System One en JSON dans le message).
    Chat,
    /// Service compatible Anthropic (`POST <adresse>/messages`) : modèles de
    /// texte seulement. Jamais écrit tel quel : un binaire plus ancien
    /// jugerait toute la configuration illisible ([`ServiceFile`]).
    #[serde(skip)]
    Anthropic,
}

/// Tri du mode auto : seules les répliques que le modèle de décision juge
/// utiles déclenchent une demande de fiches (les autres partent avec la
/// suivante gardée). Essais E5-E7 : ≈ 45 à 70 % d'appels en moins.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TriageConfig {
    pub enabled: bool,
    /// Service déclaré qui sert `model` ; aucun : serveur à `base_url`
    /// (`protocol`), d'ordinaire le serveur local.
    pub service: Option<String>,
    pub protocol: TriageProtocol,
    /// Adresse versionnée, sans le chemin final (sans service).
    pub base_url: String,
    pub model: String,
    /// Seuil en centièmes : au-dessous, la réplique n'est pas envoyée seule.
    /// Propre à chaque modèle (d3-mini 30, validé ; un autre : à régler).
    pub threshold: u8,
    /// Secours : autre modèle de décision, essayé quand le premier ne répond
    /// pas (aucun d'office).
    pub backup: Option<DecisionRef>,
}

/// Un modèle de décision choisi : service déclaré, ou serveur local
/// System One (`base_url`) ; seuil propre.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DecisionRef {
    pub service: Option<String>,
    pub base_url: String,
    pub model: String,
    pub threshold: u8,
}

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

impl AssistantConfig {
    /// Modèle des fiches, puis secours (un secours identique au modèle
    /// n'en est pas un).
    pub fn cards_chain(
        &self,
        services: &[ServiceConfig],
    ) -> Vec<Result<TextEndpoint, EndpointError>> {
        self.chain(&self.model, self.service.as_ref(), services)
    }

    /// Modèle de « à dire » (le même que les fiches, sauf un modèle par
    /// mode), puis secours.
    pub fn ask_chain(
        &self,
        services: &[ServiceConfig],
    ) -> Vec<Result<TextEndpoint, EndpointError>> {
        if self.per_mode {
            self.chain(&self.ask_model, self.ask_service.as_ref(), services)
        } else {
            self.cards_chain(services)
        }
    }

    /// Modèle des résumés et des questions, puis secours.
    pub fn recap_chain(
        &self,
        services: &[ServiceConfig],
    ) -> Vec<Result<TextEndpoint, EndpointError>> {
        if self.recap_model.trim().is_empty() {
            self.ask_chain(services)
        } else {
            self.chain(&self.recap_model, self.recap_service.as_ref(), services)
        }
    }

    fn chain(
        &self,
        model: &str,
        service: Option<&String>,
        services: &[ServiceConfig],
    ) -> Vec<Result<TextEndpoint, EndpointError>> {
        let mut chain = vec![text_endpoint(model, service, services)];
        if let Some(backup) = &self.backup_model {
            let same = backup.trim() == model.trim() && self.backup_service.as_ref() == service;
            if !same {
                chain.push(text_endpoint(
                    backup,
                    self.backup_service.as_ref(),
                    services,
                ));
            }
        }
        chain
    }
}

impl TriageConfig {
    /// Serveur local : d3-mini (`llama-server`, 3,6 Go de mémoire graphique).
    pub fn local() -> Self {
        Self {
            enabled: false,
            service: None,
            protocol: TriageProtocol::SystemOne,
            base_url: "http://127.0.0.1:8899/v1".into(),
            model: "d3-mini".into(),
            threshold: 30,
            backup: None,
        }
    }

    /// Passerelle : rien de pré-rempli (adresse, modèle et clé viennent de
    /// l'utilisateur ; seuil à régler pour son modèle).
    pub fn gateway() -> Self {
        Self {
            enabled: false,
            service: None,
            protocol: TriageProtocol::Chat,
            base_url: String::new(),
            model: String::new(),
            threshold: 30,
            backup: None,
        }
    }

    /// Serveur choisi, d'après les services déclarés.
    pub fn endpoint(&self, services: &[ServiceConfig]) -> Result<DecisionEndpoint, EndpointError> {
        resolve(
            self.service.as_ref(),
            self.protocol,
            &self.base_url,
            &self.model,
            self.threshold,
            services,
        )
    }

    /// Secours, s'il y en a un.
    pub fn backup_endpoint(
        &self,
        services: &[ServiceConfig],
    ) -> Option<Result<DecisionEndpoint, EndpointError>> {
        self.backup.as_ref().map(|b| {
            resolve(
                b.service.as_ref(),
                TriageProtocol::SystemOne,
                &b.base_url,
                &b.model,
                b.threshold,
                services,
            )
        })
    }

    /// Serveurs à essayer dans l'ordre : le choix, puis le secours (ceux qui
    /// peuvent servir).
    pub fn chain(&self, services: &[ServiceConfig]) -> Vec<DecisionEndpoint> {
        std::iter::once(self.endpoint(services))
            .chain(self.backup_endpoint(services))
            .filter_map(Result::ok)
            .collect()
    }
}

/// Serveur d'un modèle de décision : celui de son service, sinon `base_url`.
fn resolve(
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

impl Default for TriageConfig {
    fn default() -> Self {
        Self::local()
    }
}

/// Comment distinguer plusieurs interlocuteurs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SpeakerEngine {
    /// Une empreinte de voix par phrase (TitaNet) : presque rien à calculer.
    #[default]
    Light,
    /// Suivi des voix en continu (Nemotron 3 Diarization) : réponses brèves
    /// et répliques qui se chevauchent.
    Precise,
}

/// Texte des phrases traduites montré dans l'historique des sous-titres.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TranslatedView {
    /// Le texte d'origine.
    Original,
    /// La traduction.
    #[default]
    Translated,
    /// Le texte d'origine, puis sa traduction.
    Both,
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
    /// Cohere Nano en direct, réécrit par Cohere à la fin de chaque phrase.
    /// Remplace l'ancien moteur hybride (Nemotron puis Cohere).
    #[serde(alias = "hybrid")]
    Cohere,
}

impl SubtitleEngine {
    /// Moteurs locaux dont il se sert (aucun pour Gemini).
    pub fn local(self) -> &'static [LocalAsr] {
        match self {
            SubtitleEngine::Gemini => &[],
            SubtitleEngine::Nemotron => &[LocalAsr::Nemotron],
            SubtitleEngine::Cohere => &[LocalAsr::Cohere],
        }
    }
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
    pub speaker_engine: SpeakerEngine,
    /// Distinction précise sur la carte graphique (version CUDA), sinon sur
    /// le processeur.
    pub speakers_gpu: bool,
    /// Voie « Moi » active.
    pub mic_enabled: bool,
    /// `node.name` du micro (défaut : source par défaut).
    pub mic: Option<String>,
    pub engine: SubtitleEngine,
    /// Cohere, ou Nemotron, prend le relais quand Gemini échoue, s'il est installé.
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
    /// Historique : texte des phrases traduites à montrer.
    pub translated_view: TranslatedView,
    /// Séance enregistrée : texte des phrases traduites, le résumé et les
    /// questions, ce que l'assistant a proposé.
    #[serde(alias = "export_translated", deserialize_with = "export_text")]
    pub export_text: TranslatedView,
    pub export_recap: bool,
    pub export_assistant: bool,
}

/// L'ancien réglage (`export_translated`) était une case : cochée, la
/// traduction seule ; sinon (aussi le défaut), le nouveau défaut.
fn export_text<'de, D: serde::Deserializer<'de>>(d: D) -> Result<TranslatedView, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Written {
        View(TranslatedView),
        Translated(bool),
    }
    Ok(match Written::deserialize(d)? {
        Written::View(view) => view,
        Written::Translated(true) => TranslatedView::Translated,
        Written::Translated(false) => SubtitlesConfig::default().export_text,
    })
}

impl Default for SubtitlesConfig {
    fn default() -> Self {
        Self {
            app: None,
            speakers: false,
            speaker_engine: SpeakerEngine::Light,
            speakers_gpu: true,
            mic_enabled: true,
            mic: None,
            engine: SubtitleEngine::Gemini,
            fallback: true,
            app_language: Lang::new("fr-FR"),
            mic_language: Lang::new("fr-FR"),
            overlay: true,
            translate: false,
            translate_language: Lang::new("fr"),
            translated_view: TranslatedView::Translated,
            export_text: TranslatedView::Both,
            export_recap: true,
            export_assistant: false,
        }
    }
}

impl AppConfig {
    /// Le micro d'une activité : le sien, sinon le commun ; `None` : celui du
    /// système.
    pub fn mic_of(&self, own: &Option<String>) -> Option<String> {
        own.clone().or_else(|| self.audio.mic.clone())
    }

    /// La sortie d'une activité : la sienne, sinon la commune ; `None` : celle
    /// du système.
    pub fn output_of(&self, own: &Option<String>) -> Option<String> {
        own.clone().or_else(|| self.audio.output.clone())
    }

    /// Anciens réglages de traduction : `zh` et `pt` n'ont plus d'entrée dans
    /// la liste, leur variante dépendant du modèle (essai du 2026-12-16) ; ils
    /// gardent celle que donnait Gemini 3.5 (simplifié, Brésil).
    pub fn split_languages(&mut self) {
        let langs = [
            self.incoming.flow.source_lang.as_mut(),
            self.outgoing.flow.source_lang.as_mut(),
            Some(&mut self.incoming.flow.target_lang),
            Some(&mut self.outgoing.flow.target_lang),
            Some(&mut self.subtitles.translate_language),
        ];
        for lang in langs.into_iter().flatten() {
            match lang.as_str() {
                "zh" => *lang = Lang::new("zh-Hans"),
                "pt" => *lang = Lang::new("pt-BR"),
                _ => {}
            }
        }
    }

    /// Modèle Gemini de la traduction d'un sens.
    pub fn translate_model(&self, side: Side) -> &str {
        match side {
            Side::Incoming => &self.gemini.model,
            Side::Outgoing => &self.gemini.outgoing_model,
        }
    }

    pub fn flow(&self, side: Side) -> &FlowConfig {
        match side {
            Side::Incoming => &self.incoming.flow,
            Side::Outgoing => &self.outgoing.flow,
        }
    }

    /// Sous-titres d'un sens à l'écran.
    pub fn on_screen(&self, side: Side) -> OnScreen {
        match side {
            Side::Incoming => self.incoming.on_screen,
            Side::Outgoing => self.outgoing.on_screen,
        }
    }

    pub fn on_screen_mut(&mut self, side: Side) -> &mut OnScreen {
        match side {
            Side::Incoming => &mut self.incoming.on_screen,
            Side::Outgoing => &mut self.outgoing.on_screen,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Une ligne retirée à la main dans un flux ne fait pas tout perdre.
    #[test]
    fn a_flow_written_in_part_takes_its_side_defaults() {
        let cfg: AppConfig = toml::from_str(
            "[incoming.flow]\nenabled = false\n[outgoing.flow]\nengine = \"local\"\n",
        )
        .unwrap();
        assert!(!cfg.incoming.flow.enabled);
        assert_eq!(cfg.incoming.flow.target_lang, Lang::new("fr"));
        assert_eq!(cfg.outgoing.flow.engine, EngineKind::Local);
        assert!(cfg.outgoing.flow.enabled);
        assert_eq!(cfg.outgoing.flow.target_lang, Lang::new("en"));
    }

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

    /// Le micro ou la sortie d'une activité : le sien, sinon le commun, sinon
    /// celui du système.
    #[test]
    fn own_device_wins_over_the_common_one() {
        let mut cfg = AppConfig::default();
        let own = Some("casque".to_owned());
        assert_eq!(cfg.mic_of(&None), None);
        assert_eq!(cfg.output_of(&None), None);
        cfg.audio.mic = Some("usb".into());
        cfg.audio.output = Some("enceintes".into());
        assert_eq!(cfg.mic_of(&None).as_deref(), Some("usb"));
        assert_eq!(cfg.output_of(&None).as_deref(), Some("enceintes"));
        assert_eq!(cfg.mic_of(&own), own);
        assert_eq!(cfg.output_of(&own), own);
    }

    /// L'ancienne case « Avec la traduction » se lit encore : cochée, elle
    /// reste ; sinon, le nouveau défaut.
    #[test]
    fn the_old_export_choice_is_read() {
        let read = |text: &str| toml::from_str::<SubtitlesConfig>(text).unwrap();
        let old = read("export_translated = true");
        assert_eq!(old.export_text, TranslatedView::Translated);
        let unchecked = read("export_translated = false");
        assert_eq!(unchecked, SubtitlesConfig::default());
        let now = read("export_text = \"original\"");
        assert_eq!(now.export_text, TranslatedView::Original);
        let written = toml::to_string(&now).unwrap();
        assert!(!written.contains("export_translated"));
        assert_eq!(read(&written), now);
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
    fn local_engines_know_some_languages_only() {
        let code = |asr: LocalAsr, lang: &str| asr.language(&Lang::new(lang));
        let (cohere, nemotron) = (LocalAsr::Cohere, LocalAsr::Nemotron);
        assert_eq!(code(cohere, "fr-FR").as_deref(), Some("fr"));
        assert_eq!(code(cohere, "cmn-Hans-CN").as_deref(), Some("zh"));
        assert_eq!(code(cohere, "pt-BR").as_deref(), Some("pt"));
        assert_eq!(code(nemotron, "pt-BR").as_deref(), Some("pt-BR"));
        assert_eq!(code(nemotron, "en-US").as_deref(), Some("en"));
        assert_eq!(code(nemotron, "en-GB").as_deref(), Some("en-GB"));
        assert_eq!(code(nemotron, "es-ES").as_deref(), Some("es-ES"));
        assert_eq!(code(nemotron, "es-419").as_deref(), Some("es"));
        assert_eq!(code(nemotron, "uk-UA").as_deref(), Some("uk"));
        assert_eq!(code(cohere, "uk-UA"), None);
        assert_eq!(code(nemotron, "el-GR"), None);
        assert_eq!(code(nemotron, "yue-Hant-HK"), None);
        assert_eq!(code(nemotron, "auto").as_deref(), Some("auto"));
        assert_eq!(code(cohere, "auto"), None);
    }

    #[test]
    fn old_chinese_and_portuguese_get_their_variant() {
        let mut cfg = AppConfig::default();
        cfg.incoming.flow.target_lang = Lang::new("zh");
        cfg.outgoing.flow.source_lang = Some(Lang::new("pt"));
        cfg.outgoing.flow.target_lang = Lang::new("pt-PT");
        cfg.subtitles.translate_language = Lang::new("pt");
        cfg.split_languages();
        assert_eq!(cfg.incoming.flow.target_lang, Lang::new("zh-Hans"));
        assert_eq!(cfg.outgoing.flow.source_lang, Some(Lang::new("pt-BR")));
        assert_eq!(cfg.outgoing.flow.target_lang, Lang::new("pt-PT"));
        assert_eq!(cfg.subtitles.translate_language, Lang::new("pt-BR"));
    }

    #[test]
    fn incoming_without_voice_keeps_estelle() {
        let old: IncomingConfig = toml::from_str("output = \"casque\"").unwrap();
        assert_eq!(old.local_voice, POCKET_DEFAULT_VOICE);
        assert_eq!(old.output.as_deref(), Some("casque"));
    }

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
        // Fichier d'avant le choix de la voix locale.
        let old: ReaderConfig = toml::from_str("engine = \"local\"").unwrap();
        assert_eq!(old.engine, ReaderEngine::Local);
        assert_eq!(old.local_voice, LocalVoice::Pocket);
        // Fichier d'avant le choix de la langue : français, Estelle.
        assert_eq!(old.language, Lang::new("fr"));
        assert_eq!(old.pocket_voice, POCKET_DEFAULT_VOICE);
        let siwis = ReaderConfig {
            local_voice: LocalVoice::Siwis,
            ..ReaderConfig::default()
        };
        assert_eq!(
            siwis.local_voice.for_language(&siwis.language),
            LocalVoice::Siwis
        );
        let german = ReaderConfig {
            language: Lang::new("de"),
            ..siwis
        };
        assert_eq!(
            german.local_voice.for_language(&german.language),
            LocalVoice::Pocket
        );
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
        // Tri du mode auto (2026-10-22) : désactivé ; serveur local d3-mini au seuil validé.
        assert!(!cfg.assistant.triage.enabled);
        assert_eq!(cfg.assistant.triage, TriageConfig::local());
        assert_eq!(cfg.assistant.triage.threshold, 30);
        // Passerelle : aucun service pré-rempli.
        assert!(TriageConfig::gateway().base_url.is_empty());
        assert!(!TriageConfig::local().base_url.is_empty());
        assert!(cfg.services.is_empty());
        let partial = r#"{"assistant":{"triage":{"enabled":true,"protocol":"chat"}}}"#;
        let cfg: AppConfig = serde_json::from_str(partial).unwrap();
        assert!(cfg.assistant.triage.enabled);
        assert_eq!(cfg.assistant.triage.protocol, TriageProtocol::Chat);
        assert_eq!(cfg.assistant.triage.model, "d3-mini");
    }

    /// Bloc `[assistant.triage]` du fichier de l'utilisateur (2026-10-22), mot pour mot.
    #[test]
    fn the_user_triage_block_still_reads_and_points_at_the_local_server() {
        let text = "[assistant]\nauto = true\n\n[assistant.triage]\nenabled = true\n\
                    protocol = \"systemone\"\nbase_url = \"http://127.0.0.1:8899/v1\"\n\
                    model = \"d3-mini\"\nthreshold = 30\n";
        let cfg: AppConfig = toml::from_str(text).unwrap();
        let t = &cfg.assistant.triage;
        assert!(t.enabled && t.service.is_none());
        assert_eq!(
            t.endpoint(&cfg.services),
            Ok(DecisionEndpoint {
                protocol: TriageProtocol::SystemOne,
                base_url: "http://127.0.0.1:8899/v1".into(),
                model: "d3-mini".into(),
                threshold: 30,
                service: None,
                keyless: false,
            })
        );
        // Aller-retour : rien ne se perd, et les services s'écrivent.
        let mut cfg = cfg;
        cfg.services.push(ServiceConfig {
            id: "s1".into(),
            name: "Passerelle".into(),
            protocol: TriageProtocol::Chat,
            base_url: "https://passerelle.exemple/v1".into(),
            models: vec![
                ServiceModel {
                    id: "decision".into(),
                    capability: Capability::Decision,
                    ..ServiceModel::default()
                },
                ServiceModel {
                    id: "texte-2512".into(),
                    capability: Capability::Text,
                    aliases: vec!["texte-latest".into()],
                    ..ServiceModel::default()
                },
                ServiceModel {
                    id: "ecoute".into(),
                    capability: Capability::Transcription,
                    ..ServiceModel::default()
                },
                ServiceModel {
                    id: "voix".into(),
                    capability: Capability::Speech,
                    voices: vec!["ff_siwis".into(), "fr-FR-Soleil".into()],
                    ..ServiceModel::default()
                },
                ServiceModel {
                    id: "grand-2604".into(),
                    refused: true,
                    error: "abonnement ou crédit requis : You need a subscription".into(),
                    ..ServiceModel::default()
                },
            ],
            keyless: false,
        });
        let back: AppConfig = toml::from_str(&toml::to_string(&cfg).unwrap()).unwrap();
        assert_eq!(back, cfg);
        // Un champ inconnu (écrit par une version plus récente) est ignoré.
        let newer: ServiceModel =
            toml::from_str("id = \"m\"\ncapability = \"text\"\nplus_tard = 1\n").unwrap();
        assert_eq!(
            (newer.id.as_str(), newer.capability),
            ("m", Capability::Text)
        );
        // Un genre inconnu aussi : le modèle reste, à réessayer.
        let later: ServiceModel = toml::from_str("id = \"m\"\ncapability = \"vision\"\n").unwrap();
        assert_eq!(later.capability, Capability::Unknown);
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
    fn text_chains_mix_gemini_and_services() {
        let services = vec![
            ServiceConfig {
                id: "m1".into(),
                name: "Mistral".into(),
                protocol: TriageProtocol::Chat,
                base_url: " https://api.mistral.ai/v1 ".into(),
                ..ServiceConfig::default()
            },
            ServiceConfig {
                id: "d1".into(),
                name: "Local".into(),
                protocol: TriageProtocol::SystemOne,
                ..ServiceConfig::default()
            },
        ];
        let gemini = |m: &str| {
            Ok(TextEndpoint {
                model: m.into(),
                service: None,
            })
        };
        let mistral = |m: &str| {
            Ok(TextEndpoint {
                model: m.into(),
                service: Some(TextService {
                    id: "m1".into(),
                    name: "Mistral".into(),
                    protocol: TriageProtocol::Chat,
                    base_url: "https://api.mistral.ai/v1".into(),
                    keyless: false,
                }),
            })
        };
        // Par défaut : Gemini seul, le même pour les deux modes.
        let mut a = AssistantConfig::default();
        assert_eq!(a.cards_chain(&services), [gemini("gemini-3.5-flash-lite")]);
        assert_eq!(a.ask_chain(&services), a.cards_chain(&services));
        // Mistral, secours chez Google.
        a.model = "ministral-14b-2512".into();
        a.service = Some("m1".into());
        a.backup_model = Some("gemini-3.5-flash-lite".into());
        assert_eq!(
            a.cards_chain(&services),
            [
                mistral("ministral-14b-2512"),
                gemini("gemini-3.5-flash-lite")
            ]
        );
        assert_eq!(
            a.cards_chain(&services)[0].as_ref().unwrap().label(),
            "ministral-14b-2512 · Mistral"
        );
        // Même nom chez Google : un autre modèle, gardé comme secours.
        a.backup_model = Some("ministral-14b-2512".into());
        assert_eq!(a.cards_chain(&services).len(), 2);
        a.backup_service = Some("m1".into());
        assert_eq!(a.cards_chain(&services), [mistral("ministral-14b-2512")]);
        // Un modèle par mode : « à dire » à part, même secours.
        a.backup_model = Some("gemini-3.5-flash-lite".into());
        a.backup_service = None;
        a.per_mode = true;
        a.ask_model = "ministral-8b-2512".into();
        a.ask_service = Some("m1".into());
        assert_eq!(
            a.ask_chain(&services),
            [
                mistral("ministral-8b-2512"),
                gemini("gemini-3.5-flash-lite")
            ]
        );
        assert_eq!(a.cards_chain(&services)[0], mistral("ministral-14b-2512"));
        // Résumés et questions : comme « à dire », ou un modèle à part.
        assert_eq!(a.recap_chain(&services), a.ask_chain(&services));
        a.recap_model = "gemini-3.8-flash".into();
        assert_eq!(
            a.recap_chain(&services),
            [gemini("gemini-3.8-flash"), gemini("gemini-3.5-flash-lite")]
        );
        // Service retiré, serveur System One, modèle vide.
        assert_eq!(
            text_endpoint("x", Some(&"parti".into()), &services),
            Err(EndpointError::ServiceGone("parti".into()))
        );
        assert_eq!(
            text_endpoint("x", Some(&"d1".into()), &services),
            Err(EndpointError::NotText("Local".into()))
        );
        assert_eq!(
            text_endpoint(" ", None, &services),
            Err(EndpointError::Incomplete)
        );
        // Ancienne configuration (sans les nouveaux champs) : rien ne change.
        let old: AssistantConfig =
            toml::from_str("model = \"gemini-3.5-flash-lite\"\nbackup_model = \"g2\"\n").unwrap();
        assert_eq!(
            old.cards_chain(&[]),
            [gemini("gemini-3.5-flash-lite"), gemini("g2")]
        );
    }

    #[test]
    fn a_triage_on_a_service_uses_its_address_and_keeps_a_removed_one() {
        let services = vec![ServiceConfig {
            id: "s1".into(),
            name: "Passerelle".into(),
            protocol: TriageProtocol::Chat,
            base_url: "https://passerelle.exemple/v1".into(),
            models: Vec::new(),
            keyless: false,
        }];
        let t = TriageConfig {
            enabled: true,
            service: Some("s1".into()),
            model: "decision".into(),
            threshold: 20,
            ..TriageConfig::local()
        };
        let ep = t.endpoint(&services).unwrap();
        assert_eq!(
            (ep.protocol, ep.base_url.as_str(), ep.service.as_deref()),
            (
                TriageProtocol::Chat,
                "https://passerelle.exemple/v1",
                Some("s1")
            )
        );
        assert_eq!(
            t.endpoint(&[]),
            Err(EndpointError::ServiceGone("s1".into()))
        );
        // Son identifiant ne dirait rien à personne.
        let gone = EndpointError::ServiceGone("s18f3a".into()).to_string();
        assert!(!gone.contains("s18f3a"), "{gone}");
        let no_model = TriageConfig {
            model: " ".into(),
            ..t.clone()
        };
        assert_eq!(no_model.endpoint(&services), Err(EndpointError::Incomplete));
        assert_eq!(
            TriageConfig::gateway().endpoint(&[]),
            Err(EndpointError::Incomplete)
        );
        // Secours : le serveur local ; chaîne dans l'ordre, sans ce qui ne peut pas servir.
        let with_backup = TriageConfig {
            model: "decision".into(),
            backup: Some(DecisionRef {
                service: None,
                base_url: "http://127.0.0.1:8899/v1".into(),
                model: "d3-mini".into(),
                threshold: 30,
            }),
            ..t
        };
        let chain = with_backup.chain(&services);
        assert_eq!(
            chain.iter().map(|e| e.model.as_str()).collect::<Vec<_>>(),
            ["decision", "d3-mini"]
        );
        assert_eq!(chain[1].protocol, TriageProtocol::SystemOne);
        assert_eq!((chain[0].threshold, chain[1].threshold), (20, 30));
        // Service du choix retiré : le secours seul.
        assert_eq!(with_backup.chain(&[]).len(), 1);
    }

    #[test]
    fn older_gemini_section_keeps_its_model_and_gets_tts_defaults() {
        // Configuration d'avant le choix des modèles : seul `model` existait.
        let old = r#"{"gemini":{"model":"gemini-9.9-live-translate"}}"#;
        let cfg: AppConfig = serde_json::from_str(old).unwrap();
        assert_eq!(cfg.gemini.model, "gemini-9.9-live-translate");
        // Le modèle, alors commun, est repris par chaque traduction.
        assert_eq!(cfg.gemini.outgoing_model, "gemini-9.9-live-translate");
        assert_eq!(cfg.gemini.subtitles_model, "gemini-9.9-live-translate");
        assert_eq!(cfg.gemini.tts_models, GeminiConfig::default().tts_models);
    }

    #[test]
    fn each_translation_keeps_its_own_model() {
        let mut cfg = AppConfig::default();
        cfg.gemini.outgoing_model = "gemini-4-live-translate".into();
        cfg.gemini.subtitles_model = "gemini-9.9-live-translate".into();
        let back: AppConfig = serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
        assert_eq!(back, cfg);
        assert_eq!(
            back.translate_model(Side::Incoming),
            DEFAULT_TRANSLATE_MODEL
        );
        assert_eq!(
            back.translate_model(Side::Outgoing),
            "gemini-4-live-translate"
        );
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
        // Ma voix à l'écran : absente des anciens fichiers, Non par défaut.
        assert_eq!(cfg.on_screen(Side::Outgoing), OnScreen::Off);

        let back: AppConfig = serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
        assert_eq!(back, cfg);

        let text = "[outgoing]\non_screen = \"with_original\"\n";
        let mut cfg: AppConfig = toml::from_str(text).unwrap();
        assert_eq!(cfg.on_screen(Side::Outgoing), OnScreen::WithOriginal);
        assert_eq!(cfg.on_screen(Side::Incoming), OnScreen::Off);
        *cfg.on_screen_mut(Side::Incoming) = OnScreen::Translation;
        assert_eq!(cfg.incoming.on_screen, OnScreen::Translation);
    }

    #[test]
    fn former_hybrid_subtitles_use_cohere() {
        let old = r#"{"subtitles":{"engine":"hybrid"}}"#;
        let cfg: AppConfig = serde_json::from_str(old).unwrap();
        assert_eq!(cfg.subtitles.engine, SubtitleEngine::Cohere);
        let back = serde_json::to_string(&cfg.subtitles).unwrap();
        assert!(back.contains(r#""engine":"cohere""#), "{back}");
    }

    #[test]
    fn binary_app_selector_is_no_longer_accepted() {
        // Jamais apparié (seul `application.name` est relevé) : refusé à la
        // lecture plutôt que de capturer en silence.
        let old = r#"{"incoming":{"app":{"binary":"firefox"}}}"#;
        assert!(serde_json::from_str::<AppConfig>(old).is_err());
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
