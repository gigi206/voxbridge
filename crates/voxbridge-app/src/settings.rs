//! Configuration persistante : `~/.config/voxbridge/config.toml` (sans secret).

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use voxbridge_core::config::AppConfig;

pub fn config_path() -> Option<PathBuf> {
    directories::ProjectDirs::from("", "", "voxbridge").map(|d| d.config_dir().join("config.toml"))
}

/// Config enregistrée, ou les valeurs par défaut si elle est absente. Si elle
/// est illisible : valeurs par défaut et avertissement, le fichier étant mis
/// de côté (`config.toml.bak`) avant que l'enregistrement suivant ne le remplace.
pub fn load() -> (AppConfig, Option<String>) {
    match config_path() {
        Some(path) => load_from(&path),
        None => (AppConfig::default(), None),
    }
}

/// Config enregistrée pour les commandes en ligne : valeurs par défaut si
/// elle est absente ou illisible, sans rien déplacer (c'est l'interface qui
/// met de côté un fichier illisible).
pub fn peek() -> AppConfig {
    config_path()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| parse(&text).ok())
        .unwrap_or_default()
}

fn parse(text: &str) -> Result<AppConfig, toml::de::Error> {
    let mut cfg: AppConfig = toml::from_str(text)?;
    cfg.split_languages();
    Ok(cfg)
}

fn load_from(path: &Path) -> (AppConfig, Option<String>) {
    let problem = match std::fs::read_to_string(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return (AppConfig::default(), None),
        Err(e) => e.to_string(),
        Ok(text) => match parse(&text) {
            Ok(cfg) => return (cfg, None),
            Err(e) => e.message().to_owned(),
        },
    };
    let backup = path.with_extension("toml.bak");
    let kept = match std::fs::rename(path, &backup) {
        Ok(()) => format!("ancien fichier gardé dans {}", backup.display()),
        Err(e) => format!("ancien fichier non mis de côté : {e}"),
    };
    let warning = format!("configuration illisible ({problem}) : réglages par défaut ; {kept}");
    (AppConfig::default(), Some(warning))
}

pub fn save(cfg: &AppConfig) -> Result<(), String> {
    let path = config_path().ok_or("dossier de configuration introuvable")?;
    save_to(&path, cfg).map_err(|e| e.to_string())
}

/// Écriture atomique : fichier temporaire synchronisé puis renommé ; un
/// plantage laisse l'ancienne version ou la nouvelle, jamais un fichier tronqué.
fn save_to(path: &Path, cfg: &AppConfig) -> io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("chemin sans dossier"))?;
    std::fs::create_dir_all(dir)?;
    let text = toml::to_string_pretty(cfg).map_err(io::Error::other)?;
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
    use voxbridge_core::config::{AppSelector, EngineKind, Lang, OriginalMix};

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

    #[test]
    fn missing_file_gives_defaults_silently() {
        let dir = temp_dir("settings-absent");
        assert_eq!(
            load_from(&dir.join("config.toml")),
            (AppConfig::default(), None)
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unreadable_file_is_set_aside_with_a_warning() {
        let dir = temp_dir("settings-illisible");
        let path = dir.join("config.toml");
        std::fs::write(&path, "[outgoing\nmic = 3").unwrap();
        let (cfg, warning) = load_from(&path);
        assert_eq!(cfg, AppConfig::default());
        let warning = warning.unwrap();
        assert!(warning.contains("config.toml.bak"), "{warning}");
        assert!(!path.exists());
        assert_eq!(
            std::fs::read_to_string(dir.join("config.toml.bak")).unwrap(),
            "[outgoing\nmic = 3"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn save_replaces_the_file_atomically() {
        let dir = temp_dir("settings-enregistrement");
        let path = dir.join("sous-dossier/config.toml");
        let mut cfg = AppConfig::default();
        cfg.outgoing.mic = Some("alsa_input.usb".into());
        save_to(&path, &AppConfig::default()).unwrap();
        save_to(&path, &cfg).unwrap();
        assert_eq!(load_from(&path), (cfg, None));
        let names: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["config.toml"]);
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
