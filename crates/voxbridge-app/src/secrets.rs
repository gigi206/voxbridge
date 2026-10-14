//! Clé API Gemini : variable d'environnement `GEMINI_API_KEY` en priorité,
//! sinon trousseau système (Secret Service). Jamais écrite dans un fichier.

const SERVICE: &str = "voxbridge";
const USER: &str = "gemini-api-key";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeySource {
    Environment,
    Keyring,
}

/// La clé et son origine, s'il y en a une.
pub fn gemini_api_key() -> Option<(String, KeySource)> {
    if let Some(key) = std::env::var("GEMINI_API_KEY")
        .ok()
        .filter(|k| !k.trim().is_empty())
    {
        return Some((key, KeySource::Environment));
    }
    keyring::Entry::new(SERVICE, USER)
        .and_then(|e| e.get_password())
        .ok()
        .filter(|k| !k.trim().is_empty())
        .map(|k| (k, KeySource::Keyring))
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
