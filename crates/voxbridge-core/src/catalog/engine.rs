//! Identités des moteurs : ce qu'est chacun, où il tourne, ce qu'il entend,
//! dit et demande.

use std::fmt;

use serde::{Deserialize, Serialize};

use super::{Activity, Langs, Role};
use crate::config::{
    DEFAULT_TEXT_MODEL, DEFAULT_TRANSCRIBE_MODEL, DEFAULT_TRANSLATE_MODEL, DEFAULT_TTS_MODELS,
    HibikiWeights, Lang, LocalAsr, LocalVoice, SpeakerEngine,
};
use crate::usages::{LocalPart, pocket_part};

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

impl EngineId {
    /// Moteur que ce binaire connaît sous cet identifiant ; un autre est gardé
    /// tel quel à la lecture d'un fichier (`From<String>`).
    pub(super) fn known(s: &str) -> Option<Self> {
        if let Some(family) = s.strip_prefix("gemini:") {
            return GeminiFamily::from_id(family).map(Self::Gemini);
        }
        if let Some(id) = s.strip_prefix("service:") {
            return (!id.is_empty()).then(|| Self::Service(id.to_owned()));
        }
        Self::BUILTINS
            .into_iter()
            .find(|e| !matches!(e, Self::Gemini(_)) && e.to_string() == s)
    }
}

impl From<EngineId> for String {
    fn from(e: EngineId) -> Self {
        e.to_string()
    }
}

impl From<String> for EngineId {
    fn from(s: String) -> Self {
        Self::known(&s).unwrap_or(Self::Unknown(s))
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

/// [`EngineId::BUILTINS`], et la preuve qu'il n'y manque rien : une variante
/// (ou une famille Gemini) absente de la liste rend le `match` incomplet.
macro_rules! builtins {
    ($($engine:ident $(($family:ident))?),+ $(,)?) => {
        impl EngineId {
            /// Moteurs intégrés, ceux de cette machine d'abord.
            pub const BUILTINS: [EngineId; [$(stringify!($engine)),+].len()] =
                [$(Self::$engine $((GeminiFamily::$family))?),+];
        }
        const _: fn(&EngineId) = |engine| match engine {
            $(EngineId::$engine $((GeminiFamily::$family))? => {})+
            // Ajoutés par l'utilisateur, ou inconnus de cette version.
            EngineId::Service(_) | EngineId::Unknown(_) => {}
        };
    };
}

builtins!(
    Nemotron,
    Cohere,
    HyMt3,
    Pocket,
    Siwis,
    Hibiki,
    TitaNet,
    Diarizer,
    D3Mini,
    Server,
    Gemini(Transcribe),
    Gemini(Translate),
    Gemini(Speech),
    Gemini(Text),
);

/// Ce qu'un moteur demande à la carte graphique NVIDIA.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CardNeed {
    /// Hibiki : la version CUDA, et de la mémoire selon ses poids.
    Hibiki,
    /// Modèle servi par llama.cpp : au moins tant de Mio.
    Llama(u64),
}

/// Ce qu'on affirme d'un moteur est écrit pour chacun : un moteur nouveau ne
/// compile pas tant qu'il n'a pas répondu.
#[deny(clippy::wildcard_enum_match_arm)]
impl EngineId {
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
            Self::Hibiki
            | Self::Nemotron
            | Self::Cohere
            | Self::HyMt3
            | Self::Pocket
            | Self::Siwis
            | Self::TitaNet
            | Self::Diarizer
            | Self::D3Mini => Place::Local,
        }
    }

    /// Ce qu'il demande à la carte graphique ; `None` : il s'en passe.
    pub fn card_need(&self) -> Option<CardNeed> {
        match self {
            Self::Hibiki => Some(CardNeed::Hibiki),
            Self::HyMt3 => Some(CardNeed::Llama(crate::local_translation::VRAM_NEEDED_MIB)),
            Self::D3Mini => Some(CardNeed::Llama(crate::local_decision::VRAM_NEEDED_MIB)),
            Self::Gemini(_)
            | Self::Service(_)
            | Self::Server
            | Self::Unknown(_)
            | Self::Nemotron
            | Self::Cohere
            | Self::Pocket
            | Self::Siwis
            | Self::TitaNet
            | Self::Diarizer => None,
        }
    }

    /// Demande la carte graphique NVIDIA.
    pub fn needs_gpu(&self) -> bool {
        self.card_need().is_some()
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
            Self::HyMt3 => crate::local_translation::reads(lang),
            // Langues non déclarées (en ligne), ou moteur qui n'entend pas.
            Self::Gemini(_)
            | Self::Service(_)
            | Self::Server
            | Self::Unknown(_)
            | Self::Pocket
            | Self::Siwis
            | Self::TitaNet
            | Self::Diarizer
            | Self::D3Mini => true,
        }
    }

    /// Produit cette langue (traduction ou voix).
    pub fn speaks(&self, lang: &Lang) -> bool {
        match self {
            Self::Hibiki => lang.primary() == "en",
            Self::HyMt3 => crate::local_translation::target_name(lang).is_some(),
            Self::Pocket => LocalVoice::Pocket.speaks(lang),
            Self::Siwis => LocalVoice::Siwis.speaks(lang),
            // Langues non déclarées (en ligne), ou moteur qui ne produit rien
            // dans une langue.
            Self::Gemini(_)
            | Self::Service(_)
            | Self::Server
            | Self::Unknown(_)
            | Self::Nemotron
            | Self::Cohere
            | Self::TitaNet
            | Self::Diarizer
            | Self::D3Mini => true,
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

impl From<LocalAsr> for EngineId {
    fn from(a: LocalAsr) -> Self {
        match a {
            LocalAsr::Cohere => Self::Cohere,
            LocalAsr::Nemotron => Self::Nemotron,
        }
    }
}

impl From<SpeakerEngine> for EngineId {
    fn from(s: SpeakerEngine) -> Self {
        match s {
            SpeakerEngine::Light => Self::TitaNet,
            SpeakerEngine::Precise => Self::Diarizer,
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
