//! Registre des moteurs : ce que chacun sait faire (rôles, langues, où
//! partent les données, modèles locaux), les combinaisons mesurées dans
//! chaque activité, la sélection actuelle vue par le registre, et les offres
//! d'un rôle avec leur état. Aucun libellé ici : des identifiants stables et
//! des états typés, que l'interface traduit. Les moteurs se construisent dans
//! l'appli : le core ne dépend d'aucun d'eux.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::config::{
    AppConfig, DEFAULT_TEXT_MODEL, DEFAULT_TRANSCRIBE_MODEL, DEFAULT_TRANSLATE_MODEL,
    DEFAULT_TTS_MODELS, EngineKind, HibikiWeights, Lang, LocalAsr, LocalVoice, POCKET_LANGUAGES,
    ReaderEngine, ServiceConfig, Side, SpeakerEngine, SubtitleEngine,
};
use crate::offers::{self, State};
use crate::usages::{LocalPart, Sink, pocket_part, sink_of};

/// Famille d'un modèle Gemini dans voxbridge, rangée d'après la liste lue
/// chez Google (`voxbridge_gemini::models`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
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

/// Ce qu'un moteur fait dans une activité. Les trois premiers sont les
/// étages d'une chaîne ; un interprète les couvre d'un bloc.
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

impl Activity {
    pub const ALL: [Self; 5] = [
        Self::MyVoice,
        Self::AppAudio,
        Self::Conversation,
        Self::Dictation,
        Self::Reading,
    ];
}

/// Où tourne un moteur.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Place {
    /// Sur cette machine.
    Local,
    Google,
    /// Service ajouté par l'utilisateur.
    Service,
}

/// Moteur, par son identifiant stable (`nemotron`, `gemini:transcribe`,
/// `service:<id>`…), seule forme écrite dans la configuration.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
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
    /// Modèle de texte d'un service de l'utilisateur (son identifiant).
    Service(String),
}

/// Identifiant d'un moteur que ce binaire ne connaît pas.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("moteur inconnu : « {0} »")]
pub struct UnknownEngine(pub String);

impl fmt::Display for EngineId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let simple = match self {
            Self::Gemini(family) => return write!(f, "gemini:{}", family.id()),
            Self::Service(id) => return write!(f, "service:{id}"),
            Self::Hibiki => "hibiki",
            Self::Nemotron => "nemotron",
            Self::Cohere => "cohere",
            Self::HyMt3 => "hy-mt3",
            Self::Pocket => "pocket",
            Self::Siwis => "siwis",
            Self::TitaNet => "titanet",
            Self::Diarizer => "diarizer",
        };
        f.write_str(simple)
    }
}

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

impl TryFrom<String> for EngineId {
    type Error = UnknownEngine;

    fn try_from(s: String) -> Result<Self, Self::Error> {
        s.parse()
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
    pub const BUILTINS: [EngineId; 12] = [
        Self::Nemotron,
        Self::Cohere,
        Self::HyMt3,
        Self::Pocket,
        Self::Siwis,
        Self::Hibiki,
        Self::TitaNet,
        Self::Diarizer,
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
            Self::Gemini(GeminiFamily::Text) | Self::Service(_) => &[Role::Text, Role::Translate],
            Self::Hibiki => &[Role::Interpret],
            Self::HyMt3 => &[Role::Translate],
            Self::TitaNet | Self::Diarizer => &[Role::Speakers],
        }
    }

    pub fn place(&self) -> Place {
        match self {
            Self::Gemini(_) => Place::Google,
            Self::Service(_) => Place::Service,
            _ => Place::Local,
        }
    }

    /// Où partent les données (un service retiré : nulle part).
    pub fn sink(&self, services: &[ServiceConfig]) -> Sink {
        match self {
            Self::Gemini(_) => Sink::Google,
            Self::Service(id) => services
                .iter()
                .find(|s| &s.id == id)
                .map_or(Sink::Nowhere, |s| sink_of(&s.base_url)),
            _ => Sink::Local,
        }
    }

