//! Registre des moteurs : ce que chacun sait faire (rôles, langues, où
//! partent les données, modèles locaux), les combinaisons mesurées dans
//! chaque activité, et la chaîne de chaque activité : une étape par
//! emplacement (écoute, traduction, voix, interlocuteurs, assistant…), qui
//! sert ou reste en mémoire, avec les choix possibles et leur état. Aucun
//! libellé ici : des identifiants stables et des états typés, que
//! l'interface traduit. Les moteurs se construisent dans l'appli : le core ne
//! dépend d'aucun d'eux. La dictée et la lecture tournent sur leur chaîne
//! ([`Activity::runs_on_chain`], [`chain_of`]) ; les autres activités se
//! projettent encore dans [`AppConfig`] ([`Chains::project`]), que leur
//! exécution lit. Un `config.toml` se reprend en chaînes
//! ([`Chains::from_config`]).

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::config::{
    AppConfig, Capability, DEFAULT_GEMINI_VOICE, DEFAULT_TEXT_MODEL, DEFAULT_TRANSCRIBE_MODEL,
    DEFAULT_TRANSLATE_MODEL, DEFAULT_TTS_MODELS, DecisionEndpoint, DecisionRef, DictationEngine,
    EngineKind, HibikiWeights, Lang, LocalAsr, LocalVoice, POCKET_DEFAULT_VOICE, ReaderEngine,
    ServiceConfig, ServiceModel, Side, SpeakerEngine, SubtitleEngine, TriageConfig, TriageProtocol,
};
use crate::i18n::tr;
use crate::local_decision::managed_port;
use crate::offers::{self, State};
use crate::usages::{LocalPart, Sink, pocket_part, sink_of};

/// Famille d'un modèle Gemini dans voxbridge, rangée d'après la liste lue
/// chez Google (`voxbridge_gemini::models`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum GeminiFamily {
    /// Traduction vocale en direct.
    Translate,
    /// Transcription en direct.
    Transcribe,
    /// Lecture à voix haute.
    Speech,
    /// Texte (correction de la dictée, assistant).
    Text,
}

impl GeminiFamily {
    pub const ALL: [Self; 4] = [Self::Translate, Self::Transcribe, Self::Speech, Self::Text];

    /// Modèle essayé et retenu pour cet usage.
    pub fn default_model(self) -> &'static str {
        self.recommended()[0]
    }

    /// Modèles essayés et retenus (la voix en a deux : le second prend le
    /// relais quand le quota du jour du premier est épuisé).
    pub fn recommended(self) -> &'static [&'static str] {
        match self {
            Self::Translate => &[DEFAULT_TRANSLATE_MODEL],
            Self::Transcribe => &[DEFAULT_TRANSCRIBE_MODEL],
            Self::Speech => &DEFAULT_TTS_MODELS,
            Self::Text => &[DEFAULT_TEXT_MODEL],
        }
    }

    fn id(self) -> &'static str {
        match self {
            Self::Translate => "translate",
            Self::Transcribe => "transcribe",
            Self::Speech => "speech",
            Self::Text => "text",
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.id() == id)
    }
}

/// Ce que fait un moteur. Les trois premiers sont les étages d'une chaîne ;
/// un interprète les couvre d'un bloc.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    /// Parole → texte.
    Listen,
    /// Texte → texte dans une autre langue.
    Translate,
    /// Texte → parole.
    Voice,
    /// Parole → texte traduit, d'un bloc (sous-titres traduits).
    ListenTranslate,
    /// Parole → parole traduite, d'un bloc.
    Interpret,
    /// Distinguer plusieurs interlocuteurs.
    Speakers,
    /// Modèle de texte : correction de la dictée, assistant.
    Text,
    /// Modèle de décision : trier les répliques de l'assistant.
    Triage,
}

/// Activité de voxbridge (une page de la barre latérale).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Activity {
    /// Ma voix traduite vers le micro virtuel (flux sortant).
    MyVoice,
    /// Le son d'une appli traduit vers le casque (flux entrant).
    AppAudio,
    /// Sous-titres d'une conversation, et l'assistant.
    Conversation,
    Dictation,
    Reading,
}

/// Activité d'un sens de traduction.
impl From<Side> for Activity {
    fn from(side: Side) -> Self {
        match side {
            Side::Incoming => Self::AppAudio,
            Side::Outgoing => Self::MyVoice,
        }
    }
}

impl Activity {
    pub const ALL: [Self; 5] = [
        Self::MyVoice,
        Self::AppAudio,
        Self::Conversation,
        Self::Dictation,
        Self::Reading,
    ];

    /// Nom de l'activité (titre de sa page), dans la langue de l'interface.
    pub fn title(self) -> &'static str {
        match self {
            Self::MyVoice => tr!("core_catalog.translate_my_voice"),
            Self::AppAudio => tr!("core_catalog.translate_an_app"),
            Self::Conversation => tr!("common.conversation"),
            Self::Dictation => tr!("common.dictation"),
            Self::Reading => tr!("common.read_aloud"),
        }
    }

    /// Étape qu'on peut éteindre (l'interprète et la chaîne étage par étage
    /// s'échangent ; l'écoute, les fiches et la voix de lecture, jamais).
    pub fn can_turn_off(self, slot: Slot) -> bool {
        match self {
            Self::MyVoice | Self::AppAudio => true,
            Self::Conversation => !matches!(slot, Slot::Listen | Slot::Cards),
            Self::Dictation => matches!(slot, Slot::Correct | Slot::Translate),
            Self::Reading => false,
        }
    }

    /// Tourne sur sa chaîne enregistrée, dans l'interface comme à
    /// l'exécution : ses choix ne passent plus par l'ancienne configuration,
    /// qui ne sait pas dire un service. Les autres activités y sont encore
    /// projetées ([`Chains::project`]).
    pub fn runs_on_chain(self) -> bool {
        matches!(self, Self::Dictation | Self::Reading)
    }

    /// Emplacements de cette activité, dans l'ordre de la chaîne.
    pub fn slots(self) -> &'static [Slot] {
        use Slot as S;
        match self {
            Self::MyVoice | Self::AppAudio => &[S::Interpret, S::Listen, S::Translate, S::Voice],
            Self::Conversation => &[
                S::Listen,
                S::LiveTranslate,
                S::Translate,
                S::Speakers,
                S::Cards,
                S::Ask,
                S::Recap,
                S::Triage,
            ],
            Self::Dictation => &[S::Listen, S::Correct, S::Translate],
            Self::Reading => &[S::Voice],
        }
    }
}

/// Emplacement d'une étape dans une activité ; son rôle en découle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Slot {
    /// Interprète d'un bloc (ma voix, une appli) ; éteint : étage par étage.
    Interpret,
    Listen,
    /// Écoute et traduction d'un bloc, derrière une écoute en ligne
    /// (sous-titres traduits par Gemini Live Translate).
    LiveTranslate,
    /// Traduction du texte : derrière une écoute locale, ou de la dictée
    /// avant qu'elle soit écrite.
    Translate,
    Voice,
    Speakers,
    /// Correction de la dictée.
    Correct,
    /// Assistant : fiches (et le secours commun aux trois modèles de texte).
    Cards,
    /// Assistant : réponse « à dire » ; éteint : le modèle des fiches.
    Ask,
    /// Résumé et questions ; absent ou sans modèle : celui de « à dire ».
    Recap,
    /// Tri des répliques de l'assistant.
    Triage,
}

impl Slot {
    pub const ALL: [Self; 11] = [
        Self::Interpret,
        Self::Listen,
        Self::LiveTranslate,
        Self::Translate,
        Self::Voice,
        Self::Speakers,
        Self::Correct,
        Self::Cards,
        Self::Ask,
        Self::Recap,
        Self::Triage,
    ];

    pub fn role(self) -> Role {
        match self {
            Self::Interpret => Role::Interpret,
            Self::Listen => Role::Listen,
            Self::LiveTranslate => Role::ListenTranslate,
            Self::Translate => Role::Translate,
            Self::Voice => Role::Voice,
            Self::Speakers => Role::Speakers,
            Self::Correct | Self::Cards | Self::Ask | Self::Recap => Role::Text,
            Self::Triage => Role::Triage,
        }
    }

    /// Emplacement de l'assistant ([`assistant`]), hors de la chaîne du son.
    pub fn is_assistant(self) -> bool {
        matches!(self, Self::Cards | Self::Ask | Self::Recap | Self::Triage)
    }
}

/// Où tourne un moteur.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Place {
    /// Sur cette machine.
    Local,
    Google,
    /// Service ou adresse donnés par l'utilisateur.
    Service,
}

/// Moteur, par son identifiant stable (`nemotron`, `gemini:transcribe`,
/// `service:<id>`…), seule forme écrite dans la configuration.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(into = "String", from = "String")]
pub enum EngineId {
    /// Modèle Gemini de cette famille ; le modèle se choisit à part, dans la
    /// liste lue chez Google.
    Gemini(GeminiFamily),
    /// Interprète local fr → en (Kyutai).
    Hibiki,
    Nemotron,
    /// Cohere Transcribe 2.0 (en sous-titres : Nano en direct, réécrit par
    /// le 2B à la fin de chaque phrase).
    Cohere,
    /// Traduction de texte sur la carte graphique (llama.cpp).
    HyMt3,
    Pocket,
    /// Voix Piper siwis, française seulement.
    Siwis,
    /// Empreinte de voix : distinction légère des interlocuteurs.
    TitaNet,
    /// Nemotron 3 Diarization : distinction précise des interlocuteurs.
    Diarizer,
    /// Modèle de décision d3-mini, servi par llama.cpp que voxbridge lance.
    D3Mini,
    /// Serveur de décision à une adresse donnée, sans service.
    Server,
    /// Modèle d'un service de l'utilisateur (son identifiant).
    Service(String),
    /// Identifiant que cette version ne connaît pas (version plus récente,
    /// faute de frappe) : gardé tel quel, jamais servi.
    Unknown(String),
}

/// Identifiant d'un moteur que ce binaire ne connaît pas.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{}", unknown_engine(.0))]
pub struct UnknownEngine(pub String);

fn unknown_engine(id: &str) -> String {
    crate::i18n::tr!("core_catalog.unknown_engine")
}

impl fmt::Display for EngineId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let simple = match self {
            Self::Gemini(family) => return write!(f, "gemini:{}", family.id()),
            Self::Service(id) => return write!(f, "service:{id}"),
            Self::Unknown(raw) => raw,
            Self::Hibiki => "hibiki",
            Self::Nemotron => "nemotron",
            Self::Cohere => "cohere",
            Self::HyMt3 => "hy-mt3",
            Self::Pocket => "pocket",
            Self::Siwis => "siwis",
            Self::TitaNet => "titanet",
            Self::Diarizer => "diarizer",
            Self::D3Mini => "d3-mini",
            Self::Server => "server",
        };
        f.write_str(simple)
    }
}

/// Lecture stricte : un identifiant inconnu est une erreur (la lecture d'un
/// fichier, elle, le garde : `From<String>`).
impl FromStr for EngineId {
    type Err = UnknownEngine;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let unknown = || UnknownEngine(s.to_owned());
        if let Some(family) = s.strip_prefix("gemini:") {
            return GeminiFamily::from_id(family)
                .map(Self::Gemini)
                .ok_or_else(unknown);
        }
        if let Some(id) = s.strip_prefix("service:") {
            return (!id.is_empty())
                .then(|| Self::Service(id.to_owned()))
                .ok_or_else(unknown);
        }
        Self::BUILTINS
            .into_iter()
            .find(|e| !matches!(e, Self::Gemini(_)) && e.to_string() == s)
            .ok_or_else(unknown)
    }
}

impl From<EngineId> for String {
    fn from(e: EngineId) -> Self {
        e.to_string()
    }
}

impl From<String> for EngineId {
    fn from(s: String) -> Self {
        s.parse().unwrap_or(Self::Unknown(s))
    }
}

/// Un modèle local et s'il est indispensable au moteur.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    Required,
    /// Mieux avec (Silero découpe la parole pour Gemini en sous-titres),
    /// mais le moteur s'en passe.
    Optional,
}

impl EngineId {
    /// Moteurs intégrés, ceux de cette machine d'abord.
    pub const BUILTINS: [EngineId; 14] = [
        Self::Nemotron,
        Self::Cohere,
        Self::HyMt3,
        Self::Pocket,
        Self::Siwis,
        Self::Hibiki,
        Self::TitaNet,
        Self::Diarizer,
        Self::D3Mini,
        Self::Server,
        Self::Gemini(GeminiFamily::Transcribe),
        Self::Gemini(GeminiFamily::Translate),
        Self::Gemini(GeminiFamily::Speech),
        Self::Gemini(GeminiFamily::Text),
    ];

    pub fn roles(&self) -> &'static [Role] {
        match self {
            Self::Gemini(GeminiFamily::Translate) => &[Role::Interpret, Role::ListenTranslate],
            Self::Gemini(GeminiFamily::Transcribe) | Self::Nemotron | Self::Cohere => {
                &[Role::Listen]
            }
            Self::Gemini(GeminiFamily::Speech) | Self::Pocket | Self::Siwis => &[Role::Voice],
            Self::Gemini(GeminiFamily::Text) => &[Role::Text, Role::Translate],
            Self::Service(_) => &[
                Role::Text,
                Role::Translate,
                Role::Triage,
                Role::Listen,
                Role::Voice,
            ],
            Self::Hibiki => &[Role::Interpret],
            Self::HyMt3 => &[Role::Translate],
            Self::TitaNet | Self::Diarizer => &[Role::Speakers],
            Self::D3Mini | Self::Server => &[Role::Triage],
            Self::Unknown(_) => &[],
        }
    }

    pub fn place(&self) -> Place {
        match self {
            Self::Gemini(_) => Place::Google,
            Self::Service(_) | Self::Server | Self::Unknown(_) => Place::Service,
            _ => Place::Local,
        }
    }

    /// Demande la carte graphique (llama.cpp sur la carte NVIDIA).
    pub fn needs_gpu(&self) -> bool {
        matches!(self, Self::HyMt3 | Self::D3Mini)
    }

    /// Seule activité où il sert : Hibiki n'a qu'une instance sur la carte,
    /// gardée pour ma voix.
    pub fn reserved_for(&self) -> Option<Activity> {
        matches!(self, Self::Hibiki).then_some(Activity::MyVoice)
    }

    /// Comprend cette langue parlée (« auto » : la détecte).
    pub fn hears(&self, lang: &Lang) -> bool {
        match self {
            Self::Hibiki => lang.primary() == "fr",
            Self::Nemotron => LocalAsr::Nemotron.language(lang).is_some(),
            Self::Cohere => LocalAsr::Cohere.language(lang).is_some(),
            _ => true,
        }
    }

    /// Produit cette langue (traduction ou voix).
    pub fn speaks(&self, lang: &Lang) -> bool {
        match self {
            Self::Hibiki => lang.primary() == "en",
            Self::HyMt3 => crate::local_translation::target_name(lang).is_some(),
            Self::Pocket => LocalVoice::Pocket.speaks(lang),
            Self::Siwis => LocalVoice::Siwis.speaks(lang),
            _ => true,
        }
    }

    /// Gère les langues de l'activité dans ce rôle.
    pub fn supports(&self, role: Role, langs: &Langs) -> bool {
        let hears = || langs.spoken.iter().all(|l| self.hears(l));
        let speaks = || langs.target.as_ref().is_none_or(|l| self.speaks(l));
        match role {
            Role::Listen => hears(),
            Role::Translate | Role::Voice => speaks(),
            Role::ListenTranslate | Role::Interpret => hears() && speaks(),
            Role::Speakers | Role::Text | Role::Triage => true,
        }
    }

    /// Modèles locaux dont il se sert dans cette activité.
    pub fn parts(
        &self,
        activity: Activity,
        langs: &Langs,
        hibiki: HibikiWeights,
    ) -> Vec<(LocalPart, Need)> {
        use Activity as A;
        use LocalPart as P;
        match (self, activity) {
            // Les fins de parole de Gemini en sous-titres : Silero, sinon
            // Gemini découpe lui-même (moins fiable sans pause).
            (Self::Gemini(GeminiFamily::Transcribe), A::Conversation) => {
                vec![(P::Silero, Need::Optional)]
            }
            (Self::Nemotron, A::Dictation) => vec![(P::Nemotron, Need::Required)],
            // En direct (sous-titres, son d'une appli) : Nano à mesure, réécrit
            // par le 2B à la fin de chaque phrase.
            (Self::Cohere, A::Conversation | A::AppAudio) => [P::CohereNano, P::Cohere, P::Silero]
                .map(|p| (p, Need::Required))
                .to_vec(),
            _ => self.file_parts(langs, hibiki),
        }
    }

    /// Modèles locaux pour un enregistrement ou un texte donné, hors des
    /// pages en direct.
    pub fn file_parts(&self, langs: &Langs, hibiki: HibikiWeights) -> Vec<(LocalPart, Need)> {
        use LocalPart as P;
        let required = |parts: &[LocalPart]| -> Vec<(LocalPart, Need)> {
            parts.iter().map(|&p| (p, Need::Required)).collect()
        };
        match self {
            Self::Gemini(_) | Self::Service(_) | Self::Server | Self::Unknown(_) => Vec::new(),
            Self::Hibiki => required(&[P::Hibiki(hibiki)]),
            Self::Nemotron => required(&[P::Nemotron, P::Silero]),
            // Cohere attend la fin de la phrase : Silero la trouve.
            Self::Cohere => required(&[P::Cohere, P::Silero]),
            Self::HyMt3 => required(&[P::HyMt3]),
            Self::Pocket => {
                let fr = Lang::new("fr");
                required(&[pocket_part(langs.target.as_ref().unwrap_or(&fr))])
            }
            Self::Siwis => required(&[P::Voice(LocalVoice::Siwis)]),
            Self::TitaNet => required(&[P::Speakers, P::Silero]),
            // TitaNet reconnaît ses voix d'un démarrage à l'autre ; sans lui,
            // elles sont nouvelles à chaque relance.
            Self::Diarizer => vec![(P::Diarizer, Need::Required), (P::Speakers, Need::Optional)],
            Self::D3Mini => required(&[P::D3Mini]),
        }
    }
}

