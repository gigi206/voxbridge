//! Configuration persistante (sans secret), dans `~/.config/voxbridge/` :
//! `settings.toml` (chaînes des activités et autres réglages, format de
//! `voxbridge_core::settings`), repris de `config.toml` tant qu'il n'existe
//! pas. `config.toml` n'est jamais écrit ni déplacé : l'ancienne version
//! continue de s'en servir. La reprise s'enregistre avec le premier réglage
//! changé ; jusque-là, cette version suit `config.toml`.

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use voxbridge_core::catalog::{self, Activity, Chain, Chains};
use voxbridge_core::config::AppConfig;
use voxbridge_core::settings::{self as file, Settings};

use crate::i18n::tr;

const OLD: &str = "config.toml";
const NEW: &str = "settings.toml";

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
}

/// Ce qu'il faut garder entre deux enregistrements.
pub struct Stored {
    /// Chaînes telles que lues ou enregistrées.
    chains: Chains,
    /// Fichier d'une version plus récente : jamais réécrit.
    newer: bool,
}

/// Réglages au lancement de l'interface, et un avertissement s'il y a lieu.
/// Un `settings.toml` illisible est mis de côté (`settings.toml.bak`) et
/// les réglages repris de `config.toml`.
pub fn load() -> (Live, Stored, Option<String>) {
    match config_dir() {
        Some(dir) => load_from(&dir, true),
        None => (
            Live::default(),
            Stored {
                chains: Chains::default(),
                newer: false,
            },
            None,
        ),
    }
}

/// Réglages pour les commandes en ligne : rien n'est écrit ni déplacé.
pub fn peek() -> Live {
    config_dir().map_or_else(Live::default, |dir| load_from(&dir, false).0)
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
    let dir = config_dir().ok_or(tr(
        "dossier de configuration introuvable",
        "configuration folder not found",
        "找不到配置文件夹",
    ))?;
    save_to(&dir, before, cfg, chains, stored)
}

fn load_from(dir: &Path, set_aside: bool) -> (Live, Stored, Option<String>) {
    let path = dir.join(NEW);
    let mut warnings = Vec::new();
    let settings = match std::fs::read_to_string(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => migrate(dir, &mut warnings),
        Err(e) => {
            warnings.push(tr(
                format!("{NEW} illisible ({e}) : réglages repris de {OLD}"),
                format!("{NEW} unreadable ({e}): settings taken from {OLD}"),
                format!("无法读取 {NEW}（{e}）：已沿用 {OLD} 中的设置"),
            ));
            migrate(dir, &mut warnings)
        }
        Ok(text) => match file::from_text(&text) {
            Ok(settings) => {
                if settings.newer() {
                    warnings.push(
                        tr(
                            "Réglages écrits par une version plus récente de voxbridge : lus, mais \
                             aucun changement ne sera enregistré.",
                            "Settings written by a newer version of voxbridge: read, but no \
                             change will be saved.",
                            "设置由较新版本的 voxbridge 写入：已读取，但不会保存任何更改。",
                        )
                        .to_owned(),
                    );
                }
                settings
            }
            // Ce qu'une version plus récente a écrit ne se lit pas ici : le
            // fichier reste à elle, rien ne s'y enregistre.
            Err(e) if file::written_version(&text).is_some_and(|v| v > file::VERSION) => {
                let why = e.message();
                warnings.push(tr(
                    format!(
                        "{NEW} écrit par une version plus récente de voxbridge, illisible ici \
                         ({why}) : réglages repris de {OLD}, fichier laissé tel quel ; aucun \
                         changement ne sera enregistré."
                    ),
                    format!(
                        "{NEW} written by a newer version of voxbridge, unreadable here \
                         ({why}): settings taken from {OLD}, file left as is; no change will \
                         be saved."
                    ),
                    format!(
                        "{NEW} 由较新版本的 voxbridge 写入，此处无法读取（{why}）：已沿用 {OLD} \
                         中的设置，文件保持原样；不会保存任何更改。"
                    ),
                ));
                Settings {
                    version: file::written_version(&text).unwrap_or(file::VERSION),
                    ..migrate(dir, &mut warnings)
                }
            }
            Err(e) => {
                let kept = if set_aside {
                    let backup = dir.join(format!("{NEW}.bak"));
                    match std::fs::rename(&path, &backup) {
                        Ok(()) => {
                            let backup = backup.display();
                            tr(
                                format!("ancien fichier gardé dans {backup}"),
                                format!("old file kept in {backup}"),
                                format!("旧文件保存在 {backup}"),
                            )
                        }
                        Err(e) => tr(
                            format!("ancien fichier non mis de côté : {e}"),
                            format!("old file not set aside: {e}"),
                            format!("旧文件未能另存：{e}"),
                        ),
                    }
                } else {
                    tr("fichier laissé tel quel", "file left as is", "文件保持原样").to_owned()
                };
                let why = e.message();
                warnings.push(tr(
                    format!("{NEW} illisible ({why}) : réglages repris de {OLD} ; {kept}"),
                    format!("{NEW} unreadable ({why}): settings taken from {OLD}; {kept}"),
                    format!("无法读取 {NEW}（{why}）：已沿用 {OLD} 中的设置；{kept}"),
                ));
                migrate(dir, &mut warnings)
            }
        },
    };
    warnings.extend(describe(&settings));
    let warning = (!warnings.is_empty()).then(|| warnings.join("\n"));
    let stored = Stored {
        newer: settings.newer(),
        chains: settings.chains.clone(),
    };
    let live = Live {
        cfg: settings.cfg,
        chains: settings.chains,
    };
    (live, stored, warning)
}

