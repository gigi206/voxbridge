//! Heure locale : celle des noms de fichiers et du compte rendu.

use jiff::civil::DateTime;

/// Date et heure locales, maintenant.
pub fn now() -> DateTime {
    jiff::ZonedDateTime::now().datetime()
}

/// Telles qu'un nom de fichier les porte : `2026-10-19-23h05`.
pub fn stamp(at: DateTime) -> String {
    at.strftime("%Y-%m-%d-%Hh%M").to_string()
}