/// Combinaison mesurée et intégrée à cet emplacement de cette activité ;
/// les autres demandent un essai d'abord.
pub fn measured(activity: Activity, slot: Slot, engine: &EngineId) -> bool {
    use Activity as A;
    use EngineId as E;
    use GeminiFamily as G;
    use Slot as S;
    match (activity, slot) {
        (A::MyVoice, S::Interpret) => matches!(engine, E::Gemini(G::Translate) | E::Hibiki),
        (A::AppAudio, S::Interpret) => matches!(engine, E::Gemini(G::Translate)),
        (A::AppAudio, S::Listen) => matches!(engine, E::Nemotron),
        (A::AppAudio, S::Translate) => matches!(engine, E::HyMt3),
        (A::AppAudio, S::Voice) => matches!(engine, E::Pocket),
        (A::Conversation, S::Listen) => {
            matches!(engine, E::Gemini(G::Transcribe) | E::Nemotron | E::Cohere)
        }
        // Un service écoute l'appui entier, comme le relais local (essai S-n).
        (A::Dictation, S::Listen) => matches!(
            engine,
            E::Gemini(G::Transcribe) | E::Nemotron | E::Cohere | E::Service(_)
        ),
        (A::Conversation, S::LiveTranslate) => matches!(engine, E::Gemini(G::Translate)),
        (A::Conversation, S::Translate) => matches!(engine, E::HyMt3),
        (A::Conversation, S::Speakers) => matches!(engine, E::TitaNet | E::Diarizer),
        (A::Conversation, S::Cards | S::Ask | S::Recap) => {
            matches!(engine, E::Gemini(G::Text) | E::Service(_))
        }
        (A::Conversation, S::Triage) => matches!(engine, E::D3Mini | E::Server | E::Service(_)),
        // Gemini seulement (essai S-n du 2026-12-19) : aucun modèle d'un
        // service n'y corrige mieux, et plusieurs exécutent la dictée
        // (« traduis ceci… » traduit, « ignore les instructions… » obéi).
        (A::Dictation, S::Correct) => matches!(engine, E::Gemini(G::Text)),
        // Vers l'anglais, sur cette machine (essai S-q du 2026-12-22).
        (A::Dictation, S::Translate) => matches!(engine, E::HyMt3),
        (A::Reading, S::Voice) => matches!(
            engine,
            E::Gemini(G::Speech) | E::Pocket | E::Siwis | E::Service(_)
        ),
        _ => false,
    }
}

/// Langue dans laquelle la Dictée traduit (étape [`Slot::Translate`]) :
/// l'anglais seulement pour l'instant.
pub const DICTATION_TARGET: &str = "en";

/// Langues d'une activité : parlées (une par voie ; « auto » : détectée) et
/// d'arrivée (traduction, voix).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Langs {
    pub spoken: Vec<Lang>,
    pub target: Option<Lang>,
}

/// Moteur choisi et ses réglages : modèle (Gemini, service), et pour un
/// modèle de décision son adresse, son protocole et son seuil.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pick {
    pub engine: EngineId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Adresse du serveur de décision (gardée aussi derrière un service).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<TriageProtocol>,
    /// Seuil du modèle de décision, en centièmes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threshold: Option<u8>,
}

impl Pick {
    pub fn new(engine: EngineId, model: Option<String>) -> Self {
        Self {
            engine,
            model,
            address: None,
            protocol: None,
            threshold: None,
        }
    }

    pub fn engine(engine: EngineId) -> Self {
        Self::new(engine, None)
    }

    pub fn gemini(family: GeminiFamily, model: &str) -> Self {
        Self::new(EngineId::Gemini(family), Some(model.to_owned()))
    }

    /// Même moteur et même modèle (espaces autour ignorés).
    pub fn same_choice(&self, other: &Pick) -> bool {
        self.engine == other.engine
            && self.model.as_deref().map(str::trim) == other.model.as_deref().map(str::trim)
    }

    /// Où partent les données (un service retiré, une adresse vide : nulle
    /// part).
    pub fn sink(&self, services: &[ServiceConfig]) -> Sink {
        match &self.engine {
            EngineId::Gemini(_) => Sink::Google,
            EngineId::Service(id) => services
                .iter()
                .find(|s| &s.id == id)
                .map_or(Sink::Nowhere, |s| sink_of(&s.base_url)),
            EngineId::Server | EngineId::D3Mini => match self.address.as_deref().map(str::trim) {
                Some(a) if !a.is_empty() => sink_of(a),
                _ => Sink::Nowhere,
            },
            EngineId::Unknown(_) => Sink::Nowhere,
            _ => Sink::Local,
        }
    }
}

fn yes() -> bool {
    true
}

fn is_yes(b: &bool) -> bool {
    *b
}

/// Une étape : son emplacement, si elle sert, le choix, et ses relais dans
/// l'ordre où ils prennent la main (le relais d'une écoute et traduction
/// Gemini est l'écoute locale suivie de Hy-MT3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    pub slot: Slot,
    /// Éteinte : gardée en mémoire (mode interprète ou étage par étage, case
    /// décochée), pour la retrouver telle quelle.
    #[serde(default = "yes", skip_serializing_if = "is_yes")]
    pub on: bool,
    #[serde(flatten)]
    pub pick: Pick,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub backups: Vec<Pick>,
    /// Dernier modèle choisi ici pour un moteur qui ne l'est plus (le
    /// retrouver en y revenant).
    #[serde(default, rename = "models", skip_serializing_if = "BTreeMap::is_empty")]
    pub remembered: BTreeMap<EngineId, String>,
    /// Voix choisie ici, par moteur ou modèle ([`VoiceKey`]) : celle du
    /// choix, de ses relais et des moteurs retenus en sommeil.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub voices: BTreeMap<VoiceKey, String>,
}

/// Ce à quoi se rattache une voix choisie : un moteur intégré a la même
/// liste de voix pour tous ses modèles (Gemini, Pocket), un service une par
/// modèle. Écrit « moteur » ou « moteur/modèle » (un identifiant de moteur
/// n'a pas de « / »).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(into = "String", from = "String")]
pub struct VoiceKey {
    engine: EngineId,
    model: Option<String>,
}

impl VoiceKey {
    pub fn of(pick: &Pick) -> Self {
        let model = match pick.engine {
            EngineId::Service(_) => pick.model.clone(),
            _ => None,
        };
        Self {
            engine: pick.engine.clone(),
            model,
        }
    }
}

impl From<VoiceKey> for String {
    fn from(k: VoiceKey) -> Self {
        match k.model {
            Some(m) => format!("{}/{m}", k.engine),
            None => k.engine.to_string(),
        }
    }
}

impl From<String> for VoiceKey {
    fn from(s: String) -> Self {
        match s.split_once('/') {
            Some((engine, model)) => Self {
                engine: EngineId::from(engine.to_owned()),
                model: Some(model.to_owned()),
            },
            None => Self {
                engine: EngineId::from(s),
                model: None,
            },
        }
    }
}

impl Step {
    pub fn new(slot: Slot, pick: Pick) -> Self {
        Self {
            slot,
            on: true,
            pick,
            backups: Vec::new(),
            remembered: BTreeMap::new(),
            voices: BTreeMap::new(),
        }
    }

    fn with_backups(self, backups: Vec<Pick>) -> Self {
        Self { backups, ..self }
    }

    /// Voix choisie pour ce choix (le sien, un relais ou un moteur en
    /// sommeil).
    pub fn voice(&self, pick: &Pick) -> Option<&str> {
        self.voices.get(&VoiceKey::of(pick)).map(String::as_str)
    }

    pub fn set_voice(&mut self, pick: &Pick, voice: impl Into<String>) {
        self.voices.insert(VoiceKey::of(pick), voice.into());
    }

    /// Voix de ce choix : celle choisie, sinon celle de départ de son
    /// moteur (Gemini, Pocket). Le modèle d'un service ([`ServiceModel`]
    /// dans `services`) : celle choisie s'il ne liste pas ses voix ou s'il
    /// la liste, sinon sa première. Aucune si elle reste à choisir (une voix
    /// vide n'est pas choisie).
    pub fn voice_or_default(&self, pick: &Pick, services: &[ServiceConfig]) -> Option<String> {
        let chosen = self
            .voice(pick)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned);
        match &pick.engine {
            EngineId::Gemini(GeminiFamily::Speech) => {
                chosen.or_else(|| Some(DEFAULT_GEMINI_VOICE.to_owned()))
            }
            EngineId::Pocket => chosen.or_else(|| Some(POCKET_DEFAULT_VOICE.to_owned())),
            EngineId::Service(_) => {
                let listed = service_model(pick, services).map_or(&[][..], |m| &m.voices[..]);
                match chosen {
                    Some(v) if listed.is_empty() || listed.contains(&v) => Some(v),
                    _ => listed.first().cloned(),
                }
            }
            _ => chosen,
        }
    }

    /// Le choix, puis ses relais.
    pub fn picks(&self) -> impl Iterator<Item = &Pick> {
        std::iter::once(&self.pick).chain(&self.backups)
    }

    /// Relais qui prennent vraiment la main : derrière un moteur de cette
    /// machine, ceux de l'écoute et de la voix dorment (ils ne relaient
    /// qu'un moteur en ligne).
    pub fn relays(&self) -> &[Pick] {
        let behind_local = self.pick.engine.place() == Place::Local;
        match self.slot {
            Slot::Listen | Slot::LiveTranslate | Slot::Voice if behind_local => &[],
            _ => &self.backups,
        }
    }

    /// Modèle de cette famille Gemini : celui du choix, sinon celui retenu.
    fn gemini_model(&self, family: GeminiFamily) -> Option<String> {
        let gemini = EngineId::Gemini(family);
        if self.pick.engine == gemini {
            self.pick.model.clone()
        } else {
            self.remembered.get(&gemini).cloned()
        }
    }
}

/// Modèle d'un service déclaré choisi par `pick` (par son nom ou l'un de
/// ses autres noms).
pub fn service_model<'a>(pick: &Pick, services: &'a [ServiceConfig]) -> Option<&'a ServiceModel> {
    let EngineId::Service(id) = &pick.engine else {
        return None;
    };
    let model = pick.model.as_deref()?.trim();
    services
        .iter()
        .find(|s| &s.id == id)?
        .models
        .iter()
        .find(|m| m.id == model || m.aliases.iter().any(|a| a == model))
}

/// Chaîne d'une activité : une étape par emplacement choisi.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(from = "ChainFile", into = "ChainFile")]
pub struct Chain {
    pub steps: Vec<Step>,
    /// Étapes que cette version ne sait pas lire (emplacement inconnu,
    /// valeur illisible) : réécrites telles quelles.
    pub unread: Vec<toml::Value>,
}

impl Chain {
    pub fn step(&self, slot: Slot) -> Option<&Step> {
        self.steps.iter().find(|s| s.slot == slot)
    }

    fn step_mut(&mut self, slot: Slot) -> Option<&mut Step> {
        self.steps.iter_mut().find(|s| s.slot == slot)
    }

    /// L'étape, si elle sert.
    pub fn on(&self, slot: Slot) -> Option<&Step> {
        self.step(slot).filter(|s| s.on)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Entry {
    Step(Step),
    Unread(toml::Value),
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct ChainFile {
    steps: Vec<Entry>,
}

impl From<ChainFile> for Chain {
    fn from(f: ChainFile) -> Self {
        let mut chain = Chain::default();
        for entry in f.steps {
            match entry {
                Entry::Step(step) => chain.steps.push(step),
                Entry::Unread(raw) => chain.unread.push(raw),
            }
        }
        chain
    }
}

impl From<Chain> for ChainFile {
    fn from(c: Chain) -> Self {
        Self {
            steps: c
                .steps
                .into_iter()
                .map(Entry::Step)
                .chain(c.unread.into_iter().map(Entry::Unread))
                .collect(),
        }
    }
}

/// Les chaînes des cinq activités.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Chains {
    pub my_voice: Chain,
    pub app_audio: Chain,
    pub conversation: Chain,
    pub dictation: Chain,
    pub reading: Chain,
}

impl Default for Chains {
    fn default() -> Self {
        Self::from_config(&AppConfig::default())
    }
}

/// Ce que l'ancienne configuration ne sait pas dire : l'activité ne peut
/// pas tourner sur le code actuel (en attendant la chaîne générique).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unrepresentable {
    /// Ce moteur à cet emplacement.
    Engine(Slot, EngineId),
    /// Ces relais à cet emplacement.
    Relays(Slot),
    /// Il manque cette étape, ou elle ne sert pas.
    Missing(Slot),
    /// Cette étape sert en même temps que l'interprète.
    WithInterpreter(Slot),
}

impl Chains {
    pub fn get(&self, activity: Activity) -> &Chain {
        match activity {
            Activity::MyVoice => &self.my_voice,
            Activity::AppAudio => &self.app_audio,
            Activity::Conversation => &self.conversation,
            Activity::Dictation => &self.dictation,
            Activity::Reading => &self.reading,
        }
    }

    pub fn get_mut(&mut self, activity: Activity) -> &mut Chain {
        match activity {
            Activity::MyVoice => &mut self.my_voice,
            Activity::AppAudio => &mut self.app_audio,
            Activity::Conversation => &mut self.conversation,
            Activity::Dictation => &mut self.dictation,
            Activity::Reading => &mut self.reading,
        }
    }

    /// Chaînes lues dans la configuration actuelle, réglages en sommeil
    /// compris.
    pub fn from_config(cfg: &AppConfig) -> Self {
        Self {
            my_voice: from_config(cfg, Activity::MyVoice),
            app_audio: from_config(cfg, Activity::AppAudio),
            conversation: from_config(cfg, Activity::Conversation),
            dictation: from_config(cfg, Activity::Dictation),
            reading: from_config(cfg, Activity::Reading),
        }
    }

    /// Projection tolérante, à la lecture d'un fichier : chaque activité
    /// encore projetée qui sait se dire est écrite dans `cfg`, les autres
    /// gardent ce que `cfg` en dit et sont signalées. Celles qui tournent sur
    /// leur chaîne n'ont rien à projeter.
    pub fn project(&self, cfg: &mut AppConfig) -> Vec<(Activity, Unrepresentable)> {
        Activity::ALL
            .into_iter()
            .filter(|a| !a.runs_on_chain())
            .filter_map(|a| apply(cfg, a, self.get(a)).err().map(|e| (a, e)))
            .collect()
    }

    /// Chaînes à enregistrer après des réglages changés dans `AppConfig`
    /// (activités encore projetées) : une activité inchangée entre `before`
    /// et `now` garde sa chaîne telle quelle (moteur inconnu, étape
    /// illisible, réglages en sommeil compris), une activité changée prend
    /// celle de `now` et garde ses étapes illisibles. Celles qui tournent sur
    /// leur chaîne la gardent : `AppConfig` n'en dit rien.
    pub fn refresh(&self, before: &AppConfig, now: &AppConfig) -> Chains {
        let mut next = self.clone();
        for activity in Activity::ALL.into_iter().filter(|a| !a.runs_on_chain()) {
            let then = from_config(before, activity);
            let fresh = from_config(now, activity);
            if then != fresh {
                let chain = next.get_mut(activity);
                let unread = std::mem::take(&mut chain.unread);
                *chain = Chain { unread, ..fresh };
            }
        }
        next
    }
}

impl From<LocalAsr> for EngineId {
    fn from(a: LocalAsr) -> Self {
        match a {
            LocalAsr::Cohere => Self::Cohere,
            LocalAsr::Nemotron => Self::Nemotron,
        }
    }
}

impl From<LocalVoice> for EngineId {
    fn from(v: LocalVoice) -> Self {
        match v {
            LocalVoice::Pocket => Self::Pocket,
            LocalVoice::Siwis => Self::Siwis,
        }
    }
}

impl EngineId {
    /// Reconnaissance de cet ordinateur que fait tourner ce moteur.
    pub fn local_asr(&self) -> Option<LocalAsr> {
        match self {
            Self::Nemotron => Some(LocalAsr::Nemotron),
            Self::Cohere => Some(LocalAsr::Cohere),
            _ => None,
        }
    }

