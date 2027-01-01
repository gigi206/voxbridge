//! Enchaînements composés par l'utilisateur (« workflows ») : une source (une
//! prise au micro, des fichiers, un texte), des étapes qui s'emboîtent, des
//! sorties. Les étapes rejouent les briques des pages ; ce module dit ce qui
//! s'emboîte, quels moteurs conviennent, ce qui manque, et lit et écrit
//! `workflows.toml`. L'exécution est dans l'appli.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::catalog::{
    self, Availability, Context, EngineId, Langs, Need, Pick, Role, Slot, VoiceKey,
};
use crate::config::{HibikiWeights, Lang, ServiceConfig, SpeakerEngine};
use crate::i18n::tr;
use crate::usages::LocalPart;

/// Version du fichier : une plus récente se lit sans jamais être réécrite. Un
/// champ ajouté au choix d'un moteur l'augmente :
/// `a_new_field_of_a_pick_asks_for_a_new_version` le rappelle.
pub const VERSION: u32 = 1;

/// Ce qui passe d'une étape à la suivante.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Data {
    Audio,
    Text,
}

/// D'où part un enchaînement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Source {
    /// Une prise au micro, du début à l'arrêt.
    Microphone,
    /// Des fichiers audio ou vidéo.
    Files,
    /// Un texte écrit ou collé.
    Text,
}

impl Source {
    pub fn gives(self) -> Data {
        match self {
            Self::Microphone | Self::Files => Data::Audio,
            Self::Text => Data::Text,
        }
    }
}

/// Ce que fait une étape.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    /// Son → texte.
    Listen,
    /// Texte → texte dans une autre langue.
    Translate,
    /// Texte → texte, d'après une consigne (résumer, reformuler…).
    Instruct,
    /// Texte → son.
    Speak,
}

impl Kind {
    pub const ALL: [Self; 4] = [Self::Listen, Self::Translate, Self::Instruct, Self::Speak];

    pub fn role(self) -> Role {
        match self {
            Self::Listen => Role::Listen,
            Self::Translate => Role::Translate,
            Self::Instruct => Role::Text,
            Self::Speak => Role::Voice,
        }
    }

    pub fn takes(self) -> Data {
        match self {
            Self::Listen => Data::Audio,
            Self::Translate | Self::Instruct | Self::Speak => Data::Text,
        }
    }

    pub fn gives(self) -> Data {
        match self {
            Self::Speak => Data::Audio,
            Self::Listen | Self::Translate | Self::Instruct => Data::Text,
        }
    }

    /// Moteur essayé à cet emploi ; les autres demandent un essai d'abord.
    pub fn measured(self, engine: &EngineId) -> bool {
        use crate::catalog::GeminiFamily as G;
        use EngineId as E;
        match self {
            // Gemini n'écoute qu'en direct.
            Self::Listen => matches!(engine, E::Nemotron | E::Cohere | E::Service(_)),
            Self::Translate => matches!(engine, E::HyMt3),
            Self::Instruct => matches!(engine, E::Gemini(G::Text) | E::Service(_)),
            Self::Speak => matches!(
                engine,
                E::Gemini(G::Speech) | E::Pocket | E::Siwis | E::Service(_)
            ),
        }
    }
}

/// Ce qu'on fait du résultat ; la page le montre toujours.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Output {
    /// Texte dans le presse-papiers.
    Copy,
    /// Texte dans un fichier.
    Save,
    /// Voix jouée.
    Play,
    /// Voix dans un fichier.
    SaveSound,
}

impl Output {
    pub const ALL: [Self; 4] = [Self::Copy, Self::Save, Self::Play, Self::SaveSound];

    pub fn takes(self) -> Data {
        match self {
            Self::Copy | Self::Save => Data::Text,
            Self::Play | Self::SaveSound => Data::Audio,
        }
    }
}

/// Une étape : ce qu'elle fait, son moteur, ses secours dans l'ordre où ils
/// prennent la main, et ce qui lui est propre.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    #[serde(rename = "do")]
    pub kind: Kind,
    /// Traduire : vers cette langue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<Lang>,
    /// Appliquer une consigne : la consigne.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instruction: Option<String>,
    /// Transcrire : distinguer les interlocuteurs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speakers: Option<SpeakerEngine>,
    #[serde(rename = "with")]
    pub pick: Pick,
    #[serde(default, rename = "otherwise", skip_serializing_if = "Vec::is_empty")]
    pub backups: Vec<Pick>,
    /// Dire : la voix choisie, par moteur.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub voices: BTreeMap<VoiceKey, String>,
}

impl Step {
    pub fn new(kind: Kind, pick: Pick) -> Self {
        Self {
            kind,
            to: None,
            instruction: None,
            speakers: None,
            pick,
            backups: Vec::new(),
            voices: BTreeMap::new(),
        }
    }

