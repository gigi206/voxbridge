//! Thème du système, lu sur le portail du bureau (`org.freedesktop.appearance
//! color-scheme`) et suivi pendant que voxbridge tourne.
//!
//! Développement : `VOXBRIDGE_COLOR_SCHEME=sombre|clair` remplace le portail
//! (jamais toucher au réglage du bureau pour essayer).

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use ashpd::desktop::settings::{ColorScheme, Settings};
use futures_util::StreamExt;
use voxbridge_core::config::ThemeChoice;

const UNKNOWN: u8 = 0;
const DARK: u8 = 1;
const LIGHT: u8 = 2;

/// Préférence du système, à jour tant que le fil du portail tourne.
#[derive(Clone)]
pub struct System(Arc<AtomicU8>);

impl System {
    /// Lit le portail dans son propre fil ; `notify` à chaque changement.
    pub fn watch(notify: impl Fn() + Send + 'static) -> Self {
        let state = Arc::new(AtomicU8::new(UNKNOWN));
        match std::env::var("VOXBRIDGE_COLOR_SCHEME").as_deref() {
            Ok("sombre") => state.store(DARK, Ordering::Relaxed),
            Ok("clair") => state.store(LIGHT, Ordering::Relaxed),
            _ => {
                let shared = state.clone();
                let spawned = std::thread::Builder::new()
                    .name("theme-systeme".into())
                    .spawn(move || {
                        let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                            .enable_time()
                            .build()
                        else {
                            return;
                        };
                        runtime.block_on(follow(&shared, &notify));
                    });
                drop(spawned);
            }
        }
        Self(state)
    }

    /// Le système préfère le sombre ; `None` : pas de portail, ou pas
    /// encore de réponse.
    pub fn prefers_dark(&self) -> Option<bool> {
        match self.0.load(Ordering::Relaxed) {
            DARK => Some(true),
            LIGHT => Some(false),
            _ => None,
        }
    }
}

async fn follow(state: &AtomicU8, notify: &(impl Fn() + Send)) {
    let Ok(settings) = Settings::new().await else {
        return;
    };
    let code = |scheme: ColorScheme| match scheme {
        ColorScheme::PreferDark => DARK,
        // « Aucune préférence » : le clair, comme les applis GNOME.
        ColorScheme::PreferLight | ColorScheme::NoPreference => LIGHT,
    };
    if let Ok(scheme) = settings.color_scheme().await {
        state.store(code(scheme), Ordering::Relaxed);
        notify();
    }
    let Ok(mut changes) = settings.receive_color_scheme_changed().await else {
        return;
    };
    while let Some(scheme) = changes.next().await {
        state.store(code(scheme), Ordering::Relaxed);
        notify();
    }
}

/// Thème à mettre : forcé, ou celui du système (sombre tant qu'il est
/// inconnu, comme avant la refonte).
pub fn dark(choice: ThemeChoice, system: Option<bool>) -> bool {
    match choice {
        ThemeChoice::Dark => true,
        ThemeChoice::Light => false,
        ThemeChoice::Auto => system.unwrap_or(true),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_forced_theme_wins_and_unknown_stays_dark() {
        assert!(dark(ThemeChoice::Dark, Some(false)));
        assert!(!dark(ThemeChoice::Light, Some(true)));
        assert!(dark(ThemeChoice::Auto, Some(true)));
        assert!(!dark(ThemeChoice::Auto, Some(false)));
        assert!(dark(ThemeChoice::Auto, None));
    }
}