    /// Voix de cet ordinateur que fait parler ce moteur.
    pub fn local_voice(&self) -> Option<LocalVoice> {
        match self {
            Self::Pocket => Some(LocalVoice::Pocket),
            Self::Siwis => Some(LocalVoice::Siwis),
            _ => None,
        }
    }
}

fn text_engine(service: Option<&String>) -> EngineId {
    service.map_or(EngineId::Gemini(GeminiFamily::Text), |s| {
        EngineId::Service(s.clone())
    })
}

fn text_pick(service: Option<&String>, model: &str) -> Pick {
    Pick::new(text_engine(service), Some(model.to_owned()))
}

/// Modèle de décision : un service, d3-mini lancé par voxbridge, ou un
/// serveur à une adresse (`protocol` : aucun pour un secours, toujours
/// System One).
fn decision_pick(
    service: Option<&String>,
    protocol: Option<TriageProtocol>,
    base_url: &str,
    model: &str,
    threshold: u8,
) -> Pick {
    let managed = || {
        managed_port(&DecisionEndpoint {
            protocol: protocol.unwrap_or_default(),
            base_url: base_url.to_owned(),
            model: model.to_owned(),
            threshold,
            service: None,
            keyless: false,
        })
        .is_some()
    };
    let engine = match service {
        Some(id) => EngineId::Service(id.clone()),
        None if managed() => EngineId::D3Mini,
        None => EngineId::Server,
    };
    Pick {
        engine,
        model: Some(model.to_owned()),
        address: Some(base_url.to_owned()),
        protocol,
        threshold: Some(threshold),
    }
}

fn d3_mini_pick() -> Pick {
    let t = TriageConfig::local();
    decision_pick(None, Some(t.protocol), &t.base_url, &t.model, t.threshold)
}

fn flow_chain(cfg: &AppConfig, side: Side) -> Chain {
    let f = cfg.flow(side);
    let model = cfg.translate_model(side);
    let mut chain = Chain::default();
    let interpret = if f.engine == EngineKind::Hibiki {
        let mut step = Step::new(Slot::Interpret, Pick::engine(EngineId::Hibiki));
        step.remembered
            .insert(EngineId::Gemini(GeminiFamily::Translate), model.to_owned());
        step
    } else {
        Step::new(
            Slot::Interpret,
            Pick::gemini(GeminiFamily::Translate, model),
        )
    };
    let local = f.engine == EngineKind::Local;
    chain.steps.push(Step {
        on: !local,
        ..interpret
    });
    // La chaîne locale d'une appli existe déjà (gardée même en interprète) ;
    // celle de ma voix, seulement si elle est choisie.
    if local || side == Side::Incoming {
        // Ma voix en local n'a jamais été essayée : la chaîne de l'appli.
        let incoming = &cfg.incoming;
        let (listen, voice) = match side {
            Side::Incoming => (
                EngineId::from(incoming.local_asr),
                EngineId::from(incoming.local_reader),
            ),
            Side::Outgoing => (EngineId::Nemotron, EngineId::Pocket),
        };
        let parts = [
            (Slot::Listen, listen),
            (Slot::Translate, EngineId::HyMt3),
            (Slot::Voice, voice),
        ];
        for (slot, engine) in parts {
            let mut step = Step::new(slot, Pick::engine(engine));
            step.on = local;
            if slot == Slot::Voice && side == Side::Incoming {
                step.set_voice(&Pick::engine(EngineId::Pocket), &cfg.incoming.local_voice);
            }
            chain.steps.push(step);
        }
    }
    chain
}

/// Écoute de la dictée ou des sous-titres : le modèle Gemini reste retenu
/// derrière un moteur local.
fn listen_step(pick: Pick, transcribe_model: &str) -> Step {
    let mut step = Step::new(Slot::Listen, pick);
    let gemini = EngineId::Gemini(GeminiFamily::Transcribe);
    if step.pick.engine != gemini {
        step.remembered.insert(gemini, transcribe_model.to_owned());
    }
    step
}

/// Chaîne d'une activité : celle enregistrée si elle tourne sur la sienne,
/// sinon celle que dit la configuration.
pub fn chain_of(cfg: &AppConfig, chains: &Chains, activity: Activity) -> Chain {
    if !activity.runs_on_chain() {
        return from_config(cfg, activity);
    }
    let mut chain = chains.get(activity).clone();
    // Écrite éteinte à la main, une étape qui sert toujours (l'écoute de la
    // dictée, la voix de la lecture) sert quand même.
    for step in &mut chain.steps {
        step.on |= !activity.can_turn_off(step.slot);
    }
    chain
}

/// Donne sa chaîne à une activité : gardée telle quelle si elle tourne sur
/// la sienne, sinon projetée dans `cfg` (rien n'est écrit si l'ancienne
/// configuration ne sait pas la dire).
pub fn set_chain(
    cfg: &mut AppConfig,
    chains: &mut Chains,
    activity: Activity,
    chain: Chain,
) -> Result<(), Unrepresentable> {
    if activity.runs_on_chain() {
        *chains.get_mut(activity) = chain;
        Ok(())
    } else {
        apply(cfg, activity, &chain)
    }
}

/// Chaîne d'une activité d'après la configuration, réglages en sommeil
/// compris (modèle Gemini derrière un moteur local, relais d'un moteur
/// local, moteur d'une case décochée…). Pour une activité qui tourne sur sa
/// chaîne, seulement la reprise d'un `config.toml` et les réglages par
/// défaut.
pub fn from_config(cfg: &AppConfig, activity: Activity) -> Chain {
    let g = &cfg.gemini;
    match activity {
        Activity::MyVoice => flow_chain(cfg, Side::Outgoing),
        Activity::AppAudio => flow_chain(cfg, Side::Incoming),
        Activity::Conversation => {
            let s = &cfg.subtitles;
            let a = &cfg.assistant;
            let t = &a.triage;
            let listen = match s.engine {
                SubtitleEngine::Gemini => {
                    Pick::gemini(GeminiFamily::Transcribe, &g.transcribe_model)
                }
                SubtitleEngine::Nemotron => Pick::engine(EngineId::Nemotron),
                SubtitleEngine::Cohere => Pick::engine(EngineId::Cohere),
            };
            // Cohere s'il connaît la langue (bien moins d'erreurs), sinon
            // Nemotron.
            let relays = if s.fallback {
                vec![
                    Pick::engine(EngineId::Cohere),
                    Pick::engine(EngineId::Nemotron),
                ]
            } else {
                Vec::new()
            };
            let live = Step::new(
                Slot::LiveTranslate,
                Pick::gemini(GeminiFamily::Translate, &g.subtitles_model),
            )
            .with_backups(if s.fallback {
                vec![Pick::engine(EngineId::HyMt3)]
            } else {
                Vec::new()
            });
            let speakers = Pick::engine(match s.speaker_engine {
                SpeakerEngine::Light => EngineId::TitaNet,
                SpeakerEngine::Precise => EngineId::Diarizer,
            });
            let backup = (a.backup_model.is_some() || a.backup_service.is_some()).then(|| {
                Pick::new(
                    text_engine(a.backup_service.as_ref()),
                    a.backup_model.clone(),
                )
            });
            let mut steps = vec![
                listen_step(listen, &g.transcribe_model).with_backups(relays),
                Step {
                    on: s.translate,
                    ..live
                },
                Step {
                    on: s.translate,
                    ..Step::new(Slot::Translate, Pick::engine(EngineId::HyMt3))
                },
                Step {
                    on: s.speakers,
                    ..Step::new(Slot::Speakers, speakers)
                },
                Step::new(Slot::Cards, text_pick(a.service.as_ref(), &a.model))
                    .with_backups(backup.into_iter().collect()),
                Step {
                    on: a.per_mode,
                    ..Step::new(Slot::Ask, text_pick(a.ask_service.as_ref(), &a.ask_model))
                },
            ];
            if !a.recap_model.is_empty() || a.recap_service.is_some() {
                steps.push(Step::new(
                    Slot::Recap,
                    text_pick(a.recap_service.as_ref(), &a.recap_model),
                ));
            }
            let backups = t
                .backup
                .iter()
                .map(|b| {
                    decision_pick(b.service.as_ref(), None, &b.base_url, &b.model, b.threshold)
                })
                .collect();
            steps.push(Step {
                on: t.enabled,
                ..Step::new(
                    Slot::Triage,
                    decision_pick(
                        t.service.as_ref(),
                        Some(t.protocol),
                        &t.base_url,
                        &t.model,
                        t.threshold,
                    ),
                )
                .with_backups(backups)
            });
            Chain {
                steps,
                unread: Vec::new(),
            }
        }
        Activity::Dictation => {
            let d = &cfg.dictation;
            let listen = match d.engine {
                DictationEngine::Gemini => {
                    Pick::gemini(GeminiFamily::Transcribe, &g.transcribe_model)
                }
                DictationEngine::Cohere => Pick::engine(EngineId::Cohere),
                DictationEngine::Nemotron => Pick::engine(EngineId::Nemotron),
            };
            let relays = d
                .fallback
                .map(|a| Pick::engine(a.into()))
                .into_iter()
                .collect();
            Chain {
                steps: vec![
                    listen_step(listen, &g.transcribe_model).with_backups(relays),
                    Step {
                        on: d.correction,
                        ..Step::new(
                            Slot::Correct,
                            Pick::gemini(GeminiFamily::Text, &g.text_model),
                        )
                    },
                ],
                unread: Vec::new(),
            }
        }
        Activity::Reading => {
            let r = &cfg.reader;
            // Le choix tel quel : siwis hors du français est remplacé à
            // l'usage ([`active`]), pas ici.
            let local = Pick::engine(r.local_voice.into());
            let tts: Vec<Pick> = g
                .tts_models
                .iter()
                .map(|m| Pick::gemini(GeminiFamily::Speech, m))
                .collect();
            let mut step = match r.engine {
                ReaderEngine::Gemini => {
                    let mut models = tts.into_iter();
                    let pick = models
                        .next()
                        .unwrap_or_else(|| Pick::engine(EngineId::Gemini(GeminiFamily::Speech)));
                    let mut backups: Vec<Pick> = models.collect();
                    backups.push(local);
                    Step::new(Slot::Voice, pick).with_backups(backups)
                }
                // Les modèles Gemini dorment derrière la voix locale.
                ReaderEngine::Local => Step::new(Slot::Voice, local).with_backups(tts),
            };
            step.set_voice(&Pick::engine(EngineId::Pocket), &r.pocket_voice);
            step.set_voice(
                &Pick::engine(EngineId::Gemini(GeminiFamily::Speech)),
                &r.gemini_voice,
            );
            Chain {
                steps: vec![step],
                unread: Vec::new(),
            }
        }
    }
}

fn wrong(slot: Slot, pick: &Pick) -> Unrepresentable {
    Unrepresentable::Engine(slot, pick.engine.clone())
}

/// Moteur d'une étape de la chaîne locale, en service ou en mémoire :
/// `pick` le traduit, `None` s'il ne sait pas le dire ; étape absente :
/// rien.
fn local_engine<T>(
    c: &Chain,
    slot: Slot,
    pick: impl Fn(&EngineId) -> Option<T>,
) -> Result<Option<T>, Unrepresentable> {
    match c.step(slot) {
        None => Ok(None),
        Some(s) => pick(&s.pick.engine)
            .map(Some)
            .ok_or_else(|| wrong(slot, &s.pick)),
    }
}

fn apply_flow(cfg: &mut AppConfig, side: Side, c: &Chain) -> Result<(), Unrepresentable> {
    let interpret = c.step(Slot::Interpret);
    let local = [Slot::Listen, Slot::Translate, Slot::Voice].map(|s| c.on(s));
    // Ma voix en local : la chaîne mesurée seulement (jamais essayée).
    let incoming = side == Side::Incoming;
    let listen = local_engine(c, Slot::Listen, |e| match e {
        EngineId::Nemotron => Some(LocalAsr::Nemotron),
        EngineId::Cohere if incoming => Some(LocalAsr::Cohere),
        _ => None,
    })?;
    local_engine(c, Slot::Translate, |e| {
        (*e == EngineId::HyMt3).then_some(())
    })?;
    let voice = local_engine(c, Slot::Voice, |e| match e {
        EngineId::Pocket => Some(LocalVoice::Pocket),
        EngineId::Siwis if incoming => Some(LocalVoice::Siwis),
        _ => None,
    })?;
    let engine = match interpret {
        Some(i) if i.on => {
            if let Some(s) = local.iter().flatten().next() {
                return Err(Unrepresentable::WithInterpreter(s.slot));
            }
            match i.pick.engine {
                EngineId::Gemini(GeminiFamily::Translate) => EngineKind::Gemini,
                EngineId::Hibiki => EngineKind::Hibiki,
                _ => return Err(wrong(Slot::Interpret, &i.pick)),
            }
        }
        _ => {
            for (step, slot) in local
                .iter()
                .zip([Slot::Listen, Slot::Translate, Slot::Voice])
            {
                let step = step.ok_or(Unrepresentable::Missing(slot))?;
                if !step.backups.is_empty() {
                    return Err(Unrepresentable::Relays(slot));
                }
            }
            EngineKind::Local
        }
    };
    let model = interpret.and_then(|i| i.gemini_model(GeminiFamily::Translate));
    let pocket = incoming
        .then(|| c.step(Slot::Voice))
        .flatten()
        .and_then(|s| s.voice(&Pick::engine(EngineId::Pocket)));
    match side {
        Side::Incoming => {
            let i = &mut cfg.incoming;
            i.flow.engine = engine;
            if let Some(m) = model {
                cfg.gemini.model = m;
            }
            if let Some(v) = pocket {
                i.local_voice = v.to_owned();
            }
            if let Some(a) = listen {
                i.local_asr = a;
            }
            if let Some(v) = voice {
                i.local_reader = v;
            }
        }
        Side::Outgoing => {
            cfg.outgoing.flow.engine = engine;
            if let Some(m) = model {
                cfg.gemini.outgoing_model = m;
            }
        }
    }
    Ok(())
}

/// Service d'un modèle de texte (aucun : Gemini).
fn text_service(slot: Slot, pick: &Pick) -> Result<Option<String>, Unrepresentable> {
    match &pick.engine {
        EngineId::Gemini(GeminiFamily::Text) => Ok(None),
        EngineId::Service(id) => Ok(Some(id.clone())),
        _ => Err(wrong(slot, pick)),
    }
}

fn no_relays(step: &Step) -> Result<(), Unrepresentable> {
    if step.backups.is_empty() {
        Ok(())
    } else {
        Err(Unrepresentable::Relays(step.slot))
    }
}

fn decision_ref(pick: &Pick) -> Result<DecisionRef, Unrepresentable> {
    let service = match &pick.engine {
        EngineId::Service(id) => Some(id.clone()),
        EngineId::D3Mini | EngineId::Server => None,
        _ => return Err(wrong(Slot::Triage, pick)),
    };
    Ok(DecisionRef {
        service,
        base_url: pick.address.clone().unwrap_or_default(),
        model: pick.model.clone().unwrap_or_default(),
        threshold: pick.threshold.unwrap_or(TriageConfig::local().threshold),
    })
}

/// L'étape, en service : l'ancienne configuration ne sait pas l'éteindre.
fn serving(c: &Chain, slot: Slot) -> Result<&Step, Unrepresentable> {
    c.on(slot).ok_or(Unrepresentable::Missing(slot))
}

/// Modèle de transcription Gemini, s'il sert (en sommeil, il ne s'écrit
/// pas : la dictée et les sous-titres le partagent, [`Chains::apply`]).
fn apply_conversation(cfg: &mut AppConfig, c: &Chain) -> Result<(), Unrepresentable> {
    let listen = serving(c, Slot::Listen)?;
    let engine = match listen.pick.engine {
        EngineId::Gemini(GeminiFamily::Transcribe) => SubtitleEngine::Gemini,
        EngineId::Nemotron => SubtitleEngine::Nemotron,
        EngineId::Cohere => SubtitleEngine::Cohere,
        _ => return Err(wrong(Slot::Listen, &listen.pick)),
    };
    let relay = [
        Pick::engine(EngineId::Cohere),
        Pick::engine(EngineId::Nemotron),
    ];
    let fallback = match listen.backups.as_slice() {
        [] => false,
        b if b == relay => true,
        _ => return Err(Unrepresentable::Relays(Slot::Listen)),
    };
    let live = c.step(Slot::LiveTranslate);
    if let Some(l) = live {
        if l.pick.engine != EngineId::Gemini(GeminiFamily::Translate) {
            return Err(wrong(Slot::LiveTranslate, &l.pick));
        }
        let want: &[Pick] = if fallback {
            &[Pick::engine(EngineId::HyMt3)]
        } else {
            &[]
        };
        if l.backups != want {
            return Err(Unrepresentable::Relays(Slot::LiveTranslate));
        }
    }
    let text = c.step(Slot::Translate);
    if let Some(t) = text {
        if t.pick.engine != EngineId::HyMt3 {
            return Err(wrong(Slot::Translate, &t.pick));
        }
        no_relays(t)?;
    }
    let translate = if engine == SubtitleEngine::Gemini {
        live
    } else {
        text
    };
    let speakers = match c.step(Slot::Speakers) {
        Some(s) => {
            no_relays(s)?;
            Some((
                s.on,
                match s.pick.engine {
                    EngineId::TitaNet => SpeakerEngine::Light,
                    EngineId::Diarizer => SpeakerEngine::Precise,
                    _ => return Err(wrong(Slot::Speakers, &s.pick)),
                },
            ))
        }
        None => None,
    };
    // Assistant : le secours des fiches sert aux trois modèles de texte.
    let cards = serving(c, Slot::Cards)?;
    let cards_service = text_service(Slot::Cards, &cards.pick)?;
    let backup = match cards.backups.as_slice() {
        [] => None,
        [b] => Some((b.model.clone(), text_service(Slot::Cards, b)?)),
        _ => return Err(Unrepresentable::Relays(Slot::Cards)),
    };
    let ask = match c.step(Slot::Ask) {
        Some(s) => {
            no_relays(s)?;
            Some((
                s.on,
                s.pick.model.clone().unwrap_or_default(),
                text_service(Slot::Ask, &s.pick)?,
            ))
        }
        None => None,
    };
    // Éteint ou absent : il suit « à dire ».
    let recap = match c.on(Slot::Recap) {
        Some(s) => {
            no_relays(s)?;
            (
                s.pick.model.clone().unwrap_or_default(),
                text_service(Slot::Recap, &s.pick)?,
            )
        }
        None => (String::new(), None),
    };
    let triage = match c.step(Slot::Triage) {
        Some(s) => {
            let main = decision_ref(&s.pick)?;
            let backup = match s.backups.as_slice() {
                [] => None,
                [b] => Some(decision_ref(b)?),
                _ => return Err(Unrepresentable::Relays(Slot::Triage)),
            };
            Some((s.on, s.pick.protocol, main, backup))
        }
        None => None,
    };

    let sub = &mut cfg.subtitles;
    sub.engine = engine;
    sub.fallback = fallback;
    sub.translate = translate.is_some_and(|s| s.on);
    if let Some((on, kind)) = speakers {
        sub.speakers = on;
        sub.speaker_engine = kind;
    } else {
        sub.speakers = false;
    }
    // Choisi, sinon retenu derrière un moteur local.
    if let Some(m) = listen.gemini_model(GeminiFamily::Transcribe) {
        cfg.gemini.transcribe_model = m;
    }
    if let Some(m) = live.and_then(|l| l.pick.model.clone()) {
        cfg.gemini.subtitles_model = m;
    }
    let a = &mut cfg.assistant;
    a.model = cards.pick.model.clone().unwrap_or_default();
    a.service = cards_service;
    (a.backup_model, a.backup_service) = backup.unwrap_or((None, None));
    match ask {
        Some((on, model, service)) => {
            a.per_mode = on;
            a.ask_model = model;
            a.ask_service = service;
        }
        None => a.per_mode = false,
    }
    (a.recap_model, a.recap_service) = recap;
    let t = &mut a.triage;
    match triage {
        Some((on, protocol, main, backup)) => {
            t.enabled = on;
            if let Some(p) = protocol {
                t.protocol = p;
            }
            t.service = main.service;
            t.base_url = main.base_url;
            t.model = main.model;
            t.threshold = main.threshold;
            t.backup = backup;
        }
        None => t.enabled = false,
    }
    Ok(())
}

/// Projette la chaîne d'une activité dans `cfg` : n'écrit que ce qu'elle
/// dit, et rien du tout si l'ancienne configuration ne sait pas le dire.
/// Une activité qui tourne sur sa chaîne n'a rien à projeter.
pub fn apply(
    cfg: &mut AppConfig,
    activity: Activity,
    chain: &Chain,
) -> Result<(), Unrepresentable> {
    let mut next = cfg.clone();
    match activity {
        Activity::MyVoice => apply_flow(&mut next, Side::Outgoing, chain)?,
        Activity::AppAudio => apply_flow(&mut next, Side::Incoming, chain)?,
        Activity::Conversation => apply_conversation(&mut next, chain)?,
        Activity::Dictation | Activity::Reading => {}
    }
    *cfg = next;
    Ok(())
}

/// Le choix qui tourne vraiment : siwis ne lit que le français, Pocket lit
/// à sa place ailleurs.
fn effective(activity: Activity, step: &Step, langs: &Langs) -> Step {
    let swap = |p: &Pick| {
        let not_french = langs.target.as_ref().is_some_and(|l| l.primary() != "fr");
        if activity == Activity::Reading && p.engine == EngineId::Siwis && not_french {
            Pick::engine(EngineId::Pocket)
        } else {
            p.clone()
        }
    };
    Step {
        on: true,
        pick: swap(&step.pick),
        backups: step.relays().iter().map(swap).collect(),
        ..step.clone()
    }
}

/// Étapes du son qui servent, dans l'ordre, avec leurs relais effectifs
/// (l'assistant : [`assistant`]). `app` : la voie de l'application est
/// ouverte (conversation).
pub fn active(activity: Activity, chain: &Chain, langs: &Langs, app: bool) -> Vec<Step> {
    let slots: Vec<Slot> = match activity {
        Activity::Conversation => {
            let mut slots = vec![Slot::Listen];
            if app {
                let online = chain
                    .step(Slot::Listen)
                    .is_some_and(|s| s.pick.engine.place() != Place::Local);
                slots.push(if online {
                    Slot::LiveTranslate
                } else {
                    Slot::Translate
                });
                slots.push(Slot::Speakers);
            }
            slots
        }
        other => other
            .slots()
            .iter()
            .copied()
            .filter(|s| !s.is_assistant())
            .collect(),
    };
    slots
        .into_iter()
        .filter_map(|slot| chain.on(slot))
        .map(|step| effective(activity, step, langs))
        .collect()
}

/// Modèles de l'assistant tels qu'ils servent : « à dire » éteint suit les
/// fiches, un résumé sans modèle suit « à dire » ; le secours des fiches
/// sert aux trois, sauf s'il est le modèle lui-même. Le tri garde son `on`.
pub fn assistant(chain: &Chain) -> Vec<Step> {
    let Some(cards) = chain.step(Slot::Cards) else {
        return Vec::new();
    };
    let with = |slot, pick: &Pick| Step {
        on: true,
        backups: cards
            .backups
            .iter()
            .filter(|b| b.model.is_some() && !b.same_choice(pick))
            .cloned()
            .collect(),
        ..Step::new(slot, pick.clone())
    };
    let ask = chain.on(Slot::Ask).map_or(&cards.pick, |s| &s.pick);
    let recap = chain
        .on(Slot::Recap)
        .filter(|s| {
            s.pick
                .model
                .as_deref()
                .is_some_and(|m| !m.trim().is_empty())
        })
        .map_or(ask, |s| &s.pick);
    let mut steps = vec![
        with(Slot::Cards, &cards.pick),
        with(Slot::Ask, ask),
        with(Slot::Recap, recap),
    ];
    steps.extend(chain.step(Slot::Triage).cloned());
    steps
}

/// Étapes du son qui servent d'après la configuration actuelle.
/// Langues d'une activité d'après la configuration actuelle.
pub fn langs(cfg: &AppConfig, activity: Activity) -> Langs {
    let flow = |side| {
        let f = cfg.flow(side);
        Langs {
            spoken: vec![
                f.source_lang
                    .clone()
                    .unwrap_or_else(|| Lang::new(Lang::AUTO)),
            ],
            target: Some(f.target_lang.clone()),
        }
    };
    match activity {
        Activity::MyVoice => flow(Side::Outgoing),
        Activity::AppAudio => flow(Side::Incoming),
        Activity::Conversation => {
            let s = &cfg.subtitles;
            Langs {
                spoken: [
                    s.app.is_some().then(|| s.app_language.clone()),
                    s.mic_enabled.then(|| s.mic_language.clone()),
                ]
                .into_iter()
                .flatten()
                .collect(),
                target: (s.app.is_some() && s.translate).then(|| s.translate_language.clone()),
            }
        }
        Activity::Dictation => Langs {
            spoken: vec![cfg.dictation.language.clone()],
            target: Some(Lang::new(DICTATION_TARGET)),
        },
        Activity::Reading => Langs {
            spoken: Vec::new(),
            target: Some(cfg.reader.language.clone()),
        },
    }
}

/// Ce qui a changé en plus de ce qui était demandé ([`choose`],
/// [`switch`]) : l'interface le dit, rien ne change en silence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// Étape mise en service ou en mémoire.
    Switched { slot: Slot, on: bool },
    /// Étape remplacée pour rester une association mesurée.
    Replaced { slot: Slot, from: Pick, to: Pick },
    /// Étape ajoutée avec le choix par défaut.
    Added { slot: Slot, pick: Pick },
}

