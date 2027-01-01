//! Contenu de `settings.toml`, la configuration de la refonte : les chaînes
//! des activités ([`Chains`]) y possèdent les moteurs, leurs modèles et leurs
//! relais ; les autres réglages gardent la forme de `config.toml`, sans les
//! champs des chaînes (une seule source par réglage). `config.toml` n'est
//! jamais réécrit : l'ancienne version continue de s'en servir, et la
//! nouvelle en part tant que `settings.toml` n'existe pas ([`migrate`]).
//! Les fichiers eux-mêmes se lisent et s'écrivent dans l'appli.
//!
//! Profils : chaque activité garde ses réglages sous des noms ([`Profile`] :
//! sa chaîne et ses sections, [`sections`]). `settings.toml` porte le nom du
//! profil actif de chaque activité ([`Active`]), et ses réglages sont ceux de
//! ce profil (une seule source) ; les autres vivent dans `profiles.toml`
//! ([`Profiles`]), écrit seulement quand on crée, quitte, renomme ou
//! supprime un profil, ou qu'on lui donne ou retire une application.
//! Services, interface et enregistrement restent communs.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::catalog::{Activity, Chain, Chains, Unrepresentable};
use crate::config::AppConfig;

/// Version du format ; un fichier d'une version plus récente se lit, mais
/// ne se réécrit pas (ce qu'elle seule connaît serait perdu). Un champ ou une
/// valeur ajoutés l'augmentent : `a_new_field_asks_for_a_new_version` et
/// `a_new_value_asks_for_a_new_version` le rappellent.
/// 2 : modèles d'écoute et de voix des services, et leurs voix.
/// 3 : services déclarés sans clé (`keyless`).
/// 4 : langues d'interface autres que le français, l'anglais et le chinois.
/// 5 : liste de mots, sortie et déclenchement de la dictée, barre latérale,
/// applications des profils.
/// 6 : modèles de services déclarés d'écoute ou de voix à la main.
pub const VERSION: u32 = 6;

/// Champs de `config.toml` que les chaînes possèdent, absents de
/// `settings.toml` (la section entière quand il n'en reste rien).
const CHAIN_OWNED: &[&[&str]] = &[
    &["incoming", "flow", "engine"],
    &["incoming", "local_voice"],
    &["incoming", "local_asr"],
    &["incoming", "local_reader"],
    &["outgoing", "flow", "engine"],
    &["gemini"],
    &["reader", "engine"],
    &["reader", "local_voice"],
    &["reader", "gemini_voice"],
    &["reader", "pocket_voice"],
    &["dictation", "engine"],
    &["dictation", "fallback"],
    &["dictation", "correction"],
    &["subtitles", "engine"],
    &["subtitles", "fallback"],
    &["subtitles", "speakers"],
    &["subtitles", "speaker_engine"],
    &["subtitles", "translate"],
    &["assistant", "model"],
    &["assistant", "service"],
    &["assistant", "backup_model"],
    &["assistant", "backup_service"],
    &["assistant", "per_mode"],
    &["assistant", "ask_model"],
    &["assistant", "ask_service"],
    &["assistant", "recap_model"],
    &["assistant", "recap_service"],
    &["assistant", "triage"],
];

/// Réglages lus.
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    /// Configuration qui tourne : les autres réglages, puis chaque chaîne
    /// projetée.
    pub cfg: AppConfig,
    /// Chaînes telles qu'écrites (moteurs inconnus, étapes illisibles et
    /// activités non projetées compris), à réécrire telles quelles.
    pub chains: Chains,
    pub version: u32,
    /// Activités dont la chaîne ne se projette pas : elles tournent avec
    /// les réglages par défaut, leur chaîne reste écrite.
    pub unprojected: Vec<(Activity, Unrepresentable)>,
    /// Profil actif de chaque activité.
    pub active: Active,
}

impl Settings {
    /// Écrit par une version plus récente : ne pas réécrire.
    pub fn newer(&self) -> bool {
        self.version > VERSION
    }
}

/// Ce que dit `config.toml` (déjà lu), en chaînes : rien n'est écrit, la
/// migration s'enregistre avec le premier réglage changé.
pub fn migrate(cfg: AppConfig) -> Settings {
    Settings {
        chains: Chains::from_config(&cfg),
        cfg,
        version: VERSION,
        unprojected: Vec::new(),
        active: Active::default(),
    }
}

/// Retire les champs des chaînes d'une configuration écrite.
fn strip(table: &mut toml::Table) {
    for path in CHAIN_OWNED {
        remove(table, path);
    }
}

/// Remet aux emplacements des chaînes les valeurs par défaut (certains
/// champs sont obligatoires à la lecture), que la projection remplace.
fn fill(table: &mut toml::Table, defaults: &toml::Table) {
    for path in CHAIN_OWNED {
        if let Some(value) = get(defaults, path) {
            put(table, path, value.clone());
        }
    }
}

fn get<'a>(table: &'a toml::Table, path: &[&str]) -> Option<&'a toml::Value> {
    let (last, parents) = path.split_last()?;
    let mut at = table;
    for key in parents {
        at = at.get(*key)?.as_table()?;
    }
    at.get(*last)
}

/// Pose `value` à `path` si les sections au-dessus sont écrites (une
/// section absente prend ses valeurs par défaut à la lecture).
fn put(table: &mut toml::Table, path: &[&str], value: toml::Value) {
    match path {
        [] => {}
        [last] => {
            table.insert((*last).to_owned(), value);
        }
        [first, rest @ ..] => {
            if let Some(inner) = table.get_mut(*first).and_then(toml::Value::as_table_mut) {
                put(inner, rest, value);
            }
        }
    }
}

fn remove(table: &mut toml::Table, path: &[&str]) {
    match path {
        [] => {}
        [last] => {
            table.remove(*last);
        }
        [first, rest @ ..] => {
            if let Some(inner) = table.get_mut(*first).and_then(toml::Value::as_table_mut) {
                remove(inner, rest);
            }
        }
    }
}

/// `settings.toml` tel qu'écrit : la version et les profils actifs d'abord,
/// les chaînes en dernier.
#[derive(Serialize)]
struct File<'a> {
    version: u32,
    #[serde(skip_serializing_if = "no_profile")]
    profiles: &'a Active,
    #[serde(flatten)]
    rest: toml::Table,
    chains: &'a Chains,
}

fn no_profile(active: &&Active) -> bool {
    active.0.is_empty()
}

/// Les réglages hors chaînes, tels qu'écrits.
fn rest_of(cfg: &AppConfig) -> Result<toml::Table, toml::ser::Error> {
    let mut rest = toml::Table::try_from(cfg)?;
    strip(&mut rest);
    Ok(rest)
}

