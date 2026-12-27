//! Configuration persistante (sans secret), dans `~/.config/voxbridge/` :
//! `settings.toml` (chaînes des activités et autres réglages, format de
//! `voxbridge_core::settings`), repris de `config.toml` tant qu'il n'existe
//! pas. `config.toml` n'est jamais écrit ni déplacé : l'ancienne version
//! continue de s'en servir. La reprise s'enregistre avec le premier réglage
//! changé ; jusque-là, cette version suit `config.toml`.
//!
//! Profils de chaque activité ([`ProfileStore`]) : `settings.toml` porte le
//! profil actif de chacune, son nom compris ; les autres sont dans
//! `profiles.toml`, écrit seulement quand on crée, quitte, renomme ou
//! supprime un profil, ou qu'on lui donne ou retire une application.

use std::io;
use std::path::{Path, PathBuf};

use voxbridge_core::catalog::{self, Activity, Chain, Chains};
use voxbridge_core::config::AppConfig;
use voxbridge_core::settings::{self as file, Active, Profile, Profiles, Settings};
use voxbridge_paths::write_atomic;

use crate::i18n::{io_reason, tr};

const OLD: &str = "config.toml";
const NEW: &str = "settings.toml";
const PROFILES: &str = "profiles.toml";

fn config_dir() -> Option<PathBuf> {
    directories::ProjectDirs::from("", "", "voxbridge").map(|d| d.config_dir().to_owned())
}

/// Ancienne configuration. Son chemin nomme aussi l'instance unique
/// (`instance.rs`) : l'ancienne et la nouvelle version ne tournent pas en
/// même temps sur le même dossier.
pub fn config_path() -> Option<PathBuf> {
    config_dir().map(|d| d.join(OLD))
}

/// Fichier des réglages (suivi par la superposition).
pub fn settings_path() -> Option<PathBuf> {
    config_dir().map(|d| d.join(NEW))
}

/// Réglages qui tournent : la configuration, et les chaînes qui font foi
/// pour les activités qui tournent sur la leur
/// ([`Activity::runs_on_chain`]).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Live {
    pub cfg: AppConfig,
    pub chains: Chains,
}

impl Live {
    /// Chaîne d'une activité ([`catalog::chain_of`]).
    pub fn chain(&self, activity: Activity) -> Chain {
        catalog::chain_of(&self.cfg, &self.chains, activity)
    }

    /// La configuration dit ce que la chaîne de `activity` demande ; sinon,
    /// elle en est restée aux moteurs d'office.
    fn knows(&self, activity: Activity) -> bool {
        let unprojected = self.chains.project(&mut self.cfg.clone());
        unprojected.iter().all(|(a, _)| *a != activity)
    }
}

/// Ce qui interdit de réécrire `settings.toml`.
#[derive(Debug, Clone, Copy)]
enum Frozen {
    /// Écrit par une version plus récente.
    Newer,
    /// Illisible, et resté en place : l'écrire le perdrait.
    Unreadable,
}

/// Ce qu'il faut garder entre deux enregistrements.
pub struct Stored {
    /// Chaînes telles que lues ou enregistrées.
    chains: Chains,
    /// Pourquoi le fichier ne doit pas être réécrit ; aucun : il s'écrit.
    frozen: Option<Frozen>,
    /// Profil actif de chaque activité (nom écrit dans le fichier).
    active: Active,
}

impl Stored {
    /// Refuse de réécrire un fichier qui doit rester tel quel.
    fn check_writable(&self) -> Result<(), String> {
        match self.frozen {
            None => Ok(()),
            Some(Frozen::Newer) => {
                Err(tr!("settings.settings_written_by_a_newer_version_2").into())
            }
            Some(Frozen::Unreadable) => Err(tr!("settings.unreadable_settings_not_saved")),
        }
    }

    /// Aucun changement ne sera enregistré (voir [`Frozen`]).
    pub fn frozen(&self) -> bool {
        self.frozen.is_some()
    }

    /// Profil actif de `activity` ; aucun : ses réglages n'ont pas de nom.
    pub fn profile(&self, activity: Activity) -> Option<&str> {
        self.active.get(activity)
    }
}

/// Réglages au lancement de l'interface, et un avertissement s'il y a lieu.
/// Un `settings.toml` illisible est mis de côté (`settings.toml.bak`) et
/// les réglages repris de `config.toml` s'il y en a un.
pub fn load() -> (Live, Stored, Option<String>) {
    match config_dir() {
        Some(dir) => load_from(&dir, true),
        None => (
            Live::default(),
            Stored {
                chains: Chains::default(),
                frozen: None,
                active: Active::default(),
            },
            None,
        ),
    }
}

/// Réglages d'une fenêtre à part (superposition, langue du lancement) : rien
/// n'est écrit, déplacé ni dit.
pub fn peek() -> Live {
    config_dir().map_or_else(Live::default, |dir| load_from(&dir, false).0)
}

/// Réglages d'une commande du terminal : rien n'est écrit ni déplacé. Un
/// fichier illisible l'arrête : ceux qui serviraient à sa place pourraient
/// envoyer en ligne ce que les siens gardent ici.
pub fn for_command() -> anyhow::Result<Live> {
    config_dir().map_or_else(|| Ok(Live::default()), |dir| command_from(&dir))
}

/// Réglages d'une commande qui écoute la Conversation : ses moteurs inconnus
/// de cette version l'arrêtent aussi, ceux d'office écoutent en ligne.
/// `engine_given` : la commande en dit un elle-même.
pub fn for_conversation(engine_given: bool) -> anyhow::Result<AppConfig> {
    config_dir().map_or_else(
        || Ok(AppConfig::default()),
        |dir| conversation_from(&dir, engine_given),
    )
}

fn conversation_from(dir: &Path, engine_given: bool) -> anyhow::Result<AppConfig> {
    let live = command_from(dir)?;
    if !engine_given && !live.knows(Activity::Conversation) {
        anyhow::bail!(
            "moteurs inconnus de cette version pour la conversation.\nRien n'est lancé : \
             choisissez-les dans la fenêtre de voxbridge."
        );
    }
    Ok(live.cfg)
}

fn command_from(dir: &Path) -> anyhow::Result<Live> {
    type Check = fn(&str) -> Result<(), toml::de::Error>;
    let checks: [(&str, Check); 2] = [
        (NEW, |text| file::from_text(text).map(drop)),
        (OLD, |text| toml::from_str::<AppConfig>(text).map(drop)),
    ];
    // Le premier qui existe est celui qui sert.
    for (name, check) in checks {
        let path = dir.join(name);
        let (why, newer) = match std::fs::read_to_string(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => (Some(io_reason(&e)), false),
            Ok(text) => (
                check(&text).err().map(|e| e.message().to_owned()),
                file::written_version(&text).is_some_and(|v| v > file::VERSION),
            ),
        };
        if let Some(why) = why {
            let advice = if newer {
                "ces réglages viennent d'une version plus récente de voxbridge, lancez la \
                 commande avec elle."
            } else {
                "corrigez ce fichier, ou ouvrez la fenêtre de voxbridge."
            };
            anyhow::bail!(
                "réglages illisibles, {} : {why}\nRien n'est lancé : {advice}",
                path.display()
            );
        }
        break;
    }
    let (live, _, warning) = load_from(dir, false);
    if let Some(warning) = warning {
        eprintln!("{warning}");
    }
    Ok(live)
}