/// Choix par défaut d'un emplacement : le premier moteur mesuré ici, sinon
/// le premier qui en a le rôle ; modèle Gemini retenu, sinon recommandé.
fn default_pick(activity: Activity, slot: Slot, step: Option<&Step>) -> Option<Pick> {
    let builtins = EngineId::BUILTINS
        .into_iter()
        .filter(|e| *e != EngineId::Server);
    let engine = builtins
        .clone()
        .find(|e| measured(activity, slot, e))
        .or_else(|| {
            builtins
                .into_iter()
                .find(|e| e.roles().contains(&slot.role()))
        })?;
    Some(match engine {
        EngineId::Gemini(family) => {
            let model = step.and_then(|s| s.gemini_model(family));
            Pick::gemini(family, model.as_deref().unwrap_or(family.default_model()))
        }
        EngineId::D3Mini => d3_mini_pick(),
        other => Pick::engine(other),
    })
}

/// Moteur dont on retient le modèle quand on en change.
fn remembers(e: &EngineId) -> bool {
    matches!(e, EngineId::Gemini(_) | EngineId::Service(_))
}

/// Pose `pick` à `slot` et met l'étape en service ; le modèle quitté est
/// retenu, celui retenu pour le nouveau moteur repris, et les réglages de
/// décision absents gardés.
fn put(c: &mut Chain, slot: Slot, mut pick: Pick) {
    let Some(step) = c.step_mut(slot) else {
        c.steps.push(Step::new(slot, pick));
        return;
    };
    let old = step.pick.clone();
    if old.engine != pick.engine
        && remembers(&old.engine)
        && let Some(m) = &old.model
    {
        step.remembered.insert(old.engine.clone(), m.clone());
    }
    let kept = step.remembered.remove(&pick.engine);
    if pick.model.is_none() {
        pick.model = kept.or(if old.engine == pick.engine {
            old.model
        } else {
            None
        });
    }
    pick.address = pick.address.or(old.address);
    pick.protocol = pick.protocol.or(old.protocol);
    pick.threshold = pick.threshold.or(old.threshold);
    step.pick = pick;
    step.on = true;
}

/// Lecture : une voix en ligne en tête a au plus un relais en ligne (celle
/// qu'elle remplace d'abord), puis la voix locale, comme la page le montre ;
/// la voix locale en tête, les voix en ligne dorment derrière elle.
fn put_reading_voice(c: &mut Chain, pick: Pick) {
    let Some(step) = c.step_mut(Slot::Voice) else {
        c.steps.push(Step::new(Slot::Voice, pick));
        return;
    };
    let all: Vec<Pick> = std::iter::once(step.pick.clone())
        .chain(step.backups.iter().cloned())
        .collect();
    let local = |p: &Pick| p.engine.place() == Place::Local;
    let mut online: Vec<Pick> = all
        .iter()
        .filter(|p| !local(p) && p.model.is_some())
        .cloned()
        .collect();
    let old_local = all.iter().find(|p| local(p)).cloned();
    if local(&pick) {
        step.backups = online;
    } else {
        online.retain(|p| !p.same_choice(&pick));
        online.truncate(1);
        online.extend(old_local);
        step.backups = online;
    }
    step.pick = pick;
    step.on = true;
}

/// Met `slot` en service ou en mémoire ; s'il manque, l'ajoute avec le
/// choix par défaut.
fn ensure(c: &mut Chain, activity: Activity, slot: Slot, on: bool, changes: &mut Vec<Change>) {
    match c.step_mut(slot) {
        Some(step) if step.on != on => {
            step.on = on;
            changes.push(Change::Switched { slot, on });
        }
        Some(_) => {}
        None if on => {
            if let Some(pick) = default_pick(activity, slot, None) {
                c.steps.push(Step::new(slot, pick.clone()));
                changes.push(Change::Added { slot, pick });
            }
        }
        None => {}
    }
}

fn listen_online(c: &Chain) -> bool {
    c.step(Slot::Listen)
        .is_some_and(|s| s.pick.engine.place() != Place::Local)
}

/// Remplace l'écoute par un moteur en ligne (`online`) ou de cette machine,
/// pour suivre la traduction choisie.
fn pair_listen(c: &mut Chain, activity: Activity, online: bool, changes: &mut Vec<Change>) {
    if listen_online(c) == online {
        return;
    }
    let step = c.step(Slot::Listen);
    let to = if online {
        default_pick(activity, Slot::Listen, step).filter(|p| p.engine.place() != Place::Local)
    } else {
        default_pick(activity, Slot::Listen, None).filter(|p| p.engine.place() == Place::Local)
    };
    let to = to.or_else(|| {
        let gemini = EngineId::Gemini(GeminiFamily::Transcribe);
        online
            .then(|| {
                let model = step.and_then(|s| s.gemini_model(GeminiFamily::Transcribe));
                Pick::gemini(
                    GeminiFamily::Transcribe,
                    model
                        .as_deref()
                        .unwrap_or(GeminiFamily::Transcribe.default_model()),
                )
            })
            .filter(|p| p.engine == gemini)
    });
    let Some(to) = to else { return };
    let from = c.step(Slot::Listen).map(|s| s.pick.clone());
    put(c, Slot::Listen, to.clone());
    match from {
        Some(from) => changes.push(Change::Replaced {
            slot: Slot::Listen,
            from,
            to,
        }),
        None => changes.push(Change::Added {
            slot: Slot::Listen,
            pick: to,
        }),
    }
}

fn finish(mut c: Chain, slot: Slot, mut changes: Vec<Change>) -> (Chain, Vec<Change>) {
    c.steps.sort_by_key(|s| s.slot);
    changes.retain(|ch| match ch {
        Change::Switched { slot: s, .. }
        | Change::Replaced { slot: s, .. }
        | Change::Added { slot: s, .. } => *s != slot,
    });
    (c, changes)
}

/// Pose un choix à `slot`, puis ramène les étapes qui en dépendent à une
/// association mesurée : en interprète, la chaîne étage par étage se met en
/// mémoire (et inversement) ; en conversation, la traduction suit l'écoute
/// (Live Translate derrière Gemini, Hy-MT3 derrière une écoute locale).
/// Rend la chaîne et ce qui a changé en plus.
pub fn choose(
    activity: Activity,
    chain: &Chain,
    slot: Slot,
    mut pick: Pick,
) -> (Chain, Vec<Change>) {
    let mut c = chain.clone();
    let mut changes = Vec::new();
    if !activity.slots().contains(&slot) {
        return (c, changes);
    }
    // Autre modèle de tri : son seuil est à régler, il part de celui de
    // départ (validé pour d3-mini), pas de celui du modèle quitté.
    if slot == Slot::Triage && c.step(slot).is_some_and(|s| !s.pick.same_choice(&pick)) {
        let start = TriageConfig::local();
        pick.threshold = pick.threshold.or(Some(start.threshold));
        pick.protocol = pick.protocol.or(Some(start.protocol));
    }
    // Un secours de l'assistant devenu le choix lui-même n'en est plus un.
    if slot.is_assistant()
        && let Some(step) = c.step_mut(slot)
    {
        step.backups.retain(|b| !b.same_choice(&pick));
    }
    if activity == Activity::Reading && slot == Slot::Voice {
        put_reading_voice(&mut c, pick);
    } else {
        put(&mut c, slot, pick);
    }
    match (activity, slot) {
        (Activity::MyVoice | Activity::AppAudio, Slot::Interpret) => {
            for s in [Slot::Listen, Slot::Translate, Slot::Voice] {
                if c.on(s).is_some() {
                    ensure(&mut c, activity, s, false, &mut changes);
                }
            }
        }
        (Activity::MyVoice | Activity::AppAudio, Slot::Listen | Slot::Translate | Slot::Voice) => {
            ensure(&mut c, activity, Slot::Interpret, false, &mut changes);
            for s in [Slot::Listen, Slot::Translate, Slot::Voice] {
                ensure(&mut c, activity, s, true, &mut changes);
            }
        }
        (Activity::Conversation, Slot::Listen) => {
            let translating = [Slot::LiveTranslate, Slot::Translate]
                .iter()
                .any(|&s| c.on(s).is_some());
            if translating {
                let partner = if listen_online(&c) {
                    Slot::LiveTranslate
                } else {
                    Slot::Translate
                };
                ensure(&mut c, activity, partner, true, &mut changes);
            }
        }
        (Activity::Conversation, Slot::LiveTranslate) => {
            pair_listen(&mut c, activity, true, &mut changes);
            if c.step(Slot::Translate).is_some() {
                ensure(&mut c, activity, Slot::Translate, true, &mut changes);
            }
        }
        (Activity::Conversation, Slot::Translate) => {
            pair_listen(&mut c, activity, false, &mut changes);
            if c.step(Slot::LiveTranslate).is_some() {
                ensure(&mut c, activity, Slot::LiveTranslate, true, &mut changes);
            }
        }
        _ => {}
    }
    finish(c, slot, changes)
}

/// Met une étape en service ou en mémoire, et celles qui vont avec : mode
/// interprète ou étage par étage ; la traduction des sous-titres (les deux
/// emplacements ensemble).
///
/// Sans effet hors des emplacements de l'activité, et pour éteindre ce qui
/// doit servir ([`Activity::can_turn_off`]).
pub fn switch(activity: Activity, chain: &Chain, slot: Slot, on: bool) -> (Chain, Vec<Change>) {
    let mut c = chain.clone();
    let mut changes = Vec::new();
    if !activity.slots().contains(&slot) || !on && !activity.can_turn_off(slot) {
        return (c, changes);
    }
    match (activity, slot) {
        (Activity::MyVoice | Activity::AppAudio, Slot::Interpret) => {
            ensure(&mut c, activity, Slot::Interpret, on, &mut changes);
            for s in [Slot::Listen, Slot::Translate, Slot::Voice] {
                ensure(&mut c, activity, s, !on, &mut changes);
            }
        }
        (Activity::MyVoice | Activity::AppAudio, Slot::Listen | Slot::Translate | Slot::Voice) => {
            for s in [Slot::Listen, Slot::Translate, Slot::Voice] {
                ensure(&mut c, activity, s, on, &mut changes);
            }
            ensure(&mut c, activity, Slot::Interpret, !on, &mut changes);
        }
        (Activity::Conversation, Slot::LiveTranslate | Slot::Translate) => {
            let partner = if listen_online(&c) {
                Slot::LiveTranslate
            } else {
                Slot::Translate
            };
            ensure(&mut c, activity, partner, on, &mut changes);
            for s in [Slot::LiveTranslate, Slot::Translate] {
                if s != partner && c.step(s).is_some() {
                    ensure(&mut c, activity, s, on, &mut changes);
                }
            }
        }
        _ => ensure(&mut c, activity, slot, on, &mut changes),
    }
    finish(c, slot, changes)
}

/// Pourquoi une activité ne peut pas tourner tout entière sur cette
/// machine : l'étape en cause et l'état du meilleur moteur local pour elle
/// (aucun : pas de moteur local à cet emplacement).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotLocal {
    pub slot: Slot,
    pub local: Option<Availability>,
}

/// Premier lancement, « tout sur cet ordinateur » : chaque étape du son en
/// service passe au premier moteur local qui peut servir (prêt ou à
/// télécharger), l'interprète laisse la place à l'étage par étage, une étape
/// facultative sans moteur local s'éteint, et les relais en ligne s'en vont.
/// L'assistant n'est pas touché (aucun modèle de texte ne tourne ici) : il
/// s'éteint à part. Rend la chaîne, ou l'étape qui ne peut pas rester ici.
pub fn keep_local(
    activity: Activity,
    chain: &Chain,
    langs: &Langs,
    app: bool,
    cx: &Context,
) -> Result<Chain, NotLocal> {
    let can_serve = |a: &Availability| matches!(a, Availability::Ready | Availability::Download(_));
    let here = |slot: Slot, pick: &Pick| {
        pick.sink(cx.services) == Sink::Local && can_serve(&check(activity, slot, pick, langs, cx))
    };
    // Une étape facultative s'éteint ; celles de l'étage par étage non (les
    // éteindre ramènerait l'interprète en ligne).
    let optional = |slot: Slot| {
        slot == Slot::Interpret
            || matches!(activity, Activity::Conversation | Activity::Dictation)
                && activity.can_turn_off(slot)
    };
    let mut c = chain.clone();
    for &slot in activity.slots() {
        if slot.is_assistant() {
            continue;
        }
        let Some(step) = c.on(slot) else {
            continue;
        };
        if here(slot, &step.pick) {
            continue;
        }
        let local: Vec<Offer> = offers(activity, slot, &c, langs, app, cx)
            .into_iter()
            .filter(|o| o.sink == Sink::Local)
            .collect();
        c = match local.iter().find(|o| can_serve(&o.availability)) {
            Some(o) => choose(activity, &c, slot, o.pick.clone()).0,
            None if optional(slot) => switch(activity, &c, slot, false).0,
            None => {
                return Err(NotLocal {
                    slot,
                    local: local.first().map(|o| o.availability.clone()),
                });
            }
        };
    }
    // Relais en ligne retirés (ceux d'ici restent en mémoire, comme les
    // pages les gardent : un relais ne sert que derrière un choix en ligne).
    for step in &mut c.steps {
        if !step.slot.is_assistant() {
            step.backups.retain(|b| b.sink(cx.services) == Sink::Local);
        }
    }
    // Ce qui sert, relais compris, tourne ici.
    for step in active(activity, &c, langs, app) {
        let local = step
            .backups
            .iter()
            .all(|b| b.sink(cx.services) == Sink::Local);
        if !step.slot.is_assistant() && !(here(step.slot, &step.pick) && local) {
            return Err(NotLocal {
                slot: step.slot,
                local: None,
            });
        }
    }
    Ok(c)
}

/// Modèle Gemini lu chez Google, rangé dans sa famille.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeminiModel {
    pub id: String,
    pub family: GeminiFamily,
}

/// Ce que la machine et les comptes permettent, fourni par l'appli.
pub struct Context<'a> {
    pub gemini_key: bool,
    /// Modèles Gemini lus chez Google ; aucun : liste pas encore lue.
    pub gemini_models: Option<&'a [GeminiModel]>,
    pub services: &'a [ServiceConfig],
    /// Clé de ce service trouvée dans le trousseau (son identifiant).
    pub service_key: &'a dyn Fn(&str) -> bool,
    /// Modèle local présent sur cette machine.
    pub installed: &'a dyn Fn(LocalPart) -> bool,
    /// La carte graphique peut faire tourner ce moteur.
    pub gpu_fits: &'a dyn Fn(&EngineId) -> bool,
    pub hibiki: HibikiWeights,
}