    /// Demande la carte graphique (Hy-MT3 : llama.cpp sur la carte NVIDIA).
    pub fn needs_gpu(&self) -> bool {
        matches!(self, Self::HyMt3)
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
            Self::Pocket => POCKET_LANGUAGES.contains(&lang.primary().as_str()),
            Self::Siwis => lang.primary() == "fr",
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
            Role::Speakers | Role::Text => true,
        }
    }

    /// Modèles locaux dont il se sert dans cette activité.
    pub fn parts(
        &self,
        activity: Activity,
        langs: &Langs,
        hibiki: HibikiWeights,
    ) -> Vec<(LocalPart, Need)> {
        use LocalPart as P;
        let required = |parts: &[LocalPart]| -> Vec<(LocalPart, Need)> {
            parts.iter().map(|&p| (p, Need::Required)).collect()
        };
        match self {
            // Les fins de parole de Gemini en sous-titres : Silero, sinon
            // Gemini découpe lui-même (moins fiable sans pause).
            Self::Gemini(GeminiFamily::Transcribe) if activity == Activity::Conversation => {
                vec![(P::Silero, Need::Optional)]
            }
            Self::Gemini(_) | Self::Service(_) => Vec::new(),
            Self::Hibiki => required(&[P::Hibiki(hibiki)]),
            Self::Nemotron if activity == Activity::Dictation => required(&[P::Nemotron]),
            Self::Nemotron => required(&[P::Nemotron, P::Silero]),
            Self::Cohere if activity == Activity::Conversation => {
                required(&[P::CohereNano, P::Cohere, P::Silero])
            }
            // Cohere attend la fin de la phrase : Silero la trouve.
            Self::Cohere => required(&[P::Cohere, P::Silero]),
            Self::HyMt3 => required(&[P::HyMt3]),
            Self::Pocket => {
                let fr = Lang::new("fr");
                required(&[pocket_part(langs.target.as_ref().unwrap_or(&fr))])
            }
            Self::Siwis => required(&[P::Voice(LocalVoice::Siwis)]),
            Self::TitaNet => required(&[P::Speakers, P::Silero]),
            Self::Diarizer => required(&[P::Diarizer]),
        }
    }
}

/// Combinaison mesurée et intégrée dans cette activité ; les autres
/// demandent un essai d'abord.
pub fn measured(activity: Activity, role: Role, engine: &EngineId) -> bool {
    use Activity as A;
    use EngineId as E;
    use GeminiFamily as G;
    match (activity, role) {
        (A::MyVoice, Role::Interpret) => matches!(engine, E::Gemini(G::Translate) | E::Hibiki),
        (A::AppAudio, Role::Interpret) => matches!(engine, E::Gemini(G::Translate)),
        (A::AppAudio, Role::Listen) => matches!(engine, E::Nemotron),
        (A::AppAudio, Role::Translate) => matches!(engine, E::HyMt3),
        (A::AppAudio, Role::Voice) => matches!(engine, E::Pocket),
        (A::Conversation | A::Dictation, Role::Listen) => {
            matches!(engine, E::Gemini(G::Transcribe) | E::Nemotron | E::Cohere)
        }
        (A::Conversation, Role::ListenTranslate) => matches!(engine, E::Gemini(G::Translate)),
        (A::Conversation, Role::Translate) => matches!(engine, E::HyMt3),
        (A::Conversation, Role::Speakers) => matches!(engine, E::TitaNet | E::Diarizer),
        (A::Conversation, Role::Text) => matches!(engine, E::Gemini(G::Text) | E::Service(_)),
        (A::Dictation, Role::Text) => matches!(engine, E::Gemini(G::Text)),
        (A::Reading, Role::Voice) => {
            matches!(engine, E::Gemini(G::Speech) | E::Pocket | E::Siwis)
        }
        _ => false,
    }
}