/// Enregistre `cfg` et `chains` (`before` : la configuration du dernier
/// enregistrement ou du lancement). Une activité projetée inchangée garde
/// sa chaîne telle que lue ; celles qui tournent sur leur chaîne
/// s'écrivent telles que `chains` les dit.
pub fn save(
    before: &AppConfig,
    cfg: &AppConfig,
    chains: &Chains,
    stored: &mut Stored,
) -> Result<(), String> {
    save_to(&dir()?, before, cfg, chains, stored)
}

fn dir() -> Result<PathBuf, String> {
    config_dir().ok_or_else(|| tr!("settings.configuration_folder_not_found").to_owned())
}

fn load_from(dir: &Path, set_aside: bool) -> (Live, Stored, Option<String>) {
    let path = dir.join(NEW);
    let mut warnings = Vec::new();
    let mut left_unread = false;
    let settings = match std::fs::read_to_string(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => migrate(dir, &mut warnings),
        Err(e) => {
            left_unread = keep_unreadable(dir, set_aside, &io_reason(&e), &mut warnings);
            migrate(dir, &mut warnings)
        }
        Ok(text) => match file::from_text(&text) {
            Ok(settings) => {
                if settings.newer() {
                    warnings.push(tr!("settings.settings_written_by_a_newer_version").to_owned());
                }
                settings
            }
            // Ce qu'une version plus récente a écrit ne se lit pas ici : le
            // fichier reste à elle, rien ne s'y enregistre.
            Err(e) if file::written_version(&text).is_some_and(|v| v > file::VERSION) => {
                let (why, instead) = (e.message(), instead(dir));
                warnings.push(tr!("settings.written_by_a_newer_version_of"));
                Settings {
                    version: file::written_version(&text).unwrap_or(file::VERSION),
                    ..migrate(dir, &mut warnings)
                }
            }
            Err(e) => {
                left_unread = keep_unreadable(dir, set_aside, e.message(), &mut warnings);
                migrate(dir, &mut warnings)
            }
        },
    };
    warnings.extend(describe(&settings));
    let warning = (!warnings.is_empty()).then(|| warnings.join("\n"));
    let stored = Stored {
        frozen: if settings.newer() {
            Some(Frozen::Newer)
        } else {
            left_unread.then_some(Frozen::Unreadable)
        },
        chains: settings.chains.clone(),
        active: settings.active.clone(),
    };
    let live = Live {
        cfg: settings.cfg,
        chains: settings.chains,
    };
    (live, stored, warning)
}

/// Un `settings.toml` qui ne se lit pas : si `set_aside`, mis de côté sans
/// écraser une copie précédente, et dit dans `warnings`. Vrai : il est resté
/// en place, rien ne doit s'écrire par-dessus.
fn keep_unreadable(dir: &Path, set_aside: bool, why: &str, warnings: &mut Vec<String>) -> bool {
    if !set_aside {
        return true;
    }
    let path = dir.join(NEW);
    let moved = free_backup(&path).and_then(|to| std::fs::rename(&path, &to).map(|()| to));
    let (kept, left) = match moved {
        Ok(to) => {
            let backup = to.display();
            (tr!("settings.old_file_kept_in"), false)
        }
        Err(e) => {
            let e = io_reason(&e);
            (tr!("settings.old_file_not_set_aside"), true)
        }
    };
    let instead = instead(dir);
    warnings.push(tr!("settings.unreadable_settings_taken_from_2"));
    left
}

/// Les réglages qui servent à la place des illisibles ([`migrate`]).
fn instead(dir: &Path) -> String {
    if dir.join(OLD).exists() {
        tr!("settings.taken_from_old")
    } else {
        tr!("settings.default_settings").to_owned()
    }
}

/// `settings.toml.bak`, puis `.bak2`… : le premier nom libre.
fn free_backup(path: &Path) -> io::Result<PathBuf> {
    (1..100)
        .map(|n| {
            let mut name = path.as_os_str().to_owned();
            name.push(if n == 1 {
                ".bak".to_owned()
            } else {
                format!(".bak{n}")
            });
            PathBuf::from(name)
        })
        .find(|p| p.symlink_metadata().is_err())
        .ok_or_else(|| io::ErrorKind::AlreadyExists.into())
}

/// Réglages repris de `config.toml`, sans rien y toucher.
fn migrate(dir: &Path, warnings: &mut Vec<String>) -> Settings {
    let cfg = match std::fs::read_to_string(dir.join(OLD)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => AppConfig::default(),
        Err(e) => {
            let e = io_reason(&e);
            warnings.push(tr!("settings.unreadable_default_settings"));
            AppConfig::default()
        }
        Ok(text) => match toml::from_str::<AppConfig>(&text) {
            Ok(mut cfg) => {
                cfg.split_languages();
                cfg
            }
            Err(e) => {
                let why = e.message();
                warnings.push(tr!("settings.unreadable_default_settings_file_left_as"));
                AppConfig::default()
            }
        },
    };
    file::migrate(cfg)
}

fn activity_name(a: Activity) -> &'static str {
    match a {
        Activity::MyVoice => tr!("settings.my_translated_voice"),
        Activity::AppAudio => tr!("settings.an_apps_sound"),
        Activity::Conversation => tr!("settings.the_conversation"),
        Activity::Dictation => tr!("settings.dictation"),
        Activity::Reading => tr!("settings.reading_aloud"),
    }
}

/// Ce que l'utilisateur doit savoir des réglages lus.
fn describe(settings: &Settings) -> Vec<String> {
    let mut lines = Vec::new();
    if !settings.unprojected.is_empty() {
        let names: Vec<&str> = settings
            .unprojected
            .iter()
            .map(|(a, _)| activity_name(*a))
            .collect();
        let names = names.join(tr!("common.list_comma"));
        lines.push(tr!("settings.engines_for_unknown_to_this_version"));
    }
    lines
}

fn save_to(
    dir: &Path,
    before: &AppConfig,
    cfg: &AppConfig,
    chains: &Chains,
    stored: &mut Stored,
) -> Result<(), String> {
    stored.check_writable()?;
    // Les chaînes suivent `cfg` même si l'écriture échoue : le prochain
    // enregistrement part de là.
    stored.chains = stored.chains.refresh(before, cfg);
    for activity in Activity::ALL.into_iter().filter(|a| a.runs_on_chain()) {
        *stored.chains.get_mut(activity) = chains.get(activity).clone();
    }
    write_settings(dir, cfg, &stored.chains, &stored.active)
}

fn write_settings(
    dir: &Path,
    cfg: &AppConfig,
    chains: &Chains,
    active: &Active,
) -> Result<(), String> {
    let text = file::to_text(cfg, chains, active).map_err(|e| e.to_string())?;
    write_atomic(&dir.join(NEW), text.as_bytes()).map_err(|e| io_reason(&e))
}

/// Les profils de chaque activité : ceux de `profiles.toml`, et ce qui
/// empêche de les changer. Changer de profil écrit d'abord `profiles.toml`
/// (le profil quitté y est gardé), puis `settings.toml` : un échec au second
/// laisse les réglages sous leur ancien nom, rien n'est perdu. Donner une
/// application à un profil n'écrit que `profiles.toml`.
pub struct ProfileStore {
    dir: Option<PathBuf>,
    profiles: Profiles,
    /// Aucun changement possible, et pourquoi : fichier d'une version plus
    /// récente, ou illisible (laissé tel quel).
    pub locked: Option<String>,
    /// Profils qui ne se lisent pas : leur activité, leur nom, pourquoi.
    /// Vérifié une fois, sur les réglages par défaut : un profil ne touche
    /// que son activité.
    unreadable: Vec<(Activity, String, String)>,
    /// Dernière réponse de [`Self::for_apps`] : l'interface la demande à
    /// chaque image, et la recalculer réécrit toute la configuration.
    for_apps: Option<Asked>,
}