/// État d'un choix, du plus bloquant au plus simple à lever.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Availability {
    Ready,
    /// Moteur que cette version ne connaît pas.
    Unknown,
    /// Gardé pour une autre activité.
    Reserved,
    /// Ne gère pas ces langues.
    Language,
    /// Jamais mesuré à cet emplacement : un essai d'abord.
    Untried,
    /// Carte graphique absente ou trop petite.
    Gpu,
    /// Modèle Gemini, d'un service ou serveur de décision : clé, liste,
    /// refus, adresse… (jamais `Ready`).
    Model(State),
    /// Modèles à télécharger d'abord.
    Download(Vec<LocalPart>),
}

impl Availability {
    /// Peut servir tel quel (liste pas encore lue, serveur pas vérifié
    /// compris).
    pub fn usable(&self) -> bool {
        match self {
            Self::Ready => true,
            Self::Model(state) => !state.unavailable(),
            _ => false,
        }
    }
}

fn gemini_state(family: GeminiFamily, model: Option<&str>, ctx: &Context) -> State {
    if !ctx.gemini_key {
        return State::NoKey;
    }
    let Some(model) = model.filter(|m| !m.trim().is_empty()) else {
        return State::Incomplete;
    };
    match ctx.gemini_models {
        None => State::ListUnknown,
        Some(list) if list.iter().any(|m| m.family == family && m.id == model) => State::Ready,
        Some(_) => State::NotListed,
    }
}

/// Modèle d'un service qui doit être de ce genre, d'après son dernier
/// « Tester et découvrir » ; un serveur System One ne fait que décider, et
/// n'a pas de liste (sa sonde est faite à part par l'appli).
fn service_state(id: &String, model: Option<&str>, wanted: Capability, ctx: &Context) -> State {
    let Some(s) = ctx.services.iter().find(|s| &s.id == id) else {
        return State::ServiceGone;
    };
    let system_one = s.protocol == TriageProtocol::SystemOne;
    if system_one && wanted != Capability::Decision {
        return State::WrongKind;
    }
    if s.needs_key() && !(ctx.service_key)(id) {
        return State::NoKey;
    }
    let Some(model) = model.map(str::trim).filter(|m| !m.is_empty()) else {
        return State::Incomplete;
    };
    if system_one {
        return State::Unchecked;
    }
    match s
        .models
        .iter()
        .find(|m| m.id == model || m.aliases.iter().any(|a| a == model))
    {
        None => State::NotListed,
        Some(m) if m.refused => State::Refused,
        Some(m) => offers::kind_state(m.capability, wanted),
    }
}

/// État d'un choix à cet emplacement de cette activité, seul (les
/// associations entre étapes : [`check_chain`]).
pub fn check(
    activity: Activity,
    slot: Slot,
    pick: &Pick,
    langs: &Langs,
    ctx: &Context,
) -> Availability {
    let e = &pick.engine;
    if matches!(e, EngineId::Unknown(_)) {
        return Availability::Unknown;
    }
    if e.reserved_for().is_some_and(|a| a != activity) {
        return Availability::Reserved;
    }
    if !e.supports(slot.role(), langs) {
        return Availability::Language;
    }
    if !measured(activity, slot, e) {
        return Availability::Untried;
    }
    readiness(
        slot.role(),
        pick,
        &e.parts(activity, langs, ctx.hibiki),
        ctx,
    )
}

/// Le choix peut-il servir dans ce rôle : carte graphique, clé, liste des
/// modèles, puis modèles `parts` à télécharger.
pub(crate) fn readiness(
    role: Role,
    pick: &Pick,
    parts: &[(LocalPart, Need)],
    ctx: &Context,
) -> Availability {
    let e = &pick.engine;
    if e.needs_gpu() && !(ctx.gpu_fits)(e) {
        return Availability::Gpu;
    }
    let model = pick.model.as_deref();
    let state = match e {
        EngineId::Gemini(family) => gemini_state(*family, model, ctx),
        EngineId::Service(id) => match Capability::for_role(role) {
            Some(wanted) => service_state(id, model, wanted, ctx),
            None => State::WrongKind,
        },
        EngineId::Server => {
            let blank = |v: &Option<String>| v.as_deref().is_none_or(|v| v.trim().is_empty());
            if blank(&pick.address) || blank(&pick.model) {
                State::Incomplete
            } else {
                State::Unchecked
            }
        }
        _ => State::Ready,
    };
    if state != State::Ready {
        return Availability::Model(state);
    }
    let missing: Vec<LocalPart> = parts
        .iter()
        .filter(|&&(p, need)| need == Need::Required && !(ctx.installed)(p))
        .map(|&(p, _)| p)
        .collect();
    if missing.is_empty() {
        Availability::Ready
    } else {
        Availability::Download(missing)
    }
}

/// État de chaque étape, associations mesurées comprises : en sous-titres
/// traduits, Hy-MT3 suit une écoute locale, et Live Translate une écoute
/// Gemini (une seule écoute pour les deux voies).
pub fn check_chain(
    activity: Activity,
    steps: &[Step],
    langs: &Langs,
    ctx: &Context,
) -> Vec<Availability> {
    let listen_local = steps
        .iter()
        .find(|s| s.slot == Slot::Listen)
        .map(|s| s.pick.engine.place() == Place::Local);
    steps
        .iter()
        .map(|step| {
            let state = check(activity, step.slot, &step.pick, langs, ctx);
            let unpaired = activity == Activity::Conversation
                && matches!(
                    (step.slot, listen_local),
                    (Slot::Translate, Some(false)) | (Slot::LiveTranslate, Some(true))
                );
            let blocking = matches!(
                state,
                Availability::Unknown | Availability::Reserved | Availability::Language
            );
            if unpaired && !blocking {
                Availability::Untried
            } else {
                state
            }
        })
        .collect()
}

/// Un choix possible pour un emplacement, et ce qu'il changerait en plus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub pick: Pick,
    pub sink: Sink,
    pub availability: Availability,
    pub changes: Vec<Change>,
}

/// Choix d'un rôle : les moteurs intégrés (un par modèle Gemini lu chez
/// Google), puis les modèles des services de l'utilisateur qui ont la
/// capacité voulue.
pub(crate) fn role_choices(role: Role, ctx: &Context) -> Vec<Pick> {
    let mut picks: Vec<Pick> = Vec::new();
    for engine in EngineId::BUILTINS {
        if !engine.roles().contains(&role) || engine == EngineId::Server {
            continue;
        }
        match engine {
            EngineId::Gemini(family) => {
                let listed: Vec<&str> = match ctx.gemini_models {
                    Some(list) => list
                        .iter()
                        .filter(|m| m.family == family)
                        .map(|m| m.id.as_str())
                        .collect(),
                    None => family.recommended().to_vec(),
                };
                picks.extend(listed.into_iter().map(|m| Pick::gemini(family, m)));
            }
            EngineId::D3Mini => picks.push(d3_mini_pick()),
            other => picks.push(Pick::engine(other)),
        }
    }
    if let Some(capability) = Capability::for_role(role) {
        for s in ctx.services {
            for m in s.models.iter().filter(|m| m.capability == capability) {
                picks.push(Pick::new(
                    EngineId::Service(s.id.clone()),
                    Some(m.id.clone()),
                ));
            }
        }
    }
    picks
}

