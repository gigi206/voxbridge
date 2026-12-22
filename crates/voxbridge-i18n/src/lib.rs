//! Langue des messages. L'appli la met en service
//! (`voxbridge_app::i18n::apply`) ; le français tant qu'elle ne l'a pas fait
//! (essais, ligne de commande). Crate à part, sans dépendance à l'exécution :
//! le cœur la ré-exporte (`voxbridge_core::i18n`), le téléchargement et les
//! moteurs s'en servent directement.
//!
//! Chaque texte est écrit là où il sert, en français, en anglais et en chinois
//! (`tr!("…", "…", "…")`) ; les autres langues sont dans `lang/`. Une langue
//! oubliée ne compile pas.

use std::sync::atomic::{AtomicU8, Ordering};

#[doc(hidden)]
pub use voxbridge_i18n_macros::tr_in;

/// Le texte de la langue en service : `tr!("Fermer", "Close", "关闭")`. Chaque
/// texte est une chaîne littérale ou un `format!` ; seul celui de la langue en
/// service est calculé.
#[macro_export]
macro_rules! tr {
    ($($texts:tt)*) => {
        $crate::tr_in!($crate, $($texts)*)
    };
}

/// Langue en service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ui {
    Fr,
    En,
    Zh,
}

impl Ui {
    /// Toutes les langues de l'interface, dans l'ordre de la liste des Réglages.
    pub const ALL: [Self; 3] = [Self::Fr, Self::En, Self::Zh];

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

/// Deux-points entre un libellé et son détail : « a : b » en français,
/// « a: b » en anglais, « a：b » en chinois.
pub fn colon() -> &'static str {
    tr!(" : ", ": ", "：")
}

/// Pourquoi un fichier ne s'écrit ou ne se lit pas, dans la langue en
/// service ; les causes rares gardent le texte du système.
pub fn io_reason(e: &std::io::Error) -> String {
    use std::io::ErrorKind as Kind;
    let known = match e.kind() {
        Kind::PermissionDenied => tr!("accès refusé", "permission denied", "没有访问权限"),
        Kind::NotFound => tr!(
            "fichier ou dossier introuvable",
            "file or folder not found",
            "找不到文件或文件夹",
        ),
        Kind::StorageFull => tr!("disque plein", "disk full", "磁盘已满"),
        Kind::QuotaExceeded => tr!(
            "quota de disque dépassé",
            "disk quota exceeded",
            "超出磁盘配额",
        ),
        Kind::ReadOnlyFilesystem => tr!("disque en lecture seule", "read-only disk", "磁盘为只读"),
        _ => return e.to_string(),
    };
    known.to_owned()
}

/// Nombre écrit dans la langue en service : virgule décimale en français,
/// point ailleurs.
pub fn number(value: f64, decimals: usize) -> String {
    number_in(ui(), value, decimals)
}

pub fn number_in(lang: Ui, value: f64, decimals: usize) -> String {
    let text = format!("{value:.decimals$}");
    match lang {
        Ui::Fr => text.replace('.', ","),
        Ui::En | Ui::Zh => text,
    }
}

/// Durée en secondes (« 2,5 s », « 2.5 s », « 2.5 秒 »).
pub fn seconds(value: f64, decimals: usize) -> String {
    let n = number(value, decimals);
    tr!(format!("{n} s"), format!("{n} s"), format!("{n} 秒"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_follow_the_language() {
        assert_eq!(number_in(Ui::Fr, 2.5, 1), "2,5");
        assert_eq!(number_in(Ui::En, 2.5, 1), "2.5");
        assert_eq!(number_in(Ui::Zh, 0.125, 2), "0.12");
    }

    #[test]
    fn tags_go_both_ways() {
        for lang in [Ui::Fr, Ui::En, Ui::Zh] {
            assert_eq!(Ui::from_tag(lang.tag()), Some(lang));
        }
        assert_eq!(Ui::from_tag("de"), None);
    }

    #[test]
    fn common_write_errors_are_said_in_the_interface_language() {
        use std::io::{Error, ErrorKind};
        // Le français, langue de départ : aucun essai de ce paquet ne la change.
        for (kind, said) in [
            (ErrorKind::PermissionDenied, "accès refusé"),
            (ErrorKind::StorageFull, "disque plein"),
            (ErrorKind::ReadOnlyFilesystem, "disque en lecture seule"),
        ] {
            assert_eq!(io_reason(&Error::from(kind)), said);
        }
        // Cause rare : celle du système, telle quelle.
        let other = Error::other("panne");
        assert_eq!(io_reason(&other), "panne");
    }
}