/// Un profil inactif qui a des applications, et les réglages courants où il
/// remplacerait son activité.
pub struct ForApps {
    pub name: String,
    pub apps: Vec<String>,
    pub settings: Settings,
}

/// Ce dont une réponse de [`ProfileStore::for_apps`] est partie.
struct Asked {
    activity: Activity,
    cfg: AppConfig,
    chains: Chains,
    active: Option<String>,
    found: Vec<ForApps>,
}

/// Les profils de `profiles` qui ne se lisent pas.
fn unreadable_of(profiles: &Profiles) -> Vec<(Activity, String, String)> {
    let (cfg, chains) = (AppConfig::default(), Chains::default());
    let mut out = Vec::new();
    for activity in Activity::ALL {
        for p in profiles.list(activity) {
            if let Err(e) = p.apply(activity, &cfg, &chains) {
                let why = unreadable_profile(&p.name, e.message());
                out.push((activity, p.name.clone(), why));
            }
        }
    }
    out
}

fn unreadable_profile(name: &str, why: &str) -> String {
    tr!("settings.profile_unreadable_it_can_only_be")
}

/// Profils du dossier de configuration ; rien n'est écrit.
pub fn load_profiles() -> ProfileStore {
    match config_dir() {
        Some(dir) => load_profiles_from(dir),
        None => ProfileStore {
            dir: None,
            profiles: Profiles::default(),
            locked: None,
            unreadable: Vec::new(),
            for_apps: None,
        },
    }
}

fn load_profiles_from(dir: PathBuf) -> ProfileStore {
    let (profiles, locked) = match std::fs::read_to_string(dir.join(PROFILES)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => (Profiles::default(), None),
        Err(e) => (
            Profiles::default(),
            Some(unreadable_profiles(&io_reason(&e))),
        ),
        Ok(text) => match file::profiles_from_text(&text) {
            Ok(p) if p.newer() => (p, Some(newer_profiles().to_owned())),
            Ok(p) => (p, None),
            Err(_) if file::written_version(&text).is_some_and(|v| v > file::VERSION) => {
                (Profiles::default(), Some(newer_profiles().to_owned()))
            }
            Err(e) => (Profiles::default(), Some(unreadable_profiles(e.message()))),
        },
    };
    ProfileStore {
        dir: Some(dir),
        unreadable: unreadable_of(&profiles),
        profiles,
        locked,
        for_apps: None,
    }
}

fn newer_profiles() -> &'static str {
    tr!("settings.profiles_written_by_a_newer_version")
}

fn unreadable_profiles(why: &str) -> String {
    tr!("settings.unreadable_profiles_cant_be_changed_file")
}

impl ProfileStore {
    /// Noms à montrer pour `activity`, l'actif compris.
    pub fn names<'a>(&'a self, activity: Activity, stored: &'a Stored) -> Vec<&'a str> {
        self.profiles.names(activity, stored.profile(activity))
    }

    /// Pourquoi ce profil ne se lit pas, s'il ne se lit pas. L'actif se lit
    /// dans les réglages, pas ici.
    pub fn unreadable(&self, activity: Activity, name: &str, stored: &Stored) -> Option<&str> {
        self.unreadable
            .iter()
            .filter(|_| stored.profile(activity) != Some(name))
            .find(|(a, n, _)| *a == activity && n == name)
            .map(|(_, _, why)| why.as_str())
    }