/// Langues d'une activité : parlées (une par voie ; « auto » : détectée) et
/// d'arrivée (traduction, voix).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Langs {
    pub spoken: Vec<Lang>,
    pub target: Option<Lang>,
}

/// Moteur choisi, et son modèle (Gemini, service).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Pick {
    pub engine: EngineId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

impl Pick {
    pub fn engine(engine: EngineId) -> Self {
        Self {
            engine,
            model: None,
        }
    }

    pub fn gemini(family: GeminiFamily, model: &str) -> Self {
        Self {
            engine: EngineId::Gemini(family),
            model: Some(model.to_owned()),
        }
    }
}

/// Une étape d'une activité : son rôle, le choix, et les relais dans l'ordre
/// où ils prennent la main (le relais d'un « écoute et traduction » de
/// Gemini est l'écoute locale suivie de Hy-MT3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub role: Role,
    pub pick: Pick,
    pub backups: Vec<Pick>,
}

impl Step {
    fn new(role: Role, pick: Pick) -> Self {
        Self {
            role,
            pick,
            backups: Vec::new(),
        }
    }
}

fn asr(a: LocalAsr) -> EngineId {
    match a {
        LocalAsr::Cohere => EngineId::Cohere,
        LocalAsr::Nemotron => EngineId::Nemotron,
    }
}

fn flow_steps(cfg: &AppConfig, side: Side) -> Vec<Step> {
    match cfg.flow(side).engine {
        EngineKind::Gemini => vec![Step::new(
            Role::Interpret,
            Pick::gemini(GeminiFamily::Translate, cfg.translate_model(side)),
        )],
        EngineKind::Hibiki => vec![Step::new(Role::Interpret, Pick::engine(EngineId::Hibiki))],
        EngineKind::Local => vec![
            Step::new(Role::Listen, Pick::engine(EngineId::Nemotron)),
            Step::new(Role::Translate, Pick::engine(EngineId::HyMt3)),
            Step::new(Role::Voice, Pick::engine(EngineId::Pocket)),
        ],
    }
}