/// Texte de `settings.toml`, avec le profil actif de chaque activité.
pub fn to_text(
    cfg: &AppConfig,
    chains: &Chains,
    active: &Active,
) -> Result<String, toml::ser::Error> {
    toml::to_string_pretty(&File {
        version: VERSION,
        profiles: active,
        rest: rest_of(cfg)?,
        chains,
    })
}

/// Version écrite dans `settings.toml`, même s'il ne se lit pas en entier
/// (écrit par une version plus récente) ; aucune : texte illisible ou sans
/// version.
pub fn written_version(text: &str) -> Option<u32> {
    let table: toml::Table = toml::from_str(text).ok()?;
    u32::try_from(table.get("version")?.as_integer()?).ok()
}

/// Lit `settings.toml`. Un champ des chaînes écrit à l'ancienne (à la main)
/// est ignoré : les chaînes font foi.
pub fn from_text(text: &str) -> Result<Settings, toml::de::Error> {
    let mut table: toml::Table = toml::from_str(text)?;
    let version = match table.remove("version") {
        None => VERSION,
        Some(v) => u32::deserialize(v)?,
    };
    let active = match table.remove("profiles") {
        None => Active::default(),
        Some(v) => Active::deserialize(v)?,
    };
    let chains = match table.remove("chains") {
        None => Chains::default(),
        Some(v) => Chains::deserialize(v)?,
    };
    Ok(Settings {
        version,
        active,
        ..assemble(table, chains)?
    })
}

/// Réglages d'une table écrite (sans version, profils ni chaînes) et des
/// chaînes : chaque chaîne projetée sur la configuration.
fn assemble(mut table: toml::Table, chains: Chains) -> Result<Settings, toml::de::Error> {
    strip(&mut table);
    let defaults = toml::Table::try_from(AppConfig::default()).expect("défauts sérialisables");
    fill(&mut table, &defaults);
    let mut cfg = AppConfig::deserialize(table)?;
    cfg.split_languages();
    let unprojected = chains.project(&mut cfg);
    Ok(Settings {
        cfg,
        chains,
        version: VERSION,
        unprojected,
        active: Active::default(),
    })
}

/// Nom d'une activité dans les fichiers (celui de sa chaîne).
pub fn key(activity: Activity) -> &'static str {
    match activity {
        Activity::MyVoice => "my-voice",
        Activity::AppAudio => "app-audio",
        Activity::Conversation => "conversation",
        Activity::Dictation => "dictation",
        Activity::Reading => "reading",
    }
}

/// Nom du profil actif de chaque activité ; une activité absente : ses
/// réglages n'ont pas de nom. Les noms d'activités que cette version ne
/// connaît pas sont gardés tels quels.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Active(BTreeMap<String, String>);

impl Active {
    pub fn get(&self, activity: Activity) -> Option<&str> {
        self.0.get(key(activity)).map(String::as_str)
    }

    pub fn set(&mut self, activity: Activity, name: Option<&str>) {
        match name {
            Some(name) => {
                self.0.insert(key(activity).to_owned(), name.to_owned());
            }
            None => {
                self.0.remove(key(activity));
            }
        }
    }
}

/// Sections de `settings.toml` propres à une activité : son profil les
/// garde avec sa chaîne. Hibiki ne sert qu'à « ma voix ». Les autres
/// (services, interface, enregistrement, analyse, micro et sortie) sont
/// communes à toutes.
pub fn sections(activity: Activity) -> &'static [&'static str] {
    match activity {
        Activity::MyVoice => &["outgoing", "hibiki"],
        Activity::AppAudio => &["incoming"],
        Activity::Conversation => &["subtitles", "assistant"],
        Activity::Dictation => &["dictation"],
        Activity::Reading => &["reader"],
    }
}

/// Interrupteurs : un état (prête, en marche), pas un choix ; ils ne suivent
/// pas le profil.
const SWITCHES: &[&[&str]] = &[
    &["dictation", "enabled"],
    &["incoming", "flow", "enabled"],
    &["outgoing", "flow", "enabled"],
];

/// Plus long nom de profil, en caractères.
pub const NAME_MAX: usize = 40;

/// Un profil d'activité tel qu'écrit dans `profiles.toml` : ses sections
/// (sans interrupteurs) et sa chaîne ; ce que cette version ne connaît pas
/// est gardé tel quel.
#[derive(Debug, Clone, PartialEq)]
pub struct Profile {
    pub name: String,
    /// Applications où la dictée prend ce profil ([`Profiles::assign`]).
    pub apps: Vec<String>,
    choices: toml::Table,
}

impl Profile {
    /// Les réglages de `activity` dans `cfg` et `chains` (telles
    /// qu'écrites), sous `name`.
    pub fn capture(
        name: &str,
        activity: Activity,
        cfg: &AppConfig,
        chains: &Chains,
    ) -> Result<Self, toml::ser::Error> {
        let rest = rest_of(cfg)?;
        let mut choices = toml::Table::new();
        for section in sections(activity) {
            if let Some(value) = rest.get(*section) {
                choices.insert((*section).to_owned(), value.clone());
            }
        }
        for path in SWITCHES {
            remove(&mut choices, path);
        }
        choices.insert(
            "chain".to_owned(),
            toml::Value::try_from(chains.get(activity))?,
        );
        Ok(Self {
            name: name.to_owned(),
            apps: Vec::new(),
            choices,
        })
    }

    /// `cfg` et `chains` (telles qu'écrites), `activity` prise dans ce
    /// profil : ses sections et sa chaîne remplacées, le reste (autres
    /// activités, déclarations, interrupteurs) inchangé, puis relu comme au
    /// lancement.
    pub fn apply(
        &self,
        activity: Activity,
        cfg: &AppConfig,
        chains: &Chains,
    ) -> Result<Settings, toml::de::Error> {
        self.apply_on(activity, &Base::new(cfg, chains))
    }

    /// [`Self::apply`] sur des réglages déjà écrits en table (plusieurs
    /// profils sur les mêmes réglages : une seule écriture).
    pub fn apply_on(&self, activity: Activity, base: &Base) -> Result<Settings, toml::de::Error> {
        let mut table = base.rest.clone();
        for section in sections(activity) {
            if let Some(value) = self.choices.get(*section) {
                table.insert((*section).to_owned(), value.clone());
            }
        }
        for path in SWITCHES {
            match get(&base.rest, path) {
                Some(value) => put(&mut table, path, value.clone()),
                None => remove(&mut table, path),
            }
        }
        let mut chains = base.chains.clone();
        if let Some(chain) = self.choices.get("chain") {
            *chains.get_mut(activity) = Chain::deserialize(chain.clone())?;
        }
        assemble(table, chains)
    }
}

/// Réglages courants prêts à recevoir un profil ([`Profile::apply_on`]) :
/// la configuration hors chaînes, écrite une fois, et les chaînes telles
/// qu'écrites.
pub struct Base {
    rest: toml::Table,
    chains: Chains,
}