    /// L'étape « Dire » comme celle de la voix d'une chaîne : son moteur, ses
    /// secours et leurs voix.
    pub fn voiced(&self) -> catalog::Step {
        catalog::Step {
            backups: self.backups.clone(),
            voices: self.voices.clone(),
            ..catalog::Step::new(Slot::Voice, self.pick.clone())
        }
    }

    /// Le moteur choisi ; un secours qui le devient n'en est plus un.
    pub fn choose(&mut self, pick: Pick) {
        self.backups.retain(|b| !b.same_choice(&pick));
        self.pick = pick;
    }

    /// Le moteur, puis ses secours.
    pub fn picks(&self) -> impl Iterator<Item = &Pick> {
        std::iter::once(&self.pick).chain(&self.backups)
    }
}

/// Un enchaînement nommé.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Workflow {
    pub id: String,
    pub name: String,
    pub source: Source,
    /// Langue parlée, ou langue du texte donné.
    pub language: Lang,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outputs: Vec<Output>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<Step>,
}

/// Ce qui empêche un enchaînement de tourner. `step` et `choice` comptent à
/// partir de 0 ; le choix 0 est le moteur, les suivants ses secours.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// Aucune étape.
    Empty,
    /// L'étape attend autre chose que ce qui lui arrive.
    Misplaced { step: usize },
    /// Traduction sans langue d'arrivée.
    NoTarget { step: usize },
    /// Consigne vide.
    NoInstruction { step: usize },
    /// Le moteur ne fait pas ce travail.
    WrongEngine { step: usize, choice: usize },
    /// Le moteur ne gère pas la langue qui lui arrive, ou qu'on lui demande.
    Language {
        step: usize,
        choice: usize,
        lang: Lang,
    },
    /// La sortie attend un texte, ou une voix, qu'aucune étape ne donne.
    Unfed { output: Output },
}

/// Ce qu'un workflow partant d'un son en faisait, gardé tant qu'il part d'un
/// texte.
#[derive(Debug, Clone, PartialEq)]
pub struct Heard {
    /// Son écoute, si elle n'était pas retirée.
    step: Option<Step>,
    /// La langue parlée.
    language: Lang,
}

impl Workflow {
    /// Ce qui arrive à l'étape `index` (ou ce qui sort, après la dernière).
    pub fn data_at(&self, index: usize) -> Data {
        self.steps[..index.min(self.steps.len())]
            .last()
            .map_or_else(|| self.source.gives(), |step| step.kind.gives())
    }

    /// Langue de ce qui arrive à l'étape `index`.
    pub fn language_at(&self, index: usize) -> Lang {
        self.steps
            .iter()
            .take(index)
            .rev()
            .filter(|s| s.kind == Kind::Translate)
            .find_map(|s| s.to.clone())
            .unwrap_or_else(|| self.language.clone())
    }

    /// La langue de ce qui arrive à chaque étape.
    pub fn languages(&self) -> Vec<Lang> {
        (0..self.steps.len()).map(|i| self.language_at(i)).collect()
    }

    /// Langues de l'étape `index` : celle qu'elle reçoit, celle qu'elle rend.
    pub fn langs_at(&self, index: usize) -> Langs {
        Langs {
            spoken: vec![self.language_at(index)],
            target: Some(self.language_at(index + 1)),
        }
    }

    /// Ce qu'on peut ajouter à la suite, ou l'écoute qui manque en tête. La
    /// voix termine : rien ne se réécoute.
    pub fn next_kinds(&self) -> Vec<Kind> {
        let data = self.data_at(self.steps.len());
        let next = |k: &Kind| match k {
            Kind::Listen => self.lacks_listening(),
            _ => k.takes() == data && !self.speaks(),
        };
        Kind::ALL.into_iter().filter(next).collect()
    }

    /// Une écoute commence.
    fn listens(&self) -> bool {
        self.steps.first().is_some_and(|s| s.kind == Kind::Listen)
    }

    /// Le son de départ n'est pas écouté.
    fn lacks_listening(&self) -> bool {
        self.source.gives() == Data::Audio && !self.listens()
    }

    /// Place d'une étape ajoutée : l'écoute en tête, le reste à la suite.
    fn place_of(&self, kind: Kind) -> usize {
        match kind {
            Kind::Listen => 0,
            _ => self.steps.len(),
        }
    }

    /// Une étape dit le texte.
    pub fn speaks(&self) -> bool {
        self.steps.iter().any(|s| s.kind == Kind::Speak)
    }