/// Étapes d'une activité d'après la configuration actuelle.
pub fn current(cfg: &AppConfig, activity: Activity) -> Vec<Step> {
    let g = &cfg.gemini;
    match activity {
        Activity::MyVoice => flow_steps(cfg, Side::Outgoing),
        Activity::AppAudio => flow_steps(cfg, Side::Incoming),
        Activity::Conversation => {
            let s = &cfg.subtitles;
            let gemini = s.engine == SubtitleEngine::Gemini;
            let listen = Step {
                role: Role::Listen,
                pick: match s.engine {
                    SubtitleEngine::Gemini => {
                        Pick::gemini(GeminiFamily::Transcribe, &g.transcribe_model)
                    }
                    SubtitleEngine::Nemotron => Pick::engine(EngineId::Nemotron),
                    SubtitleEngine::Cohere => Pick::engine(EngineId::Cohere),
                },
                // Cohere s'il connaît la langue (bien moins d'erreurs),
                // sinon Nemotron.
                backups: if gemini && s.fallback {
                    vec![
                        Pick::engine(EngineId::Cohere),
                        Pick::engine(EngineId::Nemotron),
                    ]
                } else {
                    Vec::new()
                },
            };
            let mut steps = vec![listen];
            if s.app.is_some() && s.translate {
                steps.push(if gemini {
                    Step {
                        role: Role::ListenTranslate,
                        pick: Pick::gemini(GeminiFamily::Translate, &g.subtitles_model),
                        backups: if s.fallback {
                            vec![Pick::engine(EngineId::HyMt3)]
                        } else {
                            Vec::new()
                        },
                    }
                } else {
                    Step::new(Role::Translate, Pick::engine(EngineId::HyMt3))
                });
            }
            if s.app.is_some() && s.speakers {
                let engine = match s.speaker_engine {
                    SpeakerEngine::Light => EngineId::TitaNet,
                    SpeakerEngine::Precise => EngineId::Diarizer,
                };
                steps.push(Step::new(Role::Speakers, Pick::engine(engine)));
            }
            steps
        }
        Activity::Dictation => {
            let d = &cfg.dictation;
            let listen = match d.engine.local() {
                Some(local) => Step::new(Role::Listen, Pick::engine(asr(local))),
                None => Step {
                    role: Role::Listen,
                    pick: Pick::gemini(GeminiFamily::Transcribe, &g.transcribe_model),
                    backups: d
                        .fallback
                        .map(|a| Pick::engine(asr(a)))
                        .into_iter()
                        .collect(),
                },
            };
            let mut steps = vec![listen];
            if d.correction {
                steps.push(Step::new(
                    Role::Text,
                    Pick::gemini(GeminiFamily::Text, &g.text_model),
                ));
            }
            steps
        }
        Activity::Reading => {
            let r = &cfg.reader;
            let local = Pick::engine(match r.preferred_local_voice() {
                LocalVoice::Pocket => EngineId::Pocket,
                LocalVoice::Siwis => EngineId::Siwis,
            });
            vec![match r.engine {
                ReaderEngine::Gemini => {
                    let mut models = g.tts_models.iter();
                    let pick = models
                        .next()
                        .map_or(Pick::engine(EngineId::Gemini(GeminiFamily::Speech)), |m| {
                            Pick::gemini(GeminiFamily::Speech, m)
                        });
                    let mut backups: Vec<Pick> = models
                        .map(|m| Pick::gemini(GeminiFamily::Speech, m))
                        .collect();
                    backups.push(local);
                    Step {
                        role: Role::Voice,
                        pick,
                        backups,
                    }
                }
                ReaderEngine::Local => Step::new(Role::Voice, local),
            }]
        }
    }
}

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
            target: None,
        },
        Activity::Reading => Langs {
            spoken: Vec::new(),
            target: Some(cfg.reader.language.clone()),
        },
    }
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
    /// Gardé pour une autre activité.
    Reserved,
    /// Ne gère pas ces langues.
    Language,
    /// Jamais mesuré dans cette activité : un essai d'abord.
    Untried,
    /// Carte graphique absente ou trop petite.
    Gpu,
    /// Modèle Gemini ou d'un service : clé, liste, refus… (jamais `Ready`).
    Model(State),
    /// Modèles à télécharger d'abord.
    Download(Vec<LocalPart>),
}

impl Availability {
    /// Peut servir tel quel (liste Gemini pas encore lue comprise).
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

/// État d'un choix dans un rôle de cette activité, seul (les associations
/// entre étapes : [`check_chain`]).
pub fn check(
    activity: Activity,
    role: Role,
    pick: &Pick,
    langs: &Langs,
    ctx: &Context,
) -> Availability {
    let e = &pick.engine;
    if e.reserved_for().is_some_and(|a| a != activity) {
        return Availability::Reserved;
    }
    if !e.supports(role, langs) {
        return Availability::Language;
    }
    if !measured(activity, role, e) {
        return Availability::Untried;
    }
    if e.needs_gpu() && !(ctx.gpu_fits)(e) {
        return Availability::Gpu;
    }
    let model = pick.model.as_deref();
    let state = match e {
        EngineId::Gemini(family) => gemini_state(*family, model, ctx),
        EngineId::Service(id) => match model {
            None => State::Incomplete,
            Some(m) => offers::text(m, Some(id), ctx.services, (ctx.service_key)(id), None).state,
        },
        _ => State::Ready,
    };
    if state != State::Ready {
        return Availability::Model(state);
    }
    let missing: Vec<LocalPart> = e
        .parts(activity, langs, ctx.hibiki)
        .into_iter()
        .filter(|&(p, need)| need == Need::Required && !(ctx.installed)(p))
        .map(|(p, _)| p)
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
        .find(|s| s.role == Role::Listen)
        .map(|s| s.pick.engine.place() == Place::Local);
    steps
        .iter()
        .map(|step| {
            let state = check(activity, step.role, &step.pick, langs, ctx);
            let unpaired = activity == Activity::Conversation
                && matches!(
                    (step.role, listen_local),
                    (Role::Translate, Some(false)) | (Role::ListenTranslate, Some(true))
                );
            if unpaired && !matches!(state, Availability::Reserved | Availability::Language) {
                Availability::Untried
            } else {
                state
            }
        })
        .collect()
}

/// Un choix possible pour un rôle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub pick: Pick,
    pub sink: Sink,
    pub availability: Availability,
}

