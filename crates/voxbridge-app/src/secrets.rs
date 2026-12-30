//! Clés API : trousseau système (Secret Service) en priorité, c'est la clé
//! saisie dans l'interface. Pour Gemini et la passerelle du tri de
//! l'assistant, sinon variable d'environnement (`GEMINI_API_KEY`,
//! développement avec mise ; `VOXBRIDGE_TRIAGE_API_KEY`) ; pour les services
//! déclarés, le trousseau seulement. Jamais écrites dans un fichier.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use keyring_core::api::CredentialStoreApi;
use voxbridge_core::config::ServiceConfig;
use voxbridge_core::sync::LockExt;
use zbus_secret_service_keyring_store::Store;

use crate::i18n::tr;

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
pub type Lookup = Result<Option<(String, KeySource)>, Unreadable>;

/// Pourquoi le trousseau n'a pas rendu une clé.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unreadable {
    pub why: String,
    /// Fermé à clé, ou mot de passe refusé : les clés suivantes le seraient
    /// aussi.
    pub locked: bool,
}

impl From<keyring_core::Error> for Unreadable {
    fn from(e: keyring_core::Error) -> Self {
        Self {
            locked: matches!(e, keyring_core::Error::NoStorageAccess(_)),
            why: e.to_string(),
        }
    }
}

impl std::fmt::Display for Unreadable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.why)
    }
}

/// Lit une clé. Peut attendre longtemps (trousseau verrouillé : mot de passe
/// demandé) : jamais sur le fil de la fenêtre.
pub fn lookup(id: &KeyId) -> Lookup {
    lookup_unless(id, None)
}

/// [`lookup`], sans relire un trousseau qui vient de refuser (`refused`) : seule
/// la variable d'environnement peut alors donner la clé.
pub fn lookup_unless(id: &KeyId, refused: Option<Unreadable>) -> Lookup {
    let (user, env) = entry(id);
    let read = match refused {
        Some(refusal) => Err(refusal),
        None => keyring_key(&user),
    };
    with_env(read, env.and_then(env_key))
}

/// Entrée du trousseau d'une clé, et la variable qui peut la remplacer.
fn entry(id: &KeyId) -> (String, Option<&'static str>) {
    match id {
        KeyId::Gemini => (USER.to_owned(), Some(ENV)),
        KeyId::Triage => (TRIAGE_USER.to_owned(), Some(TRIAGE_ENV)),
        KeyId::Service(id) => (service_user(id), None),
    }
}

/// Le trousseau d'abord, sinon la variable d'environnement.
fn with_env(read: Result<Option<String>, Unreadable>, env: Option<String>) -> Lookup {
    match (read, env) {
        (Ok(Some(key)), _) => Ok(Some((key, KeySource::Keyring))),
        (_, Some(key)) => Ok(Some((key, KeySource::Environment))),
        (read, None) => read.map(|_| None),
    }
}

/// Une clé pour s'en servir. `Ok(None)` : il n'y en a pas ; `Err` : pourquoi
/// on ne le sait pas, à dire.
pub type KeyRead = Result<Option<String>, String>;

fn to_use(found: Lookup) -> KeyRead {
    found
        .map(|found| found.map(|(key, _)| key))
        .map_err(|e| tr!("keys.unreadable"))
}

/// Lit les clés d'un travail, chacune une fois ; après un refus, le trousseau
/// n'est plus relu (une seule demande de mot de passe). Attend comme
/// [`lookup`].
pub fn reader() -> impl Fn(&KeyId) -> KeyRead + Send {
    reader_with(lookup_unless)
}