    /// La voix dont `pick` dirait le texte à l'étape `index` reste à choisir
    /// (voir [`catalog::Step::needs_voice`]) ; jamais si aucune sortie ne
    /// prend la voix.
    pub fn needs_voice(&self, index: usize, pick: &Pick, services: &[ServiceConfig]) -> bool {
        let step = &self.steps[index];
        step.kind == Kind::Speak
            && self.outputs.iter().any(|o| o.takes() == Data::Audio)
            && step.voiced().needs_voice(pick, services)
    }

    /// Une sortie de ce genre a de quoi la nourrir.
    pub fn feeds(&self, output: Output) -> bool {
        match output.takes() {
            Data::Text => {
                self.source == Source::Text || self.steps.iter().any(|s| s.kind == Kind::Listen)
            }
            Data::Audio => self.speaks(),
        }
    }

    /// Change de départ : partant d'un texte, l'écoute s'en va, gardée dans
    /// `aside` avec la langue parlée ; partant d'un son, elles en reviennent, ou
    /// une autre écoute s'ajoute devant des étapes de texte. `written` : la
    /// langue d'un texte quand l'écoute devinait la sienne.
    pub fn set_source(
        &mut self,
        source: Source,
        aside: &mut Option<Heard>,
        written: &Lang,
        ctx: &Context,
    ) {
        if self.source == source {
            return;
        }
        self.source = source;
        if source.gives() == Data::Text {
            let step = self.listens().then(|| self.steps.remove(0));
            let language = self.language.clone();
            if language.is_auto() {
                self.language = written.clone();
            }
            *aside = Some(Heard { step, language });
        } else {
            let mut step = None;
            if let Some(heard) = aside.take() {
                (step, self.language) = (heard.step, heard.language);
            }
            let suggested = || {
                let pick = self.suggest(Kind::Listen, ctx)?;
                (!self.steps.is_empty()).then(|| Step::new(Kind::Listen, pick))
            };
            if self.lacks_listening()
                && let Some(step) = step.or_else(suggested)
            {
                self.steps.insert(0, step);
            }
        }
        self.prune_outputs();
    }

    /// Ajoute une étape à la suite, une écoute en tête. Une voix sans sortie ne
    /// ferait rien entendre : elle se joue d'office.
    pub fn add_step(&mut self, step: Step) {
        let speaks = step.kind == Kind::Speak;
        self.steps.insert(self.place_of(step.kind), step);
        if speaks && !self.voice_goes_out() {
            self.add_output(Output::Play);
        }
    }

    /// La voix est jouée ou enregistrée.
    pub fn voice_goes_out(&self) -> bool {
        self.outputs.iter().any(|o| o.takes() == Data::Audio)
    }

    pub fn add_output(&mut self, output: Output) {
        self.outputs.push(output);
        self.outputs
            .sort_by_key(|o| Output::ALL.iter().position(|x| x == o));
    }

    /// Retire les sorties que plus rien ne nourrit (étape retirée, autre
    /// source) : elles bloqueraient le lancement sans être montrées.
    pub fn prune_outputs(&mut self) {
        let mut outputs = std::mem::take(&mut self.outputs);
        outputs.retain(|&o| self.feeds(o));
        self.outputs = outputs;
    }

    /// Modèles locaux que ses étapes, ou une étape ajoutée à la suite,
    /// peuvent demander : de quoi juger chaque choix.
    pub fn parts(&self, hibiki: HibikiWeights) -> Vec<LocalPart> {
        let mut parts = vec![LocalPart::Silero, LocalPart::Speakers, LocalPart::Diarizer];
        for index in 0..=self.steps.len() {
            let langs = self.langs_at(index);
            for engine in EngineId::BUILTINS {
                for (part, _) in engine.file_parts(&langs, hibiki) {
                    if !parts.contains(&part) {
                        parts.push(part);
                    }
                }
            }
        }
        parts
    }

    /// Tout ce qui empêche de le lancer, dans l'ordre des étapes.
    pub fn check(&self) -> Vec<Problem> {
        let mut problems = Vec::new();
        if self.steps.is_empty() {
            problems.push(Problem::Empty);
        }
        for (i, step) in self.steps.iter().enumerate() {
            if step.kind.takes() != self.data_at(i) || self.steps[..i].iter().any(speak) {
                problems.push(Problem::Misplaced { step: i });
            }
            match step.kind {
                Kind::Translate if step.to.is_none() => {
                    problems.push(Problem::NoTarget { step: i });
                }
                Kind::Instruct
                    if step
                        .instruction
                        .as_deref()
                        .is_none_or(|t| t.trim().is_empty()) =>
                {
                    problems.push(Problem::NoInstruction { step: i });
                }
                _ => {}
            }
            let langs = self.langs_at(i);
            for (choice, pick) in step.picks().enumerate() {
                let engine = &pick.engine;
                if !engine.roles().contains(&step.kind.role()) {
                    problems.push(Problem::WrongEngine { step: i, choice });
                } else if !engine.supports(step.kind.role(), &langs) {
                    let lang = match step.kind {
                        Kind::Listen => &langs.spoken[0],
                        _ => langs.target.as_ref().unwrap_or(&self.language),
                    };
                    problems.push(Problem::Language {
                        step: i,
                        choice,
                        lang: lang.clone(),
                    });
                }
            }
        }
        problems.extend(
            self.outputs
                .iter()
                .filter(|&&o| !self.feeds(o))
                .map(|&output| Problem::Unfed { output }),
        );
        problems
    }