    /// Les profils inactifs lisibles : leur activité, leur nom, et les
    /// réglages courants (`cfg`) où ils remplaceraient leur activité.
    pub fn others<'a>(
        &'a self,
        cfg: &AppConfig,
        stored: &Stored,
    ) -> Vec<(Activity, &'a str, Settings)> {
        let mut out = Vec::new();
        let mut base = None;
        for activity in Activity::ALL {
            for p in self.profiles.list(activity) {
                if stored.profile(activity) == Some(p.name.as_str()) {
                    continue;
                }
                let base = base.get_or_insert_with(|| file::Base::new(cfg, &stored.chains));
                if let Ok(settings) = p.apply_on(activity, base) {
                    out.push((activity, p.name.as_str(), settings));
                }
            }
        }
        out
    }

    /// Applications du profil `name` de `activity`.
    pub fn apps(&self, activity: Activity, name: &str) -> &[String] {
        self.profiles
            .get(activity, name)
            .map_or(&[], |p| p.apps.as_slice())
    }

    /// Les profils inactifs de `activity` qui ont des applications et se
    /// lisent, leurs réglages posés sur `cfg`. Gardés tant que rien de ce
    /// dont ils partent ne change.
    pub fn for_apps(&mut self, activity: Activity, cfg: &AppConfig, stored: &Stored) -> &[ForApps] {
        let active = stored.profile(activity);
        let same = |asked: &Asked| {
            asked.activity == activity
                && asked.active.as_deref() == active
                && asked.chains == stored.chains
                && asked.cfg == *cfg
        };
        if !self.for_apps.as_ref().is_some_and(same) {
            let mut base = None;
            let mut found = Vec::new();
            for p in self.profiles.list(activity) {
                if p.apps.is_empty() || active == Some(p.name.as_str()) {
                    continue;
                }
                let base = base.get_or_insert_with(|| file::Base::new(cfg, &stored.chains));
                if let Ok(settings) = p.apply_on(activity, base) {
                    found.push(ForApps {
                        name: p.name.clone(),
                        apps: p.apps.clone(),
                        settings,
                    });
                }
            }
            self.for_apps = Some(Asked {
                activity,
                cfg: cfg.clone(),
                chains: stored.chains.clone(),
                active: active.map(str::to_owned),
                found,
            });
        }
        self.for_apps.as_ref().map_or(&[], |asked| &asked.found)
    }

    /// Donne l'application `app` au profil `to` de `activity`, ou la retire.
    /// Seul `profiles.toml` change.
    pub fn assign_app(
        &mut self,
        activity: Activity,
        app: &str,
        to: Option<&str>,
        cfg: &AppConfig,
        stored: &Stored,
    ) -> Result<(), String> {
        let dir = self.writable(stored)?;
        // L'actif sans entrée dans le fichier en reçoit une.
        let mut next = self.with_active(activity, cfg, stored)?;
        next.assign(activity, app, to);
        self.write(&dir, next)
    }

    /// Dossier où écrire, si rien ne l'empêche.
    fn writable(&self, stored: &Stored) -> Result<PathBuf, String> {
        stored.check_writable()?;
        if let Some(why) = &self.locked {
            return Err(why.clone());
        }
        self.dir
            .clone()
            .ok_or_else(|| tr!("settings.configuration_folder_not_found").to_owned())
    }

    /// Écrit `next` s'il diffère, puis le garde.
    fn write(&mut self, dir: &Path, next: Profiles) -> Result<(), String> {
        if next != self.profiles {
            let text = file::profiles_to_text(&next).map_err(|e| e.to_string())?;
            write_atomic(&dir.join(PROFILES), text.as_bytes()).map_err(|e| io_reason(&e))?;
            self.unreadable = unreadable_of(&next);
            self.profiles = next;
            self.for_apps = None;
        }
        Ok(())
    }

    /// Les profils, celui de `activity` gardé tel qu'il est maintenant.
    fn with_active(
        &self,
        activity: Activity,
        cfg: &AppConfig,
        stored: &Stored,
    ) -> Result<Profiles, String> {
        let mut next = self.profiles.clone();
        if let Some(active) = stored.profile(activity) {
            let now = Profile::capture(active, activity, cfg, &stored.chains);
            next.put(activity, now.map_err(|e| e.to_string())?);
        }
        Ok(next)
    }

    /// Enregistre `stored` sous ses nouveaux noms ; un échec remet les
    /// anciens (`before`).
    fn save_names(
        dir: &Path,
        cfg: &AppConfig,
        chains: &Chains,
        stored: &mut Stored,
        before: Active,
    ) -> Result<(), String> {
        save_to(dir, cfg, cfg, chains, stored).inspect_err(|_| stored.active = before)
    }

    /// Nouveau profil `name` (déjà vérifié) de `activity` : ses réglages
    /// enregistrés (`cfg`, `chains`), sous ce nom ; il devient l'actif.
    pub fn create(
        &mut self,
        activity: Activity,
        name: &str,
        cfg: &AppConfig,
        chains: &Chains,
        stored: &mut Stored,
    ) -> Result<(), String> {
        let dir = self.writable(stored)?;
        let mut next = self.with_active(activity, cfg, stored)?;
        let profile = Profile::capture(name, activity, cfg, &stored.chains);
        next.put(activity, profile.map_err(|e| e.to_string())?);
        self.write(&dir, next)?;
        let before = stored.active.clone();
        stored.active.set(activity, Some(name));
        Self::save_names(&dir, cfg, chains, stored, before)
    }

    /// Passe `activity` au profil `to` : l'actif est gardé tel qu'il est,
    /// puis `to` remplace sa chaîne et ses réglages ; le reste ne change pas.
    /// Rend les réglages et ce qui en est à signaler.
    pub fn switch(
        &mut self,
        activity: Activity,
        to: &str,
        cfg: &AppConfig,
        stored: &mut Stored,
    ) -> Result<(Live, Option<String>), String> {
        let dir = self.writable(stored)?;
        if stored.profile(activity) == Some(to) {
            return Err(tr!("settings.profile_already_active").into());
        }
        let Some(profile) = self.profiles.get(activity, to) else {
            return Err(tr!("settings.profile_not_found"));
        };
        let mut target = profile
            .apply(activity, cfg, &stored.chains)
            .map_err(|e| unreadable_profile(to, e.message()))?;
        let next = self.with_active(activity, cfg, stored)?;
        self.write(&dir, next)?;
        let mut active = stored.active.clone();
        active.set(activity, Some(to));
        write_settings(&dir, &target.cfg, &target.chains, &active)?;
        *stored = Stored {
            chains: target.chains.clone(),
            frozen: None,
            active,
        };
        // Seulement ce qui touche l'activité changée : le reste a été dit au
        // lancement.
        target.unprojected.retain(|(a, _)| *a == activity);
        let notes = describe(&target);
        let warning = (!notes.is_empty()).then(|| notes.join("\n"));
        Ok((
            Live {
                cfg: target.cfg,
                chains: target.chains,
            },
            warning,
        ))
    }

    /// Renomme `from` en `to` (déjà vérifié).
    pub fn rename(
        &mut self,
        activity: Activity,
        from: &str,
        to: &str,
        cfg: &AppConfig,
        chains: &Chains,
        stored: &mut Stored,
    ) -> Result<(), String> {
        let dir = self.writable(stored)?;
        let mut next = self.profiles.clone();
        next.rename(activity, from, to);
        self.write(&dir, next)?;
        if stored.profile(activity) == Some(from) {
            let before = stored.active.clone();
            stored.active.set(activity, Some(to));
            Self::save_names(&dir, cfg, chains, stored, before)?;
        }
        Ok(())
    }

    /// Supprime `name` ; l'actif : ses réglages restent, sans nom.
    pub fn delete(
        &mut self,
        activity: Activity,
        name: &str,
        cfg: &AppConfig,
        chains: &Chains,
        stored: &mut Stored,
    ) -> Result<(), String> {
        let dir = self.writable(stored)?;
        let mut next = self.profiles.clone();
        next.remove(activity, name);
        self.write(&dir, next)?;
        if stored.profile(activity) == Some(name) {
            let before = stored.active.clone();
            stored.active.set(activity, None);
            Self::save_names(&dir, cfg, chains, stored, before)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use voxbridge_core::config::{AppSelector, EngineKind, Lang, OriginalMix, SubtitleEngine};

    #[test]
    fn toml_roundtrip_of_a_full_config() {
        let mut cfg = AppConfig::default();
        cfg.incoming.app = Some(AppSelector::Name("Firefox".into()));
        cfg.incoming.original_mix = OriginalMix::Ducked { level: 0.35 };
        cfg.incoming.output = Some("alsa_output.usb".into());
        cfg.outgoing.flow.engine = EngineKind::Hibiki;
        cfg.outgoing.flow.source_lang = Some(Lang::new("fr"));
        cfg.outgoing.mic = Some("alsa_input.usb".into());
        cfg.hibiki.cfg_alpha = 2.5;
        let text = toml::to_string_pretty(&cfg).unwrap();
        let back: AppConfig = toml::from_str(&text).unwrap();
        assert_eq!(back, cfg, "{text}");
    }

    /// Dossier temporaire propre à un test.
    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("voxbridge-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Noms et contenus du dossier, triés.
    fn snapshot(dir: &Path) -> Vec<(String, Vec<u8>)> {
        let mut all: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| {
                let e = e.unwrap();
                (
                    e.file_name().to_string_lossy().into_owned(),
                    std::fs::read(e.path()).unwrap(),
                )
            })
            .collect();
        all.sort();
        all
    }

    fn names(dir: &Path) -> Vec<String> {
        snapshot(dir).into_iter().map(|(n, _)| n).collect()
    }

    fn old_config() -> AppConfig {
        let mut cfg = AppConfig::default();
        cfg.outgoing.mic = Some("alsa_input.usb".into());
        cfg.subtitles.engine = SubtitleEngine::Nemotron;
        cfg.gemini.outgoing_model = "gemini-mine".into();
        cfg
    }

    fn write_old(dir: &Path, cfg: &AppConfig) {
        std::fs::write(dir.join(OLD), toml::to_string_pretty(cfg).unwrap()).unwrap();
    }

    #[test]
    fn instance_name_still_follows_config_toml() {
        let path = config_path().unwrap();
        assert!(
            path.ends_with("voxbridge/config.toml"),
            "{}",
            path.display()
        );
    }

    #[test]
    fn missing_files_give_defaults_silently() {
        let dir = temp_dir("settings-absent");
        let (live, _, warning) = load_from(&dir, true);
        assert_eq!((live.cfg, warning), (AppConfig::default(), None));
        assert!(names(&dir).is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Reprise de `config.toml` : rien n'est écrit, ni par l'interface ni
    /// par les commandes, tant qu'aucun réglage ne change.
    #[test]
    fn migration_reads_config_toml_and_writes_nothing() {
        let dir = temp_dir("settings-reprise");
        write_old(&dir, &old_config());
        let before = snapshot(&dir);
        let (live, _, warning) = load_from(&dir, true);
        assert_eq!((&live.cfg, warning), (&old_config(), None));
        assert_eq!(peek_from(&dir), old_config());
        assert_eq!(snapshot(&dir), before);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unreadable_config_toml_is_left_alone() {
        let dir = temp_dir("settings-ancien-illisible");
        std::fs::write(dir.join(OLD), "[outgoing\nmic = 3").unwrap();
        let before = snapshot(&dir);
        let (live, _, warning) = load_from(&dir, true);
        assert_eq!(live.cfg, AppConfig::default());
        assert!(warning.unwrap().contains("laissé tel quel"));
        assert_eq!(snapshot(&dir), before);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// `settings.toml` illisible : mis de côté par l'interface (jamais par
    /// les commandes), réglages repris de `config.toml`.
    #[test]
    fn unreadable_settings_fall_back_to_config_toml() {
        let dir = temp_dir("settings-illisible");
        write_old(&dir, &old_config());
        std::fs::write(dir.join(NEW), "[outgoing\nmic = 3").unwrap();
        let before = snapshot(&dir);
        assert_eq!(peek_from(&dir), old_config());
        assert_eq!(snapshot(&dir), before);
        let (live, _, warning) = load_from(&dir, true);
        assert_eq!(live.cfg, old_config());
        let warning = warning.unwrap();
        assert!(warning.contains("settings.toml.bak"), "{warning}");
        assert!(warning.contains("repris de config.toml"), "{warning}");
        assert_eq!(names(&dir), ["config.toml", "settings.toml.bak"]);
        assert_eq!(
            std::fs::read_to_string(dir.join("settings.toml.bak")).unwrap(),
            "[outgoing\nmic = 3"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Une commande s'arrête sur des réglages illisibles, sans toucher au
    /// fichier ; sans fichier, elle prend ceux d'office.
    #[test]
    fn a_command_never_runs_on_other_settings_than_the_ones_written() {
        let dir = temp_dir("settings-commande");
        assert_eq!(command_from(&dir).unwrap().cfg, AppConfig::default());
        write_old(&dir, &old_config());
        assert_eq!(command_from(&dir).unwrap().cfg, old_config());
        for (name, text) in [
            (OLD, "[outgoing\nmic = 3"),
            (NEW, "[outgoing\nmic = 3"),
            (NEW, "version = 999\noutgoing = 3"),
        ] {
            std::fs::write(dir.join(name), text).unwrap();
            let before = snapshot(&dir);
            let why = command_from(&dir).expect_err(text).to_string();
            assert!(why.contains(name), "{why}");
            // Ce fichier-là n'a pas de faute à corriger.
            let newer = text.contains("999");
            assert_eq!(why.contains("plus récente"), newer, "{why}");
            assert_eq!(why.contains("corrigez"), !newer, "{why}");
            assert_eq!(snapshot(&dir), before);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// La Conversation réglée sur ce que cette version ne connaît pas : les
    /// moteurs d'office écoutent en ligne, une commande ne les prend pas à sa
    /// place. Un moteur donné avec la commande lève l'arrêt.
    #[test]
    fn a_command_never_listens_online_instead_of_an_unknown_engine() {
        let dir = temp_dir("settings-moteur-inconnu");
        let mut cfg = AppConfig::default();
        cfg.subtitles.engine = SubtitleEngine::Cohere;
        cfg.subtitles.fallback = false;
        let text = file::to_text(&cfg, &Chains::from_config(&cfg), &Active::default()).unwrap();
        std::fs::write(dir.join(NEW), &text).unwrap();
        assert_eq!(conversation_from(&dir, false).unwrap(), cfg);
        let (before, conversation) = text.split_once("[[chains.conversation.steps]]").unwrap();
        let engine = "engine = \"cohere\"\n";
        assert!(conversation.contains(engine), "{conversation}");
        for unknown in [
            "engine = \"whisper-9\"\n",
            // Un relais que l'interface ne propose pas, écrit à la main.
            "engine = \"cohere\"\nbackups = [{ engine = \"nemotron\" }]\n",
        ] {
            let changed = conversation.replacen(engine, unknown, 1);
            let text = format!("{before}[[chains.conversation.steps]]{changed}");
            std::fs::write(dir.join(NEW), text).unwrap();
            let why = conversation_from(&dir, false).expect_err(unknown);
            assert!(why.to_string().contains("la conversation"), "{why}");
            assert!(conversation_from(&dir, true).is_ok(), "{unknown}");
            // Les autres commandes gardent leurs réglages.
            assert!(command_from(&dir).is_ok(), "{unknown}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// La cause d'un échec se dit dans la langue de l'interface.
    #[test]
    fn a_failed_save_says_why_in_the_ui_language() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("settings-lecture-seule");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        let (live, mut stored, _) = load_from(&dir, true);
        let why = save_to(&dir, &live.cfg, &live.cfg, &live.chains, &mut stored);
        // Pour l'administrateur, aucun dossier n'est en lecture seule.
        if let Err(why) = why {
            assert_eq!(why, "accès refusé");
        }
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// La copie du profil actif ne sert pas tant qu'il l'est : abîmée, elle ne
    /// le rend pas illisible.
    #[test]
    fn a_broken_copy_does_not_make_the_active_profile_unreadable() {
        let dictation = Activity::Dictation;
        let dir = temp_dir("settings-profil-copie");
        let cfg = old_config();
        let text = file::to_text(&cfg, &Chains::from_config(&cfg), &Active::default()).unwrap();
        std::fs::write(dir.join(NEW), text).unwrap();
        let (live, mut stored, _) = load_from(&dir, true);
        let mut store = load_profiles_from(dir.clone());
        for name in ["Seul", "Réunion"] {
            store
                .create(dictation, name, &live.cfg, &live.chains, &mut stored)
                .unwrap();
        }
        let version = file::VERSION;
        let broken = |name| format!("[[dictation]]\nname = \"{name}\"\ndictation = 3\n");
        let text = format!(
            "version = {version}\n{}{}",
            broken("Seul"),
            broken("Réunion")
        );
        std::fs::write(dir.join(PROFILES), text).unwrap();
        let mut store = load_profiles_from(dir.clone());
        assert!(store.unreadable(dictation, "Seul", &stored).is_some());
        assert_eq!(store.unreadable(dictation, "Réunion", &stored), None);
        store
            .assign_app(dictation, "code", Some("Réunion"), &live.cfg, &stored)
            .unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Sans l'ancien fichier, ce sont les réglages par défaut, et c'est dit.
    #[test]
    fn unreadable_settings_alone_fall_back_to_the_defaults() {
        let dir = temp_dir("settings-illisible-seul");
        std::fs::write(dir.join(NEW), "[outgoing\nmic = 3").unwrap();
        let (live, _, warning) = load_from(&dir, true);
        assert_eq!(live.cfg, AppConfig::default());
        let warning = warning.unwrap();
        assert!(warning.contains("réglages par défaut"), "{warning}");
        assert!(!warning.contains(OLD), "{warning}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Un seul octet hors UTF-8 (un « é » en Latin-1) : mis de côté comme une
    /// erreur de syntaxe, sans écraser une copie précédente.
    #[test]
    fn settings_that_are_not_utf8_are_set_aside() {
        let dir = temp_dir("settings-latin1");
        write_old(&dir, &old_config());
        let bytes = b"# r\xe9glages\nversion = 1\n";
        std::fs::write(dir.join(NEW), bytes).unwrap();
        std::fs::write(dir.join(format!("{NEW}.bak")), "plus ancienne").unwrap();
        let (live, mut stored, warning) = load_from(&dir, true);
        assert_eq!(live.cfg, old_config());
        assert!(warning.unwrap().contains("settings.toml.bak2"));
        let kept = std::fs::read(dir.join(format!("{NEW}.bak2"))).unwrap();
        assert_eq!(kept, bytes);
        let older = std::fs::read_to_string(dir.join(format!("{NEW}.bak"))).unwrap();
        assert_eq!(older, "plus ancienne");
        save_to(&dir, &live.cfg, &live.cfg, &live.chains, &mut stored).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Mise de côté impossible (plus aucun nom libre) : le fichier reste, et
    /// rien ne s'écrit par-dessus.
    #[test]
    fn settings_that_cannot_be_set_aside_are_never_overwritten() {
        let dir = temp_dir("settings-fige");
        write_old(&dir, &old_config());
        let text = "[outgoing\nmic = 3";
        std::fs::write(dir.join(NEW), text).unwrap();
        std::fs::write(dir.join(format!("{NEW}.bak")), "").unwrap();
        for n in 2..100 {
            std::fs::write(dir.join(format!("{NEW}.bak{n}")), "").unwrap();
        }
        let (live, mut stored, warning) = load_from(&dir, true);
        assert!(
            warning
                .unwrap()
                .contains("aucun changement ne sera enregistré")
        );
        assert!(save_to(&dir, &live.cfg, &live.cfg, &live.chains, &mut stored).is_err());
        assert_eq!(std::fs::read_to_string(dir.join(NEW)).unwrap(), text);
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn peek_from(dir: &Path) -> AppConfig {
        load_from(dir, false).0.cfg
    }

    /// Un réglage changé puis enregistré, comme le fait la fenêtre.
    fn change(dir: &Path, live: &mut Live, stored: &mut Stored, edit: impl FnOnce(&mut AppConfig)) {
        let before = live.cfg.clone();
        edit(&mut live.cfg);
        save_to(dir, &before, &live.cfg, &live.chains, stored).unwrap();
    }

    fn written(dir: &Path) -> Active {
        file::from_text(&std::fs::read_to_string(dir.join(NEW)).unwrap())
            .unwrap()
            .active
    }

    /// Créer, changer, passer de l'un à l'autre, renommer, supprimer, pour
    /// une activité : le profil actif vit dans `settings.toml`, les autres
    /// dans `profiles.toml` ; les autres activités, les services et
    /// l'interface ne bougent pas ; une étape inconnue survit.
    #[test]
    fn profiles_keep_each_their_settings() {
        use voxbridge_core::config::Lang;
        let reading = Activity::Reading;
        let dir = temp_dir("settings-profils");
        let mut cfg = old_config();
        cfg.interface.theme = voxbridge_core::config::ThemeChoice::Dark;
        let mut text = file::to_text(&cfg, &Chains::from_config(&cfg), &Active::default()).unwrap();
        text.push_str("\n[[chains.reading.steps]]\nslot = \"lip-sync\"\nengine = \"x\"\n");
        std::fs::write(dir.join(NEW), &text).unwrap();
        let (mut live, mut stored, _) = load_from(&dir, true);
        let mut store = load_profiles_from(dir.clone());
        assert!(store.names(reading, &stored).is_empty());
        assert_eq!(stored.profile(reading), None);
        // Le premier profil de la lecture : ses réglages, sous un nom.
        store
            .create(reading, "Français", &live.cfg, &live.chains, &mut stored)
            .unwrap();
        assert_eq!(written(&dir).get(reading), Some("Français"));
        assert_eq!(written(&dir).get(Activity::Dictation), None);
        assert_eq!(store.names(reading, &stored), ["Français"]);
        assert!(store.names(Activity::Dictation, &stored).is_empty());
        change(&dir, &mut live, &mut stored, |c| {
            c.reader.output = Some("casque".into())
        });
        // Un second, copie du premier tel qu'il est devenu.
        store
            .create(reading, "Allemand", &live.cfg, &live.chains, &mut stored)
            .unwrap();
        assert_eq!(store.names(reading, &stored), ["Français", "Allemand"]);
        change(&dir, &mut live, &mut stored, |c| {
            c.reader.language = Lang::new("de");
            c.reader.output = None;
        });
        // Pendant « Allemand » : une autre activité et les déclarations
        // changent ; elles ne suivent aucun profil de la lecture.
        change(&dir, &mut live, &mut stored, |c| {
            c.outgoing.mic = Some("autre".into());
            c.services.push(voxbridge_core::config::ServiceConfig {
                id: "maison".into(),
                name: "Maison".into(),
                protocol: Default::default(),
                base_url: "http://127.0.0.1:8931/v1".into(),
                models: Vec::new(),
                keyless: true,
            });
            c.interface.theme = voxbridge_core::config::ThemeChoice::Light;
        });
        let german = live.cfg.clone();
        // Retour à « Français » : la lecture d'alors, le reste d'aujourd'hui.
        let (back, warning) = store
            .switch(reading, "Français", &live.cfg, &mut stored)
            .unwrap();
        assert_eq!(warning, None);
        assert_eq!(back.cfg.reader.output.as_deref(), Some("casque"));
        assert_eq!(back.cfg.reader.language, cfg.reader.language);
        assert_eq!(back.cfg.outgoing, german.outgoing);
        assert_eq!(back.cfg.services, german.services);
        assert_eq!(back.cfg.interface, german.interface);
        assert_eq!(back.chains.reading.unread, live.chains.reading.unread);
        assert!(!back.chains.reading.unread.is_empty());
        assert_eq!(written(&dir).get(reading), Some("Français"));
        assert_eq!(load_from(&dir, false).0, back);
        live = back;
        // « Allemand » a été gardé tel qu'il était en le quittant.
        let (again, _) = store
            .switch(reading, "Allemand", &live.cfg, &mut stored)
            .unwrap();
        assert_eq!(again.cfg, german);
        live = again;
        assert!(
            store
                .switch(reading, "Allemand", &live.cfg, &mut stored)
                .is_err()
        );
        assert!(
            store
                .switch(reading, "Inconnu", &live.cfg, &mut stored)
                .is_err()
        );
        let dictation = Activity::Dictation;
        assert!(
            store
                .switch(dictation, "Allemand", &live.cfg, &mut stored)
                .is_err()
        );
        // Un profil d'une autre activité, du même nom : à part.
        store
            .create(dictation, "Allemand", &live.cfg, &live.chains, &mut stored)
            .unwrap();
        assert_eq!(written(&dir).get(dictation), Some("Allemand"));
        // Renommer l'actif, puis l'autre.
        store
            .rename(
                reading,
                "Allemand",
                "Deutsch",
                &live.cfg,
                &live.chains,
                &mut stored,
            )
            .unwrap();
        assert_eq!(written(&dir).get(reading), Some("Deutsch"));
        assert_eq!(written(&dir).get(dictation), Some("Allemand"));
        store
            .rename(
                reading,
                "Français",
                "FR",
                &live.cfg,
                &live.chains,
                &mut stored,
            )
            .unwrap();
        assert_eq!(store.names(reading, &stored), ["FR", "Deutsch"]);
        // Supprimer l'autre, puis l'actif : ses réglages restent, sans nom.
        store
            .delete(reading, "FR", &live.cfg, &live.chains, &mut stored)
            .unwrap();
        assert_eq!(store.names(reading, &stored), ["Deutsch"]);
        store
            .delete(reading, "Deutsch", &live.cfg, &live.chains, &mut stored)
            .unwrap();
        assert!(store.names(reading, &stored).is_empty());
        assert_eq!(written(&dir).get(reading), None);
        assert_eq!(load_from(&dir, false).0, live);
        // Relu depuis le disque : seul le profil de la dictée reste.
        let reread = load_profiles_from(dir.clone());
        assert!(reread.names(reading, &stored).is_empty());
        assert_eq!(reread.names(dictation, &stored), ["Allemand"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Réglages ou profils d'une version plus récente : aucun changement de
    /// profil, aucun fichier réécrit.
    #[test]
    fn newer_files_lock_the_profiles() {
        let dir = temp_dir("settings-profils-recents");
        let cfg = old_config();
        let a = Activity::Conversation;
        let text = file::to_text(&cfg, &Chains::from_config(&cfg), &Active::default()).unwrap();
        std::fs::write(dir.join(NEW), text).unwrap();
        let (live, mut stored, _) = load_from(&dir, true);
        let mut store = load_profiles_from(dir.clone());
        store
            .create(a, "A", &live.cfg, &live.chains, &mut stored)
            .unwrap();
        store
            .create(a, "B", &live.cfg, &live.chains, &mut stored)
            .unwrap();
        let (now, later) = (file::VERSION, file::VERSION + 1);
        let profiles = std::fs::read_to_string(dir.join(PROFILES))
            .unwrap()
            .replacen(
                &format!("version = {now}"),
                &format!("version = {later}"),
                1,
            );
        std::fs::write(dir.join(PROFILES), &profiles).unwrap();
        let before = snapshot(&dir);
        let mut store = load_profiles_from(dir.clone());
        assert!(store.locked.as_deref().unwrap().contains("plus récente"));
        assert_eq!(store.names(a, &stored), ["A", "B"]);
        assert!(store.switch(a, "A", &live.cfg, &mut stored).is_err());
        assert!(
            store
                .create(a, "C", &live.cfg, &live.chains, &mut stored)
                .is_err()
        );
        assert!(
            store
                .rename(a, "A", "Z", &live.cfg, &live.chains, &mut stored)
                .is_err()
        );
        assert!(
            store
                .delete(a, "A", &live.cfg, &live.chains, &mut stored)
                .is_err()
        );
        assert_eq!(snapshot(&dir), before);
        // Illisible : même chose, fichier laissé tel quel.
        std::fs::write(dir.join(PROFILES), "[[reading]\n").unwrap();
        let mut store = load_profiles_from(dir.clone());
        assert!(store.locked.as_deref().unwrap().contains("illisible"));
        assert!(store.switch(a, "A", &live.cfg, &mut stored).is_err());
        let left = || std::fs::read_to_string(dir.join(PROFILES)).unwrap();
        assert_eq!(left(), "[[reading]\n");
        // Réglages plus récents : rien non plus.
        let mut store = load_profiles_from(dir.clone());
        store.locked = None;
        stored.frozen = Some(Frozen::Newer);
        assert!(
            store
                .create(a, "C", &live.cfg, &live.chains, &mut stored)
                .is_err()
        );
        assert_eq!(left(), "[[reading]\n");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Les applications d'un profil : seuls les profils inactifs en
    /// remplacent les réglages, avec les leurs ; en changeant d'actif les
    /// rôles s'échangent, et l'affectation n'écrit que `profiles.toml`.
    #[test]
    fn an_application_takes_its_profiles_settings() {
        use voxbridge_core::config::Lang;
        let dictation = Activity::Dictation;
        let dir = temp_dir("settings-profils-applications");
        let cfg = old_config();
        let text = file::to_text(&cfg, &Chains::from_config(&cfg), &Active::default()).unwrap();
        std::fs::write(dir.join(NEW), text).unwrap();
        let (mut live, mut stored, _) = load_from(&dir, true);
        let mut store = load_profiles_from(dir.clone());
        store
            .create(dictation, "Anglais", &live.cfg, &live.chains, &mut stored)
            .unwrap();
        change(&dir, &mut live, &mut stored, |c| {
            c.dictation.language = Lang::new("en-US")
        });
        store
            .create(dictation, "Allemand", &live.cfg, &live.chains, &mut stored)
            .unwrap();
        change(&dir, &mut live, &mut stored, |c| {
            c.dictation.language = Lang::new("de-DE")
        });
        let settings = std::fs::read(dir.join(NEW)).unwrap();
        for (app, profile) in [("thunderbird", "Anglais"), ("ghostty", "Allemand")] {
            store
                .assign_app(dictation, app, Some(profile), &live.cfg, &stored)
                .unwrap();
        }
        assert_eq!(std::fs::read(dir.join(NEW)).unwrap(), settings);
        let taken = |store: &mut ProfileStore, cfg: &AppConfig, stored: &Stored| {
            store
                .for_apps(dictation, cfg, stored)
                .iter()
                .map(|p| {
                    let language = p.settings.cfg.dictation.language.clone();
                    (p.name.clone(), p.apps.clone(), language)
                })
                .collect::<Vec<_>>()
        };
        let of = |name: &str, app: &str, lang| {
            vec![(name.to_owned(), vec![app.to_owned()], Lang::new(lang))]
        };
        // « Allemand » est actif : seul « Anglais » remplace les réglages.
        assert_eq!(
            taken(&mut store, &live.cfg, &stored),
            of("Anglais", "thunderbird", "en-US")
        );
        let (back, _) = store
            .switch(dictation, "Anglais", &live.cfg, &mut stored)
            .unwrap();
        assert_eq!(
            taken(&mut store, &back.cfg, &stored),
            of("Allemand", "ghostty", "de-DE")
        );
        // Une réponse gardée suit une nouvelle affectation et un réglage.
        store
            .assign_app(dictation, "code", Some("Allemand"), &back.cfg, &stored)
            .unwrap();
        assert_eq!(
            taken(&mut store, &back.cfg, &stored)[0].1,
            ["ghostty", "code"]
        );
        // Un réglage hors de la dictée, qu'aucun profil ne porte.
        let mut moved = back.cfg.clone();
        moved.outgoing.mic = Some("autre".into());
        let kept = store.for_apps(dictation, &moved, &stored);
        assert_eq!(kept[0].settings.cfg.outgoing.mic.as_deref(), Some("autre"));
        let reread = load_profiles_from(dir.clone());
        assert_eq!(reread.apps(dictation, "Anglais"), ["thunderbird"]);
        assert_eq!(reread.apps(dictation, "Allemand"), ["ghostty", "code"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Le premier réglage changé écrit `settings.toml`, jamais
    /// `config.toml` ; ensuite, cette version lit `settings.toml`.
    #[test]
    fn saving_writes_settings_toml_only() {
        let dir = temp_dir("settings-enregistrement");
        write_old(&dir, &old_config());
        let old = std::fs::read(dir.join(OLD)).unwrap();
        let (before, mut stored, _) = load_from(&dir, true);
        let mut cfg = before.cfg.clone();
        cfg.subtitles.engine = SubtitleEngine::Cohere;
        cfg.outgoing.mic = Some("alsa_input.autre".into());
        save_to(&dir, &before.cfg, &cfg, &before.chains, &mut stored).unwrap();
        assert_eq!(names(&dir), ["config.toml", "settings.toml"]);
        assert_eq!(std::fs::read(dir.join(OLD)).unwrap(), old);
        let (again, _, warning) = load_from(&dir, true);
        assert_eq!((&again.cfg, warning), (&cfg, None));
        assert_eq!(again.chains.dictation, before.chains.dictation);
        assert_eq!(peek_from(&dir), cfg);
        // Un nouveau `config.toml` (l'ancienne version) n'y change plus rien.
        write_old(&dir, &AppConfig::default());
        assert_eq!(peek_from(&dir), cfg);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_newer_file_is_read_but_never_rewritten() {
        let dir = temp_dir("settings-plus-recent");
        let cfg = old_config();
        let (now, later) = (file::VERSION, file::VERSION + 1);
        let text = file::to_text(&cfg, &Chains::from_config(&cfg), &Active::default())
            .unwrap()
            .replacen(
                &format!("version = {now}"),
                &format!("version = {later}"),
                1,
            );
        std::fs::write(dir.join(NEW), &text).unwrap();
        let (read, mut stored, warning) = load_from(&dir, true);
        assert_eq!(read.cfg, cfg);
        assert!(warning.unwrap().contains("plus récente"));
        let mut changed = read.cfg.clone();
        changed.outgoing.mic = None;
        assert!(save_to(&dir, &read.cfg, &changed, &read.chains, &mut stored).is_err());
        assert_eq!(std::fs::read_to_string(dir.join(NEW)).unwrap(), text);
        // Illisible ici (un réglage qu'elle seule connaît) : ni mis de côté,
        // ni réécrit ; les réglages viennent de `config.toml`.
        assert!(text.contains("\ntheme = \""));
        let unknown = text.replacen("\ntheme = \"", "\ntheme = 3 # \"", 1);
        std::fs::write(dir.join(NEW), &unknown).unwrap();
        write_old(&dir, &cfg);
        let (read, mut stored, warning) = load_from(&dir, true);
        assert_eq!(read.cfg, cfg);
        assert!(warning.unwrap().contains("illisible ici"));
        assert!(save_to(&dir, &read.cfg, &changed, &read.chains, &mut stored).is_err());
        assert_eq!(std::fs::read_to_string(dir.join(NEW)).unwrap(), unknown);
        assert!(!dir.join(format!("{NEW}.bak")).exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unknown_engines_are_announced_and_kept() {
        let dir = temp_dir("settings-inconnus");
        let cfg = old_config();
        let text = file::to_text(&cfg, &Chains::from_config(&cfg), &Active::default())
            .unwrap()
            .replace("engine = \"hibiki\"", "engine = \"hibiki-2\"")
            .replace(
                "engine = \"gemini:translate\"\nmodel = \"gemini-mine\"",
                "engine = \"babel\"",
            );
        std::fs::write(dir.join(NEW), &text).unwrap();
        let (read, mut stored, warning) = load_from(&dir, true);
        let warning = warning.unwrap();
        assert!(warning.contains("ma voix traduite"), "{warning}");
        assert_eq!(
            read.cfg.outgoing.flow.engine,
            AppConfig::default().outgoing.flow.engine
        );
        let mut changed = read.cfg.clone();
        changed.dictation.language = Lang::new("de");
        save_to(&dir, &read.cfg, &changed, &read.chains, &mut stored).unwrap();
        assert!(
            std::fs::read_to_string(dir.join(NEW))
                .unwrap()
                .contains("babel")
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// La dictée garde son modèle de transcription Gemini et les
    /// sous-titres le leur, à travers deux enregistrements et une relecture.
    #[test]
    fn dictation_and_subtitles_keep_their_own_model_through_the_file() {
        let dir = temp_dir("settings-deux-modeles");
        let (start, mut stored, _) = load_from(&dir, true);
        let mut live = start.clone();
        live.cfg.subtitles.engine = SubtitleEngine::Gemini;
        live.cfg.gemini.transcribe_model = "gemini-b".into();
        let d = Activity::Dictation;
        let a = catalog::Pick::gemini(catalog::GeminiFamily::Transcribe, "gemini-a");
        let chain = catalog::choose(d, &live.chain(d), catalog::Slot::Listen, a.clone()).0;
        catalog::set_chain(&mut live.cfg, &mut live.chains, d, chain).unwrap();
        save_to(&dir, &start.cfg, &live.cfg, &live.chains, &mut stored).unwrap();
        // Un réglage sans rapport, enregistré à part.
        let before = live.cfg.clone();
        live.cfg.outgoing.mic = Some("alsa_input.usb".into());
        save_to(&dir, &before, &live.cfg, &live.chains, &mut stored).unwrap();
        let (again, _, warning) = load_from(&dir, true);
        assert_eq!(warning, None);
        let listen = |l: &Live, activity| {
            let chain = l.chain(activity);
            chain.step(catalog::Slot::Listen).unwrap().pick.clone()
        };
        assert_eq!(listen(&again, d), a);
        assert_eq!(
            listen(&again, Activity::Conversation),
            catalog::Pick::gemini(catalog::GeminiFamily::Transcribe, "gemini-b")
        );
        // Ce qui tourne, relu : la configuration et chaque chaîne.
        assert_eq!(again.cfg, live.cfg);
        for activity in Activity::ALL {
            assert_eq!(again.chain(activity), live.chain(activity), "{activity:?}");
        }
        // La dictée écoute avec son modèle, pas celui des sous-titres.
        let dictation = crate::dictation::DictationSettings::new(&again.cfg, &again.chain(d));
        assert_eq!(
            dictation.listen,
            Some(crate::dictation::Listener::Gemini("gemini-a".into()))
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn save_replaces_the_file_atomically() {
        let dir = temp_dir("settings-atomique");
        let sub = dir.join("sous-dossier");
        let (before, mut stored, _) = load_from(&sub, true);
        let chains = &before.chains;
        save_to(
            &sub,
            &before.cfg,
            &AppConfig::default(),
            chains,
            &mut stored,
        )
        .unwrap();
        save_to(&sub, &before.cfg, &old_config(), chains, &mut stored).unwrap();
        assert_eq!(peek_from(&sub), old_config());
        assert_eq!(names(&sub), ["settings.toml"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Reprise d'une configuration réelle (copie), si on la donne :
    /// `VOXBRIDGE_CATALOG_CONFIG=<chemin absolu> cargo test -p voxbridge-app
    /// settings`.
    #[test]
    fn real_config_migrates_if_given() {
        let Some(path) = std::env::var_os("VOXBRIDGE_CATALOG_CONFIG") else {
            return;
        };
        let dir = temp_dir("settings-reelle");
        std::fs::copy(&path, dir.join(OLD)).unwrap();
        let old = std::fs::read(dir.join(OLD)).unwrap();
        let (live, mut stored, warning) = load_from(&dir, true);
        assert_eq!(warning, None);
        save_to(&dir, &live.cfg, &live.cfg, &live.chains, &mut stored).unwrap();
        let (again, _, warning) = load_from(&dir, true);
        assert_eq!((&again, warning), (&live, None));
        assert_eq!(std::fs::read(dir.join(OLD)).unwrap(), old);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn muted_and_unchanged_modes_roundtrip() {
        for mix in [OriginalMix::Muted, OriginalMix::Unchanged] {
            let mut cfg = AppConfig::default();
            cfg.incoming.original_mix = mix;
            let back: AppConfig = toml::from_str(&toml::to_string_pretty(&cfg).unwrap()).unwrap();
            assert_eq!(back.incoming.original_mix, mix);
        }
    }
}
