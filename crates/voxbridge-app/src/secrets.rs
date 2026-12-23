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

/// Une clé que voxbridge peut lire.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum KeyId {
    Gemini,
    /// Passerelle du tri donnée à la main.
    Triage,
    /// Service déclaré, par son identifiant.
    Service(String),
}

/// La clé et son origine ; `Ok(None)` : il n'y en a pas ; `Err` : le trousseau
/// ne se lit pas (verrouillé, refusé, absent) et rien d'autre ne la donne.
pub type Lookup = Result<Option<(String, KeySource)>, String>;

/// Lit une clé. Peut attendre longtemps (trousseau verrouillé : mot de passe
/// demandé) : jamais sur le fil de la fenêtre.
pub fn lookup(id: &KeyId) -> Lookup {
    let (user, env) = match id {
        KeyId::Gemini => (USER.to_owned(), Some(ENV)),
        KeyId::Triage => (TRIAGE_USER.to_owned(), Some(TRIAGE_ENV)),
        KeyId::Service(id) => (service_user(id), None),
    };
    with_env(keyring_key(&user), env.and_then(env_key))
}

/// Le trousseau d'abord, sinon la variable d'environnement.
fn with_env(read: Result<Option<String>, String>, env: Option<String>) -> Lookup {
    match (read, env) {
        (Ok(Some(key)), _) => Ok(Some((key, KeySource::Keyring))),
        (_, Some(key)) => Ok(Some((key, KeySource::Environment))),
        (read, None) => read.map(|_| None),
    }
}

/// La clé, ou rien (absente comme illisible).
pub fn value(id: &KeyId) -> Option<String> {
    lookup(id).ok().flatten().map(|(key, _)| key)
}

/// La clé et son origine, s'il y en a une.
pub fn gemini_api_key() -> Option<(String, KeySource)> {
    lookup(&KeyId::Gemini).ok().flatten()
}

/// La clé Gemini d'une commande qui en a besoin, ou pourquoi elle manque.
pub fn require_gemini() -> Result<String, String> {
    match lookup(&KeyId::Gemini) {
        Ok(Some((key, _))) => Ok(key),
        Ok(None) => {
            Err("clé Gemini absente : variable d'environnement GEMINI_API_KEY ou trousseau".into())
        }
        Err(e) => Err(format!("trousseau illisible : {e}")),
    }
}

/// La clé Gemini, sans sa provenance.
pub fn gemini_key() -> Option<String> {
    gemini_api_key().map(|(key, _)| key)
}

/// Une clé est aussi définie dans la variable d'environnement.
pub fn env_key_present() -> bool {
    env_key(ENV).is_some()
}

/// L'entrée de `user`. Trousseau qui ne s'est pas ouvert : sa vraie cause (la
/// bibliothèque dirait seulement qu'elle n'en a pas).
fn entry(user: &str) -> Result<keyring::Entry, String> {
    if let Err(e) = keyring::Entry::store_status() {
        return Err(e.to_string());
    }
    keyring::Entry::new(SERVICE, user).map_err(|e| e.to_string())
}

fn keyring_key(user: &str) -> Result<Option<String>, String> {
    answered(entry(user)?.get_password())
}

/// Seule l'entrée qui n'existe pas (ou vide) est une clé absente : toute autre
/// erreur laisse la question ouverte.
fn answered(read: keyring::Result<String>) -> Result<Option<String>, String> {
    match read {
        Ok(key) => Ok(Some(key).filter(|k| !k.trim().is_empty())),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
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
    value(&KeyId::Service(id.to_owned()))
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
    entry(user)?
        .set_password(key.trim())
        .map_err(|e| e.to_string())
}

fn delete(user: &str) -> Result<(), String> {
    match entry(user)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_missing_entry_is_an_absent_key() {
        assert_eq!(answered(Ok("abc".into())), Ok(Some("abc".into())));
        assert_eq!(answered(Ok("  ".into())), Ok(None));
        assert_eq!(answered(Err(keyring::Error::NoEntry)), Ok(None));
        let locked = keyring::Error::NoStorageAccess("verrouillé".into());
        assert!(answered(Err(locked)).is_err());
        assert!(answered(Err(keyring::Error::NoDefaultStore)).is_err());
    }

    #[test]
    fn the_environment_stands_in_for_an_unreadable_keyring() {
        let env = || Some("env".to_owned());
        let from = |key: &str, source| Ok(Some((key.to_owned(), source)));
        assert_eq!(
            with_env(Ok(Some("t".into())), env()),
            from("t", KeySource::Keyring)
        );
        assert_eq!(
            with_env(Err("x".into()), env()),
            from("env", KeySource::Environment)
        );
        assert_eq!(with_env(Err("x".into()), None), Err("x".into()));
        assert_eq!(with_env(Ok(None), None), Ok(None));
    }

    #[test]
    fn tail_shows_only_the_last_four_characters() {
        assert_eq!(key_tail("AIzaSyExemple1234"), "1234");
        assert_eq!(key_tail("  ab12 \n"), "ab12");
        assert_eq!(key_tail("ab"), "ab");
        assert_eq!(key_tail("clé€"), "clé€");
    }
}