    /// Ce que la machine et les comptes permettent pour ce choix à l'étape
    /// `index`.
    pub fn availability(&self, index: usize, pick: &Pick, ctx: &Context) -> Availability {
        let Some(step) = self.steps.get(index) else {
            return Availability::Unknown;
        };
        let langs = self.langs_at(index);
        let engine = &pick.engine;
        if matches!(engine, EngineId::Unknown(_)) {
            return Availability::Unknown;
        }
        if !engine.supports(step.kind.role(), &langs) {
            return Availability::Language;
        }
        if !step.kind.measured(engine) {
            return Availability::Untried;
        }
        let mut parts: Vec<(LocalPart, Need)> = engine.file_parts(&langs, ctx.hibiki);
        if step.kind == Kind::Listen {
            // Silero découpe les phrases, quel que soit le moteur.
            parts.push((LocalPart::Silero, Need::Required));
            if let Some(speakers) = step.speakers {
                parts.extend(EngineId::from(speakers).file_parts(&langs, ctx.hibiki));
            }
            parts.sort_unstable_by_key(|(p, _)| format!("{p:?}"));
            parts.dedup();
        }
        catalog::readiness(step.kind.role(), pick, &parts, ctx)
    }

    /// Choix proposé pour une étape à ajouter : le premier qui peut servir
    /// (cet ordinateur d'abord), sinon le premier essayé.
    pub fn suggest(&self, kind: Kind, ctx: &Context) -> Option<Pick> {
        let mut with = self.clone();
        let index = self.place_of(kind);
        with.steps
            .insert(index, Step::new(kind, Pick::engine(EngineId::Server)));
        let choices = choices(kind, ctx);
        let speaks = with.langs_at(index);
        let fitting = || {
            choices.iter().filter(|p| {
                kind.measured(&p.engine)
                    // La langue d'arrivée d'une traduction n'est pas encore choisie.
                    && (kind == Kind::Translate || p.engine.supports(kind.role(), &speaks))
            })
        };
        fitting()
            .find(|p| with.availability(index, p, ctx).usable())
            .or_else(|| fitting().next())
            .cloned()
    }
}

fn speak(step: &Step) -> bool {
    step.kind == Kind::Speak
}

/// Choix d'une étape de ce genre : ceux des pages.
pub fn choices(kind: Kind, ctx: &Context) -> Vec<Pick> {
    catalog::role_choices(kind.role(), ctx)
}

/// Points de départ proposés à la création.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Template {
    DictateTranslated,
    ReadTranslated,
    SummarizeFile,
    Empty,
}

impl Template {
    pub const ALL: [Self; 4] = [
        Self::DictateTranslated,
        Self::ReadTranslated,
        Self::SummarizeFile,
        Self::Empty,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::DictateTranslated => tr!("core_workflow.dictate_in_another_language"),
            Self::ReadTranslated => tr!("core_workflow.translate_a_text_and_hear_it"),
            Self::SummarizeFile => tr!("core_workflow.summarize_a_file"),
            Self::Empty => tr!("core_workflow.empty"),
        }
    }

    /// L'enchaînement de départ ; `language` : celle qu'on parle, `target` :
    /// celle vers laquelle traduire.
    pub fn build(self, id: String, language: &Lang, target: &Lang, ctx: &Context) -> Workflow {
        let (source, kinds, outputs): (_, &[Kind], _) = match self {
            Self::DictateTranslated => (
                Source::Microphone,
                &[Kind::Listen, Kind::Translate],
                vec![Output::Copy],
            ),
            Self::ReadTranslated => (
                Source::Text,
                &[Kind::Translate, Kind::Speak],
                vec![Output::Play],
            ),
            Self::SummarizeFile => (
                Source::Files,
                &[Kind::Listen, Kind::Instruct],
                vec![Output::Save],
            ),
            Self::Empty => (Source::Text, &[], Vec::new()),
        };
        let mut workflow = Workflow {
            id,
            name: match self {
                Self::Empty => tr!("common.untitled").to_owned(),
                _ => self.title().to_owned(),
            },
            source,
            language: language.clone(),
            outputs,
            steps: Vec::new(),
        };
        for &kind in kinds {
            let Some(pick) = workflow.suggest(kind, ctx) else {
                continue;
            };
            let mut step = Step::new(kind, pick);
            match kind {
                Kind::Translate => step.to = Some(target.clone()),
                Kind::Instruct => {
                    step.instruction =
                        Some(tr!("common.summarize_the_essentials_in_a_few").to_owned());
                }
                Kind::Listen | Kind::Speak => {}
            }
            workflow.steps.push(step);
        }
        workflow
    }
}