/// Réglages repris de `config.toml`, sans rien y toucher.
fn migrate(dir: &Path, warnings: &mut Vec<String>) -> Settings {
    let cfg = match std::fs::read_to_string(dir.join(OLD)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => AppConfig::default(),
        Err(e) => {
            warnings.push(tr(
                format!("{OLD} illisible ({e}) : réglages par défaut"),
                format!("{OLD} unreadable ({e}): default settings"),
                format!("无法读取 {OLD}（{e}）：使用默认设置"),
            ));
            AppConfig::default()
        }
        Ok(text) => match toml::from_str::<AppConfig>(&text) {
            Ok(mut cfg) => {
                cfg.split_languages();
                cfg
            }
            Err(e) => {
                let why = e.message();
                warnings.push(tr(
                    format!(
                        "{OLD} illisible ({why}) : réglages par défaut, fichier laissé tel quel"
                    ),
                    format!("{OLD} unreadable ({why}): default settings, file left as is"),
                    format!("无法读取 {OLD}（{why}）：使用默认设置，文件保持原样"),
                ));
                AppConfig::default()
            }
        },
    };
    file::migrate(cfg)
}

fn activity_name(a: Activity) -> &'static str {
    match a {
        Activity::MyVoice => tr("ma voix traduite", "my translated voice", "翻译我的声音"),
        Activity::AppAudio => tr("le son d'une appli", "an app's sound", "应用声音"),
        Activity::Conversation => tr("la conversation", "the conversation", "对话"),
        Activity::Dictation => tr("la dictée", "dictation", "听写"),
        Activity::Reading => tr("la lecture à voix haute", "reading aloud", "朗读"),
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
        let names = names.join(tr(", ", ", ", "、"));
        lines.push(tr(
            format!(
                "Moteurs de {names} inconnus de cette version : réglages par défaut en attendant, \
                 ceux du fichier sont gardés."
            ),
            format!(
                "Engines for {names} unknown to this version: default settings for now, those in \
                 the file are kept."
            ),
            format!("此版本无法识别{names}的引擎：暂用默认设置，文件中的设置会保留。"),
        ));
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
    if stored.newer {
        return Err(tr(
            "réglages écrits par une version plus récente de voxbridge : non enregistrés",
            "settings written by a newer version of voxbridge: not saved",
            "设置由较新版本的 voxbridge 写入：未保存",
        )
        .into());
    }
    // Les chaînes suivent `cfg` même si l'écriture échoue : le prochain
    // enregistrement part de là.
    stored.chains = stored.chains.refresh(before, cfg);
    for activity in Activity::ALL.into_iter().filter(|a| a.runs_on_chain()) {
        *stored.chains.get_mut(activity) = chains.get(activity).clone();
    }
    let text = file::to_text(cfg, &stored.chains).map_err(|e| e.to_string())?;
    write_atomic(&dir.join(NEW), &text).map_err(|e| e.to_string())
}

/// Écriture atomique : fichier temporaire synchronisé puis renommé ; un
/// plantage laisse l'ancienne version ou la nouvelle, jamais un fichier tronqué.
fn write_atomic(path: &Path, text: &str) -> io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("chemin sans dossier"))?;
    std::fs::create_dir_all(dir)?;
    let tmp = path.with_extension("toml.tmp");
    let mut file = std::fs::File::create(&tmp)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    std::fs::rename(&tmp, path)?;
    std::fs::File::open(dir)?.sync_all()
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
        assert_eq!(names(&dir), ["config.toml", "settings.toml.bak"]);
        assert_eq!(
            std::fs::read_to_string(dir.join("settings.toml.bak")).unwrap(),
            "[outgoing\nmic = 3"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn peek_from(dir: &Path) -> AppConfig {
        load_from(dir, false).0.cfg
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
        let text = file::to_text(&cfg, &Chains::from_config(&cfg))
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
        let text = file::to_text(&cfg, &Chains::from_config(&cfg))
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
