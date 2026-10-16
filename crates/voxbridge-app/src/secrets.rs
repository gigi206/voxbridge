//! Clé API Gemini : trousseau système (Secret Service) en priorité, c'est la
//! clé saisie dans l'interface ; sinon variable d'environnement
//! `GEMINI_API_KEY` (développement avec mise). Jamais écrite dans un fichier.

const SERVICE: &str = "voxbridge";
const USER: &str = "gemini-api-key";
const ENV: &str = "GEMINI_API_KEY";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeySource {
    Environment,
    Keyring,
}

/// La clé et son origine, s'il y en a une.
pub fn gemini_api_key() -> Option<(String, KeySource)> {
    keyring_key()
        .map(|k| (k, KeySource::Keyring))
        .or_else(|| env_key().map(|k| (k, KeySource::Environment)))
}

/// Une clé est aussi définie dans la variable d'environnement.
pub fn env_key_present() -> bool {
    env_key().is_some()
}

fn keyring_key() -> Option<String> {
    keyring::Entry::new(SERVICE, USER)
        .and_then(|e| e.get_password())
        .ok()
        .filter(|k| !k.trim().is_empty())
}

fn env_key() -> Option<String> {
    std::env::var(ENV).ok().filter(|k| !k.trim().is_empty())
}

/// Les 4 derniers caractères : reconnaître une clé sans l'afficher.
pub fn key_tail(key: &str) -> String {
    let chars: Vec<char> = key.trim().chars().collect();
    chars[chars.len().saturating_sub(4)..].iter().collect()
}

/// Enregistre la clé dans le trousseau système.
pub fn save_gemini_api_key(key: &str) -> Result<(), String> {
    keyring::Entry::new(SERVICE, USER)
        .and_then(|e| e.set_password(key.trim()))
        .map_err(|e| e.to_string())
}

/// Retire la clé du trousseau (sans effet si elle n'y est pas).
pub fn delete_gemini_api_key() -> Result<(), String> {
    match keyring::Entry::new(SERVICE, USER).and_then(|e| e.delete_credential()) {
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