/// Les enchaînements enregistrés. Ceux qu'une version plus récente a écrits
/// et que celle-ci ne comprend pas sont gardés tels quels.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Workflows {
    pub list: Vec<Workflow>,
    kept: Vec<toml::Table>,
    newer: bool,
}

#[derive(Serialize, Deserialize)]
struct File {
    version: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    workflows: Vec<toml::Table>,
}

impl Workflows {
    pub fn from_text(text: &str) -> Result<Self, String> {
        let file: File = toml::from_str(text).map_err(|e| e.message().to_owned())?;
        let mut all = Self {
            newer: file.version > VERSION,
            ..Self::default()
        };
        for table in file.workflows {
            match Workflow::deserialize(table.clone()) {
                Ok(workflow) => all.list.push(workflow),
                Err(_) => all.kept.push(table),
            }
        }
        // Un bloc recopié à la main garde son identifiant : le second en prend
        // un libre, sinon les deux se confondraient (et partiraient ensemble).
        for i in 1..all.list.len() {
            if all.list[..i].iter().any(|w| w.id == all.list[i].id) {
                all.list[i].id = all.free_id();
            }
        }
        Ok(all)
    }

    pub fn to_text(&self) -> Result<String, String> {
        let mut workflows = Vec::new();
        for workflow in &self.list {
            workflows.push(toml::Table::try_from(workflow).map_err(|e| e.to_string())?);
        }
        workflows.extend(self.kept.iter().cloned());
        toml::to_string_pretty(&File {
            version: VERSION,
            workflows,
        })
        .map_err(|e| e.to_string())
    }

    /// Fichier d'une version plus récente : rien ne doit s'y écrire.
    pub fn newer(&self) -> bool {
        self.newer
    }

    /// Enchaînements que cette version ne sait pas lire.
    pub fn unreadable(&self) -> usize {
        self.kept.len()
    }

    /// Identifiant libre.
    pub fn free_id(&self) -> String {
        let taken = |id: &str| {
            self.list.iter().any(|w| w.id == id)
                || self
                    .kept
                    .iter()
                    .any(|t| t.get("id").and_then(|v| v.as_str()) == Some(id))
        };
        (1..)
            .map(|n| format!("w{n}"))
            .find(|id| !taken(id))
            .expect("un identifiant libre")
    }