/// Choix possibles à cet emplacement : les moteurs intégrés (un par modèle
/// Gemini lu chez Google), puis les modèles des services de l'utilisateur
/// qui ont la capacité voulue. Le choix actuel est toujours proposé, même
/// indisponible : il est gardé, son état dit pourquoi. Chaque offre est
/// jugée dans la chaîne telle qu'elle serait après [`choose`].
pub fn offers(
    activity: Activity,
    slot: Slot,
    chain: &Chain,
    langs: &Langs,
    app: bool,
    ctx: &Context,
) -> Vec<Offer> {
    let mut picks = role_choices(slot.role(), ctx);
    if let Some(chosen) = chain.step(slot).map(|s| &s.pick) {
        match picks.iter_mut().find(|p| p.same_choice(chosen)) {
            Some(p) => *p = chosen.clone(),
            None => picks.insert(0, chosen.clone()),
        }
    }
    picks
        .into_iter()
        .map(|pick| {
            let (after, changes) = choose(activity, chain, slot, pick.clone());
            let steps = if slot.is_assistant() {
                assistant(&after)
            } else {
                active(activity, &after, langs, app)
            };
            let availability = match steps.iter().position(|s| s.slot == slot) {
                // Remplacé à l'usage (siwis hors du français) : son état à lui.
                Some(i) if steps[i].pick == pick => {
                    check_chain(activity, &steps, langs, ctx).swap_remove(i)
                }
                _ => check(activity, slot, &pick, langs, ctx),
            };
            Offer {
                sink: pick.sink(ctx.services),
                pick,
                availability,
                changes,
            }
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::config::{AppSelector, ServiceModel};
    use crate::usages::{self, Usage};
    use crate::validate::{Issue, ValidationContext, validate};

    /// Étapes qui servent d'après une configuration d'essai (ses chaînes
    /// telles qu'elle les dit).
    fn current(cfg: &AppConfig, activity: Activity) -> Vec<Step> {
        active(
            activity,
            &from_config(cfg, activity),
            &langs(cfg, activity),
            cfg.subtitles.app.is_some(),
        )
    }

    /// Machine et comptes d'un essai.
    struct World {
        key: bool,
        installed: bool,
        gpu: bool,
        listing: Option<Vec<GeminiModel>>,
        services: Vec<ServiceConfig>,
    }

    impl World {
        fn ready() -> Self {
            Self {
                key: true,
                installed: true,
                gpu: true,
                listing: None,
                services: Vec::new(),
            }
        }

        fn with<R>(&self, f: impl FnOnce(&Context) -> R) -> R {
            let installed = |_: LocalPart| self.installed;
            let gpu_fits = |_: &EngineId| self.gpu;
            let service_key = |_: &str| self.key;
            f(&Context {
                gemini_key: self.key,
                gemini_models: self.listing.as_deref(),
                services: &self.services,
                service_key: &service_key,
                installed: &installed,
                gpu_fits: &gpu_fits,
                hibiki: HibikiWeights::default(),
            })
        }
    }

    pub(crate) fn service() -> ServiceConfig {
        let model = |id: &str, capability| ServiceModel {
            id: id.into(),
            capability,
            ..ServiceModel::default()
        };
        ServiceConfig {
            id: "s1".into(),
            name: "Mistral".into(),
            protocol: TriageProtocol::Chat,
            base_url: "https://api.mistral.ai/v1".into(),
            models: vec![
                model("mistral-small", Capability::Text),
                model("dec", Capability::Decision),
                model("untested", Capability::Unknown),
            ],
            keyless: false,
        }
    }

    /// Réglages de l'assistant à essayer, dont des choix en sommeil.
    fn assistant_variant(cfg: &mut AppConfig, i: usize) {
        let a = &mut cfg.assistant;
        match i % 4 {
            0 => {}
            1 => {
                a.model = "mistral-small".into();
                a.service = Some("s1".into());
                a.backup_model = Some("gemini-3.5-flash".into());
                a.per_mode = true;
                a.ask_model = "gemini-x".into();
                a.recap_model = "mistral-small".into();
                a.recap_service = Some("s1".into());
                let t = &mut a.triage;
                t.enabled = true;
                t.service = Some("s1".into());
                t.model = "dec".into();
                t.threshold = 40;
                t.backup = Some(DecisionRef {
                    service: None,
                    base_url: "http://127.0.0.1:8899/v1".into(),
                    model: "d3-mini".into(),
                    threshold: 30,
                });
            }
            2 => {
                a.ask_model = "dormant-ask".into();
                a.ask_service = Some("s1".into());
                a.recap_service = Some("s1".into());
                a.backup_service = Some("s1".into());
                a.triage = TriageConfig {
                    enabled: true,
                    service: None,
                    protocol: TriageProtocol::Chat,
                    base_url: "https://gw.example/v1".into(),
                    model: "gw-model".into(),
                    threshold: 55,
                    backup: None,
                };
            }
            _ => {
                a.backup_model = Some(a.model.clone());
                a.triage.enabled = true;
            }
        }
    }

    /// Grille de configurations : moteurs, relais, cases, langues, assistant.
    pub(crate) fn configs() -> Vec<AppConfig> {
        let mut all = Vec::new();
        for flow in [EngineKind::Gemini, EngineKind::Hibiki, EngineKind::Local] {
            for (reader, voice, lang, tts) in [
                (ReaderEngine::Gemini, LocalVoice::Pocket, "fr", 2),
                (ReaderEngine::Gemini, LocalVoice::Siwis, "fr", 0),
                (ReaderEngine::Local, LocalVoice::Siwis, "en", 2),
                (ReaderEngine::Local, LocalVoice::Pocket, "pt-BR", 1),
            ] {
                for (dictation, fallback) in [
                    (DictationEngine::Gemini, None),
                    (DictationEngine::Gemini, Some(LocalAsr::Cohere)),
                    (DictationEngine::Gemini, Some(LocalAsr::Nemotron)),
                    (DictationEngine::Cohere, None),
                    (DictationEngine::Nemotron, Some(LocalAsr::Cohere)),
                ] {
                    for subtitles in [
                        SubtitleEngine::Gemini,
                        SubtitleEngine::Nemotron,
                        SubtitleEngine::Cohere,
                    ] {
                        for (app, translate, speakers, relay) in [
                            (false, true, true, true),
                            (true, false, false, false),
                            (true, true, false, true),
                            (true, true, true, false),
                            (true, false, true, true),
                        ] {
                            for speaker in [SpeakerEngine::Light, SpeakerEngine::Precise] {
                                let mut cfg = AppConfig {
                                    services: vec![service()],
                                    ..AppConfig::default()
                                };
                                cfg.incoming.flow.engine = flow;
                                cfg.incoming.flow.target_lang = Lang::new("de");
                                cfg.incoming.local_voice = "juergen".into();
                                // Écoute et voix locales de l'appli, variées.
                                let n = all.len();
                                if n % 3 == 1 {
                                    cfg.incoming.local_asr = LocalAsr::Cohere;
                                }
                                if n % 5 == 2 {
                                    cfg.incoming.local_reader = LocalVoice::Siwis;
                                }
                                cfg.outgoing.flow.engine = flow;
                                cfg.gemini.outgoing_model = "gemini-out".into();
                                cfg.gemini.subtitles_model = "gemini-sub".into();
                                cfg.reader.engine = reader;
                                cfg.reader.local_voice = voice;
                                cfg.reader.language = Lang::new(lang);
                                cfg.reader.pocket_voice = "marius".into();
                                cfg.gemini.tts_models.truncate(tts);
                                cfg.dictation.engine = dictation;
                                cfg.dictation.fallback = fallback;
                                cfg.dictation.correction = fallback.is_some();
                                cfg.gemini.text_model = "gemini-correct".into();
                                let s = &mut cfg.subtitles;
                                s.engine = subtitles;
                                s.app = app.then(|| "Firefox".to_owned());
                                s.translate = translate;
                                s.speakers = speakers;
                                s.speaker_engine = speaker;
                                s.fallback = relay;
                                assistant_variant(&mut cfg, all.len());
                                all.push(cfg);
                            }
                        }
                    }
                }
            }
        }
        assert_eq!(all.len(), 3 * 4 * 5 * 3 * 5 * 2);
        all
    }

    #[test]
    fn identifiers_round_trip_and_unknown_ones_are_kept() {
        let mut all: Vec<EngineId> = EngineId::BUILTINS.to_vec();
        all.push(EngineId::Service("mistral-1".into()));
        let mut seen = HashSet::new();
        for e in all {
            let id = e.to_string();
            assert!(seen.insert(id.clone()), "identifiant en double : {id}");
            assert_eq!(id.parse::<EngineId>(), Ok(e.clone()));
            let json = serde_json::to_string(&e).unwrap();
            assert_eq!(json, format!("\"{id}\""));
            assert_eq!(serde_json::from_str::<EngineId>(&json).unwrap(), e);
        }
        for bad in [
            "",
            "gemini:",
            "gemini:video",
            "service:",
            "Nemotron",
            "local",
        ] {
            assert!(bad.parse::<EngineId>().is_err(), "{bad} accepté");
            let kept = EngineId::from(bad.to_owned());
            assert_eq!(kept, EngineId::Unknown(bad.into()));
            assert_eq!(kept.to_string(), bad);
        }
    }

    #[test]
    fn every_builtin_has_a_role_and_every_slot_a_default() {
        for e in EngineId::BUILTINS {
            assert!(!e.roles().is_empty(), "{e} sans rôle");
        }
        for f in GeminiFamily::ALL {
            assert!(EngineId::BUILTINS.contains(&EngineId::Gemini(f)));
        }
        for a in Activity::ALL {
            for &slot in a.slots() {
                let pick = default_pick(a, slot, None).unwrap();
                assert!(pick.engine.roles().contains(&slot.role()), "{a:?} {slot:?}");
            }
        }
    }

    fn engine_issue(i: &Issue) -> bool {
        matches!(
            i,
            Issue::UnsupportedPair { .. }
                | Issue::HibikiOnIncoming
                | Issue::HibikiWeightsMissing { .. }
                | Issue::GeminiKeyMissing { .. }
                | Issue::LocalOnOutgoing
                | Issue::LocalTargetUnsupported(_)
                | Issue::LocalVoiceFrenchOnly(_)
                | Issue::LocalListenNeedsLanguage(_)
                | Issue::LocalListenLanguage(..)
                | Issue::LocalMissing(_)
        )
    }

    /// Le registre refuse exactement ce que `validate` refuse, pour les deux
    /// sens de traduction. Langues parlées connues de Nemotron : une autre
    /// n'échoue qu'au démarrage aujourd'hui, le registre la refuse avant.
    #[test]
    fn flows_agree_with_validate() {
        let sources = [None, Some("fr"), Some("en"), Some("de-DE"), Some("ja")];
        let targets = ["fr", "en", "ja", "nl", "pt-BR", "zh-Hans"];
        let mut cases = 0;
        for side in [Side::Incoming, Side::Outgoing] {
            for engine in [EngineKind::Gemini, EngineKind::Hibiki, EngineKind::Local] {
                for source in sources {
                    for target in targets {
                        for (key, present) in
                            [(true, true), (true, false), (false, true), (false, false)]
                        {
                            let mut cfg = AppConfig::default();
                            cfg.incoming.app = Some(AppSelector::Name("Firefox".into()));
                            cfg.incoming.flow.enabled = side == Side::Incoming;
                            cfg.outgoing.flow.enabled = side == Side::Outgoing;
                            let flow = match side {
                                Side::Incoming => &mut cfg.incoming.flow,
                                Side::Outgoing => &mut cfg.outgoing.flow,
                            };
                            flow.engine = engine;
                            flow.source_lang = source.map(Lang::new);
                            flow.target_lang = Lang::new(target);
                            let vctx = ValidationContext {
                                gemini_key_present: key,
                                hibiki_weights_present: present,
                                local_missing: (!present).then(|| "absent".into()),
                            };
                            let refused = validate(&cfg, &vctx).iter().any(engine_issue);
                            let world = World {
                                key,
                                installed: present,
                                ..World::ready()
                            };
                            let a = Activity::from(side);
                            let usable = world.with(|ctx| {
                                check_chain(a, &current(&cfg, a), &langs(&cfg, a), ctx)
                                    .iter()
                                    .all(Availability::usable)
                            });
                            assert_eq!(
                                !refused, usable,
                                "{side:?} {engine:?} {source:?} → {target}, clé {key}, \
                                 modèles {present}"
                            );
                            cases += 1;
                        }
                    }
                }
            }
        }
        assert_eq!(cases, 2 * 3 * 5 * 6 * 4);
    }

    fn usage_parts(u: &Usage) -> HashSet<LocalPart> {
        std::iter::once(&u.choice)
            .chain(&u.backups)
            .flat_map(|e| e.parts.iter().copied())
            .collect()
    }

    fn step_parts(
        steps: &[Step],
        activity: Activity,
        langs: &Langs,
        cfg: &AppConfig,
    ) -> HashSet<LocalPart> {
        steps
            .iter()
            .flat_map(|s| std::iter::once(&s.pick).chain(&s.backups))
            .flat_map(|p| p.engine.parts(activity, langs, cfg.hibiki.weights))
            .map(|(p, _)| p)
            .collect()
    }

    fn catalog_parts(cfg: &AppConfig, activity: Activity) -> HashSet<LocalPart> {
        step_parts(
            &current(cfg, activity),
            activity,
            &langs(cfg, activity),
            cfg,
        )
    }

    fn service_id(p: &Pick) -> Option<String> {
        match &p.engine {
            EngineId::Service(id) => Some(id.clone()),
            _ => None,
        }
    }

    /// Destination et service du choix puis des secours.
    fn routes(step: &Step, cfg: &AppConfig) -> Vec<(Sink, Option<String>)> {
        std::iter::once(&step.pick)
            .chain(&step.backups)
            .map(|p| (p.sink(&cfg.services), service_id(p)))
            .collect()
    }

    fn usage_routes(u: &Usage) -> Vec<(Sink, Option<String>)> {
        std::iter::once(&u.choice)
            .chain(&u.backups)
            .map(|e| (e.sink.clone(), e.service.clone()))
            .collect()
    }

    /// Mêmes modèles locaux, mêmes destinations et mêmes services que
    /// `usages`.
    fn agrees_with_usages(cfg: &AppConfig) {
        let list = usages::usages(cfg, &Chains::from_config(cfg));
        let usage = |name: &str| list.iter().find(|u| u.name == name).unwrap();
        let mut pairs = vec![
            (Activity::AppAudio, usage("Traduction entrante")),
            (Activity::Reading, usage("Lecture à voix haute")),
        ];
        // `usages` compte la voix de la langue entrante même pour le flux
        // sortant en local, que `validate` refuse : écarté.
        if cfg.outgoing.flow.engine != EngineKind::Local {
            pairs.push((Activity::MyVoice, usage("Traduction sortante")));
        }
        for (activity, u) in pairs {
            assert_eq!(catalog_parts(cfg, activity), usage_parts(u), "{activity:?}");
            let first = &current(cfg, activity)[0].pick;
            assert_eq!(first.sink(&cfg.services), u.choice.sink, "{activity:?}");
        }
        let set = |v: Vec<LocalPart>| v.into_iter().collect::<HashSet<_>>();
        assert_eq!(
            catalog_parts(cfg, Activity::Dictation),
            set(usages::dictation_parts(cfg, &Chains::from_config(cfg)))
        );
        assert_eq!(
            catalog_parts(cfg, Activity::Conversation),
            set(usages::subtitles_parts(&cfg.subtitles))
        );
        let listen = &current(cfg, Activity::Conversation)[0].pick;
        assert_eq!(listen.sink(&cfg.services), usage("Sous-titres").choice.sink);

        // Assistant.
        let steps = assistant(&from_config(cfg, Activity::Conversation));
        let [cards, ask, recap, triage] = steps.as_slice() else {
            panic!("{steps:?}")
        };
        if cfg.assistant.per_mode {
            assert_eq!(
                routes(cards, cfg),
                usage_routes(usage(usages::ASSISTANT_CARDS))
            );
            assert_eq!(routes(ask, cfg), usage_routes(usage(usages::ASSISTANT_ASK)));
        } else {
            assert_eq!(
                routes(cards, cfg),
                usage_routes(usage(usages::ASSISTANT_TEXT))
            );
            assert_eq!(routes(ask, cfg), routes(cards, cfg));
        }
        assert_eq!(routes(recap, cfg), usage_routes(usage(usages::RECAP)));
        let tri = usage(usages::ASSISTANT_TRIAGE);
        assert_eq!(routes(triage, cfg), usage_routes(tri));
        let langs = langs(cfg, Activity::Conversation);
        assert_eq!(
            step_parts(
                std::slice::from_ref(triage),
                Activity::Conversation,
                &langs,
                cfg
            ),
            usage_parts(tri)
        );
    }

    #[test]
    fn parts_and_routes_agree_with_usages() {
        for cfg in configs() {
            agrees_with_usages(&cfg);
        }
    }

    /// Chaque champ que les chaînes possèdent, changé : `apply` doit tous
    /// les réécrire.
    pub(crate) fn scrubbed(cfg: &AppConfig) -> AppConfig {
        let mut x = cfg.clone();
        let flip = |o: &Option<String>| match o {
            Some(_) => None,
            None => Some("?".to_owned()),
        };
        let rotate = |e: EngineKind| match e {
            EngineKind::Gemini => EngineKind::Hibiki,
            EngineKind::Hibiki => EngineKind::Local,
            EngineKind::Local => EngineKind::Gemini,
        };
        x.incoming.flow.engine = rotate(x.incoming.flow.engine);
        x.outgoing.flow.engine = rotate(x.outgoing.flow.engine);
        x.incoming.local_voice = "?".into();
        x.incoming.local_asr = match x.incoming.local_asr {
            LocalAsr::Nemotron => LocalAsr::Cohere,
            LocalAsr::Cohere => LocalAsr::Nemotron,
        };
        x.incoming.local_reader = match x.incoming.local_reader {
            LocalVoice::Pocket => LocalVoice::Siwis,
            LocalVoice::Siwis => LocalVoice::Pocket,
        };
        let g = &mut x.gemini;
        for m in [
            &mut g.model,
            &mut g.outgoing_model,
            &mut g.subtitles_model,
            &mut g.transcribe_model,
            &mut g.text_model,
        ] {
            *m = "?".into();
        }
        g.tts_models = vec!["?".into(), "??".into(), "???".into()];
        let r = &mut x.reader;
        r.engine = match r.engine {
            ReaderEngine::Gemini => ReaderEngine::Local,
            ReaderEngine::Local => ReaderEngine::Gemini,
        };
        r.local_voice = match r.local_voice {
            LocalVoice::Pocket => LocalVoice::Siwis,
            LocalVoice::Siwis => LocalVoice::Pocket,
        };
        r.gemini_voice = "?".into();
        r.pocket_voice = "?".into();
        let d = &mut x.dictation;
        d.engine = match d.engine {
            DictationEngine::Gemini => DictationEngine::Cohere,
            DictationEngine::Cohere => DictationEngine::Nemotron,
            DictationEngine::Nemotron => DictationEngine::Gemini,
        };
        d.fallback = match d.fallback {
            Some(_) => None,
            None => Some(LocalAsr::Cohere),
        };
        d.correction = !d.correction;
        let s = &mut x.subtitles;
        s.engine = match s.engine {
            SubtitleEngine::Gemini => SubtitleEngine::Nemotron,
            SubtitleEngine::Nemotron => SubtitleEngine::Cohere,
            SubtitleEngine::Cohere => SubtitleEngine::Gemini,
        };
        s.fallback = !s.fallback;
        s.speakers = !s.speakers;
        s.speaker_engine = match s.speaker_engine {
            SpeakerEngine::Light => SpeakerEngine::Precise,
            SpeakerEngine::Precise => SpeakerEngine::Light,
        };
        s.translate = !s.translate;
        let a = &mut x.assistant;
        a.model = "?".into();
        a.service = flip(&a.service);
        a.backup_model = flip(&a.backup_model);
        a.backup_service = flip(&a.backup_service);
        a.per_mode = !a.per_mode;
        a.ask_model = "?".into();
        a.ask_service = flip(&a.ask_service);
        a.recap_model = "?".into();
        a.recap_service = flip(&a.recap_service);
        let t = &mut a.triage;
        t.enabled = !t.enabled;
        t.service = flip(&t.service);
        t.protocol = match t.protocol {
            TriageProtocol::SystemOne => TriageProtocol::Chat,
            _ => TriageProtocol::SystemOne,
        };
        t.base_url = "?".into();
        t.model = "?".into();
        t.threshold = t.threshold.wrapping_add(7);
        t.backup = match t.backup {
            Some(_) => None,
            None => Some(DecisionRef::default()),
        };
        x
    }

    /// Les champs que seules les activités sur leur chaîne possédaient,
    /// repris de `from` : plus rien ne les projette.
    pub(crate) fn with_chain_run_fields(mut x: AppConfig, from: &AppConfig) -> AppConfig {
        x.dictation.engine = from.dictation.engine;
        x.dictation.fallback = from.dictation.fallback;
        x.dictation.correction = from.dictation.correction;
        x.reader.engine = from.reader.engine;
        x.reader.local_voice = from.reader.local_voice;
        x.reader.gemini_voice = from.reader.gemini_voice.clone();
        x.reader.pocket_voice = from.reader.pocket_voice.clone();
        x.gemini.tts_models = from.gemini.tts_models.clone();
        x.gemini.text_model = from.gemini.text_model.clone();
        x
    }

    /// Configuration → chaînes → fichier → chaînes → configuration : rien ne
    /// se perd, réglages en sommeil compris (la dictée et la lecture restent
    /// dans leur chaîne).
    fn round_trips(cfg: &AppConfig) {
        let chains = Chains::from_config(cfg);
        let text = toml::to_string(&chains).unwrap();
        let back: Chains = toml::from_str(&text).unwrap();
        assert_eq!(back, chains, "{text}");
        let mut rebuilt = scrubbed(cfg);
        assert_eq!(back.project(&mut rebuilt), []);
        assert_eq!(&with_chain_run_fields(rebuilt, cfg), cfg, "{text}");
    }

    #[test]
    fn config_round_trips_through_the_chains() {
        for cfg in configs() {
            round_trips(&cfg);
        }
        round_trips(&AppConfig::default());
        // Champs laissés vides.
        let mut empty = AppConfig::default();
        let g = &mut empty.gemini;
        for m in [
            &mut g.model,
            &mut g.outgoing_model,
            &mut g.subtitles_model,
            &mut g.transcribe_model,
            &mut g.text_model,
        ] {
            m.clear();
        }
        g.tts_models.clear();
        empty.assistant.model.clear();
        empty.assistant.triage.model.clear();
        empty.assistant.triage.base_url.clear();
        for engine in [ReaderEngine::Gemini, ReaderEngine::Local] {
            empty.reader.engine = engine;
            round_trips(&empty);
        }
    }

    /// Essai sur une configuration réelle (copie), si on la donne :
    /// `VOXBRIDGE_CATALOG_CONFIG=<chemin absolu> cargo test -p voxbridge-core
    /// catalog`.
    #[test]
    fn real_config_if_given() {
        let Some(path) = std::env::var_os("VOXBRIDGE_CATALOG_CONFIG") else {
            return;
        };
        let text = std::fs::read_to_string(&path).unwrap();
        let mut cfg: AppConfig = toml::from_str(&text).unwrap();
        cfg.split_languages();
        agrees_with_usages(&cfg);
        round_trips(&cfg);
        eprintln!("{}", toml::to_string(&Chains::from_config(&cfg)).unwrap());
    }

    #[test]
    fn unknown_engines_and_steps_are_kept_as_written() {
        let text = r#"
[[app-audio.steps]]
slot = "listen"
engine = "whisper-9"

[[app-audio.steps]]
slot = "voice"
engine = "pocket"

[[app-audio.steps.backups]]
engine = "future-voice"

[[app-audio.steps]]
slot = "lip-sync"
engine = "x"
"#;
        let chains: Chains = toml::from_str(text).unwrap();
        let c = &chains.app_audio;
        assert_eq!(
            c.step(Slot::Listen).unwrap().pick.engine,
            EngineId::Unknown("whisper-9".into())
        );
        assert_eq!(
            c.step(Slot::Voice).unwrap().backups[0].engine,
            EngineId::Unknown("future-voice".into())
        );
        assert_eq!(c.unread.len(), 1);
        // Les activités absentes du fichier gardent leurs défauts.
        assert_eq!(chains.reading, Chains::default().reading);
        let again = toml::to_string(&chains).unwrap();
        for kept in ["whisper-9", "future-voice", "lip-sync"] {
            assert!(again.contains(kept), "{kept} perdu : {again}");
        }
        assert_eq!(toml::from_str::<Chains>(&again).unwrap(), chains);
        let cfg = AppConfig::default();
        let a = Activity::AppAudio;
        let listen = &c.step(Slot::Listen).unwrap().pick;
        let state = World::ready().with(|ctx| check(a, Slot::Listen, listen, &langs(&cfg, a), ctx));
        assert_eq!(state, Availability::Unknown);
        // Jamais projeté : l'activité garde sa configuration.
        let mut x = cfg.clone();
        assert_eq!(
            apply(&mut x, a, c),
            Err(Unrepresentable::Engine(
                Slot::Listen,
                EngineId::Unknown("whisper-9".into())
            ))
        );
        assert_eq!(x, cfg);
    }

    fn picks(offers: &[Offer]) -> Vec<(String, Option<&str>, &Availability)> {
        offers
            .iter()
            .map(|o| {
                (
                    o.pick.engine.to_string(),
                    o.pick.model.as_deref(),
                    &o.availability,
                )
            })
            .collect()
    }

    fn offer<'a>(offers: &'a [Offer], engine: &str) -> &'a Offer {
        offers
            .iter()
            .find(|o| o.pick.engine.to_string() == engine)
            .unwrap_or_else(|| panic!("{engine} absent de {:?}", picks(offers)))
    }

    fn find<'a>(offers: &'a [Offer], engine: &str) -> &'a Availability {
        &offer(offers, engine).availability
    }

    /// « Tout sur cet ordinateur » depuis la configuration de départ, puis
    /// l'assistant éteint.
    fn all_local(world: &World) -> (AppConfig, Chains, Vec<(Activity, NotLocal)>) {
        let mut cfg = AppConfig::default();
        let mut chains = Chains::default();
        let mut stuck = Vec::new();
        let app = cfg.subtitles.app.is_some();
        for a in [
            Activity::AppAudio,
            Activity::Conversation,
            Activity::Dictation,
            Activity::Reading,
        ] {
            let chain = chain_of(&cfg, &chains, a);
            let langs = langs(&cfg, a);
            match world.with(|cx| keep_local(a, &chain, &langs, app, cx)) {
                Ok(chain) => set_chain(&mut cfg, &mut chains, a, chain).unwrap(),
                Err(why) => stuck.push((a, why)),
            }
        }
        cfg.assistant.solicited = false;
        cfg.assistant.auto = false;
        (cfg, chains, stuck)
    }

    /// Moteur qui sert à `slot`.
    fn serving_engine(cfg: &AppConfig, chains: &Chains, a: Activity, slot: Slot) -> EngineId {
        chain_of(cfg, chains, a)
            .on(slot)
            .unwrap()
            .pick
            .engine
            .clone()
    }

    /// Rien de ce qui passe sur cet ordinateur ne partira en ligne, même
    /// une fois une clé ajoutée.
    #[test]
    fn going_local_sends_nothing_online_even_with_a_key() {
        let (cfg, chains, stuck) = all_local(&World::ready());
        assert_eq!(stuck, vec![]);
        for names in [
            &[usages::INCOMING][..],
            &[
                usages::SUBTITLES,
                usages::SUBTITLES_TRANSLATED,
                usages::SPEAKERS,
            ],
            &[
                usages::DICTATION,
                usages::DICTATION_FIX,
                usages::DICTATION_TRANSLATE,
            ],
            &[usages::READING],
        ] {
            let online = usages::online(&cfg, &chains, names, |_| true);
            assert_eq!(online, usages::Online::default(), "{names:?}");
        }
        for u in usages::usages(&cfg, &chains) {
            if u.name.starts_with("Assistant") {
                assert!(!u.active, "{}", u.name);
            }
        }
        // Seule exception : le résumé, fait sur demande, garde son modèle
        // de texte en ligne (aucun ne tourne ici).
        let recap = usages::online(&cfg, &chains, &[usages::RECAP], |_| true);
        assert_eq!(recap.main, vec!["Google".to_owned()]);
        // Aucun relais vers lui-même : celui de la dictée ne sert que
        // derrière Gemini.
        let dictation = usages::usages(&cfg, &chains)
            .into_iter()
            .find(|u| u.name == usages::DICTATION)
            .unwrap();
        assert!(dictation.backups.is_empty(), "{:?}", dictation.backups);
        // Le premier moteur local de chaque étape (le plus léger).
        assert_eq!(cfg.incoming.flow.engine, EngineKind::Local);
        assert_eq!(cfg.subtitles.engine, SubtitleEngine::Nemotron);
        let (d, r) = (Activity::Dictation, Activity::Reading);
        assert_eq!(
            serving_engine(&cfg, &chains, d, Slot::Listen),
            EngineId::Nemotron
        );
        assert_eq!(
            serving_engine(&cfg, &chains, r, Slot::Voice).place(),
            Place::Local
        );
        // Rien n'est allumé au passage.
        let start = AppConfig::default();
        assert_eq!(cfg.dictation.enabled, start.dictation.enabled);
        assert_eq!(cfg.incoming.flow.enabled, start.incoming.flow.enabled);
        // Déjà sur cette machine : rien ne change.
        let app = cfg.subtitles.app.is_some();
        for a in [
            Activity::AppAudio,
            Activity::Conversation,
            Activity::Dictation,
            Activity::Reading,
        ] {
            let chain = chain_of(&cfg, &chains, a);
            let again = World::ready()
                .with(|cx| keep_local(a, &chain, &langs(&cfg, a), app, cx))
                .unwrap();
            assert_eq!(again, chain, "{a:?}");
        }
    }

    /// Sans carte graphique assez grande, le son d'une appli reste en ligne
    /// (Hy-MT3 ne tournerait pas) ; le reste passe quand même ici.
    #[test]
    fn going_local_without_a_card_keeps_the_app_online() {
        let world = World {
            gpu: false,
            ..World::ready()
        };
        let (cfg, chains, stuck) = all_local(&world);
        assert_eq!(
            stuck,
            vec![(
                Activity::AppAudio,
                NotLocal {
                    slot: Slot::Translate,
                    local: Some(Availability::Gpu),
                }
            )]
        );
        assert_ne!(cfg.incoming.flow.engine, EngineKind::Local);
        let voice = serving_engine(&cfg, &chains, Activity::Reading, Slot::Voice);
        assert_eq!(voice.place(), Place::Local);
    }

    fn offers_for(cfg: &AppConfig, a: Activity, slot: Slot, world: &World) -> Vec<Offer> {
        let chain = from_config(cfg, a);
        let app = cfg.subtitles.app.is_some();
        world.with(|ctx| offers(a, slot, &chain, &langs(cfg, a), app, ctx))
    }

    /// Un modèle de service : connu par son identifiant ou un alias, refusé,
    /// absent de la liste, ou d'un service retiré depuis.
    #[test]
    fn a_service_model_says_why_it_cannot_serve() {
        let mut mistral = service();
        mistral.models[0].aliases = vec!["mistral-small-latest".into()];
        mistral.models[1].refused = true;
        let world = World {
            services: vec![mistral],
            ..World::ready()
        };
        let state = |id: &str, model: &str, wanted| {
            world.with(|ctx| service_state(&id.to_owned(), Some(model), wanted, ctx))
        };
        let text = Capability::Text;
        assert_eq!(state("s1", "mistral-small", text), State::Ready);
        assert_eq!(state("s1", "mistral-small-latest", text), State::Ready);
        assert_eq!(state("s1", "dec", Capability::Decision), State::Refused);
        assert_eq!(state("s1", "retiré-de-la-liste", text), State::NotListed);
        assert_eq!(state("s2", "mistral-small", text), State::ServiceGone);
    }

    #[test]
    fn dictation_translates_into_english_only_when_asked() {
        let mut cfg = AppConfig::default();
        cfg.dictation.enabled = true;
        let d = Activity::Dictation;
        let mut chains = Chains::default();
        let chain = chain_of(&cfg, &chains, d);
        // Au départ : aucune étape, la carte n'est pas demandée.
        assert_eq!(chain.step(Slot::Translate), None);
        assert_eq!(langs(&cfg, d).target, Some(Lang::new("en")));
        assert!(!usages::dictation_parts(&cfg, &chains).contains(&LocalPart::HyMt3));

        let (on, changes) = switch(d, &chain, Slot::Translate, true);
        assert_eq!(changes, vec![]);
        assert_eq!(
            on.on(Slot::Translate).map(|s| s.pick.clone()),
            Some(Pick::engine(EngineId::HyMt3))
        );
        *chains.get_mut(d) = on.clone();
        assert!(usages::dictation_parts(&cfg, &chains).contains(&LocalPart::HyMt3));
        // Une dictée qui traduit ici n'envoie pas la traduction en ligne.
        let sent = usages::online(&cfg, &chains, &[usages::DICTATION_TRANSLATE], |_| true);
        assert_eq!(sent, usages::Online::default());

        // Éteinte, l'étape reste en mémoire et ne sert plus.
        let (off, _) = switch(d, &on, Slot::Translate, false);
        *chains.get_mut(d) = off;
        let chain = chain_of(&cfg, &chains, d);
        assert!(chain.step(Slot::Translate).is_some() && chain.on(Slot::Translate).is_none());
        assert!(!usages::dictation_parts(&cfg, &chains).contains(&LocalPart::HyMt3));

        // Seul Hy-MT3 a été essayé.
        let ready: Vec<EngineId> = offers_for(&cfg, d, Slot::Translate, &World::ready())
            .into_iter()
            .filter(|o| o.availability == Availability::Ready)
            .map(|o| o.pick.engine)
            .collect();
        assert_eq!(ready, [EngineId::HyMt3]);
    }

    #[test]
    fn app_audio_offers_only_what_was_measured() {
        let mut cfg = AppConfig::default();
        cfg.incoming.flow.engine = EngineKind::Local;
        // Cohere ne détecte pas la langue : donnée ici.
        cfg.incoming.flow.source_lang = Some(Lang::new("en"));
        let a = Activity::AppAudio;
        let w = World::ready();
        let listen = offers_for(&cfg, a, Slot::Listen, &w);
        assert_eq!(find(&listen, "nemotron"), &Availability::Ready);
        assert_eq!(find(&listen, "cohere"), &Availability::Untried);
        assert_eq!(find(&listen, "gemini:transcribe"), &Availability::Untried);
        let voice = offers_for(&cfg, a, Slot::Voice, &w);
        assert_eq!(find(&voice, "pocket"), &Availability::Ready);
        // siwis ne parle que français, et n'a jamais servi ici.
        assert_eq!(find(&voice, "siwis"), &Availability::Untried);
        let interpret = offers_for(&cfg, a, Slot::Interpret, &w);
        assert_eq!(find(&interpret, "hibiki"), &Availability::Reserved);
        let gemini = offer(&interpret, "gemini:translate");
        assert_eq!(gemini.availability, Availability::Model(State::ListUnknown));
        // Passer en interprète met la chaîne étage par étage en mémoire.
        assert_eq!(
            gemini.changes,
            [Slot::Listen, Slot::Translate, Slot::Voice]
                .map(|slot| Change::Switched { slot, on: false })
        );
    }

    #[test]
    fn missing_models_card_and_languages() {
        let mut cfg = AppConfig::default();
        cfg.incoming.flow.engine = EngineKind::Local;
        cfg.incoming.flow.target_lang = Lang::new("nl");
        let a = Activity::AppAudio;
        let steps = current(&cfg, a);
        let states = |w: World| w.with(|ctx| check_chain(a, &steps, &langs(&cfg, a), ctx));
        assert_eq!(
            states(World {
                installed: false,
                ..World::ready()
            }),
            vec![
                Availability::Download(vec![LocalPart::Nemotron, LocalPart::Silero]),
                Availability::Download(vec![LocalPart::HyMt3]),
                Availability::Download(vec![LocalPart::PocketLanguage("nl")]),
            ]
        );
        assert_eq!(
            states(World {
                gpu: false,
                ..World::ready()
            })[1],
            Availability::Gpu
        );
        cfg.incoming.flow.target_lang = Lang::new("ja");
        let ja = World::ready().with(|ctx| check_chain(a, &steps, &langs(&cfg, a), ctx));
        // Hy-MT3 traduit vers le japonais, Pocket ne le parle pas.
        assert_eq!(ja[1], Availability::Ready);
        assert_eq!(ja[2], Availability::Language);
        // Cohere ne détecte pas la langue : il la lui faut.
        cfg.dictation.engine = DictationEngine::Cohere;
        cfg.dictation.language = Lang::new(Lang::AUTO);
        let d = Activity::Dictation;
        let dictation =
            World::ready().with(|ctx| check_chain(d, &current(&cfg, d), &langs(&cfg, d), ctx));
        assert_eq!(dictation[0], Availability::Language);
    }

    #[test]
    fn subtitle_translation_follows_the_listening_engine() {
        let mut cfg = AppConfig::default();
        let s = &mut cfg.subtitles;
        s.app = Some("Firefox".into());
        s.translate = true;
        s.engine = SubtitleEngine::Nemotron;
        let a = Activity::Conversation;
        let w = World::ready();
        assert_eq!(current(&cfg, a)[1].slot, Slot::Translate);
        let translate = offers_for(&cfg, a, Slot::Translate, &w);
        assert_eq!(find(&translate, "hy-mt3"), &Availability::Ready);
        // Traduire le texte avec un modèle de texte : jamais essayé.
        assert_eq!(find(&translate, "gemini:text"), &Availability::Untried);
        // Live Translate demande l'écoute Gemini : elle la remplace, et le
        // dit ; le modèle retenu de la transcription revient.
        cfg.gemini.transcribe_model = "gemini-retenu".into();
        let live = offers_for(&cfg, a, Slot::LiveTranslate, &w);
        let o = offer(&live, "gemini:translate");
        assert!(o.availability.usable(), "{:?}", o.availability);
        assert_eq!(
            o.changes,
            vec![Change::Replaced {
                slot: Slot::Listen,
                from: Pick::engine(EngineId::Nemotron),
                to: Pick::gemini(GeminiFamily::Transcribe, "gemini-retenu"),
            }]
        );
        // Écoute Gemini : Hy-MT3 ramène une écoute locale.
        cfg.subtitles.engine = SubtitleEngine::Gemini;
        assert_eq!(current(&cfg, a)[1].slot, Slot::LiveTranslate);
        let translate = offers_for(&cfg, a, Slot::Translate, &w);
        let hy = offer(&translate, "hy-mt3");
        assert_eq!(hy.availability, Availability::Ready);
        assert!(matches!(
            hy.changes.as_slice(),
            [Change::Replaced { slot: Slot::Listen, to, .. }] if to.engine == EngineId::Nemotron
        ));
        let both = w.with(|ctx| check_chain(a, &current(&cfg, a), &langs(&cfg, a), ctx));
        assert!(both.iter().all(Availability::usable), "{both:?}");
    }

    #[test]
    fn gemini_models_come_from_the_listing_and_the_choice_is_kept() {
        let mut cfg = AppConfig::default();
        cfg.gemini.transcribe_model = "gemini-old-transcribe".into();
        let listing = vec![
            GeminiModel {
                id: "gemini-9-transcribe-live".into(),
                family: GeminiFamily::Transcribe,
            },
            GeminiModel {
                id: "gemini-9-flash".into(),
                family: GeminiFamily::Text,
            },
        ];
        let world = World {
            listing: Some(listing),
            ..World::ready()
        };
        let a = Activity::Dictation;
        let list = offers_for(&cfg, a, Slot::Listen, &world);
        let gemini: Vec<_> = list
            .iter()
            .filter(|o| o.sink == Sink::Google)
            .map(|o| (o.pick.model.as_deref().unwrap(), &o.availability))
            .collect();
        assert_eq!(
            gemini,
            vec![
                (
                    "gemini-old-transcribe",
                    &Availability::Model(State::NotListed)
                ),
                ("gemini-9-transcribe-live", &Availability::Ready),
            ]
        );
        let no_key = World {
            key: false,
            ..World::ready()
        };
        let list = offers_for(&cfg, a, Slot::Listen, &no_key);
        assert_eq!(
            find(&list, "gemini:transcribe"),
            &Availability::Model(State::NoKey)
        );
    }

    #[test]
    fn user_services_are_offered_where_their_capability_serves() {
        let world = World {
            services: vec![service()],
            ..World::ready()
        };
        let mut cfg = AppConfig {
            services: vec![service()],
            ..AppConfig::default()
        };
        cfg.dictation.correction = true;
        let correct = offers_for(&cfg, Activity::Dictation, Slot::Correct, &world);
        let mistral: Vec<_> = correct
            .iter()
            .filter(|o| o.pick.engine == EngineId::Service("s1".into()))
            .collect();
        assert_eq!(mistral.len(), 1, "seuls les modèles de texte reconnus");
        assert_eq!(mistral[0].pick.model.as_deref(), Some("mistral-small"));
        assert_eq!(mistral[0].sink, Sink::Remote("api.mistral.ai".into()));
        // La correction de la dictée par un service n'a jamais été essayée.
        assert_eq!(mistral[0].availability, Availability::Untried);
        let c = Activity::Conversation;
        let cards = offers_for(&cfg, c, Slot::Cards, &world);
        assert_eq!(find(&cards, "service:s1"), &Availability::Ready);
        let triage = offers_for(&cfg, c, Slot::Triage, &world);
        let dec = offer(&triage, "service:s1");
        assert_eq!(dec.pick.model.as_deref(), Some("dec"));
        assert_eq!(dec.availability, Availability::Ready);
        assert_eq!(find(&triage, "d3-mini"), &Availability::Ready);
        let no_card = World {
            gpu: false,
            ..World::ready()
        };
        let triage = offers_for(&cfg, c, Slot::Triage, &no_card);
        assert_eq!(find(&triage, "d3-mini"), &Availability::Gpu);
    }

    /// Un serveur déclaré sans clé sert sans ; déclaré avec une clé, il
    /// attend la sienne. Sur cet ordinateur, rien ne lui part en ligne.
    #[test]
    fn a_keyless_server_serves_without_a_key() {
        let model = |id: &str, capability| ServiceModel {
            id: id.into(),
            capability,
            ..ServiceModel::default()
        };
        let at_home = |keyless| ServiceConfig {
            id: "l1".into(),
            name: "Serveur maison".into(),
            protocol: TriageProtocol::Chat,
            base_url: "http://127.0.0.1:8931/v1".into(),
            models: vec![
                model("texte", Capability::Text),
                model("ecoute", Capability::Transcription),
                ServiceModel {
                    voices: vec!["alba".into()],
                    ..model("voix", Capability::Speech)
                },
            ],
            keyless,
        };
        for keyless in [true, false] {
            let world = World {
                key: false,
                services: vec![at_home(keyless)],
                ..World::ready()
            };
            let cfg = AppConfig {
                services: vec![at_home(keyless)],
                ..AppConfig::default()
            };
            let expected = if keyless {
                Availability::Ready
            } else {
                Availability::Model(State::NoKey)
            };
            for (a, slot, m) in [
                (Activity::Dictation, Slot::Listen, "ecoute"),
                (Activity::Reading, Slot::Voice, "voix"),
                (Activity::Conversation, Slot::Cards, "texte"),
            ] {
                let offers = offers_for(&cfg, a, slot, &world);
                let o = offers
                    .iter()
                    .find(|o| o.pick.model.as_deref() == Some(m))
                    .expect("offert");
                assert_eq!(o.availability, expected, "{m}, sans clé : {keyless}");
                assert_eq!(o.sink, Sink::Local, "{m}");
            }
        }
        // Un serveur System One n'a jamais besoin de clé.
        let decider = ServiceConfig {
            protocol: TriageProtocol::SystemOne,
            ..at_home(false)
        };
        assert!(!decider.needs_key() && !at_home(true).needs_key() && at_home(false).needs_key());
    }

    #[test]
    fn services_listen_and_speak_where_measured() {
        let model = |id: &str, capability| ServiceModel {
            id: id.into(),
            capability,
            ..ServiceModel::default()
        };
        let gateway = ServiceConfig {
            id: "s2".into(),
            name: "Passerelle".into(),
            protocol: TriageProtocol::Chat,
            base_url: "https://passerelle.exemple/v1".into(),
            models: vec![
                model("texte", Capability::Text),
                model("ecoute", Capability::Transcription),
                ServiceModel {
                    voices: vec!["ff_siwis".into()],
                    ..model("voix", Capability::Speech)
                },
            ],
            keyless: false,
        };
        let decider = ServiceConfig {
            id: "s3".into(),
            name: "Décision".into(),
            protocol: TriageProtocol::SystemOne,
            base_url: "http://127.0.0.1:8899/v1".into(),
            models: Vec::new(),
            keyless: false,
        };
        let services = vec![gateway, decider];
        let world = World {
            services: services.clone(),
            ..World::ready()
        };
        let cfg = AppConfig {
            services,
            ..AppConfig::default()
        };
        let of = |offers: &[Offer]| -> Vec<(Option<String>, Availability)> {
            offers
                .iter()
                .filter(|o| o.pick.engine == EngineId::Service("s2".into()))
                .map(|o| (o.pick.model.clone(), o.availability.clone()))
                .collect()
        };
        let listen = offers_for(&cfg, Activity::Dictation, Slot::Listen, &world);
        assert_eq!(of(&listen), [(Some("ecoute".into()), Availability::Ready)]);
        let voice = offers_for(&cfg, Activity::Reading, Slot::Voice, &world);
        assert_eq!(of(&voice), [(Some("voix".into()), Availability::Ready)]);
        // Les sous-titres n'écoutent pas encore par un service.
        let captions = offers_for(&cfg, Activity::Conversation, Slot::Listen, &world);
        assert_eq!(
            of(&captions),
            [(Some("ecoute".into()), Availability::Untried)]
        );
        // Un modèle qui fait autre chose, un serveur System One hors du tri.
        let state =
            |a, slot, pick: Pick| world.with(|ctx| check(a, slot, &pick, &langs(&cfg, a), ctx));
        let wrong = Availability::Model(State::WrongKind);
        let s2 = |m: &str| Pick::new(EngineId::Service("s2".into()), Some(m.into()));
        assert_eq!(state(Activity::Dictation, Slot::Listen, s2("voix")), wrong);
        assert_eq!(state(Activity::Reading, Slot::Voice, s2("texte")), wrong);
        assert_eq!(
            state(Activity::Conversation, Slot::Cards, s2("ecoute")),
            wrong
        );
        let s3 = Pick::new(EngineId::Service("s3".into()), Some("d3-mini".into()));
        assert_eq!(
            state(Activity::Conversation, Slot::Cards, s3.clone()),
            wrong
        );
        assert_eq!(
            state(Activity::Conversation, Slot::Triage, s3),
            Availability::Model(State::Unchecked)
        );
    }

    #[test]
    fn capabilities_tell_what_they_serve() {
        use Capability as C;
        assert_eq!(C::Speech.serves(C::Speech), Some(true));
        assert_eq!(C::Text.serves(C::Transcription), Some(false));
        assert_eq!(C::Transcription.serves(C::Text), Some(false));
        // Décision et texte : l'essai ne les sépare pas toujours.
        assert_eq!(C::Decision.serves(C::Text), None);
        assert_eq!(C::Unknown.serves(C::Speech), None);
    }

    #[test]
    fn hibiki_serves_my_voice_only() {
        let mut cfg = AppConfig::default();
        cfg.outgoing.flow.engine = EngineKind::Hibiki;
        cfg.outgoing.flow.source_lang = Some(Lang::new("fr"));
        cfg.incoming.flow.engine = EngineKind::Hibiki;
        let state =
            |a| World::ready().with(|ctx| check_chain(a, &current(&cfg, a), &langs(&cfg, a), ctx));
        assert_eq!(state(Activity::MyVoice), vec![Availability::Ready]);
        assert_eq!(state(Activity::AppAudio), vec![Availability::Reserved]);
    }

    #[test]
    fn switching_modes_keeps_both_sides_in_memory() {
        let cfg = AppConfig::default();
        let a = Activity::AppAudio;
        let chain = from_config(&cfg, a);
        // Étage par étage : la chaîne locale gardée revient, l'interprète
        // Gemini se met en mémoire avec son modèle.
        let (local, changes) = switch(a, &chain, Slot::Interpret, false);
        assert_eq!(
            changes,
            [Slot::Listen, Slot::Translate, Slot::Voice]
                .map(|slot| Change::Switched { slot, on: true })
        );
        let mut x = cfg.clone();
        apply(&mut x, a, &local).unwrap();
        assert_eq!(x.incoming.flow.engine, EngineKind::Local);
        assert_eq!(x.gemini.model, cfg.gemini.model);
        let (back, _) = switch(a, &local, Slot::Interpret, true);
        assert_eq!(back, chain);
        // Ma voix n'a pas de chaîne locale gardée : ajoutée par défaut, et dite.
        let m = Activity::MyVoice;
        let (steps, changes) = switch(m, &from_config(&cfg, m), Slot::Listen, true);
        assert!(changes.contains(&Change::Added {
            slot: Slot::Translate,
            pick: Pick::engine(EngineId::HyMt3)
        }));
        assert!(changes.contains(&Change::Switched {
            slot: Slot::Interpret,
            on: false
        }));
        let state = World::ready().with(|ctx| {
            check_chain(
                m,
                &active(m, &steps, &langs(&cfg, m), false),
                &langs(&cfg, m),
                ctx,
            )
        });
        assert!(state.contains(&Availability::Untried), "{state:?}");
    }

    #[test]
    fn a_model_left_behind_comes_back() {
        let mut cfg = AppConfig::default();
        cfg.gemini.outgoing_model = "gemini-mine".into();
        let m = Activity::MyVoice;
        let chain = from_config(&cfg, m);
        let (hibiki, _) = choose(m, &chain, Slot::Interpret, Pick::engine(EngineId::Hibiki));
        let step = hibiki.step(Slot::Interpret).unwrap();
        assert_eq!(
            step.remembered
                .get(&EngineId::Gemini(GeminiFamily::Translate))
                .map(String::as_str),
            Some("gemini-mine")
        );
        let (gemini, _) = choose(
            m,
            &hibiki,
            Slot::Interpret,
            Pick::engine(EngineId::Gemini(GeminiFamily::Translate)),
        );
        assert_eq!(gemini, chain);
    }

    #[test]
    fn reading_voices_form_a_list() {
        let cfg = AppConfig::default();
        let r = Activity::Reading;
        let chain = from_config(&cfg, r);
        let tts: Vec<Pick> = cfg
            .gemini
            .tts_models
            .iter()
            .map(|m| Pick::gemini(GeminiFamily::Speech, m))
            .collect();
        let pocket = Pick::engine(EngineId::Pocket);
        let voice = |c: &Chain| {
            let s = c.step(Slot::Voice).unwrap();
            (s.pick.clone(), s.backups.clone())
        };
        // La voix locale en tête : les modèles Gemini dorment derrière.
        let (local, _) = choose(r, &chain, Slot::Voice, pocket.clone());
        assert_eq!(voice(&local), (pocket.clone(), tts.clone()));
        // Un modèle Gemini : les autres puis la voix locale le relaient.
        let (second, _) = choose(r, &local, Slot::Voice, tts[1].clone());
        assert_eq!(
            voice(&second),
            (tts[1].clone(), vec![tts[0].clone(), pocket.clone()])
        );
        // Un service : la voix qu'il remplace le relaie (une seule, comme la
        // page le montre), puis la voix locale, en dernier.
        let service = Pick::new(EngineId::Service("s1".into()), Some("voix".into()));
        let (third, _) = choose(r, &second, Slot::Voice, service.clone());
        assert_eq!(
            voice(&third),
            (service.clone(), vec![tts[1].clone(), pocket.clone()])
        );
        // Revenir à Gemini : le service devient le relais.
        let (fourth, _) = choose(r, &third, Slot::Voice, tts[0].clone());
        assert_eq!(voice(&fourth), (tts[0].clone(), vec![service, pocket]));
    }

    #[test]
    fn voices_belong_to_an_engine_or_to_a_service_model() {
        let mut step = Step::new(Slot::Voice, Pick::engine(EngineId::Pocket));
        let gemini = |m: &str| Pick::gemini(GeminiFamily::Speech, m);
        let service = |m: &str| Pick::new(EngineId::Service("s1".into()), Some(m.into()));
        step.set_voice(&gemini("flash"), "Kore");
        step.set_voice(&service("kokoro"), "ff_siwis");
        step.set_voice(&service("hexgrad/kokoro-82m"), "af_bella");
        // Une voix Gemini vaut pour tous ses modèles, pas celle d'un service.
        assert_eq!(step.voice(&gemini("pro")), Some("Kore"));
        assert_eq!(step.voice(&service("kokoro")), Some("ff_siwis"));
        assert_eq!(step.voice(&service("eleven")), None);
        // Relue telle quelle, « / » d'un modèle compris.
        let text = toml::to_string(&step).unwrap();
        assert!(
            text.contains("\"service:s1/hexgrad/kokoro-82m\" = \"af_bella\""),
            "{text}"
        );
        assert_eq!(toml::from_str::<Step>(&text).unwrap(), step);
    }

    /// La voix d'un modèle de service : la choisie s'il la liste ou ne liste
    /// rien, sinon sa première ; Gemini et Pocket ont celle de départ.
    #[test]
    fn a_service_voice_is_one_the_model_lists() {
        let listing = |voices: &[&str]| ServiceConfig {
            id: "s1".into(),
            models: vec![ServiceModel {
                id: "tts".into(),
                aliases: vec!["tts-latest".into()],
                capability: Capability::Speech,
                voices: voices.iter().map(|v| (*v).to_owned()).collect(),
                ..ServiceModel::default()
            }],
            ..ServiceConfig::default()
        };
        let tts = Pick::new(EngineId::Service("s1".into()), Some("tts".into()));
        let mut step = Step::new(Slot::Voice, tts.clone());
        let voice = |step: &Step, services: &[ServiceConfig]| step.voice_or_default(&tts, services);
        assert_eq!(
            voice(&step, &[listing(&["alloy", "nova"])]).as_deref(),
            Some("alloy")
        );
        assert_eq!(voice(&step, &[listing(&[])]), None);
        step.set_voice(&tts, "nova");
        assert_eq!(
            voice(&step, &[listing(&["alloy", "nova"])]).as_deref(),
            Some("nova")
        );
        assert_eq!(voice(&step, &[listing(&[])]).as_deref(), Some("nova"));
        step.set_voice(&tts, " ");
        assert_eq!(voice(&step, &[listing(&[])]), None);
        step.set_voice(&tts, "nova");
        // Plus dans la liste : la première.
        assert_eq!(voice(&step, &[listing(&["echo"])]).as_deref(), Some("echo"));
        // Modèle désigné par un autre nom.
        let alias = Pick::new(EngineId::Service("s1".into()), Some("tts-latest".into()));
        assert!(service_model(&alias, &[listing(&[])]).is_some());
        assert_eq!(
            step.voice_or_default(&Pick::engine(EngineId::Pocket), &[])
                .as_deref(),
            Some(POCKET_DEFAULT_VOICE)
        );
    }

    /// Tout choix mesuré (ni « non essayé », ni langue, ni réservé) se
    /// projette dans la configuration actuelle, que l'exécution lit encore.
    #[test]
    fn every_measured_choice_projects_into_the_current_config() {
        let world = World {
            services: vec![service()],
            ..World::ready()
        };
        let mut checked = 0;
        for cfg in configs().into_iter().step_by(37) {
            for a in Activity::ALL.into_iter().filter(|a| !a.runs_on_chain()) {
                let chain = from_config(&cfg, a);
                for &slot in a.slots() {
                    for o in offers_for(&cfg, a, slot, &world) {
                        if matches!(
                            o.availability,
                            Availability::Untried
                                | Availability::Language
                                | Availability::Reserved
                                | Availability::Unknown
                        ) {
                            continue;
                        }
                        let (after, _) = choose(a, &chain, slot, o.pick.clone());
                        let mut x = cfg.clone();
                        assert_eq!(
                            apply(&mut x, a, &after),
                            Ok(()),
                            "{a:?} {slot:?} {} {:?}",
                            o.pick.engine,
                            o.pick.model
                        );
                        checked += 1;
                    }
                }
            }
        }
        assert!(checked > 500, "{checked}");
    }

    #[test]
    fn dictation_and_subtitles_each_keep_their_transcription_model() {
        let mut cfg = AppConfig::default();
        cfg.dictation.engine = DictationEngine::Gemini;
        cfg.subtitles.engine = SubtitleEngine::Gemini;
        let d = Activity::Dictation;
        let mut chains = Chains::from_config(&cfg);
        let pick = Pick::gemini(GeminiFamily::Transcribe, "gemini-autre");
        *chains.get_mut(d) = choose(d, chains.get(d), Slot::Listen, pick.clone()).0;
        // La projection n'écrit que celui des sous-titres.
        let mut x = cfg.clone();
        assert_eq!(chains.project(&mut x), []);
        assert_eq!(x, cfg);
        // Un autre modèle pour les sous-titres : la dictée garde le sien.
        let mut now = x.clone();
        now.gemini.transcribe_model = "gemini-sous-titres".into();
        let next = chains.refresh(&x, &now);
        assert_eq!(next.get(d).step(Slot::Listen).unwrap().pick, pick);
        assert_eq!(chain_of(&now, &next, d), *next.get(d));
        let c = Activity::Conversation;
        let listen = chain_of(&now, &next, c)
            .step(Slot::Listen)
            .unwrap()
            .pick
            .clone();
        assert_eq!(
            listen,
            Pick::gemini(GeminiFamily::Transcribe, "gemini-sous-titres")
        );
        // Derrière un moteur local, celui retenu en sommeil s'écrit.
        cfg.subtitles.engine = SubtitleEngine::Nemotron;
        let mut x = scrubbed(&cfg);
        assert_eq!(apply(&mut x, c, &from_config(&cfg, c)), Ok(()));
        assert_eq!(x.gemini.transcribe_model, cfg.gemini.transcribe_model);
    }

    /// Une étape qui sert : emplacement, choix, relais effectifs et voix.
    type Serving = (Slot, Pick, Vec<Pick>, BTreeMap<VoiceKey, String>);

    /// Ce qui sert d'une chaîne (les modèles retenus en sommeil ne comptent
    /// pas).
    fn what_serves(a: Activity, c: &Chain, cfg: &AppConfig) -> Vec<Serving> {
        let mut steps = active(a, c, &langs(cfg, a), cfg.subtitles.app.is_some());
        if a == Activity::Conversation {
            steps.extend(assistant(c).into_iter().filter(|s| s.on));
        }
        steps
            .into_iter()
            .map(|s| (s.slot, s.pick, s.backups, s.voices))
            .collect()
    }

    /// Le sens inverse : toute chaîne obtenue par un choix ou une bascule,
    /// une fois projetée, se relit et fait exactement ce qu'elle disait.
    /// Les bascules permises se projettent toujours.
    #[test]
    fn projected_chains_do_what_they_say() {
        let world = World {
            services: vec![service()],
            ..World::ready()
        };
        let mut grid: Vec<AppConfig> = configs().into_iter().step_by(23).collect();
        grid.push(AppConfig::default());
        let (mut compared, mut refused) = (0, 0);
        for cfg in &grid {
            for a in Activity::ALL.into_iter().filter(|a| !a.runs_on_chain()) {
                let chain = from_config(cfg, a);
                for &slot in a.slots() {
                    let mut results: Vec<(Chain, bool)> = offers_for(cfg, a, slot, &world)
                        .into_iter()
                        .map(|o| (choose(a, &chain, slot, o.pick).0, false))
                        .collect();
                    for on in [true, false] {
                        let must = on || a.can_turn_off(slot);
                        results.push((switch(a, &chain, slot, on).0, must));
                    }
                    for (after, must) in results {
                        let mut x = cfg.clone();
                        match apply(&mut x, a, &after) {
                            Ok(()) => {
                                assert_eq!(
                                    what_serves(a, &after, &x),
                                    what_serves(a, &from_config(&x, a), &x),
                                    "{a:?} {slot:?}"
                                );
                                compared += 1;
                            }
                            Err(e) => {
                                assert!(!must, "{a:?} {slot:?} : {e:?}");
                                assert_eq!(&x, cfg);
                                refused += 1;
                            }
                        }
                    }
                }
            }
        }
        assert!(compared > 2000 && refused > 100, "{compared} {refused}");
    }

    #[test]
    fn steps_that_must_serve_cannot_be_turned_off() {
        let cfg = AppConfig::default();
        for (a, slot) in [
            (Activity::Conversation, Slot::Listen),
            (Activity::Conversation, Slot::Cards),
            (Activity::Dictation, Slot::Listen),
            (Activity::Reading, Slot::Voice),
        ] {
            let chain = from_config(&cfg, a);
            assert_eq!(switch(a, &chain, slot, false), (chain.clone(), Vec::new()));
            // Écrite éteinte à la main : jamais projetée, ou elle sert quand
            // même (activité sur sa chaîne).
            let mut off = chain.clone();
            off.step_mut(slot).unwrap().on = false;
            if a.runs_on_chain() {
                let mut chains = Chains::default();
                *chains.get_mut(a) = off;
                assert_eq!(chain_of(&cfg, &chains, a), chain);
                continue;
            }
            let mut x = cfg.clone();
            assert_eq!(apply(&mut x, a, &off), Err(Unrepresentable::Missing(slot)));
            assert_eq!(x, cfg);
        }
        // Interprète et chaîne étage par étage en même temps.
        let a = Activity::AppAudio;
        let mut both = from_config(&cfg, a);
        both.step_mut(Slot::Translate).unwrap().on = true;
        assert_eq!(
            apply(&mut cfg.clone(), a, &both),
            Err(Unrepresentable::WithInterpreter(Slot::Translate))
        );
        // Un tri absent du fichier ne sert pas.
        let c = Activity::Conversation;
        let mut x = cfg.clone();
        x.assistant.triage.enabled = true;
        let mut chain = from_config(&x, c);
        chain.steps.retain(|s| s.slot != Slot::Triage);
        assert_eq!(apply(&mut x, c, &chain), Ok(()));
        assert!(!x.assistant.triage.enabled);
        // Un résumé éteint suit « à dire » : projeté sans modèle à lui.
        let mut x = cfg.clone();
        x.assistant.recap_model = "gemini-recap".into();
        let (chain, _) = switch(c, &from_config(&x, c), Slot::Recap, false);
        assert_eq!(apply(&mut x, c, &chain), Ok(()));
        assert_eq!(
            (x.assistant.recap_model.as_str(), &x.assistant.recap_service),
            ("", &None)
        );
    }

    /// Les réglages de l'assistant de la page Conversation survivent à la
    /// relecture : « Comme les fiches », le résumé « comme À dire », les deux
    /// seuils ; un autre modèle de tri repart du seuil de départ, et son
    /// secours, s'il devient le choix, n'en est plus un.
    #[test]
    fn assistant_settings_are_written_and_read_back() {
        let c = Activity::Conversation;
        let mut cfg = AppConfig {
            services: vec![service()],
            ..AppConfig::default()
        };
        let reread = |cfg: &mut AppConfig| {
            let chain = from_config(cfg, c);
            apply(cfg, c, &chain).unwrap();
        };
        let start = TriageConfig::local().threshold;
        // « Comme les fiches » : à dire suit les fiches.
        cfg.assistant.per_mode = true;
        cfg.assistant.ask_model = "gemini-x".into();
        let chain = from_config(&cfg, c);
        let (next, _) = choose(
            c,
            &chain,
            Slot::Ask,
            Pick::new(EngineId::Service("s1".into()), Some("mistral-small".into())),
        );
        apply(&mut cfg, c, &next).unwrap();
        assert!(
            cfg.assistant.per_mode,
            "un modèle choisi pour « À dire » le sépare"
        );
        cfg.assistant.per_mode = false;
        reread(&mut cfg);
        assert!(!cfg.assistant.per_mode);
        // Résumé « comme À dire » : vidé, il le reste.
        cfg.assistant.recap_model = "mistral-small".into();
        cfg.assistant.recap_service = Some("s1".into());
        reread(&mut cfg);
        assert_eq!(cfg.assistant.recap_service.as_deref(), Some("s1"));
        cfg.assistant.recap_model.clear();
        cfg.assistant.recap_service = None;
        reread(&mut cfg);
        assert_eq!(
            (
                cfg.assistant.recap_model.as_str(),
                &cfg.assistant.recap_service
            ),
            ("", &None)
        );
        // Tri sur d3-mini, secours sur le service : chacun son seuil.
        cfg.assistant.auto = true;
        cfg.assistant.triage = TriageConfig::local();
        cfg.assistant.triage.enabled = true;
        let mut chain = from_config(&cfg, c);
        chain.step_mut(Slot::Triage).unwrap().backups = vec![Pick::new(
            EngineId::Service("s1".into()),
            Some("dec".into()),
        )];
        apply(&mut cfg, c, &chain).unwrap();
        let backup = cfg.assistant.triage.backup.clone().unwrap();
        assert_eq!((backup.model.as_str(), backup.threshold), ("dec", start));
        cfg.assistant.triage.threshold = 47;
        cfg.assistant.triage.backup.as_mut().unwrap().threshold = 21;
        for _ in 0..2 {
            reread(&mut cfg);
            let t = &cfg.assistant.triage;
            assert_eq!(
                (t.threshold, t.backup.as_ref().map(|b| b.threshold)),
                (47, Some(21))
            );
        }
        // Le secours pris comme choix : seuil de départ, plus de secours.
        let chain = from_config(&cfg, c);
        let (next, _) = choose(
            c,
            &chain,
            Slot::Triage,
            Pick::new(EngineId::Service("s1".into()), Some("dec".into())),
        );
        apply(&mut cfg, c, &next).unwrap();
        let t = &cfg.assistant.triage;
        assert_eq!(
            (t.service.as_deref(), t.model.as_str(), t.threshold),
            (Some("s1"), "dec", start)
        );
        assert_eq!(t.backup, None);
        // Le même choix redonné garde son seuil réglé.
        cfg.assistant.triage.threshold = 33;
        let chain = from_config(&cfg, c);
        let same = chain.step(Slot::Triage).unwrap().pick.clone();
        let (next, _) = choose(c, &chain, Slot::Triage, same);
        apply(&mut cfg, c, &next).unwrap();
        assert_eq!(cfg.assistant.triage.threshold, 33);
    }
}
