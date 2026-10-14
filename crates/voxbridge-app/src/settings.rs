//! Configuration persistante : `~/.config/voxbridge/config.toml` (sans secret).

use std::path::PathBuf;

use voxbridge_core::config::AppConfig;

pub fn config_path() -> Option<PathBuf> {
    directories::ProjectDirs::from("", "", "voxbridge").map(|d| d.config_dir().join("config.toml"))
}

/// Config enregistrée, ou les valeurs par défaut si absente ou illisible.
pub fn load() -> AppConfig {
    config_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|text| toml::from_str(&text).ok())
        .unwrap_or_default()
}

pub fn save(cfg: &AppConfig) -> Result<(), String> {
    let path = config_path().ok_or("dossier de configuration introuvable")?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let text = toml::to_string_pretty(cfg).map_err(|e| e.to_string())?;
    std::fs::write(path, text).map_err(|e| e.to_string())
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