    /// Par son identifiant, sinon par son nom.
    pub fn find(&self, wanted: &str) -> Option<&Workflow> {
        self.list
            .iter()
            .find(|w| w.id == wanted)
            .or_else(|| self.list.iter().find(|w| w.name == wanted))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::GeminiFamily;
    use crate::config::HibikiWeights;
    use crate::offers::State;
    use crate::usages::pocket_part;

    fn lang(tag: &str) -> Lang {
        Lang::new(tag)
    }

    fn step(kind: Kind, engine: EngineId) -> Step {
        Step::new(kind, Pick::engine(engine))
    }

    fn translate(to: &str) -> Step {
        Step {
            to: Some(lang(to)),
            ..step(Kind::Translate, EngineId::HyMt3)
        }
    }

    #[test]
    fn a_backup_chosen_as_the_engine_is_no_longer_a_backup() {
        let pick = |id: &str| Pick::new(EngineId::Service(id.into()), Some("m".into()));
        let mut step = Step::new(Kind::Instruct, pick("a"));
        step.backups = vec![pick("b"), pick("c")];
        step.choose(pick("b"));
        assert_eq!((step.pick, step.backups), (pick("b"), vec![pick("c")]));
    }

    /// Une étape au champ inconnu se garde telle quelle, mais un choix de moteur
    /// ([`Pick`]) ignore les siens, perdus à la réécriture. En ajouter un :
    /// augmenter [`VERSION`], puis mettre cette liste à jour.
    #[test]
    fn a_new_field_of_a_pick_asks_for_a_new_version() {
        // En entier : un champ de plus ne se compile pas sans être rempli.
        let pick = Pick {
            engine: EngineId::Pocket,
            model: Some("a".into()),
            address: Some("a".into()),
            protocol: Some(crate::config::TriageProtocol::Chat),
            threshold: Some(1),
        };
        let fields = toml::Table::try_from(pick).unwrap();
        let fields: Vec<&str> = fields.keys().map(String::as_str).collect();
        let known = ["address", "engine", "model", "protocol", "threshold"];
        assert_eq!((VERSION, &fields[..]), (1, &known[..]));
    }

    /// Le nom de la voix d'un service sans liste ne manque que si elle sort.
    #[test]
    fn a_voice_nobody_hears_needs_no_name() {
        let services = [ServiceConfig {
            id: "s1".into(),
            ..ServiceConfig::default()
        }];
        let tts = Pick::new(EngineId::Service("s1".into()), Some("tts".into()));
        let mut w = workflow(Source::Text, vec![Step::new(Kind::Speak, tts.clone())]);
        w.outputs = vec![Output::Copy];
        assert!(!w.needs_voice(0, &tts, &services));
        w.outputs.push(Output::Play);
        assert!(w.needs_voice(0, &tts, &services));
    }

    /// Une étape « Dire » s'entend d'office, sauf si sa voix sort déjà.
    #[test]
    fn an_added_voice_is_heard() {
        let speak = || step(Kind::Speak, EngineId::Pocket);
        let mut w = workflow(Source::Text, Vec::new());
        w.outputs = vec![Output::Copy];
        w.add_step(translate("en"));
        assert_eq!(w.outputs, [Output::Copy]);
        w.add_step(speak());
        assert_eq!(w.outputs, [Output::Copy, Output::Play]);
        let mut w = workflow(Source::Text, Vec::new());
        w.outputs = vec![Output::SaveSound];
        w.add_step(speak());
        assert_eq!(w.outputs, [Output::SaveSound]);
    }

    fn workflow(source: Source, steps: Vec<Step>) -> Workflow {
        Workflow {
            id: "w1".into(),
            name: "essai".into(),
            source,
            language: lang("fr-FR"),
            outputs: Vec::new(),
            steps,
        }
    }

    /// Contexte : tout est là, clé comprise.
    fn with_context<R>(installed: bool, f: impl FnOnce(&Context) -> R) -> R {
        let installed = |_: LocalPart| installed;
        let gpu_fits = |_: &EngineId| true;
        let service_key = |_: &str| true;
        f(&Context {
            gemini_key: true,
            gemini_models: None,
            services: &[],
            service_key: &service_key,
            installed: &installed,
            gpu_fits: &gpu_fits,
            hibiki: HibikiWeights::default(),
        })
    }

    /// La voix de la langue d'arrivée est cherchée avant d'être ajoutée.
    #[test]
    fn the_voice_of_a_translation_is_looked_for() {
        let german = pocket_part(&lang("de"));
        let mut w = workflow(Source::Text, Vec::new());
        assert!(!w.parts(HibikiWeights::default()).contains(&german));
        w.steps.push(translate("de"));
        assert!(w.parts(HibikiWeights::default()).contains(&german));
    }

    #[test]
    fn only_what_fits_can_be_added() {
        let mut w = workflow(Source::Files, Vec::new());
        assert_eq!(w.next_kinds(), [Kind::Listen]);
        w.steps.push(step(Kind::Listen, EngineId::Cohere));
        assert_eq!(
            w.next_kinds(),
            [Kind::Translate, Kind::Instruct, Kind::Speak]
        );
        w.steps.push(step(Kind::Speak, EngineId::Pocket));
        assert!(w.next_kinds().is_empty());
        assert_eq!(
            workflow(Source::Text, Vec::new()).next_kinds(),
            [Kind::Translate, Kind::Instruct, Kind::Speak]
        );
    }

    #[test]
    fn steps_that_do_not_fit_are_refused() {
        assert_eq!(workflow(Source::Text, Vec::new()).check(), [Problem::Empty]);
        let w = workflow(Source::Text, vec![step(Kind::Listen, EngineId::Cohere)]);
        assert_eq!(w.check(), [Problem::Misplaced { step: 0 }]);
        let w = workflow(
            Source::Text,
            vec![step(Kind::Speak, EngineId::Pocket), translate("en")],
        );
        assert_eq!(w.check(), [Problem::Misplaced { step: 1 }]);
        let w = workflow(Source::Files, vec![step(Kind::Listen, EngineId::Pocket)]);
        assert_eq!(w.check(), [Problem::WrongEngine { step: 0, choice: 0 }]);
        let w = workflow(
            Source::Text,
            vec![
                step(Kind::Translate, EngineId::HyMt3),
                step(Kind::Instruct, EngineId::Service("s1".into())),
            ],
        );
        assert_eq!(
            w.check(),
            [
                Problem::NoTarget { step: 0 },
                Problem::NoInstruction { step: 1 }
            ]
        );
    }

    #[test]
    fn the_language_goes_down_the_steps() {
        // siwis ne lit que le français : après une traduction en anglais, non.
        let mut siwis = step(Kind::Speak, EngineId::Pocket);
        siwis.backups.push(Pick::engine(EngineId::Siwis));
        let w = workflow(Source::Text, vec![translate("en-US"), siwis]);
        assert_eq!(w.language_at(0), lang("fr-FR"));
        assert_eq!(w.language_at(1), lang("en-US"));
        assert_eq!(
            w.check(),
            [Problem::Language {
                step: 1,
                choice: 1,
                lang: lang("en-US")
            }]
        );
    }

    /// Une voix ne devine pas la langue : sans traduction ni langue
    /// parlée choisie, elle est refusée.
    #[test]
    fn a_voice_needs_a_known_language() {
        let mut w = workflow(
            Source::Files,
            vec![
                step(Kind::Listen, EngineId::Cohere),
                step(Kind::Speak, EngineId::Pocket),
            ],
        );
        w.language = lang(Lang::AUTO);
        assert!(
            w.check()
                .iter()
                .any(|p| matches!(p, Problem::Language { step: 1, .. })),
            "{:?}",
            w.check()
        );
        w.steps.insert(1, translate("en"));
        assert!(
            !w.check()
                .iter()
                .any(|p| matches!(p, Problem::Language { step: 2, .. }))
        );
    }

    #[test]
    fn a_new_source_keeps_the_steps_fitting() {
        with_context(true, |ctx| {
            let mut aside = None;
            let mut w = workflow(Source::Text, vec![translate("en")]);
            w.set_source(Source::Files, &mut aside, &lang("fr-FR"), ctx);
            assert_eq!(w.steps[0].kind, Kind::Listen);
            assert!(w.check().is_empty(), "{:?}", w.check());
            // Entre deux sources de son, rien ne change.
            w.set_source(Source::Microphone, &mut aside, &lang("fr-FR"), ctx);
            assert_eq!(w.steps.len(), 2);
            w.outputs = vec![Output::Copy];
            w.set_source(Source::Text, &mut aside, &lang("fr-FR"), ctx);
            assert_eq!(w.steps, [translate("en")]);
            assert_eq!(w.outputs, [Output::Copy]);
            // Sans étape, rien ne s'ajoute.
            let mut w = workflow(Source::Text, Vec::new());
            w.set_source(Source::Files, &mut None, &lang("fr-FR"), ctx);
            assert!(w.steps.is_empty());
        });
    }

    /// « Texte » puis retour au micro : l'écoute revient telle qu'elle était
    /// réglée, seule étape ou non, et les sorties avec elle.
    #[test]
    fn a_source_changed_and_back_loses_nothing() {
        with_context(true, |ctx| {
            let mut listen = step(Kind::Listen, EngineId::Nemotron);
            listen.backups = vec![Pick::engine(EngineId::Cohere)];
            for more in [Vec::new(), vec![translate("en")]] {
                let steps = [vec![listen.clone()], more].concat();
                let mut w = workflow(Source::Microphone, steps);
                w.language = lang(Lang::AUTO);
                w.outputs = vec![Output::Copy];
                let (before, mut aside) = (w.clone(), None);
                w.set_source(Source::Text, &mut aside, &lang("fr-FR"), ctx);
                assert_eq!(aside.as_ref().unwrap().step.as_ref(), Some(&listen));
                // Un texte se lit dans une langue connue ; la parole revient à
                // la sienne, devinée.
                assert_eq!(w.language, lang("fr-FR"));
                w.set_source(Source::Microphone, &mut aside, &lang("fr-FR"), ctx);
                assert_eq!((&w, aside), (&before, None));
            }
        });
    }

    /// L'écoute retirée se remet en tête, même devant une voix qui termine.
    #[test]
    fn a_removed_listening_step_can_be_put_back() {
        with_context(true, |ctx| {
            for last in [translate("en"), step(Kind::Speak, EngineId::Pocket)] {
                let mut w = workflow(Source::Microphone, vec![last.clone()]);
                assert_eq!(w.next_kinds()[0], Kind::Listen);
                let pick = w.suggest(Kind::Listen, ctx).unwrap();
                w.add_step(Step::new(Kind::Listen, pick));
                assert_eq!(w.steps[0].kind, Kind::Listen);
                assert_eq!(w.steps[1..], [last]);
                assert!(!w.next_kinds().contains(&Kind::Listen));
                assert!(w.check().is_empty(), "{:?}", w.check());
            }
        });
    }

    #[test]
    fn outputs_nothing_feeds_are_dropped() {
        let mut w = workflow(Source::Text, vec![step(Kind::Speak, EngineId::Pocket)]);
        w.outputs = Output::ALL.to_vec();
        w.prune_outputs();
        assert_eq!(w.outputs, Output::ALL);
        w.steps.clear();
        w.prune_outputs();
        assert_eq!(w.outputs, [Output::Copy, Output::Save]);
    }

    #[test]
    fn an_output_needs_something_to_take() {
        let mut w = workflow(Source::Files, vec![step(Kind::Listen, EngineId::Cohere)]);
        w.outputs = Output::ALL.to_vec();
        assert_eq!(
            w.check(),
            [
                Problem::Unfed {
                    output: Output::Play
                },
                Problem::Unfed {
                    output: Output::SaveSound
                }
            ]
        );
        w.steps.push(step(Kind::Speak, EngineId::Pocket));
        assert!(w.check().is_empty());
    }

    #[test]
    fn availability_follows_the_engine_and_the_machine() {
        let w = workflow(
            Source::Text,
            vec![Step {
                to: Some(lang("en")),
                ..step(Kind::Translate, EngineId::HyMt3)
            }],
        );
        with_context(true, |ctx| {
            assert_eq!(
                w.availability(0, &Pick::engine(EngineId::HyMt3), ctx),
                Availability::Ready
            );
            // La traduction par un modèle de texte n'est pas encore essayée.
            assert_eq!(
                w.availability(0, &Pick::gemini(GeminiFamily::Text, "g"), ctx),
                Availability::Untried
            );
        });
        with_context(false, |ctx| {
            assert_eq!(
                w.availability(0, &Pick::engine(EngineId::HyMt3), ctx),
                Availability::Download(vec![LocalPart::HyMt3])
            );
        });
        let w = workflow(Source::Files, vec![step(Kind::Listen, EngineId::Cohere)]);
        with_context(false, |ctx| {
            let missing = w.availability(0, &Pick::engine(EngineId::Cohere), ctx);
            let Availability::Download(parts) = missing else {
                panic!("{missing:?}");
            };
            assert!(parts.contains(&LocalPart::Cohere) && parts.contains(&LocalPart::Silero));
            assert_eq!(parts.len(), 2);
            assert_eq!(
                w.availability(0, &Pick::engine(EngineId::Service("parti".into())), ctx),
                Availability::Model(State::ServiceGone)
            );
        });
    }

    #[test]
    fn templates_can_run() {
        with_context(true, |ctx| {
            for template in Template::ALL {
                let w = template.build("w1".into(), &lang("fr-FR"), &lang("en-US"), ctx);
                let expected: &[Problem] = if template == Template::Empty {
                    &[Problem::Empty]
                } else {
                    &[]
                };
                assert_eq!(w.check(), expected, "{template:?}");
            }
            // Cet ordinateur d'abord.
            let w =
                Template::ReadTranslated.build("w1".into(), &lang("fr-FR"), &lang("en-US"), ctx);
            assert_eq!(w.steps[0].pick.engine, EngineId::HyMt3);
            assert_eq!(w.steps[1].pick.engine, EngineId::Pocket);
        });
    }

    #[test]
    fn the_file_keeps_what_this_version_cannot_read() {
        let mut all = Workflows::default();
        let mut w = workflow(Source::Text, vec![translate("en-US")]);
        w.outputs = vec![Output::Copy];
        w.steps[0]
            .backups
            .push(Pick::engine(EngineId::Unknown("x9".into())));
        all.list.push(w);
        let mut text = all.to_text().unwrap();
        assert_eq!(Workflows::from_text(&text).unwrap(), all, "{text}");
        // Un travail, puis un réglage, que cette version ne connaît pas.
        text.push_str(
            "\n[[workflows]]\nid = \"w2\"\nname = \"futur\"\nsource = \"text\"\n\
             language = \"fr\"\n\n[[workflows.steps]]\ndo = \"lip-sync\"\n\n\
             [workflows.steps.with]\nengine = \"x\"\n\n\
             [[workflows]]\nid = \"w3\"\nname = \"option\"\nsource = \"text\"\n\
             language = \"fr\"\nschedule = \"daily\"\n",
        );
        let read = Workflows::from_text(&text).unwrap();
        assert_eq!((read.list.len(), read.unreadable()), (1, 2));
        assert_eq!(read.free_id(), "w4");
        let again = read.to_text().unwrap();
        assert!(
            again.contains("lip-sync") && again.contains("schedule"),
            "{again}"
        );
        assert_eq!(Workflows::from_text(&again).unwrap(), read);
        assert!(!read.newer());
        // Un bloc recopié : le double reçoit un identifiant libre.
        let twice = Workflows {
            list: vec![read.list[0].clone(); 2],
            ..Workflows::default()
        };
        let read = Workflows::from_text(&twice.to_text().unwrap()).unwrap();
        let ids: Vec<&str> = read.list.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(ids, ["w1", "w2"]);
        assert!(Workflows::from_text("version = 2").unwrap().newer());
        assert!(Workflows::from_text("version = ").is_err());
    }
}
