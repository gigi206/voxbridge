//! Contenu de `settings.toml`, la configuration de la refonte : les chaînes
//! des activités ([`Chains`]) y possèdent les moteurs, leurs modèles et leurs
//! relais ; les autres réglages gardent la forme de `config.toml`, sans les
//! champs des chaînes (une seule source par réglage). `config.toml` n'est
//! jamais réécrit : l'ancienne version continue de s'en servir, et la
//! nouvelle en part tant que `settings.toml` n'existe pas ([`migrate`]).
//! Les fichiers eux-mêmes se lisent et s'écrivent dans l'appli.

use serde::{Deserialize, Serialize};

use crate::catalog::{Activity, Chains, Unrepresentable};
use crate::config::AppConfig;

/// Version du format ; un fichier d'une version plus récente se lit, mais
/// ne se réécrit pas (ce qu'elle seule connaît serait perdu).
/// 2 : modèles d'écoute et de voix des services, et leurs voix.
/// 3 : services déclarés sans clé (`keyless`).
pub const VERSION: u32 = 3;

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

/// `settings.toml` tel qu'écrit : la version d'abord, les chaînes en
/// dernier.
#[derive(Serialize)]
struct File<'a> {
    version: u32,
    #[serde(flatten)]
    rest: toml::Table,
    chains: &'a Chains,
}

/// Texte de `settings.toml`.
pub fn to_text(cfg: &AppConfig, chains: &Chains) -> Result<String, toml::ser::Error> {
    let mut rest = toml::Table::try_from(cfg)?;
    strip(&mut rest);
    toml::to_string_pretty(&File {
        version: VERSION,
        rest,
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
    let chains = match table.remove("chains") {
        None => Chains::default(),
        Some(v) => Chains::deserialize(v)?,
    };
    strip(&mut table);
    let defaults = toml::Table::try_from(AppConfig::default()).expect("défauts sérialisables");
    fill(&mut table, &defaults);
    let mut cfg = AppConfig::deserialize(table)?;
    cfg.split_languages();
    let unprojected = chains.project(&mut cfg);
    Ok(Settings {
        cfg,
        chains,
        version,
        unprojected,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::tests::{configs, scrubbed, service, with_chain_run_fields};
    use crate::catalog::{EngineId, Pick, Slot, from_config};
    use crate::config::{
        EngineKind, InterfaceLanguage, Lang, LocalAsr, OverlayPosition, OverlaySize,
        SubtitleEngine, ThemeChoice,
    };

    fn round_trips(cfg: &AppConfig) {
        let chains = Chains::from_config(cfg);
        let text = to_text(cfg, &chains).unwrap();
        let back = from_text(&text).unwrap();
        assert_eq!(back.unprojected, vec![], "{text}");
        assert_eq!(back.chains, chains, "{text}");
        // La dictée et la lecture ne vivent que dans leur chaîne.
        assert_eq!(&with_chain_run_fields(back.cfg, cfg), cfg, "{text}");
        assert_eq!(back.version, VERSION);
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
        for (language, theme) in InterfaceLanguage::ALL
            .into_iter()
            .zip(ThemeChoice::ALL.into_iter().cycle())
        {
            let mut cfg = AppConfig::default();
            cfg.interface.language = language;
            cfg.interface.theme = theme;
            round_trips(&cfg);
        }
        for size in OverlaySize::ALL {
            for position in OverlayPosition::ALL {
                let mut cfg = AppConfig::default();
                cfg.interface.overlay.size = size;
                cfg.interface.overlay.position = position;
                round_trips(&cfg);
            }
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
        let text = to_text(&AppConfig::default(), &Chains::default()).unwrap();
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
        eprintln!("{}", to_text(&cfg, &Chains::from_config(&cfg)).unwrap());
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
        let mut text = to_text(&cfg, &Chains::from_config(&cfg)).unwrap();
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
        let again = from_text(&to_text(&now, &chains).unwrap()).unwrap();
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
    }

    #[test]
    fn versions_and_hand_written_fields() {
        let cfg = AppConfig::default();
        let text = to_text(&cfg, &Chains::from_config(&cfg)).unwrap();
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
