//! Langue des messages : français, anglais ou chinois (simplifié). L'appli
//! la met en service (`voxbridge_app::i18n::apply`) ; le français tant
//! qu'elle ne l'a pas fait (essais du cœur).
//!
//! Chaque texte est écrit là où il sert, dans les trois langues à la fois
//! (`tr("…", "…", "…")`) : une langue oubliée ne compile pas.

use std::sync::atomic::{AtomicU8, Ordering};

/// Langue en service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ui {
    Fr,
    En,
    Zh,
}

impl Ui {
    /// Nom de la langue dans cette langue (liste des Réglages).
    pub fn native_name(self) -> &'static str {
        match self {
            Self::Fr => "Français",
            Self::En => "English",
            Self::Zh => "简体中文",
        }
    }

    /// Étiquette transmise aux processus enfants (bulle, superposition).
    pub fn tag(self) -> &'static str {
        match self {
            Self::Fr => "fr",
            Self::En => "en",
            Self::Zh => "zh",
        }
    }

    pub fn from_tag(tag: &str) -> Option<Self> {
        match tag {
            "fr" => Some(Self::Fr),
            "en" => Some(Self::En),
            "zh" => Some(Self::Zh),
            _ => None,
        }
    }

    fn code(self) -> u8 {
        match self {
            Self::Fr => 0,
            Self::En => 1,
            Self::Zh => 2,
        }
    }

    fn from_code(code: u8) -> Self {
        match code {
            1 => Self::En,
            2 => Self::Zh,
            _ => Self::Fr,
        }
    }
}

static CURRENT: AtomicU8 = AtomicU8::new(0);

/// Langue en service.
pub fn ui() -> Ui {
    Ui::from_code(CURRENT.load(Ordering::Relaxed))
}

/// Met `lang` en service.
pub fn set(lang: Ui) {
    CURRENT.store(lang.code(), Ordering::Relaxed);
}

/// Variable d'environnement qui donne la langue aux processus enfants.
pub const CHILD_ENV: &str = "VOXBRIDGE_UI_LANG";

/// Le texte de la langue en service.
pub fn tr<T>(fr: T, en: T, zh: T) -> T {
    match ui() {
        Ui::Fr => fr,
        Ui::En => en,
        Ui::Zh => zh,
    }
}