impl Base {
    pub fn new(cfg: &AppConfig, chains: &Chains) -> Self {
        Self {
            rest: rest_of(cfg).expect("configuration sérialisable"),
            chains: chains.clone(),
        }
    }
}

/// Contenu de `profiles.toml` : les profils de chaque activité, dans
/// l'ordre de création. Le profil actif d'une activité vit dans
/// `settings.toml` : son entrée ici, s'il en a une, date du moment où il a
/// été créé ou quitté, et ne compte pas tant qu'il est actif.
#[derive(Debug, Clone, PartialEq)]
pub struct Profiles {
    pub version: u32,
    lists: [Vec<Profile>; 5],
    /// Activités que cette version ne connaît pas : réécrites telles quelles.
    unknown: toml::Table,
    /// Entrées écartées à la lecture (sans nom, ou nom déjà pris) : réécrites
    /// telles quelles après les autres.
    skipped: [Vec<toml::Value>; 5],
}

impl Default for Profiles {
    fn default() -> Self {
        Self {
            version: VERSION,
            lists: Default::default(),
            unknown: toml::Table::new(),
            skipped: Default::default(),
        }
    }
}

fn at(activity: Activity) -> usize {
    Activity::ALL
        .iter()
        .position(|a| *a == activity)
        .expect("activité connue")
}

impl Profiles {
    /// Écrit par une version plus récente : ne pas réécrire.
    pub fn newer(&self) -> bool {
        self.version > VERSION
    }

    pub fn list(&self, activity: Activity) -> &[Profile] {
        &self.lists[at(activity)]
    }

    pub fn get(&self, activity: Activity, name: &str) -> Option<&Profile> {
        self.list(activity).iter().find(|p| p.name == name)
    }

    /// Ajoute `profile`, ou remplace les réglages de celui du même nom (ses
    /// applications restent).
    pub fn put(&mut self, activity: Activity, profile: Profile) {
        let list = &mut self.lists[at(activity)];
        match list.iter_mut().find(|p| p.name == profile.name) {
            Some(slot) => slot.choices = profile.choices,
            None => list.push(profile),
        }
    }

    /// Donne `app` au profil `to` de `activity`, ou à aucun : une
    /// application n'en a qu'un.
    pub fn assign(&mut self, activity: Activity, app: &str, to: Option<&str>) {
        for p in &mut self.lists[at(activity)] {
            p.apps.retain(|a| a != app);
            if to == Some(p.name.as_str()) {
                p.apps.push(app.to_owned());
            }
        }
    }

    pub fn remove(&mut self, activity: Activity, name: &str) {
        self.lists[at(activity)].retain(|p| p.name != name);
    }

    pub fn rename(&mut self, activity: Activity, from: &str, to: &str) {
        for p in self.lists[at(activity)]
            .iter_mut()
            .filter(|p| p.name == from)
        {
            p.name = to.to_owned();
        }
    }

    /// Les noms à montrer, dans l'ordre : ceux du fichier, puis l'actif
    /// s'il n'y est pas.
    pub fn names<'a>(&'a self, activity: Activity, active: Option<&'a str>) -> Vec<&'a str> {
        let mut names: Vec<&str> = self
            .list(activity)
            .iter()
            .map(|p| p.name.as_str())
            .collect();
        if let Some(a) = active.filter(|a| !names.contains(a)) {
            names.push(a);
        }
        names
    }
}

/// `profiles.toml` tel qu'écrit : la version d'abord, puis une liste par
/// activité.
#[derive(Serialize)]
struct ProfilesFile {
    version: u32,
    #[serde(flatten)]
    lists: toml::Table,
}

/// Texte de `profiles.toml`.
pub fn profiles_to_text(profiles: &Profiles) -> Result<String, toml::ser::Error> {
    let mut lists = profiles.unknown.clone();
    for activity in Activity::ALL {
        let mut entries: Vec<toml::Value> = profiles
            .list(activity)
            .iter()
            .map(|p| {
                let mut entry = toml::Table::new();
                entry.insert("name".to_owned(), toml::Value::String(p.name.clone()));
                if !p.apps.is_empty() {
                    let apps = p.apps.iter().cloned().map(toml::Value::String);
                    entry.insert("apps".to_owned(), toml::Value::Array(apps.collect()));
                }
                entry.extend(p.choices.clone());
                toml::Value::Table(entry)
            })
            .collect();
        entries.extend(profiles.skipped[at(activity)].iter().cloned());
        if !entries.is_empty() {
            lists.insert(key(activity).to_owned(), toml::Value::Array(entries));
        }
    }
    toml::to_string_pretty(&ProfilesFile {
        version: VERSION,
        lists,
    })
}

/// Lit `profiles.toml`. Le contenu d'un profil n'est lu qu'au moment de s'en
/// servir ([`Profile::apply`]) : un profil illisible n'empêche pas de voir
/// les autres.
pub fn profiles_from_text(text: &str) -> Result<Profiles, toml::de::Error> {
    let mut table: toml::Table = toml::from_str(text)?;
    let version = match table.remove("version") {
        None => VERSION,
        Some(v) => u32::deserialize(v)?,
    };
    let mut profiles = Profiles {
        version,
        ..Profiles::default()
    };
    for activity in Activity::ALL {
        let Some(entries) = table.remove(key(activity)) else {
            continue;
        };
        let list = &mut profiles.lists[at(activity)];
        for mut choices in Vec::<toml::Table>::deserialize(entries)? {
            let written = toml::Value::Table(choices.clone());
            let name = choices
                .remove("name")
                .map(String::deserialize)
                .transpose()?
                .unwrap_or_default();
            let apps = choices
                .remove("apps")
                .map(Vec::<String>::deserialize)
                .transpose()?
                .unwrap_or_default();
            // Un nom vide ou en double (fichier retouché) : la première entrée.
            if name.trim().is_empty() || list.iter().any(|p| p.name == name) {
                profiles.skipped[at(activity)].push(written);
                continue;
            }
            list.push(Profile {
                name,
                apps,
                choices,
            });
        }
    }
    profiles.unknown = table;
    Ok(profiles)
}

/// Ce qui empêche un nom de profil.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NameProblem {
    Empty,
    TooLong,
    /// Déjà pris (casse ignorée) : le nom tel qu'il est écrit.
    Taken(String),
}