fn reader_with(
    read: impl Fn(&KeyId, Option<Unreadable>) -> Lookup + Send,
) -> impl Fn(&KeyId) -> KeyRead + Send {
    let seen = RefCell::new((HashMap::<KeyId, KeyRead>::new(), None::<Unreadable>));
    move |id| {
        let (known, refused) = &mut *seen.borrow_mut();
        if let Some(found) = known.get(id) {
            return found.clone();
        }
        let found = read(id, refused.clone());
        if let Err(e) = &found
            && e.locked
        {
            *refused = Some(e.clone());
        }
        let found = to_use(found);
        known.insert(id.clone(), found.clone());
        found
    }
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

/// La clé Gemini. Peut attendre comme [`lookup`].
pub fn gemini_key() -> KeyRead {
    to_use(lookup(&KeyId::Gemini))
}

/// [`gemini_key`] pour une commande qui a peut-être un relais : pourquoi le
/// trousseau ne se lit pas est dit au terminal, puis elle continue sans clé.
/// `wanted` : un de ses moteurs est en ligne ; sinon le trousseau n'est pas lu
/// (verrouillé, il demande un mot de passe).
pub fn gemini_key_or_say(wanted: bool) -> Option<String> {
    if !wanted {
        return None;
    }
    gemini_key().unwrap_or_else(|why| {
        eprintln!("voxbridge : {why}");
        None
    })
}

/// Une clé est aussi définie dans la variable d'environnement.
pub fn env_key_present() -> bool {
    env_key(ENV).is_some()
}

/// `op` sur le magasin gardé dans `kept`, ouvert par `open` au besoin. Ni un
/// échec d'ouverture ni un magasin en défaut ne sont gardés : l'essai suivant
/// (« Réessayer ») rouvre.
fn through<S, T>(
    kept: &Mutex<Option<Arc<S>>>,
    open: impl FnOnce() -> keyring_core::Result<Arc<S>>,
    op: impl FnOnce(&S) -> keyring_core::Result<T>,
) -> keyring_core::Result<T> {
    let had = kept.locked().clone();
    let store = match had {
        Some(store) => store,
        // Hors du verrou : l'ouverture peut attendre un mot de passe.
        None => {
            let store = open()?;
            *kept.locked() = Some(store.clone());
            store
        }
    };
    let done = op(&store);
    if !matches!(done, Ok(_) | Err(keyring_core::Error::NoEntry)) {
        *kept.locked() = None;
    }
    done
}

/// `op` sur l'entrée de `user` dans le trousseau du système (Secret Service).
fn with_entry<T>(
    user: &str,
    op: impl FnOnce(&keyring_core::Entry) -> keyring_core::Result<T>,
) -> keyring_core::Result<T> {
    static KEPT: Mutex<Option<Arc<Store>>> = Mutex::new(None);
    through(&KEPT, Store::new, |store| {
        op(&store.build(SERVICE, user, None)?)
    })
}

fn keyring_key(user: &str) -> Result<Option<String>, Unreadable> {
    answered(with_entry(user, |e| e.get_password()))
}

/// Seule l'entrée qui n'existe pas (ou vide) est une clé absente : toute autre
/// erreur laisse la question ouverte.
fn answered(read: keyring_core::Result<String>) -> Result<Option<String>, Unreadable> {
    match read {
        Ok(key) => Ok(cleaned(&key)),
        Err(keyring_core::Error::NoEntry) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn env_key(env: &str) -> Option<String> {
    cleaned(&std::env::var(env).ok()?)
}

/// Une clé sans les blancs autour (fin de ligne d'un fichier, copie) : avec
/// eux, elle serait refusée. Vide : pas de clé.
fn cleaned(key: &str) -> Option<String> {
    Some(key.trim())
        .filter(|k| !k.is_empty())
        .map(str::to_owned)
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

/// Clé d'un essai (« Relire ses modèles », « Essayer ») : aucune pour un
/// service qui s'en passe. Une clé exigée mais absente ou illisible est une
/// erreur : partie sans elle, la demande ferait passer de bons modèles pour
/// refusés. Elle se dit chez ce service : son nom n'y est pas. Peut attendre
/// comme [`lookup`].
pub fn trial_key(s: &ServiceConfig) -> KeyRead {
    trial_key_read(s, || lookup(&KeyId::Service(s.id.clone())))
}

fn trial_key_read(s: &ServiceConfig, read: impl FnOnce() -> Lookup) -> KeyRead {
    if s.keyless {
        return Ok(None);
    }
    match to_use(read()) {
        Ok(None) if s.needs_key() => Err(tr!("chain.key_missing").to_owned()),
        read => read,
    }
}

/// Clé à envoyer à un service d'écoute ou de voix (vide : déclaré sans
/// clé), ou pourquoi rien ne doit lui être envoyé : sa clé manque, ou le
/// trousseau ne se lit pas. Peut attendre comme [`lookup`].
pub fn sending_key(id: &str, name: &str, keyless: bool) -> Result<String, String> {
    let id = KeyId::Service(id.to_owned());
    key_for(name, keyless, || to_use(lookup(&id)))
}

/// [`sending_key`] pour `name`, quel qu'il soit, sa clé lue par `read`.
pub fn key_for(
    name: &str,
    keyless: bool,
    read: impl FnOnce() -> KeyRead,
) -> Result<String, String> {
    if keyless {
        return Ok(String::new());
    }
    match read() {
        Ok(Some(key)) => Ok(key),
        Ok(None) => Err(tr!("assistant.set_aside_no_key_for")),
        Err(why) => Err(format!("{name}{}{why}", crate::i18n::colon())),
    }
}

pub fn save_service_key(id: &str, key: &str) -> Result<(), String> {
    save(&service_user(id), key)
}

pub fn delete_service_key(id: &str) -> Result<(), String> {
    delete(&service_user(id))
}

fn save(user: &str, key: &str) -> Result<(), String> {
    with_entry(user, |e| e.set_password(key.trim())).map_err(|e| e.to_string())
}

fn delete(user: &str) -> Result<(), String> {
    match with_entry(user, |e| e.delete_credential()) {
        Ok(()) | Err(keyring_core::Error::NoEntry) => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use voxbridge_core::config::TriageProtocol;

    #[test]
    fn nothing_is_sent_to_a_service_whose_key_is_missing() {
        let key = |read: Lookup| key_for("Essai", false, move || to_use(read));
        assert_eq!(
            key(Ok(Some(("k".into(), KeySource::Keyring)))),
            Ok("k".to_owned())
        );
        assert!(key(Ok(None)).unwrap_err().contains("Essai"));
        let refused = keyring_core::Error::NoStorageAccess("verrouillé".into());
        let locked = key(Err(refused.into())).unwrap_err();
        assert!(locked.contains("Essai") && locked.contains("verrouillé"));
        // Déclaré sans clé : rien n'est lu, la demande part sans.
        let keyless = key_for("Essai", true, || panic!("aucune lecture"));
        assert_eq!(keyless, Ok(String::new()));
    }

    /// Un travail lit chaque clé une fois ; le mot de passe refusé n'est pas
    /// redemandé pour les suivantes, et la raison reste dite.
    #[test]
    fn a_job_reads_each_key_once_and_asks_for_the_password_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let asked = Arc::new(AtomicUsize::new(0));
        let count = asked.clone();
        let keys = reader_with(move |id, refused| {
            if let Some(refusal) = refused {
                return Err(refusal);
            }
            count.fetch_add(1, Ordering::SeqCst);
            match id {
                KeyId::Gemini => Ok(Some(("g".into(), KeySource::Keyring))),
                _ => Err(keyring_core::Error::NoStorageAccess("verrouillé".into()).into()),
            }
        });
        assert_eq!(keys(&KeyId::Gemini), Ok(Some("g".to_owned())));
        assert_eq!(keys(&KeyId::Gemini), Ok(Some("g".to_owned())));
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        for id in ["a", "b", "a"] {
            let why = keys(&KeyId::Service(id.into())).unwrap_err();
            assert!(why.contains("verrouillé"), "{why}");
        }
        assert_eq!(asked.load(Ordering::SeqCst), 2);
    }

    /// Un essai ne part pas sans la clé que le service exige ; un serveur
    /// System One, dont elle est facultative, s'en passe.
    #[test]
    fn a_trial_never_leaves_without_a_required_key() {
        let service = |protocol, keyless| ServiceConfig {
            id: "s1".into(),
            name: "Essai".into(),
            protocol,
            base_url: "https://h.example/v1".into(),
            models: Vec::new(),
            keyless,
        };
        let chat = service(TriageProtocol::Chat, false);
        let one = service(TriageProtocol::SystemOne, false);
        let stored = || Ok(Some(("k".into(), KeySource::Keyring)));
        let refused = || Err(keyring_core::Error::NoStorageAccess("verrouillé".into()).into());
        assert_eq!(trial_key_read(&chat, stored), Ok(Some("k".into())));
        let missing = trial_key_read(&chat, || Ok(None));
        assert_eq!(missing, Err(tr!("chain.key_missing").to_owned()));
        assert_eq!(trial_key_read(&one, || Ok(None)), Ok(None));
        for s in [&chat, &one] {
            // Dite chez ce service, sans le nommer une seconde fois.
            let why = trial_key_read(s, refused).unwrap_err();
            assert!(
                why.contains("verrouillé") && !why.contains("Essai"),
                "{why}"
            );
        }
        let keyless = service(TriageProtocol::Chat, true);
        let read = trial_key_read(&keyless, || panic!("aucune lecture"));
        assert_eq!(read, Ok(None));
    }

    /// Une clé lue avec sa fin de ligne sert sans elle.
    #[test]
    fn a_key_loses_the_blanks_around_it() {
        assert_eq!(
            answered(Ok("abc\r\n".into())).unwrap().as_deref(),
            Some("abc")
        );
        assert_eq!(answered(Ok(" \n".into())).unwrap(), None);
    }

    /// Un trousseau qui ne s'est pas ouvert, ou tombé en défaut, est rouvert à
    /// l'essai suivant ; une clé absente ne le remet pas en cause.
    #[test]
    fn a_store_that_failed_is_opened_again() {
        use keyring_core::Error;
        let kept: Mutex<Option<Arc<u8>>> = Mutex::new(None);
        let down = || Err(Error::NoDefaultStore);
        let read = |store: &u8| Ok(*store);
        assert!(through(&kept, down, read).is_err());
        assert_eq!(through(&kept, || Ok(Arc::new(1)), read).unwrap(), 1);
        assert_eq!(through(&kept, || Ok(Arc::new(2)), read).unwrap(), 1);
        let absent = through(&kept, down, |_| Err::<(), _>(Error::NoEntry));
        assert!(absent.is_err() && kept.locked().is_some());
        let locked = Error::NoStorageAccess("verrouillé".into());
        assert!(through(&kept, down, |_| Err::<(), _>(locked)).is_err());
        assert!(kept.locked().is_none());
    }

    #[test]
    fn only_a_missing_entry_is_an_absent_key() {
        assert_eq!(answered(Ok("abc".into())), Ok(Some("abc".into())));
        assert_eq!(answered(Ok("  ".into())), Ok(None));
        assert_eq!(answered(Err(keyring_core::Error::NoEntry)), Ok(None));
        let locked = keyring_core::Error::NoStorageAccess("verrouillé".into());
        assert!(answered(Err(locked)).unwrap_err().locked);
        let down = answered(Err(keyring_core::Error::NoDefaultStore));
        assert!(!down.unwrap_err().locked);
    }

    #[test]
    fn the_environment_stands_in_for_an_unreadable_keyring() {
        let env = || Some("env".to_owned());
        let from = |key: &str, source| Ok(Some((key.to_owned(), source)));
        assert_eq!(
            with_env(Ok(Some("t".into())), env()),
            from("t", KeySource::Keyring)
        );
        let x = || Unreadable {
            why: "x".into(),
            locked: false,
        };
        assert_eq!(
            with_env(Err(x()), env()),
            from("env", KeySource::Environment)
        );
        assert_eq!(with_env(Err(x()), None), Err(x()));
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