/// Choix possibles pour ce rôle, dans la chaîne `steps` de l'activité : les
/// moteurs intégrés (un par modèle Gemini lu chez Google), puis les modèles
/// de texte des services. Le choix actuel est toujours proposé, même
/// indisponible : il est gardé, son état dit pourquoi.
pub fn offers(
    activity: Activity,
    role: Role,
    steps: &[Step],
    langs: &Langs,
    ctx: &Context,
) -> Vec<Offer> {
    let mut picks: Vec<Pick> = Vec::new();
    for engine in EngineId::BUILTINS {
        if !engine.roles().contains(&role) {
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
            other => picks.push(Pick::engine(other)),
        }
    }
    if matches!(role, Role::Text | Role::Translate) {
        for s in ctx.services {
            for m in s
                .models
                .iter()
                .filter(|m| m.capability == crate::config::Capability::Text)
            {
                picks.push(Pick {
                    engine: EngineId::Service(s.id.clone()),
                    model: Some(m.id.clone()),
                });
            }
        }
    }
    let at = steps.iter().position(|s| s.role == role);
    if let Some(chosen) = at.map(|i| &steps[i].pick)
        && !picks.contains(chosen)
    {
        picks.insert(0, chosen.clone());
    }
    picks
        .into_iter()
        .map(|pick| {
            let mut chain = steps.to_vec();
            let i = match at {
                Some(i) => {
                    chain[i] = Step::new(role, pick.clone());
                    i
                }
                None => {
                    chain.push(Step::new(role, pick.clone()));
                    chain.len() - 1
                }
            };
            let availability = check_chain(activity, &chain, langs, ctx).swap_remove(i);
            Offer {
                sink: pick.engine.sink(ctx.services),
                pick,
                availability,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::config::{AppSelector, Capability, DictationEngine, ServiceModel, TriageProtocol};
    use crate::usages::{self, Usage};
    use crate::validate::{Issue, ValidationContext, validate};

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

    #[test]
    fn identifiers_round_trip() {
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
        }
    }

    #[test]
    fn every_builtin_has_a_role_and_gemini_has_all_families() {
        for e in EngineId::BUILTINS {
            assert!(!e.roles().is_empty(), "{e} sans rôle");
        }
        for f in GeminiFamily::ALL {
            assert!(EngineId::BUILTINS.contains(&EngineId::Gemini(f)));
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
                | Issue::LocalMissing(_)
        )
    }

    fn activity(side: Side) -> Activity {
        match side {
            Side::Incoming => Activity::AppAudio,
            Side::Outgoing => Activity::MyVoice,
        }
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
                            let a = activity(side);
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

    fn catalog_parts(cfg: &AppConfig, activity: Activity) -> HashSet<LocalPart> {
        let langs = langs(cfg, activity);
        current(cfg, activity)
            .iter()
            .flat_map(|s| std::iter::once(&s.pick).chain(&s.backups))
            .flat_map(|p| p.engine.parts(activity, &langs, cfg.hibiki.weights))
            .map(|(p, _)| p)
            .collect()
    }

    /// Mêmes modèles locaux et même destination du choix que `usages`.
    fn agrees_with_usages(cfg: &AppConfig) {
        let list = usages::usages(cfg);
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
            let first = &current(cfg, activity)[0].pick.engine;
            assert_eq!(first.sink(&cfg.services), u.choice.sink, "{activity:?}");
        }
        let set = |v: Vec<LocalPart>| v.into_iter().collect::<HashSet<_>>();
        assert_eq!(
            catalog_parts(cfg, Activity::Dictation),
            set(usages::dictation_parts(&cfg.dictation))
        );
        assert_eq!(
            catalog_parts(cfg, Activity::Conversation),
            set(usages::subtitles_parts(&cfg.subtitles))
        );
        let listen = &current(cfg, Activity::Conversation)[0].pick.engine;
        assert_eq!(listen.sink(&cfg.services), usage("Sous-titres").choice.sink);
    }

    #[test]
    fn parts_agree_with_usages() {
        let mut cases = 0;
        for flow in [EngineKind::Gemini, EngineKind::Hibiki, EngineKind::Local] {
            for (reader, voice, lang, tts) in [
                (ReaderEngine::Gemini, LocalVoice::Pocket, "fr", true),
                (ReaderEngine::Gemini, LocalVoice::Siwis, "fr", false),
                (ReaderEngine::Local, LocalVoice::Siwis, "en", true),
                (ReaderEngine::Local, LocalVoice::Pocket, "pt-BR", true),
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
                                let mut cfg = AppConfig::default();
                                cfg.incoming.flow.engine = flow;
                                cfg.incoming.flow.target_lang = Lang::new("de");
                                cfg.outgoing.flow.engine = flow;
                                cfg.reader.engine = reader;
                                cfg.reader.local_voice = voice;
                                cfg.reader.language = Lang::new(lang);
                                if !tts {
                                    cfg.gemini.tts_models.clear();
                                }
                                cfg.dictation.engine = dictation;
                                cfg.dictation.fallback = fallback;
                                cfg.dictation.correction = fallback.is_some();
                                let s = &mut cfg.subtitles;
                                s.engine = subtitles;
                                s.app = app.then(|| "Firefox".to_owned());
                                s.translate = translate;
                                s.speakers = speakers;
                                s.speaker_engine = speaker;
                                s.fallback = relay;
                                agrees_with_usages(&cfg);
                                cases += 1;
                            }
                        }
                    }
                }
            }
        }
        assert_eq!(cases, 3 * 4 * 5 * 3 * 5 * 2);
    }

    /// Essai sur une configuration réelle (copie), si on la donne :
    /// `VOXBRIDGE_CATALOG_CONFIG=chemin cargo test -p voxbridge-core catalog`.
    #[test]
    fn real_config_if_given() {
        let Some(path) = std::env::var_os("VOXBRIDGE_CATALOG_CONFIG") else {
            return;
        };
        let text = std::fs::read_to_string(&path).unwrap();
        let mut cfg: AppConfig = toml::from_str(&text).unwrap();
        cfg.split_languages();
        agrees_with_usages(&cfg);
        for a in Activity::ALL {
            let steps = current(&cfg, a);
            let states = World::ready().with(|ctx| check_chain(a, &steps, &langs(&cfg, a), ctx));
            eprintln!("{a:?} : {:?}", steps.iter().zip(states).collect::<Vec<_>>());
        }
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

    fn find<'a>(offers: &'a [Offer], engine: &str) -> &'a Availability {
        &offers
            .iter()
            .find(|o| o.pick.engine.to_string() == engine)
            .unwrap_or_else(|| panic!("{engine} absent de {:?}", picks(offers)))
            .availability
    }

    #[test]
    fn app_audio_offers_only_what_was_measured() {
        let mut cfg = AppConfig::default();
        cfg.incoming.flow.engine = EngineKind::Local;
        // Cohere ne détecte pas la langue : donnée ici.
        cfg.incoming.flow.source_lang = Some(Lang::new("en"));
        let a = Activity::AppAudio;
        let steps = current(&cfg, a);
        let langs = langs(&cfg, a);
        let listen = World::ready().with(|ctx| offers(a, Role::Listen, &steps, &langs, ctx));
        assert_eq!(find(&listen, "nemotron"), &Availability::Ready);
        assert_eq!(find(&listen, "cohere"), &Availability::Untried);
        assert_eq!(find(&listen, "gemini:transcribe"), &Availability::Untried);
        let voice = World::ready().with(|ctx| offers(a, Role::Voice, &steps, &langs, ctx));
        assert_eq!(find(&voice, "pocket"), &Availability::Ready);
        // siwis ne parle que français, et n'a jamais servi ici.
        assert_eq!(find(&voice, "siwis"), &Availability::Untried);
        let interpret = World::ready().with(|ctx| offers(a, Role::Interpret, &steps, &langs, ctx));
        assert_eq!(find(&interpret, "hibiki"), &Availability::Reserved);
        assert!(matches!(
            find(&interpret, "gemini:translate"),
            Availability::Model(State::ListUnknown)
        ));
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
        let langs = langs(&cfg, a);
        let steps = current(&cfg, a);
        assert_eq!(steps[1].role, Role::Translate);
        let translate = World::ready().with(|ctx| offers(a, Role::Translate, &steps, &langs, ctx));
        assert_eq!(find(&translate, "hy-mt3"), &Availability::Ready);
        // Traduire le texte avec un modèle de texte : jamais essayé.
        assert_eq!(find(&translate, "gemini:text"), &Availability::Untried);
        // Écoute Gemini : Hy-MT3 derrière elle n'a jamais servi ;
        // Live Translate, si.
        cfg.subtitles.engine = SubtitleEngine::Gemini;
        let steps = current(&cfg, a);
        assert_eq!(steps[1].role, Role::ListenTranslate);
        let world = World::ready();
        let translate = world.with(|ctx| offers(a, Role::Translate, &steps, &langs, ctx));
        assert_eq!(find(&translate, "hy-mt3"), &Availability::Untried);
        let both = world.with(|ctx| check_chain(a, &steps, &langs, ctx));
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
        let steps = current(&cfg, a);
        let list = world.with(|ctx| offers(a, Role::Listen, &steps, &langs(&cfg, a), ctx));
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
        let list = no_key.with(|ctx| offers(a, Role::Listen, &steps, &langs(&cfg, a), ctx));
        assert_eq!(
            find(&list, "gemini:transcribe"),
            &Availability::Model(State::NoKey)
        );
    }

    #[test]
    fn user_text_services_are_offered_where_text_serves() {
        let service = ServiceConfig {
            id: "s1".into(),
            name: "Mistral".into(),
            protocol: TriageProtocol::Chat,
            base_url: "https://api.mistral.ai/v1".into(),
            models: vec![
                ServiceModel {
                    id: "mistral-small".into(),
                    capability: Capability::Text,
                    ..ServiceModel::default()
                },
                ServiceModel {
                    id: "untested".into(),
                    ..ServiceModel::default()
                },
            ],
        };
        let world = World {
            services: vec![service],
            ..World::ready()
        };
        let mut cfg = AppConfig::default();
        cfg.dictation.correction = true;
        let a = Activity::Dictation;
        let steps = current(&cfg, a);
        let text = world.with(|ctx| offers(a, Role::Text, &steps, &langs(&cfg, a), ctx));
        let mistral: Vec<_> = text
            .iter()
            .filter(|o| o.pick.engine == EngineId::Service("s1".into()))
            .collect();
        assert_eq!(mistral.len(), 1, "seuls les modèles de texte reconnus");
        assert_eq!(mistral[0].sink, Sink::Remote("api.mistral.ai".into()));
        // La correction de la dictée par un service n'a jamais été essayée.
        assert_eq!(mistral[0].availability, Availability::Untried);
        let c = Activity::Conversation;
        let steps = current(&cfg, c);
        let assistant = world.with(|ctx| offers(c, Role::Text, &steps, &langs(&cfg, c), ctx));
        assert_eq!(find(&assistant, "service:s1"), &Availability::Ready);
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
}
