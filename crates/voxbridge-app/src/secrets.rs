//! Clés API : trousseau système (Secret Service) en priorité, c'est la clé
//! saisie dans l'interface. Pour Gemini et la passerelle du tri de
//! l'assistant, sinon variable d'environnement (`GEMINI_API_KEY`,
//! développement avec mise ; `VOXBRIDGE_TRIAGE_API_KEY`) ; pour les services
//! déclarés, le trousseau seulement. Jamais écrites dans un fichier.

use voxbridge_core::config;

const SERVICE: &str = "voxbridge";
const USER: &str = "gemini-api-key";
const ENV: &str = "GEMINI_API_KEY";
const TRIAGE_USER: &str = "triage-api-key";
const TRIAGE_ENV: &str = "VOXBRIDGE_TRIAGE_API_KEY";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeySource {
    Environment,
    Keyring,
}

/// La clé et son origine, s'il y en a une.
pub fn gemini_api_key() -> Option<(String, KeySource)> {
    key(USER, ENV)
}

/// La clé Gemini, sans sa provenance.
pub fn gemini_key() -> Option<String> {
    gemini_api_key().map(|(key, _)| key)
}

/// Une clé est aussi définie dans la variable d'environnement.
pub fn env_key_present() -> bool {
    env_key(ENV).is_some()
}

/// Clé de la passerelle du tri (modèle de décision), et son origine.
pub fn triage_api_key() -> Option<(String, KeySource)> {
    key(TRIAGE_USER, TRIAGE_ENV)
}

fn key(user: &str, env: &str) -> Option<(String, KeySource)> {
    keyring_key(user)
        .map(|k| (k, KeySource::Keyring))
        .or_else(|| env_key(env).map(|k| (k, KeySource::Environment)))
}

fn keyring_key(user: &str) -> Option<String> {
    keyring::Entry::new(SERVICE, user)
        .and_then(|e| e.get_password())
        .ok()
        .filter(|k| !k.trim().is_empty())
}

fn env_key(env: &str) -> Option<String> {
    std::env::var(env).ok().filter(|k| !k.trim().is_empty())
}

/// Les 4 derniers caractères : reconnaître une clé sans l'afficher.
pub fn key_tail(key: &str) -> String {
    let chars: Vec<char> = key.trim().chars().collect();
    chars[chars.len().saturating_sub(4)..].iter().collect()
}

/// Enregistre la clé dans le trousseau système.
pub fn save_gemini_api_key(key: &str) -> Result<(), String> {
    save(USER, key)
}

/// Retire la clé du trousseau (sans effet si elle n'y est pas).
pub fn delete_gemini_api_key() -> Result<(), String> {
    delete(USER)
}

/// Entrée du trousseau d'un service déclaré (par identifiant, jamais par
/// nom : un renommage garde la clé).
fn service_user(id: &str) -> String {
    format!("service-{id}")
}

/// Clé d'un service déclaré (trousseau seulement).
pub fn service_key(id: &str) -> Option<String> {
    keyring_key(&service_user(id))
}

/// Clé à envoyer à un service ([`config::service_credential`]) : vide s'il
/// est déclaré sans clé ; `None` : elle manque dans le trousseau.
pub fn service_credential(id: &str, keyless: bool) -> Option<String> {
    config::service_credential(id, keyless, service_key)
}

pub fn save_service_key(id: &str, key: &str) -> Result<(), String> {
    save(&service_user(id), key)
}

pub fn delete_service_key(id: &str) -> Result<(), String> {
    delete(&service_user(id))
}

fn save(user: &str, key: &str) -> Result<(), String> {
    keyring::Entry::new(SERVICE, user)
        .and_then(|e| e.set_password(key.trim()))
        .map_err(|e| e.to_string())
}

fn delete(user: &str) -> Result<(), String> {
    match keyring::Entry::new(SERVICE, user).and_then(|e| e.delete_credential()) {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_shows_only_the_last_four_characters() {
        assert_eq!(key_tail("AIzaSyExemple1234"), "1234");
        assert_eq!(key_tail("  ab12 \n"), "ab12");
        assert_eq!(key_tail("ab"), "ab");
        assert_eq!(key_tail("clé€"), "clé€");
    }
}