/// Nom de profil tapé, nettoyé (espaces autour, espaces répétés), s'il est
/// libre parmi `taken` (casse ignorée).
pub fn profile_name<'a>(
    typed: &str,
    taken: impl IntoIterator<Item = &'a str>,
) -> Result<String, NameProblem> {
    let name = typed.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() {
        return Err(NameProblem::Empty);
    }
    if name.chars().count() > NAME_MAX {
        return Err(NameProblem::TooLong);
    }
    let folded = name.to_lowercase();
    match taken.into_iter().find(|t| t.to_lowercase() == folded) {
        Some(t) => Err(NameProblem::Taken(t.to_owned())),
        None => Ok(name),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::catalog::tests::{configs, scrubbed, service, with_chain_run_fields};
    use crate::catalog::{EngineId, Pick, Slot, VoiceKey, from_config};
    use crate::config::{
        AnalysisEngine, AppSelector, EngineKind, InterfaceLanguage, Lang, LocalAsr,
        OverlayPosition, OverlaySize, SidebarChoice, SubtitleEngine, ThemeChoice,
    };
    use crate::config::{DictationOutput, DictationTrigger};

    fn round_trips(cfg: &AppConfig) {
        let chains = Chains::from_config(cfg);
        let text = to_text(cfg, &chains, &Active::default()).unwrap();
        let back = from_text(&text).unwrap();
        assert_eq!(back.unprojected, vec![], "{text}");
        assert_eq!(back.chains, chains, "{text}");
        // La dictée et la lecture ne vivent que dans leur chaîne.
        assert_eq!(&with_chain_run_fields(back.cfg, cfg), cfg, "{text}");
        assert_eq!(back.version, VERSION);
        assert_eq!(back.active, Active::default());
    }

    /// Un échantillon des configurations d'essai (toutes : trop long).
    #[test]
    fn a_profile_moves_only_its_activity() {
        let base = AppConfig {
            services: vec![service()],
            interface: crate::config::InterfaceConfig {
                theme: ThemeChoice::Dark,
                welcomed: true,
                ..Default::default()
            },
            ..AppConfig::default()
        };
        for cfg in configs().into_iter().step_by(6) {
            profile_moves_only_its_activity(&cfg, &base);
            profile_moves_only_its_activity(&base, &cfg);
        }
    }

    /// Chaque activité de `cfg` gardée dans un profil, écrite, relue, puis
    /// appliquée à `base` : sa chaîne et ses sections viennent de `cfg`,
    /// tout le reste (autres activités, déclarations, interrupteurs) de
    /// `base`.
    fn profile_moves_only_its_activity(cfg: &AppConfig, base: &AppConfig) {
        let chains = Chains::from_config(cfg);
        let base_chains = Chains::from_config(base);
        for activity in Activity::ALL {
            let mut profiles = Profiles::default();
            let profile = Profile::capture("P", activity, cfg, &chains).unwrap();
            profiles.put(activity, profile);
            let text = profiles_to_text(&profiles).unwrap();
            let read = profiles_from_text(&text).unwrap();
            assert_eq!(read, profiles, "{text}");
            let got = read
                .get(activity, "P")
                .unwrap()
                .apply(activity, base, &base_chains)
                .unwrap();
            assert_eq!(got.unprojected, vec![], "{activity:?}");
            let mut got_rest = rest(&got.cfg);
            let (mut from_cfg, mut from_base) = (rest(cfg), rest(base));
            for path in SWITCHES {
                assert_eq!(get(&got_rest, path), get(&from_base, path), "{path:?}");
                remove(&mut got_rest, path);
                remove(&mut from_cfg, path);
                remove(&mut from_base, path);
            }
            assert_eq!(
                got_rest.keys().collect::<Vec<_>>(),
                from_base.keys().collect::<Vec<_>>()
            );
            for (section, value) in &got_rest {
                let want = if sections(activity).contains(&section.as_str()) {
                    &from_cfg
                } else {
                    &from_base
                };
                assert_eq!(Some(value), want.get(section), "{activity:?} {section}");
            }
            for other in Activity::ALL {
                let (want_cfg, want_chains) = if other == activity {
                    (cfg, &chains)
                } else {
                    (base, &base_chains)
                };
                assert_eq!(
                    got.chains.get(other),
                    want_chains.get(other),
                    "{activity:?} {other:?}"
                );
                assert_eq!(
                    crate::catalog::chain_of(&got.cfg, &got.chains, other),
                    crate::catalog::chain_of(want_cfg, want_chains, other),
                    "{activity:?} {other:?}"
                );
            }
        }
    }

    fn rest(cfg: &AppConfig) -> toml::Table {
        let mut table = toml::Table::try_from(cfg).unwrap();
        strip(&mut table);
        table
    }

    #[test]
    fn config_round_trips_through_the_file() {
        for cfg in configs() {
            round_trips(&cfg);
        }
        round_trips(&AppConfig::default());
        for (language, theme) in InterfaceLanguage::choices().zip(
            [ThemeChoice::Auto, ThemeChoice::Light, ThemeChoice::Dark]
                .into_iter()
                .cycle(),
        ) {
            let mut cfg = AppConfig::default();
            cfg.interface.language = language;
            cfg.interface.theme = theme;
            round_trips(&cfg);
        }
        for sidebar in [SidebarChoice::Full, SidebarChoice::Rail] {
            let mut cfg = AppConfig::default();
            cfg.interface.sidebar = sidebar;
            round_trips(&cfg);
        }
        for size in [OverlaySize::Small, OverlaySize::Medium, OverlaySize::Large] {
            for position in [OverlayPosition::Bottom, OverlayPosition::Top] {
                let mut cfg = AppConfig::default();
                cfg.interface.overlay.size = size;
                cfg.interface.overlay.position = position;
                round_trips(&cfg);
            }
        }
        for format in crate::config::RecordFormat::ALL {
            round_trips(&AppConfig {
                recording: crate::config::RecordingConfig {
                    format,
                    opus_kbps: 64,
                    mp3_kbps: 320,
                    folder: Some("/srv/sons".into()),
                },
                ..Default::default()
            });
        }
        for engine in [
            crate::config::AnalysisEngine::Nemotron,
            crate::config::AnalysisEngine::Service {
                id: "s1".into(),
                model: "m".into(),
            },
        ] {
            let mut cfg = AppConfig::default();
            cfg.analysis.engine = engine;
            cfg.analysis.translate = true;
            cfg.analysis.speakers = false;
            round_trips(&cfg);
        }
        let mut cfg = AppConfig::default();
        cfg.interface.welcomed = true;
        round_trips(&cfg);
    }

    /// Aucun champ que les chaînes possèdent ne reste dans les autres
    /// réglages : tous ceux que `scrubbed` change disparaissent.
    #[test]
    fn chain_fields_are_written_once() {
        for cfg in configs().into_iter().step_by(7) {
            assert_eq!(rest(&cfg), rest(&scrubbed(&cfg)));
        }
        let rest = rest(&AppConfig::default());
        assert!(!rest.contains_key("gemini"), "{rest}");
        assert!(!rest["assistant"].as_table().unwrap().contains_key("triage"));
        let text = to_text(
            &AppConfig::default(),
            &Chains::default(),
            &Active::default(),
        )
        .unwrap();
        assert!(
            text.starts_with(&format!("version = {VERSION}\n")),
            "{text}"
        );
    }

    /// Essai sur une configuration réelle (copie), si on la donne :
    /// `VOXBRIDGE_CATALOG_CONFIG=<chemin absolu> cargo test -p voxbridge-core
    /// settings`.
    #[test]
    fn real_config_if_given() {
        let Some(path) = std::env::var_os("VOXBRIDGE_CATALOG_CONFIG") else {
            return;
        };
        let text = std::fs::read_to_string(&path).unwrap();
        let mut cfg: AppConfig = toml::from_str(&text).unwrap();
        cfg.split_languages();
        round_trips(&cfg);
        eprintln!(
            "{}",
            to_text(&cfg, &Chains::from_config(&cfg), &Active::default()).unwrap()
        );
    }

    /// Une chaîne que cette version ne sait pas projeter laisse son
    /// activité aux réglages par défaut, et reste écrite telle quelle tant
    /// que l'activité ne change pas, même quand d'autres réglages changent.
    #[test]
    fn what_cannot_be_projected_survives_a_save() {
        let mut cfg = AppConfig {
            services: vec![service()],
            ..AppConfig::default()
        };
        cfg.incoming.flow.engine = EngineKind::Local;
        cfg.subtitles.engine = SubtitleEngine::Nemotron;
        cfg.dictation.language = Lang::new("de");
        // Le relais de la dictée ne doit pas être Nemotron : seul il reste.
        cfg.dictation.fallback = Some(LocalAsr::Cohere);
        let mut text = to_text(&cfg, &Chains::from_config(&cfg), &Active::default()).unwrap();
        // Un binaire plus récent : moteur inconnu, étape illisible.
        text = text.replace("engine = \"nemotron\"", "engine = \"whisper-9\"");
        text.push_str("\n[[chains.reading.steps]]\nslot = \"lip-sync\"\nengine = \"x\"\n");
        let read = from_text(&text).unwrap();
        let unknown = EngineId::Unknown("whisper-9".into());
        assert_eq!(
            read.unprojected,
            vec![
                (
                    Activity::AppAudio,
                    Unrepresentable::Engine(Slot::Listen, unknown.clone())
                ),
                (
                    Activity::Conversation,
                    Unrepresentable::Engine(Slot::Listen, unknown.clone())
                ),
            ]
        );
        // Ces deux activités tournent avec les réglages par défaut ; les
        // autres comme écrites.
        let defaults = AppConfig::default();
        assert_eq!(read.cfg.incoming.flow.engine, defaults.incoming.flow.engine);
        assert_eq!(read.cfg.subtitles.engine, defaults.subtitles.engine);
        assert_eq!(read.cfg.dictation.language, Lang::new("de"));
        assert_eq!(read.cfg.services, cfg.services);
        // Un autre réglage change, puis la voix de la lecture : enregistré.
        let mut now = read.cfg.clone();
        now.outgoing.mic = Some("alsa_input.usb".into());
        let mut chains = read.chains.refresh(&read.cfg, &now);
        let pocket = Pick::engine(EngineId::Pocket);
        chains.reading.steps[0].set_voice(&pocket, "javert");
        let again = from_text(&to_text(&now, &chains, &Active::default()).unwrap()).unwrap();
        assert_eq!(again.chains.app_audio, read.chains.app_audio);
        assert_eq!(again.chains.conversation, read.chains.conversation);
        assert_eq!(again.chains.reading.unread, read.chains.reading.unread);
        assert_eq!(again.chains.reading.steps[0].voice(&pocket), Some("javert"));
        assert_eq!(again.cfg.outgoing.mic.as_deref(), Some("alsa_input.usb"));
        assert_eq!(again.unprojected, read.unprojected);
        // L'activité changée prend la chaîne de la configuration.
        let mut changed = now.clone();
        changed.subtitles.engine = SubtitleEngine::Cohere;
        let chains = again.chains.refresh(&now, &changed);
        assert_eq!(
            chains.conversation,
            from_config(&changed, Activity::Conversation)
        );
        // Gardés dans un profil puis repris : l'étape inconnue de la
        // lecture et la chaîne non projetée d'une appli survivent.
        for activity in [Activity::Reading, Activity::AppAudio] {
            let mut profiles = Profiles::default();
            let profile = Profile::capture("P", activity, &read.cfg, &read.chains).unwrap();
            profiles.put(activity, profile);
            let back = profiles_from_text(&profiles_to_text(&profiles).unwrap()).unwrap();
            let back = back
                .get(activity, "P")
                .unwrap()
                .apply(activity, &read.cfg, &read.chains)
                .unwrap();
            assert_eq!(back.chains, read.chains);
            assert_eq!(back.unprojected, read.unprojected);
            assert_eq!(back.cfg, read.cfg);
        }
    }

    /// Sections communes à toutes les activités : jamais dans un profil.
    const SHARED: &[&str] = &[
        "services",
        "interface",
        "recording",
        "analysis",
        "audio",
        "words",
    ];

    /// Chaque section des réglages appartient à une seule activité, ou à
    /// toutes : une section nouvelle doit être classée ici ou dans
    /// [`sections`].
    #[test]
    fn every_section_belongs_to_one_activity_or_to_all() {
        let rest = rest(&AppConfig::default());
        for section in rest.keys() {
            let owners = Activity::ALL
                .iter()
                .filter(|a| sections(**a).contains(&section.as_str()))
                .count();
            let shared = usize::from(SHARED.contains(&section.as_str()));
            assert_eq!(owners + shared, 1, "{section}");
        }
        for path in SWITCHES {
            assert!(get(&rest, path).is_some(), "{path:?}");
        }
        for activity in Activity::ALL {
            let name = toml::Value::try_from(activity).unwrap();
            assert_eq!(name.as_str(), Some(key(activity)));
        }
    }

    #[test]
    fn the_dictation_output_is_kept_and_defaults_to_typing() {
        let mut cfg = AppConfig::default();
        assert_eq!(cfg.dictation.output, DictationOutput::Type);
        cfg.dictation.output = DictationOutput::Copy;
        let text = to_text(&cfg, &Chains::from_config(&cfg), &Active::default()).unwrap();
        assert!(text.contains("output = \"copy\""), "{text}");
        assert_eq!(
            from_text(&text).unwrap().cfg.dictation.output,
            DictationOutput::Copy
        );
        // Réglages écrits avant ce choix.
        let old = text.replace("output = \"copy\"\n", "");
        assert_eq!(
            from_text(&old).unwrap().cfg.dictation.output,
            DictationOutput::Type
        );
    }

    #[test]
    fn the_dictation_trigger_is_kept_and_defaults_to_holding() {
        let mut cfg = AppConfig::default();
        assert_eq!(cfg.dictation.trigger, DictationTrigger::Hold);
        cfg.dictation.trigger = DictationTrigger::HandsFree;
        let text = to_text(&cfg, &Chains::from_config(&cfg), &Active::default()).unwrap();
        assert!(text.contains("trigger = \"hands_free\""), "{text}");
        let read = from_text(&text).unwrap().cfg.dictation.trigger;
        assert_eq!(read, DictationTrigger::HandsFree);
        // Réglages écrits avant ce choix.
        let old = text.replace("trigger = \"hands_free\"\n", "");
        let read = from_text(&old).unwrap().cfg.dictation.trigger;
        assert_eq!(read, DictationTrigger::Hold);
    }

    /// Changer de profil ne touche pas aux interrupteurs : la dictée reste
    /// prête (ou non) comme avant.
    #[test]
    fn switches_stay_as_they_are() {
        let mut cfg = AppConfig::default();
        cfg.dictation.enabled = true;
        cfg.dictation.language = Lang::new("de");
        cfg.dictation.output = DictationOutput::Copy;
        let chains = Chains::from_config(&cfg);
        let profile = Profile::capture("P", Activity::Dictation, &cfg, &chains).unwrap();
        let mut now = AppConfig::default();
        now.dictation.enabled = false;
        let got = profile
            .apply(Activity::Dictation, &now, &Chains::from_config(&now))
            .unwrap();
        assert!(!got.cfg.dictation.enabled);
        assert_eq!(got.cfg.dictation.language, Lang::new("de"));
        assert_eq!(got.cfg.dictation.output, DictationOutput::Copy);
        now.dictation.enabled = true;
        let got = profile
            .apply(Activity::Dictation, &now, &Chains::from_config(&now))
            .unwrap();
        assert!(got.cfg.dictation.enabled);
    }

    /// Le profil actif de chaque activité s'écrit en tête et se relit ; une
    /// version sans profils lit le fichier sans eux (la configuration n'a
    /// pas ce champ), donc les perd au plus : ses réglages restent ceux du
    /// fichier.
    #[test]
    fn active_names_are_written_and_older_readers_ignore_them() {
        let cfg = AppConfig::default();
        let chains = Chains::from_config(&cfg);
        let none = to_text(&cfg, &chains, &Active::default()).unwrap();
        assert!(!none.contains("profiles"), "{none}");
        let mut active = Active::default();
        active.set(Activity::Reading, Some("Pocket"));
        active.set(Activity::Conversation, Some("Réunion"));
        let text = to_text(&cfg, &chains, &active).unwrap();
        assert!(
            text.starts_with(&format!("version = {VERSION}\n")),
            "{text}"
        );
        assert!(
            text.contains("[profiles]\nconversation = \"Réunion\"\nreading = \"Pocket\"\n"),
            "{text}"
        );
        let read = from_text(&text).unwrap();
        assert_eq!(read.active, active);
        assert_eq!(read.active.get(Activity::Conversation), Some("Réunion"));
        assert_eq!(read.active.get(Activity::MyVoice), None);
        assert_eq!(read.cfg, cfg);
        active.set(Activity::Reading, None);
        assert_eq!(active.get(Activity::Reading), None);
        // Une activité inconnue (version plus récente) est gardée.
        let later = text.replace("reading = \"Pocket\"", "lip-sync = \"X\"");
        let read = from_text(&later).unwrap();
        assert!(
            to_text(&cfg, &chains, &read.active)
                .unwrap()
                .contains("lip-sync = \"X\"")
        );
        let mut table: toml::Table = toml::from_str(&text).unwrap();
        table.remove("version");
        table.remove("chains");
        strip(&mut table);
        let defaults = toml::Table::try_from(AppConfig::default()).unwrap();
        fill(&mut table, &defaults);
        assert!(table.contains_key("profiles"));
        assert!(AppConfig::deserialize(table).is_ok());
    }

    #[test]
    fn profiles_file_keeps_order_and_skips_broken_names() {
        let mut cfg = AppConfig::default();
        // Micro commun : écrit dans les réglages, jamais dans un profil.
        cfg.audio.mic = Some("micro-commun".into());
        let chains = Chains::from_config(&cfg);
        let settings = to_text(&cfg, &chains, &Active::default()).unwrap();
        assert_eq!(from_text(&settings).unwrap().cfg.audio, cfg.audio);
        let reading = Activity::Reading;
        let capture = |name, activity, cfg: &AppConfig| {
            Profile::capture(name, activity, cfg, &Chains::from_config(cfg)).unwrap()
        };
        let mut profiles = Profiles::default();
        for name in ["Réunion", "Lecture", "Dictée"] {
            profiles.put(reading, capture(name, reading, &cfg));
        }
        profiles.put(
            Activity::Conversation,
            capture("Réunion", Activity::Conversation, &cfg),
        );
        let mut german = cfg.clone();
        german.reader.language = Lang::new("de");
        profiles.put(reading, capture("Lecture", reading, &german));
        assert_eq!(
            profiles.names(reading, None),
            ["Réunion", "Lecture", "Dictée"]
        );
        assert_eq!(
            profiles.names(reading, Some("Autre")),
            ["Réunion", "Lecture", "Dictée", "Autre"]
        );
        assert_eq!(
            profiles.names(reading, Some("Lecture")),
            ["Réunion", "Lecture", "Dictée"]
        );
        assert_eq!(profiles.names(Activity::Conversation, None), ["Réunion"]);
        assert!(profiles.names(Activity::Dictation, None).is_empty());
        let lecture = profiles.get(reading, "Lecture").unwrap();
        let lecture = lecture.apply(reading, &cfg, &chains).unwrap();
        assert_eq!(lecture.cfg.reader.language, Lang::new("de"));
        profiles.rename(reading, "Dictée", "Écrire");
        profiles.remove(reading, "Réunion");
        assert_eq!(profiles.names(Activity::Conversation, None), ["Réunion"]);
        let text = profiles_to_text(&profiles).unwrap();
        assert!(
            text.starts_with(&format!("version = {VERSION}\n")),
            "{text}"
        );
        assert!(
            !text.contains("services")
                && !text.contains("interface")
                && !text.contains("micro-commun"),
            "{text}"
        );
        let read = profiles_from_text(&text).unwrap();
        assert_eq!(read.names(reading, None), ["Lecture", "Écrire"]);
        assert!(!read.newer());
        // Nom absent, vide ou en double : l'entrée est sautée ; une activité
        // inconnue est gardée telle quelle.
        let hand = format!(
            "{text}\n[[reading]]\nname = \"Lecture\"\n\n[[reading]]\nname = \" \"\n\n[[reading]]\n\n[[lip-sync]]\nname = \"X\"\n"
        );
        let read = profiles_from_text(&hand).unwrap();
        assert_eq!(read.names(reading, None), ["Lecture", "Écrire"]);
        let lecture = read.get(reading, "Lecture").unwrap();
        let lecture = lecture.apply(reading, &cfg, &chains).unwrap();
        assert_eq!(lecture.cfg.reader.language, Lang::new("de"));
        let again = profiles_to_text(&read).unwrap();
        assert!(again.contains("[[lip-sync]]\nname = \"X\""));
        // Les entrées écartées ne sont pas perdues à la réécriture.
        assert_eq!(
            again.matches("[[reading]]").count(),
            hand.matches("[[reading]]").count(),
            "{again}"
        );
        assert_eq!(profiles_from_text(&again).unwrap(), read);
        // Un profil illisible n'empêche pas de lire les autres.
        let broken = text.replacen(
            "[reading.reader]\nlanguage = \"de\"",
            "[reading.reader]\nlanguage = 3",
            1,
        );
        assert_ne!(broken, text);
        let read = profiles_from_text(&broken).unwrap();
        let apply = |name| {
            read.get(reading, name)
                .unwrap()
                .apply(reading, &cfg, &chains)
        };
        assert!(apply("Lecture").is_err());
        assert!(apply("Écrire").is_ok());
        // Plus récent : lu, à ne pas réécrire.
        let later = text.replacen(
            &format!("version = {VERSION}\n"),
            &format!("version = {}\n", VERSION + 1),
            1,
        );
        assert!(profiles_from_text(&later).unwrap().newer());
        assert_eq!(profiles_from_text("").unwrap(), Profiles::default());
        assert!(profiles_from_text("reading = 3").is_err());
    }

    /// Une application n'a qu'un profil ; elle le suit quand il change de nom
    /// ou de réglages, et s'en va avec lui.
    #[test]
    fn an_application_follows_its_profile() {
        let (cfg, chains) = (AppConfig::default(), Chains::default());
        let dictation = Activity::Dictation;
        let mut profiles = Profiles::default();
        for name in ["Mail", "Code"] {
            let profile = Profile::capture(name, dictation, &cfg, &chains).unwrap();
            profiles.put(dictation, profile);
        }
        let apps = |p: &Profiles, name| p.get(dictation, name).unwrap().apps.clone();
        profiles.assign(dictation, "thunderbird", Some("Mail"));
        profiles.assign(dictation, "code", Some("Mail"));
        profiles.assign(dictation, "code", Some("Code"));
        assert_eq!(apps(&profiles, "Mail"), ["thunderbird"]);
        assert_eq!(apps(&profiles, "Code"), ["code"]);
        // Le profil quitté est repris : ses applications restent.
        let again = Profile::capture("Code", dictation, &cfg, &chains).unwrap();
        profiles.put(dictation, again);
        profiles.rename(dictation, "Code", "Programme");
        let text = profiles_to_text(&profiles).unwrap();
        let read = profiles_from_text(&text).unwrap();
        assert_eq!(apps(&read, "Programme"), ["code"], "{text}");
        assert_eq!(read, profiles);
        profiles.assign(dictation, "code", None);
        assert!(apps(&profiles, "Programme").is_empty());
        profiles.remove(dictation, "Mail");
        assert!(!profiles_to_text(&profiles).unwrap().contains("apps"));
    }

    #[test]
    fn profile_names_are_cleaned_and_unique() {
        let taken = ["Réunion", "Lecture"];
        assert_eq!(
            profile_name("  Visio   du  lundi ", taken),
            Ok("Visio du lundi".into())
        );
        assert_eq!(profile_name(" \t", taken), Err(NameProblem::Empty));
        assert_eq!(
            profile_name("réunion", taken),
            Err(NameProblem::Taken("Réunion".into()))
        );
        assert_eq!(
            profile_name(&"é".repeat(NAME_MAX), taken),
            Ok("é".repeat(NAME_MAX))
        );
        assert_eq!(
            profile_name(&"é".repeat(NAME_MAX + 1), taken),
            Err(NameProblem::TooLong)
        );
    }

    /// Les champs que cette version écrit, une ligne par table.
    fn written_fields() -> String {
        fn note(name: &str, value: &toml::Value, out: &mut BTreeMap<String, BTreeSet<String>>) {
            match value {
                toml::Value::Table(t) => {
                    for (key, v) in t {
                        out.entry(name.to_owned()).or_default().insert(key.clone());
                        // Une table par moteur (modèles, voix d'une étape) :
                        // ses clés sont des données.
                        if v.is_table() && matches!(key.as_str(), "models" | "voices") {
                            continue;
                        }
                        note(format!("{name}.{key}").trim_start_matches('.'), v, out);
                    }
                }
                toml::Value::Array(list) => list.iter().for_each(|v| note(name, v, out)),
                _ => {}
            }
        }
        let word = crate::words::Word {
            from: "a".into(),
            ..Default::default()
        };
        let mut fields = BTreeMap::new();
        let filled = |s: &mut crate::config::ServiceConfig| {
            s.keyless = true;
            s.protocol = crate::config::TriageProtocol::Anthropic;
            for m in &mut s.models {
                m.voices = vec!["a".into()];
                m.error = "a".into();
                m.declared = true;
            }
        };
        for mut cfg in configs() {
            cfg.services.iter_mut().for_each(filled);
            cfg.words.dictation = vec![word.clone()];
            cfg.words.reading = vec![word.clone()];
            cfg.incoming.app = Some(AppSelector::Name("a".into()));
            cfg.incoming.flow.source_lang = Some(Lang::new("fr"));
            cfg.outgoing.flow.source_lang = Some(Lang::new("fr"));
            cfg.analysis.engine = AnalysisEngine::Service {
                id: "a".into(),
                model: "a".into(),
            };
            // Facultatifs, écrits seulement remplis.
            for name in [
                &mut cfg.audio.mic,
                &mut cfg.audio.output,
                &mut cfg.outgoing.mic,
                &mut cfg.incoming.output,
                &mut cfg.reader.output,
                &mut cfg.dictation.mic,
                &mut cfg.subtitles.mic,
                &mut cfg.recording.folder,
            ] {
                *name = Some("a".into());
            }
            let rest = toml::Value::Table(rest_of(&cfg).unwrap());
            note("", &rest, &mut fields);
        }
        // Les chaînes ont toutes les mêmes étapes, les profils les mêmes
        // réglages : une étape et un profil qui ont tout.
        let chain = Chains::default().dictation;
        let mut step = chain.steps[0].clone();
        step.on = false;
        // En entier : un champ de plus ne se compile pas sans être rempli.
        step.pick = Pick {
            engine: step.pick.engine.clone(),
            model: Some("a".into()),
            address: Some("a".into()),
            protocol: Some(crate::config::TriageProtocol::Chat),
            threshold: Some(1),
        };
        step.backups = vec![step.pick.clone()];
        step.remembered = [(step.pick.engine.clone(), "a".into())].into();
        step.voices = [(VoiceKey::of(&step.pick), "a".into())].into();
        note("étape", &toml::Value::try_from(step).unwrap(), &mut fields);
        let mut profiles = Profiles::default();
        let dictation = Activity::Dictation;
        let (apps, choices) = (vec!["a".to_owned()], toml::Table::new());
        let name = "a".to_owned();
        let profile = Profile {
            name,
            apps,
            choices,
        };
        profiles.put(dictation, profile);
        let written: toml::Table = toml::from_str(&profiles_to_text(&profiles).unwrap()).unwrap();
        note("profil", &written[key(dictation)], &mut fields);
        let line = |(name, keys): (String, BTreeSet<String>)| {
            format!("[{name}] {}", Vec::from_iter(keys).join(" "))
        };
        fields.into_iter().map(line).collect::<Vec<_>>().join("\n")
    }

    const WRITTEN: &str = "\
         [] analysis assistant audio dictation hibiki incoming interface outgoing reader recording services subtitles words\n\
         [analysis] engine language speaker_engine speakers translate translate_language\n\
         [analysis.engine] service\n\
         [analysis.engine.service] id model\n\
         [assistant] auto cards_on_screen context immediate_press solicited\n\
         [audio] mic output\n\
         [dictation] correction_timeout_ms enabled language mic output smart trigger\n\
         [hibiki] cfg_alpha weights\n\
         [incoming] app flow on_screen original_mix output\n\
         [incoming.app] name\n\
         [incoming.flow] enabled source_lang target_lang\n\
         [incoming.original_mix] level mode\n\
         [interface] language overlay sidebar theme welcomed\n\
         [interface.overlay] position size\n\
         [outgoing] flow mic on_screen\n\
         [outgoing.flow] enabled source_lang target_lang\n\
         [profil] apps name\n\
         [reader] language output\n\
         [recording] folder format mp3_kbps opus_kbps\n\
         [services] anthropic base_url id keyless models name protocol\n\
         [services.models] aliases capability declared error id refused voices\n\
         [subtitles] app app_language export_assistant export_recap export_text mic mic_enabled mic_language overlay speakers_gpu translate_language translated_view\n\
         [words] dictation reading\n\
         [words.dictation] from to\n\
         [words.reading] from to\n\
         [étape] address backups engine model models on protocol slot threshold voices\n\
         [étape.backups] address engine model protocol threshold";

    /// Une version d'avant ignore un champ qu'elle ne connaît pas, puis
    /// réécrit le fichier sans lui. En ajouter un : augmenter [`VERSION`],
    /// puis mettre cette liste à jour.
    #[test]
    fn a_new_field_asks_for_a_new_version() {
        assert_eq!((VERSION, written_fields().as_str()), (6, WRITTEN));
    }

    /// Les valeurs possibles de `T`, telles que serde les cite devant une autre.
    fn values<T: serde::de::DeserializeOwned>() -> String {
        // Un choix peut s'écrire seul, ou dans une table à côté de ses réglages.
        let alone = toml::Value::from("?");
        let tagged = toml::Value::Table([("mode".to_owned(), alone.clone())].into_iter().collect());
        let said = [alone, tagged].map(|v| match v.try_into::<T>() {
            Ok(_) => panic!("valeur inconnue acceptée"),
            Err(e) => e.to_string(),
        });
        let listed = said
            .iter()
            .find_map(|e| e.split_once("unknown variant `?`, expected "));
        // La suite dit où.
        let listed = listed.and_then(|(_, rest)| rest.lines().next());
        let listed = listed.expect("liste des valeurs").split('`');
        Vec::from_iter(listed.skip(1).step_by(2)).join(" ")
    }

    /// Une version d'avant refuse une valeur qu'elle ne connaît pas, et tout le
    /// fichier avec. En ajouter une : augmenter [`VERSION`], puis mettre cette
    /// liste à jour.
    #[test]
    fn a_new_value_asks_for_a_new_version() {
        use crate::config::*;
        let written = [
            ("OriginalMix", values::<OriginalMix>()),
            ("OnScreen", values::<OnScreen>()),
            ("HibikiWeights", values::<HibikiWeights>()),
            ("DictationTrigger", values::<DictationTrigger>()),
            ("DictationOutput", values::<DictationOutput>()),
            ("AnalysisEngine", values::<AnalysisEngine>()),
            ("SpeakerEngine", values::<SpeakerEngine>()),
            ("RecordFormat", values::<RecordFormat>()),
            ("OverlaySize", values::<OverlaySize>()),
            ("OverlayPosition", values::<OverlayPosition>()),
            ("ThemeChoice", values::<ThemeChoice>()),
            ("SidebarChoice", values::<SidebarChoice>()),
            ("TranslatedView", values::<TranslatedView>()),
            ("TriageProtocol", values::<TriageProtocol>()),
        ]
        .map(|(name, values)| format!("{name} : {values}"))
        .join("\n");
        assert_eq!((VERSION, written.as_str()), (6, VALUES));
    }

    const VALUES: &str = "\
         OriginalMix : ducked unchanged muted\n\
         OnScreen : off translation with_original\n\
         HibikiWeights : q8 q6k\n\
         DictationTrigger : hold hands_free\n\
         DictationOutput : type copy\n\
         AnalysisEngine : cohere nemotron service\n\
         SpeakerEngine : light precise\n\
         RecordFormat : opus mp3 flac\n\
         OverlaySize : small medium large\n\
         OverlayPosition : bottom top\n\
         ThemeChoice : auto light dark\n\
         SidebarChoice : auto full rail\n\
         TranslatedView : original translated both\n\
         TriageProtocol : systemone chat";

    #[test]
    fn versions_and_hand_written_fields() {
        let cfg = AppConfig::default();
        let text = to_text(&cfg, &Chains::from_config(&cfg), &Active::default()).unwrap();
        let current = format!("version = {VERSION}\n");
        let unversioned = text.replacen(&current, "", 1);
        assert_eq!(from_text(&unversioned).unwrap().version, VERSION);
        let later = format!("version = {}\n", VERSION + 1);
        let newer = from_text(&text.replacen(&current, &later, 1)).unwrap();
        assert!(newer.newer());
        assert_eq!(newer.cfg, cfg);
        // Une version plus ancienne (1 : sans modèles d'écoute ni de voix des
        // services ; 2 : sans services déclarés sans clé) se lit, puis se
        // réécrit en version courante.
        for old in 1..VERSION {
            let older =
                from_text(&text.replacen(&current, &format!("version = {old}\n"), 1)).unwrap();
            assert_eq!(older.version, old);
            assert!(!older.newer());
            assert_eq!(older.cfg, cfg);
        }
        assert_eq!(written_version(&text), Some(VERSION));
        assert_eq!(written_version("version = 9\ntheme = 3\n"), Some(9));
        assert_eq!(written_version("theme = \"dark\""), None);
        assert_eq!(written_version("version = "), None);
        // Un champ des chaînes écrit à l'ancienne ne compte pas.
        let hand = format!("{text}\n[gemini]\nmodel = \"à-la-main\"\n");
        assert_eq!(from_text(&hand).unwrap().cfg, cfg);
        assert!(from_text("version = \"un\"").is_err());
        assert!(from_text("chains = 3").is_err());
    }
}
