//! Registre des moteurs : ce que chacun sait faire (rôles, langues, où
//! partent les données, modèles locaux), les combinaisons mesurées dans
//! chaque activité, et la chaîne de chaque activité : une étape par
//! emplacement (écoute, traduction, voix, interlocuteurs, assistant…), qui
//! sert ou reste en mémoire, avec les choix possibles et leur état. Le seul
//! libellé ici est le titre des activités ([`Activity::title`]) ; le reste,
//! ce sont des identifiants stables et des états typés, que l'interface
//! traduit. Les moteurs se construisent dans l'appli : le core ne dépend
//! d'aucun d'eux. La dictée et la lecture tournent sur leur chaîne
//! ([`Activity::runs_on_chain`], [`chain_of`]) ; les autres activités se
//! projettent encore dans [`AppConfig`] ([`Chains::project`]), que leur
//! exécution lit. Un `config.toml` se reprend en chaînes
//! ([`Chains::from_config`]).

mod availability;
mod changes;
mod convert;
mod engine;
mod running;

pub use availability::{Availability, Context, GeminiModel, Offer, check, check_chain, offers};
pub(crate) use availability::{readiness, role_choices};
pub use changes::{Change, NotLocal, choose, keep_local, switch};
pub use convert::{apply, chain_of, from_config, set_chain};
pub use engine::{CardNeed, EngineId, GeminiFamily, Need, Place};
pub use running::{active, assistant, idle, langs};
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::config::{
    AppConfig, DEFAULT_GEMINI_VOICE, Lang, POCKET_DEFAULT_VOICE, ServiceConfig, ServiceModel, Side,
    TriageProtocol,
};
use crate::i18n::tr;
use crate::usages::{Sink, sink_of};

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
#[derive(Debug, Clone, Default, PartialEq, Eq)]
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
    #[deny(clippy::wildcard_enum_match_arm)]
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
            EngineId::Hibiki
            | EngineId::Nemotron
            | EngineId::Cohere
            | EngineId::HyMt3
            | EngineId::Pocket
            | EngineId::Siwis
            | EngineId::TitaNet
            | EngineId::Diarizer => Sink::Local,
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

    /// Le modèle d'un service, dont la voix reste à choisir : il ne lirait
    /// rien.
    pub fn needs_voice(&self, pick: &Pick, services: &[ServiceConfig]) -> bool {
        matches!(pick.engine, EngineId::Service(_))
            && self.voice_or_default(pick, services).is_none()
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
    services.iter().find(|s| &s.id == id)?.model(model)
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

#[cfg(test)]
pub(crate) mod tests;
